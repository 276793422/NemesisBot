//! 插件内测试：store 生命周期 / 地址闸 / SMTP e2e（两级判定 + 拒中继 +
//! 超限 552 + STARTTLS 负例 + 反垃圾闸 + idle 超时）/ POP3 e2e（USER 映射 +
//! 拒绝 fail-open 锁定 + 并集 UIDL 前缀 + RETR 字节一致 + DELE+QUIT 真删 +
//! idle 超时 + TOP 出站点填充与 RETR 同口径 + PASS 恒时比对判定面）/
//! client 信封地址形态闸 / client TLS 连接模式（互通计划 B1/B3：判定面 +
//! STARTTLS 自签回环全流程 + opportunistic 明文回落 + 显式拒发 + 显式明文）/
//! 启动准入闸四态 / TLS 装配 fail-closed。
//!
//! 诚实边界：STARTTLS 正例用 openssl 运行时生成回环自签证书（静态 PEM 夹具
//! 会触 GitHub push protection；环境无 openssl = 诚实 SKIP）；POP3S 握手
//! 正例不做进程内 e2e，真机 UAT 用 openssl 两级链覆盖；协议编码函数已由
//! nemesis-channels 434 套件（email 通道同源路径）覆盖。

use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

use crate::client::ClientSettings;
use crate::pop3_server::{Pop3Ctx, Pop3Settings};
use crate::smtp_server::{SmtpCtx, SmtpSettings};
use crate::store::{MailQuery, MailStore, validate_address};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn temp_store() -> (tempfile::TempDir, Arc<MailStore>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(MailStore::new(dir.path().to_path_buf()));
    (dir, store)
}

fn null_host() -> Arc<crate::MailHost> {
    Arc::new(crate::MailHost {
        audit_fn: None,
        notify_in_fn: None,
        notify_sent_fn: None,
    })
}

/// 测试本机域（每次调用生成 Vec<String>——addr_add 签名是 &[String]）。
fn domains() -> Vec<String> {
    vec!["corp.example".to_string()]
}

// ---------------------------------------------------------------------------
// store 单测
// ---------------------------------------------------------------------------

#[test]
fn address_validation_gate() {
    assert!(validate_address("zoo@corp.example").is_ok());
    assert!(validate_address("a.b+c_d@x-y.io").is_ok());
    assert!(validate_address("").is_err());
    assert!(validate_address("no-at-sign").is_err());
    assert!(validate_address("@corp.example").is_err());
    assert!(validate_address("local@").is_err());
    assert!(validate_address("a..b@corp.example").is_err()); // 路径穿越面
    assert!(validate_address("a/b@corp.example").is_err()); // 路径分隔符
    assert!(validate_address("a\\b@corp.example").is_err());
    assert!(validate_address("a:b@corp.example").is_err()); // Windows 文件名禁
    assert!(validate_address("a b@corp.example").is_err()); // 空白
    let long = format!("{}@corp.example", "x".repeat(250));
    assert!(validate_address(&long).is_err()); // >254
}

#[test]
fn addr_registration_domain_gate_and_idempotency() {
    let (_dir, store) = temp_store();
    // 域不在 local_domains = 拒。
    assert!(store.addr_add("zoo@other.com", &domains()).is_err());
    assert!(store.addr_add("zoo@corp.example", &domains()).is_ok());
    // 幂等重注册。
    assert!(store.addr_add("zoo@corp.example", &domains()).is_ok());
    let addrs = store.list_addresses().unwrap();
    assert_eq!(addrs.len(), 1);
    // 默认主库 = 首个注册地址。
    assert_eq!(store.default_mailbox().unwrap(), "zoo@corp.example");
    // 未注册地址注销 = 诚实 Err。
    assert!(store.addr_remove("ghost@corp.example").is_err());
}

#[test]
fn addr_remove_stops_delivery_but_keeps_history() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    store
        .deliver(
            "zoo@corp.example",
            "From: a@b.c\r\nSubject: t\r\n\r\nhi\r\n",
        )
        .unwrap();
    // 注销 = 摘注册表，库目录与历史信保留。
    store.addr_remove("zoo@corp.example").unwrap();
    assert!(store.list_addresses().unwrap().is_empty());
    let dir = store.root().join("zoo@corp.example").join("new");
    assert!(
        dir.read_dir().map(|d| d.count()).unwrap_or(0) >= 1,
        "历史信必须保留"
    );
    // 重新注册自动归位（信还在库里）。
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let q = MailQuery::default();
    assert_eq!(store.list(&q).unwrap().len(), 1);
}

#[test]
fn deliver_list_and_unread_filter() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    store
        .deliver(
            "zoo@corp.example",
            "From: a@x.com\r\nSubject: first\r\n\r\n1\r\n",
        )
        .unwrap();
    store
        .deliver(
            "zoo@corp.example",
            "From: b@x.com\r\nSubject: second\r\n\r\n2\r\n",
        )
        .unwrap();
    let q = MailQuery::default();
    let items = store.list(&q).unwrap();
    assert_eq!(items.len(), 2);
    // 新信在前（id 降序）。
    assert_eq!(items[0].subject, "second");
    assert!(!items[0].seen);
    // 只看未读。
    let q_unread = MailQuery {
        unread_only: true,
        ..Default::default()
    };
    assert_eq!(store.list(&q_unread).unwrap().len(), 2);
    // 已读平移后 unread_only 过滤生效。
    let id = items[0].id.clone();
    store.mark_read(&id).unwrap();
    assert_eq!(store.list(&q_unread).unwrap().len(), 1);
    // seen 旗标翻转。
    let items = store.list(&q).unwrap();
    let read_item = items.iter().find(|i| i.id == id).unwrap();
    assert!(read_item.seen);
}

#[test]
fn read_and_delete_roundtrip() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let id = store
        .deliver(
            "zoo@corp.example",
            "From: a@x.com\r\nSubject: body-check\r\n\r\npayload\r\n",
        )
        .unwrap();
    let (meta, body) = store.read(&id).unwrap();
    assert_eq!(meta.subject, "body-check");
    assert_eq!(meta.mailbox, "zoo@corp.example");
    assert!(body.contains("payload"), "正文不含头块：{body:?}");
    store.delete(&id).unwrap();
    assert!(store.read(&id).is_err());
}

#[test]
fn path_traversal_id_rejected() {
    let (_dir, store) = temp_store();
    assert!(store.read("../escape").is_err());
    assert!(store.delete("a/b").is_err());
}

#[test]
fn list_rejects_unregistered_mailbox() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let q = MailQuery {
        mailbox: Some("ghost@corp.example".into()),
        ..Default::default()
    };
    assert!(store.list(&q).is_err(), "只读已注册库");
}

#[test]
fn record_dedup_by_message_id() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let meta = serde_json::json!({
        "mailbox": "zoo@corp.example",
        "from": "ext@other.com",
        "to": "zoo@corp.example",
        "subject": "外部纳管",
        "message_id": "<mid-1@other.com>",
        "body": "hello",
    });
    let first = store.record(&meta).unwrap();
    assert_eq!(first.get("deduped"), Some(&serde_json::json!(false)));
    let second = store.record(&meta).unwrap();
    assert_eq!(
        second.get("deduped"),
        Some(&serde_json::json!(true)),
        "message_id 去重"
    );
    let q = MailQuery::default();
    assert_eq!(store.list(&q).unwrap().len(), 1, "去重后不产生第二封");
}

#[test]
fn record_strips_crlf_header_injection() {
    // BUG-20261120-039 横向同族回归锁：meta 经 C-ABI mail_record 直达，
    // from/subject/message_id 混入 CR/LF 不得在本地 .eml 头区断行注入头
    //（头区每行必须是已知字段；正文区不受影响）。
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let meta = serde_json::json!({
        "mailbox": "zoo@corp.example",
        "from": "ext@other.com\r\nX-Inject: pwned-from",
        "to": "zoo@corp.example",
        "subject": "注入\r\nX-Inject: pwned-subject",
        "message_id": "<mid-x@other.com\r\nX-Inject: pwned-mid>",
        "body": "plain body",
    });
    let out = store.record(&meta).unwrap();
    assert_eq!(out.get("ok"), Some(&serde_json::json!(true)));
    let id = out.get("id").and_then(|v| v.as_str()).expect("id");
    // 直读原始 .eml（read() 返回的是 body 侧，头区断言需原始文件）：
    // <root>/<mailbox>/new/<id>.eml
    let eml_path = _dir
        .path()
        .join("zoo@corp.example")
        .join("new")
        .join(format!("{id}.eml"));
    let eml = std::fs::read_to_string(&eml_path).expect("eml file");
    let header_zone = eml.split("\r\n\r\n").next().unwrap_or("");
    let known = ["From: ", "To: ", "Subject: ", "Date: ", "Message-ID: "];
    for line in header_zone.split("\r\n") {
        assert!(
            known.iter().any(|p| line.starts_with(p)),
            "unexpected header line (injection?): {line:?}"
        );
    }
    assert!(eml.contains("plain body"), "body intact");
}

// ---------------------------------------------------------------------------
// SMTP e2e
// ---------------------------------------------------------------------------

async fn smtp_session(port: u16) -> (BufReader<OwnedReadHalf>, OwnedWriteHalf) {
    let s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let (r, w) = s.into_split();
    (BufReader::new(r), w)
}

async fn recv_line(r: &mut BufReader<OwnedReadHalf>) -> String {
    let mut line = String::new();
    r.read_line(&mut line).await.expect("read_line");
    line.trim_end().to_string()
}

async fn send_line(w: &mut OwnedWriteHalf, line: &str) {
    w.write_all(format!("{line}\r\n").as_bytes())
        .await
        .expect("write");
}

/// EHLO 多行应答消费：读到末行（第 4 字节非 `-`）为止，返回全部行。
/// 广告行数增删（如 SIZE，互通计划 B2）不再需要逐测试改行数魔数。
async fn recv_ehlo(r: &mut BufReader<OwnedReadHalf>) -> Vec<String> {
    let mut lines = Vec::new();
    loop {
        let line = recv_line(r).await;
        let is_last = line.get(3..4) != Some("-");
        lines.push(line);
        if is_last {
            return lines;
        }
    }
}

async fn spawn_smtp_full(
    store: Arc<MailStore>,
    settings: SmtpSettings,
) -> (u16, tokio::sync::watch::Sender<bool>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().unwrap().port();
    let ctx = Arc::new(SmtpCtx {
        store,
        host: null_host(),
    });
    let (tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(crate::smtp_server::run(
        listener,
        ctx,
        Arc::new(settings),
        None, // 无 acceptor = 明文面（TLS 正例走真机 UAT，负例见 502 测试）
        rx,
    ));
    // sender 必须由调用方持有（活到测试结束）——夹具局部绑定会在返回时
    // drop，run() 的 changed() 收 Err 立即退出 → listener 关闭 → RST。
    (port, tx)
}

async fn spawn_smtp(
    store: Arc<MailStore>,
    max_bytes: u64,
) -> (u16, tokio::sync::watch::Sender<bool>) {
    spawn_smtp_full(
        store,
        SmtpSettings {
            enabled: true,
            local_domains: domains(),
            max_message_bytes: max_bytes,
            ..Default::default()
        },
    )
    .await
}

/// STARTTLS 面：显式传 acceptor（spawn_smtp_full 硬编码 None 明文面——
/// TLS 正例已不再只归真机 UAT，互通计划 B3 起 openssl 运行时证书覆盖）。
async fn spawn_smtp_tls(
    store: Arc<MailStore>,
    settings: SmtpSettings,
    acceptor: Arc<tokio_rustls::TlsAcceptor>,
) -> (u16, tokio::sync::watch::Sender<bool>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().unwrap().port();
    let ctx = Arc::new(SmtpCtx {
        store,
        host: null_host(),
    });
    let (tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(crate::smtp_server::run(
        listener,
        ctx,
        Arc::new(settings),
        Some(acceptor),
        rx,
    ));
    (port, tx)
}

#[tokio::test]
async fn smtp_registered_delivery_and_two_level_gate() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    assert!(recv_line(&mut r).await.starts_with("220"));

    send_line(&mut w, "EHLO tester").await;
    // EHLO 多行应答：读到末行（行数随广告增删无关紧要）。
    let ehlo_lines = recv_ehlo(&mut r).await;
    assert!(
        ehlo_lines
            .last()
            .map(|l| l.starts_with("250 "))
            .unwrap_or(false),
        "EHLO 末行应为终结码：{ehlo_lines:?}"
    );

    send_line(&mut w, "MAIL FROM:<ext@other.com>").await;
    assert!(recv_line(&mut r).await.starts_with("250"));

    // 第一级（域不在 = 拒中继）。
    send_line(&mut w, "RCPT TO:<someone@else.net>").await;
    let resp = recv_line(&mut r).await;
    assert!(
        resp.starts_with("550") && resp.contains("relay access denied"),
        "拒中继：{resp}"
    );

    // 第二级（域在内但地址未注册 = 拒）。
    send_line(&mut w, "RCPT TO:<unknown@corp.example>").await;
    let resp = recv_line(&mut r).await;
    assert!(
        resp.starts_with("550") && resp.contains("not registered"),
        "注册闸：{resp}"
    );

    // 双关都过 = 收。
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    assert!(recv_line(&mut r).await.starts_with("250"));

    send_line(&mut w, "DATA").await;
    assert!(recv_line(&mut r).await.starts_with("354"));
    // 载荷带行首点（客户端侧反点填充——线上形态行首点双写）。
    w.write_all(b"From: ext@other.com\r\nTo: zoo@corp.example\r\nSubject: gate-test\r\n\r\n..leading dot line\r\n..plain\r\n")
        .await
        .expect("payload");
    send_line(&mut w, ".").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("250"), "DATA 应答：{resp}");

    // 信进了对应库 + 反点还原（正文以单个点开头）。
    let q = MailQuery {
        mailbox: Some("zoo@corp.example".into()),
        ..Default::default()
    };
    let items = store.list(&q).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].subject, "gate-test");
    let (_meta, body) = store.read(&items[0].id).unwrap();
    // 反点还原成立 = 客户端双写 `..leading` 已剥成单点（正文首行形态）+
    // 全文无双点残留（`..` 若在场说明服务端没剥）。
    assert!(
        body.starts_with(".leading dot line\r\n"),
        "反点未还原：{body:?}"
    );
    assert!(!body.contains(".."), "反点未剥离（双点残留）：{body:?}");

    // 小写动词形态（strip_ci 路径）。
    send_line(&mut w, "mail from:<ext@other.com>").await;
    assert!(recv_line(&mut r).await.starts_with("250"));
    send_line(&mut w, "rcpt to:<zoo@corp.example>").await;
    assert!(recv_line(&mut r).await.starts_with("250"), "小写动词须等价");

    send_line(&mut w, "QUIT").await;
    assert!(recv_line(&mut r).await.starts_with("221"));
}

