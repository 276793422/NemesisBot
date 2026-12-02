//! WSAPI request/response sender for E2E testing.
//!
//! Sends one `{type:"request", module, cmd, reqId, data}` message over the
//! gateway WebSocket, waits for the matching `{type:"response", reqId}`,
//! prints `data` (stdout) or `error` (stderr, exit 1), and exits.
//!
//! Usage:
//!   ws-api-send --url ws://127.0.0.1:49011/ws --token 276793422 \
//!     --module cluster --cmd nodes.list
//!   ws-api-send ... --cmd nodes.ping --data '{"node_id":"node-b"}'

use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

#[derive(Parser)]
#[command(
    name = "ws-api-send",
    about = "One-shot WSAPI (request/response) sender for NemesisBot E2E testing"
)]
struct Args {
    /// WebSocket URL (e.g. ws://127.0.0.1:49011/ws)
    #[arg(short, long)]
    url: String,

    /// Auth token (channels.web.auth_token)
    #[arg(short, long)]
    token: String,

    /// WSAPI module (e.g. cluster, board, system)
    #[arg(short, long)]
    module: String,

    /// WSAPI command (e.g. nodes.list, nodes.ping)
    #[arg(short = 'c', long)]
    cmd: String,

    /// JSON data payload (default {})
    #[arg(short = 'd', long, default_value = "{}")]
    data: String,

    /// Response timeout in seconds (default 30)
    #[arg(long, default_value = "30")]
    timeout: u64,

    /// Print non-matching interim messages to stderr
    #[arg(short, long)]
    verbose: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    let data: serde_json::Value = serde_json::from_str(&args.data)
        .with_context(|| format!("--data is not valid JSON: {}", args.data))?;

    let req_id = format!(
        "e2e-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    );

    let (mut ws, _) = tokio_tungstenite::connect_async(&args.url)
        .await
        .with_context(|| format!("WebSocket connect failed: {}", args.url))?;

    // S26 首帧认证：auth 帧（空 token = 裸 {"type":"auth"} 引导态形态）→
    // auth_ok 才发 WSAPI 请求（auth_err / 断开 / 10s 无回执 = 失败退出）。
    let auth_frame = if args.token.is_empty() {
        serde_json::json!({ "type": "auth" })
    } else {
        serde_json::json!({ "type": "auth", "token": args.token })
    };
    ws.send(Message::Text(auth_frame.to_string().into()))
        .await
        .context("Failed to send auth frame")?;
    let auth_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let next = tokio::time::timeout_at(auth_deadline, ws.next())
            .await
            .context("Auth handshake timed out after 10s")?;
        match next {
            Some(Ok(Message::Text(text))) => {
                let v: serde_json::Value = serde_json::from_str(&text)
                    .with_context(|| format!("auth reply not JSON: {}", text))?;
                match v.get("type").and_then(|t| t.as_str()) {
                    Some("auth_ok") => break,
                    Some("auth_err") => anyhow::bail!("authentication rejected: {}", text),
                    _ => continue,
                }
            }
            Some(Ok(_)) => continue,
            Some(Err(e)) => anyhow::bail!("WS error while awaiting auth_ok: {}", e),
            None => anyhow::bail!("connection closed during auth handshake"),
        }
    }

    let msg = serde_json::json!({
        "type": "request",
        "module": args.module,
        "cmd": args.cmd,
        "reqId": req_id,
        "data": data,
        "timestamp": chrono_now_rfc3339(),
    });

    ws.send(Message::Text(msg.to_string().into()))
        .await
        .context("Failed to send request")?;

    let deadline = tokio::time::sleep(Duration::from_secs(args.timeout));
    tokio::pin!(deadline);

    let mut exit_code = 2; // 2 = timeout without matching response
    loop {
        tokio::select! {
            _ = &mut deadline => {
                eprintln!("Timeout after {}s waiting for reqId={}", args.timeout, req_id);
                break;
            }
            msg = ws.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let resp: serde_json::Value = match serde_json::from_str(&text) {
                            Ok(v) => v,
                            Err(_) => {
                                // 预览截断走 chars（BUG-20261113-132 横向同族，
                                // 029 修复先例的漏网点）：服务端非 JSON 文本帧
                                // 可含中文错误文案，字节切片在多字节 char 中间 panic。
                                eprintln!("[non-json] {}", text.chars().take(200).collect::<String>());
                                continue;
                            }
                        };
                        let r#type = resp.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        match r#type {
                            "response" => {
                                let rid = resp.get("reqId").and_then(|v| v.as_str()).unwrap_or("");
                                if rid != req_id { continue; }
                                if let Some(err) = resp.get("error")
                                    && !err.is_null()
                                {
                                    eprintln!("ERROR {}", serde_json::to_string(err).unwrap_or_default());
                                    exit_code = 1;
                                    break;
                                }
                                println!("{}", serde_json::to_string_pretty(
                                    resp.get("data").unwrap_or(&serde_json::Value::Null)
                                ).unwrap_or_default());
                                exit_code = 0;
                                break;
                            }
                            "error" => {
                                let rid = resp.get("reqId").and_then(|v| v.as_str()).unwrap_or("");
                                if rid == req_id {
                                    eprintln!("ERROR {}", resp.get("data")
                                        .or_else(|| resp.get("message"))
                                        .map(|v| v.to_string()).unwrap_or_default());
                                    exit_code = 1;
                                    break;
                                }
                            }
                            _ => {
                                if args.verbose {
                                    // UTF-8 安全截断：字节索引可能落在多字节字符
                                    // 中间（中英混排必撞），退到字符边界。
                                    fn floor_char_boundary(text: &str, mut n: usize) -> usize {
                                        while n > 0 && !text.is_char_boundary(n) {
                                            n -= 1;
                                        }
                                        n
                                    }
                                    let end = floor_char_boundary(text.as_str(), text.len().min(160));
                                    eprintln!("[{}] {}", r#type, &text[..end]);
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) => { eprintln!("Connection closed by server"); break; }
                    Some(Err(e)) => { eprintln!("WebSocket error: {}", e); break; }
                    None => { eprintln!("Connection ended"); break; }
                    _ => {}
                }
            }
        }
    }

    let _ = ws.close(None).await;
    std::process::exit(exit_code);
}

/// RFC3339 timestamp without pulling chrono: seconds-precision is enough for
/// protocol decoration (server does not validate the field semantically).
fn chrono_now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // UTC ISO-8601; civil-from-days (Howard Hinnant's algorithm).
    let days = secs / 86400;
    let rem = secs % 86400;
    let (h, m, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if mo <= 2 { y + 1 } else { y };
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}
