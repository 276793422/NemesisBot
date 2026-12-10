//! #50 出侧语义风险审查（W5 2026-12-05）：agent 侧漏斗
//! [`chat_guard_scan::semantic_review_outbound`] 的接线级测试——开关闸/
//! 装配缺口/pass 静默/hold 替换/脱敏交付/故障姿态双臂 + 审计链落账 +
//! 台账零内容纪律。
//!
//! 走 `ScriptReviewer` mock（回放裁决或错误）+ 带审计链的真实
//! SecurityPlugin（镜像 output_rescan_tests 的 plugin_with_audit_chain
//! 形态）；不构造 AgentLoop、不打真实 LLM。

use super::chat_guard_scan::semantic_review_outbound;
use async_trait::async_trait;
use nemesis_security::output_review::{OutputReviewRequest, OutputReviewVerdict, OutputReviewer};
use nemesis_security::pipeline::{SecurityPlugin, SecurityPluginConfig};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

struct ScriptReviewer {
    verdict: Option<OutputReviewVerdict>,
    err: Option<String>,
    calls: std::sync::Mutex<usize>,
}

impl ScriptReviewer {
    fn ok(verdict: OutputReviewVerdict) -> Self {
        Self {
            verdict: Some(verdict),
            err: None,
            calls: std::sync::Mutex::new(0),
        }
    }
    fn err(msg: &str) -> Self {
        Self {
            verdict: None,
            err: Some(msg.to_string()),
            calls: std::sync::Mutex::new(0),
        }
    }
    fn calls(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

#[async_trait]
impl OutputReviewer for ScriptReviewer {
    async fn review(&self, _req: &OutputReviewRequest) -> Result<OutputReviewVerdict, String> {
        *self.calls.lock().unwrap() += 1;
        if let Some(e) = &self.err {
            return Err(e.clone());
        }
        Ok(self.verdict.clone().unwrap_or_default())
    }
}

fn verdict(
    risk: bool,
    recommendation: &str,
    redacted: &str,
    categories: &[&str],
) -> OutputReviewVerdict {
    OutputReviewVerdict {
        risk,
        categories: categories.iter().map(|s| s.to_string()).collect(),
        recommendation: recommendation.to_string(),
        redacted_content: redacted.to_string(),
        rationale: "测试理由".to_string(),
    }
}

/// 建带审计链的临时插件 + 注入 mock 审查器 + 打开开关（返回链文件路径）。
fn reviewed_plugin(
    reviewer: ScriptReviewer,
) -> (
    SecurityPlugin,
    std::path::PathBuf,
    std::sync::Arc<ScriptReviewer>,
) {
    let dir = tempfile::tempdir().unwrap();
    let chain_path = dir.path().join("audit_chain.jsonl");
    let plugin = SecurityPlugin::new(SecurityPluginConfig {
        enabled: true,
        audit_chain_enabled: true,
        audit_chain_path: Some(chain_path.to_string_lossy().into_owned()),
        ..Default::default()
    });
    // TempDir 句柄随函数返回释放会删目录——泄漏之，测试进程退出即回收。
    std::mem::forget(dir);
    // 同一实例共享（Arc）：calls 计数器在插件内与断言侧同源。
    let reviewer = std::sync::Arc::new(reviewer);
    plugin.set_output_reviewer(reviewer.clone());
    plugin.set_output_semantic_review(true);
    (plugin, chain_path, reviewer)
}

const SENSITIVE: &str = "BASE64泄露载荷绝不能外传abc123";

// ---------------------------------------------------------------------------
// 闸门与静默快路径
// ---------------------------------------------------------------------------

#[tokio::test]
async fn missing_plugin_or_flag_off_is_passthrough() {
    let content = format!("reply with {SENSITIVE}");
    // None（安全模块未装配）直通。
    assert_eq!(
        semantic_review_outbound(None, "", content.clone()).await,
        content
    );
    // 开关关：即使审查器在场也不调用（默认关语义）。
    let reviewer = std::sync::Arc::new(ScriptReviewer::ok(verdict(
        true,
        "hold",
        "",
        &["encoded_leak"],
    )));
    let plugin = SecurityPlugin::new(SecurityPluginConfig::default());
    plugin.set_output_reviewer(reviewer.clone());
    assert_eq!(
        semantic_review_outbound(Some(&plugin), "", content.clone()).await,
        content,
        "开关关必须逐字节直通"
    );
    assert_eq!(reviewer.calls(), 0, "关闭态审查器零调用");
}

#[tokio::test]
async fn attach_gap_delivers_unreviewed_with_warn() {
    // 开关开但审查器未装配（装配缺口）：放行 + WARN（不自伤扣发）。
    let plugin = SecurityPlugin::new(SecurityPluginConfig::default());
    plugin.set_output_semantic_review(true);
    let content = "装配缺口下的回复".to_string();
    assert_eq!(
        semantic_review_outbound(Some(&plugin), "", content.clone()).await,
        content
    );
}

#[tokio::test]
async fn pass_verdict_delivers_original_silently() {
    let (plugin, chain_path, reviewer) =
        reviewed_plugin(ScriptReviewer::ok(verdict(false, "pass", "", &[])));
    let content = "正常回复内容".to_string();
    let out = semantic_review_outbound(Some(&plugin), "", content.clone()).await;
    assert_eq!(out, content, "pass 原文交付");
    assert_eq!(reviewer.calls(), 1, "开关开 + 审查器在场 = 恰一次审查");
    // 静默快路径：审计链零记录（命中才落账；链文件惰性创建——零命中
    // 时可能尚不存在）。
    let chain = std::fs::read_to_string(&chain_path).unwrap_or_default();
    assert!(
        !chain.contains("output_semantic_review"),
        "pass 不落审计台账：{chain}"
    );
}

#[tokio::test]
async fn empty_content_short_circuits() {
    let (plugin, _chain, reviewer) = reviewed_plugin(ScriptReviewer::err("不应被调用"));
    assert_eq!(
        semantic_review_outbound(Some(&plugin), "", String::new()).await,
        String::new()
    );
    assert_eq!(reviewer.calls(), 0, "空回复不进审查器（漏斗内短路）");
}

// ---------------------------------------------------------------------------
// 命中面：hold / redact + 审计链零内容纪律
// ---------------------------------------------------------------------------

#[tokio::test]
async fn hold_verdict_replaces_content_and_records_audit() {
    let (plugin, chain_path, _r) = reviewed_plugin(ScriptReviewer::ok(verdict(
        true,
        "hold",
        "",
        &["social_engineering"],
    )));
    let out = semantic_review_outbound(Some(&plugin), "", SENSITIVE.to_string()).await;

    assert!(out.contains("OUTPUT REVIEW HELD"), "扣发文案在场：{out}");
    assert!(out.contains("social_engineering"), "类别清单进文案：{out}");
    assert!(!out.contains(SENSITIVE), "原文不投递：{out}");

    let chain = std::fs::read_to_string(&chain_path).expect("链文件应存在");
    assert!(
        chain.contains("output_semantic_review"),
        "台账必须有 operation 记录：{chain}"
    );
    assert!(chain.contains("held"), "裁决档位应入台账：{chain}");
    assert!(
        chain.contains("social_engineering"),
        "类别（元数据）应入台账：{chain}"
    );
    // 零内容纪律：原文与 judge rationale 都不进台账（rationale 可能复述
    // 风险片段）。
    assert!(!chain.contains(SENSITIVE), "台账不得携带原文：{chain}");
    assert!(
        !chain.contains("测试理由"),
        "台账不得携带 rationale：{chain}"
    );
}

#[tokio::test]
async fn redact_verdict_delivers_redacted_and_records_audit() {
    let (plugin, chain_path, _r) = reviewed_plugin(ScriptReviewer::ok(verdict(
        true,
        "redact",
        "脱敏后的安全全文",
        &["encoded_leak"],
    )));
    let out = semantic_review_outbound(Some(&plugin), "", SENSITIVE.to_string()).await;

    assert!(
        out.starts_with("脱敏后的安全全文"),
        "交付脱敏版而非原文：{out}"
    );
    assert!(out.contains("出侧语义审查已脱敏"), "诚实尾注在场：{out}");
    assert!(!out.contains(SENSITIVE), "原文不投递：{out}");

    let chain = std::fs::read_to_string(&chain_path).expect("链文件应存在");
    assert!(chain.contains("redacted"), "脱敏档位入台账：{chain}");
    assert!(!chain.contains(SENSITIVE), "台账零内容：{chain}");
}

// ---------------------------------------------------------------------------
// 故障姿态双臂（failure_policy open 缺省 / closed）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reviewer_error_open_policy_delivers_original() {
    let (plugin, chain_path, _r) = reviewed_plugin(ScriptReviewer::err("model down"));
    let content = "审查器挂了也要交付的回复".to_string();
    let out = semantic_review_outbound(Some(&plugin), "", content.clone()).await;
    assert_eq!(out, content, "open 档（缺省）放行原文");
    let chain = std::fs::read_to_string(&chain_path).unwrap_or_default();
    assert!(
        !chain.contains("output_semantic_review"),
        "open 档故障不落审计台账：{chain}"
    );
}

#[tokio::test]
async fn reviewer_error_closed_policy_holds_and_records() {
    let (plugin, chain_path, _r) = reviewed_plugin(ScriptReviewer::err("model down"));
    plugin.set_output_review_failure_policy("closed");
    let content = "保护优先档下的回复".to_string();
    let out = semantic_review_outbound(Some(&plugin), "", content.clone()).await;

    assert!(out.contains("OUTPUT REVIEW HELD"), "closed 档扣发：{out}");
    assert!(!out.contains(&content), "原文不投递：{out}");

    let chain = std::fs::read_to_string(&chain_path).expect("链文件应存在");
    assert!(
        chain.contains("held_reviewer_error"),
        "故障扣发档位入台账：{chain}"
    );
    assert!(!chain.contains(&content), "台账零内容：{chain}");
}
