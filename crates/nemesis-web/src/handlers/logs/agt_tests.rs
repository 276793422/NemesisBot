//! logs.rs AGT 覆盖率批次（2026-09-24）。
//!
//! 与既有 9 个测试子模块互补，聚焦仍缺的确定性臂：
//! - dispatch 层参数提取臂：request_detail 的 `session` 兜底键、
//!   cluster_task_list 的 `device_id`、cluster_task_detail 的 `perspective`、
//!   session_list 的 `query`、replay_verify 缺 `round` 报错 + `request_id`/
//!   `trace_id` 载体
//! - `parse_cluster_dir_name` None 臂、`sorted_files` 目录缺失臂
//! - `scan_session_logs`：空 jsonl 跳过、sidecar `undelivered`/`title` 回填
//! - 审计链：`collect_audit_segments` 根路径 parent=None、`read_all_audit_events`
//!   段目录不可读 / 空行、`chain_list` 的 prev_hash mismatch breakReason
//! - `build_request_entry` / `build_cluster_task_entry` 的坏 JSON 与无头
//!   response.md 落穿、Local.md `### Error` → status failed
//! - `parse_request_iterations`：响应先于请求的 stub 迭代、Local.md 挂接、
//!   坏 JSON 请求的 round 兜底
//! - `read_round_envelope` 坏文件/轮次不匹配/终 None、`envelope_matches_round`
//!   三拒臂
//! - replay：显式 request_id 目录缺该轮 envelope → no_recording；
//!   台账记录 session_key 为空 → store_key 回退 → DegradedSubsequence
//! - `parse_local_tool_results`：空名 flush、代码栅栏、坏 Duration、无时长、
//!   围栏感知（BUG-20261201-124：围栏内内容行不作结构指令/字段头/分隔符 +
//!   RequestLogger 写入端 roundtrip 契约锁）
//! - `build_iteration_json` 的 Local.md 不可读臂
//!
//! 结构性豁免（见报告）：非 UTF-8 文件名防御臂（787/870/1819/1940/2046——
//! Windows 下需 unsafe OsStr 构造）、设备目录 read_dir 失败臂（920——需
//! ACL 操作）、episodic 富集臂（1197-1207——需实装 MemoryManager）、
//! agent_loop 存活槽臂（1544/1636-1638——需实装 AgentLoop）、spill 保留期
//! 0 臂（1670——依赖进程级全局 ConfigStore 置 0）。

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use nemesis_agent::r#loop::LlmMessage;
use nemesis_agent::replay::{InjectionRecord, RequestProjectionRecord};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

const RAW_KEY: &str = "agent:main:session:agtl";
const STEM: &str = "agent_main_session_agtl";

