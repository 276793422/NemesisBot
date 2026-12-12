//! #56 处置联动执行器测试（纯函数面 + episode 效果面）。
//!
//! 效果面断言全部落在**写副作用**上：`config.plugin.wasm.json` 开关位 /
//! `agents.skills_disabled[]` / Cluster 暂停注册表（tempdir 真库）/
//! board 评论条数——不做「内部计数器自证」。episode 重臂的可观测量 =
//! board 评论条数（重臂后下一 episode 首事件会再挂一条）。

use super::*;
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

/// 独立 tempdir（home config.json + workspace）。
struct Fixture {
    _dir: tempfile::TempDir,
    config_path: PathBuf,
    workspace: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join("config.json");
        std::fs::write(
            &config_path,
            serde_json::to_string_pretty(&serde_json::json!({
                "other_root_key": 42,
            }))
            .expect("json"),
        )
        .expect("write config");
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(workspace.join("config")).expect("mkdir workspace/config");
        Self {
            _dir: dir,
            config_path,
            workspace,
        }
    }

    /// 写入 `security.response` 段（其余键保持）。
    fn set_response(&self, response: serde_json::Value) {
        let raw = std::fs::read_to_string(&self.config_path).expect("read config");
        let mut v: serde_json::Value = serde_json::from_str(&raw).expect("parse config");
        v["security"] = serde_json::json!({ "enabled": true, "response": response });
        std::fs::write(
            &self.config_path,
            serde_json::to_string_pretty(&v).expect("json"),
        )
        .expect("write config");
    }

    /// 模拟窗口整体老化（Instant 不可回拨——直接清空窗口条目；on_event
    /// 的 retain/重臂序与真实老化同构：先算 live_groups（空）→ 释放
    /// episode 锁 → 再入窗新事件）。
    fn age_out_window(&self, ex: &ResponseExecutor) {
        ex.state.lock().window.clear();
    }
}

/// 直接构造执行器（不走 install——不碰全局 tap 注册表）。
fn make_executor(fx: &Fixture) -> ResponseExecutor {
    ResponseExecutor {
        config_path: fx.config_path.clone(),
        workspace: fx.workspace.clone(),
        #[cfg(feature = "board")]
        board_store: None,
        #[cfg(feature = "cluster")]
        cluster_slot: Arc::new(OnceLock::new()),
        skills_loader: None,
        security_plugin_slot: Arc::new(OnceLock::new()),
        state: Mutex::new(ResponseState::default()),
    }
}

/// 事件夹具。
fn ev(level: &str, tool_name: &str, target: &str) -> SecurityAlertEvent {
    SecurityAlertEvent {
        kind: "pipeline_intercept".to_string(),
        level: level.to_string(),
        ts_ms: 1,
        session_key: "sess-1".to_string(),
        tool: "read".to_string(),
        summary: "拦截详情".to_string(),
        tool_name: tool_name.to_string(),
        target: target.to_string(),
    }
}

/// 默认配置段：总闸开 + 全动作开 + 阈值/窗口可调。
fn response_cfg(threshold: u32) -> serde_json::Value {
    serde_json::json!({
        "enabled": true,
        "board_comment": true,
        "pause_worker": true,
        "disable_plugin": true,
        "disable_skill": true,
        "high_events_per_window": threshold,
        "window_secs": 300,
    })
}

// ---------------------------------------------------------------------------
// 归因组
// ---------------------------------------------------------------------------

#[test]
fn attribution_group_arms() {
    // plugin.<slug>.<op> → plugin:<slug>（多段取第一段）。
    assert_eq!(
        attribution_group("plugin.translate.exec", ""),
        "plugin:translate"
    );
    assert_eq!(attribution_group("plugin.foo", ""), "plugin:foo");
    // skill_manage / install_skill → skill:<target>。
    assert_eq!(attribution_group("skill_manage", "github"), "skill:github");
    assert_eq!(
        attribution_group("install_skill", "weather"),
        "skill:weather"
    );
    // 其余 → worker。
    assert_eq!(attribution_group("exec", "/tmp/x"), "worker");
    assert_eq!(attribution_group("", ""), "worker");
}

#[test]
fn attribution_group_edges() {
    // `plugin.` 后无 slug（空段）→ 回落 worker（不产 `plugin:` 空组键）。
    assert_eq!(attribution_group("plugin.", ""), "worker");
    assert_eq!(attribution_group("plugin..x", ""), "worker");
    // skill_manage 但 target 空 → 回落 worker（无目标不归因）。
    assert_eq!(attribution_group("skill_manage", ""), "worker");
    // install_skill 同。
    assert_eq!(attribution_group("install_skill", ""), "worker");
}

