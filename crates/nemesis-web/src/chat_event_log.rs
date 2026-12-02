//! （devtool-upgrade）— per-session WS chat 帧环形缓冲。
//!
//! 与 [`crate::events::EventHub`]（SSE 全局事件流）平行：WS chat 推送帧
//!（`message.chat.receive`）按 session 记录并盖**会话内单调 seq**，
//! `chat.sync {session_id, after_seq}` 断线补拉（useWebSocket 重连点调用）。
//!
//! 存放形态：模块级 `OnceLock`（同款理由——AppState 字面量散布 69 个
//! 测试文件 105 处不可动，加字段是全库爆破；模块级快照保有单一真相源
//! 性质且零爆破半径）。

use parking_lot::Mutex;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::events::EventHub;
use nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX;

/// 每会话保留的最近 chat 帧条数（补拉重放窗口）。
pub const SESSION_REPLAY_CAP: usize = 200;
/// 最多同时跟踪的会话数（防泄漏上界；逐出会话失去补拉能力，
/// `replay_after` 以 gap=true 诚实上报，前端全量刷新兜底）。
const MAX_SESSIONS: usize = 128;

/// 一帧已推送的 chat 消息（`message.chat.receive` 的 data 子集 + seq）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ChatEvent {
    pub seq: u64,
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// HD（顺带修）：记录时刻（后端钟）——chat.sync 重放路径
    /// 前端此前填本地 `new Date()`，补拉消息时间显示为拉取时刻而非真实
    /// 发生时刻。`skip_serializing_if` 兼容：旧条目无此字段，前端回退本地钟。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ts: Option<String>,
    /// 条目类别。`None` = 普通 chat 行（assistant/user
    /// 文本，兼容旧条目与旧测试）；`Some("tool")` = 工具事件——`tool` 字段
    /// 携带完整 push 载荷（ToolStarted/ToolFinished/ModeChanged），chat.sync
    /// 回放时前端据此恢复工具卡（切页/重连/重载后工具流程可）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// `kind = "tool"` 条目的完整工具事件载荷（帧内层 data 原样）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<serde_json::Value>,
    /// 集群续行归属：实际干活的 worker 节点名——chat.sync
    /// 断线补拉重放的帧同样携带「节点 X」徽章。缺省不写键（非集群回复）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_node: Option<String>,
    /// 压缩过程注记（2026-11-09 压缩提示徽标化）：帧的 note_kind——
    /// chat.sync 断线补拉重放时前端同样渲染折叠小徽标（实时与补拉同
    /// 形态）。缺省不写键（普通 chat 行）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note_kind: Option<String>,
    /// 帧占行真相（2026-11-11 行号锚漂移根修）：`Some(bool)` = 帧带
    /// `occupies` 键，chat.sync 补拉重放的前端按同一三态规则计行号锚
    /// （与实时帧一致——补拉与实时对同一 jsonl 的锚必须算出同一个数）；
    /// `None` = 旧规则（user/assistant 占行）。缺省不写键。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occupies: Option<bool>,
}

struct SessionLog {
    next_seq: AtomicU64,
    buf: VecDeque<Arc<ChatEvent>>,
}

/// 会话表 + 插入序（FIFO 逐出用）。map 与 order 始终同键集：
/// 条目唯一移除点是逐出，逐出时两处同步删。
struct SessionTable {
    map: HashMap<String, SessionLog>,
    order: VecDeque<String>,
}

static SESSION_LOGS: OnceLock<Mutex<SessionTable>> = OnceLock::new();

/// EventHub 槽（chat.activity 多端感知信号的数据源）。
/// 模块级 OnceLock——与本文件 SESSION_LOGS 同款理由：AppState 字面量散布
/// 全库不可动，装配期 install 一次、record 路径只读。未安装时静默跳过
/// （单测/无 SSE 场景零开销）。
static EVENT_HUB: OnceLock<Arc<EventHub>> = OnceLock::new();

/// gateway 装配期安装 EventHub（record 即广播 chat.activity）。
pub fn install_event_hub(hub: Arc<EventHub>) {
    let _ = EVENT_HUB.set(hub);
}

/// （集群无人值守硬化）：跨 crate 全局事件发布口——不经
/// AppState（模块级 EVENT_HUB 槽），nemesisbot 侧（board_bus 远程审批
/// 登记/摘除路由）与 crate 内（remote_approval 回源 relay）共用。未安装时
/// 静默跳过（单测/无 SSE 场景零开销，`publish_activity` 同款语义）。
pub fn publish_global_event(event_type: &str, data: serde_json::Value) {
    if let Some(hub) = EVENT_HUB.get() {
        hub.publish(event_type, data);
    }
}

/// 易逝事件全局发布口（`publish_ephemeral` 同语义：seq:0 只投在线订阅者，
/// 不进环形缓冲）。消费方 = selfupdate 下载进度（回放旧进度无意义）。
pub fn publish_global_ephemeral(event_type: &str, data: serde_json::Value) {
    if let Some(hub) = EVENT_HUB.get() {
        hub.publish_ephemeral(event_type, data);
    }
}

