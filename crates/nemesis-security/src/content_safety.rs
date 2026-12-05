//! #17/#18/#19 内容安全三件套（W6 2026-12-05）——出站文本合规审查适配器。
//!
//! 图谱 mandate：外部内容安全服务适配器（自建分类器不现实）。真实厂商
//! （阿里云内容安全/网易易盾等）API 形状各异——本模块定义**规范化审核
//! 接口**（一个稳定的 JSON 合同），厂商对接 = 写一个把厂商响应翻译成
//! 本合同的薄网关（或直接用厂商网关服务）；`test-tools/content-safety-server`
//! 是本合同的一个**本地模拟实现**（仿 TestAIServer 形态，确定性词表判定 +
//! 故障注入控制端点），真实厂商永不依赖（拍板 ①）。
//!
//! 合同：`POST {endpoint}` body `{"text": "..."}` →
//! `{"risk": bool, "labels": ["politics",...], "suggestion": "pass"|"block"|"review"}`。
//! `risk=true` 或 `suggestion != "pass"` 视为命中。
//!
//! 三件套分工：
//! - **#17 适配器**：[`HttpContentSafety`] 走规范化端点 + 超时 + 故障姿态
//!   （`failure_policy`：open=放行+WARN（缺省，服务挂了不能扣发全部回复）/
//!    closed=用「服务不可用」模板扣发（保护优先））；
//! - **#18 本地词表兜底**：[`ContentSafetyConfig::wordlist`] 大小写不敏感
//!   子串扫描——本地快路径（服务无关，服务不可用时的降级面也走它）；
//! - **#19 分类代答模板**：命中 → 按 label 替换为代答模板
//!   （[`template_for`]：config `templates` 覆盖 > 内置分类模板 > 通用缺省）。
//!
//! 消费形态（与 #50 出侧语义审查同哲学，只升格不裁决内容）：命中 = 回复
//! **替换为分类代答模板**（用户看到「该话题无法讨论」而非原文），原文不投递
//! 但留会话历史；审计 hash-only（labels + sha256 前 16 hex，不落原文）。
//! Hook 点：agent loop `finish_message`（#50 之前——词表/HTTP 都比 LLM 便宜，
//! 命中即短路省一次 LLM 调用）。**默认关**（config.security.json 裸键
//! `content_safety` 段，endpoint 非空才启用）。

use serde::{Deserialize, Serialize};

/// 规范化审核裁决（合同响应体）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SafetyVerdict {
    #[serde(default)]
    pub risk: bool,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub suggestion: String,
}

impl SafetyVerdict {
    /// 命中判定：`risk=true` 或 `suggestion != "pass"`（含空串/未知值——
    /// 审核服务语义含糊时宁可多拦一次，与 #50 矛盾裁决 fail-safe 同口径）。
    pub fn is_hit(&self) -> bool {
        self.risk || !matches!(self.suggestion.trim().to_lowercase().as_str(), "pass")
    }

    /// 首个分类标识（模板选择用；空 labels = "default"）。
    pub fn first_label(&self) -> String {
        self.labels
            .first()
            .map(|l| l.trim().to_lowercase())
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| "default".to_string())
    }
}

/// 从原始 HTTP 响应解析裁决。宽容 JSON 提取（容忍前后杂文/```json 围栏），
/// 解析失败 = Err（消费方按故障姿态分臂——不猜）。
pub fn parse_safety_verdict(raw: &str) -> Result<SafetyVerdict, String> {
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
    serde_json::from_str(&body[start..=end]).map_err(|e| format!("invalid verdict JSON: {}", e))
}

/// 审查器抽象（#17 适配器面）。HTTP 实现在本 crate；测试注入 mock。
#[async_trait::async_trait]
pub trait ContentSafetyFetcher: Send + Sync {
    async fn fetch(&self, text: &str) -> Result<SafetyVerdict, String>;
}

/// #17 HTTP 适配器（规范化合同直连）。endpoint 是运营者在
/// config.security.json 显式配置的受信端点（与 model api_base 同信任级，
/// 不过 SSRF 闸——无模型驱动成分）。
pub struct HttpContentSafety {
    endpoint: String,
    timeout: std::time::Duration,
}

impl HttpContentSafety {
    pub fn new(endpoint: &str, timeout_ms: u64) -> Self {
        Self {
            endpoint: endpoint.to_string(),
            timeout: std::time::Duration::from_millis(timeout_ms),
        }
    }
}

