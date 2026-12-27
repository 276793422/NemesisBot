//! 轮内预算/限流重试常量与 429 退避梯子、RateLimitStatus、限流状态 set/clear/retry_status/send_retry_progress。
//!
//! 自 `loop.rs` 物理搬迁；语义零变化。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

/// Grace-round nudge injected when the tool-call budget is exhausted (②).
/// The model gets one extra round to synthesize a final answer from the work
/// already done, instead of hard-stopping with "Max iterations reached". This
/// is a TRANSIENT system message — appended to the built message list for the
/// grace round only, never persisted to instance history or session_log.
pub(crate) const GRACE_ROUND_NUDGE: &str = "工具调用预算已用尽，不要再调用任何工具。请基于已完成的工作给出最终答复：总结完成了什么、还有什么没做、需要用户做哪些决定。";

/// Max retries for transient LLM errors (network / stream / 5xx) before giving
/// up (③). Retries do NOT consume the `turns_used` budget — the increment at
/// the end of an iteration happens once regardless of how many retries it took
/// to get a successful response.
pub(crate) const MAX_TRANSIENT_RETRIES: u32 = 3;

/// 网络不可达等待环（B66，2026-12-27）：断网/路由不可达形态的长等待重试
/// 环——限流环同构（梯子 + 预算 + 快照 + 进度帧 + 三闸）。形态识别
/// `is_unreachable_error_shape`（os error 10051/10065/10060 与 errno 文案；
/// 刻意排除 connection refused 与 DNS 解析失败——等待无意义，维持
/// transient 快速环）。此前这类形态落 transient 环（3 次 1/2/4s ≈7s
/// 终局），断网超过数秒任务即失败终止需人手动重发；等待环在网络恢复后
/// 自动续跑同一调用（探测性重试：调用成功即出环）。
/// 等待梯子（秒）：前 3 档快速抓秒级抖动（WiFi 切换/VPN 重连），后 7 档
/// 放宽等网络恢复；总跨度 1210s，与默认预算 1800s 匹配。
pub(crate) const NETWORK_WAIT_BACKOFF_LADDER: [u64; 10] =
    [10, 20, 40, 60, 90, 120, 150, 180, 240, 300];

/// 网络等待环总预算默认 1800s（等待 + 调用累计）——0 = 不限。
/// `agents.defaults.network_wait_budget_secs` 覆盖。
pub const DEFAULT_NETWORK_WAIT_BUDGET_SECS: u64 = 1800;

/// 网络等待环默认探测次数。0 = 禁环（不可达形态落回 transient 快速环，
/// 即 2026-12-27 之前的行为）。`agents.defaults.network_wait_retries` 覆盖。
pub(crate) const DEFAULT_NETWORK_WAIT_RETRIES: i64 = 10;

/// 网络等待环探测梯子取值（attempt 从 1 起计；超出阶梯长度取末档）。
pub(crate) fn network_wait_ladder_secs(attempt: u32) -> u64 {
    NETWORK_WAIT_BACKOFF_LADDER[(attempt as usize)
        .saturating_sub(1)
        .min(NETWORK_WAIT_BACKOFF_LADDER.len() - 1)]
}

/// 429 限流重试环：限流重试间隔阶梯（秒）——
/// 前 4 档翻倍爬升抓瞬时抖动，后 6 档每档 +30s 线性放宽等限流窗口过去；
/// 总跨度 885s ≈ 14.8 分钟。上游带 Retry-After 时取 max(上游要求, 阶梯值)
/// （遵从上游，但不低于本地阶梯）。
const RATE_LIMIT_BACKOFF_LADDER: [u64; 10] = [5, 10, 20, 40, 60, 90, 120, 150, 180, 210];

/// 限流分类词表：`rate limited by provider` = FailoverError::RateLimit 的
/// Display 前缀（llm_bridge 保真展平）；`429` / `too many requests` 兜底
/// 裸文本形态（对齐 providers 侧 error_classifier 口径）；`overloaded` =
/// FailoverError::Overloaded 的 Display 尾词（502/503 过载，状态码在展平
/// 时已丢失）——providers 侧既有约定就是按限流对待（error_classifier
/// 「Overloaded treated as rate_limit」），loop 层词表必须同步对齐，否则
/// 过载首败即终局（BUG 实证：provider codex is overloaded 一次
/// 报死，复杂长链路任一轮踩 503 即全任务报废）。
pub(crate) const RATE_LIMIT_ERROR_KEYWORDS: [&str; 5] = [
    "rate limited by provider",
    "429",
    "too many requests",
    "overloaded",
    // cc-switch / one-api 系流内限流实测文案（"Concurrency limit exceeded
    // for account"）——CLI 型 lane stderr 原文直通等不经分类器的路径兜底
    //（2026-11-17 治本批；llm_error_class matches_rate_limit 双写同步）。
    "concurrency limit",
];

