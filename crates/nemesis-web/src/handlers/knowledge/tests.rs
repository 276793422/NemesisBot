//! `knowledge.get/set` handler 测试 — resolve_scope 三分路由 + 读写冒烟。
//!
//! 三分顺序（与 `resolve_session_loop` 同款判定，键空间不相交）：agents
//! 纯字符串解析在先 → projects bridge 项目臂（镜像记录缺位诚实报错 /
//! 在场落镜像 home 域配置，2026-12-01 项目臂）→ 主槽 workspace config
//! 兜底。bridge 是进程级共享槽——触碰它的用例持 BRIDGE_TEST_LOCK 串行
//! + assert 前先摘桥（fs/tests.rs 同款纪律）。

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::handlers::knowledge::KnowledgeHandler;
use crate::handlers::projects::{
    BRIDGE_TEST_LOCK, ProjectInfo, ProjectsBridge, set_projects_bridge_for_test,
};
use crate::session::SessionManager;
use crate::ws_router::ModuleHandler;
use crate::ws_router::RequestContext;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_ctx(ws_dir: &std::path::Path) -> RequestContext {
    let ws = ws_dir.to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.clone()),
        home: Some(ws.clone()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("m".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: None,
        memory_manager: None,
        forge: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster: None,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        #[cfg(feature = "workflow")]
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: std::sync::Arc::new(()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    });
    RequestContext {
        session_id: "s".to_string(),
        chat_id: "c".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

// resolve_scope 三分路由

#[test]
fn resolve_scope_main_when_no_session() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    let (scope, path, _ws) = resolve_scope(&ctx, None, None).unwrap();
    assert_eq!(scope, "main");
    assert_eq!(
        path,
        dir.path().join("config").join("config.knowledge.json")
    );
}

#[test]
fn resolve_scope_main_when_empty_or_plain_session() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    // 空串与普通会话键（无 agents: 前缀、无 bridge 归属）都落主槽。
    for sid in ["", "agent:main:session:abc"] {
        let (scope, _, _) = resolve_scope(&ctx, None, Some(sid)).unwrap();
        assert_eq!(scope, "main", "session_id={sid:?} 应落主槽");
    }
}

#[test]
fn resolve_scope_agent_arm() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    let (scope, path, _ws) = resolve_scope(&ctx, None, Some("agents:alpha:session:s1")).unwrap();
    assert_eq!(scope, "agent");
    // 实体段布局（2026-11-30 收口）：agents/agent/<id>/home/config。
    assert_eq!(
        path,
        dir.path()
            .join("agents")
            .join("agent")
            .join("alpha")
            .join("home")
            .join("config")
            .join("config.knowledge.json")
    );
}

#[test]
fn resolve_scope_workspace_missing_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = make_ctx(dir.path());
    ctx.workspace = None;
    let err = resolve_scope(&ctx, None, None).unwrap_err();
    assert!(err.contains("workspace not available"));
}

/// 哨兵归属桥：只命中 `__kb_sentinel__` 会话键，其余全 None。
/// `knowledge_config_path` 默认 None（镜像记录缺位形态）。
struct OwnerBridge;

impl ProjectsBridge for OwnerBridge {
    fn list(&self) -> Vec<ProjectInfo> {
        vec![]
    }
    fn create(&self, _name: &str, _path: &str) -> Result<ProjectInfo, String> {
        Err("noop".to_string())
    }
    fn remove(&self, _id: &str) -> Result<ProjectInfo, String> {
        Err("noop".to_string())
    }
    fn rename(&self, _id: &str, _n: &str) -> Result<ProjectInfo, String> {
        Err("noop".to_string())
    }
    fn set_trust(&self, _id: &str, _t: bool) -> Result<ProjectInfo, String> {
        Err("noop".to_string())
    }
    fn add_dir(&self, _id: &str, _d: &str) -> Result<ProjectInfo, String> {
        Err("noop".to_string())
    }
    fn remove_dir(&self, _id: &str, _d: &str) -> Result<ProjectInfo, String> {
        Err("noop".to_string())
    }
    fn owner_of(&self, s: &str) -> Result<Option<String>, String> {
        Ok((s == "agent:main:session:__kb_sentinel__").then(|| "p-kb".to_string()))
    }
    fn loop_for_session(&self, _id: &str) -> Option<Arc<nemesis_agent::r#loop::AgentLoop>> {
        None
    }
    fn project_path(&self, _id: &str) -> Option<std::path::PathBuf> {
        None
    }
    fn bind_session(&self, _s: &str, _id: &str) -> Result<(), String> {
        Err("noop".to_string())
    }
    fn forget_session(&self, _s: &str) {}
}

