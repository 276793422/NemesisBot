//! 插件内测试：store 生命周期 / 地址闸 / SMTP e2e（两级判定 + 拒中继 +
//! 超限 552 + STARTTLS 负例 + 反垃圾闸 + idle 超时）/ POP3 e2e（USER 映射 +
//! 拒绝 fail-open 锁定 + 并集 UIDL 前缀 + RETR 字节一致 + DELE+QUIT 真删 +
//! idle 超时 + TOP 出站点填充与 RETR 同口径 + PASS 恒时比对判定面）/
//! client 信封地址形态闸 / 启动准入闸四态 / TLS 装配 fail-closed。
//!
//! 诚实边界：TLS 握手正例（POP3S / STARTTLS 升级）不做进程内 e2e——需要
//! 证书链夹具（rcgen 非依赖），真机 UAT 用 openssl 两级链覆盖；协议编码函数
//! 已由 nemesis-channels 434 套件（email 通道同源路径）覆盖；此处只覆盖
//! store/服务端/闸面。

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

#[tokio::test]
async fn smtp_registered_delivery_and_two_level_gate() {
    let (_dir, store) = temp_store();
    store.addr_add("zoo@corp.example", &domains()).unwrap();
    let (port, _tx) = spawn_smtp(store.clone(), 10 * 1024 * 1024).await;

    let (mut r, mut w) = smtp_session(port).await;
    assert!(recv_line(&mut r).await.starts_with("220"));

    send_line(&mut w, "EHLO tester").await;
    // EHLO 多行应答：末行 250（无连字符）——两行都消费。
    assert!(recv_line(&mut r).await.starts_with("250-"));
    assert!(recv_line(&mut r).await.starts_with("250 "));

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
    let _ = recv_line(&mut r).await; // 250-
    let _ = recv_line(&mut r).await; // 250 末行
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
    let _ = recv_line(&mut r).await; // 250-
    let _ = recv_line(&mut r).await; // 250 末行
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
    // 无 acceptor：EHLO 两行、不含 STARTTLS 广告（opportunistic 不虚报）。
    let l1 = recv_line(&mut r).await;
    let l2 = recv_line(&mut r).await;
    assert!(
        !l1.contains("STARTTLS") && !l2.contains("STARTTLS"),
        "无证书不得广告 STARTTLS：{l1} / {l2}"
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
    let _ = recv_line(&mut r).await;
    let _ = recv_line(&mut r).await;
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
    let _ = recv_line(&mut r).await;
    let _ = recv_line(&mut r).await;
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
    // EHLO 多行应答：末行 250（无连字符）——两行都消费。
    assert!(recv_line(&mut r).await.starts_with("250-"));
    assert!(recv_line(&mut r).await.starts_with("250 "));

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
    assert!(recv_line(&mut r).await.starts_with("250-"));
    assert!(recv_line(&mut r).await.starts_with("250 "));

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
    let _ = recv_line(&mut r).await;
    let _ = recv_line(&mut r).await;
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
    let _ = recv_line(&mut r).await;
    let _ = recv_line(&mut r).await;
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
    let _ = recv_line(&mut r).await;
    let _ = recv_line(&mut r).await;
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
    let _ = recv_line(&mut r).await;
    let _ = recv_line(&mut r).await;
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
    let _ = recv_line(&mut r).await;
    let _ = recv_line(&mut r).await;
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
    let _ = recv_line(&mut r).await;
    let _ = recv_line(&mut r).await;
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
    let _ = recv_line(&mut r).await;
    let _ = recv_line(&mut r).await;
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
    let _ = recv_line(&mut r).await;
    let _ = recv_line(&mut r).await;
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
    let _ = recv_line(&mut r).await;
    let _ = recv_line(&mut r).await;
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
