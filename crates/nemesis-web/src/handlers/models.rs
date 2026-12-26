//! Models handler — list/add/delete/set_default/test model configurations.

use crate::handlers::{mask_sensitive, require_home};
#[cfg(feature = "forge")]
use crate::llm_bridge::ForgeProviderBridge;
use crate::llm_bridge::ProviderAdapter;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct ModelsHandler {
    _priv: (),
}

impl Default for ModelsHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelsHandler {
    pub fn new() -> Self {
        Self { _priv: () }
    }
}

#[async_trait::async_trait]
impl ModuleHandler for ModelsHandler {
    fn module_name(&self) -> &str {
        "models"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "list",
            "add",
            "copy",
            "rename",
            "delete",
            "set_default",
            "test",
            "migrate_keys",
            "update_field",
            "catalog_info",
            "catalog_update",
            "health",
            // effort 探针手动重探（拍板 §五保鲜层④）：7 请求并发 + 对照
            // 判别，结果写盘条目 effort_probe。
            "probe_effort",
            // 代理设置页：per-model 代理总览 + 进程环境变量 +
            // lane 支持说明。只读——编辑走模型管理 add/update_field。
            "proxy_overview",
        ]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let home = require_home(ctx)?;
        match cmd {
            "list" => self.list(home),
            "add" => {
                let data = data.ok_or("missing data")?;
                self.add(home, &data).await
            }
            "copy" => {
                let data = data.ok_or("missing data")?;
                self.copy_model(home, &data)
            }
            "rename" => {
                let data = data.ok_or("missing data")?;
                self.rename(home, &data, ctx)
            }
            "delete" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                self.delete(home, &name)
            }
            "set_default" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                self.set_default(home, &name, ctx)
            }
            "test" => {
                // BUG-20261128-016：交互探针 = 真实 LLM 请求（8 题探针族），
                // 急停期间冻结。B39 SaveCheck/后台 effort 探针刻意不闸
                // （挂在显式 add 流程，非独立烧 token 动作）。
                if ctx.state.estop.as_ref().is_some_and(|e| e.is_engaged()) {
                    return Err("模型探针被拒绝：急停（estop）冻结中".into());
                }
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                self.test(home, &name, &data).await
            }
            // 明文 key 一步迁移：页面内一键迁 credentials.yaml /
            // vault——免 CLI 免重启（保值迁移 + key 引用每操作零缓存解析 ⇒
            // 运行中 provider 行为逐字节不变，无需热切）。
            "migrate_keys" => {
                let data = data.ok_or("missing data")?;
                Self::migrate_keys(home, ctx, &data)
            }
            // (UI entry gap): model attribute editor.
            "update_field" => {
                let data = data.ok_or("missing data")?;
                self.update_field(home, &data, ctx)
            }
            "catalog_info" => self.catalog_info(home),
            "catalog_update" => self.catalog_update(home).await,
            // P2B（根修配套）：模型工具健康（近 N 天
            // 工具调用 / 参数校验失败 + 阈值建议）。
            "health" => self.health(ctx, data),
            // effort 探针手动重探（同 CLI `model probe` 的 effort 部分）。
            "probe_effort" => {
                // BUG-20261128-016：手动重探 = 真实 LLM 请求，急停期间冻结。
                if ctx.state.estop.as_ref().is_some_and(|e| e.is_engaged()) {
                    return Err("effort 探针被拒绝：急停（estop）冻结中".into());
                }
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                let receipt = probe_effort_entry(home, &name).await?;
                Ok(Some(receipt))
            }
            // 代理设置页：只读总览。
            "proxy_overview" => self.proxy_overview(home),
            _ => Err(format!("unknown command: models.{}", cmd)),
        }
    }
}

fn config_path(home: &str) -> PathBuf {
    super::config::config_path(home)
}

// 明文 key 一步迁移：models.migrate_keys
//
// 模型页 banner 检测到 inline 明文 key 时的一键迁移入口，取代「复制 CLI
// 命令 + 重启」的旧指引。保值迁移（明文 sk-x → yaml:/vault: 引用，运行时
// 解析回同一个 sk-x）+ key 引用每操作零缓存解析（provider_resolver
// resolve_api_key_value 无缓存）⇒ 迁移后运行中 provider 行为逐字节不变，
// 无需热切无需重启——config 写盘路径（write_raw_config）自带全局 store
// reload。
//
// 语义与 CLI（`nemesisbot credentials import` / `nemesisbot vault migrate`）
// 共用同一核心（nemesis-config / nemesis-security 里的 raw Value 函数，
// 下沉）：同值别名复用、异值 `__N` 后缀绝不覆盖、`vault:` 引用
// 绝不被降级搬迁、`yaml:` 断引用 fail loud。
impl ModelsHandler {
    /// `models.migrate_keys {target: "yaml"|"vault", passphrase?}`。
    fn migrate_keys(
        home: &str,
        // ctx 只被 vault 臂消费（vault_path 走 workspace 拓扑）；security
        // 裁掉后留名避免 unused 警告。
        #[cfg_attr(not(feature = "security"), allow(unused_variables))] ctx: &RequestContext,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let target = data
            .get("target")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        match target {
            "yaml" => Self::migrate_keys_to_yaml(home),
            #[cfg(feature = "security")]
            "vault" => Self::migrate_keys_to_vault(home, ctx, data),
            #[cfg(not(feature = "security"))]
            "vault" => {
                Err("vault 迁移需要 security feature（当前构建未编译 vault 子系统）".to_string())
            }
            other => Err(format!(
                "models.migrate_keys: target 必须是 \"yaml\" 或 \"vault\"（got \"{other}\"）"
            )),
        }
    }

    /// target=yaml：明文 → `yaml:<alias>`（credentials.yaml，0600）。
    fn migrate_keys_to_yaml(home: &str) -> Result<Option<serde_json::Value>, String> {
        let cred_path = nemesis_config::credentials::credentials_path_for_home(Path::new(home));
        let report = super::config::update_raw_config(home, |cfg| {
            let mut creds = if cred_path.exists() {
                nemesis_config::credentials::load_credentials_file(&cred_path)
                    .map_err(|e| e.to_string())?
            } else {
                nemesis_config::credentials::CredentialsFile::default()
            };
            let report = nemesis_config::credentials::migrate_inline_keys_to_yaml(cfg, &mut creds);
            // 持盘顺序：凭据侧先落盘（闭包内），config 由事务口在闭包 Ok
            // 后原子写——任何一步 Err = config 不落盘（明文原地，重跑幂等）。
            if nemesis_config::credentials::creds_file_dirty(&report) {
                nemesis_config::credentials::save_credentials_file(&cred_path, &creds)
                    .map_err(|e| format!("credentials.yaml 写入失败: {e}"))?;
            }
            Ok(report)
        })?;
        tracing::info!(
            "[Web/WSAPI] models.migrate_keys target=yaml migrated={} reused={} skipped_ref={} skipped_empty={}",
            report.migrated.len(),
            report.reused,
            report.skipped_reference,
            report.skipped_empty
        );
        Ok(Some(serde_json::json!({
            "target": "yaml",
            "migrated": report
                .migrated
                .iter()
                .map(|(n, a)| serde_json::json!({ "name": n, "alias": a }))
                .collect::<Vec<_>>(),
            "reused": report.reused,
            "conflicts": report
                .conflicts
                .iter()
                .map(|(w, u)| serde_json::json!({ "wanted": w, "used": u }))
                .collect::<Vec<_>>(),
            "skipped_reference": report.skipped_reference,
            "skipped_empty": report.skipped_empty,
        })))
    }

    /// target=vault：明文与 `yaml:` 引用一并升格 `vault:<alias>`（顺手清掉
    /// 被升格的 yaml 别名——明文彻底离盘）；DPAPI 免口令，argon2 锁定需
    /// passphrase（显式传参 > 进程 env，与 vault.unlock 同源；口令不落日志
    /// 不落盘不进响应）。
    #[cfg(feature = "security")]
    fn migrate_keys_to_vault(
        home: &str,
        ctx: &RequestContext,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let env_pw = std::env::var("NEMESISBOT_VAULT_PASSPHRASE")
            .ok()
            .filter(|p| !p.is_empty());
        let pw = data
            .get("passphrase")
            .and_then(|v| v.as_str())
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .or(env_pw);
        let vault_path = super::vault::vault_path(ctx)?;
        let cred_path = nemesis_config::credentials::credentials_path_for_home(Path::new(home));

        // vault RMW 串行锁：罩 open→改→save 全序列（VAULT_IO_LOCK 注）——
        // 与并发 vault.set/remove 互斥。config 写锁由 update_raw_config 在
        // 闭包入口再取；全仓仅本路径同取两锁且恒此序，无反向序死锁面。
        let _io = super::vault::VAULT_IO_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut store = if vault_path.exists() {
            let mut s = super::vault::open_store(&vault_path)?;
            // 写路径必须真解锁——set 需要 DEK；锁死 = 诚实报错带指引。
            super::vault::try_unlock(&mut s, pw.as_deref())?;
            s
        } else {
            super::vault::create_fresh(&vault_path, pw.as_deref())?
        };
        let mode = store.mode().to_string();

        // creds 在闭包**外**加载、闭包内借可变引用搬家，
        // 回写挪到 config 提交成功之后（跨文件提交顺序：config 提交是事务
        // 点，事务点之前只许准备（vault 落盘），不许销毁回退物（yaml 别名）
        // 闭包内删别名 + 提交失败 = config 仍指 `yaml:<alias>` 但别名已
        // 删的永久断链，重试落 yaml_broken 死路）。
        let mut creds = if cred_path.exists() {
            Some(
                nemesis_config::credentials::load_credentials_file(&cred_path)
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };

        let report = super::config::update_raw_config(home, |cfg| {
            let report = nemesis_security::vault::migrate_model_keys_to_vault(
                cfg,
                &mut store,
                creds.as_mut(),
            )
            .map_err(|e| format!("vault 写入失败: {e}"))?;
            if report.config_changed() {
                // 顺序不变量：vault 落盘先于 config 回写（事务口在闭包 Ok
                // 后才写 config）——vault 落盘失败 = Err = config 不动，
                // 明文原地零损失，重跑幂等收敛。
                store.save().map_err(|e| {
                    format!("vault 落盘失败（明文 key 未离盘，修复后重跑即可）: {e}")
                })?;
            }
            // 注意：creds 改写不在此处落盘（见上，提交成功后才回写）。
            Ok(report)
        })?;

        // config 已提交（事务点已过）：现在才回写 credentials.yaml。失败 =
        // config 新形态自洽（vault 引用可解析，功能不受影响），残留别名无害
        // 且重跑可清（migrate 核心的 already_vault 残留清扫臂）——诚实
        // warning，不谎报成功也不假失败。
        let mut warning: Option<String> = None;
        if report.creds_changed
            && let Err(e) = nemesis_config::credentials::save_credentials_file(
                &cred_path,
                creds.as_ref().expect("creds_changed 蕴含 creds 在场"),
            )
        {
            warning = Some(format!(
                "credentials.yaml 回写失败（config 已提交为 vault 引用，功能不受影响；明文别名仍留在 credentials.yaml，修复文件占用后重跑迁移即可清除）: {e}"
            ));
        }
        tracing::info!(
            "[Web/WSAPI] models.migrate_keys target=vault mode={mode} migrated={} broken={} yaml_removed={} creds_warning={}",
            report.migrated.len(),
            report.yaml_broken.len(),
            report.yaml_aliases_removed.len(),
            warning.is_some()
        );
        let mut out = serde_json::json!({
            "target": "vault",
            "mode": mode,
            "migrated": report
                .migrated
                .iter()
                .map(|(n, a, _k)| serde_json::json!({ "name": n, "alias": a }))
                .collect::<Vec<_>>(),
            "reused": report.reused,
            "conflicts": report
                .conflicts
                .iter()
                .map(|(w, u)| serde_json::json!({ "wanted": w, "used": u }))
                .collect::<Vec<_>>(),
            "yaml_broken": report
                .yaml_broken
                .iter()
                .map(|(n, a)| serde_json::json!({ "name": n, "alias": a }))
                .collect::<Vec<_>>(),
            "yaml_aliases_removed": report.yaml_aliases_removed,
            "skipped_env": report.skipped_env,
            "already_vault": report.already_vault,
        });
        if let Some(w) = warning {
            out["warning"] = serde_json::Value::String(w);
        }
        Ok(Some(out))
    }
}

/// 健康建议阈值（纯函数，单测直测）：数据层只出事实（计数），建议在此
/// 统一追加——P2B 原规则（参数校验失败率 ≥20% 且调用 ≥10）+ （
/// 前代实现思路引入）守卫事件规则（近窗口 loop-guard nudge ≥5 = 模型
/// 「原地打转」信号）。校验失败优先级更高（直接的能力证据），守卫事件
/// 只在无校验建议时给出。
fn apply_health_hints(rows: &mut [nemesis_data::ModelToolHealth], days: i64) {
    for r in rows.iter_mut() {
        if r.tool_calls >= 10 && r.failure_rate >= 0.2 {
            r.hint = Some(format!(
                "近 {days} 天参数校验失败率 {:.0}%（{}/{}）——模型按 schema 正确选用工具的能力可能不足。建议：跑 `model probe` 校准能力档位，或 `model set-tier` 调高档位，或将该模型换出执行节点。",
                r.failure_rate * 100.0,
                r.validation_failures,
                r.tool_calls
            ));
        } else if r.guard_events >= 5 {
            r.hint = Some(format!(
                "近 {days} 天触发 {} 次循环守卫（重复失败 / 重复成功 / 重复输出）——模型可能原地打转。建议：跑 `model probe` 校准能力档位，或 `model set-tier` 调高档位，或将该模型换出执行节点。",
                r.guard_events
            ));
        }
    }
}

/// DISABLED: typed save is no longer called — every
/// `model_list` mutation here goes through raw RMW
/// ([`super::config::update_raw_config`]) because a typed round-trip DROPS
/// the tier/size/real_name/context_window extras. Kept (not deleted) per the
/// code-change discipline: safe to revive only for sections whose keys the
/// typed `Config` fully models.
/// To restore: route the mutation through this instead of `update_raw_config`.
#[allow(dead_code)]
fn save_config(home: &str, config: &mut nemesis_config::Config) -> Result<(), String> {
    if let Some(r) = nemesis_config::save_live(config.clone()) {
        return r.map_err(|e| format!("failed to save config: {}", e));
    }
    let path = config_path(home);
    nemesis_config::save_config(&path, config).map_err(|e| format!("failed to save config: {}", e))
}

/// set_default 运行时热切参数（canonical_swap_params 返回值）。
struct SwapParams {
    llm_ref: String,
    model: String,
    api_key: String,
    api_base: String,
    connect_mode: String,
    protocol: String,
    /// Per-model 单请求超时秒数（P3A 超时对齐）。0 = lane 默认 600s。
    timeout_secs: u64,
    /// Per-model 出站代理 URL（代理接线修复）。空 = 不代理。
    proxy: String,
    /// per-model 流式开关（stream 键）："yes"/"no"/""(auto)。
    /// 构造期消费——热切重设默认后生效。
    stream_mode: String,
    /// per-model 缓存断点显式化：仅 anthropic lane 消费，构造期消费。
    cache_breakpoints: bool,
    /// per-model 请求体逃生舱（extra_body 键）：仅 HttpCompat lane 消费，
    /// 构造期消费。缺省 Null = 零合并。
    extra_body: serde_json::Value,
}

// BUG-20261207-002:api_key 是明文凭据、proxy 可嵌 userinfo 凭据,
// Debug 手写脱敏(SEC-002 纪律;nemesis-web 无同族宏)。
impl std::fmt::Debug for SwapParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redact = |s: &str| {
            if s.is_empty() {
                "<empty>"
            } else {
                "<redacted>"
            }
        };
        f.debug_struct("SwapParams")
            .field("llm_ref", &self.llm_ref)
            .field("model", &self.model)
            .field("api_key", &redact(&self.api_key))
            .field("api_base", &self.api_base)
            .field("connect_mode", &self.connect_mode)
            .field("protocol", &self.protocol)
            .field("timeout_secs", &self.timeout_secs)
            .field("proxy", &redact(&self.proxy))
            .field("stream_mode", &self.stream_mode)
            .field("cache_breakpoints", &self.cache_breakpoints)
            .field("extra_body", &self.extra_body)
            .finish()
    }
}