/// 项目臂正向桥：归属命中 + 镜像 home 域配置路径在场（2026-12-01 项目臂）。
struct ProjectKbBridge {
    config_path: std::path::PathBuf,
}

impl ProjectsBridge for ProjectKbBridge {
    fn list(&self) -> Vec<ProjectInfo> {
        vec![]
    }
    fn create(&self, _name: &str, _path: &str) -> Result<ProjectInfo, String> {
        Err("noop".to_string())
    }
    fn remove(&self, _id: &str) -> Result<ProjectInfo, String> {
        Err("noop".to_string())
    }
    fn rename(&self, _id: &str, _n: &str) -> Result<ProjectInfo, String> {
        Err("noop".to_string())
    }
    fn set_trust(&self, _id: &str, _t: bool) -> Result<ProjectInfo, String> {
        Err("noop".to_string())
    }
    fn add_dir(&self, _id: &str, _d: &str) -> Result<ProjectInfo, String> {
        Err("noop".to_string())
    }
    fn remove_dir(&self, _id: &str, _d: &str) -> Result<ProjectInfo, String> {
        Err("noop".to_string())
    }
    fn owner_of(&self, s: &str) -> Result<Option<String>, String> {
        Ok((s == "agent:main:session:__kb_sentinel__").then(|| "p-kb".to_string()))
    }
    fn loop_for_session(&self, _id: &str) -> Option<Arc<nemesis_agent::r#loop::AgentLoop>> {
        None
    }
    fn project_path(&self, _id: &str) -> Option<std::path::PathBuf> {
        None
    }
    fn bind_session(&self, _s: &str, _id: &str) -> Result<(), String> {
        Err("noop".to_string())
    }
    fn forget_session(&self, _s: &str) {}
    fn knowledge_config_path(&self, _project_id: &str) -> Option<std::path::PathBuf> {
        Some(self.config_path.clone())
    }
}

/// 项目臂（2026-12-01）：归属命中 + 镜像记录缺位 = 诚实报错（不静默
/// 落主槽——写错配置文件比报错更糟）。
#[test]
fn resolve_scope_project_arm_missing_mirror_record_errors() {
    let _serial = BRIDGE_TEST_LOCK.lock();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    // 未注册 bridge：哨兵键也落主槽（三分第 2 臂不命中）。
    let (scope, _, _) =
        resolve_scope(&ctx, None, Some("agent:main:session:__kb_sentinel__")).unwrap();
    assert_eq!(scope, "main");
    // 注册 bridge：哨兵键命中项目归属；镜像记录缺位（默认 None 实现）
    // → 诚实报错。
    set_projects_bridge_for_test(Some(Arc::new(OwnerBridge)));
    let result = resolve_scope(&ctx, None, Some("agent:main:session:__kb_sentinel__"));
    // assert 前先摘桥（进程级共享槽——即使 assert 失败也不污染兄弟测试）。
    set_projects_bridge_for_test(None);
    let err = result.unwrap_err();
    assert!(err.contains("镜像记录缺位"), "实际错误：{err}");
}

/// 项目臂正向（2026-12-01）：镜像记录在场 → scope="project" + 镜像 home
/// 域配置路径原样回传（bridge 实现侧已与装配侧 from_project 同源派生，
/// 本层只验路由与透传）。
#[test]
fn resolve_scope_project_arm_resolves_mirror_home_config() {
    let _serial = BRIDGE_TEST_LOCK.lock();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    let config_path = dir
        .path()
        .join("agents")
        .join("project-home")
        .join("config")
        .join("config.knowledge.json");
    set_projects_bridge_for_test(Some(Arc::new(ProjectKbBridge {
        config_path: config_path.clone(),
    })));
    let result = resolve_scope(&ctx, None, Some("agent:main:session:__kb_sentinel__"));
    set_projects_bridge_for_test(None);
    let (scope, path, _ws) = result.unwrap();
    assert_eq!(scope, "project");
    assert_eq!(path, config_path);
}

