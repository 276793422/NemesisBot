//! #53 安全事件流（批一，2026-11-20）：统一发射漏斗 + 规则路由 +
//! 双出口（SSE 由 gateway 注册 / webhook 内建直发）+ 防风暴三闸 + jsonl
//! 落盘。上游真相源：`docs/REPORT/2026-11-20_安全图谱W3运行时运营批计划.md`
//! §二；上游评估：`docs/REPORT/2026-11-19_智能体安全能力图谱对照评估.md` #53。
//!
//! ## 架构（为什么是静态注册表）
//!
//! 产生点横跨四个 crate（security 管线内部 / agent estop+turn_guard /
//! bot 审批+记忆闸+MCP / web MCP handler），逐点注入 Arc 会把装配面撕开
//! 一道口子。这里沿用 nemesis-utils `degraded.rs` 的**进程级静态注册表**
//! 纪律：纯内存、parking_lot（无中毒语义——emit 在安全拦截路径上被调用，
//! 锁绝不能把拦截路径变成 panic 源）、fire-and-forget（告警链路故障不得
//! 反噬主管线）。gateway 启动时 [`configure`] + [`register_outlet`]（SSE）；
//! 各产生点 [`emit`]；gateway 降级泵旁挂 [`take_pending_digests`] 水泵。
//!
//! ## 数据流
//!
//! ```text
//! 产生点 emit(kind, level, session, tool, summary)
//!   → 规则路由（eval_rules 求值原语；rules 空 = 内置**全量**——批2
//!     扩级，出厂不按级别吞事件）
//!   → cooldown 闸（同 (rule, session) 缺省 60s；出站复扫**观测档**例外：
//!     (observe_rescan, session) 15min 窗 + 级别压 Low + 规则清单去重）
//!   → jsonl 落盘（<dir>/<YYYY-MM-DD>.jsonl，按日轮转；写失败走
//!     nemesis-utils degraded 登记 → /ready + system-alert SSE）
//!   → 各出口 budget 闸（每出口每分钟缺省 20，超出累计 digest）
//!   → 派发：SSE（gateway 注册闭包）+ webhook（内建直发，5s 超时
//!     失败即弃不重试）
//! ```
//!
//! ## 已知边界（诚实声明）
//!
//! - webhook 在无 tokio runtime 的调用线程上静默跳过（`Handle::try_current`
//!   失败即弃——生产 gateway 恒有 runtime；同步上下文（如托盘线程）只有
//!   jsonl + tracing 面）。
//! - 事件历史面 = jsonl 文件本身（EventHub 内存环形重启即丢是既有 L2
//!   边界）；#60 态势页历史卡直接读 jsonl。
//! - 规则动作词表只有 `"alert"`；未知动作装配期 WARN 剥除。#56 处置
//!   联动**不经规则 actions 接力**（2026-12-05 定案）：执行器以
//!   [`register_response_tap`] pre-rule tap 形态消费原始事件——内置规则
//!   只放 critical 全量，HIGH 级事件（处置的触发面）默认无规则命中，
//!   走 actions 语义永远到不了；executor 自带 enabled/阈值/窗口闸。
//!   已知依赖：`alerts.enabled=false` 时 emit 前置短路，tap 不跑（处置
//!   联动随告警器总闸整体停用）。

use nemesis_config::eval_rules::{Condition, get_field, match_value};
use nemesis_config::{AlertRuleConfig, SecurityAlertsConfig};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

// 事件类型单一真相源（批 0 编译裁剪 2026-12-06 提取到 alert_types）：
// re-export 保持 `crate::alert::AlertKind` 等消费路径零漂移（shim 同构）。
pub use crate::alert_types::{AlertDigest, AlertKind, AlertLevel, SecurityAlertEvent};

// ---------------------------------------------------------------------------
// Hub 状态（进程级静态注册表，degraded.rs 同纪律）
// ---------------------------------------------------------------------------

