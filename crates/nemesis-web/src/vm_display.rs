//! ③（网关守门面，VNC 无知 shim）：`/ws/vm-display` WS 端点。
//!
//! **本模块对 VNC/RFB 无知**：它是 dashboard 浏览器与 plugin-vm 插件之间的
//! 帧中继——不解析 RFB、不碰 QEMU、不持有 VM 状态。字节面 =
//! 浏览器 WS Binary 帧 ⇄ 插件回环 TCP（长度前缀帧协议，见下方「与插件的
//! 线协议」）。VNC 语义（RFB 握手/像素格式/键鼠事件、per-session readonly
//! 过滤）全部住在插件里；主二进制增量只有本 shim ≈ 数十 KB（体积纪律：
//! 可选显示面不进主二进制——noVNC 前端动态 import、plugin-vm 独立 cdylib、
//! 本模块 feature 门控三线一致）。
//!
//! **安全模型（与 PTY 同款信任级 = dashboard 登录用户）**：
//! 1. `vm-display` cargo feature（编译闸，IoT 裁剪可关）；
//! 2. `config.json` `executor.vm.display` 运行闸：非 `"vnc"` → 404（端点
//!    关闭不暴露探测面，PTY enabled=false 同款）；
//! 3. 首帧认证（S26，[`crate::ws_auth`]）：连接后先发 auth 帧校验
//!    dashboard token（未配 token = 引导态放行）；通过才连插件回环
//!    TCP / 启动 RFB 桥——token 不进 URL（代理/访问日志泄露面）；
//! 4. 插件闸：plugin-vm 未装载/未握手 → **诚实 501「显示插件未安装」**
//!    （display=vnc 是显式开启，用户值得知道差在哪一环，而不是 404 混过去）；
//! 5. estop 闸：连接时刻已触发 → 503 拒升级；会话中触发 → 立即断连
//!    （急停语义 = 冻结一切执行体，显示通道含其中——屏幕看到的内容也是
//!    执行体状态的延伸）；
//! 6. 并发上限：[`MAX_DISPLAY_SESSIONS`]（PTY max_sessions 模式的定数版）；
//! 7. **readonly 是插件侧 per-session 语义**：mode=ro 时插件丢弃 RFB
//!    client→server 写类消息（KeyEvent/PointerEvent/ClientCutText）。QEMU
//!    层的 `-vnc...,readonly` 不用（会锁死所有 viewer 且改档要重启 VM）。
//!
//! **与插件的线协议**（网关是唯一 WS 演讲者）：网关作为 TCP 客户端连插件
//! 回环监听（[`VmDisplayEndpoint::listen_port`]，插件 init 时经 vtable 上报
//! 并经本模块 [`set_endpoint`] 落槽）。①握手：一行 JSON meta（`\n` 结尾）：
//! `{"session_id","agent_id","mode"}`；②此后双向均为 4 字节大端长度前缀帧
//! （网关→插件 = RFB client→server 字节；插件→网关 = RFB server→client
//! 字节，插件侧从 QEMU VNC 口泵出后重帧）。长度前缀给 meta 定界 + 双向
//! 审计/限额钩子一个自然帧界；上限见 [`MAX_FRAME_BYTES`]。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::IntoResponse;
use futures::SinkExt;
use serde::Deserialize;

use crate::api_handlers::AppState;

/// 并发显示会话上限（PTY max_sessions 模式的定数版：显示通道是单人观察面
/// dashboard 用户盯一块屏，4 路已覆盖「多 agent 并行 + 对比观察」；
/// 不新增 config 键，真需求出现再配置化）。
const MAX_DISPLAY_SESSIONS: usize = 4;