fn agt_ctx(dir: &tempfile::TempDir) -> RequestContext {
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
        chat_secret_store: Arc::new(nemesis_workflow::chat_secrets::ChatSecretStore::in_memory()),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: Arc::new(()),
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
        session_id: "agt".to_string(),
        chat_id: "agt".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

fn agt_msgs() -> Vec<LlmMessage> {
    vec![
        LlmMessage {
            role: "user".into(),
            content: "hi".into(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        },
        LlmMessage {
            role: "assistant".into(),
            content: "hello".into(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        },
        LlmMessage {
            role: "user".into(),
            content: "how are you".into(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        },
    ]
}

/// g2_tests 同款请求目录夹具（id 需满足 `{ts}_{rand}` 形态）。
fn agt_request_dir(ws: &Path, id: &str, round: usize, msgs: &[LlmMessage]) -> PathBuf {
    let dir = request_log_dir(ws.to_str().unwrap()).join(id);
    std::fs::create_dir_all(&dir).unwrap();
    let envelope = serde_json::json!({
        "timestamp": "2026-08-28T07:00:00+08:00",
        "round": round,
        "body": {
            "model": "test-model",
            "messages": msgs
                .iter()
                .map(|m| serde_json::to_value(m).unwrap())
                .collect::<Vec<_>>(),
        },
    });
    std::fs::write(dir.join("00.request.md"), "first user line").unwrap();
    std::fs::write(dir.join("01.AI.Request.raw.json"), envelope.to_string()).unwrap();
    dir
}

fn agt_projection_record(round: usize, session_key: &str) -> RequestProjectionRecord {
    let roles: Vec<String> = agt_msgs().iter().map(|m| m.role.clone()).collect();
    let count = roles.len();
    RequestProjectionRecord {
        trace_id: format!("trace-{}", round),
        session_key: session_key.to_string(),
        round,
        ts: "2026-08-28T07:00:00+08:00".to_string(),
        messages_count: count,
        roles,
        history_len_at_build: count,
        injections: Vec::<InjectionRecord>::new(),
        voice_append: None,
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    }
}

fn agt_write_ledger(ws: &Path, recs: &[RequestProjectionRecord]) {
    let dir = boundary_dir(ws.to_str().unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let mut body = String::new();
    for r in recs {
        let mut v = serde_json::to_value(r).unwrap();
        v["kind"] = serde_json::json!("request_projection");
        body.push_str(&serde_json::to_string(&v).unwrap());
        body.push('\n');
    }
    std::fs::write(dir.join(format!("{}.replay.jsonl", STEM)), body).unwrap();
}

fn agt_seed_store(ws: &Path) {
    let store =
        nemesis_agent::session::SessionStore::new_with_storage(ws.join("workspace/sessions"));
    let _ = store.get_or_create(RAW_KEY);
    for m in agt_msgs() {
        store.add_message(RAW_KEY, &m.role, &m.content);
    }
    store.save(RAW_KEY).unwrap();
}

/// 集群任务目录夹具。
fn agt_cluster_task(ws: &Path, device: &str, dir_name: &str, files: &[(&str, Vec<u8>)]) {
    let dir = cluster_log_dir(ws.to_str().unwrap())
        .join(device)
        .join(dir_name);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, content) in files {
        std::fs::write(dir.join(name), content).unwrap();
    }
}

// ============================================================
// dispatch 层参数提取臂
// ============================================================

#[tokio::test]
async fn agt_dispatch_extraction_fallback_ladder() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_ctx(&dir);
    let ws = dir.path();
    let h = LogsHandler;

    // request_detail：无 `id` → `session` 兜底键（dispatch 66 臂）
    let id = "2026-08-28_07-00-00_s1";
    agt_request_dir(ws, id, 1, &agt_msgs());
    let out = h
        .handle_cmd(
            "request_detail",
            Some(serde_json::json!({ "session": id })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["id"], id);

    // cluster_task_list：device_id 过滤（dispatch 74-76 臂）
    agt_cluster_task(
        ws,
        "devA",
        "2026-08-28_07-00-00_t1",
        &[(
            "00.request.md",
            "## Message\nhello dev\n".as_bytes().to_vec(),
        )],
    );
    agt_cluster_task(
        ws,
        "devB",
        "2026-08-28_07-00-01_t2",
        &[("00.request.md", b"other dev".to_vec())],
    );
    let out = h
        .handle_cmd(
            "cluster_task_list",
            Some(serde_json::json!({ "device_id": "devA" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 1, "device filter must hide devB: {out}");
    assert_eq!(out["entries"][0]["id"], "t1");
    assert_eq!(out["entries"][0]["firstMessage"], "hello dev");

    // cluster_task_detail：显式 perspective（dispatch 84 臂）
    let out = h
        .handle_cmd(
            "cluster_task_detail",
            Some(serde_json::json!({ "task_id": "t1", "perspective": "peer" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["id"], "t1");
    assert_eq!(out["direction"], "unknown", "no local node in bare ctx");

    // cluster_task_detail：cluster_logs 目录整体缺失 → 候选为空 Err（936 臂）
    let dir2 = tempfile::tempdir().unwrap();
    let ctx2 = agt_ctx(&dir2);
    let err = h
        .handle_cmd(
            "cluster_task_detail",
            Some(serde_json::json!({ "task_id": "ghost" })),
            &ctx2,
        )
        .await
        .unwrap_err();
    assert!(err.contains("not found"), "err: {err}");

    // session_list：query 参数（dispatch 111-113 臂）
    let sdir = session_log_dir(ws.to_str().unwrap());
    std::fs::create_dir_all(&sdir).unwrap();
    std::fs::write(
        sdir.join("web_a.jsonl"),
        "{\"role\":\"user\",\"content\":\"hello world\",\"timestamp\":\"2026-08-28T07:00:00Z\"}\n",
    )
    .unwrap();
    let out = h
        .handle_cmd(
            "session_list",
            Some(serde_json::json!({ "query": "hello" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(out["total"].as_u64().unwrap() >= 1, "{out}");

    // replay_verify：缺 round → Err（dispatch 152 臂）
    let err = h
        .handle_cmd(
            "replay_verify",
            Some(serde_json::json!({ "session": STEM })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("round is required"), "err: {err}");
}

#[tokio::test]
async fn agt_replay_explicit_request_id_without_round_envelope() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_ctx(&dir);
    let ws = dir.path();
    let h = LogsHandler;

    agt_seed_store(ws);
    agt_write_ledger(ws, &[agt_projection_record(1, RAW_KEY)]);

    // 台账记录 round 1，但显式指向的目录里只有 round 2 的 envelope
    // → read_round_envelope(dir, 1) = None → no_recording（1524-1532 臂，
    //   同时覆盖 dispatch 层 request_id / trace_id 载体提取 156-157/161-162）
    let decoy = agt_request_dir(ws, "2026-08-28_07-00-02_d2", 2, &agt_msgs());
    let out = h
        .replay_verify(
            replay_store_from_ctx(&ctx).unwrap(),
            ws.to_str().unwrap(),
            STEM,
            1,
            Some(decoy.file_name().unwrap().to_str().unwrap()),
            Some("trace-1"),
        )
        .unwrap()
        .unwrap();
    assert_eq!(out["verdict"], "no_recording", "{out}");
    assert_eq!(out["request_id"], "2026-08-28_07-00-02_d2");
    let note = out["note"].as_str().unwrap();
    assert!(note.contains("没有此轮次"), "note: {note}");
}

// v3 批次 3读侧跟进回归锁：树内会话的报文住在会话 `llm/`（meta 锚
// 解析），replay_verify 自动匹配必须先扫 llm/ 命中——此前单臂只扫
// request_logs 一级，定形入树会话的重放定位失明（no_recording）。
#[tokio::test]
async fn agt_replay_auto_match_finds_tree_session_llm_round() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_ctx(&dir);
    let ws = dir.path();
    let h = LogsHandler;

    agt_seed_store(ws);
    agt_write_ledger(ws, &[agt_projection_record(1, RAW_KEY)]);

    // 树内 home：meta 锚 + home/llm/{ts}_{rand}/ 报文（round 1 正确 envelope）
    let home_id = "a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6";
    let sdir = session_log_dir(ws.to_str().unwrap());
    std::fs::create_dir_all(&sdir).unwrap();
    std::fs::write(
        sdir.join(format!("{STEM}.meta.json")),
        serde_json::json!({
            "key": RAW_KEY,
            "home_agent_id": home_id,
            "home_type": "chat",
        })
        .to_string(),
    )
    .unwrap();
    let llm_round = ws
        .join("agents")
        .join("chat")
        .join(home_id)
        .join("home")
        .join("llm")
        .join("2026-08-28_07-00-00_l1");
    std::fs::create_dir_all(&llm_round).unwrap();
    // 记录面 = LlmMessage 完整序列化形态（g2 make_request_dir 同款：
    // serde_json::to_value 含 null 字段——store 重建面同为 to_value，
    // 两侧字节一致才判 byte_exact；plain {role, content} 会在
    // tool_calls 上 Some(Null) vs 缺字段失配）。
    let envelope = serde_json::json!({
        "timestamp": "2026-08-28T07:00:00+08:00",
        "round": 1,
        "body": {
            "model": "test-model",
            "messages": agt_msgs()
                .iter()
                .map(|m| serde_json::to_value(m).unwrap())
                .collect::<Vec<_>>(),
            "tools": [],
            "messages_count": agt_msgs().len(),
            "tools_count": 0,
        },
    });
    std::fs::write(
        llm_round.join("01.AI.Request.raw.json"),
        envelope.to_string(),
    )
    .unwrap();

    // request_logs 留一个不匹配 decoy（messages 数不同）——证明命中来自 llm/ 臂
    let decoy_msgs = &agt_msgs()[..1];
    agt_request_dir(ws, "2026-08-28_07-00-01_d9", 1, decoy_msgs);

    let out = h
        .replay_verify(
            replay_store_from_ctx(&ctx).unwrap(),
            ws.to_str().unwrap(),
            STEM,
            1,
            None,
            Some("trace-1"),
        )
        .unwrap()
        .unwrap();
    // 不再 no_recording：自动匹配从会话 llm/ 命中（byte_exact 主链路）
    assert_eq!(out["verdict"], "byte_exact", "{out}");
    assert_eq!(out["request_id"], "2026-08-28_07-00-00_l1", "{out}");
}

// BUG-20261204-031 回归锁：存量绑定会话（meta 只有 home_agent_id、无
// home_type，拍板 4 扁平保留）v3 后报文写侧落扁平位 `agents/{id}/home/llm/`
// （resolve_llm_log_dir 单一真相源），自动匹配臂① 必须同源解析命中——
// 此前 web 本地复抄解析器要求 id+home_type 双全，存量绑定 → None →
// 三臂全空 → no_recording 误报（报文明明就在会话 llm/ 扁平臂）。
#[tokio::test]
async fn agt_replay_auto_match_finds_flat_legacy_session_llm_round() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_ctx(&dir);
    let ws = dir.path();
    let h = LogsHandler;

    agt_seed_store(ws);
    agt_write_ledger(ws, &[agt_projection_record(1, RAW_KEY)]);

    // 存量绑定 home：meta 锚只有 home_agent_id + 扁平位
    // agents/{id}/home/llm/{ts}_{rand}/ 报文（round 1 正确 envelope）
    let home_id = "b1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6";
    let sdir = session_log_dir(ws.to_str().unwrap());
    std::fs::create_dir_all(&sdir).unwrap();
    std::fs::write(
        sdir.join(format!("{STEM}.meta.json")),
        serde_json::json!({
            "key": RAW_KEY,
            "home_agent_id": home_id,
        })
        .to_string(),
    )
    .unwrap();
    let llm_round = ws
        .join("agents")
        .join(home_id)
        .join("home")
        .join("llm")
        .join("2026-08-28_07-00-00_f1");
    std::fs::create_dir_all(&llm_round).unwrap();
    let envelope = serde_json::json!({
        "timestamp": "2026-08-28T07:00:00+08:00",
        "round": 1,
        "body": {
            "model": "test-model",
            "messages": agt_msgs()
                .iter()
                .map(|m| serde_json::to_value(m).unwrap())
                .collect::<Vec<_>>(),
            "tools": [],
            "messages_count": agt_msgs().len(),
            "tools_count": 0,
        },
    });
    std::fs::write(
        llm_round.join("01.AI.Request.raw.json"),
        envelope.to_string(),
    )
    .unwrap();

    // 臂② request_logs 一级与臂③ _no_session 二级各留不匹配 decoy——
    // 证明命中只能来自臂① 的扁平位解析
    let decoy_msgs = &agt_msgs()[..1];
    agt_request_dir(ws, "2026-08-28_07-00-01_d9", 1, decoy_msgs);
    let ns_dir = request_log_dir(ws.to_str().unwrap())
        .join("_no_session")
        .join("2026-08-28_07-00-02_n1");
    std::fs::create_dir_all(&ns_dir).unwrap();
    let ns_envelope = serde_json::json!({
        "timestamp": "2026-08-28T07:00:00+08:00",
        "round": 1,
        "body": {
            "model": "test-model",
            "messages": decoy_msgs
                .iter()
                .map(|m| serde_json::to_value(m).unwrap())
                .collect::<Vec<_>>(),
        },
    });
    std::fs::write(
        ns_dir.join("01.AI.Request.raw.json"),
        ns_envelope.to_string(),
    )
    .unwrap();

    let out = h
        .replay_verify(
            replay_store_from_ctx(&ctx).unwrap(),
            ws.to_str().unwrap(),
            STEM,
            1,
            None,
            Some("trace-1"),
        )
        .unwrap()
        .unwrap();
    // 存量绑定会话从扁平位 llm/ 命中（byte_exact 主链路），不再 no_recording
    assert_eq!(out["verdict"], "byte_exact", "{out}");
    assert_eq!(out["request_id"], "2026-08-28_07-00-00_f1", "{out}");
}

#[cfg(feature = "memory")]
#[tokio::test]
async fn agt_session_list_bm25_query_on_empty_workspace() {
    // query 无可匹配会话 → docs 空 → avg_len 0 守卫臂（1237-1238）+
    // 块完整走空（1260）
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_ctx(&dir);
    let out = LogsHandler
        .handle_cmd(
            "session_list",
            Some(serde_json::json!({ "query": "hello" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 0, "{out}");
}

// ============================================================
// 文件名/目录助手
// ============================================================

#[test]
fn agt_parse_cluster_dir_name_none_and_sorted_files_missing_dir() {
    // 无时间戳前缀 → None（568/570 臂）
    assert_eq!(parse_cluster_dir_name("junk_task"), None);
    assert_eq!(parse_cluster_dir_name(""), None);
    // 毫秒形态与朴素形态都认
    let (ts, id) =
        parse_cluster_dir_name("2026-08-28_07-00-00-123_task9").expect("ms form must parse");
    assert_eq!(id, "task9");
    assert!(ts.starts_with("2026-08-28_07-00-00"));
    let (_, id) = parse_cluster_dir_name("2026-08-28_07-00-00_task9").expect("plain form");
    assert_eq!(id, "task9");

    // 目录缺失 → Ok(空表)（594 臂；loud 化后 NotFound 是唯一容忍臂）
    let empty = sorted_files(Path::new("Z:/agt-no-such-dir-9x")).unwrap();
    assert!(empty.is_empty());
}

// BUG-20261127-032：同前缀 tie 组内按文件名排序（副键）。旧实现
// sort_by_key 只按数字前缀（stable），tie 组保持 read_dir 返回序——
// NTFS 字典序恰合写序、ext4 哈希序可任意翻转 → parse_request_iterations
// 的 response/Local 挂靠错配（Response.raw 先于 Request.raw 被消费时
// 挂上一迭代并覆盖其 response）。纯函数直测：对抗序输入 → 断言
// (前缀数值, 文件名) 全序。注：Windows/NTFS 上 read_dir 本就按名字序
// 返回，端到端红不可观测——本测试是纯函数级红绿锚点（突变
// sort_by_key-only 即红），端到端语义由既有 parse_request_iterations
// 用例覆盖。
#[test]
fn agt_sort_files_tie_breaks_by_name() {
    let mk = |n: &str| {
        (
            n.split('.').next().unwrap().parse::<usize>().unwrap(),
            n.to_string(),
            PathBuf::from(n),
        )
    };
    // 对抗序输入：idx 5 组内 Local/Response 先于 Request（ext4 哈希序
    // 形态），idx 10 排在 idx 9 前（前缀数值序仍优先于名字序）。
    let mut files = vec![
        mk("05.Local.md"),
        mk("10.AI.Response.raw.json"),
        mk("05.AI.Response.raw.json"),
        mk("05.AI.Request.raw.json"),
        mk("09.AI.Response.raw.json"),
    ];
    sort_files_by_prefix_then_name(&mut files);
    let names: Vec<&str> = files.iter().map(|(_, n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "05.AI.Request.raw.json",
            "05.AI.Response.raw.json",
            "05.Local.md",
            "09.AI.Response.raw.json",
            "10.AI.Response.raw.json",
        ]
    );
}

// BUG-20261123-033：parse 函数防穿越前置闸。ts 段被 chrono 全串严格匹配
// 锁死，但 suffix 段此前放行——`"2026-01-01_00-00-00_../../x"` 会以更靠
// 前的 `_` 分割让 ts 段 parse 成功、`../../x` 回传给调用方 join，相对组
// 件逃出日志根目录。合法名（`ts_{:03x}` 十六进制 / UUID task_id）不含路
// 径元字符，前置拒绝不影响合法形态。
#[test]
fn agt_parse_dir_name_rejects_traversal_metacharacters() {
    // 精确复现 exploit 形态：ts 段合法 + suffix 段相对穿越
    assert_eq!(parse_request_dir_name("2026-01-01_00-00-00_../../x"), None);
    // 分隔符形态（正斜杠 / 反斜杠）与 `..` 子串
    assert_eq!(parse_request_dir_name("2026-01-01_00-00-00_a/b"), None);
    assert_eq!(parse_request_dir_name("2026-01-01_00-00-00_a\\b"), None);
    assert_eq!(parse_request_dir_name("2026-01-01_00-00-00_a..b"), None);
    // 头部带穿越（分隔符在 ts 段之前同样拒）
    assert_eq!(parse_request_dir_name("../../2026-01-01_00-00-00_x"), None);
    // 合法形态照常解析（十六进制后缀 = request_logger 实际产物）
    let (ts, suffix) =
        parse_request_dir_name("2026-01-01_00-00-00_abc").expect("legit request name parses");
    assert_eq!(ts, "2026-01-01_00-00-00");
    assert_eq!(suffix, "abc");

    // cluster 侧同构收紧
    assert_eq!(
        parse_cluster_dir_name("2026-08-28_07-00-00_../../evil"),
        None
    );
    assert_eq!(
        parse_cluster_dir_name("2026-08-28_07-00-00-123_..\\x"),
        None
    );
    let (_, id) = parse_cluster_dir_name("2026-08-28_07-00-00_e1f2a3b4-c5d6")
        .expect("legit uuid task_id parses");
    assert_eq!(id, "e1f2a3b4-c5d6");
}

// ============================================================
// scan_session_logs：空文件跳过 + undelivered/title 回填
// ============================================================

#[test]
fn agt_scan_session_logs_empty_file_skipped_and_meta_backfilled() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sdir = session_log_dir(ws.to_str().unwrap());
    std::fs::create_dir_all(&sdir).unwrap();

    // 空 jsonl → lines 空 → continue（286 臂）；非 jsonl 忽略
    std::fs::write(sdir.join("web_empty.jsonl"), "").unwrap();
    std::fs::write(sdir.join("notes.txt"), "not a session").unwrap();
    // 正常会话 + sidecar meta（title + undelivered>0 → 352 臂）
    std::fs::write(
        sdir.join("web_a.jsonl"),
        "{\"role\":\"user\",\"content\":\"hi\",\"timestamp\":\"2026-08-28T07:00:00Z\"}\n",
    )
    .unwrap();
    std::fs::write(
        sdir.join("web_a.meta.json"),
        "{\"title\":\"My Title\",\"undelivered\":2}",
    )
    .unwrap();

    let sessions = scan_session_logs(ws.to_str().unwrap()).unwrap();
    assert_eq!(sessions.len(), 1, "empty jsonl and txt must be skipped");
    let s = &sessions[0];
    assert_eq!(s["id"], "web_a");
    assert_eq!(s["title"], "My Title");
    assert_eq!(s["undelivered"], 2);
    assert_eq!(s["messageCount"], 1);
    assert_eq!(s["channel"], "web");
}

// ============================================================
// 审计链段收集 + prev_hash mismatch（security 门控）
// ============================================================

#[cfg(feature = "security")]
fn agt_audit_event(prev_hash: &str, operation: &str) -> serde_json::Value {
    serde_json::json!({
        "id": format!("evt-{operation}"),
        "timestamp": "2026-08-28T07:00:00Z",
        "operation": operation,
        "tool_name": "exec",
        "user": "agt",
        "source": "web",
        "target": "/tmp/x",
        "decision": "allow",
        "reason": "rule",
        "hash": "",
        "prev_hash": prev_hash,
    })
}

#[cfg(feature = "security")]
#[test]
fn agt_audit_chain_segment_collection_arms() {
    // 根路径无 parent → 段扫描提前返回（629 臂）。
    // 该路径本身作为盘符目录存在，因此最多只包含它自己。
    let root = Path::new("C:\\");
    let root_only = collect_audit_segments(root).expect("root enumeration ok");
    assert!(
        root_only.iter().all(|p| p == root),
        "parentless path must not gain segment entries: {root_only:?}"
    );
    assert!(root_only.len() <= 1);

    // 主链文件 + 空行（660）+ 段目录不可读（656）+ 段文件
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("audit_chain.jsonl");
    let e1 = agt_audit_event(&"0".repeat(64), "op1");
    let e2 = agt_audit_event(&"0".repeat(64), "op2");
    std::fs::write(
        &main,
        format!(
            "{}\n\n{}\n",
            serde_json::to_string(&e1).unwrap(),
            serde_json::to_string(&e2).unwrap()
        ),
    )
    .unwrap();
    // 段命名匹配 `audit_chain*_seg` → 是目录 → 读失败 → Err 拒绝
    //（BUG-20261226-047：旧形态 `continue` 静默跳段，chain_verify 在
    // 残子集上出 valid 裁决 = 假绿；此处重写为健康路径 + 拒绝双臂）。
    std::fs::write(
        dir.path().join("audit_chain_seg2.jsonl"),
        serde_json::to_string(&agt_audit_event(&"0".repeat(64), "op3")).unwrap(),
    )
    .unwrap();

    // 健康路径：主链 + 空行跳过 + 可读段文件全量回收。
    let events = read_all_audit_events(&main).expect("healthy chain must read");
    assert_eq!(
        events.len(),
        3,
        "blank line skipped; segment file events included"
    );
    assert_eq!(events[0].operation, "op1");
    assert_eq!(events[2].operation, "op3");

    // BUG-20261226-047：不可读段（同名目录）= Err，不再静默跳过。
    std::fs::create_dir_all(dir.path().join("audit_chain_seg1.jsonl")).unwrap();
    let err = read_all_audit_events(&main).expect_err("unreadable segment must refuse");
    assert!(err.contains("段读取失败"), "honest diagnosis: {err}");
}

#[cfg(feature = "security")]
#[test]
fn agt_audit_segment_torn_utf8_recovers_events() {
    // BUG-20261205-016：段内撕裂多字节 UTF-8 不再整段消失——坏行落逐行
    // JSON 容错，前后合法事件照常回收。
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("audit_chain.jsonl");
    let e1 = agt_audit_event(&"0".repeat(64), "op1");
    let e2 = agt_audit_event(&"0".repeat(64), "op2");
    let mut torn = "{\"id\":\"evt-torn\",\"operation\":\"写入中文"
        .as_bytes()
        .to_vec();
    torn.truncate(torn.len() - 1); // 悬挂「文」的前 2 字节
    torn.push(b'\n');
    let mut bytes = serde_json::to_string(&e1).unwrap().into_bytes();
    bytes.push(b'\n');
    bytes.extend_from_slice(&torn);
    bytes.extend_from_slice(serde_json::to_string(&e2).unwrap().as_bytes());
    bytes.push(b'\n');
    std::fs::write(&main, bytes).unwrap();

    let events = read_all_audit_events(&main).expect("torn utf8 line recovers events");
    assert_eq!(events.len(), 2, "撕裂行丢弃、前后事件回收");
    assert_eq!(events[0].operation, "op1");
    assert_eq!(events[1].operation, "op2");
}

#[cfg(feature = "security")]
#[test]
fn agt_audit_chain_envelope_lines_skipped_in_direct_reader() {
    // 静态加密：直读者逐行 decrypt_line——明文行零拷贝放行（既有
    // 断言不漂移）；信封行 ct 为乱码（无论 provider 态 AEAD 必失败或
    // 解出非 UTF-8 → 原串放行）+ 损坏 nonce（长度非法，解码侧闸拦，
    // 不炸读者进程）→ 解析失败 = 诚实跳过，不误计。
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("audit_chain.jsonl");
    let e1 = agt_audit_event(&"0".repeat(64), "plain-op");
    std::fs::write(
        &main,
        format!(
            "{}\n{}\n{}\n{}\n",
            serde_json::to_string(&e1).unwrap(),
            r#"{"enc":"a256gcm","kid":"audit_chain","nonce":"QUJDRA==","ct":"bm90LXJlYWwtY2lwaGVydGV4dA=="}"#,
            r#"{"enc":"a256gcm","kid":"audit_chain","nonce":"!!!","ct":"@@@"}"#,
            "not-json-at-all",
        ),
    )
    .unwrap();

    let events = read_all_audit_events(&main).expect("envelope lines skipped; plaintext parsed");
    assert_eq!(
        events.len(),
        1,
        "envelope lines (undecryptable/corrupt) skipped; plaintext parsed"
    );
    assert_eq!(events[0].operation, "plain-op");
}

/// BUG-20261226-047：不可读段（同名目录）→ chain_verify 诚实 Err
///（拒绝在残子集上出校验裁决），不再 valid:true 假绿。
#[cfg(feature = "security")]
#[tokio::test]
async fn agt_chain_verify_unreadable_segment_refuses_bug_20261226_047() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_ctx(&dir);
    let main = audit_chain_path(dir.path().to_str().unwrap());
    std::fs::create_dir_all(main.parent().unwrap()).unwrap();
    let e1 = agt_audit_event(&"0".repeat(64), "op1");
    std::fs::write(&main, format!("{}\n", serde_json::to_string(&e1).unwrap())).unwrap();
    std::fs::create_dir_all(main.parent().unwrap().join("audit_chain_seg2.jsonl")).unwrap();

    let err = LogsHandler
        .handle_cmd("chain_verify", Some(serde_json::json!({})), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("段读取失败"), "honest diagnosis: {err}");
}

/// BUG-20261227-057：加密链 + 撕裂非 UTF-8 段尾（截断多字节字符）+
/// DEK 不可用 → 信封探测必须仍检出信封行（读纪律与真相面 lossy 对齐），
/// chain_verify 带 DEK 诚实注记——修复前探测面 read_to_string 整文件
/// 失败 → 漏检 → 无注记 valid=true（自证绿）。
#[cfg(feature = "security")]
#[tokio::test]
async fn agt_chain_verify_envelope_note_survives_torn_utf8_bug_20261227_057() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_ctx(&dir);
    let main = audit_chain_path(dir.path().to_str().unwrap());
    std::fs::create_dir_all(main.parent().unwrap()).unwrap();

    let envelope = r#"{"enc":"a256gcm","kid":"audit_chain","nonce":"QUJDRA==","ct":"bm90LXJlYWwtY2lwaGVydGV4dA=="}"#;
    let mut raw = envelope.as_bytes().to_vec();
    raw.push(b'\n');
    // 截断的三字节 UTF-8 字符（0xE5 需两个后续字节，只写一个）= 非法 UTF-8 撕裂尾
    raw.extend_from_slice(b"\xe5\x8c\n");
    std::fs::write(&main, &raw).unwrap();

    let out = LogsHandler
        .handle_cmd("chain_verify", Some(serde_json::json!({})), &ctx)
        .await
        .expect("lossy 读面下 chain_verify 不因撕裂尾失败")
        .expect("verify body present");
    assert_eq!(out["valid"], serde_json::json!(true));
    assert!(
        out["note"].as_str().unwrap_or_default().contains("DEK"),
        "torn-utf8 encrypted chain must surface DEK honesty note: {out}"
    );
}

#[cfg(feature = "security")]
#[tokio::test]
async fn agt_chain_list_prev_hash_mismatch_break_reason() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_ctx(&dir);
    let main = audit_chain_path(dir.path().to_str().unwrap());

    // ev1 合法（prev 全零）；ev2 prev_hash 非零且 ≠ ev1.hash、自身 hash 正确
    // → hash_match 但 prev_ok=false → breakReason "prev_hash mismatch"（1071 臂）
    let mut e1 = agt_audit_event(&"0".repeat(64), "op1");
    let ev1: nemesis_security::integrity::AuditEvent = serde_json::from_value(e1.clone()).unwrap();
    e1["hash"] = serde_json::json!(compute_audit_hash(&ev1));
    let mut e2 = agt_audit_event(&"f".repeat(64), "op2");
    let ev2: nemesis_security::integrity::AuditEvent = serde_json::from_value(e2.clone()).unwrap();
    e2["hash"] = serde_json::json!(compute_audit_hash(&ev2));
    std::fs::create_dir_all(main.parent().unwrap()).unwrap();
    std::fs::write(
        &main,
        format!(
            "{}\n{}\n",
            serde_json::to_string(&e1).unwrap(),
            serde_json::to_string(&e2).unwrap()
        ),
    )
    .unwrap();

    let out = LogsHandler
        .handle_cmd("chain_list", Some(serde_json::json!({ "limit": 10 })), &ctx)
        .await
        .unwrap()
        .unwrap();
    let segs = out["segments"].as_array().unwrap();
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[0]["valid"], true);
    assert_eq!(segs[0]["breakReason"], serde_json::Value::Null);
    assert_eq!(segs[1]["breakReason"], "prev_hash mismatch", "{out}");
    assert_eq!(segs[1]["valid"], false);
}

// ============================================================
// build_request_entry / build_cluster_task_entry 落穿臂
// ============================================================

#[tokio::test]
async fn agt_request_entry_survives_invalid_json_and_headerless_md() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_ctx(&dir);
    let ws = dir.path();

    let d = request_log_dir(ws.to_str().unwrap()).join("2026-08-28_07-00-00_f1");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("01.AI.Request.raw.json"), b"{not json").unwrap(); // 1739 落穿
    std::fs::write(d.join("02.AI.Response.raw.json"), b"not json at all").unwrap(); // 1757 落穿
    std::fs::write(d.join("03.response.md"), "# no headers here\n").unwrap(); // 1771 落穿
    let good_req = serde_json::json!({
        "round": 1,
        "body": { "model": "m1", "messages": [{"role":"user","content":"q"}] },
    });
    std::fs::write(d.join("04.AI.Request.raw.json"), good_req.to_string()).unwrap();
    let good_resp = serde_json::json!({
        "round": 1,
        "duration_ms": 120,
        "body": { "choices": [ { "message": { "role": "assistant", "content": "a",
            "tool_calls": [{"id":"1"},{"id":"2"}] } } ] },
    });
    std::fs::write(d.join("05.AI.Response.raw.json"), good_resp.to_string()).unwrap();

    let out = LogsHandler
        .handle_cmd("requests", Some(serde_json::json!({ "limit": 10 })), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 1, "{out}");
    let entry = &out["entries"][0];
    assert_eq!(entry["id"], "2026-08-28_07-00-00_f1");
    assert_eq!(entry["model"], "m1");
    assert_eq!(entry["duration_ms"], 120, "sum of valid response raw");
    assert_eq!(entry["toolCallCount"], 2);
}

#[tokio::test]
async fn agt_cluster_task_entry_error_local_md_marks_failed() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_ctx(&dir);
    let ws = dir.path();

    // 坏 JSON 响应（1844 落穿）+ 带 Error 的 Local.md（1846-1851）→ failed（1874）
    agt_cluster_task(
        ws,
        "devE",
        "2026-08-28_07-00-00_tE",
        &[
            ("01.AI.Response.raw.json", b"{bad".to_vec()),
            ("02.Local.md", b"### Error\nboom\n".to_vec()),
            ("03.Local.md", b"all good here\n".to_vec()),
        ],
    );
    let out = LogsHandler
        .handle_cmd(
            "cluster_task_list",
            Some(serde_json::json!({ "device_id": "devE" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    let entry = &out["entries"][0];
    assert_eq!(entry["status"], "failed", "{out}");
}

// ============================================================
// parse_request_iterations：stub 迭代 + Local.md 挂接 + round 兜底
// ============================================================

#[test]
fn agt_parse_request_iterations_stub_and_locals_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().join("iter");
    std::fs::create_dir_all(&d).unwrap();

    // 响应先于任何请求出现（iterations 为空）→ stub（1977-1984 臂）
    std::fs::write(d.join("00.AI.Response.raw.json"), b"{\"round\": 5}").unwrap();
    let r1 = serde_json::json!({
        "round": 1,
        "body": { "model": "m", "messages": [{"role":"user","content":"q"}] },
    });
    std::fs::write(d.join("01.AI.Request.raw.json"), r1.to_string()).unwrap();
    std::fs::write(
        d.join("02.Local.md"),
        "## Operation 1: exec\n**Name**: exec\n**Status**: ok\n### Arguments\n{\"path\":\"a\"}\n### Result\nhello\n### Duration\n0.05s\n",
    )
    .unwrap();
    let resp1 = serde_json::json!({
        "round": 1, "duration_ms": 10,
        "body": { "choices": [ { "message": { "role": "assistant", "content": "ok" } } ] },
    });
    std::fs::write(d.join("03.AI.Response.raw.json"), resp1.to_string()).unwrap();
    // 坏 JSON 请求 → round 兜底 = iterations.len()+1 = 3（1946 unwrap_or 臂）
    std::fs::write(d.join("04.AI.Request.raw.json"), b"{nope").unwrap();

    let iterations = parse_request_iterations(&d).unwrap();
    let arr = iterations.as_array().unwrap();
    assert_eq!(arr.len(), 3, "{iterations}");
    assert_eq!(arr[0]["round"], 5, "orphan response opens a stub iteration");
    assert_eq!(
        arr[0]["request"]["model"], "",
        "stub has no request envelope"
    );
    assert_eq!(arr[0]["response"]["duration_ms"], 0);
    assert_eq!(arr[1]["round"], 1);
    // 02.Local.md 挂到迭代 1（1987-1988 臂）
    let tools = arr[1]["toolResults"].as_array().unwrap();
    assert_eq!(tools.len(), 1, "tools: {tools:?}");
    assert_eq!(tools[0]["name"], "exec");
    assert_eq!(tools[0]["result"]["output"], "hello\n");
    assert_eq!(tools[0]["duration_ms"], 50);
    assert_eq!(tools[0]["args"]["path"], "a");
    // 迭代 1 的响应已配对
    assert_eq!(arr[1]["response"]["content"], "ok");
    // 迭代 2：坏 JSON 请求 → round=3，envelope 不可读 → 默认空
    assert_eq!(arr[2]["round"], 3);
    assert_eq!(arr[2]["request"]["model"], "");
}

// ============================================================
// read_round_envelope / envelope_matches_round 拒绝臂
// ============================================================

#[test]
fn agt_read_round_envelope_skip_arms_and_matches_rejections() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().join("env");
    std::fs::create_dir_all(&d).unwrap();
    // 不可读（非法 UTF-8 字节）→ 2052 臂
    std::fs::write(d.join("00.AI.Request.raw.json"), [0xFFu8, 0xFE, 0x00]).unwrap();
    // 坏 JSON → 2055 臂
    std::fs::write(d.join("01.AI.Request.raw.json"), b"{nope").unwrap();
    // round 1 / round 2 各一份合法
    let m1 = serde_json::json!({
        "round": 1,
        "body": { "messages": [
            {"role":"user","content":"a"},{"role":"assistant","content":"b"},{"role":"user","content":"c"}
        ]},
    });
    std::fs::write(d.join("02.AI.Request.raw.json"), m1.to_string()).unwrap();
    let m2 =
        serde_json::json!({ "round": 2, "body": { "messages": [{"role":"user","content":"x"}] } });
    std::fs::write(d.join("03.AI.Request.raw.json"), m2.to_string()).unwrap();

    let hit = read_round_envelope(&d, 1)
        .expect("scan must not error")
        .expect("round 1 must resolve past bad files");
    assert_eq!(hit.len(), 3);
    // 全部不匹配 → 终 None（2058 continue + 2065 None 臂）
    assert_eq!(read_round_envelope(&d, 9).unwrap(), None);

    // round 缺失 → false（2027 臂）
    assert!(!envelope_matches_round(&d, 9, &["user".into()], 1).unwrap());
    // 条数不符 → false（2030 臂）
    assert!(!envelope_matches_round(&d, 1, &["user".into(), "assistant".into()], 2).unwrap());
    // 全匹配 → true
    assert!(
        envelope_matches_round(
            &d,
            1,
            &["user".into(), "assistant".into(), "user".into()],
            3
        )
        .unwrap()
    );
}

// ============================================================
// replay：台账记录 session_key 为空 → store_key 回退 STEM → Unavailable
// ============================================================

#[tokio::test]
async fn agt_replay_empty_record_key_store_fallback_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_ctx(&dir);
    let ws = dir.path();

    agt_seed_store(ws);
    // 记录 session_key 为空 → store_key 回退为 STEM（1559 臂）→ 以 STEM 查
    // 会话库为空 → Unavailable（1602-1613 臂）
    agt_write_ledger(ws, &[agt_projection_record(1, "")]);
    agt_request_dir(ws, "2026-08-28_07-00-01_r1", 1, &agt_msgs());

    let out = LogsHandler
        .replay_verify(
            replay_store_from_ctx(&ctx).unwrap(),
            ws.to_str().unwrap(),
            STEM,
            1,
            None,
            None,
        )
        .unwrap()
        .unwrap();
    assert_eq!(out["verdict"], "unavailable", "{out}");
    assert_eq!(out["ok"], false);
    assert_eq!(out["needed"], 3);
    assert_eq!(out["available"], 0);
    assert_eq!(out["request_id"], "2026-08-28_07-00-01_r1");
}

// ============================================================
// parse_local_tool_results / build_iteration_json 边臂
// ============================================================

#[test]
fn agt_parse_local_tool_results_empty_name_and_duration_arms() {
    // 空 content：无 op → 无 flush → 空
    assert!(parse_local_tool_results("").is_empty());
    // op 头后无 **Name** 即遇分隔 → flush 空名直接 return（2245 臂）
    assert!(parse_local_tool_results("## Operation 1: T\n---\n").is_empty());

    let content = concat!(
        "## Operation 1: A\n",
        "**Name**: exec\n",
        "**Status**: ok\n",
        "### Arguments\n",
        "```json\n",
        "{\"x\":1}\n",
        "```\n",
        "### Result\n",
        "out1\n",
        "### Duration\n",
        "0.02s\n",
        "## Operation 2: B\n",
        "**Name**: read\n",
        "**Status**: ok\n",
        "### Arguments\n",
        "not-json\n",
        "### Result\n",
        "out2\n",
        "## Operation 3: C\n",
        "**Name**: rm\n",
        "**Status**: err\n",
        "### Error\n",
        "denied\n",
        "### Duration: junk\n",
    );
    let out = parse_local_tool_results(content);
    assert_eq!(out.len(), 3, "{out:?}");
    // op1：代码栅栏跳过（2357 臂），args 解析为 JSON，duration 20ms
    assert_eq!(out[0]["name"], "exec");
    assert_eq!(out[0]["args"]["x"], 1);
    assert_eq!(out[0]["duration_ms"], 20);
    // op2：无 Duration 行 → 不插 duration 字段（2272 落穿臂）；args 非法 → 字符串兜底
    assert!(out[1].get("duration_ms").is_none(), "{:?}", out[1]);
    assert_eq!(out[1]["args"], "not-json");
    // op3：error 臂 + 坏内联 Duration（宽容臂解析失败旗留立、其后无行可
    // 消费）→ 仍无 duration 字段
    assert_eq!(out[2]["result"]["error"], "denied\n");
    assert!(out[2].get("duration_ms").is_none());
}

#[test]
fn agt_parse_local_tool_results_duration_writer_two_line_form() {
    // BUG-20261106-023 回归锁：写入端单一真相源（request_logger.rs
    // log_local_operations）发射两行形态 `### Duration\n{:.3}s\n\n`，值在
    // 标题的**下一行**。修复前读端只认同行内联形态 → 值行被当正文静默
    // 丢弃 → duration_ms 恒 0 → flush 的 >0 守卫让
    // logs.request_detail / logs.cluster_task_detail 的 iterations 永不
    // 携带工具时长。夹具按写入端真实字节形态构造（含尾随空行 + --- 分隔）。
    let content = concat!(
        "## Operation 1: exec\n",
        "**Name**: exec\n",
        "**Status**: ok\n",
        "### Arguments\n",
        "```json\n",
        "{\"cmd\":\"ls\"}\n",
        "```\n",
        "### Result\n",
        "out\n",
        "### Duration\n",
        "0.022s\n",
        "\n",
        "---\n",
        "\n",
        "## Operation 2: exec\n",
        "**Name**: exec\n",
        "**Status**: ok\n",
        "### Arguments\n",
        "```json\n",
        "{\"cmd\":\"sleep\"}\n",
        "```\n",
        "### Result\n",
        "done\n",
        "### Duration\n",
        "1.500s\n",
        "\n",
        "---\n",
        "\n",
    );
    let out = parse_local_tool_results(content);
    assert_eq!(out.len(), 2, "{out:?}");
    assert_eq!(out[0]["name"], "exec");
    assert_eq!(out[0]["args"]["cmd"], "ls");
    assert_eq!(out[0]["duration_ms"], 22, "{:?}", out[0]);
    assert_eq!(out[1]["duration_ms"], 1500, "{:?}", out[1]);

    // 历史手写日志的内联形态（`### Duration 0.05s` 同行带值）宽容臂仍可用。
    let inline = concat!(
        "## Operation 1: exec\n",
        "**Name**: exec\n",
        "**Status**: ok\n",
        "### Result\n",
        "out\n",
        "### Duration 0.05s\n",
    );
    let out = parse_local_tool_results(inline);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0]["duration_ms"], 50, "{:?}", out[0]);
}

// ============================================================
// BUG-20261201-124：parse_local_tool_results 围栏感知（读端漏收编修复）。
// 写入端（request_logger 122 横扫）对 Arguments/Result/Error 自适应围栏
// 化后，本读端仍只跳围栏边界行——围栏内内容行照常进结构指令解析，工具
// 输出含 `### Error` / `## Operation` / `**Name**:` / `---` 等行时发生
// 形态腐蚀（成功结果伪造成 error 形态）、幻影操作、字段污染与提前截断。
// ============================================================

#[test]
fn b124_fenced_result_hostile_directives_stay_content() {
    // 3 反引号历史定长围栏内的伪结构行全量保留：单一 op、output 形态、
    // status 不被围栏内 **Status** 污染、`---` 不提前 flush。
    let content = concat!(
        "## Operation 1: exec\n",
        "**Name**: exec\n",
        "**Status**: success\n",
        "### Arguments\n",
        "```json\n",
        "{\"cmd\":\"cat log.md\"}\n",
        "```\n",
        "### Result\n",
        "```text\n",
        "step1 ok\n",
        "### Error: ECONNREFUSED (excerpt from tool output)\n",
        "## Operation 2: fake\n",
        "**Name**: phantom\n",
        "**Status**: failed\n",
        "---\n",
        "final line\n",
        "```\n",
        "### Duration\n",
        "0.012s\n",
        "\n",
        "---\n",
        "\n",
    );
    let out = parse_local_tool_results(content);
    // 修复前：`### Error:` 行置 in_error → --- 提前 flush 成 error 形态；
    // `## Operation 2` 幻影 op；`**Status**: failed` 字段污染。
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0]["name"], "exec");
    assert_eq!(out[0]["result"]["status"], "success", "{:?}", out[0]);
    assert!(
        out[0]["result"].get("error").is_none(),
        "成功结果不得被围栏内 ### Error 行伪造成 error 形态：{:?}",
        out[0]
    );
    let output = out[0]["result"]["output"].as_str().unwrap();
    assert!(output.contains("step1 ok"), "{output}");
    assert!(output.contains("### Error: ECONNREFUSED"), "{output}");
    assert!(output.contains("## Operation 2: fake"), "{output}");
    assert!(output.contains("**Name**: phantom"), "{output}");
    assert!(output.contains("**Status**: failed"), "{output}");
    assert!(
        output.contains("final line"),
        "围栏内 --- 不得提前截断尾段：{output}"
    );
    assert_eq!(out[0]["duration_ms"], 12, "{:?}", out[0]);
}

#[test]
fn b124_fenced_args_section_markers_stay_content() {
    // Arguments 围栏内的 `### Result` 行不得切节、`**Name**:` 行不得污染
    // 字段——修复前 args 被拦腰截断、name 被覆写成 fake-args-name。
    let content = concat!(
        "## Operation 1: write\n",
        "**Name**: write\n",
        "**Status**: ok\n",
        "### Arguments\n",
        "```json\n",
        "plan:\n",
        "### Result (literal header inside args text)\n",
        "**Name**: fake-args-name\n",
        "```\n",
        "### Result\n",
        "written\n",
    );
    let out = parse_local_tool_results(content);
    assert_eq!(out.len(), 1, "{out:?}");
    assert_eq!(out[0]["name"], "write", "围栏内 **Name** 不得污染字段");
    // args 全文保留（非 JSON → 字符串兜底），不被切进 result。
    assert_eq!(
        out[0]["args"],
        "plan:\n### Result (literal header inside args text)\n**Name**: fake-args-name",
        "{:?}",
        out[0]["args"]
    );
    assert_eq!(out[0]["result"]["output"], "written\n", "{:?}", out[0]);
}

#[test]
fn b124_adaptive_fence_inner_backtick_lines_stay_content() {
    // 写盘端自适应围栏（md_fence_len 恒 ≥4）：4 反引号围栏内的 ```python /
    // ``` 行是内容不是边界——既不误开新栏也不误闭当前栏。
    let content = concat!(
        "## Operation 1: read\n",
        "**Name**: read\n",
        "**Status**: ok\n",
        "### Result\n",
        "````text\n",
        "```python\n",
        "print('### Error')\n",
        "```\n",
        "````\n",
        "### Duration\n",
        "0.005s\n",
    );
    let out = parse_local_tool_results(content);
    assert_eq!(out.len(), 1, "{out:?}");
    let output = out[0]["result"]["output"].as_str().unwrap();
    assert!(output.contains("```python"), "{output}");
    assert!(output.contains("print('### Error')"), "{output}");
    // 3 反引号行（run < 开栏 4）不闭栏，正文不提前断。
    assert!(output.contains("```\n"), "{output}");
    assert_eq!(out[0]["duration_ms"], 5, "{:?}", out[0]);
}

#[test]
fn b124_request_logger_roundtrip_hostile_result_survives() {
    // 写入端↔读端契约锁：RequestLogger 真实写盘（log_local_operations，
    // 自适应围栏）→ parse_local_tool_results 读回。敌意结果经围栏化 +
    // 围栏感知解析后原文往返，形态不被腐蚀、无幻影 op。
    use nemesis_agent::request_logger::{
        LocalOperationInfo, LoggingConfig, OperationInfo, RequestLogger,
    };
    let dir = tempfile::tempdir().unwrap();
    let logger = RequestLogger::new_with_paths(
        LoggingConfig {
            enabled: true,
            ..Default::default()
        },
        dir.path().to_path_buf(),
        Some("b124roundtrip".to_string()),
    );
    logger.create_session().unwrap();
    let hostile = concat!(
        "done\n",
        "### Error: excerpt\n",
        "## Operation 99: fake\n",
        "**Status**: failed\n",
        "---\n",
        "```rust\n",
        "fn x() {}\n",
        "```\n",
        "tail\n",
    );
    let info = LocalOperationInfo {
        round: 1,
        timestamp: chrono::Local::now(),
        operations: vec![OperationInfo {
            op_type: "exec".into(),
            name: "exec".into(),
            status: "success".into(),
            error: String::new(),
            duration_ms: 33,
            arguments: "{\"cmd\":\"cat notes.md\"}".into(),
            result: hostile.to_string(),
        }],
    };
    logger.log_local_operations(&info);
    let session_dir = logger
        .session_dir()
        .expect("create_session 后 session_dir 在场");
    let written = std::fs::read_to_string(session_dir.join("00.Local.md"))
        .expect("00.Local.md 已写盘（无 tokio runtime → 同步写）");
    let out = parse_local_tool_results(&written);
    assert_eq!(out.len(), 1, "{out:?}\n---written---\n{written}");
    assert_eq!(out[0]["name"], "exec");
    assert_eq!(out[0]["result"]["status"], "success", "{:?}", out[0]);
    assert!(out[0]["result"].get("error").is_none(), "{:?}", out[0]);
    assert_eq!(out[0]["duration_ms"], 33, "{:?}", out[0]);
    // args 经围栏往返仍是合法 JSON。
    assert_eq!(out[0]["args"]["cmd"], "cat notes.md", "{:?}", out[0]);
    // 敌意原文逐行保留（写入端格式在正文后多一个空行累积，容忍尾随差异）。
    let output = out[0]["result"]["output"].as_str().unwrap();
    for line in [
        "done",
        "### Error: excerpt",
        "## Operation 99: fake",
        "**Status**: failed",
        "---",
        "```rust",
        "fn x() {}",
        "```",
        "tail",
    ] {
        assert!(output.contains(line), "缺 [{line}]：{output}");
    }
}

#[test]
fn agt_build_iteration_json_unreadable_local_yields_empty_tool_results() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("09.Local.md");
    std::fs::write(&local, [0xFFu8, 0xFE, 0x00]).unwrap(); // 非法 UTF-8 → 读取失败（2168-2170 臂）
    let group = IterationFiles {
        request: None,
        response: None,
        locals: vec![local],
        round: 3,
    };
    let json = build_iteration_json(&group, 0);
    assert_eq!(json["round"], 3);
    assert_eq!(json["toolResults"], serde_json::json!([]));
    assert_eq!(
        json["request"]["model"], "",
        "no request envelope → defaults"
    );
}

// Wave5 批次：cluster 任务目录 walk 的 continue 臂 + replay_verify dispatch
// 层完整载体提取（round/request_id/trace_id 的 Some 臂——直调 bypass
// dispatch 测不到）。

#[tokio::test]
async fn agt_w5_walk_continue_arms_and_replay_dispatch_carriers() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_ctx(&dir);
    let ws = dir.path();
    let h = LogsHandler;

    // cluster_task_list：junk 任务目录名（parse_cluster_dir_name 不认）→
    // walk continue，不计入 total
    agt_cluster_task(
        ws,
        "devA",
        "2026-08-28_07-00-00_t1",
        &[("00.request.md", b"x".to_vec())],
    );
    std::fs::create_dir_all(
        cluster_log_dir(ws.to_str().unwrap())
            .join("devA")
            .join("junk_task"),
    )
    .unwrap();
    let out = h
        .handle_cmd("cluster_task_list", Some(serde_json::json!({})), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 1, "junk dir must be skipped: {out}");

    // cluster_task_detail：cluster_logs 下的非目录项 → walk continue（不炸）
    std::fs::write(
        cluster_log_dir(ws.to_str().unwrap()).join("stray.txt"),
        b"not a device",
    )
    .unwrap();
    let err = h
        .handle_cmd(
            "cluster_task_detail",
            Some(serde_json::json!({ "task_id": "ghost" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("not found"), "err: {err}");

    // replay_verify dispatch 层：round + request_id + trace_id 齐备的 Some 臂
    // （台账记 round 1，显式 request_id 指向只有 round 2 的目录 → no_recording）
    agt_seed_store(ws);
    agt_write_ledger(ws, &[agt_projection_record(1, RAW_KEY)]);
    let decoy = agt_request_dir(ws, "2026-08-28_07-00-02_d2", 2, &agt_msgs());
    let out = h
        .handle_cmd(
            "replay_verify",
            Some(serde_json::json!({
                "session": STEM,
                "round": 1,
                "request_id": decoy.file_name().unwrap().to_str().unwrap(),
                "trace_id": "trace-1"
            })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["verdict"], "no_recording", "{out}");
}

// ---：BUG-20261223-053 审计链段枚举不可信 = Err（截断清单静默当「无段」
//      = 链视图/证据包缺段，诊断面把残链当全链）---

#[cfg(feature = "security")]
#[test]
fn agt_audit_segment_names_in_fault_is_err() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("audit_chain_seg_a.jsonl"), b"{}").unwrap();
    std::fs::write(dir.path().join("audit_chain_seg_b.jsonl"), b"{}").unwrap();
    std::fs::write(dir.path().join("other.log"), b"").unwrap();
    let entries = |fault: Option<usize>| -> Vec<std::io::Result<std::fs::DirEntry>> {
        let mut list: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.map_err(|err| std::io::Error::new(err.kind(), err.to_string())))
            .collect();
        list.sort_by_key(|e| e.as_ref().map(|d| d.file_name()).ok());
        if let Some(i) = fault {
            list.insert(
                i,
                Err(std::io::Error::other("injected mid-iteration fault")),
            );
        }
        list
    };
    // 健康对照：只命中 `_seg` 族，异名不进段集。
    let healthy = audit_segment_names_in(entries(None).into_iter(), "audit_chain")
        .expect("healthy enumeration");
    assert_eq!(healthy.len(), 2, "异名不命中：{healthy:?}");
    // 中途 Err：整体 Err，绝不静默当「无段」。
    let err = audit_segment_names_in(entries(Some(0)).into_iter(), "audit_chain")
        .expect_err("truncated listing must be Err");
    assert!(err.to_string().contains("清单不可信"), "{err}");
}

// ============================================================
// BUG-20261227-077：read_dir 条目/目录错误 loud 回归锁
// （注入形态沿 BUG-20261226-035/BUG-20261227-076 先例）
// ============================================================

#[test]
fn agt_subdirs_in_entry_error_is_loud() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("a")).unwrap();
    let mut list: Vec<std::io::Result<std::fs::DirEntry>> =
        std::fs::read_dir(dir.path()).unwrap().collect();
    list.insert(
        0,
        Err(std::io::Error::other("injected mid-iteration fault")),
    );
    let err = subdirs_in(list.into_iter(), dir.path()).expect_err("entry fault must be Err");
    assert!(err.contains("read dir entry"), "{err}");
    assert!(err.contains("injected"), "{err}");
}

#[test]
fn agt_list_subdirs_sorted_desc_notfound_empty_and_notdir_loud() {
    // NotFound = 合法空集（唯一容忍臂）。
    let missing = PathBuf::new().join("agt-no-such-parent-9x").join("child");
    let empty = list_subdirs_sorted_desc(&missing).unwrap();
    assert!(empty.is_empty());
    // 路径是文件（非 NotFound）→ loud，绝不伪装空表。
    let file_dir = tempfile::tempdir().unwrap();
    let fp = file_dir.path().join("plain-file");
    std::fs::write(&fp, b"x").unwrap();
    let err = list_subdirs_sorted_desc(&fp).expect_err("not-a-dir must be loud");
    assert!(err.contains("只有目录不存在才容忍为空"), "{err}");
}

#[test]
fn agt_list_subdirs_sorted_desc_happy_desc_and_filters_files() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("2026-01-01_x")).unwrap();
    std::fs::create_dir(dir.path().join("2026-01-02_y")).unwrap();
    std::fs::create_dir(dir.path().join("2026-01-03_z")).unwrap();
    std::fs::write(dir.path().join("loose.txt"), b"x").unwrap();
    let subs = list_subdirs_sorted_desc(dir.path()).unwrap();
    let names: Vec<String> = subs
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(names, vec!["2026-01-03_z", "2026-01-02_y", "2026-01-01_x"]);
}

