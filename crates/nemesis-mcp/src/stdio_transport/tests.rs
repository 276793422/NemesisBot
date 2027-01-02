use super::*;
use crate::call_context::CallContext;
use crate::client::Client as _;
use crate::types::JSONRPC_VERSION;
use zeroize::Zeroizing;

#[test]
fn create_transport() {
    let t = StdioTransport::new("echo", vec![], vec![]);
    assert_eq!(t.name(), "stdio");
    assert!(!t.is_connected());
}

#[test]
fn create_from_config() {
    let config = crate::types::ServerConfig::new("test", "node")
        .arg("server.js")
        .env("FOO=bar")
        .timeout(10);

    let t = StdioTransport::from_config(&config);
    assert_eq!(t.command, "node");
    assert_eq!(t.args, vec!["server.js"]);
    assert_eq!(t.env, vec!["FOO=bar"]);
    assert!(!t.is_connected());
}

/// Test connect/close lifecycle with a simple echo-like program.
/// On Windows, `cmd /C echo` exits immediately, so we just test that
/// connect succeeds and close cleans up.
#[tokio::test]
async fn connect_and_close_lifecycle() {
    // Use a long-running command so the process stays alive during the test.
    // `ping -t localhost` on Windows runs indefinitely.
    #[cfg(target_os = "windows")]
    let mut t = StdioTransport::new(
        "ping",
        vec!["-t".to_string(), "localhost".to_string()],
        vec![],
    );
    #[cfg(not(target_os = "windows"))]
    let mut t = StdioTransport::new("sleep", vec!["60".to_string()], vec![]);

    assert!(!t.is_connected());

    // Connect should succeed.
    t.connect().await.unwrap();
    assert!(t.is_connected());

    // Close should succeed.
    t.close().await.unwrap();
    assert!(!t.is_connected());

    // Double close should be fine.
    t.close().await.unwrap();
    assert!(!t.is_connected());
}

#[tokio::test]
async fn send_when_not_connected_fails() {
    let mut t = StdioTransport::new("nonexistent", vec![], vec![]);
    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "ping".to_string(),
        params: None,
    };
    let result = t.send(&req, 1000).await;
    assert!(result.is_err());
}

/// End-to-end test: spawn a simple JSON-RPC echo server using Python,
/// send a request, and verify the response. Skips if Python is unavailable.
#[tokio::test]
async fn e2e_jsonrpc_echo() {
    // Simple Python script that reads a JSON-RPC request from stdin and
    // echoes back a response with the same id.
    let python_script = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
        resp = {"jsonrpc": "2.0", "id": req.get("id"), "result": {"echo": req.get("method")}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    except Exception:
        break
"#;

    let mut t = StdioTransport::new(
        "python",
        vec!["-c".to_string(), python_script.to_string()],
        vec![],
    );

    // Skip if python is not available.
    if t.connect().await.is_err() {
        eprintln!("Skipping e2e test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(42.into())),
        method: "test/method".to_string(),
        params: None,
    };

    let resp = t.send(&req, 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(42.into()));
    assert!(resp.result.is_some());
    assert_eq!(resp.result.unwrap()["echo"], "test/method");

    t.close().await.unwrap();
}

// B70：子进程在真响应之前先打 notifications/tools/list_changed 通知行 →
// 读循环置旗、响应照常返回、旗标一次性消费（client 在请求出口轮询）。
#[tokio::test]
async fn b70_list_changed_notification_before_response_sets_flag() {
    let python_script = r#"
import sys, json
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
    except Exception:
        continue
    if req.get("method") == "tools/list":
        note = {"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}
        sys.stdout.write(json.dumps(note) + "\n")
        sys.stdout.flush()
        resp = {"jsonrpc": "2.0", "id": req.get("id"), "result": {"tools": []}}
    else:
        resp = {"jsonrpc": "2.0", "id": req.get("id"), "result": {}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;

    let mut t = StdioTransport::new(
        "python",
        vec!["-c".to_string(), python_script.to_string()],
        vec![],
    );
    if t.connect().await.is_err() {
        eprintln!("Skipping b70 test: python not available");
        return;
    }

    // 对照请求：无通知 → 旗标保持 false。
    let plain = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "ping".to_string(),
        params: None,
    };
    let resp = t.send(&plain, 5000).await.unwrap();
    assert!(resp.result.is_some());
    assert!(!t.take_tools_changed(), "对照请求不得置旗");

    // tools/list：通知行先于响应到达 → 响应正常 + 旗标置位 + 一次性。
    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(2.into())),
        method: "tools/list".to_string(),
        params: None,
    };
    let resp = t.send(&req, 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(2.into()));
    assert!(resp.result.is_some());
    assert!(t.take_tools_changed(), "通知行必须置旗");
    assert!(!t.take_tools_changed(), "旗标一次性消费");

    t.close().await.unwrap();
}

// ---- New tests ----

#[test]
fn transport_name_is_stdio() {
    let t = StdioTransport::new("test", vec![], vec![]);
    assert_eq!(t.name(), "stdio");
}

#[test]
fn new_transport_not_connected() {
    let t = StdioTransport::new(
        "test",
        vec!["arg1".to_string()],
        vec!["KEY=VAL".to_string()],
    );
    assert!(!t.is_connected());
    assert_eq!(t.command, "test");
    assert_eq!(t.args, vec!["arg1"]);
    assert_eq!(t.env, vec!["KEY=VAL"]);
}

#[tokio::test]
async fn close_without_connect_is_ok() {
    let mut t = StdioTransport::new("test", vec![], vec![]);
    t.close().await.unwrap();
    assert!(!t.is_connected());
}

#[tokio::test]
async fn connect_nonexistent_command_fails() {
    let mut t = StdioTransport::new(
        "/absolutely/nonexistent/command/that/does/not/exist",
        vec![],
        vec![],
    );
    let result = t.connect().await;
    assert!(result.is_err());
}

#[tokio::test]
async fn double_connect_is_ok() {
    #[cfg(target_os = "windows")]
    let mut t = StdioTransport::new(
        "ping",
        vec!["-t".to_string(), "localhost".to_string()],
        vec![],
    );
    #[cfg(not(target_os = "windows"))]
    let mut t = StdioTransport::new("sleep", vec!["60".to_string()], vec![]);

    t.connect().await.unwrap();
    assert!(t.is_connected());
    t.connect().await.unwrap(); // Second connect is a no-op
    assert!(t.is_connected());
    t.close().await.unwrap();
}

#[test]
fn from_config_preserves_fields() {
    let config = crate::types::ServerConfig::new("my-server", "/usr/bin/node")
        .arg("index.js")
        .arg("--verbose")
        .env("NODE_ENV=production")
        .env("PORT=3000")
        .timeout(60);

    let t = StdioTransport::from_config(&config);
    assert_eq!(t.command, "/usr/bin/node");
    assert_eq!(t.args, vec!["index.js", "--verbose"]);
    assert_eq!(t.env.len(), 2);
}

#[test]
fn from_config_no_env() {
    let config = crate::types::ServerConfig::new("srv", "cmd");
    let t = StdioTransport::from_config(&config);
    assert!(t.env.is_empty());
}

#[tokio::test]
async fn send_after_close_fails() {
    #[cfg(target_os = "windows")]
    let mut t = StdioTransport::new(
        "ping",
        vec!["-t".to_string(), "localhost".to_string()],
        vec![],
    );
    #[cfg(not(target_os = "windows"))]
    let mut t = StdioTransport::new("sleep", vec!["60".to_string()], vec![]);

    t.connect().await.unwrap();
    t.close().await.unwrap();

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "test".to_string(),
        params: None,
    };
    let result = t.send(&req, 1000).await;
    assert!(result.is_err());
}

// ---- Additional constructor / lifecycle / Drop coverage ----

#[test]
fn new_preserves_command_args_and_env() {
    let t = StdioTransport::new(
        "/usr/bin/python3",
        vec!["-m".to_string(), "server".to_string()],
        vec!["KEY1=val1".to_string(), "KEY2=val2".to_string()],
    );
    assert_eq!(t.command, "/usr/bin/python3");
    assert_eq!(t.args, vec!["-m", "server"]);
    assert_eq!(t.env.len(), 2);
    assert!(!t.is_connected());
}

#[test]
fn new_starts_disconnected_with_no_child() {
    let t = StdioTransport::new("echo", vec![], vec![]);
    // A freshly-constructed transport must be disconnected and have no child.
    assert!(!t.is_connected());
    assert!(t.child.is_none());
    assert!(t.stdin.is_none());
    assert!(t.stdout.is_none());
    // Drop here exercises the Drop impl's `if let Some(child)` branch with
    // child == None (no-op). No panic is the assertion.
}

#[test]
fn from_config_with_no_env_yields_empty_env() {
    let config = crate::types::ServerConfig::new("srv", "cmd");
    let t = StdioTransport::from_config(&config);
    assert!(t.env.is_empty());
    assert_eq!(t.command, "cmd");
    assert!(t.args.is_empty());
}

#[test]
fn from_config_with_multiple_args_and_env() {
    let config = crate::types::ServerConfig::new("srv", "node")
        .arg("index.js")
        .arg("--port")
        .arg("3000")
        .env("NODE_ENV=production")
        .env("DEBUG=1");
    let t = StdioTransport::from_config(&config);
    assert_eq!(t.args, vec!["index.js", "--port", "3000"]);
    assert_eq!(t.env, vec!["NODE_ENV=production", "DEBUG=1"]);
}