/// 单帧字节上限：上行（浏览器→插件）1 MiB——RFB client→server 消息只有
/// 键鼠/剪贴板/像素格式，剪贴板贴大文本是最坏情形；下行 16 MiB——RFB
/// 首帧全屏更新理论可到宽×高×4 字节（1920x1080 ≈ 8.3 MB），上限兜住
/// 失常/恶意插件，正常增量 tile 远小于此。
const MAX_UPSTREAM_FRAME: usize = 1024 * 1024;
const MAX_DOWNSTREAM_FRAME: usize = 16 * 1024 * 1024;
/// 下行帧队列深度（插件 → 浏览器方向）。有界 = 慢/冻结客户端下积压封顶
/// （最坏 8 × 16MiB 单帧上限 = 128MiB 硬上界；正常增量 tile KB 级）；
/// 旧 unbounded 形态会把整条 RFB 流全吞进内存。满 = 丢最新帧 + 限频
/// 计数（画面流「后来居上」语义下丢帧自愈；冻结客户端由写超时断连）。
const DISPLAY_OUT_CAPACITY: usize = 8;
/// 上行帧队列深度（浏览器 → 插件方向）。有界 = 插件冻结（回环 TCP 写
/// 停）时积压封顶（64 × 1MiB 上行单帧上限 = 硬上界；正常键鼠事件字节级）。
/// 满 = 会话关闭——RFB 上行顺序事件流不可静默丢帧，堵死即诚实断开。
const DISPLAY_IN_CAPACITY: usize = 64;
/// 下行 ws 写超时：冻结客户端（TCP 零窗口/浏览器挂起）会把裸 send 永久
/// 挂住——会话任务停在 arm body 里，estop watch 与 kill 通知全不被轮询
/// （estop 面有 kill_all 带外 abort 兜底，会话槽位/内存的无限期占用则
/// 只有此超时能解）。超时 = 断会话释放槽位，对齐通道家族
/// WS_WRITE_TIMEOUT_SECS=30s。
const DISPLAY_SEND_TIMEOUT_SECS: u64 = 30;

// 插件端点槽 + 会话管理器（模块级 OnceLock，PTY 同款——不进 AppState）

/// plugin-vm 握手产物（宿主 loader 填 [`set_endpoint`]）。
#[derive(Debug, Clone)]
pub struct VmDisplayEndpoint {
    /// 插件回环监听端口（插件自选空闲端口后上报；网关只连 127.0.0.1）。
    pub listen_port: u16,
    /// 插件上报的 ABI 版本（双向版本闸的插件侧半边；host loader 已闸过
    /// 相等性，这里留档可观测）。
    pub plugin_abi_version: u32,
}

static DISPLAY_ENDPOINT: OnceLock<VmDisplayEndpoint> = OnceLock::new();

/// 宿主 loader 装载 plugin-vm 成功后调用（first-wins：同端口重报 = 幂等
/// Ok（同一插件重复握手）；不同端口 = 拒绝——插件热重载走 gateway 重启，
/// 不做运行时换端）。
pub fn set_endpoint(ep: VmDisplayEndpoint) -> Result<(), String> {
    match DISPLAY_ENDPOINT.get_or_init(|| ep.clone()) {
        existing if existing.listen_port == ep.listen_port => Ok(()),
        existing => Err(format!(
            "vm-display 端点已被占用（已有插件监听 127.0.0.1:{}，新上报端口 {}）",
            existing.listen_port, ep.listen_port
        )),
    }
}

/// 插件端点读取（`vm.display.status` 能力探针消费——None = 插件未装载）。
pub(crate) fn endpoint() -> Option<&'static VmDisplayEndpoint> {
    DISPLAY_ENDPOINT.get()
}

/// 显示会话管理器：注册表（并发上限 + estop 断连挂点）。kill 语义双臂：
/// per-session kill 通道（watch）通知可轮询的会话循环优雅退出 + 在跑任务
/// 句柄带外直接 abort（停在 `socket.send().await` 的会话循环——客户端 TCP
/// 背压，长连接常态——观察不到 watch 通知，PTY BUG-20261031-234 同款失败
/// 形态；PTY 无子进程可杀的面用直接 abort 等价解）。abort 在 await 点取消
/// future，SessionGuard Drop 照常执行摘牌，泵任务随通道关闭自然退场。
/// 注册发生在会话循环起跑前，无「kill 晚到漏杀」窗口（watch 种子值再兜
/// 一层，PTY 同款纪律）。
pub struct VmDisplayManager {
    inner: Mutex<HashMap<u64, tokio::sync::watch::Sender<bool>>>,
    /// 在跑会话任务的带外终止句柄（estop 杀链的执行面）。track 时顺带
    /// 修剪已完结句柄——正常退出的会话不留尸，Vec 不随 gateway 寿命累积。
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    next_id: AtomicU64,
}

