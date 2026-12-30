//! Email channel (IMAP polling + SMTP sending).
//!
//! Uses IMAP for polling inbound emails and SMTP for sending outbound emails.
//! Implements raw TCP connections with optional implicit TLS. The IMAP
//! implementation uses a simple line-based protocol for SEARCH, FETCH, and
//! STORE commands. SMTP uses a simple connection with MAIL FROM / RCPT TO /
//! DATA flow.
//!
//! TLS 语义（2026-11-11 接线补全）：`imap_tls`/`smtp_tls` = **implicit TLS**
//! ——连接建立后立即 rustls 握手（IMAP 993 / SMTP 465 端口语义）。587
//! 的 STARTTLS（明文问候后升级）v1 不支持：587 用户须设 tls=false（明文
//! 自担）或改用 465。TLS 信任根 = 显式 `ca_cert_path`（mqtt 同原则：
//! 本仓 TLS 一律不装公共根库，构造期 fail-closed 校验非空）。

#![allow(dead_code)] // channel API client — full schema mirrored from Go, parts unused
use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tracing::{debug, info, warn};

use nemesis_types::channel::{InboundMessage, OutboundMessage};
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel};

use nemesis_utils::line_cap::read_line_capped;

// （审计修复）：SMTP/IMAP IO 超时。此前 connect/read/write 全部
// 无超时——黑洞服务器（不回 SYN 或收包不应答）会让调用永久挂起；而
// dispatch_loop 是单循环串行 await，一条挂死 = 全通道出站永久停摆。
// 超时后 io::Error(TimedOut) 沿既有 map_err 通道变成诚实错误返回。
const CONNECT_TIMEOUT_SECS: u64 = 15;
const IO_TIMEOUT_SECS: u64 = 30;

/// SMTP 单行字节帽（BUG-20261108-028）：裸 read_line 把整行无界积累进
/// 内存才返回——被替换/恶意的邮件服务器一行无限输出打爆宿主内存。
/// RFC 5321 状态行 ≤512 字节，64KB 远超任何合法行。
const MAX_SMTP_LINE_BYTES: usize = 64 * 1024;

/// IMAP 单行字节帽（BUG-20261108-028）：本实现的 FETCH literal 正文按行
/// 流经 read_line（send_command_multi 按行收集到 tagged 完成行为止），
/// 合法邮件正文行可达数十 KB（未折行的 base64/HTML），8MB 远超之。
/// 超帽截断续收（游标对齐下一行行首，连接保活）——病理邮件正文降级为
/// 截断版 + warn，对端失控输出不再无界入内存。
const MAX_IMAP_LINE_BYTES: usize = 8 * 1024 * 1024;

/// IMAP literal 单块字节帽（BUG-20261113-126）：literal 按字节数精确消费
/// （协议对齐前提），超大 literal（>64MB）诚实报错断连走下轮重连——
/// 聊天中继场景无合法用例，拒绝优于无界入内存。
const MAX_IMAP_LITERAL_BYTES: usize = 64 * 1024 * 1024;

/// IMAP 单次响应协议行条数帽（BUG-20261221-060，续行帽家族）：行级帽只封
/// 单行/单字面量，协议行条数无界 = 恶意/失灵服务器逐行慢滴可无限拉长会话
/// （send_command_multi 还逐行累积 responses = 内存无界）。本通道命令均为
/// 单消息粒度（SELECT/STORE/单 UID FETCH），合法协议行十行量级，1000 裕量
/// 充分；字面量内容行不计入本帽（字节面另有聚合帽）。
const MAX_IMAP_RESPONSE_LINES: usize = 1_000;

/// IMAP 单次响应跨字面量聚合字节帽（BUG-20261221-060 同缺陷另一面）：逐
/// literal 64MB 帽不封条数——每条协议行声明一个新 literal 即可绕行帽无界
/// 灌内存。单消息取信合法上界 = 单 literal 64MB + 头块，128MB 裕量充分。
const MAX_IMAP_RESPONSE_LITERAL_BYTES: usize = 128 * 1024 * 1024;

/// SMTP 单次响应续行条数帽（BUG-20261221-060 同族，plugin-mail client
/// 同款 128）：EHLO 合法应答 ≤40 行量级；续行洪泛曾可挂死 smtp_command。
const MAX_SMTP_RESPONSE_LINES: usize = 128;

/// 包一层超时：超时映射 `io::ErrorKind::TimedOut`，调用方既有 `.map_err`
/// 照常拿到带上下文的错误（错误面文案 = `{what} timed out after Ns`）。
async fn io_timeout<T>(
    what: &str,
    dur: std::time::Duration,
    fut: impl std::future::Future<Output = std::io::Result<T>>,
) -> std::io::Result<T> {
    match tokio::time::timeout(dur, fut).await {
        Ok(r) => r,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("{what} timed out after {}s", dur.as_secs()),
        )),
    }
}

/// 带帽读一行 SMTP 协议行（BUG-20261108-028）。超帽 = 对端异常输出，
/// 协议行失效 → Err（SMTP 状态行 ≤512 字节，帽内全部合法行）；
/// EOF → Ok("")（对齐裸 read_line Ok(0) 的既有空串语义——调用方状态行
/// 检查本就把空串当失败处理）。
async fn smtp_read_line<R>(reader: &mut R) -> std::io::Result<String>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    match read_line_capped(reader, MAX_SMTP_LINE_BYTES).await? {
        None => Ok(String::new()),
        Some((raw, truncated)) => {
            if truncated {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "SMTP response line exceeds cap",
                ));
            }
            Ok(String::from_utf8_lossy(&raw).into_owned())
        }
    }
}

/// Reads the SMTP greeting (RFC 5321 §4.2: "220-" continuation + "220 " final),
/// returning the final line. Per-line IO_TIMEOUT budget (same as the original
/// inline form). BUG-20261230-014：续行条数帽——行级帽只封单行，本循环逐行
/// 重置 30s 超时，恶意服务器无限 `220-x` 慢滴曾可永久挂死本函数（
/// dispatch_loop 串行 await，一条挂死 = 全通道出站停摆）；与 smtp_command
/// 续行帽（BUG-20261221-060）同族同帽，横扫漏网位点收口。
async fn smtp_read_greeting<R>(reader: &mut R) -> std::io::Result<String>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut buf = io_timeout(
        "SMTP read greeting",
        std::time::Duration::from_secs(IO_TIMEOUT_SECS),
        smtp_read_line(reader),
    )
    .await?;
    let mut continuations = 0usize;
    while buf.len() >= 4 && buf.as_bytes()[3] == b'-' {
        continuations += 1;
        if continuations > MAX_SMTP_RESPONSE_LINES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("SMTP greeting exceeds {MAX_SMTP_RESPONSE_LINES} continuation lines"),
            ));
        }
        buf = io_timeout(
            "SMTP read greeting continuation",
            std::time::Duration::from_secs(IO_TIMEOUT_SECS),
            smtp_read_line(reader),
        )
        .await?;
    }
    Ok(buf)
}

/// Email channel configuration.
/// SEC-002（BUG-20261111-068）：IMAP/SMTP 认证材料（username/password 对）
/// 全脱敏——与 config 侧 MqttConfig 同原则。
#[derive(Clone)]
pub struct EmailConfig {
    /// IMAP host.
    pub imap_host: String,
    /// IMAP port (default: 993).
    pub imap_port: u16,
    /// IMAP username.
    pub imap_username: String,
    /// IMAP password.
    pub imap_password: String,
    /// Whether to use implicit TLS for IMAP（993 端口语义；默认 false 显式
    /// opt-in，mqtt use_tls 同语义；true 时 ca_cert_path 必填）。
    pub imap_tls: bool,
    /// SMTP host.
    pub smtp_host: String,
    /// SMTP port (default: 465，implicit TLS)。
    pub smtp_port: u16,
    /// SMTP username (defaults to imap_username).
    pub smtp_username: Option<String>,
    /// SMTP password (defaults to imap_password).
    pub smtp_password: Option<String>,
    /// Whether to use implicit TLS for SMTP（465 端口语义；默认 false 显式
    /// opt-in；true 时 ca_cert_path 必填；587 的 STARTTLS v1 不支持——587
    /// 用户须设 false 或改用 465）。
    pub smtp_tls: bool,
    /// CA 证书 PEM 路径（imap_tls/smtp_tls 任一为 true 必填；显式信任根，
    /// mqtt 同原则——本仓 TLS 不装公共根库）。
    pub ca_cert_path: String,
    /// IMAP mailbox folder (default: "INBOX").
    pub folder: String,
    /// Poll interval in seconds (default: 30).
    pub poll_interval: u64,
    /// Allowed sender IDs.
    pub allow_from: Vec<String>,
}