impl ModelsHandler {
    fn list(&self, home: &str) -> Result<Option<serde_json::Value>, String> {
        let config = super::config::load_config(home)?;
        // 默认模型以 agents.defaults.llm 为权威（启动 get_effective_llm 读的就是它），
        // 不能用 model_list[0] 位置判——CLI 的 `model add --default` 把新模型追加到
        // 末尾、只改 agents.defaults.llm，位置判会把旧模型误标为默认，dashboard 就
        // 显示错了。default_llm 可能是 model_name / vendor/model 串 / 别名（CLI 设别名）。
        let default_llm = config.agents.defaults.llm.clone();
        let first_name = config
            .model_list
            .first()
            .map(|m| m.model_name.clone())
            .unwrap_or_default();
        // 引用归属判定（ref_owner，resolver 同序）：复制体共享模型串时默认
        // 徽标只落归属那一行，不再双标（隐患修复）。
        let pairs: Vec<(String, String)> = config
            .model_list
            .iter()
            .map(|m| (m.model_name.clone(), m.model.clone()))
            .collect();
        let default_owner = ref_owner(&pairs, &default_llm);
        // tier/size/real_name/context_window live as RAW-JSON extra keys
        // the typed ModelConfig deliberately doesn't model (typed round-trip
        // would drop them) — read them from the file for the attribute editor.
        let raw_by_name = read_raw_model_entries(home);
        // attach the models.dev catalog hit (same exact-key lookup as
        // `model add` auto-fill) so the UI can show the catalog-provided
        // context_window as a fillable default.
        let catalog = read_catalog(home);
        let models: Vec<_> = config
            .model_list
            .iter()
            .map(|m| {
                let is_default = if default_llm.is_empty() {
                    // 回退：老配置没显式默认时，沿用 list[0] 位置默认，保持旧行为。
                    m.model_name == first_name
                } else {
                    default_owner.as_deref() == Some(m.model_name.as_str())
                };
                let raw = raw_by_name
                    .as_ref()
                    .and_then(|map| map.get(&m.model_name).cloned())
                    .unwrap_or(serde_json::Value::Null);
                let catalog_match = catalog.as_ref().and_then(|cat| {
                    cat.entries.iter().find(|e| e.key == m.model).map(|e| {
                        serde_json::json!({
                            "context_window": e.context_window,
                            "max_output_tokens": e.max_output_tokens,
                            "family": e.family,
                        })
                    })
                });
                serde_json::json!({
                    "model_name": m.model_name,
                    "model": m.model,
                    "api_base": m.api_base,
                    "api_key": if m.api_key.is_empty() { String::new() } else { mask_sensitive(&m.api_key) },
                    // source badge WITHOUT the value — env/yaml carry
                    // only the reference name, inline only the marker.
                    "key_source": nemesis_config::credentials::classify_key_source(&m.api_key),
                    "proxy": m.proxy,
                    "is_default": is_default,
                    // LLM 协议选择器：显式协议（"" = 自动推断）。
                    "protocol": m.protocol,
                    // Raw extras (absent in file → null; frontend treats null as unset).
                    "model_tier": raw.get("model_tier").cloned().unwrap_or(serde_json::Value::Null),
                    "reasoning_effort": raw.get("reasoning_effort").cloned().unwrap_or(serde_json::Value::Null),
                    // per-model 流式开关（stream 键；缺省/空 = auto）。
                    "stream": raw.get("stream").cloned().unwrap_or(serde_json::Value::Null),
                    "model_size_b": raw.get("model_size_b").cloned().unwrap_or(serde_json::Value::Null),
                    "real_name": raw.get("real_name").cloned().unwrap_or(serde_json::Value::Null),
                    "context_window": raw.get("context_window").cloned().unwrap_or(serde_json::Value::Null),
                    // per-model 绝对压缩点（compact_context_tokens；缺省 = 窗口×75%）。
                    "compact_context_tokens": raw.get("compact_context_tokens").cloned().unwrap_or(serde_json::Value::Null),
                    // 供应商合规档案三键（国标批 4）：透明记录键投影（缺省
                    // null = 未设，attr 编辑器 seed/清除面与 compact_context_tokens
                    // 同族；写入面 models.update_field 全构建可用）。
                    "vendor_filing": raw.get("vendor_filing").cloned().unwrap_or(serde_json::Value::Null),
                    "vendor_agreement": raw.get("vendor_agreement").cloned().unwrap_or(serde_json::Value::Null),
                    "vendor_data_source": raw.get("vendor_data_source").cloned().unwrap_or(serde_json::Value::Null),
                    // 敏感级路由/驻留申报声明键（BUG-20261210-015 入口补齐）：
                    // 投影（缺省 null = 未设）；写入面 models.update_field /
                    // models.add 全构建可用。
                    "data_class": raw.get("data_class").cloned().unwrap_or(serde_json::Value::Null),
                    "region": raw.get("region").cloned().unwrap_or(serde_json::Value::Null),
                    // （扩展计划）：fallback 链声明（字符串数组，回显
                    // only——编辑走 config.json / attr 编辑器；装配点
                    // agent_factory::wrap_fallback_chain）。
                    "fallback_to": raw.get("fallback_to").cloned().unwrap_or(serde_json::Value::Null),
                    // effort 探针（二期）：原始判定记录（rejected 含端点
                    // 原文，前端 tooltip 用）+ 按方言映射（effort_wire_target）
                    // 渲染的 ✓/✗/? 标记（前端永不重建映射）。
                    "effort_probe": raw.get("effort_probe").cloned().unwrap_or(serde_json::Value::Null),
                    "effort_marks": effort_marks_for_entry(
                        &m.model,
                        &m.api_base,
                        raw.get("extra_body").unwrap_or(&serde_json::Value::Null),
                        raw.get("effort_probe").unwrap_or(&serde_json::Value::Null),
                    ),
                    "effort_notes": effort_notes_for_entry(
                        &m.model,
                        &m.api_base,
                        raw.get("extra_body").unwrap_or(&serde_json::Value::Null),
                        raw.get("effort_probe").unwrap_or(&serde_json::Value::Null),
                    ),
                    "catalog_match": catalog_match,
                })
            })
            .collect();
        Ok(Some(serde_json::json!({ "models": models })))
    }

    /// 代理设置页：per-model 代理配置总览 + 进程环境变量
    /// 代理 + lane 支持说明。只读——编辑走模型管理 add/update_field
    /// （proxy 字段）或 config.json，保存后 set_default 热切/下一轮
    /// config 重读生效。
    fn proxy_overview(&self, home: &str) -> Result<Option<serde_json::Value>, String> {
        let config = super::config::load_config(home)?;
        let default_llm = config.agents.defaults.llm.clone();
        // 归属判定与 list() 同源（ref_owner，resolver 同序；隐患修复）。
        let pairs: Vec<(String, String)> = config
            .model_list
            .iter()
            .map(|m| (m.model_name.clone(), m.model.clone()))
            .collect();
        let default_owner = ref_owner(&pairs, &default_llm);
        let models: Vec<_> = config
            .model_list
            .iter()
            .map(|m| {
                let is_default = !default_llm.is_empty()
                    && default_owner.as_deref() == Some(m.model_name.as_str());
                serde_json::json!({
                    "model_name": m.model_name,
                    "model": m.model,
                    // "" = 自动推断（provider 前缀）
                    "protocol": m.protocol,
                    // "" = 直连
                    "proxy": m.proxy,
                    "is_default": is_default,
                })
            })
            .collect();

        // reqwest 默认读的环境变量（大小写两种形态都读，展示合并值）。
        let env_or = |keys: &[&str]| -> String {
            for k in keys {
                if let Ok(v) = std::env::var(k)
                    && !v.is_empty()
                {
                    return v;
                }
            }
            String::new()
        };
        Ok(Some(serde_json::json!({
            "models": models,
            "env": {
                "http_proxy": env_or(&["HTTP_PROXY", "http_proxy"]),
                "https_proxy": env_or(&["HTTPS_PROXY", "https_proxy"]),
                "all_proxy": env_or(&["ALL_PROXY", "all_proxy"]),
                "no_proxy": env_or(&["NO_PROXY", "no_proxy"]),
            },
            // 代理接线修复后各 lane 的 per-model proxy 支持：
            // 三个 HTTP lane（factory create_provider）全接线；CLI 型 lane
            // 是本地子进程，走进程环境变量。
            "lane_support": [
                {"lane": "OpenAI 兼容（chat/completions）", "per_model_proxy": true},
                {"lane": "Anthropic Messages（/v1/messages）", "per_model_proxy": true},
                {"lane": "OpenAI Responses（codex）", "per_model_proxy": true},
                {"lane": "claude-cli / codex-cli（CLI 子进程）", "per_model_proxy": false,
                 "note": "CLI 型 lane 代理走进程环境变量 HTTPS_PROXY / HTTP_PROXY"},
            ],
            "notes": [
                "per-model proxy 填 http://host:port 或 socks5://host:port，留空 = 直连",
                "非法代理 URL 在 provider 构造时 warn 回落直连（不阻断启动）",
                "环境变量代理由 reqwest 隐式消费；per-model proxy 优先级高于环境变量",
                "改代理后需重新设默认（set_default 热切）或重启网关生效——协议/代理在 provider 构造时消费",
            ],
        })))
    }

    async fn add(
        &self,
        home: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let model_name = crate::handlers::get_str(data, "name")?;
        let model = crate::handlers::get_str(data, "model")?;
        // 模型 identifier 形态校验：此前 WSAPI add 零校验，
        // `../../etc/passwd` 等穿越形态可落盘。宽松档（裸名合法——dashboard
        // 既有契约，见 add_persists_protocol_and_normalizes_alias 回归钉）+
        // 段级穿越/反斜杠/控制字符拒绝，与 CLI `model add` 严格档共享同一
        // 段级检查内核。model_name 显示名是自由文本语义不在
        // 此校验（出口有 sanitize_csv/sanitize_path_segment）。
        nemesis_utils::sanitize::validate_model_entry_name(&model)?;
        let api_key = crate::handlers::get_str(data, "key")?;
        // BUG-20261221-044：本臂可选键读取统一走 loud 助手（键在场但类型
        // 错 = 当轮报错；此前 get_opt_str 静默吞非字符串 → bool stream:true
        // 落 auto、数字 base_url 落直连，违反本文件 loud 纪律）。
        // 写入闸与 update_field proxy/api_base 两臂同源——
        // 裸写把 socks:// 直连假象 / 非 http 端点钉进盘，晚失败难归因。
        let api_base = crate::handlers::get_opt_str_loud(data, "base_url")?
            .unwrap_or_default()
            .trim()
            .to_string();
        nemesis_config::proxy_file::validate_model_api_base_write(&api_base)?;
        let proxy = crate::handlers::get_opt_str_loud(data, "proxy")?
            .unwrap_or_default()
            .trim()
            .to_string();
        nemesis_config::proxy_file::validate_model_proxy_write(&proxy)?;
        // LLM 协议选择器：可选显式协议，缺省 = 自动推断（空串）。
        // 值集校验/归一走单一权威定义；未知值 loud 拒绝。
        let protocol = nemesis_types::capability::normalize_model_protocol(
            &crate::handlers::get_opt_str_loud(data, "protocol")?.unwrap_or_default(),
        )?;
        // per-model 流式开关（stream 键）：可选，缺省不写键 = auto。
        // 归一走统一定义 normalize_stream_value（与 CLI --stream / 配置解析
        // 同源；该定义本身接受 bool），非法值 loud 拒绝（显式提交是当次
        // 意志，不做静默纠偏）。空串 = auto 维持既有语义。
        let stream = match data.get("stream") {
            None | Some(serde_json::Value::Null) => String::new(),
            Some(serde_json::Value::String(s)) if s.is_empty() => String::new(),
            Some(v) => nemesis_config::normalize_stream_value(v).ok_or_else(|| {
                format!("Invalid stream value '{v}'. Use yes | no (aliases: true | false).")
            })?,
        };

        // 供应商合规档案三键（国标批 4，compliance 增强包）：可选透明记录
        // 键（备案号/协议声明/数据来源声明）。compliance 开：非空 trim 后
        // 随条目落盘（raw extra flatten 通道，typed round-trip 不丢——
        // vision/stream 同族）；空 = 不写键（条目零噪音）。compliance 关：
        // 提交即 loud 拒绝（机制随包裁剪，不接受静默丢弃——显式提交是
        // 当次意志）。
        #[cfg(feature = "compliance")]
        let vendor = {
            let mut m = std::collections::BTreeMap::new();
            for key in ["vendor_filing", "vendor_agreement", "vendor_data_source"] {
                // BUG-20261221-044：loud 读取（同臂 base_url/proxy 同款）。
                let v = crate::handlers::get_opt_str_loud(data, key)?
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                if !v.is_empty() {
                    m.insert(key.to_string(), v);
                }
            }
            m
        };
        #[cfg(not(feature = "compliance"))]
        {
            for key in ["vendor_filing", "vendor_agreement", "vendor_data_source"] {
                // BUG-20261221-044：loud 读取（同臂 base_url/proxy 同款）。
                if !crate::handlers::get_opt_str_loud(data, key)?
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
                {
                    return Err(format!(
                        "'{key}' requires a compliance-feature build (security-compliance)"
                    ));
                }
            }
        }

        // Raw RMW via the transaction entry (NOT typed save): preserves the
        // tier/size/real_name/context_window extras other entries may carry —
        // the typed ModelConfig does not model them, so a typed round-trip
        // would drop them (same reason the CLI `model add` is raw JSON).
        // 锁在 update_raw_config 内——探测/校验代码不可能忘锁。
        let mut receipt = super::config::update_raw_config(home, |cfg| {
            let list = cfg
                .get_mut("model_list")
                .and_then(|v| v.as_array_mut())
                .ok_or("config.json has no model_list")?;
            if list
                .iter()
                .any(|m| m.get("model_name").and_then(|v| v.as_str()) == Some(&model_name))
            {
                return Err(format!("model '{}' already exists", model_name));
            }

            let mut entry = serde_json::json!({
                // Same field set the old typed push produced (all-default empties).
                "model_name": model_name,
                "model": model,
                "api_base": api_base,
                "api_key": api_key,
                "proxy": proxy,
                "auth_method": "",
                "connect_mode": "",
                "workspace": "",
                "reasoning_effort": "",
                "protocol": protocol,
                // CLI `model add` parity: tag auto-detect tier explicitly.
                "model_tier": "auto",
            });
            // 流式开关非缺省时写盘（空串不写键 = auto，与 CLI 不传 flag 同形）。
            if !stream.is_empty() {
                entry["stream"] = serde_json::Value::String(stream);
            }
            // vision 钉死键（BUG-20261201-139 入口补齐）：data.vision 在场时
            // 归一条件写入——Some("yes"/"no") 落盘规范形、Ok(None)（缺省/
            // auto/空串/null）不写键 = 走解析链（探针/名字/默认放行）；非法
            // 值 loud 拒绝（与 stream 同形）。归一走统一定义
            // normalize_vision_pin_write（与 update_field / CLI set-vision 同源）。
            let vision = nemesis_types::capability::normalize_vision_pin_write(
                data.get("vision").unwrap_or(&serde_json::Value::Null),
            )?;
            if let Some(pin) = vision {
                entry["vision"] = serde_json::Value::String(pin);
            }
            // 敏感级路由/驻留申报声明键（BUG-20261210-015 入口补齐）：可选
            // 显式提交，缺省不写键 = 未声明（data_class 不设限 / region 未
            // 申报）。归一走统一定义 normalize_data_class_write /
            // normalize_region_write（与 CLI add/set 命令、update_field 同源）；
            // 非法值 loud 拒绝（与 stream 同形）。消费面（chat_guard_scan 双闸）
            // 随合规增强包编译裁剪——vendor 三键同款闸：compliance 关时显式
            // 提交 loud 拒绝（机制随包裁剪，不接受静默忽略——静默收键 =
            // 以为设了闸其实放行）；空串/auto 归一为清除两态构建均无害。
            let data_class = nemesis_types::capability::normalize_data_class_write(
                data.get("data_class").unwrap_or(&serde_json::Value::Null),
            )?;
            let region = nemesis_types::capability::normalize_region_write(
                data.get("region").unwrap_or(&serde_json::Value::Null),
            )?;
            #[cfg(not(feature = "compliance"))]
            {
                if data_class.is_some() || region.is_some() {
                    return Err(
                        "'data_class'/'region' require a compliance-feature build (security-compliance)"
                            .to_string(),
                    );
                }
            }
            #[cfg(feature = "compliance")]
            {
                if let Some(c) = data_class {
                    entry["data_class"] = serde_json::Value::String(c);
                }
                if let Some(r) = region {
                    entry["region"] = serde_json::Value::String(r);
                }
            }
            // 供应商合规档案三键（非空才写键，缺省条目零噪音——键缺席 =
            // 未备案语义，evidence 投影按覆盖度如实报告）。
            #[cfg(feature = "compliance")]
            for (key, val) in &vendor {
                entry[key.as_str()] = serde_json::Value::String(val.clone());
            }

            // parity: auto-fill context_window / max_output_tokens from the
            // models.dev catalog cache on an exact-key hit (silent no-op without
            // a cache — `model catalog-update` / the dashboard button fills it).
            if let Some(cat) = read_catalog(home)
                && let Some(hit) = cat.entries.iter().find(|e| e.key == model)
            {
                entry["context_window"] = serde_json::Value::Number(hit.context_window.into());
                if let Some(mot) = hit.max_output_tokens {
                    entry["max_output_tokens"] = serde_json::Value::Number(mot.into());
                }
            }

            list.push(entry);
            Ok(Some(
                serde_json::json!({ "added": true, "name": model_name }),
            ))
        })?;

        // 保存时轻校验（CLI `model add` 同源，`probe_model_entry`
        // SaveCheck 深度）——**不拒存**：写盘已成功，探测结果（ok/fail/
        // skipped/unsupported 四态）只如实附在回执 `verify` 字段。
        // Err（调用方级失败，罕见）→ skipped 形态兜底，add 本身不失败。
        let verify = probe_model_entry(home, &model_name, ProbeDepth::SaveCheck)
            .await
            .unwrap_or_else(|e| {
                serde_json::json!({
                    "name": model_name, "status": "skipped",
                    "detail": format!("探测未执行：{e}"),
                })
            });
        if let Some(obj) = receipt.as_mut().and_then(|v| v.as_object_mut()) {
            obj.insert("verify".to_string(), verify);
            obj.insert("effort_probe".to_string(), serde_json::json!("background"));
        }
        // effort 探针挂后台（拍板 §五保鲜层①）：开关 agents.probe_effort_on_save
        // （默认开）允许时 spawn 后台探测——add 回执即刻返回，探针写盘
        // effort_probe 后下次 models.list 即见 ✓/✗ 标记。失败只 warn 不回传
        // （保存面不为探针背锅；结果面诚实：没写盘 = UI 恒 ?）。
        if probe_effort_on_save_enabled(home) && tokio::runtime::Handle::try_current().is_ok() {
            let home_bg = home.to_string();
            let name_bg = model_name.clone();
            tokio::spawn(async move {
                if let Err(e) = probe_effort_entry(&home_bg, &name_bg).await {
                    tracing::warn!("[Models] effort probe (add {name_bg}) failed: {e}");
                }
            });
        }
        Ok(receipt)
    }

