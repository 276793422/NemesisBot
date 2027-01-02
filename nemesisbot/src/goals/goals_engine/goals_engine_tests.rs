//! `inject_chat_id` 回归锁（BUG-20261117-goals-echo）。
//!
//! 背景：goals 引擎反馈轮注入消息的 chat_id 曾直接填裸 session_key
//! （`agent:main:session:<id>`），agent 回复出站同 chat_id 被 WebChannel
//! 拒投（只认 `web:<conn>` 形态）——bench `goal_gate` 流 B 的效果面断言
//! 90s 超时。修复 = 注入 chat_id 经 conv_router 解析活跃 web 连接
//! （委托 `post_agent::resolve_inject_chat_id` 单一真相源，events/loops
//! 注入器同款），无绑定回落 `web:<会话id>` 通道原生形态（死会话软失败
//! 语义，回复仍落历史）。
//!
//! 三义钉死：
//! 1. 有绑定 → target 解析出绑定值（`web:<conn>` 实时形态）；
//! 2. 无绑定 → 回落 `web:<会话id>` 通道原生形态（历史投递，不 panic 不空串）；
//! 3. 绑定更新（latest-wins）→ target 跟进新值（tab 重开场景）。

use super::{inject_chat_id, note_outbound_lagged};

/// 会话键形态（与生产注入路径一致的裸 session_key 输入）。
const SESSION_KEY: &str = "agent:main:session:goal-echo-test";

#[test]
fn bound_session_resolves_to_web_chat_id() {
    let router = std::sync::Arc::new(nemesis_web::ConvRouter::new());
    router.bind(SESSION_KEY, "web:conn-abc");
    let chat_id = inject_chat_id(&router, SESSION_KEY);
    assert_eq!(chat_id, "web:conn-abc", "有绑定必须解析出 web:<conn> 形态");
}

#[test]
fn unbound_session_falls_back_to_channel_native_form() {
    let router = std::sync::Arc::new(nemesis_web::ConvRouter::new());
    let chat_id = inject_chat_id(&router, SESSION_KEY);
    assert_eq!(
        chat_id, "web:goal-echo-test",
        "无绑定回落 web:<会话id> 通道原生形态（死会话软失败：回复仍落历史）"
    );
}

#[test]
fn rebinding_follows_latest_bind() {
    let router = std::sync::Arc::new(nemesis_web::ConvRouter::new());
    router.bind(SESSION_KEY, "web:conn-old");
    assert_eq!(inject_chat_id(&router, SESSION_KEY), "web:conn-old");
    // tab 关闭重开：新连接重新 bind（latest-wins），注入必须跟进新值。
    router.bind(SESSION_KEY, "web:conn-new");
    assert_eq!(inject_chat_id(&router, SESSION_KEY), "web:conn-new");
}

#[test]
fn other_session_binding_does_not_leak() {
    let router = std::sync::Arc::new(nemesis_web::ConvRouter::new());
    router.bind("agent:main:session:other", "web:conn-other");
    let chat_id = inject_chat_id(&router, SESSION_KEY);
    assert_eq!(
        chat_id, "web:goal-echo-test",
        "其他会话的绑定不得串到本会话（会话键隔离）"
    );
}

// ============================================================
// 出站 Lagged 记账（BUG-20261117-076）
// ============================================================

/// Lagged 丢帧必须先入 bus 出站丢失账本再 warn——`lagged_outbound()`
/// 指标完整性（bus 记账协议要求全部订阅端入账；本 watcher 此前只 warn
/// 是家族横扫的唯一漏网点）。突变验证：摘掉 helper 内 record 调用本测
/// 必红。
#[tokio::test]
async fn outbound_lagged_records_into_bus_accounting() {
    let bus = std::sync::Arc::new(nemesis_bus::MessageBus::with_capacity(2));
    let mut rx = bus.subscribe_outbound();
    // 容量 2 灌 4 条（订阅在先，发布不丢）→ 接收端首帧必报 Lagged(2)。
    for i in 0..4 {
        bus.publish_outbound(nemesis_types::channel::OutboundMessage::new(
            "web",
            "chat-lag",
            &format!("m{i}"),
        ));
    }
    let n = match rx.recv().await {
        Ok(_) => panic!("超容量灌入 + 零消费的首帧 recv 必报 Lagged"),
        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => n,
        Err(e) => panic!("unexpected recv error: {e:?}"),
    };
    assert_eq!(n, 2, "容量 2 灌 4 条：首帧 recv 必报 Lagged(2)");
    assert_eq!(bus.lagged_outbound(), 0, "处理前账本必须还是 0");

    note_outbound_lagged(&bus, n);
    assert_eq!(
        bus.lagged_outbound(),
        2,
        "Lagged(n) 必须入 bus 出站丢失账本（不只 warn）"
    );
}

// ============================================================
// 证据面（P2 提案式评估闸）：读窥保留 / 结论清除语义
// ============================================================

use std::collections::HashMap;
use std::sync::Arc;

use super::GoalsEngine;