#[tokio::test]
async fn connect_skips_malformed_env_pairs() {
    // connect() injects env vars via split_once('='). Pairs without '='
    // must be silently skipped (the `if let Some((k,v))` guard). We connect
    // to a long-running process with a mix of valid + malformed pairs and
    // confirm connect still succeeds.
    #[cfg(target_os = "windows")]
    let mut t = StdioTransport::new(
        "ping",
        vec!["-t".to_string(), "localhost".to_string()],
        vec![
            "MALFORMED_NO_EQUALS".to_string(),
            "VALID_KEY=valid_value".to_string(),
        ],
    );
    #[cfg(not(target_os = "windows"))]
    let mut t = StdioTransport::new(
        "sleep",
        vec!["60".to_string()],
        vec![
            "MALFORMED_NO_EQUALS".to_string(),
            "VALID_KEY=valid_value".to_string(),
        ],
    );

    t.connect().await.unwrap();
    assert!(t.is_connected());
    t.close().await.unwrap();
    assert!(!t.is_connected());
}

#[tokio::test]
async fn drop_after_connect_cleans_up_child() {
    // Construct, connect, then drop — exercises the Drop impl's
    // start_kill() path on a real child.
    #[cfg(target_os = "windows")]
    let mut t = StdioTransport::new(
        "ping",
        vec!["-t".to_string(), "localhost".to_string()],
        vec![],
    );
    #[cfg(not(target_os = "windows"))]
    let mut t = StdioTransport::new("sleep", vec!["60".to_string()], vec![]);

    t.connect().await.unwrap();
    assert!(t.is_connected());
    // Dropping without close() should still best-effort kill the child.
    drop(t);
}

#[tokio::test]
async fn is_connected_reflects_state_transitions() {
    #[cfg(target_os = "windows")]
    let mut t = StdioTransport::new(
        "ping",
        vec!["-t".to_string(), "localhost".to_string()],
        vec![],
    );
    #[cfg(not(target_os = "windows"))]
    let mut t = StdioTransport::new("sleep", vec!["60".to_string()], vec![]);

    assert!(!t.is_connected());
    t.connect().await.unwrap();
    assert!(t.is_connected());
    t.close().await.unwrap();
    assert!(!t.is_connected());
}

#[tokio::test]
async fn send_to_nonexistent_after_connect_returns_send_error() {
    // Connect to a process that immediately closes its stdout (echo with
    // no args exits at once on most platforms). send() must surface a
    // send_failed error (EOF / connection closed), not a not_connected one.
    #[cfg(target_os = "windows")]
    let mut t = StdioTransport::new(
        "ping",
        vec!["127.0.0.1".to_string(), "-n".to_string(), "1".to_string()],
        vec![],
    );
    #[cfg(not(target_os = "windows"))]
    let mut t = StdioTransport::new("echo", vec![], vec![]);

    t.connect().await.unwrap();
    // Give the short-lived child a moment to exit.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "ping".to_string(),
        params: None,
    };
    let result = t.send(&req, 1000).await;
    assert!(result.is_err());
    // Either a write failure or an EOF read failure — both are send_failed.
    let _ = t.close().await;
}

// ===========================================================================
// 补测：真子进程驱动 stdio 协议错误臂——stdout EOF /
// 读超时 / 响应解析失败 / stdin 写失败（对端关闭读端）
// ===========================================================================

#[tokio::test]
async fn test_w4c_stdio_eof_after_stdout_closed() {
    // 首个请求正常应答后关闭 stdout（进程继续读 stdin）→ 第二次 send 读到 EOF。
    // 注意：Windows 上 sys.stdout.close() 不会关掉底层 fd，必须 os.close(1)。
    let script = r#"
import sys, json, os
n = 0
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    n += 1
    req = json.loads(line)
    if n == 1:
        resp = {"jsonrpc": "2.0", "id": req.get("id"), "result": {"ok": True}}
        os.write(1, (json.dumps(resp) + "\n").encode())
        os.close(1)
    # n >= 2：stdout 已关，不再写任何东西
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "first".to_string(),
        params: None,
    };
    let resp = t.send(&req, 5000).await.unwrap();
    assert!(resp.result.is_some());

    // 第二次 send：进程活着（stdin 可写）但 stdout 已关 → 预期诚实失败。
    // 断言锁「诚实失败」本意，不锁具体分支（环境性假红根修）：
    // PATH 上的 `python` 可能是 PyManager shim（装入本机
    // `C:\Program Files\PyManager`，先于真实 runtime）——shim 再拉真 runtime
    // 作子进程并持有 stdout 写句柄的继承副本，`os.close(1)` 只关 runtime
    // 自己那份 → 父进程读端 EOF 永不到来（直到 shim 退出），只能等超时。
    // 超时兜底同样是 fail-closed 的正确行为（无假成功），故 closed | timeout 皆可。
    let req2 = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(2.into())),
        method: "second".to_string(),
        params: None,
    };
    let err = t.send(&req2, 5000).await.unwrap_err();
    assert!(
        err.message.contains("connection closed") || err.message.contains("timed out"),
        "unexpected: {}",
        err.message
    );
    // BUG-20261129-029 伴随收紧：EOF 断链臂的契约是「诚实失败 + 翻标志」
    // ——断链形态（closed）下 is_connected() 必须已 false，client 死亡
    // 恢复臂（!is_connected 闸）才可达。PyManager shim 环境的超时兜底
    // 分支（管道未断）照旧不参与本断言。
    if err.message.contains("connection closed") {
        assert!(
            !t.is_connected(),
            "EOF 断链后 is_connected() 必须为 false（client 死亡恢复臂依赖）"
        );
    }
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_w4c_stdio_read_timeout_maps_transport_timeout() {
    // 服务器只读不答 → send 超时（300ms）
    let script = r#"
import sys, time
for line in sys.stdin:
    pass
time.sleep(30)
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "ignored".to_string(),
        params: None,
    };
    let err = t.send(&req, 300).await.unwrap_err();
    assert_eq!(err.code, -3);
    assert!(err.message.contains("timed out"));
    t.close().await.unwrap();
}

/// BUG-20261105-037：server 存活但从不读 stdin，1MB 请求塞满 OS 管道缓冲
/// 后 write_all 永久阻塞——写侧此前无超时（读侧 deadline 形同虚设；修复前
/// 本测试会无限悬挂）。修复后 send 在 timeout_ms 内报 -3（message 指名写超
/// 时）并断链；后续 send 快速 not_connected（-1），不再往脏帧上追写。
#[tokio::test]
async fn test_write_timeout_tears_down_when_server_stops_reading_stdin() {
    let mut t = StdioTransport::new(
        "python",
        vec!["-c".to_string(), "import time; time.sleep(30)".to_string()],
        vec![],
    );
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let big_req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        // ~1MB 参数 >> OS 管道缓冲（Windows 匿名管道 ~4-64KB），永不读 →
        // write_all 阻塞直到写超时。
        params: Some(serde_json::json!({ "blob": "x".repeat(1_000_000) })),
    };
    let started = std::time::Instant::now();
    let err = t.send(&big_req, 800).await.unwrap_err();
    assert_eq!(err.code, -3, "got: {}", err.message);
    assert!(
        err.message.contains("write to stdin timed out"),
        "got: {}",
        err.message
    );
    // 预算 800ms + 慢机余量；悬挂形态（修复前）根本走不到这里。
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "send must return near the deadline, took {:?}",
        started.elapsed()
    );
    assert!(
        !t.is_connected(),
        "write timeout must tear down the transport"
    );

    // 断链后快速失败：not_connected（-1），不再阻塞。
    let err2 = t.send(&big_req, 800).await.unwrap_err();
    assert_eq!(err2.code, -1, "got: {}", err2.message);
    t.close().await.unwrap();
}

/// 对照面：小载荷（<<管道缓冲）写得进 → 走读侧超时（message = "request
/// timed out"，非 "write to stdin timed out"）——证写超时判定只对真写阻塞
/// 触发，不误伤正常写路径。
#[tokio::test]
async fn test_small_payload_write_completes_then_read_times_out() {
    let mut t = StdioTransport::new(
        "python",
        vec!["-c".to_string(), "import time; time.sleep(30)".to_string()],
        vec![],
    );
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        params: Some(serde_json::json!({ "k": "v" })),
    };
    let err = t.send(&req, 600).await.unwrap_err();
    assert_eq!(err.code, -3);
    assert!(
        err.message.contains("request timed out"),
        "got: {}",
        err.message
    );
    assert!(
        t.is_connected(),
        "read timeout must NOT tear down the transport"
    );
    t.close().await.unwrap();
}

