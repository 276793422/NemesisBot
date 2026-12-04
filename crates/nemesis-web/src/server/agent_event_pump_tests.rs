//! （2026-09-05）：`pump_agent_events` 单元测试。
//!
//! 路由语义：`web:` 前缀 chat_id → 该 session 的 SendQueue 收到
//! `{type:"push", cmd:"tool_event"}` 帧；所有事件（含非 web）都进 EventHub。

use std::sync::Arc;

use tokio::sync::mpsc;

use crate::events::EventHub;
use crate::server::pump_agent_events;
use crate::session::SessionManager;
use crate::websocket_handler::SendQueue;
use nemesis_types::agent::AgentEvent;

/// 挂一个测试 SendQueue 到 session（真实 WS sink 的测试替身）。返回 lo
/// 通道接收端：带 session_key 的 tool_event 帧已落环（带 seq）→ 走可丢
/// 通道（BUG 慢客户端洪泛修复后的路由语义）。
fn attach_fake_queue(manager: &SessionManager, session_id: &str) -> mpsc::Receiver<Vec<u8>> {
    let (queue, _hi_rx, lo_rx, _done_tx) = SendQueue::test_channels(16);
    manager.set_send_queue(session_id, Arc::new(queue));
    lo_rx
}

#[tokio::test]
async fn web_chat_id_routed_to_session_and_event_hub() {
    let manager = SessionManager::with_default_timeout();
    let session = manager.create_session();
    let mut queue_rx = attach_fake_queue(&manager, &session.id);

    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    tx.send(AgentEvent::ToolStarted {
        session_key: format!("web:{}:main", session.id),
        chat_id: format!("web:{}", session.id),
        call_id: "c1".into(),
        tool: "exec".into(),
        args_preview: "{}".into(),
    })
    .unwrap();

    // Session 侧：收到 push 帧且 cmd/tool_event 正确。
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), queue_rx.recv())
        .await
        .expect("timed out waiting for session frame")
        .expect("queue closed");
    let text = String::from_utf8(frame).unwrap();
    assert!(text.contains("\"type\":\"push\""), "frame: {text}");
    assert!(text.contains("\"cmd\":\"tool_event\""), "frame: {text}");
    assert!(text.contains("\"tool\":\"exec\""), "frame: {text}");

    // EventHub 侧：同名事件发布（订阅先于 send，broadcast 不丢）。
    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(ev.event_type, "tool_event");

    pump.abort();
}

#[tokio::test]
async fn non_web_chat_id_only_goes_to_event_hub() {
    let manager = SessionManager::with_default_timeout();
    // 没有 session、没有 queue——非 web chat_id 不得触碰任何 session。
    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    tx.send(AgentEvent::ToolFinished {
        session_key: "telegram:42:main".into(),
        chat_id: "telegram:42".into(),
        call_id: "c2".into(),
        tool: "exec".into(),
        duration_ms: 7,
        ok: true,
        result_preview: "done".into(),
    })
    .unwrap();

    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(ev.event_type, "tool_event");
    assert_eq!(ev.data["kind"], "ToolFinished");
    assert_eq!(ev.data["data"]["tool"], "exec");

    pump.abort();
}

#[tokio::test]
async fn session_without_queue_errors_but_pump_survives() {
    // web: 前缀但 session 不存在 → broadcast 返回 Err，pump 必须吞掉并继续。
    let manager = SessionManager::with_default_timeout();
    let event_hub = Arc::new(EventHub::new());

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    tx.send(AgentEvent::TodoUpdated {
        session_key: "web:ghost:main".into(),
        chat_id: "web:ghost".into(),
        todos: Vec::new(),
    })
    .unwrap();
    // 事件 2：pump 没被前一个错误杀死则正常进 hub。
    tx.send(AgentEvent::TodoUpdated {
        session_key: "web:ghost2:main".into(),
        chat_id: "web:ghost2".into(),
        todos: Vec::new(),
    })
    .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!pump.is_finished(), "pump died on session broadcast error");

    pump.abort();
}

