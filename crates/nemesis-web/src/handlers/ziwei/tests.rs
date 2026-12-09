//! `ziwei.*` WSAPI 用例：门关拒绝面 / list·show 只读面 / remove /
//! 未装配诚实报 / `commands()` 清单。

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::RequestContext;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

/// 最小 RequestContext（vm_ws_tests make_ctx 同款；tempdir 同时当
/// workspace 与 home——config.json 由用例按需写入）。
fn make_ctx() -> (RequestContext, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_string_lossy().to_string();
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
        // QUIC 中继句柄与集群解耦后成为 AppState 无条件字段（cfg 只切
        // 类型）；测试夹具恒 None（不装配中继）。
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
    (
        RequestContext {
            session_id: "s".to_string(),
            chat_id: "c".to_string(),
            workspace: Some(ws),
            home: Some(dir.path().to_string_lossy().to_string()),
            state,
            auth_method: crate::session::AuthMethod::default(),
        },
        dir,
    )
}

fn write_config(dir: &tempfile::TempDir, ziwei_enabled: bool) {
    let cfg = serde_json::json!({ "ziwei": { "enabled": ziwei_enabled } });
    std::fs::write(
        dir.path().join("config.json"),
        serde_json::to_string(&cfg).unwrap(),
    )
    .unwrap();
}

async fn call(
    cmd: &str,
    ctx: &RequestContext,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    ZiweiHandler.handle_cmd(cmd, data, ctx).await
}

/// 门关（默认 enabled=false）：全部命令诚实拒绝（验收面）。
#[tokio::test]
async fn gate_closed_rejects_everything() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, false);
    for cmd in ZiweiHandler.commands() {
        let err = call(cmd, &ctx, None).await.unwrap_err();
        assert_eq!(err, GATE_CLOSED_MSG, "命令 {cmd} 应被门关拒绝");
    }
}

/// 连 config.json 都没有（老用户）= 门关，同样拒绝且文案一致。
#[tokio::test]
async fn missing_config_treated_as_closed() {
    let (ctx, _dir) = make_ctx();
    let err = call("list", &ctx, None).await.unwrap_err();
    assert_eq!(err, GATE_CLOSED_MSG);
}

/// 门开：list 只读面（空库 → 空数组）。
#[tokio::test]
async fn gate_open_list_empty() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, true);
    let out = call("list", &ctx, None).await.unwrap().unwrap();
    assert_eq!(out["profiles"].as_array().unwrap().len(), 0);
}

/// 门开：show/remove 走真数据层（入库 → show 三件套 → remove → show NotFound）。
#[tokio::test]
async fn gate_open_show_and_remove() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, true);
    let store = ProfileStore::new(dir.path());
    let p = sample_profile_for_test();
    store.save(&p, None).unwrap();

    let out = call(
        "show",
        &ctx,
        Some(serde_json::json!({ "profile_id": p.profile_id })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["profile"]["profile_id"], p.profile_id.as_str());
    assert!(out["notes"].as_str().unwrap().is_empty());

    // 缺参诚实拒。
    assert!(call("show", &ctx, None).await.is_err());

    let out = call(
        "remove",
        &ctx,
        Some(serde_json::json!({ "profile_id": p.profile_id })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["removed"], p.profile_id.as_str());
    assert!(
        call(
            "show",
            &ctx,
            Some(serde_json::json!({ "profile_id": p.profile_id })),
        )
        .await
        .is_err()
    );
}

/// 门开：运行期/配置期命令未装配 → 诚实报（点出里程碑）。
/// attach/detach/status 已实装；invoke/refresh 已实装
/// （invoke 缺会话管理器=装配面诚实报；refresh 缺钩子=钩子未装配诚实报），
/// 未装配面收窄到 setup.*。
#[tokio::test]
async fn unwired_commands_honest() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, true);
    // invoke 已实装：无全局会话管理器 → 装配面诚实报（非「未实装」）。
    let err = call(
        "invoke",
        &ctx,
        Some(serde_json::json!({ "profile_id": "p", "tool": "t" })),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("未装配") || err.contains("会话"),
        "invoke: {err}"
    );
    // refresh 已实装：钩子未安装（测试进程无 gateway）→ 钩子面诚实报。
    let err = call("refresh", &ctx, None).await.unwrap_err();
    assert!(err.contains("钩子未装配"), "refresh: {err}");
    // attach/detach 已实装：缺参走参数校验诚实拒（不再报未装配）
    for cmd in ["attach", "detach"] {
        let err = call(cmd, &ctx, None).await.unwrap_err();
        assert!(!err.contains("未装配"), "{cmd}: {err}");
    }
    // setup.* 已实装：缺参/无向导走参数与状态校验诚实拒（不再报未装配）。
    // select_target 在 windows 测试进程可能真去选 pid=1 → 期待任意诚实错误。
    for cmd in [
        "setup.select_target",
        "setup.snapshot",
        "setup.analyze",
        "setup.diff_window",
        "setup.candidates",
        "setup.annotate",
        "setup.define_struct",
        "setup.commit",
    ] {
        let err = call(cmd, &ctx, None).await.unwrap_err();
        assert!(!err.contains("unknown command"), "{cmd}: {err}");
        assert!(!err.contains("未装配"), "{cmd}: {err}");
    }
    // 无向导时，文件面步骤诚实报"无活跃配置向导"（annotate 缺 data 先报缺参）。
    let err = call("setup.commit", &ctx, None).await.unwrap_err();
    assert!(
        err.contains("无活跃配置向导") || err.contains("未收尾"),
        "commit: {err}"
    );
}

