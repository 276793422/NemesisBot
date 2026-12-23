//! MailClient——出站发信（SMTP 四种连接模式 + AUTH LOGIN）。
//!
//! 协议编码单一真相源：消息组装/载荷点填充走 `nemesis_mail_protocol`
//! （build_smtp_message / prepare_smtp_payload——与 email 通道同源）；TLS
//! 配置走同源 `tls_client_config`（显式 `ca_cert_path` 优先，fail-closed
//! ——缺省回落 webpki 公共根，公共根也装不上 = 发信诚实报错）。
//!
//! 连接模式（`tls_mode`，2026-12-16 互通计划 D1 拍板）：
//! - `auto`（缺省）：按端口推断——465 → implicit，其余 → opportunistic
//!   STARTTLS（对端无广告 = 明文继续 + WARN）。
//! - `implicit`：连接即 TLS 握手（QQ/163 465 形态，历史行为）。
//! - `starttls`：明文连接 → EHLO 看广告 → STARTTLS → 220 → 握手 →
//!   **重新 EHLO**（RFC 3207 握手后会话状态全清，客户端义务重协商）；
//!   对端无广告 = 诚实报错拒发（显式指定不吃 opportunistic fallback）。
//! - `plain`：全程明文（WARN 注记信件不加密）。
//!
//! 发信方式（`send_mode`，BUG-20261217-008 做实）：`direct` = 直投对方 MX
//! （无凭据语义——恒跳过 AUTH、from 必填）；`relay` = 三方中继（凭据必填）；
//! 缺席/auto = 旧行为（username 必填 + password 非空才 AUTH，存量零漂移）。
//!
//! 继承能力边界：AUTH LOGIN（base64）；单收件人（`to` 一个地址——群发由
//! 调用方多次调用）。会话 helper 泛型化（`AsyncRead + AsyncWrite`）：
//! STARTTLS 前半段跑明文 TCP、握手后半段跑 TLS，两种流形态共用同一实现。
//!
//! 发送完成后宿主侧经 `notify_mail_sent` 收结果回执（lib.rs 出口统一桥）。

use nemesis_mail_protocol::{
    build_smtp_message, dkim::dkim_sign, extract_message_id, prepare_smtp_payload,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls;

// BUG-20261205-031：出站全程零超时会让挂死服务器拖死 spawn_blocking 线程
// 与 agent turn——connect / TLS 握手 / 单次 IO 三个咽喉点各自上帽。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const IO_TIMEOUT: Duration = Duration::from_secs(60);

/// 单次响应续行条数帽（BUG-20261221-060，续行帽家族）：行级帽
/// （read_line_bounded 8KB/行，BUG-20261205-024 横向）只封单行，续行条数
/// 无界 = 恶意/失灵服务器无限 `250-x` 续行灌 lines 内存 + 逐行超时重置
/// 挂死会话。EHLO 合法应答 ≤40 行量级，128 裕量充分（响应级总量上限
/// = 128×8KB = 1MB）。
const MAX_RESPONSE_LINES: usize = 128;

/// client 段配置（resolved 形态；`password_ref` 由宿主解析后以 `password`
/// 注入——插件不见 vault）。
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default)]
pub struct ClientSettings {
    /// 本面开关（mail_send 拒绝未启用面）。
    pub enabled: bool,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub username: String,
    pub password: String,
    pub ca_cert_path: String,
    /// 缺省发件人（空 = 用 username）。
    pub from: String,
    /// 连接模式：`auto`（缺省，按端口推断）/ `implicit` / `starttls` /
    /// `plain`。非法值 WARN + 落 auto（不静默纠偏不拒载，对齐仓内
    /// `extract_stream_mode` 惯例）。
    pub tls_mode: String,
    /// 发信方式（2026-12-17 BUG-20261217-008 做实——此前前端写该键、后端
    /// 无消费，AUTH 判据是 password 非空）：`direct` = 本机直连对方 MX，
    /// 无凭据语义（跳过 AUTH 即使 password 残留、放开 username 校验、
    /// from 必填）；`relay` = 三方中继提交，凭据必填（缺 = 诚实报错）；
    /// 空/`auto`/未知 = 旧行为（username 必填 + password 非空才 AUTH）——
    /// 存量配置（无此键的 relay 用户）零漂移。
    pub send_mode: String,
    /// EHLO 名（公网直投必配——对端拿它与 PTR/域名对质；空 = 回落
    /// `mailbot`（存量配置零漂移，私网互通形态不变）。
    pub ehlo_name: String,
    /// DKIM 签名段（公网直投自证身份；enabled 才签，签名失败=拒发不
    /// 静默降级——无签直投进垃圾箱，假成功害人）。
    pub dkim: DkimSettings,
}

