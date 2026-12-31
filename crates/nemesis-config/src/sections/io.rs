// 机械拆分：本文件内容由 lib.rs 原样搬入（纯代码搬家，行为零变更）。

use super::*;

// 跨子文件引用（机械拆分）：serde default helper 定义在 agents.rs
use super::agents::default_executor_tool_timeout_secs;

/// Holds embedded default configuration data (set at compile time).
#[derive(Debug, Clone, Default)]
pub struct EmbeddedDefaults {
    pub config: Vec<u8>,
    pub mcp: Vec<u8>,
    pub security: Vec<u8>,
    pub cluster: Vec<u8>,
    pub skills: Vec<u8>,
    pub scanner: Vec<u8>,
}

/// Global embedded defaults storage.
static EMBEDDED_DEFAULTS: std::sync::OnceLock<std::sync::RwLock<EmbeddedDefaults>> =
    std::sync::OnceLock::new();

fn embedded_defaults() -> &'static std::sync::RwLock<EmbeddedDefaults> {
    EMBEDDED_DEFAULTS.get_or_init(|| std::sync::RwLock::new(EmbeddedDefaults::default()))
}

/// Get the current embedded defaults.
pub fn get_embedded_defaults() -> EmbeddedDefaults {
    embedded_defaults().read().unwrap().clone()
}

/// Set embedded defaults from byte arrays.
pub fn set_embedded_defaults(
    config: Vec<u8>,
    mcp: Vec<u8>,
    security: Vec<u8>,
    cluster: Vec<u8>,
    skills: Vec<u8>,
    scanner: Vec<u8>,
) {
    let mut guard = embedded_defaults().write().unwrap();
    guard.config = config;
    guard.mcp = mcp;
    guard.security = security;
    guard.cluster = cluster;
    guard.skills = skills;
    guard.scanner = scanner;
}

/// Set embedded defaults from a filesystem path (directory of config files).
///
/// This mirrors the Go `SetEmbeddedDefaultsFromFS` function. Reads the
/// standard set of configuration files from the given directory:
/// - `config.default.json`
/// - `config.mcp.default.json`
/// - platform-specific security config
/// - `config.cluster.default.json`
/// - `config.skills.default.json`
/// - `config.scanner.default.json` (optional)
pub fn set_embedded_defaults_from_fs(config_dir: &Path) -> Result<()> {
    // Read config.default.json
    let config_path = config_dir.join("config.default.json");
    let config_data = std::fs::read(&config_path).map_err(|e| {
        ConfigError::Io(std::io::Error::new(
            e.kind(),
            format!("failed to read config.default.json: {}", e),
        ))
    })?;

    // Read config.mcp.default.json
    let mcp_path = config_dir.join("config.mcp.default.json");
    let mcp_data = std::fs::read(&mcp_path).map_err(|e| {
        ConfigError::Io(std::io::Error::new(
            e.kind(),
            format!("failed to read config.mcp.default.json: {}", e),
        ))
    })?;

    // Read platform-specific security config
    let security_filename = get_platform_security_config_filename();
    let security_path = config_dir.join(&security_filename);
    let security_data = std::fs::read(&security_path).map_err(|e| {
        ConfigError::Io(std::io::Error::new(
            e.kind(),
            format!("failed to read {}: {}", security_filename, e),
        ))
    })?;

    // Read config.cluster.default.json
    let cluster_path = config_dir.join("config.cluster.default.json");
    let cluster_data = std::fs::read(&cluster_path).map_err(|e| {
        ConfigError::Io(std::io::Error::new(
            e.kind(),
            format!("failed to read config.cluster.default.json: {}", e),
        ))
    })?;

    // Read config.skills.default.json
    let skills_path = config_dir.join("config.skills.default.json");
    let skills_data = std::fs::read(&skills_path).map_err(|e| {
        ConfigError::Io(std::io::Error::new(
            e.kind(),
            format!("failed to read config.skills.default.json: {}", e),
        ))
    })?;

    // Read config.scanner.default.json (optional -- don't fail if missing)
    let scanner_path = config_dir.join("config.scanner.default.json");
    let scanner_data = std::fs::read(&scanner_path).unwrap_or_default();

    set_embedded_defaults(
        config_data,
        mcp_data,
        security_data,
        cluster_data,
        skills_data,
        scanner_data,
    );

    Ok(())
}

// ============================================================================
// Provider resolution functions are now in the provider_resolver module.
// They are re-exported above for backward compatibility.
// ============================================================================

/// Load configuration from a file path.
/// Mirrors Go LoadConfig: tries file → embedded default → hardcoded default.
/// After loading, applies environment variable overrides (NEMESISBOT_*).
pub fn load_config(config_path: &Path) -> Result<Config> {
    load_config_inner(config_path, true)
}

/// 文件级配置（同 [`load_config`] 三级回落，**不过 env overlay**）。
///
/// BUG-20261206-088：typed 保存的「文件级基线」——env 钉住键在文件里的
/// 取值只能从这里读（`load_config` 的产物已叠过 overlay，分不清哪部分
/// 来自 env）。
fn load_config_file_level(config_path: &Path) -> Result<Config> {
    load_config_inner(config_path, false)
}

fn load_config_inner(config_path: &Path, env_overlay: bool) -> Result<Config> {
    info!("[Config] Loading config from: {:?}", config_path);
    if config_path.exists() {
        let content = nemesis_utils::fsutil::read_config_string(config_path).map_err(|e| {
            error!(
                "[Config] Failed to read config file {:?}: {}",
                config_path, e
            );
            e
        })?;
        let value: serde_json::Value = serde_json::from_str(&content).map_err(|e| {
            error!("[Config] Failed to parse config JSON: {}", e);
            e
        })?;
        // 形状闸（BUG-20261120-030）：Config 全字段带 default，`[]` 文档走
        // serde visit_seq 零元素臂 = 「全默认 Config」合法值——整档用户配置
        // （model_list/API key/channels）被静默无视、出厂默认启动，零诊断。
        // 配置文档唯一合法形状是 object，typed 解析前 loud 拒绝（启动即失败
        // 优于带错静跑）。语义单一真相源 = nemesis_utils::json_shape。
        if let Err(e) = nemesis_utils::json_shape::ensure_object(&value, "config file") {
            error!("[Config] {}", e);
            return Err(ConfigError::Validation(e));
        }
        let mut config: Config = serde_json::from_value(value).map_err(|e| {
            error!("[Config] Failed to parse config JSON: {}", e);
            e
        })?;
        finish_load(&mut config, env_overlay);
        info!("[Config] Config loaded successfully from file");
        return Ok(config);
    }

    info!(
        "[Config] Config file not found at {:?}, trying embedded default",
        config_path
    );
    let defaults = get_embedded_defaults();
    if !defaults.config.is_empty() {
        if let Ok(mut config) = serde_json::from_slice::<Config>(&defaults.config) {
            finish_load(&mut config, env_overlay);
            info!("[Config] Config loaded successfully from embedded default");
            return Ok(config);
        } else {
            warn!(
                "[Config] Failed to parse embedded default config, falling back to hardcoded default"
            );
        }
    }

    info!("[Config] Using hardcoded default config");
    let mut config = default_config();
    finish_load(&mut config, env_overlay);
    info!("[Config] Config loaded successfully (hardcoded default)");
    Ok(config)
}

// ============================================================================
// 分层装载（项目会话独立配置批 2026-12-19）
// ============================================================================

