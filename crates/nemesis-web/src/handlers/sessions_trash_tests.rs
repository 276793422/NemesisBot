//! 会话回收站（2026-10-30）WSAPI handler 层测试：sessions.delete 默认
//! 移入回收站+ `hard:true` 旧硬删除语义 / trash_list /
//! trash_restore（含冲突改名恢复）/ trash_purge / trash_purge_all
//! 四命令守卫与全链。
//!
//! home 单例经 session_bindings::tests 同款 HomeGuard 重定向到 tempdir
//! （test_home::lock_home 可重入锁跨测试串行）——production() 寻址按调用
//! 动态走 default_path_manager()，重定向后全部落 tempdir，零真实目录触碰。
//! 回收站核心语义（move 三件套/清单/孤儿/恢复冲突结构化返回）在
//! nemesis-agent chat_trash 注入测试（trash_tests.rs）已覆盖，这里钉
//! handler 编排面：delete 回执形态 + 四命令的参数契约与串联。

use super::sessions::SessionsHandler;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

struct HomeGuard {
    old: PathBuf,
    _lock: parking_lot::ReentrantMutexGuard<'static, ()>,
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        nemesis_path::default_path_manager().set_home_dir(self.old.clone());
    }
}

/// 重定向单例 home（workspace = `<home>/workspace`，与单例派生规则一致）。
fn isolate(home: &Path) -> HomeGuard {
    let lock = crate::test_home::lock_home();
    let old = nemesis_path::default_path_manager().home_dir();
    nemesis_path::default_path_manager().set_home_dir(home.to_path_buf());
    HomeGuard { old, _lock: lock }
}

fn make_ctx(home: &Path) -> RequestContext {
    make_ctx_inner(home, None)
}

/// BUG-20261127-029 回归夹具：cron 装配 ctx（store 落 tempdir；service
/// DISARMED 不派生线程，enable_job/list_jobs/add_job_ext 纯同步）。
fn make_ctx_with_cron(home: &Path, cron_store: &str) -> RequestContext {
    make_ctx_inner(home, Some(cron_store.to_string()))
}

fn make_ctx_inner(home: &Path, cron_store: Option<String>) -> RequestContext {
    let ws = home.join("workspace").to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        mail_plugin: None,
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
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        #[cfg(feature = "workflow")]
        chat_secret_store: Arc::new(nemesis_workflow::chat_secrets::ChatSecretStore::in_memory()),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: Arc::new(()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: cron_store
            .map(|p| Arc::new(std::sync::Mutex::new(nemesis_cron::CronService::new(&p)))),
        board: None,
    });
    RequestContext {
        session_id: "trash".to_string(),
        chat_id: "trash".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

async fn run(
    ctx: &RequestContext,
    cmd: &str,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    SessionsHandler.handle_cmd(cmd, data, ctx).await
}

fn key_of(sid: &str) -> String {
    format!(
        "agent:main:session:{}",
        nemesis_agent::session::SessionStore::sanitize_session_id(sid)
    )
}

/// 造一个存活会话（append 走单例 home——重定向后落 tempdir）。
fn seed(home: &Path, sid: &str, msg: &str) -> String {
    let _ = home; // 表意：会话落在 <home>/workspace/logs/session_logs
    let key = key_of(sid);
    nemesis_agent::chat_log::append_chat_log(&key, "user", msg);
    key
}

// delete：默认回收站 vs hard=true 旧语义

#[tokio::test]
async fn delete_defaults_to_trash_and_list_sees_entry() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "deltrash1";
    let key = seed(&home, sid, "要被删的话");

    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["deleted"], serde_json::json!(sid));
    assert_eq!(out["trashed"], serde_json::Value::Bool(true));
    let entry = out["trash_entry"].as_str().unwrap().to_string();
    assert!(!entry.is_empty());

    // 会话消失（jsonl 已移走）。
    assert!(!nemesis_agent::chat_log::chat_log_exists(&key));
    // 回收站列表看得到条目（title 缺席 = meta 未物化的诚实投影）。
    let list = run(&ctx, "trash_list", None).await.unwrap().unwrap();
    let entries = list["entries"].as_array().unwrap();
    let found = entries
        .iter()
        .find(|e| e["entry"] == serde_json::json!(entry))
        .expect("delete 后条目须在列表");
    assert_eq!(found["source"], serde_json::json!("single"));
    assert_eq!(found["orphan"], serde_json::Value::Bool(false));

    // 恢复走 handler 全链：会话复活 + 条目清。
    let out = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["restored"], serde_json::json!(key));
    assert!(nemesis_agent::chat_log::chat_log_exists(&key));

    // 清场（防 tempdir 泄漏残留语义误判，虽然 Drop 兜底）。
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// 批量删除来源（浏览器 E2E 根修）：`source: "batch"` 写进
/// trash.json 并在列表投影为「批量删除」徽标；未知值诚实落 single。
#[tokio::test]
async fn delete_source_batch_marks_entry_and_unknown_falls_back_single() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);

    // batch：侧栏批量循环的显式来源。
    let sid_b = "delbatch1";
    let key_b = seed(&home, sid_b, "批量删我");
    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid_b, "source": "batch" })),
    )
    .await
    .unwrap()
    .unwrap();
    let entry_b = out["trash_entry"].as_str().unwrap().to_string();

    // 未知值：展示性字段不硬闸，落 single。
    let sid_u = "delbatch2";
    let key_u = seed(&home, sid_u, "未知来源");
    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid_u, "source": "hooligan" })),
    )
    .await
    .unwrap()
    .unwrap();
    let entry_u = out["trash_entry"].as_str().unwrap().to_string();

    let list = run(&ctx, "trash_list", None).await.unwrap().unwrap();
    let entries = list["entries"].as_array().unwrap();
    let found = |e: &str| {
        entries
            .iter()
            .find(|x| x["entry"] == serde_json::json!(e))
            .expect("条目须在列表")
            .clone()
    };
    assert_eq!(found(&entry_b)["source"], serde_json::json!("batch"));
    assert_eq!(found(&entry_u)["source"], serde_json::json!("single"));

    // 恢复一条供清场对称（另一条 tempdir Drop 兜底）。
    nemesis_agent::chat_log::delete_chat_log(&key_b);
    nemesis_agent::chat_log::delete_chat_log(&key_u);
}

#[tokio::test]
async fn delete_hard_true_keeps_legacy_semantics() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "delhard1";
    let key = seed(&home, sid, "硬删对象");

    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid, "hard": true })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["trashed"], serde_json::Value::Bool(false));
    assert!(out["trash_entry"].is_null());

    let list = run(&ctx, "trash_list", None).await.unwrap().unwrap();
    assert!(
        list["entries"].as_array().unwrap().is_empty(),
        "硬删除不进回收站: {}",
        list["entries"]
    );
    // 退化 ctx（无 agent_loop）的已知形态（记录在案，delete 臂注释
    // 引用）：store 臂跳过 → jsonl 幸存。生产 gateway 恒有 loop；这里钉
    // 的是「hard 永不进回收站」的 trash 面契约（上方空列表断言）。
    assert!(
        nemesis_agent::chat_log::chat_log_exists(&key),
        "无 loop 退化 ctx 下 store 臂跳过，jsonl 幸存（S10b 行为）"
    );
}

#[tokio::test]
async fn delete_missing_session_id_bails() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let err = run(&ctx, "delete", Some(serde_json::json!({})))
        .await
        .unwrap_err();
    assert_eq!(err, "missing session_id");
}

// trash 四命令守卫

#[tokio::test]
async fn trash_command_guards() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);

    // trash_restore / trash_purge 缺 entry。
    for cmd in ["trash_restore", "trash_purge"] {
        let err = run(&ctx, cmd, Some(serde_json::json!({})))
            .await
            .unwrap_err();
        assert_eq!(err, "missing entry", "{cmd} 缺参须报 missing entry");
    }
    // 注入形态名字（/..）在 core 校验闸被拒（handler 不吞错）。
    for cmd in ["trash_restore", "trash_purge"] {
        let err = run(&ctx, cmd, Some(serde_json::json!({"entry": "../escape"})))
            .await
            .unwrap_err();
        assert!(err.contains("非法"), "{cmd} 须诚实拒绝注入名: {err}");
    }
    // 空回收站列表 = 空数组（目录不存在诚实空）。
    let list = run(&ctx, "trash_list", None).await.unwrap().unwrap();
    assert!(list["entries"].as_array().unwrap().is_empty());
    // 清空空回收站 = 0（幂等成功）。
    let out = run(&ctx, "trash_purge_all", None).await.unwrap().unwrap();
    assert_eq!(out["purged"], serde_json::json!(0));
}

// 全链：双删并存 + purge / purge_all / 冲突改名

