//! ABAC Security Auditor - Attribute-Based Access Control
//!
//! Implements the core security evaluation engine that:
//! - Evaluates operation requests against configured rules
//! - Manages approval workflows (approve/deny pending requests)
//! - Validates paths for workspace isolation
//! - Checks commands for dangerous patterns
//! - Tracks statistics and exports audit logs

use crate::matcher;
use crate::types::*;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

// ---------------------------------------------------------------------------
// Default deny patterns
// ---------------------------------------------------------------------------

/// Default deny patterns for dangerous operations, keyed by operation type.
///
/// Equivalent to Go's `DefaultDenyPatterns`.
pub static DEFAULT_DENY_PATTERNS: std::sync::LazyLock<HashMap<OperationType, Vec<&'static str>>> =
    std::sync::LazyLock::new(|| {
        let mut m = HashMap::new();
        m.insert(
            OperationType::ProcessExec,
            vec![
                // BUG-20261201-122 同族修复：rm 补长选项分支、del 改旗标
                // 任意位置（旧形态 `rm --recursive` / `del /s /f /q` 整体
                // 绕过）。语义保持「Equivalent to Go's DefaultDenyPatterns」
                // 的结构对齐——不扩旗标集（/s 收紧是 nemesis-tools 词表的
                // 表内决策）。
                r"\brm\s+(-[rf]{1,2}\b|--(recursive|force)\b)",
                r"\bdel\s+.*?/[fq]\b",
                // format 族：语义单一真相源 nemesis_types::danger_patterns
                // ——format 必须带盘符目标（裸 `\bformat\b` 会把
                // `--format json` / `git format-patch` 误判为格式化命令；
                // 本表旧形态无 `\s` 门槛本就拦得住 `mkfs.ext4` 与裸
                // `diskpart`，统一后覆盖口径不变或更严，消除的是 format
                // 误伤与层间判定漂移）。
                // 本表当前无生产消费点（规则面由 pipeline/security_setup
                // 配置注入），作为 pub API 参考表面照常对齐；语义保持
                // 「Equivalent to Go's DefaultDenyPatterns」结构对齐注记
                // （BUG-20261201-122 同族先例）。
                nemesis_types::danger_patterns::DISK_FORMAT_FAMILY,
                // B48 五形态批次：fork bomb（经典+具名）/ dd 直写块设备
                // / chmod 递归改系统树（参考表面照常与词表家族对齐——
                // 本表无生产消费点，drift 纪律见常量 doc）。
                nemesis_types::danger_patterns::FORK_BOMB_CLASSIC,
                nemesis_types::danger_patterns::FORK_BOMB_NAMED,
                nemesis_types::danger_patterns::DD_BLOCK_DEVICE,
                nemesis_types::danger_patterns::CHMOD_RECURSIVE_SYSTEM_ROOT,
                r"\bdd\s+if=",
                r"\b(shutdown|reboot|poweroff)\b",
                r"\bsudo\b",
                r"\bchmod\s+[0-7]{3,4}\b",
                r"\bchown\b",
                r"\bpkill\b",
                r"\bkillall\b",
                r"\bkill\s+-[9]\b",
                r"\bcurl\b.*\|\s*(sh|bash)",
                r"\bwget\b.*\|\s*(sh|bash)",
                r"\beval\b",
                r"\bsource\s+.*\.sh\b",
            ],
        );
        m.insert(
            OperationType::FileWrite,
            vec![
                r"\.\.[/\\]",
                r"^/etc/",
                r"^/sys/",
                r"^/proc/",
                r"^/dev/",
                r"C:\\Windows\\System32",
                r"C:\\Windows\\System32\\drivers\\etc\\hosts",
            ],
        );
        m.insert(OperationType::NetworkDownload, vec![r"file://", r"ftp://"]);
        m
    });

/// 解释器内层载荷的危险结构词表（横扫存量加固）。
///
/// 解释器包装（`python -c`/`node -e`…）的内层是代码片段，模板的命令行
/// glob 规则表达不了 `shutil.rmtree` 这类 API 形态；命中即送审批
/// （RequireApproval）——这是 F-（worker `python -c` 删自身 home 的
/// 真实事故）命令类的最后一道语义闸。只收高精度结构，防误伤正常脚本。
const INTERPRETER_DANGEROUS_STRUCTURES: &[&str] = &[
    "shutil.rmtree", // Python 递归删树
    "rmsync",        // node fs.rmSync / rmdirSync（小写归一后）
    "rmdirsync",
    "removedirectory", // .NET Directory.Delete/RemoveDirectory 族
    "deltree",         // 经典递归删除
    "rimraf",          // node 生态递归删除包（`require('rimraf')` / `npx rimraf`）
    "unlink glob",     // perl -e 批量删文件（unlink glob <*>；B48）
    "rm_rf",           // Ruby FileUtils.rm_rf 递归删树（B48）
];

// ---------------------------------------------------------------------------
// ApprovalRequiredError
// ---------------------------------------------------------------------------

/// Error returned when an operation requires approval but no interactive
/// approval manager is available.
///
/// Equivalent to Go's `ApprovalRequiredError`.
#[derive(Debug, Clone)]
pub struct ApprovalRequiredError {
    /// The request ID that needs approval.
    pub request_id: String,
    /// Human-readable reason why approval is needed.
    pub reason: String,
}

impl std::fmt::Display for ApprovalRequiredError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "approval required: {} (request ID: {})",
            self.reason, self.request_id
        )
    }
}

impl std::error::Error for ApprovalRequiredError {}

impl ApprovalRequiredError {
    /// Always returns `true` — this type only exists for approval-required cases.
    pub fn is_approval_required(&self) -> bool {
        true
    }
}

/// Trait for approval manager integration.
///
/// Mirrors Go's `approval.ApprovalManager` interface. The auditor calls into
/// this when a `require_approval` decision is reached.
/// 一次审批交互的裁决（devtool-upgrade）。
///
/// v1 的 `bool` 升级为结构体：拒绝可携带用户备注（审批卡输入框），auditor
/// 把备注拼进拒绝消息回灌给模型（纠错回喂——模型知道
/// 为什么被拒，下一轮可改方案重试而不是盲试）。
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalVerdict {
    pub approved: bool,
    /// 拒绝备注（可选；批准时恒 `None`）。空串/纯空白视同 `None`（审计侧
    /// 拼消息前 trim）。
    pub note: Option<String>,
    /// BUG-20261221-022：裁决来源。`true` = 系统裁决（超时自动拒绝 / 并发
    /// 裁决竞速丢失 / estop·orphan 清理 / 编辑器 fail-closed），`note` 承载
    /// 系统归因文案；`false` = 用户显式拒绝，`note` 为用户备注（可能
    /// `None`）。审计链与回灌消息据此区分「谁拒绝」——此前系统归因与用户
    /// 备注同住 `note`，被一刀切拼进「user rejected: …」前缀，防篡改链把
    /// 超时/急停清理叙述成用户拒绝（与 BUG-20261210-004「不伪造 user
    /// rejected」、web 清理臂「模型得到『系统已终止』」的既有意图直接冲突）。
    pub system: bool,
}

impl ApprovalVerdict {
    pub fn approved() -> Self {
        Self {
            approved: true,
            note: None,
            system: false,
        }
    }

    /// 用户显式拒绝（备注可选）。
    pub fn denied() -> Self {
        Self {
            approved: false,
            note: None,
            system: false,
        }
    }

    /// 用户显式拒绝 + 备注。
    pub fn denied_with_note(note: impl Into<String>) -> Self {
        Self {
            approved: false,
            note: Some(note.into()),
            system: false,
        }
    }

    /// 系统裁决（非用户）：超时自动拒绝 / 并发裁决 / estop·orphan 清理 /
    /// fail-closed。`note` = 系统归因文案（审计链与回灌按系统语义呈现）。
    pub fn denied_system(note: impl Into<String>) -> Self {
        Self {
            approved: false,
            note: Some(note.into()),
            system: true,
        }
    }

    /// BUG-20270101-013：拒绝归因文案单一真相源的方法形态——022 的
    /// [`verdict_denial_reason`] 升 pub 供跨 crate 消费臂共用（guardian
    /// 升级/故障、policy drift 升格、rate-limit 回灌臂此前各自手拼文案、
    /// 无视 `system`，把超时/急停清理叙述成「user rejected / the user
    /// declined」）。
    pub fn denial_reason(&self, prefix: &str) -> String {
        let note = self
            .note
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty());
        if self.system {
            match note {
                Some(n) => format!("{prefix}; approval denied by system: {n}"),
                None => format!("{prefix}; approval denied by system"),
            }
        } else {
            match note {
                Some(n) => format!("{prefix}; user rejected: {n}"),
                None => format!("{prefix}; user rejected or approval timeout"),
            }
        }
    }
}

/// BUG-20261221-022：拒绝裁决的归因文案单一真相源——按裁决来源（
/// [`ApprovalVerdict::system`]）分流：系统裁决（超时/并发/estop·orphan
/// 清理/fail-closed）不套「user rejected」前缀，如实呈现「谁拒绝」。
/// `prefix` = 各审批臂的上下文前缀（如 "guardian judge failed (...)"）。
/// 本体已上移 [`ApprovalVerdict::denial_reason`]（013 消费侧横扫），
/// crate 内旧调用点经此委托。
fn verdict_denial_reason(v: &ApprovalVerdict, prefix: &str) -> String {
    v.denial_reason(prefix)
}

/// (devtool-upgrade): 审批请求的来源通道上下文。
///
/// 由 pipeline 从 `ToolInvocation.metadata` 提取（loop 在构造 invocation 时
/// 填入 `approval_chat_id` / `approval_sender_id` / `approval_session_key`；
/// channel 取 `invocation.source`）。审批管理器据此把审批卡路由回**发起操
/// 作的对话**（IM 通道卡片 + 回执），而不是只会弹 Dashboard/桌面弹窗。字段
/// 为空 = 无来源上下文（cron 直发无 chat 等），管理器自行决定回落行为。
#[derive(Debug, Clone, Default)]
pub struct ApprovalContext {
    /// 来源通道名（web / telegram / feishu /...）。
    pub channel: String,
    /// 来源对话 ID（审批卡送达处 + 回执校验）。
    pub chat_id: String,
    /// 发起人 ID（记录用；v1 群聊语义下同 chat 任一成员可批复）。
    pub sender_id: String,
    /// 来源会话键（重启补裁回灌用：裁决消息按它路由回原会话——主 loop 走
    /// bus，项目会话经 ProjectLoopManager 归属转发，同一 session_key 两种
    /// 归宿都命中）。空 = 旧链路/无会话上下文，补裁退化为纯记账。
    pub session_key: String,
    /// 根会话键（BUG-20270102-016）：子代理工具调用的 session_key 是
    /// `subagent:{uuid}`（父会话全部放行按键精确匹配不命中 → 卡片照弹，
    /// 无人值守语义对子代理失效）。会话级全部放行在本键也兜底命中。
    /// 空 = 无血统（board/headless/cron 直发），== session_key = 非子代理
    /// （主/项目会话自身），两者都不参与兜底匹配。
    pub root_session_key: String,
    /// 审批卡 diff 预览数据源：触发审批的工具调用原始
    /// args（pipeline 从 `ToolInvocation.args` 透传）。`Value::Null`
    /// （Default）= 无 args（旧调用方 / limits 直发路径），预览不产。
    pub tool_args: serde_json::Value,
    /// 并行批审批聚合（第三层）：批号（`batch-{uuid}`）。
    /// pipeline 从 `ToolInvocation.metadata["approval_batch_id"]` 提取；
    /// 空 = 无批上下文（串行路径 / limits 直发旧形态），管理器单卡渲染
    /// 不进聚合。经 `request_approval_sync_ctx` 原样透传到卡 entry。
    pub batch_id: String,
}

pub trait ApprovalManager: Send + Sync {
    /// Whether the approval manager is currently running and able to show dialogs.
    fn is_running(&self) -> bool;

    /// Request interactive approval. Returns the user's verdict (a deny
    /// may carry the user's free-text note for model feedback).
    fn request_approval_sync(
        &self,
        request_id: &str,
        operation: &str,
        target: &str,
        risk_level: &str,
        reason: &str,
        timeout_secs: u64,
    ) -> Result<ApprovalVerdict, String>;

    /// (b): 带来源上下文的审批请求。默认实现忽略 ctx 委托旧方法——
    /// 既有实现（桌面弹窗 / Web 卡片 / ACP）零改动保持现状；支持通道
    /// 卡片的实现 override 本方法做路由。
    fn request_approval_sync_ctx(
        &self,
        request_id: &str,
        operation: &str,
        target: &str,
        risk_level: &str,
        reason: &str,
        timeout_secs: u64,
        _ctx: &ApprovalContext,
    ) -> Result<ApprovalVerdict, String> {
        self.request_approval_sync(
            request_id,
            operation,
            target,
            risk_level,
            reason,
            timeout_secs,
        )
    }
}

/// Security auditor configuration.
#[derive(Debug, Clone)]
pub struct AuditorConfig {
    pub enabled: bool,
    // ── 死键恢复区（用户指令：代码不得随便删，注释保留待讨论）
    // ─────────────────────────────────────────────────────────────
    // CFG-05 曾裁「确认无用直接删」，现注释恢复原字段。**未接线**
    // 说明：log_denials_only（与 log_all_operations=false 同义，接线版
    // log_all_operations 现居 pipeline.rs SecurityPluginConfig）、
    // max_pending_requests（无满额语义实现）、audit_log_retention_days
    // （无保留清扫器，盲清扫会误伤审计链文件）。删除与否待用户裁决。
    // pub log_all_operations: bool, // 已接线迁移至 pipeline.rs（非删除，是 relocation）
    // pub log_denials_only: bool,
    // pub max_pending_requests: usize,
    // pub audit_log_retention_days: u32,
    // ── 死键恢复区结束 ──────────────────────────────────────────
    pub approval_timeout_secs: u64,
    pub audit_log_file_enabled: bool,
    pub audit_log_dir: Option<String>,
    pub default_action: String,
}

impl Default for AuditorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            // 死键恢复区默认值（未接线，见 struct 注释）：false / 100 / 90
            approval_timeout_secs: 300,
            audit_log_file_enabled: false,
            audit_log_dir: None,
            default_action: "deny".to_string(),
        }
    }
}

/// Operation request for security evaluation.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OperationRequest {
    pub id: String,
    pub op_type: OperationType,
    pub danger_level: DangerLevel,
    pub user: String,
    pub source: String,
    pub target: String,
    pub timestamp: Option<chrono::DateTime<chrono::Local>>,
    /// Who approved (if applicable).
    pub approver: Option<String>,
    /// When approved.
    pub approved_at: Option<chrono::DateTime<chrono::Local>>,
    /// Reason for denial (if denied).
    pub denied_reason: Option<String>,
    /// pre-exec 误报出路：pre-exec 脚本内容扫描命中
    /// 时，pipeline 在评估前把「强制人工审批」旗标钉在本请求上（Some =
    /// 命中理由）。`evaluate_request` 对非硬拒判定一律升格
    /// RequireApproval（policy=preexec_scan）；`request_permission_with_ctx`
    /// 对带旗标请求**跳过 「总是允许」规则表**——审批卡必须到达人，
    /// 不得被 pattern 记忆自动吞掉。硬拒（deny 规则/自毁硬拦）不受影响：
    /// 升级只覆盖「本会放行」的判定。
    #[serde(default)]
    pub force_approval: Option<String>,
    /// （实例级权限）请求携带的资源实例身份（`skill:<slug>` /
    /// `mcp:<server>` / `plugin:<slug>`；空 = 身份不明或工具无实例面）。
    /// 实例规则（rule.resource 非空）只打身份匹配的请求——身份缺席时
    /// 实例规则不命中，无约束规则维持旧行为。
    #[serde(default)]
    pub resource: String,
}

impl Default for OperationRequest {
    fn default() -> Self {
        Self {
            id: String::new(),
            op_type: OperationType::FileRead,
            danger_level: DangerLevel::Low,
            user: String::new(),
            source: String::new(),
            target: String::new(),
            timestamp: None,
            approver: None,
            approved_at: None,
            denied_reason: None,
            force_approval: None,
            resource: String::new(),
        }
    }
}

