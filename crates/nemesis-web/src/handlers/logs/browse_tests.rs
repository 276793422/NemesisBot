//! Logs handler 的「浏览面」覆盖（覆盖率，2026-08-25）。
//!
//! `requests` / `request_detail` / `cluster_task_list` / `cluster_task_detail`
//! / `session_list`(过滤) / `session_detail` 都是「扫磁盘目录 → 组装
//! JSON 条目」的纯文件逻辑——这里用临时 workspace 造 request_logs /
//! cluster_logs / session_logs 目录树，直接调 impl 内方法钉行为：
//! 分页、device 过滤、self/peer perspective 选择、cron 标记透传。

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::RequestContext;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_ctx(dir: &tempfile::TempDir) -> RequestContext {
    let ws = dir.path().to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.clone()),
        home: Some(ws.clone()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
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
        #[cfg(feature = "workflow")]
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: Arc::new(()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    });
    RequestContext {
        session_id: "test-session".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

fn handler() -> LogsHandler {
    LogsHandler
}

// requests / request_detail

/// 造一个 request_logs/{ts}_{rand}/ 目录，含 envelope + markdown 文件。
fn make_request_dir(ws: &std::path::Path, name: &str, model: &str, round: u64) {
    let dir = ws.join("logs/request_logs").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("00.request.md"),
        "# Request\n\n**Model**: whatever\n\nuser asks about rust testing\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("01.AI.Request.raw.json"),
        serde_json::json!({
            "round": round,
            "body": { "model": model }
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("02.AI.Response.raw.json"),
        serde_json::json!({
            "duration_ms": 120,
            "body": { "choices": [ { "message": { "tool_calls": [
                { "id": "t1" }, { "id": "t2" }
            ] } } ] }
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn requests_empty_when_dir_missing() {
    let dir = tempfile::tempdir().unwrap();
    let out = handler()
        .requests(dir.path().to_string_lossy().as_ref(), 50, 0)
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 0);
    assert_eq!(out["entries"].as_array().unwrap().len(), 0);
    assert_eq!(out["limit"], 50);
}

#[test]
fn requests_aggregates_and_paginates() {
    let dir = tempfile::tempdir().unwrap();
    make_request_dir(dir.path(), "2026-08-25_07-00-00_aaaa", "model-a", 1);
    make_request_dir(dir.path(), "2026-08-25_06-00-00_bbbb", "model-b", 3);
    make_request_dir(dir.path(), "2026-08-25_05-00-00_cccc", "model-c", 1);
    // 无效名目录（无合法时间戳前缀）必须被跳过，不进列表。
    make_request_dir(dir.path(), "not-a-timestamp", "model-x", 9);

    let out = handler()
        .requests(dir.path().to_string_lossy().as_ref(), 50, 0)
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 3, "invalid dir name must be skipped");
    let entries = out["entries"].as_array().unwrap();
    // 按时间戳降序。
    assert_eq!(entries[0]["model"], "model-a");
    assert_eq!(entries[1]["model"], "model-b");
    // 聚合（真实字段名来自 build_request_entry）：messageCount 取 round
    // 最大值（无 response.md 的 LLM Rounds 头时）、toolCallCount 计数、
    // duration_ms 求和。
    assert_eq!(entries[1]["messageCount"], 3);
    assert_eq!(entries[0]["toolCallCount"], 2);
    assert_eq!(entries[0]["duration_ms"], 120);

    // 分页：offset=1 limit=1 → 只剩第二条。
    let page = handler()
        .requests(dir.path().to_string_lossy().as_ref(), 1, 1)
        .unwrap()
        .unwrap();
    assert_eq!(page["total"], 3);
    let p = page["entries"].as_array().unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0]["model"], "model-b");
}

#[test]
fn request_detail_not_found_errors() {
    let dir = tempfile::tempdir().unwrap();
    let err = handler()
        .request_detail(dir.path().to_string_lossy().as_ref(), "missing-id")
        .unwrap_err();
    assert!(err.contains("not found"), "{err}");
}

#[test]
fn request_detail_builds_entry_with_iterations() {
    let dir = tempfile::tempdir().unwrap();
    make_request_dir(dir.path(), "2026-08-25_07-00-00_zzzz", "model-z", 2);
    // 多塞一轮 envelope，凑成 iterations 列表。
    let d = dir
        .path()
        .join("logs/request_logs/2026-08-25_07-00-00_zzzz");
    std::fs::write(
        d.join("03.AI.Request.raw.json"),
        serde_json::json!({ "round": 2, "body": { "model": "model-z" } }).to_string(),
    )
    .unwrap();

    let out = handler()
        .request_detail(
            dir.path().to_string_lossy().as_ref(),
            "2026-08-25_07-00-00_zzzz",
        )
        .unwrap()
        .unwrap();
    assert_eq!(out["model"], "model-z");
    assert!(
        out.get("iterations").is_some(),
        "detail 必须带 iterations 字段"
    );
}

// cluster_task_list / cluster_task_detail

fn make_cluster_task_dir(ws: &std::path::Path, dev: &str, name: &str) {
    let dir = ws.join("logs/cluster_logs").join(dev).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("00.request.md"),
        "# Peer Chat\n\nhello from peer\n",
    )
    .unwrap();
}

#[tokio::test]
async fn cluster_task_list_empty_and_device_filtered() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let ws = dir.path().to_string_lossy().to_string();

    // 空目录 → 空列表（root 不存在的早退臂）。
    let out = handler()
        .cluster_task_list(local_node_id(&ctx), &ws, 50, 0, None)
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 0);

    make_cluster_task_dir(dir.path(), "devA", "2026-08-25_07-00-00_task1");
    make_cluster_task_dir(dir.path(), "devB", "2026-08-25_08-00-00_task2");

    let out = handler()
        .cluster_task_list(local_node_id(&ctx), &ws, 50, 0, None)
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 2);

    // device_id 过滤。条目不带 device 字段（build_cluster_task_entry 只有
    // direction/peerNode）；local=None 时 direction="unknown"、peerNode=""。
    let out = handler()
        .cluster_task_list(local_node_id(&ctx), &ws, 50, 0, Some("devA".to_string()))
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 1);
    let e = &out["entries"][0];
    assert_eq!(e["id"], "task1");
    assert_eq!(e["direction"], "unknown");
    assert_eq!(e["peerNode"], "");
}

