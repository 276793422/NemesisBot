//! （devtool-upgrade）：`DataStore::aggregate_session_usage` 测试。
//!
//! 会话级用量聚合的三个契约：
//! 1. 求和口径——`input_tokens` = 完整输入（prompt + cache_creation +
//!    cache_read， 2026-10-22 补全 creation 列），cost 直接 SUM；
//! 2. session_key **精确匹配**隔离（不是 LIKE 子串——两个会话互不污染）；
//! 3. 未知 key → 全零聚合（前端按零值不渲染，而非报错）。
//!
//! SQLite 行为测试随 usage-store feature 进出（off 态 stub 无库可测）。
#![cfg(feature = "usage-store")]

use nemesis_data::{DataStore, RequestLog};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// 与 unit_tests.rs 同款唯一路径（pid + 进程内单调计数器，不用时间戳——
/// Windows 计时精度窗口碰撞教训，见 unit_tests.rs 注释）。
fn temp_db_path() -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "nemesis_data_m5_session_usage_test_{}_{}.db",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed),
    ));
    let _ = fs::remove_file(&path);
    path
}

fn log(session_key: &str, input: i64, cache_read: i64, output: i64, cost: f64) -> RequestLog {
    RequestLog {
        trace_id: format!("m5-{session_key}"),
        model: "test-model".to_string(),
        provider_type: "test".to_string(),
        input_tokens: input,
        output_tokens: output,
        cache_read_tokens: cache_read,
        total_cost_usd: cost,
        status_code: 200,
        session_key: session_key.to_string(),
        reasoning_tokens: None,
        ..Default::default()
    }
}

#[test]
fn aggregate_sums_input_including_cache_read() {
    let db_path = temp_db_path();
    let store = DataStore::open(&db_path).expect("open db");
    let key = "agent:main:session:agg-a";

    store
        .insert_request_log(&log(key, 100, 50, 30, 0.01))
        .unwrap();
    store
        .insert_request_log(&log(key, 200, 0, 40, 0.02))
        .unwrap();

    let agg = store.aggregate_session_usage(key).expect("aggregate");
    assert_eq!(agg.requests, 2);
    // input 口径含 cache_read（creation 缺省 0）：(100+50) + (200+0) = 350。
    assert_eq!(agg.input_tokens, 350);
    assert_eq!(agg.output_tokens, 70);
    assert!((agg.total_cost_usd - 0.03).abs() < 1e-9);

    let _ = fs::remove_file(&db_path);
}

/// 回归锁：cache_creation 列计入聚合（Anthropic 形态——
/// 整改前漏计 creation，会话预算/压缩信号系统性偏低）。
#[test]
fn aggregate_sums_input_including_cache_creation() {
    let db_path = temp_db_path();
    let store = DataStore::open(&db_path).expect("open db");
    let key = "agent:main:session:agg-creation";

    let mut row = log(key, 100, 50, 30, 0.01);
    row.cache_creation_tokens = 25;
    store.insert_request_log(&row).unwrap();

    let agg = store.aggregate_session_usage(key).expect("aggregate");
    assert_eq!(agg.requests, 1);
    // 完整输入三列相加：100 + 25 + 50 = 175。
    assert_eq!(agg.input_tokens, 175);
    assert_eq!(agg.output_tokens, 30);

    let _ = fs::remove_file(&db_path);
}

#[test]
fn exact_key_match_isolates_sessions() {
    let db_path = temp_db_path();
    let store = DataStore::open(&db_path).expect("open db");

    let a = "agent:main:session:iso-a";
    let b = "agent:main:session:iso-b";
    store.insert_request_log(&log(a, 100, 0, 10, 0.01)).unwrap();
    // b 是 a 的前缀超集：若实现误用 LIKE '%a'，b 的行会漏进 a 的聚合。
    store.insert_request_log(&log(b, 900, 0, 90, 0.90)).unwrap();

    let agg_a = store.aggregate_session_usage(a).expect("aggregate a");
    assert_eq!(agg_a.requests, 1, "b 的行不得漏进 a（精确匹配）");
    assert_eq!(agg_a.input_tokens, 100);
    assert_eq!(agg_a.output_tokens, 10);

    let agg_b = store.aggregate_session_usage(b).expect("aggregate b");
    assert_eq!(agg_b.requests, 1);
    assert_eq!(agg_b.input_tokens, 900);

    let _ = fs::remove_file(&db_path);
}

