//! WS 升级 drive-by 闸（BUG-20261130-093）。
//!
//! 浏览器对 WebSocket 握手不执行 CORS（[`nemesis_utils::ws_origin`] 模块
//! 注释有完整机制说明）——引导凭据态（空/已知常量 token，值可预测）
//! 下 token 闸形同虚设，任意网页都能握手进控制面并获得全量 WSAPI
//! （含 `approval.respond` 自批审批卡、`/ws/pty` 直接 shell）。
//! 本模块是 nemesis-web 三条升级面（/ws、/ws/pty、/ws/vm-display）的
//! 共用闸：引导态校验 Origin×Host 同源（回环别名等价），正式凭据态
//! 闸关（token 即访问控制；反向代理/远程桥 Origin≠Host 合法形态零影响）。
//!
//! 与 SEC-001 启动闸（`nemesisbot::common::ensure_control_plane_credential`）
//! 语义对齐：该闸管「引导凭据 × 非回环绑定」的网络可达面，本闸管
//! 「引导凭据 × 浏览器同机 drive-by」面——回环绑定对后者无防护。

use crate::api_handlers::AppState;
use axum::http::HeaderMap;
use axum::response::IntoResponse;

/// 引导凭据态下校验升级请求 Origin。返回 `Err(response)` = 拒绝（403）。
pub(crate) fn driveby_gate(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(), axum::response::Response> {
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok());
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok());
    if nemesis_utils::ws_origin::bootstrap_driveby_allowed(&state.auth_token, origin, host) {
        return Ok(());
    }
    // 日志截断 origin（header 体积上限内仍可达 KB 级，不整段进日志）。
    let shown = origin.unwrap_or("");
    let truncated = &shown[..shown
        .char_indices()
        .nth(256)
        .map(|(i, _)| i)
        .unwrap_or(shown.len())];
    tracing::warn!(
        origin = %truncated,
        "[WebSocket] drive-by handshake rejected: bootstrap credential + cross-origin browser upgrade (remedy: set a real auth token)"
    );
    Err((
        axum::http::StatusCode::FORBIDDEN,
        "cross-origin WebSocket handshake rejected (bootstrap credential)",
    )
        .into_response())
}

// 测试用 AppState 字面量装配（引用 workflow-feature 下的字段类型），
// 与 s10b_tests 同款 feature 守卫——production 闸本体零 feature 依赖。
#[cfg(all(test, feature = "workflow"))]
mod tests;