#[tokio::test]
async fn cluster_task_detail_selects_perspective() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let ws = dir.path().to_string_lossy().to_string();
    // local=None：self/peer 两条 find 都 miss → 各自 fallback first，
    // 只断言 order 无关字段（id + iterations 存在）。
    make_cluster_task_dir(dir.path(), "devA", "2026-08-25_07-00-00_task9");
    make_cluster_task_dir(dir.path(), "devB", "2026-08-25_09-00-00_task9");

    let self_view = handler()
        .cluster_task_detail(local_node_id(&ctx), &ws, "task9", "self")
        .unwrap()
        .unwrap();
    assert_eq!(self_view["id"], "task9");
    assert!(self_view.get("iterations").is_some());

    // not found。
    let err = handler()
        .cluster_task_detail(local_node_id(&ctx), &ws, "no-such-task", "self")
        .unwrap_err();
    assert!(err.contains("not found"), "{err}");
}

#[cfg(feature = "cluster")]
#[tokio::test]
async fn cluster_task_detail_perspective_with_real_local_node() {
    use nemesis_cluster::cluster::Cluster;
    use nemesis_cluster::types::ClusterConfig;

    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_string_lossy().to_string();
    // 真实 Cluster 提供 local node_id；设备目录名跟着 node_id 走 →
    // 两视角的选择完全确定性（不依赖 read_dir 顺序）。
    let mut ctx = make_ctx(&dir);
    let cluster = Arc::new(Cluster::with_workspace(
        ClusterConfig::default(),
        dir.path().to_path_buf(),
    ));
    ctx.state = Arc::new(crate::api_handlers::AppState {
        cors_manager: None,
        events_snapshot: None,
        cluster: Some(cluster.clone()),
        quic_relay: None,
        mail_plugin: None,
        ..(*ctx.state).clone()
    });
    let local_id = cluster.node_id().to_string();
    make_cluster_task_dir(dir.path(), &local_id, "2026-08-25_07-00-00_taskK");
    make_cluster_task_dir(dir.path(), "remote-peer", "2026-08-25_09-00-00_taskK");

    // self 视角：挑 local 设备的目录 → direction=outbound、peerNode 空。
    let self_view = handler()
        .cluster_task_detail(local_node_id(&ctx), &ws, "taskK", "self")
        .unwrap()
        .unwrap();
    assert_eq!(self_view["id"], "taskK");
    assert_eq!(self_view["direction"], "outbound");
    assert_eq!(self_view["peerNode"], "");

    // peer 视角：挑第一个非 local 设备 → direction=inbound、peerNode=对端。
    let peer_view = handler()
        .cluster_task_detail(local_node_id(&ctx), &ws, "taskK", "peer")
        .unwrap()
        .unwrap();
    assert_eq!(peer_view["id"], "taskK");
    assert_eq!(peer_view["direction"], "inbound");
    assert_eq!(peer_view["peerNode"], "remote-peer");
}

