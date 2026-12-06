//! pty.rs 测试 —— PTY 内嵌终端。
//!
//! 三层：
//! 1. 纯逻辑（shell 选择 / control JSON 解析 / 管理器注册-满员-kill）；
//! 2. 真 PTY roundtrip（浏览器侧等价：tokio-tungstenite 客户端 → axum
//!    最小 router → ConPTY/Unix PTY → echo 标记往返）；
//! 3. 安全闸（auth 帧失配断开 / estop 触发即 kill 会话）。
//!
//! 隔离：PTY_MANAGER OnceLock（模块级，只挂会话句柄、不碰数据读路径）
//! 首装不撤，本模块所有碰它的测试持同一把 TEST_LOCK 串行；tempdir 一律
//! Box::leak 保 'static（OnceLock 里的路径不能悬空）。terminal 配置走
//! pty::TEST_TERMINAL_CFG 模块级覆盖——**绝不 set_global 装进程级 config
//! store**：OnceLock first-wins 不可拆卸，装上后同 binary 里 models.rs
//! `load_config` 的全局优先分支会劫持依赖 home 隔离的既有测试（stress_*
//! 三连红的教训，2026-09-07）。

use super::*;
use futures::{SinkExt, StreamExt};
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as WsMessage;

/// PTY manager 串行锁。tokio Mutex——async 测试
/// 持锁跨 await（roundtrip 全程串行化），std Mutex 会触发
/// await_holding_lock（跨 await 锁一律 tokio Mutex 的家规）。
/// pub(super)：agt_tests 的会话级测试共用同一把锁（PTY_MANAGER 全局
/// 注册表 + estop kill-all 会误伤并发会话，必须全局串行）。
pub(super) static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// 夹具

/// 安装 terminal.enabled=true 的**模块级测试覆盖**（幂等；重复 set 无害，
/// 首设生效）。不碰进程级 config store——见模块顶部隔离说明。
fn install_terminal_override() {
    let cfg = nemesis_config::TerminalConfig {
        enabled: true,
        max_sessions: 4,
        shell: None,
    };
    let _ = TEST_TERMINAL_CFG.set(Some(cfg));
}

/// 确保模块级 PTY 管理器就位（workspace 指向泄漏的 tempdir，审计文件
/// 落在那里随进程结束清理）。
fn ensure_test_manager() -> PathBuf {
    static WS_DIR: OnceLock<PathBuf> = OnceLock::new();
    let p = WS_DIR.get_or_init(|| {
        let d = Box::leak(Box::new(tempfile::tempdir().unwrap()));
        d.path().to_path_buf()
    });
    crate::pty::ensure_manager(Some(p.to_string_lossy().into_owned()));
    p.clone()
}

/// 复用 websocket_handler/s10b_tests 的最小 AppState 形态。
fn make_state(
    auth_token: &str,
    estop: Option<Arc<nemesis_agent::estop::EstopState>>,
) -> Arc<AppState> {
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: auth_token.to_string(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: None,
        home: None,
        version: "test".to_string(),
        start_time: std::time::Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        event_hub: Arc::new(crate::events::EventHub::new()),
        running: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        session_manager: Arc::new(crate::session::SessionManager::with_default_timeout()),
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
        estop,
        estop_audit: None,
        background_registry: None,
        cron: None,
        board: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
    })
}