/// 展示标签：限流环内错误含 "overloaded"（FailoverError:
/// Overloaded 的 Display 尾词）→「上游过载」；其余（429 等真限流）→
/// 「上游限流」。此前两态共用「上游限流」文案——号池过载（502/503）被
/// 误报成限流，用户排障方向被带偏（gpt-5.6-sol 风暴）。环归类口径
/// 不变（Overloaded 照旧进限流环），只改展示层。
pub(crate) fn rate_limit_display_label(err_text: &str) -> &'static str {
    if err_text.to_lowercase().contains("overloaded") {
        "上游过载"
    } else {
        "上游限流"
    }
}

/// 词表命中判定：纯数字关键词要求词边界（两侧非 `[A-Za-z0-9_]`），其余
/// 维持 contains 语义（BUG-20261107-019）。裸 contains("429") 会把长数字里
/// 嵌的 429 误判进限流环——中转端口号（`:8429/`）的 connect error、毫秒
/// 时长（`2429ms`）的 timeout 文案，本应走 transient 环快速重试，误入限流
/// 环 = 退避梯子（5→210s）+「上游限流」误标 + FallbackProvider cooldown
/// 记账。与 llm_error_class 词边界纪律（`\b402\b`/`\b401\b`/`\b403\b`/
/// `\b429\b`，BUG-20261107-019 同批）对齐。
pub(crate) fn keyword_hit(err_lower: &str, keyword: &str) -> bool {
    if !keyword.bytes().all(|b| b.is_ascii_digit()) {
        return err_lower.contains(keyword);
    }
    let hay = err_lower.as_bytes();
    let needle = keyword.as_bytes();
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut i = 0;
    while i + needle.len() <= hay.len() {
        if &hay[i..i + needle.len()] == needle
            && (i == 0 || !is_word(hay[i - 1]))
            && (i + needle.len() == hay.len() || !is_word(hay[i + needle.len()]))
        {
            return true;
        }
        i += 1;
    }
    false
}

/// 阶梯取值（attempt 从 1 起计；超出阶梯长度取末档）。
pub(crate) fn rate_limit_ladder_secs(attempt: u32) -> u64 {
    RATE_LIMIT_BACKOFF_LADDER[(attempt as usize)
        .saturating_sub(1)
        .min(RATE_LIMIT_BACKOFF_LADDER.len() - 1)]
}

/// 从错误文本提取 ProviderAdapter 折进的 `(retry_after=Ns)` 后缀。
pub(crate) fn extract_retry_after_secs(err: &str) -> Option<u64> {
    let idx = err.find("(retry_after=")?;
    let rest = &err[idx + "(retry_after=".len()..];
    let end = rest.find(|c: char| !c.is_ascii_digit())?;
    rest[..end].parse().ok()
}

/// 限流等待秒数：max(Retry-After, 阶梯值)——上游要求更长就等更长。
pub(crate) fn rate_limit_wait_secs(err: &str, attempt: u32) -> u64 {
    extract_retry_after_secs(err).map_or_else(
        || rate_limit_ladder_secs(attempt),
        |ra| ra.max(rate_limit_ladder_secs(attempt)),
    )
}

/// provider lane 默认单请求超时（秒）。与
/// `nemesis_providers::factory::DEFAULT_TIMEOUT_SECS`（超时阶梯最内层
/// 真相源）同值——providers 是本 crate 的 **dev-dep**，lib 代码不可引用，
/// 属刻意双写；`config_watch_tests::provider_lane_default_double_write_is_pinned`
/// 钉住，漂移即红。跟随主语义见
/// `config_watch::current_provider_call_timeout_secs`（per-model
/// `timeout_secs` 加 [`PROVIDER_CALL_TIMEOUT_MARGIN_SECS`] 余量，缺条目
/// 落本值同款加余量；显式 `agents.defaults.provider_call_timeout_secs`
/// 直接采信，0 = 关）——超时阶梯纪律「外层必须大于内层」：旧恒定 480
/// 低于内层 600，480~600s 的诚实慢响应被外层误杀（正是 180→480 加固想
/// 消灭的「诚实调用被超时误杀」形态在 480~600 区间的残留），per-model
/// timeout 放宽被静默截断（factory「>0 透传用户显式配置」契约违约）。
pub(crate) const PROVIDER_LANE_DEFAULT_TIMEOUT_SECS: u64 = 600;

