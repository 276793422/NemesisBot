//! cluster_service 单测：适配器裸构造 + 未运行时 stop() 的无副作用短路。
//!
//! first_start() / LifecycleService::start() 需要装配完整 cluster agent
//! （build_cluster_agent_loop + tokio spawn + 组件重启），停/起真组件属
//! 结构性（cluster-uat 的 T 系列真机链路覆盖）；这里钉生命周期状态机的
//! 确定性边界。

#![cfg(feature = "cluster")]

use std::sync::Arc;

use nemesis_cluster::types::ClusterConfig;
use nemesis_services::LifecycleService;

use super::*;

#[tokio::test]
async fn new_adapter_reports_not_running() {
    let tmp = tempfile::tempdir().unwrap();
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "test-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    let shared = Arc::new(crate::agent_factory::SharedResources {
        home: tmp.path().to_path_buf(),
        ..Default::default()
    });
    let adapter = ClusterServiceAdapter::new(
        cluster,
        shared,
        tokio::runtime::Handle::current(),
        tmp.path().to_path_buf(),
        Arc::new(ClusterTaskList::new(tmp.path().join("cluster_tasks"))),
        Arc::new(ClusterWorkQueue::new(8)),
        test_persister(),
        None, // 无讨论通道（专属用例自行传入）
        None, // 无回帖失败注记（B.3 失败可见）
        None, // 无发件箱（BUG-20261114-019 停机收口仅在 gateway terminal 链）
    );

    // 固有方法 + trait 实现都报未运行。
    assert!(!ClusterServiceAdapter::is_running(&adapter));
    assert!(!LifecycleService::is_running(&adapter));
}

#[tokio::test]
async fn stop_when_not_running_is_ok_without_side_effects() {
    let tmp = tempfile::tempdir().unwrap();
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "test-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    let shared = Arc::new(crate::agent_factory::SharedResources {
        home: tmp.path().to_path_buf(),
        ..Default::default()
    });
    let adapter = ClusterServiceAdapter::new(
        cluster,
        shared,
        tokio::runtime::Handle::current(),
        tmp.path().to_path_buf(),
        Arc::new(ClusterTaskList::new(tmp.path().join("cluster_tasks"))),
        Arc::new(ClusterWorkQueue::new(8)),
        test_persister(),
        None, // 无讨论通道（专属用例自行传入）
        None, // 无回帖失败注记（B.3 失败可见）
        None, // 无发件箱（BUG-20261114-019 停机收口仅在 gateway terminal 链）
    );

    // 未运行时 stop() 必须短路 Ok（幂等停机），不触碰 cluster 内部。
    LifecycleService::stop(&adapter).expect("stop on !running → Ok");
    assert!(!LifecycleService::is_running(&adapter));
    // 再停一遍仍然 Ok（重复停机幂等）。
    LifecycleService::stop(&adapter).expect("second stop → Ok");
}

// =========================================================================
// 补测（quality-hardening goal 冲刺）：first_start 三分支
// （恢复磁盘任务 + 构建 agent 成功 / 构建失败 lenient）+ LifecycleService
// start/stop 全路径（组件重启 + ClusterRpcTool 使能旗标翻转 + 幂等）。
// 全部离线：Cluster::new 不绑口；discovery 起不来也只是 warn 不致命。
// =========================================================================

use std::sync::atomic::AtomicBool;

use nemesis_cluster::cluster_task::{ClusterTask, TaskSource, TaskStatus};

/// cluster_service 层测试不关心持久化语义（收口语径的专属用例在
/// cluster_agent/tests.rs）——统一 no-op persister。
fn test_persister() -> Arc<dyn nemesis_cluster::rpc::peer_chat_handler::TaskResultPersister> {
    struct NoopPersister;
    impl nemesis_cluster::rpc::peer_chat_handler::TaskResultPersister for NoopPersister {
        fn set_running(&self, _task_id: &str, _source_node: &str) {}
        fn set_result(
            &self,
            _task_id: &str,
            _status: &str,
            _response: &str,
            _error: &str,
            _source_node: &str,
        ) -> Result<(), String> {
            Ok(())
        }
        fn delete(&self, _task_id: &str) -> Result<(), String> {
            Ok(())
        }
    }
    Arc::new(NoopPersister)
}

/// 离线可构建的迷你模型 config（与 agent_factory/tests.rs 同源形态）。
fn write_cluster_model_config(home: &std::path::Path) {
    let cfg = serde_json::json!({
        "agents": { "defaults": { "llm": "mini-model", "max_tool_iterations": 5 } },
        "model_list": [{
            "model_name": "mini-model",
            "model": "testai/mini-model",
            "api_key": "test-key",
            "api_base": "http://127.0.0.1:9",
            "model_tier": "mini"
        }]
    });
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();
}

