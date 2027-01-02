//! Unified path management.

use parking_lot::RwLock;
use std::path::{Component, Path, PathBuf};

/// Environment variable names.
pub const ENV_HOME: &str = "NEMESISBOT_HOME";
pub const ENV_CONFIG: &str = "NEMESISBOT_CONFIG";
pub const ENV_MCP_CONFIG: &str = "NEMESISBOT_MCP_CONFIG";
pub const ENV_SECURITY_CONFIG: &str = "NEMESISBOT_SECURITY_CONFIG";
pub const ENV_SKILLS_CONFIG: &str = "NEMESISBOT_SKILLS_CONFIG";
pub const ENV_SCANNER_CONFIG: &str = "NEMESISBOT_SCANNER_CONFIG";
pub const DEFAULT_HOME_DIR: &str = ".nemesisbot";

/// Global local mode flag.
///
/// 私有 AtomicBool（审查 SAFE-001：原 `pub static mut` 读写全靠
/// unsafe 且暴露可变本体）。唯一访问口是 [`set_local_mode`]/[`is_local_mode`]；
/// 单 bool 标志无复合不变量，Relaxed 序足够。进程级状态：并发测试仍须持有
/// ENV_LOCK（见 paths/tests.rs 契约注释）。
static LOCAL_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Singleton state for `default_path_manager()`.
static DEFAULT_MANAGER: std::sync::OnceLock<PathManager> = std::sync::OnceLock::new();

/// Path manager for NemesisBot directories and files.
pub struct PathManager {
    home_dir: RwLock<PathBuf>,
    /// Override for config path (set via setter or env var).
    config_path: RwLock<Option<PathBuf>>,
    /// Override for MCP config path.
    mcp_config_path: RwLock<Option<PathBuf>>,
    /// Override for security config path.
    security_config_path: RwLock<Option<PathBuf>>,
    /// Override for skills config path.
    skills_config_path: RwLock<Option<PathBuf>>,
}

impl PathManager {
    /// Create a new path manager.
    pub fn new() -> Self {
        let home_dir = resolve_home_dir().unwrap_or_else(fallback_home_dir);
        Self {
            home_dir: RwLock::new(home_dir),
            config_path: RwLock::new(None),
            mcp_config_path: RwLock::new(None),
            security_config_path: RwLock::new(None),
            skills_config_path: RwLock::new(None),
        }
    }

    /// Create with a specific home directory.
    pub fn with_home(home_dir: PathBuf) -> Self {
        Self {
            home_dir: RwLock::new(home_dir),
            config_path: RwLock::new(None),
            mcp_config_path: RwLock::new(None),
            security_config_path: RwLock::new(None),
            skills_config_path: RwLock::new(None),
        }
    }

    /// Get the home directory.
    pub fn home_dir(&self) -> PathBuf {
        self.home_dir.read().clone()
    }

    /// Set a custom home directory (for testing or special cases).
    ///
    /// 仅影响本实例的后续路径解析；对 `default_path_manager()` 单例调用时
    /// 进程全局生效——测试用它把单例 home 重定向到临时目录（OnceLock 首次
    /// 初始化后无法换实例，setter 是唯一的运行时重定向缝）。改完记得恢复。
    pub fn set_home_dir(&self, home_dir: PathBuf) {
        *self.home_dir.write() = home_dir;
    }

    /// Get the config file path.
    /// Priority: setter override > NEMESISBOT_CONFIG env > default (home/config.json).
    pub fn config_path(&self) -> PathBuf {
        if let Some(ref p) = *self.config_path.read() {
            return p.clone();
        }
        // set-but-empty 视同 unset（BUG-20261117-047，同 resolve_home_dir）。
        if let Ok(env_path) = std::env::var(ENV_CONFIG)
            && !env_path.is_empty()
        {
            return PathBuf::from(env_path);
        }
        self.home_dir.read().join("config.json")
    }

    /// Set a custom config path (for testing or special cases).
    pub fn set_config_path(&self, path: PathBuf) {
        *self.config_path.write() = Some(path);
    }

    /// Get the workspace directory.
    pub fn workspace(&self) -> PathBuf {
        self.home_dir.read().join("workspace")
    }

    /// Get the MCP config path.
    /// Priority: setter override > NEMESISBOT_MCP_CONFIG env > default.
    pub fn mcp_config_path(&self) -> PathBuf {
        if let Some(ref p) = *self.mcp_config_path.read() {
            return p.clone();
        }
        // set-but-empty 视同 unset（BUG-20261117-047，同 resolve_home_dir）。
        if let Ok(env_path) = std::env::var(ENV_MCP_CONFIG)
            && !env_path.is_empty()
        {
            return PathBuf::from(env_path);
        }
        self.workspace().join("config").join("config.mcp.json")
    }

    /// Set a custom MCP config path.
    pub fn set_mcp_config_path(&self, path: PathBuf) {
        *self.mcp_config_path.write() = Some(path);
    }

    /// Get the security config path.
    /// Priority: setter override > NEMESISBOT_SECURITY_CONFIG env > default.
    pub fn security_config_path(&self) -> PathBuf {
        if let Some(ref p) = *self.security_config_path.read() {
            return p.clone();
        }
        // set-but-empty 视同 unset（BUG-20261117-047，同 resolve_home_dir）。
        if let Ok(env_path) = std::env::var(ENV_SECURITY_CONFIG)
            && !env_path.is_empty()
        {
            return PathBuf::from(env_path);
        }
        self.workspace().join("config").join("config.security.json")
    }

    /// Set a custom security config path.
    pub fn set_security_config_path(&self, path: PathBuf) {
        *self.security_config_path.write() = Some(path);
    }

    /// Get the skills config path.
    /// Priority: setter override > NEMESISBOT_SKILLS_CONFIG env > default.
    pub fn skills_config_path(&self) -> PathBuf {
        if let Some(ref p) = *self.skills_config_path.read() {
            return p.clone();
        }
        // set-but-empty 视同 unset（BUG-20261117-047，同 resolve_home_dir）。
        if let Ok(env_path) = std::env::var(ENV_SKILLS_CONFIG)
            && !env_path.is_empty()
        {
            return PathBuf::from(env_path);
        }
        self.workspace().join("config").join("config.skills.json")
    }

    /// Set a custom skills config path.
    pub fn set_skills_config_path(&self, path: PathBuf) {
        *self.skills_config_path.write() = Some(path);
    }

    /// Get the audit log directory.
    pub fn audit_log_dir(&self) -> PathBuf {
        resolve_audit_log_dir_in_workspace(&self.workspace())
    }

    /// Get the sessions log directory.
    /// Chat history JSONL files are stored here, separate from session files
    /// used for LLM context recovery.
    pub fn sessions_log_dir(&self) -> PathBuf {
        resolve_session_logs_dir_in_workspace(&self.workspace())
    }

    /// Get the boundary-events sidecar directory (round-5 review fix).
    /// Turn/step boundary audit events live in `<session>.jsonl` files HERE,
    /// deliberately OUTSIDE `session_logs/` — scan_session_logs admits every
    /// `*.jsonl` in that dir, so a sidecar placed there would surface as a
    /// phantom session in the Dashboard session list.
    pub fn boundary_events_dir(&self) -> PathBuf {
        resolve_boundary_events_dir_in_workspace(&self.workspace())
    }

    /// Get the temp directory.
    pub fn temp_dir(&self) -> PathBuf {
        self.home_dir.read().join("workspace").join("temp")
    }

    /// Get the memory vector directory for enhanced memory storage.
    pub fn memory_vector_dir(&self) -> PathBuf {
        self.workspace().join("memory_vector")
    }

    /// Get agent-specific workspace.
    pub fn agent_workspace(&self, agent_id: &str) -> PathBuf {
        if agent_id.is_empty() || agent_id == "main" || agent_id == "default" {
            self.workspace()
        } else {
            self.home_dir.read().join(format!("workspace-{}", agent_id))
        }
    }
}

impl Default for PathManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Return the default singleton `PathManager`.
///
/// Mirrors the Go `DefaultPathManager()` function. Thread-safe initialization
/// via `OnceLock`.
pub fn default_path_manager() -> &'static PathManager {
    DEFAULT_MANAGER.get_or_init(PathManager::new)
}