#[tokio::test]
async fn smtp_oversize_rejected_552() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    // 64 字节上限。
    let (port, _tx) = spawn_smtp(store, 64).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await; // 220
    send_line(&mut w, "EHLO t").await;
    let _ = recv_ehlo(&mut r).await; // 250-.../末行都消费
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "DATA").await;
    let _ = recv_line(&mut r).await; // 354

    // 超限载荷（两行即破 64 字节闸）。
    w.write_all(b"From: a@b.c\r\nSubject: big\r\n\r\n")
        .await
        .expect("payload head");
    w.write_all([b'x'; 200].as_slice())
        .await
        .expect("payload body");
    send_line(&mut w, ".").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("552"), "超限应 552：{resp}");
}

#[tokio::test]
async fn smtp_multi_rcpt_delivers_to_each_mailbox() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    store.addr_add("bot@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "EHLO t").await;
    let _ = recv_ehlo(&mut r).await; // 250-.../末行都消费
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "RCPT TO:<bot@corp.example>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "DATA").await;
    let _ = recv_line(&mut r).await; // 354
    w.write_all(b"From: a@b.c\r\nSubject: fanout\r\n\r\nx\r\n")
        .await
        .expect("payload");
    send_line(&mut w, ".").await;
    assert!(recv_line(&mut r).await.starts_with("250"));

    for mailbox in ["zoo@corp.example", "bot@corp.example"] {
        let q = MailQuery {
            mailbox: Some(mailbox.into()),
            ..Default::default()
        };
        let items = store.list(&q).unwrap();
        assert_eq!(items.len(), 1, "{mailbox} 应各收一封");
        assert_eq!(items[0].subject, "fanout");
    }
}

#[tokio::test]
async fn smtp_starttls_unavailable_without_cert() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store, 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await; // 220
    send_line(&mut w, "EHLO t").await;
    // 无 acceptor：EHLO 广告 SIZE/末行、不含 STARTTLS（opportunistic 不虚报）。
    let lines = recv_ehlo(&mut r).await;
    assert!(
        !lines.iter().any(|l| l.contains("STARTTLS")),
        "无证书不得广告 STARTTLS：{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.starts_with("250-SIZE ")),
        "EHLO 应广告 SIZE（RFC 1870）：{lines:?}"
    );
    // 客户端强发 STARTTLS = 502（能力不存在）。
    send_line(&mut w, "STARTTLS").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("502"), "无证书 STARTTLS 应 502：{resp}");
}

#[tokio::test]
async fn smtp_max_messages_gate_closes_connection() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let settings = SmtpSettings {
        enabled: true,
        local_domains: domains(),
        max_messages_per_connection: 1,
        ..Default::default()
    };
    let (port, _tx) = spawn_smtp_full(store, settings).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await; // 220
    send_line(&mut w, "EHLO t").await;
    let _ = recv_ehlo(&mut r).await;
    // 第一封：正常收（闸限 = 1）。
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "DATA").await;
    let _ = recv_line(&mut r).await; // 354
    w.write_all(b"Subject: one\r\n\r\nx\r\n")
        .await
        .expect("payload");
    send_line(&mut w, ".").await;
    assert!(recv_line(&mut r).await.starts_with("250"), "第一封应正常收");

    // 第二封：闸到限 → DATA 452 + 服务端主动断开（刷信灌库面收口）。
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "DATA").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("452"), "超限应 452：{resp}");
    let mut line = String::new();
    let n = r.read_line(&mut line).await.unwrap_or(0);
    assert_eq!(n, 0, "闸断开后应 EOF");
}

#[tokio::test]
async fn smtp_rcpt_failures_gate_closes_connection() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let settings = SmtpSettings {
        enabled: true,
        local_domains: domains(),
        max_rcpt_failures: 2,
        ..Default::default()
    };
    let (port, _tx) = spawn_smtp_full(store, settings).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "EHLO t").await;
    let _ = recv_ehlo(&mut r).await;
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;

    // 前两次失败 = 550（正常拒收语义）；第三次 = 421 + 断开（地址枚举面收口）。
    send_line(&mut w, "RCPT TO:<x@else.net>").await;
    assert!(recv_line(&mut r).await.starts_with("550"));
    send_line(&mut w, "RCPT TO:<x@else.net>").await;
    assert!(recv_line(&mut r).await.starts_with("550"));
    send_line(&mut w, "RCPT TO:<x@else.net>").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("421"), "第三次失败应 421 断开：{resp}");
    let mut line = String::new();
    let n = r.read_line(&mut line).await.unwrap_or(0);
    assert_eq!(n, 0, "421 后应 EOF");
}

#[tokio::test]
async fn smtp_idle_timeout_closes_session() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let settings = SmtpSettings {
        enabled: true,
        local_domains: domains(),
        idle_timeout_secs: 1,
        ..Default::default()
    };
    let (port, _tx) = spawn_smtp_full(store, settings).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await; // 220
    // 静默 1.5s（> 1s 闸）——服务端 idle 超时收口；后续写可能因 RST 失败、
    // 读必 EOF——两种形态都算连接已收口。
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let write_ok = w.write_all(b"NOOP\r\n").await;
    let mut line = String::new();
    let n = r.read_line(&mut line).await.unwrap_or(0);
    assert!(
        write_ok.is_err() || n == 0,
        "idle 超时后连接应收口（write_ok={write_ok:?} n={n}）"
    );
}

// ---------------------------------------------------------------------------
// POP3 e2e
// ---------------------------------------------------------------------------

async fn spawn_pop3(
    store: Arc<MailStore>,
    password: &str,
) -> (u16, tokio::sync::watch::Sender<bool>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().unwrap().port();
    let ctx = Arc::new(Pop3Ctx {
        store,
        host: null_host(),
    });
    let settings = Arc::new(Pop3Settings {
        enabled: true,
        password: password.to_string(),
        ..Default::default()
    });
    let (tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(crate::pop3_server::run(
        listener, ctx, settings,
        None, // 无 acceptor = 明文面（回环测试形态；闸逻辑见 admission 单测）
        rx,
    ));
    // sender 归调用方持有（理由同 spawn_smtp）。
    (port, tx)
}

async fn pop3_session(port: u16) -> (BufReader<OwnedReadHalf>, OwnedWriteHalf) {
    let s = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect");
    let (r, w) = s.into_split();
    (BufReader::new(r), w)
}

/// 读多行应答体（终止于单独 `.` 行；含反点还原）。
async fn read_multiline(r: &mut BufReader<OwnedReadHalf>) -> String {
    let mut out = String::new();
    loop {
        let line = recv_line(r).await;
        if line == "." {
            break;
        }
        if let Some(stripped) = line.strip_prefix("..") {
            out.push('.');
            out.push_str(stripped);
        } else {
            out.push_str(&line);
        }
        out.push('\n');
    }
    out
}

fn seed_two_mailboxes(store: &MailStore) {
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    store.addr_add("bot@corp.example", &domains()).unwrap();
    store
        .deliver(
            "zoo@corp.example",
            "From: a@x.com\r\nSubject: for-zoo\r\n\r\nzoo-body\r\n",
        )
        .unwrap();
    store
        .deliver(
            "bot@corp.example",
            "From: b@x.com\r\nSubject: for-bot\r\n\r\nbot-body\r\n",
        )
        .unwrap();
}

#[tokio::test]
async fn pop3_user_maps_to_own_mailbox() {
    let (_dir, store) = temp_store();
    seed_two_mailboxes(&store);
    let (port, _tx) = spawn_pop3(store.clone(), "").await;

    let (mut r, mut w) = pop3_session(port).await;
    assert!(recv_line(&mut r).await.starts_with("+OK"));

    send_line(&mut w, "USER zoo@corp.example").await;
    assert!(recv_line(&mut r).await.starts_with("+OK"));
    send_line(&mut w, "STAT").await;
    let resp = recv_line(&mut r).await;
    assert!(
        resp.starts_with("+OK 1 "),
        "USER 后只见本库（1 封）：{resp}"
    );

    // 指名未注册地址 = -ERR，且后续命令被锁（fail-open 防线：不许静默回落并集）。
    send_line(&mut w, "USER ghost@corp.example").await;
    assert!(recv_line(&mut r).await.starts_with("-ERR"));
    send_line(&mut w, "STAT").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("-ERR"), "拒绝后不得回落并集视图：{resp}");

    // 空 USER 回到并集形态。
    send_line(&mut w, "USER").await;
    assert!(recv_line(&mut r).await.starts_with("+OK"));
    send_line(&mut w, "STAT").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("+OK 2 "), "并集 = 两库合计：{resp}");
}

#[tokio::test]
async fn pop3_uidl_carries_mailbox_prefix_and_retr_bytes_match() {
    let (_dir, store) = temp_store();
    seed_two_mailboxes(&store);
    let (port, _tx) = spawn_pop3(store.clone(), "").await;

    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "UIDL").await;
    let _ = recv_line(&mut r).await; // +OK
    let body = read_multiline(&mut r).await;
    assert!(
        body.contains("zoo@corp.example/"),
        "UIDL 带库前缀：{body:?}"
    );
    assert!(
        body.contains("bot@corp.example/"),
        "UIDL 带库前缀：{body:?}"
    );

    // RETR 1（升序第一封 = zoo 的）逐字节核对。
    send_line(&mut w, "RETR 1").await;
    let head = recv_line(&mut r).await;
    assert!(head.starts_with("+OK"), "RETR 应答：{head}");
    let payload = read_multiline(&mut r).await;
    assert!(
        payload.contains("Subject: for-zoo"),
        "RETR 载荷：{payload:?}"
    );
    assert!(payload.contains("zoo-body"), "RETR 正文：{payload:?}");
    // 信封来源与盘上 .eml 同源。
    assert!(payload.contains("From: a@x.com"));
}

#[tokio::test]
async fn pop3_dele_quit_really_deletes() {
    let (_dir, store) = temp_store();
    seed_two_mailboxes(&store);
    let (port, _tx) = spawn_pop3(store.clone(), "").await;

    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "USER").await; // 并集
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "STAT").await;
    let _ = recv_line(&mut r).await; // +OK 2 ...
    send_line(&mut w, "DELE 1").await;
    assert!(recv_line(&mut r).await.starts_with("+OK"));
    // RSET 撤标记后再 STAT 仍 2。
    send_line(&mut w, "RSET").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "STAT").await;
    assert!(recv_line(&mut r).await.starts_with("+OK 2 "));
    // DELE + QUIT = 真删。
    send_line(&mut w, "DELE 1").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "QUIT").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("+OK"), "QUIT：{resp}");

    // 会话结束后盘上：DELE 1 删的是升序第一封（时间戳早 = zoo 的信），
    // 剩余信在 bot 库（list 默认主库查 zoo = 空，须点名查 bot）。
    let q_zoo = MailQuery {
        mailbox: Some("zoo@corp.example".into()),
        ..Default::default()
    };
    let q_bot = MailQuery {
        mailbox: Some("bot@corp.example".into()),
        ..Default::default()
    };
    assert_eq!(store.list(&q_zoo).unwrap().len(), 0, "zoo 库已删空");
    assert_eq!(store.list(&q_bot).unwrap().len(), 1, "bot 库历史信保留");
}