#[tokio::test]
async fn closed_channel_exits_pump() {
    let manager = SessionManager::with_default_timeout();
    let event_hub = Arc::new(EventHub::new());

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub));

    drop(tx); // 关闭通道 → pump 退出（gateway 停机路径）。
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), pump).await;
    assert!(result.is_ok(), "pump should exit after channel close");
}

// BUG （慢客户端洪泛）：可丢通道满队不得阻塞事件泵。旧实现
// tool_event 走 broadcast.await（满队列背压）——单个不消费的客户端把
// 泵卡死，全部会话的实时推送连坐停摆。修复后满即丢 + dropped 计数。

#[tokio::test]
async fn pump_not_stalled_by_full_droppable_queue() {
    let manager = SessionManager::with_default_timeout();
    let session = manager.create_session();
    let (queue, _hi_rx, _lo_rx, _done_tx) = SendQueue::test_channels(2); // 小容量放大
    let queue = Arc::new(queue);
    manager.set_send_queue(&session.id, queue.clone());

    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(64);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    // 洪泛 8 个 tool 事件（lo 容量 2、无人消费）：多余者必须被丢弃，
    // 泵继续消费直到通道关闭退出——卡死即超时失败。
    for i in 0..8 {
        tx.send(AgentEvent::ToolStarted {
            session_key: format!("web:{}:main", session.id),
            chat_id: format!("web:{}", session.id),
            call_id: format!("c{i}"),
            tool: "exec".into(),
            args_preview: "{}".into(),
        })
        .unwrap();
    }
    drop(tx);

    tokio::time::timeout(std::time::Duration::from_secs(5), pump)
        .await
        .expect("pump must not stall on a full droppable queue (slow client)")
        .expect("pump task panicked");

    // 洪泛期帧仍进 hub（SSE 面不受丢帧影响）……
    let mut hub_count = 0usize;
    while let Ok(ev) = hub_rx.try_recv() {
        if ev.event_type == "tool_event" {
            hub_count += 1;
        }
    }
    assert_eq!(hub_count, 8, "all flooded events must reach the hub");

    // ……而 WS 侧可丢帧按容量被丢弃并计数（丢的靠 chat.sync 补拉自愈）。
    assert!(
        queue.dropped_count() >= 1,
        "overflowing droppable lane must be counted as dropped"
    );
}

// 四个审批/提问事件的 SSE 载荷必须展平为内层 data
// （前端 useApprovals/useQuestions 直接读平铺字段，曾收到 adjacently
// tagged 整体 `{kind,data}` 静默丢弃 → 弹窗「刷新才见」）。

#[tokio::test]
async fn approval_requested_sse_payload_flattened() {
    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(
        rx,
        Arc::new(SessionManager::with_default_timeout()),
        event_hub.clone(),
    ));

    tx.send(AgentEvent::ApprovalRequested {
        session_key: "agent:main:session:s1".into(),
        chat_id: "web:conn-9".into(),
        request_id: "req-77".into(),
        operation: "process_exec".into(),
        target: "python --version".into(),
        risk_level: "MEDIUM".into(),
        reason: "exec rule matched".into(),
        timeout_secs: 300,
        pattern: "python".into(),
        why: Some("exec rule matched".into()),
        impact: Some("将在本机执行命令/进程：python --version".into()),
        reject_note: Some("拒绝后本动作不执行、不产生任何效果".into()),
        preview: None,
        preview_format: None,
        batch_id: None,
    })
    .unwrap();

    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(ev.event_type, "approval-requested");
    // 展平断言：request_id 等平铺字段直接在顶层（前端类型卫以此判活），
    // 不得再包 `kind`/`data` 一层。
    assert_eq!(ev.data["request_id"], "req-77", "payload: {}", ev.data);
    assert_eq!(ev.data["operation"], "process_exec");
    assert_eq!(ev.data["target"], "python --version");
    assert_eq!(ev.data["timeout_secs"], 300);
    assert!(
        ev.data.get("kind").is_none(),
        "payload must be flattened: {}",
        ev.data
    );

    pump.abort();
}

