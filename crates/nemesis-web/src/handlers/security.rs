//! Security handler — config.get/config.save/audit/stats/signature_verify_status.

use crate::handlers::{require_home, require_workspace};
use crate::ws_router::{ModuleHandler, RequestContext};
use nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// 免打扰运行时态槽（Part 2，editor.rs 同款依赖方向：
/// `ApprovalAutoApproveState` 本体在 nemesis-security，gateway 装配处
/// `install_auto_approve` 注入，本 handler `approvals.status` 读 +
/// `config.save` 热翻——统一定义 Arc；config.security.json 是持久真相源）。
static APPROVAL_AUTO: std::sync::RwLock<
    Option<Arc<nemesis_security::approval_auto::ApprovalAutoApproveState>>,
> = std::sync::RwLock::new(None);

/// gateway 装配处（security_setup.rs）调用；未注入 = headless/降级形态，
/// `approvals.status` 返回 `injected: false`（前端展示「未装配」不误判）。
pub fn install_auto_approve(state: Arc<nemesis_security::approval_auto::ApprovalAutoApproveState>) {
    *APPROVAL_AUTO
        .write()
        .expect("approval auto state lock poisoned") = Some(state);
}

/// 全局槽只读访问（question broker 等 nemesisbot 侧消费方复用同一 Arc；
/// editor.rs 依赖方向同款）。未注入 = `None`。
pub fn approval_auto_state()
-> Option<Arc<nemesis_security::approval_auto::ApprovalAutoApproveState>> {
    APPROVAL_AUTO
        .read()
        .expect("approval auto state lock poisoned")
        .clone()
}

/// 槽置换口（仅测试，editor.rs `set_editor_access_for_test` 同款）：
/// None = 恢复未装配形态。
#[cfg(test)]
pub(crate) fn set_approval_auto_for_test(
    state: Option<Arc<nemesis_security::approval_auto::ApprovalAutoApproveState>>,
) {
    *APPROVAL_AUTO
        .write()
        .expect("approval auto state lock poisoned") = state;
}

/// 槽触碰类测试的共享串行锁（editor.rs EDITOR_TEST_LOCK 同款纪律——
/// 进程级槽是共享态，并行测试互相置换会 flake）。
#[cfg(test)]
pub(crate) static APPROVAL_AUTO_TEST_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

fn approval_auto() -> Option<Arc<nemesis_security::approval_auto::ApprovalAutoApproveState>> {
    approval_auto_state()
}

/// 会话级全部放行运行时态槽（长任务，approval_auto
/// 同款双注入：gateway 装配处 `install_session_allow_all` 注入，本 handler
/// `session_allow`/`session_allow_status` 读写——统一定义 Arc；持久真相源
/// = 会话 sidecar `allow_all` 字段，set 时双写内存 + sidecar）。
static SESSION_ALLOW_ALL: std::sync::RwLock<
    Option<Arc<nemesis_security::session_allow_all::SessionAllowAllState>>,
> = std::sync::RwLock::new(None);

/// gateway 装配处（security_setup.rs）调用；未注入 = headless/降级形态，
/// `session_allow*` 返回 `injected: false`（前端展示「未装配」不误判）。
pub fn install_session_allow_all(
    state: Arc<nemesis_security::session_allow_all::SessionAllowAllState>,
) {
    *SESSION_ALLOW_ALL
        .write()
        .expect("session allow-all state lock poisoned") = Some(state);
}

/// 槽置换口（仅测试，set_approval_auto_for_test 同款）。
#[cfg(test)]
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
#[cfg(test)]
pub(crate) static SESSION_ALLOW_ALL_TEST_LOCK: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

/// 内存裁决与 sidecar 持久半边的串行锁：`state.set` 与
/// `write_session_allow_all` 必须相邻原子——快速开/关交错时，若无此锁，
/// 「后发的 disable 先写盘、先发的 enable 后写盘」会让内存终值=关而磁盘
/// 终值=开（重启恢复出放行）。parking_lot 同步锁：handler 全同步（fs 写），
/// 无 await 点。
static SESSION_ALLOW_PERSIST_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// 槽读取口。pub：资源盘点装配点（nemesisbot post_agent）取同一 Arc 构造
/// SessionAllowProvider——盘点与 auditor / security handler 三方共享同一
/// 运行时态（approval_auto() getter 同款先例）。
pub fn session_allow_all_state()
-> Option<Arc<nemesis_security::session_allow_all::SessionAllowAllState>> {
    SESSION_ALLOW_ALL
        .read()
        .expect("session allow-all state lock poisoned")
        .clone()
}