fn make_pending_task(task_id: &str) -> ClusterTask {
    ClusterTask {
        task_id: task_id.to_string(),
        source: TaskSource {
            node_id: "node-b".to_string(),
            rpc_address: "127.0.0.1:9".to_string(),
            session_key: String::new(),
        },
        status: TaskStatus::Pending,
        content: "hello".to_string(),
        conversation: None,
        waiting_for_task_id: None,
        waiting_tool_call_id: None,
        callback_result: None,
        required_profession: None,
        async_usage_stash: None,
        mandate: None,
        dispatch_generation: None,
        board_unattended: None,
        created_at: chrono::Local::now().to_rfc3339(),
    }
}

/// 双击直启降级语义后，「无 config.json」不再让 agent 构建
/// 失败（工厂降级 NullProvider 装配 Ok，消费者真实存在）。需要确定性
/// 「无 agent 消费者 / handle 缺席」的测试改写损坏的 config.json——
/// load_config Err 是降级后仅存的工厂失败路径（lenient 臂照常可达）。
fn write_corrupt_config(home: &std::path::Path) {
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(home.join("config.json"), "{ not valid json").unwrap();
}

/// 组一个带 ClusterRpcTool 使能旗标的 shared（可观察 start/stop 的旗标翻转）。
fn make_shared_with_flag(home: &std::path::Path) -> Arc<crate::agent_factory::SharedResources> {
    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    Arc::new(crate::agent_factory::SharedResources {
        home: home.to_path_buf(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        cluster_rpc_enabled: parking_lot::RwLock::new(Some(Arc::new(AtomicBool::new(false)))),
        ..Default::default()
    })
}

fn make_adapter(
    home: &std::path::Path,
    task_dir: &std::path::Path,
) -> (
    ClusterServiceAdapter,
    Arc<nemesis_cluster::cluster::Cluster>,
    Arc<crate::agent_factory::SharedResources>,
    Arc<ClusterTaskList>,
    Arc<ClusterWorkQueue>,
    Arc<AtomicBool>,
) {
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "test-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    let shared = make_shared_with_flag(home);
    let flag = shared
        .cluster_rpc_enabled
        .read()
        .clone()
        .expect("flag set above");
    let task_list = Arc::new(ClusterTaskList::new(task_dir));
    let work_queue = Arc::new(ClusterWorkQueue::new(8));
    let adapter = ClusterServiceAdapter::new(
        cluster.clone(),
        shared.clone(),
        tokio::runtime::Handle::current(),
        home.to_path_buf(),
        task_list.clone(),
        work_queue.clone(),
        test_persister(),
        None, // 无讨论通道（专属用例自行传入）
        None, // 无回帖失败注记（B.3 失败可见）
        None, // 无发件箱（BUG-20261114-019 停机收口仅在 gateway terminal 链）
    );
    (adapter, cluster, shared, task_list, work_queue, flag)
}

#[tokio::test]
async fn first_start_with_valid_config_marks_running_and_enables_rpc_tool() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    write_cluster_model_config(&home);
    let (adapter, _cluster, _shared, _tl, _wq, flag) =
        make_adapter(&home, &tmp.path().join("tasks"));

    assert!(!flag.load(std::sync::atomic::Ordering::Relaxed));
    adapter
        .first_start()
        .expect("first_start with valid config");
    assert!(ClusterServiceAdapter::is_running(&adapter));
    assert!(LifecycleService::is_running(&adapter));
    // ClusterRpcTool 使能旗标被置 true。
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
}

