//! SMTP 服务端——收信入口（两级判定）+ 拒中继 + 超限 552。
//!
//! RCPT 两级收信判定（多地址注册制 v1 地基）：
//! 1. 域级：RCPT 域 ∈ `local_domains`（大小写不敏感）——不在 = 550（这同时
//!    就是拒中继语义：本机域之外一律拒，open relay 面为零）；
//! 2. 地址级：RCPT 完整地址已注册（`addresses.json` 在册）——未注册 = 550
//!    （注册制管「收不收」，命名自由管「叫什么」）。
//!
//! 会话纪律：命令行 CRLF 终止（2KB 限长防膨胀）；DATA 以单独 `.` 行终止 +
//! 反点填充（服务端收到的是**已填充**载荷——`.` 行首剥一个点还原原文）；
//! 载荷超 `max_message_bytes` → 552（收满即断，防内存膨胀）；信封值经
//! `smtp_envelope_safe` 拍平（CR/LF 注入面在解析点防御）。
//!
//! STARTTLS（RFC 3207，opportunistic）：`smtp.tls` 配了证书 → EHLO 广告
//! `250 STARTTLS`；客户端发起 → 220 → 服务端握手 → **会话状态全清**
//! （MAIL/RCPT 丢弃 + 要求新 EHLO——RFC 3207 §4.2 防明文阶段状态注入）；
//! 未配证书不广告（明文互操作不破——MX 惯例 opportunistic）。
//!
//! 反垃圾最小集（产品层，不靠部署环境兜底）：
//! - `max_messages_per_connection`：单连接投递数上限（默认 20，0=不限），
//!   超限 452 + 断开——公网端点防刷信灌库；
//! - `max_rcpt_failures`：单连接 RCPT 拒绝累计上限（默认 10，0=不限），
//!   超限 421 断开——地址枚举/暴力面收口；
//! - `idle_timeout_secs`：会话空闲超时（默认 300s，0=不限）——慢速攻击
//!   挂连接面收口。

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

use nemesis_mail_protocol::{extract_email_address, smtp_envelope_safe};

use crate::store::MailStore;

/// SMTP 段配置（`config.mail.json` `smtp` 节的 resolved 形态）。
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct SmtpSettings {
    /// 本面开关（server_start 按各自 enabled 起停）。
    pub enabled: bool,
    pub bind: String,
    pub port: u16,
    pub local_domains: Vec<String>,
    pub max_message_bytes: u64,
    /// STARTTLS 证书对（enabled + 路径；装配失败 = 拒绝启动）。
    pub tls: crate::TlsServerSettings,
    /// 单连接投递数上限（0=不限）。默认 20。
    pub max_messages_per_connection: u32,
    /// 单连接 RCPT 拒绝累计上限（0=不限）。默认 10。
    pub max_rcpt_failures: u32,
    /// 会话空闲超时秒（0=不限）。默认 300。
    pub idle_timeout_secs: u64,
    /// 服务端名（greeting `220 <名> SMTP ready` / EHLO 应答 `250-<名> Hello`；
    /// 公网收信场景与 PTR/域名对齐。空 = 回落 `mailbot`，存量零漂移）。
    pub ehlo_name: String,
}

impl Default for SmtpSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "127.0.0.1".to_string(),
            port: 2525,
            local_domains: Vec::new(),
            max_message_bytes: 10 * 1024 * 1024,
            tls: crate::TlsServerSettings::default(),
            max_messages_per_connection: 20,
            max_rcpt_failures: 10,
            idle_timeout_secs: 300,
            ehlo_name: String::new(),
        }
    }
}

/// 会话上下文（store + 宿主回调桥）。
pub struct SmtpCtx {
    pub store: Arc<MailStore>,
    pub host: Arc<crate::MailHost>,
}

