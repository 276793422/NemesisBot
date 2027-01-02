//! goal_tool 单测（独立文件纪律——生产文件零内联测试）：
//! - find_bound_goal：未绑定 None / done 跳过 / 多条最新者胜；
//! - add：正常建（created_by=agent + goal.md 落盘）/ 撞既有未完成拒 /
//!   content 缺失拒 / 未知 action 拒 / 空会话键拒；
//! - delete：自建可删三清 / 人建拒；
//! - disable：自建直接停 / 人建受 allow_agent_disable 开关（true 放行 /
//!   false 拒）/ paused 再 disable 拒；
//! - add 后同会话再 add 拒；done 后再 add 放行新 id。

use super::*;
use nemesis_agent::context::RequestContext;
use nemesis_agent::r#loop::Tool;
use nemesis_goals::{GoalCreatedBy, GoalEntry, GoalStatus};

const SESSION_KEY: &str = "agent:main:session:bench-goal-a";

fn ctx() -> RequestContext {
    RequestContext::new("web", "chat-1", "user", SESSION_KEY)
}

fn unbound_ctx() -> RequestContext {
    RequestContext::new("web", "chat-2", "user", "agent:main:session:unbound")
}

fn no_session_ctx() -> RequestContext {
    RequestContext::new("web", "chat-3", "user", "")
}

fn tool(ws: &std::path::Path) -> GoalTool {
    GoalTool::new(ws.to_path_buf(), None)
}

fn seed_goal(
    ws: &std::path::Path,
    id: &str,
    created_by: GoalCreatedBy,
    status: GoalStatus,
) -> GoalEntry {
    let mut e = GoalEntry::new(
        id.to_string(),
        SESSION_KEY.to_string(),
        created_by,
        None,
        None,
        now_ms(),
    );
    e.status = status;
    let entries = vec![e.clone()];
    nemesis_goals::save_registry(ws, &entries).unwrap();
    nemesis_goals::write_goal_md(ws, id, "seed").unwrap();
    e
}

#[test]
fn find_bound_goal_none_when_unbound() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    seed_goal(ws, "G1", GoalCreatedBy::Agent, GoalStatus::Active);
    assert!(
        find_bound_goal(ws, "agent:main:session:other")
            .unwrap()
            .is_none()
    );
}

#[test]
fn find_bound_goal_skips_done_and_prefers_newest() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    // done 条目不占会话；两条活跃取 updated_at 最新。
    seed_goal(ws, "G1", GoalCreatedBy::Agent, GoalStatus::Done);
    let mut g2 = seed_goal(ws, "G2", GoalCreatedBy::Agent, GoalStatus::Active);
    g2.updated_at_ms = 1000;
    nemesis_goals::save_registry(ws, &[g2.clone()]).unwrap();
    let mut g3 = GoalEntry::new(
        "G3".to_string(),
        SESSION_KEY.to_string(),
        GoalCreatedBy::Agent,
        None,
        None,
        2000,
    );
    g3.updated_at_ms = 2000;
    nemesis_goals::update_registry(ws, |entries| {
        entries.push(g3);
        Ok(())
    })
    .unwrap();
    let hit = find_bound_goal(ws, SESSION_KEY).unwrap().unwrap();
    assert_eq!(hit.id, "G3");
}

#[tokio::test]
async fn add_creates_agent_goal_with_content() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let out = tool(ws)
        .execute(
            r#"{"action":"add","content":"修复登录 bug\n验收：测试全绿","max_rounds":10,"eval_model":"small"}"#,
            &ctx(),
        )
        .await
        .unwrap();
    assert!(out.contains("G1"), "unexpected: {out}");
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].created_by, GoalCreatedBy::Agent);
    assert_eq!(entries[0].session_key, SESSION_KEY);
    assert_eq!(entries[0].max_rounds, 10);
    assert_eq!(entries[0].eval_model.as_deref(), Some("small"));
    assert_eq!(
        nemesis_goals::read_goal_md(ws, "G1").unwrap().unwrap(),
        "修复登录 bug\n验收：测试全绿"
    );
}

