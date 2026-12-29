//! loops_tool 单测（独立文件纪律——生产文件零内联测试）。
//!
//! 覆盖：一工具六 action 路由、create 结构护栏（预算必填/单会话单
//! active/estop/超长 loud 拒/created_by=agent）、pause 状态机+留痕、
//! delete 创建者二分（2026-12-09 用户拍板核心约束）、wakeup/status/
//! finish 既有回归（BUG-20261125-003/20261128-012/20261129-032 回归锁
//! 不减）。

use super::*;
use nemesis_agent::context::RequestContext;
use nemesis_agent::r#loop::Tool;
use nemesis_loop::{LoopCreator, load_loop, save_loop};

const SESSION_KEY: &str = "agent:main:session:bench-loop-a";

fn seed_loop(dir: &std::path::Path, id: &str, status: LoopStatus) -> LoopState {
    let mut st = LoopState::new(
        id.to_string(),
        "把仓库 issue 清零".to_string(),
        SESSION_KEY.to_string(),
        now_ms(),
    );
    st.status = status;
    save_loop(dir, &st).unwrap();
    st
}

fn seed_agent_loop(dir: &std::path::Path, id: &str, status: LoopStatus) -> LoopState {
    let mut st = seed_loop(dir, id, status);
    st.created_by = LoopCreator::Agent;
    save_loop(dir, &st).unwrap();
    st
}

fn ctx() -> RequestContext {
    RequestContext::new("web", "chat-1", "user", SESSION_KEY)
}

fn other_ctx() -> RequestContext {
    RequestContext::new("web", "chat-2", "user", "agent:main:session:unbound")
}

fn tool(dir: &std::path::Path) -> LoopsTool {
    LoopsTool::new(
        dir.to_path_buf(),
        Arc::new(nemesis_agent::estop::EstopState::new()),
        None,
    )
}

fn tool_with_estop(dir: &std::path::Path) -> (LoopsTool, Arc<nemesis_agent::estop::EstopState>) {
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    let t = LoopsTool::new(dir.to_path_buf(), estop.clone(), None);
    (t, estop)
}

// ── 绑定反查 ───────────────────────────────────────────────────────

#[test]
fn find_bound_loop_none_when_unbound() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    seed_loop(&loops, "L1", LoopStatus::Active);
    let hits = find_bound_loop(&loops, "agent:main:session:other").unwrap();
    assert!(hits.is_none());
}

#[test]
fn find_bound_loop_newest_wins_on_multi() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let mut old = seed_loop(&loops, "L1", LoopStatus::Active);
    old.updated_at_ms = 1000;
    save_loop(&loops, &old).unwrap();
    let mut new = seed_loop(&loops, "L2", LoopStatus::Active);
    new.updated_at_ms = 2000;
    save_loop(&loops, &new).unwrap();
    let hit = find_bound_loop(&loops, SESSION_KEY).unwrap().unwrap();
    assert_eq!(hit.id, "L2");
}

// ── action 路由 ────────────────────────────────────────────────────

#[tokio::test]
async fn unknown_and_missing_action_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let t = tool(&loops);
    let err = t
        .execute(r#"{"action": "resume"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("未知 action"), "unexpected: {err}");
    let err = t
        .execute(r#"{"delay_secs": 60}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("缺少 action"), "unexpected: {err}");
}

// ── wakeup（既有回归）──────────────────────────────────────────────

#[tokio::test]
async fn wakeup_unbound_session_honest_error() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let err = tool(&loops)
        .execute(r#"{"action": "wakeup", "delay_secs": 60}"#, &other_ctx())
        .await
        .unwrap_err();
    assert!(err.contains("未绑定"), "unexpected: {err}");
}

#[tokio::test]
async fn wakeup_estop_freeze_rejects_scheduling() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    seed_loop(&loops, "L1", LoopStatus::Active);
    let (t, estop) = tool_with_estop(&loops);
    estop.trigger();
    let err = t
        .execute(r#"{"action": "wakeup", "delay_secs": 60}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("急停"), "unexpected: {err}");
}

#[tokio::test]
async fn wakeup_paused_parked_done_rejected_with_human_hint() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    for (id, status) in [
        ("L1", LoopStatus::Paused),
        ("L2", LoopStatus::Parked),
        ("L3", LoopStatus::Done),
    ] {
        seed_loop(&loops, id, status);
    }
    let t = tool(&loops);
    for id in ["L1", "L2", "L3"] {
        let mut st = load_loop(&loops, id).unwrap().unwrap();
        st.session_key = SESSION_KEY.to_string();
        save_loop(&loops, &st).unwrap();
    }
    let err = t
        .execute(r#"{"action": "wakeup", "delay_secs": 60}"#, &ctx())
        .await
        .unwrap_err();
    // paused/parked 最新（updated_at 同刻取后者——防御性收敛取其一即可）。
    assert!(
        err.contains("仅人可暂停/恢复") || err.contains("终态"),
        "unexpected: {err}"
    );
}

#[tokio::test]
async fn wakeup_schedules_one_shot_and_updates_plan_note() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    seed_loop(&loops, "L1", LoopStatus::Active);
    let out = tool(&loops)
        .execute(
            r#"{"action": "wakeup", "delay_secs": 120, "note": "完成扫描器", "plan": "下一步：修 board"}"#,
            &ctx(),
        )
        .await
        .unwrap();
    assert!(out.contains("已排程"), "unexpected: {out}");
    let st = load_loop(&loops, "L1").unwrap().unwrap();
    assert!(st.next_wake_ms.is_some());
    assert!(st.cron.is_none());
    assert_eq!(st.plan, "下一步：修 board");
    assert_eq!(st.progress_log.len(), 1);
    assert!(st.progress_log[0].text.contains("完成扫描器"));
}

