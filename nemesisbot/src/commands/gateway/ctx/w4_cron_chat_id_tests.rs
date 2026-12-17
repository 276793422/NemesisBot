//! [`crate::commands::gateway::ctx::cron_fire_chat_id`] 单测（BUG-20261119-197
//! 回归锁）：Opt2 实时推送的通道闸。核心断言——非 web 通道不得被
//! `web:<ws_conn_id>` 劫持。

use super::cron_fire_chat_id;

/// web 通道 + 会话绑定在 → Opt2 生效（web:<ws_conn_id> 实时推送）。
#[test]
fn web_channel_with_binding_uses_router_target() {
    let chat_id = cron_fire_chat_id(
        "web",
        "agent:main:session:c1",
        Some("web:ws-42".to_string()),
        Some("@fallback"),
    );
    assert_eq!(chat_id, "web:ws-42");
}

/// web 通道 + 会话无绑定 → 回落 `to`（历史投递，软失败语义既有）。
#[test]
fn web_channel_without_binding_falls_back_to_to() {
    let chat_id = cron_fire_chat_id("web", "agent:main:session:c1", None, Some("web:broadcast"));
    assert_eq!(chat_id, "web:broadcast");
}

/// 核心（BUG-20261119-197）：非 web 通道 + 会话绑定在 → 不得被 Opt2
/// 劫持，恒走 `to`。旧形态无通道闸时本测试红（chat_id 被劫持成
/// "web:ws-42"，telegram 侧投递必败）。
#[test]
fn non_web_channel_is_never_hijacked_by_router_target() {
    let chat_id = cron_fire_chat_id(
        "telegram",
        "agent:main:session:c1",
        Some("web:ws-42".to_string()),
        Some("@user"),
    );
    assert_eq!(chat_id, "@user", "telegram 目标不得被 web tab 绑定劫持");
}

/// 非 web 通道 + 无绑定 → `to`（同 fallback）。
#[test]
fn non_web_channel_without_binding_uses_to() {
    let chat_id = cron_fire_chat_id("discord", "agent:main:session:c1", None, Some("chan-9"));
    assert_eq!(chat_id, "chan-9");
}

/// 空 session_key → 无 Opt2 语义（绑定为 None），恒 `to`。
#[test]
fn empty_session_key_skips_opt2() {
    let chat_id = cron_fire_chat_id("web", "", Some("web:ws-42".to_string()), Some("x"));
    assert_eq!(chat_id, "x");
}

/// `to` 缺失 → broadcast 兜底（BUG-20261217-020 重钉：旧契约「空串
/// fail-soft」把缺陷钉成了形状——空 chat_id 是 WebChannel 硬 ERROR +
/// 回复彻底丢失，不是软失败；broadcast 使回复至少 Dashboard 可见）。
#[test]
fn missing_to_yields_empty_string() {
    let chat_id = cron_fire_chat_id("web", "agent:main:session:c1", None, None);
    assert_eq!(chat_id, "web:broadcast");
}

// ---------------------------------------------------------------------------
// BUG-20261217-020：全空 resolution 兜底 web:broadcast——默认形态任务
// （无 session_key/to/无绑定标签页）此前产出空 chat_id，WebChannel 格式
// 闸硬 ERROR（每火刷屏）且回复彻底丢失（不投递、不落会话历史）。
// ---------------------------------------------------------------------------

/// 默认形态（无 session_key / 无 to / 无绑定）→ broadcast 兜底，
/// 不再产出空 chat_id。
#[test]
fn default_form_empty_resolution_falls_back_to_broadcast() {
    let chat_id = cron_fire_chat_id("web", "", None, None);
    assert_eq!(
        chat_id, "web:broadcast",
        "默认形态任务回复必须可达（Dashboard 在场即可见），不得产空 chat_id"
    );
}

/// 会话绑定态但标签页已关（router None）且无 to → 同兜底（旧形态空串）。
#[test]
fn session_bound_but_unbound_tab_and_no_to_also_broadcast() {
    let chat_id = cron_fire_chat_id("web", "agent:main:session:c1", None, None);
    assert_eq!(chat_id, "web:broadcast");
}

/// 显式 to 仍优先于兜底（已有覆盖，此处钉空兜底不吞显式目标）。
#[test]
fn explicit_to_still_wins_over_broadcast_fallback() {
    let chat_id = cron_fire_chat_id("web", "", None, Some("web:some-tab"));
    assert_eq!(chat_id, "web:some-tab");
}

/// 非 web 通道全空维持空串——各通道自有格式闸，cron 不代行处置
/// （行为不变钉）。
#[test]
fn non_web_empty_resolution_unchanged() {
    let chat_id = cron_fire_chat_id("telegram", "", None, None);
    assert_eq!(chat_id, "");
}
