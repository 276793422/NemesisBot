//! tasks 单测：五态闭集、任务对象解析向量、CreateTaskResult 探测、
//! 能力/工具级协商向量、轮询参数向量、JSONL 任务日志全生命周期。

use serde_json::json;

use super::*;

// ---------------------------------------------------------------------------
// TaskStatus
// ---------------------------------------------------------------------------

#[test]
fn status_closed_set_roundtrip() {
    for raw in [
        "working",
        "input_required",
        "completed",
        "failed",
        "cancelled",
    ] {
        let status = TaskStatus::parse(raw).unwrap();
        assert_eq!(status.as_str(), raw);
    }
    for unknown in ["done", "Working", "", "partially_done"] {
        assert_eq!(TaskStatus::parse(unknown), None, "{unknown} is out of set");
    }
    for terminal in [
        TaskStatus::Completed,
        TaskStatus::Failed,
        TaskStatus::Cancelled,
    ] {
        assert!(terminal.is_terminal());
    }
    assert!(!TaskStatus::Working.is_terminal());
    assert!(!TaskStatus::InputRequired.is_terminal());
}

// ---------------------------------------------------------------------------
// parse_task / is_create_task_result
// ---------------------------------------------------------------------------

#[test]
fn parse_task_full_and_minimal() {
    let full = parse_task(&json!({
        "taskId": "t-1",
        "status": "input_required",
        "statusMessage": "need a path",
        "createdAt": "2025-11-25T10:30:00Z",
        "lastUpdatedAt": "2025-11-25T10:31:00Z",
        "ttl": 60_000,
        "pollInterval": 250,
        "_meta": {"x": 1},
    }))
    .unwrap();
    assert_eq!(
        full,
        TaskView {
            task_id: "t-1".into(),
            status: TaskStatus::InputRequired,
            status_message: Some("need a path".into()),
            ttl: Some(60_000),
            poll_interval_ms: Some(250),
        }
    );

    // 最小形态：只有两个语义字段（createdAt/lastUpdatedAt 不消费，缺席放行）
    let minimal = parse_task(&json!({"taskId": "t-2", "status": "working"})).unwrap();
    assert_eq!(minimal.status, TaskStatus::Working);
    assert_eq!(minimal.task_id, "t-2");
    assert_eq!(minimal.status_message, None);
    assert_eq!(minimal.ttl, None);
    assert_eq!(minimal.poll_interval_ms, None);

    // ttl: null = 无限期保留
    let unbounded =
        parse_task(&json!({"taskId": "t-3", "status": "completed", "ttl": null})).unwrap();
    assert_eq!(unbounded.ttl, None);
}

#[test]
fn parse_task_rejects_broken_shapes() {
    let cases = [
        json!("x"),
        json!({}),
        json!({"taskId": "", "status": "working"}),
        json!({"taskId": 7, "status": "working"}),
        json!({"taskId": "t"}),
        json!({"taskId": "t", "status": "done"}),
        json!({"taskId": "t", "status": "working", "ttl": "soon"}),
        json!({"taskId": "t", "status": "working", "pollInterval": -5}),
        json!({"taskId": "t", "status": "working", "statusMessage": 3}),
    ];
    for raw in cases {
        assert!(parse_task(&raw).is_err(), "{raw} should be rejected");
    }
}

#[test]
fn create_task_result_detection() {
    assert!(is_create_task_result(
        &json!({"task": {"taskId": "a", "status": "working"}})
    ));
    // 常规工具结果不是任务
    assert!(!is_create_task_result(
        &json!({"content": [{"type": "text", "text": "ok"}]})
    ));
    assert!(!is_create_task_result(&json!({"task": {}})));
    assert!(!is_create_task_result(&json!({"task": {"taskId": 5}})));
    assert!(!is_create_task_result(&json!({})));
}

// ---------------------------------------------------------------------------
// Capability / per-tool negotiation
// ---------------------------------------------------------------------------

fn support(json_value: serde_json::Value) -> ServerTaskSupport {
    server_tasks_capability(&serde_json::from_value(json_value).unwrap())
}