/// 字段级配置合并（[`load_config_layered`] 与 nemesis-agent 热载代对象共用
/// 的单一真相源纯函数）。
///
/// 合并语义（拍板 2026-12-19）：
/// - **对象**：递归深合并——overlay 键覆盖/追加，主档兄弟键保留；
/// - **`model_list` 数组**：按条目 `model` 字段名 upsert——同名条目
///   **整条替换**（不支持按字段合并，要改单字段需整条重写）、新名追加到
///   尾部；任一侧条目缺 `model` 字段或非字符串 = 不参与匹配，overlay
///   条目按追加处理；
/// - **其余数组**：overlay 整体替换（可预期规则，不做下标级缝合）；
/// - **标量 / 类型不一致**：overlay 胜出（含显式 null）。
pub fn merge_config_values(base: &mut serde_json::Value, overlay: &serde_json::Value) {
    match (base, overlay) {
        (serde_json::Value::Object(base_map), serde_json::Value::Object(overlay_map)) => {
            for (key, overlay_val) in overlay_map {
                match base_map.get_mut(key) {
                    // model_list 特例：仅在两侧都是数组时走 upsert；形状
                    // 不合预期的覆盖写法整体替换（诚实降级不猜）。
                    Some(base_val) if key == "model_list" => {
                        if let (Some(base_arr), Some(overlay_arr)) =
                            (base_val.as_array_mut(), overlay_val.as_array())
                        {
                            merge_model_list(base_arr, overlay_arr);
                        } else {
                            *base_val = overlay_val.clone();
                        }
                    }
                    Some(base_val) => merge_config_values(base_val, overlay_val),
                    None => {
                        base_map.insert(key.clone(), overlay_val.clone());
                    }
                }
            }
        }
        (base_slot, overlay_val) => *base_slot = overlay_val.clone(),
    }
}

/// `model_list` upsert 核心（按 `model` 名匹配；语义见
/// [`merge_config_values`]）。
fn merge_model_list(base: &mut Vec<serde_json::Value>, overlay: &[serde_json::Value]) {
    for overlay_entry in overlay {
        let overlay_name = overlay_entry.get("model").and_then(|m| m.as_str());
        match overlay_name {
            Some(name) => {
                if let Some(slot) = base
                    .iter_mut()
                    .find(|e| e.get("model").and_then(|m| m.as_str()) == Some(name))
                {
                    *slot = overlay_entry.clone();
                } else {
                    base.push(overlay_entry.clone());
                }
            }
            None => base.push(overlay_entry.clone()),
        }
    }
}

/// 分层装载：主 config + 可选覆盖 config（字段级合并；项目会话独立配置批）。
///
/// - `overlay_path = None` 或文件缺席 → 与 [`load_config`] **同语义零漂移**
///   （含三级回落与 env overlay）；
/// - 两档都在 → 主档原始 JSON 为基（主档文件缺席 = embedded 默认为基，
///   与 [`load_config`] 回落序同源），覆盖档字段级合并
///   （[`merge_config_values`]），合并产物一次 typed parse +
///   [`finish_load`]——env 钉键仍最优先：**env > overlay > 主 config**；
/// - 覆盖档读取失败 / 坏 JSON / 非 object = **fail-closed** Err（错误带
///   覆盖档路径——装配期 loud 优于静默忽略；热载面的同形态失败走
///   last-known-good 保留臂，见 nemesis-agent config_gen）。
pub fn load_config_layered(config_path: &Path, overlay_path: Option<&Path>) -> Result<Config> {
    let Some(overlay_path) = overlay_path else {
        return load_config(config_path);
    };
    if !overlay_path.exists() {
        return load_config(config_path);
    }
    let overlay_raw = nemesis_utils::fsutil::read_config_string(overlay_path).map_err(|e| {
        error!(
            "[Config] Failed to read config overlay file {:?}: {}",
            overlay_path, e
        );
        // 包 Validation 带路径（Io/Json 变体不携带文件名——装配失败
        // 信息必须自描述，错误落到哪个档一眼可辨）。
        ConfigError::Validation(format!("config overlay {overlay_path:?} 读取失败: {e}"))
    })?;
    let overlay_value: serde_json::Value = serde_json::from_str(&overlay_raw).map_err(|e| {
        error!(
            "[Config] Failed to parse config overlay JSON {:?}: {}",
            overlay_path, e
        );
        ConfigError::Validation(format!(
            "config overlay {overlay_path:?} JSON 解析失败: {e}"
        ))
    })?;
    // 形状闸（BUG-20261120-030 同族）：覆盖档唯一合法形状是 object。
    if let Err(e) = nemesis_utils::json_shape::ensure_object(&overlay_value, "config overlay file")
    {
        error!("[Config] {}", e);
        return Err(ConfigError::Validation(e));
    }
    // 基档：文件存在读文件；缺席 = embedded 默认 JSON（与 load_config_inner
    // 回落序同源；embedded 缺席/不可解析 = hardcoded default 序列化）。
    let mut merged: serde_json::Value = if config_path.exists() {
        let base_raw = nemesis_utils::fsutil::read_config_string(config_path)?;
        serde_json::from_str(&base_raw)?
    } else {
        let defaults = get_embedded_defaults();
        if !defaults.config.is_empty() {
            serde_json::from_slice(&defaults.config)?
        } else {
            serde_json::to_value(default_config())?
        }
    };
    merge_config_values(&mut merged, &overlay_value);
    if let Err(e) = nemesis_utils::json_shape::ensure_object(&merged, "merged config") {
        error!("[Config] {}", e);
        return Err(ConfigError::Validation(e));
    }
    let mut config: Config = serde_json::from_value(merged)?;
    finish_load(&mut config, true);
    info!(
        "[Config] Layered config loaded (base {:?} + overlay {:?})",
        config_path, overlay_path
    );
    Ok(config)
}

/// 加载收尾三件套（三级回落共用，顺序恒定）：env overlay → 兼容后处理 →
/// 路径环境适配。`env_overlay=false` = 文件级配置（跳过第一件）。
fn finish_load(config: &mut Config, env_overlay: bool) {
    if env_overlay {
        apply_env_overrides(config);
    }
    config.post_process_for_compatibility();
    config.adjust_paths_for_environment();
}

/// Save configuration to a file path.
/// Mirrors Go SaveConfig: auto-adjusts paths for local mode before saving.
///
/// BUG-20261206-088：落盘内容不含「仍等于 env 钉住值」的键——内存
/// `Config` 多由 [`load_config`] 产出（已叠 env overlay），旧形态整体序列化
/// 等于把全部 env 钉住值烤进 config.json（改一个无关键也牵连全部钉住键：
/// 文件级取值被覆盖、撤 env 后不回；`NEMESISBOT_SECURITY_ENABLED=false`
/// 落盘后撤 env 安全仍关）。调用方内存 `Config` 不动（运行态继续持有
/// 生效值），只剥落盘副本。
pub fn save_config(config_path: &Path, config: &mut Config) -> Result<()> {
    info!("[Config] Saving config to: {:?}", config_path);
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            error!("[Config] Failed to create config directory: {}", e);
            e
        })?;
    }

    let mut out = config.clone();
    unpin_env_overlays(config_path, &mut out);

    // Auto-adjust paths for local mode before saving (mirrors Go behavior)
    // When --local is used or.nemesisbot is detected in current directory,
    // workspace and other paths should be relative to the config directory
    adjust_paths_for_local_mode_save(config_path, config);
    adjust_paths_for_local_mode_save(config_path, &mut out);

    let content = serde_json::to_string_pretty(&out).map_err(|e| {
        error!("[Config] Failed to serialize config: {}", e);
        e
    })?;
    // 统一原子写入（tmp+sync+rename，失败清理）。
    // 0600（unix）保护 API keys/tokens；Windows 权限为 no-op。
    nemesis_utils::write_file_atomic(&config_path.to_string_lossy(), content.as_bytes(), 0o600)
        .map_err(|e| {
            error!("[Config] Failed to write config file: {}", e);
            // helper 的 String 错误带步骤上下文（create temp/write/rename），
            // 包回 Io 变体保持错误分类语义。
            ConfigError::Io(std::io::Error::other(e))
        })?;
    info!("[Config] Config saved successfully");
    Ok(())
}

