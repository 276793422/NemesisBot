//! （devtool-upgrade）：WS PTY 内嵌终端（dashboard 终端 tab）。
//!
//! **人工通道，与后台注册表是两回事**：（background_registry）是
//! agent 通道——agent 发起 `background_start`/`output`/`kill`，注册表管
//! 生命周期；本模块是**人工通道**——dashboard 用户在浏览器里开交互终端
//! （xterm.js ↔ ConPTY/Unix PTY），不经 agent loop、不进工具注册表、
//! agent 不可见。两者共享的只有 estop（触发即 kill 全部 PTY 会话）与
//! 审计（各自落盘）。
//!
//! **安全模型（双闸 + 审计 + estop）**：
//! 1. `terminal` cargo feature（编译闸，IoT 裁剪可关）；
//! 2. `config.json` `terminal.enabled`（默认 **false**，运行闸）；
//! 3. 全 I/O 审计：`<workspace>/logs/terminal/pty_<ts>_<id>.log` 记录
//!    每帧输入/输出字节（**含回显的密码类输入**——文件头诚实注记）；
//! 4. estop 订阅：急停触发 → 全部 PTY 会话立即 kill。
//!
//! 诚实边界：交互 shell 无法逐命令审批（会话内 keystroke 不可能过安全
//! 8 层）、`restrict_to_workspace` 约不住 `cd`。信任级 = 「dashboard 登录
//! 用户」——远程可达性是 `!cmd` 本地 CLI 没有的差异，靠 token 闸 +
//! 双闸 + 审计补偿。
//!
//! **协议**：独立 WS 端点 `/ws/pty`（S26 首帧认证：连接后先发
//! `{"type":"auth","token":"..."}` 帧——协议核心单一真相源
//! `nemesis_utils::ws_first_auth`，引导态空 token 放行；认证通过才 spawn
//! shell）。Binary 帧 = PTY 原始字节（免 base64）；Text 帧 = control JSON：
//! `{"type":"resize","cols":N,"rows":N}` / `{"type":"ping"}`（回 pong）。
//! 断连 = kill 会话（v1 无会话驻留/重连附接）。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::IntoResponse;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use crate::api_handlers::AppState;

/// 初始 PTY 尺寸（前端连上后立即 resize 到实际视口）。
const INITIAL_COLS: u16 = 120;
const INITIAL_ROWS: u16 = 30;

// 会话管理器（estop kill + 满员闸的挂点）

/// 一条会话的终止句柄（portable-pty `clone_killer()` 的产物，专为跨线程
/// kill 设计——会话任务自己等子进程退出，管理器只管杀）。
struct PtySessionHandle {
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
}

/// PTY 会话管理器：注册表 + 满员闸 + estop kill-all 挂点。
///
/// 挂在模块级 [`PTY_MANAGER`]（OnceLock，`ensure_manager` 幂等初始化）——
/// 不进 `AppState`（字面量构造点遍布 69 个测试文件，加字段 = 全库爆破，
/// 同 commands_registry 先例）。
pub struct PtySessionManager {
    inner: Mutex<HashMap<u64, PtySessionHandle>>,
    next_id: AtomicU64,
    /// shell 工作目录（通常是 workspace；None = 继承进程 cwd）。
    workspace: Option<String>,
}

impl PtySessionManager {
    pub fn new(workspace: Option<String>) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            workspace,
        })
    }

    /// 注册会话；满员（`max_sessions`）返回 None。
    fn register(
        &self,
        killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
        max_sessions: u32,
    ) -> Option<u64> {
        let mut map = self.inner.lock().ok()?;
        if map.len() >= max_sessions as usize {
            return None;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        map.insert(id, PtySessionHandle { killer });
        Some(id)
    }

    fn unregister(&self, id: u64) {
        if let Ok(mut map) = self.inner.lock() {
            map.remove(&id);
        }
    }

    /// 当前会话数（Dashboard/诊断用）。
    pub fn session_count(&self) -> usize {
        self.inner.lock().map(|m| m.len()).unwrap_or(0)
    }

    /// kill 全部会话（estop 直杀 + 停机收尾路径；单会话断连走
    /// SessionGuard unregister + 会话任务内 kill，不经这里）。
    /// 返回收杀会话数（幂等：清场后再次调用返回 0）。
    pub fn kill_all(&self) -> usize {
        let map = match self.inner.lock() {
            Ok(mut m) => std::mem::take(&mut *m),
            Err(_) => return 0,
        };
        let n = map.len();
        for (id, mut h) in map {
            tracing::info!("[Pty] estop/session-sweep killing session {id}");
            let _ = h.killer.kill();
        }
        n
    }
}

