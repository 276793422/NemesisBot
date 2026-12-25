//! outbox 发件箱测试。
//!
//! goal 单测面：入队落盘/幂等、推送全链（fake transport）、dedup 免传、
//! 断点续传（have 跳块）、中途失败保 pending 重试、 worker 侧护栏 +
//! 重武装、启动清扫（pushing 重置 + cluster_logs 残留补入队）、 pull。

use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

// ---------------------------------------------------------------------------
// Fake transport：脚本化 begin/have/失败点，记录全部调用
// ---------------------------------------------------------------------------

struct FakeTransport {
    calls: std::sync::Mutex<Vec<(String, String, serde_json::Value)>>,
    begin_status: std::sync::Mutex<String>,
    have: std::sync::Mutex<Vec<usize>>,
    fail_chunk_seq: AtomicUsize,
    end_ok: AtomicBool,
}

impl FakeTransport {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: std::sync::Mutex::new(Vec::new()),
            begin_status: std::sync::Mutex::new("ok".into()),
            have: std::sync::Mutex::new(Vec::new()),
            fail_chunk_seq: AtomicUsize::new(usize::MAX),
            end_ok: AtomicBool::new(true),
        })
    }

    fn calls_of(&self, action: &str) -> Vec<serde_json::Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, a, _)| a == action)
            .map(|(_, _, p)| p.clone())
            .collect()
    }
}

#[async_trait::async_trait]
impl TransferTransport for FakeTransport {
    async fn call(
        &self,
        peer: &str,
        action: &str,
        payload: serde_json::Value,
        _timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        self.calls
            .lock()
            .unwrap()
            .push((peer.to_string(), action.to_string(), payload.clone()));
        match action {
            ACTION_TRANSFER_BEGIN => {
                let status = self.begin_status.lock().unwrap().clone();
                let have = self.have.lock().unwrap().clone();
                Ok(json!({ "status": status, "have": have }))
            }
            ACTION_TRANSFER_CHUNK => {
                let seq = payload.get("seq").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                if self.fail_chunk_seq.load(Ordering::SeqCst) == seq {
                    // 一次性失败（模拟「这次断了」，下轮重试不再失败）。
                    self.fail_chunk_seq.store(usize::MAX, Ordering::SeqCst);
                    return Err("模拟传输中断".into());
                }
                Ok(json!({ "status": "ok" }))
            }
            ACTION_TRANSFER_END => {
                if self.end_ok.load(Ordering::SeqCst) {
                    Ok(json!({ "status": "ok", "file_count": 1, "total_bytes": 1 }))
                } else {
                    Err("模拟 end 失败".into())
                }
            }
            ACTION_TRANSFER_OVERLIMIT => Ok(json!({ "status": "noted" })),
            _ => Ok(serde_json::Value::Null),
        }
    }
}

// ---------------------------------------------------------------------------
// 测试脚手架
// ---------------------------------------------------------------------------

