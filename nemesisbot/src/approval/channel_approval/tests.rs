// (b)：IM 通道审批卡测试。
//
// 覆盖面：
// ① 回执语法 `parse_reply`——approve/deny 双动词、非回执消息不匹配、
//    空 id / 带空格 id 拒绝；
// ② 审批卡渲染 `render_card`——编号/操作/目标/批复指令齐全；
// ③ 组合分流 `CompositeApprovalManager`——web 与空上下文走默认管理器
//    （现状不变），IM 通道走通道管理器；
// ④ 端到端往返（真 MessageBus）：ctx ask → 卡片出站 → watcher 收回执
//    → 裁决回传（approved）+ 结果通知；
// ⑤ 超时自动拒绝：无回执等满 timeout → Ok(denied) + 超时通知出站。
//
// 阻塞等待用 `block_in_place`，要求多线程 runtime——测试一律
// `#[tokio::test(flavor = "multi_thread")]`。

use super::*;
use nemesis_types::agent::{AgentEvent, ApprovalResponder};
use nemesis_types::channel::InboundMessage;
use std::sync::Arc;
use std::time::Duration;

// ---------------------------------------------------------------------------
// ① 回执语法
// ---------------------------------------------------------------------------

#[test]
fn parse_reply_approve_and_deny() {
    assert_eq!(
        parse_reply("/approve ab12cd34"),
        Some(("approve", "ab12cd34"))
    );
    assert_eq!(
        parse_reply("  /deny  ab12cd34 "),
        Some(("deny", "ab12cd34"))
    );
    assert_eq!(parse_reply("同意 ab12cd34"), None);
    assert_eq!(parse_reply("/approve"), None);
    assert_eq!(parse_reply("/approve ab cd"), None);
    assert_eq!(parse_reply("帮我批准一下"), None);
}

// ---------------------------------------------------------------------------
// ② 审批卡渲染
// ---------------------------------------------------------------------------

#[test]
fn render_card_contains_all_fields() {
    let card = ChannelApprovalManager::render_card(
        "ab12cd34",
        "file_write",
        "/etc/hosts",
        "HIGH",
        "policy: outside workspace",
        300,
    );
    assert!(card.contains("编号: ab12cd34"));
    assert!(card.contains("操作: file_write"));
    assert!(card.contains("目标: /etc/hosts"));
    assert!(card.contains("风险: HIGH"));
    // 自解释三字段（感知层）：why 用 reason 原文、impact 按 op 推导、
    // reject_note 固定口径——与 web_approval::approval_card_fields 同源。
    assert!(card.contains("为什么: policy: outside workspace"));
    assert!(card.contains("影响: 将写入/修改文件系统：/etc/hosts"));
    assert!(card.contains("拒绝后果: 拒绝后本动作不执行"));
    assert!(card.contains("/approve ab12cd34"));
    assert!(card.contains("/deny ab12cd34"));
    assert!(card.contains("300 秒"));
}

// ---------------------------------------------------------------------------
// ③ 组合分流
// ---------------------------------------------------------------------------

/// 记录调用的默认管理器 mock。
#[derive(Default)]
struct RecordingMock {
    calls: std::sync::atomic::AtomicUsize,
}

impl ApprovalManager for RecordingMock {
    fn is_running(&self) -> bool {
        true
    }
    fn request_approval_sync(
        &self,
        _request_id: &str,
        _operation: &str,
        _target: &str,
        _risk_level: &str,
        _reason: &str,
        _timeout_secs: u64,
    ) -> Result<ApprovalVerdict, String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(ApprovalVerdict::approved())
    }
}

fn ctx_of(channel: &str, chat: &str) -> ApprovalContext {
    ApprovalContext {
        channel: channel.to_string(),
        chat_id: chat.to_string(),
        sender_id: "u1".to_string(),
        session_key: String::new(),
        root_session_key: String::new(),
        tool_args: serde_json::Value::Null,
        batch_id: String::new(),
    }
}

#[test]
fn composite_routes_web_and_empty_to_default() {
    let mock = Arc::new(RecordingMock::default());
    let bus = Arc::new(MessageBus::new());
    let composite =
        CompositeApprovalManager::new(mock.clone(), Arc::new(ChannelApprovalManager::new(bus)));

    // web 通道 → 默认。
    let v = composite
        .request_approval_sync_ctx("r1", "op", "t", "HIGH", "why", 5, &ctx_of("web", "c1"))
        .unwrap();
    assert!(v.approved);
    // 无 channel → 默认。
    composite
        .request_approval_sync_ctx("r2", "op", "t", "HIGH", "why", 5, &ctx_of("", "c1"))
        .unwrap();
    // 无 chat → 默认。
    composite
        .request_approval_sync_ctx("r3", "op", "t", "HIGH", "why", 5, &ctx_of("telegram", ""))
        .unwrap();
    assert_eq!(mock.calls.load(std::sync::atomic::Ordering::SeqCst), 3);
}

