//! alert 模块测试：规则路由 / cooldown / budget+digest / jsonl 落盘 /
//! 出口派发。静态注册表 → 每用例开头 `reset_for_tests()` + `configure`
//! 最小配置（与其他静态注册表模块同一测试纪律）。

use super::*;
use nemesis_config::eval_rules::Condition;
use std::sync::atomic::{AtomicUsize, Ordering};

/// 进程级 HUB 的测试串行锁（background_registry 同款纪律，2026-11-20）：
/// HUB 是静态注册表，reset_for_tests/configure 在并行测试线程上互相冲掉
/// 对方装配（实录：6 用例并行互踩假红，计数 1 vs 3）。每个用例首行持锁。
/// 本体 = alert::HUB_TEST_LOCK（2026-12-05 起提升到生产模块，baseline
/// tests 的 jsonl 断言用例与本模块共用同一把锁）。
use super::HUB_TEST_LOCK as TEST_LOCK;

fn cond(field: &str, op: &str, value: serde_json::Value) -> Condition {
    Condition {
        field: field.to_string(),
        op: op.to_string(),
        value,
    }
}

fn rule(id: &str, conds: Vec<Condition>) -> AlertRuleConfig {
    AlertRuleConfig {
        id: id.to_string(),
        when: conds,
        actions: vec!["alert".to_string()],
    }
}

fn minimal_cfg(rules: Vec<AlertRuleConfig>) -> SecurityAlertsConfig {
    SecurityAlertsConfig {
        enabled: true,
        webhooks: Vec::new(),
        cooldown_secs: 0,
        budget_per_min: 0,
        rules,
    }
}

fn capture_outlet(counter: Arc<AtomicUsize>) -> Arc<dyn Fn(&SecurityAlertEvent) + Send + Sync> {
    Arc::new(move |_e: &SecurityAlertEvent| {
        counter.fetch_add(1, Ordering::SeqCst);
    })
}

// ---------------------------------------------------------------------------
// 规则路由
// ---------------------------------------------------------------------------

#[test]
fn builtin_routes_all_levels_when_no_rules() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let cfg = minimal_cfg(Vec::new());
    configure(&cfg, std::env::temp_dir().join("alert-test-builtin"));
    // 批2 扩级：内置规则全量——critical/high/medium(warn)/low 都命中
    // （出厂不按级别吞事件；2026-12-04 拦截处置闭环，原「仅 critical」
    // 会吞 ask 桶 warn 与硬 deny high）。
    emit(AlertKind::EstopTriggered, AlertLevel::Critical, "", "", "x");
    emit(AlertKind::ApprovalDenied, AlertLevel::High, "s1", "", "y");
    // 出口没注册 → 无可断言的派发计数；这里断言路由判定本身。
    let mut st = HUB.lock();
    for (kind, level) in [
        (AlertKind::EstopTriggered, AlertLevel::Critical),
        (AlertKind::ApprovalDenied, AlertLevel::High),
        (AlertKind::PipelineIntercept, AlertLevel::Medium),
        (AlertKind::LoopGovernance, AlertLevel::Low),
    ] {
        let ev = SecurityAlertEvent::now(kind, level, "", "", String::new());
        assert_eq!(
            first_matching_rule(&st, &ev).as_deref(),
            Some(BUILTIN_RULE_ID),
            "builtin must route {level:?} (no-rule factory posture routes everything)"
        );
    }
    st.enabled = false;
}

#[test]
fn user_rule_matches_kind_and_level() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let cfg = minimal_cfg(vec![rule(
        "estop-all",
        vec![cond("kind", "equals", serde_json::json!("estop_triggered"))],
    )]);
    configure(&cfg, std::env::temp_dir().join("alert-test-user-rule"));
    let counter = Arc::new(AtomicUsize::new(0));
    register_outlet("test", capture_outlet(counter.clone()));
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Low,
        "",
        "",
        "estop happened",
    );
    emit(
        AlertKind::ApprovalDenied,
        AlertLevel::Critical,
        "",
        "",
        "not matched",
    );
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    reset_for_tests();
}