#[test]
fn server_tasks_capability_vectors() {
    // 不声明 tasks = 什么都不支持（存量 server 的常态）
    assert_eq!(support(json!({"tools": {}})), ServerTaskSupport::default());
    assert_eq!(
        support(json!({"tasks": {"requests": {"sampling": {"createMessage": {}}}}})),
        ServerTaskSupport::default()
    );

    // 只有 cancel
    assert_eq!(
        support(json!({"tasks": {"cancel": {}}})),
        ServerTaskSupport {
            supports_tool_call: false,
            supports_cancel: true,
        }
    );

    // 只有 tools.call
    assert_eq!(
        support(json!({"tasks": {"requests": {"tools": {"call": {}}}}})),
        ServerTaskSupport {
            supports_tool_call: true,
            supports_cancel: false,
        }
    );

    // 两者都有（外加本仓不消费的 client-side 请求增强声明）
    assert_eq!(
        support(json!({"tasks": {
            "cancel": {},
            "requests": {
                "tools": {"call": {}},
                "elicitation": {"create": {}}
            }
        }})),
        ServerTaskSupport {
            supports_tool_call: true,
            supports_cancel: true,
        }
    );

    // 能力叶子不是对象 = 不算声明（规范：`tools.call: {}`）
    let malformed = json!({"tasks": {"requests": {"tools": {"call": true}}, "cancel": "yes"}});
    assert_eq!(support(malformed), ServerTaskSupport::default());

    // 手写构造的 Default 同样全关
    assert!(!server_tasks_capability(&ServerCapabilities::default()).supports_cancel);
}

#[test]
fn task_support_parse_and_from_tool() {
    assert_eq!(TaskSupport::parse(Some("required")), TaskSupport::Required);
    assert_eq!(TaskSupport::parse(Some("optional")), TaskSupport::Optional);
    assert_eq!(
        TaskSupport::parse(Some("forbidden")),
        TaskSupport::Forbidden
    );
    assert_eq!(TaskSupport::parse(Some("someday")), TaskSupport::Forbidden);
    assert_eq!(TaskSupport::parse(None), TaskSupport::Forbidden);

    assert!(TaskSupport::Required.allows_task());
    assert!(TaskSupport::Optional.allows_task());
    assert!(!TaskSupport::Forbidden.allows_task());

    for kind in [
        TaskSupport::Required,
        TaskSupport::Optional,
        TaskSupport::Forbidden,
    ] {
        assert_eq!(TaskSupport::parse(Some(kind.as_str())), kind);
    }

    let declared: McpTool = serde_json::from_value(json!({
        "name": "long_job",
        "inputSchema": {"type": "object"},
        "execution": {"taskSupport": "required"}
    }))
    .unwrap();
    assert_eq!(TaskSupport::from_tool(&declared), TaskSupport::Required);

    // execution 在场但没有 taskSupport / 老 server 不带 execution
    let bare: McpTool = serde_json::from_value(json!({
        "name": "x", "inputSchema": {"type": "object"}, "execution": {}
    }))
    .unwrap();
    assert_eq!(TaskSupport::from_tool(&bare), TaskSupport::Forbidden);
    assert_eq!(
        TaskSupport::from_tool(&McpTool::default()),
        TaskSupport::Forbidden
    );
}

// ---------------------------------------------------------------------------
// Polling parameters
// ---------------------------------------------------------------------------

#[test]
fn poll_interval_and_budget_vectors() {
    let cfg = TaskSupportConfig::DEFAULT;
    assert_eq!(resolve_poll_interval(&cfg, None), 1_000);
    assert_eq!(resolve_poll_interval(&cfg, Some(250)), 250);
    assert_eq!(resolve_poll_interval(&cfg, Some(10)), 100);
    assert_eq!(resolve_poll_interval(&cfg, Some(999_999)), 60_000);

    assert_eq!(effective_poll_budget_ms(&cfg, None), 600_000);
    assert_eq!(effective_poll_budget_ms(&cfg, Some(0)), 600_000);
    assert_eq!(effective_poll_budget_ms(&cfg, Some(30_000)), 30_000);
    assert_eq!(effective_poll_budget_ms(&cfg, Some(7_200_000)), 600_000);

    let unbounded = TaskSupportConfig {
        poll_budget_ms: 0,
        ..cfg
    };
    assert_eq!(effective_poll_budget_ms(&unbounded, Some(30_000)), 30_000);
    assert_eq!(effective_poll_budget_ms(&unbounded, None), 0);
}