#[tokio::test]
async fn first_start_with_bad_config_is_lenient_running_without_agent() {
    let tmp = tempfile::tempdir().unwrap();
    // 损坏 config.json → build_cluster_agent_loop 失败（load_config Err 是
    // 降级语义下仅存的构建失败路径）→ 现行为：handle=None 但 running=true
    // （lenient，不回滚状态）。
    let home = tmp.path().join("home");
    write_corrupt_config(&home);
    let (adapter, _cluster, _shared, _tl, _wq, flag) =
        make_adapter(&home, &tmp.path().join("tasks"));

    adapter
        .first_start()
        .expect("first_start never errors today");
    assert!(
        LifecycleService::is_running(&adapter),
        "lenient: still running"
    );
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_start_recovers_persisted_tasks_and_resubmits_them() {
    let tmp = tempfile::tempdir().unwrap();
    let task_dir = tmp.path().join("tasks");
    std::fs::create_dir_all(&task_dir).unwrap();

    // 种子：前一个进程留下 Pending 任务 + WaitingRemote 任务（磁盘持久化）。
    let seeder = ClusterTaskList::new(&task_dir);
    seeder.create_task(make_pending_task("recover-pending"));
    let mut waiting = make_pending_task("recover-waiting");
    waiting.status = TaskStatus::WaitingRemote;
    seeder.create_task(waiting);
    seeder.persist_to_disk().expect("seed persist must succeed");
    drop(seeder);

    // 用损坏 config 让 agent 构建失败（降级语义下唯一确定性构造）→ 没有
    // agent 消费队列，恢复重提的任务会留在 work queue 里可被直接观察。
    let home = tmp.path().join("home");
    write_corrupt_config(&home);
    let (adapter, _cluster, _shared, task_list, work_queue, _flag) = make_adapter(&home, &task_dir);
    adapter.first_start().expect("first_start");

    // WaitingRemote → Pending 归一化（恢复语义）。
    let restored = task_list.get_task("recover-waiting").expect("restored");
    assert_eq!(restored.status, TaskStatus::Pending);
    assert_eq!(
        task_list.get_task("recover-pending").unwrap().status,
        TaskStatus::Pending
    );

    // 两个恢复任务都被重新提交进 work queue（顺序按提交先后）。
    let mut seen = vec![work_queue.next().await, work_queue.next().await];
    seen.sort();
    assert_eq!(
        seen,
        vec![
            Some("recover-pending".to_string()),
            Some("recover-waiting".to_string())
        ]
    );
    // 注：ClusterWorkQueue 自持 sender，next() 不会返回 None —— 不能断言队列排空。
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn lifecycle_start_stop_flips_flag_and_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    write_cluster_model_config(&home);
    let (adapter, _cluster, _shared, _tl, _wq, flag) =
        make_adapter(&home, &tmp.path().join("tasks"));

    // start：组件重启 + agent spawn + 旗标 true。
    adapter
        .start()
        .expect("start must succeed (offline cluster, no rpc server set)");
    assert!(LifecycleService::is_running(&adapter));
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed));

    // 幂等：already-running 分支。
    adapter.start().expect("second start → Ok skip");

    // stop：旗标 false + running false。
    adapter.stop().expect("stop must succeed");
    assert!(!LifecycleService::is_running(&adapter));
    assert!(!flag.load(std::sync::atomic::Ordering::Relaxed));

    // 幂等：already-stopped 分支。
    adapter.stop().expect("second stop → Ok skip");

    // 停后再 start（重启路径，block_in_place + rt.block_on 全链再来一遍）。
    adapter.start().expect("restart after stop must succeed");
    assert!(LifecycleService::is_running(&adapter));
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
    adapter.stop().expect("final stop");
}

// =========================================================================
// wave_c 补测（coverage 补测批次 C）：first_start / start / stop 的错误与
// 降级臂。
//
// 目标 miss：restore_from_disk 失败 warn（lenient 不致命）、恢复重提撞满
// 队列容量的 submit-Err 分支、start_cluster_components 里 RPC server
// 绑定失败向上传播、shared 无 ClusterRpcTool 旗标（None）时 start/stop
// 全程容忍、agent 构建失败后 stop() 拿不到 handle 的 None 臂。
// 全部离线：LLM 指向 127.0.0.1:9（立即拒绝），UDP/RPC 绑定口冲突用
// 本进程先占端口的方式确定性构造。
// =========================================================================

/// 种子 N 个 Pending 任务并持久化到磁盘（供 restore_from_disk 恢复）。
fn seed_pending_tasks(task_dir: &std::path::Path, ids: &[&str]) {
    let seeder = ClusterTaskList::new(task_dir);
    for id in ids {
        seeder.create_task(make_pending_task(id));
    }
    seeder.persist_to_disk().expect("seed persist must succeed");
}

/// restore_from_disk 读损坏的 tasks.json 索引失败 → first_start 只 warn
/// 不失败（lenient），running 照常置位。
#[tokio::test]
async fn wave_c_first_start_lenient_when_tasks_index_is_corrupt() {
    let tmp = tempfile::tempdir().unwrap();
    let task_dir = tmp.path().join("tasks");
    let index_dir = task_dir.join("cluster");
    std::fs::create_dir_all(&index_dir).unwrap();
    std::fs::write(index_dir.join("tasks.json"), "{{{ corrupt").unwrap();

    // 损坏 config → agent 构建走 lenient 分支（降级语义下唯一确定性构造）；
    // 两处 lenient 叠加也不影响 Ok。
    let home = tmp.path().join("home");
    write_corrupt_config(&home);
    let (adapter, _cluster, _shared, _tl, _wq, _flag) = make_adapter(&home, &task_dir);
    adapter
        .first_start()
        .expect("restore failure must be lenient");
    assert!(LifecycleService::is_running(&adapter));
}