#[test]
fn non_empty_rules_replace_builtin() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    // 用户规则只匹配 approval_denied；critical estop 不再由内置规则接管。
    let cfg = minimal_cfg(vec![rule(
        "denials",
        vec![cond("kind", "equals", serde_json::json!("approval_denied"))],
    )]);
    configure(&cfg, std::env::temp_dir().join("alert-test-replace"));
    let counter = Arc::new(AtomicUsize::new(0));
    register_outlet("test", capture_outlet(counter.clone()));
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "",
        "",
        "critical but no rule",
    );
    assert_eq!(counter.load(Ordering::SeqCst), 0);
    emit(
        AlertKind::ApprovalDenied,
        AlertLevel::High,
        "",
        "",
        "denied",
    );
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    reset_for_tests();
}

// ---------------------------------------------------------------------------
// cooldown 闸
// ---------------------------------------------------------------------------

#[test]
fn cooldown_suppresses_same_rule_and_session() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let mut cfg = minimal_cfg(Vec::new());
    cfg.cooldown_secs = 3600; // 测试窗口内不会滚出
    configure(&cfg, std::env::temp_dir().join("alert-test-cooldown"));
    let counter = Arc::new(AtomicUsize::new(0));
    register_outlet("test", capture_outlet(counter.clone()));
    // 内置规则全量路由（rules 空，批2 扩级）。cooldown 键 = (rule_id,
    // session_key)：kind 不同、rule 同、session 同照样压。R6160 起首事件
    // 改用非 estop kind——estop 类走 cooldown 旁路（不占槽），拿它占槽
    // 测常规压制会假绿（BUG-20261214-034）。
    emit(
        AlertKind::ApprovalDenied,
        AlertLevel::High,
        "sess-a",
        "",
        "first",
    );
    emit(
        AlertKind::ChainVerifyFailed,
        AlertLevel::Critical,
        "sess-a",
        "",
        "suppressed",
    );
    emit(
        AlertKind::MemoryQuarantine,
        AlertLevel::Critical,
        "sess-b",
        "",
        "other session passes",
    );
    assert_eq!(counter.load(Ordering::SeqCst), 2);
    reset_for_tests();
}

// estop 类 cooldown 旁路（BUG-20261214-034）：急停 trigger/release 不读也不
// 写 cooldown 槽——操作面显式动作每次必须送达；常规事件的 cooldown 语义
// （同会话跨 kind 压制）保持不变，estop 事件也不得反过来占槽压制别人。

#[test]
fn estop_class_bypasses_cooldown_lane() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let mut cfg = minimal_cfg(Vec::new());
    cfg.cooldown_secs = 3600; // 测试窗口内不会滚出
    configure(&cfg, std::env::temp_dir().join("alert-test-estop-lane"));
    let counter = Arc::new(AtomicUsize::new(0));
    register_outlet("test", capture_outlet(counter.clone()));
    // 同会话 trigger → release → 60s 窗内再 trigger：三连全部送达。
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "sess-e",
        "",
        "trigger",
    );
    emit(
        AlertKind::EstopReleased,
        AlertLevel::Low,
        "sess-e",
        "",
        "release",
    );
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "sess-e",
        "",
        "re-trigger within window",
    );
    assert_eq!(counter.load(Ordering::SeqCst), 3);
    // estop 事件不得占槽压制后续常规事件：同会话首个常规事件照常送达。
    emit(
        AlertKind::ApprovalDenied,
        AlertLevel::High,
        "sess-e",
        "",
        "first non-estop passes",
    );
    assert_eq!(counter.load(Ordering::SeqCst), 4);
    reset_for_tests();
}

// ---------------------------------------------------------------------------
// budget 闸 + digest
// ---------------------------------------------------------------------------