#[test]
fn agt_files_in_entry_error_is_loud() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("00.AI.Request.raw.json"), b"{}").unwrap();
    let mut list: Vec<std::io::Result<std::fs::DirEntry>> =
        std::fs::read_dir(dir.path()).unwrap().collect();
    list.insert(
        0,
        Err(std::io::Error::other("injected mid-iteration fault")),
    );
    let err = files_in(list.into_iter(), dir.path()).expect_err("entry fault must be Err");
    assert!(err.contains("read dir entry"), "{err}");
    assert!(err.contains("injected"), "{err}");
}

#[test]
fn agt_sorted_files_notdir_is_loud() {
    // NotFound 已有 missing-dir 锚（agt_parse_cluster_dir_name_none_and_
    // sorted_files_missing_dir）；此处钉非 NotFound 臂 = loud。
    let file_dir = tempfile::tempdir().unwrap();
    let fp = file_dir.path().join("plain-file");
    std::fs::write(&fp, b"x").unwrap();
    let err = sorted_files(&fp).expect_err("not-a-dir must be loud");
    assert!(err.contains("只有目录不存在才容忍为空"), "{err}");
}

#[test]
fn agt_envelope_matches_round_dir_error_is_loud_not_false() {
    // 原形态：目录读失败被折叠成「轮不匹配」Ok(false) → replay_verify
    // 误报 no_recording。loud 化后同形态 = Err。
    let file_dir = tempfile::tempdir().unwrap();
    let fp = file_dir.path().join("plain-file");
    std::fs::write(&fp, b"x").unwrap();
    let res = envelope_matches_round(&fp, 1, &["user".to_string()], 1);
    let err = res.expect_err("dir read failure must be Err, not Ok(false)");
    assert!(err.contains("只有目录不存在才容忍为空"), "{err}");
}
