//! Extra tests for `api_usage` handlers — covers query parsing, JSON shape,
//! and the "DataStore not configured" branch.

use crate::api_handlers::AppState;
use crate::api_usage::{
    LogsQuery, TrendsQuery, UsageQuery, handle_api_usage_logs, handle_api_usage_pricing,
    handle_api_usage_summary, handle_api_usage_trends,
};
use crate::events::EventHub;
use crate::session::SessionManager;
use axum::Json;
use axum::extract::{Query, State};
use nemesis_data::DataStore;
use nemesis_data::RequestLog;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

// Helpers

fn make_state_no_data_store() -> Arc<AppState> {
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: None,
        home: None,
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("m".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: None,
        memory_manager: None,
        forge: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster: None,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    })
}

fn make_state_with_store(ds: Arc<DataStore>) -> Arc<AppState> {
    let s = AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: None,
        home: None,
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("m".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: Some(ds),
        memory_manager: None,
        forge: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster: None,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    };
    Arc::new(s)
}

fn open_store() -> (tempfile::TempDir, Arc<DataStore>) {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("usage.db");
    let ds = DataStore::open(&db_path).expect("open store");
    (dir, Arc::new(ds))
}

fn sample_log(trace: &str, model: &str, cost: f64, tokens: i64, ts: i64) -> RequestLog {
    RequestLog {
        id: 0,
        trace_id: trace.to_string(),
        model: model.to_string(),
        provider_type: "openai".to_string(),
        input_tokens: tokens,
        output_tokens: tokens * 2,
        cache_creation_tokens: 0,
        cache_read_tokens: 0,
        total_cost_usd: cost,
        latency_ms: 100,
        status_code: 200,
        error_message: None,
        is_streaming: false,
        created_at: ts,
        pricing_model: model.to_string(),
        input_cost_usd: cost * 0.6,
        output_cost_usd: cost * 0.4,
        cache_creation_cost_usd: 0.0,
        cache_read_cost_usd: 0.0,
        first_token_ms: None,
        session_key: "sess-a".to_string(),
        reasoning_tokens: None,
    }
}

fn now_ts() -> i64 {
    chrono::Local::now().timestamp()
}

// Summary — DataStore absent

#[tokio::test]
async fn summary_no_data_store_returns_error() {
    let state = make_state_no_data_store();
    let q = Query(UsageQuery {
        start: None,
        end: None,
    });
    let Json(v) = handle_api_usage_summary(State(state), q).await;
    assert_eq!(v["error"], "DataStore not configured");
}

// Summary — empty store

#[tokio::test]
async fn summary_empty_store_returns_zeros() {
    let (_dir, ds) = open_store();
    let state = make_state_with_store(ds);
    let now = now_ts();
    let q = Query(UsageQuery {
        start: Some(now - 3600),
        end: Some(now),
    });
    let Json(v) = handle_api_usage_summary(State(state), q).await;
    assert_eq!(v["status"], "success");
    assert_eq!(v["data"]["totalRequests"], 0);
    assert_eq!(v["data"]["successCount"], 0);
    assert_eq!(v["data"]["totalInputTokens"], 0);
    assert_eq!(v["data"]["totalOutputTokens"], 0);
    assert_eq!(v["data"]["totalCostUsd"], 0.0);
}

// Summary — with inserted log

#[tokio::test]
async fn summary_with_log_aggregates() {
    let (_dir, ds) = open_store();
    let now = now_ts();
    ds.insert_request_log(&sample_log("t1", "gpt-4", 0.01, 100, now - 60))
        .unwrap();
    let state = make_state_with_store(ds);
    let q = Query(UsageQuery {
        start: Some(now - 3600),
        end: Some(now + 60),
    });
    let Json(v) = handle_api_usage_summary(State(state), q).await;
    assert_eq!(v["status"], "success");
    assert_eq!(v["data"]["totalRequests"], 1);
    assert_eq!(v["data"]["successCount"], 1);
    assert_eq!(v["data"]["totalInputTokens"], 100);
    assert_eq!(v["data"]["totalOutputTokens"], 200);
    assert_eq!(v["data"]["totalCostUsd"], 0.01);
}

// Summary — default range (start/end None)

