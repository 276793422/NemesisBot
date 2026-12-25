//! 桌宠行协议客户端（本机 TCP，一行一个 JSON 对象）。协议真相源：
//! `pet/src/server.rs` 与 `pet/src/engine.rs`——这里只做客户端侧的三件事：
//! 探测（有没有桌宠、是否应答）、按请求短连接（工具面）、监督者事件连接。
//!
//! 协议要点（与真相源逐条对应）：
//! - 端口写在端口文件里（执行体启动时写入）；监听 `127.0.0.1:<port>`；
//! - 首行 `{"action":"hello"}` / `{"hello":"supervisor"}` 是握手，由桌宠服务
//!   线程直接回 `{"ok":true}`（**不进引擎**——锁屏 / 睡眠挂起态照常成立）；
//!   非握手首行直接当命令处理，所以短连接免握手；
//! - 命令由服务线程转给引擎，2 秒没处理完回 `{"ok":false,"err":"timeout"}`
//!   （命令已入队，恢复后仍会执行）；
//! - 事件帧广播给所有在线连接：`{"event":"quit"}`（不带 reason = 用户关闭；
//!   `reason:"supervisor_lost"` = 失去监督者自退）、`{"event":"show"}`、
//!   `{"event":"action",…}`——读应答时必须跳过它们；旧版桌宠把连接挂进
//!   广播表早于写握手应答，握手窗口内的广播可能抢在 `{"ok":true}` 前成为
//!   首行（BUG-20261224-007），握手读方一律跳过事件帧再认签名；
//! - 单行上限 1MB；连接 600 秒无数据被桌宠侧断开。

use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::policy::Timing;

/// 单行字节上限（与桌宠服务端同值）
pub const MAX_LINE_BYTES: usize = 1_000_000;

/// 握手应答签名：必须是这一串（端口文件陈旧 + 端口被别的程序复用时对不上）
pub const HELLO_OK: &str = r#"{"ok":true}"#;

/// 探测握手行（不标记连接种类——不会被当成控制台 / 监督者）
const PROBE_HELLO: &str = r#"{"action":"hello"}"#;

/// 监督者握手行（计入桌宠侧租约：连接全断 = 托管桌宠自退）
const SUPERVISOR_HELLO: &str = r#"{"hello":"supervisor"}"#;

/// 状态请求行（探测第二段 / 事件连接保活共用）
pub const STATE_LINE: &str = r#"{"action":"state"}"#;

/// 读端口文件（纯端口号文本）
pub fn read_port(port_file: &Path) -> Option<u16> {
    let text = std::fs::read_to_string(port_file).ok()?;
    let port = text.trim().parse::<u16>().ok()?;
    (port != 0).then_some(port)
}

/// 是否是事件帧（带 `event` 键的 JSON 行）。握手窗口内广播可能抢在握手
/// 应答前到达（BUG-20261224-007），握手读方靠它跳过事件帧再认签名。
fn is_event_frame(line: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .map(|v| v.get("event").is_some())
        .unwrap_or(false)
}

/// 带上限的行读取器：读超时时保留已读到的半行，下次续读
struct LineReader {
    inner: BufReader<TcpStream>,
    pending: Vec<u8>,
    overflow: bool,
}

/// 一次读的结果
enum LinePoll {
    /// 读到完整一行（不含换行，已去尾部 `\r`）
    Line(String),
    /// 截止时刻前没有完整行（半行留在缓冲里）
    Pending,
    /// 对端关闭了连接
    Closed,
}

impl LineReader {
    fn new(stream: TcpStream) -> io::Result<Self> {
        Ok(Self {
            inner: BufReader::new(stream),
            pending: Vec::new(),
            overflow: false,
        })
    }