#[tokio::test]
async fn add_rejects_existing_incomplete_goal() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    seed_goal(ws, "G1", GoalCreatedBy::Human, GoalStatus::Active);
    let err = tool(ws)
        .execute(r#"{"action":"add","content":"新目标"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("未完成目标"), "unexpected: {err}");
    // paused 同样算未完成。
    nemesis_goals::update_registry(ws, |entries| {
        entries[0].status = GoalStatus::Paused;
        Ok(())
    })
    .unwrap();
    let err = tool(ws)
        .execute(r#"{"action":"add","content":"新目标"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("未完成目标"), "unexpected: {err}");
}

#[tokio::test]
async fn add_allows_new_goal_after_done() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    seed_goal(ws, "G1", GoalCreatedBy::Agent, GoalStatus::Done);
    let out = tool(ws)
        .execute(r#"{"action":"add","content":"新目标"}"#, &ctx())
        .await
        .unwrap();
    assert!(out.contains("G2"), "unexpected: {out}");
}

#[tokio::test]
async fn add_rejects_missing_content_or_bad_action() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let t = tool(ws);
    let err = t.execute(r#"{"action":"add"}"#, &ctx()).await.unwrap_err();
    assert!(err.contains("content"), "unexpected: {err}");
    let err = t
        .execute(r#"{"action":"enable"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("未知 action"), "unexpected: {err}");
    let err = t
        .execute(r#"{"action":"add","content":"x"}"#, &no_session_ctx())
        .await
        .unwrap_err();
    assert!(err.contains("会话键"), "unexpected: {err}");
    let err = t.execute("not json", &ctx()).await.unwrap_err();
    assert!(err.contains("JSON"), "unexpected: {err}");
}

#[tokio::test]
async fn delete_removes_own_goal_only() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    // 自建：可删三清。
    seed_goal(ws, "G1", GoalCreatedBy::Agent, GoalStatus::Active);
    nemesis_goals::append_eval(
        ws,
        "G1",
        &nemesis_goals::EvalRecord {
            at_ms: 1,
            round: 1,
            verdict: "continue".to_string(),
            gap: None,
            model: "m".to_string(),
            duration_ms: 1,
            raw_excerpt: String::new(),
        },
    )
    .unwrap();
    let out = tool(ws)
        .execute(r#"{"action":"delete"}"#, &ctx())
        .await
        .unwrap();
    assert!(out.contains("G1"), "unexpected: {out}");
    assert!(nemesis_goals::load_registry(ws).unwrap().is_empty());
    assert!(nemesis_goals::read_goal_md(ws, "G1").unwrap().is_none());
    assert!(nemesis_goals::read_evals_tail(ws, "G1", 10).is_empty());

    // 人建：拒。
    seed_goal(ws, "G2", GoalCreatedBy::Human, GoalStatus::Active);
    let err = tool(ws)
        .execute(r#"{"action":"delete"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("人工创建"), "unexpected: {err}");
}

#[tokio::test]
async fn delete_and_disable_unbound_session_honest_error() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let t = tool(ws);
    let err = t
        .execute(r#"{"action":"delete"}"#, &unbound_ctx())
        .await
        .unwrap_err();
    assert!(err.contains("未绑定"), "unexpected: {err}");
    let err = t
        .execute(r#"{"action":"disable"}"#, &unbound_ctx())
        .await
        .unwrap_err();
    assert!(err.contains("未绑定"), "unexpected: {err}");
}

#[tokio::test]
async fn disable_own_goal_then_guard_again() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    seed_goal(ws, "G1", GoalCreatedBy::Agent, GoalStatus::Active);
    let out = tool(ws)
        .execute(r#"{"action":"disable"}"#, &ctx())
        .await
        .unwrap();
    assert!(
        out.contains("G1") && out.contains("paused"),
        "unexpected: {out}"
    );
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, GoalStatus::Paused);
    // paused 再 disable = 非法转移。
    let err = tool(ws)
        .execute(r#"{"action":"disable"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("不允许转移"), "unexpected: {err}");
}

#[tokio::test]
async fn disable_human_goal_blocked_by_config_switch() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    seed_goal(ws, "G1", GoalCreatedBy::Human, GoalStatus::Active);

    // 开关缺省（无 config）= true 允许。
    let out = GoalTool::new(ws.to_path_buf(), None)
        .execute(r#"{"action":"disable"}"#, &ctx())
        .await
        .unwrap();
    assert!(out.contains("paused"), "unexpected: {out}");

    // 复位 + config 显式 false = 拒。
    nemesis_goals::update_registry(ws, |entries| {
        entries[0].status = GoalStatus::Active;
        Ok(())
    })
    .unwrap();
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("config.json");
    std::fs::write(
        &cfg_path,
        r#"{"model_list":[],"goals":{"allow_agent_disable":false}}"#,
    )
    .unwrap();
    let err = GoalTool::new(ws.to_path_buf(), Some(cfg_path))
        .execute(r#"{"action":"disable"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("allow_agent_disable"), "unexpected: {err}");
}

// ---------------------------------------------------------------------------
// ⑥ stall（等人停车，2026-12-15 goal 链）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stall_own_goal_blocks_with_stalled_code() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    seed_goal(ws, "G1", GoalCreatedBy::Agent, GoalStatus::Active);
    let out = tool(ws)
        .execute(
            r#"{"action":"stall","reason":"缺少用户提供的 API key，无法继续验证"}"#,
            &ctx(),
        )
        .await
        .unwrap();
    assert!(
        out.contains("G1") && out.contains("stalled"),
        "unexpected: {out}"
    );
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries[0].status, GoalStatus::Blocked);
    assert_eq!(entries[0].blocked_code.as_deref(), Some("stalled"));
    assert_eq!(
        entries[0].blocked_message.as_deref(),
        Some("缺少用户提供的 API key，无法继续验证")
    );
    // 已 blocked 再 stall = 非法转移。
    let err = tool(ws)
        .execute(r#"{"action":"stall","reason":"again"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("不允许转移"), "unexpected: {err}");
}

#[tokio::test]
async fn stall_human_goal_blocked_by_config_switch() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    seed_goal(ws, "G1", GoalCreatedBy::Human, GoalStatus::Active);

    // 开关缺省（无 config）= true 允许（与 disable 同款纪律）。
    let out = GoalTool::new(ws.to_path_buf(), None)
        .execute(r#"{"action":"stall","reason":"等用户裁决"}"#, &ctx())
        .await
        .unwrap();
    assert!(out.contains("stalled"), "unexpected: {out}");

    // 复位 + config 显式 false = 拒。
    nemesis_goals::update_registry(ws, |entries| {
        entries[0].status = GoalStatus::Active;
        Ok(())
    })
    .unwrap();
    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("config.json");
    std::fs::write(
        &cfg_path,
        r#"{"model_list":[],"goals":{"allow_agent_disable":false}}"#,
    )
    .unwrap();
    let err = GoalTool::new(ws.to_path_buf(), Some(cfg_path))
        .execute(r#"{"action":"stall","reason":"等用户裁决"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("allow_agent_disable"), "unexpected: {err}");
}

#[tokio::test]
async fn stall_requires_reason_and_rejects_non_active() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();

    // reason 必填。
    seed_goal(ws, "G1", GoalCreatedBy::Agent, GoalStatus::Active);
    let err = tool(ws)
        .execute(r#"{"action":"stall"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("reason"), "unexpected: {err}");

    // 未绑定会话诚实报错。
    let err = tool(ws)
        .execute(r#"{"action":"stall","reason":"x"}"#, &unbound_ctx())
        .await
        .unwrap_err();
    assert!(err.contains("未绑定"), "unexpected: {err}");

    // paused 目标不可 stall（仅 active 可等人停车）。
    nemesis_goals::update_registry(ws, |entries| {
        entries[0].status = GoalStatus::Paused;
        Ok(())
    })
    .unwrap();
    let err = tool(ws)
        .execute(r#"{"action":"stall","reason":"x"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("不允许转移"), "unexpected: {err}");

    // done 目标在 find_bound_goal 即被跳过（诚实报「未绑定」）。
    nemesis_goals::update_registry(ws, |entries| {
        entries[0].status = GoalStatus::Done;
        Ok(())
    })
    .unwrap();
    let err = tool(ws)
        .execute(r#"{"action":"stall","reason":"x"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("未绑定"), "unexpected: {err}");
}

// ---------------------------------------------------------------------------
// done action（完成申报，提案式评估闸 2027-01-01 改造）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn done_submits_pending_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    seed_goal(ws, "G1", GoalCreatedBy::Agent, GoalStatus::Active);
    let out = tool(ws)
        .execute(
            r#"{"action":"done","reason":"全部验收标准达成：测试全绿且锚点通过"}"#,
            &ctx(),
        )
        .await
        .unwrap();
    assert!(
        out.contains("G1") && out.contains("已提交") && out.contains("评估闸"),
        "申报回执必须说明评估闸将核验：{out}"
    );
    assert!(
        out.contains("不要自行宣告完成"),
        "回执必须阻止模型自行宣告完成（判定权在评估闸）"
    );
    let entries = nemesis_goals::load_registry(ws).unwrap();
    let pending = entries[0].pending_done.as_ref().expect("申报必须落注册表");
    assert_eq!(
        pending.reason, "全部验收标准达成：测试全绿且锚点通过",
        "完成主张原样入提案"
    );
    assert_eq!(pending.round, 0, "申报轮 = 申报时 rounds_used 快照");
    assert_eq!(
        entries[0].status,
        GoalStatus::Active,
        "申报不改变状态（accept 才 done）"
    );
}

#[tokio::test]
async fn done_replaces_existing_proposal() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    seed_goal(ws, "G1", GoalCreatedBy::Agent, GoalStatus::Active);
    let _ = tool(ws)
        .execute(r#"{"action":"done","reason":"旧主张"}"#, &ctx())
        .await
        .unwrap();
    let out = tool(ws)
        .execute(
            r#"{"action":"done","reason":"新主张：补齐回归证据"}"#,
            &ctx(),
        )
        .await
        .unwrap();
    assert!(
        out.contains("已更新"),
        "重复申报 = 覆盖并明示（区别于首次提交文案）：{out}"
    );
    let entries = nemesis_goals::load_registry(ws).unwrap();
    let pending = entries[0].pending_done.as_ref().unwrap();
    assert_eq!(
        pending.reason, "新主张：补齐回归证据",
        "评估闸只看最新申报（新主张覆盖旧申报）"
    );
}

#[tokio::test]
async fn done_requires_reason_and_rejects_unbound_or_non_active() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();

    // reason 必填（空串同罪——完成主张是评估闸核证的输入）。
    seed_goal(ws, "G1", GoalCreatedBy::Agent, GoalStatus::Active);
    let err = tool(ws)
        .execute(r#"{"action":"done"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("reason"), "unexpected: {err}");
    let err = tool(ws)
        .execute(r#"{"action":"done","reason":"   "}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("reason"), "unexpected: {err}");

    // 未绑定会话诚实报错（done/stall 同款——不造「申报了但没人评」假象）。
    let err = tool(ws)
        .execute(r#"{"action":"done","reason":"x"}"#, &unbound_ctx())
        .await
        .unwrap_err();
    assert!(err.contains("未绑定"), "unexpected: {err}");

    // 非 Active（paused）拒：评估闸不触发，申报会静默搁置误导模型。
    nemesis_goals::update_registry(ws, |entries| {
        entries[0].status = GoalStatus::Paused;
        Ok(())
    })
    .unwrap();
    let err = tool(ws)
        .execute(r#"{"action":"done","reason":"x"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(
        err.contains("enable") || err.contains("不允许"),
        "unexpected: {err}"
    );

    // blocked 同拒（stalled 目标不收申报）。
    nemesis_goals::update_registry(ws, |entries| {
        entries[0].status = GoalStatus::Blocked;
        entries[0].blocked_code = Some("stalled".to_string());
        Ok(())
    })
    .unwrap();
    let err = tool(ws)
        .execute(r#"{"action":"done","reason":"x"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(
        err.contains("enable") || err.contains("不允许"),
        "unexpected: {err}"
    );
}

#[test]
fn allow_agent_disable_defaults_and_reads() {
    // None = 缺省 true（fail-open）。
    assert!(allow_agent_disable(None));
    // 显式 true / false。
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("c.json");
    std::fs::write(
        &p,
        r#"{"model_list":[],"goals":{"allow_agent_disable":false}}"#,
    )
    .unwrap();
    assert!(!allow_agent_disable(Some(&p)));
    std::fs::write(
        &p,
        r#"{"model_list":[],"goals":{"allow_agent_disable":true}}"#,
    )
    .unwrap();
    assert!(allow_agent_disable(Some(&p)));
    // goals 段缺席 = true；文件损坏 = true（fail-open）。
    std::fs::write(&p, r#"{"model_list":[]}"#).unwrap();
    assert!(allow_agent_disable(Some(&p)));
    std::fs::write(&p, "{broken").unwrap();
    assert!(allow_agent_disable(Some(&p)));
}

#[tokio::test]
async fn add_md_write_failure_leaves_registry_untouched() {
    // BUG-20261124-037 精确路径（BUG-20261206-087 拆分变体二）：goals 目录
    // 可扫描但 goal.md 写失败（确定性注入，见 [`block_goal_md_write`]）→
    // 内容先于登记提交：闭包 Err = update_registry 整表放弃不落盘，注册表
    // 不留无内容 Active 条目（旧序楔死形态：评估永久 skip "md file
    // missing" + add 拒新建）。解除注入后可正常新建。
    // （旧注入形态 workspace/goals 占位文件在 BUG-20261205-051 Result 化后
    // 走的是 alloc_id 扫描失败臂，md 写从未发生——037 断言腐烂实录。）
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let goals = ws.join("goals");
    std::fs::create_dir(&goals).unwrap();
    if !block_goal_md_write(&goals) {
        // 注入不可行（大小写敏感文件系统 / root 对 chmod 免疫）：037 精确
        // 变体诚实跳过；「失败不落注册表」语义由不可扫描变体覆盖。
        eprintln!("skip: 本机无法确定性注入 goal.md 写失败");
        return;
    }
    let err = tool(ws)
        .execute(r#"{"action":"add","content":"目标"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("goal.md"), "unexpected: {err}");
    assert!(
        !ws.join("config").join("goals.json").exists(),
        "md 写失败后注册表不得落盘（楔死形态残留）"
    );
    unblock_goal_md_write(&goals);
    // 恢复后可正常新建（无楔死残留，id 从 G1 起）。
    let out = tool(ws)
        .execute(r#"{"action":"add","content":"目标"}"#, &ctx())
        .await
        .unwrap();
    assert!(out.contains("G1"), "unexpected: {out}");
    let entries = nemesis_goals::load_registry(ws).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        nemesis_goals::read_goal_md(ws, "G1").unwrap().as_deref(),
        Some("目标")
    );
}

/// BUG-20261206-087 拆分变体一：goals 目录不可扫描（占位文件形态）→
/// alloc_id 扫描失败（BUG-20261205-051 Result 化语义：id 集未知时不冒险
/// 分配），错误带目录现场，注册表不落盘。失败发生在 md 写之前——本变体
/// 不再断 "goal.md"（那是变体二的断言）。
#[tokio::test]
async fn add_goals_dir_unscannable_leaves_registry_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    std::fs::write(ws.join("goals"), b"not a directory").unwrap();
    let err = tool(ws)
        .execute(r#"{"action":"add","content":"目标"}"#, &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("扫描 goals 目录"), "unexpected: {err}");
    assert!(
        err.contains(nemesis_goals::goals_dir(ws).to_string_lossy().as_ref()),
        "错误必须带 goals 目录现场: {err}"
    );
    assert!(
        !ws.join("config").join("goals.json").exists(),
        "扫描失败后注册表不得落盘"
    );
}

/// 037 精确变体的确定性注入（BUG-20261206-087）：goals 目录可扫描但
/// goal.md 写失败。Windows = 大小写碰撞目录 `g1.goal.md`（alloc_id 只认
/// 大写 G 前缀，注入物对 id 分配不可见；大小写不敏感文件系统上 rename
/// 落 `G1.goal.md` 必撞已存在目录）；unix = 目录 chmod 0o555（r 位保留
/// 扫描可读，临时文件创建必 EACCES）。返回 false = 本机注入不可行
/// （大小写敏感文件系统 / root 对 chmod 免疫），调用方诚实跳过。
fn block_goal_md_write(goals_dir: &std::path::Path) -> bool {
    #[cfg(windows)]
    {
        let collision = goals_dir.join("g1.goal.md");
        std::fs::create_dir(&collision).unwrap();
        // 探针：目标名实测写不进才算注入成立（大小写敏感文件系统拦不住，
        // 探针文件此时是真文件，须清掉再放弃）。
        match std::fs::File::create(goals_dir.join("G1.goal.md")) {
            Ok(_) => {
                drop(std::fs::remove_file(goals_dir.join("G1.goal.md")));
                std::fs::remove_dir(&collision).unwrap();
                false
            }
            Err(_) => true,
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(goals_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        // 探针：root 对 chmod 免疫，实测写不进才算注入成立。
        match std::fs::File::create(goals_dir.join(".r4119_probe")) {
            Ok(_) => {
                drop(std::fs::remove_file(goals_dir.join(".r4119_probe")));
                std::fs::set_permissions(goals_dir, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
                false
            }
            Err(_) => true,
        }
    }
}

/// 解除 [`block_goal_md_write`] 注入（测试恢复段调用，不可失败化 unwrap）。
fn unblock_goal_md_write(goals_dir: &std::path::Path) {
    #[cfg(windows)]
    std::fs::remove_dir(goals_dir.join("g1.goal.md")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(goals_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}