// session_detail / session_list

// 唯一消费者是下方 memory 门控的测试——无 memory 构建里一并门控，
// 否则 lib test 出现 never used 警告。
#[cfg(feature = "memory")]
fn make_session_log(ws: &std::path::Path, id: &str, lines: &[(&str, &str)]) {
    let dir = ws.join("logs/session_logs");
    std::fs::create_dir_all(&dir).unwrap();
    let body: String = lines
        .iter()
        .map(|(role, content)| {
            serde_json::json!({
                "role": role,
                "content": content,
                "timestamp": "2026-08-25T07:00:00",
            })
            .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(dir.join(format!("{id}.jsonl")), body + "\n").unwrap();
}

#[tokio::test]
async fn session_detail_reads_jsonl_and_passes_cron_markers() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let ws = dir.path().to_string_lossy().to_string();

    let d = dir.path().join("logs/session_logs");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("sched_1.jsonl"),
        concat!(
            r#"{"role":"user","content":"hi","timestamp":"2026-08-25T07:00:00"}"#, "\n",
            r#"{"role":"assistant","content":"done","timestamp":"2026-08-25T07:00:05","cron_job_id":"job-7","cron_job_name":"nightly"}"#, "\n",
            r#"{"role":"assistant","content":"cluster work","timestamp":"2026-09-23T07:00:06","model":"m1","source_node":"node-b"}"#, "\n",
        ),
    )
    .unwrap();

    let out = handler()
        .session_detail(&ctx, &ws, "sched_1")
        .await
        .unwrap()
        .unwrap();
    let msgs = out["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0]["role"], "user");
    // cron 标记必须透传到前端可见字段。
    assert_eq!(msgs[1]["cron_job_id"], "job-7");
    assert_eq!(msgs[1]["cron_job_name"], "nightly");
    // 无标记消息不得带 cron 字段。
    assert!(msgs[0].get("cron_job_id").is_none());
    // 集群续行归属：刷新后历史重放的行同样透传节点归属；
    // 无归属行不带该键。
    assert_eq!(msgs[2]["source_node"], "node-b");
    assert!(msgs[0].get("source_node").is_none());
}

/// assistant 行的 `file_changes` 字段透传（消息↔文件变更映射；
/// 会话级 diff 查看器的数据源）；无字段的消息不带该键。
#[tokio::test]
async fn session_detail_passes_file_changes() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let ws = dir.path().to_string_lossy().to_string();

    let d = dir.path().join("logs/session_logs");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("fc_1.jsonl"),
        concat!(
            r#"{"role":"user","content":"edit it","timestamp":"2026-09-06T07:00:00"}"#, "\n",
            r#"{"role":"assistant","content":"done","timestamp":"2026-09-06T07:00:05","file_changes":[{"path":"src/lib.rs","kind":"Modify"},{"path":"src/new.rs","kind":"Create"}]}"#, "\n",
        ),
    )
    .unwrap();

    let out = handler()
        .session_detail(&ctx, &ws, "fc_1")
        .await
        .unwrap()
        .unwrap();
    let msgs = out["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    let arr = msgs[1]["file_changes"].as_array().expect("透传数组");
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["path"], "src/lib.rs");
    assert_eq!(arr[0]["kind"], "Modify");
    assert_eq!(arr[1]["path"], "src/new.rs");
    assert_eq!(arr[1]["kind"], "Create");
    // 无字段消息不带该键。
    assert!(msgs[0].get("file_changes").is_none());
}