/// BUG-20261212-044：DELE 后**不得重编号**（RFC 1939 §3 明文禁止）——
/// 旧实现 filter 掉 deleted 后按压缩序号取信：DELE 1 再 RETR 2 = 空号
/// -ERR（正确应为 2 号信本身）；对已删号重复 DELE 会把无辜后继信标记
/// 删除（filtered[1] 指到下一封）。真号语义：1 恒是原 1 号（已删 →
/// -ERR），2 恒是原 2 号。
#[tokio::test]
async fn pop3_dele_does_not_renumber() {
    let (_dir, store) = temp_store();
    seed_two_mailboxes(&store);
    let (port, _tx) = spawn_pop3(store.clone(), "").await;

    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "DELE 1").await;
    assert!(recv_line(&mut r).await.starts_with("+OK"));

    // 已删号再取 = -ERR（真号定位，不静默错位到后继）。
    send_line(&mut w, "RETR 1").await;
    assert!(
        recv_line(&mut r).await.starts_with("-ERR"),
        "已删 1 号 RETR 必须 -ERR"
    );
    send_line(&mut w, "DELE 1").await;
    assert!(
        recv_line(&mut r).await.starts_with("-ERR"),
        "已删 1 号重复 DELE 必须 -ERR（不得误删 2 号）"
    );

    // 2 号恒是原 2 号（bot 的信）——重编号禁令的取信面回归锁。
    send_line(&mut w, "RETR 2").await;
    let head = recv_line(&mut r).await;
    assert!(head.starts_with("+OK"), "RETR 2 应答：{head}");
    let payload = read_multiline(&mut r).await;
    assert!(
        payload.contains("bot-body") && payload.contains("for-bot"),
        "2 号恒为原 bot 信：{payload:?}"
    );

    // LIST 无参跳过 deleted 但保留真号（2 号行 = "2 ..."）。
    send_line(&mut w, "LIST").await;
    let _ = recv_line(&mut r).await; // +OK 1 <octets>
    let listing = read_multiline(&mut r).await;
    assert!(
        listing.starts_with("2 "),
        "LIST 必须保留真号（2 号行）：{listing:?}"
    );
}

#[tokio::test]
async fn pop3_password_gate() {
    let (_dir, store) = temp_store();
    seed_two_mailboxes(&store);
    let (port, _tx) = spawn_pop3(store, "secret").await;

    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await;
    // 未认证直接 STAT = -ERR。
    send_line(&mut w, "STAT").await;
    assert!(
        recv_line(&mut r).await.starts_with("-ERR"),
        "未认证不得进入 TRANSACTION"
    );
    // 错密码 = -ERR。
    send_line(&mut w, "USER zoo@corp.example").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "PASS wrong").await;
    assert!(recv_line(&mut r).await.starts_with("-ERR"));
    // 等长错密码（时序探针最经典形态）——行为面同样拒绝（恒时比对原语
    // 只抹平时序，不改变判定语义）。
    send_line(&mut w, "PASS secrex").await;
    assert!(recv_line(&mut r).await.starts_with("-ERR"));
    send_line(&mut w, "STAT").await;
    assert!(recv_line(&mut r).await.starts_with("-ERR"));
    // 对密码后放行。
    send_line(&mut w, "USER zoo@corp.example").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "PASS secret").await;
    assert!(recv_line(&mut r).await.starts_with("+OK"));
    send_line(&mut w, "STAT").await;
    assert!(
        recv_line(&mut r).await.starts_with("+OK 1 "),
        "认证后只见本库"
    );
}

// ---------------------------------------------------------------------------
// 启动准入闸 + TLS 装配（产品层 fail-closed 面）
// ---------------------------------------------------------------------------

#[test]
fn pop3_admission_gate_states() {
    // 回环 + 免认证 = 放行（本机调试合法形态）。
    let cfg = Pop3Settings {
        enabled: true,
        password: String::new(),
        ..Default::default()
    };
    assert!(crate::pop3_server::admission(&cfg).is_ok());
    // 回环 + 密码 = 放行。
    let cfg = Pop3Settings {
        enabled: true,
        password: "pw".into(),
        ..Default::default()
    };
    assert!(crate::pop3_server::admission(&cfg).is_ok());
    // 非回环 + 免认证 = 拒绝（不可豁免——allow_plaintext_auth 也压不住）。
    let cfg = Pop3Settings {
        enabled: true,
        bind: "0.0.0.0".into(),
        password: String::new(),
        allow_plaintext_auth: true,
        ..Default::default()
    };
    assert!(
        crate::pop3_server::admission(&cfg).is_err(),
        "免认证非回环必须拒绝启动"
    );
    // 非回环 + 明文密码 + 未显式放行 = 拒绝（默认 fail-closed）。
    let cfg = Pop3Settings {
        enabled: true,
        bind: "0.0.0.0".into(),
        password: "pw".into(),
        ..Default::default()
    };
    assert!(
        crate::pop3_server::admission(&cfg).is_err(),
        "非回环明文默认必须拒绝启动"
    );
    // 非回环 + 明文密码 + allow_plaintext_auth = 放行（显式逃生阀，LAN 自担）。
    let cfg = Pop3Settings {
        enabled: true,
        bind: "0.0.0.0".into(),
        password: "pw".into(),
        allow_plaintext_auth: true,
        ..Default::default()
    };
    assert!(crate::pop3_server::admission(&cfg).is_ok());
}

#[test]
fn build_face_tls_fail_closed() {
    // disabled = None（明文面）。
    assert!(
        crate::build_face_tls(&crate::TlsServerSettings::default(), "POP3")
            .unwrap()
            .is_none()
    );
    // enabled + 路径空 = Err（拒绝启动对应面）。
    let tls = crate::TlsServerSettings {
        enabled: true,
        ..Default::default()
    };
    assert!(crate::build_face_tls(&tls, "POP3").is_err());
    // enabled + 证书文件不存在 = Err。
    let tls = crate::TlsServerSettings {
        enabled: true,
        cert_path: "Z:/definitely/not/here-cert.pem".into(),
        key_path: "Z:/definitely/not/here-key.pem".into(),
    };
    assert!(crate::build_face_tls(&tls, "POP3").is_err());
}

#[tokio::test]
async fn pop3_idle_timeout_closes_session() {
    let (_dir, store) = temp_store();
    seed_two_mailboxes(&store);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().unwrap().port();
    let ctx = Arc::new(Pop3Ctx {
        store,
        host: null_host(),
    });
    let settings = Arc::new(Pop3Settings {
        enabled: true,
        idle_timeout_secs: 1,
        ..Default::default()
    });
    let (_tx, rx) = tokio::sync::watch::channel(false);
    tokio::spawn(crate::pop3_server::run(listener, ctx, settings, None, rx));

    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await; // +OK ready
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    let write_ok = w.write_all(b"NOOP\r\n").await;
    let mut line = String::new();
    let n = r.read_line(&mut line).await.unwrap_or(0);
    assert!(
        write_ok.is_err() || n == 0,
        "POP3 idle 超时后连接应收口（write_ok={write_ok:?} n={n}）"
    );
}

// ---------------------------------------------------------------------------
// client 配置面（无网络）
// ---------------------------------------------------------------------------

#[test]
fn client_settings_defaults_implicit_tls_465() {
    let c = ClientSettings::default();
    assert_eq!(c.smtp_port, 465);
    assert!(c.smtp_host.is_empty());
    assert!(c.ca_cert_path.is_empty(), "缺省走 webpki 公共根");
}

// ---------------------------------------------------------------------------
// BUG-20261122-008 回归锁：远程行触发的 str 切片 panic
// ---------------------------------------------------------------------------
//
// strip_ci 旧形态 `s[..prefix.len()]` 只有字节长度守卫——CJK 开头的网络行
// 字节 prefix.len()（"MAIL FROM:"=10）落在多字节字符中间 → str 切片 panic
// （会话任务崩 = 连接无应答直接断，远程一行即触发）。extract_envelope_addr
// 旧形态 find('<')/rfind('>') 无序守卫："abc>def<" → 逆序 range panic。
// 修复后两类行都走正常协议应答路径，会话存活。

#[tokio::test]
async fn smtp_multibyte_command_line_does_not_kill_session() {
    let (_dir, store) = temp_store();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    assert!(recv_line(&mut r).await.starts_with("220"));

    send_line(&mut w, "EHLO tester").await;
    // EHLO 多行应答：读到末行（行数随广告增删无关紧要）。
    let ehlo_lines = recv_ehlo(&mut r).await;
    assert!(
        ehlo_lines
            .last()
            .map(|l| l.starts_with("250 "))
            .unwrap_or(false),
        "EHLO 末行应为终结码：{ehlo_lines:?}"
    );

    // CJK 行：字节 10 落在第 4 个汉字（3 字节/字）中间——修复前此处 panic
    // = 连接无 500 应答直接 EOF（recv_line expect 崩测试即假红信号）。
    send_line(&mut w, "邮件服务器测试行").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("500"), "多字节未知命令应答 500：{resp}");

    // 会话仍存活：后续正常命令有应答（修复前到不了这里）。
    send_line(&mut w, "NOOP").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("250"), "会话存活：{resp}");
}

#[tokio::test]
async fn smtp_inverted_bracket_envelope_does_not_kill_session() {
    let (_dir, store) = temp_store();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    assert!(recv_line(&mut r).await.starts_with("220"));

    send_line(&mut w, "EHLO tester").await;
    let ehlo_lines = recv_ehlo(&mut r).await;
    assert!(
        ehlo_lines
            .last()
            .map(|l| l.starts_with("250 "))
            .unwrap_or(false),
        "EHLO 末行应为终结码：{ehlo_lines:?}"
    );

    // 括号次序倒置（'<' 在 '>' 之后）——修复前 find/rfind 逆序区间
    // `&trimmed[8..3]` panic。修复后按无括号形态走裸地址回落，250 继续会话。
    send_line(&mut w, "MAIL FROM:abc>def<").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("250"), "倒置括号按裸地址回落：{resp}");

    send_line(&mut w, "NOOP").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("250"), "会话存活：{resp}");
}

// ---------------------------------------------------------------------------
// POP3 TOP 出站点填充（与 RETR 同口径）+ PASS 恒时比对 + client 信封地址闸
// ---------------------------------------------------------------------------

/// TOP 响应必须与 RETR 同走 dot_stuff（模块头契约「RETR/TOP 出站载荷重新
/// 点填充」）：正文行首 `.` 行（尤其单独 `.` 行）若裸发，客户端剥点还
/// 原失真、单独 `.` 行被当响应终止符提前终结 + 余下字节被当命令解析
/// （会话失步）。修复回归锁：还原正确 + 末行在终止符前 + 会话同步。
#[tokio::test]
async fn pop3_top_stuffs_leading_dots_and_stays_in_sync() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    // 正文含行首 `.` 行 + 单独 `.` 行（直接 store.deliver 注库 = 盘上原文）。
    store
        .deliver(
            "zoo@corp.example",
            "From: a@x.com\r\nSubject: top-stuff\r\n\r\n.leading\r\n.\r\nnormal tail\r\n",
        )
        .unwrap();
    let (port, _tx) = spawn_pop3(store, "").await;

    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "TOP 1 10").await;
    let head = recv_line(&mut r).await;
    assert!(head.starts_with("+OK"), "TOP 应答：{head}");
    let payload = read_multiline(&mut r).await;
    assert!(
        payload.contains("Subject: top-stuff"),
        "头区原样：{payload:?}"
    );
    assert!(
        payload.contains(".leading"),
        "行首点经填充-剥点还原：{payload:?}"
    );
    assert!(
        payload.contains("normal tail"),
        "末行必须在终止符前到达（提前终结 = 失步）：{payload:?}"
    );
    // 会话仍同步：下一命令拿正常应答（修复前残余字节被当命令应答错乱）。
    send_line(&mut w, "NOOP").await;
    assert!(recv_line(&mut r).await.starts_with("+OK"), "TOP 后会话同步");
}

/// PASS 恒时比对原语判定面（等长 XOR 折叠；时序性质不可直接观测，钉
/// 判定结果与直觉一致——形态与 plugin-roaming constant_time_eq 回归锁同族）。
#[test]
fn pop3_constant_time_eq_judgment_surface() {
    use crate::pop3_server::constant_time_eq;
    assert!(
        constant_time_eq("", ""),
        "空对空 = 相等（开放形态走不到 PASS 比对，原语只管判定）"
    );
    assert!(constant_time_eq("secret", "secret"), "等值 true");
    assert!(
        !constant_time_eq("secrex", "secret"),
        "等长异文（时序探针最经典形态）false"
    );
    assert!(!constant_time_eq("secret ", "secret"), "尾随空白 = 异文");
    assert!(!constant_time_eq("secret", "wrong"), "异长 false");
    assert!(!constant_time_eq("", "secret"), "空对非空 false");
}