/// 最小测试引擎（无 LLM 依赖：evaluate 的无 goal / md 缺失路径在
/// loop_for_session 之前返回；apply_proposal_verdict / block_goal /
/// default_continuation 不调 LLM）。material 注入真实注册表——证据
/// 保留/清除断言直接读它。返回 (engine, bus)——BUG-20261214-021
/// 起注入接受度决定 bump，测试需要持 bus 引用订阅入站接收者（拒绝形态 =
/// 不订阅）。
fn test_engine(ws: &std::path::Path) -> (Arc<GoalsEngine>, Arc<nemesis_bus::MessageBus>) {
    let bus = Arc::new(nemesis_bus::MessageBus::with_capacity(16));
    let engine = Arc::new(GoalsEngine {
        bus: Arc::clone(&bus),
        main_loop_ref: Arc::new(parking_lot::RwLock::new(None)),
        estop: Arc::new(nemesis_agent::estop::EstopState::new()),
        workspace: ws.to_path_buf(),
        conv_router: Arc::new(nemesis_web::ConvRouter::new()),
        eval_lock: tokio::sync::Mutex::new(()),
        cursors: tokio::sync::Mutex::new(HashMap::new()),
        material: Some(Arc::new(
            nemesis_agent::goal_material::GoalMaterialRegistry::new(),
        )),
        idle_signatures: std::sync::Mutex::new(HashMap::new()),
    });
    (engine, bus)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 无结论路径证据保留（P2 读窥语义，接管 BUG-20261118-154 的结构洞防
/// 线职责——无界增长防线已下沉注册表预算帽）：无 goal 绑定会话（生产
/// 常态）的评估周期入口只 snapshot **不清**——下一 turn 的 goal 申报
/// （`goal done`）评审仍拿得到全量证据。突变验证：入口改回消费式
/// （take/清空）本测必红——snapshot 变空。
#[tokio::test]
async fn no_goal_session_preserves_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _bus) = test_engine(dir.path());
    let sk = "agent:main:session:s1";
    let reg = engine.material.as_ref().unwrap();
    reg.record(sk, "c1", "exec", "ls", true, "ok");
    // 空注册表 → 无 Active goal 早退；读窥不得清除证据。
    engine.evaluate(sk, None).await;
    assert_eq!(
        reg.snapshot(sk).len(),
        1,
        "无 goal 会话的评估入口只读窥——证据保留给后续申报评审（清除权在结论路径）"
    );
}

/// goal.md 缺失早退路径同样保留（P2 读窥语义）：md 被人手删是瞬态，
/// 同 turn 补评帧/下轮申报仍需全量证据；跨 turn 滞留由注册表预算帽兜底。
#[tokio::test]
async fn goal_md_missing_preserves_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:s2";
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(nemesis_goals::GoalEntry::new(
            "G1".to_string(),
            sk.to_string(),
            nemesis_goals::GoalCreatedBy::Agent,
            None,
            None,
            now_ms(),
        ));
        Ok(())
    })
    .unwrap();
    let (engine, _bus) = test_engine(ws);
    let reg = engine.material.as_ref().unwrap();
    reg.record(sk, "c1", "write_file", "x", true, "ok");
    // goal.md 文件不存在 → md 缺失早退；读窥不清（无结论路径）。
    engine.evaluate(sk, None).await;
    assert_eq!(
        reg.snapshot(sk).len(),
        1,
        "goal.md 缺失早退不得清除证据（无结论路径保留）"
    );
}

/// 评估 LLM 窗口内人已 disable：done 写入必须被状态机闸跳过——
/// paused→done 是转移表禁止的非法态，引擎不得覆盖人操作。
#[test]
fn done_write_skipped_when_goal_no_longer_active() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:s3";
    let entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    // 注册表预置 Paused（模拟评估窗口内人 disable）；评估快照仍是 Active。
    let mut paused = entry.clone();
    paused.status = nemesis_goals::GoalStatus::Paused;
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(paused);
        Ok(())
    })
    .unwrap();
    let (engine, _bus) = test_engine(ws);
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Accept,
        None,
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"ACCEPT\"}",
        None,
    );
    assert!(
        settled,
        "状态机让位（评估窗口内人 pause）是结论落定——台账已记 accept，外层清证据+推 cursor 正确"
    );
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(
        entries[0].status,
        nemesis_goals::GoalStatus::Paused,
        "评估窗口内人 pause 的 goal 不得被引擎写成 done（转移表 Paused→Done 禁止）"
    );
}

/// Reject 臂同闸：paused goal 不占轮数预算。
#[test]
fn continue_round_bump_skipped_when_goal_no_longer_active() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:s4";
    let entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    let mut paused = entry.clone();
    paused.status = nemesis_goals::GoalStatus::Paused;
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(paused);
        Ok(())
    })
    .unwrap();
    let (engine, _bus) = test_engine(ws);
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Reject,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"REJECT\"}",
        None,
    );
    assert!(settled, "状态机让位（Reject 臂）也是结论落定");
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, nemesis_goals::GoalStatus::Paused);
    assert_eq!(
        entries[0].rounds_used, 0,
        "评估窗口内人 pause 的 goal 不得被引擎无声 rounds+1（偷扣预算）"
    );
}

/// block_goal 状态机闸：paused goal 不被引擎覆盖成 blocked。
#[test]
fn block_goal_skipped_when_goal_no_longer_active() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:s5";
    let mut paused = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    paused.status = nemesis_goals::GoalStatus::Paused;
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(paused);
        Ok(())
    })
    .unwrap();
    let (engine, _bus) = test_engine(ws);
    engine.block_goal("G1", "round-limit", "预算耗尽");
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(
        entries[0].status,
        nemesis_goals::GoalStatus::Paused,
        "评估窗口内人 pause 的 goal 不得被引擎写成 blocked"
    );
    assert_eq!(entries[0].blocked_code, None);
}

/// 正向对照：Active goal 的 done 判定照常落地（闸不误伤正常路径）。
#[test]
fn done_write_applies_when_still_active() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:s6";
    let entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Agent,
        None,
        None,
        now_ms(),
    );
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, _bus) = test_engine(ws);
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Accept,
        None,
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"ACCEPT\"}",
        None,
    );
    assert!(settled, "Active goal 的 accept 是结论落定");
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(
        entries[0].status,
        nemesis_goals::GoalStatus::Done,
        "Active goal 的 done 判定必须照常落地"
    );
}

// ============================================================
// BUG-20261201-148 回归锁：estop 窗口内 ACCEPT 不落不可逆终态
// ============================================================