/// 恢复重提背压（2026-11-14 审查发现 A 修复）：容量 8、磁盘上 10 个
/// Pending 任务、无消费者（坏 config → agent 构建失败）→ 前 8 个填满
/// 缓冲，其余在背压 send 上等待（不丢弃）。消费者持续抽水 → 全部 10
/// 个最终入队，零丢失、无重复。旧契约「超出容量即截断丢弃（悬空到
/// 下次重启）」已被背压语义有意取代。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wave_c_first_start_resubmit_overflow_backpressure_delivers_all() {
    const CAPACITY: usize = 8;
    let tmp = tempfile::tempdir().unwrap();
    let task_dir = tmp.path().join("tasks");
    std::fs::create_dir_all(&task_dir).unwrap();
    let ids: Vec<String> = (0..CAPACITY + 2).map(|i| format!("wc-task-{i}")).collect();
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    seed_pending_tasks(&task_dir, &id_refs);

    // 损坏 config → agent 构建失败（降级语义下唯一确定性构造，无消费者）。
    // first_start 的重提走背压 spawn：容量满后阻塞等待腾位。
    let home = tmp.path().join("home");
    write_corrupt_config(&home);
    let (adapter, _cluster, _shared, task_list, work_queue, _flag) = make_adapter(&home, &task_dir);
    adapter.first_start().expect("first_start");

    // 全部恢复成 Pending。
    for id in &ids {
        let t = task_list.get_task(id).expect("restored task present");
        assert_eq!(t.status, TaskStatus::Pending);
    }
    // 背压契约：持续抽水，全部 CAPACITY+2 个最终可抽到（每次 next() 腾出
    // 一格，唤醒一个等待中的 sender）。注意：ClusterWorkQueue 自持 sender，
    // next() 永不返回 None，排空判定必须用超时而非等 None。
    let mut drained = Vec::new();
    for _ in 0..ids.len() + 4 {
        match tokio::time::timeout(std::time::Duration::from_millis(500), work_queue.next()).await {
            Ok(Some(id)) => drained.push(id),
            _ => break,
        }
    }
    assert_eq!(
        drained.len(),
        ids.len(),
        "backpressure must deliver all recovered tasks"
    );
    // 抽到的都是合法任务 id 且无重复。
    drained.sort();
    drained.dedup();
    assert_eq!(drained.len(), ids.len());
    for id in &drained {
        assert!(ids.contains(id), "unexpected id drained: {id}");
    }

    // 清理：停掉可能存在的 agent 任务（本例 agent 未构建，但保持对称）。
    LifecycleService::stop(&adapter).ok();
}

/// start() 里 RPC server 绑定到已被占用的端口 → 错误向上传播为
/// "RPC server start:..."，且 running 保持 false（无半开状态泄漏）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wave_c_start_fails_when_rpc_port_is_already_bound() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    write_cluster_model_config(&home);

    // 先在本进程占住一个端口（最可靠的确定性口冲突构造）。
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let busy_port = blocker.local_addr().unwrap().port();

    let mut cluster = nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "wc-busy-port".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    });
    cluster.set_rpc_server(Arc::new(nemesis_cluster::rpc::server::RpcServer::new(
        nemesis_cluster::rpc::server::RpcServerConfig {
            bind_address: format!("127.0.0.1:{busy_port}"),
            ..Default::default()
        },
    )));
    let cluster = Arc::new(cluster);

    let shared = make_shared_with_flag(&home);
    let task_list = Arc::new(ClusterTaskList::new(tmp.path().join("tasks")));
    let work_queue = Arc::new(ClusterWorkQueue::new(8));
    let adapter = ClusterServiceAdapter::new(
        cluster,
        shared,
        tokio::runtime::Handle::current(),
        home,
        task_list,
        work_queue,
        test_persister(),
        None, // 无讨论通道（专属用例自行传入）
        None, // 无回帖失败注记（B.3 失败可见）
        None, // 无发件箱（BUG-20261114-019 停机收口仅在 gateway terminal 链）
    );

    let err = adapter.start().expect_err("busy rpc port must fail start");
    assert!(
        err.contains("RPC server start"),
        "error must identify the failing component, got: {err}"
    );
    assert!(!LifecycleService::is_running(&adapter));
    drop(blocker);
}