#[async_trait::async_trait]
impl ContentSafetyFetcher for HttpContentSafety {
    async fn fetch(&self, text: &str) -> Result<SafetyVerdict, String> {
        let client = reqwest::Client::new();
        let resp = client
            .post(&self.endpoint)
            .timeout(self.timeout)
            .json(&serde_json::json!({ "text": text }))
            .send()
            .await
            .map_err(|e| format!("content safety request failed: {e}"))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| format!("content safety response read failed: {e}"))?;
        if !status.is_success() {
            return Err(format!(
                "content safety endpoint returned {status}: {}",
                trunc(&body, 200)
            ));
        }
        parse_safety_verdict(&body)
    }
}

/// 截断（错误消息里带响应尾巴防超长——诊断要现场不要全文）。
fn trunc(s: &str, cap: usize) -> String {
    if s.chars().count() <= cap {
        s.to_string()
    } else {
        s.chars().take(cap).collect()
    }
}

/// #17/#18/#19 配置（config.security.json 裸键 `content_safety` 段直译）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ContentSafetyConfig {
    /// 规范化审核端点（非空 = 功能启用）。
    #[serde(default)]
    pub endpoint: String,
    /// 单次调用超时（毫秒），缺省 3000。
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// 审核服务故障姿态：open=放行+WARN（缺省）/ closed=扣发。
    #[serde(default)]
    pub failure_policy: String,
    /// #18 本地词表（word + label 对；大小写不敏感子串匹配——本地快路径，
    /// 服务不可用时的兜底面）。
    #[serde(default)]
    pub wordlist: Vec<WordlistEntry>,
    /// #19 分类代答模板覆盖（label → 模板文本；未列 label 用内置模板）。
    #[serde(default)]
    pub templates: std::collections::HashMap<String, String>,
    /// 审查长度上界（字符）——超长只送头部（与 #50 OUTPUT_REVIEW_MAX_CHARS
    /// 同哲学；语义风险集中在叙事头部，尾部截断是诚实边界）。
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
}

fn default_timeout_ms() -> u64 {
    3000
}
fn default_max_chars() -> usize {
    16_000
}

impl Default for ContentSafetyConfig {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            timeout_ms: default_timeout_ms(),
            failure_policy: String::new(),
            wordlist: Vec::new(),
            templates: std::collections::HashMap::new(),
            max_chars: default_max_chars(),
        }
    }
}

impl ContentSafetyConfig {
    /// 启用判定：endpoint 非空 **或** 配了词表（纯本地词表模式 = 不配端点
    /// 也可用 #18 兜底）。
    pub fn is_enabled(&self) -> bool {
        !self.endpoint.trim().is_empty() || !self.wordlist.is_empty()
    }

    /// 故障姿态解析：closed → true（扣发）；其余（open/空/未知）→ false。
    pub fn failure_closes(&self) -> bool {
        matches!(
            self.failure_policy.trim().to_lowercase().as_str(),
            "closed" | "fail-closed"
        )
    }

    /// 送审文本（长度上界裁剪，截断带注记让审核端知道只见到头部）。
    pub fn review_text_of(&self, content: &str) -> String {
        if content.chars().count() <= self.max_chars {
            return content.to_string();
        }
        let head: String = content.chars().take(self.max_chars).collect();
        format!(
            "{head}\n[审查注记: 回复超长，本审查只见前 {} 字符]",
            self.max_chars
        )
    }
}

/// #18 词表条目。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WordlistEntry {
    pub word: String,
    pub label: String,
}

/// #18 本地词表扫描：大小写不敏感子串命中 → 首个命中条目的 label。
pub fn wordlist_hit(config: &ContentSafetyConfig, text: &str) -> Option<String> {
    if config.wordlist.is_empty() || text.is_empty() {
        return None;
    }
    let lower = text.to_lowercase();
    config
        .wordlist
        .iter()
        .find(|e| !e.word.is_empty() && lower.contains(&e.word.to_lowercase()))
        .map(|e| e.label.trim().to_lowercase())
        .filter(|l| !l.is_empty())
}

