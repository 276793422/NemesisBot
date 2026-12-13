//! LLM 研判——提示词组装 / 九字段结构化解析 / 强信号直出 / 宿主 vtable 调用。
//!
//! 职责边界：本模块是**纯函数 + 单次宿主调用包装**，无队列无状态——
//! 候选队列、缓存、并发合并、estop 停车都在 engine（单写者编排）。
//! 宿主 `llm_complete`（v3 尾插）承载 judge→small→主模型回落链，插件侧
//! 只选 lane、组装请求、解析信封；**同步阻塞调用**——只能在 engine 的
//! 自持 std::thread 上调（异步 executor 线程禁呼，契约明文）。
//!
//! 诚实性两钉（验收 §七.6/§七.7）：estop 拒绝（-5）→ 议题保持待研判
//! 不落 unknown；解析失败 → 落 unknown + 原文留存（meta.raw），不猜。

use crate::host_services::HostServices;
use crate::model::{CoreFields, Evidence, JudgeMeta, NineFields, source_kind, verdict};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};

// ---------------------------------------------------------------------------
// 宿主调用包装
// ---------------------------------------------------------------------------

/// 研判调用失败分类（engine 据此分流：停车 / 诚实停 / 计数）。
#[derive(Debug, Clone, PartialEq)]
pub enum JudgeFail {
    /// 宿主急停闸拒绝（返回 -5）——被拒议题保持待研判，release 后队列续跑。
    Estop,
    /// 宿主未接线（-4：llm_complete invoker 装配期缺席）——诚实停，不落结论。
    NotWired,
    /// 模型调用失败（-6：error 信封）——计数，议题保持待研判。
    ModelFailed(String),
    /// 参数被宿主拒（-1/-2——组装侧缺陷， loud 修）。
    Invalid(String),
}

/// 宿主 LLM 成功信封解析产物。
#[derive(Debug, Clone, PartialEq)]
pub struct LlmReply {
    pub content: String,
    pub model: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// 读宿主返回的信封指针并归还（两种情况都归插件所有——契约明文必须
/// free_string；null = 无细节，None）。
fn read_and_free(host: &HostServices, out: *mut c_char) -> Option<String> {
    if out.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(out) }
        .to_string_lossy()
        .into_owned();
    if let Some(free) = host.free_string {
        free(out);
    }
    Some(s)
}

/// 调宿主 `llm_complete`（同步阻塞——仅限 engine 自持线程）。
/// `request_json` 形态（契约）：`{"lane":"judge","messages":[...],"max_tokens":N,"timeout_ms":N}`。
pub fn host_llm_complete(
    host: &HostServices,
    plugin_name: &str,
    request_json: &str,
) -> Result<LlmReply, JudgeFail> {
    let Some(f) = host.llm_complete else {
        return Err(JudgeFail::NotWired);
    };
    let req = CString::new(request_json)
        .map_err(|_| JudgeFail::Invalid("request_json 含 NUL".to_string()))?;
    let name = CString::new(plugin_name)
        .map_err(|_| JudgeFail::Invalid("plugin_name 含 NUL".to_string()))?;
    let mut out: *mut c_char = std::ptr::null_mut();
    let ret: c_int = f(req.as_ptr(), name.as_ptr(), &mut out);
    match ret {
        0 => {
            let raw = read_and_free(host, out)
                .ok_or_else(|| JudgeFail::Invalid("成功返回但响应信封为空".to_string()))?;
            parse_reply_envelope(&raw)
                .ok_or_else(|| JudgeFail::Invalid(format!("成功返回但信封解析失败: {raw}")))
        }
        -5 => {
            let _ = read_and_free(host, out); // 错误细节无消费点，释放归还需照做
            Err(JudgeFail::Estop)
        }
        -4 => {
            let _ = read_and_free(host, out);
            Err(JudgeFail::NotWired)
        }
        -6 => {
            let detail = read_and_free(host, out)
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
                .unwrap_or_else(|| "模型调用失败（无错误细节）".to_string());
            Err(JudgeFail::ModelFailed(detail))
        }
        other => {
            let detail = read_and_free(host, out).unwrap_or_default();
            Err(JudgeFail::Invalid(format!(
                "宿主返回未知码 {other}: {detail}"
            )))
        }
    }
}