/// shared 没有 ClusterRpcTool 使能旗标（None）+ agent 构建失败（损坏
/// config.json，降级语义下唯一确定性构造）→ start/stop 都要容忍：running
/// 正常翻转，stop 在拿不到 agent handle 时走 None 臂不 panic。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wave_c_lifecycle_tolerates_flagless_shared_and_absent_agent_handle() {
    let tmp = tempfile::tempdir().unwrap();
    write_corrupt_config(tmp.path());
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "wc-flagless".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    // Default shared：cluster_rpc_enabled 为 None。
    let shared = Arc::new(crate::agent_factory::SharedResources {
        home: tmp.path().to_path_buf(),
        ..Default::default()
    });
    assert!(shared.cluster_rpc_enabled.read().is_none());
    let adapter = ClusterServiceAdapter::new(
        cluster,
        shared,
        tokio::runtime::Handle::current(),
        tmp.path().to_path_buf(),
        Arc::new(ClusterTaskList::new(tmp.path().join("tasks"))),
        Arc::new(ClusterWorkQueue::new(8)),
        test_persister(),
        None, // 无讨论通道（专属用例自行传入）
        None, // 无回帖失败注记（B.3 失败可见）
        None, // 无发件箱（BUG-20261114-019 停机收口仅在 gateway terminal 链）
    );

    // agent 构建 lenient-Ok(None) → running=true 但 handle 缺席。
    adapter.start().expect("start with bad config is lenient");
    assert!(LifecycleService::is_running(&adapter));

    // stop：handle.take()==None 的臂 + 旗标缺席的臂都要无害通过。
    adapter.stop().expect("stop tolerates absent handle");
    assert!(!LifecycleService::is_running(&adapter));
}

// =========================================================================
// r10（覆盖率 A 类 miss 补充）：恢复统计的 tracing::info! 参数行。
// tracing 的字段表达式（count = recovered.len() 等）编译进惰性闭包——只有
// 存在已启用 subscriber 时才求值。默认测试进程无 subscriber → info! 外层
// 行被执行而参数行 span 永不执行。本测试先 ensure_default_logger() 安装
// INFO 级 fmt subscriber，再驱动带存量任务的 first_start()，让
// 「Recovered N tasks」事件的字段闭包真实执行。
// =========================================================================

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn r10_first_start_recovery_info_fields_execute_with_subscriber() {
    crate::common::ensure_default_logger();

    let tmp = tempfile::tempdir().unwrap();
    let task_dir = tmp.path().join("tasks");
    std::fs::create_dir_all(&task_dir).unwrap();

    let seeder = ClusterTaskList::new(&task_dir);
    seeder.create_task(make_pending_task("r10-recover-a"));
    let mut waiting = make_pending_task("r10-recover-b");
    waiting.status = TaskStatus::WaitingRemote;
    seeder.create_task(waiting);
    seeder.persist_to_disk().expect("seed persist must succeed");
    drop(seeder);

    // 损坏 config → agent 构建失败 lenient（降级语义下唯一确定性构造），
    // 但恢复分支先行。
    let home = tmp.path().join("home");
    write_corrupt_config(&home);
    let (adapter, _cluster, _shared, _tl, _wq, _flag) = make_adapter(&home, &task_dir);
    adapter.first_start().expect("first_start");

    assert!(
        LifecycleService::is_running(&adapter),
        "first_start 完成后必须置 running"
    );
}

// =========================================================================
// sweep_and_reload_stale_results 链路测试（集群完备性加固：
// 从 first_start 提为自由函数）。真实磁盘目录 + 真实 store：陈旧结果
// （stored_at 8 天前）被 7 天 TTL 清扫删除；新鲜结果留盘并被回载进内存。
// =========================================================================

#[test]
fn sweep_and_reload_sweeps_stale_keeps_and_loads_fresh() {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-g1-sweep-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = nemesis_cluster::task_result_store::TaskResultStore::with_disk_persistence(8, &dir);

    // 陈旧结果：直接写盘（绕过 store 的 now() 时间戳）。
    let stale = serde_json::json!({
        "task_id": "task-stale",
        "action": "peer_chat",
        "result": {"answer": "old"},
        "success": true,
        "stored_at": (chrono::Local::now() - chrono::Duration::days(8)).to_rfc3339(),
    });
    std::fs::write(dir.join("task-stale.json"), stale.to_string()).unwrap();
    // 新鲜结果：经 store 写（内存+盘），随后清内存让回载真正走磁盘。
    store.store_success(
        "task-fresh",
        "peer_chat",
        serde_json::json!({"answer": "new"}),
    );
    store.clear();
    assert!(store.get("task-fresh").is_none(), "前置：内存已清空");

    let (swept, loaded) = super::sweep_and_reload_stale_results(&store);

    assert_eq!(swept, 1, "陈旧结果文件应被清扫");
    assert_eq!(loaded, 1, "新鲜结果文件应被回载");
    assert!(!dir.join("task-stale.json").exists(), "陈旧文件已删");
    assert!(dir.join("task-fresh.json").exists(), "新鲜文件保留");
    let fresh = store.get("task-fresh").expect("新鲜结果已回载进内存");
    assert_eq!(fresh.result["answer"], "new");
    assert!(store.get("task-stale").is_none(), "陈旧结果不复活");
    let _ = std::fs::remove_dir_all(&dir);
}

