//! events 工具测试（2026-12-09 会话自管工具族批 B）。
//!
//! 覆盖面：add 四类结构护栏（kind 白名单 / fs 路径子树裁决 / webhook
//! token 宿主生成 / proc 作业归属）+ 数值护栏 + 总数闸 + estop 冻结 +
//! delete 创建者二分（双保险三分支）+ list 会话隔离 + history 记录回查
//! 与读面二分。临时 workspace 走 tempdir，规则文件与记录目录全隔离。

use super::*;
use nemesis_agent::context::RequestContext;
use nemesis_agent::estop::EstopState;
use nemesis_agent::r#loop::Tool;
use nemesis_events::{DeliverSpec, EventRule, WatchSpec};

/// DeliverSpec 测试捷径（rules.rs 无 Default——全字段显式）。
fn deliver_for(session: &str, prompt: &str) -> DeliverSpec {
    DeliverSpec {
        session_key: session.to_string(),
        prompt: prompt.to_string(),
        cooldown_secs: None,
        merge_window_secs: None,
        max_per_hour: None,
        enabled: Some(true),
    }
}

/// 测试用记录组装捷径（record::assemble 全参形态的薄包装）。
fn make_record(
    rule_id: &str,
    seq: u64,
    ts_ms: u64,
    gate: nemesis_events::GateResult,
) -> nemesis_events::EventRecord {
    nemesis_events::record::assemble(
        seq,
        ts_ms,
        gate,
        rule_id,
        "webhook",
        SESSION_KEY,
        1,
        "[事件:测试] 摘要",
        &["载荷行".to_string()],
        0,
        false,
        None,
    )
}

const SESSION_KEY: &str = "agent:main:session:events-test-a";
const OTHER_SESSION: &str = "agent:main:session:events-test-b";

fn temp_ws() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let ws = dir.path().to_path_buf();
    std::fs::create_dir_all(ws.join("config")).expect("config dir");
    let rules_path = ws.join("config").join("events.json");
    let records_dir = nemesis_path::logs_dir_in_workspace(&ws).join("events");
    (dir, rules_path, records_dir, ws)
}

fn make_tool(
    rules_path: PathBuf,
    records_dir: PathBuf,
    ws: PathBuf,
    estop: Arc<nemesis_agent::estop::EstopState>,
) -> EventsTool {
    EventsTool::new(
        rules_path,
        records_dir,
        ws,
        estop,
        Arc::new(nemesis_agent::BackgroundProcessRegistry::new()),
        Some("http://127.0.0.1:49000".to_string()),
    )
}

fn ctx(session: &str) -> RequestContext {
    RequestContext::new("web", "chat-1", "user", session)
}

async fn add_fs(tool: &EventsTool, path: &str, session: &str) -> Result<String, String> {
    let args = serde_json::json!({
        "action": "add",
        "kind": "fs",
        "path": path,
        "prompt": "[事件:测试] {count} 个变化 {path}",
    });
    tool.execute(&args.to_string(), &ctx(session)).await
}

/// 种一条用户（管理面）规则——webhook 形态（最小合法集）。
fn seed_user_rule(rules_path: &Path, id: &str, token: &str, session: &str) {
    let rule = EventRule {
        id: id.to_string(),
        watch: WatchSpec {
            kind: "webhook".to_string(),
            token: Some(token.to_string()),
            ..WatchSpec::default()
        },
        deliver: deliver_for(session, "用户规则注入"),
    };
    // 追加语义（save_rules 是整档替换——直接写会吞掉先前种子）。
    let mut rules = nemesis_events::load_rules(rules_path)
        .expect("load for seed")
        .rules;
    rules.push(rule);
    nemesis_events::save_rules(rules_path, &rules).expect("seed rule");
}

// ── add：结构护栏 ───────────────────────────────────────────────────