#[test]
fn budget_overflow_aggregates_digest() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let mut cfg = minimal_cfg(Vec::new());
    cfg.budget_per_min = 3;
    cfg.cooldown_secs = 0; // 关 cooldown——专注 budget 面（0 = 缺省 60s？不，0 会被归一成默认…）
    // 注意：cooldown_secs=0 视为缺省 60s，这里用不同 session 绕开 cooldown。
    configure(&cfg, std::env::temp_dir().join("alert-test-budget"));
    let counter = Arc::new(AtomicUsize::new(0));
    register_outlet("test", capture_outlet(counter.clone()));
    for i in 0..6 {
        emit(
            AlertKind::PipelineIntercept,
            AlertLevel::Critical,
            &format!("s{i}"),
            "",
            format!("event {i}"),
        );
    }
    assert_eq!(counter.load(Ordering::SeqCst), 3, "budget=3 → 只派发 3 条");
    let digests = take_pending_digests();
    assert!(digests.is_empty(), "窗口未滚动 digest 不该提前物化");
    reset_for_tests();
}

#[test]
fn digest_materializes_on_window_expiry_via_pump() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let mut cfg = minimal_cfg(Vec::new());
    cfg.budget_per_min = 1;
    configure(&cfg, std::env::temp_dir().join("alert-test-digest"));
    let counter = Arc::new(AtomicUsize::new(0));
    register_outlet("test", capture_outlet(counter.clone()));
    // 内置规则全量路由（rules 空，批2 扩级）——两条都用 critical 才能走到
    // budget 面；不同 session 绕开 cooldown（cooldown_secs=0 = 缺省 60s）。
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "a",
        "",
        "first",
    );
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "b",
        "",
        "overflowed",
    );
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    // 手动把窗口推过期，再走水泵（惰性滚动路径）。
    {
        let mut st = HUB.lock();
        for (_, w) in st.budgets.iter_mut() {
            w.window_start = Instant::now() - Duration::from_secs(120);
        }
    }
    let digests = take_pending_digests();
    assert_eq!(digests.len(), 1, "超限 1 条 → 一个 digest");
    assert_eq!(digests[0].suppressed, 1);
    assert_eq!(digests[0].last_summary, "overflowed");
    reset_for_tests();
}

/// emit 驱动的窗口翻滚（生产风暴持续期的主形态：泵 tick 之前新告警先到）
/// 必须在 budget_allows 翻滚点物化 digest——BUG-20261121-072 红证：
/// 修复前 reset 在 snapshot 之前执行，suppressed_before 恒 0，digest 被静默吞掉。
#[test]
fn digest_materializes_on_emit_driven_rollover() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let mut cfg = minimal_cfg(Vec::new());
    cfg.budget_per_min = 1;
    configure(&cfg, std::env::temp_dir().join("alert-test-emit-rollover"));
    let counter = Arc::new(AtomicUsize::new(0));
    register_outlet("test", capture_outlet(counter.clone()));
    // 窗口 1：第一条派发，第二/三条超限压制（不同 session 绕开 cooldown）。
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "a",
        "",
        "first",
    );
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "b",
        "",
        "overflowed-1",
    );
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "c",
        "",
        "overflowed-2",
    );
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    // 把窗口推过期（模拟 60s 流逝），然后新 emit 走 budget_allows 翻滚路径。
    {
        let mut st = HUB.lock();
        for (_, w) in st.budgets.iter_mut() {
            w.window_start = Instant::now() - Duration::from_secs(120);
        }
    }
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "d",
        "",
        "post-rollover",
    );
    assert_eq!(
        counter.load(Ordering::SeqCst),
        2,
        "翻滚后预算重置，新事件派发"
    );
    // 翻滚时旧窗口的 2 条压制必须落 digest（take_pending_digests 消费）。
    let digests = take_pending_digests();
    assert_eq!(
        digests.len(),
        1,
        "emit 驱动翻滚必须物化旧窗口 digest（BUG-20261121-072）"
    );
    assert_eq!(digests[0].suppressed, 2);
    assert_eq!(digests[0].last_summary, "overflowed-2");
    reset_for_tests();
}

// ---------------------------------------------------------------------------
// jsonl 落盘
// ---------------------------------------------------------------------------