/// Security auditor - ABAC engine.
pub struct SecurityAuditor {
    rules: RwLock<HashMap<OperationType, Vec<SecurityRule>>>,
    default_action: RwLock<String>,
    active_requests: RwLock<HashMap<String, OperationRequest>>,
    config: AuditorConfig,
    enabled: RwLock<bool>,
    total_events: AtomicI64,
    allowed_count: AtomicI64,
    denied_count: AtomicI64,
    approved_count: AtomicI64,
    pending_count: AtomicI64,
    /// Optional approval manager for interactive approval dialogs.
    approval_manager: RwLock<Option<Arc<dyn ApprovalManager>>>,
    /// approval pattern memory（「总是允许」规则表热载器）。命中且层级
    /// 安全门放行 → require_approval 自动放行（审计标注 auto_by_rule）。
    approval_rules:
        RwLock<Option<Arc<nemesis_config::HotReloader<Vec<crate::approval_rules::ApprovalRule>>>>>,
    /// Optional explicit log file path for audit events (date-based).
    /// When set, audit events are appended to this file in JSON format.
    log_file_path: RwLock<Option<PathBuf>>,
    /// （用户裁决）：exec/spawn 未知命令（无规则命中）姿态。
    /// "allow"/"ask"/"deny"；空串 = 未配置（落 default_action，旧行为）。
    /// 由 security_setup 按裸 JSON 键 `exec_unknown_policy` 注入（键存在才
    /// 注入——老配置文件缺键不得悄悄改变其 default_action 语义）。
    exec_unknown_policy: RwLock<String>,
    /// 自杀形态硬拦保护路径（用户裁决：rm -rf 自身 home/workspace
    /// 保持硬拦，**不进** exec_unknown_policy 开关）。由 security_setup 注入
    /// workspace root + home（含 `~` 形态）；空 = 未注入（跳过扫描）。
    protected_paths: RwLock<Vec<String>>,
    /// 自杀硬拦豁免路径（A- 方案 1，用户裁决）：workspace root。
    /// 目标在豁免路径**之内**（不含自身）时「后代臂」不硬拦，交给正常治理
    /// （ABAC/exec_unknown_policy/审批）；本体/祖先/根/~ 等臂不受豁免影响。
    /// 空 = 未注入（三臂全开，旧行为）。
    self_destruct_exempt: RwLock<String>,
    /// Full Access 编辑器放行开关（用户裁决）：Some =
    /// evaluate_request 在自毁硬拦**之后**短路调用其 evaluate（见
    /// editor_access 模块——开关开启时规则遍/解释器扫描/exec_unknown_policy/
    /// default_action 全部绕过）；None = 未装配（旧行为）。运行时态不持久化，
    /// gateway 装配处注入（与 web editor handler 共享同一 Arc——统一定义）。
    editor_access: RwLock<Option<Arc<crate::editor_access::EditorAccessState>>>,
    /// 免打扰运行时态（Part 2）：Some =
    /// request_permission RequireApproval 臂在其短路自动放行（审计标
    /// auto_by_config + 集群来源落持久规则）；None = 未装配（旧行为）。
    /// gateway 装配处注入（与 web security handler 共享同一 Arc——单一
    /// 权威定义；config 是持久真相源，本态是运行期投影）。
    approval_auto: RwLock<Option<Arc<crate::approval_auto::ApprovalAutoApproveState>>>,
    /// 会话级全部放行（长任务）：Some =
    /// request_permission RequireApproval 臂按 ctx.session_key 命中即自动
    /// 放行（含 CRITICAL 与 force 卡——裁决语义；审计标 session_allow_all）；
    /// None = 未装配（旧行为）。gateway 装配处注入（与 web security handler
    /// 共享同一 Arc——统一定义，approval_auto 同款双注入）；持久权威 =
    /// 会话 sidecar `allow_all` 字段，本态是运行期投影。
    session_allow_all: RwLock<Option<Arc<crate::session_allow_all::SessionAllowAllState>>>,
    /// JSONL 结构化审计通道的运行时接线(None = 未接线 → 回落 `config` 的
    /// `audit_log_file_enabled`/`audit_log_dir` 既有语义,即默认不写)。
    /// 生产此前两条通道都拿不到 policy_rule:文本通道 policy 段恒 "pipeline",
    /// JSONL 通道无装配点(审计页 security.audit 读 security_logs/*.jsonl
    /// 由此恒空)。装配期经 [`SecurityAuditor::set_audit_jsonl_log`] 激活,
    /// 目录与文本通道、审计页读取三方同源。
    audit_jsonl: RwLock<Option<(bool, String)>>,
}

impl SecurityAuditor {
    pub fn new(config: AuditorConfig) -> Self {
        Self {
            rules: RwLock::new(HashMap::new()),
            default_action: RwLock::new(config.default_action.clone()),
            active_requests: RwLock::new(HashMap::new()),
            enabled: RwLock::new(config.enabled),
            config,
            total_events: AtomicI64::new(0),
            allowed_count: AtomicI64::new(0),
            denied_count: AtomicI64::new(0),
            approved_count: AtomicI64::new(0),
            pending_count: AtomicI64::new(0),
            approval_manager: RwLock::new(None),
            approval_rules: RwLock::new(None),
            log_file_path: RwLock::new(None),
            exec_unknown_policy: RwLock::new(String::new()),
            protected_paths: RwLock::new(Vec::new()),
            self_destruct_exempt: RwLock::new(String::new()),
            editor_access: RwLock::new(None),
            approval_auto: RwLock::new(None),
            session_allow_all: RwLock::new(None),
            audit_jsonl: RwLock::new(None),
        }
    }

    /// 注入自杀形态硬拦保护路径（workspace root / home / `~`）。存小写 +
    /// 反斜杠转正斜杠形态，与命令归一化对齐。
    pub fn set_protected_paths(&self, paths: Vec<String>) {
        let normalized = paths
            .into_iter()
            .filter(|p| !p.trim().is_empty())
            .map(|p| p.replace('\\', "/").to_lowercase())
            .collect();
        *self.protected_paths.write() = normalized;
    }

    /// 注入自杀硬拦豁免路径（A- 方案 1，用户裁决）：workspace
    /// root。目标在该路径**之内**（严格后代，不含自身）时「后代臂」不硬拦。
    /// 归一化方式与 protected_paths 一致（小写 + 反斜杠转正斜杠 + 去尾斜杠，
    /// 后代判定按字节前缀比较，尾斜杠残留会静默失配）。
    pub fn set_self_destruct_exempt_path(&self, path: &str) {
        let normalized = path
            .trim()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_lowercase();
        *self.self_destruct_exempt.write() = normalized;
    }

    /// （用户裁决）：guardian（LLM judge）自身故障时的审批
    /// 直通车——同步阻塞等用户裁决，reason 自由文本。**fail-closed**：
    /// 无审批管理器 / 管理器未运行 / 调用失败 = Err（调用方按拒绝处理），
    /// 绝不回落 allow。审批 verdict 含用户备注。
    pub fn request_guardian_failure_approval(
        &self,
        tool: &str,
        reason: &str,
        ctx: Option<&ApprovalContext>,
    ) -> Result<ApprovalVerdict, String> {
        let mgr_opt = self.approval_manager.read().clone();
        let Some(mgr) = mgr_opt.as_ref() else {
            return Err("guardian failed and no approval manager is available".to_string());
        };
        if !mgr.is_running() {
            return Err("guardian failed and the approval manager is not running".to_string());
        }
        let request_id = format!("guardian-{}", uuid::Uuid::new_v4());
        let verdict = match ctx {
            Some(c) => mgr.request_approval_sync_ctx(
                &request_id,
                "guardian_review",
                tool,
                "CRITICAL",
                reason,
                self.config.approval_timeout_secs,
                c,
            ),
            None => mgr.request_approval_sync(
                &request_id,
                "guardian_review",
                tool,
                "CRITICAL",
                reason,
                self.config.approval_timeout_secs,
            ),
        };
        // A-（复核）：guardian 故障审批的用户裁决必须落审计
        // （audit_log_event 同一 JSONL/审计链通道）——CRITICAL 工具的人为
        // 放行/拒绝是安全链上最重的决定，此前只回调用方（approved 分支仅
        // info log，审计无痕，事后无法回答「谁放行了这次 CRITICAL 操作」）。
        // op_type 无 CRITICAL-工具泛型变体，取族内最常见 ProcessExec 占位；
        // 真实工具名在 target、来源在 source，可追溯不依赖 op_type。
        let audit_verdict = |decision: &str, why: String| {
            self.log_audit_event(&AuditEvent {
                event_id: uuid::Uuid::new_v4().to_string(),
                request: OperationRequest {
                    id: request_id.clone(),
                    op_type: OperationType::ProcessExec,
                    danger_level: DangerLevel::Critical,
                    source: "guardian_failure_approval".to_string(),
                    target: tool.to_string(),
                    ..Default::default()
                },
                decision: decision.to_string(),
                reason: why,
                timestamp: chrono::Local::now().to_rfc3339(),
                policy_rule: "guardian_failure_policy=ask".to_string(),
            });
        };
        match verdict {
            Ok(v) => {
                let why = if v.approved {
                    format!("guardian judge failed ({reason}); user approved")
                } else {
                    verdict_denial_reason(&v, &format!("guardian judge failed ({reason})"))
                };
                audit_verdict(if v.approved { "approved" } else { "denied" }, why);
                Ok(v)
            }
            Err(e) => {
                audit_verdict(
                    "denied",
                    format!("guardian judge failed ({reason}); approval unavailable: {e}"),
                );
                Err(e)
            }
        }
    }

    /// 通用授权决策器（2026-12-05）：漂移升格审批——turn_guard
    /// 漂移信号（会话内 (tool,error) 签名连击）+ #2 分级档位达升格阈值时，
    /// 规则层/guardian 双放行的高危操作改为**人工审批**（上下文感知动态
    /// 权限的整合消费点）。裁决落审计（同 guardian 两变体口径：人为
    /// 放行/拒绝是安全链上最重的决定）。op_type 占位口径同上（ProcessExec）。
    pub fn request_policy_escalation_approval(
        &self,
        tool: &str,
        danger: &str,
        reason: &str,
        ctx: Option<&ApprovalContext>,
    ) -> Result<ApprovalVerdict, String> {
        let mgr_opt = self.approval_manager.read().clone();
        let Some(mgr) = mgr_opt.as_ref() else {
            return Err(
                "policy escalation required and no approval manager is available".to_string(),
            );
        };
        if !mgr.is_running() {
            return Err(
                "policy escalation required and the approval manager is not running".to_string(),
            );
        }
        let request_id = format!("policy-esc-{}", uuid::Uuid::new_v4());
        let danger_norm = {
            let d = danger.trim().to_uppercase();
            if d.is_empty() {
                "UNKNOWN".to_string()
            } else {
                d
            }
        };
        let verdict = match ctx {
            Some(c) => mgr.request_approval_sync_ctx(
                &request_id,
                "policy_escalation",
                tool,
                &danger_norm,
                reason,
                self.config.approval_timeout_secs,
                c,
            ),
            None => mgr.request_approval_sync(
                &request_id,
                "policy_escalation",
                tool,
                &danger_norm,
                reason,
                self.config.approval_timeout_secs,
            ),
        };
        let audit_verdict = |decision: &str, why: String| {
            self.log_audit_event(&AuditEvent {
                event_id: uuid::Uuid::new_v4().to_string(),
                request: OperationRequest {
                    id: request_id.clone(),
                    op_type: OperationType::ProcessExec,
                    danger_level: if danger_norm == "CRITICAL" {
                        DangerLevel::Critical
                    } else {
                        DangerLevel::High
                    },
                    source: "policy_escalation".to_string(),
                    target: tool.to_string(),
                    ..Default::default()
                },
                decision: decision.to_string(),
                reason: why,
                timestamp: chrono::Local::now().to_rfc3339(),
                policy_rule: "drift_escalation".to_string(),
            });
        };
        match verdict {
            Ok(v) => {
                let why = if v.approved {
                    format!("drift escalation ({reason}); user approved")
                } else {
                    verdict_denial_reason(&v, &format!("drift escalation ({reason})"))
                };
                audit_verdict(if v.approved { "approved" } else { "denied" }, why);
                Ok(v)
            }
            Err(e) => {
                audit_verdict(
                    "denied",
                    format!("drift escalation ({reason}); approval unavailable: {e}"),
                );
                Err(e)
            }
        }
    }

    /// 无上下文 LLM 命令审计：verdict 全量落审计（放行也记）
    /// ——审计的意义是事后可回答「LLM 为什么放行/拦下了这条命令」。
    /// op_type 无 CRITICAL-工具泛型变体，取族内最常见 ProcessExec 占位
    /// （同 A- 口径）；真实工具名在 target、来源在 source。
    pub fn log_guardian_verdict(
        &self,
        tool: &str,
        mode: &str,
        verdict: &crate::guardian::JudgeVerdict,
    ) {
        self.log_audit_event(&AuditEvent {
            event_id: uuid::Uuid::new_v4().to_string(),
            request: OperationRequest {
                id: uuid::Uuid::new_v4().to_string(),
                op_type: OperationType::ProcessExec,
                danger_level: DangerLevel::Critical,
                source: "guardian_review".to_string(),
                target: tool.to_string(),
                ..Default::default()
            },
            decision: if verdict.is_allow() {
                "allow"
            } else {
                "escalate"
            }
            .to_string(),
            reason: format!(
                "recommendation={} matches_rules={} risk={} intent={} rationale={}",
                verdict.recommendation,
                verdict.matches_rules,
                verdict.risk_level,
                verdict.intent,
                verdict.rationale
            ),
            timestamp: chrono::Local::now().to_rfc3339(),
            policy_rule: format!("guardian_mode={}", mode),
        });
    }

