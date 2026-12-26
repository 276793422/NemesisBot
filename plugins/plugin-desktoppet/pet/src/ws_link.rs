//! 统一通道反连——pet 侧 WS 客户端（2026-12-25 批 B1）。
//!
//! 桌宠作为 gateway `/ws` 端点的 **consumer** 直连（Dashboard 同款统一基础
//! 通道 + 首帧鉴权），接替私有 TCP 行协议成为对话流量的正身通道：
//!
//! - **pet → gateway（事件上行）**：pet 侧事件广播流（`server::subscribe_events`，
//!   与行协议广播帧同内容）去尾 `\n` 后以无 `reqId` 文本帧发出；gateway
//!   侧只认对话窗用户输入事件（`event:"chat"`，交桌宠通道进总线），
//!   其余事件（呈现回声 / ok 应答 / 其他）丢弃。
//! - **gateway → pet（请求下行）**：帧带 `reqId`
//!   （`{"reqId":N,"line":"<行协议原文>"}`），pet 转交引擎（与行协议
//!   `LineReq` 同一入口），响应以 `{"reqId":N,"reply":"<原文>"}` 回填；
//!   引擎缺席/超时以 `{"reqId":N,"error":"..."}` 诚实报错。无 `reqId` 的
//!   入站帧不转交引擎/UI，只刷新判活钟（网关文本 pong 等）。
//! - **鉴权**：首帧 `{"type":"auth","role":"desktoppet","token":"..."}`；
//!   wire 协议与裁决语义的真相源 = `crates/nemesis-utils/src/ws_first_auth.rs`
//!   （pet 不依赖该 crate，本文件与 `tests.rs` 契约锁把字面量钉在两侧）。
//!
//! 配置：env `NEMESIS_PET_WS_CONNECT` 的值 = 反连配置**文件路径**（非内容，
//! Design B——壳 executor 只注入路径，pet 每次连接尝试前重读文件）。文件
//! 内容 = compact JSON `{"ws":"ws://.../ws","token":"<64hex>"}`，键形状与
//! gateway 侧落盘真相源 `nemesisbot/src/pet_hub.rs::pet_ws_config_json` 互指。
//!
//! 运行形态（单线程 tick 循环，无独立 writer 线程）：
//! - 阻塞 socket + 读超时 20ms 做轮询节拍；`send()` 即写即 flush。
//! - **每次尝试前重读配置文件**：gateway 重启（换端口/token，bind 走查
//!   后以真实地址发布）后旧 pet 无缝跟进，零停机。
//! - **不自退**：连接失败永远退避重连——反连线程自身不裁决进程寿命；进程
//!   级寿命由监督者租约约束（B2 起租约挂本链路的 auth 面，见下），反连
//!   重连循环与租约计时分工明确。
//! - **监督者租约（B2 起）**：auth 成功 = `lease.supervisor_connected()`
//!   （取消首连看门狗），serve 终态 = `lease.supervisor_disconnected()`
//!   （归零窗口 3s 内无重连即自退）。接替旧行协议监督者握手的租约职责
//!   （2026-12-25 批 B2，壳与 pet 同批升级）；gateway 死亡 → WS 断 → 3s
//!   归零窗口，与现网「壳随 gateway 亡 → 监督者断 → 3s」语义一致。
//!   在线态镜像在进程级 [`LINK_ONLINE`]（[`link_online`] 供数 UI 状态条
//!   与 chat_status 应答）。
//! - 保活：60s 无发送则发协议级 Ping（gateway 回文本 pong 帧，任一入站
//!   帧刷新判活钟）；180s 无任何入站帧 = 判死重连。
//! - 退避：失败计数驱动（500ms 起步翻倍，链接不上封顶 2s、被拒认封顶
//!   30s）；稳定链路（≥30s）断开归零计数。Rejected 时重读配置文件，内容
//!   已变 = token 轮换竞态，立即重试（配额防死循环）。
//! - 日志时间窗限频（失败行 60s / 建立行 10s），token 不落日志。