crate::debug_redact::impl_redacted_debug!(EmailConfig {
    plain { imap_host, imap_port, imap_tls, smtp_host, smtp_port, smtp_tls, ca_cert_path, folder, poll_interval, allow_from }
    secret { imap_username, imap_password }
    opt_secret { smtp_username, smtp_password }
});

impl Default for EmailConfig {
    fn default() -> Self {
        Self {
            imap_host: String::new(),
            imap_port: 993,
            imap_username: String::new(),
            imap_password: String::new(),
            // TLS 默认关（mqtt use_tls 同语义：显式 opt-in + CA 必填——
            // 默认开会让所有不配 CA 的既有构造炸构造器）。推荐生产组合 =
            // tls=true + 端口 993/465 + ca_cert_path。
            imap_tls: false,
            smtp_host: String::new(),
            // 465 = implicit TLS 提交端口（本实现 smtp_tls=true 即 implicit
            // TLS；587 需 STARTTLS 升级流，v1 不支持——生产推荐端口与 TLS
            // 开关同语义）。
            smtp_port: 465,
            smtp_username: None,
            smtp_password: None,
            smtp_tls: false,
            ca_cert_path: String::new(),
            folder: "INBOX".to_string(),
            poll_interval: 30,
            allow_from: Vec::new(),
        }
    }
}

/// Stores metadata about an inbound email for reply routing.
#[derive(Debug, Clone)]
struct EmailMessageInfo {
    sender_email: String,
    subject: String,
    /// 插入序号（BUG-20261211-016）：超帽按序号升序淘汰最旧（DashMap 迭代序
    /// 跨进程不稳定，裸 iter().take(n) 淘汰哪一半不确定）。
    seq: u64,
}

/// Email channel using IMAP polling and SMTP sending.
pub struct EmailChannel {
    /// Arc 共享进轮询任务（allow-list 检查在 spawn 侧执行）。
    base: Arc<BaseChannel>,
    config: EmailConfig,
    running: Arc<parking_lot::RwLock<bool>>,
    /// 已收 Message-ID 去重表。value 存插入序号：超帽按序号升序淘汰最旧
    /// （BUG-20261211-016，HashMap 迭代序随机）。
    seen_uids: Arc<parking_lot::RwLock<HashMap<String, u64>>>,
    seen_seq: Arc<AtomicU64>,
    /// Maps chat_id -> EmailMessageInfo for reply routing.
    ///
    /// 必须 `Arc<DashMap>`——裸 `DashMap::clone()` 是逐
    /// shard 深拷贝，start() 交给 IMAP 轮询任务的副本与 send() 读的原表
    /// 分叉，回复线索写入恒不可见（Re: 主题静默落默认值）。
    sender_map: Arc<dashmap::DashMap<String, EmailMessageInfo>>,
    sender_seq: Arc<AtomicU64>,
    /// Message bus sender for publishing inbound emails。
    ///
    /// 与 external/qq/matrix 通道同构：收件必须发布到总线进 agent loop。
    /// 此前本通道构造器没有 bus 参数，轮询循环收到邮件只标已读即丢弃。
    bus_sender: tokio::sync::broadcast::Sender<InboundMessage>,
    /// Cancellation sender for stopping the polling loop.
    cancel_tx: parking_lot::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl EmailChannel {
    /// Creates a new `EmailChannel`.
    ///
    /// `bus_sender` is used to publish inbound emails read from IMAP
    /// (parity with external/qq/matrix channels' `(cfg, messageBus)` shape).
    pub fn new(
        mut config: EmailConfig,
        bus_sender: tokio::sync::broadcast::Sender<InboundMessage>,
    ) -> Result<Self> {
        // BUG-20261206-072：`~` 前缀证书路径构造期展开（154 单一真相源）。
        config.ca_cert_path = nemesis_config::expand_tilde(&config.ca_cert_path)
            .to_string_lossy()
            .to_string();
        if config.imap_host.is_empty() || config.smtp_host.is_empty() {
            return Err(NemesisError::Channel(
                "email imap_host and smtp_host are required".to_string(),
            ));
        }
        if config.imap_username.is_empty() || config.imap_password.is_empty() {
            return Err(NemesisError::Channel(
                "email imap_username and imap_password are required".to_string(),
            ));
        }
        // TLS 显式信任根 fail-closed（mqtt 同原则）：声明了 TLS 却无 CA =
        // 构造期响亮拒绝，不允许「以为是加密实际明文」的静默降级。
        if (config.imap_tls || config.smtp_tls) && config.ca_cert_path.trim().is_empty() {
            return Err(NemesisError::Channel(
                "email imap_tls/smtp_tls=true 时 ca_cert_path 必填（TLS 需显式信任根）".to_string(),
            ));
        }

        Ok(Self {
            base: Arc::new(BaseChannel::with_allow_list(
                "email",
                // allow_from 条目侧同步归一小写（BUG-20261115-015）：身份键
                // 已归一（identity_chat_id），BaseChannel 固有 is_allowed 是
                // 精确 == 比较，原大小写条目会错杀归一化后的合法身份。
                config.allow_from.iter().map(|s| s.to_lowercase()).collect(),
            )),
            config,
            running: Arc::new(parking_lot::RwLock::new(false)),
            seen_uids: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            seen_seq: Arc::new(AtomicU64::new(0)),
            sender_map: Arc::new(dashmap::DashMap::new()),
            sender_seq: Arc::new(AtomicU64::new(0)),
            bus_sender,
            cancel_tx: parking_lot::Mutex::new(None),
        })
    }

    /// Returns the SMTP username (falls back to IMAP username).
    pub fn smtp_username(&self) -> &str {
        self.config
            .smtp_username
            .as_deref()
            .unwrap_or(&self.config.imap_username)
    }

    /// Returns the SMTP password (falls back to IMAP password).
    pub fn smtp_password(&self) -> &str {
        self.config
            .smtp_password
            .as_deref()
            .unwrap_or(&self.config.imap_password)
    }

    /// Extracts an email address from a From header.
    /// Examples: "John Doe <john@example.com>" -> "john@example.com"
    ///           "john@example.com" -> "john@example.com"
    ///
    /// 实现已下沉协议层（`nemesis-mail-protocol` 单一真相源，B1 搬移）——
    /// 本关联函数是薄委托（插件 DLL 消费同一实现）。
    pub fn extract_email_address(from: &str) -> &str {
        nemesis_mail_protocol::extract_email_address(from)
    }

    /// Parses IMAP SEARCH results into UIDs（`UID SEARCH` 与 `SEARCH` 的
    /// untagged 响应同形态 `* SEARCH n...`，解析器同源复用）。
    pub fn parse_search_results(responses: &[String]) -> Vec<String> {
        let mut seq_nums = Vec::new();
        for resp in responses {
            if let Some(rest) = resp.strip_prefix("* SEARCH ") {
                for part in rest.split_whitespace() {
                    let p = part.trim();
                    // 纯数字闸（R737 协议注入面）：uid 原样拼进
                    // `UID STORE {uid} +FLAGS` / `UID FETCH {uid}` 命令流，
                    // IMAP 服务器返回畸形 token 即可注入任意后续命令。
                    // 合法 SEARCH 响应的 token 恒为数字，非数字 token 丢弃。
                    if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) {
                        seq_nums.push(p.to_string());
                    }
                }
            }
        }
        seq_nums
    }

    /// Builds a reply subject.
    pub fn build_reply_subject(original_subject: &str) -> String {
        if original_subject.is_empty() {
            return "Re: NemesisBot Response".to_string();
        }
        let lower = original_subject.to_lowercase();
        if lower.starts_with("re:") {
            original_subject.to_string()
        } else {
            format!("Re: {original_subject}")
        }
    }