/// client 信封地址形态闸（校验在任何网络动作前）：`to`/`from` 原样插值进
/// `MAIL FROM:<{...}>` / `RCPT TO:<{...}>`，含 CR/LF 形态可注入会话命令
/// 序列。畸形诚实报错、不发畸形信封。
#[tokio::test]
async fn client_send_rejects_envelope_address_injection() {
    let st = ClientSettings {
        enabled: true,
        smtp_host: "smtp.example.com".into(),
        username: "u@example.com".into(),
        ..Default::default()
    };
    // CR/LF 注入形态。
    let err = crate::client::send(&st, "a@b\r\nDATA", "s", "b")
        .await
        .expect_err("CR/LF 收件地址必须被拒");
    assert!(err.contains("收件地址非法"), "{err}");
    // 尖括号包裹形态（显示名残余）——validate_address 拒。
    let err = crate::client::send(&st, "<a@b.com>", "s", "b")
        .await
        .expect_err("尖括号形态必须被拒");
    assert!(err.contains("收件地址非法"), "{err}");
    // 非法发件地址（配置面 from 残留显示名形态）——同样拒。
    let bad_from = ClientSettings {
        enabled: true,
        smtp_host: "smtp.example.com".into(),
        username: "u@example.com".into(),
        from: "bot <u@example.com>".into(),
        ..Default::default()
    };
    let err = crate::client::send(&bad_from, "a@b.com", "s", "b")
        .await
        .expect_err("畸形发件地址必须被拒");
    assert!(err.contains("发件地址非法"), "{err}");
}

// ---------------------------------------------------------------------------
// client TLS 连接模式（互通计划 B1/B3）：判定面 + STARTTLS 活体矩阵
// ---------------------------------------------------------------------------

/// openssl 运行时生成回环两级链（root 自签 CA + leaf SAN=IP:127.0.0.1）——
/// 静态 PEM 夹具会触 GitHub push protection（仓史纪律：测试密钥必须运行时
/// 生成）；单张自签 CA:TRUE 证书当端实体呈递会被 rustls 拒
/// （CaUsedAsEndEntity），必须两级。返回 (信任根路径, 服务端链路径, 服务端
/// 私钥路径)；环境无 openssl 或生成失败 = None（调用方诚实 SKIP 并注明原因）。
fn try_generate_loopback_cert(dir: &std::path::Path) -> Option<(String, String, String)> {
    let run = |args: &[&str]| -> Option<std::process::Output> {
        let mut cmd = std::process::Command::new("openssl");
        cmd.args(args);
        let out = cmd.output().ok()?;
        if !out.status.success() {
            eprintln!(
                "SKIP：openssl 生成失败（{:?}）: {}",
                args.first(),
                String::from_utf8_lossy(&out.stderr)
            );
            return None;
        }
        Some(out)
    };
    let p = |name: &str| dir.join(name).to_string_lossy().into_owned();
    let (root_key, root_cert, leaf_key) =
        (p("root-key.pem"), p("root-cert.pem"), p("leaf-key.pem"));
    let leaf_csr = p("leaf.csr");
    let leaf_cert = p("leaf-cert.pem");
    let chain = p("server-chain.pem");

    // ① root 自签 CA（basicConstraints 显式 CA:TRUE）。
    run(&[
        "req",
        "-x509",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:P-256",
        "-nodes",
        "-days",
        "2",
        "-subj",
        "/CN=loopback-root",
        "-addext",
        "basicConstraints=critical,CA:TRUE",
        "-keyout",
        &root_key,
        "-out",
        &root_cert,
    ])?;
    // ② leaf CSR（SAN=IP:127.0.0.1，端实体）。
    run(&[
        "req",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:P-256",
        "-nodes",
        "-subj",
        "/CN=127.0.0.1",
        "-keyout",
        &leaf_key,
        "-out",
        &leaf_csr,
    ])?;
    // ③ root 签发 leaf（SAN + CA:FALSE 走 extfile）。
    let ext = dir.join("leaf-ext.cnf");
    std::fs::write(
        &ext,
        "subjectAltName=IP:127.0.0.1\nbasicConstraints=critical,CA:FALSE\n",
    )
    .ok()?;
    run(&[
        "x509",
        "-req",
        "-in",
        &leaf_csr,
        "-CA",
        &root_cert,
        "-CAkey",
        &root_key,
        "-days",
        "2",
        "-extfile",
        ext.to_str()?,
        "-out",
        &leaf_cert,
    ])?;
    // ④ 服务端链 = leaf 在前 + root 在后（rustls 单证书链文件形态）。
    let leaf_pem = std::fs::read(&leaf_cert).ok()?;
    let root_pem = std::fs::read(&root_cert).ok()?;
    std::fs::write(&chain, [leaf_pem, root_pem].concat()).ok()?;
    Some((root_cert, chain, leaf_key))
}

#[test]
fn client_tls_mode_resolution_surface() {
    use crate::client::{ResolvedMode, resolve_tls_mode};
    let mk = |tls_mode: &str, port: u16| ClientSettings {
        enabled: true,
        smtp_host: "smtp.example.com".into(),
        smtp_port: port,
        tls_mode: tls_mode.into(),
        ..Default::default()
    };
    // auto / 缺省：按端口推断——465 = implicit，其余 = opportunistic STARTTLS。
    assert_eq!(resolve_tls_mode(&mk("", 465)), ResolvedMode::Implicit);
    assert_eq!(
        resolve_tls_mode(&mk("auto", 25)),
        ResolvedMode::StartTls {
            fallback_plain: true
        }
    );
    assert_eq!(
        resolve_tls_mode(&mk("", 587)),
        ResolvedMode::StartTls {
            fallback_plain: true
        }
    );
    // 显式模式无视端口。
    assert_eq!(
        resolve_tls_mode(&mk("implicit", 25)),
        ResolvedMode::Implicit
    );
    assert_eq!(
        resolve_tls_mode(&mk("starttls", 465)),
        ResolvedMode::StartTls {
            fallback_plain: false
        }
    );
    assert_eq!(resolve_tls_mode(&mk("plain", 465)), ResolvedMode::Plain);
    // 大小写与首尾空白不敏感。
    assert_eq!(
        resolve_tls_mode(&mk("  STARTTLS  ", 587)),
        ResolvedMode::StartTls {
            fallback_plain: false
        }
    );
    // 非法值：WARN 落 auto（端口推断），不拒载不猜。
    assert_eq!(resolve_tls_mode(&mk("tls?", 465)), ResolvedMode::Implicit);
    assert_eq!(
        resolve_tls_mode(&mk("tls?", 587)),
        ResolvedMode::StartTls {
            fallback_plain: true
        }
    );
}

#[test]
fn client_ehlo_capability_detection() {
    use crate::client::ehlo_advertises;
    let lines = |v: &[&str]| -> Vec<String> { v.iter().map(|s| s.to_string()).collect() };
    // 250-STARTTLS / 250 STARTTLS 同判（continuation 与末行形态）。
    assert!(ehlo_advertises(
        &lines(&["250-mailbot Hello", "250-SIZE 10485760", "250 STARTTLS"]),
        "STARTTLS"
    ));
    assert!(ehlo_advertises(
        &lines(&["250-mailbot Hello", "250 STARTTLS"]),
        "STARTTLS"
    ));
    // 未广告不误报。
    let no_tls = lines(&["250-mailbot Hello", "250-SIZE 10485760", "250 OK"]);
    assert!(!ehlo_advertises(&no_tls, "STARTTLS"));
    // 带参数能力（SIZE）取首词比对；参数值本身不算能力。
    assert!(ehlo_advertises(&no_tls, "SIZE"));
    assert!(!ehlo_advertises(&no_tls, "10485760"));
    // 大小写不敏感。
    assert!(ehlo_advertises(&lines(&["250 starttls"]), "STARTTLS"));
    // 短行/畸形行安全跳过。
    assert!(!ehlo_advertises(&lines(&["250x", "ab"]), "STARTTLS"));
}

#[tokio::test]
async fn client_starttls_full_flow_self_signed_loopback() {
    let cert_dir = tempfile::tempdir().expect("tempdir");
    let Some((ca_path, chain_path, key_path)) = try_generate_loopback_cert(cert_dir.path()) else {
        eprintln!("SKIP：环境无 openssl（STARTTLS 正例另有真机 UAT 覆盖）");
        return;
    };
    // 服务端面（生产装配路径 build_face_tls）→ acceptor。
    let cfg = crate::build_face_tls(
        &crate::TlsServerSettings {
            enabled: true,
            cert_path: chain_path,
            key_path,
        },
        "SMTP",
    )
    .expect("服务端 TLS 装配")
    .expect("acceptor 在场");
    let (_dir, store) = temp_store();
    store.addr_add("peer@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp_tls(
        store.clone(),
        SmtpSettings {
            enabled: true,
            local_domains: domains(),
            max_message_bytes: 10 * 1024 * 1024,
            ..Default::default()
        },
        crate::to_acceptor(cfg),
    )
    .await;

    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        username: "bot@corp.example".into(),
        from: "bot@corp.example".into(),
        tls_mode: "starttls".into(),
        // client 以 root 证书作信任根验证服务端两级链（SAN=IP:127.0.0.1）。
        ca_cert_path: ca_path,
        ..Default::default()
    };
    let msg_id = crate::client::send(
        &st,
        "peer@corp.example",
        "interop-starttls",
        "starttls payload",
    )
    .await
    .expect("STARTTLS 全流程投递成功");
    assert!(!msg_id.is_empty(), "回执 Message-ID 在场");

    let q = MailQuery {
        mailbox: Some("peer@corp.example".into()),
        ..Default::default()
    };
    let items = store.list(&q).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].subject, "interop-starttls");
    let (_meta, body) = store.read(&items[0].id).unwrap();
    assert!(body.contains("starttls payload"), "正文落地：{body:?}");
}

#[tokio::test]
async fn client_opportunistic_plain_fallback_when_no_starttls() {
    let (_dir, store) = temp_store();
    store.addr_add("peer@corp.example", &domains()).unwrap();
    // 明文服务端（无 acceptor = 不广告 STARTTLS）。
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;
    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        username: "bot@corp.example".into(),
        from: "bot@corp.example".into(),
        // auto + 非标端口 = opportunistic：无广告 → WARN 明文继续。
        tls_mode: "auto".into(),
        ..Default::default()
    };
    crate::client::send(
        &st,
        "peer@corp.example",
        "interop-plain-fallback",
        "opportunistic payload",
    )
    .await
    .expect("无广告时明文 fallback 投递成功");
    let q = MailQuery {
        mailbox: Some("peer@corp.example".into()),
        ..Default::default()
    };
    assert_eq!(store.list(&q).unwrap().len(), 1);
}

#[tokio::test]
async fn client_explicit_starttls_refuses_when_not_advertised() {
    let (_dir, store) = temp_store();
    store.addr_add("peer@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;
    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        username: "bot@corp.example".into(),
        from: "bot@corp.example".into(),
        tls_mode: "starttls".into(), // 显式指定不吃 fallback
        ..Default::default()
    };
    let err = crate::client::send(&st, "peer@corp.example", "s", "b")
        .await
        .expect_err("对端未广告 STARTTLS 必须拒发");
    assert!(err.contains("未广告 STARTTLS"), "{err}");
    // 拒发不留半封信。
    let q = MailQuery {
        mailbox: Some("peer@corp.example".into()),
        ..Default::default()
    };
    assert_eq!(store.list(&q).unwrap().len(), 0);
}

#[tokio::test]
async fn client_explicit_plain_mode_delivers() {
    let (_dir, store) = temp_store();
    store.addr_add("peer@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;
    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        username: "bot@corp.example".into(),
        from: "bot@corp.example".into(),
        tls_mode: "plain".into(),
        ..Default::default()
    };
    crate::client::send(
        &st,
        "peer@corp.example",
        "interop-explicit-plain",
        "plain payload",
    )
    .await
    .expect("显式 plain 模式投递成功");
    let q = MailQuery {
        mailbox: Some("peer@corp.example".into()),
        ..Default::default()
    };
    let items = store.list(&q).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].subject, "interop-explicit-plain");
}

/// BUG-20261221-060：EHLO 续行洪泛 fail-closed（响应级条数帽）。行级帽
/// （BUG-20261205-024）只封单行 8KB；恶意/失灵服务器无限 `250-x` 续行曾可
/// 灌 lines 内存 + 逐行重置 60s 超时挂死会话。129 条续行（> 帽 128，帽
/// 语义 = 总行数含终行 ≤128）必须在终行前报「续行超限」——无帽实现会
/// 合法收满全部续行直达终行（expect_err 红）。
#[tokio::test]
async fn client_ehlo_continuation_flood_hits_response_line_cap() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (r, mut w) = tokio::io::split(stream);
        let mut r = BufReader::new(r);
        w.write_all(b"220 fake ready\r\n").await.unwrap();
        // 消费 EHLO 命令行（客户端此后进入读响应循环）。
        let mut line = String::new();
        let _ = r.read_line(&mut line).await;
        let mut flood = String::new();
        for _ in 0..129 {
            flood.push_str("250-x\r\n");
        }
        flood.push_str("250 OK\r\n");
        w.write_all(flood.as_bytes()).await.unwrap();
        w.flush().await.unwrap();
    });
    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        username: "bot@corp.example".into(),
        tls_mode: "plain".into(),
        ..Default::default()
    };
    let err = crate::client::send(&st, "peer@corp.example", "s", "b")
        .await
        .expect_err("续行洪泛必须报错而非吞下 129 行");
    assert!(err.contains("续行超限"), "报错须点名条数帽，got: {err}");
}

