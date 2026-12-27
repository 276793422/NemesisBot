//! Config handler — get/save/set_field config.json + CORS commands.

use crate::handlers::require_home;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::path::PathBuf;

// 配置备份传输面（HTTP，2026-12-03 off 档批后补）——两个端点随 security
// feature 进出，与 export/import 同进退；axum 提取器仅在 gated 代码用到。
#[cfg(feature = "security")]
use axum::extract::{Query, State};
#[cfg(feature = "security")]
use axum::http::{HeaderMap, StatusCode};
#[cfg(feature = "security")]
use axum::response::{IntoResponse, Json};

pub struct ConfigHandler {
    _priv: (),
}

impl Default for ConfigHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigHandler {
    pub fn new() -> Self {
        Self { _priv: () }
    }
}

#[async_trait::async_trait]
impl ModuleHandler for ConfigHandler {
    fn module_name(&self) -> &str {
        "config"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "get",
            "save",
            "set_field",
            "cors.list",
            "cors.add",
            "cors.remove",
            "cors.toggle",
            // 配置备份导出导入（2026-12-02 off 档批，配置搬家/快照回放；
            // 与安全档位选择器同页——代码随 security feature 进出，IoT
            // 最小构建无 zip 依赖面）。
            #[cfg(feature = "security")]
            "export",
            #[cfg(feature = "security")]
            "import",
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
            "get" => self.get(home),
            "save" => {
                let data = data.ok_or("missing data")?;
                self.save(home, &data)
            }
            "set_field" => {
                let data = data.ok_or("missing data")?;
                let path = crate::handlers::get_str(&data, "path")?;
                let value = data
                    .get("value")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                self.set_field(home, &path, &value)
            }
            "cors.list" => self.cors_list(ctx),
            "cors.add" => {
                let data = data.ok_or("missing data")?;
                let origin = crate::handlers::get_str(&data, "origin")?;
                self.cors_add(ctx, &origin)
            }
            "cors.remove" => {
                let data = data.ok_or("missing data")?;
                let origin = crate::handlers::get_str(&data, "origin")?;
                self.cors_remove(ctx, &origin)
            }
            "cors.toggle" => {
                let data = data.ok_or("missing data")?;
                let enabled = data
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .ok_or("missing or invalid 'enabled' field")?;
                self.cors_toggle(ctx, enabled)
            }
            #[cfg(feature = "security")]
            "export" => {
                let data = data.ok_or("missing data")?;
                // BUG-20261208-057：export 全程同步盘 IO（白名单读 + zip 落盘
                // + sync_all），移出 async worker。
                let home = home.to_string();
                let workspace = crate::handlers::require_workspace(ctx)?.to_string();
                let version = ctx.state.version.clone();
                tokio::task::spawn_blocking(move || {
                    Self::export(&home, &workspace, &version, &data)
                })
                .await
                .map_err(|e| format!("config.export task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "import" => {
                let data = data.ok_or("missing data")?;
                // BUG-20261208-057：import 全程同步盘 IO（zip 解包 + 写前备份
                // + 落盘，全程持 std 写串行锁），整段移出 async worker。
                let home = home.to_string();
                let workspace = crate::handlers::require_workspace(ctx)?.to_string();
                tokio::task::spawn_blocking(move || Self::import(&home, &workspace, &data))
                    .await
                    .map_err(|e| format!("config.import task join failed: {e}"))?
            }
            _ => Err(format!("unknown command: config.{}", cmd)),
        }
    }
}

/// config.json 路径（home 下）。pub(crate)：skins handler 的 set_active
/// 写 `ui.skin` 复用同一装配（live 优先语义统一定义）。
pub(crate) fn config_path(home: &str) -> PathBuf {
    PathBuf::from(home).join("config.json")
}

pub(crate) fn load_config(home: &str) -> Result<nemesis_config::Config, String> {
    if let Some(cfg) = nemesis_config::load_live() {
        return Ok(cfg);
    }
    nemesis_config::load_config(&config_path(home))
        .map_err(|e| format!("failed to load config: {}", e))
}

/// config.json RMW 事务唯一入口（typed Config 视图）——写串行锁在函数内
/// 取得，罩「live 优先 load → 闭包改 → 落盘」全程；闭包返回 Err 不落盘
/// （abort 语义）。调用方结构上不可能忘锁：落盘原语要求传入锁 guard，
/// 裸组合 load+save 编译不过（同类横扫二期收口）。
/// 纪律：闭包内不得再调任何 update_* / [`nemesis_config::config_write_lock`]
/// （Mutex 非重入，嵌套即死锁）。
pub(crate) fn update_config<T>(
    home: &str,
    f: impl FnOnce(&mut nemesis_config::Config) -> Result<T, String>,
) -> Result<T, String> {
    update_config_with_store(home, nemesis_config::global().as_deref(), f)
}

/// [`update_config`] 的 store 注入形态（测试接缝；生产恒传
/// `nemesis_config::global().as_deref()`——`global()` 在测试/CLI 进程为
/// `None`，语义与磁盘 fallback 一致）。store 参数只进**写半边**
/// （persist 对账）；读侧恒磁盘直读（BUG-20261116-021）。
pub(crate) fn update_config_with_store<T>(
    home: &str,
    store: Option<&nemesis_config::ConfigStore>,
    f: impl FnOnce(&mut nemesis_config::Config) -> Result<T, String>,
) -> Result<T, String> {
    let _serial = nemesis_config::config_write_lock();
    // 读侧恒磁盘直读（BUG-20261116-021）：live 优先读在全局 store 在位时
    // 供的是启动时快照——跨进程写者（CLI `model set-tier` 等免重启工作流
    // 直接改盘）之后 store 内存无回读触发点（reload 只在自家写后调用），
    // typed 写会拿陈旧快照整档落盘，静默回退外部改动（无需窗口重叠）。
    // 磁盘直读的安全性：ConfigStore::update 持久化失败回滚内存
    // （BUG-20261114-041 不变量），进程内 memory==disk 恒成立——磁盘直读
    // 进程内等价、跨进程严格更安全；写半边 save_config_with_store 的
    // store 臂再把结果对账回内存（typed readers 继续鲜活）。
    let mut cfg = nemesis_config::load_config(&config_path(home))
        .map_err(|e| format!("failed to load config: {}", e))?;
    let out = f(&mut cfg)?;
    save_config_with_store(home, &mut cfg, store)?;
    Ok(out)
}

/// 读 config.json 为 RAW JSON（保留 typed `Config` 不建模的键——model_list
/// 条目上的 tier/size/real_name/context_window extras）。update_raw_config
/// 的读半边；单独 pub(crate) 供只读面（attribute editor）复用。
pub(crate) fn read_raw_config(home: &str) -> Result<serde_json::Value, String> {
    let path = config_path(home);
    let raw = nemesis_utils::fsutil::read_config_string(&path)
        .map_err(|e| format!("read config.json: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("invalid config.json: {e}"))
}

/// RAW JSON 落盘 + 进程全局 ConfigStore 对账（typed readers 走 load_live，
/// 不 reload 会一直供着落盘前快照）。update_raw_config 的写半边。
pub(crate) fn write_raw_config(home: &str, cfg: &serde_json::Value) -> Result<(), String> {
    let path = config_path(home);
    let out =
        serde_json::to_string_pretty(cfg).map_err(|e| format!("serialize config.json: {e}"))?;
    // 统一原子写入（config.json 含 API key）。
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), out.as_bytes(), 0o600)
        .map_err(|e| format!("write config.json: {e}"))?;
    if let Some(store) = nemesis_config::global() {
        store
            .reload()
            .map_err(|e| format!("reload live config store: {e}"))?;
    }
    Ok(())
}

/// config.json RMW 事务入口（raw JSON 视图）：model_list 等含未类型化
/// extras 的段必须保真回写——typed round-trip 会丢它们。锁语义同
/// [`update_config`]。
pub(crate) fn update_raw_config<T>(
    home: &str,
    f: impl FnOnce(&mut serde_json::Value) -> Result<T, String>,
) -> Result<T, String> {
    let _serial = nemesis_config::config_write_lock();
    let mut cfg = read_raw_config(home)?;
    let out = f(&mut cfg)?;
    write_raw_config(home, &cfg)?;
    Ok(out)
}

/// [`update_raw_config`] 的缺失容忍变体：config.json 不存在时从空对象起
/// （NotFound 以外读/解析失败仍 Err；语义对齐 update_json_file 家族的
/// 「文件缺失从空对象起」）。消费方：connectors.set_master（总闸——
/// 新装配态也允许一键落键，不因缺母版拒绝）。唯一消费方在 connectors
/// feature 闸后——helper 同闸，防最小 feature 集下 dead_code 警告。
#[cfg(feature = "connectors")]
pub(crate) fn update_raw_config_seeded<T>(
    home: &str,
    f: impl FnOnce(&mut serde_json::Value) -> Result<T, String>,
) -> Result<T, String> {
    let _serial = nemesis_config::config_write_lock();
    let mut cfg = match nemesis_utils::fsutil::read_config_string(config_path(home)) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("invalid config.json: {e}"))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(format!("read config.json: {e}")),
    };
    let out = f(&mut cfg)?;
    write_raw_config(home, &cfg)?;
    Ok(out)
}