    /// 无上下文 LLM 命令审计：verdict 升格（ask/deny）→
    /// 人工审批卡。LLM 误报不无声硬拦（留人工通道）；审批不可用 = 调用方
    /// fail-closed 拒绝（loop 消费端语义）。人为裁决落审计（A- 同款）。
    /// vault（计划）：量化风险限制超限后的人工升级
    /// 通道。复用 guardian_failure 的审批直通车形态（Web/Channel 管理器
    /// 零改动）；审计落 `limit_review` 事件——「谁放行了这次超限调用」
    /// 可追溯。批准 = 计数 + 放行（调用方负责 record）；拒绝/超时/
    /// 无审批通道 = fail-closed（调用方拒绝执行）。
    pub fn request_limit_approval(
        &self,
        tool: &str,
        reason: &str,
        ctx: Option<&ApprovalContext>,
    ) -> Result<ApprovalVerdict, String> {
        let mgr_opt = self.approval_manager.read().clone();
        let Some(mgr) = mgr_opt.as_ref() else {
            // fail-closed 也是安全决策——无通道的升级同样落审计（A- 语义）。
            self.log_audit_event(&AuditEvent {
                event_id: uuid::Uuid::new_v4().to_string(),
                request: OperationRequest {
                    id: format!("limit-{}", uuid::Uuid::new_v4()),
                    op_type: OperationType::ProcessExec,
                    danger_level: DangerLevel::High,
                    source: "limit_review".to_string(),
                    target: tool.to_string(),
                    ..Default::default()
                },
                decision: "denied".to_string(),
                reason: format!(
                    "rate limit exceeded ({reason}); fail-closed: no approval manager is available"
                ),
                timestamp: chrono::Local::now().to_rfc3339(),
                policy_rule: "security.limits".to_string(),
            });
            return Err("limit exceeded and no approval manager is available".to_string());
        };
        if !mgr.is_running() {
            self.log_audit_event(&AuditEvent {
                event_id: uuid::Uuid::new_v4().to_string(),
                request: OperationRequest {
                    id: format!("limit-{}", uuid::Uuid::new_v4()),
                    op_type: OperationType::ProcessExec,
                    danger_level: DangerLevel::High,
                    source: "limit_review".to_string(),
                    target: tool.to_string(),
                    ..Default::default()
                },
                decision: "denied".to_string(),
                reason: format!(
                    "rate limit exceeded ({reason}); fail-closed: the approval manager is not running"
                ),
                timestamp: chrono::Local::now().to_rfc3339(),
                policy_rule: "security.limits".to_string(),
            });
            return Err("limit exceeded and the approval manager is not running".to_string());
        }
        let request_id = format!("limit-{}", uuid::Uuid::new_v4());
        let verdict = match ctx {
            Some(c) => mgr.request_approval_sync_ctx(
                &request_id,
                "limit_review",
                tool,
                "HIGH",
                reason,
                self.config.approval_timeout_secs,
                c,
            ),
            None => mgr.request_approval_sync(
                &request_id,
                "limit_review",
                tool,
                "HIGH",
                reason,
                self.config.approval_timeout_secs,
            ),
        };
        // 审批裁决落审计（guardian_failure_approval 同款 A- 语义）。
        // op_type 取族内最常见 ProcessExec 占位；真实工具名在 target、
        // 来源在 source，可追溯不依赖 op_type。
        let audit_verdict = |decision: &str, why: String| {
            self.log_audit_event(&AuditEvent {
                event_id: uuid::Uuid::new_v4().to_string(),
                request: OperationRequest {
                    id: request_id.clone(),
                    op_type: OperationType::ProcessExec,
                    danger_level: DangerLevel::High,
                    source: "limit_review".to_string(),
                    target: tool.to_string(),
                    ..Default::default()
                },
                decision: decision.to_string(),
                reason: why,
                timestamp: chrono::Local::now().to_rfc3339(),
                policy_rule: "security.limits".to_string(),
            });
        };
        match verdict {
            Ok(v) => {
                let why = if v.approved {
                    format!("rate limit exceeded ({reason}); user approved the override")
                } else {
                    verdict_denial_reason(&v, &format!("rate limit exceeded ({reason})"))
                };
                audit_verdict(if v.approved { "approved" } else { "denied" }, why);
                Ok(v)
            }
            Err(e) => {
                audit_verdict(
                    "denied",
                    format!("rate limit exceeded ({reason}); approval unavailable: {e}"),
                );
                Err(e)
            }
        }
    }

    /// 审批通道在场判定——dispatch 凭据闸的跳过条件。
    /// headless / 裸装配无通道时闸不启用（行为与闸落地前一致）；与
    /// [`Self::request_limit_approval`] 的无通道 fail-closed 是有意分歧
    /// （limits 基线=超限异常必须人裁，闸基线=现状合法调用，见设计
    /// 文档）。
    pub fn has_approval_channel(&self) -> bool {
        self.approval_manager
            .read()
            .as_ref()
            .map(|m| m.is_running())
            .unwrap_or(false)
    }

    /// 凭据引用出域审批——dispatch 链凭据闸的直卡
    /// 通道（真值注入前的人工同意面，管线对解析后真值不可见的时序空隙
    /// 收口）。镜像 [`Self::request_limit_approval`]：无通道/未运行
    /// fail-closed 落审计（A- 语义）；有通道经 `request_approval_sync_ctx`
    /// 出卡（`credential_use` 操作名 / HIGH / auditor 配置超时，Web/Channel
    /// 管理器零改动），裁决落审计。op_type 占位 ProcessExec 同 limits
    /// （真实工具名在 target、来源在 source，可追溯不依赖 op_type）。
    pub fn request_credential_use_approval(
        &self,
        tool: &str,
        reason: &str,
        ctx: Option<&ApprovalContext>,
    ) -> Result<ApprovalVerdict, String> {
        let mgr_opt = self.approval_manager.read().clone();
        let Some(mgr) = mgr_opt.as_ref() else {
            self.log_audit_event(&AuditEvent {
                event_id: uuid::Uuid::new_v4().to_string(),
                request: OperationRequest {
                    id: format!("creduse-{}", uuid::Uuid::new_v4()),
                    op_type: OperationType::ProcessExec,
                    danger_level: DangerLevel::High,
                    source: "credential_gate".to_string(),
                    target: tool.to_string(),
                    ..Default::default()
                },
                decision: "denied".to_string(),
                reason: format!(
                    "credential use ({reason}); fail-closed: no approval manager is available"
                ),
                timestamp: chrono::Local::now().to_rfc3339(),
                policy_rule: "security.credential_gate".to_string(),
            });
            return Err("credential gate: no approval manager is available".to_string());
        };
        if !mgr.is_running() {
            self.log_audit_event(&AuditEvent {
                event_id: uuid::Uuid::new_v4().to_string(),
                request: OperationRequest {
                    id: format!("creduse-{}", uuid::Uuid::new_v4()),
                    op_type: OperationType::ProcessExec,
                    danger_level: DangerLevel::High,
                    source: "credential_gate".to_string(),
                    target: tool.to_string(),
                    ..Default::default()
                },
                decision: "denied".to_string(),
                reason: format!(
                    "credential use ({reason}); fail-closed: the approval manager is not running"
                ),
                timestamp: chrono::Local::now().to_rfc3339(),
                policy_rule: "security.credential_gate".to_string(),
            });
            return Err("credential gate: the approval manager is not running".to_string());
        }
        let request_id = format!("creduse-{}", uuid::Uuid::new_v4());
        let verdict = match ctx {
            Some(c) => mgr.request_approval_sync_ctx(
                &request_id,
                "credential_use",
                tool,
                "HIGH",
                reason,
                self.config.approval_timeout_secs,
                c,
            ),
            None => mgr.request_approval_sync(
                &request_id,
                "credential_use",
                tool,
                "HIGH",
                reason,
                self.config.approval_timeout_secs,
            ),
        };
        // 审批裁决落审计（limit/guardian 同款 A- 语义）。
        let audit_verdict = |decision: &str, why: String| {
            self.log_audit_event(&AuditEvent {
                event_id: uuid::Uuid::new_v4().to_string(),
                request: OperationRequest {
                    id: request_id.clone(),
                    op_type: OperationType::ProcessExec,
                    danger_level: DangerLevel::High,
                    source: "credential_gate".to_string(),
                    target: tool.to_string(),
                    ..Default::default()
                },
                decision: decision.to_string(),
                reason: why,
                timestamp: chrono::Local::now().to_rfc3339(),
                policy_rule: "security.credential_gate".to_string(),
            });
        };
        match verdict {
            Ok(v) => {
                let why = if v.approved {
                    format!("credential use on {tool} approved by user ({reason})")
                } else {
                    // BUG-20270101-013：022 消费侧横扫补臂——credential 闸
                    // 直调臂同走拒绝归因单一真相源（verdict_denial_reason）：
                    // 系统裁决（超时/清理）按系统语义入链，不再叙述成
                    // 「rejected: <系统注记>」（与 user 拒绝不可区分）。
                    format!(
                        "{} ({reason})",
                        verdict_denial_reason(&v, &format!("credential use on {tool}"))
                    )
                };
                audit_verdict(if v.approved { "approved" } else { "denied" }, why);
                Ok(v)
            }
            Err(e) => {
                audit_verdict(
                    "denied",
                    format!("credential use on {tool}: approval unavailable: {e} ({reason})"),
                );
                Err(e)
            }
        }
    }

    pub fn request_guardian_verdict_approval(
        &self,
        tool: &str,
        risk: &str,
        mode: &str,
        verdict: &crate::guardian::JudgeVerdict,
        ctx: Option<&ApprovalContext>,
    ) -> Result<ApprovalVerdict, String> {
        let mgr_opt = self.approval_manager.read().clone();
        let Some(mgr) = mgr_opt.as_ref() else {
            return Err(
                "guardian flagged the operation and no approval manager is available".to_string(),
            );
        };
        if !mgr.is_running() {
            return Err(
                "guardian flagged the operation and the approval manager is not running"
                    .to_string(),
            );
        }
        let request_id = format!("guardian-{}", uuid::Uuid::new_v4());
        let reason = format!(
            "Guardian (LLM audit) recommendation={} (matches_rules={}): {}",
            verdict.recommendation, verdict.matches_rules, verdict.rationale
        );
        let danger = {
            let d = risk.trim().to_uppercase();
            if d.is_empty() {
                "UNKNOWN".to_string()
            } else {
                d
            }
        };
        let outcome = match ctx {
            Some(c) => mgr.request_approval_sync_ctx(
                &request_id,
                "guardian_review",
                tool,
                &danger,
                &reason,
                self.config.approval_timeout_secs,
                c,
            ),
            None => mgr.request_approval_sync(
                &request_id,
                "guardian_review",
                tool,
                &danger,
                &reason,
                self.config.approval_timeout_secs,
            ),
        };
        let audit_decision = |decision: &str, why: String| {
            self.log_audit_event(&AuditEvent {
                event_id: uuid::Uuid::new_v4().to_string(),
                request: OperationRequest {
                    id: request_id.clone(),
                    op_type: OperationType::ProcessExec,
                    danger_level: DangerLevel::Critical,
                    source: "guardian_verdict_approval".to_string(),
                    target: tool.to_string(),
                    ..Default::default()
                },
                decision: decision.to_string(),
                reason: why,
                timestamp: chrono::Local::now().to_rfc3339(),
                policy_rule: format!("guardian_mode={}", mode),
            });
        };
        match outcome {
            Ok(v) => {
                let why = if v.approved {
                    format!("guardian verdict ({reason}); user approved")
                } else {
                    verdict_denial_reason(&v, &format!("guardian verdict ({reason})"))
                };
                audit_decision(if v.approved { "approved" } else { "denied" }, why);
                Ok(v)
            }
            Err(e) => {
                audit_decision(
                    "denied",
                    format!("guardian verdict ({reason}); approval unavailable: {e}"),
                );
                Err(e)
            }
        }
    }

    /// Set the audit log file path for date-based log file output.
    ///
    /// When configured, `log_audit_event()` will append events as JSON lines
    /// to the specified file path. This mirrors Go's behavior of writing audit
    /// events directly to a date-based log file.
    pub fn set_log_file(&self, path: &str) {
        *self.log_file_path.write() = Some(PathBuf::from(path));
    }

    /// Get the current audit log file path, if configured.
    pub fn get_log_file_path(&self) -> Option<PathBuf> {
        self.log_file_path.read().clone()
    }

    /// Set the approval manager for interactive approval dialogs.
    ///
    /// Equivalent to Go's `SecurityAuditor.SetApprovalManager()`.
    pub fn set_approval_manager(&self, mgr: Arc<dyn ApprovalManager>) {
        *self.approval_manager.write() = Some(mgr);
    }

    /// Get a reference to the current approval manager, if any.
    ///
    /// Equivalent to Go's `SecurityAuditor.GetApprovalManager()`.
    pub fn get_approval_manager(&self) -> Option<Arc<dyn ApprovalManager>> {
        self.approval_manager.read().clone()
    }

    /// 挂载审批记忆规则表热载器（gateway 装配；`approval_rules.json`
    /// 磁盘变化经 `HotReloader::check()` 在每次查询前自动重读）。
    pub fn set_approval_rules(
        &self,
        hot: Arc<nemesis_config::HotReloader<Vec<crate::approval_rules::ApprovalRule>>>,
    ) {
        *self.approval_rules.write() = Some(hot);
    }

    /// Cleanup old audit logs.
    ///
    /// Equivalent to Go's `SecurityAuditor.CleanupOldAuditLogs()`.
    /// Events are persisted to file; this method is a no-op but provided
    /// for API parity.
    pub fn cleanup_old_audit_logs(&self) -> Result<(), String> {
        // No-op: events are persisted to the audit log file.
        // File-based retention can be handled externally by rotating the log file.
        Ok(())
    }

    /// Set rules for an operation type.
    pub fn set_rules(&self, op_type: OperationType, rules: Vec<SecurityRule>) {
        let mut r = self.rules.write();
        r.insert(op_type, rules);
    }

    /// Set the default action for unmatched requests.
    pub fn set_default_action(&self, action: &str) {
        *self.default_action.write() = action.to_string();
    }

    /// 设置 exec/spawn 未知命令姿态（allow/ask/deny）。空串 = 未配置
    /// （落 default_action 旧行为）。只在配置键真实存在时调用。
    pub fn set_exec_unknown_policy(&self, policy: &str) {
        *self.exec_unknown_policy.write() = policy.to_lowercase();
    }

    /// Full Access 编辑器放行开关注入（用户裁决，gateway 装配处
    /// 调用；同一 Arc 同时交给 web editor handler 读写——统一定义）。
    pub fn set_editor_access(&self, state: Arc<crate::editor_access::EditorAccessState>) {
        *self.editor_access.write() = Some(state);
    }

    /// 读取注入的 editor 开关态（未注入 = None）。gateway 装配处经
    /// [`EditorAccessState::fence_gate`](crate::editor_access:EditorAccessState::fence_gate)
    /// 把同一 Arc 的围栏闸门递给工具层 WorkspaceBoundary（
    /// 两层不认账修复：审批层与围栏同一裁决源）。
    pub fn editor_access(&self) -> Option<Arc<crate::editor_access::EditorAccessState>> {
        self.editor_access.read().clone()
    }

    /// 免打扰运行时态注入（Part 2，gateway 装配处调用；
    /// 同一 Arc 同时交给 web security handler 读写——统一定义，editor_access
    /// 同款双注入）。
    pub fn set_approval_auto_approve(
        &self,
        state: Arc<crate::approval_auto::ApprovalAutoApproveState>,
    ) {
        *self.approval_auto.write() = Some(state);
    }

    /// 免打扰是否生效（未装配或开关关 = false，行为与旧路径一致）。
    /// 可见（2026-11-23 ABCD 批 A）：dispatch 凭据闸 auto 臂消费——
    /// 全局免打扰 ∨ 凭据开关任一开即凭据卡免卡（原始投诉根治）。
    pub fn approval_auto_enabled(&self) -> bool {
        self.approval_auto
            .read()
            .as_ref()
            .is_some_and(|s| s.enabled())
    }

    /// 会话级全部放行运行时态注入（长任务，gateway
    /// 装配处调用；同一 Arc 同时交给 web security handler 读写——单一真相
    /// 源，approval_auto 同款双注入）。
    pub fn set_session_allow_all(
        &self,
        state: Arc<crate::session_allow_all::SessionAllowAllState>,
    ) {
        *self.session_allow_all.write() = Some(state);
    }

    /// 接线 JSONL 结构化审计通道(每条判定含 `policy_rule`,审计页
    /// security.audit 的数据源)。装配期调用一次;`enabled=false` = 显式
    /// 禁用(优先于 `config` 既有字段)。
    pub fn set_audit_jsonl_log(&self, enabled: bool, dir: String) {
        *self.audit_jsonl.write() = Some((enabled, dir));
    }

    /// Check if enabled.
    pub fn is_enabled(&self) -> bool {
        *self.enabled.read()
    }

    /// Enable the auditor.
    pub fn enable(&self) {
        *self.enabled.write() = true;
        tracing::info!("[Security] Security auditor enabled");
    }

    /// Disable the auditor.
    pub fn disable(&self) {
        *self.enabled.write() = false;
        tracing::warn!("[Security] Security auditor DISABLED - all operations will be allowed!");
    }

    /// Request permission for an operation.
    /// Returns (allowed, error_message, request_id).
    pub fn request_permission(&self, req: &OperationRequest) -> (bool, Option<String>, String) {
        self.request_permission_with_ctx(req, None)
    }

    /// (b): 带来源上下文的审批入口。`ctx` 来自 pipeline 提取的
    /// `ToolInvocation.metadata`（来源通道/对话）；None = 无上下文（行为
    /// 与旧路径逐字节一致）。上下文只影响 RequireApproval 臂传给审批
    /// 管理器的路由信息，策略评估/审计事件完全不变。
    pub fn request_permission_with_ctx(
        &self,
        req: &OperationRequest,
        ctx: Option<&ApprovalContext>,
    ) -> (bool, Option<String>, String) {
        let (allowed, err, _) = self.request_permission_tracked(req, ctx);
        (allowed, err, req.id.clone())
    }