const DEFAULT_COOLDOWN: Duration = Duration::from_secs(60);
const DEFAULT_BUDGET_PER_MIN: u32 = 20;
/// 出站复扫**观测档** per-session 冷却（15 分钟）：观测档命中是遥测不是
/// 警情——60s×(rule,session) 冷却挡不住高频读码会话的成批低置信误报
/// （2026-12-04 用户纪律：观测档降频降档不刷屏；冷却窗内事件被吞，
/// jsonl 治理面留窗首条 + 首条人话说明已给出处置指引）。
const OBSERVE_RESCAN_COOLDOWN: Duration = Duration::from_secs(900);
/// 观测档冷却键 rule_id 槽位常量：全部观测事件按 (此键, session) 共窗，
/// 同会话不同规则也不再连环发射。
const OBSERVE_RESCAN_COOLDOWN_KEY: &str = "observe_rescan";
/// 内置规则（rules 空 / 未配置时启用）：**全量告警**（2026-12-04 拦截
/// 处置闭环批2 扩级，原「仅 critical」——出厂姿态拦截/告警面按用户三
/// 原则必须全量可观测，warn 级 ask 桶与 high 级硬 deny 不再被出厂路由
/// 吞掉；风暴由 cooldown + budget 闸压制，jsonl 全量留底）。
const BUILTIN_RULE_ID: &str = "__builtin_all__";
/// webhook 出口的注册名（budget 计数键）。
const WEBHOOK_OUTLET: &str = "webhook";

struct CompiledRule {
    id: String,
    conditions: Vec<Condition>,
}

struct BudgetWindow {
    window_start: Instant,
    sent: u32,
    suppressed: u32,
    last: Option<SecurityAlertEvent>,
}

struct HubState {
    enabled: bool,
    cooldown: Duration,
    budget_per_min: u32,
    rules: Vec<CompiledRule>,
    /// 出口闭包（gateway 注册 SSE；webhook 由 configure 内建注册）。
    outlets: Vec<(String, Arc<dyn Fn(&SecurityAlertEvent) + Send + Sync>)>,
    /// 处置联动 tap（在规则路由**之前**消费原始事件——内置规则只放
    /// critical 全量，HIGH 级事件默认到不了 outlets；executor 自带
    /// enabled/阈值/窗口闸，tap 面只管投递）。gateway 装配期注册。
    response_tap: Option<Arc<dyn Fn(&SecurityAlertEvent) + Send + Sync>>,
    /// cooldown 键：(rule_id, session_key) → 上次发射时刻。
    cooldowns: HashMap<(String, String), Instant>,
    /// 每出口预算窗口。
    budgets: HashMap<String, BudgetWindow>,
    /// 窗口滚动时物化的 digest，等水泵取走。
    pending_digests: Vec<AlertDigest>,
    jsonl_dir: Option<PathBuf>,
    webhook_urls: Arc<Vec<String>>,
    webhook_client: Option<reqwest::Client>,
}

impl HubState {
    fn new() -> Self {
        Self {
            enabled: true,
            cooldown: DEFAULT_COOLDOWN,
            budget_per_min: DEFAULT_BUDGET_PER_MIN,
            rules: Vec::new(),
            outlets: Vec::new(),
            response_tap: None,
            cooldowns: HashMap::new(),
            budgets: HashMap::new(),
            pending_digests: Vec::new(),
            jsonl_dir: None,
            webhook_urls: Arc::new(Vec::new()),
            webhook_client: None,
        }
    }
}

static HUB: LazyLock<Mutex<HubState>> = LazyLock::new(|| Mutex::new(HubState::new()));

/// HUB 测试串行锁（仅测试编译）：跨模块测试互斥——alert/tests 与
/// baseline/tests 都 reset/configure 同一静态 HUB，并行测试线程互相冲掉
/// 对方装配。两个测试模块的首个 jsonl 断言用例都必须持锁。
#[cfg(test)]
pub(crate) static HUB_TEST_LOCK: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// 配置与出口注册（gateway 启动时一次性）
// ---------------------------------------------------------------------------