// ---------------------------------------------------------------------------
// config 读取面
// ---------------------------------------------------------------------------

#[test]
fn read_response_config_normal() {
    let fx = Fixture::new();
    fx.set_response(response_cfg(5));
    let cfg = read_response_config(&fx.config_path).expect("section present");
    assert!(cfg.enabled);
    assert_eq!(cfg.effective_threshold(), 5);
    assert_eq!(cfg.effective_window_secs(), 300);
    assert!(cfg.board_comment && cfg.pause_worker && cfg.disable_plugin && cfg.disable_skill);
}

#[test]
fn read_response_config_missing_section_is_none() {
    let fx = Fixture::new();
    // 无 security 段（缺省形态 = 常态路径）→ None 静默。
    assert!(read_response_config(&fx.config_path).is_none());
}

#[test]
fn read_response_config_broken_json_is_none() {
    let fx = Fixture::new();
    std::fs::write(&fx.config_path, "{ not json").expect("write");
    assert!(read_response_config(&fx.config_path).is_none());
}

#[test]
fn board_comment_enabled_combinations() {
    let fx = Fixture::new();
    // 缺段 = false。
    assert!(!board_comment_enabled(&fx.config_path));
    // 段在但总闸关 = false。
    fx.set_response(serde_json::json!({ "enabled": false, "board_comment": true }));
    assert!(!board_comment_enabled(&fx.config_path));
    // 总闸开 + 旗标开 = true。
    fx.set_response(serde_json::json!({ "enabled": true, "board_comment": true }));
    assert!(board_comment_enabled(&fx.config_path));
    // 总闸开 + 旗标缺省（false）= false。
    fx.set_response(serde_json::json!({ "enabled": true }));
    assert!(!board_comment_enabled(&fx.config_path));
}

// ---------------------------------------------------------------------------
// 文案
// ---------------------------------------------------------------------------

#[test]
fn format_event_comment_carries_anchors() {
    let e = ev("high", "exec", "/etc/passwd");
    let c = format_event_comment(&e);
    assert!(c.contains("🛡"), "前缀");
    assert!(c.contains("pipeline_intercept"), "kind");
    assert!(c.contains("high"), "level");
    assert!(c.contains("exec"), "tool");
    assert!(c.contains("/etc/passwd"), "target");
    assert!(c.contains("sess-1"), "session");
}

#[test]
fn format_pause_comment_and_fallbacks() {
    let payload = serde_json::json!({
        "reason": "窗口 300s 内高危事件 3 起",
        "kind": "pipeline_intercept",
        "level": "high",
        "session_key": "sess-9",
    });
    let c = format_pause_comment("n1", "Node One", &payload);
    assert!(c.contains("n1/Node One"), "双身份");
    assert!(c.contains("窗口 300s 内高危事件 3 起"), "reason");
    assert!(c.contains("sess-9"), "session");
    assert!(c.contains("nodes.resume"), "恢复指引");
    // 缺字段回落（空 payload 不 panic）。
    let c2 = format_pause_comment("n2", "", &serde_json::json!({}));
    assert!(c2.contains("n2/"));
    assert!(c2.contains("高危事件达阈值"), "reason 缺省文案");
}

// ---------------------------------------------------------------------------
// persist_skill_disabled（落盘面）
// ---------------------------------------------------------------------------

#[test]
fn persist_skill_disabled_appends_and_is_idempotent() {
    let fx = Fixture::new();
    persist_skill_disabled(&fx.config_path, "github").expect("first append");
    // 幂等：重复追加不产生重复条目。
    persist_skill_disabled(&fx.config_path, "github").expect("idempotent");
    persist_skill_disabled(&fx.config_path, "weather").expect("second");
    let raw = std::fs::read_to_string(&fx.config_path).expect("read");
    let v: serde_json::Value = serde_json::from_str(&raw).expect("parse");
    let list = v
        .pointer("/agents/skills_disabled")
        .and_then(|x| x.as_array())
        .expect("skills_disabled array");
    assert_eq!(
        list.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>(),
        vec!["github", "weather"],
        "去重保序"
    );
    // 兄弟键不动（raw 单键补丁纪律）。
    assert_eq!(v["other_root_key"], 42);
    // 原子写形态锁（BUG-20261211-002）：落盘后 config 同目录无 .tmp 残留。
    let tmp_left = std::fs::read_dir(fx.config_path.parent().expect("parent"))
        .expect("list config dir")
        .filter_map(|e| e.ok())
        .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
    assert!(!tmp_left, "config.json 落盘残留 .tmp（非原子写形态）");
}