/// done 是终态（转移表无出边，重启=新建）——estop 评估窗口内一次 ACCEPT
/// 判定落账 = 永久关闭 goal，违背模块头「estop 冻结期 goal 状态不动」；
/// 历史形态（apply_verdict 时代）Continue 臂有同款 estop 闸而 Done 臂漏检
/// （两臂不对称）。修复 =
/// record_eval（审计留痕照常）之后、update_registry（不可逆落账）之前
/// 拦截。突变验证：删掉 Accept 臂 estop 检查本测必红（status Active≠Done）。
#[test]
fn done_transition_skipped_when_estop_engaged() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:s9";
    let entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, _bus) = test_engine(ws);
    engine.estop.trigger();
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Accept,
        None,
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"ACCEPT\"}",
        None,
    );
    assert!(
        !settled,
        "estop 丢弃臂 = 结论未落定——外层不清证据、不推 cursor（release 后同 turn 残帧/下 turn 重评拿全量证据再评同一申报）"
    );
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(
        entries[0].status,
        nemesis_goals::GoalStatus::Active,
        "estop 窗口内 ACCEPT 判定不得落终态——done 不可逆，release 后 agent 重新 `goal done` 申报、评估闸重评可再次 accept",
    );
    assert_eq!(entries[0].rounds_used, 0);
}

// ============================================================
// BUG-20261126-089 回归锁：estop 窗口内 REJECT 不扣轮数预算
// ============================================================

/// 评估 LLM 链路（chore_completion_ex）无 estop 闸：评估窗口（秒~分钟
/// 级，含 3 次重试）内用户触发急停，apply_proposal_verdict 仍会执行到
/// Reject 臂。旧行为 = 先 bump（rounds_used+1 落注册表）再查 estop 丢弃
/// 注入——enable 只解 blocked 不重置 rounds_used，丢弃轮的预算永久虚耗；
/// 且与模块头「estop 冻结期 goal 状态不动」声明冲突。修复 = estop
/// 检查前移到 bump 之前（不 bump 不注入；评估留痕照常，pending 申报
/// 保留待 release 后重评）。突变验证：
/// 把 estop 检查移回 bump 之后本测必红（rounds_used 1≠0）。
#[test]
fn continue_round_not_bumped_when_estop_engaged() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:s7";
    let entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, _bus) = test_engine(ws);
    engine.estop.trigger();
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Reject,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"REJECT\"}",
        None,
    );
    assert!(
        !settled,
        "estop 丢弃臂 = 结论未落定——外层不清证据、不推 cursor（release 后同提案重评，评估 token 不白费）"
    );
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(
        entries[0].status,
        nemesis_goals::GoalStatus::Active,
        "estop 窗口内 goal 状态必须保持不动（模块头声明的冻结语义）"
    );
    assert_eq!(
        entries[0].rounds_used, 0,
        "estop 窗口内的 REJECT 不得扣轮数预算——enable 不重置 rounds_used，先扣后弃 = 预算永久虚耗"
    );
}

/// 正向对照：estop 未触发时 Active goal 的轮数 bump 照常落地（estop
/// 闸不误伤正常路径）。BUG-20261212-046 后占用闸先于 bump——测试须
/// 物化会话（append_chat_log 真落盘，测毕 delete_chat_log 清理；
/// loop_continuation 测试同款先例）。
#[test]
fn continue_round_bump_applies_when_estop_released() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-bump-pos";
    nemesis_agent::chat_log::delete_chat_log(sk); // 幂等预清（防陈旧形态干扰）
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn");
    let entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, bus) = test_engine(ws);
    // BUG-20261214-021 新契约：注入接受是 bump 前提——正向形态须有入站
    // 订阅者（生产 = AgentLoop 订阅在先）。
    let mut rx = bus.subscribe_inbound();
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Reject,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"REJECT\"}",
        None,
    );
    assert!(settled, "注入成功 bump 是结论落定");
    assert!(
        rx.try_recv().is_ok(),
        "bump 成功 = 注入已投递，订阅者必须真实收到 goal 轮消息"
    );
    nemesis_agent::chat_log::delete_chat_log(sk);
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, nemesis_goals::GoalStatus::Active);
    assert_eq!(
        entries[0].rounds_used, 1,
        "estop 未触发时 REJECT 反馈轮的轮数 bump 必须照常落地"
    );
}

/// BUG-20261212-046 回归锁：目标会话不在盘上（已删/软删恢复窗口）时
/// REJECT **不得扣轮数预算**——占用闸先于预算落账。先扣后弃（bump
/// 后注入无处可去）= estop 臂明文反对的预算虚耗同族；goal 与会话
/// 一对一绑定，会话没了 goal 已是孤儿，烧轮数只留噪音。
#[test]
fn continue_no_budget_burn_when_session_missing() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-missing-sess";
    nemesis_agent::chat_log::delete_chat_log(sk); // 确保不存在
    let entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, _bus) = test_engine(ws);
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Reject,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"REJECT\"}",
        None,
    );
    assert!(settled, "占用闸跳过（会话缺失）是结论落定——台账已记 reject");
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(
        entries[0].rounds_used, 0,
        "会话缺失的 REJECT 不得扣轮数预算（占用闸先于落账）"
    );
    assert_eq!(entries[0].status, nemesis_goals::GoalStatus::Active);
}

