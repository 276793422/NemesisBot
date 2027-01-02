//! Security types: OperationType, DangerLevel, etc.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;

/// Operation type classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OperationType {
    // File operations
    FileRead,
    FileWrite,
    FileDelete,
    // Directory operations
    DirRead,
    DirCreate,
    DirDelete,
    // Process operations
    ProcessExec,
    ProcessSpawn,
    ProcessKill,
    ProcessSuspend,
    // Network operations
    NetworkDownload,
    NetworkUpload,
    NetworkRequest,
    // Hardware operations
    HardwareI2C,
    HardwareSPI,
    HardwareGPIO,
    // System operations
    SystemShutdown,
    SystemReboot,
    SystemConfig,
    SystemService,
    SystemInstall,
    // Registry operations
    RegistryRead,
    RegistryWrite,
    RegistryDelete,
    // 进程内编排/查询/交互（无外部副作用或副作用经自闸二次过滤）：
    // 定时器、会话内问答卡、静态表查询、子代理/工作流触发（其内部工具
    // 调用各自过闸）。 盲点修复配套：给「纯内置编排面」一个诚实的
    // LOW 档家，避免它们误挂 ProcessExec/Network* 名实不符的档位。
    Internal,
    // 紫微系统（三方程序受控接管）：附加/注入/原语调用/hook 子工具。
    // CRITICAL——把代码送进三方进程并调用其内部函数，风险量级与
    // ProcessExec 同档；审批矩阵见紫微总控 （配置期每步审批卡，
    // 使用期按 profile run_policy）。
    Ziwei,
}

impl fmt::Display for OperationType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::FileRead => "file_read",
            Self::FileWrite => "file_write",
            Self::FileDelete => "file_delete",
            Self::DirRead => "dir_read",
            Self::DirCreate => "dir_create",
            Self::DirDelete => "dir_delete",
            Self::ProcessExec => "process_exec",
            Self::ProcessSpawn => "process_spawn",
            Self::ProcessKill => "process_kill",
            Self::ProcessSuspend => "process_suspend",
            Self::NetworkDownload => "network_download",
            Self::NetworkUpload => "network_upload",
            Self::NetworkRequest => "network_request",
            Self::HardwareI2C => "hardware_i2c",
            Self::HardwareSPI => "hardware_spi",
            Self::HardwareGPIO => "hardware_gpio",
            Self::SystemShutdown => "system_shutdown",
            Self::SystemReboot => "system_reboot",
            Self::SystemConfig => "system_config",
            Self::SystemService => "system_service",
            Self::SystemInstall => "system_install",
            Self::RegistryRead => "registry_read",
            Self::RegistryWrite => "registry_write",
            Self::RegistryDelete => "registry_delete",
            Self::Internal => "internal",
            Self::Ziwei => "ziwei",
        };
        write!(f, "{}", s)
    }
}

/// Danger level for operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DangerLevel {
    Low = 0,
    Medium = 1,
    High = 2,
    Critical = 3,
}

impl fmt::Display for DangerLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Low => write!(f, "LOW"),
            Self::Medium => write!(f, "MEDIUM"),
            Self::High => write!(f, "HIGH"),
            Self::Critical => write!(f, "CRITICAL"),
        }
    }
}

/// Get danger level for an operation type.
pub fn get_danger_level(op: OperationType) -> DangerLevel {
    match op {
        OperationType::FileRead | OperationType::DirRead | OperationType::Internal => {
            DangerLevel::Low
        }
        OperationType::NetworkDownload | OperationType::NetworkRequest => DangerLevel::Medium,
        OperationType::FileWrite
        | OperationType::FileDelete
        | OperationType::DirCreate
        | OperationType::DirDelete
        | OperationType::ProcessSpawn => DangerLevel::High,
        OperationType::ProcessExec
        | OperationType::ProcessKill
        | OperationType::SystemShutdown
        | OperationType::SystemReboot
        | OperationType::SystemConfig
        | OperationType::SystemService
        | OperationType::SystemInstall
        | OperationType::RegistryWrite
        | OperationType::RegistryDelete
        | OperationType::Ziwei => DangerLevel::Critical,
        _ => DangerLevel::Medium,
    }
}

/// Display slug 的逆解析（connector 动态工具把清单 per-op 风险投影成
/// slug 经 metadata 传给管线的唯一通道；静态表无法感知动态 op 风险）。
/// 全 variant 显式 match——OperationType 加 variant 时此处漏臂编译报错。
pub fn operation_type_from_slug(slug: &str) -> Option<OperationType> {
    Some(match slug {
        "file_read" => OperationType::FileRead,
        "file_write" => OperationType::FileWrite,
        "file_delete" => OperationType::FileDelete,
        "dir_read" => OperationType::DirRead,
        "dir_create" => OperationType::DirCreate,
        "dir_delete" => OperationType::DirDelete,
        "process_exec" => OperationType::ProcessExec,
        "process_spawn" => OperationType::ProcessSpawn,
        "process_kill" => OperationType::ProcessKill,
        "process_suspend" => OperationType::ProcessSuspend,
        "network_download" => OperationType::NetworkDownload,
        "network_upload" => OperationType::NetworkUpload,
        "network_request" => OperationType::NetworkRequest,
        "hardware_i2c" => OperationType::HardwareI2C,
        "hardware_spi" => OperationType::HardwareSPI,
        "hardware_gpio" => OperationType::HardwareGPIO,
        "system_shutdown" => OperationType::SystemShutdown,
        "system_reboot" => OperationType::SystemReboot,
        "system_config" => OperationType::SystemConfig,
        "system_service" => OperationType::SystemService,
        "system_install" => OperationType::SystemInstall,
        "registry_read" => OperationType::RegistryRead,
        "registry_write" => OperationType::RegistryWrite,
        "registry_delete" => OperationType::RegistryDelete,
        "internal" => OperationType::Internal,
        "ziwei" => OperationType::Ziwei,
        _ => return None,
    })
}

/// slug 的危级标签（"LOW"/"MEDIUM"/"HIGH"/"CRITICAL"）。未知名 fail-closed
/// 返回 "CRITICAL"——与管线 [`crate::pipeline:SecurityPlugin:
/// effective_tool_operation`] 的未知名姿态同口径。
pub fn danger_level_of_slug(slug: &str) -> String {
    match operation_type_from_slug(slug) {
        Some(op) => get_danger_level(op).to_string(),
        None => "CRITICAL".to_string(),
    }
}