#[test]
fn jsonl_persists_emitted_events() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let dir = std::env::temp_dir().join(format!("alert-test-jsonl-{}", std::process::id()));
    let cfg = minimal_cfg(Vec::new());
    configure(&cfg, dir.clone());
    emit(
        AlertKind::ChainVerifyFailed,
        AlertLevel::Critical,
        "s",
        "tool-x",
        "tamper suspect",
    );
    // 行存在且可反序列化回事件。
    // BUG-20261228-101：布景跟随写者钟（append_jsonl 已改 Local 日命名）。
    let date = chrono::Local::now().format("%Y-%m-%d");
    let path = dir.join(format!("{date}.jsonl"));
    let content = std::fs::read_to_string(&path).expect("jsonl written");
    let ev: SecurityAlertEvent =
        serde_json::from_str(content.lines().last().expect("one line")).expect("valid json");
    assert_eq!(ev.kind, "chain_verify_failed");
    assert_eq!(ev.level, "critical");
    assert_eq!(ev.tool, "tool-x");
    reset_for_tests();
}

// ---------------------------------------------------------------------------
// 配置编译
// ---------------------------------------------------------------------------

#[test]
fn invalid_rules_dropped_loudly() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let cfg = minimal_cfg(vec![
        rule(
            "bad-op",
            vec![cond("kind", "not-an-op", serde_json::json!("x"))],
        ),
        rule(
            "bad-regex",
            vec![cond("summary", "regex", serde_json::json!("([unclosed"))],
        ),
        rule(
            "ok",
            vec![cond("level", "equals", serde_json::json!("critical"))],
        ),
    ]);
    configure(&cfg, std::env::temp_dir().join("alert-test-compile"));
    let (rules, _) = status_for_tests();
    assert_eq!(rules, 1, "非法规则丢弃，只留 ok");
    reset_for_tests();
}

#[test]
fn configure_is_idempotent_and_clears_state() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let dir = std::env::temp_dir().join("alert-test-idempotent");
    let mut cfg = minimal_cfg(Vec::new());
    cfg.cooldown_secs = 3600;
    configure(&cfg, dir.clone());
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "k",
        "",
        "a",
    );
    // 重新装配后 cooldown 簿记清空 → 同键可再发。
    configure(&cfg, dir);
    let counter = Arc::new(AtomicUsize::new(0));
    register_outlet("test", capture_outlet(counter.clone()));
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "k",
        "",
        "b",
    );
    assert_eq!(counter.load(Ordering::SeqCst), 1);
    reset_for_tests();
}

// ---------------------------------------------------------------------------
// webhook 出口效果面（计划 §二交付物：httptest server 真收断言）
// ---------------------------------------------------------------------------

/// 从裸 TCP 流读一个 HTTP 请求（头 + 按 Content-Length 的 body）。
/// 测试专用：只够 reqwest 单请求形态，不追求通用解析。
fn read_one_http_request(stream: &mut std::net::TcpStream) -> String {
    use std::io::Read;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    // 读到头结束。
    let header_end = loop {
        let n = stream.read(&mut chunk).expect("read headers");
        assert!(n > 0, "connection closed before headers complete");
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    // Content-Length（大小写不敏感）。
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
    let len: usize = headers
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    while buf.len() < header_end + len {
        let n = stream.read(&mut chunk).expect("read body");
        assert!(n > 0, "connection closed before body complete");
        buf.extend_from_slice(&chunk[..n]);
    }
    String::from_utf8_lossy(&buf[header_end..header_end + len]).into_owned()
}

#[tokio::test]
// clippy::await_holding_lock 允许：TEST_LOCK 是 parking_lot 同步互斥，
// 本测试持 guard 跨 await。可证安全——current-thread runtime 内唯一
// spawn 的任务（dispatch_webhook，alert.rs）在 emit 时已捕获全部所需
// （payload/client/urls clone），await 窗口期不读全局态、不取本锁；
// 跨线程的同步阻塞恰是串行化本意。若未来在该 runtime 内 spawn 出
// 取 TEST_LOCK 的任务，本论证失效，需改异步互斥。
#[allow(clippy::await_holding_lock)]
async fn webhook_delivery_reaches_http_server() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    // 裸 TcpListener 扮 webhook 接收端：收一请求回 200，body 经 oneshot
    // 送回断言（tokio::test 是 current-thread runtime——主测必须 await
    // 让出，spawn 出去的 POST 任务才被驱动；阻塞 recv 会死锁）。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (tx, rx) = tokio::sync::oneshot::channel::<String>();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let body = read_one_http_request(&mut stream);
        let _ = std::io::Write::write_all(
            &mut stream,
            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let _ = tx.send(body);
    });
    let mut cfg = minimal_cfg(Vec::new());
    cfg.webhooks = vec![format!("http://{addr}/hook")];
    configure(&cfg, std::env::temp_dir().join("alert-test-webhook"));
    emit(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "",
        "estop",
        "webhook e2e body",
    );
    let body = tokio::time::timeout(std::time::Duration::from_secs(5), rx)
        .await
        .expect("webhook delivered within 5s")
        .expect("server sent body");
    assert!(
        body.contains("\"kind\":\"estop_triggered\""),
        "body: {body}"
    );
    assert!(body.contains("\"level\":\"critical\""), "body: {body}");
    assert!(body.contains("webhook e2e body"), "body: {body}");
    reset_for_tests();
}