    /// 入站身份键：发件人地址 → 会话身份（BUG-20261115-015）。邮箱地址的
    /// 投递语义不区分大小写（域名部分 RFC 5321 恒不敏感；本地部分实践上
    /// 所有 MTA/MDA 均不敏感），同一地址的大小写变体必须是同一身份键：
    /// 原大小写入键会让 "User@X.com"/"user@x.com" 在内存里分裂成两个会话
    /// （chat_id/session_key/sender_map 键各一份），而 NTFS/APFS 文件名
    /// 大小写不敏感 → 两个 session_key 落同一个磁盘 jsonl 交错互串。
    /// 原文地址由 sender_map 另存（reply_target_and_subject 回信用原文）。
    fn identity_chat_id(sender_email: &str) -> String {
        if sender_email.is_empty() {
            "email:unknown".to_string()
        } else {
            sender_email.to_lowercase()
        }
    }

    /// 回信 (To 地址, Subject) 二元组：地址优先取 sender_map 存的原文
    /// （身份键已归一小写，直接拿 chat_id 当 To: 会改写对方地址的大小写
    /// ——本地部分 RFC 5321 名义上区分大小写，投递实践中虽不敏感，取
    /// 原文最稳）；未命中（进程重启 sender_map 清空 / bot 主动发起）回落
    /// chat_id + 默认主题。
    fn reply_target_and_subject(&self, chat_id: &str) -> (String, String) {
        match self.sender_map.get(chat_id) {
            Some(info) => (info.sender_email.clone(), info.subject.clone()),
            None => (chat_id.to_string(), "Re: NemesisBot Response".to_string()),
        }
    }

    /// seen_uids 去重图容量帽。键为机器键（每封收件的 Message-ID 一条目），
    /// 无淘汰则随收件量线性增长、永不回收 = 长驻进程内存慢漏。
    /// 家族纪律对齐（mastodon/nostr/signal 同款 10000→5000 修剪；bluesky 500
    /// 全清）：超帽按插入序号升序淘汰最旧 5000 条（BUG-20261211-016——
    /// HashMap 迭代序随机，裸 keys().take(n) 淘汰哪一半不确定；保护窗 =
    /// 最近约 5000 封，去重语义只需覆盖近期重投递窗口）。
    const SEEN_UIDS_MAX_ENTRIES: usize = 10_000;
    const SEEN_UIDS_PRUNE_COUNT: usize = 5_000;

    /// 超帽修剪（两个插入点共用：mark_seen + start_poll_loop 内联插入）。
    fn prune_seen_uids(map: &mut HashMap<String, u64>) {
        crate::dedup_cache::evict_oldest_by_seq(
            map,
            Self::SEEN_UIDS_MAX_ENTRIES,
            Self::SEEN_UIDS_PRUNE_COUNT,
        );
    }

    /// poll_interval 有效值：0（显式关/未配置）回落默认 30s——tokio
    /// interval 零周期 panic，轮询任务里炸 = 任务静默死（通道表现为
    /// 「永远没有新邮件」），必须在构造周期值处收口。
    fn effective_poll_interval(configured: u64) -> u64 {
        if configured == 0 { 30 } else { configured }
    }

    /// sender_map（回复线索表）容量帽（BUG-20261113-127）：键为发件人
    /// 地址（每封来件的唯一地址一条目），插入点在 allow-list 检查**之前**
    /// ——公开邮箱收垃圾邮件即可灌入无限唯一地址、条目永不回收 = 长驻
    /// 进程内存慢漏（与 seen_uids 同族，家族纪律同款 10000→5000 修剪；
    /// 线索语义只需覆盖近期通信窗口，修剪后旧联系人回信主题回落默认值，
    /// 回复投递不受影响——地址仍在 chat_id）。
    /// BUG-20261211-016：按 value 里的插入序号升序淘汰最旧（DashMap 迭代序
    /// 跨进程不稳定，裸 iter().take(n) 会把新近联系人的线索错杀）。
    const SENDER_MAP_MAX_ENTRIES: usize = 10_000;
    const SENDER_MAP_PRUNE_COUNT: usize = 5_000;

    /// 超帽修剪（插入点共用）。BUG-20261211-016：触发闸与淘汰语义内聚于
    /// 共享 helper（对 DashMap 先快照 seq，helper 返回被淘汰键清单后按清单
    /// 同步删除）。DashMap 迭代序跨进程不稳定，裸 iter().take(n) 会把新近
    /// 联系人的线索错杀。
    fn prune_sender_map(map: &dashmap::DashMap<String, EmailMessageInfo>) {
        if map.len() <= Self::SENDER_MAP_MAX_ENTRIES {
            return;
        }
        let mut snapshot: HashMap<String, u64> = map
            .iter()
            .map(|e| (e.key().clone(), e.value().seq))
            .collect();
        let evicted = crate::dedup_cache::evict_oldest_by_seq(
            &mut snapshot,
            Self::SENDER_MAP_MAX_ENTRIES,
            Self::SENDER_MAP_PRUNE_COUNT,
        );
        for key in evicted {
            map.remove(&key);
        }
    }

    /// Marks a message ID as seen.
    pub fn mark_seen(&self, message_id: &str) {
        let seq = self.seen_seq.fetch_add(1, Ordering::Relaxed);
        let mut map = self.seen_uids.write();
        map.insert(message_id.to_string(), seq);
        Self::prune_seen_uids(&mut map);
    }

    /// Checks if a message ID has been seen.
    pub fn is_seen(&self, message_id: &str) -> bool {
        self.seen_uids.read().contains_key(message_id)
    }

    /// Builds IMAP LOGIN command arguments.
    ///
    /// R737 同族收敛（BUG-20261113-128）：用户名/密码经 `imap_quoted`
    /// 转义（`"`/`\` 反斜杠转义 + CR/LF 剥除）——裸 quoted 拼接下凭据含
    /// `"` 即破坏 quoted 边界构成注入面（连接路径 imap_connect /
    /// imap_connect_static 均已走 imap_quoted，本编码入口同源对齐）。
    pub fn build_imap_login(&self) -> String {
        format!(
            "LOGIN {} {}",
            imap_quoted(&self.config.imap_username),
            imap_quoted(&self.config.imap_password)
        )
    }

    /// Builds a full email message for SMTP.
    ///
    /// 实现已下沉协议层（`nemesis-mail-protocol` 单一真相源）——薄委托。
    pub fn build_smtp_message(from: &str, to: &str, subject: &str, body: &str) -> String {
        nemesis_mail_protocol::build_smtp_message(from, to, subject, body)
    }

    /// Parses email headers from IMAP FETCH response lines.
    /// Returns (from, subject, message_id).
    ///
    /// 实现已下沉协议层（`nemesis-mail-protocol` 单一真相源）——薄委托。
    pub fn parse_email_headers(responses: &[String]) -> (String, String, String, String) {
        nemesis_mail_protocol::parse_email_headers(responses)
    }

    /// Parses email body from IMAP FETCH BODY[TEXT] response lines.
    ///
    /// 实现已下沉协议层（`nemesis-mail-protocol` 单一真相源）——薄委托。
    /// `cte` = 头 Content-Transfer-Encoding 值：`base64` → 载荷剥空白解码
    /// 为 UTF-8（BUG-20261127-043 收件对称臂）；其他/缺头 → 原样。
    pub fn parse_email_body(responses: &[String], cte: &str) -> String {
        nemesis_mail_protocol::parse_email_body(responses, cte)
    }

    // -----------------------------------------------------------------------
    // SMTP protocol
    // -----------------------------------------------------------------------