/// Resolve the NemesisBot home directory.
///
/// Priority:
/// 1. LocalMode → `{cwd}/.nemesisbot`
/// 2. `NEMESISBOT_HOME` env → `{NEMESISBOT_HOME}/.nemesisbot`
/// 3. Exe directory → if `{exe_dir}/.nemesisbot` exists
/// 4. Auto-detect cwd → if `{cwd}/.nemesisbot` exists
/// 5. Default → `~/.nemesisbot`
///
/// （3/4 的实况是 exe 目录先于 cwd——自 init 提交即如此，测试
/// `test_resolve_home_dir_exe_dir` 以「exe directory takes precedence over
/// cwd」钉死。旧 doc 注释写反过（cwd 在前），与代码和 CLAUDE.md 三处口径
/// 已统一为本序。）
pub fn resolve_home_dir() -> Result<PathBuf, String> {
    // Priority 1: LocalMode
    let local_mode = LOCAL_MODE.load(std::sync::atomic::Ordering::Relaxed);
    if local_mode {
        let cwd = std::env::current_dir().map_err(|e| format!("cwd: {}", e))?;
        return Ok(cwd.join(DEFAULT_HOME_DIR));
    }

    // Priority 2: NEMESISBOT_HOME env var
    // set-but-empty 视同 unset（BUG-20261117-047）：docker `-e VAR=` /
    // systemd `Environment=VAR=` / shell `export VAR=` 都会留下**已设但空**
    // ——Go 蓝本 os.Getenv 对 unset 与 empty 同返回 ""（空值跳过走默认链），
    // 裸 `if let Ok(v)` 会让空串走通 → home 落 cwd 相对路径。
    if let Ok(env_home) = std::env::var(ENV_HOME)
        && !env_home.is_empty()
    {
        let expanded = expand_home(&env_home);
        return Ok(expanded.join(DEFAULT_HOME_DIR));
    }

    // Priority 3: Exe directory
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
        && exe_dir.join(DEFAULT_HOME_DIR).is_dir()
    {
        return Ok(exe_dir.join(DEFAULT_HOME_DIR));
    }

    // Priority 4: Auto-detect cwd
    let cwd = std::env::current_dir().map_err(|e| format!("cwd: {}", e))?;
    if cwd.join(DEFAULT_HOME_DIR).is_dir() {
        return Ok(cwd.join(DEFAULT_HOME_DIR));
    }

    // Priority 5: Default ~/.nemesisbot
    let home = dirs::home_dir().ok_or("cannot determine home directory")?;
    Ok(home.join(DEFAULT_HOME_DIR))
}

/// Expand ~ to home directory. 只认 `~/...`/`~\...` 前缀与裸 `~`；`~x`
/// （无斜杠）按字面量处理——与 `config::expand_tilde`/`migrate` 同口径。
/// 旧守卫 `starts_with('~') && len>1` 配 `&path[2..]` 在 `~<多字节字符>`（如
/// `~中`，NEMESISBOT_HOME 环境变量可达）时字节 2 落续字节上直接 panic。
/// `~\` 反斜杠形态（Windows 手写惯例）与 `~/` 同判。
pub fn expand_home(path: &str) -> PathBuf {
    if (path.starts_with("~/") || path.starts_with("~\\") || path == "~")
        && let Some(home) = dirs::home_dir()
    {
        if path == "~" {
            return home;
        }
        return home.join(&path[2..]);
    }
    PathBuf::from(path)
}

/// Check if local mode should be auto-detected (if.nemesisbot exists in cwd).
pub fn detect_local() -> bool {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    cwd.join(DEFAULT_HOME_DIR).is_dir()
}

/// Set the local mode flag.
pub fn set_local_mode(enabled: bool) {
    LOCAL_MODE.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// Check if local mode is enabled.
pub fn is_local_mode() -> bool {
    LOCAL_MODE.load(std::sync::atomic::Ordering::Relaxed)
}

/// `<workspace>/config` —— 子系统配置区（config.*.json；用户
/// 布局指令：子系统配置归 workspace/config，禁止丢 home 根）。
pub fn workspace_config_dir(workspace: &Path) -> PathBuf {
    workspace.join("config")
}

/// `<workspace>/config.json`（workspace 布局家族拼接点）。
///
/// ⚠️ 注意：主配置 config.json 的现行布局在 **home 根**（`<home>/config.json`，
/// 读方 `nemesis-config::load_config` / 写方 `common::config_path`，收敛见
/// path-single-source 报告债务 #1）。本函数当前**无生产调用方**，勿按函数名
/// 误当主配置路径使用。
pub fn resolve_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace.join("config.json")
}

/// Resolve MCP config path within a specific workspace.
pub fn resolve_mcp_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.mcp.json")
}

/// `<workspace>/config/approval_rules.json` —— 审批 pattern 记忆规则表
/// （auditor 自动放行查询 + 审批卡「总是允许」写入 + CLI/WSAPI
/// 管理，统一定义）。
pub fn resolve_approval_rules_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("approval_rules.json")
}

/// `<workspace>/config/skill_trust.json` —— skills / connectors 共用
/// Ed25519 信任库（同一把公钥 trust 一次，装 skills 与 connectors 双侧
/// 生效；三消费方：nemesis-skills installer 验签 / nemesis-connectors
/// signing workspace_trust_store / CLI connector trust-*。布局唯一
/// 拼接点，消费方禁止各自 join——信任库分叉 = 双侧验签结论不一致）。
pub fn resolve_skill_trust_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("skill_trust.json")
}

/// `<workspace>/config/plugin_trust.json` —— WASM 插件 Ed25519 信任库
/// （跨 crate 读/写对：nemesis-plugins-wasm install 装配期验签读 /
/// CLI `plugin trust*` 管理读写。布局唯一拼接点，消费方禁止各自
/// join——分叉 = CLI 吊销/追加对 gateway 运行时验签失效）。
pub fn resolve_plugin_trust_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("plugin_trust.json")
}

/// `<workspace>/config/eval_rules.json` —— eval 评估规则表（CLI
/// `eval rules *` 与 WSAPI `security.eval_rules.*` 统一管理；nemesisbot
/// `rules_file_path(home)` 经本函数委托同一拼接点）。
pub fn resolve_eval_rules_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("eval_rules.json")
}

/// `<workspace>/config/cors.json` —— CORS 配置（收编：原游离在
/// `<home>/config/cors.json`，同 hooks.json 为路径大迁移漏网项）。
pub fn resolve_cors_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("cors.json")
}

/// `<workspace>/config/projects.json` —— 项目注册表（对话/
/// 项目双分组；注册不拥有——删项目只解除分组，统一定义）。
pub fn resolve_projects_registry_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("projects.json")
}

/// `<workspace>/logs/gateway/` —— 网关进程每日滚动日志目录（统一
/// 收编：`nemesisbot.YYYY-MM-DD` 产物原先散在 `logs/` 根，与 security_logs/
/// cluster_logs/request_logs 等子目录混放）。
pub fn resolve_gateway_logs_dir_in_workspace(workspace: &Path) -> PathBuf {
    logs_dir_in_workspace(workspace).join("gateway")
}

/// `<workspace>/logs/checkpoints/` —— 编辑安全网 turn 快照（统一
/// 收编：原 `.checkpoints/` 散放 workspace 根，记录型数据归 logs 家族）。
pub fn resolve_checkpoints_dir_in_workspace(workspace: &Path) -> PathBuf {
    logs_dir_in_workspace(workspace).join("checkpoints")
}

/// `<workspace>/config/hooks.json` —— 钩子方言配置（收编：
/// 原先游离在 `<home>/config/hooks.json`，为 08-28 路径大迁移的漏网项；
/// 读取方经 `migrate_legacy_home_hooks_config` 一次性迁移）。
pub fn resolve_hooks_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("hooks.json")
}

/// `<workspace>/config/config.commands.json` —— 自定义 slash 命令表
/// （快捷提示词发送器；AgentLoop 改写与 Dashboard CommandsView 同源）。
pub fn resolve_commands_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.commands.json")
}

/// `<workspace>/config/config.knowledge.json` —— main 侧知识库重定向配置
/// （天工系统 v1：main home = workspace 根，与 config.cluster.json 等
/// 专题文件同目录同模式；selfbuilt agent 走
/// [`resolve_agent_knowledge_config_path_in_workspace`]）。
pub fn resolve_workspace_knowledge_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.knowledge.json")
}

/// `<workspace>/config/config.dev_env.json` —— 本机开发环境工具链资源库配置
/// （探测快照 + 用户覆盖 + 自定义工具条目；落在 workspace/config/*.json
/// 天然纳入 config.export/import 白名单）。
pub fn resolve_dev_env_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.dev_env.json")
}

/// Resolve security config path within a specific workspace.
pub fn resolve_security_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.security.json")
}

/// Resolve cluster config path within a specific workspace.
pub fn resolve_cluster_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.cluster.json")
}

/// `<workspace>/config/config.quic.json` —— QUIC 中继配置（服务端 relay 段 +
/// 客户端 client 段；QUIC 的配置不丢在集群里，解耦；统一定义）。
pub fn resolve_quic_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.quic.json")
}

/// `<workspace>/config/config.mail.json` —— 邮件基础设施子系统配置
/// （enabled 总闸 + smtp/pop3/client 各段 + notify.on；forge 分文件先例；
/// 统一定义）。
pub fn resolve_mail_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.mail.json")
}

/// `<home>/mail/` —— 邮件库根（邮件基础设施单一拼接点）。
///
/// 刻意 **home 平级**（非 workspace 内）：agent 文件工具（restrict_to_workspace
/// 围栏）结构性够不着，防 LLM 删信掩盖（能力矩阵「不可删」的路径半边）；
/// 也不在任何清理射程内（logs TTL / checkpoint gc / uploads 清扫）。
pub fn mail_dir(home: &Path) -> PathBuf {
    home.join("mail")
}

/// `<workspace>/config/vault.enc` —— 凭据 vault 加密存储（安全升级，
/// `credential-vault-and-risk-limits`；统一定义）。
pub fn resolve_vault_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("vault.enc")
}