/// 任意 JSON 配置家族文件的事务入口（config.cluster.json / config.forge.json /
/// registry.json 等，与 config.json 同族共用一把写串行锁）：锁罩「读→闭包改→
/// 原子写」全程；文件缺失从空对象起（seed 默认是闭包的事）；读/解析失败
/// = Err 不落盘。闭包 Err 不落盘（abort 语义）。
#[cfg(any(feature = "cluster", feature = "forge"))]
pub(crate) fn update_json_file<T>(
    path: &std::path::Path,
    f: impl FnOnce(&mut serde_json::Value) -> Result<T, String>,
) -> Result<T, String> {
    let _serial = nemesis_config::config_write_lock();
    let mut v = if path.exists() {
        let s = nemesis_utils::fsutil::read_config_string(path)
            .map_err(|e| format!("read {}: {e}", path.display()))?;
        serde_json::from_str(&s).map_err(|e| format!("parse {}: {e}", path.display()))?
    } else {
        serde_json::json!({})
    };
    let out = f(&mut v)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create config dir {}: {e}", parent.display()))?;
    }
    let content = serde_json::to_string_pretty(&v)
        .map_err(|e| format!("serialize {}: {e}", path.display()))?;
    // 统一原子写入（家族配置文件含 token/key 类敏感值）。
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), content.as_bytes(), 0o600)
        .map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// 配置备份导出导入（2026-12-02 off 档批；配置搬家 / 快照回放）。只搬配置
// 面，不搬数据：包内白名单 = home config.json + workspace/config/*.json +
// cluster/peers.toml + 人格四件套；包外 = memory/logs/sessions/board.db/
// uploads/vault/skills 等一切数据面（隐含——不在白名单就是不搬）。代码随
// `security` feature 进出（与安全总览页同进退；IoT 最小构建无 zip 面）。
// ---------------------------------------------------------------------------

/// redact 脱敏后的占位串（导入侧 marker：见 [`restore_redacted`]）。
#[cfg(feature = "security")]
const CONFIG_EXPORT_REDACTED_MARKER: &str = "__REDACTED__";

/// redact 敏感键词表（键名小写**子串**命中即脱敏；BUG-20261203-011：精确
/// 匹配漏 bot_token/app_secret/channel_access_token 等复合形态——出厂模板
/// 10 个通道凭据键全表外。语义对齐 api_handlers sanitize_map 同款子串
/// 词表；失败方向 = 多脱敏（marker 回导还原，无损），优于漏脱敏。
/// 非字符串值/空串不脱敏——max_tokens 等数字键零误伤）。
#[cfg(feature = "security")]
const CONFIG_EXPORT_SENSITIVE_KEYS: &[&str] =
    &["key", "token", "secret", "password", "auth", "credential"];

/// 人格四件套（include_persona=true 缺省进包；用户自己写的人设文本，
/// 无凭据概念，redact 不触碰）。
#[cfg(feature = "security")]
const CONFIG_EXPORT_PERSONA_FILES: &[&str] = &["IDENTITY.md", "SOUL.md", "USER.md", "AGENT.md"];

/// 导入单条目解压上限 16 MiB（配置面文件远小于此——超限=可疑载荷逐条
/// 拒绝，zip 炸弹不炸进程）；整包累计 64 MiB。
#[cfg(feature = "security")]
const CONFIG_IMPORT_ENTRY_CAP: usize = 16 * 1024 * 1024;
#[cfg(feature = "security")]
const CONFIG_IMPORT_TOTAL_CAP: usize = 64 * 1024 * 1024;

/// 包内条目 → 落盘目标的分类（导入白名单单一真相源；非变体条目 =
/// skipped 不致命）。
#[cfg(feature = "security")]
enum ImportEntryKind {
    /// `config.json` → `<home>/config.json`（live 配置，走 write_raw_config
    /// 对账 store）。
    HomeConfig,
    /// `workspace/...` → 相对 workspace 根落盘。
    Workspace(String),
}

/// 导入白名单分类：只认导出器产出的四种形态（config.json 根条目 /
/// workspace/config/ 单段 *.json / workspace/cluster/peers.toml /
/// workspace/<人格四件套>）。**先 [`reject_entry_name`] 后分类**——
/// traversal 在分类前就死。
#[cfg(feature = "security")]
fn classify_import_entry(name: &str) -> Option<ImportEntryKind> {
    if name == "config.json" {
        return Some(ImportEntryKind::HomeConfig);
    }
    if let Some(rest) = name.strip_prefix("workspace/config/") {
        // 单段文件名（拒嵌套目录伪装）；".json" 至少 6 字符
        if rest.len() > 5 && rest.ends_with(".json") && !rest.contains('/') {
            return Some(ImportEntryKind::Workspace(format!("config/{rest}")));
        }
        return None;
    }
    if name == "workspace/cluster/peers.toml" {
        return Some(ImportEntryKind::Workspace("cluster/peers.toml".into()));
    }
    for f in CONFIG_EXPORT_PERSONA_FILES {
        if name == format!("workspace/{f}") {
            return Some(ImportEntryKind::Workspace((*f).to_string()));
        }
    }
    None
}