#[test]
fn persist_skill_disabled_creates_agents_section() {
    let fx = Fixture::new();
    // 夹具根无 agents 段——自建。
    let raw = std::fs::read_to_string(&fx.config_path).expect("read");
    assert!(
        serde_json::from_str::<serde_json::Value>(&raw)
            .expect("parse")
            .pointer("/agents")
            .is_none()
    );
    persist_skill_disabled(&fx.config_path, "github").expect("append");
    let raw = std::fs::read_to_string(&fx.config_path).expect("read");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&raw)
            .expect("parse")
            .pointer("/agents/skills_disabled/0")
            .and_then(|x| x.as_str()),
        Some("github")
    );
}

#[test]
fn persist_skill_disabled_rejects_non_array_shape() {
    let fx = Fixture::new();
    let raw = std::fs::read_to_string(&fx.config_path).expect("read");
    let mut v: serde_json::Value = serde_json::from_str(&raw).expect("parse");
    v["agents"] = serde_json::json!({ "skills_disabled": "not-an-array" });
    std::fs::write(&fx.config_path, serde_json::to_string(&v).expect("json")).expect("write");
    assert!(
        persist_skill_disabled(&fx.config_path, "github").is_err(),
        "形态异常 loud 拒绝"
    );
}

// ---------------------------------------------------------------------------
// 执行器效果面
// ---------------------------------------------------------------------------

#[test]
fn executor_disabled_by_default_no_section() {
    let fx = Fixture::new();
    let ex = make_executor(&fx);
    ex.on_event(&ev("critical", "exec", "/x"));
    let st = ex.state.lock();
    assert!(st.window.is_empty(), "缺段 = 事件不入窗");
    assert!(st.triggered.is_empty());
}

#[test]
fn executor_ignores_below_high() {
    let fx = Fixture::new();
    fx.set_response(response_cfg(2));
    let ex = make_executor(&fx);
    ex.on_event(&ev("low", "exec", "/x"));
    ex.on_event(&ev("medium", "exec", "/x"));
    let st = ex.state.lock();
    assert!(st.window.is_empty(), "LOW/MEDIUM 不入窗");
}

// pause episode 效果面依赖 nemesis_cluster（真 Cluster 暂停注册表）——
// {security 无 cluster} 裁剪组合下编译期消失。
#[cfg(feature = "cluster")]
#[test]
fn executor_pause_episode_effect_surface() {
    let fx = Fixture::new();
    fx.set_response(response_cfg(3));
    let ws = tempfile::tempdir().expect("ws tempdir");
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::with_workspace(
        nemesis_cluster::types::ClusterConfig {
            node_id: "node-x".into(),
            node_name: "Node-X".into(),
            ..Default::default()
        },
        ws.path().to_path_buf(),
    ));
    let slot = Arc::new(OnceLock::new());
    let _ = slot.set(cluster.clone());
    let ex = ResponseExecutor {
        cluster_slot: slot,
        ..make_executor(&fx)
    };

    // 前两起：未达阈值 → 不暂停。
    ex.on_event(&ev("high", "exec", "/a"));
    ex.on_event(&ev("high", "exec", "/b"));
    assert!(
        !cluster.is_paused_node("node-x") && !cluster.is_paused_node("Node-X"),
        "未达阈值不暂停"
    );

    // 第三起：节点级 HIGH+ 总数达阈值 → 双身份进暂停注册表 + 持久层落盘。
    ex.on_event(&ev("high", "exec", "/c"));
    assert!(cluster.is_paused_node("node-x"), "node_id 身份");
    assert!(cluster.is_paused_node("Node-X"), "node_name 身份");
    assert!(
        ws.path().join("cluster/paused.json").exists(),
        "paused.json 持久化落盘"
    );

    // episode 锁：后续事件不再重复触发（窗口内不再变化地停在已触发态）。
    ex.on_event(&ev("high", "exec", "/d"));
    assert!(cluster.is_paused_node("node-x"));

    // 手动 resume 后，episode 锁仍在（窗口未老化）——新事件不自动重暂停。
    cluster.resume_worker("node-x");
    cluster.resume_worker("Node-X");
    ex.on_event(&ev("high", "exec", "/e"));
    assert!(
        !cluster.is_paused_node("node-x") && !cluster.is_paused_node("Node-X"),
        "episode 锁内不自动重暂停（恢复唯一入口 = nodes.resume）"
    );
}