/// Resolve skills config path within a specific workspace.
pub fn resolve_skills_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.skills.json")
}

/// Resolve scanner config path within a specific workspace.
pub fn resolve_scanner_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.scanner.json")
}

/// Resolve chat config path within a specific workspace.
pub fn resolve_chat_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.chat.json")
}

// =======================================================================
// workspace/data 派生数据区（布局确立）
// =======================================================================

/// `<home>/workspace/data` —— 运行时派生数据统一目录（nemesisbot_data.db、
/// models_catalog.json 目录缓存等）。布局唯一拼接点：改 data 区位置只改这里，
/// 所有消费方经本模块取路径，禁止各自 join。
pub fn workspace_data_dir(home_dir: &Path) -> PathBuf {
    home_dir.join("workspace").join("data")
}

/// models.dev 目录缓存文件：`<home>/workspace/data/models_catalog.json`。
/// 读写方：CLI `model catalog-update` / `model add`（nemesisbot catalog.rs）
/// + Dashboard models 页（nemesis-web models.rs）——两侧都从本函数取路径。
pub fn models_catalog_cache_path(home_dir: &Path) -> PathBuf {
    workspace_data_dir(home_dir).join("models_catalog.json")
}

/// board 讨论唤醒水位快照：`<home>/workspace/data/board_wake_state.json`。
/// 读写方：gateway worker 分支（board_bus WorkerWakeState::load_or_create，
/// worker 重启接续水位，历史 @ 不再全量重放）。
pub fn board_wake_state_path(home_dir: &Path) -> PathBuf {
    workspace_data_dir(home_dir).join("board_wake_state.json")
}

/// 旧版缓存位置（前直接丢 home 根；保留仅供读时迁移与测试播种）。
pub fn legacy_models_catalog_cache_path(home_dir: &Path) -> PathBuf {
    home_dir.join("models_catalog.json")
}

/// 读时静默迁移：把旧 home 根缓存 rename 进 workspace/data，存量部署免手动
/// 迁移、不重新下载。best-effort——失败不阻塞读路径（下次 save_cache 重建）。
pub fn migrate_legacy_models_catalog_cache(home_dir: &Path) {
    let new_path = models_catalog_cache_path(home_dir);
    let legacy = legacy_models_catalog_cache_path(home_dir);
    if !legacy.exists() || new_path.exists() {
        return;
    }
    if let Some(parent) = new_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::rename(&legacy, &new_path);
}

// =======================================================================
// workspace 布局区（路径唯一依据扩展）
// =======================================================================
//
// 背景：全仓审计发现 peers.toml / state.toml / rpc_cache / logs/* /
// sessions / state 等路径在 3+ crate 里各自 join（跨 crate 读/写对曾真实
// 分叉过，抓到 catalog 读写路径分叉）。本区把 workspace
// 布局的每个子目录收敛为唯一拼接点：改布局只改这里，消费方禁止各自拼。

/// `<home>/workspace` —— 工作空间根。
pub fn workspace_dir(home_dir: &Path) -> PathBuf {
    home_dir.join("workspace")
}

// --- uploads 区（Telegram 图片落盘 / Web 上传端点共享的暂存目录） ---

/// `<workspace>/uploads` —— 入站媒体暂存目录（多模态 goal）。
/// temp 语义：TTL 7 天周期清扫（gateway 启动 + 周期，照 task_result_store
/// 惯例）；用户点名路径 / 历史引用不受清扫影响（引用即路径，文件被清扫后
/// 水合降级为 `[图片已失效]` 占位）。
pub fn resolve_uploads_dir_in_workspace(workspace: &Path) -> PathBuf {
    workspace.join(UPLOADS_SEGMENT)
}

// --- cluster 区（peers.toml 读写方：nemesis-cluster / nemesis-web / CLI） ---

/// `<workspace>/cluster` —— 集群身份/拓扑/续行快照根目录。
pub fn cluster_dir_in_workspace(workspace: &Path) -> PathBuf {
    workspace.join("cluster")
}

/// `<workspace>/cluster/peers.toml` —— 静态节点身份 + 已知 peers。
pub fn resolve_cluster_peers_path_in_workspace(workspace: &Path) -> PathBuf {
    cluster_dir_in_workspace(workspace).join("peers.toml")
}

/// `<workspace>/cluster/state.toml` —— 运行时发现的远程节点列表。
pub fn resolve_cluster_state_path_in_workspace(workspace: &Path) -> PathBuf {
    cluster_dir_in_workspace(workspace).join("state.toml")
}

/// `<workspace>/cluster/rpc_cache` —— 集群续行快照持久化目录。
pub fn resolve_cluster_rpc_cache_dir_in_workspace(workspace: &Path) -> PathBuf {
    cluster_dir_in_workspace(workspace).join("rpc_cache")
}

/// `<workspace>/cluster/rpc_cache/results` —— B 端任务结果持久化目录
/// （`TaskResultStore` 磁盘层：A 端回调失败时结果落盘，B 重启后仍可被
/// A 端 `query_task_result` 查到；与快照同住 rpc_cache 但子目录隔离，
/// 避免快照清理误删结果文件）。
pub fn resolve_cluster_results_dir_in_workspace(workspace: &Path) -> PathBuf {
    resolve_cluster_rpc_cache_dir_in_workspace(workspace).join("results")
}

/// `<workspace>/cluster/inbox` —— 集群传输收件箱（跨 crate 读/写对：
/// nemesis-cluster `TransferSink` 落地写 / exec_workspace 应用读 /
/// nemesis-board dossier 档案补收读 / nemesisbot archive_ingest 摄取读 /
/// agent 迁移 landing 读。布局唯一拼接点，消费方禁止各自 join）。
pub fn resolve_cluster_inbox_dir_in_workspace(workspace: &Path) -> PathBuf {
    cluster_dir_in_workspace(workspace).join("inbox")
}

// --- 统一任务层（tasks.db；写方 nemesis-taskstore / nemesis-cluster / gateway 审批台账） ---

/// `<workspace>/tasks.db` —— 统一任务编排层单库（runs/attempts/approvals/
/// deliveries 四表；集群任务真相源 + 审批台账）。路径唯一依据挂此，
/// 禁止消费方各自 `workspace.join("tasks.db")`。
pub fn resolve_tasks_db_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace.join("tasks.db")
}

// --- Agent 持久实体区（agents 记录在 tasks.db；home/记忆命名空间在此） ---

/// workspace 内 **agents 树根段**名（`<workspace>/agents` 顶层的固定目录
/// 名——会话资产树 / 实体段 / 扁平存量位共用的根）。形状词表单一真相源
/// 成员：树内枚举器与任何需要该目录名的代码引用本常量或
/// [`fn@resolve_agents_root_in_workspace`]，禁止手拼字面量（源码门禁测试
/// 钉住，见 `tests/path_shape_gate.rs`）。
pub const AGENTS_ROOT_SEGMENT: &str = "agents";

/// `agents/` 树的**实体段**名（taskstore AgentRecord 的固定词段；与会话
/// 类型段 / hex id 同层不撞名）。形状词表单一真相源：树内枚举器（walk /
/// sweep / audit / 全景清单）必须引用本常量或 [`fn@resolve_agent_entities_root_in_workspace`]，
/// 禁止手拼字面量（源码门禁测试钉住，见 `tests/path_shape_gate.rs`）。
pub const ENTITY_SEGMENT: &str = "agent";

/// `agents/` 树的**home 段**名（实体 home / 会话 home 共用的末段词）。
/// 同上纪律：nemesis-path 之外禁止手拼字面量，一律引用本常量。
pub const HOME_SEGMENT: &str = "home";

/// home 内**uploads 叶子**名（会话/实体 home 的媒体暂存区）。
pub const UPLOADS_SEGMENT: &str = "uploads";

/// `<workspace>/agents` —— Agent 持久实体区根目录。树内三类段并存：
/// - 类型段（chat/project/im/…八值，会话资产树，见
///   [`resolve_typed_agent_home_in_workspace`]）；
/// - [`ENTITY_SEGMENT`] 实体段（taskstore AgentRecord 的 home，见
///   [`resolve_agent_home_in_workspace`]——`agent` 是固定词段，与会话
///   类型段 / hex id 同层不撞名）；
/// - 扁平存量位 `<id>/`（拍板 4 永久保留的旧会话位置，只读不改）。
///
/// `agent_id` 必须是受控生成的 uuid（创建点校验），禁止把用户输入直接
/// 拼进本路径。
pub fn resolve_agents_root_in_workspace(workspace: &Path) -> PathBuf {
    workspace.join(AGENTS_ROOT_SEGMENT)
}

/// `<workspace>/agents/agent` —— 实体段根（枚举器入口：全景清单 / 审计 /
/// 清扫器遍历实体 id 列表用）。点函数消费者走
/// [`fn@resolve_agent_home_in_workspace`]；只有**枚举器**需要本函数。
pub fn resolve_agent_entities_root_in_workspace(workspace: &Path) -> PathBuf {
    resolve_agents_root_in_workspace(workspace).join(ENTITY_SEGMENT)
}