/// Check if we're in local mode (config is in current directory's.nemesisbot).
pub fn is_local_mode(config_path: &Path) -> bool {
    if let Ok(cwd) = std::env::current_dir() {
        let local_dir = cwd.join(".nemesisbot");
        if local_dir.exists()
            && let Ok(canonical_config) = config_path.canonicalize()
            && let Ok(canonical_local) = local_dir.canonicalize()
            && let Some(parent) = canonical_config.parent()
        {
            return parent == canonical_local;
        }
    }
    false
}

/// Apply environment variable overrides to the config.
/// Mirrors Go's `env.Parse(cfg)` which reads NEMESISBOT_* env vars.
///
/// Supported environment variables (matching Go's env tags):
/// - NEMESISBOT_AGENTS_DEFAULTS_WORKSPACE
/// - NEMESISBOT_AGENTS_DEFAULTS_RESTRICT_TO_WORKSPACE
/// - NEMESISBOT_AGENTS_DEFAULTS_LLM
/// - NEMESISBOT_AGENTS_DEFAULTS_MAX_TOKENS
/// - NEMESISBOT_AGENTS_DEFAULTS_TEMPERATURE
/// - NEMESISBOT_AGENTS_DEFAULTS_MAX_TOOL_ITERATIONS
/// - NEMESISBOT_AGENTS_DEFAULTS_CONCURRENT_REQUEST_MODE
/// - NEMESISBOT_AGENTS_DEFAULTS_QUEUE_SIZE
/// - NEMESISBOT_AGENTS_DEFAULTS_MAX_CONCURRENT_TURNS
/// - NEMESISBOT_CHANNELS_WEB_ENABLED
/// - NEMESISBOT_CHANNELS_WEB_HOST
/// - NEMESISBOT_CHANNELS_WEB_PORT
/// - NEMESISBOT_GATEWAY_HOST
/// - NEMESISBOT_GATEWAY_PORT
/// - NEMESISBOT_HEARTBEAT_ENABLED
/// - NEMESISBOT_HEARTBEAT_INTERVAL
/// - NEMESISBOT_SECURITY_ENABLED
/// - NEMESISBOT_FORGE_ENABLED
/// - NEMESISBOT_SESSION_DM_SCOPE
///
/// 布尔覆盖（`*_ENABLED` / `RESTRICT_TO_WORKSPACE`）的
/// 识别集 = Go `strconv.ParseBool` 全集（true/false/t/f/1/0，大小写不敏感）
/// 与项目自身宽容惯例 yes/no/on/off；值无法识别时**保留 config 文件值 +
/// warn 留痕**——与同函数数值臂的「解析失败 = 不动 config」惯例一致，
/// 严禁旧形态的 `parse.unwrap_or(硬编码默认)`（设 `=1` 想开安全会被
/// 静默关掉、设 `=0` 想关 web 会被静默打开——intent 反转 + fail-open）。
/// 键清单、值形态与 typed 字段读写的单一真相源 = [`env_slots`]（BUG-20261206-088：
/// 此前 overlay 与 raw 读面访问器各写一份字面量，键清单/解析形态两处漂移）。
pub fn apply_env_overrides(config: &mut Config) {
    // 字符串值键的 set-but-empty 政策（BUG-20261117-047）：docker `-e VAR=` /
    // systemd `Environment=VAR=` / shell `export VAR=` 会留下**已设但空**——
    // Go 蓝本惯用法 `if v := os.Getenv(x); v != ""` 对空值跳过覆盖，这里对齐：
    // 空串不覆盖 config 文件值。否则 workspace 变 cwd 相对路径、host 变 ""
    // （bind(("", port)) = 绑全网卡，默认 127.0.0.1 被静默放大成 0.0.0.0）。
    // 数值/温度键不需要该守卫：`"".parse()` 失败 → 保留 config 值；布尔键
    // 不可识别 → 保留 config 值 + warn 留痕。
    for slot in env_slots() {
        let Ok(raw) = std::env::var(slot.key) else {
            continue;
        };
        match slot.kind.parse(&raw) {
            EnvParse::Apply(v) => (slot.write)(config, v),
            EnvParse::Skip => {}
            EnvParse::Reject(reason) => warn!(
                "[Config] {}={raw:?} {reason}——保留 config 文件值 {}",
                slot.key,
                (slot.read)(config)
            ),
        }
    }
}

/// BUG-20261206-088：把落盘副本里「仍等于 env 钉住值」的槽位还原为文件级值。
///
/// 判定 = 值相等启发式：内存 `Config` 由 [`load_config`] 产出时，钉住键上
/// 是 env 值；调用方的保存闭包若没显式改它，就仍等于「文件级基线 + overlay」
/// 的对应值 → 还原成基线（文件在磁盘上的取值）。改成了别的值（第三值）=
/// 显式意志，照落盘（运行期仍被 env 遮蔽，撤 env 后生效）。
fn unpin_env_overlays(config_path: &Path, out: &mut Config) {
    let pinned: Vec<&EnvSlot> = env_slots()
        .iter()
        .filter(|s| s.pinned().is_some())
        .collect();
    if pinned.is_empty() {
        return;
    }
    let baseline = match load_config_file_level(config_path) {
        Ok(c) => c,
        Err(e) => {
            warn!(
                "[Config] {:?} 文件级基线不可读（{}），env 钉住键按出厂默认落盘",
                config_path, e
            );
            let mut c = default_config();
            c.post_process_for_compatibility();
            c.adjust_paths_for_environment();
            c
        }
    };
    let mut expected = baseline.clone();
    apply_env_overrides(&mut expected);
    // 与 [`finish_load`] 同序收尾（overlay 在 post/adjust **之前**——env
    // WORKSPACE 为默认拼法时 adjust 会再改写一次；缺这步 expected 与
    // out 错位，启发式误判成显式改动）。
    expected.post_process_for_compatibility();
    expected.adjust_paths_for_environment();
    for slot in pinned {
        if slot.value_of(out) == slot.value_of(&expected) {
            (slot.write)(out, slot.value_of(&baseline));
        }
    }
}

