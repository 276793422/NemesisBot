//! 集群执行面 backend 单元测试（B1.3 投影面 + B1.4 接真受理面）。真实
//! Cluster 实例驱动——**零 start()、零端口、零网络**（注册表投影是纯内
//! 存面，register_node + get_online_peers_excluding_self 无运行时依赖；
//! submit_peer_chat 任务注册纯内存铸造，tasks.rs 同源 sync 安全；bare
//! cluster 无 RPC client → status/submit 沿 fail-closed 语义诚实报错）。

use std::sync::Arc;

use nemesis_cluster::cluster::Cluster;
use nemesis_cluster::types::{ClusterConfig, ExtendedNodeInfo, NodeStatus};
use nemesis_types::cluster::{NodeInfo, NodeRole};

// registry 项走 crate 根路径（它们住在 execution_backend、经 board 模块
// re-export；cluster_backend 自身未引入，子模块 super:: 够不到）。
use crate::handlers::board::{
    BACKEND_REGISTRY_TEST_LOCK, BackendAdmission, BackendCandidate, ClusterExecutionBackend,
    DispatchRequest, ExecutionBackend, clear_execution_backends, execution_backends,
    owner_backend_of_node, register_execution_backend,
};

/// 测试 Cluster（显式 node_id/node_name——断言不依赖测试机身份）。
fn make_cluster() -> Arc<Cluster> {
    Arc::new(Cluster::new(ClusterConfig {
        node_id: "self-node-001".into(),
        bind_address: "127.0.0.1:9000".into(),
        peers: vec![],
        node_name: "self-node".into(),
    }))
}

/// 测试 BoardStore（submit Err 臂漏斗②收账 / 基线推送的档案管线归属
/// 查询的句柄依赖；本文件测试只走 fail-closed 面，store 仅需可打开）。
fn make_store(tag: &str) -> Arc<nemesis_board::BoardStore> {
    let dir = std::env::temp_dir().join(format!(
        "nmb-cluster-backend-tests-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"))
}

/// 种一个指定状态的远端节点进注册表（字段形状对齐 cluster/tests.rs
/// 既有夹具）。
fn seed_peer(cluster: &Cluster, id: &str, name: &str, status: NodeStatus) {
    cluster.register_node(ExtendedNodeInfo {
        base: NodeInfo {
            id: id.into(),
            name: name.into(),
            role: NodeRole::Worker,
            address: "10.0.0.2:9000".into(),
            category: "development".into(),
            last_seen: "2026-11-28T00:00:00+00:00".into(),
        },
        status,
        capabilities: vec!["llm".into()],
        tags: vec!["rust".into()],
        addresses: vec![],
        professions: vec!["dev:cpp".into()],
        tier: Some("big".into()),
        agents: vec![],
        runtime_backend: None,
        node_type: "agent".into(),
        build: String::new(),
        security_level: None,
    });
}

fn req(target: &str) -> DispatchRequest {
    DispatchRequest {
        issue_id: 1,
        issue_number: "NB-1".into(),
        prompt: "p".into(),
        target: target.into(),
        generation: None,
        required_profession: None,
        project_id: None,
        prev_status: nemesis_board::IssueStatus::Backlog,
        prev_assignee: None,
        prev_assignee_id: None,
        board_unattended: false,
    }
}

#[test]
fn declares投影在线节点_字段全链_离线与本机排除() {
    let cluster = make_cluster();
    seed_peer(&cluster, "node-a", "A", NodeStatus::Online);
    seed_peer(&cluster, "node-off", "OFF", NodeStatus::Offline);
    let backend = ClusterExecutionBackend::new_with_store(cluster, make_store("declares"));

    let pool = backend.declares();
    assert_eq!(pool.len(), 1, "离线节点与本机必须排除：{pool:?}");
    let c = &pool[0];
    assert_eq!(c.id, "node-a");
    assert_eq!(c.name, "A");
    assert_eq!(c.role, "worker");
    // tags ∪ category（category 兜底追加——现网投影同款）。
    assert!(c.tags.contains(&"rust".to_string()));
    assert!(c.tags.contains(&"development".to_string()));
    assert_eq!(c.professions, vec!["dev:cpp".to_string()]);
    assert_eq!(c.tier.as_deref(), Some("big"));
    assert_eq!(c.capabilities, vec!["llm".to_string()]);
    assert_eq!(c.runtime_backend, None);
}