/// BUG-20261107-012：外层取消打断写中途——注册路径（adapter execute）外层
/// 超时恒小于 transport 内层超时（超时阶梯纪律：外层先到），BUG-20261105-037
/// 的内层写超时断链在该路径不可达。server 不读 stdin + 请求 >> 管道缓冲时
/// write_all 卡死后被外层 timeout drop → 请求行只落一半、帧脏且无断链 →
/// 下次 send 追写在半行后面（子进程 JSON 解析必败 → 该 server 全部后续
/// 调用永久神秘超时，Arc 共享 client 不 drop、连接残留）。修复后：写阶段
/// 置 write_interrupted 标记（取消 = 复位不执行 = 残留），下次 send 开头
/// 检测到 → 诚实断链 + 专用报错。
#[tokio::test]
async fn bug012_outer_cancel_during_write_tears_down_on_next_send() {
    let mut t = StdioTransport::new(
        "python",
        vec!["-c".to_string(), "import time; time.sleep(30)".to_string()],
        vec![],
    );
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let big_req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        // ~1MB >> OS 管道缓冲（Windows 匿名管道 ~4-64KB），server 不读 →
        // write_all 卡住（与 BUG-037 测试同形态）。
        params: Some(serde_json::json!({ "blob": "x".repeat(1_000_000) })),
    };
    // 外层 400ms 取消（内层 timeout_ms 传 5000 不会自己超时）——生产注册
    // 路径的超时阶梯形态（外层恒先到，内层断链臂不可达）。
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(
        std::time::Duration::from_millis(400),
        t.send(&big_req, 5_000),
    )
    .await;
    assert!(
        result.is_err(),
        "外层取消必须发生（server 不读 stdin，写必卡满外层预算）"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "外层取消必须即时返回，took {:?}",
        started.elapsed()
    );
    // 取消此刻 transport 表面仍 connected（BUG-037 断链臂未跑——缺陷形态
    // 本体：Arc 共享 client 不 drop，连接残留脏帧）。
    assert!(t.is_connected());

    // 下一次 send：检测到写中断残留 → 诚实断链 + 专用报错（非静默追写）。
    let req2 = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(2.into())),
        method: "x".to_string(),
        params: None,
    };
    let err = t.send(&req2, 1_000).await.unwrap_err();
    assert!(
        err.message.contains("interrupted mid-frame"),
        "got: {}",
        err.message
    );
    assert!(!t.is_connected(), "检测到帧脏必须断链");

    // 断链后再 send：not_connected（-1）快速失败。
    let err2 = t.send(&req2, 1_000).await.unwrap_err();
    assert_eq!(err2.code, -1, "got: {}", err2.message);
    t.close().await.unwrap();
}

/// 对照面：外层取消发生在读阶段（小载荷写得进、卡在读循环）——写已完成、
/// 标记已复位，下次 send 必须不触发断链（正常走写+读 → 读侧超时）。证
/// write_interrupted 只对真写中断触发，不误伤读超时后的正常续用（残留的
/// 旧响应由 R39 id 匹配闸兜住）。
#[tokio::test]
async fn bug012_outer_cancel_during_read_does_not_flag_dirty_frame() {
    let mut t = StdioTransport::new(
        "python",
        vec!["-c".to_string(), "import time; time.sleep(30)".to_string()],
        vec![],
    );
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        params: Some(serde_json::json!({ "k": "v" })),
    };
    // 小载荷写瞬时完成 → 外层 150ms 取消落在读循环（内层 5000 未到）。
    let result =
        tokio::time::timeout(std::time::Duration::from_millis(150), t.send(&req, 5_000)).await;
    assert!(result.is_err(), "外层取消必须发生在读阶段");
    assert!(t.is_connected(), "读阶段取消不得断链");

    // 下一次 send：无写中断残留 → 正常写+读 → 读侧超时（server 不答），
    // 绝不能报 "interrupted mid-frame"（误断链 = 误伤正常续用）。
    let req2 = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(2.into())),
        method: "x".to_string(),
        params: None,
    };
    let err = t.send(&req2, 600).await.unwrap_err();
    assert!(
        err.message.contains("request timed out"),
        "got: {}",
        err.message
    );
    assert!(t.is_connected(), "读超时不断链");
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_w4c_stdio_garbage_line_skipped_times_out() {
    //（devtool-upgrade）：服务器回一行非 JSON → 跳过继续读
    // （旧行为=解析失败 send_failed；垃圾行当 banner 容忍是本变更语义）。
    // 没有后续有效响应 → 按 deadline 超时。
    let script = r#"
import sys, time
line = sys.stdin.readline()
sys.stdout.write("this-is-not-json\n")
sys.stdout.flush()
time.sleep(30)
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        params: None,
    };
    let err = t.send(&req, 2000).await.unwrap_err();
    assert!(
        err.message.contains("timed out"),
        "unexpected: {}",
        err.message
    );
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_w4c_stdio_garbage_line_then_response_succeeds() {
    // 垃圾行（banner/日志）之后的响应行正常被采纳——跳过逻辑不吞真响应。
    let script = r#"
import sys, json, time
line = sys.stdin.readline()
sys.stdout.write("banner line from server\n")
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 1, "result": {"ok": True}}) + "\n")
sys.stdout.flush()
time.sleep(30)
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        params: None,
    };
    let resp = t.send(&req, 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(1.into()));
    assert_eq!(resp.result.unwrap()["ok"], true);
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_w4c_stdio_notification_before_response_skipped() {
    // 服务器先发 progress 通知（无 id）再回响应 → 通知记 trace 跳过，
    // 响应正常返回（旧行为=通知行反序列化失败，整个请求 send_failed）。
    let script = r#"
import sys, json, time
line = sys.stdin.readline()
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/progress", "params": {"progress": 50, "total": 100}}) + "\n")
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 1, "result": {"ok": True}}) + "\n")
sys.stdout.flush()
time.sleep(30)
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        params: None,
    };
    let resp = t.send(&req, 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(1.into()));
    assert_eq!(resp.result.unwrap()["ok"], true);
    t.close().await.unwrap();
}

#[tokio::test]
async fn bug56_stdio_server_request_before_response_not_consumed() {
    // server→client 请求（id+method 并存，sampling 形态）
    // 先于真响应到达，且 id 撞车（客户端与服务器请求计数器都从 1 起）。
    // 旧形态：该行误归 Response → 被当成本请求的响应吞掉（result=None）→
    // 断言 unwrap panic；修复后：跳过，真响应正常返回。
    let script = r#"
import sys, json, time
line = sys.stdin.readline()
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "sampling/createMessage", "params": {}}) + "\n")
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 1, "result": {"ok": True}}) + "\n")
sys.stdout.flush()
time.sleep(30)
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        params: None,
    };
    let resp = t.send(&req, 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(1.into()));
    assert_eq!(resp.result.unwrap()["ok"], true);
    t.close().await.unwrap();
}

