//! Security Pipeline - 8-layer orchestrator.
//!
//! Layers: Injection -> Command -> ABAC -> Credential -> DLP -> SSRF -> Scanner -> AuditChain
//!
//! Also provides:
//! - Init() config loading from SecurityPluginConfig
//! - register_rules() for populating ABAC rules from config
//! - init_audit_log_file() for file-based audit logging
//! - Cleanup() for graceful shutdown
//! - Accessor methods for each security layer (for testing/introspection)

use crate::audit_log::{AuditLogConfig, AuditLogger};
use crate::auditor::{AuditorConfig, OperationRequest, SecurityAuditor};
use crate::command::Guard as CommandGuard;
use crate::credential::{CredentialResult, Scanner as CredentialScanner};
use crate::dlp::{DlpConfidence, DlpConfig, DlpEngine, DlpMatch};
use crate::injection::{Detector as InjectionDetector, InjectionConfig};
use crate::integrity::{AuditChain, AuditChainConfig};
// 第 7 层（病毒扫描）随 `scanner` feature 进出；关 = 该层诚实短路（构造时
// WARN 注记），第 8 层审计链照常。
#[cfg(feature = "scanner")]
use crate::scanner::{ScanChain, ScanChainConfig, SharedScanChain, StubScanner};
use crate::ssrf::Guard as SsrfGuard;
use crate::types::*;

use parking_lot::RwLock;
use std::path::{Path, PathBuf};

/// Depth-first credential scan over every string leaf of a tool-args JSON
/// tree. Returns the first block-action hit (short-circuit), if any.
///
/// Recursion depth is bounded by serde_json's parse-depth limit (128 by
/// default; `unbounded_depth` is not enabled), so deeply nested args cannot
/// overflow the stack. Cost is on par with /, which already recurse over
/// the same tree.
fn scan_credentials_in_value(
    scanner: &CredentialScanner,
    value: &serde_json::Value,
) -> Option<CredentialResult> {
    match value {
        serde_json::Value::String(s) => {
            if s.len() > 10 {
                let result = scanner.scan_content(s);
                if result.has_matches && result.action == "block" {
                    return Some(result);
                }
            }
            None
        }
        serde_json::Value::Array(items) => items
            .iter()
            .find_map(|v| scan_credentials_in_value(scanner, v)),
        serde_json::Value::Object(map) => map
            .values()
            .find_map(|v| scan_credentials_in_value(scanner, v)),
        _ => None,
    }
}

/// per-layer fixed remediation hints fed to the model alongside the
/// deny summary. Keys match [`DenyInfo::layer`].（"command" 臂已随批1
/// 守卫升格强审批退役——守卫命中走 "abac" 通道，理由在 summary 原文。）
fn layer_suggestion(layer: &str) -> Option<&'static str> {
    match layer {
        "injection" => Some("重新表述请求，避免指令样文本"),
        // "command" 臂保留（历史审计日志里 DenyInfo 复原仍可能带该层名；
        // 2026-12-04 起管线不再产出）。
        "command" => Some("拆分命令或改用更安全的等价操作"),
        "abac" => Some("等待批准或请管理员调整策略"),
        "credential" => Some("从参数移除密钥，改用环境变量/凭据引用"),
        "dlp" => Some("脱敏后重试"),
        "ssrf" => Some("使用公网可达的 URL"),
        "virus" => Some("更换文件来源"),
        _ => None,
    }
}

/// build a `DenyInfo` with the layer's fixed suggestion attached.
fn deny_info(layer: &'static str, policy: &str, summary: impl Into<String>) -> DenyInfo {
    DenyInfo {
        layer,
        policy: policy.to_string(),
        summary: summary.into(),
        suggestion: layer_suggestion(layer).map(|s| s.to_string()),
    }
}

/// DLP 命中明细（BUG-20261110-046 伴生缺陷修复）：`规则名[掩码值]` 列表
///（截前 8 条，超出追加 `…(+N)` 尾注）。拦截/审计消息自带现场——此前
/// deny 只嵌 summary 纯计数，2026-11-10 只读 Jira 脚本被 DLP 硬拦时
/// agent 与维护者都无法定位命中规则，只能手工重放规则反推。pub(crate)
/// 供 pipeline/tests.rs 直测截断尾注。
pub(crate) fn dlp_match_detail(matches: &[DlpMatch]) -> String {
    const MAX_DETAIL_ITEMS: usize = 8;
    let mut detail = matches
        .iter()
        .take(MAX_DETAIL_ITEMS)
        .map(|m| format!("{}[{}]", m.rule_name, m.masked_value))
        .collect::<Vec<_>>()
        .join(", ");
    if matches.len() > MAX_DETAIL_ITEMS {
        detail.push_str(&format!(" …(+{})", matches.len() - MAX_DETAIL_ITEMS));
    }
    detail
}

/// reload 路径 enabled 键读取助手（BUG-20261201-132 家族义务）：键缺席 =
/// reload 增量语义（保持当前值，静默合理）；键在场但非布尔 = 用户可修复
/// 错误状态 ≠ 缺席——WARN 可见，否则「写了 enabled:"false" 想关安全层却
/// 没关且无线索」。行为面零变化（仍保持当前值，fail-safe 方向不变）。
fn reload_bool_key(
    parent: Option<&serde_json::Map<String, serde_json::Value>>,
    path: &str,
    current: bool,
) -> bool {
    match parent.and_then(|p| p.get("enabled")) {
        None => current,
        Some(v) => match v.as_bool() {
            Some(b) => b,
            None => {
                tracing::warn!(
                    "[Security] config {path} 键非布尔（{v}），保持当前值（{current}）：显式开关未生效，请改为 JSON 布尔 true/false"
                );
                current
            }
        },
    }
}
use std::sync::Arc;

/// Security plugin configuration.
#[derive(Debug, Clone)]
pub struct SecurityPluginConfig {
    pub enabled: bool,
    pub injection_enabled: bool,
    pub injection_threshold: f64,
    pub command_guard_enabled: bool,
    pub credential_enabled: bool,
    pub dlp_enabled: bool,
    pub dlp_action: String,
    /// Whitelist of DLP rule names to run (empty = all rules). Wired from
    /// `config.security.layers.dlp.rules` at construction.
    pub dlp_enabled_rules: Vec<String>,
    /// Action for low-confidence matches (default "log": detect without blocking).
    pub dlp_low_confidence_action: String,
    /// Action for DLP hits on inbound/local-storage operations (default "log").
    /// Set to "block" to also block when writing data locally (not recommended
    /// when scraping arbitrary web content — its footer numbers trigger FPs).
    pub dlp_inbound_action: String,
    pub ssrf_enabled: bool,
    /// SSRF 主机白名单（命中即跳过全部检查，含回环/私网/元数据）。接线自
    /// `config.security.json` 的 `layers.ssrf.allowed_hosts`（构造期，与
    /// dlp_enabled_rules 同款；reload 不重建守卫）。典型用途：显式放行
    /// 本机自建服务（如回环测试端点）。
    pub ssrf_allowed_hosts: Vec<String>,
    pub audit_chain_enabled: bool,
    pub audit_chain_path: Option<String>,
    /// 链头外置锚路径（BUG-6 2026-11-25 远程 home 取证）：Some = 每次
    /// 链尾推进写锚 + load_segments 回载对账（链被整链清除/截断可检测）。
    /// 装配点给与链目录不同故障域的路径（config/ 下）。None = 锚面关闭。
    pub audit_chain_anchor_path: Option<String>,
    pub audit_log_enabled: bool,
    pub audit_log_dir: Option<String>,
    pub default_action: String,
    /// CFG-05（死键接线）：审批卡超时秒数。原 JSON 键
    /// `approval_timeout_seconds` 从未接到 AuditorConfig（恒 Default 300），
    /// 属假姿态。构造期接线（reload 不重建审批链路）。
    pub approval_timeout_secs: u64,
    /// CFG-05：审计 JSONL 是否记录放行事件。false = 只记拦截/告警。
    /// 原键 `log_all_operations` 在 typed/AuditorConfig 两处声明但零消费；
    /// 现接线到 execute() 末尾的 "passed all security layers" 事件。
    /// 默认 true = 旧行为不变。
    pub log_all_operations: bool,
    /// pre-exec 脚本内容扫描开关（默认开）。独立键，
    /// 同时受 `enabled` 主闸约束（主闸关 = 全管线短路）。关 = 扫描器不
    /// 装配（构造期唯一生效路径，与 injection/command_guard 同款）。
    pub preexec_scan_enabled: bool,
    /// 敏感读名单扩展项（2026-11-20 批 4）。接线自
    /// `config.security.json` 顶层键 `sensitive_read_names`（构造期，与
    /// ssrf_allowed_hosts 同款；reload 不重建——热语义跟随 C5 立场）。
    /// 与内置指令文件族（AGENT.md/CLAUDE.md 等，见
    /// [`crate::sensitive_read`]）合并去重；命中 FileRead → force_approval
    /// 强制人工审批。
    pub sensitive_read_names: Vec<String>,
    /// File rules: operation type -> list of (pattern, action) pairs.
    pub file_rules: Vec<SecurityRule>,
    pub dir_rules: Vec<SecurityRule>,
    pub process_rules: Vec<SecurityRule>,
    pub network_rules: Vec<SecurityRule>,
    pub hardware_rules: Vec<SecurityRule>,
    pub registry_rules: Vec<SecurityRule>,
}