    /// 行动代理 （PLAN 凭条 `approval_ref` 契约字段）：同
    /// [`Self::request_permission_with_ctx`]，但第三返回值语义收窄——仅
    /// RequireApproval 经交互审批管理器**人工批准**时 `Some(req.id)`（=
    /// 审批卡 request_id，凭条审批引用的取值来源）；直通 / 规则表自动
    /// 放行 / 免打扰自动放行 / 策略拒绝 / 无管理器挂起 = None（没人看过
    /// 卡就不算审批引用，凭条不伪造背书）。
    pub fn request_permission_tracked(
        &self,
        req: &OperationRequest,
        ctx: Option<&ApprovalContext>,
    ) -> (bool, Option<String>, Option<String>) {
        let (allowed, err, approval_id, _) = self.request_permission_tracked_batch(req, ctx, &[]);
        (allowed, err, approval_id)
    }

    /// 批内多目标形态（BUG-20261220-011）：同
    /// [`Self::request_permission_tracked`]，另评估 `extra_targets`——一次
    /// 调用携带的其余操作对象（pipeline 经
    /// [`crate::types::extract_secondary_targets`] 提取）。逐条按同一套
    /// 规则评估：任一 Denied 即整批拒；RequireApproval 路径全部有记忆
    /// 规则才自动放行，否则审批卡按首个待批路径发起。
    ///
    /// 第四返回值 = 生效路径：判定由批内**非主 target** 的路径决定（命中
    /// deny/ask 的那条）时 `Some(path)`，审计/告警按它归因；单目标或主
    /// target 判定 = `None`。命令行 op 的 target 是命令不是路径，
    /// `extra_targets` 对其不生效。
    pub fn request_permission_tracked_batch(
        &self,
        req: &OperationRequest,
        ctx: Option<&ApprovalContext>,
        extra_targets: &[String],
    ) -> (bool, Option<String>, Option<String>, Option<String>) {
        if !self.is_enabled() {
            return (true, None, None, None);
        }

        self.total_events.fetch_add(1, Ordering::SeqCst);

        let (mut decision, mut reason, mut policy) = self.evaluate_request(req);

        // 批内多目标折叠（BUG-20261220-011）：`extra_targets` 逐条按同一
        // 套规则评估（[`Self::evaluate_request`] 纯函数无副作用）——任一
        // 路径 Denied 即整批拒（deny-first，与规则三遍扫同向）；无 deny
        // 时收集全部 RequireApproval 路径（含主 target）。`folded` =
        // 生效请求：判定由哪条路径决定就换哪条（审批卡 target / 拒绝
        // 文案 / 审计事件 / 待批台账同源）；None = 单目标原判定（热路径
        // 零额外开销）。主 target 已 Denied = 原判定优先，不再看其余路径。
        let batch = !extra_targets.is_empty()
            && !matches!(
                req.op_type,
                OperationType::ProcessExec
                    | OperationType::ProcessSpawn
                    | OperationType::ProcessKill
                    | OperationType::ProcessSuspend
            );
        let mut askers: Vec<BatchAsk> = Vec::new();
        let mut folded: Option<OperationRequest> = None;
        // 批内去重后的路径总数（含主 target）；据此判断「批内是否有免审批
        // 的路径」（连同各待审批路径理由是否一致）决定文案要不要逐条标注。
        let mut path_count = 1usize;
        if batch && decision != SecurityDecision::Denied {
            if decision == SecurityDecision::RequireApproval {
                askers.push(BatchAsk {
                    target: req.target.clone(),
                    reason: reason.clone(),
                    policy: policy.clone(),
                });
            }
            let mut seen: Vec<&str> = Vec::with_capacity(extra_targets.len() + 1);
            seen.push(req.target.as_str());
            let mut denied: Option<BatchAsk> = None;
            for t in extra_targets {
                let t = t.as_str();
                if t.is_empty() || seen.contains(&t) {
                    continue;
                }
                seen.push(t);
                let mut probe = req.clone();
                probe.target = t.to_string();
                let (d, why, pol) = self.evaluate_request(&probe);
                match d {
                    SecurityDecision::Denied => {
                        if denied.is_none() {
                            denied = Some(BatchAsk {
                                target: t.to_string(),
                                reason: why,
                                policy: pol,
                            });
                        }
                    }
                    SecurityDecision::RequireApproval => askers.push(BatchAsk {
                        target: t.to_string(),
                        reason: why,
                        policy: pol,
                    }),
                    SecurityDecision::Allowed => {}
                }
            }
            path_count = seen.len();
            if let Some(d) = denied {
                decision = SecurityDecision::Denied;
                reason = d.reason;
                policy = d.policy;
                askers.clear();
                let mut eff_req = req.clone();
                eff_req.target = d.target;
                folded = Some(eff_req);
            } else if !askers.is_empty() {
                decision = SecurityDecision::RequireApproval;
                if batch_needs_path_labels(&askers, path_count) {
                    reason = batch_ask_reason(&askers);
                }
                policy = askers[0].policy.clone();
                let mut eff_req = req.clone();
                eff_req.target = askers[0].target.clone();
                folded = Some(eff_req);
            }
        }

        // 审批 pattern 记忆——require_approval 先查「总是允许」规则表，
        // 命中且层级安全门放行（CRITICAL 仅 process_exec 豁免）则自动放行，
        // 审计事件标注 auto_by_rule。查前 check() 让 approval_rules.json 的
        // 磁盘变化（审批卡写入 / CLI 清理 / 手工编辑）即时生效。
        // 带 force_approval 旗标的请求**跳过**规则表
        // ——pre-exec 命中的卡片必须到达人，pattern 记忆不得自动放行。
        if decision == SecurityDecision::RequireApproval
            && req.force_approval.is_none()
            && let Some(hot) = self.approval_rules.read().clone()
        {
            hot.check();
            let rules = hot.get();
            // 任务粒度回收：作用域源 = ctx.session_key（空键视同无
            // 会话——cron 等幂面只吃全局规则，任务内规则永不越会话生效）。
            let rule_session = ctx
                .map(|c| c.session_key.as_str())
                .filter(|s| !s.is_empty());
            // 批形态（BUG-20261220-011）：待审批路径**全部**有记忆规则才
            // 自动放行；部分覆盖 = 剔除已覆盖路径，剩余的继续走后续臂
            // （审批卡 target / 免打扰落规则都指向未覆盖的那条）。命令行
            // op 不进批形态（上方 `batch` 已排除），下方三个二次校验臂
            // 对批形态恒不触发。
            let mut batch_residual = false;
            if batch {
                let mut hits: Vec<String> = Vec::new();
                let mut residual: Vec<BatchAsk> = Vec::new();
                for ask in askers {
                    match crate::approval_rules::find_auto_allow_rule(
                        &rules,
                        &req.op_type.to_string(),
                        &ask.target,
                        &req.danger_level.to_string(),
                        rule_session,
                    ) {
                        Some(rule) => hits.push(rule.pattern.clone()),
                        None => residual.push(ask),
                    }
                }
                if residual.is_empty() {
                    self.allowed_count.fetch_add(1, Ordering::SeqCst);
                    let event = AuditEvent {
                        event_id: uuid::Uuid::new_v4().to_string(),
                        request: req.clone(),
                        decision: "allowed".to_string(),
                        reason: format!(
                            "auto allowed by approval rules (batch {} paths)",
                            hits.len()
                        ),
                        timestamp: chrono::Local::now().to_rfc3339(),
                        policy_rule: format!("auto_by_rule:{}", hits.join(",")),
                    };
                    self.log_audit_event(&event);
                    return (true, None, None, None);
                }
                batch_residual = true;
                askers = residual;
            }
            if !batch_residual
                && let Some(rule) = crate::approval_rules::find_auto_allow_rule(
                    &rules,
                    &req.op_type.to_string(),
                    &req.target,
                    &req.danger_level.to_string(),
                    rule_session,
                )
            {
                // 敏感 flag 放行臂二次校验：**粗**记忆规则的归约形态
                // （exec `git push *`）不区分破坏性 flag——已批准
                // `git push origin main` 的记忆不得静默放行 --force
                // 变体。命中 = 留痕 flag_hit 后**跳过本条自动放行**
                // （fall through 到后续臂/人工卡）。仅命令行 op；会话
                // allow-all / 免打扰开关是用户显式无人值守意志，
                // 刻意不受本闸约束（显式意图优先）。
                //
                // BUG-20261118-094 显式批准豁免：匹配规则 pattern 前缀
                // **本身含该 flag** = 用户对破坏力维度显式点过头（批准
                // `git push --force origin main` + 总是允许 → B26 写侧
                // 细化产出 `git push --force *`，matches_rule 读侧臂也
                // 只对「flag 不在 pattern」拒绝）→ 该 flag 不再拦。
                // 豁免前本闸无条件拦，B26 细化产出的显式 flag 规则全部
                // 成为死信（每次弹卡，与「总是允许」语义自相矛盾；
                // 同构对照：`git push --no-verify *` 不在 matcher 词表、
                // 端到端能放行——同机制两 flag 相反行为，证伪「flag 永不
                // 放行」的政策解释）。matcher 词表比 SENSITIVE_FLAGS 宽
                // （rm -rf / taskkill /f / docker -f / clean -f 等），
                // 未进 pattern 的 flag 照拦（粗规则防线不回归）。
                let flag_blocked = matches!(
                    req.op_type,
                    OperationType::ProcessExec | OperationType::ProcessSpawn
                ) && {
                    let flags = matcher::scan_dangerous_flags(&req.target);
                    let pattern_tokens = crate::command_arity::tokenize_command(&rule.pattern);
                    let unapproved: Vec<&str> = flags
                        .into_iter()
                        .filter(|f| !pattern_tokens.iter().any(|p| p == f))
                        .collect();
                    if unapproved.is_empty() {
                        false
                    } else {
                        let event = AuditEvent {
                            event_id: uuid::Uuid::new_v4().to_string(),
                            request: req.clone(),
                            decision: "require_approval".to_string(),
                            reason: format!(
                                "sensitive flag_hit={} blocked auto-allow rule ({})",
                                unapproved.join(","),
                                rule.pattern
                            ),
                            timestamp: chrono::Local::now().to_rfc3339(),
                            policy_rule: "sensitive_flag".to_string(),
                        };
                        self.log_audit_event(&event);
                        true
                    }
                };
                // P1-4 命令替换/动态展开放行臂二次校验（与 sensitive flag
                // 臂同构，含 BUG-20261118-094 豁免镜像）：记忆规则是粗
                // 归约形态，替换体/展开体静态不可解析（BUG-20261223-036
                // 起从 `$(`/反引号替换面扩展到拼接/展开族：`${}`、`$'`、
                // `$*@$!$N`、顺序赋值+引用，词表见
                // `matcher::has_dynamic_expansion`）——命中即跳过本条自
                // 动放行（fall through 到人工卡）。pattern 含 sigil =
                // 显式意志豁免（`matcher::pattern_has_dynamic_sigil`）。
                let subst_blocked = matches!(
                    req.op_type,
                    OperationType::ProcessExec | OperationType::ProcessSpawn
                ) && matcher::has_dynamic_expansion(&req.target)
                    && !matcher::pattern_has_dynamic_sigil(&rule.pattern);
                if subst_blocked {
                    let event = AuditEvent {
                        event_id: uuid::Uuid::new_v4().to_string(),
                        request: req.clone(),
                        decision: "require_approval".to_string(),
                        reason: format!(
                            "command substitution/expansion blocked auto-allow rule ({})",
                            rule.pattern
                        ),
                        timestamp: chrono::Local::now().to_rfc3339(),
                        policy_rule: "command_substitution".to_string(),
                    };
                    self.log_audit_event(&event);
                    tracing::info!(
                        "[CmdSubst] auto-allow rule degraded to approval: pattern `{}` target `{}`",
                        rule.pattern,
                        req.target
                    );
                }
                // A5（2027-01-01）未引号变量展开放行臂二次校验（与 subst
                // 臂并行同构）：裸 `$名字` / cmd `%VAR%` 在变量**已设**时
                // （环境/继承/父进程注入）未引号展开注入旗标/参数
                // （`git push $X` 在 `$X=--force` 下实际执行 force push），
                // 静态 allow 规则与 flag 校验看见的都是展开前字面文本。
                // 引号感知（`echo '$HOME'` 单引号豁免）见
                // `matcher::has_unquoted_var_expansion`；pattern 含变量
                // 形态 = 显式意志豁免（`matcher::pattern_has_unquoted_var`）。
                let var_blocked = matches!(
                    req.op_type,
                    OperationType::ProcessExec | OperationType::ProcessSpawn
                ) && matcher::has_unquoted_var_expansion(&req.target)
                    && !matcher::pattern_has_unquoted_var(&rule.pattern);
                if var_blocked {
                    let event = AuditEvent {
                        event_id: uuid::Uuid::new_v4().to_string(),
                        request: req.clone(),
                        decision: "require_approval".to_string(),
                        reason: format!(
                            "unquoted variable expansion blocked auto-allow rule ({})",
                            rule.pattern
                        ),
                        timestamp: chrono::Local::now().to_rfc3339(),
                        policy_rule: "unquoted_var_expansion".to_string(),
                    };
                    self.log_audit_event(&event);
                    tracing::info!(
                        "[VarExpand] auto-allow rule degraded to approval: pattern `{}` target `{}`",
                        rule.pattern,
                        req.target
                    );
                }
                // A2（2026-12-18）env 赋值放行臂二次校验（与 sensitive
                // flag / 命令替换臂同构）：剥透明前缀是归约端同判语义，
                // 但 env KEY 是执行面注入通道（GIT_PAGER/LD_PRELOAD
                // 族）——命中即跳过本条自动放行。**无 pattern 豁免臂**
                // （与 flag/subst 臂不同）：危险键没有「写进规则就免卡」
                // 的通道；要免卡走会话级放行/免打扰这类显式无人值守
                // 意志。
                let env_blocked = matches!(
                    req.op_type,
                    OperationType::ProcessExec | OperationType::ProcessSpawn
                ) && {
                    let unapproved = matcher::scan_dangerous_env_assignments(&req.target);
                    if unapproved.is_empty() {
                        false
                    } else {
                        let event = AuditEvent {
                            event_id: uuid::Uuid::new_v4().to_string(),
                            request: req.clone(),
                            decision: "require_approval".to_string(),
                            reason: format!(
                                "sensitive env_hit={} blocked auto-allow rule ({})",
                                unapproved.join(","),
                                rule.pattern
                            ),
                            timestamp: chrono::Local::now().to_rfc3339(),
                            policy_rule: "sensitive_env".to_string(),
                        };
                        self.log_audit_event(&event);
                        true
                    }
                };
                // 解释器载荷放行臂二次校验（复核批，2026-12-18）：记忆
                // 规则按**外层**命令匹配——`bash *`/`python *` 罩住
                // `bash -c "rm -rf ./build"` 的外层形态；evaluate 的载荷
                // 扫描判了 RequireApproval，本臂却因外层命中粗规则又放
                // 回去 = 载荷的 deny/ask 规则与危险结构词表对「包装器级
                // 记忆规则」整体失效（探针坐实：ask `rm -rf *` + 记忆
                // `bash *` 下 `bash -c "rm -rf ./build"` 自动放行）。
                // 判定与 evaluate 同一函数（[`interpreter_payload_hit`]，
                // 单一真相源）：载荷命中 deny/ask 规则或危险结构 = 跳过
                // 本条自动放行。**无 pattern 豁免臂**（与 env 臂同理：
                // 载荷语义留不进归约 pattern）。仅命令行 op。
                let payload_blocked = req.op_type == OperationType::ProcessExec && {
                    let payloads = matcher::extract_interpreter_payloads(
                        &matcher::normalize_exec_command(&req.target),
                    );
                    let rules = self.rules.read();
                    let hit = interpreter_payload_hit(
                        rules.get(&req.op_type).map(Vec::as_slice),
                        req,
                        &payloads,
                    );
                    if let Some((_, reason, _)) = hit {
                        let event = AuditEvent {
                            event_id: uuid::Uuid::new_v4().to_string(),
                            request: req.clone(),
                            decision: "require_approval".to_string(),
                            reason: format!(
                                "sensitive payload blocked auto-allow rule ({}): {}",
                                rule.pattern, reason
                            ),
                            timestamp: chrono::Local::now().to_rfc3339(),
                            policy_rule: "interpreter_payload".to_string(),
                        };
                        self.log_audit_event(&event);
                        true
                    } else {
                        false
                    }
                };
                if !flag_blocked
                    && !subst_blocked
                    && !var_blocked
                    && !env_blocked
                    && !payload_blocked
                {
                    self.allowed_count.fetch_add(1, Ordering::SeqCst);
                    let scope_note = rule
                        .scope
                        .as_deref()
                        .map(|s| format!(" task_scope={s}"))
                        .unwrap_or_default();
                    let event = AuditEvent {
                        event_id: uuid::Uuid::new_v4().to_string(),
                        request: req.clone(),
                        decision: "allowed".to_string(),
                        reason: format!(
                            "auto allowed by approval rule ({} {}{})",
                            rule.op, rule.pattern, scope_note
                        ),
                        timestamp: chrono::Local::now().to_rfc3339(),
                        policy_rule: format!("auto_by_rule:{}", rule.pattern),
                    };
                    self.log_audit_event(&event);
                    return (true, None, None, None);
                }
                // flag_blocked：fall through（会话 allow-all / 免打扰 /
                // 人工卡照常接力）。
            }
            if batch_residual {
                // 记忆剔除了部分待审批路径：生效请求改指首个未覆盖路径。
                let mut eff_req = req.clone();
                eff_req.target = askers[0].target.clone();
                folded = Some(eff_req);
                if batch_needs_path_labels(&askers, path_count) {
                    reason = batch_ask_reason(&askers);
                }
                policy = askers[0].policy.clone();
            }
        }

        // 生效请求：批形态下 = 判定归因的那条路径（`folded`），否则就是
        // `req` 本身。后续各臂的 target / 审计事件 / 审批卡 / 待批台账
        // 一律取它。`eff_target` = 判定归因到**非主 target** 路径时上报
        // （pipeline 的拦截审计/告警按它归因），否则 None。
        let eff = folded.as_ref().unwrap_or(req);
        let eff_target = folded
            .as_ref()
            .filter(|r| r.target != req.target)
            .map(|r| r.target.clone());

        // 会话级全部放行（长任务）：RequireApproval
        // 且 ctx.session_key 命中启用集 = 自动放行（**含 force_approval 卡
        // 与 CRITICAL**——裁决语义；对 force 的跳过闸只管 pattern 记忆，
        // 管不到本块）。优先级：规则表 → 本块 → 免打扰 → 人工卡
        // （更具体的意图先落审计标记）。硬边界：Denied 根本到不了
        // RequireApproval；estop 冻结在上游 dispatch 已拦。ctx 缺席/无会话
        // 键（cron 等）= 无会话可挂，跳过本块（fail-safe 走后续路径）。
        // 集群来源天然按键匹配：B 端集群会话键不匹配照旧弹卡。
        // BUG-20270102-016：子代理工具调用 session_key = `subagent:{uuid}`，
        // 父会话开启的全部放行按键精确匹配不命中 → 卡照弹，无人值守语义
        // 对子代理失效（spawn 链每张子卡干等 300s 超时拒）。session_key
        // 未命中时回退 root_session_key 兜底命中——血统键由 loop 侧装配
        // （dispatch_approval_ctx / invocation metadata / lsp 路由元数据），
        // 空或 == session_key（非子代理）不参与兜底；bump/审计仍记**命中键**
        // （count 面板按真实挂靠会话计数）。
        let allow_all_hit = (|| {
            let sa = self.session_allow_all.read().clone()?;
            let c = ctx?;
            if !c.session_key.is_empty() && sa.check(&c.session_key) {
                return Some((sa, c.session_key.clone()));
            }
            if !c.root_session_key.is_empty()
                && c.root_session_key != c.session_key
                && sa.check(&c.root_session_key)
            {
                return Some((sa, c.root_session_key.clone()));
            }
            None
        })();
        if decision == SecurityDecision::RequireApproval
            && let Some((sa, hit_key)) = allow_all_hit
        {
            self.allowed_count.fetch_add(1, Ordering::SeqCst);
            sa.bump(&hit_key);
            let event = AuditEvent {
                event_id: uuid::Uuid::new_v4().to_string(),
                request: eff.clone(),
                decision: "allowed".to_string(),
                reason: "auto approved by session allow-all (session-scoped unattended mode)"
                    .to_string(),
                timestamp: chrono::Local::now().to_rfc3339(),
                policy_rule: "session_allow_all".to_string(),
            };
            self.log_audit_event(&event);
            tracing::info!(
                "[SessionAllowAll] auto-approved {} {} (risk {}) session {}",
                eff.op_type,
                eff.target,
                eff.danger_level,
                hit_key
            );
            return (true, None, None, None);
        }

        // 免打扰开关（Part 2）：RequireApproval 且开关开 =
        // 自动放行（不弹卡）。优先级低于 pattern 记忆（上块先命中先走，本块
        // 轮不到）；guardian 二审/approval 弹窗/doom-loop 卡都在 manager 之后
        // 或另行直调，不经本块（保持人工，计划不动清单）。集群来源
        // （worker auditor ask，channel=="cluster"）把该 (op,target,risk)
        // 落成持久 pattern 规则——同一节点后续同类操作命中规则即放行，
        // 无需每次经本开关；对话来源不落（用户只对当次操作点头）。
        if decision == SecurityDecision::RequireApproval && self.approval_auto_enabled() {
            self.allowed_count.fetch_add(1, Ordering::SeqCst);
            let auto = self.approval_auto.read().clone();
            if let Some(auto) = auto {
                auto.bump();
            }
            // 持久化（仅集群来源；层级门不过/写盘失败都只 warn 不影响放行
            // ——放行裁决在前，落盘是尽力而为的加速）。
            if ctx.is_some_and(|c| c.channel == "cluster")
                && let Some(hot) = self.approval_rules.read().clone()
            {
                let rules_path = hot.path().to_path_buf();
                let op = eff.op_type.to_string();
                let risk = eff.danger_level.to_string();
                // 免打扰集群持久化保持全局规则（None）：显式无人值守意志 +
                // 加速语义——任务内（scoped）形态只归「本任务内允许」按钮，
                // 节点级加速规则不随单任务终态消失。
                // 批形态（BUG-20261220-011）= 每条待审批路径各落一条规则
                // （单目标 = 原语义一条）。
                let batch_targets: Vec<String> = if batch {
                    askers.iter().map(|a| a.target.clone()).collect()
                } else {
                    Vec::new()
                };
                let persist_targets: &[String] = if batch {
                    &batch_targets
                } else {
                    std::slice::from_ref(&eff.target)
                };
                for target in persist_targets {
                    match crate::approval_rules::persist_auto_allow_rule(
                        &rules_path,
                        &op,
                        target,
                        &risk,
                        None,
                    ) {
                        Ok(Some(pattern)) => {
                            // 落盘即自刷新：规则当轮可见，不赌下次 ask 的
                            // mtime 检测（分辨率/瞬时 stat 失败都可能漏检，
                            // CI Windows 假红）。
                            hot.force_reload();
                            tracing::info!(
                                "[ApprovalAuto] cluster ask auto-approved + persisted rule: {} {}",
                                op,
                                pattern
                            );
                        }
                        Ok(None) => {
                            tracing::warn!(
                                "[ApprovalAuto] cluster ask auto-approved; rule not persisted \
                                 (layer gate: {op}/{risk})"
                            );
                        }
                        Err(e) => {
                            tracing::warn!(
                                "[ApprovalAuto] cluster ask auto-approved; rule persist failed: {e}"
                            );
                        }
                    }
                }
            }
            let event = AuditEvent {
                event_id: uuid::Uuid::new_v4().to_string(),
                request: eff.clone(),
                decision: "allowed".to_string(),
                reason: "auto approved by security.approvals.auto_approve (unattended mode)"
                    .to_string(),
                timestamp: chrono::Local::now().to_rfc3339(),
                policy_rule: "auto_by_config".to_string(),
            };
            self.log_audit_event(&event);
            tracing::info!(
                "[ApprovalAuto] auto-approved {} {} (risk {}) from channel {:?}",
                eff.op_type,
                eff.target,
                eff.danger_level,
                ctx.map(|c| c.channel.as_str()).unwrap_or("<none>")
            );
            return (true, None, None, None);
        }

        let decision_str = match decision {
            SecurityDecision::Allowed => "allowed",
            SecurityDecision::Denied => "denied",
            SecurityDecision::RequireApproval => "pending",
        };

        // Log the audit event to persistent storage
        let event = AuditEvent {
            event_id: uuid::Uuid::new_v4().to_string(),
            request: eff.clone(),
            decision: decision_str.to_string(),
            reason: reason.clone(),
            timestamp: chrono::Local::now().to_rfc3339(),
            policy_rule: policy.clone(),
        };
        self.log_audit_event(&event);

        match decision {
            SecurityDecision::Allowed => {
                self.allowed_count.fetch_add(1, Ordering::SeqCst);
                (true, None, None, None)
            }
            SecurityDecision::Denied => {
                self.denied_count.fetch_add(1, Ordering::SeqCst);
                (
                    false,
                    Some(format!(
                        "Security policy denied {} on '{}' ({})",
                        eff.op_type, eff.target, reason
                    )),
                    None,
                    eff_target,
                )
            }
            SecurityDecision::RequireApproval => {
                self.pending_count.fetch_add(1, Ordering::SeqCst);

                // Try to use interactive approval manager if available (mirrors Go behavior)
                let mgr_opt = self.approval_manager.read().clone();
                if let Some(mgr) = mgr_opt
                    && mgr.is_running()
                {
                    // Call the approval manager synchronously — 带来源上下文时
                    // 走 ctx 方法（通道卡片路由），否则走旧方法（现状不变）。
                    let verdict_res = match ctx {
                        Some(c) => mgr.request_approval_sync_ctx(
                            &req.id,
                            &eff.op_type.to_string(),
                            &eff.target,
                            &eff.danger_level.to_string(),
                            &reason,
                            self.config.approval_timeout_secs,
                            c,
                        ),
                        None => mgr.request_approval_sync(
                            &req.id,
                            &eff.op_type.to_string(),
                            &eff.target,
                            &eff.danger_level.to_string(),
                            &reason,
                            self.config.approval_timeout_secs,
                        ),
                    };
                    match verdict_res {
                        Ok(v) if v.approved => {
                            // User approved the operation
                            self.pending_count.fetch_sub(1, Ordering::SeqCst);
                            self.approved_count.fetch_add(1, Ordering::SeqCst);
                            // BUG-20261221-021：人工批准终态落审计链（guardian
                            // 故障审批/策略升格两臂 A- 口径同族）。
                            self.log_audit_event(&AuditEvent {
                                event_id: uuid::Uuid::new_v4().to_string(),
                                request: eff.clone(),
                                decision: "approved".to_string(),
                                reason: "user approved via approval card".to_string(),
                                timestamp: chrono::Local::now().to_rfc3339(),
                                policy_rule: "manual_approval".to_string(),
                            });
                            return (true, None, Some(req.id.clone()), None);
                        }
                        Ok(v) => {
                            // User explicitly denied or timed out.: 用户备注
                            // 拼进拒绝消息回灌（模型知道为什么被拒）。
                            self.pending_count.fetch_sub(1, Ordering::SeqCst);
                            self.denied_count.fetch_add(1, Ordering::SeqCst);
                            let note = v.note.as_deref().map(str::trim).filter(|n| !n.is_empty());
                            // BUG-20261221-022：裁决来源分流。系统裁决（超时/
                            // 并发/estop·orphan 清理/fail-closed）的归因不再
                            // 套「user rejected」前缀——防篡改链与回灌消息
                            // 如实呈现「谁拒绝」（BUG-20261210-004「不伪造
                            // user rejected」、web 清理臂「系统已终止」语义
                            // 在链上与回灌两侧同时成立）。
                            let (msg, deny_why) = if v.system {
                                let why = note
                                    .map(|n| format!("approval denied by system: {n}"))
                                    .unwrap_or_else(|| "approval denied by system".to_string());
                                let m = format!(
                                    "Operation auto-denied for {} on '{}' ({}): {}",
                                    eff.op_type,
                                    eff.target,
                                    reason,
                                    note.unwrap_or("system decision"),
                                );
                                (m, why)
                            } else {
                                let base = format!(
                                    "User rejected {} on '{}' ({})",
                                    eff.op_type, eff.target, reason
                                );
                                let m = match note {
                                    Some(n) => format!("{}: {}", base, n),
                                    _ => base,
                                };
                                let why = match note {
                                    Some(n) => format!("user rejected: {n}"),
                                    _ => "user rejected or approval timeout".to_string(),
                                };
                                (m, why)
                            };
                            self.log_audit_event(&AuditEvent {
                                event_id: uuid::Uuid::new_v4().to_string(),
                                request: eff.clone(),
                                decision: "denied".to_string(),
                                reason: deny_why,
                                timestamp: chrono::Local::now().to_rfc3339(),
                                policy_rule: "manual_approval".to_string(),
                            });
                            return (false, Some(msg), None, eff_target);
                        }
                        Err(_) => {
                            // Dialog failed, fall through to pending request storage
                        }
                    }
                }

                // No approval manager available or dialog failed, store as pending request
                let mut active = self.active_requests.write();
                active.insert(req.id.clone(), eff.clone());
                (
                    false,
                    Some(format!(
                        "approval required: {} (request ID: {})",
                        reason, req.id
                    )),
                    None,
                    eff_target,
                )
            }
        }
    }