/// zip 条目名安全闸（分类前第一道）：拒 Windows 反斜杠分隔 / 绝对形态 /
/// 盘符冒号 / `..` 段 / 空段 / Windows 保留设备名主干 / 尾随点空格组件。
/// 命中即 skipped（不炸整包——其余条目照常）。
#[cfg(feature = "security")]
fn reject_import_entry_name(name: &str) -> Option<String> {
    if name.contains('\\') {
        return Some("backslash in entry name".into());
    }
    if name.starts_with('/') {
        return Some("absolute entry name".into());
    }
    if name.contains(':') {
        return Some("colon in entry name (drive-letter form)".into());
    }
    if name.split('/').any(|seg| seg == "..") {
        return Some("path traversal segment".into());
    }
    if name.split('/').any(|seg| seg.is_empty()) {
        return Some("empty path segment".into());
    }
    // BUG-20261208-058：保留设备名主干（纯词法闸此前拦不住 CON/NUL——
    // 老系统写设备静默缺件、Win11 落真实文件；真相源 zip_util 跨平台一致拒绝）。
    // BUG-20261209-009：闭包直呼函数 → 冗余闭包（redundant_closure 门禁红）。
    if name
        .split('/')
        .any(nemesis_utils::zip_util::is_windows_reserved_stem)
    {
        return Some("windows reserved device name".into());
    }
    // BUG-20261218-017：尾随点/空格组件（Win32 剥尾随——`config.json.`
    // 与 `config.json` 同名；白名单精确匹配本就拦得住，此处给精确理由）。
    if name
        .split('/')
        .any(nemesis_utils::zip_util::has_windows_trailing_dot_or_space)
    {
        return Some("windows trailing dot or space".into());
    }
    None
}

/// 导出侧脱敏（递归；键名小写命中词表的非空字符串值 → marker 占位）。
/// 返回脱敏键数（响应投影 redacted_count）。
#[cfg(feature = "security")]
fn redact_json(v: &mut serde_json::Value) -> usize {
    match v {
        serde_json::Value::Object(map) => {
            let mut n = 0;
            for (k, val) in map.iter_mut() {
                let lower = k.to_lowercase();
                if matches!(val, serde_json::Value::String(s) if !s.is_empty())
                    && CONFIG_EXPORT_SENSITIVE_KEYS
                        .iter()
                        .any(|w| lower.contains(w))
                {
                    *val = serde_json::Value::String(CONFIG_EXPORT_REDACTED_MARKER.into());
                    n += 1;
                } else {
                    n += redact_json(val);
                }
            }
            n
        }
        serde_json::Value::Array(items) => items.iter_mut().map(redact_json).sum(),
        _ => 0,
    }
}

/// 导入侧 marker 还原规则：incoming 中的 marker 值 → 有存量真值则还原
/// 存量（redact 导出回导=密钥不丢）；无存量（新设备首次导入）→ 键摘除
/// （绝不把占位串当真值落盘）。返回摘除/还原消费的 marker 数（诚实计数，
/// 响应投影 redacted_markers_resolved）。
#[cfg(feature = "security")]
fn restore_redacted(
    incoming: &mut serde_json::Value,
    existing: Option<&serde_json::Value>,
) -> usize {
    let marker = serde_json::Value::String(CONFIG_EXPORT_REDACTED_MARKER.into());
    match (incoming, existing) {
        (serde_json::Value::Object(map), Some(serde_json::Value::Object(ex))) => {
            let mut n = 0usize;
            let mut to_remove: Vec<String> = Vec::new();
            for (k, val) in map.iter_mut() {
                if *val == marker {
                    match ex.get(k) {
                        Some(e) if *e != marker => {
                            // 还原 = marker 被存量真值顶替，同属「marker
                            // 被解决」——与摘除臂一起计数。
                            *val = e.clone();
                            n += 1;
                        }
                        _ => to_remove.push(k.clone()),
                    }
                } else {
                    n += restore_redacted(val, ex.get(k));
                }
            }
            n += to_remove.len();
            for k in to_remove {
                map.remove(&k);
            }
            n
        }
        (serde_json::Value::Object(map), None) => {
            let mut n = 0usize;
            let to_remove: Vec<String> = map
                .iter()
                .filter(|(_, v)| **v == marker)
                .map(|(k, _)| k.clone())
                .collect();
            n += to_remove.len();
            for k in &to_remove {
                map.remove(k);
            }
            for (_, val) in map.iter_mut() {
                n += restore_redacted(val, None);
            }
            n
        }
        (serde_json::Value::Array(items), Some(serde_json::Value::Array(ex))) => {
            let mut n = 0usize;
            for (i, iv) in items.iter_mut().enumerate() {
                // BUG-20261221-041：原实现按 `zip(ex.iter())` 下标配对且短路，
                // 两处破坏：①导入机与导出机数组（model_list 等）顺序/集合
                // 不同时，incoming 条目 i 的 marker 用 existing 条目 i 的真值
                // 还原——跨条目凭据错配（同族 BUG-20261114-007，本函数独立
                // 实现未吸取该教训）；②zip 短路：incoming 长于 existing 时
                // 尾部条目不被遍历，`__REDACTED__` 占位串原样落盘（违反本
                // 函数 doc「绝不把占位串当真值落盘」承诺）。改身份指纹配对
                // （restore_masked_named_fields 数组臂同源）：唯一命中用命中
                // 元素；零命中/歧义回落按下标（无重排的普通编辑行为不变）；
                // 越界（`get(i)` None）与非对象 existing 视同无存量 → 占位串
                // 按 doc 摘除，不落盘。
                let ex_i = existing
                    .and_then(|ev| crate::handlers::unique_fingerprint_match(ev, iv))
                    .or_else(|| ex.get(i))
                    .filter(|e| e.is_object());
                n += restore_redacted(iv, ex_i);
            }
            n
        }
        (serde_json::Value::Array(items), None) => {
            items.iter_mut().map(|iv| restore_redacted(iv, None)).sum()
        }
        _ => 0,
    }
}

/// 导入目标存在 → 先备份到 `<backup_root>/<zip 相对路径>`（fail-closed：
/// 备份失败中止导入——覆盖旧配置前必须先有退路）。
#[cfg(feature = "security")]
fn backup_existing_for_import(
    target: &std::path::Path,
    backup_root: &std::path::Path,
    zip_name: &str,
) -> Result<(), String> {
    if !target.exists() {
        return Ok(());
    }
    let dest = backup_root.join(zip_name);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create backup dir {}: {e}", parent.display()))?;
    }
    std::fs::copy(target, &dest)
        .map_err(|e| format!("backup {} -> {}: {e}", target.display(), dest.display()))?;
    Ok(())
}

/// 建父目录 + 原子写（非 config.json 目标共用；config.json 走
/// [`write_raw_config`] 拿 store 对账）。
#[cfg(feature = "security")]
fn write_import_target(target: &std::path::Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("create dir {}: {e}", parent.display()))?;
    }
    nemesis_utils::write_file_atomic(&target.to_string_lossy(), bytes, 0o600)
        .map_err(|e| format!("write {}: {e}", target.display()))
}