impl Default for SecurityPluginConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            injection_enabled: true,
            injection_threshold: 0.7,
            command_guard_enabled: true,
            credential_enabled: true,
            dlp_enabled: true,
            dlp_action: "block".to_string(),
            dlp_enabled_rules: Vec::new(),
            dlp_low_confidence_action: "log".to_string(),
            dlp_inbound_action: "log".to_string(),
            ssrf_enabled: true,
            ssrf_allowed_hosts: Vec::new(),
            audit_chain_enabled: false,
            audit_chain_path: None,
            audit_chain_anchor_path: None,
            audit_log_enabled: false,
            audit_log_dir: None,
            default_action: "deny".to_string(),
            approval_timeout_secs: 300,
            log_all_operations: true,
            preexec_scan_enabled: true,
            sensitive_read_names: Vec::new(),
            file_rules: Vec::new(),
            dir_rules: Vec::new(),
            process_rules: Vec::new(),
            network_rules: Vec::new(),
            hardware_rules: Vec::new(),
            registry_rules: Vec::new(),
        }
    }
}

/// Security plugin - 8-layer pipeline.
pub struct SecurityPlugin {
    config: SecurityPluginConfig,
    auditor: Arc<SecurityAuditor>,
    injection_detector: Option<InjectionDetector>,
    command_guard: Option<CommandGuard>,
    credential_scanner: Option<CredentialScanner>,
    dlp_engine: Option<DlpEngine>,
    ssrf_guard: Option<SsrfGuard>,
    #[cfg(feature = "scanner")]
    scan_chain: SharedScanChain,
    audit_chain: Option<AuditChain>,
    audit_logger: RwLock<Option<AuditLogger>>,
    enabled: RwLock<bool>,
    config_path: RwLock<Option<String>>,
    /// Optional LLM safety judge (guardian) for CRITICAL-op semantic review.
    /// When attached, CRITICAL operations that pass the rule layers get a second
    /// opinion from an LLM reading the action as evidence (anti-injection).
    judge: RwLock<Option<Arc<dyn crate::guardian::LlmJudge>>>,
    /// （用户裁决）：guardian（LLM judge）自身故障时姿态。
    /// "allow"/"ask"/"deny"；空串 = 未配置（保持旧行为：Err 落空放行）。
    /// 由 security_setup 按裸 JSON 键 `guardian_failure_policy` 注入。
    guardian_failure_policy: RwLock<String>,
    /// 覆盖面开关（无上下文 LLM 命令审计，默认 off）。
    /// "off"（含空串/未知值）= 不装配 judge 也不审（零 LLM 成本，连旧
    /// CRITICAL 审都不跑）；"critical" = 现状行为（CRITICAL 级工具全审）；
    /// "high" = HIGH+CRITICAL 级工具先过破坏形态预筛词表，命中才进 LLM。
    /// 由 security_setup 按裸 JSON 键 `guardian_mode` 注入；装配点
    /// （gateway set_judge）与消费点（agent loop）同读此闸。
    guardian_mode: RwLock<String>,
    /// pre-exec 脚本内容扫描器。`preexec_scan_enabled`
    /// 关 = 不装配 = 扫描短路（None）。
    preexec: Option<crate::preexec::PreExecScanner>,
    /// 敏感读名单匹配器（2026-11-20 批 4）。内置指令文件族 ∪ config
    /// 扩展名单，构造期建（热语义跟随 C5：名单=安全规则，reload 不重建，
    /// 与 ssrf_allowed_hosts 同款）。无开关——内置名单恒生效（功能本身
    /// 即用户诉求）。
    sensitive_read: crate::sensitive_read::SensitiveReadMatcher,
}