impl VmDisplayManager {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(HashMap::new()),
            tasks: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
        })
    }

    /// 登记会话任务句柄（升级闭包 spawn 会话体后调用）。带外持有——
    /// [`Self::kill_all`] 直接 abort，不等会话循环自己看到 kill 通知。
    fn track(&self, task: tokio::task::JoinHandle<()>) {
        if let Ok(mut list) = self.tasks.lock() {
            list.retain(|t| !t.is_finished());
            list.push(task);
        }
    }

    /// 在册任务句柄数（测试观测面）。
    #[cfg(test)]
    fn tracked_len(&self) -> usize {
        self.tasks.lock().map(|l| l.len()).unwrap_or(0)
    }

    /// 注册会话；满员返回 None。
    fn register(&self, kill_tx: tokio::sync::watch::Sender<bool>, max: usize) -> Option<u64> {
        let mut map = self.inner.lock().ok()?;
        if map.len() >= max {
            return None;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        map.insert(id, kill_tx);
        Some(id)
    }

    fn unregister(&self, id: u64) {
        if let Ok(mut map) = self.inner.lock() {
            map.remove(&id);
        }
    }

    pub fn session_count(&self) -> usize {
        self.inner.lock().map(|m| m.len()).unwrap_or(0)
    }

    /// kill 全部会话（estop / 停机路径）。双臂：kill 通知（可轮询的会话
    /// 循环优雅退出——摘牌走 SessionGuard）+ 带外 abort（停在 send 上的
    /// 会话循环看不到通知，直接终止任务）。返回被 abort 的任务句柄
    /// （调用方通常丢弃——abort 已请求，drop 只是 detach；测试 join 验证
    /// 终止）。接收端已全部 drop 的会话（本就在退出中）send Err 静默跳过。
    pub fn kill_all(&self) -> Vec<tokio::task::JoinHandle<()>> {
        if let Ok(mut m) = self.inner.lock() {
            for tx in m.drain().map(|(_, tx)| tx) {
                let _ = tx.send(true);
            }
        }
        let tasks = self
            .tasks
            .lock()
            .map(|mut l| std::mem::take(&mut *l))
            .unwrap_or_default();
        for t in &tasks {
            t.abort();
        }
        tasks
    }
}

static DISPLAY_MANAGER: OnceLock<Arc<VmDisplayManager>> = OnceLock::new();

fn manager() -> &'static Arc<VmDisplayManager> {
    DISPLAY_MANAGER.get_or_init(VmDisplayManager::new)
}

/// estop / 停机路径断连入口（nemesisbot 宿主侧 estop watcher 调用；
/// manager OnceLock 惰性建，未用过显示通道时是 4 会话空表，零成本）。
pub fn disconnect_all_for_estop() {
    manager().kill_all();
}

// 配置闸（每升级连接读进程级 config store；store 写路径热生效，裸改盘
// 不可见需重启。BUG-20261214-007：原注「fresh-read，改盘即生效」机制失实，
// 实读 `load_live()` 内存快照——pty.rs 同族注释一并修正）

/// 运行闸：`executor.vm.display == "vnc"` 才开端点；否则 None = 404。
fn read_display_config() -> Option<nemesis_config::ExecutorVmConfig> {
    let cfg = nemesis_config::load_live()?.executor.unwrap_or_default().vm;
    (cfg.display == "vnc").then_some(cfg)
}

// WS 升级 + 帧中继

#[derive(Deserialize)]
pub(crate) struct VmDisplayQuery {
    /// 目标 agent id（宿主注册表里的 VM agent；插件经 vtable 反查 QEMU
    /// display 端口——本 shim 不持 VM 状态）。非凭据路由参数（S26：token
    /// 已迁出 URL，agent/mode 不属于凭据面，保留 query 形态）。
    agent: Option<String>,
    /// 观察档 `ro`（缺省）/ 操作档 `rw`；readonly 过滤在插件侧执行。
    mode: Option<String>,
}