// classify_line 纯函数分类（响应/progress/通知/垃圾）。
#[test]
fn classify_line_kinds() {
    assert!(matches!(
        classify_line(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#),
        LineKind::Response
    ));
    // 错误响应也带 id → Response。
    assert!(matches!(
        classify_line(r#"{"jsonrpc":"2.0","id":2,"error":{"code":-1,"message":"m"}}"#),
        LineKind::Response
    ));
    assert!(matches!(
        classify_line(r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{}}"#),
        LineKind::Progress(_)
    ));
    assert!(matches!(
        classify_line(r#"{"jsonrpc":"2.0","method":"notifications/message","params":{}}"#),
        LineKind::Notification(_)
    ));
    assert!(matches!(classify_line("banner text"), LineKind::Garbage));
}

// id + method 并存 = server→client 请求（sampling/roots/
// elicitation 形态）——JSON-RPC 响应永不携带 method，旧形态误归 Response。
#[test]
fn bug56_classify_server_to_client_request() {
    assert!(matches!(
        classify_line(r#"{"jsonrpc":"2.0","id":1,"method":"sampling/createMessage","params":{}}"#),
        LineKind::ServerRequest(m) if m == "sampling/createMessage"
    ));
    assert!(matches!(
        classify_line(r#"{"jsonrpc":"2.0","id":7,"method":"roots/list"}"#),
        LineKind::ServerRequest(_)
    ));
    // 对照：无 method 的带 id 行仍是 Response；通知分类不受影响。
    assert!(matches!(
        classify_line(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#),
        LineKind::Response
    ));
    assert!(matches!(
        classify_line(r#"{"jsonrpc":"2.0","method":"notifications/message","params":{}}"#),
        LineKind::Notification(_)
    ));
}

#[tokio::test]
async fn test_w4c_stdio_write_to_closed_stdin_fails() {
    // 子进程启动后立刻关闭自己的 stdin 读端（进程保持存活）→ 写 stdin 失败。
    // 同样必须用 os.close(0)（sys.stdin.close() 不关底层 fd）。
    //
    // 断言放宽（环境性假红根修）：PATH 上的 `python` 若是
    // PyManager shim（shim→真 runtime 父子链），shim 持有 stdin 读端句柄
    // 的继承副本 → runtime `os.close(0)` 后父进程写入仍成功（管道还有活的
    // 读端：shim，只是永远不读）→ 写失败检测不到，只能等超时。超时兜底
    // 同样是诚实失败（无假成功），故写失败 | closed | timeout 皆可。
    let script = r#"
import sys, time, os
os.close(0)
time.sleep(30)
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }
    // 给子进程一点时间执行 close
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        params: None,
    };
    let err = t.send(&req, 5000).await.unwrap_err();
    assert!(
        err.message.contains("failed to write to stdin")
            || err.message.contains("failed to flush stdin")
            || err.message.contains("connection closed")
            || err.message.contains("timed out"),
        "unexpected: {}",
        err.message
    );
    t.close().await.unwrap();
}

/// coverage batch: stdin write failure arm (lines 147-149).
///
/// The child closes its read end (fd 0) first thing and then stays alive, so
/// the parent's `write_all` deterministically hits a broken pipe instead of
/// racing full process exit. The 1s grace period gives python ample time to
/// start and close fd 0 (typical startup < 200ms; child lives 5s). Skips when
/// python is unavailable, matching the e2e_jsonrpc_echo convention.
///
/// 断言放宽（同 test_w4c_stdio_write_to_closed_stdin_fails）：
/// PATH 上的 `python` 若是 PyManager shim（shim→runtime 父子链），shim 持有
/// stdin 读端继承副本 → `os.close(0)` 检测不到，写不失败只能等超时；超时
/// 兜底同样是诚实失败。
#[tokio::test]
async fn s1_send_fails_when_child_closes_stdin() {
    let python_script = r#"
import os, time
os.close(0)
time.sleep(5)
"#;
    let mut t = StdioTransport::new(
        "python",
        vec!["-c".to_string(), python_script.to_string()],
        vec![],
    );

    // Skip if python is not available.
    if t.connect().await.is_err() {
        eprintln!("Skipping s1 test: python not available");
        return;
    }
    assert!(t.is_connected());

    tokio::time::sleep(std::time::Duration::from_secs(1)).await;

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "test/method".to_string(),
        params: None,
    };
    let err = t.send(&req, 3000).await.unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("stdin") || msg.contains("connection closed") || msg.contains("timed out"),
        "expected a stdin write failure, got: {msg}"
    );

    let _ = t.close().await;
}

// ---------------------------------------------------------------------------
// vault：env 引用解析（纯函数 resolved_env）
// ---------------------------------------------------------------------------

/// 字面量原样、vault:/env:/yaml: 引用现查、失败变量跳过（不毒化其余变量）。
/// 触及全局 vault 解析器槽位的测试互斥（进程单例）。
/// pub(crate)：http_transport/tests.rs 的头解析测试共用本锁（同一全局槽位）。
pub(crate) static VAULT_SLOT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn resolved_env_literals_references_and_skip() {
    let _guard = VAULT_SLOT_LOCK.lock().unwrap();
    // 字面量（含带 '=' 的值）原样通过。
    let out = super::resolved_env(&["A=plain".into(), "B=x=y=z".into()]);
    assert_eq!(
        out,
        vec![("A".into(), "plain".into()), ("B".into(), "x=y=z".into())]
    );

    // vault: 引用：装一个测试解析器后现查。
    nemesis_config::set_global_vault_resolver(std::sync::Arc::new(|alias| {
        if alias == "db-pass" {
            Ok(Zeroizing::new("s3cr3t".to_string()))
        } else {
            Err(format!("别名不存在: {alias}"))
        }
    }));
    let out = super::resolved_env(&["PASS=vault:db-pass".into(), "BAD=vault:missing".into()]);
    nemesis_config::clear_global_vault_resolver();
    assert_eq!(
        out,
        vec![("PASS".into(), "s3cr3t".into())],
        "失败的变量应跳过"
    );
}

/// 语法闸后的运行期语义：非法行（缺 '=' / 键含空白）loud WARN +
/// 跳过（不再静默消失）；合法行的键值两侧 trim（与 headers 侧及写入面
/// 校验同源）；字面量值不受影响。
#[test]
fn resolved_env_ignores_malformed_pair() {
    // 缺 '='：跳过（走 validate_mcp_env_line 的 WARN 分支）
    let out = super::resolved_env(&["NOSEPARATOR".into()]);
    assert!(out.is_empty());
    // 键名含空白：跳过
    let out = super::resolved_env(&["MY KEY=v".into()]);
    assert!(out.is_empty());
    // 合法行：键值两侧 trim
    let out = super::resolved_env(&["  K = v  ".into()]);
    assert_eq!(out, vec![("K".into(), "v".into())]);
}

// --- 缺陷 18：stderr 管道必须排水（话痨 server 不挂死）---------

#[tokio::test]
async fn r15_stderr_chatty_server_does_not_deadlock() {
    // 缺陷 18：stderr 无人排水时，server 写满 OS 管道缓冲后会阻塞在
    // stderr 写上、永远答不上来（本测在修复前撞 10s 超时红）。脚本先灌
    // ~256KB stderr 再进入应答循环——排水存在 = 秒过。
    let script = r#"
import sys, json
for _ in range(4096):
    sys.stderr.write("x" * 64 + "\n")
sys.stderr.flush()
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
        resp = {"jsonrpc": "2.0", "id": req.get("id"), "result": {"ok": True}}
        sys.stdout.write(json.dumps(resp) + "\n")
        sys.stdout.flush()
    except Exception:
        break
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping e2e test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(7.into())),
        method: "test/method".to_string(),
        params: None,
    };
    let resp = t.send(&req, 10_000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(7.into()));
    assert_eq!(resp.result.unwrap()["ok"], true);

    t.close().await.unwrap();
}

// ---------------------------------------------------------------------------
// +: per-agent browser profile injection（args_with_browser_profile）
// ---------------------------------------------------------------------------

/// opt-in server + profile 在场：追加 `--user-data-dir <dir>`。
#[test]
fn browser_profile_args_appended_when_opted_in() {
    let args = args_with_browser_profile(
        &["server.js".to_string()],
        Some(r"C:\ws\agents\a1\home\browser-profile"),
        true,
    );
    assert_eq!(
        args,
        vec![
            "server.js",
            "--user-data-dir",
            r"C:\ws\agents\a1\home\browser-profile"
        ]
    );
}

/// 未 opt-in（闸，默认形态）：即使 profile 在场也不注入——普通 MCP
/// 零变化，共享 server 不被塞身份。
#[test]
fn browser_profile_args_untouched_without_opt_in() {
    let args = vec![
        "server.js".to_string(),
        "--port".to_string(),
        "9".to_string(),
    ];
    let out =
        args_with_browser_profile(&args, Some(r"C:\ws\agents\a1\home\browser-profile"), false);
    assert_eq!(out, args);
    // profile 缺失同样原样（env 回落形态的空上下文）。
    let out = args_with_browser_profile(&args, None, true);
    assert_eq!(out, args);
}

/// 空串 profile（防御臂）与已显式配置 `--user-data-dir`（空格与 `=` 两
/// 形态，修正补 `=` 判重）都不注入、不重复。
#[test]
fn browser_profile_args_skip_on_empty_or_user_configured() {
    let args = vec!["server.js".to_string()];
    assert_eq!(args_with_browser_profile(&args, Some("  "), true), args);

    let configured = vec![
        "node".to_string(),
        "--user-data-dir".to_string(),
        "/mine".to_string(),
    ];
    assert_eq!(
        args_with_browser_profile(&configured, Some(r"C:\agent\profile"), true),
        configured
    );

    // `=` 形态（修正：旧实现只判空格形态，会把用户配置挤成第二份
    // user-data-dir——Chromium 取后者，用户配置被静默覆盖）。
    let configured_eq = vec!["node".to_string(), "--user-data-dir=/mine".to_string()];
    assert_eq!(
        args_with_browser_profile(&configured_eq, Some(r"C:\agent\profile"), true),
        configured_eq
    );
}

/// transport 字段接线——opt-in 闸从 server 配置走，显式 profile 覆盖
/// 只经 `from_config_with_profile`；裸 `new()`（一次性探测）恒不注入。
#[test]
fn stdio_transport_profile_field_wiring() {
    let opted = crate::types::ServerConfig::new("b", "node").browser_profile(true);
    let plain = crate::types::ServerConfig::new("s", "cmd");

    // 显式覆盖形态：opt-in true + 目录在场。
    let t = StdioTransport::from_config_with_profile(&opted, Some(r"C:\p".to_string()));
    assert!(t.browser_profile_opt_in);
    assert_eq!(t.browser_profile.as_deref(), Some(r"C:\p"));

    // env 回落形态：opt-in true + 目录 None（连接时读进程 env）。
    let t = StdioTransport::from_config(&opted);
    assert!(t.browser_profile_opt_in);
    assert!(t.browser_profile.is_none());

    // 未 opt-in：字段永远 None/false——即使误传显式目录（构造器不越闸）。
    let t = StdioTransport::from_config_with_profile(&plain, Some(r"C:\p".to_string()));
    assert!(!t.browser_profile_opt_in);
    assert_eq!(t.browser_profile.as_deref(), Some(r"C:\p"));
    // 注入判定由 helper 的 opt_in 参数执行（false → 不注入）。
    assert_eq!(
        args_with_browser_profile(
            &t.args,
            t.browser_profile.as_deref(),
            t.browser_profile_opt_in
        ),
        t.args
    );

    // 裸 new()：一次性探测形态恒 false/None。
    let t = StdioTransport::new("node", vec![], vec![]);
    assert!(!t.browser_profile_opt_in);
    assert!(t.browser_profile.is_none());
}

#[tokio::test]
async fn stale_response_after_timeout_is_not_misattributed() {
    // send 无 id 匹配闸——请求 1 超时后其迟到响应挂在
    // stdout 缓冲，下一个请求会把它当自己的答案捞走（工具结果张冠李戴）。
    // 服务器：响应 1 故意迟到（1s，越过请求 1 的 300ms 超时），请求 2
    // 秒回。修复后：请求 2 应跳过 id=1 的迟到响应、拿到 id=2 的真答案。
    let script = r#"
import sys, json, time
def rl():
    while True:
        line = sys.stdin.readline()
        if not line:
            time.sleep(30)
        line = line.strip()
        if line:
            try:
                return json.loads(line)
            except Exception:
                continue
r1 = rl()
time.sleep(1.0)
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": r1.get("id"), "result": {"which": 1}}) + "\n")
sys.stdout.flush()
r2 = rl()
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": r2.get("id"), "result": {"which": 2}}) + "\n")
sys.stdout.flush()
time.sleep(30)
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req1 = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        params: None,
    };
    // 请求 1：服务器 1s 才答 → 300ms 超时（响应此刻未出，无半行消费）。
    let err = t.send(&req1, 300).await.unwrap_err();
    assert!(
        err.message.contains("timed out"),
        "expected timeout, got: {}",
        err.message
    );

    // 请求 2：读取路径先撞上 id=1 的迟到响应——必须有闸跳过。
    let req2 = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(2.into())),
        method: "x".to_string(),
        params: None,
    };
    let resp = t.send(&req2, 10_000).await.expect("request 2 must succeed");
    assert_eq!(
        resp.id,
        serde_json::json!(2),
        "响应 id 必须与请求匹配（迟到响应已被跳过）"
    );
    assert_eq!(
        resp.result.and_then(|r| r.get("which").cloned()),
        Some(serde_json::json!(2)),
        "拿到的必须是请求 2 的答案而非请求 1 的迟到响应"
    );
    t.close().await.unwrap();
}