#[test]
fn default_numbers_are_pinned() {
    let cfg = TaskSupportConfig::default();
    assert_eq!(cfg, TaskSupportConfig::DEFAULT);
    assert_eq!(cfg.poll_budget_ms, 600_000);
    assert_eq!(cfg.max_poll_rounds, 10_000);
    assert_eq!(cfg.poll_interval_min_ms, 100);
    assert_eq!(cfg.poll_interval_max_ms, 60_000);
    assert_eq!(cfg.poll_interval_default_ms, 1_000);
    assert_eq!(cfg.resume_sweep_budget_ms, 10_000);

    assert_eq!(TASKS_PROTOCOL_VERSION, "2025-11-25");
    assert_eq!(TASK_TTL_MS, 3_600_000);
    assert_eq!(PENDING_MAX_AGE_MS, 7 * 24 * 3_600 * 1_000);
    assert_eq!(METHOD_TASKS_GET, "tasks/get");
    assert_eq!(METHOD_TASKS_RESULT, "tasks/result");
    assert_eq!(METHOD_TASKS_CANCEL, "tasks/cancel");
}

// ---------------------------------------------------------------------------
// FileTaskJournal
// ---------------------------------------------------------------------------

fn entry(task_id: &str) -> TaskJournalEntry {
    TaskJournalEntry {
        task_id: task_id.into(),
        server: "fs-server".into(),
        tool: "long_job".into(),
        created_at_ms: 1_700_000_000_000,
    }
}

fn created_line(task_id: &str) -> String {
    serde_json::to_string(&JournalEvent::Created {
        entry: entry(task_id),
    })
    .unwrap()
}

#[test]
fn journal_lifecycle_survives_reopen_and_drops_terminal_entries() {
    let tmp = tempfile::TempDir::new().unwrap();
    // 目录懒创建：日志根不存在也不报错
    let dir = tmp.path().join("nested").join("logs").join("mcp_tasks");
    let journal = FileTaskJournal::new(&dir, "fs-server");
    assert!(journal.pending_tasks().unwrap().is_empty());

    journal.record_created(&entry("t-1")).unwrap();
    journal.record_created(&entry("t-2")).unwrap();
    assert_eq!(
        journal.pending_tasks().unwrap(),
        vec![entry("t-1"), entry("t-2")]
    );
    assert_eq!(journal.path(), dir.join("fs-server.jsonl").as_path());
    assert!(journal.path().is_file());

    // 重开（新实例 = 模拟重启）：回放事件流拿到同一批未终态任务
    let reopened = FileTaskJournal::new(&dir, "fs-server");
    assert_eq!(
        reopened.pending_tasks().unwrap(),
        vec![entry("t-1"), entry("t-2")]
    );

    reopened
        .record_terminal("t-1", TaskStatus::Completed)
        .unwrap();
    assert_eq!(reopened.pending_tasks().unwrap(), vec![entry("t-2")]);

    // 日志面不承载工具入参：每行只有 kind + 句柄四字段
    let text = std::fs::read_to_string(reopened.path()).unwrap();
    assert_eq!(text.lines().count(), 3);
    for line in text.lines() {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        let keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert!(keys.contains(&"kind"), "{keys:?}");
        assert!(
            keys.len() <= 5,
            "unexpected field in journal line: {keys:?}"
        );
    }
}

#[test]
fn journal_dedups_repeated_created_and_retracks_reused_task_id() {
    let tmp = tempfile::TempDir::new().unwrap();
    let journal = FileTaskJournal::new(tmp.path(), "srv");

    journal.record_created(&entry("dup")).unwrap();
    journal.record_created(&entry("dup")).unwrap();
    assert_eq!(journal.pending_tasks().unwrap(), vec![entry("dup")]);

    // 终态后同 id 再次 created（server 复用 taskId）= 新任务，重新入账
    journal.record_terminal("dup", TaskStatus::Failed).unwrap();
    assert!(journal.pending_tasks().unwrap().is_empty());
    journal.record_created(&entry("dup")).unwrap();
    assert_eq!(journal.pending_tasks().unwrap(), vec![entry("dup")]);

    // 没有 created 的 terminal 是无害空操作
    journal
        .record_terminal("ghost", TaskStatus::Cancelled)
        .unwrap();
    assert_eq!(journal.pending_tasks().unwrap(), vec![entry("dup")]);
}

#[test]
fn journal_sanitizes_server_name_into_single_segment() {
    let tmp = tempfile::TempDir::new().unwrap();
    let journal = FileTaskJournal::new(tmp.path(), "../../evil/name:x");
    assert_eq!(journal.path().parent(), Some(tmp.path()));
    let file_name = journal.path().file_name().unwrap().to_string_lossy();
    assert!(file_name.ends_with(".jsonl"), "{file_name}");
    assert!(!file_name.contains(['/', '\\', ':']), "{file_name}");

    // 落盘后日志根下只有这一个文件（没有嵌套目录逃逸）
    journal.record_created(&entry("t")).unwrap();
    let mut entries: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    entries.sort();
    assert_eq!(entries, vec![journal.path().to_path_buf()]);
}