/// 裸 sid 线上形态回归锁（2026-12-01 UAT 部署实测抓到）：前端
/// session_id = sessions.list 投影剥前缀后的裸 sid，曾因未归一化两级查找
/// 全 miss 错落主槽。裸 sid 归一化成主域完整 key 后必须同样命中项目臂。
#[test]
fn resolve_scope_bare_session_id_normalized_to_full_key() {
    let _serial = BRIDGE_TEST_LOCK.lock();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    let config_path = dir
        .path()
        .join("agents")
        .join("project-home")
        .join("config")
        .join("config.knowledge.json");
    set_projects_bridge_for_test(Some(Arc::new(ProjectKbBridge {
        config_path: config_path.clone(),
    })));
    // 裸 sid（线上形态，不含 ':'）——归一化后命中项目归属。
    let result = resolve_scope(&ctx, None, Some("__kb_sentinel__"));
    set_projects_bridge_for_test(None);
    let (scope, path, _ws) = result.unwrap();
    assert_eq!(scope, "project", "裸 sid 必须归一化后命中项目臂");
    assert_eq!(path, config_path);
}

// get / set 冒烟（走 handler 全链）

/// 平台中立绝对路径夹具（nemesis-config knowledge 测试同款）：validator 用
/// `Path::is_absolute()`（平台语义——`C:/` 形态在 Linux 无盘符前缀组件 =
/// 相对路径，被诚实拒绝）。BUG-20261128-008 四连红根因 = 夹具硬编码
/// Windows 路径而非产品代码；按平台构造真实绝对路径，不用 cfg 门控
/// （会把 Linux 侧校验覆盖归零）。
fn abs_root(tag: &str) -> String {
    if cfg!(windows) {
        format!("C:/kb_{tag}")
    } else {
        format!("/tmp/kb_{tag}")
    }
}

#[tokio::test]
async fn get_returns_default_config() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    let out = KnowledgeHandler
        .handle_cmd("get", Some(serde_json::json!({ "session_id": "" })), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["scope"], "main");
    assert_eq!(out["config"]["enabled"], false);
    assert_eq!(out["config"]["pairs"], serde_json::json!([]));
    assert!(
        out["config_path"]
            .as_str()
            .unwrap()
            .ends_with("config.knowledge.json")
    );
}