/// env overlay 键名（[`env_slots`] 表与 raw 读面的 env 访问器共用——两处各写
/// 字面量会漂移）。
pub(crate) mod env_keys {
    pub(crate) const AGENTS_WORKSPACE: &str = "NEMESISBOT_AGENTS_DEFAULTS_WORKSPACE";
    pub(crate) const AGENTS_RESTRICT_TO_WORKSPACE: &str =
        "NEMESISBOT_AGENTS_DEFAULTS_RESTRICT_TO_WORKSPACE";
    pub(crate) const AGENTS_LLM: &str = "NEMESISBOT_AGENTS_DEFAULTS_LLM";
    pub(crate) const AGENTS_MAX_TOKENS: &str = "NEMESISBOT_AGENTS_DEFAULTS_MAX_TOKENS";
    pub(crate) const AGENTS_TEMPERATURE: &str = "NEMESISBOT_AGENTS_DEFAULTS_TEMPERATURE";
    pub(crate) const AGENTS_MAX_TOOL_ITERATIONS: &str =
        "NEMESISBOT_AGENTS_DEFAULTS_MAX_TOOL_ITERATIONS";
    pub(crate) const AGENTS_CONCURRENT_REQUEST_MODE: &str =
        "NEMESISBOT_AGENTS_DEFAULTS_CONCURRENT_REQUEST_MODE";
    pub(crate) const AGENTS_QUEUE_SIZE: &str = "NEMESISBOT_AGENTS_DEFAULTS_QUEUE_SIZE";
    pub(crate) const AGENTS_MAX_CONCURRENT_TURNS: &str =
        "NEMESISBOT_AGENTS_DEFAULTS_MAX_CONCURRENT_TURNS";
    pub(crate) const WEB_ENABLED: &str = "NEMESISBOT_CHANNELS_WEB_ENABLED";
    pub(crate) const WEB_HOST: &str = "NEMESISBOT_CHANNELS_WEB_HOST";
    pub(crate) const WEB_PORT: &str = "NEMESISBOT_CHANNELS_WEB_PORT";
    pub(crate) const GATEWAY_HOST: &str = "NEMESISBOT_GATEWAY_HOST";
    pub(crate) const GATEWAY_PORT: &str = "NEMESISBOT_GATEWAY_PORT";
    pub(crate) const HEARTBEAT_ENABLED: &str = "NEMESISBOT_HEARTBEAT_ENABLED";
    pub(crate) const HEARTBEAT_INTERVAL: &str = "NEMESISBOT_HEARTBEAT_INTERVAL";
    pub(crate) const SECURITY_ENABLED: &str = "NEMESISBOT_SECURITY_ENABLED";
    pub(crate) const FORGE_ENABLED: &str = "NEMESISBOT_FORGE_ENABLED";
    pub(crate) const SESSION_DM_SCOPE: &str = "NEMESISBOT_SESSION_DM_SCOPE";
}

/// env overlay 槽位的值形态（决定 env 字符串怎么解析）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlotKind {
    /// 非空字符串（空串 = 未设，BUG-20261117-047）。
    Str,
    /// 宽容布尔（识别集见 [`parse_env_bool`]；不可识别 = 拒绝 + warn）。
    Bool,
    /// 三态布尔（`Option<bool>` 字段直连；env 显式设置 = `Some`，
    /// env 未设不经过本 kind——缺席保持由 typed None 表达）。
    BoolOpt,
    /// i64（不可解析 = 跳过）。
    Int,
    /// 温度：有限数且 `0.0..=TEMPERATURE_MAX`（与 `resolve_temperature` 同闸；
    /// NaN/inf 会经 typed 序列化成 `null` 落盘，重载即拒启）。
    Temperature,
}

/// env 钉住值的 typed 形态。
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum OverlayValue {
    Str(String),
    Bool(bool),
    /// 三态布尔字段（`Option<bool>`，BUG-20261207-021：executor.enabled /
    /// agents.defaults.restrict_to_workspace——键缺席可观测联动键）。
    BoolOpt(Option<bool>),
    Int(i64),
    Temperature(f64),
}

impl std::fmt::Display for OverlayValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OverlayValue::Str(s) => f.write_str(s),
            OverlayValue::Bool(b) => write!(f, "{b}"),
            OverlayValue::BoolOpt(Some(b)) => write!(f, "{b}"),
            OverlayValue::BoolOpt(None) => f.write_str("absent"),
            OverlayValue::Int(n) => write!(f, "{n}"),
            OverlayValue::Temperature(t) => write!(f, "{t}"),
        }
    }
}

/// env 原始字符串的解析结果。
enum EnvParse {
    Apply(OverlayValue),
    /// 未设语义（空串 / 非布尔键不可解析）：静默沿用文件值。
    Skip,
    /// 部署意图无法兑现：沿用文件值 + warn。
    Reject(&'static str),
}

/// 一个 env overlay 槽位：键名 + 值形态 + typed 字段读写。
pub(crate) struct EnvSlot {
    pub(crate) key: &'static str,
    kind: SlotKind,
    read: fn(&Config) -> OverlayValue,
    write: fn(&mut Config, OverlayValue),
}

/// 声明「typed 字段直连」槽位：读 = 字段值，写 = 整值赋值。
macro_rules! field_slot {
    ($key:expr, $kind:ident, $($path:ident).+) => {{
        EnvSlot {
            key: $key,
            kind: SlotKind::$kind,
            read: |c| OverlayValue::$kind(c.$($path).+.clone()),
            write: |c, v| match v {
                OverlayValue::$kind(x) => c.$($path).+ = x,
                other => unreachable!("slot kind mismatch: {other:?}"),
            },
        }
    }};
}

impl SlotKind {
    fn parse(self, raw: &str) -> EnvParse {
        match self {
            SlotKind::Str => {
                if raw.is_empty() {
                    EnvParse::Skip
                } else {
                    EnvParse::Apply(OverlayValue::Str(raw.to_string()))
                }
            }
            SlotKind::Bool => match parse_env_bool(raw) {
                Some(b) => EnvParse::Apply(OverlayValue::Bool(b)),
                None => EnvParse::Reject("值无法识别"),
            },
            SlotKind::BoolOpt => match parse_env_bool(raw) {
                Some(b) => EnvParse::Apply(OverlayValue::BoolOpt(Some(b))),
                None => EnvParse::Reject("值无法识别"),
            },
            SlotKind::Int => match raw.parse::<i64>() {
                Ok(n) => EnvParse::Apply(OverlayValue::Int(n)),
                Err(_) => EnvParse::Skip,
            },
            SlotKind::Temperature => match raw.parse::<f64>() {
                Err(_) => EnvParse::Skip,
                Ok(t) if !t.is_finite() => EnvParse::Reject("值非法（非有限数）"),
                Ok(t) if !(0.0..=TEMPERATURE_MAX).contains(&t) => {
                    EnvParse::Reject("值非法（合法域 0..=2）")
                }
                Ok(t) => EnvParse::Apply(OverlayValue::Temperature(t)),
            },
        }
    }
}

impl EnvSlot {
    /// 槽位值形态（回归测试按形态取 env 采样值）。
    #[cfg(test)]
    pub(crate) fn kind(&self) -> SlotKind {
        self.kind
    }

    /// env 当前钉住的值（未设 / 跳过 / 拒绝 = None）。
    pub(crate) fn pinned(&self) -> Option<OverlayValue> {
        let raw = std::env::var(self.key).ok()?;
        match self.kind.parse(&raw) {
            EnvParse::Apply(v) => Some(v),
            _ => None,
        }
    }

