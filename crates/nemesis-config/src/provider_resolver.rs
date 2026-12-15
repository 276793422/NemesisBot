//! Provider resolution: resolves model references to provider configurations.
//!
//! Translated from Go `module/config/provider_resolver.go`.
//!
//! This module provides:
//! - [`resolve_model_config`] - resolves a model reference to a full provider config
//! - [`get_model_by_name`] - finds a model by name with round-robin load balancing
//! - [`get_effective_llm`] - gets the effective LLM for the default agent
//! - [`infer_provider_from_model`] - infers provider from model name
//! - [`infer_default_model`] - gets default model for a provider
//! - [`get_default_api_base`] - gets default API base URL for a provider

use serde::{Deserialize, Serialize};

use crate::{Config, ConfigError, ModelConfig, Result};

// ============================================================================
// Resolution types
// ============================================================================

/// Model resolution result with primary and fallback models.
/// Mirrors Go `ModelResolution`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelResolution {
    pub primary: String,
    pub fallbacks: Vec<String>,
}

/// Resolved provider and model configuration.
/// Mirrors Go `ProviderResolution`.
/// SEC-002 Debug 脱敏（BUG-20261111-068 家族，BUG-20261118-171）：api_key
/// 明文 + proxy（可携带 userinfo 凭据）不得进 Debug/panic/错误上下文日志
/// ——providers 侧孪生 [`crate::ProviderSelection`](nemesis-providers 侧
/// factory.rs) 已走 impl_redacted_debug，本侧是 config 域同族漏网（结构
/// 2026-05 即存在，早于 BUG-20261111-068 的 40 结构排查与 providers 侧
/// 2026-11-15 补漏清扫）。手写 Debug 与 crate 根 proxy_file /
/// proxy_keys_file 先例同形；诊断信息以 config.json / Dashboard 回显为准。
#[derive(Clone, Serialize, Deserialize)]
pub struct ProviderResolution {
    pub provider_name: String,
    pub model_name: String,
    pub api_key: String,
    pub api_base: String,
    pub proxy: String,
    pub auth_method: String,
    pub connect_mode: String,
    /// 显式协议类型（模型条目 protocol 字段，trim+lowercase 归一）。
    /// 空 = 未指定，factory 按前缀推断；非空时 factory 钉死 wire 协议
    /// （anthropic/openai/responses，显式 > 推断）。
    pub protocol: String,
    pub workspace: String,
    pub enabled: bool,
    /// (half): reasoning-effort tier from the model entry ("" = unset).
    #[serde(default)]
    pub reasoning_effort: String,
    /// Per-model 单请求超时秒数（P3A 超时对齐）：模型条目 extra 的
    /// `timeout_secs`（别名 `timeout`）。0 = 未设置 → factory 落 lane 默认
    /// 600s（修复 anthropic/codex/http-compat lane 曾各写死 120s、与
    /// 超时阶梯「provider 单请求 600s」口径不一致：评审 LLM 连续精确 120s
    /// 超时的根因）。
    #[serde(default)]
    pub timeout_secs: u64,
    /// per-model 流式开关（stream 键）：模型条目 extra 的 `stream`。
    /// 值集归一："yes" / "no" / ""（auto）。factory 透传到各 HTTP lane 构造期
    /// 消费（codex auto=流式；anthropic/openai auto=非流式；yes/no 强制）。
    #[serde(default)]
    pub stream_mode: String,
    /// per-model 缓存断点显式化：模型条目 extra
    /// 的 `cache_breakpoints`。仅 anthropic lane 消费——开启后在 system 尾 +
    /// tools 尾注入 `cache_control:{type:"ephemeral"}`（Anthropic 手动缓存
    /// 语义：断点必须显式放置，无断点 = 零缓存）。缺省 false = 请求体字节
    /// 与现网完全一致（回归锁钉死）。其他 lane 忽略 + 构造期一次 WARN。
    #[serde(default)]
    pub cache_breakpoints: bool,
    /// per-model 请求体逃生舱（2026-11-09 extra_body 键，U1 强度翻译配套）：
    /// 模型条目 extra 的 `extra_body`（对象）。仅 HttpCompat lane 消费——
    /// 构造请求体末段浅合并（显式键 > effort 自动翻译）。缺省 Null = 零
    /// 合并。其他 lane 忽略 + 构造期一次 WARN。
    #[serde(default)]
    pub extra_body: serde_json::Value,
}

// SEC-002 Debug 脱敏（BUG-20261118-171）：plain 先、secret 后（与
// impl_redacted_debug! 宏输出顺序一致）；api_key / proxy 输出
// `<empty>/<redacted>`，其余字段原样保留诊断价值。
impl std::fmt::Debug for ProviderResolution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderResolution")
            .field("provider_name", &self.provider_name)
            .field("model_name", &self.model_name)
            .field("api_base", &self.api_base)
            .field("auth_method", &self.auth_method)
            .field("connect_mode", &self.connect_mode)
            .field("protocol", &self.protocol)
            .field("workspace", &self.workspace)
            .field("enabled", &self.enabled)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("timeout_secs", &self.timeout_secs)
            .field("stream_mode", &self.stream_mode)
            .field("cache_breakpoints", &self.cache_breakpoints)
            .field("extra_body", &self.extra_body)
            .field("api_key", &crate::debug_secret_value(&self.api_key))
            .field("proxy", &crate::debug_secret_value(&self.proxy))
            .finish()
    }
}

impl Default for ProviderResolution {
    fn default() -> Self {
        Self {
            provider_name: String::new(),
            model_name: String::new(),
            reasoning_effort: String::new(),
            timeout_secs: 0,
            stream_mode: String::new(),
            cache_breakpoints: false,
            extra_body: serde_json::Value::Null,
            api_key: String::new(),
            api_base: String::new(),
            proxy: String::new(),
            auth_method: String::new(),
            connect_mode: String::new(),
            protocol: String::new(),
            workspace: String::new(),
            enabled: true,
        }
    }
}

// ============================================================================
// Core resolution functions
// ============================================================================