    /// Approve a pending operation request.
    ///
    /// Removes the request from the pending list, increments the approved counter,
    /// and records the approver information.
    pub fn approve_request(&self, request_id: &str, approver: &str) -> Result<(), String> {
        let mut active = self.active_requests.write();
        match active.get_mut(request_id) {
            Some(req) => {
                req.approver = Some(approver.to_string());
                req.approved_at = Some(chrono::Local::now());
                let _reason = format!("Approved by {}", approver);
                tracing::info!(
                    request_id = request_id,
                    approver = approver,
                    operation = %req.op_type,
                    target = %req.target,
                    "[Security] Operation approved"
                );
                active.remove(request_id);
                self.pending_count.fetch_sub(1, Ordering::SeqCst);
                self.approved_count.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            None => Err(format!("request not found: {}", request_id)),
        }
    }

    /// Deny a pending operation request.
    ///
    /// Removes the request from the pending list, increments the denied counter,
    /// and records the reason.
    pub fn deny_request(
        &self,
        request_id: &str,
        approver: &str,
        reason: &str,
    ) -> Result<(), String> {
        let mut active = self.active_requests.write();
        match active.get_mut(request_id) {
            Some(req) => {
                req.denied_reason = Some(reason.to_string());
                let _deny_reason = format!("Denied by {}: {}", approver, reason);
                tracing::info!(
                    request_id = request_id,
                    approver = approver,
                    reason = reason,
                    operation = %req.op_type,
                    "[Security] Operation denied"
                );
                active.remove(request_id);
                self.pending_count.fetch_sub(1, Ordering::SeqCst);
                self.denied_count.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
            None => Err(format!("request not found: {}", request_id)),
        }
    }

    /// Get pending request count.
    pub fn pending_count(&self) -> usize {
        self.active_requests.read().len()
    }

    /// Get all pending approval requests.
    ///
    /// 契约（BUG-20261125-078 回归锁
    /// `test_get_security_summary_pending_sorted_by_id` 依此立）：返回值按
    /// 请求 id 升序确定性排序——`active_requests` 是 HashMap，无序迭代令
    /// 审批卡列表顺序随进程重启洗牌；排序在源头做，全部调用方
    /// （middleware summary / 审批 UI）同享同一确定性顺序。
    pub fn get_pending_requests(&self) -> Vec<OperationRequest> {
        let mut reqs: Vec<OperationRequest> =
            self.active_requests.read().values().cloned().collect();
        reqs.sort_by(|a, b| a.id.cmp(&b.id));
        reqs
    }

    /// Get statistics as a HashMap of string keys to i64 values.
    pub fn statistics(&self) -> HashMap<String, i64> {
        let mut stats = HashMap::new();
        stats.insert(
            "total_events".to_string(),
            self.total_events.load(Ordering::SeqCst),
        );
        stats.insert(
            "allowed".to_string(),
            self.allowed_count.load(Ordering::SeqCst),
        );
        stats.insert(
            "denied".to_string(),
            self.denied_count.load(Ordering::SeqCst),
        );
        stats.insert(
            "approved".to_string(),
            self.approved_count.load(Ordering::SeqCst),
        );
        stats.insert(
            "pending".to_string(),
            self.pending_count.load(Ordering::SeqCst),
        );
        stats
    }

    /// Get full statistics as a HashMap of string keys to various types.
    ///
    /// Equivalent to Go's `GetStatistics()`. Returns richer data including
    /// active request count, enabled status, and rule type count.
    pub fn get_statistics(&self) -> HashMap<String, serde_json::Value> {
        let mut stats = HashMap::new();
        stats.insert(
            "total_events".to_string(),
            serde_json::json!(self.total_events.load(Ordering::SeqCst)),
        );
        stats.insert(
            "allowed".to_string(),
            serde_json::json!(self.allowed_count.load(Ordering::SeqCst)),
        );
        stats.insert(
            "denied".to_string(),
            serde_json::json!(self.denied_count.load(Ordering::SeqCst)),
        );
        stats.insert(
            "approved".to_string(),
            serde_json::json!(self.approved_count.load(Ordering::SeqCst)),
        );
        stats.insert(
            "pending".to_string(),
            serde_json::json!(self.pending_count.load(Ordering::SeqCst)),
        );
        stats.insert(
            "active_requests".to_string(),
            serde_json::json!(self.active_requests.read().len()),
        );
        stats.insert("enabled".to_string(), serde_json::json!(self.is_enabled()));
        stats.insert(
            "rule_types".to_string(),
            serde_json::json!(self.rules.read().len()),
        );
        stats
    }

    /// Export the audit log to a file.
    ///
    /// In the Go implementation, this copies the persistent audit log file to
    /// the specified path. Here, we create a summary export with the statistics.
    pub fn export_audit_log(&self, file_path: &str) -> Result<(), String> {
        let path = Path::new(file_path);

        // Create parent directory if needed
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create directory: {}", e))?;
        }

        // Write statistics as JSON
        let stats = self.get_statistics();
        let content = serde_json::to_string_pretty(&stats).unwrap_or_else(|_| "{}".to_string());

        std::fs::write(path, content)
            .map_err(|e| format!("failed to write audit log export: {}", e))?;

        Ok(())
    }

    /// Validate that a path is within the workspace and safe.
    ///
    /// Equivalent to Go's `ValidatePath()`. Checks:
    /// 1. Path resolves to an absolute path
    /// 2. Path is within workspace (if workspace is specified)
    /// 3. Path does not access dangerous system paths
    pub fn validate_path(
        path: &str,
        workspace: &str,
        _operation: OperationType,
    ) -> Result<String, String> {
        validate_path_internal(path, workspace)
    }

    /// Check if a command is safe to execute.
    ///
    /// Equivalent to Go's `IsSafeCommand()`. Checks against a set of
    /// dangerous command patterns.
    pub fn is_safe_command(command: &str) -> (bool, String) {
        is_safe_command_internal(command)
    }

    /// Close the auditor and release resources.
    pub fn close(&self) -> Result<(), String> {
        // Clear active requests
        self.active_requests.write().clear();
        Ok(())
    }

    /// Query the audit log with a filter.
    ///
    /// Equivalent to Go's `SecurityAuditor.GetAuditLog()`.
    /// Events are persisted to file rather than held in memory, so this
    /// delegates to the free function `get_audit_log`.
    pub fn get_audit_log(&self, filter: AuditFilter) -> Vec<AuditEvent> {
        get_audit_log(self, &filter)
    }

    /// Get a reference to the auditor configuration.
    pub fn config(&self) -> &AuditorConfig {
        &self.config
    }

    /// Append an audit event to the persistent JSONL log file.
    ///
    /// If `audit_log_file_enabled` is true and `audit_log_dir` is set,
    /// the event is serialized as JSON and appended as a new line to
    /// `{audit_log_dir}/audit.jsonl`.
    ///
    /// Additionally, if `log_file_path` is configured via `set_log_file()`,
    /// the event is appended to that file as well (mirrors Go's date-based
    /// log file behavior).
    pub fn log_audit_event(&self, event: &AuditEvent) {
        // Write to the configured JSONL audit log directory
        // 目录解析:运行时接线(set_audit_jsonl_log)优先;未接线回落
        // `config` 既有字段(生产默认 false/None = 不写,行为不变)。
        let jsonl_dir: Option<String> = match self.audit_jsonl.read().clone() {
            Some((true, dir)) if !dir.is_empty() => Some(dir),
            Some((true, _)) => None,
            Some((false, _)) => None,
            None => {
                // 回落 config 既有语义(生产默认 false/None = 不写);
                // 空串 dir 沿用原 `!log_dir.is_empty()` 守卫,不得穿透成
                // CWD 相对路径落盘。
                if self.config.audit_log_file_enabled {
                    self.config.audit_log_dir.clone().filter(|d| !d.is_empty())
                } else {
                    None
                }
            }
        };
        if let Some(log_dir) = jsonl_dir {
            let log_path = Path::new(&log_dir).join("audit.jsonl");

            // Create directory if it doesn't exist
            if let Some(parent) = log_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }

            match serde_json::to_string(event) {
                Ok(line) => {
                    use std::io::Write;
                    // Open in append mode, create if not exists
                    match std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&log_path)
                    {
                        Ok(mut file) => {
                            // 整行（含换行）单次 write_all
                            // 行原子性——`writeln!` 是正文与 "\n" 两次 write，
                            // append 模式下每片段独立定位 EOF，多线程安全判定
                            // 并发落审计时可把别的行插进本行中间粘成一行，读
                            // 端 parse 失败 trace 级静默跳过 = 审计事件丢失
                            // （人工放行 CRITICAL 的 approved 事件恰在此链）。
                            // 与 chat_log 同族同修法。
                            let mut buf = line;
                            buf.push('\n');
                            if let Err(e) = file.write_all(buf.as_bytes()) {
                                tracing::warn!(path = %log_path.display(), error = %e, "[Security] Failed to write audit event");
                            }
                        }
                        Err(e) => {
                            tracing::warn!(path = %log_path.display(), error = %e, "[Security] Failed to open audit log for writing");
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "[Security] Failed to serialize audit event");
                }
            }
        }

        // Write to the explicit log_file_path if configured (mirrors Go's date-based log file)
        let log_path_opt = self.log_file_path.read().clone();
        if let Some(ref log_path) = log_path_opt {
            // Create parent directory if needed
            if let Some(parent) = log_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }

            match serde_json::to_string(event) {
                Ok(line) => {
                    use std::io::Write;
                    match std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(log_path)
                    {
                        Ok(mut file) => {
                            // 同上——log_file_path 通道同款
                            // 行原子性（并发审计事件不得粘行）。
                            let mut buf = line;
                            buf.push('\n');
                            if let Err(e) = file.write_all(buf.as_bytes()) {
                                tracing::warn!(path = %log_path.display(), error = %e, "[Security] Failed to write audit event to log file");
                            }
                        }
                        Err(e) => {
                            tracing::warn!(path = %log_path.display(), error = %e, "[Security] Failed to open log file for writing");
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "[Security] Failed to serialize audit event for log file");
                }
            }
        }
    }