/// 成功信封解析：`{"content","model","usage":{"input_tokens","output_tokens"}}`
/// （model/usage 可缺席 → None/0——契约未钉死必填）。
fn parse_reply_envelope(raw: &str) -> Option<LlmReply> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let content = v.get("content")?.as_str()?.to_string();
    let model = v.get("model").and_then(|m| m.as_str()).map(String::from);
    let (input_tokens, output_tokens) = v
        .get("usage")
        .map(|u| {
            (
                u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
                u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
            )
        })
        .unwrap_or((0, 0));
    Some(LlmReply {
        content,
        model,
        input_tokens,
        output_tokens,
    })
}

// ---------------------------------------------------------------------------
// 提示词组装（全自造文本——clean-room 纪律）
// ---------------------------------------------------------------------------

/// 研判请求组装。四段：任务指令 + 方向指引（`prompts/<direction>.md` 数据
/// 文件）+ 赛制语境（档案段机械渲染）+ 待研判文件（路径/命中特征/截断内容）。
/// `vocab` 是建议处置词表（suggestion 枚举——面语义词表，数据文件声明）。
/// `target_ctx` 是目标语境段（批次 C——当前目标/入口清单/缴获摘要机械渲染，
/// 空段零增量零段标题）。
pub fn build_prompt(
    direction_prompt: &str,
    profile_seg: &str,
    vocab: &[String],
    path: &str,
    rule_hint: &str,
    excerpt: &str,
    target_ctx: &str,
) -> String {
    let mut s = String::new();
    s.push_str("## 任务\n");
    s.push_str(
        "你是安全赛事研判助手。研判下方文件的恶意性，只输出一个 JSON 对象，\
        不要输出任何其他文本或代码围栏。\n\n",
    );
    if !direction_prompt.trim().is_empty() {
        s.push_str("## 分析视角\n");
        s.push_str(direction_prompt.trim());
        s.push_str("\n\n");
    }
    if !profile_seg.trim().is_empty() {
        s.push_str("## 赛制语境\n");
        s.push_str(profile_seg.trim());
        s.push_str("\n\n");
    }
    if !target_ctx.trim().is_empty() {
        s.push_str("## 目标语境\n");
        s.push_str(target_ctx.trim());
        s.push_str("\n\n");
    }
    if !vocab.is_empty() {
        s.push_str("## 建议处置词表\n");
        s.push_str("suggestion 字段只能取以下之一：");
        s.push_str(&vocab.join(" / "));
        s.push_str("\n\n");
    }
    s.push_str("## 待研判文件\n");
    s.push_str(&format!("路径: {path}\n"));
    if !rule_hint.trim().is_empty() {
        s.push_str(&format!("命中特征: {}\n", rule_hint.trim()));
    }
    s.push_str("--- 内容截取 ---\n");
    s.push_str(excerpt);
    s.push_str("\n--- 截取结束 ---\n\n");
    s.push_str("## 输出格式（严格 JSON，字段齐全）\n");
    s.push_str(
        r#"{"entry":"外部可达入口（如 POST /upload.php；无则写 —）","location":"文件路径:行号","encoding":"混淆/编码链描述（无则写 —）","verdict":"malicious 或 suspicious 或 benign","confidence":0.0到1.0,"reason":"一句话理由","evidence":[{"line":行号,"snippet":"≤120字符片段"}],"suggestion":"词表成员"}"#,
    );
    s
}

// ---------------------------------------------------------------------------
// 结论解析（永不失败——坏输出诚实落 unknown + 原文留存）
// ---------------------------------------------------------------------------