/// `/ws/vm-display` 升级入口：运行闸（config display=vnc）→ drive-by 闸 →
/// 插件闸（未装载 501）→ estop 闸 → upgrade。凭据闸下沉到首帧认证态机
/// （S26：token 不进 URL）。
pub(crate) async fn handle_vm_display_upgrade(
    ws: WebSocketUpgrade,
    Query(query): Query<VmDisplayQuery>,
    headers: axum::http::HeaderMap,
    State(state): State<Arc<AppState>>,
) -> axum::response::Response {
    // drive-by 闸（BUG-20261130-093）：引导凭据态 Origin 校验（三升级面
    // 同源共用 ws_gate；rw 档可操作 VM 显示 = drive-by 面上需同闸）。
    if let Err(resp) = crate::ws_gate::driveby_gate(&state, &headers) {
        return resp;
    }
    // 运行闸：config.json executor.vm.display（默认 none）。
    if read_display_config().is_none() {
        return (axum::http::StatusCode::NOT_FOUND, "vm display disabled").into_response();
    }
    // 插件闸：plugin-vm 未装载 → 诚实 501（display=vnc 已开、差的就是插件）。
    let Some(ep) = endpoint().cloned() else {
        return (
            axum::http::StatusCode::NOT_IMPLEMENTED,
            "显示插件未安装（plugin-vm）：display=vnc 需 plugin-vm 插件在位（exe 旁 plugins/ 目录）",
        )
            .into_response();
    };
    // estop 闸：连接时刻已处急停 → 拒绝。
    if state.estop.as_ref().is_some_and(|e| e.is_engaged()) {
        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, "estop engaged").into_response();
    }
    // 档位：ro（缺省）/ rw；未知值诚实 400（不静默纠偏）。
    let mode = query.mode.as_deref().unwrap_or("ro");
    let mode = match mode {
        "ro" => "ro",
        "rw" => "rw",
        other => {
            return (
                axum::http::StatusCode::BAD_REQUEST,
                format!("未知 mode {other:?}（合法值：ro | rw）"),
            )
                .into_response();
        }
    };
    let agent = query.agent.unwrap_or_default();
    // 协议级消息/帧上限（BUG-20261203-039，主 /ws 同款硬化同步到本面）：
    // 认证态机对入站帧是全量缓冲读——axum 默认 64MB 单消息 = 未认证连接
    // 的廉价 DoS 放大器。客户端上行只有 control/输入帧（桥层上游闸 1MB，
    // MAX_UPSTREAM_FRAME），4MB 远超合法帧。
    let ws = ws
        .max_message_size(nemesis_utils::ws_first_auth::WS_MAX_MESSAGE_SIZE)
        .max_frame_size(nemesis_utils::ws_first_auth::WS_MAX_FRAME_SIZE);
    ws.on_upgrade(move |socket| async move {
        // 会话体自 spawn（不交 axum 内联驱动升级 future）：句柄交 manager
        // track 带外持有——estop kill_all 直接 abort，不等会话循环从
        // socket.send 背压里回来自己看到 kill 通知（PTY BUG-20261031-234
        // 同款失败形态的带外解）。
        let task = tokio::spawn(handle_vm_display_socket(
            socket,
            state,
            ep,
            agent,
            mode.to_string(),
        ));
        manager().track(task);
    })
}

/// 长度前缀帧读：4 字节大端长度 + 载荷（超限 = Err，防失常/恶意对端撑内存）。
async fn read_frame(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    cap: usize,
) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("frame {len} bytes exceeds cap {cap}"),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(buf)
}

/// 长度前缀帧写。
async fn write_frame(
    writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    data: &[u8],
) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt;
    writer.write_all(&(data.len() as u32).to_be_bytes()).await?;
    writer.write_all(data).await?;
    Ok(())
}

/// 会话守卫：任何退出路径都保证摘牌。
struct SessionGuard {
    mgr: &'static Arc<VmDisplayManager>,
    id: u64,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.mgr.unregister(self.id);
    }
}