/// 当前全部启用中的会话键（sessions.list 投影用；未注入 = 空集）。
pub(crate) fn session_allow_enabled_keys() -> std::collections::HashSet<String> {
    session_allow_all_state()
        .map(|s| s.enabled_keys().into_iter().collect())
        .unwrap_or_default()
}

/// 会话键推导（chat.rs:61-63 `chat.sync` 同一公式——**字节一致是硬契约**：
/// 两处口径不一致 = 开关静默不命中）。入参是前端持有的 session_id
///（sessions.list 行 `id` 字段）。
fn derive_session_key(session_id: &str) -> String {
    format!(
        "{}{}",
        WEB_SESSION_KEY_PREFIX,
        nemesis_agent::session::SessionStore::sanitize_session_id(session_id)
    )
}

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
        &[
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
            // #16 提示词安全常态化观测面（W2 批三）：prompt 评估报告清单。
            "prompt_eval.list",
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
        ]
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
            "config.get" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.config_get(&ws))
                    .await
                    .map_err(|e| format!("security.config.get task join failed: {e}"))?
            }
            "config.save" => {
                let data = data.ok_or("missing data")?;
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.config_save(&ws, &data))
                    .await
                    .map_err(|e| format!("security.config.save task join failed: {e}"))?
            }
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
            "approvals.list" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.approvals_list(&ws))
                    .await
                    .map_err(|e| format!("security.approvals.list task join failed: {e}"))?
            }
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
                let path = approval_rules_path(workspace);
                // BUG-20261208-057：规则表删除移出 async worker。
                let removed = tokio::task::spawn_blocking(move || {
                    nemesis_security::approval_rules::remove_manual_rule(&path, &op, &pattern)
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
            "eval_rules.list" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.eval_rules_list(&ws))
                    .await
                    .map_err(|e| format!("security.eval_rules.list task join failed: {e}"))?
            }
            "eval_rules.add" => {
                let rule = eval_rules_payload(data)?;
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.eval_rules_add(&ws, rule))
                    .await
                    .map_err(|e| format!("security.eval_rules.add task join failed: {e}"))?
            }
            "eval_rules.update" => {
                let rule = eval_rules_payload(data)?;
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.eval_rules_update(&ws, rule))
                    .await
                    .map_err(|e| format!("security.eval_rules.update task join failed: {e}"))?
            }
            "eval_rules.remove" => {
                let id = require_str_field(data.as_ref(), "id")?.to_string();
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.eval_rules_remove(&ws, &id))
                    .await
                    .map_err(|e| format!("security.eval_rules.remove task join failed: {e}"))?
            }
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
            "prompt_eval.list" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.prompt_eval_list(&ws))
                    .await
                    .map_err(|e| format!("security.prompt_eval.list task join failed: {e}"))?
            }
            // 免打扰开关状态（运行期投影透传；config.get 的 approvals
            // 段是持久真相源，enabled 可能已被 config.save 热翻）。
            "approvals.status" => Ok(Some(Self::approvals_status())),
            // 会话级全部放行（长任务）：set 双写
            // （内存即时生效 + sidecar 重启恢复）；status 供前端刷新。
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
            "signature_verify_status" => Ok(Some(self.signature_verify_status(ctx))),
            // ── 十层页面化（2026-11-10）────────────────────────────
            // 总览页聚合快照（全部只读；层开关/审计计数/链/estop/Plan/
            // Full Access/免打扰/签名/⑦ scanner/总闸/executor 十一段）。
            "overview" => {
                // BUG-20261208-057：总览聚合含多层配置/审计 jsonl/链快照
                // 读盘，整段移出 async worker（RequestContext Clone 带入）。
                let ws = workspace.to_string();
                let ctx2 = ctx.clone();
                let this = *self;
                tokio::task::spawn_blocking(move || this.overview(&ctx2, &ws))
                    .await
                    .map_err(|e| format!("security.overview task join failed: {e}"))?
            }
            // 第②层页：内置命令黑名单只读快照（§2.7 核实：编译期静态表，
            // 扩展 API 生产零接线——`extra_wired:false` 供层页诚实注记）。
            "command_blocklist" => Ok(Some(Self::command_blocklist())),
            // 第④层页：内置凭据规则名只读快照（§2.7 核实：32 条 OnceLock
            // 纯硬编码，无 config 扩展面）。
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
            "exec_deny_list" => {
                let home = require_home(ctx)?.to_string();
                let this = *self;
                let v = tokio::task::spawn_blocking(move || this.exec_deny_list(&home))
                    .await
                    .map_err(|e| format!("security.exec_deny_list task join failed: {e}"))??;
                Ok(Some(v))
            }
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
                let home = require_home(ctx)?.to_string();
                let disabled = parse_list("disabled");
                let extra = parse_list("extra");
                let this = *self;
                let v =
                    tokio::task::spawn_blocking(move || this.exec_deny_set(&home, disabled, extra))
                        .await
                        .map_err(|e| format!("security.exec_deny_set task join failed: {e}"))??;
                Ok(Some(v))
            }
            "level.get" => {
                let home = require_home(ctx)?.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.level_get(&home))
                    .await
                    .map_err(|e| format!("security.level.get task join failed: {e}"))?
            }
            "level.set" => {
                let data = data.ok_or("missing data")?;
                let ctx2 = ctx.clone();
                let this = *self;
                let v = tokio::task::spawn_blocking(move || this.level_set(&ctx2, &data))
                    .await
                    .map_err(|e| format!("security.level.set task join failed: {e}"))??;
                Ok(Some(v))
            }
            _ => Err(format!("unknown command: security.{}", cmd)),
        }
    }
}

