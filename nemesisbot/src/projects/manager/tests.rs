//! ProjectLoopManager / 路由纯函数测试（2026-09-08）。
//!
//! 覆盖：route_decision 三值穷举（system 全拒 / 按归属 / 无归属放行）、
//! session_key_from_stem 与 web 扫描端镜像、spawn-stop 生命周期（幂等 +
//! 诚实报错）、start_all 从注册表拉起 + 归属索引重建。

use std::path::PathBuf;
use std::sync::Arc;

use super::{ProjectLoopManager, honest_error_outbound, route_decision, session_key_from_stem};
use crate::agent_factory::SharedResources;
use crate::projects::registry;
use nemesis_types::channel::InboundMessage;
use nemesis_web::handlers::projects::ProjectsBridge as _;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn unique_home(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "nb_proj_mgr_{tag}_{}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        seq
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// mini 档模型 config（provider 离线构造安全，与工厂测试同一形态）。
fn write_mini_model_config(home: &std::path::Path) {
    let cfg = serde_json::json!({
        "agents": { "defaults": { "llm": "mini-model", "max_tool_iterations": 5 } },
        "model_list": [ {
            "model_name": "mini-model",
            "model": "testai/mini-model",
            "api_key": "test-key",
            "api_base": "http://127.0.0.1:9",
            "model_tier": "mini"
        } ]
    });
    std::fs::write(
        home.join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
}

fn msg(channel: &str, session_key: &str) -> InboundMessage {
    InboundMessage::user_ingress(
        channel.to_string(),
        "u1".to_string(),
        "c1".to_string(),
        "hello".to_string(),
    )
    .with_session_key(session_key.to_string())
}

// ---------------------------------------------------------------------------
// route_decision 纯函数（门：system 全拒 / web 按归属 / 无归属放行）
// ---------------------------------------------------------------------------

#[test]
fn route_decision_system_messages_never_reach_project_loops() {
    let m = msg("system", "agent:main:session:whatever");
    assert_eq!(
        route_decision(&m, Some("p_aaaaaaaa")),
        super::RouteDecision::System,
        "system 消息即使带项目归属也必须进主桥（内部回灌语义）"
    );
    assert_eq!(route_decision(&m, None), super::RouteDecision::System);
}

#[test]
fn route_decision_by_ownership() {
    let bound = msg("web", "agent:main:session:bound1");
    assert_eq!(
        route_decision(&bound, Some("p_aaaaaaaa")),
        super::RouteDecision::ToProject("p_aaaaaaaa".to_string()),
        "有归属 → 项目调度转发"
    );
    let unbound = msg("web", "agent:main:session:free1");
    assert_eq!(
        route_decision(&unbound, None),
        super::RouteDecision::ToMain,
        "无归属 → 主桥放行"
    );
    let bound_but_owner_none = msg("web", "agent:main:session:x");
    assert_eq!(
        route_decision(&bound_but_owner_none, None),
        super::RouteDecision::ToMain
    );
    // 非 web 通道同理（telegram 等 IM 通道同一矩阵——按 session_key 归属）。
    let im = msg("telegram", "telegram_12345");
    assert_eq!(
        route_decision(&im, Some("p_bbbbbbbb")),
        super::RouteDecision::ToProject("p_bbbbbbbb".to_string())
    );
    assert_eq!(route_decision(&im, None), super::RouteDecision::ToMain);
}

#[test]
fn route_decision_history_requests_exempt_from_project_routing() {
    // history 只读查询豁免：数据全在主 workspace，
    // 与项目 loop 存亡/忙闲无关——带项目归属也必须回主 loop。
    let mut bound = msg("web", "agent:main:session:projh1");
    bound.content = r#"{"request_id":"rq-1","limit":20}"#.to_string();
    bound
        .metadata
        .insert("request_type".to_string(), "history".to_string());
    assert_eq!(
        route_decision(&bound, Some("p_haaaaaaa")),
        super::RouteDecision::ToMain,
        "history + 项目归属 → 主 loop（不得被项目路由劫持）"
    );
    assert_eq!(
        route_decision(&bound, None),
        super::RouteDecision::ToMain,
        "history + 无归属 → 主 loop（与普通消息同向）"
    );
    // 非 history 的普通消息不受影响（对照：同 session_key 有归属仍进项目）。
    let plain = msg("web", "agent:main:session:projh1");
    assert_eq!(
        route_decision(&plain, Some("p_haaaaaaa")),
        super::RouteDecision::ToProject("p_haaaaaaa".to_string()),
        "豁免只对 request_type=history，普通消息矩阵不变"
    );
}

// ---------------------------------------------------------------------------
// session_key_from_stem（与 nemesis-web 扫描端镜像）
// ---------------------------------------------------------------------------

#[test]
fn session_key_from_stem_mirrors_web_scanner() {
    // web 固定前缀精确还原（保留 sid 内合法下划线）。
    assert_eq!(
        session_key_from_stem("agent_main_session_s1"),
        "agent:main:session:s1"
    );
    assert_eq!(
        session_key_from_stem("agent_main_session_my_sid"),
        "agent:main:session:my_sid",
        "sid 内下划线不能被还原成冒号"
    );
    // 非 web 会话 naive 还原。
    assert_eq!(session_key_from_stem("telegram_12345"), "telegram:12345");
    assert_eq!(session_key_from_stem("cron_foo_bar"), "cron:foo:bar");
}

// ---------------------------------------------------------------------------
// sessions_of（新④ / v3 批次 5：显式 delete_sessions 的枚举面）
// ---------------------------------------------------------------------------

/// 写一份 sidecar meta（裸 fs——枚举面读的就是盘上现状）。
fn put_meta(home: &std::path::Path, stem: &str, body: &str) {
    let dir = home.join("workspace").join("logs").join("session_logs");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{stem}.meta.json")), body).unwrap();
}

#[tokio::test]
async fn sessions_of_enumerates_meta_truth_source_leniently() {
    let home = unique_home("sessions_of");
    let mgr = manager_for(&home);

    // 命中：web 形态 + 非 web 形态，同属 p_x。
    put_meta(
        &home,
        "agent_main_session_a1",
        r#"{"project_id":"p_x","project_path":"/tmp/x"}"#,
    );
    put_meta(&home, "telegram_12345", r#"{"project_id":"p_x"}"#);
    // 排除臂：归属别的项目 / 无 project_id / 损坏 JSON（lenient 跳过）。
    put_meta(&home, "agent_main_session_b1", r#"{"project_id":"p_y"}"#);
    put_meta(&home, "agent_main_session_c1", r#"{"title":"no binding"}"#);
    put_meta(&home, "corrupt_meta", "{not json");
    // jsonl 无 meta：不构成绑定（真相源在 meta），不产生键。
    let dir = home.join("workspace").join("logs").join("session_logs");
    std::fs::write(dir.join("agent_main_session_d1.jsonl"), "{}\n").unwrap();

    let keys = mgr.sessions_of("p_x");
    assert_eq!(
        keys,
        vec![
            "agent:main:session:a1".to_string(),
            "telegram:12345".to_string(),
        ],
        "真相源枚举：命中 p_x 的两份 meta，键经 stem 正推；损坏/无绑定/他属全排除"
    );
    // 空项目 / 目录缺席 = 空表（诚实静默）。
    assert!(mgr.sessions_of("p_missing").is_empty());
}

#[tokio::test]
async fn sessions_of_without_session_logs_dir_is_empty() {
    let home = unique_home("sessions_of_nodir");
    let mgr = manager_for(&home);
    assert!(mgr.sessions_of("p_any").is_empty());
}

// ---------------------------------------------------------------------------
// spawn / stop 生命周期
// ---------------------------------------------------------------------------

fn manager_for(home: &std::path::Path) -> ProjectLoopManager {
    let shared = Arc::new(SharedResources {
        home: home.to_path_buf(),
        ..Default::default()
    });
    let sess_dir = home.join("sessions");
    std::fs::create_dir_all(&sess_dir).unwrap();
    let store = Arc::new(nemesis_agent::session::SessionStore::new_with_storage(
        &sess_dir,
    ));
    ProjectLoopManager::new(shared, store, Arc::new(nemesis_bus::MessageBus::new()))
}

#[tokio::test]
async fn manager_spawn_stop_lifecycle() {
    let home = unique_home("lifecycle");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let mgr = manager_for(&home);

    // 目录消失 → 诚实报错（不 spawn）。
    let ghost = registry::ProjectEntry {
        id: "p_ghost001".to_string(),
        name: "ghost".to_string(),
        path: home.join("no_such_dir"),
        created_at: "2026-09-08T00:00:00Z".to_string(),
        instructions_trusted: true,
        extra_dirs: Vec::new(),
        missing_since: None,
    };
    assert!(mgr.spawn_project(&ghost).is_err());
    assert!(mgr.running_pids().is_empty());

    // 正常 spawn。
    let entry = registry::ProjectEntry {
        id: "p_life0001".to_string(),
        name: "lifecycle".to_string(),
        path: project_dir.clone(),
        created_at: "2026-09-08T00:00:00Z".to_string(),
        instructions_trusted: true,
        extra_dirs: Vec::new(),
        missing_since: None,
    };
    mgr.spawn_project(&entry).expect("spawn succeeds");
    assert_eq!(mgr.running_pids(), vec!["p_life0001".to_string()]);
    assert!(mgr.project_loop("p_life0001").is_some());

    // 幂等：重复 spawn 不产生第二个实例。
    mgr.spawn_project(&entry).expect("idempotent spawn");
    assert_eq!(mgr.running_pids().len(), 1);

    // stop：第一次 true，第二次 false（摘除语义）。
    assert!(mgr.stop_project("p_life0001"));
    assert!(mgr.running_pids().is_empty());
    assert!(mgr.project_loop("p_life0001").is_none());
    assert!(!mgr.stop_project("p_life0001"));
}

// drain 面快照与在跑 loop 一一对应，且经快照可置位
// draining 闸——gateway teardown 对项目 loop 的统一入口闸取数路径
// （此前 teardown stop_all 直接 abort 项目会话在途 turn）。
#[tokio::test]
async fn drain_snapshot_covers_running_loops_and_gates_entry() {
    let home = unique_home("drainsnap");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let mgr = manager_for(&home);
    assert!(mgr.drain_snapshot().is_empty(), "无在跑 loop 时快照为空");

    let entry = registry::ProjectEntry {
        id: "p_drain001".to_string(),
        name: "drain".to_string(),
        path: project_dir.clone(),
        created_at: "2026-10-25T00:00:00Z".to_string(),
        instructions_trusted: true,
        extra_dirs: Vec::new(),
        missing_since: None,
    };
    mgr.spawn_project(&entry).expect("spawn succeeds");
    let snap = mgr.drain_snapshot();
    assert_eq!(
        snap.len(),
        mgr.running_pids().len(),
        "快照覆盖全部在跑 loop"
    );
    for l in &snap {
        assert!(!l.is_draining());
        l.begin_shutdown_drain();
        assert!(l.is_draining(), "经快照置位 draining 闸");
        assert!(
            l.wait_turns_drained(std::time::Duration::from_secs(1))
                .await,
            "空闲 loop 立即排干"
        );
    }
    assert!(mgr.stop_project("p_drain001"));
}

// ---------------------------------------------------------------------------
// start_all（注册表驱动）+ 归属索引
// ---------------------------------------------------------------------------

#[tokio::test]
async fn manager_start_all_and_owner_index() {
    let home = unique_home("startall");
    write_mini_model_config(&home);
    let main_ws = home.join("workspace");
    let real_dir = home.join("proj_real");
    std::fs::create_dir_all(&real_dir).unwrap();

    let shared = Arc::new(SharedResources {
        home: home.clone(),
        ..Default::default()
    });
    let sess_dir = home.join("sessions");
    std::fs::create_dir_all(&sess_dir).unwrap();
    let store = Arc::new(nemesis_agent::session::SessionStore::new_with_storage(
        &sess_dir,
    ));
    let mgr = ProjectLoopManager::new(shared, store, Arc::new(nemesis_bus::MessageBus::new()));
    assert_eq!(
        mgr.registry_path(),
        registry::registry_path(&main_ws).as_path(),
        "manager 的注册表路径必须从主 workspace 派生"
    );

    // 注册表预置 2 项目：一个目录真实、一个先注册后删目录（inactive 形态
    // ——registry 的 create 本身拒绝不存在的目录，删除发生在注册之后）。
    let real = registry::create_project(
        mgr.registry_path(),
        &main_ws,
        "真实项目",
        real_dir.to_str().unwrap(),
        4,
    )
    .expect("create real project");
    let gone_dir = home.join("proj_gone");
    std::fs::create_dir_all(&gone_dir).unwrap();
    let gone = registry::create_project(
        mgr.registry_path(),
        &main_ws,
        "消失项目",
        gone_dir.to_str().unwrap(),
        4,
    )
    .expect("create gone project");
    std::fs::remove_dir_all(&gone_dir).unwrap();

    // 归属 sidecar 预置：一个绑定 real 项目的 web 会话 + 一个无绑定会话。
    let logs_dir = nemesis_path::resolve_session_logs_dir_in_workspace(&main_ws);
    std::fs::create_dir_all(&logs_dir).unwrap();
    let bound_stem = "agent_main_session_bound1";
    std::fs::write(
        logs_dir.join(format!("{bound_stem}.meta.json")),
        serde_json::json!({
            "title": "bound",
            "project_id": real.id,
            "project_path": real.path.to_string_lossy()
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        logs_dir.join(format!("{bound_stem}.jsonl")),
        "{\"role\":\"user\",\"content\":\"hi\",\"timestamp\":\"t\"}\n",
    )
    .unwrap();
    let free_stem = "agent_main_session_free1";
    std::fs::write(
        logs_dir.join(format!("{free_stem}.jsonl")),
        "{\"role\":\"user\",\"content\":\"hi\",\"timestamp\":\"t\"}\n",
    )
    .unwrap();

    // start_all：真实项目拉起、消失项目 warn 跳过、索引建好。
    mgr.start_all();
    assert!(
        mgr.project_loop(&real.id).is_some(),
        "real project loop must run"
    );
    assert!(
        !mgr.running_pids().contains(&gone.id),
        "missing-dir project must be skipped with a warning, not crash startup"
    );

    let bound_key = session_key_from_stem(bound_stem);
    assert_eq!(
        mgr.owner_of(&bound_key).unwrap().as_deref(),
        Some(real.id.as_str())
    );
    assert_eq!(
        mgr.owner_of(&session_key_from_stem(free_stem)).unwrap(),
        None,
        "无 sidecar 的会话不进索引（落对话组）"
    );

    // 增量登记 + 查询。
    mgr.remember_session("agent:main:session:new1", &real.id);
    assert_eq!(
        mgr.owner_of("agent:main:session:new1").unwrap().as_deref(),
        Some(real.id.as_str())
    );

    mgr.stop_all();
    assert!(mgr.running_pids().is_empty());
}

// ---------------------------------------------------------------------------
// 接线面：start_all 起手 sweep（P1-2）——超 TTL 缺失
// 条目在 spawn 循环前老化移除，TTL 内缺失条目保留；orphan_ttl_secs=0
// 关闭老化（外置盘长期离线场景）。
// ---------------------------------------------------------------------------

/// 直改注册表条目的 missing_since（走 save_projects 同一序列化面）。
fn set_missing_since(reg: &std::path::Path, id: &str, ts: Option<chrono::DateTime<chrono::Local>>) {
    let mut file = registry::try_load_projects(reg)
        .expect("registry load")
        .unwrap_or_default();
    for e in file.projects.iter_mut() {
        if e.id == id {
            e.missing_since = ts.map(|t| t.to_rfc3339());
        }
    }
    registry::save_projects(reg, &file).expect("registry save");
}

/// 最小模型 config（含 projects 段；orphan_ttl_secs 按用例给定）。
fn write_config_with_orphan_ttl(home: &std::path::Path, orphan_ttl_secs: u64) {
    let cfg = serde_json::json!({
        "agents": { "defaults": { "llm": "mini-model", "max_tool_iterations": 5 } },
        "model_list": [ {
            "model_name": "mini-model",
            "model": "testai/mini-model",
            "api_key": "test-key",
            "api_base": "http://127.0.0.1:9",
            "model_tier": "mini"
        } ],
        "projects": { "max": 4, "orphan_ttl_secs": orphan_ttl_secs }
    });
    std::fs::write(
        home.join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
}

fn manager_for_home(home: &std::path::Path) -> ProjectLoopManager {
    let shared = Arc::new(SharedResources {
        home: home.to_path_buf(),
        ..Default::default()
    });
    let sess_dir = home.join("sessions");
    std::fs::create_dir_all(&sess_dir).unwrap();
    let store = Arc::new(nemesis_agent::session::SessionStore::new_with_storage(
        &sess_dir,
    ));
    ProjectLoopManager::new(shared, store, Arc::new(nemesis_bus::MessageBus::new()))
}

#[tokio::test]
async fn manager_start_all_sweeps_aged_orphans_before_spawn() {
    let home = unique_home("sweepwire");
    write_config_with_orphan_ttl(&home, 60);
    let main_ws = home.join("workspace");
    std::fs::create_dir_all(&main_ws).unwrap();
    let mgr = manager_for_home(&home);

    // ① 超期孤儿：注册后删目录，直写旧戳（now-1h >> TTL 60s）。
    let gone1 = home.join("proj_aged");
    std::fs::create_dir_all(&gone1).unwrap();
    let aged = registry::create_project(
        mgr.registry_path(),
        &main_ws,
        "超期孤儿",
        gone1.to_str().unwrap(),
        4,
    )
    .expect("create aged project");
    std::fs::remove_dir_all(&gone1).unwrap();
    set_missing_since(
        mgr.registry_path(),
        &aged.id,
        Some(chrono::Local::now() - chrono::Duration::hours(1)),
    );
    // ② TTL 内孤儿：旧戳 now-10s（< TTL 60s）——保留已记时形态。
    let gone2 = home.join("proj_young");
    std::fs::create_dir_all(&gone2).unwrap();
    let young = registry::create_project(
        mgr.registry_path(),
        &main_ws,
        "TTL内孤儿",
        gone2.to_str().unwrap(),
        4,
    )
    .expect("create young project");
    std::fs::remove_dir_all(&gone2).unwrap();
    set_missing_since(
        mgr.registry_path(),
        &young.id,
        Some(chrono::Local::now() - chrono::Duration::seconds(10)),
    );

    // start_all：①在 spawn 循环前被 sweep 老化（不拉起、注册表移除）；
    // ②保留。两条目目录都缺失 → 均不 spawn（缺失目录既有跳过语义）。
    mgr.start_all();
    let after = registry::list_projects(mgr.registry_path());
    assert!(
        !after.iter().any(|e| e.id == aged.id),
        "超 TTL 条目必须在 start_all 起手被老化移除"
    );
    assert!(after.iter().any(|e| e.id == young.id), "TTL 内条目必须保留");
    assert!(
        mgr.project_loop(&aged.id).is_none(),
        "老化条目不得 spawn loop"
    );
    assert!(
        mgr.project_loop(&young.id).is_none(),
        "缺失目录条目不得 spawn loop"
    );
    mgr.stop_all();

    // 0=关闭老化：config 改 0 后再 seed 一条超期戳，新 manager 起手不老化。
    write_config_with_orphan_ttl(&home, 0);
    let gone3 = home.join("proj_kept_off");
    std::fs::create_dir_all(&gone3).unwrap();
    let kept = registry::create_project(
        mgr.registry_path(),
        &main_ws,
        "关闭老化",
        gone3.to_str().unwrap(),
        4,
    )
    .expect("create kept project");
    std::fs::remove_dir_all(&gone3).unwrap();
    set_missing_since(
        mgr.registry_path(),
        &kept.id,
        Some(chrono::Local::now() - chrono::Duration::hours(1)),
    );
    let mgr2 = manager_for_home(&home);
    mgr2.start_all();
    let after2 = registry::list_projects(mgr2.registry_path());
    assert!(
        after2.iter().any(|e| e.id == kept.id),
        "orphan_ttl_secs=0 必须关闭老化（外置盘长期离线场景）"
    );
    assert!(
        mgr2.project_loop(&kept.id).is_none(),
        "关闭老化 ≠ 拉起：缺失目录条目照常跳过"
    );
    mgr2.stop_all();
    assert!(mgr.running_pids().is_empty());
    assert!(mgr2.running_pids().is_empty());
}

// ---------------------------------------------------------------------------
// bind / forget 全路径：sidecar 经 chat_log 全局单例写读——必须先
// 拿 GLOBAL_STATE_LOCK 并把单例 home 重定向到沙箱（crate::tests 纪律；
// Windows-form helper，Linux nightly 不编译此用例）。
#[cfg(windows)] // Windows-form（进程级单例重定向依赖 crate::tests 沙箱 home）
#[tokio::test]
async fn bind_and_forget_session_roundtrip_with_sidecar() {
    let _serial = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let home = crate::tests::singleton_test_home();
    let main_ws = home.join("workspace");
    std::fs::create_dir_all(&main_ws).unwrap();
    let project_dir = home.join("proj_bindfull");
    std::fs::create_dir_all(&project_dir).unwrap();
    let mgr = manager_for(&home);

    let entry = registry::create_project(
        mgr.registry_path(),
        &main_ws,
        "绑定全路径",
        project_dir.to_str().unwrap(),
        4,
    )
    .expect("create project");
    let key = "agent:main:session:bindfull1";

    // bind：unknown id / 注册后删目录（inactive 形态）→ 诚实报错
    // （此两臂不触 sidecar）。
    let err = mgr.bind_session(key, "p_nope000").unwrap_err();
    assert!(
        err.contains("不存在"),
        "unknown id must fail honestly: {err}"
    );
    let ghost_dir = home.join("proj_bindghost");
    std::fs::create_dir_all(&ghost_dir).unwrap();
    let ghost = registry::create_project(
        mgr.registry_path(),
        &main_ws,
        "绑定幽灵",
        ghost_dir.to_str().unwrap(),
        4,
    )
    .expect("create ghost project");
    std::fs::remove_dir_all(&ghost_dir).unwrap();
    let err = mgr.bind_session(key, &ghost.id).unwrap_err();
    assert!(
        err.contains("目录不存在"),
        "missing dir must fail honestly: {err}"
    );
    assert_eq!(mgr.owner_of(key).unwrap(), None, "失败 bind 不得留下索引");

    // bind happy path：索引登记 + sidecar 烧 project 字段（meta 原先不存在
    // ——upsert 语义直接建）。
    mgr.bind_session(key, &entry.id).expect("bind succeeds");
    assert_eq!(
        mgr.owner_of(key).unwrap().as_deref(),
        Some(entry.id.as_str())
    );
    let meta_path = nemesis_path::resolve_session_logs_dir_in_workspace(&main_ws)
        .join(format!("{}.meta.json", key.replace(':', "_")));
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    assert_eq!(meta["project_id"], entry.id.as_str());
    assert_eq!(
        meta["project_path"].as_str().unwrap(),
        entry.path.to_string_lossy().as_ref()
    );

    // forget：索引摘除 + sidecar 归属摘除（title 等保留；meta 文件不删）。
    assert!(mgr.forget_session(key), "首次 forget 返回 true");
    assert_eq!(mgr.owner_of(key).unwrap(), None);
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    assert!(meta.get("project_id").and_then(|v| v.as_str()).is_none());
    assert!(meta.get("project_path").and_then(|v| v.as_str()).is_none());

    // 幂等：再 forget = false（归属已摘，no-op 不空写）。
    assert!(!mgr.forget_session(key), "二次 forget 必须 false");
}

/// remove 后归属保留契约（数据契约审计钉死；曾与 CLAUDE.md
/// 旧表述「owner_of 回 None」相悖——旧表述错误）：remove 只摘 registry
/// 条目 + stop loop，**索引与 sidecar 的 project 字段刻意保留**——前端
/// 「已移除」灰组派生（session.projectId 不在 projects 列表）与同路径再
/// 注册自动收编都依赖它；owner_of 仍回 Some(pid)，可用性闸在消费方
/// （loop_for_session=None → resolve_session_loop 诚实报错）。若误清
/// 绑定，已移除项目的会话会被静默路由进主 loop（工作区边界错位）。
#[cfg(windows)] // Windows-form（进程级单例重定向依赖 crate::tests 沙箱 home）
#[tokio::test]
async fn remove_project_retains_session_binding_contract() {
    use nemesis_web::handlers::projects::ProjectsBridge as _;
    let _serial = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let home = crate::tests::singleton_test_home();
    let main_ws = home.join("workspace");
    std::fs::create_dir_all(&main_ws).unwrap();
    let project_dir = home.join("proj_rmkeep");
    std::fs::create_dir_all(&project_dir).unwrap();
    let mgr = manager_for(&home);

    let entry = registry::create_project(
        mgr.registry_path(),
        &main_ws,
        "移除保留",
        project_dir.to_str().unwrap(),
        4,
    )
    .expect("create project");
    let key = "agent:main:session:rmkeep1";
    mgr.bind_session(key, &entry.id).expect("bind succeeds");
    assert_eq!(
        mgr.owner_of(key).unwrap().as_deref(),
        Some(entry.id.as_str())
    );

    // remove：registry 摘除 + stop loop。绑定（索引 + sidecar）必须保留。
    // （singleton home 是进程内共享沙箱，注册表含其他用例残留——只断言
    // 本条目摘除，不断言全空。）
    mgr.remove(&entry.id).expect("remove ok");
    assert!(
        mgr.list().iter().all(|p| p.id != entry.id),
        "被移除项目不得再出现在注册表"
    );

    assert_eq!(
        mgr.owner_of(key).unwrap().as_deref(),
        Some(entry.id.as_str()),
        "remove 后归属刻意保留（Some(pid)），可用性闸在消费方"
    );
    let meta_path = nemesis_path::resolve_session_logs_dir_in_workspace(&main_ws)
        .join(format!("{}.meta.json", key.replace(':', "_")));
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    assert_eq!(
        meta["project_id"].as_str(),
        Some(entry.id.as_str()),
        "sidecar project_id 保留（前端灰组派生 + 再注册收编依赖）"
    );
    assert!(
        mgr.loop_for_session(&entry.id).is_none(),
        "loop 已停：消费方闸在此接管（诚实报错而非静默回落主 loop）"
    );
}

/// remove 联动清理 agents 镜像记录（真机 E2E 发现的孤儿投影）：
/// registry 摘除后 kind=project 镜像必须同步摘除——否则 agents.list 出现
/// 指向已删项目的幽灵记录，盘上 home 成无主目录。会话绑定刻意保留（上一
/// 契约），两层语义互不越界。
#[cfg(windows)] // Windows-form（进程级单例重定向依赖 crate::tests 沙箱 home）
#[tokio::test]
async fn remove_project_cleans_agent_mirror_record() {
    use nemesis_web::handlers::projects::ProjectsBridge as _;
    let _serial = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let home = crate::tests::singleton_test_home();
    let main_ws = home.join("workspace");
    std::fs::create_dir_all(&main_ws).unwrap();
    let project_dir = home.join("proj_mirrorgone");
    std::fs::create_dir_all(&project_dir).unwrap();
    let mgr = manager_for(&home);

    // 装临时 agents manager（全局槽可替换形态——本测试窗口内 remove 联动
    // 才有落点；槽内残留对其他测试无害：无消费者读它，spawn 路径 sync 走
    // 临时 db 属 warn 降级面）。
    let agents_ws = main_ws.clone();
    let db = nemesis_taskstore::TaskDb::open(&nemesis_path::resolve_tasks_db_path_in_workspace(
        &agents_ws,
    ))
    .expect("tasks db open");
    crate::agents::install_manager(std::sync::Arc::new(crate::agents::AgentManager::from_db(
        agents_ws, db,
    )));

    let entry = registry::create_project(
        mgr.registry_path(),
        &main_ws,
        "镜像清理",
        project_dir.to_str().unwrap(),
        4,
    )
    .expect("create project");

    // 前置：镜像在案（spawn_project 内置 per-entry sync；loop spawn 失败
    // 也不影响本契约——镜像清理独立于 loop 生命周期）。
    let _ = mgr.spawn_project(&entry);
    let agents = crate::agents::manager().expect("agents manager installed");
    assert!(
        agents
            .list()
            .unwrap()
            .iter()
            .any(|r| r.kind == nemesis_taskstore::agents::kind::PROJECT
                && r.project_id.as_deref() == Some(entry.id.as_str())),
        "remove 前：项目镜像记录必须在案"
    );

    // remove：镜像随注册表摘除联动清理。
    mgr.remove(&entry.id).expect("remove ok");
    assert!(
        agents
            .list()
            .unwrap()
            .iter()
            .all(|r| r.project_id.as_deref() != Some(entry.id.as_str())),
        "remove 后：项目镜像记录必须同步摘除（孤儿投影=幽灵记录+无主 home）"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261216-018：重注册同路径项目 = 重新收编死 pid 名下会话
// ---------------------------------------------------------------------------

/// 「同名再注册自动收编」此前只有文案承诺（老化 warn 文本 / registry 注释 /
/// remove 保留绑定注释），无任何实现消费点：重注册产生**新 pid**，旧绑定
/// owner_of 恒指死 pid → 会话永久 unroutable（诚实报错循环），且
/// delete_sessions 级联也回捞不到（sessions_of 按 sidecar project_id 扫描，
/// 新 pid 下为空）。修复 = bridge create 成功后按 sidecar project_path
/// 精确相等回捞**死 pid**（不在当前注册表）名下会话，bind_session 重写
/// 双真相（内存索引 + sidecar）。
#[cfg(windows)] // Windows-form（进程级单例重定向依赖 crate::tests 沙箱 home）
#[tokio::test]
async fn recreate_same_path_project_adopts_orphan_sessions() {
    use nemesis_web::handlers::projects::ProjectsBridge as _;
    let _serial = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let home = crate::tests::singleton_test_home();
    let main_ws = home.join("workspace");
    std::fs::create_dir_all(&main_ws).unwrap();
    let project_dir = home.join("proj_adopt18");
    std::fs::create_dir_all(&project_dir).unwrap();
    let mgr = manager_for(&home);
    let dir_str = project_dir.to_str().unwrap();

    let v1 = mgr.create("收编A", dir_str).expect("create v1");
    let key = "agent:main:session:adopt18";
    mgr.bind_session(key, &v1.id).expect("bind to v1");
    assert_eq!(mgr.owner_of(key).unwrap().as_deref(), Some(v1.id.as_str()));

    mgr.remove(&v1.id).expect("remove v1");
    assert_eq!(
        mgr.owner_of(key).unwrap().as_deref(),
        Some(v1.id.as_str()),
        "remove 后绑定刻意保留（灰组语义）"
    );

    // 重注册同路径 → 新 pid，必须把死 pid 名下会话重新收编。
    let v2 = mgr.create("收编B", dir_str).expect("create v2 (same path)");
    assert_ne!(v1.id, v2.id, "重注册产生新 pid（缺陷形态的成因前置）");
    assert_eq!(
        mgr.owner_of(key).unwrap().as_deref(),
        Some(v2.id.as_str()),
        "重注册后 owner_of 必须指向新 pid（重新收编，而非永久 unroutable）"
    );
    let meta_path = nemesis_path::resolve_session_logs_dir_in_workspace(&main_ws)
        .join(format!("{}.meta.json", key.replace(':', "_")));
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&meta_path).unwrap()).unwrap();
    assert_eq!(
        meta["project_id"].as_str(),
        Some(v2.id.as_str()),
        "sidecar project_id 必须重写到新 pid（delete_sessions 级联可达）"
    );
    let adopted = mgr.sessions_of(&v2.id);
    assert!(
        adopted.iter().any(|k| k == key),
        "sessions_of 必须能看到收编后的会话（级联删除面可达）"
    );

    // 清理（singleton 共享注册表容量卫生）。
    let _ = mgr.remove(&v2.id);
}

// ---------------------------------------------------------------------------
// reload_providers：模型热切联动到在跑项目 loop
// ---------------------------------------------------------------------------

#[tokio::test]
async fn reload_providers_swaps_running_project_loop_model() {
    let home = unique_home("reload");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let mgr = manager_for(&home);
    let entry = registry::ProjectEntry {
        id: "p_reload01".to_string(),
        name: "reload".to_string(),
        path: project_dir.clone(),
        created_at: "2026-09-21T00:00:00Z".to_string(),
        instructions_trusted: true,
        extra_dirs: Vec::new(),
        missing_since: None,
    };
    mgr.spawn_project(&entry).expect("spawn succeeds");
    let pid = entry.id.clone();

    // 起点形态：spawn 读到的默认模型（BUG 修复前项目 loop 永远停在这里）。
    let before = mgr.project_loop(&pid).expect("loop running").active_model();
    assert_eq!(before, "mini-model");

    // 盘上 config 换默认模型（= Dashboard set_default 写盘后的形态）。
    let swapped = serde_json::json!({
        "agents": { "defaults": { "llm": "fresh-model", "max_tool_iterations": 5 } },
        "model_list": [
            {
                "model_name": "fresh-model",
                "model": "testai/fresh-model",
                "api_key": "test-key",
                "api_base": "http://127.0.0.1:9",
                "model_tier": "mini"
            },
            {
                "model_name": "mini-model",
                "model": "testai/mini-model",
                "api_key": "test-key",
                "api_base": "http://127.0.0.1:9",
                "model_tier": "mini"
            }
        ]
    });
    std::fs::write(
        home.join("config.json"),
        serde_json::to_string_pretty(&swapped).unwrap(),
    )
    .unwrap();

    mgr.reload_providers();
    assert_eq!(
        mgr.project_loop(&pid)
            .expect("loop still running after swap")
            .active_model(),
        "fresh-model",
        "reload must hot-swap the running loop to the new default"
    );

    // 解析失败 = 保持现状（绝不把能用的 loop 换成 NullProvider）。
    let broken = serde_json::json!({
        "agents": { "defaults": { "llm": "missing-model" } },
        "model_list": []
    });
    std::fs::write(home.join("config.json"), broken.to_string()).unwrap();
    mgr.reload_providers();
    assert_eq!(
        mgr.project_loop(&pid)
            .expect("loop survives")
            .active_model(),
        "fresh-model",
        "broken config must keep the working provider"
    );

    // config.json 整个消失（读取失败分支）：同样保持现状，不 panic。
    std::fs::remove_file(home.join("config.json")).unwrap();
    mgr.reload_providers();
    assert_eq!(
        mgr.project_loop(&pid)
            .expect("loop survives")
            .active_model(),
        "fresh-model",
        "missing config must keep the working provider"
    );
}

// ---------------------------------------------------------------------------
// restart_all：安全档位/人格热生效联动（stop+spawn 全量重建，2026-12-05）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn restart_all_rebuilds_running_loops_and_skips_stopped() {
    let home = unique_home("restart_all");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let mgr = manager_for(&home);
    let entry = registry::ProjectEntry {
        id: "p_rstall1".to_string(),
        name: "rstall".to_string(),
        path: project_dir.clone(),
        created_at: "2026-12-05T00:00:00Z".to_string(),
        instructions_trusted: true,
        extra_dirs: Vec::new(),
        missing_since: None,
    };
    mgr.spawn_project(&entry).expect("spawn succeeds");
    let pid = entry.id.clone();
    // 注册表落条目（restart_all 经 find_project 查注册表；生产形态
    // start_all 全部从注册表 spawn，fixture 同步落盘对齐）。
    let reg = mgr.registry_path().to_path_buf();
    let mut file = registry::try_load_projects(&reg)
        .expect("registry load")
        .unwrap_or_default();
    file.projects.push(entry.clone());
    registry::save_projects(&reg, &file).expect("registry save");
    let before = mgr.project_loop(&pid).expect("loop running");

    // 全量重启：返回 1（在跑数量），且重建出**新实例**——stop+spawn 序列
    // 真重建（构造期按盘上 config 重新裁决），不是幂等跳过旧 Arc。
    assert_eq!(mgr.restart_all(), 1, "one running loop must be restarted");
    let after = mgr.project_loop(&pid).expect("loop running after restart");
    assert!(
        !Arc::ptr_eq(&before, &after),
        "restart_all must rebuild the loop (new instance), not reuse the old Arc"
    );

    // 未在跑的 loop 不动：显式 stop 后 restart_all = 0（不 resurrect），
    // 与「未在跑的下次 spawn 自然读新 config」语义一致。
    mgr.stop_project(&pid);
    assert_eq!(mgr.restart_all(), 0, "stopped loops must stay stopped");
    assert!(mgr.project_loop(&pid).is_none());
}

#[tokio::test]
async fn restart_all_stops_registry_less_lazy_loops_without_rebuild() {
    let home = unique_home("restart_all_lazy");
    write_mini_model_config(&home);
    let project_dir = home.join("proj_lazy");
    std::fs::create_dir_all(&project_dir).unwrap();
    let mgr = manager_for(&home);
    // board 派发懒装配形态：ensure_project_loop 按 entry 直接 spawn，
    // 注册表**不落条目**（board-{pid} 不在 projects.json）。
    let entry = registry::ProjectEntry {
        id: "board-9".to_string(),
        name: "lazyboard".to_string(),
        path: project_dir.clone(),
        created_at: "2026-12-05T00:00:00Z".to_string(),
        instructions_trusted: true,
        extra_dirs: Vec::new(),
        missing_since: None,
    };
    mgr.spawn_project(&entry).expect("spawn succeeds");
    let pid = entry.id.clone();
    assert!(mgr.project_loop(&pid).is_some(), "lazy loop running");
    // 注册表保持为空（生产 board 命名空间形态）。

    // restart_all：懒装配 loop 仅 stop 摘条目（不重建、不计入返回数）——
    // 下次 ensure_project_loop 按最新 config 懒重建（构造期重新裁决）。
    assert_eq!(
        mgr.restart_all(),
        0,
        "registry-less lazy loops stop without rebuild"
    );
    assert!(
        mgr.project_loop(&pid).is_none(),
        "lazy loop must be stopped (removed) so next use rebuilds with fresh config"
    );
}

// ---------------------------------------------------------------------------
// wave_a：route_one 转发/不可用回路、bridge_should_skip、
// display_label 三级回落、max_projects 读取链、ProjectsBridge list/rename/
// remove 薄委托。
// ---------------------------------------------------------------------------

mod wave_a {
    use super::*;

    /// 自建 manager（暴露 bus 以订阅出站——manager_for 不出 bus）。
    fn manager_with_bus(
        home: &std::path::Path,
    ) -> (ProjectLoopManager, Arc<nemesis_bus::MessageBus>) {
        let shared = Arc::new(SharedResources {
            home: home.to_path_buf(),
            ..Default::default()
        });
        let sess_dir = home.join("sessions");
        std::fs::create_dir_all(&sess_dir).unwrap();
        let store = Arc::new(nemesis_agent::session::SessionStore::new_with_storage(
            &sess_dir,
        ));
        let bus = Arc::new(nemesis_bus::MessageBus::new());
        (ProjectLoopManager::new(shared, store, bus.clone()), bus)
    }

    #[tokio::test]
    async fn route_one_forwards_bound_messages_into_project_channel() {
        let home = unique_home("routeone");
        let (mgr, _bus) = manager_with_bus(&home);
        mgr.remember_session("agent:main:session:fwd1", "p_fwd0001");
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        mgr.insert_test_channel("p_fwd0001", tx);

        let m = msg("web", "agent:main:session:fwd1");
        mgr.route_one(&m).await;
        let got = rx.recv().await.expect("绑定消息必须转发进项目通道");
        assert_eq!(got.session_key, "agent:main:session:fwd1");
        assert_eq!(got.channel, "web");
    }

    #[tokio::test]
    async fn route_one_unroutable_publishes_honest_error_on_bus() {
        let home = unique_home("unroutable");
        let (mgr, bus) = manager_with_bus(&home);
        let mut orx = bus.subscribe_outbound();
        // 归属命中但 channels 表无转发端 → 不可用出站（不静默丢）。
        mgr.remember_session("agent:main:session:gone1", "p_gone001");
        let m = msg("web", "agent:main:session:gone1");
        mgr.route_one(&m).await;
        let out = orx.recv().await.expect("不可用必须出站");
        assert_eq!(out.channel, "web");
        assert_eq!(out.chat_id, "c1");
        assert!(out.content.contains("不可用"), "实际：{}", out.content);
        // BUG-20261126-111：诚实报错必须随行来源会话键（web.rs 投影
        // receive 帧的 session_id 章；丢章=前端 D-3 归属过滤/busy 清算失效，
        // 报错气泡落错面板）。与 loop 侧出站路径同一约定。
        assert_eq!(
            out.meta.session_key.as_deref(),
            Some("agent:main:session:gone1"),
            "不可用出站必须携带来源 session_key"
        );
        // system 消息即使有归属也绝不进项目路径（无出站、无转发）。
        mgr.remember_session("agent:main:session:sys1", "p_gone001");
        let sys = msg("system", "agent:main:session:sys1");
        mgr.route_one(&sys).await;
        assert!(orx.try_recv().is_err(), "system 消息不得产生出站");
    }

    #[tokio::test]
    async fn route_one_closed_receiver_treated_as_unroutable() {
        let home = unique_home("closedtx");
        let (mgr, bus) = manager_with_bus(&home);
        let mut orx = bus.subscribe_outbound();
        mgr.remember_session("agent:main:session:closed1", "p_cls0001");
        let (tx, rx) = tokio::sync::mpsc::channel::<nemesis_types::channel::InboundMessage>(4);
        drop(rx); // 接收端已关（loop 刚 stop 的窗口）
        mgr.insert_test_channel("p_cls0001", tx);
        let m = msg("web", "agent:main:session:closed1");
        mgr.route_one(&m).await;
        let out = orx.recv().await.expect("接收端关闭必须按不可用出站");
        assert!(out.content.contains("不可用"), "实际：{}", out.content);
        // BUG-20261126-111：closed-receiver 臂走同一 send_unroutable 漏斗，
        // session_key 随行约定同验。
        assert_eq!(
            out.meta.session_key.as_deref(),
            Some("agent:main:session:closed1")
        );
    }

    #[tokio::test]
    async fn bridge_should_skip_matches_route_decision_matrix() {
        let home = unique_home("skip");
        let (mgr, _bus) = manager_with_bus(&home);
        // system 永不跳过（主 loop 消费）。
        assert!(!mgr.bridge_should_skip(&msg("system", "agent:main:session:s9")));
        // 无归属放行。
        assert!(!mgr.bridge_should_skip(&msg("web", "agent:main:session:free2")));
        // 归属命中 → 跳过。
        mgr.remember_session("agent:main:session:bound2", "p_skip001");
        assert!(mgr.bridge_should_skip(&msg("web", "agent:main:session:bound2")));
        // history 豁免：即使带归属也不跳（走主 loop 应答）。
        let mut hist = msg("web", "agent:main:session:bound2");
        hist.metadata
            .insert("request_type".to_string(), "history".to_string());
        assert!(!mgr.bridge_should_skip(&hist), "history 不得被项目路由劫持");
    }

    /// display_label 三级回退（注册表名 → sidecar 尾段 → pid）。
    #[cfg(windows)] // Windows-form（进程级单例重定向依赖 crate::tests 沙箱 home）
    #[tokio::test]
    async fn display_label_falls_back_registry_then_sidecar_tail_then_pid() {
        // bind_session 经 chat_log 全局单例烧 sidecar——必须重定向单例 home
        // 并持全局锁（与 bind_and_forget_session_roundtrip_with_sidecar 同纪律）。
        let _serial = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = crate::tests::singleton_test_home();
        let main_ws = home.join("workspace");
        std::fs::create_dir_all(&main_ws).unwrap();
        let shared = Arc::new(SharedResources {
            home: home.clone(),
            ..Default::default()
        });
        let sess_dir = home.join("sessions");
        std::fs::create_dir_all(&sess_dir).unwrap();
        let store = Arc::new(nemesis_agent::session::SessionStore::new_with_storage(
            &sess_dir,
        ));
        let mgr = ProjectLoopManager::new(shared, store, Arc::new(nemesis_bus::MessageBus::new()));

        // ① 注册表名（目录真实的已注册项目）。
        let real_dir = home.join("proj_label_real");
        std::fs::create_dir_all(&real_dir).unwrap();
        let entry = registry::create_project(
            mgr.registry_path(),
            &main_ws,
            "标签真实项目",
            real_dir.to_str().unwrap(),
            4,
        )
        .unwrap();
        assert_eq!(
            mgr.display_label(&entry.id, "agent:main:session:any"),
            "标签真实项目",
            "注册表在时优先注册表名"
        );

        // ② sidecar project_path 尾段（项目已从注册表移除，但会话 sidecar
        //    还烧着绑定路径）。
        let session_key = "agent:main:session:label1x";
        mgr.bind_session(session_key, &entry.id).unwrap();
        registry::remove_project(mgr.registry_path(), &entry.id).unwrap();
        let label_from_sidecar = mgr.display_label(&entry.id, session_key);
        assert_eq!(
            label_from_sidecar,
            real_dir.file_name().unwrap().to_str().unwrap(),
            "注册表摘除后回落到 sidecar 路径尾段"
        );

        // ③ pid 兜底（既无注册表也无 sidecar）。
        assert_eq!(
            mgr.display_label("p_ghost999", "agent:main:session:none"),
            "p_ghost999"
        );
    }

    #[tokio::test]
    async fn max_projects_reads_config_live_with_safe_fallback() {
        let home = unique_home("maxproj");
        let (mgr, _bus) = manager_with_bus(&home);
        // 无 config：读取失败 → 回退默认。
        assert_eq!(
            mgr.max_projects(),
            nemesis_config::ProjectsConfig::default().max
        );
        // 有 config 无 projects 段：同样默认。
        std::fs::write(
            home.join("config.json"),
            r#"{"agents":{"defaults":{"llm":"m"}}}"#,
        )
        .unwrap();
        assert_eq!(
            mgr.max_projects(),
            nemesis_config::ProjectsConfig::default().max
        );
        // projects.max 显式配置：实时生效。
        std::fs::write(
            home.join("config.json"),
            r#"{"agents":{"defaults":{"llm":"m"}},"projects":{"max":9}}"#,
        )
        .unwrap();
        assert_eq!(mgr.max_projects(), 9);
    }

    #[tokio::test]
    async fn projects_bridge_list_rename_remove_roundtrip() {
        use nemesis_web::handlers::projects::ProjectsBridge as _;
        let home = unique_home("bridge");
        let main_ws = home.join("workspace");
        std::fs::create_dir_all(&main_ws).unwrap();
        let (mgr, _bus) = manager_with_bus(&home);
        let dir_a = home.join("proj_bridge_a");
        std::fs::create_dir_all(&dir_a).unwrap();
        let a = registry::create_project(
            mgr.registry_path(),
            &main_ws,
            "桥接A",
            dir_a.to_str().unwrap(),
            4,
        )
        .unwrap();

        // list：条目在、未运行。
        let list = mgr.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, a.id);
        assert!(!list[0].running);

        // rename：名称换、id 不变、running 仍 false。
        let renamed = mgr.rename(&a.id, "桥接A改").expect("rename ok");
        assert_eq!(renamed.id, a.id);
        assert_eq!(renamed.name, "桥接A改");
        assert!(!renamed.running);

        // remove：registry 摘除 + stop（无 loop → false 不炸）。
        let removed = mgr.remove(&a.id).expect("remove ok");
        assert_eq!(removed.id, a.id);
        assert!(!removed.running);
        assert!(mgr.list().is_empty());
        assert!(mgr.remove(&a.id).is_err(), "二次 remove 诚实报错");
    }

    #[tokio::test]
    async fn project_path_and_is_running_and_loop_queries() {
        let home = unique_home("queries");
        let main_ws = home.join("workspace");
        std::fs::create_dir_all(&main_ws).unwrap();
        let (mgr, _bus) = manager_with_bus(&home);
        let dir_q = home.join("proj_q");
        std::fs::create_dir_all(&dir_q).unwrap();
        let q = registry::create_project(
            mgr.registry_path(),
            &main_ws,
            "查询项目",
            dir_q.to_str().unwrap(),
            4,
        )
        .unwrap();
        // 期望值走 canonicalize_for_compare：注册链 canonicalize 存卷上
        // 真实表示，而 tempfile 路径在 8.3 短名启用的卷上是短名（LOCALA~1）
        // ——文字比较会机器相关假红（远端用户名短无 8.3 缩短所以不显）。
        assert_eq!(
            mgr.project_path(&q.id)
                .map(|p| nemesis_path::paths::canonicalize_for_compare(&p)),
            Some(nemesis_path::paths::canonicalize_for_compare(&dir_q)),
        );
        assert_eq!(mgr.project_path("p_nope999"), None);
        assert!(!mgr.is_running(&q.id), "未 spawn = 不在运行");
        assert!(mgr.project_loop(&q.id).is_none());
        assert!(mgr.running_pids().is_empty());
    }
}

// ---------------------------------------------------------------------------
// wave5：ProjectsBridge trait 全委托矩阵（create 发车
// 真跑 run_bus_arc / reload_provider_all 成功形态 swapped>0 / bind·forget·
// owner_of 单例 home 形态）、reload_providers config 坏档臂、
// max_projects Err 回退臂、start_all 目录消失 warn-skip 臂、归属索引重建
// 的坏 sidecar / bound>0 / 空 key 短路臂。
// ---------------------------------------------------------------------------

mod w5r2 {
    use super::*;

    /// 自建 manager（wave_a::manager_with_bus 是子模块私有，这里同款复制）。
    fn manager_with_bus(
        home: &std::path::Path,
    ) -> (ProjectLoopManager, Arc<nemesis_bus::MessageBus>) {
        let shared = Arc::new(SharedResources {
            home: home.to_path_buf(),
            ..Default::default()
        });
        let sess_dir = home.join("sessions");
        std::fs::create_dir_all(&sess_dir).unwrap();
        let store = Arc::new(nemesis_agent::session::SessionStore::new_with_storage(
            &sess_dir,
        ));
        let bus = Arc::new(nemesis_bus::MessageBus::new());
        (ProjectLoopManager::new(shared, store, bus.clone()), bus)
    }

    /// reload_providers：home config.json 坏档 → warn 保持现状（590-594）；
    /// 同一坏档下 max_projects 走 Err 回退默认（271-273）。
    #[tokio::test]
    async fn w5_reload_providers_config_parse_fail_and_max_projects_fallback() {
        let home = unique_home("w5reload");
        let (mgr, _bus) = manager_with_bus(&home);
        std::fs::write(home.join("config.json"), "{ not json").unwrap();
        mgr.reload_providers(); // 不得 panic：warn + return
        assert_eq!(
            mgr.max_projects(),
            nemesis_config::ProjectsConfig::default().max,
            "config 坏档 → 项目上限回退默认"
        );
    }

    /// start_all：注册表条目在、项目目录消失 → spawn_project 诚实报错 →
    /// warn 留痕跳过，不炸启动（153-159）。
    #[tokio::test]
    async fn w5_start_all_warns_and_skips_project_with_missing_dir() {
        let home = unique_home("w5startall");
        let main_ws = home.join("workspace");
        std::fs::create_dir_all(&main_ws).unwrap();
        let (mgr, _bus) = manager_with_bus(&home);
        let real = home.join("proj_w5sa");
        std::fs::create_dir_all(&real).unwrap();
        registry::create_project(
            mgr.registry_path(),
            &main_ws,
            "W5 启动项目",
            real.to_str().unwrap(),
            4,
        )
        .unwrap();
        // 目录消失（注册表条目还在）→ start_all 只能 warn-skip。
        std::fs::remove_dir_all(&real).unwrap();
        mgr.start_all();
        assert!(mgr.running_pids().is_empty(), "目录消失的项目不得在跑");
    }

    /// 归属索引重建：有效 sidecar 命中 + bound>0 汇总（498）；损坏 sidecar
    /// warn 跳过不炸（485-489）；owner_of 空 key 短路（533）；
    /// display_label 空 session_key → sidecar 段短路（407）→ pid 兜底。
    #[tokio::test]
    async fn w5_owner_index_rebuild_arms_and_empty_key_edges() {
        let home = unique_home("w5idx");
        let main_ws = home.join("workspace");
        let logs = nemesis_path::resolve_session_logs_dir_in_workspace(&main_ws);
        std::fs::create_dir_all(&logs).unwrap();
        // 有效绑定（stem 还原 web 形态 key）。
        std::fs::write(logs.join("agent_main_session_w5a.jsonl"), "{}").unwrap();
        std::fs::write(
            logs.join("agent_main_session_w5a.meta.json"),
            r#"{"project_id":"p_w5idx001"}"#,
        )
        .unwrap();
        // 损坏 sidecar（坏 JSON）。
        std::fs::write(logs.join("agent_main_session_w5b.jsonl"), "{}").unwrap();
        std::fs::write(logs.join("agent_main_session_w5b.meta.json"), "{ not json").unwrap();

        let (mgr, _bus) = manager_with_bus(&home);
        mgr.reload_owner_index();
        assert_eq!(
            mgr.owner_of("agent:main:session:w5a").unwrap().as_deref(),
            Some("p_w5idx001"),
            "有效 sidecar 必须进索引"
        );
        assert!(
            mgr.owner_of("agent:main:session:w5b").unwrap().is_none(),
            "坏 sidecar 跳过"
        );
        // 空 key 短路（不走磁盘）。
        assert!(mgr.owner_of("").unwrap().is_none());
        // display_label：注册表 miss + 空 session_key（sidecar 段短路）→ pid 兜底。
        assert_eq!(mgr.display_label("p_w5none1", ""), "p_w5none1");
    }

    /// ProjectsBridge trait 全委托①（独立 home 形态）：create 成功 → 真
    /// spawn 项目 loop（run_bus_arc 任务真被 poll）→ loop_for_session /
    /// project_path / display_label / reload_provider_all（swapped>0）/ remove
    /// 全链。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn w5_bridge_trait_create_spawn_reload_remove_roundtrip() {
        let home = unique_home("w5trait");
        write_mini_model_config(&home); // create 发车需要可解析模型
        let main_ws = home.join("workspace");
        std::fs::create_dir_all(&main_ws).unwrap();
        let (mgr, _bus) = manager_with_bus(&home);
        let mgr = Arc::new(mgr);
        let bridge: &dyn nemesis_web::handlers::projects::ProjectsBridge = &*mgr;

        let dir = home.join("proj_w5_trait");
        std::fs::create_dir_all(&dir).unwrap();
        let info = bridge
            .create("W5 trait 项目", dir.to_str().unwrap())
            .expect("create 成功并立即发车");
        assert!(info.running, "create 返回 running=true");
        assert!(mgr.is_running(&info.id));
        assert!(
            bridge.loop_for_session(&info.id).is_some(),
            "trait loop_for_session 委托到在跑 loop"
        );
        // 同 wave_a：canonicalize_for_compare 消 8.3 短名 vs 长名文字差。
        assert_eq!(
            bridge
                .project_path(&info.id)
                .map(|p| nemesis_path::paths::canonicalize_for_compare(&p)),
            Some(nemesis_path::paths::canonicalize_for_compare(&dir)),
        );

        // 让出发车任务：多线程 runtime 上 poll 到 run_bus_arc 消费循环。
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;

        // 热切联动成功形态：盘上 config 可解析 → 每在跑 loop 热换 provider。
        bridge.reload_provider_all();

        assert_eq!(
            bridge.display_label(&info.id, "agent:main:session:whatever"),
            "W5 trait 项目",
            "trait display_label 注册表名优先"
        );

        let removed = bridge.remove(&info.id).expect("remove ok");
        assert!(!removed.running);
        assert!(!mgr.is_running(&info.id), "remove 必须连带 stop loop");
    }

    /// BUG-20261215-011 回归：loop_for_session 契约「目录消失 = None」的
    /// 运行中臂。缺陷形态——目录运行中被外力删除后 loop 仍驻内存，纯查表
    /// 放行让 resolve_session_loop 单一裁决点（chat.send/审批/提问/rewind）
    /// 照常把 turn 打到已消失的工作区根；而绑定面 bind_session 同状态已
    /// 诚实拒绝。修复 = 目录存在性核查（恢复即自愈，无需移除重建）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn w5_loop_for_session_dir_missing_returns_none_and_self_heals() {
        let home = unique_home("w5dirmiss");
        write_mini_model_config(&home);
        let main_ws = home.join("workspace");
        std::fs::create_dir_all(&main_ws).unwrap();
        let (mgr, _bus) = manager_with_bus(&home);
        let mgr = Arc::new(mgr);
        let bridge: &dyn nemesis_web::handlers::projects::ProjectsBridge = &*mgr;

        let dir = home.join("proj_w5_dirmiss");
        std::fs::create_dir_all(&dir).unwrap();
        let info = bridge
            .create("W5 目录消失项目", dir.to_str().unwrap())
            .expect("create 成功并立即发车");
        assert!(
            bridge.loop_for_session(&info.id).is_some(),
            "目录在场 = Some（基线）"
        );

        // 外力删目录（模拟用户在资源管理器里删掉项目目录）
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            bridge.loop_for_session(&info.id).is_none(),
            "目录消失必须 None（诚实报错面，不许对死根继续 turn）"
        );
        assert!(
            mgr.is_running(&info.id),
            "lenient 不炸 loop：loop 仍驻内存（恢复目录即自愈）"
        );

        // 目录恢复（用户把目录放回原位）→ 自愈回 Some
        std::fs::create_dir_all(&dir).unwrap();
        assert!(
            bridge.loop_for_session(&info.id).is_some(),
            "目录恢复 = 自愈回 Some（无需移除重建项目）"
        );

        let removed = bridge.remove(&info.id).expect("remove ok");
        assert!(!removed.running);
    }

    /// ProjectsBridge trait 全委托②（chat_log 单例 home 形态）：bind_session /
    /// owner_of / forget_session 委托链 + sidecar 烧入/清除联动。
    #[cfg(windows)] // Windows-form（进程级单例重定向依赖 crate::tests 沙箱 home）
    #[tokio::test]
    async fn w5_bridge_trait_bind_owner_forget_delegates() {
        let _serial = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let home = crate::tests::singleton_test_home();
        let main_ws = home.join("workspace");
        std::fs::create_dir_all(&main_ws).unwrap();
        let shared = Arc::new(SharedResources {
            home: home.clone(),
            ..Default::default()
        });
        let sess_dir = home.join("sessions");
        std::fs::create_dir_all(&sess_dir).unwrap();
        let store = Arc::new(nemesis_agent::session::SessionStore::new_with_storage(
            &sess_dir,
        ));
        let mgr = ProjectLoopManager::new(shared, store, Arc::new(nemesis_bus::MessageBus::new()));
        let bridge: &dyn nemesis_web::handlers::projects::ProjectsBridge = &mgr;

        let real_dir = home.join("proj_w5_bind");
        std::fs::create_dir_all(&real_dir).unwrap();
        let entry = registry::create_project(
            mgr.registry_path(),
            &main_ws,
            "W5 绑定项目",
            real_dir.to_str().unwrap(),
            4,
        )
        .unwrap();

        let sk = "agent:main:session:w5bind1";
        bridge.bind_session(sk, &entry.id).expect("bind ok");
        assert_eq!(
            bridge.owner_of(sk).unwrap().as_deref(),
            Some(entry.id.as_str()),
            "bind 后 owner_of 内存索引命中"
        );
        bridge.forget_session(sk);
        assert!(bridge.owner_of(sk).unwrap().is_none(), "forget 后索引清空");
        // 二次 forget：索引已空（bool false）但 trait 委托照常走。
        bridge.forget_session(sk);
    }
}

// ---------------------------------------------------------------------------
// set_trust——注册表 RMW + 在跑 loop 热更新（下一轮
// build_messages 生效；策略读盘上 config）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bridge_set_trust_persists_and_hot_applies_to_live_loop() {
    let home = unique_home("n7trust");
    write_mini_model_config(&home);
    // 盘上策略 = isolated（未受信条目热更新应采它）。
    let mut cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap()).unwrap();
    cfg["projects"] = serde_json::json!({"instruction_trust": "isolated"});
    std::fs::write(
        home.join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();

    // 项目目录必须在主 workspace 之外（create_project 重叠校验）。
    let main_ws = home.join("workspace");
    std::fs::create_dir_all(&main_ws).unwrap();
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let mgr = manager_for(&home);
    // 经注册表创建（set_trust 是 RMW——注册表先要有条目；spawn_project
    // 直塞 entry 不落盘）。
    let entry = registry::create_project(
        mgr.registry_path(),
        &main_ws,
        "trust",
        project_dir.to_str().unwrap(),
        4,
    )
    .expect("create project");
    assert!(entry.instructions_trusted, "新条目缺省受信");
    mgr.spawn_project(&entry).expect("spawn succeeds");
    let reg = mgr.registry_path().to_path_buf();
    let bridge: std::sync::Arc<dyn nemesis_web::handlers::projects::ProjectsBridge> =
        std::sync::Arc::new(mgr);

    // 翻转为 false：返回值 + 盘上 + 在跑 loop 三面一致（loop 采 isolated 策略）。
    let info = bridge.set_trust(&entry.id, false).expect("set_trust ok");
    assert!(!info.instructions_trusted);
    assert!(
        !registry::find_project(&reg, &entry.id)
            .unwrap()
            .instructions_trusted
    );
    let loop_arc = bridge.loop_for_session(&entry.id).expect("loop running");
    assert_eq!(
        loop_arc.instruction_trust(),
        nemesis_agent::workspace_instructions::InstructionTrust::Isolated,
        "热更新按盘上 config 策略（isolated）生效"
    );

    // 翻回 true：loop 回 Trusted。
    let info = bridge.set_trust(&entry.id, true).expect("set_trust ok");
    assert!(info.instructions_trusted);
    assert_eq!(
        loop_arc.instruction_trust(),
        nemesis_agent::workspace_instructions::InstructionTrust::Trusted
    );
}

// ---------------------------------------------------------------------------
// 冲突裁决卡纯函数（feature=vm；真值表钉死「不猜」纪律）
// ---------------------------------------------------------------------------

#[cfg(feature = "vm")]
mod vm_conflict {
    use super::super::{
        ConflictChoice, classify_conflict_answer, conflict_options, conflict_question_text,
    };
    use crate::vm::vm_sync::ConflictFile;

    fn cf(rel: &str) -> ConflictFile {
        ConflictFile {
            rel: rel.to_string(),
            host_sha: "h".repeat(64),
            vm_sha: "v".repeat(64),
            baseline_sha: "b".repeat(64),
        }
    }

    #[test]
    fn conflict_answer_truth_table() {
        let opts = conflict_options();

        // 超时（None）= 取消 + 诚实注记；空/多选 = 取消。
        let (c, note) = classify_conflict_answer(None);
        assert_eq!(c, ConflictChoice::Cancel);
        assert!(note.contains("取消"), "注记应说明已取消: {note}");

        let (c, _) = classify_conflict_answer(Some(&[]));
        assert_eq!(c, ConflictChoice::Cancel);
        let (c, _) = classify_conflict_answer(Some(&[opts[0].clone(), opts[1].clone()]));
        assert_eq!(c, ConflictChoice::Cancel);

        // ①/② 按序号前缀命中（broker respond 按候选原文校验，原文即应答）。
        let (c, note) = classify_conflict_answer(Some(&[opts[0].clone()]));
        assert_eq!(c, ConflictChoice::HostWins);
        assert!(note.is_empty(), "非取消裁决注记恒空");
        let (c, note) = classify_conflict_answer(Some(&[opts[1].clone()]));
        assert_eq!(c, ConflictChoice::KeepVm);
        assert!(note.is_empty());

        // ③ 与答非所列 = 取消。
        let (c, note) = classify_conflict_answer(Some(&[opts[2].clone()]));
        assert_eq!(c, ConflictChoice::Cancel);
        assert!(note.contains("取消"));
        let (c, _) = classify_conflict_answer(Some(&["④ 全都要".to_string()]));
        assert_eq!(c, ConflictChoice::Cancel, "非候选不猜");
    }

    #[test]
    fn conflict_options_numbered_and_mutually_classified() {
        let opts = conflict_options();
        assert_eq!(opts.len(), 3);
        assert!(opts[0].starts_with('①'));
        assert!(opts[1].starts_with('②'));
        assert!(opts[2].starts_with('③'));
        // 选项两两不同（broker 候选集要求）。
        for i in 0..opts.len() {
            for j in i + 1..opts.len() {
                assert_ne!(opts[i], opts[j]);
            }
        }
    }

    #[test]
    fn conflict_question_text_self_contained() {
        let text = conflict_question_text("我的项目", &cf("src/main.rs"));
        assert!(text.contains("我的项目"), "正文应含项目名");
        assert!(text.contains("src/main.rs"), "正文应含冲突文件 rel");
        assert!(text.contains("双改"), "正文应说明双改事实");
    }

    #[test]
    fn conflict_question_ids_unique() {
        let a = super::super::next_conflict_question_id();
        let b = super::super::next_conflict_question_id();
        assert_ne!(a, b);
        assert!(a.starts_with("vm-conflict-"));
    }
}

// ---------------------------------------------------------------------------
// 项目 loop 监督任务体 project_loop_supervisor（BUG-20261126 重设计：
// await 句柄拿真实死因，与主 adapter 同构；2026-11-25 连环误杀事故的
// 项目 loop 侧回归锁群）
// ---------------------------------------------------------------------------

/// panic 任务死亡 → 监督 await 见 Err(is_panic) → 退避后钩子收到 pid。
/// start_paused 虚拟时间自动推进（10s 退避零真实等待）；await 监督任务
/// 本身即可确定性断言。
#[tokio::test(start_paused = true)]
async fn project_supervisor_panic_death_calls_hook_with_pid() {
    use std::sync::atomic::AtomicBool;

    let handle = tokio::spawn(async { panic!("project loop boom") });
    let witness = Arc::new(AtomicBool::new(false));
    let hit = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let hit_for_hook = Arc::clone(&hit);
    let hook: Option<Arc<dyn Fn(&str) + Send + Sync>> = Some(Arc::new(move |pid: &str| {
        hit_for_hook.lock().unwrap().push(pid.to_string());
    }));

    let sup = tokio::spawn(super::project_loop_supervisor(
        "nb-proj-1".to_string(),
        handle,
        witness,
        hook,
    ));
    sup.await.expect("supervisor must exit after acting");
    assert_eq!(*hit.lock().unwrap(), vec!["nb-proj-1".to_string()]);
}

/// 【连环误杀事故核心回归锁】stop_project 的 abort 形态（cancelled）→
/// 监督安静退役，钩子绝不触发。
#[tokio::test(start_paused = true)]
async fn project_supervisor_stop_abort_exits_without_restart() {
    use std::sync::atomic::AtomicBool;

    let handle = tokio::spawn(async { std::future::pending::<()>().await });
    let abort = handle.abort_handle();
    let witness = Arc::new(AtomicBool::new(false));
    let hit = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let hit_for_hook = Arc::clone(&hit);
    let hook: Option<Arc<dyn Fn(&str) + Send + Sync>> = Some(Arc::new(move |pid: &str| {
        hit_for_hook.lock().unwrap().push(pid.to_string());
    }));

    let sup = tokio::spawn(super::project_loop_supervisor(
        "nb-proj-2".to_string(),
        handle,
        witness,
        hook,
    ));
    // 模拟 stop_project 的 abort（经 AbortHandle——生产里句柄所有权在监督手里）。
    abort.abort();
    tokio::time::timeout(std::time::Duration::from_secs(5), sup)
        .await
        .expect("supervisor must retire on cancelled (abort) outcome")
        .expect("supervisor task itself must not panic");
    assert!(
        hit.lock().unwrap().is_empty(),
        "stop abort (cancelled) must NOT trigger restart hook"
    );
}

/// 【正常 stop 收班形态回归锁】自然退出（Ok）+ 本代证词在场 = al.stop()
/// 正常形态 → 安静退役，钩子不触发。
#[tokio::test(start_paused = true)]
async fn project_supervisor_graceful_exit_with_witness_exits_without_restart() {
    use std::sync::atomic::AtomicBool;

    let handle = tokio::spawn(async {});
    let witness = Arc::new(AtomicBool::new(true));
    let hit = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let hit_for_hook = Arc::clone(&hit);
    let hook: Option<Arc<dyn Fn(&str) + Send + Sync>> = Some(Arc::new(move |pid: &str| {
        hit_for_hook.lock().unwrap().push(pid.to_string());
    }));

    let sup = tokio::spawn(super::project_loop_supervisor(
        "nb-proj-3".to_string(),
        handle,
        witness,
        hook,
    ));
    tokio::time::timeout(std::time::Duration::from_secs(5), sup)
        .await
        .expect("supervisor must retire on witnessed graceful exit")
        .expect("supervisor task itself must not panic");
    assert!(
        hit.lock().unwrap().is_empty(),
        "witnessed graceful exit must NOT trigger restart hook"
    );
}

/// 无证词的自然退出（Ok）= 无人叫停的自发退出 → 视同异常死亡，钩子触发。
#[tokio::test(start_paused = true)]
async fn project_supervisor_graceful_exit_without_witness_triggers_restart() {
    use std::sync::atomic::AtomicBool;

    let handle = tokio::spawn(async {});
    let witness = Arc::new(AtomicBool::new(false));
    let hit = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let hit_for_hook = Arc::clone(&hit);
    let hook: Option<Arc<dyn Fn(&str) + Send + Sync>> = Some(Arc::new(move |pid: &str| {
        hit_for_hook.lock().unwrap().push(pid.to_string());
    }));

    let sup = tokio::spawn(super::project_loop_supervisor(
        "nb-proj-4".to_string(),
        handle,
        witness,
        hook,
    ));
    sup.await.expect("supervisor must exit after acting");
    assert_eq!(*hit.lock().unwrap(), vec!["nb-proj-4".to_string()]);
}

/// 无钩子（未装配）+ panic 死亡 → 只留痕臂自行退出不挂。
#[tokio::test(start_paused = true)]
async fn project_supervisor_death_without_hook_exits_cleanly() {
    use std::sync::atomic::AtomicBool;

    let handle = tokio::spawn(async { panic!("boom without hook") });
    let witness = Arc::new(AtomicBool::new(false));
    let sup = tokio::spawn(super::project_loop_supervisor(
        "nb-proj-5".to_string(),
        handle,
        witness,
        None,
    ));
    let _ = sup.await;
}

/// BUG-20261125-018 回归锁：reload 热切的 per-loop workspace 选择——
/// registry 命中 = 项目目录（与初建 build_project_agent_loop 同源，
/// CLI 型 lane 子进程 cwd 消费该字段）；未命中 = 主 workspace 回落
/// （绝不落 gateway cwd）。纯函数两臂语义钉死。
#[test]
fn reload_workspace_for_registry_hit_and_fallback() {
    let mut dirs = std::collections::HashMap::new();
    let proj_a = PathBuf::from("D:/work/project-a");
    dirs.insert("proj-a".to_string(), proj_a.clone());

    // 命中臂：registry 里的项目目录原样返回。
    let hit = super::reload_workspace_for(&dirs, "proj-a", std::path::Path::new("F:/fallback"));
    assert_eq!(hit, proj_a, "registry 命中必须返回项目目录");

    // 回落臂：未知 id（含已移除/孤儿）回落主 workspace，非空不落 gateway cwd。
    let miss = super::reload_workspace_for(&dirs, "gone", std::path::Path::new("F:/fallback"));
    assert_eq!(
        miss,
        PathBuf::from("F:/fallback"),
        "registry 未命中必须回落主 workspace"
    );

    // 空映射 = 全回落（无在册项目的退化形态）。
    let empty = std::collections::HashMap::new();
    let degenerate = super::reload_workspace_for(&empty, "proj-a", std::path::Path::new("W:/ws"));
    assert_eq!(degenerate, PathBuf::from("W:/ws"), "空 registry 全回落");
}

// BUG-20261126-111：诚实报错出站构造单点——session_key 随行约定。
#[test]
fn honest_error_outbound_stamps_session_key_and_skips_empty() {
    // 常规臂：非空键随行（server.rs 剥前缀后投影 receive 帧 session_id）。
    let stamped = honest_error_outbound(
        "web",
        "c1",
        "agent:main:session:abc",
        "⚠ 项目「x」当前不可用（目录缺失或已移除），消息未能投递。",
    );
    assert_eq!(
        stamped.meta.session_key.as_deref(),
        Some("agent:main:session:abc"),
        "非空 session_key 必须随行盖章"
    );
    assert_eq!(stamped.channel, "web");
    assert_eq!(stamped.chat_id, "c1");

    // 空键臂：无会话锚的通道消息保持缺省，不造 Some("")。
    let bare = honest_error_outbound("web", "c2", "", "内容");
    assert!(
        bare.meta.session_key.is_none(),
        "空 session_key 不得造假章 Some(\"\")"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261218-008：stop_project 关闭本项目会话的未决提问卡（共享槽
// per-session drain）——卡不残留到超时窗口，等待方醒来拿 Cancelled。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn stop_project_cancels_pending_question_cards_of_project_sessions() {
    // 方法语法要求 trait 在 scope（ask=QuestionAsker / pending=QuestionResponder）。
    use nemesis_types::agent::{QuestionAsker, QuestionResponder};
    let home = unique_home("stopq");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    let main_ws = home.join("workspace");
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::create_dir_all(&main_ws).unwrap();
    let mgr = manager_for(&home);

    // 共享槽填真 broker（gateway 装配同形态：先建槽后填）。
    let broker = Arc::new(crate::approval::question_broker::WebQuestionBroker::new(
        None,
    ));
    *mgr.shared.question_slot.write() = Some(broker.clone());

    // bind_session 查磁盘注册表——先走 create_project 真注册链（与既有
    // bind 测试同款），再 spawn loop。
    let entry = registry::create_project(
        mgr.registry_path(),
        &main_ws,
        "stopq",
        project_dir.to_str().unwrap(),
        4,
    )
    .expect("create project");
    mgr.spawn_project(&entry).expect("spawn succeeds");
    mgr.bind_session("web:projq1", &entry.id)
        .expect("bind succeeds");

    // 项目会话 pending 提问卡（无超时终级卡形态 = 最强泄漏形态）。
    let (tx, rx) = std::sync::mpsc::channel();
    let b = broker.clone();
    std::thread::spawn(move || {
        let req = nemesis_types::agent::QuestionRequest {
            question_id: "q-stopproj".to_string(),
            question: "继续?".to_string(),
            options: vec!["是".to_string(), "否".to_string()],
            multi: false,
            fields: Vec::new(),
            chat_id: "chat-1".to_string(),
            session_key: "web:projq1".to_string(),
            timeout_secs: 0,
            bypass_auto_approve: true,
        };
        let _ = tx.send(b.ask(req));
    });
    let mut seen = false;
    for _ in 0..100 {
        if !broker.pending().is_empty() {
            seen = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(seen, "setup: pending question card registered");

    assert!(mgr.stop_project(&entry.id));
    match rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .unwrap()
        .unwrap()
    {
        nemesis_types::agent::QuestionOutcome::Cancelled => {}
        other => panic!("stop_project must cancel pending card, got {other:?}"),
    }
    assert!(broker.pending().is_empty(), "stop_project 后不得残留提问卡");
}

// ---：BUG-20261223-054 收编扫描枚举不可信 = warn + 已枚举部分收尾
//      （幂等补偿面：截断会话下次 create 补收；绝不静默吞成空集）---

#[test]
fn adopt_candidates_in_fault_returns_enumerated_prefix() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let meta =
        |pid: &str, path: &str| format!(r#"{{"project_id":"{pid}","project_path":"{path}"}}"#);
    std::fs::write(dir.join("sess_a.meta.json"), meta("dead-1", "D:/proj")).unwrap();
    std::fs::write(dir.join("sess_b.meta.json"), meta("dead-1", "D:/proj")).unwrap();
    std::fs::write(dir.join("sess_c.meta.json"), meta("live-1", "D:/proj")).unwrap();
    std::fs::write(dir.join("sess_d.meta.json"), meta("dead-1", "D:/other")).unwrap();
    std::fs::write(dir.join("unrelated.txt"), b"x").unwrap();
    let live: std::collections::HashSet<String> = ["live-1".to_string()].into_iter().collect();
    let entries = |fault: Option<usize>| -> Vec<std::io::Result<std::fs::DirEntry>> {
        let mut list: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.map_err(|err| std::io::Error::new(err.kind(), err.to_string())))
            .collect();
        list.sort_by_key(|e| e.as_ref().map(|d| d.file_name()).ok());
        if let Some(i) = fault {
            list.insert(
                i,
                Err(std::io::Error::other("injected mid-iteration fault")),
            );
        }
        list
    };
    // 健康对照：恰 a/b 两候选（c 活项目不动、d 路径不等、异名不扫）。
    let healthy = super::adopt_candidates_in(entries(None).into_iter(), &live, "D:/proj");
    assert_eq!(healthy, vec!["sess_a".to_string(), "sess_b".to_string()]);
    // 首项即断 = 空候选（部分收尾语义，不 panic 不静默假装扫全）。
    let truncated = super::adopt_candidates_in(entries(Some(0)).into_iter(), &live, "D:/proj");
    assert!(truncated.is_empty());
}

/// BUG-20261224-002 回归锁：owner_of 三态——sidecar **读不出**（非
/// NotFound）= `Err` 诚实上抛，不得混同「无 sidecar = 无绑定」的
/// `Ok(None)`（静默 None 会把项目会话送进对话组/主 loop = 工作区边界
/// 错位）。注入形态 = meta.json 换同名目录（确定性跨平台读失败）。
#[tokio::test]
async fn owner_of_sidecar_read_error_is_err_not_none() {
    let home = unique_home("ownerof3state");
    write_mini_model_config(&home);
    let main_ws = home.join("workspace");
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        ..Default::default()
    });
    let sess_dir = home.join("sessions");
    std::fs::create_dir_all(&sess_dir).unwrap();
    let store = Arc::new(nemesis_agent::session::SessionStore::new_with_storage(
        &sess_dir,
    ));
    let mgr = ProjectLoopManager::new(shared, store, Arc::new(nemesis_bus::MessageBus::new()));

    let logs_dir = nemesis_path::resolve_session_logs_dir_in_workspace(&main_ws);
    std::fs::create_dir_all(&logs_dir).unwrap();

    // 1) 无 sidecar = Ok(None)（合法无绑定，落对话组）；空 key 短路。
    assert_eq!(
        mgr.owner_of("agent:main:session:absent1").unwrap(),
        None,
        "无 sidecar = 合法无绑定"
    );
    assert_eq!(mgr.owner_of("").unwrap(), None);

    // 2) 有效 sidecar = Ok(Some(pid))。
    let stem_ok = "agent_main_session_boundok";
    std::fs::write(
        logs_dir.join(format!("{stem_ok}.meta.json")),
        serde_json::json!({ "title": "ok", "project_id": "p_ok1", "project_path": "/x" })
            .to_string(),
    )
    .unwrap();
    assert_eq!(
        mgr.owner_of("agent:main:session:boundok")
            .unwrap()
            .as_deref(),
        Some("p_ok1"),
        "有效 sidecar 命中绑定"
    );

    // 3) sidecar 读不出（meta.json 换同名目录）= Err（诚实拒绝），不得混同
    //    None（读不出 ≠ 不存在）。
    let stem_err = "agent_main_session_badread";
    let meta_path = logs_dir.join(format!("{stem_err}.meta.json"));
    std::fs::write(&meta_path, r#"{"project_id":"p_x"}"#).unwrap();
    std::fs::remove_file(&meta_path).unwrap();
    std::fs::create_dir(&meta_path).unwrap();
    let err = mgr.owner_of("agent:main:session:badread").unwrap_err();
    assert!(
        err.contains("sidecar 读取失败"),
        "诚实诊断（非静默无绑定）: {err}"
    );
}
