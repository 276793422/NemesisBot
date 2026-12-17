//! Skills handler — installed/detail/uninstall/search/install/config/source management.

use crate::handlers::{read_workspace_file, require_workspace};
use crate::ws_router::{ModuleHandler, RequestContext};
use std::path::{Path, PathBuf};

pub struct SkillsHandler {
    _priv: (),
}

impl Default for SkillsHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl SkillsHandler {
    pub fn new() -> Self {
        Self { _priv: () }
    }
}

#[async_trait::async_trait]
impl ModuleHandler for SkillsHandler {
    fn module_name(&self) -> &str {
        "skills"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "installed",
            "detail",
            "open_dir",
            "uninstall",
            "search",
            "install",
            "verify",
            "config.get",
            "config.save",
            "config.update",
            "source.list",
            "source.add",
            "source.add.manual",
            "source.remove",
            "source.toggle",
            "shop_detail",
            "shop_code",
            "browse",
            "learn",
            "learned_list",
            "learned_remove",
        ]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?;
        match cmd {
            "installed" => self.installed(workspace),
            "detail" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                self.detail(workspace, &name)
            }
            "open_dir" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                self.open_dir(workspace, &name)
            }
            "uninstall" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                self.uninstall(workspace, &name)
            }
            "search" => {
                let data = data.ok_or("missing data")?;
                let query = crate::handlers::get_str(&data, "query")?;
                self.search(&query, workspace).await
            }
            "install" => {
                let data = data.ok_or("missing data")?;
                self.install_with_ctx(&data, workspace, Some(ctx)).await
            }
            "verify" => self.verify(workspace, data.as_ref()),
            "config.get" => self.config_get(workspace),
            "config.save" => {
                let data = data.ok_or("missing data")?;
                self.config_save(workspace, &data)
            }
            "config.update" => {
                let data = data.ok_or("missing data")?;
                self.config_update(workspace, &data)
            }
            "source.list" => self.source_list(workspace),
            "source.add" => {
                let data = data.ok_or("missing data")?;
                self.source_add(workspace, &data).await
            }
            "source.add.manual" => {
                let data = data.ok_or("missing data")?;
                self.source_add_manual(workspace, &data)
            }
            "source.remove" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                self.source_remove(workspace, &name)
            }
            "source.toggle" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                let enabled = data
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                self.source_toggle(workspace, &name, enabled)
            }
            "shop_detail" => {
                let data = data.ok_or("missing data")?;
                let registry = crate::handlers::get_str(&data, "registry")?;
                let slug = crate::handlers::get_str(&data, "slug")?;
                self.shop_detail(&registry, &slug, workspace).await
            }
            "shop_code" => {
                let data = data.ok_or("missing data")?;
                let registry = crate::handlers::get_str(&data, "registry")?;
                let slug = crate::handlers::get_str(&data, "slug")?;
                self.shop_code(&registry, &slug, workspace).await
            }
            "browse" => {
                let data = data.ok_or("missing data")?;
                self.browse(&data, workspace).await
            }
            "learn" => {
                let data = data.ok_or("missing data")?;
                learn(&data, ctx).await
            }
            "learned_list" => self.learned_list(workspace),
            "learned_remove" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                self.learned_remove(workspace, &name)
            }
            _ => Err(format!("unknown command: skills.{}", cmd)),
        }
    }
}

/// Trigger a `/learn` run: compose the authoring prompt and enqueue it as a
/// normal chat message so the agent (with the `learn` + `skill_manage` tools)
/// distills the source into a SKILL.md. Progress flows back via the regular
/// conversation event stream (same chat_id).
async fn learn(
    data: &serde_json::Value,
    ctx: &RequestContext,
) -> Result<Option<serde_json::Value>, String> {
    let source = crate::handlers::get_str(data, "source")?;
    let name = data.get("name").and_then(|v| v.as_str());
    let name_hint = name
        .map(|n| format!(" Use '{}' as the skill name (hyphen-case).", n))
        .unwrap_or_default();
    let prompt = format!(
        "Use the 'learn' skill. Read it first via skills_info if you need the full authoring \
         standard. Distill the following source into a reusable SKILL.md and persist it with the \
         skill_manage tool (action=create, content=full SKILL.md incl. YAML frontmatter). Follow \
         the learn skill's standard exactly.{} Pick a sensible hyphen-case name if none is given. \
         Do not ask follow-up questions.\n\nSource:\n{}",
        name_hint, source
    );

    let tx = ctx
        .state
        .inbound_tx
        .as_ref()
        .ok_or("agent chat bridge is not available")?;
    let incoming = crate::websocket_handler::IncomingMessage {
        session_id: ctx.session_id.clone(),
        sender_id: ctx.session_id.clone(),
        chat_id: ctx.chat_id.clone(),
        content: prompt,
        metadata: std::collections::HashMap::new(),
        voice_playback: None,
        media: Vec::new(),
    };
    tx.send(incoming)
        .map_err(|_| "failed to enqueue learn request".to_string())?;

    Ok(Some(serde_json::json!({
        "status": "started",
        "chat_id": ctx.chat_id,
        "message": "Agent is learning from the source. Watch the conversation for progress."
    })))
}

fn skills_config_path(workspace: &str) -> PathBuf {
    // 委托 nemesis-path 唯一拼接点。
    nemesis_path::resolve_skills_config_path_in_workspace(Path::new(workspace))
}

fn load_config(workspace: &str) -> Result<nemesis_config::SkillsFullConfig, String> {
    let path = skills_config_path(workspace);
    let mut cfg = nemesis_config::load_skills_config(&path)
        .map_err(|e| format!("failed to load skills config: {}", e))?;
    // 出厂第三源显示面合流（registry 面 = nemesis-skills
    // `apply_factory_sources`，两处共享同一 [`nemesis_skills::registry::FACTORY_SOURCE`]
    // 值真相源；字段名差异 timeout/timeout_secs 在此显式映射）。append-if-absent
    // 名字已存在即跳过——用户可关不可丢；load_config 也是 RMW（update_skills_config）
    // 的读腿，下一条写事务会把合流结果落盘，与 registry 面收敛语义一致
    // （老工作区零操作拿到出厂源）。
    if !cfg
        .github_sources
        .iter()
        .any(|s| s.name == nemesis_skills::registry::FACTORY_SOURCE.name)
    {
        cfg.github_sources.push(nemesis_config::GitHubSourceConfig {
            name: nemesis_skills::registry::FACTORY_SOURCE.name.to_string(),
            repo: nemesis_skills::registry::FACTORY_SOURCE.repo.to_string(),
            enabled: true,
            branch: nemesis_skills::registry::FACTORY_SOURCE.branch.to_string(),
            index_type: nemesis_skills::registry::FACTORY_SOURCE
                .index_type
                .to_string(),
            index_path: String::new(),
            skill_path_pattern: nemesis_skills::registry::FACTORY_SOURCE.pattern.to_string(),
            timeout: 0,
            max_size: 0,
        });
    }
    Ok(cfg)
}

