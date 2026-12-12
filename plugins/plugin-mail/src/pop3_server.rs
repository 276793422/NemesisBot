//! POP3 服务端——RFC 1939 最小集（USER/PASS/STAT/LIST/UIDL/RETR/TOP/DELE/
//! RSET/NOOP/QUIT）+ 按地址库映射。
//!
//! 库映射（多地址注册制）：
//! - `USER <注册地址>` → 本会话只看该地址的库；
//! - 不发 USER（免认证形态）→ 全部注册地址库并集；
//! - `USER <未注册地址>` → `-ERR unknown user`（注册闸在枚举面诚实拒绝）。
//!
//! UIDL 带地址前缀（`<地址>/<文件名>`）——并集模式下跨库文件名（同毫秒
//! 时钟回拨极端场景）不重名，客户端去重锚不串库。
//!
//! 会话快照：库列表在进入 TRANSACTION 态时定格（会话中途新到信不出现，
//! 下一会话可见——RFC 1939 语义）。DELE 只做会话级标记，QUIT 时真删
//! （落库）；RSET 清标记。
//!
//! RETR/TOP 出站载荷重新点填充（POP3 终止符与 SMTP 同构——载荷中行首 `.`
//! 必须双写，客户端剥还原）。
//!
//! 认证：`pop3.password` 非空 = PASS 必须精确匹配（空 PASS 拒）；为空 =
//! 开放（并集）。无 APOP。
//!
//! 安全闸（产品层 fail-closed，不靠部署环境兜底）：
//! - 非回环绑址 + 免认证 → [`admission`] 拒绝启动（并集对任何可达者可见，
//!   没有合法非回环场景，不可豁免）；
//! - 非回环绑址 + 明文认证（未启 TLS）→ 默认拒绝启动，`allow_plaintext_auth`
//!   显式逃生（Dovecot disable_plaintext_auth 同型——LAN 内网自担风险）；
//! - 回环绑址不受限（本机测试/调试合法）；
//! - POP3S：`tls.enabled` 整面 implicit TLS（握手失败断开，不回协议错误）；
//!   TLS 装配失败 = 启动失败（fail-closed）；
//! - 会话空闲超时 `idle_timeout_secs`（默认 600s；0=不限）——慢速攻击
//!   挂连接面收口。

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

use crate::smtp_server::{LineRead, TLS_HANDSHAKE_TIMEOUT, WRITE_TIMEOUT, read_line_bounded};
use crate::store::MailStore;

/// POP3 段配置（resolved 形态；`password_ref` 由宿主解析后以 `password`
/// 注入——插件不见 vault）。
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct Pop3Settings {
    /// 本面开关（server_start 按各自 enabled 起停）。
    pub enabled: bool,
    pub bind: String,
    pub port: u16,
    /// 认证用户名（信息面；闸只看 password）。
    pub username: String,
    /// 非空 = PASS 必须匹配；空 = 开放。
    pub password: String,
    /// POP3S（整面 implicit TLS）：enabled + 证书对；装配失败 = 拒绝启动。
    pub tls: crate::TlsServerSettings,
    /// 非回环 + 明文认证（无 TLS）逃生阀（默认 false = 拒绝启动）。
    /// Dovecot disable_plaintext_auth 同型——LAN 内网明文需显式自担。
    pub allow_plaintext_auth: bool,
    /// 会话空闲超时秒（单条读等待上限；0 = 不限）。默认 600。
    pub idle_timeout_secs: u64,
}

impl Default for Pop3Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: "127.0.0.1".to_string(),
            port: 1110,
            username: String::new(),
            password: String::new(),
            tls: crate::TlsServerSettings::default(),
            allow_plaintext_auth: false,
            idle_timeout_secs: 600,
        }
    }
}

pub struct Pop3Ctx {
    pub store: Arc<MailStore>,
    pub host: Arc<crate::MailHost>,
}