static PTY_MANAGER: OnceLock<Arc<PtySessionManager>> = OnceLock::new();

/// 幂等初始化模块级管理器（server 装配时调用；重复调用不覆盖）。
pub fn ensure_manager(workspace: Option<String>) -> Arc<PtySessionManager> {
    PTY_MANAGER
        .get_or_init(|| PtySessionManager::new(workspace))
        .clone()
}

fn manager() -> Option<&'static Arc<PtySessionManager>> {
    PTY_MANAGER.get()
}

/// 宿主侧会话直杀：estop 触发（gateway 侧 watcher，post_agent.rs，与
/// vm-display 同款纪律）与 gateway 优雅停机收尾（run_runtime Step 24，
/// BUG-20261126-098）共用。两个触发面是同一机理根因的两个表现：会话
/// 任务的收尾 tail（child.kill + reap 线程）只在 select 循环正常 break
/// 时执行——estop 下 stalled client 的会话自醒（select 循环内 estop
/// watch）在 `socket.send().await`（客户端 TCP 背压——网络挂起/浏览器
/// 休眠是常态）期间不被轮询；停机下 runtime 把会话 future 整体 drop，
/// tail 根本不运行（SessionGuard Drop 只摘牌不 kill）。模块头安全声明
/// 「急停触发 → 全部 PTY 会话立即 kill」与停机链「子进程不 gateway
/// 存活」（LSP C5 同款）必须有宿主侧兜底直杀。返回收杀会话数。
pub fn kill_all_sessions() -> usize {
    match manager() {
        Some(mgr) => mgr.kill_all(),
        None => 0,
    }
}

// 配置解析 + shell 选择

/// 运行闸 + 参数（每次升级连接时读进程级 config store；store 写路径
/// （dashboard / config.set_field）热生效，裸改盘不可见、需重启或经
/// dashboard 保存。BUG-20261214-007：原注「fresh-read config.json，
/// 改盘即生效」与机制不符——实读 `load_live()` 内存快照，非磁盘）。
/// enabled=false（或 config 整个缺席）→ None = 端点 404。
fn read_terminal_config() -> Option<nemesis_config::TerminalConfig> {
    #[cfg(test)]
    {
        // 测试注入点优先——pty 单测**不安装进程级 config store**（原因见
        // [`TEST_TERMINAL_CFG`] 与 tests.rs 顶部说明）。
        if let Some(overridden) = TEST_TERMINAL_CFG.get() {
            return overridden.clone();
        }
    }
    let cfg = nemesis_config::load_live()?.terminal.unwrap_or_default();
    cfg.enabled.then_some(cfg)
}

/// 测试注入点（仅 `terminal` feature 的测试编译进本 crate）：pty 单测把
/// terminal 配置放这里，而不是 `set_global` 装进程级 store——config 全局
/// OnceLock first-wins 首装不可拆卸，装上后同 binary 里 models.rs
/// `load_config` 的全局优先分支（`load_live()` 短路、忽略 home）会把依赖
/// home 隔离的既有测试（handlers::tests 的 stress_* 家族）整体劫持到测试
/// 夹具上（stress_100_* 三连红的根因，根修）。
#[cfg(test)]
static TEST_TERMINAL_CFG: OnceLock<Option<nemesis_config::TerminalConfig>> = OnceLock::new();

