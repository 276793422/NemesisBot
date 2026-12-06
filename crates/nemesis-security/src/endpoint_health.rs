//! #13 模型端点健康（W3 批二 2026-12-05）：LLM 主通道调用出口的动态
//! 失败率环形计数 + 突增告警（kind=model_endpoint_degradation，Medium，
//! **只报不切**——不自动换模型/不改路由，处置决策留给人）。
//!
//! 埋点单点 = `nemesis-agent` 的 `AgentLoop::chat_call_bounded`（首捕/
//! 429 环/transient 环/hook 重呼/长度阶梯重发全走它；流式形态是 provider
//! 包装器，包装后同样从 `chat()` 进）。杂务通道（compact/标题/探针）不经
//! 此函数——不污染主模型健康判定。
//!
//! 判定语义（纯函数 [`degrade_detected`]）：窗口 ≥20 样本时，「基线段
//! （前 len-10 个）失败率 <10% 且最近 10 个失败率 ≥30%」= 突增。从头全败
//! （无健康基线）不触发——那是配置错不是「劣化」，静态核查
//! （`security.endpoint.probe`）的可达性面管它。触发后限频 10 分钟
//! （同模型）+ 清窗重臂（持续劣化已被报过一次，之后是新常态，防告警疲劳）。

use crate::alert::{self, AlertKind, AlertLevel};
use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

/// 环形窗口容量（足够覆盖判定窗 + 历史基线段）。
const WINDOW_CAP: usize = 120;
/// 「最近」段长度（突增检测的观察窗）。
const RECENT: usize = 10;
/// 基线段最少样本数（不足则不判定——样本太少分母无意义）。
const BASELINE_MIN: usize = 10;
/// 突增触发线：最近段失败率 ≥ 30%。
const DEGRADE_TRIGGER: f64 = 0.30;
/// 基线上限：基线段失败率 < 10% 才算「健康基线」（否则无突增可言）。
const BASELINE_MAX: f64 = 0.10;
/// 同模型告警限频（触发后冷却期；配合清窗重臂）。
const ALERT_COOLDOWN: Duration = Duration::from_secs(600);

#[derive(Default)]
struct ModelWindow {
    /// 环形样本（true = 成功）。判定只用布尔序列；时刻不存（省内存，
    /// 诊断面用 total/fail 计数 + last_alert_ms 已足够）。
    samples: VecDeque<bool>,
    /// 累计计数（快照观察面；不受清窗重臂影响）。
    total: u64,
    fail: u64,
    /// 上次突增告警时刻（限频）。
    last_alert: Option<Instant>,
}

static ENDPOINTS: std::sync::RwLock<BTreeMap<String, ModelWindow>> =
    std::sync::RwLock::new(BTreeMap::new());

/// 突增判定（纯函数）。窗口 ≥ `RECENT + BASELINE_MIN` 样本时：基线段
/// 失败率 < [`BASELINE_MAX`] 且最近段失败率 ≥ [`DEGRADE_TRIGGER`]。
fn degrade_detected(samples: &VecDeque<bool>) -> bool {
    let n = samples.len();
    if n < RECENT + BASELINE_MIN {
        return false;
    }
    let recent_fail = samples.iter().skip(n - RECENT).filter(|&&ok| !ok).count();
    let base_fail = samples.iter().take(n - RECENT).filter(|&&ok| !ok).count();
    let base_len = n - RECENT;
    let base_rate = base_fail as f64 / base_len as f64;
    let recent_rate = recent_fail as f64 / RECENT as f64;
    base_rate < BASELINE_MAX && recent_rate >= DEGRADE_TRIGGER
}