// ============================================================
/// BUG-20261214-021 回归锁：注入被总线拒绝（零订阅者）→ 不扣轮数预算 +
/// blocked(inject-failure) 诚实停车。旧形态 bump 先落账、注入 fire-and-
/// forget：agent 重启窗口内 publish 被静默丢弃 = 轮数已扣、回合永不开始
/// （无人值守自主链静默断链——BUG-20261207-013 同主题换形态）。现注入
/// 并入预算落账临界区：拒绝 = 整表放弃不落盘 + blocked 诚实停车（与
/// eval-failure 同族——零订阅者在无人值守下是持续性异常态，静默 skip =
/// 断链换形态）。突变验证：注入臂改回「先 bump 后 fire-and-forget」本测
/// 必红（rounds_used 1≠0、status Active≠Blocked）。
#[test]
fn continue_inject_rejected_blocks_without_budget_burn() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-inject-reject";
    nemesis_agent::chat_log::delete_chat_log(sk); // 幂等预清
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn"); // 占用闸需在场
    let entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    // test_engine 的 bus 无入站订阅者 = 拒绝形态。
    let (engine, _bus) = test_engine(ws);
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Reject,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"REJECT\"}",
        None,
    );
    assert!(
        settled,
        "inject-failure 停车是结论落定（台账已记 reject + blocked 落盘）"
    );
    nemesis_agent::chat_log::delete_chat_log(sk);
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(
        entries[0].rounds_used, 0,
        "注入被拒不得扣轮数预算（整表放弃不落盘）"
    );
    assert_eq!(
        entries[0].status,
        nemesis_goals::GoalStatus::Blocked,
        "注入被拒必须诚实停车（无人值守下静默 skip = 断链换形态）"
    );
    assert_eq!(
        entries[0].blocked_code.as_deref(),
        Some("inject-failure"),
        "blocked code 必须标记 inject-failure（人可读归因）"
    );
}

// BUG-20261207-013 回归锁：评估不得阻塞 watcher 帧消费
// ============================================================

/// 出站触发帧必须 spawn 独立评估任务，watcher recv 循环保持畅通——
/// 内联 await 形态下 watcher 会被评估（分钟级 LLM）停在 recv 臂里：
/// 后续触发帧堆积进广播缓冲，溢出即 Lagged 永久丢失（触发帧丢失 = goal
/// 会话该 turn 的评估不再发生 → 反馈轮注入不发 → 自主链静默断链；本
/// watcher 无 SSE 同款 resync 兜底，丢帧不可恢复）。可观测面 = bus 出站
/// 丢失账本：持 eval_lock 模拟慢评估、超容量灌帧——spawn 语义下 watcher
/// 微秒级返回继续消费，账本恒 0；突变验证：把出站臂改回内联
/// `engine.evaluate(&key).await` 本测必红——watcher 卡在 held 锁上不再
/// recv，容量溢出即 Lagged 入账（0≠n 红）。P2 起证据走 hook→注册表
/// （不经 watcher），本回归只剩出站帧单源，lagged 账本即消费活性唯一
/// 直接观测。
#[tokio::test]
async fn eval_scheduling_keeps_watcher_consuming_frames() {
    use nemesis_types::channel::OutboundMessage;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:block-test";
    let bus = Arc::new(nemesis_bus::MessageBus::with_capacity(64));
    let (_watcher, engine) = super::spawn_goals_engine_with_engine(
        Arc::clone(&bus),
        Arc::new(parking_lot::RwLock::new(None)),
        Arc::new(nemesis_agent::estop::EstopState::new()),
        ws.to_path_buf(),
        Some(Arc::new(
            nemesis_agent::goal_material::GoalMaterialRegistry::new(),
        )),
        Arc::new(nemesis_web::ConvRouter::new()),
    );
    // 让 watcher 先行到订阅点（spawn 不即时运行；先发布会在订阅前蒸发）。
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    // 钉死评估：外部持有 eval_lock，watcher spawn 的评估任务全部排队在
    // 锁上（生产里分钟级评估 LLM 调用的确定性替身）。
    let lock_guard = engine.eval_lock.lock().await;
    // 75 条合格出站触发帧（带 session_key、无 receipt/occupies，超容量
    // 64）逐条 publish，每条后 yield——current-thread 测试运行时下同步
    // publish 会饿死调度，watcher 必须有机会消费（生产 multi-thread 同
    // 构成立）。若 watcher 被内联评估阻塞（旧形态突变），评估任务停在
    // held 锁上、recv 臂永不再轮询 → 堆积溢出 → Lagged 入账（0≠n 红）；
    // spawn 语义下 watcher 每帧微秒级返回继续 recv，账本恒 0。
    for i in 0..75 {
        let mut m = OutboundMessage::new("web", "chat-b", &format!("r{i}"));
        m.meta.session_key = Some(sk.to_string());
        bus.publish_outbound(m);
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(
        bus.lagged_outbound(),
        0,
        "评估排队在锁上时 watcher 必须继续消费出站帧——内联 await 即溢出 Lagged"
    );
    // 放锁：排队的评估任务依次运行（各自早退收尾，无 goal 绑定）。
    drop(lock_guard);
    _watcher.abort();
}

// ============================================================
// BUG-20261217-002 回归锁：subagent/cluster_rpc 会话键不登记工具记录
// ============================================================

// （BUG-20261217-002 两则引擎过滤接线测试已随 P2 证据面下沉退役：捕获
// 端过滤单一真相源 = GoalMaterialRegistry::record 开头的
// should_record_tool_event 调用（gate 纯函数），由 nemesis-agent
// goal_material::tests::record_filters_excluded_session_keys 钉住——
// 引擎侧不再持有登记函数，无接线可漏。）

// ============================================================
// BUG-20261217-003 回归锁：无结论评估不推 cursor
// ============================================================

/// 停机窗口（loop None）路径：评估诚实跳过 = 本 turn 未评，cursor 不得
/// 推进、台账不得留痕——旧形态 cursor 在 LLM 调用前写入，停机窗口后
/// 同 turn 的后续可评估帧被双评防线吞掉（材料静默丢失）。提案式形态下
/// 该路径=提案评估路径（无申报的 goal 走默认续轮、不依赖 loop），故本测
/// 给 goal 预置 pending_done 申报进入提案路径。覆盖「无结论不推 cursor」
/// 的可单测半边（传输失败臂同构：return 在 advance_cursor 之前，结构
/// 对称由 bench goal_gate 流覆盖）。突变验证：
/// 把 cursor 写入挪回 LLM 调用前（或 loop None 臂加 advance）本测必红
/// ——cursors 非空。
#[tokio::test]
async fn unresolved_eval_leaves_cursor_and_ledger_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-cursor-hold";
    nemesis_agent::chat_log::delete_chat_log(sk); // 幂等预清
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn");
    let mut entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    entry.pending_done = Some(nemesis_goals::PendingDone {
        reason: "测试全绿".to_string(),
        at_ms: now_ms(),
        round: 0,
    });
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry);
        Ok(())
    })
    .unwrap();
    nemesis_goals::write_goal_md(ws, "G1", "目标内容\n验收：测试全绿").unwrap();
    let (engine, _bus) = test_engine(ws);
    // test_engine 的 main_loop_ref = None → loop None 臂 return（停机窗口）。
    engine.evaluate(sk, None).await;
    nemesis_agent::chat_log::delete_chat_log(sk);
    assert!(
        engine.cursors.lock().await.is_empty(),
        "无结论评估（停机窗口）不得推 cursor——推了就吞掉同 turn 后续可评估帧"
    );
    assert!(
        !nemesis_goals::goals_dir(ws).join("G1.evals.jsonl").exists(),
        "无结论评估不得留评估台账（无评估发生，留 error 行=假审计）"
    );
}