#[tokio::test]
async fn bug87_notification_send_no_response_no_wait() {
    // 通知（id=None）按 JSON-RPC 语义无响应可等——send
    // 写入即返回，不进读循环空转满 deadline。旧实现：notifications/initialized
    // 每次连接固定烧满 1s 才 Err(timeout)（被 send_notification 吞掉），
    // 启动全量挂载逐 server 串行放大成 N×1s 纯延迟。判别式取 Ok/Err
    // （旧=Err(timeout) 且耗时≈deadline；新=即时 Ok），不取墙钟
    // （慢机墙钟阈值易碎；Err→Ok 本身即确定性红灯）。
    let script = r#"
import time
time.sleep(30)
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let notification = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: None,
        method: "notifications/initialized".to_string(),
        params: None,
    };
    let result = t.send(&notification, 1_000).await;
    assert!(
        result.is_ok(),
        "通知无响应可等，写入即 Ok；got Err（=烧满 deadline 的旧行为）: {:?}",
        result.err()
    );
    assert!(
        result.as_ref().unwrap().error.is_none(),
        "占位响应不得携带 error"
    );
    t.close().await.unwrap();
}

// ---------------------------------------------------------------------------
// BUG-20261108-028：stdio 行读无帽——崩溃/被替换的 MCP 服务器一行无限
// 输出打爆网关内存（stdout 响应行 16MB 帽 fail-closed；stderr 排水 64KB
// 帽截断注记不死）。read_line_capped 语义的游标级单测在
// nemesis-utils/src/line_cap/tests.rs（实现单一真相源同址）；本文件只留
// 真子进程 e2e 锁 send 面的帽错接线。
// ---------------------------------------------------------------------------

/// 真子进程 e2e：崩溃/被替换的 MCP 服务器吐一行 >16MB。修复前
/// read_line 无界积累 17MB → 当 banner 跳过 → 干等满 deadline（内存爆炸
/// + 慢）；修复后读满帽即 fail-closed（帽错消息 + 立即返回），不再积累、
/// 不再吞帽等超时。
#[tokio::test]
async fn bug028_oversized_response_line_fails_fast_with_cap_error() {
    let script = r#"
import sys, time
sys.stdout.write("x" * (17 * 1024 * 1024) + "\n")
sys.stdout.flush()
time.sleep(30)
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        params: None,
    };
    let err = t.send(&req, 60_000).await.unwrap_err();
    assert!(
        err.message.contains("byte cap"),
        "超帽行必须 fail-closed 报帽错（非无界积累后吞掉等超时）: {}",
        err.message
    );
    t.close().await.unwrap();
}

// ---------------------------------------------------------------------------
// BUG-20261117-070 行为锁（非红证判别锁——红证判别由 client/manager 两锁
// 承担）：巨值 timeout 端到端不 panic、正常回包。Instant + Duration 的
// panic 窗（Windows Duration 支撑 u128 ns / Linux Timespec i64 secs，溢出
// 阈值 ~千亿年）远高于 u64 ms 输入上限（~5.8 亿年），Add 形态本身不可
// 达——本测试钉住这一平台事实防未来回归（如换 Instant 实现/输入通路）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bug070_huge_timeout_ms_does_not_panic_and_returns_response() {
    let script = r#"
import sys, json
line = sys.stdin.readline()
req = json.loads(line)
resp = {"jsonrpc": "2.0", "id": req["id"], "result": {"echo": True}}
sys.stdout.write(json.dumps(resp) + "\n")
sys.stdout.flush()
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        params: None,
    };
    // u64::MAX ms ≈ 5.8 亿年——修复前 Add panic；修复后 deadline None =
    // 不限时，服务器立即回包照常返回。
    let resp = t
        .send(&req, u64::MAX)
        .await
        .expect("巨值 timeout 不得 panic 且必须正常收到回包");
    assert_eq!(
        resp.result,
        Some(serde_json::json!({ "echo": true })),
        "回包必须命中 echo 断言"
    );
    t.close().await.unwrap();
}

// -------------------------------------------------------------------------
// cwd 锚点（BUG-20261123-037）：`with_cwd(Some(dir))` → connect() spawn 的
// 子进程 cwd = dir；`with_cwd(None)` → 继承父进程 cwd（旧行为不变）。
// 探针用 PATH 解析的解释器（cmd/sh）写 marker 文件到子进程 cwd——绕开
// 裸文件名可执行搜索的平台歧义（Windows CreateProcess 对无路径成分的
// 搜索用父进程 cwd；锚点语义要证明的是「子进程 cwd 正确」而非搜索规则）。
// -------------------------------------------------------------------------