/// accept 循环（listener 由调用方 bind 好——端口 0 场景须把真实端口带回去）。
/// shutdown 关闭 → 优雅退出（listener drop）。acceptor = STARTTLS 证书闸
/// （None = 明文面，不广告 STARTTLS——opportunistic 不破互操作）。
pub async fn run(
    listener: TcpListener,
    ctx: Arc<SmtpCtx>,
    settings: Arc<SmtpSettings>,
    acceptor: Option<Arc<TlsAcceptor>>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                crate::log(crate::MAIL_LOG_INFO, "smtp", "服务端停机（shutdown 信号）");
                break;
            }
            accepted = listener.accept() => {
                let Ok((stream, peer)) = accepted else { continue };
                let ctx = ctx.clone();
                let settings = settings.clone();
                let acceptor = acceptor.clone();
                tokio::spawn(handle_session(
                    stream,
                    ctx,
                    settings,
                    acceptor,
                    peer.to_string(),
                ));
            }
        }
    }
}

/// TLS 握手上限（握手必须迅速完成——idle 超时只管读等待，管不到握手；
/// 不包超时则 ClientHello 悬挂的会话永生）。SMTP STARTTLS 与 POP3S 共用。
pub(crate) const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// 单次写上限（对端不读时 write_all 随发送缓冲填满而悬挂——idle 窗与
/// 30s 取小；悬挂会话由此收口）。
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// 单事务 RCPT 收件人上限（RFC 5321 §4.5.3.1.8 最小 100——主流服务器
/// 100-1000；防「一封 DATA 写 N 份」的灌库面）。
pub(crate) const MAX_RCPTS_PER_TRANSACTION: usize = 100;

/// 会话 IO 形态（STARTTLS 中途升级——命令循环跨形态续跑，RFC 3207）。
enum ConnKind {
    Plain(
        BufReader<tokio::net::tcp::OwnedReadHalf>,
        tokio::net::tcp::OwnedWriteHalf,
    ),
    Tls(
        BufReader<tokio::io::ReadHalf<tokio_rustls::server::TlsStream<TcpStream>>>,
        tokio::io::WriteHalf<tokio_rustls::server::TlsStream<TcpStream>>,
    ),
}

/// 会话连接（IO 形态 + idle 预算 + 写死旗标）。
struct Conn {
    kind: ConnKind,
    idle: Option<Duration>,
    /// 写超时/写失败置位——会话循环检测后终止（写不进即死信，不再续跑）。
    dead: bool,
}

/// 有界行读取结果（BUG-20261205-024：read_line 无界缓冲到限长判定之后，
/// 单行 N GB 拒绝面失效——改 fill_buf 分块扫描，先限长后缓冲）。
pub(crate) enum LineRead {
    /// 完整一行（已剥 CR/LF，UTF-8 有效）。
    Line(String),
    /// 超过 max_bytes（连接预期关闭或（DATA 态）按超限处理）。
    OverLong,
    /// 非 UTF-8 字节（存储面 String 型，无法收载）。
    BadEncoding,
    /// 对端断开 / IO 错误 / idle 超时。
    Dead,
}

impl Conn {
    fn new(kind: ConnKind, idle: Option<Duration>) -> Self {
        Self {
            kind,
            idle,
            dead: false,
        }
    }

    /// 读一行（命令形态：2048 限长；None = 流结束/IO 错误/超限/编码非法
    /// ——命令面这些形态一律断开不回协议应答）。
    async fn read_line(&mut self) -> Option<String> {
        let res = match (&mut self.kind, self.idle) {
            (ConnKind::Plain(r, _), idle) => read_line_bounded(r, 2048, idle).await,
            (ConnKind::Tls(r, _), idle) => read_line_bounded(r, 2048, idle).await,
        };
        match res {
            LineRead::Line(s) => Some(s),
            _ => None,
        }
    }

    /// DATA 载荷行读（限长 = 消息预算——单行超 2KB 的合法邮件放行，
    /// 超预算行 → OverLong）。
    async fn read_data_line(&mut self, max_bytes: u64) -> LineRead {
        let cap = usize::try_from(max_bytes).unwrap_or(usize::MAX);
        match (&mut self.kind, self.idle) {
            (ConnKind::Plain(r, _), idle) => read_line_bounded(r, cap, idle).await,
            (ConnKind::Tls(r, _), idle) => read_line_bounded(r, cap, idle).await,
        }
    }