/// `<home>/uploads` —— 会话/实体 home 内媒体暂存区（uploads sweeper 与
/// 上传落盘点共用；叶子名 [`UPLOADS_SEGMENT`] 单一真相源）。
pub fn resolve_uploads_dir_in_home(home: &Path) -> PathBuf {
    home.join(UPLOADS_SEGMENT)
}

/// `<workspace>/agents/agent/<id>/home` —— Agent 持久实体（taskstore
/// AgentRecord：kind=selfbuilt/project）的 home（记忆/浏览器 profile/
/// 凭据引用锚点；自建 agent 的 exec_root 亦指此处；项目 agent 的
/// exec_root=项目目录、home 元数据仍在此）。
///
/// 2026-11-30 收口（实体 home 归类 + 惰性物化）：实体 home 从旧扁平位
/// `agents/<id>/home` 收进 `agent/` 类型词段（此前与会话存量扁平位
/// 同层——`agents/` 根下裸 hex 目录「看不出是什么实体」的归类债，生产
/// 验收异常 #1）。存量迁移 boot 自愈（nemesisbot `agents::
/// migrate_entity_homes`）。`agent_id` **路径层消毒**（第十一轮横扫
/// 2026-11-27）：生产形态 uuid simple 恒等；外部输入解析出的 id
/// （WSAPI session_key 的 id 段等）经
/// [`nemesis_utils::sanitize::sanitize_agent_id`] 白名单替换——`..` /
/// 路径分隔符 / 控制字符不再进 join（曾只靠本族注释的「禁止用户输入
/// 直拼」约定，knowledge handler 实证违反可把配置写出 workspace）。
/// confine 语义：恶意形态落 `<workspace>/agents/agent/<消毒名>/`
/// （inert 目录，无越界）。派生函数（browser-profile / config /
/// knowledge config）全经本函数，单一修复点。
pub fn resolve_agent_home_in_workspace(workspace: &Path, agent_id: &str) -> PathBuf {
    resolve_agents_root_in_workspace(workspace)
        .join(ENTITY_SEGMENT)
        .join(nemesis_utils::sanitize::sanitize_agent_id(agent_id))
        .join(HOME_SEGMENT)
}

/// v3 全体会话目录（2026-11-28 计划）：`agents/{类型}/{id}/home`（类型段
/// 在场）或 `agents/{id}/home`（类型段 None = 存量扁平位，拍板 4 永久
/// 保留）。类型段值域 = `nemesis_path::session_kind::TYPE_SEGMENTS` 八值
/// （chat/project/im/cluster/board/workflow/acp/heartbeat——固定小写词，
/// 与自建 agent 的 hex id 同层不撞名），并按该白名单收窄：白名单外一律
/// 落存量扁平位——类型段是路径组件，调用方传入的值未必可信（如从盘上
/// 清单取值），`..`/绝对路径形态进不了 join（BUG-20261206-095）。
/// `agent_id` 消毒同 [`resolve_agent_home_in_workspace`]（单一真相源，
/// 白名单替换）。
///
/// 注意：`None` 臂（扁平位）是**会话**存量语义（2026-11-30 实体 home
/// 收口后实体不再落扁平位——实体走 [`resolve_agent_home_in_workspace`]
/// 的 `agent/` 段；扁平位只剩会话资产树）。会话侧「无类型段」消费方
/// 必须显式传 `None` 走本函数，不得借实体函数表达扁平语义。
pub fn resolve_typed_agent_home_in_workspace(
    workspace: &Path,
    type_segment: Option<&str>,
    agent_id: &str,
) -> PathBuf {
    let id = nemesis_utils::sanitize::sanitize_agent_id(agent_id);
    match type_segment.filter(|t| crate::session_kind::is_valid_type_segment(t)) {
        Some(t) => resolve_agents_root_in_workspace(workspace)
            .join(t)
            .join(id)
            .join(HOME_SEGMENT),
        None => resolve_agents_root_in_workspace(workspace)
            .join(id)
            .join(HOME_SEGMENT),
    }
}

/// 树内会话 chat_log 固定文件名（`agents/{类型}/{id}/home/` 之下不用
/// sanitize 键名，一律固定名——树目录本身已按会话隔离；全局平面位（存量）
/// 继续用 sanitize 键名，两套命名永不混用）。单一真相源：nemesis-agent
/// `chat_log::home_files::CHAT_LOG` 等派生常量（`.pending`/`.iqueue`/
/// `.notices` 后缀族）均由本常量合成。
pub const TYPED_HOME_CHAT_LOG: &str = "chat_log.jsonl";

/// 受控 home id 形态校验：32 位小写 hex（受控生成的 uuid simple 形态）。
/// 真相源自 nemesis-agent `session_home` 上移（v3 批次 6）：路径段形态
/// 校验属本 crate 职责，锚驱动树枚举（
/// [`anchored_tree_chat_logs_in_workspace`]）与 agent 侧分派/对账消费
/// 同源；`session_home::is_controlled_home_id` 现为委托薄包装。
pub fn is_controlled_home_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// v3 批次 6 独立直读者共享枚举：锚驱动的树内会话 chat_log 目标清单
/// `(jsonl 路径, 消毒键 stem)`。枚举源 = 平面 meta 侧车（锚恒平面位——
/// 锚必须落在不知道树的位置才可发现，v3 鸡生蛋锚点纪律）：`{safe}.meta.json`
/// 的文件名 stem 即消毒键；`home_agent_id`（[`is_controlled_home_id`]）+
/// `home_type`（[`crate::session_kind::is_valid_type_segment`]）齐全且树内
/// chat_log 已物化才产出——解析失败/锚缺席/未物化 = 该会话记录面仍在
/// 平面位，平面扫描已覆盖，跳过。纯磁盘只读，不触进程单例；检索索引
/// （nemesis-agent history_search）/画像采集/forge 学习证据（nemesis-forge）
/// 三消费方同源。结果按路径升序（read_dir 顺序是平台实现细节）。
pub fn anchored_tree_chat_logs_in_workspace(workspace: &Path) -> Vec<(PathBuf, String)> {
    let dir = resolve_session_logs_dir_in_workspace(workspace);
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for ent in rd.flatten() {
        let Ok(name) = ent.file_name().into_string() else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".meta.json") else {
            continue;
        };
        let Ok(data) = std::fs::read_to_string(ent.path()) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) else {
            continue;
        };
        let Some(id) = v
            .get("home_agent_id")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty() && is_controlled_home_id(s))
        else {
            continue;
        };
        let Some(t) = v
            .get("home_type")
            .and_then(|x| x.as_str())
            .filter(|t| crate::session_kind::is_valid_type_segment(t))
        else {
            continue;
        };
        let jsonl =
            resolve_typed_agent_home_in_workspace(workspace, Some(t), id).join(TYPED_HOME_CHAT_LOG);
        if jsonl.is_file() {
            out.push((jsonl, stem.to_string()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// `<workspace>/agents/agent/<id>/home/browser-profile` —— Agent 浏览器身份目录
/// （常驻执行体 spawn 时经 `NEMESISBOT_BROWSER_PROFILE` 注入，
/// MCP browser 工具消费为 Chromium `--user-data-dir`——登录态/cookie 跨
/// 任务与跨执行体重建保持，宿主与 agent 间、agent 相互间身份隔离）。
pub fn resolve_agent_browser_profile_in_workspace(workspace: &Path, agent_id: &str) -> PathBuf {
    resolve_agent_home_in_workspace(workspace, agent_id).join("browser-profile")
}
/// `<agent home>/config` —— Agent home 域专题配置目录构建器（home →
/// config 子目录；与 workspace 级 config/ 专题文件模式同构的 per-agent
/// 新规范）。workspace+agent_id 派生式
/// （[`resolve_agent_config_dir_in_workspace`]）委托本函数（单一真相源
/// 不分裂）；项目镜像 home（kind=PROJECT 记录的 home_path，知识库项目
/// 臂 2026-12-01）不经 workspace 重新派生，直接消费 home 域构建器。
pub fn resolve_agent_config_dir_in_home(home: &Path) -> PathBuf {
    home.join("config")
}

/// `<agent home>/config/config.knowledge.json` —— Agent home 域知识库
/// 重定向配置构建器（天工系统 v1；与 main 侧
/// [`resolve_workspace_knowledge_config_path_in_workspace`] 同 schema）。
/// selfbuilt（workspace+agent_id 派生）与项目镜像（记录 home_path 直读）
/// 两臂同源委托本函数——「知识库配置 = home/config/config.knowledge.json」
/// 单点表达。
pub fn knowledge_config_path_in_agent_home(home: &Path) -> PathBuf {
    resolve_agent_config_dir_in_home(home).join("config.knowledge.json")
}

/// `<agent home>/config/config.json` —— Agent home 域**主配置覆盖档**
/// 构建器（项目会话独立配置批 2026-12-19；与
/// [`knowledge_config_path_in_agent_home`] 同构——「会话级配置覆盖 =
/// home/config/config.json」单点表达。字段级合并语义单一真相源 =
/// nemesis-config `load_config_layered`；治理守卫见
/// `WorkspaceBoundary.protect_overlay_config`——档在写围栏
/// extra_roots 内，无守卫即自我提权面）。
pub fn config_overlay_path_in_agent_home(home: &Path) -> PathBuf {
    resolve_agent_config_dir_in_home(home).join("config.json")
}

/// `<workspace>/agents/agent/<id>/home/config` —— Agent 专题配置目录
/// （委托 [`resolve_agent_config_dir_in_home`]）。
pub fn resolve_agent_config_dir_in_workspace(workspace: &Path, agent_id: &str) -> PathBuf {
    resolve_agent_config_dir_in_home(&resolve_agent_home_in_workspace(workspace, agent_id))
}

/// `<workspace>/agents/agent/<id>/home/config/config.knowledge.json` —— Agent
/// 知识库重定向配置（天工系统 v1；委托
/// [`knowledge_config_path_in_agent_home`]，与项目镜像臂同源）。
pub fn resolve_agent_knowledge_config_path_in_workspace(
    workspace: &Path,
    agent_id: &str,
) -> PathBuf {
    knowledge_config_path_in_agent_home(&resolve_agent_home_in_workspace(workspace, agent_id))
}

/// `<workspace>/memory/agents/<id>` —— Agent 记忆命名空间物理目录
/// （增强内存 jsonl 分域；记录里的 `memory_namespace` 是逻辑键
/// `agents/<id>`，物理位置由本函数派生）。`agent_id` 同
/// [`resolve_agent_home_in_workspace`] 路径层消毒（不经 home 的独立
/// join 点，同批加固）。
pub fn resolve_agent_memory_dir_in_workspace(workspace: &Path, agent_id: &str) -> PathBuf {
    workspace
        .join("memory")
        .join("agents")
        .join(nemesis_utils::sanitize::sanitize_agent_id(agent_id))
}

// --- 看板数据区（board.db + 每日备份；写方 nemesis-board / gateway 维护循环） ---

/// `<workspace>/backups` —— board.db 每日备份目录（`board-YYYYMMDD.db`，
/// 保留份数由 config `board.backup.keep` 控制）。
pub fn resolve_board_backups_dir_in_workspace(workspace: &Path) -> PathBuf {
    workspace.join("backups")
}

/// `<workspace>/board/assets` —— 看板任务资产实体目录（Swarm：
/// `assets/<ref>` 落盘实体、asset 表存索引；不设 TTL，随所属 issue 删除
/// 级联清理）。写方 gateway（登记/下载端点）；下载端点的白名单根。
pub fn resolve_board_assets_dir_in_workspace(workspace: &Path) -> PathBuf {
    workspace.join("board").join("assets")
}

/// `<workspace>/config/asset_secret.key` —— 本节点资产下载 HMAC 密钥
/// （Swarm；64 hex = 32 字节熵，load-or-create，损坏 loud 不重置）。
pub fn resolve_asset_secret_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("asset_secret.key")
}

/// `<workspace>/config/asset_node_url.txt` —— 本节点对外 web 基址
/// （如 `http://192.168.1.10:49100`）。gateway bind 后写一次；board_asset
/// 工具 publish 时读取（跨进程一致——比进程内 OnceLock 多覆盖 CLI 场景）。
pub fn resolve_asset_node_url_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("asset_node_url.txt")
}

/// `<workspace>/config/asset_node_id.txt` —— 本节点集群 node_id。
/// gateway bind 后与 node url 同拍落盘；签发引用束时读入 bundle 的
/// `node_id` 字段——消费方 HTTP 直连不可达时凭它走集群 RPC 分块拉取
/// 兜底（读不到 = 旧网关/非集群形态，bundle 不带该字段，诚实退化）。
pub fn resolve_asset_node_id_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("asset_node_id.txt")
}