use std::net::{IpAddr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::json;
use tungstenite::protocol::{WebSocket, WebSocketConfig};
use tungstenite::{Error as WsError, Message};

use crate::managed::Lease;

/// 统一通道反连在线态（auth 成功置位、serve 终态复位）。B2 起行协议通道
/// 握手零消费方（`server::CHANNELS` 恒 0），UI 状态条与 chat_status 应答的
/// 「网关通道」判定唯一真相源 = 本位。
static LINK_ONLINE: AtomicBool = AtomicBool::new(false);

/// 反连链路是否在线（auth 成功 = 监督者到场 = 通道可用）。
pub(crate) fn link_online() -> bool {
    LINK_ONLINE.load(Ordering::Acquire)
}

/// env 键：值 = 反连配置文件路径（壳 executor 注入；真相源同
/// `nemesisbot/src/pet_hub.rs::PET_WS_CONNECT_ENV`，tests.rs 契约锁钉住）。
const CONNECT_ENV: &str = "NEMESIS_PET_WS_CONNECT";
/// consumer 角色（gateway 注册表键；同 `nemesisbot/src/pet_hub.rs::PET_CONSUMER_ROLE`）。
const CONSUMER_ROLE: &str = "desktoppet";
/// TCP 连接超时。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// 首帧认证等待（与 gateway AuthGate 超时同值，见 ws_first_auth.rs）。
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);
/// 轮询节拍 = socket 读超时。
const POLL_TICK: Duration = Duration::from_millis(20);
/// 引擎响应等待（与行协议 recv_timeout 同值；须小于 gateway PET_REQUEST_TIMEOUT=3s）。
const ENGINE_TIMEOUT: Duration = Duration::from_secs(2);
/// 无发送保活间隔（协议级 Ping）。
const KEEPALIVE_EVERY: Duration = Duration::from_secs(60);
/// 无任何入站帧判死阈值（gateway Ping 间隔 30s，3 倍裕量）。
const DEAD_AFTER: Duration = Duration::from_secs(180);
/// 每 tick 最多外发事件数（防广播洪泛饿死读循环）。
const EVENTS_PER_TICK: usize = 64;
/// WS 帧/消息上限（与 gateway WS_MAX_MESSAGE_SIZE 同值）。
const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// 退避基数。
const BACKOFF_BASE: Duration = Duration::from_millis(500);
/// 链路不可达类失败的退避封顶。
const CAP_LINK: Duration = Duration::from_secs(2);
/// 网关拒认（token 不配对）的退避封顶（等网关换发新凭据，别打爆它）。
const CAP_REJECT: Duration = Duration::from_secs(30);
/// 链路稳定阈值：运行超过该值后断开 = 网络抖动，失败计数归零。
const STABLE_LINK: Duration = Duration::from_secs(30);
/// token 轮换竞态的立即重试配额（防「文件永远在变」死循环）。
const ROTATION_RETRY_BUDGET: u32 = 3;
/// 失败类日志时间窗。
const LOG_WINDOW_FAIL: Duration = Duration::from_secs(60);
/// 建立类日志时间窗。
const LOG_WINDOW_OK: Duration = Duration::from_secs(10);

/// 认证应答判定字面量（按 `type` 字段匹配）——与
/// `crates/nemesis-utils/src/ws_first_auth.rs` 的 `AUTH_OK_TEXT` /
/// `AUTH_ERR_TEXT` 语义一致（pet 不依赖该 crate，tests.rs 契约锁钉住）。
const AUTH_TYPE_OK: &str = "auth_ok";
/// 同上（拒认分支）。
const AUTH_TYPE_ERR: &str = "auth_err";

/// 反连配置（`desktop-pet.ws.json` 内容）。
pub(crate) struct LinkConfig {
    /// WS 端点（仅 `ws://` + IP 字面量 + 路径）。
    pub ws: String,
    /// consumer token（gateway 装配期生成）。
    pub token: String,
}

impl std::fmt::Debug for LinkConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // SEC-002：凭据字段不得 derive(Debug)——只暴露长度。
        f.debug_struct("LinkConfig")
            .field("ws", &self.ws)
            .field("token", &format!("<redacted len={}>", self.token.len()))
            .finish()
    }
}