/// 门开：status 返回 enabled + 引擎探测面。
#[tokio::test]
async fn gate_open_status() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, true);
    let out = call("status", &ctx, None).await.unwrap().unwrap();
    assert_eq!(out["enabled"], true);
    assert_eq!(out["setup_engine"]["disasm_archs"][0], "x64");
}

/// 命令清单与注册表口径一致（drift 纠偏）。
#[test]
fn l1_command_list_complete() {
    let expected = [
        "list",
        "show",
        "attach",
        "detach",
        "invoke",
        "resolve",
        "status",
        "remove",
        "refresh",
        "verify",
        "recover",
        "recover_confirm",
        "setup.select_target",
        "setup.snapshot",
        "setup.analyze",
        "setup.diff_window",
        "setup.candidates",
        "setup.annotate",
        "setup.define_struct",
        "setup.define_tool",
        "setup.commit",
        "setup.abort",
        "setup.status",
    ];
    assert_eq!(ZiweiHandler.commands(), expected);
}

fn sample_profile_for_test() -> nemesis_ziwei::profile::Profile {
    let mut vr = std::collections::BTreeMap::new();
    vr.insert("ProductName".to_string(), "DataMon".to_string());
    nemesis_ziwei::profile::Profile {
        schema_version: 1,
        profile_id: "zw-pro-test0001".to_string(),
        name: "测试靶标-导出".to_string(),
        created_at: chrono::Utc::now(),
        last_verified_at: chrono::Utc::now(),
        status: nemesis_ziwei::profile::ProfileStatus::Active,
        target: nemesis_ziwei::profile::TargetFingerprint {
            exe_name: "DataMon.exe".to_string(),
            exe_path_hint: None,
            machine: nemesis_ziwei::profile::Machine::X64,
            file_sha256: None,
            version_resource: vr,
            verify_policy: nemesis_ziwei::profile::VerifyPolicy::HashOrVersion,
        },
        attach: Default::default(),
        functions: vec![],
        data_structures: vec![],
        tools: vec![],
        verification: nemesis_ziwei::profile::Verification {
            on_attach: vec!["file_sha256".to_string()],
            stale_action: None,
        },
    }
}

/// 急停活性闸（同族board EST-01/02 派发族 estop 闸）：estop 生效中
/// attach/invoke/resolve（注入/远程调用/活体扫描）一律拒绝；本地面（list）
/// 照常；释放后恢复（闸只认 engaged 实态，不做一次性锁）。背景：紫微的
/// estop 卸载只在触发上升沿跑一次——不闸 attach 的话，estop 期间新建的
/// 会话永不被卸载。
#[tokio::test]
async fn estop_engaged_blocks_active_face() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, true);
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    estop.trigger();
    let mut estopped = (*ctx.state).clone();
    estopped.estop = Some(estop.clone());
    let ctx_e = RequestContext {
        session_id: ctx.session_id.clone(),
        chat_id: ctx.chat_id.clone(),
        workspace: ctx.workspace.clone(),
        home: ctx.home.clone(),
        state: Arc::new(estopped),
        auth_method: ctx.auth_method.clone(),
    };
    // 活性三命令：无 data 也必须先撞闸（闸在参数解析前）。
    for cmd in ["attach", "invoke", "resolve"] {
        let err = call(cmd, &ctx_e, None).await.unwrap_err();
        assert!(err.contains("急停"), "命令 {cmd} 应被急停闸拒绝: {err}");
    }
    // 本地面照常（estop 不冻结只读）。
    let out = call("list", &ctx_e, None).await.unwrap().unwrap();
    assert_eq!(out["profiles"].as_array().unwrap().len(), 0);
    // 释放后恢复：attach 走过闸、落到正常参数校验（缺 profile_id）。
    estop.release();
    let err = call("attach", &ctx_e, None).await.unwrap_err();
    assert!(
        !err.contains("急停"),
        "释放后 attach 不应再被急停闸拦截: {err}"
    );
}

// ── setup 三命令漏接回归（前端 ZiweiView 向导调 setup.status /
//    setup.define_tool / setup.setup.abort，handler 此前从未实现——
//    草稿恢复/自定义工具/作废草稿三功能整体失效）──

