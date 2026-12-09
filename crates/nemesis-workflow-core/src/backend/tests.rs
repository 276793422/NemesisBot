//! 执行面注册表单元测试（B1.1；B2.2 随 backend 模块下沉本 crate）。
//! FakeBackend 内联回归锁——真正的全流程自证（FakeBackend 驱动拆解→派发
//! →回灌→收口）在 B1.6（web 侧 fake_flow_tests）。

use std::sync::Arc;

use super::{
    BACKEND_REGISTRY_TEST_LOCK, BackendAdmission, BackendCandidate, DispatchRequest,
    ExecutionBackend, clear_execution_backends, execution_backend_by_id, execution_backends,
    owner_backend_of_node, register_execution_backend,
};

/// 内存假执行体：声明固定候选池，记录 begin/submit/cancel 调用面
/// （B1.6 会把它扩成全流程自证载体；本文件只验证注册表机制本身）。
struct FakeBackend {
    id: &'static str,
    nodes: Vec<(&'static str, &'static str)>, // (node_id, name)
    fail_begin: bool,
    fail_submit: bool,
}

impl FakeBackend {
    fn new(id: &'static str, nodes: Vec<(&'static str, &'static str)>) -> Self {
        Self {
            id,
            nodes,
            fail_begin: false,
            fail_submit: false,
        }
    }

    fn req(issue_id: i64, target: &str) -> DispatchRequest {
        DispatchRequest {
            issue_id,
            issue_number: format!("NB-{issue_id}"),
            prompt: "p".into(),
            target: target.into(),
            generation: Some(7),
            required_profession: None,
            project_id: None,
            prev_status: nemesis_board::IssueStatus::Backlog,
            prev_assignee: None,
            prev_assignee_id: None,
            board_unattended: false,
        }
    }
}

impl ExecutionBackend for FakeBackend {
    fn id(&self) -> &str {
        self.id
    }

    fn declares(&self) -> Vec<BackendCandidate> {
        self.nodes
            .iter()
            .map(|(id, name)| BackendCandidate {
                id: (*id).to_string(),
                name: (*name).to_string(),
                role: "worker".into(),
                tags: vec![],
                capabilities: vec![],
                professions: vec![],
                tier: Some("big".into()),
                runtime_backend: None,
            })
            .collect()
    }

    fn can_run(&self, _req: &DispatchRequest) -> Result<bool, String> {
        Ok(true)
    }

    fn max_inflight(&self, _node_id: &str) -> Option<u32> {
        None
    }

    fn supports_file_anchor(&self, _node_id: &str) -> bool {
        true
    }

    fn begin(&self, _req: &DispatchRequest) -> Result<String, String> {
        if self.fail_begin {
            Err("begin 失败（假执行体脚本）".into())
        } else {
            Ok(format!("{}-t1", self.id))
        }
    }

    fn submit(&self, _task_id: &str, req: DispatchRequest) -> Result<BackendAdmission, String> {
        if self.fail_submit {
            Err("submit 失败（假执行体脚本）".into())
        } else {
            Ok(BackendAdmission {
                canonical_worker: req.target,
                baseline_commit: None,
            })
        }
    }

    fn cancel(&self, task_id: &str, _reason: &str) -> Result<bool, String> {
        Ok(task_id == format!("{}-t1", self.id))
    }

    fn status(&self) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn 注册_快照_按id查找() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(FakeBackend::new("local", vec![("self", "本机")])));
    register_execution_backend(Arc::new(FakeBackend::new(
        "cluster",
        vec![("node-a", "A"), ("node-b", "B")],
    )));

    let snap = execution_backends();
    assert_eq!(snap.len(), 2);
    assert_eq!(snap[0].id(), "local");
    assert_eq!(snap[1].id(), "cluster");

    assert!(execution_backend_by_id("cluster").is_some());
    assert!(execution_backend_by_id("nope").is_none());

    // 候选池归属路由：node-a 归 cluster，self 归 local。
    assert_eq!(
        owner_backend_of_node("node-a").map(|b| b.id().to_string()),
        Some("cluster".into())
    );
    assert_eq!(
        owner_backend_of_node("self").map(|b| b.id().to_string()),
        Some("local".into())
    );
    assert!(owner_backend_of_node("ghost").is_none());
    clear_execution_backends();
}

#[test]
fn 同id重注册原位替换() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(FakeBackend::new("cluster", vec![("node-a", "A")])));
    register_execution_backend(Arc::new(FakeBackend::new("local", vec![("self", "本机")])));
    // 同 id 重注册：原位替换（插入序不变），不追加。
    register_execution_backend(Arc::new(FakeBackend::new("cluster", vec![("node-x", "X")])));
    let snap = execution_backends();
    assert_eq!(snap.len(), 2, "同 id 重注册不得追加槽位");
    assert_eq!(snap[0].id(), "cluster");
    assert_eq!(
        snap[0].declares()[0].id,
        "node-x",
        "原位替换后候选池是新实例的"
    );
    clear_execution_backends();
}