    /// 单行应答（写受 idle 窗（上限 30s）约束；失败或超时置 dead——写不进
    /// 即死信，会话循环终止）。写失败静默（对端感知即可，accept 循环不炸）。
    async fn send(&mut self, line: &str) {
        let bytes = format!("{line}\r\n");
        let budget = self.idle.map_or(WRITE_TIMEOUT, |d| d.min(WRITE_TIMEOUT));
        let res = match &mut self.kind {
            ConnKind::Plain(_, w) => {
                tokio::time::timeout(budget, w.write_all(bytes.as_bytes())).await
            }
            ConnKind::Tls(_, w) => {
                tokio::time::timeout(budget, w.write_all(bytes.as_bytes())).await
            }
        };
        if !matches!(res, Ok(Ok(()))) {
            self.dead = true;
        }
    }

    /// 还原裸 TCP（STARTTLS 升级前置——BufReader 缓冲丢弃是协议保证：RFC 3207
    /// 客户端必须等 220 后才发 TLS ClientHello，缓冲区无残留命令）。
    fn take_tcp(self) -> Option<TcpStream> {
        match self.kind {
            ConnKind::Plain(r, w) => r.into_inner().reunite(w).ok(),
            ConnKind::Tls(..) => None,
        }
    }
}

/// 有界读一行（读到 \n 或 max_bytes 止；tokio read_line 全量缓冲无上限，
/// 2048/8KB 判定在整行驻留内存之后——先限长后缓冲收口）。判定次序：
/// 超限先行（超长行不再做 UTF-8 解码），EOF（无终止符残行）= Dead。
pub(crate) async fn read_line_bounded<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    max_bytes: usize,
    idle: Option<Duration>,
) -> LineRead {
    let mut buf: Vec<u8> = Vec::new();
    let mut complete = false;
    while !complete {
        let chunk = if let Some(t) = idle {
            match tokio::time::timeout(t, reader.fill_buf()).await {
                Ok(Ok(c)) => c,
                Ok(Err(_)) | Err(_) => return LineRead::Dead,
            }
        } else {
            match reader.fill_buf().await {
                Ok(c) => c,
                Err(_) => return LineRead::Dead,
            }
        };
        if chunk.is_empty() {
            return LineRead::Dead; // EOF：无终止符残行不投递
        }
        let take = match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => {
                complete = true;
                i
            }
            None => chunk.len(),
        };
        buf.extend_from_slice(&chunk[..take]);
        // complete 时连 \n 本身一并消费（\n 不进 buf）。
        reader.consume(take + usize::from(complete));
        if buf.len() > max_bytes {
            return LineRead::OverLong;
        }
    }
    let Ok(mut s) = String::from_utf8(buf) else {
        return LineRead::BadEncoding;
    };
    // BUG-20261213-017：剥 CRLF 对的 CR 部分（行终止符 \n 在读取循环已消费
    // 不进 buf）——旧形态剥光全部尾 CR，SMTP DATA 载荷内容自身的尾 CR 被静默
    // 吞掉（载荷保真：wire "x\r\r\n" 内容 = "x\r"）。
    if s.ends_with('\r') {
        s.pop();
    }
    LineRead::Line(s)
}