#[tokio::test]
async fn add_fs_success_generates_agent_id_and_binds_session() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    // 监视目标必须已存在——先建目录。
    let watch_root = ws.join("logs");
    std::fs::create_dir_all(&watch_root).expect("watch root");
    let tool = make_tool(
        rules_path.clone(),
        records_dir,
        ws,
        Arc::new(EstopState::new()),
    );

    let out = add_fs(&tool, "logs", SESSION_KEY)
        .await
        .expect("add fs should succeed");
    assert!(out.contains("已创建 fs 事件规则 agent-"), "receipt: {out}");

    let loaded = nemesis_events::load_rules(&rules_path).expect("reload");
    assert_eq!(loaded.rules.len(), 1);
    let r = &loaded.rules[0];
    assert!(r.id.starts_with("agent-"), "host-generated id: {}", r.id);
    // 结构自会话：宿主覆写 session_key。
    assert_eq!(r.deliver.session_key, SESSION_KEY);
    // 路径已 canonicalize 成绝对路径。
    assert!(
        r.watch.path.is_absolute(),
        "canonical path: {:?}",
        r.watch.path
    );
}

#[tokio::test]
async fn add_fs_rejects_parent_dir_component() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    std::fs::create_dir_all(ws.join("logs")).expect("dir");
    let tool = make_tool(rules_path, records_dir, ws, Arc::new(EstopState::new()));
    let err = add_fs(&tool, "logs/../logs", SESSION_KEY)
        .await
        .expect_err("`..` must be rejected");
    assert!(err.contains(".."), "err: {err}");
}

#[tokio::test]
async fn add_fs_rejects_outside_workspace() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    // workspace 外的真实存在路径。
    let outside = std::env::temp_dir().join("events-tool-outside-probe");
    std::fs::create_dir_all(&outside).expect("outside dir");
    let tool = make_tool(rules_path, records_dir, ws, Arc::new(EstopState::new()));
    let err = add_fs(&tool, outside.to_string_lossy().as_ref(), SESSION_KEY)
        .await
        .expect_err("outside path must be rejected");
    assert!(err.contains("workspace 子树"), "err: {err}");
}

#[tokio::test]
async fn add_fs_rejects_missing_target() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    let tool = make_tool(rules_path, records_dir, ws, Arc::new(EstopState::new()));
    let err = add_fs(&tool, "no-such-dir-xyz", SESSION_KEY)
        .await
        .expect_err("missing target must be rejected");
    assert!(err.contains("不存在"), "err: {err}");
}

#[tokio::test]
async fn add_rejects_sys_kind() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    let tool = make_tool(rules_path, records_dir, ws, Arc::new(EstopState::new()));
    let args = serde_json::json!({
        "action": "add", "kind": "sys", "prompt": "x",
        "sys": {"metric": "cpu", "cmp": ">", "threshold": 90.0},
    });
    let err = tool
        .execute(&args.to_string(), &ctx(SESSION_KEY))
        .await
        .expect_err("sys kind must be refused");
    assert!(err.contains("白名单"), "err: {err}");
}

#[tokio::test]
async fn add_rejects_low_cooldown_and_zero_hourly() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    std::fs::create_dir_all(ws.join("logs")).expect("dir");
    let tool = make_tool(rules_path, records_dir, ws, Arc::new(EstopState::new()));

    let low = serde_json::json!({
        "action": "add", "kind": "fs", "path": "logs",
        "prompt": "x", "cooldown_secs": 10,
    });
    let err = tool
        .execute(&low.to_string(), &ctx(SESSION_KEY))
        .await
        .expect_err("cooldown 10 must be rejected");
    assert!(err.contains("30s"), "err: {err}");

    let zero = serde_json::json!({
        "action": "add", "kind": "fs", "path": "logs",
        "prompt": "x", "max_per_hour": 0,
    });
    let err = tool
        .execute(&zero.to_string(), &ctx(SESSION_KEY))
        .await
        .expect_err("max_per_hour 0 must be rejected");
    assert!(err.contains("无界"), "err: {err}");
}