#[tokio::test]
async fn summary_default_range_no_panic() {
    let (_dir, ds) = open_store();
    let state = make_state_with_store(ds);
    let q = Query(UsageQuery {
        start: None,
        end: None,
    });
    let Json(v) = handle_api_usage_summary(State(state), q).await;
    assert_eq!(v["status"], "success");
}

// Summary — out-of-range log excluded

#[tokio::test]
async fn summary_excludes_out_of_range_logs() {
    let (_dir, ds) = open_store();
    let now = now_ts();
    // Old log far outside the requested window
    ds.insert_request_log(&sample_log("old", "gpt-4", 0.5, 999, now - 10_000_000))
        .unwrap();
    let state = make_state_with_store(ds);
    let q = Query(UsageQuery {
        start: Some(now - 60),
        end: Some(now + 60),
    });
    let Json(v) = handle_api_usage_summary(State(state), q).await;
    assert_eq!(v["data"]["totalRequests"], 0);
}

// Trends

#[tokio::test]
async fn trends_no_data_store_returns_error() {
    let state = make_state_no_data_store();
    let q = Query(TrendsQuery {
        start: None,
        end: None,
        group_by: None,
    });
    let Json(v) = handle_api_usage_trends(State(state), q).await;
    assert_eq!(v["error"], "DataStore not configured");
}

#[tokio::test]
async fn trends_empty_store_returns_empty_array() {
    let (_dir, ds) = open_store();
    let state = make_state_with_store(ds);
    let now = now_ts();
    let q = Query(TrendsQuery {
        start: Some(now - 3600),
        end: Some(now),
        group_by: Some("hour".to_string()),
    });
    let Json(v) = handle_api_usage_trends(State(state), q).await;
    assert_eq!(v["status"], "success");
    assert!(v["data"].is_array());
}

#[tokio::test]
async fn trends_with_log_hour_grouping() {
    let (_dir, ds) = open_store();
    let now = now_ts();
    ds.insert_request_log(&sample_log("t1", "gpt-4", 0.02, 50, now - 120))
        .unwrap();
    let state = make_state_with_store(ds);
    let q = Query(TrendsQuery {
        start: Some(now - 3600),
        end: Some(now + 60),
        group_by: Some("hour".to_string()),
    });
    let Json(v) = handle_api_usage_trends(State(state), q).await;
    assert_eq!(v["status"], "success");
    let arr = v["data"].as_array().unwrap();
    assert!(!arr.is_empty(), "expected at least one trend bucket");
    // Find the bucket with inputTokens > 0
    let hit = arr
        .iter()
        .find(|p| p["inputTokens"].as_i64().unwrap_or(0) > 0);
    assert!(hit.is_some(), "expected a non-empty bucket");
}

#[tokio::test]
async fn trends_with_day_grouping() {
    let (_dir, ds) = open_store();
    let now = now_ts();
    ds.insert_request_log(&sample_log("t1", "gpt-4", 0.02, 50, now - 60))
        .unwrap();
    let state = make_state_with_store(ds);
    let q = Query(TrendsQuery {
        start: Some(now - 86400 * 2),
        end: Some(now + 60),
        group_by: Some("day".to_string()),
    });
    let Json(v) = handle_api_usage_trends(State(state), q).await;
    assert_eq!(v["status"], "success");
    assert!(v["data"].is_array());
}

#[tokio::test]
async fn trends_default_group_by_is_hour() {
    let (_dir, ds) = open_store();
    let state = make_state_with_store(ds);
    let q = Query(TrendsQuery {
        start: None,
        end: None,
        group_by: None,
    });
    let Json(v) = handle_api_usage_trends(State(state), q).await;
    assert_eq!(v["status"], "success");
}

// Logs

#[tokio::test]
async fn logs_no_data_store_returns_error() {
    let state = make_state_no_data_store();
    let q = Query(LogsQuery {
        start: None,
        end: None,
        page: None,
        page_size: None,
        model: None,
        status: None,
        session: None,
    });
    let Json(v) = handle_api_usage_logs(State(state), q).await;
    assert_eq!(v["error"], "DataStore not configured");
}