// ---------------------------------------------------------------------------
// BUG-20261123-024 回归锁：webhook client 重定向策略行为级测试
//
// 防线本体（跨源终停/同源跟随裁决语义）由 nemesis_utils::http_redirect
// 纯函数测试钉死；本组在行为层（真实 HTTP 往返，本地 loopback 双监听）
// 钉住 webhook_client() 的挂线：跨源 302 必须终停（告警载荷 body——凭据
// 扫描 evidence 可含真实秘密——不得随 307/308 转发到第三方主机）、同源
// 302 必须跟随（CDN/网关合规场景不断链）。若摘掉
// `.redirect(no_cross_host_redirect_policy())`（reqwest 默认 = 跨源也
// 跟随），跨源测试当轮红。不触静态 HUB（直接调构造函数），无需 TEST_LOCK。
// ---------------------------------------------------------------------------

/// 读一次 HTTP 请求并写出响应（009 形态；请求头 < 2KB，一段 read 足够）。
async fn serve_one_redirect(listener: &tokio::net::TcpListener, response: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut sock, _) = listener.accept().await.expect("accept");
    let mut buf = [0u8; 2048];
    let n = AsyncReadExt::read(&mut sock, &mut buf).await.unwrap_or(0);
    AsyncWriteExt::write_all(&mut sock, response.as_bytes())
        .await
        .expect("write response");
    String::from_utf8_lossy(&buf[..n]).to_string()
}

/// 跨源 302 必须终停：3xx 透传为最终响应，第二跳主机不得收到任何请求
/// （POST body 中的告警载荷不出站）。
#[tokio::test]
async fn webhook_client_stops_cross_host_redirect() {
    let l_a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port_b = l_b.local_addr().unwrap().port();
    let url_a = format!("http://127.0.0.1:{}/hook", l_a.local_addr().unwrap().port());

    // 第二跳哨兵：策略生效时永远等不到连接（500ms 超时 = 诚实通过）；
    // 策略漏挂时 reqwest 立即跟随，哨兵捕获带载荷的请求 → 断言红。
    let sentry_b = tokio::spawn(async move {
        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        serve_one_redirect(&l_b, resp).await
    });
    let hop_a = tokio::spawn(async move {
        let target = format!("http://127.0.0.1:{port_b}/evil");
        let resp = format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        serve_one_redirect(&l_a, &resp).await
    });

    let client = webhook_client().expect("webhook client builds");
    let resp = client
        .post(&url_a)
        .json(&serde_json::json!({
            "kind": "credential_scan_hit",
            "evidence": "SECRET-PAYLOAD-SHOULD-NOT-LEAVE-HOP-A"
        }))
        .send()
        .await
        .expect("first hop send");

    assert_eq!(
        resp.status().as_u16(),
        302,
        "跨源 302 必须透传为最终响应（no_cross_host_redirect_policy 终停）"
    );
    let _ = hop_a.await;
    let leaked = tokio::time::timeout(std::time::Duration::from_millis(500), sentry_b).await;
    if let Ok(Ok(second_hop_req)) = leaked {
        panic!(
            "BUG-20261123-024：跨源重定向把告警 POST 带去了第三方主机，第二跳收到: {second_hop_req}"
        );
        // 超时/哨兵被丢 = 第二跳无连接 = 载荷未出站 ✓
    }
}