    /// 模型配置复制（五项增强 ②）：同族模型不必重新填写——
    /// 深拷贝整条目（含 api_key / proxy / 全部 raw extras）改 `model_name`
    /// 追加到列表尾。
    ///
    /// **可选 `new_model`**（漏项补救）：复制时直接换实际调用的
    /// LLM ID（`model` 字段）——「复制 → 换模型」一步到位，不用复制完再
    /// 改一次名。协议/流式随体复制不跟动（同供应商场景正确）。
    ///
    /// **必须服务端做**：`models.list` 对 api_key 脱敏，前端拿不到
    /// 原文 key——前端拼装复制体会把 key 丢掉。raw RMW 保留兄弟条目的
    /// 未类型化 extras（同 add/delete 的理由）。新条目不自动设默认
    /// （复制 ≠ 想切换；要切换用户点「设为默认」）。
    fn copy_model(
        &self,
        home: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let name = crate::handlers::get_str(data, "name")?;
        let new_name = crate::handlers::get_str(data, "new_name")?;
        let new_name = new_name.trim();
        if new_name.is_empty() {
            return Err("new_name must not be empty".to_string());
        }
        // 可选：复制体直接换 LLM ID（缺省/Null = 随体复制原 model 串）。
        let new_model = match data.get("new_model") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => {
                let s = v
                    .as_str()
                    .ok_or("new_model must be a string")?
                    .trim()
                    .to_string();
                if s.is_empty() {
                    return Err("new_model must not be empty".to_string());
                }
                Some(s)
            }
        };
        // new_model 写的是 model identifier 字段——与 `models.add` 同族入口
        // 校验（宽松档：裸名合法，段级穿越/反斜杠/控制字符拒绝），且在触碰
        // config.json 之前执行。BUG-20261104-361 横向排查把 copy 定性为
        // 「安全——不引入新值」，漏看了本参数（2026-10-27 已落地）——补齐。
        if let Some(nm) = &new_model {
            nemesis_utils::sanitize::validate_model_entry_name(nm)?;
        }
        super::config::update_raw_config(home, |cfg| {
            let list = cfg
                .get_mut("model_list")
                .and_then(|v| v.as_array_mut())
                .ok_or("config.json has no model_list")?;
            // 三层引用查找（entry_index_by_ref 单一真相源）：传别名或模型串
            // 皆可命中；克隆本体按下标取（list[idx].clone()，无别名条目同样
            // 可克隆）；回显身份 = entry_ref_identity（无别名条目回显模型串）。
            let idx = entry_index_by_ref(list, name.as_str())
                .ok_or_else(|| format!("model '{}' not found", name))?;
            let src_alias = entry_ref_identity(&list[idx]);
            if list
                .iter()
                .any(|m| m.get("model_name").and_then(|v| v.as_str()) == Some(new_name))
            {
                return Err(format!("model '{}' already exists", new_name));
            }
            let mut entry = list[idx].clone();
            entry["model_name"] = serde_json::Value::String(new_name.to_string());
            if let Some(nm) = &new_model {
                entry["model"] = serde_json::Value::String(nm.clone());
            }
            list.push(entry);
            Ok(Some(
                serde_json::json!({ "copied": true, "name": src_alias, "new_name": new_name }),
            ))
        })
    }

    /// 模型改名（五项增强 ③）：改条目 `model_name` +
    /// 同趟同步全部指向旧名的引用（agents.defaults.llm / agents.small_model /
    /// tools.image_gen.model；`gateway.default_model` 键不存在——默认模型
    /// 唯一存储就是 agents.defaults.llm，启动 get_effective_llm 只读它）。
    ///
    /// **可选 `new_model`**（漏项补救：用户原话「改名（含模型名）」
    /// 指的是实际调用的 LLM ID——复制/改名只动 model_name 别名的话换不了
    /// 模型，全产品面 update_field / CLI 也无改 `model` 串的入口）：同趟
    /// RMW 一并改 `model` 字段。协议/流式是独立字段不跟动（同供应商场景
    /// 正确；跨协议在属性编辑器改）。
    ///
    /// 引用匹配按下标归属（`is_owner`：引用串与被改条目各经
    /// `entry_index_by_ref` 同源解析、比对解析出的下标——与 resolver
    /// 「运行时解析到谁」同语义；`ref_owner` 按名归属只留给展示面
    /// 默认徽标）。改到
    /// **当前默认模型** =
    /// 允许 + 热切（方案 B：「保证用户能用，改错了是
    /// 用户的问题，严格执行用户想法」）：defaults.llm 已在 RMW 里同步成
    /// 新名，闭包后走 apply_runtime_swap（set_default 同一 chokepoint，
    /// 从 config 重解析——`model` 串一并生效），项目 loop 经 bridge 同步。
    fn rename(
        &self,
        home: &str,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let name = crate::handlers::get_str(data, "name")?;
        let new_name = crate::handlers::get_str(data, "new_name")?;
        let new_name = new_name.trim();
        if new_name.is_empty() {
            return Err("new_name must not be empty".to_string());
        }
        // 可选：换实际调用的 LLM ID（缺省/Null = 不动 model 字段；显式空串
        // loud 拒——模型串为空没有意义）。
        let new_model = match data.get("new_model") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => {
                let s = v
                    .as_str()
                    .ok_or("new_model must be a string")?
                    .trim()
                    .to_string();
                if s.is_empty() {
                    return Err("new_model must not be empty".to_string());
                }
                Some(s)
            }
        };
        // new_model 写的是 model identifier 字段——与 `models.add` 同族入口
        // 校验（宽松档：裸名合法，段级穿越/反斜杠/控制字符拒绝），且在触碰
        // config.json 之前执行。BUG-20261104-361 横向排查把 rename 定性为
        // 「出族——不写 identifier」，漏看了本参数（2026-10-27 已落地）——补齐。
        if let Some(nm) = &new_model {
            nemesis_utils::sanitize::validate_model_entry_name(nm)?;
        }
        let final_cfg = super::config::update_raw_config(home, |cfg| {
            // list_ro 取 **owned 克隆**（条目小数组）：归属普查闭包 is_owner
            // 要活到第二趟写阶段（pointer_mut 引用同步期间逐引用判定），
            // 借 cfg 的不可变借用与 pointer_mut 借不到一起。
            let list_ro: Vec<serde_json::Value> = cfg
                .get("model_list")
                .and_then(|v| v.as_array())
                .ok_or("config.json has no model_list")?
                .clone();
            // 三层引用查找（entry_index_by_ref 单一真相源）：传别名或模型串
            // 皆可命中；回显身份走 entry_ref_identity（无别名条目回显模型串）。
            let idx = entry_index_by_ref(&list_ro, name.as_str())
                .ok_or_else(|| format!("model '{}' not found", name))?;
            let old_alias = entry_ref_identity(&list_ro[idx]);
            // 重名检查排除自身（按下标排除——引用串可能是模型串/尾段命中，
            // 字符串比较排除不了「new_name == 命中条目现别名」的自改名形态）。
            if list_ro.iter().enumerate().any(|(i, m)| {
                i != idx && m.get("model_name").and_then(|v| v.as_str()) == Some(new_name)
            }) {
                return Err(format!("model '{}' already exists", new_name));
            }
            // 引用归属普查（entry_index_by_ref 单一真相源，resolver 同序）：
            // 每处引用独立判「指向的是不是被改名条目」——**按下标比对**
            //（引用串经同源三层查找解析出的下标 == 改名主体下标；空引用不
            // 认领）。无别名条目的归属名都是 ""，按名比对（ref_owner 旧法）
            // 会把其他无别名条目的引用偷给被改名条目；复制体共享模型串时
            // 精确名命中压倒软匹配——认领不了指向复制体的引用（否则
            // defaults.llm 会被偷给复制体 + 凭空热切，实障）。
            let is_owner = |v: &str| !v.is_empty() && entry_index_by_ref(&list_ro, v) == Some(idx);
            let old_llm = nemesis_config::resolve_default_llm_ref(Some(&*cfg));
            let was_default = is_owner(&old_llm);
            // BUG-20261206-085：env 钉住的默认引用无法由本程序同步改写——
            // 改名/换 ID 会改变其解析结果时写盘前拒绝（闭包 Err 不落盘）。
            if let Some(env_ref) = nemesis_config::env_default_llm_ref() {
                let mut after = list_ro.clone();
                after[idx]["model_name"] = serde_json::Value::String(new_name.to_string());
                if let Some(nm) = &new_model {
                    after[idx]["model"] = serde_json::Value::String(nm.clone());
                }
                let resolved_before = entry_index_by_ref(&list_ro, &env_ref);
                let resolved_after = entry_index_by_ref(&after, &env_ref);
                if resolved_before != resolved_after {
                    return Err(if resolved_before == Some(idx) {
                        format!(
                            "model '{}' 是环境变量 NEMESISBOT_AGENTS_DEFAULTS_LLM 钉住的默认模型，\
                             改名/换 ID 会让该引用悬空（env 无法由本程序改写，重启后默认模型\
                             解析失败）；请先更新环境变量",
                            entry_ref_identity(&list_ro[idx])
                        )
                    } else {
                        format!(
                            "model '{}' 改名/换 ID 后会被环境变量 NEMESISBOT_AGENTS_DEFAULTS_LLM \
                             钉住的默认模型引用 '{env_ref}' 解析命中（默认模型将在重启后静默\
                             切换到它）；请先更新环境变量",
                            entry_ref_identity(&list_ro[idx])
                        )
                    });
                }
            }

            // 第二趟（写）：三处引用同步（键缺席 = 本来就没指向，跳过不造键）
            // + model_name 改名。
            for path in [
                "/agents/defaults/llm",
                "/agents/small_model",
                "/tools/image_gen/model",
            ] {
                if let Some(v) = cfg.pointer_mut(path)
                    && v.as_str().is_some_and(&is_owner)
                {
                    *v = serde_json::Value::String(new_name.to_string());
                }
            }
            let list = cfg
                .get_mut("model_list")
                .and_then(|v| v.as_array_mut())
                .ok_or("config.json has no model_list")?;
            let entry = list
                .get_mut(idx)
                .ok_or_else(|| format!("model '{}' not found", name))?;
            entry["model_name"] = serde_json::Value::String(new_name.to_string());
            // 可选换 LLM ID：同趟落盘（热切从 config 重解析，一并生效）。
            if let Some(nm) = &new_model {
                entry["model"] = serde_json::Value::String(nm.clone());
            }
            Ok((was_default, old_alias, cfg.clone()))
        })?;

        // 方案 B 热切（was_default 由闭包带出）：改名的是当前默认模型 →
        // set_default 同一 chokepoint（展示三字段 + 统一默认槽 + 主 loop +
        // Forge），项目 loop 经 bridge 同步。
        let (was_default, old_alias, final_cfg) = final_cfg;
        if was_default {
            Self::apply_runtime_swap(&final_cfg, new_name, ctx)?;
            if let Some(bridge) = crate::handlers::projects::projects_bridge() {
                bridge.reload_provider_all();
            }
        }

        Ok(Some(serde_json::json!({
            "renamed": true,
            "name": old_alias,
            "new_name": new_name,
            "model_changed": new_model.is_some(),
        })))
    }

    fn delete(&self, home: &str, name: &str) -> Result<Option<serde_json::Value>, String> {
        // Raw RMW via the transaction entry: a typed round-trip would drop the
        // tier/size/real_name/context_window extras the surviving entries carry.
        // 锁在 update_raw_config 内。
        super::config::update_raw_config(home, |cfg| {
            // 守卫：禁止删除当前默认模型。否则 agents.defaults.llm 变成悬空引用，
            // 下次启动 get_effective_llm → resolve_model_config 找不到模型直接失败。
            // 归属判定与摘除机制见闭包内注释（按下标比对 + remove(idx)）。
            let default_llm = nemesis_config::resolve_default_llm_ref(Some(&*cfg));
            let list = cfg
                .get_mut("model_list")
                .and_then(|v| v.as_array_mut())
                .ok_or("config.json has no model_list")?;
            // 三层引用查找（entry_index_by_ref 单一真相源）：传别名或模型串
            // 皆可命中。默认守卫**按下标**比对（default_llm 经同一查找解析
            // 出的下标 == 命中下标 = 删的是运行时默认；空引用不参与——无
            // 别名条目归属名都是 ""，按名比对会误拦其他无别名条目）；
            // defaults.llm 为空沿用 list[0] 位置兜底（idx == 0）；复制体共享
            // 模型串时精确名命中压倒软匹配——删的不是运行时默认就放行
            //（隐患修复，此前 first_name 位置臂无条件生效，默认在别处时
            // 第一条也删不掉）。移除按命中下标（remove(idx)）——按别名
            // retain 摘不掉无别名条目（缺键 get=None），还会把同别名复制
            // 条目一并误删。
            let idx = entry_index_by_ref(list, name)
                .ok_or_else(|| format!("model '{}' not found", name))?;
            let identity = entry_ref_identity(&list[idx]);
            let is_default = if default_llm.is_empty() {
                idx == 0
            } else {
                entry_index_by_ref(list, &default_llm) == Some(idx)
            };
            if is_default {
                let mut msg = format!(
                    "cannot delete default model '{}'. Switch the default to another model first.",
                    identity
                );
                // BUG-20261206-085：env 钉住的默认引用不随文件键切换——改指环境变量。
                if nemesis_config::env_default_llm_ref()
                    .is_some_and(|r| entry_index_by_ref(list, &r) == Some(idx))
                {
                    msg.push_str(
                        " (the default is pinned by env NEMESISBOT_AGENTS_DEFAULTS_LLM: update that environment variable instead)",
                    );
                }
                return Err(msg);
            }

            list.remove(idx);
            Ok(Some(
                serde_json::json!({ "deleted": true, "name": identity }),
            ))
        })
    }

    fn set_default(
        &self,
        home: &str,
        name: &str,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        // Raw RMW via the transaction entry: a typed round-trip would drop the
        // tier/size/real_name/context_window extras entries carry.
        // 锁在 update_raw_config 内；闭包返回落盘后的配置快照供运行时热切用。
        let final_cfg = super::config::update_raw_config(home, |cfg| {
            let list = cfg
                .get_mut("model_list")
                .and_then(|v| v.as_array_mut())
                .ok_or("config.json has no model_list")?;
            // 三层引用查找（entry_index_by_ref 单一真相源）：传别名或模型串
            // 皆可命中；默认槽写入/热切/回显一律用条目对外引用身份
            //（entry_ref_identity：别名优先，无别名条目回退模型串——raw ""
            // 落盘 defaults.llm 是配置损坏，且空串 resolve 失败会让
            // apply_runtime_swap 的 `?` 在写盘后传播成半状态）。
            let idx = entry_index_by_ref(list, name)
                .ok_or_else(|| format!("model '{}' not found", name))?;
            let alias = entry_ref_identity(&list[idx]);
            // 集群专业职能框架守卫②：图像协议条目唯一消费点 = generate_image
            // 工具，不能坐上 agent 默认对话模型槽（写盘前 loud 拒绝，不产生半状态）。
            {
                let proto = list[idx]
                    .get("protocol")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if nemesis_types::capability::is_image_protocol(proto) {
                    return Err(format!(
                        "'{name}' 是 images-openai 图像协议条目，不能设为默认对话模型\
                         （仅供 generate_image 工具消费）"
                    ));
                }
            }
            // 声明式模型角色守卫②：utility/classifier 条目对话
            // 形态但不是默认对话槽合法形态（杂务消费走 agents.small_model）。
            {
                let role = list[idx].get("role").and_then(|v| v.as_str()).unwrap_or("");
                if !nemesis_types::capability::is_conversation_role(role) {
                    return Err(format!(
                        "'{name}' 声明的 role '{role}' 不是默认对话模型槽的合法形态\
                         （杂务消费走 agents.small_model 指向该条目）"
                    ));
                }
            }
            let entry = list.remove(idx);
            list.insert(0, entry.clone());
            // 同步 agents.defaults.llm：启动时 get_effective_llm 只读这个字段、不看
            // model_list 顺序。不写这行，dashboard 切模型只在运行时生效（provider 已换），
            // 重启后回退到旧模型；若旧模型随后被删，启动会因 "model not found" 失败。
            {
                let obj = cfg
                    .as_object_mut()
                    .ok_or("config.json root is not an object")?;
                let agents = obj.entry("agents").or_insert_with(|| serde_json::json!({}));
                let agents_obj = agents
                    .as_object_mut()
                    .ok_or("config.json agents is not an object")?;
                let defaults = agents_obj
                    .entry("defaults")
                    .or_insert_with(|| serde_json::json!({}));
                let defaults_obj = defaults
                    .as_object_mut()
                    .ok_or("config.json agents.defaults is not an object")?;
                defaults_obj.insert("llm".to_string(), serde_json::Value::String(alias.clone()));
            }
            Ok((alias, cfg.clone()))
        })?;

        // Runtime provider swap so the change takes effect immediately.
        // 唯一 chokepoint（方案A）：展示三字段 + 统一默认槽 +
        // 主 loop + Forge 全在 apply_runtime_swap 内。热切传条目对外引用
        // 身份（entry_ref_identity：别名优先，无别名条目回退模型串——
        // canonical_swap_params → resolve 精确层可解析，不吃推断臂）。
        let (alias, final_cfg) = final_cfg;
        Self::apply_runtime_swap(&final_cfg, &alias, ctx)?;

        // 模型热切联动（BUG）：项目 loop 不经上面的 agent_loop
        // 槽——gateway 装配期一次性 spawn 后永不再读 config。通知 bridge 用
        // 盘上 config 同步全部在跑项目 loop（default no-op；未装配 / 解析
        // 失败时项目 loop 保持现状，见 ProjectLoopManager::reload_providers）。
        if let Some(bridge) = crate::handlers::projects::projects_bridge() {
            bridge.reload_provider_all();
        }

        Ok(Some(
            serde_json::json!({ "set_default": true, "name": alias }),
        ))
    }

    /// 运行期热切（唯一 chokepoint，方案A）：`set_default` 与
    /// `update_field` 的 protocol/proxy-命中-当前默认分支共用。
    ///
    /// 与启动路径（agent_factory::build_agent_loop）同源：typed 解析 +
    /// provider 前缀化 llm_ref + 去前缀 model_name。此前直接拿裸 model
    /// 字段当 llm_ref/模型名：无斜杠名被 factory 默认 provider=openai →
    /// CodexProvider（POST {base}/responses + 模型重映射 gpt-5.2），第三方
    /// OpenAI 兼容端点全被打错路（生产实证：glm-5.3-flash →
    /// "auth failure for provider codex/gpt-5.2: status 401"）；带 yaml:/env:
    /// 引用的 api_key 也会被当字面量发送。api_base 空时默认 base 推断由
    /// resolve_from_model_config 内部完成，无需在此重复。
    ///
    /// 覆盖面：AppState 展示三字段 → 统一默认槽（集群 loop / workflow
    /// 引擎 / guardian judge / SSE·persona 经 default_following wrapper
    /// 跟随，见 nemesis_providers::default_slot）→ 主 loop
    /// set_provider_and_model → Forge 桥。config 落盘由调用方先行完成；
    /// 解析失败时报 Err（config 已保存，与历史行为一致，不静默吞）。
    fn apply_runtime_swap(
        cfg: &serde_json::Value,
        name: &str,
        ctx: &RequestContext,
    ) -> Result<(), String> {
        let swap = Self::canonical_swap_params(cfg, name)?;

        // 概览页同步（BUG）：/api/status 的 model 三字段是 AppState
        // 快照，写点只有启动 set_model_info 与 agent start 的 update_model_info
        // 热换 provider 后概览页仍显示老模型。config 已写成功，展示应跟着走
        // （不依赖 agent_loop 存在）；swap 与启动路径同源解析
        // （canonical_swap_params → resolve_model_config），形态一致。
        *ctx.state.model_name.lock() = swap.model.clone();
        *ctx.state.model_base.lock() = swap.api_base.clone();
        ctx.state.model_has_key.store(
            !swap.api_key.is_empty(),
            std::sync::atomic::Ordering::Release,
        );

        let factory_cfg = nemesis_providers::factory::FactoryConfig {
            proxy: swap.proxy.clone(),
            llm_ref: swap.llm_ref.clone(),
            api_key: swap.api_key.clone(),
            api_base: swap.api_base.clone(),
            // workspace 必须透传（BUG-20261125-018）：CLI 型 lane
            // （claude-cli/codex-cli）的子进程 cwd 直接消费它（claude_cli
            // current_dir / codex_cli -C）——留空 = 热切后 CLI 子进程落在
            // gateway 进程 cwd，与冷启动（agent_factory workspace_dir）
            // 行为分裂。ctx.workspace 由 gateway 装配链填入（WebServerConfig
            // → per-request ctx，值=home/workspace），与冷启动同源。
            workspace: ctx.workspace.clone().unwrap_or_default(),
            connect_mode: swap.connect_mode.clone(),
            protocol: swap.protocol.clone(),
            timeout_secs: swap.timeout_secs,
            stream_mode: swap.stream_mode.clone(),
            cache_breakpoints: swap.cache_breakpoints,
            extra_body: swap.extra_body.clone(),
            account_id: String::new(),
            headers: std::collections::HashMap::new(),
        };
        match nemesis_providers::factory::create_provider(&factory_cfg) {
            Ok(provider) => {
                // （扩展计划）：热切与启动同源——被切模型的
                // `fallback_to` 链在热切路径同样装配（否则启动有链、热切
                // 后链静默消失直至重启）。装配语义单点
                // providers::assemble_fallback_chain，级别解析同
                // canonical_swap_params 的 typed 口径。
                let provider =
                    Self::swap_with_fallback_chain(cfg, name, &factory_cfg.workspace, provider);
                // 统一默认槽（方案A 核心）：与主 loop 同一 provider Arc，
                // 槽消费者（default_following wrapper）经此自动跟随热切，
                // 不再需要逐消费者手写联动。
                nemesis_providers::default_slot::swap(provider.clone(), &swap.model, &swap.llm_ref);

                if let Some(agent_loop) = ctx.state.agent_loop.read().as_ref() {
                    let adapter =
                        Arc::new(ProviderAdapter::new(provider.clone(), swap.model.clone()));
                    agent_loop.set_provider_and_model(adapter, swap.model.clone());
                    tracing::info!(model = %swap.model, "[Models] Runtime provider swapped");

                    // Sync Forge's LLM provider — set_provider cascades to all subsystems.
                    #[cfg(feature = "forge")]
                    {
                        if let Some(ref forge) = ctx.state.forge {
                            // S8：热切同步也挂 aux 账本（与启动装配同源）。
                            let bridge =
                                ForgeProviderBridge::new(provider.clone(), swap.model.clone())
                                    .with_data_store(ctx.state.data_store.clone());
                            forge.set_provider(Arc::new(bridge));
                            // learn 槽重装回落链 caller（自学习铺路批次三）：
                            // set_provider 级联用主模型 bridge 覆盖了启动时
                            // 注入的 bot 侧 ChainLearnCaller——同口径重装保证
                            // 热切后学习对话仍走 learn.model → small_model →
                            // 新主模型链（caller 每阶段现场解析，无陈旧 Arc）。
                            forge.set_learn_caller(Arc::new(
                                crate::handlers::forge::LearnChainCaller::new(
                                    crate::handlers::require_home(ctx)?.to_string(),
                                    crate::handlers::require_workspace(ctx)?.to_string(),
                                )
                                .with_data_store(ctx.state.data_store.clone()),
                            ));
                            tracing::info!(model = %swap.model, "[Models] Forge provider updated");
                        }
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "[Models] Failed to create provider for runtime swap, config saved anyway");
            }
        }
        Ok(())
    }

    /// 热切路径的 fallback 链装配——解析被切模型条目的
    /// `fallback_to` 别名并交由 `providers::assemble_fallback_chain`
    /// 装配（启动路径 agent_factory::wrap_fallback_chain 同源单点）。
    /// config 不是合法 typed 形态 / 键缺失 / 级别为空 = 原样返回 primary
    ///（热切行为不变）。级别 workspace 与主 provider 同源透传
    ///（BUG-20261125-018：CLI 型 lane 子进程 cwd 消费该字段）。
    fn swap_with_fallback_chain(
        raw_cfg: &serde_json::Value,
        name: &str,
        workspace: &str,
        primary: Arc<dyn nemesis_providers::router::LLMProvider>,
    ) -> Arc<dyn nemesis_providers::router::LLMProvider> {
        use nemesis_providers::fallback_provider::FallbackLevel;
        let Ok(typed) = serde_json::from_value::<nemesis_config::Config>(raw_cfg.clone()) else {
            return primary;
        };
        // BUG-20261216-023：条目查找与查找族口径对齐
        //（get_model_by_model_name 六层）——旧实现只认 model_name 精确相等，
        // resolver 合法的 model-only 条目静默丢链（与 agent_factory
        // wrap_fallback_chain 同批修正）。
        let aliases: Vec<String> = typed
            .get_model_by_model_name(name)
            .ok()
            .and_then(|m| m.extra.get("fallback_to"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        if aliases.is_empty() {
            return primary;
        }
        let mut levels = Vec::new();
        for alias in &aliases {
            // 防自引用空转（装配单点另有同款闸，这里提前跳过免无谓 resolve）。
            if alias == name {
                continue;
            }
            match nemesis_config::resolve_model_config(&typed, alias) {
                Ok(fr) => levels.push(FallbackLevel {
                    alias: alias.clone(),
                    model: fr.model_name.clone(),
                    factory: nemesis_providers::factory::FactoryConfig {
                        proxy: fr.proxy.clone(),
                        llm_ref: format!("{}/{}", fr.provider_name, fr.model_name),
                        api_key: fr.api_key.clone(),
                        api_base: fr.api_base.clone(),
                        // 与主 provider 构造同源透传（BUG-20261125-018）：CLI
                        // 型 lane 子进程 cwd 消费该字段——fallback level 留空
                        // 会让故障转移后的 CLI 子进程 cwd 与主 provider 分裂。
                        workspace: workspace.to_string(),
                        connect_mode: fr.connect_mode,
                        protocol: fr.protocol.clone(),
                        timeout_secs: fr.timeout_secs,
                        stream_mode: fr.stream_mode.clone(),
                        cache_breakpoints: fr.cache_breakpoints,
                        extra_body: fr.extra_body.clone(),
                        account_id: String::new(),
                        headers: std::collections::HashMap::new(),
                    },
                }),
                Err(e) => {
                    tracing::warn!("[Models] fallback '{alias}' resolve failed: {e} — 跳过该级");
                }
            }
        }
        nemesis_providers::fallback_provider::assemble_fallback_chain(name, primary, levels)
    }

    /// Resolve the runtime-swap parameters for a model entry the same way the
    /// startup path does (`agent_factory::build_agent_loop` → typed
    /// `resolve_model_config`): provider-prefixed `llm_ref`, de-prefixed model
    /// name, api_key 引用（yaml:/env）解析、api_base 默认推断、显式协议。
    fn canonical_swap_params(
        raw_cfg: &serde_json::Value,
        name: &str,
    ) -> Result<SwapParams, String> {
        let typed: nemesis_config::Config = serde_json::from_value(raw_cfg.clone())
            .map_err(|e| format!("config.json is not a valid typed config: {}", e))?;
        let resolution = nemesis_config::resolve_model_config(&typed, name)
            .map_err(|e| format!("failed to resolve model '{}': {}", name, e))?;
        Ok(SwapParams {
            llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
            model: resolution.model_name,
            api_key: resolution.api_key,
            api_base: resolution.api_base,
            connect_mode: resolution.connect_mode,
            protocol: resolution.protocol,
            timeout_secs: resolution.timeout_secs,
            proxy: resolution.proxy,
            stream_mode: resolution.stream_mode,
            cache_breakpoints: resolution.cache_breakpoints,
            extra_body: resolution.extra_body.clone(),
        })
    }

    /// 模型连通性测试（五项增强 ①：stub → 真实现）。
    ///
    /// 核心逻辑整体下沉到 [`probe_model_entry`]（单一真相源——
    /// `models.add` 保存时轻校验与 CLI `model add` 同源共用）；本方法只
    /// 负责 WSAPI 形态：`data.timeout_secs` 覆盖（钳 1..=120）+ Option 包装。
    async fn test(
        &self,
        home: &str,
        name: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let override_secs = data
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .map(|v| v.clamp(1, 120));
        probe_model_entry(home, name, ProbeDepth::Interactive(override_secs))
            .await
            .map(Some)
    }

    /// (UI entry gap): per-field attribute editor for one
    /// `model_list[]` entry.
    ///
    /// tier/size/real_name/context_window are RAW-JSON extra keys the typed
    /// `ModelConfig` does not model — a typed load/save round-trip would
    /// silently DROP them (the same reason the CLI's `model set-tier` writes
    /// raw JSON). So this writes raw read-modify-write, preserving every
    /// sibling key. Validation mirrors the CLI `model set-*` commands.
    /// tier/effort are hot (the agent re-reads config.json per LLM round via
    /// `check_config_reload`); size/real_name feed the `auto` tier resolution
    /// on that same re-read.
    fn update_field(
        &self,
        home: &str,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let name = crate::handlers::get_str(data, "name")?;
        let field = crate::handlers::get_str(data, "field")?;
        let value = data.get("value").ok_or("missing value")?;

        let normalized: serde_json::Value = match field.as_str() {
            "model_tier" => {
                let s = value.as_str().ok_or("model_tier must be a string")?;
                let tier: nemesis_types::capability::ModelTier =
                    serde_json::from_value(serde_json::Value::String(s.to_string())).map_err(
                        |_| format!("Invalid tier '{s}'. Use one of: auto | mini | normal | big"),
                    )?;
                serde_json::Value::String(tier.to_string())
            }
            "reasoning_effort" => {
                let s = value
                    .as_str()
                    .ok_or("reasoning_effort must be a string")?
                    .trim()
                    .to_lowercase(); // trim：valid_effort 容忍空白，落盘不留（BUG-20261113-151 读侧精确匹配）
                if !nemesis_types::capability::valid_effort(&s) {
                    return Err(format!(
                        "Invalid effort '{s}'. Use one of: {}",
                        nemesis_types::capability::EFFORT_TIERS.join(" | ")
                    ));
                }
                // "off" clears the field (absent/empty = send nothing) — CLI parity.
                serde_json::Value::String(if s == "off" { String::new() } else { s })
            }
            "model_size_b" | "context_window" => {
                let n = value
                    .as_u64()
                    .or_else(|| value.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
                let n = n.ok_or_else(|| format!("{field} must be a positive number"))?;
                if n == 0 {
                    return Err(format!("{field} must be > 0"));
                }
                serde_json::Value::Number(n.into())
            }
            "compact_context_tokens" => {
                // per-model 绝对压缩点：数字 = 到点即压（不乘
                // 比例）；0 / 空串 = 清除（回窗口×75% 默认链）。清除以 Null
                // 作哨兵，应用闭包里「移键」落盘——写 Null 会留 `"key": null`
                // 字节垃圾；resolver 对缺席本就按 None 处理。超过真实窗口时
                // 运行期钳到窗口（compact.rs resolve_compact_trigger，一次性
                // warn），此处不预校验窗口（三级链 + 价目表值网关侧才齐）。
                let n = value.as_u64().or_else(|| {
                    value.as_str().and_then(|s| {
                        if s.trim().is_empty() {
                            Some(0)
                        } else {
                            s.trim().parse::<u64>().ok()
                        }
                    })
                });
                let n = n.ok_or(
                    "compact_context_tokens must be a positive number (or 0/empty to clear)",
                )?;
                if n == 0 {
                    serde_json::Value::Null
                } else {
                    serde_json::Value::Number(n.into())
                }
            }
            "real_name" => {
                let s = value.as_str().ok_or("real_name must be a string")?;
                if s.trim().is_empty() {
                    return Err("real_name must not be empty".to_string());
                }
                serde_json::Value::String(s.trim().to_string())
            }
            "protocol" => {
                // LLM 协议选择器：空串 = 清除（自动推断）；
                // claude 别名归一为 anthropic；未知值 loud 拒绝。
                let s = value.as_str().ok_or("protocol must be a string")?;
                let normalized = nemesis_types::capability::normalize_model_protocol(s)?;
                serde_json::Value::String(normalized)
            }
            "stream" => {
                // per-model 流式开关（stream 键）：空串/auto =
                // 清除（跟随 lane 默认）；yes/no（别名 true/false）归一写盘；
                // 未知值 loud 拒绝——归一走统一定义 normalize_stream_value
                // （与 CLI --stream / 配置解析同源）。构造期消费：改默认模型
                // 需 set_default 热切或重启生效（前端标注同口径）。
                let s = value.as_str().ok_or("stream must be a string")?.trim();
                if s.is_empty() || s.eq_ignore_ascii_case("auto") {
                    serde_json::Value::String(String::new())
                } else {
                    let normalized = nemesis_config::normalize_stream_value(&serde_json::json!(s))
                        .ok_or_else(|| {
                            format!(
                                "Invalid stream value '{s}'. Use yes | no (aliases: true | false), or empty to reset to auto."
                            )
                        })?;
                    serde_json::Value::String(normalized)
                }
            }
            "vision" => {
                // vision 钉死键写入（BUG-20261201-139 入口补齐）：此前读取/
                // 投影链完整但全仓零结构化写入口（add 白名单静默丢、此处
                // loud 拒、CLI 无 flag），唯一途径 = 手编 config.json。归一走
                // 统一定义 normalize_vision_pin_write（与 CLI set-vision /
                // 读取侧 parse_vision_pin 同源）；"auto"/空串/null = 清除
                // （Null 哨兵移键）；非法值 loud 拒绝。vision 是每轮 config
                // mtime 重读族（tier 同族），构造期不消费——不进下方热切臂，
                // 无需 set_default/restart 即生效。
                let normalized_pin = nemesis_types::capability::normalize_vision_pin_write(value)?;
                match normalized_pin {
                    Some(pin) => serde_json::Value::String(pin),
                    None => serde_json::Value::Null,
                }
            }
            "data_class" => {
                // 敏感级路由声明键（BUG-20261210-015 入口补齐）：public|
                // internal|sensitive 归一 canonical 小写；"auto"/空串/null =
                // 清除（Null 哨兵移键 = 不设限）；未知值 loud 拒绝。归一走
                // 统一定义 normalize_data_class_write（与 CLI add/set 命令、
                // 读取侧 parse_data_class_field 同源）。mtime 重读族（tier/
                // vision 同族），不进热切臂。合规增强包闸：消费面
                // （chat_guard_scan 路由闸）随包裁剪——裁剪态 loud 拒绝显式
                // 写入（静默收键 = 以为设了闸其实放行）。
                let normalized_class =
                    nemesis_types::capability::normalize_data_class_write(value)?;
                #[cfg(not(feature = "compliance"))]
                if normalized_class.is_some() {
                    return Err(
                        "'data_class' requires a compliance-feature build (security-compliance)"
                            .to_string(),
                    );
                }
                #[cfg(feature = "compliance")]
                match normalized_class {
                    Some(c) => serde_json::Value::String(c),
                    None => serde_json::Value::Null,
                }
                #[cfg(not(feature = "compliance"))]
                serde_json::Value::Null
            }
            "region" => {
                // 数据驻留区域申报键（BUG-20261210-015 入口补齐）：自由文本
                // trim 落盘（允许集比对在 residency 闸内大小写不敏感）；
                // 空串/null = 清除申报（Null 哨兵移键 = 未申报，闸开启时按
                // 违规处置）。归一走统一定义 normalize_region_write（与 CLI
                // add/set 命令同源）。mtime 重读族，不进热切臂。合规增强包
                // 闸：裁剪态 loud 拒绝显式写入（同 data_class）。
                let normalized_region = nemesis_types::capability::normalize_region_write(value)?;
                #[cfg(not(feature = "compliance"))]
                if normalized_region.is_some() {
                    return Err(
                        "'region' requires a compliance-feature build (security-compliance)"
                            .to_string(),
                    );
                }
                #[cfg(feature = "compliance")]
                match normalized_region {
                    Some(r) => serde_json::Value::String(r),
                    None => serde_json::Value::Null,
                }
                #[cfg(not(feature = "compliance"))]
                serde_json::Value::Null
            }
            "proxy" => {
                // 代理设置页：空串 = 清除（直连）；非空做前缀校验——白名单
                // 单一真相源 = nemesis_config::proxy_file::PROXY_PREFIXES
                //（BUG-20261114-064：socks:// 已除名，reqwest/hyper-util 都
                // 不认这个 scheme——env 路径静默直连、显式路径连接期按
                // HTTP CONNECT 打 SOCKS 端口失败），彻底校验留给 provider
                // 构造（非法 warn 回落直连，不阻断）。注意：代理在 provider
                // 构造时消费——改默认模型的代理后需 set_default 热切或重启
                // 网关生效（前端代理页已自动跟发 set_default）。
                let s = value.as_str().ok_or("proxy must be a string")?.trim();
                // BUG-20261210-017：校验委托单一真相源（add 面同源）。
                nemesis_config::proxy_file::validate_model_proxy_write(s)?;
                serde_json::Value::String(s.to_string())
            }
            "api_base" => {
                // 模型端点 URL（2026-11-08 C-4：ModelsView 行内编辑）。
                // 空串 = 清除（回 provider 前缀自动推断——typed String
                // 空串即「未设」语义，与 CLI `model add` 不带 --base 同形）；
                // 非空要求 http(s):// 前缀（api_base 是 HTTP 端点，不接受
                // socks 代理形态——那是 proxy 字段的职责）。彻底校验（URL
                // 可解析、路径形态）留给 provider 构造。注意：api_base 在
                // provider 构造时消费——改默认条目走既有热切联动（下方
                // matches! 臂已并入）。
                let s = value.as_str().ok_or("api_base must be a string")?.trim();
                // BUG-20261210-017：校验委托单一真相源（add 面同源）。
                nemesis_config::proxy_file::validate_model_api_base_write(s)?;
                serde_json::Value::String(s.to_string())
            }
            "vendor_filing" | "vendor_agreement" | "vendor_data_source" => {
                // 供应商合规档案三键（国标批 4，2026-12-06）：透明记录键
                // （备案号/协议声明/数据来源声明）。空串 = 清除（Null 哨兵
                // 移键，compact_context_tokens 同款）；非空 trim 落盘。
                // 纯记录键——无运行期消费（compliance.evidence 投影时只读
                // 汇总），无热切分支（不进上方 matches! 联动）。本臂无条件
                // 编译（记录键全构建可用——Dashboard attr 编辑器同款通道）；
                // models.add 的 vendor 提交通道仍随 compliance 包闸（裁剪态
                // 提交即 loud 拒）。raw extra flatten 通道 typed round-trip
                // 不丢（vision/stream 同族）。
                let s = value
                    .as_str()
                    .ok_or_else(|| format!("{field} must be a string"))?;
                let s = s.trim();
                if s.is_empty() {
                    serde_json::Value::Null
                } else {
                    serde_json::Value::String(s.to_string())
                }
            }
            _ => {
                return Err(format!(
                    "unknown field '{field}'. Supported: model_tier | reasoning_effort | model_size_b | real_name | context_window | compact_context_tokens | protocol | proxy | stream | api_base | vision | data_class | region | vendor_filing | vendor_agreement | vendor_data_source"
                ));
            }
        };

        // 锁在 update_raw_config 内；闭包返回 (是否默认条目, 热切用引用身份,
        // 落盘后的配置快照)。热切身份 = entry_ref_identity（别名优先，无别名
        // 条目回退模型串）——空串 resolve 失败会让 apply_runtime_swap 的 `?`
        // 在写盘后传播成半状态。
        let (entry_is_default, entry_swap_ref, final_cfg) =
            super::config::update_raw_config(home, |cfg| {
                let default_llm = nemesis_config::resolve_default_llm_ref(Some(&*cfg));
                let list = cfg
                    .get_mut("model_list")
                    .and_then(|v| v.as_array_mut())
                    .ok_or("config.json has no model_list")?;
                // 三层引用查找（entry_index_by_ref 单一真相源，替换此前内联
                // model_name||model 双键——补齐尾段软匹配层，与全文件条目
                // 查找口径一致）。热切/回显用命中条目的对外引用身份（而非
                // 调用方 name）：name 可能是模型串命中，裸串走 resolve 推断
                // 臂会拿到不带本条目 key 的合成 resolution，热切会造出坏
                // provider。
                let idx = entry_index_by_ref(list, name.as_str())
                    .ok_or_else(|| format!("model '{name}' not found"))?;
                // 默认判定（改 protocol/proxy/stream/api_base 时的热切条件）：
                // **按下标**比对（default_llm 经同一查找解析出的下标 == 命中
                // 下标 = 改的是运行时默认；空引用不参与——无别名条目归属名
                // 都是 ""，按名比对会把其他无别名条目误判成默认而假热切）。
                // 权威是 agents.defaults.llm（get_effective_llm），不含
                // list[0] 位置臂；复制体共享模型串时精确名命中压倒软匹配——
                // 改的不是运行时默认就绝不假热切、不造成内存/磁盘默认分叉
                //（隐患修复）。
                let entry_is_default =
                    !default_llm.is_empty() && entry_index_by_ref(list, &default_llm) == Some(idx);
                let entry_swap_ref = entry_ref_identity(&list[idx]);
                {
                    // 守卫②b（原地转换面，2026-11-15）：protocol 在
                    // provider 构造期消费，图像协议条目唯一消费点 =
                    // generate_image 工具——**当前默认条目**经属性编辑
                    // 原地转成 images-openai 与 set_default 守卫②同罪
                    // （写盘前 loud 拒绝，不产生「盘上默认条目非法、
                    // 重启 factory 拒绝 → NullProvider 降级」半状态）。
                    // 非默认条目放行——图像条目的正常创建路径就是
                    // 属性编辑 / 带协议 add。
                    let entry = list
                        .get_mut(idx)
                        .ok_or_else(|| format!("model '{name}' not found"))?;
                    if field == "protocol"
                        && entry_is_default
                        && nemesis_types::capability::is_image_protocol(
                            normalized.as_str().unwrap_or(""),
                        )
                    {
                        return Err(format!(
                            "'{name}' 是当前默认对话模型，不能原地改为 images-openai \
                             图像协议（仅供 generate_image 工具消费）——\
                             请先把默认模型切到其他条目再改"
                        ));
                    }
                    // Null 哨兵 = 清除：移键落盘（写 Null 会留 `"key": null`
                    // 字节垃圾；resolver 对缺席本就按 None 处理）。
                    if normalized.is_null() {
                        if let Some(obj) = entry.as_object_mut() {
                            obj.remove(field.as_str());
                        }
                    } else {
                        entry[field.as_str()] = normalized.clone();
                    }
                }
                Ok((entry_is_default, entry_swap_ref, cfg.clone()))
            })?;

        // 统一默认槽联动（方案A）：protocol/proxy/stream/api_base 在
        // provider 构造时消费——改的是当前默认模型时补跑运行时热切（此前
        // 只有前端代理页自动跟发 set_default 打补丁，模型页改 protocol 后
        // workflow/集群/SSE 侧槽全是旧 provider；stream 同为构造期消费，
        // 补进热切联动；api_base C-4 行内编辑同口径）。tier/effort/size/
        // real_name/context_window 走 agent loop 的 config mtime 重读，
        // 不经此处。
        if matches!(field.as_str(), "protocol" | "proxy" | "stream" | "api_base")
            && entry_is_default
        {
            Self::apply_runtime_swap(&final_cfg, &entry_swap_ref, ctx)?;
            // 模型热切联动（BUG 同族）：update_field 改默认模型
            // 的构造期消费字段时，项目 loop 同样要经 bridge 同步——
            // set_default / rename 两处同款（漏接 = 项目 loop 保持旧
            // protocol/proxy/stream 直至重启）。
            if let Some(bridge) = crate::handlers::projects::projects_bridge() {
                bridge.reload_provider_all();
            }
        }
        // effort 探针保鲜（拍板 §五层①）：请求面字段（reasoning_effort/
        // protocol/proxy/stream/api_base）改动 = 旧 effort_probe 判定可能
        // 已失真 → 后台重探。元数据字段（tier/size/real_name/context_window/
        // compact_context_tokens）不上线不触发。开关与 add 同源。
        if matches!(
            field.as_str(),
            "reasoning_effort" | "protocol" | "proxy" | "stream" | "api_base"
        ) && probe_effort_on_save_enabled(home)
            && tokio::runtime::Handle::try_current().is_ok()
        {
            let home_bg = home.to_string();
            let name_bg = name.clone();
            tokio::spawn(async move {
                if let Err(e) = probe_effort_entry(&home_bg, &name_bg).await {
                    tracing::warn!("[Models] effort probe (update_field {name_bg}) failed: {e}");
                }
            });
        }
        Ok(Some(serde_json::json!({
            "updated": true, "name": name, "field": field, "value": normalized,
        })))
    }

    /// P2B（根修配套）：模型工具健康视图——近 `days` 天
    /// 每模型工具调用数 / 参数校验失败数 / 失败率；样本足够（tool_calls
    /// ≥ 10）且失败率 ≥ 20% 时给 tier 校准建议（`model probe` / `model
    /// set-tier` / 换出 worker 池）。阈值是启发式护栏（P2A 闸的长期数据
    /// 面），不是硬闸。data.days 可覆盖窗口（1~90 夹取，默认 7）。
    /// 账本未装配（无 DataStore）= 空列表 + note，不是错误。
    fn health(
        &self,
        ctx: &RequestContext,
        data: Option<serde_json::Value>,
    ) -> Result<Option<serde_json::Value>, String> {
        let Some(ref ds) = ctx.state.data_store else {
            return Ok(Some(serde_json::json!({
                "days": 0,
                "models": [],
                "note": "usage 账本未装配，无工具健康数据",
            })));
        };
        let days = data
            .as_ref()
            .and_then(|d| d.get("days"))
            .and_then(|v| v.as_i64())
            .unwrap_or(7)
            .clamp(1, 90);
        let mut rows = ds.query_model_tool_health(days)?;
        apply_health_hints(&mut rows, days);
        Ok(Some(serde_json::json!({ "days": days, "models": rows })))
    }

    /// catalog cache status for the models page header (no spawn, no
    /// network — reads the cache file directly; the file shape
    /// matches the CLI's `catalog.rs` cache).
    ///
    /// 路径唯一依据 = `nemesis_path::models_catalog_cache_path`
    /// （`<home>/workspace/data/models_catalog.json`；与 CLI `model
    /// catalog-update` 共用同一函数—— 曾抓到过一次读写路径分叉，
    /// 从 home 根迁入 workspace/data 后路径收进 nemesis-path，
    /// 读取时自动 rename legacy 文件）。
    fn catalog_info(&self, home: &str) -> Result<Option<serde_json::Value>, String> {
        let home_pb = std::path::PathBuf::from(home);
        let path = nemesis_path::models_catalog_cache_path(&home_pb);
        nemesis_path::migrate_legacy_models_catalog_cache(&home_pb);
        if !path.exists() {
            return Ok(Some(
                serde_json::json!({ "exists": false, "fetched_at": "", "entries": 0 }),
            ));
        }
        let raw = std::fs::read_to_string(&path).map_err(|e| format!("read catalog cache: {e}"))?;
        let v: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| format!("parse catalog cache: {e}"))?;
        Ok(Some(serde_json::json!({
            "exists": true,
            "fetched_at": v.get("fetched_at").and_then(|x| x.as_str()).unwrap_or(""),
            "entries": v.get("entries").and_then(|x| x.as_array()).map(|a| a.len()).unwrap_or(0),
        })))
    }

    /// refresh the models.dev catalog by spawning the CLI
    /// (`nemesisbot model catalog-update`) — the fetch/parse/mirror-fallback
    /// logic lives in the binary's `catalog.rs`, so the subprocess is the
    /// single source of truth (same shape as the sandbox handler's
    /// `run_cli_subcmd`). Note NEMESISBOT_HOME semantics: the CLI JOINS
    /// `.nemesisbot` onto the env value, so we pass the PARENT of home.
    async fn catalog_update(&self, home: &str) -> Result<Option<serde_json::Value>, String> {
        let home_pb = std::path::PathBuf::from(home);
        let env_home = home_pb.parent().unwrap_or(&home_pb).to_path_buf();
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(90),
            tokio::process::Command::new(&exe)
                .arg("model")
                .arg("catalog-update")
                .env("NEMESISBOT_HOME", &env_home)
                // 90s 超时臂 = wait future 被 drop：不开 kill_on_drop 会泄漏
                // 挂死的子 nemesisbot（孤儿继续跑网络操作，结果被弃）
                // （BUG-20261111-082 同族）。
                .kill_on_drop(true)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .output(),
        )
        .await
        .map_err(|_| "model catalog-update timed out (90s)".to_string())?
        .map_err(|e| format!("spawn model catalog-update: {e}"))?;
        if !output.status.success() {
            let stderr = nemesis_utils::child_decode::decode_child_output(&output.stderr);
            return Err(format!(
                "model catalog-update failed (status {}): {}",
                output.status,
                stderr.trim()
            ));
        }
        // Report the refreshed cache state (catalog_info reads the file the
        // child just wrote — home-side path, not the env-parent path).
        let info = self.catalog_info(home)?.unwrap_or(serde_json::Value::Null);
        Ok(Some(info))
    }
}

// helpers -----------------------------------------------------------

/// ProviderType → 前端展示标签（models.test 的 lane 字段）。
fn lane_label(t: nemesis_providers::factory::ProviderType) -> &'static str {
    use nemesis_providers::factory::ProviderType;
    match t {
        ProviderType::HttpCompat => "openai-compat",
        ProviderType::Anthropic => "anthropic",
        ProviderType::Codex => "responses",
        ProviderType::ClaudeCli => "claude-cli",
        ProviderType::CodexCli => "codex-cli",
        ProviderType::GitHubCopilot => "copilot",
        ProviderType::WebChat => "webchat",
    }
}