/// Security rule for ABAC evaluation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SecurityRule {
    pub pattern: String,
    pub action: String,
    #[serde(default)]
    pub comment: String,
    /// （实例级权限）资源实例约束：`skill:<slug>` / `mcp:<server>` /
    /// `plugin:<slug>` 形态（`*` 通配，[`crate::matcher::match_resource_rule`]
    /// 语义）。空 = 任意实例（旧行为字节不变）；非空 = 请求须携带匹配的
    /// 资源身份才命中本规则——请求身份缺席（[`extract_resource`] 空）时
    /// 实例规则不命中（实例规则不打身份不明的请求）。
    #[serde(default)]
    pub resource: String,
}

/// Tool invocation for security checks.
#[derive(Debug, Clone)]
pub struct ToolInvocation {
    pub tool_name: String,
    pub args: serde_json::Value,
    pub user: String,
    pub source: String,
    pub metadata: std::collections::HashMap<String, String>,
}

/// (devtool-upgrade): structured deny feedback from the 8-layer
/// pipeline. Replaces the free-text `Option<String>` so consumers (agent loop
/// replay to the model, image gate, tests) can present layer / policy /
/// summary / suggestion separately.
/// `summary` 保留各层原文；`policy` 与审计 JSONL 的 policy 列同标识
/// （injection_detector / command_guard / abac / …），两处可对账。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DenyInfo {
    /// Which layer denied: injection / command / abac / credential / dlp /
    /// ssrf / virus.
    pub layer: &'static str,
    /// The policy/component that fired (same identifier as the audit
    /// JSONL policy column).
    pub policy: String,
    /// Original free-text reason (unchanged from the pre message).
    pub summary: String,
    /// Fixed per-layer remediation hint for the model.
    pub suggestion: Option<String>,
}

/// Security decision result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecurityDecision {
    Allowed,
    Denied,
    RequireApproval,
}

impl fmt::Display for SecurityDecision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Allowed => write!(f, "allowed"),
            Self::Denied => write!(f, "denied"),
            Self::RequireApproval => write!(f, "require_approval"),
        }
    }
}

/// Fine-grained permission configuration controlling allowed operation types,
/// target patterns, and approval requirements.
#[derive(Debug, Clone)]
pub struct Permission {
    /// Allowed operation types (true = allowed).
    pub allowed_types: HashMap<OperationType, bool>,
    /// Target patterns that are explicitly allowed.
    pub allowed_targets: Vec<String>,
    /// Target patterns that are explicitly denied.
    pub denied_targets: Vec<String>,
    /// Operation types that require human approval.
    pub require_approval: HashMap<OperationType, bool>,
    /// Maximum danger level that is permitted.
    pub max_danger_level: DangerLevel,
}

impl Permission {
    /// Create a new default permission with everything denied.
    pub fn new() -> Self {
        Self {
            allowed_types: HashMap::new(),
            allowed_targets: Vec::new(),
            denied_targets: Vec::new(),
            require_approval: HashMap::new(),
            max_danger_level: DangerLevel::Low,
        }
    }

    /// Check whether a specific operation type is allowed.
    pub fn is_operation_allowed(&self, op_type: &OperationType) -> bool {
        self.allowed_types.get(op_type).copied().unwrap_or(false)
    }

    /// Check whether a specific operation type requires approval.
    pub fn requires_approval(&self, op_type: &OperationType) -> bool {
        self.require_approval.get(op_type).copied().unwrap_or(false)
    }

    /// Check whether a target string matches any denied pattern.
    pub fn is_target_denied(&self, target: &str) -> bool {
        self.denied_targets
            .iter()
            .any(|pattern| target.contains(pattern) || matches_pattern(target, pattern))
    }

    /// Check whether a target string matches any allowed pattern.
    pub fn is_target_allowed(&self, target: &str) -> bool {
        self.allowed_targets
            .iter()
            .any(|pattern| target.contains(pattern) || matches_pattern(target, pattern))
    }
}

impl Default for Permission {
    fn default() -> Self {
        Self::new()
    }
}

/// A single policy rule with attribute-based matching.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyRule {
    /// Rule name for identification.
    pub name: String,
    /// Match by operation type (None = match all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_op_type: Option<OperationType>,
    /// Match by target pattern (None = match all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_target: Option<String>,
    /// Match by user (None = match all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_user: Option<String>,
    /// Match by source (None = match all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_source: Option<String>,
    /// Minimum danger level to match (None = match all).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_danger: Option<DangerLevel>,
    /// Action to take when matched: "allow", "deny", "ask".
    pub action: String,
    /// Human-readable reason for the action.
    #[serde(default)]
    pub reason: String,
}

/// A security policy containing a set of rules.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Policy {
    /// Policy name.
    pub name: String,
    /// Human-readable description.
    #[serde(default)]
    pub description: String,
    /// Whether this policy is active.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Ordered list of rules to evaluate.
    pub rules: Vec<PolicyRule>,
    /// Default action when no rule matches: "allow", "deny", "ask".
    #[serde(default = "default_action_deny")]
    pub default_action: String,
    /// If true, only log violations without blocking.
    #[serde(default)]
    pub log_only: bool,
    /// Whether multi-factor authentication is required.
    #[serde(default)]
    pub require_mfa: bool,
}

fn default_true() -> bool {
    true
}

fn default_action_deny() -> String {
    "deny".to_string()
}

/// Simple glob-style pattern match for permission target checks.
/// Supports `*` as a wildcard that matches any sequence of characters.
pub fn matches_pattern(target: &str, pattern: &str) -> bool {
    // Use the crate-level matcher for wildcard patterns
    crate::matcher::match_pattern(pattern, target)
}

// ---------------------------------------------------------------------------
// 进程级工具操作类型声明表（盲点修复配套）
// ---------------------------------------------------------------------------
// 动态注册面（MCP 桥 / WASM 插件桥）在工具注册期声明操作类型；管线查表
// lookup-first（声明优先于内置表）。修复前的盲点：内置表 `_ => None` +
// 管线 `None => allow`（fail-open），任何不在表内的工具名整体跳过 8 层
// （连注入检测都不跑）。修复后：动态工具注册即声明，未知名在管线层按
// CRITICAL fail-closed（见 pipeline::effective_tool_operation）。

