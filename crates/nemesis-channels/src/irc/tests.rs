use super::*;

/// 构造测试用总线发送端（broadcast::channel 是同步构造，不依赖 runtime）。
fn test_sender() -> tokio::sync::broadcast::Sender<InboundMessage> {
    tokio::sync::broadcast::channel(16).0
}

#[tokio::test]
async fn test_irc_channel_new_validates_server() {
    let config = IRCConfig {
        server: String::new(),
        use_tls: false,
        nick: "bot".to_string(),
        password: None,
        channel: "#test".to_string(),
        allow_from: Vec::new(),
        ..Default::default()
    };
    assert!(IRCChannel::new(config, test_sender()).is_err());
}

// BUG-20261221-047 回归锁：use_tls=true 构造期 loud 拒绝（幻影 TLS 键——
// 连接恒裸 TCP，默认 true 曾静默明文上送 PASS/会话）；false 放行。
#[test]
fn test_irc_new_rejects_use_tls_true() {
    let config = IRCConfig {
        server: "irc.libera.chat:6697".to_string(),
        use_tls: true,
        nick: "bot".to_string(),
        password: None,
        channel: "#test".to_string(),
        allow_from: Vec::new(),
        ..Default::default()
    };
    // IRCChannel 无 Debug，expect_err 不可用——match 取 Err。
    let err = match IRCChannel::new(config, test_sender()) {
        Err(e) => e,
        Ok(_) => panic!("use_tls=true 应被拒绝"),
    };
    assert!(
        err.to_string().contains("TLS 尚未实现") && err.to_string().contains("use_tls=false"),
        "错误应说明拒绝原因与明文显式出口: {err}"
    );
}

#[tokio::test]
async fn test_irc_channel_lifecycle() {
    let config = IRCConfig {
        server: "irc.libera.chat:6697".to_string(),
        use_tls: false,
        nick: "NemesisBot".to_string(),
        password: None,
        channel: "#nemesisbot".to_string(),
        allow_from: Vec::new(),
        ..Default::default()
    };
    let ch = IRCChannel::new(config, test_sender()).unwrap();
    assert_eq!(ch.name(), "irc");

    ch.start().await.unwrap();
    assert!(*ch.running.read());

    ch.stop().await.unwrap();
    assert!(!*ch.running.read());
}

#[test]
fn test_irc_reconnect_backoff_floors_zero() {
    // 0 值退避会让 sleep(0) 退化成紧循环 hammer 服务器（对齐 mqtt
    // reconnect_delay 下限 1 惯例）；装配层负值钳 0 后也落到此兜底。
    let config = IRCConfig {
        server: "irc.libera.chat:6697".to_string(),
        nick: "NemesisBot".to_string(),
        channel: "#nemesisbot".to_string(),
        reconnect_backoff_secs: 0,
        max_reconnect_backoff_secs: 0,
        // BUG-20261221-047：构造期拒绝幻影 TLS——Default 的 use_tls=true
        // 不能再透传，明文接入显式 false。
        use_tls: false,
        ..Default::default()
    };
    let ch = IRCChannel::new(config, test_sender()).unwrap();
    assert_eq!(
        ch.config.reconnect_backoff_secs, 1,
        "0 值退避必须抬到下限 1s"
    );
    assert_eq!(ch.config.max_reconnect_backoff_secs, 1);
}

#[test]
fn test_ensure_hash_prefix() {
    assert_eq!(ensure_hash_prefix("test"), "#test");
    assert_eq!(ensure_hash_prefix("#test"), "#test");
    assert_eq!(ensure_hash_prefix(""), "");
}

#[test]
fn test_split_message_short() {
    let lines = IRCChannel::split_message("hello", 400);
    assert_eq!(lines, vec!["hello"]);
}

#[test]
fn test_split_message_long() {
    let long = "a ".repeat(300);
    let lines = IRCChannel::split_message(&long, 400);
    assert!(lines.len() > 1);
    for line in &lines {
        assert!(line.len() <= 400);
    }
}

#[test]
fn test_extract_nick() {
    assert_eq!(
        IRCChannel::extract_nick_from_prefix("nick!user@host"),
        "nick"
    );
    assert_eq!(IRCChannel::extract_nick_from_prefix("nick"), "nick");
}

#[test]
fn test_build_registration() {
    let config = IRCConfig {
        server: "irc.libera.chat:6697".to_string(),
        use_tls: false,
        nick: "TestBot".to_string(),
        password: Some("secret".to_string()),
        channel: "#test".to_string(),
        allow_from: Vec::new(),
        ..Default::default()
    };
    let ch = IRCChannel::new(config, test_sender()).unwrap();
    let cmds = IRCChannel::build_registration(&ch.config);
    assert_eq!(cmds[0], "PASS secret");
    assert_eq!(cmds[1], "NICK TestBot");
    assert_eq!(cmds[2], "USER TestBot 0 * :NemesisBot");
}