// =========================================================================
// BUG-20261129-025：rpc_cache/results 运行期午夜清扫单拍动作
// （sweep_stale_results_tick）。循环机制（本地午夜 / terminal 终态令牌
// 等待点 / once-guard）与 spawn_rpc_cache_cleanup 同族先例一致（纯函数
// 调度由 midnight_tests.rs 覆盖）；本测试钉住单拍动作的两个契约：
// ① TTL 同源 RESULT_TTL（7 天界：8 天前陈旧必清、6 天前必留）；
// ② 只 sweep 不 reload（盘上保留文件不得复活进内存）。
// =========================================================================

#[test]
fn sweep_stale_results_tick_sweeps_expired_within_ttl_and_never_reloads() {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-r24-tick-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = nemesis_cluster::task_result_store::TaskResultStore::with_disk_persistence(8, &dir);

    // 陈旧臂：8 天前 stored_at（> 7 天 TTL）→ 必清（直写盘绕过 now 时间戳）。
    let stale = serde_json::json!({
        "task_id": "tick-stale",
        "action": "peer_chat",
        "result": {"answer": "old"},
        "success": true,
        "stored_at": (chrono::Local::now() - chrono::Duration::days(8)).to_rfc3339(),
    });
    std::fs::write(dir.join("tick-stale.json"), stale.to_string()).unwrap();
    // 边界臂：6 天前 stored_at（< 7 天 TTL）→ 必留。
    let recent = serde_json::json!({
        "task_id": "tick-recent",
        "action": "peer_chat",
        "result": {"answer": "aged"},
        "success": true,
        "stored_at": (chrono::Local::now() - chrono::Duration::days(6)).to_rfc3339(),
    });
    std::fs::write(dir.join("tick-recent.json"), recent.to_string()).unwrap();
    // 新鲜臂：经 store 写（内存+盘）。
    store.store_success(
        "tick-fresh",
        "peer_chat",
        serde_json::json!({"answer": "new"}),
    );

    let swept = super::sweep_stale_results_tick(&store);

    assert_eq!(swept, 1, "只有超 TTL 的陈旧文件被清扫");
    assert!(!dir.join("tick-stale.json").exists(), "陈旧文件已删");
    assert!(dir.join("tick-recent.json").exists(), "TTL 界内文件保留");
    assert!(dir.join("tick-fresh.json").exists(), "新鲜文件保留");
    // 契约②：tick 后内存不含 tick-recent——若单拍动作被误加
    // load_from_disk，盘上保留文件会复活进内存，此处变红。
    assert!(
        store.get("tick-recent").is_none(),
        "午夜拍只 sweep 不 reload"
    );
    assert!(store.get("tick-stale").is_none(), "陈旧结果不复活");
    let _ = std::fs::remove_dir_all(&dir);
}

// =========================================================================
// master 重启后从看板在途派发行重建 TaskManager Pending
// =========================================================================

/// 构造带 registry 节点（id=remote-001 / name=worker-1）的 Cluster。
// BUG-20261219-022：消费方全部随 board+cluster 闸，helper 同门（免裁剪配置告警）。
#[cfg(all(feature = "board", feature = "cluster"))]
fn cd4_cluster() -> Arc<nemesis_cluster::cluster::Cluster> {
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "test-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    cluster.register_node(nemesis_cluster::types::ExtendedNodeInfo {
        base: nemesis_types::cluster::NodeInfo {
            id: "remote-001".into(),
            name: "worker-1".into(),
            role: nemesis_types::cluster::NodeRole::Worker,
            address: "10.0.0.2:9000".into(),
            category: "development".into(),
            last_seen: chrono::Local::now().to_rfc3339(),
        },
        status: nemesis_cluster::types::NodeStatus::Online,
        capabilities: vec![],
        tags: Vec::new(),
        addresses: vec![],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });
    cluster
}

#[cfg(all(feature = "board", feature = "cluster"))]
#[test]
fn cd4_rebuild_registers_pending_from_active_dispatches() {
    let tmp = tempfile::tempdir().unwrap();
    let cluster = cd4_cluster();
    let store = std::sync::Arc::new(
        nemesis_board::BoardStore::open(&tmp.path().join("board.db"), "NB").expect("open store"),
    );
    let actor = nemesis_board::Actor::system("test");
    let issue = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "cd4".into(),
            ..Default::default()
        })
        .unwrap();
    // 新行形态：worker_id 已是 real id（写前归一）。
    store
        .insert_dispatch("task-cd4-id", issue.id, "remote-001", &actor)
        .unwrap();
    // 存量行形态：worker_id 是 peer 名（之前的数据）——按名兜底解析。
    store
        .insert_dispatch("task-cd4-name", issue.id, "worker-1", &actor)
        .unwrap();

    let rebuilt =
        super::rebuild_pending_from_board_dispatches(&cluster, &(Some(store.clone()) as _));

    assert_eq!(rebuilt, 2, "两条活跃派发行都应重建");
    let t1 = cluster.task_manager().get_task("task-cd4-id").unwrap();
    assert_eq!(t1.status, nemesis_types::cluster::TaskStatus::Pending);
    assert_eq!(t1.peer_id, "remote-001");
    assert_eq!(t1.action, "peer_chat");
    let t2 = cluster.task_manager().get_task("task-cd4-name").unwrap();
    assert_eq!(
        t2.peer_id, "remote-001",
        "存量 peer 名行应经 canonical 兜底解析为 real id"
    );

    // 幂等：重复调用不重复登记。
    let again = super::rebuild_pending_from_board_dispatches(&cluster, &(Some(store) as _));
    assert_eq!(again, 0, "已登记的行不得重复重建");
    let _ = std::fs::remove_dir_all(tmp.path());
}

