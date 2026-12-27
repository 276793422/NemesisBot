//! MCP Server 壳（HTTP 传输，Streamable HTTP 无状态模式）：
//! 把动作引擎暴露为 MCP 工具，远端 AI Agent 可通过 HTTP 直接操控桌宠。
//!
//! 【2026-12-27 已停用】外部直驱面关闭（无鉴权裸 HTTP，拍板理由见
//! `lib.rs::run_host` 注释）：本模块不再被拉起——`pet_start` 的 `mcp` 键与
//! 环境变量 `DESKTOP_PET_MCP` 解析保留（FFI 契约不变）但**不再生效**
//! （BUG-20261228-081）。恢复 = 取消 `run_host` 内 `mcp::spawn` 调用注释。
//!
//! 历史形态参考（恢复后有效）：
//! 端点：`POST /mcp`（JSON-RPC 2.0）    健康检查：`GET /`
//! 鉴权：若设置了环境变量 `DESKTOP_PET_TOKEN`，则要求 `Authorization: Bearer <token>`。
//! 默认监听 `0.0.0.0:8808`（`pet_start('{"mcp":"host:port"}')` /
//! `DESKTOP_PET_MCP` 覆盖，`off` 关闭）。独立 exe 的 `--mcp` 旗标已随 B3 退役。

use serde_json::{json, Value};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use tiny_http::{Header, Response, Server};

use desktop_pet_proto::{route_checked, tools_json};

use crate::server::{LineReq, Shared};

/// 拉起 MCP Server。绑定失败（端口被占）会重试 ~3s（等单实例接管踢掉的旧实例释放），
/// 仍失败则落日志 + 状态栏提示，绝不再静默——历史上静默失败导致"新桌宠收不到 AI 的 say"。
pub fn spawn(addr: &str, lines: Sender<LineReq>, shared: Arc<Mutex<Shared>>) {
    let addr = addr.to_string();
    std::thread::Builder::new()
        .name("pet-mcp".into())
        .spawn(move || {
            // 重试绑定：旧实例刚收到 quit 还没退干净时，端口要稍等才释放
            let mut server = None;
            for i in 0..10 {
                match Server::http(&addr) {
                    Ok(s) => {
                        server = Some(s);
                        break;
                    }
                    Err(e) if i < 9 => {
                        eprintln!("[mcp] 绑定 {addr} 失败({e})，300ms 后重试…");
                        std::thread::sleep(std::time::Duration::from_millis(300));
                    }
                    Err(e) => {
                        let msg = format!("[mcp] 绑定 {addr} 失败: {e} —— AI 遥控不可用");
                        eprintln!("{msg}");
                        crate::log::error(&msg);
                        let _ = std::fs::write(
                            std::env::temp_dir().join("desktop-pet-mcp-err.log"),
                            format!("{} 绑定 {addr} 失败（端口被其他程序占用）\n", log_ts()),
                        );
                        shared.lock().unwrap_or_else(|e| e.into_inner()).status =
                            "MCP 端口被占用——桌宠正常，但 AI 遥控不可用（见 temp/desktop-pet-mcp-err.log）".into();
                        return;
                    }
                }
            }
            let server = Arc::new(server.expect("绑定循环已保证成功"));
            eprintln!("[mcp] MCP Server: http://{addr}/mcp");
            // MCP 端口独立落盘惯例（行协议时代的 desktop-pet.port 端口文件
            // 已随 B3 退役；本落盘只服务 MCP 面发现被覆盖的端口）
            if let Some(port) = addr.rsplit(':').next().and_then(|p| p.parse::<u16>().ok()) {
                let path = std::env::temp_dir().join("desktop-pet.mcp.port");
                let _ = std::fs::write(&path, port.to_string());
            }
            let mut workers = Vec::new();
            for _ in 0..4 {
                let server = server.clone();
                let lines = lines.clone();
                workers.push(std::thread::Builder::new()
                    .name("pet-mcp-worker".into())
                    .spawn(move || loop {
                        let mut request = match server.recv() {
                            Ok(r) => r,
                            Err(_) => continue,
                        };
                        let (status, body) = handle(&mut request, &lines);
                        let content_type =
                            Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
                                .unwrap();
                        let mcp_ver =
                            Header::from_bytes(&b"Mcp-Protocol-Version"[..], &b"2025-06-18"[..])
                                .unwrap();
                        let response = Response::from_string(body)
                            .with_status_code(status)
                            .with_header(content_type)
                            .with_header(mcp_ver);
                        let _ = request.respond(response);
                    })
                    .expect("启动 MCP worker 失败"));
            }
            for w in workers {
                let _ = w.join();
            }
        })
        .expect("启动 MCP 线程失败");
}