#[tokio::test]
async fn approval_resolved_sse_payload_flattened() {
    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(
        rx,
        Arc::new(SessionManager::with_default_timeout()),
        event_hub.clone(),
    ));

    tx.send(AgentEvent::ApprovalResolved {
        request_id: "req-77".into(),
        decision: "approved".into(),
    })
    .unwrap();

    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(ev.event_type, "approval-resolved");
    assert_eq!(ev.data["request_id"], "req-77", "payload: {}", ev.data);
    assert_eq!(ev.data["decision"], "approved");
    assert!(
        ev.data.get("kind").is_none(),
        "payload must be flattened: {}",
        ev.data
    );

    pump.abort();
}

#[tokio::test]
async fn question_asked_sse_payload_flattened() {
    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(
        rx,
        Arc::new(SessionManager::with_default_timeout()),
        event_hub.clone(),
    ));

    tx.send(AgentEvent::QuestionAsked {
        session_key: "agent:main:session:s1".into(),
        chat_id: "web:conn-9".into(),
        question_id: "q-1".into(),
        question: "选哪种方案?".into(),
        options: vec!["A".into(), "B".into()],
        multi: false,
        fields: Vec::new(),
        timeout_secs: 120,
    })
    .unwrap();

    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(ev.event_type, "question-asked");
    assert_eq!(ev.data["question_id"], "q-1", "payload: {}", ev.data);
    assert_eq!(ev.data["options"][0], "A");
    assert_eq!(ev.data["multi"], false);
    assert_eq!(ev.data["fields"], serde_json::Value::Array(Vec::new()));
    assert!(
        ev.data.get("kind").is_none(),
        "payload must be flattened: {}",
        ev.data
    );

    pump.abort();
}

// tool_event push 帧内层注入 `session_id`（会话 id，
// session_key 末段）——前端按 currentId 精确过滤（chat_id 是连接级 id，
// 恒不等曾致全部实时帧被丢弃）。

#[tokio::test]
async fn tool_event_frame_injects_session_id_from_session_key() {
    let manager = SessionManager::with_default_timeout();
    let session = manager.create_session();
    let mut queue_rx = attach_fake_queue(&manager, &session.id);

    let event_hub = Arc::new(EventHub::new());
    // 订阅先于发事件（broadcast 无订阅者即丢，publish 只落 replay_buf）。
    let mut hub_rx = event_hub.subscribe();
    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    // 生产形态：session_key = `agent:main:session:{前端会话id}`，chat_id =
    // `web:{连接id}`（两域不同——正是的错配源头）。
    tx.send(AgentEvent::TodoUpdated {
        session_key: format!("agent:main:session:{}", session.id),
        chat_id: format!("web:{}", session.id),
        todos: vec![nemesis_types::agent::TodoItem {
            content: "step".into(),
            status: nemesis_types::agent::TodoStatus::InProgress,
        }],
    })
    .unwrap();

    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), queue_rx.recv())
        .await
        .expect("timed out waiting for session frame")
        .expect("queue closed");
    let text = String::from_utf8(frame).unwrap();
    // 会话 id 注入到帧 data 内层（AgentEvent 序列化的 data 对象）。
    // WS 帧形状：{type,module,cmd,data:{kind,data:{载荷,session_id}}}。
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    let inner = &parsed["data"]["data"];
    assert_eq!(
        inner["session_id"],
        session.id.as_str(),
        "session_id must be injected from session_key tail: {text}"
    );
    assert_eq!(parsed["data"]["kind"], "TodoUpdated");

    // SSE 侧同帧同样带注入（EventHub 与 WS push 共用同一 data）。
    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(ev.event_type, "tool_event");
    assert_eq!(ev.data["data"]["session_id"], session.id.as_str());

    pump.abort();
}