/// shell 选择：config `terminal.shell` 覆盖 > Windows powershell >
/// Unix `$SHELL` > `/bin/sh`。
fn resolve_shell(override_shell: Option<&str>) -> String {
    if let Some(s) = override_shell {
        return s.to_string();
    }
    #[cfg(windows)]
    {
        "powershell.exe".to_string()
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string())
    }
}

// WS 升级 + 会话泵

/// `/ws/pty` 升级入口：编译闸（feature）→ drive-by 闸 → 运行闸（config）→
/// 满员闸在 spawn 后 `register` 处。凭据闸下沉到首帧认证态机（S26：
/// token 不进 URL——pty 是 drive-by 面上最重的门，凭据一样不进访问日志）。
pub(crate) async fn handle_pty_upgrade(
    ws: WebSocketUpgrade,
    headers: axum::http::HeaderMap,
    State(state): State<Arc<AppState>>,
) -> axum::response::Response {
    // drive-by 闸（BUG-20261130-093）：引导凭据态 Origin 校验——
    // /ws/pty 直通 shell，是 drive-by 面上最重的一扇门（PTY 会话内
    // 命令不经安全审批管线）。
    if let Err(resp) = crate::ws_gate::driveby_gate(&state, &headers) {
        return resp;
    }
    // 运行闸：config.json terminal.enabled（默认 false）。端点关闭时
    // 404——不向未启用者暴露探测面。
    let Some(cfg) = read_terminal_config() else {
        return (axum::http::StatusCode::NOT_FOUND, "terminal disabled").into_response();
    };
    let Some(mgr) = manager() else {
        return (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "pty manager not wired",
        )
            .into_response();
    };
    // 连接时刻已处急停 → 拒绝（不 spawn 新执行体）。
    if state.estop.as_ref().is_some_and(|e| e.is_engaged()) {
        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "estop engaged").into_response();
    }
    // 协议级消息/帧上限（BUG-20261203-039，主 /ws 同款硬化同步到本面）：
    // 认证态机对入站帧是全量缓冲读——axum 默认 64MB 单消息 = 未认证连接
    // 的廉价 DoS 放大器。PTY 输入是按键/粘贴与 control JSON，4MB 远超合法帧。
    let ws = ws
        .max_message_size(nemesis_utils::ws_first_auth::WS_MAX_MESSAGE_SIZE)
        .max_frame_size(nemesis_utils::ws_first_auth::WS_MAX_FRAME_SIZE);
    ws.on_upgrade(move |socket| handle_pty_socket(socket, state, mgr.clone(), cfg))
}

/// control 帧（Text）解析：resize / ping。
fn parse_control(text: &str) -> Control {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(v) => match v.get("type").and_then(|t| t.as_str()) {
            Some("resize") => {
                let cols = v
                    .get("cols")
                    .and_then(|c| c.as_u64())
                    .unwrap_or(INITIAL_COLS as u64) as u16;
                let rows = v
                    .get("rows")
                    .and_then(|r| r.as_u64())
                    .unwrap_or(INITIAL_ROWS as u64) as u16;
                // 钳制到合理范围（防 0 / 疯狂值撑爆缓冲）。
                let cols = cols.clamp(2, 500);
                let rows = rows.clamp(2, 200);
                Control::Resize { cols, rows }
            }
            Some("ping") => Control::Ping,
            _ => Control::Ignore,
        },
        Err(_) => Control::Ignore,
    }
}

enum Control {
    Resize { cols: u16, rows: u16 },
    Ping,
    Ignore,
}

/// 审计文件句柄（None = 无 workspace，审计缺席 + 启动时 warn）。
struct AuditWriter {
    file: Option<std::fs::File>,
    /// 活跃守卫（BUG-20261126-112）：连接生命周期内句柄常开 = 路径在册，
    /// logs_sweeper 的 terminal TTL 清扫（7 天）删除前查
    /// [`nemesis_utils::active_files::is_active`] 跳过——静默会话的审计
    /// 日志 mtime 早过期，Unix unlink 不受打开句柄阻挡。随结构体退场注销。
    _active: Option<nemesis_utils::active_files::ActiveFile>,
}