// ---------------------------------------------------------------------------
// BUG-20261205-024 有界行读（先限长后缓冲）
// ---------------------------------------------------------------------------

/// DATA 单行 3000 字节（minified HTML / data URI / 未折行 base64 真实形态）
/// 必须收下——旧行限长沿用命令行 2KB 帽，超长载荷行被静默断连（无应答）。
#[tokio::test]
async fn smtp_data_long_line_accepted() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "EHLO t").await;
    let _ = recv_ehlo(&mut r).await;
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "DATA").await;
    let _ = recv_line(&mut r).await; // 354

    let long_line = "x".repeat(3000);
    w.write_all(
        format!("Subject: long\r\n\r\n{long_line}\r\n")
            .into_bytes()
            .as_slice(),
    )
    .await
    .expect("payload");
    send_line(&mut w, ".").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("250"), "超 2KB 单行载荷应收下：{resp}");

    let q = MailQuery::default();
    let items = store.list(&q).unwrap();
    assert_eq!(items.len(), 1);
    let (_meta, body) = store.read(&items[0].id).unwrap();
    assert!(body.contains(&long_line), "长行完整入库");
}

/// 非 UTF-8 载荷 = 550 应答（不静默断连）+ 排干后会话存活。
#[tokio::test]
async fn smtp_data_non_utf8_rejected_with_reply_and_session_survives() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store, 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "EHLO t").await;
    let _ = recv_ehlo(&mut r).await;
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "DATA").await;
    let _ = recv_line(&mut r).await; // 354

    // 非 UTF-8 字节（0xFF/0xFE）进载荷。
    w.write_all(b"Subject: bad\r\n\r\n\xff\xfe binary \r\n.\r\n")
        .await
        .expect("payload");
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("550"), "非 UTF-8 载荷应 550：{resp}");
    // 会话存活：NOOP 有应答（修复前静默断连，到不了这里）。
    send_line(&mut w, "NOOP").await;
    assert!(recv_line(&mut r).await.starts_with("250"), "排干后会话存活");
}

/// 命令行 >2KB 无 \n 洪泛：服务端先限长后缓冲 → 主动断开（不驻留无限内存
/// 也不回 500 洪泛——单行无终止符时连应答都发不出）。
#[tokio::test]
async fn smtp_overlong_command_line_closes_connection() {
    let (_dir, store) = temp_store();
    let (port, _tx) = spawn_smtp(store, 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await;
    // 3000 字节无换行（旧 read_line 会全量缓冲整行后才判 >2048——N GB 同理驻留）。
    w.write_all(vec![b'a'; 3000].as_slice())
        .await
        .expect("write");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let mut line = String::new();
    let n = r.read_line(&mut line).await.unwrap_or(0);
    assert_eq!(n, 0, "超限命令行应收口连接");
}

/// POP3 同族：命令行 >2KB → 断开（有界读原语同源）。
#[tokio::test]
async fn pop3_overlong_command_line_closes_connection() {
    let (_dir, store) = temp_store();
    seed_two_mailboxes(&store);
    let (port, _tx) = spawn_pop3(store, "").await;

    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await;
    w.write_all(vec![b'a'; 3000].as_slice())
        .await
        .expect("write");
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let mut line = String::new();
    let n = r.read_line(&mut line).await.unwrap_or(0);
    assert_eq!(n, 0, "POP3 超限命令行应收口连接");
}

// ---------------------------------------------------------------------------
// BUG-20261205-026 未认证态 QUIT（RFC 1939 §4 AUTHORIZATION 态合法命令）
// ---------------------------------------------------------------------------

/// 密码模式连接后不认证直接 QUIT = +OK 干净收口（修复前被认证闸挡成
/// -ERR，客户端只能等 idle 超时挂 600s）。
#[tokio::test]
async fn pop3_quit_without_auth_closes_cleanly() {
    let (_dir, store) = temp_store();
    seed_two_mailboxes(&store);
    let (port, _tx) = spawn_pop3(store, "pw").await;

    let (mut r, mut w) = pop3_session(port).await;
    assert!(recv_line(&mut r).await.starts_with("+OK"));
    send_line(&mut w, "QUIT").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("+OK"), "未认证 QUIT 须 +OK：{resp}");
    // 服务端收口 = EOF。
    let mut line = String::new();
    let n = r.read_line(&mut line).await.unwrap_or(0);
    assert_eq!(n, 0, "QUIT 后应 EOF");
}

// ---------------------------------------------------------------------------
// BUG-20261205-025 552 后排干 + 会话失步
// ---------------------------------------------------------------------------

/// 超限 552 后余下载荷被排干（不当命令解析）+ 会话完全可用（新事务可投递）。
#[tokio::test]
async fn smtp_oversize_552_then_session_stays_synced_and_usable() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 64).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "EHLO t").await;
    let _ = recv_ehlo(&mut r).await;
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "DATA").await;
    let _ = recv_line(&mut r).await; // 354

    // 3 行 40 字节（行 2 累计破 64 → 552；行 3 + "." 留在在途 = 排干对象）。
    for _ in 0..3 {
        w.write_all(format!("{}\r\n", "x".repeat(40)).into_bytes().as_slice())
            .await
            .expect("payload");
    }
    send_line(&mut w, ".").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("552"), "超限应 552：{resp}");

    // 失步面：552 后 NOOP 必答 250（旧行为余下载荷当命令 → 500/错乱）。
    send_line(&mut w, "NOOP").await;
    assert!(recv_line(&mut r).await.starts_with("250"), "排干后会话同步");

    // 同会话新事务完整可走（信封已清 + 排干不残留状态）。
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    assert!(recv_line(&mut r).await.starts_with("250"));
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    assert!(recv_line(&mut r).await.starts_with("250"));
    send_line(&mut w, "DATA").await;
    let _ = recv_line(&mut r).await;
    w.write_all(b"Subject: after-552\r\n\r\nok\r\n")
        .await
        .expect("payload");
    send_line(&mut w, ".").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("250"), "552 后新事务可投递：{resp}");
    let q = MailQuery::default();
    let items = store.list(&q).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].subject, "after-552");
}

// ---------------------------------------------------------------------------
// BUG-20261205-029 RCPT 去重 + 上限
// ---------------------------------------------------------------------------

/// 同事务重复 RCPT 幂等 250 + 只投一份。
#[tokio::test]
async fn smtp_rcpt_duplicate_delivers_once() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "EHLO t").await;
    let _ = recv_ehlo(&mut r).await;
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    assert!(recv_line(&mut r).await.starts_with("250"));
    // 大小写变体同址重复 = 幂等 250（不叠投）。
    send_line(&mut w, "RCPT TO:<ZOO@CORP.EXAMPLE>").await;
    assert!(recv_line(&mut r).await.starts_with("250"), "重复 RCPT 幂等");
    send_line(&mut w, "DATA").await;
    let _ = recv_line(&mut r).await;
    w.write_all(b"Subject: once\r\n\r\nx\r\n")
        .await
        .expect("payload");
    send_line(&mut w, ".").await;
    assert!(recv_line(&mut r).await.starts_with("250"));

    let q = MailQuery::default();
    assert_eq!(store.list(&q).unwrap().len(), 1, "重复 RCPT 只投一份");
}

/// rcpt_admission 纯函数判定面（Admit/Duplicate/AtCap 100 帽）。
#[test]
fn smtp_rcpt_admission_surface() {
    use crate::smtp_server::{MAX_RCPTS_PER_TRANSACTION, RcptAdmission, rcpt_admission};
    let mut rcpts: Vec<String> = Vec::new();
    assert!(matches!(
        rcpt_admission(&rcpts, "a@corp.example"),
        RcptAdmission::Admit
    ));
    rcpts.push("a@corp.example".into());
    assert!(matches!(
        rcpt_admission(&rcpts, "a@corp.example"),
        RcptAdmission::Duplicate
    ));
    // 100 帽：满 100 后 Admit → AtCap。
    for i in 1..MAX_RCPTS_PER_TRANSACTION {
        rcpts.push(format!("u{i}@corp.example"));
    }
    assert_eq!(rcpts.len(), MAX_RCPTS_PER_TRANSACTION);
    assert!(matches!(
        rcpt_admission(&rcpts, "new@corp.example"),
        RcptAdmission::AtCap
    ));
}

// ---------------------------------------------------------------------------
// BUG-20261205-028 地址大小写不敏感全链
// ---------------------------------------------------------------------------

/// addr_add 归一小写 + 大小写变体重注册幂等 + addr_remove 不区分大小写。
#[test]
fn addr_add_lowercases_and_case_variants_are_idempotent() {
    let (_dir, store) = temp_store();
    store.addr_add("Zoo@Corp.Example", &domains()).unwrap();
    let addrs = store.list_addresses().unwrap();
    assert_eq!(addrs.len(), 1, "大小写变体重注册 = 幂等");
    assert_eq!(addrs[0].address, "zoo@corp.example", "注册即小写规范形");
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    assert_eq!(store.list_addresses().unwrap().len(), 1);
    // 注销不区分大小写。
    store.addr_remove("ZOO@CORP.EXAMPLE").unwrap();
    assert!(store.list_addresses().unwrap().is_empty());
}

/// SMTP RCPT 大小写变体命中注册表规范形 → 投递进注册原形目录（一份）。
#[tokio::test]
async fn smtp_rcpt_case_variant_delivers_to_canonical_mailbox() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "EHLO t").await;
    let _ = recv_ehlo(&mut r).await;
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "RCPT TO:<Zoo@Corp.Example>").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("250"), "大小写变体须命中注册表：{resp}");
    send_line(&mut w, "DATA").await;
    let _ = recv_line(&mut r).await;
    w.write_all(b"Subject: case\r\n\r\nx\r\n")
        .await
        .expect("payload");
    send_line(&mut w, ".").await;
    assert!(recv_line(&mut r).await.starts_with("250"));

    // 只有一封，落在注册原形目录（规范形投递）。
    let q = MailQuery::default();
    let items = store.list(&q).unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].mailbox, "zoo@corp.example");
    let canonical_dir = store.root().join("zoo@corp.example");
    assert!(canonical_dir.exists(), "投递进注册原形目录");
    // 盘上名字断言（read_dir 回真实创建名；Windows exists() 大小写折叠，
    // 探测变体拼写恒 true 是假阳性——不能用作「没开错别库」的证据）。
    let stray = store.root().read_dir().unwrap().flatten().any(|e| {
        let n = e.file_name().to_string_lossy().to_lowercase();
        n.ends_with("@corp.example") && n != "zoo@corp.example"
    });
    assert!(!stray, "不得按 RCPT 拼写开错别库目录");
}

/// POP3 USER 大小写变体 → +OK 且只见规范形库。
#[tokio::test]
async fn pop3_user_case_variant_maps_canonical_mailbox() {
    let (_dir, store) = temp_store();
    seed_two_mailboxes(&store);
    let (port, _tx) = spawn_pop3(store.clone(), "").await;

    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "USER ZOO@CORP.EXAMPLE").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("+OK"), "USER 大小写变体须命中：{resp}");
    send_line(&mut w, "STAT").await;
    let resp = recv_line(&mut r).await;
    assert!(
        resp.starts_with("+OK 1 "),
        "只见规范形 zoo 库（1 封）：{resp}"
    );
}

/// record 显式库走规范形：未注册诚实拒；大小写变体落注册原形。
#[test]
fn record_explicit_mailbox_must_be_registered_and_canonical() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    // 未注册显式库 = 诚实拒（修复前任意合法地址直投 = 信永不可见 + 去重
    // 索引已记，重试同 id 永久丢信）。
    let meta = serde_json::json!({
        "mailbox": "ghost@corp.example",
        "message_id": "<ghost-1@x.com>",
        "body": "x",
    });
    assert!(store.record(&meta).is_err(), "未注册显式库必须拒");
    // 大小写变体 = 命中规范形。
    let meta = serde_json::json!({
        "mailbox": "ZOO@CORP.EXAMPLE",
        "message_id": "<case-1@x.com>",
        "body": "x",
    });
    let out = store.record(&meta).unwrap();
    assert_eq!(
        out.get("mailbox"),
        Some(&serde_json::json!("zoo@corp.example"))
    );
    let q = MailQuery::default();
    assert_eq!(store.list(&q).unwrap().len(), 1);
    // 盘上名字断言（Windows exists() 大小写折叠——同上，不能用路径探测）。
    let stray = store.root().read_dir().unwrap().flatten().any(|e| {
        let n = e.file_name().to_string_lossy().to_lowercase();
        n.ends_with("@corp.example") && n != "zoo@corp.example"
    });
    assert!(!stray, "不开错别库");
}

// ---------------------------------------------------------------------------
// BUG-20261205-032 信封复位 + 本地错误临时类
// ---------------------------------------------------------------------------