/// 启动准入闸（bind 前零副作用纯判定 + TLS 装配；失败 = 拒绝启动）。
///
/// 回环绑址全放行；非回环按三态：
/// 1. TLS 在 → 通过（POP3S 正道）；
/// 2. 免认证（password 空）→ **拒绝，不可豁免**（并集全库对任何可达者可见）；
/// 3. 明文密码 + 未显式 `allow_plaintext_auth` → **拒绝**（默认 fail-closed，
///    显式逃生 = LAN 内网自担）。
pub fn admission(cfg: &Pop3Settings) -> Result<Option<Arc<TlsAcceptor>>, String> {
    let tls = crate::build_face_tls(&cfg.tls, "POP3")?;
    if crate::is_loopback_bind(&cfg.bind) {
        return Ok(tls.map(crate::to_acceptor));
    }
    if cfg.password.is_empty() {
        return Err(format!(
            "POP3 拒绝启动：免认证形态禁止非回环绑址 {}（全部地址库对任何可达者可见）\
             ——配置 pop3.password，或把 bind 收回 127.0.0.1",
            cfg.bind
        ));
    }
    if tls.is_none() && !cfg.allow_plaintext_auth {
        return Err(format!(
            "POP3 拒绝启动：非回环绑址 {} + 明文认证（未启用 pop3.tls）——\
             公网部署请启用 POP3S（pop3.tls.enabled + 证书）；\
             内网明文需显式设 pop3.allow_plaintext_auth = true（自担风险）",
            cfg.bind
        ));
    }
    Ok(tls.map(crate::to_acceptor))
}

/// 会话内消息条目（TRANSACTION 快照定格）。
struct SnapMsg {
    id: String,
    path: PathBuf,
    size: u64,
    uidl: String,
    deleted: bool,
}

/// accept 循环（acceptor = POP3S；None = 明文——非回环明文形态已在 admission
/// 闸被拒，此处 None 只可能来自回环绑址）。
pub async fn run(
    listener: TcpListener,
    ctx: Arc<Pop3Ctx>,
    settings: Arc<Pop3Settings>,
    acceptor: Option<Arc<TlsAcceptor>>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                crate::log(crate::MAIL_LOG_INFO, "pop3", "服务端停机（shutdown 信号）");
                break;
            }
            accepted = listener.accept() => {
                let Ok((stream, peer)) = accepted else { continue };
                let ctx = ctx.clone();
                let settings = settings.clone();
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    match acceptor {
                        Some(a) => {
                            // BUG-20261205-030：握手固定 30s 帽（idle 只管读
                            // 等待，管不到协议协商——悬挂握手会话收口）。
                            match tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, a.accept(stream)).await
                            {
                                Ok(Ok(s)) => handle_session(s, ctx, settings).await,
                                Ok(Err(e)) => crate::log(
                                    crate::MAIL_LOG_INFO,
                                    "pop3",
                                    &format!("TLS 握手失败（{peer}）：{e}"),
                                ),
                                Err(_) => crate::log(
                                    crate::MAIL_LOG_INFO,
                                    "pop3",
                                    &format!("POP3S 握手超时（{peer}）"),
                                ),
                            }
                        }
                        None => handle_session(stream, ctx, settings).await,
                    }
                });
            }
        }
    }
}

