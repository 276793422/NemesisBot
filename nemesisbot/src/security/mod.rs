//! 安全域（域收敛批0 2026-12-11）：装配/校准/处置/验证策略/凭据/加密件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// 5.3b 常态化内容安全巡检（批 5 2026-12-06）：gateway 装配期 spawn 周期
/// 任务——内置题库（content_safety::bank）逐题喂出站审查漏斗（直调
/// `review_outbound_with`，不经 agent 侧包装、不推进惩戒台账/审计链），
/// 逐域命中面统计落 `logs/content_safety_patrol/` 台账。排程间隔
/// `content_safety.patrol_interval_secs`（缺省 86400，0=关）。security ×
/// compliance 双闸（批 0 编译裁剪）：消费 SecurityPlugin（security）+
/// content_safety 漏斗（compliance）。
#[cfg(all(feature = "security", feature = "compliance"))]
pub(crate) mod content_safety_patrol;

/// （凭据 vault）：凭据索要卡 broker——值不 transit 通道。
/// 门控随 vault_runtime（security feature off = 无 vault 可落，卡片无意义；
/// 触发点槽空走原错误路径零回归）。
#[cfg(feature = "security")]
pub(crate) mod credential_broker;

/// （引入）：安全校准——规则层 × guardian LLM
/// 二审一致性标定（`security calibrate`；样本永不执行、报告不改配置）。
/// 消费 nemesis-security 的 pipeline/guardian（security feature 门控面），
/// 与 commands::security 同闸。
#[cfg(feature = "security")]
pub(crate) mod security_calibrate;

/// 处置联动执行器（批一）：#53 安全事件流 pre-rule tap 消费面——
/// 窗口阈值判定 + 四动作（看板评论/worker 暂停派发/自动禁插件/自动禁
/// 技能）+ 审计留痕 + 集群 pause/resume RPC handler 构造。缺省全关。
/// security × compliance 双闸（批 0 编译裁剪 2026-12-06）：消费
/// SecurityPlugin（security）+ alert/baseline/behavior 增强面（compliance）。
#[cfg(all(feature = "security", feature = "compliance"))]
pub(crate) mod security_response;

/// SecurityPlugin 构造统一定义（gateway /
/// headless `run` 共用，安全 9 层在无端口形态不降级）。
pub(crate) mod security_setup;

/// 静态加密（批二）装配点：`security.storage_encryption` 配置 →
/// DEK provision（vault:storage/<component>）+ provider 注册。security ×
/// compliance 双闸（批 0 编译裁剪 2026-12-06）：vault 宿主（security）+
/// nemesis-utils::storage_enc 真实现（compliance；utils 侧裁剪态以 no-op
/// stub 顶替，明文照旧）。
#[cfg(all(feature = "security", feature = "compliance"))]
pub(crate) mod storage_enc_setup;

/// vault（计划）：进程级 `vault:<alias>` 解析器注入。
/// 门控随 nemesis-security（security feature off 时 `vault:` 引用诚实报
/// "解析器未安装"，明文/env/yaml 链路不受影响）。
#[cfg(feature = "security")]
pub(crate) mod vault_runtime;

/// 签名验证三态裁决：resolve_mode 统一定义
/// + 启动自验单一入口（Cli::parse 后调，enforce 失败 exit 86）+ StartCheck
/// 快照（gateway 审计链 / WSAPI status / 前端徽标数据源）。
pub(crate) mod verify_policy;