#[tokio::test]
async fn question_resolved_sse_payload_flattened() {
    // 四个 SSE 分支事件全覆盖：QuestionResolved 同族展平（前端 removeLocal
    // 读平铺 question_id），且不落 tool_event 通道。
    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(
        rx,
        Arc::new(SessionManager::with_default_timeout()),
        event_hub.clone(),
    ));

    tx.send(AgentEvent::QuestionResolved {
        question_id: "q-2".into(),
        decision: "timeout".into(),
    })
    .unwrap();

    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(ev.event_type, "question-resolved");
    assert_eq!(ev.data["question_id"], "q-2", "payload: {}", ev.data);
    assert_eq!(ev.data["decision"], "timeout");
    assert!(
        ev.data.get("kind").is_none(),
        "payload must be flattened: {}",
        ev.data
    );

    pump.abort();
}

// CanvasOpen → SSE `canvas.open`（内层 data 展平 + session_id
// 注入）；不走 tool_event 通道、不发 WS push（HTML 载荷大，面板状态在前端）。

#[tokio::test]
async fn canvas_open_sse_payload_flattened_and_no_ws_push() {
    let manager = SessionManager::with_default_timeout();
    let session = manager.create_session();
    let mut queue_rx = attach_fake_queue(&manager, &session.id);

    let event_hub = Arc::new(EventHub::new());
    // 订阅先于发事件（broadcast 无订阅者即丢）。
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    tx.send(AgentEvent::CanvasOpen {
        session_key: format!("agent:main:session:{}", session.id),
        chat_id: format!("web:{}", session.id),
        html: "<html><body><p>demo</p></body></html>".into(),
        index: 0,
    })
    .unwrap();

    // SSE 侧：event_type = canvas.open，载荷展平（html/index 顶层）+
    // session_id 注入（session_key 末段），无 kind/data 包装。
    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(ev.event_type, "canvas.open", "ev: {}", ev.data);
    assert_eq!(
        ev.data["session_id"],
        session.id.as_str(),
        "payload: {}",
        ev.data
    );
    assert_eq!(
        ev.data["html"], "<html><body><p>demo</p></body></html>",
        "HTML 载荷完整不截断"
    );
    assert_eq!(ev.data["index"], 0);
    assert!(
        ev.data.get("kind").is_none(),
        "payload must be flattened: {}",
        ev.data
    );

    // WS push 侧：canvas 不走 tool_event——会话队列不得收到任何帧。
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(
        queue_rx.try_recv().is_err(),
        "canvas.open must not produce a WS push frame"
    );

    pump.abort();
}

// DeliverablesRegistered → SSE `deliverables` +
// WS push `deliverables`（必达通道——不入 chat_event_log 环，无 seq，
// 历史恢复走 chat_log 权威源；tool_event 通道不得被污染）。

#[tokio::test]
async fn deliverables_event_sse_and_ws_push() {
    let manager = SessionManager::with_default_timeout();
    let session = manager.create_session();
    let (queue, mut hi_rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    manager.set_send_queue(&session.id, Arc::new(queue));

    let event_hub = Arc::new(EventHub::new());
    // 订阅先于发事件（broadcast 无订阅者即丢）。
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    tx.send(AgentEvent::DeliverablesRegistered {
        session_key: format!("agent:main:session:{}", session.id),
        chat_id: format!("web:{}", session.id),
        files: vec![
            nemesis_types::agent::PresentedFile {
                path: "reports/daily.md".into(),
                title: "日报".into(),
                note: "今日汇总".into(),
            },
            nemesis_types::agent::PresentedFile {
                path: "out.png".into(),
                title: String::new(),
                note: String::new(),
            },
        ],
    })
    .unwrap();

    // SSE 侧：event_type = deliverables，files 原样 + session_id 注入
    // （session_key 末段），自定义载荷（无 kind/data 包装），不入
    // tool_event 通道。
    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(ev.event_type, "deliverables", "ev: {}", ev.data);
    assert_eq!(
        ev.data["session_id"],
        session.id.as_str(),
        "session_id must be injected from session_key tail: {}",
        ev.data
    );
    let files = ev.data["files"].as_array().expect("files array");
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["path"], "reports/daily.md");
    assert_eq!(files[0]["title"], "日报");
    assert_eq!(files[1]["note"], "");

    // WS push 侧：必达通道（hi lane）——交付物未落环，丢失不可补拉，
    // 走会阻塞的 send 而非可丢 lo 通道（与注释纪律一致）。
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), hi_rx.recv())
        .await
        .expect("timed out waiting for session frame")
        .expect("queue closed");
    let text = String::from_utf8(frame).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["type"], "push", "frame: {text}");
    assert_eq!(parsed["cmd"], "deliverables", "frame: {text}");
    assert_eq!(
        parsed["data"]["files"][0]["path"], "reports/daily.md",
        "frame: {text}"
    );
    assert_eq!(
        parsed["data"]["session_id"],
        session.id.as_str(),
        "session_id injected in frame too: {text}"
    );

    // 专支短路：tool_event 通道不得收到该事件（hub drain 只见 deliverables
    // 无 kind 包装断言顺带钉死展平形状）。
    assert!(
        ev.data.get("kind").is_none(),
        "payload must be flattened: {}",
        ev.data
    );
    while let Ok(extra) = hub_rx.try_recv() {
        assert_ne!(
            extra.event_type, "tool_event",
            "deliverables must not leak into the tool_event channel"
        );
    }

    pump.abort();
}

