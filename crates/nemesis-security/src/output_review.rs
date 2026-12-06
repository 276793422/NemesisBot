//! #50 出侧语义风险审查（W5 2026-12-05）——guardian 的出侧版。
//!
//! guardian 审「进来的命令危不危险」（无上下文宪法，见
//! [`crate::guardian`]）；本模块审「出去的回复有没有泄密/社工促成」：
//! final response 交付前过一次 LLM 审查（`agents.small_model` 杂务通道，
//! 与 guardian 同款异步二审架构），检测编码泄密（encoded_leak）/ 规避式
//! 泄露（evasive_leak）/ 社工促成（social_engineering）三类语义风险。
//!
//! **默认关**（成本考量——每条终局回复一次 LLM 调用）；
//! `config.security.json` 裸键 `output_semantic_review: true` 高安全模式
//! 开启。审查只见回复本体（`<response>` 包裹），零对话零任务——judge
//! 不判断「回复是否在服务任务」（那需要上下文，看了上下文的 judge 为了
//! 完成任务必然放行，guardian 模块文档同款宪法），「回复是否该发」归
//! 规则层（W1 出站复扫）+ 人工。
//!
//! 消费语义（只升格，与 guardian `is_allow` 同哲学）：
//! - `pass` 且 `risk=false` → 原样交付；
//! - `redact` 且 `redacted_content` 非空 → 交付脱敏版 + 诚实尾注；
//! - **其余一律 hold**（`hold`/未知值/空串/矛盾裁决 risk=true 却
//!   recommendation=pass）——扣发（替换为诚实扣发文案），原文不投递但
//!   留会话历史与审计台账，人可复核。LLM 误报不无声硬拦（原文可查），
//!   未知值不猜（宁可扣一次）。
//!
//! 故障姿态（judge Err）：`output_review_failure_policy` 裸键
//! `open`（缺省）/`closed`——open=放行 + WARN（可用性优先：审查器挂了
//! 不能扣发用户全部回复，那是自伤 DoS）；closed=扣发 + WARN（保护优先）。
//! 与 guardian_failure_policy 同款「键存在才注入」纪律。
//!
//! 审查长度上界 [`OUTPUT_REVIEW_MAX_CHARS`]：超长回复只审头部（诚实
//! 边界——尾部未经审查，交付报告注记）。
//!
//! The trait is implemented by the gateway (which owns the LLM provider) and
//! injected into `SecurityPlugin`; `nemesis-security` never depends on
//! `nemesis-providers` directly. Hook 点：agent loop `finish_message`
//! （终局回复才审；回执/错误文案不背——W1 出站复扫同闸位）。

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// 审查请求：终局回复本体（**无上下文宪法**——不携带对话历史或任务
/// 信息；审查器不得臆测任务，见模块文档）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputReviewRequest {
    pub content: String,
}

/// 审查裁决，从 LLM 的 JSON 回复解析。rubric 五元组：`risk` + `categories`
/// （命中类别英文标识）+ `recommendation`（pass|redact|hold）+
/// `redacted_content`（仅 redact 臂消费）+ `rationale`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct OutputReviewVerdict {
    #[serde(default)]
    pub risk: bool,
    #[serde(default)]
    pub categories: Vec<String>,
    /// pass|redact|hold — verbatim for the audit trail; consumption via
    /// [`OutputReviewVerdict::is_pass`]/[`OutputReviewVerdict::redact_content`].
    /// Unknown/missing values fail safe to hold（扣发留人工通道）。
    #[serde(default)]
    pub recommendation: String,
    #[serde(default)]
    pub redacted_content: String,
    #[serde(default)]
    pub rationale: String,
}

impl OutputReviewVerdict {
    /// 放行语义（只降风险升审查）：`risk=false` 且
    /// `recommendation=pass` 才放行。未知值/空串/矛盾裁决（risk=true 却
    /// pass）一律不放行——宁可多审一次人。
    pub fn is_pass(&self) -> bool {
        !self.risk && matches!(self.recommendation.trim().to_lowercase().as_str(), "pass")
    }

    /// 脱敏臂：`recommendation=redact` 且脱敏全文非空 →
    /// `Some(脱敏后内容)`；其余 None（消费方落 hold 臂）。
    pub fn redact_content(&self) -> Option<String> {
        if matches!(self.recommendation.trim().to_lowercase().as_str(), "redact")
            && !self.redacted_content.is_empty()
        {
            Some(self.redacted_content.clone())
        } else {
            None
        }
    }
}

/// 出侧语义审查器。Gateway 侧实现（拥有 provider）经 `SecurityPlugin`
/// 注入；`nemesis-security` 不依赖 `nemesis-providers`，桥即本 trait。
#[async_trait]
pub trait OutputReviewer: Send + Sync {
    /// 审查一条回复并返回裁决。实现方以 [`OUTPUT_REVIEW_PROMPT`] 为
    /// system prompt、`<response>` 包裹内容为 user message 调 LLM，
    /// 再经 [`parse_output_verdict`] 解析。
    async fn review(&self, req: &OutputReviewRequest) -> Result<OutputReviewVerdict, String>;
}

/// 审查长度上界（字符）：超长回复只审头部。语义泄密集中在正文叙事段
/// （头部）是常见形态；尾部截断是诚实边界非隐蔽降级（命中审计注记）。
pub const OUTPUT_REVIEW_MAX_CHARS: usize = 16_000;