impl AuditWriter {
    fn open(workspace: Option<&str>, shell: &str, conn_id: u64) -> Self {
        let Some(ws) = workspace else {
            tracing::warn!("[Pty] session {conn_id} opened without workspace — audit disabled");
            return Self {
                file: None,
                _active: None,
            };
        };
        let dir = PathBuf::from(ws).join("logs").join("terminal");
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!("[Pty] audit dir create failed: {e}");
            return Self {
                file: None,
                _active: None,
            };
        }
        let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
        let path = dir.join(format!("pty_{ts}_{conn_id}.log"));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
        if let Some(mut f) = file {
            // 头部：诚实注记审计语义（std::fs 同步写，无 tokio 写缓冲
            // 家族风险；帧级 append 即落盘）。
            let header = format!(
                "# NemesisBot PTY audit\n# shell: {shell}\n# started: {}\n# 注意：全部输入/输出字节（含回显的密码类输入）都会记录在此。\n",
                chrono::Local::now().to_rfc3339()
            );
            let _ = f.write_all(header.as_bytes());
            Self {
                file: Some(f),
                _active: Some(nemesis_utils::active_files::ActiveFile::acquire(path)),
            }
        } else {
            tracing::warn!("[Pty] audit file open failed: {}", path.display());
            Self {
                file: None,
                _active: None,
            }
        }
    }

    /// 记一帧：dir = b"I"（客户端输入）/ b"O"（PTY 输出）。
    fn frame(&mut self, dir: &[u8], data: &[u8]) {
        if let Some(f) = self.file.as_mut() {
            let _ = f.write_all(&[b'[', dir[0], b']', b' ']);
            let _ = f.write_all(data);
            let _ = f.write_all(b"\n");
        }
    }
}

/// 会话守卫：任何退出路径（含 panic unwind）都保证摘牌。
struct SessionGuard {
    mgr: Arc<PtySessionManager>,
    id: u64,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.mgr.unregister(self.id);
    }
}

