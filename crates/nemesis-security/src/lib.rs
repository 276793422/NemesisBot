//! NemesisBot - Security Module
//!
//! 8-layer security pipeline:
//! 1. Injection Detection
//! 2. Command Guard
//! 3. ABAC (Auditor)
//! 4. Credential Scanner
//! 5. DLP (Data Loss Prevention)
//! 6. SSRF Guard
//! 7. Virus Scanner
//! 8. Audit Chain (Merkle integrity)
//!
//! Additional subsystems:
//! - Signature verification (Ed25519 / hash-based)
//! - Approval workflow for human authorisation
//! - Audit logging (file-persisted)
//! - Merkle tree for proof generation/verification
//! - ClamAV virus scanner integration

// 告警事件类型面（批 0 编译裁剪 2026-12-06 提取）：单一真相源，真实现
// 与 shim 共享。security/compliance 任一开即编译（见 alert 三态注释）。
#[cfg(any(feature = "security", feature = "compliance"))]
pub mod alert_types;
// 安全告警事件流三态（批 0 编译裁剪 2026-12-06）：
// - 真：W1-W6 增强包与 8 层底座同在（默认形态）；
// - shim：恰好只开一个 feature——恒静默顶替，类型面零漂移，8 层核心
//   emit 点（pipeline/integrity）与增强模块 emit 点零织入；
// - 缺席：双关（emit 点所属模块同缺席）。
#[cfg(all(feature = "security", feature = "compliance"))]
pub mod alert;
#[cfg(any(feature = "security", feature = "compliance"))]
#[cfg(not(all(feature = "security", feature = "compliance")))]
#[path = "alert_stub.rs"]
pub mod alert;
#[cfg(feature = "security")]
pub mod approval;
#[cfg(feature = "security")]
pub mod approval_auto;
#[cfg(feature = "security")]
pub mod approval_rules;
#[cfg(feature = "security")]
pub mod audit_log;
#[cfg(feature = "security")]
pub mod auditor;
/// #12 环境基线核查（W3 批二 2026-12-05）：五族检查 + 报告落盘 +
/// WARN 接入 #53 事件流。沙盒探针经 Option 闭包注入（不依赖
/// nemesis-sandbox——customize 明文「不建强制依赖」）。
/// compliance feature 门控（批 0 编译裁剪）：W1-W6 增强包射程。
#[cfg(feature = "compliance")]
pub mod baseline;
/// #54 AEBA 行为统计基线（W5 2026-12-05）：审计链 → 7 天滚动基线
///（频率/类型/失败率三维）→ 阈值偏离检测 → #53 事件流 + 报告落盘。
/// 纯观测面（不拦截不改动）；user 切片参数预留给 #55 UEBA。
/// compliance feature 门控（批 0 编译裁剪）：W1-W6 增强包射程。
#[cfg(feature = "compliance")]
pub mod behavior;
#[cfg(feature = "scanner")]
pub mod clamav;
#[cfg(feature = "security")]
pub mod classifier;
#[cfg(feature = "security")]
pub mod command;
#[cfg(feature = "security")]
pub mod command_arity;
/// #17/#18/#19 内容安全三件套（W6 2026-12-05）：出站文本合规审查适配器
/// （规范化审核接口 + HTTP 适配器 + 本地词表兜底 + 分类代答模板）。默认关
/// （config.security.json `content_safety` 段，endpoint 非空或配词表才启用）。
/// compliance feature 门控（批 0 编译裁剪）：W1-W6 增强包射程（原挂
/// security cfg，随批 0 改挂——实现零依赖 security 基础设施，两态皆活）。
#[cfg(feature = "compliance")]
pub mod content_safety;
#[cfg(feature = "security")]
pub mod credential;
pub mod credential_auto;
#[cfg(feature = "security")]
pub mod dlp;
#[cfg(feature = "security")]
pub mod editor_access;
/// #13 模型端点健康（W3 批二 2026-12-05）：LLM 主通道调用出口失败率
/// 环形计数 + 突增告警（只报不切）。埋点单点在 nemesis-agent
/// chat_call_bounded（security feature 门控）。
/// compliance feature 门控（批 0 编译裁剪）：W1-W6 增强包射程（原挂
/// security cfg，随批 0 改挂——依赖 alert 三态，compliance-only 组合
/// 走 shim）。
#[cfg(feature = "compliance")]
pub mod endpoint_health;
/// #32 可验证执行体凭据（W4 2026-12-05）：gateway spawn executor 子进程时
/// 注入短效 Ed25519 JWS 令牌 + 验证公钥 env，子进程 spawn 时刻验签 +
/// claims 全查（sub/aud/exp/jti/workspace 绑定），fail-closed。密钥形态 =
/// 网关进程内临时钥（不持久化——诚实边界见模块文档）。
/// compliance feature 门控（批 0 编译裁剪）：W1-W6 增强包射程（原挂
/// security cfg，随批 0 改挂）。
#[cfg(feature = "compliance")]
pub mod executor_credential;
#[cfg(feature = "security")]
pub mod guardian;
#[cfg(feature = "security")]
pub mod injection;
#[cfg(feature = "security")]
pub mod integrity;
#[cfg(feature = "security")]
pub mod matcher;
#[cfg(feature = "security")]
pub mod merkle;
#[cfg(feature = "security")]
pub mod middleware;
/// #50 出侧语义风险审查（W5 2026-12-05）：guardian 出侧版——final
/// response 交付前过一次 LLM 审查（small_model 杂务通道），检测编码泄密/
/// 规避式泄露/社工促成三类语义风险。默认关
/// （config.security.json `output_semantic_review: true` 开启）。
/// compliance feature 门控（批 0 编译裁剪）：W1-W6 增强包射程（原挂
/// security cfg，随批 0 改挂——实现零依赖 security 基础设施）。
#[cfg(feature = "compliance")]
pub mod output_review;
#[cfg(feature = "security")]
pub mod pipeline;
/// #41 漂移升格引擎（W5）：纯函数（drift_level/should_require_approval/
/// 阈值常量）compliance-only 即活；drift_escalation_gate 深依赖
/// auditor/pipeline（函数级挂 security cfg）——compliance-only 组合下
/// 模块只剩纯函数面（计划 §批 0 定稿语义）。
#[cfg(feature = "compliance")]
pub mod policy_engine;
#[cfg(feature = "security")]
pub mod preexec;
#[cfg(feature = "security")]
pub mod preinstall;
#[cfg(feature = "security")]
pub mod resolver;
#[cfg(feature = "scanner")]
pub mod scanner;
#[cfg(feature = "security")]
pub mod sensitive_read;
#[cfg(feature = "security")]
pub mod session_allow_all;
#[cfg(feature = "security")]
pub mod shell_bleed;
pub mod signature;
#[cfg(feature = "security")]
pub mod ssrf;
#[cfg(feature = "security")]
#[cfg(feature = "security")]
pub mod types;
#[cfg(feature = "security")]
pub mod vault;

