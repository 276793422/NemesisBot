//! 协议客户端测试：真 TCP（假桌宠 / 原始服务），端口文件全部落临时目录
//! （不碰全局落点）。

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::testutil::{FAKE_PET_VERSION, FakePet, Greeting, TempDir, raw_server};

const CMD_TIMEOUT: Duration = Duration::from_secs(2);

fn read_port_of(file: &std::path::Path) -> u16 {
    read_port(file).expect("端口文件里应有端口")
}

#[test]
fn read_port_parses_plain_port_text() {
    let tmp = TempDir::new("read-port");
    let file = tmp.join("pet.port");
    assert_eq!(read_port(&file), None, "文件缺席 = None");
    let cases = [
        ("43111", Some(43111)),
        (" 43111 \r\n", Some(43111)),
        ("0", None),
        ("65536", None),
        ("abc", None),
        ("", None),
    ];
    for (text, want) in cases {
        std::fs::write(&file, text).expect("写端口文件");
        assert_eq!(read_port(&file), want, "文本 {text:?}");
    }
}

#[test]
fn request_classifies_pet_replies() {
    let tmp = TempDir::new("request");
    let file = tmp.join("pet.port");
    let pet = FakePet::start(&file, 4242);
    let port = read_port_of(&file);

    // ok:true = Ok
    let Reply::Ok(reply) = request(port, STATE_LINE, CMD_TIMEOUT) else {
        panic!("正常应答应为 Ok");
    };
    assert_eq!(reply["state"]["pid"], json!(4242));

    // ok:false（桌宠处理了并拒绝）= Err
    pet.set_rejecting(true);
    match request(port, r#"{"action":"nope"}"#, CMD_TIMEOUT) {
        Reply::Err(reply) => assert_eq!(reply["err"], json!("no such action")),
        other => panic!("拒绝应答应为 Err，实际 {other:?}"),
    }
    pet.set_rejecting(false);

    // 桌宠侧超时帧 = Timeout（指令已送达，等它恢复后生效）。分类只看错误码
    // `timeout`——上面的普通拒绝帧归 Err 即反例
    pet.set_suspended(true);
    assert!(
        matches!(request(port, STATE_LINE, CMD_TIMEOUT), Reply::Timeout),
        "挂起态应为 Timeout"
    );
    pet.set_suspended(false);

    // 短连接免握手：首行就是命令
    let commands = pet.commands();
    assert_eq!(commands[0], STATE_LINE);
    assert!(
        commands.iter().all(|line| !line.contains("hello")),
        "短连接不应握手：{commands:?}"
    );
}

#[test]
fn request_skips_event_frames_before_the_reply() {
    let tmp = TempDir::new("skip-events");
    let file = tmp.join("pet.port");
    let pet = FakePet::start(&file, 4243);
    pet.set_chatty(true);
    let port = read_port_of(&file);

    let Reply::Ok(reply) = request(port, STATE_LINE, CMD_TIMEOUT) else {
        panic!("事件帧不应抢在应答前被当成结果");
    };
    assert_eq!(reply["state"]["pid"], json!(4243));
}

#[test]
fn request_is_unreachable_when_the_pet_does_not_answer() {
    let tmp = TempDir::new("unreachable");
    let file = tmp.join("pet.port");
    let pet = FakePet::start(&file, 4244);
    let port = read_port_of(&file);

    // 半开连接：什么都不回 → 等满超时
    pet.set_muted(true);
    let started = Instant::now();
    match request(port, STATE_LINE, Duration::from_millis(300)) {
        Reply::Unreachable(why) => assert!(why.contains("超时"), "{why}"),
        other => panic!("半开连接应为 Unreachable，实际 {other:?}"),
    }
    assert!(
        started.elapsed() >= Duration::from_millis(280),
        "应等满超时"
    );
    pet.set_muted(false);

    // 桌宠没了（端口文件还在）→ 连不上
    pet.kill();
    std::thread::sleep(Duration::from_millis(50));
    match request(port, STATE_LINE, CMD_TIMEOUT) {
        Reply::Unreachable(why) => assert!(why.contains("连接桌宠失败"), "{why}"),
        other => panic!("桌宠不在应为 Unreachable，实际 {other:?}"),
    }
}

