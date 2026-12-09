//! WS 首帧认证——axum 升级面包装（S26：凭据迁出 URL）。
//!
//! wire 协议/时限/失败上限/解析/失败计数的单一真相源在
//! [`nemesis_utils::ws_first_auth`]（传输无关核心，五类 WS 升级面共用；
//! nemesis-channels WebSocketChannel 的 tokio-tungstenite 循环同源消费）。
//! 本模块只承载 nemesis-web 三条 axum 升级面（/ws 主、/ws/pty、
//! /ws/vm-display）共用的 axum `WebSocket` 读循环骨架 + auth 帧的
//! axum `Message` 形态。
//!
//! - 主 `/ws`：dashboard token / workflow-chat pwd 双凭据形态（AuthMethod
//!   在此层裁决——session 创建随之推迟到认证成功后）。
//! - `/ws/pty`、`/ws/vm-display`：dashboard token 单形态。PTY 协议
//!   Text=control JSON、noVNC 由前端先自连完成 auth 再移交 socket——
//!   文本 JSON auth 帧与两个下游协议均无字节冲突（noVNC 是数据驱动的：
//!   拿到 socket 后等服务端先说话，auth_ok 之后的字节流才是 RFB）。
//!
//! drive-by 闸（ws_gate，Origin×Host）仍在 HTTP upgrade 层先于本态机——
//! 引导凭据态下恶意网页连 auth 帧的发送机会都没有。

use axum::extract::ws::{Message, WebSocket};

// 协议核心单一真相源 re-export（nemesis-web 内部消费点走 crate::ws_auth
// 路径保持稳定）。
pub(crate) use nemesis_utils::ws_first_auth::{
    AUTH_TIMEOUT_SECS, AuthFrame, AuthGate, AuthVerdict, parse_auth_frame,
};

/// auth_ok 帧（认证通过；此后连接进入业务会话）。
pub(crate) fn auth_ok_frame() -> Message {
    Message::Text(nemesis_utils::ws_first_auth::AUTH_OK_TEXT.into())
}

/// auth_err 帧（认证失败；统一 "authentication failed" 文案防探测，
/// wire 文本见 [`nemesis_utils::ws_first_auth::AUTH_ERR_TEXT`]）。
pub(crate) fn auth_err_frame() -> Message {
    Message::Text(nemesis_utils::ws_first_auth::AUTH_ERR_TEXT.into())
}

/// 首帧认证读循环（三条升级面共用的态机骨架）。
///
/// 升级 handler 完成 drive-by 闸 + 各自运行闸后，把未 split 的 socket
/// 交进来；本函数在 [`AUTH_TIMEOUT_SECS`] 墙钟内循环读帧，直到：
/// - 合法 auth 帧且 `verify` 裁决通过 → 回 [`auth_ok_frame`]，返回
///   `Some(socket)`（调用方继续原有会话装配——主 WS 在此之后才创建
///   session，pty/vm-display 在此之后才启动执行体/桥）；
/// - 失败累计 [`nemesis_utils::ws_first_auth::AUTH_MAX_FAILURES`] 次（含
///   「auth 前收到非 auth 帧」）→
///   回 auth_err 后返回 `None`（调用方直接断开）；
/// - 超时/对端断开/读错误 → 返回 `None`。
///
/// `verify` 是端点各自的凭据裁决闭包（异步：返回 boxed future——主 WS 的
/// workflow-chat pwd 臂要跑 argon2 重 CPU 验证，必须 await 内 spawn_blocking
/// 移出 tokio worker 并做 per-IP 限流，BUG-20261205-013/064；token/index
/// 解析等内存操作面直接包 `std::future::ready` 即可），`Ok(产物)` = 通过
/// ——产物随 Accepted 一起传回（主 WS 的产物是 session 的 AuthMethod；
/// pty/vm-display 无身份区分，产物类型为 `()`）。verify 返回 `Err` 按失败
/// 计数（限流命中同语义——3 次断开 + 跨连接共享限流窗口）。
pub(crate) async fn authenticate_socket<T>(
    mut socket: WebSocket,
    endpoint: &'static str,
    verify: impl for<'a> Fn(
        &'a AuthFrame,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<T, ()>> + Send + 'a>,
    >,
) -> Option<(WebSocket, T)> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(AUTH_TIMEOUT_SECS);
    let mut gate = AuthGate::new();
    loop {
        let msg = match tokio::time::timeout_at(deadline, socket.recv()).await {
            Err(_elapsed) => {
                tracing::warn!(
                    "[{endpoint}] first-frame auth timeout ({AUTH_TIMEOUT_SECS}s) — disconnecting"
                );
                return None;
            }
            // 客户端先断 / 读错误：无认证可谈。
            Ok(None) => return None,
            Ok(Some(Err(e))) => {
                tracing::debug!("[{endpoint}] socket error during auth: {e}");
                return None;
            }
            Ok(Some(Ok(Message::Text(text)))) => text,
            // auth 前的 Ping/Pong 忽略（axum 自动应答 Pong；不计失败）。
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
            // 对端在认证前主动 Close：连接已了，不计失败不回帧。
            Ok(Some(Ok(Message::Close(_)))) => return None,
            // auth 前收到 Binary：按失败计数（不给「先用业务帧试探再补
            // auth」的探测留面）。
            Ok(Some(Ok(other))) => {
                tracing::warn!("[{endpoint}] non-text frame before auth: {other:?}");
                let _ = socket.send(auth_err_frame()).await;
                match gate.offer(false) {
                    AuthVerdict::Rejected => return None,
                    AuthVerdict::Pending | AuthVerdict::Accepted => continue,
                }
            }
        };

        match parse_auth_frame(&msg) {
            Some(frame) => match verify(&frame).await {
                Ok(product) => {
                    let _ = socket.send(auth_ok_frame()).await;
                    tracing::info!("[{endpoint}] first-frame auth accepted");
                    return Some((socket, product));
                }
                Err(()) => {
                    // 失败计数 +1；耗尽即断开。
                    let _ = socket.send(auth_err_frame()).await;
                    match gate.offer(false) {
                        AuthVerdict::Rejected => {
                            tracing::warn!("[{endpoint}] auth failures exhausted — disconnecting");
                            return None;
                        }
                        AuthVerdict::Pending | AuthVerdict::Accepted => continue,
                    }
                }
            },
            // 非 auth 帧（业务帧抢先 / 垃圾输入）：按失败计数。
            None => {
                let _ = socket.send(auth_err_frame()).await;
                match gate.offer(false) {
                    AuthVerdict::Rejected => return None,
                    AuthVerdict::Pending | AuthVerdict::Accepted => continue,
                }
            }
        }
    }
}