// ============================================================
// BUG-20261217-004 回归锁：非 web 通道注入透传
// ============================================================

/// goal 绑定会话活在 IM（telegram）时，REJECT 反馈轮注入必须按触发
/// 终局帧的 channel/chat_id 原样透传——旧形态硬编码 "web" + conv_router
/// 解析出 `web:<...>` chat_id，WebChannel 拒投（软失败只落历史），用户在
/// IM 侧永远看不到下一轮推进。突变验证：origin 臂摘掉（恒走 web 解析）
/// 本测必红——收到帧 channel web≠telegram。
#[test]
fn non_web_origin_injection_passthrough() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-im-pass";
    nemesis_agent::chat_log::delete_chat_log(sk); // 幂等预清
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn");
    let entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, bus) = test_engine(ws);
    let mut rx = bus.subscribe_inbound();
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Reject,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"REJECT\"}",
        Some(super::EvalOrigin {
            channel: "telegram".to_string(),
            chat_id: "12345".to_string(),
        }),
    );
    assert!(settled, "透传注入成功是结论落定");
    nemesis_agent::chat_log::delete_chat_log(sk);
    let frame = rx.try_recv().expect("透传注入必须投递（有订阅者在场）");
    assert_eq!(
        frame.channel, "telegram",
        "非 web 通道注入必须原样透传触发帧 channel"
    );
    assert_eq!(
        frame.chat_id, "12345",
        "非 web 通道注入必须原样透传触发帧 chat_id（IM 会话原生去向）"
    );
}

/// web 通道（及 None origin=测试直呼）回落 conv_router 解析——
/// BUG-20261117-goals-echo 回归锚语义不变：web 帧的 chat_id 走活页绑定
/// 优先，无绑定回落 `web:<会话id>`。
#[test]
fn web_origin_falls_back_to_conv_router_resolution() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-web-fb";
    nemesis_agent::chat_log::delete_chat_log(sk);
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn");
    let entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, bus) = test_engine(ws);
    let mut rx = bus.subscribe_inbound();
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Reject,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"REJECT\"}",
        None,
    );
    assert!(settled, "web 回落注入成功是结论落定");
    nemesis_agent::chat_log::delete_chat_log(sk);
    let frame = rx.try_recv().expect("web 注入必须投递");
    assert_eq!(frame.channel, "web");
    assert_eq!(
        frame.chat_id, "web:goals-web-fb",
        "web/None origin 回落通道原生形态 web:<会话id>（echo 回归锚）"
    );
}

// ============================================================
// 提案式评估闸（2027-01-01 改造）回归锁
// 申报核证分叉：pending_done 在 = 提案评审（ACCEPT/REJECT）；
// 缺席 = 默认续轮（零 LLM + 空转闸）。九条既有防线沿用，
// 本节钉新增语义面。
// ============================================================

fn pending_entry(sk: &str) -> nemesis_goals::GoalEntry {
    let mut e = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    e.pending_done = Some(nemesis_goals::PendingDone {
        reason: "验收全部达标，目标完成".to_string(),
        at_ms: now_ms(),
        round: e.rounds_used,
    });
    e
}

/// ACCEPT 消费申报：pending 清空 + 落 done 终态 + idle 计数归零；
/// 台账 verdict 沿旧名 done（Dashboard 投影兼容，值域见计划 §2.6）。
#[test]
fn accept_consumes_pending_and_closes_goal() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-accept";
    let mut entry = pending_entry(sk);
    entry.idle_rounds = 5; // 申报路径带过来的空转计数，accept 必须一并清
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, _bus) = test_engine(ws);
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Accept,
        None,
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"ACCEPT\"}",
        None,
    );
    assert!(settled, "accept 消费申报落 done 是结论落定");
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, nemesis_goals::GoalStatus::Done);
    assert!(
        entries[0].pending_done.is_none(),
        "accept 必须消费申报（不清 = enable 后同提案重评出僵尸申报）"
    );
    assert_eq!(
        entries[0].idle_rounds, 0,
        "accept 落 done 时空转计数一并归零"
    );
    let tail = nemesis_goals::read_evals_tail(ws, "G1", 5);
    assert_eq!(tail.last().unwrap().verdict, "done", "台账沿旧名 done");
}