async fn handle_vm_display_socket(
    socket: WebSocket,
    state: Arc<AppState>,
    ep: VmDisplayEndpoint,
    agent: String,
    mode: String,
) {
    // S26 首帧认证（dashboard token 形态；引导态 token 缺省放行）。认证
    // 通过才连插件回环 TCP / 启动 RFB 桥——auth_ok 之后 RFB 字节才可能
    // 流出（noVNC 前端先自连完成 auth，再 new RFB(container, ws) 移交
    // socket，时序由浏览器消息按序派发保证）。estop 在认证窗口内触发的
    // 情形由 manager().track 的带外 abort 兜底（会话任务已被 track）。
    let auth_token = state.auth_token.clone();
    let socket = match crate::ws_auth::authenticate_socket(socket, "VmDisplay", |frame| {
        // token 校验是恒时比较（内存操作）——同步裁决包 ready future 即可
        // （异步化签名 BUG-20261205-064：主 WS pwd 臂需 spawn_blocking）。
        Box::pin(std::future::ready(if auth_token.is_empty() {
            Ok(())
        } else {
            let supplied = frame.token.as_deref().unwrap_or_default();
            if crate::api_handlers::verify_token(supplied, &auth_token) {
                Ok(())
            } else {
                tracing::warn!("[VmDisplay] first-frame authentication failed");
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

    // 连插件回环监听（connect 有超时；插件不在 = 诚实报错断开）。
    let addr = format!("127.0.0.1:{}", ep.listen_port);
    let tcp = match tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::net::TcpStream::connect(&addr),
    )
    .await
    {
        Ok(Ok(s)) => s,
        _ => {
            let _ = socket
                .send(Message::Text(
                    format!("显示插件连接失败（{addr}）：插件可能已退出").into(),
                ))
                .await;
            return;
        }
    };
    let (tcp_read, mut tcp_write) = tcp.into_split();

    // meta 握手（一行 JSON + \n——插件的会话定界；agent_id 缺省 = 主实例）。
    let session_id = format!("d-{}", chrono::Utc::now().timestamp_millis());
    let meta = serde_json::json!({
        "session_id": session_id,
        "agent_id": agent,
        "mode": mode,
    });
    use tokio::io::AsyncWriteExt;
    if let Err(e) = tcp_write.write_all(format!("{}\n", meta).as_bytes()).await {
        let _ = socket
            .send(Message::Text(format!("meta 握手写失败: {e}").into()))
            .await;
        return;
    }

    // 下行泵任务：插件 TCP → 帧解析 → 有界 channel（提取见
    // [`pump_downstream`]；容量/帧上限参数化 = 背压契约可测）。
    let (mut out_rx, down) = pump_downstream(tcp_read, MAX_DOWNSTREAM_FRAME, DISPLAY_OUT_CAPACITY);

    // 上行泵任务：channel → 帧写（WS 侧只投递，写串行化在独立任务）。
    // 有界（[`DISPLAY_IN_CAPACITY`]）：插件冻结（VM 卡死）时其回环 TCP 写
    // 缓冲填满 → up 任务停在 write_frame → 无界队列会把「用户对着冻结屏
    // 持续键鼠」全部吞进内存（RFB 上行单帧上限 1MiB，恶意/失控客户端可灌
    // 大帧）。满 = 会话关闭（RFB 上行是顺序事件流，静默丢帧 = 协议损坏，
    // 不可丢；上游堵死 = 会话已死，诚实断开，客户端重连自愈）。
    let (in_tx, mut in_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(DISPLAY_IN_CAPACITY);
    let up = tokio::spawn(async move {
        while let Some(chunk) = in_rx.recv().await {
            if write_frame(&mut tcp_write, &chunk).await.is_err() {
                break;
            }
        }
    });

    // 满员闸（注册即 enforce；拒绝经 WS Text 通知对端后关闭）。
    let (kill_tx, mut kill_rx) = tokio::sync::watch::channel(false);
    let Some(conn_id) = manager().register(kill_tx, MAX_DISPLAY_SESSIONS) else {
        let _ = socket
            .send(Message::Text(
                format!("显示会话数已达上限（{MAX_DISPLAY_SESSIONS}），拒绝新连接。").into(),
            ))
            .await;
        down.abort();
        up.abort();
        return;
    };
    let _guard = SessionGuard {
        mgr: manager(),
        id: conn_id,
    };
    tracing::info!("[VmDisplay] session {conn_id} opened (agent={agent}, mode={mode})");

    // 断连归并：管理器 kill 通道（estop/停机路径）+ estop watch（会话订阅）
    // 归并为一个 dying 布尔——任一置 true 即断。种子值兜「注册与订阅落定
    // 之间触发」的竞态窗口（PTY 同款纪律）。
    let mut estop_rx: Option<tokio::sync::watch::Receiver<bool>> =
        state.estop.as_ref().map(|e| e.subscribe());
    let mut dying = *kill_rx.borrow() || estop_rx.as_ref().is_some_and(|rx| *rx.borrow());

    let write_timeout = Duration::from_secs(DISPLAY_SEND_TIMEOUT_SECS);
    loop {
        if dying {
            tracing::info!("[VmDisplay] estop/kill — disconnecting session {conn_id}");
            break;
        }
        tokio::select! {
            biased;
            maybe = async {
                tokio::select! {
                    r = kill_rx.changed() => r.ok(),
                    r = async {
                        match estop_rx.as_mut() {
                            Some(rx) => rx.changed().await.ok(),
                            None => std::future::pending().await,
                        }
                    } => r,
                }
            } => {
                let engaged = *kill_rx.borrow()
                    || estop_rx.as_ref().map(|rx| *rx.borrow()).unwrap_or(false);
                if maybe.is_some() && engaged {
                    dying = true;
                    continue;
                }
            }
            frame = out_rx.recv() => {
                match frame {
                    Some(data) => {
                        if !send_ws_capped(&mut socket, write_timeout, Message::Binary(data.into()))
                            .await
                        {
                            break;
                        }
                    }
                    // 插件侧关闭（VM 停止/插件退出）→ 会话结束。
                    None => break,
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Binary(b))) => {
                        if b.len() > MAX_UPSTREAM_FRAME {
                            break;
                        }
                        if in_tx.try_send(b.to_vec()).is_err() {
                            // 队列满（插件冻结 + 上行持续灌入）= 上游堵死，
                            // 顺序流不可丢帧 → 关会话（诚实断开，客户端重连）。
                            tracing::warn!(
                                "[VmDisplay] 上行队列满（插件冻结/消费停摆），断会话 {conn_id}"
                            );
                            break;
                        }
                    }
                    // Text 帧：ping 保活（穿越代理/负载均衡）；其余忽略。
                    Some(Ok(Message::Text(t))) => {
                        if t.trim() == "ping"
                            && !send_ws_capped(&mut socket, write_timeout, Message::Text("pong".into()))
                                .await
                        {
                            break;
                        }
                    }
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

    // 清理：摘牌（guard Drop）+ 断两个泵任务（channel 关闭也会自然终止，
    // abort 兜秒退）。
    down.abort();
    up.abort();
    tracing::info!("[VmDisplay] session {conn_id} closed");
}

/// 下行泵（提取为独立函数 = 有界背压契约可测）：读插件 TCP 帧 → 有界
/// channel。满 = **丢最新帧** + 限频计数日志（画面流语义：客户端消费不过
/// 来时丢新帧不丢通路，恢复后排空续流；丢帧自愈优于泵停摆/内存积压）；
/// channel 关（会话结束）→ 退出。
fn pump_downstream<R>(
    tcp_read: R,
    max_frame: usize,
    capacity: usize,
) -> (
    tokio::sync::mpsc::Receiver<Vec<u8>>,
    tokio::task::JoinHandle<()>,
)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let (out_tx, out_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(capacity);
    let handle = tokio::spawn(async move {
        let mut tcp_read = tcp_read;
        let mut dropped: u64 = 0;
        while let Ok(frame) = read_frame(&mut tcp_read, max_frame).await {
            match out_tx.try_send(frame) {
                Ok(()) => {}
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    dropped += 1;
                    if dropped == 1 || dropped.is_multiple_of(128) {
                        tracing::warn!(
                            "[VmDisplay] 下行队列满，累计丢帧 {dropped}（客户端消费不过来/冻结）"
                        );
                    }
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => break,
            }
        }
    });
    (out_rx, handle)
}

/// 带写超时的 WS 发送（true = 发出；false = 错误或超时——调用方断会话）。
/// 冻结客户端（TCP 零窗口/浏览器挂起）会把裸 send 永久挂住：会话任务
/// 停在 arm body，estop watch / kill 通知全不被轮询（estop 面有 kill_all
/// 带外 abort 兜底；会话槽位/任务的无限期占用只有此超时能解）。超时
/// 对齐通道家族 WS_WRITE_TIMEOUT_SECS=30s。泛型 = 超时臂单测（mock
/// sink）直测。
async fn send_ws_capped<S>(socket: &mut S, write_timeout: Duration, msg: Message) -> bool
where
    S: futures::Sink<Message, Error = axum::Error> + Unpin,
{
    match tokio::time::timeout(write_timeout, socket.send(msg)).await {
        Ok(Ok(())) => true,
        Ok(Err(_)) => false,
        Err(_) => {
            tracing::warn!(
                "[VmDisplay] 下行写超时（{}s，客户端冻结/零窗口）",
                write_timeout.as_secs()
            );
            false
        }
    }
}

#[cfg(all(test, feature = "vm-display"))]
mod tests;