/// 装配告警 hub。重复调用 = 重新装配（热生效语义：下次 emit 用新配置）。
///
/// `jsonl_dir` = `<workspace>/logs/security_alerts`（目录按需创建）。
pub fn configure(cfg: &SecurityAlertsConfig, jsonl_dir: PathBuf) {
    let mut st = HUB.lock();
    st.enabled = cfg.enabled;
    st.cooldown = if cfg.cooldown_secs == 0 {
        DEFAULT_COOLDOWN
    } else {
        Duration::from_secs(cfg.cooldown_secs)
    };
    st.budget_per_min = if cfg.budget_per_min == 0 {
        DEFAULT_BUDGET_PER_MIN
    } else {
        cfg.budget_per_min
    };
    st.cooldowns.clear();
    st.budgets.clear();
    st.pending_digests.clear();
    st.jsonl_dir = Some(jsonl_dir);

    // 规则编译：op 词表外 / 正则编不过 / id 空的规则 WARN 丢弃（不静默
    // 失效——坏规则要么响要么说，不许装死）；动作词表外剥除。
    st.rules = cfg
        .rules
        .iter()
        .filter_map(compile_rule)
        .collect::<Vec<_>>();

    // webhook 出口内建注册（URL 配置层信任，与 model api_base 同语义）。
    st.webhook_urls = Arc::new(cfg.webhooks.clone());
    let has_webhook = !cfg.webhooks.is_empty();
    st.webhook_client = if has_webhook { webhook_client() } else { None };
    st.outlets.retain(|(name, _)| name != WEBHOOK_OUTLET);
    if has_webhook {
        let urls = st.webhook_urls.clone();
        let client = st.webhook_client.clone();
        let handler: Arc<dyn Fn(&SecurityAlertEvent) + Send + Sync> =
            Arc::new(move |event: &SecurityAlertEvent| {
                dispatch_webhook(&client, &urls, event);
            });
        st.outlets.push((WEBHOOK_OUTLET.to_string(), handler));
    }
}

/// 编译单条规则；非法规则返回 None（调用点 WARN 丢弃）。
fn compile_rule(r: &AlertRuleConfig) -> Option<CompiledRule> {
    if r.id.trim().is_empty() {
        tracing::warn!("[security-alert] rule with empty id dropped");
        return None;
    }
    if r.when.is_empty() {
        tracing::warn!(
            "[security-alert] rule '{}' has no conditions, dropped",
            r.id
        );
        return None;
    }
    for c in &r.when {
        match c.op.as_str() {
            "equals" | "contains" | "regex" | "exists" | "gt" => {}
            other => {
                tracing::warn!(
                    "[security-alert] rule '{}' condition op '{}' unknown, rule dropped",
                    r.id,
                    other
                );
                return None;
            }
        }
        if c.op == "regex"
            && let Some(pat) = c.value.as_str()
            && regex::Regex::new(pat).is_err()
        {
            tracing::warn!(
                "[security-alert] rule '{}' regex '{}' does not compile, rule dropped",
                r.id,
                pat
            );
            return None;
        }
    }
    for a in &r.actions {
        if a != "alert" {
            // 处置动作不经规则 actions 接力——执行器以 pre-rule tap
            // 形态消费原始事件（自带 enabled/阈值/窗口闸），规则动作面
            // 维持「alert 一种」；其余动作名照旧剥除留痕。
            tracing::warn!(
                "[security-alert] rule '{}' action '{}' not supported yet, stripped",
                r.id,
                a
            );
        }
    }
    Some(CompiledRule {
        id: r.id.clone(),
        conditions: r.when.clone(),
    })
}