    fn evaluate_request(&self, req: &OperationRequest) -> (SecurityDecision, String, String) {
        let inner = self.evaluate_request_inner(req);
        // pre-exec 误报出路：扫描命中 → 强制人工审批，
        // 非纯硬拦。硬拒（deny 规则 / 自毁硬拦 / editor 短路 deny）保持
        // 硬拒——升级只覆盖「本会放行」的判定（Allowed / 既有 Require-
        // Approval），理由换成扫描命中详情（更具体的理由优先展示）。
        if inner.0 != SecurityDecision::Denied
            && let Some(reason) = req
                .force_approval
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return (
                SecurityDecision::RequireApproval,
                reason.to_string(),
                // 中性通道名（2026-11-20）：force_approval 旗标现有多来源
                //（preexec 脚本扫描 / 敏感读名单 / connector override），
                // 具体来源在 reason 文本内（"pre-exec script scan: ..." /
                // "sensitive read: ..."）。
                "force_approval".to_string(),
            );
        }
        inner
    }

    fn evaluate_request_inner(&self, req: &OperationRequest) -> (SecurityDecision, String, String) {
        let rules = self.rules.read();
        let op_rules = match rules.get(&req.op_type) {
            Some(r) if !r.is_empty() => Some(r),
            _ => None,
        };

        // （横扫存量加固）：评估顺序改为
        // **deny-first 三遍扫**（deny → ask → allow）——旧的
        // first-match-wins 下模板的 allow 规则（`python *`/`git *`…）排在
        // deny 之前，命中 allow 即放行，deny 永远没机会看。
        //
        // CMD-04/05：命令类操作匹配前对 target 做归一化（剥引号/合并空白/
        // 统一小写）——`rm "-rf"`、`rm --Recursive` 曾借 shell 剥引号与
        // 大小写差异同时绕过 Guard 与 ABAC。pattern 也按小写比较（模板
        // pattern 书写大小写不再敏感，`Remove-Item*` 可命中
        // `remove-item...`）。审计日志保留原文。
        let is_command_op = matches!(
            req.op_type,
            OperationType::ProcessExec
                | OperationType::ProcessSpawn
                | OperationType::ProcessKill
                | OperationType::ProcessSuspend
        );
        let match_target = if is_command_op {
            matcher::normalize_exec_command(&req.target)
        } else {
            req.target.clone()
        };

        // 自杀形态硬拦（用户裁决，先于一切规则遍——不进
        // exec_unknown_policy 开关）：递归删除类命令瞄准保护路径
        // （workspace root / home / `~` / 根）即拒。
        if matches!(
            req.op_type,
            OperationType::ProcessExec | OperationType::ProcessSpawn
        ) {
            let protected = self.protected_paths.read();
            let exempt = self.self_destruct_exempt.read();
            if !protected.is_empty()
                && let Some(reason) = detect_self_destruct(&match_target, &protected, &exempt)
            {
                return (
                    SecurityDecision::Denied,
                    reason,
                    "self_destruct".to_string(),
                );
            }
        }

        // Full Access 编辑器放行（用户裁决）：自毁硬拦
        // **之后**、规则遍之前短路——开关开启时 deny/ask 规则、解释器内层
        // 扫描、exec_unknown_policy、default_action 全部被绕过（「全放行」
        // 字面义）；写删族项目外且开关二未开时返回 None 回落原判定（外部
        // 写删保留治理）。审计零新增：正常返回三元组由外层统一落盘，
        // policy_rule=`editor_access:*` 可过滤追溯。窄窗口读 + clone，
        // 持锁不跨 evaluate（其内部另有 RwLock）。
        if let Some(editor) = self.editor_access.read().clone()
            && let Some((decision, reason, policy)) = editor.evaluate(req.op_type, &req.target)
        {
            return (decision, reason, policy);
        }

        // exec 规则段准备（透明/原样双形态 + 不透明位）：三遍扫、
        // 不透明闸共用一次产物（仅命令行/进程 op 计算）。
        let exec_segs = matches!(
            req.op_type,
            OperationType::ProcessExec
                | OperationType::ProcessSpawn
                | OperationType::ProcessKill
                | OperationType::ProcessSuspend
        )
        .then(|| matcher::exec_rule_prepare(&req.target));
        let rule_matches = |bucket: &str, rule: &SecurityRule| -> bool {
            match req.op_type {
                OperationType::FileRead
                | OperationType::FileWrite
                | OperationType::FileDelete
                | OperationType::DirRead
                | OperationType::DirCreate
                | OperationType::DirDelete
                | OperationType::RegistryRead
                | OperationType::RegistryWrite
                | OperationType::RegistryDelete => {
                    matcher::match_path_rule(&rule.pattern, &req.target)
                }
                OperationType::ProcessExec
                | OperationType::ProcessSpawn
                | OperationType::ProcessKill
                | OperationType::ProcessSuspend => {
                    // CMD-12：deny/ask 匹配按顶层段任一命中即拦
                    // ——整串锚定打不中非首段（`echo hi && rm -rf y` 曾逃过
                    // `rm -rf *`）。段在原文上切（引号感知，引号内的 `&&`
                    // 不切；引号不平衡退 quote-blind 盲切——单段 fallback 是
                    // fail-open，一个撇号就能整体击穿），逐段归一化 + 剥
                    // 透明前缀（env 赋值 + 透传包装器，与归约端同一判定
                    // 核心）后匹配。
                    // 两端不对称（复检批补齐）：**allow 桶 = 全部段命中才放**
                    // ——任一段命中会把 `echo hi && cargo publish` 被 `cargo *`
                    // allow 规则整体放行（default deny 配置下的镜像洞）；空段
                    // 显式不命中（空命令不得自动放行）。
                    // deny/ask 另并整串锚定兜底（= 旧行为，恒不放宽）：跨段
                    // 通配（`*a*b*`）与空命令的 `*` 规则靠它维持旧拦截面。
                    // 段准备与桶匹配在 [`matcher::exec_rule_prepare`] /
                    // [`matcher::exec_rule_bucket_match`]（闭环批上移的单一
                    // 真相源，`security.rs` CLI 预览同源消费；pattern 归一化
                    // 在桶匹配内部—— 后两侧同管道）。段匹配是透明/原样
                    // 双形态：内层命令与裸形态同判，显式包装头规则照常生效。
                    exec_segs.as_ref().is_some_and(|segs| {
                        matcher::exec_rule_bucket_match(bucket, &rule.pattern, &match_target, segs)
                    })
                }
                OperationType::NetworkDownload
                | OperationType::NetworkUpload
                | OperationType::NetworkRequest => {
                    // BUG-20261116-037：target 是完整 URL（extract_target web
                    // 族取 `url` 实参），域名词法对整串 URL 锚定恒败——出厂
                    // 默认 `*.github.com` allow 规则是死规则、deny fail-open。
                    // match_network_rule 先按 URL host 归位匹配（域名词法
                    // 语义不变），整串兜底保 `**`-style URL 规则向后兼容。
                    // `security rules test` 预览臂同源消费。
                    matcher::match_network_rule(&rule.pattern, &req.target)
                }
                _ => rule.pattern == "*" || matcher::match_path_rule(&rule.pattern, &req.target),
            }
        };
        // （实例级权限）资源闸：规则带 resource 约束时，请求须携带
        // 匹配的资源身份才命中（身份缺席 = 不命中——实例规则不打身份
        // 不明的请求，`*` 通配也不豁免：身份缺席时「任意实例」无从谈起；
        // 无约束规则维持旧行为字节不变）。三遍扫与解释器内层载荷扫描
        // 共用同一闸（[`rule_resource_applies`]）：实例约束是**整条规则
        // 的适用域**，不是 target 匹配的附加条件——资源不适用时内层
        // 载荷同样不该看见这条规则（否则实例 allow 规则会拦住别的实例
        // 的载荷语义）。

        // 三遍扫的 deny/ask 两遍先行；allow 遍刻意延后到解释器拆段扫描
        // 之后——外层 `python *` allow 若先命中就直接放行，内层载荷扫描
        // 永远到不了（`python -c "os.system('rm -rf...')"` 被包装放行）。
        for want in ["deny", "ask"] {
            if let Some(op_rules) = op_rules {
                for (i, rule) in op_rules.iter().enumerate() {
                    if rule_action_bucket(&rule.action) != want {
                        continue;
                    }
                    if rule_resource_applies(rule, req) && rule_matches(want, rule) {
                        let reason = if rule.resource.is_empty() {
                            format!("rule matched: pattern={}", rule.pattern)
                        } else {
                            format!(
                                "rule matched: pattern={} resource={}",
                                rule.pattern, rule.resource
                            )
                        };
                        return (
                            normalize_decision(&rule.action),
                            reason,
                            format!("rule[{}]", i),
                        );
                    }
                }
            }
        }

        // 解释器包装拆段——外层 allow（`python *`、
        // `powershell *`…）不得屏蔽内层载荷（`-c`/`-e` 后的代码）的视线：
        // 载荷独立过一遍 deny/ask 规则 + 危险结构词表
        // （[`interpreter_payload_hit`]，与审批记忆臂的载荷二次校验同一
        // 判定函数）。内层良性载荷自然落到下面的 allow 遍，与「内层
        // allow」同义不损失语义。仅 ProcessExec（spawn 的 target 是可执行
        // 体不是命令行）。
        if req.op_type == OperationType::ProcessExec {
            let payloads = matcher::extract_interpreter_payloads(&match_target);
            if let Some(hit) = interpreter_payload_hit(op_rules.map(Vec::as_slice), req, &payloads)
            {
                return hit;
            }
        }

        // 透传包装不透明闸（复核批，2026-12-18）：段头是透传包装器
        // （env/nice/nohup/time/command/exec/call）但选项不可解析
        // （`env -S`、未建模选项）——内层命令对静态规则不可见：deny/ask
        // 规则打不中内层、危险 flag/env 扫描看不见、allow 规则与
        // `exec_unknown_policy=allow` 都会静默放行。一律人工确认。位置
        // 在 deny/ask 两遍与解释器载荷扫描**之后**（显式 deny/ask 规则
        // 与危险载荷结构照常优先生效，reason 保持可检索）、allow 遍
        // **之前**。审批记忆臂与读侧 `approval_rules::matches_rule` 同判
        // （不透明 = 任何记忆规则不命中）。覆盖两个命令行 op（exec/
        // spawn；kill/suspend 的 target 是 PID 不经此闸）。
        if matches!(
            req.op_type,
            OperationType::ProcessExec | OperationType::ProcessSpawn
        ) && exec_segs.as_ref().is_some_and(|segs| segs.has_opaque)
        {
            return (
                SecurityDecision::RequireApproval,
                "opaque wrapper (透传包装器选项不可解析，内层命令静态不可见，需要人工确认)"
                    .to_string(),
                "opaque_wrapper".to_string(),
            );
        }

        // allow 遍（延后，见上）。
        if let Some(op_rules) = op_rules {
            for (i, rule) in op_rules.iter().enumerate() {
                if rule_action_bucket(&rule.action) != "allow" {
                    continue;
                }
                if rule_resource_applies(rule, req) && rule_matches("allow", rule) {
                    // 敏感 flag 放行臂二次校验：规则表 allow 的
                    // pattern 归约（`git push *`）不区分破坏性 flag，
                    // 命中 = 不放行，降级弹卡 + reason 带 flag_hit 供
                    // 审计链检索。仅命令行 op（kill/suspend 的 target
                    // 是 PID 非命令行）。扫描吃原始 target、自带切段与
                    // 透明前缀剥除（复合命令任一段、git 命令词任意位置
                    // ——口径见 `matcher::scan_dangerous_flags`）。
                    if matches!(
                        req.op_type,
                        OperationType::ProcessExec | OperationType::ProcessSpawn
                    ) {
                        let flags = matcher::scan_dangerous_flags(&req.target);
                        if !flags.is_empty() {
                            return (
                                SecurityDecision::RequireApproval,
                                format!(
                                    "sensitive flag_hit={} behind allow rule `{}` (需要重新确认)",
                                    flags.join(","),
                                    rule.pattern
                                ),
                                "sensitive_flag".to_string(),
                            );
                        }
                        // A2（2026-12-18）env 赋值放行臂二次校验（与
                        // sensitive flag / 命令替换臂同构）：allow 规则
                        // 归约匹配剥透明前缀后的字面文本，env KEY 的
                        // 执行面注入（GIT_PAGER/LD_PRELOAD 族）对静态
                        // 模式不可见——命中即不放行，降级弹卡。**无
                        // pattern 豁免臂**：显式写了危险键的 allow 规则
                        // （原样形态臂可命中 `NODE_OPTIONS=… node *`）
                        // 同样降级弹卡——危险键没有「写进规则就免卡」
                        // 的通道（flag/subst 臂的豁免是 flag/替换体可留存
                        // 在 pattern 里，与此不同）；要免卡走会话级
                        // 放行/免打扰这类显式无人值守意志。
                        let env_keys = matcher::scan_dangerous_env_assignments(&req.target);
                        if !env_keys.is_empty() {
                            return (
                                SecurityDecision::RequireApproval,
                                format!(
                                    "sensitive env_hit={} behind allow rule `{}` (env 赋值注入执行面，需要重新确认)",
                                    env_keys.join(","),
                                    rule.pattern
                                ),
                                "sensitive_env".to_string(),
                            );
                        }
                        // P1-4 命令替换/动态展开放行臂二次校验（与
                        // sensitive flag 同构）：allow 规则匹配的是
                        // 展开前的字面文本，`$(…)`/反引号/`${}`/`$'`/
                        // 特殊参数/顺序赋值（BUG-20261223-036 扩展词表，
                        // 见 `matcher::has_dynamic_expansion`）体的实际
                        // 执行内容对静态模式不可见（`echo $(echo
                        // Y2F0|base64 -d)` 归一化后不含 `cat`）——命中即
                        // 不放行，降级弹卡。规则 pattern 本身含 sigil =
                        // 用户显式放行动态构造，豁免（
                        // `matcher::pattern_has_dynamic_sigil`，BUG-
                        // 20261118-094 同款逻辑）。
                        if matcher::has_dynamic_expansion(&req.target)
                            && !matcher::pattern_has_dynamic_sigil(&rule.pattern)
                        {
                            tracing::info!(
                                "[CmdSubst] allow rule degraded to approval: pattern `{}` target `{}`",
                                rule.pattern,
                                req.target
                            );
                            return (
                                SecurityDecision::RequireApproval,
                                format!(
                                    "command substitution/expansion behind allow rule `{}` (动态构造命令静态不可解析，需要人工确认)",
                                    rule.pattern
                                ),
                                "command_substitution".to_string(),
                            );
                        }
                        // A5（2027-01-01）未引号变量展开放行臂二次校验
                        // （与上方 subst 臂并行同构）：裸 `$名字` / cmd
                        // `%VAR%` 在变量**已设**时未引号展开注入旗标/参数
                        // （`git push $X` 在 `$X=--force` 下实际执行
                        // force push），静态规则与 flag 校验看见的都是
                        // 展开前字面文本。引号感知与消费面见
                        // `matcher::has_unquoted_var_expansion`；pattern
                        // 含变量形态 = 显式意志豁免（
                        // `matcher::pattern_has_unquoted_var`）。
                        if matcher::has_unquoted_var_expansion(&req.target)
                            && !matcher::pattern_has_unquoted_var(&rule.pattern)
                        {
                            tracing::info!(
                                "[VarExpand] allow rule degraded to approval: pattern `{}` target `{}`",
                                rule.pattern,
                                req.target
                            );
                            return (
                                SecurityDecision::RequireApproval,
                                format!(
                                    "unquoted variable expansion behind allow rule `{}` (变量展开后实际参数静态不可判，需要人工确认)",
                                    rule.pattern
                                ),
                                "unquoted_var_expansion".to_string(),
                            );
                        }
                    }
                    return (
                        normalize_decision(&rule.action),
                        if rule.resource.is_empty() {
                            format!("rule matched: pattern={}", rule.pattern)
                        } else {
                            format!(
                                "rule matched: pattern={} resource={}",
                                rule.pattern, rule.resource
                            )
                        },
                        format!("rule[{}]", i),
                    );
                }
            }
        }

        // 无规则放行出口的二次校验（复核批，2026-12-18）：allow 臂的
        // flag/env 二次校验此前只在「规则命中」路径上——而 allow 桶要求
        // **全部顶层段**命中，拼一个无规则覆盖的段就落本出口
        // （`git stash drop && echo ok`、`cd x && git stash drop`）；
        // 非透传包装头（`sudo git push --force`/`xargs …`/
        // `find -exec …`/`start …`/`ssh …`——`wsl` 已 B48 批次透传化，
        // 直形态归约后走规则臂）、解释器载荷
        // （`bash -c "git push --force"`）、子 shell（`(git push
        // --force)`）、不透明包装器（`time -c git push --force`）同样
        // 落这里，`exec_unknown_policy=allow` 下全部静默放行（出厂
        // 姿态探针坐实）。校验面与动机详见
        // `matcher::no_rule_allow_exit_hit`（`security rules test` 预览
        // 同源消费）。kill/suspend 的 target 是 PID，不经此闸。
        let exit_guard = |via: &str| -> Option<(SecurityDecision, String, String)> {
            if !matches!(
                req.op_type,
                OperationType::ProcessExec | OperationType::ProcessSpawn
            ) {
                return None;
            }
            matcher::no_rule_allow_exit_hit(&req.target, via).map(|(policy, reason)| {
                (
                    SecurityDecision::RequireApproval,
                    reason,
                    policy.to_string(),
                )
            })
        };

        // exec/spawn 未知命令（无规则命中）姿态。空串 = 未配置 →
        // 落 default_action（旧行为；老配置文件缺键不得悄悄变语义）。
        if matches!(
            req.op_type,
            OperationType::ProcessExec | OperationType::ProcessSpawn
        ) {
            let policy = self.exec_unknown_policy.read().clone();
            match policy.as_str() {
                "ask" => {
                    return (
                        SecurityDecision::RequireApproval,
                        "unknown command (no rule matched), exec_unknown_policy=ask".to_string(),
                        "exec_unknown_policy".to_string(),
                    );
                }
                "deny" => {
                    return (
                        SecurityDecision::Denied,
                        "unknown command (no rule matched), exec_unknown_policy=deny".to_string(),
                        "exec_unknown_policy".to_string(),
                    );
                }
                "allow" => {
                    if let Some(hit) = exit_guard("exec_unknown_policy=allow") {
                        return hit;
                    }
                    return (
                        SecurityDecision::Allowed,
                        "unknown command (no rule matched), exec_unknown_policy=allow".to_string(),
                        "exec_unknown_policy".to_string(),
                    );
                }
                _ => {}
            }
        }

        let decision = {
            let action = self.default_action.read();
            normalize_decision(&action)
        };
        if decision == SecurityDecision::Allowed
            && let Some(hit) = exit_guard("default_action=allow")
        {
            return hit;
        }
        (
            decision,
            "no rules matched, using default action".to_string(),
            "default".to_string(),
        )
    }
}