/// 模型引用相等谓词——查找族（`resolve_model_config` / `find_model_by_name`
/// / `get_model_by_name` / `Config::get_model_by_model_name`）的**单一匹配
/// 真相源**。`ci=false` 精确（既有语义；两个仅大小写不同的条目是合法配置
/// 形态，精确层先行保住区分能力）；`ci=true` 大小写不敏感兜底（ASCII 范围
/// ——模型别名是 ASCII 标识符域）。
///
/// 各消费站点的匹配层序恒为：**精确 model_name → 精确 model 字段 → CI
/// model_name → CI model 字段 → bare-suffix → bare-suffix CI**（每层全空
/// 才进下层；同层内按列表序）。家族口径史：'/' 门控分裂曾致无前缀条目漏
/// 匹配落裸推断（gpt-5.6-sol 风暴假超时的第二层）；CI 兜底层 =
/// BUG-20261117-077；bare-suffix 兜底层 = BUG-20261119-207（此前
/// `nemesis_types::capability::find_model_entry`——tier/vision/timeout
/// 九键族——有 bare 回落而装配族没有，同一 ref「tier 命中条目、装配面落
/// 裸推断」的家族口径第三形态残余）。改层序或改谓词必须四处站点同步。
///
/// CI 兜底的动机（BUG-20261117-077）：模型引用是用户手打别名
/// （`/model Zhipu/GLM-4.7`、config 手改 `agents.defaults.llm`、`run
/// --model`），大小写变体此前绕过已配 key/base 的条目直接落
/// `infer_provider_from_model` 裸推断——而推断内部恰恰 `to_lowercase()`
/// （同函数族内精确区分大小写、推断不区分，本身就是口径分裂），落点
/// 「默认 base + 无 key」= 风暴同款失败形态。命中条目后 canonical 字段
/// 随 resolution 下传，router / cache_warmer 等下游精确比对不受影响。
pub(crate) fn model_ref_eq(candidate: &str, model_ref: &str, ci: bool) -> bool {
    if ci {
        candidate.eq_ignore_ascii_case(model_ref)
    } else {
        candidate == model_ref
    }
}

/// bare-suffix 相等谓词——查找族 bare 兜底层的单一匹配真相源：条目 `model`
/// 字段尾段（`rsplit('/')` 最后一段，无 `/` 即全值）与 model_ref 尾段全等
/// /CI 全等。与 `nemesis_types::capability::find_model_entry` 的 bare-suffix
/// 层同语义同层位（CI 层之后、bare-CI 收尾）。
pub(crate) fn model_ref_bare_eq(candidate_model: &str, model_ref: &str, ci: bool) -> bool {
    let cand_bare = candidate_model
        .rsplit('/')
        .next()
        .unwrap_or(candidate_model);
    let ref_bare = model_ref.rsplit('/').next().unwrap_or(model_ref);
    if ci {
        cand_bare.eq_ignore_ascii_case(ref_bare)
    } else {
        cand_bare == ref_bare
    }
}

/// Resolve a model reference from the config's model list.
///
/// `model_ref` can be either a `model_name` or a `vendor/model` string.
/// Returns `ProviderResolution` with all configuration needed for API calls.
///
/// Mirrors Go `ResolveModelConfig`.
pub fn resolve_model_config(cfg: &Config, model_ref: &str) -> Result<ProviderResolution> {
    let model_ref = model_ref.trim();
    if model_ref.is_empty() {
        return Err(ConfigError::Validation("model reference is empty".into()));
    }

    // 匹配层序见 [`model_ref_eq`] doc。精确层说明：先按 model_name 精确，
    // 再按条目 `model` 字段精确（无 '/' 门控——根修：旧实现只在该 ref 含
    // '/' 时才比对 model 字段，无前缀条目（model: "gpt-5.6-sol"）+ 同名
    // ref 会**错过**直接落 inference fallback（gpt→openai→api.openai.com
    // 默认 base + 空 key → SYN 黑洞 21s 假超时，gpt-5.6-sol 风暴排查破案
    // 的第二层）。精确命中条目就该命中——与 find_model_by_name /
    // get_model_by_name 的无门控语义对齐（三函数同族，此前一个有门控
    // 两个没有，本身就是口径分裂）。
    for ci in [false, true] {
        for mc in &cfg.model_list {
            if model_ref_eq(&mc.model_name, model_ref, ci) {
                return resolve_from_model_config(mc);
            }
        }

        for mc in &cfg.model_list {
            if model_ref_eq(&mc.model, model_ref, ci) {
                return resolve_from_model_config(mc);
            }
        }
    }

    // bare-suffix 兜底层（BUG-20261119-207）：ref 尾段 == 条目 model 尾段，
    // 层序 CI 之后（与 nemesis_types::capability::find_model_entry 同语义
    // 同层位）。修复前 types 侧（tier/timeout 九键族）认 bare、装配族不认
    // ——同一 bare 短名 ref「tier 命中条目、装配面落裸推断」（默认 base +
    // 空 key = 风暴同款失败形态，crate 内 resolve_active_timeout_secs 与
    // 本函数对同一 ref 判定分裂）。
    for ci in [false, true] {
        for mc in &cfg.model_list {
            if model_ref_bare_eq(&mc.model, model_ref, ci) {
                return resolve_from_model_config(mc);
            }
        }
    }

    // Not found, try to infer provider from model name. 这是**推断**不是
    // 解析：默认 base + 无 key 的组合几乎必然连不上真实服务（21s 假超时 /
    // 401），loud warn 把「条目名字形态不匹配」这个真根因顶到日志面上，
    // 不再静默。修复方向：条目 model_name/model/model_ref 三者形态对齐。
    let inferred = infer_provider_from_model(model_ref);
    if !inferred.is_empty() {
        tracing::warn!(
            model_ref = %model_ref,
            inferred_provider = %inferred,
            "model not found in model_list by model_name or model field — \
             falling back to inferred provider with DEFAULT api_base and NO api_key \
             (likely misconfigured entry name; check model_name/model/model_ref forms)"
        );
        return Ok(ProviderResolution {
            provider_name: inferred.clone(),
            model_name: model_ref.to_string(),
            api_base: get_default_api_base(&inferred),
            enabled: true,
            ..Default::default()
        });
    }

    Err(ConfigError::Validation(format!(
        "model {:?} not found in model_list",
        model_ref
    )))
}