#[test]
fn executor_disable_plugin_storm_effect_surface() {
    let fx = Fixture::new();
    fx.set_response(response_cfg(3));
    let ex = make_executor(&fx);

    // 三起 CRITICAL（同插件 slug）→ 开关位落盘 enabled=false。
    for i in 0..3 {
        ex.on_event(&ev("critical", "plugin.badtool.exec", &format!("/f{i}")));
    }
    let switches = nemesis_config::plugin_wasm::switch(&fx.workspace.join("config"), "badtool");
    assert!(!switches.enabled, "config.plugin.wasm.json enabled=false");
    // episode 锁：第 4 起 CRITICAL 不重复动作（无新增副作用可断言——开关位
    // 已是 false 幂等；这里锁状态面自证）。
    ex.on_event(&ev("critical", "plugin.badtool.exec", "/f4"));
    let st = ex.state.lock();
    assert!(st.triggered.contains("plugin:badtool"), "episode 锁在位");
}

#[test]
fn executor_disable_skill_storm_effect_surface() {
    let fx = Fixture::new();
    fx.set_response(response_cfg(3));
    let ws_str = fx.workspace.to_string_lossy().to_string();
    let loader = Arc::new(nemesis_skills::loader::SkillsLoader::new(
        &ws_str, &ws_str, "",
    ));
    let ex = ResponseExecutor {
        skills_loader: Some(loader.clone()),
        ..make_executor(&fx)
    };

    for i in 0..3 {
        ex.on_event(&ev("critical", "skill_manage", "evil-skill"));
        let _ = i;
    }
    assert!(
        loader.disabled_skills().contains(&"evil-skill".to_string()),
        "loader 内存禁用（供给面即时过滤）"
    );
    let raw = std::fs::read_to_string(&fx.config_path).expect("read");
    let disabled: Vec<String> = serde_json::from_str::<serde_json::Value>(&raw)
        .expect("parse")
        .pointer("/agents/skills_disabled")
        .and_then(|x| x.as_array())
        .expect("array")
        .iter()
        .filter_map(|x| x.as_str().map(String::from))
        .collect();
    assert!(
        disabled.contains(&"evil-skill".to_string()),
        "agents.skills_disabled 落盘（重启保持）"
    );
}

#[test]
fn executor_plugin_storm_does_not_touch_skill_and_vice_versa() {
    let fx = Fixture::new();
    fx.set_response(response_cfg(3));
    let ws_str = fx.workspace.to_string_lossy().to_string();
    let loader = Arc::new(nemesis_skills::loader::SkillsLoader::new(
        &ws_str, &ws_str, "",
    ));
    let ex = ResponseExecutor {
        skills_loader: Some(loader.clone()),
        ..make_executor(&fx)
    };
    // CRITICAL 风暴全来自插件 → 技能面零动作。
    for _ in 0..4 {
        ex.on_event(&ev("critical", "plugin.p1.exec", "/x"));
    }
    assert!(loader.disabled_skills().is_empty(), "技能面不动");
    assert!(
        serde_json::from_str::<serde_json::Value>(
            &std::fs::read_to_string(&fx.config_path).expect("read")
        )
        .expect("parse")
        .pointer("/agents/skills_disabled")
        .is_none(),
        "落盘面不动"
    );
}

// ---------------------------------------------------------------------------
// episode 重臂（board 评论条数 = 可观测量）
// ---------------------------------------------------------------------------

#[cfg(feature = "board")]
fn open_board(fx: &Fixture) -> Arc<nemesis_board::store::BoardStore> {
    use nemesis_board::store::BoardStore;
    let db = fx._dir.path().join("board.db");
    Arc::new(BoardStore::open(&db, "NB").expect("board store"))
}

#[cfg(feature = "board")]
fn make_local_in_progress_issue(store: &nemesis_board::store::BoardStore) {
    use nemesis_board::models::{IssueStatus, NewIssue};
    use nemesis_board::{Actor, AssignmentType};
    let issue = store
        .create_issue(NewIssue {
            title: "worker 单".to_string(),
            assignee: Some(AssignmentType::ManagerSelf),
            assignee_id: Some("local".to_string()),
            creator: Actor::system("t"),
            ..Default::default()
        })
        .expect("create");
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &Actor::system("t"))
        .expect("in_progress");
}

