//! One-shot WebSocket sender for E2E testing.
//!
//! Connects to the **web server `/ws` endpoint** (three-level protocol:
//! `{type, module, cmd, data}` — NOT the standalone websocket-channel port,
//! whose flat `{type, content}` protocol is a different integration surface),
//! sends one chat.send message, waits for the **assistant reply** (user-echo
//! frames are skipped), prints it, and exits.
//!
//! S26 first-frame auth: URL stays clean (query-token carrier retired);
//! the token travels in an `auth` text frame right after connect, and the
//! business message is only sent after the server's `auth_ok`.
//!
//! Exit codes (BUG-20261226-019): 0 = assistant reply; 1 = error frame;
//! 2 = no reply (timeout / connection closed / transport error).
//!
//! Usage:
//!   ws-send --url ws://127.0.0.1:37300/ws --token 12345 --msg "hello"
//!   ws-send --url ws://127.0.0.1:37300/ws --token 12345 --file message.txt
//!   ws-send --timeout 30 --url ws://127.0.0.1:37300/ws --token 12345 --file eicar.txt

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

#[cfg(test)]
mod tests;

#[derive(Parser)]
#[command(
    name = "ws-send",
    about = "One-shot WebSocket message sender for NemesisBot E2E testing"
)]
struct Args {
    /// WebSocket URL (e.g. ws://127.0.0.1:37300/ws)
    #[arg(short, long)]
    url: String,

    /// Auth token
    #[arg(short, long)]
    token: String,

    /// Message content to send (mutually exclusive with --file)
    #[arg(short, long, group = "input")]
    msg: Option<String>,

    /// Read message content from file (avoids shell escaping issues)
    #[arg(short, long, group = "input")]
    file: Option<PathBuf>,

    /// Response timeout in seconds (default 30)
    #[arg(long, default_value = "30")]
    timeout: u64,

    /// Optional conversation session_id (multi-session: routes the backend to
    /// `agent:main:session:{sid}`). Used for Dashboard multi-session E2E.
    #[arg(long)]
    session_id: Option<String>,

    /// Print verbose output
    #[arg(short, long)]
    verbose: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    let content = if let Some(ref path) = args.file {
        std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read file: {}", path.display()))?
    } else if let Some(ref msg) = args.msg {
        msg.clone()
    } else {
        anyhow::bail!("Either --msg or --file must be specified");
    };

    if args.verbose {
        eprintln!("Connecting to {}...", args.url);
    }

    let (mut ws, _) = tokio_tungstenite::connect_async(&args.url)
        .await
        .context("WebSocket connection failed")?;

    if args.verbose {
        eprintln!("Connected; authenticating (first-frame auth)...");
    }
    // S26 首帧认证：auth 帧（空 token = 裸 {"type":"auth"} 引导态形态）→
    // auth_ok 才发业务消息（auth_err / 断开 / 10s 无回执 = 失败退出）。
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

    if args.verbose {
        eprintln!("Authenticated.");
    }

    // Build protocol message: {type: "message", module: "chat", cmd: "send", data: {content, session_id}}
    // 无锚拒绝守卫配套（2026-12-04 legacy 大桶根修）：--session_id 缺省时自动
    // 铸造一次性 sid（进程 id + 启动毫秒），不再落全局共享桶。
    let sid = args.session_id.clone().unwrap_or_else(|| {
        format!(
            "wssend-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        )
    });
    let mut data = serde_json::json!({ "content": content });
    data["session_id"] = serde_json::Value::String(sid);
    let msg = serde_json::json!({
        "type": "message",
        "module": "chat",
        "cmd": "send",
        "data": data
    });

    ws.send(Message::Text(msg.to_string().into()))
        .await
        .context("Failed to send message")?;

    if args.verbose {
        eprintln!(
            "Message sent. Waiting for response ({}s timeout)...",
            args.timeout
        );
    }

    // Wait for bot response
    // BUG-20261226-019：退码管线 2=无回复族（超时/断开/传输错误，初值即
    // 缺省），0/1 由终结帧覆盖。
    let mut exit_code = 2;
    let deadline = tokio::time::sleep(Duration::from_secs(args.timeout));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            _ = &mut deadline => {
                eprintln!("Timeout after {}s waiting for response", args.timeout);
                break;
            }
            msg = ws.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        let resp: serde_json::Value = serde_json::from_str(&text)
                            .unwrap_or_else(|_| serde_json::Value::String(text.to_string()));

                        match classify_reply(&resp) {
                            ReplyKind::Assistant => {
                                let content = resp.get("data")
                                    .and_then(|d| d.get("content"))
                                    .and_then(|c| c.as_str())
                                    .unwrap_or("");
                                println!("{}", content);
                                exit_code = 0;
                                break;
                            }
                            ReplyKind::Error => {
                                let content = resp.get("data")
                                    .and_then(|d| d.get("content"))
                                    .or_else(|| resp.get("message"))
                                    .and_then(|c| c.as_str())
                                    .unwrap_or("unknown error");
                                eprintln!("Error: {}", content);
                                exit_code = 1;
                                break;
                            }
                            ReplyKind::UserEcho => {
                                if args.verbose {
                                    eprintln!(
                                        "[echo] user message echoed, waiting for assistant reply..."
                                    );
                                }
                            }
                            ReplyKind::Continue => {
                                if args.verbose {
                                    let r#type = resp
                                        .get("type")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("");
                                    let end = floor_char_boundary(&text, text.len().min(200));
                                    eprintln!("[{}] {}", r#type, &text[..end]);
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) => {
                        eprintln!("Connection closed by server");
                        break;
                    }
                    Some(Err(e)) => {
                        eprintln!("WebSocket error: {}", e);
                        break;
                    }
                    None => {
                        eprintln!("Connection ended");
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    let _ = ws.close(None).await;
    std::process::exit(exit_code);
}

/// 终结帧分类（BUG-20261226-019：退码契约单一真相源——Assistant/Error/
/// UserEcho/Continue 四态，退码 0/1/续等由调用方映射）。
#[derive(Debug, PartialEq, Eq)]
enum ReplyKind {
    Assistant,
    Error,
    UserEcho,
    Continue,
}

fn classify_reply(resp: &serde_json::Value) -> ReplyKind {
    let r#type = resp.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match r#type {
        "message" => {
            // BUG-20261101-287：chat.send 的入站回显帧（role="user"）与
            // AI 回复帧同为 type=="message"，按 role 过滤：user=回显继续等。
            let role = resp
                .get("data")
                .and_then(|d| d.get("role"))
                .and_then(|r| r.as_str())
                .unwrap_or("");
            if role == "user" {
                ReplyKind::UserEcho
            } else {
                ReplyKind::Assistant
            }
        }
        "error" => ReplyKind::Error,
        "system" => {
            // BUG-20261101-287 同族：web 端点错误帧形态是 {type:"system",
            // module:"error", cmd:"notify", data:{content}}——识别为错误终结。
            let module = resp.get("module").and_then(|m| m.as_str()).unwrap_or("");
            let cmd = resp.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
            if module == "error" && cmd == "notify" {
                ReplyKind::Error
            } else {
                ReplyKind::Continue
            }
        }
        _ => ReplyKind::Continue,
    }
}

/// UTF-8 安全截断：字节索引可能落在多字节字符中间（中英文混排回复必撞），
/// 退到字符边界。
fn floor_char_boundary(text: &str, mut n: usize) -> usize {
    while n > 0 && !text.is_char_boundary(n) {
        n -= 1;
    }
    n
}