/// 起 /ws/pty 单路由 server（动态端口，避开 Hyper-V 排除段）。
async fn start_server(state: Arc<AppState>) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new()
        .route("/ws/pty", axum::routing::get(handle_pty_upgrade))
        .with_state(state);
    tokio::spawn(async move {
        // BUG-20261206-086：与生产 server.rs 同形挂载（ConnectInfo 扩展在位）——
        // 裸 Router 形态下夹具与生产静默分叉，handler 一旦提取 ConnectInfo
        //（限流/审计）测试必 500。
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    addr
}

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_pty_raw(addr: std::net::SocketAddr) -> WsStream {
    let url = format!("ws://{}/ws/pty", addr);
    tokio_tungstenite::connect_async(url)
        .await
        .expect("ws connect")
        .0
}

/// S26 首帧认证客户端 helper：连接 → 发 auth 帧 → 等 auth_ok → 返回流。
/// `token: None` = 引导态无 token auth 帧（服务端空 token 任意放行）。
/// auth_ok 不到手即 panic——走本 helper 的测试路径必须先通过认证。
async fn connect_pty(addr: std::net::SocketAddr, token: Option<&str>) -> WsStream {
    let mut ws = connect_pty_raw(addr).await;
    let auth = match token {
        Some(t) => format!(r#"{{"type":"auth","token":"{t}"}}"#),
        None => r#"{"type":"auth"}"#.to_string(),
    };
    ws.send(WsMessage::Text(auth.into()))
        .await
        .expect("send auth frame");
    let first = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("auth reply within 3s")
        .expect("stream open")
        .expect("no ws error");
    match first {
        WsMessage::Text(t) => {
            assert_eq!(
                t.as_str(),
                nemesis_utils::ws_first_auth::AUTH_OK_TEXT,
                "auth must succeed; got: {t}"
            );
        }
        other => panic!("expected auth_ok text frame, got: {other:?}"),
    }
    ws
}

/// 收二进制帧直到出现标记（拼接全部输出）。
///
/// 关键：ConPTY 启动时会发 `\x1b[6n`（DSR 光标位置查询）做**终端活性
/// 检查**，未收到 CPR 应答前不渲染任何输出（证据：审计日志里 spawn 后
/// 只有一帧 `[6n`）。xterm.js 会自动应答——生产路径无感；裸 WS 测试
/// 客户端必须自己模拟这个 VT 语义，否则 PTY 永远静默。
async fn read_until_marker(ws: &mut WsStream, marker: &str, timeout: Duration) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut acc = String::new();
    let mut answered_dsr = false;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        let msg = tokio::time::timeout(left, ws.next())
            .await
            .expect("timeout waiting for pty output")
            .expect("pty stream open")
            .expect("ws ok");
        let payload = match msg {
            WsMessage::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
            WsMessage::Text(t) => t.to_string(),
            WsMessage::Ping(_) | WsMessage::Pong(_) => continue,
            other => panic!("unexpected frame while waiting for marker: {other:?}"),
        };
        if !answered_dsr && payload.contains("\x1b[6n") {
            // 模拟 xterm.js 应答 CPR：光标在 (1,1)。
            ws.send(WsMessage::Binary("\x1b[1;1R".as_bytes().to_vec().into()))
                .await
                .expect("send CPR");
            answered_dsr = true;
        }
        acc.push_str(&payload);
        if acc.contains(marker) {
            return acc;
        }
    }
}

// 纯逻辑

/// shell 覆盖优先；平台默认非空（Windows=powershell.exe / Unix=$SHELL|sh）。
#[test]
fn resolve_shell_prefers_override() {
    assert_eq!(resolve_shell(Some("pwsh.exe")), "pwsh.exe");
    let default = resolve_shell(None);
    assert!(!default.is_empty());
    #[cfg(windows)]
    assert_eq!(default, "powershell.exe");
}