impl SecurityPlugin {
    /// Create a new security plugin from the given configuration.
    ///
    /// This performs full initialization including:
    /// - Creating the auditor with ABAC rules
    /// - Initializing all security layers
    /// - Setting up the audit log file
    pub fn new(config: SecurityPluginConfig) -> Self {
        let auditor_config = AuditorConfig {
            enabled: config.enabled,
            default_action: config.default_action.clone(),
            // CFG-05（死键接线）：审批卡超时从 config.security.json
            // 的 `approval_timeout_seconds` 构造期接入（原先恒 Default 300）。
            approval_timeout_secs: config.approval_timeout_secs,
            ..Default::default()
        };
        let auditor = Arc::new(SecurityAuditor::new(auditor_config));

        let injection_detector = if config.injection_enabled {
            Some(InjectionDetector::new(InjectionConfig {
                enabled: true,
                threshold: config.injection_threshold,
                strict_mode: false,
            }))
        } else {
            None
        };

        let command_guard = if config.command_guard_enabled {
            Some(CommandGuard::new(true))
        } else {
            None
        };

        let credential_scanner = if config.credential_enabled {
            Some(CredentialScanner::new(true, "block"))
        } else {
            None
        };

        let dlp_engine = if config.dlp_enabled {
            Some(DlpEngine::with_config(DlpConfig {
                enabled: true,
                action: config.dlp_action.clone(),
                custom_rules: Vec::new(),
                enabled_rules: config.dlp_enabled_rules.clone(),
                max_content_length: 0,
                low_confidence_action: config.dlp_low_confidence_action.clone(),
            }))
        } else {
            None
        };

        let ssrf_guard = if config.ssrf_enabled {
            Some(SsrfGuard::from_enabled_with_allowlist(
                true,
                config.ssrf_allowed_hosts.clone(),
            ))
        } else {
            None
        };

        let audit_chain = if config.audit_chain_enabled {
            let path = config
                .audit_chain_path
                .as_deref()
                .unwrap_or("audit_chain.jsonl");
            let chain = AuditChain::new(AuditChainConfig {
                enabled: true,
                storage_path: path.into(),
                max_file_size: 50 * 1024 * 1024,
                verify_on_load: false,
                max_events_per_segment: 100_000,
                signing_key: None,
            });
            // 链头外置锚（BUG-6）：必须在 load_segments 之前注入——回载
            // 对账（链被整链清除/截断可检测）在回载尾部执行。
            if let Some(ref anchor) = config.audit_chain_anchor_path {
                chain.set_anchor_path(Some(anchor.clone().into()));
            }
            // 链尾回载：链状态（last_hash）是进程内存
            // 态，而 storage_path 是固定路径续写——不回载则重启后首个事件
            // prev_hash=全零，与盘上既有链断裂，logs.chain_verify 全量校验
            // 恒 FAIL，防篡改链被正常重启本身打穿（load_segments 假持久化：
            // 方法在、测试在、装配缺失）。首启文件不存在 = Ok(0) 不动全零
            // 链尾，行为不变；回载失败 warn 继续（不因历史链损坏阻断新链）。
            if let Err(e) = chain.load_segments() {
                tracing::warn!(
                    target: "nemesis_security::integrity",
                    path = %path,
                    error = %e,
                    "[Security] audit chain disk replay failed: {e}; continuing with fresh chain state"
                );
                // #53：链回载失败 = 篡改/损坏信号，CRITICAL 告警（W3 批一）。
                crate::alert::emit(
                    crate::alert::AlertKind::ChainVerifyFailed,
                    crate::alert::AlertLevel::Critical,
                    "",
                    "audit_chain",
                    format!("audit chain disk replay failed: {e}"),
                );
            }
            Some(chain)
        } else {
            None
        };

        // Initialize audit log file if configured
        let audit_logger = if config.audit_log_enabled {
            if let Some(ref dir) = config.audit_log_dir {
                match AuditLogger::new(AuditLogConfig {
                    audit_log_dir: PathBuf::from(dir),
                    enabled: true,
                }) {
                    Ok(logger) => Some(logger),
                    Err(e) => {
                        tracing::error!("[Security] Failed to initialize audit log file: {}", e);
                        None
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        let enabled = config.enabled;

        // Initialize scan chain with stub scanner by default.
        #[cfg(feature = "scanner")]
        let scan_chain = {
            let mut scan_chain = ScanChain::new(ScanChainConfig::default());
            scan_chain.add_engine(Box::new(StubScanner));
            scan_chain
        };
        #[cfg(not(feature = "scanner"))]
        {
            // 诚实短路注记（非静默）：第 7 层病毒扫描随 scanner feature 裁掉，
            // 本层放行一切；第 8 层审计链照常记录。
            tracing::warn!(
                "[Security] scanner feature not compiled: virus scanning (layer 7) is OFF, all file/content scans pass through; audit chain (layer 8) still records"
            );
        }

        // pre-exec 脚本内容扫描器。注入阈值与第 1 层
        // 同源（config.injection_threshold——单一灵敏度旋钮）。
        let preexec = if config.preexec_scan_enabled {
            Some(crate::preexec::PreExecScanner::new(
                config.injection_threshold,
            ))
        } else {
            None
        };

        // 敏感读名单匹配器（内置 ∪ config 扩展，构造期唯一生效）。
        let sensitive_read =
            crate::sensitive_read::SensitiveReadMatcher::new(&config.sensitive_read_names);

        let plugin = Self {
            config,
            auditor,
            injection_detector,
            command_guard,
            credential_scanner,
            dlp_engine,
            ssrf_guard,
            #[cfg(feature = "scanner")]
            scan_chain: Arc::new(tokio::sync::RwLock::new(scan_chain)),
            audit_chain,
            audit_logger: RwLock::new(audit_logger),
            enabled: RwLock::new(enabled),
            config_path: RwLock::new(None),
            judge: RwLock::new(None),
            guardian_failure_policy: RwLock::new(String::new()),
            guardian_mode: RwLock::new(String::new()),
            preexec,
            sensitive_read,
        };

        // Register rules from config
        plugin.register_rules();

        plugin
    }

    /// #31 单机实例身份注入（W1，builder 形态）：
    /// `SecurityPlugin::new(cfg).with_instance_id(Some(id))`。转发给审计链
    /// （`AuditChain::set_instance_id`）——注入后新审计事件走 hash v2
    /// （v1 字段 + instance_id 进防篡改覆盖）；None/未调用 = v1 字节不变。
    /// 审计链未启用时为诚实 no-op（无面可注）。
    pub fn with_instance_id(self, instance_id: Option<String>) -> Self {
        if let Some(chain) = self.audit_chain.as_ref() {
            chain.set_instance_id(instance_id);
        }
        self
    }

    /// #2 审计携带级别注入（W2 2026-11-20，builder 形态）：
    /// `SecurityPlugin::new(cfg).with_security_level(Some("strict"))`。
    /// 转发给审计链（`AuditChain::set_security_level`）——注入后新审计
    /// 事件走 hash v3（v2 字段 + security_level 进防篡改覆盖：审计叙述
    /// 「这条放行发生在什么安全姿态下」）；None/未调用 = v2 及以下字节
    /// 不变。审计链未启用时为诚实 no-op（无面可注）。
    pub fn with_security_level(self, security_level: Option<String>) -> Self {
        if let Some(chain) = self.audit_chain.as_ref() {
            chain.set_security_level(security_level);
        }
        self
    }

    /// Initialize with an explicit config file path.
    ///
    /// This is the Rust equivalent of the Go `Init(pluginConfig)` method.
    /// The config_path is stored for later reload operations.
    pub fn init_with_path(config: SecurityPluginConfig, config_path: &str) -> Self {
        let plugin = Self::new(config);
        *plugin.config_path.write() = Some(config_path.to_string());
        plugin
    }

    /// Attach an LLM safety judge (guardian). After this, CRITICAL operations
    /// that pass the rule layers are reviewed by the judge before being allowed.
    pub fn set_judge(&self, judge: Arc<dyn crate::guardian::LlmJudge>) {
        *self.judge.write() = Some(judge);
    }

    /// 未知名工具的有效操作类型（fail-closed 单点）。
    ///
    /// 修复前：`None => return (true, None)`（fail-open 盲点——不在表内的
    /// 工具名整体跳过 8 层，连注入检测都不跑）。修复后：内置表全量补齐 +
    /// 动态注册面（MCP/插件桥）进程级 declare（lookup-first），未知名只
    /// 可能是绕过注册面的调用 → 按最紧档 ProcessExec（CRITICAL）过全管线
    /// + warn 留痕。
    fn effective_tool_operation(&self, tool_name: &str) -> OperationType {
        match tool_to_operation(tool_name) {
            Some(op) => op,
            None => {
                tracing::warn!(
                    tool = %tool_name,
                    "[Security] 未注册操作类型的工具按 CRITICAL 过管线（fail-closed）"
                );
                OperationType::ProcessExec
            }
        }
    }

    /// Returns true if the tool maps to a CRITICAL operation, so the agent loop
    /// can route it through the guardian judge. Uses Display output to avoid
    /// depending on the `RiskLevel` enum's visibility. 未知名 fail-closed =
    /// true（与 [`Self::effective_tool_operation`] 同口径——未知名按
    /// CRITICAL 过管线，guardian 覆盖就位）。
    pub fn is_critical_tool(&self, tool_name: &str) -> bool {
        match tool_to_operation(tool_name) {
            Some(op) => get_danger_level(op).to_string() == "CRITICAL",
            None => true,
        }
    }

    /// Returns a clone of the attached judge (if any). The agent loop calls this
    /// and awaits the judge asynchronously — `execute` itself is sync and cannot
    /// await, so the guardian review happens just after `execute` returns allow.
    pub fn judge(&self) -> Option<Arc<dyn crate::guardian::LlmJudge>> {
        self.judge.read().clone()
    }

    /// Register ABAC rules from the internal configuration into the auditor.
    ///
    /// Equivalent to Go's `registerRules()`.
    fn register_rules(&self) {
        // File rules
        if !self.config.file_rules.is_empty() {
            self.auditor
                .set_rules(OperationType::FileRead, self.config.file_rules.clone());
            self.auditor
                .set_rules(OperationType::FileWrite, self.config.file_rules.clone());
            self.auditor
                .set_rules(OperationType::FileDelete, self.config.file_rules.clone());
        }

        // Directory rules
        if !self.config.dir_rules.is_empty() {
            self.auditor
                .set_rules(OperationType::DirRead, self.config.dir_rules.clone());
            self.auditor
                .set_rules(OperationType::DirCreate, self.config.dir_rules.clone());
            self.auditor
                .set_rules(OperationType::DirDelete, self.config.dir_rules.clone());
        }

        // Process rules
        if !self.config.process_rules.is_empty() {
            self.auditor.set_rules(
                OperationType::ProcessExec,
                self.config.process_rules.clone(),
            );
            self.auditor.set_rules(
                OperationType::ProcessSpawn,
                self.config.process_rules.clone(),
            );
            self.auditor.set_rules(
                OperationType::ProcessKill,
                self.config.process_rules.clone(),
            );
            self.auditor.set_rules(
                OperationType::ProcessSuspend,
                self.config.process_rules.clone(),
            );
        }

        // Network rules
        if !self.config.network_rules.is_empty() {
            self.auditor.set_rules(
                OperationType::NetworkRequest,
                self.config.network_rules.clone(),
            );
            self.auditor.set_rules(
                OperationType::NetworkDownload,
                self.config.network_rules.clone(),
            );
            self.auditor.set_rules(
                OperationType::NetworkUpload,
                self.config.network_rules.clone(),
            );
        }

        // Hardware rules
        if !self.config.hardware_rules.is_empty() {
            self.auditor.set_rules(
                OperationType::HardwareI2C,
                self.config.hardware_rules.clone(),
            );
            self.auditor.set_rules(
                OperationType::HardwareSPI,
                self.config.hardware_rules.clone(),
            );
            self.auditor.set_rules(
                OperationType::HardwareGPIO,
                self.config.hardware_rules.clone(),
            );
        }

        // Registry rules
        if !self.config.registry_rules.is_empty() {
            self.auditor.set_rules(
                OperationType::RegistryRead,
                self.config.registry_rules.clone(),
            );
            self.auditor.set_rules(
                OperationType::RegistryWrite,
                self.config.registry_rules.clone(),
            );
            self.auditor.set_rules(
                OperationType::RegistryDelete,
                self.config.registry_rules.clone(),
            );
        }
    }

    /// Set rules for a specific operation type (override config-derived rules).
    pub fn set_rules(&self, op_type: OperationType, rules: Vec<SecurityRule>) {
        self.auditor.set_rules(op_type, rules);
    }

    /// Initialize the audit log file with an explicit directory.
    ///
    /// Equivalent to Go's `initAuditLogFile()`.
    pub fn init_audit_log_file(&self, dir: &str) -> Result<(), String> {
        let logger = AuditLogger::new(AuditLogConfig {
            audit_log_dir: PathBuf::from(dir),
            enabled: true,
        })?;
        *self.audit_logger.write() = Some(logger);
        Ok(())
    }

    /// Cleanup all resources held by the security plugin.
    ///
    /// Equivalent to Go's `Cleanup()`.
    pub fn cleanup(&self) -> Result<(), String> {
        // Close audit log file。AuditLogger 无显式 close，Drop 负责收尾——
        // 一次性置 None 即可。原实现 if-let 持着 write guard 又嵌套 write()
        // 同一把锁（parking_lot 不可重入）→ audit_logger=Some 时 cleanup 必
        // 死锁；此前无调用方无测试触达，属潜伏地雷（测试首触即挂）。
        *self.audit_logger.write() = None;

        // Clean up auditor
        tracing::info!("[Security] Security plugin cleaned up");
        Ok(())
    }

    /// Reload configuration from the stored config path.
    ///
    /// Equivalent to Go's `ReloadConfig()`. Reads the config file, parses it
    /// into a new SecurityPluginConfig, then re-initializes all security layers
    /// (auditor rules, injection detector, command guard, credential scanner,
    /// DLP engine, SSRF guard, audit chain, audit logger).
    ///
    /// enabled 键诊断纪律（BUG-20261201-132 家族义务）：键缺席 = reload
    /// 增量语义（保持当前值，静默合理）；键在场但非布尔 = 用户可修复错误
    /// 状态 ≠ 缺席——WARN 可见，否则「写了 enabled:"false" 想关安全层却
    /// 没关且无线索」。行为面零变化（仍保持当前值，fail-safe 方向不变）。
    pub fn reload_config(&self) -> Result<(), String> {
        let path = self.config_path.read().clone();
        match path {
            Some(p) => {
                let config_path = Path::new(&p);
                if !config_path.exists() {
                    return Err(format!("config file not found: {}", p));
                }
                let data = nemesis_utils::fsutil::read_config_string(config_path)
                    .map_err(|e| format!("failed to read config: {}", e))?;
                let new_config: serde_json::Value = serde_json::from_str(&data)
                    .map_err(|e| format!("failed to parse config JSON: {}", e))?;

                // Extract updated configuration from the parsed JSON.
                // This mirrors Go's ReloadConfig which calls Init() with the new config.
                let security_obj = new_config
                    .as_object()
                    .ok_or_else(|| "config root is not a JSON object".to_string())?;

                // Extract security.enabled（错型 WARN 见 reload_bool_key）
                let enabled =
                    reload_bool_key(Some(security_obj), "security.enabled", self.config.enabled);

                // Extract layers configuration
                let layers = security_obj.get("layers").and_then(|v| v.as_object());

                let injection_enabled = reload_bool_key(
                    layers
                        .and_then(|l| l.get("injection"))
                        .and_then(|v| v.as_object()),
                    "security.layers.injection.enabled",
                    self.config.injection_enabled,
                );

                let command_guard_enabled = reload_bool_key(
                    layers
                        .and_then(|l| l.get("command_guard"))
                        .and_then(|v| v.as_object()),
                    "security.layers.command_guard.enabled",
                    self.config.command_guard_enabled,
                );

                let credential_enabled = reload_bool_key(
                    layers
                        .and_then(|l| l.get("credential"))
                        .and_then(|v| v.as_object()),
                    "security.layers.credential.enabled",
                    self.config.credential_enabled,
                );

                let dlp_enabled = reload_bool_key(
                    layers
                        .and_then(|l| l.get("dlp"))
                        .and_then(|v| v.as_object()),
                    "security.layers.dlp.enabled",
                    self.config.dlp_enabled,
                );

                // ── 死读取恢复区（用户指令：代码不得随便删，注释
                // 保留待讨论）───────────────────────────────────────────
                // CFG-05 曾删这三个「读后丢弃」块：层引擎构造期唯一生效，
                // reload 不重建层，这些读取只制造"已生效"假象。注释恢复
                // 保留；是否真删/或改造成真 reload 语义，待用户裁决。
                // let _injection_threshold = layers
                //     .and_then(|l| l.get("injection"))
                //     .and_then(|v| v.as_object())
                //     .and_then(|o| o.get("extra"))
                //     .and_then(|e| e.get("threshold"))
                //     .and_then(|v| v.as_f64());
                // let _dlp_action = layers
                //     .and_then(|l| l.get("dlp"))
                //     .and_then(|v| v.as_object())
                //     .and_then(|o| o.get("action"))
                //     .and_then(|v| v.as_str())
                //     .unwrap_or(&self.config.dlp_action)
                //     .to_string();
                // let _audit_chain_enabled = layers
                //     .and_then(|l| l.get("audit_chain"))
                //     .and_then(|v| v.as_object())
                //     .and_then(|o| o.get("enabled"))
                //     .and_then(|v| v.as_bool())
                //     .unwrap_or(self.config.audit_chain_enabled);
                // ── 死读取恢复区结束 ────────────────────────────────────

                let ssrf_enabled = reload_bool_key(
                    layers
                        .and_then(|l| l.get("ssrf"))
                        .and_then(|v| v.as_object()),
                    "security.layers.ssrf.enabled",
                    self.config.ssrf_enabled,
                );

                // Extract default_action
                let default_action = security_obj
                    .get("default_action")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&self.config.default_action)
                    .to_string();

                // Apply enabled state
                *self.enabled.write() = enabled;

                // Update auditor default action
                self.auditor.set_default_action(&default_action);

                // Re-register rules from the existing config
                // (rule content comes from the SecurityPluginConfig, which we
                // cannot mutate on self since it's not behind a lock. The rules
                // themselves are re-applied from the existing config.)
                self.register_rules();

                tracing::info!(
                    path = %p,
                    enabled = enabled,
                    injection = injection_enabled,
                    command_guard = command_guard_enabled,
                    credential = credential_enabled,
                    dlp = dlp_enabled,
                    ssrf = ssrf_enabled,
                    "[Security] Security config reloaded"
                );

                Ok(())
            }
            None => Err("no config path set, cannot reload".to_string()),
        }
    }

    /// Execute the 8-layer security pipeline.
    /// Returns (allowed, deny info). `DenyInfo` carries layer / policy /
    /// summary (original free text) / per-layer suggestion.
    pub fn execute(&self, invocation: &ToolInvocation) -> (bool, Option<DenyInfo>) {
        self.execute_inner(invocation, &std::cell::Cell::new(None))
    }

    /// 行动代理 （PLAN 凭条 `approval_ref` 契约字段）：同
    /// [`Self::execute`]，但多返回审批引用——ABAC 层 RequireApproval 经
    /// 交互审批管理器**人工批准**时 `Some(request_id)`（= 审批卡 id），
    /// 其余全分支（直通/规则表/免打扰/拒绝/无管理器）None。调用方
    /// （agent loop dispatch）把它注入工具 RequestContext，connector
    /// 工具写进 executed 凭条——「这张凭条背后是谁批的」可回查。
    pub fn execute_tracked(
        &self,
        invocation: &ToolInvocation,
    ) -> (bool, Option<DenyInfo>, Option<String>) {
        let slot = std::cell::Cell::new(None);
        let (allowed, deny) = self.execute_inner(invocation, &slot);
        (allowed, deny, slot.into_inner())
    }

    /// 单一管线体：`execute` / `execute_tracked` 共用；`approval_slot`
    /// 只在交互审批真实批准时被写入（见 [`Self::execute_tracked`]）。
    fn execute_inner(
        &self,
        invocation: &ToolInvocation,
        approval_slot: &std::cell::Cell<Option<String>>,
    ) -> (bool, Option<DenyInfo>) {
        if !*self.enabled.read() {
            return (true, None);
        }

        // op_type 裁决：metadata 显式投影（override_op_type slug，connector
        // 动态工具的 per-op 风险管线静态表无法感知）优先；slug 未知/缺失 =
        // 旧行为（静态表 lookup，未知名 fail-closed CRITICAL）。
        let op_type = invocation
            .metadata
            .get("override_op_type")
            .and_then(|slug| crate::types::operation_type_from_slug(slug))
            .unwrap_or_else(|| self.effective_tool_operation(&invocation.tool_name));

        let target = extract_target(&invocation.tool_name, &invocation.args);

        // Layer 1: Injection Detection
        if let Some(ref detector) = self.injection_detector {
            let result = detector.analyze_tool_input(&invocation.tool_name, &invocation.args);
            if result.is_injection {
                // Log to audit file
                self.log_audit_event(
                    "denied",
                    &op_type.to_string(),
                    &invocation.user,
                    &invocation.source,
                    &target,
                    &result.level.to_string(),
                    &format!("injection detected (score: {:.2})", result.score),
                    "injection_detector",
                    None,
                );
                return (
                    false,
                    Some(deny_info(
                        "injection",
                        "injection_detector",
                        format!(
                            "operation blocked: potential prompt injection detected (score: {:.2}, level: {})",
                            result.score, result.level
                        ),
                    )),
                );
            }
        }

        // Layer 2: Command Guard — 命中**升格强审批**（2026-12-04 拦截
        // 处置闭环批1，preexec/敏感读同款形态）：出厂守卫词表是防呆底线
        // 不是用户意志，命中不再硬拦——钉 force_approval（ABAC 非 Denied
        // 判定升格 RequireApproval：审批卡必到人 = 误报出路；无人值守窗
        // session allow-all 自动批准，审计归因 force_approval 可溯）。
        // 用户显式 deny 规则（ABAC）保持硬拦优先——force 升格只覆盖非
        // Denied 判定（evaluate_request 契约），自毁硬拦同样不受影响。
        let mut guard_force: Option<String> = None;
        if let Some(ref guard) = self.command_guard
            && matches!(
                op_type,
                OperationType::ProcessExec | OperationType::ProcessSpawn
            )
            && !target.is_empty()
            && let Err(e) = guard.check(&target)
        {
            let reason = format!("command guard: {}", e);
            self.log_audit_event(
                "warn",
                &op_type.to_string(),
                &invocation.user,
                &invocation.source,
                &target,
                "HIGH",
                &reason,
                "command_guard",
                None,
            );
            guard_force = Some(reason);
        }

        // pre-exec 脚本内容扫描。8 层只看 args——
        // 磁盘既有脚本的内容 exec 前零检查是盲区。命中不硬拦：把
        // force_approval 钉到请求上，ABAC 升格强制人工审批（误报出路，
        // 审批卡可放行）；文件缺失/二进制自然放行，`bash -c` 内联不受影响。
        let mut preexec_force: Option<String> = None;
        if let Some(ref scanner) = self.preexec
            && matches!(
                op_type,
                OperationType::ProcessExec | OperationType::ProcessSpawn
            )
            && !target.is_empty()
            && let Some(hit) = scanner.scan(&target)
        {
            let reason = format!(
                "pre-exec script scan: suspicious content in `{}` (score: {:.2}, level: {}, matched: {})",
                hit.script,
                hit.score,
                hit.level,
                hit.matched
                    .iter()
                    .take(3)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" | ")
            );
            self.log_audit_event(
                "warn",
                &op_type.to_string(),
                &invocation.user,
                &invocation.source,
                &target,
                "HIGH",
                &reason,
                "preexec_scan",
                None,
            );
            preexec_force = Some(reason);
        }

        // 敏感读名单（2026-11-20 批 4）：读族工具（FileRead）命中指令
        // 文件名单（AGENT.md/CLAUDE.md 等人格/行为定义，basename 精确
        // 匹配）→ 钉 force_approval——ABAC 升格 RequireApproval + 跳过
        // 「总是允许」规则表（审批卡必到人）。审批放行 = 误报出路（非
        // 硬拦）。exec 族脚本读（`cat AGENT.md`）天然不进本管线（用户
        // 明示豁免）；名单构造期唯一生效（热语义跟随 C5：安全规则不热载）。
        // 第二轮横扫补兜底（2026-11-20）：`hit(target)` ∪ `hit_in_args`
        // 恒双跑——target 通道覆盖 extract_target 有臂的静态工具；args 深
        // 扫通道覆盖动态注册 FileRead 工具（MCP 桥/WASM/connector，名字
        // 任意 → target 恒空）与自由文本多 token 形态（git
        // `-p -- AGENTS.md`）。
        let mut sensitive_force: Option<String> = None;
        if matches!(op_type, OperationType::FileRead) {
            let sensitive_hit = self
                .sensitive_read
                .hit(&target)
                .or_else(|| self.sensitive_read.hit_in_args(&invocation.args));
            if let Some(name) = sensitive_hit {
                let reason = format!(
                    "sensitive read: `{name}` matched the sensitive read list (`{target}`); human review required"
                );
                self.log_audit_event(
                    "warn",
                    &op_type.to_string(),
                    &invocation.user,
                    &invocation.source,
                    &target,
                    "HIGH",
                    &reason,
                    "sensitive_read",
                    None,
                );
                sensitive_force = Some(reason);
            }
        }

        // Layer 3: ABAC (Auditor)
        // 强审批合并：override_force_approval（connector op `confirm =
        // "required"` 声明）、命令守卫命中理由、preexec 命中理由、敏感读
        // 命中理由并存时都保留（审批卡多因展示）；四者皆缺 = None。
        let override_force = invocation
            .metadata
            .get("override_force_approval")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let mut force_parts: Vec<String> = Vec::new();
        for f in [guard_force, preexec_force, override_force, sensitive_force]
            .into_iter()
            .flatten()
        {
            force_parts.push(f);
        }
        let force_approval = (!force_parts.is_empty()).then(|| force_parts.join("; "));
        let req = OperationRequest {
            id: uuid::Uuid::new_v4().to_string(),
            op_type,
            danger_level: get_danger_level(op_type),
            user: invocation.user.clone(),
            source: invocation.source.clone(),
            target: target.clone(),
            timestamp: Some(chrono::Local::now()),
            approver: None,
            approved_at: None,
            denied_reason: None,
            force_approval,
        };
        // (b): 从 invocation metadata 提取审批来源上下文（loop 构造
        // invocation 时填入）——RequireApproval 时审批卡按它路由回发起
        // 对话（IM 通道）；缺键 = 空 ctx，管理器按现状处理。
        // approval_session_key（审批续执行）：重启补裁回灌路由
        // 键——随行进台账 payload，stale 卡裁决后按它把裁决消息送回原会话。
        let approval_ctx = crate::auditor::ApprovalContext {
            channel: invocation.source.clone(),
            chat_id: invocation
                .metadata
                .get("approval_chat_id")
                .cloned()
                .unwrap_or_default(),
            sender_id: invocation
                .metadata
                .get("approval_sender_id")
                .cloned()
                .unwrap_or_default(),
            session_key: invocation
                .metadata
                .get("approval_session_key")
                .cloned()
                .unwrap_or_default(),
            // 原始 args 透传——审批卡 diff 预览的数据源（preview 在
            // 挂起点生成，args 只在这里可）。
            tool_args: invocation.args.clone(),
            // 并行批审批聚合（第三层）：批号随行（loop 在构造
            // invocation 时对并行批工具调用填入）；缺键 = 串行路径单卡。
            batch_id: invocation
                .metadata
                .get("approval_batch_id")
                .cloned()
                .unwrap_or_default(),
        };
        let (allowed, err, approval_id) = self
            .auditor
            .request_permission_tracked(&req, Some(&approval_ctx));
        // 审批引用出槽：仅交互审批批准臂 Some（见 request_permission_tracked
        // 契约）；直通/规则表/免打扰/拒绝全 None，槽保持空。
        approval_slot.set(approval_id);
        if !allowed {
            // 拦截处置闭环批2：ask 桶（无管理器 RequireApproval 落错——
            // err = auditor 无管理器契约文案「approval required: ...」）
            // 以 warn 级告警：出厂姿态拦截面诚实可见（审批射程内的降档
            // 结果，不是高危硬拦）。硬 deny（用户显式规则/结构性死端）
            // 照旧按操作 danger 级。有管理器时 RequireApproval 阻塞等卡，
            // 拒绝臂 err 是拒绝理由且管理器侧已有 ApprovalDenied/Timeout
            // 告警——不走本臂的 ask 桶。
            let is_ask_surface = err
                .as_deref()
                .is_some_and(|e| e.contains("approval required"));
            self.log_audit_event(
                "denied",
                &op_type.to_string(),
                &invocation.user,
                &invocation.source,
                &target,
                &get_danger_level(op_type).to_string(),
                err.as_deref().unwrap_or("denied by policy"),
                "abac",
                is_ask_surface.then_some("warn"),
            );
            // auditor 的 err 是自由文本策略理由：summary/policy 都携带原文，
            // 缺失时回落固定文案（!allowed 但 err=None 的防御臂）。
            let abac_reason = err
                .clone()
                .unwrap_or_else(|| "denied by policy".to_string());
            return (false, Some(deny_info("abac", "abac", abac_reason)));
        }

        // Layer 4: Credential Scanner — depth-first over ALL string leaves.
        // previously only top-level string values were
        // scanned; nested payloads (multiedit `edits[].new_text`, headers
        // objects, arrays) skipped the scan entirely, and the ~20 credential
        // patterns with no DLP counterpart (EC/DSA/PGP private-key headers,
        // SendGrid, Slack webhook, bare Bearer, npm token, …) made it a
        // double miss. injection and DLP both recurse; so does now.
        if let Some(ref scanner) = self.credential_scanner
            && let Some(result) = scan_credentials_in_value(scanner, &invocation.args)
        {
            self.log_audit_event(
                "denied",
                &op_type.to_string(),
                &invocation.user,
                &invocation.source,
                &target,
                "CRITICAL",
                &format!("credential leak: {}", result.summary),
                "credential_scanner",
                None,
            );
            return (
                false,
                Some(deny_info(
                    "credential",
                    "credential_scanner",
                    format!(
                        "operation blocked: potential credential leak detected ({})",
                        result.summary
                    ),
                )),
            );
        }

        // Layer 5: DLP — confidence-aware + direction-aware.
        // Only block on genuine exfiltration: an outbound operation carrying a
        // High/Medium-confidence match (`result.should_block`). Low-confidence
        // matches (phone/ip/email on arbitrary web content) and inbound local
        // writes (write_file saving a scraped page) are audited as warnings but
        // never block. This fixes the false positives that broke web-scraping
        // (e.g. a Chinese ICP filing number 11010802047360 read as a phone).
        if let Some(ref engine) = self.dlp_engine {
            let result = engine.scan_tool_input(&invocation.tool_name, &invocation.args);
            if result.has_matches {
                let inbound_storage =
                    matches!(op_type, OperationType::FileWrite | OperationType::DirCreate);
                // `result.should_block` is true for High/Medium-confidence matches,
                // and also Low when low_confidence_action="block".
                //
                // Direction-aware inbound safety valve: when writing data *locally*
                // (write_file saving a scraped page), Low-confidence matches never
                // block — so a page footer whose filing number trips phone/ip
                // doesn't break the scrape. High/Medium genuine secrets (keys,
                // cards, SSN) still block inbound writes. Set dlp.inbound_action
                // ="block" to also block Low matches on inbound writes.
                let mut block = result.should_block;
                if block && inbound_storage && self.config.dlp_inbound_action != "block" {
                    block = result.matches.iter().any(|m| {
                        m.effective_action == "block" && m.confidence != DlpConfidence::Low
                    });
                }
                if block {
                    let detail = dlp_match_detail(&result.matches);
                    self.log_audit_event(
                        "denied",
                        &op_type.to_string(),
                        &invocation.user,
                        &invocation.source,
                        &target,
                        "HIGH",
                        &format!("DLP: {} | matches: {}", result.summary, detail),
                        "dlp_engine",
                        None,
                    );
                    return (
                        false,
                        Some(deny_info(
                            "dlp",
                            "dlp_engine",
                            format!(
                                "operation blocked by DLP: sensitive data detected ({}; matches: {})",
                                result.summary, detail
                            ),
                        )),
                    );
                }
                // Non-blocking match (low-confidence or inbound write): audit as warning.
                self.log_audit_event(
                    "allowed",
                    &op_type.to_string(),
                    &invocation.user,
                    &invocation.source,
                    &target,
                    "MEDIUM",
                    &format!(
                        "DLP (non-blocking): {} | matches: {}",
                        result.summary,
                        dlp_match_detail(&result.matches)
                    ),
                    "dlp_engine",
                    None,
                );
            }
        }

        // Layer 6: SSRF Guard
        if let Some(ref guard) = self.ssrf_guard {
            let url = extract_url(&invocation.tool_name, &invocation.args);
            if !url.is_empty()
                && let Err(e) = guard.validate_url(&url)
            {
                self.log_audit_event(
                    "denied",
                    &op_type.to_string(),
                    &invocation.user,
                    &invocation.source,
                    &url,
                    "HIGH",
                    &format!("SSRF: {}", e),
                    "ssrf_guard",
                    None,
                );
                return (
                    false,
                    Some(deny_info(
                        "ssrf",
                        "ssrf_guard",
                        format!("operation blocked by SSRF guard: {}", e),
                    )),
                );
            }
        }

        // Layer 7: Virus Scanner
        // Extract file paths/content and actually scan them.
        // Mirrors Go's `p.scanChain.ScanToolInvocation(ctx, invocation.ToolName, invocation.Args)`.
        //
        // Use block_in_place to avoid panicking when called from a tokio async context.
        // This yields the current tokio worker thread so blocking is safe.
        //
        // `scanner` feature 关 = 本层整块裁掉（诚实短路）：放行一切，无扫描；
        // 语义注记在构造函数的 WARN（非静默），第 8 层审计链照常记录。
        #[cfg(feature = "scanner")]
        {
            let scan_chain = self.scan_chain.clone();
            let tool_name = invocation.tool_name.clone();
            let args = invocation.args.clone();
            let user = invocation.user.clone();
            let source = invocation.source.clone();

            let scan_result: Option<(bool, Option<DenyInfo>)> = tokio::task::block_in_place(|| {
                let rt = tokio::runtime::Handle::current();
                let chain = rt.block_on(scan_chain.read());
                if !chain.is_enabled() || chain.engine_count() == 0 {
                    return None;
                }

                // Extract file paths for scanning
                let paths = chain.extract_paths_from_args(&tool_name, &args);

                if !paths.is_empty() {
                    tracing::debug!(
                        tool = %tool_name,
                        paths = ?paths,
                        "[Scanner] Layer 7: scanning extracted paths"
                    );
                    for file_path in &paths {
                        let path = std::path::Path::new(file_path);
                        let result = rt.block_on(chain.scan_file(path));
                        if result.blocked {
                            return Some((
                                false,
                                Some(deny_info(
                                    "virus",
                                    "virus_scanner",
                                    format!(
                                        "operation blocked by virus scanner: threat detected in {} (engine: {})",
                                        file_path, result.engine
                                    ),
                                )),
                            ));
                        }
                    }
                }

                // Scan content in tool arguments (check multiple content fields)
                // new_text 在列——edit_file 待写内容是顶层
                // new_text（edit.rs schema required 键，execute 落
                // tokio::fs:write），缺键 = edit_file 写盘内容完全绕过病毒
                // 扫描（write_file/multiedit 拦得住的 edit_file 拦不住；
                // 同族漂移在扫描面复发）。old_text 刻意不扫
                // ——它是待删除文本（须已存在于文件中），拦截其删除是反向
                // 语义。
                // BUG-20261107-009：script 在列——run_script 待执行脚本是
                // 顶层 script 键（exec.rs schema required 键，spawn 直接执行），
                // 缺键 = run_script 脚本内容完全绕过病毒扫描（exec 拦得住的
                // 路径 token 与脚本本体都拦不住；BUG-20261029-171/20261102-310
                // 同族漂移在扫描面第三次复发）。old_text 类比：无「待删除键」
                // 在此不适用——script 是唯一待执行载荷。
                // BUG-20261127-044：command 在列——exec 族（shell.rs/
                // async_shell.rs schema required 键都是 command）与 cron/
                // background_start 的待执行载荷是顶层 command 键，缺键 = 命令
                // 本体完全绕过病毒扫描（run_script 的 script 拦得住、exec 的
                // command 拦不住）；零路径 token 的内联载荷形态连
                // extract_paths 路径臂都不进。cron 臂先例：scan_tool_invocation
                // 的 cron 分支本来就内容扫 command。pre-exec 启发式扫描
                // （本文件上方）只强制审批不拦，不构成替代。
                for content_key in &[
                    "content", "data", "body", "html", "new_text", "script", "command",
                ] {
                    if let Some(content) = args.get(*content_key).and_then(|v| v.as_str())
                        && !content.is_empty()
                    {
                        let result = rt.block_on(chain.scan_content(content.as_bytes()));
                        if result.blocked {
                            return Some((
                                false,
                                Some(deny_info(
                                    "virus",
                                    "virus_scanner",
                                    format!(
                                        "operation blocked by virus scanner: threat detected in {} (engine: {})",
                                        content_key, result.engine
                                    ),
                                )),
                            ));
                        }
                    }
                }

                // multiedit 待写内容内嵌 edits[].new_text
                // （顶层无 content/data/body/html 键，上方键循环取不到）——
                // 缺此段 = multiedit 写盘内容完全绕过病毒扫描（write_file
                // 拦得住的 multiedit 拦不住； 同族漂移在
                // 扫描面复发）。逐条扫，命中即拦。
                if tool_name == "multiedit"
                    && let Some(edits) = args.get("edits").and_then(|v| v.as_array())
                {
                    for edit in edits {
                        if let Some(new_text) = edit.get("new_text").and_then(|v| v.as_str())
                            && !new_text.is_empty()
                        {
                            let result = rt.block_on(chain.scan_content(new_text.as_bytes()));
                            if result.blocked {
                                return Some((
                                    false,
                                    Some(deny_info(
                                        "virus",
                                        "virus_scanner",
                                        format!(
                                            "operation blocked by virus scanner: threat detected in multiedit new_text (engine: {})",
                                            result.engine
                                        ),
                                    )),
                                ));
                            }
                        }
                    }
                }

                None
            });

            if let Some((blocked, reason)) = scan_result
                && !blocked
            {
                // Log the denial
                let target = extract_target(&tool_name, &args);
                if let Some(reason_info) = &reason {
                    self.log_audit_event(
                        "denied",
                        &op_type.to_string(),
                        &user,
                        &source,
                        &target,
                        "CRITICAL",
                        &reason_info.summary,
                        "virus_scanner",
                        None,
                    );
                }
                return (false, reason);
            }
        }

        // Layer 8: Audit Chain
        if let Some(ref chain) = self.audit_chain {
            chain.append_observed(
                &op_type.to_string(),
                &invocation.tool_name,
                &invocation.user,
                &invocation.source,
                &target,
                "allowed",
                "passed all security layers",
            );
        }

        // Log allowed event（CFG-05：`log_all_operations=false` 时只记拦截
        // /告警事件，不记常规放行；默认 true = 旧行为）。
        if self.config.log_all_operations {
            self.log_audit_event(
                "allowed",
                &op_type.to_string(),
                &invocation.user,
                &invocation.source,
                &target,
                &get_danger_level(op_type).to_string(),
                "passed all security layers",
                "pipeline",
                None,
            );
        }

        (true, None)
    }

    /// Log an audit event to the file-based audit logger.
    ///
    /// `alert_level`：告警级别覆盖（拦截处置闭环批2）——`None` = 按操作
    /// `danger` 解析（旧形态）；`Some("warn")` = ABAC ask 桶（无管理器
    /// RequireApproval 落错）降为 warn 级（出厂姿态拦截面全量可观测，
    /// 不谎报高危拦截）。只影响告警流级别；审计文件的 `danger` 字段
    /// 语义不变（操作风险级别）。
    fn log_audit_event(
        &self,
        decision: &str,
        operation: &str,
        user: &str,
        source: &str,
        target: &str,
        danger: &str,
        reason: &str,
        policy: &str,
        alert_level: Option<&str>,
    ) {
        {
            let mut guard = self.audit_logger.write();
            if let Some(ref mut logger) = *guard {
                let event_id = format!("evt-{}", uuid::Uuid::new_v4());
                logger.log_event(
                    &event_id, decision, operation, user, source, target, danger, reason, policy,
                );
            }
        }
        // #53 安全事件流（W3 批一）：denied 漏斗是 ①–⑦ 层拦截的单一汇聚
        // 点——观测者形态只多发一份告警事件，不动拦截语义。管线事件无会话
        // 语境（session_key 空）。级别：alert_level 覆盖优先（批2 ask 桶
        // =warn），缺省按操作 danger 解析。
        if decision == "denied" {
            crate::alert::emit(
                crate::alert::AlertKind::PipelineIntercept,
                crate::alert::AlertLevel::parse(alert_level.unwrap_or(danger))
                    .unwrap_or(crate::alert::AlertLevel::Medium),
                "",
                operation,
                format!("{policy}: {reason}"),
            );
        }
    }

    // -----------------------------------------------------------------------
    // Accessor methods
    // -----------------------------------------------------------------------

    /// Get the auditor reference.
    pub fn auditor(&self) -> Arc<SecurityAuditor> {
        Arc::clone(&self.auditor)
    }

    /// 存取（用户裁决）：guardian（LLM judge）自身故障时的
    /// 姿态开关。空串 = 未配置（保持旧行为：Err 落空放行）；"allow"/"ask"/
    /// "deny" 显式生效。security_setup 按裸 JSON 键注入。
    pub fn set_guardian_failure_policy(&self, policy: &str) {
        *self.guardian_failure_policy.write() = policy.trim().to_lowercase();
    }

    pub fn guardian_failure_policy(&self) -> String {
        self.guardian_failure_policy.read().clone()
    }

    /// 注入 pre-exec 扫描的相对脚本路径解析根
    /// （workspace root，security_setup 构造期调用；与 保护路径同源）。
    /// 未注入 = 相对路径不解析（诚实降级，绝对路径仍覆盖）。
    pub fn set_preexec_workspace_root(&self, root: &str) {
        if let Some(ref scanner) = self.preexec {
            scanner.set_workspace_root(root);
        }
    }

    /// 覆盖面开关存取（无上下文 LLM 命令审计）。空串 = 未配置
    /// = off。装配点（gateway set_judge）与消费点（agent loop
    /// `guardian_should_review`）同读此值——统一定义。
    pub fn set_guardian_mode(&self, mode: &str) {
        *self.guardian_mode.write() = mode.trim().to_lowercase();
    }

    pub fn guardian_mode(&self) -> String {
        self.guardian_mode.read().clone()
    }

    /// Returns true if the tool maps to a HIGH-danger operation
    /// (`guardian_mode=high` 扩覆盖面用；口径与 `is_critical_tool` 同源——
    /// tool_to_operation + get_danger_level）。
    pub fn is_high_tool(&self, tool_name: &str) -> bool {
        match tool_to_operation(tool_name) {
            Some(op) => get_danger_level(op).to_string() == "HIGH",
            None => false,
        }
    }

    /// Tool 的管线危级标签（"LOW"/"MEDIUM"/"HIGH"/"CRITICAL"；未知名工具
    /// fail-closed 返回 "CRITICAL"——与 [`Self::effective_tool_operation`]
    /// 同口径）。喂给 JudgeRequest.risk_level——LLM 只拿命令 + 危级元数据，
    /// 无任何任务上下文。
    pub fn tool_danger_level(&self, tool_name: &str) -> String {
        get_danger_level(self.effective_tool_operation(tool_name)).to_string()
    }

    /// Guardian 审计覆盖裁决（单一决策点）：该工具调用是否应
    /// 进 LLM 审计。agent loop 消费端唯一入口——mode 语义集中在此，不散落。
    ///
    /// - `off` / 空串 / 未知值 → false（judge 本就不该被装配，双保险）。
    /// - `critical` → CRITICAL 级工具全审（现状行为：每条 exec/kill 等）。
    /// - `high` → HIGH+CRITICAL 级工具先过破坏形态预筛词表
    ///   （`guardian::destructive_shaped`，宽松高召回控成本；词表未命中
    ///   不进 LLM）。注意：high 模式下普通 exec（`ls -la`）不进 LLM——
    ///   该模式的哲学是「审破坏形态」而非「审全部 CRITICAL」，规则层
    ///   （8 层管线）始终是地板，预筛只影响语义增益层。
    pub fn guardian_should_review(&self, tool_name: &str, args_json: &str) -> bool {
        self.guardian_should_review_with_danger(
            tool_name,
            args_json,
            &self.tool_danger_level(tool_name),
        )
    }

    /// [`Self::guardian_should_review`] 的 override-aware 变体：危级由调用方
    /// 传入（connector 动态工具的 per-op 危级无法从静态表解析，dispatch 侧
    /// 按 metadata override slug 计算）。`critical` 模式按危级是否为
    /// CRITICAL 裁决，`high` 模式按 HIGH+CRITICAL——与静态路径
    /// （is_critical_tool/is_high_tool + tool_danger_level）完全同口径。
    pub fn guardian_should_review_with_danger(
        &self,
        tool_name: &str,
        args_json: &str,
        danger: &str,
    ) -> bool {
        let critical = danger == "CRITICAL";
        match self.guardian_mode.read().trim().to_lowercase().as_str() {
            "critical" => critical,
            "high" => {
                (critical || danger == "HIGH")
                    && crate::guardian::destructive_shaped(tool_name, args_json)
            }
            _ => false,
        }
    }

    /// Get the injection detector (for testing).
    pub fn injection_detector(&self) -> Option<&InjectionDetector> {
        self.injection_detector.as_ref()
    }

    /// Get the command guard (for testing).
    pub fn command_guard(&self) -> Option<&CommandGuard> {
        self.command_guard.as_ref()
    }

    /// Get the credential scanner (for testing).
    pub fn credential_scanner(&self) -> Option<&CredentialScanner> {
        self.credential_scanner.as_ref()
    }

    /// Get the DLP engine (for testing).
    pub fn dlp_engine(&self) -> Option<&DlpEngine> {
        self.dlp_engine.as_ref()
    }

    /// ①：exec/exec_async/background_start
    /// 执行前脚本内容扫描。8 层管线只看入参，磁盘上预先存在的脚本（用户
    /// 创建 / web_fetch 下载 / git clone）被 exec 执行时内容零检查——本入口
    /// 补上该盲区（详见 `shell_bleed` 模块头）。`args_json` = 工具调用完整
    /// 参数（取 `command` 与基目录字段：`cwd`，exec_async 用
    /// `working_dir`，后者作缺位回退）；无 command = `None`。
    ///
    /// `default_base` = 执行端缺省工作目录（BUG-20261127-040）：exec 族
    /// 工具 execute 端 args 无 `cwd`/`working_dir` 时锚 **workspace root**
    /// （`ExecTool`/`ExecAsyncTool`/`BackgroundStartTool` 三处
    /// `.unwrap_or(&self.workspace)` 同源），调用方（tool_dispatch）必须传
    /// 同一落点——旧实现缺位回退**进程 CWD**，gateway CWD ≠ 工作区 →
    /// 相对路径脚本 metadata 在 CWD 下找不到 → skipped「不可访问」→ 内容
    /// 零扫描，而脚本实际在 workspace 下执行（扫描面与执行面不同源的
    /// 系统性漏扫）。不再内置 CWD 回退。
    pub fn pre_exec_script_scan(
        &self,
        args_json: &str,
        default_base: &std::path::Path,
    ) -> Option<crate::shell_bleed::ScriptScanOutcome> {
        let args: serde_json::Value = serde_json::from_str(args_json).ok()?;
        let command = args.get("command")?.as_str()?;
        let base = args
            .get("cwd")
            .or_else(|| args.get("working_dir"))
            .and_then(|c| c.as_str())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| default_base.to_path_buf());
        Some(crate::shell_bleed::scan_scripts_for_exec(
            command,
            &base,
            self.credential_scanner(),
        ))
    }

    /// Get the SSRF guard (for testing).
    pub fn ssrf_guard(&self) -> Option<&SsrfGuard> {
        self.ssrf_guard.as_ref()
    }

    /// Get the audit chain (for testing).
    pub fn audit_chain(&self) -> Option<&AuditChain> {
        self.audit_chain.as_ref()
    }

    /// 非工具管线的直接审计记账入口——rewind force 等
    /// 强恢复动作不经 `execute()` 八层管线（没有 ToolInvocation），但需要
    /// 落审计链台账（Merkle append-only，不可篡改；tracing 日志轮转即失，
    /// 不算「留痕」）。返回 `None` = 审计链未启用（默认）**或追加失败**
    /// （失败分支已在 [`AuditChain::append_or_observe`] 单点 warn + 降级
    /// 登记 `audit_chain`，调用方 debug 兜底保持原语义）。调用方保留
    /// tracing warn/debug 作为兜底可见性。
    pub fn append_direct_audit_event(
        &self,
        operation: &str,
        tool_name: &str,
        user: &str,
        source: &str,
        target: &str,
        decision: &str,
        reason: &str,
    ) -> Option<crate::integrity::AuditEvent> {
        self.audit_chain.as_ref()?.append_or_observe(
            operation, tool_name, user, source, target, decision, reason, None,
        )
    }

    /// Get the shared scan chain.
    #[cfg(feature = "scanner")]
    pub fn scan_chain(&self) -> SharedScanChain {
        Arc::clone(&self.scan_chain)
    }

    /// Stop all scanner engines (kills clamd via Manager → Daemon → child.kill).
    /// Call on gateway shutdown so the clamd child doesn't orphan.
    #[cfg(feature = "scanner")]
    pub async fn stop_scanner(&self) {
        let chain = self.scan_chain.read().await;
        chain.stop().await;
    }

    /// Initialize the scan chain with a real scanner engine.
    ///
    /// Equivalent to Go's `initScannerChain()`.
    #[cfg(feature = "scanner")]
    pub fn init_scanner_chain(&self, enabled: bool) {
        let chain = self.scan_chain.blocking_write();
        chain.set_enabled(enabled);
        if enabled {
            tracing::info!("[Scanner] Scanner chain initialized and enabled");
        }
    }

    /// Initialize the scanner chain from a full scanner config.
    ///
    /// Equivalent to Go's `initScannerChain()` in plugin.go which calls
    /// `LoadFromConfig()` + `chain.Start()`.
    ///
    /// This clears any stub engines, loads engines from the config,
    /// starts them (which launches clamd daemon via Manager), and enables the chain.
    #[cfg(feature = "scanner")]
    pub async fn init_scanner_from_config(&self, full_config: &crate::scanner::ScannerFullConfig) {
        let mut chain = self.scan_chain.write().await;

        // Clear default stub engines
        chain.clear_engines();

        // Load engines from config
        chain.load_from_full_config(full_config);

        if chain.engine_count() == 0 {
            tracing::warn!(
                "[Scanner] No scanner engines loaded from config, scanner chain remains disabled"
            );
            return;
        }

        // Start all engines (this launches clamd daemon via Manager for ClamAV)
        chain.start().await;

        chain.set_enabled(true);
        tracing::info!(
            engine_count = chain.engine_count(),
            "[Scanner] Scanner chain initialized and enabled from config"
        );
    }

    /// Async scan a tool invocation for threats using the scan chain.
    ///
    /// Returns true if a threat was detected.
    #[cfg(feature = "scanner")]
    pub async fn scan_invocation(&self, tool_name: &str, args: &str) -> bool {
        let chain = self.scan_chain.read().await;
        let args_value: serde_json::Value = serde_json::from_str(args).unwrap_or_default();
        let (allowed, _error) = chain.scan_tool_invocation(tool_name, &args_value).await;
        !allowed
    }

    /// Get the audit logger (for testing).
    pub fn audit_logger(&self) -> Option<AuditLogger> {
        // Note: AuditLogger doesn't implement Clone, so we return None here
        // but the actual log writing is done through internal write lock
        None
    }

    /// Check if enabled.
    pub fn is_enabled(&self) -> bool {
        *self.enabled.read()
    }

    /// Set enabled state.
    pub fn set_enabled(&self, enabled: bool) {
        *self.enabled.write() = enabled;
    }

    /// Get the config path.
    pub fn config_path(&self) -> Option<String> {
        self.config_path.read().clone()
    }
}

#[cfg(all(test, feature = "scanner"))]
mod cov_tests;
#[cfg(test)]
mod tests;