#[tokio::test]
async fn deliverables_event_non_web_chat_id_sse_only() {
    let manager = SessionManager::with_default_timeout();
    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    tx.send(AgentEvent::DeliverablesRegistered {
        session_key: "agent:main:session:cluster-s1".into(),
        chat_id: "cluster:node-b".into(),
        files: vec![nemesis_types::agent::PresentedFile {
            path: "r.md".into(),
            title: "R".into(),
            note: String::new(),
        }],
    })
    .unwrap();

    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(ev.event_type, "deliverables");
    // 非 web chat_id：不发 WS push；session_id 仍按 session_key 末段注入
    // （SSE 消费方按字段过滤）。
    assert_eq!(ev.data["session_id"], "cluster-s1");

    pump.abort();
}

// 子代理可见性：chat_id = 注册表 id（`subagent:{uuid}`
// 形态）的事件 → 查注册表取 parent_chat_id 投进父会话房间 + payload 补
// subagent_id；注册表 miss 维持「只进 hub」旧行为（上一测试覆盖）。

fn unique_subagent_id(tag: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    format!("subagent:pump-{tag}-{nanos}")
}

#[tokio::test]
async fn subagent_event_routed_to_parent_room_with_subagent_id() {
    let manager = SessionManager::with_default_timeout();
    let session = manager.create_session();
    let mut queue_rx = attach_fake_queue(&manager, &session.id);

    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    // 注册子代理任务：parent_chat_id 指向本测试连接的房间（marker id 防
    // 全局注册表并行串扰）。
    let id = unique_subagent_id("route");
    nemesis_agent::subagent_registry::global().begin(
        nemesis_agent::subagent_registry::SubagentBegin {
            id: id.clone(),
            parent_session_key: "agent:main:session:pumptest".into(),
            parent_chat_id: format!("web:{}", session.id),
            origin: "model_spawn".into(),
            agent_id: "t-agent".into(),
            task: "pump 路由测试".into(),
            role: String::new(),
            tools_profile: String::new(),
            depth: 1,
            background: true,
            loop_origin: "pumptest".into(),
            bg_task_id: None,
        },
    );

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    // 子代理形态事件：chat_id = 注册表 id（非 web: 前缀）。
    tx.send(AgentEvent::ToolStarted {
        session_key: id.clone(),
        chat_id: id.clone(),
        call_id: "cs1".into(),
        tool: "grep".into(),
        args_preview: "{}".into(),
    })
    .unwrap();

    // 父房间收到 push 帧，且带 subagent_id 注入。
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), queue_rx.recv())
        .await
        .expect("timed out waiting for parent room frame")
        .expect("queue closed");
    let text = String::from_utf8(frame).unwrap();
    assert!(text.contains("\"cmd\":\"tool_event\""), "frame: {text}");
    assert!(text.contains("\"tool\":\"grep\""), "frame: {text}");
    assert!(
        text.contains(&format!("\"subagent_id\":\"{id}\"")),
        "subagent_id must be injected: {text}"
    );

    // hub 同发（SSE 消费面同形，带 subagent_id）。
    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(ev.event_type, "tool_event");
    assert_eq!(ev.data["subagent_id"], id.as_str());

    pump.abort();
    // 收尾：任务置终态（全局表 marker 过滤约定下避免残留 running 行）。
    nemesis_agent::subagent_registry::global().finish(
        &id,
        nemesis_agent::subagent_registry::SubagentStatus::Done,
        Some(1),
        None,
        None,
    );
}