/// 错误文本 → 粗分类 kind（models.test 的 kind 字段）。单一权威 =
/// nemesis-utils 错误分类器（与 agent loop / fallback 同源词表）；
/// Timeout 细分 connect（连接建立失败 = 端点死了，与慢响应不同门）。
fn error_kind(msg: &str) -> &'static str {
    use nemesis_utils::llm_error_class::{LlmErrorClass, classify_llm_error, is_connect_error};
    match classify_llm_error(msg) {
        Some(LlmErrorClass::Auth) => "auth",
        // 403/内容风控单列 kind（BUG-20261123-012）：前端可辨识，不冒充
        // auth——models.test 报 forbidden 时用户该看的是内容/权限面不是 key。
        Some(LlmErrorClass::Forbidden) => "forbidden",
        Some(LlmErrorClass::Billing) => "billing",
        Some(LlmErrorClass::RateLimit) => "rate_limit",
        Some(LlmErrorClass::Timeout) => {
            if is_connect_error(msg) {
                "connect"
            } else {
                "timeout"
            }
        }
        Some(LlmErrorClass::Format) => "format",
        Some(LlmErrorClass::Overloaded) => "overloaded",
        // 上下文溢出单列 kind（前端可辨识，不冒充 format）。
        Some(LlmErrorClass::ContextOverflow) => "context_overflow",
        None => "other",
    }
}