/// 墙上 REJECT：预算耗尽的最后一轮申报被驳 → 就地 blocked(round-limit)，
/// 不注入反馈轮（墙上无预算可扣反馈轮）；pending 保留（人调大预算
/// enable 后同提案重评）。快照判定：提案路径全程不 bump，墙上判定即准。
#[test]
fn wall_reject_blocks_without_injection() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-wall-reject";
    let mut entry = pending_entry(sk);
    entry.max_rounds = 3;
    entry.rounds_used = 3;
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, _bus) = test_engine(ws);
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Reject,
        Some("还差回归测试".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"REJECT\",\"reason\":\"还差回归测试\"}",
        None,
    );
    assert!(settled, "墙上 reject + blocked 落盘是结论落定");
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, nemesis_goals::GoalStatus::Blocked);
    assert_eq!(entries[0].blocked_code.as_deref(), Some("round-limit"));
    assert_eq!(
        entries[0].rounds_used, 3,
        "提案评审路径不 bump（预算豁免），墙上判定按快照即准"
    );
    assert!(
        entries[0].pending_done.is_some(),
        "墙上 reject 保留申报——enable（调预算后）同提案重评"
    );
    // 台账：reject 判定照记（评估发生了，与 estop 丢弃臂不同）
    let tail = nemesis_goals::read_evals_tail(ws, "G1", 5);
    assert_eq!(tail.last().unwrap().verdict, "reject");
}

/// REJECT 反馈轮：注入 `<goal_round>` 开新一轮（含评估闸理由），申报
/// 保留（agent 可修缺口后重新 `goal done`——REJECT 不是对申报的销毁，
/// 是「证据不足，继续」）；轮数 bump 落注册表。
#[test]
fn reject_feedback_round_preserves_pending_and_injects_reason() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-reject-fb";
    nemesis_agent::chat_log::delete_chat_log(sk); // 幂等预清
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn");
    let entry = pending_entry(sk);
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, bus) = test_engine(ws);
    let mut rx = bus.subscribe_inbound();
    let settled = engine.apply_proposal_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Reject,
        Some("缺回归证据：未见测试运行记录".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"REJECT\",\"reason\":\"缺回归证据\"}",
        None,
    );
    assert!(settled, "反馈轮注入成功是结论落定");
    nemesis_agent::chat_log::delete_chat_log(sk);
    let frame = rx
        .try_recv()
        .expect("REJECT 反馈轮必须注入（有订阅者在场）");
    assert!(
        frame.content.contains("缺回归证据：未见测试运行记录"),
        "反馈轮必须携带评估闸理由"
    );
    assert!(frame.content.contains("驳回"), "反馈轮必须标注申报被驳回");
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, nemesis_goals::GoalStatus::Active);
    assert_eq!(entries[0].rounds_used, 1, "反馈轮占一轮预算");
    assert!(
        entries[0].pending_done.is_some(),
        "REJECT 保留申报——修缺口后重新申报即可（申报不是一次性消耗品）"
    );
}

/// 空转停车：连续 IDLE_ROUNDS_LIMIT 轮空转（零工具调用 + 无真人消息）
/// → Paused + pause_reason="idle"（复用既有 (Active, Paused) 边）+
/// 台账 idle-pause；不注入不推 cursor（停车是终局，无轮可开）。
#[tokio::test]
async fn idle_pause_after_three_idle_rounds() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-idle-pause";
    nemesis_agent::chat_log::delete_chat_log(sk); // 幂等预清
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn");
    let mut entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    entry.idle_rounds = 2; // 前两轮已空转
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, _bus) = test_engine(ws);
    // 停车落定 = 结论（P2）：证据整段清除——先在注册表铺一条证据。
    let reg = engine.material.as_ref().unwrap();
    reg.record(sk, "c9", "exec", "ls", true, "ok");
    // 零工具调用 + 无真人新增行 → 第 3 次空转达限
    engine
        .default_continuation(&entry, &[], &[], 1, Some(1), None)
        .await;
    nemesis_agent::chat_log::delete_chat_log(sk);
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, nemesis_goals::GoalStatus::Paused);
    assert_eq!(
        entries[0].pause_reason.as_deref(),
        Some("idle"),
        "空转停车必须带 pause_reason=idle（人 disable 停车不写该键，投影面区分）"
    );
    assert_eq!(entries[0].idle_rounds, 3);
    let tail = nemesis_goals::read_evals_tail(ws, "G1", 5);
    assert_eq!(tail.last().unwrap().verdict, "idle-pause");
    assert!(
        engine.cursors.lock().await.is_empty(),
        "空转停车不推 cursor（停车是终局，无评估发生也无轮注入）"
    );
    assert!(
        reg.snapshot(sk).is_empty(),
        "空转停车（结论路径）必须整段清除注册表证据"
    );
}

/// 产出轮：有工具调用且上轮签名缺失（首轮）= 产出 → idle 归零 + bump +
/// 注入 + idle_rounds 落盘 0（计数持久化，重启后从盘上续算）。
#[tokio::test]
async fn productive_round_bumps_and_persists_idle_zero() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-productive";
    nemesis_agent::chat_log::delete_chat_log(sk);
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn");
    let mut entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    entry.idle_rounds = 2; // 即使带旧计数，产出轮归零
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, bus) = test_engine(ws);
    let mut rx = bus.subscribe_inbound();
    // 忠实生产流（evaluate 传注册表快照）：证据入注册表 → snapshot 作
    // tool_records 参数；bump 成功 = 注入落定 = 结论 → 注册表整段清除。
    let reg = engine.material.as_ref().unwrap();
    reg.record(sk, "c1", "exec", "cargo test", true, "ok");
    let records = reg.snapshot(sk);
    engine
        .default_continuation(&entry, &records, &[], 1, None, None)
        .await;
    nemesis_agent::chat_log::delete_chat_log(sk);
    assert!(rx.try_recv().is_ok(), "产出轮续轮必须注入 goal 轮消息");
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, nemesis_goals::GoalStatus::Active);
    assert_eq!(entries[0].rounds_used, 1);
    assert_eq!(entries[0].idle_rounds, 0, "产出轮归零并落盘");
    assert_eq!(entries[0].pause_reason, None);
    assert!(
        reg.snapshot(sk).is_empty(),
        "注入落定（结论路径）必须整段清除注册表证据——下一 turn 从零累积"
    );
}