#[cfg(all(feature = "board", feature = "cluster"))]
#[test]
fn cd4_rebuild_skips_unresolvable_worker_and_none_store() {
    let tmp = tempfile::tempdir().unwrap();
    let cluster = cd4_cluster();
    let store = std::sync::Arc::new(
        nemesis_board::BoardStore::open(&tmp.path().join("board.db"), "NB").expect("open store"),
    );
    let actor = nemesis_board::Actor::system("test");
    let issue = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "cd4-ghost".into(),
            ..Default::default()
        })
        .unwrap();
    // registry 无此节点的 worker_id → 跳过（留给超时 sweep 既有收口）。
    store
        .insert_dispatch("task-cd4-ghost", issue.id, "ghost-worker", &actor)
        .unwrap();

    // board_store None（board 打开失败形态）→ 直接 0。
    assert_eq!(
        super::rebuild_pending_from_board_dispatches(&cluster, &None),
        0
    );

    let rebuilt = super::rebuild_pending_from_board_dispatches(&cluster, &(Some(store) as _));
    assert_eq!(rebuilt, 0, "身份不可解析的行必须跳过");
    assert!(cluster.task_manager().get_task("task-cd4-ghost").is_none());
    let _ = std::fs::remove_dir_all(tmp.path());
}

// =========================================================================
// wave4 追加（coverage）：续行快照重登记四形态、discussion_inbox Some
// 臂（sender 换入）、 超安全网行 + 空库短路。
// =========================================================================

/// （A 侧重启恢复链路）：first_start 把磁盘续行快照重登记进 TaskManager。
/// 四形态一次钉全：正常快照（Pending + peer/channel/chat 随行）、已登记
/// 防重复、旧格式无 peer_id 跳过、损坏 JSON 跳过。损坏 config 让 agent
/// 构建失败（确定性、不 spawn loop）—— 块在构建之前已跑完，不影响。
#[tokio::test]
async fn g5_first_start_reregisters_pending_continuations_from_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::with_workspace(
        ClusterConfig {
            node_id: "test-node".to_string(),
            bind_address: "127.0.0.1:0".to_string(),
            peers: Vec::new(),
            node_name: String::new(),
        },
        ws.clone(),
    ));

    let snap = |tid: &str, peer: &str| nemesis_agent::ContinuationSnapshot {
        task_id: tid.to_string(),
        messages: "[]".to_string(),
        tool_call_id: "tc-1".to_string(),
        channel: "telegram".to_string(),
        chat_id: "chat-1".to_string(),
        session_key: String::new(),
        peer_id: peer.to_string(),
        image_refs: vec![],
        image_refs_by_user_turn: vec![],
        created_at: "2026-09-25T00:00:00Z".to_string(),
        final_persisted: false,
    };
    let cont = nemesis_agent::ContinuationStore::new(&ws);
    cont.save(&snap("g5-ok", "node-b"))
        .expect("seed ok snapshot");
    cont.save(&snap("g5-oldfmt", ""))
        .expect("seed oldfmt snapshot");
    let cache_dir = nemesis_path::resolve_cluster_rpc_cache_dir_in_workspace(&ws);
    std::fs::write(cache_dir.join("g5-corrupt.json"), "{ not json").expect("seed corrupt");
    // 防重复提交臂：同 id 先手工登记（peer 不同 → 若重提交会被断言抓到）。
    cluster
        .task_manager()
        .submit(nemesis_types::cluster::Task {
            id: "g5-dup".to_string(),
            status: nemesis_types::cluster::TaskStatus::Pending,
            action: "peer_chat".to_string(),
            peer_id: "node-c".to_string(),
            payload: serde_json::json!({}),
            result: None,
            original_channel: String::new(),
            original_chat_id: String::new(),
            created_at: String::new(),
            completed_at: None,
        })
        .expect("pre-register dup");
    cont.save(&snap("g5-dup", "node-c"))
        .expect("seed dup snapshot");

    let home = tmp.path().join("home");
    write_corrupt_config(&home);
    let shared = make_shared_with_flag(&home);
    let adapter = ClusterServiceAdapter::new(
        cluster.clone(),
        shared,
        tokio::runtime::Handle::current(),
        home,
        Arc::new(ClusterTaskList::new(tmp.path().join("tasks"))),
        Arc::new(ClusterWorkQueue::new(8)),
        test_persister(),
        None,
        None, // 无回帖失败注记（B.3 失败可见）
        None, // 无发件箱（BUG-20261114-019）
    );
    adapter.first_start().expect("first_start");

    // 成功臂：Pending 重登记 + 快照字段随行。
    let t = cluster
        .task_manager()
        .get_task("g5-ok")
        .expect("正常快照必须重登记");
    assert_eq!(t.status, nemesis_types::cluster::TaskStatus::Pending);
    assert_eq!(t.peer_id, "node-b");
    assert_eq!(t.original_channel, "telegram");
    assert_eq!(t.original_chat_id, "chat-1");
    // 防重复臂：已登记的保持原样。
    assert_eq!(
        cluster.task_manager().get_task("g5-dup").unwrap().peer_id,
        "node-c",
        "已登记任务不得被快照覆盖重提交"
    );
    // 跳过臂：旧格式（无 peer_id）与损坏 JSON 都不登记。
    assert!(cluster.task_manager().get_task("g5-oldfmt").is_none());
    assert!(cluster.task_manager().get_task("g5-corrupt").is_none());
}

