//! DataStore usage 层覆盖率补充测试（compute_cost_usd 包装 / 工具健康
//! 零调用分支 / get_request_log / pricing 访问器）。

use std::path::PathBuf;

use chrono::{Datelike, TimeZone};

use crate::models::ModelToolHealth;
use crate::usage_store::DataStore;

fn temp_db_path(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "nemesis_data_cov_{}_{}_{}.db",
        tag,
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    ));
    let _ = std::fs::remove_file(&path);
    path
}

fn open_store(tag: &str) -> (DataStore, PathBuf) {
    let path = temp_db_path(tag);
    let store = DataStore::open(&path).expect("open temp DataStore");
    (store, path)
}

/// compute_cost_usd 包装层：已知模型走分层查表算出正成本。
#[cfg(feature = "pricing-embed")]
#[test]
fn compute_cost_usd_known_model_matches_layered_table() {
    let (store, path) = open_store("cost_known");
    let table = crate::pricing::PricingTable::embedded();
    let entry = table
        .entries()
        .iter()
        .find(|e| e.input_cost_per_million > 0.0 && e.output_cost_per_million > 0.0)
        .expect("embedded table has a priced entry");

    let cost = store.compute_cost_usd(&entry.model_id, 1_000_000, 1_000_000, 0, 0);
    assert!(cost > 0.0, "expected positive cost, got {cost}");
    let expected = entry.input_cost_per_million + entry.output_cost_per_million;
    assert!(
        (cost - expected).abs() < 1e-6,
        "cost {cost} != layered expected {expected}"
    );
    let _ = std::fs::remove_file(path);
}

/// compute_cost_usd 包装层：未知模型诚实退 0.0（成本是观测数据，不猜）。
#[test]
fn compute_cost_usd_unknown_model_returns_zero() {
    let (store, path) = open_store("cost_unknown");
    let cost = store.compute_cost_usd("no/such-model-xyz", 1000, 1000, 0, 0);
    assert_eq!(cost, 0.0);
    let _ = std::fs::remove_file(path);
}

/// pricing() 访问器返回同层价目表（可读元数据 + 可查表）。
#[test]
fn pricing_accessor_exposes_layered_store() {
    let (store, path) = open_store("pricing_accessor");
    let pricing = store.pricing();
    assert!(pricing.list_custom().is_empty());
    assert!(pricing.lookup("no/such-model-xyz").is_none());
    let _ = std::fs::remove_file(path);
}

/// query_model_tool_health：tool_calls=0 的行（只补 validation_failures，
/// 经裸 SQL 直插模拟）failure_rate 走 0.0 分支（除零保护）。
#[test]
fn model_tool_health_zero_calls_branch_yields_zero_rate() {
    let (store, path) = open_store("health_zero_calls");
    // 直接造一行 tool_calls=0 的记录（API 语义每次调用 tool_calls+1，
    // 只有 schema 层手工数据能出现 0 调用）。
    {
        let db_path = path.to_string_lossy().to_string();
        let raw = rusqlite::Connection::open(&db_path).expect("raw conn");
        // 行日期相对今天回退 30 天：查询窗 60 天，行日期随 cutoff 同步
        // 移动、永在窗内。硬编码日历日是午夜定时炸弹——'' 被
        // now-60d 在 00:00Z 越过，coverage 真红（00:40Z）。
        let day = (chrono::Local::now() - chrono::Duration::days(30))
            .format("%Y-%m-%d")
            .to_string();
        raw.execute(
            &format!(
                "INSERT INTO tool_validation_stats (day, model, tool_calls, validation_failures)
                 VALUES ('{day}', 'probe-model', 0, 3)"
            ),
            [],
        )
        .expect("insert zero-call row");
    }

    let rows = store.query_model_tool_health(60).expect("query health");
    let row = rows
        .iter()
        .find(|r: &&ModelToolHealth| r.model == "probe-model")
        .expect("zero-call model row present");
    assert_eq!(row.tool_calls, 0);
    assert_eq!(row.validation_failures, 3);
    assert_eq!(row.failure_rate, 0.0);
    let _ = std::fs::remove_file(path);
}

/// get_request_log：命中返回行，未命中返回 None（不走 Err 通道）。
#[test]
fn get_request_log_hit_and_miss() {
    let (store, path) = open_store("get_log");

    let log = crate::RequestLog {
        id: 0,
        trace_id: "tr-cov".to_string(),
        model: "m".to_string(),
        provider_type: "openai".to_string(),
        input_tokens: 10,
        output_tokens: 5,
        cache_creation_tokens: 0,
        cache_read_tokens: 0,
        total_cost_usd: 0.0,
        latency_ms: 7,
        status_code: 200,
        error_message: None,
        is_streaming: false,
        created_at: 1_700_000_000_000,
        pricing_model: String::new(),
        input_cost_usd: 0.0,
        output_cost_usd: 0.0,
        cache_creation_cost_usd: 0.0,
        cache_read_cost_usd: 0.0,
        first_token_ms: None,
        session_key: "agent:main:s1".to_string(),
        reasoning_tokens: None,
    };
    store.insert_request_log(&log).expect("insert");

    let hit = store.get_request_log(1).expect("query by id");
    assert!(hit.is_some());
    assert_eq!(hit.unwrap().trace_id, "tr-cov");

    let miss = store.get_request_log(999_999).expect("query by id");
    assert!(miss.is_none());
    let _ = std::fs::remove_file(path);
}

// ===========================================================================
// Wave4 覆盖批次：查询/聚合/保留清理层（query_summary / query_trends /
// query_logs / aggregate_session_usage(_by_task) / record_tool_validation /
// retention_sweep / compute_cost_breakdown）。时间戳一律用秒（与
// unixepoch / retention cutoff 同单位）。
// ===========================================================================

use crate::models::LogFilter;