// 保存时轻校验 + models.test 单一真相源
//
// `probe_model_entry` 三入口共用：WSAPI `models.test`（Interactive）、
// `models.add` 写盘后轻校验（SaveCheck）、CLI `model add` 写盘后轻校验
// （SaveCheck）。核心链与 set_default 热切 / 启动装配同源
// （canonical_swap_params → FactoryConfig → resolve_provider_selection →
// create_provider → max_tokens=16 ping）：协议 lane、流式配置、api_key
// 引用（env:/yaml:/vault）全部与生产一致——测过 = 真能用。

/// 探测深度。
pub enum ProbeDepth {
    /// `models.test` 语义：lane 默认超时（HTTP 30s / CLI 型 lane 60s——
    /// spawn 成本），`Some(n)` 为调用方覆盖（已钳 1..=120）。
    Interactive(Option<u64>),
    /// 保存时轻校验语义：HTTP lane 固定 5s ping（轻校验不当长测）；
    /// CLI 型 lane 诚实 skip（`status: "skipped"`）——spawn 成本恒超 5s，
    /// 测了必假超时，运行期首报为准。
    SaveCheck,
}

/// 保存时轻校验的 HTTP lane ping 预算（秒）——轻校验不当长测。
const SAVE_CHECK_TIMEOUT_SECS: u64 = 5;