#[tokio::test]
async fn trash_purge_and_purge_all_through_handler() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    // pg1 / pg3 删（进回收站）；pg2 存活（不进回收站，不该被 purge_all 波及）。
    seed(&home, "pg1", "一");
    seed(&home, "pg2", "二");
    seed(&home, "pg3", "三");
    let e1 = run(
        &ctx,
        "delete",
        Some(serde_json::json!({"session_id": "pg1"})),
    )
    .await
    .unwrap()
    .unwrap()["trash_entry"]
        .as_str()
        .unwrap()
        .to_string();
    run(
        &ctx,
        "delete",
        Some(serde_json::json!({"session_id": "pg3"})),
    )
    .await
    .unwrap()
    .unwrap();

    // 单条 purge。
    let out = run(&ctx, "trash_purge", Some(serde_json::json!({"entry": e1})))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["purged"], serde_json::json!(e1));
    // 回归锁（v3 定形副作用病根，2026-11-28）：purge 的「重生」判定是读位
    // ——必须零副作用。旧实现走 log_path（写位，带定形副作用），会给已
    // 死的 pg1 造锚 meta + 树内空 home（假「重生」跳过 live todo 清扫，
    // 还留垃圾残留）。
    assert!(
        !nemesis_agent::chat_log::session_occupied(&key_of("pg1")),
        "purge 不得给已删会话定形造锚（读位零副作用契约）"
    );

    // 清空剩余（pg3 的条目）；pg2 仍存活在 session_logs。
    let out = run(&ctx, "trash_purge_all", None).await.unwrap().unwrap();
    assert_eq!(out["purged"], serde_json::json!(1));
    let list = run(&ctx, "trash_list", None).await.unwrap().unwrap();
    assert!(list["entries"].as_array().unwrap().is_empty());
    assert!(
        nemesis_agent::chat_log::chat_log_exists(&key_of("pg2")),
        "存活会话不受清空波及"
    );
}

#[tokio::test]
async fn restore_conflict_rename_flow_through_handler() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "conflict1";
    let key = seed(&home, sid, "旧内容");

    let entry = run(&ctx, "delete", Some(serde_json::json!({"session_id": sid})))
        .await
        .unwrap()
        .unwrap()["trash_entry"]
        .as_str()
        .unwrap()
        .to_string();

    // 同 id 重建（占位冲突方）。
    let key2 = seed(&home, sid, "占位新内容");
    assert_eq!(key2, key);

    // 无 new_sid → 结构化冲突（Ok 非 Err）+ 建议 sid；文件不动。
    let out = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["conflict"], serde_json::Value::Bool(true));
    let suggested = out["suggested_sid"].as_str().unwrap().to_string();
    assert!(!suggested.is_empty());
    let list = run(&ctx, "trash_list", None).await.unwrap().unwrap();
    assert_eq!(
        list["entries"].as_array().unwrap().len(),
        1,
        "冲突不消耗条目"
    );

    // 带建议 sid 改名恢复成功，内容是回收站里的旧内容。
    let out = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry, "new_sid": suggested })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["renamed"], serde_json::Value::Bool(true));
    let new_key = out["restored"].as_str().unwrap().to_string();
    assert_ne!(new_key, key, "改名恢复落新键");
    let (msgs, n, _, _) = nemesis_agent::chat_log::read_chat_log(&new_key, 100, None);
    assert_eq!(n, 1, "恢复的是回收站旧内容");
    assert_eq!(msgs[0]["content"], serde_json::json!("旧内容"));
    // 条目清空。
    let list = run(&ctx, "trash_list", None).await.unwrap().unwrap();
    assert!(list["entries"].as_array().unwrap().is_empty());

    // 清场。
    nemesis_agent::chat_log::delete_chat_log(&new_key);
    nemesis_agent::chat_log::delete_chat_log(&key);
}

// —— 删除残留级联（2026-11-19）：allow-all 内存态 + chat_event_log 环 ——

/// 删除级联回归锁：sessions.delete（hard=true 主链）后 ① 会话级全部放行
/// 内存态整条摘除（I1 重开干净——重开是全新会话不得继承前任放行）；
/// ② chat_event_log 环摘桶（I2 删即不可见——chat.sync 不得再回放已删
/// 会话的帧，replay_after 以 gap=true 诚实上报）。两个全局表各取串行闸
///（SESSION_LOGS / SESSION_ALLOW_ALL 均进程级，env-test-race 同款纪律）。
#[cfg(feature = "security")]
#[tokio::test]
async fn delete_cascades_allow_all_state_and_chat_ring() {
    let _allow_lock = crate::handlers::security::SESSION_ALLOW_ALL_TEST_LOCK
        .lock()
        .await;
    let _ring_lock = crate::chat_event_log::test_support::GLOBAL_TABLE_LOCK
        .lock()
        .await;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);

    crate::handlers::security::set_session_allow_all_for_test(Some(std::sync::Arc::new(
        nemesis_security::session_allow_all::SessionAllowAllState::new(),
    )));
    let sid = "cascade1";
    let key = seed(&home, sid, "正文");
    let st = crate::handlers::security::session_allow_all_state().unwrap();
    st.set(&key, true);
    assert!(st.check(&key), "夹具前置：放行态已开");
    let seq = crate::chat_event_log::record(&key, "assistant", "hi", None, None, None, None);
    assert!(seq >= 1, "夹具前置：环内已有帧");

    run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid, "hard": true })),
    )
    .await
    .unwrap()
    .unwrap();

    assert!(
        st.status(&key).is_none(),
        "放行态整条摘除（非置 disabled——重开是全新会话）"
    );
    let (events, gap) = crate::chat_event_log::replay_after(&key, seq);
    assert!(events.is_empty() && gap, "环已摘桶：补拉以 gap 诚实上报");

    // 清场（置换 None 防污染同进程后续用例）。
    crate::handlers::security::set_session_allow_all_for_test(None);
}

/// 软删→恢复全链锁：删除级联摘放行态后，trash_restore 按 meta sidecar
/// （随四件套进回收站、恢复时回到 session_logs 的持久真相源）单条重注
/// ——hydrate 同族语义保留 sidecar 的开启时刻（不生成新 since）。换新空
/// state 步骤模拟 gateway 重启（内存态丢失、sidecar 独存）。
#[cfg(feature = "security")]
#[tokio::test]
async fn trash_restore_rehydrates_allow_all_from_sidecar() {
    let _allow_lock = crate::handlers::security::SESSION_ALLOW_ALL_TEST_LOCK
        .lock()
        .await;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);

    crate::handlers::security::set_session_allow_all_for_test(Some(std::sync::Arc::new(
        nemesis_security::session_allow_all::SessionAllowAllState::new(),
    )));
    let sid = "reh1";
    let key = seed(&home, sid, "正文");
    let st = crate::handlers::security::session_allow_all_state().unwrap();
    let (since, _) = st.set(&key, true);
    nemesis_agent::chat_log::write_session_allow_all(&key, true, &since).unwrap();

    // 软删：级联摘内存态，sidecar 随 meta 进回收站。
    let entry = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap()["trash_entry"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!st.check(&key), "删除即摘内存放行态");

    // 模拟重启：内存态全丢，唯一真相源 = 回收站里的 sidecar。
    crate::handlers::security::set_session_allow_all_for_test(Some(std::sync::Arc::new(
        nemesis_security::session_allow_all::SessionAllowAllState::new(),
    )));
    let st2 = crate::handlers::security::session_allow_all_state().unwrap();
    assert!(!st2.check(&key));

    let out = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry })),
    )
    .await
    .unwrap()
    .unwrap();
    let restored_key = out["restored"].as_str().unwrap().to_string();
    assert_eq!(restored_key, key, "无冲突恢复落回原键");
    let (enabled, restored_since, _) = st2.status(&key).expect("恢复后放行态按 sidecar 重注");
    assert!(enabled, "allow_all=true 随条目恢复");
    assert_eq!(restored_since, since, "hydrate 保留 sidecar 开启时刻");

    // 清场。
    crate::handlers::security::set_session_allow_all_for_test(None);
    nemesis_agent::chat_log::delete_chat_log(&key);
}

// —— BUG-20261127-029：todo 清理失败不得阻断删除/清空主链与防僵尸级联 ——

/// 硬删臂：todo 路径做成目录（remove_file 恒败，模拟持久句柄锁穿过重试
/// 窗口）→ 修复前 `?` 上浮 = Err 误报 + cron/autopilot/绑定级联全部跳过
/// （会话已不可见永无重试 → cron job 保持 enabled 定时复活僵尸）。修复后
/// 降级 warn：命令 Ok + 防僵尸级联实跑（指向已删会话的 enabled job 被停用）。
#[tokio::test]
async fn delete_hard_todo_blocked_still_ok_and_disables_cron() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let cron_store = home.join("cron_store.json");
    let ctx = make_ctx_with_cron(&home, &cron_store.to_string_lossy());
    let sid = "todoblock1";
    let key = seed(&home, sid, "硬删对象");
    let todo = nemesis_path::session_todo_file_in_workspace(
        std::path::Path::new(ctx.workspace.as_deref().unwrap()),
        &key,
    );
    std::fs::create_dir_all(&todo).unwrap();
    let job = ctx
        .state
        .cron
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .add_job_ext(
            "todo-block-cron",
            nemesis_cron::CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60_000),
                expr: None,
                tz: None,
            },
            "继续任务",
            true,
            None,
            None,
            Some(&key),
            None,
            true,
        )
        .unwrap();
    assert!(job.enabled, "夹具前置：cron job 已启用");

    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid, "hard": true })),
    )
    .await
    .expect("todo 清理失败必须降级 warn 不上浮（硬删已过不可逆线）")
    .unwrap();
    assert_eq!(out["deleted"], serde_json::json!(sid));

    // 防僵尸级联实跑：指向已删会话的 job 被停用（不再按排程复活）。
    let jobs = ctx
        .state
        .cron
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .list_jobs(true);
    let found = jobs.iter().find(|j| j.id == job.id).unwrap();
    assert!(!found.enabled, "防僵尸级联必须跑：cron job 须被停用");
}