/// DKIM 段配置（`key_path` = 私钥 PEM 文件路径，每次发送现读——换钥热生效）。
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(default)]
pub struct DkimSettings {
    pub enabled: bool,
    /// 签名域（与 DNS 发布的 DKIM 公钥记录域一致）。
    pub domain: String,
    /// 选择子（与 `<selector>._domainkey.<domain>` 记录一致）。
    pub selector: String,
    /// 私钥 PEM 文件路径（PKCS#8 / PKCS#1 两种形态都识别）。
    pub key_path: String,
}

impl Default for ClientSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            smtp_host: String::new(),
            smtp_port: 465,
            username: String::new(),
            password: String::new(),
            ca_cert_path: String::new(),
            from: String::new(),
            tls_mode: String::new(),
            send_mode: String::new(),
            ehlo_name: String::new(),
            dkim: DkimSettings::default(),
        }
    }
}

/// EHLO 名解析（纯函数）：空/全空白回落 `mailbot`（存量行为逐字节不变）。
pub(crate) fn ehlo_name(st: &ClientSettings) -> &str {
    let trimmed = st.ehlo_name.trim();
    if trimmed.is_empty() {
        "mailbot"
    } else {
        trimmed
    }
}

/// 发信方式解析后的形态（BUG-20261217-008）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolvedSendMode {
    /// 键缺席/空/auto/未知——旧行为（username 必填 + password 非空才 AUTH）。
    Auto,
    /// 直投（对方 MX）：无凭据语义，from 必填。
    Direct,
    /// 三方中继：凭据必填。
    Relay,
}

/// 发信方式解析单一真相源（纯函数）：空/`auto` → Auto（存量兼容）；未知值
/// WARN 落 Auto（对齐 tls_mode 惯例，不静默纠偏不拒载）。
pub(crate) fn resolve_send_mode(st: &ClientSettings) -> ResolvedSendMode {
    resolve_send_mode_raw(&st.send_mode)
}

fn resolve_send_mode_raw(raw: &str) -> ResolvedSendMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => ResolvedSendMode::Auto,
        "direct" => ResolvedSendMode::Direct,
        "relay" => ResolvedSendMode::Relay,
        other => {
            crate::log(
                crate::MAIL_LOG_WARN,
                "client",
                &format!(
                    "send_mode 非法值（{other:?}），落 auto（合法：direct|relay；缺省 auto=旧行为）"
                ),
            );
            ResolvedSendMode::Auto
        }
    }
}

/// 解析后的连接模式（`auto` 已按端口展开；显式非法值已 WARN 落 auto）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResolvedMode {
    /// 连接即 TLS 握手（465 形态）。
    Implicit,
    /// 明文连接 → EHLO → STARTTLS 升级；`fallback_plain` = 对端无广告时
    /// 明文继续（opportunistic）。显式 starttls 指定时 false（拒发）。
    StartTls { fallback_plain: bool },
    /// 全程明文。
    Plain,
}

/// 模式解析单一真相源（纯函数，B3 直接测）。
pub(crate) fn resolve_tls_mode(st: &ClientSettings) -> ResolvedMode {
    resolve_tls_mode_raw(&st.tls_mode, st.smtp_port)
}