#[test]
fn journal_skips_corrupt_lines() {
    let tmp = tempfile::TempDir::new().unwrap();
    let journal = FileTaskJournal::new(tmp.path(), "srv");
    journal.record_created(&entry("good")).unwrap();

    // 模拟半截写入（崩溃在行中间）+ 整行垃圾
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(journal.path())
            .unwrap();
        writeln!(file, "{{\"kind\":\"created\",\"task_i").unwrap();
        writeln!(file, "not json at all").unwrap();
        writeln!(file).unwrap();
    }

    assert_eq!(journal.pending_tasks().unwrap(), vec![entry("good")]);
}

#[test]
fn journal_compacts_once_event_count_passes_threshold() {
    let tmp = tempfile::TempDir::new().unwrap();
    let journal = FileTaskJournal::new(tmp.path(), "srv");

    // 预置（阈值 - 1）条 created（一次写入）
    let mut body = String::new();
    for i in 0..COMPACT_AT_EVENTS - 1 {
        body.push_str(&created_line(&format!("t-{i}")));
        body.push('\n');
    }
    std::fs::write(journal.path(), &body).unwrap();

    // 恰好到线（追加后 = 阈值行）不压实：阈值语义是「超过才压」
    journal.record_terminal("t-0", TaskStatus::Failed).unwrap();
    let text = std::fs::read_to_string(journal.path()).unwrap();
    assert_eq!(text.lines().count(), COMPACT_AT_EVENTS);
    assert_eq!(
        journal.pending_tasks().unwrap().len(),
        COMPACT_AT_EVENTS - 2
    );

    // 再过线后下一次记终态触发压实：文件只剩未终态条目的 created 行
    // （created 追加本身不触发压实——它只增加未终态条目，压不下去）。
    journal.record_created(&entry("late")).unwrap();
    let text = std::fs::read_to_string(journal.path()).unwrap();
    assert_eq!(text.lines().count(), COMPACT_AT_EVENTS + 1);
    journal
        .record_terminal("t-1", TaskStatus::Cancelled)
        .unwrap();
    let text = std::fs::read_to_string(journal.path()).unwrap();
    let pending = journal.pending_tasks().unwrap();
    assert_eq!(pending.len(), COMPACT_AT_EVENTS - 2);
    assert_eq!(text.lines().count(), pending.len());
    for line in text.lines() {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(value["kind"], "created", "{line}");
    }
    assert!(!text.contains("\"t-0\""));
    assert!(!text.contains("\"t-1\""));
    assert_eq!(pending.last().unwrap().task_id, "late");
    // 临时文件已被 rename 掉
    assert!(!tmp.path().join("srv.jsonl.compact").exists());
}

// ---------------------------------------------------------------------------
// In-memory journal（测试替身形态验证 trait 可用；client 测试同款）
// ---------------------------------------------------------------------------

struct MemoryJournal {
    entries: std::sync::Mutex<Vec<(TaskJournalEntry, Option<TaskStatus>)>>,
}

impl TaskJournal for MemoryJournal {
    fn record_created(&self, entry: &TaskJournalEntry) -> std::io::Result<()> {
        self.entries.lock().unwrap().push((entry.clone(), None));
        Ok(())
    }

    fn record_terminal(&self, task_id: &str, status: TaskStatus) -> std::io::Result<()> {
        for (entry, state) in self.entries.lock().unwrap().iter_mut() {
            if entry.task_id == task_id {
                *state = Some(status);
            }
        }
        Ok(())
    }

    fn pending_tasks(&self) -> std::io::Result<Vec<TaskJournalEntry>> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, state)| state.is_none())
            .map(|(entry, _)| entry.clone())
            .collect())
    }
}

#[test]
fn journal_trait_is_object_safe_and_sync() {
    // 编译期契约：同步 trait 可装进 Arc<dyn>（client 字段形态），async 上下文
    // 由调用方包 spawn_blocking。
    let journal: std::sync::Arc<dyn TaskJournal> = std::sync::Arc::new(MemoryJournal {
        entries: std::sync::Mutex::new(Vec::new()),
    });
    journal.record_created(&entry("m-1")).unwrap();
    journal
        .record_terminal("m-1", TaskStatus::Completed)
        .unwrap();
    assert!(journal.pending_tasks().unwrap().is_empty());
}