/// 规则 action → 三遍扫桶名（`deny`/`ask`/`allow`）。未知 action 语义 =
/// [`normalize_decision`] 的 Denied 兜底 → 归入 deny 桶。
fn rule_action_bucket(action: &str) -> &'static str {
    match action {
        "deny" | "denied" => "deny",
        "ask" | "require_approval" | "approval" | "pending" => "ask",
        "allow" | "allowed" => "allow",
        _ => "deny",
    }
}

/// （实例级权限）资源闸：规则带 resource 约束时，请求须携带匹配的资源
/// 身份才命中（身份缺席 = 不命中——实例规则不打身份不明的请求，`*`
/// 通配也不豁免：身份缺席时「任意实例」无从谈起；无约束规则维持旧行为）。
/// 三遍扫与解释器内层载荷扫描共用。
fn rule_resource_applies(rule: &SecurityRule, req: &OperationRequest) -> bool {
    rule.resource.is_empty()
        || (!req.resource.is_empty() && matcher::match_resource_rule(&rule.resource, &req.resource))
}

/// 批内待审批路径（BUG-20261220-011）：一次调用携带多条路径时，逐条
/// 评估得出 RequireApproval 的那几条（含主 target）。
struct BatchAsk {
    target: String,
    /// 该路径自己的判定理由（命中的规则等）。
    reason: String,
    /// 该路径自己的策略通道名。
    policy: String,
}