/// 唯一临时 workspace（进程内序列 + pid，与其他套件不撞）。
fn temp_ws(name: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nemesis-cluster-outbox-{}-{name}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// 在 workspace 的 cluster_logs 里伪造一份 worker 执行记录（返回创建的
/// 记录目录）。目录名时间戳用当前时刻——F-NEW-3 年龄闸（24h）之后，
/// 硬编码历史日期会被启动清扫正确地判为超龄跳过（生产行为符合设计，
/// 夹具必须模拟「新近崩溃残留」才是被测对象）。
fn make_task_records(ws: &Path, device: &str, task_id: &str, content: &str) -> PathBuf {
    let dir = nemesis_path::resolve_cluster_logs_dir_in_workspace(ws)
        .join(device)
        .join(format!(
            "{}_{task_id}",
            chrono::Local::now().format("%Y-%m-%d_%H-%M-%S-%3f")
        ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("00.request.md"), content).unwrap();
    std::fs::write(dir.join("01.AI.Response.raw.json"), br#"{"x":1}"#).unwrap();
    dir
}

fn outbox_dir(ws: &Path) -> PathBuf {
    nemesis_path::cluster_dir_in_workspace(ws).join("outbox")
}

type LimitFn = Box<dyn Fn() -> u64 + Send + Sync>;

fn limit_from(arc: &Arc<AtomicU64>) -> LimitFn {
    let a = arc.clone();
    Box::new(move || a.load(Ordering::SeqCst))
}

fn make_outbox(ws: &Path, transport: Arc<FakeTransport>, limit: LimitFn) -> Arc<TransferOutbox> {
    Arc::new(TransferOutbox::new(ws, "node-w".into(), transport, limit))
}

// ---------------------------------------------------------------------------
// 入队
// ---------------------------------------------------------------------------

#[tokio::test]
async fn enqueue_copies_records_and_is_idempotent() {
    let ws = temp_ws("enqueue");
    let src = make_task_records(&ws, "node-m", "task-1", "# 内容 hello");
    let ob = make_outbox(
        &ws,
        FakeTransport::new(),
        limit_from(&Arc::new(AtomicU64::new(0))),
    );

    ob.enqueue("task-1", "node-m").unwrap();
    // 幂等：重复入队 no-op。
    ob.enqueue("task-1", "node-m").unwrap();

    let dir = outbox_dir(&ws).join("task-1");
    let entry: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(entry.state, "pending");
    assert_eq!(entry.source_node, "node-m");
    assert_eq!(entry.total_bytes, 21); // "# 内容 hello"(14) + `{"x":1}`(7)
    // payload 复制在场。
    assert!(dir.join("payload").join("00.request.md").exists());
    assert!(dir.join("payload").join("01.AI.Response.raw.json").exists());
    // 源记录未被移动/删除（目录名时间戳是运行期生成的，用夹具返回路径）。
    assert!(src.join("00.request.md").exists());
    // 未知任务诚实失败。
    assert!(ob.enqueue("no-such-task", "node-m").is_err());
}

/// 并发入队互斥回归钉——四路触发源（终态钩子 / master
/// 兜底 pull RPC / 启动清扫 / 周期残留清扫线程）可对同一 task_id 并发
/// enqueue，无锁时后到者的 remove_dir_all 会删掉先到者复制到一半的载荷，
/// 「entry.json 在场 = 载荷完整」不变量被破坏（半套载荷推送 master
/// content_hash 校验永不过 → 卡死信且重放无效）。多线程同时 enqueue 后
/// 断言：条目在场且 payload 与源逐字节一致（互斥在任何线程调度下确定绿；
/// 删锁后此测试高概率红）。
#[test]
fn concurrent_enqueue_keeps_payload_intact() {
    let ws = temp_ws("concurrent-enqueue");
    make_task_records(&ws, "node-m", "task-conc", "concurrent payload");
    let ob = make_outbox(
        &ws,
        FakeTransport::new(),
        limit_from(&Arc::new(AtomicU64::new(0))),
    );
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let ob = ob.clone();
            std::thread::spawn(move || ob.enqueue("task-conc", "node-m"))
        })
        .collect();
    let mut ok = 0;
    for h in handles {
        if h.join().expect("入队线程不得 panic").is_ok() {
            ok += 1;
        }
    }
    assert!(ok >= 1, "并发入队至少一路成功（幂等 no-op / Err 均合法）");
    // 不变量：entry.json 在场 → payload 与源完全一致。
    let dir = outbox_dir(&ws).join("task-conc");
    assert!(dir.join("entry.json").exists(), "条目在场");
    let payload = collect_dir_files(&dir.join("payload")).expect("载荷可完整收集");
    let names: Vec<&str> = payload.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(names, vec!["00.request.md", "01.AI.Response.raw.json"]);
    assert_eq!(
        std::fs::read_to_string(dir.join("payload").join("00.request.md")).unwrap(),
        "concurrent payload"
    );
    let _ = std::fs::remove_dir_all(&ws);
}

#[tokio::test]
async fn push_delivers_and_deletes_local() {
    let ws = temp_ws("push");
    make_task_records(&ws, "node-m", "task-1", "payload-body");
    let ft = FakeTransport::new();
    let ob = make_outbox(&ws, ft.clone(), limit_from(&Arc::new(AtomicU64::new(0))));
    ob.enqueue("task-1", "node-m").unwrap();

    ob.process_once().await;

    // 本地条目已删（master ACK 后双删）。
    assert!(!outbox_dir(&ws).join("task-1").exists());
    // 调用序列：begin 1 次（无 have 跳块）+ chunk 2 次（两文件各一块）+ end 1 次。
    assert_eq!(ft.calls_of(ACTION_TRANSFER_BEGIN).len(), 1);
    assert_eq!(ft.calls_of(ACTION_TRANSFER_CHUNK).len(), 2);
    assert_eq!(ft.calls_of(ACTION_TRANSFER_END).len(), 1);
    // begin 载荷字段 sanity。
    let begin = &ft.calls_of(ACTION_TRANSFER_BEGIN)[0];
    assert_eq!(begin["task_id"], "task-1");
    assert_eq!(begin["source_node"], "node-w");
    // 目标节点 = source_node。
    let calls = ft.calls.lock().unwrap();
    assert!(calls.iter().all(|(peer, _, _)| peer == "node-m"));
}

#[tokio::test]
async fn dedup_reply_deletes_local_without_chunks() {
    let ws = temp_ws("dedup");
    make_task_records(&ws, "node-m", "task-1", "same-content");
    let ft = FakeTransport::new();
    *ft.begin_status.lock().unwrap() = "dedup".into();
    let ob = make_outbox(&ws, ft.clone(), limit_from(&Arc::new(AtomicU64::new(0))));
    ob.enqueue("task-1", "node-m").unwrap();

    ob.process_once().await;

    assert!(!outbox_dir(&ws).join("task-1").exists(), "dedup 后删本地");
    assert_eq!(ft.calls_of(ACTION_TRANSFER_BEGIN).len(), 1);
    assert!(
        ft.calls_of(ACTION_TRANSFER_CHUNK).is_empty(),
        "dedup 必须免传块"
    );
    assert!(ft.calls_of(ACTION_TRANSFER_END).is_empty());
}

#[tokio::test]
async fn resume_skips_have_chunks_and_completes() {
    let ws = temp_ws("resume");
    make_task_records(&ws, "node-m", "task-1", "body");
    let ft = FakeTransport::new();
    *ft.have.lock().unwrap() = vec![0, 1]; // master 已收 2 块
    let ob = make_outbox(&ws, ft.clone(), limit_from(&Arc::new(AtomicU64::new(0))));
    ob.enqueue("task-1", "node-m").unwrap();

    ob.process_once().await;

    assert!(!outbox_dir(&ws).join("task-1").exists());
    let chunks = ft.calls_of(ACTION_TRANSFER_CHUNK);
    assert_eq!(chunks.len(), 0, "全部块都已被 master 收到 → 免传");
    assert_eq!(ft.calls_of(ACTION_TRANSFER_END).len(), 1);
}

#[tokio::test]
async fn mid_push_failure_keeps_pending_and_retries() {
    let ws = temp_ws("fail");
    make_task_records(&ws, "node-m", "task-1", "x".repeat(100).as_str());
    let ft = FakeTransport::new();
    ft.fail_chunk_seq.store(1, Ordering::SeqCst); // 第 1 块失败（一次）
    let ob = make_outbox(&ws, ft.clone(), limit_from(&Arc::new(AtomicU64::new(0))));
    ob.enqueue("task-1", "node-m").unwrap();

    ob.process_once().await;

    // 条目还在，状态回 pending，attempts+1。
    let dir = outbox_dir(&ws).join("task-1");
    assert!(dir.exists(), "失败必须保留条目重试");
    let entry: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(entry.state, "pending");
    assert_eq!(entry.attempts, 1);
    assert!(entry.last_error.as_deref().unwrap().contains("中断"));

    // 退避窗口已设（15s 起步）→ 下一 tick 跳过，不再发 begin。
    assert!(entry.next_retry_at.is_some(), "失败必须设置退避窗口（CD6）");
    ob.process_once().await;
    assert!(outbox_dir(&ws).join("task-1").exists(), "退避窗口内不重试");
    assert_eq!(
        ft.calls_of(ACTION_TRANSFER_BEGIN).len(),
        1,
        "退避窗口内不得再发 begin"
    );

    // 模拟退避窗口过期 → 重试成功。
    let dir = outbox_dir(&ws).join("task-1");
    let mut entry: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir.join("entry.json")).unwrap()).unwrap();
    entry.next_retry_at = Some((chrono::Local::now() - chrono::Duration::seconds(1)).to_rfc3339());
    std::fs::write(
        dir.join("entry.json"),
        serde_json::to_string(&entry).unwrap(),
    )
    .unwrap();
    ob.process_once().await;
    assert!(!outbox_dir(&ws).join("task-1").exists());
    // 确定性 transfer_id：两轮 begin 的 transfer_id 一致（同内容同块大小）。
    let begins = ft.calls_of(ACTION_TRANSFER_BEGIN);
    assert_eq!(begins.len(), 2);
    assert_eq!(begins[0]["transfer_id"], begins[1]["transfer_id"]);
}

// ---------------------------------------------------------------------------
// （⑪）：退避封顶 + 死信 + 健康联动 + 重放口
// ---------------------------------------------------------------------------

#[test]
fn push_backoff_sequence_caps_at_ten_minutes() {
    // 15s 起步指数爬升 → 600s（10 分钟）封顶。
    let expect = [15u64, 30, 60, 120, 240, 480, 600];
    for (i, want) in expect.iter().enumerate() {
        assert_eq!(push_backoff_secs(i as u32 + 1), *want, "attempts={}", i + 1);
    }
    assert_eq!(push_backoff_secs(20), 600, "封顶后不再增长");
    assert_eq!(push_backoff_secs(0), 15, "0 次按首次处理");
}

#[tokio::test]
async fn dead_letter_age_gate_parks_entry() {
    let ws = temp_ws("dead-age");
    let dir = outbox_dir(&ws).join("task-old");
    std::fs::create_dir_all(&dir).unwrap();
    let entry = OutboxEntry {
        task_id: "task-old".into(),
        source_node: "node-m".into(),
        state: "pending".into(),
        created_at: (chrono::Local::now() - chrono::Duration::days(8)).to_rfc3339(),
        attempts: 0,
        total_bytes: 0,
        last_error: None,
        next_retry_at: None,
    };
    std::fs::write(
        dir.join("entry.json"),
        serde_json::to_string(&entry).unwrap(),
    )
    .unwrap();

    let ft = FakeTransport::new();
    let ob = make_outbox(&ws, ft.clone(), limit_from(&Arc::new(AtomicU64::new(0))));
    ob.process_once().await;

    // age 过 7 天闸 → 转 dead 停车，不推送。
    let entry: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(entry.state, "dead");
    assert!(ft.calls_of(ACTION_TRANSFER_BEGIN).is_empty(), "死信不推送");
    // 死信不再被推送循环拾取。
    ob.process_once().await;
    let entry: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(entry.state, "dead");
}

#[tokio::test]
async fn dead_letter_attempts_gate_parks_entry() {
    let ws = temp_ws("dead-attempts");
    let dir = outbox_dir(&ws).join("task-1000");
    std::fs::create_dir_all(&dir).unwrap();
    let entry = OutboxEntry {
        task_id: "task-1000".into(),
        source_node: "node-m".into(),
        state: "pending".into(),
        created_at: chrono::Local::now().to_rfc3339(),
        attempts: 1000,
        total_bytes: 0,
        last_error: Some("historical".into()),
        next_retry_at: None,
    };
    std::fs::write(
        dir.join("entry.json"),
        serde_json::to_string(&entry).unwrap(),
    )
    .unwrap();

    let ft = FakeTransport::new();
    let ob = make_outbox(&ws, ft, limit_from(&Arc::new(AtomicU64::new(0))));
    ob.process_once().await;

    // attempts 过 1000 闸（先到先死）→ dead。
    let entry: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(entry.state, "dead");
}