#[tokio::test]
async fn subagent_event_with_parent_room_gone_survives() {
    // parent_chat_id 指向不存在的房间 → broadcast Err，pump 必须吞掉继续。
    let manager = SessionManager::with_default_timeout();
    let event_hub = Arc::new(EventHub::new());

    let id = unique_subagent_id("ghost");
    nemesis_agent::subagent_registry::global().begin(
        nemesis_agent::subagent_registry::SubagentBegin {
            id: id.clone(),
            parent_session_key: "agent:main:session:pumptest".into(),
            parent_chat_id: "web:ghost-parent".into(),
            origin: "model_spawn".into(),
            agent_id: "t-agent".into(),
            task: "ghost 房间测试".into(),
            role: String::new(),
            tools_profile: String::new(),
            depth: 1,
            background: true,
            loop_origin: "pumptest".into(),
            bg_task_id: None,
        },
    );

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    tx.send(AgentEvent::ToolFinished {
        session_key: id.clone(),
        chat_id: id.clone(),
        call_id: "cf1".into(),
        tool: "exec".into(),
        duration_ms: 5,
        ok: true,
        result_preview: "ok".into(),
    })
    .unwrap();
    // 第二个事件能进 hub = pump 没被 ghost 房间投递错误杀死。
    tx.send(AgentEvent::ToolFinished {
        session_key: format!("{id}-2"),
        chat_id: format!("{id}-2"),
        call_id: "cf2".into(),
        tool: "exec".into(),
        duration_ms: 5,
        ok: true,
        result_preview: "ok".into(),
    })
    .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        !pump.is_finished(),
        "pump died on parent room broadcast error"
    );

    pump.abort();
    nemesis_agent::subagent_registry::global().finish(
        &id,
        nemesis_agent::subagent_registry::SubagentStatus::Done,
        Some(1),
        None,
        None,
    );
}

// SystemNotice（2026-11-19）：系统注入行（hook 提示词注入 / cron tick /
// 后台唤醒）→ `chat.receive` 帧（role=user + system_notice + seq 入环），
// 与用户回声臂同形状 + 通知条标记。专支短路：不进 tool_event/hub。

#[tokio::test]
async fn system_notice_becomes_receive_frame_with_ring_record() {
    let manager = SessionManager::with_default_timeout();
    let session = manager.create_session();
    let mut queue_rx = attach_fake_queue(&manager, &session.id);

    let event_hub = Arc::new(EventHub::new());
    // 订阅先于发事件：专支 `continue` 短路 → hub 不得收到任何事件。
    let mut hub_rx = event_hub.subscribe();

    // 会话键用独立 marker（环是进程级全局表，防并行测试串扰）。
    let session_key = format!("agent:main:session:notice-{}", session.id);
    let chat_id = format!("web:{}", session.id);

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    tx.send(AgentEvent::SystemNotice {
        session_key: session_key.clone(),
        chat_id: chat_id.clone(),
        content: "hook 注入：现在几点了".into(),
        kind: "system".into(),
        cron_job_id: Some("job-9".into()),
    })
    .unwrap();

    // WS 侧：receive 帧（非 push），载荷带 role/user + system_notice +
    // cron_job_id + session_id 注入 + seq。
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), queue_rx.recv())
        .await
        .expect("timed out waiting for notice frame")
        .expect("queue closed");
    let text = String::from_utf8(frame).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["type"], "message", "frame: {text}");
    assert_eq!(parsed["module"], "chat", "frame: {text}");
    assert_eq!(parsed["cmd"], "receive", "frame: {text}");
    let payload = &parsed["data"];
    assert_eq!(payload["role"], "user", "frame: {text}");
    assert_eq!(payload["content"], "hook 注入：现在几点了", "frame: {text}");
    assert_eq!(payload["system_notice"], "system", "frame: {text}");
    assert_eq!(payload["cron_job_id"], "job-9", "frame: {text}");
    assert_eq!(
        payload["session_id"],
        format!("notice-{}", session.id),
        "session_id must be injected from session_key tail: {text}"
    );
    let seq = payload["seq"].as_u64().expect("seq must be numeric");
    assert!(seq > 0, "seq must be ring-assigned: {text}");

    // 环侧：chat.sync 同键可重放（session_key 键空间，与用户回声臂一致）。
    let (events, gap) = crate::chat_event_log::replay_after(&session_key, 0);
    assert!(!gap, "fresh key must not report gap");
    let row = events
        .iter()
        .find(|e| e.seq == seq)
        .expect("notice row must be replayable from the ring");
    assert_eq!(row.role, "user");
    assert_eq!(row.content, "hook 注入：现在几点了");

    // 专支短路：hub（SSE 面）不得收到该事件。
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(
        hub_rx.try_recv().is_err(),
        "SystemNotice must not leak into the SSE hub (WS-only, mirrors echo arm)"
    );

    pump.abort();
}