use std::sync::OnceLock;
use std::sync::RwLock;

static DECLARED_TOOL_OPERATIONS: OnceLock<RwLock<HashMap<String, OperationType>>> = OnceLock::new();

fn declared_operations() -> &'static RwLock<HashMap<String, OperationType>> {
    DECLARED_TOOL_OPERATIONS.get_or_init(|| RwLock::new(HashMap::new()))
}

/// 声明（或覆盖）一个工具名的操作类型（动态注册面在注册期调用；
/// 升级/重注册语义 = 覆盖）。
pub fn declare_tool_operation(tool_name: &str, op: OperationType) {
    let mut map = declared_operations()
        .write()
        .unwrap_or_else(|p| p.into_inner());
    map.insert(tool_name.to_string(), op);
}

/// 撤销声明（工具注销时调用；未声明过 = no-op）。
pub fn undeclare_tool_operation(tool_name: &str) {
    let mut map = declared_operations()
        .write()
        .unwrap_or_else(|p| p.into_inner());
    map.remove(tool_name);
}

/// 按前缀批量撤销（MCP server 重载 / 插件卸载场景）。
pub fn undeclare_tool_operations_with_prefix(prefix: &str) {
    let mut map = declared_operations()
        .write()
        .unwrap_or_else(|p| p.into_inner());
    map.retain(|name, _| !name.starts_with(prefix));
}

/// 读声明（管线内部用；外部走 [`tool_to_operation`]）。
fn declared_tool_operation(tool_name: &str) -> Option<OperationType> {
    declared_operations()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .get(tool_name)
        .copied()
}

// ---------------------------------------------------------------------------
// （实例级权限）资源实例声明表 —— 与 DECLARED_TOOL_OPERATIONS 镜像形态
// ---------------------------------------------------------------------------

static DECLARED_TOOL_RESOURCES: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();

fn declared_resources() -> &'static RwLock<HashMap<String, String>> {
    DECLARED_TOOL_RESOURCES.get_or_init(|| RwLock::new(HashMap::new()))
}

/// 声明（或覆盖）一个工具名的资源实例身份（动态注册面在注册期
/// 调用；重注册语义 = 覆盖）。身份形态 `mcp:<server>` / `plugin:<slug>`。
/// MCP 扁平工具名（`mcp_{sanitize(server)}_{tool}`）反解 server 名有固有
/// 歧义（`pet.v2` 与 `pet-v2` sanitize 同形；工具名自身也含 `_`）——
/// 注册点有原始 server 名，身份必须在此钉死，不靠名字反解。
pub fn declare_tool_resource(tool_name: &str, resource: &str) {
    let mut map = declared_resources()
        .write()
        .unwrap_or_else(|p| p.into_inner());
    map.insert(tool_name.to_string(), resource.to_string());
}

/// 撤销资源声明（工具注销时调用；未声明过 = no-op）。
pub fn undeclare_tool_resource(tool_name: &str) {
    let mut map = declared_resources()
        .write()
        .unwrap_or_else(|p| p.into_inner());
    map.remove(tool_name);
}

/// 按前缀批量撤销资源声明（MCP server 重载 / 插件卸载场景）。
pub fn undeclare_tool_resources_with_prefix(prefix: &str) {
    let mut map = declared_resources()
        .write()
        .unwrap_or_else(|p| p.into_inner());
    map.retain(|name, _| !name.starts_with(prefix));
}

/// 读资源声明（进程级表 lookup；与 [`tool_resource`] 同源，供
/// [`extract_resource`] 的 mcp_call 内层臂复用）。
fn declared_tool_resource(tool_name: &str) -> Option<String> {
    declared_resources()
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .get(tool_name)
        .cloned()
}

/// 工具的资源实例身份（声明表 lookup-first）。
/// `None` = 无声明（消费方决定回落——[`extract_resource`] 落 args 提取，
/// 身份仍不明则空串）。
pub fn tool_resource(tool_name: &str) -> Option<String> {
    declared_tool_resource(tool_name)
}

/// （实例级权限）工具调用的资源实例身份提取（管线 ABAC 评估前调用；
/// 与 [`alert_target_for`] 同形态的纯函数 + 进程级声明表 lookup-first）。
///
/// 提取序：① 注册期声明（[`declare_tool_resource`]，MCP/插件动态工具）；
/// ② 技能族 args 提取（`skill_manage`/`install_skill` 带实例名，臂形与
/// [`alert_target_for`] 同源）；③ `mcp_call` 元工具的内层扁平名回查声明表。
/// 身份不明 = 空串：实例规则（rule.resource 非空）不命中，无约束规则
/// 维持旧行为——不拦不放，缺身份只是失去实例粒度。
pub fn extract_resource(tool_name: &str, args: &serde_json::Value) -> String {
    // ① 注册期声明优先（MCP/插件动态工具——注册点有原始身份）。
    if let Some(r) = declared_tool_resource(tool_name) {
        return r;
    }
    // ②/③ args 提取臂。
    match tool_name {
        "skill_manage" => {
            if let Some(n) = args.get("name").and_then(|v| v.as_str())
                && !n.is_empty()
            {
                return format!("skill:{n}");
            }
        }
        "install_skill" => {
            let n = args
                .get("name")
                .and_then(|v| v.as_str())
                .or_else(|| args.get("slug").and_then(|v| v.as_str()));
            if let Some(n) = n
                && !n.is_empty()
            {
                return format!("skill:{n}");
            }
        }
        // mcp_call 元工具：内层扁平名回查声明表（动态工具注册期已钉
        // server 身份——反解有歧义，永远走声明不走字符串拆解）。
        "mcp_call" => {
            if let Some(inner) = args.get("tool").and_then(|v| v.as_str())
                && let Some(r) = declared_tool_resource(inner)
            {
                return r;
            }
        }
        _ => {}
    }
    String::new()
}

