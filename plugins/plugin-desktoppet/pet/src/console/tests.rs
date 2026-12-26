//! 控制台读线程单步回归锁（BUG-20261226-034）。

use std::io::{BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::thread;

use super::read_console_message;
use crate::server::MAX_LINE_BYTES;

/// 起一对回环连接：返回（控制台侧 = 主动连出的一条连接, 对端写入句柄）。
fn loopback_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let console_side = TcpStream::connect(addr).expect("connect loopback");
    let (peer, _) = listener.accept().expect("accept loopback");
    (console_side, peer)
}

#[test]
fn oversized_server_line_is_skipped_and_connection_survives() {
    let (console_side, mut peer) = loopback_pair();
    let writer = thread::spawn(move || {
        // 超帽行（帽 + 16 字节）→ 其后一条合法状态行 → 半关闭发 FIN
        let mut flood = vec![b'x'; MAX_LINE_BYTES + 16];
        flood.push(b'\n');
        peer.write_all(&flood).expect("write flood");
        peer.write_all(b"{\"state\":{\"status\":\"ok\"}}\n")
            .expect("write state");
        let _ = peer.shutdown(Shutdown::Write);
    });
    let mut reader = BufReader::new(console_side);
    let mut line = String::new();
    // 超帽行跳过、连接保活：首个交付 = 其后的合法状态行
    let v = read_console_message(&mut reader, &mut line).expect("state line delivered");
    assert_eq!(
        v.get("state")
            .and_then(|s| s.get("status"))
            .and_then(|s| s.as_str()),
        Some("ok")
    );
    // 内存有界：超帽行不驻留行缓冲（裸 read_line 会把整条超帽行积累进来）
    assert!(
        line.capacity() <= MAX_LINE_BYTES,
        "line buffer retained {} bytes (cap {MAX_LINE_BYTES})",
        line.capacity()
    );
    // 对端关闭 → None（读线程据此退出并发 Disconnected）
    assert!(read_console_message(&mut reader, &mut line).is_none());
    writer.join().expect("writer thread");
}

#[test]
fn non_json_line_skipped_and_unterminated_tail_delivered_before_eof() {
    let (console_side, mut peer) = loopback_pair();
    let writer = thread::spawn(move || {
        peer.write_all(b"not-json\n{\"event\":\"show\"}\n{\"state\":{\"a\":1}}")
            .expect("write");
        let _ = peer.shutdown(Shutdown::Write);
    });
    let mut reader = BufReader::new(console_side);
    let mut line = String::new();
    // 非 JSON 行跳过
    let v1 = read_console_message(&mut reader, &mut line).expect("event line");
    assert_eq!(v1.get("event").and_then(|e| e.as_str()), Some("show"));
    // 无换行收尾的末行先交付（旧 read_line 的 Ok(n>0) 同语义），其后才是 EOF
    let v2 = read_console_message(&mut reader, &mut line).expect("unterminated tail");
    assert_eq!(
        v2.get("state")
            .and_then(|s| s.get("a"))
            .and_then(|a| a.as_i64()),
        Some(1)
    );
    assert!(read_console_message(&mut reader, &mut line).is_none());
    writer.join().expect("writer thread");
}