/// Convert a ModelConfig to ProviderResolution.
/// Mirrors Go `resolveFromModelConfig`.
/// resolve an api_key VALUE that may be a credential REFERENCE.
/// Three layers, checked in order (structural — the prefixes are disjoint):
/// 1. `env:VAR_NAME` — resolved from the process environment at read time.
/// 2. `yaml:<alias>` — resolved from `workspace/config/credentials.yaml`
///    (completion; see `credentials` module).
/// 3. Literal value — passes through unchanged (full backward compatibility).
///    References are resolved per-operation with NO caching: changing the env var
///    or credentials.yaml takes effect on the next resolve. A reference that
///    does not resolve
///    fails LOUD with the variable/alias name and remedy — never silently
///    degrades to an empty key (which would surface later as a confusing 401).
pub(crate) fn resolve_api_key_value(raw: &str, model_for_error: &str) -> Result<String> {
    if let Some(var) = raw.strip_prefix("env:") {
        if var.is_empty() {
            return Err(ConfigError::Validation(format!(
                "model '{}': api_key uses an empty env: reference — name a variable (e.g. \"env:MY_PROVIDER_KEY\") or use a literal key in config.json",
                model_for_error
            )));
        }
        return match std::env::var(var) {
            Ok(v) if !v.is_empty() => Ok(v),
            Ok(_) => Err(ConfigError::Validation(format!(
                "model '{}': environment variable '{}' for api_key is set but empty — set it to the key, or use a literal key in config.json",
                model_for_error, var
            ))),
            Err(_) => Err(ConfigError::Validation(format!(
                "model '{}': environment variable '{}' for api_key is not set — set the env var, or use a literal key in config.json",
                model_for_error, var
            ))),
        };
    }
    if let Some(alias) = raw.strip_prefix("yaml:") {
        return crate::credentials::resolve_yaml_reference(alias, model_for_error);
    }
    // vault（计划）：`vault:<alias>` 是链上第四层显式
    // 前缀，位于 yaml 之后；解析器由 nemesisbot 启动时注入（依赖环约束，
    // 见 vault_ref 模块文档）。非 vault 引用返回 None，直落字面量分支。
    if let Some(resolved) = crate::vault_ref::resolve_vault_reference(raw) {
        // Zeroizing 在此边界解包复制：副本去向是 ProviderResolution.api_key
        // （String，形态②活窗口挂账）+ 本临时值 drop 即擦；副本释放时点由
        // secure-alloc 全局分配器兜底擦零（nemesisbot 侧）。
        return resolved
            .map(|secret| secret.as_str().to_string())
            .map_err(|msg| {
                ConfigError::Validation(format!("model '{}': {}", model_for_error, msg))
            });
    }
    // （同计划）：明文明文 key 仍兼容，但每进程 loud warn 一次，提示
    // 迁移到加密 vault（迁移期不强制——明文继续工作，只是不再无声）。
    static PLAINTEXT_KEY_WARN: std::sync::Once = std::sync::Once::new();
    PLAINTEXT_KEY_WARN.call_once(|| {
        tracing::warn!(
            "model '{}': api_key 为明文存储在 config.json——建议运行 `nemesisbot vault migrate` \
             迁移到加密 vault（AES-256-GCM，DPAPI/Argon2id）；明文在迁移期继续工作",
            model_for_error
        );
    });
    Ok(raw.to_string())
}

/// Per-model 请求超时秒数提取（P3A 超时对齐）：读模型条目 extra（flatten
/// 未类型化键）的 `timeout_secs`，兼容别名 `timeout`。0/缺省/非正整数 =
/// 未设置（factory 落 lane 默认 600s）。非 u64 值（字符串/负数/浮点）诚实
/// 忽略按未设置处理——配置层不做静默钳位。
fn extract_timeout_secs(extra: &std::collections::BTreeMap<String, serde_json::Value>) -> u64 {
    for key in ["timeout_secs", "timeout"] {
        if let Some(n) = extra.get(key).and_then(|v| v.as_u64()) {
            return n;
        }
    }
    0
}

/// 活跃模型条目的 per-model 请求超时秒数（agent recovery 外层包裹超时的
/// 跟随消费，BUG-20261108-030）：条目查找与
/// `nemesis_types::capability::resolve_active_tier` 同口径
/// （[`nemesis_types::capability::find_model_entry`]：`model_name`/`model`
/// 精确 → bare-suffix 回落）；键解析与 [`extract_timeout_secs`] 同源
/// （`timeout_secs` 优先、别名 `timeout`，0/缺省/非 u64 = 0）。找不到条目
/// = 0（caller 落 lane 默认）。纯函数无 IO。
pub fn resolve_active_timeout_secs(cfg: &serde_json::Value, active_alias: &str) -> u64 {
    let Some(entry) = nemesis_types::capability::find_model_entry(cfg, active_alias) else {
        return 0;
    };
    for key in ["timeout_secs", "timeout"] {
        if let Some(n) = entry.get(key).and_then(|v| v.as_u64()) {
            return n;
        }
    }
    0
}

/// per-model 流式开关提取（stream 键）：读模型条目 extra 的
/// `stream`。值集归一到 "yes" / "no" / ""（auto）：
/// - 布尔 `true` / 字符串 "yes"/"true"（大小写不敏感）→ "yes"；
/// - 布尔 `false` / 字符串 "no"/"false" → "no"；
/// - 缺省 / 其他值 → ""（auto，lane 默认形态）。未知值诚实忽略落 auto
///   （与 timeout 的「非 u64 忽略」同策略——配置层不做静默纠偏）。
fn extract_stream_mode(extra: &std::collections::BTreeMap<String, serde_json::Value>) -> String {
    extra
        .get("stream")
        .and_then(normalize_stream_value)
        .unwrap_or_default()
}

/// `stream` 值归一统一定义：`Some("yes"/"no")` = 合法值；`None` = 非法
/// （调用方决定处置——配置解析层诚实忽略落 auto，CLI 显式 flag loud 报错）。
pub fn normalize_stream_value(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::Bool(true) => Some("yes".to_string()),
        serde_json::Value::Bool(false) => Some("no".to_string()),
        serde_json::Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "yes" | "true" => Some("yes".to_string()),
            "no" | "false" => Some("no".to_string()),
            _ => None,
        },
        _ => None,
    }
}

/// per-model 缓存断点提取：读模型条目 extra 的 `cache_breakpoints`。
/// 三态（B1，2026-12-13）：显式布尔 `true` / 字符串 "yes"/"true" →
/// Some(true)；显式布尔 `false` / "no"/"false" → Some(false)；**缺省/其他
/// 值 → None = 未设置**，由调用方按端点推断（官方 Anthropic 端点默认开，
/// 中转站等默认关——B1 拍板）。真值语义对齐 stream 键（大小写不敏感）。
fn extract_cache_breakpoints(
    extra: &std::collections::BTreeMap<String, serde_json::Value>,
) -> Option<bool> {
    match extra
        .get("cache_breakpoints")
        .and_then(normalize_stream_value)
    {
        Some(s) if s == "yes" => Some(true),
        Some(s) if s == "no" => Some(false),
        _ => None,
    }
}