/// 恒时字节串比较（BUG-20261226-030）：凭据比较禁裸 `==`（时序 oracle）。
/// 与 nemesis-utils::verify::verify_token / plugin-roaming::relay_server::
/// constant_time_eq 同源形态（XOR 折叠）；桌宠是独立 workspace 不依赖
/// nemesis-utils（零增量原则），本地三胞胎实现。
fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

/// 处理一条 JSON-RPC 请求 → (http status, 响应体)
fn handle(request: &mut tiny_http::Request, lines: &Sender<LineReq>) -> (u16, String) {
    // 可选 Bearer Token 鉴权
    if let Ok(token) = std::env::var("DESKTOP_PET_TOKEN") {
        if !token.is_empty() {
            let auth_ok = request.headers().iter().any(|h| {
                h.field
                    .as_str()
                    .as_str()
                    .eq_ignore_ascii_case("authorization")
                    && h.value
                        .as_str()
                        .split_once(' ')
                        .map(|(a, b)| {
                            a.eq_ignore_ascii_case("bearer") && constant_time_eq(b, &token)
                        })
                        .unwrap_or(false)
            });
            if !auth_ok {
                return (
                    401,
                    json!({"error": {"code": -32001, "message": "未授权：需要 Authorization: Bearer <token>"}})
                        .to_string(),
                );
            }
        }
    }

    let url = request.url().to_string();
    let is_post = matches!(request.method(), tiny_http::Method::Post);
    let mut body = String::new();
    let _ = request.as_reader().read_to_string(&mut body);

    // 健康检查
    if url == "/" {
        return (
            200,
            json!({"server": "desktop-pet", "mcp": true, "endpoint": "/mcp", "protocol": "2025-06-18"})
                .to_string(),
        );
    }
    if !url.starts_with("/mcp") {
        return (404, json!({"error": "not found"}).to_string());
    }
    if !is_post {
        return (
            405,
            json!({"error": "method not allowed；请用 POST /mcp"}).to_string(),
        );
    }

    let msg: Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            return (
                400,
                json!({"jsonrpc": "2.0", "id": null,
                       "error": {"code": -32700, "message": format!("JSON 解析失败: {e}")}})
                .to_string(),
            );
        }
    };

    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    let is_notification = msg.get("id").is_none();
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    let result: Result<Value, (i32, String)> = match method {
        "initialize" => {
            let client_ver = msg
                .get("params")
                .and_then(|p| p.get("protocolVersion"))
                .and_then(|v| v.as_str())
                .unwrap_or("2025-06-18")
                .to_string();
            Ok(json!({
                "protocolVersion": client_ver,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {"name": "desktop-pet", "version": env!("CARGO_PKG_VERSION")},
            }))
        }
        "notifications/initialized" => {
            // 通知：无需响应
            return (202, String::new());
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools_json()})),
        "tools/call" => {
            let name = params.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            // 与 shell act/query 同一条校验路径（BUG-20261224-006：必填参数
            // / set_color hex 格式 / 参数类型不合法直接 -32602，不发坏参数
            // 给桌宠）
            match route_checked(name, &args) {
                Ok(line) => {
                    let (resp_tx, resp_rx) = std::sync::mpsc::channel();
                    if lines.send(LineReq(line, resp_tx)).is_err() {
                        Err((-32000, "桌宠宿主离线".into()))
                    } else {
                        let resp = resp_rx
                            .recv_timeout(std::time::Duration::from_secs(3))
                            .unwrap_or_else(|_| r#"{"ok":false,"err":"timeout"}"#.into());
                        let is_err = resp.contains(r#""ok":false"#);
                        Ok(json!({
                            "content": [{"type": "text", "text": resp}],
                            "isError": is_err,
                        }))
                    }
                }
                Err(why) => Err((-32602, why)),
            }
        }
        "resources/list" => Ok(json!({"resources": []})),
        "prompts/list" => Ok(json!({"prompts": []})),
        _ => Err((-32601, format!("方法不存在: {method}"))),
    };
    if is_notification {
        return (202, String::new());
    }

    match result {
        Ok(r) => (
            200,
            json!({"jsonrpc": "2.0", "id": id, "result": r}).to_string(),
        ),
        Err((code, message)) => (
            200, // JSON-RPC 错误仍在 200 响应体内
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
                .to_string(),
        ),
    }
}

/// 本地时间戳（无 chrono 依赖，仅供日志定位）
fn log_ts() -> String {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("unix_secs={}", d.as_secs())
}

#[cfg(test)]
mod tests;