#[cfg(feature = "board")]
fn count_comments(store: &nemesis_board::store::BoardStore, issue_id: i64) -> usize {
    // 只数处置执行器自己挂的评论——transition_issue 会落 StatusChange 留痕
    // 评论（todo → in_progress），全量计数把种子评论也数进去（假 2）。
    store
        .list_comments(issue_id)
        .map(|cs| {
            cs.iter()
                .filter(|c| c.author.id == "security_response")
                .count()
        })
        .unwrap_or(0)
}

#[test]
#[cfg(feature = "board")]
fn board_comment_once_per_episode_and_rearm() {
    let fx = Fixture::new();
    fx.set_response(response_cfg(50)); // 阈值调高——pause/plugin/skill 永不触发，只看评论。
    let board = open_board(&fx);
    make_local_in_progress_issue(&board);
    let ex = ResponseExecutor {
        board_store: Some(board.clone()),
        ..make_executor(&fx)
    };

    // Episode 1 首个 HIGH 事件 → 挂一条。
    ex.on_event(&ev("high", "exec", "/a"));
    let issue = board.list_issues(&Default::default()).expect("list")[0].id;
    assert_eq!(count_comments(&board, issue), 1, "episode 首事件挂一条");
    // 同 episode 后续事件不刷屏。
    ex.on_event(&ev("high", "exec", "/b"));
    assert_eq!(count_comments(&board, issue), 1, "episode 锁防刷屏");

    // 窗口老化 → episode 重臂 → 新 episode 首事件再挂一条。
    fx.age_out_window(&ex);
    ex.on_event(&ev("high", "exec", "/c"));
    assert_eq!(
        count_comments(&board, issue),
        2,
        "重臂后新 episode 再挂一条"
    );
}

#[test]
#[cfg(feature = "board")]
fn comment_worker_issues_dedups_dual_identity() {
    use nemesis_board::models::{IssueStatus, NewIssue};
    use nemesis_board::{Actor, AssignmentType};
    let fx = Fixture::new();
    let board = open_board(&fx);
    let issue = board
        .create_issue(NewIssue {
            title: "单".to_string(),
            assignee: Some(AssignmentType::Worker),
            assignee_id: Some("n1".to_string()),
            creator: Actor::system("t"),
            ..Default::default()
        })
        .expect("create");
    board
        .transition_issue(issue.id, IssueStatus::InProgress, &Actor::system("t"))
        .expect("in_progress");

    // 双身份相同（id == name）→ 去重，只挂一条。
    let n = comment_worker_issues(&board, "n1", "n1", "c1");
    assert_eq!(n, 1, "同串双身份去重");
    assert_eq!(count_comments(&board, issue.id), 1);

    // 双身份不同：name 形态的派发单不存在 → 仍只挂一条（filter 未命中）。
    let n = comment_worker_issues(&board, "n1", "Node One", "c2");
    assert_eq!(n, 1);
    assert_eq!(count_comments(&board, issue.id), 2, "第二条评论是新内容");
}

// ---------------------------------------------------------------------------
// RPC handler（pause/resume 通知面）
// ---------------------------------------------------------------------------

#[test]
#[cfg(feature = "cluster")]
fn pause_resume_handlers_registry_effect() {
    let ws = tempfile::tempdir().expect("ws tempdir");
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::with_workspace(
        nemesis_cluster::types::ClusterConfig {
            node_id: "master".into(),
            node_name: "Master".into(),
            ..Default::default()
        },
        ws.path().to_path_buf(),
    ));
    let fx = Fixture::new();
    let pause = build_pause_handler(cluster.clone(), None, fx.config_path.clone());
    let resume = build_resume_handler(cluster.clone());

    // pause 通知：双身份都进注册表。
    let out = pause(serde_json::json!({ "node_id": "n9", "node_name": "Peer Nine" }))
        .expect("handler ok");
    assert_eq!(out["paused"], true);
    assert!(cluster.is_paused_node("n9") && cluster.is_paused_node("Peer Nine"));

    // resume 通知：双身份都摘（resumed=true 任一命中即真）。
    let out = resume(serde_json::json!({ "node_id": "n9", "node_name": "Peer Nine" }))
        .expect("handler ok");
    assert_eq!(out["resumed"], true);
    assert!(
        !cluster.is_paused_node("n9") && !cluster.is_paused_node("Peer Nine"),
        "注册表清空"
    );

    // 缺身份 = loud Err。
    assert!(pause(serde_json::json!({})).is_err());
    assert!(resume(serde_json::json!({})).is_err());
    // resume 未在册节点 = resumed=false（幂等诚实）。
    let out = resume(serde_json::json!({ "node_id": "ghost" })).expect("handler ok");
    assert_eq!(out["resumed"], false);
}