async fn handle_session<S>(stream: S, ctx: Arc<Pop3Ctx>, settings: Arc<Pop3Settings>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let idle = crate::idle_or_max(settings.idle_timeout_secs);
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    if !write_line(&mut writer, "+OK mailbot POP3 ready\r\n", idle).await {
        return;
    }

    // USER 解析结果：None = 未发 USER（免认证并集形态）；Some(addr) = 本库。
    let mut mailbox: Option<String> = None;
    // USER 指名未注册地址后的锁定位：fail-open 防线——指定了不存在的库就
    // 不允许静默回落并集视图（显式点名 ≠ 未点名，语义必须分开）。
    let mut user_rejected = false;
    let mut authed = settings.password.is_empty(); // 开放形态直接视为已认证
    // BUG-20261205-034：None = 未定格（is_empty() 哨兵把空库快照当未构建
    // ——每命令重建 + 会话中途新信可见，TRANSACTION 快照定格语义破）。
    let mut snap: Option<Vec<SnapMsg>> = None;

    loop {
        let Some(line) = read_line(&mut reader, idle).await else {
            return;
        };
        // BUG-20261205-033：密码含首尾空白合法——PASS 参数取 CRLF 剥离后的
        // 原始形态（通用 arg.trim 会把「  secret 」型密码判死）。
        let raw_line = line.trim_end_matches(['\r', '\n']).to_string();
        let trimmed = line.trim_end();
        let (cmd, arg) = match trimmed.split_once(' ') {
            Some((c, a)) => (c.to_uppercase(), a.trim().to_string()),
            None => (trimmed.to_uppercase(), String::new()),
        };

        let resp = match cmd.as_str() {
            "USER" => {
                // USER 任何形态都改变库视图语义——旧快照必须作废重建
                // （不清则换库后 STAT 复用上一视图：并集误报单库计数）。
                snap = None;
                if arg.is_empty() {
                    // 空 USER = 并集形态入口。
                    mailbox = None;
                    user_rejected = false;
                    "+OK union mailbox mode\r\n".to_string()
                } else {
                    match ctx.store.list_addresses() {
                        Err(e) => {
                            // BUG-20261205-032：注册表读取失败 = 本地临时错误
                            //（旧的 unwrap_or_default() 把故障伪装成「无注册
                            // 用户」永久拒绝）。
                            crate::log(
                                crate::MAIL_LOG_ERROR,
                                "pop3",
                                &format!("USER 注册表读取失败：{e}"),
                            );
                            "-ERR local error, try later\r\n".to_string()
                        }
                        Ok(registered) => {
                            // BUG-20261205-028：地址匹配大小写不敏感，命中取
                            // 注册表规范形（投递/快照目录一律用注册原形）。
                            match registered
                                .iter()
                                .find(|a| a.address.eq_ignore_ascii_case(&arg))
                            {
                                Some(entry) => {
                                    mailbox = Some(entry.address.clone());
                                    user_rejected = false;
                                    "+OK\r\n".to_string()
                                }
                                None => {
                                    mailbox = None;
                                    user_rejected = true;
                                    "-ERR unknown user\r\n".to_string()
                                }
                            }
                        }
                    }
                }
            }
            "PASS" => {
                if authed {
                    // 开放形态重复 PASS / 无 USER 直接 PASS：宽容 +OK。
                    "+OK\r\n".to_string()
                } else {
                    // BUG-20261205-033：raw 形态与 trim 形态任一命中（双恒时
                    // 比对——宽容宽松客户端多打空格，不宽容把空白密码判死）。
                    let raw_arg = pop3_pass_raw_arg(&raw_line, &arg);
                    if constant_time_eq(&raw_arg, &settings.password)
                        || constant_time_eq(&arg, &settings.password)
                    {
                        authed = true;
                        "+OK authenticated\r\n".to_string()
                    } else {
                        "-ERR authentication failed\r\n".to_string()
                    }
                }
            }
            "QUIT" => {
                // BUG-20261205-026：RFC 1939 §4——QUIT 在 AUTHORIZATION 态
                // 同样合法（+OK 后关连接）；留在 authed/user_rejected 闸后
                // 会让未认证会话挂到 idle 超时（600s）才释放。DELE 标记只在
                // 已认证事务态存在（未认证时 snap 必为 None，无删可落）。
                if let Some(s) = snap.as_ref() {
                    apply_deletes(&ctx, s);
                }
                let _ = write_line(&mut writer, "+OK mailbot signing off\r\n", idle).await;
                return;
            }
            "APOP" => "-ERR APOP not supported\r\n".to_string(),
            "STAT" | "LIST" | "UIDL" | "RETR" | "TOP" | "DELE" | "RSET" | "NOOP" => {
                if !authed {
                    "-ERR not authenticated\r\n".to_string()
                } else if user_rejected {
                    "-ERR unknown user\r\n".to_string()
                } else {
                    if snap.is_none() {
                        snap = Some(build_snapshot(&ctx.store, mailbox.as_deref()));
                    }
                    transaction(snap.as_mut().unwrap(), &cmd, &arg, &ctx.store).await
                }
            }
            _ => "-ERR unrecognized command\r\n".to_string(),
        };
        if !write_line(&mut writer, &resp, idle).await {
            return;
        }
    }
}

