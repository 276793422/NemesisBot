//! #30 全局用量配额纯裁决测试（W1）：budget_breach 四维矩阵 + 边界 +
//! 窗口起点换算。接线器官（data_store 依赖）归真链路验证（集成面）；
//! 例外：BUG-20261205-067 防重入史回归锁在本文件（token_budget_tests
//! 同款 organ 测试形态）。

use super::usage_budget_guard::{UsageWindowAgg, budget_breach, unix_secs_at_local_midnight};
use chrono::{Datelike, Timelike};
use nemesis_config::UsageBudgetSettings;

fn settings(
    daily_token: u64,
    monthly_token: u64,
    daily_cost: f64,
    monthly_cost: f64,
    reject: bool,
) -> UsageBudgetSettings {
    UsageBudgetSettings {
        daily_token_limit: daily_token,
        monthly_token_limit: monthly_token,
        daily_cost_limit_usd: daily_cost,
        monthly_cost_limit_usd: monthly_cost,
        reject,
    }
}

fn agg(tokens: u64, cost: f64) -> UsageWindowAgg {
    UsageWindowAgg {
        tokens,
        cost_usd: cost,
    }
}

#[test]
fn all_zero_limits_means_never_breach() {
    let s = settings(0, 0, 0.0, 0.0, true);
    let huge = agg(u64::MAX, f64::MAX / 2.0);
    assert_eq!(budget_breach(&s, &huge, &huge), None, "全 0 = 全关");
}

#[test]
fn daily_token_breach_at_and_over_limit() {
    let s = settings(100, 0, 0.0, 0.0, true);
    assert_eq!(budget_breach(&s, &agg(99, 0.0), &agg(0, 0.0)), None);
    assert!(
        budget_breach(&s, &agg(100, 0.0), &agg(0, 0.0)).is_some(),
        "达限即超（>= 判定——停车在烧新钱之前）"
    );
    assert!(budget_breach(&s, &agg(101, 0.0), &agg(0, 0.0)).is_some());
}

#[test]
fn monthly_token_checked_after_daily() {
    let s = settings(10_000, 100, 0.0, 0.0, true);
    // 日未超、月超 → 报月维度。
    let detail = budget_breach(&s, &agg(50, 0.0), &agg(100, 0.0)).unwrap();
    assert!(detail.contains("本月"), "月超限报月维度: {detail}");
    // 日报序在前：日、月都超 → 报日维度（先到先停）。
    let detail = budget_breach(&s, &agg(10_000, 0.0), &agg(100, 0.0)).unwrap();
    assert!(detail.contains("今日"), "日报序优先: {detail}");
}

#[test]
fn cost_dimensions_fire_on_exact_limit() {
    let s = settings(0, 0, 5.0, 20.0, true);
    assert_eq!(budget_breach(&s, &agg(0, 4.99), &agg(0, 0.0)), None);
    assert!(
        budget_breach(&s, &agg(0, 5.0), &agg(0, 0.0)).is_some(),
        "日费用达限"
    );
    assert!(
        budget_breach(&s, &agg(0, 0.0), &agg(0, 20.0)).is_some(),
        "月费用达限"
    );
    // 日费用报序在月费用前。
    let detail = budget_breach(&s, &agg(0, 6.0), &agg(0, 21.0)).unwrap();
    assert!(detail.contains("今日"), "日费用报序优先: {detail}");
}

#[test]
fn warn_mode_still_reports_breach_detail() {
    // mode=warn 的分流在接线器官（不构造 AgentEvent）；纯裁决只认阈值，
    // reject 与 warn 返回同一 detail（调用方自分流）。
    let s = settings(10, 0, 0.0, 0.0, false);
    assert!(budget_breach(&s, &agg(10, 0.0), &agg(0, 0.0)).is_some());
}

#[test]
fn local_midnight_unix_secs_matches_manual_computation() {
    let now = chrono::Local::now();
    let midnight = unix_secs_at_local_midnight(now.date_naive()).unwrap();
    // 手工口径：now.timestamp() - 本地已过秒数。
    let manual = now.timestamp() - i64::from(now.time().num_seconds_from_midnight());
    assert_eq!(midnight, manual, "日窗口起点 = 本地自然日 00:00");
    // 月 1 日 00:00 必然 <= 日 00:00 且 >= 28 天前。
    let month_first = now.date_naive().with_day(1).unwrap();
    let month_midnight = unix_secs_at_local_midnight(month_first).unwrap();
    assert!(month_midnight <= midnight);
    assert!(midnight - month_midnight <= 31 * 86_400);
}

