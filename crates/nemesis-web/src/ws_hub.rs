//! 消费方会话枢纽（ws_hub）——role 连接的单连接 reqId 配对/事件上行内核
//! （统一通道反连 B1，2026-12-25）。
//!
//! 职责边界：本枢纽只做「连接登记 + reqId 配对 + 事件上行」，对帧载荷
//! **零语义**——下行请求是 `{"reqId":N,"line":<原样载荷>}` 信封（载荷
//! 字节原样入 `line` 字段，枢纽不解析不重排），上行响应是
//! `{"reqId":N,"reply":...}` / `{"reqId":N,"error":...}` 信封（`reply`/
//! `error` 取字符串），无 `reqId` 的帧一律视为事件、原样字符串交事件
//! 处理器。协议语义（动作词表、聊天事件结构、会话归属）归消费方桥
//! （桌宠 = B2 的 DesktoppetBridge），未来第三 UI 各自带桥——本枢纽是
//! 与具体消费方无关的配对管道。
//!
//! **单连接模型**：一个枢纽同时只持一条连接。`register` 双入口——
//! `on_upstream` 每帧上行时惰性登记 + 消费方 `on_connect` 钩子 auth 成功
//! 即显式登记（被动消费方形态；同 session 幂等；异 session = 重连替换，
//! 旧 pending 就地失败化）。多连接消费方是未来形态（桌宠是单实例进程，
//! 一连接够用）。
//!
//! **线程/锁纪律**：全部锁都是 std/parking_lot 短临界区（登记、摘条目、
//! 取克隆），`request` 的 await 段不持任何锁；事件处理器在连接循环线程
//! 同步调用（保帧序）——处理器必须快（转发进通道/总线即返回），重活
//! 处理器内部自行 spawn（[`crate::ws_consumer::WsConsumer::on_frame`]
//! 同款约束的下游传导）。
//!
//! **归属说明**：枢纽放 nemesis-web（而非 PLAN 初稿的 nemesisbot）——
//! [`SendQueue::from_channels`] 是 crate 内 cfg(test) 构造器，枢纽在
//! nemesis-web 内才能端到端驱动「request → 信封帧出队 → 响应回注 →
//! oneshot 解析」测试全链；消费方实现（token 校验/装配）仍归 nemesisbot。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::oneshot;

use crate::websocket_handler::SendQueue;

/// 单条消费方连接的枢纽侧状态。
struct HubConn {
    session_id: String,
    sink: Arc<SendQueue>,
    /// reqId → 等待方。oneshot 携带 `Result<String, String>`：`reply` 帧 =
    /// Ok(载荷)，`error` 帧 = Err(原因)；断连/替换时整表清空（sender 随
    /// map 释放 → 接收端 RecvError → 等待方按「链路丢失」失败化）。
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<String, String>>>>,
}

/// 消费方会话枢纽。
pub struct ConsumerHub {
    conn: Mutex<Option<Arc<HubConn>>>,
    next_req: AtomicU64,
    /// 事件上行处理器（None = 无处理器，事件 debug 丢弃——B1 暗路径形态）。
    event_handler: Mutex<Option<Arc<dyn Fn(&str) + Send + Sync>>>,
}

impl Default for ConsumerHub {
    fn default() -> Self {
        Self::new()
    }
}

/// 事件帧 debug 丢弃时的单帧截断长度（防长聊天文本撑爆日志）。
const EVENT_DEBUG_TRUNC: usize = 120;

impl ConsumerHub {
    pub fn new() -> Self {
        Self {
            conn: Mutex::new(None),
            next_req: AtomicU64::new(1),
            event_handler: Mutex::new(None),
        }
    }

    /// 登记事件上行处理器（B2 桥装配点；None→Some 换装幂等，重复换装 =
    /// 新处理器生效——装配期一次，运行期不换）。
    pub fn set_event_handler(&self, handler: Arc<dyn Fn(&str) + Send + Sync>) {
        *self.event_handler.lock() = Some(handler);
    }

    /// 当前是否有活跃连接（可观测/装配日志用）。
    pub fn has_connection(&self) -> bool {
        self.conn.lock().is_some()
    }

    /// 登记连接（同 session 幂等）。
    ///
    /// 两个入口：①惰性登记——`on_upstream` 每帧上行时调用（首帧/重连后
    /// 首帧建账）；②显式登记——消费方 `on_connect` 钩子（auth 成功即建账，
    /// 被动消费方形态：对端不上行帧只等下行命令，2026-12-26 B2 活体验收
    /// 抓出的死等缺陷修复）。
    ///
    /// 异 session = 对端重连换了会话：旧连接的 pending 就地清空（sender
    /// 随 map 释放，等待方 RecvError 失败化——不跨连接兑现），再换装。
    pub fn register(&self, session_id: &str, sink: Arc<SendQueue>) {
        let mut slot = self.conn.lock();
        match slot.as_ref() {
            Some(c) if c.session_id == session_id => return, // 幂等
            Some(old) => {
                // 共享 Arc 的 pending map 清空（in-flight request 的克隆同
                // map——take 空即 sender 全释放，等待方失败化，不悬挂）。
                old.pending.lock().clear();
            }
            None => {}
        }
        *slot = Some(Arc::new(HubConn {
            session_id: session_id.to_string(),
            sink,
            pending: Mutex::new(HashMap::new()),
        }));
    }