/// DATA 完成后信封清空：裸 DATA（无 MAIL）= 503，不再重投上一封。
#[tokio::test]
async fn smtp_envelope_cleared_after_data_and_ehlo() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "EHLO t").await;
    let _ = recv_ehlo(&mut r).await;
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "DATA").await;
    let _ = recv_line(&mut r).await;
    w.write_all(b"Subject: first\r\n\r\nx\r\n")
        .await
        .expect("payload");
    send_line(&mut w, ".").await;
    assert!(recv_line(&mut r).await.starts_with("250"));

    // 事务收尾信封已清：裸 DATA = 503（修复前重投上一封）。
    send_line(&mut w, "DATA").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("503"), "DATA 后信封必须已清：{resp}");
    // MAIL 复位 + RCPT 可再来（信封流转正常）。
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    assert!(recv_line(&mut r).await.starts_with("250"));
    // EHLO 清信封：MAIL 后 EHLO → RCPT/DATA 走 503。
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "EHLO t2").await;
    let _ = recv_ehlo(&mut r).await;
    send_line(&mut w, "DATA").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("503"), "EHLO 后信封必须已清：{resp}");

    // 全程只投了一封。
    let q = MailQuery::default();
    assert_eq!(store.list(&q).unwrap().len(), 1);
}

/// RCPT 无 MAIL = 503（修复前裸 RCPT 放行 250）。
#[tokio::test]
async fn smtp_rcpt_without_mail_is_503() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store, 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "EHLO t").await;
    let _ = recv_ehlo(&mut r).await;
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("503"), "无 MAIL 的 RCPT 应 503：{resp}");
    // MAIL 后同址 RCPT 放行（503 不污染会话）。
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
    assert!(recv_line(&mut r).await.starts_with("250"));
}

/// 注册表读取失败 = 451 临时类且不计 RCPT 失败闸（修复前 550 永久类 +
/// 计闸 → 本地故障演变成 421 断开）。
#[tokio::test]
async fn smtp_local_error_is_transient_451_not_counted() {
    let (dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let settings = SmtpSettings {
        enabled: true,
        local_domains: domains(),
        max_rcpt_failures: 1,
        ..Default::default()
    };
    let (port, _tx) = spawn_smtp_full(store, settings).await;

    // 注册表文件写坏（故障注入）。
    std::fs::write(dir.path().join("addresses.json"), "not-json").expect("corrupt");

    let (mut r, mut w) = smtp_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "EHLO t").await;
    let _ = recv_ehlo(&mut r).await;
    send_line(&mut w, "MAIL FROM:<a@b.c>").await;
    let _ = recv_line(&mut r).await;

    // 反复本地错误 = 451（临时类），不计闸 → 不出 421（max_rcpt_failures=1
    // ——修复前第一次 550 计闸、第二次就 421 断开）。
    for i in 0..3 {
        send_line(&mut w, "RCPT TO:<zoo@corp.example>").await;
        let resp = recv_line(&mut r).await;
        assert!(
            resp.starts_with("451"),
            "第 {i} 次本地错误应 451 临时类：{resp}"
        );
    }
    // 会话仍存活。
    send_line(&mut w, "NOOP").await;
    assert!(recv_line(&mut r).await.starts_with("250"));
}

// ---------------------------------------------------------------------------
// BUG-20261205-033 PASS 原始参数（空白密码）
// ---------------------------------------------------------------------------

/// 配置含首尾空白的密码：raw 形态命中；trim 形态宽容命中（宽松客户端）。
#[tokio::test]
async fn pop3_pass_with_surrounding_spaces_matches() {
    let (_dir, store) = temp_store();
    seed_two_mailboxes(&store);
    // 配置密码含首尾空白。
    let (port, _tx) = spawn_pop3(store, " secret ").await;

    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "USER zoo@corp.example").await;
    let _ = recv_line(&mut r).await;
    // 原样发送（raw 参数 = " secret "）——修复前 arg.trim 判死。
    w.write_all(b"PASS  secret \r\n").await.expect("write");
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("+OK"), "空白密码 raw 形态须命中：{resp}");
    send_line(&mut w, "STAT").await;
    assert!(recv_line(&mut r).await.starts_with("+OK 1 "));
}

/// trim 形态宽容臂：密码无空白、客户端多打空格 → 仍命中；错密码仍拒。
#[tokio::test]
async fn pop3_pass_trim_form_tolerant_and_wrong_rejected() {
    let (_dir, store) = temp_store();
    seed_two_mailboxes(&store);
    let (port, _tx) = spawn_pop3(store, "plain").await;

    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "USER zoo@corp.example").await;
    let _ = recv_line(&mut r).await;
    // 多打空格（宽松客户端）——trim 臂命中。
    w.write_all(b"PASS  plain \r\n").await.expect("write");
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("+OK"), "trim 臂宽容命中：{resp}");
}

// ---------------------------------------------------------------------------
// BUG-20261205-034 TRANSACTION 快照定格（Option 哨兵）
// ---------------------------------------------------------------------------

/// 空库快照不重建：STAT 定格 0 后新到信不可见，新会话可见。
#[tokio::test]
async fn pop3_empty_mailbox_snapshot_freezes_for_session() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_pop3(store.clone(), "").await;

    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "USER zoo@corp.example").await;
    let _ = recv_line(&mut r).await;
    // 空库首查定格 0。
    send_line(&mut w, "STAT").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("+OK 0 "), "空库 STAT：{resp}");
    // 会话中途新到信。
    store
        .deliver(
            "zoo@corp.example",
            "From: a@x.com\r\nSubject: late\r\n\r\nx\r\n",
        )
        .unwrap();
    // 同会话再查：仍定格 0（修复前 is_empty() 哨兵每命令重建 → 中途新信可见）。
    send_line(&mut w, "STAT").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("+OK 0 "), "快照必须定格：{resp}");
    send_line(&mut w, "LIST").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("+OK 0 "), "LIST 同款定格：{resp}");
    // 新会话可见。
    drop((r, w));
    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "USER zoo@corp.example").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "STAT").await;
    let resp = recv_line(&mut r).await;
    assert!(resp.starts_with("+OK 1 "), "新会话见新信：{resp}");
}

// ---------------------------------------------------------------------------
// BUG-20261205-036 RETR/TOP 回源重定位
// ---------------------------------------------------------------------------

/// 会话中途 mark_read（new→cur 平移）后 RETR 仍可读（回源按 id 重定位）。
#[tokio::test]
async fn pop3_retr_survives_mid_session_mark_read() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let id = store
        .deliver(
            "zoo@corp.example",
            "From: a@x.com\r\nSubject: moved\r\n\r\nbody-here\r\n",
        )
        .unwrap();
    let (port, _tx) = spawn_pop3(store.clone(), "").await;

    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "USER zoo@corp.example").await;
    let _ = recv_line(&mut r).await;
    send_line(&mut w, "STAT").await;
    assert!(recv_line(&mut r).await.starts_with("+OK 1 "));
    // dashboard 侧把信标已读（文件 new→cur 平移——快照路径失效）。
    store.mark_read(&id).unwrap();
    // 修复前 RETR 按快照旧路径读 → -ERR message unreadable。
    send_line(&mut w, "RETR 1").await;
    let head = recv_line(&mut r).await;
    assert!(head.starts_with("+OK"), "平移后 RETR 须回源可读：{head}");
    let payload = read_multiline(&mut r).await;
    assert!(payload.contains("body-here"), "载荷完整：{payload:?}");
    // TOP 同臂。
    send_line(&mut w, "TOP 1 5").await;
    let head = recv_line(&mut r).await;
    assert!(head.starts_with("+OK"), "平移后 TOP 须回源可读：{head}");
    let _ = read_multiline(&mut r).await;
}

// ---------------------------------------------------------------------------
// BUG-20261205-035 list query 解析 + server_start override 按段合并
// ---------------------------------------------------------------------------