    /// Connects to the SMTP server and sends an email.
    pub async fn smtp_send(&self, to: &str, subject: &str, body: &str) -> Result<()> {
        let addr = format!("{}:{}", self.config.smtp_host, self.config.smtp_port);

        let stream = io_timeout(
            "SMTP connect",
            std::time::Duration::from_secs(CONNECT_TIMEOUT_SECS),
            TcpStream::connect(&addr),
        )
        .await
        .map_err(|e| NemesisError::Channel(format!("SMTP connect failed: {e}")))?;

        // implicit TLS（465 端口语义）：握手先于 SMTP 问候——握手后所有
        // SMTP 流量（含 AUTH LOGIN 的 base64 凭据）全程加密。
        let stream = if self.config.smtp_tls {
            tls_wrap(
                "SMTP",
                &self.config.smtp_host,
                &self.config.ca_cert_path,
                stream,
            )
            .await?
        } else {
            EmailStream::Plain(stream)
        };

        let (reader, mut writer) = tokio::io::split(stream);
        let mut reader = BufReader::new(reader);

        // Read greeting（带帽读，BUG-20261108-028）。RFC 5321 §4.2 问候
        // 允许多行（"220-" 续行 + "220 " 终行）：只读一行的旧实现把续行
        // 残留在缓冲，后续每个 smtp_command 的读槽整体错位一拍——槽位
        // 白名单 {220,235,250,334,354} 对错位响应照常放行（EHLO 槽读到
        // 问候终行 220、AUTH 槽吞掉 EHLO 的 250 多行……），直到 DATA 响应
        // 闸读到真实 354 假失败，而消息字节与终止符已写出、服务器照常
        // 入队（邮件已投递 + 客户端报失败；上游重试即重复发信）。
        // BUG-20261230-014：续行条数帽收口于 smtp_read_greeting（同族
        // smtp_command 续行帽 BUG-20261221-060，此前横扫漏网位点）。
        let buf = smtp_read_greeting(&mut reader)
            .await
            .map_err(|e| NemesisError::Channel(format!("SMTP read greeting failed: {e}")))?;

        if !buf.starts_with("220") {
            return Err(NemesisError::Channel(format!(
                "SMTP unexpected greeting: {buf}"
            )));
        }

        // EHLO
        self.smtp_command(&mut writer, &mut reader, "EHLO nemesisbot.local")
            .await?;

        // STARTTLS（587 的明文升级流）v1 不支持：smtp_tls=true 走的是
        // implicit TLS（连接即握手，见上方 tls_wrap）；587 服务器期望
        // STARTTLS 命令升级，本实现不发起——用户要么设 tls=false（明文
        // 自担）要么改用 465。模块头有同样的诚实注记。

        // AUTH LOGIN
        self.smtp_command(&mut writer, &mut reader, "AUTH LOGIN")
            .await?;

        // Send username (base64)
        let user_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            self.smtp_username().as_bytes(),
        );
        self.smtp_command(&mut writer, &mut reader, &user_b64)
            .await?;