/// 事件订阅守卫：链路结束（serve 返回）自动退订，防重连窗口内旧订阅
/// 残留向死 socket 投递。
struct EventSubscription {
    id: u64,
}

impl Drop for EventSubscription {
    fn drop(&mut self) {
        crate::server::unsubscribe_events(self.id);
    }
}

/// 链路建立的终态（连接阶段失败）。
pub(crate) enum ConnectEnd {
    /// 网关在场但拒认（token 不配对）——pet 自行断开，退避重连。
    Rejected,
    /// 网关不可达 / 握手失败 / 认证无应答。
    Unreachable(String),
}

/// serve 阶段的终态。
pub(crate) enum ServeEnd {
    /// 引擎（pet app / 事件循环）已退出——反连线程收工。
    EngineGone,
    /// 链路断开（含网关请求关闭 / 判死 / 读错误）。
    Link(String),
}

pub(crate) struct Served {
    pub end: ServeEnd,
    pub up_for: Duration,
}

// ---------------------------------------------------------------------------
// 纯函数（tests.rs 直测）
// ---------------------------------------------------------------------------

/// env 值 → 配置路径（空白 = 未启用）。
fn env_path(value: Option<String>) -> Option<PathBuf> {
    match value {
        Some(v) if !v.trim().is_empty() => Some(PathBuf::from(v)),
        _ => None,
    }
}

/// 解析反连配置文件内容（两键非空即过，多余键忽略）。
fn parse_link_config(raw: &str) -> Result<LinkConfig, String> {
    let v: serde_json::Value =
        serde_json::from_str(raw.trim()).map_err(|e| format!("JSON 解析失败({e})"))?;
    let ws = v
        .get("ws")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let token = v
        .get("token")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if ws.is_empty() {
        return Err("缺 ws 字段".into());
    }
    if token.is_empty() {
        return Err("缺 token 字段".into());
    }
    Ok(LinkConfig { ws, token })
}

/// 读配置文件（每次连接尝试前重读——gateway 重启换端口/token 后无缝跟进）。
fn read_link_config(path: &Path) -> Result<LinkConfig, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("读取失败({e})"))?;
    parse_link_config(&raw)
}

/// WS URL host 段（v6 必须带方括号，否则 `ws://::1:port/path` 解析歧义）。
fn ws_url_host(ip: IpAddr) -> String {
    match ip {
        IpAddr::V6(v6) => format!("[{v6}]"),
        IpAddr::V4(v4) => v4.to_string(),
    }
}

/// 解析 `ws://<ip字面量>[:port][/path]` → (SocketAddr, 路径)。
///
/// 纪律：**只认 IP 字面量不解析主机名**（pet 进程不做 DNS，反连配置由
/// gateway 以真实 bind 地址落盘，回环/局域网 IP 是唯一合法形态）；路径
/// 缺省 `/`；拒 query/fragment/`wss://`（不带 TLS feature）/端口 0。
fn ws_addr_and_path(url: &str) -> Result<(SocketAddr, String), String> {
    let rest = url
        .strip_prefix("ws://")
        .ok_or_else(|| "仅支持 ws://（反连不走 TLS）".to_string())?;
    if rest.contains(['?', '#']) {
        return Err("不接受 query/fragment".into());
    }
    let (authority, path) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err("缺 host".into());
    }
    // v6 带方括号形式：[::1]:49000
    let (host_str, port_str) = if let Some(stripped) = authority.strip_prefix('[') {
        let (inside, tail) = stripped
            .split_once(']')
            .ok_or_else(|| "v6 地址缺右方括号".to_string())?;
        let tail = tail
            .strip_prefix(':')
            .ok_or_else(|| "v6 地址后缺端口".to_string())?;
        (inside, tail)
    } else {
        authority
            .rsplit_once(':')
            .ok_or_else(|| "缺端口".to_string())?
    };
    let ip: IpAddr = host_str
        .parse()
        .map_err(|_| format!("host 不是 IP 字面量（不解析主机名）: {host_str}"))?;
    let port: u16 = port_str
        .parse()
        .map_err(|_| format!("端口非法: {port_str}"))?;
    if port == 0 {
        return Err("端口为 0".into());
    }
    Ok((SocketAddr::new(ip, port), path))
}