/// 注册具名出口（gateway 注册 SSE 闭包用）。同名覆盖。
pub fn register_outlet(name: &str, handler: Arc<dyn Fn(&SecurityAlertEvent) + Send + Sync>) {
    let mut st = HUB.lock();
    if let Some(slot) = st.outlets.iter_mut().find(|(n, _)| n == name) {
        slot.1 = handler;
    } else {
        st.outlets.push((name.to_string(), handler));
    }
}

/// 注册 #56 处置联动 tap（gateway 装配期一次）。**在规则路由之前消费
/// 原始事件**——内置规则只放 critical 全量，HIGH 级事件默认到不了
/// outlets；处置闸（enabled/阈值/窗口）由 executor 自备，tap 面零过滤
/// 只管投递。已知依赖（文档化）：`alerts.enabled=false` 时 emit_event
/// 前置短路，tap 不跑——处置联动随告警器整体停用，属既有总闸语义。
pub fn register_response_tap(handler: Arc<dyn Fn(&SecurityAlertEvent) + Send + Sync>) {
    let mut st = HUB.lock();
    st.response_tap = Some(handler);
}

// ---------------------------------------------------------------------------
// 发射
// ---------------------------------------------------------------------------

/// 便捷发射入口（产生点用）。fire-and-forget，永不 panic 永不阻塞语义。
pub fn emit(
    kind: AlertKind,
    level: AlertLevel,
    session_key: &str,
    tool: &str,
    summary: impl Into<String>,
) {
    emit_event(SecurityAlertEvent::now(
        kind,
        level,
        session_key,
        tool,
        summary.into(),
    ));
}

/// 出站复扫命中的人读补尾（2026-12-04 用户纪律：告警不得只发遥测原文，
/// 必须自带情况说明 + 修复机会指引）。仅对 `outbound_rescan_hit` 生效，
/// 其余 kind 原样返回。按命中类别（④凭据扫描 / ⑤DLP）与处置档位
/// （已脱敏 / 仅观测）分叉指引；规则路由与冷却判定发生在本补尾之前，
/// 路由字段匹配语义不受影响。
fn humanize_outbound_rescan(kind: &str, summary: &str) -> String {
    if kind != AlertKind::OutboundRescanHit.as_str() {
        return summary.to_string();
    }
    if summary.contains("content redacted") {
        return format!(
            "{summary}。情况说明：命中内容已按规则自动脱敏，原文未进入模型上下文，无需处理。"
        );
    }
    let layer_hint = if summary.contains("credential_rescan") {
        "安全设置→安全分层 ④凭据扫描 的「处置动作」可改为 redact（脱敏）或 block（拦截）"
    } else {
        "安全设置→安全分层 ⑤DLP 的「处置动作/低置信动作」可改为 redact（脱敏）或 block（拦截）；低置信规则（如电话号码形态）的常见误报来源是校验和/备案号等长数字串，确认误报可忽略或收窄规则"
    };
    format!(
        "{summary}。情况说明：工具输出中检出疑似敏感信息，当前处置为仅观测——内容未拦截未遮蔽，原文已进入模型上下文与会话历史。修复机会：{layer_hint}，或清理来源文件中的真实敏感数据。"
    )
}