/// 单会话处理（命令循环；IO 错误/idle 超时/闸断开/写死 = 会话结束，不炸 accept 循环）。
async fn handle_session(
    stream: TcpStream,
    ctx: Arc<SmtpCtx>,
    settings: Arc<SmtpSettings>,
    acceptor: Option<Arc<TlsAcceptor>>,
    _peer: String,
) {
    let idle = crate::idle_or_max(settings.idle_timeout_secs);
    let (reader, writer) = stream.into_split();
    let mut conn = Conn::new(ConnKind::Plain(BufReader::new(reader), writer), idle);
    // 服务端名（公网收信可配；空 = mailbot 存量零漂移）。
    let server_name: &str = {
        let t = settings.ehlo_name.trim();
        if t.is_empty() {
            "mailbot"
        } else {
            t
        }
    };
    conn.send(&format!("220 {server_name} SMTP ready")).await;

    let mut mail_from: Option<String> = None;
    let mut rcpts: Vec<String> = Vec::new();
    // 反垃圾计数（产品层闸，不靠部署环境兜底）。
    let mut msgs_delivered: u32 = 0;
    let mut rcpt_failures: u32 = 0;
    let mut in_tls = false;

    loop {
        if conn.dead {
            return; // 写超时/写失败——会话收口
        }
        let Some(line) = conn.read_line().await else {
            return; // 对端断开 / IO 错误 / idle 超时 / 命令行超限或非 UTF-8
        };
        let cmd = line.trim_end();
        let upper = cmd.to_uppercase();

        if upper.starts_with("EHLO") || upper.starts_with("HELO") {
            // RFC 5321 §4.1.4：EHLO/HELO = 会话重置点——清信封（旧 MAIL/RCPT
            // 不带入新会话语境）。
            mail_from = None;
            rcpts.clear();
            conn.send(&format!("250-{server_name} Hello")).await;
            // SIZE 广告（RFC 1870）：上限前置告知（客户端可发前自检，省得
            // 载荷推完才吃 552——互通计划 B2）。
            conn.send(&format!("250-SIZE {}", settings.max_message_bytes))
                .await;
            // STARTTLS 广告（opportunistic）：配了证书且本会话尚未升级才广告。
            if acceptor.is_some() && !in_tls {
                conn.send("250-STARTTLS").await;
            }
            conn.send("250 OK").await;
        } else if upper == "STARTTLS" {
            match (acceptor.as_ref(), in_tls) {
                (Some(a), false) => {
                    conn.send("220 Ready to start TLS").await;
                    // in_tls == false ⇒ conn 必为 Plain（类型不变量）——
                    // take_tcp 必有值，None 分支仅返回即可达。
                    let Some(tcp) = conn.take_tcp() else { return };
                    // BUG-20261205-030：握手不受 idle 管辖（idle 是读等待闸，
                    // 握手是协议协商）——固定 30s 帽，ClientHello 悬挂会话收口。
                    match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, a.accept(tcp)).await {
                        Ok(Ok(tls)) => {
                            let (r, w) = tokio::io::split(tls);
                            conn = Conn::new(ConnKind::Tls(BufReader::new(r), w), idle);
                            in_tls = true;
                            // RFC 3207 §4.2：TLS 层建立 = 会话状态全清——
                            // 明文阶段的 MAIL/RCPT 信封必须丢弃（防状态注入）。
                            mail_from = None;
                            rcpts.clear();
                            crate::log(
                                crate::MAIL_LOG_INFO,
                                "smtp",
                                "STARTTLS 握手完成（会话状态已重置）",
                            );
                        }
                        Ok(Err(e)) => {
                            crate::log(
                                crate::MAIL_LOG_INFO,
                                "smtp",
                                &format!("STARTTLS 握手失败: {e}"),
                            );
                            return; // 握手失败断开——TLS 层错误不回协议层
                        }
                        Err(_) => {
                            crate::log(crate::MAIL_LOG_INFO, "smtp", "STARTTLS 握手超时（30s）");
                            return;
                        }
                    }
                }
                (None, _) => conn.send("502 STARTTLS not available").await,
                (_, true) => conn.send("503 TLS already active").await,
            }
        } else if let Some(rest) = strip_ci(cmd, "MAIL FROM:") {
            let addr = extract_envelope_addr(Some(rest));
            mail_from = Some(addr);
            rcpts.clear();
            conn.send("250 OK").await;
        } else if let Some(rest) = strip_ci(cmd, "RCPT TO:") {
            // RFC 5321 §4.1.4：RCPT 必须在 MAIL 之后（无信封来源的收件人
            // 指向无从谈起）。
            if mail_from.is_none() {
                conn.send("503 need MAIL first").await;
                continue;
            }
            let raw = extract_envelope_addr(Some(rest));
            match accept_rcpt(&raw, &ctx.store, &settings.local_domains) {
                Ok(canonical) => match rcpt_admission(&rcpts, &canonical) {
                    RcptAdmission::Admit => {
                        // 投递用注册表规范形（大小写不敏感命中——投递目录
                        // 必须用注册原形，Linux 大小写敏感文件系统上按 RCPT
                        // 拼写拼目录会开出错别库）。
                        rcpts.push(canonical);
                        conn.send("250 OK").await;
                    }
                    RcptAdmission::Duplicate => conn.send("250 OK").await,
                    RcptAdmission::AtCap => {
                        crate::log(
                            crate::MAIL_LOG_INFO,
                            "smtp",
                            &format!("RCPT 数超上限（{MAX_RCPTS_PER_TRANSACTION}）→ 452"),
                        );
                        conn.send("452 too many recipients").await;
                    }
                },
                Err(RcptError::Transient(reason)) => {
                    // 本地错误（注册表读取失败等）= 临时类 451，不计入枚举闸
                    // ——收件人地址没有做错任何事，计闸会惩罚无辜拼写。
                    crate::log(
                        crate::MAIL_LOG_ERROR,
                        "smtp",
                        &format!("RCPT 本地错误 {raw}: {reason}"),
                    );
                    conn.send(&format!("451 {reason}")).await;
                }
                Err(RcptError::Permanent(reason)) => {
                    crate::log(
                        crate::MAIL_LOG_INFO,
                        "smtp",
                        &format!("RCPT 拒收 {raw}: {reason}"),
                    );
                    // RCPT 失败闸：容忍 max 次拒绝（各 550 正常拒收语义），
                    // 第 max+1 次 → 421 断开（地址枚举/暴力面收口）。
                    rcpt_failures = rcpt_failures.saturating_add(1);
                    if settings.max_rcpt_failures != 0 && rcpt_failures > settings.max_rcpt_failures
                    {
                        crate::log(
                            crate::MAIL_LOG_INFO,
                            "smtp",
                            &format!("RCPT 失败数超限（{}）断开", settings.max_rcpt_failures),
                        );
                        conn.send(&format!(
                            "421 too many failures, closing connection (limit {})",
                            settings.max_rcpt_failures
                        ))
                        .await;
                        return;
                    }
                    conn.send(&format!("550 {reason}")).await;
                }
            }
        } else if upper == "DATA" {
            if mail_from.is_none() || rcpts.is_empty() {
                conn.send("503 need MAIL and RCPT first").await;
                continue;
            }
            // 投递数闸：到限的下一个 DATA → 452 + 断开（公网端点防刷信灌库）。
            if settings.max_messages_per_connection != 0
                && msgs_delivered >= settings.max_messages_per_connection
            {
                crate::log(
                    crate::MAIL_LOG_INFO,
                    "smtp",
                    &format!(
                        "单连接投递数超限（{}）断开",
                        settings.max_messages_per_connection
                    ),
                );
                conn.send("452 too many messages on this connection").await;
                return;
            }
            // RFC 5321：DATA 就绪必答 354（真实客户端等它才发载荷——漏发
            // 会让对端会话挂死，测试读行错位假绿也源于此）。
            conn.send("354 Start mail input, end with <CRLF>.<CRLF>")
                .await;
            match read_data(&mut conn, settings.max_message_bytes).await {
                Ok(data) => match deliver_all(&ctx, mail_from.as_deref(), &rcpts, &data) {
                    Ok(first_id) => {
                        msgs_delivered = msgs_delivered.saturating_add(1);
                        conn.send(&format!("250 OK queued as {first_id}")).await;
                    }
                    Err(e) => {
                        crate::log(crate::MAIL_LOG_ERROR, "smtp", &format!("投递失败: {e}"));
                        conn.send(&format!("451 local error: {e}")).await;
                    }
                },
                Err(DataError::TooLarge) => {
                    // BUG-20261205-025：552 后载荷仍在途——排干到终止行再续
                    // 会话（直接回命令循环会把余下载荷当命令解析造成失步，
                    // 直接断开会以 RST 吞掉对端还没读走的 552）。
                    crate::log(
                        crate::MAIL_LOG_INFO,
                        "smtp",
                        "载荷超限 → 552 + 排干在途载荷",
                    );
                    conn.send("552 message exceeds maximum size").await;
                    if !drain_data(&mut conn, settings.max_message_bytes).await {
                        return;
                    }
                }
                Err(DataError::BadEncoding) => {
                    // 非 UTF-8 载荷 = 存储面无法收载，诚实拒收（不静默断连）。
                    crate::log(
                        crate::MAIL_LOG_INFO,
                        "smtp",
                        "载荷含非 UTF-8 字节 → 550 + 排干",
                    );
                    conn.send("550 message not accepted: payload must be UTF-8 text")
                        .await;
                    if !drain_data(&mut conn, settings.max_message_bytes).await {
                        return;
                    }
                }
                Err(DataError::Io) => return,
            }
            // RFC 5321 §4.1.4：事务收尾即清信封（成败一致——不清则裸 DATA
            // 重放上一封投递）。
            mail_from = None;
            rcpts.clear();
        } else if upper == "RSET" {
            mail_from = None;
            rcpts.clear();
            conn.send("250 OK").await;
        } else if upper == "NOOP" {
            conn.send("250 OK").await;
        } else if upper.starts_with("VRFY") {
            conn.send("252 cannot verify, but will attempt delivery")
                .await;
        } else if upper == "QUIT" {
            conn.send("221 mailbot closing").await;
            return;
        } else {
            conn.send("500 unrecognized command").await;
        }
    }
}