/// 同源 302 必须跟随：单监听两次 accept，第二跳命中同源新路径
/// （策略不是一刀切 Policy::none()）。
#[tokio::test]
async fn webhook_client_follows_same_origin_redirect() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}/hook");

    let server = tokio::spawn(async move {
        let target = format!("http://127.0.0.1:{port}/second");
        let first_resp = format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let _first_req = serve_one_redirect(&l, &first_resp).await;
        serve_one_redirect(
            &l,
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        )
        .await
    });

    let client = webhook_client().expect("webhook client builds");
    let resp = client
        .post(&url)
        .json(&serde_json::json!({"kind": "estop_triggered"}))
        .send()
        .await
        .expect("follow send");

    assert_eq!(
        resp.status().as_u16(),
        200,
        "同源 302 必须跟随到第二跳（回归不得误改成一刀切 Policy::none()）"
    );
    let second_req = server.await.expect("server task");
    assert!(
        second_req.starts_with("GET /second"),
        "重定向后第二跳应为 GET（302 POST→GET 语义），实际: {second_req}"
    );
}

/// BUG-20261123-025 回归锁：webhook 投递失败日志行必须过
/// redact_url_secrets——URL（webhook 惯嵌 query token）与 reqwest 错误串
/// （Display 自带请求 URL）里的凭据值不得进日志。摘掉 webhook_failure_
/// log_line 里的 redact 调用 → 本测试红。
#[test]
fn webhook_failure_log_line_redacts_query_token() {
    struct FakeReqwestError(String);
    impl std::fmt::Display for FakeReqwestError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "error sending request for url ({})", self.0)
        }
    }
    let line = webhook_failure_log_line(
        "https://oapi.dingtalk.com/robot/send?access_token=SECRET-TOKEN-9&foo=bar",
        FakeReqwestError(
            "https://oapi.dingtalk.com/robot/send?access_token=SECRET-TOKEN-9".to_string(),
        ),
    );
    assert!(line.contains("delivery failed"), "{line}");
    assert!(line.contains("access_token=<redacted>"), "{line}");
    assert!(!line.contains("SECRET-TOKEN-9"), "凭据泄漏进日志行: {line}");
    assert!(line.contains("foo=bar"), "非凭据参数保留诊断价值: {line}");
}