/// workspace/config 目录清单（条目流注入面）。BUG-20261227-076：条目
/// 错误静默丢 = 备份 zip 无声缺文件——导出是完备性合同面，读不到 ≠
/// 没有，loud 上抛（与 nemesis-webchat load_adapters 同族同治）。
/// 非 UTF-8 文件名跳过维持既有取舍（bot 写出的配置名恒 UTF-8，病态
/// 命名不值得炸整份导出）；只收 `.json`。
fn ws_config_names_in(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    dir: &std::path::Path,
) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for e in entries {
        let e = e.map_err(|err| {
            format!(
                "列配置目录 {}: {err}（导出清单不可信，拒绝出包）",
                dir.display()
            )
        })?;
        if e.path().is_file()
            && let Some(n) = e.file_name().to_str()
            && n.ends_with(".json")
        {
            names.push(n.to_string());
        }
    }
    Ok(names)
}

impl ConfigHandler {
    /// `config.export`：白名单收集 → （可选 redact）→ manifest + zip 落
    /// `<workspace>/logs/config_exports/config_export_<ts>.zip`。只搬配置
    /// 面不搬数据；read_dir 结果显式排序（顺序是平台实现细节）。
    #[cfg(feature = "security")]
    fn export(
        home: &str,
        workspace: &str,
        version: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let include_persona = data
            .get("include_persona")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let redact = data
            .get("redact")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // --- 白名单收集（存在才进包）---
        let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
        let home_cfg = std::path::Path::new(home).join("config.json");
        if home_cfg.is_file() {
            entries.push((
                "config.json".into(),
                std::fs::read(&home_cfg)
                    .map_err(|e| format!("read {}: {e}", home_cfg.display()))?,
            ));
        }
        let ws_cfg_dir = std::path::Path::new(workspace).join("config");
        if ws_cfg_dir.is_dir() {
            // BUG-20261227-076：条目错误 loud（备份完备性合同）。
            let mut names = ws_config_names_in(
                std::fs::read_dir(&ws_cfg_dir)
                    .map_err(|e| format!("read {}: {e}", ws_cfg_dir.display()))?,
                &ws_cfg_dir,
            )?;
            names.sort();
            for n in names {
                let p = ws_cfg_dir.join(&n);
                entries.push((
                    format!("workspace/config/{n}"),
                    std::fs::read(&p).map_err(|e| format!("read {}: {e}", p.display()))?,
                ));
            }
        }
        let peers = std::path::Path::new(workspace).join("cluster/peers.toml");
        if peers.is_file() {
            entries.push((
                "workspace/cluster/peers.toml".into(),
                std::fs::read(&peers).map_err(|e| format!("read {}: {e}", peers.display()))?,
            ));
        }
        if include_persona {
            for f in CONFIG_EXPORT_PERSONA_FILES {
                let p = std::path::Path::new(workspace).join(f);
                if p.is_file() {
                    entries.push((
                        format!("workspace/{f}"),
                        std::fs::read(&p).map_err(|e| format!("read {}: {e}", p.display()))?,
                    ));
                }
            }
        }
        if entries.is_empty() {
            return Err("nothing to export: no config files found".into());
        }

        // --- redact（只动 JSON 面）---
        let mut redacted_count = 0usize;
        if redact {
            for (name, bytes) in entries.iter_mut() {
                if !name.ends_with(".json") {
                    continue;
                }
                let Ok(mut v) = serde_json::from_slice::<serde_json::Value>(bytes) else {
                    continue;
                };
                redacted_count += redact_json(&mut v);
                *bytes = serde_json::to_vec_pretty(&v)
                    .map_err(|e| format!("serialize redacted {name}: {e}"))?;
            }
        }

        // manifest（导出期档位供导入侧展示）
        let raw = read_raw_config(home).ok();
        let (level, _) = nemesis_config::resolve_security_level_checked(raw.as_ref());
        let manifest = serde_json::json!({
            "created_at": chrono::Utc::now().to_rfc3339(),
            "app_version": version,
            "level": level.as_str(),
            "redacted": redact,
            "files": entries
                .iter()
                .map(|(n, b)| serde_json::json!({ "path": n, "bytes": b.len() }))
                .collect::<Vec<_>>(),
        });

        // --- 写 zip（finish 落盘错误显式化 + sync_all——persona 备份同款
        // 纪律：缓冲残尾被 drop 静默吞掉 = 截断包比没有更糟）---
        let ts = chrono::Utc::now().format("%Y%m%d_%H%M%S_%3f");
        let file_name = format!("config_export_{ts}.zip");
        let out_dir = std::path::Path::new(workspace).join("logs/config_exports");
        std::fs::create_dir_all(&out_dir)
            .map_err(|e| format!("create {}: {e}", out_dir.display()))?;
        let out_path = out_dir.join(&file_name);
        let file = std::fs::File::create(&out_path)
            .map_err(|e| format!("create {}: {e}", out_path.display()))?;
        let mut zw = zip::ZipWriter::new(std::io::BufWriter::new(file));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        let mut write_entry = |name: &str, bytes: &[u8]| -> Result<(), String> {
            zw.start_file(name, options)
                .map_err(|e| format!("zip entry {name}: {e}"))?;
            std::io::Write::write_all(&mut zw, bytes)
                .map_err(|e| format!("zip entry {name}: {e}"))?;
            Ok(())
        };
        let manifest_bytes =
            serde_json::to_vec_pretty(&manifest).map_err(|e| format!("serialize manifest: {e}"))?;
        write_entry("manifest.json", &manifest_bytes)?;
        for (name, bytes) in &entries {
            write_entry(name, bytes)?;
        }
        zw.finish()
            .map_err(|e| format!("finish export zip: {e}"))?
            .into_inner()
            .map_err(|e| format!("flush export zip: {}", e.into_error()))?
            .sync_all()
            .map_err(|e| format!("sync export zip: {e}"))?;
        tracing::info!(
            "[Config] config backup exported: {} ({} files, redacted={} count={})",
            out_path.display(),
            entries.len(),
            redact,
            redacted_count
        );
        Ok(Some(serde_json::json!({
            "saved": out_path.to_string_lossy(),
            "file_name": file_name,
            "files": entries.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            "redacted": redact,
            "redacted_count": redacted_count,
            "level": level.as_str(),
        })))
    }