/// resize 钳制 + ping 识别 + 未知/坏 JSON → Ignore（不炸会话）。
#[test]
fn parse_control_clamps_and_ignores() {
    match parse_control(r#"{"type":"resize","cols":9999,"rows":0}"#) {
        Control::Resize { cols, rows } => {
            assert_eq!(cols, 500);
            assert_eq!(rows, 2);
        }
        _ => panic!("expected resize"),
    }
    match parse_control(r#"{"type":"resize","cols":80,"rows":24}"#) {
        Control::Resize { cols, rows } => {
            assert_eq!((cols, rows), (80, 24));
        }
        _ => panic!("expected resize"),
    }
    assert!(matches!(parse_control(r#"{"type":"ping"}"#), Control::Ping));
    assert!(matches!(parse_control("not json"), Control::Ignore));
    assert!(matches!(
        parse_control(r#"{"type":"something-else"}"#),
        Control::Ignore
    ));
}

/// 满员闸 + kill_all 清场后再注册（estop kill-all 路径的注册表语义）。
#[test]
fn manager_register_cap_and_kill_all() {
    #[derive(Debug)]
    struct FakeKiller(AtomicUsize);
    impl portable_pty::ChildKiller for FakeKiller {
        fn kill(&mut self) -> std::io::Result<()> {
            self.0.fetch_add(1, AtomicOrdering::SeqCst);
            Ok(())
        }
        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            Box::new(FakeKiller(AtomicUsize::new(
                self.0.load(AtomicOrdering::SeqCst),
            )))
        }
    }
    let mk = || {
        Box::new(FakeKiller(AtomicUsize::new(0)))
            as Box<dyn portable_pty::ChildKiller + Send + Sync>
    };

    let mgr = PtySessionManager::new(Some("C:\\nonexistent-ws".into()));
    assert_eq!(mgr.session_count(), 0);
    // 满 2 拒第 3。
    let a = mgr.register(mk(), 2).expect("first");
    let b = mgr.register(mk(), 2).expect("second");
    assert!(mgr.register(mk(), 2).is_none(), "cap must reject");
    assert_eq!(mgr.session_count(), 2);
    // 摘牌一个后可再注册。
    mgr.unregister(a);
    assert_eq!(mgr.session_count(), 1);
    let c = mgr.register(mk(), 2).expect("after unregister");
    assert_ne!(b, c, "ids monotonic");
    // kill_all 清场（返回收杀数；BUG-20261126-098 回归锁：usize 计数
    // 供停机链日志消费，幂等二连杀第二发=0）。
    let killed = mgr.kill_all();
    assert_eq!(killed, 2, "kill_all must report killed session count");
    assert_eq!(mgr.session_count(), 0);
    assert_eq!(
        mgr.kill_all(),
        0,
        "second kill_all on empty registry = idempotent zero"
    );
    assert!(
        mgr.register(mk(), 2).is_some(),
        "registry empty after kill_all"
    );
}

// 满员拒绝臂 reap

/// Unix 僵尸子进程计数（state=='Z' 且 ppid==本进程）。
/// /proc/<pid>/stat 形如 `pid (comm) state ppid...`——comm 可含空格括号，
/// 以最后一个 `)` 为界取其后字段。
#[cfg(unix)]
fn count_zombie_children() -> usize {
    let self_pid = std::process::id();
    let mut zombies = 0;
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for e in entries.flatten() {
            let Some(pid_str) = e.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Ok(pid) = pid_str.parse::<u32>() else {
                continue;
            };
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                continue;
            };
            let Some((_, rest)) = stat.rsplit_once(')') else {
                continue;
            };
            let mut fields = rest.split_whitespace();
            let state = fields.next().unwrap_or("");
            let Some(ppid) = fields.next().and_then(|p| p.parse::<u32>().ok()) else {
                continue;
            };
            if state == "Z" && ppid == self_pid {
                zombies += 1;
            }
        }
    }
    zombies
}

/// 满员拒绝臂（handle_pty_socket 满员闸）行为钉：超员连接收到上限文案、
/// 会话不注册，且 **kill 不留 Unix 僵尸**——portable-pty 0.9 的
/// `ChildKiller for std::process:Child`（Unix）kill=SIGHUP 后循环
/// `try_wait`（waitpid WNOHANG）主动收尸（lib.rs:340-365），拒绝臂的
/// `child.kill()` 自带 reap。此钉防两件事回归：①上限拒绝语义被改坏；
/// ②若未来 kill 语义换成裸信号（或 portable-pty 升级改契约），僵尸泄漏
/// 在此处立刻红。该臂此前无任何集成覆盖（agt_tests 结构豁免明载）。
///
/// 配置无关：TEST_TERMINAL_CFG first-wins——本测试若首装以 max_sessions=1
/// 装（全部既有会话级测试均为单连接形态，已逐个核 compat），他测先装
/// （max=4）则沿用——循环连满对两种配置都成立；nextest 每测独立进程时
/// 本测试配置恒自装生效。
///
/// Windows hosted runner 同 bug234 双保险闸（取证史： 0828e85bb
/// CI 本测试 SLOW>68min 楔死整 run，服务端路径即 spawn→kill→拒注册，
/// connect_pty 侧 connect_async 无超时永久悬等；当晚 pty 模块 13 提交零
/// 改动、同晨 3fb49d9f CI 全绿=非回归，estop ConPTY kill 四连楔死同家族
/// 病理）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn capacity_reject_delivers_limit_message_and_leaves_no_zombie() {
    #[cfg(windows)]
    {
        if !std::env::var("NEMESISBOT_PTY_CAPACITY_TESTS").is_ok_and(|v| v == "1")
            && std::env::var("CI").is_ok_and(|v| v == "true")
        {
            eprintln!(
                "SKIP: capacity→ConPTY spawn/kill 路径在 hosted windows runner 上楔死（取证史 2026-11-02 shard8 SLOW>68min，同 estop 四连楔死家族）— 补跑命令：设 NEMESISBOT_PTY_CAPACITY_TESTS=1"
            );
            return;
        }
    }

    let _g = TEST_LOCK.lock().await;
    let _ = TEST_TERMINAL_CFG.set(Some(nemesis_config::TerminalConfig {
        enabled: true,
        max_sessions: 1,
        shell: None,
    }));
    let cap = TEST_TERMINAL_CFG
        .get()
        .and_then(|c| c.as_ref())
        .map(|c| c.max_sessions)
        .unwrap_or(4);
    ensure_test_manager();

    let addr = start_server(make_state("", None)).await;

    // 连满 cap 个会话（占住槽位）。
    let mut holders = Vec::new();
    for _ in 0..cap {
        let ws = connect_pty(addr, None).await;
        holders.push(ws);
        tokio::time::sleep(Duration::from_millis(150)).await; // spawn 落定
    }

    // 超员第 cap+1 个：收到上限文案（服务端 spawn→kill→拒注册）。
    let mut extra = connect_pty(addr, None).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let mut rejected = false;
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(5), extra.next()).await {
            Ok(Some(Ok(WsMessage::Text(t)))) if t.contains("上限") => {
                rejected = true;
                break;
            }
            Ok(Some(Ok(_))) => continue, // shell 输出/DSR 等
            Ok(Some(Err(_))) | Ok(None) => break,
            Err(_) => break,
        }
    }
    assert!(
        rejected,
        "cap+1th connection must be rejected with limit message"
    );
    let _ = extra.close(None).await;

    // Unix 红绿证核心：kill 不留僵尸（修复前此处轮询超时 assert 失败）。
    // 计数按**基线差**断言而非绝对零：coverage 插桩跑全仓 lib 测试同进程
    // 并发，他测的子进程退出后由 tokio 孤儿收割器异步收尸，重载下瞬时
    // 无关僵尸可滞留数秒；取轮询前计数为基线，被拒会话若真泄漏（基线
    // 之上永久 +1）照样在窗末响亮红。 coverage 1 次误伤
    // （b7259d9f 绿 / a9c17a3e 红，期间 Linux 可见代码零变化=环境方差非
    // 回归）；等待窗 5s→15s 同源加宽。
    #[cfg(unix)]
    {
        let baseline = count_zombie_children();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            let z = count_zombie_children();
            if z <= baseline {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "rejected session's child must be reaped, {z} zombie(s) remain (baseline {baseline})"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    // 清场：逐个优雅关闭（同既有测试收尾形态）。
    for mut ws in holders {
        let _ = ws.close(None).await;
    }
}

/// 急停必须杀掉「stalled client」会话：会话任务的
/// estop watch 在 select 循环里，而循环在 `socket.send().await`（客户端
/// TCP 背压——网络挂起/浏览器休眠是常态）期间不被轮询——自醒路径失效，
/// 宿主侧 `kill_all_sessions()` 挂点是唯一兜底（vm_display 同款纪律，
/// post_agent.rs estop watcher + run_runtime Step 24 停机收尾）。红证
/// （修复前）：灌满输出缓冲把任务
/// 停进 send，estop 触发后注册表仍持有该会话；绿证：宿主侧直杀子进程，
/// 注册表即时清空。
///
/// Windows hosted runner 同 estop_engage_kills_session 双保险闸（ConPTY
/// kill 路径四连楔死，见彼处取证史）。注：任务真停进 send 的前提在
/// Unix（`yes` 灌速 GB/s 级）下确定成立，红证以 Unix 为准；Windows flood
/// 较慢、任务未必真停——但绿证两条路径（自醒/宿主侧）任一生效即过，
/// 不影响回归钉价值。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bug234_estop_kills_stalled_client_session() {
    #[cfg(windows)]
    {
        if !std::env::var("NEMESISBOT_PTY_ESTOP_TESTS").is_ok_and(|v| v == "1")
            && std::env::var("CI").is_ok_and(|v| v == "true")
        {
            eprintln!(
                "SKIP: estop→ConPTY kill 路径在 hosted windows runner 上楔死（取证史见 estop_engage_kills_session）— 补齐命令：设 NEMESISBOT_PTY_ESTOP_TESTS=1"
            );
            return;
        }
    }

    let _g = TEST_LOCK.lock().await;
    install_terminal_override();
    let mgr = {
        let p = ensure_test_manager();
        crate::pty::ensure_manager(Some(p.to_string_lossy().into_owned()))
    };

    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    let addr = start_server(make_state("", Some(estop.clone()))).await;

    // 生产 watcher 形态复刻（post_agent.rs 修复同款主体
    // 三行）：estop 触发 → 宿主侧 kill_all_sessions() 直杀。测试环境无
    // gateway 装配，watcher 在此自装；红证（poll-only 形态，修复前函数
    // 不存在不可能带 watcher 编译）已先行捕获：estop 触发后 5s 注册表
    // 仍持 stalled 会话。
    {
        let estop_w = estop.clone();
        tokio::spawn(async move {
            let mut rx = estop_w.subscribe();
            while rx.changed().await.is_ok() {
                if *rx.borrow() {
                    let _ = crate::pty::kill_all_sessions();
                }
            }
        });
    }
    let mut ws = connect_pty(addr, None).await;
    tokio::time::sleep(Duration::from_millis(800)).await; // 等 shell 起来

    // 无限输出灌满全部在途缓冲（ConPTY 内部缓冲 + 读泵 2MB 有界通道 +
    // TCP 发送缓冲），把会话任务停进 socket.send().await。
    #[cfg(windows)]
    let flood = "while($true){Write-Output '0123456789abcdef'}\r\n";
    #[cfg(not(windows))]
    let flood = "yes\n";
    ws.send(WsMessage::Binary(flood.as_bytes().to_vec().into()))
        .await
        .expect("send flood command");
    tokio::time::sleep(Duration::from_secs(3)).await; // 缓冲灌满、任务停进 send
    assert_eq!(
        mgr.session_count(),
        1,
        "session must be live (and parked in send) before estop"
    );

    estop.trigger();

    // 绿证：宿主侧 kill_all 直杀子进程 → 注册表即时清空（任务本体可能
    // 仍停在 send 上直到 TCP 让路——子进程已死即达急停语义）。
    // 轮询先记旗、清场（杀 flood shell）后再 assert——红证路径 assert
    // 失败时不能留孤儿无限输出进程（test 进程退出不回收孙进程，`yes`
    // 会永远跑下去）。
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut killed = false;
    while tokio::time::Instant::now() < deadline {
        if mgr.session_count() == 0 {
            killed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    mgr.kill_all(); // 清场兜底（红证路径也杀掉 flood shell，不留孤儿）
    let _ = ws.close(None).await;
    assert!(
        killed,
        "estop must kill stalled-client session via host-side kill_all (self-watch cannot wake a task parked in socket.send)"
    );
}

// 真 PTY roundtrip + 安全闸

/// 端到端：WS 客户端连 /ws/pty → 真 shell 起来 → echo 标记往返。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn roundtrip_echo_via_real_pty() {
    let _g = TEST_LOCK.lock().await;
    install_terminal_override();
    ensure_test_manager();

    let addr = start_server(make_state("", None)).await;
    let mut ws = connect_pty(addr, None).await;

    // 发 echo 命令（powershell / sh 通用 echo 内建）。
    let marker = format!(
        "nbt-pty-ok-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    tokio::time::sleep(Duration::from_millis(800)).await; // 等 shell 起来
    ws.send(WsMessage::Binary(
        format!("echo {marker}\r\n").into_bytes().into(),
    ))
    .await
    .expect("send command");
    read_until_marker(&mut ws, &marker, Duration::from_secs(20)).await;
    let _ = ws.close(None).await;
}

/// BUG-20261207-012 回归钉（Windows 可跑形态）：多帧粘贴经 8KB 分片 +
/// 有界通道 send().await 背压**全部有序抵达** shell——分片丢尾、乱序、
/// 跨帧错位都在此处红。载荷 64 行 × 4002 字节 ≈ 256KB（4×64KB 帧）：刻意
/// 压在 PowerShell PSReadLine 可消化的量级（多行粘贴整体进编辑缓冲、逐键
/// 重绘 O(n²)，MB 级载荷 ConPTY 渲染远超 nextest 120s 单测预算——超容量
/// 背压形态由下方 cfg(unix) 变体钉）。空格行 = shell 逐行 no-op（行宽
/// 4002 < Unix canonical 4096 缓冲上限）+ 末行 echo 标记。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn multi_frame_paste_delivers_all_bytes_in_order() {
    let _g = TEST_LOCK.lock().await;
    install_terminal_override();
    ensure_test_manager();

    let addr = start_server(make_state("", None)).await;
    let mut ws = connect_pty(addr, None).await;

    let marker = format!(
        "nbt-paste-ok-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    // 64 行 × 4002 字节 ≈ 256KB：4×64KB 帧、32 个 8KB 分片——多帧有序性 +
    // 分片边界正确性都覆盖（不超通道容量；超容量背压形态归 cfg(unix) 变体）。
    let mut payload = String::new();
    for _ in 0..64 {
        payload.push_str(&" ".repeat(4000));
        payload.push_str("\r\n");
    }
    payload.push_str(&format!("echo {marker}\r\n"));
    assert!(payload.len() > 64 * 1024, "multi-frame payload required");

    tokio::time::sleep(Duration::from_millis(800)).await; // 等 shell 起来
    // 64KB 分帧发送（真实 xterm 粘贴形态；单帧 > 1MB 会撞 WS_MAX_FRAME_SIZE
    // 协议闸被服务端正确拒连）。
    for frame in payload.as_bytes().chunks(64 * 1024) {
        ws.send(WsMessage::Binary(frame.to_vec().into()))
            .await
            .expect("send paste frame");
    }
    // tty 回显全量粘贴 + PSReadLine 渲染：给足墙钟（256KB 实测秒级）。
    read_until_marker(&mut ws, &marker, Duration::from_secs(90)).await;
    let _ = ws.close(None).await;
}

/// BUG-20261207-012 回归钉（超容量形态，Unix-only）：总量 > 输入通道字节容量
/// （256×8KB≈2MB）的粘贴必须经满通道 send().await 背压**无丢失**送达——满通道
/// 挂起 → 写泵排空 → 恢复，任何丢片/断续形态在此红。Windows 不跑：PowerShell
/// PSReadLine 对 MB 级多行粘贴逐键重绘 O(n²)，实测 2.2MB 载荷 ConPTY 渲染
/// >5min，远超 nextest 120s 单测预算；POSIX shell 逐行即时消费使同载荷秒级
/// 完成。Linux nightly 全量跑兜底。
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bounded_input_channel_overflow_no_loss() {
    let _g = TEST_LOCK.lock().await;
    install_terminal_override();
    ensure_test_manager();

    let addr = start_server(make_state("", None)).await;
    let mut ws = connect_pty(addr, None).await;

    let marker = format!(
        "nbt-paste-ok-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    // 550 行 × 4002 字节 ≈ 2.2MB > 2MB 容量：末尾 13+ 个分片必须经背压
    // 排空后送达。空格行逐行 no-op；换行用 \n（POSIX shell canonical 行缓冲）。
    let mut payload = String::new();
    for _ in 0..550 {
        payload.push_str(&" ".repeat(4000));
        payload.push('\n');
    }
    payload.push_str(&format!("echo {marker}\n"));
    assert!(
        payload.len() > 256 * 8192,
        "payload must exceed input channel byte capacity, got {}",
        payload.len()
    );

    tokio::time::sleep(Duration::from_millis(800)).await; // 等 shell 起来
    // 64KB 分帧发送（真实 xterm 粘贴形态；单帧 > 1MB 会撞 WS_MAX_FRAME_SIZE
    // 协议闸被服务端正确拒连）。
    for frame in payload.as_bytes().chunks(64 * 1024) {
        ws.send(WsMessage::Binary(frame.to_vec().into()))
            .await
            .expect("send paste frame");
    }
    read_until_marker(&mut ws, &marker, Duration::from_secs(90)).await;
    let _ = ws.close(None).await;
}

/// auth 帧失配 → auth_err ×3 后服务端断开（S26：升级层不再拒 401，
/// 凭据裁决下沉到首帧认证态机，镜像主 WS 语义）；正确 token 通过。
/// 失败的连接零执行体（spawn 在认证之后）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn auth_token_mismatch_rejected() {
    let _g = TEST_LOCK.lock().await;
    install_terminal_override();
    ensure_test_manager();

    let addr = start_server(make_state("sekret", None)).await;
    // 错误 token：auth_err ×3（每发必回）→ 耗尽上限断开。
    let mut ws = connect_pty_raw(addr).await;
    for _ in 0..3 {
        ws.send(WsMessage::Text(
            r#"{"type":"auth","token":"wrong"}"#.to_string().into(),
        ))
        .await
        .expect("send auth frame");
        let reply = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("auth_err reply within 3s")
            .expect("stream open")
            .expect("no ws error");
        match reply {
            WsMessage::Text(t) => assert_eq!(
                t.as_str(),
                nemesis_utils::ws_first_auth::AUTH_ERR_TEXT,
                "each wrong token must yield auth_err; got: {t}"
            ),
            other => panic!("expected auth_err text frame, got: {other:?}"),
        }
    }
    // 第 3 次失败耗尽上限：服务端断开（Close / 流结束 / 错误皆算）。
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match ws.next().await {
                None => return,
                Some(Ok(WsMessage::Close(_))) => return,
                Some(Err(_)) => return,
                Some(Ok(_)) => continue,
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "3rd failure must exhaust and disconnect");
    // 正确 token 放行（auth_ok 即断言，随后立即关闭）。
    let mut ws = connect_pty(addr, Some("sekret")).await;
    let _ = ws.close(None).await;
}

/// estop 触发 → 会话被 kill、socket 被服务端关闭（安全红线测试）。
///
/// 看门狗演进结论（CI windows-2022 连续楔死，本机零复现）：进程挂死
/// （reap 阻塞 runtime drop，已根修为裸线程）；nextest 硬杀 TIMEOUT；
/// 裸线程看门狗 abort 精确触发
/// （runtime 全员陷在同步代码里连 tokio timer 都转不动，fn 内 100s tokio
/// 看门狗再次未生效），并**证伪前置假设「nextest 对 crash 记 FAIL
/// 并回显捕获输出」**——进程 abort 后捕获输出随进程蒸发，CI 日志 stdout
/// tail 为空、标记号全失。四轮四种死法全部指向同一点：ConPTY 会话
/// **kill 路径**在 hosted runner 上不可靠（pty.rs reap 裸线程注释同源
/// ）；同轮优雅 close 的 roundtrip/401 测试全绿，佐证楔死只在 kill 面。
///
/// 处置（后）：与 cpal 音频测试同款 CI 双保险闸——
/// Windows CI 默认 SKIP（`NEMESISBOT_PTY_ESTOP_TESTS=1` 可 opt-in 复现），
/// Linux CI 与本机照常全量跑（Linux 走 Unix PTY 无 ConPTY，四连死仅
/// windows-2022）。取证结构保留备 opt-in 轮取证：fn 内 100s tokio
/// 看门狗（楔死时 timer 不转所以只在慢而非楔时生效）+ 裸 OS 线程 110s
/// 看门狗（不依赖 runtime，楔死时 abort 自曝，夹在 fn 内 100s 与 nextest
/// 120s 之间；panic 路径先解除 DONE——别在 unwind 中段补刀砸掉 FAIL 报告）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn estop_engage_kills_session() {
    // Windows hosted runner 双保险闸（见上）。放最前：早退
    // 时不留看门狗线程、不占 TEST_LOCK。
    #[cfg(windows)]
    {
        if !std::env::var("NEMESISBOT_PTY_ESTOP_TESTS").is_ok_and(|v| v == "1")
            && std::env::var("CI").is_ok_and(|v| v == "true")
        {
            eprintln!(
                "SKIP: estop→ConPTY kill 路径在 hosted windows runner 上四连楔死（100min+ 挂死/120s TIMEOUT×2/110s abort，本机不复现）— 补齐命令：设 NEMESISBOT_PTY_ESTOP_TESTS=1"
            );
            return;
        }
    }

    static MARKER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let mark = |n: u64, what: &str| {
        MARKER.store(n as usize, std::sync::atomic::Ordering::SeqCst);
        eprintln!("[estop-test] {n} {what}");
    };

    // 裸线程看门狗：spawn 在 TEST_LOCK 之前（楔死可能发生在等锁）。
    std::thread::spawn(|| {
        for _ in 0..110 {
            if DONE.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        let last = MARKER.load(std::sync::atomic::Ordering::SeqCst);
        eprintln!(
            "[estop-test] 裸线程看门狗 110s 触发：runtime 楔死（fn 内 tokio 看门狗未生效），最后标记 {last}"
        );
        std::process::abort();
    });

    let _g = TEST_LOCK.lock().await;
    mark(1, "TEST_LOCK 已持，装夹具");

    let body = async {
        install_terminal_override();
        ensure_test_manager();

        let estop = Arc::new(nemesis_agent::estop::EstopState::new());
        let addr = start_server(make_state("", Some(estop.clone()))).await;
        mark(2, "server 就绪，连 WS（≤15s）");
        let mut ws = tokio::time::timeout(Duration::from_secs(15), connect_pty(addr, None))
            .await
            .expect("ws connect 在 15s 内应完成（超时=挂点在握手）");
        mark(3, "WS 已连，500ms 后触发急停");

        tokio::time::sleep(Duration::from_millis(500)).await;
        estop.trigger();
        mark(4, "急停已触发，等会话关闭（≤10s）");

        // 服务端 kill 会话后关 socket：期待 Close 帧或流结束（10s 内）。
        let closed = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                match ws.next().await {
                    None => return,
                    Some(Ok(WsMessage::Close(_))) => return,
                    Some(Ok(_)) => continue, // shell 输出帧（提示语等）忽略
                    Some(Err(_)) => return,
                }
            }
        })
        .await;
        mark(
            5,
            &format!(
                "close-wait 结束 closed={}（test fn 完，runtime drop 开始）",
                closed.as_ref().map(|_| "Ok").unwrap_or("Timeout")
            ),
        );
        assert!(closed.is_ok(), "session must be killed after estop");
    };

    // 100s 看门狗：< nextest scoped 120s 硬杀；Elapsed = fn 卡在 MARKER 之后
    // 的无界段（装夹具/server/trigger 同步路径），panic 让 nextest 记 FAIL
    // 并回显捕获输出（含最后标记）。panic 前先解除裸线程看门狗——别在
    // unwind 中段被 abort 补刀砸掉 FAIL 报告。
    if tokio::time::timeout(Duration::from_secs(100), body)
        .await
        .is_err()
    {
        let last = MARKER.load(std::sync::atomic::Ordering::SeqCst);
        DONE.store(true, std::sync::atomic::Ordering::SeqCst);
        panic!(
            "[estop-test] fn 本体 100s 未完成（nextest 120s 硬杀前自曝）——挂点在标记 {last} 之后的同步段（0=装夹具/server 前，4=estop.trigger 同步路径嫌疑最大）"
        );
    }
    DONE.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// 超限消息在认证前推入 → 服务端在消息组装阶段即拒（协议级 4MB 单消息