/// 轮询等子进程落 marker 并回读内容（cmd/sh 重定向落盘有调度延迟；
/// close() 会杀子进程，必须先等文件出现再收尾）。超时带现场（目录清单）。
async fn wait_cwd_marker(dir: &std::path::Path, marker: &str) -> String {
    let path = dir.join(marker);
    for _ in 0..50 {
        if let Ok(s) = tokio::fs::read_to_string(&path).await
            && !s.trim().is_empty()
        {
            return s;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let listing = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_else(|e| format!("read_dir failed: {e}"));
    panic!(
        "cwd marker '{marker}' 未在 5s 内落盘且非空；现场：dir={:?} 条目=[{listing}]",
        dir.display()
    );
}

#[cfg(windows)]
#[tokio::test]
async fn cwd_anchor_child_cwd_is_anchored_dir() {
    let dir = tempfile::tempdir().unwrap();
    let marker = "cwd_anchor_probe.txt";
    let mut t = StdioTransport::new(
        "cmd",
        vec!["/C".to_string(), format!("cd>{marker}")],
        vec![],
    )
    .with_cwd(Some(dir.path().to_path_buf()));
    t.connect().await.expect("cwd 锚定目录在场，spawn 必须成功");
    // marker 落在锚定目录 = 重定向相对子进程 cwd 解析 = cwd 锚定生效
    // （wait_cwd_marker 超时即 panic 带现场）。cd 回显只断言尾部目录
    // 组件一致——完整路径形态（短名/大小写/前缀）跨进程有合法漂移，
    // 逐字节比较会假红。
    let printed = wait_cwd_marker(dir.path(), marker).await;
    let tail = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        printed.trim().ends_with(&tail),
        "子进程 cd 回显必须落在锚定目录（尾部组件 {tail}），got: {:?}",
        printed.trim()
    );
    t.close().await.unwrap();
}

#[cfg(not(windows))]
#[tokio::test]
async fn cwd_anchor_child_cwd_is_anchored_dir() {
    let dir = tempfile::tempdir().unwrap();
    let marker = "cwd_anchor_probe.txt";
    let mut t = StdioTransport::new(
        "sh",
        vec!["-c".to_string(), format!("pwd > {marker}")],
        vec![],
    )
    .with_cwd(Some(dir.path().to_path_buf()));
    t.connect().await.expect("cwd 锚定目录在场，spawn 必须成功");
    let printed = wait_cwd_marker(dir.path(), marker).await;
    assert_eq!(printed.trim(), dir.path().to_str().unwrap());
    t.close().await.unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn cwd_none_child_cwd_inherits_parent_process_cwd() {
    // None = 旧行为：子进程 cwd = 父进程 cwd。marker 落在进程 cwd
    // （测试二进制目录），断言在位后即删（不留垃圾）。
    let marker = format!("cwd_none_probe_{}.txt", std::process::id());
    let mut t = StdioTransport::new(
        "cmd",
        vec!["/C".to_string(), format!("cd>{marker}")],
        vec![],
    );
    t.connect().await.expect("PATH 解析 cmd，spawn 必须成功");
    let parent_cwd = std::env::current_dir().unwrap();
    // marker 落在父进程 cwd（而非别处）= None 保持旧行为。
    let printed = wait_cwd_marker(&parent_cwd, &marker).await;
    let tail = parent_cwd
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        printed.trim().ends_with(&tail),
        "cwd=None 必须保持旧行为：子进程 cd 回显尾部 = 父进程 cwd 尾部组件（{tail}），got: {:?}",
        printed.trim()
    );
    t.close().await.unwrap();
    let _ = std::fs::remove_file(parent_cwd.join(&marker));
}

#[cfg(not(windows))]
#[tokio::test]
async fn cwd_none_child_cwd_inherits_parent_process_cwd() {
    let marker = format!("cwd_none_probe_{}.txt", std::process::id());
    let mut t = StdioTransport::new(
        "sh",
        vec!["-c".to_string(), format!("pwd > {marker}")],
        vec![],
    );
    t.connect().await.expect("PATH 解析 sh，spawn 必须成功");
    let parent_cwd = std::env::current_dir().unwrap();
    let printed = wait_cwd_marker(&parent_cwd, &marker).await;
    assert_eq!(printed.trim(), parent_cwd.to_str().unwrap());
    t.close().await.unwrap();
    let _ = std::fs::remove_file(parent_cwd.join(&marker));
}

// ===========================================================================
// BUG-20261129-012：stdio 传输死亡（子进程崩溃）后 connected 标志必须
// 诚实翻 false + client 层死亡恢复全链（重 spawn + 重握手 + 重试）
// ===========================================================================

/// EOF 读臂 / stdin 写失败臂死亡后 `is_connected()` 必须如实报 false。
/// 旧行为：两臂只报错不翻标志——传输已死还谎报在线，client 层恢复臂
/// （以 `!is_connected` 为闸，BUG-20261129-012 同步补齐）结构性不可达，
/// 挂载 adapter 的共享 client 永久变砖。
/// 断言锁「诚实状态」：错误返回后标志必须为 false。具体死法（stdin 写
/// 失败 broken pipe / stdout EOF）依赖子进程退出与写入的时序竞争，两者
/// 都是本缺陷覆盖的死亡形态——环境性宽容与 test_w4c 家族同纪律。
#[tokio::test]
async fn death_marks_transport_disconnected() {
    let mut t = StdioTransport::new(
        "python",
        vec!["-c".to_string(), "import sys; sys.exit(0)".to_string()],
        vec![],
    );
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }
    // 等子进程（及 PyManager shim 链）退出。
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "ping".to_string(),
        params: None,
    };
    let err = t.send(&req, 3000).await.unwrap_err();
    assert!(
        err.message.contains("write to stdin") || err.message.contains("connection closed"),
        "死亡传输的报错必须是写失败或 EOF 形态，got: {}",
        err.message
    );
    assert!(
        !t.is_connected(),
        "传输死亡（EOF/写失败）后 is_connected 必须诚实报 false（旧实现谎报 true）"
    );
    let _ = t.close().await;
}

/// 全链恢复锁（BUG-20261129-012）：stdio MCP server 在首个 tools/list 上
/// 崩溃（die-once marker 脚本）→ McpClient 死亡恢复臂重 spawn 新进程
/// （marker 在场 = 第二进程常态应答）→ 重握手 → 原请求重试成功。
/// 判别性：旧实现（标志谎报 + 无恢复臂）list_tools 直接 Err，本测试红。
#[tokio::test]
async fn client_recovers_after_stdio_server_death() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
import sys, json, os, time
marker = os.path.join(os.getcwd(), "died_once.marker")
died = os.path.exists(marker)
if not died:
    with open(marker, "w") as f:
        f.write("1")
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()
while True:
    line = sys.stdin.readline()
    if not line:
        time.sleep(30)
    line = line.strip()
    if not line:
        continue
    req = json.loads(line)
    m = req.get("method", "")
    if not died and m == "tools/list":
        sys.exit(0)
    if m == "initialize":
        send({"jsonrpc": "2.0", "id": req.get("id"), "result": {"protocolVersion": "2025-06-18", "capabilities": {}, "serverInfo": {"name": "respawn-test", "version": "1.0"}}})
    elif m == "tools/list":
        send({"jsonrpc": "2.0", "id": req.get("id"), "result": {"tools": [{"name": "resurrected_tool", "description": "served by second process", "inputSchema": {"type": "object", "properties": {}}}]}})
    elif req.get("id") is not None:
        send({"jsonrpc": "2.0", "id": req.get("id"), "result": {}})
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![])
        .with_cwd(Some(dir.path().to_path_buf()));
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let mut client = crate::client::McpClient::new(Box::new(t));
    client.initialize().await.expect("第一进程必须完成握手");
    // 第一进程在 marker 写入后才服务——握手成功即 marker 必在。
    assert!(dir.path().join("died_once.marker").exists());

    let tools = client
        .list_tools()
        .await
        .expect("server 崩溃必须触发死亡恢复（重 spawn + 重握手 + 重试），而不是永久变砖");
    assert_eq!(tools.len(), 1, "got: {:?}", tools);
    assert_eq!(tools[0].name, "resurrected_tool");
    assert!(client.is_connected(), "恢复成功后 client 必须回到已连接态");
    client.close().await.unwrap();
}

// ===========================================================================
// BUG-20261129-016：EOF 断链臂只翻 connected 标志（send 读锁段借用约束，
// 不能调 &mut self 的 close 杀子进程）——半死形态（server 关 stdout 但
// 进程未退）下旧子进程句柄滞留 child 字段。connect() 旧实现覆盖式
// `self.child = Some(child)` 静默 drop 旧句柄（tokio Child 默认
// kill_on_drop=false）= 孤儿进程泄漏；半死 server 系统性存在时每请求
// 泄漏一个。修复：connect() spawn 前显式 kill+wait 残留旧句柄。
// ===========================================================================

#[tokio::test]
async fn reconnect_reaps_leftover_child_from_eof_poisoning() {
    // 1. 造残留活句柄形态（EOF 臂产物：标志已翻、句柄滞留、进程仍存活）。
    #[cfg(target_os = "windows")]
    let spawn_leftover = || {
        tokio::process::Command::new("ping")
            .arg("-t")
            .arg("localhost")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn leftover ping")
    };
    #[cfg(not(target_os = "windows"))]
    let spawn_leftover = || {
        tokio::process::Command::new("sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn leftover sleep")
    };
    let leftover = spawn_leftover();
    let leftover_pid = leftover.id().expect("leftover child must have a pid");

    #[cfg(target_os = "windows")]
    let mut t = StdioTransport::new(
        "ping",
        vec!["-t".to_string(), "localhost".to_string()],
        vec![],
    );
    #[cfg(not(target_os = "windows"))]
    let mut t = StdioTransport::new("sleep", vec!["60".to_string()], vec![]);

    // 模拟 EOF 臂产物：connected 翻 false、child 句柄滞留（进程活着）。
    t.child = Some(leftover);
    t.connected = false;

    // 2. 重连。修复前：覆盖句柄静默 drop（kill_on_drop=false）→ 孤儿；
    //    修复后：spawn 前显式 kill+wait 回收。
    t.connect().await.expect("重连必须成功");
    assert!(t.is_connected());

    // 3. 断言旧进程已被回收（connect 返回时 kill+wait 已完成）。
    //    存在性探测不匹配平台语言文案，只看 PID 数字本身。
    #[cfg(target_os = "windows")]
    {
        let out = tokio::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {leftover_pid}"), "/NH"])
            .output()
            .await
            .expect("tasklist must run");
        let s = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            !s.contains(&leftover_pid.to_string()),
            "残留旧子进程（pid {leftover_pid}）在重连后仍存活 = 孤儿进程泄漏（BUG-20261129-016）"
        );
    }
    #[cfg(not(target_os = "windows"))]
    {
        assert!(
            !std::path::Path::new(&format!("/proc/{leftover_pid}")).exists(),
            "残留旧子进程（pid {leftover_pid}）在重连后仍存活 = 孤儿进程泄漏（BUG-20261129-016）"
        );
    }

    // 4. 收尾：杀掉 connect 新起的 server 进程（测试不留活进程）。
    let _ = t.close().await;
}

// ---------------------------------------------------------------------------
// BUG-20261206-072：`~` 前缀命令路径构造期展开（154 单一真相源）
// ---------------------------------------------------------------------------

#[test]
fn bug072_tilde_command_expands_home() {
    let t = StdioTransport::new("~/bin/server.js", vec![], vec![]);
    let expected = nemesis_config::expand_tilde("~/bin/server.js")
        .to_string_lossy()
        .to_string();
    assert_eq!(t.command, expected);
    assert!(!t.command.starts_with('~'), "字面 ~ 应已展开");
}

#[test]
fn bug072_plain_command_unchanged() {
    // 非 ~ 形态字节不变（裸命令名/含参串 no-op 邻接契约锁）。
    let t = StdioTransport::new("npx", vec![], vec![]);
    assert_eq!(t.command, "npx");
    let t2 = StdioTransport::new("python ./server.py", vec![], vec![]);
    assert_eq!(t2.command, "python ./server.py");
}