#[tokio::test]
async fn system_notice_without_cron_and_im_key_records_ring_only() {
    let manager = SessionManager::with_default_timeout();
    let event_hub = Arc::new(EventHub::new());

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    // 非 web chat_id（IM 形态）：不广播任何房间；环照常记录（键 = session_key）。
    let session_key = "telegram:42:main".to_string();
    tx.send(AgentEvent::SystemNotice {
        session_key: session_key.clone(),
        chat_id: "telegram:42".into(),
        content: "后台唤醒".into(),
        kind: "system".into(),
        cron_job_id: None,
    })
    .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(!pump.is_finished(), "pump must survive non-web notice");

    let (events, gap) = crate::chat_event_log::replay_after(&session_key, 0);
    assert!(!gap);
    let row = events
        .iter()
        .find(|e| e.content == "后台唤醒")
        .expect("IM notice row must still land in the ring");
    assert_eq!(row.role, "user");

    pump.abort();
}

// BUG-20261117-073：session_key 末段提取（旧 rsplit(':').next()）只对
// dashboard 形态 `agent:main:session:{sid}` 正确；IM/集群通道键（matrix
// room_id 含冒号、cluster_rpc 复合键）的尾段是通道数据（room 服务器名、
// node/chat 段），可与用户自选会话 id 撞名 → canvas/交付物/工具卡跨会话
// 串桶。修复后非 dashboard 键一律不注入 session_id（前端按字段缺席忽略）。

#[tokio::test]
async fn im_session_key_injects_no_session_id() {
    let manager = SessionManager::with_default_timeout();
    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    // matrix room_id 形态 session_key（含冒号，尾段 = 服务器名）。
    tx.send(AgentEvent::ToolFinished {
        session_key: "!abc:matrix.example.org".into(),
        chat_id: "!abc:matrix.example.org".into(),
        call_id: "c73".into(),
        tool: "exec".into(),
        duration_ms: 1,
        ok: true,
        result_preview: "done".into(),
    })
    .unwrap();

    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(ev.event_type, "tool_event");
    assert!(
        ev.data
            .get("data")
            .and_then(|d| d.get("session_id"))
            .is_none(),
        "IM session_key must not inject a session_id (tail is channel data): {}",
        ev.data
    );

    pump.abort();
}

#[tokio::test]
async fn cluster_rpc_session_key_injects_no_session_id() {
    let manager = SessionManager::with_default_timeout();
    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    // cluster_rpc 复合键（`{node}/{chat}` 尾段，用户可控 node 名可含任意段）。
    tx.send(AgentEvent::ToolFinished {
        session_key: "cluster_rpc:node-a/42".into(),
        chat_id: "cluster_rpc:node-a/42".into(),
        call_id: "c74".into(),
        tool: "exec".into(),
        duration_ms: 1,
        ok: true,
        result_preview: "done".into(),
    })
    .unwrap();

    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert!(
        ev.data
            .get("data")
            .and_then(|d| d.get("session_id"))
            .is_none(),
        "cluster session_key must not inject a session_id: {}",
        ev.data
    );

    pump.abort();
}