#[tokio::test]
async fn online_check_offline_skips_without_counting() {
    let ws = temp_ws("offline-skip");
    make_task_records(&ws, "node-m", "task-1", "payload");
    let ft = FakeTransport::new();
    let ob = make_outbox(&ws, ft.clone(), limit_from(&Arc::new(AtomicU64::new(0))));
    ob.enqueue("task-1", "node-m").unwrap();
    // 对端判离线。
    ob.set_online_check(Box::new(|_peer| false));

    ob.process_once().await;

    // 安静跳过：不推送、不计数、不设退避窗口。
    assert!(ft.calls_of(ACTION_TRANSFER_BEGIN).is_empty());
    let dir = outbox_dir(&ws).join("task-1");
    let entry: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(entry.state, "pending");
    assert_eq!(entry.attempts, 0, "健康联动跳过不得计数");
    assert!(entry.next_retry_at.is_none(), "健康联动跳过不得推进退避");

    // 回 Online → 下一轮直接送达。
    ob.set_online_check(Box::new(|_peer| true));
    ob.process_once().await;
    assert!(!dir.exists(), "Online 恢复后应正常推送");
}

#[tokio::test]
async fn replay_dead_letter_resets_and_repushes() {
    let ws = temp_ws("replay");
    let dir = outbox_dir(&ws).join("task-dead");
    std::fs::create_dir_all(dir.join("payload")).unwrap();
    std::fs::write(dir.join("payload").join("00.request.md"), "retry-me").unwrap();
    let entry = OutboxEntry {
        task_id: "task-dead".into(),
        source_node: "node-m".into(),
        state: "dead".into(),
        created_at: (chrono::Local::now() - chrono::Duration::days(8)).to_rfc3339(),
        attempts: 1001,
        total_bytes: 8,
        last_error: Some("dead letter".into()),
        next_retry_at: None,
    };
    std::fs::write(
        dir.join("entry.json"),
        serde_json::to_string(&entry).unwrap(),
    )
    .unwrap();

    // 列举可见（Dashboard 死信面）。
    let dead = list_dead_letter_entries(&outbox_dir(&ws));
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].task_id, "task-dead");

    // 手动重放：dead → pending，attempts/退避/错误清零。
    let replayed = replay_dead_letter_entry(&outbox_dir(&ws), "task-dead").unwrap();
    assert_eq!(replayed.state, "pending");
    assert_eq!(replayed.attempts, 0);
    assert!(replayed.next_retry_at.is_none());
    assert!(replayed.last_error.is_none());

    // 推送循环下个 tick 正常送达（零丢失闭环照常）。
    let ft = FakeTransport::new();
    let ob = make_outbox(&ws, ft.clone(), limit_from(&Arc::new(AtomicU64::new(0))));
    ob.process_once().await;
    assert!(!dir.exists(), "重放后应正常推送并双删");
    assert_eq!(ft.calls_of(ACTION_TRANSFER_BEGIN).len(), 1);

    // 非 dead 态重放诚实报错。
    make_task_records(&ws, "node-m", "task-live", "x");
    let ob2 = make_outbox(
        &ws,
        FakeTransport::new(),
        limit_from(&Arc::new(AtomicU64::new(0))),
    );
    ob2.enqueue("task-live", "node-m").unwrap();
    assert!(replay_dead_letter_entry(&outbox_dir(&ws), "task-live").is_err());
}

// BUG-20261117-064 回归：created_at 混存不同本地 offset 形态时按真实时刻
// 排序，不被字典序误导。
#[test]
fn dead_letter_listing_orders_by_instant_not_string() {
    // task-a = "09:00+09:00" = 00:00Z（真实较早）；task-b = "08:30+08:00"
    // = 00:30Z（真实较晚）。裸字典序 "08:30+08:00" < "09:00+09:00" 会把
    // task-b 排前；解析后比较正确排 task-a 在前。
    let ws = temp_ws("dead_order");
    for (tid, created) in [
        ("task-b", "2026-11-17T08:30:00+08:00"),
        ("task-a", "2026-11-17T09:00:00+09:00"),
    ] {
        let dir = outbox_dir(&ws).join(tid);
        std::fs::create_dir_all(dir.join("payload")).unwrap();
        std::fs::write(dir.join("payload").join("00.request.md"), "x").unwrap();
        let entry = OutboxEntry {
            task_id: tid.into(),
            source_node: "node-m".into(),
            state: "dead".into(),
            created_at: created.into(),
            attempts: 5,
            total_bytes: 1,
            last_error: Some("dead".into()),
            next_retry_at: None,
        };
        std::fs::write(
            dir.join("entry.json"),
            serde_json::to_string(&entry).unwrap(),
        )
        .unwrap();
    }

    let dead = list_dead_letter_entries(&outbox_dir(&ws));
    assert_eq!(dead.len(), 2);
    assert_eq!(
        dead[0].task_id, "task-a",
        "00:00Z 应排在 00:30Z 前（裸字面序会错排 task-b 在前）"
    );
    assert_eq!(dead[1].task_id, "task-b");
}

/// created_at_order 四臂语义（BUG-20261117-064）。
#[test]
fn created_at_order_parses_and_falls_back() {
    use std::cmp::Ordering;
    // 跨 offset 按时刻比较（裸字面序恰好相反）。
    assert_eq!(
        created_at_order("2026-11-17T09:00:00+09:00", "2026-11-17T08:30:00+08:00"),
        Ordering::Less
    );
    assert_eq!(
        created_at_order("2026-11-17T08:30:00+08:00", "2026-11-17T09:00:00+09:00"),
        Ordering::Greater
    );
    // 解析失败排最后；双失败保持等序（stable 保原序）。
    assert_eq!(
        created_at_order("2026-11-17T09:00:00+09:00", "not-a-timestamp"),
        Ordering::Less
    );
    assert_eq!(
        created_at_order("not-a-timestamp", "2026-11-17T09:00:00+09:00"),
        Ordering::Greater
    );
    assert_eq!(created_at_order("garbage-a", "garbage-b"), Ordering::Equal);
}

// ---------------------------------------------------------------------------
// worker 侧护栏
// ---------------------------------------------------------------------------

#[tokio::test]
async fn overlimit_marks_entry_and_notifies_master_then_rearms() {
    let ws = temp_ws("overlimit");
    make_task_records(&ws, "node-m", "task-1", "0".repeat(1000).as_str());
    let ft = FakeTransport::new();
    let limit = Arc::new(AtomicU64::new(100)); // 护栏 100 < 载荷 1000
    let ob = make_outbox(&ws, ft.clone(), limit_from(&limit));
    ob.enqueue("task-1", "node-m").unwrap();

    ob.process_once().await;

    // 本地 over_limit 标记（不删不传）。
    let dir = outbox_dir(&ws).join("task-1");
    let entry: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(entry.state, "over_limit");
    assert!(
        ft.calls_of(ACTION_TRANSFER_BEGIN).is_empty(),
        "超限不得发 begin"
    );
    // 通知 master 出卡。
    let ols = ft.calls_of(ACTION_TRANSFER_OVERLIMIT);
    assert_eq!(ols.len(), 1);
    assert_eq!(ols[0]["task_id"], "task-1");
    assert_eq!(ols[0]["limit"], 100);
    assert_eq!(ols[0]["total_bytes"], 1007); // "0"*1000 + `{"x":1}`(7)

    // 护栏调大（热生效）→ 启动清扫重新武装 → 推送成功。
    limit.store(0, Ordering::SeqCst); // 0 = 不限
    ob.sweep_startup();
    let entry: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(entry.state, "pending", "护栏调大后必须重新武装");
    ob.process_once().await;
    assert!(!outbox_dir(&ws).join("task-1").exists());
}