/// B1 端点推断：该 api_base 是否指向 Anthropic 官方端点。空串（= lane
/// 默认 base，官方）或 host 恰为 `api.anthropic.com` → true；其他（中转
/// 站 / 自建代理 / 各家兼容网关）→ false（默认不开断点，请求体零字节
/// 变化）。host 比较：剥 scheme、剥路径/查询、剥端口（端口不同 = 不同
/// 服务，不构成官方端点）、大小写不敏感。
pub(crate) fn is_official_anthropic_base(api_base: &str) -> bool {
    let trimmed = api_base.trim();
    if trimmed.is_empty() {
        return true;
    }
    let host_part = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let host_no_path = host_part.split(['/', '?', '#']).next().unwrap_or("");
    // 带端口：只有官方标准端口（443/80）按剥端口命中；其他端口 = 不同
    // 服务，不构成官方端点（无端口时回落**本段**剥路径结果，不回落
    // host_part——否则带路径形态整体判非官方）。
    match host_no_path.rsplit_once(':') {
        Some((h, port)) if port == "443" || port == "80" => {
            h.eq_ignore_ascii_case("api.anthropic.com")
        }
        Some(_) => false,
        None => host_no_path.eq_ignore_ascii_case("api.anthropic.com"),
    }
}

/// per-model 请求体逃生舱提取（2026-11-09 extra_body 键，U1 强度翻译配套）：
/// 读模型条目 extra 的 `extra_body`。对象 → 原样克隆（HttpCompat lane 构造
/// 请求体末段浅合并）；缺省/非对象形态（字符串/数组等）诚实忽略按无
/// （Null）——配置层不做静默纠偏。
fn extract_extra_body(
    extra: &std::collections::BTreeMap<String, serde_json::Value>,
) -> serde_json::Value {
    match extra.get("extra_body") {
        Some(v) if v.is_object() => v.clone(),
        _ => serde_json::Value::Null,
    }
}

fn resolve_from_model_config(mc: &ModelConfig) -> Result<ProviderResolution> {
    let (provider_name, model_name) = if mc.model.contains('/') {
        let mut parts = mc.model.splitn(2, '/');
        let provider = parts.next().unwrap_or("").to_lowercase();
        let model = parts.next().unwrap_or("").to_string();
        (provider, model)
    } else {
        let provider = infer_provider_from_model(&mc.model);
        (provider, mc.model.clone())
    };

    let api_base = if mc.api_base.is_empty() {
        get_default_api_base(&provider_name)
    } else {
        mc.api_base.clone()
    };

    Ok(ProviderResolution {
        provider_name,
        model_name,
        api_key: resolve_api_key_value(&mc.api_key, &mc.model)?,
        api_base: api_base.clone(),
        proxy: mc.proxy.clone(),
        auth_method: mc.auth_method.clone(),
        connect_mode: mc.connect_mode.clone(),
        // 显式协议归一（trim + lowercase），空串保持空串 = 自动推断。
        protocol: mc.protocol.trim().to_lowercase(),
        workspace: mc.workspace.clone(),
        enabled: true,
        reasoning_effort: mc.reasoning_effort.clone(),
        timeout_secs: extract_timeout_secs(&mc.extra),
        stream_mode: extract_stream_mode(&mc.extra),
        // B1（2026-12-13）：显式键三态优先；缺省按端点推断——官方
        // Anthropic 端点默认开（该 lane 消费手动断点，前置稳定块 + 历史
        // 前缀可滚动命中），中转站等默认关（请求体与现网零字节差异）。
        cache_breakpoints: extract_cache_breakpoints(&mc.extra)
            .unwrap_or_else(|| is_official_anthropic_base(&api_base)),
        extra_body: extract_extra_body(&mc.extra),
    })
}

/// Find a model configuration by name or model field (returns reference).
/// For round-robin load balancing, use `get_model_by_name` instead.
pub fn find_model_by_name<'a>(cfg: &'a Config, model_ref: &str) -> Result<&'a ModelConfig> {
    // 层序与 [`model_ref_eq`] doc 恒等：精确 model_name → 精确 model 字段 →
    // CI model_name → CI model 字段 → bare-suffix → bare-CI（bare 层 =
    // BUG-20261119-207）。
    for ci in [false, true] {
        // Search by model_name
        for mc in &cfg.model_list {
            if model_ref_eq(&mc.model_name, model_ref, ci) {
                return Ok(mc);
            }
        }

        // Search by model field
        for mc in &cfg.model_list {
            if model_ref_eq(&mc.model, model_ref, ci) {
                return Ok(mc);
            }
        }
    }

    // bare-suffix 兜底层（BUG-20261119-207）：同 [`resolve_model_config`]。
    for ci in [false, true] {
        for mc in &cfg.model_list {
            if model_ref_bare_eq(&mc.model, model_ref, ci) {
                return Ok(mc);
            }
        }
    }

    Err(ConfigError::Validation(format!(
        "model {:?} not found in model_list",
        model_ref
    )))
}

/// 声明式模型角色守卫④：装配点专用——校验「即将坐上
/// 默认对话模型槽的条目」role 是对话形态。utility/classifier 条目对话形态
/// 但不该坐主槽（杂务消费走 agents.small_model），手改 config 是到达该
/// 状态的唯一路径（CLI/WSAPI 写入侧守卫①②已拦），所以这里 loud 报错并
/// 交由调用方走既有的 warn+NullProvider 降级臂（不硬崩——双击直启优先，
/// Dashboard 配好后热切恢复）。**不要**把它塞进 `resolve_model_config`：
/// 那条路径合法解析 utility 条目（small_model lane 消费）。
pub fn ensure_conversation_role(cfg: &Config, model_ref: &str) -> std::result::Result<(), String> {
    match find_model_by_name(cfg, model_ref) {
        Ok(mc) if nemesis_types::capability::is_conversation_role(&mc.role) => Ok(()),
        Ok(mc) => Err(format!(
            "model '{}' declares role '{}' — not allowed in the default conversation \
             slot (utility/classifier entries are consumed via agents.small_model)",
            model_ref, mc.role
        )),
        Err(_) => Ok(()), // 未命中条目：resolution 失败由调用方既有降级处理，不在此重复报错
    }
}

/// Get the effective LLM reference for the default agent.
///
/// After migration, only the LLM field is used (old Provider/Model fields are removed).
/// Mirrors Go `GetEffectiveLLM`.
pub fn get_effective_llm(cfg: Option<&Config>) -> String {
    match cfg {
        Some(c) if !c.agents.defaults.llm.is_empty() => c.agents.defaults.llm.clone(),
        _ => "zhipu/glm-4.7-flash".to_string(),
    }
}