#[test]
fn 受理两段_失败语义面() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    let ok_backend = Arc::new(FakeBackend::new("local", vec![("self", "本机")]));
    let req = FakeBackend::req(1, "self");
    // 正常路径：begin 铸 id，submit 回 canonical 身份。
    let task_id = ok_backend.begin(&req).expect("begin 应成功");
    assert_eq!(task_id, "local-t1");
    let adm = ok_backend
        .submit(&task_id, req.clone())
        .expect("submit 应成功");
    assert_eq!(adm.canonical_worker, "self");
    // cancel 命中自家 task（reason 透传面）。
    assert_eq!(ok_backend.cancel(&task_id, "测试取消").ok(), Some(true));
    assert_eq!(
        ok_backend.cancel("other-task", "测试取消").ok(),
        Some(false)
    );

    // 失败路径：begin Err / submit Err 诚实上抛（调用方分别走派发中止臂 /
    // 漏斗②臂——本测试钉 trait 契约面）。
    let bad_begin = Arc::new(FakeBackend {
        fail_begin: true,
        ..FakeBackend::new("bad-begin", vec![("self", "本机")])
    });
    assert!(bad_begin.begin(&req).is_err());
    let bad_submit = Arc::new(FakeBackend {
        fail_submit: true,
        ..FakeBackend::new("bad-submit", vec![("self", "本机")])
    });
    assert!(bad_submit.submit("bad-submit-t1", req).is_err());
    clear_execution_backends();
}

#[test]
fn 混源候选池合并_顺序稳定() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(FakeBackend::new("cluster", vec![("node-a", "A")])));
    register_execution_backend(Arc::new(FakeBackend::new("local", vec![("self", "本机")])));
    // Σ declares = 混源池（插入序稳定）；matcher 消费前合并即可。
    let merged: Vec<BackendCandidate> = execution_backends()
        .iter()
        .flat_map(|b| b.declares())
        .collect();
    let ids: Vec<&str> = merged.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, vec!["node-a", "self"]);
    clear_execution_backends();
}

/// can_run 脚本化假执行体：复刻生产两个执行面的问询形态——
/// `claim_all_but_self` = 集群 backend 镜像（「非 self 全承接」，正是把
/// 本地词误认领的探针形态）；`claim_local_words` = 本地执行器镜像
/// （parse_local_receiver 承接 self / expert:*）。
struct ScriptedBackend {
    id: &'static str,
    nodes: Vec<(&'static str, &'static str)>,
    claim_all_but_self: bool,
    claim_local_words: bool,
}

impl ExecutionBackend for ScriptedBackend {
    fn id(&self) -> &str {
        self.id
    }

    fn declares(&self) -> Vec<BackendCandidate> {
        self.nodes
            .iter()
            .map(|(id, name)| BackendCandidate {
                id: (*id).to_string(),
                name: (*name).to_string(),
                role: "worker".into(),
                tags: vec![],
                capabilities: vec![],
                professions: vec![],
                tier: Some("big".into()),
                runtime_backend: None,
            })
            .collect()
    }

    fn can_run(&self, req: &DispatchRequest) -> Result<bool, String> {
        if self.claim_all_but_self {
            return Ok(!req.target.eq_ignore_ascii_case("self"));
        }
        if self.claim_local_words {
            return Ok(crate::dispatch::parse_local_receiver(&req.target).is_some());
        }
        Ok(false)
    }

    fn max_inflight(&self, _node_id: &str) -> Option<u32> {
        None
    }

    fn supports_file_anchor(&self, _node_id: &str) -> bool {
        false
    }

    fn begin(&self, _req: &DispatchRequest) -> Result<String, String> {
        Ok(format!("{}-t1", self.id))
    }

    fn submit(&self, _task_id: &str, req: DispatchRequest) -> Result<BackendAdmission, String> {
        Ok(BackendAdmission {
            canonical_worker: req.target,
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

#[test]
fn owning_backend_本地词单点路由_探针不误认领() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    // 复刻生产装配序（post_agent.rs：集群 backend 先注册、本地执行器后注册
    // ——旧形态下探针按注册序取首个承接者，集群胜出 = BUG-20261202-010 根因面）。
    register_execution_backend(Arc::new(ScriptedBackend {
        id: "cluster",
        nodes: vec![("node-a", "A")],
        claim_all_but_self: true,
        claim_local_words: false,
    }));
    register_execution_backend(Arc::new(ScriptedBackend {
        id: "local",
        nodes: vec![("self", "本机")],
        claim_all_but_self: false,
        claim_local_words: true,
    }));

    let id_of = |t: &str| super::owning_backend_for_remote(t).map(|b| b.id().to_string());
    // 本地词：单点路由本地 backend，不进探针（expert:* 是回归锚——旧形态
    // 被集群 backend 误认领 → supports_file_anchor 恒 false → sweep 误⏸）。
    assert_eq!(
        id_of("expert:cpp").as_deref(),
        Some("local"),
        "expert:* 词必须单点路由本地 backend"
    );
    assert_eq!(id_of("self").as_deref(), Some("local"));
    // 远端词路径不受影响：在册节点走归属查询；离线词走探针兜底（集群承接）。
    assert_eq!(id_of("node-a").as_deref(), Some("cluster"));
    assert_eq!(
        id_of("node-ghost").as_deref(),
        Some("cluster"),
        "离线远端词仍走探针兜底"
    );

    // 本地 backend 缺席（降级装配）：本地词 = None 诚实缺席，绝不探针集群。
    clear_execution_backends();
    register_execution_backend(Arc::new(ScriptedBackend {
        id: "cluster",
        nodes: vec![("node-a", "A")],
        claim_all_but_self: true,
        claim_local_words: false,
    }));
    assert!(
        super::owning_backend_for_remote("expert:cpp").is_none(),
        "本地 backend 缺席时本地词必须 None（不得误探针集群）"
    );
    clear_execution_backends();
}