#[test]
fn test_parse_irc_line() {
    let (prefix, command, params) =
        IRCChannel::parse_irc_line(":nick!user@host PRIVMSG #channel :hello");
    assert_eq!(prefix, Some("nick!user@host"));
    assert_eq!(command, "PRIVMSG");
    assert_eq!(params, "#channel :hello");
}

#[test]
fn test_parse_irc_line_no_prefix() {
    let (prefix, command, params) = IRCChannel::parse_irc_line("PING :12345");
    assert!(prefix.is_none());
    assert_eq!(command, "PING");
    assert_eq!(params, ":12345");
}

#[test]
fn test_handle_ping() {
    let pong = IRCChannel::handle_ping("PING :12345").unwrap();
    assert_eq!(pong, "PONG :12345");
}

#[test]
fn test_handle_ping_not_ping() {
    assert!(IRCChannel::handle_ping("PRIVMSG #test :hello").is_none());
}

#[test]
fn test_parse_privmsg() {
    let (target, content) = IRCChannel::parse_privmsg("#channel :hello world").unwrap();
    assert_eq!(target, "#channel");
    assert_eq!(content, "hello world");
}

#[test]
fn test_parse_privmsg_no_content() {
    assert!(IRCChannel::parse_privmsg("#channel").is_none());
}

// ---- Additional coverage tests for 95%+ ----

#[test]
fn test_parse_irc_line_prefix_only() {
    // Just a prefix with no command
    let (prefix, command, params) = IRCChannel::parse_irc_line(":nick!user@host");
    assert!(prefix.is_none());
    assert_eq!(command, "");
    assert_eq!(params, "");
}

#[test]
fn test_parse_irc_line_no_params() {
    let (prefix, command, params) = IRCChannel::parse_irc_line("QUIT");
    assert!(prefix.is_none());
    assert_eq!(command, "QUIT");
    assert_eq!(params, "");
}

#[test]
fn test_parse_irc_line_with_prefix_no_params() {
    let (prefix, command, params) = IRCChannel::parse_irc_line(":server.example.com 001");
    assert_eq!(prefix, Some("server.example.com"));
    assert_eq!(command, "001");
    assert_eq!(params, "");
}

#[test]
fn test_parse_privmsg_with_colons() {
    let (target, content) = IRCChannel::parse_privmsg("#channel :hello: world").unwrap();
    assert_eq!(target, "#channel");
    assert_eq!(content, "hello: world");
}

#[test]
fn test_extract_nick_no_bang() {
    assert_eq!(IRCChannel::extract_nick_from_prefix("justnick"), "justnick");
}

#[test]
fn test_build_registration_no_password() {
    let config = IRCConfig {
        server: "irc.libera.chat:6697".to_string(),
        use_tls: false,
        nick: "TestBot".to_string(),
        password: None,
        channel: "#test".to_string(),
        allow_from: Vec::new(),
        ..Default::default()
    };
    let ch = IRCChannel::new(config, test_sender()).unwrap();
    let cmds = IRCChannel::build_registration(&ch.config);
    assert_eq!(cmds[0], "NICK TestBot");
    assert_eq!(cmds[1], "USER TestBot 0 * :NemesisBot");
}

#[test]
fn test_ensure_hash_prefix_various() {
    assert_eq!(ensure_hash_prefix("channel"), "#channel");
    assert_eq!(ensure_hash_prefix("#channel"), "#channel");
    assert_eq!(ensure_hash_prefix("##double"), "##double");
}

#[test]
fn test_split_message_exact_limit() {
    let msg = "a".repeat(400);
    let lines = IRCChannel::split_message(&msg, 400);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].len(), 400);
}

#[test]
fn test_split_message_multiline() {
    // BUG-20261123-041 后契约：短多行消息按 \n 切分为独立行（旧断言
    // 「整段单块携带内嵌 \n」钉的正是行框架注入形态本身——writer 以
    // `{line}\r\n` 上 wire，嵌入 \n 即以 bot 身份注入任意 IRC 命令；
    // 旧注释「不按换行切」也与慢路径既有 rfind('\n') 纪律自相矛盾）。
    // 长度限制切分语义只对无换行的超长内容成立（test_split_message_long）。
    let msg = "line1\nline2\nline3";
    let lines = IRCChannel::split_message(msg, 400);
    assert_eq!(lines, vec!["line1", "line2", "line3"]);
}