#[tokio::test]
async fn add_rejects_max_per_hour_beyond_u32_domain() {
    // BUG-20261227-063：裸 as u32 会把 2^32+k 回绕成 k 悄悄过闸——超域必须 loud 拒绝。
    let (_d, rules_path, records_dir, ws) = temp_ws();
    std::fs::create_dir_all(ws.join("logs")).expect("dir");
    let tool = make_tool(rules_path, records_dir, ws, Arc::new(EstopState::new()));
    let wrap = serde_json::json!({
        "action": "add", "kind": "fs", "path": "logs",
        "prompt": "x", "max_per_hour": 4_294_967_301u64,
    });
    let err = tool
        .execute(&wrap.to_string(), &ctx(SESSION_KEY))
        .await
        .expect_err("max_per_hour beyond u32 must be rejected");
    assert!(err.contains("u32 域"), "err: {err}");
}

#[test]
fn agent_max_per_hour_boundary_shapes() {
    // u32::MAX 恰在域内（先验域不误伤合法上界）；缺键 None；负数走 as_u64
    // 不命中（serde_json 负数 as_u64=None → None 缺省语义，与裸 as 形态分叉）。
    let v = serde_json::json!({ "max_per_hour": u32::MAX as u64 });
    assert_eq!(agent_max_per_hour(&v).unwrap(), Some(u32::MAX));
    assert_eq!(agent_max_per_hour(&serde_json::json!({})).unwrap(), None);
    assert_eq!(
        agent_max_per_hour(&serde_json::json!({ "max_per_hour": -1i64 })).unwrap(),
        None
    );
}

#[tokio::test]
async fn add_webhook_generates_host_token_in_receipt() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    let tool = make_tool(
        rules_path.clone(),
        records_dir,
        ws,
        Arc::new(EstopState::new()),
    );
    let args = serde_json::json!({
        "action": "add", "kind": "webhook", "prompt": "[事件:webhook] {payload}",
    });
    let out = tool
        .execute(&args.to_string(), &ctx(SESSION_KEY))
        .await
        .expect("webhook add should succeed");
    // 回执带完整回调 URL + token（token 即外部调用方凭据）。
    assert!(
        out.contains("http://127.0.0.1:49000/api/events/webhook/"),
        "receipt: {out}"
    );
    let loaded = nemesis_events::load_rules(&rules_path).expect("reload");
    let token = loaded.rules[0]
        .watch
        .token
        .as_deref()
        .expect("host-generated token");
    assert_eq!(token.len(), 32, "16 bytes = 32 hex chars");
    assert!(
        token.chars().all(|c| c.is_ascii_hexdigit()),
        "hex only: {token}"
    );
}

#[tokio::test]
async fn add_proc_rejects_unowned_job() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    let tool = make_tool(rules_path, records_dir, ws, Arc::new(EstopState::new()));
    let args = serde_json::json!({
        "action": "add", "kind": "proc", "job_id": 999999,
        "pattern": "ERROR", "prompt": "[事件:proc] {line}",
    });
    let err = tool
        .execute(&args.to_string(), &ctx(SESSION_KEY))
        .await
        .expect_err("unowned job must be rejected");
    assert!(err.contains("不是本会话发起"), "err: {err}");
}

// proc 归属正路径：真实后台作业 + start_with_origin 打上本会话 origin。
#[cfg(windows)]
#[tokio::test]
async fn add_proc_accepts_session_owned_job() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    let estop = Arc::new(EstopState::new());
    let registry = Arc::new(nemesis_agent::BackgroundProcessRegistry::new());
    let tool = EventsTool::new(
        rules_path.clone(),
        records_dir,
        ws.clone(),
        estop,
        Arc::clone(&registry),
        None,
    );
    let origin = Some(nemesis_agent::background_registry::JobOrigin {
        channel: "web".to_string(),
        chat_id: "chat-1".to_string(),
        session_key: SESSION_KEY.to_string(),
    });
    let row = registry
        .start_with_origin(
            "ping -n 3 127.0.0.1",
            ws.to_string_lossy().as_ref(),
            false,
            origin,
            None,
            Arc::new(Vec::new()),
        )
        .await
        .expect("spawn background job");
    let job_id = row
        .get("job_id")
        .and_then(|v| v.as_u64())
        .expect("job_id in row");
    let args = serde_json::json!({
        "action": "add", "kind": "proc", "job_id": job_id,
        "pattern": "Reply", "prompt": "[事件:proc] {line}",
    });
    let out = tool
        .execute(&args.to_string(), &ctx(SESSION_KEY))
        .await
        .expect("session-owned job should be accepted");
    assert!(
        out.contains("已创建 proc 事件规则 agent-"),
        "receipt: {out}"
    );
}

