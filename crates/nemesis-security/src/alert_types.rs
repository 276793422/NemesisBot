//! 告警事件类型面（批 0 编译裁剪 2026-12-06 从 alert.rs 提取）。
//!
//! 提取原因：alert 模块是三态（真实现 / no-op shim / 缺席），类型是
//! emit 签名的组成部分——真实现与 shim 都从这里 re-export，保证
//! `crate::alert::AlertKind` 等消费路径在两态下逐字节一致（单一真相源，
//! 防类型双份漂移）。纯数据 + 纯函数，零行为。
//!
//! cfg 表达式：`security` 或 `compliance` 任一开启时编译——security 开
//! 且 compliance 关的组合下 pipeline/integrity 的 emit 点（走 shim）仍需
//! 这些类型；全裁态模块缺席。

/// 告警级别（与安全四档风险级别同词表；`PartialOrd` 按声明序 = 严重度序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AlertLevel {
    Low,
    Medium,
    High,
    Critical,
}

impl AlertLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            AlertLevel::Low => "low",
            AlertLevel::Medium => "medium",
            AlertLevel::High => "high",
            AlertLevel::Critical => "critical",
        }
    }

    /// 解析（规则 JSON 匹配用小写；安全管线 danger 字段用大写——两者都收）。
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "low" => Some(AlertLevel::Low),
            "medium" | "warn" => Some(AlertLevel::Medium),
            "high" => Some(AlertLevel::High),
            "critical" => Some(AlertLevel::Critical),
            _ => None,
        }
    }
}

/// 事件类型枚举（批一定稿；批二 #12/#13 的两个变体为**预留注册位**——
/// 枚举先行只扩不改，路由器零变更，见计划 §九.6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertKind {
    /// 安全管线拦截（①–⑦层 deny 漏斗 = `log_audit_event`）。
    PipelineIntercept,
    /// 出站复扫/聊天面脱敏命中（审计链台账 `append_direct_audit_event`）。
    OutboundRescanHit,
    /// 审批拒绝（Web/Channel ApprovalManager）。
    ApprovalDenied,
    /// 审批超时自动拒绝。
    ApprovalTimeout,
    /// 循环治理熔断/硬停（turn_guard 终级停车）。
    LoopGovernance,
    /// 急停触发。
    EstopTriggered,
    /// 急停释放。
    EstopReleased,
    /// 记忆投毒隔离入区（W2 #47）。
    MemoryQuarantine,
    /// MCP 装前扫描风险（W2 #14，非 Allow 裁决）。
    McpPreinstallRisk,
    /// 审计链验证失败（篡改信号，CRITICAL）。
    ChainVerifyFailed,
    /// 批二 #12 预留：环境基线偏离。
    BaselineDrift,
    /// 批二 #13 预留：模型端点退化。
    ModelEndpointDegradation,
    /// W5 #54：行为统计基线偏离（AEBA——频率/类型/失败率三维阈值越界）。
    BehaviorAnomaly,
    /// W5 #50：出侧语义风险审查命中（编码泄密/规避式泄露/社工促成）。
    OutputSemanticRisk,
    /// W5 #41：漂移升格审批触发（turn_guard 漂移 + #2 档位阈值达升格线，
    /// 高危操作从静默放行改为人工审批——无论裁决如何，触发即告警）。
    PolicyDriftEscalation,
    /// W6 #17/#18/#19：内容安全审查命中（词表/规范化端点判定违规，
    /// 回复替换为分类代答模板）。
    ContentSafetyHit,
    /// W6 #27：数据跨境违规事件（敏感级请求 × 活跃模型 region 未申报/
    /// 不在允许集——block 档本轮拦截，warn 档放行记账；触发即告警，
    /// 同时是申报证据面的台账来源）。
    CrossBorderAttempt,
}

impl AlertKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            AlertKind::PipelineIntercept => "pipeline_intercept",
            AlertKind::OutboundRescanHit => "outbound_rescan_hit",
            AlertKind::ApprovalDenied => "approval_denied",
            AlertKind::ApprovalTimeout => "approval_timeout",
            AlertKind::LoopGovernance => "loop_governance",
            AlertKind::EstopTriggered => "estop_triggered",
            AlertKind::EstopReleased => "estop_released",
            AlertKind::MemoryQuarantine => "memory_quarantine",
            AlertKind::McpPreinstallRisk => "mcp_preinstall_risk",
            AlertKind::ChainVerifyFailed => "chain_verify_failed",
            AlertKind::BaselineDrift => "baseline_drift",
            AlertKind::ModelEndpointDegradation => "model_endpoint_degradation",
            AlertKind::BehaviorAnomaly => "behavior_anomaly",
            AlertKind::OutputSemanticRisk => "output_semantic_risk",
            AlertKind::PolicyDriftEscalation => "policy_drift_escalation",
            AlertKind::ContentSafetyHit => "content_safety_hit",
            AlertKind::CrossBorderAttempt => "cross_border_attempt",
        }
    }
}

/// 一条安全告警事件（规则匹配记录 + jsonl 行 + 出口 envelope 三面同形）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SecurityAlertEvent {
    pub kind: String,
    pub level: String,
    /// epoch 毫秒。
    pub ts_ms: u64,
    /// 会话键（管线拦截等无会话语境的事件为空串）。
    pub session_key: String,
    /// 工具名/操作面（无则空串）。
    pub tool: String,
    pub summary: String,
    /// 具体工具名（#56 处置联动归因，2026-12-05；与 `tool` 的差异面：
    /// 管线拦截事件 `tool` 存的是 operation 档语义，`tool_name` 是原始
    /// 工具名）。`#[serde(default)]` 兼容旧 jsonl 行（缺字段 = 空串）。
    #[serde(default)]
    pub tool_name: String,
    /// 处置归因目标（#56：该禁谁——技能名 / 插件 slug / 文件路径），
    /// `types::alert_target_for` 产出。`#[serde(default)]` 兼容旧 jsonl。
    #[serde(default)]
    pub target: String,
}

impl SecurityAlertEvent {
    /// 构造带当前时间戳的事件（pub：jsonl 回放/测试构造面；pub(crate)
    /// 会在 shim 态因真实 alert 缺席而报 dead_code——批 0 编译裁剪）。
    pub fn now(
        kind: AlertKind,
        level: AlertLevel,
        session_key: &str,
        tool: &str,
        summary: String,
    ) -> Self {
        Self {
            kind: kind.as_str().to_string(),
            level: level.as_str().to_string(),
            ts_ms: now_ms(),
            session_key: session_key.to_string(),
            tool: tool.to_string(),
            summary,
            tool_name: String::new(),
            target: String::new(),
        }
    }

    /// 带归因构造（#56 处置联动面）。
    pub fn now_attributed(
        kind: AlertKind,
        level: AlertLevel,
        session_key: &str,
        tool: &str,
        tool_name: &str,
        target: &str,
        summary: String,
    ) -> Self {
        Self {
            tool_name: tool_name.to_string(),
            target: target.to_string(),
            ..Self::now(kind, level, session_key, tool, summary)
        }
    }
}

/// 当前 unix 毫秒（pub：`now`/`now_attributed` 时间戳源；单 feature 态
/// 由这两个构造器保活不报 dead_code）。
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 预算窗口滚动时物化的一条聚合摘要（水泵取走后推 SSE）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct AlertDigest {
    pub outlet: String,
    pub suppressed: u32,
    pub last_kind: String,
    pub last_summary: String,
}