/// 分隔符位于 idx 0（前导换行/空格的超长文）不产出空行——空 PRIVMSG 是
/// 协议违规（服务器回 412 ERR_NOTEXTGIVEN），且 send() 的 `?` 会让整条
/// 消息投递失败（discord 同款 BUG-20261121-044）。
#[test]
fn test_split_message_leading_separator_no_empty_line() {
    let long = format!("\n{}", "x".repeat(800));
    let lines = IRCChannel::split_message(&long, 400);
    assert!(!lines.is_empty());
    assert!(
        lines.iter().all(|l| !l.is_empty()),
        "空行会撞 412 ERR_NOTEXTGIVEN 且中断整条投递: {lines:?}"
    );

    // 空格前导同款。
    let long2 = format!(" {}", "y".repeat(800));
    let lines2 = IRCChannel::split_message(&long2, 400);
    assert!(lines2.iter().all(|l| !l.is_empty()));
}

#[test]
fn test_irc_config_default() {
    let cfg = IRCConfig::default();
    assert!(cfg.server.is_empty());
    assert!(cfg.use_tls);
    assert!(cfg.nick.is_empty());
    assert!(cfg.password.is_none());
    assert!(cfg.channel.is_empty());
    assert!(cfg.allow_from.is_empty());
}

#[test]
fn test_handle_ping_empty() {
    let result = IRCChannel::handle_ping("PING ");
    assert_eq!(result, Some("PONG ".to_string()));
}

// ----：收件黑洞（读循环无 PRIVMSG 分支，通道从未接线总线） ----

/// 起一个只推行的假 IRC 服务器（单连接）：accept 后先发 RPL_WELCOME greeting
/// （触发客户端 JOIN），再把 script 行一次写尽（客户端读循环按行处理，无
/// 请求-响应依赖），随后静读直到客户端断开（stop() 发 QUIT）。
async fn spawn_fake_irc(script: &[String]) -> std::net::SocketAddr {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let script = script.to_vec();
    tokio::spawn(async move {
        let (stream, _) = match listener.accept().await {
            Ok(v) => v,
            Err(_) => return,
        };
        let (rd, mut wr) = stream.into_split();
        let mut greeting = String::from(":srv.test 001 nb :Welcome to test\r\n");
        for line in &script {
            greeting.push_str(line);
        }
        if wr.write_all(greeting.as_bytes()).await.is_err() {
            return;
        }
        // 静读客户端行（JOIN/QUIT 等），直到对端关闭——保持连接活着让
        // 客户端读循环有机会处理 script 行。
        let mut rd = BufReader::new(rd);
        let mut line = String::new();
        loop {
            line.clear();
            if rd.read_line(&mut line).await.unwrap_or(0) == 0 {
                break;
            }
        }
    });
    addr
}

fn irc_config_for(addr: std::net::SocketAddr, allow_from: Vec<String>) -> IRCConfig {
    IRCConfig {
        server: addr.to_string(),
        use_tls: false,
        nick: "nb".to_string(),
        password: None,
        channel: "#test".to_string(),
        allow_from,
        reconnect_backoff_secs: 1,
        max_reconnect_backoff_secs: 2,
    }
}

/// 修复前红证形态：旧读循环的 match 没有 PRIVMSG 分支——消息落 `_ => {}`
/// 静默丢弃；构造器只收 1 个参数，收件发布面在修复前结构性不存在（本测试
/// 在旧源码下连编译都过不了）。修复后：频道 PRIVMSG 必须以 InboundMessage
/// 发布到总线，chat_id=频道名、sender_id=发送者昵称、session_key 带 irc: 前缀。
#[tokio::test]
async fn test_privmsg_publishes_inbound_to_bus() {
    let script = vec![":alice!u@h PRIVMSG #test :hello bot\r\n".to_string()];
    let addr = spawn_fake_irc(&script).await;
    let (tx, mut rx) = tokio::sync::broadcast::channel(16);
    let ch = IRCChannel::new(irc_config_for(addr, Vec::new()), tx).unwrap();
    ch.start().await.unwrap();

    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("connection loop must publish the PRIVMSG within 5s")
        .unwrap();
    assert_eq!(inbound.channel, "irc");
    assert_eq!(inbound.sender_id, "alice");
    assert_eq!(inbound.chat_id, "#test");
    assert_eq!(inbound.content, "hello bot");
    assert_eq!(inbound.session_key, "irc:#test");

    ch.stop().await.unwrap();
}