/// 出站复扫 summary 的 `rules=[...]` 清单去重：同规则多命中合并为
/// `名×N`（如 14 连 `phone_international` → `phone_international×14`），
/// 保持首次出现顺序与其余文本逐字节不变。无清单段或解析失败 = 原样
/// 返回（telemetry summary 形态演化时诚实降级，不猜）。
fn dedup_rescan_rules(summary: &str) -> String {
    const MARKER: &str = "rules=[";
    let Some(start) = summary.find(MARKER) else {
        return summary.to_string();
    };
    let rest = &summary[start + MARKER.len()..];
    let Some(end) = rest.find(']') else {
        return summary.to_string();
    };
    let list = &rest[..end];
    if list.is_empty() {
        return summary.to_string();
    }
    let mut order: Vec<String> = Vec::new();
    let mut counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for name in list.split(',') {
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        if !counts.contains_key(name) {
            order.push(name.to_string());
        }
        *counts.entry(name.to_string()).or_insert(0) += 1;
    }
    let merged = order
        .iter()
        .map(|n| match counts.get(n) {
            Some(&1) => n.clone(),
            Some(&c) => format!("{n}×{c}"),
            None => n.clone(),
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{}{}{}",
        &summary[..start + MARKER.len()],
        merged,
        &rest[end..]
    )
}

/// 出站复扫命中是否为**观测档**（action != block/redact，内容未拦截未
/// 遮蔽）——telemetry summary 的稳定字面量锚点。
fn is_observe_rescan(event: &SecurityAlertEvent) -> bool {
    event.kind == AlertKind::OutboundRescanHit.as_str() && event.summary.contains("observe-only")
}

/// 带归因发射入口（处置联动用，2026-12-05）。`tool_name`/`target`
/// 进事件结构随 jsonl 落盘随出口派发，处置执行器据此定位「该禁谁」。
/// 其余语义与 [`emit`] 完全同源。
pub fn emit_attributed(
    kind: AlertKind,
    level: AlertLevel,
    session_key: &str,
    tool: &str,
    tool_name: &str,
    target: &str,
    summary: impl Into<String>,
) {
    emit_event(SecurityAlertEvent::now_attributed(
        kind,
        level,
        session_key,
        tool,
        tool_name,
        target,
        summary.into(),
    ));
}

/// 完整事件发射（jsonl 回放/测试用）。
///
/// 两段短锁结构（tap 接线后的重构）：锁①只做 enabled 检查 + tap
/// 快照，锁外跑 tap（tap 闭包可能做配置读/审计/RPC——严禁持主锁执行）；
/// 锁②做规则路由/cooldown/budget/jsonl 簿记。tap 在规则路由**之前**
/// 消费原始事件（不受规则匹配短路影响——HIGH 级事件默认无规则命中，
/// 处置闸在 executor 侧自备）。
pub fn emit_event(event: SecurityAlertEvent) {
    // 锁①：enabled 前置短路 + tap 快照。
    let tap = {
        let st = HUB.lock();
        if !st.enabled {
            return;
        }
        st.response_tap.clone()
    };
    if let Some(tap) = tap {
        tap(&event);
    }

    let plan = {
        let mut st = HUB.lock();
        // 规则路由（AND 条件组；rules 空 = 内置全量——批2 扩级）。
        let Some(rule_id) = first_matching_rule(&st, &event) else {
            return;
        };
        // cooldown 闸：常规事件按 (rule, session) 60s 窗；出站复扫**观测档**
        // 按 (observe_rescan, session) 15min 窗（遥测降频，2026-12-04）。
        // estop 类（trigger/release，BUG-20261214-034）走独立旁路：不读也不写
        // cooldown 槽——急停是操作面显式动作（天然限频），每次触发都必须
        // 送达（SSE 横幅/jsonl 证据/处置联动）；实录：同会话（session=""）
        // 无关事件（启动期 baseline_drift）占住 cooldown 槽后 60s 内 7 连
        // estop 全部静默吞掉 = 急停静音。风暴兜底仍在 outlet budget 闸。
        let observe = is_observe_rescan(&event);
        let estop_lane = event.kind == AlertKind::EstopTriggered.as_str()
            || event.kind == AlertKind::EstopReleased.as_str();
        let (key, window) = if observe {
            (
                (
                    OBSERVE_RESCAN_COOLDOWN_KEY.to_string(),
                    event.session_key.clone(),
                ),
                OBSERVE_RESCAN_COOLDOWN,
            )
        } else {
            ((rule_id.clone(), event.session_key.clone()), st.cooldown)
        };
        let due = if estop_lane {
            true
        } else {
            match st.cooldowns.get(&key) {
                Some(t) => t.elapsed() >= window,
                None => true,
            }
        };
        if !due {
            return;
        }
        if !estop_lane {
            st.cooldowns.insert(key, Instant::now());
        }
        // 观测档治理：规则清单去重（14 连同名 → 名×N）+ 级别压 Low（遥测
        // 不是警情，横幅不按 High 渲染）。
        let mut event = event;
        if observe {
            event.summary = dedup_rescan_rules(&event.summary);
            if AlertLevel::parse(&event.level).is_some_and(|l| l != AlertLevel::Low) {
                event.level = AlertLevel::Low.as_str().to_string();
            }
        }
        // 人读补尾（2026-12-04 用户纪律：出站复扫告警不得只发遥测原文，必须
        // 自带情况说明 + 修复机会指引）。在规则路由/冷却判定之后追加——路由
        // 字段匹配仍吃原始 summary，补尾不影响路由语义。
        event.summary = humanize_outbound_rescan(&event.kind, &event.summary);
        // 各出口 budget 闸 + 派发计划（锁内只做簿记，锁外派发；出口列表
        // 先快照——budget 簿记需要 &mut，不能在遍历借用里调）。
        let outlet_snapshot: Vec<(String, Arc<dyn Fn(&SecurityAlertEvent) + Send + Sync>)> = st
            .outlets
            .iter()
            .map(|(n, h)| (n.clone(), h.clone()))
            .collect();
        let mut dispatches: Vec<Arc<dyn Fn(&SecurityAlertEvent) + Send + Sync>> = Vec::new();
        for (name, handler) in outlet_snapshot {
            if budget_allows(&mut st, &name, &event) {
                dispatches.push(handler);
            }
        }
        let jsonl_dir = st.jsonl_dir.clone();
        (event, dispatches, jsonl_dir)
    };
    let (event, dispatches, jsonl_dir) = plan;

    // 落盘（先于出口——本地证据面不依赖出口健康）。
    if let Some(dir) = jsonl_dir {
        append_jsonl(&dir, &event);
    }
    tracing::warn!(
        kind = %event.kind,
        level = %event.level,
        session = %event.session_key,
        tool = %event.tool,
        "[security-alert] {}",
        event.summary
    );
    for handler in dispatches {
        handler(&event);
    }
}

/// 规则路由：返回首个命中规则的 id（rules 空 = 内置**全量**规则——
/// 批2 扩级，任何级别都告警，出厂不吞事件）。
fn first_matching_rule(st: &HubState, event: &SecurityAlertEvent) -> Option<String> {
    if st.rules.is_empty() {
        // 内置规则：级别不限（全量；用户规则可收窄）。
        return Some(BUILTIN_RULE_ID.to_string());
    }
    let record = serde_json::to_value(event).ok()?;
    for rule in &st.rules {
        if rule
            .conditions
            .iter()
            .all(|c| match get_field(&record, &c.field) {
                Some(v) => match_value(c, v),
                // 字段缺失 = 条件不成立（含 exists——无值即无存在）。
                None => false,
            })
        {
            return Some(rule.id.clone());
        }
    }
    None
}

/// 预算闸：窗口滚动时物化 digest（拆「快照→落 digest」两段避免 entry
/// 借用与 pending_digests 冲突）；未超限 = true 并计数。
fn budget_allows(st: &mut HubState, outlet: &str, event: &SecurityAlertEvent) -> bool {
    let now = Instant::now();
    let budget = st.budget_per_min;
    let snapshot = {
        let w = st
            .budgets
            .entry(outlet.to_string())
            .or_insert_with(|| BudgetWindow {
                window_start: now,
                sent: 0,
                suppressed: 0,
                last: None,
            });
        let expired = now.duration_since(w.window_start) >= Duration::from_secs(60);
        // 先快照旧窗口值（BUG-20261121-072：digest 聚合的是翻滚前被压掉的
        // 计数——reset 放在快照前会把 suppressed_before 恒清成 0，emit 驱动
        // 的翻滚永不落 digest），后翻滚。
        let snap = (expired, w.suppressed, w.last.clone());
        if expired {
            w.window_start = now;
            w.sent = 0;
            w.suppressed = 0;
            w.last = None;
        }
        snap
    };
    let (expired, suppressed_before, last_before) = snapshot;
    if expired && suppressed_before > 0 {
        st.pending_digests.push(AlertDigest {
            outlet: outlet.to_string(),
            suppressed: suppressed_before,
            last_kind: last_before
                .as_ref()
                .map(|e| e.kind.clone())
                .unwrap_or_default(),
            last_summary: last_before
                .as_ref()
                .map(|e| e.summary.clone())
                .unwrap_or_default(),
        });
    }
    let w = st.budgets.get_mut(outlet).expect("entry inserted above");
    if w.sent < budget {
        w.sent += 1;
        true
    } else {
        w.suppressed += 1;
        w.last = Some(event.clone());
        false
    }
}

/// 水泵取走物化好的 digest（gateway 降级泵旁挂消费 → SSE）。
/// 取走前先惰性滚动已到期的窗口，让停发后的超限计数也能落 digest。
pub fn take_pending_digests() -> Vec<AlertDigest> {
    let mut st = HUB.lock();
    let now = Instant::now();
    let outlets: Vec<String> = st.budgets.keys().cloned().collect();
    for outlet in outlets {
        let snapshot = st.budgets.get(&outlet).and_then(|w| {
            if now.duration_since(w.window_start) >= Duration::from_secs(60) {
                Some((w.suppressed, w.last.clone()))
            } else {
                None
            }
        });
        if let Some((suppressed, last)) = snapshot {
            if suppressed > 0 {
                st.pending_digests.push(AlertDigest {
                    outlet: outlet.clone(),
                    suppressed,
                    last_kind: last.as_ref().map(|e| e.kind.clone()).unwrap_or_default(),
                    last_summary: last.as_ref().map(|e| e.summary.clone()).unwrap_or_default(),
                });
            }
            if let Some(w) = st.budgets.get_mut(&outlet) {
                w.window_start = now;
                w.sent = 0;
                w.suppressed = 0;
                w.last = None;
            }
        }
    }
    std::mem::take(&mut st.pending_digests)
}

// ---------------------------------------------------------------------------
// 出口：webhook 直发（内建）
// ---------------------------------------------------------------------------

/// webhook 出口共享 client 构造（单一测试缝）。BUG-20261123-024：reqwest
/// 默认重定向策略跨主机 **307/308 保方法保 body**——webhook POST 的
/// SecurityAlertEvent 载荷（凭据扫描/DLP 告警的 evidence 字段可含检出
/// 的真实秘密）会随重定向转发到第三方主机；webhook URL 还常内嵌 query
/// token（钉钉/飞书形态）。同族防线 BUG-20261109-014（channels base.rs
/// 等 webhook POST 面）已确立「带凭据外呼统一 no_cross_host」纪律，本
/// 出口晚于该防线落地（2026-11-20 a03d4ee3）漏挂。单一真相源
/// `nemesis_utils::http_redirect`：同源跟随（CDN/网关合规场景不断链），
/// 跨源 `stop()` 把 3xx 透传为最终响应——投递语义与现状一致（状态码
/// 本就不检查，非 2xx 静默），只有跨主机第二跳不再发生。
fn webhook_client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(nemesis_utils::http_redirect::no_cross_host_redirect_policy())
        .build()
        .ok()
}

