//! 会话域（域收敛批0 2026-12-11）：统计/清扫/排干件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// broadcast 事件收尾排干（Lagged 穿透）—— NDJSON 与 ACP update
/// 泵共用的统一定义。
pub(crate) mod event_drain;

/// logs 五族统一 TTL 清扫器——session_logs
/// / boundary / request_logs / terminal / event_ledger 按 `config.logs.ttl`
/// 逐族保留天数清扫（0=族关），启动扫一次 + 每 6h 一拍，每族每拍限量。
pub(crate) mod logs_sweeper;

/// 残留会话组归档提示 sweep——灰组（项目已移除）/ inactive 组
/// （注册表在、项目目录消失）纯扫描 + 报告（logs/maintenance/
/// session-groups.json），零删除（会话是用户数据），启动扫一次 + 每 6h 一拍。
pub(crate) mod session_group_sweeper;

/// 会话执行统计聚合器（事件泵 + loop sink + 读侧）。
pub(crate) mod session_stats;
