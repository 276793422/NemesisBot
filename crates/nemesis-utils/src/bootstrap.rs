//! SEC-001 引导态凭据判定（BUG-20261130-093 下沉）。
//!
//! 原住 `nemesisbot/src/common.rs`（`BOOTSTRAP_WEB_TOKEN` +
//! [`is_bootstrap_web_credential`]，SEC-001 凭据引导状态机）；WS 升级
//! drive-by 闸（[`crate::ws_origin`]）需要 nemesis-web / nemesis-channels
//! 在不依赖主 crate 的前提下判同一引导集——下沉到 nemesis-utils 单源消费，
//! `nemesisbot::common` 保持 `pub use` re-export（公共 API 与既有引用点
//! 零变化）。
//!
//! 引导值集合 = { `""`（模板缺省，verify_token 对空期望放行所有人）,
//! [`BOOTSTRAP_WEB_TOKEN`]（onboard 新装写入值）}。

/// onboard 新装写入的固定初始 web 令牌（`commands/onboard.rs` 同源引用）。
pub const BOOTSTRAP_WEB_TOKEN: &str = "276793422";

/// SEC-001 引导态凭据判定：web 控制面凭据仍是「引导值」时返回 true。
///
/// 判断基于 config 原始值：
/// - 空 / [`BOOTSTRAP_WEB_TOKEN`] → bootstrap（true）
/// - `vault:` / `env:` / `yaml:` 引用 → 已初始化的正式凭据（false）
/// - 其余任何非空值 = 用户已显式设置（false）
///
/// 不变量：**引导态凭据只允许守护回环控制面**（消费方见
/// `nemesisbot::common::ensure_control_plane_credential` 启动闸 +
/// `nemesis-web::ws_gate` / nemesis-channels websocket 升级闸的
/// drive-by Origin 校验）。恢复旧配置 / 重复 onboard 后若原始值真是
/// 引导值，它就该被视为 bootstrap——语义正确而非缺陷。
pub fn is_bootstrap_web_credential(raw: &str) -> bool {
    let v = raw.trim();
    v.is_empty() || v == BOOTSTRAP_WEB_TOKEN
}

#[cfg(test)]
mod tests;