/// 带超时写（BUG-20261205-030：对端不读时 write_all 随发送缓冲填满悬挂
/// ——idle 窗与 30s 取小；false = 写死，会话收口）。
async fn write_line<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    line: &str,
    idle: Option<Duration>,
) -> bool {
    let budget = idle.map_or(WRITE_TIMEOUT, |d| d.min(WRITE_TIMEOUT));
    tokio::time::timeout(budget, writer.write_all(line.as_bytes()))
        .await
        .map(|r| r.is_ok())
        .unwrap_or(false)
}

/// PASS 原始参数提取（BUG-20261205-033：`PASS ` 前缀大小写不敏感剥离后的
/// 剩余部分；前缀不匹配的边角回落 trim 形 arg。字节比较成功 ⇒ 前 5 字节
/// 恰为 ASCII "PASS " ⇒ `raw_line[5..]` 必在字符边界）。
fn pop3_pass_raw_arg(raw_line: &str, trimmed_arg: &str) -> String {
    let b = raw_line.as_bytes();
    if b.len() >= 5 && b[..4].eq_ignore_ascii_case(b"PASS") && b[4] == b' ' {
        raw_line[5..].to_string()
    } else {
        trimmed_arg.to_string()
    }
}

/// TRANSACTION 态命令应答（STAT/LIST/UIDL/RETR/TOP/DELE/RSET/NOOP）。
async fn transaction(snap: &mut [SnapMsg], cmd: &str, arg: &str, store: &MailStore) -> String {
    match cmd {
        "STAT" => {
            let (n, bytes) = snap
                .iter()
                .filter(|m| !m.deleted)
                .fold((0u32, 0u64), |(n, b), m| (n + 1, b + m.size));
            format!("+OK {n} {bytes}\r\n")
        }
        "LIST" => {
            if !arg.is_empty() {
                // BUG-20261212-044：完整快照定位（真号），deleted → -ERR。
                return msg_by_num(snap, arg)
                    .filter(|m| !m.deleted)
                    .map(|m| {
                        let num = snap.iter().position(|x| x.id == m.id).unwrap_or(0) + 1;
                        format!("+OK {num} {}\r\n", m.size)
                    })
                    .unwrap_or_else(|| {
                        "-ERR no such message
"
                        .to_string()
                    });
            }
            // RFC 1939 §4：deleted 不入列举，但**保留真号**（重编号禁令）。
            let total: u64 = snap.iter().filter(|m| !m.deleted).map(|m| m.size).sum();
            let count = snap.iter().filter(|m| !m.deleted).count();
            let mut out = format!("+OK {count} {total}\r\n");
            for (i, m) in snap.iter().enumerate() {
                if m.deleted {
                    continue;
                }
                out.push_str(&format!("{} {}\r\n", i + 1, m.size));
            }
            out.push_str(".\r\n");
            out
        }
        "UIDL" => {
            if !arg.is_empty() {
                // BUG-20261212-044：同 LIST arg——真号定位，deleted → -ERR。
                return msg_by_num(snap, arg)
                    .filter(|m| !m.deleted)
                    .map(|m| {
                        let num = snap.iter().position(|x| x.id == m.id).unwrap_or(0) + 1;
                        format!("+OK {num} {}\r\n", m.uidl)
                    })
                    .unwrap_or_else(|| {
                        "-ERR no such message
"
                        .to_string()
                    });
            }
            let mut out = "+OK\r\n".to_string();
            for (i, m) in snap.iter().enumerate() {
                if m.deleted {
                    continue;
                }
                out.push_str(&format!("{} {}\r\n", i + 1, m.uidl));
            }
            out.push_str(".\r\n");
            out
        }
        "RETR" => {
            // BUG-20261212-044：真号定位 + deleted 诚实 -ERR（旧压缩序号
            // 把 DELE 后的信错位投递）。
            let Some(m) = msg_by_num(snap, arg).filter(|m| !m.deleted) else {
                return "-ERR no such message
"
                .to_string();
            };
            // BUG-20261205-036：快照路径可能因会话中途 dashboard mark_read
            //（new→cur 平移）失效——读失败回源按 id 重定位再读一次。
            let eml = match std::fs::read_to_string(&m.path) {
                Ok(e) => e,
                Err(_) => match store.read_raw(&m.id) {
                    Ok(e) => e,
                    Err(_) => {
                        return "-ERR message unreadable
"
                        .to_string();
                    }
                },
            };
            let mut out = format!("+OK {} octets\r\n", eml.len());
            out.push_str(&dot_stuff(&eml));
            out.push_str(".\r\n");
            out
        }
        "TOP" => {
            let mut parts = arg.split_whitespace();
            let (Some(num), Some(lines)) = (parts.next(), parts.next()) else {
                return "-ERR TOP requires two arguments
"
                .to_string();
            };
            let Ok(k) = lines.parse::<usize>() else {
                return "-ERR bad line count
"
                .to_string();
            };
            // BUG-20261212-044：真号定位（同 RETR）。
            let Some(m) = msg_by_num(snap, num).filter(|m| !m.deleted) else {
                return "-ERR no such message
"
                .to_string();
            };
            let eml = match std::fs::read_to_string(&m.path) {
                Ok(e) => e,
                Err(_) => match store.read_raw(&m.id) {
                    Ok(e) => e,
                    Err(_) => {
                        return "-ERR message unreadable
"
                        .to_string();
                    }
                },
            };
            let (headers, body) = split_headers_body(&eml);
            let head_lines: Vec<&str> = body.lines().take(k).collect();
            // 组装完整多行载荷后统一出站点填充（与 RETR 同口径：行首 `.`
            // 必须双写，客户端剥还原；缺填充时正文行首 `.` 行——尤其单独
            // `.` 行——会被客户端当响应终止符，提前终结 + 余下字节被当
            // 命令解析 = 会话失步）。
            let mut content = String::new();
            content.push_str(&headers);
            content.push_str("\r\n\r\n");
            content.push_str(&head_lines.join("\r\n"));
            content.push_str("\r\n");
            let mut out = String::from("+OK\r\n");
            out.push_str(&dot_stuff(&content));
            out.push_str(".\r\n");
            out
        }
        "DELE" => {
            // BUG-20261212-044：真号定位 + 已删 -ERR（旧压缩序号下对同一号
            // 重复 DELE 会把**无辜后继信**标记删除——filtered[1] 指到下一封）。
            let Some(target) = msg_by_num(snap, arg).filter(|m| !m.deleted) else {
                return "-ERR no such message
"
                .to_string();
            };
            // 会话级标记：按 uidl 找回完整快照条目置位（不可变借用先行结束
            // 再可变借用——target 持有 &snap 期间不能 iter_mut）。
            let uidl = target.uidl.clone();
            if let Some(full) = snap.iter_mut().find(|x| x.uidl == uidl) {
                full.deleted = true;
            }
            "+OK message deleted\r\n".to_string()
        }
        "RSET" => {
            for m in snap.iter_mut() {
                m.deleted = false;
            }
            "+OK\r\n".to_string()
        }
        "NOOP" => "+OK\r\n".to_string(),
        _ => "-ERR unrecognized command\r\n".to_string(),
    }
}

