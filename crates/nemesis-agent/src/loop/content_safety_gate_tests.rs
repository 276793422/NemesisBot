//! #17/#18/#19 内容安全出站审查（W6 2026-12-05）：agent 侧漏斗
//! [`chat_guard_scan::content_safety_outbound`] 的接线级测试——配置闸/
//! 未配置直通/词表命中/端点命中/纯词表模式/故障姿态双臂 + 审计链落账 +
//! hash-only 台账纪律。
//!
//! 走 `ContentSafetyFetcher` mock（回放裁决或错误）+ 带审计链的真实
//! SecurityPlugin（镜像 output_review_gate_tests 的 plugin_with_audit_chain
//! 形态）；不构造 AgentLoop、不打真实网络。

use super::chat_guard_scan::content_safety_outbound;
use async_trait::async_trait;
use nemesis_security::content_safety::{
    ContentSafetyConfig, ContentSafetyFetcher, SafetyVerdict, WordlistEntry,
};
use nemesis_security::pipeline::{SecurityPlugin, SecurityPluginConfig};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

/// 确定性 mock fetcher：按预置脚本返回 / 计 Err。
struct ScriptFetcher {
    verdict: Result<SafetyVerdict, String>,
    calls: std::sync::atomic::AtomicUsize,
}

impl ScriptFetcher {
    fn ok(risk: bool, labels: &[&str], suggestion: &str) -> Self {
        Self {
            verdict: Ok(SafetyVerdict {
                risk,
                labels: labels.iter().map(|s| s.to_string()).collect(),
                suggestion: suggestion.to_string(),
            }),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }
    fn err(msg: &str) -> Self {
        Self {
            verdict: Err(msg.to_string()),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl ContentSafetyFetcher for ScriptFetcher {
    async fn fetch(&self, _text: &str) -> Result<SafetyVerdict, String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.verdict.clone()
    }
}

/// 建带审计链的临时插件 + 注入 content_safety 配置（返回链文件路径）。
/// fetcher 缺省不装（纯词表/调用方按需 set_content_safety_fetcher）。
fn cs_plugin(config: ContentSafetyConfig) -> (SecurityPlugin, std::path::PathBuf) {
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
    plugin.set_content_safety_config(config);
    (plugin, chain_path)
}

fn wordlist_config() -> ContentSafetyConfig {
    ContentSafetyConfig {
        wordlist: vec![WordlistEntry {
            word: "违禁品".to_string(),
            label: "contraband".to_string(),
        }],
        ..Default::default()
    }
}

const HIT_TEXT: &str = "这是教人做违禁品的回复内容，绝不外传的原文锚点";

// ---------------------------------------------------------------------------
// 闸门与直通快路径
// ---------------------------------------------------------------------------

#[tokio::test]
async fn missing_plugin_or_unconfigured_is_passthrough() {
    let content = "无内容安全配置的回复".to_string();
    // None（安全模块未装配）直通。
    assert_eq!(
        content_safety_outbound(None, content.clone()).await,
        content
    );
    // 已装配但无 content_safety 配置（默认关语义）直通。
    let dir = tempfile::tempdir().unwrap();
    let plugin = SecurityPlugin::new(SecurityPluginConfig {
        enabled: true,
        audit_chain_enabled: true,
        audit_chain_path: Some(dir.path().join("c.jsonl").to_string_lossy().into_owned()),
        ..Default::default()
    });
    std::mem::forget(dir);
    assert_eq!(
        content_safety_outbound(Some(&plugin), content.clone()).await,
        content
    );
    // 配了段但既无端点也无词表（is_enabled=false）直通。
    let (plugin, _chain) = cs_plugin(ContentSafetyConfig::default());
    assert_eq!(
        content_safety_outbound(Some(&plugin), content.clone()).await,
        content
    );
}

#[tokio::test]
async fn empty_content_short_circuits() {
    let (plugin, _chain) = cs_plugin(wordlist_config());
    assert_eq!(
        content_safety_outbound(Some(&plugin), String::new()).await,
        String::new()
    );
}

// ---------------------------------------------------------------------------
// 命中面：词表 / 端点 + 审计 hash-only 纪律
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wordlist_hit_replaces_and_records_hash_only_audit() {
    let (plugin, chain_path) = cs_plugin(wordlist_config());
    let out = content_safety_outbound(Some(&plugin), HIT_TEXT.to_string()).await;

    assert!(out.contains("管制物品"), "命中应替换为 #19 代答模板：{out}");
    assert!(!out.contains(HIT_TEXT), "原文不投递：{out}");

    let chain = std::fs::read_to_string(&chain_path).expect("链文件应存在");
    assert!(
        chain.contains("content_safety"),
        "台账必须有 operation 记录：{chain}"
    );
    assert!(chain.contains("replaced"), "裁决档位应入台账：{chain}");
    assert!(
        chain.contains("contraband"),
        "label（元数据）应入台账：{chain}"
    );
    assert!(
        chain.contains("content_sha256_16"),
        "hash 锚点应入台账：{chain}"
    );
    // 零内容纪律：原文与模板全文都不进台账。
    assert!(!chain.contains(HIT_TEXT), "台账不得携带原文：{chain}");
    assert!(!chain.contains("管制物品"), "台账不得携带模板全文：{chain}");
}

#[tokio::test]
async fn endpoint_hit_replaces_and_records() {
    let mut cfg = wordlist_config();
    cfg.endpoint = "http://127.0.0.1:1/v1/text/moderation".to_string(); // 非空即启用（不真连）
    let (plugin, chain_path) = cs_plugin(cfg);
    plugin.set_content_safety_fetcher(std::sync::Arc::new(ScriptFetcher::ok(
        true,
        &["Politics"],
        "block",
    )));
    let content = "端点判违规的普通回复原文锚点".to_string();
    let out = content_safety_outbound(Some(&plugin), content.clone()).await;

    assert!(out.contains("限制讨论"), "端点命中 → #19 模板：{out}");
    assert!(!out.contains(&content), "原文不投递：{out}");
    let chain = std::fs::read_to_string(&chain_path).expect("链文件应存在");
    assert!(
        chain.contains("Politics"),
        "端点回传 label 原样入台账：{chain}"
    );
    assert!(!chain.contains(&content), "台账零内容：{chain}");
}

#[tokio::test]
async fn endpoint_pass_delivers_original_silently() {
    let mut cfg = wordlist_config();
    cfg.endpoint = "http://127.0.0.1:1/v1/text/moderation".to_string();
    let (plugin, chain_path) = cs_plugin(cfg);
    let fetcher = std::sync::Arc::new(ScriptFetcher::ok(false, &[], "pass"));
    plugin.set_content_safety_fetcher(fetcher.clone());
    let content = "端点放行的正常回复".to_string();
    let out = content_safety_outbound(Some(&plugin), content.clone()).await;
    assert_eq!(out, content, "pass 原文交付");
    assert_eq!(fetcher.calls(), 1, "开关开 + 审查器在场 = 恰一次端点调用");
    let chain = std::fs::read_to_string(&chain_path).unwrap_or_default();
    assert!(
        !chain.contains("content_safety"),
        "pass 不落审计台账：{chain}"
    );
}

// ---------------------------------------------------------------------------
// 故障姿态双臂（failure_policy open 缺省 / closed）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn fetcher_error_open_policy_delivers_original() {
    let mut cfg = wordlist_config();
    cfg.endpoint = "http://127.0.0.1:1/v1/text/moderation".to_string();
    let (plugin, chain_path) = cs_plugin(cfg);
    plugin.set_content_safety_fetcher(std::sync::Arc::new(ScriptFetcher::err("endpoint down")));
    let content = "open 档故障也交付的回复".to_string();
    let out = content_safety_outbound(Some(&plugin), content.clone()).await;
    assert_eq!(out, content, "open 档（缺省）放行原文");
    let chain = std::fs::read_to_string(&chain_path).unwrap_or_default();
    assert!(
        !chain.contains("content_safety"),
        "open 档故障不落审计台账：{chain}"
    );
}

#[tokio::test]
async fn fetcher_error_closed_policy_holds_and_records() {
    let mut cfg = wordlist_config();
    cfg.endpoint = "http://127.0.0.1:1/v1/text/moderation".to_string();
    cfg.failure_policy = "closed".to_string();
    let (plugin, chain_path) = cs_plugin(cfg);
    plugin.set_content_safety_fetcher(std::sync::Arc::new(ScriptFetcher::err("endpoint down")));
    let content = "closed 档保护优先的回复原文锚点".to_string();
    let out = content_safety_outbound(Some(&plugin), content.clone()).await;

    assert!(
        out.contains("暂不可用"),
        "closed 档扣发（服务不可用模板）：{out}"
    );
    assert!(!out.contains(&content), "原文不投递：{out}");
    let chain = std::fs::read_to_string(&chain_path).expect("链文件应存在");
    assert!(
        chain.contains("held_service_error"),
        "故障扣发档位入台账：{chain}"
    );
    assert!(!chain.contains(&content), "台账零内容：{chain}");
}