/// Map tool name to operation type.
///
/// 查表顺序：进程级声明（动态注册面）→ 内置表。`None` 的消费方（管线）
/// 按 fail-closed 处理；本函数保持 `Option` 返回以兼容既有调用点
/// （`is_critical_tool` / `tool_danger_level` 等各自决定未知名姿态）。
pub fn tool_to_operation(tool_name: &str) -> Option<OperationType> {
    if let Some(op) = declared_tool_operation(tool_name) {
        return Some(op);
    }
    match tool_name {
        "read_file" | "file_exists" => Some(OperationType::FileRead),
        // 2026-11-06：append_file 并入 edit_file（action=append），写档同族。
        "write_file" | "edit_file" | "multiedit" => {
            Some(OperationType::FileWrite)
        }
        "delete_file" => Some(OperationType::FileDelete),
        "list_directory" | "list_dir" => Some(OperationType::DirRead),
        "create_directory" | "create_dir" => Some(OperationType::DirCreate),
        "delete_directory" | "delete_dir" => Some(OperationType::DirDelete),
        // background_start 语义等同 exec（起进程）→ 同档
        // ProcessExec，命令本体照常过 8 层管线。background_output /
        // background_kill 只操作本注册表内的自有任务（命令已在 start 时过
        // 闸，读自有缓冲/杀自属子进程不构成新攻击面）—— 盲点修复前走
        // 「未知名放行」分支，修复后未知名 = CRITICAL fail-closed，这里
        // 显式映射 Internal（LOW）保留原例外语义，不靠未知名兜底。
        // background_steer 向自有任务 stdin 注入文本 =
        // 操控进程行为，风险与起进程同级 → exec 类审批口径（清单决策项），
        // 与 background_output/kill 的 Internal 例外**刻意不同档**。
        "exec" | "execute_command" | "shell" | "exec_async" | "background_start" | "background_steer" | "cron"
        | "run_script"
        // 构建/测试 runner（MOVE_TOOLS 成员，写 target/；plan 模式
        // 同源派生拦截）。
        | "run_checks"
        // 外部 CLI 委派（claude/codex 子进程跑任务）。
        // （委派持续操控）：delegate_start 语义等同 exec（起子代理进程）
        // → 同档 ProcessExec。
        | "claude_code" | "codex_delegate" | "delegate_start" => {
            Some(OperationType::ProcessExec)
        }
        // （审计修复）：`git`/`grep` 同为 MOVE_TOOLS 但此前未
        // 分类 → 管线 None 放行（fail-open）， 注释承诺的 declared_
        // operation_type 机制未落地，这里直接补表。FileRead=LOW 让 8 层
        // 全部生效（注入检测/凭据扫描/DLP/审计链）；git 的写子命令由工具
        // 白名单收口（只暴露 add/commit 等 安全写），危险写走 exec。
        "git" | "grep" => Some(OperationType::FileRead),
        "spawn" => Some(OperationType::ProcessSpawn),
        // 桌面自动化：控制其他应用窗口/键鼠（效果面 ≈ 操纵 GUI 程序）→
        // ProcessSpawn（HIGH）。不上 CRITICAL：日常自动化工具，CRITICAL
        // 会挂 guardian LLM 二审常开。
        "desktop" => Some(OperationType::ProcessSpawn),
        // (Phase 5 图像工具层) desktop_automation = loop 侧适配器注册名
        // （DesktopTool 六动作；与旧 "desktop" 名同档同义，两键并存防混用）。
        "desktop_automation" => Some(OperationType::ProcessSpawn),
        "kill" | "kill_process" => Some(OperationType::ProcessKill),
        "download" | "install_skill" => Some(OperationType::NetworkDownload),
        "upload" => Some(OperationType::NetworkUpload),
        "http_request" | "web_request" | "web_fetch" | "web_search" | "cluster_rpc"
        | "find_skills" => Some(OperationType::NetworkRequest),
        // 浏览器自动化 = 网络面向能力；MCP 发现的静态档只承载 HTTP 臂
        // （url → NetworkRequest，SSRF 由 extract_url 覆盖）——stdio 臂
        // （LLM 可控 command spawn）经工具 `operation_override` 每次调用
        // 投影 process_exec 过 exec 同款管线（静态表
        // 无法按参数分档，投影是唯一通道）。旧注记「拉起配置的 MCP server
        // 进程」只对配置驱动路径成立，agent 工具的 command 来自 LLM。
        "browser" | "mcp_discover" => Some(OperationType::NetworkRequest),
        "screen_capture" => Some(OperationType::FileWrite),
        // (Phase 5 图像工具层) read_image = 纯读（验真 + 降采样产物写
        // uploads/ 由内部构造性钉死，arg 路径零写入）→ FileRead=LOW，
        // 8 层全跑（注入检测/凭据扫描/DLP/审计链）；vision=no 由 dispatch
        // 层 vision 前置闸先行拒绝（不进本表裁决）。
        "read_image" => Some(OperationType::FileRead),
        // todowrite 本质是 workspace 内写文件（sessions/
        // todo_*.json），归 FileWrite 走同类审查（空 target 不匹配任何
        // ABAC 规则 → default action 兜底，默认配置放行）。
        "todowrite" => Some(OperationType::FileWrite),
        // 对话生成（2026-09-22）：workflow_create 落草稿 YAML 到 workspace
        // workflow/drafts/（写文件语义）。2026-11-06 三合一：单 `workflow`
        // 工具按 action 投影精确分档（create=file_write / run、capabilities
        // =internal，见 WorkflowTool::operation_override）；静态表只兜底
        // args 畸形 / action 缺失的调用——按写能力分支主导的安全过度分类
        // 挂 FileWrite。
        "workflow" => Some(OperationType::FileWrite),
        // 图像生成（集群专业职能框架 M4）：出站请求发往装配期解析的固定
        // 端点（prompt 为载荷）+ 结果落工作区 images/（工具内构造性钉死，
        // 拒 `..`/绝对路径）。归 NetworkRequest（MEDIUM）让注入检测/凭据
        // 扫描/DLP/审计链全跑；不做 executor 隔离（不出 MOVE_TOOLS——
        // 沙盒断网反而打不通端点）。
        "generate_image" => Some(OperationType::NetworkRequest),
        // 邮件 agent 工具（2026-11-18）：主分档走 `MailTool::
        // operation_override` 按 action 投影（send=NetworkRequest /
        // list=read=Internal，workflow 三合一同款）——本静态表只兜底 args
        // 畸形 / action 缺失的调用（override None → 落本表），按最危险
        // 分支挂 NetworkRequest（宁过勿漏）。收件人地址不是 URL——SSRF
        // 层不适用（投递端点 = config.client 固定 relay，LLM 不控端点），
        // 刻意不加 extract_url 臂。
        "mail" => Some(OperationType::NetworkRequest),
        // 只读语义代码查询。
        "lsp" => Some(OperationType::FileRead),
        // 硬件具名档（此前未映射 → 旧未知名放行；补齐后走具名类型）。
        "i2c" => Some(OperationType::HardwareI2C),
        "spi" => Some(OperationType::HardwareSPI),
        // 看板数据面（workspace 内 SQLite 建单/流转/评论 + 拆解派发）。
        "board_issue" => Some(OperationType::FileWrite),
        // 评审回复等待原语（等待事件化 2026-12-02）：主分档走
        // `BoardWaitTool::operation_override` 按 action 投影（post=FileWrite /
        // wait=Internal，workflow/mail 同款）——本静态表只兜底 args 畸形 /
        // action 缺失的调用（override None → 落本表），按写能力分支挂
        // FileWrite（宁过勿漏——board.db 写面）。
        "board_wait" => Some(OperationType::FileWrite),
        // 评审取证读（board 评审链 evidence-on-demand）：项目档案根围栏内
        // 的只读文本读取（resolve_subtree_path 单点收紧，与锚点同闸）——
        // FileRead=LOW 让 8 层全跑（注入检测/凭据扫描/DLP/审计链）。
        "board_evidence_read" => Some(OperationType::FileRead),
        // 看板 worker 三件（BUG-20261125-050，2026-11-17 后新增工具族漏
        // 登记静态表的横向补齐）：claim/discuss 经 send_nb_bus 发 RPC 到
        // coordinator（cluster_rpc 同档 NetworkRequest）；asset fetch
        // 下载落盘 / publish 上传（HTTP 出站，SSRF 闸在工具内先行）。
        // 修复前三者按未知名 fail-closed CRITICAL 过管线（每调用 WARN +
        // guardian 误档烧 token）+ Plan 模式 stale-cache 调用逃过
        // declared_write 兜底臂。
        "board_claim" | "board_discuss" | "board_asset" => {
            Some(OperationType::NetworkRequest)
        }
        // goal/loops/events 排程/插件提案（BUG-20261125-050 同批补齐；2026-12-09
        // loops 三工具收编为单工具六 action、events 工具族批 B 同批补齐，
        // 混合 action 按工具名粒度映射取保守写面档——status/history 查询
        // 随之同档，审计噪音略增、无卡不受影响）：
        // goal 写 goals/*.md + 注册表（delete/disable 还写 config.json 开关）、
        // loops 写 loops/*.json 排程（create/pause/finish/delete 全为状态
        // 变更面）、events 写 config/events.json 规则（add/delete 全为状态
        // 变更面；webhook token 明文凭据写入面）、plugin_propose 写提案文件
        // （装配漏斗另有审批卡）→ FileWrite。
        "goal" | "loops" | "events" | "plugin_propose" => {
            Some(OperationType::FileWrite)
        }
        // mcp_call（BUG-20261125-050 同批补齐）：stdio 臂（command 在场）
        // 经工具 operation_override 投影 process_exec；HTTP 臂（url 参数）
        // 落本表 NetworkRequest——工具侧注释一直声称「HTTP 臂维持静态
        // NetworkRequest」但本表此前无条目，HTTP 臂实际按未知名落
        // fail-closed CRITICAL（注释与表失配，本条修复后注释主张成立）。
        "mcp_call" => Some(OperationType::NetworkRequest),
        // 技能文件写（agent 自写 procedural memory）。
        "skill_manage" => Some(OperationType::FileWrite),
        "complete_bootstrap" => Some(OperationType::FileDelete),
        // 增强记忆：store 落记忆文件/向量库（写），forget 删条目（删），
        // search/list 纯查询。
        "memory_store" => Some(OperationType::FileWrite),
        "memory_forget" => Some(OperationType::FileDelete),
        // 进程内编排/查询/交互面（LOW）：纯会话机制（发消息/睡眠/问答卡/
        // 子代理编排——其内部工具调用各自过闸）、静态表查询、自有任务
        // 读写（工作流触发的 internal 档经 WorkflowTool::operation_override
        // 按 action 投影，2026-11-06 三合一后不再走本静态表）。这些工具没有
        // 外部副作用面，挂 exec/network 档名实不符；Internal = LOW 且全 8 层
        // 照跑（注入检测/凭据扫描/DLP/审计链不再像修复前那样整体跳过）。
        "message" | "sleep" | "question" | "subagent" | "skills_list" | "skills_info"
        | "cli_reference" | "history_search" | "mcp_list"
        | "memory_search" | "memory_list" | "background_output"
        | "background_kill"
        // （委派持续操控）：send/output/stop 只操控本注册表内的自有子
        // 代理（进程已在 delegate_start 时过闸；steer 文本作为工具入参照
        // 过注入检测层）——对齐 background_output/kill 例外语义。
        // subagent_steer（BUG-20261125-050 补登记）同此语义：向本 loop
        // 运行中子代理注入下轮生效的指令（claim_steer_messages 消息队列，
        // 非进程 stdin——与 background_steer 的 ProcessExec 档分界在此），
        // 子代理本体已在 spawn 时过闸。
        | "delegate_send" | "delegate_output" | "delegate_stop"
        | "subagent_steer" => {
            Some(OperationType::Internal)
        }
        // 纯读/静态查询/纯声明面（BUG-20261125-050 同批补齐）：
        // plugin_search 只读搜索、present_files/
        // present_plan 纯声明（零复制零改动）、tools_schema_get 静态
        // schema 查询、session_context_status 进程内上下文状态读（B77）
        // → Internal（LOW，8 层照跑）。（loops 单工具六 action
        // 2026-12-09 收编后含读（status）含写（create/pause/finish/delete），
        // 按工具名粒度取保守档归 FileWrite——不再在本臂。）
        | "plugin_search" | "present_files" | "present_plan"
        | "tools_schema_get" | "session_context_status" => {
            Some(OperationType::Internal)
        }
        // Forge 自学习单工具（BUG-20261209-014 补表）：create/update 写
        // 工件（FileWrite 分支）、build_mcp build/install/uninstall 起
        // 构建工具链 + 装卸 MCP server（ProcessExec 分支）——按最危险
        // 分支挂档（mail 同款「宁过勿漏」惯例）→ ProcessExec。此前无
        // 静态表条目无 override → None 落管线 fail-closed（CRITICAL 同档
        // 但 plan 模式 declared_write 臂放行——stale-cache 调用绕过
        // Plan 闸，本条补齐后两处同源）。
        "forge" => Some(OperationType::ProcessExec),
        // 紫微系统：ziwei_bridge 元工具（配置期操作者，每步审批卡）——
        // Ziwei=CRITICAL 让 guardian/approval 全链照跑。动态子工具
        // （profile.tools[] 固化面）在注册期经 declare_tool_operation
        // 声明同款 Ziwei 档（.2）。
        "ziwei_bridge" => Some(OperationType::Ziwei),
        _ => None,
    }
}