        // Send password (base64)
        let pass_b64 = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            self.smtp_password().as_bytes(),
        );
        self.smtp_command(&mut writer, &mut reader, &pass_b64)
            .await?;

        // MAIL FROM / RCPT TO（envelope 命令注入面，R737）：CR/LF 剥除——
        // envelope 值混入 CR/LF 即构成命令注入（可在 DATA 前引入额外
        // MAIL FROM/RCPT TO）；对齐 build_smtp_message 的 header_safe 既有
        // 纵深形态（头部已收敛，envelope 同面同收敛）。
        self.smtp_command(
            &mut writer,
            &mut reader,
            &format!("MAIL FROM:<{}>", smtp_envelope_safe(self.smtp_username())),
        )
        .await?;

        // RCPT TO
        self.smtp_command(
            &mut writer,
            &mut reader,
            &format!("RCPT TO:<{}>", smtp_envelope_safe(to)),
        )
        .await?;

        // DATA
        self.smtp_command(&mut writer, &mut reader, "DATA").await?;

        // Send message body
        let message = Self::build_smtp_message(self.smtp_username(), to, subject, body);
        let message = prepare_smtp_payload(&message);
        io_timeout(
            "SMTP write body",
            std::time::Duration::from_secs(IO_TIMEOUT_SECS),
            writer.write_all(message.as_bytes()),
        )
        .await
        .map_err(|e| NemesisError::Channel(format!("SMTP write body failed: {e}")))?;
        io_timeout(
            "SMTP write terminator",
            std::time::Duration::from_secs(IO_TIMEOUT_SECS),
            writer.write_all(b"\r\n.\r\n"),
        )
        .await
        .map_err(|e| NemesisError::Channel(format!("SMTP write terminator failed: {e}")))?;

        // Read response（带帽读，BUG-20261108-028）
        let buf = io_timeout(
            "SMTP read DATA response",
            std::time::Duration::from_secs(IO_TIMEOUT_SECS),
            smtp_read_line(&mut reader),
        )
        .await
        .map_err(|e| NemesisError::Channel(format!("SMTP read DATA response failed: {e}")))?;

        if !buf.starts_with("250") {
            return Err(NemesisError::Channel(format!("SMTP DATA rejected: {buf}")));
        }

        // QUIT
        let _ = self.smtp_command(&mut writer, &mut reader, "QUIT").await;

        debug!(to = %to, "[EmailChannel] SMTP email sent successfully");
        Ok(())
    }

    /// Sends an SMTP command and reads the response.
    async fn smtp_command<W, R>(&self, writer: &mut W, reader: &mut R, command: &str) -> Result<()>
    where
        W: AsyncWriteExt + Unpin,
        R: tokio::io::AsyncBufRead + Unpin,
    {
        io_timeout(
            "SMTP write command",
            std::time::Duration::from_secs(IO_TIMEOUT_SECS),
            writer.write_all(format!("{command}\r\n").as_bytes()),
        )
        .await
        .map_err(|e| NemesisError::Channel(format!("SMTP write failed: {e}")))?;

        let mut buf = io_timeout(
            "SMTP read",
            std::time::Duration::from_secs(IO_TIMEOUT_SECS),
            smtp_read_line(reader),
        )
        .await
        .map_err(|e| NemesisError::Channel(format!("SMTP read failed: {e}")))?;

        // Check for multi-line responses (EHLO)
        // BUG-20261221-060：续行条数帽——行级帽只封单行，恶意服务器无限
        // `250-x` 续行曾可逐行重置超时挂死本命令（dispatch_loop 串行
        // await，一条挂死 = 全通道出站停摆）。
        let mut continuations = 0usize;
        while buf.len() >= 4 && buf.as_bytes()[3] == b'-' {
            continuations += 1;
            if continuations > MAX_SMTP_RESPONSE_LINES {
                return Err(NemesisError::Channel(format!(
                    "SMTP multi-line response exceeds {} continuation lines",
                    MAX_SMTP_RESPONSE_LINES
                )));
            }
            buf = io_timeout(
                "SMTP read multi-line",
                std::time::Duration::from_secs(IO_TIMEOUT_SECS),
                smtp_read_line(reader),
            )
            .await
            .map_err(|e| NemesisError::Channel(format!("SMTP read multi-line failed: {e}")))?;
        }

        // Check response code
        let code = buf.get(..3).unwrap_or("");
        if code != "220" && code != "235" && code != "250" && code != "334" && code != "354" {
            return Err(NemesisError::Channel(format!(
                "SMTP command '{command}' failed: {buf}"
            )));
        }

        Ok(())
    }

    // -----------------------------------------------------------------------
    // IMAP protocol
    // -----------------------------------------------------------------------

    /// Connects to the IMAP server, logs in, and selects the mailbox.
    pub async fn imap_connect(&self) -> Result<ImapConnection> {
        let addr = format!("{}:{}", self.config.imap_host, self.config.imap_port);

        let stream = io_timeout(
            "IMAP connect",
            std::time::Duration::from_secs(CONNECT_TIMEOUT_SECS),
            TcpStream::connect(&addr),
        )
        .await
        .map_err(|e| NemesisError::Channel(format!("IMAP connect failed: {e}")))?;

        // implicit TLS（993 端口语义）：握手先于 IMAP 问候——LOGIN 的
        // 明文凭据全程加密。
        let stream = if self.config.imap_tls {
            tls_wrap(
                "IMAP",
                &self.config.imap_host,
                &self.config.ca_cert_path,
                stream,
            )
            .await?
        } else {
            EmailStream::Plain(stream)
        };

        let (reader, writer) = tokio::io::split(stream);
        let mut conn = ImapConnection {
            reader: BufReader::new(reader),
            writer,
            tag_counter: 0,
        };

        // Read greeting
        let greeting = conn
            .read_line()
            .await
            .map_err(|e| NemesisError::Channel(format!("IMAP read greeting failed: {e}")))?;

        if !greeting.starts_with("* OK") {
            return Err(NemesisError::Channel(format!(
                "IMAP unexpected greeting: {greeting}"
            )));
        }

        // Login（IMAP quoted 注入面，R737：用户名/密码含 `"`/`\`/CRLF 会
        // 破坏 quoted string 边界——imap_quoted 转义 + 剥除）
        let login_cmd = format!(
            "LOGIN {} {}",
            imap_quoted(&self.config.imap_username),
            imap_quoted(&self.config.imap_password)
        );
        conn.send_command(&login_cmd).await?;

        // Select mailbox
        conn.send_command(&format!("SELECT {}", imap_quoted(&self.config.folder)))
            .await?;

        debug!(
            host = %self.config.imap_host,
            folder = %self.config.folder,
            "[EmailChannel] IMAP connected and authenticated"
        );

        Ok(conn)
    }

    /// Spawns the IMAP polling loop.
    fn start_poll_loop(&self) {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        *self.cancel_tx.lock() = Some(tx);

        let running = self.running.clone();
        let config = self.config.clone();
        let seen_uids = self.seen_uids.clone();
        let seen_seq = self.seen_seq.clone();
        let sender_map = self.sender_map.clone();
        let sender_seq = self.sender_seq.clone();
        // 收件发布面需要 allow-list 与 bus，一并共享进任务。
        let base = Arc::clone(&self.base);
        let bus_sender = self.bus_sender.clone();

        tokio::spawn(async move {
            // 0 → 30s 回落（tokio interval 零周期 panic 见 effective_poll_interval）。
            let period = Self::effective_poll_interval(config.poll_interval);
            if period != config.poll_interval {
                warn!(
                    configured = config.poll_interval,
                    effective = period,
                    "[EmailChannel] poll_interval=0 回落默认 30s"
                );
            }
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(period));
            // 默认 Burst 在挂起恢复后把错过的 tick 逐个补发
            // ——IMAP 服务器被密集轮询。Delay 从当前时刻重排。
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut rx = rx;

            loop {
                tokio::select! {
                    _ = &mut rx => {
                        info!("[EmailChannel] IMAP poll loop shutting down");
                        break;
                    }
                    _ = interval.tick() => {
                        if !*running.read() {
                            break;
                        }
                        // Attempt to poll
                        if let Ok(mut conn) = imap_connect_static(&config).await {
                            // UID SEARCH UNSEEN（BUG-20261117-078：改用 UID 命令族
                            // ——MSN 序号在并发 EXPUNGE（其他会话清理邮箱）下会被
                            // 重编号，批内后续 FETCH/STORE 打错消息 = 错标已读/
                            // 内容丢失。UID 稳定唯一（RFC 3501 §2.3.1.2），免疫
                            // 重编号。响应形态不变（* SEARCH 裸数字），解析器
                            // 同源复用。
                            match conn.send_command_multi("UID SEARCH UNSEEN").await {
                                Ok(responses) => {
                                    let uids = parse_search_results_static(&responses);
                                    for uid in uids {
                                        // UID FETCH headers（BUG-20261204-015：
                                        // 不请求 ENVELOPE——零消费纯攻击面）
                                        let fetch_cmd = uid_fetch_headers_cmd(&uid);
                                        if let Ok(headers) = conn
                                            .send_command_multi(&fetch_cmd)
                                            .await
                                        {
                                            let (from, subject, message_id, cte) =
                                                parse_email_headers_static(&headers);

                                            // Check seen（BUG-20261120-023：只查不插——
                                            // 入表推迟到 STORE 成功后的发布承诺点。早插
                                            // 会把「STORE 失败未发布」的邮件挡在下轮
                                            // 之外 = 静默永久丢失；修后语义 = 延迟一轮
                                            // 整体重试。空串不可作键："" 键会让所有无
                                            // Message-ID 邮件互相误吞。）
                                            let is_dup = {
                                                let map = seen_uids.read();
                                                !message_id.is_empty() && map.contains_key(&message_id)
                                            };
                                            if is_dup {
                                                // BUG-20261204-018：dedup 命中副本标读收口——
                                                // 同 message_id 新 UID 重投副本永不发布，但不
                                                // 标读则永远 UNSEEN（运行期每轮重拉 headers +
                                                // 重启后去重清零 → 副本完整重处理 = 重复发布）。
                                                // 此前已走完全路径才入表，标读零丢失面。判定
                                                // 先收成 owned bool：guard 不活过 await。
                                                let _ = conn
                                                    .send_command(&uid_store_seen_cmd(&uid))
                                                    .await;
                                                continue;
                                            }

                                            // UID FETCH body（失败必须
                                            // 告警——此前.ok() 吞错，正文丢失无任何
                                            // 痕迹；取不到就不发布，避免造出空内容
                                            // 幻影会话。已入 seen_uids，下轮不会重处理）
                                            let body_cmd = uid_fetch_body_cmd(&uid);
                                            let body = match conn
                                                .send_command_multi(&body_cmd)
                                                .await
                                            {
                                                Ok(r) => parse_email_body_static(&r, &cte),
                                                Err(e) => {
                                                    warn!(error = %e, uid = %uid,
                                                        "[EmailChannel] failed to fetch email body");
                                                    // body 毒丸入表（既有语义保留，插入点
                                                    // 随 BUG-20261120-023 迁移）：envelope
                                                    // 可解析但 body 恒失败的邮件（如 literal
                                                    // 超帽）不再每轮重试。空 message_id 不可
                                                    // 入表（"" 键互吞），退化为每轮重试+warn
                                                    //（有界、可观测）。
                                                    if !message_id.is_empty() {
                                                        let seq =
                                                            seen_seq.fetch_add(1, Ordering::Relaxed);
                                                        let mut map = seen_uids.write();
                                                        map.insert(message_id.clone(), seq);
                                                        Self::prune_seen_uids(&mut map);
                                                    }
                                                    continue;
                                                }
                                            };

                                            // Extract email address
                                            let sender_email =
                                                extract_email_address_static(&from);
                                            // BUG-20261115-015：身份键小写归一（同一
                                            // 地址大小写变体收敛为同一会话），原文另存
                                            // sender_map 供回信。
                                            let chat_id =
                                                Self::identity_chat_id(&sender_email);

                                            // Store for replies
                                            if !sender_email.is_empty() {
                                                let reply_subject =
                                                    build_reply_subject_static(&subject);
                                                sender_map.insert(
                                                    chat_id.clone(),
                                                    EmailMessageInfo {
                                                        sender_email: sender_email.clone(),
                                                        subject: reply_subject,
                                                        seq: sender_seq
                                                            .fetch_add(1, Ordering::Relaxed),
                                                    },
                                                );
                                                // BUG-20261113-127：插入点容量帽
                                                //（allow-list 前插入，垃圾邮件可灌唯一地址）。
                                                Self::prune_sender_map(&sender_map);
                                            }

                                            // Mark as seen（UID STORE：与上同源，免疫
                                            // MSN 重编号）——发布门禁（BUG-20261120-023）：
                                            // STORE 失败不得照常发布。空 Message-ID 邮件
                                            // 的唯一跨轮询去重防线就是服务器侧 \Seen
                                            //（seen_uids 按 message_id 键，空串不可作键）；
                                            // 吞错 STORE + 照常发布 = 邮件留在 UNSEEN，
                                            // 每轮 poll 重复 FETCH + 重复发布（READ-ONLY
                                            // 邮箱等持续失败形态 = 默认 30s 一条的无限重复
                                            // 风暴）。修后：发布 ⟹ STORE 成功 ⟹ 下轮
                                            // SEARCH UNSEEN 不再返回 = 结构性不重复；
                                            // STORE 失败 continue 在入表前 = 下轮可重试。
                                            // 非空 message_id 的 seen_uids 入表同步推迟
                                            // 到此点。BUG-20261204-020：原注释「恰好一次
                                            // 结构性成立 / 本轮必发布或下轮可重试」过度
                                            // 承诺——STORE 成功后发布步失败（bus send Err
                                            // 仅 warn）= 本轮丢信且无重试，结构性保证是
                                            // 至多一次。
                                            if conn
                                                .send_command(&uid_store_seen_cmd(&uid))
                                                .await
                                                .is_err()
                                            {
                                                warn!(uid = %uid,
                                                    "[EmailChannel] failed to mark email as seen (STORE failed); deferring publish to next poll");
                                                continue;
                                            }
                                            if !message_id.is_empty() {
                                                let seq =
                                                    seen_seq.fetch_add(1, Ordering::Relaxed);
                                                let mut map = seen_uids.write();
                                                map.insert(message_id.clone(), seq);
                                                Self::prune_seen_uids(&mut map);
                                            }

                                            // 收件必须发布到总线进
                                            // agent loop——此前整条收件路径到「标已读 +
                                            // debug 日志」为止，正文取了即丢（_body 未
                                            // 消费），bus 从未接线（构造器无 bus 参数），
                                            // allow_from 白名单也零消费：邮件进黑洞，
                                            // agent 永远看不到。无发件人地址的邮件不发布
                                            // （回复无处投递，与 sender_map 的写入闸一致）。
                                            if !sender_email.is_empty() {
                                                if base.handle_message(&chat_id) {
                                                    let mut metadata = HashMap::new();
                                                    metadata.insert(
                                                        "subject".to_string(),
                                                        subject.clone(),
                                                    );
                                                    let inbound = InboundMessage::user_ingress(base.name().to_string(), chat_id.clone(), chat_id.clone(), body)
                                                    .with_session_key(chat_id.clone())
                                                    .with_metadata_map(metadata);
                                                    if let Err(e) = bus_sender.send(inbound) {
                                                        warn!(error = %e,
                                                            "[EmailChannel] failed to publish inbound message");
                                                    }
                                                } else {
                                                    warn!(chat_id = %chat_id,
                                                        "[EmailChannel] message blocked by allow-list");
                                                }
                                            }

                                            debug!(
                                                from = %from,
                                                subject = %subject,
                                                chat_id = %chat_id,
                                                "[EmailChannel] Received email"
                                            );
                                        } else {
                                            // envelope FETCH 失败不得静默（BUG-20261120-023
                                            // 可观测性补齐）：邮件留在 UNSEEN 每轮重试，
                                            // 修前零日志（body 失败有 warn、envelope 失败
                                            // 静默，不对称）——如 header literal 超帽的
                                            // 毒丸邮件会无限静默重试。
                                            warn!(uid = %uid,
                                                "[EmailChannel] failed to fetch email envelope; will retry next poll");
                                        }
                                    }
                                }
                                Err(e) => {
                                    warn!(error = %e, "[EmailChannel] IMAP SEARCH failed");
                                }
                            }
                            let _ = conn.send_command("LOGOUT").await;
                        } else {
                            // 连接/认证失败不得静默——此前
                            // `if let Ok` 吞掉全部失败，IMAP 凭据错/网络断时
                            // 通道表现为「永远没有新邮件」，零日志可查。
                            warn!(
                                host = %config.imap_host,
                                "[EmailChannel] IMAP connect/auth failed; will retry next poll"
                            );
                        }
                    }
                }
            }
        });
    }
}