    /// 上行帧分发（[`crate::ws_consumer::WsConsumer::on_frame`] 的枢纽入口）。
    ///
    /// 先惰性登记（首帧/重连后首帧建账），再按信封分流：有 `reqId` = 响应
    /// （配对等待方）；无 = 事件（同步交处理器，保帧序；无处理器 debug
    /// 丢弃——B1 暗路径零副作用）。
    pub fn on_upstream(&self, session_id: &str, sink: &Arc<SendQueue>, raw: &str) {
        self.register(session_id, sink.clone());
        let trimmed = raw.trim();
        let parsed: Result<serde_json::Value, _> = serde_json::from_str(trimmed);
        let value = match parsed {
            Ok(v) if v.is_object() => v,
            _ => {
                tracing::debug!(
                    session_id = %session_id,
                    raw = %truncate_for_log(trimmed),
                    "[ws_hub] consumer frame not a JSON object — dropped"
                );
                return;
            }
        };
        match value.get("reqId").and_then(|v| v.as_u64()) {
            Some(req_id) => self.dispatch_response(session_id, req_id, &value),
            None => self.dispatch_event(raw),
        }
    }

    /// 响应帧配对：取等待方 → 按 `reply`/`error` 字段兑现。
    ///
    /// session 复核为防御臂（`on_upstream` 已先 `register`——同 session 帧
    /// 幂等、异 session 帧替换，正常流恒匹配；不匹配 = 异步竞争残留，
    /// 诚实丢弃）。
    fn dispatch_response(&self, session_id: &str, req_id: u64, value: &serde_json::Value) {
        let conn = {
            let slot = self.conn.lock();
            match slot.as_ref() {
                Some(c) if c.session_id == session_id => Some(c.clone()),
                _ => None,
            }
        };
        let Some(conn) = conn else {
            tracing::debug!(
                session_id = %session_id,
                req_id,
                "[ws_hub] response frame session mismatch — dropped"
            );
            return;
        };
        let sender = conn.pending.lock().remove(&req_id);
        let Some(sender) = sender else {
            tracing::debug!(
                req_id,
                "[ws_hub] no pending waiter (late/duplicate) — dropped"
            );
            return;
        };
        let result = match value.get("reply").and_then(|v| v.as_str()) {
            Some(reply) => Ok(reply.to_string()),
            None => match value.get("error").and_then(|v| v.as_str()) {
                Some(err) => Err(err.to_string()),
                None => Err("malformed response frame (no reply/error field)".to_string()),
            },
        };
        let _ = sender.send(result);
    }

    /// 事件帧上行：原样交处理器（同步调用保帧序）。
    fn dispatch_event(&self, raw: &str) {
        let handler = self.event_handler.lock().clone();
        match handler {
            Some(h) => h(raw),
            None => tracing::debug!(
                raw = %truncate_for_log(raw),
                "[ws_hub] consumer event dropped (no handler — dark path)"
            ),
        }
    }

    /// 连接断开：session 匹配才摘账（守卫式——新连接的账不受旧断开影响）。
    /// pending 整表清空 = 等待方全部失败化（RecvError →「链路丢失」）。
    pub fn on_disconnect(&self, session_id: &str) {
        let mut slot = self.conn.lock();
        if slot.as_ref().map(|c| c.session_id == session_id) == Some(true) {
            // 异 session/无连接：无账可摘
            if let Some(conn) = slot.take() {
                conn.pending.lock().clear();
            }
        }
    }

    /// 下行请求（信封 + reqId 配对 + 有界等待）。
    ///
    /// `payload` 原样进 `line` 字段；`timeout` 同时约束「入队背压等待」与
    /// 「响应等待」（与壳侧 `protocol::request` 单超时语义同形）。返回
    /// `Ok(reply)` / `Err(原因)`——调用方（vtable invoker）把字符串直接
    /// 回给壳侧工具面。
    pub async fn request(&self, payload: &str, timeout: Duration) -> Result<String, String> {
        let conn = {
            let slot = self.conn.lock();
            slot.as_ref().map(|c| c.clone())
        };
        let Some(conn) = conn else {
            return Err("no active consumer connection".to_string());
        };
        let req_id = self.next_req.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        conn.pending.lock().insert(req_id, tx);
        let frame = match serde_json::to_string(&serde_json::json!({
            "reqId": req_id,
            "line": payload,
        })) {
            Ok(f) => f,
            Err(e) => {
                conn.pending.lock().remove(&req_id);
                return Err(format!("request frame encode failed: {e}"));
            }
        };
        if let Err(e) = conn.sink.send_bounded(frame.into_bytes(), timeout).await {
            conn.pending.lock().remove(&req_id);
            return Err(format!("consumer send failed: {e}"));
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_recv)) => {
                // sender 随 pending 清空释放（断连/重连替换）——链路丢失。
                let _ = conn.pending.lock().remove(&req_id);
                Err("consumer link lost while awaiting response".to_string())
            }
            Err(_elapsed) => {
                conn.pending.lock().remove(&req_id);
                Err(format!("consumer request timeout after {timeout:?}"))
            }
        }
    }
}

/// 日志截断（事件帧可能携带长聊天文本）。
fn truncate_for_log(raw: &str) -> std::borrow::Cow<'_, str> {
    if raw.chars().count() <= EVENT_DEBUG_TRUNC {
        std::borrow::Cow::Borrowed(raw)
    } else {
        let cut: String = raw.chars().take(EVENT_DEBUG_TRUNC).collect();
        std::borrow::Cow::Owned(format!("{cut}…"))
    }
}

#[cfg(test)]
mod tests;