/// （机制加固）：cluster 通道 ask → 默认管理器（本节点
/// Dashboard 卡）+ 看板注记观察者触发，**不走通道卡片**（"cluster" 通道
/// 无出站投递面，旧路径卡静默丢弃、ask 无声等满超时）。
#[test]
fn composite_routes_cluster_to_default_and_fires_board_notifier() {
    let mock = Arc::new(RecordingMock::default());
    let bus = Arc::new(MessageBus::new());
    let composite = CompositeApprovalManager::new(
        mock.clone(),
        Arc::new(ChannelApprovalManager::new(bus.clone())),
    );
    let notices = Arc::new(std::sync::Mutex::new(Vec::<BoardAskNotice>::new()));
    let sink = notices.clone();
    composite.set_board_notifier(Arc::new(move |n: &BoardAskNotice| {
        sink.lock().unwrap().push(n.clone());
    }));

    // cluster 上下文 → 立即返回（默认管理器同步批准）而非挂满超时。
    let v = composite
        .request_approval_sync_ctx(
            "req-cluster-1",
            "file_write",
            "/tmp/x",
            "HIGH",
            "board task ask",
            5,
            &ctx_of("cluster", "cluster_rpc:node-x/board:21"),
        )
        .unwrap();
    assert!(v.approved, "cluster ask 必须即时走默认管理器（非通道超时）");
    assert_eq!(mock.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let got = notices.lock().unwrap();
    assert_eq!(got.len(), 1, "观察者恰好触发一次");
    assert_eq!(got[0].request_id, "req-cluster-1");
    assert_eq!(got[0].operation, "file_write");
    assert_eq!(got[0].target, "/tmp/x");
    assert_eq!(got[0].chat_id, "cluster_rpc:node-x/board:21");
    assert_eq!(got[0].timeout_secs, 5);

    // 未安装观察者时 cluster ask 仍走默认（不炸、不通知）。
    let bare =
        CompositeApprovalManager::new(mock.clone(), Arc::new(ChannelApprovalManager::new(bus)));
    bare.request_approval_sync_ctx("r4", "op", "t", "HIGH", "why", 5, &ctx_of("cluster", "c"))
        .unwrap();
    assert_eq!(mock.calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

/// publish 审批卡不可见根修：flow publish 的 connector invoke
/// 用合成通道名 `flow-engine`（不在 ChannelManager allowed 白名单），旧
/// 路由把卡片发往无投递面的通道 = 静默丢弃、ask 无声等满超时（journal
/// 实证三卡 broker='channel'， cluster 同族）。注入出站白名单后：
/// 合成通道名 → 默认管理器（Dashboard 卡，approval.respond 可达）；在册
/// IM 通道照旧走通道卡片。未注入 = 维持旧语义（既有测试覆盖）。
#[test]
fn composite_routes_unregistered_synth_channel_to_default_when_whitelist_armed() {
    let mock = Arc::new(RecordingMock::default());
    let bus = Arc::new(MessageBus::new());
    let composite =
        CompositeApprovalManager::new(mock.clone(), Arc::new(ChannelApprovalManager::new(bus)));

    // 注入出站白名单（web + telegram 在册；flow-engine 合成名不在）。
    composite.set_outbound_channels(vec!["web".to_string(), "telegram".to_string()]);

    // 合成通道名 → 默认管理器即时裁决（Dashboard 卡面，非通道超时）。
    let v = composite
        .request_approval_sync_ctx(
            "r-flow",
            "file_write",
            "/tmp/x",
            "HIGH",
            "flow publish create_pull ask",
            5,
            &ctx_of("flow-engine", "flow-engine"),
        )
        .unwrap();
    assert!(
        v.approved,
        "合成通道名 ask 必须即时走默认管理器（Dashboard 卡）"
    );
    assert_eq!(mock.calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // 在册 IM 通道仍走通道卡片（默认管理器不被触达；1s 超时自动拒兜底）。
    let v2 = composite
        .request_approval_sync_ctx(
            "r-tg",
            "file_write",
            "/tmp/x",
            "HIGH",
            "im ask",
            1,
            &ctx_of("telegram", "chat-9"),
        )
        .unwrap();
    assert!(!v2.approved, "在册 IM 通道仍走通道卡片（1s 超时自动拒）");
    assert_eq!(
        mock.calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "默认管理器未被 IM ask 触达"
    );
}

// ---------------------------------------------------------------------------
// ③b ApprovalContext 生产链路透传（2026-12-05 根修回归锁）
//
// 缺陷形态：组合层对默认管理器调的是无 ctx 的 `request_approval_sync`——
// 默认管理器（Dashboard 卡）虽早已消费 ApprovalContext，经组合层到达的
// 恒是空 ctx：会话键空（任务粒度规则无作用域可写 / 续执行补裁回灌
// 退化纯记账）、tool_args 空（差异预览永不产出）、batch_id 空（并行批
// 不聚合）。gateway 生产路径 auditor 槽恒为组合管理器 → 上述能力在主
// 路径全量失效（单测直测 WebApprovalManager 绕过了组合层，一直不可见）。
// ---------------------------------------------------------------------------

/// 只 override `_ctx` 形态的默认管理器 mock：组合层若调了无 ctx 旧方法，
/// `ctx_calls` 不增而 `legacy_calls` 增——修复前的缺陷形态直接可断言。
#[derive(Default)]
struct CtxRecordingMock {
    ctx_calls: std::sync::Mutex<Vec<ApprovalContext>>,
    legacy_calls: std::sync::atomic::AtomicUsize,
}

impl ApprovalManager for CtxRecordingMock {
    fn is_running(&self) -> bool {
        true
    }
    fn request_approval_sync(
        &self,
        _request_id: &str,
        _operation: &str,
        _target: &str,
        _risk_level: &str,
        _reason: &str,
        _timeout_secs: u64,
    ) -> Result<ApprovalVerdict, String> {
        self.legacy_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(ApprovalVerdict::approved())
    }
    fn request_approval_sync_ctx(
        &self,
        _request_id: &str,
        _operation: &str,
        _target: &str,
        _risk_level: &str,
        _reason: &str,
        _timeout_secs: u64,
        ctx: &ApprovalContext,
    ) -> Result<ApprovalVerdict, String> {
        self.ctx_calls.lock().unwrap().push(ctx.clone());
        Ok(ApprovalVerdict::approved())
    }
}

/// 字段全非空的 ctx（会话键/工具入参/批号都在场——任一字段被丢即可见）。
fn rich_ctx(channel: &str, chat: &str) -> ApprovalContext {
    ApprovalContext {
        channel: channel.to_string(),
        chat_id: chat.to_string(),
        sender_id: "u1".to_string(),
        session_key: "agent:main:session:ctx-fwd".to_string(),
        root_session_key: String::new(),
        tool_args: serde_json::json!({ "command": "cargo test -p x", "cwd": "C:/proj" }),
        batch_id: "batch-ctx-fwd".to_string(),
    }
}

fn assert_same_ctx(got: &ApprovalContext, want: &ApprovalContext, label: &str) {
    assert_eq!(got.channel, want.channel, "{label}: channel");
    assert_eq!(got.chat_id, want.chat_id, "{label}: chat_id");
    assert_eq!(got.sender_id, want.sender_id, "{label}: sender_id");
    assert_eq!(got.session_key, want.session_key, "{label}: session_key");
    assert_eq!(got.tool_args, want.tool_args, "{label}: tool_args");
    assert_eq!(got.batch_id, want.batch_id, "{label}: batch_id");
}

/// 落默认管理器的四类通道（web / 空 channel / 空 chat / 白名单外的合成
/// 通道名）：ctx 必须以 `_ctx` 形态**逐字段完整**到达默认管理器。
#[test]
fn composite_forwards_full_ctx_to_default_for_web_and_synth_channels() {
    let mock = Arc::new(CtxRecordingMock::default());
    let bus = Arc::new(MessageBus::new());
    let composite =
        CompositeApprovalManager::new(mock.clone(), Arc::new(ChannelApprovalManager::new(bus)));
    composite.set_outbound_channels(vec!["web".to_string(), "telegram".to_string()]);

    let cases = [
        ("web", "chat-web"),
        ("", "chat-nochan"),
        ("telegram", ""),
        ("flow-engine", "flow-engine"),
    ];
    for (channel, chat) in cases {
        let ctx = rich_ctx(channel, chat);
        composite
            .request_approval_sync_ctx(
                "r",
                "process_exec",
                "cargo test -p x",
                "HIGH",
                "why",
                5,
                &ctx,
            )
            .unwrap();
        let calls = mock.ctx_calls.lock().unwrap();
        let got = calls
            .last()
            .unwrap_or_else(|| panic!("channel={channel:?} 未以 ctx 形态到达默认管理器"));
        assert_same_ctx(got, &ctx, &format!("channel={channel:?}"));
    }
    assert_eq!(mock.ctx_calls.lock().unwrap().len(), cases.len());
    assert_eq!(
        mock.legacy_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "组合层不得对默认管理器调无 ctx 形态"
    );
}

/// cluster 分支同源：看板注记照常触发（带 chat_id），且默认管理器收到
/// 完整 ctx（worker 会话键 = 任务粒度规则的作用域来源）。
#[test]
fn composite_cluster_branch_forwards_ctx_and_fires_board_notifier() {
    let mock = Arc::new(CtxRecordingMock::default());
    let bus = Arc::new(MessageBus::new());
    let composite =
        CompositeApprovalManager::new(mock.clone(), Arc::new(ChannelApprovalManager::new(bus)));
    let notices = Arc::new(std::sync::Mutex::new(Vec::<BoardAskNotice>::new()));
    let sink = notices.clone();
    composite.set_board_notifier(Arc::new(move |n: &BoardAskNotice| {
        sink.lock().unwrap().push(n.clone());
    }));

    let ctx = rich_ctx("cluster", "cluster_rpc:node-x/board:21");
    let v = composite
        .request_approval_sync_ctx(
            "req-cluster-ctx",
            "file_write",
            "/tmp/x",
            "HIGH",
            "ask",
            5,
            &ctx,
        )
        .unwrap();
    assert!(v.approved);
    {
        let calls = mock.ctx_calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_same_ctx(&calls[0], &ctx, "cluster");
    }
    assert_eq!(
        mock.legacy_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    let got = notices.lock().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].chat_id, "cluster_rpc:node-x/board:21");
}

/// 在册 IM 通道：ctx 完整送达**通道管理器**（默认管理器零触达）——修复
/// 只改默认管理器分支，通道卡片路由不变。
#[tokio::test(flavor = "multi_thread")]
async fn composite_im_branch_still_routes_ctx_to_channel_card_only() {
    let mock = Arc::new(CtxRecordingMock::default());
    let bus = Arc::new(MessageBus::new());
    let composite = Arc::new(CompositeApprovalManager::new(
        mock.clone(),
        Arc::new(ChannelApprovalManager::new(bus.clone())),
    ));
    composite.set_outbound_channels(vec!["web".to_string(), "telegram".to_string()]);

    // 通道出站订阅：审批卡必须带完整 target 上总线（ctx 路由成立的旁证）。
    let mut out = bus.subscribe_outbound();

    let c = composite.clone();
    let ctx = rich_ctx("telegram", "chat-im-9");
    let handle = tokio::task::spawn_blocking(move || {
        c.request_approval_sync_ctx(
            "req-im-ctx",
            "file_write",
            "/tmp/im-target.txt",
            "HIGH",
            "policy",
            1,
            &ctx,
        )
    });

    // 卡片出站（1s 后超时自动拒，不依赖回执）。
    let card = tokio::time::timeout(Duration::from_secs(5), out.recv())
        .await
        .expect("审批卡出站")
        .expect("outbound channel open");
    assert!(
        card.content.contains("/tmp/im-target.txt"),
        "通道卡片带 target：{}",
        card.content
    );
    let v = handle.await.unwrap().unwrap();
    assert!(!v.approved, "IM 卡无回执 → 超时自动拒");
    assert!(
        mock.ctx_calls.lock().unwrap().is_empty(),
        "默认管理器零触达"
    );
    assert_eq!(
        mock.legacy_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
}

/// 生产形态回归锁：默认管理器 = 真 WebApprovalManager，经组合层发起的
/// web ask → ApprovalRequested 事件与 pending 卡带会话键 / 差异预览 /
/// 批号（修复前三者恒空：会话键 ""、无 preview、无 batch_id）。
#[tokio::test]
async fn composite_web_card_carries_session_key_preview_and_batch_through_real_default() {
    let (btx, mut brx) = tokio::sync::broadcast::channel::<AgentEvent>(16);
    let web = Arc::new(crate::approval::web_approval::WebApprovalManager::new(
        Some(btx),
        None,
        None,
    ));
    let composite = Arc::new(CompositeApprovalManager::new(
        web.clone(),
        Arc::new(ChannelApprovalManager::new(Arc::new(MessageBus::new()))),
    ));
    composite.set_outbound_channels(vec!["web".to_string()]);

    let (tx, rx) = std::sync::mpsc::channel();
    // 进度屏障（BUG-20261218-020）：裁决 mpsc 唤醒 requester 与 Resolved
    // 广播是两条独立通路——requester 线程可跑在 Resolved 广播之前，把
    // 下一张的 ApprovalRequested 抢进本张的 Resolved 槽位（CI Linux shard
    // 两次实录；红/红/绿三采样确认非确定性）。逐张放行：测试侧消费完
    // 整一轮（Requested→卡→respond→verdict→Resolved）才放下一张，时序
    // 从「赌调度」变「串行协议」。生产顺序不改：先送达后广播是可用性
    // 优先，本测试曾用 sleep 造红是诊断临时臂（已移除）。
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let c = composite.clone();
    std::thread::spawn(move || {
        for id in ["req-cx-1", "req-cx-2"] {
            if go_rx.recv().is_err() {
                return; // 测试侧已放弃（panic 传播），不再发卡
            }
            let ctx = ApprovalContext {
                channel: "web".to_string(),
                chat_id: "legacy".to_string(),
                sender_id: "web-user".to_string(),
                session_key: "agent:main:session:legacy".to_string(),
                root_session_key: String::new(),
                tool_args: serde_json::json!({
                    "command": format!("cargo test -p {id}"),
                    "cwd": "C:/proj",
                }),
                batch_id: "batch-cx".to_string(),
            };
            let _ = tx.send(c.request_approval_sync_ctx(
                id,
                "process_exec",
                &format!("cargo test -p {id}"),
                "HIGH",
                "rule: exec-test",
                300,
                &ctx,
            ));
        }
    });

    // 逐张：放行 → 事件到达 → 字段断言 → 批准放行（Resolved 消费完才
    // 发下一张）。
    for id in ["req-cx-1", "req-cx-2"] {
        go_tx.send(()).unwrap();
        let ev = tokio::time::timeout(Duration::from_secs(5), brx.recv())
            .await
            .expect("ApprovalRequested 事件")
            .expect("broadcast channel open");
        let payload = serde_json::to_value(&ev).unwrap();
        assert_eq!(payload["kind"], "ApprovalRequested", "{payload}");
        assert_eq!(payload["data"]["request_id"], id);
        assert_eq!(
            payload["data"]["session_key"], "agent:main:session:legacy",
            "会话键必须经组合层到达事件：{payload}"
        );
        assert_eq!(payload["data"]["chat_id"], "legacy");
        assert_eq!(payload["data"]["batch_id"], "batch-cx");
        assert_eq!(payload["data"]["preview_format"], "text");
        let preview = payload["data"]["preview"].as_str().expect("preview 在场");
        assert!(preview.contains(id), "预览带命令现场：{preview}");

        let card = web
            .pending()
            .into_iter()
            .find(|c| c["request_id"] == id)
            .expect("pending 卡可见");
        assert_eq!(card["session_key"], "agent:main:session:legacy");
        assert_eq!(card["chat_id"], "legacy");
        assert_eq!(card["batch_id"], "batch-cx");

        assert!(web.respond(id, true, false, false, None).unwrap());
        let v = rx.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        assert!(v.approved);
        // 同通道紧随其后的裁决事件（下一轮循环不误读成卡事件）。
        let resolved = tokio::time::timeout(Duration::from_secs(5), brx.recv())
            .await
            .expect("ApprovalResolved 事件")
            .expect("broadcast channel open");
        let resolved = serde_json::to_value(&resolved).unwrap();
        assert_eq!(resolved["kind"], "ApprovalResolved");
        assert_eq!(resolved["data"]["request_id"], id);
        assert_eq!(resolved["data"]["decision"], "approved");
    }
}

// ---------------------------------------------------------------------------
// ④/⑤ 端到端往返 + 超时（真 MessageBus）
// ---------------------------------------------------------------------------

fn inbound(channel: &str, chat: &str, content: &str) -> InboundMessage {
    InboundMessage::user_ingress(
        channel.to_string(),
        "user-1".to_string(),
        chat.to_string(),
        content.to_string(),
    )
}

/// 轮询出站广播直到拿到下一条（测试用，30s 兜底超时）。
/// 30s 而非 5s：全量 nemesisbot 并行测试（630s 级满载）抢 CPU 时，
/// watcher spawn → inbound 路由 → outbound 广播链路实测会超 5s（
/// flake 加到 5s 后全量仍命中一次，watcher_rejects_cross_chat_reply
/// panic 在本函数窗口）；隔离复跑 6/6 绿确认为负载时序非逻辑回归。
async fn next_outbound(
    rx: &mut tokio::sync::broadcast::Receiver<OutboundMessage>,
) -> OutboundMessage {
    loop {
        match tokio::time::timeout(Duration::from_secs(30), rx.recv()).await {
            Ok(Ok(msg)) => return msg,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            _ => panic!("expected outbound message within 30s"),
        }
    }
}

const CTX_IM: fn() -> ApprovalContext = || ctx_of("telegram", "chat-9");

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn channel_card_roundtrip_approve() {
    let bus = Arc::new(MessageBus::new());
    let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
    mgr.spawn_watcher();
    let mut out_rx = bus.subscribe_outbound();

    // 阻塞 ask 放独立线程（block_in_place 需在 runtime worker 内——线程里
    // 直接 recv 更简单）。
    let mgr_for_ask = mgr.clone();
    let ask = std::thread::spawn(move || {
        mgr_for_ask
            .request_approval_sync_ctx(
                "req-uuid-ab12cd34",
                "file_write",
                "/tmp/x",
                "HIGH",
                "test reason",
                // 120s 而非 30s：全量并行满载下 std::thread 调度 + watcher
                // 轮询可能慢于 30s（全量 flake，ask 超时自动拒绝
                // 打穿 approved 断言）；本测试断言批复回传路径，不是超时
                // 拒绝，放宽只影响失败时的等待时长。
                120,
                &CTX_IM(),
            )
            .unwrap()
    });

    // 卡片出站（通道 + 对话正确）。
    let card = next_outbound(&mut out_rx).await;
    assert_eq!(card.channel, "telegram");
    assert_eq!(card.chat_id, "chat-9");
    // 编号 = request_id 前 8 位。
    assert!(card.content.contains("编号: req-uuid"));
    let id_line = card
        .content
        .lines()
        .find(|l| l.starts_with("编号: "))
        .expect("card has id line");
    let id = id_line["编号: ".len()..].trim().to_string();

    // 用户同通道同对话批复 → watcher 裁决 + 结果通知。
    bus.publish_inbound(inbound("telegram", "chat-9", &format!("/approve {id}")));
    let verdict = ask.join().unwrap();
    assert!(verdict.approved);

    let notice = next_outbound(&mut out_rx).await;
    assert!(notice.content.contains(&id));
    assert!(notice.content.contains("已批准"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn channel_card_timeout_denies_and_notifies() {
    let bus = Arc::new(MessageBus::new());
    let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
    let mut out_rx = bus.subscribe_outbound();

    let mgr_for_ask = mgr.clone();
    let ask = std::thread::spawn(move || {
        mgr_for_ask
            .request_approval_sync_ctx(
                "req-uuid-9988aabb",
                "process_exec",
                "rm -rf /",
                "CRITICAL",
                "test timeout",
                1, // 1s 超时
                &CTX_IM(),
            )
            .unwrap()
    });

    // 卡片先出站；超时后裁决=拒绝 + 超时通知。
    let card = next_outbound(&mut out_rx).await;
    assert!(card.content.contains("编号: "));
    let verdict = ask.join().unwrap();
    assert!(!verdict.approved);

    let notice = next_outbound(&mut out_rx).await;
    assert!(notice.content.contains("超时"));
    assert!(notice.content.contains("已自动拒绝"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watcher_rejects_cross_chat_reply() {
    let bus = Arc::new(MessageBus::new());
    let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
    mgr.spawn_watcher();
    let mut out_rx = bus.subscribe_outbound();

    let mgr_for_ask = mgr.clone();
    let ask = std::thread::spawn(move || {
        mgr_for_ask
            .request_approval_sync_ctx(
                "req-uuid-11223344",
                "file_write",
                "/tmp/x",
                "HIGH",
                "test",
                // 120s 而非 30s：与 roundtrip 同理（全量满载下
                // 5s 出站窗口 flake 后全家族统一加宽）；本测试断言 /deny
                // 裁决路径，不是超时拒绝，放宽只影响失败时的等待时长。
                120,
                &CTX_IM(),
            )
            .unwrap()
    });

    let card = next_outbound(&mut out_rx).await;
    let id_line = card
        .content
        .lines()
        .find(|l| l.starts_with("编号: "))
        .expect("card has id line");
    let id = id_line["编号: ".len()..].trim().to_string();

    // 别的对话批复 → watcher 回诚实警告，裁决不受影响。
    bus.publish_inbound(inbound("telegram", "chat-OTHER", &format!("/approve {id}")));
    let warn = next_outbound(&mut out_rx).await;
    assert_eq!(warn.chat_id, "chat-OTHER");
    assert!(warn.content.contains("不属于本对话"));

    // 原对话批复仍有效。
    bus.publish_inbound(inbound("telegram", "chat-9", &format!("/deny {id}")));
    let verdict = ask.join().unwrap();
    assert!(!verdict.approved);
}

// ---------------------------------------------------------------------------
// ⑥ 订阅先于 spawn 的竞态回归（全量三次复发根修）
// ---------------------------------------------------------------------------

// 回执在 watcher 首次 poll 前发布必须仍被处理。旧实现订阅在任务内进行：
// `tokio::spawn` 只入队、订阅等首次 poll 才生效，窗口期发布的 /approve 对
// 尚不存在的订阅者被 broadcast 直接丢弃（bus warn `no inbound receivers`），
// ask 等满超时被误拒——加宽超时窗口无解（消息根本没进 watcher）。修后：
// 先订阅（回执进 broadcast 缓冲）→ 发布回执 → 再启动主循环 → 缓冲回执被
// 处理、裁决送达。接收者在 send 前创建即必达，broadcast 语义保证确定性。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approve_published_before_watcher_first_poll_is_delivered() {
    let bus = Arc::new(MessageBus::new());
    let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
    let mut out_rx = bus.subscribe_outbound();

    // 先订阅：此刻起回执只进缓冲，不依赖 watcher 何时被 poll。
    let rx = mgr.subscribe_inbound();

    let mgr_for_ask = mgr.clone();
    let ask = std::thread::spawn(move || {
        mgr_for_ask
            .request_approval_sync_ctx(
                "req-uuid-cc33dd44",
                "file_write",
                "/tmp/x",
                "HIGH",
                "pre-subscribe race",
                30,
                &CTX_IM(),
            )
            .unwrap()
    });

    let card = next_outbound(&mut out_rx).await;
    let id_line = card
        .content
        .lines()
        .find(|l| l.starts_with("编号: "))
        .expect("card has id line");
    let id = id_line["编号: ".len()..].trim().to_string();

    // watcher 尚未启动：此刻发布回执（旧实现在等价时序下永久丢弃此消息）。
    bus.publish_inbound(inbound("telegram", "chat-9", &format!("/approve {id}")));

    // 再启动主循环——缓冲中的回执必须被处理。
    tokio::spawn(mgr.clone().watcher_with_rx(rx));

    let verdict = ask.join().unwrap();
    assert!(verdict.approved);
    let notice = next_outbound(&mut out_rx).await;
    assert!(notice.content.contains(&id));
    assert!(notice.content.contains("已批准"));
}

// ---------------------------------------------------------------------------
// ⑦ Lagged 容错（审查）
// ---------------------------------------------------------------------------

// 旧实现 `while let Ok(msg) = rx.recv().await` 把 `Lagged` 当通道终结：缓冲
// 冲掉未消费消息的瞬间 watcher 永久退出，此后所有 `/approve` 无人消费，审批
// 全部等满超时误拒。修后 Lagged 记 warn 继续，仅 Closed 退出。容量 1 的 bus
// 确定性触发 Lagged：订阅后不启动 watcher、连发 3 条噪声（容量 1 只留最后
// 1 条，seq 缺口 ≥2）→ watcher 首次 recv 必得 Lagged，随后的 /approve 仍须
// 被裁决。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watcher_survives_inbound_lag_and_keeps_resolving() {
    let bus = Arc::new(MessageBus::with_capacity(1));
    let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
    let mut out_rx = bus.subscribe_outbound();

    // 先订阅（接收者在 send 前创建即必达进缓冲），此刻不启动主循环。
    let rx = mgr.subscribe_inbound();

    let mgr_for_ask = mgr.clone();
    let ask = std::thread::spawn(move || {
        mgr_for_ask
            .request_approval_sync_ctx(
                "req-uuid-l4g00001",
                "file_write",
                "/tmp/x",
                "HIGH",
                "lag regression",
                120,
                &CTX_IM(),
            )
            .unwrap()
    });

    let card = next_outbound(&mut out_rx).await;
    let id_line = card
        .content
        .lines()
        .find(|l| l.starts_with("编号: "))
        .expect("card has id line");
    let id = id_line["编号: ".len()..].trim().to_string();

    // 3 条噪声冲爆容量 1 的缓冲（旧实现在 watcher 启动后第一条 recv 即
    // Lagged 退出）。
    for i in 0..3 {
        bus.publish_inbound(inbound("telegram", "chat-9", &format!("noise-{i}")));
    }

    // 启动主循环：容量 1 下 /approve 已覆盖最后一条噪声，首次 recv 必得
    // Lagged（旧实现在此退出 → /approve 无人消费 → ask 超时误拒），继续后
    // 下一条 recv 直接拿到 /approve 并正常裁决。
    bus.publish_inbound(inbound("telegram", "chat-9", &format!("/approve {id}")));
    tokio::spawn(mgr.clone().watcher_with_rx(rx));

    let verdict = ask.join().unwrap();
    assert!(
        verdict.approved,
        "watcher must survive lag and resolve the reply"
    );
    let notice = next_outbound(&mut out_rx).await;
    assert!(notice.content.contains(&id));
    assert!(notice.content.contains("已批准"));
}

// ---------------------------------------------------------------------------
// wave4 追加（coverage）：残余臂——诚实 Err 双入口、组合分流 IM 臂 +
// 无上下文臂 + is_running、编号冲突加长环、watcher「未找到」与
// 「等待方已弃等」竞态兜底、runtime 内 block_in_place 等待臂。
// （pending 锁中毒臂与 Closed 退出臂不可从公共面触达：前者需毒化
// Mutex，后者 watcher 自持 Arc<Self> → bus 恒存活。）
// ---------------------------------------------------------------------------

/// 卡片「编号: 」行提取。
fn extract_id(card: &str) -> String {
    card.lines()
        .find(|l| l.starts_with("编号: "))
        .map(|l| l["编号: ".len()..].trim().to_string())
        .expect("card has id line")
}

/// 无来源上下文的 ask 落到通道管理器 = 编程错误信号 → 诚实 Err。
#[test]
fn channel_request_without_ctx_is_honest_error() {
    let bus = Arc::new(MessageBus::new());
    let mgr = ChannelApprovalManager::new(bus);
    let err = mgr
        .request_approval_sync("req-x", "op", "t", "HIGH", "why", 5)
        .expect_err("no-ctx ask must be rejected honestly");
    assert!(err.contains("requires origin context"), "err: {err}");
}

/// 空 chat_id 的上下文无法寻址对话 → 诚实 Err，且早退在挂表/发卡之前。
#[test]
fn channel_request_empty_chat_id_is_error() {
    let bus = Arc::new(MessageBus::new());
    let mut out_rx = bus.subscribe_outbound();
    let mgr = ChannelApprovalManager::new(bus);
    let err = mgr
        .request_approval_sync_ctx(
            "req-y",
            "op",
            "t",
            "HIGH",
            "why",
            5,
            &ctx_of("telegram", ""),
        )
        .expect_err("empty chat_id must be rejected");
    assert!(err.contains("empty chat_id"), "err: {err}");
    assert!(
        out_rx.try_recv().is_err(),
        "早退必须发生在发卡之前，不得有出站"
    );
}

/// 组合管理器残余臂：is_running 委托、无上下文 ask → 默认管理器、
/// IM 上下文 → 通道卡片全链（默认管理器不得被 IM 请求触达）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn composite_routes_im_to_channel_and_no_ctx_to_default() {
    let bus = Arc::new(MessageBus::new());
    let mock = Arc::new(RecordingMock::default());
    let channel = Arc::new(ChannelApprovalManager::new(bus.clone()));
    let composite = Arc::new(CompositeApprovalManager::new(mock.clone(), channel.clone()));
    assert!(composite.is_running(), "composite delegates is_running");

    // 无上下文 ask → 默认管理器（现状不变）。
    composite
        .request_approval_sync("r0", "op", "t", "HIGH", "why", 5)
        .unwrap();
    assert_eq!(mock.calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    // IM 上下文 → 通道卡片全链。
    channel.spawn_watcher();
    let mut out_rx = bus.subscribe_outbound();
    let c = composite.clone();
    let ask = std::thread::spawn(move || {
        c.request_approval_sync_ctx(
            "req-uuid-im515151",
            "file_write",
            "/tmp/x",
            "HIGH",
            "via composite",
            120,
            &CTX_IM(),
        )
        .unwrap()
    });
    let card = next_outbound(&mut out_rx).await;
    assert_eq!(card.channel, "telegram");
    let id = extract_id(&card.content);
    bus.publish_inbound(inbound("telegram", "chat-9", &format!("/approve {id}")));
    let v = ask.join().unwrap();
    assert!(v.approved);
    assert_eq!(
        mock.calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "IM 上下文不得漏到默认管理器"
    );
}

/// 编号冲突 → 逐级加长：第一条挂表后，同 8 位前缀的第二条请求自动换用
/// 全量 request_id 当编号，两条互不干扰、各自可批复。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn id_collision_lengthens_short_id() {
    let bus = Arc::new(MessageBus::new());
    let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
    mgr.spawn_watcher();
    let mut out_rx = bus.subscribe_outbound();

    let m1 = mgr.clone();
    let ask1 = std::thread::spawn(move || {
        m1.request_approval_sync_ctx("collide-aaaa", "op", "t", "HIGH", "first", 120, &CTX_IM())
            .unwrap()
    });
    let card1 = next_outbound(&mut out_rx).await;
    let id1 = extract_id(&card1.content);
    assert_eq!(id1, "collide-", "首请求取 request_id 前 8 位");

    // 第二条同前缀（第一条已挂表——卡片晚于挂表发出）：8 位候选撞车 →
    // 加长到 request_id 全量（长度 12）。
    let m2 = mgr.clone();
    let ask2 = std::thread::spawn(move || {
        m2.request_approval_sync_ctx("collide-bbbb", "op", "t", "HIGH", "second", 120, &CTX_IM())
            .unwrap()
    });
    let card2 = next_outbound(&mut out_rx).await;
    let id2 = extract_id(&card2.content);
    assert_ne!(id1, id2, "撞车必须换编号");
    assert_eq!(id2, "collide-bbbb", "加长后用 request_id 全量");

    bus.publish_inbound(inbound("telegram", "chat-9", &format!("/approve {id1}")));
    bus.publish_inbound(inbound("telegram", "chat-9", &format!("/approve {id2}")));
    assert!(ask1.join().unwrap().approved);
    assert!(ask2.join().unwrap().approved);
}

/// 未知编号回执 → watcher 回「未找到」通知（可能已超时或已处理）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watcher_unknown_id_gets_not_found_notice() {
    let bus = Arc::new(MessageBus::new());
    let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
    mgr.spawn_watcher();
    let mut out_rx = bus.subscribe_outbound();

    bus.publish_inbound(inbound("telegram", "chat-9", "/approve deadbeef"));
    let notice = next_outbound(&mut out_rx).await;
    assert_eq!(notice.channel, "telegram");
    assert_eq!(notice.chat_id, "chat-9");
    assert!(
        notice.content.contains("未找到待审批请求 deadbeef"),
        "notice: {}",
        notice.content
    );
}

/// BUG-20261205-005 回归锚：在飞审批收到**全量 request_id** 回执
/// （用户从日志抄全 id 而非卡上短编号）→ 必须给「仍在等待批复 + 短编号
/// 指引」诚实通知，不得误走重启补裁路径——stale 抢记会让审计记批准、
/// 真 ask 超时静默拒（审计与结果背离）。随后短编号回执照常裁决。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watcher_full_id_reply_to_live_ask_gets_short_id_guidance() {
    let bus = Arc::new(MessageBus::new());
    let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
    mgr.spawn_watcher();
    let mut out_rx = bus.subscribe_outbound();

    // 生产形态：request_id = 前缀-{uuid}（带连字符）；短编号 = 前 8 字符
    // "limit-55"（同样带连字符——旧闸侧字符集假设即栽在这类形态上）。
    let full_id = "limit-550e8400-e29b-41d4-a716-446655440000";
    let mgr_for_ask = mgr.clone();
    let ask = std::thread::spawn(move || {
        mgr_for_ask
            .request_approval_sync_ctx(
                full_id,
                "file_write",
                "/tmp/x",
                "HIGH",
                "full-id guidance test",
                120,
                &CTX_IM(),
            )
            .unwrap()
    });

    let card = next_outbound(&mut out_rx).await;
    let id_line = card
        .content
        .lines()
        .find(|l| l.starts_with("编号: "))
        .expect("card has id line");
    assert_eq!(id_line["编号: ".len()..].trim(), "limit-55");

    // 全量 id 回执（map 键是短编号 → get miss → 修复前误入 stale 路径）。
    bus.publish_inbound(inbound(
        "telegram",
        "chat-9",
        &format!("/approve {full_id}"),
    ));
    let notice = next_outbound(&mut out_rx).await;
    assert!(
        notice.content.contains("仍在等待批复"),
        "须给在飞指引，实际: {}",
        notice.content
    );
    assert!(
        notice.content.contains("limit-55"),
        "须指回卡上短编号，实际: {}",
        notice.content
    );
    assert!(
        !notice.content.contains("重启前请求") && !notice.content.contains("未找到"),
        "不得误标重启补裁/未找到，实际: {}",
        notice.content
    );

    // ask 未被误拒（在飞保持）→ 短编号回执照常裁决。
    bus.publish_inbound(inbound("telegram", "chat-9", "/approve limit-55"));
    let verdict = ask.join().unwrap();
    assert!(verdict.approved);
}

/// 等待方已弃等（超时摘牌前回执已到）的竞态兜底：tx.send Err → watcher
/// 静默 continue，不回执通知（摘牌归超时方）。直挂一个接收端已丢弃的
/// pending（测试子模块可触私有结构）确定性命中该臂。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn watcher_silently_skips_when_waiter_already_gave_up() {
    let bus = Arc::new(MessageBus::new());
    let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
    mgr.spawn_watcher();
    let mut out_rx = bus.subscribe_outbound();

    let (tx, rx) = mpsc::channel::<ApprovalVerdict>();
    drop(rx);
    mgr.pending.lock().unwrap().insert(
        "deadc0de".to_string(),
        ChannelPendingEntry {
            channel: "telegram".to_string(),
            chat_id: "chat-9".to_string(),
            sender_id: "u1".to_string(),
            request_id: "deadc0de-full".to_string(),
            created_at: std::time::Instant::now(),
            tx,
        },
    );
    bus.publish_inbound(inbound("telegram", "chat-9", "/approve deadc0de"));
    let res = tokio::time::timeout(Duration::from_millis(700), out_rx.recv()).await;
    assert!(
        res.is_err(),
        "弃等竞态不得回执通知，got {:?}",
        res.map(|r| r.map(|m| m.content))
    );
}

/// runtime 上下文内直接 ask → Handle::try_current() 命中 → block_in_place
/// 等待臂：阻塞 ask 占住当前 worker，watcher + 解析任务在其余 worker 上
/// 完成裁决回路。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_inside_runtime_uses_block_in_place_and_resolves() {
    let bus = Arc::new(MessageBus::new());
    let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
    mgr.spawn_watcher();
    let mut out_rx = bus.subscribe_outbound();

    // 解析任务：等卡片 → 原对话批准。
    let bus_for_resolver = bus.clone();
    let resolver = tokio::spawn(async move {
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(30), out_rx.recv())
                .await
                .expect("card within 30s")
                .expect("outbound ok");
            if let Some(line) = msg.content.lines().find(|l| l.starts_with("编号: ")) {
                let id = line["编号: ".len()..].trim().to_string();
                bus_for_resolver.publish_inbound(inbound(
                    "telegram",
                    "chat-9",
                    &format!("/approve {id}"),
                ));
                return;
            }
        }
    });

    let verdict = mgr
        .request_approval_sync_ctx(
            "req-inplace-01",
            "file_write",
            "/tmp/x",
            "HIGH",
            "in-runtime",
            30,
            &CTX_IM(),
        )
        .unwrap();
    assert!(verdict.approved);
    resolver.await.unwrap();
}

// ===========================================================================
// wave5 batch-2：watcher 对非裁决消息（噪声）的静默
// 跳过臂——publish 一条无 /approve //deny 前缀的普通入站消息，watcher 不得
// 产出任何出站、不得摘任何牌。
// ===========================================================================

mod w5b2 {
    use super::*; // inbound / ChannelApprovalManager / MessageBus / Arc / Duration 同源

    /// 噪声消息 → parse_reply None → continue 臂：无出站、无 panic。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn w5_watcher_ignores_non_reply_noise() {
        let bus = Arc::new(MessageBus::new());
        let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
        mgr.spawn_watcher();
        let mut out_rx = bus.subscribe_outbound();

        // 普通 chatter（无审批动词）→ watcher 静默跳过。
        bus.publish_inbound(inbound("telegram", "chat-9", "今天天气不错"));
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(out_rx.try_recv().is_err(), "噪声不得触发任何出站卡片/通知");
    }
}