// ---------------------------------------------------------------------------
// B68：server→client 请求立即回 -32601（能力未宣告，不干等到对端超时）
// ---------------------------------------------------------------------------

/// `server_request_parts` 纯函数四形态：数字 id / 字符串 id / 无 id（通知
/// 形态不该走到这里，防御 None）/ 非 JSON。
#[test]
fn b68_server_request_id_shapes() {
    assert_eq!(
        server_request_parts(r#"{"jsonrpc":"2.0","id":7,"method":"roots/list"}"#),
        Some((serde_json::json!(7), None))
    );
    assert_eq!(
        server_request_parts(r#"{"jsonrpc":"2.0","id":"srv-1","method":"x","params":null}"#),
        Some((serde_json::json!("srv-1"), None))
    );
    // params 在场原样透出（入站处理器消费 message/requestedSchema）
    assert_eq!(
        server_request_parts(
            r#"{"jsonrpc":"2.0","id":3,"method":"elicitation/create","params":{"a":1}}"#
        ),
        Some((serde_json::json!(3), Some(serde_json::json!({"a": 1}))))
    );
    assert_eq!(
        server_request_parts(r#"{"jsonrpc":"2.0","method":"x"}"#),
        None
    );
    assert_eq!(server_request_parts("not json"), None);
}

/// 真子进程 e2e：server 先发 sampling 请求 → 我方立即回 -32601 →
/// server 脚本读到回执并把错误码回填进**真响应**返回——三行脚本闭环
/// 证明「回执真的写进了 stdin 且 id 正确回填」。脚本若收不到回执会
/// 阻塞在第二个 readline → send 撞超时红。
#[tokio::test]
async fn b68_stdio_server_request_replied_minus_32601_roundtrip() {
    let script = r#"
import sys, json
line = sys.stdin.readline()
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 1, "method": "sampling/createMessage", "params": {}}) + "\n")
sys.stdout.flush()
reply = json.loads(sys.stdin.readline())
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 1, "result": {"ok": True, "reply_code": reply["error"]["code"], "reply_id": reply["id"], "reply_data": reply["error"]["data"]}}) + "\n")
sys.stdout.flush()
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "tools/list".to_string(),
        params: None,
    };
    let resp = t.send(&req, 10000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(1.into()));
    let result = resp.result.expect("真响应必须是 result");
    assert_eq!(result["ok"], true);
    assert_eq!(result["reply_code"], -32601, "回执错误码必须 -32601");
    assert_eq!(result["reply_id"], 1, "id 必须回填 server 请求的 id");
    let data = result["reply_data"].as_str().unwrap_or("");
    assert!(
        data.contains("sampling/createMessage") && data.contains("capability not declared"),
        "data 必须带方法名与能力未宣告语义，实际: {data}"
    );
    t.close().await.unwrap();
}

/// B68 复查修复（真子进程 e2e）：server 先发 `ping`（心跳保活）再发能力
/// 类请求 `roots/list`，两条都在真响应之前——`ping` 回执必须是空 result
/// （MCP 规范：接收方 MUST respond promptly with an empty response；旧实现
/// 一律 -32601 = 保活型 server 把错误判成保活失败），能力类请求仍回
/// -32601。脚本把两条回执原样回填进真响应，证明回执真的写进了 stdin。
#[tokio::test]
async fn b68_stdio_server_ping_replied_empty_result_roundtrip() {
    let script = r#"
import sys, json
line = sys.stdin.readline()
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": "hb-1", "method": "ping"}) + "\n")
sys.stdout.flush()
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 2, "method": "roots/list"}) + "\n")
sys.stdout.flush()
r1 = json.loads(sys.stdin.readline())
r2 = json.loads(sys.stdin.readline())
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 1, "result": {"r1": r1, "r2": r2}}) + "\n")
sys.stdout.flush()
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "tools/list".to_string(),
        params: None,
    };
    let resp = t.send(&req, 10000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(1.into()));
    let result = resp.result.expect("真响应必须是 result");

    // ping 回执：空 result、无 error、字符串 id 原样回填。
    assert_eq!(
        result["r1"],
        serde_json::json!({"jsonrpc": "2.0", "id": "hb-1", "result": {}}),
        "ping 回执必须是空 result 且不带 error"
    );
    // 能力类请求回执：仍 -32601 + 方法名。
    assert_eq!(result["r2"]["id"], 2, "id 必须回填 server 请求的 id");
    assert_eq!(result["r2"]["error"]["code"], -32601);
    let data = result["r2"]["error"]["data"].as_str().unwrap_or("");
    assert!(
        data.contains("roots/list") && data.contains("capability not declared"),
        "data 必须带方法名与能力未宣告语义，实际: {data}"
    );
    assert!(result["r2"].get("result").is_none());
    t.close().await.unwrap();
}

/// BUG-20261231-023 修复面 A：server→client 回执写被内层 5s 超时打断
/// （回执行 > OS 管道缓冲 + server 不排水 stdin）→ write_interrupted 标记
/// 必须残留 → 下一次 send 入口诚实断链（专用报错），绝不往半行回执残留后
/// 拼接下一条请求（合并脏行 → server JSON 解析必败 → 共享 client 后续调
/// 用全部吞没）。修复前三个结果臂全只 trace/warn、标记恒干净，主写路径
/// （BUG-20261107-012）的纪律在回执臂失守。
/// 墙钟 ~12s（回执 5s 超时 + 主 deadline 12s 烧满）。
#[tokio::test]
async fn bug023_reply_write_timeout_sets_dirty_flag() {
    // server 发一个 id 为 1MB 字符串的 server→client ping（回执行回显该
    // id ≈ 1MB >> Windows 管道缓冲 4-64KB），随后 sleep 不排水 stdin、也
    // 不发主响应 → 回执 write_all 卡到内层 5s 超时。
    let script = r#"
import sys, time
line = sys.stdin.readline()
big = "x" * 1000000
sys.stdout.write('{"jsonrpc":"2.0","id":"' + big + '","method":"ping","params":{}}\n')
sys.stdout.flush()
time.sleep(60)
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "tools/list".to_string(),
        params: None,
    };
    let err = t.send(&req, 12_000).await.unwrap_err();
    assert_eq!(
        err.code, -3,
        "主 deadline 烧满应报 timeout: {}",
        err.message
    );
    assert!(
        t.write_interrupted,
        "回执写超时后脏帧标记必须残留（修复前恒干净）"
    );
    assert!(
        t.is_connected(),
        "主读超时臂不翻 connected（断链延到下次 send 入口）"
    );

    // 下一次 send：检测到回执写脏残留 → 诚实断链 + 专用报错。
    let err2 = t.send(&req, 1_000).await.unwrap_err();
    assert!(
        err2.message.contains("interrupted mid-frame"),
        "got: {}",
        err2.message
    );
    assert!(!t.is_connected(), "检测到脏帧必须断链");
    t.close().await.unwrap();
}

/// BUG-20261231-023 修复面 B（内层取消变体）：server 输出半行（无 \n）后
/// 挂起 → 内层 deadline 打断 read_line_capped → 半行字节已离开缓冲随被取
/// 消的 future 丢弃（非 cancel-safe，游标停行中）→ 取消哨置 read_
/// interrupted → 下一次 send 入口诚实断链。修复前该臂只返回 timeout、
/// transport 假装干净，后续每次读都从半行中间开始（行边界永久错位）。
#[tokio::test]
async fn bug023_half_line_read_timeout_poisons_next_send() {
    let script = r#"
import sys, time
line = sys.stdin.readline()
sys.stdout.write('{"jsonrpc":"2.0","id":1,"resu')
sys.stdout.flush()
time.sleep(30)
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        params: None,
    };
    let err = t.send(&req, 800).await.unwrap_err();
    assert_eq!(err.code, -3, "got: {}", err.message);
    assert!(t.read_interrupted, "半行被消费后取消必须置读侧脏标记");
    assert!(
        t.is_connected(),
        "取消哨路线不翻 connected（bug012 读侧契约）"
    );

    // 下一次 send：检测到半行残留 → 诚实断链（绝不从半行中间继续读）。
    let err2 = t.send(&req, 1_000).await.unwrap_err();
    assert!(
        err2.message.contains("interrupted mid-read"),
        "got: {}",
        err2.message
    );
    assert!(!t.is_connected(), "检测到流失步必须断链");
    t.close().await.unwrap();
}

/// BUG-20261231-023 修复面 B（外层取消变体）：外层 adapter timeout drop
/// 整个 send future（生产注册路径外层恒小于内层）落在半行读中途 → 取消哨
/// Drop 是唯一执行点 → 半消费置脏。零消费对照由既有
/// `bug012_outer_cancel_during_read_does_not_flag_dirty_frame` 钉死（sleep
/// 服务器零输出被取消后 transport 照常续用）——两测试合围「取消后按消费
/// 差分处置」。
#[tokio::test]
async fn bug023_outer_cancel_half_line_read_poisons_next_send() {
    let script = r#"
import sys, time
line = sys.stdin.readline()
sys.stdout.write('{"jsonrpc":"2.0","id":1,"resu')
sys.stdout.flush()
time.sleep(30)
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "x".to_string(),
        params: None,
    };
    let result =
        tokio::time::timeout(std::time::Duration::from_millis(400), t.send(&req, 5_000)).await;
    assert!(result.is_err(), "外层取消必须发生（server 半行后挂起）");
    assert!(t.read_interrupted, "外层取消落在半行读中途必须置读侧脏标记");
    assert!(t.is_connected(), "取消哨路线不翻 connected");

    let err2 = t.send(&req, 1_000).await.unwrap_err();
    assert!(
        err2.message.contains("interrupted mid-read"),
        "got: {}",
        err2.message
    );
    assert!(!t.is_connected());
    t.close().await.unwrap();
}

