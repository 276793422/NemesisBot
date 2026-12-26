//! 桌宠对话框：**桌宠进程内的第二个窗口**，挂在桌宠现有事件循环上
//! （winit 的单例约束是「一个进程一个事件循环」，不是「一个循环一个窗口」
//! ——多窗口是同一条循环按 `WindowId` 分发）。窗口与渲染集成在
//! [`crate::chatwin`]（egui-winit 事件胶水 + egui-wgpu 渲染）；本模块只管
//! 对话平面的**共享态 + 纯函数**。
//!
//! 形态史（2026-12-21 ～ 12-22 三次）：子进程 `desktop-pet.exe --chat` →
//! 宿主 spawn `nemesisbot --chat` 子进程 → **进程内窗口**（用户拍板：唤出
//! 只起一个桌宠子进程，对话框由桌宠进程自己弹出）。子进程形态的根因是把
//! 「进程内第二事件循环 panic」误当成「进程内不能有第二个窗口」。
//!
//! 共享态 [`CORE`](fn@lock_core)：对话历史 / 待回复位 / 开合期望位，主线程
//! 两处读写——窗口 UI（[`crate::chatwin`]）与命令排水
//! （[`App::drain_lines`](crate::app::App)）。
//!
//! 数据面（零 TCP 自环——对话框与行协议服务同进程，直接函数调用）：
//! - 上行：对话窗输入 → [`send_msg`] → [`server::notify_chat_message`] 广播
//!   给在线客户端（desktoppet 通道订阅后转发进总线）；
//! - 下行：通道 `{"action":"chat_show","text":..}` → 命令排水拦截 →
//!   [`push_reply`] 入史 + 头顶气泡；
//! - 在线态：状态条每帧直读 [`crate::ws_link::link_online`]（B2 起统一
//!   通道反连 auth 面是唯一真相源）。
//!
//! 显隐：期望位是单一真相源——双击桌宠/右键菜单「对话」[`toggle`] 翻位，
//! 关闭钮（X）/「隐藏」钮 [`close`] 落 false；主线程 `chat_service` 每圈
//! 拿真实窗口句柄对齐可见性（winit `set_visible`，不经 egui 帧——隐藏窗口
//! 在 winit 0.30 下不跑帧，egui ViewportCommand 在隐藏态是死路，活体验收
//! 实录）。窗口**首次呼出才创建、建即显示**，不存在「隐藏拉起再显示」的
//! 闪现竞窗（子进程时代 `with_visible(false)` 不可靠、窗口在屏 0.26s 才被
//! SW_HIDE 补刀——用户感知为「闪了一下」——的根治）；关闭只隐藏不销毁，
//! 历史/字体/渲染上下文全保留。
//!
//! 历史上限 200 条进程内存（见 [`HISTORY_CAP`]），不落盘——桌宠进程退出
//! 即失。

use std::sync::{Mutex, MutexGuard};

use crate::server;

/// 对话框共享态（[`CORE`] 的载荷）
pub(crate) struct ChatCore {
    /// 对话历史（User/Bot 交替，不严格）
    pub history: Vec<Entry>,
    /// 已发送未回复（「…」指示）
    pub awaiting: bool,
    /// 开合期望位（单一真相源：true = 用户要看到对话窗）
    pub want_open: bool,
}

/// 对话框共享态（进程级；主线程 UI 与命令排水共用）
static CORE: Mutex<ChatCore> = Mutex::new(ChatCore {
    history: Vec::new(),
    awaiting: false,
    want_open: false,
});

/// 对话历史条数上限
pub(crate) const HISTORY_CAP: usize = 200;
/// 隐藏态头顶气泡的首行截断宽度（字符数，中文安全）
pub(crate) const BUBBLE_MAX_CHARS: usize = 40;

/// 对话方角色
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    User,
    Bot,
}

/// 一条对话记录
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub role: Role,
    pub text: String,
}

/// 取共享态锁（中毒恢复——锁内只有纯内存操作，中毒不应传染）
pub(crate) fn lock_core() -> MutexGuard<'static, ChatCore> {
    CORE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 对话框期望可见性（诊断日志读；头顶气泡已无条件冒，不再按它裁决）
pub(crate) fn is_visible() -> bool {
    lock_core().want_open
}

/// 对话窗开合期望位（主线程 `chat_service` 每圈读它对齐窗口）
pub(crate) fn want_open() -> bool {
    lock_core().want_open
}