#[test]
fn probe_reports_alive_suspended_and_gone() {
    let tmp = TempDir::new("probe");
    let file = tmp.join("pet.port");
    let timing = Timing::default();
    assert_eq!(probe(&file, &timing), Probe::Gone, "端口文件缺席");

    std::fs::write(&file, "not-a-port").expect("写坏端口文件");
    assert_eq!(probe(&file, &timing), Probe::Gone, "端口文件坏了");

    let pet = FakePet::start(&file, 4245);
    let port = read_port_of(&file);
    let info = PetInfo {
        port,
        pid: 4245,
        managed: true,
        version: FAKE_PET_VERSION.into(),
    };
    assert_eq!(probe(&file, &timing), Probe::Alive(info.clone()));
    assert_eq!(probe_port(port, &timing), Probe::Alive(info.clone()));

    // 引擎挂起：握手成立、state 超时帧 → 挂起态（不是 Gone，不能据此重拉）
    pet.set_suspended(true);
    assert_eq!(
        probe(&file, &timing),
        Probe::Unresponsive { port },
        "引擎挂起应归挂起态"
    );
    pet.set_suspended(false);

    // 引擎静默（半开 / 服务线程停摆）：握手回过之后就不应答了。探测层
    // 分不清静默和挂起，也不该分——凭静默重拉会造出双实例，一律归挂起态
    pet.set_muted(true);
    assert_eq!(
        probe(&file, &timing),
        Probe::Unresponsive { port },
        "连上却不回话 = 在场但挂起"
    );
    pet.set_muted(false);

    pet.set_rejecting(true);
    assert_eq!(probe(&file, &timing), Probe::Gone, "state 被拒 = 不在场");
    pet.set_rejecting(false);

    pet.set_state_line(Some(r#"{"ok":true,"state":{"status":"idle"}}"#));
    assert_eq!(
        probe(&file, &timing),
        Probe::Gone,
        "state 没有 pid = 不在场"
    );
    pet.set_state_line(None);

    // 崩溃后端口文件还在（真桌宠退出不删它）
    pet.kill();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(probe(&file, &timing), Probe::Gone, "端口文件陈旧 = 不在场");
}

#[test]
fn probe_rejects_foreign_line_protocols() {
    let tmp = TempDir::new("probe-foreign");
    for greeting in [Greeting::Foreign, Greeting::Slam] {
        let file = tmp.join(format!("pet-{greeting:?}.port").as_str());
        let _pet = FakePet::start_with(&file, 4246, greeting);
        assert_eq!(
            probe(&file, &Timing::default()),
            Probe::Gone,
            "握手签名对不上（{greeting:?}）"
        );
    }
}

#[test]
fn state_reply_shape_is_validated() {
    let full = json!({"ok":true,"state":{"pid":7,"managed":false,"version":"1.2.3"}});
    assert_eq!(
        parse_state(5100, &full),
        Some(PetInfo {
            port: 5100,
            pid: 7,
            managed: false,
            version: "1.2.3".into()
        })
    );
    for bad in [
        json!({"ok":true}),
        json!({"ok":true,"state":{}}),
        json!({"ok":true,"state":{"pid":0}}),
        json!({"ok":true,"state":{"pid":"7"}}),
        json!({"ok":true,"state":{"pid":u64::MAX}}),
    ] {
        assert_eq!(parse_state(5100, &bad), None, "{bad}");
    }
    // managed / version 缺席给保守默认
    assert_eq!(
        parse_state(5100, &json!({"ok":true,"state":{"pid":9}})),
        Some(PetInfo {
            port: 5100,
            pid: 9,
            managed: false,
            version: String::new()
        })
    );
}

#[test]
fn supervisor_connection_separates_events_from_replies() {
    let tmp = TempDir::new("supervisor");
    let file = tmp.join("pet.port");
    let pet = FakePet::start(&file, 4247);
    let port = read_port_of(&file);
    let timing = Timing::default();

    let mut conn = SupervisorConn::connect(port, &timing).expect("监督者握手");
    assert_eq!(
        pet.commands()[0],
        r#"{"hello":"supervisor"}"#,
        "首行认领监督者身份（桌宠侧租约按它计数）"
    );
    assert!(!conn.has_inflight());

    // 首读：应答帧清掉在途标记，且有数据时不等满 tick
    conn.request_state().expect("发首读");
    assert!(conn.has_inflight());
    let started = Instant::now();
    let Poll::Reply(reply) = conn.poll(&timing).expect("首读") else {
        panic!("首读应是 state 应答");
    };
    assert_eq!(reply["state"]["pid"], json!(4247));
    assert!(!conn.has_inflight(), "应答回来后在途清零");
    assert!(started.elapsed() < timing.event_tick, "有数据时不等满 tick");

    // 事件帧与应答帧分开
    pet.broadcast(&json!({"event":"show"}));
    let Poll::Event(event) = conn.poll(&timing).expect("读事件") else {
        panic!("应读到事件帧");
    };
    assert_eq!(event["event"], json!("show"));

    // 空闲 tick
    let started = Instant::now();
    assert_eq!(conn.poll(&timing).expect("空闲 tick"), Poll::Idle);
    assert!(started.elapsed() >= timing.event_tick, "空闲时等满 tick");

    // 保活无应答：在途超时可判定
    pet.set_muted(true);
    conn.request_state().expect("发保活");
    assert!(!conn.inflight_expired(&timing));
    std::thread::sleep(timing.keepalive_timeout + Duration::from_millis(30));
    assert!(conn.inflight_expired(&timing), "保活超时应可判定");
}

#[test]
fn supervisor_handshake_rejects_non_pet_endpoints() {
    let timing = Timing::default();

    // 握手应答不是精确的 {"ok":true}
    let port = raw_server(|mut stream| {
        let _ = stream.write_all(b"{\"ok\":false}\n");
        std::thread::sleep(Duration::from_millis(200));
    });
    assert!(
        SupervisorConn::connect(port, &timing).is_err(),
        "应答签名不符应拒绝"
    );

    // 接受连接后立刻关闭
    let port = raw_server(drop);
    assert!(
        SupervisorConn::connect(port, &timing).is_err(),
        "连接被关应报错"
    );

    // 一直不应答：握手超时。先把客户端发来的字节吸干净（close 带未读
    // 数据会触发 RST，Windows 上会把对端已缓冲的数据一起冲掉），再撑到
    // 客户端的 probe_hello_timeout 窗口之外——保证客户端按超时路径收场。
    let hello_timeout = timing.probe_hello_timeout;
    let port = raw_server(move |mut stream| {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
        let mut buf = [0u8; 512];
        loop {
            match stream.read(&mut buf) {
                Ok(n) if n > 0 => {}
                _ => break,
            }
        }
        std::thread::sleep(hello_timeout + Duration::from_millis(400));
    });
    let started = Instant::now();
    assert!(
        SupervisorConn::connect(port, &timing).is_err(),
        "握手不应答应超时"
    );
    assert!(started.elapsed() >= timing.probe_hello_timeout);
}

#[test]
fn oversized_and_unterminated_lines_are_handled() {
    // 超过 1MB 的行：报错而不是吞掉内存
    let port = raw_server(|mut stream| {
        let chunk = vec![b'x'; 64 * 1024];
        let _ = stream.write_all(b"{\"ok\":true,\"pad\":\"");
        for _ in 0..16 {
            if stream.write_all(&chunk).is_err() {
                return;
            }
        }
        let _ = stream.write_all(b"\"}\n");
        std::thread::sleep(Duration::from_millis(300));
    });
    match request(port, STATE_LINE, CMD_TIMEOUT) {
        Reply::Unreachable(why) => assert!(why.contains("上限"), "{why}"),
        other => panic!("超长行应为 Unreachable，实际 {other:?}"),
    }

    // 最后一行没有换行符、对端随即关闭：残行照样交付。收尾前把客户端
    // 发来的字节吸干净——close 带未读数据会触发 RST（Windows 上会把
    // 对端已缓冲的应答一起冲掉），残行交付就变成了连接错误。
    let port = raw_server(|mut stream| {
        let _ = stream.write_all(br#"{"ok":true,"queued":1}"#);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(150)));
        let mut buf = [0u8; 512];
        loop {
            match stream.read(&mut buf) {
                Ok(n) if n > 0 => {}
                _ => break,
            }
        }
    });
    match request(port, r#"{"action":"say"}"#, CMD_TIMEOUT) {
        Reply::Ok(reply) => assert_eq!(reply["queued"], json!(1)),
        other => panic!("无换行残行应交付，实际 {other:?}"),
    }
}

#[test]
fn handshake_tolerates_event_frames_before_the_ack() {
    // BUG-20261224-007：服务端把连接挂进广播表与写握手应答不在同一原子段，
    // 握手窗口内的广播（quit/action/show…）会抢在 {"ok":true} 前成为对端
    // 读到的首行。握手读方不许把事件帧当成签名对不上——否则健康桌宠被
    // 误判不在场，触发重拉风暴或连接丢弃。探测与监督者在此验证（通道在
    // nemesis-channels 的 desktoppet 测试里，服务端次序在 pet 的 chat 测试里）。
    let timing = Timing::default();
    let probe_port_no = raw_server(|mut s| {
        let _ = s.write_all(b"{\"event\":\"action\",\"name\":\"wave\"}\n");
        let _ = s.write_all(b"{\"ok\":true}\n");
        let _ = s.write_all(
            b"{\"ok\":true,\"state\":{\"pid\":77,\"managed\":true,\"version\":\"9.9.9-fake\"}}\n",
        );
        // 吸干净客户端发来的握手/状态请求再收尾：close 带未读数据触发 RST
        // （Windows 会把对端已缓冲的应答一起冲掉），客户端就读不到三行
        let _ = s.set_read_timeout(Some(Duration::from_millis(150)));
        let mut buf = [0u8; 512];
        loop {
            match s.read(&mut buf) {
                Ok(n) if n > 0 => {}
                _ => break,
            }
        }
        std::thread::sleep(Duration::from_millis(400));
    });
    let info = PetInfo {
        port: probe_port_no,
        pid: 77,
        managed: true,
        version: FAKE_PET_VERSION.into(),
    };
    assert_eq!(
        probe_port(probe_port_no, &timing),
        Probe::Alive(info),
        "事件帧先到不许判不在场（会触发重拉）"
    );

    let sup_port = raw_server(|mut s| {
        let _ = s.write_all(b"{\"event\":\"quit\"}\n");
        let _ = s.write_all(b"{\"ok\":true}\n");
        // 同上：吸干净握手行再收尾，避免 RST 冲掉已缓冲的应答
        let _ = s.set_read_timeout(Some(Duration::from_millis(150)));
        let mut buf = [0u8; 512];
        loop {
            match s.read(&mut buf) {
                Ok(n) if n > 0 => {}
                _ => break,
            }
        }
        std::thread::sleep(Duration::from_millis(400));
    });
    assert!(
        SupervisorConn::connect(sup_port, &timing).is_ok(),
        "监督者握手不许被事件帧打断"
    );

    // 事件帧先到、签名一直不来：探测归挂起态（在场但不应答；判 Gone 会
    // 重拉出双实例），监督者按超时错误返回
    let slow = Timing {
        probe_hello_timeout: Duration::from_millis(300),
        ..Timing::default()
    };
    let quiet_port = raw_server(|mut s| {
        let _ = s.write_all(b"{\"event\":\"action\",\"name\":\"jump\"}\n");
        std::thread::sleep(Duration::from_millis(1500));
    });
    assert_eq!(
        probe_port(quiet_port, &slow),
        Probe::Unresponsive { port: quiet_port },
        "事件帧之后仍无签名 = 在场但不应答"
    );
    let err = match SupervisorConn::connect(quiet_port, &slow) {
        Err(e) => e,
        Ok(_) => panic!("签名一直不来应按超时错误返回"),
    };
    assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err}");
}