#[tokio::test]
async fn add_invalid_content_pattern_rejected_via_validate() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    std::fs::create_dir_all(ws.join("logs")).expect("dir");
    let tool = make_tool(
        rules_path.clone(),
        records_dir,
        ws,
        Arc::new(EstopState::new()),
    );
    let args = serde_json::json!({
        "action": "add", "kind": "fs", "path": "logs",
        "content_pattern": "([", "prompt": "x",
    });
    let err = tool
        .execute(&args.to_string(), &ctx(SESSION_KEY))
        .await
        .expect_err("invalid regex must be rejected");
    assert!(err.contains("未过校验"), "err: {err}");
    // 文件里不能留下被剔除的规则。
    let loaded = nemesis_events::load_rules(&rules_path).expect("reload");
    assert!(loaded.rules.is_empty(), "no rule persisted");
}

#[tokio::test]
async fn add_enforces_agent_rules_cap() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    // 种满 50 条 agent 规则（合法最小集 webhook 形态）。
    let mut seeded = Vec::new();
    for i in 0..MAX_AGENT_RULES {
        seeded.push(EventRule {
            id: format!("agent-{i:08x}"),
            watch: WatchSpec {
                kind: "webhook".to_string(),
                token: Some(format!("tok{i:032x}")),
                ..WatchSpec::default()
            },
            deliver: deliver_for(SESSION_KEY, "x"),
        });
    }
    nemesis_events::save_rules(&rules_path, &seeded).expect("seed cap");
    // 监视目标必须合法存在——总闸在 kind 分派（路径裁决）之后。
    std::fs::create_dir_all(ws.join("logs")).expect("dir");
    let tool = make_tool(
        rules_path.clone(),
        records_dir,
        ws,
        Arc::new(EstopState::new()),
    );
    let err = add_fs(&tool, "logs", SESSION_KEY)
        .await
        .expect_err("cap must be enforced");
    assert!(err.contains("50"), "err: {err}");
}

#[tokio::test]
async fn add_preserves_existing_user_rules() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    std::fs::create_dir_all(ws.join("logs")).expect("dir");
    seed_user_rule(&rules_path, "ci-hook", "user-token-abcd", SESSION_KEY);
    let tool = make_tool(
        rules_path.clone(),
        records_dir,
        ws,
        Arc::new(EstopState::new()),
    );
    add_fs(&tool, "logs", SESSION_KEY).await.expect("add");
    let loaded = nemesis_events::load_rules(&rules_path).expect("reload");
    assert_eq!(loaded.rules.len(), 2, "user rule preserved");
    assert!(loaded.rules.iter().any(|r| r.id == "ci-hook"));
}

// ── estop 冻结 ──────────────────────────────────────────────────────

#[tokio::test]
async fn estop_freezes_add_and_delete_but_not_list() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    std::fs::create_dir_all(ws.join("logs")).expect("dir");
    let estop = Arc::new(EstopState::new());
    estop.trigger();
    let tool = make_tool(rules_path.clone(), records_dir, ws, Arc::clone(&estop));

    let err = add_fs(&tool, "logs", SESSION_KEY)
        .await
        .expect_err("add must be frozen under estop");
    assert!(err.contains("急停"), "err: {err}");

    let del = serde_json::json!({"action": "delete", "rule_id": "agent-anything"});
    let err = tool
        .execute(&del.to_string(), &ctx(SESSION_KEY))
        .await
        .expect_err("delete must be frozen under estop");
    assert!(err.contains("急停"), "err: {err}");

    let out = tool
        .execute(r#"{"action":"list"}"#, &ctx(SESSION_KEY))
        .await
        .expect("read-only list passes under estop");
    assert!(out.contains("rules"), "out: {out}");
}