/// webhook 投递失败日志行构造（BUG-20261123-025 测试缝：URL 与错误串都
/// 过 redact_url_secrets 再拼接——凭据随 URL 进日志即泄露，channels
/// BUG-20261109-006 同族纪律，单一真相源 nemesis_utils::sanitize）。
fn webhook_failure_log_line(url: impl std::fmt::Display, e: impl std::fmt::Display) -> String {
    format!(
        "[security-alert] webhook {} delivery failed: {}",
        nemesis_utils::sanitize::redact_url_secrets(url),
        nemesis_utils::sanitize::redact_url_secrets(e)
    )
}

/// webhook 直发：逐 URL POST JSON envelope，5s 超时失败即弃不重试
/// （best-effort——告警链路故障不得反噬主管线）。无 tokio runtime 的
/// 调用线程静默跳过（见模块文档已知边界）。
fn dispatch_webhook(client: &Option<reqwest::Client>, urls: &[String], event: &SecurityAlertEvent) {
    let Some(client) = client else { return };
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let payload = serde_json::to_value(event).unwrap_or(serde_json::Value::Null);
    let client = client.clone();
    let urls: Vec<String> = urls.to_vec();
    handle.spawn(async move {
        for url in &urls {
            let result = client.post(url).json(&payload).send().await;
            if let Err(e) = result {
                // 不重试不升级——单条 WARN 留痕即可（风暴面由 cooldown 闸压）。
                tracing::debug!("{}", webhook_failure_log_line(url, &e));
            }
        }
    });
}