/// 呼出/收起对话框（双击桌宠/右键菜单「对话」）：翻期望位
pub(crate) fn toggle() {
    let next = !want_open();
    lock_core().want_open = next;
    crate::log::info(&format!("[diag] chat toggle -> want_open={next}"));
}

/// 收起对话框（关闭钮 X / 「隐藏」钮）：期望位落 false。只隐藏不销毁——
/// 历史与渲染上下文全保留，再次呼出零延迟。
pub(crate) fn close() {
    lock_core().want_open = false;
}

/// 历史入列（纯函数：裁旧 + 追加）
pub(crate) fn push_entry(history: &mut Vec<Entry>, role: Role, text: &str, cap: usize) {
    history.push(Entry {
        role,
        text: text.to_string(),
    });
    trim_history(history, cap);
}

/// 输入归一：去首尾空白，空白输入 = None（不发）
pub(crate) fn user_line(input: &str) -> Option<&str> {
    let text = input.trim();
    (!text.is_empty()).then_some(text)
}

/// 发送一条用户输入：本地立刻入列 + 置待回复位 + 广播给在线客户端
/// （desktoppet 通道订阅后转发进总线）。空白输入不发，返回 false。
/// 通道不在线时消息无人接收（状态条有诚实提示）——与子进程时代一致，
/// 不做本地排队。
pub(crate) fn send_msg(input: &str) -> bool {
    let Some(text) = user_line(input) else {
        return false;
    };
    {
        let mut c = lock_core();
        push_entry(&mut c.history, Role::User, text, HISTORY_CAP);
        c.awaiting = true;
    }
    server::notify_chat_message(text);
    true
}

/// bot 回复入史（命令排水 `chat_show` 臂调用）+ 清待回复位
pub(crate) fn push_reply(text: &str) {
    let mut c = lock_core();
    push_entry(&mut c.history, Role::Bot, text, HISTORY_CAP);
    c.awaiting = false;
}

// ---------------- 纯函数（供测试与主线程拦截共用） ----------------

/// 对话平面行分类——命令排水拦截的单一裁决点。
/// 这几类行不是精灵动作，不进引擎动作表（桌宠工具面词汇不受影响）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChatLine {
    /// 通道下行的 bot 回复（`{"action":"chat_show","text":..}`）
    ShowReply(String),
    /// 外部客户端的对话上行（`{"event":"chat","text":..}`——FFI/MCP/测试
    /// 注入；对话窗自身输入不经行协议，直接走 [`send_msg`]）
    UpstreamChat(String),
    /// 通道在线态探测（`{"action":"chat_status"}`）
    StatusQuery,
}

/// 分类一行；非对话平面返回 None（归引擎处理）。
pub(crate) fn classify(line: &str) -> Option<ChatLine> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return None;
    };
    let action = v.get("action").and_then(|a| a.as_str());
    let event = v.get("event").and_then(|e| e.as_str());
    if action == Some("chat_show") {
        let text = v.get("text").and_then(|t| t.as_str())?;
        return Some(ChatLine::ShowReply(text.to_string()));
    }
    if event == Some("chat") {
        let text = v.get("text").and_then(|t| t.as_str())?;
        return Some(ChatLine::UpstreamChat(text.to_string()));
    }
    if action == Some("chat_status") {
        return Some(ChatLine::StatusQuery);
    }
    None
}

/// chat_status 应答（通道在线态现读统一通道反连镜像——B2 起行协议通道
/// 握手零消费方，`server::CHANNELS` 恒 0）
pub(crate) fn chat_status_response() -> String {
    serde_json::json!({
        "ok": true,
        "channel_online": crate::ws_link::link_online(),
    })
    .to_string()
}

/// 隐藏态气泡文本：首行预览（中文安全）。首行字符截断或后续行被丢弃时
/// 补省略号；行数超上限的省略号由 bubble::compose 统一补（单一真相源），
/// 此处尾部已是 … 时 compose 不重复加。
pub(crate) fn bubble_preview(text: &str, max_chars: usize) -> String {
    let first = text.lines().next().unwrap_or("");
    let more_lines = text.lines().count() > 1;
    let truncated = first.chars().count() > max_chars;
    let mut out: String = first.chars().take(max_chars).collect();
    if truncated || more_lines {
        out.push('…');
    }
    out
}

/// 历史裁旧：超上限从头丢弃
pub(crate) fn trim_history(history: &mut Vec<Entry>, cap: usize) {
    while history.len() > cap {
        history.remove(0);
    }
}

// ---------------- 测试 ----------------

#[cfg(test)]
mod tests;