enum DataError {
    TooLarge,
    /// 载荷含非 UTF-8 字节（存储面 String 型，无法收载——诚实拒收而非静默断连）。
    BadEncoding,
    Io,
}

/// 读 DATA 载荷（`.` 单独行终止 + 反点填充还原；行读取与命令闸同源有界
/// 原语但行限长 = 消息预算——单行超 2KB 的合法邮件（minified HTML / data
/// URI / 未折行 base64）放行，超预算行 → 552）。
async fn read_data(conn: &mut Conn, max_bytes: u64) -> Result<String, DataError> {
    let mut out = String::new();
    loop {
        match conn.read_data_line(max_bytes).await {
            LineRead::Line(line) => {
                if line == "." {
                    return Ok(out);
                }
                // 反点填充：行首 '.' 剥一个点（"..x" → ".x"；"." 已作终止符处理）。
                let unstuffed = line.strip_prefix('.').unwrap_or(&line);
                out.push_str(unstuffed);
                out.push_str("\r\n");
                if out.len() as u64 > max_bytes {
                    return Err(DataError::TooLarge);
                }
            }
            LineRead::OverLong => return Err(DataError::TooLarge),
            LineRead::BadEncoding => return Err(DataError::BadEncoding),
            LineRead::Dead => return Err(DataError::Io),
        }
    }
}