/// Extract target from tool arguments.
pub fn extract_target(tool_name: &str, args: &serde_json::Value) -> String {
    match tool_name {
        "read_file" | "write_file" | "edit_file" | "delete_file" | "board_evidence_read" => args
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        "list_directory" | "list_dir" | "create_directory" | "create_dir" | "delete_directory"
        | "delete_dir" => args
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        "exec" | "execute_command" | "spawn" | "shell" | "exec_async" | "background_start" => args
            .get("command")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        // background_steer 与 exec 同档 ProcessExec——
        // target 取注入文本本体，让 Layer 2 命令守卫与凭据扫描对 steer
        // 载荷照常工作（同 run_script 的 纪律：ProcessExec
        // 档工具不得空 target 过闸）。
        "background_steer" => args
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        // run_script 与 exec 同为 ProcessExec 档任意代码
        // 执行——target 取 script 本体，让 Layer 2 命令守卫与 preexec 脚本
        // 内容扫描照常工作（此前无臂 → target 恒空 → 两层被
        // `!target.is_empty()` 前置整体跳过）。spawn/claude_code 等
        // task/prompt 载荷是自然语言（子调用各自过闸），语义上不适用命令
        // 守卫，不在此列。
        // 白帽演练实录补边界（2026-12-12，主仓库安全层）：target 此前只有
        // script 本体——解释器段（interpreter/flag）被参数化拆走未拼回，
        // `cmd /C <script>` 形态的字面 `cmd /c` 不在 target 里，Layer 2 的
        // cmd_c 模式（exec 同形态恒命中）对 run_script 恒不命中 → 同一命令
        // exec 弹审批、run_script 直接放行（判定分叉实录 2026-12-12 白帽
        // 演练）。补：target = `interpreter [flag] script` 拼全，与 exec
        // 完整命令行同口径——词表零改动，守卫/preexec 对解释器形态自然
        // 生效（flag 空 = 无旗标形态，`python3 script.py`）。
        "run_script" => ["interpreter", "flag", "script"]
            .into_iter()
            .filter_map(|k| args.get(k).and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        // run_checks 是 ProcessExec 档（types.rs 同组映射），LLM 可控的
        // 命令行片段是 `filter`——loop_tools/exec.rs `checks_commands` 把它
        // `format!("cargo test {f}")` / `format!("go test -run {f} ./...")` 直接
        // 插值进命令行 = 命令载荷本体，但无臂 → target 恒空 →
        // Layer 2 命令守卫与 preexec 扫描被 `!target.is_empty()` 前置整体
        // 跳过，且 RunChecksTool 侧无 deny 词表自检（exec 有）→
        // `filter: "a; rm -rf …"` 形态直穿 Layer 2。target 取 scope+filter
        // 拼合（同 background_steer/run_script 纪律：ProcessExec 档工具
        // 不得空 target 过闸）。缺 filter（正常形态：scope=all 全量跑）→
        // target = scope，仍非空；全缺 → scope 默认 all，仍非空。
        "run_checks" => {
            let scope = args
                .get("scope")
                .and_then(|v| v.as_str())
                .unwrap_or("all")
                .to_lowercase();
            match args.get("filter").and_then(|v| v.as_str()) {
                Some(f) if !f.is_empty() => format!("{scope} {f}"),
                _ => scope,
            }
        }
        // multiedit 的 path 内嵌在 edits[].path（顶层无
        // path）——取首个 edit 的 path 作 target，审计链/审计日志与按路径
        // 匹配的 ABAC 规则对 multiedit 生效（与 edit_file 对齐）。
        "multiedit" => args
            .get("edits")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|e| e.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        // 2026-11-06 三合一：workflow 工具 target = 任务对象名（action=run
        // 取 `workflow`；action=create 取 definition.name——草稿落盘对象；
        // 2026-11-07 增 apply：取 `workflow`（登记的草稿名，同 run 槽位）——
        // 审计链/按对象名匹配的 ABAC 规则可见；FileWrite 兜底档不得空
        // target，同 run_script/multiedit 纪律）。capabilities 无对象 → ""。
        "workflow" => args
            .get("workflow")
            .and_then(|v| v.as_str())
            .or_else(|| {
                args.get("definition")
                    .and_then(|d| d.get("name"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("")
            .to_string(),
        "download" | "upload" | "http_request" | "web_request" | "web_fetch" | "find_skills" => {
            args.get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        }
        // web_search 的实参是 `query` 不是 `url`（BUG-20261116-037 横扫）
        // ——此前读 `url` 键恒空 target：审计链 target 列空白、网络规则
        // 对 web_search 整体失明（`*` 形规则对空串的命中行为也失真）。
        // query 文本非域名，域名词法规则不命中属预期（落 default_action）；
        // 修复目标是审计可见性 + `*` 形规则语义恢复。
        "web_search" => args
            .get("query")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        // mcp_discover 的 stdio 臂（`command` 参数）是
        // LLM 可控的任意进程 spawn（经工具 operation_override 投影
        // process_exec 过 exec 同款管线）——target 取命令行本体让 Layer 2
        // 命令守卫 / process_rules / 审计链照常工作（
        // run_script 同款无臂 → target 恒空 → 两层被
        // `!target.is_empty()` 前置整体跳过）；HTTP 臂（无 command）取 url。
        "mcp_discover" => {
            let command = args
                .get("command")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if command.is_empty() {
                args.get("url")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            } else {
                let extra = args
                    .get("args")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_default();
                if extra.is_empty() {
                    command.to_string()
                } else {
                    format!("{command} {extra}")
                }
            }
        }
        "cluster_rpc" => args
            .get("peer_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        "cron" => args
            .get("command")
            .or_else(|| args.get("message"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        "screen_capture" => args
            .get("save_path")
            .or_else(|| args.get("path"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        // 图像生成：审计 target = 输出相对路径（prompt 是自由文本，
        // 注入检测/凭据扫描层已全文过筛，不重复进 target 字段）。
        "generate_image" => args
            .get("output")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        // 邮件工具：target = 对象标识（send=收件人 / list=邮箱 / read=邮件
        // id）——审计链 target 列与按对象匹配的 ABAC 规则可见（web_search
        // 无臂恒空 target 的审计失明教训同族）。subject/body 是自由文本，
        // 注入检测/凭据扫描层已全文过筛，不重复进 target 字段。
        "mail" => args
            .get("to")
            .or_else(|| args.get("mailbox"))
            .or_else(|| args.get("id"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        // 读族补臂（2026-11-20 第二轮横扫，批 4 漏网）：grep / read_image /
        // file_exists / lsp 均 FileRead 档（tool_to_operation），此前无臂 →
        // target 恒空 → 敏感读臂 `!target.is_empty()` 永假——命中名单也不升
        // 格审批（`grep path=AGENTS.md` / `lsp hover AGENTS.md` 零审核直读
        // 指令文件）。target 统一取 path 键（grep 的 path = 目录或单文件、
        // lsp/file_exists/read_image 的 path 均为路径语义）。
        "grep" | "read_image" | "file_exists" | "lsp" => args
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        // git 读动作（status/diff/log/show）的文件路径在自由文本 `args`
        // 键里（schema 注记 "a file path for diff/show"，原样进 git 命令行
        // → 输出含文件内容——`git show AGENTS.md` 即全文件读取）；写动作
        // （add/restore）路径在 `paths` 键。target 取 args（缺失回 paths）；
        // 多 token 自由文本形态（`-p -- AGENTS.md`）basename 匹配覆盖不到，
        // 由敏感读臂的 hit_in_args 深扫兜底（见 sensitive_read 模块）。
        "git" => args
            .get("args")
            .or_else(|| args.get("paths"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        "install_skill" => args
            .get("url")
            .or_else(|| args.get("source"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        // sleep 审计臂（F1 睡眠可观测，等待事件化计划 2026-12-02）：
        // Internal 档此前无臂 → target 恒空——worker 睡眠等待时「看起来
        // 卡死」，审计面无法区分「睡眠等待中」与「真挂」。target =
        // `sleep(<seconds>s)` 形态（秒数进审计链，3 秒内定性）。
        "sleep" => format!(
            "sleep({}s)",
            args.get("seconds").and_then(|v| v.as_u64()).unwrap_or(0)
        ),
        // board_wait 审计臂（等待事件化计划 2026-12-02，同上族）：post/wait
        // 两 action 的 target = `{action}@{issue}` 形态——审计链可见 worker
        // 在哪张单上发邀请/等回复（FileWrite 兜底档不得空 target，mail
        // 对象标识同纪律）；content 是自由文本，注入检测/凭据扫描层已全文
        // 过筛，不重复进 target 字段。
        "board_wait" => {
            let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("?");
            let issue = args
                .get("issue")
                .or_else(|| args.get("issue_id"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            format!("{action}@{issue}")
        }
        _ => String::new(),
    }
}

/// 批内次要目标（BUG-20261220-011）：一次调用携带多个操作对象、而
/// [`extract_target`] 只取其一时，其余对象由此列出——按路径匹配的 ABAC
/// 规则与审批记忆必须看见批内每一条路径。
///
/// - `multiedit`：`edits[1..].path`（首个 edit 的 path 已是主 target，
///   见 BUG-20261028-118）；空串条目剔除，与主 target 的重复由消费方去重。
/// - 其余工具：空（单目标工具，或对象不在路径语义上）。
pub fn extract_secondary_targets(tool_name: &str, args: &serde_json::Value) -> Vec<String> {
    match tool_name {
        "multiedit" => args
            .get("edits")
            .and_then(|v| v.as_array())
            .map(|edits| {
                edits
                    .iter()
                    .skip(1)
                    .filter_map(|e| e.get("path").and_then(|v| v.as_str()))
                    .filter(|p| !p.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// 处置联动归因目标（`alert_target_for`，W3 批二）。
///
/// 与 [`extract_target`] 语义分轨：extract_target 服务审计链/ABAC
/// （target=操作对象语义），本函数服务处置动作归因（target=「该禁谁」）。
/// 差异面只有三处：
/// - `skill_manage`：归因取技能名（`name` 键必填）——extract_target 对
///   skill_manage 无臂（返回空串）；
/// - `install_skill`：归因取安装目标名（`name` 优先回落 `slug`，schema
///   两形态见 memory_skills 解析点）——extract_target 取 url/source（来源
///   语义，禁用动作要的是技能名）；
/// - `plugin.<slug>.<base>`：wasm 插件工具名第二段即 slug——处置禁用
///   写 `config.plugin.wasm.json` 按键寻址，取 slug 非整名。
///
/// 其余工具一律回落 [`extract_target`]（exec/file 族事件归因沿用既有
/// 语义——「禁用」动作对它们天然不适用，归因字段只作展示）。
pub fn alert_target_for(tool_name: &str, args: &serde_json::Value) -> String {
    match tool_name {
        "skill_manage" => {
            return args
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
        }
        "install_skill" => {
            if let Some(n) = args.get("name").and_then(|v| v.as_str()) {
                return n.to_string();
            }
            if let Some(s) = args.get("slug").and_then(|v| v.as_str()) {
                return s.to_string();
            }
            return String::new();
        }
        _ => {}
    }
    if let Some(rest) = tool_name.strip_prefix("plugin.")
        && let Some(slug) = rest.split('.').next()
        && !slug.is_empty()
    {
        return slug.to_string();
    }
    extract_target(tool_name, args)
}

/// Extract URL from tool arguments.
pub fn extract_url(tool_name: &str, args: &serde_json::Value) -> String {
    match tool_name {
        "download" | "upload" | "http_request" | "web_request" | "web_fetch" | "web_search"
        // mcp_discover HTTP 臂的 url 此前无臂 → Layer 6
        // SSRF 对该工具整体失明（LLM 可控 url 任指内网/metadata 端点）。
        // 与 web_fetch 同语义同闸；loopback 目标走 ssrf.allowed_hosts 例外
        // （web_fetch 先例）。stdio 臂无 url 字段 → 空串照常跳过。
        // browser navigate 臂同族补齐（296 横向扫描漏网
        // ）——MCP 浏览器在本机用户会话内导航 LLM 可控 url 且页面内容回流
        // （extract_text），SSRF 失明 = web_fetch 拦得住的内网/metadata
        // 目标 browser 拦不住。非 navigate 动作无 url 字段 → 空串照常跳过
        // ；其他动作带多余 url 字段时被一并检查（保守方向）。
        | "install_skill" | "find_skills" | "mcp_discover" | "browser" => args
            .get("url")
            .or_else(|| args.get("source"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        // cluster_rpc's peer_id is resolved by the internal cluster peer registry,
        // not through DNS. SSRF protection does not apply to internal cluster routing.
        "cluster_rpc" => String::new(),
        // 动态 MCP 工具（`mcp_{server}_{tool}` 命名，nemesis-mcp adapter.rs
        // 三处统一前缀）此前落 catch-all → Layer 6 对其 url/source 参数整体
        // 失明：发现面装一个 fetch 类 MCP server，LLM 可控 url 任指内网/
        // metadata 端点——web_fetch 拦得住的形态 MCP 动态工具全放行
        // （mcp_discover HTTP 臂同构缺口；browser 臂「横向扫描漏网」同族
        // 教训）。prefix 臂与 mcp_discover 同语义同闸（url → source
        // fallback；无 url 字段 = 空串照常跳过；带 url 字段但语义非网络
        // 目标的工具被一并检查，保守方向同 browser 臂先例）。FileRead 基线
        // 档位是独立维度（治理补全计划明示延后），本臂不改变 op 档。
        _ if tool_name.starts_with("mcp_") => args
            .get("url")
            .or_else(|| args.get("source"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

/// Check if a command is safe.
pub fn is_safe_command(command: &str) -> (bool, String) {
    use std::sync::OnceLock;
    static DANGEROUS: OnceLock<Vec<regex::Regex>> = OnceLock::new();
    let patterns = DANGEROUS.get_or_init(|| {
        let raw = [
            r"(?i)\brm\s+-[rf]{1,2}\b",
            r"(?i)\bdel\s+/[fq]\b",
            // format 族：语义单一真相源 nemesis_types::danger_patterns
            // （format 必须带盘符目标，`--format json` 等旗标形态放行；
            // 常量自带 (?i)，与同数组其余条目口径一致），并补齐 diskpart
            // （消除与自家 deny 参考表的词表差）。
            nemesis_types::danger_patterns::DISK_FORMAT_FAMILY,
            // B48 五形态批次：fork bomb（经典+具名）/ dd 直写块设备 /
            // chmod 递归改系统树——单一真相源常量（词表与良性放行论证
            // 见各常量 doc；与 exec deny 词表对齐——经典无名形态
            // exec deny 词表本有，本快闸此前缺）。
            nemesis_types::danger_patterns::FORK_BOMB_CLASSIC,
            nemesis_types::danger_patterns::FORK_BOMB_NAMED,
            nemesis_types::danger_patterns::DD_BLOCK_DEVICE,
            nemesis_types::danger_patterns::CHMOD_RECURSIVE_SYSTEM_ROOT,
            r"(?i)\bdd\s+if=",
            r"(?i)\b(shutdown|reboot|poweroff)\b",
            r"(?i)\bsudo\b",
            r"(?i)\bchmod\s+[0-7]{3,4}\b",
            r"(?i)\bchown\b",
        ];
        raw.iter()
            .filter_map(|p| regex::Regex::new(p).ok())
            .collect()
    });

    for re in patterns {
        if re.is_match(command) {
            return (false, "command contains dangerous pattern".to_string());
        }
    }
    (true, String::new())
}

/// Validate path is within workspace and safe.
pub fn validate_path(path: &str, workspace: &str) -> Result<String, String> {
    use nemesis_path::paths::canonicalize_for_compare;
    // 8.3 短名统一修复（与 auditor::validate_path_internal 同款）：
    // 裸 canonicalize + 词法回退在「workspace 已存在（canonicalize 成长名）
    // 而 path 尚不存在（create 前守卫常态，回退保留 RUNNER~1 短名）」时前缀
    // 比较恒 false → 根内写入全被误拒。canonicalize_for_compare 借最长存在
    // 祖先对齐双方表示后再比。
    let abs_path = canonicalize_for_compare(std::path::Path::new(path));

    if !workspace.is_empty() {
        let abs_workspace = canonicalize_for_compare(std::path::Path::new(workspace));

        match abs_path.strip_prefix(&abs_workspace) {
            Ok(rel) => {
                if rel.starts_with("..") {
                    return Err("access denied: path outside workspace".to_string());
                }
            }
            Err(_) => {
                // If strip_prefix fails, check if the path starts with workspace
                if !abs_path.starts_with(&abs_workspace) {
                    return Err("access denied: path outside workspace".to_string());
                }
            }
        }
    }

    // Check dangerous system paths —— 对**原始输入**与规范化结果都查：
    // 规范化会把 POSIX 风格输入经根祖先拼成 Windows 盘符路径（/etc/passwd →
    // C:\etc\passwd），只查规范化结果会漏掉字面前缀命中。
    let dangerous = [
        "/etc/passwd",
        "/etc/shadow",
        "/etc/sudoers",
        "C:\\Windows\\System32\\drivers\\etc\\hosts",
    ];
    for candidate in [path, abs_path.to_string_lossy().as_ref()] {
        for d in &dangerous {
            if candidate.starts_with(d) {
                return Err("access denied: protected system path".to_string());
            }
        }
    }

    Ok(abs_path.to_string_lossy().to_string())
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