// --- 子系统配置区补充（与上方 resolve_*_config_path_in_workspace 同族） ---

/// `<workspace>/config/config.forge.json` —— Forge 自学习配置。
pub fn resolve_forge_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.forge.json")
}

/// `<workspace>/config/config.enhanced_memory.json` —— 增强内存配置。
pub fn resolve_enhanced_memory_config_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("config.enhanced_memory.json")
}

// --- 日志区（写方 nemesis-agent/cluster observer，读方 nemesis-web Logs 页） ---

/// `<workspace>/logs` —— 日志根目录。
pub fn logs_dir_in_workspace(workspace: &Path) -> PathBuf {
    workspace.join("logs")
}

/// `<workspace>/logs/request_logs` —— 主 Agent LLM 请求日志（写端 config
/// `logging.llm.request_log_dir` 的默认值；改默认值须同步这里）。
pub fn resolve_request_logs_dir_in_workspace(workspace: &Path) -> PathBuf {
    logs_dir_in_workspace(workspace).join("request_logs")
}

/// `<workspace>/logs/cluster_logs` —— 集群请求日志
/// （`{device_id}/{ts_ms}_{task_id}/` 目录结构）。
pub fn resolve_cluster_logs_dir_in_workspace(workspace: &Path) -> PathBuf {
    logs_dir_in_workspace(workspace).join("cluster_logs")
}

/// `<workspace>/logs/security_logs` —— 安全审计日志（镜像
/// [`PathManager::audit_log_dir`] 的默认布局）。
pub fn resolve_audit_log_dir_in_workspace(workspace: &Path) -> PathBuf {
    logs_dir_in_workspace(workspace).join("security_logs")
}

/// `<workspace>/security_chain` —— Merkle 审计链独立目录（BUG-6
/// 2026-11-25 远程 home 取证：链原落 `logs/security_logs/`，与普通日志同
/// 目录同权限——logs 级删除/清扫/故障波及会让审计链陪葬，破坏无痕迹
/// 可查。迁 workspace 顶层独立目录后 logs 域的任何波及不再触链）。
/// 写方 security_setup + integrity，读方 nemesis-web `logs.chain_list` /
/// `chain_verify` / security 层页 `chain_snapshot` 三方共用本真相源。
/// 注意：此目录名必须同时进 [`WORKSPACE_IGNORED_DIRS`]（checkpoint 快照
/// /fs_watcher/@补全忽略——checkpoint 恢复旧链文件会把链尾回卷造成
/// 断链，watch 把链追加当外部修改注入上下文）。
pub fn resolve_security_chain_dir_in_workspace(workspace: &Path) -> PathBuf {
    workspace.join("security_chain")
}

/// `<workspace>/security_chain/audit_chain.jsonl` —— Merkle 审计链主段
/// 文件（轮转段 `{stem}_segNNNN.jsonl` 同目录）。旧版本链在
/// `logs/security_logs/`，装配点做一次性整族搬迁（链连续性保持）。
pub fn resolve_audit_chain_path_in_workspace(workspace: &Path) -> PathBuf {
    resolve_security_chain_dir_in_workspace(workspace).join("audit_chain.jsonl")
}

/// `<workspace>/config/audit_chain_anchor.json` —— 审计链头外置锚
/// （BUG-6 修复面）：链尾 hash + 事件数落在与链目录**不同的故障域**
/// （config/），链被整链清除/截断后锚仍在 → 启动回载对账时可检测
/// 「审计链被清」痕迹（锚文件原样保留作证据，不覆盖不重写）。
pub fn resolve_audit_chain_anchor_path_in_workspace(workspace: &Path) -> PathBuf {
    workspace_config_dir(workspace).join("audit_chain_anchor.json")
}

/// `<workspace>/logs/session_logs` —— 对话历史 JSONL（镜像
/// [`PathManager::sessions_log_dir`]）。
pub fn resolve_session_logs_dir_in_workspace(workspace: &Path) -> PathBuf {
    logs_dir_in_workspace(workspace).join("session_logs")
}

/// `<workspace>/logs/boundary` —— 轮次边界事件 sidecar（镜像
/// [`PathManager::boundary_events_dir`]；必须在 session_logs 之外，否则
/// 扫描会出幻影会话）。
pub fn resolve_boundary_events_dir_in_workspace(workspace: &Path) -> PathBuf {
    logs_dir_in_workspace(workspace).join("boundary")
}

/// `<workspace>/logs/trash/sessions` —— 会话回收站。每个子
/// 目录 = 一个被删除的会话（`{deleted_at_ms}_{sanitize(key)}` 命名，内含
/// chat/boundary/meta 三件套 + trash.json 清单）。logs 根之下 = 自动进
/// checkpoint 忽略表（`WORKSPACE_IGNORED_DIRS` 含 `logs`），logs sweeper
/// 第六族按目录 mtime 整目录 TTL 清扫；写端 nemesis-agent `chat_trash`，
/// 读方 nemesis-web sessions handler + nemesisbot sweeper 三方共用本真相源。
pub fn resolve_trash_sessions_dir_in_workspace(workspace: &Path) -> PathBuf {
    logs_dir_in_workspace(workspace)
        .join("trash")
        .join("sessions")
}

// --- home 根 logs 区（不属于 workspace 的运行日志） ---

/// `<home>/logs` —— home 根日志区（LLM 请求 spill 等超大临时外溢）。
pub fn home_logs_dir(home_dir: &Path) -> PathBuf {
    home_dir.join("logs")
}