/// BUG-20261222-019：append_jsonl 不再逐条补尾（BUG-20261222-012 同判据
/// ——多 agent loop 并发拦截共享同一日 jsonl，补尾的探测+写与他写者
/// write_all 半途不可区分，补出的 `\n` 劈行）。取代 BUG-20261126-130 的
/// 「补尾保全下一条」缺陷钉。崩溃残留尾行使其后第一条事件粘行：该物理
/// 行 parse 失败由读端 decode_jsonl_lines 隔离丢弃（只损失粘住的一条），
/// 其后事件全部完好。
#[test]
fn jsonl_append_after_torn_tail_glue_loss_is_bounded() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let dir = std::env::temp_dir().join(format!(
        "alert-test-torn-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let cfg = minimal_cfg(Vec::new());
    configure(&cfg, dir.clone());
    // 布景：好一行 + 无换行撕裂尾（模拟上一会话 write 中途断头）。
    // BUG-20261228-101：布景跟随写者钟（append_jsonl 已改 Local 日命名），
    // 否则日期偏移窗内 emit 落另一日文件、本测试读错文件假红。
    let date = chrono::Local::now().format("%Y-%m-%d");
    let path = dir.join(format!("{date}.jsonl"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&path, "{\"kind\":\"good\"}\n{\"kind\":\"torn\"").unwrap();

    emit(
        AlertKind::ChainVerifyFailed,
        AlertLevel::Critical,
        "s-torn-1",
        "tool-t",
        "glue victim",
    );
    emit(
        AlertKind::ChainVerifyFailed,
        AlertLevel::Critical,
        "s-torn-2",
        "tool-t",
        "after glue",
    );

    let raw = std::fs::read(&path).unwrap();
    let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
    let parsed: Vec<serde_json::Value> = lines
        .iter()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .collect();
    assert_eq!(
        parsed.len(),
        2,
        "粘行只损失粘住的一条（s-torn-1 牺牲），好行与其后事件完好"
    );
    assert_eq!(parsed[0]["kind"], "good");
    assert_eq!(parsed[1]["kind"], "chain_verify_failed");
    assert_eq!(parsed[1]["tool"], "tool-t");

    reset_for_tests();
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261228-101：轮转命名钟 = Local 日。态势页 alerts_summary 的
/// by_day 桶键取文件名日期段；Utc 命名在非 UTC 时区与同页 audit_trends
/// （Local 窗，BUG-20261222-020 同族教义「窗口钟必须与写者同钟」）分桶
/// 分叉（UTC+8 本地 00:00–08:00 告警落昨天标签）。判别力受时钟不可注入
/// 限制（Local==Utc 同日窗口恒绿；仅「Utc 命名 + 日期偏移窗内」才红）
/// ——契约由本断言 + 代码评审锚定（020 锁同款口径）。
#[test]
fn jsonl_rotation_names_file_by_local_day() {
    let dir = std::env::temp_dir().join(format!(
        "alert-test-rotclock-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let event = SecurityAlertEvent {
        kind: "pipeline_intercept".into(),
        level: "high".into(),
        ts_ms: 1,
        session_key: String::new(),
        tool: String::new(),
        summary: "rotclock".into(),
        tool_name: String::new(),
        target: String::new(),
    };
    append_jsonl(&dir, &event);
    let local_day = chrono::Local::now().format("%Y-%m-%d").to_string();
    let expected = dir.join(format!("{local_day}.jsonl"));
    assert!(
        expected.exists(),
        "轮转文件必须按 Local 日命名（BUG-20261228-101）：期望 {expected:?}"
    );
    // 落盘内容健全性顺带钉一行（写的就是传入事件本体）。
    let raw = std::fs::read(&expected).unwrap();
    let text = String::from_utf8_lossy(&raw);
    assert!(text.contains("\"rotclock\""), "事件本体落盘: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 人读补尾（2026-12-04 用户纪律）：出站复扫告警必须自带情况说明 + 修复
/// 机会指引；其余 kind 原样透传不受影响。
#[test]
fn outbound_rescan_summary_humanized_with_fix_guidance() {
    // ⑤DLP 仅观测 → 说明 + ⑤ 层修复指引。
    let dlp_observe = "tool.output.dlp_rescan: output rescan: 14 match(es), rules=[phone_international]; observe-only (action != block/redact), content untouched";
    let out = humanize_outbound_rescan("outbound_rescan_hit", dlp_observe);
    assert!(out.contains(dlp_observe), "遥测原文必须保留: {out}");
    assert!(out.contains("仅观测"), "必须说明处置档位: {out}");
    assert!(out.contains("修复机会"), "必须给出修复机会: {out}");
    assert!(out.contains("⑤DLP"), "必须按编号指路到 DLP 层: {out}");

    // ④凭据观测 → 指路到凭据扫描层。
    let cred_observe = "tool.output.credential_rescan: output rescan: 1 match(es), rules=[aws_key]; observe-only (action != block/redact), content untouched";
    let out = humanize_outbound_rescan("outbound_rescan_hit", cred_observe);
    assert!(
        out.contains("④凭据扫描"),
        "凭据命中必须指路凭据扫描层: {out}"
    );

    // 已脱敏 → 说明无需处理。
    let dlp_redacted =
        "tool.output.dlp_rescan: output rescan: 2 match(es), rules=[credit_card]; content redacted";
    let out = humanize_outbound_rescan("outbound_rescan_hit", dlp_redacted);
    assert!(
        out.contains("自动脱敏") && out.contains("无需处理"),
        "脱敏档说明: {out}"
    );

    // 其余 kind 原样透传。
    let raw = "pipeline layer 3 deny";
    assert_eq!(
        humanize_outbound_rescan("pipeline_intercept", raw),
        raw,
        "非出站复扫事件不补尾"
    );
}

/// 观测档治理（2026-12-04 用户纪律：观测档降频降档不刷屏）——走 emit_event
/// 全漏斗断言派发事件形态：规则清单去重（14 连同名 → 名×N）+ 级别压 Low
/// + 人话补尾在场。
#[test]
fn observe_rescan_event_dedups_rules_and_clamps_level() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let cfg = minimal_cfg(Vec::new());
    configure(&cfg, std::env::temp_dir().join("alert-test-observe-shape"));
    let got = Arc::new(std::sync::Mutex::new(Vec::<SecurityAlertEvent>::new()));
    let sink = got.clone();
    register_outlet(
        "test",
        Arc::new(move |e: &SecurityAlertEvent| {
            sink.lock().unwrap().push(e.clone());
        }),
    );
    let summary = "tool.output.dlp_rescan: output rescan: 14 match(es), rules=[phone_international,phone_international,checksum_rule]; observe-only (action != block/redact), content untouched";
    emit_event(SecurityAlertEvent::now(
        AlertKind::OutboundRescanHit,
        AlertLevel::High,
        "worker-session",
        "read_file",
        summary.to_string(),
    ));
    let events = got.lock().unwrap();
    assert_eq!(events.len(), 1, "观测档事件必须派发一次");
    let ev = &events[0];
    assert_eq!(ev.level, "low", "观测档级别必须压 Low（遥测不是警情）");
    assert!(
        ev.summary
            .contains("rules=[phone_international×2,checksum_rule]"),
        "同名规则必须合并 ×N: {}",
        ev.summary
    );
    assert!(ev.summary.contains("仅观测"), "人话补尾必须在场");
    assert!(ev.summary.contains("修复机会"), "修复指引必须在场");
    drop(events);
    reset_for_tests();
}

/// 观测档 per-session 15min 冷却：同会话窗内第二条被吞（不刷屏）；异会话
/// 独立窗不受牵连；同会话**脱敏档**（content redacted）走常规 (rule, session)
/// 键，不受观测窗压制。
#[test]
fn observe_rescan_cooldown_suppresses_repeat_per_session() {
    let _serial = TEST_LOCK.lock();
    reset_for_tests();
    let cfg = minimal_cfg(Vec::new());
    configure(&cfg, std::env::temp_dir().join("alert-test-observe-cool"));
    let counter = Arc::new(AtomicUsize::new(0));
    register_outlet("test", capture_outlet(counter.clone()));
    let observe = |session: &str| {
        emit_event(SecurityAlertEvent::now(
            AlertKind::OutboundRescanHit,
            AlertLevel::High,
            session,
            "read_file",
            "tool.output.dlp_rescan: output rescan: 3 match(es), rules=[phone_international]; observe-only (action != block/redact), content untouched".to_string(),
        ))
    };
    observe("s1");
    observe("s1"); // 15min 窗内同会话 → 吞
    observe("s2"); // 异会话独立窗
    assert_eq!(counter.load(Ordering::SeqCst), 2, "同会话窗内重复必须被吞");
    // 同会话脱敏档：常规键，不受观测窗压制。
    emit_event(SecurityAlertEvent::now(
        AlertKind::OutboundRescanHit,
        AlertLevel::Medium,
        "s1",
        "read_file",
        "tool.output.dlp_rescan: output rescan: 1 match(es), rules=[credit_card]; content redacted"
            .to_string(),
    ));
    assert_eq!(
        counter.load(Ordering::SeqCst),
        3,
        "脱敏档走常规键不受观测窗压制"
    );
    reset_for_tests();
}
