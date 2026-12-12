//! 邮件域（域收敛批0 2026-12-11）：agent 工具/通知钩子/告警出口件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// 邮件通知钩子（B3 消费点静态槽：estop 急停通知 + board 预算熔断通知；
/// config.mail.json notify 段白名单驱动，缺省静默）。
pub(crate) mod mail_notify;

/// 安全告警 mail 出口（拦截处置闭环批2）：alert hub "mail" 出口——告警
/// 事件直写 mail 插件档案库（security 分库 .eml，与框架无关且框架无法
/// 抹除的证据面）；handle 缺席静默跳过，热装载后自动生效。随 security
/// feature 裁剪（出口唯一装配点在 services.rs security 闸内）。
#[cfg(feature = "security")]
pub(crate) mod gateway_alert_mail;

/// `mail` agent 工具（B4：单工具三 action send/list/read——无 delete，
/// schema 层面不存在；min_tier=normal 双闸；handle 缺席 = 不注册）。
#[cfg(feature = "mail")]
pub(crate) mod mail_tool;