/// 私聊判别：target 是本 bot 当前昵称的 PRIVMSG 是私聊（query），chat_id
/// 必须取发送者昵称而非 target——否则回复会 PRIVMSG 给 bot 自己，私聊
/// 永远无法应答。IRC 昵称大小写不敏感，判别用等值忽略大小写。
/// BUG-20261115-015 扩展：身份键（chat_id/sender_id/session_key）按
/// irc_identity casemap 归一——同一昵称 "BoB"/"BOB" 变体必须收敛为同一
/// 会话（NTFS/APFS 文件名不敏感面，原大小写键会分裂会话且落盘互串）。
/// 第三帧验证 wiring 级收敛：target 大写 `NB` 照常进私聊臂（target 匹配
/// 不敏感），发送者昵称无论何种大小写，chat_id 恒为归一化形态。
#[tokio::test]
async fn test_privmsg_query_chat_id_takes_sender_nick() {
    let script = vec![
        ":alice!u@h PRIVMSG nb :query hi\r\n".to_string(),
        ":BoB!u@h PRIVMSG NB :cased query\r\n".to_string(),
        ":BOB!u@h PRIVMSG nb :third\r\n".to_string(),
    ];
    let addr = spawn_fake_irc(&script).await;
    let (tx, mut rx) = tokio::sync::broadcast::channel(16);
    let ch = IRCChannel::new(irc_config_for(addr, Vec::new()), tx).unwrap();
    ch.start().await.unwrap();

    let first = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("first query must be published within 5s")
        .unwrap();
    assert_eq!(first.chat_id, "alice");
    assert_eq!(first.sender_id, "alice");
    assert_eq!(first.content, "query hi");
    assert_eq!(first.session_key, "irc:alice");

    let second = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("second query must be published within 5s")
        .unwrap();
    assert_eq!(
        second.chat_id, "bob",
        "BUG-20261115-015: 身份键必须 casemap 归一（target 大写 NB 仍进私聊臂）"
    );
    assert_eq!(second.sender_id, "bob");

    let third = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("third query must be published within 5s")
        .unwrap();
    assert_eq!(
        third.chat_id, second.chat_id,
        "同昵称大小写变体必须收敛为同一会话（session 落盘互串回归锁）"
    );
    assert_eq!(third.session_key, second.session_key);

    ch.stop().await.unwrap();
}

/// 跨重连的 current_nick 复位回归锁：连接任务里 current_nick 只在 433 时
/// 递增、从不在重连时复位，而注册恒用 config.nick（build_registration）。
/// 场景：会话 1 撞 433 → bot 以 nb_ 运行；对端断开重连，原昵称已释放，
/// 会话 2 以 nb 注册成功（无 433）——current_nick 残留 nb_，私聊判别
/// （target == current_nick）全 miss：所有私聊折叠进一个 irc:nb 会话，
/// 回复 PRIVMSG 打给 bot 自己，发送者永远收不到应答。本测试起两连接假
/// 服务器：会话 1 驱动 433→nb_→001 后断开；会话 2 以 nb 注册并下发对
/// nb 的私聊；断言 chat_id 取发送者昵称（修复前红：chat_id=nb）。
#[tokio::test]
async fn test_pm_target_follows_nick_reset_on_reconnect() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        // 会话 1：NICK nb → 433 → NICK nb_ → 001 → 断开（驱动重连环）。
        {
            let (stream, _) = listener.accept().await.unwrap();
            let (rd, mut wr) = stream.into_split();
            let mut rd = BufReader::new(rd);
            let mut line = String::new();
            loop {
                line.clear();
                if rd.read_line(&mut line).await.unwrap_or(0) == 0 {
                    break;
                }
                let t = line.trim_end();
                if t.starts_with("NICK ") {
                    let nick = t.trim_start_matches("NICK ").to_string();
                    if nick == "nb" {
                        let _ = wr
                            .write_all(b":srv 433 * nb :Nickname is already in use\r\n")
                            .await;
                    } else {
                        // nb_：注册完成，主动断开驱动客户端重连。
                        let _ = wr.write_all(b":srv 001 nb_ :Welcome\r\n").await;
                        break;
                    }
                }
                // USER/JOIN 等不响应。
            }
            drop(rd);
            drop(wr);
        }
        // 会话 2：nb 已释放 → 以原名注册成功（无 433）→ 下发对 nb 的私聊。
        {
            let (stream, _) = listener.accept().await.unwrap();
            let (rd, mut wr) = stream.into_split();
            let mut rd = BufReader::new(rd);
            let mut line = String::new();
            loop {
                line.clear();
                if rd.read_line(&mut line).await.unwrap_or(0) == 0 {
                    break;
                }
                let t = line.trim_end();
                if t.starts_with("NICK ") {
                    let _ = wr.write_all(b":srv 001 nb :Welcome\r\n").await;
                    let _ = wr
                        .write_all(b":pmuser!u@h PRIVMSG nb :hello there\r\n")
                        .await;
                }
                // USER/JOIN 不响应。
            }
        }
    });

    let (tx, mut rx) = tokio::sync::broadcast::channel(16);
    let ch = IRCChannel::new(irc_config_for(addr, Vec::new()), tx).unwrap();
    ch.start().await.unwrap();

    let inbound = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
        .await
        .expect("session-2 PM must be published within 10s")
        .unwrap();
    assert_eq!(inbound.sender_id, "pmuser");
    assert_eq!(
        inbound.chat_id, "pmuser",
        "会话 2 以 nb 注册成功后私聊判别必须命中（current_nick 须随重连复位到注册昵称）；\
         残留 nb_ 会把 chat_id 判成 target=nb（bot 自己）: chat_id={}",
        inbound.chat_id
    );
    assert_eq!(inbound.session_key, "irc:pmuser");
    assert_eq!(inbound.content, "hello there");

    ch.stop().await.unwrap();
    server.await.unwrap();
}
/// 毒丸，读循环必须带帽丢弃跳过（游标对齐下一行行首、连接保活），后续
/// PRIVMSG 照常发布——修复前裸 read_line 把毒丸无界积累进内存（OOM 面）。
#[tokio::test]
async fn test_oversized_line_dropped_and_loop_survives() {
    let poison = "x".repeat(17 * 1024) + "\r\n";
    let script = vec![
        poison,
        ":alice!u@h PRIVMSG #test :after poison\r\n".to_string(),
    ];
    let addr = spawn_fake_irc(&script).await;
    let (tx, mut rx) = tokio::sync::broadcast::channel(16);
    let ch = IRCChannel::new(irc_config_for(addr, Vec::new()), tx).unwrap();
    ch.start().await.unwrap();

    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("loop must survive the poison line and publish the PRIVMSG within 5s")
        .unwrap();
    assert_eq!(inbound.sender_id, "alice");
    assert_eq!(inbound.content, "after poison");

    ch.stop().await.unwrap();
}