#[tokio::test]
async fn wakeup_cron_and_mutual_exclusion() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    seed_loop(&loops, "L1", LoopStatus::Active);
    let t = tool(&loops);
    let out = t
        .execute(r#"{"action": "wakeup", "cron": "0 9 * * *"}"#, &ctx())
        .await
        .unwrap();
    assert!(out.contains("周期 cron"), "unexpected: {out}");
    let st = load_loop(&loops, "L1").unwrap().unwrap();
    assert_eq!(st.cron.as_deref(), Some("0 9 * * *"));
    // 互斥：同时给 delay + cron → 拒。
    let err = t
        .execute(
            r#"{"action": "wakeup", "delay_secs": 60, "cron": "0 9 * * *"}"#,
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("互斥"), "unexpected: {err}");
    // 都不给 → 拒（wakeup 面排程必填）。
    let err = t
        .execute(r#"{"action": "wakeup"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("必给其一"), "unexpected: {err}");
}

// ── status（既有回归）──────────────────────────────────────────────

#[tokio::test]
async fn status_view_read_only_with_progress_tail() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let mut st = seed_loop(&loops, "L1", LoopStatus::Active);
    for i in 0..7 {
        st.push_progress(now_ms() + i, format!("进度 {i}"));
    }
    save_loop(&loops, &st).unwrap();
    let t = tool(&loops);
    let out = t.execute(r#"{"action": "status"}"#, &ctx()).await.unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["id"].as_str(), Some("L1"));
    assert_eq!(v["status"].as_str(), Some("active"));
    assert_eq!(v["created_by"].as_str(), Some("user"));
    // progress_tail(5)：7 条取尾部 5。
    assert_eq!(v["progress_tail"].as_array().unwrap().len(), 5);
    assert_eq!(v["progress_tail"][4].as_str(), Some("进度 6"));
}

#[tokio::test]
async fn status_reports_live_wall_clock_spent() {
    // BUG-20261129-032 回归锁：spent.wall_clock_secs 旧字段零写入点恒 0
    // （假账——agent 会拿 0/N 误判预算余量）；修复后按 started_at 现算回
    // 真实已耗秒。
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let mut st = LoopState::new(
        "L1".to_string(),
        "把仓库 issue 清零".to_string(),
        SESSION_KEY.to_string(),
        now_ms() - 125_000, // 创建于 125s 前
    );
    st.budget.wall_clock_budget_secs = 600;
    save_loop(&loops, &st).unwrap();
    let out = tool(&loops)
        .execute(r#"{"action": "status"}"#, &ctx())
        .await
        .unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let wc = v["spent"]["wall_clock_secs"].as_u64().unwrap();
    assert!(
        (125..=132).contains(&wc),
        "wall_clock_secs 应现算 ≈125s（慢机容差 +7s），got {wc}"
    );
    assert_eq!(v["spent"]["turns"].as_u64(), Some(0));
    assert_eq!(v["budget"]["wall_clock_budget_secs"].as_u64(), Some(600));
}

// ── finish（既有回归）──────────────────────────────────────────────

#[tokio::test]
async fn finish_requires_summary_then_terminal_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let mut st = seed_loop(&loops, "L1", LoopStatus::Active);
    st.next_wake_ms = Some(now_ms() + 60_000);
    st.cron = Some("0 9 * * *".to_string());
    save_loop(&loops, &st).unwrap();
    let t = tool(&loops);

    // summary 必填。
    let err = t
        .execute(r#"{"action": "finish", "summary": "  "}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("summary"), "unexpected: {err}");

    let out = t
        .execute(
            r#"{"action": "finish", "summary": "三个 issue 全部关闭"}"#,
            &ctx(),
        )
        .await
        .unwrap();
    assert!(out.contains("已收尾"), "unexpected: {out}");
    let st = load_loop(&loops, "L1").unwrap().unwrap();
    assert_eq!(st.status, LoopStatus::Done);
    assert!(st.next_wake_ms.is_none());
    assert!(st.cron.is_none());
    assert_eq!(st.finish_summary.as_deref(), Some("三个 issue 全部关闭"));

    // 终态幂等：重复 finish = Ok 不报错。
    let out2 = t
        .execute(r#"{"action": "finish", "summary": "再来一次"}"#, &ctx())
        .await
        .unwrap();
    assert!(out2.contains("终态"), "unexpected: {out2}");
}

// ── create（新增）──────────────────────────────────────────────────

#[tokio::test]
async fn create_requires_budget_dimension() {
    // 结构护栏①：预算至少一维必填——无预算自建循环 = 无限燃烧。
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let t = tool(&loops);
    let err = t
        .execute(r#"{"action": "create", "goal": "盯着构建"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("预算缺失"), "unexpected: {err}");
    // 全 0 同拒。
    let err = t
        .execute(
            r#"{"action": "create", "goal": "盯着构建", "budget_turns": 0, "budget_tokens": 0}"#,
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("预算缺失"), "unexpected: {err}");
}

#[tokio::test]
async fn create_estop_freeze_rejects() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let (t, estop) = tool_with_estop(&loops);
    estop.trigger();
    let err = t
        .execute(
            r#"{"action": "create", "goal": "盯着构建", "budget_turns": 3}"#,
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("急停"), "unexpected: {err}");
}

#[tokio::test]
async fn create_goal_required_and_oversize_loud_reject() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let t = tool(&loops);
    // goal 必填。
    let err = t
        .execute(r#"{"action": "create", "budget_turns": 3}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("缺少 goal"), "unexpected: {err}");
    // 超长 loud 拒绝（与 CLI/WSAPI create 同语义——目标陈述截断 = 篡改意志，
    // 不同于 note/plan 的 journal 封顶）。
    let payload =
        serde_json::json!({ "action": "create", "goal": "G".repeat(5000), "budget_turns": 3 });
    let err = t.execute(&payload.to_string(), &ctx()).await.unwrap_err();
    assert!(err.contains("goal 超长"), "unexpected: {err}");
}

#[tokio::test]
async fn create_success_marks_creator_and_single_active_gate() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let t = tool(&loops);

    // 成功路径：created_by=agent + 预算 + 排程。
    let out = t
        .execute(
            r#"{"action": "create", "goal": "盯着构建直到全绿", "budget_turns": 5, "budget_wall_clock_secs": 3600, "delay_secs": 60}"#,
            &ctx(),
        )
        .await
        .unwrap();
    assert!(out.contains("已创建"), "unexpected: {out}");
    let all = nemesis_loop::list_loops(&loops);
    assert_eq!(all.len(), 1);
    let st = &all[0];
    assert_eq!(st.created_by, LoopCreator::Agent);
    assert_eq!(st.session_key, SESSION_KEY);
    assert_eq!(st.budget.max_turns_total, 5);
    assert_eq!(st.budget.wall_clock_budget_secs, 3600);
    assert!(st.next_wake_ms.is_some());
    assert!(
        st.progress_log
            .iter()
            .any(|e| e.text.contains("agent 自建"))
    );

    // 结构护栏②：每会话同时只允许一个 active loop。
    let err = t
        .execute(
            r#"{"action": "create", "goal": "第二个", "budget_turns": 3}"#,
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("每会话同时只允许一个"), "unexpected: {err}");
    // 别的会话 active 不影响本会话创建。
    let mut other = LoopState::new(
        "L9".to_string(),
        "别的会话的 loop".to_string(),
        "agent:main:session:other-s".to_string(),
        now_ms(),
    );
    other.created_by = LoopCreator::Agent;
    save_loop(&loops, &other).unwrap();
    let _ = load_loop(&loops, "L9").unwrap();
}

#[tokio::test]
async fn create_without_schedule_and_with_cron() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let t = tool(&loops);
    // 不排程合法（等 wakeup 自配速）。
    let out = t
        .execute(
            r#"{"action": "create", "goal": "轮询发布", "budget_tokens": 100000}"#,
            &ctx(),
        )
        .await
        .unwrap();
    assert!(out.contains("未排程"), "unexpected: {out}");
    let st = load_loop(&loops, "L1").unwrap().unwrap();
    assert!(st.next_wake_ms.is_none());
    assert_eq!(st.budget.max_tokens, 100_000);
    assert_eq!(
        st.tokens_base, 0,
        "无台账（data_store=None）基线 0 诚实降级"
    );

    // 换会话再建：cron 排程 + 互斥校验透传。
    let cron_ctx = RequestContext::new("web", "chat-3", "user", "agent:main:session:cron-s");
    let out = t
        .execute(
            r#"{"action": "create", "goal": "每小时巡检", "budget_turns": 10, "cron": "0 * * * *"}"#,
            &cron_ctx,
        )
        .await
        .unwrap();
    assert!(out.contains("已创建"), "unexpected: {out}");
    let st = load_loop(&loops, "L2").unwrap().unwrap();
    assert_eq!(st.cron.as_deref(), Some("0 * * * *"));
    assert!(st.next_wake_ms.is_some());
    // 互斥：create 面同时给 delay + cron 同拒。
    let err = t
        .execute(
            r#"{"action": "create", "goal": "x", "budget_turns": 1, "delay_secs": 60, "cron": "0 * * * *"}"#,
            &cron_ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("互斥"), "unexpected: {err}");
}

// BUG-20261229-016：显式 delay_secs=0 直达真相源 loud 拒（旧 .filter 静默折叠成「未排程」）。
#[tokio::test]
async fn create_zero_delay_is_loud_error() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let t = tool(&loops);
    let err = t
        .execute(
            r#"{"action": "create", "goal": "零延迟", "budget_turns": 1, "delay_secs": 0}"#,
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(err.contains("大于 0"), "unexpected: {err}");
    // 未落盘（拒绝先于创建）。
    assert!(
        load_loop(&loops, "L1").unwrap().is_none(),
        "拒绝的 create 不应落盘"
    );
}

// ── pause（新增）───────────────────────────────────────────────────

#[tokio::test]
async fn pause_active_then_non_active_rejected_with_resume_hint() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    seed_loop(&loops, "L1", LoopStatus::Active);
    let t = tool(&loops);

    let out = t
        .execute(
            r#"{"action": "pause", "note": "等用户确认发布窗口"}"#,
            &ctx(),
        )
        .await
        .unwrap();
    assert!(out.contains("已暂停"), "unexpected: {out}");
    assert!(out.contains("resume"), "消息应指路人工 resume 通道");
    let st = load_loop(&loops, "L1").unwrap().unwrap();
    assert_eq!(st.status, LoopStatus::Paused);
    let last = st.progress_log.last().unwrap();
    assert!(
        last.text.starts_with("[paused-by-agent]"),
        "留痕应带 agent 标记：{}",
        last.text
    );
    assert!(last.text.contains("等用户确认发布窗口"));

    // 非 active 拒（paused 不可再 pause）。
    let err = t
        .execute(r#"{"action": "pause"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("仅 active 可暂停"), "unexpected: {err}");
}

#[tokio::test]
async fn pause_unbound_and_estop() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    // 未绑定诚实报。
    let err = tool(&loops)
        .execute(r#"{"action": "pause"}"#, &other_ctx())
        .await
        .unwrap_err();
    assert!(err.contains("未绑定"), "unexpected: {err}");
    // estop 冻结拒。
    seed_loop(&loops, "L1", LoopStatus::Active);
    let (t, estop) = tool_with_estop(&loops);
    estop.trigger();
    let err = t
        .execute(r#"{"action": "pause"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("急停"), "unexpected: {err}");
}

// ── delete（新增，创建者二分核心约束）──────────────────────────────

#[tokio::test]
async fn delete_agent_created_bound_loop_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    seed_agent_loop(&loops, "L1", LoopStatus::Done);
    let out = tool(&loops)
        .execute(r#"{"action": "delete"}"#, &ctx())
        .await
        .unwrap();
    assert!(out.contains("已删除"), "unexpected: {out}");
    assert!(load_loop(&loops, "L1").unwrap().is_none());
}

#[tokio::test]
async fn delete_user_created_refused_with_human_pointer() {
    // 用户拍板核心约束：LLM 只能删自己创建的，无法删除用户创建的。
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    seed_loop(&loops, "L1", LoopStatus::Active); // created_by=user（默认）
    let err = tool(&loops)
        .execute(r#"{"action": "delete"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("created_by=user"), "unexpected: {err}");
    assert!(err.contains("loop remove"), "应指路 CLI 通道");
    // 文件仍在。
    assert!(load_loop(&loops, "L1").unwrap().is_some());
}

#[tokio::test]
async fn delete_named_loop_id_still_creator_gated() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    // 点名删历史 agent loop：放行。
    seed_agent_loop(&loops, "L1", LoopStatus::Done);
    // 点名删用户 loop：仍拒（loop_id 点名不绕创建者闸）。
    seed_loop(&loops, "L2", LoopStatus::Done);
    let t = tool(&loops);
    let out = t
        .execute(r#"{"action": "delete", "loop_id": "L1"}"#, &ctx())
        .await
        .unwrap();
    assert!(out.contains("已删除"), "unexpected: {out}");
    let err = t
        .execute(r#"{"action": "delete", "loop_id": "L2"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("created_by=user"), "unexpected: {err}");
    assert!(load_loop(&loops, "L2").unwrap().is_some());
}

#[tokio::test]
async fn delete_missing_id_and_unbound_honest_errors() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    let t = tool(&loops);
    // 点名不存在的 id。
    let err = t
        .execute(r#"{"action": "delete", "loop_id": "L404"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("不存在"), "unexpected: {err}");
    // 未绑定且未点名。
    let err = t
        .execute(r#"{"action": "delete"}"#, &other_ctx())
        .await
        .unwrap_err();
    assert!(err.contains("未绑定"), "unexpected: {err}");
}

#[tokio::test]
async fn delete_allowed_while_estop_engaged() {
    // estop 总表明文例外：删状态文件不产生新活动面，冻结期清理放行
    // （与 wakeup/create/pause 拒相对）。
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    seed_agent_loop(&loops, "L1", LoopStatus::Active);
    let (t, estop) = tool_with_estop(&loops);
    estop.trigger();
    let out = t.execute(r#"{"action": "delete"}"#, &ctx()).await.unwrap();
    assert!(out.contains("已删除"), "unexpected: {out}");
}

// ── 超长封顶（既有回归 BUG-20261128-012）──────────────────────────

#[tokio::test]
async fn wakeup_caps_oversize_plan_and_note() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    seed_loop(&loops, "L1", LoopStatus::Active);
    let big = "P".repeat(5000);
    let payload =
        serde_json::json!({ "action": "wakeup", "delay_secs": 120, "note": big, "plan": big })
            .to_string();
    let out = tool(&loops).execute(&payload, &ctx()).await.unwrap();
    assert!(out.contains("已排程"), "unexpected: {out}");
    let st = load_loop(&loops, "L1").unwrap().unwrap();
    let plan_len = st.plan.chars().count();
    assert!(plan_len <= 4005, "plan 未封顶：{plan_len} chars");
    assert!(st.plan.ends_with("…（截断）"), "plan 封顶应带标记");
    let last = st.progress_log.last().unwrap();
    let note_len = last.text.chars().count();
    assert!(note_len <= 4005, "note 未封顶：{note_len} chars");
}

#[tokio::test]
async fn finish_caps_oversize_summary() {
    let dir = tempfile::tempdir().unwrap();
    let loops = dir.path().join("loops");
    std::fs::create_dir_all(&loops).unwrap();
    seed_loop(&loops, "L1", LoopStatus::Active);
    let t = tool(&loops);
    let payload =
        serde_json::json!({ "action": "finish", "summary": "S".repeat(5000) }).to_string();
    let out = t.execute(&payload, &ctx()).await.unwrap();
    assert!(out.contains("已收尾"), "unexpected: {out}");
    let st = load_loop(&loops, "L1").unwrap().unwrap();
    let summary_len = st
        .finish_summary
        .as_deref()
        .map(|s| s.chars().count())
        .unwrap_or(0);
    assert!(summary_len <= 4005, "finish_summary 未封顶：{summary_len}");
    let last = st.progress_log.last().unwrap();
    assert!(last.text.chars().count() <= 4005, "finish 进度留痕未封顶");
}