/// `<home>/logs/spill` —— 【已废弃位置，迁回 workspace】LLM 请求
/// 外溢目录的旧位置。设计（docs/PLAN 更新清单条目，本地档案）
/// 指定 `<workspace>/logs/spill`：spill 定位器文件必须落在
/// `restrict_to_workspace` 限制范围内，agent 的 file 工具才读得到全文；
/// 实现期曾漂移到 home 根，且路径收敛只验证了内部一致性、
/// 未对照设计规格，把漂移固化了下来。新代码一律用
/// [`resolve_spill_dir_in_workspace`]；本函数保留供历史 spill 数据迁移
/// （把旧 `<home>/logs/spill` 内容搬进新根）参考。
pub fn resolve_spill_dir_for_home(home_dir: &Path) -> PathBuf {
    home_logs_dir(home_dir).join("spill")
}

/// `<workspace>/logs/spill` —— LLM 请求外溢目录（agent_factory 写 / Logs 页
/// 读）。设计指定位置：处于 restrict_to_workspace 限制范围内，agent 可
/// 回读定位器指向的全文。
pub fn resolve_spill_dir_in_workspace(workspace: &Path) -> PathBuf {
    logs_dir_in_workspace(workspace).join("spill")
}

/// `<workspace>/logs/compaction` —— 压缩工件化档案目录（B3：压缩采纳时
/// 被覆盖段工具结果原文按会话存档 + index.md 索引；摘要带目录指针，agent
/// read_file/grep 回读原文）。同 spill：处于 restrict_to_workspace 范围内。
pub fn resolve_compaction_archive_dir_in_workspace(workspace: &Path) -> PathBuf {
    logs_dir_in_workspace(workspace).join("compaction")
}

// --- 状态/会话区 ---

/// `<workspace>/sessions` —— LLM 上下文恢复用 session JSON。
pub fn resolve_sessions_dir_in_workspace(workspace: &Path) -> PathBuf {
    workspace.join("sessions")
}

/// `<workspace>/sessions/todo_{sanitize(session_key)}.json` —— 会话 todo
/// 清单文件（2026-11-05 单一真相源）。写（todowrite 工具）/ 读（todo_get
/// handler、todo 收尾提醒 hook）/ 回收站寻址（chat_trash 四件套）全部
/// 走本函数——此前三处消费点各自复制 `sanitize + resolve + format` 推导，
/// 会话删除/清空链路又都不感知 todo 文件，删会话留孤儿（2026-11-05
/// bin 实例实证）。消毒用 `sanitize_path_segment`（对运行时键族映射
/// 一致，含 `..`/超长兜底；SAN-05/F-U4-4 同源）。
pub fn session_todo_file_in_workspace(workspace: &Path, session_key: &str) -> PathBuf {
    resolve_sessions_dir_in_workspace(workspace).join(format!(
        "todo_{}.json",
        nemesis_utils::sanitize::sanitize_path_segment(session_key)
    ))
}

/// `<workspace>/state` —— 运行时状态目录（gateway.json、workspace_state）。
pub fn resolve_state_dir_in_workspace(workspace: &Path) -> PathBuf {
    workspace.join("state")
}

/// `<workspace>/state/gateway.json` —— gateway 运行状态
/// （gateway 写 / dashboard、estop CLI 读）。
pub fn resolve_gateway_state_path_in_workspace(workspace: &Path) -> PathBuf {
    resolve_state_dir_in_workspace(workspace).join("gateway.json")
}

// --- 技能区 ---

/// `<workspace>/skills` —— 已安装技能根目录。
pub fn skills_dir_in_workspace(workspace: &Path) -> PathBuf {
    workspace.join("skills")
}

/// `<workspace>/skills/.cache` —— 技能搜索磁盘缓存目录。
pub fn resolve_skills_cache_dir_in_workspace(workspace: &Path) -> PathBuf {
    skills_dir_in_workspace(workspace).join(".cache")
}

// =======================================================================
// Top-level resolve functions (match Go's ResolveConfigPath, etc.)
// =======================================================================

/// Minimal config struct for workspace path resolution.
/// Avoids circular dependency by doing a minimal JSON load.
#[derive(serde::Deserialize)]
struct MinimalConfig {
    #[serde(default)]
    agents: MinimalAgents,
}

#[derive(serde::Deserialize, Default)]
struct MinimalAgents {
    #[serde(default)]
    defaults: MinimalDefaults,
}

#[derive(serde::Deserialize, Default)]
struct MinimalDefaults {
    #[serde(default)]
    workspace: String,
}

impl MinimalConfig {
    fn workspace_path(&self) -> Option<PathBuf> {
        let ws = &self.agents.defaults.workspace;
        if ws.is_empty() {
            return None;
        }
        // `~\` 反斜杠形态与 `~/` 同判（展开）——本函数
        // 是 MCP/security/skills/scanner 四个 resolve_*_config_path 的
        // workspace 来源，字面量穿透会把配置路径落到 cwd 下 `~` 目录。
        // 裸 `~`（BUG-20261114-014）：家族纪律（expand_home /
        // config::expand_tilde 同口径「裸 ~ = home」）在此变体上漏了裸形态
        // ——`workspace: "~"` 落到字面 `~` 目录，四个 side-config 与主
        // workspace（走 expand_tilde，正确落 home）分叉。home 不可判定时
        // 返回 None 落默认布局（诚实降级），不回字面量。
        if ws == "~" {
            return dirs::home_dir();
        }
        if (ws.starts_with("~/") || ws.starts_with("~\\"))
            && let Some(home) = dirs::home_dir()
        {
            return Some(home.join(&ws[2..]));
        }
        Some(PathBuf::from(ws))
    }
}

/// Try to load a minimal config to resolve workspace path.
fn load_config_for_workspace(config_path: &Path) -> Option<MinimalConfig> {
    let data = nemesis_utils::fsutil::read_config_string(config_path).ok()?;
    serde_json::from_str::<MinimalConfig>(&data).ok()
}

/// Resolve the main configuration file path.
/// Priority: NEMESISBOT_CONFIG env > LocalMode/auto-detect > Default.
pub fn resolve_config_path() -> PathBuf {
    // set-but-empty 视同 unset（BUG-20261117-047，同 PathManager::config_path）。
    if let Ok(env_path) = std::env::var(ENV_CONFIG)
        && !env_path.is_empty()
    {
        return PathBuf::from(env_path);
    }

    let home_dir = resolve_home_dir().unwrap_or_else(fallback_home_dir);

    home_dir.join("config.json")
}

/// Fallback home directory when `resolve_home_dir()` fails.
/// Exposed for testability；起主 crate `common::resolve_home`
/// 委托 [`resolve_home_dir`] 时同款兜底（home 解析单一真相源的组成部分）。
pub fn fallback_home_dir(_: String) -> PathBuf {
    dirs::home_dir()
        .map(|h| h.join(DEFAULT_HOME_DIR))
        .unwrap_or_else(|| PathBuf::from(".nemesisbot"))
}

/// Resolve the MCP configuration file path.
/// Priority: NEMESISBOT_MCP_CONFIG env > workspace/config/config.mcp.json > default.
pub fn resolve_mcp_config_path() -> PathBuf {
    // set-but-empty 视同 unset（BUG-20261117-047，同 PathManager::mcp_config_path）。
    if let Ok(env_path) = std::env::var(ENV_MCP_CONFIG)
        && !env_path.is_empty()
    {
        return PathBuf::from(env_path);
    }

    let home_dir = resolve_home_dir().unwrap_or_else(fallback_home_dir);

    let config_path = home_dir.join("config.json");
    if let Some(cfg) = load_config_for_workspace(&config_path)
        && let Some(workspace) = cfg.workspace_path()
    {
        return workspace.join("config").join("config.mcp.json");
    }

    home_dir.join("config.mcp.json")
}

/// Resolve the security configuration file path.
/// Priority: NEMESISBOT_SECURITY_CONFIG env > workspace/config/config.security.json > default.
pub fn resolve_security_config_path() -> PathBuf {
    // set-but-empty 视同 unset（BUG-20261117-047，同 PathManager::security_config_path）。
    if let Ok(env_path) = std::env::var(ENV_SECURITY_CONFIG)
        && !env_path.is_empty()
    {
        return PathBuf::from(env_path);
    }

    let home_dir = resolve_home_dir().unwrap_or_else(fallback_home_dir);

    let config_path = home_dir.join("config.json");
    if let Some(cfg) = load_config_for_workspace(&config_path)
        && let Some(workspace) = cfg.workspace_path()
    {
        return workspace.join("config").join("config.security.json");
    }

    home_dir.join("config.security.json")
}

/// Resolve the skills configuration file path.
/// Priority: NEMESISBOT_SKILLS_CONFIG env > workspace/config/config.skills.json > default.
pub fn resolve_skills_config_path() -> PathBuf {
    // set-but-empty 视同 unset（BUG-20261117-047，同 PathManager::skills_config_path）。
    if let Ok(env_path) = std::env::var(ENV_SKILLS_CONFIG)
        && !env_path.is_empty()
    {
        return PathBuf::from(env_path);
    }

    let home_dir = resolve_home_dir().unwrap_or_else(fallback_home_dir);

    let config_path = home_dir.join("config.json");
    if let Some(cfg) = load_config_for_workspace(&config_path)
        && let Some(workspace) = cfg.workspace_path()
    {
        return workspace.join("config").join("config.skills.json");
    }

    home_dir.join("config.skills.json")
}