    /// 槽位在给定 `Config` 上的当前值（typed 字段读）。
    pub(crate) fn value_of(&self, config: &Config) -> OverlayValue {
        (self.read)(config)
    }
}

/// 全部 env overlay 槽位（19 键）。新增 overlay 键只改这张表。
pub(crate) fn env_slots() -> &'static [EnvSlot] {
    static SLOTS: std::sync::OnceLock<Vec<EnvSlot>> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| {
        vec![
            field_slot!(env_keys::AGENTS_WORKSPACE, Str, agents.defaults.workspace),
            field_slot!(
                env_keys::AGENTS_RESTRICT_TO_WORKSPACE,
                BoolOpt,
                agents.defaults.restrict_to_workspace
            ),
            field_slot!(env_keys::AGENTS_LLM, Str, agents.defaults.llm),
            field_slot!(env_keys::AGENTS_MAX_TOKENS, Int, agents.defaults.max_tokens),
            field_slot!(
                env_keys::AGENTS_TEMPERATURE,
                Temperature,
                agents.defaults.temperature
            ),
            field_slot!(
                env_keys::AGENTS_MAX_TOOL_ITERATIONS,
                Int,
                agents.defaults.max_tool_iterations
            ),
            field_slot!(
                env_keys::AGENTS_CONCURRENT_REQUEST_MODE,
                Str,
                agents.defaults.concurrent_request_mode
            ),
            field_slot!(env_keys::AGENTS_QUEUE_SIZE, Int, agents.defaults.queue_size),
            field_slot!(
                env_keys::AGENTS_MAX_CONCURRENT_TURNS,
                Int,
                agents.defaults.max_concurrent_turns
            ),
            field_slot!(env_keys::WEB_ENABLED, Bool, channels.web.enabled),
            field_slot!(env_keys::WEB_HOST, Str, channels.web.host),
            field_slot!(env_keys::WEB_PORT, Int, channels.web.port),
            field_slot!(env_keys::GATEWAY_HOST, Str, gateway.host),
            field_slot!(env_keys::GATEWAY_PORT, Int, gateway.port),
            field_slot!(env_keys::HEARTBEAT_ENABLED, Bool, heartbeat.enabled),
            field_slot!(env_keys::HEARTBEAT_INTERVAL, Int, heartbeat.interval),
            // 字段级赋值（W1，2026-11-19）：整结构体替换会把文件里的
            // chat_scan/untrusted_wrap/result_scan/rate_limit 一并丢掉。段缺席
            // 时读作 `enabled` 缺省 true（消费点 `unwrap_or(true)` 同口径）。
            EnvSlot {
                key: env_keys::SECURITY_ENABLED,
                kind: SlotKind::Bool,
                read: |c| OverlayValue::Bool(c.security.as_ref().is_none_or(|s| s.enabled)),
                write: |c, v| match v {
                    OverlayValue::Bool(enabled) => match c.security.as_mut() {
                        Some(sec) => sec.enabled = enabled,
                        None => {
                            c.security = Some(SecurityFlagConfig {
                                enabled,
                                ..Default::default()
                            })
                        }
                    },
                    other => unreachable!("slot kind mismatch: {other:?}"),
                },
            },
            EnvSlot {
                key: env_keys::FORGE_ENABLED,
                kind: SlotKind::Bool,
                read: |c| OverlayValue::Bool(c.forge.as_ref().is_some_and(|f| f.enabled)),
                write: |c, v| match v {
                    OverlayValue::Bool(enabled) => c.forge = Some(ForgeFlagConfig { enabled }),
                    other => unreachable!("slot kind mismatch: {other:?}"),
                },
            },
            field_slot!(env_keys::SESSION_DM_SCOPE, Str, session.dm_scope),
        ]
    })
}

/// 按键名取 env 钉住值——raw 读面的 env 访问器（`resolve_*_raw` / `env_*`）
/// 经此与 typed overlay 共用一张表：同键、同解析、同值域。
pub(crate) fn env_pinned(key: &str) -> Option<OverlayValue> {
    env_slots().iter().find(|s| s.key == key)?.pinned()
}

/// 保存前的 local-mode 路径改写（[`save_config`] 对调用方内存 Config 与
/// 落盘副本各跑一次，两者必须同改）。
fn adjust_paths_for_local_mode_save(config_path: &Path, config: &mut Config) {
    if !is_local_mode(config_path) {
        return;
    }
    let config_dir = config_path.parent().unwrap_or(Path::new("."));
    if config_dir.file_name().is_none_or(|n| n != ".nemesisbot") {
        return;
    }
    // Get the expected default workspace path
    let user_home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    let default_workspace_path = user_home.join(".nemesisbot").join("workspace");

    let ws = &config.agents.defaults.workspace;
    // 只重写「默认工作区」的等价拼法：旧
    // starts_with("~/")/starts_with(home) 会把任何 home 下的自定义
    // 路径（甚至仅共享字符串前缀的 C:\Users\me2 家族）误判成默认
    // 形态，每次落盘静默改写成.nemesisbot/workspace，用户自定义
    // workspace 被丢弃（会话/历史/记忆集体「消失」）。Path 组件相等
    // 比较天然免疫字符串前缀堂亲与分隔符/大小写变体；空串不在此
    // 处理（加载期 adjust_paths_for_environment 会解析默认值）。
    let is_default_workspace = ws == "~/.nemesisbot/workspace"
        || ws == "~\\.nemesisbot\\workspace"
        || Path::new(ws) == default_workspace_path;
    if is_default_workspace {
        config.agents.defaults.workspace = PathBuf::from(".nemesisbot")
            .join("workspace")
            .to_string_lossy()
            .to_string();
    }

    // Normalize logging directory
    if let Some(ref mut logging) = config.logging
        && let Some(ref mut llm) = logging.llm
        && llm.log_dir.is_empty()
    {
        llm.log_dir = "logs/request_logs".to_string();
    }
}

/// 布尔 env 覆盖的宽容识别。
///
/// 委托 [`nemesis_utils::env_flag::parse_env_bool`]（BUG-20261122-027 单一
/// 真相源提升：值集 `true/false/t/f/1/0`（= Go `strconv.ParseBool` 全集，
/// 大小写不敏感）+ `yes/no/on/off`（项目宽容布尔惯例，同
/// `normalize_stream_value` 的出发点））。其余值返回 `None`——调用方保留
/// config 文件值并 warn。
fn parse_env_bool(v: &str) -> Option<bool> {
    nemesis_utils::env_flag::parse_env_bool(v)
}

/// Load embedded default config.
pub fn load_embedded_config() -> Result<Config> {
    info!("[Config] Loading embedded config");
    let defaults = get_embedded_defaults();
    if defaults.config.is_empty() {
        error!("[Config] Embedded default config not available");
        return Err(ConfigError::Validation(
            "embedded default config not available".into(),
        ));
    }
    let mut config: Config = serde_json::from_slice(&defaults.config).map_err(|e| {
        error!("[Config] Failed to parse embedded config: {}", e);
        e
    })?;
    config.post_process_for_compatibility();
    config.adjust_paths_for_environment();
    info!("[Config] Embedded config loaded successfully");
    Ok(config)
}