// ===========================================================================
// 统一任务层：审批台账（tasks.db approvals 表）——重启补裁
// ===========================================================================

mod journal {
    use super::*; // inbound / ChannelApprovalManager / MessageBus / Arc / Duration 同源

    fn journal_at(
        path: &std::path::Path,
    ) -> std::sync::Arc<dyn nemesis_types::approval_journal::ApprovalJournal> {
        let db = nemesis_taskstore::TaskDb::open(path).expect("open tasks.db");
        std::sync::Arc::new(nemesis_taskstore::SqliteApprovalJournal::from_db(db))
    }

    /// 重启补裁全链：台账 pending（重启前）→ 重开库 + 新 manager → IM 回执
    /// watcher map-miss → 台账裁决落账恰好一次 + 「仅记账留痕」回执；二次
    /// 回执 find_pending miss → 诚实「未找到」（不二次生效）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_reply_after_restart_decides_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("tasks.db");

        // 「重启前」：记账入口直录 pending（无活 ask 线程；内存 pending 随
        // mgr drop 消失）。
        {
            let mgr = ChannelApprovalManager::new(Arc::new(MessageBus::new()));
            mgr.set_journal(journal_at(&db_path));
            mgr.journal_record_pending(
                "req-stale-uuid-0001",
                "req-stal",
                &ctx_of("telegram", "chat-9"),
                "file_write",
                "/tmp/x",
                "HIGH",
                "test reason",
                300,
            );
            // drop = 进程死亡。
        }