/// 首帧认证（wire 见 `crates/nemesis-utils/src/ws_first_auth.rs::AuthFrame`）。
fn auth_frame(token: &str) -> String {
    json!({"type": "auth", "role": CONSUMER_ROLE, "token": token}).to_string()
}

/// 认证应答三分类。
#[derive(Debug, PartialEq, Eq)]
enum AuthReply {
    Ok,
    Rejected,
    Other,
}

fn classify_auth_reply(text: &str) -> AuthReply {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
        return AuthReply::Other;
    };
    match v.get("type").and_then(|t| t.as_str()) {
        Some(AUTH_TYPE_OK) => AuthReply::Ok,
        Some(AUTH_TYPE_ERR) => AuthReply::Rejected,
        _ => AuthReply::Other,
    }
}

/// 解析 gateway 下行请求帧 `{"reqId":N,"line":"..."}`（行协议同款 trim）。
fn parse_request(text: &str) -> Option<(u64, String)> {
    let v = serde_json::from_str::<serde_json::Value>(text).ok()?;
    let id = v.get("reqId")?.as_u64()?;
    let line = v.get("line")?.as_str()?.trim().to_string();
    if line.is_empty() {
        return None;
    }
    Some((id, line))
}

/// 回填帧（resp = 引擎响应原文，保持字节不变）。
fn reply_frame(id: u64, resp: &str) -> String {
    json!({"reqId": id, "reply": resp}).to_string()
}

/// 错误帧。
fn error_frame(id: u64, reason: &str) -> String {
    json!({"reqId": id, "error": reason}).to_string()
}

/// 事件帧去尾换行（行协议广播帧自带 `\n`，hub 透传原文）。
fn strip_event_newline(raw: &str) -> String {
    raw.trim_end_matches(['\n', '\r']).to_string()
}

/// 失败计数 → 退避时长（500ms 起步翻倍，封顶 cap）。
fn backoff_for(failures: u32, cap: Duration) -> Duration {
    let mut d = BACKOFF_BASE;
    for _ in 1..failures.min(21) {
        d = (d * 2).min(cap);
        if d >= cap {
            break;
        }
    }
    d.min(cap)
}

/// 轮询节拍误差类（读超时/WouldBlock = 无事发生）。
fn is_poll_tick(e: &WsError) -> bool {
    matches!(
        e,
        WsError::Io(io)
            if io.kind() == std::io::ErrorKind::WouldBlock
                || io.kind() == std::io::ErrorKind::TimedOut
    )
}

/// 时间窗限频器（失败行 60s 窗 / 建立行 10s 窗，防退避重连刷屏）。
#[derive(Default)]
struct LogGate {
    last: Option<Instant>,
}

impl LogGate {
    fn admit(&mut self, window: Duration) -> bool {
        let now = Instant::now();
        if self
            .last
            .map(|t| now.duration_since(t) >= window)
            .unwrap_or(true)
        {
            self.last = Some(now);
            true
        } else {
            false
        }
    }
}

// ---------------------------------------------------------------------------
// 运行面
// ---------------------------------------------------------------------------

fn ws_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_FRAME_BYTES))
        .max_frame_size(Some(MAX_FRAME_BYTES))
}