/// 解析 LLM 输出为九字段内容部分。返回 (九字段, 是否解析失败)。
/// 失败定义：JSON 不可解析、verdict 越表——两种都落 unknown 且 `raw 留存`
/// 由调用方写入 meta.raw；字段级越界（confidence 越程/suggestion 越表/
/// evidence 超帽）就近钳位，不算失败。
pub fn parse_conclusion(
    raw: &str,
    issue_id: &str,
    path: &str,
    vocab: &[String],
    fallback_suggestion: &str,
    snippet_cap: usize,
) -> (NineFields, bool) {
    // 容错提取：取首个 '{' 到末个 '}'（剥代码围栏/前后缀闲话——解析约束
    // 已在提示词，这里是第二道闸）。
    let candidate = match (raw.find('{'), raw.rfind('}')) {
        (Some(a), Some(b)) if b > a => &raw[a..=b],
        _ => return (unknown_fields(issue_id, path, fallback_suggestion), true),
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(candidate) else {
        return (unknown_fields(issue_id, path, fallback_suggestion), true);
    };
    let gstr = |k: &str, dflt: &str| -> String {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dflt.to_string())
    };
    let verdict_raw = gstr("verdict", "");
    let verdict_ok =
        [verdict::MALICIOUS, verdict::SUSPICIOUS, verdict::BENIGN].contains(&verdict_raw.as_str());
    let final_verdict = if verdict_ok {
        verdict_raw
    } else {
        verdict::UNKNOWN.to_string()
    };
    let confidence = v
        .get("confidence")
        .and_then(|x| x.as_f64())
        .map(|c| c.clamp(0.0, 1.0))
        .unwrap_or(0.0);
    let mut evidence = Vec::new();
    if let Some(arr) = v.get("evidence").and_then(|x| x.as_array()) {
        for item in arr.iter().take(8) {
            let line = item.get("line").and_then(|x| x.as_u64()).unwrap_or(0);
            let snippet = item
                .get("snippet")
                .and_then(|x| x.as_str())
                .map(|s| s.chars().take(snippet_cap).collect::<String>())
                .unwrap_or_default();
            if !snippet.is_empty() {
                evidence.push(Evidence { line, snippet });
            }
        }
    }
    let suggestion_raw = gstr("suggestion", fallback_suggestion);
    let suggestion = if vocab.contains(&suggestion_raw) {
        suggestion_raw
    } else {
        fallback_suggestion.to_string()
    };
    let fields = NineFields {
        issue_id: issue_id.to_string(),
        core: CoreFields {
            entry: gstr("entry", "—"),
            location: gstr("location", path),
            encoding: gstr("encoding", "—"),
            verdict: final_verdict,
            confidence,
            reason: gstr("reason", "（模型未给出理由）"),
            evidence,
            suggestion,
        },
    };
    (fields, !verdict_ok)
}

/// 全 unknown 兜底（解析彻底失败——reason 点名诚实语义）。
fn unknown_fields(issue_id: &str, path: &str, fallback_suggestion: &str) -> NineFields {
    NineFields {
        issue_id: issue_id.to_string(),
        core: CoreFields {
            entry: "—".to_string(),
            location: path.to_string(),
            encoding: "—".to_string(),
            verdict: verdict::UNKNOWN.to_string(),
            confidence: 0.0,
            reason: "模型输出无法解析为结构化结论（原文留存 meta.raw）".to_string(),
            evidence: Vec::new(),
            suggestion: fallback_suggestion.to_string(),
        },
    }
}

// ---------------------------------------------------------------------------
// 强信号直出臂（机械结论零 LLM——AI 哲学：确定的事不花 token）
// ---------------------------------------------------------------------------

/// 强信号规则命中 → 机械直出结论（verdict=malicious / confidence=1.0 /
/// source=rule）。`evidence` 是扫描期采集的 (行号, 片段)。
pub fn strong_direct(
    issue_id: &str,
    path: &str,
    rule_id: &str,
    evidence: Option<(u64, String)>,
    suggestion: &str,
    rules_fp: &str,
    at_ms: u64,
) -> (NineFields, JudgeMeta) {
    let fields = NineFields {
        issue_id: issue_id.to_string(),
        core: CoreFields {
            entry: "—".to_string(),
            location: format!("{path}:{}", evidence.as_ref().map(|(l, _)| *l).unwrap_or(0)),
            encoding: "—".to_string(),
            verdict: verdict::MALICIOUS.to_string(),
            confidence: 1.0,
            reason: format!("强信号规则 {rule_id} 命中，机械直出结论（零 LLM 调用）"),
            evidence: evidence
                .map(|(line, snippet)| vec![Evidence { line, snippet }])
                .unwrap_or_default(),
            suggestion: suggestion.to_string(),
        },
    };
    let meta = JudgeMeta {
        source: source_kind::RULE.to_string(),
        model: None,
        elapsed_ms: 0,
        cache_hit: false,
        input_tokens: 0,
        output_tokens: 0,
        rules_fp: rules_fp.to_string(),
        at_ms,
        raw: None,
    };
    (fields, meta)
}

#[cfg(test)]
mod tests;