// ---------- 接线器官（BUG-20261205-067 防重入史；fixture 自建不跨文件）----------

struct OrganStubProvider;

#[async_trait::async_trait]
impl crate::r#loop::LlmProvider for OrganStubProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<crate::r#loop::LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<crate::r#loop::LlmResponse, String> {
        unimplemented!("organ 防重测试直调顶检器官，不触发 LLM");
    }
}

fn organ_agent_loop(cfg_path: std::path::PathBuf) -> crate::r#loop::AgentLoop {
    let agent_loop = crate::r#loop::AgentLoop::new(
        Box::new(OrganStubProvider),
        crate::types::AgentConfig {
            model: "test-model".to_string(),
            system_prompt: Some("test".to_string()),
            system_prompt_split: None,
            max_turns: 5,
            tools: Vec::new(),
            models: std::collections::HashMap::new(),
            tool_fence_profession: None,
        },
    );
    agent_loop.set_config_path(cfg_path);
    agent_loop
}

fn organ_context(session_key: &str) -> crate::RequestContext {
    crate::RequestContext {
        channel: "web".to_string(),
        chat_id: "c1".to_string(),
        user: "u1".to_string(),
        session_key: session_key.to_string(),
        root_session_key: session_key.to_string(),
        correlation_id: None,
        async_callback: None,
        tool_path_base: None,
        approval_ref: None,
        secrets: std::sync::Arc::new(Vec::new()),
        tool_images: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        log_session_key: None,
    }
}

fn organ_usage_row(session_key: &str, input: i64, output: i64) -> nemesis_data::RequestLog {
    nemesis_data::RequestLog {
        id: 0,
        trace_id: format!("t-ub-{session_key}-{input}-{output}"),
        model: "test-model".to_string(),
        provider_type: String::new(),
        input_tokens: input,
        output_tokens: output,
        cache_creation_tokens: 0,
        cache_read_tokens: 0,
        total_cost_usd: 0.0,
        latency_ms: 1,
        status_code: 200,
        error_message: None,
        is_streaming: false,
        created_at: chrono::Local::now().timestamp(),
        pricing_model: String::new(),
        input_cost_usd: 0.0,
        output_cost_usd: 0.0,
        cache_creation_cost_usd: 0.0,
        cache_read_cost_usd: 0.0,
        first_token_ms: None,
        session_key: session_key.to_string(),
        reasoning_tokens: None,
    }
}

/// BUG-20261205-067：mode=reject 持续态撞闸不堆积 notice——出站 Error 每次
/// 照常，历史内同文 notice 恰一条（用户消息入史夹在两次撞闸之间）。
#[tokio::test]
async fn organ_reject_notice_not_duplicated_on_repeated_breaches() {
    let _logs = crate::test_support::capture_logs();
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");
    std::fs::write(
        &cfg_path,
        r#"{"usage":{"budget":{"daily_token_limit":100,"mode":"reject"}}}"#,
    )
    .unwrap();
    let ds = std::sync::Arc::new(
        nemesis_data::DataStore::open(&dir.path().join("ub-organ.db")).unwrap(),
    );
    // 今日 110 token ≥ 日上限 100（aggregate 口径 = input+creation+read+output）。
    ds.insert_request_log(&organ_usage_row("sess-ub", 60, 50))
        .unwrap();

    let mut agent_loop = organ_agent_loop(cfg_path);
    agent_loop.set_data_store(ds);
    let instance = crate::AgentInstance::new(crate::types::AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("test".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: Vec::new(),
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    });
    let ctx = organ_context("sess-ub");

    let err_of = |ev: crate::types::AgentEvent| match ev {
        crate::types::AgentEvent::Error(t) => t,
        other => panic!("expected AgentEvent::Error, got {other:?}"),
    };
    let t1 = err_of(
        agent_loop
            .check_usage_budget_round(&instance, &ctx)
            .expect("first breach stops"),
    );
    assert!(t1.contains("[用量配额已达上限]"), "got: {t1}");
    instance.add_user_message("再聊一句");
    let t2 = err_of(
        agent_loop
            .check_usage_budget_round(&instance, &ctx)
            .expect("second breach still stops"),
    );
    assert_eq!(t1, t2, "持续态出站文案稳定");
    let notice_count = instance
        .get_history()
        .iter()
        .filter(|t| t.role == "assistant" && t.content.contains("[用量配额已达上限]"))
        .count();
    assert_eq!(notice_count, 1, "notice 不得随消息数堆积");
}