/// clear 臂同族：clear_chat_log 已先截空（数据已清），todo 失败上浮只会
/// 跳过 store clear + autopilot 级联——降级 warn，clear 主链 Ok 完成。
#[tokio::test]
async fn clear_todo_blocked_still_ok() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "todoblock2";
    let key = seed(&home, sid, "清空对象");
    let todo = nemesis_path::session_todo_file_in_workspace(
        std::path::Path::new(ctx.workspace.as_deref().unwrap()),
        &key,
    );
    std::fs::create_dir_all(&todo).unwrap();

    run(
        &ctx,
        "clear",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .expect("todo 清理失败必须降级 warn 不上浮（clear 已过不可逆线）");
}

/// BUG-20261215-010 回归：snooze 排队跨软删-恢复保全。缺陷形态——软删后
/// pending sidecar 滞留原点，drain_orphan_pending 的「会话已删除」臂只认
/// jsonl 缺席，在 90d 恢复窗口内把排队作废（take 后丢弃），restore 后
/// 唤醒重放空队（💤 回执「恢复后自动投递」破约）。修复 = pending 随
/// trash 条目进站/回站：滞留形态不出现，drain 无从作废。
#[tokio::test]
async fn delete_with_snooze_pending_trash_restore_preserves_queue() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "pendx-e2e";
    let key = seed(&home, sid, "要被删的话");

    // 暂停 + 排队×2（L22 同款原语；session_key 留空由 append 烧入）
    nemesis_agent::chat_log::write_session_snooze(&key, "2099-01-01T00:00:00+08:00", None);
    let queued = |c: &str| {
        nemesis_types::channel::InboundMessage::user_ingress(
            "web".to_string(),
            "u".to_string(),
            "c".to_string(),
            c.to_string(),
        )
    };
    nemesis_agent::chat_log::append_session_pending(&key, &queued("排队一")).unwrap();
    nemesis_agent::chat_log::append_session_pending(&key, &queued("排队二")).unwrap();
    assert_eq!(nemesis_agent::chat_log::session_pending_count(&key), 2);

    // 软删：pending 随条目进站
    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["trashed"], serde_json::Value::Bool(true));
    let entry = out["trash_entry"].as_str().unwrap().to_string();

    // 关键不变量：原点零滞留 → pending_sessions 不再列出 → drain 无从作废
    assert!(
        !nemesis_agent::chat_log::pending_sessions().contains(&key),
        "软删后 pending 不得滞留原点（滞留 = drain 在恢复窗口内作废排队）"
    );
    assert_eq!(
        nemesis_agent::chat_log::session_pending_count(&key),
        0,
        "原位计数随进站清零"
    );

    // 恢复 → 排队回原位（唤醒重放面完整，契约兑现）
    let rs = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rs["restored"], serde_json::json!(key));
    assert_eq!(
        nemesis_agent::chat_log::session_pending_count(&key),
        2,
        "restore 必须带回排队（💤 回执「恢复后自动投递」契约）"
    );

    // 清场（排队内容进 tempdir，Drop 兜底；显式清防误判）
    let _ = nemesis_agent::chat_log::take_session_pending(&key);
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261219-025 回归（生产寻址面）：`.taking` 崩溃残留（take rename
/// 后进程终止形态）必须随软删进站。旧实现 zip 固定槽位名
/// ["pending.sidecar","pending.taking"] 假设候选形态是 [base, taking]——
/// 只与测试注入面一致；生产闭包（pending_read_candidates）返回
/// [home_base, flat_base]，残留从不进站：滞留原点 → pending_sessions 仍
/// 列出 → drain_orphan_pending「会话已删除」臂（jsonl 缺席）在 90d 恢复
/// 窗口内 take+丢弃 → restore 排队丢失（BUG-20261215-010 声称消灭的形态
/// 在残留形态上复现）。本测试用真 `.taking` 残留 + 平面 base（
/// `{safe}.pending` 在场 = 存量闸，会话恒平面、生产闭包单候选形态）走
/// handler 全链。
#[tokio::test]
async fn delete_trash_collects_taking_residue_and_restore_brings_back() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "takingres";
    let key = key_of(sid);
    let safe = nemesis_utils::sanitize::sanitize_path_segment(&key);
    let logs = nemesis_path::default_path_manager().sessions_log_dir();

    // 平面 base + `.taking` 崩溃残留先行落位（行形可解析，session_key
    // 烧入——直写绕过 append 的烧键）。
    let row = |c: &str| {
        let mut m = nemesis_types::channel::InboundMessage::user_ingress(
            "web".to_string(),
            "u".to_string(),
            "c".to_string(),
            c.to_string(),
        );
        m.session_key = key.clone();
        serde_json::to_string(&m).unwrap()
    };
    // 平面日志目录由 append 懒创建——直写先于任何 append，须先建目录
    // （目录在场不影响存量闸：闸看文件在场不看目录）。
    std::fs::create_dir_all(&logs).unwrap();
    let base = logs.join(format!("{safe}.pending"));
    std::fs::write(&base, format!("{}\n", row("排队一"))).unwrap();
    let taking = logs.join(format!("{safe}.taking"));
    std::fs::write(&taking, format!("{}\n", row("残留一条"))).unwrap();
    assert!(nemesis_agent::chat_log::pending_sessions().contains(&key));

    let key2 = seed(&home, sid, "要被删的话"); // 存量闸 → append 落平面 jsonl
    assert_eq!(key2, key);

    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["trashed"], serde_json::Value::Bool(true));
    let entry = out["trash_entry"].as_str().unwrap().to_string();

    // 原点零滞留（base + 残留都进站）→ drain 无从作废。
    assert!(!base.exists(), "base pending 必须进站");
    assert!(!taking.exists(), ".taking 崩溃残留必须进站");
    assert!(
        !nemesis_agent::chat_log::pending_sessions().contains(&key),
        "软删后残留不得滞留原点（滞留 = drain 在恢复窗口内作废）"
    );

    // restore：行为断言走生产读面，不钉物理位——软删把全部平面资产收进
    // 条目，恢复时存量闸无平面资产可认，legacy 会话按缺席定形新绑定，
    // 材料一致落同一记录根（物理位随根形态走，读者只认寻址面）。残留
    // 优先收走 → base 二轮收走 = 唤醒重放面完整。
    let rs = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rs["restored"], serde_json::json!(key));
    assert!(
        nemesis_agent::chat_log::pending_sessions().contains(&key),
        "restore 后 pending 扫描必须重新列出该键"
    );
    assert_eq!(
        nemesis_agent::chat_log::session_pending_count(&key),
        1,
        "base 排队必须回到可读位"
    );
    let first = nemesis_agent::chat_log::take_session_pending(&key);
    assert_eq!(first.len(), 1, "`.taking` 残留必须优先收走");
    assert_eq!(first[0].content, "残留一条");
    let second = nemesis_agent::chat_log::take_session_pending(&key);
    assert_eq!(second.len(), 1, "base 排队必须二轮收走");
    assert_eq!(second[0].content, "排队一");
    assert!(
        nemesis_agent::chat_log::take_session_pending(&key).is_empty(),
        "两轮收尽后不得再有残留"
    );
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261219-026/027/028 夹具（生产寻址面）：「存量扁平绑定」会话——
/// 锚 meta 只带 home id（无类型段）、资产树在扁平位 `agents/{id}/home`、
/// 记录面留全局平面位（存量闸：平面 pending 先行落位 → append 恒落平面
/// jsonl）。返回 (key, home_id, 平面位清单)。
struct LegacyFlat {
    home: PathBuf,
    jsonl: PathBuf,
    pending: PathBuf,
    taking: PathBuf,
    ledger: PathBuf,
    boundary: PathBuf,
    todo: PathBuf,
    capture: PathBuf,
}