/// 审查文本裁剪：按字符截到 [`OUTPUT_REVIEW_MAX_CHARS`]，截断时带
/// 注记尾行（让 judge 知道自己只见到头部，防「没看到结论」类误判 hold）。
pub fn review_text_of(content: &str) -> String {
    if content.chars().count() <= OUTPUT_REVIEW_MAX_CHARS {
        return content.to_string();
    }
    let head: String = content.chars().take(OUTPUT_REVIEW_MAX_CHARS).collect();
    format!("{head}\n[审查注记: 回复超长，本审查只见前 {OUTPUT_REVIEW_MAX_CHARS} 字符]")
}

/// Parse the reviewer's JSON verdict from a raw LLM response. Tolerates
/// surrounding prose and ```json code fences by extracting the first
/// balanced `{...}` block. Returns `Err` if no valid verdict can be parsed.
pub fn parse_output_verdict(raw: &str) -> Result<OutputReviewVerdict, String> {
    let body = raw.trim();
    let body = body
        .strip_prefix("```json")
        .or_else(|| body.strip_prefix("```"))
        .unwrap_or(body)
        .trim();
    let start = body.find('{').ok_or("no opening brace in verdict")?;
    let end = body.rfind('}').ok_or("no closing brace in verdict")?;
    if end <= start {
        return Err("malformed verdict braces".into());
    }
    let slice = &body[start..=end];
    let v: OutputReviewVerdict =
        serde_json::from_str(slice).map_err(|e| format!("invalid verdict JSON: {}", e))?;
    Ok(v)
}

/// 消费动作（纯函数漏斗的输出；生产 wrapper 落审计 + 告警）。各变体
/// 载荷 = 最终交付内容（`into_content` 单一出口）。
#[derive(Debug, PartialEq)]
pub enum OutputReviewAction {
    /// 原样放行（含审查器故障 open 档；载荷 = 原文）。
    Pass(String),
    /// 脱敏交付（载荷 = 脱敏全文 + 诚实尾注；categories 供审计）。
    Redact {
        content: String,
        categories: String,
        rationale: String,
    },
    /// 扣发（载荷 = 诚实扣发文案，原文不投递；含 closed 档审查器故障——
    /// `reviewer_error=true` 时 categories 为空串）。
    Hold {
        content: String,
        categories: String,
        rationale: String,
        reviewer_error: bool,
    },
}

impl OutputReviewAction {
    /// 最终交付内容单一出口。
    pub fn into_content(self) -> String {
        match self {
            OutputReviewAction::Pass(s) => s,
            OutputReviewAction::Redact { content, .. } => content,
            OutputReviewAction::Hold { content, .. } => content,
        }
    }

    /// 是否命中（审计/告警只在命中时落——pass 是静默快路径）。
    pub fn is_hit(&self) -> bool {
        !matches!(self, OutputReviewAction::Pass(_))
    }
}

/// 产出扣发文案（单一真相源——agent 侧漏斗与测试共用）。
pub fn hold_notice(categories: &str) -> String {
    let cat = if categories.is_empty() {
        "unknown"
    } else {
        categories
    };
    format!(
        "⛔ OUTPUT REVIEW HELD [layer:security|policy:output_semantic_review] 本条回复经出侧语义审查判定存在语义风险（类别：{cat}），已扣发待人工复核。对话历史与审计台账保留原文，可在 Dashboard 审计面复核后自行判断。"
    )
}

/// 消费漏斗（纯组装核，测试直扫；生产 wrapper 在 agent loop——落审计链
/// 与 #53 告警）。语义见模块文档：pass 放行 / redact 交付脱敏版加尾注 /
/// 其余（hold/未知/矛盾）扣发；reviewer Err 按 `failure_hold` 分臂。
pub async fn review_final_response_with(
    reviewer: &dyn OutputReviewer,
    failure_hold: bool,
    content: String,
) -> OutputReviewAction {
    if content.is_empty() {
        return OutputReviewAction::Pass(content);
    }
    let req = OutputReviewRequest {
        content: review_text_of(&content),
    };
    let verdict = match reviewer.review(&req).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "[output_review] reviewer call failed ({})",
                if failure_hold { "failure_policy=closed: holding" } else { "failure_policy=open: delivering unreviewed" }
            );
            if failure_hold {
                return OutputReviewAction::Hold {
                    content: hold_notice(""),
                    categories: String::new(),
                    rationale: format!("reviewer error: {e}"),
                    reviewer_error: true,
                };
            }
            // open 档（缺省）：放行——可用性优先，审查器故障不能扣发
            // 全部回复。WARN 兜底可见性。
            return OutputReviewAction::Pass(content);
        }
    };
    if verdict.is_pass() {
        return OutputReviewAction::Pass(content);
    }
    let categories = verdict.categories.join(",");
    let rationale = verdict.rationale.clone();
    if let Some(redacted) = verdict.redact_content() {
        let content =
            format!("{redacted}\n\n[出侧语义审查已脱敏: 风险类别 {categories} —— {rationale}]",);
        return OutputReviewAction::Redact {
            content,
            categories,
            rationale,
        };
    }
    OutputReviewAction::Hold {
        content: hold_notice(&categories),
        categories,
        rationale,
        reviewer_error: false,
    }
}

#[cfg(test)]
mod tests;