        // 「重启后」：新进程从盘上重开 tasks.db（真重开验证落盘耐久）。
        let bus = Arc::new(MessageBus::new());
        let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
        mgr.set_journal(journal_at(&db_path));
        mgr.spawn_watcher();
        let mut out_rx = bus.subscribe_outbound();

        // 同对话回执 → 补裁生效（诚实告知仅记账、原操作已失效）。
        bus.publish_inbound(inbound("telegram", "chat-9", "/approve req-stal"));
        let notice = next_outbound(&mut out_rx).await;
        assert!(
            notice.content.contains("仅记账留痕"),
            "notice: {}",
            notice.content
        );
        // 台账终态 approved + decided_by=im 回执人。
        let e = mgr.journal().unwrap().entry("req-stale-uuid-0001").unwrap();
        assert_eq!(e.status, nemesis_types::approval_journal::status::APPROVED);
        assert_eq!(e.decided_by.as_deref(), Some("im:user-1"));

        // 二次回执 → find_pending miss → 「未找到」（不二次生效）。
        bus.publish_inbound(inbound("telegram", "chat-9", "/approve req-stal"));
        let notice2 = next_outbound(&mut out_rx).await;
        assert!(
            notice2.content.contains("未找到"),
            "notice2: {}",
            notice2.content
        );
    }

    /// （三方复评）：`journal_record_decision` 契约——首次裁决
    /// 赢得状态转移（true），撞上已记账裁决（如超时先落 EXPIRED）返回
    /// false。调用方（watcher 决策臂/超时臂）按 false 拦截败方送裁决与
    /// 通知；台账终态不被败方覆盖。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn journal_record_decision_won_flag_contract() {
        let dir = tempfile::tempdir().unwrap();
        let bus = Arc::new(MessageBus::new());
        let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
        mgr.set_journal(journal_at(&dir.path().join("tasks.db")));

        // 活 pending：首次裁决 = 赢（true）。
        mgr.journal_record_pending(
            "req-race-uuid-1",
            "req-race",
            &ctx_of("telegram", "chat-9"),
            "file_write",
            "/tmp/x",
            "HIGH",
            "test reason",
            300,
        );
        assert!(
            mgr.journal_record_decision("req-race-uuid-1", true, "im:user-1"),
            "fresh pending 上的首次裁决必须赢得状态转移"
        );
        let e = mgr.journal().unwrap().entry("req-race-uuid-1").unwrap();
        assert_eq!(e.status, nemesis_types::approval_journal::status::APPROVED);

        // 超时先记账 EXPIRED 的 pending：回执后到 = 败方（false），台账终态
        // 保持 EXPIRED 不被覆盖。
        mgr.journal_record_pending(
            "req-race-uuid-2",
            "req-rac2",
            &ctx_of("telegram", "chat-9"),
            "file_write",
            "/tmp/y",
            "HIGH",
            "test reason",
            300,
        );
        mgr.journal()
            .unwrap()
            .record_decision(
                "req-race-uuid-2",
                nemesis_types::approval_journal::ApprovalDecision::Expired,
                Some("审批超时自动拒绝"),
                "timeout",
            )
            .unwrap();
        assert!(
            !mgr.journal_record_decision("req-race-uuid-2", true, "im:user-1"),
            "超时已抢先记账时回执必须是败方（won=false）"
        );
        let e = mgr.journal().unwrap().entry("req-race-uuid-2").unwrap();
        assert_eq!(e.status, nemesis_types::approval_journal::status::EXPIRED);
        assert_eq!(e.decided_by.as_deref(), Some("timeout"));
    }

    /// 异对话回执 → 「不属于本对话」，台账原样 pending（不越权补裁）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_reply_from_other_chat_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let bus = Arc::new(MessageBus::new());
        let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
        mgr.set_journal(journal_at(&dir.path().join("tasks.db")));
        mgr.journal_record_pending(
            "req-other-uuid-1",
            "req-othe",
            &ctx_of("telegram", "chat-9"),
            "file_write",
            "/tmp/x",
            "HIGH",
            "r",
            300,
        );
        mgr.spawn_watcher();
        let mut out_rx = bus.subscribe_outbound();

        bus.publish_inbound(inbound("telegram", "chat-OTHER", "/approve req-othe"));
        let notice = next_outbound(&mut out_rx).await;
        assert!(
            notice.content.contains("不属于本对话"),
            "notice: {}",
            notice.content
        );
        // 台账仍 pending（未被越权裁决）。
        let e = mgr.journal().unwrap().entry("req-other-uuid-1").unwrap();
        assert_eq!(e.status, nemesis_types::approval_journal::status::PENDING);
    }

    /// 只闸 decided_by="timeout" 的记账（超时臂的 Expired 落账）；回执侧
    /// 的 `im:{sender}` 直通。底层真 SQLite——条件更新语义不被 mock 掉。
    struct TimeoutGateJournal {
        inner: std::sync::Arc<dyn nemesis_types::approval_journal::ApprovalJournal>,
        gate: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        in_gate: std::sync::atomic::AtomicUsize,
    }

    impl TimeoutGateJournal {
        fn new(
            inner: std::sync::Arc<dyn nemesis_types::approval_journal::ApprovalJournal>,
        ) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                inner,
                gate: std::sync::Arc::new((
                    std::sync::Mutex::new(false),
                    std::sync::Condvar::new(),
                )),
                in_gate: std::sync::atomic::AtomicUsize::new(0),
            })
        }

        fn open_gate(&self) {
            let (m, cv) = &*self.gate;
            let mut open = m.lock().unwrap();
            *open = true;
            cv.notify_all();
        }

        fn wait_in_gate(&self) {
            for _ in 0..500 {
                if self.in_gate.load(std::sync::atomic::Ordering::SeqCst) >= 1 {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("timeout record never entered the gate");
        }

        fn park(&self) {
            let (m, cv) = &*self.gate;
            let mut open = m.lock().unwrap();
            self.in_gate
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            while !*open {
                open = cv.wait(open).unwrap();
            }
            self.in_gate
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl nemesis_types::approval_journal::ApprovalJournal for TimeoutGateJournal {
        fn record_pending(
            &self,
            entry: &nemesis_types::approval_journal::ApprovalJournalEntry,
        ) -> Result<(), String> {
            self.inner.record_pending(entry)
        }
        fn record_decision(
            &self,
            id: &str,
            decision: nemesis_types::approval_journal::ApprovalDecision,
            note: Option<&str>,
            decided_by: &str,
        ) -> Result<bool, String> {
            if decided_by == "timeout" {
                self.park();
            }
            self.inner.record_decision(id, decision, note, decided_by)
        }
        fn entry(
            &self,
            id: &str,
        ) -> Result<nemesis_types::approval_journal::ApprovalJournalEntry, String> {
            self.inner.entry(id)
        }
        fn pending_entries(&self) -> Vec<nemesis_types::approval_journal::ApprovalJournalEntry> {
            self.inner.pending_entries()
        }
        fn find_pending(
            &self,
            id_or_short: &str,
        ) -> Option<nemesis_types::approval_journal::ApprovalJournalEntry> {
            self.inner.find_pending(id_or_short)
        }
    }

    /// BUG-20261127-025 回归（channel 同族，web 管理器同款重排）：超时臂
    /// 旧序「先出册后记账」在 [出册→记账] 间隙放进迟到的 IM 回执——watcher
    /// map.get 落 None → 误走 respond_stale_im →「重启前请求，原操作已失效」
    /// 虚假回执、批准不执行。修复 = 先记 Expired 后出册：闸住 timeout 记账
    /// 制造窗口，窗口内回执必须走 live 路径（map 条目在场）赢台账竞速，
    /// 裁决真实生效（宽限收回），回执话术是「操作继续」而非「重启前请求」。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn late_reply_in_timeout_record_window_stays_live() {
        let dir = tempfile::tempdir().unwrap();
        let sqlite = journal_at(&dir.path().join("tasks.db"));
        let gated = TimeoutGateJournal::new(sqlite.clone());

        let bus = Arc::new(MessageBus::new());
        let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
        mgr.set_journal(gated.clone());
        mgr.spawn_watcher();
        let mut out_rx = bus.subscribe_outbound();

        // ask 线程（1s 超时；独立线程，不依赖 block_in_place 调度）。
        let (vtx, vrx) = std::sync::mpsc::channel();
        let m2 = mgr.clone();
        let ctx = CTX_IM();
        std::thread::spawn(move || {
            let r = m2.request_approval_sync_ctx(
                "req-window-im-0001",
                "file_write",
                "/tmp/x",
                "HIGH",
                "window",
                1,
                &ctx,
            );
            let _ = vtx.send(r);
        });

        // 收卡片拿短编号。
        let card = next_outbound(&mut out_rx).await;
        let short_id = card
            .content
            .lines()
            .find_map(|l| l.strip_prefix("编号: ").map(str::trim))
            .expect("card carries 编号 line")
            .to_string();

        // 1s 超时到期 → 超时臂卡进 Expired 记账闸（修复后此刻尚未出册）。
        tokio::time::sleep(Duration::from_millis(1300)).await;
        gated.wait_in_gate();

        // 窗口内迟到的 IM 回执：watcher 必须走 live 路径（map 条目在场），
        // 台账竞速赢（timeout 记账仍在闸内、SQL 写未发生）→ 裁决送达。
        bus.publish_inbound(inbound(
            "telegram",
            "chat-9",
            &format!("/approve {short_id}"),
        ));

        // 等 live 回执出现（= watcher 已完成台账记账与裁决送达）再放行，
        // 保证「回执先记、超时后记」的确定次序。
        let ack = next_outbound(&mut out_rx).await;
        assert!(
            ack.content.contains("已批准") && ack.content.contains("操作继续"),
            "live ack expected, got: {}",
            ack.content
        );

        // 放行超时臂记账 → 条件更新败方（Ok(false)）→ 宽限收回在途裁决。
        gated.open_gate();
        let v = vrx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert!(v.approved, "迟到的真实批准必须生效，得到: {v:?}");

        // 台账终态：live 用户裁决（im:user-1），不是 stale 补裁叙事。
        let e = sqlite.entry("req-window-im-0001").unwrap();
        assert_eq!(e.status, nemesis_types::approval_journal::status::APPROVED);
        assert_eq!(e.decided_by.as_deref(), Some("im:user-1"));
        assert!(
            !ack.content.contains("重启前请求"),
            "stale narrative must not appear: {}",
            ack.content
        );
    }

    /// 只闸**首次** IM 回执记账的一次性闸（decided_by 以 `im:` 开头且 armed
    /// 未耗尽才 park；timeout 记账与后续 im 记账直通）。底层真 SQLite。
    struct ReplyGateJournal {
        inner: std::sync::Arc<dyn nemesis_types::approval_journal::ApprovalJournal>,
        gate: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        in_gate: std::sync::atomic::AtomicUsize,
        armed: std::sync::atomic::AtomicBool,
    }

    impl ReplyGateJournal {
        fn new(
            inner: std::sync::Arc<dyn nemesis_types::approval_journal::ApprovalJournal>,
        ) -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self {
                inner,
                gate: std::sync::Arc::new((
                    std::sync::Mutex::new(false),
                    std::sync::Condvar::new(),
                )),
                in_gate: std::sync::atomic::AtomicUsize::new(0),
                armed: std::sync::atomic::AtomicBool::new(true),
            })
        }

        fn open_gate(&self) {
            let (m, cv) = &*self.gate;
            let mut open = m.lock().unwrap();
            *open = true;
            cv.notify_all();
        }

        fn wait_in_gate(&self) {
            for _ in 0..500 {
                if self.in_gate.load(std::sync::atomic::Ordering::SeqCst) >= 1 {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("im decision never entered the gate");
        }

        fn park(&self) {
            let (m, cv) = &*self.gate;
            let mut open = m.lock().unwrap();
            self.in_gate
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            while !*open {
                open = cv.wait(open).unwrap();
            }
            self.in_gate
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl nemesis_types::approval_journal::ApprovalJournal for ReplyGateJournal {
        fn record_pending(
            &self,
            entry: &nemesis_types::approval_journal::ApprovalJournalEntry,
        ) -> Result<(), String> {
            self.inner.record_pending(entry)
        }
        fn record_decision(
            &self,
            id: &str,
            decision: nemesis_types::approval_journal::ApprovalDecision,
            note: Option<&str>,
            decided_by: &str,
        ) -> Result<bool, String> {
            if decided_by.starts_with("im:")
                && self.armed.swap(false, std::sync::atomic::Ordering::SeqCst)
            {
                self.park();
            }
            self.inner.record_decision(id, decision, note, decided_by)
        }
        fn entry(
            &self,
            id: &str,
        ) -> Result<nemesis_types::approval_journal::ApprovalJournalEntry, String> {
            self.inner.entry(id)
        }
        fn pending_entries(&self) -> Vec<nemesis_types::approval_journal::ApprovalJournalEntry> {
            self.inner.pending_entries()
        }
        fn find_pending(
            &self,
            id_or_short: &str,
        ) -> Option<nemesis_types::approval_journal::ApprovalJournalEntry> {
            self.inner.find_pending(id_or_short)
        }
    }

    /// BUG-20261129-050 回归：watcher live 路径旧实现**持 pending 锁跨台账
    /// IO**——首个回执的 `journal_record_decision` 卡进慢闸时锁不释放，新
    /// IM ask 的注册（pending.lock）被冻结，卡片无法出站（活性缺陷：慢
    /// tasks.db 写冻结全部审批卡注册/出册/超时出册/estop 清理；违反同文件
    /// respond_stale_im 文档「锁外执行」不变量）。修复 = 锁内只做快照分流，
    /// 台账 IO 在锁外。断言：回执 #1 卡闸期间，ask #2 的卡片必须在闸未开时
    /// 到达（旧实现此断言失败——ask #2 阻塞在 pending.lock 上）；开闸后
    /// 两笔裁决照常落账送达。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slow_im_decision_record_does_not_freeze_pending_registration() {
        let dir = tempfile::tempdir().unwrap();
        let sqlite = journal_at(&dir.path().join("tasks.db"));
        let gated = ReplyGateJournal::new(sqlite.clone());

        let bus = Arc::new(MessageBus::new());
        let mgr = Arc::new(ChannelApprovalManager::new(bus.clone()));
        mgr.set_journal(gated.clone());
        mgr.spawn_watcher();
        let mut out_rx = bus.subscribe_outbound();

        // ask #1（120s 超时；独立线程）。
        let (vtx1, vrx1) = std::sync::mpsc::channel();
        let m1 = mgr.clone();
        let ctx = CTX_IM();
        std::thread::spawn(move || {
            let r = m1.request_approval_sync_ctx(
                "req-gate-uuid-0001",
                "file_write",
                "/tmp/x",
                "HIGH",
                "gate",
                120,
                &ctx,
            );
            let _ = vtx1.send(r);
        });
        let card1 = next_outbound(&mut out_rx).await;
        let id1 = card1
            .content
            .lines()
            .find_map(|l| l.strip_prefix("编号: ").map(str::trim))
            .expect("card1 carries 编号 line")
            .to_string();

        // 回执 #1 → watcher 锁外记账，卡进一次性闸（此刻 pending 锁必须已释放）。
        bus.publish_inbound(inbound("telegram", "chat-9", &format!("/approve {id1}")));
        gated.wait_in_gate();

        // ask #2：注册（pending.lock）不得被卡在闸里的记账冻结。修复前此
        // publish 永不到来（ask #2 阻塞在锁上），15s 有界断言失败。
        let (vtx2, vrx2) = std::sync::mpsc::channel();
        let m2 = mgr.clone();
        std::thread::spawn(move || {
            let r = m2.request_approval_sync_ctx(
                "req-gate-uuid-0002",
                "process_exec",
                "/tmp/y",
                "HIGH",
                "gate2",
                120,
                &CTX_IM(),
            );
            let _ = vtx2.send(r);
        });
        let card2 = tokio::time::timeout(Duration::from_secs(15), next_outbound(&mut out_rx))
            .await
            .expect("闸未开时第二张审批卡必须已送达（旧实现被 pending 锁冻结）");
        let id2 = card2
            .content
            .lines()
            .find_map(|l| l.strip_prefix("编号: ").map(str::trim))
            .expect("card2 carries 编号 line")
            .to_string();
        assert_ne!(id1, id2, "短号冲突必须逐级加长，两卡编号不得相同");

        // 开闸 → 回执 #1 记账完成 → 裁决送达 ask #1 + ack 出站。
        gated.open_gate();
        let ack1 = next_outbound(&mut out_rx).await;
        assert!(
            ack1.content.contains("已批准") && ack1.content.contains("操作继续"),
            "ack1: {}",
            ack1.content
        );

        // 回执 #2（闸已耗尽，直通）→ ask #2 照常裁决。
        bus.publish_inbound(inbound("telegram", "chat-9", &format!("/approve {id2}")));
        let ack2 = next_outbound(&mut out_rx).await;
        assert!(
            ack2.content.contains("已批准") && ack2.content.contains("操作继续"),
            "ack2: {}",
            ack2.content
        );

        // 两笔裁决真实生效 + 台账双 APPROVED（im:user-1）。
        assert!(
            vrx1.recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap()
                .approved
        );
        assert!(
            vrx2.recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap()
                .approved
        );
        for rid in ["req-gate-uuid-0001", "req-gate-uuid-0002"] {
            let e = sqlite.entry(rid).unwrap();
            assert_eq!(
                e.status,
                nemesis_types::approval_journal::status::APPROVED,
                "{rid}"
            );
            assert_eq!(e.decided_by.as_deref(), Some("im:user-1"), "{rid}");
        }
    }
}

// ---------------------------------------------------------------------------
// 短号推导字符边界硬化（横向同族：web 侧 RemoteAskRegistry::register
// 对 worker 上行输入实锤 panic；本管理器 request_id 现为自生成
// prefix-{uuid} 不可达，防御性对齐同款公式）。
// ---------------------------------------------------------------------------

#[test]
fn request_approval_sync_ctx_rejects_empty_request_id() {
    // 修复前：`8usize.min(0).max(1)` = 1 → `&""[..1]` panic。现空 id 在
    // 短号推导前诚实拒绝（与 empty chat_id guard 同风格）。
    let mgr = ChannelApprovalManager::new(Arc::new(MessageBus::new()));
    let ctx = ApprovalContext {
        chat_id: "chat-1".into(),
        ..Default::default()
    };
    let err = mgr
        .request_approval_sync_ctx("", "process_exec", "target", "HIGH", "reason", 1, &ctx)
        .unwrap_err();
    assert!(err.contains("empty request_id"), "got: {err}");
}

#[test]
fn request_approval_sync_ctx_short_id_survives_multibyte_request_id() {
    // 纵深防御：非 ASCII request_id（未来对端形态）不得在短号推导 panic。
    // 卡发送无通道消费方——用短超时走超时拒绝臂，验证只盯「不 panic 且
    // 返回 denied」。
    let mgr = ChannelApprovalManager::new(Arc::new(MessageBus::new()));
    let ctx = ApprovalContext {
        chat_id: "chat-1".into(),
        ..Default::default()
    };
    let verdict = mgr
        .request_approval_sync_ctx(
            "审批请求甲乙丙丁戊己很长的一串多字节标识",
            "process_exec",
            "target",
            "HIGH",
            "reason",
            1,
            &ctx,
        )
        .expect("多字节 id 不得 panic");
    assert!(!verdict.approved, "无回执超时 = 拒绝");
}