/// 批形态的审批理由文案：按理由分组标注路径，保持首次出现顺序——
/// `rule matched: pattern=x/** [path=a; path=b]; …`。
fn batch_ask_reason(askers: &[BatchAsk]) -> String {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for ask in askers {
        match groups.iter_mut().find(|(reason, _)| *reason == ask.reason) {
            Some((_, paths)) => paths.push(ask.target.as_str()),
            None => groups.push((ask.reason.as_str(), vec![ask.target.as_str()])),
        }
    }
    groups
        .into_iter()
        .map(|(reason, paths)| {
            let listed = paths
                .iter()
                .map(|p| format!("path={p}"))
                .collect::<Vec<_>>()
                .join("; ");
            format!("{reason} [{listed}]")
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// 批形态的审批理由是否需要逐条标注路径：批内有免审批的路径（只有部分
/// 路径要审批），或各待审批路径的理由不一致（一条文案说不清谁因何
/// 要审批）。全部路径同一理由 = 整批同一判定，保留原判定文案。
fn batch_needs_path_labels(askers: &[BatchAsk], path_count: usize) -> bool {
    askers.len() < path_count
        || askers
            .first()
            .is_some_and(|first| askers.iter().any(|a| a.reason != first.reason))
}

/// 解释器载荷 × deny/ask 规则判定（载荷是代码片段，glob_contains 子串
/// 语义——整串锚定打不中 `os.system('rm -rf /data')` 里的 `rm -r`）+
/// [`INTERPRETER_DANGEROUS_STRUCTURES`] 词表。逐载荷：先 deny 桶再 ask
/// 桶，再危险结构；命中即返回 `(decision, reason, policy)`；全部不命中
/// 返回 `None`。
///
/// 消费方两处共用（单一真相源——两处判定分叉 = 又一条放行通道）：
/// `evaluate_request_inner` 的载荷扫描（决定判定本身）与审批记忆臂的
/// 载荷二次校验（决定 RequireApproval 是否可被包装器级记忆规则自动
/// 放行）。
fn interpreter_payload_hit(
    op_rules: Option<&[SecurityRule]>,
    req: &OperationRequest,
    payloads: &[String],
) -> Option<(SecurityDecision, String, String)> {
    for payload in payloads {
        if let Some(op_rules) = op_rules {
            let mut inner_hit: Option<(SecurityDecision, String, String)> = None;
            for want in ["deny", "ask"] {
                for (i, rule) in op_rules.iter().enumerate() {
                    if rule_action_bucket(&rule.action) != want {
                        continue;
                    }
                    if rule_resource_applies(rule, req)
                        && matcher::glob_contains(
                            // BUG-20261231-022：pattern 侧与外层桶匹配
                            // （exec_rule_bucket_match）同管道归一化——只
                            // lowercase 不剥引号/不并空白，手写 shell 拟形
                            // deny 规则在内层网依旧是静默死规则 fail-open。
                            &matcher::normalize_exec_command(&rule.pattern),
                            payload,
                        )
                    {
                        inner_hit = Some((
                            normalize_decision(&rule.action),
                            format!(
                                "interpreter payload matched rule: pattern={} (inner of wrapper)",
                                rule.pattern
                            ),
                            format!("rule[{}]:interpreter_inner", i),
                        ));
                        break;
                    }
                }
                if inner_hit.is_some() {
                    break;
                }
            }
            if let Some(hit) = inner_hit {
                return Some(hit);
            }
        }
        for structure in INTERPRETER_DANGEROUS_STRUCTURES {
            if payload.contains(structure) {
                return Some((
                    SecurityDecision::RequireApproval,
                    format!(
                        "interpreter payload contains dangerous structure `{}` (需要人工确认)",
                        structure
                    ),
                    "interpreter_structure".to_string(),
                ));
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Internal helper functions
// ---------------------------------------------------------------------------

/// 自杀形态检测（exec/spawn 专用，用户裁决硬拦）：破坏性删除
/// 动词 + 递归旗标 + 删除目标命中保护路径（workspace root / home / `~` /
/// 根 / `.` / `..` / `*` / `.git`）。判定窗口从动词起到下一个命令边界
/// （`&&` `;` `||` `|` `&`）——`cd <workspace> && rm -rf build` 不误伤
/// （窗口内无保护路径），`cd <workspace> && rm -rf.` 拦截。
/// A- 豁免（用户裁决方案 1）：`exempt` 非空时，目标为豁免
/// 路径（workspace root）**严格后代**的绝对路径不再触发「后代臂」——
/// workspace 是 agent 法定作业区，删除其中内容（node_modules/build 产物）
/// 属日常工作，交正常治理（ABAC/exec_unknown_policy/审批）；删除豁免路径
/// 本体、其祖先（含 home 非工作区部分）、根/~ 等臂不受影响，照旧硬拦。
/// 诚实边界：单文件 rm（无递归旗标）不拦——那是 ABAC 模板/exec_unknown_policy
/// 的治理面；相对路径多级目标（`rm -rf src/.git`）不在保护判定内；
/// `cd <ws> && rm -rf node_modules` 两段式相对路径形态本就在窗口外（非
/// 本豁免引入，字符串级检测的既有边界）。
/// BUG-20261212-077 收窄的边界：`/*` 根 glob 与命令替换包装的破坏动词
/// （`$(echo rm)`）此前双双失明——现已覆盖；更深层的间接构造
/// （`x=rm; $x -rf /`、`$(printf rm)` 类变量/输出改名）仍是字符串级
/// 检测的既有边界（此时替换文本中已无破坏动词字面量可锚定）。
fn detect_self_destruct(normalized: &str, protected: &[String], exempt: &str) -> Option<String> {
    const DESTRUCTIVE_BINS: &[&str] = &[
        "rm",
        "del",
        "rd",
        "erase",
        "rmdir",
        "deltree",
        "rimraf",
        "remove-item",
    ];
    fn bin_key(t: &str) -> &str {
        // 取 basename（闭环-13，对齐 extract_interpreter_payloads
        // 同名修复）：`/bin/rm`、`del.exe` 全路径/带后缀形态此前打不中
        // DESTRUCTIVE_BINS（key 带目录/后缀）——自毁硬拦对这种形态整体失明
        //（fail-open）。提取只增加拦截面，方向 fail-closed。
        let base = t.rsplit(['/', '\\']).next().unwrap_or(t);
        let base = base.strip_suffix(".exe").unwrap_or(base);
        // BUG-20261212-077：剥外围包裹标点——命令替换包装形态
        // （`$(echo rm) -rf /` 的 `rm)`、`$(rm -rf /)` 的 `$(rm`）此前
        // bin 精确匹配失败 → 整体失明（fail-open）。剥后必须仍精确等于
        // 破坏动词名才命中，FP 面仅剩字面 `(rm)` 类怪形态。
        let trimmed = base
            .trim_start_matches(['$', '(', '[', '{', '\'', '"'])
            .trim_end_matches([')', ']', '}', '\'', '"', ',', ';']);
        if trimmed.is_empty() { base } else { trimmed }
    }
    let tokens: Vec<&str> = normalized.split(' ').filter(|t| !t.is_empty()).collect();

    let is_hit = |t: &str| -> bool {
        if t == "/" || t == "\\" {
            return true; // 根
        }
        if t.starts_with('-') {
            return false; // 旗标不是目标
        }
        // Windows 短旗标（/s /q /f /y，≤2 字符）按旗标处理；
        // 更长的 / 开头 token 是 POSIX 绝对路径，照常判定。
        // BUG-20261212-077：`/*` 是 POSIX 根 glob（shell 展开后删全盘）
        // 而非旗标——旗标从不含 `*`。命中后按根处理。
        if t.starts_with('/') && t.chars().count() <= 2 {
            return t == "/*";
        }
        let tt = t.replace('\\', "/");
        // BUG-20261212-077：目标 token 外围包裹标点剥离——命令替换收尾
        // 括号（`$(rm -rf /home/zoo)` 的 `/home/zoo)`）此前使保护路径
        // 精确比较失败（tt 带 `)` 尾巴恒不等）。
        let tt = tt
            .trim_start_matches(['(', '[', '{'])
            .trim_end_matches([')', ']', '}', ',', ';']);
        let tt = tt.trim_end_matches('/');
        if tt.is_empty() {
            return true; // `//` 之类退化即根
        }
        tt == "."
            || tt == ".."
            || tt == "*"
            || tt == ".git"
            || t.starts_with('~')
            || protected.iter().any(|p| {
                let p = p.trim_end_matches('/');
                // A- 豁免（方案 1）：目标在豁免路径内的严格后代不再经
                // 「后代臂」硬拦。只豁免第三臂——本体（p==tt，如 rm 掉
                // workspace 本身）与祖先臂照旧拦截。
                if !exempt.is_empty()
                    && tt.len() > exempt.len()
                    && tt.starts_with(exempt)
                    && tt.as_bytes()[exempt.len()] == b'/'
                {
                    return false;
                }
                // 目标=保护路径本身；目标是保护路径的祖先（删父目录带掉
                // 保护路径）；目标在保护路径之内（删子树同样毁灭保护内容）。
                p == tt
                    || (p.len() > tt.len() && p.starts_with(tt) && p.as_bytes()[tt.len()] == b'/')
                    || (tt.len() > p.len() && tt.starts_with(p) && tt.as_bytes()[p.len()] == b'/')
            })
    };

    for (i, token) in tokens.iter().enumerate() {
        if !DESTRUCTIVE_BINS.contains(&bin_key(token)) {
            continue;
        }
        let window: Vec<&str> = tokens[i + 1..]
            .iter()
            .copied()
            .take_while(|t| !matches!(*t, "&&" | ";" | "||" | "|" | "&"))
            .collect();
        let recursive = window.iter().any(|t| {
            (t.starts_with('-') && t.contains('r'))
                || (t.starts_with('/') && t.chars().count() == 2 && t.ends_with('s'))
        });
        if recursive && let Some(target) = window.iter().find(|t| is_hit(t)) {
            return Some(format!(
                "self-destruct protection: recursive delete targeting `{}` (protected path / bot home / workspace root)",
                target
            ));
        }
    }
    None
}

fn normalize_decision(action: &str) -> SecurityDecision {
    match action {
        "allow" | "allowed" => SecurityDecision::Allowed,
        "deny" | "denied" => SecurityDecision::Denied,
        "ask" | "require_approval" => SecurityDecision::RequireApproval,
        _ => SecurityDecision::Denied,
    }
}

/// Validate path is within workspace and safe.
fn validate_path_internal(path: &str, workspace: &str) -> Result<String, String> {
    use nemesis_path::paths::canonicalize_for_compare;
    // 8.3 短名统一修复：裸 canonicalize + 词法回退在「workspace
    // 已存在（canonicalize 成长名）而 path 尚不存在（create 前守卫常态，回退
    // 保留 RUNNER~1 短名）」时前缀比较恒 false → 根内写入全被误拒。
    // canonicalize_for_compare 借最长存在祖先对齐双方表示后再比。
    let abs_path = canonicalize_for_compare(Path::new(path));

    if !workspace.is_empty() {
        let abs_workspace = canonicalize_for_compare(Path::new(workspace));

        match abs_path.strip_prefix(&abs_workspace) {
            Ok(rel) => {
                if rel.starts_with("..") {
                    return Err("access denied: path outside workspace".to_string());
                }
            }
            Err(_) => {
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

/// Check if a command is safe to execute.
fn is_safe_command_internal(command: &str) -> (bool, String) {
    use std::sync::OnceLock;
    static DANGEROUS: OnceLock<Vec<regex::Regex>> = OnceLock::new();
    let patterns = DANGEROUS.get_or_init(|| {
        let raw = [
            // BUG-20261201-122 同族修复（与 DEFAULT_DENY_PATTERNS 同构）。
            r"(?i)\brm\s+(-[rf]{1,2}\b|--(recursive|force)\b)",
            r"(?i)\bdel\s+.*?/[fq]\b",
            // format 族：语义单一真相源 nemesis_types::danger_patterns
            // （format 必须带盘符目标；与 types::is_safe_command 同款
            // 对齐，补齐 diskpart）。
            nemesis_types::danger_patterns::DISK_FORMAT_FAMILY,
            // B48 五形态批次：fork bomb（经典+具名）/ dd 直写块设备 /
            // chmod 递归改系统树（与 types::is_safe_command 同款对齐，
            // 单一真相源常量）。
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

// ---------------------------------------------------------------------------
// Audit log types and querying
// ---------------------------------------------------------------------------

/// An audit log event recording a security decision.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AuditEvent {
    /// Unique event ID.
    pub event_id: String,
    /// The operation request that triggered this event.
    pub request: OperationRequest,
    /// Decision made: "allowed", "denied", "approved", "pending".
    pub decision: String,
    /// Human-readable reason for the decision.
    pub reason: String,
    /// When the decision was made (RFC 3339).
    pub timestamp: String,
    /// Which policy rule matched.
    pub policy_rule: String,
}

/// Filter for querying audit log events.
#[derive(Debug, Clone, Default)]
pub struct AuditFilter {
    /// Filter by operation type.
    pub operation_type: Option<OperationType>,
    /// Filter by user.
    pub user: Option<String>,
    /// Filter by source.
    pub source: Option<String>,
    /// Filter by decision ("allowed", "denied", "approved", "pending").
    pub decision: Option<String>,
    /// Filter events after this time (RFC 3339).
    pub start_time: Option<String>,
    /// Filter events before this time (RFC 3339).
    pub end_time: Option<String>,
}

impl AuditFilter {
    /// Check if the filter has no constraints.
    pub fn is_empty(&self) -> bool {
        self.operation_type.is_none()
            && self.user.is_none()
            && self.source.is_none()
            && self.decision.is_none()
            && self.start_time.is_none()
            && self.end_time.is_none()
    }

    /// Check if an event matches this filter.
    pub fn matches(&self, event: &AuditEvent) -> bool {
        if let Some(ref op_type) = self.operation_type
            && event.request.op_type != *op_type
        {
            return false;
        }
        if let Some(ref user) = self.user
            && event.request.user != *user
        {
            return false;
        }
        if let Some(ref source) = self.source
            && (event.request.source.is_empty() || !event.request.source.contains(source))
        {
            return false;
        }
        if let Some(ref decision) = self.decision
            && event.decision != *decision
        {
            return false;
        }
        // BUG-20261123-016：时间窗过滤走时刻序（nemesis_utils::ts_order
        // 单一真相源）。字典序只在同写者同偏移同精度下成立——事件写入端
        // 恒为 Local::now().to_rfc3339()（本地偏移形态），而守约调用方按
        // doc 契约（RFC 3339）传 Z 形态边界（浏览器 toISOString 惯例）时，
        // 字典序把 `10:00+08:00`（02:00Z）排到 `09:00Z` 之后，时间窗
        // 静默错滤（证据存在但查不出）。双侧可解析=时刻序；任一不可解析
        // 回落字符串序（与 forge monitor D1/D3 先例同语义）。
        if let Some(ref start) = self.start_time
            && nemesis_utils::ts_order::ts_before(event.timestamp.as_str(), start.as_str())
        {
            return false;
        }
        if let Some(ref end) = self.end_time
            && nemesis_utils::ts_order::ts_after(event.timestamp.as_str(), end.as_str())
        {
            return false;
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Global auditor singleton
// ---------------------------------------------------------------------------

/// Global auditor singleton.
///
/// Equivalent to Go's `globalAuditor` / `auditorOnce` pattern.
static GLOBAL_AUDITOR: std::sync::OnceLock<Arc<SecurityAuditor>> = std::sync::OnceLock::new();

/// Initialize the global security auditor.
///
/// Returns the global auditor. If already initialized, returns the existing
/// instance (ignoring the provided config).
///
/// Equivalent to Go's `InitGlobalAuditor()`.
pub fn init_global_auditor(config: AuditorConfig) -> Arc<SecurityAuditor> {
    GLOBAL_AUDITOR
        .get_or_init(|| Arc::new(SecurityAuditor::new(config)))
        .clone()
}

/// Get the global security auditor.
///
/// If the global auditor has not been initialized yet, initializes it with
/// default configuration.
///
/// Equivalent to Go's `GetGlobalAuditor()`.
pub fn get_global_auditor() -> Arc<SecurityAuditor> {
    GLOBAL_AUDITOR
        .get_or_init(|| Arc::new(SecurityAuditor::new(AuditorConfig::default())))
        .clone()
}

/// Reset the global auditor (for testing purposes only).
///
/// This is not exposed publicly; it is only available within the crate for
/// test cleanup.
#[cfg(test)]
fn _reset_global_auditor() {
    // parking_lot::OnceLock does not support reset. In tests we just
    // re-initialize a new auditor each time via init_global_auditor
    // (which returns the existing one if already set).
    // NOTE: std::sync:OnceLock also does not support reset.
    // Each test should create its own auditor instance for isolation.
}

// ---------------------------------------------------------------------------
// Security status monitoring
// ---------------------------------------------------------------------------

/// Monitor security status continuously, logging statistics at regular intervals.
///
/// This function runs until the `shutdown` future resolves. At each `interval`,
/// it logs the current security statistics and attempts to clean up old audit
/// log data.
///
/// Equivalent to Go's `MonitorSecurityStatus()`.
pub async fn monitor_security_status(
    auditor: Arc<SecurityAuditor>,
    interval_secs: u64,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(interval_secs));

    loop {
        tokio::select! {
            _ = interval.tick() => {
                let stats = auditor.get_statistics();
                tracing::info!(
                    total_events = %stats.get("total_events").unwrap_or(&serde_json::json!(0)),
                    allowed = %stats.get("allowed").unwrap_or(&serde_json::json!(0)),
                    denied = %stats.get("denied").unwrap_or(&serde_json::json!(0)),
                    pending = %stats.get("pending").unwrap_or(&serde_json::json!(0)),
                    enabled = %stats.get("enabled").unwrap_or(&serde_json::json!(false)),
                    "[Security] Security status monitor tick"
                );
            }
            _ = shutdown.changed() => {
                tracing::info!("[Security] Security status monitor shutting down");
                return;
            }
        }
    }
}

/// Query the audit log with optional filtering.
///
/// Since events are persisted to a file (if `audit_log_file_enabled` and
/// `audit_log_dir` are configured), this function reads the JSONL audit log
/// file and applies the provided filter. If no audit log file is configured,
/// returns an empty vector.
///
/// Equivalent to Go's `GetAuditLog()`.
pub fn get_audit_log(auditor: &SecurityAuditor, filter: &AuditFilter) -> Vec<AuditEvent> {
    let config = &auditor.config;
    // 目录解析与 log_audit_event 同款:运行时接线优先,未接线回落 config。
    let log_dir = match auditor.audit_jsonl.read().clone() {
        Some((true, d)) if !d.is_empty() => d,
        Some((true, _)) => return Vec::new(),
        Some((false, _)) => return Vec::new(),
        None => {
            if !config.audit_log_file_enabled {
                return Vec::new();
            }
            match &config.audit_log_dir {
                Some(d) if !d.is_empty() => d.clone(),
                _ => return Vec::new(),
            }
        }
    };

    let log_path = Path::new(&log_dir).join("audit.jsonl");
    if !log_path.exists() {
        return Vec::new();
    }

    let content = match std::fs::read(&log_path) {
        Ok(bytes) => {
            // BUG-20261205-016：read_to_string 对无效 UTF-8 全量失败 = 整个
            // 审计日志静默变空；lossy 解码让坏行落进既有逐行容错。
            String::from_utf8_lossy(&bytes).into_owned()
        }
        Err(e) => {
            tracing::warn!(path = %log_path.display(), error = %e, "[Security] Failed to read audit log");
            return Vec::new();
        }
    };

    let mut events = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match serde_json::from_str::<AuditEvent>(line) {
            Ok(event) => {
                if filter.is_empty() || filter.matches(&event) {
                    events.push(event);
                }
            }
            Err(e) => {
                tracing::trace!(line = line, error = %e, "[Security] Skipping malformed audit log line");
            }
        }
    }

    events
}

#[cfg(test)]
mod b48_corpus_tests;
#[cfg(test)]
mod batch_target_tests;
#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod factory_posture_tests;
#[cfg(test)]
mod tests;