    /// `config.import {path}`：路径 = 绝对路径，或 config_exports 目录下的
    /// 文件名（导出默认落点回导零路径输入）。白名单解包 + 写前备份 +
    /// marker 还原 + store 对账。全程持 config 写串行锁（与并发写者互斥）。
    #[cfg(feature = "security")]
    fn import(
        home: &str,
        workspace: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let raw_path = data
            .get("path")
            .and_then(|v| v.as_str())
            .ok_or("missing path")?;
        let zip_path = {
            let p = std::path::Path::new(raw_path);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                std::path::Path::new(workspace)
                    .join("logs/config_exports")
                    .join(raw_path)
            }
        };
        if !zip_path.is_file() {
            return Err(format!("zip not found: {}", zip_path.display()));
        }
        let file = std::fs::File::open(&zip_path)
            .map_err(|e| format!("open {}: {e}", zip_path.display()))?;
        let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file))
            .map_err(|e| format!("invalid zip {}: {e}", zip_path.display()))?;

        let _serial = nemesis_config::config_write_lock();
        let ts = chrono::Utc::now().format("%Y%m%d_%H%M%S_%3f");
        let backup_root = std::path::Path::new(workspace)
            .join("logs/config_imports")
            .join(format!("{ts}_backup"));

        let mut imported: Vec<String> = Vec::new();
        let mut skipped: Vec<serde_json::Value> = Vec::new();
        let mut markers_resolved = 0usize;
        let mut total_bytes = 0usize;
        let mut manifest_level: Option<String> = None;

        for i in 0..archive.len() {
            let mut entry = archive
                .by_index(i)
                .map_err(|e| format!("zip entry {i} unreadable: {e}"))?;
            // zip 9：条目名解码可失败（skins 同款容错——逐条 skipped 不炸包）
            let name = match entry.name() {
                Ok(n) => n.to_string(),
                Err(e) => {
                    skipped.push(serde_json::json!({
                        "path": format!("entry #{i}"),
                        "reason": format!("undecodable name: {e}"),
                    }));
                    continue;
                }
            };
            if entry.is_dir() {
                continue;
            }
            if let Some(reason) = reject_import_entry_name(&name) {
                skipped.push(serde_json::json!({ "path": name, "reason": reason }));
                continue;
            }
            if name == "manifest.json" {
                // 元数据条目：读 level 供响应展示，不落盘
                if let Some(v) =
                    nemesis_utils::zip_util::read_entry_capped(&mut entry, CONFIG_IMPORT_ENTRY_CAP)
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
                {
                    manifest_level = v.get("level").and_then(|x| x.as_str()).map(String::from);
                }
                continue;
            }
            let Some(kind) = classify_import_entry(&name) else {
                skipped.push(serde_json::json!({
                    "path": name,
                    "reason": "not in import whitelist",
                }));
                continue;
            };
            let bytes = match nemesis_utils::zip_util::read_entry_capped(
                &mut entry,
                CONFIG_IMPORT_ENTRY_CAP,
            ) {
                Ok(b) => b,
                Err(e) => {
                    skipped.push(serde_json::json!({
                        "path": name,
                        "reason": format!("entry unreadable/oversized: {e}"),
                    }));
                    continue;
                }
            };
            total_bytes += bytes.len();
            if total_bytes > CONFIG_IMPORT_TOTAL_CAP {
                // 诚实现场：检查是逐条进行的——本条之前的白名单条目已经
                // backup+write 完成，「nothing was written」字面为假。
                return Err(format!(
                    "zip payload exceeds {} MiB total cap (import aborted; \
                     {} earlier entries already imported — backups in {})",
                    CONFIG_IMPORT_TOTAL_CAP / (1024 * 1024),
                    imported.len(),
                    backup_root.display()
                ));
            }

            match &kind {
                ImportEntryKind::HomeConfig => {
                    let target = std::path::Path::new(home).join("config.json");
                    backup_existing_for_import(&target, &backup_root, &name)?;
                    let mut incoming: serde_json::Value = serde_json::from_slice(&bytes)
                        .map_err(|e| format!("entry {name} is not valid JSON: {e}"))?;
                    let existing = read_raw_config(home).ok();
                    markers_resolved += restore_redacted(&mut incoming, existing.as_ref());
                    write_raw_config(home, &incoming)?;
                }
                ImportEntryKind::Workspace(rel) => {
                    let target = std::path::Path::new(workspace).join(rel);
                    backup_existing_for_import(&target, &backup_root, &name)?;
                    if name.ends_with(".json") {
                        let mut incoming: serde_json::Value = serde_json::from_slice(&bytes)
                            .map_err(|e| format!("entry {name} is not valid JSON: {e}"))?;
                        let existing: Option<serde_json::Value> = std::fs::read_to_string(&target)
                            .ok()
                            .and_then(|s| serde_json::from_str(&s).ok());
                        markers_resolved += restore_redacted(&mut incoming, existing.as_ref());
                        let out = serde_json::to_vec_pretty(&incoming)
                            .map_err(|e| format!("serialize {name}: {e}"))?;
                        write_import_target(&target, &out)?;
                    } else {
                        write_import_target(&target, &bytes)?;
                    }
                }
            }
            imported.push(name);
        }

        tracing::info!(
            "[Config] config backup imported: {} ({} files, {} skipped, {} markers resolved)",
            zip_path.display(),
            imported.len(),
            skipped.len(),
            markers_resolved
        );
        Ok(Some(serde_json::json!({
            "imported": imported,
            "skipped": skipped,
            "backup_dir": backup_root.to_string_lossy(),
            "redacted_markers_resolved": markers_resolved,
            "level": manifest_level,
            "note": "restart the agent or gateway to apply imported config",
        })))
    }
}

// ---------------------------------------------------------------------------
// 配置备份传输面（HTTP，2026-12-03 off 档批后补）：备份 zip 上传
// （config.import 的浏览器通道）+ 导出包下载。WSAPI import 本就收绝对路径，
// 两个端点只做「字节进出」——白名单 / 条目 cap / marker 还原等校验真相源
// 仍在 WSAPI `config.import` 侧，上传面不重复解包验证（只做传输层门槛）。
// ---------------------------------------------------------------------------

/// 上传 zip 载荷上限 = 导入整包累计上限同一真相源（[`CONFIG_IMPORT_TOTAL_CAP`]，
/// 超过它导入必拒，上传面先一步拒绝给明确文案）。
#[cfg(feature = "security")]
pub const CONFIG_ZIP_MAX_BYTES: usize = CONFIG_IMPORT_TOTAL_CAP;

/// 路由层 body 硬上限：载荷上限 + 1 MiB 余量（超限 axum 直接 413，不把
/// 字节读进内存；/api/upload/image 同款余量纪律）。
#[cfg(feature = "security")]
pub const CONFIG_ZIP_BODY_LIMIT_BYTES: usize = CONFIG_ZIP_MAX_BYTES + 1024 * 1024;

/// HTTP 端点的 workspace 解析：AppState 注入优先（生产 = gateway 装配的
/// `<home>/workspace`，恒 Some）；缺席回落 PathManager 单例（测试可经
/// AppState 注入隔离目录，无需重定向全局单例）。
#[cfg(feature = "security")]
fn transfer_workspace(state: &crate::api_handlers::AppState) -> PathBuf {
    state
        .workspace
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(|| nemesis_path::default_path_manager().workspace())
}