/// discussion_inbox Some 臂：start 前 send 无门（Err），first_start 换入
/// 新 sender 后 send 有门（Ok，rx 由常驻 agent loop 持有）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_start_with_discussion_inbox_wires_sender() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    write_cluster_model_config(&home);
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "test-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    let shared = make_shared_with_flag(&home);
    let inbox = Arc::new(crate::cluster::cluster_agent::DiscussionInbox::new());
    let adapter = ClusterServiceAdapter::new(
        cluster,
        shared,
        tokio::runtime::Handle::current(),
        home,
        Arc::new(ClusterTaskList::new(tmp.path().join("tasks"))),
        Arc::new(ClusterWorkQueue::new(8)),
        test_persister(),
        Some(inbox.clone()),
        None, // 无回帖失败注记（B.3 失败可见）
        None, // 无发件箱（BUG-20261114-019）
    );

    // start 前：sender 未设 → 诚实 Err。
    let ev = nemesis_types::cluster::DiscussionEvent {
        thread_kind: "channel".to_string(),
        thread_id: 1,
        seq: 3,
        ..Default::default()
    };
    assert!(
        inbox.send(ev.clone()).is_err(),
        "start 前 sender 未设必须 Err"
    );

    adapter.first_start().expect("first_start");
    // Some 臂：每次 start 造新管道换入 inbox → send 有门（rx 在常驻 loop 手里）。
    assert!(inbox.send(ev).is_ok(), "start 后必须换入新 sender");
}

/// 残余臂：空库短路（无在途派发行 → 0）+ 超安全网行不登记
/// （安全网压到 0 → 任何 age 都超期，留给派发超时 sweep 收口）。
#[cfg(all(feature = "board", feature = "cluster"))]
#[test]
fn cd4_rebuild_skips_expired_and_empty_store() {
    let tmp = tempfile::tempdir().unwrap();
    let cluster = cd4_cluster();

    // 空库（无在途派发行）→ 0。
    let store_empty = Arc::new(
        nemesis_board::BoardStore::open(&tmp.path().join("b-empty.db"), "NB").expect("open"),
    );
    assert_eq!(
        super::rebuild_pending_from_board_dispatches(&cluster, &(Some(store_empty) as _)),
        0,
        "空库短路"
    );

    // 超安全网行：安全网压到 0 → age 恒超期。
    cluster
        .task_manager()
        .set_pending_timeout(chrono::Duration::zero());
    let store = Arc::new(
        nemesis_board::BoardStore::open(&tmp.path().join("b-exp.db"), "NB").expect("open"),
    );
    let actor = nemesis_board::Actor::system("test");
    let issue = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "cd4-exp".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .insert_dispatch("task-cd4-exp", issue.id, "remote-001", &actor)
        .unwrap();

    let rebuilt = super::rebuild_pending_from_board_dispatches(&cluster, &(Some(store) as _));
    assert_eq!(rebuilt, 0, "超安全网的行不得登记（恢复轮询首 tick 判死）");
    assert!(cluster.task_manager().get_task("task-cd4-exp").is_none());
    let _ = std::fs::remove_dir_all(tmp.path());
}
