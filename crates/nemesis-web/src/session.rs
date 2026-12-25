//! Session management for WebSocket connections.
//!
//! Mirrors the Go `module/web/session.go`:
//! - `Session` — lightweight metadata (no WebSocket dependency for portability)
//! - `SessionManager` — DashMap-backed concurrent session store with:
//!   - Session create/get/remove/touch
//!   - Broadcast to session (via send queue)
//!   - Background cleanup of inactive sessions
//!   - Stats and active count

use crate::websocket_handler::SendQueue;
use chrono::{DateTime, Local};
use dashmap::DashMap;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

// Auth method (how a WebSocket session authenticated)

/// How a WebSocket session authenticated.
///
/// Used to gate certain WSAPI commands (e.g. `workflow.set_chat_password`)
/// to dashboard-only access — a session that connected via the standalone
/// workflow-chat page must not be able to change passwords.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum AuthMethod {
    /// Authenticated via the dashboard `token` query param (or no auth configured).
    #[default]
    Dashboard,
    /// Authenticated via `workflow_chat=<index>&pwd=<password>` query params
    /// on the standalone `/workflow/chat/<index>` page. Carries the workflow
    /// name resolved from the index at upgrade time — the session is bound to
    /// that workflow for its whole lifetime and may not target any other
    /// workflow nor use dashboard-only WSAPI modules.
    WorkflowChat {
        /// Workflow name resolved from the chat index at upgrade time.
        workflow: String,
    },
    /// 插件 UI 作用域凭据会话（P0.6）：凭据绑定单插件，命令面被 ws_router
    /// 限到本插件模块 + `plugins.ui.*`（fail-closed 最小授权）。凭据经
    /// 票据桥兑换（`plugins_ui` 模块），12h 绝对 TTL。
    PluginUi {
        /// 凭据绑定的插件注册名（= 允许的 WSAPI 模块名）。
        plugin: String,
    },
    /// 消费方凭据会话（统一通道反连，2026-12-25）：auth 帧 `role` 字段
    /// 声明 + 消费方注册表校验通过（凭据由消费方自己的 authenticator
    /// 校验——一次性 token 等形态各管各的）。整个会话的帧分发按 role
    /// 移交给消费方回调（[`crate::ws_consumer`]）——不进 ws_router、
    /// 不进 legacy bus 路径（同 WorkflowChat/PluginUi 的能力限权纪律，
    /// fail-closed）；会话存在只为复用 SendQueue 下行写口与连接生命
    /// 周期管理（断线清理/逐出/停机信号）。
    Consumer {
        /// 消费方 role（auth 帧声明，注册表匹配键；如 `"desktoppet"`）。
        role: String,
    },
}

// Session

/// Session metadata (no WebSocket dependency for portability).
#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub sender_id: String,
    pub chat_id: String,
    pub created_at: DateTime<Local>,
    pub last_active: DateTime<Local>,
    /// How this session authenticated at WS upgrade time.
    pub auth_method: AuthMethod,
}

// Internal entry: session + optional send queue

/// Internal session entry that includes the optional send queue.
/// Not exposed to callers directly.
#[derive(Clone)]
struct SessionEntry {
    session: Session,
    send_queue: Option<Arc<SendQueue>>,
}

// Session manager

/// Manages all active WebSocket sessions.
///
/// `sessions`/`send_queues` 必须 `Arc<DashMap>`——
/// `DashMap::clone()` 是**逐 shard 深拷贝**（dashmap 6.1.0 `impl Clone`
/// 对每 shard 内层 HashMap 做 `(*shard).clone()`，Clone bound 要求
/// `K: Clone, V: Clone` 即证据），旧实现 `self.sessions.clone()` 给
/// cleanup 线程的是构造瞬间的私有快照，逐出从未落到真表（生产
/// session GC 从未生效）。Arc 克隆共享同一张表，线程逐出才落真账。
pub struct SessionManager {
    sessions: Arc<DashMap<String, SessionEntry>>,
    send_queues: Arc<DashMap<String, Arc<SendQueue>>>,
    timeout: Duration,
    /// cleanup 线程取消信号（true = 退出）。receiver 在线程内，sender 随
    /// manager drop——不调 shutdown 的构造点（Drop 兜底）线程也会在下一拍
    /// 因 `changed()` 返回 Err 退出并归还映射 Arc。
    cleanup_cancel_tx: watch::Sender<bool>,
    /// WS 读循环与保活定时器停机取消令牌：`shutdown()` 时触发，通知所有活跃
    /// `handle_websocket` 任务退出 `ping_interval` 循环。
    shutdown_token: CancellationToken,
}