fn resolve_tls_mode_raw(raw: &str, port: u16) -> ResolvedMode {
    let auto = || {
        if port == 465 {
            ResolvedMode::Implicit
        } else {
            ResolvedMode::StartTls {
                fallback_plain: true,
            }
        }
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => auto(),
        "implicit" => ResolvedMode::Implicit,
        "starttls" => ResolvedMode::StartTls {
            fallback_plain: false,
        },
        "plain" => ResolvedMode::Plain,
        other => {
            crate::log(
                crate::MAIL_LOG_WARN,
                "client",
                &format!(
                    "tls_mode 非法值（{other:?}），落 auto（合法：auto|implicit|starttls|plain）"
                ),
            );
            auto()
        }
    }
}

/// EHLO 能力行是否广告某能力（`250-STARTTLS` / `250 STARTTLS` 同判；带参数
/// 能力如 `250-SIZE 10485760` 取首词比对）。
pub(crate) fn ehlo_advertises(lines: &[String], keyword: &str) -> bool {
    lines.iter().any(|l| {
        l.get(4..)
            .map(|rest| {
                rest.split_ascii_whitespace()
                    .next()
                    .map(|kw| kw.eq_ignore_ascii_case(keyword))
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    })
}

/// 发信。返回载荷 Message-ID（build_smtp_message 生成写入头——从构造产物
/// 提取，保证回执 id 与实际发出的载荷一致；服务器 250 应答不含 id）。
pub async fn send(
    st: &ClientSettings,
    to: &str,
    subject: &str,
    body: &str,
) -> Result<String, String> {
    if !st.smtp_host.contains('.') && !st.smtp_host.contains(':') {
        // host 形态粗检（DNS 名或 IP：字面量）。
        if st.smtp_host.is_empty() {
            return Err("client.smtp_host 未配置".to_string());
        }
    }
    let send_mode = resolve_send_mode(st);
    let from = if st.from.is_empty() {
        st.username.clone()
    } else {
        st.from.clone()
    };
    // 凭据/身份校验 + 是否走 AUTH 按发信方式裁决（BUG-20261217-008——此前
    // username 恒必填、AUTH 恒看 password 非空，前端 direct/relay 语义在
    // 后端无对应：直投态残留密码会对 MX 发 AUTH、relay 态缺凭据静默明文）。
    let do_auth = match send_mode {
        ResolvedSendMode::Direct => {
            // 直投对方 MX：无登录账号概念。from 不可回落 username（直投态
            // username 不填）——必须显式配置本域地址。
            if from.is_empty() {
                return Err(
                    "直投发信需配置 client.from（本域地址，如 bot@your.domain）——直投无登录账号可回落"
                        .to_string(),
                );
            }
            false
        }
        ResolvedSendMode::Relay => {
            if st.username.is_empty() || st.password.is_empty() {
                return Err(
                    "三方发信需登录账号与授权码（client.username / client.password 必填）"
                        .to_string(),
                );
            }
            true
        }
        ResolvedSendMode::Auto => {
            if st.username.is_empty() {
                return Err("client.username 未配置".to_string());
            }
            !st.password.is_empty()
        }
    };

    // 信封地址形态闸（复用 store::validate_address 单一真相源——拒空白/
    // 尖括号/控制字符/路径字符，≤254）：`to`/`from` 原样插值进
    // `MAIL FROM:<{from}>` / `RCPT TO:<{to}>` 信封命令，含 CR/LF 的形态可
    // 注入会话命令序列（injection 家族）。畸形形态诚实报错、不发起连接、
    // 不发出畸形信封。
    crate::store::validate_address(to).map_err(|e| format!("收件地址非法（{to:?}）：{e}"))?;
    crate::store::validate_address(&from).map_err(|e| format!("发件地址非法（{from:?}）：{e}"))?;

    let mode = resolve_tls_mode(st);
    if mode == ResolvedMode::Plain {
        crate::log(
            crate::MAIL_LOG_WARN,
            "client",
            &format!("明文投递（tls_mode=plain，信件不加密）→ {to}"),
        );
    }

    // 消息构造 + DKIM 签名（连接之前做——钥文件缺失/签名失败不发起半截
    // SMTP 会话；签名失败 = 拒发，不静默降级为无签直投）。
    let mut message = build_smtp_message(&from, to, subject, body);
    if st.dkim.enabled {
        message = sign_message(st, &message)?;
    }

    let tcp = tokio::time::timeout(
        CONNECT_TIMEOUT,
        TcpStream::connect((st.smtp_host.as_str(), st.smtp_port)),
    )
    .await
    .map_err(|_| {
        format!(
            "连接 {0}:{1} 超时（{CONNECT_TIMEOUT:?}）",
            st.smtp_host, st.smtp_port
        )
    })?
    .map_err(|e| format!("连接 {0}:{1} 失败：{e}", st.smtp_host, st.smtp_port))?;

    match mode {
        ResolvedMode::Implicit => {
            let tls = tls_upgrade(tcp, st).await?;
            session_on(tls, st, &from, to, &message, do_auth).await
        }
        ResolvedMode::Plain => session_on(tcp, st, &from, to, &message, do_auth).await,
        ResolvedMode::StartTls { fallback_plain } => {
            // 前半段明文：greeting + EHLO（拿能力行，判定广告）。
            let (reader, mut writer) = tokio::io::split(tcp);
            let mut pre = BufReader::new(reader);
            read_response(&mut pre, 220).await?;
            let caps = ehlo(&mut pre, &mut writer, ehlo_name(st)).await?;
            if !ehlo_advertises(&caps, "STARTTLS") {
                if !fallback_plain {
                    // 显式 starttls 指定：诚实报错拒发（不吃 opportunistic
                    // fallback——用户点名加密，对端不支持就该失败）。
                    return Err(format!(
                        "对端 {}:{} 未广告 STARTTLS（tls_mode=starttls 显式指定，拒绝明文投递）",
                        st.smtp_host, st.smtp_port
                    ));
                }
                crate::log(
                    crate::MAIL_LOG_WARN,
                    "client",
                    &format!("对端无 STARTTLS 广告，明文投递（opportunistic，信件不加密）→ {to}"),
                );
                // 会话状态保持（greeting/EHLO 已完成），AUTH 起继续明文。
                return session_tail(pre, writer, st, &from, to, &message, do_auth).await;
            }
            // STARTTLS → 220 → 还原裸 TCP → 握手。
            write_line(&mut writer, "STARTTLS").await?;
            read_response(&mut pre, 220).await?;
            let tcp = pre.into_inner().unsplit(writer);
            let tls = tls_upgrade(tcp, st).await?;
            let (reader, mut writer) = tokio::io::split(tls);
            let mut reader = BufReader::new(reader);
            // RFC 3207 §7.3：握手后服务端会话状态全清 → 客户端义务重新
            // EHLO（缓存命中密保不住——连接身份变了）。
            ehlo(&mut reader, &mut writer, ehlo_name(st)).await?;
            session_tail(reader, writer, st, &from, to, &message, do_auth).await
        }
    }
}

/// DKIM 签名（发送前调用）：三项配置完整性 loud 校验 + 私钥现读（换钥热
/// 生效 + 文件缺失诚实报错）→ 协议 crate 签名单一真相源。
fn sign_message(st: &ClientSettings, message: &str) -> Result<String, String> {
    let d = st.dkim.domain.trim();
    let s = st.dkim.selector.trim();
    let k = st.dkim.key_path.trim();
    if d.is_empty() || s.is_empty() || k.is_empty() {
        return Err(
            "dkim.enabled=true 但 domain / selector / key_path 有缺——三项都必填".to_string(),
        );
    }
    let pem =
        std::fs::read_to_string(k).map_err(|e| format!("dkim.key_path 读取失败（{k}）：{e}"))?;
    let signed = dkim_sign(message, d, s, &pem).map_err(|e| format!("DKIM 签名失败：{e}"))?;
    crate::log(
        crate::MAIL_LOG_INFO,
        "client",
        &format!("DKIM 已签名 d={d} s={s}"),
    );
    Ok(signed)
}

/// 已建立传输（implicit TLS 或明文）上的完整会话：greeting → EHLO → 会话尾。
async fn session_on<S>(
    stream: S,
    st: &ClientSettings,
    from: &str,
    to: &str,
    message: &str,
    do_auth: bool,
) -> Result<String, String>
where
    S: AsyncRead + AsyncWrite,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    // 1. greeting（220）
    read_response(&mut reader, 220).await?;
    // 2. EHLO（多行 250-... 直至 250 空格）
    ehlo(&mut reader, &mut writer, ehlo_name(st)).await?;
    session_tail(reader, writer, st, from, to, message, do_auth).await
}

/// 会话尾：AUTH（`do_auth` 裁决——send_mode 三态，见 send()）→ MAIL FROM /
/// RCPT TO / DATA → 载荷 → QUIT。
async fn session_tail<R, W>(
    mut reader: BufReader<R>,
    mut writer: W,
    st: &ClientSettings,
    from: &str,
    to: &str,
    message: &str,
    do_auth: bool,
) -> Result<String, String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    // 3. AUTH LOGIN（do_auth = send_mode 裁决结果：Auto=password 非空旧行为、
    // Direct=恒跳过（直投无凭据语义，残留密码不对 MX 发 AUTH）、Relay=凭据
    // 已在 send() 校验非空）。
    if do_auth {
        auth_login(&mut reader, &mut writer, &st.username, &st.password).await?;
    }
    // 4. MAIL FROM / RCPT TO / DATA
    expect(
        &mut reader,
        &mut writer,
        &format!("MAIL FROM:<{from}>"),
        250,
    )
    .await?;
    expect(&mut reader, &mut writer, &format!("RCPT TO:<{to}>"), 250).await?;
    expect(&mut reader, &mut writer, "DATA", 354).await?;
    // 5. 载荷（DKIM 已签 + 编码单一真相源点填充）+ 终止符
    let payload = prepare_smtp_payload(message);
    write_io(&mut writer, payload.as_bytes()).await?;
    write_io(&mut writer, b"\r\n.\r\n").await?;
    read_response(&mut reader, 250).await?;
    // 6. QUIT（221；失败不影响已发出的事实）
    let _ = expect(&mut reader, &mut writer, "QUIT", 221).await;

    Ok(extract_message_id(message))
}