    /// 读到下一行或到达 `deadline`（以先到的为准）
    fn read_line(&mut self, deadline: Instant) -> io::Result<LinePoll> {
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(LinePoll::Pending);
            }
            self.inner.get_ref().set_read_timeout(Some(remaining))?;
            match self.inner.fill_buf() {
                Ok([]) => {
                    // EOF：有残行先交付（对端最后一行没带换行），空则视为断开
                    if self.pending.is_empty() {
                        return Ok(LinePoll::Closed);
                    }
                    return self.take_line();
                }
                Ok(avail) => {
                    let mut consumed = 0;
                    let mut complete = false;
                    for &b in avail {
                        consumed += 1;
                        if b == b'\n' {
                            complete = true;
                            break;
                        }
                        if self.pending.len() < MAX_LINE_BYTES {
                            self.pending.push(b);
                        } else {
                            self.overflow = true;
                        }
                    }
                    self.inner.consume(consumed);
                    if complete {
                        return self.take_line();
                    }
                }
                // 读超时：半行留在 pending 里
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(LinePoll::Pending);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }

    fn take_line(&mut self) -> io::Result<LinePoll> {
        let bytes = std::mem::take(&mut self.pending);
        if std::mem::take(&mut self.overflow) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("行超过 {MAX_LINE_BYTES} 字节上限"),
            ));
        }
        let mut line = String::from_utf8_lossy(&bytes).into_owned();
        if line.ends_with('\r') {
            line.pop();
        }
        Ok(LinePoll::Line(line))
    }
}

/// 一条到桌宠的连接
pub struct Conn {
    stream: TcpStream,
    reader: LineReader,
}

impl Conn {
    /// 建连并设置读写超时（之后每次读按截止时刻现调）
    pub fn open(port: u16, timing: &Timing) -> io::Result<Self> {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let stream = TcpStream::connect_timeout(&addr, timing.connect_timeout)?;
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(timing.command_timeout))?;
        let reader = LineReader::new(stream.try_clone()?)?;
        Ok(Self { stream, reader })
    }

    /// 发一行（自带换行）
    fn send(&mut self, line: &str) -> io::Result<()> {
        self.stream.write_all(line.as_bytes())?;
        self.stream.write_all(b"\n")
    }

    fn read_line(&mut self, deadline: Instant) -> io::Result<LinePoll> {
        self.reader.read_line(deadline)
    }

    /// 读到下一帧带 `ok` 键的应答（跳过事件帧与无关帧）
    fn read_reply(&mut self, deadline: Instant) -> Reply {
        loop {
            match self.read_line(deadline) {
                Ok(LinePoll::Line(line)) => match serde_json::from_str::<Value>(&line) {
                    Ok(v) if v.get("ok").is_some() => return Reply::from_frame(v),
                    Ok(_) => continue,
                    Err(_) => return Reply::Unreachable("桌宠应答不是 JSON".into()),
                },
                Ok(LinePoll::Pending) => return Reply::Unreachable("等待应答超时".into()),
                Ok(LinePoll::Closed) => return Reply::Unreachable("桌宠关闭了连接".into()),
                Err(e) => return Reply::Unreachable(format!("读取应答失败：{e}")),
            }
        }
    }
}

/// 桌宠侧超时帧的错误码（引擎 2 秒没处理完；指令已入队）
pub const PET_ERR_TIMEOUT: &str = "timeout";

/// 一次请求的结果
#[derive(Debug)]
pub enum Reply {
    /// 桌宠应答了（`ok: true`）
    Ok(Value),
    /// 桌宠收到了，但引擎 2 秒内没处理完（锁屏 / 睡眠挂起）——指令已送达，
    /// 恢复后仍会执行（应答帧恒为 `{"ok":false,"err":"timeout"}`，不含
    /// 其他信息，故不带载荷）
    Timeout,
    /// 桌宠处理了并拒绝（`ok: false`）
    Err(Value),
    /// 连不上 / 连接中断 / 应答不是 JSON / 等不到应答
    Unreachable(String),
}

impl Reply {
    fn from_frame(v: Value) -> Reply {
        if v.get("ok").and_then(Value::as_bool) == Some(true) {
            Reply::Ok(v)
        } else if v.get("err").and_then(Value::as_str) == Some(PET_ERR_TIMEOUT) {
            Reply::Timeout
        } else {
            Reply::Err(v)
        }
    }
}