/// Infer the provider name from a model string.
///
/// Examines the model name for known keywords (e.g., "claude" -> "anthropic").
/// Mirrors Go `inferProviderFromModel`.
pub fn infer_provider_from_model(model: &str) -> String {
    let m = model.to_lowercase();
    if m.contains("claude") {
        return "anthropic".to_string();
    }
    if m.contains("gpt") {
        return "openai".to_string();
    }
    if m.contains("gemini") {
        return "gemini".to_string();
    }
    if m.contains("glm") || m.contains("zhipu") {
        return "zhipu".to_string();
    }
    if m.contains("groq") {
        return "groq".to_string();
    }
    if m.contains("llama") {
        return "ollama".to_string();
    }
    if m.contains("moonshot") || m.contains("kimi") {
        return "moonshot".to_string();
    }
    if m.contains("nvidia") {
        return "nvidia".to_string();
    }
    if m.contains("deepseek") {
        return "deepseek".to_string();
    }
    if m.contains("mistral") || m.contains("mixtral") || m.contains("codestral") {
        return "mistral".to_string();
    }
    if m.contains("command") || m.contains("cohere") {
        return "cohere".to_string();
    }
    if m.contains("sonar") || m.contains("perplexity") {
        return "perplexity".to_string();
    }
    String::new()
}

// ============================================================================
// Provider preset table
// ============================================================================

/// 一个内置 provider 家族预设。
///
/// 统一定义：`get_default_api_base` / `infer_default_model` / CLI
/// `model add --provider` / Dashboard 家族分组全部查这张表（前端镜像
/// `web/src/utils/providerFamilies.ts`，只镜像 id/aliases/display_name 三字段）。
pub struct ProviderPreset {
    /// 规范家族 id（`vendor/` 前缀与 `--provider` 取值）。
    pub id: &'static str,
    /// 等价拼写（查表兼容旧入口名；全表内不得与任何 id/alias 冲突）。
    pub aliases: &'static [&'static str],
    /// 默认 API base（各家公开文档的 OpenAI 兼容端点；本地推理服务器为
    /// 本机默认端口）。
    pub api_base: &'static str,
    /// wire 协议：`anthropic` | `openai` | `responses`（与
    /// `nemesis_types::capability::normalize_model_protocol` 值域一致）。
    pub protocol: &'static str,
    /// 只给 `--provider` 不给 `--model` 时自动采用的默认型号。
    /// 空串 = 该家族无公开固定默认型号（须显式 `--model`）。
    pub default_model: &'static str,
    /// 展示名（Dashboard 分组头）。
    pub display_name: &'static str,
}