// ---------------------------------------------------------------------------
// 启动清扫（崩溃兜底）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sweep_startup_rearms_pushing_and_backfills_cluster_logs() {
    let ws = temp_ws("sweep");
    // 残留 1：cluster_logs 有记录但无发件箱条目（终态钩子没来得及跑）。
    make_task_records(&ws, "node-m", "task-a", "aaa");
    // 残留 2：已有条目但卡在 pushing（推送中途崩溃）。
    make_task_records(&ws, "node-m", "task-b", "bbb");
    let ft = FakeTransport::new();
    let ob = make_outbox(&ws, ft.clone(), limit_from(&Arc::new(AtomicU64::new(0))));
    ob.enqueue("task-b", "node-m").unwrap();
    let dir_b = outbox_dir(&ws).join("task-b");
    let mut e: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir_b.join("entry.json")).unwrap()).unwrap();
    e.state = "pushing".into();
    ob.sweep_startup(); // 内部会写回 pending——先手动破坏，再 sweep
    // sweep 已跑过一次（可能已推送 task-b）；重置后验证状态闭环。
    // 重新构造 pushing 态验证重置逻辑：
    let dir_b = outbox_dir(&ws).join("task-b");
    if dir_b.exists() {
        let mut e2: OutboxEntry =
            serde_json::from_str(&std::fs::read_to_string(dir_b.join("entry.json")).unwrap())
                .unwrap();
        e2.state = "pushing".into();
        std::fs::write(
            dir_b.join("entry.json"),
            serde_json::to_string(&e2).unwrap(),
        )
        .unwrap();
        let ob2 = make_outbox(&ws, ft.clone(), limit_from(&Arc::new(AtomicU64::new(0))));
        ob2.sweep_startup();
        let e3: OutboxEntry =
            serde_json::from_str(&std::fs::read_to_string(dir_b.join("entry.json")).unwrap())
                .unwrap();
        assert_eq!(e3.state, "pending", "pushing 必须被启动清扫重置");
    }

    // task-a 残留被补入队（可推送）。
    let dir_a = outbox_dir(&ws).join("task-a");
    assert!(
        dir_a.join("entry.json").exists(),
        "cluster_logs 残留必须被补入队"
    );
    let ea: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir_a.join("entry.json")).unwrap()).unwrap();
    assert_eq!(ea.source_node, "node-m");
    assert_eq!(ea.state, "pending");

    // 清扫后一轮推送：全部送达清空。
    ob.process_once().await;
    assert!(!dir_a.exists());
}

#[tokio::test]
async fn sweep_skips_unknown_device_dir() {
    let ws = temp_ws("unknown");
    make_task_records(&ws, "_unknown", "task-x", "orphan");
    let ft = FakeTransport::new();
    let ob = make_outbox(&ws, ft.clone(), limit_from(&Arc::new(AtomicU64::new(0))));
    ob.sweep_startup();
    assert!(
        !outbox_dir(&ws).join("task-x").exists(),
        "无主记录（source 未知）不可寻址，不得入队（否则永久重试失败）"
    );
}

// ---------------------------------------------------------------------------
// 兜底拉取
// ---------------------------------------------------------------------------

#[test]
fn request_pull_queues_when_records_exist() {
    let ws = temp_ws("pull");
    make_task_records(&ws, "node-m", "task-9", "rescue-me");
    let ob = make_outbox(
        &ws,
        FakeTransport::new(),
        limit_from(&Arc::new(AtomicU64::new(0))),
    );
    assert_eq!(ob.request_pull("task-9"), "queued");
    assert!(
        outbox_dir(&ws).join("task-9").join("entry.json").exists(),
        "pull 命中必须入队"
    );
    // 重复 pull 幂等（已有条目 → 仍 queued）。
    assert_eq!(ob.request_pull("task-9"), "queued");
    // 未命中诚实 no_archive。
    assert_eq!(ob.request_pull("no-such"), "no_archive");
    assert_eq!(ob.request_pull(""), "no_archive");
}

/// （T-MRG-1 吞变更集）：档案管线装配未完（基线 sidecar
/// 与 `.assembling-*` 标记都在场）时 request_pull 不得把无变更集的执行
/// 记录抢先入队——幂等闸会吞掉随后带变更集的正常入队，master 空集宽容
/// 把改动静默合并为「无变更」。诚实答 assembling 观望；装配完成（标记
/// 清除、exec 清扫）后恢复 queued。
#[test]
fn request_pull_defers_while_assembling() {
    let ws = temp_ws("pull_assembling");
    make_task_records(&ws, "node-m", "task-a", "rescue-me");
    // 档案管线装配中：exec 目录 + 基线 sidecar + 装配标记（exec 树外）。
    let exec = crate::exec_workspace::exec_dir_for(&ws, "task-a");
    std::fs::create_dir_all(&exec).unwrap();
    std::fs::write(
        exec.join(crate::exec_workspace::BASELINE_SIDECAR_NAME),
        b"{}",
    )
    .unwrap();
    let marker = crate::exec_workspace::assembling_marker_path(
        &crate::exec_workspace::exec_root_in_workspace(&ws),
        "task-a",
    );
    std::fs::write(&marker, b"").unwrap();
    let ob = make_outbox(
        &ws,
        FakeTransport::new(),
        limit_from(&Arc::new(AtomicU64::new(0))),
    );
    assert_eq!(ob.request_pull("task-a"), "assembling");
    assert!(
        !outbox_dir(&ws).join("task-a").join("entry.json").exists(),
        "装配中不得抢先入队"
    );
    // 装配完成（标记清除、exec 清扫）→ 恢复 queued 正常入队。
    std::fs::remove_file(&marker).unwrap();
    std::fs::remove_dir_all(&exec).unwrap();
    assert_eq!(ob.request_pull("task-a"), "queued");
    assert!(outbox_dir(&ws).join("task-a").join("entry.json").exists());
}