/// 建立 TCP + WS 握手 + 首帧认证，成功后订阅事件流。
fn connect_and_auth(
    cfg: &LinkConfig,
) -> Result<(WebSocket<TcpStream>, EventSubscription, Receiver<String>), ConnectEnd> {
    let (addr, path) = ws_addr_and_path(&cfg.ws).map_err(ConnectEnd::Unreachable)?;
    let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
        .map_err(|e| ConnectEnd::Unreachable(format!("TCP 连接失败 {addr}: {e}")))?;
    let _ = stream.set_nodelay(true);
    stream
        .set_read_timeout(Some(AUTH_TIMEOUT))
        .map_err(|e| ConnectEnd::Unreachable(format!("设置读超时失败: {e}")))?;
    let url = format!("ws://{}{}", ws_url_host(addr.ip()), path);
    let (mut ws, _resp) =
        tungstenite::client::client_with_config(url.as_str(), stream, Some(ws_config()))
            .map_err(|e| ConnectEnd::Unreachable(format!("WS 握手失败: {e}")))?;

    ws.send(Message::text(auth_frame(&cfg.token)))
        .map_err(|e| ConnectEnd::Unreachable(format!("发送认证帧失败: {e}")))?;
    let deadline = Instant::now() + AUTH_TIMEOUT;
    loop {
        match ws.read() {
            Ok(Message::Text(t)) => match classify_auth_reply(t.as_str()) {
                AuthReply::Ok => break,
                AuthReply::Rejected => {
                    // gateway 侧认证失败已回 err 帧并断连；pet 侧也主动
                    // close（防网关保持连接的异常形态）再报 Rejected。
                    let _ = ws.close(None);
                    return Err(ConnectEnd::Rejected);
                }
                AuthReply::Other => {
                    // 外来帧（如网关文本 pong）——等真正的认证裁决。
                    if Instant::now() >= deadline {
                        return Err(ConnectEnd::Unreachable("认证应答超时".into()));
                    }
                    continue;
                }
            },
            Ok(Message::Ping(_)) => {
                // 库自动排队 pong，读循环开头会顺带 flush。
                let _ = ws.flush();
                continue;
            }
            Ok(_) => continue, // Pong / Binary / Frame 忽略
            Err(e) if is_poll_tick(&e) => {
                if Instant::now() >= deadline {
                    return Err(ConnectEnd::Unreachable("认证应答超时".into()));
                }
                continue;
            }
            Err(e) => return Err(ConnectEnd::Unreachable(format!("认证中断: {e}"))),
        }
    }

    // 认证通过：切到轮询节拍 + 订阅事件流（订阅守卫随 serve 作用域退订）。
    ws.get_mut()
        .set_read_timeout(Some(POLL_TICK))
        .map_err(|e| ConnectEnd::Unreachable(format!("设置轮询超时失败: {e}")))?;
    let (id, event_rx) = crate::server::subscribe_events();
    Ok((ws, EventSubscription { id }, event_rx))
}

/// 引擎待回填请求。
struct PendingReq {
    id: u64,
    deadline: Instant,
    rx: Receiver<String>,
}

