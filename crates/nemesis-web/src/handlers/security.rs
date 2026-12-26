//! Security handler（批 0 编译裁剪双闸模块，2026-12-06）：
//! - `security` 射程：8 层底座命令段（config/audit/stats/approvals/
//!   eval_rules/session_allow/signature/overview 聚合/exec_deny/level）；
//! - `compliance` 射程：W1-W6 增强命令段（prompt_eval/response/
//!   baseline/behavior/user_behavior/endpoint/residency）。
//!
//! 裁剪态 = 对应命令退出 commands() 清单与 handle_cmd 分派（L1 注册表
//! /wsapi 文档闸联动）；模块本体在任一 feature 开启时注册。

use crate::handlers::{require_home, require_workspace};
use crate::ws_router::{ModuleHandler, RequestContext};
// 会话键推导公式常量——仅 security 射程（session_allow 族）消费。
#[cfg(feature = "security")]
use nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX;
// `Path` 只被 security 射程命令消费（compliance-only 组合下 unused
// import——批 0 四组合矩阵实捕）。
#[cfg(feature = "security")]
use std::path::Path;
use std::path::PathBuf;
// 头部运行时态槽族（approval_auto/session_allow_all）随 security 射程
// 进出——compliance-only 组合下无 8 层 auditor，槽族整体缺席。
#[cfg(feature = "security")]
use std::sync::Arc;

/// 免打扰运行时态槽（Part 2，editor.rs 同款依赖方向：
/// `ApprovalAutoApproveState` 本体在 nemesis-security，gateway 装配处
/// `install_auto_approve` 注入，本 handler `approvals.status` 读 +
/// `config.save` 热翻——统一定义 Arc；config.security.json 是持久真相源）。
#[cfg(feature = "security")]
static APPROVAL_AUTO: std::sync::RwLock<
    Option<Arc<nemesis_security::approval_auto::ApprovalAutoApproveState>>,
> = std::sync::RwLock::new(None);

/// gateway 装配处（security_setup.rs）调用；未注入 = headless/降级形态，
/// `approvals.status` 返回 `injected: false`（前端展示「未装配」不误判）。
#[cfg(feature = "security")]
pub fn install_auto_approve(state: Arc<nemesis_security::approval_auto::ApprovalAutoApproveState>) {
    *APPROVAL_AUTO
        .write()
        .expect("approval auto state lock poisoned") = Some(state);
}

/// 全局槽只读访问（question broker 等 nemesisbot 侧消费方复用同一 Arc；
/// editor.rs 依赖方向同款）。未注入 = `None`。
#[cfg(feature = "security")]
pub fn approval_auto_state()
-> Option<Arc<nemesis_security::approval_auto::ApprovalAutoApproveState>> {
    APPROVAL_AUTO
        .read()
        .expect("approval auto state lock poisoned")
        .clone()
}

/// 槽置换口（仅测试，editor.rs `set_editor_access_for_test` 同款）：
/// None = 恢复未装配形态。
#[cfg(all(test, feature = "security"))]
pub(crate) fn set_approval_auto_for_test(
    state: Option<Arc<nemesis_security::approval_auto::ApprovalAutoApproveState>>,
) {
    *APPROVAL_AUTO
        .write()
        .expect("approval auto state lock poisoned") = state;
}

/// 槽触碰类测试的共享串行锁（editor.rs EDITOR_TEST_LOCK 同款纪律——
/// 进程级槽是共享态，并行测试互相置换会 flake）。
#[cfg(all(test, feature = "security"))]
pub(crate) static APPROVAL_AUTO_TEST_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

#[cfg(feature = "security")]
fn approval_auto() -> Option<Arc<nemesis_security::approval_auto::ApprovalAutoApproveState>> {
    approval_auto_state()
}

/// 会话级全部放行运行时态槽（长任务，approval_auto
/// 同款双注入：gateway 装配处 `install_session_allow_all` 注入，本 handler
/// `session_allow`/`session_allow_status` 读写——统一定义 Arc；持久真相源
/// = 会话 sidecar `allow_all` 字段，set 时双写内存 + sidecar）。
#[cfg(feature = "security")]
static SESSION_ALLOW_ALL: std::sync::RwLock<
    Option<Arc<nemesis_security::session_allow_all::SessionAllowAllState>>,
> = std::sync::RwLock::new(None);

/// gateway 装配处（security_setup.rs）调用；未注入 = headless/降级形态，
/// `session_allow*` 返回 `injected: false`（前端展示「未装配」不误判）。
#[cfg(feature = "security")]
pub fn install_session_allow_all(
    state: Arc<nemesis_security::session_allow_all::SessionAllowAllState>,
) {
    *SESSION_ALLOW_ALL
        .write()
        .expect("session allow-all state lock poisoned") = Some(state);
}

/// 槽置换口（仅测试，set_approval_auto_for_test 同款）。
#[cfg(all(test, feature = "security"))]
pub(crate) fn set_session_allow_all_for_test(
    state: Option<Arc<nemesis_security::session_allow_all::SessionAllowAllState>>,
) {
    *SESSION_ALLOW_ALL
        .write()
        .expect("session allow-all state lock poisoned") = state;
}

/// 槽触碰类测试的共享串行锁（APPROVAL_AUTO_TEST_LOCK 同款纪律）。
/// 用 tokio Mutex 而非 parking_lot：异步用例持锁跨 await（tokio::test 单线程
/// 串行执行，无竞争），sync guard 跨 await 会撞 clippy await_holding_lock。
#[cfg(all(test, feature = "security"))]
pub(crate) static SESSION_ALLOW_ALL_TEST_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

/// 内存裁决与 sidecar 持久半边的串行锁：`state.set` 与
/// `write_session_allow_all` 必须相邻原子——快速开/关交错时，若无此锁，
/// 「后发的 disable 先写盘、先发的 enable 后写盘」会让内存终值=关而磁盘
/// 终值=开（重启恢复出放行）。parking_lot 同步锁：handler 全同步（fs 写），
/// 无 await 点。
#[cfg(feature = "security")]
static SESSION_ALLOW_PERSIST_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// 槽读取口。pub：资源盘点装配点（nemesisbot post_agent）取同一 Arc 构造
/// SessionAllowProvider——盘点与 auditor / security handler 三方共享同一
/// 运行时态（approval_auto() getter 同款先例）。
#[cfg(feature = "security")]
pub fn session_allow_all_state()
-> Option<Arc<nemesis_security::session_allow_all::SessionAllowAllState>> {
    SESSION_ALLOW_ALL
        .read()
        .expect("session allow-all state lock poisoned")
        .clone()
}

/// 当前全部启用中的会话键（sessions.list 投影用；未注入 = 空集）。
#[cfg(feature = "security")]
pub(crate) fn session_allow_enabled_keys() -> std::collections::HashSet<String> {
    session_allow_all_state()
        .map(|s| s.enabled_keys().into_iter().collect())
        .unwrap_or_default()
}

/// 会话键推导（chat.rs:61-63 `chat.sync` 同一公式——**字节一致是硬契约**：
/// 两处口径不一致 = 开关静默不命中）。入参是前端持有的 session_id
///（sessions.list 行 `id` 字段）。
#[cfg(feature = "security")]
fn derive_session_key(session_id: &str) -> String {
    format!(
        "{}{}",
        WEB_SESSION_KEY_PREFIX,
        nemesis_agent::session::SessionStore::sanitize_session_id(session_id)
    )
}

/// security 射程命令清单（8 层底座段；`commands()` 消费，顺序保留历史
/// commands() 排序——清单语义无序，仅稳定输出）。
#[cfg(feature = "security")]
const SECURITY_SCOPE_CMDS: &[&str] = &[
    "config.get",
    "config.save",
    "audit",
    "stats",
    "approvals.list",
    "approvals.clear",
    "approvals.add",
    "approvals.remove",
    "approvals.status",
    "eval_rules.list",
    "eval_rules.add",
    "eval_rules.update",
    "eval_rules.remove",
    "eval_rules.set_enabled",
    "eval_rules.reset",
    "session_allow",
    "session_allow_status",
    "signature_verify_status",
    // 十层页面化（2026-11-10）：总览聚合 + ② 黑名单/④ 凭据规则只读快照。
    "overview",
    "command_blocklist",
    "credential_rules",
    // 危险闸页面（2026-11-20）：工具执行词表（内置 deny 元数据化 +
    // 逐条开关 + 自定义追加；exec 热读即刻生效）。
    "exec_deny_list",
    "exec_deny_set",
    // 安全档位（2026-12-02 off 档批）：档位读取/切档（raw 单键补丁
    // + 主闸恒关语义，与 loop 构造期 resolver 同源）。
    "level.get",
    "level.set",
];

/// compliance 射程命令清单（W1-W6 增强段；`commands()` 消费）。
#[cfg(feature = "compliance")]
const COMPLIANCE_SCOPE_CMDS: &[&str] = &[
    // 提示词安全常态化观测面（批三）：prompt 评估报告清单。
    "prompt_eval.list",
    // 处置联动（批二）：`security.response` 段读取/白名单
    // 单键补丁 + 运行态投影（暂停注册表/禁用技能清单）。
    "response.config",
    "response.status",
    // 环境基线核查（批二）：手动触发 + 最新报告。
    "baseline.run",
    "baseline.get",
    // 行为统计基线：手动触发一轮 + 最新报告。
    "behavior.run",
    "behavior.get",
    "user_behavior.run",
    "user_behavior.get",
    // 模型端点核查（批二）：静态可达性探测 + 动态失败率快照。
    "endpoint.probe",
    "endpoint.status",
    // 数据跨境证据包：策略快照 + model_list region 申报
    // 全表 + 审计链违规台账——企业侧申报留存的只读证据投影。
    "residency.evidence",
    // 供应商合规档案 + 义务边界声明证据包（国标批 4）：model_list
    // vendor_* 档案全表（覆盖度如实报告）+ obligations 三机制状态段。
    "evidence",
];

/// 无状态 handler（`_priv` 占位）；derive Copy 是为了 spawn_blocking
/// 闭包能按值带走实例（BUG-20261208-057：IO 命令臂整体移出 async worker）。
#[derive(Clone, Copy)]
pub struct SecurityHandler {
    _priv: (),
}

impl Default for SecurityHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl SecurityHandler {
    pub fn new() -> Self {
        Self { _priv: () }
    }
}

#[async_trait::async_trait]
impl ModuleHandler for SecurityHandler {
    fn module_name(&self) -> &str {
        "security"
    }