/// Resolve the scanner configuration file path.
/// Priority: NEMESISBOT_SCANNER_CONFIG env > workspace/config/config.scanner.json > default.
pub fn resolve_scanner_config_path() -> PathBuf {
    // set-but-empty 视同 unset（BUG-20261117-047，同族其余 resolve_*_config_path）。
    if let Ok(env_path) = std::env::var(ENV_SCANNER_CONFIG)
        && !env_path.is_empty()
    {
        return PathBuf::from(env_path);
    }

    let home_dir = resolve_home_dir().unwrap_or_else(fallback_home_dir);

    let config_path = home_dir.join("config.json");
    if let Some(cfg) = load_config_for_workspace(&config_path)
        && let Some(workspace) = cfg.workspace_path()
    {
        return workspace.join("config").join("config.scanner.json");
    }

    home_dir.join("config.scanner.json")
}

// ---------------------------------------------------------------------------
// Path comparison normalization (canonicalize_for_compare)
// ---------------------------------------------------------------------------

/// 比较用规范化：canonicalize 成功 → 返回剥掉 Windows verbatim 前缀的真实
/// 路径；失败（path 不存在，create 前守卫的常态）→ 找**最长的存在祖先**做
/// canonicalize（解析 8.3 短名 / 符号链接 / 大小写等一切表示差异），剩余
/// 词法尾巴接在规范化祖先上继续消解；连存在祖先都没有 → 纯词法规范化。
///
/// 为什么不能只用「整体 canonicalize 失败 → 词法原样」：path 不存在时词法
/// 回退保留输入的原始表示，而存在的对侧（root/workspace）被 canonicalize
/// 成卷上真实表示——Windows 上路径含 8.3 短名（如 `RUNNER~1`，用户名
/// \> 8 字符的机器常态）或大小写不同时，component 前缀/相等比较恒 false。
/// CI runner（`C:\Users\RUNNER~1\...`）首次在 nemesis-sandbox
/// 写守卫暴露；本函数是全库统一的比较规范化入口（sandbox 写守卫 /
/// security ABAC workspace 校验 / forge 路径守卫 / agent touch 链比较）。
///
/// 尾巴里的 `..` 语义：可出栈则出栈；出到底（根/盘符）则保留为 `..` 逃逸
/// 标记，让 starts_with 前缀判断自然拒绝逃逸路径。
///
/// 悬空符号链接（BUG-20261121-059）：canonicalize 失败 ≠「path 不存在」
/// ——末段组件本身是符号链接入口而链接目标不存在（悬空）时 canonicalize
/// 同样失败。该形态此前滑进「最长存在祖先 + 词法尾巴」分支，归一结果 =
/// canon(祖先) + [链接名] 落在界内 → 围栏放行 → 后续写操作跟随悬空 file
/// symlink 在**界外**创建目标文件（实机复现：`ws\evil.txt → <界外>
/// real_target.txt` 写入成功）。判定面用 `symlink_metadata`（不跟随末段，
/// 悬空存在性可判）：末段是符号链接而整体 canonicalize 失败 = 真实位置
/// 未知 = 保守判界外。返回带前导 `..` 的标记路径——它是**纯比较值**（全部
/// 消费方只做 starts_with/等值比较，不解引用）：首组件 ParentDir 使其对
/// 任何真实根的前缀比较恒 false，等值比较也恒 false；父目录为悬空链接的
/// 路径不受影响（写操作在 OS 层 ENOENT 诚实失败，无逃逸面）。
pub fn canonicalize_for_compare(path: &Path) -> PathBuf {
    if let Ok(p) = std::fs::canonicalize(path) {
        return strip_verbatim(p);
    }
    if std::fs::symlink_metadata(path)
        .map(|m| m.is_symlink())
        .unwrap_or(false)
    {
        // 末段是符号链接入口而 canonicalize 失败 = 悬空链接 → 逃逸标记
        //（跳过 Prefix/RootDir 构建相对标记；前导 `..` 保证对任何真实根
        // 的前缀/等值比较恒 false）。
        let mut marker = PathBuf::new();
        marker.push("..");
        for comp in path.components() {
            match comp {
                Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
                other => marker.push(other.as_os_str()),
            }
        }
        return marker;
    }
    // 逐级向上找最靠近 path 的存在祖先（更近的都 canonicalize 失败了，
    // 第一个成功的即最长存在祖先）。盘根/根目录总存在，通常走不到兜底。
    for anc in path.ancestors().skip(1) {
        if let Ok(p) = std::fs::canonicalize(anc) {
            let mut out = strip_verbatim(p);
            let tail = path.components().skip(anc.components().count());
            for comp in tail {
                match comp {
                    Component::CurDir => {}
                    Component::ParentDir => {
                        if !out.pop() {
                            out.push("..");
                        }
                    }
                    other => out.push(other.as_os_str()),
                }
            }
            return out;
        }
    }
    normalize_lexical(path)
}

/// 剥 `\\?\C:\...` / `\\?\UNC\...` verbatim 前缀（非 Windows 原样返回），
/// 使 canonicalize 结果与词法路径可直接比较。
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.as_os_str().to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{}", rest))
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        p
    }
}

/// Win32 守卫比较归一（BUG-20261220-014）：按 `\`/`/` 切组件，非纯点/空格
/// 组件剥掉尾部 `.` 与空格后以 `\` 重连。Windows 文件 API 打开路径时逐组
/// 件剥尾部点/空格——`config.json.` 的真实落点是 `config.json`、`logs.\x`
/// 落 `logs\x`；守卫按词法形态比对即被变体绕过（BUG-20261220-004 大小写
/// 类的首写窗伴生缺口：缺席窗口 canonicalize 失败走「存在祖先 + 词法尾
/// 巴」，尾巴保留变体形态）。纯点/空格组件（`..`/`.`/`...`）原样保留：
/// 探针实证其打开即 NotFound（归一成空组件后不可达，非重定向向量），保守
/// 不动避免破坏 `..` 出栈语义。仅 Windows 路径语义——非 Windows 点/空格
/// 敏感，变体是真不同路径，调用方须在 cfg(windows) 分支内使用。
pub fn normalize_win32_trailing_components(s: &str) -> String {
    s.split(['\\', '/'])
        .map(|c| {
            if c.bytes().all(|b| b == b'.' || b == b' ') {
                c
            } else {
                c.trim_end_matches(['.', ' '])
            }
        })
        .collect::<Vec<&str>>()
        .join("\\")
}

/// 词法规范化（不碰文件系统）：消掉 `.`，解析掉能解析的 `..`；
/// 根部的 `..` 保留（向上逃逸留在路径里，前缀判断自然不命中）。
/// 组件重建的天然产物：分隔符统一为平台原生形态（Windows 下混合
/// `C:/a\.b` 重建为纯 `\`；`..` 词法解析对含符号链接的路径可能与
/// 文件系统真相不符——显示/比较场景用，语义敏感路径走
/// [`canonicalize_for_compare`]）。
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

// --- Workspace 遍历忽略表 ---
//
// 消费方：nemesis-agent `fs_watcher`（watch 事件过滤）+ nemesis-web
// `fs` handler（@补全目录遍历）。两处此前/原本会各写一份并漂移，收敛
// 到 nemesis-path（双方共同依赖的底层 crate）。

/// 目录/组件名忽略：workspace 相对路径任一组件命中即整棵子树忽略。
/// 覆盖 VCS/构建产物与运行时属主子树（会话流水、影子 git、rpc_cache、
/// 看板 db、catalog 派生数据、热重载配置、sandboxie runtime、图像生成
/// 产物）。补全常见构建/虚拟环境产物目录。
/// 补 `images`（generate_image 落点，上线
/// 时漏更——watch 把 agent 刚生成的图当外部修改注入上下文 + @补全把
/// 二进制 PNG 当项目文件列出）。
/// 补 `security_chain`（BUG-6：Merkle 审计链独立目录——checkpoint
/// 快照/恢复旧链文件会把链尾回卷造成断链，且链文件不该出现在用户可
/// rewind 的快照面；fs_watcher 把链追加当外部修改注入上下文；@补全把
/// 链段当项目文件列出）。
/// 补 `sessions`（BUG-20261206-093：SessionStore 每轮 save / todowrite /
/// chat_dedup sidecar 全落此目录且都不是 write_file 族工具写——self-write
/// 窗口不覆盖，漏表=每轮把系统自己的写谎报成「外部修改（非本会话操作）」
/// 注入 `<external_changes>`，并挤占 ≤32 缓冲逐出真外部变更）。
/// 补 `state`（同族：gateway.json 等运行时状态，布局定义即运行时属主，
/// 见 [`resolve_state_dir_in_workspace`]）。
pub const WORKSPACE_IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    "out",
    "bin",
    ".next",
    "venv",
    ".venv",
    "__pycache__",
    "logs",
    "uploads",
    "images",
    "memory",
    "cluster",
    "board",
    "data",
    "config",
    "tools",
    "security_chain",
    // v3 全体会话目录树（`agents/{类型}/{uuid}/home/`，2026-11-28 计划
    // 批次 1）：记录面进树后 fs_watcher 会把每个会话首写当外部修改注入
    // 上下文、@补全会把树内固定名（chat_log.jsonl/todo.json 等）当项目
    // 文件列出——整树属主，与 logs 同款忽略。
    "agents",
    // 看板项目树（`board-projects/<项目>/`，2026-12-03）：系统自有子树，
    // 项目登记时自带 git 基线仓库（`ensure_git_baseline` 对本子树豁免嵌套
    // 守卫——基线是交付捕获的锚点，缺席 = 交付证据闸必熔断，board-uat3
    // 计算器R2 实录）。退出本表 = 嵌套 .git 污染 checkpoint 影子库语义。
    "board-projects",
    // BUG-20261206-093：运行时状态/会话恢复目录（SessionStore 每轮 save、
    // todowrite、chat_dedup sidecar、gateway.json），非项目内容，与 logs
    // 同款整树忽略。
    "sessions",
    "state",
    // BUG-20261218-010：看板派发镜像区（`.board/requirement.md` 需求文档
    // 镜像，系统管理非交付物）——交付捕获/快照排除不得依赖项目
    // .gitignore 配合（存量项目无 `.board/` 行）。
    ".board",
];