/// 内置 provider 家族预设表（70 家）。
///
/// 数据来源：各家公开文档的 OpenAI 兼容端点 + 内置 LiteLLM 价目表的
/// provider 维度交叉核对。表数据完整性（URL/协议枚举/别名唯一/默认型号）
/// 由 `provider_resolver/tests.rs` 的预设完整性测试钉住；错一家修一家，
/// 不影响查表结构。
///
/// 分区顺序：前沿实验室 → 中国厂商 → 国际厂商 → 聚合/GPU 云 → 本地推理
/// 服务器 → 特例（历史遗留入口）。
pub static PROVIDER_PRESETS: &[ProviderPreset] = &[
    // 前沿实验室 ----
    ProviderPreset {
        id: "openai",
        aliases: &["gpt"],
        api_base: "https://api.openai.com/v1",
        protocol: "openai",
        default_model: "gpt-4o",
        display_name: "OpenAI",
    },
    ProviderPreset {
        id: "anthropic",
        aliases: &["claude"],
        api_base: "https://api.anthropic.com/v1",
        protocol: "anthropic",
        default_model: "claude-sonnet-4-20250514",
        display_name: "Anthropic",
    },
    ProviderPreset {
        id: "gemini",
        aliases: &["google"],
        api_base: "https://generativelanguage.googleapis.com/v1beta",
        protocol: "openai",
        default_model: "gemini-2.0-flash-exp",
        display_name: "Google Gemini",
    },
    ProviderPreset {
        id: "xai",
        aliases: &["grok"],
        api_base: "https://api.x.ai/v1",
        protocol: "openai",
        default_model: "grok-3",
        display_name: "xAI",
    },
    // 中国厂商 ----
    ProviderPreset {
        id: "zhipu",
        aliases: &["glm", "bigmodel"],
        api_base: "https://open.bigmodel.cn/api/paas/v4",
        protocol: "openai",
        default_model: "glm-4.7-flash",
        display_name: "智谱 AI",
    },
    ProviderPreset {
        id: "zai",
        aliases: &[],
        api_base: "https://api.z.ai/api/paas/v4",
        protocol: "openai",
        default_model: "glm-4.6",
        display_name: "Z.ai（智谱国际）",
    },
    ProviderPreset {
        id: "deepseek",
        aliases: &[],
        api_base: "https://api.deepseek.com/v1",
        protocol: "openai",
        default_model: "deepseek-chat",
        display_name: "DeepSeek",
    },
    ProviderPreset {
        id: "moonshot",
        aliases: &["kimi"],
        api_base: "https://api.moonshot.cn/v1",
        protocol: "openai",
        default_model: "moonshot-v1-8k",
        display_name: "Moonshot AI（月之暗面）",
    },
    ProviderPreset {
        id: "dashscope",
        aliases: &["qwen", "bailian"],
        api_base: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        protocol: "openai",
        default_model: "qwen-max",
        display_name: "阿里云百炼（通义千问）",
    },
    ProviderPreset {
        id: "doubao",
        aliases: &["ark", "volcengine"],
        api_base: "https://ark.cn-beijing.volces.com/api/v3",
        protocol: "openai",
        default_model: "doubao-seed-1-6-flash-250615",
        display_name: "火山方舟（豆包）",
    },
    ProviderPreset {
        id: "hunyuan",
        aliases: &["tencent"],
        api_base: "https://api.hunyuan.cloud.tencent.com/v1",
        protocol: "openai",
        default_model: "hunyuan-turbos-latest",
        display_name: "腾讯混元",
    },
    ProviderPreset {
        id: "minimax",
        aliases: &["minimaxi"],
        api_base: "https://api.minimaxi.com/v1",
        protocol: "openai",
        default_model: "MiniMax-Text-01",
        display_name: "MiniMax",
    },
    ProviderPreset {
        id: "baichuan",
        aliases: &[],
        api_base: "https://api.baichuan-ai.com/v1",
        protocol: "openai",
        default_model: "Baichuan4-Air",
        display_name: "百川智能",
    },
    ProviderPreset {
        id: "stepfun",
        aliases: &[],
        api_base: "https://api.stepfun.com/v1",
        protocol: "openai",
        default_model: "step-2-16k",
        display_name: "阶跃星辰",
    },
    ProviderPreset {
        id: "yi",
        aliases: &["01ai", "lingyi"],
        api_base: "https://api.lingyiwanwu.com/v1",
        protocol: "openai",
        default_model: "yi-large",
        display_name: "零一万物（01.AI）",
    },
    ProviderPreset {
        id: "siliconflow",
        aliases: &["silicon"],
        api_base: "https://api.siliconflow.cn/v1",
        protocol: "openai",
        default_model: "deepseek-ai/DeepSeek-V3",
        display_name: "硅基流动",
    },
    ProviderPreset {
        id: "modelscope",
        aliases: &[],
        api_base: "https://api-inference.modelscope.cn/v1",
        protocol: "openai",
        default_model: "Qwen/Qwen2.5-72B-Instruct",
        display_name: "魔搭社区",
    },
    ProviderPreset {
        id: "sensenova",
        aliases: &["sensetime"],
        api_base: "https://api.sensenova.cn/compatible-mode/v1",
        protocol: "openai",
        default_model: "SenseChat-5",
        display_name: "商汤日日新",
    },
    ProviderPreset {
        id: "ai360",
        aliases: &["360", "qihoo"],
        api_base: "https://api.360.cn/v1",
        protocol: "openai",
        default_model: "360gpt2-pro",
        display_name: "360 智脑",
    },
    ProviderPreset {
        id: "spark",
        aliases: &["xfyun", "iflytek"],
        api_base: "https://spark-api-open.xf-yun.com/v1",
        protocol: "openai",
        default_model: "generalv3.5",
        display_name: "讯飞星火",
    },
    ProviderPreset {
        id: "baidu",
        aliases: &["qianfan", "ernie"],
        api_base: "https://qianfan.baidubce.com/v2",
        protocol: "openai",
        default_model: "ernie-4.0-8k-latest",
        display_name: "百度千帆",
    },
    ProviderPreset {
        id: "gitee_ai",
        aliases: &["gitee"],
        api_base: "https://ai.gitee.com/v1",
        protocol: "openai",
        default_model: "DeepSeek-V3",
        display_name: "Gitee AI",
    },
    // 国际厂商 ----
    ProviderPreset {
        id: "mistral",
        aliases: &[],
        api_base: "https://api.mistral.ai/v1",
        protocol: "openai",
        default_model: "mistral-large-latest",
        display_name: "Mistral AI",
    },
    ProviderPreset {
        id: "codestral",
        aliases: &[],
        api_base: "https://codestral.mistral.ai/v1",
        protocol: "openai",
        default_model: "codestral-latest",
        display_name: "Codestral（Mistral 代码端点）",
    },
    ProviderPreset {
        id: "cohere",
        aliases: &[],
        // Cohere 官方 OpenAI 兼容端点（旧值 api.cohere.ai/v2 是原生 v2 API）。
        api_base: "https://api.cohere.com/compatibility/v1",
        protocol: "openai",
        default_model: "command-r-plus",
        display_name: "Cohere",
    },
    ProviderPreset {
        id: "perplexity",
        aliases: &["pplx"],
        // 官方文档 base_url 无 /v1 后缀（SDK 自动拼 /chat/completions）。
        api_base: "https://api.perplexity.ai",
        protocol: "openai",
        default_model: "sonar",
        display_name: "Perplexity",
    },
    ProviderPreset {
        id: "ai21",
        aliases: &["jamba"],
        api_base: "https://api.ai21.com/studio/v1",
        protocol: "openai",
        default_model: "jamba-large-1.6",
        display_name: "AI21 Labs",
    },
    ProviderPreset {
        id: "writer",
        aliases: &[],
        api_base: "https://api.writer.com/v1",
        protocol: "openai",
        default_model: "palmyra-x5",
        display_name: "Writer",
    },
    ProviderPreset {
        id: "reka",
        aliases: &[],
        api_base: "https://api.reka.ai/v1",
        protocol: "openai",
        default_model: "reka-core",
        display_name: "Reka AI",
    },
    ProviderPreset {
        id: "upstage",
        aliases: &["solar"],
        api_base: "https://api.upstage.ai/v1/solar",
        protocol: "openai",
        default_model: "solar-pro",
        display_name: "Upstage",
    },
    ProviderPreset {
        id: "gigachat",
        aliases: &[],
        api_base: "https://gigachat.devices.sberbank.ru/api/v1",
        protocol: "openai",
        default_model: "GigaChat",
        display_name: "GigaChat（Sber）",
    },
    ProviderPreset {
        id: "yandex",
        aliases: &[],
        api_base: "https://llm.api.cloud.yandex.net/v1",
        protocol: "openai",
        default_model: "yandexgpt",
        display_name: "Yandex Cloud",
    },
    ProviderPreset {
        id: "sarvam",
        aliases: &[],
        api_base: "https://api.sarvam.ai/v1",
        protocol: "openai",
        default_model: "sarvam-m",
        display_name: "Sarvam AI",
    },
    ProviderPreset {
        id: "llama_api",
        aliases: &["meta"],
        api_base: "https://api.llama.com/compat/v1",
        protocol: "openai",
        default_model: "Llama-4-Maverick-17B-128E-Instruct-FP8",
        display_name: "Meta Llama API",
    },
    // 聚合 / GPU 云 ----
    ProviderPreset {
        id: "openrouter",
        aliases: &[],
        api_base: "https://openrouter.ai/api/v1",
        protocol: "openai",
        default_model: "openai/gpt-4o",
        display_name: "OpenRouter",
    },
    ProviderPreset {
        id: "groq",
        aliases: &[],
        api_base: "https://api.groq.com/openai/v1",
        protocol: "openai",
        default_model: "llama-3.3-70b-versatile",
        display_name: "Groq",
    },
    ProviderPreset {
        id: "together",
        aliases: &["together_ai"],
        api_base: "https://api.together.xyz/v1",
        protocol: "openai",
        default_model: "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        display_name: "Together AI",
    },
    ProviderPreset {
        id: "fireworks",
        aliases: &["fireworks_ai"],
        api_base: "https://api.fireworks.ai/inference/v1",
        protocol: "openai",
        default_model: "accounts/fireworks/models/llama-v3p3-70b-instruct",
        display_name: "Fireworks AI",
    },
    ProviderPreset {
        id: "cerebras",
        aliases: &[],
        api_base: "https://api.cerebras.ai/v1",
        protocol: "openai",
        default_model: "llama-3.3-70b",
        display_name: "Cerebras",
    },
    ProviderPreset {
        id: "sambanova",
        aliases: &[],
        api_base: "https://api.sambanova.ai/v1",
        protocol: "openai",
        default_model: "Meta-Llama-3.3-70B-Instruct",
        display_name: "SambaNova",
    },
    ProviderPreset {
        id: "nvidia",
        aliases: &["nim"],
        api_base: "https://integrate.api.nvidia.com/v1",
        protocol: "openai",
        default_model: "nvidia/llama-3.1-nemotron-70b-instruct",
        display_name: "NVIDIA NIM",
    },
    ProviderPreset {
        id: "deepinfra",
        aliases: &[],
        api_base: "https://api.deepinfra.com/v1/openai",
        protocol: "openai",
        default_model: "meta-llama/Meta-Llama-3.3-70B-Instruct",
        display_name: "DeepInfra",
    },
    ProviderPreset {
        id: "novita",
        aliases: &["novita_ai"],
        api_base: "https://api.novita.ai/v3/openai",
        protocol: "openai",
        default_model: "deepseek/deepseek-v3",
        display_name: "Novita AI",
    },
    ProviderPreset {
        id: "hyperbolic",
        aliases: &[],
        api_base: "https://api.hyperbolic.xyz/v1",
        protocol: "openai",
        default_model: "meta-llama/Meta-Llama-3.3-70B-Instruct",
        display_name: "Hyperbolic",
    },
    ProviderPreset {
        id: "nebius",
        aliases: &[],
        api_base: "https://api.studio.nebius.ai/v1",
        protocol: "openai",
        default_model: "deepseek-ai/DeepSeek-V3",
        display_name: "Nebius AI Studio",
    },
    ProviderPreset {
        id: "lambda",
        aliases: &["lambdalabs"],
        api_base: "https://api.lambda.ai/v1",
        protocol: "openai",
        default_model: "llama3.3-70b-instruct-fp8",
        display_name: "Lambda",
    },
    ProviderPreset {
        id: "friendliai",
        aliases: &[],
        api_base: "https://api.friendliai.com/v1",
        protocol: "openai",
        default_model: "meta-llama/Meta-Llama-3.1-70B-Instruct",
        display_name: "FriendliAI",
    },
    ProviderPreset {
        id: "baseten",
        aliases: &[],
        api_base: "https://inference.baseten.co/v1",
        protocol: "openai",
        default_model: "meta-llama/Meta-Llama-3.1-8B-Instruct",
        display_name: "Baseten",
    },
    ProviderPreset {
        id: "kluster",
        aliases: &[],
        api_base: "https://api.kluster.ai/v1",
        protocol: "openai",
        default_model: "klusterai/Meta-Llama-3.3-70B-Instruct-Turbo",
        display_name: "Kluster AI",
    },
    ProviderPreset {
        id: "ovhcloud",
        aliases: &["ovh"],
        api_base: "https://oai.endpoints.kepler.ai.cloud.ovh.net/v1",
        protocol: "openai",
        default_model: "Meta-Llama-3.3-70B-Instruct",
        display_name: "OVHcloud AI Endpoints",
    },
    ProviderPreset {
        id: "scaleway",
        aliases: &[],
        api_base: "https://api.scaleway.ai/v1",
        protocol: "openai",
        default_model: "llama-3.3-70b-instruct",
        display_name: "Scaleway",
    },
    ProviderPreset {
        id: "gmi",
        aliases: &[],
        api_base: "https://api.gmi.ai/v1",
        protocol: "openai",
        default_model: "meta-llama/Llama-3.3-70B-Instruct",
        display_name: "GMI Cloud",
    },
    ProviderPreset {
        id: "nscale",
        aliases: &[],
        api_base: "https://inference.api.nscale.com/v1",
        protocol: "openai",
        default_model: "deepseek-ai/DeepSeek-V3",
        display_name: "Nscale",
    },
    ProviderPreset {
        id: "replicate",
        aliases: &[],
        api_base: "https://api.replicate.com/v1",
        protocol: "openai",
        default_model: "meta/meta-llama-3.3-70b-instruct",
        display_name: "Replicate",
    },
    ProviderPreset {
        id: "huggingface",
        aliases: &["hf"],
        api_base: "https://router.huggingface.co/v1",
        protocol: "openai",
        default_model: "meta-llama/Llama-3.3-70B-Instruct",
        display_name: "Hugging Face Router",
    },
    ProviderPreset {
        id: "github_models",
        aliases: &["github", "ghmodels"],
        api_base: "https://models.github.ai/inference",
        protocol: "openai",
        default_model: "openai/gpt-4o-mini",
        display_name: "GitHub Models",
    },
    ProviderPreset {
        id: "vercel",
        aliases: &["vercel_gateway"],
        api_base: "https://ai-gateway.vercel.sh/v1",
        protocol: "openai",
        default_model: "openai/gpt-4o",
        display_name: "Vercel AI Gateway",
    },
    ProviderPreset {
        id: "featherless",
        aliases: &[],
        api_base: "https://api.featherless.ai/v1",
        protocol: "openai",
        default_model: "meta-llama/Meta-Llama-3.1-8B-Instruct",
        display_name: "Featherless AI",
    },
    ProviderPreset {
        id: "ionet",
        aliases: &[],
        api_base: "https://api.intelligence.io.solutions/api/v1",
        protocol: "openai",
        default_model: "meta-llama/Llama-3.3-70B-Instruct",
        display_name: "IO.NET Intelligence",
    },
    ProviderPreset {
        id: "ppinfra",
        aliases: &["ppio"],
        api_base: "https://api.ppinfra.com/v3/openai",
        protocol: "openai",
        default_model: "deepseek/deepseek-r1",
        display_name: "PPIO 派欧云",
    },
    ProviderPreset {
        id: "byteplus",
        aliases: &[],
        api_base: "https://ark.ap-southeast.bytepluses.com/api/v3",
        protocol: "openai",
        default_model: "doubao-seed-1-6-flash-250615",
        display_name: "BytePlus Model Ark",
    },
    ProviderPreset {
        id: "aihubmix",
        aliases: &["hubmix"],
        api_base: "https://aihubmix.com/v1",
        protocol: "openai",
        default_model: "gpt-4o",
        display_name: "AiHubMix",
    },
    // 本地推理服务器 ----
    ProviderPreset {
        id: "ollama",
        aliases: &[],
        api_base: "http://localhost:11434/v1",
        protocol: "openai",
        default_model: "llama3.3",
        display_name: "Ollama（本机）",
    },
    ProviderPreset {
        id: "lmstudio",
        aliases: &["lm_studio"],
        api_base: "http://localhost:1234/v1",
        protocol: "openai",
        default_model: "qwen2.5-7b-instruct",
        display_name: "LM Studio（本机）",
    },
    ProviderPreset {
        id: "vllm",
        aliases: &[],
        api_base: "http://localhost:8000/v1",
        protocol: "openai",
        default_model: "Qwen/Qwen2.5-7B-Instruct",
        display_name: "vLLM（本机）",
    },
    ProviderPreset {
        id: "sglang",
        aliases: &[],
        api_base: "http://localhost:30000/v1",
        protocol: "openai",
        default_model: "meta-llama/Llama-3.1-8B-Instruct",
        display_name: "SGLang（本机）",
    },
    // llama-server 忽略 model 字段（服务已加载的 GGUF），"local-model" 是
    // 官方文档示例的占位约定。
    ProviderPreset {
        id: "llama_cpp",
        aliases: &["llamacpp"],
        api_base: "http://localhost:8080/v1",
        protocol: "openai",
        default_model: "local-model",
        display_name: "llama.cpp（本机）",
    },
    // Jan 本地服务器同 llama.cpp：model 字段取已下载模型的 id，官方示例
    // 允许任意值，"local-model" 为占位约定。
    ProviderPreset {
        id: "jan",
        aliases: &[],
        api_base: "http://127.0.0.1:1337/v1",
        protocol: "openai",
        default_model: "local-model",
        display_name: "Jan（本机）",
    },
    // 特例（历史遗留入口）----
    // GitHub Copilot 本地代理（LiteLLM 同款默认端口）。
    ProviderPreset {
        id: "github_copilot",
        aliases: &["copilot"],
        api_base: "http://localhost:4321",
        protocol: "openai",
        default_model: "gpt-4o",
        display_name: "GitHub Copilot（本地代理）",
    },
    // 声通云路由：平台按租户下发型号，无公开固定默认型号——default_model
    // 留空（`--provider` 须显式 `--model`；完整性测试按此豁免）。
    ProviderPreset {
        id: "shengsuanyun",
        aliases: &[],
        api_base: "https://router.shengsuanyun.com/api/v1",
        protocol: "openai",
        default_model: "",
        display_name: "声通云路由",
    },
];