fn load_registry_config(path: &std::path::Path) -> nemesis_skills::types::RegistryConfig {
    if !path.exists() {
        return nemesis_skills::types::RegistryConfig::default();
    }
    // read_config_string 剥 BOM——记事本保存的 config.skills.json 裸读会
    // parse 失败 → 静默落 default → 用户添加的 registry 源全部丢失
    // （BUG-20261116-044；CLI 侧 commands/skills.rs:183 同文件早已走
    // fsutil，此处补齐同源纪律）。
    // BUG-20261124-013：读失败/解析失败必须可观测——任一数值字段类型失配
    // （如历史写入的负数 vs 运行时面 usize/u64）会让整档静默回落 default，
    // 用户自定义源/并发/缓存全丢且无任何线索；warn 一行把根因留在现场。
    let data = match nemesis_utils::fsutil::read_config_string(path) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("[Skills] config.skills.json 读取失败，registry 配置回落默认: {e}");
            return nemesis_skills::types::RegistryConfig::default();
        }
    };
    match serde_json::from_str::<nemesis_skills::types::RegistryConfig>(&data) {
        Ok(config) => config,
        Err(e) => {
            tracing::warn!(
                "[Skills] config.skills.json 解析失败，registry 配置回落默认（自定义源/并发/缓存将丢失）: {e}"
            );
            nemesis_skills::types::RegistryConfig::default()
        }
    }
}

fn save_config(workspace: &str, cfg: &nemesis_config::SkillsFullConfig) -> Result<(), String> {
    let path = skills_config_path(workspace);
    nemesis_config::save_skills_config(&path, cfg)
        .map_err(|e| format!("failed to save skills config: {}", e))
}

/// config.skills.json RMW 事务唯一入口——写串行锁在函数内取得，罩
/// 「load → 闭包改 → 落盘」全程；闭包返回 Err 不落盘（abort 语义）。
/// 调用方结构上不可能忘锁（闭包事务收口）。
/// 纪律：闭包内不得再调任何 update_* / [`nemesis_config::config_write_lock`]
/// （Mutex 非重入，嵌套即死锁）。
fn update_skills_config<T>(
    workspace: &str,
    f: impl FnOnce(&mut nemesis_config::SkillsFullConfig) -> Result<T, String>,
) -> Result<T, String> {
    let _serial = nemesis_config::config_write_lock();
    let mut cfg = load_config(workspace)?;
    let out = f(&mut cfg)?;
    save_config(workspace, &cfg)?;
    Ok(out)
}

/// BUG-20261124-013：负数数值闸（单字段）。config.skills.json 是双解析面
/// ——Dashboard 面（nemesis-config::SkillsFullConfig）数值字段全部 i64，
/// 运行时面（nemesis-skills::types::RegistryConfig）同名字段 usize/u64。
/// 负数经 `as_i64` 写入后 Dashboard 面读回一切正常（UI 显示原值），运行时
/// 面 serde 反序列化失败 → `load_registry_config` 静默回落
/// `RegistryConfig::default()` → 自定义源/并发数/缓存配置整体丢失
/// （BUG-20261116-044 注释记载的同款「静默落 default」失败形态，BOM 只是
/// 触发器之一，数值类型失配这扇门此前未关）。在写入边界 loud 拒绝，
/// 不让毒值落盘。
fn reject_negative_numeric(field: &str, v: i64) -> Result<(), String> {
    if v < 0 {
        return Err(format!(
            "{field} 不能为负数（得到 {v}）：负值会导致运行时配置解析失败并静默回退默认"
        ));
    }
    Ok(())
}

/// 校验 SkillsFullConfig 中与运行时面 usize/u64 同名的数值字段非负。
/// config_save（整档替换）与 config_update（逐字段）共用同一道闸；
/// 两入口新增数值字段时必须同步在此补闸（与运行时面类型对照见
/// nemesis-skills::types::RegistryConfig）。
/// 横扫同类（BUG-20261124-013）：失配面不止顶层四字段——github_sources[]
/// 条目（timeout/max_size i64 ↔ 运行时 GitHubSourceConfig u64）与
/// modelscope.timeout（i64 ↔ 运行时 ModelScopeConfig u64）经 config_save
/// 整档替换同样可达。config_update 无 sources/modelscope 编辑入口，但
/// 整档路径把它们一并纳入同一道闸。
fn validate_skills_numeric_fields(cfg: &nemesis_config::SkillsFullConfig) -> Result<(), String> {
    reject_negative_numeric("search_cache.max_size", cfg.search_cache.max_size)?;
    reject_negative_numeric("search_cache.ttl_seconds", cfg.search_cache.ttl_seconds)?;
    reject_negative_numeric("max_concurrent_searches", cfg.max_concurrent_searches)?;
    reject_negative_numeric("clawhub.timeout", cfg.clawhub.timeout)?;
    reject_negative_numeric("modelscope.timeout", cfg.modelscope.timeout)?;
    for (i, s) in cfg.github_sources.iter().enumerate() {
        reject_negative_numeric(&format!("github_sources[{i}].timeout"), s.timeout)?;
        reject_negative_numeric(&format!("github_sources[{i}].max_size"), s.max_size)?;
    }
    Ok(())
}

/// 主配置 `{home}/config.json` 的 skills 段（消费）。
/// 优先 live 缓存（与 Dashboard config 面同源，读失败时保最后已知好值）；
/// 无 live 时回退磁盘读取。BUG-20261217-033：磁盘路读失败 = Err（调用方
/// 拒绝安装）——安全策略不可判定不得折成「缺段」静默落默认放行；
/// Ok(None) = 缺文件/缺段（按 installer 默认走）。
fn load_main_skills_config(home: &str) -> Result<Option<nemesis_config::SkillsConfig>, String> {
    if let Some(cfg) = nemesis_config::load_live() {
        return Ok(cfg.skills);
    }
    let path = PathBuf::from(home).join("config.json");
    nemesis_config::load_config(&path)
        .map(|c| c.skills)
        .map_err(|e| format!("主配置 {} 读取失败: {e}", path.display()))
}

/// GitHub 安装目标归一化：接受 `owner/repo`、完整 URL（parse_github_url 同款）、
/// 自带 `@ref` 的形态；显式 `ref` 字段优先级低于输入串内嵌 `@ref`。
fn normalize_repo_ref(repo: &str, ref_field: Option<&str>) -> Result<String, String> {
    if repo.contains('@') {
        return Ok(repo.trim().to_string());
    }
    let (owner, name) = parse_github_url(repo)?;
    let base = format!("{}/{}", owner, name);
    match ref_field {
        Some(r) if !r.trim().is_empty() => Ok(format!("{}@{}", base, r.trim())),
        _ => Ok(base),
    }
}

/// skills 面 name 参数路径安全闸——复用技能 slug
/// 验证器单一真相源（拒空串/路径分隔符/`..`/Windows 保留名/尾点尾空格）。
/// detail/open_dir 此前裸拼 `skills/<name>`：detail 读任意
/// `*/SKILL.md`、open_dir explorer 打开 workspace 外任意目录（且报错
/// 泄露绝对路径 = 存在性 oracle）。与 uninstall/learned_remove/install
/// 同源同闸。
fn validate_skill_name(name: &str) -> Result<(), String> {
    nemesis_skills::types::validate_skill_identifier(name)
        .map_err(|e| format!("invalid skill name '{}': {}", name, e))
}