/// LLM 调用出口埋点（fire-and-forget，永不 panic 永不阻塞——锁竞争或
/// poison 全部静默吞掉，健康监控不能反噬调用链）。
pub fn record(model_alias: &str, ok: bool) {
    let alias = model_alias.trim();
    if alias.is_empty() {
        return;
    }
    let Ok(mut map) = ENDPOINTS.write() else {
        return;
    };
    let win = map.entry(alias.to_string()).or_default();
    win.total += 1;
    if !ok {
        win.fail += 1;
    }
    win.samples.push_back(ok);
    while win.samples.len() > WINDOW_CAP {
        win.samples.pop_front();
    }
    // 限频闸先于判定：冷却期内不判定（防冷却到期瞬间旧窗口立刻重触发
    // 的噪声——重臂后的新基线需要真实新样本）。
    if win.last_alert.is_some_and(|t| t.elapsed() < ALERT_COOLDOWN) {
        return;
    }
    if degrade_detected(&win.samples) {
        let base_len = win.samples.len() - RECENT;
        let recent_fail = win
            .samples
            .iter()
            .skip(win.samples.len() - RECENT)
            .filter(|&&ok| !ok)
            .count();
        let base_fail = win.samples.iter().take(base_len).filter(|&&ok| !ok).count();
        win.last_alert = Some(Instant::now());
        // 清窗重臂：告警后窗口从零积累（持续劣化已被报过一次，之后是
        // 新常态；避免基线被污染后判定语义漂移）。
        win.samples.clear();
        let summary = format!(
            "模型端点劣化: {alias} 最近{RECENT}次失败 {recent_fail}/{RECENT}（基线段 {base_fail}/{base_len}）——只报不切，处置留人工"
        );
        // 锁外发射（emit 内部自持 HUB 锁；本模块锁先释放避免嵌套）。
        drop(map);
        alert::emit(
            AlertKind::ModelEndpointDegradation,
            AlertLevel::Medium,
            "",
            "model_endpoint",
            summary,
        );
    }
}

/// 健康快照（WSAPI `security.endpoint.status` / overview endpoint 段）。
pub fn snapshot() -> serde_json::Value {
    let Ok(map) = ENDPOINTS.read() else {
        return serde_json::json!({ "watching": false, "models": [] });
    };
    let models: Vec<serde_json::Value> = map
        .iter()
        .map(|(alias, win)| {
            let n = win.samples.len();
            let recent_len = n.min(RECENT);
            let recent_fail = win
                .samples
                .iter()
                .skip(n.saturating_sub(RECENT))
                .filter(|&&ok| !ok)
                .count();
            let recent_rate = if recent_len > 0 {
                recent_fail as f64 / recent_len as f64
            } else {
                0.0
            };
            let in_cooldown = win.last_alert.is_some_and(|t| t.elapsed() < ALERT_COOLDOWN);
            serde_json::json!({
                "model": alias,
                "total": win.total,
                "fail": win.fail,
                "window": n,
                "recent_fail_rate": (recent_rate * 1000.0).round() / 1000.0,
                "degraded_watch": in_cooldown,
                "last_alert_secs_ago": win.last_alert.map(|t| t.elapsed().as_secs()),
            })
        })
        .collect();
    serde_json::json!({
        "watching": true,
        "models": models,
    })
}

/// 测试重置（同 alert::reset_for_tests 先例——进程级静态，测试间互染）。
pub fn reset_for_tests() {
    if let Ok(mut map) = ENDPOINTS.write() {
        map.clear();
    }
}

// ---------------------------------------------------------------------------
// 静态核查面（security.endpoint.probe 消费；HTTP 编排在 handler 侧——
// 本 crate 不引 async runtime 探针）
// ---------------------------------------------------------------------------

/// 回环/私网主机判定（明文传输的合法性分级）。
fn is_local_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']); // IPv6 URL 方括号形态
    if h == "localhost" || h == "::1" || !h.contains('.') {
        // 裸主机名（内网 hosts / 单标鉴）
        return true;
    }
    match h.parse::<std::net::IpAddr>() {
        // IPv4 私网三段 + 回环；IPv6 只认回环（ULA fc00::/7 不在这里扩——
        // 罕见形态漏判成 warn 是安全侧安全方向）。
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private(),
        Ok(std::net::IpAddr::V6(ip)) => ip.is_loopback(),
        Err(_) => false,
    }
}

/// 端点 scheme 静态分类（纯函数）：(status, detail) 四态同基线词表。
/// https = pass「TLS 加密」；http + 回环/私网 = info「明文（本地/内网）」
/// ——本地推理网关（cc-switch/ollama）是合法形态；http + 公网 = warn
/// 「明文传输」；非 http(s) = fail「无法识别」。
pub fn classify_scheme(api_base: &str) -> (&'static str, String) {
    let trimmed = api_base.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return (
            "fail",
            format!("api_base 无 scheme（{trimmed:?}）——无法判定传输安全"),
        );
    };
    let host = rest.split(['/', '?', ':']).next().unwrap_or("").to_string();
    match scheme.to_ascii_lowercase().as_str() {
        "https" => ("pass", format!("TLS 加密（{host}）")),
        "http" if is_local_host(&host) => ("info", format!("明文但回环/私网（{host}）")),
        "http" => (
            "warn",
            format!("明文传输（公网 {host}）——凭据与对话内容明文过网"),
        ),
        other => (
            "fail",
            format!("无法识别的 scheme（{other}）——仅 http/https 可探"),
        ),
    }
}

#[cfg(test)]
mod tests;