/// 在 cluster_logs 里以**指定目录名**伪造执行记录（make_task_records 的
/// 受控变体：跨设备多轮测试需要钉死各轮时间戳的先后）。
fn make_task_records_with_dir_name(ws: &Path, device: &str, dir_name: &str, content: &str) {
    let dir = nemesis_path::resolve_cluster_logs_dir_in_workspace(ws)
        .join(device)
        .join(dir_name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("00.request.md"), content).unwrap();
    std::fs::write(dir.join("01.AI.Response.raw.json"), br#"{"x":1}"#).unwrap();
}

/// （BUG-20261121-061）同任务多轮跨设备并存（重派 / 中继链）：request_pull
/// 必须推**字典序最新轮**（ts 前缀定宽 = 时间序），而非 read_dir 平台序
/// 首匹配——首匹配在 NTFS（设备名字典序）上恒选 device-a 的旧轮；旧轮入队
/// 后条目幂等 + master 对已归档任务停拉，device-b 的新轮永久不可达（粘滞）。
/// 摘除跨设备取新（改回首匹配）此测试在 NTFS 上必红（旧轮内容断言失败）。
#[test]
fn request_pull_picks_newest_round_across_devices() {
    let ws = temp_ws("pull_xdev");
    // 旧轮在字典序靠前的设备、新轮在靠后的设备（NTFS 首匹配 = 旧轮）。
    make_task_records_with_dir_name(
        &ws,
        "node-a",
        "2026-01-01_00-00-00-001_task-x61",
        "stale-round",
    );
    make_task_records_with_dir_name(
        &ws,
        "node-b",
        "2026-01-02_00-00-00-002_task-x61",
        "fresh-round",
    );
    let ob = make_outbox(
        &ws,
        FakeTransport::new(),
        limit_from(&Arc::new(AtomicU64::new(0))),
    );
    assert_eq!(ob.request_pull("task-x61"), "queued");
    let dir = outbox_dir(&ws).join("task-x61");
    assert!(dir.join("entry.json").exists(), "pull 命中必须入队");
    let entry: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(entry.source_node, "node-b", "必须取新轮所在设备");
    assert_eq!(
        std::fs::read_to_string(dir.join("payload").join("00.request.md")).unwrap(),
        "fresh-round",
        "必须推字典序最新轮（粘滞链：推旧轮后新轮永久不可达）"
    );
}

/// （BUG-20261121-061 同族）启动清扫 ③ 残留补入队：同任务多轮跨设备并存
/// 时按 task_id 分组取**最新轮**入队，而非 read_dir 首匹配设备——entry.json
/// 幂等闸会把首匹配错选固化。时间戳用 now 相对值（F-NEW-3 年龄闸 24h，
/// 硬编码历史日期会被正确判超龄跳过）；两轮都在窗内，新旧由秒差决定。
#[test]
fn sweep_startup_backfills_newest_round_across_devices() {
    let ws = temp_ws("sweep_xdev");
    let ts = |secs_ago: i64| {
        (chrono::Local::now() - chrono::Duration::seconds(secs_ago))
            .format("%Y-%m-%d_%H-%M-%S-%3f")
            .to_string()
    };
    make_task_records_with_dir_name(
        &ws,
        "node-a",
        &format!("{}_task-s61", ts(30)),
        "stale-round",
    );
    make_task_records_with_dir_name(&ws, "node-b", &format!("{}_task-s61", ts(5)), "fresh-round");
    let ob = make_outbox(
        &ws,
        FakeTransport::new(),
        limit_from(&Arc::new(AtomicU64::new(0))),
    );
    ob.sweep_startup();
    let dir = outbox_dir(&ws).join("task-s61");
    assert!(dir.join("entry.json").exists(), "窗内残留必须补入队");
    let entry: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(entry.source_node, "node-b", "必须取新轮所在设备");
    assert_eq!(
        std::fs::read_to_string(dir.join("payload").join("00.request.md")).unwrap(),
        "fresh-round",
        "补入队必须取字典序最新轮（entry.json 幂等闸会固化首匹配错选）"
    );
}

// ---------------------------------------------------------------------------
// /：通用推送 push_transfer_dir（基线推送与 outbox 共用真相源）
// ---------------------------------------------------------------------------

/// 在目录里落两个文件（push_transfer_dir 输入）。
fn make_payload_dir(name: &str) -> PathBuf {
    let dir = temp_ws(name);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("00.md"), "record-body").unwrap();
    std::fs::write(dir.join("sub").join("blob.bin"), vec![1u8; 300]).unwrap();
    dir
}

#[tokio::test]
async fn push_transfer_dir_delivers_full_sequence() {
    let dir = make_payload_dir("ptd");
    let ft = FakeTransport::new();
    let out = push_transfer_dir(
        ft.as_ref(),
        "node-b",
        "task-p",
        crate::transfer::TRANSFER_KIND_PROJECT_BASELINE,
        "node-a",
        &dir,
        0,
    )
    .await
    .unwrap();
    assert_eq!(out, PushDirOutcome::Delivered);
    assert_eq!(ft.calls_of(ACTION_TRANSFER_BEGIN).len(), 1);
    assert_eq!(ft.calls_of(ACTION_TRANSFER_CHUNK).len(), 2);
    assert_eq!(ft.calls_of(ACTION_TRANSFER_END).len(), 1);
    let begin = &ft.calls_of(ACTION_TRANSFER_BEGIN)[0];
    assert_eq!(begin["task_id"], "task-p");
    assert_eq!(
        begin["kind"],
        crate::transfer::TRANSFER_KIND_PROJECT_BASELINE
    );
    assert_eq!(begin["source_node"], "node-a");
    let calls = ft.calls.lock().unwrap();
    assert!(calls.iter().all(|(peer, _, _)| peer == "node-b"));
}

#[tokio::test]
async fn push_transfer_dir_overlimit_local_guard_without_begin() {
    let dir = make_payload_dir("ptd-ol");
    let ft = FakeTransport::new();
    let out = push_transfer_dir(ft.as_ref(), "node-b", "task-p", "kind", "node-a", &dir, 10)
        .await
        .unwrap();
    match out {
        PushDirOutcome::Overlimit { total_bytes, limit } => {
            assert!(total_bytes > 10);
            assert_eq!(limit, 10);
        }
        other => panic!("必须本地护栏拦截，实得 {other:?}"),
    }
    assert!(
        ft.calls_of(ACTION_TRANSFER_BEGIN).is_empty(),
        "超限不得发 begin"
    );
}

#[tokio::test]
async fn push_transfer_dir_nothing_to_send_and_dedup() {
    let empty = temp_ws("ptd-empty");
    let ft = FakeTransport::new();
    let out = push_transfer_dir(ft.as_ref(), "b", "t", "kind", "a", &empty, 0)
        .await
        .unwrap();
    assert_eq!(out, PushDirOutcome::NothingToSend);

    let dir = make_payload_dir("ptd-dedup");
    *ft.begin_status.lock().unwrap() = "dedup".into();
    let out = push_transfer_dir(ft.as_ref(), "b", "t", "kind", "a", &dir, 0)
        .await
        .unwrap();
    assert_eq!(out, PushDirOutcome::Delivered, "dedup = 已有同档，视为送达");
    assert!(
        ft.calls_of(ACTION_TRANSFER_CHUNK).is_empty(),
        "dedup 免传块"
    );
    assert!(ft.calls_of(ACTION_TRANSFER_END).is_empty());
}

// ---------------------------------------------------------------------------
// /：变更集搭车入队
// ---------------------------------------------------------------------------

/// 组装一份合法变更集目录（write_changeset 正路）。
fn make_changeset_dir(name: &str, base_commit: &str) -> PathBuf {
    let dir = temp_ws(name);
    let content = b"worker edited common header\n".to_vec();
    let manifest = changeset::ChangesetManifest {
        version: changeset::CHANGESET_VERSION,
        base_commit: base_commit.into(),
        upserts: vec![changeset::ChangesetUpsert {
            path: "src/common.h".into(),
            sha256: crate::transfer::sha256_hex(&content),
            size: content.len() as u64,
            executable: false,
        }],
        deletions: vec![],
        skipped: Vec::new(),
    };
    let contents = vec![changeset::ChangesetContent {
        path: "src/common.h".into(),
        content,
        executable: false,
    }];
    changeset::write_changeset(&dir, &manifest, &contents).unwrap();
    dir
}

#[tokio::test]
async fn enqueue_with_changeset_rides_payload_and_pushes() {
    let ws = temp_ws("cs-enqueue");
    make_task_records(&ws, "node-m", "task-1", "# 记录");
    let cs = make_changeset_dir("cs-src", "deadbeef");
    let ft = FakeTransport::new();
    let ob = make_outbox(&ws, ft.clone(), limit_from(&Arc::new(AtomicU64::new(0))));

    ob.enqueue_with_changeset("task-1", "node-m", Some(&cs))
        .unwrap();

    // 载荷内变更集在位，且 read_changeset 能从 payload 根读回（同形布局）。
    let payload = outbox_dir(&ws).join("task-1").join("payload");
    let (manifest, contents) = changeset::read_changeset(&payload).unwrap().unwrap();
    assert_eq!(manifest.base_commit, "deadbeef");
    assert_eq!(contents[0].path, "src/common.h");

    ob.process_once().await;

    // 同一次传输：begin manifest 含变更集文件（原子落地，无第二趟传输）。
    assert_eq!(ft.calls_of(ACTION_TRANSFER_BEGIN).len(), 1);
    let begin = &ft.calls_of(ACTION_TRANSFER_BEGIN)[0];
    let files = begin["files"].as_array().unwrap();
    assert!(
        files
            .iter()
            .any(|f| f["path"] == "changeset/changeset.json"),
        "变更集清单必须随载荷上传: {files:?}"
    );
    assert!(
        files
            .iter()
            .any(|f| f["path"] == "changeset/files/src/common.h"),
        "变更集文件必须随载荷上传: {files:?}"
    );
    assert!(!outbox_dir(&ws).join("task-1").exists(), "送达后双删");
}