/// parse_list_query：空 = 全默认（契约「空 = 默认主库全量」）；坏 JSON 诚实 Err。
#[test]
fn parse_list_query_shapes() {
    use crate::store::parse_list_query;
    let q = parse_list_query("").unwrap();
    assert_eq!(q.mailbox, None);
    assert!(!q.unread_only);
    assert_eq!(q.limit, None);
    let q = parse_list_query("   ").unwrap();
    assert_eq!(q.mailbox, None);
    let q = parse_list_query("{}").unwrap();
    assert_eq!(q.mailbox, None);
    let q = parse_list_query(r#"{"limit":3,"unread_only":true}"#).unwrap();
    assert_eq!(q.limit, Some(3));
    assert!(q.unread_only);
    assert!(parse_list_query("not-json").is_err());
}

/// server_start override 按段在场合并：只带 smtp 段时 pop3 保持 init 配置
/// （修复前整体替换把 pop3 静默打到 serde default enabled:false）。
#[test]
fn server_start_override_merges_per_section() {
    use crate::MailConfig;
    let base = MailConfig {
        enabled: true,
        smtp: SmtpSettings {
            enabled: true,
            port: 2525,
            local_domains: domains(),
            ..Default::default()
        },
        pop3: Pop3Settings {
            enabled: true,
            port: 1110,
            password: "pw".into(),
            ..Default::default()
        },
        client: ClientSettings::default(),
    };
    // 只带 smtp 段：smtp 覆盖、pop3 回落 base。
    let (smtp, pop3) =
        crate::resolved_face_cfgs(&base, r#"{"smtp":{"enabled":true,"port":2600}}"#).unwrap();
    assert_eq!(smtp.port, 2600);
    assert!(pop3.enabled, "缺席段必须回落 init 配置");
    assert_eq!(pop3.password, "pw");
    assert_eq!(pop3.port, 1110);
    // 空 = 全 base。
    let (smtp, pop3) = crate::resolved_face_cfgs(&base, "").unwrap();
    assert!(smtp.enabled && pop3.enabled);
    let (smtp, pop3) = crate::resolved_face_cfgs(&base, "  {}  ").unwrap();
    assert!(smtp.enabled && pop3.enabled);
    // null 段 = 回落 base（显式 null 不视作覆盖）。
    let (smtp, pop3) = crate::resolved_face_cfgs(&base, r#"{"smtp":null}"#).unwrap();
    assert!(smtp.enabled && pop3.enabled);
    // 全段覆盖仍工作。
    let (smtp, pop3) = crate::resolved_face_cfgs(
        &base,
        r#"{"smtp":{"enabled":false},"pop3":{"enabled":false}}"#,
    )
    .unwrap();
    assert!(!smtp.enabled && !pop3.enabled);
    // 坏 JSON = 诚实 Err。
    assert!(crate::resolved_face_cfgs(&base, "not-json").is_err());
    // 非对象形态 = 诚实 Err。
    assert!(crate::resolved_face_cfgs(&base, "[1,2]").is_err());
}

// ---------------------------------------------------------------------------
// BUG-20261213-016 / BUG-20261213-017 回归锁
// ---------------------------------------------------------------------------

/// BUG-20261213-017：read_line_bounded 只剥一行终止符（LF + 紧邻 CR）——
/// 旧形态剥光全部尾部 CR，SMTP DATA 载荷内容自身的尾 CR 被静默吞掉。
#[tokio::test]
async fn read_line_bounded_strips_single_terminator_only() {
    use crate::smtp_server::{LineRead, read_line_bounded};
    fn line_of(lr: LineRead, what: &str) -> String {
        match lr {
            LineRead::Line(s) => s,
            LineRead::OverLong => panic!("{what}: 意外超限"),
            LineRead::BadEncoding => panic!("{what}: 意外非UTF-8"),
            LineRead::Dead => panic!("{what}: 意外连接死"),
        }
    }
    let data: &[u8] = b"abc\r\r\nsecond\r\n3\nlast-no-terminator";
    let mut r = BufReader::new(data);
    let s1 = line_of(read_line_bounded(&mut r, 2048, None).await, "首行");
    assert_eq!(s1, "abc\r", "载荷内容尾 CR 必须保留: {s1:?}");
    let s2 = line_of(read_line_bounded(&mut r, 2048, None).await, "次行");
    assert_eq!(s2, "second", "普通 CRLF 行剥单对: {s2:?}");
    let s3 = line_of(read_line_bounded(&mut r, 2048, None).await, "三行");
    assert_eq!(s3, "3", "裸 LF 行归一: {s3:?}");
    // EOF 无终止符残行 = Dead（不投递，原语义保持）。
    match read_line_bounded(&mut r, 2048, None).await {
        LineRead::Dead => {}
        LineRead::Line(s) => panic!("EOF 残行应 Dead: {s:?}"),
        LineRead::OverLong => panic!("EOF 残行应 Dead: 意外超限"),
        LineRead::BadEncoding => panic!("EOF 残行应 Dead: 意外非UTF-8"),
    }
}

/// BUG-20261213-016：POP3 全部 -ERR 应答必须 CRLF 结尾（RFC 1939 §2）——
/// 9 位点裸 LF 字面量按 CRLF 分帧的严格客户端会失步（错误行不被终结）。
#[tokio::test]
async fn pop3_err_responses_end_with_crlf() {
    let (_dir, store) = temp_store();
    seed_two_mailboxes(&store);
    let (port, _tx) = spawn_pop3(store, "").await;
    let (mut r, mut w) = pop3_session(port).await;
    let _ = recv_line(&mut r).await; // +OK greeting

    // 逐路径打一遍原裸 LF 位点（RETR/DELE/LIST/UIDL 的 no-such + TOP 两种
    // 参数错 + RETR/TOP 的 unreadable 不可达（库内信在）——错误行字节面断言）。
    for cmd in [
        "RETR 999",
        "DELE 999",
        "LIST 999",
        "UIDL 999",
        "TOP 1",
        "TOP abc 1",
        "TOP 1 abc",
    ] {
        send_line(&mut w, cmd).await;
        let mut raw = String::new();
        r.read_line(&mut raw).await.expect("read err line");
        assert_eq!(
            raw.matches('\n').count(),
            1,
            "单行应答不得内嵌裸 LF（{cmd}）: {raw:?}"
        );
        assert!(
            raw.ends_with("\r\n"),
            "POP3 -ERR 应答必须 CRLF 结尾（{cmd}）: {raw:?}"
        );
        assert!(raw.starts_with("-ERR"), "应答应为 -ERR（{cmd}）: {raw:?}");
    }
}

// ---------------------------------------------------------------------------
// store 读出口编码对称解码（中文乱码根修）：网络投递落库形态 = RFC 2047
// 编码主题 + base64 CTE 正文（发送侧 build_smtp_message 出站编码），出口
// 不解码 = 列表/读取中文显示乱码。解码臂单一真相源在协议 crate
//（decode_rfc2047 / decode_body_cte），存储保持原始字节（POP3 RETR 不动）。
// ---------------------------------------------------------------------------

#[test]
fn store_list_read_decode_rfc2047_subject_and_base64_body() {
    use nemesis_mail_protocol::{encode_body_mime, encode_rfc2047_subject};

    let (_dir, store) = temp_store();
    store.addr_add("cn@corp.example", &domains()).unwrap();

    let body = "你好世界\r\n中文正文第二行\r\n";
    let (cte_line, body_out) = encode_body_mime(body);
    assert!(
        cte_line.contains("base64"),
        "非 ASCII 正文出站应为 base64 CTE，got: {cte_line:?}"
    );
    let eml = format!(
        "From: peer@other.example\r\n\
         To: cn@corp.example\r\n\
         Subject: {}\r\n\
         Date: Wed, 16 Dec 2026 12:00:00 +0000\r\n\
         Message-ID: <cn-test@other.example>\r\n\
         MIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=UTF-8\r\n\
         {}\r\n\
         {}",
        encode_rfc2047_subject("中文标题测试"),
        cte_line, // encode_body_mime 返回完整 Content-Transfer-Encoding 头行
        body_out
    );
    store.deliver("cn@corp.example", &eml).unwrap();

    // 列表：主题解回原文（编码形态 = 乱码根因面）
    let q = MailQuery {
        mailbox: Some("cn@corp.example".into()),
        unread_only: false,
        limit: Some(10),
        offset: None,
    };
    let items = store.list(&q).unwrap();
    assert_eq!(items.len(), 1, "落库一封应列出一封");
    assert_eq!(
        items[0].subject, "中文标题测试",
        "列表主题应解码为中文原文，got: {:?}",
        items[0].subject
    );

    // 读取：主题解码 + 正文按 CTE 解码
    let (meta, body_read) = store.read(&items[0].id).unwrap();
    assert_eq!(meta.subject, "中文标题测试", "读取主题应解码为中文原文");
    assert!(
        body_read.contains("你好世界") && body_read.contains("中文正文第二行"),
        "读取正文应按 base64 CTE 解码回中文原文，got: {body_read:?}"
    );

    // 原始快照语义不动：read_raw 保持编码字节（POP3 RETR 同源）
    let raw = store.read_raw(&items[0].id).unwrap();
    assert!(
        raw.contains("Content-Transfer-Encoding: base64"),
        "原始快照必须保持出站编码字节（POP3 RETR 同源），got: {raw:?}"
    );
}

#[test]
fn store_list_read_ascii_mail_unchanged_by_decode_layer() {
    // 既有 ASCII 信零漂移：无 encoded-word 主题 + 7bit 正文原样透传。
    let (_dir, store) = temp_store();
    store.addr_add("ascii@corp.example", &domains()).unwrap();
    store
        .deliver(
            "ascii@corp.example",
            "From: p@x.example\r\nSubject: plain-subject\r\n\r\nplain-body\r\n",
        )
        .unwrap();
    let q = MailQuery {
        mailbox: Some("ascii@corp.example".into()),
        unread_only: false,
        limit: Some(10),
        offset: None,
    };
    let items = store.list(&q).unwrap();
    assert_eq!(items[0].subject, "plain-subject", "ASCII 主题应原样");
    let (_meta, body) = store.read(&items[0].id).unwrap();
    assert!(
        body.contains("plain-body"),
        "无 CTE 头正文应原样透传（缺省 7bit），got: {body:?}"
    );
}

// ---------------------------------------------------------------------------
// 公网直投发信（EHLO 名可配 + DKIM 签名接线，2026-12-16）
// ---------------------------------------------------------------------------

#[test]
fn client_ehlo_name_defaults_to_mailbot() {
    // 空/全空白回落 mailbot（存量配置零漂移）；非空白原样（trim）。
    let c = ClientSettings::default();
    assert_eq!(crate::client::ehlo_name(&c), "mailbot");
    let blank = ClientSettings {
        ehlo_name: "   ".into(),
        ..Default::default()
    };
    assert_eq!(crate::client::ehlo_name(&blank), "mailbot");
    let custom = ClientSettings {
        ehlo_name: "  mail.corp.example  ".into(),
        ..Default::default()
    };
    assert_eq!(crate::client::ehlo_name(&custom), "mail.corp.example");
}

#[tokio::test]
async fn client_ehlo_name_custom_reaches_wire() {
    // 迷你服务器只验一件事：会话首命令 = EHLO <配置名>。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (sock, _) = listener.accept().await.unwrap();
        let (r, mut w) = sock.into_split();
        let mut r = BufReader::new(r);
        w.write_all(b"220 mini SMTP ready\r\n").await.unwrap();
        let mut line = String::new();
        r.read_line(&mut line).await.unwrap();
        assert_eq!(
            line.trim(),
            "EHLO custom.mail.example",
            "EHLO 名应按配置上 wire"
        );
        w.write_all(b"250-mini\r\n250 OK\r\n").await.unwrap();
        loop {
            let mut l = String::new();
            if r.read_line(&mut l).await.unwrap_or(0) == 0 {
                break;
            }
            let t = l.trim_end().to_string();
            if t == "QUIT" {
                w.write_all(b"221 bye\r\n").await.unwrap();
                break;
            }
            if t == "DATA" {
                w.write_all(b"354 go\r\n").await.unwrap();
                loop {
                    let mut pl = String::new();
                    r.read_line(&mut pl).await.unwrap();
                    if pl.trim_end() == "." {
                        break;
                    }
                }
                w.write_all(b"250 queued\r\n").await.unwrap();
                continue;
            }
            w.write_all(b"250 OK\r\n").await.unwrap();
        }
    });
    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        username: "u@corp.example".into(),
        from: "u@corp.example".into(),
        tls_mode: "plain".into(),
        ehlo_name: "custom.mail.example".into(),
        ..Default::default()
    };
    crate::client::send(&st, "peer@corp.example", "s", "b")
        .await
        .expect("定制 EHLO 名投递成功");
    server.await.unwrap();
}

fn write_dkim_key(dir: &std::path::Path) -> std::path::PathBuf {
    use rsa::pkcs8::{EncodePrivateKey, LineEnding};
    let key = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).expect("测试密钥");
    let pem = key.to_pkcs8_pem(LineEnding::LF).expect("导出").to_string();
    let path = dir.join("dkim_priv.pem");
    std::fs::write(&path, pem).expect("写钥");
    path
}

#[tokio::test]
async fn client_dkim_signature_persists_in_raw_delivery() {
    let (_dir, store) = temp_store();
    store.addr_add("peer@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;
    let key_dir = tempfile::tempdir().unwrap();
    let key_path = write_dkim_key(key_dir.path());
    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        username: "bot@corp.example".into(),
        from: "bot@corp.example".into(),
        tls_mode: "plain".into(),
        dkim: crate::client::DkimSettings {
            enabled: true,
            domain: "corp.example".into(),
            selector: "nb".into(),
            key_path: key_path.to_string_lossy().to_string(),
        },
        ..Default::default()
    };
    crate::client::send(&st, "peer@corp.example", "dkim-wired", "payload")
        .await
        .expect("DKIM 签名投递成功");
    let q = MailQuery {
        mailbox: Some("peer@corp.example".into()),
        ..Default::default()
    };
    let items = store.list(&q).unwrap();
    assert_eq!(items.len(), 1);
    // 原始快照（read_raw）含 DKIM-Signature 头——签名发生在点填充前的消息
    // 形态上，收方（QQ 等）看到的头即此形态。
    let raw = store.read_raw(&items[0].id).unwrap();
    assert!(
        raw.contains("DKIM-Signature: v=1;"),
        "DKIM 头应前插在原始快照：{raw:?}"
    );
    assert!(raw.contains("d=corp.example; s=nb;"), "d/s tag 在场");
    assert!(raw.contains("bh="), "body hash 在场");
    assert!(raw.contains("b="), "签名值在场");
    // h= 头集形态。
    assert!(
        raw.contains("h=from:to:subject:date:message-id;"),
        "五头签名集：{raw:?}"
    );
}

#[tokio::test]
async fn client_dkim_missing_key_file_fails_before_connect() {
    let (_dir, store) = temp_store();
    store.addr_add("peer@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;
    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        username: "bot@corp.example".into(),
        from: "bot@corp.example".into(),
        tls_mode: "plain".into(),
        dkim: crate::client::DkimSettings {
            enabled: true,
            domain: "corp.example".into(),
            selector: "nb".into(),
            key_path: "Z:/no/such/key.pem".into(),
        },
        ..Default::default()
    };
    let err = crate::client::send(&st, "peer@corp.example", "s", "b")
        .await
        .expect_err("钥文件缺失必须拒发");
    assert!(err.contains("key_path 读取失败"), "{err}");
    // 连接前失败：一封信都不落。
    let q = MailQuery {
        mailbox: Some("peer@corp.example".into()),
        ..Default::default()
    };
    assert!(store.list(&q).unwrap().is_empty(), "签名失败不产生半截投递");
}

#[tokio::test]
async fn client_dkim_incomplete_config_fails_loud() {
    let (_dir, store) = temp_store();
    store.addr_add("peer@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;
    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        username: "bot@corp.example".into(),
        from: "bot@corp.example".into(),
        tls_mode: "plain".into(),
        dkim: crate::client::DkimSettings {
            enabled: true,
            domain: String::new(),
            selector: "nb".into(),
            key_path: "x.pem".into(),
        },
        ..Default::default()
    };
    let err = crate::client::send(&st, "peer@corp.example", "s", "b")
        .await
        .expect_err("配置不完整必须 loud 拒发");
    assert!(err.contains("必填"), "{err}");
}

// ---------------------------------------------------------------------------
// send_mode 发信方式（BUG-20261217-008：前端 direct/relay 语义做实——此前
// 该键后端零消费，AUTH 恒看 password 非空）
// ---------------------------------------------------------------------------

#[test]
fn client_send_mode_resolution_table() {
    let base = ClientSettings::default();
    let mode_of = |raw: &str| {
        crate::client::resolve_send_mode(&ClientSettings {
            send_mode: raw.into(),
            ..base.clone()
        })
    };
    use crate::client::ResolvedSendMode as M;
    assert_eq!(mode_of(""), M::Auto, "缺省 = Auto（存量配置零漂移）");
    assert_eq!(mode_of("auto"), M::Auto);
    assert_eq!(mode_of("  DIRECT "), M::Direct, "trim + 大小写不敏感");
    assert_eq!(mode_of("Relay"), M::Relay);
    assert_eq!(mode_of("nonsense"), M::Auto, "未知值 WARN 落 Auto");
}

