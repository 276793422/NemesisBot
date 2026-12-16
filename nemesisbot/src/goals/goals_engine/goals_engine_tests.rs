//! `inject_chat_id` 回归锁（BUG-20261117-goals-echo）。
//!
//! 背景：goals 引擎 CONTINUE 注入消息的 chat_id 曾直接填裸 session_key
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
// BUG-20261118-154 回归锁：工具记录消费点 + 引擎转移状态机闸
// ============================================================

use std::collections::HashMap;
use std::sync::Arc;

use super::GoalsEngine;

/// 最小测试引擎（无 LLM 依赖：evaluate 的无 goal / md 缺失路径在
/// loop_for_session 之前返回；apply_verdict / block_goal 不调 LLM）。
/// 返回 (engine, bus)——BUG-20261214-021 起注入接受度决定 bump，测试
/// 需要持 bus 引用订阅入站接收者（拒绝形态 = 不订阅）。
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
        tool_calls: std::sync::Mutex::new(HashMap::new()),
    });
    (engine, bus)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 工具记录消费点必须在评估周期入口（BUG-20261118-154 主发现）：无 goal
/// 绑定会话（生产常态）的记录曾永远不消费——登记面对全部会话累积、唯一
/// 消费点深在材料收集步，每会话 ≤30 条 KB 级预览只进不出 = 长驻进程
/// 无界增长。突变验证：把 take 移回材料收集步本测必红。
#[tokio::test]
async fn tool_records_consumed_even_without_goal() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _bus) = test_engine(dir.path());
    engine.record_tool_started("agent:main:session:s1", "c1", "exec", "ls");
    engine.record_tool_finished("agent:main:session:s1", "c1", "exec", true, "ok");
    assert_eq!(engine.tool_calls.lock().unwrap().len(), 1);
    // 空注册表 → 无 Active goal 早退；消费必须已发生。
    engine.evaluate("agent:main:session:s1", None).await;
    assert!(
        engine.tool_calls.lock().unwrap().is_empty(),
        "无 goal 会话的评估周期必须消费（清空）工具记录——只进不出即无界增长"
    );
}

/// goal.md 缺失早退路径同样消费（BUG-20261118-154 污染面半边）：记录
/// 曾跨 turn 滞留，陈旧材料混入下一轮评估。
#[tokio::test]
async fn tool_records_consumed_when_goal_md_missing() {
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
    engine.record_tool_started(sk, "c1", "write_file", "x");
    // goal.md 文件不存在 → md 缺失早退；消费必须已发生（入口 take）。
    engine.evaluate(sk, None).await;
    assert!(
        engine.tool_calls.lock().unwrap().is_empty(),
        "goal.md 缺失早退不得让工具记录跨 turn 滞留"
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
    engine.apply_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Done,
        None,
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"DONE\"}",
        None,
    );
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(
        entries[0].status,
        nemesis_goals::GoalStatus::Paused,
        "评估窗口内人 pause 的 goal 不得被引擎写成 done（转移表 Paused→Done 禁止）"
    );
}

/// Continue 臂同闸：paused goal 不占轮数预算。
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
    engine.apply_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Continue,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"CONTINUE\"}",
        None,
    );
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
    engine.apply_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Done,
        None,
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"DONE\"}",
        None,
    );
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(
        entries[0].status,
        nemesis_goals::GoalStatus::Done,
        "Active goal 的 done 判定必须照常落地"
    );
}

// ============================================================
// BUG-20261201-148 回归锁：estop 窗口内 DONE 不落不可逆终态
// ============================================================

/// done 是终态（转移表无出边，重启=新建）——estop 评估窗口内一次 DONE
/// 判定落账 = 永久关闭 goal，违背模块头「estop 冻结期 goal 状态不动」；
/// Continue 臂有同款 estop 闸而 Done 臂漏检（两臂不对称）。修复 =
/// record_eval（审计留痕照常）之后、update_registry（不可逆落账）之前
/// 拦截。突变验证：删掉 Done 臂 estop 检查本测必红（status Active≠Done）。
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
    engine.apply_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Done,
        None,
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"DONE\"}",
        None,
    );
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(
        entries[0].status,
        nemesis_goals::GoalStatus::Active,
        "estop 窗口内 DONE 判定不得落终态——done 不可逆，release 后下一 turn 评估闸重跑可再次判 done"
    );
    assert_eq!(entries[0].rounds_used, 0);
}

// ============================================================
// BUG-20261126-089 回归锁：estop 窗口内 CONTINUE 不扣轮数预算
// ============================================================