/// 按请求短连接：建连 → 发一行 → 读一帧应答 → 关闭。免握手（非握手首行
/// 直接进引擎）。
pub fn request(port: u16, line: &str, timeout: Duration) -> Reply {
    let timing = Timing {
        connect_timeout: timeout.min(Duration::from_millis(500)),
        command_timeout: timeout,
        ..Default::default()
    };
    let mut conn = match Conn::open(port, &timing) {
        Ok(c) => c,
        Err(e) => return Reply::Unreachable(format!("连接桌宠失败：{e}")),
    };
    if let Err(e) = conn.send(line) {
        return Reply::Unreachable(format!("发送指令失败：{e}"));
    }
    conn.read_reply(Instant::now() + timeout)
}

/// 探测结果（三态）
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum Probe {
    /// 桌宠在线且应答
    Alive(PetInfo),
    /// 握手成立但引擎不应答（锁屏 / 睡眠挂起）——照样接管，等它醒
    Unresponsive { port: u16 },
    /// 没有桌宠：端口文件缺席 / 连不上 / 应答签名对不上
    Gone,
}

/// 桌宠的身份：监听端口 + `state` 应答里自报的子集
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PetInfo {
    /// 监听端口（打开监督者事件连接用）
    pub port: u16,
    pub pid: u32,
    /// 桌宠自报的托管形态（nemesisbot pet 形态 `pet_start` managed:true 置位）
    pub managed: bool,
    pub version: String,
}

/// 探测端口文件指向的桌宠：握手签名 + 状态三态（测试夹具入口；生产路径
/// 持有的是已解析端口，直接走 [`probe_port`]）
#[cfg(test)]
pub fn probe(port_file: &Path, timing: &Timing) -> Probe {
    let Some(port) = read_port(port_file) else {
        return Probe::Gone;
    };
    probe_port(port, timing)
}

pub fn probe_port(port: u16, timing: &Timing) -> Probe {
    let mut conn = match Conn::open(port, timing) {
        Ok(c) => c,
        Err(_) => return Probe::Gone,
    };
    // 第一段：握手签名。桌宠服务线程直接回 {"ok":true}——端口文件陈旧、
    // 端口被别的行协议程序复用时对不上，判 Gone（可以放心拉起新实例）。
    // 事件帧先到照常跳过（BUG-20261224-007：旧版桌宠在握手应答前就可能
    // 广播事件，不许把它当签名对不上误判不在场→重拉风暴）
    if conn.send(PROBE_HELLO).is_err() {
        return Probe::Gone;
    }
    let hello_deadline = Instant::now() + timing.probe_hello_timeout;
    let mut acked = false;
    while !acked {
        match conn.read_line(hello_deadline) {
            Ok(LinePoll::Line(line)) if line == HELLO_OK => acked = true,
            Ok(LinePoll::Line(line)) if is_event_frame(&line) => continue,
            // 连上了却一声不吭（引擎在问候前就挂死）= 仍然在场，归挂起态——
            // 与 state 段对静默的裁决一致：凭静默重拉会造出双实例，只有明确
            // 拒绝（断开 / 行协议对不上）才判不在场
            Ok(LinePoll::Pending) => return Probe::Unresponsive { port },
            _ => return Probe::Gone,
        }
    }
    // 第二段：状态。Unreachable（握手成立但 state 没等到应答）同样归挂起
    // 态——握手成立说明对面是桌宠且服务线程刚才还活着；真死了的话接管
    // 阶段会连不上，走丢失路径回到探测，不会留下双实例。
    if conn.send(STATE_LINE).is_err() {
        return Probe::Gone;
    }
    match conn.read_reply(Instant::now() + timing.probe_state_timeout) {
        Reply::Ok(v) => match parse_state(port, &v) {
            Some(info) => Probe::Alive(info),
            None => Probe::Gone,
        },
        Reply::Timeout | Reply::Unreachable(_) => Probe::Unresponsive { port },
        Reply::Err(_) => Probe::Gone,
    }
}

