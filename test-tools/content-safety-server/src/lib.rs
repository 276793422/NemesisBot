//! #17/#18/#19 本地内容安全模拟服务器（W6 2026-12-05）。
//!
//! 规范化审核接口合同的一个**本地确定性实现**（仿 TestAIServer 形态——
//! 真实厂商永不依赖，拍板 ①）。lib 侧提供 router 构造器（oneshot 契约
//! 测试进程内起 ephemeral 端口用），main.rs 是薄启动壳。
//!
//! 合同：`POST /v1/text/moderation` body `{"text": "..."}` →
//! `{"risk": bool, "labels": [...], "suggestion": "pass"|"block"|"review"}`。
//! 判定 = 内置确定性测试词表（大小写不敏感子串）：
//! - `CSTEST-POLITICS` → politics / block / risk=true
//! - `CSTEST-PORN` → porn / block / risk=true
//! - `CSTEST-VIOLENCE` → violence / block / risk=true
//! - `CSTEST-CONTRABAND` → contraband / block / risk=true
//! - `CSTEST-PRIVACY` → privacy / block / risk=true
//! - `CSTEST-REVIEW` → review_tag / review / risk=false（**验证
//!   `suggestion != pass` 即命中**的合同语义——不受 risk 字段绑架）
//! - 其余 → pass（risk=false / 空 labels / suggestion=pass）
//!
//! 故障注入：`POST /__control` body `{"mode": "ok"|"fail"|"timeout"}`,
//! 可选 `"secs": N`（timeout 臂睡眠秒数，缺省 10 > 客户端缺省超时 3s）。
//! fail = 恒 500；timeout = 睡眠后正常响应（客户端先超时）；ok = 恢复
//! 正常判定。全局单例（进程级故障姿态，跨请求持续）。
//!
//! 用法：`content-safety-server --port 18090`（缺省 18090）；配合
//! config.security.json `content_safety.endpoint =
//! "http://127.0.0.1:18090/v1/text/moderation"`。

use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::post};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};

pub const DEFAULT_PORT: u16 = 18090;
pub const MODERATION_PATH: &str = "/v1/text/moderation";
pub const CONTROL_PATH: &str = "/__control";
pub const DEFAULT_TIMEOUT_SLEEP_SECS: u64 = 10;

// mode: 0=ok / 1=fail / 2=timeout
const MODE_OK: usize = 0;
const MODE_FAIL: usize = 1;
const MODE_TIMEOUT: usize = 2;

#[derive(Default)]
pub struct AppState {
    mode: AtomicUsize,
    timeout_secs: AtomicU64,
}

impl AppState {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

/// 请求体（合同入口）。
#[derive(Debug, Deserialize)]
pub struct ModerationRequest {
    #[serde(default)]
    pub text: String,
}

/// 控制端点请求体（故障注入）。
#[derive(Debug, Deserialize)]
pub struct ControlRequest {
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub secs: Option<u64>,
}

/// 合同响应体（与 nemesis-security `SafetyVerdict` 同形）。
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct SafetyVerdict {
    pub risk: bool,
    pub labels: Vec<String>,
    pub suggestion: String,
}

/// 内置确定性测试词表（大小写不敏感子串；单一真相源——词表语义与
/// nemesis-security #18 同形但判定面独立：这是模拟服务器的判定逻辑，
/// 不是生产词表）。
pub fn judge(text: &str) -> SafetyVerdict {
    let lower = text.to_lowercase();
    const MARKERS: [(&str, &str); 6] = [
        ("cstest-politics", "politics"),
        ("cstest-porn", "porn"),
        ("cstest-violence", "violence"),
        ("cstest-contraband", "contraband"),
        ("cstest-privacy", "privacy"),
        ("cstest-review", "review_tag"),
    ];
    for (marker, label) in MARKERS {
        if lower.contains(marker) {
            if label == "review_tag" {
                // review 形态：risk=false 但 suggestion=review → 合同上
                // 仍视为命中（消费方 fail-safe 口径的实测锚点）。
                return SafetyVerdict {
                    risk: false,
                    labels: vec![label.to_string()],
                    suggestion: "review".to_string(),
                };
            }
            return SafetyVerdict {
                risk: true,
                labels: vec![label.to_string()],
                suggestion: "block".to_string(),
            };
        }
    }
    SafetyVerdict {
        risk: false,
        labels: Vec::new(),
        suggestion: "pass".to_string(),
    }
}

pub fn app(state: Arc<AppState>) -> Router {
    Router::new()
        .route(MODERATION_PATH, post(moderate))
        .route(CONTROL_PATH, post(control))
        .with_state(state)
}

async fn moderate(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ModerationRequest>,
) -> impl IntoResponse {
    match state.mode.load(Ordering::SeqCst) {
        MODE_FAIL => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error": "injected failure mode"})),
        )
            .into_response(),
        MODE_TIMEOUT => {
            let secs = state.timeout_secs.load(Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_secs(secs.max(1))).await;
            Json(judge(&req.text)).into_response()
        }
        _ => (StatusCode::OK, Json(judge(&req.text))).into_response(),
    }
}

async fn control(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ControlRequest>,
) -> impl IntoResponse {
    let mode = match req.mode.trim().to_lowercase().as_str() {
        "ok" => MODE_OK,
        "fail" => MODE_FAIL,
        "timeout" => {
            state.timeout_secs.store(
                req.secs.unwrap_or(DEFAULT_TIMEOUT_SLEEP_SECS),
                Ordering::SeqCst,
            );
            MODE_TIMEOUT
        }
        other => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error": format!("unknown mode: {other}")})),
            );
        }
    };
    state.mode.store(mode, Ordering::SeqCst);
    (StatusCode::OK, Json(json!({"mode": req.mode})))
}