#[tokio::test]
async fn enqueue_with_changeset_missing_manifest_is_honest_error() {
    let ws = temp_ws("cs-missing");
    make_task_records(&ws, "node-m", "task-1", "# 记录");
    let cs = temp_ws("cs-empty"); // 目录在、清单不在
    let ft = FakeTransport::new();
    let ob = make_outbox(&ws, ft.clone(), limit_from(&Arc::new(AtomicU64::new(0))));

    let err = ob
        .enqueue_with_changeset("task-1", "node-m", Some(&cs))
        .unwrap_err();
    assert!(err.contains("变更集清单缺失"), "{err}");
    // 半套变更集不得造成条目落盘（防推送半套数据）。
    assert!(!outbox_dir(&ws).join("task-1").join("entry.json").exists());
    assert!(ft.calls_of(ACTION_TRANSFER_BEGIN).is_empty());
}

#[test]
fn task_dir_name_derivation_matches_logger_format() {
    // cluster_request_logger_observer 实际格式：%Y-%m-%d_%H-%M-%S-%3f_{task}
    let name = "2026-09-14_10-30-00-123_ab12cd34";
    assert_eq!(derive_task_id_from_dir(name).as_deref(), Some("ab12cd34"));
    assert!(task_dir_matches(name, "ab12cd34"));
    assert!(!task_dir_matches(name, "other"));
    // 非 ts 前缀形态 → None（宁缺毋错键）。
    assert!(derive_task_id_from_dir("short").is_none());
    assert!(derive_task_id_from_dir("2026-09-14_10-30-00-123").is_none());
}

// F-NEW-3 年龄闸（四轮审计）：目录名 ts 前缀距今超龄判定。
#[test]
fn residual_age_gate_classifies_dir_names() {
    let now = chrono::Local::now();
    // 年轻目录（2h 前）→ 不超龄（崩溃窗口兜底语义：照常补入队）。
    let young = (now - chrono::Duration::hours(2)).format("%Y-%m-%d_%H-%M-%S-%3f");
    assert!(!residual_dir_older_than(
        &format!("{young}_task-a"),
        now,
        24 * 3600
    ));
    // 老目录（25h 前）→ 超龄（历史不自动重推）。
    let old = (now - chrono::Duration::hours(25)).format("%Y-%m-%d_%H-%M-%S-%3f");
    assert!(residual_dir_older_than(
        &format!("{old}_task-b"),
        now,
        24 * 3600
    ));
    // 畸形/外来目录名 → 一律视为超龄跳过（宁缺毋错键）。
    assert!(residual_dir_older_than("short", now, 24 * 3600));
    assert!(residual_dir_older_than(
        "not-a-timestamp_directory",
        now,
        24 * 3600
    ));
    // 多字节字符跨前缀字节边界：不 panic，视为超龄。
    let multibyte = format!("{}{}", "中".repeat(8), "_task");
    assert!(residual_dir_older_than(&multibyte, now, 24 * 3600));
}

// ---------------------------------------------------------------------------
// BUG-20261223-045 回归锁：选轮/残留扫描清单枚举不可信 = 拒绝选轮 /
// 放弃补入队（防旧轮粘滞固化，BUG-20261121-061 同款伤害面）。std ReadDir
// 两平台均无真 OS 确定性中途失败触发形态——逐项 Err 臂经故障拼接条目流
// 注入。
// ---------------------------------------------------------------------------

/// 真目录清单 + 指定序位拼入中途 Err（按文件名排序后注入，序位确定；
/// `None` = 不注入，健康对照）。
fn log_entries_with_fault_at(
    dir: &Path,
    fault_index: Option<usize>,
) -> Vec<std::io::Result<std::fs::DirEntry>> {
    let mut entries: Vec<std::io::Result<std::fs::DirEntry>> = std::fs::read_dir(dir)
        .expect("fixture dir must be listable")
        .map(|e| e.map_err(|e| std::io::Error::new(e.kind(), e.to_string())))
        .collect();
    entries.sort_by_key(|e| match e {
        Ok(en) => en.file_name(),
        Err(_) => std::ffi::OsString::new(),
    });
    if let Some(idx) = fault_index {
        assert!(idx <= entries.len(), "fault index out of range");
        entries.insert(
            idx,
            Err(std::io::Error::other("injected mid-iteration fault")),
        );
    }
    entries
}

/// 设备内选轮：清单中途 Err = Err 拒绝选轮（哪怕已见过一个合法候选——
/// 截断清单可能漏掉字典序更大的最新轮）；健康清单取字典序最新轮。
#[test]
fn find_task_dir_in_fault_rejects_selection() {
    let ws = temp_ws("r6526-find-in");
    let dev = ws.join("dev");
    std::fs::create_dir_all(&dev).unwrap();
    let old_dir = dev.join("2026-09-14_10-30-00-123_t-multi");
    let new_dir = dev.join("2026-09-14_11-45-00-999_t-multi");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();

    // 健康对照：取字典序最新轮。
    let best = find_task_dir_in(log_entries_with_fault_at(&dev, None).into_iter(), "t-multi")
        .expect("trusted listing must be Ok");
    assert_eq!(best.as_deref(), Some(new_dir.as_path()), "必须取最新一轮");

    // 故障注入：清单不可信 → Err（拒绝选轮），不落残缺选择。
    let err = find_task_dir_in(
        log_entries_with_fault_at(&dev, Some(1)).into_iter(),
        "t-multi",
    )
    .expect_err("枚举不可信必须 Err");
    assert!(err.contains("拒绝选轮"), "{err}");
}

/// 跨设备选轮：设备级清单中途 Err = Err 拒绝选轮；健康清单跨设备取目录
/// 名字典序最新轮（设备名不支配比较）；已消失设备（打开 NotFound）跳过
/// 不否决全局。
#[test]
fn find_latest_task_dir_in_fault_and_cross_device_latest() {
    let ws = temp_ws("r6526-latest-in");
    let logs = ws.join("cluster_logs");
    let alpha = logs.join("alpha");
    let zeta = logs.join("zeta");
    std::fs::create_dir_all(&alpha).unwrap();
    std::fs::create_dir_all(&zeta).unwrap();
    // alpha 有新轮（11 点），zeta 有旧轮（10 点）——跨设备按目录名取新。
    let alpha_new = alpha.join("2026-09-14_11-45-00-999_t-multi");
    let zeta_old = zeta.join("2026-09-14_10-30-00-123_t-multi");
    std::fs::create_dir_all(&alpha_new).unwrap();
    std::fs::create_dir_all(&zeta_old).unwrap();

    // 健康对照：跨设备取字典序最新轮（alpha 的新轮胜出，设备名序无关）。
    let (dev_name, dir) = find_latest_task_dir_in(
        log_entries_with_fault_at(&logs, None).into_iter(),
        "t-multi",
    )
    .expect("trusted listing must be Ok")
    .expect("must find a round");
    assert_eq!(dev_name, "alpha");
    assert_eq!(dir, alpha_new);

    // 已消失设备竞态：先固化设备清单，再删 zeta 目录 → 打开 NotFound →
    // 跳过该设备，alpha 候选照常返回（不否决全局）。
    let snapshot = log_entries_with_fault_at(&logs, None);
    std::fs::remove_dir_all(&zeta).unwrap();
    let (dev_name, dir) = find_latest_task_dir_in(snapshot.into_iter(), "t-multi")
        .expect("NotFound device race must be skipped, not fatal")
        .expect("alpha round must survive zeta race");
    assert_eq!(dev_name, "alpha");
    assert_eq!(dir, alpha_new);

    // 故障注入：设备清单中途 Err → Err 拒绝选轮（粘滞伤害面）。
    let err = find_latest_task_dir_in(
        log_entries_with_fault_at(&logs, Some(1)).into_iter(),
        "t-multi",
    )
    .expect_err("枚举不可信必须 Err");
    assert!(err.contains("拒绝选轮"), "{err}");
}