#[cfg(any(feature = "security", feature = "compliance"))]
pub use alert::{AlertDigest, AlertKind, AlertLevel, SecurityAlertEvent};
#[cfg(feature = "security")]
pub use approval::{ApprovalManager, ApprovalRequest, ApprovalStatus, MultiProcessApprovalManager};
#[cfg(feature = "security")]
pub use audit_log::AuditLogger;
#[cfg(feature = "security")]
pub use auditor::SecurityAuditor;
#[cfg(feature = "security")]
pub use auditor::{AuditEvent, AuditFilter, AuditorConfig, OperationRequest};
#[cfg(feature = "security")]
pub use auditor::{
    DEFAULT_DENY_PATTERNS, get_audit_log, get_global_auditor, init_global_auditor,
    monitor_security_status,
};
#[cfg(feature = "security")]
pub use classifier::Classifier;
#[cfg(feature = "security")]
pub use matcher::{match_command_pattern, match_domain_pattern, match_pattern};
#[cfg(feature = "security")]
pub use merkle::MerkleTree;
#[cfg(feature = "security")]
pub use middleware::{
    BatchOperationRequest, DirEntry, FileMetadata, HttpRequest, HttpResponse, PermissionPreset,
    ProcessOutput, SecureFileWrapper, SecureHardwareWrapper, SecureNetworkWrapper,
    SecureProcessWrapper, SecurityMiddleware, create_agent_permission, create_cli_permission,
    create_web_permission,
};
#[cfg(feature = "security")]
pub use pipeline::SecurityPlugin;
#[cfg(feature = "scanner")]
pub use scanner::{
    DB_STATUS_MISSING, DB_STATUS_READY, DB_STATUS_STALE, DatabaseStatus, EngineInfo,
    ExtensionRules, INSTALL_STATUS_FAILED, INSTALL_STATUS_INSTALLED, INSTALL_STATUS_PENDING,
    ScanChain, ScanChainConfig, ScanChainResult, ScanEngine, ScanResult, ScannerEngineConfig,
    ScannerFullConfig, SharedScanChain, StubScanner, VirusScanner, available_engines,
    create_engine, shared_scan_chain,
};
#[cfg(feature = "security")]
pub use session_allow_all::SessionAllowAllState;
pub use signature::{
    Config as SignatureConfig, KeyPair, SignatureVerifier, TrustLevel, TrustStore, TrustedKey,
    VerificationResult, Verifier, compute_fingerprint, export_public_key, generate_key_pair,
    import_public_key, sign_content_hex, sign_file, sign_skill, verify_file_with_key,
    verify_signature_ed25519,
};
#[cfg(feature = "security")]
pub use types::*;

// (BUG-20261126-083) 测试代码独立文件纪律：原内联 `mod test_capture_sync { … }`
// 带 pub(crate) 头逃逸 check-inline-tests 旧正则，随门禁加固一并迁独立文件。
#[cfg(test)]
pub(crate) mod test_capture_sync;