/// 模型条目连通性探测核心（单一真相源）。
///
/// 返回值形态（`models.test` 前端圆点状态机的唯一输入；保存轻校验的
/// `verify` 字段同形）：
/// `{name, status: ok|fail|skipped|unsupported, latency_ms, detail, kind, lane}`
/// - `ok`：ping 成功（`latency_ms` + `lane`）；
/// - `fail`：配置类（resolve/构造失败，如缺 key）或请求类失败——不拒存，
///   只如实上报（`kind` 粗分类 config/auth/billing/rate_limit/timeout/
///   connect/format/overloaded/other，走 nemesis-utils 错误分类器同源词表）；
/// - `skipped`：仅 SaveCheck × CLI 型 lane（诚实 skip，理由在 `detail`）；
/// - `unsupported`：images-openai 图像 lane（不能对话，不红不绿保持灰）。
///
/// Err 仅限调用方级失败（读 config 失败 / 条目不存在）——探测结果本身
/// 恒 Ok（保存路径不因探测失败拒存，调用方也就无需区分）。
pub async fn probe_model_entry(
    home: &str,
    name: &str,
    depth: ProbeDepth,
) -> Result<serde_json::Value, String> {
    // 条目必须真实存在（entry_index_by_ref 三层查找——传别名或模型串皆可
    // 命中；防 resolve 推断臂造出假条目测试）。命中后下传身份 =
    // entry_ref_identity（见下方注释），canonical_swap_params 精确层 +
    // 各分支回显身份一致。
    let raw_cfg = super::config::read_raw_config(home)?;
    let list = raw_cfg
        .get("model_list")
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("model '{}' not found", name))?;
    let idx =
        entry_index_by_ref(list, name).ok_or_else(|| format!("model '{}' not found", name))?;
    // 下传身份 = entry_ref_identity（别名优先，无别名条目回退模型串——
    // 空串 resolve 必败，探针会拿到无意义 fail 报告）。
    let alias = entry_ref_identity(&list[idx]);
    let name: &str = alias.as_str();
    let proto = list[idx]
        .get("protocol")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if nemesis_types::capability::is_image_protocol(&proto) {
        return Ok(serde_json::json!({
            "name": name,
            "status": "unsupported",
            "detail": "图像生成条目不能对话测试（仅供 generate_image 工具消费）",
            "lane": "images-openai",
        }));
    }

    // 与 set_default 热切同源的解析（typed resolve + key 引用解引用）。
    let fail = |detail: String, kind: &str| {
        Ok(serde_json::json!({
            "name": name, "status": "fail", "detail": detail, "kind": kind,
        }))
    };
    let swap = match ModelsHandler::canonical_swap_params(&raw_cfg, name) {
        Ok(s) => s,
        Err(e) => return fail(e, "config"),
    };
    let factory_cfg = nemesis_providers::factory::FactoryConfig {
        proxy: swap.proxy.clone(),
        llm_ref: swap.llm_ref.clone(),
        api_key: swap.api_key.clone(),
        api_base: swap.api_base.clone(),
        // workspace 与 set_default 热切同源透传（BUG-20261125-018）：CLI 型
        // lane 子进程 cwd 消费它，探测形态贴近真实使用形态（home/workspace
        // = gateway 冷启动口径）。
        workspace: Path::new(home)
            .join("workspace")
            .to_string_lossy()
            .to_string(),
        connect_mode: swap.connect_mode.clone(),
        protocol: swap.protocol.clone(),
        timeout_secs: swap.timeout_secs,
        stream_mode: swap.stream_mode.clone(),
        cache_breakpoints: swap.cache_breakpoints,
        extra_body: swap.extra_body.clone(),
        account_id: String::new(),
        headers: std::collections::HashMap::new(),
    };
    // lane 探测（纯函数，无网络）+ 按深度定超时：Interactive 用 lane
    // 默认（CLI 型放宽）/覆盖值；SaveCheck 固定 5s，CLI 型诚实 skip。
    let (lane, timeout_secs) =
        match nemesis_providers::factory::resolve_provider_selection(&factory_cfg) {
            Ok(sel) => {
                let label = lane_label(sel.provider_type);
                // 本地装配型 lane（CLI 三型 + webchat 进程内通道）：SaveCheck
                // 不做连通性校验——spawn/浏览器 turn 成本大于轻校验预算，
                // 运行期首报为准。webchat 的 Interactive 探测 = 经 hook 真
                // 实最小 turn（登录态缺失时诚实报 action_required）。
                let local_lane = matches!(
                    sel.provider_type,
                    nemesis_providers::factory::ProviderType::ClaudeCli
                        | nemesis_providers::factory::ProviderType::CodexCli
                        | nemesis_providers::factory::ProviderType::GitHubCopilot
                        | nemesis_providers::factory::ProviderType::WebChat
                );
                match depth {
                    ProbeDepth::Interactive(ov) => {
                        (label, ov.unwrap_or(if local_lane { 60 } else { 30 }))
                    }
                    ProbeDepth::SaveCheck => {
                        if local_lane {
                            return Ok(serde_json::json!({
                                "name": name, "status": "skipped", "lane": label,
                                "detail": "本地装配型 lane（CLI/webchat）保存时不做\
                                           连通性校验（spawn/浏览器成本大于轻校验\
                                           预算）——运行期首报为准",
                            }));
                        }
                        (label, SAVE_CHECK_TIMEOUT_SECS)
                    }
                }
            }
            Err(e) => return fail(e, "config"),
        };
    let provider = match nemesis_providers::factory::create_provider(&factory_cfg) {
        Ok(p) => p,
        Err(e) => return fail(e, "config"),
    };

    // 最小对话 ping：max_tokens=16，费用可忽略。
    let messages = vec![nemesis_providers::types::Message::text("user", "ping")];
    let options = nemesis_providers::types::ChatOptions {
        max_tokens: Some(16),
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(timeout_secs),
        provider.chat(&messages, &[], &swap.model, &options),
    )
    .await;
    let latency_ms = started.elapsed().as_millis() as u64;
    match result {
        Err(_) => Ok(serde_json::json!({
            "name": name, "status": "fail", "kind": "timeout",
            "detail": format!("测试超时（{}s）——端点无响应", timeout_secs),
            "latency_ms": latency_ms, "lane": lane,
        })),
        Ok(Ok(_resp)) => Ok(serde_json::json!({
            "name": name, "status": "ok",
            "latency_ms": latency_ms, "lane": lane, "detail": "",
        })),
        Ok(Err(e)) => {
            let msg = e.to_string();
            let kind = error_kind(&msg);
            Ok(serde_json::json!({
                "name": name, "status": "fail", "kind": kind,
                "detail": msg, "latency_ms": latency_ms, "lane": lane,
            }))
        }
    }
}

// ---------------------------------------------------------------------------
// 思考强度档位主动探测（probe 二期，2026-11-09，已拍板方案 §五）
//
// 「未知模型档位确认走主动探测：探测前置到模型添加时，不撞 400 才知道」。
// 判据 = HTTP 状态码（200 接受 / 4xx 拒绝），7 个并发 tiny 请求（6 个 wire
// 值 + 1 个对照假值 `zzz-not-a-tier`；off 不探测 = 不发键任何端点都不会拒），
// 输入合计 14 字符、max_tokens:1 钳死，成本趋近零。原始 wire 值经
// `ChatOptions.per_request_extra_body` 送上线（级别最高——键级覆盖方言翻译
// 与条目 extra_body 钉档），探测请求体与实机验证脚本字节同形。
//
// 对照判别（拍板原文）：对照假值被 400 → 端点严格校验 → 结果可信
// （control=strict）；对照也 200 → 服务端不校验该键 → 「接受」全部作废，
// 诚实标注未验证（control=ignore）——宽容端点 acceptance ≠ effective。
//
// 结果保存 = 条目 extra 键 `effort_probe`（与 vision_probe / model_tier
// 同族同机制，per-model 元数据单一真相源在条目上）；写盘 raw RMW 整体
// 覆盖（重探语义），typed round-trip 回归锁保证不被其他保存路径抹掉。
//
// 诚实边界（拍板 §五）：probe 只能测「标准键它认不认」，测不出私有方言
// 键名；anthropic/codex/CLI 型 lane 不适用本探测（诚实 skip——anthropic
// 预算映射依赖运行期 max_tokens，静态 tiny 探针测不准）。
// ---------------------------------------------------------------------------

/// 单档位探测判定（纯分类，无 IO——测试钉状态码判据）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum EffortProbeVerdict {
    /// 请求 200：该 wire 值被端点接受。
    Accepted,
    /// 4xx 拒绝（错误原文截断存证，tooltip 挂端点原文）。
    Rejected(String),
    /// 传输类失败（网络/鉴权/限流/超时/5xx）——不说明词汇合法性，不写盘。
    Inconclusive(String),
}

/// 错误 → 判定分类（纯函数）。生产分类器同源词表先行
/// （auth/billing/rate-limit/timeout/overloaded = 未定，不让账户面问题
/// 污染档位判定），其次 4xx 状态码 = 拒绝，其余 = 未定。
pub(crate) fn classify_probe_error(msg: &str) -> EffortProbeVerdict {
    use nemesis_utils::llm_error_class::{LlmErrorClass, classify_llm_error};
    if let Some(class) = classify_llm_error(msg)
        && !matches!(
            class,
            LlmErrorClass::Format | LlmErrorClass::ContextOverflow
        )
    {
        return EffortProbeVerdict::Inconclusive(msg.to_string());
    }
    match nemesis_utils::llm_error_class::extract_http_status(msg) {
        Some(code) if (400..500).contains(&code) => {
            // 200 字符截断与 failover 层 body 摘要同宽（存证不膨胀）。
            EffortProbeVerdict::Rejected(msg.chars().take(200).collect())
        }
        _ => EffortProbeVerdict::Inconclusive(msg.to_string()),
    }
}

/// 探测候选 wire 值（6 个非 off 档位；off 不探测——不发键不会拒）。
pub(crate) const EFFORT_PROBE_CANDIDATES: [&str; 6] =
    ["minimal", "low", "medium", "high", "xhigh", "max"];

/// 对照假值（拍板 §五原文）：任何合法词表都不会收录的形态——它的判定
/// 揭示端点校验风格（strict / ignore）。
pub(crate) const EFFORT_PROBE_CONTROL: &str = "zzz-not-a-tier";