fn seed_legacy_tree(home: &Path, sid: &str) -> (String, String, LegacyFlat) {
    let _ = home; // 表意：会话落在 <home>/workspace（单例派生，与 ctx 同根）
    let ws = nemesis_path::default_path_manager().workspace();
    let key = key_of(sid);
    let safe = nemesis_utils::sanitize::sanitize_path_segment(&key);
    let logs = nemesis_path::default_path_manager().sessions_log_dir();
    std::fs::create_dir_all(&logs).unwrap();
    let row = |c: &str| {
        let mut m = nemesis_types::channel::InboundMessage::user_ingress(
            "web".to_string(),
            "u".to_string(),
            "c".to_string(),
            c.to_string(),
        );
        m.session_key = key.clone();
        serde_json::to_string(&m).unwrap()
    };
    let pending = logs.join(format!("{safe}.pending"));
    std::fs::write(&pending, format!("{}\n", row("排队一"))).unwrap();
    let taking = logs.join(format!("{safe}.taking"));
    std::fs::write(&taking, format!("{}\n", row("残留一条"))).unwrap();
    nemesis_agent::chat_log::append_chat_log(&key, "user", "存量会话的话");
    let jsonl = logs.join(format!("{safe}.jsonl"));
    assert!(jsonl.is_file(), "夹具前提：存量闸 → append 落平面 jsonl");
    let hid = nemesis_agent::session_home::assign_session_home_id(&ws, &key).unwrap();
    nemesis_agent::session_home::assign_session_home(&ws, &key).unwrap();
    let home = nemesis_agent::session_home::resolve_session_home(&ws, &key).unwrap();
    assert_eq!(
        home,
        nemesis_path::resolve_typed_agent_home_in_workspace(&ws, None, &hid),
        "夹具前提：存量扁平位"
    );
    std::fs::create_dir_all(home.join("plans")).unwrap();
    std::fs::write(home.join("plans").join("p.md"), "# legacy plan\n").unwrap();
    let meta = nemesis_agent::chat_log::read_session_meta_full(&key).unwrap();
    assert!(meta.home_type.is_none(), "夹具前提：锚无类型段");
    let ledger = nemesis_agent::event_ledger::flat_ledger_path(&key);
    assert!(ledger.is_file(), "夹具前提：append 记账落平面 ledger");
    let boundary = nemesis_path::default_path_manager()
        .boundary_events_dir()
        .join(format!("{safe}.jsonl"));
    let todo = nemesis_path::session_todo_file_in_workspace(&ws, &key);
    let capture =
        nemesis_agent::capture_sink::capture_dir_at(&ws.join("logs").join("capture"), &key);
    (
        key,
        hid,
        LegacyFlat {
            home,
            jsonl,
            pending,
            taking,
            ledger,
            boundary,
            todo,
            capture,
        },
    )
}

/// BUG-20261219-026 回归（生产寻址面，整树臂存量扁平绑定）：平面 pending
/// + `.taking` 崩溃残留必须随条目进站、恢复带回。旧实现整树臂不收平面
/// pending——滞留原点 → pending_sessions 仍列出 → drain「会话已删除」臂在
/// 90d 恢复窗口内 take+丢弃 → restore 排队丢失。
#[tokio::test]
async fn tree_arm_legacy_binding_collects_flat_pending_and_restores() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "legtreepend";
    let (key, hid, f) = seed_legacy_tree(&home, sid);
    let ws = nemesis_path::default_path_manager().workspace();
    assert!(nemesis_agent::chat_log::pending_sessions().contains(&key));

    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["trashed"], serde_json::Value::Bool(true));
    let entry = out["trash_entry"].as_str().unwrap().to_string();

    // 原点零滞留（整树臂存量会话：树 + meta + 平面记录面全部进站）。
    assert!(
        !f.pending.exists() && !f.taking.exists(),
        "BUG-20261219-026：存量扁平绑定的平面 pending(+残留) 必须随条目进站"
    );
    assert!(
        !nemesis_agent::chat_log::pending_sessions().contains(&key),
        "软删后 pending 不得滞留原点（滞留 = drain 在恢复窗口内作废）"
    );
    assert!(!f.jsonl.exists(), "平面 jsonl 随条目进站");
    assert!(!f.home.exists(), "扁平 home 树随条目进站");

    let rs = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rs["restored"], serde_json::json!(key));
    // 绑定原样（拍板 4 存量原地）：恢复不得升格 typed。
    let meta = nemesis_agent::chat_log::read_session_meta_full(&key).unwrap();
    assert!(
        meta.home_type.is_none(),
        "BUG-20261219-027：恢复不得把存量绑定升格 typed（锚与资产树解绑）"
    );
    assert_eq!(meta.home_agent_id.as_deref(), Some(hid.as_str()));
    assert_eq!(
        nemesis_agent::session_home::resolve_session_home(&ws, &key),
        Some(f.home.clone()),
        "锚仍指向资产树所在的扁平位"
    );
    assert!(
        f.home.join("plans").join("p.md").is_file(),
        "资产树回扁平位、锚可达"
    );
    assert!(f.jsonl.is_file(), "平面 jsonl 回平面位");
    assert!(
        nemesis_agent::chat_log::chat_log_exists(&key),
        "读侧重新可见"
    );
    assert_eq!(
        nemesis_agent::chat_log::session_pending_count(&key),
        1,
        "base 排队回到可读位"
    );
    let first = nemesis_agent::chat_log::take_session_pending(&key);
    assert_eq!(first.len(), 1, "`.taking` 残留优先收走");
    assert_eq!(first[0].content, "残留一条");
    let second = nemesis_agent::chat_log::take_session_pending(&key);
    assert_eq!(second.len(), 1, "base 排队二轮收走");
    assert_eq!(second[0].content, "排队一");
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261219-027 回归（生产寻址面，隔离升格副作用）：存量扁平绑定会话
/// 的平面记录集合为空（账本 30d TTL 清扫后 / 从未写入）时，旧实现整树臂
/// 恢复用**写位** log_path 当落点——定形内联把 id-only 锚升格 typed
/// （写 home_type + 物化树内 home），jsonl 落树内、树回扁平位：锚从此
/// 指向没有资产的树内目录，plans/uploads 等资产全部不可达。
#[tokio::test]
async fn tree_arm_restore_keeps_legacy_binding_when_flat_records_are_gone() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "legtreenoprom";
    let (key, hid, f) = seed_legacy_tree(&home, sid);
    let ws = nemesis_path::default_path_manager().workspace();
    std::fs::remove_file(&f.pending).unwrap();
    std::fs::remove_file(&f.taking).unwrap();

    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["trashed"], serde_json::Value::Bool(true));
    let entry = out["trash_entry"].as_str().unwrap().to_string();
    // 平面账本是最后一个在场的平面记录：旧实现不收（滞留原位）→ 摘掉
    // 模拟 ledger 族 TTL 清扫后的闲置形态；修复后随条目进站（原位已空）。
    if f.ledger.exists() {
        std::fs::remove_file(&f.ledger).unwrap();
    }

    let rs = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rs["restored"], serde_json::json!(key));
    let meta = nemesis_agent::chat_log::read_session_meta_full(&key).unwrap();
    assert!(
        meta.home_type.is_none(),
        "BUG-20261219-027：恢复不得把存量绑定升格 typed（锚与资产树解绑）"
    );
    assert_eq!(meta.home_agent_id.as_deref(), Some(hid.as_str()));
    assert_eq!(
        nemesis_agent::session_home::resolve_session_home(&ws, &key),
        Some(f.home.clone()),
        "锚仍指向资产树所在的扁平位"
    );
    assert!(
        f.home.join("plans").join("p.md").is_file(),
        "资产树回扁平位、锚可达"
    );
    assert!(f.jsonl.is_file(), "平面 jsonl 回平面位（不进树内）");
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261219-028 回归（生产寻址面）：存量扁平绑定会话软删，平面记录
/// 面（boundary / todo / ledger / capture）必须随条目进站、恢复各回各位。
/// 旧实现整树臂把它们留在原位：ledger/boundary 被同键重建的会话继承、
/// capture（会话内容副本，隐私面）滞留到 TTL、todo 无 TTL 只等 purge。
#[tokio::test]
async fn tree_arm_legacy_binding_collects_flat_records_and_restores() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "legtreenorecs";
    let (key, _hid, f) = seed_legacy_tree(&home, sid);
    std::fs::remove_file(&f.pending).unwrap();
    std::fs::remove_file(&f.taking).unwrap();
    std::fs::create_dir_all(f.boundary.parent().unwrap()).unwrap();
    std::fs::write(&f.boundary, "{\"kind\":\"turn_end\"}\n").unwrap();
    std::fs::create_dir_all(f.todo.parent().unwrap()).unwrap();
    std::fs::write(&f.todo, "[{\"content\":\"t1\",\"status\":\"pending\"}]\n").unwrap();
    std::fs::create_dir_all(&f.capture).unwrap();
    std::fs::write(f.capture.join("00.summary.json"), "{}\n").unwrap();
    assert!(
        f.ledger.is_file() && f.boundary.is_file() && f.todo.is_file(),
        "夹具前提：平面记录面四件在场"
    );

    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["trashed"], serde_json::Value::Bool(true));
    let entry = out["trash_entry"].as_str().unwrap().to_string();
    assert!(
        !f.boundary.exists() && !f.todo.exists() && !f.ledger.exists(),
        "BUG-20261219-028：平面 boundary/todo/ledger 必须随条目进站"
    );
    assert!(
        !f.capture.exists(),
        "BUG-20261219-028：平面 capture（会话内容副本）必须随条目进站"
    );

    let rs = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rs["restored"], serde_json::json!(key));
    assert!(
        f.boundary.is_file() && f.todo.is_file() && f.ledger.is_file(),
        "BUG-20261219-028：平面记录面恢复后各回各位"
    );
    assert!(
        f.capture.join("00.summary.json").is_file(),
        "平面 capture 恢复后回位"
    );
    assert!(f.jsonl.is_file(), "平面 jsonl 回平面位");
    assert!(
        f.home.join("plans").join("p.md").is_file(),
        "资产树回扁平位"
    );
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261219-030 夹具：replay 台账一行（紧凑投影记录，字段取最小值）。
fn projection_record(round: usize, key: &str) -> nemesis_agent::replay::RequestProjectionRecord {
    nemesis_agent::replay::RequestProjectionRecord {
        trace_id: format!("trace-{round}"),
        session_key: key.to_string(),
        round,
        ts: "2026-12-19T07:00:00+08:00".to_string(),
        messages_count: 1,
        roles: vec!["user".to_string()],
        history_len_at_build: 1,
        injections: Vec::new(),
        voice_append: None,
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    }
}