/// TLS 握手（implicit 全程 / STARTTLS 升级共用；超时上帽同源）。
async fn tls_upgrade(
    tcp: TcpStream,
    st: &ClientSettings,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
    let config = build_tls_config(&st.ca_cert_path)?;
    let connector = TlsConnector::from(Arc::new(config));
    let server_name = rustls::pki_types::ServerName::try_from(st.smtp_host.clone())
        .map_err(|e| format!("TLS server name 非法（{}）：{e}", st.smtp_host))?;
    tokio::time::timeout(TLS_HANDSHAKE_TIMEOUT, connector.connect(server_name, tcp))
        .await
        .map_err(|_| {
            format!(
                "TLS 握手超时（{}:{}，{TLS_HANDSHAKE_TIMEOUT:?}）",
                st.smtp_host, st.smtp_port
            )
        })?
        .map_err(|e| format!("TLS 握手失败（{}:{}）：{e}", st.smtp_host, st.smtp_port))
}

fn build_tls_config(ca_cert_path: &str) -> Result<rustls::ClientConfig, String> {
    if ca_cert_path.is_empty() {
        // 缺省：webpki 公共根（fail-closed 的便利缺省；公共根装配不可能失败
        // ——内嵌常量）。
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let provider = rustls::crypto::ring::default_provider();
        return Ok(rustls::ClientConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS 协议版本装配失败：{e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth());
    }
    let pem = std::fs::read(ca_cert_path)
        .map_err(|e| format!("ca_cert_path 读取失败（{ca_cert_path}）：{e}"))?;
    nemesis_mail_protocol::tls_client_config(&pem)
}

/// 读一行服务器响应（有界读 + 单次读超时帽——挂死服务器不拖死调用线程，
/// 无换行洪泛不驻留无限内存；与两个 server 同源 read_line_bounded 原语，
/// BUG-20261205-024 横向同族）。泛型化：STARTTLS 前半段明文、后半段 TLS
/// 共用同一实现。
async fn read_line<R: AsyncRead + Unpin>(reader: &mut BufReader<R>) -> Result<String, String> {
    match crate::smtp_server::read_line_bounded(reader, 8192, Some(IO_TIMEOUT)).await {
        crate::smtp_server::LineRead::Line(s) => Ok(s),
        crate::smtp_server::LineRead::OverLong => Err("响应行超限".to_string()),
        crate::smtp_server::LineRead::BadEncoding => Err("响应非 UTF-8".to_string()),
        crate::smtp_server::LineRead::Dead => Err("连接已关闭".to_string()),
    }
}

/// 带超时的单次写（与 read_line 同帽——对端不读时 write_all 悬挂面收口）。
async fn write_io<W: AsyncWrite + Unpin>(writer: &mut W, buf: &[u8]) -> Result<(), String> {
    tokio::time::timeout(IO_TIMEOUT, writer.write_all(buf))
        .await
        .map_err(|_| format!("发送超时（{IO_TIMEOUT:?}）"))?
        .map_err(|e| format!("发送失败：{e}"))
}

async fn write_line<W: AsyncWrite + Unpin>(writer: &mut W, line: &str) -> Result<(), String> {
    write_io(writer, format!("{line}\r\n").as_bytes()).await
}

/// 读多行响应（`250-xxx` 续行直至 `250 xxx`），校验末行码，返回全部行。
async fn read_response_all<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    expect: u16,
) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    loop {
        // BUG-20261221-060：续行条数帽（帽语义 = 总行数含终行 ≤128）——
        // 恶意/失灵服务器无限续行曾可灌 lines 内存 + 逐行超时重置挂死会话。
        if lines.len() >= MAX_RESPONSE_LINES {
            return Err(format!(
                "响应续行超限（>{} 行，疑似恶意/失灵服务器）",
                MAX_RESPONSE_LINES
            ));
        }
        let line = read_line(reader).await?;
        let trimmed = line.trim_end();
        if trimmed.len() < 3 {
            return Err(format!("响应畸形：{trimmed:?}"));
        }
        let code: u16 = trimmed
            .get(0..3)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("响应码非数字：{trimmed:?}"))?;
        let cont = trimmed.as_bytes().get(3) == Some(&b'-');
        let line_owned = trimmed.to_string();
        if !cont {
            if code != expect {
                return Err(format!("响应码 {code}（期望 {expect}）：{line_owned}"));
            }
            lines.push(line_owned);
            return Ok(lines);
        }
        lines.push(line_owned);
    }
}