/// allow-list：非空白名单时不在名单内的发送者被拦——零总线发布。
/// 名单匹配发送者昵称（IRCConfig.allow_from 语义 "Allowed sender IDs"）。
#[tokio::test]
async fn test_privmsg_blocked_by_allow_list() {
    let script = vec![
        ":alice!u@h PRIVMSG #test :blocked msg\r\n".to_string(),
        ":bob!u@h PRIVMSG #test :allowed msg\r\n".to_string(),
    ];
    let addr = spawn_fake_irc(&script).await;
    let (tx, mut rx) = tokio::sync::broadcast::channel(16);
    let ch = IRCChannel::new(irc_config_for(addr, vec!["bob".to_string()]), tx).unwrap();
    ch.start().await.unwrap();

    // 唯一应到达的是 bob 的消息；alice 的被 allow-list 拦下。
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("bob's message must be published within 5s")
        .unwrap();
    assert_eq!(inbound.sender_id, "bob");
    assert_eq!(inbound.content, "allowed msg");

    // 短窗探针：alice 的消息不得在拦截后到达。
    let leaked = tokio::time::timeout(std::time::Duration::from_millis(300), rx.recv()).await;
    assert!(
        leaked.is_err(),
        "allow-listed sender must never reach the bus"
    );

    ch.stop().await.unwrap();
}

// ----：出站死路（连接任务从不装载共享写槽，send 恒报 not connected） ----

/// 起一个「读注册 → 回 001 → 持续收命令」的假 IRC 服务器，收工时把见过的
/// 全部客户端命令行回传（断言顺序不敏感：注册/JOIN/PRIVMSG 任意交错都算过）。
async fn spawn_fake_irc_interactive() -> (
    std::net::SocketAddr,
    tokio::sync::oneshot::Receiver<Vec<String>>,
) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (stream, _) = match listener.accept().await {
            Ok(v) => v,
            Err(_) => {
                let _ = tx.send(Vec::new());
                return;
            }
        };
        let (rd, mut wr) = stream.into_split();
        let mut reader = BufReader::new(rd);
        let mut commands = Vec::new();
        let mut welcomed = false;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            let mut line = String::new();
            let n = match tokio::time::timeout_at(deadline, reader.read_line(&mut line)).await {
                Ok(Ok(n)) => n,
                _ => break,
            };
            if n == 0 {
                break;
            }
            let trimmed = line.trim_end().to_string();
            if (trimmed.starts_with("NICK ") || trimmed.starts_with("USER ")) && !welcomed {
                welcomed = true;
                let _ = wr.write_all(b":srv.test 001 nb :Welcome\r\n").await;
            }
            let is_privmsg = trimmed.starts_with("PRIVMSG");
            commands.push(trimmed);
            if is_privmsg {
                break;
            }
        }
        let _ = tx.send(commands);
    });
    (addr, rx)
}