/// setup.status 无草稿：Ok(None)（响应 null）——前端 wizOpen 以 `st ?? null`
/// 消费为「无未收尾草稿」。
#[tokio::test]
async fn setup_status_no_draft_returns_none() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, true);
    let out = call("setup.status", &ctx, None).await.unwrap();
    assert!(out.is_none(), "无草稿应返回 None，got {out:?}");
}

/// setup.status 磁盘兜底：内存态丢、draft 目录在 → resumed 形态
/// （前端按 st.profile_id 恢复到标注步——钉该契约）。
#[tokio::test]
async fn setup_status_disk_fallback_resumed_shape() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, true);
    let draft_root = dir
        .path()
        .join("ziwei")
        .join("drafts")
        .join("zw-pro-dTEST1");
    std::fs::create_dir_all(&draft_root).unwrap();
    std::fs::write(
        draft_root.join("draft.json"),
        serde_json::to_vec(&sample_profile_for_test()).unwrap(),
    )
    .unwrap();
    let out = call("setup.status", &ctx, None).await.unwrap().unwrap();
    assert_eq!(out["profile_id"], "zw-pro-dTEST1");
    assert_eq!(out["resumed"], true);
}

/// setup.abort 磁盘草稿：aborted 响应契约（前端「✓ 已作废 {aborted}」）
/// + draft 目录清理。
#[tokio::test]
async fn setup_abort_disk_draft_cleans_dir() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, true);
    let draft_root = dir
        .path()
        .join("ziwei")
        .join("drafts")
        .join("zw-pro-dTEST2");
    std::fs::create_dir_all(&draft_root).unwrap();
    std::fs::write(
        draft_root.join("draft.json"),
        serde_json::to_vec(&sample_profile_for_test()).unwrap(),
    )
    .unwrap();
    let out = call("setup.abort", &ctx, None).await.unwrap().unwrap();
    assert_eq!(out["aborted"], "zw-pro-dTEST2");
    assert!(!draft_root.exists(), "draft 目录应被清理");
}

/// setup.abort 无草稿：诚实报「无活跃向导」。
#[tokio::test]
async fn setup_abort_no_draft_errors() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, true);
    let err = call("setup.abort", &ctx, None).await.unwrap_err();
    assert!(err.contains("无活跃向导"), "got: {err}");
}

/// setup.define_tool 无草稿：require_info 诚实报（参数契约由底层解析，
/// handler 臂只负责透传 data 对象）。
#[tokio::test]
async fn setup_define_tool_no_draft_errors() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, true);
    let err = call(
        "setup.define_tool",
        &ctx,
        Some(serde_json::json!({
            "tool_name": "t",
            "description": "d",
            "action": { "primitive": "poll_report", "addr": "struct:X", "mode": "on_change" },
        })),
    )
    .await
    .unwrap_err();
    assert!(err.contains("无活跃配置向导"), "got: {err}");
}

/// BUG-20261204-033：setup.select_target pid 超域诚实 Err（017 修复横向
/// 漏臂——本面裸 `as u32` 曾把 2^32+k 回绕成小值附着错进程）。
#[tokio::test]
async fn setup_select_target_rejects_above_domain_pid() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, true);
    let err = call(
        "setup.select_target",
        &ctx,
        Some(serde_json::json!({ "pid": 4294967297u64 })),
    )
    .await
    .unwrap_err();
    assert!(err.contains("pid 超出有效范围"), "got: {err}");
}

/// BUG-20261209-002：急停生效中必须同时拒绝向导活体三步（select_target/snapshot/diff_window），
/// 并放行离线/降险步（setup.status/setup.abort/detach）。
#[tokio::test]
async fn estop_blocks_active_setup_steps_allows_offline_steps() {
    let (ctx, dir) = make_ctx();
    write_config(&dir, true);
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    estop.trigger();
    let mut estopped = (*ctx.state).clone();
    estopped.estop = Some(estop.clone());
    let ctx_e = RequestContext {
        session_id: ctx.session_id.clone(),
        chat_id: ctx.chat_id.clone(),
        workspace: ctx.workspace.clone(),
        home: ctx.home.clone(),
        state: Arc::new(estopped),
        auth_method: ctx.auth_method.clone(),
    };

    for cmd in ["setup.select_target", "setup.snapshot", "setup.diff_window"] {
        let err = call(cmd, &ctx_e, None).await.unwrap_err();
        assert!(
            err.contains("急停"),
            "活体向导命令 {cmd} 应被急停闸拒绝: {err}"
        );
    }

    // 离线与降险命令不受急停阻拦
    assert!(call("setup.status", &ctx_e, None).await.is_ok());
    let err_abort = call("setup.abort", &ctx_e, None).await.unwrap_err();
    assert!(
        !err_abort.contains("急停"),
        "setup.abort 不应被急停阻拦: {err_abort}"
    );

    // 释放急停后 select_target 恢复进入正常参数校验
    estop.release();
    let err = call(
        "setup.select_target",
        &ctx_e,
        Some(serde_json::json!({ "pid": 4294967297u64 })),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("pid 超出有效范围"),
        "释放后应落回正常校验: {err}"
    );
}