#[tokio::test]
async fn logs_empty_store_returns_empty_list() {
    let (_dir, ds) = open_store();
    let state = make_state_with_store(ds);
    let now = now_ts();
    let q = Query(LogsQuery {
        start: Some(now - 3600),
        end: Some(now),
        page: None,
        page_size: None,
        model: None,
        status: None,
        session: None,
    });
    let Json(v) = handle_api_usage_logs(State(state), q).await;
    assert_eq!(v["status"], "success");
    assert_eq!(v["data"]["total"], 0);
    assert!(v["data"]["logs"].is_array());
    assert_eq!(v["data"]["page"], 1);
    assert_eq!(v["data"]["pageSize"], 20);
}

#[tokio::test]
async fn logs_with_inserted_entries() {
    let (_dir, ds) = open_store();
    let now = now_ts();
    ds.insert_request_log(&sample_log("t1", "gpt-4", 0.01, 10, now - 60))
        .unwrap();
    ds.insert_request_log(&sample_log("t2", "claude", 0.02, 20, now - 30))
        .unwrap();
    let state = make_state_with_store(ds);
    let q = Query(LogsQuery {
        start: Some(now - 3600),
        end: Some(now + 60),
        page: Some(1),
        page_size: Some(10),
        model: None,
        status: None,
        session: None,
    });
    let Json(v) = handle_api_usage_logs(State(state), q).await;
    assert_eq!(v["data"]["total"], 2);
    let logs = v["data"]["logs"].as_array().unwrap();
    assert_eq!(logs.len(), 2);
    // First row should have a model field
    assert!(
        logs[0]["model"].as_str().unwrap() == "gpt-4"
            || logs[0]["model"].as_str().unwrap() == "claude"
    );
}

#[tokio::test]
async fn logs_page_size_clamped_to_100() {
    let (_dir, ds) = open_store();
    let now = now_ts();
    let state = make_state_with_store(ds);
    let q = Query(LogsQuery {
        start: Some(now - 3600),
        end: Some(now),
        page: None,
        page_size: Some(500),
        model: None,
        status: None,
        session: None,
    });
    let Json(v) = handle_api_usage_logs(State(state), q).await;
    assert_eq!(v["data"]["pageSize"], 100);
}

#[tokio::test]
async fn logs_page_below_one_becomes_one() {
    let (_dir, ds) = open_store();
    let now = now_ts();
    let state = make_state_with_store(ds);
    let q = Query(LogsQuery {
        start: Some(now - 3600),
        end: Some(now),
        page: Some(-3),
        page_size: None,
        model: None,
        status: None,
        session: None,
    });
    let Json(v) = handle_api_usage_logs(State(state), q).await;
    assert_eq!(v["data"]["page"], 1);
}

#[tokio::test]
async fn logs_negative_page_size_becomes_one() {
    // BUG-20261108-025 回归锁：page_size 只 .min(100) 钳上界的半截钳制
    // 让负值透传 store → LIMIT -N 是 SQLite「无上限」语义（时间窗全量
    // 单次返回）。clamp(1, 100) 后 -1 必须落 1。
    let (_dir, ds) = open_store();
    let now = now_ts();
    let state = make_state_with_store(ds);
    let q = Query(LogsQuery {
        start: Some(now - 3600),
        end: Some(now),
        page: None,
        page_size: Some(-1),
        model: None,
        status: None,
        session: None,
    });
    let Json(v) = handle_api_usage_logs(State(state), q).await;
    assert_eq!(v["data"]["pageSize"], 1);
}

#[tokio::test]
async fn logs_default_range_used() {
    let (_dir, ds) = open_store();
    let state = make_state_with_store(ds);
    let q = Query(LogsQuery {
        start: None,
        end: None,
        page: None,
        page_size: None,
        model: None,
        status: None,
        session: None,
    });
    let Json(v) = handle_api_usage_logs(State(state), q).await;
    assert_eq!(v["status"], "success");
}

// Query-struct construction (cheap sanity)