/// `POST /api/upload/config-zip?name=<原始文件名>` — 配置备份 zip 上传
/// （`config.import` 的浏览器通道，off 档批后补）。校验序（任一失败不落盘）：
/// 1. `X-Auth-Token`（与 /api/upload/image 同约定，空 token 配置 = 鉴权可选）；
/// 2. `?name=` 以 `.zip` 结尾（协议门——落盘名服务端生成，原文件名不保留）；
/// 3. ≤ [`CONFIG_ZIP_MAX_BYTES`]（= 导入整包 cap，超它导入必拒）；
/// 4. ZIP magic `PK\x03\x04`（防文本伪装；深校验——白名单/条目 cap/穿越
///    拒绝——在 `config.import` 解包时做，上传面不做重复验证）。
///
/// 落 `<workspace>/uploads/`（temp 语义：未导入的孤儿包由既有 7 天 TTL
/// 清扫兜底回收；导入即时消费不留存依赖）。返回 `{id, path, size}`——
/// `path` 是绝对路径，直接喂 WSAPI `config.import {path}`。
#[cfg(feature = "security")]
pub async fn handle_config_zip_upload(
    State(state): State<std::sync::Arc<crate::api_handlers::AppState>>,
    headers: HeaderMap,
    Query(params): Query<std::collections::HashMap<String, String>>,
    body: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    // 1) Dashboard 鉴权。
    let token = headers
        .get("X-Auth-Token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !crate::api_handlers::verify_token(token, &state.auth_token) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        ));
    }

    // 2) 协议门：.zip 扩展名。
    let name = params.get("name").cloned().unwrap_or_default();
    if !name.to_ascii_lowercase().ends_with(".zip") {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "unsupported_extension",
                "message": format!("仅支持 .zip 配置包（收到 name={:?}）", name),
            })),
        ));
    }

    // 3) 大小上限（= 导入整包 cap，超它导入必拒）。
    if body.len() > CONFIG_ZIP_MAX_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(serde_json::json!({
                "error": "too_large",
                "message": format!(
                    "配置包超过 {} MiB 上限（{} 字节）",
                    CONFIG_ZIP_MAX_BYTES / (1024 * 1024),
                    body.len()
                ),
                "size": body.len(),
            })),
        ));
    }

    // 4) ZIP magic（防文本伪装；导出器产出的包恒以此开头）。
    if !body.starts_with(b"PK\x03\x04") {
        return Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(serde_json::json!({
                "error": "not_a_zip",
                "message": "文件内容不是 zip 包（magic byte 校验失败）",
            })),
        ));
    }

    // 落盘：uploads/cfg_{millis}_{seq:04x}.zip（写后关 fd 即落盘；同毫秒
    // 并发上传用进程内原子序号防互覆——image upload 同款）。
    // BUG-20261208-057：mkdir+写盘移出 async worker（image upload 同款纪律）。
    let workspace = transfer_workspace(&state);
    let uploads_dir = nemesis_path::resolve_uploads_dir_in_workspace(&workspace);
    static CONFIG_ZIP_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = CONFIG_ZIP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id = format!(
        "cfg_{}_{:04x}.zip",
        chrono::Utc::now().timestamp_millis(),
        seq & 0xffff
    );
    let dest = uploads_dir.join(&id);
    let body_len = body.len();
    let dest = tokio::task::spawn_blocking(
        move || -> Result<PathBuf, (StatusCode, Json<serde_json::Value>)> {
            std::fs::create_dir_all(&uploads_dir).map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": "upload_dir_create_failed",
                        "message": format!("创建 uploads 目录失败: {}", e),
                    })),
                )
            })?;
            std::fs::write(&dest, &body).map_err(|e| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({
                        "error": "write_failed",
                        "message": format!("写入上传文件失败: {}", e),
                    })),
                )
            })?;
            Ok(dest)
        },
    )
    .await
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({
                "error": "upload_task_failed",
                "message": format!("上传落盘任务失败: {}", e),
            })),
        )
    })??;

    tracing::info!(
        file = %dest.display(),
        size = body_len,
        "[Config] config backup zip stored (pending import)"
    );

    Ok(Json(serde_json::json!({
        "id": id,
        "path": dest.to_string_lossy(),
        "size": body_len,
    })))
}

/// `GET /api/config/export/download?name=<file_name>` — 导出包下载
/// （`config.export` 落盘产物取回浏览器）。name 白名单：裸单段文件名 +
/// `config_export_` 前缀 + `.zip` 后缀，且不含分隔符 / `..` / 盘符冒号——
/// 解析恒在服务端管理的 `<workspace>/logs/config_exports/` 内，穿越面在
/// 参数闸就死。响应头形态与 SDK zip 下载同款（attachment + no-store）。
#[cfg(feature = "security")]
pub async fn handle_config_export_download(
    State(state): State<std::sync::Arc<crate::api_handlers::AppState>>,
    headers: HeaderMap,
    Query(params): Query<std::collections::HashMap<String, String>>,
) -> axum::response::Response {
    let token = headers
        .get("X-Auth-Token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !crate::api_handlers::verify_token(token, &state.auth_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        )
            .into_response();
    }

    let raw = params.get("name").map(|s| s.trim()).unwrap_or("");
    let bad = raw.is_empty()
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains("..")
        || raw.contains(':')
        || !raw.starts_with("config_export_")
        || !raw.ends_with(".zip");
    if bad {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "bad_name",
                "message": "仅支持 config_exports 目录下的 config_export_*.zip 文件名",
            })),
        )
            .into_response();
    }

    let workspace = transfer_workspace(&state);
    let path = workspace.join("logs").join("config_exports").join(raw);
    // BUG-20261208-057：zip 读取移出 async worker（导出包可达导入整包上限）。
    let read_path = path.clone();
    let bytes = match tokio::task::spawn_blocking(move || std::fs::read(&read_path)).await {
        Ok(Ok(b)) => b,
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({
                    "error": "not_found",
                    "message": format!("导出包不存在: {}", raw),
                })),
            )
                .into_response();
        }
        Ok(Err(e)) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": "read_failed",
                    "message": format!("读取导出包失败: {}", e),
                })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({
                    "error": "read_task_failed",
                    "message": format!("读取导出包任务失败: {}", e),
                })),
            )
                .into_response();
        }
    };

    tracing::info!(
        file = %path.display(),
        size = bytes.len(),
        "[Config] config backup zip downloaded"
    );

    (
        StatusCode::OK,
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/zip".to_string(),
            ),
            (
                axum::http::header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{raw}\""),
            ),
            (axum::http::header::CACHE_CONTROL, "no-store".to_string()),
        ],
        bytes,
    )
        .into_response()
}

/// config.json typed 落盘原语（事务内写半边，BUG-20261116-021）：
/// **要求调用方已持有写串行锁**——唯一调用方 [`update_config_with_store`]
/// 在事务入口内取锁。`Some(store)` = `ConfigStore::update`（内存+盘一起
/// 落，save_live 同语义——磁盘直读的结果对账回 store，typed readers 继续
/// 鲜活）；`None`（测试/CLI 进程，无全局 store）= 磁盘直写。
/// （旧 guard 作参数的 `save_config_to_disk` proof-of-lock 形态随逃逸臂
/// 收口成事务后零调用方，已删——blessed 入口收敛为 update_* 事务。）
pub(crate) fn save_config_with_store(
    home: &str,
    config: &mut nemesis_config::Config,
    store: Option<&nemesis_config::ConfigStore>,
) -> Result<(), String> {
    if let Some(store) = store {
        return store
            .update(|c| *c = config.clone())
            .map_err(|e| format!("failed to save config: {}", e));
    }
    nemesis_config::save_config(&config_path(home), config)
        .map_err(|e| format!("failed to save config: {}", e))
}

impl ConfigHandler {
    fn get(&self, home: &str) -> Result<Option<serde_json::Value>, String> {
        let config = load_config(home)?;
        let mut json = serde_json::to_value(&config)
            .map_err(|e| format!("failed to serialize config: {}", e))?;
        // Mask sensitive fields
        sanitize_config(&mut json);
        Ok(Some(json))
    }