/// 取消窗口兜底：force 更新在「备份已挪走、新版未落位」
/// 的窗口内 future 被 drop（任务取消/超时）时，Drop 同步触发把备份复位回
/// 原位。显式成功/失败路径先 `disarm()` 再走自己的消费/回滚逻辑，guard
/// 只对「没有任何一方负责」的取消场景兜底。复位失败 best-effort（备份
/// 留在 `.skill-rollback/`，下次安装的恢复式清扫收编）。
struct RollbackGuard {
    backup: PathBuf,
    target: PathBuf,
    armed: bool,
}

impl RollbackGuard {
    fn new(backup: PathBuf, target: PathBuf) -> Self {
        // （复评）：构造即登记——登记表是
        // `recover_stale_rollbacks` 区分「活备份/真遗孤」的唯一依据，
        // 这里是备份守卫的单一出生点，所有 force 备份都经此入册。
        nemesis_skills::installer::SkillInstaller::register_inflight_backup(&backup);
        Self {
            backup,
            target,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RollbackGuard {
    fn drop(&mut self) {
        if self.armed && self.backup.exists() && !self.target.exists() {
            let _ = std::fs::rename(&self.backup, &self.target);
        }
        // 无条件注销——成功消费 / 显式回滚 / 取消复位 / 回滚失败
        // （备份留待下轮恢复）四态全走 Drop，此点是登记表的统一出口。
        nemesis_skills::installer::SkillInstaller::unregister_inflight_backup(&self.backup);
    }
}

impl SkillsHandler {
    fn installed(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let skills_dir = PathBuf::from(workspace).join("skills");
        if !skills_dir.exists() {
            return Ok(Some(serde_json::json!({ "skills": [] })));
        }

        let mut skills = Vec::new();
        let read_dir = std::fs::read_dir(&skills_dir)
            .map_err(|e| format!("failed to read skills dir: {}", e))?;
        for entry in read_dir {
            let entry = entry.map_err(|e| format!("failed to read entry: {}", e))?;
            let path = entry.path();
            // BUG-20261204-035：链接条目跳过——junction 过 is_dir()（跟随）
            // 后 get_skill_metadata 直读界外 SKILL.md frontmatter 回灌 WSAPI。
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            if path.is_dir() {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                let skill_md = path.join("SKILL.md");
                let has_skill_md = skill_md.exists();
                let description = if has_skill_md {
                    nemesis_skills::loader::get_skill_metadata(&skill_md)
                        .map(|m| m.description)
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                skills.push(serde_json::json!({
                    "name": name,
                    "has_skill_md": has_skill_md,
                    "description": description,
                }));
            }
        }

        // read_dir 顺序是平台实现细节（NTFS 字典序 vs ext4
        // 哈希序），列表直回前端而前端无客户端排序 → 已装技能面板顺序跨平台
        // 不稳定。显式排序钉死。
        skills.sort_by(|a, b| {
            a["name"]
                .as_str()
                .unwrap_or("")
                .cmp(b["name"].as_str().unwrap_or(""))
        });

        Ok(Some(serde_json::json!({ "skills": skills })))
    }

    fn detail(&self, workspace: &str, name: &str) -> Result<Option<serde_json::Value>, String> {
        // 路径安全（与 uninstall/learned_remove 同源同闸）：
        // name 直接拼 `skills/<name>/SKILL.md`，无闸时 workspace 内任意
        // `*/SKILL.md` 可读（如 `../config` 形态越出 skills/ 语义边界）。
        validate_skill_name(name)?;
        let relative = format!("skills/{}/SKILL.md", name);
        let content = read_workspace_file(workspace, &relative)?;
        Ok(Some(serde_json::json!({
            "name": name,
            "content": content,
        })))
    }

    /// 决策纯函数面——spawn 臂不进单测（对齐 fs/tests.rs 同款纪律）：
    /// skills open_dir 的路径拼接 + 存在性校验，happy 路径单测只测这里。
    /// pub(crate)：skills_extra_tests（同 crate 兄弟模块）是它的消费者。
    pub(crate) fn resolve_skill_dir(workspace: &str, name: &str) -> Result<PathBuf, String> {
        // 路径安全：裸 join 无 resolve_path 兜底——
        // `name="../.."` 会 explorer 打开 workspace 外任意目录（且报错
        // 泄露绝对路径 = 存在性 oracle）。单一闸口放这里，open_dir 与
        // 未来新增消费者共用。
        validate_skill_name(name)?;
        let skill_dir = PathBuf::from(workspace).join("skills").join(name);
        if !skill_dir.exists() {
            return Err(format!(
                "skill '{}' directory not found: {}",
                name,
                skill_dir.display()
            ));
        }
        Ok(skill_dir)
    }

    fn open_dir(&self, workspace: &str, name: &str) -> Result<Option<serde_json::Value>, String> {
        let skill_dir = Self::resolve_skill_dir(workspace, name)?;
        // 单一归宿（2026-11-14 收编）：此前三平台 `.ok()` 吞错——spawn 失败
        // 也回 opened:true（假成功）。改走 shell_open::open_dir 诚实返错，
        // 前端 SkillsView 已有失败 toast 契约（try/catch + toast.error）。
        crate::handlers::shell_open::open_dir(&skill_dir)?;
        Ok(Some(
            serde_json::json!({ "opened": true, "path": skill_dir.to_string_lossy() }),
        ))
    }

    fn uninstall(&self, workspace: &str, name: &str) -> Result<Option<serde_json::Value>, String> {
        // 卸载走 SkillInstaller（skills.lock.json 记账同步移除）。
        let installer = nemesis_skills::installer::SkillInstaller::new(workspace);
        installer
            .uninstall(name)
            .map_err(|e| format!("failed to remove skill '{}': {}", name, e))?;
        Ok(Some(
            serde_json::json!({ "uninstalled": true, "name": name }),
        ))
    }

    /// 学得技能账目列表（`.learned.json`）。
    /// 附带 on_disk 现场核对（账有盘无 = 幽灵条目，如实标记）。
    fn learned_list(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let manifest =
            nemesis_skills::learned::LearnedManifest::load(std::path::Path::new(workspace));
        let entries: Vec<serde_json::Value> = manifest
            .entries
            .values()
            .map(|e| {
                let dir = PathBuf::from(workspace).join("skills").join(&e.name);
                serde_json::json!({
                    "name": e.name,
                    "created_at_ms": e.created_at_ms,
                    "description": e.description,
                    "on_disk": dir.is_dir(),
                })
            })
            .collect();
        Ok(Some(serde_json::json!({ "entries": entries })))
    }

    /// 移除一条学得技能（目录 + 账目一起清）。护栏 = **manifest 成员
    /// 资格**——只删账上记着的；registry 装的技能走 `skills.uninstall`
    /// （skills.lock.json 记账面），两条管理面互不越界。名字先过
    /// `validate_skill_identifier`（与 skill_manage 同一守卫，防路径穿越）。
    fn learned_remove(
        &self,
        workspace: &str,
        name: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let ws_path = std::path::Path::new(workspace);
        nemesis_skills::types::validate_skill_identifier(name)
            .map_err(|e| format!("invalid skill name '{}': {}", name, e))?;
        if nemesis_skills::learned::LearnedManifest::load(ws_path)
            .get(name)
            .is_none()
        {
            return Err(format!(
                "skill '{}' is not in the learned manifest (registry-installed skills go through skills.uninstall)",
                name
            ));
        }
        let skill_dir = ws_path.join("skills").join(name);
        if skill_dir.exists() {
            // BUG-20261207-001：守卫 offload——韧性删除睡眠退避不堵 worker
            //（sync handler 在 async dispatch 链内直跑）。
            nemesis_utils::blocking::run_off_worker(|| {
                nemesis_utils::fsutil::remove_dir_all_retry(&skill_dir)
                    .map_err(|e| format!("failed to remove skill dir: {}", e))
            })?;
        }
        nemesis_skills::learned::remove_learned(ws_path, name)?;
        Ok(Some(serde_json::json!({ "removed": true, "name": name })))
    }

    async fn search(
        &self,
        query: &str,
        workspace: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let config_path = skills_config_path(workspace);
        let config = load_registry_config(&config_path);
        let manager = nemesis_skills::registry::RegistryManager::from_config(config);

        let registry_names = manager.registries();
        if registry_names.is_empty() {
            return Ok(Some(serde_json::json!({
                "query": query,
                "results": [],
                "message": "暂无源，请在「配置」TAB 添加 GitHub 源"
            })));
        }

        // Build set of locally installed skill slugs for accurate installed checks.
        let skills_dir = PathBuf::from(workspace).join("skills");
        let mut installed_slugs = std::collections::HashSet::new();
        if skills_dir.exists()
            && let Ok(read_dir) = std::fs::read_dir(&skills_dir)
        {
            for entry in read_dir.flatten() {
                if entry.path().is_dir()
                    && let Some(name) = entry.path().file_name().and_then(|n| n.to_str())
                {
                    installed_slugs.insert(name.to_string());
                }
            }
        }

        let limit = load_config(workspace)
            .map(|c| c.search_limit.max(1) as usize)
            .unwrap_or(50);

        let grouped = manager
            .search_all(query, limit)
            .await
            .map_err(|e| format!("搜索失败: {}", e))?;

        let mut results = Vec::new();
        for group in &grouped {
            for skill in &group.results {
                results.push(serde_json::json!({
                    "name": skill.display_name,
                    "slug": skill.slug,
                    "description": skill.summary,
                    "source": skill.registry_name,
                    "source_repo": skill.source_repo,
                    "version": skill.version,
                    "score": skill.score,
                    "installed": installed_slugs.contains(&skill.slug),
                }));
            }
        }

        Ok(Some(serde_json::json!({
            "query": query,
            "results": results,
        })))
    }

    /// 兼容入口（旧签名，仅测试直调面）：无 ctx = 不接审批门、不读主配置
    /// skills 段（= installer 默认：allow_unsigned=true、龄闸关；测试装配面）。
    #[cfg(test)]
    async fn install(
        &self,
        data: &serde_json::Value,
        workspace: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        self.install_with_ctx(data, workspace, None).await
    }

    /// 漏斗统一入口：registry 与 GitHub 两路都走 SkillInstaller
    /// （验签 → pin+完整性 → 安全扫描 → 版本龄 →
    /// 审批卡 → lockfile 记账）。
    async fn install_with_ctx(
        &self,
        data: &serde_json::Value,
        workspace: &str,
        ctx: Option<&RequestContext>,
    ) -> Result<Option<serde_json::Value>, String> {
        let slug = crate::handlers::get_str(data, "slug")?;
        // 路径安全：入口先拒——exists 检查的 `skills/<slug>` 拼
        // 接、force 的 uninstall 与后续 installer.install 都不得喂入穿越 slug
        // （installer 侧有同源校验兜底，此处提前给可读错误）。
        nemesis_skills::types::validate_skill_identifier(&slug)
            .map_err(|e| format!("invalid slug '{}': {}", slug, e))?;
        let force = data.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
        // registry 路径必填校验（保持旧文案 "missing field: registry"；
        // repo（GitHub 直装）存在时 registry 可省）。
        let repo = data.get("repo").and_then(|v| v.as_str());
        let registry: Option<String> = if repo.is_none() {
            Some(crate::handlers::get_str(data, "registry")?)
        } else {
            data.get("registry")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        };

        let skills_dir = PathBuf::from(workspace).join("skills");
        let target_dir = skills_dir.join(&slug);

        // Check if already installed
        if target_dir.is_dir() && !force {
            return Ok(Some(serde_json::json!({
                "already_installed": true,
                "slug": slug,
            })));
        }

        let mut installer = nemesis_skills::installer::SkillInstaller::new(workspace);

        // / 主配置消费：{home}/config.json 的 skills 段
        // （allow_unsigned / min_age_days / min_age_policy）。缺文件/缺段按
        // 默认；读失败拒绝（BUG-20261217-033）——在备份/改名任何副作用之前。
        if let Some(home) = ctx.and_then(|c| c.home.clone()) {
            match load_main_skills_config(&home) {
                Ok(Some(skills)) => {
                    installer.set_allow_unsigned(skills.allow_unsigned);
                    installer.set_age_policy(skills.min_age_days, &skills.min_age_policy);
                }
                Ok(None) => {}
                Err(e) => {
                    return Err(format!(
                        "{e}，无法确认 skills 安全策略（allow_unsigned/版本龄闸），已拒绝安装"
                    ));
                }
            }
        }
        // 审批门：gateway 注入槽（None = 无审批面，直装——headless/测试装配；
        // `skills.install_approval` 的消费点在 gateway 注入侧）。
        // 免打扰边界注记（Part 2）：本闸当前唯一发起方 =
        // Dashboard 登录用户（RequestContext 无 channel 字段，无集群发起
        // 路径可判；生产 agent 的 install_skill 走 RegistryManager 不经本
        // WSAPI 面）。远期若出现集群发起路径，先给 RequestContext 加身份
        // 字段再在此分叉跳闸——不预设不可判定的放行。
        if let Some(gate) = ctx.and_then(|c| c.state.skills_install_gate.clone()) {
            installer.set_install_gate(gate);
        }

        // （复核）：force 更新事务化——旧形态「先卸后装」，源
        // 校验/下载/安全闸/审批任一失败 = 已装的可用技能被销毁。现在：
        // ① GitHub ref 语法预检提前；② registry 名预检提前；③ 旧目录原子
        // 备份改名（不删除）→ 装成功清备份，装失败原样复位。
        // lockfile/origin 记账随安装成功被同 slug upsert 覆盖（失败时旧记账
        // 与旧目录保持一致）。
        // 备份放独立根 `.skill-rollback/`（不再住
        // `.skill-staging/`——备份继承旧目录 mtime，会被 staging 24h 一刀切
        // 清扫在回滚消费它之前删掉）。建新备份前先跑恢复式清扫，收编上次
        // 失败/取消的遗孤；本次事务挂 Drop guard，任务取消窗口内旧版本
        // 自动复位。
        let repo_ref = match repo {
            Some(r) => Some(normalize_repo_ref(
                r,
                data.get("ref").and_then(|v| v.as_str()),
            )?),
            None => None,
        };
        // （复评）：无效参数校验前移到动恢复材料之前——registry
        // 名不存在是纯校验失败，不该先跑一轮恢复式清扫再报错（清扫是变更
        // 操作，失败请求不该有副作用）。
        if force && repo.is_none() {
            let config = load_registry_config(&skills_config_path(workspace));
            let probe = nemesis_skills::registry::RegistryManager::from_config(config);
            let registry_name = registry
                .as_deref()
                .expect("validated above when repo is none");
            if probe.get_registry(registry_name).is_none() {
                return Err(format!("源 '{}' 不存在", registry_name));
            }
        }
        // 恢复式清扫：in-flight 备份经登记表识别跳过（见
        // recover_stale_rollbacks 注），真遗孤照常收编。
        // BUG-20261206-097：async handler 直调同步清扫体（韧性删除 +
        // rename）阻塞 tokio worker——方法已是 spawn_blocking 包装的
        // async 形态，此处 .await。
        installer.recover_stale_rollbacks().await;
        let mut backup: Option<PathBuf> = None;
        let mut rollback_guard: Option<RollbackGuard> = None;
        if force && target_dir.is_dir() {
            let suffix = format!(
                "old-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0)
            );
            let backup_dir = PathBuf::from(workspace)
                .join(".skill-rollback")
                .join(format!("{}.{}", slug, suffix));
            // 取消窗口兜底：future 在任何 await 点被 drop（任务取消/超时）
            // 时 Drop 触发复位；显式成功/失败路径先 disarm 再走自己的
            // 消费/回滚逻辑。
            // 守卫（=登记）先行于 rename——并发安装的恢复式清扫
            // 从此刻起就视本备份为活物，不留「备份已落盘、登记未跟上」
            // 的窗口；rename 失败提前返回时守卫 Drop 无条件注销。
            rollback_guard = Some(RollbackGuard::new(backup_dir.clone(), target_dir.clone()));
            // BUG-20261208-057：备份 mkdir+rename 移出 async worker
            // （同族纪律：成功臂 remove_dir_all_resilient 已包裹，本臂漏网）。
            let bd = backup_dir.clone();
            let td = target_dir.clone();
            tokio::task::spawn_blocking(move || -> Result<(), String> {
                std::fs::create_dir_all(bd.parent().unwrap())
                    .map_err(|e| format!("备份目录创建失败（未做任何改动）: {}", e))?;
                std::fs::rename(&td, &bd)
                    .map_err(|e| format!("备份旧版本失败（未做任何改动）: {}", e))
            })
            .await
            .map_err(|e| format!("skills.install task join failed: {e}"))??;
            backup = Some(backup_dir);
        }

        let install_result: Result<Option<serde_json::Value>, String> = async {
            if let Some(repo_ref) = repo_ref.as_deref() {
                let outcome = installer
                    .install_github(repo_ref)
                    .await
                    .map_err(|e| format!("安装失败: {}", e))?;
                return Ok(Some(serde_json::json!({
                    "installed": true,
                    "slug": outcome.slug,
                    "source": outcome.source,
                    "commit": outcome.commit,
                    "trust": outcome.trust.as_str(),
                    "files_installed": outcome.files_installed,
                })));
            }

            let registry = registry
                .as_deref()
                .expect("validated above when repo is none");
            let config_path = skills_config_path(workspace);
            let config = load_registry_config(&config_path);
            installer.set_registry_manager(nemesis_skills::registry::RegistryManager::from_config(
                config,
            ));
            if !installer.has_registry(registry) {
                return Err(format!("源 '{}' 不存在", registry));
            }

            let result = installer
                .install(registry, &slug, "latest")
                .await
                .map_err(|e| format!("安装失败: {}", e))?;

            Ok(Some(serde_json::json!({
                "installed": true,
                "slug": slug,
                "version": result.version,
                "is_malware_blocked": result.is_malware_blocked,
                "is_suspicious": result.is_suspicious,
                "summary": result.summary,
            })))
        }
        .await;

        match install_result {
            Ok(v) => {
                // 装成功：备份退役（best-effort；遗孤由下次安装的恢复式清扫收编）。
                // BUG-20261125-063：remove_dir_all_resilient 退避最坏 ~4.4s，
                // async 上下文直调卡死 tokio worker（BUG-20261118-172 同族纪律），
                // 移 spawn_blocking（等待保序：备份清理先于 guard disarm）。
                if let Some(b) = &backup {
                    let b = b.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        nemesis_utils::fsutil::remove_dir_all_resilient(&b)
                    })
                    .await;
                }
                if let Some(g) = &mut rollback_guard {
                    g.disarm();
                }
                // 资产盘点快照刷新（W1 #11：安装事件自动刷新；fire-and-forget，
                // 失败只 WARN——快照是投影非真相源）。
                if let Some(c) = ctx {
                    super::assets::spawn_snapshot_refresh(c);
                }
                Ok(v)
            }
            Err(e) => {
                // 装失败：旧目录原样复位（回滚失败 = 备份原地保留 + 诚实报错；
                // 文案基于 backup 实检，不谎报）。
                if let Some(b) = &backup {
                    // BUG-20261208-057：回滚 mkdir+rename 移出 async worker
                    // （同族纪律：成功臂备份清理已包裹，本臂漏网）。
                    let b2 = b.clone();
                    let td = target_dir.clone();
                    let rollback = tokio::task::spawn_blocking(move || -> Result<(), String> {
                        let _ = std::fs::create_dir_all(td.parent().unwrap());
                        std::fs::rename(&b2, &td).map_err(|e| e.to_string())
                    })
                    .await
                    .map_err(|e| format!("skills.install task join failed: {e}"))
                    .and_then(|r| r);
                    if let Err(re) = rollback {
                        let tail = if b.exists() {
                            format!(
                                "回滚失败——旧版本完整备份保留在 {}（可手动复位）：{}",
                                b.display(),
                                re
                            )
                        } else {
                            format!(
                                "回滚失败且备份已丢失（下次安装的恢复清扫若也无法收编，旧版本需重装）：{}",
                                re
                            )
                        };
                        if let Some(g) = &mut rollback_guard {
                            g.disarm();
                        }
                        return Err(format!("{}；{}", e, tail));
                    }
                }
                if let Some(g) = &mut rollback_guard {
                    g.disarm();
                }
                Err(e)
            }
        }
    }

    /// 漂移检测：`{slug}` 查单条（未记账报错），无 slug 全量扫描 lockfile。
    fn verify(
        &self,
        workspace: &str,
        data: Option<&serde_json::Value>,
    ) -> Result<Option<serde_json::Value>, String> {
        let installer = nemesis_skills::installer::SkillInstaller::new(workspace);
        let slug = data.and_then(|d| d.get("slug")).and_then(|v| v.as_str());
        match slug {
            Some(slug) => {
                let report = installer
                    .verify_skill_drift(slug)
                    .map_err(|e| format!("漂移检测失败: {}", e))?;
                let json = serde_json::to_value(&report)
                    .map_err(|e| format!("failed to serialize: {}", e))?;
                Ok(Some(json))
            }
            None => {
                let reports = installer.verify_all_drift();
                let clean = reports.iter().filter(|r| r.clean).count();
                let json = serde_json::json!({
                    "skills": reports,
                    "total": reports.len(),
                    "clean": clean,
                });
                Ok(Some(json))
            }
        }
    }

    async fn shop_detail(
        &self,
        registry: &str,
        slug: &str,
        workspace: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let config_path = skills_config_path(workspace);
        let config = load_registry_config(&config_path);
        let manager = nemesis_skills::registry::RegistryManager::from_config(config);

        let reg = manager
            .get_registry(registry)
            .ok_or_else(|| format!("源 '{}' 不存在", registry))?;
        let meta = reg
            .get_skill_meta(slug)
            .await
            .map_err(|e| format!("获取详情失败: {}", e))?;

        let skills_dir = PathBuf::from(workspace).join("skills");
        let installed = skills_dir.join(&meta.slug).is_dir();

        Ok(Some(serde_json::json!({
            "slug": meta.slug,
            "name": meta.display_name,
            "description": meta.summary,
            "version": meta.latest_version,
            "registry": meta.registry_name,
            "author": meta.author,
            "downloads": meta.downloads,
            "is_malware_blocked": meta.is_malware_blocked,
            "is_suspicious": meta.is_suspicious,
            "installed": installed,
        })))
    }

    async fn shop_code(
        &self,
        registry: &str,
        slug: &str,
        workspace: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let config_path = skills_config_path(workspace);
        let config = load_registry_config(&config_path);
        let manager = nemesis_skills::registry::RegistryManager::from_config(config);

        let content = manager
            .get_skill_content(registry, slug)
            .await
            .map_err(|e| format!("获取源码失败: {}", e))?;

        Ok(Some(serde_json::json!({
            "slug": content.slug,
            "filename": content.filename,
            "code": content.content,
        })))
    }

    async fn browse(
        &self,
        data: &serde_json::Value,
        workspace: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let registry = data
            .get("registry")
            .and_then(|v| v.as_str())
            .unwrap_or("clawhub");
        let sort = data
            .get("sort")
            .and_then(|v| v.as_str())
            .unwrap_or("trending");
        let limit = data.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
        let cursor = data.get("cursor").and_then(|v| v.as_str()).unwrap_or("");

        let config_path = skills_config_path(workspace);
        let config = load_registry_config(&config_path);
        let manager = nemesis_skills::registry::RegistryManager::from_config(config);

        let sort = nemesis_skills::types::BrowseSort::from_str(sort);
        let result = manager
            .browse(registry, &sort, limit, cursor)
            .await
            .map_err(|e| format!("浏览失败: {}", e))?;

        // Build installed set.
        let skills_dir = PathBuf::from(workspace).join("skills");
        let mut installed_slugs = std::collections::HashSet::new();
        if skills_dir.exists()
            && let Ok(read_dir) = std::fs::read_dir(&skills_dir)
        {
            for entry in read_dir.flatten() {
                if entry.path().is_dir()
                    && let Some(name) = entry.path().file_name().and_then(|n| n.to_str())
                {
                    installed_slugs.insert(name.to_string());
                }
            }
        }

        let items: Vec<_> = result
            .items
            .into_iter()
            .map(|skill| {
                serde_json::json!({
                    "name": skill.display_name,
                    "slug": skill.slug,
                    "description": skill.summary,
                    "source": skill.registry_name,
                    "version": skill.version,
                    "downloads": skill.downloads,
                    "installed": installed_slugs.contains(&skill.slug),
                })
            })
            .collect();

        Ok(Some(serde_json::json!({
            "items": items,
            "next_cursor": result.next_cursor,
        })))
    }

    fn config_get(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let cfg = load_config(workspace)?;
        let json = serde_json::to_value(&cfg).map_err(|e| format!("failed to serialize: {}", e))?;
        Ok(Some(json))
    }

    fn config_save(
        &self,
        workspace: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        // 形状闸：`[]` 走 visit_seq = 全默认 SkillsConfig 静默重置
        //（BUG-20261120-027）。整档替换语义；锁在 update_skills_config 内。
        crate::handlers::require_object(data, "skills config")?;
        update_skills_config(workspace, |cfg| {
            *cfg = serde_json::from_value(data.clone())
                .map_err(|e| format!("invalid skills config: {}", e))?;
            validate_skills_numeric_fields(cfg)
        })?;
        Ok(Some(serde_json::json!({ "saved": true })))
    }

    fn config_update(
        &self,
        workspace: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        // 锁在 update_skills_config 内。四个数值字段（search_cache.max_size /
        // ttl_seconds / max_concurrent_searches / clawhub.timeout）赋值前过
        // 负数闸（BUG-20261124-013）。
        update_skills_config(workspace, |cfg| {
            if let Some(v) = data.get("enabled").and_then(|v| v.as_bool()) {
                cfg.enabled = v;
            }
            if let Some(obj) = data.get("search_cache").and_then(|v| v.as_object()) {
                if let Some(v) = obj.get("enabled").and_then(|v| v.as_bool()) {
                    cfg.search_cache.enabled = v;
                }
                if let Some(v) = obj.get("max_size").and_then(|v| v.as_i64()) {
                    reject_negative_numeric("search_cache.max_size", v)?;
                    cfg.search_cache.max_size = v;
                }
                if let Some(v) = obj.get("ttl_seconds").and_then(|v| v.as_i64()) {
                    reject_negative_numeric("search_cache.ttl_seconds", v)?;
                    cfg.search_cache.ttl_seconds = v;
                }
            }
            if let Some(v) = data.get("max_concurrent_searches").and_then(|v| v.as_i64()) {
                reject_negative_numeric("max_concurrent_searches", v)?;
                cfg.max_concurrent_searches = v;
            }
            if let Some(obj) = data.get("clawhub").and_then(|v| v.as_object()) {
                if let Some(v) = obj.get("enabled").and_then(|v| v.as_bool()) {
                    cfg.clawhub.enabled = v;
                }
                if let Some(v) = obj.get("base_url").and_then(|v| v.as_str()) {
                    cfg.clawhub.base_url = v.to_string();
                }
                if let Some(v) = obj.get("convex_url").and_then(|v| v.as_str()) {
                    cfg.clawhub.convex_url = v.to_string();
                }
                if let Some(v) = obj.get("timeout").and_then(|v| v.as_i64()) {
                    reject_negative_numeric("clawhub.timeout", v)?;
                    cfg.clawhub.timeout = v;
                }
            }
            Ok(())
        })?;
        Ok(Some(serde_json::json!({ "updated": true })))
    }

    fn source_list(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let cfg = load_config(workspace)?;
        let mut sources = Vec::new();

        for s in &cfg.github_sources {
            sources.push(serde_json::json!({
                "type": "github",
                "name": s.name,
                "repo": s.repo,
                "enabled": s.enabled,
                "branch": s.branch,
                "index_type": s.index_type,
                "skill_path_pattern": s.skill_path_pattern,
            }));
        }

        sources.push(serde_json::json!({
            "type": "clawhub",
            "name": "ClawHub",
            "base_url": cfg.clawhub.base_url,
            "enabled": cfg.clawhub.enabled,
            "deletable": false,
        }));

        sources.push(serde_json::json!({
            "type": "modelscope",
            "name": "ModelScope",
            "base_url": "modelscope.cn",
            "enabled": cfg.modelscope.enabled,
            "deletable": false,
        }));

        Ok(Some(serde_json::json!({ "sources": sources })))
    }

    async fn source_add(
        &self,
        workspace: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let url = crate::handlers::get_str(data, "url")?;
        let (owner, repo) = parse_github_url(&url).map_err(|e| e.to_string())?;
        let full_repo = format!("{}/{}", owner, repo);
        let name = repo.clone();

        // 快速路径查重（锁外，仅省一次网络探测；权威查重在下方锁内重做）。
        {
            let cfg = load_config(workspace)?;
            if cfg.github_sources.iter().any(|s| s.name == name) {
                return Err(format!("源 '{}' 已存在", name));
            }
        }

        // Auto-detect structure in a blocking thread —— 网络 IO 先行，配置
        // 快照不跨 await 持有（旧快照回写会丢并发写臂的改动）。
        let owner_clone = owner.clone();
        let repo_clone = repo.clone();
        let detected =
            tokio::task::spawn_blocking(move || detect_skill_structure(&owner_clone, &repo_clone))
                .await
                .map_err(|e| format!("探测任务失败: {}", e))?;

        match detected {
            Ok((index_type, skill_path_pattern, branch)) => {
                // 事务入口罩整段 RMW：探测（网络，秒级）期间其他写臂可能
                // 已改配置，锁内重读 + 重查重 + 写（同类横扫，
                // 锁在 update_skills_config 内）。
                update_skills_config(workspace, |cfg| {
                    if cfg.github_sources.iter().any(|s| s.name == name) {
                        return Err(format!("源 '{}' 已存在", name));
                    }
                    cfg.github_sources.push(nemesis_config::GitHubSourceConfig {
                        name: name.clone(),
                        repo: full_repo.clone(),
                        enabled: true,
                        branch,
                        index_type,
                        index_path: String::new(),
                        skill_path_pattern,
                        timeout: 0,
                        max_size: 0,
                    });
                    Ok(())
                })?;
                Ok(Some(serde_json::json!({
                    "success": true,
                    "source": { "type": "github", "name": name, "repo": full_repo }
                })))
            }
            Err(reason) => Ok(Some(serde_json::json!({
                "success": false,
                "partial": { "name": name, "repo": full_repo },
                "error": reason,
            }))),
        }
    }

    fn source_add_manual(
        &self,
        workspace: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let name = crate::handlers::get_str(data, "name")?;
        let repo = crate::handlers::get_str(data, "repo")?;
        let branch = data
            .get("branch")
            .and_then(|v| v.as_str())
            .unwrap_or("main")
            .to_string();
        let index_type = data
            .get("index_type")
            .and_then(|v| v.as_str())
            .unwrap_or("github_api")
            .to_string();
        let skill_path_pattern = data
            .get("skill_path_pattern")
            .and_then(|v| v.as_str())
            .unwrap_or("skills/{slug}/SKILL.md")
            .to_string();

        // 锁在 update_skills_config 内。
        update_skills_config(workspace, |cfg| {
            if cfg.github_sources.iter().any(|s| s.name == name) {
                return Err(format!("源 '{}' 已存在", name));
            }
            cfg.github_sources.push(nemesis_config::GitHubSourceConfig {
                name: name.clone(),
                repo: repo.clone(),
                enabled: true,
                branch,
                index_type,
                index_path: String::new(),
                skill_path_pattern,
                timeout: 0,
                max_size: 0,
            });
            Ok(())
        })?;
        Ok(Some(serde_json::json!({
            "success": true,
            "source": { "type": "github", "name": name, "repo": repo }
        })))
    }

    fn source_remove(
        &self,
        workspace: &str,
        name: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        // 锁在 update_skills_config 内。
        update_skills_config(workspace, |cfg| {
            let before = cfg.github_sources.len();
            cfg.github_sources.retain(|s| s.name != name);
            if cfg.github_sources.len() == before {
                return Err(format!("源 '{}' 不存在", name));
            }
            Ok(())
        })?;
        Ok(Some(serde_json::json!({ "removed": true, "name": name })))
    }

    fn source_toggle(
        &self,
        workspace: &str,
        name: &str,
        enabled: bool,
    ) -> Result<Option<serde_json::Value>, String> {
        // 锁在 update_skills_config 内；三分支在同一事务内顺序判定。
        update_skills_config(workspace, |cfg| {
            // Check GitHub sources
            if let Some(source) = cfg.github_sources.iter_mut().find(|s| s.name == name) {
                source.enabled = enabled;
                return Ok(());
            }
            // Check ClawHub
            if name == "ClawHub" || name == "clawhub" {
                cfg.clawhub.enabled = enabled;
                return Ok(());
            }
            // Check ModelScope
            if name == "ModelScope" || name == "modelscope" {
                cfg.modelscope.enabled = enabled;
                return Ok(());
            }
            Err(format!("源 '{}' 不存在", name))
        })?;
        Ok(Some(
            serde_json::json!({ "toggled": true, "name": name, "enabled": enabled }),
        ))
    }
}

// GitHub URL parsing and auto-detection (from CLI skills command)

fn github_url_error(url: &str) -> String {
    format!(
        "无法解析 URL: {}。支持格式: https://github.com/user/repo, git@github.com:user/repo.git, user/repo",
        url
    )
}

fn parse_github_url(url: &str) -> Result<(String, String), String> {
    let url = url.trim().trim_end_matches('/');

    if url.starts_with("https://github.com/") || url.starts_with("http://github.com/") {
        let stripped = url
            .strip_prefix("https://github.com/")
            .or_else(|| url.strip_prefix("http://github.com/"))
            .unwrap_or("");
        let parts: Vec<&str> = stripped.splitn(2, '/').collect();
        if parts.len() == 2 {
            let repo = parts[1].trim_end_matches(".git").to_string();
            return Ok((parts[0].to_string(), repo));
        }
        // (, quality-hardening goal 冲刺) 前缀命中但只有 owner
        // 段（如 https://github.com/onlyowner）时，原实现不返回而是继续掉进
        // 下面的 shorthand 分支，把完整 URL 按第一个 '/' 拆成
        // ("https:", "/github.com/onlyowner") 垃圾 owner/repo——用户最终看到
        // 的是下游结构探测失败，而不是清晰的 URL 解析错误。前缀已匹配就
        // 不该再当 shorthand 解析，直接报 Err。
        return Err(github_url_error(url));
    }

    if url.starts_with("git@github.com:") {
        let stripped = url.strip_prefix("git@github.com:").unwrap_or("");
        let parts: Vec<&str> = stripped.trim_end_matches(".git").splitn(2, '/').collect();
        if parts.len() == 2 {
            return Ok((parts[0].to_string(), parts[1].to_string()));
        }
    }

    if url.contains('/') && !url.contains(' ') {
        let parts: Vec<&str> = url.splitn(2, '/').collect();
        if parts.len() == 2 && !parts[0].is_empty() && !parts[1].is_empty() {
            return Ok((parts[0].to_string(), parts[1].to_string()));
        }
    }

    Err(github_url_error(url))
}

/// Auto-detect skill structure of a GitHub repo.
/// Returns Ok((index_type, skill_path_pattern, branch)) on success, Err(reason) on failure.
///
/// 探测响应体有帽读（2026-11-15 六轮复查补，BUG-20261114-046 同类横扫）：
/// 四处成功臂 `json()/text()` 全量读入无上界——046 横扫收口了
/// nemesis-skills 三个 registry crate，漏掉本 handler 侧探测路径（同信任
/// 域：用户可配第三方源）。帽值 = nemesis-skills registry 单一真相源
/// 16MB；blocking 响应经 [`nemesis_utils::http_cap::read_body_capped_blocking`]
/// 读入过程中断。
/// GitHub 探测 URL 构造单点（BUG-20261213-039）：owner/repo 来自用户源
/// URL 解析（parse_github_url），裸插值时 `#`/`?` 沦为 fragment/query
/// 分隔符指向错误资源——BUG-20261113-162 同族 web handler 旁路。
/// percent-encoding 过 nemesis_skills::url_enc 单一真相源；owner/repo
/// 逐段 component 语义（repo 尾段杂散 `/` 编码为 %2F → 服务端 404 诚实
/// 拒绝，而非裸 `/` 改道到另一真实仓库的目录列表）。
fn github_contents_base_url(owner: &str, repo: &str) -> String {
    use nemesis_skills::url_enc::percent_encode_component;
    format!(
        "https://api.github.com/repos/{}/{}/contents",
        percent_encode_component(owner),
        percent_encode_component(repo)
    )
}

/// raw 内容 URL 构造（BUG-20261213-039 同族）。
fn github_raw_index_url(owner: &str, repo: &str, branch: &str) -> String {
    use nemesis_skills::url_enc::percent_encode_component;
    format!(
        "https://raw.githubusercontent.com/{}/{}/{}/skills.json",
        percent_encode_component(owner),
        percent_encode_component(repo),
        percent_encode_component(branch)
    )
}

fn detect_skill_structure(owner: &str, repo: &str) -> Result<(String, String, String), String> {
    let branches = ["main", "master"];
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| format!("HTTP 客户端创建失败: {}", e))?;
    const CAP: u64 = nemesis_skills::registry::MAX_API_JSON_BODY_BYTES;

    for branch in &branches {
        let base_url = github_contents_base_url(owner, repo);

        // Mode A: skills/{slug}/SKILL.md
        let skills_url = format!("{}/skills?ref={}", base_url, branch);
        if let Ok(resp) = client
            .get(&skills_url)
            .header("User-Agent", "nemesisbot")
            .send()
            && resp.status().is_success()
            && let Ok(body) = nemesis_utils::http_cap::read_body_capped_blocking(resp, CAP)
            && let Ok(entries) = serde_json::from_slice::<Vec<serde_json::Value>>(&body)
        {
            let skill_dirs: Vec<&str> = entries
                .iter()
                .filter_map(|e| {
                    if e.get("type").and_then(|v| v.as_str()) == Some("dir") {
                        e.get("name").and_then(|v| v.as_str())
                    } else {
                        None
                    }
                })
                .take(5)
                .collect();

            let mut has_skill_md = false;
            for dir in &skill_dirs {
                // dir 来自远端响应——防御性同编码（BUG-20261213-039 单点纪律）。
                let check_url = format!(
                    "{}/skills/{}/SKILL.md?ref={}",
                    base_url,
                    nemesis_skills::url_enc::percent_encode_component(dir),
                    branch
                );
                if let Ok(r) = client
                    .get(&check_url)
                    .header("User-Agent", "nemesisbot")
                    .send()
                    && r.status().is_success()
                {
                    has_skill_md = true;
                    break;
                }
            }

            if has_skill_md {
                return Ok((
                    "github_api".to_string(),
                    "skills/{slug}/SKILL.md".to_string(),
                    branch.to_string(),
                ));
            }
        }

        // Mode C: skills.json
        let index_url = github_raw_index_url(owner, repo, branch);
        if let Ok(resp) = client
            .get(&index_url)
            .header("User-Agent", "nemesisbot")
            .send()
            && resp.status().is_success()
            && let Ok(body) = nemesis_utils::http_cap::read_body_capped_blocking(resp, CAP)
            && serde_json::from_slice::<Vec<serde_json::Value>>(&body).is_ok()
        {
            return Ok((
                "skills_json".to_string(),
                "skills.json".to_string(),
                branch.to_string(),
            ));
        }

        // Mode D: root-level {slug}/SKILL.md
        let root_url = format!("{}?ref={}", base_url, branch);
        if let Ok(resp) = client
            .get(&root_url)
            .header("User-Agent", "nemesisbot")
            .send()
            && resp.status().is_success()
            && let Ok(body) = nemesis_utils::http_cap::read_body_capped_blocking(resp, CAP)
            && let Ok(entries) = serde_json::from_slice::<Vec<serde_json::Value>>(&body)
        {
            let skip_dirs = [
                "src", "pkg", "cmd", "internal", "docs", ".github", "test", "tests", "examples",
                "scripts", "config",
            ];
            let root_dirs: Vec<&str> = entries
                .iter()
                .filter_map(|e| {
                    if e.get("type").and_then(|v| v.as_str()) == Some("dir") {
                        let name = e.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        if !skip_dirs.contains(&name) && !name.starts_with('.') {
                            Some(name)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                })
                .take(5)
                .collect();

            for dir in &root_dirs {
                let check_url = format!("{}/{}?ref={}", base_url, dir, branch);
                if let Ok(r) = client
                    .get(&check_url)
                    .header("User-Agent", "nemesisbot")
                    .send()
                    && r.status().is_success()
                    && let Ok(sub_body) = nemesis_utils::http_cap::read_body_capped_blocking(r, CAP)
                    && let Ok(sub) = serde_json::from_slice::<Vec<serde_json::Value>>(&sub_body)
                    && sub.iter().any(|e| {
                        e.get("name").and_then(|v| v.as_str()) == Some("SKILL.md")
                            && e.get("type").and_then(|v| v.as_str()) == Some("file")
                    })
                {
                    return Ok((
                        "github_api".to_string(),
                        format!("{}/SKILL.md", dir),
                        branch.to_string(),
                    ));
                }
            }
        }
    }

    Err("无法探测仓库结构，可能是网络问题或仓库不包含 Skills（4 种探测模式均未匹配）".to_string())
}

// 私有面测试：learn/parse_github_url/load_registry_config/source_add 重名臂/
// wiremock 假 ClawHub 网络臂（quality-hardening goal 冲刺）。
#[cfg(test)]
mod tests;

// AGT 覆盖率批次：Default impl + parse_github_url 条件假
// 延续臂。探测/浏览网络臂豁免（见文件头注）。
#[cfg(test)]
mod agt_tests;