/// 评估 LLM 链路（chore_completion_ex）无 estop 闸：评估窗口（秒~分钟
/// 级，含 3 次重试）内用户触发急停，apply_verdict 仍会执行到 Continue
/// 臂。旧行为 = 先 bump（rounds_used+1 落注册表）再查 estop 丢弃注入
/// ——enable 只解 blocked 不重置 rounds_used，丢弃轮的预算永久虚耗；
/// 且与模块头「estop 冻结期 goal 状态不动」声明冲突。修复 = estop
/// 检查前移到 bump 之前（不 bump 不注入；评估留痕照常）。突变验证：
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
    engine.apply_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Continue,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"CONTINUE\"}",
        None,
    );
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(
        entries[0].status,
        nemesis_goals::GoalStatus::Active,
        "estop 窗口内 goal 状态必须保持不动（模块头声明的冻结语义）"
    );
    assert_eq!(
        entries[0].rounds_used, 0,
        "estop 窗口内的 CONTINUE 不得扣轮数预算——enable 不重置 rounds_used，先扣后弃 = 预算永久虚耗"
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
    engine.apply_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Continue,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"CONTINUE\"}",
        None,
    );
    assert!(
        rx.try_recv().is_ok(),
        "bump 成功 = 注入已投递，订阅者必须真实收到 goal 轮消息"
    );
    nemesis_agent::chat_log::delete_chat_log(sk);
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, nemesis_goals::GoalStatus::Active);
    assert_eq!(
        entries[0].rounds_used, 1,
        "estop 未触发时 CONTINUE 的轮数 bump 必须照常落地"
    );
}

/// BUG-20261212-046 回归锁：目标会话不在盘上（已删/软删恢复窗口）时
/// CONTINUE **不得扣轮数预算**——占用闸先于预算落账。先扣后弃（bump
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
    engine.apply_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Continue,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"CONTINUE\"}",
        None,
    );
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(
        entries[0].rounds_used, 0,
        "会话缺失的 CONTINUE 不得扣轮数预算（占用闸先于落账）"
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
    engine.apply_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Continue,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"CONTINUE\"}",
        None,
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

/// 出站触发帧必须 spawn 独立评估任务，select 循环保持消费两侧通道——
/// 内联 await 形态下 watcher 会被评估（分钟级 LLM）停在 select 臂里：
/// 事件帧停止处理（下一轮评估材料缺工具调用）且后续触发帧堆积，广播
/// 缓冲溢出即 Lagged 永久丢失（触发帧丢失 = goal 会话该 turn 的评估
/// 不再发生 → Continue 注入不发 → 自主链静默断链；本 watcher 无 SSE
/// 同款 resync 兜底，丢帧不可恢复）。突变验证：把出站臂改回内联
/// `engine.evaluate(&key).await` 本测必红——评估任务卡在 eval_lock 上
/// 时事件臂不再被轮询，tool_calls 停留空表（3 条 ToolStarted 永不登记）。
#[tokio::test]
async fn eval_scheduling_keeps_watcher_consuming_frames() {
    use nemesis_types::channel::OutboundMessage;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:block-test";
    let bus = Arc::new(nemesis_bus::MessageBus::with_capacity(64));
    let (event_tx, event_rx) =
        tokio::sync::broadcast::channel::<nemesis_types::agent::AgentEvent>(64);
    let (_watcher, engine) = super::spawn_goals_engine_with_engine(
        Arc::clone(&bus),
        Arc::new(parking_lot::RwLock::new(None)),
        Arc::new(nemesis_agent::estop::EstopState::new()),
        ws.to_path_buf(),
        event_rx,
        Arc::new(nemesis_web::ConvRouter::new()),
    );
    // 让 watcher 先行到订阅点（spawn 不即时运行；先发布会在订阅前蒸发）。
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    // 钉死评估：外部持有 eval_lock，watcher spawn 的评估任务全部排队在
    // 锁上（生产里分钟级评估 LLM 调用的确定性替身）。
    let lock_guard = engine.eval_lock.lock().await;
    // 5 条合格出站触发帧（带 session_key、无 receipt/occupies）。
    for i in 0..5 {
        let mut m = OutboundMessage::new("web", "chat-b", &format!("r{i}"));
        m.meta.session_key = Some(sk.to_string());
        bus.publish_outbound(m);
    }
    // 事件帧紧随其后：watcher 若被评估阻塞（旧形态），这些事件永不登记。
    for c in ["c1", "c2", "c3"] {
        event_tx
            .send(nemesis_types::agent::AgentEvent::ToolStarted {
                session_key: sk.to_string(),
                chat_id: "chat-b".to_string(),
                call_id: c.to_string(),
                tool: "exec".to_string(),
                args_preview: "ls".to_string(),
            })
            .unwrap();
    }
    // 事件臂活性：评估排队期间事件照常登记（旧形态此处 0 ≠ 3 红）。
    let mut recorded = 0;
    for _ in 0..40 {
        recorded = engine
            .tool_calls
            .lock()
            .unwrap()
            .get(sk)
            .map(|s| s.order.len())
            .unwrap_or(0);
        if recorded >= 3 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        recorded, 3,
        "评估排队在锁上时 watcher 必须继续消费事件帧——select 臂被评估阻塞即事件停滞"
    );
    // 放锁：排队的评估任务依次运行，入口 take 消费全部记录（无 goal
    // 绑定早退，BUG-20261118-154 同款入口消费语义）。
    drop(lock_guard);
    let mut drained = false;
    for _ in 0..40 {
        if engine.tool_calls.lock().unwrap().get(sk).is_none() {
            drained = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(drained, "放锁后排队的评估任务必须运行并在入口消费工具记录");
    _watcher.abort();
}

// ============================================================
// BUG-20261217-002 回归锁：subagent/cluster_rpc 会话键不登记工具记录
// ============================================================

/// 两族会话键永无 outbound 终局帧（`subagent:` = turn.rs 每次新 uuid
/// 临时实例、无 outbound_tx；`cluster_rpc:` = peer_chat 回调链路）→
/// evaluate 永不触发 → 入口消费永不上门。登记面若不过滤，条目只进不出
/// = 长驻进程无界增长（BUG-20261116-001 同族）。过滤纯函数
/// `should_record_tool_event` 在 gate；本测钉引擎两个登记函数的过滤
/// 接线（突变验证：摘掉 record_tool_started/finished 开头的过滤本测必红
/// ——tool_calls 出现 subagent:/cluster_rpc: 键即 2≠0 红）。
#[test]
fn subagent_and_cluster_rpc_events_not_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _bus) = test_engine(dir.path());
    for sk in ["subagent:abc-123", "cluster_rpc:node-b/task-9"] {
        engine.record_tool_started(sk, "c1", "exec", "ls");
        engine.record_tool_finished(sk, "c1", "exec", true, "ok");
    }
    assert!(
        engine.tool_calls.lock().unwrap().is_empty(),
        "subagent:/cluster_rpc: 两族会话键的工具事件不得登记（永无消费点=无界增长）"
    );
}

/// 正向对照：`agent:` 族（主 agent/项目会话/子代理外主形态）照常登记
/// ——过滤只封两族已实证无消费点的键族，不误伤常态。
#[test]
fn agent_family_events_still_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, _bus) = test_engine(dir.path());
    engine.record_tool_started("agent:main:session:s1", "c1", "exec", "ls");
    engine.record_tool_finished("agent:main:session:s1", "c1", "exec", true, "ok");
    assert_eq!(
        engine.tool_calls.lock().unwrap().len(),
        1,
        "agent: 族会话键照常登记（过滤不误伤常态）"
    );
}