/// 从 `{"ok":true,"state":{…}}` 里取桌宠身份（不是这个形态 = None）
pub fn parse_state(port: u16, reply: &Value) -> Option<PetInfo> {
    let state = reply.get("state")?;
    let pid = state
        .get("pid")
        .and_then(Value::as_u64)
        .filter(|p| *p > 0)?;
    Some(PetInfo {
        port,
        pid: u32::try_from(pid).ok()?,
        managed: state
            .get("managed")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        version: state
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

/// 监督者事件连接：首行握手认领监督者身份，之后收事件帧、发保活
pub struct SupervisorConn {
    conn: Conn,
    /// 在途保活的发出时刻（None = 没有在途保活）
    inflight: Option<Instant>,
}

/// 事件连接一个 tick 读到的东西
#[derive(Debug, PartialEq)]
pub enum Poll {
    /// 应答帧（保活 / 状态请求的回包；挂起态下是桌宠侧超时帧）
    Reply(Value),
    /// 事件帧（quit / show / action …）
    Event(Value),
    /// 这一个 tick 没有数据
    Idle,
}

impl SupervisorConn {
    /// 建连 + 监督者握手。握手应答不是精确的 `{"ok":true}` = 对面不是
    /// 桌宠（或已死），按错误返回；握手窗口内的事件帧跳过（BUG-20261224-007）。
    pub fn connect(port: u16, timing: &Timing) -> io::Result<Self> {
        let mut conn = Conn::open(port, timing)?;
        conn.send(SUPERVISOR_HELLO)?;
        let deadline = Instant::now() + timing.probe_hello_timeout;
        let mut acked = false;
        while !acked {
            match conn.read_line(deadline)? {
                LinePoll::Line(line) if line == HELLO_OK => acked = true,
                LinePoll::Line(line) if is_event_frame(&line) => continue,
                LinePoll::Line(line) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("监督者握手应答不是 {HELLO_OK}：{line}"),
                    ));
                }
                LinePoll::Pending => {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "监督者握手应答超时",
                    ));
                }
                LinePoll::Closed => {
                    return Err(io::Error::other("监督者握手前连接被关闭"));
                }
            }
        }
        Ok(Self {
            conn,
            inflight: None,
        })
    }

    /// 发一次状态请求（握手后的首读 / 保活 / 面板踢一脚共用）
    pub fn request_state(&mut self) -> io::Result<()> {
        self.conn.send(STATE_LINE)?;
        self.inflight = Some(Instant::now());
        Ok(())
    }

    /// 读一个 tick（至多 `event_tick`）；返回 Err = 连接已不可用
    pub fn poll(&mut self, timing: &Timing) -> io::Result<Poll> {
        let deadline = Instant::now() + timing.event_tick;
        loop {
            match self.conn.read_line(deadline)? {
                LinePoll::Closed => return Err(io::Error::other("桌宠关闭了事件连接")),
                LinePoll::Pending => return Ok(Poll::Idle),
                LinePoll::Line(line) => match serde_json::from_str::<Value>(&line) {
                    Ok(v) if v.get("event").is_some() => return Ok(Poll::Event(v)),
                    Ok(v) if v.get("ok").is_some() => {
                        self.inflight = None;
                        return Ok(Poll::Reply(v));
                    }
                    Ok(_) => continue,
                    Err(_) => continue,
                },
            }
        }
    }

    /// 在途保活是否已超时（应答没回来 = 连接半开或桌宠服务线程停摆）
    pub fn inflight_expired(&self, timing: &Timing) -> bool {
        self.inflight
            .is_some_and(|sent| sent.elapsed() >= timing.keepalive_timeout)
    }

    /// 是否有在途保活
    pub fn has_inflight(&self) -> bool {
        self.inflight.is_some()
    }
}

#[cfg(test)]
mod tests;