#[test]
fn usage_query_deserialize() {
    let q: UsageQuery = serde_json::from_str(r#"{"start": 100, "end": 200}"#).unwrap();
    assert_eq!(q.start, Some(100));
    assert_eq!(q.end, Some(200));
}

#[test]
fn trends_query_deserialize_with_group_by() {
    let q: TrendsQuery = serde_json::from_str(r#"{"group_by": "day"}"#).unwrap();
    assert_eq!(q.group_by.as_deref(), Some("day"));
}

#[test]
fn logs_query_deserialize_all_fields() {
    let q: LogsQuery =
        serde_json::from_str(r#"{"start": 1, "end": 2, "page": 3, "page_size": 4}"#).unwrap();
    assert_eq!(q.page, Some(3));
    assert_eq!(q.page_size, Some(4));
}

#[test]
fn usage_query_empty_json_ok() {
    let q: UsageQuery = serde_json::from_str("{}").unwrap();
    assert!(q.start.is_none());
    assert!(q.end.is_none());
}

// Pricing — layered table endpoint

#[tokio::test]
async fn pricing_returns_embedded_table() {
    let Json(v) = handle_api_usage_pricing(State(make_state_no_data_store())).await;
    assert_eq!(v["status"], "success");
    // 无 DataStore → 仅内置表 + meta null。
    assert!(v["meta"].is_null());
    let entries = v["data"].as_array().expect("data array");
    // pricing-embed 关（IoT 裁剪，workspace default-features=false + 消费方
    // opt-in）：内置层为空表是诚实契约（成本恒 0.0，绝不瞎猜）——断言空面
    // 后提前返回；开 = 走全量表断言。两态都跑，无 cfg 静默消失。
    if nemesis_data::embedded_source().contains("not embedded") {
        assert!(
            entries.is_empty(),
            "pricing-embed off → built-in layer must be empty, got {}",
            entries.len()
        );
        return;
    }
    // 全量精简表（LiteLLM 派生，~2800 条）：钉下限防快照意外缩水，不钉
    // 精确数（上游增减是常态）——与 nemesis-data pricing/tests.rs 的
    // embedded_table_loads_and_is_sane 同一约定。
    assert!(
        entries.len() >= 1000,
        "expected full embedded table (>=1000), got {}",
        entries.len()
    );
    assert!(entries.iter().all(|e| e["source"] == "embedded"));

    let gpt = entries
        .iter()
        .find(|e| e["modelId"] == "gpt-4o")
        .expect("gpt-4o present");
    assert_eq!(gpt["inputCostPerMillion"], 2.5);
    assert_eq!(gpt["outputCostPerMillion"], 10.0);
    // LiteLLM 派生条目的 displayName = provider 字符串（pricing_lite.rs；
    // 全量表起，精选表时代的人工名 "GPT-4o" 不复存在）。
    assert_eq!(gpt["displayName"], "openai");
    // Aliases field is always present (may be empty for OpenAI entries).
    assert!(gpt["aliases"].is_array());

    let ds = entries
        .iter()
        .find(|e| e["modelId"] == "deepseek-chat")
        .expect("deepseek-chat present");
    // 市场价会漂移（deepseek cache-read 0.03→0.028，快照随之更新）——
    // 只钉字段形状：数值存在且非负，不钉精确价。
    let ds_cache = ds["cacheReadCostPerMillion"]
        .as_f64()
        .expect("cache read numeric");
    assert!(ds_cache >= 0.0, "cache read price must be non-negative");
    // 上游快照已自带裸名 deepseek-chat（无 aliases，同义名靠
    // lookup 后缀匹配）；aliases 序列化改钉 extras 精选条目（带反查别名，
    // 与 nemesis-data pricing/tests.rs 的 aliases 钉法对齐）。
    assert!(ds["aliases"].is_array());
    let dsv = entries
        .iter()
        .find(|e| e["modelId"] == "deepseek-v3.2")
        .expect("deepseek-v3.2 (extras) present");
    assert!(
        dsv["aliases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "deepseek/deepseek-v3.2")
    );

    // Optional token limits round-trip as null or number.
    for e in entries {
        assert!(e["maxInputTokens"].is_null() || e["maxInputTokens"].is_i64());
        assert!(e["maxOutputTokens"].is_null() || e["maxOutputTokens"].is_i64());
    }
}

// Pricing — management endpoints (custom CRUD / import / update gate)

use crate::api_usage::{
    PricingCustomRemoveBody, PricingUpdateBody, handle_api_usage_pricing_custom_remove,
    handle_api_usage_pricing_custom_upsert, handle_api_usage_pricing_import,
    handle_api_usage_pricing_update,
};

fn custom_entry(model_id: &str, input: f64) -> nemesis_data::ModelPricing {
    nemesis_data::ModelPricing {
        model_id: model_id.to_string(),
        display_name: "custom".to_string(),
        input_cost_per_million: input,
        output_cost_per_million: input * 2.0,
        cache_read_cost_per_million: 0.0,
        cache_creation_cost_per_million: 0.0,
        max_input_tokens: None,
        max_output_tokens: None,
        aliases: Vec::new(),
        price_tiers: None,
    }
}

#[tokio::test]
async fn pricing_layered_view_with_store_and_custom_override() {
    let (_dir, ds) = open_store();
    // 预置自定义条目覆盖内置 gpt-4o。
    ds.pricing()
        .upsert_custom(custom_entry("gpt-4o", 123.0))
        .unwrap();
    let state = make_state_with_store(ds);

    // 基线：无 DataStore → 纯内置表条数（全量精简表条数随快照漂移，
    // 钉精确数必朽——用相对断言钉「覆盖不新增」这一真不变量）。
    let Json(base) = handle_api_usage_pricing(State(make_state_no_data_store())).await;
    let baseline = base["data"].as_array().unwrap().len();

    let Json(v) = handle_api_usage_pricing(State(state)).await;
    assert_eq!(v["status"], "success");
    let entries = v["data"].as_array().unwrap();
    // 自定义只覆盖了内置 gpt-4o 条目 → 合并视图条数与纯内置表一致
    // （「覆盖不新增」真不变量）。pricing-embed 关（IoT 裁剪）时内置层
    // 为空表、gpt-4o 不在其中 → 自定义是新增一条（baseline + 1），
    // 同样诚实。
    if nemesis_data::embedded_source().contains("not embedded") {
        assert_eq!(entries.len(), baseline + 1, "empty built-in + custom = +1");
    } else {
        assert_eq!(
            entries.len(),
            baseline,
            "override must not duplicate the entry"
        );
    }
    let gpt = entries.iter().find(|e| e["modelId"] == "gpt-4o").unwrap();
    assert_eq!(gpt["source"], "custom");
    assert_eq!(gpt["inputCostPerMillion"], 123.0);

    let custom_list = v["custom"].as_array().unwrap();
    assert_eq!(custom_list.len(), 1);
    assert_eq!(custom_list[0]["modelId"], "gpt-4o");

    // meta 有字段（尚未下载 → 值为 null）。
    assert!(v["meta"].is_object());
    assert!(v["meta"]["entryCount"].is_i64() || v["meta"]["entryCount"].is_null());
}

#[tokio::test]
async fn pricing_custom_upsert_and_remove_endpoints() {
    let (_dir, ds) = open_store();
    let state = make_state_with_store(ds.clone());

    // upsert（含 provider/ 形状 modelId —— JSON body 免 URL 编码）。
    let Json(v) = handle_api_usage_pricing_custom_upsert(
        State(state.clone()),
        Json(custom_entry("zhipu/glm-4.7", 6.0)),
    )
    .await;
    assert_eq!(v["status"], "success");
    assert_eq!(ds.pricing().list_custom().len(), 1);

    // 幂等 upsert。
    let Json(v) = handle_api_usage_pricing_custom_upsert(
        State(state.clone()),
        Json(custom_entry("zhipu/glm-4.7", 7.0)),
    )
    .await;
    assert_eq!(v["status"], "success");
    assert_eq!(ds.pricing().list_custom().len(), 1);
    assert_eq!(ds.pricing().list_custom()[0].input_cost_per_million, 7.0);

    // 空 modelId 拒绝。
    let Json(v) =
        handle_api_usage_pricing_custom_upsert(State(state.clone()), Json(custom_entry("  ", 1.0)))
            .await;
    assert!(v["error"].is_string());

    // remove 存在 / 不存在。
    let Json(v) = handle_api_usage_pricing_custom_remove(
        State(state.clone()),
        Json(PricingCustomRemoveBody {
            model_id: "zhipu/glm-4.7".to_string(),
        }),
    )
    .await;
    assert_eq!(v["removed"], true);
    let Json(v) = handle_api_usage_pricing_custom_remove(
        State(state),
        Json(PricingCustomRemoveBody {
            model_id: "zhipu/glm-4.7".to_string(),
        }),
    )
    .await;
    assert!(v["error"].is_string(), "removing missing entry must error");
}

// （内部专项）：阶梯价 WSAPI 全链路——upsert 载荷携带
// price_tiers（serde 原名透传）→ 落盘 → /api/usage/pricing 视图以
// priceTiers 投影回前端（None 字段按 null 投影，前端按继承渲染）。
#[tokio::test]
async fn pricing_tier_upsert_roundtrip_and_view_projection() {
    let (_dir, ds) = open_store();
    let state = make_state_with_store(ds.clone());

    let mut entry = custom_entry("tiered-model", 1.0);
    entry.price_tiers = Some(vec![nemesis_data::PriceTier {
        min_prompt_tokens: 200_000,
        input_cost_per_million: Some(3.0),
        output_cost_per_million: None, // None = 继承基础价（null 投影）
        cache_read_cost_per_million: None,
        cache_creation_cost_per_million: None,
    }]);
    let Json(v) = handle_api_usage_pricing_custom_upsert(State(state.clone()), Json(entry)).await;
    assert_eq!(v["status"], "success");

    // 落盘层保留完整档位。
    let stored = &ds.pricing().list_custom()[0];
    let tiers = stored.price_tiers.as_ref().expect("tiers persisted");
    assert_eq!(tiers[0].min_prompt_tokens, 200_000);
    assert_eq!(tiers[0].output_cost_per_million, None);

    // 合并视图 priceTiers 投影：camelCase 字段名 + null 继承语义。
    let Json(view) = handle_api_usage_pricing(State(state)).await;
    let row = view["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["modelId"] == "tiered-model")
        .expect("custom entry visible in merged view");
    let projected = &row["priceTiers"];
    assert!(projected.is_array(), "tiers must project to the view");
    let t0 = &projected[0];
    assert_eq!(t0["minPromptTokens"], 200_000);
    assert_eq!(t0["inputCostPerMillion"], 3.0);
    assert!(
        t0["outputCostPerMillion"].is_null(),
        "None field must project as null (inherit)"
    );

    // 无阶梯条目：priceTiers 投影为 null（前端按单一价渲染）。
    let Json(v2) = handle_api_usage_pricing_custom_upsert(
        State(make_state_with_store(ds)),
        Json(custom_entry("plain-model", 2.0)),
    )
    .await;
    assert_eq!(v2["status"], "success");
}

// BUG-20261227-070 残留面闭合回归锁：meta 投影必须透出 lastAttemptOk，
// 且与存储旗标同态——导入成功 = Some(true)（provenance 语义），失败留痕
// （127.0.0.1:1 端口拒绝，离线稳定）= Some(false)（尝试语义，前端据此换
// 诚实标签）。
#[tokio::test]
async fn pricing_meta_projection_carries_last_attempt_ok() {
    let (_dir, ds) = open_store();
    let state = make_state_with_store(ds.clone());

    // 初始：无下载层（None）→ 投影缺省 provenance 分支（None → JSON null）。
    let Json(v) = handle_api_usage_pricing(State(state.clone())).await;
    assert_eq!(v["meta"]["lastAttemptOk"], serde_json::Value::Null);

    // 成功导入 100 条（过条目闸）→ 旗标 Some(true)。
    let mut body = String::from("{");
    for i in 0..100 {
        if i > 0 {
            body.push(',');
        }
        body.push_str(&format!(
            r#""imp-model-{i}": {{"input_cost_per_token": 1e-06, "output_cost_per_token": 2e-06, "mode": "chat"}}"#
        ));
    }
    body.push('}');
    let Json(v) = handle_api_usage_pricing_import(State(state.clone()), body).await;
    assert_eq!(v["status"], "success");
    let Json(v) = handle_api_usage_pricing(State(state.clone())).await;
    assert_eq!(v["meta"]["lastAttemptOk"], true);
    assert!(v["meta"]["fetchedAt"].is_i64());

    // 失败更新（端口拒绝）→ 旗标 Some(false)，表格未变。
    let Json(v) = handle_api_usage_pricing_update(
        State(state.clone()),
        Some(Json(PricingUpdateBody {
            url: Some("http://127.0.0.1:1/prices".into()),
        })),
    )
    .await;
    assert!(v["error"].is_string());
    let Json(v) = handle_api_usage_pricing(State(state)).await;
    assert_eq!(v["meta"]["lastAttemptOk"], false);
    assert_eq!(ds.pricing().list_downloaded().unwrap().len(), 100);
}

#[tokio::test]
async fn pricing_import_parses_litellm_body() {
    let (_dir, ds) = open_store();
    let state = make_state_with_store(ds.clone());

    // BUG-20261118-157 条目数闸（<100 = 疑似劫持页/截断 payload，拒收）：
    // 导入体须达真表量级——合成 100 条 chat + 1 条 embedding（后者应被滤），
    // gpt-4o 保留真实价供 ×1e6 换算断言。
    let mut body = String::from(
        r#"{
      "gpt-4o": {
        "input_cost_per_token": 2.5e-06,
        "output_cost_per_token": 1e-05,
        "litellm_provider": "openai",
        "mode": "chat"
      },
      "text-embedding-3-small": {
        "input_cost_per_token": 2e-08,
        "output_cost_per_token": 0.0,
        "mode": "embedding"
      }"#,
    );
    for i in 0..99 {
        body.push_str(&format!(
            ",\n  \"bulk-model-{i}\": {{\n    \"input_cost_per_token\": {},\n    \"output_cost_per_token\": {},\n    \"mode\": \"chat\"\n  }}",
            1e-6 + i as f64 * 1e-7,
            2e-6 + i as f64 * 1e-7,
        ));
    }
    body.push_str("\n}");
    let Json(v) = handle_api_usage_pricing_import(State(state.clone()), body).await;
    assert_eq!(v["status"], "success");
    assert_eq!(v["data"]["entryCount"], 100, "embedding entry filtered out");
    let dl = ds.pricing().list_downloaded().unwrap();
    assert_eq!(dl.len(), 100);
    assert!(
        dl.iter().all(|e| e.model_id != "text-embedding-3-small"),
        "embedding entry filtered out"
    );
    let gpt4o = dl
        .iter()
        .find(|e| e.model_id == "gpt-4o")
        .expect("gpt-4o present");
    assert!((gpt4o.input_cost_per_million - 2.5).abs() < 1e-9);

    // 坏 body → error，下载层保留。
    let Json(v) = handle_api_usage_pricing_import(State(state), "{broken".to_string()).await;
    assert!(v["error"].is_string());
    assert_eq!(ds.pricing().list_downloaded().unwrap().len(), 100);
}

#[tokio::test]
async fn pricing_update_requires_data_store() {
    let state = make_state_no_data_store();
    let Json(v) =
        handle_api_usage_pricing_update(State(state), Some(Json(PricingUpdateBody { url: None })))
            .await;
    assert_eq!(v["error"], "DataStore not configured");
}

// Log detail endpoint + filters

use crate::api_usage::handle_api_usage_log_detail;

/// 列表响应包含新字段（分项成本 / pricingModel / firstTokenMs / sessionKey）。
#[tokio::test]
async fn logs_json_includes_a3_fields() {
    let (_dir, ds) = open_store();
    let now = now_ts();
    let mut log = sample_log("t-a3", "glm-4.7", 0.02, 50, now - 60);
    log.first_token_ms = Some(320);
    log.status_code = 500;
    log.error_message = Some("boom".to_string());
    ds.insert_request_log(&log).unwrap();
    let state = make_state_with_store(ds);

    let q = Query(LogsQuery {
        start: Some(now - 3600),
        end: Some(now + 60),
        page: None,
        page_size: None,
        model: None,
        status: None,
        session: None,
    });
    let Json(v) = handle_api_usage_logs(State(state), q).await;
    let row = &v["data"]["logs"][0];
    assert_eq!(row["pricingModel"], "glm-4.7");
    assert_eq!(row["sessionKey"], "sess-a");
    assert_eq!(row["firstTokenMs"], 320);
    assert_eq!(row["inputCostUsd"], 0.012);
    assert_eq!(row["outputCostUsd"], 0.008);
    assert_eq!(row["errorMessage"], "boom");
}

/// LogsQuery 的 model/status/session 过滤参数经 handler 生效。
#[tokio::test]
async fn logs_filters_via_query_params() {
    let (_dir, ds) = open_store();
    let now = now_ts();
    let mut err = sample_log("t-err", "gpt-4", 0.01, 10, now - 60);
    err.status_code = 500;
    ds.insert_request_log(&err).unwrap();
    ds.insert_request_log(&sample_log("t-ok", "claude-3", 0.02, 20, now - 30))
        .unwrap();
    let state = make_state_with_store(ds);

    // model 子串。
    let q = Query(LogsQuery {
        start: Some(now - 3600),
        end: Some(now + 60),
        page: None,
        page_size: None,
        model: Some("gpt".to_string()),
        status: None,
        session: None,
    });
    let Json(v) = handle_api_usage_logs(State(state.clone()), q).await;
    assert_eq!(v["data"]["total"], 1);

    // status 精确。
    let q = Query(LogsQuery {
        start: Some(now - 3600),
        end: Some(now + 60),
        page: None,
        page_size: None,
        model: None,
        status: Some(500),
        session: None,
    });
    let Json(v) = handle_api_usage_logs(State(state.clone()), q).await;
    assert_eq!(v["data"]["total"], 1);
    assert_eq!(v["data"]["logs"][0]["traceId"], "t-err");

    // session 子串：两行 session 都是 sess-a → 都命中；换不存在的 → 0。
    let q = Query(LogsQuery {
        start: Some(now - 3600),
        end: Some(now + 60),
        page: None,
        page_size: None,
        model: None,
        status: None,
        session: Some("sess-a".to_string()),
    });
    let Json(v) = handle_api_usage_logs(State(state.clone()), q).await;
    assert_eq!(v["data"]["total"], 2);

    let q = Query(LogsQuery {
        start: Some(now - 3600),
        end: Some(now + 60),
        page: None,
        page_size: None,
        model: None,
        status: None,
        session: Some("no-such-sess".to_string()),
    });
    let Json(v) = handle_api_usage_logs(State(state), q).await;
    assert_eq!(v["data"]["total"], 0);
}

/// 详情端点：命中 → 全字段 data；未命中 → error；无 DataStore → error。
#[tokio::test]
async fn log_detail_found_missing_and_no_store() {
    let (_dir, ds) = open_store();
    let now = now_ts();
    let mut log = sample_log("t-detail", "glm-4.7", 0.03, 70, now - 60);
    log.first_token_ms = Some(180);
    ds.insert_request_log(&log).unwrap();
    // 拿真实 id（AUTOINCREMENT 从 1 起）。
    let id = ds
        .query_logs(0, now + 60, 1, 10, &nemesis_data::LogFilter::default())
        .unwrap()
        .0[0]
        .id;
    let state = make_state_with_store(ds);

    // 命中：data 带字段。
    let Json(v) = handle_api_usage_log_detail(State(state.clone()), axum::extract::Path(id)).await;
    assert_eq!(v["status"], "success");
    assert_eq!(v["data"]["traceId"], "t-detail");
    assert_eq!(v["data"]["pricingModel"], "glm-4.7");
    assert_eq!(v["data"]["sessionKey"], "sess-a");
    assert_eq!(v["data"]["firstTokenMs"], 180);

    // 未命中。
    let Json(v) =
        handle_api_usage_log_detail(State(state.clone()), axum::extract::Path(999_999)).await;
    assert!(v["error"].is_string(), "missing id must error");

    // 无 DataStore。
    let Json(v) =
        handle_api_usage_log_detail(State(make_state_no_data_store()), axum::extract::Path(1))
            .await;
    assert_eq!(v["error"], "DataStore not configured");
}

// ---------------------------------------------------------------------------
// default_window_start —— BUG-20261126-082 回归锁：用户可控 end 饱和减
// ---------------------------------------------------------------------------

#[test]
fn default_window_start_saturates_on_huge_negative_end() {
    use crate::api_usage::default_window_start;

    // 用户 start 优先，end 任意值不参与缺省算术。
    assert_eq!(default_window_start(5, Some(100)), 100);
    assert_eq!(default_window_start(i64::MIN, Some(0)), 0);

    // 常规缺省：end − 86400。
    assert_eq!(default_window_start(2_000_000_000, None), 1_999_913_600);

    // i64::MIN：旧裸减形态此处 debug panic / release 回绕成巨大正值
    // （start > end 恒空窗假象）；现在饱和为 i64::MIN 不炸。
    assert_eq!(default_window_start(i64::MIN, None), i64::MIN);

    // 邻界：i64::MIN + 86400 是裸减恰好不再溢出的第一点。
    assert_eq!(default_window_start(i64::MIN + 86_400, None), i64::MIN);
    assert_eq!(default_window_start(i64::MIN + 86_401, None), i64::MIN + 1);
}