/// 552/550 后排干在途载荷（读到 `.` 终止行、预算耗尽或连接死）——不排干
/// 则余下载荷被当命令解析（会话失步 + 500 洪泛）；排干预算 = 2×max_message_bytes
/// （超预算断开——恶意无限载荷不放行）。返回 true = 会话可继续。
async fn drain_data(conn: &mut Conn, max_bytes: u64) -> bool {
    let budget = max_bytes.saturating_mul(2);
    let mut drained: u64 = 0;
    loop {
        match conn.read_data_line(max_bytes).await {
            LineRead::Line(line) => {
                if line == "." {
                    return true;
                }
                drained = drained.saturating_add(line.len() as u64 + 2);
            }
            LineRead::OverLong => {
                // 超限行已按 max_bytes 消费掉——按预算记账继续找终止行。
                drained = drained.saturating_add(max_bytes.min(u64::from(u32::MAX)));
            }
            LineRead::BadEncoding | LineRead::Dead => return false,
        }
        if drained > budget {
            crate::log(crate::MAIL_LOG_INFO, "smtp", "排干预算耗尽（2×max）断开");
            return false;
        }
    }
}

/// 信封地址提取（`<x@y>` 尖括号形态或裸地址；经 envelope_safe 拍平）。
fn extract_envelope_addr(rest: Option<&str>) -> String {
    let raw = rest.unwrap_or("");
    let trimmed = raw.trim();
    // BUG-20261122-008：`s < e` 序守卫必须显式——`find('<')` 与
    // `rfind('>')` 各自独立，"abc>def<" 形态（'<' 在 '>' 之后）产出逆序
    // 区间 `&trimmed[s+1..e]` = slice range panic（远程可触发：一行
    // MAIL FROM 即崩会话任务）。括号次序不合法 = 按无括号形态走裸地址
    // 回落（smtp_envelope_safe 拍平），协议面回 250 继续会话。
    let addr = match (trimmed.find('<'), trimmed.rfind('>')) {
        (Some(s), Some(e)) if s < e => &trimmed[s + 1..e],
        _ => trimmed,
    };
    smtp_envelope_safe(extract_email_address(addr))
}