// ── delete：创建者二分（双保险三分支）────────────────────────────────

#[tokio::test]
async fn delete_rejects_user_rule() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    seed_user_rule(&rules_path, "ci-hook", "user-token-abcd", SESSION_KEY);
    let tool = make_tool(
        rules_path.clone(),
        records_dir,
        ws,
        Arc::new(EstopState::new()),
    );
    let del = serde_json::json!({"action": "delete", "rule_id": "ci-hook"});
    let err = tool
        .execute(&del.to_string(), &ctx(SESSION_KEY))
        .await
        .expect_err("user rule must be refused");
    assert!(err.contains("用户创建"), "err: {err}");
    // 未删。
    let loaded = nemesis_events::load_rules(&rules_path).expect("reload");
    assert_eq!(loaded.rules.len(), 1);
}

#[tokio::test]
async fn delete_rejects_other_session_agent_rule() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    // 他会话创建的 agent 规则（前缀对、session 不匹配）。
    seed_user_rule(&rules_path, "agent-deadbeef", "other-token", OTHER_SESSION);
    let tool = make_tool(
        rules_path.clone(),
        records_dir,
        ws,
        Arc::new(EstopState::new()),
    );
    let del = serde_json::json!({"action": "delete", "rule_id": "agent-deadbeef"});
    let err = tool
        .execute(&del.to_string(), &ctx(SESSION_KEY))
        .await
        .expect_err("other-session rule must be refused");
    assert!(err.contains("不是本会话创建"), "err: {err}");
    let loaded = nemesis_events::load_rules(&rules_path).expect("reload");
    assert_eq!(loaded.rules.len(), 1);
}

#[tokio::test]
async fn delete_own_rule_succeeds_and_keeps_records() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    seed_user_rule(&rules_path, "agent-cafebabe", "own-token", SESSION_KEY);
    // 删除前留一条记录（删除不动记录账本）。
    let rec = make_record(
        "agent-cafebabe",
        1,
        1000,
        nemesis_events::GateResult::Delivered,
    );
    std::fs::create_dir_all(nemesis_events::rule_record_dir(
        &records_dir,
        "agent-cafebabe",
    ))
    .expect("record dir");
    std::fs::write(
        nemesis_events::rule_record_dir(&records_dir, "agent-cafebabe").join("1000_1.json"),
        serde_json::to_vec(&rec).expect("serialize"),
    )
    .expect("write record");

    let tool = make_tool(
        rules_path.clone(),
        records_dir.clone(),
        ws,
        Arc::new(EstopState::new()),
    );
    let del = serde_json::json!({"action": "delete", "rule_id": "agent-cafebabe"});
    let out = tool
        .execute(&del.to_string(), &ctx(SESSION_KEY))
        .await
        .expect("own rule should delete");
    assert!(out.contains("已删除"), "out: {out}");
    assert!(out.contains("保留"), "records-preserved note: {out}");
    let loaded = nemesis_events::load_rules(&rules_path).expect("reload");
    assert!(loaded.rules.is_empty());
    // 记录仍在（history 仍可回查）。
    let recs = nemesis_events::read_rule_records(&records_dir, "agent-cafebabe", 10);
    assert_eq!(recs.len(), 1);
}

// ── list：会话隔离 ──────────────────────────────────────────────────

