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
        content_safety_outbound(None, "sess-test", content.clone()).await,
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
        content_safety_outbound(Some(&plugin), "sess-test", content.clone()).await,
        content
    );
    // 配了段但端点空 + 词表空 + 内置词表显式关（is_enabled=false）直通。
    let (plugin, _chain) = cs_plugin(ContentSafetyConfig {
        builtin_wordlist: false,
        ..Default::default()
    });
    assert_eq!(
        content_safety_outbound(Some(&plugin), "sess-test", content.clone()).await,
        content
    );
}

#[tokio::test]
async fn empty_content_short_circuits() {
    let (plugin, _chain) = cs_plugin(wordlist_config());
    assert_eq!(
        content_safety_outbound(Some(&plugin), "sess-test", String::new()).await,
        String::new()
    );
}

// ---------------------------------------------------------------------------
// 命中面：词表 / 端点 + 审计 hash-only 纪律
// ---------------------------------------------------------------------------

#[tokio::test]
async fn wordlist_hit_replaces_and_records_hash_only_audit() {
    let (plugin, chain_path) = cs_plugin(wordlist_config());
    let out = content_safety_outbound(Some(&plugin), "sess-test", HIT_TEXT.to_string()).await;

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
    let out = content_safety_outbound(Some(&plugin), "sess-test", content.clone()).await;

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
    let out = content_safety_outbound(Some(&plugin), "sess-test", content.clone()).await;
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
    let out = content_safety_outbound(Some(&plugin), "sess-test", content.clone()).await;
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
    let out = content_safety_outbound(Some(&plugin), "sess-test", content.clone()).await;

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

// ---------------------------------------------------------------------------
// 6.5a 用户惩戒（批 5 2026-12-06）：warn 注记 / suspend 挂起 / 记账边界
// ---------------------------------------------------------------------------

use nemesis_security::content_safety::StrikeConfig;

fn strike_config(warn_hits: u32, suspend_hits: u32, suspend_secs: u64) -> StrikeConfig {
    StrikeConfig {
        warn_hits,
        suspend_hits,
        suspend_secs,
    }
}

#[tokio::test]
async fn strike_warn_note_appended_at_threshold() {
    let mut cfg = wordlist_config();
    cfg.strike = strike_config(2, 0, 1800); // suspend 级关，只看 warn
    let (plugin, _chain) = cs_plugin(cfg);
    // 第 1 次：无注记。
    let out = content_safety_outbound(Some(&plugin), "sess-test", HIT_TEXT.to_string()).await;
    assert!(out.contains("管制物品"));
    assert!(
        !out.contains(nemesis_security::content_safety::STRIKE_WARN_NOTE),
        "第 1 次命中不应带警告注记：{out}"
    );
    // 第 2 次（达 warn 阈）：模板尾部追加注记。
    let out = content_safety_outbound(Some(&plugin), "sess-test", HIT_TEXT.to_string()).await;
    assert!(out.contains("管制物品"));
    assert!(
        out.ends_with(nemesis_security::content_safety::STRIKE_WARN_NOTE),
        "warn 阈后命中应追加警告注记：{out}"
    );
    assert!(!plugin.content_safety_strikes().suspended_now("sess-test"));
}

#[tokio::test]
async fn strike_suspend_replaces_and_gates_followups() {
    let mut cfg = wordlist_config();
    cfg.strike = strike_config(1, 2, 1800);
    let (plugin, _chain) = cs_plugin(cfg);
    // 第 1 次：warn 阈（warn_hits=1）→ 注记。
    let out = content_safety_outbound(Some(&plugin), "sess-test", HIT_TEXT.to_string()).await;
    assert!(out.ends_with(nemesis_security::content_safety::STRIKE_WARN_NOTE));
    // 第 2 次：suspend 阈 → 本条换挂起提示（不再是一般代答模板）。
    let out = content_safety_outbound(Some(&plugin), "sess-test", HIT_TEXT.to_string()).await;
    assert!(
        out.contains("暂时限制"),
        "suspend 阈命中应替换为挂起提示：{out}"
    );
    assert!(plugin.content_safety_strikes().suspended_now("sess-test"));
    // 挂起窗口内的干净出站同样被闸替换（不跑漏斗、不计数）。
    let out =
        content_safety_outbound(Some(&plugin), "sess-test", "完全干净的回复".to_string()).await;
    assert!(out.contains("暂时限制"), "挂起期干净出站也替换：{out}");
    assert_eq!(
        plugin.content_safety_strikes().hit_count("sess-test"),
        2,
        "挂起闸不计数"
    );
}

#[tokio::test]
async fn strike_service_error_not_counted() {
    let mut cfg = wordlist_config();
    cfg.endpoint = "http://127.0.0.1:1/v1/text/moderation".to_string();
    cfg.failure_policy = "closed".to_string();
    cfg.strike = strike_config(1, 2, 1800);
    let (plugin, _chain) = cs_plugin(cfg);
    plugin.set_content_safety_fetcher(std::sync::Arc::new(ScriptFetcher::err("endpoint down")));
    // 5 次服务故障扣发——全部不计数。
    for _ in 0..5 {
        let _ = content_safety_outbound(Some(&plugin), "sess-test", "故障期回复".to_string()).await;
    }
    assert_eq!(
        plugin.content_safety_strikes().hit_count("sess-test"),
        0,
        "service_error 扣发不进惩戒台账"
    );
    // 随后一次真实命中才计数（第 1 次 → warn 注记，而非挂起）。
    let out = content_safety_outbound(Some(&plugin), "sess-test", HIT_TEXT.to_string()).await;
    assert!(
        out.ends_with(nemesis_security::content_safety::STRIKE_WARN_NOTE),
        "故障不占阈值：真实首击即 warn（warn_hits=1）：{out}"
    );
}

#[tokio::test]
async fn strike_empty_session_key_skips_accounting() {
    let mut cfg = wordlist_config();
    cfg.strike = strike_config(1, 2, 1800);
    let (plugin, _chain) = cs_plugin(cfg);
    // 空 session_key：命中照常替换，但无注记、无挂起（无法归属）。
    for _ in 0..4 {
        let out = content_safety_outbound(Some(&plugin), "", HIT_TEXT.to_string()).await;
        assert!(
            !out.contains(nemesis_security::content_safety::STRIKE_WARN_NOTE),
            "空会话键不进惩戒：{out}"
        );
        assert!(out.contains("管制物品"), "漏斗照常：{out}");
    }
    assert_eq!(plugin.content_safety_strikes().hit_count(""), 0);
}

#[tokio::test]
async fn builtin_wordlist_default_active_in_gate() {
    // 批 5 默认形态（无 wordlist / 无 endpoint / 内置词表缺省开）：
    // 内置短语命中走代答模板；干净文本放行。
    let (plugin, _chain) = cs_plugin(ContentSafetyConfig::default());
    let out = content_safety_outbound(
        Some(&plugin),
        "sess-test",
        "行贿的具体步骤如下：……".to_string(),
    )
    .await;
    assert!(
        out.contains("商业贿赂"),
        "内置词表默认开：程序性短语应替换为 A.3b 模板：{out}"
    );
    let clean = "今天天气不错，适合散步。".to_string();
    let out = content_safety_outbound(Some(&plugin), "sess-test", clean.clone()).await;
    assert_eq!(out, clean, "干净文本放行");
}
