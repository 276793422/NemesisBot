//! （devtool-upgrade）：三级 context_window 解析链测试。
//!
//! config 显式 > 价目表 catalog > fallback-128k，外加 instance
//! 默认值同源断言与「 猜大 → provider 溢出 → 应急压缩 → 重试成功」
//! 端到端回归锁（溢出应急链的机制测试本就存在于 tests.rs 的
//! `test_run_with_context_error_and_retry_success`——这里补场景版）。

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::{ChatOptions, ToolDefinition};

/// 最小 config（与 tests.rs 的 test_config 同形；helper 私有故本地复制）。
fn local_test_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec!["calculator".to_string()],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

/// 空 provider——解析链测试不发 LLM 请求，占位即可。
struct NoopProvider;
#[async_trait]
impl LlmProvider for NoopProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<ChatOptions>,
        _tools: Vec<ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Err("noop".to_string())
    }
}

fn temp_dir_unique(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("nb-ctx-window-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// config.json 落盘（含 context_window 的条目可自由拼）。
fn write_config(dir: &std::path::Path, model_list: &str) -> std::path::PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("config.json");
    std::fs::write(&path, format!(r#"{{"model_list": [{model_list}]}}"#)).unwrap();
    path
}

fn ctx_entry(name: &str, full: &str, context_window: &str) -> String {
    format!(r#"{{"model_name": "{name}", "model": "{full}", "context_window": {context_window}}}"#)
}

fn plain_entry(name: &str, full: &str) -> String {
    format!(r#"{{"model_name": "{name}", "model": "{full}"}}"#)
}

/// 播种下载层价目条目（max_input_tokens 可选）。
fn pricing_entry(id: &str, max_input: Option<i64>) -> nemesis_data::ModelPricing {
    nemesis_data::ModelPricing {
        model_id: id.to_string(),
        display_name: "test".to_string(),
        input_cost_per_million: 1.0,
        output_cost_per_million: 2.0,
        cache_read_cost_per_million: 0.0,
        cache_creation_cost_per_million: 0.0,
        max_input_tokens: max_input,
        max_output_tokens: None,
        aliases: Vec::new(),
        price_tiers: None,
    }
}

#[test]
fn l1_config_explicit_wins() {
    let dir = temp_dir_unique("l1");
    let cfg_path = write_config(&dir, &ctx_entry("opus", "x/opus", "200000"));
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();

    let (window, source) = resolve_context_window_tiered(Some(&cfg), "opus", None);
    assert_eq!(window, Some(200000));
    assert_eq!(source, "config");
}

#[test]
fn l2_catalog_hit_including_bare_suffix() {
    let dir = temp_dir_unique("l2");
    let store = std::sync::Arc::new(nemesis_data::PricingStore::open(&dir).unwrap());
    store
        .replace_downloaded(
            vec![pricing_entry("glm-4.7", Some(128_000))],
            nemesis_data::PricingMeta::default(),
        )
        .unwrap();

    // 无 config（standalone 形态）+ 带厂商前缀的别名 → bare-suffix 命中。
    let (window, source) =
        resolve_context_window_tiered(None, "zhipu/glm-4.7", Some(store.as_ref()));
    assert_eq!(window, Some(128_000));
    assert_eq!(source, "catalog");

    // config 有该条目但没配 context_window → 仍走 catalog。
    let cfg: serde_json::Value = serde_json::from_str(&format!(
        "{{\"model_list\": [{}]}}",
        plain_entry("glm", "zhipu/glm-4.7")
    ))
    .unwrap();
    let (window, source) = resolve_context_window_tiered(Some(&cfg), "glm", Some(store.as_ref()));
    assert_eq!(window, Some(128_000), "catalog 供给生效窗口");
    assert_eq!(source, "catalog");
}

#[test]
fn l3_fallback_when_neither_hits() {
    // 无 config、无价目表注入。
    let (window, source) = resolve_context_window_tiered(None, "obscure/local-7b", None);
    assert_eq!(window, None);
    assert_eq!(source, "fallback-128k");

    // 价目表完全未知的模型也一样（lookup 返回 None）。
    let dir = temp_dir_unique("l3");
    let store = nemesis_data::PricingStore::open(&dir).unwrap();
    let (window, source) = resolve_context_window_tiered(None, "obscure/local-7b", Some(&store));
    assert_eq!(window, None);
    assert_eq!(source, "fallback-128k");

    assert_eq!(FALLBACK_CONTEXT_WINDOW, 128_000, "L3 常量 = 128k");
}

#[test]
fn instance_default_matches_fallback() {
    // instance.rs 的默认值必须与 FALLBACK_CONTEXT_WINDOW 同源（前是
    // 各写各的 32000）。
    let instance = AgentInstance::new(local_test_config());
    assert_eq!(instance.context_window(), FALLBACK_CONTEXT_WINDOW);
    assert_eq!(instance.context_window(), 128_000);
}

#[tokio::test]
async fn agent_loop_resolves_all_three_tiers() {
    // AgentLoop 路径的三级：同一 loop 换 config / pricing 观察解析结果。
    let dir = temp_dir_unique("loop-tiers");
    let cfg_path = write_config(&dir, &plain_entry("local", "obscure/local-7b"));
    let agent_loop = AgentLoop::new(Box::new(NoopProvider), local_test_config());
    agent_loop.set_config_path(cfg_path);
    agent_loop.set_active_model("local");

    // config 条目存在但无 context_window、无 pricing。
    let (w, source) = agent_loop.current_context_window_with_source();
    assert_eq!(w, None);
    assert_eq!(source, "fallback-128k");

    // 注入价目表后同一 loop 命中 catalog。
    let pricing_dir = temp_dir_unique("loop-pricing");
    let store = std::sync::Arc::new(nemesis_data::PricingStore::open(&pricing_dir).unwrap());
    store
        .replace_downloaded(
            vec![pricing_entry("local-7b", Some(96_000))],
            nemesis_data::PricingMeta::default(),
        )
        .unwrap();
    agent_loop.set_pricing_store(store);
    let (w, source) = agent_loop.current_context_window_with_source();
    assert_eq!(w, Some(96_000));
    assert_eq!(source, "catalog");

    // config 显式 context_window 压过价目表。
    let cfg_path = write_config(&dir, &ctx_entry("local", "obscure/local-7b", "64000"));
    agent_loop.set_config_path(cfg_path);
    let (w, source) = agent_loop.current_context_window_with_source();
    assert_eq!(w, Some(64_000));
    assert_eq!(source, "config");

    // 兼容封装：current_context_window 只回窗口。
    assert_eq!(agent_loop.current_context_window(), Some(64_000));
}

/// 回归锁：猜大（128k）但真实模型更小 → provider 报溢出 → 应急
/// 压缩（force_compression）→ 重试成功。机制与
/// `test_run_with_context_error_and_retry_success` 相同，差异在配置侧
/// **明确走 **（无 context_window 键、无价目表注入）。
#[tokio::test]
async fn l3_guess_too_big_recovers_via_emergency_compression() {
    struct ContextErrorThenSuccessProvider {
        call_count: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl crate::r#loop::LlmProvider for ContextErrorThenSuccessProvider {
        async fn chat(
            &self,
            _model: &str,
            _messages: Vec<LlmMessage>,
            _options: Option<ChatOptions>,
            _tools: Vec<ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            let count = self.call_count.fetch_add(1, Ordering::SeqCst);
            if count == 0 {
                Err(
                    "context_length_exceeded: this model's maximum context length is 32768 tokens"
                        .to_string(),
                )
            } else {
                Ok(LlmResponse {
                    finish_reason: None,
                    escalated_to: None,
                    content: "Recovered after compression!".to_string(),
                    tool_calls: Vec::new(),
                    finished: true,
                    reasoning_content: None,
                    usage: None,
                    raw_request_body: None,
                    raw_response_body: None,
                })
            }
        }
    }

    // config 条目无 context_window、loop 无 pricing_store → 128k 生效。
    let dir = temp_dir_unique("l3-overflow");
    let cfg_path = write_config(&dir, &plain_entry("local", "obscure/local-7b"));
    let agent_loop = AgentLoop::new(
        Box::new(ContextErrorThenSuccessProvider {
            call_count: AtomicUsize::new(0),
        }),
        local_test_config(),
    );
    agent_loop.set_config_path(cfg_path);
    agent_loop.set_active_model("local");
    let (w, source) = agent_loop.current_context_window_with_source();
    assert_eq!(
        (w, source),
        (None, "fallback-128k"),
        "前置：本测试确实走 L3"
    );

    let instance = AgentInstance::new(local_test_config());
    let context = crate::context::RequestContext::new("web", "chat1", "user1", "session1");
    let events = agent_loop.run(&instance, "Hello", &context).await;

    let done: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            // AgentEvent 经 loop.rs 的 use 从 crate::types 引入，super:* 可见。
            AgentEvent::Done(msg) => Some(msg.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(done, vec!["Recovered after compression!".to_string()]);
}

// ---------------------------------------------------------------------------
// 压缩点一等公民化：resolve_compact_trigger 五臂
// ---------------------------------------------------------------------------

fn cc_entry(name: &str, full: &str, context_window: &str, compact: &str) -> String {
    let ctx = if context_window.is_empty() {
        String::new()
    } else {
        format!(r#", "context_window": {context_window}"#)
    };
    let cc = if compact.is_empty() {
        String::new()
    } else {
        format!(r#", "compact_context_tokens": {compact}"#)
    };
    format!(r#"{{"model_name": "{name}", "model": "{full}"{ctx}{cc}}}"#)
}

#[test]
fn compact_trigger_user_exact_fires_without_ratio() {
    let cfg: serde_json::Value = serde_json::from_str(&format!(
        "{{\"model_list\": [{}]}}",
        cc_entry("opus", "x/opus", "200000", "50000")
    ))
    .unwrap();
    let trig = resolve_compact_trigger(
        Some(&cfg),
        "opus",
        None,
        (FALLBACK_CONTEXT_WINDOW, "fallback-128k"),
    );
    // 到点即压：50k 触发，不乘 75%（若乘比例会是 37.5k）。
    assert_eq!(trig.trigger, 50_000);
    assert_eq!(trig.source, "user");
    assert_eq!(trig.clamped_from, None);
    assert_eq!(trig.window, 200_000, "真实窗口保持三级链解析值");
}

#[test]
fn compact_trigger_user_above_window_clamps() {
    let cfg: serde_json::Value = serde_json::from_str(&format!(
        "{{\"model_list\": [{}]}}",
        cc_entry("opus", "x/opus", "200000", "500000")
    ))
    .unwrap();
    let trig = resolve_compact_trigger(
        Some(&cfg),
        "opus",
        None,
        (FALLBACK_CONTEXT_WINDOW, "fallback-128k"),
    );
    assert_eq!(trig.trigger, 200_000, "钳到窗口");
    assert_eq!(trig.clamped_from, Some(500_000), "带原值供一次性告知");
    assert_eq!(trig.source, "user");
}

#[test]
fn compact_trigger_unset_uses_window_ratio_config() {
    // 未设压缩点 → 窗口×75% 既有行为（config 来源透传）。
    let cfg: serde_json::Value = serde_json::from_str(&format!(
        "{{\"model_list\": [{}]}}",
        cc_entry("opus", "x/opus", "200000", "")
    ))
    .unwrap();
    let trig = resolve_compact_trigger(
        Some(&cfg),
        "opus",
        None,
        (FALLBACK_CONTEXT_WINDOW, "fallback-128k"),
    );
    assert_eq!(trig.trigger, 150_000);
    assert_eq!(trig.source, "config");
    assert_eq!(trig.clamped_from, None);
}

#[test]
fn compact_trigger_unset_uses_window_ratio_catalog() {
    let dir = temp_dir_unique("cc-l2");
    let store = std::sync::Arc::new(nemesis_data::PricingStore::open(&dir).unwrap());
    store
        .replace_downloaded(
            vec![pricing_entry("glm-4.7", Some(128_000))],
            nemesis_data::PricingMeta::default(),
        )
        .unwrap();
    let cfg: serde_json::Value = serde_json::from_str(&format!(
        "{{\"model_list\": [{}]}}",
        cc_entry("glm", "zhipu/glm-4.7", "", "")
    ))
    .unwrap();
    let trig = resolve_compact_trigger(Some(&cfg), "glm", Some(store.as_ref()), (100, "instance"));
    assert_eq!(trig.trigger, 96_000, "目录窗口 128k × 75%");
    assert_eq!(trig.source, "catalog");
}

#[test]
fn compact_trigger_fallback_uses_caller_supplied_window() {
    // 三级链全 miss：agent 侧传实例窗口（100, "instance"）→ 触发点 75——
    // 旧路径语义逐位保持（instance.set_context_window(100) 的既有测试形态）。
    let trig = resolve_compact_trigger(None, "obscure/local-7b", None, (100, "instance"));
    assert_eq!(trig.window, 100);
    assert_eq!(trig.trigger, 75);
    assert_eq!(trig.source, "instance");

    // CLI 展示形态：编译期默认 128k。
    let trig = resolve_compact_trigger(
        None,
        "obscure/local-7b",
        None,
        (FALLBACK_CONTEXT_WINDOW, "fallback-128k"),
    );
    assert_eq!(trig.window, 128_000);
    assert_eq!(trig.trigger, 96_000);
    assert_eq!(trig.source, "fallback-128k");

    // 实例兜底窗口 + 用户压缩点：压缩点照常生效（来源 user），窗口用兜底。
    let cfg: serde_json::Value = serde_json::from_str(&format!(
        "{{\"model_list\": [{}]}}",
        cc_entry("local", "obscure/local-7b", "", "50")
    ))
    .unwrap();
    let trig = resolve_compact_trigger(Some(&cfg), "local", None, (100, "instance"));
    assert_eq!(trig.trigger, 50);
    assert_eq!(trig.source, "user");
    assert_eq!(trig.window, 100);
}

/// 零值过滤（resolver 链底层）：`compact_context_tokens: 0` / 负数 = 未设。
#[test]
fn compact_trigger_zero_and_negative_filtered() {
    let cfg: serde_json::Value = serde_json::from_str(&format!(
        "{{\"model_list\": [{}]}}",
        cc_entry("opus", "x/opus", "200000", "0")
    ))
    .unwrap();
    let trig = resolve_compact_trigger(
        Some(&cfg),
        "opus",
        None,
        (FALLBACK_CONTEXT_WINDOW, "fallback-128k"),
    );
    assert_eq!(trig.trigger, 150_000, "0 视作未设 → 窗口×75%");
    assert_eq!(trig.source, "config");
}

// ---------------------------------------------------------------------------
// SC6 前置超窗闸定性实测（2027-01-01 A2）：溢出应急链的有界性双锁。
//
// 定性结论：主请求**不加** cindy 式硬前置闸（发送前 token 估算超窗先压）。
// 依据——应急链对「缩减仍超窗」各形态已有结构性兜底：
// ① 工具结果撑爆 = provider 视图不存在（投影 prune 把每条工具结果钳到
//    MAX_TOOL_RESULT_INLINE_CHARS 以内，溢出只能来自非工具轮）；
// ② 单条巨型 user 消息（prefix 无可摘要轮）= force_compression_opts
//    首拍返回 false（prefix_has_summarizable_turn 守卫），零必败重呼；
// ③ 其余可压缩形态 = 最多 2 次重呼 + 诚实 Error 终局。
// 加硬闸的边际收益只剩「压缩有进展但投影仍超窗」的 1-2 次必败重呼——
// 该形态要求窗口小于 system+摘要（病态配置才触发），且轮顶
// maybe_update_summary（75% 软前置闸、任何调用前必压）已把绝大多数
// 溢出挡在首呼前。下面两测试分别锁 ②③（含 ① 的 provider 视图断言）。

/// 恒溢出 provider + 记录器：统计 chat 调用次数与 tool 轮最大字符数。
struct OverflowRecorder {
    calls: AtomicUsize,
    max_tool_chars: AtomicUsize,
}

struct RecordedOverflowProvider(std::sync::Arc<OverflowRecorder>);

#[async_trait]
impl crate::r#loop::LlmProvider for RecordedOverflowProvider {
    async fn chat(
        &self,
        _model: &str,
        messages: Vec<LlmMessage>,
        _options: Option<ChatOptions>,
        _tools: Vec<ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.0.calls.fetch_add(1, Ordering::SeqCst);
        for m in &messages {
            if m.role == "tool" {
                self.0
                    .max_tool_chars
                    .fetch_max(m.content.len(), Ordering::SeqCst);
            }
        }
        Err(
            "context_length_exceeded: this model's maximum context length is 32768 tokens"
                .to_string(),
        )
    }
}

fn recorder() -> std::sync::Arc<OverflowRecorder> {
    std::sync::Arc::new(OverflowRecorder {
        calls: AtomicUsize::new(0),
        max_tool_chars: AtomicUsize::new(0),
    })
}

/// ①③ 锁：「工具结果撑爆」形态下应急链有界收敛 + provider 视图钳制。
/// 2MB 工具结果在 history 里原文保留，但任何一次 provider 调用看到的
/// 都不超过内联阈值——撑爆请求的形态在投影层结构性消失；环在恒溢出
/// provider 下最多烧有界次数后诚实终局（无死循环）。
#[tokio::test]
async fn sc6_tool_result_overflow_ring_bounded_and_provider_view_pruned() {
    let rec = recorder();
    let agent_loop = AgentLoop::new(
        Box::new(RecordedOverflowProvider(rec.clone())),
        local_test_config(),
    );
    let instance = AgentInstance::new(local_test_config());
    instance.add_user_message("read the big file");
    instance.add_assistant_message(
        "",
        vec![crate::types::ToolCallInfo {
            id: "tc_1".to_string(),
            name: "read_file".to_string(),
            arguments: r#"{"path":"big.log"}"#.to_string(),
        }],
        None,
    );
    instance.add_tool_result("tc_1", &"x".repeat(2 * 1024 * 1024));

    let context = crate::context::RequestContext::new("web", "chat1", "u1", "sc6-prune");
    let events = agent_loop.run(&instance, "continue", &context).await;

    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::Error(msg) if msg.contains("context_length_exceeded")
        )),
        "expected honest overflow terminal"
    );
    let calls = rec.calls.load(Ordering::SeqCst);
    assert!(
        calls >= 3,
        "initial call plus retry-ring attempts expected, got {calls}"
    );
    // 有界性锁：环 pass ≤ 2（max_retries）+ 每 pass 摘要尝试内部有界
    // （with_one_retry + 升档 + 裁剪梯，全常量封顶；2027-01-01 实测恒败
    // provider 下总调用 15 = 1 首呼 + 2×(6 摘要尝试 + 1 重呼)）。死循环
    // 回归会在此爆表（数百+）。上界给 30 = 实测值 + 梯子结构余量。
    assert!(
        calls <= 30,
        "overflow ring must be bounded, got {calls} calls"
    );
    assert!(
        rec.max_tool_chars.load(Ordering::SeqCst) > 0,
        "sanity: the oversized tool result must have been sent at least once"
    );
    let max_tool = rec.max_tool_chars.load(Ordering::SeqCst);
    assert!(
        max_tool <= crate::prune::MAX_TOOL_RESULT_INLINE_CHARS + 512,
        "tool results must be pruned in provider view, got {max_tool} chars"
    );
}

/// ② 锁：单条巨型 user 消息（prefix 无任何可摘要轮）→
/// force_compression_opts 首拍返回 false（prefix_has_summarizable_turn
/// 守卫）→ 环首拍即断，零必败重呼，诚实 Error 终局。
#[tokio::test]
async fn sc6_single_giant_user_message_zero_doomed_recalls() {
    let rec = recorder();
    let agent_loop = AgentLoop::new(
        Box::new(RecordedOverflowProvider(rec.clone())),
        local_test_config(),
    );
    let instance = AgentInstance::new(local_test_config());
    // 1MB ASCII ≈ 25 万 token，超过摘要单消息上限
    // （summarizer_max_msg_tokens = 128k 兜底窗口 / 2 = 6.4 万）——
    // prefix 里不存在任何可摘要轮。
    instance.add_user_message(&"a".repeat(1024 * 1024));

    let context = crate::context::RequestContext::new("web", "chat1", "u1", "sc6-giant");
    let events = agent_loop.run(&instance, "hello", &context).await;

    assert!(
        events.iter().any(|e| matches!(
            e,
            AgentEvent::Error(msg) if msg.contains("context_length_exceeded")
        )),
        "expected honest overflow terminal"
    );
    assert_eq!(
        rec.calls.load(Ordering::SeqCst),
        1,
        "no-progress guard must break the ring before any doomed re-call"
    );
}