/// QUIT 落库真删（DELE 标记的消息）。
fn apply_deletes(ctx: &Pop3Ctx, snap: &[SnapMsg]) {
    for m in snap.iter().filter(|m| m.deleted) {
        if let Err(e) = ctx.store.delete(&m.id) {
            crate::log(
                crate::MAIL_LOG_WARN,
                "pop3",
                &format!("QUIT 删除失败 {}: {e}", m.id),
            );
        } else {
            ctx.host.audit(
                "mail.delete",
                &serde_json::json!({"id": m.id, "via": "pop3"}).to_string(),
            );
        }
    }
}

/// 快照构建（并集 = 全部注册地址库；单库 = 指定地址）。
fn build_snapshot(store: &MailStore, mailbox: Option<&str>) -> Vec<SnapMsg> {
    let mut out = Vec::new();
    let boxes: Vec<String> = match mailbox {
        Some(addr) => vec![addr.to_string()],
        None => match store.list_addresses() {
            Ok(reg) => reg.into_iter().map(|a| a.address).collect(),
            Err(_) => Vec::new(),
        },
    };
    for b in boxes {
        let dir = store.root().join(&b);
        for (sub, _seen) in [("new", false), ("cur", true)] {
            let Ok(entries) = std::fs::read_dir(dir.join(sub)) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("eml") {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let id = name.trim_end_matches(".eml").to_string();
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                out.push(SnapMsg {
                    uidl: format!("{b}/{name}"),
                    id,
                    path: path.clone(),
                    size,
                    deleted: false,
                });
            }
        }
    }
    // 文件名前缀 = 时间戳定宽 → 字典序升序 = 时间升序（稳定序号语义）。
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// 1-based 消息号 → 快照条目（**完整快照**定位，BUG-20261212-044：
/// RFC 1939 §3 明文禁止 TRANSACTION 态重编号——DELE 只置标记不改其他
/// 消息号；旧实现先 filter 掉 deleted 再按压缩序号取信，DELE 后全部
/// 后续消息号前移一位：客户端按原编号 RETR 拿到错的信、对同一号重复
/// DELE 会误删无辜后继信）。deleted 条目由调用方判定（-ERR）。
fn msg_by_num<'a>(msgs: &'a [SnapMsg], num: &str) -> Option<&'a SnapMsg> {
    let n: usize = num.parse().ok()?;
    if n == 0 {
        return None;
    }
    msgs.get(n - 1)
}