/// Create a fully populated Config with all sensible defaults.
pub fn default_config() -> Config {
    let ws = WorkspaceResolver::resolve(false)
        .join("workspace")
        .to_string_lossy()
        .to_string();
    Config {
        agents: AgentsConfig {
            discipline: DisciplineConfig::default(),
            prompt_system: default_prompt_system(),
            cache_warmer: CacheWarmerConfig::default(),
            claude_code_tool: ClaudeCodeToolConfig::default(),
            codex_tool: CodexToolConfig::default(),
            lsp_tool: LspToolConfig::default(),
            tool_doc_folding: ToolDocFoldingConfig::default(),
            subagent: SubagentConfig::default(),
            fs_watcher: FsWatcherConfig::default(),
            hidden_tools: Vec::new(),
            mcp_lazy_supply: false,
            roles: RolesConfig::default(),
            small_model: None,
            guardian_model: None,
            doom_loop_approval: false,
            image_downscale: true,
            // 工具结果统一 cap（serde 缺省 8000）——全字段初始化器补齐。
            tool_result_cap: default_tool_result_cap(),
            // 持续性预算（serde 缺省 2=旧常量行为；显式 0=不限 opt-in）
            // ——全字段初始化器补齐。
            turn_end_continues: default_turn_end_continues(),
            lease_enabled: true,
            codemode: CodeModeConfig::default(),
            delegate: DelegateToolConfig::default(),
            turn_wal: true,
            provider_stream_events: true,
            stream_concat_retry: true,
            profession_tool_fence: true,
            lazy_tool_schema: None,
            probe_effort_on_save: true,
            probe_effort_refresh_days: default_probe_effort_refresh_days(),
            executor_tool_timeout_secs: default_executor_tool_timeout_secs(),
            defaults: AgentDefaults {
                workspace: ws,
                // BUG-20261207-021：与出厂模板 config.default.json 同形（显式 true）。
                restrict_to_workspace: Some(true),
                llm: "zhipu/glm-4.7-flash".to_string(),
                max_tokens: nemesis_types::capability::DEFAULT_MAX_TOKENS,
                temperature: 0.7,
                // 单源：crate::default_max_tool_iterations()（2026-11-23 起 0=不限）。
                max_tool_iterations: crate::default_max_tool_iterations(),
                // concurrent_request_mode intentionally omitted — filled by
                // `..Default::default` → `default_concurrent_request_mode`
                // (single truth source; a stale "reject" literal lived here
                // until and silently outvoted the default fn).
                queue_size: 8,
                ..Default::default()
            },
            list: vec![],
            experts: ExpertsModeConfig::default(),
            skills_disabled: Vec::new(),
        },
        bindings: vec![],
        session: SessionConfig::default(),
        channels: ChannelsConfig {
            whatsapp: WhatsAppConfig {
                bridge_url: "ws://localhost:3001".to_string(),
                ..Default::default()
            },
            maixcam: MaixCamConfig {
                host: "0.0.0.0".to_string(),
                // 与 MaixCamConfig 类型缺省（8888）对齐——旧值 18790 与
                // gateway.port 出厂值撞号，maixcam 使能即绑定冲突
                // （BUG-20261107-015）。
                port: 8888,
                ..Default::default()
            },
            line: LineConfig {
                webhook_host: "0.0.0.0".to_string(),
                webhook_port: 18791,
                webhook_path: "/webhook/line".to_string(),
                ..Default::default()
            },
            onebot: OneBotConfig {
                ws_url: "ws://127.0.0.1:3001".to_string(),
                reconnect_interval: 5,
                ..Default::default()
            },
            web: WebChannelConfig {
                enabled: true,
                host: "0.0.0.0".to_string(),
                port: 8080,
                path: "/ws".to_string(),
                heartbeat_interval: 30,
                session_timeout: 3600,
                ..Default::default()
            },
            external: ExternalConfig {
                chat_id: "external:main".to_string(),
                sync_to: vec!["web".to_string()],
                ..Default::default()
            },
            ..Default::default()
        },
        model_list: vec![],
        gateway: GatewayConfig {
            host: "0.0.0.0".to_string(),
            port: 18790,
        },
        tools: ToolsConfig {
            hardware: HardwareToolsConfig::default(),
            web: WebToolsConfig {
                duckduckgo: DuckDuckGoConfig {
                    enabled: true,
                    max_results: 5,
                },
                brave: BraveConfig {
                    max_results: 5,
                    ..Default::default()
                },
                perplexity: PerplexityConfig {
                    max_results: 5,
                    ..Default::default()
                },
            },
            exec: ExecConfig {
                enable_deny_patterns: true,
                ..Default::default()
            },
            image_gen: ImageGenConfig::default(),
            message: MessageToolsConfig::default(),
            background_detach: false,
        },
        heartbeat: HeartbeatConfig {
            enabled: true,
            interval: 30,
        },
        devices: DevicesConfig {
            monitor_usb: true,
            ..Default::default()
        },
        logging: Some(LoggingConfig {
            llm: Some(LlmLogConfig {
                enabled: false,
                log_dir: "logs/request_logs".to_string(),
                detail_level: default_detail_level(),
                save_raw: false,
            }),
            general: None,
        }),
        security: Some(SecurityFlagConfig {
            enabled: false,
            ..Default::default()
        }),
        forge: Some(ForgeFlagConfig { enabled: false }),
        user_profile: None,
        cluster: None,
        memory: None,
        skills: None,
        mcp: None,
        executor: None,
        debug: None,
        board: None,
        usage: None,
        terminal: None,
        session_error: None,
        workflow: None,
        projects: None,
        bridge: None,
        ui: None,
        connectors: None,
        ziwei: None,
        health: None,
        logs: None,
        checkpoint: None,
        plugins: None,
        browser: None,
        goals: None,
        assets: None,
        cron: None,
    }
}
/// Load MCP configuration from a separate config.mcp.json file.
/// Three-tier fallback: file -> embedded default -> hardcoded default.
pub fn load_mcp_config(path: &Path) -> Result<McpConfig> {
    info!("[Config] Loading MCP config from: {:?}", path);
    if path.exists() {
        let content = nemesis_utils::fsutil::read_config_string(path).map_err(|e| {
            error!("[Config] Failed to read MCP config: {}", e);
            e
        })?;
        let cfg: McpConfig = serde_json::from_str(&content).map_err(|e| {
            error!("[Config] Failed to parse MCP config JSON: {}", e);
            e
        })?;
        info!("[Config] MCP config loaded from file");
        return Ok(cfg);
    }

    info!("[Config] MCP config file not found, trying embedded default");
    let defaults = get_embedded_defaults();
    if !defaults.mcp.is_empty()
        && let Ok(cfg) = serde_json::from_slice::<McpConfig>(&defaults.mcp)
    {
        info!("[Config] MCP config loaded from embedded default");
        return Ok(cfg);
    }

    info!("[Config] Using hardcoded default MCP config");
    Ok(McpConfig {
        enabled: false,
        servers: vec![],
        timeout: 30,
    })
}

/// Save MCP configuration to a separate config.mcp.json file.
pub fn save_mcp_config(path: &Path, cfg: &McpConfig) -> Result<()> {
    info!("[Config] Saving MCP config to: {:?}", path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            error!("[Config] Failed to create MCP config directory: {}", e);
            e
        })?;
    }
    let content = serde_json::to_string_pretty(cfg).map_err(|e| {
        error!("[Config] Failed to serialize MCP config: {}", e);
        e
    })?;
    // 统一原子写入；0600（unix）——子系统配置同样可能含凭据。
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), content.as_bytes(), 0o600).map_err(
        |e| {
            error!("[Config] Failed to write MCP config: {}", e);
            ConfigError::Io(std::io::Error::other(e))
        },
    )?;
    info!("[Config] MCP config saved successfully");
    Ok(())
}

