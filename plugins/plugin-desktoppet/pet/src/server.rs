//! 桌宠侧的命令分发与事件广播内核（B3 起：行协议 TCP 服务已退役）。
//!
//! 历史形态：本模块曾承载本地 TCP JSON 服务（127.0.0.1 动态端口 + 控制台/
//! 通道/监督者握手 + 端口文件发现）。B2 起对话流量归统一通道反连
//! （`ws_link.rs` 直连 gateway /ws），B3 随「桌宠统一通道反连改造」把 TCP
//! 监听面、hello 握手、端口文件、控制台进程与属主绑定整体退役——统一通道
//! 成为桌宠对外的唯一命令/事件面。
//!
//! 保留的活器官（[`crate::ws_link`] 依赖）：
//! - [`LineReq`]：一条命令请求 + 回应通道（app 侧处理后经它同步返回）。
//!   下行命令（统一通道反连 / MCP / FFI）全部经同一入口进引擎，引擎与
//!   对话窗对「帧从哪条连接来」无感。
//! - 事件广播表（[`subscribe_events`]/[`notify_chat_message`] 等）：pet 侧
//!   事件流（对话上行/回复/动作 start-done）广播给订阅方；统一通道反连
//!   线程订阅后把 `{"event":..}` 帧经 WS 上行给网关（gateway 侧只认
//!   `event:"chat"` 进总线）。
//! - 监督者租约装配（[`spawn`]）：托管形态带失去监督者自退动作
//!   （[`lost_supervisor_exit`]）；B2 起租约挂反连 auth 面（auth 成功 =
//!   `supervisor_connected`，serve 终态归还）。
//!
//! 对话平面走事件广播（不经引擎）：对话窗输入 → `{"event":"chat","text",..}`
//! 广播；通道下行的 bot 回复经 `LineReq` 的 `chat_show` 进引擎后
//! `{"event":"chat_reply",..}` 广播（对话窗入史，同进程直调）。裁决集中在
//! `chat.rs::classify`。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, Mutex as SyncMutex};
use std::time::Duration;

use crate::managed::Lease;
use crate::skins::{Appearance, PartColors};

/// 在线的订阅方注册表（pet → 订阅方推送 `{"event":..}` 帧用）
static EVENT_CLIENTS: SyncMutex<Vec<(u64, Sender<String>)>> = SyncMutex::new(Vec::new());
/// 测试专用：进程级广播注册表意味着所有触发广播的用例彼此互斥
/// （managed 与 chat 两族测试共享——串行约定见 managed/tests.rs 头注释）
#[cfg(test)]
pub(crate) static EVENT_BROADCAST_LOCK: Mutex<()> = Mutex::new(());
static NEXT_CONN: AtomicU64 = AtomicU64::new(1);
/// chat 事件序号（进程级单调递增；对话上行/回复下行共用，供下游排序与排障）
static CHAT_SEQ: AtomicU64 = AtomicU64::new(1);

/// chat 事件广播：用户在对话窗输入（统一通道反连订阅后转发进总线）。
/// `{"event":"chat","text":..,"seq":N}`。
pub fn notify_chat_message(text: &str) {
    let seq = CHAT_SEQ.fetch_add(1, Ordering::Relaxed);
    let msg = serde_json::json!({"event": "chat", "text": text, "seq": seq}).to_string() + "\n";
    let mut clients = EVENT_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    clients.retain(|(_, tx)| tx.send(msg.clone()).is_ok());
}

/// chat_reply 事件广播：通道下行的 bot 回复。对话窗自己不经这条广播入史
/// （同进程直接 [`crate::chat::push_reply`]）——广播面向其余在线订阅方
/// （测试探针的订阅显示）。
/// `{"event":"chat_reply","text":..,"seq":N}`。
pub fn notify_chat_reply(text: &str) {
    let seq = CHAT_SEQ.fetch_add(1, Ordering::Relaxed);
    let msg =
        serde_json::json!({"event": "chat_reply", "text": text, "seq": seq}).to_string() + "\n";
    let mut clients = EVENT_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    clients.retain(|(_, tx)| tx.send(msg.clone()).is_ok());
}

/// 动作事件推送：组合动作 start/done 广播给所有在线订阅方（AI Agent 用来
/// 订阅"动作何时结束"而不是轮询 queue）。
pub fn notify_action(name: &str, phase: &str) {
    let msg =
        serde_json::json!({"event": "action", "name": name, "phase": phase}).to_string() + "\n";
    let mut clients = EVENT_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    clients.retain(|(_, tx)| tx.send(msg.clone()).is_ok());
}