#[tokio::test]
async fn set_roundtrip_and_readback() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    // code_root 必须真实存在（操作性校验 2026-12-07 发现④）：第二 tempdir
    // 做项目目录（系统 temp 天然在 workspace 外，不撞 ↔ workspace 重叠拒）。
    let code_dir = tempfile::tempdir().unwrap();
    let cfg = serde_json::json!({
        "enabled": true,
        "pairs": [{
            "code_root": code_dir.path().to_string_lossy(),
            "info_root": abs_root("proj-a-info"),
            "tiangong_load": "full",
        }],
    });
    let out = KnowledgeHandler
        .handle_cmd(
            "set",
            Some(serde_json::json!({ "session_id": "", "config": cfg })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["saved"], true);

    // 读回一致。
    let back = KnowledgeHandler
        .handle_cmd("get", Some(serde_json::json!({ "session_id": "" })), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(back["config"]["enabled"], true);
    assert_eq!(back["config"]["pairs"].as_array().unwrap().len(), 1);
    assert_eq!(back["config"]["pairs"][0]["tiangong_load"], "full");
    // 配置文件确实落盘。
    assert!(
        dir.path()
            .join("config")
            .join("config.knowledge.json")
            .exists()
    );
}

/// 操作性校验（2026-12-07 发现④）：code_root 不存在（打错字）当场 loud 拒，
/// 不落盘——此前要到生成发车才被 resolve_pair 拒。
#[tokio::test]
async fn set_rejects_nonexistent_code_root() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    let cfg = serde_json::json!({
        "enabled": true,
        "pairs": [{
            "code_root": abs_root("no-such-project"),
            "info_root": abs_root("no-such-project-info"),
        }],
    });
    let err = KnowledgeHandler
        .handle_cmd(
            "set",
            Some(serde_json::json!({ "session_id": "", "config": cfg })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("项目目录不存在或不是目录"), "实际错误：{err}");
    assert!(
        !dir.path()
            .join("config")
            .join("config.knowledge.json")
            .exists()
    );
}

/// 操作性校验：code_root 与主 workspace 重叠（把 bot 主工作区吃进镜像面）
/// loud 拒。
#[tokio::test]
async fn set_rejects_code_root_overlapping_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    // workspace 自身作为 code_root（双向重叠的相等形态）。
    let cfg = serde_json::json!({
        "enabled": true,
        "pairs": [{
            "code_root": dir.path().to_string_lossy(),
            "info_root": abs_root("ws-info"),
        }],
    });
    let err = KnowledgeHandler
        .handle_cmd(
            "set",
            Some(serde_json::json!({ "session_id": "", "config": cfg })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("重叠"), "实际错误：{err}");
}

/// project_id 显式臂（2026-12-07 发现①作用域错配）：天工页按项目登记——
/// 显式 project_id 直达项目镜像 home 域配置，不经 session 归属推导。
#[test]
fn resolve_scope_explicit_project_id_arm() {
    let _serial = BRIDGE_TEST_LOCK.lock();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    let config_path = dir
        .path()
        .join("agents")
        .join("project-home")
        .join("config")
        .join("config.knowledge.json");
    set_projects_bridge_for_test(Some(Arc::new(ProjectKbBridge {
        config_path: config_path.clone(),
    })));
    let result = resolve_scope(&ctx, Some("p-kb"), None);
    set_projects_bridge_for_test(None);
    let (scope, path, _ws) = result.unwrap();
    assert_eq!(scope, "project");
    assert_eq!(path, config_path);
}

/// project_id 显式臂：项目不存在 / 镜像记录缺位 = 诚实报错。
#[test]
fn resolve_scope_explicit_project_id_unknown_errors() {
    let _serial = BRIDGE_TEST_LOCK.lock();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    set_projects_bridge_for_test(Some(Arc::new(OwnerBridge)));
    let result = resolve_scope(&ctx, Some("ghost-project"), None);
    set_projects_bridge_for_test(None);
    let err = result.unwrap_err();
    assert!(err.contains("项目不存在"), "实际错误：{err}");
}

#[tokio::test]
async fn set_rejects_relative_code_root() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    let cfg = serde_json::json!({
        "enabled": true,
        "pairs": [{
            "code_root": "relative/proj",
            "info_root": abs_root("proj"),
        }],
    });
    let err = KnowledgeHandler
        .handle_cmd(
            "set",
            Some(serde_json::json!({ "session_id": "", "config": cfg })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("绝对路径"), "实际错误：{err}");
    // 拒绝即不落盘。
    assert!(
        !dir.path()
            .join("config")
            .join("config.knowledge.json")
            .exists()
    );
}

#[tokio::test]
async fn unknown_command_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    let err = KnowledgeHandler
        .handle_cmd("delete", None, &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("unknown command: knowledge.delete"));
}

/// 第十一轮横扫（2026-11-27）：恶意 session_key 的 id 段（穿越形态）经
/// nemesis-path 路径层消毒 confine——resolve_scope 产出的 config 路径恒在
/// workspace/agents 内（此前纯字符串解析的 id 直拼 join，配合
/// write_file_atomic 的 create_dir_all 可把 set 写出 workspace）。
#[test]
fn resolve_scope_confines_traversal_agent_id() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(dir.path());
    let (scope, path, _ws) =
        resolve_scope(&ctx, None, Some(r"agents:..\..\evil:session:x")).expect("agent 臂命中");
    assert_eq!(scope, "agent");
    assert!(
        path.starts_with(dir.path().join("agents")),
        "config 路径必须 confine 在 workspace/agents 内: {}",
        path.display()
    );
    // 消毒后无 .. 组件（逐组件核查）。
    let rel = path.strip_prefix(dir.path()).unwrap();
    assert!(
        rel.components()
            .all(|c| matches!(c, std::path::Component::Normal(_))),
        "消毒后不得含穿越组件: {}",
        path.display()
    );
}