/// 空转计数跨轮累积（条件 B）：相同 (tool,args) 有序序列连续两轮 →
/// 第二轮 idle 1（签名 map 内存态跨调用推进）；成功与否不计入签名。
#[tokio::test]
async fn identical_signature_round_increments_idle() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-idle-sig";
    nemesis_agent::chat_log::delete_chat_log(sk);
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn");
    let entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, bus) = test_engine(ws);
    let _rx = bus.subscribe_inbound(); // 注入可达（bump 需要）
    let calls = [nemesis_goals::ToolResultRecord {
        call_id: "c1".to_string(),
        tool: "read_file".to_string(),
        args: "a.txt".to_string(),
        ok: true,
        result: "x".to_string(),
    }];
    // 轮 1：签名缺失 = 产出轮
    engine
        .default_continuation(&entry, &calls, &[], 1, None, None)
        .await;
    // 轮 2：相同签名（条件 B 命中）→ idle 1
    let entries = nemesis_goals::load_registry(ws).unwrap();
    engine
        .default_continuation(&entries[0], &calls, &[], 2, Some(2), None)
        .await;
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, nemesis_goals::GoalStatus::Active);
    assert_eq!(entries[0].rounds_used, 2);
    assert_eq!(
        entries[0].idle_rounds, 1,
        "相同签名第二轮计空转 1（签名跨轮内存态推进）"
    );
}

/// BUG-20270102-013 回归锁：estop 丢弃轮不得推进空转签名——判定期先插
/// 会让同 turn 重评拿「本轮自己的签名」当 prev 自比较恒等，产出轮（签名
/// 与上轮不同）被误计空转 +1（方向 = 误停，违背空转计数 fail-open 原则）。
/// 突变验证：签名推进移回判定期（丢弃臂也插）本测必红（idle_rounds=1）。
#[tokio::test]
async fn estop_dropped_round_does_not_advance_idle_signature() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-idle-estop";
    nemesis_agent::chat_log::delete_chat_log(sk);
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn");
    let entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, bus) = test_engine(ws);
    let _rx = bus.subscribe_inbound();
    let calls_r1 = [nemesis_goals::ToolResultRecord {
        call_id: "c1".to_string(),
        tool: "read_file".to_string(),
        args: "a.txt".to_string(),
        ok: true,
        result: "x".to_string(),
    }];
    let calls_r2 = [nemesis_goals::ToolResultRecord {
        call_id: "c2".to_string(),
        tool: "exec".to_string(),
        args: "cargo test".to_string(),
        ok: true,
        result: "ok".to_string(),
    }];
    // 轮 T-1：产出轮（签名缺失），注入落定 → 签名推进为 r1
    engine
        .default_continuation(&entry, &calls_r1, &[], 1, None, None)
        .await;
    // 轮 T：产出轮（r2 ≠ r1），评估窗口内急停 → 丢弃（不 bump 不推
    // cursor；签名也不得推进——本测锚点）
    engine.estop.trigger();
    engine
        .default_continuation(&entry, &calls_r2, &[], 2, Some(2), None)
        .await;
    // release 后同 turn 重评（残帧/重评帧）：r2 仍须与 r1 比较 → 产出轮
    engine.estop.release();
    let entries = nemesis_goals::load_registry(ws).unwrap();
    engine
        .default_continuation(&entries[0], &calls_r2, &[], 2, Some(2), None)
        .await;
    nemesis_agent::chat_log::delete_chat_log(sk);
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].rounds_used, 2, "重评 = 丢弃轮补 bump");
    assert_eq!(
        entries[0].idle_rounds, 0,
        "estop 丢弃轮不得推进签名——重评的 r2 与上轮 r1 比较 = 产出轮归零；自比较误判会落 1"
    );
}

/// 真人消息归零：带真人 user 新增行的轮不构成空转（人 steering 的轮
/// 即使工具序列与上轮相同也归零计数）。
#[tokio::test]
async fn human_message_resets_idle_counter() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-idle-human";
    nemesis_agent::chat_log::delete_chat_log(sk);
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn");
    let mut entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        None,
        None,
        now_ms(),
    );
    entry.idle_rounds = 2; // 若本轮再空转即达限——真人消息在场必须救回
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, bus) = test_engine(ws);
    let _rx = bus.subscribe_inbound();
    let rows = [serde_json::json!({"role": "user", "content": "改成蓝色再跑一次"})];
    // 零工具调用本应空转，但真人消息在场 → 归零
    engine
        .default_continuation(&entry, &[], &rows, 1, None, None)
        .await;
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, nemesis_goals::GoalStatus::Active);
    assert_eq!(
        entries[0].idle_rounds, 0,
        "真人消息在场必须把空转计数归零（steering 轮不算空转）"
    );
    assert_eq!(entries[0].pause_reason, None);
}

/// 默认续轮路径 budget-first：预算耗尽（无申报）→ blocked(round-limit)
/// 不注入不进空转判定；不推 cursor（预算停车后 enable 重开，cursor
/// 语义 = 「该 turn 已评」未达成）。
#[tokio::test]
async fn default_continuation_budget_wall_blocks() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-default-wall";
    nemesis_agent::chat_log::delete_chat_log(sk);
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn");
    let mut entry = nemesis_goals::GoalEntry::new(
        "G1".to_string(),
        sk.to_string(),
        nemesis_goals::GoalCreatedBy::Human,
        Some(3),
        None,
        now_ms(),
    );
    entry.rounds_used = 3;
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry.clone());
        Ok(())
    })
    .unwrap();
    let (engine, _bus) = test_engine(ws);
    // budget 墙 = 结论路径（P2）：证据整段清除——先在注册表铺一条。
    let reg = engine.material.as_ref().unwrap();
    reg.record(sk, "c1", "exec", "ls", true, "ok");
    engine
        .default_continuation(&entry, &[], &[], 3, Some(3), None)
        .await;
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, nemesis_goals::GoalStatus::Blocked);
    assert_eq!(entries[0].blocked_code.as_deref(), Some("round-limit"));
    assert!(
        engine.cursors.lock().await.is_empty(),
        "预算停车不推 cursor（同族语义：停车=结论，但默认路径 wall 臂在 estop/占用闸之前的立即返回）"
    );
    assert!(
        reg.snapshot(sk).is_empty(),
        "预算停车（结论路径）必须整段清除注册表证据"
    );
}