/// 启动清扫残留扫描：设备级清单中途 Err = Err（调用方放弃整轮补入队）；
/// 健康清单按 task_id 取最新轮且 `_unknown` 设备跳过。
#[test]
fn collect_residual_newest_in_fault_aborts_scan() {
    let ws = temp_ws("r6526-residual-in");
    let logs = ws.join("cluster_logs");
    let alpha = logs.join("alpha");
    let unknown = logs.join("_unknown");
    std::fs::create_dir_all(&alpha).unwrap();
    std::fs::create_dir_all(&unknown).unwrap();
    let old_round = alpha.join("2026-09-14_10-30-00-123_task-a");
    let new_round = alpha.join("2026-09-14_11-45-00-999_task-a");
    let unknown_round = unknown.join("2026-09-14_12-00-00-000_task-a");
    for d in [&old_round, &new_round, &unknown_round] {
        std::fs::create_dir_all(d).unwrap();
    }

    // 健康对照：取最新轮；_unknown 不可寻址不入补入队集。
    let map = collect_residual_newest_in(log_entries_with_fault_at(&logs, None).into_iter())
        .expect("trusted listing must be Ok");
    assert_eq!(
        map.get("task-a").map(|(d, n)| (d.as_str(), n.as_str())),
        Some(("alpha", new_round.file_name().unwrap().to_str().unwrap()))
    );

    // 故障注入：清单不可信 → Err（放弃整轮补入队，宁漏勿错）。
    let err = collect_residual_newest_in(log_entries_with_fault_at(&logs, Some(1)).into_iter())
        .expect_err("枚举不可信必须 Err");
    assert!(err.contains("清单不可信"), "{err}");
}

/// request_pull 对停车条目（dead/over_limit）诚实报
/// 停车态——不谎报 "queued"（master sweep 对 queued 无停车闸，谎报 =
/// 每轮空拉无限循环）；翻回 pending（手动重放）后恢复 queued 语义。
#[test]
fn request_pull_reports_parked_entries_honestly() {
    let ws = temp_ws("pull_parked");
    make_task_records(&ws, "node-m", "task-parked", "rescue-me");
    let ob = make_outbox(
        &ws,
        FakeTransport::new(),
        limit_from(&Arc::new(AtomicU64::new(0))),
    );
    assert_eq!(ob.request_pull("task-parked"), "queued");
    park_entry(&ws, "task-parked", "dead");
    assert_eq!(ob.request_pull("task-parked"), "dead");
    park_entry(&ws, "task-parked", "over_limit");
    assert_eq!(ob.request_pull("task-parked"), "over_limit");
    park_entry(&ws, "task-parked", "pending");
    assert_eq!(ob.request_pull("task-parked"), "queued");
}

/// 直接改写 entry.json 的 state 字段（模拟死信停车/手动重放翻状态）。
fn park_entry(ws: &Path, task_id: &str, state: &str) {
    let p = outbox_dir(ws).join(task_id).join("entry.json");
    let raw = std::fs::read_to_string(&p).unwrap();
    let mut entry: OutboxEntry = serde_json::from_str(&raw).unwrap();
    entry.state = state.to_string();
    std::fs::write(&p, serde_json::to_string(&entry).unwrap()).unwrap();
}

// ---------------------------------------------------------------------------
// BUG-20261114-019：推送循环终态收口（cancelled 第一臂）
// ---------------------------------------------------------------------------

/// stop_push_loop 后循环必须从 select 点即刻退出（含 15s sleep 在飞窗口）
/// ——JoinHandle 在 spawn 点丢弃，本臂是全进程唯一终止通路；不收口则
/// gateway 停机排空窗（shutdown_timeout）内最后 poll 注册新 TimerEntry
/// = 停机 panic（heartbeat r9 / devices BUG-015 家族）。变异锁：删掉
/// cancelled 臂本测试 join 超时（循环只能等满 15s tick）。
#[tokio::test]
async fn push_loop_exits_on_stop_push_loop_even_mid_sleep() {
    let ws = temp_ws("push_loop_stop");
    let ob = make_outbox(
        &ws,
        FakeTransport::new(),
        limit_from(&Arc::new(AtomicU64::new(0))),
    );
    let handle = ob.spawn_push_loop();

    // 让循环进入 select（15s sleep 在飞）。无条目工作区 process_once 为空转。
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    ob.stop_push_loop();

    // 取消是即时的（watch 通道事件驱动，不依赖 15s tick 到期）：join
    // 3s 超时远小于 PUSH_TICK_SECS——中途 sleep 也必须被唤醒退出。
    let joined = tokio::time::timeout(std::time::Duration::from_secs(3), handle).await;
    assert!(
        joined.is_ok(),
        "push loop did not exit within 3s of stop_push_loop \
         (cancelled arm missing or not first?)"
    );

    // 幂等：二次取消不得 panic。
    ob.stop_push_loop();
}

// ---------------------------------------------------------------------------
// 有界并发推送（2026-11-14 审查发现 #4 队头阻塞根修；同日改滑动窗口收割）
// ---------------------------------------------------------------------------

/// 并发探针 transport：全部调用成功（同 FakeTransport happy path），同时
/// 记录瞬时并发（in_flight / max_in_flight）；begin 驻留 hold_ms——迫使
/// 多 worker 在 tick 内真实重叠（不驻留时顺序调度下 max 恒 1，无法区分
/// 并行/串行假阴性）。可选对指定 peer 的 begin 必败（失败记账场景）。
struct ProbeTransport {
    calls: std::sync::Mutex<Vec<(String, String)>>,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    hold_ms: u64,
    fail_begin_peer: std::sync::Mutex<Option<String>>,
}

impl ProbeTransport {
    fn new(hold_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            calls: std::sync::Mutex::new(Vec::new()),
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            hold_ms,
            fail_begin_peer: std::sync::Mutex::new(None),
        })
    }

    fn max_in_flight(&self) -> usize {
        self.max_in_flight.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl TransferTransport for ProbeTransport {
    async fn call(
        &self,
        peer: &str,
        action: &str,
        _payload: serde_json::Value,
        _timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        self.calls
            .lock()
            .unwrap()
            .push((peer.to_string(), action.to_string()));
        if action == ACTION_TRANSFER_BEGIN
            && self.fail_begin_peer.lock().unwrap().as_deref() == Some(peer)
        {
            return Err("模拟该目标必败".into());
        }
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        if action == ACTION_TRANSFER_BEGIN {
            tokio::time::sleep(Duration::from_millis(self.hold_ms)).await;
        }
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        match action {
            ACTION_TRANSFER_BEGIN => Ok(json!({ "status": "ok", "have": Vec::<usize>::new() })),
            ACTION_TRANSFER_CHUNK => Ok(json!({ "status": "ok" })),
            ACTION_TRANSFER_END => Ok(json!({ "status": "ok", "file_count": 1, "total_bytes": 1 })),
            _ => Ok(serde_json::Value::Null),
        }
    }
}

/// 并发场景 outbox 构造（probe 走 dyn 装箱 + set_push_caps 注入）。
fn make_probe_outbox(
    ws: &Path,
    transport: Arc<ProbeTransport>,
    global: usize,
    per_target: usize,
) -> Arc<TransferOutbox> {
    let ob = Arc::new(TransferOutbox::new(
        ws,
        "node-w".into(),
        transport,
        limit_from(&Arc::new(AtomicU64::new(0))),
    ));
    ob.set_push_caps(global, per_target);
    ob
}

/// 多目标并行：4 目标 × 1 条目（全局 8 / 单目标 2），单 tick 全部推完，
/// 且传输层有重叠（max_in_flight ≥ 2）——旧串行版同夹具必 max=1。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn process_once_pushes_multiple_targets_in_parallel() {
    let ws = temp_ws("conc-parallel");
    let targets = ["node-m1", "node-m2", "node-m3", "node-m4"];
    for (i, t) in targets.iter().enumerate() {
        make_task_records(&ws, t, &format!("task-{i}"), "payload");
    }
    let pt = ProbeTransport::new(30);
    let ob = make_probe_outbox(&ws, pt.clone(), 8, 2);
    for (i, t) in targets.iter().enumerate() {
        ob.enqueue(&format!("task-{i}"), t).unwrap();
    }

    ob.process_once().await;

    for i in 0..4 {
        assert!(
            !outbox_dir(&ws).join(format!("task-{i}")).exists(),
            "task-{i} 必须在单 tick 内送达"
        );
    }
    assert!(
        pt.max_in_flight() >= 2,
        "多目标必须并行（旧串行版恒 1），实得 {}",
        pt.max_in_flight()
    );
    let _ = std::fs::remove_dir_all(&ws);
}