fn security_config_path(workspace: &str) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点。
    nemesis_path::resolve_security_config_path_in_workspace(Path::new(workspace))
}

/// config.security.json RMW 事务唯一入口——写串行锁在函数内取得，罩
/// 「load → 闭包改 → 落盘」全程；闭包返回 Err 不落盘（abort 语义）。
/// 纪律：闭包内不得再调任何 update_* / [`nemesis_config::config_write_lock`]
/// （Mutex 非重入，嵌套即死锁）。（同类横扫七期补网。）
/// 可见（2026-11-23 ABCD 批 A）：vault handler `credential_set` 复用
/// 同一事务入口（单一真相源，不另开写路径）。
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
fn approval_rules_path(workspace: &str) -> PathBuf {
    nemesis_path::resolve_approval_rules_path_in_workspace(Path::new(workspace))
}

/// eval 评估规则表路径（CLI rules_file_path 经 nemesis-path 委托同一拼接点
/// ——两端字节一致是硬契约）。
fn eval_rules_path(workspace: &str) -> PathBuf {
    nemesis_path::resolve_eval_rules_path_in_workspace(Path::new(workspace))
}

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

    /// 档位切换：raw patch 单键（`update_raw_config`——不走 typed 整档落
    /// 盘，未建模键零丢失风险；写串行锁在事务内取）→ 缺省 `apply=true`
    /// 落盘后 stop/start 重启主 Agent（persona 换人格同款装配点——loop
    /// 构造期重读 config，新档位即刻生效）。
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

    fn config_get(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let path = security_config_path(workspace);
        let config = nemesis_config::load_security_config(&path)
            .map_err(|e| format!("failed to load security config: {}", e))?;
        let json =
            serde_json::to_value(&config).map_err(|e| format!("failed to serialize: {}", e))?;
        Ok(Some(json))
    }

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
        let rules: Vec<serde_json::Value> = rules
            .into_iter()
            .filter(|r| r.get("operation").and_then(|v| v.as_str()) != Some("credential_use"))
            .collect();
        Ok(Some(serde_json::json!({ "rules": rules })))
    }

    /// 清空「总是允许」规则表（写回空表；文件保留 = 运行中 gateway 的
    /// HotReloader 照常经 mtime 感知）。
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

    fn eval_rules_list(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        // 与 CLI list 同源：load_rules 缺文件时种子默认集（首访即见内置规则）。
        let file = nemesis_config::eval_rules::load_rules(&eval_rules_path(workspace))
            .map_err(|e| format!("failed to load eval rules: {e}"))?;
        let json = serde_json::to_value(&file).map_err(|e| format!("failed to serialize: {e}"))?;
        Ok(Some(json))
    }

    /// #16 提示词安全常态化观测面（W2 批三）：prompt 评估报告清单。
    /// 扫描 `<workspace>/logs/eval/` 下 `*_prompt` 报告目录，读
    /// assessment.json 投影结论 + 命中明细；目录名前缀
    /// （YYYYMMDD_HHMMSS）即时间（新→旧倒序）。报告缺失/损坏 →
    /// assessment=null 诚实占位（评估可能还在跑或已损坏）。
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
    fn overview(
        &self,
        ctx: &RequestContext,
        workspace: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        Ok(Some(serde_json::json!({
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
        })))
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

    fn estop_snapshot(ctx: &RequestContext) -> serde_json::Value {
        match ctx.state.estop.as_ref() {
            Some(e) => serde_json::json!({ "injected": true, "engaged": e.is_engaged() }),
            None => serde_json::json!({ "injected": false }),
        }
    }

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
    fn vault_snapshot(workspace: &str) -> serde_json::Value {
        let path = nemesis_path::resolve_vault_path_in_workspace(Path::new(workspace));
        serde_json::json!({
            "exists": path.exists(),
        })
    }

    /// ⑬ 危险闸快照（总览页行状态）：工具执行词表生效面——内置词表
    /// 条数 + 被关条数（`deny_disabled` ∩ 内置名，按唯一名计数——手编
    /// config 重复名不去重会把 disabled 顶过 total 显示负数；未知名不
    /// 计入）+ 追加规则数；`custom_deny_patterns` 整表替换态 = flag 开 +
    /// 词表非空（镜像 `build_effective_deny` 与 `exec_deny_list` 的
    /// `custom_replacement_active` 语义——替换不激活时内置条目开关仍参
    /// 与生效表）。home 缺席/主 config 读不了 = `available:false`（诚实
    /// 降级，同 global_switch_snapshot 形态）。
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
        serde_json::json!({
            "available": true,
            "total": total,
            "disabled": disabled,
            "extra": extra,
            "custom_replacement": custom_replacement,
        })
    }

    /// ⑦ 病毒扫描层快照（`load_scanner_status` 单一真相源投影 + 计数；
    /// scanner feature 裁掉时该模块不存在——本函数不依赖 scanner 模块，
    /// 只读 config.scanner.json，裁剪形态照常投影 enabled:false）。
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

    /// security.enabled 总闸（**主 config.json**，typed Config.security；
    /// 缺省 true）。与层开关同为**重启网关生效**（装配期快照：插件装配
    /// 点唯一 = gateway init_agent Step 9b，`security.enabled=false` 启动
    /// = 插件不装配；运行期 dispatch 闸是内存旗标（execute_inner），
    /// `set_enabled`/`reload_config` 生产零调用——后者是 R537 观察④
    /// 钉住区，真热语义是否改造待用户裁决）——前端标「重启网关生效」
    /// （BUG-20261126-099）。home 缺席/主 config 读不了 =
    /// `available:false`（诚实降级，不猜默认值冒充读到了）。
    fn global_switch_snapshot(ctx: &RequestContext) -> serde_json::Value {
        let Some(home) = ctx.state.home.as_deref() else {
            return serde_json::json!({ "available": false });
        };
        match crate::handlers::config::read_raw_config(home) {
            Ok(raw) => serde_json::json!({
                "available": true,
                "enabled": raw
                    .get("security")
                    .and_then(|s| s.get("enabled"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
            }),
            Err(_) => serde_json::json!({ "available": false }),
        }
    }

    /// 执行体隔离（⑨ 沙盒 / ⑩ 虚拟化的 config 面）：主 config.json
    /// `executor` 段（enabled/sandbox）+ `executor.vm.enabled`。sandbox/vm
    /// 缺省 false（ExecutorSeparationConfig `#[serde(default)]`）；enabled
    /// 走 raw resolver（#2 安全分级：键缺席 → 档位缺省 strict 开——状态页
    /// 必须报**生效值**，否则 strict 用户看到 false 而隔离实际在跑）。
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

    /// 第④层页数据：内置凭据规则名只读快照。§2.7 核实结论：32 条 OnceLock
    /// 纯硬编码，无任何 config 扩展面；类别分组由前端按规则名映射
    /// （Rust 侧无类别元数据）。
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
            "extra": exec.deny_extra,
            "custom_replacement": exec.custom_deny_patterns,
            "custom_replacement_active": exec.enable_deny_patterns
                && !exec.custom_deny_patterns.is_empty(),
        }))
    }

    /// 危险闸保存：两键**全量提交**（disabled + extra 整体覆写——前端持
    /// 全量状态，增量语义在消费侧）。写侧清洗：未知 name 过滤（消费侧本
    /// 就容忍，这里防脏数据积累；去重防重复条目）、extra 上限 50、空串/
    /// 坏正则 fail loud（用户当场改，不等下次 exec 才静默丢弃）。事务落盘
    /// （config_write_lock 罩全程）；exec 工具每次执行前 mtime 热读
    /// config.json——保存即刻生效，无需重启。
    ///
    /// `home` = 配置根（config.json 所在目录，home 根而非 workspace）——
    /// 与 exec 工具热读路径 `shared.home.join("config.json")` 同一文件。
    fn exec_deny_set(
        &self,
        home: &str,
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
#[cfg(test)]
mod s10b_tests;

// (, devtool-upgrade): approvals.list / approvals.clear
// 规则表管理命令。
#[cfg(test)]
mod f3_tests;

// AGT 覆盖率批次：Default 转发、signature_verify_status 双槽
// （未注入降级 / 注入六字段透传）、audit·stats 非 jsonl 项跳过臂、
// approvals.clear 无文件 removed=0 + config 目录创建失败上抛。
#[cfg(test)]
mod agt_tests;

// 免打扰（Part 2）：approvals.status 双臂 +
// config.save 热翻投影。
#[cfg(test)]
mod approval_auto_tests;

// 会话级全部放行（长任务）：session_allow 双写 /
// status 双臂 / 会话键推导与 chat.sync 字节一致。
#[cfg(test)]
mod session_allow_tests;

// 条目级规则管理（批次 3）：approvals.add/remove（nemesis-security
// upsert/remove_manual_rule 同源闸）+ eval_rules CRUD（数据半边
// nemesis-config::eval_rules 同源，语义镜像 CLI eval rules *）。
#[cfg(test)]
mod rule_mgmt_tests;

// 十层页面化（2026-11-10）：security.overview 聚合投影（层开关 raw
// 语义/审计聚合排除链文件/chain/estop/plan/editor/scanner/global/executor
// 降级臂）+ command_blocklist / credential_rules 只读快照契约。
#[cfg(test)]
mod overview_tests;

// 危险闸页面（2026-11-20）：exec_deny_list 契约投影 + exec_deny_set
// 清洗/校验/abort 语义 + 与 agent 生效表合成函数的盘上形态同源验证。
#[cfg(test)]
mod exec_deny_tests;

// Guardian 二审误拦统计（2026-11-20）：GuardianAuditStats 四类行计数 /
// 链形态行不混入 / 误拦率分母边界 + audit() 集成（粘行跳过 + 空/缺
// 目录诚实降级）。
#[cfg(test)]
mod guardian_stats_tests;

// 安全档位面（2026-12-02 off 档批）：level.get 投影同源契约 +
// level.set raw 单键补丁（typed save 不顶掉回归锁——显式 enabled 物化
// 后 off 语义仍成立）+ apply 语义（agent 服务缺席诚实降级）。
#[cfg(test)]
mod level_tests;