/// 提案路径停机窗口（loop None）：评估诚实跳过且证据**保留**（P2 读窥
/// 语义，替代 P1 take/restore 回插——读窥本就不取走，回插竞态面整体消
/// 失）：同 turn 补评帧/下帧重评拿全量证据；不记台账不推 cursor。
/// 突变验证：loop None 臂加 clear 本测必红——snapshot 变空。
#[tokio::test]
async fn proposal_no_loop_preserves_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-restore";
    nemesis_agent::chat_log::delete_chat_log(sk);
    nemesis_agent::chat_log::append_chat_log(sk, "user", "turn");
    let entry = pending_entry(sk);
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(entry);
        Ok(())
    })
    .unwrap();
    nemesis_goals::write_goal_md(ws, "G1", "目标内容\n验收：测试全绿").unwrap();
    let (engine, _bus) = test_engine(ws);
    let reg = engine.material.as_ref().unwrap();
    reg.record(sk, "c1", "exec", "cargo test", true, "test result: ok");
    reg.record(sk, "c2", "read_file", "a.txt", true, "x");
    // test_engine main_loop_ref = None → 提案路径 loop None 臂（停机窗口）
    engine.evaluate(sk, None).await;
    nemesis_agent::chat_log::delete_chat_log(sk);
    let kept = reg.snapshot(sk);
    assert_eq!(
        kept.iter().map(|r| r.call_id.as_str()).collect::<Vec<_>>(),
        vec!["c1", "c2"],
        "停机窗口（无结论）证据保留且保时序——同 turn 补评帧拿全量材料"
    );
    assert!(
        !nemesis_goals::goals_dir(ws).join("G1.evals.jsonl").exists(),
        "停机窗口无评估发生，不得留台账"
    );
    assert!(
        engine.cursors.lock().await.is_empty(),
        "停机窗口不推 cursor"
    );
}

/// 空转判定纯函数矩阵（calls_signature / has_real_human_message）：
/// 零调用 = None；签名只看 (tool,args) 序列（成功与否不计）；
/// P2 全量中截 args——同头换尾的长参数判异（旧 preview 只保头部曾把
/// 「同一调用换尾巴参数」判成同签名 = 假空转面）；
/// 真人判定排除 goal_round 注入行、收编 steer 行、只看新增窗口尾段。
#[test]
fn calls_signature_and_human_detection_rules() {
    use super::{calls_signature, has_real_human_message};
    // 零调用 = None（条件 A）
    assert_eq!(calls_signature(&[]), None);
    let a = nemesis_goals::ToolResultRecord {
        call_id: "c1".to_string(),
        tool: "exec".to_string(),
        args: "ls".to_string(),
        ok: true,
        result: "ok".to_string(),
    };
    let a_failed = nemesis_goals::ToolResultRecord {
        ok: false,
        result: "boom".to_string(),
        ..a.clone()
    };
    assert_eq!(
        calls_signature(std::slice::from_ref(&a)),
        calls_signature(&[a_failed]),
        "成功与否不计入签名（同样的调用失败重试同样是空转信号）"
    );
    let b = nemesis_goals::ToolResultRecord {
        args: "ls -l".to_string(),
        ..a.clone()
    };
    assert_ne!(
        calls_signature(std::slice::from_ref(&a)),
        calls_signature(std::slice::from_ref(&b)),
        "args 不同 = 不同签名"
    );
    let c = nemesis_goals::ToolResultRecord {
        tool: "read_file".to_string(),
        ..a.clone()
    };
    assert_ne!(
        calls_signature(std::slice::from_ref(&a)),
        calls_signature(std::slice::from_ref(&c)),
        "tool 不同 = 不同签名"
    );
    // P2 根除断言（假空转面）：长参数（超过旧 preview 头部截断长度的
    // 形态）同头换尾必须判异——args 全量中截（头 2KB + 尾 2KB）保住
    // 尾部差异，签名不再漏判空转。
    let long_head = "x".repeat(300);
    let tail_a = nemesis_goals::ToolResultRecord {
        args: format!("{long_head}--target-a"),
        ..a.clone()
    };
    let tail_b = nemesis_goals::ToolResultRecord {
        args: format!("{long_head}--target-b"),
        ..a.clone()
    };
    assert_ne!(
        calls_signature(&[tail_a]),
        calls_signature(&[tail_b]),
        "同头换尾的长参数判异（全量中截 args 根除 preview 假空转面）"
    );
    // 真人判定：goal_round 注入行不算真人；真 user 行算；steer 行算；
    // assistant 行不算
    let asst = serde_json::json!({"role": "assistant", "content": "好的"});
    let goal_inject = serde_json::json!(
        {"role": "user", "content": "<goal_round id=\"G1\" round=\"2\" max=\"256\">继续推进目标。"}
    );
    let steer = serde_json::json!({"role": "user", "content": "[steer] 用方案 B"});
    let human = serde_json::json!({"role": "user", "content": "改成蓝色"});
    let rows = [asst.clone(), goal_inject.clone(), human, steer];
    assert!(
        has_real_human_message(&rows, 4, None),
        "cursor 缺席 = 整窗都算新增，真人行检出"
    );
    assert!(
        has_real_human_message(&rows, 4, Some(2)),
        "窗口尾段（新增 2 行 = human + steer）检出真人"
    );
    let rows2 = [asst.clone(), goal_inject];
    assert!(
        !has_real_human_message(&rows2, 2, None),
        "goal_round 注入行不算真人（process_admitted 落 user 行的注入产物）"
    );
    let rows3 = [serde_json::json!({"role": "assistant", "content": "x"})];
    assert!(
        !has_real_human_message(&rows3, 1, None),
        "assistant 行不算真人"
    );
}