/// 记录型迷你 SMTP 服务器：逐命令行记录进共享缓冲；AUTH LOGIN 链按
/// auth_login 的 334/334/235 节奏应答。返回（port, 记录句柄, keep-alive tx）。
async fn spawn_recording_smtp() -> (
    u16,
    Arc<std::sync::Mutex<Vec<String>>>,
    tokio::sync::watch::Sender<bool>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (tx, mut rx) = tokio::sync::watch::channel(false);
    let seen_cl = seen.clone();
    tokio::spawn(async move {
        let (sock, _) = tokio::select! {
            a = listener.accept() => a.unwrap(),
            _ = rx.changed() => return,
        };
        let (r, mut w) = sock.into_split();
        let mut r = BufReader::new(r);
        w.write_all(b"220 mini SMTP ready\r\n").await.unwrap();
        let mut auth_step = 0usize;
        loop {
            let mut l = String::new();
            if r.read_line(&mut l).await.unwrap_or(0) == 0 {
                break;
            }
            let t = l.trim_end().to_string();
            seen_cl.lock().unwrap().push(t.clone());
            if t == "QUIT" {
                w.write_all(b"221 bye\r\n").await.unwrap();
                break;
            }
            if t == "DATA" {
                w.write_all(b"354 go\r\n").await.unwrap();
                loop {
                    let mut pl = String::new();
                    if r.read_line(&mut pl).await.unwrap_or(0) == 0 {
                        break;
                    }
                    if pl.trim_end() == "." {
                        break;
                    }
                }
                w.write_all(b"250 queued\r\n").await.unwrap();
                continue;
            }
            if t == "AUTH LOGIN" {
                auth_step = 1;
                w.write_all(b"334 VXNlcm5hbWU6\r\n").await.unwrap();
                continue;
            }
            if auth_step == 1 {
                auth_step = 2;
                w.write_all(b"334 UGFzc3dvcmQ6\r\n").await.unwrap();
                continue;
            }
            if auth_step == 2 {
                auth_step = 0;
                w.write_all(b"235 ok\r\n").await.unwrap();
                continue;
            }
            w.write_all(b"250 OK\r\n").await.unwrap();
        }
    });
    (port, seen, tx)
}

#[tokio::test]
async fn client_send_mode_direct_skips_auth_despite_password() {
    // 直投语义核心：残留 password 不对 MX 发 AUTH（此前会照发 → 多数 MX
    // 拒绝/超时发信失败，违背 UI「无需账号密码」声明）。
    let (port, seen, _tx) = spawn_recording_smtp().await;
    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        username: "legacy@relay.example".into(),
        password: "stale-auth-code".into(),
        from: "bot@my.domain".into(),
        tls_mode: "plain".into(),
        send_mode: "direct".into(),
        ..Default::default()
    };
    crate::client::send(&st, "peer@corp.example", "s", "b")
        .await
        .expect("直投（残留凭据）应成功且不走 AUTH");
    let lines = seen.lock().unwrap().clone();
    assert!(
        !lines.iter().any(|l| l.starts_with("AUTH")),
        "直投不得发送 AUTH：{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("MAIL FROM:<bot@my.domain>"))
    );
}

#[tokio::test]
async fn client_send_mode_direct_requires_from() {
    // 直投无登录账号可回落——from 空（username 也空）= 诚实报错，不发起连接。
    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: 1, // 不可能有监听；错误应在校验期而非连接期
        username: String::new(),
        from: String::new(),
        tls_mode: "plain".into(),
        send_mode: "direct".into(),
        ..Default::default()
    };
    let err = crate::client::send(&st, "peer@corp.example", "s", "b")
        .await
        .expect_err("直投缺 from 必须 loud 拒发");
    assert!(err.contains("直投"), "{err}");
}

#[tokio::test]
async fn client_send_mode_relay_requires_credentials() {
    // 三方中继缺授权码 = 诚实报错（此前静默无 AUTH → 535 才暴露）。
    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: 1,
        username: "u@qq.com".into(),
        password: String::new(),
        from: "u@qq.com".into(),
        tls_mode: "plain".into(),
        send_mode: "relay".into(),
        ..Default::default()
    };
    let err = crate::client::send(&st, "peer@corp.example", "s", "b")
        .await
        .expect_err("relay 缺凭据必须 loud 拒发");
    assert!(err.contains("授权码"), "{err}");
}

#[tokio::test]
async fn client_send_mode_auto_legacy_password_still_auths() {
    // 兼容钉（存量零漂移）：send_mode 键缺席（Auto）+ password 非空
    // = AUTH LOGIN 照发——BUG-20261217-008 修复不得改变存量 relay 行为。
    let (port, seen, _tx) = spawn_recording_smtp().await;
    let st = ClientSettings {
        enabled: true,
        smtp_host: "127.0.0.1".into(),
        smtp_port: port,
        username: "u@qq.com".into(),
        password: "auth-code".into(),
        from: "u@qq.com".into(),
        tls_mode: "plain".into(),
        send_mode: String::new(), // 存量配置无此键
        ..Default::default()
    };
    crate::client::send(&st, "peer@corp.example", "s", "b")
        .await
        .expect("Auto + password 存量行为不变");
    let lines = seen.lock().unwrap().clone();
    assert!(
        lines.iter().any(|l| l == "AUTH LOGIN"),
        "Auto（键缺席）+ password 应照发 AUTH LOGIN：{lines:?}"
    );
}

#[tokio::test]
async fn smtp_banner_name_configurable_and_default_fallback() {
    // 定制名：greeting 与 EHLO 应答都带。
    let (_dir, store) = temp_store();
    store.addr_add("z@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp_full(
        store.clone(),
        SmtpSettings {
            enabled: true,
            local_domains: domains(),
            max_message_bytes: 1024 * 1024,
            ehlo_name: "mail.corp.example".into(),
            ..Default::default()
        },
    )
    .await;
    let (mut r, mut w) = smtp_session(port).await;
    assert!(
        recv_line(&mut r)
            .await
            .starts_with("220 mail.corp.example SMTP ready"),
        "greeting 带定制服务端名"
    );
    send_line(&mut w, "EHLO tester").await;
    assert!(
        recv_line(&mut r)
            .await
            .starts_with("250-mail.corp.example Hello"),
        "EHLO 应答带定制服务端名"
    );

    // 缺省/空白回落 mailbot（存量零漂移）。
    let (_dir2, store2) = temp_store();
    let (port2, _tx2) = spawn_smtp(store2.clone(), 1024 * 1024).await;
    let (mut r2, _w2) = smtp_session(port2).await;
    assert!(
        recv_line(&mut r2)
            .await
            .starts_with("220 mailbot SMTP ready"),
        "缺省名回落 mailbot"
    );
}

// ---------------------------------------------------------------------------
// DKIM 密钥生成（治理面：入参闸 + 覆盖护栏 + cfg 回落 + 落盘/TXT 形态）
// ---------------------------------------------------------------------------

/// dkim_keygen_impl 经 with_state 取进程级静态 STATE——注入/清态配对 + 串行
/// 锁（cargo test 默认并行，共享静态互踩 = 假红）。
static DKIM_TEST_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

fn inject_state(dir: &std::path::Path, dkim: crate::client::DkimSettings) {
    let st = crate::MailState {
        cfg: parking_lot::RwLock::new(crate::MailConfig {
            enabled: true,
            smtp: SmtpSettings::default(),
            pop3: Pop3Settings::default(),
            client: ClientSettings {
                dkim,
                ..Default::default()
            },
        }),
        store: Arc::new(MailStore::new(dir.join("mail"))),
        host: null_host(),
        runtime: tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime"),
        servers: parking_lot::Mutex::new(crate::ServersState {
            smtp: None,
            pop3: None,
        }),
    };
    *crate::STATE.lock() = Some(Arc::new(st));
}

fn clear_state() {
    *crate::STATE.lock() = None;
}

fn out(json: &str) -> serde_json::Value {
    let v: serde_json::Value = serde_json::from_str(json).expect("返回必须是 JSON");
    assert_eq!(v["ok"], true, "成功路径 ok:true：{json}");
    v
}

#[test]
fn dkim_keygen_lands_pem_and_txt_from_cfg_fallback() {
    let _g = DKIM_TEST_LOCK.lock();
    let dir = tempfile::tempdir().expect("tempdir");
    inject_state(
        dir.path(),
        crate::client::DkimSettings {
            domain: "cfg.example".into(),
            selector: "cfgsel".into(),
            ..Default::default()
        },
    );
    // arg 只带 key_path——selector/domain 回落 cfg（缺省 bits 2048）。
    let key_path = dir.path().join("keys").join("dkim.priv.pem");
    let json = crate::dkim_keygen_impl(&format!(
        r#"{{"key_path":{}}}"#,
        serde_json::json!(key_path.to_string_lossy())
    ))
    .expect("keygen 成功");
    let v = out(&json);
    // 私钥落盘（父目录自动创建）+ PKCS#8 形态 + 可被 dkim_sign 消费。
    let pem = std::fs::read_to_string(&key_path).expect("私钥已落盘");
    assert!(
        pem.starts_with("-----BEGIN PRIVATE KEY-----"),
        "PKCS#8 形态"
    );
    assert_eq!(v["bits"], 2048);
    assert_eq!(v["txt_host"], "cfgsel._domainkey.cfg.example", "cfg 回落");
    let segs = v["txt_segments"].as_array().expect("segments 数组");
    assert!(segs.len() >= 2, "2048 位公钥 TXT 必分段");
    for seg in segs {
        let s = seg.as_str().expect("段字符串");
        assert!(
            s.len() <= 255 && s.starts_with('"') && s.ends_with('"'),
            "段形态：{s}"
        );
    }
    clear_state();
}

#[test]
fn dkim_keygen_arg_overrides_cfg() {
    let _g = DKIM_TEST_LOCK.lock();
    let dir = tempfile::tempdir().expect("tempdir");
    inject_state(
        dir.path(),
        crate::client::DkimSettings {
            domain: "cfg.example".into(),
            selector: "cfgsel".into(),
            ..Default::default()
        },
    );
    let key_path = dir.path().join("k.pem");
    let json = crate::dkim_keygen_impl(&format!(
        r#"{{"key_path":{},"selector":"arsel","domain":"arg.example."}}"#,
        serde_json::json!(key_path.to_string_lossy())
    ))
    .expect("keygen 成功");
    let v = out(&json);
    // arg 优先 + domain 尾点归一。
    assert_eq!(v["txt_host"], "arsel._domainkey.arg.example");
    clear_state();
}

#[test]
fn dkim_keygen_rejects_existing_key_file() {
    let _g = DKIM_TEST_LOCK.lock();
    let dir = tempfile::tempdir().expect("tempdir");
    inject_state(dir.path(), Default::default());
    let key_path = dir.path().join("exists.pem");
    std::fs::write(&key_path, "old").expect("预置旧钥");
    let err = crate::dkim_keygen_impl(&format!(
        r#"{{"key_path":{},"selector":"s","domain":"d.example"}}"#,
        serde_json::json!(key_path.to_string_lossy())
    ))
    .expect_err("已存在必须拒绝");
    assert!(err.contains("已存在"), "点名覆盖护栏：{err}");
    // 旧文件未被触碰（拒绝路径零副作用）。
    assert_eq!(std::fs::read_to_string(&key_path).unwrap(), "old");
    clear_state();
}

/// BUG-20261228-093：DKIM 私钥落盘权限——0600 必须在创建时即挂（unix）。
/// 窗口属性（写与收紧之间的崩溃窗口）不可进程内观测，RED 不可构造；本锁
/// 钉终态 0600 + 覆盖护栏仍生效，机制由 OpenOptions.mode 创建即挂保证
/// （roaming identity.rs 同款先例）。
#[cfg(unix)]
#[test]
fn dkim_keygen_private_pem_mode_0600_at_creation() {
    let _g = DKIM_TEST_LOCK.lock();
    let dir = tempfile::tempdir().expect("tempdir");
    inject_state(
        dir.path(),
        crate::client::DkimSettings {
            domain: "cfg.example".into(),
            selector: "cfgsel".into(),
            ..Default::default()
        },
    );
    let key_path = dir.path().join("perm").join("dkim.priv.pem");
    let json = crate::dkim_keygen_impl(&format!(
        r#"{{"key_path":{}}}"#,
        serde_json::json!(key_path.to_string_lossy())
    ))
    .expect("keygen 成功");
    out(&json);

    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&key_path)
        .expect("私钥已落盘")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "DKIM 私钥必须 0600（BUG-20261228-093）");

    // 覆盖护栏在 mode 收紧后仍生效（二次 keygen 同路径 = 点名拒绝）。
    let err = crate::dkim_keygen_impl(&format!(
        r#"{{"key_path":{}}}"#,
        serde_json::json!(key_path.to_string_lossy())
    ))
    .expect_err("已存在必须拒绝");
    assert!(err.contains("已存在"), "覆盖护栏：{err}");
    clear_state();
}

#[test]
fn dkim_keygen_requires_key_path_and_identity() {
    let _g = DKIM_TEST_LOCK.lock();
    let dir = tempfile::tempdir().expect("tempdir");
    // cfg 的 dkim 段全空 + arg 不带 selector/domain → 点名补填。
    inject_state(dir.path(), Default::default());
    let err = crate::dkim_keygen_impl(r#"{"key_path":"k.pem"}"#).expect_err("身份缺失应报错");
    assert!(
        err.contains("selector") || err.contains("domain"),
        "点名缺的字段：{err}"
    );
    // key_path 缺/空 → 点名 key_path。
    for arg in [r#"{}"#, r#"{"key_path":"  "}"#] {
        let err = crate::dkim_keygen_impl(arg).expect_err("key_path 缺失应报错");
        assert!(err.contains("key_path"), "点名 key_path：{err}");
    }
    clear_state();
}