/// TLS/明文双态流：ImapConnection 与 smtp_send 的统一传输层。rustls 握手
/// 成功后 `TlsStream<TcpStream>` 与 `TcpStream` 同构（同实现 AsyncRead、
/// AsyncWrite、Unpin 三 trait），enum 分派即可复用既有行读写代码（两态
/// 均 Unpin，`get_mut` 后 `Pin::new` 委托合法）。
enum EmailStream {
    Plain(tokio::net::TcpStream),
    Tls(tokio_rustls::client::TlsStream<tokio::net::TcpStream>),
    /// 测试专用：内存 duplex 直构 ImapConnection（不走 TCP/TLS，驱动
    /// literal 毒丸/超帽等协议层回归锁）。随 enum 手工 AsyncRead/AsyncWrite
    /// 分派三臂补齐，测试与生产走同一 split 路径。
    #[cfg(test)]
    Test(tokio::io::DuplexStream),
}

impl tokio::io::AsyncRead for EmailStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => std::pin::Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => std::pin::Pin::new(s).poll_read(cx, buf),
            #[cfg(test)]
            Self::Test(s) => std::pin::Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl tokio::io::AsyncWrite for EmailStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => std::pin::Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => std::pin::Pin::new(s).poll_write(cx, buf),
            #[cfg(test)]
            Self::Test(s) => std::pin::Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => std::pin::Pin::new(s).poll_flush(cx),
            Self::Tls(s) => std::pin::Pin::new(s).poll_flush(cx),
            #[cfg(test)]
            Self::Test(s) => std::pin::Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => std::pin::Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => std::pin::Pin::new(s).poll_shutdown(cx),
            #[cfg(test)]
            Self::Test(s) => std::pin::Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// rustls ClientConfig 装配——实现下沉协议层（`tls_client_config` 单一真相
/// 源，email 通道与 plugin-mail 共用）；错误 String → `NemesisError::Channel`
/// 包装（crate 级错误约定）。
fn tls_client_config(ca_pem: &[u8]) -> Result<rustls::ClientConfig> {
    nemesis_mail_protocol::tls_client_config(ca_pem).map_err(NemesisError::Channel)
}

/// implicit TLS 包装：TcpStream → rustls 握手 → EmailStream::Tls。握手
/// 超时走 CONNECT_TIMEOUT 预算（与 TCP connect 同预算——服务器收包不应答
/// 同样是黑洞形态）。
async fn tls_wrap(
    what: &str,
    host: &str,
    ca_cert_path: &str,
    tcp: tokio::net::TcpStream,
) -> Result<EmailStream> {
    let ca_pem = std::fs::read(ca_cert_path).map_err(|e| {
        NemesisError::Channel(format!("{what} CA 证书读取失败（{ca_cert_path}）: {e}"))
    })?;
    let config = tls_client_config(&ca_pem)?;
    let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
    let server_name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|e| {
        NemesisError::Channel(format!("{what} TLS SNI 名称解析失败（{host}）: {e}"))
    })?;
    let tls = io_timeout(
        &format!("{what} TLS handshake"),
        std::time::Duration::from_secs(CONNECT_TIMEOUT_SECS),
        connector.connect(server_name, tcp),
    )
    .await
    .map_err(|e| NemesisError::Channel(format!("{what} TLS 握手失败: {e}")))?;
    Ok(EmailStream::Tls(tls))
}

/// IMAP connection state.
pub struct ImapConnection {
    reader: BufReader<tokio::io::ReadHalf<EmailStream>>,
    writer: tokio::io::WriteHalf<EmailStream>,
    tag_counter: u32,
}