// query 过滤逻辑在 session_list 内是 `#[cfg(feature = "memory")]`——
// 无 memory 的构建里 query 不参与过滤，本测试的前提不成立，整体随 feature 门控。
#[cfg(feature = "memory")]
#[tokio::test]
async fn session_list_bm25_query_filters_and_ranks() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let ws = dir.path().to_string_lossy().to_string();

    make_session_log(
        dir.path(),
        "web_alpha",
        &[
            ("user", "tell me about rust async runtime"),
            ("assistant", "tokio"),
        ],
    );
    make_session_log(
        dir.path(),
        "web_beta",
        &[
            ("user", "what is the weather today"),
            ("assistant", "sunny"),
        ],
    );

    // 无 query：两个会话都在。
    let all = handler()
        .session_list(&ctx, &ws, None, 50, 0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(all["total"], 2);

    // query 命中 rust 会话：只剩 alpha。
    let hit = handler()
        .session_list(&ctx, &ws, Some("rust async".to_string()), 50, 0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hit["total"], 1, "BM25 过滤后只留命中会话");
    // 响应键名是 sessions（见 session_list 的 json!），条目内 id=文件名 stem。
    assert_eq!(hit["sessions"][0]["id"], "web_alpha");

    // query 命不中任何会话：空。
    let miss = handler()
        .session_list(&ctx, &ws, Some("zzzqqqxxx".to_string()), 50, 0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(miss["total"], 0);
}

/// 红证：scan_session_logs 必须按 lastTime **降序**返回
/// （最近活跃在前）。前端侧栏「组内保持原排序」直接消费此序——无排序 =
/// read_dir 平台序（NTFS 字典序 / ext4 哈希序）直通，ext4 上每次启动列表
/// 漂移，且与新建会话乐观行 unshift 置顶（最近在前）语义矛盾。文件名字典
/// 序刻意与时间序相反（aaa 最旧 / zzz 最新）：NTFS 枚举升序 → 修复前恒红；
/// 同刻两文件以 id 升序破平（确定性次级键）。timestamp 用生产形态
/// （chat_log 写 Local offset RFC3339）。
#[tokio::test]
async fn session_list_sorted_by_lasttime_desc() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().join("logs/session_logs");
    std::fs::create_dir_all(&d).unwrap();
    let mk = |id: &str, ts: &str| {
        std::fs::write(
            d.join(format!("{id}.jsonl")),
            format!(r#"{{"role":"user","content":"hi","timestamp":"{ts}"}}"#) + "\n",
        )
        .unwrap();
    };
    mk("aaa_oldest", "2026-08-01T07:00:00.123456+08:00");
    mk("zzz_newest", "2026-09-01T07:00:00+08:00");
    mk("mmm_mid", "2026-08-15T07:00:00+08:00");
    // 同刻破平对：期望 id 升序（p 在前）；与最新单一时间戳的 zzz 再隔一刻。
    mk("q_tie", "2026-09-02T07:00:00+08:00");
    mk("p_tie", "2026-09-02T07:00:00+08:00");

    let out = scan_session_logs(&dir.path().to_string_lossy()).unwrap();
    let ids: Vec<&str> = out.iter().map(|e| e["id"].as_str().unwrap_or("")).collect();
    assert_eq!(
        ids,
        vec!["p_tie", "q_tie", "zzz_newest", "mmm_mid", "aaa_oldest"],
        "会话列表必须 lastTime 降序（同刻 id 升序破平）"
    );
}

#[tokio::test]
async fn security_list_empty_when_dir_missing() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let ws = dir.path().to_string_lossy().to_string();
    let out = handler().security(&ws, 50, 0, None).unwrap().unwrap();
    assert_eq!(out["total"], 0);
    assert_eq!(out["entries"].as_array().unwrap().len(), 0);
    drop(ctx);
}

// session_detail / request_detail 路径消毒闸