/// 链路服务循环（单线程 tick：回填 → 事件 → 保活/判死 → 读）。
fn serve(
    mut ws: WebSocket<TcpStream>,
    event_rx: Receiver<String>,
    lines_tx: &Sender<crate::server::LineReq>,
) -> Served {
    let started = Instant::now();
    let mut last_rx = Instant::now();
    let mut last_tx = Instant::now();
    let mut pending: Vec<PendingReq> = Vec::new();

    let end = loop {
        // 1) 回填引擎响应 / 超时 / 引擎缺席（倒序遍历便于 swap_remove）。
        let mut link_broken: Option<String> = None;
        for i in (0..pending.len()).rev() {
            let frame = match pending[i].rx.try_recv() {
                Ok(resp) => Some(reply_frame(pending[i].id, &resp)),
                Err(TryRecvError::Disconnected) => {
                    Some(error_frame(pending[i].id, "engine_closed"))
                }
                Err(TryRecvError::Empty) => {
                    if Instant::now() >= pending[i].deadline {
                        Some(error_frame(pending[i].id, "timeout"))
                    } else {
                        None
                    }
                }
            };
            if let Some(frame) = frame {
                match ws.send(Message::text(frame)) {
                    Ok(()) => {
                        last_tx = Instant::now();
                        pending.swap_remove(i);
                    }
                    Err(e) => {
                        link_broken = Some(format!("回填失败: {e}"));
                        break;
                    }
                }
            }
        }
        if let Some(why) = link_broken {
            break ServeEnd::Link(why);
        }

        // 2) 抽事件外发（广播洪泛限速：每 tick ≤ EVENTS_PER_TICK 条）。
        let mut sent = 0usize;
        let mut event_send_err: Option<String> = None;
        while sent < EVENTS_PER_TICK {
            match event_rx.try_recv() {
                Ok(raw) => {
                    let frame = strip_event_newline(&raw);
                    if frame.is_empty() {
                        continue;
                    }
                    match ws.send(Message::text(frame)) {
                        Ok(()) => {
                            last_tx = Instant::now();
                            sent += 1;
                        }
                        Err(e) => {
                            event_send_err = Some(format!("事件外发失败: {e}"));
                            break;
                        }
                    }
                }
                // 订阅守卫存活期间 Disconnected 不可能出现（sender 由
                // server.rs 的广播表持有）；出现也按无事件处理。
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
        if let Some(why) = event_send_err {
            break ServeEnd::Link(why);
        }

        // 3) 保活 / 判死。
        if last_rx.elapsed() >= DEAD_AFTER {
            break ServeEnd::Link("保活无应答（180s 无入站帧）".into());
        }
        if last_tx.elapsed() >= KEEPALIVE_EVERY {
            if let Err(e) = ws.send(Message::Ping(Vec::new().into())) {
                break ServeEnd::Link(format!("保活 Ping 失败: {e}"));
            }
            last_tx = Instant::now();
        }

        // 4) 读（20ms 读超时 = tick 节拍）。
        match ws.read() {
            Ok(Message::Text(t)) => {
                last_rx = Instant::now();
                if let Some((id, line)) = parse_request(t.as_str()) {
                    let (resp_tx, resp_rx) = channel();
                    if lines_tx
                        .send(crate::server::LineReq(line, resp_tx))
                        .is_err()
                    {
                        // pet app / 事件循环已退出——反连线程收工。
                        break ServeEnd::EngineGone;
                    }
                    pending.push(PendingReq {
                        id,
                        deadline: Instant::now() + ENGINE_TIMEOUT,
                        rx: resp_rx,
                    });
                }
                // 非 reqId 帧（网关文本 pong 等）= 判活即可。
            }
            Ok(Message::Ping(_)) => {
                last_rx = Instant::now();
                // 库自动排队 pong——显式 flush 让应答立即可见。
                let _ = ws.flush();
            }
            Ok(Message::Close(_)) => {
                let _ = ws.flush(); // 写出库自动排队的 close 应答
                break ServeEnd::Link("网关请求关闭".into());
            }
            Ok(_) => {
                last_rx = Instant::now(); // Pong / Binary / Frame 判活
            }
            Err(e) if is_poll_tick(&e) => continue,
            Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => {
                break ServeEnd::Link("连接已关闭".into());
            }
            Err(e) => break ServeEnd::Link(format!("读错误: {e}")),
        }
    };

    Served {
        end,
        up_for: started.elapsed(),
    }
}

/// 重连主循环。租约由 server::spawn 装配（托管形态 = 带自退动作的 managed
/// 租约；独立形态 = no-op standalone），auth 成功授予、serve 终态归还。
fn run(path: &Path, lease: &Arc<Lease>, lines_tx: &Sender<crate::server::LineReq>) {
    let mut failures: u32 = 0;
    let mut rotation_budget: u32 = 0;
    let mut gate = LogGate::default();
    let mut ok_gate = LogGate::default();
    loop {
        // 每次尝试前重读配置文件（gateway 重启换端口/token 后无缝跟进）。
        let cfg = match read_link_config(path) {
            Ok(c) => c,
            Err(why) => {
                if gate.admit(LOG_WINDOW_FAIL) {
                    crate::log::info(&format!("[ws_link] 反连配置未就绪（{why}）——退避重试"));
                }
                let wait = penalize(&mut failures, CAP_LINK);
                std::thread::sleep(wait);
                continue;
            }
        };

        match connect_and_auth(&cfg) {
            Ok((ws, _sub, event_rx)) => {
                rotation_budget = 0;
                // B2：监督者租约挂 auth 面——auth 成功即监督者到场（取消
                // 首连看门狗），serve 终态归还（归零窗口内无重连即自退）。
                lease.supervisor_connected();
                LINK_ONLINE.store(true, Ordering::Release);
                if ok_gate.admit(LOG_WINDOW_OK) {
                    crate::log::info(&format!(
                        "[ws_link] 反连已建立 {}（role={CONSUMER_ROLE}）",
                        cfg.ws
                    ));
                }
                let served = serve(ws, event_rx, lines_tx);
                LINK_ONLINE.store(false, Ordering::Release);
                lease.supervisor_disconnected();
                match served.end {
                    ServeEnd::EngineGone => {
                        crate::log::info("[ws_link] 桌宠引擎已退出——反连线程收工");
                        return;
                    }
                    ServeEnd::Link(why) => {
                        if served.up_for >= STABLE_LINK {
                            // 稳定链路断开 = 网络抖动，退避从零再来。
                            failures = 0;
                            crate::log::warn(&format!(
                                "[ws_link] 反连断开（已稳定 {}s）：{why}——重连",
                                served.up_for.as_secs()
                            ));
                        } else if gate.admit(LOG_WINDOW_FAIL) {
                            crate::log::info(&format!(
                                "[ws_link] 链路未稳定即断（{}ms）：{why}——重连",
                                served.up_for.as_millis()
                            ));
                        }
                    }
                }
                let wait = penalize(&mut failures, CAP_LINK);
                std::thread::sleep(wait);
            }
            Err(ConnectEnd::Rejected) => {
                // token 轮换竞态：gateway 重启换发凭据的窗口里旧 token 被
                // 拒——重读文件，内容已变 = 立即重试（配额防死循环）。
                let rotated = match read_link_config(path) {
                    Ok(next) => next.ws != cfg.ws || next.token != cfg.token,
                    Err(_) => false,
                };
                if rotated && rotation_budget < ROTATION_RETRY_BUDGET {
                    rotation_budget += 1;
                    continue;
                }
                rotation_budget = 0;
                if gate.admit(LOG_WINDOW_FAIL) {
                    crate::log::warn("[ws_link] 网关拒认（token 不配对）——退避重试");
                }
                let wait = penalize(&mut failures, CAP_REJECT);
                std::thread::sleep(wait);
            }
            Err(ConnectEnd::Unreachable(why)) => {
                rotation_budget = 0;
                if gate.admit(LOG_WINDOW_FAIL) {
                    crate::log::info(&format!("[ws_link] 连接失败（{why}）——退避重试"));
                }
                let wait = penalize(&mut failures, CAP_LINK);
                std::thread::sleep(wait);
            }
        }
    }
}

fn penalize(failures: &mut u32, cap: Duration) -> Duration {
    *failures = failures.saturating_add(1);
    backoff_for(*failures, cap)
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

/// 生产入口：读进程 env，缺席 = 反连未启用（安静返回，一行 info）。
///
/// 注意：托管形态下 env 缺席意味着租约永远不会被授予——首连看门狗（15s）
/// 到点桌宠自退。这是刻意语义：反连未启用 = 监督者链路不存在 = 无人监督
/// （B1 期靠行协议监督者连接兜底的形态随 B2 退役；壳与 pet 同批升级）。
pub(crate) fn spawn(lease: Arc<Lease>, lines_tx: Sender<crate::server::LineReq>) {
    let path = match env_path(std::env::var(CONNECT_ENV).ok()) {
        Some(p) => p,
        None => {
            crate::log::info(&format!(
                "[ws_link] 反连未启用（env {CONNECT_ENV} 缺席）——桌宠统一通道不可用"
            ));
            return;
        }
    };
    spawn_with(path, lease, lines_tx);
}

/// 注入配置路径的入口（壳传入路径 / 测试注入临时文件）。
pub(crate) fn spawn_with(
    path: PathBuf,
    lease: Arc<Lease>,
    lines_tx: Sender<crate::server::LineReq>,
) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("pet-ws-link".into())
        .spawn(move || run(&path, &lease, &lines_tx))
        .expect("pet-ws-link 线程拉起失败")
}

#[cfg(test)]
mod tests;