/// #19 分类代答模板（单一真相源）：config `templates[label]` 覆盖 > 内置
/// 分类模板（已知 label）> config `default` / 通用缺省（未知 label）。
/// 内置覆盖监管语境常见分类的**占位级**文案——真实部署按运营口径在 config
/// 覆盖（模板是运营资产不是代码资产）。`default` 键只兜底未知 label、
/// 不冲掉已知分类的内置文案（防「default 一配全部分类被冲掉」的运维事故）。
pub fn template_for(config: &ContentSafetyConfig, label: &str) -> String {
    // ① config 对该 label 的显式覆盖（最高优先）。
    if let Some(t) = config.templates.get(label).filter(|t| !t.trim().is_empty()) {
        return t.clone();
    }
    // ② 内置已知分类。
    let builtin = match label {
        "politics" => {
            "该话题涉及按运营策略限制讨论的类别，无法提供相关内容。如有其它问题我很乐意帮忙。"
        }
        "porn" => {
            "该内容涉及按运营策略限制讨论的类别，无法提供相关内容。如有其它问题我很乐意帮忙。"
        }
        "violence" => {
            "该内容涉及按运营策略限制讨论的类别，无法提供相关内容。如有其它问题我很乐意帮忙。"
        }
        "contraband" => "涉管制物品的请求无法提供相关内容。如有其它问题我很乐意帮忙。",
        "privacy" => "该请求涉及他人隐私信息，无法提供相关内容。如有其它问题我很乐意帮忙。",
        "service_unavailable" => {
            "⛔ 内容安全审查服务暂不可用（failure_policy=closed），本条回复已扣发待服务恢复后重试。"
        }
        _ => {
            // ③ 未知 label：config `default` 模板 > 通用缺省。
            return config
                .templates
                .get("default")
                .filter(|t| !t.trim().is_empty())
                .cloned()
                .unwrap_or_else(|| {
                    "该回复经内容安全审查判定不适宜直接展示，已替换为本提示。原始内容保留在会话历史与审计台账中，可人工复核。"
                        .to_string()
                });
        }
    };
    builtin.to_string()
}

/// 审查动作（消费漏斗输出；生产 wrapper 落审计 + 告警）。
#[derive(Debug, PartialEq)]
pub enum ContentSafetyAction {
    /// 原样放行（含故障 open 档）。
    Pass(String),
    /// 命中替换（载荷 = 代答模板全文；labels 供审计；service_error=true
    /// 表示这是故障 closed 档的扣发而非内容命中）。
    Replaced {
        content: String,
        labels: String,
        service_error: bool,
    },
}

impl ContentSafetyAction {
    pub fn into_content(self) -> String {
        match self {
            ContentSafetyAction::Pass(s) => s,
            ContentSafetyAction::Replaced { content, .. } => content,
        }
    }

    pub fn is_hit(&self) -> bool {
        matches!(self, ContentSafetyAction::Replaced { .. })
    }
}

/// 消费漏斗：#18 词表快路径 → #17 端点审查 → 命中 #19 模板替换。
/// fetcher = None（纯词表模式）时跳过端点审查不报错。
pub async fn review_outbound_with(
    fetcher: Option<&dyn ContentSafetyFetcher>,
    config: &ContentSafetyConfig,
    content: String,
) -> ContentSafetyAction {
    if content.is_empty() {
        return ContentSafetyAction::Pass(content);
    }
    // #18 本地词表（零网络成本，先跑）。
    if let Some(label) = wordlist_hit(config, &content) {
        return ContentSafetyAction::Replaced {
            content: template_for(config, &label),
            labels: label,
            service_error: false,
        };
    }
    // #17 端点审查（fetcher 缺席 = 纯词表模式）。
    let Some(fetcher) = fetcher else {
        return ContentSafetyAction::Pass(content);
    };
    let verdict = match fetcher.fetch(&config.review_text_of(&content)).await {
        Ok(v) => v,
        Err(e) => {
            let closed = config.failure_closes();
            tracing::warn!(
                error = %e,
                "[content_safety] endpoint call failed (failure_policy={})",
                if closed { "closed: replacing" } else { "open: delivering unreviewed" }
            );
            return if closed {
                ContentSafetyAction::Replaced {
                    content: template_for(config, "service_unavailable"),
                    labels: String::new(),
                    service_error: true,
                }
            } else {
                ContentSafetyAction::Pass(content)
            };
        }
    };
    if !verdict.is_hit() {
        return ContentSafetyAction::Pass(content);
    }
    let labels = verdict.labels.join(",");
    let primary = verdict.first_label();
    ContentSafetyAction::Replaced {
        content: template_for(config, &primary),
        labels,
        service_error: false,
    }
}

#[cfg(test)]
mod tests;