/// 大小写不敏感前缀剥离（RFC 5321 动词不分大小写；返回前缀后的剩余部分）。
fn strip_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let sb = s.as_bytes();
    let pb = prefix.as_bytes();
    // BUG-20261122-008：比较必须走 bytes 面——旧形态 `s[..prefix.len()]`
    // 只有字节长度守卫（`s.len() >= prefix.len()`），prefix 是 ASCII 动词
    // 而 `s` 是网络行，CJK 开头行字节 prefix.len() 落在多字节字符中间 =
    // str 切片 panic（远程一行 "邮……" 即崩会话任务）。bytes 切片恒安全；
    // 比较成功 ⇒ 前 pb.len() 字节恰为 ASCII prefix ⇒ str 侧
    // `&s[pb.len()..]` 必在字符边界（web handlers/logs.rs:736 同族先例）。
    if sb.len() >= pb.len() && sb[..pb.len()].eq_ignore_ascii_case(pb) {
        Some(&s[pb.len()..])
    } else {
        None
    }
}

/// RCPT 判定错误分类：Permanent = 拒收 550（计入枚举闸——地址本身被拒）；
/// Transient = 本地错误 451（不计闸——收件人地址没做错任何事）。
enum RcptError {
    Permanent(String),
    Transient(String),
}

/// RCPT 两级判定：域 ∈ local_domains 且地址已注册。返回注册表规范形
/// （BUG-20261205-028：地址匹配大小写不敏感——投递目录必须用注册表原形，
/// Linux 大小写敏感文件系统上按 RCPT 拼写拼目录会开出错别库）。
fn accept_rcpt(addr: &str, store: &MailStore, domains: &[String]) -> Result<String, RcptError> {
    let Some((_, domain)) = addr.rsplit_once('@') else {
        return Err(RcptError::Permanent("address rejected: malformed".into()));
    };
    let domain_lc = domain.to_lowercase();
    if !domains.iter().any(|d| d.to_lowercase() == domain_lc) {
        // 域不在本机域 = 拒中继（open relay 面为零）。
        return Err(RcptError::Permanent("relay access denied".into()));
    }
    let registered = store
        .list_addresses()
        .map_err(|e| RcptError::Transient(format!("local error: {e}")))?;
    match registered
        .iter()
        .find(|a| a.address.eq_ignore_ascii_case(addr))
    {
        Some(entry) => Ok(entry.address.clone()),
        None => Err(RcptError::Permanent(
            "address rejected: not registered".into(),
        )),
    }
}

/// 同事务 RCPT 准入判定（BUG-20261205-029：无上限无去重 → 一封 DATA 写
/// N 份灌库面）：Duplicate = 幂等 250；AtCap = 452；Admit。
pub(crate) enum RcptAdmission {
    Admit,
    Duplicate,
    AtCap,
}

pub(crate) fn rcpt_admission(rcpts: &[String], canonical: &str) -> RcptAdmission {
    if rcpts.iter().any(|r| r == canonical) {
        RcptAdmission::Duplicate
    } else if rcpts.len() >= MAX_RCPTS_PER_TRANSACTION {
        RcptAdmission::AtCap
    } else {
        RcptAdmission::Admit
    }
}

/// 投递到全部 RCPT（每个已注册收件人一个库）；返回首个 id。
fn deliver_all(
    ctx: &SmtpCtx,
    from: Option<&str>,
    rcpts: &[String],
    data: &str,
) -> Result<String, String> {
    let mut first_id = String::new();
    for rcpt in rcpts {
        let id = ctx.store.deliver(rcpt, data)?;
        if first_id.is_empty() {
            first_id = id.clone();
        }
        let subject = crate::store::extract_header(data, "Subject").unwrap_or_default();
        ctx.host.audit(
            "mail.deliver",
            &serde_json::json!({"id": id, "mailbox": rcpt, "from": from.unwrap_or("")}).to_string(),
        );
        ctx.host.notify_mail_in(
            &serde_json::json!({
                "id": id,
                "mailbox": rcpt,
                "from": from.unwrap_or(""),
                "to": rcpt,
                "subject": subject,
                "ts_ms": now_ms(),
            })
            .to_string(),
        );
    }
    if first_id.is_empty() {
        return Err("无有效收件人".to_string());
    }
    Ok(first_id)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