/// 红绿证：修复前连接任务的写半部是任务本地变量、共享写槽恒 None，
/// send() 恒报「IRC not connected」（出站从未通过）；修复后连接建立即装载
/// 写槽，PRIVMSG 必须原样到达服务器。
#[tokio::test]
async fn test_bug299_send_delivers_privmsg_over_real_connection() {
    let (addr, cmd_rx) = spawn_fake_irc_interactive().await;
    let ch = IRCChannel::new(irc_config_for(addr, Vec::new()), test_sender()).unwrap();
    ch.start().await.unwrap();

    // chat_id 空 → target=频道名（send() 缺省语义）；连接建立有竞态窗口
    // （start 返回 ≠ 连接已建立），失败短退避重试直至可写。
    let msg = OutboundMessage {
        channel: "irc".to_string(),
        chat_id: String::new(),
        content: "hello from test".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let mut sent = false;
    for _ in 0..60 {
        if ch.send(msg.clone()).await.is_ok() {
            sent = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        sent,
        "BUG-20261102-299: send must succeed once the connection loop loads the shared writer slot"
    );

    let commands = tokio::time::timeout(std::time::Duration::from_secs(10), cmd_rx)
        .await
        .expect("server must see PRIVMSG within 10s")
        .unwrap();
    assert!(
        commands.iter().any(|c| c.starts_with("NICK ")),
        "registration NICK missing: {commands:?}"
    );
    assert!(
        commands.iter().any(|c| c.starts_with("USER ")),
        "registration USER missing: {commands:?}"
    );
    assert!(
        commands
            .iter()
            .any(|c| c == "PRIVMSG #test :hello from test"),
        "PRIVMSG must reach the server verbatim: {commands:?}"
    );

    ch.stop().await.unwrap();
}

// ----：停摆对端写必须有界（串行派发管线冻结面） ----

/// 永不完成的 writer（poll_write 恒 Pending）——停摆对端的确定性替身。
/// Windows loopback TCP 的缓冲自调连显式 SO_SNDBUF/SO_RCVBUF 收窄都不认
/// （实测 256MB 载荷都被整体吃下，stall 不成立）——内核行为面不可依赖，
/// 超时机制用 mock 驱动（全平台确定性）；真实 TCP 停摆面由下方 cfg(unix)
/// 用例在 Linux nightly 兜底（Linux 尊重缓冲收窄）。
struct NeverWritableWriter;

impl tokio::io::AsyncWrite for NeverWritableWriter {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        _buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::task::Poll::Pending
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Pending
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// 即写即成的 writer（成功臂 sanity：write_all+flush 全通过 → Ok）。
struct AlwaysWritableWriter;

impl tokio::io::AsyncWrite for AlwaysWritableWriter {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::task::Poll::Ready(Ok(buf.len()))
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// 核心机制（全平台确定性）：停摆 writer 上带超时写必须在注入窗内
/// 诚实报 TimedOut——旧代码此处是裸 write_all+flush，无界挂起。
#[tokio::test]
async fn test_bug300_write_command_bounded_times_out_on_never_writable() {
    let mut w = NeverWritableWriter;
    let t0 = std::time::Instant::now();
    let result = IRCChannel::write_command_bounded(
        &mut w,
        "PRIVMSG #test :hi",
        std::time::Duration::from_millis(400),
    )
    .await;
    let elapsed = t0.elapsed();

    let err = result.expect_err("never-writable write must surface a timeout, not hang");
    assert!(err.to_string().contains("timed out"), "error: {err}");
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "timeout must bound the write, took {elapsed:?}"
    );
}

/// 成功臂 sanity：可写 writer 上 write_all+flush 全通过 → Ok（有界写
/// 不得改变正常路径行为）。
#[tokio::test]
async fn test_bug300_write_command_bounded_ok_on_writable() {
    let mut w = AlwaysWritableWriter;
    let result = IRCChannel::write_command_bounded(
        &mut w,
        "PRIVMSG #test :hi",
        std::time::Duration::from_millis(400),
    )
    .await;
    assert!(result.is_ok());
}

/// 真实 TCP 停摆面（Linux nightly 兜底）：对端 accept 后不读 + 256MB
/// 载荷（理论极限口径超限一切现实默认缓冲）→ write 必然挂起，短注入
/// 超时内诚实报错且 writer 不回场（半残不回槽）。Windows loopback 缓冲
/// 自调不认收窄（stall 不成立），故 cfg(unix)。
#[cfg(unix)]
#[tokio::test]
async fn test_bug300_send_raw_timeout_bounded_on_stalled_peer() {
    // 显式收窄两侧缓冲（SO_RCVBUF 必须 bind 前设置才参与窗口缩放协商；
    // Linux 尊重收窄——4KB SNDBUF + 4KB 窗口 << 256MB 载荷 → 必然挂起）。
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.set_recv_buffer_size(4096).unwrap();
    socket
        .bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
        .unwrap();
    let listener = socket.listen(1).unwrap();
    let addr = listener.local_addr().unwrap();
    let _holder = tokio::spawn(async move {
        let (_sock, _) = listener.accept().await.unwrap();
        // 握住 socket 故意不读（停摆形态），存活到测试运行时结束
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
    });
    let stream = {
        let client = tokio::net::TcpSocket::new_v4().unwrap();
        client.set_send_buffer_size(4096).unwrap();
        client.connect(addr).await.unwrap()
    };
    let (_rd, wr) = tokio::io::split(stream);
    let cfg = IRCConfig {
        server: addr.to_string(),
        use_tls: false,
        nick: "nb".to_string(),
        password: None,
        channel: "#test".to_string(),
        allow_from: Vec::new(),
        reconnect_backoff_secs: 1,
        max_reconnect_backoff_secs: 2,
    };
    let ch = IRCChannel::new(cfg, test_sender()).unwrap();
    *ch.writer.lock() = Some(IRCWriter { writer: wr });

    let big = "x".repeat(256 * 1024 * 1024);
    let t0 = std::time::Instant::now();
    let result =
        IRCChannel::send_raw_with_timeout(&ch.writer, &big, std::time::Duration::from_millis(400))
            .await;
    let elapsed = t0.elapsed();

    let err = result.expect_err("stalled write must surface a timeout, not hang");
    assert!(err.to_string().contains("timed out"), "error: {err}");
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "timeout must bound the write, took {elapsed:?}"
    );
    assert!(
        ch.writer.lock().is_none(),
        "writer must stay consumed after timeout (half-written state must not re-enter the slot)"
    );
}

/// 未连接形态：拿不到 writer 有界退避（500ms 重试窗 + 余量）后诚实报错，
/// 不得无限挂起——出站派发管线面对「从未连接」同样保持有界。
#[tokio::test]
async fn test_bug300_send_raw_not_connected_errors_within_retry_window() {
    let cfg = IRCConfig {
        server: "127.0.0.1:1".to_string(),
        use_tls: false,
        nick: "nb".to_string(),
        password: None,
        channel: "#test".to_string(),
        allow_from: Vec::new(),
        reconnect_backoff_secs: 1,
        max_reconnect_backoff_secs: 2,
    };
    let ch = IRCChannel::new(cfg, test_sender()).unwrap();
    let t0 = std::time::Instant::now();
    let result = ch.send_raw("PRIVMSG #test :hi").await;
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not connected"));
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(5),
        "not-connected path must fail within the bounded retry window"
    );
}

// ---- BUG-20261115-015：IRC 身份键 casemap 归一（email + irc 同族修复） ----

/// 昵称/频道身份键按 RFC 1459 口径（ASCII 子集，与本文件
/// eq_ignore_ascii_case 先例同族）大小写归一：同昵称变体必须收敛为
/// 同一会话，否则 NTFS/APFS 文件名不敏感面 session 落盘互串。
#[test]
fn test_irc_identity_casefold_converges_variants() {
    assert_eq!(IRCChannel::irc_identity("Alice"), "alice");
    assert_eq!(IRCChannel::irc_identity("#Go"), "#go");
    assert_eq!(
        IRCChannel::irc_identity("Alice"),
        IRCChannel::irc_identity("aLiCe")
    );
    assert_eq!(IRCChannel::irc_identity("unknown"), "unknown");
}

/// allow_from 条目侧同口径 casemap：身份键已归一（irc_identity），
/// BaseChannel 固有 is_allowed 是精确 == 比较——条目不归一会错杀
/// 归一化后的合法身份。
#[test]
fn test_irc_allow_from_casefolded() {
    let cfg = IRCConfig {
        server: "irc.example.com:6697".to_string(),
        use_tls: false,
        nick: "nb".to_string(),
        password: None,
        channel: "#test".to_string(),
        allow_from: vec!["Alice".to_string()],
        reconnect_backoff_secs: 1,
        max_reconnect_backoff_secs: 2,
    };
    let ch = IRCChannel::new(cfg, test_sender()).unwrap();
    // 归一化身份（入站实际传入形态）命中原大小写条目
    assert!(ch.base.is_allowed("alice"));
    // 非白名单昵称仍被拒
    assert!(!ch.base.is_allowed("mallory"));
}

// --- BUG-20261123-041：IRC 行框架注入回归锁 -------------------------------
// wire 形态 = `format!("{command}\r\n")`，内容段内嵌 `\n` 即以 bot 身份
// 注入任意 IRC 命令。split_message 两处快路径此前整段直推。

#[test]
fn test_split_message_short_embedded_newline_is_split() {
    // 入口快路径：短文（<= max_len）内嵌 \n 必须切分。修复前返回单段
    // 含 \n——上 wire 后 "hello\r\n" 行终止、第二行 "PRIVMSG #evil :x"
    // 变成裸命令（行框架注入）。
    let lines = IRCChannel::split_message("hello\nPRIVMSG #evil :x", 400);
    assert_eq!(lines, vec!["hello", "PRIVMSG #evil :x"]);
    for line in &lines {
        assert!(!line.contains('\n'), "分段不得携带 \\n: {line:?}");
    }
}

#[test]
fn test_split_message_tail_fast_path_splits_newlines() {
    // 循环内快路径：慢路径吃掉 "abcdefghij" 后尾段 "\nevilcmd" 落入
    // remaining.len() <= max_len 分支。修复前整段直推 → wire 上
    // "PRIVMSG #c :\nevilcmd\r\n"（\n 终止本行，"evilcmd" 成裸命令）。
    let lines = IRCChannel::split_message("abcdefghij\nevilcmd", 10);
    assert_eq!(lines, vec!["abcdefghij", "evilcmd"]);
    for line in &lines {
        assert!(!line.contains('\n'));
    }
}

#[test]
fn test_split_message_all_newlines_yields_empty() {
    // 空段跳过纪律（与慢路径 idx>0 / split_message_utf16 filter(>0) 同族）：
    // 全换行内容不产生空 PRIVMSG（412 ERR_NOTEXTGIVEN 协议违规）。
    let lines = IRCChannel::split_message("\n\n", 400);
    assert!(lines.is_empty());
}

#[test]
fn test_build_registration_strips_crlf_from_credentials() {
    // R737 同族：config 值（password/nick）含 CR/LF 时剥除，注册命令行
    // 不得携带行框架终止符。
    let config = IRCConfig {
        server: "irc.libera.chat:6697".to_string(),
        use_tls: true,
        nick: "Bot\nNICK evil".to_string(),
        password: Some("secret\r\nQUIT :x".to_string()),
        channel: "#test".to_string(),
        allow_from: Vec::new(),
        ..Default::default()
    };
    let cmds = IRCChannel::build_registration(&config);
    assert_eq!(cmds[0], "PASS secretQUIT :x");
    assert_eq!(cmds[1], "NICK BotNICK evil");
    assert_eq!(cmds[2], "USER BotNICK evil 0 * :NemesisBot");
    for cmd in &cmds {
        assert!(
            !cmd.contains('\r') && !cmd.contains('\n'),
            "注册命令行不得携带 CR/LF: {cmd:?}"
        );
    }
}

/// BUG-20261125-019 回归锁：start/stop 必须维护 base running 旗标（trait
/// is_running 契约面——manager 的 start_all 守卫 / any_channel_running /
/// status 上报三消费点都读它，恒 false 时三面对本通道全部失真）；二次
/// start 走幂等守卫诚实跳过（不 spawn 第二个连接循环）。server 指 loopback
/// 死端口（TCP connect 立即拒绝，零外网；连接循环后台退避重连为非阻断
/// 分支，stop 后 running=false 使循环在下一个退避周期退出）。
#[tokio::test]
async fn b019_start_stop_maintain_base_running_flag_and_guard_duplicate_start() {
    let config = IRCConfig {
        server: "127.0.0.1:1".to_string(),
        use_tls: false,
        nick: "nb".to_string(),
        password: None,
        channel: "#test".to_string(),
        allow_from: Vec::new(),
        reconnect_backoff_secs: 1,
        max_reconnect_backoff_secs: 2,
    };
    let (tx, _) = tokio::sync::broadcast::channel(16);
    let ch = IRCChannel::new(config, tx).unwrap();
    assert!(!ch.base.is_running());

    ch.start().await.unwrap();
    assert!(
        ch.base.is_running(),
        "start 成功后 trait is_running 必须为 true（BUG-20261125-019）"
    );
    assert!(*ch.running.read());

    // 幂等守卫：已运行时二次 start 诚实跳过（不 spawn 第二个连接循环）。
    ch.start().await.unwrap();
    assert!(ch.base.is_running());

    ch.stop().await.unwrap();
    assert!(
        !ch.base.is_running(),
        "stop 后 trait is_running 必须为 false"
    );
    assert!(!*ch.running.read());
}
// ---------------------------------------------------------------------------
// D4-A 批次一（R6110 立案，2026-12-14 用户裁决 A）：peer_kind/peer_id 路由
// 元数据契约履约回归——群聊恒 per-peer（session_key 含 peerID），私聊
// direct（dm_scope Main 设计不动）。
// ---------------------------------------------------------------------------

#[test]
fn test_peer_routing_metadata() {
    // 频道消息：peer=group+频道名。
    let m = IRCChannel::peer_routing_metadata(true, "#chan1");
    assert_eq!(m.get("peer_kind").unwrap(), "group");
    assert_eq!(m.get("peer_id").unwrap(), "#chan1");

    // 私聊：peer=direct+发送者昵称。
    let m2 = IRCChannel::peer_routing_metadata(false, "alice");
    assert_eq!(m2.get("peer_kind").unwrap(), "direct");
    assert_eq!(m2.get("peer_id").unwrap(), "alice");
}