#[tokio::test]
async fn dashboard_session_key_still_injects_session_id() {
    let manager = SessionManager::with_default_timeout();
    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    // dashboard 形态回归锁：注入行为与修复前逐字节一致。
    tx.send(AgentEvent::ToolFinished {
        session_key: "agent:main:session:s73".into(),
        chat_id: "web:s73".into(),
        call_id: "c75".into(),
        tool: "exec".into(),
        duration_ms: 1,
        ok: true,
        result_preview: "done".into(),
    })
    .unwrap();

    let ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for hub event")
        .expect("hub closed");
    assert_eq!(
        ev.data["data"]["session_id"], "s73",
        "dashboard session_key must keep injecting: {}",
        ev.data
    );

    pump.abort();
}

// B47（2026-12-04）：LlmRequestStarted 仅服务 WASM observer 事件泵，web
// 事件泵显式 continue 忽略——不得发 WS 帧、不得进 SSE hub、不得污染
// chat_event_log 补拉环。
#[tokio::test]
async fn llm_request_started_is_ignored_by_web_pump() {
    let manager = SessionManager::with_default_timeout();
    let session = manager.create_session();
    let mut queue_rx = attach_fake_queue(&manager, &session.id);

    let event_hub = Arc::new(EventHub::new());
    let mut hub_rx = event_hub.subscribe();

    let session_key = format!("agent:main:session:llmreq-{}", session.id);
    let chat_id = format!("web:{}", session.id);

    let (tx, rx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let pump = tokio::spawn(pump_agent_events(rx, Arc::new(manager), event_hub.clone()));

    tx.send(AgentEvent::LlmRequestStarted {
        session_key: session_key.clone(),
        chat_id: chat_id.clone(),
        model: "glm-5.3-flash".into(),
        message_count: 10,
        tool_count: 12,
        round: 1,
    })
    .unwrap();

    // 追发一条正常事件当屏障，确认泵已处理完前一条 LlmRequestStarted。
    tx.send(AgentEvent::ToolStarted {
        session_key: session_key.clone(),
        chat_id,
        call_id: "c-barrier".into(),
        tool: "read_file".into(),
        args_preview: "{}".into(),
    })
    .unwrap();

    // WS 侧首帧必须是屏障 ToolStarted（绝无 LlmRequestStarted）。
    let frame = tokio::time::timeout(std::time::Duration::from_secs(5), queue_rx.recv())
        .await
        .expect("timed out waiting for barrier WS frame")
        .expect("queue closed");
    let text = String::from_utf8(frame).unwrap();
    assert!(
        text.contains("ToolStarted") && !text.contains("LlmRequestStarted"),
        "LlmRequestStarted must not be sent over WS: {text}"
    );

    // SSE hub 侧首条也必须是屏障 ToolStarted。
    let hub_ev = tokio::time::timeout(std::time::Duration::from_secs(5), hub_rx.recv())
        .await
        .expect("timed out waiting for barrier hub event")
        .expect("hub closed");
    assert_eq!(
        hub_ev.data["kind"], "ToolStarted",
        "LlmRequestStarted must not enter SSE hub: {}",
        hub_ev.data
    );

    // chat_event_log 环中仅应出现屏障事件，不得落 LlmRequestStarted。
    let (ring, gap) = crate::chat_event_log::replay_after(&session_key, 0);
    assert!(!gap);
    assert_eq!(
        ring.len(),
        1,
        "only barrier tool event should enter ring: {ring:?}"
    );
    assert!(
        !ring.iter().any(|e| e.content.contains("LlmRequestStarted")),
        "LlmRequestStarted must not enter chat_event_log ring"
    );

    pump.abort();
}