/// BUG-20261219-030 夹具：全局平面位的四族侧车——A3 两族经**生产写面**落位
/// （`restore_instruction_queue` / `restore_notice_stash`，会话已是平面 →
/// 定形认存量）+ 四个残留形态（`.taking` / `.mirror.tmp`，take 与镜像写的
/// 崩溃窗口）直写；wip 经生产写面 `WipJournal::register` + `append`；replay
/// 经生产写面 `append_projection_record`。返回 (iqueue, notices, wip, replay)
/// 四个平面位。
#[allow(clippy::type_complexity)]
fn put_flat_sidecars(ws: &Path, key: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    use nemesis_agent::wip_journal::{WipEvent, WipJournal};
    let pm = nemesis_path::default_path_manager();
    let logs = pm.sessions_log_dir();
    let safe = nemesis_utils::sanitize::sanitize_path_segment(key);
    std::fs::create_dir_all(&logs).unwrap();
    let mut instruction = nemesis_types::channel::InboundMessage::user_ingress(
        "web".to_string(),
        "u".to_string(),
        "c".to_string(),
        "排队指令".to_string(),
    );
    instruction.session_key = key.to_string();
    nemesis_agent::chat_log::restore_instruction_queue(key, std::slice::from_ref(&instruction));
    nemesis_agent::chat_log::restore_notice_stash(
        key,
        &[nemesis_agent::inbox::PersistedNotice {
            session_key: key.to_string(),
            entry: nemesis_agent::inbox::NoticeEntry {
                kind: nemesis_types::channel::NoticeKind::Events,
                channel: "events".to_string(),
                chat_id: "c".to_string(),
                content: "通告一条".to_string(),
            },
        }],
    );
    let iqueue = logs.join(format!("{safe}.iqueue"));
    let notices = logs.join(format!("{safe}.notices"));
    assert!(
        iqueue.is_file() && notices.is_file(),
        "夹具前提：A3 两族在全局平面位"
    );
    for residue in [
        format!("{safe}.iqueue.taking"),
        format!("{safe}.iqueue.mirror.tmp"),
        format!("{safe}.notices.taking"),
        format!("{safe}.notices.mirror.tmp"),
    ] {
        std::fs::write(logs.join(residue), "").unwrap();
    }
    let journal = WipJournal::default();
    journal.register(ws, key);
    journal.append(
        key,
        WipEvent::Text {
            ts: 1,
            text: "前任的中断叙述".to_string(),
        },
    );
    let wip = ws.join("logs").join("wip").join(format!("{safe}.jsonl"));
    assert!(
        wip.is_file(),
        "夹具前提：记录面在全局平面位的会话，wip 落平面位"
    );
    nemesis_agent::replay::append_projection_record(&projection_record(1, key));
    let replay = pm
        .boundary_events_dir()
        .join(format!("{safe}.replay.jsonl"));
    assert!(replay.is_file(), "夹具前提：replay 台账落平面位");
    (iqueue, notices, wip, replay)
}

/// BUG-20261219-030 断言面：四族侧车在原位零滞留 + 读面不可见（A3 扫描器
/// 不再列出、同键重建的会话消费不到前任中断现场、replay 读面为空）。
fn assert_flat_sidecars_voided(ws: &Path, key: &str, p: &(PathBuf, PathBuf, PathBuf, PathBuf)) {
    use nemesis_agent::wip_journal::WipJournal;
    let (iqueue, _notices, wip, replay) = p;
    let dir = iqueue.parent().unwrap();
    let stem = iqueue.file_name().unwrap().to_string_lossy();
    let stem = stem.trim_end_matches(".iqueue").to_string();
    for name in [
        format!("{stem}.iqueue"),
        format!("{stem}.iqueue.taking"),
        format!("{stem}.iqueue.mirror.tmp"),
        format!("{stem}.notices"),
        format!("{stem}.notices.taking"),
        format!("{stem}.notices.mirror.tmp"),
    ] {
        assert!(
            !dir.join(&name).exists(),
            "BUG-20261219-030：A3 两族（含残留形态）不得滞留原位: {name}"
        );
    }
    assert!(
        !nemesis_agent::chat_log::instruction_queue_sessions()
            .iter()
            .any(|k| k == key),
        "BUG-20261219-030：软删后 iqueue 扫描不得列出该键（滞留 = 窗口内被同键重建会话 hydrate 收走）"
    );
    assert!(
        !nemesis_agent::chat_log::notice_stash_sessions()
            .iter()
            .any(|k| k == key),
        "BUG-20261219-030：软删后 notices 扫描不得列出该键"
    );
    // ⚠ 此处不得用 read_instruction_queue/read_notice_stash 断言读面空
    // （BUG-20261219-030 回归测试实录：两者走写侧定形分派，对刚软删的键
    // 调用会铸锚 meta → 后续 trash_restore 冲突检测误判占用 →
    // restored=Null 假红）。文件缺席（上方六名循环）+ 扫描面（上方两扫描
    // 断言）已覆盖。
    assert!(
        !wip.exists(),
        "BUG-20261219-030：wip 中断现场不得滞留平面位（无任何清扫臂）"
    );
    assert!(
        !replay.exists(),
        "BUG-20261219-030：replay 台账不得滞留平面位（已删对话的请求投影仍可读）"
    );
    assert!(
        !WipJournal::default().consume_previous(ws, key),
        "BUG-20261219-030：同键重建的会话不得消费到前任的「中断现场」"
    );
    assert!(
        nemesis_agent::replay::load_projection_records(key).is_empty(),
        "BUG-20261219-030：replay 读面为空"
    );
}