/// 6 档判定 + 对照判定 → (`effort_probe` 记录 JSON, 摘要文案)。
/// 纯函数（§五对照判别单一裁决点）；`None` = 探测不完整（对照传输类
/// 失败），调用方不写盘、如实上报。
pub(crate) fn aggregate_effort_probe(
    results: &[(&'static str, EffortProbeVerdict)],
    control: &EffortProbeVerdict,
) -> Option<(serde_json::Value, String)> {
    // 对照未定 = 整轮探测不可信（基准面没建立），不写盘。
    let strict = match control {
        EffortProbeVerdict::Accepted => false,
        EffortProbeVerdict::Rejected(_) => true,
        EffortProbeVerdict::Inconclusive(e) => {
            tracing::warn!("[Models] effort probe control inconclusive: {e}");
            return None;
        }
    };

    let mut accepted: Vec<&str> = Vec::new();
    let mut rejected = serde_json::Map::new();
    let mut n_accepted_raw = 0usize;
    for (wire, verdict) in results {
        match verdict {
            EffortProbeVerdict::Accepted => {
                n_accepted_raw += 1;
                // 对照=ignore（服务端不校验键）：「接受」全部作废
                // （拍板原文——宽容端点 acceptance ≠ effective），只留
                // 拒绝项与 control 标记。
                if strict {
                    accepted.push(wire);
                }
            }
            EffortProbeVerdict::Rejected(body) => {
                // 对照=ignore 时的 4xx 仍真实：端点忽略未知假值却拒绝
                // 该已知值 = 它解析了档位词汇，拒绝成立。
                rejected.insert((*wire).to_string(), serde_json::json!(body));
            }
            // 单档传输类失败：该档不进任何列表（UI 渲染 ? 未定）。
            EffortProbeVerdict::Inconclusive(_) => {}
        }
    }

    let probed_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let control_label = if strict { "strict" } else { "ignore" };
    let record = serde_json::json!({
        "accepted": accepted,
        "rejected": rejected,
        "control": control_label,
        "probed_at": probed_at,
    });
    let summary = if strict {
        format!(
            "对照=strict（端点严格校验）：接受 {}/6，拒绝 {}",
            n_accepted_raw,
            rejected.len()
        )
    } else {
        format!(
            "对照=ignore（服务端不校验 reasoning_effort 键，接受结果作废＝未验证）：\
             原始接受 {n_accepted_raw}/6，真实拒绝 {}",
            rejected.len()
        )
    };
    Some((record, summary))
}

/// effort_probe 写回（raw RMW 整体覆盖；条目按 [`entry_index_by_ref`]
/// 三层命中）。与 CLI set-tier / probe 的条目写法同族——不动兄弟 extras。
/// pub(crate)：回归测试在 handlers 兄弟子模块（内联测试被
/// check-inline-tests.sh 禁）。
pub(crate) fn write_effort_probe(
    home: &str,
    name: &str,
    record: &serde_json::Value,
) -> Result<(), String> {
    super::config::update_raw_config(home, |cfg| {
        let list = cfg
            .get_mut("model_list")
            .and_then(|v| v.as_array_mut())
            .ok_or("config.json has no model_list")?;
        // BUG-20261221-043：单层 model_name 精确匹配漏无别名条目——
        // probe_effort_entry 入口经 entry_index_by_ref 三层命中后下传
        // entry_ref_identity（无别名=模型串），写回却只认 model_name 键，
        // 探测结果被 not found 丢弃。与入口同源三层命中。
        let idx =
            entry_index_by_ref(list, name).ok_or_else(|| format!("model '{name}' not found"))?;
        let entry = &mut list[idx];
        entry["effort_probe"] = record.clone();
        Ok(())
    })
}

/// `agents.probe_effort_on_save` 现读（保存面自动触发闸，默认开；
/// config 读失败 = 保守按开——探测是只读行为，误关比误开的代价大）。
///
/// **直读磁盘 raw**（不走 [`super::config::load_config`] 的 live-first
/// 路径）：CLI 进程本无 live store（磁盘即真相）；gateway 进程 live 与
/// 磁盘同源（写路径都落盘）。走 live-first 会让「本进程早期装过全局
/// ConfigStore 的任何测试」的配置冒充本 home 的磁盘配置——测试套件里
/// 跨测试污染（w5b2 实录：闸读到别的测试的 live config，开关失灵）。
/// 闸只关心一个布尔键，raw 读语义等价且免疫污染。
pub fn probe_effort_on_save_enabled(home: &str) -> bool {
    super::config::read_raw_config(home)
        .ok()
        .and_then(|raw| {
            raw.get("agents")
                .and_then(|a| a.get("probe_effort_on_save"))
                .and_then(|v| v.as_bool())
        })
        .unwrap_or(true)
}

/// 探测后自动修正配置档位（拍板 2026-11-09：探测出当前档位被端点拒绝时
/// **自动改写**为最近可接受档——绝不留手动填写；修正显式注记不静默）。
///
/// 语义：
/// - 仅 strict（对照被 400 证实端点严格校验）且 accepted 非空时可判定；
///   ignore（宽容端点）accepted 已作废清空 → None（无法判定不瞎修）。
/// - 判定按方言映射后的 wire 目标（[`effort_wire_target`]）——当前档
///   NotSent（off 族零注入）/ NotProbeable（私有键/钉档）→ None 不修正。
/// - 候选 = 7 档（除 off）中 wire 目标 ∈ accepted 的档；取**档距最近**
///   （EFFORT_TIERS 序下与当前档的 index 差），平距取更低档（保守方向）。
/// - 钉档被拒（所有档同发钉值 ∉ accepted）→ 候选集空 → None：钉档是
///   用户逃生舱，自动改它越权，诚实不修（UI 标 ? 提示）。
fn effort_auto_fix_target(
    model: &str,
    api_base: &str,
    extra_body: &serde_json::Value,
    current_tier: &str,
    accepted: &[String],
) -> Option<(String, String)> {
    use nemesis_providers::effort_translate::{EffortWireTarget, effort_wire_target};
    let trimmed = current_tier.trim();
    if trimmed.is_empty() || trimmed == "off" || accepted.is_empty() {
        return None;
    }
    // 当前档必须确实被拒（ReasoningEffort 目标 ∉ accepted）才动。
    let rejected_now = match effort_wire_target(model, api_base, trimmed, extra_body) {
        EffortWireTarget::ReasoningEffort(w) => !accepted.iter().any(|a| a == w),
        // off 族 / 私有键 / 钉档：探测数据不可判定，不动。
        _ => false,
    };
    if !rejected_now {
        return None;
    }
    let cur_idx = nemesis_types::capability::EFFORT_TIERS
        .iter()
        .position(|t| *t == trimmed)?;
    let mut best: Option<(usize, &'static str)> = None;
    for (i, tier) in nemesis_types::capability::EFFORT_TIERS
        .iter()
        .enumerate()
        .skip(1)
    // off 不参与（off = 不发键，不是「档位修正」目的地）
    {
        if let EffortWireTarget::ReasoningEffort(w) =
            effort_wire_target(model, api_base, tier, extra_body)
            && accepted.iter().any(|a| a == w)
        {
            let dist = i.abs_diff(cur_idx);
            // 严格小于 = 平距保留先出现的更低档（保守方向）。
            if best.is_none_or(|(d, _)| dist < d) {
                best = Some((dist, tier));
            }
        }
    }
    best.map(|(_, t)| (trimmed.to_string(), t.to_string()))
}

/// 自动修正落盘（raw RMW）：改写 `reasoning_effort` + 在 `effort_probe`
/// 记 `auto_fix` 显式注记（{from, to, at}）。条目按 [`entry_index_by_ref`]
/// 三层命中（BUG-20261221-043 同源收编），不动兄弟 extras（与
/// [`write_effort_probe`] 同族写法）。
///
/// **前提校验（BUG-20261110-053）**：`from` 来自探测开始时的条目快照，而
/// 探测（基准 + 7 并发，最长约 60s；启动 sweep 串行多条可达分钟级）期间
/// 用户可在 Dashboard/CLI 改档——落盘在探测之后，直接无条件覆盖会把
/// 用户刚改的新档抹掉（自动修正代劳 ≠ 越权覆盖用户意志）。因此闭包内
/// 校验磁盘**现值**（trim 后）仍等于 `from` 才动笔；不等 = 让位（返回
/// `Ok(false)`），条目零改动、注记不写。返回值 = 是否真正落盘修正
/// （调用方据此决定 receipt 是否带 auto_fix）。pub(crate)：回归测试在
/// handlers 兄弟子模块（内联测试被 check-inline-tests.sh 禁）。
pub(crate) fn apply_effort_autofix(
    home: &str,
    name: &str,
    from: &str,
    to: &str,
) -> Result<bool, String> {
    let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    super::config::update_raw_config(home, |cfg| {
        let list = cfg
            .get_mut("model_list")
            .and_then(|v| v.as_array_mut())
            .ok_or("config.json has no model_list")?;
        // BUG-20261221-043：同 write_effort_probe——单层匹配漏无别名条目。
        let idx =
            entry_index_by_ref(list, name).ok_or_else(|| format!("model '{name}' not found"))?;
        let entry = &mut list[idx];
        let current = entry
            .get("reasoning_effort")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if current != from {
            // 探测窗口内用户已改档（现值 ≠ 快照 from）：让位不覆盖。
            tracing::info!(
                "[Models] effort auto-fix skipped for {name}: config tier now '{current}' \
                 (probe snapshot was '{from}') — user change wins"
            );
            return Ok(false);
        }
        entry["reasoning_effort"] = serde_json::json!(to);
        // 注记挂 effort_probe 内（重探整体覆盖 record 时自然随旧记录消失
        // ——新探测后要么再修（新注记）要么当前档合法（注记不再需要））。
        // BUG-20261118-169：守卫必须验「是 object」——is_some() 对
        // false/字符串/数字恒真（Dashboard attr 编辑器与手改 config.json
        // 可把 effort_probe 写成任意 JSON），嵌套可变索引
        // entry["effort_probe"]["auto_fix"] 对非容器 panic
        // （serde_json index_or_insert），探测自动修正链整段炸栈。
        // 非 object = 跳过注记（附注语义，不挡修正本体）。
        if entry.get("effort_probe").is_some_and(|v| v.is_object()) {
            entry["effort_probe"]["auto_fix"] = serde_json::json!({
                "from": from, "to": to, "at": at,
            });
        }
        Ok(true)
    })
}

/// effort 标记 + 拒绝原因注记（拍板 §五：UI 永不重建方言映射——标记与
/// tooltip 原文都在后端按 effort_wire_target 映射好，前端只按下标取）。
/// 返回数组与 EFFORT_TIERS（7 档）平行：`("ok"|"bad"|"unknown", note)`。
///
/// - NotSent（off/零注入方言）→ ok（nothing sent = nothing to reject）
/// - NotProbeable（私有键方言 / extra_body 钉死任意值）→ unknown
/// - ReasoningEffort(wire)：accepted 命中 → ok；rejected 命中 →
///   bad + 端点原文（截 120 字符，tooltip 用）；都没命中 → unknown
///
/// 保鲜层③：effort_probe.stale=true → 判定记录整体作废（全 unknown），
/// 等重探写盘刷新。
fn effort_marks_and_notes(
    model: &str,
    api_base: &str,
    extra_body: &serde_json::Value,
    effort_probe: &serde_json::Value,
) -> Vec<(&'static str, String)> {
    use nemesis_providers::effort_translate::{EffortWireTarget, effort_wire_target};
    let stale = effort_probe
        .get("stale")
        .is_some_and(|v| v.as_bool() == Some(true));
    let accepted: Vec<&str> = if stale {
        Vec::new()
    } else {
        effort_probe
            .get("accepted")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
            .unwrap_or_default()
    };
    let rejected = if stale {
        None
    } else {
        effort_probe.get("rejected").and_then(|v| v.as_object())
    };
    nemesis_types::capability::EFFORT_TIERS
        .iter()
        .map(
            |tier| match effort_wire_target(model, api_base, tier, extra_body) {
                EffortWireTarget::NotSent => ("ok", String::new()),
                EffortWireTarget::NotProbeable => ("unknown", String::new()),
                EffortWireTarget::ReasoningEffort(wire) => {
                    if accepted.contains(&wire) {
                        ("ok", String::new())
                    } else if let Some(body) =
                        rejected.and_then(|r| r.get(wire)).and_then(|v| v.as_str())
                    {
                        ("bad", body.chars().take(120).collect())
                    } else {
                        ("unknown", String::new())
                    }
                }
            },
        )
        .collect()
}

/// 标记视图（list() 消费）：与 EFFORT_TIERS 平行的 ✓/✗/? 基座。
pub(crate) fn effort_marks_for_entry(
    model: &str,
    api_base: &str,
    extra_body: &serde_json::Value,
    effort_probe: &serde_json::Value,
) -> Vec<&'static str> {
    effort_marks_and_notes(model, api_base, extra_body, effort_probe)
        .into_iter()
        .map(|(mark, _)| mark)
        .collect()
}

/// 拒绝原因注记视图（list() 消费）：与 EFFORT_TIERS 平行的 tooltip
/// 原文（仅 bad 档非空）。
pub(crate) fn effort_notes_for_entry(
    model: &str,
    api_base: &str,
    extra_body: &serde_json::Value,
    effort_probe: &serde_json::Value,
) -> Vec<String> {
    effort_marks_and_notes(model, api_base, extra_body, effort_probe)
        .into_iter()
        .map(|(_, note)| note)
        .collect()
}

/// effort 探针保鲜层②：gateway 启动 sweep 的候选选取（拍板 §五——
/// 超龄重探，`agents.probe_effort_refresh_days` 默认 30，0=关）。判据：
/// 条目带强度档（reasoning_effort 非空非 off）且 [无 effort_probe |
/// stale=true | probed_at 超龄 | probed_at 缺失/解析失败]。images-openai
/// 条目不进候选（probe_effort_entry 会 unsupported skip，白跑）。
/// 读 config 失败 → 空表（启动 sweep 不该炸 gateway）。
pub fn effort_probe_stale_entries(home: &str) -> Vec<String> {
    let Ok(cfg) = super::config::load_config(home) else {
        return Vec::new();
    };
    let days = cfg.agents.probe_effort_refresh_days;
    if days == 0 {
        return Vec::new();
    }
    let max_age = chrono::Duration::days(i64::from(days));
    let raw_by_name = read_raw_model_entries(home).unwrap_or_default();
    let mut out = Vec::new();
    for m in &cfg.model_list {
        let Some(raw) = raw_by_name.get(&m.model_name) else {
            continue;
        };
        if raw.get("protocol").and_then(|v| v.as_str()) == Some("images-openai") {
            continue;
        }
        let effort = raw
            .get("reasoning_effort")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if effort.is_empty() || effort.eq_ignore_ascii_case("off") {
            continue;
        }
        let needs = match raw.get("effort_probe") {
            None => true,
            Some(p) => {
                if p.get("stale").and_then(|v| v.as_bool()) == Some(true) {
                    true
                } else {
                    match p
                        .get("probed_at")
                        .and_then(|v| v.as_str())
                        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    {
                        Some(t) => chrono::Utc::now().signed_duration_since(t) > max_age,
                        None => true, // 无时间戳/解析失败 = 补探
                    }
                }
            }
        };
        if needs {
            out.push(m.model_name.clone());
        }
    }
    out
}

/// 单模型思考强度档位探测执行体（probe 二期单一真相源）。三入口共用：
/// WSAPI `models.probe_effort`（模型页按钮手动重探）/ add·update_field
/// 保存面自动触发（`agents.probe_effort_on_save` 闸）/ CLI `model probe`
/// 手动重探。
///
/// 回执形态（对齐 `probe_model_entry` 四态词汇）：
/// `{name, status: ok|skipped|unsupported|fail, detail, lane?, probe?}`
/// ——ok = 已写盘（`probe` 带完整记录）；skipped/unsupported = 诚实不测；
/// fail = 基准请求失败（端点连普通 tiny 请求都服务不了，探测无意义）或
/// 对照未定。Err 仅调用方级失败（读 config 失败 / 条目不存在）。
pub async fn probe_effort_entry(home: &str, name: &str) -> Result<serde_json::Value, String> {
    // 条目必须真实存在（entry_index_by_ref 三层查找——传别名或模型串皆可
    // 命中；防 resolve 推断臂造出假条目探测）。命中后下传身份 =
    // entry_ref_identity（见下方注释），canonical_swap_params 精确层 +
    // 回显身份一致。
    let raw_cfg = super::config::read_raw_config(home)?;
    let list = raw_cfg
        .get("model_list")
        .and_then(|v| v.as_array())
        .ok_or_else(|| format!("model '{name}' not found"))?;
    let idx = entry_index_by_ref(list, name).ok_or_else(|| format!("model '{name}' not found"))?;
    // 下传身份 = entry_ref_identity（别名优先，无别名条目回退模型串）。
    let alias = entry_ref_identity(&list[idx]);
    let name: &str = alias.as_str();
    let proto = list[idx]
        .get("protocol")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if nemesis_types::capability::is_image_protocol(&proto) {
        return Ok(serde_json::json!({
            "name": name,
            "status": "unsupported",
            "detail": "图像生成条目不能对话探测（仅供 generate_image 工具消费）",
            "lane": "images-openai",
        }));
    }

    // 与 set_default 热切同源的解析 + lane 闸：只有 HttpCompat（openai
    // 兼容）lane 适用标准键探测——其余 lane 诚实 skip（§五诚实边界）。
    let swap = match ModelsHandler::canonical_swap_params(&raw_cfg, name) {
        Ok(s) => s,
        Err(e) => {
            return Ok(serde_json::json!({
                "name": name, "status": "fail", "kind": "config", "detail": e,
            }));
        }
    };
    let factory_cfg = nemesis_providers::factory::FactoryConfig {
        proxy: swap.proxy.clone(),
        llm_ref: swap.llm_ref.clone(),
        api_key: swap.api_key.clone(),
        api_base: swap.api_base.clone(),
        // workspace 与 set_default 热切同源透传（BUG-20261125-018）：CLI 型
        // lane 子进程 cwd 消费它，探测形态贴近真实使用形态（home/workspace
        // = gateway 冷启动口径）。
        workspace: Path::new(home)
            .join("workspace")
            .to_string_lossy()
            .to_string(),
        connect_mode: swap.connect_mode.clone(),
        protocol: swap.protocol.clone(),
        timeout_secs: swap.timeout_secs,
        stream_mode: swap.stream_mode.clone(),
        cache_breakpoints: swap.cache_breakpoints,
        extra_body: swap.extra_body.clone(),
        account_id: String::new(),
        headers: std::collections::HashMap::new(),
    };
    let (lane, provider) =
        match nemesis_providers::factory::resolve_provider_selection(&factory_cfg) {
            Ok(sel) => {
                let label = lane_label(sel.provider_type);
                if sel.provider_type != nemesis_providers::factory::ProviderType::HttpCompat {
                    return Ok(serde_json::json!({
                        "name": name, "status": "skipped", "lane": label,
                        "detail": format!(
                            "lane 不适用标准键探测（{}）——anthropic 预算映射依赖运行期 \
                             max_tokens、CLI 型 lane 无 HTTP 请求面，静态 tiny 探针测不准",
                            label
                        ),
                    }));
                }
                match nemesis_providers::factory::create_provider(&factory_cfg) {
                    Ok(p) => (label, p),
                    Err(e) => {
                        return Ok(serde_json::json!({
                            "name": name, "status": "fail", "kind": "config", "detail": e,
                        }));
                    }
                }
            }
            Err(e) => {
                return Ok(serde_json::json!({
                    "name": name, "status": "fail", "kind": "config", "detail": e,
                }));
            }
        };

    // 基准请求（无 effort 键）：端点连普通 tiny 请求都服务不了（鉴权/
    // 网络/形状问题）时整轮探测无意义——先建立基准面，之后每个 4xx 都
    // 可归因到档位值本身（请求形状已被基准排除）。
    let messages = vec![nemesis_providers::types::Message::text("user", "hi")];
    let base_options = nemesis_providers::types::ChatOptions {
        max_tokens: Some(1),
        ..Default::default()
    };
    let baseline = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        provider.chat(&messages, &[], &swap.model, &base_options),
    )
    .await;
    if !matches!(baseline, Ok(Ok(_))) {
        let detail = match baseline {
            Err(_) => "基准请求超时（30s）——端点无响应".to_string(),
            Ok(Err(e)) => format!("基准请求失败（探测无意义，先修端点连通性）: {e}"),
            Ok(Ok(_)) => unreachable!(),
        };
        tracing::warn!("[Models] effort probe baseline failed for {name}: {detail}");
        return Ok(serde_json::json!({
            "name": name, "status": "fail", "kind": "baseline", "lane": lane,
            "detail": detail,
        }));
    }

    // 7 个并发 tiny 请求（6 wire 值 + 对照假值）。max_tokens:1 钳死输出；
    // 原始 wire 值走 per_request_extra_body 上线（不经方言翻译）。
    // 单请求 30s 预算：拒绝（4xx）即时返回，接受但慢的推理端点给足
    // 余量——超时按单档未定处理（不污染其他档）。
    // 借用先行：async move 捕获的是引用值本身（Copy）——7 个 future 各持
    // 同一借用的拷贝，底层 Arc/Vec 不移动。
    let provider_ref = &provider;
    let messages_ref = &messages;
    let model_ref: &str = swap.model.as_str();
    let tier_futs: Vec<_> = EFFORT_PROBE_CANDIDATES
        .iter()
        .map(|wire| {
            let options = nemesis_providers::types::ChatOptions {
                max_tokens: Some(1),
                per_request_extra_body: Some(serde_json::json!({
                    "reasoning_effort": wire,
                })),
                ..Default::default()
            };
            async move {
                (
                    *wire,
                    fire_probe_request(provider_ref, messages_ref, model_ref, &options).await,
                )
            }
        })
        .collect();
    let control_options = nemesis_providers::types::ChatOptions {
        max_tokens: Some(1),
        per_request_extra_body: Some(serde_json::json!({
            "reasoning_effort": EFFORT_PROBE_CONTROL,
        })),
        ..Default::default()
    };
    let control_fut = async move {
        (
            "control" as &'static str,
            fire_probe_request(provider_ref, messages_ref, model_ref, &control_options).await,
        )
    };
    let (tier_outcomes, control_outcome) =
        tokio::join!(futures::future::join_all(tier_futs), control_fut);

    // 归类：control 单独拎出对照判定。
    let mut tier_results: Vec<(&'static str, EffortProbeVerdict)> = Vec::new();
    for (wire, outcome) in tier_outcomes {
        let verdict = match outcome {
            Ok(_) => EffortProbeVerdict::Accepted,
            Err(e) => classify_probe_error(&e),
        };
        tier_results.push((wire, verdict));
    }
    let control_verdict = match control_outcome.1 {
        Ok(_) => EffortProbeVerdict::Accepted,
        Err(e) => classify_probe_error(&e),
    };

    // 对照判别聚合（拍板 §五）——None = 对照未定，不写盘。
    let Some((record, summary)) = aggregate_effort_probe(&tier_results, &control_verdict) else {
        let detail = "对照请求传输类失败（网络/鉴权/限流），探测不可信——未写盘";
        tracing::warn!("[Models] effort probe inconclusive for {name}: {detail}");
        return Ok(serde_json::json!({
            "name": name, "status": "fail", "kind": "inconclusive", "lane": lane,
            "detail": detail,
        }));
    };

    write_effort_probe(home, name, &record)?;
    // C · 探测后自动修正（拍板 2026-11-09「千万不能让用户手动去填」）：
    // strict 判定下当前配置档位的 wire 目标被端点拒绝 → 自动改写为最近
    // 可接受档（平距取低，保守方向），注记 effort_probe.auto_fix 留痕。
    let control = record
        .get("control")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let accepted: Vec<String> = record
        .get("accepted")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    let current_effort = list[idx]
        .get("reasoning_effort")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let auto_fix = if control == "strict" {
        effort_auto_fix_target(
            &swap.model,
            &swap.api_base,
            &swap.extra_body,
            &current_effort,
            &accepted,
        )
    } else {
        None
    };
    let mut auto_fix_applied = false;
    if let Some((from, to)) = &auto_fix {
        auto_fix_applied = apply_effort_autofix(home, name, from, to)?;
        if auto_fix_applied {
            tracing::warn!(
                "[Models] effort auto-fix applied for {name}: {from} -> {to} (probe detected endpoint rejection)"
            );
        }
        // applied=false = 探测窗口内用户改档，让位（apply_effort_autofix
        // 内部已 info 留痕）——receipt 不带 auto_fix（前端不显示修正注记）。
    }
    tracing::info!(
        "[Models] effort probe written for {name}: control={}, accepted={:?}, rejected={}",
        record
            .get("control")
            .and_then(|v| v.as_str())
            .unwrap_or("?"),
        record.get("accepted").cloned().unwrap_or_default(),
        record
            .get("rejected")
            .and_then(|v| v.as_object())
            .map(|m| m.len())
            .unwrap_or(0)
    );
    let mut receipt = serde_json::json!({
        "name": name, "status": "ok", "lane": lane,
        "probe": record, "detail": summary,
    });
    if auto_fix_applied && let Some((from, to)) = &auto_fix {
        receipt["auto_fix"] = serde_json::json!({ "from": from, "to": to });
    }
    Ok(receipt)
}

/// 单次探测请求（30s 墙钟预算 + 错误字符串化——分类在调用方纯函数侧）。
async fn fire_probe_request(
    provider: &std::sync::Arc<dyn nemesis_providers::router::LLMProvider>,
    messages: &[nemesis_providers::types::Message],
    model: &str,
    options: &nemesis_providers::types::ChatOptions,
) -> Result<(), String> {
    match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        provider.chat(messages, &[], model, options),
    )
    .await
    {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("timeout (30s)".to_string()),
    }
}

/// 启动缺 key 主动提问的应答执行体（nemesisbot runtime 装配期调用，
/// pub 供跨 crate）：写 key 进 config 对应条目（raw RMW 保留兄弟 extras，
/// 与 add/set_default 同一事务口）→ [`ModelsHandler::apply_runtime_swap`]
/// 唯一 chokepoint 热切（展示三字段 / provider / fallback 链 / default_slot
/// / 主 loop / Forge）→ 项目 loop bridge 同步（set_default 同款）。
/// `state` 由调用方经 `crate::server::running_app_state()` 取得（web 未
/// 启动 = 调用方诚实降级，不进本函数）。
/// Err = 写盘或解析失败；config 已写成功但热切解析失败时同样 Err 上抛
/// ——与 set_default 口径一致，不静默吞。
pub fn runtime_fill_model_key(
    home: &str,
    name: &str,
    api_key: &str,
    state: std::sync::Arc<crate::api_handlers::AppState>,
) -> Result<(), String> {
    let final_cfg = super::config::update_raw_config(home, |cfg| {
        let list = cfg
            .get_mut("model_list")
            .and_then(|v| v.as_array_mut())
            .ok_or("config.json has no model_list")?;
        // BUG-20261221-043：单层 model_name 匹配漏无别名条目（提问下发的是
        // entry_ref_identity=模型串），写回改走 entry_index_by_ref 三层。
        let idx =
            entry_index_by_ref(list, name).ok_or_else(|| format!("model '{}' not found", name))?;
        let entry = &mut list[idx];
        entry["api_key"] = serde_json::Value::String(api_key.to_string());
        Ok(cfg.clone())
    })?;

    // system RequestContext（websocket_handler 构造先例同形）：本函数只在
    // gateway runtime 装配期被调用，无真实 WS 会话——身份是「系统装配」。
    let ctx = crate::ws_router::RequestContext {
        session_id: "system".to_string(),
        chat_id: "system".to_string(),
        workspace: state.workspace.clone(),
        home: state.home.clone(),
        state,
        auth_method: crate::session::AuthMethod::default(),
    };
    ModelsHandler::apply_runtime_swap(&final_cfg, name, &ctx)?;

    // 模型热切联动：项目 loop 经 bridge 用盘上 config 同步（set_default
    // 同款；未装配/解析失败 = no-op 诚实降级）。
    if let Some(bridge) = crate::handlers::projects::projects_bridge() {
        bridge.reload_provider_all();
    }
    Ok(())
}

/// 条目引用查找单一真相源（用户引用串 → model_list 条目下标）。
/// 层序与 [`ref_owner`]（resolver 同序归属判定）完全一致：
/// ① 精确 model_name（显示别名）→ ② 精确 model（模型串）→ ③ 别名软匹配
/// （条目 model 末段；ref 含斜杠时不降级——须②精确命中，破坏性/变更性
/// 命令不做「换个 vendor 前缀也认」的宽容）。多候选取首条（与
/// ref_owner / resolver 同为首命中语义）。非对象条目（手改坏 config）
/// `.get()` 恒 None → 不参与匹配（BUG-20261122-028 同款顺带加固）。
/// 此前 set_default/delete/copy/rename/test/probe_effort 各写各的
/// 「model_name 精确匹配」（窄于 resolver 口径——传模型串报 not found），
/// 收编到此单点；命中后下游一律用条目对外引用身份（[`entry_ref_identity`]：
/// 别名优先，无别名条目回退模型串）下传（热切/回显身份一致，避免
/// update_field 注释记载的「裸串 resolve 推断臂」分叉）；变更命令的
/// 归属判定也复用本函数按下标比对（见 [`entry_ref_identity`] doc）。
pub(crate) fn entry_index_by_ref(list: &[serde_json::Value], name: &str) -> Option<usize> {
    if let Some(i) = list
        .iter()
        .position(|m| m.get("model_name").and_then(|v| v.as_str()) == Some(name))
    {
        return Some(i);
    }
    if let Some(i) = list
        .iter()
        .position(|m| m.get("model").and_then(|v| v.as_str()) == Some(name))
    {
        return Some(i);
    }
    list.iter().position(|m| {
        m.get("model")
            .and_then(|v| v.as_str())
            .and_then(|s| s.split('/').next_back())
            .is_some_and(|bare| !bare.is_empty() && bare == name)
    })
}

/// 条目对外引用身份（**写回 / 热切 / 回显**用）：`model_name` 非空优先，
/// 否则回退 `model`——无别名条目（手改 config 的 legacy 形态，现代 add
/// 路径恒写别名）唯一可解析引用就是模型串本身（resolver tier ② 精确
/// 命中）；两者皆空返回空串（调用方守卫语义不受影响）。
/// **归属判定不走此值也不按名字**：delete 默认守卫 / rename is_owner /
/// update_field entry_is_default 三处一律**按下标比对**——引用串与目标
/// 各经 [`entry_index_by_ref`] 同源解析、比对解析出的下标（无别名条目
/// 的归属名都是 ""，按名比对会互相误认）。展示面（list/proxy_overview
/// 默认徽标）仍走 [`ref_owner`] 按名归属（typed 侧，既有行为）。
/// pub(crate)：webchat disable 回落（被删条目默认判定 + 剩余首条引用）
/// 复用同一身份语义——勿在 webchat.rs 分叉出第二套判定。
pub(crate) fn entry_ref_identity(entry: &serde_json::Value) -> String {
    let alias = entry
        .get("model_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !alias.is_empty() {
        return alias.to_string();
    }
    entry
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// 引用归属判定（隐患修复）：defaults.llm 等引用值指向哪个
/// 条目——与 resolve_model_config 的解析顺序同语义（启动 get_effective_llm
/// 真正走的就是那个顺序，勿在此分叉出第二套判定）：
/// ① 引用值精确命中某条目 model_name → 唯一指认该条目（复制体共享模型
///    串时不得越过精确名认领引用——此前「身份集三形态任一命中」的宽匹配
///    把默认指针偷给复制体、双行同标默认、假热切，实障根因）；
/// ② 无精确名命中 → 模型串软匹配，取首个命中（resolver 同为首
///    命中：运行时 resolve 出谁，谁就算数）；
/// ③ 仍无 → 别名（model 末段）软匹配首命中（CLI 设别名的遗留形态）；
/// ④ 全不命中 → None（引用是推断臂形态，不属任何条目）。
pub(crate) fn ref_owner(entries: &[(String, String)], ref_value: &str) -> Option<String> {
    if ref_value.is_empty() {
        return None;
    }
    if let Some((n, _)) = entries.iter().find(|(n, _)| n == ref_value) {
        return Some(n.clone());
    }
    if let Some((n, _)) = entries.iter().find(|(_, m)| m == ref_value) {
        return Some(n.clone());
    }
    entries
        .iter()
        .find(|(_, m)| {
            m.split('/')
                .next_back()
                .is_some_and(|a| !a.is_empty() && a == ref_value)
        })
        .map(|(n, _)| n.clone())
}

/// Read config.json as raw JSON and index `model_list[]` entries by
/// `model_name`. Returns None when the file is missing/unparseable (callers
/// treat extras as unset).
fn read_raw_model_entries(
    home: &str,
) -> Option<std::collections::HashMap<String, serde_json::Value>> {
    let raw = nemesis_utils::fsutil::read_config_string(config_path(home)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let arr = v.get("model_list")?.as_array()?;
    let mut map = std::collections::HashMap::new();
    for entry in arr {
        if let Some(name) = entry.get("model_name").and_then(|n| n.as_str()) {
            // 首条优先（BUG-20261204-029）：与 find_model_by_name 数组序
            // 对齐——同名条目时 typed 面取首条，raw extras 面此前末条覆盖，
            // 属性显示/probe 判定读到另一条目的键。
            map.entry(name.to_string()).or_insert_with(|| entry.clone());
        }
    }
    Some(map)
}

/// In-memory shape of the CLI's catalog cache (`{version, fetched_at,
/// entries: [{key, context_window,...}]}`) — only the fields `list` needs.
struct CatalogLite {
    entries: Vec<CatalogLiteEntry>,
}

struct CatalogLiteEntry {
    key: String,
    context_window: u64,
    max_output_tokens: Option<u64>,
    family: Option<String>,
}

fn read_catalog(home: &str) -> Option<CatalogLite> {
    // 与 catalog_info 同源：路径唯一依据 =
    // `nemesis_path::models_catalog_cache_path`（见 catalog_info 的注释）。
    let home_pb = std::path::PathBuf::from(home);
    let path = nemesis_path::models_catalog_cache_path(&home_pb);
    nemesis_path::migrate_legacy_models_catalog_cache(&home_pb);
    let raw = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let arr = v.get("entries")?.as_array()?;
    let mut entries = Vec::new();
    for e in arr {
        let Some(key) = e.get("key").and_then(|k| k.as_str()) else {
            continue;
        };
        entries.push(CatalogLiteEntry {
            key: key.to_string(),
            context_window: e
                .get("context_window")
                .and_then(|c| c.as_u64())
                .unwrap_or(0),
            max_output_tokens: e.get("max_output_tokens").and_then(|c| c.as_u64()),
            family: e
                .get("family")
                .and_then(|f| f.as_str())
                .map(|s| s.to_string()),
        });
    }
    Some(CatalogLite { entries })
}

// Tests for this handler live in a separate file per project discipline;
// declared HERE (not in handlers/mod.rs) so the private methods are reachable
// and the module compiles under every feature combo (models is ungated).
#[cfg(test)]
mod tests;

// (, quality-hardening goal 冲刺 web): pin the DISABLED
// typed-save helper's behavior (see its doc comment above).
#[cfg(test)]
mod s10b_tests;

// AGT 覆盖率批次：Default+命令表、proxy_overview 全身、
// update_field 的 proxy 非法前缀拒绝臂与默认判定的 model 串/别名命中臂。
// 结构性豁免见 agt_tests 文件头注。
#[cfg(test)]
mod agt_tests;

// 五项增强批：models.copy 深拷贝、models.rename 引用同步+
// 活跃默认热切、models.test 真实现（假端点 ok/timeout 臂 + images/配置失败
// 不触网臂）。
#[cfg(test)]
mod copy_rename_tests;

// 明文 key 一步迁移：models.migrate_keys（yaml/vault 双臂
// 端到端 + 原子性 + 断引用 + 幂等 + feature 裁剪形态诚实报错）。
#[cfg(test)]
mod migrate_keys_tests;

// 保存时轻校验 + 启动缺 key 应答执行体：probe_model_entry 四态
// （Err/skip/unsupported/死回环 connect fail）、add 回执 verify 不拒存、
// runtime_fill_model_key 写盘+热切+条目不存在回滚。
#[cfg(test)]
mod b39_probe_tests;

// effort 探针（probe 二期，2026-11-09）：判定纯函数（状态码分类/对照
// 判别/记录写盘 round-trip + 重探覆盖）+ 标记/注记渲染矩阵（方言 ceil/
// 私有键/stale/钉死）+ 启动 sweep 候选选取 + probe_effort_entry 回执形态
// （缺条目/图像/非 HttpCompat skip/基准失败）+ list 标记面。
#[cfg(test)]
mod effort_probe_tests;

// 供应商合规档案三键（国标批 4，2026-12-06）：add 三可选键落盘/缺省
// 零噪音 + update_field set/clear/非串拒绝/Supported 清单。compliance
// 门控（写入路径同闸；裁剪态整文件退出编译）。
#[cfg(all(test, feature = "compliance"))]
mod vendor_tests;