impl ImapConnection {
    /// Reads a single line from the IMAP connection.
    ///
    /// 这里是全部 IMAP 读的咽喉（greeting / poll / send_command* 都走它），
    /// 包一层超时即覆盖全部读路径。带帽读（BUG-20261108-028）：裸
    /// read_line 把整行无界积累进内存才返回——被替换/恶意的邮件服务器
    /// 一行无限输出打爆宿主内存；超帽截断续收（FETCH literal 正文按行
    /// 流经本咽喉，8MB 帽内全部合法正文行不受影响）。EOF：裸 read_line
    /// 返回 Ok("")，send_command* 收集循环把空行当 untagged 响应无限快转
    /// push（服务器断连 → Vec 无界增长 + 死循环）——改映射
    /// UnexpectedEof 让收集循环诚实失败走下轮重连。
    pub async fn read_line(&mut self) -> std::io::Result<String> {
        let (raw, truncated) = io_timeout(
            "IMAP read",
            std::time::Duration::from_secs(IO_TIMEOUT_SECS),
            read_line_capped(&mut self.reader, MAX_IMAP_LINE_BYTES),
        )
        .await?
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "connection closed")
        })?;
        if truncated {
            warn!(
                cap = MAX_IMAP_LINE_BYTES,
                "[EmailChannel] IMAP oversized line truncated"
            );
        }
        let mut line = String::from_utf8_lossy(&raw).into_owned();
        // Strip CRLF
        if line.ends_with("\r\n") {
            line.truncate(line.len() - 2);
        } else if line.ends_with('\n') {
            line.truncate(line.len() - 1);
        }
        Ok(line)
    }

    /// Generates the next tag.
    fn next_tag(&mut self) -> String {
        self.tag_counter += 1;
        format!("NB{:03}", self.tag_counter)
    }

    /// 按 literal 声明字节数精确消费 literal 块（BUG-20261113-126）：
    /// fill_buf 字节级读满 N 字节（一个 IO_TIMEOUT 预算内），切行后返回
    /// ——literal 内容与协议行分流，tagged 完成行判定不再误吃 literal
    /// 内的 `{tag} OK` 毒丸行（协议游标保持字节对齐）。行切分形态与既有
    /// read_line 输出同构（CRLF/LF 剥除、UTF-8 lossy），消费方契约不变；
    /// literal 末尾无换行时尾段独立成行，其后线上的 CRLF 由下一次
    /// read_line 收成一条空串行——消费方（parse_email_headers /
    /// parse_email_body）对空串行均无感（无冒号跳过 / join+trim 吸收）。
    /// 超帽（>MAX_IMAP_LITERAL_BYTES）诚实 Err——协议对齐前提是全量消费，
    /// 截断续收会失步，断连走下轮重连是唯一诚实形态。
    async fn read_literal_lines(&mut self, n: usize) -> Result<Vec<String>> {
        use tokio::io::AsyncBufReadExt; // fill_buf/consume 需 trait 在作用域
        if n > MAX_IMAP_LITERAL_BYTES {
            return Err(NemesisError::Channel(format!(
                "IMAP literal size {n} exceeds cap {MAX_IMAP_LITERAL_BYTES}"
            )));
        }
        let mut bytes: Vec<u8> = Vec::with_capacity(n.min(64 * 1024));
        io_timeout(
            "IMAP literal read",
            std::time::Duration::from_secs(IO_TIMEOUT_SECS),
            async {
                let mut remaining = n;
                while remaining > 0 {
                    let buf = self.reader.fill_buf().await?;
                    if buf.is_empty() {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "literal truncated by connection close",
                        ));
                    }
                    let take = remaining.min(buf.len());
                    bytes.extend_from_slice(&buf[..take]);
                    self.reader.consume(take);
                    remaining -= take;
                }
                Ok::<(), std::io::Error>(())
            },
        )
        .await?;

        let mut lines = Vec::new();
        let mut start = 0usize;
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'\n' {
                let mut end = i;
                if end > start && bytes[end - 1] == b'\r' {
                    end -= 1;
                }
                lines.push(String::from_utf8_lossy(&bytes[start..end]).into_owned());
                start = i + 1;
            }
        }
        if start < bytes.len() {
            lines.push(String::from_utf8_lossy(&bytes[start..]).into_owned());
        }
        Ok(lines)
    }

    /// Sends a tagged IMAP command and reads until the tagged response.
    pub async fn send_command(&mut self, command: &str) -> Result<()> {
        let tag = self.next_tag();
        let cmd = format!("{tag} {command}\r\n");
        io_timeout(
            "IMAP write",
            std::time::Duration::from_secs(IO_TIMEOUT_SECS),
            self.writer.write_all(cmd.as_bytes()),
        )
        .await
        .map_err(|e| NemesisError::Channel(format!("IMAP write failed: {e}")))?;

        // BUG-20261221-060：协议行条数帽——行级帽只封单行，恶意服务器逐行
        // 慢滴曾可无限拉长本命令（un-tagged 行在此路径不累积，威胁面是
        // 时间无界；send_command_multi 的内存无界见同款帽）。
        let mut protocol_lines = 0usize;
        loop {
            protocol_lines += 1;
            if protocol_lines > MAX_IMAP_RESPONSE_LINES {
                return Err(NemesisError::Channel(format!(
                    "IMAP response exceeds {} protocol lines",
                    MAX_IMAP_RESPONSE_LINES
                )));
            }
            let line = self
                .read_line()
                .await
                .map_err(|e| NemesisError::Channel(format!("IMAP read failed: {e}")))?;

            // BUG-20261112-111①：状态按位置取 token，子串 contains("OK")
            // 会把 NO/BAD 文本含大写 OK 词素的行误判成功。
            match tagged_line_status(&line, &tag) {
                Some(true) => return Ok(()),
                Some(false) => return Err(NemesisError::Channel(format!("IMAP error: {line}"))),
                None => {}
            }
            // BUG-20261113-126：untagged 行带 literal 尾标 → 按声明字节
            // 数精确消费（内容丢弃——本路径只等完成行），literal 内容不
            // 参与完成行判定。
            if let Some(n) = trailing_literal_size(&line) {
                self.read_literal_lines(n).await?;
            }
        }
    }

    /// Sends a tagged IMAP command and collects all untagged responses.
    pub async fn send_command_multi(&mut self, command: &str) -> Result<Vec<String>> {
        let tag = self.next_tag();
        let cmd = format!("{tag} {command}\r\n");
        io_timeout(
            "IMAP write",
            std::time::Duration::from_secs(IO_TIMEOUT_SECS),
            self.writer.write_all(cmd.as_bytes()),
        )
        .await
        .map_err(|e| NemesisError::Channel(format!("IMAP write failed: {e}")))?;

        let mut responses = Vec::new();
        // BUG-20261221-060：协议行条数帽 + 跨字面量聚合帽——本路径逐行累积
        // responses 且 literal 内容切行后 extend 进来，行级帽只封单行/单
        // literal，条数无界 = 恶意服务器可内存无界 + 慢滴挂死。
        let mut protocol_lines = 0usize;
        let mut literal_total = 0usize;
        loop {
            protocol_lines += 1;
            if protocol_lines > MAX_IMAP_RESPONSE_LINES {
                return Err(NemesisError::Channel(format!(
                    "IMAP response exceeds {} protocol lines",
                    MAX_IMAP_RESPONSE_LINES
                )));
            }
            let line = self
                .read_line()
                .await
                .map_err(|e| NemesisError::Channel(format!("IMAP read failed: {e}")))?;

            // BUG-20261112-111①：同 send_command，状态按位置取 token。
            match tagged_line_status(&line, &tag) {
                Some(true) => return Ok(responses),
                Some(false) => return Err(NemesisError::Channel(format!("IMAP error: {line}"))),
                None => {}
            }
            responses.push(line.clone());
            // BUG-20261113-126：literal 标记行照旧入 responses（消费方
            // in_literal 启发式锚定），literal 内容按声明字节数精确消费
            // 后切行追加——内容不再流经 tagged 完成行判定（毒丸行失步根因）。
            if let Some(n) = trailing_literal_size(&line) {
                // BUG-20261221-060：跨字面量聚合帽——逐 literal 64MB 帽不封
                // 条数，每条协议行声明新 literal 即可绕帽灌内存。聚合检查
                // 先于任何字节读（fail-closed，与单 literal 帽同序）。
                literal_total = literal_total.saturating_add(n);
                if literal_total > MAX_IMAP_RESPONSE_LITERAL_BYTES {
                    return Err(NemesisError::Channel(format!(
                        "IMAP response literal total exceeds cap {}",
                        MAX_IMAP_RESPONSE_LITERAL_BYTES
                    )));
                }
                let literal_lines = self.read_literal_lines(n).await?;
                responses.extend(literal_lines);
            }
        }
    }
}

// Static helper functions for use in the spawned poll loop
async fn imap_connect_static(config: &EmailConfig) -> Result<ImapConnection> {
    let addr = format!("{}:{}", config.imap_host, config.imap_port);
    let stream = io_timeout(
        "IMAP connect",
        std::time::Duration::from_secs(CONNECT_TIMEOUT_SECS),
        TcpStream::connect(&addr),
    )
    .await
    .map_err(|e| NemesisError::Channel(format!("IMAP connect failed: {e}")))?;

    // implicit TLS（993 端口语义），与方法版 imap_connect 同语义。
    let stream = if config.imap_tls {
        tls_wrap("IMAP", &config.imap_host, &config.ca_cert_path, stream).await?
    } else {
        EmailStream::Plain(stream)
    };

    let (reader, writer) = tokio::io::split(stream);
    let mut conn = ImapConnection {
        reader: BufReader::new(reader),
        writer,
        tag_counter: 0,
    };

    let greeting = conn
        .read_line()
        .await
        .map_err(|e| NemesisError::Channel(format!("IMAP read greeting failed: {e}")))?;

    if !greeting.starts_with("* OK") {
        return Err(NemesisError::Channel(format!(
            "IMAP unexpected greeting: {greeting}"
        )));
    }

    conn.send_command(&format!(
        "LOGIN {} {}",
        imap_quoted(&config.imap_username),
        imap_quoted(&config.imap_password)
    ))
    .await?;

    conn.send_command(&format!("SELECT {}", imap_quoted(&config.folder)))
        .await?;

    Ok(conn)
}