/// 外层包裹超时相对 provider 请求超时的余量：内层 HTTP 超时先放弃（错误
/// 分类准确），外层只兜底防 provider 内部无超时路径。与集群 RPC client
/// `SOCKET_IO_TIMEOUT_MARGIN`（socket = 外层 + 30s 回收阻塞线程）同款
/// 「+30s 余量」先例形态。
pub const PROVIDER_CALL_TIMEOUT_MARGIN_SECS: u64 = 30;
/// 限流重试环总预算默认 900s（等待 + 调用累计）——
/// 10 次上限只限次数不限总时长（实测 46 分钟无熔断）。0 = 不限。
/// `agents.defaults.rate_limit_budget_secs` 覆盖。
pub const DEFAULT_RATE_LIMIT_BUDGET_SECS: u64 = 900;
/// [`AgentLoop::retry_status`] 读侧过期阈值：写侧在 turn 被 abort（E-STOP
/// /进程取消）时来不及清——快照超时未更新即视为失效，读侧顺手回收。
pub const RETRY_STATUS_STALE_SECS: u64 = 300;

/// BUG ①：单会话限流重试的实时快照（WSAPI `agent.retry_status`
/// 读，前端切回会话后占位区显示「第 N/M 次重试」而非哑转圈）。
#[derive(Debug, Clone)]
pub struct RateLimitStatus {
    pub retry: u32,
    pub max_retries: u32,
    pub wait_secs: u64,
    pub model: String,
    /// 展示标签（「上游限流」/「上游过载」）——环归类不变，只改展示层
    /// ；由 [`rate_limit_display_label`] 生成。
    pub label: &'static str,
    /// 写入时刻（读侧判过期用 [`RETRY_STATUS_STALE_SECS`]）。
    pub updated_at: std::time::Instant,
}

impl RateLimitStatus {
    /// 剩余等待秒数 = `wait_secs - 写入至今`（钳 ≥0）。倒计时滚动投影
    /// （2026-11-17）：写侧只在每轮重试开始写一次快照，wait_secs 是本轮
    /// 完整等待值；读侧按 elapsed 折算剩余，前端每拍拿到的值单调递减、
    /// 本地秒级 tick 在拍间插值——数字不回跳。
    pub fn remaining_secs(&self) -> u64 {
        self.wait_secs
            .saturating_sub(self.updated_at.elapsed().as_secs())
    }
}

impl AgentLoop {
    /// BUG ①：重试环写实时快照（每轮覆盖）。
    pub(crate) fn set_rate_limit_status(&self, session_key: &str, st: RateLimitStatus) {
        self.rate_limit_status
            .lock()
            .insert(session_key.to_string(), st);
    }

    /// BUG ①：turn 收尾（成功/耗尽/预算终局）清快照。
    pub(crate) fn clear_rate_limit_status(&self, session_key: &str) {
        self.rate_limit_status.lock().remove(session_key);
    }

    /// BUG ①：WSAPI 读取口。超 [`RETRY_STATUS_STALE_SECS`] 未更新
    /// 的快照视为失效（E-STOP abort 清不掉的残留）——返回 None 并顺手回收。
    pub fn retry_status(&self, session_key: &str) -> Option<RateLimitStatus> {
        let map = self.rate_limit_status.lock();
        if let Some(st) = map.get(session_key)
            && st.updated_at.elapsed() <= std::time::Duration::from_secs(RETRY_STATUS_STALE_SECS)
        {
            return Some(st.clone());
        }
        drop(map);
        self.clear_rate_limit_status(session_key);
        None
    }

    /// 429 重试进度对用户可见（「显式进度」）——经 outbound_tx 直发
    /// 一条状态文本；不置 sent_in_round、不影响终局回复发布。tx 未装配
    /// （B 端 worker 等场景）静默重试。
    pub(crate) async fn send_retry_progress(&self, context: &RequestContext, text: String) {
        if let Some(ref tx) = self.outbound_tx {
            let outbound = nemesis_types::channel::OutboundMessage {
                channel: context.channel.clone(),
                chat_id: context.chat_id.clone(),
                content: text,
                message_type: String::new(),
                meta: nemesis_types::channel::OutboundMeta {
                    model: Some(self.current_display_model()),
                    // 会话键随行（web 通道按会话记录，进度条也进历史）。
                    session_key: (!context.session_key.is_empty())
                        .then(|| context.session_key.clone()),
                    source_node: None,
                    task_id: None,
                    sync_via: None,
                    // 限流进度帧走压缩注记同款 note_kind 豁免（2026-11-20）：
                    // 出站投影 role=system（不触发前端完成语义——此前
                    // role=assistant 会让 receive handler flush 进行中时间线
                    // + 清 busy，用户观察为「回执打断中间流程 + 停止按钮
                    // 消失 + 回复到场后回执永久留屏」）。前端渲染为折叠
                    // 徽标（noteKind=rate_limit，带倒计时），终局回复到场
                    // 扫除。receipt:true 瞬态帧不落盘 → 不占行号锚（行号锚
                    // 漂移根修）。
                    note_kind: Some("rate_limit".to_string()),
                    receipt: true,
                    occupies: Some(false),
                },
            };
            if let Err(e) = tx.send(outbound).await {
                warn!("[AgentLoop] Failed to send retry progress: {}", e);
            }
        }
    }
}
