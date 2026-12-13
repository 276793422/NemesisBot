//! 安全告警 mail 出口（2026-12-04 拦截处置闭环批2）。
//!
//! 用户三原则第 2 条：拦截事件必须可观测，且 mail 插件在场时**必须**
//! 写一封邮件做记录——.eml 档案是与框架无关、框架无法抹除的证据面
//! （不经网络、不经 agent 工具面，审批/estop/文件清理都够不到 maildir
//! 分库）。出口经 alert hub `register_outlet("mail", ...)` 注册（gateway
//! services 装配，security feature 闸内）；`MailPluginHandle::record`
//! 直写 maildir 分库 `security`。
//!
//! - handle 缺席（总闸关/DLL 缺席/装载失败）= 静默跳过（mail 不在则
//!   不记 mail；jsonl/SSE/webhook 出口不受影响）。静态槽每次派发时
//!   读取——热装载成功后自动开始记录，无需重启。
//! - record 失败 = 单条 warn 尽力而为（notify 钩子同款：不阻塞不重试）。
//! - 去重：message_id 用事件 ts_ms 构造——同事件重放不会重复入档
//!   （store.record 按 message_id 去重）。
//!
//! 已知边界：出口闭包在 alert hub 派发线程上同步执行（record 是本地
//! maildir append，毫秒级；cooldown 60s + budget 20/min 已把频率压到
//! 每分钟两位数，不做异步化）。测试进程无 DLL → deliver 恒走缺席臂。

// 唯一生产消费点在 services.rs 的 compliance 双闸 cfg 块内
//（`#[cfg(all(feature = "security", feature = "compliance"))]`，compliance
// 非默认 feature）——裸 check 下整块编出，本模块三件全死码。cfg_attr 与
// wire_doom_director_hook 同款先例：compliance 关 = allow，开 = 正常 lint。
#![cfg_attr(
    not(all(feature = "security", feature = "compliance")),
    allow(dead_code)
)]

use nemesis_security::SecurityAlertEvent;

/// 告警档案专用分库（与默认主库隔离；MailboxView stats 分库卡可见）。
pub(crate) const ALERT_MAILBOX: &str = "security";

/// 构造 record meta（纯函数，单测锚点）。meta 契约见 plugin-mail
/// store.rs `MailStore::record`：mailbox/from/to/subject/message_id/date/body
/// （date 缺省 = 插件侧 now RFC2822，不传）。
fn record_meta(event: &SecurityAlertEvent) -> serde_json::Value {
    serde_json::json!({
        "mailbox": ALERT_MAILBOX,
        "from": "security-alert@nemesisbot.local",
        "to": "ops@nemesisbot.local",
        // subject 携级别/类型/摘要原文——summary = "{policy}: {reason}"
        // （层标识 + 理由原文都在），级别与事件类型补齐信封语义。
        "subject": format!("[{}] {}: {}", event.level, event.kind, event.summary),
        "message_id": format!("security-alert.{}@nemesisbot.local", event.ts_ms),
        "body": serde_json::to_string_pretty(event).unwrap_or_default(),
    })
}

/// 出口投递（alert hub 派发线程上同步执行）。
pub(crate) fn deliver(event: &SecurityAlertEvent) {
    let Some(handle) = crate::plugins::mail_plugin_loader::plugin_handle() else {
        return; // 插件缺席 = 静默跳过（三原则：mail 不在则不记 mail）
    };
    let meta = record_meta(event);
    if let Err(e) = handle.record(&meta.to_string()) {
        tracing::warn!("[security-alert] mail outlet record failed: {e}");
    }
}

#[cfg(test)]
mod tests;