/// 订阅进程级事件广播（统一通道反连 [`crate::ws_link`] 用：把 `{"event":..}`
/// 帧经 WS 上行给网关）。返回 `(订阅 id, 接收端)`；接收端存活期间
/// [`notify_chat_message`] 等各广播每条投递一份，帧文本带尾 `\n`（上行前
/// 由订阅方剥）。退订走 [`unsubscribe_events`]（或丢弃接收端——下一次广播
/// send 失败时注册表顺手摘除）。
pub(crate) fn subscribe_events() -> (u64, Receiver<String>) {
    let id = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = std::sync::mpsc::channel();
    EVENT_CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((id, tx));
    (id, rx)
}

/// 退订事件广播（[`subscribe_events`] 的对称收尾；未知 id = no-op）。
pub(crate) fn unsubscribe_events(id: u64) {
    EVENT_CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(cid, _)| *cid != id);
}

/// 测试专用：广播注册表跨用例残留归零（进程级静态，用例自带归零纪律）。
#[cfg(test)]
pub(crate) fn event_clients_reset_for_tests() {
    EVENT_CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// 一条命令请求 + 回应通道（app 侧处理后经它同步返回）
pub struct LineReq(pub String, pub Sender<String>);

/// 桌宠共享设置（引擎的 config_get/config_set 落点）
pub struct Shared {
    pub scheme: usize,
    pub scale: f32,
    pub anim_speed: f32,
    pub auto_roam: bool,
    /// AI 自主模式：LLM 放养（引擎空闲时自己散步做动作），false = 只听命令
    pub autonomy: bool,
    pub gravity: bool,
    pub follow: bool,
    /// 音效开关（跳舞合成鼓点）；默认关闭
    pub sound: bool,
    /// 全局穿透：窗口对一切点击透明（含人物本体），点击全落桌面。
    /// B3 起控制台与热键退役，穿透的出口 = gateway 侧 desktoppet 工具面
    /// （`desktoppet.act` 的 config_set）——托管形态下 gateway 死 = pet 自退
    /// （租约语义），穿透态随进程消失；进程活着但 gateway 不可达的窗口期
    /// 开启穿透会失去本地点击面，注记为已知边界。
    pub click_through: bool,
    /// 总在最前：窗口置顶不被其他窗口遮挡（默认开=历史行为）。
    pub always_on_top: bool,
    /// 开机自启（HKCU Run 键；config_set 时写入/删除，不随启动回写）
    pub auto_run: bool,
    /// 桌宠下行通知：App 帧循环取出显示为气泡（拒绝操作等一次性提示）
    pub toast: Option<String>,
    /// 自定义步行范围（逻辑像素 x,y,w,h）；None = 全屏
    pub roam_area: Option<[f32; 4]>,
    pub colors: PartColors,
    pub appearance: Appearance,
    pub quit: bool,
    /// DLL 暂停态：窗口移出屏幕、行为冻结
    pub stopped: bool,
    /// 桌宠 → 订阅方的状态摘要
    pub status: String,
}

impl Default for Shared {
    fn default() -> Self {
        let s0 = &crate::skins::SCHEMES[0];
        Self {
            scheme: 0,
            scale: 1.0,
            anim_speed: 1.0,
            auto_roam: false,
            autonomy: false,
            gravity: false,
            follow: true,
            sound: false,
            click_through: false,
            always_on_top: true,
            auto_run: false,
            toast: None,
            roam_area: None,
            colors: s0.colors,
            appearance: s0.appearance,
            quit: false,
            stopped: false,
            status: "待机（AI 遥控模式）".into(),
        }
    }
}

/// 生产入口：装配租约（托管形态带失去监督者自退动作）并武装。B3 起 TCP
/// 监听与控制台呼出退役，这里只剩租约一件事；租约交统一通道反连线程
/// （`ws_link.rs`）：B2 起监督者租约挂反连 auth 面（auth 成功 =
/// `supervisor_connected`，serve 终态归还）。
pub fn spawn(shared: Arc<Mutex<Shared>>) -> Arc<Lease> {
    let lease = if crate::managed::is_managed() {
        let sh = shared.clone();
        Lease::managed(
            crate::managed::DEFAULT_ZERO_AFTER,
            crate::managed::DEFAULT_FIRST_AFTER,
            Box::new(move || lost_supervisor_exit(&sh)),
        )
    } else {
        Lease::standalone()
    };
    lease.arm();
    lease
}

/// 托管形态失去监督者：置退出位 + 标记 lost（[`crate::managed::mark_lost`]，
/// 供进程内诊断面查询），随后由退出兜底线程带走进程。
fn lost_supervisor_exit(shared: &Arc<Mutex<Shared>>) {
    crate::log::error("托管形态失去监督者（在线监督者归零超时），桌宠自退");
    shared.lock().unwrap_or_else(|e| e.into_inner()).quit = true;
    crate::managed::mark_lost();
    // 锁屏/睡眠挂起态事件循环不轮询 quit 位（见 app.rs about_to_wait）：
    // 2 秒后进程还在就兜底退出。配置与自定义动作按变更即时落盘，不丢。
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(0);
    });
}