/// 同步 MCP 主开关（主配置 config.json 的 `mcp.enabled`）——MCP 接入入口
/// 共用单一实现（CLI `mcp add` / Dashboard `mcp.server.add`：接入即启用）。
/// 返回是否实际翻转（false = 已同态或主配置缺席，不创建不重写）。
/// 形状闸 loud 拒绝且不改写：顶层非对象非 null（BUG-20261228-083）、
/// `mcp` 段非对象非 null（BUG-20261202-044）——下方 IndexMut 对此会 panic。
pub fn sync_mcp_master_switch(config_json_path: &Path, enabled: bool) -> Result<bool> {
    if !config_json_path.exists() {
        return Ok(false);
    }
    let mut cfg: serde_json::Value = serde_json::from_str(
        &nemesis_utils::fsutil::read_config_string(config_json_path)?,
    )?;
    if !cfg.is_object() && !cfg.is_null() {
        let shape = match cfg {
            serde_json::Value::Array(_) => "array",
            serde_json::Value::String(_) => "string",
            serde_json::Value::Number(_) => "number",
            _ => "boolean",
        };
        return Err(ConfigError::Validation(format!(
            "config.json 顶层必须是对象（当前为 {shape}）：请手工修正后再接入 MCP server"
        )));
    }
    if cfg
        .get("mcp")
        .and_then(|m| m.get("enabled"))
        .and_then(|v| v.as_bool())
        == Some(enabled)
    {
        return Ok(false); // already in desired state
    }
    if let Some(existing) = cfg.get("mcp")
        && !existing.is_object()
        && !existing.is_null()
    {
        return Err(ConfigError::Validation(format!(
            "config.json 的 mcp 段必须是对象（当前为 {}）：请手工修正后再接入 MCP server",
            existing
        )));
    }
    cfg["mcp"]["enabled"] = serde_json::Value::Bool(enabled);
    // 统一原子写入（mcp 总开关在主配置）。
    nemesis_utils::write_file_atomic(
        &config_json_path.to_string_lossy(),
        serde_json::to_string_pretty(&cfg)?.as_bytes(),
        0o600,
    )
    .map_err(|e| ConfigError::Io(std::io::Error::other(e)))?;
    info!(
        "[Config] Synced MCP master switch: config.json mcp.enabled = {}",
        enabled
    );
    Ok(true)
}

/// Load security configuration from config.security.json.
/// Three-tier fallback: file -> embedded default -> hardcoded default.
pub fn load_security_config(path: &Path) -> Result<SecurityConfig> {
    info!("[Config] Loading security config from: {:?}", path);
    if path.exists() {
        let content = nemesis_utils::fsutil::read_config_string(path).map_err(|e| {
            error!("[Config] Failed to read security config: {}", e);
            e
        })?;
        let value: serde_json::Value = serde_json::from_str(&content).map_err(|e| {
            error!("[Config] Failed to parse security config JSON: {}", e);
            e
        })?;
        // 形状闸（BUG-20261122-003，BUG-20261120-030 同族横扫补位）：
        // SecurityConfig 全字段带 default，`[]` 文档走 serde visit_seq 零
        // 元素臂 = 「全默认 SecurityConfig」合法值——用户限流规则/审计策略
        // 被静默无视，零诊断。配置文档唯一合法形状是 object，typed 解析前
        // loud 拒绝。语义单一真相源 = nemesis_utils::json_shape。
        if let Err(e) = nemesis_utils::json_shape::ensure_object(&value, "security config file") {
            error!("[Config] {}", e);
            return Err(ConfigError::Validation(e));
        }
        let cfg: SecurityConfig = serde_json::from_value(value).map_err(|e| {
            error!("[Config] Failed to parse security config JSON: {}", e);
            e
        })?;
        info!("[Config] Security config loaded from file");
        return Ok(cfg);
    }

    info!("[Config] Security config file not found, trying embedded default");
    let defaults = get_embedded_defaults();
    if !defaults.security.is_empty()
        && let Ok(cfg) = serde_json::from_slice::<SecurityConfig>(&defaults.security)
    {
        info!("[Config] Security config loaded from embedded default");
        return Ok(cfg);
    }

    info!("[Config] Using hardcoded default security config");
    Ok(SecurityConfig::default())
}

/// Save security configuration to config.security.json.
pub fn save_security_config(path: &Path, cfg: &SecurityConfig) -> Result<()> {
    info!("[Config] Saving security config to: {:?}", path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            error!("[Config] Failed to create security config directory: {}", e);
            e
        })?;
    }
    let content = serde_json::to_string_pretty(cfg).map_err(|e| {
        error!("[Config] Failed to serialize security config: {}", e);
        e
    })?;
    // 统一原子写入；0600（unix）——含 limits 规则与策略。
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), content.as_bytes(), 0o600).map_err(
        |e| {
            error!("[Config] Failed to write security config: {}", e);
            ConfigError::Io(std::io::Error::other(e))
        },
    )?;
    info!("[Config] Security config saved successfully");
    Ok(())
}

/// Load scanner configuration from config.scanner.json.
/// Three-tier fallback: file -> embedded default -> hardcoded default.
pub fn load_scanner_config(path: &Path) -> Result<ScannerFullConfig> {
    info!("[Config] Loading scanner config from: {:?}", path);
    if path.exists() {
        let content = nemesis_utils::fsutil::read_config_string(path).map_err(|e| {
            error!("[Config] Failed to read scanner config: {}", e);
            e
        })?;
        let value: serde_json::Value = serde_json::from_str(&content).map_err(|e| {
            error!("[Config] Failed to parse scanner config JSON: {}", e);
            e
        })?;
        // 形状闸（BUG-20261122-003 同族横扫补位）：ScannerFullConfig 全字段
        // 带 default，`[]` 文档走 visit_seq 零元素臂 = 「全默认」合法值——
        // 引擎清单被静默无视，零诊断。语义单一真相源 =
        // nemesis_utils::json_shape。
        if let Err(e) = nemesis_utils::json_shape::ensure_object(&value, "scanner config file") {
            error!("[Config] {}", e);
            return Err(ConfigError::Validation(e));
        }
        let cfg: ScannerFullConfig = serde_json::from_value(value).map_err(|e| {
            error!("[Config] Failed to parse scanner config JSON: {}", e);
            e
        })?;
        info!("[Config] Scanner config loaded from file");
        return Ok(cfg);
    }

    info!("[Config] Scanner config file not found, trying embedded default");
    let defaults = get_embedded_defaults();
    if !defaults.scanner.is_empty()
        && let Ok(cfg) = serde_json::from_slice::<ScannerFullConfig>(&defaults.scanner)
    {
        info!("[Config] Scanner config loaded from embedded default");
        return Ok(cfg);
    }

    info!("[Config] Using hardcoded default scanner config");
    Ok(ScannerFullConfig::default())
}

/// Save scanner configuration to config.scanner.json.
pub fn save_scanner_config(path: &Path, cfg: &ScannerFullConfig) -> Result<()> {
    info!("[Config] Saving scanner config to: {:?}", path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            error!("[Config] Failed to create scanner config directory: {}", e);
            e
        })?;
    }
    let content = serde_json::to_string_pretty(cfg).map_err(|e| {
        error!("[Config] Failed to serialize scanner config: {}", e);
        e
    })?;
    // 统一原子写入。
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), content.as_bytes(), 0o600).map_err(
        |e| {
            error!("[Config] Failed to write scanner config: {}", e);
            ConfigError::Io(std::io::Error::other(e))
        },
    )?;
    info!("[Config] Scanner config saved successfully");
    Ok(())
}

/// Load skills configuration from config.skills.json.
/// Three-tier fallback: file -> embedded default -> hardcoded default.
pub fn load_skills_config(path: &Path) -> Result<SkillsFullConfig> {
    info!("[Config] Loading skills config from: {:?}", path);
    if path.exists() {
        let content = nemesis_utils::fsutil::read_config_string(path).map_err(|e| {
            error!("[Config] Failed to read skills config: {}", e);
            e
        })?;
        let cfg: SkillsFullConfig = serde_json::from_str(&content).map_err(|e| {
            error!("[Config] Failed to parse skills config JSON: {}", e);
            e
        })?;
        info!("[Config] Skills config loaded from file");
        return Ok(cfg);
    }

    info!("[Config] Skills config file not found, trying embedded default");
    let defaults = get_embedded_defaults();
    if !defaults.skills.is_empty()
        && let Ok(cfg) = serde_json::from_slice::<SkillsFullConfig>(&defaults.skills)
    {
        info!("[Config] Skills config loaded from embedded default");
        return Ok(cfg);
    }

    info!("[Config] Using hardcoded default skills config");
    Ok(SkillsFullConfig::default())
}