async fn handle_pty_socket(
    socket: WebSocket,
    state: Arc<AppState>,
    mgr: Arc<PtySessionManager>,
    cfg: nemesis_config::TerminalConfig,
) {
    // —— S26 首帧认证态机（token 不进 URL）：认证通过才 spawn shell
    // （认证失败的连接一个执行体都不产生）。10s 超时 + 3 次失败断开。
    let auth_token = state.auth_token.clone();
    let socket = match crate::ws_auth::authenticate_socket(socket, "Pty", |frame| {
        // token 校验是恒时比较（内存操作）——同步裁决包 ready future 即可
        // （异步化签名 BUG-20261205-064：主 WS pwd 臂需 spawn_blocking）。
        Box::pin(std::future::ready(if auth_token.is_empty() {
            // 引导态空 token 放行（drive-by 闸已在 upgrade 期把关）。
            Ok(())
        } else {
            let supplied = frame.token.as_deref().unwrap_or_default();
            if crate::api_handlers::verify_token(supplied, &auth_token) {
                Ok(())
            } else {
                tracing::warn!("[Pty] first-frame authentication failed");
                Err(())
            }
        }))
    })
    .await
    {
        Some((s, ())) => s,
        None => return,
    };
    let mut socket = socket;
    let shell = resolve_shell(cfg.shell.as_deref());
    let cwd = mgr.workspace.clone().map(PathBuf::from);

    // 开 PTY + spawn shell。
    let pty_system = native_pty_system();
    let pair = match pty_system.openpty(PtySize {
        rows: INITIAL_ROWS,
        cols: INITIAL_COLS,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        Ok(p) => p,
        Err(e) => {
            let _ = socket
                .send(Message::Text(format!("pty open failed: {e}").into()))
                .await;
            return;
        }
    };
    let mut cmd = CommandBuilder::new(&shell);
    if let Some(cwd) = &cwd {
        cmd.cwd(cwd);
    }
    #[cfg(not(windows))]
    cmd.env("TERM", "xterm-256color");
    let mut child = match pair.slave.spawn_command(cmd) {
        Ok(c) => c,
        Err(e) => {
            let _ = socket
                .send(Message::Text(format!("shell spawn failed: {e}").into()))
                .await;
            return;
        }
    };
    // slave 用完即弃（spawn 后持有会挡 EOF 语义）。
    drop(pair.slave);

    // 满员闸。
    let Some(conn_id) = mgr.register(child.clone_killer(), cfg.max_sessions) else {
        let _ = socket
            .send(Message::Text(
                format!("终端会话数已达上限（{}），拒绝新连接。", cfg.max_sessions).into(),
            ))
            .await;
        let _ = child.kill();
        return;
    };
    let _guard = SessionGuard {
        mgr: mgr.clone(),
        id: conn_id,
    };
    tracing::info!(
        "[Pty] session {conn_id} opened (shell={shell}, cwd={})",
        cwd.as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    );

    let mut reader = match pair.master.try_clone_reader() {
        Ok(r) => r,
        Err(e) => {
            let _ = socket
                .send(Message::Text(format!("pty reader failed: {e}").into()))
                .await;
            // 失败臂不得泄漏子进程：child 已注册但 guard Drop 只摘牌不
            // kill——kill_all 够不到已摘牌句柄，shell
            // 会成为孤儿。与正常路径收尾同形：kill + 裸线程 reap。
            let _ = child.kill();
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return;
        }
    };
    let writer = match pair.master.take_writer() {
        Ok(w) => w,
        Err(e) => {
            let _ = socket
                .send(Message::Text(format!("pty writer failed: {e}").into()))
                .await;
            let _ = child.kill();
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return;
        }
    };
    let master = pair.master;
    let mut audit = AuditWriter::open(mgr.workspace.as_deref(), &shell, conn_id);

    // 读泵：PTY master → channel（阻塞 Read 放独立线程）。有界通道（256
    // chunk × 8KB ≈ 2MB 上限）+ blocking_send 提供背压：WS 慢消费时读泵
    // 阻塞 → PTY pipe 满 → shell 输出被 OS 流控；unbounded 形态在 WS 慢/
    // 挂起时把全部 shell 输出无限堆进宿主内存。
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(256);
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    // std 线程内 blocking_send 合法；receiver drop（会话
                    // 结束）→ Err → 线程退出。
                    if out_tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    // 写泵：channel → PTY master writer（Write 放独立线程，ws 侧只投递）。
    // BUG-20261207-012：有界通道（256×8KB≈2MB，与读泵同量纲——BUG-20261029-162
    // 只修了读向，本向无界时 PTY 停止消费会把全部客户端输入堆进宿主内存）；
    // 写泵死亡 → blocking_recv None → 线程退场，会话侧 send Err 收尾（不静默吞键）。
    let (in_tx, mut in_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(256);
    std::thread::spawn(move || {
        let mut writer = writer;
        while let Some(chunk) = in_rx.blocking_recv() {
            if writer.write_all(&chunk).is_err() {
                break;
            }
        }
    });

    // estop 订阅：急停触发 → 立即 kill 本会话。
    let mut estop_rx: Option<tokio::sync::watch::Receiver<bool>> =
        state.estop.as_ref().map(|e| e.subscribe());
    // 订阅竞态封口：upgrade 闸（estop 已触发 → 503 拒升级）之后、订阅落定
    // 之前 estop 仍可能触发——watch 新接收端的初始标记就是当前值，
    // changed() 对「订阅前已发生的触发」永不再通知，会话会漏杀。急停语义
    // =冻结一切执行体，晚到的会话也要杀：入口显式查一次当前值作种子。
    let mut estop_kill = estop_rx.as_ref().is_some_and(|rx| *rx.borrow());

    loop {
        if estop_kill {
            tracing::info!("[Pty] estop engaged — killing session {conn_id}");
            audit.frame(b"E", b"estop");
            let _ = child.kill();
            break;
        }
        tokio::select! {
            biased;
            // estop 优先（急停语义 = 冻结一切执行体）。
            maybe = async {
                match estop_rx.as_mut() {
                    Some(rx) => rx.changed().await.ok(),
                    None => std::future::pending().await,
                }
            } => {
                let engaged = estop_rx
                    .as_ref()
                    .map(|rx| *rx.borrow())
                    .unwrap_or(false);
                if maybe.is_some() && engaged {
                    estop_kill = true;
                    continue;
                }
                // release（engaged=false）不打断会话。
            }
            data = out_rx.recv() => {
                match data {
                    Some(chunk) => {
                        audit.frame(b"O", &chunk);
                        if socket.send(Message::Binary(chunk.into())).await.is_err() {
                            break;
                        }
                    }
                    // PTY 关闭（shell 退出）→ 会话结束。
                    None => break,
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Binary(b))) => {
                        audit.frame(b"I", &b);
                        // BUG-20261207-012：8KB 分片（帧可达 4MB 消息上限，不
                        // 分片则通道字节上界失控）+ send().await 背压——PTY
                        // 停止消费时本臂挂起 → WS 停止 recv → TCP 背压暂停
                        // 客户端；写泵死亡 → Err → 会话收尾。
                        let mut input_dead = false;
                        for chunk in b.chunks(8192) {
                            if in_tx.send(chunk.to_vec()).await.is_err() {
                                input_dead = true;
                                break;
                            }
                        }
                        if input_dead {
                            break;
                        }
                    }
                    Some(Ok(Message::Text(t))) => match parse_control(&t) {
                        Control::Resize { cols, rows } => {
                            let _ = master.resize(PtySize {
                                rows,
                                cols,
                                pixel_width: 0,
                                pixel_height: 0,
                            });
                        }
                        Control::Ping => {
                            let _ = socket.send(Message::Text("{\"type\":\"pong\"}".into())).await;
                        }
                        Control::Ignore => {}
                    },
                    // BUG-20261128-015 同族：tungstenite 收到 Close 已把回帧
                    // auto-queue 进 additional（read 循环入口 flush 冲出），
                    // 直接 break + drop 会把回帧闷死在队列里，对端只收到 TCP
                    // 断开（RFC 6455 §5.5.1 双向握手未完成，close code 失真
                    // 1006）。继续 recv 驱动回帧冲出：recv 返回 None =
                    // ConnectionClosed = 握手完成（tungstenite 文档钦定收尾
                    // 模式）。带护栏：对端 Close 后 TCP 悬挂不 FIN 的异常场景
                    // 不能挂死会话收尾。
                    Some(Ok(Message::Close(_))) => {
                        let drain_deadline =
                            tokio::time::Instant::now() + std::time::Duration::from_secs(5);
                        while tokio::time::Instant::now() < drain_deadline {
                            match tokio::time::timeout(
                                std::time::Duration::from_secs(5),
                                socket.recv(),
                            )
                            .await
                            {
                                Ok(Some(Ok(_))) => continue,
                                _ => break,
                            }
                        }
                        break;
                    }
                    None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }

    // 清理：摘牌（guard Drop）+ kill + reap。reap 用裸线程而非 tokio
    // blocking 池：Runtime drop 会等 in-flight blocking task——若 kill 在
    // 某些平台上未真正终止 ConPTY 子进程（CI windows-2022 镜像，
    // 本机不复现），wait() 永不返回，测试进程随 runtime drop 一起挂死
    // （CI estop_engage_kills_session 100min+ SLOW 的
    // 根因；断言本身 10s 有界，挂的是进程退出）。裸线程不阻塞 runtime
    // drop，进程照常退出；wait 结果本就无人消费，纯 reap。
    let _ = child.kill();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    tracing::info!("[Pty] session {conn_id} closed");
}

#[cfg(all(test, feature = "terminal"))]
mod tests;

// AGT 覆盖率批次：AuditWriter 三臂（workspace 往返 / 审计
// 目录创建失败 / 无 workspace）、连接时刻已处急停的 503 升级闸、会话内
// control 帧（resize / ping→pong / 未知忽略 / WS Pong）与 shell 退出收尾。
// 结构性豁免见 agt_tests 文件头注。
#[cfg(all(test, feature = "terminal"))]
mod agt_tests;