#[tokio::test]
async fn list_shows_only_session_owned_agent_rules() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    std::fs::create_dir_all(ws.join("logs")).expect("dir");
    seed_user_rule(&rules_path, "ci-hook", "user-token-abcd", SESSION_KEY);
    seed_user_rule(&rules_path, "agent-11111111", "other-token", OTHER_SESSION);
    let tool = make_tool(rules_path, records_dir, ws, Arc::new(EstopState::new()));
    add_fs(&tool, "logs", SESSION_KEY).await.expect("add");

    let out = tool
        .execute(r#"{"action":"list"}"#, &ctx(SESSION_KEY))
        .await
        .expect("list");
    let v: serde_json::Value = serde_json::from_str(&out).expect("json");
    let rules = v["rules"].as_array().expect("rules array");
    assert_eq!(rules.len(), 1, "only own agent rule: {out}");
    assert_eq!(rules[0]["kind"], "fs");
    assert_eq!(rules[0]["flushes_retained"], 0);
}

// ── history：记录回查 + 读面二分 ─────────────────────────────────────

#[tokio::test]
async fn history_returns_session_records_latest_first() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    let rule_id = "agent-1234abcd";
    seed_user_rule(&rules_path, rule_id, "own-token", SESSION_KEY);
    // 两条记录：delivered（新）+ dropped_cooldown（旧）。
    for (ts, seq, gate) in [
        (2000u64, 1u64, nemesis_events::GateResult::DroppedCooldown),
        (3000u64, 1u64, nemesis_events::GateResult::Delivered),
    ] {
        let rec = make_record(rule_id, seq, ts, gate);
        let dir = nemesis_events::rule_record_dir(&records_dir, rule_id);
        std::fs::create_dir_all(&dir).expect("record dir");
        std::fs::write(
            dir.join(format!("{ts}_{seq}.json")),
            serde_json::to_vec(&rec).expect("ser"),
        )
        .expect("write");
    }
    let tool = make_tool(
        rules_path,
        records_dir.clone(),
        ws,
        Arc::new(EstopState::new()),
    );
    let out = tool
        .execute(r#"{"action":"history"}"#, &ctx(SESSION_KEY))
        .await
        .expect("history");
    let v: serde_json::Value = serde_json::from_str(&out).expect("json");
    let recs = v["records"].as_array().expect("records array");
    assert_eq!(recs.len(), 2, "both records: {out}");
    // 最新在前。
    assert_eq!(recs[0]["ts_ms"], 3000);
    assert_eq!(recs[0]["gate_result"], "delivered");
    assert_eq!(recs[1]["gate_result"], "dropped_cooldown");
    // record_path 指向真实文件。
    let p = PathBuf::from(recs[0]["record_path"].as_str().expect("path"));
    assert!(p.exists(), "record file exists: {}", p.display());
}

#[tokio::test]
async fn history_refuses_user_rule_and_other_session() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    seed_user_rule(&rules_path, "ci-hook", "user-token", SESSION_KEY);
    seed_user_rule(&rules_path, "agent-22222222", "other-token", OTHER_SESSION);
    let tool = make_tool(rules_path, records_dir, ws, Arc::new(EstopState::new()));

    let user = serde_json::json!({"action": "history", "rule_id": "ci-hook"});
    let err = tool
        .execute(&user.to_string(), &ctx(SESSION_KEY))
        .await
        .expect_err("user rule history must be refused");
    assert!(err.contains("用户创建"), "err: {err}");

    let other = serde_json::json!({"action": "history", "rule_id": "agent-22222222"});
    let err = tool
        .execute(&other.to_string(), &ctx(SESSION_KEY))
        .await
        .expect_err("other-session history must be refused");
    assert!(err.contains("不是本会话创建"), "err: {err}");

    let missing = serde_json::json!({"action": "history", "rule_id": "agent-99999999"});
    let err = tool
        .execute(&missing.to_string(), &ctx(SESSION_KEY))
        .await
        .expect_err("missing rule history must be refused");
    assert!(err.contains("不存在"), "err: {err}");
}