// ============================================================
// BUG-20261217-003 回归锁：无结论评估不推 cursor
// ============================================================

/// 停机窗口（loop None）路径：评估诚实跳过 = 本 turn 未评，cursor 不得
/// 推进、台账不得留痕——旧形态 cursor 在 LLM 调用前写入，停机窗口后
/// 同 turn 的后续可评估帧被双评防线吞掉（材料静默丢失）。本测覆盖
/// 「无结论不推 cursor」的可单测半边（传输失败臂同构：return 在
/// advance_cursor 之前，结构对称由 bench goal_gate 流覆盖）。突变验证：
/// 把 cursor 写入挪回 LLM 调用前（或 loop None 臂加 advance）本测必红
/// ——cursors 非空。
#[tokio::test]
async fn unresolved_eval_leaves_cursor_and_ledger_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let sk = "agent:main:session:goals-cursor-hold";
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

/// goal 绑定会话活在 IM（telegram）时，CONTINUE 注入必须按触发终局帧
/// 的 channel/chat_id 原样透传——旧形态硬编码 "web" + conv_router 解析
/// 出 `web:<...>` chat_id，WebChannel 拒投（软失败只落历史），用户在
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
    engine.apply_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Continue,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"CONTINUE\"}",
        Some(super::EvalOrigin {
            channel: "telegram".to_string(),
            chat_id: "12345".to_string(),
        }),
    );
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
    engine.apply_verdict(
        &entry,
        nemesis_goals::EvalVerdict::Continue,
        Some("缺口".to_string()),
        "main",
        std::time::Instant::now(),
        "{\"verdict\":\"CONTINUE\"}",
        None,
    );
    nemesis_agent::chat_log::delete_chat_log(sk);
    let frame = rx.try_recv().expect("web 注入必须投递");
    assert_eq!(frame.channel, "web");
    assert_eq!(
        frame.chat_id, "web:goals-web-fb",
        "web/None origin 回落通道原生形态 web:<会话id>（echo 回归锚）"
    );
}
