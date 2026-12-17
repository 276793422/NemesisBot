//! 统一错误面：网关全部失败路径收口在一个类型，HTTP 状态与 OpenAI 风格
//! 错误体投影由此单点决定（openai.rs / gateway.rs 只消费不另判）。
//!
//! 状态码语义与 openai lane 消费行为对齐（failover::from_status /
//! llm_error_class）：
//! - 400 invalid_request_error：调用方请求不合法（lane：Format 类不可重
//!   试，原样展示）。
//! - 403 permission_error：**需要人工介入的站点失败**（登录墙/挑战、输
//!   入框缺失、注入/发送未生效、首字超窗、页面就绪超时、浏览器不可用）
//!   ——lane：Forbidden 终态不重试，loop 侧给「上游拒绝访问（403）」
//!   提示并停轮。这类失败重试只会烧站点配额（且每次重试都开新网页会
//!   话），人工处理（登录/校准适配器）才是出路——归 403 是刻意的。
//! - 502 upstream_error / 503 service_unavailable / 504 timeout_error：
//!   瞬时故障（CDP/导航/求值、队列满、等待超预算）——lane：可重试 →
//!   failover 自然轮转。
//! - 500 api_error：网关自身 bug 面（worker panic/消失、spawn 后不变式
//!   违例如 DevToolsActivePort 缺失）。lane 行为注记（2026-12-18 校正）：
//!   HTTP wire 面经 from_status(500) 现归 Overloaded **可重试**（2026-11-24
//!   class_by_status 单一真相源补齐把 500 收进过载族）——本分类学的「自身
//!   bug 面」语义靠状态码已不可达，只余 type slug 区分；进程内 lane 对
//!   Internal 不走特例、同样可重试。因此**驱动类失败（求值异常等）严禁
//!   归 Internal**——须归 Upstream 502 以命中进程内 provider 的不可重试
//!   特例（BUG-20261218-003）。
//! - 499 cancelled：客户端断开/网关关停引发的 turn 中止——只在内部流
//!   转，永不投影到 HTTP 面（499 非法定标准码）。

use serde_json::{Value, json};

/// 错误类别 → HTTP 状态的单一映射点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    /// 400：调用方请求不合法（模型名不识别 / messages 空 / 输入超限）。
    BadRequest,
    /// 403：人工动作面失败（登录墙/挑战、选择器漂移、注入/发送未生效、
    /// 首字超窗、浏览器不可用）——重试无意义，终态不重试。
    ActionRequired,
    /// 502：站点/CDP 瞬时故障（导航失败、求值异常、tab 丢失）。
    Upstream,
    /// 503：网关排队满（背压；openai lane 自然重试）。
    Busy,
    /// 504：网关侧等待超预算（队列积压或 turn 过长）。
    HandlerTimeout,
    /// 500：网关自身故障（worker panic/消失）。
    Internal,
    /// 499：客户端断开/关停引发的 turn 中止（内部流转，不出 HTTP 面）。
    Cancelled,
}

impl ErrorKind {
    pub fn status(self) -> u16 {
        match self {
            ErrorKind::BadRequest => 400,
            ErrorKind::ActionRequired => 403,
            ErrorKind::Upstream => 502,
            ErrorKind::Busy => 503,
            ErrorKind::HandlerTimeout => 504,
            ErrorKind::Internal => 500,
            ErrorKind::Cancelled => 499,
        }
    }

    /// OpenAI 错误体的 `type` 字段惯例值。
    pub fn type_slug(self) -> &'static str {
        match self {
            ErrorKind::BadRequest => "invalid_request_error",
            ErrorKind::ActionRequired => "permission_error",
            ErrorKind::Upstream => "upstream_error",
            ErrorKind::Busy => "service_unavailable",
            ErrorKind::HandlerTimeout => "timeout_error",
            ErrorKind::Internal => "api_error",
            ErrorKind::Cancelled => "cancelled",
        }
    }
}

/// 网关统一错误。
#[derive(Debug, Clone)]
pub struct WebChatError {
    pub kind: ErrorKind,
    pub message: String,
}

impl WebChatError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::BadRequest,
            message: msg.into(),
        }
    }

    /// 403 人工动作面：消息要自带「下一步做什么」（登录/校准哪个选择器）。
    pub fn action_required(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::ActionRequired,
            message: msg.into(),
        }
    }

    pub fn upstream(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Upstream,
            message: msg.into(),
        }
    }

    pub fn busy(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Busy,
            message: msg.into(),
        }
    }

    pub fn handler_timeout(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::HandlerTimeout,
            message: msg.into(),
        }
    }

    pub fn internal(msg: impl Into<String>) -> Self {
        Self {
            kind: ErrorKind::Internal,
            message: msg.into(),
        }
    }

    pub fn cancelled() -> Self {
        Self {
            kind: ErrorKind::Cancelled,
            message: "turn 已取消（客户端断开或网关关停）".to_string(),
        }
    }

    /// OpenAI 风格错误响应体。
    pub fn openai_body(&self) -> Value {
        json!({
            "error": {
                "message": self.message,
                "type": self.kind.type_slug(),
                "code": self.kind.status(),
            }
        })
    }
}

impl std::fmt::Display for WebChatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[{} {}] {}",
            self.kind.status(),
            self.kind.type_slug(),
            self.message
        )
    }
}

impl std::error::Error for WebChatError {}

#[cfg(test)]
mod tests;