/// Look up a provider preset by id or alias (trimmed, ASCII case-insensitive).
pub fn find_provider_preset(name: &str) -> Option<&'static ProviderPreset> {
    let needle = name.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    PROVIDER_PRESETS
        .iter()
        .find(|p| p.id == needle || p.aliases.contains(&needle.as_str()))
}

/// Sorted list of all preset family ids (error-message / completion helper).
pub fn provider_preset_ids() -> Vec<&'static str> {
    let mut ids: Vec<&'static str> = PROVIDER_PRESETS.iter().map(|p| p.id).collect();
    ids.sort_unstable();
    ids
}

/// Get the default API base URL for a provider.
///
/// 查 [`PROVIDER_PRESETS`] 预设表（id 或别名命中）。未知家族返回空串。
/// Mirrors Go `getDefaultAPIBase`（表化后语义不变）。
pub fn get_default_api_base(provider: &str) -> String {
    find_provider_preset(provider)
        .map(|p| p.api_base.to_string())
        .unwrap_or_default()
}

/// Return the default model for a given provider name.
///
/// When a provider is known but no specific model is configured, this provides
/// a reasonable default（查 [`PROVIDER_PRESETS`]；家族 default_model 为空或
/// 家族未知返回空串）。Mirrors Go `inferDefaultModel`（表化后语义不变）。
pub fn infer_default_model(provider: &str) -> String {
    find_provider_preset(provider)
        .map(|p| p.default_model.to_string())
        .unwrap_or_default()
}