/// 单目标闸（滑动窗口语义）：同目标 4 条目 + per_target=2 → 单次
/// process_once 全部推完（收割一条即补采一条，cap 持续满载流动），瞬时
/// 并发恰 2（同时在途上限不被突破）。被闸语义 = 下一刻补位而非等下
/// tick——旧批量版单 tick 恰推 2 条、须等下 tick，正是 T-XFER 积压超时
/// 败因（2026-11-14 e2e 实证后改版）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn process_once_respects_per_target_concurrency_cap() {
    let ws = temp_ws("conc-per-target");
    for i in 0..4 {
        make_task_records(&ws, "node-m", &format!("task-{i}"), "payload");
    }
    let pt = ProbeTransport::new(30);
    let ob = make_probe_outbox(&ws, pt.clone(), 8, 2);
    for i in 0..4 {
        ob.enqueue(&format!("task-{i}"), "node-m").unwrap();
    }

    ob.process_once().await;

    for i in 0..4 {
        assert!(
            !outbox_dir(&ws).join(format!("task-{i}")).exists(),
            "task-{i} 必须在单次 process_once 内送达（滑动窗口补位）"
        );
    }
    assert_eq!(pt.max_in_flight(), 2, "同目标在跑数必须恰为 2");
    let _ = std::fs::remove_dir_all(&ws);
}

/// 全局闸（滑动窗口语义）：4 目标 + 全局上限 1 → 单次 process_once 全部
/// 推完（收割一条即补采下一条），瞬时并发恰 1，begin 调用严格按
/// created_at FIFO 序——并发上限与补采秩序同时钉死。旧批量版全局 1
/// 单 tick 只推最早 1 条，是积压吞吐回退的极端形态。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn process_once_respects_global_concurrency_cap() {
    let ws = temp_ws("conc-global");
    let targets = ["node-m1", "node-m2", "node-m3", "node-m4"];
    for (i, t) in targets.iter().enumerate() {
        make_task_records(&ws, t, &format!("task-{i}"), "payload");
    }
    let pt = ProbeTransport::new(10);
    let ob = make_probe_outbox(&ws, pt.clone(), 1, 2);
    for (i, t) in targets.iter().enumerate() {
        ob.enqueue(&format!("task-{i}"), t).unwrap();
    }

    ob.process_once().await;

    for i in 0..4 {
        assert!(
            !outbox_dir(&ws).join(format!("task-{i}")).exists(),
            "task-{i} 必须在单次 process_once 内送达（滑动窗口补位）"
        );
    }
    assert_eq!(pt.max_in_flight(), 1, "全局并发恰为 1");
    let begins: Vec<String> = pt
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, a)| a == ACTION_TRANSFER_BEGIN)
        .map(|(p, _)| p.clone())
        .collect();
    assert_eq!(
        begins,
        ["node-m1", "node-m2", "node-m3", "node-m4"],
        "全局闸 1 下 begin 必须严格 FIFO（created_at 序）"
    );
    let _ = std::fs::remove_dir_all(&ws);
}

/// 失败记账在并发语义下不变：1 个必败目标 + 1 个正常目标同 tick 处理，
/// 失败条目回 pending 记账退避（attempts+1、15s 起步），正常条目照常
/// 送达——单目标故障不拖累其他目标的推送（队头阻塞根修语义面）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_push_failure_accounting_intact() {
    let ws = temp_ws("conc-fail");
    make_task_records(&ws, "node-bad", "task-bad", "payload");
    make_task_records(&ws, "node-ok", "task-ok", "payload");
    let pt = ProbeTransport::new(30);
    *pt.fail_begin_peer.lock().unwrap() = Some("node-bad".into());
    let ob = make_probe_outbox(&ws, pt.clone(), 8, 2);
    ob.enqueue("task-bad", "node-bad").unwrap();
    ob.enqueue("task-ok", "node-ok").unwrap();

    ob.process_once().await;

    // 正常目标照常送达。
    assert!(
        !outbox_dir(&ws).join("task-ok").exists(),
        "正常目标不被拖累"
    );
    // 失败条目留 pending 记账退避。
    let dir = outbox_dir(&ws).join("task-bad");
    let entry: OutboxEntry =
        serde_json::from_str(&std::fs::read_to_string(dir.join("entry.json")).unwrap()).unwrap();
    assert_eq!(entry.state, "pending");
    assert_eq!(entry.attempts, 1);
    assert!(entry.next_retry_at.is_some(), "失败必须设退避窗口");
    // 退避窗口内下一 tick 不再发 begin。
    ob.process_once().await;
    let begins = pt
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(peer, a)| peer == "node-bad" && a == ACTION_TRANSFER_BEGIN)
        .count();
    assert_eq!(begins, 1, "退避窗口内不得重发 begin");
    let _ = std::fs::remove_dir_all(&ws);
}

/// 积压吞吐回归锁（T-XFER 全套全败场景，2026-11-14 e2e 实证）：旧批量版
/// 每 tick 单目标恰推 per_target 条（默认 2 条/15s）——全套 T1-T37 期间
/// B 发件箱积压 324 条，队尾条目 6.5 分钟才推完，240s 测试窗口必败。
/// 滑动窗口版单次 process_once 持续满载流动直至候选扫完。
/// 夹具：单目标 60 条积压 + per_target=2 + 快传输 → 单次
/// process_once 全部推完且瞬时并发恰 2；旧版同夹具单次恰推 2 条。
/// hold=30ms（BUG-20261219-002）：2ms 驻留 << 测试组并行下的调度延迟，
/// 「瞬时并发恰 2」的峰值观测在整组跑（34 测试同进程并行）下稳定塌成 1
/// （单跑绿/整组红 4/4 实证）；30ms 与同族峰值断言位点对齐，驻留窗
/// >> 调度延迟后重叠必然成立，断言语义不变。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn process_once_drains_backlog_in_single_call() {
    let ws = temp_ws("conc-backlog");
    for i in 0..60 {
        make_task_records(&ws, "node-m", &format!("task-{i:03}"), "payload");
    }
    let pt = ProbeTransport::new(30); // BUG-20261219-002：hold 窗口须 >> 调度延迟
    let ob = make_probe_outbox(&ws, pt.clone(), 8, 2);
    for i in 0..60 {
        ob.enqueue(&format!("task-{i:03}"), "node-m").unwrap();
    }

    ob.process_once().await;

    let left = (0..60)
        .filter(|i| outbox_dir(&ws).join(format!("task-{i:03}")).exists())
        .count();
    assert_eq!(
        left, 0,
        "60 条积压必须在单次 process_once 内清空（旧批量版单次只推 2 条）"
    );
    assert_eq!(pt.max_in_flight(), 2, "满载流动，瞬时并发恰为单目标闸 2");
    let begins = pt
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, a)| a == ACTION_TRANSFER_BEGIN)
        .count();
    assert_eq!(begins, 60, "全部 60 条各推送一次");
    let _ = std::fs::remove_dir_all(&ws);
}