#[test]
fn unknown_key_yields_zero_aggregate() {
    let db_path = temp_db_path();
    let store = DataStore::open(&db_path).expect("open db");

    let agg = store
        .aggregate_session_usage("agent:main:session:nope")
        .expect("aggregate unknown key");
    assert_eq!(agg, nemesis_data::SessionUsageAgg::default());

    let _ = fs::remove_file(&db_path);
}

// ---------- aggregate_session_usage_by_task（维度 4 集群委派聚合） ----------

/// 按 `/{task_id}` 后缀聚合：worker 段不同的多行（重派/不同 worker 身份形态）
/// 全部计入；其他任务的行不串账；无行 → 全零。
#[test]
fn aggregate_by_task_suffix_sums_across_worker_identities() {
    let db_path = temp_db_path();
    let store = DataStore::open(&db_path).expect("open db");

    store
        .insert_request_log(&log(
            "cluster_rpc:node-laptop-runtime-b/tok-1",
            100,
            10,
            20,
            0.5,
        ))
        .expect("insert row 1");
    store
        .insert_request_log(&log("cluster_rpc:Node-B/tok-1", 30, 0, 5, 0.1))
        .expect("insert row 2 (peer-name worker segment)");
    // 同任务但不同行的普通请求（同后缀）也计入——键内 worker 段之后
    // 必须恰是 /{task_id} 结尾。
    store
        .insert_request_log(&log("cluster_rpc:node-x/tok-99", 999, 0, 999, 9.9))
        .expect("insert unrelated task row");

    let agg = store
        .aggregate_session_usage_by_task("tok-1")
        .expect("aggregate by task");
    assert_eq!(agg.requests, 2);
    assert_eq!(agg.input_tokens, 100 + 10 + 30);
    assert_eq!(agg.output_tokens, 20 + 5);
    assert!((agg.total_cost_usd - 0.6).abs() < 1e-9);

    let none = store
        .aggregate_session_usage_by_task("tok-404")
        .expect("aggregate unknown task");
    assert_eq!(none, nemesis_data::SessionUsageAgg::default());

    let _ = fs::remove_file(&db_path);
}

/// 回归锁（BUG-20261109-022）：task_id 含 LIKE 通配符（`%`/`_`）时按
/// 字面聚合——旧实现无转义，`%/tok%1` 的第二个 `%` 把邻居 task 的行
/// 吸进本 task 聚合（dossier usage.csv / token 预算保险丝消费此聚合 =
/// 错账）。escape_like + `ESCAPE '\'` 成对（BUG-163 口径）。
#[test]
fn aggregate_by_task_treats_wildcards_in_task_id_literally() {
    let db_path = temp_db_path();
    let store = DataStore::open(&db_path).expect("open db");

    // 本 task（task_id = "tok%1"）的行 + 通配误吸形态的邻居行。
    store
        .insert_request_log(&log("cluster_rpc:worker-a/tok%1", 100, 0, 10, 0.5))
        .expect("insert own row");
    // `%/tok%1` 的第二个 % 按「任意串」解释时会把 /tokx1 也算进来。
    store
        .insert_request_log(&log("cluster_rpc:worker-a/tokx1", 900, 0, 0, 9.0))
        .expect("insert percent-neighbor row");
    // `_` 单字符通配同理：/tok_2 不得误吸 /tokx2。
    store
        .insert_request_log(&log("cluster_rpc:worker-a/tok_2", 50, 0, 0, 0.1))
        .expect("insert underscore own row");
    store
        .insert_request_log(&log("cluster_rpc:worker-a/tokx2", 700, 0, 0, 7.0))
        .expect("insert underscore-neighbor row");

    let agg = store
        .aggregate_session_usage_by_task("tok%1")
        .expect("aggregate percent task");
    assert_eq!(agg.requests, 1, "% 通配把邻居账吸进来了");
    assert_eq!(agg.input_tokens, 100);

    let agg2 = store
        .aggregate_session_usage_by_task("tok_2")
        .expect("aggregate underscore task");
    assert_eq!(agg2.requests, 1, "_ 单字符通配误吸邻居行");
    assert_eq!(agg2.input_tokens, 50);

    let _ = fs::remove_file(&db_path);
}