#[test]
fn 承接与受理契约面_bare_cluster_fail_closed() {
    let cluster = make_cluster();
    seed_peer(&cluster, "node-a", "A", NodeStatus::Online);
    let backend = ClusterExecutionBackend::new_with_store(cluster, make_store("contract"));

    assert_eq!(backend.id(), "cluster");
    // status（B1.4 ⑥）：bare cluster 无 RPC client = 启动窗口语义，Err
    // fail-fast（生产收编原核心内联预检——无副作用诚实拒绝）。
    let e = backend.status().expect_err("无 client 必须 Err");
    assert!(e.contains("RPC client 未就绪"), "{e}");
    // 容量问询（B1.4 ④）：config 缺席 = 兜底 1（live_board_config 在
    // 测试环境无 config → unwrap_or(1)）。
    assert_eq!(backend.max_inflight("node-a"), Some(1));

    // self 归 local 域，集群不承接；其余目标交候选池归属判定。
    assert_eq!(backend.can_run(&req("self")), Ok(false));
    assert_eq!(backend.can_run(&req("node-a")), Ok(true));

    // file 锚点能力（B1.4 ③）= 本节点谓词（id 或名称，大小写不敏感）。
    assert!(backend.supports_file_anchor("self-node-001"));
    assert!(backend.supports_file_anchor("SELF-NODE"));
    assert!(!backend.supports_file_anchor("node-a"));

    // 受理第一段：begin = submit_peer_chat 纯内存铸造（零网络零 start），
    // 返回可用 task_id。
    let task_id = backend.begin(&req("node-a")).expect("begin 纯内存铸造");
    assert!(!task_id.is_empty());

    // 受理第二段：submit = 基线前置推送（推送器未装配 → Ok(None) 走无
    // 基线路径）→ wire 载荷 → RPC client 问询——bare cluster 无 client
    // = 诚实 Err（fail-closed：任务从未开始，核心漏斗②收账）。
    let e = backend
        .submit(&task_id, req("node-a"))
        .expect_err("无 RPC client 必须 Err");
    assert!(e.contains("RPC client not available"), "{e}");

    // cancel 接真（B1.6：fail_task 委托）——已受理在途 task = true（远端
    // 效果面真实叫停：TaskManager 挂账 → failed + 路由记账）；从未受理
    // 的 id = false 诚实报告（原占位断言形态保留）。
    assert_eq!(backend.cancel(&task_id, "测试叫停"), Ok(true));
    assert_eq!(backend.cancel("task-1", "测试叫停"), Ok(false));
}

#[test]
fn 注册多槽_混源归属路由() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();

    // 极简本地 fake（只撑注册表路由断言；完整 fake 在 execution_backend）。
    struct TinyLocal;
    impl ExecutionBackend for TinyLocal {
        fn id(&self) -> &str {
            "local"
        }
        fn declares(&self) -> Vec<BackendCandidate> {
            vec![BackendCandidate {
                id: "self".into(),
                name: "本机".into(),
                role: "worker".into(),
                tags: vec![],
                capabilities: vec![],
                professions: vec![],
                tier: None,
                runtime_backend: None,
            }]
        }
        fn can_run(&self, req: &DispatchRequest) -> Result<bool, String> {
            Ok(req.target.eq_ignore_ascii_case("self"))
        }
        fn max_inflight(&self, _node_id: &str) -> Option<u32> {
            None
        }
        fn supports_file_anchor(&self, _node_id: &str) -> bool {
            true
        }
        fn begin(&self, _req: &DispatchRequest) -> Result<String, String> {
            Ok("local-x".into())
        }
        fn submit(
            &self,
            _task_id: &str,
            _req: DispatchRequest,
        ) -> Result<BackendAdmission, String> {
            Ok(BackendAdmission {
                canonical_worker: "self".into(),
                baseline_commit: None,
            })
        }
        fn cancel(&self, _task_id: &str, _reason: &str) -> Result<bool, String> {
            Ok(false)
        }
        fn status(&self) -> Result<(), String> {
            Ok(())
        }
    }

    let cluster = make_cluster();
    seed_peer(&cluster, "node-a", "A", NodeStatus::Online);
    register_execution_backend(Arc::new(TinyLocal));
    register_execution_backend(Arc::new(ClusterExecutionBackend::new_with_store(
        cluster,
        make_store("registry"),
    )));

    let snap = execution_backends();
    assert_eq!(snap.len(), 2);
    assert_eq!(snap[0].id(), "local");
    assert_eq!(snap[1].id(), "cluster");

    // 混源归属路由：远端节点归 cluster，本机归 local。
    assert_eq!(
        owner_backend_of_node("node-a").map(|b| b.id().to_string()),
        Some("cluster".into())
    );
    assert_eq!(
        owner_backend_of_node("self").map(|b| b.id().to_string()),
        Some("local".into())
    );
    clear_execution_backends();
}

// ---- 无人值守自动放行旗标下行（BUG 2026-12-03）----

#[test]
fn begin载荷无人值守旗标下行_关时键缺席() {
    let cluster = make_cluster();
    seed_peer(&cluster, "node-a", "A", NodeStatus::Online);
    let backend =
        ClusterExecutionBackend::new_with_store(cluster.clone(), make_store("unattended"));

    // true → begin（submit_peer_chat 纯内存铸造）mints 的任务 payload 顶层
    // 带 board_unattended=true（B 端 peer_chat_handler 按它挂放行守卫）。
    let mut r = req("node-a");
    r.board_unattended = true;
    let task_id = backend.begin(&r).expect("begin 纯内存铸造");
    let minted = cluster
        .task_manager()
        .get_task(&task_id)
        .expect("begin 后任务必须已铸造");
    assert_eq!(
        minted.payload.get("board_unattended"),
        Some(&serde_json::json!(true))
    );

    // false → 键**缺席**（不是 false）：wire 面最小化，旧 B 端无键可读，
    // 兼容语义与「缺键 = None = 旧行为」对齐。
    let task_id_plain = backend.begin(&req("node-a")).expect("begin 第二铸");
    let plain = cluster
        .task_manager()
        .get_task(&task_id_plain)
        .expect("第二铸必须在场");
    assert_eq!(
        plain.payload.get("board_unattended"),
        None,
        "旗标关 = 键缺席（旧 B 端兼容最小面）"
    );

    // submit 臂 wire 键与 begin 臂同一 `req.board_unattended` 驱动（两条
    // 独立 `if req.board_unattended` 注入同形字面量）——bare cluster 无
    // RPC client，submit 在载荷组装后即 fail-closed Err，wire 包不可内省；
    // 本测试断言 begin 面直接钉住，submit 面由同 flag 同形注入保证。
    let _ = backend.cancel(&task_id, "测试收尾");
    let _ = backend.cancel(&task_id_plain, "测试收尾");
}