/// record 成功后广播多端感知信号：`chat.activity {session_id, seq, kind}`
/// （SSE 全局）。`record_key` 是会话键（`agent:main:session:{sid}`）——信号里
/// 还原裸 sid 与前端 currentId 同域比对；还原不了（连接级键 `web:...`）原样
/// 发，前端匹配不上自然忽略。`kind` 让落后端区分响应方式：`"tool"` → 增量
/// sync 补工具卡（user 行不落环，增量可达）；`"chat"` → 全量刷新兜底。
fn publish_activity(session_key: &str, seq: u64, kind: &str) {
    if let Some(hub) = EVENT_HUB.get() {
        let sid = session_key
            .strip_prefix(WEB_SESSION_KEY_PREFIX)
            .unwrap_or(session_key);
        hub.publish(
            "chat.activity",
            serde_json::json!({ "session_id": sid, "seq": seq, "kind": kind }),
        );
    }
}

fn logs() -> &'static Mutex<SessionTable> {
    SESSION_LOGS.get_or_init(|| {
        Mutex::new(SessionTable {
            map: HashMap::new(),
            order: VecDeque::new(),
        })
    })
}

/// 入环共用点：分配 seq（会话内单调）、插入环形缓冲、FIFO 逐出、广播
/// chat.activity。record 与 record_tool 共用——工具事件与 chat 行落在
/// 同一 seq 序列上，回放按 seq 交错还原真实时序；逐出规则也只有一份。
///
/// `collapse_prev_tool_output`（BUG-20261202-020）：入帧是 ToolOutput
/// 尾窗时先弹出上一帧（若同为 ToolOutput）再入——尾窗是替换式语义
/// （最近 ≤2048 字符全量快照，非增量 append），环内保留多帧零回放价值
/// （前端只消费最新一帧）；不折叠则长 exec（300ms 节流 × 60s ≈ 200 帧）
/// 会把单会话 200 帧环整个刷成尾窗帧，逐出本会话此前全部工具卡——
/// running exec 卡自身被逐出后，重连补拉的尾窗帧在前端无 running 条目
/// 可锚（功能自愈路径自破坏）。同族 ProviderStream 因同款洪泛机制走
/// publish_ephemeral（不入环），本帧因「exec 结束后仍可从环回放最新
/// 尾窗」保留入环，折叠是两种诉求的交点。
fn insert_event(
    session_id: &str,
    role: &str,
    content: &str,
    model: Option<&str>,
    kind: Option<String>,
    tool: Option<serde_json::Value>,
    source_node: Option<&str>,
    note_kind: Option<&str>,
    occupies: Option<bool>,
    collapse_prev_tool_output: bool,
) -> u64 {
    let mut table = logs().lock();
    let created = !table.map.contains_key(session_id);
    let entry = table
        .map
        .entry(session_id.to_string())
        .or_insert_with(|| SessionLog {
            next_seq: AtomicU64::new(0),
            buf: VecDeque::new(),
        });
    let seq = entry.next_seq.fetch_add(1, Ordering::SeqCst) + 1;
    // 折叠在 seq 分配之后、入队之前（同一把锁内原子 peek+pop+push，无
    // 竞态窗口）；被弹帧的 seq 从环上消失——持旧游标的客户端 after < 新
    // seq 照常补到最新尾窗，单调性不受影响。
    if collapse_prev_tool_output
        && entry
            .buf
            .back()
            .map(|e| e.kind.as_deref() == Some("tool") && is_tool_output_payload(e.tool.as_ref()))
            .unwrap_or(false)
    {
        entry.buf.pop_back();
    }
    // is_tool 先于 move 求值：kind 属权随后移入 ChatEvent。
    let is_tool = kind.is_some();
    let event = Arc::new(ChatEvent {
        seq,
        role: role.to_string(),
        content: content.to_string(),
        model: model.map(String::from),
        ts: Some(chrono::Local::now().to_rfc3339()),
        kind,
        tool,
        source_node: source_node.map(String::from),
        note_kind: note_kind.map(String::from),
        occupies,
    });
    entry.buf.push_back(Arc::clone(&event));
    while entry.buf.len() > SESSION_REPLAY_CAP {
        entry.buf.pop_front();
    }
    // 新会话导致超员：逐出**最老插入**且非本会话的条目（FIFO——victim 确定
    // 可推理，最旧的会话最可能已死；被逐会话只是失去补拉能力，客户端
    // after>latest 会拿到 gap 诚实重同步）。
    if created {
        table.order.push_back(session_id.to_string());
        if table.map.len() > MAX_SESSIONS {
            let victim_idx = table
                .order
                .iter()
                .position(|k| k.as_str() != session_id && table.map.contains_key(k.as_str()));
            if let Some(idx) = victim_idx {
                let key = table
                    .order
                    .remove(idx)
                    .expect("idx from position() is valid");
                table.map.remove(&key);
            }
        }
    }
    drop(table); // 广播前放锁：publish 内部可能再取全局资源，不持锁跨调用
    publish_activity(session_id, seq, if is_tool { "tool" } else { "chat" });
    seq
}