/// 上限，BUG-20261203-039）→ 连接断开，绝不全量缓冲 64MB 默认形态。
/// 断开语义：读侧 Err（Space limit）或流结束皆算——tungstenite 超限走
/// 协议错误路径，axum 侧 authenticate_socket 的 Ok(Some(Err)) 臂诚实收场。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_message_before_auth_disconnects() {
    let _g = TEST_LOCK.lock().await;
    install_terminal_override();
    ensure_test_manager();

    let addr = start_server(make_state("sekret", None)).await;
    let mut ws = connect_pty_raw(addr).await;
    // 5MB 文本帧（> 4MB 单消息上限）：未认证连接直接推——修复前这条会被
    // axum/tungstenite 默认 64MB 上限放行全量缓冲后再谈认证。
    let oversized = "x".repeat(5 * 1024 * 1024);
    let send = ws.send(WsMessage::Text(oversized.into()));
    // 发送端可能因服务端提前断开而报错——两种结局都可接受，别让 send
    // 的 Err 淹掉断言本体。
    let _send_res = tokio::time::timeout(Duration::from_secs(10), send).await;
    // 服务端必须在消息组装/解析阶段拒绝（连接死），而不是回 auth_err
    // 继续等帧。
    let closed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match ws.next().await {
                None => return,
                Some(Ok(WsMessage::Close(_))) => return,
                Some(Err(_)) => return,
                Some(Ok(_)) => continue,
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "oversized pre-auth message must get the connection killed (protocol-level cap)"
    );
}
