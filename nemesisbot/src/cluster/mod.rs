//! 集群域（域收敛批0 2026-12-11）：cluster agent/服务/请求日志/桥接/远端审批件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// 反向桥客户端（goal：节点显示名 + 反向桥与多设备汇聚，一期）：
/// 出站连远端中继、hello 握手、退避重连、conn 泵（本机 web server 字节流
/// 搬运）、access_check 比对。旁路——任何失败不影响本机 dashboard。
pub(crate) mod bridge_client;

/// 桥集群身份注册（goal 二期，hub 侧）：桥 hello 集群身份事件 →
/// registry 同权注册 / Offline（依赖 nemesis_cluster，随 feature 门控）。
/// `--relay` 纯中继不注入（只转发不注册边界不动）。
#[cfg(feature = "cluster")]
pub(crate) mod bridge_cluster;

#[cfg(feature = "cluster")]
pub(crate) mod bridge_rpc;

#[cfg(feature = "cluster")]
pub(crate) mod cluster_agent;

#[cfg(feature = "cluster")]
pub(crate) mod cluster_request_logger_observer;

#[cfg(feature = "cluster")]
pub(crate) mod cluster_service;

/// （集群无人值守硬化）：跨节点批复桥 worker 侧（ask 上行
/// 登记/摘除上行 + Dashboard responder 装饰器）。双门：消费方全在
/// gateway 的 security cfg 装配块（web_mgr 在手处）+ 依赖 cluster。
#[cfg(all(feature = "cluster", feature = "security"))]
pub(crate) mod remote_approval;

#[cfg(test)]
pub(crate) mod bridge_client_tests;