/// 记录一帧 chat 推送并返回其 seq（会话内单调，1 起）。
///
/// `occupies`：帧占行真相（行号锚漂移根修）——补拉重放的前端按同一
/// 三态规则计行号锚；None = 旧规则（user/assistant 占行）。
pub fn record(
    session_id: &str,
    role: &str,
    content: &str,
    model: Option<&str>,
    source_node: Option<&str>,
    note_kind: Option<&str>,
    occupies: Option<bool>,
) -> u64 {
    insert_event(
        session_id,
        role,
        content,
        model,
        None,
        None,
        source_node,
        note_kind,
        occupies,
        false,
    )
}

/// 载荷是否为 ToolOutput 尾窗帧（折叠判定；泵传的是 adjacently tagged
/// 整体 `{"kind":"ToolOutput","data":{..}}`，顶层 kind 即判据）。
fn is_tool_output_payload(tool: Option<&serde_json::Value>) -> bool {
    tool.and_then(|t| t.get("kind").and_then(|k| k.as_str())) == Some("ToolOutput")
}

/// 记录一条工具事件（kind="tool"，`tool` 携带完整 push
/// 载荷）。与 `record` 同键空间、同 seq 序列——回放时工具事件与 assistant
/// 行按 seq 交错还原真实时序。返回其 seq。
///
/// ToolOutput 尾窗帧入环前折叠上一帧（BUG-20261202-020，见
/// insert_event 文档）——其余工具事件照常逐帧入环。
pub fn record_tool(session_id: &str, tool: serde_json::Value) -> u64 {
    let collapse = is_tool_output_payload(Some(&tool));
    insert_event(
        session_id,
        "",
        "",
        None,
        Some("tool".to_string()),
        Some(tool),
        None,
        None,
        None,
        collapse,
    )
}

/// 断线补拉：返回 `seq > after` 的帧（时间序，从内部 Arc clone 出）。
///
/// `gap=true` 表示缺口已滑出重放窗口（或会话记录不存在/超前——网关重启
/// 后会话环形为空而客户端持有旧 seq），调用方应提示前端全量刷新兜底。
pub fn replay_after(session_id: &str, after: u64) -> (Vec<ChatEvent>, bool) {
    let table = logs().lock();
    match table.map.get(session_id) {
        // 会话无记录：客户端 from-scratch（after=0）无需补；持旧 seq 即缺口。
        None => (Vec::new(), after > 0),
        Some(session) => {
            let latest = session.next_seq.load(Ordering::SeqCst);
            if after >= latest {
                return (Vec::new(), after > latest);
            }
            let events: Vec<ChatEvent> = session
                .buf
                .iter()
                .filter(|e| e.seq > after)
                .map(|e| (**e).clone())
                .collect();
            let gap = session
                .buf
                .front()
                .is_none_or(|oldest| oldest.seq > after + 1);
            (events, gap)
        }
    }
}

/// （聊天切会话竞态修复）：当前会话环内已分配的最大 seq
/// （无记录 = 0）。`handle_history_request` 在 `read_chat_log` **之后**
/// 采样，随历史响应下发 `last_seq`——前端据此剔除「先于历史快照渲染、
/// 且必然已含于历史批次」的 assistant 实时帧（assistant 入环点在
/// chat_log 落盘之后，「seq ≤ last_seq ⟹ 已落盘」对 assistant 成立；
/// user 行入环早于落盘，不适用——user 重复由前端尾行同文兜底）。
/// 语义与 `replay_after` 的 `latest` 同源：`next_seq` 在 fetch_add 之后
/// 即为最新已分配 seq（`replay_after` 的 `after >= latest` 判追平同款）。
pub fn latest_seq(session_id: &str) -> u64 {
    let table = logs().lock();
    match table.map.get(session_id) {
        None => 0,
        Some(session) => session.next_seq.load(Ordering::SeqCst),
    }
}

/// 会话删除级联摘桶（2026-11-19 删除残留修复）：删除会话后 `chat.sync`
/// 不得再回放该会话的内存环帧——活进程内残留 = 已删会话仍可补拉出内容
/// = 删即不可见破约（I2）。环是易逝缓存（重启即空），但删除到重启之间
/// 的窗口必须清。幂等；未知会话 no-op。map 与 order 同键集不变量：
/// 两处同步删（与 FIFO 逐出同款纪律）。
pub fn evict_session(session_id: &str) {
    let mut table = logs().lock();
    if table.map.remove(session_id).is_some()
        && let Some(pos) = table.order.iter().position(|k| k == session_id)
    {
        table.order.remove(pos);
    }
}

// (BUG-20261126-083) 测试代码独立文件纪律：原内联 `mod test_support { … }`
// 带 pub(crate) 头逃逸 check-inline-tests 旧正则，随门禁加固一并迁独立文件
// （声明式，`crate::chat_event_log::test_support::*` 消费方路径零改动）。
#[cfg(test)]
pub(crate) mod test_support;

#[cfg(test)]
mod tests;