impl SessionManager {
    /// Create a new session manager with the given timeout duration.
    pub fn new(timeout: Duration) -> Self {
        Self::build(timeout, Duration::from_secs(300))
    }

    /// 测试专用：自定义 cleanup 拍间隔。生产 `new` 恒 300s 一拍（测试等不起，
    /// 同 `evict_inactive` 直驱注释的理由）；本构造器把「线程生命周期」变成
    /// 可测对象（逐出落真表 + shutdown 终止线程的行为锁）。
    #[cfg(test)]
    pub fn new_with_cleanup_interval(timeout: Duration, cleanup_interval: Duration) -> Self {
        Self::build(timeout, cleanup_interval)
    }

    fn build(timeout: Duration, cleanup_interval: Duration) -> Self {
        let (cancel_tx, _) = watch::channel(false);
        let sm = Self {
            sessions: Arc::new(DashMap::new()),
            send_queues: Arc::new(DashMap::new()),
            timeout,
            cleanup_cancel_tx: cancel_tx,
            shutdown_token: CancellationToken::new(),
        };
        sm.start_cleanup(cleanup_interval);
        sm
    }

    /// 获取 WS 连接停机取消令牌（`handle_websocket` 监听，避免 `ping_interval`
    /// 跨进 runtime 停机窗口）。
    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown_token.clone()
    }

    /// Create a session with default timeout (1 hour).
    pub fn with_default_timeout() -> Self {
        Self::new(Duration::from_secs(3600))
    }

    /// `channels.web.session_timeout`（i64 秒）→ 逐出超时翻译
    /// （BUG-20261116-035 接线；此前该键声明后零消费，WebServer 恒
    /// `with_default_timeout()` 3600s 硬编码）。
    ///
    /// 语义：`<=0` = 不限（仓库惯例「0=不限」）。不限用 `i64::MAX` 秒
    /// 表达而**不是** `Duration::MAX`：`evict_inactive` 的比较是
    /// `inactive_secs > timeout.as_secs() as i64`，`u64::MAX as i64`
    /// 回绕成 `-1`，比较恒真 = **全量逐出**，与「不限」恰好相反；
    /// `i64::MAX` 秒（≈292 亿年）则恒不触发。正值原样透传。
    pub fn timeout_from_config_secs(secs: i64) -> Duration {
        if secs <= 0 {
            Duration::from_secs(i64::MAX as u64)
        } else {
            Duration::from_secs(secs as u64)
        }
    }

    /// Create a new session and return it.
    pub fn create_session(&self) -> Session {
        self.create_session_with_method(AuthMethod::default())
    }

    /// Create a new session with the given auth method.
    pub fn create_session_with_method(&self, auth_method: AuthMethod) -> Session {
        let id = generate_session_id();
        let sender_id = format!("web:{}", id);
        let chat_id = sender_id.clone();
        let now = Local::now();

        let session = Session {
            id: id.clone(),
            sender_id,
            chat_id,
            created_at: now,
            last_active: now,
            auth_method,
        };

        let entry = SessionEntry {
            session: session.clone(),
            send_queue: None,
        };

        self.sessions.insert(id, entry);

        tracing::debug!(
            session_id = %session.id,
            sender_id = %session.sender_id,
            chat_id = %session.chat_id,
            "[WebSocket] Session created"
        );

        session
    }

    /// Get a session by ID.
    pub fn get_session(&self, session_id: &str) -> Option<Session> {
        self.sessions.get(session_id).map(|r| r.session.clone())
    }

    /// Remove a session.
    pub fn remove_session(&self, session_id: &str) {
        self.sessions.remove(session_id);
        self.send_queues.remove(session_id);
        tracing::debug!(session_id = %session_id, "[WebSocket] Session removed");
    }

    /// Update last active time for a session.
    pub fn touch_session(&self, session_id: &str) {
        if let Some(mut entry) = self.sessions.get_mut(session_id) {
            entry.session.last_active = Local::now();
        }
    }

    /// Set the send queue for a session.
    pub fn set_send_queue(&self, session_id: &str, queue: Arc<SendQueue>) {
        if let Some(mut entry) = self.sessions.get_mut(session_id) {
            entry.send_queue = Some(queue.clone());
        }
        self.send_queues.insert(session_id.to_string(), queue);
    }

    /// Broadcast (send) raw bytes to a specific session.
    ///
    /// Uses the send queue if available, otherwise returns an error.
    /// This mirrors the Go `SessionManager.Broadcast` method.
    pub async fn broadcast(&self, session_id: &str, message: &[u8]) -> Result<(), String> {
        tracing::debug!(
            session_id = %session_id,
            message_len = message.len(),
            "[WebSocket] Broadcasting to session"
        );

        // Try send queue first (thread-safe)
        // 先 clone Arc 归还 DashMap 分片读守卫，再进入
        // 背压 await。旧写法 Ref 守卫跨越 `queue.send().await`——hi 通道
        // 满（慢客户端）时该 await 可等待任意久（「满则背压等待，绝不
        // 丢」），同分片的全部写操作（remove_session / set_send_queue /
        // evict_inactive 的 remove）停摆到慢客户端消费为止；而
        // `evict_inactive` 跑在单线程 cleanup runtime 上，撞同分片 =
        // GC 线程整体冻结（全部会话逐出停摆）。同库纪律
        // chat_event_log「广播前放锁：publish 内部可能再取全局资源，
        // 不持锁跨调用」。broadcast_droppable 走同步 try_send 非阻塞，
        // 守卫只持有微秒级，不需同改。
        let queue = self
            .send_queues
            .get(session_id)
            .map(|q| Arc::clone(q.value()));
        if let Some(queue) = queue {
            let result = queue.send(message.to_vec()).await;
            // BUG-20261127-045：入队**成功**才 touch——失败/超时投递不刷新
            // last_active。无条件 touch 会把死/挂会话被出站流量喂成永生，
            // evict_inactive 逐出窗口不可达（僵尸会话 + 冻结 writer 任务
            // 永久泄漏）。健康客户端不受影响（成功投递照常 touch）。
            if result.is_ok() {
                self.touch_session(session_id);
            }
            return result;
        }

        // No send queue means session has no active WebSocket
        tracing::warn!(
            session_id = %session_id,
            message_len = message.len(),
            "[WebSocket] Session not found or no send queue"
        );
        Err(format!(
            "session not found or no send queue: {}",
            session_id
        ))
    }

    /// 可丢帧广播（非阻塞）：与 [`Self::broadcast`] 同查找逻辑，但走
    /// SendQueue 的 lo 通道——**满即丢，绝不等待**。调用前提：帧已落
    /// `chat_event_log` 环（带 seq），丢失可被前端 `chat.sync` 补拉自愈；
    /// 未落环的帧必须走 `broadcast`。慢客户端隔离墙（BUG）。
    pub fn broadcast_droppable(&self, session_id: &str, message: &[u8]) -> Result<(), String> {
        if let Some(queue) = self.send_queues.get(session_id) {
            let result = queue.send_droppable(message.to_vec());
            // BUG-20261127-045：同 broadcast——入队成功才 touch。
            if result.is_ok() {
                self.touch_session(session_id);
            }
            return result;
        }

        // 无队列 = 无活跃 WS：droppable 语义下降为 debug（丢帧可补拉，
        // 与 broadcast 的 warn 不同——单客户端断连不该刷日志）。
        tracing::debug!(
            session_id = %session_id,
            "[WebSocket] droppable: session not found or no send queue"
        );
        Err(format!(
            "session not found or no send queue: {}",
            session_id
        ))
    }

    /// 必达帧广播带上限等待（慢客户端隔离墙，BUG-20261120-022）。
    ///
    /// 与 [`Self::broadcast`] 同查找/触摸/守卫纪律（先 clone Arc 归还
    /// DashMap 分片读守卫再 await），差别仅在 hi 通道 send 外加一层
    /// `timeout` 包装：满通道最长等 `timeout`，超时返回 Err——调用方
    /// （全局 agent 事件泵等单任务宿主）不再被单个慢客户端连坐卡死。
    /// timeout 由调用方显式传参而非内置常量：`Duration::MAX` 会溢出
    /// tokio `Instant` 算术（BUG-20261116-001 教训），语义上也不该有
    /// 「无限等」形态的本 API。
    ///
    /// 丢失语义：必达通道满 = 客户端严重落后，超时丢弃整帧。带 seq 的
    /// 帧已入 `chat_event_log` 环可 `chat.sync` 补拉自愈；无 seq 帧
    /// （诊断面）为尽力而为。无队列臂与 `broadcast_droppable` 同级
    /// debug（单客户端断连不该刷 warn）。
    pub async fn broadcast_bounded(
        &self,
        session_id: &str,
        message: &[u8],
        timeout: Duration,
    ) -> Result<(), String> {
        // 先 clone Arc 归还分片读守卫，再进入背压 await（同 broadcast 注释纪律）。
        let queue = self
            .send_queues
            .get(session_id)
            .map(|q| Arc::clone(q.value()));
        match queue {
            Some(queue) => {
                let result = match tokio::time::timeout(timeout, queue.send(message.to_vec())).await
                {
                    Ok(r) => r,
                    Err(_) => Err(format!(
                        "send queue backlog timeout after {timeout:?} (slow/dead client isolation)"
                    )),
                };
                // BUG-20261127-045：同 broadcast——入队成功才 touch。
                if result.is_ok() {
                    self.touch_session(session_id);
                }
                result
            }
            None => {
                tracing::debug!(
                    session_id = %session_id,
                    "[WebSocket] bounded: session not found or no send queue"
                );
                Err(format!(
                    "session not found or no send queue: {}",
                    session_id
                ))
            }
        }
    }

    /// Get active session count.
    pub fn active_count(&self) -> usize {
        self.sessions.len()
    }

    /// Get statistics about active sessions.
    pub fn stats(&self) -> HashMap<String, serde_json::Value> {
        let mut map = HashMap::new();
        map.insert(
            "active_sessions".to_string(),
            serde_json::Value::Number(serde_json::Number::from(self.sessions.len())),
        );
        map
    }

    /// Get all sessions.
    pub fn all_sessions(&self) -> Vec<Session> {
        self.sessions.iter().map(|r| r.session.clone()).collect()
    }

    /// Shutdown all sessions.
    ///
    /// 真正终止 cleanup 线程与所有活跃 WS 连接：
    /// 1. 触发 `shutdown_token` 唤醒每个 `handle_websocket` 读循环，使其立刻退出
    ///    `ping_interval` 定时器循环；
    /// 2. 触发 `cleanup_cancel_tx` 让后台 cleanup 线程在 `select!` 取消臂退出；
    /// 3. 先收集并逐条 `close()` 活跃 `SendQueue`（触发 writer 发 Close 帧并退出，
    ///    避免持 DashMap 分片锁跨调用），再清空会话与队列映射表。
    pub async fn shutdown(&self) {
        self.shutdown_token.cancel();
        let _ = self.cleanup_cancel_tx.send(true);
        let queues: Vec<Arc<SendQueue>> = self
            .send_queues
            .iter()
            .map(|entry| Arc::clone(entry.value()))
            .collect();
        for queue in queues {
            queue.close();
        }
        self.sessions.clear();
        self.send_queues.clear();
        tracing::info!("[WebSocket] Session manager shutdown complete");
    }

    /// Start the background cleanup task.
    /// Uses std::thread with an embedded tokio runtime to avoid requiring
    /// a tokio runtime at construction time.
    ///
    /// 两处根修：
    /// 1. 映射走 `Arc::clone` 共享真表（旧 `DashMap::clone` 是深拷贝，
    ///    线程迭代一张永远为空的私有快照，逐出从不落真表）；
    /// 2. 取消经 watch 通道——shutdown send(true) 或 manager drop
    ///    （sender 归还 → `changed()` Err）都会让线程退出并归还映射 Arc。
    ///    线程退出前映射 Arc 由线程持有，Drop 顺序无悬挂。
    fn start_cleanup(&self, cleanup_interval: Duration) {
        let timeout = self.timeout;
        let sessions = Arc::clone(&self.sessions);
        let send_queues = Arc::clone(&self.send_queues);
        let mut cancel_rx = self.cleanup_cancel_tx.subscribe();

        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(_) => return,
            };
            rt.block_on(async move {
                let mut interval = tokio::time::interval(cleanup_interval);
                loop {
                    // 兜底：subscribe 之前已发生的 cancel（shutdown 抢在
                    // 线程首拍之前）也能命中——send 只发生 true 一种取值。
                    if *cancel_rx.borrow() {
                        break;
                    }
                    tokio::select! {
                        _ = interval.tick() => {
                            Self::evict_inactive(&sessions, &send_queues, timeout, Local::now());
                        }
                        // Ok = shutdown 显式取消；Err = manager 已 drop
                        //（sender 归还）。两者都退出，循环不留永续线程。
                        _ = cancel_rx.changed() => {
                            break;
                        }
                    }
                }
            });
        });
    }

    /// 逐出非活跃会话并**关闭其仍存活的发送队列**（返回逐出数）。
    ///
    /// 为什么逐出必须断连：cleanup 的本意是 GC 死连接的残骸，
    /// 但 WS 连接 halves 在 handler 手里——只删映射不断连，会产生僵尸态：
    /// socket 仍活、入站照收（WSAPI 响应走 dispatch 捕获的队列照常送达），
    /// 而一切会话路由的帧（agent 回复 send_to_session / user 回声 / 历史
    /// 响应 / push 推送）在 manager 查表失败后静默丢失。无心跳的客户端
    /// （自动化脚本、第三方集成；dashboard 有 30s 心跳不受影响）静默 1h
    /// 即落入此态且永无自愈路径。关闭 = 发 Close 帧走正常握手 → 前端
    /// onclose 非 1008/4001 自动重连拿新会话，状态重归一致。
    ///
    /// 单独成关联函数：cleanup 循环 300s 一拍，测试等不起，直驱验证。
    fn evict_inactive(
        sessions: &DashMap<String, SessionEntry>,
        send_queues: &DashMap<String, Arc<SendQueue>>,
        timeout: Duration,
        now: DateTime<Local>,
    ) -> usize {
        let mut to_remove = Vec::new();
        for entry in sessions.iter() {
            let inactive_duration = now.signed_duration_since(entry.session.last_active);
            let inactive_secs = inactive_duration.num_seconds();
            if inactive_secs > timeout.as_secs() as i64 {
                to_remove.push(entry.session.id.clone());
            }
        }

        for session_id in &to_remove {
            // 先关队列再删映射：close 触发 Close 帧握手，随 writer 退出
            // hi/lo receiver 被 drop，残余 send()/send_droppable() 诚实报错
            // （不会把帧静默排进无人消费的通道）。
            if let Some(queue) = send_queues.get(session_id) {
                queue.close();
            }
            sessions.remove(session_id);
            send_queues.remove(session_id);
            tracing::info!(session_id = %session_id, "[WebSocket] Removed inactive session (queue closed)");
        }
        to_remove.len()
    }
}

/// Generate a unique session ID (16-char hex from UUID v4).
fn generate_session_id() -> String {
    let id = uuid::Uuid::new_v4().to_string().replace("-", "");
    id[..16].to_string()
}

// Tests

#[cfg(test)]
mod tests;

// (, quality-hardening goal 冲刺 web): stats /
// all_sessions / shutdown / no-queue broadcast arms.
#[cfg(test)]
mod s10b_tests;