fn w4_log(model: &str, created_at: i64, session_key: &str, status: i32) -> crate::RequestLog {
    crate::RequestLog {
        id: 0,
        trace_id: format!("tr-{model}-{created_at}"),
        model: model.to_string(),
        provider_type: "openai".to_string(),
        input_tokens: 100,
        output_tokens: 40,
        cache_creation_tokens: 10,
        cache_read_tokens: 30,
        total_cost_usd: 0.5,
        latency_ms: 33,
        status_code: status,
        error_message: None,
        is_streaming: true,
        created_at,
        pricing_model: String::new(),
        input_cost_usd: 0.0,
        output_cost_usd: 0.0,
        cache_creation_cost_usd: 0.0,
        cache_read_cost_usd: 0.0,
        first_token_ms: Some(12),
        session_key: session_key.to_string(),
        reasoning_tokens: None,
    }
}

/// query_summary：聚合计数/Token/成本，且 cache_hit_rate = 缓存读/总输入
/// （input + creation + read，三协议族统一口径）、总输入为零时回 0.0
/// （除零保护分支）。
#[test]
fn query_summary_aggregates_and_computes_cache_hit_rate() {
    let (store, path) = open_store("w4_summary");
    let now = chrono::Utc::now().timestamp();
    store
        .insert_request_log(&w4_log("m/a", now - 10, "s1", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/b", now - 5, "s2", 500))
        .unwrap();

    let sum = store
        .query_summary(now - 60, now + 60)
        .expect("query_summary");
    assert_eq!(sum.total_requests, 2);
    assert_eq!(sum.success_count, 1, "只有 200 计成功");
    assert_eq!(sum.total_input_tokens, 200);
    assert_eq!(sum.total_output_tokens, 80);
    assert_eq!(sum.total_cache_creation_tokens, 20);
    assert_eq!(sum.total_cache_read_tokens, 60);
    assert!((sum.total_cost_usd - 1.0).abs() < 1e-9);
    assert!(
        (sum.cache_hit_rate - 60.0 / 280.0).abs() < 1e-9,
        "60/(200+20+60)={}",
        sum.cache_hit_rate
    );

    // 零缓存行 → 分子 0 → 0.0（分母含纯输入仍 >0）。
    store
        .insert_request_log(&crate::RequestLog {
            cache_creation_tokens: 0,
            cache_read_tokens: 0,
            ..w4_log("m/c", now - 1, "s3", 200)
        })
        .unwrap();
    let sum2 = store.query_summary(now - 2, now).expect("narrow window");
    assert_eq!(sum2.total_requests, 1);
    assert_eq!(sum2.cache_hit_rate, 0.0, "零缓存 token 命中率为 0.0");
    let _ = std::fs::remove_file(path);
}

/// query_trends：hour 与 day 两个分组臂各出点，字段投影齐全。
#[test]
fn query_trends_groups_by_hour_and_day() {
    let (store, path) = open_store("w4_trends");
    // 固定在某个 UTC 整点内的两个时刻（同 hour/同 day 各聚成一桶）。
    let base = 1_770_000_000_i64; // 秒
    store
        .insert_request_log(&w4_log("m/a", base, "s1", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/a", base + 60, "s1", 200))
        .unwrap();

    let hourly = store
        .query_trends(base - 3600, base + 3600, "hour")
        .expect("hour trends");
    assert_eq!(hourly.len(), 1, "同小时聚合为一点：{hourly:?}");
    assert!(
        hourly[0].label.ends_with(":00:00"),
        "小时标签形态：{}",
        hourly[0].label
    );
    assert_eq!(hourly[0].request_count, 2);
    assert_eq!(hourly[0].input_tokens, 200);

    let daily = store
        .query_trends(base - 86400, base + 86400, "day")
        .expect("day trends");
    assert_eq!(daily.len(), 1, "同天聚合为一点：{daily:?}");
    assert_eq!(
        daily[0].label.len(),
        10,
        "日期标签 YYYY-MM-DD：{}",
        daily[0].label
    );
    assert!((daily[0].total_cost_usd - 1.0).abs() < 1e-9);

    // 未知 group_by 走 day 分支（_ 臂）。
    let other = store
        .query_trends(base - 86400, base + 86400, "week")
        .expect("fallback trends");
    assert_eq!(other.len(), 1);
    let _ = std::fs::remove_file(path);
}

/// BUG-20261110-045 回归锁：趋势分桶与标签必须走**本地墙钟**（与前端选窗
/// 「今天」=本地零点同源），不是 UTC——修复前 strftime 无 'localtime'，
/// UTC+8 机器上小时标签整体偏 8h、日桶在本地 16:00（UTC 零点）切日。
/// 期望值用 chrono::Local 现场推导（时区无关：任何机器上期望=本机本地
/// 预期；UTC CI 上新旧行为重合恒绿，非 UTC 机器上修复前必红）。
#[test]
fn query_trends_buckets_and_labels_use_local_wall_clock() {
    let (store, path) = open_store("w4_trends_local");
    let base = 1_770_000_000_i64; // 秒
    store
        .insert_request_log(&w4_log("m/a", base, "s1", 200))
        .unwrap();

    let local = chrono::Local
        .timestamp_opt(base, 0)
        .single()
        .expect("in-range");

    let hourly = store
        .query_trends(base - 3600, base + 3600, "hour")
        .expect("hour trends");
    assert_eq!(hourly.len(), 1, "同小时聚合为一点：{hourly:?}");
    assert_eq!(
        hourly[0].label,
        local.format("%Y-%m-%dT%H:00:00").to_string(),
        "小时标签必须是本地墙钟小时：{}",
        hourly[0].label
    );

    let daily = store
        .query_trends(base - 86400, base + 86400, "day")
        .expect("day trends");
    assert_eq!(daily.len(), 1, "同天聚合为一点：{daily:?}");
    let want_day = local.format("%Y-%m-%d").to_string();
    assert_eq!(daily[0].label, want_day, "日期标签必须是本地日");
    // ts = 本地零点 epoch（label 与 ts 同一本地日——修复前 ts 是 UTC 零点）。
    let date = local.date_naive();
    let midnight = chrono::Local
        .with_ymd_and_hms(date.year(), date.month(), date.day(), 0, 0, 0)
        .single()
        .expect("local midnight");
    assert_eq!(
        daily[0].timestamp,
        midnight.timestamp(),
        "日桶起点=本地零点"
    );
    let _ = std::fs::remove_file(path);
}

/// query_logs：正交过滤（model LIKE / status 精确 / session_key LIKE）、
/// 分页序、行投影回读（row_to_log 全列）与 total 计数。
#[test]
fn query_logs_filters_paginates_and_roundtrips_rows() {
    let (store, path) = open_store("w4_logs");
    let base = 1_770_000_000_i64;
    store
        .insert_request_log(&w4_log("gpt/x", base, "agent:main:s1", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("glm/y", base + 1, "agent:main:s2", 429))
        .unwrap();
    store
        .insert_request_log(&w4_log("gpt/z", base + 2, "rpc:node-b/task-9", 200))
        .unwrap();

    // 无过滤：全量，按 created_at DESC。
    let (logs, total) = store
        .query_logs(base - 10, base + 100, 1, 10, &LogFilter::default())
        .expect("all logs");
    assert_eq!(total, 3);
    assert_eq!(logs[0].trace_id, "tr-gpt/z-1770000002", "DESC 序");

    // model LIKE。
    let f = LogFilter {
        model: Some("gpt".into()),
        ..Default::default()
    };
    let (logs, total) = store
        .query_logs(base - 10, base + 100, 1, 10, &f)
        .expect("model filter");
    assert_eq!(total, 2);
    assert!(logs.iter().all(|l| l.model.starts_with("gpt")));

    // status 精确。
    let f = LogFilter {
        status: Some(429),
        ..Default::default()
    };
    let (logs, total) = store
        .query_logs(base - 10, base + 100, 1, 10, &f)
        .expect("status filter");
    assert_eq!(total, 1);
    assert_eq!(logs[0].status_code, 429);

    // session_key LIKE 子串。
    let f = LogFilter {
        session_key: Some("task-9".into()),
        ..Default::default()
    };
    let (logs, total) = store
        .query_logs(base - 10, base + 100, 1, 10, &f)
        .expect("session filter");
    assert_eq!(total, 1);
    assert_eq!(logs[0].session_key, "rpc:node-b/task-9");

    // 组合过滤 + 分页：page=2, size=1 → 第二新的一条；空 model 串不加条件。
    let f = LogFilter {
        model: Some(String::new()),
        status: None,
        session_key: Some("agent:main".into()),
    };
    let (page2, total) = store
        .query_logs(base - 10, base + 100, 2, 1, &f)
        .expect("combined + page2");
    assert_eq!(total, 2);
    assert_eq!(page2.len(), 1);
    assert_eq!(page2[0].session_key, "agent:main:s1");

    // row_to_log 全列投影回读（含 bool/Option 字段）。
    let (rows, _) = store
        .query_logs(base - 10, base + 100, 1, 1, &LogFilter::default())
        .expect("row");
    let row = &rows[0];
    assert!(row.is_streaming, "写 true 读 true");
    assert_eq!(row.first_token_ms, Some(12));
    assert_eq!(row.latency_ms, 33);
    assert!((row.total_cost_usd - 0.5).abs() < 1e-9);
    let _ = std::fs::remove_file(path);
}

/// 同秒组排序确定性（BUG-20261115-041）：created_at 是秒级（写入点
/// `Local::now().timestamp()`），逐请求一行 → 同秒多行是常态。排序键非
/// 唯一时同值组内行序由查询计划决定（索引扫描序），id（自增主键）决胜
/// tie 后组内 id DESC 契约稳定；静态数据 offset 翻页并集无漏无重。
/// 边界定性：翻页**期间插入**新行导致的重行是 offset 分页固有语义
/// （窗口随数据移动，非 tie 缺陷）。
#[test]
fn query_logs_same_second_pagination_id_tiebreaker() {
    let (store, path) = open_store("w4_logs_tie");
    let base = 1_770_000_500_i64;

    // 同秒组 4 行 + 更早 1 行（不同秒）。
    for m in ["gpt/a", "gpt/b", "gpt/c", "gpt/d"] {
        store
            .insert_request_log(&w4_log(m, base, "agent:main:s1", 200))
            .unwrap();
    }
    store
        .insert_request_log(&w4_log("glm/old", base - 5, "agent:main:s1", 200))
        .unwrap();

    // (a) 同秒组内 id DESC 契约：同键组 = 插入逆序，组外按值降序垫尾。
    // 契约钉定说明：当前查询计划（idx_request_logs_created_at 反向扫描）
    // 组内恰好也是 id DESC，故临时退回无 tiebreaker 形态本测试不红——
    // 缺陷是潜伏的（组内序靠计划巧合而非契约保证）；本断言的价值是
    // 计划漂移（sorter 路径/统计变化/schema 演进）下锁死组内序。
    let (logs, total) = store
        .query_logs(base - 10, base + 100, 1, 10, &LogFilter::default())
        .expect("all logs");
    assert_eq!(total, 5);
    let got: Vec<&str> = logs.iter().map(|l| l.model.as_str()).collect();
    assert_eq!(
        got,
        ["gpt/d", "gpt/c", "gpt/b", "gpt/a", "glm/old"],
        "同秒组内 id DESC（插入逆序）"
    );

    // (b) 静态数据 offset 翻页并集完整性（数据固定时无漏无重）。
    let mut seen: Vec<String> = Vec::new();
    let mut dup_free = true;
    let mut last_total = 0;
    for p in 1..=3 {
        let (page, total) = store
            .query_logs(base - 10, base + 100, p, 2, &LogFilter::default())
            .expect("pageN");
        last_total = total;
        for l in &page {
            if seen.contains(&l.model) {
                dup_free = false;
            }
            seen.push(l.model.clone());
        }
    }
    assert_eq!(last_total, 5);
    assert!(dup_free, "静态翻页无重行: {seen:?}");
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 5, "三页并集覆盖全量（无漏）: {seen:?}");
    let _ = std::fs::remove_file(path);
}

/// aggregate_session_usage 精确键匹配 + 无行全零；by_task 后缀匹配两种
/// 身份形态（worker id 与 peer 名不同源也能聚合到）。
#[test]
fn session_aggregates_exact_and_task_suffix() {
    let (store, path) = open_store("w4_agg");
    store
        .insert_request_log(&w4_log("m/a", 1, "agent:main:s1", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/a", 2, "agent:main:s1", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/b", 3, "cluster_rpc:Node-B/t-uuid", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/b", 4, "cluster_rpc:worker-777/t-uuid", 200))
        .unwrap();

    let agg = store
        .aggregate_session_usage("agent:main:s1")
        .expect("session agg");
    assert_eq!(agg.requests, 2);
    // 完整输入口径 = prompt + cache_creation + cache_read
    // （w4_log 三列 100/10/30）。
    assert_eq!(agg.input_tokens, (100 + 10 + 30) * 2, "完整输入三列相加");
    assert_eq!(agg.output_tokens, 80);
    assert!((agg.total_cost_usd - 1.0).abs() < 1e-9);

    // 无行 → 全零（不是错误）。
    let zero = store
        .aggregate_session_usage("agent:main:none")
        .expect("empty agg");
    assert_eq!(zero.requests, 0);
    assert_eq!(zero.total_cost_usd, 0.0);

    // 按任务后缀：两种身份形态都收进来；input 口径同上。
    let task = store
        .aggregate_session_usage_by_task("t-uuid")
        .expect("task agg");
    assert_eq!(task.requests, 2);
    assert_eq!(task.input_tokens, (100 + 10 + 30) * 2);
    let _ = std::fs::remove_file(path);
}

/// B74 reasoning 聚合语义：NULL 不冒充 0。
/// - 窗口内**没有任何行上报**（全 NULL）→ `reasoning_tokens: None`；
/// - 混合（None + Some(0) + Some(32)）→ Some(合计)=Some(32)
///   （未上报行按 0 计入——SQL SUM 语义）；
/// - 全 Some → 精确合计；
/// - 无行 → None（不是 Some(0)）。
///
/// 三个聚合入口（session / by_task / usage_since）同口径。
#[test]
fn reasoning_agg_null_vs_zero_semantics_b74() {
    let (store, path) = open_store("b74_agg");
    // usage_since 断言需要真实时间窗（created_at 秒级，窗口 now-60）。
    let now = chrono::Utc::now().timestamp();

    // s-all-null：两行都未上报 → None。
    store
        .insert_request_log(&w4_log("m/a", now - 50, "s-all-null", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/a", now - 49, "s-all-null", 200))
        .unwrap();
    let none_agg = store
        .aggregate_session_usage("s-all-null")
        .expect("all-null agg");
    assert_eq!(none_agg.requests, 2);
    assert_eq!(
        none_agg.reasoning_tokens, None,
        "全未上报窗口 = None（不冒充上报零）"
    );

    // s-mixed：None + Some(0) + Some(32) → Some(32)。
    let mut mixed0 = w4_log("m/b", now - 40, "s-mixed", 200);
    mixed0.reasoning_tokens = None;
    let mut mixed1 = w4_log("m/b", now - 39, "s-mixed", 200);
    mixed1.reasoning_tokens = Some(0);
    let mut mixed2 = w4_log("m/b", now - 38, "s-mixed", 200);
    mixed2.reasoning_tokens = Some(32);
    store.insert_request_log(&mixed0).unwrap();
    store.insert_request_log(&mixed1).unwrap();
    store.insert_request_log(&mixed2).unwrap();
    let mixed_agg = store.aggregate_session_usage("s-mixed").expect("mixed agg");
    assert_eq!(mixed_agg.requests, 3);
    assert_eq!(
        mixed_agg.reasoning_tokens,
        Some(32),
        "混合窗口 = 合计（未上报行按 0 计入）"
    );

    // 全 Some → 精确合计（by_task 入口同口径）。
    let mut t1 = w4_log("m/c", now - 30, "cluster_rpc:w1/t-b74", 200);
    t1.reasoning_tokens = Some(7);
    let mut t2 = w4_log("m/c", now - 29, "cluster_rpc:w2/t-b74", 200);
    t2.reasoning_tokens = Some(5);
    store.insert_request_log(&t1).unwrap();
    store.insert_request_log(&t2).unwrap();
    let task_agg = store
        .aggregate_session_usage_by_task("t-b74")
        .expect("task agg");
    assert_eq!(task_agg.reasoning_tokens, Some(12));

    // usage_since：窗口含上面全部 7 行（混合 + 全 Some + 全 None）→ 32+12=44。
    let since_agg = store.aggregate_usage_since(now - 60).expect("since agg");
    assert_eq!(since_agg.requests, 7);
    assert_eq!(since_agg.reasoning_tokens, Some(44));

    // 无行 → None（不是 Some(0)）。
    let empty_since = store
        .aggregate_usage_since(now + 3600)
        .expect("empty since agg");
    assert_eq!(empty_since.requests, 0);
    assert_eq!(empty_since.reasoning_tokens, None);

    let _ = std::fs::remove_file(path);
}

/// record_tool_validation：同日同模型 upsert 累加，成败分别计数。
#[test]
fn tool_validation_upsert_accumulates() {
    let (store, path) = open_store("w4_validation");
    store.record_tool_validation("m/a", false).unwrap();
    store.record_tool_validation("m/a", true).unwrap();
    store.record_tool_validation("m/a", true).unwrap();
    store.record_tool_validation("m/b", false).unwrap();

    let rows = store.query_model_tool_health(7).expect("health");
    let a = rows.iter().find(|r| r.model == "m/a").expect("m/a row");
    assert_eq!(a.tool_calls, 3);
    assert_eq!(a.validation_failures, 2);
    assert!((a.failure_rate - 2.0 / 3.0).abs() < 1e-9);
    let b = rows.iter().find(|r| r.model == "m/b").expect("m/b row");
    assert_eq!(b.tool_calls, 1);
    assert_eq!(b.validation_failures, 0);
    let _ = std::fs::remove_file(path);
}

/// retention_sweep：按天 rollup+删除旧明细、max_rows 裁最旧、None/None
/// 幂等返回 0；rollup 落 daily_rollups 可被裸 SQL 验证。
#[test]
fn retention_sweep_rollups_trims_and_noops() {
    let (store, path) = open_store("w4_sweep");
    let now = chrono::Local::now().timestamp();
    let old = now - 3 * 86400;
    store
        .insert_request_log(&w4_log("m/a", old, "s1", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/a", old + 5, "s1", 500))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/b", now, "s2", 200))
        .unwrap();

    // noop：不传任何阈值 → 0 行删除。
    assert_eq!(store.retention_sweep(None, None, None).expect("noop"), 0);
    // retention_days=0 的 Some 也视为跳过（filter 语义）。
    assert_eq!(
        store.retention_sweep(Some(0), Some(0), None).expect("zero"),
        0
    );

    // 按天：旧 2 行进 daily_rollups 后删除，新 1 行不动。
    let deleted = store.retention_sweep(Some(1), None, None).expect("by day");
    assert_eq!(deleted, 2);
    let (left, total) = store
        .query_logs(0, now + 86400, 1, 10, &LogFilter::default())
        .expect("after sweep");
    assert_eq!(total, 1);
    assert_eq!(left[0].session_key, "s2");

    // rollup 表内容可验证（裸 SQL 读 daily_rollups）。
    {
        let raw = rusqlite::Connection::open(path.to_string_lossy().as_ref()).unwrap();
        let (count, requests): (i64, i64) = raw
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(request_count),0) FROM daily_rollups",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(count >= 1, "daily_rollups 应有 rollup 行");
        assert_eq!(requests, 2, "rollup 聚合了旧 2 行");
    }

    // max_rows：再插 5 行新明细（现存共 1+5=6 行），cap=3 → 最旧 3 行被裁。
    for i in 0..5 {
        store
            .insert_request_log(&w4_log("m/c", now + 10 + i, "s3", 200))
            .unwrap();
    }
    let trimmed = store.retention_sweep(None, Some(3), None).expect("trim");
    assert_eq!(trimmed, 3, "6→3 裁掉最旧 3 行");
    let (_, total) = store
        .query_logs(0, now + 86400, 1, 10, &LogFilter::default())
        .expect("after trim");
    assert_eq!(total, 3);
    let _ = std::fs::remove_file(path);
}

/// BUG-20261125-002 + BUG-20261204-050：min_keep_since 豁免（按天分支，
/// `min_keep < retention_cutoff` 臂）——落在保留期外但在月预算窗内的行
/// 必须豁免不被删；rollup 聚合范围 = 删除范围不变量保持。
#[test]
fn retention_sweep_min_keep_exempts_budget_window_by_day() {
    let (store, path) = open_store("w4_sweep_minkeep_day");
    let now = chrono::Local::now().timestamp();
    let ancient = now - 10 * 86400; // 早于 min_keep 也早于 cutoff → 应删
    let past_retention_in_budget = now - 3 * 86400; // 超 retention(1d) 但在 min_keep(-5d) 内 → 必须豁免
    let in_window = now - 3600; // 双窗内 → 保留
    store
        .insert_request_log(&w4_log("m/a", ancient, "s1", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/a", past_retention_in_budget, "s_mid", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/a", in_window, "s2", 200))
        .unwrap();

    // min_keep(-5d) 早于 retention cutoff(~-1d)：只删 ancient，s_mid 豁免。
    let min_keep = now - 5 * 86400;
    let deleted = store
        .retention_sweep(Some(1), None, Some(min_keep))
        .expect("sweep");
    assert_eq!(deleted, 1, "只删 min_keep 之前的行");
    let (left, total) = store
        .query_logs(0, now + 86400, 1, 10, &LogFilter::default())
        .expect("after sweep");
    assert_eq!(total, 2);
    let keys: Vec<&str> = left.iter().map(|r| r.session_key.as_str()).collect();
    assert!(keys.contains(&"s_mid"), "超保留期但在月窗内的行必须豁免");
    assert!(keys.contains(&"s2"), "双窗内行保留");

    // rollup 只聚合被删行（豁免行不进 daily_rollups）。
    {
        let raw = rusqlite::Connection::open(path.to_string_lossy().as_ref()).unwrap();
        let requests: i64 = raw
            .query_row(
                "SELECT COALESCE(SUM(request_count),0) FROM daily_rollups",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(requests, 1, "rollup 只含被删的 1 行");
    }

    // 对照臂：撤掉 min_keep 后 s_mid 确被 retention(1d) 清理（证明 s_mid 真在保留期外）。
    let deleted_no_guard = store
        .retention_sweep(Some(1), None, None)
        .expect("no guard");
    assert_eq!(deleted_no_guard, 1, "无保护时 s_mid 按 retention 清理");
    let _ = std::fs::remove_file(path);
}

/// BUG-20261204-050：按天分支 `min_keep > retention_cutoff` 臂（月初常规
/// 生产拓扑：retention=30d 而月窗起点在 3 天前）——min_keep 绝不得反过来
/// 截断保留期内上月明细。
#[test]
fn retention_sweep_min_keep_does_not_truncate_retention_window() {
    let (store, path) = open_store("w4_sweep_minkeep_no_trunc");
    let now = chrono::Local::now().timestamp();
    let expired = now - 40 * 86400; // 超 30d 保留期 → 应删
    let prev_month_in_retention = now - 10 * 86400; // 30d 保留期内、早于 min_keep(-3d) → 必须保留
    let this_month = now - 3600; // 双窗内 → 保留
    store
        .insert_request_log(&w4_log("m/a", expired, "s_old", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/a", prev_month_in_retention, "s_prev", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/a", this_month, "s_cur", 200))
        .unwrap();

    let min_keep = now - 3 * 86400;
    let deleted = store
        .retention_sweep(Some(30), None, Some(min_keep))
        .expect("sweep");
    assert_eq!(
        deleted, 1,
        "只删超过 30d 保留期的行，不误删保留期内上月明细"
    );
    let (left, total) = store
        .query_logs(0, now + 86400, 1, 10, &LogFilter::default())
        .expect("after sweep");
    assert_eq!(total, 2);
    let keys: Vec<&str> = left.iter().map(|r| r.session_key.as_str()).collect();
    assert!(keys.contains(&"s_prev"), "保留期内上月明细必须保留");
    assert!(keys.contains(&"s_cur"), "本月明细保留");

    {
        let raw = rusqlite::Connection::open(path.to_string_lossy().as_ref()).unwrap();
        let requests: i64 = raw
            .query_row(
                "SELECT COALESCE(SUM(request_count),0) FROM daily_rollups",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(requests, 1, "rollup 只聚合真正被删的 1 行");
    }
    let _ = std::fs::remove_file(path);
}

/// BUG-20261204-050：非 UTC 日界 min_keep 劈开同一 UTC 日的两行后，
/// 分两批 sweep 累加 rollup 精确合并（无双计、无漏记）。
#[test]
fn retention_sweep_non_utc_day_min_keep_splits_day_without_double_count() {
    let (store, path) = open_store("w4_sweep_minkeep_split_day");
    let now = chrono::Local::now().timestamp();
    // 选 5 天前的 UTC 00:00 作为同一 UTC 日基准，分别落 08:00 与 20:00。
    let day_base = (now - 5 * 86400) / 86400 * 86400;
    let morning = day_base + 8 * 3600;
    let evening = day_base + 20 * 3600;
    let split_keep = day_base + 16 * 3600; // 模拟 UTC+8 次日 00:00（非 UTC 日界）
    store
        .insert_request_log(&w4_log("m/a", morning, "s_am", 200))
        .unwrap();
    store
        .insert_request_log(&w4_log("m/a", evening, "s_pm", 200))
        .unwrap();

    // 第一批：min_keep 在 16:00 UTC → 只 rollup+删 morning，evening 豁免。
    let d1 = store
        .retention_sweep(Some(1), None, Some(split_keep))
        .expect("batch 1");
    assert_eq!(d1, 1, "仅 16:00 UTC 之前的一行落入删除");

    // 第二批：跨月后 min_keep 前移到 now → 同日剩余 evening 被 rollup+删并累加。
    let d2 = store
        .retention_sweep(Some(1), None, Some(now))
        .expect("batch 2");
    assert_eq!(d2, 1, "同日后半段随下轮 sweep 补收");

    {
        let raw = rusqlite::Connection::open(path.to_string_lossy().as_ref()).unwrap();
        let (reqs, inp): (i64, i64) = raw
            .query_row(
                "SELECT COALESCE(SUM(request_count),0), COALESCE(SUM(input_tokens),0) FROM daily_rollups",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(reqs, 2, "同日两批累加 request_count == 2（无双计无漏记）");
        assert_eq!(inp, 200, "同日两批 input_tokens 累加准确（100+100）");
    }
    let _ = std::fs::remove_file(path);
}

/// BUG-20261125-002：min_keep_since 豁免（裁剪分支）——行数超限但候选
/// 全在预算窗口内 = 裁剪让位（防膨胀在预算正确性冲突时退让）；无保护
/// 时同 cap 正常裁（对照臂钉住豁免语义只由第三参驱动）。
#[test]
fn retention_sweep_min_keep_exempts_budget_window_trim() {
    let (store, path) = open_store("w4_sweep_minkeep_trim");
    let now = chrono::Local::now().timestamp();
    for i in 0..5 {
        store
            .insert_request_log(&w4_log("m/a", now - 100 + i, "s1", 200))
            .unwrap();
    }
    let min_keep = now - 86400; // 全部行都在保护窗内
    let trimmed = store
        .retention_sweep(None, Some(3), Some(min_keep))
        .expect("trim");
    assert_eq!(trimmed, 0, "候选全在保护窗内 → 裁剪让位");
    let (_, total) = store
        .query_logs(0, now + 86400, 1, 10, &LogFilter::default())
        .expect("after trim");
    assert_eq!(total, 5, "5 行全保留");

    let trimmed2 = store
        .retention_sweep(None, Some(3), None)
        .expect("trim no guard");
    assert_eq!(trimmed2, 2, "无保护时同 cap 正常裁最旧 2 行");
    let _ = std::fs::remove_file(path);
}

/// month_start_unix_secs：固定本地时刻 → 当月 1 日 00:00 的 epoch 秒
/// （月预算窗口起点单一真相源；预算闸与 sweep 豁免共用）。DST-None
/// 分支（该时刻不存在）在固定时区不可注入（测试机时区无 DST），诚实
/// 跳过不设用例——三态 match 静态覆盖该臂。
#[test]
fn month_start_unix_secs_resolves_local_first_of_month() {
    let now = chrono::Local
        .with_ymd_and_hms(2026, 11, 15, 14, 30, 0)
        .single()
        .unwrap();
    let got = crate::usage_store::month_start_unix_secs(now).expect("normal date");
    let expected = chrono::Local
        .with_ymd_and_hms(2026, 11, 1, 0, 0, 0)
        .single()
        .unwrap()
        .timestamp();
    assert_eq!(got, expected);
    // 月首当天任意时刻 → 同月 1 日 00:00。
    let first_day = chrono::Local
        .with_ymd_and_hms(2026, 11, 1, 8, 0, 0)
        .single()
        .unwrap();
    assert_eq!(
        crate::usage_store::month_start_unix_secs(first_day),
        Some(expected)
    );
}

/// 边界日不部分 rollup（回归锁）：cutoff 未按 UTC 日界对齐时，
/// GROUP BY 会把 cutoff 所在日切成部分聚合经 INSERT OR REPLACE 写入
/// daily_rollups——gateway 每 6h 一轮 sweep，同一边界日被前后多轮 sweep
/// 分批 rollup+删除，前几轮的贡献被最后一轮 REPLACE 静默抹掉（永久史账
/// 系统性少记，明细已删不可恢复）。修复 = cutoff floor 到 UTC 0 点。
/// 断言守恒律：任一有 rollup 行的 UTC 日在明细中必须零残留（完整日
/// 语义）；边界日行既不 rollup 也不删除。
#[test]
fn retention_sweep_boundary_day_not_partially_rolled_up() {
    let (store, path) = open_store("w4_sweep_boundary");
    let now = chrono::Local::now().timestamp();
    // 与 retention_sweep(Some(1), …) 修复后同式：retention 1 天的 UTC 日界。
    let cutoff_midnight = (now - 86400) / 86400 * 86400;
    // 四行：前日 2 行（必完整 rollup+删）、边界日内 1 行（对齐后绝不
    // rollup）、近期 1 行。
    let prev_day = cutoff_midnight - 86400 + 3600;
    let boundary_day = cutoff_midnight + 3600;
    for (i, ts) in [prev_day, prev_day + 1, boundary_day, now]
        .into_iter()
        .enumerate()
    {
        store
            .insert_request_log(&w4_log(&format!("m{i}"), ts, "s", 200))
            .unwrap();
    }

    let deleted = store.retention_sweep(Some(1), None, None).expect("sweep");
    assert_eq!(
        deleted, 2,
        "只有前日 2 行被 rollup+删除；边界日与近期行不动（旧行为 cutoff 未对齐时 UTC 时间 > 01:00 会误删边界日行）"
    );

    // 守恒律：rollup 行的 UTC 日在明细中零残留（部分聚合 = 有残留 = bug）。
    let raw = rusqlite::Connection::open(path.to_string_lossy().as_ref()).unwrap();
    {
        let mut stmt = raw
            .prepare(
                "SELECT r.date,
                        (SELECT COUNT(*) FROM request_logs l
                         WHERE strftime('%Y-%m-%d', l.created_at, 'unixepoch') = r.date)
                 FROM daily_rollups r",
            )
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .unwrap();
        for row in rows {
            let (date, leftover) = row.unwrap();
            assert_eq!(
                leftover, 0,
                "rollup 日 {date} 在明细中必须零残留（完整日 rollup，禁止部分聚合）"
            );
        }
    }
    // 边界日 + 近期 2 行保留在明细，且边界日没有 rollup 行。
    let left_total: i64 = raw
        .query_row("SELECT COUNT(*) FROM request_logs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left_total, 2, "边界日 + 近期 2 行保留在明细");
    let boundary_rollups: i64 = raw
        .query_row(
            "SELECT COUNT(*) FROM daily_rollups WHERE date = strftime('%Y-%m-%d', ?1, 'unixepoch')",
            [boundary_day],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(boundary_rollups, 0, "边界日不得产生 rollup 行");
    let _ = std::fs::remove_file(path);
}

/// compute_cost_breakdown 包装：已知模型 Some（分项齐全）、未知模型 None。
#[cfg(feature = "pricing-embed")]
#[test]
fn cost_breakdown_wrapper_some_and_none() {
    let (store, path) = open_store("w4_breakdown");
    let table = crate::pricing::PricingTable::embedded();
    let entry = table
        .entries()
        .iter()
        .find(|e| e.input_cost_per_million > 0.0 && e.output_cost_per_million > 0.0)
        .expect("embedded table has a priced entry");

    let bd = store
        .compute_cost_breakdown(&entry.model_id, 1_000_000, 1_000_000, 0, 0)
        .expect("known model has breakdown");
    assert!(
        (bd.input_cost_usd - entry.input_cost_per_million).abs() < 1e-6,
        "{bd:?}"
    );
    assert!(
        (bd.output_cost_usd - entry.output_cost_per_million).abs() < 1e-6,
        "{bd:?}"
    );

    assert!(
        store
            .compute_cost_breakdown("no/such-model-xyz", 1, 1, 0, 0)
            .is_none()
    );
    let _ = std::fs::remove_file(path);
}

/// （引入）：record_guard_events 落账 +
/// query_model_tool_health 并入。同日同模型 upsert 累加；0 事件不写行；
/// 无守卫事件的模型保持 0（并入查询不制造幽灵行）。
#[test]
fn guard_events_recorded_and_merged_into_health() {
    let (store, path) = open_store("guard_events_merge");

    // 先造一条 tool_validation_stats（让 m/a 出现在健康行里）。
    store.record_tool_validation("m/a", true).unwrap();
    store.record_tool_validation("m/a", false).unwrap();

    // 0 事件不写行（重复调用也无副作用）。
    store.record_guard_events("m/a", 0).unwrap();
    store.record_guard_events("m/b", 0).unwrap();

    // 累加：3 + 2 = 5。
    store.record_guard_events("m/a", 3).unwrap();
    store.record_guard_events("m/a", 2).unwrap();
    // m/b 只有守卫事件、没有工具调用——并入后应出现（guard_events=7，
    // tool_calls=0），不允许静默丢弃。
    store.record_guard_events("m/b", 7).unwrap();

    let rows = store.query_model_tool_health(30).expect("query health");
    let a = rows.iter().find(|r| r.model == "m/a").expect("m/a row");
    assert_eq!(a.guard_events, 5);
    assert_eq!(a.tool_calls, 2);
    let b = rows.iter().find(|r| r.model == "m/b").expect("m/b row");
    assert_eq!(b.guard_events, 7);
    assert_eq!(b.tool_calls, 0);

    let _ = std::fs::remove_file(path);
}

// ===========================================================================
// insert_request_log_dedup（trace_id 幂等插入）。
// 集群回调记账场景：同一 task_id 的重复回调（worker 重试 / 恢复轮询
// 重放）不得翻倍 token 账本。
// ===========================================================================

/// 首插成功；同 trace_id 二插被跳过（返回 false，行数不增）；不同
/// trace_id 不受影响。去重只看 trace_id 精确相等，不碰常规日志。
#[test]
fn dedup_insert_skips_duplicate_trace_id() {
    let (store, path) = open_store("dedup_insert");

    let mk = |trace_id: &str, input: i64| crate::RequestLog {
        id: 0,
        trace_id: trace_id.to_string(),
        model: format!("cluster_delegate:{trace_id}"),
        provider_type: "cluster".to_string(),
        input_tokens: input,
        output_tokens: 3,
        cache_creation_tokens: 0,
        cache_read_tokens: 0,
        total_cost_usd: 0.0,
        latency_ms: 0,
        status_code: 200,
        error_message: None,
        is_streaming: false,
        created_at: 1_700_000_000,
        pricing_model: String::new(),
        input_cost_usd: 0.0,
        output_cost_usd: 0.0,
        cache_creation_cost_usd: 0.0,
        cache_read_cost_usd: 0.0,
        first_token_ms: None,
        session_key: format!("cluster_rpc:node-a/{trace_id}"),
        reasoning_tokens: None,
    };

    // 首插：落账。
    let first = store
        .insert_request_log_dedup(&mk("cluster-callback:t1", 100))
        .expect("first insert");
    assert!(first, "first insert should land");

    // 重复回调重放（同 trace_id）：幂等跳过。
    let dup = store
        .insert_request_log_dedup(&mk("cluster-callback:t1", 100))
        .expect("dup insert");
    assert!(!dup, "duplicate trace_id should be skipped");

    // 不同任务照常落账；普通请求 trace_id 不受去重影响。
    assert!(
        store
            .insert_request_log_dedup(&mk("cluster-callback:t2", 50))
            .expect("second task insert")
    );
    assert!(
        store
            .insert_request_log_dedup(&mk("tr-plain-request", 7))
            .expect("plain request insert")
    );

    // 账本行数 = 3（去重后），t1 的 token 只记一次。
    let summary = store
        .query_summary(0, 2_000_000_000)
        .expect("summary query");
    assert_eq!(summary.total_requests, 3);

    let _ = std::fs::remove_file(path);
}

/// BUG-20261107-021 回归锁（主洞）：max_rows 裁剪步必须**先聚合再删**。
/// 旧形态直接删——按天步只聚合保留窗之外的行，超限裁的是窗内行，从未进
/// daily_rollups 也永远不会进 → 永久史账系统性少记。本测试在旧代码下红：
/// 被裁 3 行的 input_tokens 必须可查于 daily_rollups，且恰好等于被裁集合
/// （保留行不得计入——聚合集合 = 删除集合恒等）。
#[test]
fn retention_sweep_trim_rows_are_rolled_up_before_delete() {
    let (store, path) = open_store("w4_trim_rollup");
    let now = chrono::Local::now().timestamp();
    // 4 行同日、时间递增；cap=1 → 最旧 3 行被裁（窗内行，按天步永远碰不到）。
    let mut trimmed_input = 0i64;
    for i in 0..4 {
        let mut log = w4_log("m/t", now - 100 + i, "s", 200);
        log.input_tokens = 10 * (i + 1);
        if i < 3 {
            trimmed_input += log.input_tokens;
        }
        store.insert_request_log(&log).unwrap();
    }
    let deleted = store
        .retention_sweep(None, Some(1), None)
        .expect("trim sweep");
    assert_eq!(deleted, 3, "cap=1：4 行裁掉最旧 3 行");
    let (_, total) = store
        .query_logs(0, now + 86400, 1, 10, &LogFilter::default())
        .expect("query after trim");
    assert_eq!(total, 1, "只保留最新 1 行");

    // 被裁 3 行的贡献必须在 daily_rollups（裸 SQL 验证），且恰好等于被裁
    // 集合的 input_tokens（保留行不得计入）。
    let raw = rusqlite::Connection::open(path.to_string_lossy().as_ref()).unwrap();
    let (rows, sum_input): (i64, i64) = raw
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(input_tokens), 0) FROM daily_rollups \
             WHERE model = 'm/t'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert!(
        rows >= 1,
        "被裁行必须有 rollup 行（跨 UTC 日界的极端时刻容许多行）"
    );
    assert_eq!(
        sum_input, trimmed_input,
        "rollup 必须恰好覆盖被裁 3 行的 input_tokens（多记/少记都算败）"
    );
    let _ = std::fs::remove_file(path);
}

/// BUG-20261107-021 回归锁（合并语义）：同一 (date, model) 被多批聚合必须
/// **加法合并**（裁剪步劈日 + 后续批次追加），`avg_latency_ms` 按
/// success_count 加权平均。旧全行覆盖 REPLACE 会把先批贡献抹掉（批 2 覆盖
/// 后只剩批 2 的值）。本测试在旧代码下红（旧代码批 1 根本不产生 rollup，
/// 批 2 REPLACE 后 input=50 而非 250）。
#[test]
fn retention_sweep_multi_batch_rollups_accumulate() {
    let (store, path) = open_store("w4_accum");
    let now = chrono::Local::now().timestamp();
    // 批 1：3 行 input=100 / latency=100；cap=1 → 最旧 2 行被裁（留最新 1 行）。
    for i in 0..3 {
        let mut log = w4_log("m/a", now - 60 + i, "s", 200);
        log.input_tokens = 100;
        log.latency_ms = 100;
        store.insert_request_log(&log).unwrap();
    }
    let d1 = store
        .retention_sweep(None, Some(1), None)
        .expect("batch 1 trim");
    assert_eq!(d1, 2, "批 1 裁掉最旧 2 行");
    // 批 2：插 1 行 input=50 / latency=300，比批 1 保留行更旧 → cap=1 时被裁。
    let mut b = w4_log("m/a", now - 70, "s", 200);
    b.input_tokens = 50;
    b.latency_ms = 300;
    store.insert_request_log(&b).unwrap();
    let d2 = store
        .retention_sweep(None, Some(1), None)
        .expect("batch 2 trim");
    assert_eq!(d2, 1, "批 2 裁掉更旧的 b 行");

    // 加法合并守恒：input 100+100 + 50 = 250；success 3；
    // 加权 avg = (100*2 + 300*1)/3 ≈ 166.67（REPLACE 会得到 50/300）。
    let raw = rusqlite::Connection::open(path.to_string_lossy().as_ref()).unwrap();
    let (sum_input, sum_succ, weighted_avg): (i64, i64, f64) = raw
        .query_row(
            "SELECT COALESCE(SUM(input_tokens), 0), COALESCE(SUM(success_count), 0), \
             COALESCE(SUM(avg_latency_ms * success_count) / NULLIF(SUM(success_count), 0), 0.0) \
             FROM daily_rollups WHERE model = 'm/a'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(sum_input, 250, "两批贡献必须累加（REPLACE 只会剩后批 50）");
    assert_eq!(sum_succ, 3);
    assert!(
        (weighted_avg - 500.0 / 3.0).abs() < 1e-6,
        "avg_latency_ms 必须按 success_count 加权合并：got {weighted_avg}"
    );
    let _ = std::fs::remove_file(path);
}

// R735 回归锁：retention_days = i64::MAX 修复前 `days * 86400` 溢出
//（debug panic / release 回绕出不可预测 cutoff）；现钳到
// time_bounds::MAX_AGE_DAYS， sweep 正常返回。
#[cfg(feature = "usage-store")]
#[test]
fn r735_retention_sweep_i64_max_no_overflow() {
    let (store, path) = open_store("r735_retention");
    let r = store.retention_sweep(Some(i64::MAX), None, None);
    assert!(r.is_ok(), "got: {:?}", r);
    let _ = std::fs::remove_file(path);
}