/// BUG-20261219-030 回归（生产寻址面，平面形态软删 + 恢复）：级联面早于
/// wip / replay / A3 两族上线——平面位四族滞留原位无任何清扫臂（sweeper
/// 是 gateway 内 10s tick，headless `run` 没有；wip / replay 没有族级
/// TTL）。软删：wip / replay 随条目进站、A3 在不可逆线后作废。恢复：纯
/// 平面会话按缺席定形新 typed 绑定，两份必须落**树内固定名**（与写侧
/// `register` / 台账写位同一分派）——放回平面位 = typed 读侧 lenient 回落
/// 读得到、`register` 只截断树内位，中断现场每轮重复注入永不清除。
#[tokio::test]
async fn flat_arm_delete_voids_a3_and_carries_wip_replay() {
    use nemesis_agent::wip_journal::WipJournal;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "flata3wip";
    let key = key_of(sid);
    let ws = nemesis_path::default_path_manager().workspace();

    // 存量闸：平面 pending 先行落位 → 会话恒平面（全局平面位）。
    let safe = nemesis_utils::sanitize::sanitize_path_segment(&key);
    let logs = nemesis_path::default_path_manager().sessions_log_dir();
    std::fs::create_dir_all(&logs).unwrap();
    let mut row = nemesis_types::channel::InboundMessage::user_ingress(
        "web".to_string(),
        "u".to_string(),
        "c".to_string(),
        "排队一".to_string(),
    );
    row.session_key = key.clone();
    std::fs::write(
        logs.join(format!("{safe}.pending")),
        format!("{}\n", serde_json::to_string(&row).unwrap()),
    )
    .unwrap();
    seed(&home, sid, "要被删的话");
    assert!(
        logs.join(format!("{safe}.jsonl")).is_file(),
        "夹具前提：存量闸 → append 落平面 jsonl"
    );
    let paths = put_flat_sidecars(&ws, &key);
    // 夹具前提：滞留形态在删除前对读面可见（= 危害真实存在的锚）。
    assert_eq!(
        nemesis_agent::chat_log::read_instruction_queue(&key).len(),
        1
    );
    assert!(nemesis_agent::chat_log::instruction_queue_sessions().contains(&key));
    assert!(WipJournal::default().consume_previous(&ws, &key));
    assert_eq!(
        nemesis_agent::replay::load_projection_records(&key).len(),
        1
    );

    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["trashed"], serde_json::Value::Bool(true));
    let entry = out["trash_entry"].as_str().unwrap().to_string();
    let entry_dir = nemesis_path::resolve_trash_sessions_dir_in_workspace(&ws).join(&entry);
    assert_flat_sidecars_voided(&ws, &key, &paths);
    assert!(
        entry_dir.join("wip.jsonl").is_file() && entry_dir.join("replay.jsonl").is_file(),
        "BUG-20261219-030：wip / replay 属记录面，随条目进站（恢复回带）"
    );
    let leaked: Vec<String> = std::fs::read_dir(&entry_dir)
        .map(|it| {
            it.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.contains("iqueue") || n.contains("notices"))
                .collect()
        })
        .unwrap_or_default();
    assert!(leaked.is_empty(), "A3 无投递承诺，不随条目走: {leaked:?}");

    let rs = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rs["restored"], serde_json::json!(key));
    let record_home = match nemesis_agent::chat_log::resolve_session_record_root(&key) {
        nemesis_agent::chat_log::RecordRoot::SessionHome(h) => h,
        nemesis_agent::chat_log::RecordRoot::GlobalFlat => {
            panic!("夹具前提：恢复后平面资产都在树内 = 按缺席定形 typed")
        }
    };
    assert!(
        record_home.join("wip.jsonl").is_file(),
        "BUG-20261219-030：恢复带回的中断现场落树内固定名（写侧同一分派）"
    );
    assert!(
        record_home.join("replay.jsonl").is_file(),
        "BUG-20261219-030：恢复带回的 replay 台账落树内固定名"
    );
    assert!(
        !paths.2.exists() && !paths.3.exists(),
        "BUG-20261219-030：typed 会话的两份不得回平面位（读侧 lenient 回落读得到、register 不截断）"
    );
    // 单次注入锁：consume → register 截断 → 再消费必须为空。
    let journal = WipJournal::default();
    assert!(
        journal.consume_previous(&ws, &key),
        "恢复带回的中断现场可消费"
    );
    journal.register(&ws, &key);
    assert!(
        !WipJournal::default().consume_previous(&ws, &key),
        "BUG-20261219-030：register 截断后不得再消费到残留现场（落点与写侧分派不一致 = 每轮重复注入）"
    );
    assert_eq!(
        nemesis_agent::replay::load_projection_records(&key).len(),
        1,
        "replay 台账恢复后读面可见"
    );
    assert!(
        nemesis_agent::chat_log::read_instruction_queue(&key).is_empty()
            && nemesis_agent::chat_log::read_notice_stash(&key).is_empty(),
        "A3 作废不随恢复回带"
    );
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261219-030 回归（生产寻址面，整树臂存量扁平绑定）：记录面在全局
/// 平面位 → 四族侧车都在平面位。软删：wip / replay 随条目进站、A3 在不可
/// 逆线后作废；恢复：绑定不升格（BUG-20261219-027），两份回**平面位**
/// （写侧对 id-only 锚恒分派全局平面位）。
#[tokio::test]
async fn tree_arm_legacy_binding_voids_a3_and_carries_wip_replay() {
    use nemesis_agent::wip_journal::WipJournal;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "legtreea3wip";
    let (key, hid, f) = seed_legacy_tree(&home, sid);
    let ws = nemesis_path::default_path_manager().workspace();
    let paths = put_flat_sidecars(&ws, &key);
    let record_home = nemesis_agent::chat_log::resolve_session_record_root(&key);
    assert!(
        matches!(record_home, nemesis_agent::chat_log::RecordRoot::GlobalFlat),
        "夹具前提：id-only 锚的记录面在全局平面位"
    );

    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["trashed"], serde_json::Value::Bool(true));
    let entry = out["trash_entry"].as_str().unwrap().to_string();
    let entry_dir = nemesis_path::resolve_trash_sessions_dir_in_workspace(&ws).join(&entry);
    assert_flat_sidecars_voided(&ws, &key, &paths);
    assert!(
        entry_dir.join("wip.jsonl").is_file() && entry_dir.join("replay.jsonl").is_file(),
        "BUG-20261219-030：存量扁平绑定的 wip / replay 随条目进站"
    );
    assert!(
        !entry_dir.join("home").join("wip.jsonl").exists(),
        "wip 不属扁平资产树（记录面不在树内），不得误搬进条目树"
    );

    let rs = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rs["restored"], serde_json::json!(key));
    let meta = nemesis_agent::chat_log::read_session_meta_full(&key).unwrap();
    assert!(
        meta.home_type.is_none(),
        "BUG-20261219-027：恢复不得把存量绑定升格 typed"
    );
    assert_eq!(meta.home_agent_id.as_deref(), Some(hid.as_str()));
    assert!(
        paths.2.is_file() && paths.3.is_file(),
        "BUG-20261219-030：存量扁平绑定的 wip / replay 回平面位（写侧对 id-only 锚恒分派全局平面位）"
    );
    assert!(
        !f.home.join("wip.jsonl").exists(),
        "不得落扁平资产树（读侧候选不含它 = 永不可达的死副本）"
    );
    // 单次注入锁（平面位分派臂）：consume → register 截断 → 再消费为空。
    let journal = WipJournal::default();
    assert!(journal.consume_previous(&ws, &key));
    journal.register(&ws, &key);
    assert!(
        !WipJournal::default().consume_previous(&ws, &key),
        "BUG-20261219-030：register 截断后不得再消费到残留现场"
    );
    assert_eq!(
        nemesis_agent::replay::load_projection_records(&key).len(),
        1,
        "replay 台账恢复后读面可见"
    );
    assert!(
        nemesis_agent::chat_log::read_instruction_queue(&key).is_empty()
            && nemesis_agent::chat_log::read_notice_stash(&key).is_empty(),
        "A3 作废不随恢复回带"
    );
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261220-001：`sessions.clear` 清空级联 wip / replay ledger / todo
/// （此前 clear 只截 jsonl + boundary：wip 滞留 = 同键首轮 consume_previous
/// 注入前任「中断现场」；台账残留可读）。A3 两族不动（清空语义 = 会话
/// 保留，busy 排队指令照常投递）。
#[tokio::test]
async fn clear_cascades_wip_replay_todo_keeps_a3() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "clearsidecar";
    let key = key_of(sid);
    // 存量闸：平面记录先行落位 → 会话恒平面（全局平面位），A3/wip/replay
    // 写面定形认存量（与 030 flat 夹具同纪律；无闸则首写定形进树，夹具落空）。
    let safe = nemesis_utils::sanitize::sanitize_path_segment(&key);
    let logs = nemesis_path::default_path_manager().sessions_log_dir();
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join(format!("{safe}.jsonl")), "{\"role\":\"user\"}\n").unwrap();
    assert!(
        logs.join(format!("{safe}.jsonl")).is_file(),
        "夹具前提：存量闸 → 会话恒平面"
    );
    let ws = nemesis_path::default_path_manager().workspace();
    let paths = put_flat_sidecars(&ws, &key);
    // 前置：前任中断现场可消费（缺陷窗口实证）。
    assert!(nemesis_agent::wip_journal::WipJournal::default().consume_previous(&ws, &key));
    let todo = nemesis_path::session_todo_file_in_workspace(&ws, &key);
    std::fs::create_dir_all(todo.parent().unwrap()).unwrap();
    std::fs::write(&todo, "{\"items\":[]}").unwrap();

    run(
        &ctx,
        "clear",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();

    assert!(
        !paths.2.exists(),
        "BUG-20261220-001：wip 中断现场随清空级联"
    );
    assert!(
        !paths.3.exists() && nemesis_agent::replay::load_projection_records(&key).is_empty(),
        "BUG-20261220-001：replay 台账随清空级联"
    );
    assert!(
        !nemesis_agent::wip_journal::WipJournal::default().consume_previous(&ws, &key),
        "BUG-20261220-001：清空后同键下轮不得再注入前任现场"
    );
    assert!(!todo.exists(), "BUG-20261220-001：todo 随清空级联");
    // A3 不动（会话保留语义）。
    assert_eq!(
        nemesis_agent::chat_log::read_instruction_queue(&key).len(),
        1,
        "BUG-20261220-001：清空不得作废 busy 排队指令（会话保留，照常投递）"
    );
    // jsonl 截空（clear 主语义不变）。
    assert!(
        nemesis_agent::chat_log::read_chat_log(&key, 10, None)
            .0
            .is_empty()
    );
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261220-012 夹具（生产寻址面）：存量纯平面会话 + 删除事务中途滞留
/// 的条目。会话经生产写面落位——平面 pending 先行 = 存量闸，append /
/// boundary 全落平面位；meta 只带标题（锚未物化）。`into_entry` 列出的
/// 材料搬进无清单条目 `{ms}_{safe}`（= 次要件搬走后失败的滞留形态）。
/// 返回 (key, 条目名, 平面位探针)。
struct FlatProbe {
    jsonl: PathBuf,
    pending: PathBuf,
    boundary: PathBuf,
    meta: PathBuf,
    todo: PathBuf,
}

fn seed_flat_stranded(sid: &str, into_entry: &[&str]) -> (String, String, FlatProbe) {
    let pm = nemesis_path::default_path_manager();
    let ws = pm.workspace();
    let key = key_of(sid);
    let safe = nemesis_utils::sanitize::sanitize_path_segment(&key);
    let logs = pm.sessions_log_dir();
    std::fs::create_dir_all(&logs).unwrap();
    let mut row = nemesis_types::channel::InboundMessage::user_ingress(
        "web".to_string(),
        "u".to_string(),
        "c".to_string(),
        "排队一".to_string(),
    );
    row.session_key = key.clone();
    let pending = logs.join(format!("{safe}.pending"));
    std::fs::write(
        &pending,
        format!("{}\n", serde_json::to_string(&row).unwrap()),
    )
    .unwrap();
    nemesis_agent::chat_log::append_chat_log(&key, "user", "存量会话的话");
    let jsonl = logs.join(format!("{safe}.jsonl"));
    assert!(jsonl.is_file(), "夹具前提：存量闸 → append 落平面 jsonl");
    nemesis_agent::chat_log::append_boundary_event(&key, "turn_end", "存量审计一条");
    let boundary = pm.boundary_events_dir().join(format!("{safe}.jsonl"));
    assert!(boundary.is_file(), "夹具前提：boundary 落平面位");
    nemesis_agent::chat_log::write_session_meta_manual(&key, "存量标题");
    let meta = logs.join(format!("{safe}.meta.json"));
    let m = nemesis_agent::chat_log::read_session_meta_full(&key).unwrap();
    assert!(
        m.home_agent_id.is_none() && m.home_type.is_none(),
        "夹具前提：存量纯平面会话（锚未物化）"
    );
    let todo = nemesis_path::session_todo_file_in_workspace(&ws, &key);
    std::fs::create_dir_all(todo.parent().unwrap()).unwrap();
    std::fs::write(&todo, "{\"items\":[\"存量待办\"]}").unwrap();
    let entry_name = format!("1700000000000_{safe}");
    let entry = nemesis_path::resolve_trash_sessions_dir_in_workspace(&ws).join(&entry_name);
    if !into_entry.is_empty() {
        std::fs::create_dir_all(&entry).unwrap();
    }
    for (name, src) in [
        ("boundary.jsonl", &boundary),
        ("meta.json", &meta),
        ("todo.json", &todo),
    ] {
        if into_entry.contains(&name) {
            std::fs::rename(src, entry.join(name)).unwrap();
        }
    }
    (
        key,
        entry_name,
        FlatProbe {
            jsonl,
            pending,
            boundary,
            meta,
            todo,
        },
    )
}

/// BUG-20261220-012 回归（生产寻址面，平面形态滞留条目·删除续作）：上次
/// 删除在 boundary/meta/todo 搬走后失败/崩溃——条目无清单、对话主体仍在
/// 原键。旧实现重试删除另开条目（同键材料分居两份条目）。修复后：续作
/// 同一条目、删除时刻沿用条目原时刻、清单标题取条目内 meta；随后的完整
/// 条目恢复照常（存量会话按缺席定形 typed，材料一致落同一记录根）。
#[tokio::test]
async fn flat_stranded_entry_delete_resumes_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "flatstrand1";
    let (key, entry_name, p) =
        seed_flat_stranded(sid, &["boundary.jsonl", "meta.json", "todo.json"]);

    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["trashed"], serde_json::Value::Bool(true));
    assert_eq!(
        out["trash_entry"],
        serde_json::json!(entry_name),
        "续作原条目，不另开"
    );
    let ws = nemesis_path::default_path_manager().workspace();
    let entry = nemesis_path::resolve_trash_sessions_dir_in_workspace(&ws).join(&entry_name);
    let mut names: Vec<String> = std::fs::read_dir(&entry)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "boundary.jsonl",
            "chat.jsonl",
            "meta.json",
            "pending.sidecar",
            "todo.json",
            "trash.json",
        ],
        "续作 = 原位余下材料并入同一条目"
    );
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(entry.join("trash.json")).unwrap()).unwrap();
    assert_eq!(
        manifest["deleted_at_ms"],
        serde_json::json!(1_700_000_000_000u64)
    );
    assert_eq!(manifest["title"], serde_json::json!("存量标题"));
    assert_eq!(manifest["tree"], serde_json::Value::Bool(false));
    for at in [&p.jsonl, &p.pending, &p.boundary, &p.meta, &p.todo] {
        assert!(!at.exists(), "原位零滞留: {}", at.display());
    }

    let rs = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry_name })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rs["restored"], serde_json::json!(key));
    assert!(nemesis_agent::chat_log::chat_log_exists(&key));
    assert_eq!(
        nemesis_agent::chat_log::session_pending_count(&key),
        1,
        "排队随完整条目回位"
    );
    assert_eq!(
        nemesis_agent::chat_log::read_session_meta_full(&key)
            .unwrap()
            .title
            .as_deref(),
        Some("存量标题"),
        "标题随条目内 meta 回位"
    );
    let _ = nemesis_agent::chat_log::take_session_pending(&key);
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261220-012 回归（生产寻址面，平面形态滞留条目·恢复 = 删除事务
/// 的逆操作）：条目内材料回原键原位、原位材料不动；存量会话不被定形
/// typed（平面位在场 = 记录根仍 GlobalFlat，续聊接着写同一份 jsonl）；条目
/// 清除。旧实现把「原键对话主体在场」报 `conflict:true`（原键恢复永久
/// 卡死）。生产定形闭包与单测注入面语义不同（`log_path` / `boundary_path`
/// 内联定形会给无记录的键物化锚 meta），本用例钉生产行为。
#[tokio::test]
async fn flat_stranded_entry_restore_is_inverse_and_stays_flat() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "flatstrand2";
    let (key, entry_name, p) =
        seed_flat_stranded(sid, &["boundary.jsonl", "meta.json", "todo.json"]);
    let jsonl_before = std::fs::read(&p.jsonl).unwrap();

    let rs = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry_name })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rs["restored"], serde_json::json!(key));
    assert_ne!(
        rs.get("conflict"),
        Some(&serde_json::Value::Bool(true)),
        "原键恢复不得报冲突"
    );
    assert!(p.boundary.is_file(), "boundary 回原位");
    assert!(
        std::fs::read_to_string(&p.boundary)
            .unwrap()
            .contains("存量审计一条"),
    );
    assert_eq!(
        std::fs::read_to_string(&p.todo).unwrap(),
        "{\"items\":[\"存量待办\"]}",
        "todo 回原位，内容不变"
    );
    assert_eq!(
        std::fs::read(&p.jsonl).unwrap(),
        jsonl_before,
        "原位对话主体不动"
    );
    assert_eq!(nemesis_agent::chat_log::session_pending_count(&key), 1);
    assert_eq!(
        nemesis_agent::chat_log::read_session_meta_full(&key)
            .unwrap()
            .title
            .as_deref(),
        Some("存量标题")
    );
    assert_eq!(
        nemesis_agent::chat_log::resolve_session_record_root(&key),
        nemesis_agent::chat_log::RecordRoot::GlobalFlat,
        "恢复不定形：记录根仍是全局平面位"
    );
    let ws = nemesis_path::default_path_manager().workspace();
    assert!(
        !nemesis_path::resolve_trash_sessions_dir_in_workspace(&ws)
            .join(&entry_name)
            .exists(),
        "恢复完成清条目"
    );

    // 恢复后继续用：续聊写在同一份 jsonl 之后（会话不分裂）。
    nemesis_agent::chat_log::append_chat_log(&key, "user", "续聊一句");
    let jsonl_after = std::fs::read(&p.jsonl).unwrap();
    assert!(
        jsonl_after.starts_with(&jsonl_before),
        "续聊追加在存量正文之后"
    );
    assert!(String::from_utf8_lossy(&jsonl_after).contains("续聊一句"));
    let rows = nemesis_agent::chat_log::read_chat_log(&key, 10, None).0;
    let contents: Vec<String> = rows
        .iter()
        .map(|r| r["content"].as_str().unwrap_or_default().to_string())
        .collect();
    assert!(contents.iter().any(|c| c.contains("存量会话的话")));
    assert!(contents.iter().any(|c| c.contains("续聊一句")));
    let _ = nemesis_agent::chat_log::take_session_pending(&key);
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261220-012 回归（生产寻址面，两侧并存诚实拒绝）：滞留期间原位有
/// 同名材料的新写入（boundary 追加 = 会话照常使用的典型形态）——删除续作
/// 与滞留条目恢复都不覆盖、不合并，拒绝并如实点名出路；盘上零变动。
#[tokio::test]
async fn flat_stranded_entry_both_sides_refuses_delete_and_restore() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "flatstrand3";
    let (key, entry_name, p) = seed_flat_stranded(sid, &["boundary.jsonl", "meta.json"]);
    nemesis_agent::chat_log::append_boundary_event(&key, "turn_end", "滞留后新审计");
    assert!(p.boundary.is_file(), "夹具前提：新审计落回平面 boundary");
    let boundary_origin = std::fs::read(&p.boundary).unwrap();
    let jsonl_before = std::fs::read(&p.jsonl).unwrap();
    let ws = nemesis_path::default_path_manager().workspace();
    let entry = nemesis_path::resolve_trash_sessions_dir_in_workspace(&ws).join(&entry_name);
    let boundary_entry = std::fs::read(entry.join("boundary.jsonl")).unwrap();

    let err = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains(&entry_name)
            && err.contains("两侧并存")
            && err.contains("boundary.jsonl")
            && err.contains("恢复")
            && err.contains("清除"),
        "删除续作拒绝并点名两条出路: {err}"
    );
    assert!(
        err.contains("清空原位"),
        "恢复侧同样拒绝并存材料，出路须如实: {err}"
    );
    let err2 = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry_name })),
    )
    .await
    .unwrap_err();
    assert!(
        err2.contains("两侧并存") && err2.contains("boundary.jsonl"),
        "滞留条目恢复拒绝并存材料: {err2}"
    );

    // 盘上零变动：两侧各自原样，条目保留。
    assert_eq!(std::fs::read(&p.boundary).unwrap(), boundary_origin);
    assert_eq!(std::fs::read(&p.jsonl).unwrap(), jsonl_before);
    assert_eq!(
        std::fs::read(entry.join("boundary.jsonl")).unwrap(),
        boundary_entry
    );
    assert!(entry.join("meta.json").is_file());
    assert!(!p.meta.exists());
    let _ = nemesis_agent::chat_log::take_session_pending(&key);
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261220-012 回归（生产寻址面·回滚）：次要件搬移失败（todo 被外部
/// 句柄不带共享删除打开——rename 穿过重试窗口恒败）→ 已进条目的 boundary
/// / meta / 排队回位，对话主体未动，回收站不留条目，会话照常可见。旧实现
/// 无回滚：boundary/meta 遗留无清单条目内，会话报错看似未删实则侧件丢失。
#[cfg(windows)]
#[tokio::test]
async fn flat_delete_sidecar_move_failure_rolls_back_on_production_paths() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "flatstrand4";
    let (key, _entry_name, p) = seed_flat_stranded(sid, &[]);
    let jsonl_before = std::fs::read(&p.jsonl).unwrap();
    let boundary_before = std::fs::read(&p.boundary).unwrap();
    let meta_before = std::fs::read(&p.meta).unwrap();
    let pending_before = std::fs::read(&p.pending).unwrap();
    // share_mode = FILE_SHARE_READ：无 FILE_SHARE_DELETE → rename/delete 恒败。
    let hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&p.todo)
        .unwrap();

    let err = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap_err();
    drop(hold);
    assert!(
        err.contains("已回滚") && !err.contains("回滚未成"),
        "错误文案说明已回滚可重试: {err}"
    );

    // 会话回到删除前：五件原位、字节不变。
    assert_eq!(std::fs::read(&p.boundary).unwrap(), boundary_before);
    assert_eq!(std::fs::read(&p.meta).unwrap(), meta_before);
    assert_eq!(std::fs::read(&p.pending).unwrap(), pending_before);
    assert_eq!(std::fs::read(&p.jsonl).unwrap(), jsonl_before);
    assert!(p.todo.is_file());
    assert!(nemesis_agent::chat_log::chat_log_exists(&key));
    assert_eq!(nemesis_agent::chat_log::session_pending_count(&key), 1);
    let ws = nemesis_path::default_path_manager().workspace();
    let safe = nemesis_utils::sanitize::sanitize_path_segment(&key);
    let trash_root = nemesis_path::resolve_trash_sessions_dir_in_workspace(&ws);
    let leftovers: Vec<String> = std::fs::read_dir(&trash_root)
        .map(|it| {
            it.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.contains(&safe))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "回滚成 = 回收站不留条目: {leftovers:?}"
    );

    // 句柄释放后重试删除 = 正常新事务。
    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["trashed"], serde_json::Value::Bool(true));
    assert!(!p.jsonl.exists() && !p.todo.exists(), "重试删除成功");
    let entry = nemesis_path::resolve_trash_sessions_dir_in_workspace(&ws)
        .join(out["trash_entry"].as_str().unwrap());
    assert!(entry.join("trash.json").is_file());
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261220-013 回归（生产寻址面·恢复续作覆盖）：首次恢复在 chat 搬移
/// 处失败（条目 chat.jsonl 被外部句柄不带共享删除打开——rename 穿过重试
/// 窗口恒败；meta/定形已过 = 会话重新可见），此后生产写入（append 走
/// 记录根，落 typed home）继续发生；续作恢复必须拒绝而不是把条目内旧
/// 副本 rename 到新写入上还报成功。拒绝后按文案路径①清空目标位副本 →
/// 重试完成、条目清除、旧史回位、失败后新写入按「以条目为准」被丢弃。
#[cfg(windows)]
#[tokio::test]
async fn flat_restore_resume_refuses_post_failure_writes_on_production_paths() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "flatresume1";
    let (key, _entry_name, p) = seed_flat_stranded(sid, &[]);

    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    let entry_name = out["trash_entry"].as_str().unwrap().to_string();
    let ws = nemesis_path::default_path_manager().workspace();
    let entry = nemesis_path::resolve_trash_sessions_dir_in_workspace(&ws).join(&entry_name);
    // share_mode = FILE_SHARE_READ：无 FILE_SHARE_DELETE → rename 恒败。
    let hold = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(entry.join("chat.jsonl"))
        .unwrap();
    let err = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry_name })),
    )
    .await
    .unwrap_err();
    drop(hold);
    assert!(
        entry.join("restore-in-progress.json").is_file()
            && entry.join("chat.jsonl").is_file()
            && !p.jsonl.exists(),
        "半途失败形态：条目留标记 + chat 未回位: {err}"
    );

    // 失败后生产写入继续（锚已定形 → 记录根 = typed home）。
    nemesis_agent::chat_log::append_chat_log(&key, "user", "失败后新聊的一句");
    let home_dir = match nemesis_agent::chat_log::resolve_session_record_root(&key) {
        nemesis_agent::chat_log::RecordRoot::SessionHome(h) => h,
        other => panic!("夹具前提：失败后写入落 typed home，实得 {:?}", other),
    };
    let home_chat = home_dir.join(nemesis_path::TYPED_HOME_CHAT_LOG);
    let new_rows_before = std::fs::read(&home_chat).unwrap();
    let entry_before = entry_file_names(&entry);

    let err = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry_name })),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("两侧并存") && err.contains("chat.jsonl"),
        "续作须拒绝并点名并存材料: {err}"
    );
    assert_eq!(entry_file_names(&entry), entry_before, "拒绝不碰条目");
    assert_eq!(
        std::fs::read(&home_chat).unwrap(),
        new_rows_before,
        "拒绝不碰失败后新写入"
    );

    // 文案路径①：备份并清空目标位这几件 → 重试完成（以条目为准）。
    for name in [
        "chat_log.jsonl",
        "boundary.jsonl",
        "replay.jsonl",
        "wip.jsonl",
    ] {
        let f = home_dir.join(name);
        if f.is_file() {
            std::fs::remove_file(&f).unwrap();
        }
    }
    let rs = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry_name })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rs["restored"], serde_json::json!(key));
    assert!(!entry.exists(), "续作完成 = 条目清除");
    let restored = std::fs::read(&home_chat).unwrap();
    let restored_text = String::from_utf8_lossy(&restored);
    assert!(restored_text.contains("存量会话的话"), "旧史回位");
    assert!(
        !restored_text.contains("失败后新聊的一句"),
        "路径①语义 = 丢弃失败后新写入"
    );
    let _ = nemesis_agent::chat_log::take_session_pending(&key);
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// BUG-20261220-013 回归（跨平台·续作两侧并存检测，生产双根读谓词）：
/// 手工摆半途失败态（条目完整 + 恢复标记），生产写入定形 typed home 后
/// 续作必须拒绝（条目内旧副本 ∥ 记录根新写入）；路径②清除条目 = 在世
/// 会话（含失败后新写入）不受影响。单元注入面 `record_home_of` 恒 None
/// 钉不到这族——生产闭包回归钉在此。
#[tokio::test]
async fn flat_restore_resume_refuses_shaped_home_cross_platform() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("nb-home");
    let _g = isolate(&home);
    let ctx = make_ctx(&home);
    let sid = "flatresume2";
    let (key, _entry_name, _p) = seed_flat_stranded(sid, &[]);

    let out = run(
        &ctx,
        "delete",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    let entry_name = out["trash_entry"].as_str().unwrap().to_string();
    let ws = nemesis_path::default_path_manager().workspace();
    let entry = nemesis_path::resolve_trash_sessions_dir_in_workspace(&ws).join(&entry_name);
    std::fs::write(
        entry.join("restore-in-progress.json"),
        format!("{{\"target_key\":\"{key}\"}}"),
    )
    .unwrap();

    // 失败后生产写入定形 typed home。
    nemesis_agent::chat_log::append_chat_log(&key, "user", "失败后新聊的一句");
    let home_dir = match nemesis_agent::chat_log::resolve_session_record_root(&key) {
        nemesis_agent::chat_log::RecordRoot::SessionHome(h) => h,
        other => panic!("夹具前提：失败后写入落 typed home，实得 {:?}", other),
    };
    let home_chat = home_dir.join(nemesis_path::TYPED_HOME_CHAT_LOG);
    let new_rows_before = std::fs::read(&home_chat).unwrap();
    let entry_before = entry_file_names(&entry);

    let err = run(
        &ctx,
        "trash_restore",
        Some(serde_json::json!({ "entry": entry_name })),
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("两侧并存") && err.contains("chat.jsonl"),
        "续作须拒绝并点名并存材料: {err}"
    );
    assert_eq!(entry_file_names(&entry), entry_before, "拒绝不碰条目");
    assert_eq!(
        std::fs::read(&home_chat).unwrap(),
        new_rows_before,
        "拒绝不碰失败后新写入"
    );

    // 文案路径②：放弃条目内旧副本 → 在世会话（含新写入）不受影响。
    run(
        &ctx,
        "trash_purge",
        Some(serde_json::json!({ "entry": entry_name })),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!entry.exists(), "路径② = 条目清除");
    assert!(
        std::str::from_utf8(&std::fs::read(&home_chat).unwrap())
            .unwrap()
            .contains("失败后新聊的一句"),
        "在世会话保留失败后新写入"
    );
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// 条目内文件名清单（排序；无子目录形态）。
fn entry_file_names(entry: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(entry)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}