    fn save(
        &self,
        home: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        // 形状闸：`[]` 走 visit_seq 零元素臂 = 全默认合法值，round-trip 闸
        // （空数组零叶子无丢失）也拦不住——先 loud 拒绝非 object 文档
        //（BUG-20261120-027：不拦则整档配置静默重置为出厂默认）。
        crate::handlers::require_object(data, "config")?;
        // 编辑器整档保存语义：闭包整体替换（锁在 update_config 内）。
        // get 响应是脱敏形态（api_key/token 等掩码为 `****` 串）：UI 回存
        // 时掩码值必须还原为存量原值，绝不落盘掩码——channels.save 同款
        // 纪律，且在锁内做（杜绝与并发写之间的丢更新）。漏接实证
        // 编辑器原样保存把 model_list[].api_key 覆盖成
        // '****'，真 key 丢失。
        update_config(home, |config| {
            let existing = serde_json::to_value(&*config)
                .map_err(|e| format!("failed to serialize existing config: {}", e))?;
            let mut incoming = data.clone();
            crate::handlers::restore_masked_named_fields(&mut incoming, &existing)?;
            *config = serde_json::from_value(incoming.clone())
                .map_err(|e| format!("invalid config data: {}", e))?;
            // 与 set_field 同款 round-trip 校验（整档版）：typed reparse 会静默
            // 忽略未建模键（serde 默认丢弃未知字段），曾出现「保存成功」但键蒸
            // 发的静默丢数据。这里对 incoming 递归收集「信息承载叶子」在回读中
            // 的丢失/归一——空值叶子豁免（typed config 大量 skip_serializing_if
            // 空段，空值消失是无损语义）。有丢失 = loud 拒绝、闭包 Err 不落盘。
            let reserialized = serde_json::to_value(&*config)
                .map_err(|e| format!("failed to serialize config: {}", e))?;
            let dropped = collect_dropped_paths(&incoming, &reserialized);
            if !dropped.is_empty() {
                let shown = dropped
                    .iter()
                    .take(10)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ");
                let more = if dropped.len() > 10 {
                    format!(" (+{} more)", dropped.len() - 10)
                } else {
                    String::new()
                };
                return Err(format!(
                    "{} config key(s) would be silently dropped by the typed config: {}{}; \
                     use config.set_field per key, or extend the typed model first",
                    dropped.len(),
                    shown,
                    more
                ));
            }
            Ok(())
        })?;
        Ok(Some(serde_json::json!({ "saved": true })))
    }

    fn set_field(
        &self,
        home: &str,
        path: &str,
        value: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        update_config(home, |config| {
            let mut json = serde_json::to_value(&*config)
                .map_err(|e| format!("failed to serialize config: {}", e))?;

            set_json_path(&mut json, path, value.clone())?;

            *config = serde_json::from_value(json)
                .map_err(|e| format!("invalid config after field update: {}", e))?;

            // Typed reparse silently drops unknown keys (serde ignores unrecognized
            // fields). Verify the field survived the round-trip before claiming
            // success — otherwise an unknown path would answer `updated:true` while
            // persisting nothing (真机验收发现的诚实性缺口， loud 拒绝要求).
            let reserialized = serde_json::to_value(&*config)
                .map_err(|e| format!("failed to serialize config: {}", e))?;
            match json_path_get(&reserialized, path) {
                None if !subtree_has_payload(value) => {
                    // skip_serializing_if 字段（projects.instruction_trust /
                    // agents.lazy_tool_schema / security 策略串 / model extras
                    // 空表等）写「无载荷值」（""/null/false/{}/[]）后回读键
                    // 消失 = typed 缺省持久化形态（未配置 = 落消费方缺省），
                    // 不是未知键——与 config.save 的 subtree_has_payload 豁免
                    // 同款无损语义（BUG-20261120-026：SettingsView「默认」
                    // 选项 value="" 被误报 unknown config field，isolated
                    // 无法经 UI 切回默认）。
                }
                None => return Err(format!("unknown config field: {}", path)),
                Some(actual) if actual != value && !numeric_normalized_equal(actual, value) => {
                    return Err(format!(
                        "config field {} did not round-trip (value rejected or normalized)",
                        path
                    ));
                }
                _ => {}
            }
            Ok(())
        })?;
        Ok(Some(serde_json::json!({ "updated": true, "path": path })))
    }

    /// CORS manager 句柄取用：None = gateway 未注入（headless/relay/测试
    /// 装配）→ 诚实报错，不惰性创建（默认 cors.json 只由 CLI `cors add`
    /// 落盘，WSAPI 面保持与 restrictive 启动态一致）。
    fn cors_manager(
        ctx: &RequestContext,
    ) -> Result<std::sync::Arc<crate::cors::CORSManager>, String> {
        ctx.state
            .cors_manager
            .clone()
            .ok_or_else(|| "CORS manager not connected (gateway did not inject)".to_string())
    }

    /// 生效语义：CorsLayer 是 gateway 启动时静态构建，这里的写盘改动
    /// **重启后生效**（与 CLI `cors` 子命令同语义）。
    fn cors_list(&self, ctx: &RequestContext) -> Result<Option<serde_json::Value>, String> {
        let mgr = Self::cors_manager(ctx)?;
        let cfg = mgr.config();
        Ok(Some(serde_json::json!({
            "origins": mgr.list_origins(),
            "allowed_origins": cfg.allowed_origins,
            "allowed_methods": cfg.allowed_methods,
            "allowed_headers": cfg.allowed_headers,
            "allow_credentials": cfg.allow_credentials,
            "max_age": cfg.max_age,
            "allow_localhost": cfg.allow_localhost,
            "development_mode": cfg.development_mode,
            "allowed_cdn_domains": cfg.allowed_cdn_domains,
            "allow_no_origin": cfg.allow_no_origin,
        })))
    }

    fn cors_add(
        &self,
        ctx: &RequestContext,
        origin: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        // 校验镜像 CLI `cors add`（commands/cors.rs）：非 CDN 形态必须带
        // scheme 前缀。
        if !origin.starts_with("http://") && !origin.starts_with("https://") {
            return Err(format!(
                "Invalid origin URL '{}'. Must start with http:// or https://",
                origin
            ));
        }
        let mgr = Self::cors_manager(ctx)?;
        mgr.add_origin(origin)
            .map_err(|e| format!("failed to add origin: {}", e))?;
        // 生效时机诚实化（BUG-20261121-004）：CorsLayer 启动时静态构建，
        // 写盘改动需重启 gateway——调用方不能从 added:true 误推热生效。
        Ok(Some(
            serde_json::json!({ "added": true, "origin": origin, "note": "restart gateway to take effect" }),
        ))
    }

    fn cors_remove(
        &self,
        ctx: &RequestContext,
        origin: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let mgr = Self::cors_manager(ctx)?;
        mgr.remove_origin(origin)
            .map_err(|e| format!("failed to remove origin: {}", e))?;
        Ok(Some(
            serde_json::json!({ "removed": true, "origin": origin, "note": "restart gateway to take effect" }),
        ))
    }