/// POP3 出站点填充（行首 `.` 双写）。
fn dot_stuff(eml: &str) -> String {
    let mut out = String::with_capacity(eml.len() + 16);
    for line in eml.split_inclusive('\n') {
        if line.starts_with('.') {
            out.push('.');
        }
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str("\r\n");
        }
    }
    out
}

/// 常数时间字节比较（等长 XOR 折叠——与宿主 `nemesis_utils::verify_token`、
/// plugin-roaming `constant_time_eq` 同族形态；插件自持依赖，不引
/// nemesis-utils）。
///
/// 消费方 = PASS 密码比对：POP3S 准入允许非回环绑址（公网可达面上的认证
/// 比对面），普通 `==` 长度前缀短路比较泄露前缀匹配长度——与 BUG-20261126-126
/// （rendezvous 名册 token）同族的时序侧信道纵深防御口径收口。
pub(crate) fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// 头块 / 正文切分。
fn split_headers_body(eml: &str) -> (String, String) {
    match eml.find("\r\n\r\n") {
        Some(i) => (eml[..i].to_string(), eml[i + 4..].to_string()),
        None => match eml.find("\n\n") {
            Some(i) => (eml[..i].to_string(), eml[i + 2..].to_string()),
            None => (eml.to_string(), String::new()),
        },
    }
}

/// 读一行（BUG-20261205-024：与 SMTP 同源的有界原语——2048 限长先限长后
/// 缓冲；None = 流结束/IO 错误/超限/非 UTF-8）。
async fn read_line<S>(
    reader: &mut BufReader<tokio::io::ReadHalf<S>>,
    idle: Option<Duration>,
) -> Option<String>
where
    S: tokio::io::AsyncRead + Unpin,
{
    match read_line_bounded(reader, 2048, idle).await {
        LineRead::Line(s) => Some(s),
        _ => None,
    }
}