// ---------------------------------------------------------------------------
// 出口：jsonl 落盘（按日轮转）
// ---------------------------------------------------------------------------

fn append_jsonl(dir: &PathBuf, event: &SecurityAlertEvent) {
    // BUG-20261228-101：轮转命名钟 = Local 日。态势页 alerts_summary 的
    // by_day 桶键取文件名日期段，Utc 命名在非 UTC 时区与同页 audit_trends
    // （Local 窗，BUG-20261222-020 同族教义「窗口钟必须与写者同钟」）分桶
    // 分叉：UTC+8 本地 00:00–08:00 的告警落昨天标签。全产品按日分桶
    // （cluster_log/audit_log/usage_store）均 Local，此处对齐。
    let date = chrono::Local::now().format("%Y-%m-%d");
    let path = dir.join(format!("{date}.jsonl"));
    // 目录按需创建（模块文档承诺的形态；首次发射时 logs/security_alerts
    // 尚不存在。失败不提前返回——open 的错误照常走 degraded 报告）。
    // 留存归 logs_sweeper `security_alerts` 族 TTL 清扫（BUG-20261219-011）。
    let _ = std::fs::create_dir_all(dir);
    let result = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut f| {
            // 逐条撕裂尾修复撤除（BUG-20261222-019，chat_log
            // BUG-20261222-012 同判据）：本 jsonl 无锁多写者（多 agent loop
            // 并发拦截发射），补尾的探测+写与他写者 write_all 半途不可区分，
            // 补出的 `\n` 劈行。崩溃残留尾行由读端逐行隔离兜底（态势页
            // timeline/summary 逐行解码，粘行只损失粘住那条）。
            let mut line = serde_json::to_string(event).unwrap_or_default();
            line.push('\n');
            std::io::Write::write_all(&mut f, line.as_bytes())
        });
    if let Err(e) = result {
        // 写失败不 panic 不升级：走 nemesis-utils degraded 登记表
        // （/ready + system-alert SSE 可见）；登记表自身去抖不会刷爆。
        nemesis_utils::degraded::report(
            "security_alerts_jsonl",
            format!("{}: {}", path.display(), e),
        );
    }
}

// ---------------------------------------------------------------------------
// 测试辅助
// ---------------------------------------------------------------------------

/// 清空 hub 状态（仅测试用）。生产代码禁止调用。
pub fn reset_for_tests() {
    let mut st = HUB.lock();
    *st = HubState::new();
}

/// 当前规则数与出口名（测试断言面）。
pub fn status_for_tests() -> (usize, Vec<String>) {
    let st = HUB.lock();
    (
        st.rules.len(),
        st.outlets.iter().map(|(n, _)| n.clone()).collect(),
    )
}

// `pub(crate)`：pipeline/tests 的 ask 桶告警测试共用本模块的 HUB 串行
// 锁（两把锁无互斥，并行调度下照样互踩）。
#[cfg(test)]
pub(crate) mod tests;