/// BUG-20261231-023 正向对照：回执写成功路径必须复位脏标记（置位/复位臂
/// 与主写路径同构），多轮往返后 flags 恒干净——证修复只对真取消/超时置
/// 位，不误伤正常回执流（server 排水形态：收到回执继续处理并回答主请求）。
#[tokio::test]
async fn bug023_reply_success_resets_flags() {
    // ping_probe 请求 → server 先发 server→client ping、排水收回执、50ms
    // 后回答主响应（保证 ServerRequest 行先被我方消费）。
    let script = r#"
import sys, json, time
for line in sys.stdin:
    req = json.loads(line)
    if req.get("method") == "ping_probe":
        sys.stdout.write('{"jsonrpc":"2.0","id":99,"method":"ping","params":{}}\n')
        sys.stdout.flush()
        time.sleep(0.05)
    resp = {"jsonrpc":"2.0","id":req["id"],"result":{"ok":True}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }

    let probe = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "ping_probe".to_string(),
        params: None,
    };
    let resp = t.send(&probe, 5_000).await.unwrap();
    assert_eq!(
        resp.result.as_ref().unwrap()["ok"],
        serde_json::Value::Bool(true)
    );
    assert!(!t.write_interrupted, "回执写成功必须复位脏标记");
    assert!(!t.read_interrupted, "正常往返不得置读侧脏标记");

    // 第二轮普通请求：flags 恒干净、transport 照常续用。
    let plain = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(2.into())),
        method: "tools/list".to_string(),
        params: None,
    };
    let resp2 = t.send(&plain, 5_000).await.unwrap();
    assert_eq!(
        resp2.result.as_ref().unwrap()["ok"],
        serde_json::Value::Bool(true)
    );
    assert!(!t.write_interrupted);
    assert!(!t.read_interrupted);
    t.close().await.unwrap();
}

// ---------------------------------------------------------------------------
// B63/B68：入站处理器在场（elicitation/create 交 client 处置器）+ 等待期
// deadline 回补。真子进程闭环：脚本把回执原样回填进真响应。
// ---------------------------------------------------------------------------

/// 可编排的入站处理器：延迟 `delay` 后以 `reply` 应答；记录每次收到的
/// (method, params) 与当时的调用上下文（task-local 传递验证面）。
struct RecordingHandler {
    delay: std::time::Duration,
    reply: InboundReply,
    seen: Arc<std::sync::Mutex<Vec<(String, Option<serde_json::Value>, CallContext)>>>,
}

#[async_trait]
impl InboundRequestHandler for RecordingHandler {
    async fn handle_inbound(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> InboundReply {
        tokio::time::sleep(self.delay).await;
        self.seen.lock().unwrap().push((
            method.to_string(),
            params,
            crate::call_context::current_call_context(),
        ));
        self.reply.clone()
    }
}

/// 处理器等待 1500ms > 本次 send 的 timeout（800ms）：没有等待期回补的话
/// 处理器返回时读循环 deadline 已过（remaining 归零 → timeout 红证）。
/// 回补后真响应照常拿到——「用户没答完不能先超时」。
#[tokio::test]
async fn b68_stdio_inbound_handler_wait_extends_deadline() {
    let script = r#"
import sys, json
line = sys.stdin.readline()
req = {"jsonrpc": "2.0", "id": "el-1", "method": "elicitation/create",
       "params": {"message": "city?", "requestedSchema": {"type": "object", "properties": {"city": {"type": "string"}}}}}
sys.stdout.write(json.dumps(req) + "\n")
sys.stdout.flush()
reply = json.loads(sys.stdin.readline())
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 1, "result": {"reply": reply, "first": line.strip()}}) + "\n")
sys.stdout.flush()
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    assert!(t.set_inbound_handler(Some(Arc::new(RecordingHandler {
        delay: std::time::Duration::from_millis(1500),
        reply: InboundReply::Result(serde_json::json!({
            "action": "accept",
            "content": {"city": "Berlin"}
        })),
        seen: Arc::clone(&seen),
    }))));

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "tools/call".into(),
        params: Some(serde_json::json!({"name": "echo"})),
    };
    let started = std::time::Instant::now();
    let resp = t.send(&req, 800).await.unwrap();
    assert!(started.elapsed() >= std::time::Duration::from_millis(1500));

    let result = resp.result.expect("真响应必须是 result");
    // 回执真的写进了 stdin：id 回填 server 请求 id、result 是处理器结局
    assert_eq!(result["reply"]["id"], "el-1");
    assert_eq!(result["reply"]["result"]["action"], "accept");
    assert_eq!(result["reply"]["result"]["content"]["city"], "Berlin");
    assert!(result["reply"].get("error").is_none());
    // 处理器拿到的 method/params 原样
    // guard 在 await（t.close）前 drop，避免 await_holding_lock。
    let (count, method, params) = {
        let seen = seen.lock().unwrap();
        (
            seen.len(),
            seen[0].0.clone(),
            seen[0].1.as_ref().map(|p| p["message"].clone()),
        )
    };
    assert_eq!(count, 1);
    assert_eq!(method, "elicitation/create");
    assert_eq!(params.as_ref().unwrap(), &serde_json::json!("city?"));

    // 等待之后管道帧仍然干净：回执行写不影响后续请求
    assert!(!t.write_interrupted);
    t.close().await.unwrap();
}

/// 处理器以 JSON-RPC 错误回执（规范要求客户端回 -32602 的场景，如不
/// 支持的 elicitation mode）——错误信封经 stdin 送达 server。
#[tokio::test]
async fn b68_stdio_inbound_handler_error_reply_roundtrip() {
    let script = r#"
import sys, json
line = sys.stdin.readline()
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 7, "method": "elicitation/create", "params": {"mode": "url"}}) + "\n")
sys.stdout.flush()
reply = json.loads(sys.stdin.readline())
sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 1, "result": {"reply": reply}}) + "\n")
sys.stdout.flush()
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    assert!(t.set_inbound_handler(Some(Arc::new(RecordingHandler {
        delay: std::time::Duration::ZERO,
        reply: InboundReply::Error(TransportError::new(-32602, "unsupported elicitation mode")),
        seen: Arc::clone(&seen),
    }))));

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "tools/call".into(),
        params: Some(serde_json::json!({"name": "echo"})),
    };
    let resp = t.send(&req, 10_000).await.unwrap();
    let result = resp.result.unwrap();
    assert_eq!(result["reply"]["id"], 7);
    assert_eq!(result["reply"]["error"]["code"], -32602);
    assert_eq!(
        result["reply"]["error"]["message"],
        "unsupported elicitation mode"
    );
    assert!(result["reply"].get("result").is_none());
    assert_eq!(seen.lock().unwrap()[0].1.as_ref().unwrap()["mode"], "url");
    t.close().await.unwrap();
}

/// 调用上下文（task-local）在处理器里可取：send 被
/// `with_call_context` 包裹时处理器读到同一个值；未包裹 = 全 None。
/// 脚本服务两轮往返（每轮：先发一条 server 请求、读回执、再回真响应）。
#[tokio::test]
async fn b68_stdio_inbound_handler_reads_call_context() {
    let script = r#"
import sys, json
for _ in range(2):
    line = sys.stdin.readline()
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 3, "method": "elicitation/create", "params": {}}) + "\n")
    sys.stdout.flush()
    json.loads(sys.stdin.readline())
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", "id": 1, "result": {"ok": True}}) + "\n")
    sys.stdout.flush()
"#;
    let mut t = StdioTransport::new("python", vec!["-c".to_string(), script.to_string()], vec![]);
    if t.connect().await.is_err() {
        eprintln!("Skipping test: python not available");
        return;
    }
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    assert!(t.set_inbound_handler(Some(Arc::new(RecordingHandler {
        delay: std::time::Duration::ZERO,
        reply: InboundReply::Default,
        seen: Arc::clone(&seen),
    }))));

    let req = TransportRequest {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "tools/call".into(),
        params: Some(serde_json::json!({"name": "echo"})),
    };
    let ctx = CallContext {
        session_key: Some("agent:main:session:s-1".into()),
        chat_id: Some("chat-9".into()),
    };
    let scoped = crate::call_context::with_call_context(ctx.clone(), t.send(&req, 10_000));
    scoped.await.unwrap();
    // 未包裹作用域的第二次 send
    t.send(&req, 10_000).await.unwrap();
    t.close().await.unwrap();

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].2, ctx, "作用域内处理器必须读到调用上下文");
    assert_eq!(seen[1].2, CallContext::default(), "作用域外 = 全 None");
}