/// 客户端 `session` 串直进 join 的容器逃逸（同 fs.rs tree_in 的类）：
/// `..` 穿越与绝对路径顶替都必须读不到 session_logs 之外的文件；合法
/// stem 行为不变（消毒对白名单内输入逐字节恒等）。
#[tokio::test]
async fn session_detail_sanitizes_traversal_and_absolute_session_params() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let ws = dir.path().to_string_lossy().to_string();

    // session_logs 旁边的「秘密」jsonl（穿越目标）+ 正主。
    let secret_dir = dir.path().join("logs");
    std::fs::create_dir_all(&secret_dir).unwrap();
    let secret = secret_dir.join("secret.jsonl");
    std::fs::write(&secret, r#"{"role":"user","content":"TOPSECRET"}"#).unwrap();
    let d = dir.path().join("logs/session_logs");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("ok_1.jsonl"),
        concat!(r#"{"role":"user","content":"hello","timestamp":"t"}"#, "\n"),
    )
    .unwrap();

    // `..` 穿越：消毒塌成 session_logs 下的扁平安全段 → 读不到秘密。
    let out = handler()
        .session_detail(&ctx, &ws, "../secret")
        .await
        .unwrap()
        .unwrap();
    assert!(
        !serde_json::to_string(&out).unwrap().contains("TOPSECRET"),
        "traversal session param must not read outside session_logs: {out}"
    );
    assert!(out["messages"].as_array().unwrap().is_empty());

    // 绝对路径顶替（PathBuf::join 语义，老代码会整段替换 base 直读秘密）。
    let abs = secret
        .to_string_lossy()
        .trim_end_matches(".jsonl")
        .to_string();
    let out = handler()
        .session_detail(&ctx, &ws, &abs)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !serde_json::to_string(&out).unwrap().contains("TOPSECRET"),
        "absolute session param must not escape: {out}"
    );

    // 正主不受影响：合法 stem 照常读出（消毒恒等）。
    let out = handler()
        .session_detail(&ctx, &ws, "ok_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["messages"].as_array().unwrap().len(), 1);
    assert_eq!(out["messages"][0]["content"], "hello");
}

/// request_detail 的 `id` 同闸：`..` 穿越到 request_logs 外的目录必须
/// not found（消毒后扁平段不存在）；合法 `{ts}_{rand}` 名不受影响。
#[test]
fn request_detail_sanitizes_traversal_id() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    // 放在 request_logs 旁（老代码 `join("../outside/{合法形态名}")` 恰好可达）。
    let outside = ws.join("logs/outside/2026-08-25_07-00-00_evil");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("00.request.md"), "# EVIL").unwrap();
    make_request_dir(ws, "2026-08-25_07-00-00_ok", "model-ok", 1);

    let err = handler()
        .request_detail(
            ws.to_string_lossy().as_ref(),
            "../outside/2026-08-25_07-00-00_evil",
        )
        .unwrap_err();
    assert!(err.contains("not found"), "{err}");

    // 合法 id 照常出 detail。
    let out = handler()
        .request_detail(ws.to_string_lossy().as_ref(), "2026-08-25_07-00-00_ok")
        .unwrap()
        .unwrap();
    assert_eq!(out["model"], "model-ok");
}

// 2026-12-04 legacy 大桶根修配套：启动归档——legacy 大桶文件改名 .bak
// 移出会话命名空间（scan 只枚举 *.jsonl、meta 锚只认 *.meta.json），
// 文件本体保留可查；目标已存在 = 跳过不覆盖（幂等）。
#[test]
fn legacy_bucket_archive_moves_files_out_of_session_namespace() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();
    let log_dir = nemesis_path::resolve_session_logs_dir_in_workspace(dir.path());
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(log_dir.join("agent_main_session_legacy.jsonl"), "{}\n").unwrap();
    std::fs::write(log_dir.join("agent_main_session_legacy.meta.json"), "{}").unwrap();

    // 归档前列表可见（复现旧泄漏面：协议噪音会话出现在 sessions.list）
    let before = scan_session_logs(ws).unwrap();
    assert_eq!(before.len(), 1);

    archive_unanchored_legacy_bucket(ws);

    // 归档后 scan 不再命中；盘上是 .bak 文件（本体保留可查）
    let after = scan_session_logs(ws).unwrap();
    assert!(
        after.is_empty(),
        "archived bucket must not be listed: {after:?}"
    );
    assert!(
        log_dir
            .join("agent_main_session_legacy.jsonl.bak")
            .is_file()
    );
    assert!(
        log_dir
            .join("agent_main_session_legacy.meta.json.bak")
            .is_file()
    );
    assert!(!log_dir.join("agent_main_session_legacy.jsonl").exists());

    // 幂等：目标已存在时跳过不覆盖（.bak 内容不动，新落的老形态文件保留）
    std::fs::write(
        log_dir.join("agent_main_session_legacy.jsonl.bak"),
        "archived",
    )
    .unwrap();
    std::fs::write(log_dir.join("agent_main_session_legacy.jsonl"), "{}\n").unwrap();
    archive_unanchored_legacy_bucket(ws);
    assert!(log_dir.join("agent_main_session_legacy.jsonl").is_file());
    let bak = std::fs::read_to_string(log_dir.join("agent_main_session_legacy.jsonl.bak")).unwrap();
    assert_eq!(bak, "archived");
}