#[tokio::test]
async fn history_empty_state_distinguishes_no_rules_vs_no_records() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    let tool = make_tool(
        rules_path.clone(),
        records_dir.clone(),
        ws.clone(),
        Arc::new(EstopState::new()),
    );

    // 无规则形态。
    let out = tool
        .execute(r#"{"action":"history"}"#, &ctx(SESSION_KEY))
        .await
        .expect("history empty");
    assert!(out.contains("还没有"), "out: {out}");

    // 有规则无记录形态。
    std::fs::create_dir_all(ws.join("logs")).expect("dir");
    add_fs(&tool, "logs", SESSION_KEY).await.expect("add");
    let out = tool
        .execute(r#"{"action":"history"}"#, &ctx(SESSION_KEY))
        .await
        .expect("history with rule");
    let v: serde_json::Value = serde_json::from_str(&out).expect("json");
    assert!(v["records"].as_array().expect("records").is_empty());
    assert!(v["note"].as_str().expect("note").contains("暂无触发记录"));
}

// ── BUG-20261212-040：raw RMW 坏规则保盘 ─────────────────────────────

/// 种一条「解析合法、校验剔除」的坏规则（session_key 非 preset 形态）。
fn seed_broken_rule(rules_path: &Path, id: &str) {
    let rule = EventRule {
        id: id.to_string(),
        watch: WatchSpec {
            kind: "webhook".to_string(),
            token: Some("tok".to_string()),
            ..WatchSpec::default()
        },
        deliver: deliver_for("bare-session-id", "坏规则模板"),
    };
    let rules = vec![rule];
    nemesis_events::save_rules(rules_path, &rules).expect("seed broken rule");
}

#[tokio::test]
async fn add_preserves_invalid_sibling_rule() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    std::fs::create_dir_all(ws.join("logs")).expect("watch root");
    seed_broken_rule(&rules_path, "user-broken");
    let tool = make_tool(
        rules_path.clone(),
        records_dir,
        ws,
        Arc::new(EstopState::new()),
    );
    let out = add_fs(&tool, "logs", SESSION_KEY)
        .await
        .expect("add 应成功");
    assert!(out.contains("已创建"), "receipt: {out}");
    // 盘上坏规则必须还在（管理面契约：留盘 + 装载告警，用户自修材料不丢）。
    let raw = nemesis_events::parse_rules(&rules_path).expect("raw reload");
    assert!(
        raw.iter().any(|r| r.id == "user-broken"),
        "坏规则必须保盘，实得 ids={:?}",
        raw.iter().map(|r| r.id.as_str()).collect::<Vec<_>>()
    );
    assert_eq!(raw.len(), 2, "坏规则 + 新 agent 规则");
    // 泵装载面照常剔除坏规则（语义不被破坏）。
    let loaded = nemesis_events::load_rules(&rules_path).expect("load");
    assert_eq!(loaded.rules.len(), 1);
    assert!(!loaded.warnings.is_empty(), "坏规则装载告警在场");
}

#[tokio::test]
async fn delete_preserves_invalid_sibling_rule() {
    let (_d, rules_path, records_dir, ws) = temp_ws();
    seed_broken_rule(&rules_path, "user-broken");
    // 先 add 一条 agent 规则（raw RMW 下坏规则已在盘）。
    std::fs::create_dir_all(ws.join("logs")).expect("watch root");
    let tool = make_tool(
        rules_path.clone(),
        records_dir,
        ws,
        Arc::new(EstopState::new()),
    );
    add_fs(&tool, "logs", SESSION_KEY).await.expect("add");
    let raw_before = nemesis_events::parse_rules(&rules_path).expect("raw");
    let agent_id = raw_before
        .iter()
        .find(|r| r.id.starts_with("agent-"))
        .expect("agent rule")
        .id
        .clone();
    // 删除 agent 规则——坏规则必须原样保盘。
    let del = serde_json::json!({"action": "delete", "rule_id": agent_id});
    tool.execute(&del.to_string(), &ctx(SESSION_KEY))
        .await
        .expect("delete 应成功");
    let raw_after = nemesis_events::parse_rules(&rules_path).expect("raw reload");
    assert_eq!(raw_after.len(), 1, "只剩坏规则");
    assert_eq!(raw_after[0].id, "user-broken", "坏规则保盘");
}