/// IMAP quoted string 编码（R737 协议注入面）：`"`/`\` 用 `\` 转义，
/// CR/LF 直接剥除（quoted 内不允许换行——配置值含换行即非法，
/// 剥除对齐 `build_smtp_message` 的 header_safe 既有形态）。
fn imap_quoted(s: &str) -> String {
    let escaped: String = s
        .chars()
        .filter(|&c| c != '\r' && c != '\n')
        .map(|c| match c {
            '"' | '\\' => format!("\\{c}"),
            _ => c.to_string(),
        })
        .collect();
    format!("\"{escaped}\"")
}

/// SMTP envelope 命令值安全化——实现下沉协议层（薄委托，tests `super::` 引用兼容）。
fn smtp_envelope_safe(v: &str) -> String {
    nemesis_mail_protocol::smtp_envelope_safe(v)
}

/// RFC 2047 B-encoding（BUG-20261118-130，出站非 ASCII Subject）——实现下沉
/// 协议层（薄委托）。原文档：RFC 5322 头部值是 ASCII 域——裸 8-bit 头在
/// 未协商 SMTPUTF8 的会话可被严格 MTA 拒收（554）。
fn encode_rfc2047_subject(v: &str) -> String {
    nemesis_mail_protocol::encode_rfc2047_subject(v)
}

/// 正文 MIME CTE 面——实现下沉协议层（薄委托）。返回 (CTE 头行含自身
/// CRLF——空串=不加头, 编码后正文)。
fn encode_body_mime(body: &str) -> (String, String) {
    nemesis_mail_protocol::encode_body_mime(body)
}

/// DATA 载荷装配（BUG-20261112-111③：CRLF 归一 + 点填充）——实现下沉
/// 协议层（薄委托，tests `super::` 引用兼容）。
fn prepare_smtp_payload(message: &str) -> String {
    nemesis_mail_protocol::prepare_smtp_payload(message)
}

/// IMAP tagged 完成行状态判定（BUG-20261112-111①）：完成行形态恒为
/// `{tag} SP {OK|NO|BAD} ...`（RFC 3501 §7.1.3）——状态必须按位置取
/// token。此前 `line.contains("OK")` 子串匹配：NO/BAD 文本恰含大写 OK
/// 词素的服务器文案（BROKEN/TOKEN/BOOKMARK 类）被误判成功——失败静默
/// 化为 Ok，LOGIN/SELECT 假成功后下游命令连锁错乱。None = 非本 tag 完
/// 成行（继续收集 untagged 响应）。
fn tagged_line_status(line: &str, tag: &str) -> Option<bool> {
    let rest = line.strip_prefix(tag)?.strip_prefix(' ')?;
    Some(rest.split(' ').next().is_some_and(|s| s == "OK"))
}

/// 行尾 literal 尺寸标记解析——单一真相源 [`nemesis_mail_protocol::
/// trailing_literal_size`] 委托（协议逻辑禁止在消费方内复制）。历史根因
///（BUG-20261113-126）：此前完全不核算 literal 字节数——literal 内容按行
/// 流经同一 read_line 与协议行无差别参与 tagged 完成行判定：攻击者邮件
/// 头/正文里一行恰为 `{tag} OK ...`（tag 序列 NB001-999 可预测）即被
/// 误判为本命令完成行——响应收集提前截断 + 后续 literal 残字被当协议行
/// 连锁失步（FETCH 头/正文错乱、STORE 永不执行、该邮件每轮询周期重
/// 处理——单封恶意邮件可持续打毒轮询连接）。精确形态语义见真相源 doc。
fn trailing_literal_size(line: &str) -> Option<usize> {
    nemesis_mail_protocol::trailing_literal_size(line)
}

fn parse_search_results_static(responses: &[String]) -> Vec<String> {
    EmailChannel::parse_search_results(responses)
}

fn parse_email_headers_static(responses: &[String]) -> (String, String, String, String) {
    EmailChannel::parse_email_headers(responses)
}

fn parse_email_body_static(responses: &[String], cte: &str) -> String {
    EmailChannel::parse_email_body(responses, cte)
}

fn extract_email_address_static(from: &str) -> String {
    EmailChannel::extract_email_address(from).to_string()
}

fn build_reply_subject_static(subject: &str) -> String {
    EmailChannel::build_reply_subject(subject)
}

/// UID FETCH headers 命令（BUG-20261117-078 回归锚：UID 命令族免疫
/// 并发 EXPUNGE 下的 MSN 重编号；助手化以便单测钉死前缀）。
/// CONTENT-TRANSFER-ENCODING（BUG-20261127-043）：收件对称臂——体解码
/// 需要知道 CTE，头 Fetch 不取该字段则收端无从得知正文编码形态。
///
/// BUG-20261204-015：不请求 ENVELOPE——parse_email_headers 的全部槽位
/// 来自 BODY[HEADER.FIELDS] literal，ENVELOPE 结构零消费；且 ENVELOPE
/// 字段是攻击者可控自由文本（如 Message-ID 头值），8-bit 值被 RFC 3501
/// 强制 literal 形态，其中末字段 literal 内容行逃逸 unfold WSP 合并吞噬
/// 可携 `From:` 形态文本劫持头解析（详见 nemesis-mail-protocol
/// parse_email_headers doc）。摘除请求项 = 响应恒单 literal，根除混流面。
fn uid_fetch_headers_cmd(uid: &str) -> String {
    format!(
        "UID FETCH {} (BODY[HEADER.FIELDS (SUBJECT FROM MESSAGE-ID CONTENT-TRANSFER-ENCODING)])",
        uid
    )
}

/// UID FETCH body 命令。
fn uid_fetch_body_cmd(uid: &str) -> String {
    format!("UID FETCH {} (BODY[TEXT])", uid)
}

/// UID STORE 标已读命令。
fn uid_store_seen_cmd(uid: &str) -> String {
    format!("UID STORE {} +FLAGS (\\Seen)", uid)
}

#[async_trait]
impl Channel for EmailChannel {
    fn name(&self) -> &str {
        self.base.name()
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    async fn start(&self) -> Result<()> {
        // BUG-20261125-019（BUG-20261121-050 同构家族横向扫漏网补齐）：
        // 幂等双启守卫 + base running 旗标接线——无守卫的重复 start 会
        // spawn 多个并行 receive loop 每条消息 N 倍喂 agent；trait
        // is_running()（读 base 旗标）恒 false 使 manager 运行中守卫
        // （start_all / any_channel_running / status 上报三消费点）失真。
        if self.base.is_running() {
            info!("[EmailChannel] already running, skipping duplicate start");
            return Ok(());
        }
        info!(
            imap_host = %self.config.imap_host,
            smtp_host = %self.config.smtp_host,
            poll_interval = self.config.poll_interval,
            "[EmailChannel] starting Email channel"
        );
        *self.running.write() = true;
        self.base.set_running(true);
        self.base.set_enabled(true);

        // Start IMAP polling loop
        self.start_poll_loop();

        info!("[EmailChannel] channel started");
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[EmailChannel] stopping Email channel");
        *self.running.write() = false;
        // BUG-20261125-019：对称清 base 旗标（契约面见 start 内注释）。
        self.base.set_running(false);
        self.base.set_enabled(false);

        // Signal the polling loop to stop
        if let Some(tx) = self.cancel_tx.lock().take() {
            let _ = tx.send(());
        }

        self.sender_map.clear();
        info!("[EmailChannel] channel stopped");
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !*self.running.read() {
            return Err(NemesisError::Channel(
                "email channel not running".to_string(),
            ));
        }

        if msg.chat_id.is_empty() {
            return Err(NemesisError::Channel(
                "no recipient email address in chat_id".to_string(),
            ));
        }

        self.base.record_sent();

        // 回信地址（原文优先）+ 线索化主题（BUG-20261115-015：chat_id 是
        // 归一化身份键，不能直接当 To: 用——原文在 sender_map）。
        let (to, subject) = self.reply_target_and_subject(&msg.chat_id);

        debug!(
            to = %to,
            subject = %subject,
            "[EmailChannel] sending message"
        );

        self.smtp_send(&to, &subject, &msg.content).await
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