/// 读多行响应、只回末行（MAIL/RCPT/DATA/QUIT 等单行语义场景）。
async fn read_response<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    expect: u16,
) -> Result<String, String> {
    read_response_all(reader, expect)
        .await
        .map(|mut lines| lines.pop().unwrap_or_default())
}

/// EHLO（多行应答全量返回——能力行供 STARTTLS 广告检测）。名字可配
/// （`ehlo_name`，公网直投与 PTR 对质；缺省 `mailbot`）。
async fn ehlo<R, W>(
    reader: &mut BufReader<R>,
    writer: &mut W,
    name: &str,
) -> Result<Vec<String>, String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    write_line(writer, &format!("EHLO {name}")).await?;
    read_response_all(reader, 250).await
}

async fn auth_login<R, W>(
    reader: &mut BufReader<R>,
    writer: &mut W,
    username: &str,
    password: &str,
) -> Result<(), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    use base64::Engine;
    write_line(writer, "AUTH LOGIN").await?;
    read_response(reader, 334).await?;
    let user_b64 = base64::engine::general_purpose::STANDARD.encode(username.as_bytes());
    write_line(writer, &user_b64).await?;
    read_response(reader, 334).await?;
    let pass_b64 = base64::engine::general_purpose::STANDARD.encode(password.as_bytes());
    write_line(writer, &pass_b64).await?;
    read_response(reader, 235).await?;
    Ok(())
}

async fn expect<R, W>(
    reader: &mut BufReader<R>,
    writer: &mut W,
    cmd: &str,
    code: u16,
) -> Result<String, String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    write_line(writer, cmd).await?;
    read_response(reader, code).await
}