/// Save skills configuration to config.skills.json.
pub fn save_skills_config(path: &Path, cfg: &SkillsFullConfig) -> Result<()> {
    info!("[Config] Saving skills config to: {:?}", path);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            error!("[Config] Failed to create skills config directory: {}", e);
            e
        })?;
    }
    let content = serde_json::to_string_pretty(cfg).map_err(|e| {
        error!("[Config] Failed to serialize skills config: {}", e);
        e
    })?;
    // 统一原子写入。
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), content.as_bytes(), 0o600).map_err(
        |e| {
            error!("[Config] Failed to write skills config: {}", e);
            ConfigError::Io(std::io::Error::other(e))
        },
    )?;
    info!("[Config] Skills config saved successfully");
    Ok(())
}

// ============================================================================
// Additional default value functions
// ============================================================================
/// Expand ~ in a path to the user's home directory.
/// Mirrors Go's `ExpandHome` function.
/// `~\` 反斜杠形态（Windows 手写惯例）与 `~/` 同判——
/// 此前只认 `~/`，与 nemesisbot/src/commands/log.rs 的本地 expand_tilde
/// （认 `~\`）分叉，同义两形态异判。`~\` 前两字节是 ASCII，`&path[2..]`
/// 切片安全（`~x` 无斜杠仍按字面量，多字节 panic 面与 paths::expand_home
/// 同源已封）。
pub fn expand_tilde(path: &str) -> PathBuf {
    expand_tilde_with_home(path, dirs::home_dir().as_deref())
}

/// [`expand_tilde`] 的 home 注入变体（逻辑本体，expand_tilde 薄委托；
/// BUG-20261218-002）：`~`/`~/`/`~\` 前缀 + home 在场才展开，home 缺席按
/// 原文返回。注入点服务于 nemesis-mcp 自引用闸 tilde 臂的回归测试——
/// dirs 6.0 Windows 走 SHGetKnownFolderPath 不读 USERPROFILE，env 操作
/// 无法重定向真实 home，测试经 Some(临时目录) 布形态、生产传
/// `dirs::home_dir().as_deref()`（与本函数内部同源）。
pub fn expand_tilde_with_home(path: &str, home: Option<&std::path::Path>) -> PathBuf {
    if (path.starts_with("~/") || path.starts_with("~\\") || path == "~")
        && let Some(home) = home
    {
        if path == "~" {
            return home.to_path_buf();
        }
        return home.join(&path[2..]);
    }
    PathBuf::from(path)
}

/// Workspace path resolver.
pub struct WorkspaceResolver;

impl WorkspaceResolver {
    /// Resolve workspace directory path.
    /// Priority: local_flag > env_var > auto_detect > default
    pub fn resolve(local: bool) -> PathBuf {
        if local {
            return PathBuf::from("./.nemesisbot");
        }

        // set-but-empty 视同 unset（BUG-20261117-047）：Go 蓝本 os.Getenv 对
        // unset 与 empty 同返回 ""（跳过走检测链），docker `-e VAR=` /
        // systemd `Environment=VAR=` 留下的空值不该把 home 变成 cwd 相对路径。
        if let Ok(home) = std::env::var("NEMESISBOT_HOME")
            && !home.is_empty()
        {
            // Expand ~ to user home, then append.nemesisbot (matching Go behavior)
            let expanded = expand_tilde(&home);
            return expanded.join(".nemesisbot");
        }

        // Auto-detect: if.nemesisbot exists in current directory
        let local_path = PathBuf::from("./.nemesisbot");
        if local_path.exists() {
            return local_path;
        }

        // Default: ~/.nemesisbot
        dirs::home_dir()
            .map(|h| h.join(".nemesisbot"))
            .unwrap_or(local_path)
    }

    /// Get the config file path within the workspace.
    pub fn config_path(workspace: &Path) -> PathBuf {
        workspace.join("config.json")
    }

    /// Ensure workspace directory exists.
    pub fn ensure_workspace(workspace: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(workspace)?;
        Ok(())
    }
}

/// Configuration loader.
pub struct ConfigLoader;

impl ConfigLoader {
    /// Load config from a file path.
    pub fn load_from_file(path: &Path) -> Result<Config> {
        let content = nemesis_utils::fsutil::read_config_string(path)?;
        let value: serde_json::Value = serde_json::from_str(&content)?;
        // 形状闸（BUG-20261122-003 横扫补位）：与 load_config 同洞同闸。
        // 本函数当前生产零调用（生产走 load_config / load_from_workspace，
        // 均已闸）；闸在此是同族统一，防未来接线时漏防。
        if let Err(e) = nemesis_utils::json_shape::ensure_object(&value, "config file") {
            return Err(ConfigError::Validation(e));
        }
        let config: Config = serde_json::from_value(value)?;
        Ok(config)
    }

    /// Load config from workspace directory.
    /// Three-tier fallback: file -> embedded default -> hardcoded default.
    /// Mirrors Go LoadConfig behavior.
    pub fn load_from_workspace(workspace: &Path) -> Result<Config> {
        let config_path = WorkspaceResolver::config_path(workspace);
        load_config(&config_path)
    }

    /// Save config to a file.
    pub fn save_to_file(config: &Config, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let content = serde_json::to_string_pretty(config)?;
        // 统一原子写入（与 save_config 同 0600）。
        nemesis_utils::write_file_atomic(&path.to_string_lossy(), content.as_bytes(), 0o600)
            .map_err(|e| ConfigError::Io(std::io::Error::other(e)))?;
        Ok(())
    }

    /// Save config to workspace.
    pub fn save_to_workspace(config: &Config, workspace: &Path) -> Result<()> {
        let config_path = WorkspaceResolver::config_path(workspace);
        Self::save_to_file(config, &config_path)
    }

    /// Load embedded default config (compile-time embedded).
    pub fn load_embedded_default() -> Result<Config> {
        let default_json = include_str!("../../../../nemesisbot/config/config.default.json");
        let config: Config =
            serde_json::from_str(default_json).unwrap_or_else(|_| Config::default());
        Ok(config)
    }
}

/// Get platform-specific security config filename.
/// On Linux: config.security.linux.json
/// On Windows: config.security.windows.json
/// On macOS: config.security.darwin.json
/// On other: config.security.other.json（BUG-20261125-049：此前返回
/// `config.security.json`，与 nemesisbot/config/ 模板清单（唯一 other 形态
/// 是 `config.security.other.json`）失配——`set_embedded_defaults_from_fs`
/// 在 other 平台按此名读模板必 Err，`get_platform_info` 的
/// `security_config` 字段亦虚报。
pub fn get_platform_security_config_filename() -> String {
    if cfg!(target_os = "linux") {
        "config.security.linux.json".to_string()
    } else if cfg!(target_os = "windows") {
        "config.security.windows.json".to_string()
    } else if cfg!(target_os = "macos") {
        "config.security.darwin.json".to_string()
    } else {
        "config.security.other.json".to_string()
    }
}

/// Get platform display name.
pub fn get_platform_display_name() -> String {
    if cfg!(target_os = "linux") {
        "Linux".to_string()
    } else if cfg!(target_os = "windows") {
        "Windows".to_string()
    } else if cfg!(target_os = "macos") {
        "macOS".to_string()
    } else {
        "Unknown".to_string()
    }
}

/// Get platform info as a JSON value.
pub fn get_platform_info() -> serde_json::Value {
    serde_json::json!({
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "family": std::env::consts::FAMILY,
        "display_name": get_platform_display_name(),
        "security_config": get_platform_security_config_filename(),
    })
}