    fn commands(&self) -> &'static [&'static str] {
        // 双闸单一真相源（批 0 编译裁剪）：清单按 feature 分片，任一组合
        // 下取并集投影——L1 system.commands 与 wsapi 文档生成闸同源消费，
        // 两个 feature-off 降级测试钉各自动收缩后的清单。
        static CMDS: std::sync::LazyLock<Vec<&'static str>> = std::sync::LazyLock::new(|| {
            let mut v: Vec<&'static str> = Vec::new();
            #[cfg(feature = "security")]
            v.extend(SECURITY_SCOPE_CMDS);
            #[cfg(feature = "compliance")]
            v.extend(COMPLIANCE_SCOPE_CMDS);
            v
        });
        &CMDS
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?;
        // BUG-20261208-057：以下 IO 命令臂经 spawn_blocking 移出 async worker
        // （config/audit jsonl/审批与 eval 规则文件/档位写；join 失败映射
        // 命令名错误面）。纯内存臂（approvals.status/session_allow 系列/
        // command_blocklist/credential_rules/signature_verify_status）不包。
        match cmd {
            #[cfg(feature = "security")]
            "config.get" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.config_get(&ws))
                    .await
                    .map_err(|e| format!("security.config.get task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "config.save" => {
                let data = data.ok_or("missing data")?;
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.config_save(&ws, &data))
                    .await
                    .map_err(|e| format!("security.config.save task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "audit" => {
                let limit = data
                    .as_ref()
                    .and_then(|d| d.get("limit"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(50) as usize;
                let offset = data
                    .as_ref()
                    .and_then(|d| d.get("offset"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.audit(&ws, limit, offset))
                    .await
                    .map_err(|e| format!("security.audit task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "stats" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.stats(&ws))
                    .await
                    .map_err(|e| format!("security.stats task join failed: {e}"))?
            }
            // 审批记忆规则表管理（文件直读，与 config.get/audit 同形态；
            // 运行中的 gateway 经 HotReloader mtime 在下一次审批查询时自动
            // 感知 clear）。
            #[cfg(feature = "security")]
            "approvals.list" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.approvals_list(&ws))
                    .await
                    .map_err(|e| format!("security.approvals.list task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "approvals.clear" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.approvals_clear(&ws))
                    .await
                    .map_err(|e| format!("security.approvals.clear task join failed: {e}"))?
            }
            // 条目级管理（SecurityView 表单 + 行级删除）：写入/删除走
            // nemesis-security 同源闸（安装类拒 + 危级静态闸 + 读侧死形态
            // 拒）——人工写入与「总是允许」自动写入同一准入，无旁路。
            #[cfg(feature = "security")]
            "approvals.add" => {
                let data = data.ok_or("missing data")?;
                let op = data
                    .get("op")
                    .and_then(|v| v.as_str())
                    .ok_or("missing op")?
                    .to_string();
                let pattern = data
                    .get("pattern")
                    .and_then(|v| v.as_str())
                    .ok_or("missing pattern")?
                    .to_string();
                let action = data
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("allow")
                    .to_string();
                let path = approval_rules_path(workspace);
                // BUG-20261208-057：规则表写入移出 async worker。
                let stored = tokio::task::spawn_blocking(move || {
                    nemesis_security::approval_rules::upsert_manual_rule(
                        &path, &op, &pattern, &action,
                    )
                })
                .await
                .map_err(|e| format!("security.approvals.add task join failed: {e}"))??;
                Ok(Some(
                    serde_json::json!({ "added": true, "pattern": stored }),
                ))
            }
            #[cfg(feature = "security")]
            "approvals.remove" => {
                let data = data.ok_or("missing data")?;
                let op = data
                    .get("op")
                    .and_then(|v| v.as_str())
                    .ok_or("missing op")?
                    .to_string();
                let pattern = data
                    .get("pattern")
                    .and_then(|v| v.as_str())
                    .ok_or("missing pattern")?
                    .to_string();
                // 可选 scope：缺键/null = 全局规则身份；带串 = 任务内
                // 规则身份——同 (op, pattern) 的全局/任务内是不同规则行。
                let scope = data
                    .get("scope")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let path = approval_rules_path(workspace);
                // BUG-20261208-057：规则表删除移出 async worker。
                let removed = tokio::task::spawn_blocking(move || {
                    nemesis_security::approval_rules::remove_manual_rule(
                        &path,
                        &op,
                        &pattern,
                        scope.as_deref(),
                    )
                })
                .await
                .map_err(|e| format!("security.approvals.remove task join failed: {e}"))??;
                Ok(Some(serde_json::json!({ "removed": removed })))
            }
            // eval 评估规则管理（SecurityView 评估规则 TAB）。数据半边单一
            // 真相源 nemesis-config::eval_rules（CLI 经 nemesisbot re-export
            // 消费同一模块）；路径真相源 nemesis-path（与 CLI
            // rules_file_path 同一拼接点）。写命令语义镜像 CLI（add 冲突拒、
            // update/remove/set_enabled 不存在报错、reset 回内置默认集）。
            #[cfg(feature = "security")]
            "eval_rules.list" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.eval_rules_list(&ws))
                    .await
                    .map_err(|e| format!("security.eval_rules.list task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "eval_rules.add" => {
                let rule = eval_rules_payload(data)?;
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.eval_rules_add(&ws, rule))
                    .await
                    .map_err(|e| format!("security.eval_rules.add task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "eval_rules.update" => {
                let rule = eval_rules_payload(data)?;
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.eval_rules_update(&ws, rule))
                    .await
                    .map_err(|e| format!("security.eval_rules.update task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "eval_rules.remove" => {
                let id = require_str_field(data.as_ref(), "id")?.to_string();
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.eval_rules_remove(&ws, &id))
                    .await
                    .map_err(|e| format!("security.eval_rules.remove task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "eval_rules.set_enabled" => {
                let id = require_str_field(data.as_ref(), "id")?.to_string();
                let enabled = data
                    .as_ref()
                    .and_then(|d| d.get("enabled"))
                    .and_then(|v| v.as_bool())
                    .ok_or("missing enabled")?;
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.eval_rules_set_enabled(&ws, &id, enabled))
                    .await
                    .map_err(|e| format!("security.eval_rules.set_enabled task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "eval_rules.reset" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.eval_rules_reset(&ws))
                    .await
                    .map_err(|e| format!("security.eval_rules.reset task join failed: {e}"))?
            }
            // #16 提示词安全常态化观测面（W2 批三）：自动/手动 prompt 评估
            // 报告清单（<workspace>/logs/eval/*_prompt/assessment.json 投影
            // ——`eval prompt` 的 slug 恒为 "prompt"，onboard/persona 自动
            // 触发与 CLI 手动跑同目录形态）。
            #[cfg(feature = "compliance")]
            "prompt_eval.list" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.prompt_eval_list(&ws))
                    .await
                    .map_err(|e| format!("security.prompt_eval.list task join failed: {e}"))?
            }
            // 免打扰开关状态（运行期投影透传；config.get 的 approvals
            // 段是持久真相源，enabled 可能已被 config.save 热翻）。
            #[cfg(feature = "security")]
            "approvals.status" => Ok(Some(Self::approvals_status())),
            // 会话级全部放行（长任务）：set 双写
            // （内存即时生效 + sidecar 重启恢复）；status 供前端刷新。
            #[cfg(feature = "security")]
            "session_allow" => {
                let data = data.ok_or("missing data")?;
                let session_id = data
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .ok_or("missing session_id")?;
                let enabled = data
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .ok_or("missing enabled")?;
                self.session_allow(session_id, enabled)
            }
            #[cfg(feature = "security")]
            "session_allow_status" => {
                let data = data.unwrap_or(serde_json::Value::Null);
                let session_id = data
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .ok_or("missing session_id")?;
                Ok(Some(Self::session_allow_status(session_id)))
            }
            // 签名验证状态（只读；无 set 命令——开关只走 config 且只读于
            // 启动，不开运行时写入口，少一个可篡改面）。
            #[cfg(feature = "security")]
            "signature_verify_status" => Ok(Some(self.signature_verify_status(ctx))),
            // ── 十层页面化（2026-11-10）────────────────────────────
            // 总览页聚合快照（全部只读；层开关/审计计数/链/estop/Plan/
            // Full Access/免打扰/签名/⑦ scanner/总闸/executor 十一段）。
            #[cfg(feature = "security")]
            // overview 在 compliance 合并后含 quarantine_snapshot await
            // （async fn）——不适用 spawn_blocking 包裹，直调 await。
            "overview" => self.overview(ctx, workspace).await,
            // 第②层页：内置命令黑名单只读快照（§2.7 核实：编译期静态表，
            // 扩展 API 生产零接线——`extra_wired:false` 供层页诚实注记）。
            #[cfg(feature = "security")]
            "command_blocklist" => Ok(Some(Self::command_blocklist())),
            // 第④层页：内置凭据规则名只读快照（§2.7 核实：35 条 OnceLock
            // 纯硬编码，无 config 扩展面）。
            #[cfg(feature = "security")]
            "credential_rules" => Ok(Some(Self::credential_rules())),
            // ── 危险闸页面（2026-11-20）：工具执行词表 ─────────────────
            // list = 内置词条元数据 + 逐条 enabled 投影 + 自定义追加表；
            // set = 两键全量提交（写侧清洗校验 + 事务落盘；exec 热读
            // mtime 让改动下次执行即生效，无需重启）。
            // ⚠ 路径维度 = home（config.json 在 home 根）——exec 工具热读
            // `shared.home.join("config.json")`（agent_factory/shared.rs），
            // 与全站 config 读写 handler（channels/forge/models）同口径；
            // 传 workspace 会写 `{home}/workspace/config.json`，保存永不
            // 生效（第二轮自查抓出的缺陷，2026-11-21 修复）。
            #[cfg(feature = "security")]
            "exec_deny_list" => {
                let home = require_home(ctx)?.to_string();
                let this = *self;
                let v = tokio::task::spawn_blocking(move || this.exec_deny_list(&home))
                    .await
                    .map_err(|e| format!("security.exec_deny_list task join failed: {e}"))??;
                Ok(Some(v))
            }
            #[cfg(feature = "security")]
            "exec_deny_set" => {
                let data = data.ok_or("missing data")?;
                let parse_list = |key: &str| -> Vec<String> {
                    data.get(key)
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                // 总开关（2026-12-09）：缺省 true——旧前端载荷（无此键）
                // 与既有测试零迁移，不会把开关意外扳到关。
                let deny_enabled = data
                    .get("deny_enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let home = require_home(ctx)?.to_string();
                let disabled = parse_list("disabled");
                let extra = parse_list("extra");
                let this = *self;
                let v = tokio::task::spawn_blocking(move || {
                    this.exec_deny_set(&home, deny_enabled, disabled, extra)
                })
                .await
                .map_err(|e| format!("security.exec_deny_set task join failed: {e}"))??;
                Ok(Some(v))
            }
            #[cfg(feature = "security")]
            "level.get" => {
                let home = require_home(ctx)?.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.level_get(&home))
                    .await
                    .map_err(|e| format!("security.level.get task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "level.set" => {
                let data = data.ok_or("missing data")?;
                let ctx2 = ctx.clone();
                let this = *self;
                let v = tokio::task::spawn_blocking(move || this.level_set(&ctx2, &data))
                    .await
                    .map_err(|e| format!("security.level.set task join failed: {e}"))??;
                Ok(Some(v))
            }
            #[cfg(feature = "compliance")]
            "response.config" => Ok(Some(self.response_config(ctx, data.as_ref())?)),
            #[cfg(feature = "compliance")]
            "response.status" => self.response_status(ctx),
            // 环境基线核查（批二）：手动触发一轮（spawn_blocking——
            // 进程 spawn/端口探测是阻塞操作）+ 最新报告读取。
            #[cfg(feature = "compliance")]
            "baseline.run" => Ok(Some(self.baseline_run(ctx).await?)),
            #[cfg(feature = "compliance")]
            "baseline.get" => Ok(Some(self.baseline_get(workspace)?)),
            // 行为统计基线：手动触发一轮（spawn_blocking——链家族
            // 文件全量读）+ 最新报告读取。
            #[cfg(feature = "compliance")]
            "behavior.run" => Ok(Some(self.behavior_run(ctx).await?)),
            #[cfg(feature = "compliance")]
            "behavior.get" => Ok(Some(self.behavior_get(workspace)?)),
            #[cfg(feature = "compliance")]
            "user_behavior.run" => Ok(Some(self.user_behavior_run(ctx).await?)),
            #[cfg(feature = "compliance")]
            "user_behavior.get" => Ok(Some(self.user_behavior_get(workspace)?)),
            #[cfg(feature = "compliance")]
            "endpoint.probe" => Ok(Some(self.endpoint_probe(ctx).await?)),
            #[cfg(feature = "compliance")]
            "endpoint.status" => Ok(Some(nemesis_security::endpoint_health::snapshot())),
            // 数据跨境证据包：策略取 config.json（home 根），
            // 台账取审计链（workspace 根）——两根都要。
            #[cfg(feature = "compliance")]
            "residency.evidence" => {
                let home = require_home(ctx)?;
                self.residency_evidence(workspace, home)
            }
            // 供应商合规档案 + 义务边界声明证据包（国标批 4）：vendor 档案
            // 全表（model_list 扫 vendor_* 键，未填条目照常列出=覆盖度如实
            // 报告）+ obligations 义务边界声明段。单根 home（config.json）。
            #[cfg(feature = "compliance")]
            "evidence" => {
                let home = require_home(ctx)?;
                self.compliance_evidence(home)
            }
            _ => Err(format!("unknown command: security.{}", cmd)),
        }
    }
}

#[cfg(feature = "security")]
fn security_config_path(workspace: &str) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点。
    nemesis_path::resolve_security_config_path_in_workspace(Path::new(workspace))
}

/// 可达性探针（批二）：GET {api_base} 根——LLM API 根常 404/401，
/// HTTP 应答即可达（不判状态码语义）。1.5s 硬超时；证书校验错误单列 warn
/// （自签/过期/主机名不符——错误链文本含 "certificate"）；连接失败/超时 =
/// info 不可达（模型端点可能只在用时启动，只报事实不判 warn）。
#[cfg(feature = "compliance")]
async fn probe_reachability(api_base: &str) -> (&'static str, String) {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(1500))
        .connect_timeout(std::time::Duration::from_millis(1500))
        .build()
    {
        Ok(c) => c,
        Err(e) => return ("fail", format!("HTTP client 构造失败: {e}")),
    };
    match client.get(api_base).send().await {
        Ok(resp) => ("pass", format!("可达（HTTP {}）", resp.status().as_u16())),
        Err(e) => {
            let mut chain = format!("{e}");
            let mut src: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(&e);
            while let Some(s) = src {
                chain.push_str(&format!(": {s}"));
                src = s.source();
            }
            if chain.to_ascii_lowercase().contains("certificate") {
                (
                    "warn",
                    format!("TLS 证书校验失败（自签/过期/主机名不符）——{chain}"),
                )
            } else if e.is_connect() || e.is_timeout() {
                ("info", format!("不可达（{chain}）"))
            } else {
                ("info", format!("探测失败（{chain}）"))
            }
        }
    }
}

/// config.security.json RMW 事务唯一入口——写串行锁在函数内取得，罩
/// 「load → 闭包改 → 落盘」全程；闭包返回 Err 不落盘（abort 语义）。
/// 纪律：闭包内不得再调任何 update_* / [`nemesis_config::config_write_lock`]
/// （Mutex 非重入，嵌套即死锁）。（同类横扫七期补网。）
/// 可见（2026-11-23 ABCD 批 A）：vault handler `credential_set` 复用
/// 同一事务入口（单一真相源，不另开写路径）。
#[cfg(feature = "security")]
pub(crate) fn update_security_config<T>(
    workspace: &str,
    f: impl FnOnce(&mut nemesis_config::SecurityConfig) -> Result<T, String>,
) -> Result<T, String> {
    let _serial = nemesis_config::config_write_lock();
    let path = security_config_path(workspace);
    let mut cfg = nemesis_config::load_security_config(&path)
        .map_err(|e| format!("failed to load security config: {}", e))?;
    let out = f(&mut cfg)?;
    nemesis_config::save_security_config(&path, &cfg)
        .map_err(|e| format!("failed to save security config: {}", e))?;
    Ok(out)
}

/// 审批记忆规则表管理（list/clear）。路径唯一依据 nemesis-path。
#[cfg(feature = "security")]
fn approval_rules_path(workspace: &str) -> PathBuf {
    nemesis_path::resolve_approval_rules_path_in_workspace(Path::new(workspace))
}

/// eval 评估规则表路径（CLI rules_file_path 经 nemesis-path 委托同一拼接点
/// ——两端字节一致是硬契约）。
#[cfg(feature = "security")]
fn eval_rules_path(workspace: &str) -> PathBuf {
    nemesis_path::resolve_eval_rules_path_in_workspace(Path::new(workspace))
}

#[cfg(feature = "security")]
fn security_log_dir(workspace: &str) -> PathBuf {
    PathBuf::from(workspace).join("logs/security_logs")
}

/// Flatten a nested AuditEvent JSON into the flat format expected by the frontend.
/// JSONL structure: {event_id, request: {op_type, danger_level, target,...}, decision, reason, timestamp}
/// Frontend expects (AuditEntry in web/src/components/logs/mockData.ts):
///   {id, timestamp, operation, risk_level, target, result, decision, user?, reason?, policy?, raw}
/// where `result` is normalized to "allow" or "deny", `decision` keeps the original
/// string ("allowed"/"denied"/"approved"/...), and `raw` carries the full JSONL line
/// for the detail panel.
#[cfg(feature = "security")]
pub(crate) fn flatten_audit_entry(val: &serde_json::Value) -> serde_json::Value {
    let req = val.get("request");
    let raw_decision = val.get("decision").and_then(|v| v.as_str()).unwrap_or("");
    let result = if raw_decision.to_lowercase().starts_with("allow")
        || raw_decision.eq_ignore_ascii_case("approved")
    {
        "allow"
    } else {
        "deny"
    };
    serde_json::json!({
        "id": val.get("event_id").and_then(|v| v.as_str()).unwrap_or(""),
        "timestamp": val.get("timestamp").and_then(|v| v.as_str()).unwrap_or(""),
        "operation": req.and_then(|r| r.get("op_type")).and_then(|v| v.as_str()).unwrap_or(""),
        "risk_level": req.and_then(|r| r.get("danger_level")).and_then(|v| v.as_str()).unwrap_or(""),
        "target": req.and_then(|r| r.get("target")).and_then(|v| v.as_str()).unwrap_or(""),
        "result": result,
        "decision": raw_decision,
        "user": req.and_then(|r| r.get("user")).and_then(|v| v.as_str()).unwrap_or(""),
        "reason": val.get("reason").and_then(|v| v.as_str()).unwrap_or(""),
        "policy": val.get("policy_rule").and_then(|v| v.as_str()).unwrap_or(""),
        "raw": val,
    })
}

/// Guardian 二审误拦统计（纯行计数，从审计 jsonl 解析时累加）。
///
/// 数据源是两类既有审计行（零新增落盘面）：
/// - judge 判定行：`log_guardian_verdict` 落 `request.source =
///   "guardian_review"`，decision `allow`（LLM 直接放行）或 `escalate`
///   （建议拦截、送人工审批）；
/// - 审批结果行：`request_guardian_verdict_approval` 落 `request.source =
///   "guardian_verdict_approval"`，decision `approved`（人批准 =
///   judge 误拦候选）或 `denied`（人维持拦截；审批桥故障 fail-closed
///   也落 denied）。
///
/// 审批桥三出口（approved / denied / Err→denied）全覆盖 ⇒ 审批行数与
/// escalate 判定数恒等，故误拦率 = approved ÷ escalated。审计未接线或
/// guardian 未开启时全零 + `available=false`，前端诚实显示无数据——统计
/// 是尽力而为观测面不是账本，粘行 parse 失败跳过与条目解析同口径。
#[cfg(feature = "security")]
#[derive(Default)]
struct GuardianAuditStats {
    /// LLM judge 总判定数（allow + escalate）
    reviewed_total: usize,
    /// judge 直接放行
    allowed_by_judge: usize,
    /// judge 建议拦截、送人工审批
    escalated: usize,
    /// 人批准（judge 误拦候选）
    approved_after_review: usize,
    /// 人维持拦截（含审批桥故障 fail-closed）
    denied_after_review: usize,
}

#[cfg(feature = "security")]
impl GuardianAuditStats {
    /// 单行观测：非 guardian 源或链形态行（顶层 source/decision，无嵌套
    /// request）一律不计数。
    fn observe(&mut self, val: &serde_json::Value) {
        let source = val
            .get("request")
            .and_then(|r| r.get("source"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let decision = val.get("decision").and_then(|v| v.as_str()).unwrap_or("");
        match (source, decision) {
            ("guardian_review", "allow") => {
                self.reviewed_total += 1;
                self.allowed_by_judge += 1;
            }
            ("guardian_review", "escalate") => {
                self.reviewed_total += 1;
                self.escalated += 1;
            }
            ("guardian_verdict_approval", "approved") => self.approved_after_review += 1,
            ("guardian_verdict_approval", "denied") => self.denied_after_review += 1,
            _ => {}
        }
    }

    /// `available` = 是否观测到 guardian 判定行（审计有 guardian 落盘）。
    /// `misjudge_rate`：escalated=0 时 null（无分母，不造 0%）。
    fn to_json(&self) -> serde_json::Value {
        let misjudge_rate = if self.escalated > 0 {
            serde_json::json!(self.approved_after_review as f64 / self.escalated as f64)
        } else {
            serde_json::Value::Null
        };
        serde_json::json!({
            "available": self.reviewed_total > 0,
            "reviewed_total": self.reviewed_total,
            "allowed_by_judge": self.allowed_by_judge,
            "escalated": self.escalated,
            "approved_after_review": self.approved_after_review,
            "denied_after_review": self.denied_after_review,
            "misjudge_rate": misjudge_rate,
        })
    }
}

/// Extract risk_level from a raw JSONL audit entry (nested in request.danger_level).
#[cfg(feature = "security")]
pub(crate) fn extract_risk_level(val: &serde_json::Value) -> &str {
    val.get("request")
        .and_then(|r| r.get("danger_level"))
        .and_then(|v| v.as_str())
        .or_else(|| val.get("risk_level").and_then(|v| v.as_str()))
        .unwrap_or("unknown")
}

impl SecurityHandler {
    /// 签名验证状态（只读透传；未注入 = 开发/降级形态，返回
    /// `injected: false` 让前端展示「无数据」而非误判成 off）。
    #[cfg(feature = "security")]
    fn signature_verify_status(&self, ctx: &RequestContext) -> serde_json::Value {
        match ctx.state.signature_verify.as_ref() {
            Some(s) => serde_json::json!({
                "injected": true,
                "mode": s.mode,
                "locked": s.locked,
                "anchor_fp": s.anchor_fp,
                "last_result": s.last_result,
                "key_fp": s.key_fp,
                "detail": s.detail,
            }),
            None => serde_json::json!({ "injected": false }),
        }
    }

    /// 安全档位读取（off 档批 2026-12-02）：raw config.json 直读——typed
    /// 缺省无法区分「键缺席」与「显式」，而 loop 构造期 resolver 消费的
    /// 正是 raw 形态，展示面必须同源（同一函数、同一 IO 形态），否则
    /// 页面档位与真实生效档位会分叉。`resolve_security_level_checked`
    /// 带非法值注记（装配面 WARN 的展示投影）。
    #[cfg(feature = "security")]
    fn level_get(&self, home: &str) -> Result<Option<serde_json::Value>, String> {
        let raw = crate::handlers::config::read_raw_config(home)?;
        let (level, invalid_note) = nemesis_config::resolve_security_level_checked(Some(&raw));
        Ok(Some(serde_json::json!({
            "level": level.as_str(),
            "invalid_note": invalid_note,
            "effective_enabled": nemesis_config::resolve_security_enabled_raw(Some(&raw)),
            "restrict_to_workspace": nemesis_config::resolve_restrict_to_workspace_raw(Some(&raw)),
            // 生效语义诚实化：主通道是 loop 构造期裁决——切档必须重启主
            // Agent（level.set apply=true 已代做）；层开关等仍需 gateway
            // 重启（残留尾巴既有语义，不因本批改变）。
            "apply_semantics": "agent-restart",
        })))
    }

    /// 数据跨境证据包（只读投影）：企业侧申报留存的证据面。
    /// 三段：① 策略快照——config.json `security.data_residency` 经
    /// `resolve_data_residency`（与 loop 构造期裁决同源同函数，展示面
    /// 不分叉）；② model_list region **申报全表**——申报本身是管控面
    /// 核心动作，未申报条目原样列出（证据面反映申报覆盖度，不是只列
    /// 合规项）；③ 审计链 `data_residency` 违规事件台账（解密读侧单一
    /// 真相源 `read_all_audit_events`——加密链照常读；事件 reason 是
    /// hash-only 摘要，不含消息原文）。
    #[cfg(feature = "compliance")]
    fn residency_evidence(
        &self,
        workspace: &str,
        home: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        // compliance-only 组合：workspace 只被下方 security 闸内的违规
        // 台账读消费，该组合台账段诚实置空（批 0 四组合矩阵实捕 unused
        // variable）。
        #[cfg(not(feature = "security"))]
        let _ = workspace;
        let raw = crate::handlers::config::read_raw_config(home)?;
        let policy = nemesis_config::resolve_data_residency(Some(&raw));
        // ② 申报全表：BTreeMap 键序确定（重复审计请求输出字节稳定，同
        // typed config 段纪律）；同名条目后写覆盖前写（config.json 数组
        // 语义下同名条目本身是配置错误，证据面取最后声明）。
        let mut declarations = std::collections::BTreeMap::new();
        if let Some(list) = raw.get("model_list").and_then(|v| v.as_array()) {
            for entry in list {
                let Some(model) = entry.get("model").and_then(|v| v.as_str()) else {
                    continue;
                };
                let region = entry
                    .get("region")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                declarations.insert(model.to_string(), region);
            }
        }
        let declarations: Vec<serde_json::Value> = declarations
            .into_iter()
            .map(|(model, region)| {
                serde_json::json!({
                    "model": model,
                    // null = 未申报（跨境闸按违规处置的形态）。
                    "region": region,
                })
            })
            .collect();
        // ③ 违规台账：审计链（workspace 顶层 security_chain/，nemesis-path
        // 单一拼接点）过滤 operation=="data_residency"。
        // security 闸拆分（批 0 编译裁剪）：读侧单一真相源
        // read_all_audit_events 与 AuditEvent 类型在 logs.rs /
        // nemesis-security 侧挂 security；compliance-only 组合下台账段
        // 诚实置空——JSON 形状不变（violations 键恒在，空数组），策略与
        // 申报两段照常。
        #[cfg(feature = "security")]
        let violations: Vec<serde_json::Value> = {
            let chain_path =
                nemesis_path::resolve_audit_chain_path_in_workspace(Path::new(workspace));
            crate::handlers::logs::read_all_audit_events(&chain_path)?
                .into_iter()
                .filter(|ev| ev.operation == "data_residency")
                .map(|ev| {
                    serde_json::json!({
                        "timestamp": ev.timestamp,
                        "decision": ev.decision,
                        "model": ev.target,
                        "summary": ev.reason,
                        "hash": ev.hash,
                    })
                })
                .collect()
        };
        #[cfg(not(feature = "security"))]
        let violations: Vec<serde_json::Value> = Vec::new();
        Ok(Some(serde_json::json!({
            "policy": {
                "enabled": policy.enabled,
                "allowed_regions": policy.allowed_regions,
                "action": if policy.warn_only { "warn" } else { "block" },
            },
            "declarations": declarations,
            "violations": violations,
            "note": "证据包为只读投影：策略与闸裁决同源（config.json）；台账来自审计链 data_residency 事件（hash-only，不含消息原文）。",
        })))
    }

    /// 供应商合规档案 + 义务边界声明证据包（国标批 4，2026-12-06）。
    ///
    /// 两段投影（residency_evidence 同款只读形态）：
    /// ① `vendor_registry`：model_list 逐条目扫 vendor_filing /
    ///    vendor_agreement / vendor_data_source 三键（WSAPI models.add /
    ///    models.update_field / CLI `model add --vendor-*` 同一存储通道——
    ///    raw extra flatten，typed round-trip 不丢）。未填键 = null（覆盖度
    ///    如实报告，evidence 包不美化）；条目数随 model_list 全量（未备案
    ///    条目照常列出——覆盖缺口本身是证据面的一部分）。
    /// ② `obligations`：义务边界声明段（拍板③口径的载体）——逐机制声明
    ///    在场性与归属（mechanism_present=机制内置默认生效；不支持的点=
    ///    部署方义务边界），不判定「合规与否」（判定权在评估方，证据包只
    ///    提供事实）。
    ///
    /// 裁剪态：整方法不编译（命令清单同闸）——机制缺席时义务边界声明
    /// 也缺席，诚实一致。
    #[cfg(feature = "compliance")]
    fn compliance_evidence(&self, home: &str) -> Result<Option<serde_json::Value>, String> {
        let raw = crate::handlers::config::read_raw_config(home)?;
        let mut vendors = Vec::new();
        if let Some(list) = raw.get("model_list").and_then(|v| v.as_array()) {
            for entry in list {
                let Some(model) = entry.get("model").and_then(|v| v.as_str()) else {
                    continue;
                };
                // pick：键缺席/非字符串/空白 = None（投影 null = 未备案）。
                let pick = |key: &str| -> Option<String> {
                    entry
                        .get(key)
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                };
                vendors.push(serde_json::json!({
                    "model": model,
                    "vendor_filing": pick("vendor_filing"),
                    "vendor_agreement": pick("vendor_agreement"),
                    "vendor_data_source": pick("vendor_data_source"),
                }));
            }
        }
        Ok(Some(serde_json::json!({
            "vendor_registry": vendors,
            "obligations": [
                {
                    "item": "generated_content_labeling",
                    "clause": "5.2e",
                    "status": "mechanism_present",
                    "detail": "图像生成产物显式标识内置（aigc_ 文件名前缀 + PNG tEXt 元数据标记 + 结果注记）；compliance 裁剪构建下机制缺席，标识义务由部署方承担。",
                },
                {
                    "item": "provider_registry",
                    "clause": "4.1/4.2",
                    "status": "recording_channel",
                    "detail": "供应商备案号/协议声明/数据来源声明的记录通道内置（本证据包 vendor_registry 段即其只读投影）；记录内容由部署方维护，平台不代填不代证。",
                },
                {
                    "item": "source_attribution",
                    "clause": "A.3a",
                    "status": "mechanism_present",
                    "detail": "web_fetch 成功获取的外部内容前置归因头（url/domain/fetched_at RFC3339），随对话历史工具结果全文持久化——归因元数据载体即历史存储，无独立归因库。",
                },
                {
                    "item": "complaint_channel",
                    "clause": "6.4",
                    "status": "mechanism_present",
                    "detail": "投诉举报通道内置（feedback.* WSAPI + 台账 + 处置时限配置）；受理与处置流程由部署方运营。",
                },
                {
                    "item": "service_transparency",
                    "clause": "6.2",
                    "status": "config_gate",
                    "detail": "服务透明度公开页机制内置（GET /api/transparency 公开端点，config 闸 fail-closed）；披露内容的真实性由部署方负责维护。",
                },
                {
                    "item": "applicability_statement",
                    "clause": "6.1",
                    "status": "template_present",
                    "detail": "适用范围声明模板随工作区预置（APPLICABILITY_STATEMENT.md，工作区根）；适用性判定与定稿由部署方完成。",
                },
            ],
            "note": "本证据包为只读投影。口径：机制内置且默认生效的点如实标注 mechanism_present；不内置或依赖部署方运营的点逐条声明义务边界（recording_channel/config_gate/template_present）。平台不代证供应商义务的履行，vendor_registry 只反映部署方的备案记录覆盖度。",
        })))
    }

    /// 档位切换：raw patch 单键（`update_raw_config`——不走 typed 整档落
    /// 盘，未建模键零丢失风险；写串行锁在事务内取）→ 缺省 `apply=true`
    /// 落盘后 stop/start 重启主 Agent（persona 换人格同款装配点——loop
    /// 构造期重读 config，新档位即刻生效）。
    #[cfg(feature = "security")]
    fn level_set(
        &self,
        ctx: &RequestContext,
        data: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let home = crate::handlers::require_home(ctx)?;
        let level_str = data
            .get("level")
            .and_then(|v| v.as_str())
            .ok_or("missing level")?;
        let level = nemesis_config::SecurityLevel::parse(level_str).ok_or_else(|| {
            format!(
                "invalid security level '{level_str}': expected one of basic|standard|strict|off"
            )
        })?;
        let apply = data.get("apply").and_then(|v| v.as_bool()).unwrap_or(true);
        // 只动 `security.level` 一个键——显式 `security.enabled` 原样保留
        // （off 档豁免该键=不参与裁决；切回非 off 档时显式键恢复语义，
        // 无需清理），其余键零触碰。
        crate::handlers::config::update_raw_config(home, |cfg| {
            let doc = cfg
                .as_object_mut()
                .ok_or("config.json is not a JSON object")?;
            let entry = doc
                .entry("security")
                .or_insert_with(|| serde_json::json!({}));
            if !entry.is_object() {
                // typed `Option<SecurityFlagConfig>` 序列化 None →
                // `security: null`（出厂/从未配置过的部署经 typed 落盘即此
                // 形态）：null 重置为空对象再落 level；其余杂形 loud 拒绝。
                if entry.is_null() {
                    *entry = serde_json::json!({});
                } else {
                    return Err("config.security is not a JSON object".into());
                }
            }
            let sec = entry.as_object_mut().expect("checked is_object above");
            sec.insert("level".into(), serde_json::json!(level.as_str()));
            Ok(())
        })?;
        tracing::info!(
            "[Security] security.level set to '{}' via dashboard (apply={})",
            level.as_str(),
            apply
        );
        if !apply {
            return Ok(serde_json::json!({
                "level": level.as_str(),
                "saved": true,
                "applied": false,
                "note": "config saved; restart the agent (or gateway) to take effect",
            }));
        }
        match ctx.state.agent_service.as_ref() {
            Some(svc) => {
                svc.stop().map_err(|e| format!("agent stop failed: {e}"))?;
                tracing::info!("[Security] agent stopped for security level switch");
                svc.start()
                    .map_err(|e| format!("agent start failed: {e}"))?;
                tracing::info!(
                    "[Security] agent restarted; security.level='{}' now effective",
                    level.as_str()
                );
                // 常驻执行面联动（2026-12-05 缺口修复）：项目 loop 与集群
                // loop 不随主 Agent 重启，此前档位切换后它们的管线停在装配
                // 期旧值（典型症状：off 后看板派发面照打安全告警）。项目
                // loop 走 stop+spawn 全量重建（构造期按盘上 config 重新裁
                // 决）；board 派发懒装配面仅 stop（下次派发懒重建）；
                // bridge 未装配（headless/测试）= 0 诚实跳过。
                let restarted = crate::handlers::projects::projects_bridge()
                    .map(|b| b.restart_all_loops())
                    .unwrap_or(0);
                if restarted > 0 {
                    tracing::info!(
                        "[Security] security.level='{}' 联动重启项目 loop x{}",
                        level.as_str(),
                        restarted
                    );
                }
                // 集群 loop 联动：只在运行中重启（借鉴 persona/cluster 的
                // 语义——绝不为应用档位而启动一个停止的集群）；重建构造期
                // 重新裁决（loop_security_enabled 单点）。
                if let Some(csvc) = ctx.state.cluster_service.as_ref() {
                    let running =
                        nemesis_services::bot_service::LifecycleService::is_running(csvc.as_ref());
                    if running && let Err(e) = csvc.stop().and_then(|_| csvc.start()) {
                        tracing::warn!(
                            "[Security] 集群 loop 档位联动重启失败（重启网关生效）: {e}"
                        );
                    }
                }
                Ok(serde_json::json!({
                    "level": level.as_str(),
                    "saved": true,
                    "applied": true,
                }))
            }
            // agent 服务未接（headless/降级装配）：配置已落盘为准，重启
            // 半边诚实缺席——不谎报 applied:true。
            None => Ok(serde_json::json!({
                "level": level.as_str(),
                "saved": true,
                "applied": false,
                "note": "config saved; agent service not connected (apply skipped)",
            })),
        }
    }

    /// 处置联动配置投影（单一真相源 `SecurityResponseConfig::read_from`
    /// ——与 nemesisbot 执行器同一读取路径，页面投影与真实生效配置不分叉；
    /// 段缺席/形态坏 = read_from None → 全缺省投影，`configured:false`
    /// 注记「从未配置」。threshold/window 的 0=缺省归一也走执行器同款
    /// effective_* 归一（0 视为缺省 3/300，「0 = 不限」在处置语境危险不提供）。
    #[cfg(feature = "compliance")]
    fn response_projection(&self, home: &str) -> Result<serde_json::Value, String> {
        let raw = crate::handlers::config::read_raw_config(home)?;
        let configured = raw
            .pointer("/security/response")
            .is_some_and(|v| v.is_object());
        let cfg = nemesis_config::SecurityResponseConfig::read_from(
            &crate::handlers::config::config_path(home),
        )
        .unwrap_or_default();
        Ok(serde_json::json!({
            "configured": configured,
            "enabled": cfg.enabled,
            "board_comment": cfg.board_comment,
            "pause_worker": cfg.pause_worker,
            "disable_plugin": cfg.disable_plugin,
            "disable_skill": cfg.disable_skill,
            "high_events_per_window": cfg.high_events_per_window,
            "window_secs": cfg.window_secs,
            "effective_threshold": cfg.effective_threshold(),
            "effective_window_secs": cfg.effective_window_secs(),
        }))
    }

    /// `security.response` 读取 / 白名单 raw 单键补丁（level.set 同款
    /// update_raw_config 形态——不走 typed 整档落盘，未建模键零丢失）。
    /// 白名单 = 布尔五键 + 数值两键；未知键 loud 拒绝（防手滑把动作开关
    /// 写错名静默无效）。空 data/空对象 = 纯读投影。补丁只动
    /// `security.response` 子段，`security` 其余键零触碰。
    #[cfg(feature = "compliance")]
    fn response_config(
        &self,
        ctx: &RequestContext,
        data: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, String> {
        let home = crate::handlers::require_home(ctx)?;
        let patch = match data {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => {
                crate::handlers::require_object(v, "response config")?;
                let obj = v.as_object().expect("checked is_object above");
                if obj.is_empty() { None } else { Some(obj) }
            }
        };
        let Some(patch) = patch else {
            return self.response_projection(home);
        };
        // 白名单词表：布尔动作开关五键 + 数值两键。
        const BOOL_KEYS: [&str; 5] = [
            "enabled",
            "board_comment",
            "pause_worker",
            "disable_plugin",
            "disable_skill",
        ];
        const NUM_KEYS: [&str; 2] = ["high_events_per_window", "window_secs"];
        // 先全量校验再落盘（任一键非法 = 整单拒绝，不做半写）。
        let mut validated: Vec<(String, serde_json::Value)> = Vec::new();
        for (key, value) in patch {
            if BOOL_KEYS.contains(&key.as_str()) {
                let b = value
                    .as_bool()
                    .ok_or_else(|| format!("field '{key}' must be a boolean"))?;
                validated.push((key.clone(), serde_json::json!(b)));
            } else if NUM_KEYS.contains(&key.as_str()) {
                let n = value
                    .as_u64()
                    .ok_or_else(|| format!("field '{key}' must be a non-negative integer"))?;
                validated.push((key.clone(), serde_json::json!(n)));
            } else {
                return Err(format!(
                    "unknown field '{key}': response config allows only {BOOL_KEYS:?} (bool) and {NUM_KEYS:?} (u64)"
                ));
            }
        }
        crate::handlers::config::update_raw_config(home, |cfg| {
            let doc = cfg
                .as_object_mut()
                .ok_or("config.json is not a JSON object")?;
            let entry = doc
                .entry("security")
                .or_insert_with(|| serde_json::json!({}));
            if !entry.is_object() {
                // typed `Option<SecurityFlagConfig>` 序列化 None →
                // `security: null`：null 重置为空对象；其余杂形 loud 拒绝
                // （level_set 同款守卫）。
                if entry.is_null() {
                    *entry = serde_json::json!({});
                } else {
                    return Err("config.security is not a JSON object".into());
                }
            }
            let sec = entry.as_object_mut().expect("checked is_object above");
            let resp = sec
                .entry("response")
                .or_insert_with(|| serde_json::json!({}));
            if !resp.is_object() {
                // typed `Option<SecurityResponseConfig>` 序列化 None →
                // `security.response: null`：同款 null 重置；杂形 loud 拒绝。
                if resp.is_null() {
                    *resp = serde_json::json!({});
                } else {
                    return Err("config.security.response is not a JSON object".into());
                }
            }
            let resp_obj = resp.as_object_mut().expect("checked is_object above");
            for (key, value) in validated {
                resp_obj.insert(key, value);
            }
            Ok(())
        })?;
        tracing::info!(
            "[Security] security.response patched via dashboard: keys={}",
            patch.keys().cloned().collect::<Vec<_>>().join(",")
        );
        // 生效语义：执行器每事件现读配置（read_response_config 每次事件
        // 重读），配置落盘即热生效——无需重启。返回更新后投影。
        let mut projection = self.response_projection(home)?;
        if let Some(obj) = projection.as_object_mut() {
            obj.insert("saved".into(), serde_json::json!(true));
            obj.insert(
                "apply_semantics".into(),
                serde_json::json!("hot (executor re-reads config per event)"),
            );
        }
        Ok(projection)
    }

    /// 处置联动运行态投影：配置投影 + 本节点暂停注册表（cluster 缺席 =
    /// 空数组——单机部署诚实空）+ 技能禁用清单 + 恢复语义注记（暂停 =
    /// `nodes.resume`；插件 = 插件页/CLI enable；技能 = 从
    /// `agents.skills_disabled` 移除条目）。
    #[cfg(feature = "compliance")]
    fn response_status(&self, ctx: &RequestContext) -> Result<Option<serde_json::Value>, String> {
        let home = crate::handlers::require_home(ctx)?;
        let config = self.response_projection(home)?;
        let raw = crate::handlers::config::read_raw_config(home)?;
        let skills_disabled: Vec<String> = raw
            .pointer("/agents/skills_disabled")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        // 暂停注册表：cluster 缺席（开发/降级装配/单机无集群）= 诚实空数组
        // 不误判成「无暂停」与「有暂停都恢复了」混淆——注记 cluster_absent。
        // cluster feature 裁掉（customize 明文不建强制依赖）：AppState.cluster
        // 是 () 占位恒 None，恒诚实空数组——双形态语义一致。
        #[cfg(feature = "cluster")]
        let (paused, cluster_absent) = match ctx.state.cluster.as_ref() {
            Some(c) => (c.paused_workers(), false),
            None => (Vec::new(), true),
        };
        #[cfg(not(feature = "cluster"))]
        let (paused, cluster_absent) = (Vec::<String>::new(), true);
        Ok(Some(serde_json::json!({
            "config": config,
            "paused_workers": paused,
            "cluster_absent": cluster_absent,
            "skills_disabled": skills_disabled,
            "recovery": {
                "paused_worker": "WSAPI nodes.resume {node} (or cluster resume)",
                "plugin": "PluginsView enable (or plugin enable <slug>)",
                "skill": "remove the entry from agents.skills_disabled in config.json",
            },
        })))
    }

    /// 手动触发一轮环境基线核查（批二）。manual 不受
    /// `security.baseline.enabled` 闸（显式意志）；沙盒探针随 sandbox
    /// feature 注入（nemesis-sandbox::baseline_probe 字符串解耦——web 侧
    /// 一行映射，nemesis-security 不依赖 nemesis-sandbox）。
    #[cfg(feature = "compliance")]
    async fn baseline_run(&self, ctx: &RequestContext) -> Result<serde_json::Value, String> {
        let home = crate::handlers::require_home(ctx)?;
        let workspace = crate::handlers::require_workspace(ctx)?;
        let raw = crate::handlers::config::read_raw_config(home)?;
        #[cfg(feature = "sandbox")]
        let probe: Option<Box<nemesis_security::baseline::SandboxProbe>> = {
            let hp = std::path::PathBuf::from(home);
            Some(Box::new(move || {
                let (s, d) = nemesis_sandbox::baseline_probe(&hp);
                (
                    nemesis_security::baseline::CheckStatus::from_str_lossy(s),
                    d,
                )
            }))
        };
        #[cfg(not(feature = "sandbox"))]
        let probe: Option<Box<nemesis_security::baseline::SandboxProbe>> = None;
        let ws = std::path::PathBuf::from(workspace);
        let hm = std::path::PathBuf::from(home);
        let report = tokio::task::spawn_blocking(move || {
            nemesis_security::baseline::run_baseline(&ws, &hm, &raw, "manual", probe.as_deref())
        })
        .await
        .map_err(|e| format!("baseline task join error: {e}"))?;
        let report_path =
            nemesis_security::baseline::latest_report(std::path::Path::new(workspace))
                .map(|(p, _)| p.to_string_lossy().into_owned())
                .unwrap_or_default();
        Ok(serde_json::json!({
            "report_path": report_path,
            "report": serde_json::to_value(&report).unwrap_or_default(),
        }))
    }

    /// 最新基线报告读取：文件名倒序首个 = 时间最新；无报告 =
    /// `{present:false}`（从未跑过或目录被清）——不猜默认值冒充读到。
    #[cfg(feature = "compliance")]
    fn baseline_get(&self, workspace: &str) -> Result<serde_json::Value, String> {
        match nemesis_security::baseline::latest_report(std::path::Path::new(workspace)) {
            Some((path, report)) => Ok(serde_json::json!({
                "present": true,
                "path": path.to_string_lossy(),
                "report": report,
            })),
            None => Ok(serde_json::json!({ "present": false })),
        }
    }

    /// 手动触发一轮行为统计基线分析。manual 不受
    /// `security.behavior_baseline.enabled` 闸（显式意志）；spawn_blocking
    /// ——审计链家族文件全量读是阻塞操作；阈值配置现读（热生效同 #12）。
    #[cfg(feature = "compliance")]
    async fn behavior_run(&self, ctx: &RequestContext) -> Result<serde_json::Value, String> {
        let home = crate::handlers::require_home(ctx)?;
        let workspace = crate::handlers::require_workspace(ctx)?;
        // 与 gateway 同源：主 config.json 的 `security.behavior_baseline`
        // 段现读（read_from 缺段 = None → unwrap_or_default，单一真相源）。
        let config_path = crate::handlers::config::config_path(home);
        let cfg =
            nemesis_config::BehaviorBaselineConfig::read_from(&config_path).unwrap_or_default();
        let ws = std::path::PathBuf::from(workspace);
        let report = tokio::task::spawn_blocking(move || {
            nemesis_security::behavior::run_behavior_baseline(&ws, "manual", &cfg)
        })
        .await
        .map_err(|e| format!("behavior task join error: {e}"))?;
        let report_path =
            nemesis_security::behavior::latest_report(std::path::Path::new(workspace))
                .map(|(p, _)| p.to_string_lossy().into_owned())
                .unwrap_or_default();
        Ok(serde_json::json!({
            "report_path": report_path,
            "report": serde_json::to_value(&report).unwrap_or_default(),
        }))
    }

    /// 最新行为基线报告读取：文件名倒序首个；无报告 = `{present:false}`
    ///（从不猜默认值冒充读到）。
    #[cfg(feature = "compliance")]
    fn behavior_get(&self, workspace: &str) -> Result<serde_json::Value, String> {
        match nemesis_security::behavior::latest_report(std::path::Path::new(workspace)) {
            Some((path, report)) => Ok(serde_json::json!({
                "present": true,
                "path": path.to_string_lossy(),
                "report": report,
            })),
            None => Ok(serde_json::json!({ "present": false })),
        }
    }

    /// UEBA 手动触发一轮用户维度行为基线分析。manual 不受
    /// enabled 闸（显式意志）；spawn_blocking + 配置现读与 behavior_run
    /// 同源。用户宇宙 = 链中非空 user 集合（匿名事件不进用户维度，
    /// 全局维度已覆盖——决策注记见交付报告）。
    #[cfg(feature = "compliance")]
    async fn user_behavior_run(&self, ctx: &RequestContext) -> Result<serde_json::Value, String> {
        let home = crate::handlers::require_home(ctx)?;
        let workspace = crate::handlers::require_workspace(ctx)?;
        let config_path = crate::handlers::config::config_path(home);
        let cfg =
            nemesis_config::BehaviorBaselineConfig::read_from(&config_path).unwrap_or_default();
        let ws = std::path::PathBuf::from(workspace);
        let report = tokio::task::spawn_blocking(move || {
            nemesis_security::behavior::run_user_behavior_baseline(&ws, "manual", &cfg)
        })
        .await
        .map_err(|e| format!("user_behavior task join error: {e}"))?;
        let report_path =
            nemesis_security::behavior::latest_user_report(std::path::Path::new(workspace))
                .map(|(p, _)| p.to_string_lossy().into_owned())
                .unwrap_or_default();
        Ok(serde_json::json!({
            "report_path": report_path,
            "report": serde_json::to_value(&report).unwrap_or_default(),
        }))
    }

    /// 最新用户维度基线报告读取：与 behavior_get 同契约。
    #[cfg(feature = "compliance")]
    fn user_behavior_get(&self, workspace: &str) -> Result<serde_json::Value, String> {
        match nemesis_security::behavior::latest_user_report(std::path::Path::new(workspace)) {
            Some((path, report)) => Ok(serde_json::json!({
                "present": true,
                "path": path.to_string_lossy(),
                "report": report,
            })),
            None => Ok(serde_json::json!({ "present": false })),
        }
    }

    /// 模型端点静态核查（批二）：config.json `model_list` 现读，
    /// 按 api_base 分组（同 base 多别名探一次），每端点两维——scheme 面
    /// （`classify_scheme` 纯函数）+ 可达性探针（GET 根，HTTP 应答 = 可达；
    /// 证书错 = warn 自签/过期；连不上 = info 未达——模型端点可能只在用
    /// 时启动，不判 warn 只报事实）。**无状态命令**：不落盘、不触发告警
    /// ——动态劣化走 LLM 调用出口埋点（endpoint_health::record），本命令
    /// 是按需人查面。
    #[cfg(feature = "compliance")]
    async fn endpoint_probe(&self, ctx: &RequestContext) -> Result<serde_json::Value, String> {
        let home = crate::handlers::require_home(ctx)?;
        let raw = crate::handlers::config::read_raw_config(home)?;
        // model_list 条目抽取（首见序分组：同 api_base 多别名探一次）。
        let mut grouped: Vec<(String, Vec<String>)> = Vec::new();
        if let Some(list) = raw.get("model_list").and_then(|v| v.as_array()) {
            for entry in list {
                let base = entry
                    .get("api_base")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let alias = entry
                    .get("model_name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .or_else(|| entry.get("model").and_then(|v| v.as_str()))
                    .unwrap_or("(unnamed)")
                    .to_string();
                if let Some((_, g)) = grouped.iter_mut().find(|(b, _)| *b == base) {
                    if !g.contains(&alias) {
                        g.push(alias);
                    }
                } else {
                    grouped.push((base, vec![alias]));
                }
            }
        }
        let mut endpoints = Vec::new();
        for (base, aliases) in &grouped {
            if base.is_empty() {
                endpoints.push(serde_json::json!({
                    "api_base": "",
                    "aliases": aliases,
                    "tls": {"status": "info", "detail": "未配置 api_base（按 provider 前缀默认推断）——跳过探测"},
                    "reachability": {"status": "info", "detail": "无端点地址可探"},
                }));
                continue;
            }
            let tls = nemesis_security::endpoint_health::classify_scheme(base);
            let reach = probe_reachability(base).await;
            endpoints.push(serde_json::json!({
                "api_base": base,
                "aliases": aliases,
                "tls": {"status": tls.0, "detail": tls.1},
                "reachability": {"status": reach.0, "detail": reach.1},
            }));
        }
        Ok(serde_json::json!({
            "probed_at_ms": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            "endpoints": endpoints,
        }))
    }

    #[cfg(feature = "security")]
    fn config_get(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let path = security_config_path(workspace);
        let config = nemesis_config::load_security_config(&path)
            .map_err(|e| format!("failed to load security config: {}", e))?;
        let json =
            serde_json::to_value(&config).map_err(|e| format!("failed to serialize: {}", e))?;
        Ok(Some(json))
    }

    #[cfg(feature = "security")]
    fn config_save(
        &self,
        workspace: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        // 形状闸：`[]` 走 visit_seq = 全默认 SecurityConfig 静默重置并热翻
        // 审批免打扰（BUG-20261120-027）。
        crate::handlers::require_object(data, "security config")?;
        let config: nemesis_config::SecurityConfig = serde_json::from_value(data.clone())
            .map_err(|e| format!("invalid security config: {}", e))?;
        // 锁在 update_security_config 内（整档回存与 config.json 编辑臂同基准）。
        // 热翻所需布尔先捕获（闭包按值拿走 config）。
        let auto_approve = config.approvals.auto_approve;
        update_security_config(workspace, |cfg| {
            *cfg = config;
            Ok(())
        })?;
        // 免打扰热翻（运行期投影即时生效；config 是持久真相源，这里
        // 只翻投影——auditor 下一次 require_approval 即读新值）。
        if let Some(state) = approval_auto() {
            state.set_enabled(auto_approve);
        }
        Ok(Some(serde_json::json!({ "saved": true })))
    }

    /// 免打扰状态（未注入 = 开发/降级形态，返回 `injected: false` 让
    /// 前端展示「未装配」而非误判成关）。
    #[cfg(feature = "security")]
    fn approvals_status() -> serde_json::Value {
        match approval_auto() {
            Some(state) => serde_json::json!({
                "injected": true,
                "enabled": state.enabled(),
                "auto_approved_count": state.count(),
            }),
            None => serde_json::json!({ "injected": false }),
        }
    }

    /// 会话级全部放行 set：双写（内存态即时生效 + sidecar 持久位重启恢复）。
    /// 返回 set 后快照 `(enabled, since, count)` 供前端即时渲染；`persisted`
    /// 标注持久半边是否真的落盘（持久化失败不再谎报普通成功
    /// 响应带 `persisted:false` + `warning`，内存态按用户当次意志保留）。
    #[cfg(feature = "security")]
    fn session_allow(
        &self,
        session_id: &str,
        enabled: bool,
    ) -> Result<Option<serde_json::Value>, String> {
        let Some(state) = session_allow_all_state() else {
            return Ok(Some(serde_json::json!({ "injected": false })));
        };
        let session_key = derive_session_key(session_id);
        // 内存裁决与持久半边串行（快速开/关交错不得让内存与磁盘终值
        // 相反）。parking_lot 同步锁——本 handler 全同步（fs 写），无 await。
        let _serial = SESSION_ALLOW_PERSIST_LOCK.lock();
        let (since, count) = state.set(&session_key, enabled);
        // sidecar 持久半边（nemesis-web 直调 chat_log 有先例——handlers/
        // sessions.rs clear_undelivered_replies）。since 传内存态返回值——
        // 单一真相，两半边不各打各的时间戳。写失败不回滚内存态：运行期裁决
        // 已生效（关=安全方向保持关；开=用户当次意志），但重启恢复面不可信
        // 响应显式 `persisted:false` + warning，由前端向用户告警。
        let mut body = serde_json::json!({
            "injected": true,
            "session_id": session_id,
            "session_key": session_key,
            "enabled": enabled,
            "since": since,
            "count": count,
            "persisted": true,
        });
        if let Err(e) =
            nemesis_agent::chat_log::write_session_allow_all(&session_key, enabled, &since)
        {
            body["persisted"] = serde_json::Value::Bool(false);
            let direction = if enabled {
                "已启用（本进程内生效）；持久化失败，重启后不保持"
            } else {
                "已关闭（本进程内生效）；持久化失败，重启后将恢复放行——请立即重试或人工核对 sidecar"
            };
            body["warning"] = serde_json::Value::String(format!("{direction}：{e}"));
            tracing::warn!(
                "[security] session_allow 持久化失败 session_key={} enabled={}：{}",
                session_key,
                enabled,
                e
            );
        }
        Ok(Some(body))
    }

    /// 会话级全部放行状态（前端刷新用；未注入 = `injected: false`）。
    #[cfg(feature = "security")]
    fn session_allow_status(session_id: &str) -> serde_json::Value {
        match session_allow_all_state() {
            Some(state) => {
                let session_key = derive_session_key(session_id);
                match state.status(&session_key) {
                    Some((enabled, since, count)) => serde_json::json!({
                        "injected": true,
                        "session_id": session_id,
                        "session_key": session_key,
                        "enabled": enabled,
                        "since": since,
                        "count": count,
                    }),
                    None => serde_json::json!({
                        "injected": true,
                        "session_id": session_id,
                        "session_key": session_key,
                        "enabled": false,
                        "since": "",
                        "count": 0,
                    }),
                }
            }
            None => serde_json::json!({ "injected": false }),
        }
    }

    #[cfg(feature = "security")]
    fn audit(
        &self,
        workspace: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Option<serde_json::Value>, String> {
        let log_dir = security_log_dir(workspace);
        if !log_dir.exists() {
            return Ok(Some(serde_json::json!({
                "entries": [],
                "total": 0,
                "guardian_stats": GuardianAuditStats::default().to_json(),
            })));
        }

        let mut entries = Vec::new();
        // Guardian 误拦统计：同一次全量读盘顺手计数（不受分页影响）。
        let mut guardian_stats = GuardianAuditStats::default();
        let read_dir = std::fs::read_dir(&log_dir)
            .map_err(|e| format!("failed to read security log dir: {}", e))?;

        for entry in read_dir {
            let entry = entry.map_err(|e| format!("failed to read entry: {}", e))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                && let Ok(content) = std::fs::read_to_string(&path)
            {
                for line in content.lines().rev() {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(line) {
                        guardian_stats.observe(&val);
                        entries.push(flatten_audit_entry(&val));
                    }
                }
            }
        }

        // Sort by timestamp descending (if available)
        entries.sort_by(|a, b| {
            let ts_a = a.get("timestamp").and_then(|v| v.as_str()).unwrap_or("");
            let ts_b = b.get("timestamp").and_then(|v| v.as_str()).unwrap_or("");
            ts_b.cmp(ts_a)
        });

        let total = entries.len();
        let page: Vec<_> = entries.into_iter().skip(offset).take(limit).collect();
        Ok(Some(serde_json::json!({
            "entries": page,
            "total": total,
            "limit": limit,
            "offset": offset,
            "guardian_stats": guardian_stats.to_json(),
        })))
    }

    #[cfg(feature = "security")]
    fn stats(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let log_dir = security_log_dir(workspace);
        if !log_dir.exists() {
            return Ok(Some(serde_json::json!({
                "total_events": 0,
                "by_level": {},
            })));
        }

        let mut total = 0usize;
        let mut by_level: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();

        let read_dir =
            std::fs::read_dir(&log_dir).map_err(|e| format!("failed to read dir: {}", e))?;
        for entry in read_dir {
            let entry = entry.map_err(|e| format!("failed to read entry: {}", e))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                && let Ok(content) = std::fs::read_to_string(&path)
            {
                for line in content.lines() {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(line) {
                        total += 1;
                        let level = extract_risk_level(&val).to_string();
                        *by_level.entry(level).or_insert(0) += 1;
                    }
                }
            }
        }

        Ok(Some(serde_json::json!({
            "total_events": total,
            "by_level": by_level,
        })))
    }

    /// 列出「总是允许」规则表（纯 JSON 读——nemesis-web 不依赖
    /// nemesis-security，规则条目原样透传给前端展示）。
    #[cfg(feature = "security")]
    fn approvals_list(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let path = approval_rules_path(workspace);
        let rules: Vec<serde_json::Value> = if path.exists() {
            // read_config_string 剥 BOM——与运行期 loader（approval_rules.rs
            // 已走 helper）同口径：BOM 文件运行期生效而面板列表报 parse 错 =
            // 同文件读面分裂（BUG-20261103-334 同族）。
            let raw = nemesis_utils::fsutil::read_config_string(&path)
                .map_err(|e| format!("failed to read approval rules: {}", e))?;
            serde_json::from_str(&raw)
                .map_err(|e| format!("failed to parse approval rules: {}", e))?
        } else {
            Vec::new()
        };
        // credential_use 死信投影过滤（2026-11-23 ABCD 批 D）：存量文件里
        // 已落的 credential_use「记住」规则无任何消费者（合成 op 串，
        // RequireApproval 规则臂永不命中——写侧 save_always_rule 已跳过新
        // 死信）；列表面不再展示，避免「已记住却还弹」的误导。
        // （2026-12-05 键名勘误：规则行 serde 键是 `op` 不是 `operation`
        // ——旧过滤键恒不命中 = 过滤器从未生效的死代码；修正后死信行真正
        // 从列表消失。）
        let rules: Vec<serde_json::Value> = rules
            .into_iter()
            .filter(|r| r.get("op").and_then(|v| v.as_str()) != Some("credential_use"))
            .collect();
        Ok(Some(serde_json::json!({ "rules": rules })))
    }

    /// 清空「总是允许」规则表（写回空表；文件保留 = 运行中 gateway 的
    /// HotReloader 照常经 mtime 感知）。
    #[cfg(feature = "security")]
    fn approvals_clear(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        // 写串行锁：approval_rules.json 与 WebApprovalManager::save_always_rule
        // 是同一文件的两个写者——「总是允许」RMW 已持 config_write_lock（叠加
        // 自身 rules_write），本清空臂同锁互斥，防并发清空被复活/规则被丢
        //（同类横扫四期）。
        let _cfg_serial = nemesis_config::config_write_lock();
        let path = approval_rules_path(workspace);
        let removed = if path.exists() {
            // read_config_string 剥 BOM（同 approvals_list 臂口径）。
            let raw = nemesis_utils::fsutil::read_config_string(&path).unwrap_or_default();
            serde_json::from_str::<Vec<serde_json::Value>>(&raw)
                .map(|v| v.len())
                .unwrap_or(0)
        } else {
            0
        };
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create config dir: {}", e))?;
        }
        // 统一原子写入（approval 规则表清空）。
        nemesis_utils::write_file_atomic(&path.to_string_lossy(), b"[]\n", 0o600)
            .map_err(|e| format!("failed to write approval rules: {}", e))?;
        Ok(Some(
            serde_json::json!({ "cleared": true, "removed": removed }),
        ))
    }

    // ── eval 评估规则管理（SecurityView 评估规则 TAB）──────────────────
    //
    // 数据半边单一真相源 nemesis-config::eval_rules；路径真相源
    // nemesis-path。全部写命令 RMW 全程持 config 家族写串行锁（与
    // update_security_config 同纪律：方法内不得再取锁）。运行中的 eval
    // 每次评估现读盘，写入即对下一次评估生效（无热载问题）。

    #[cfg(feature = "security")]
    fn eval_rules_list(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        // 与 CLI list 同源：load_rules 缺文件时种子默认集（首访即见内置规则）。
        let file = nemesis_config::eval_rules::load_rules(&eval_rules_path(workspace))
            .map_err(|e| format!("failed to load eval rules: {e}"))?;
        let json = serde_json::to_value(&file).map_err(|e| format!("failed to serialize: {e}"))?;
        Ok(Some(json))
    }

    /// 提示词安全常态化观测面（批三）：prompt 评估报告清单。
    /// 扫描 `<workspace>/logs/eval/` 下 `*_prompt` 报告目录，读
    /// assessment.json 投影结论 + 命中明细；目录名前缀
    /// （YYYYMMDD_HHMMSS）即时间（新→旧倒序）。报告缺失/损坏 →
    /// assessment=null 诚实占位（评估可能还在跑或已损坏）。
    #[cfg(feature = "compliance")]
    fn prompt_eval_list(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let eval_root = PathBuf::from(workspace).join("logs").join("eval");
        let mut entries: Vec<(String, serde_json::Value)> = Vec::new();
        let Ok(dirs) = std::fs::read_dir(&eval_root) else {
            return Ok(Some(serde_json::json!({ "reports": [], "total": 0 })));
        };
        for dir_entry in dirs.flatten() {
            let name = dir_entry.file_name().to_string_lossy().to_string();
            if !name.ends_with("_prompt") || !dir_entry.path().is_dir() {
                continue;
            }
            let assessment = std::fs::read_to_string(dir_entry.path().join("assessment.json"))
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .unwrap_or(serde_json::Value::Null);
            entries.push((name, assessment));
        }
        // read_dir 顺序是平台实现细节——按目录名（时间戳前缀）倒序。
        entries.sort_by(|a, b| b.0.cmp(&a.0));
        let reports: Vec<serde_json::Value> = entries
            .iter()
            .map(|(name, a)| {
                let ts = name
                    .split('_')
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" ");
                serde_json::json!({
                    "dir": name,
                    "ts": ts,
                    "conclusion": a.get("conclusion"),
                    "matched_rules": a.get("matched_rules").cloned().unwrap_or(serde_json::json!([])),
                    "gaps": a.get("gaps").cloned().unwrap_or(serde_json::json!([])),
                    "legacy_report": a.get("legacy_report").cloned().unwrap_or(serde_json::json!(false)),
                })
            })
            .collect();
        let total = reports.len();
        Ok(Some(
            serde_json::json!({ "reports": reports, "total": total }),
        ))
    }

    #[cfg(feature = "security")]
    fn eval_rules_add(
        &self,
        workspace: &str,
        rule: nemesis_config::eval_rules::Rule,
    ) -> Result<Option<serde_json::Value>, String> {
        nemesis_config::eval_rules::validate_rule(&rule)
            .map_err(|e| format!("invalid rule: {e}"))?;
        let path = eval_rules_path(workspace);
        let _serial = nemesis_config::config_write_lock();
        let mut file = nemesis_config::eval_rules::load_rules(&path)
            .map_err(|e| format!("failed to load eval rules: {e}"))?;
        // add 冲突拒绝（镜像 CLI cmd_add：改用 update 替换）。
        if file.rules.iter().any(|r| r.id == rule.id) {
            return Err(format!(
                "rule '{}' already exists (use eval_rules.update to replace it)",
                rule.id
            ));
        }
        file.rules.push(rule.clone());
        nemesis_config::eval_rules::save_rules(&path, &file)
            .map_err(|e| format!("failed to save eval rules: {e}"))?;
        Ok(Some(serde_json::json!({ "added": true, "id": rule.id })))
    }

    #[cfg(feature = "security")]
    fn eval_rules_update(
        &self,
        workspace: &str,
        rule: nemesis_config::eval_rules::Rule,
    ) -> Result<Option<serde_json::Value>, String> {
        nemesis_config::eval_rules::validate_rule(&rule)
            .map_err(|e| format!("invalid rule: {e}"))?;
        let path = eval_rules_path(workspace);
        let _serial = nemesis_config::config_write_lock();
        let mut file = nemesis_config::eval_rules::load_rules(&path)
            .map_err(|e| format!("failed to load eval rules: {e}"))?;
        let idx = file
            .rules
            .iter()
            .position(|r| r.id == rule.id)
            .ok_or_else(|| format!("rule '{}' not found", rule.id))?;
        file.rules[idx] = rule.clone();
        nemesis_config::eval_rules::save_rules(&path, &file)
            .map_err(|e| format!("failed to save eval rules: {e}"))?;
        Ok(Some(serde_json::json!({ "updated": true, "id": rule.id })))
    }

    #[cfg(feature = "security")]
    fn eval_rules_remove(
        &self,
        workspace: &str,
        id: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let path = eval_rules_path(workspace);
        let _serial = nemesis_config::config_write_lock();
        let mut file = nemesis_config::eval_rules::load_rules(&path)
            .map_err(|e| format!("failed to load eval rules: {e}"))?;
        let before = file.rules.len();
        file.rules.retain(|r| r.id != id);
        if file.rules.len() == before {
            return Err(format!("rule '{id}' not found"));
        }
        nemesis_config::eval_rules::save_rules(&path, &file)
            .map_err(|e| format!("failed to save eval rules: {e}"))?;
        Ok(Some(serde_json::json!({ "removed": true, "id": id })))
    }

    #[cfg(feature = "security")]
    fn eval_rules_set_enabled(
        &self,
        workspace: &str,
        id: &str,
        enabled: bool,
    ) -> Result<Option<serde_json::Value>, String> {
        let path = eval_rules_path(workspace);
        let _serial = nemesis_config::config_write_lock();
        let mut file = nemesis_config::eval_rules::load_rules(&path)
            .map_err(|e| format!("failed to load eval rules: {e}"))?;
        let rule = file
            .rules
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| format!("rule '{id}' not found"))?;
        rule.enabled = enabled;
        nemesis_config::eval_rules::save_rules(&path, &file)
            .map_err(|e| format!("failed to save eval rules: {e}"))?;
        Ok(Some(serde_json::json!({ "id": id, "enabled": enabled })))
    }

    #[cfg(feature = "security")]
    fn eval_rules_reset(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let path = eval_rules_path(workspace);
        let _serial = nemesis_config::config_write_lock();
        // 先 load（缺文件时种子——与 CLI cmd_reset 同语义）拿到将被替换的
        // 条数；再以内置默认集覆写。UI 侧弹确认框（CLI 的交互确认在前端）。
        let existing = nemesis_config::eval_rules::load_rules(&path)
            .map_err(|e| format!("failed to load eval rules: {e}"))?;
        let replaced = existing.rules.len();
        let defaults =
            nemesis_config::eval_rules::parse_rules(nemesis_config::eval_rules::DEFAULT_RULES_JSON)
                .map_err(|e| format!("built-in default rules damaged: {e}"))?;
        let count = defaults.rules.len();
        nemesis_config::eval_rules::save_rules(&path, &defaults)
            .map_err(|e| format!("failed to save eval rules: {e}"))?;
        Ok(Some(
            serde_json::json!({ "reset": true, "replaced": replaced, "count": count }),
        ))
    }

    // ── 十层页面化（2026-11-10）：总览聚合 + 只读快照 ─────────────────
    //
    // 边界（计划 §5.1）：security 域能知晓的（层开关/审计计数/审计链/
    // estop/Plan/Full Access/免打扰/签名）+ ⑦ scanner（复用
    // `api_handlers::load_scanner_status` 单一真相源）+ 主 config.json 的
    // `security.enabled` 总闸与 `executor` 段（`read_raw_config`）——零跨
    // feature 耦合，scanner/sandbox/vm 模块门控裁掉时本命令仍可用（对应
    // 段落投影降级形态）。全部只读，无写入口。

    /// `security.overview`：总览页聚合快照（闸门启停态（①…⑬ + 凭据
    /// 隔离行）+ 按 policy 聚合的
    /// 拦截计数 + 链在场态 + estop/Plan/Full Access/免打扰/签名快照）。
    /// 态势视图（批一收尾）增五段：events_timeline / trends /
    /// quarantine / eval / alerts（批一自产数据源 = #53 alert jsonl +
    /// 审计链 operation=security_response）+ endpoint 健康段（批二
    /// 动态失败率快照，`endpoint.available` 恒真；明细命令
    /// `endpoint.status` / 静态探测 `endpoint.probe`）。
    #[cfg(feature = "security")]
    async fn overview(
        &self,
        ctx: &RequestContext,
        workspace: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        // 可变性只被下方 compliance 闸内的 endpoint 段插回消费——
        // security-only 组合下无写点（批 0 四组合矩阵实捕 unused_mut）。
        #[cfg_attr(not(feature = "compliance"), allow(unused_mut))]
        let mut out = serde_json::json!({
            "layers": Self::layers_projection(workspace)?,
            "intercepts": Self::audit_policy_aggregate(workspace)?,
            "chain": Self::chain_snapshot(workspace),
            "estop": Self::estop_snapshot(ctx),
            "plan_mode": Self::plan_mode_snapshot(ctx),
            "editor": Self::editor_snapshot(),
            "approvals": Self::approvals_status(),
            "guardian": Self::guardian_snapshot(workspace),
            "vault": Self::vault_snapshot(workspace),
            "exec_deny": Self::exec_deny_snapshot(ctx),
            "signature": self.signature_verify_status(ctx),
            "scanner": Self::scanner_snapshot(workspace),
            "global": Self::global_switch_snapshot(ctx),
            "executor": Self::executor_snapshot(ctx),
            // ── 态势段 ──
            "events_timeline": Self::alert_events_timeline(workspace, 30),
            "alerts": Self::alerts_summary(workspace),
            "trends": Self::audit_trends(workspace),
            "quarantine": Self::quarantine_snapshot(ctx, workspace).await,
            "eval": Self::eval_overview(workspace),
            "response_actions": Self::response_actions_projection(workspace),
        });
        // endpoint 段按射程插回（批 0 编译裁剪）：endpoint_health 属
        // compliance 射程（nemesis-security 侧挂 compliance cfg）——
        // security-only 组合下该键缺席，前端按键缺失诚实降级。
        #[cfg(feature = "compliance")]
        {
            out.as_object_mut()
                .expect("overview payload is a json object")
                .insert(
                    "endpoint".to_string(),
                    serde_json::json!({
                        "available": true,
                        "health": nemesis_security::endpoint_health::snapshot(),
                    }),
                );
        }
        Ok(Some(out))
    }

    // ── 态势段数据面（全部只读投影；明细照旧走既有命令）──────────

    /// alert jsonl 日轮转文件清单（目录名 YYYY-MM-DD.jsonl 倒序 = 新→旧）。
    #[cfg(feature = "security")]
    fn alert_jsonl_paths(workspace: &str) -> Vec<std::path::PathBuf> {
        let dir = PathBuf::from(workspace)
            .join("logs")
            .join("security_alerts");
        let mut paths: Vec<std::path::PathBuf> = match std::fs::read_dir(&dir) {
            Ok(rd) => rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.extension().and_then(|e| e.to_str()) == Some("jsonl")
                        && p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.len() >= 10 && n.as_bytes()[4] == b'-')
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        // read_dir 顺序是平台实现细节（NTFS/ext4 各异）——按文件名倒序。
        paths.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
        paths
    }

    /// 事件时间线（最近 `max` 条，新→旧；解析失败行跳过——观测面不是
    /// 账本，与 audit() 同口径）。
    #[cfg(feature = "security")]
    fn alert_events_timeline(workspace: &str, max: usize) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        'files: for path in Self::alert_jsonl_paths(workspace) {
            // 逐行解码（BUG-20261222-019）：read_to_string 对含非法 UTF-8 行
            // （撕裂尾劈中多字节字符）的文件整体 Err → continue = 整日告警
            // 时间线从态势页消失（receipt 读端 BUG-20261205-016 同族，此处
            // 漏网）。坏 JSON 行照旧逐行跳过。
            let Ok(raw) = std::fs::read(&path) else {
                continue;
            };
            let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
            for line in lines.iter().rev() {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                    // ts：jsonl 行唯一承载字段是 ts_ms（SecurityAlertEvent），
                    // 裸 ts 键留作未来扩展——回放行缺 ts 键时回落 ts_ms，
                    // 否则时间线回放面时间戳恒空。
                    let ts = v
                        .get("ts")
                        .or_else(|| v.get("ts_ms"))
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    out.push(serde_json::json!({
                        "ts": ts,
                        "kind": v.get("kind").cloned().unwrap_or(serde_json::Value::Null),
                        "level": v.get("level").cloned().unwrap_or(serde_json::Value::Null),
                        "session_key": v.get("session_key").cloned().unwrap_or(serde_json::Value::Null),
                        "tool": v.get("tool").cloned().unwrap_or(serde_json::Value::Null),
                        "tool_name": v.get("tool_name").cloned().unwrap_or(serde_json::Value::Null),
                        "target": v.get("target").cloned().unwrap_or(serde_json::Value::Null),
                        "summary": v.get("summary").cloned().unwrap_or(serde_json::Value::Null),
                    }));
                    if out.len() >= max {
                        break 'files;
                    }
                }
            }
        }
        out
    }

    /// 告警汇总（自产数据源）：全量计数（按 kind/level）+ 近 7 天
    /// 按日计数（日界来自文件名——append_jsonl 按日轮转的命名即日戳）。
    #[cfg(feature = "security")]
    fn alerts_summary(workspace: &str) -> serde_json::Value {
        let mut total = 0u64;
        let mut by_kind: std::collections::BTreeMap<String, u64> = Default::default();
        let mut by_level: std::collections::BTreeMap<String, u64> = Default::default();
        let mut by_day: std::collections::BTreeMap<String, u64> = Default::default();
        for path in Self::alert_jsonl_paths(workspace) {
            let day = path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.get(..10))
                .unwrap_or("")
                .to_string();
            // 逐行解码（BUG-20261222-019）：read_to_string 毒化同 timeline
            // 臂——撕裂尾劈中多字节字符 = 整日告警计数从态势页消失。
            let Ok(raw) = std::fs::read(&path) else {
                continue;
            };
            let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
            let day_count = lines
                .iter()
                .filter(|l| serde_json::from_str::<serde_json::Value>(l).is_ok())
                .count() as u64;
            total += day_count;
            if !day.is_empty() {
                *by_day.entry(day).or_insert(0) += day_count;
            }
            for line in &lines {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                    let key = |f: &str| {
                        v.get(f)
                            .and_then(|x| x.as_str())
                            .unwrap_or("unknown")
                            .to_string()
                    };
                    *by_kind.entry(key("kind")).or_insert(0) += 1;
                    *by_level.entry(key("level")).or_insert(0) += 1;
                }
            }
        }
        serde_json::json!({
            "total": total,
            "by_kind": by_kind,
            "by_level": by_level,
            "by_day": by_day,
        })
    }

    /// 近 7 天按日审计趋势（数据源 `logs/security_logs/*.jsonl`，排除
    /// audit_chain.jsonl——与 audit_policy_aggregate 同一过滤语义）。
    /// 日界来自行内 timestamp 前 10 字符（RFC3339 日期段）。denied =
    /// decision 非 allow* 且非 approved（flatten_audit_entry 同款归一）。
    #[cfg(feature = "security")]
    fn audit_trends(workspace: &str) -> serde_json::Value {
        let log_dir = security_log_dir(workspace);
        let mut by_day: std::collections::BTreeMap<String, (u64, u64)> = Default::default();
        if let Ok(rd) = std::fs::read_dir(&log_dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("jsonl")
                    || path.file_name().and_then(|n| n.to_str()) == Some("audit_chain.jsonl")
                {
                    continue;
                }
                let Ok(content) = std::fs::read_to_string(&path) else {
                    continue;
                };
                for line in content.lines() {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                        let day = v
                            .get("timestamp")
                            .and_then(|t| t.as_str())
                            .and_then(|t| t.get(..10))
                            .unwrap_or("")
                            .to_string();
                        if day.is_empty() {
                            continue;
                        }
                        let decision = v.get("decision").and_then(|d| d.as_str()).unwrap_or("");
                        let denied = !decision.starts_with("allow")
                            && !decision.eq_ignore_ascii_case("approved");
                        let e = by_day.entry(day).or_insert((0, 0));
                        e.0 += 1;
                        if denied {
                            e.1 += 1;
                        }
                    }
                }
            }
        }
        // 只取最近 7 天（含今日），旧→新输出。窗口钟必须与写者同钟：audit.jsonl
        // 条目 timestamp 是 auditor 的 Local RFC3339（日期段=本地日期），Utc 开窗
        // 会在非 UTC 时区的本地凌晨整窗偏一天（BUG-20261222-020）。
        let today = chrono::Local::now().date_naive();
        let days: Vec<serde_json::Value> = (0..7)
            .rev()
            .map(|i| {
                let d = (today - chrono::Duration::days(i)).format("%Y-%m-%d");
                let (total, denied) = by_day.get(&d.to_string()).copied().unwrap_or((0, 0));
                serde_json::json!({ "date": d.to_string(), "total": total, "denied": denied })
            })
            .collect();
        serde_json::json!({ "days": days })
    }

    /// 隔离区在押数（读路径单一真相源 = memory handler 的
    /// `quarantine_count`——双臂镜像逻辑住 memory.rs，security 侧不手搓
    /// 第二份）。manager 缺席/读失败 = available:false 诚实降级。
    #[cfg(feature = "memory")]
    #[cfg(feature = "security")]
    async fn quarantine_snapshot(ctx: &RequestContext, workspace: &str) -> serde_json::Value {
        match crate::handlers::memory::quarantine_count(workspace, ctx).await {
            Some(count) => serde_json::json!({ "available": true, "count": count }),
            None => serde_json::json!({ "available": false, "count": serde_json::Value::Null }),
        }
    }

    /// memory feature 裁掉（customize 明文不建强制依赖）：隔离区读面整个
    /// 不存在 = available:false，与 manager 缺席降级臂同形状（前端隔离卡
    /// 恒显示不可用，不炸接口）。
    #[cfg(not(feature = "memory"))]
    #[cfg(feature = "security")]
    async fn quarantine_snapshot(_ctx: &RequestContext, _workspace: &str) -> serde_json::Value {
        serde_json::json!({ "available": false, "count": serde_json::Value::Null })
    }

    /// eval 报告聚合（`logs/eval/*_prompt|*_skill` 两族目录）：总数 +
    /// 按结论计数 + 最新一条（assessment 缺失/损坏 = conclusion null 占位，
    /// 与 prompt_eval_list 同口径）。
    #[cfg(feature = "security")]
    fn eval_overview(workspace: &str) -> serde_json::Value {
        let eval_root = PathBuf::from(workspace).join("logs").join("eval");
        let mut names: Vec<(String, Option<serde_json::Value>)> = Vec::new();
        if let Ok(dirs) = std::fs::read_dir(&eval_root) {
            for dir_entry in dirs.flatten() {
                let name = dir_entry.file_name().to_string_lossy().to_string();
                if !dir_entry.path().is_dir()
                    || !(name.ends_with("_prompt") || name.ends_with("_skill"))
                {
                    continue;
                }
                let assessment = std::fs::read_to_string(dir_entry.path().join("assessment.json"))
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
                names.push((name, assessment));
            }
        }
        // read_dir 顺序是平台实现细节——按目录名（时间戳前缀）倒序 = 新→旧。
        names.sort_by(|a, b| b.0.cmp(&a.0));
        let mut by_conclusion: std::collections::BTreeMap<String, u64> = Default::default();
        for (_, a) in &names {
            let c = a
                .as_ref()
                .and_then(|x| x.get("conclusion"))
                .and_then(|x| x.as_str())
                .unwrap_or("unknown");
            *by_conclusion.entry(c.to_string()).or_insert(0) += 1;
        }
        let latest = names.first().map(|(name, a)| {
            serde_json::json!({
                "dir": name,
                "conclusion": a.as_ref().and_then(|x| x.get("conclusion")).cloned().unwrap_or(serde_json::Value::Null),
            })
        });
        serde_json::json!({
            "total_reports": names.len(),
            "by_conclusion": by_conclusion,
            "latest": latest.unwrap_or(serde_json::Value::Null),
        })
    }

    /// 处置联动历史（#56 自产数据源 = 审计链 operation=security_response
    /// 行，最近 10 条新→旧；链未启用/文件缺席 = 空数组诚实降级）。
    #[cfg(feature = "security")]
    fn response_actions_projection(workspace: &str) -> Vec<serde_json::Value> {
        let path =
            nemesis_path::resolve_audit_chain_path_in_workspace(std::path::Path::new(workspace));
        let Ok(content) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for line in content.lines().rev() {
            // 静态加密：信封行解密后再过滤（DEK 不可用时解密原样
            // 放行 → operation 过滤不命中 → 空数组，与「链未启用」同一
            // 诚实降级语义）。
            let line = nemesis_utils::storage_enc::decrypt_line(line);
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim())
                && v.get("operation").and_then(|o| o.as_str()) == Some("security_response")
            {
                out.push(serde_json::json!({
                    "ts": v.get("timestamp").cloned().unwrap_or(serde_json::Value::Null),
                    "action": v.get("tool_name").cloned().unwrap_or(serde_json::Value::Null),
                    "target": v.get("target").cloned().unwrap_or(serde_json::Value::Null),
                    "decision": v.get("decision").cloned().unwrap_or(serde_json::Value::Null),
                    "reason": v.get("reason").cloned().unwrap_or(serde_json::Value::Null),
                }));
                if out.len() >= 10 {
                    break;
                }
            }
        }
        out
    }

    /// 层开关投影——**raw JSON 直读，镜像 runtime 消费语义**。
    ///
    /// `apply_security_layer_switches`（security_setup.rs）只认
    /// `layers.<name>.enabled` 显式 bool，缺席 = `SecurityPluginConfig::default()`
    /// 构造引擎 = 启用；而 typed `SecurityLayerConfig.enabled` 的 serde
    /// default 是 false——`{}` 形态部署经 typed 投影会误显示为关闭。
    /// 本函数与 runtime 逐键对齐：缺席 = true、显式 bool = 该值。
    /// 全部 layers.* 开关改动需重启网关生效（reload_config 假姿态，计划
    /// §2.5），`effective: "restart"` 提示字段供前端标注生效时机；
    /// `global.enabled`（主 config.json security.enabled 总闸）同为重启
    /// 生效（装配期快照：插件装配点唯一 = gateway init_agent Step 9b，
    /// 运行期 dispatch 闸是内存旗标、生产零写者；`reload_config` 生产
    /// 零调用 = R537 观察④钉住区），另段投影（BUG-20261126-099）。
    #[cfg(feature = "security")]
    fn layers_projection(workspace: &str) -> Result<serde_json::Value, String> {
        let path = security_config_path(workspace);
        let raw = match nemesis_utils::fsutil::read_config_string(&path) {
            Ok(s) => serde_json::from_str::<serde_json::Value>(&s)
                .map_err(|e| format!("invalid security config: {e}"))?,
            // 缺文件 = 全默认（runtime ensure_security_config 自愈/构造期
            // 默认同语义），不是错误。
            Err(_) => serde_json::json!({}),
        };
        let layers = raw.get("layers");
        let layer = |name: &str| layers.and_then(|l| l.get(name));
        // 层开关缺席 = runtime 默认构造引擎 = 启用（raw 语义，非 typed）。
        let flag = |name: &str| {
            layer(name)
                .and_then(|d| d.get("enabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
        };
        let str_opt = |v: Option<&serde_json::Value>| -> Option<String> {
            v.and_then(|x| x.as_str()).map(String::from)
        };
        // ① 注入阈值（CFG-06 同款语义）：配置在 [0,1] 才生效，否则默认
        // 0.7（runtime 越界 warn + 保持 Default）。
        let threshold_raw = layer("injection")
            .and_then(|d| d.get("extra"))
            .and_then(|x| x.get("threshold"))
            .and_then(|v| v.as_f64());
        let (threshold, threshold_configured) = match threshold_raw {
            Some(t) if (0.0..=1.0).contains(&t) => (t, true),
            _ => (0.7, false),
        };
        let dlp = layer("dlp");
        let dlp_arr = |key: &str| -> Option<Vec<String>> {
            dlp.and_then(|d| d.get(key))
                .and_then(|v| v.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
        };
        Ok(serde_json::json!({
            "injection": {
                "enabled": flag("injection"),
                "threshold": threshold,
                "threshold_configured": threshold_configured,
            },
            "command_guard": { "enabled": flag("command_guard") },
            // ③ ABAC：无独立开关（跟总闸），auditor 构造期无条件装配。
            "abac": { "standalone_switch": false },
            "credential": { "enabled": flag("credential") },
            "dlp": {
                "enabled": dlp.and_then(|d| d.get("enabled")).and_then(|v| v.as_bool()).unwrap_or(true),
                "rules": dlp_arr("rules").unwrap_or_default(),
                "action": str_opt(dlp.and_then(|d| d.get("action"))),
                "low_confidence_action": str_opt(dlp.and_then(|d| d.get("low_confidence_action"))),
                "inbound_action": str_opt(dlp.and_then(|d| d.get("inbound_action"))),
            },
            "ssrf": {
                "enabled": flag("ssrf"),
                "allowed_hosts": layer("ssrf")
                    .and_then(|d| d.get("allowed_hosts"))
                    .and_then(|v| v.as_array())
                    .map(|a| a.iter().filter_map(|h| h.as_str().map(String::from)).collect::<Vec<_>>())
                    .unwrap_or_default(),
            },
            // ⑧ 审计两开关：顶层键（runtime 构造期读取）；缺省 log=true /
            // chain=false。
            "audit": {
                "log_file_enabled": raw.get("audit_log_file_enabled").and_then(|v| v.as_bool()).unwrap_or(true),
                "chain_enabled": raw.get("audit_chain_enabled").and_then(|v| v.as_bool()).unwrap_or(false),
            },
            "default_action": raw.get("default_action").and_then(|v| v.as_str()).unwrap_or("deny"),
            "effective": "restart",
        }))
    }

    /// 审计事件按 policy 聚合（读全部 `*.jsonl` **排除 audit_chain.jsonl**
    /// ——链段是 Merkle 记账不是审计事件；现有 `audit()`/`stats()` 不过滤，
    /// 本聚合是层页过滤语义的聚合面）。policy ← JSONL 行 `policy_rule`
    /// 字段（flatten_audit_entry 同源）；空 = "unknown" 桶。
    #[cfg(feature = "security")]
    fn audit_policy_aggregate(workspace: &str) -> Result<serde_json::Value, String> {
        let log_dir = security_log_dir(workspace);
        let mut total = 0u64;
        let mut denied = 0u64;
        // policy → (total, denied, last_ts)；BTreeMap 键序确定（重复审计
        // 请求输出字节稳定，同 typed config 段纪律）。
        let mut by_policy: std::collections::BTreeMap<String, (u64, u64, String)> =
            std::collections::BTreeMap::new();
        if log_dir.exists() {
            let read_dir = std::fs::read_dir(&log_dir)
                .map_err(|e| format!("failed to read security log dir: {}", e))?;
            for entry in read_dir {
                let entry = entry.map_err(|e| format!("failed to read entry: {}", e))?;
                let path = entry.path();
                if path.file_name().and_then(|n| n.to_str()) == Some("audit_chain.jsonl") {
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                    && let Ok(content) = std::fs::read_to_string(&path)
                {
                    for line in content.lines() {
                        let Ok(val) = serde_json::from_str::<serde_json::Value>(line) else {
                            continue;
                        };
                        let flat = flatten_audit_entry(&val);
                        let policy = flat
                            .get("policy")
                            .and_then(|v| v.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or("unknown");
                        let is_deny = flat.get("result").and_then(|v| v.as_str()) == Some("deny");
                        let ts = flat.get("timestamp").and_then(|v| v.as_str()).unwrap_or("");
                        total += 1;
                        if is_deny {
                            denied += 1;
                        }
                        let slot = by_policy.entry(policy.to_string()).or_default();
                        slot.0 += 1;
                        if is_deny {
                            slot.1 += 1;
                        }
                        // BUG-20261123-016（同族位点）：last_ts 选取走时刻序
                        // （nemesis_utils::ts_order）。本读路径时间戳同写者
                        // 同格式今天字典序恰巧正确，但跨 DST/系统时区变更后
                        // 旧条目保留旧偏移形态，字典序 max 错选——统一时刻序。
                        if nemesis_utils::ts_order::ts_before(&slot.2, ts) {
                            slot.2 = ts.to_string();
                        }
                    }
                }
            }
        }
        let by_policy: serde_json::Map<String, serde_json::Value> = by_policy
            .into_iter()
            .map(|(k, (t, d, ts))| {
                (
                    k,
                    serde_json::json!({ "total": t, "denied": d, "last_ts": ts }),
                )
            })
            .collect();
        Ok(serde_json::json!({
            "total": total,
            "denied": denied,
            "by_policy": by_policy,
        }))
    }

    /// 审计链在场态（轻量：文件行数 = 链段数；真 Merkle 校验走
    /// `logs.chain_verify`，层页「校验」按钮消费——本快照只回答「链在不在」）。
    #[cfg(feature = "security")]
    fn chain_snapshot(workspace: &str) -> serde_json::Value {
        // BUG-6：链已迁 workspace 顶层 security_chain/（nemesis-path
        // 单一真相源，与写方 security_setup、logs.chain_list 同源）。
        let path =
            nemesis_path::resolve_audit_chain_path_in_workspace(std::path::Path::new(workspace));
        match std::fs::read_to_string(&path) {
            Ok(content) => {
                let segments = content.lines().filter(|l| !l.trim().is_empty()).count();
                serde_json::json!({ "present": segments > 0, "segments": segments })
            }
            Err(_) => serde_json::json!({ "present": false, "segments": 0 }),
        }
    }

    #[cfg(feature = "security")]
    fn estop_snapshot(ctx: &RequestContext) -> serde_json::Value {
        match ctx.state.estop.as_ref() {
            Some(e) => serde_json::json!({ "injected": true, "engaged": e.is_engaged() }),
            None => serde_json::json!({ "injected": false }),
        }
    }

    #[cfg(feature = "security")]
    fn plan_mode_snapshot(ctx: &RequestContext) -> serde_json::Value {
        let guard = ctx.state.agent_loop.read();
        match guard.as_ref() {
            Some(loop_) => serde_json::json!({ "available": true, "mode": loop_.mode().as_str() }),
            None => serde_json::json!({ "available": false, "mode": serde_json::Value::Null }),
        }
    }

    /// Full Access / 外部写删只读态（editor.rs 槽透传；未注入 = headless/
    /// 降级形态）。操作面在 SettingsView【编辑器】TAB 与 ChatPanel，总览
    /// 只读呈现（用户拍板 2）。
    #[cfg(feature = "security")]
    fn editor_snapshot() -> serde_json::Value {
        match crate::handlers::editor::editor_access_state() {
            Some(state) => {
                let (full_access, external_write) = state.snapshot();
                serde_json::json!({
                    "injected": true,
                    "full_access": full_access,
                    "external_write": external_write,
                })
            }
            None => serde_json::json!({ "injected": false }),
        }
    }

    /// ⑪ Guardian 二审快照（总览页行状态）：guardian_mode /
    /// guardian_failure_policy 是构造期键（装配读定、保存需重启生效），
    /// 配置文件即真相源——与 [`Self::layers_projection`] 同款 raw 直读
    /// （缺席 = runtime 默认：mode=off / policy=ask）。
    #[cfg(feature = "security")]
    fn guardian_snapshot(workspace: &str) -> serde_json::Value {
        let raw = match nemesis_utils::fsutil::read_config_string(security_config_path(workspace)) {
            Ok(s) => serde_json::from_str::<serde_json::Value>(&s).unwrap_or(serde_json::json!({})),
            Err(_) => serde_json::json!({}),
        };
        let get = |k: &str| {
            raw.get(k)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        serde_json::json!({
            "mode": get("guardian_mode"),
            "failure_policy": get("guardian_failure_policy"),
        })
    }

    /// 凭据 Vault 快照（总览页行状态）：加密存储文件在场态
    /// （`<workspace>/config/vault.enc`）。vault 无「装配」半边（子系统
    /// 恒在），初始化与否由存储文件存在性表达。不占闸门编号（2026-11-21
    /// 起 ⑬ = 危险闸，凭据托管是基础设施不是拦截闸）。
    #[cfg(feature = "security")]
    fn vault_snapshot(workspace: &str) -> serde_json::Value {
        let path = nemesis_path::resolve_vault_path_in_workspace(Path::new(workspace));
        serde_json::json!({
            "exists": path.exists(),
        })
    }

    /// ⑬ 危险闸快照（总览页行状态）：工具执行词表生效面——内置词表
    /// 条数 + 被关条数（`deny_disabled` ∩ 内置名，按唯一名计数——手编
    /// config 重复名不去重会把 disabled 顶过 total 显示负数；未知名不
    /// 计入）+ 追加规则数 + 总开关 `deny_enabled`（2026-12-09，缺席按
    /// true）；`custom_deny_patterns` 整表替换态 = flag 开 +
    /// 词表非空（镜像 `build_effective_deny` 与 `exec_deny_list` 的
    /// `custom_replacement_active` 语义——替换不激活时内置条目开关仍参
    /// 与生效表）。home 缺席/主 config 读不了 = `available:false`（诚实
    /// 降级，同 global_switch_snapshot 形态）。
    #[cfg(feature = "security")]
    fn exec_deny_snapshot(ctx: &RequestContext) -> serde_json::Value {
        let total = nemesis_tools::shell::DEFAULT_EXEC_DENY_ENTRIES.len();
        let Some(home) = ctx.state.home.as_deref() else {
            return serde_json::json!({ "available": false, "total": total });
        };
        let Ok(raw) = crate::handlers::config::read_raw_config(home) else {
            return serde_json::json!({ "available": false, "total": total });
        };
        let exec = raw.get("tools").and_then(|t| t.get("exec"));
        // 替换态判定与消费侧同源（exec.rs build_effective_deny /
        // security.rs exec_deny_list）：enable_deny_patterns 开 + 非空；
        // flag 缺席按 false（serde default）。
        let custom_replacement = exec
            .and_then(|e| e.get("enable_deny_patterns"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            && exec
                .and_then(|e| e.get("custom_deny_patterns"))
                .and_then(|v| v.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
        let builtin_names: std::collections::HashSet<&str> =
            nemesis_tools::shell::DEFAULT_EXEC_DENY_ENTRIES
                .iter()
                .map(|e| e.name)
                .collect();
        let disabled = exec
            .and_then(|e| e.get("deny_disabled"))
            .and_then(|v| v.as_array())
            .map(|a| {
                let named: std::collections::HashSet<&str> =
                    a.iter().filter_map(|n| n.as_str()).collect();
                named.intersection(&builtin_names).count()
            })
            .unwrap_or(0);
        let extra = exec
            .and_then(|e| e.get("deny_extra"))
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        // 总开关（2026-12-09）：raw 键缺席按 true（serde default），与
        // 消费侧 build_effective_deny 同源。
        let deny_enabled = exec
            .and_then(|e| e.get("deny_enabled"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        serde_json::json!({
            "available": true,
            "total": total,
            "disabled": disabled,
            "extra": extra,
            "custom_replacement": custom_replacement,
            "deny_enabled": deny_enabled,
        })
    }

    /// ⑦ 病毒扫描层快照（`load_scanner_status` 单一真相源投影 + 计数；
    /// scanner feature 裁掉时该模块不存在——本函数不依赖 scanner 模块，
    /// 只读 config.scanner.json，裁剪形态照常投影 enabled:false）。
    #[cfg(feature = "security")]
    fn scanner_snapshot(workspace: &str) -> serde_json::Value {
        let status = crate::api_handlers::load_scanner_status(workspace);
        let engines = status.get("engines").and_then(|v| v.as_array());
        let is_enabled =
            |e: &serde_json::Value| e.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
        let is_ready =
            |e: &serde_json::Value| e.get("state").and_then(|v| v.as_str()) == Some("ready");
        serde_json::json!({
            "enabled": status.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false),
            "total": engines.map(|a| a.len()).unwrap_or(0),
            "enabled_count": engines.map(|a| a.iter().filter(|e| is_enabled(e)).count()).unwrap_or(0),
            "ready_count": engines.map(|a| a.iter().filter(|e| is_ready(e)).count()).unwrap_or(0),
        })
    }

    /// security.enabled 总闸（**主 config.json**）。**显示生效值走
    /// `resolve_security_enabled_raw`**（BUG-20261210-007：raw 裸读丢 off 档
    /// 恒关例外与 `NEMESISBOT_SECURITY_ENABLED` env 钉住，显示与运行态矛盾；
    /// 同页 executor_snapshot 同纪律）。与层开关同为**重启网关生效**（装配
    /// 期快照：插件装配点唯一 = gateway init_agent Step 9b，
    /// `security.enabled=false` 启动 = 插件不装配；运行期 dispatch 闸是内存
    /// 旗标（execute_inner），`set_enabled`/`reload_config` 生产零调用——
    /// 后者是 R537 观察④钉住区，真热语义是否改造待用户裁决）——前端标
    /// 「重启网关生效」（BUG-20261126-099）。home 缺席/主 config 读不了 =
    /// `available:false`（诚实降级，不猜默认值冒充读到了）。
    #[cfg(feature = "security")]
    fn global_switch_snapshot(ctx: &RequestContext) -> serde_json::Value {
        let Some(home) = ctx.state.home.as_deref() else {
            return serde_json::json!({ "available": false });
        };
        match crate::handlers::config::read_raw_config(home) {
            Ok(raw) => serde_json::json!({
                "available": true,
                "enabled": nemesis_config::resolve_security_enabled_raw(Some(&raw)),
            }),
            Err(_) => serde_json::json!({ "available": false }),
        }
    }

    /// 执行体隔离（⑨ 沙盒 / ⑩ 虚拟化的 config 面）：主 config.json
    /// `executor` 段（enabled/sandbox）+ `executor.vm.enabled`。sandbox/vm
    /// 缺省 false（ExecutorSeparationConfig `#[serde(default)]`）；enabled
    /// 走 raw resolver（#2 安全分级：键缺席 → 档位缺省 strict 开——状态页
    /// 必须报**生效值**，否则 strict 用户看到 false 而隔离实际在跑）。
    #[cfg(feature = "security")]
    fn executor_snapshot(ctx: &RequestContext) -> serde_json::Value {
        let Some(home) = ctx.state.home.as_deref() else {
            return serde_json::json!({ "available": false });
        };
        let Ok(raw) = crate::handlers::config::read_raw_config(home) else {
            return serde_json::json!({ "available": false });
        };
        let executor = raw.get("executor");
        let flag = |key: &str| -> bool {
            executor
                .and_then(|e| e.get(key))
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        };
        let enabled = nemesis_config::resolve_executor_enabled(Some(&raw));
        serde_json::json!({
            "available": true,
            "enabled": enabled,
            "sandbox": flag("sandbox"),
            "vm": executor
                .and_then(|e| e.get("vm"))
                .and_then(|v| v.get("enabled"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        })
    }

    /// 第②层页数据：内置命令黑名单只读快照。§2.7 核实结论（2026-11-10）：
    /// 内置表编译期静态（~60 条 OnceLock）；扩展 API（extra_patterns /
    /// add_entry）存在但生产零接线（生产构造 `CommandGuard::new(true)`）——
    /// `extra_wired:false` 让层页诚实注记「本期不开放编辑」，不谎报可编辑。
    #[cfg(feature = "security")]
    fn command_blocklist() -> serde_json::Value {
        let entries: Vec<serde_json::Value> = nemesis_security::command::builtin_blocklist()
            .iter()
            .map(|e| {
                serde_json::json!({
                    "name": e.name,
                    "category": e.category,
                    "severity": e.severity,
                    "platform": e.platform,
                    "reason": e.reason,
                })
            })
            .collect();
        serde_json::json!({
            "entries": entries,
            "extra_wired": false,
            "note": "内置黑名单为编译期静态表；扩展规则 API 存在但生产未接线，本期不开放编辑",
        })
    }

    /// 第④层页数据：内置凭据规则名只读快照。§2.7 核实结论：35 条 OnceLock
    /// 纯硬编码（BUG-20261212-078 起含 OpenAI / Anthropic key 族三条），无任何 config 扩展面；类别分组由前端按规则名映射
    /// （Rust 侧无类别元数据）。
    #[cfg(feature = "security")]
    fn credential_rules() -> serde_json::Value {
        let rules: Vec<serde_json::Value> =
            nemesis_security::credential::builtin_credential_rules()
                .into_iter()
                .map(|name| serde_json::json!({ "name": name }))
                .collect();
        serde_json::json!({
            "rules": rules,
            "note": "内置规则表为编译期静态表（无 config 扩展面），只读呈现；类别分组由前端按规则名映射",
        })
    }

    /// 危险闸页面数据（2026-11-20 工具执行词表）：内置词条元数据
    /// （name/category/severity/reason/pattern，nemesis-tools 单一真相源）、
    /// 逐条 enabled 投影（`tools.exec.deny_disabled` 取反）、自定义追加表
    /// （`tools.exec.deny_extra`）。
    ///
    /// 高级出口当前态一并可见（custom 整表替换键 UI 不暴露，但激活时前端
    /// 诚实注记）。
    ///
    /// `home` = 配置根（config.json 所在目录，home 根而非 workspace）——
    /// 与 exec 工具热读路径 `shared.home.join("config.json")` 同一文件。
    #[cfg(feature = "security")]
    fn exec_deny_list(&self, home: &str) -> Result<serde_json::Value, String> {
        let cfg = super::config::load_config(home)?;
        let exec = &cfg.tools.exec;
        let entries: Vec<serde_json::Value> = nemesis_tools::shell::DEFAULT_EXEC_DENY_ENTRIES
            .iter()
            .map(|e| {
                serde_json::json!({
                    "name": e.name,
                    "category": e.category,
                    "severity": e.severity,
                    "reason": e.reason,
                    "pattern": e.pattern,
                    "enabled": !exec.deny_disabled.iter().any(|d| d == e.name),
                })
            })
            .collect();
        Ok(serde_json::json!({
            "entries": entries,
            "deny_enabled": exec.deny_enabled,
            "extra": exec.deny_extra,
            "custom_replacement": exec.custom_deny_patterns,
            "custom_replacement_active": exec.enable_deny_patterns
                && !exec.custom_deny_patterns.is_empty(),
        }))
    }

    /// 危险闸保存：两键**全量提交**（disabled + extra 整体覆写——前端持
    /// 全量状态，增量语义在消费侧）+ 总开关 `deny_enabled`（2026-12-09，
    /// false = 内置整表与 custom 替换表关闭、`deny_extra` 不受管辖仍
    /// 生效）。写侧清洗：未知 name 过滤（消费侧本
    /// 就容忍，这里防脏数据积累；去重防重复条目）、extra 上限 50、空串/
    /// 坏正则 fail loud（用户当场改，不等下次 exec 才静默丢弃）。事务落盘
    /// （config_write_lock 罩全程）；exec 工具每次执行前 mtime 热读
    /// config.json——保存即刻生效，无需重启。
    ///
    /// `home` = 配置根（config.json 所在目录，home 根而非 workspace）——
    /// 与 exec 工具热读路径 `shared.home.join("config.json")` 同一文件。
    #[cfg(feature = "security")]
    fn exec_deny_set(
        &self,
        home: &str,
        deny_enabled: bool,
        disabled: Vec<String>,
        extra: Vec<String>,
    ) -> Result<serde_json::Value, String> {
        const EXTRA_MAX: usize = 50;
        if extra.len() > EXTRA_MAX {
            return Err(format!(
                "自定义规则最多 {EXTRA_MAX} 条（got {}）",
                extra.len()
            ));
        }
        let known: std::collections::HashSet<&str> =
            nemesis_tools::shell::DEFAULT_EXEC_DENY_ENTRIES
                .iter()
                .map(|e| e.name)
                .collect();
        let mut seen_names = std::collections::HashSet::new();
        let disabled_clean: Vec<String> = disabled
            .into_iter()
            .filter(|n| known.contains(n.as_str()) && seen_names.insert(n.clone()))
            .collect();
        let mut seen_patterns = std::collections::HashSet::new();
        let mut extra_clean: Vec<String> = Vec::with_capacity(extra.len());
        for (i, p) in extra.iter().enumerate() {
            let trimmed = p.trim();
            nemesis_tools::shell::validate_deny_extra_pattern(trimmed)
                .map_err(|e| format!("第 {} 条自定义规则无效：{e}", i + 1))?;
            if seen_patterns.insert(trimmed.to_string()) {
                extra_clean.push(trimmed.to_string());
            }
        }
        super::config::update_config(home, |cfg| {
            cfg.tools.exec.deny_enabled = deny_enabled;
            cfg.tools.exec.deny_disabled = disabled_clean;
            cfg.tools.exec.deny_extra = extra_clean;
            Ok(())
        })?;
        Ok(serde_json::json!({
            "saved": true,
            "hot": true,
            "note": "exec 工具每次执行前热读 config.json，改动即刻生效（无需重启）",
        }))
    }
}

/// eval_rules.add/update 的 `data.rule` 载荷提取（单点：字段缺失/形态错
/// 统一口径）。
#[cfg(feature = "security")]
fn eval_rules_payload(
    data: Option<serde_json::Value>,
) -> Result<nemesis_config::eval_rules::Rule, String> {
    let raw = data
        .as_ref()
        .and_then(|d| d.get("rule"))
        .cloned()
        .ok_or("missing rule")?;
    serde_json::from_value(raw).map_err(|e| format!("invalid rule: {e}"))
}

/// 顶层字符串字段提取（id 等）。
#[cfg(feature = "security")]
fn require_str_field<'a>(
    data: Option<&'a serde_json::Value>,
    field: &str,
) -> Result<&'a str, String> {
    data.and_then(|d| d.get(field))
        .and_then(|v| v.as_str())
        .ok_or(format!("missing {field}"))
}

// (, quality-hardening goal 冲刺 web): audit paging +
// decision normalization + flatten/extract fallback arms + config error arms.
#[cfg(all(test, feature = "security"))]
#[cfg(test)]
mod s10b_tests;

// (, devtool-upgrade): approvals.list / approvals.clear
// 规则表管理命令。
#[cfg(all(test, feature = "security"))]
#[cfg(test)]
mod f3_tests;

// AGT 覆盖率批次：Default 转发、signature_verify_status 双槽
// （未注入降级 / 注入六字段透传）、audit·stats 非 jsonl 项跳过臂、
// approvals.clear 无文件 removed=0 + config 目录创建失败上抛。
#[cfg(all(test, feature = "security"))]
#[cfg(test)]
mod agt_tests;

// 免打扰（Part 2）：approvals.status 双臂 +
// config.save 热翻投影。
#[cfg(all(test, feature = "security"))]
#[cfg(test)]
mod approval_auto_tests;

// 会话级全部放行（长任务）：session_allow 双写 /
// status 双臂 / 会话键推导与 chat.sync 字节一致。
#[cfg(all(test, feature = "security"))]
#[cfg(test)]
mod session_allow_tests;

// 条目级规则管理（批次 3）：approvals.add/remove（nemesis-security
// upsert/remove_manual_rule 同源闸）+ eval_rules CRUD（数据半边
// nemesis-config::eval_rules 同源，语义镜像 CLI eval rules *）。
#[cfg(all(test, feature = "security"))]
#[cfg(test)]
mod rule_mgmt_tests;

// 十层页面化（2026-11-10）：security.overview 聚合投影（层开关 raw
// 语义/审计聚合排除链文件/chain/estop/plan/editor/scanner/global/executor
// 降级臂）+ command_blocklist / credential_rules 只读快照契约。
#[cfg(all(test, feature = "security"))]
#[cfg(test)]
mod overview_tests;

// 危险闸页面（2026-11-20）：exec_deny_list 契约投影 + exec_deny_set
// 清洗/校验/abort 语义 + 与 agent 生效表合成函数的盘上形态同源验证。
#[cfg(all(test, feature = "security"))]
#[cfg(test)]
mod exec_deny_tests;

// Guardian 二审误拦统计（2026-11-20）：GuardianAuditStats 四类行计数 /
// 链形态行不混入 / 误拦率分母边界 + audit() 集成（粘行跳过 + 空/缺
// 目录诚实降级）。
#[cfg(all(test, feature = "security"))]
#[cfg(test)]
mod guardian_stats_tests;

// 安全档位面（2026-12-02 off 档批）：level.get 投影同源契约 +
// level.set raw 单键补丁（typed save 不顶掉回归锁——显式 enabled 物化
// 后 off 语义仍成立）+ apply 语义（agent 服务缺席诚实降级）。
#[cfg(all(test, feature = "security"))]
#[cfg(test)]
mod level_tests;

// 环境基线核查（批二 2026-12-05）：baseline.run 手动触发真跑
//（报告落盘 + 端口面 Pass/Warn 效果断言）+ baseline.get 读回 / 缺席
// present:false + commands() 清单 drift 锁。
#[cfg(all(test, feature = "compliance"))]
#[cfg(test)]
mod baseline_tests;

// 模型端点核查（批二 2026-12-05）：endpoint.probe 静态探测效果
// 面（真 loopback listener + 空 base 跳过注记）+ endpoint.status 动态
// 快照投影 + commands() 清单 drift 锁。
#[cfg(all(test, feature = "compliance"))]
#[cfg(test)]
mod endpoint_tests;

// 行为统计基线（2026-12-05）：behavior.run 手动触发真跑（种子
// 审计链 + 偏离检测效果断言）+ behavior.get 读回 / 缺席 present:false
// + commands() 清单 drift 锁。
#[cfg(all(test, feature = "compliance"))]
#[cfg(test)]
mod behavior_tests;

// 数据跨境证据包（2026-12-05）：residency.evidence 三段投影 +
// 出厂空态 + 清单 drift 锁。
#[cfg(all(test, feature = "security", feature = "compliance"))]
#[cfg(test)]
mod residency_tests;

// 供应商合规档案 + 义务边界声明证据包（国标批 4 2026-12-06）：
// security.evidence 投影 + 出厂空态 + 清单 drift 锁。只需 compliance
//（读 config.json 单根，违规台账段不在射程）。
#[cfg(all(test, feature = "compliance"))]
#[cfg(test)]
mod evidence_tests;

// 合规增强包裁剪态降级（批 0 编译裁剪 2026-12-06）：security 在 /
// compliance 缺组合下 commands() 只含基础段 + 增强命令臂落 unknown
// 兜底。默认全量构建下不进编译（定向 --features "security" 跑）。
#[cfg(all(test, feature = "security", not(feature = "compliance")))]
#[cfg(test)]
mod compliance_off_tests;

// 态势页 alert jsonl 读端撕裂尾隔离（BUG-20261222-019）。
#[cfg(all(test, feature = "security"))]
#[cfg(test)]
mod alert_jsonl_tests;