    fn cors_toggle(
        &self,
        ctx: &RequestContext,
        enabled: bool,
    ) -> Result<Option<serde_json::Value>, String> {
        let mgr = Self::cors_manager(ctx)?;
        mgr.set_development_mode(enabled)
            .map_err(|e| format!("failed to set development mode: {}", e))?;
        Ok(Some(
            serde_json::json!({ "toggled": true, "development_mode": enabled, "note": "restart gateway to take effect" }),
        ))
    }
}

/// Mask sensitive fields in a config JSON object.
fn sanitize_config(json: &mut serde_json::Value) {
    if let Some(obj) = json.as_object_mut() {
        for (key, value) in obj.iter_mut() {
            if crate::handlers::is_sensitive_field(key) {
                if let Some(s) = value.as_str()
                    && !s.is_empty()
                {
                    *value = serde_json::Value::String(crate::handlers::mask_sensitive(s));
                }
            } else {
                sanitize_config(value);
            }
        }
    } else if let Some(arr) = json.as_array_mut() {
        for item in arr.iter_mut() {
            sanitize_config(item);
        }
    }
}

/// Set a value at a dot-separated path in a JSON object. Array segments are
/// addressed by numeric index (e.g. `model_list.0.api_key`); out-of-bounds
/// indices are a loud error (no append semantics).
fn set_json_path(
    json: &mut serde_json::Value,
    path: &str,
    value: serde_json::Value,
) -> Result<(), String> {
    if path.is_empty() {
        return Err("empty path".to_string());
    }
    let parts: Vec<&str> = path.split('.').collect();
    let last = parts.len() - 1;
    let mut current = json;
    for (i, part) in parts.iter().enumerate() {
        // 数组节点：段必须解析为 usize 下标，越界显式报错。
        if current.is_array() {
            let idx: usize = part.parse().map_err(|_| {
                format!("path segment `{part}` is not a valid array index ({path})")
            })?;
            if current.get(idx).is_none() {
                return Err(format!("array index out of bounds: {path}"));
            }
            if i == last {
                current[idx] = value;
                return Ok(());
            }
            current = &mut current[idx];
            continue;
        }
        // 父节点是 scalar（bool/string/number）时，
        // serde_json IndexMut 对非 object 键访问直接 panic——路径拼错/
        // 类型撞上（如 `…enabled.x`）会崩掉 WS handler 任务。显式检查，
        // loud Err 替代 panic（Null 保留 auto-vivify 语义）。
        if !current.is_object() && !current.is_null() {
            return Err(format!(
                "config field `{path}`: parent node is not an object"
            ));
        }
        if i == last {
            current[part] = value;
            return Ok(());
        }
        if current[part].is_null() {
            current[part] = serde_json::json!({});
        }
        current = &mut current[part];
    }
    Ok(())
}

/// Resolve a dot path on a JSON value; None if any segment is missing.
/// Array nodes take numeric-index segments (mirror of [`set_json_path`]).
fn json_path_get<'a>(json: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    let mut current = json;
    for part in path.split('.') {
        if current.is_array() {
            current = current.get(part.parse::<usize>().ok()?)?;
        } else {
            current = current.get(part)?;
        }
    }
    Some(current)
}

/// 数值归一等价：typed reparse 会把 JSON 整数合法收敛到浮点字段
/// （`max_order_qty: f64` 收 `1` → 重序列化 `1.0`），serde_json 的
/// `Number(1) != Number(1.0)`（PosInt vs Float）——语义相同的归一不能
/// 误判成 round-trip 失败。仅两侧都是数字且 f64 值相等时放行。
fn numeric_normalized_equal(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    a.is_number() && b.is_number() && a.as_f64() == b.as_f64()
}

/// 「空值叶子」：值为 null / false / 空串的标量。typed config 大量
/// `skip_serializing_if` 空段（空 map/空串/false/None），空值回读消失是
/// 无损语义，不构成丢键。
fn is_empty_leaf(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Null => true,
        serde_json::Value::Bool(b) => !b,
        serde_json::Value::String(s) => s.is_empty(),
        _ => false,
    }
}

/// 子树里是否含信息承载叶子（非空标量或非空集合）。
fn subtree_has_payload(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Object(map) => map.values().any(subtree_has_payload),
        serde_json::Value::Array(arr) => arr.iter().any(subtree_has_payload),
        _ => !is_empty_leaf(v),
    }
}

fn join_path(path: &str, seg: &str) -> String {
    if path.is_empty() {
        seg.to_string()
    } else {
        format!("{path}.{seg}")
    }
}

/// 递归收集 `incoming` 中未在 typed 回读 `re` 里保真的「信息承载叶子」
/// dot-path（与 [`json_path_get`] 同款寻址：数组段为数字下标）。对象按键
/// 配对、数组按下标配对；叶子空值豁免（见 [`is_empty_leaf`]），其余叶子
/// 回读缺失或不等 = 收集。用于 config.save 的 round-trip 校验，与
/// set_field 的 "did not round-trip" 严格语义一致。
fn collect_dropped_paths(incoming: &serde_json::Value, re: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    walk_dropped(incoming, re, "", &mut out);
    out
}

fn walk_dropped(
    inc: &serde_json::Value,
    re: &serde_json::Value,
    path: &str,
    out: &mut Vec<String>,
) {
    match inc {
        serde_json::Value::Object(map) => {
            for (key, iv) in map {
                let child = join_path(path, key);
                match re.get(key) {
                    Some(rv) => walk_dropped(iv, rv, &child, out),
                    // 整棵子树被 skip：仅当子树里有信息承载叶子才算丢键。
                    None => {
                        if subtree_has_payload(iv) {
                            out.push(child);
                        }
                    }
                }
            }
        }
        serde_json::Value::Array(arr) => {
            if let Some(rarr) = re.as_array() {
                for (i, iv) in arr.iter().enumerate() {
                    let child = join_path(path, &i.to_string());
                    match rarr.get(i) {
                        Some(rv) => walk_dropped(iv, rv, &child, out),
                        None => {
                            if subtree_has_payload(iv) {
                                out.push(child);
                            }
                        }
                    }
                }
            } else if subtree_has_payload(inc) {
                out.push(path.to_string());
            }
        }
        _ => {
            if is_empty_leaf(inc) {
                return;
            }
            // 整数→浮点收敛（f64 字段收 JSON 整数，重序列化 1.0）不算丢键——
            // 与 set_field 的 numeric_normalized_equal 同款语义（BUG-20261114-006：
            // 此前只比 `re != inc`，PosInt(1) != Float(1.0) 把合法归一误判成
            // 丢失，整档保存被 loud 拒绝且报因误导）。真值变化（0.7→0.5）
            // 两侧都是 Float，归一不等，照旧收集。
            if re != inc && !numeric_normalized_equal(re, inc) {
                out.push(path.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests;

// 配置备份导出导入（2026-12-02 off 档批）：白名单导出/导入往返 + redact
// marker 语义 + traversal 拒绝 + 写前备份。
#[cfg(all(test, feature = "security"))]
mod export_import_tests;

// 配置备份传输面（2026-12-03 off 档批后补）：HTTP zip 上传（config.import
// 浏览器通道）+ 导出包下载——鉴权/扩展名/大小/magic 校验序 + 上传→导入闭环
// + 下载 name 白名单与响应头形态。
#[cfg(all(test, feature = "security"))]
mod transfer_tests;