/// 同层多条目 RR 轮询取一（[`get_model_by_name`] 的负载分摊原语；全局
/// 计数器跨层共用，分布语义不变）。
fn pick_round_robin(matches: Vec<&ModelConfig>) -> ModelConfig {
    if matches.len() == 1 {
        return matches[0].clone();
    }
    static RR_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let idx =
        RR_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % (matches.len() as u64);
    matches[idx as usize].clone()
}

/// Find a model configuration by name with round-robin load balancing.
///
/// When multiple models match, uses an atomic counter to distribute load.
/// Mirrors Go `GetModelByName`.
pub fn get_model_by_name(cfg: &Config, model_ref: &str) -> Result<ModelConfig> {
    // 层序与 [`model_ref_eq`] doc 恒等；同层全收集（RR 轮询语义保留——
    // 同名多条目负载分摊），上层非空绝不混入下层条目（ci/bare 外层先行）。
    // bare-suffix 兜底层 = BUG-20261119-207。
    for (ci, bare) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut matches: Vec<&ModelConfig> = cfg
            .model_list
            .iter()
            .filter(|mc| {
                if bare {
                    model_ref_bare_eq(&mc.model, model_ref, ci)
                } else {
                    model_ref_eq(&mc.model_name, model_ref, ci)
                }
            })
            .collect();

        if matches.is_empty() && !bare {
            matches = cfg
                .model_list
                .iter()
                .filter(|mc| model_ref_eq(&mc.model, model_ref, ci))
                .collect();
        }

        if !matches.is_empty() {
            return Ok(pick_round_robin(matches));
        }
    }

    Err(ConfigError::Validation(format!(
        "model {:?} not found in model_list",
        model_ref
    )))
}

/// Resolve the model resolution (primary + fallbacks) for the default agent.
///
/// Mirrors Go `ModelResolution` construction.
pub fn resolve_model_resolution(cfg: &Config) -> ModelResolution {
    let llm = get_effective_llm(Some(cfg));
    ModelResolution {
        primary: llm,
        fallbacks: vec![],
    }
}

// ============================================================================
// ProviderResolver struct (convenience wrapper)
// ============================================================================

/// Provider resolver: finds model config by model name/alias.
pub struct ProviderResolver;

impl ProviderResolver {
    /// Find a model config by name from the model list.
    pub fn find_by_name<'a>(models: &'a [ModelConfig], name: &str) -> Option<&'a ModelConfig> {
        models.iter().find(|m| m.model_name == name)
    }

    /// Find default model (first model in the list, or one marked as default).
    pub fn find_default(models: &[ModelConfig]) -> Option<&ModelConfig> {
        models.first()
    }

    /// Resolve model string to a provider and model identifier.
    pub fn resolve_model_string(model_str: &str) -> (&str, &str) {
        if let Some(slash_pos) = model_str.find('/') {
            (&model_str[..slash_pos], &model_str[slash_pos + 1..])
        } else {
            ("openai", model_str)
        }
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests;