/// 文件扩展名忽略（如 `*.jsonl` 会话流水、sqlite 主/侧车文件）。
pub const WORKSPACE_IGNORED_EXTS: &[&str] = &["jsonl", "db", "db-wal", "db-shm", "sqlite"];

/// 通用构建产物/依赖目录（跨语境几乎不可能是用户内容）——**扩展根快照
/// 精简忽略表**（2026-12-25 统一围栏提交前复审拍板）。checkpoint 扩展根
/// 模式用本表而非 [`WORKSPACE_IGNORED_DIRS`]：全表含 `images`/`bin`/
/// `logs`/`config` 等主 workspace 语境条目，对用户挂载的项目/资产目录是
/// 误伤（内容进不了快照 = rewind 不覆盖，盲区换位置）；本表只收「任何
/// 语境都不该快照」的构建产物/依赖，防无 `.gitignore` 大目录（资产库/
/// 交付盘类附加目录）的全量哈希。必须是 [`WORKSPACE_IGNORED_DIRS`] 的
/// 子集（tests 的子集断言钉死，两表各自维护的漂移防线）。
pub const UNIVERSAL_IGNORED_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    ".next",
    "venv",
    ".venv",
    "__pycache__",
];

/// 扩展根快照精简忽略判定（语义同 [`is_workspace_ignored`]，词表用
/// [`UNIVERSAL_IGNORED_DIRS`]；**不带扩展名忽略**——`jsonl`/`db` 等扩展
/// 名条目是主 workspace 运行时属主语义，对挂载目录可能是内容，静默忽略
/// = 永久 rewind 盲区）。调用方约定同 [`is_workspace_ignored`]：传相对
/// 路径，根自身的名字（哪怕叫 `target`）不参与匹配。
pub fn is_universal_ignored(rel: &Path) -> bool {
    let ignored_dir = |name: &str| {
        UNIVERSAL_IGNORED_DIRS
            .iter()
            .any(|d| d.eq_ignore_ascii_case(name))
    };
    rel.components()
        .any(|c| c.as_os_str().to_str().map(ignored_dir).unwrap_or(false))
}

/// Workspace 相对路径是否被忽略表命中（目录组件或扩展名，大小写不敏感）。
/// 调用方必须先剥掉 workspace 根前缀——根自身的名字（哪怕叫 `target`）
/// 不参与匹配（见 fs_watcher 同款语义）。
pub fn is_workspace_ignored(rel: &Path) -> bool {
    let ignored_dir = |name: &str| {
        WORKSPACE_IGNORED_DIRS
            .iter()
            .any(|d| d.eq_ignore_ascii_case(name))
    };
    if rel
        .components()
        .any(|c| c.as_os_str().to_str().map(ignored_dir).unwrap_or(false))
    {
        return true;
    }
    match rel.extension().and_then(|e| e.to_str()) {
        Some(ext) => WORKSPACE_IGNORED_EXTS
            .iter()
            .any(|e| e.eq_ignore_ascii_case(ext)),
        None => false,
    }
}

/// Windows 保留名路径判定（checkpoint 快照跳过族单一真相源，2026-12-29
/// BUG：字面 `nul` 文件打挂扩展根整根快照，横幅
/// `checkpoint_xroot_tree 写入失败 … invalid path: 'tools/McpTest/nul';
/// class=Index (10)`）。
///
/// 逐字节镜像 libgit2 1.9.7（git2 0.21 vendored）Windows 构建的 index
/// 路径校验拒收面：`index.c::index_entry_create` 对 from_workdir 路径加
/// `GIT_PATH_REJECT_WORKDIR_DEFAULTS` = FILESYSTEM_DEFAULTS（Windows:
/// EMPTY_COMPONENT | TRAVERSAL | BACKSLASH | TRAILING_DOT | TRAILING_SPACE
/// | TRAILING_COLON | DOS_PATHS | NT_CHARS，`fs_path.h:640`）| DOT_GIT
/// （Windows 升级 LITERAL + NTFS，`path.c::dotgit_flags`）。命中 = 该路径
/// 一旦进 `index.add_all` 必被 `invalid path: …; class=Index` 拒收并打挂
/// 整个 add_all（单一文件拖垮整根快照）。
///
/// **调用方语义**：命中者按未纳管文件跳过（不进快照、rewind 不触碰——
/// checkout 恢复同样会被拒收，进快照也无意义），绝不改名/删用户文件；
/// 跳过方打限频 warn。
///
/// **从宽原则**：宁可多跳（快照小盲区）不可少跳（整根打挂）。非 UTF-8
/// 路径无法逐组件判保留名，当命中处理。libgit2 升级若扩拒收面（如
/// 上标数字 COM¹），新形态会再红出来再补——本函数按 1.9.7 实况书写，
/// 不预支未来版本。
///
/// 参数约定：相对路径、`/` 分隔（git2 add_all 回调形态）；自切组件，
/// 不依赖 `Path::components` 的平台分隔符行为（`\` 在本判定里是拒收
/// 字符本身）。
pub fn is_windows_reserved_path(rel: &Path) -> bool {
    let Some(s) = rel.to_str() else {
        return true; // 非 UTF-8：从宽跳过
    };
    s.split('/').any(is_windows_reserved_component)
}

/// 单组件判定（[`is_windows_reserved_path`] 谓词主体，规则序与 libgit2
/// validate_component / validate_repo_component 一一对应）。
fn is_windows_reserved_component(comp: &str) -> bool {
    let b = comp.as_bytes();
    if b.is_empty() {
        return true; // EMPTY_COMPONENT
    }
    if b == b"." || b == b".." {
        return true; // TRAVERSAL
    }
    for &c in b {
        // BACKSLASH + NT_CHARS 逐字符拒收：`< > : " | ? * \` 与 <0x20
        // （`\` 两表都在；冒号组件的尾点/尾空格/ADS 变体随之全被覆盖）
        if c < 0x20 || matches!(c, b'<' | b'>' | b':' | b'"' | b'|' | b'?' | b'*' | b'\\') {
            return true;
        }
    }
    // TRAILING_DOT / TRAILING_SPACE（含冒号组件已被上闸拒收，尾字符即
    // 文件名尾字符；libgit2 ntfs_end_of_filename 的冒号截断语义在此等价）
    let last = b[b.len() - 1];
    if last == b'.' || last == b' ' {
        return true;
    }
    let lower = comp.to_ascii_lowercase();
    if lower == ".git" || lower == "git~1" {
        // DOT_GIT_LITERAL + DOT_GIT_NTFS 保留名表 `{.git, GIT~1}`
        // （repository.h:29,35）：精确组件拒（大小写不敏感）；前缀变体
        // `.gitignore`/`.gitmodules`/`git~1abc` libgit2 放行，同语义
        // （带 `\`/`:` 的前缀攻击形态已被 NT_CHARS 闸覆盖）。
        return true;
    }
    is_dos_reserved_device(b)
}

/// DOS 保留设备名词干判定（libgit2 `validate_dospath`，fs_path.c:1591
/// 精确镜像）：词干命中 +（词干长==len，或下一字符恰为 `.`/`:`）才拒；
/// 词干后接其他字符（`nulx`/`auxiliary`/`com10`）整词当普通名放行。
/// COM/LPT 要求第 4 字符 `1`-`9`——**COM0/LPT0 不是保留名**。
fn is_dos_reserved_device(b: &[u8]) -> bool {
    if b.len() < 3 {
        return false;
    }
    const THREE: [&[u8]; 4] = [b"con", b"prn", b"aux", b"nul"];
    if THREE.iter().any(|p| b[..3].eq_ignore_ascii_case(p)) {
        return b.len() == 3 || b[3] == b'.' || b[3] == b':';
    }
    if b.len() >= 4
        && (b[..3].eq_ignore_ascii_case(b"com") || b[..3].eq_ignore_ascii_case(b"lpt"))
        && (b'1'..=b'9').contains(&b[3])
    {
        return b.len() == 4 || b[4] == b'.' || b[4] == b':';
    }
    false
}

#[cfg(test)]
mod tests;
