//! 看板拆解链效果面测试（④-d d-2 自 web `handlers/board/tests.rs` 迁入）。
//!
//! 分工纪律：**效果语义测试在 bot**（真实链行为直调本模块函数——
//! planner 编排 / 链路落账 / 超时重拆 / superseded 双闸 / 重启恢复 /
//! autopilot 发车 / 规格蒸馏闸）；web 侧 `handlers/board/tests.rs` 只留
//! **接缝契约测试**（recording double 断言请求体/响应形态）。
//!
//! 全局纪律（与 web 版同款）：RUNNING_PLANS/PLAN_CACHE 是进程级全局，
//! 各测试独立 BoardStore 的 issue id 都从 1 起——并行会跨 store 撞库，
//! 走到链路/派发路径的测试一律持 [`PLAN_TEST_LOCK`] 串行 + 开场
//! [`clear_plan_globals`] 清残留。

use std::sync::Arc;

use nemesis_agent::r#loop::{LlmMessage, LlmResponse};
use nemesis_agent::types::AgentConfig;
use nemesis_board::NewIssue;
use nemesis_board::models::{TouchpointKind, TouchpointStatus};
use nemesis_types::cluster::NodeRole;
use nemesis_web::events::Event;
use nemesis_web::handlers::board::AutoPlanContext;

use super::*;
use crate::board::orchestration::{PlanGate, ProjectOrchestration, TestFlowOverrideGuard};

// ---------------------------------------------------------------------------
// 夹具（provider / 目录 / 串行闸）
// ---------------------------------------------------------------------------

/// 本批测试串行闸：RUNNING_PLANS/PLAN_CACHE 进程级全局 + 独立 store 的
/// issue id 撞号——与 web 版 PLAN_TEST_LOCK 同款纪律。
static PLAN_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 链路全局开场清残留（plan 链测试按设计会留条目——不清则后续测试按
/// issue id 撞库确定性误拦）。
fn clear_plan_globals() {
    PLAN_CACHE.lock().clear();
    RUNNING_PLANS.lock().clear();
}

/// 隔离临时目录（进程 id 前缀防并行撞名；开场清残留）。
fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("nemesisbot-planfx-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// 直接开独立 BoardStore（web 版经 make_ctx_with_board+store_of——bot
/// 侧无 RequestContext，store 直用）。
///
/// issue id 隔离带（撞库根修，2026-11-28）：本模块链路测试会把
/// `issue.id` 写进进程级 RUNNING_PLANS/PLAN_CACHE，而全 binary 各测试
/// 独立 store 的 id 都从 1 起——模块迁入 bot 测试二进制后，与并发跑的
/// 派发类测试（board_review 等）按 id 精确撞库，dispatch_gates 计划闸
/// 误拦（「拆解进行中/待确认」），且 detached 链任务存活使 PLAN_TEST_LOCK
/// 的串行纪律盖不到读者侧。此处把本模块全部 issue 播种进 500+ 高位带：
/// 与 reader 侧低 id 带数学不相交，撞库不可能（锁降级为防本模块内
/// plan_id 字面撞名的保险丝）。number 计数器与 id 无关（NB-1 起照常），
/// 本模块无数 issue 数/id 值断言，filler 零断言影响。
fn test_store(dir: &std::path::Path) -> Arc<BoardStore> {
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    const ID_FLOOR: i64 = 500;
    let mut last = store
        .create_issue(NewIssue {
            title: "id-band seed".into(),
            ..Default::default()
        })
        .expect("seed issue")
        .id;
    while last < ID_FLOOR {
        last = store
            .create_issue(NewIssue {
                title: format!("id-band filler #{last}"),
                ..Default::default()
            })
            .expect("seed filler issue")
            .id;
    }
    Arc::new(store)
}

const AGT_PLAN_JSON: &str = r#"[{"title":"子任务甲","acceptance_criteria":"存在回归测试"},{"title":"子任务乙","depends_on":[0]}]"#;

/// 恒输出非 JSON 文本（解析失败重试臂）。
struct AgtBadPlannerProvider;

/// 恒输出合法计划 JSON（成功臂）。
struct AgtGoodPlannerProvider;

/// 恒 Err（LLM 调用失败臂——不消耗解析轮）。
struct AgtDownProvider;

/// 捕获每次调用的最后一条 user 消息（prompt 注入断言）。
struct AgtPromptCaptureProvider(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

#[async_trait::async_trait]
impl LlmProvider for AgtBadPlannerProvider {
    async fn chat(
        &self,
        _: &str,
        _: Vec<LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "这不是 JSON，只是普通文本回复".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

#[async_trait::async_trait]
impl LlmProvider for AgtGoodPlannerProvider {
    async fn chat(
        &self,
        _: &str,
        _: Vec<LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: AGT_PLAN_JSON.to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

#[async_trait::async_trait]
impl LlmProvider for AgtDownProvider {
    async fn chat(
        &self,
        _: &str,
        _: Vec<LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Err("provider down".to_string())
    }
}

#[async_trait::async_trait]
impl LlmProvider for AgtPromptCaptureProvider {
    async fn chat(
        &self,
        _: &str,
        messages: Vec<LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        // BUG-20261214-037（f67169301 缓存命中修复 F1 随迁）：时间/环境快照
        // 已成独立恒尾 user 消息（append 在任务文本后）——「最后一条 user
        // 消息」路由/捕获必须跳过该帧，否则 marker 落在快照上全灭。
        if let Some(last) = messages.iter().rfind(|m| {
            m.role == "user" && !m.content.contains("# Current Time / Environment snapshot")
        }) {
            self.0
                .lock()
                .expect("capture lock")
                .push(last.content.clone());
        }
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: AGT_PLAN_JSON.to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// 按提示词分流的 provider：起草形态（user prompt 含「起草」）回可配置
/// 的 AC 文本；planner 形态回合法计划 JSON。`draft_reply: None` = 起草
/// 形态也回 JSON 数组（护栏拒绝臂——模型误入拆解角色）。
struct AgtAcDraftProvider {
    draft_reply: Option<&'static str>,
}

#[async_trait::async_trait]
impl LlmProvider for AgtAcDraftProvider {
    async fn chat(
        &self,
        _: &str,
        messages: Vec<LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        let drafting = messages
            .iter()
            // BUG-20261214-037 随迁：跳过恒尾时间/环境快照帧再找任务文本
            // （同 AgtPromptCaptureProvider，marker 不落在快照上）。
            .rfind(|m| {
                m.role == "user" && !m.content.contains("# Current Time / Environment snapshot")
            })
            .map(|m| m.content.contains("起草"))
            .unwrap_or(false);
        let content = if drafting {
            self.draft_reply
                .unwrap_or(r#"[{"title":"误入拆解形态"}]"#)
                .to_string()
        } else {
            AGT_PLAN_JSON.to_string()
        };
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content,
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// `content=Some` 输出固定文本（放合法 plan JSON 走成功链），`None` 恒 Err
///（走 LLM 调用失败臂）。
struct PlanChainMockProvider {
    content: Option<String>,
}

#[async_trait::async_trait]
impl LlmProvider for PlanChainMockProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<nemesis_agent::types::ChatOptions>,
        _tools: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        match &self.content {
            Some(c) => Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: c.clone(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            }),
            None => Err("provider exploded".to_string()),
        }
    }
}

/// superseded 双闸专用 mock：LLM 返回前先摘 RUNNING_PLANS 条目——模拟超时
/// 监视已判定超时并摘除、旧链 LLM future 不可取消仍在飞的形态。
struct SupersededMockProvider {
    plan_id: String,
    content: Option<String>,
}

#[async_trait::async_trait]
impl LlmProvider for SupersededMockProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<nemesis_agent::types::ChatOptions>,
        _tools: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        RUNNING_PLANS.lock().remove(&self.plan_id);
        match &self.content {
            Some(c) => Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: c.clone(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            }),
            None => Err("provider exploded".to_string()),
        }
    }
}

/// 轮询等评论出现（监视任务两跳 spawn，不等固定时长）。`min_count` = 该
/// needle 需出现的最少条数（恢复/重拆场景夹具自带同文首评论，用 2 等新链）。
async fn wait_for_comment(store: &Arc<BoardStore>, issue_id: i64, needle: &str, min_count: usize) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let n = store
            .list_comments(issue_id)
            .unwrap()
            .iter()
            .filter(|c| c.content.contains(needle))
            .count();
        if n >= min_count {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "评论未在 5s 内落盘: {needle}（{n}/{min_count}）"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// 轮询取事件（类型匹配即返回；空转超时 panic）。
async fn wait_for_event(
    rx: &mut tokio::sync::broadcast::Receiver<Event>,
    event_type: &str,
) -> Event {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match rx.try_recv() {
            Ok(evt) if evt.event_type == event_type => return evt,
            Ok(_) => continue,
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "事件未在 5s 内到达: {event_type}"
                );
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(e) => panic!("事件通道异常: {e}"),
        }
    }
}

/// 独立 workspace 的离线 Cluster（不 start()，纯注册表/任务账本内存态）。
fn offline_cluster(dir: &std::path::Path, node_id: &str) -> Arc<nemesis_cluster::cluster::Cluster> {
    Arc::new(nemesis_cluster::cluster::Cluster::with_workspace(
        nemesis_cluster::types::ClusterConfig {
            node_id: node_id.to_string(),
            bind_address: "127.0.0.1:0".into(),
            peers: vec![],
            node_name: String::new(),
        },
        dir.join("ws"),
    ))
}

fn w5_inject_rpc(cluster: &nemesis_cluster::cluster::Cluster) {
    cluster.set_rpc_client(Arc::new(nemesis_cluster::rpc::client::RpcClient::new()));
}

/// 让一个 worker 节点上线（生产路径 = merge_real_node_info；tags/caps
/// 可空，供渲染「—」/空 caps 分支）。
fn w5_online_peer(
    cluster: &nemesis_cluster::cluster::Cluster,
    id: &str,
    tags: &[&str],
    caps: &[&str],
) {
    cluster.merge_real_node_info(&nemesis_cluster::cluster::RealNodeInfo {
        id: id.to_string(),
        name: format!("{id}-name"),
        address: "127.0.0.1:19999".to_string(),
        rpc_port: 0,
        addresses: Vec::new(),
        role: NodeRole::Worker,
        category: "development".to_string(),
        capabilities: caps.iter().map(|s| (*s).to_string()).collect(),
        tags: tags.iter().map(|s| (*s).to_string()).collect(),
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".to_string(),
        build: String::new(),
        security_level: None,
    });
}

/// 体验型单据夹具（quality=experience + 显式 unattended 三态控制）。
fn experience_issue(
    store: &BoardStore,
    title: &str,
    unattended: Option<bool>,
) -> nemesis_board::models::Issue {
    let actor = Actor::admin("test");
    let issue = store
        .create_issue(NewIssue {
            title: title.into(),
            quality: "experience".into(),
            unattended,
            creator: actor.clone(),
            ..Default::default()
        })
        .expect("create experience issue");
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &actor)
        .expect("in_progress");
    store
        .transition_issue(issue.id, IssueStatus::InReview, &actor)
        .expect("in_review");
    store.get_issue(issue.id).expect("re-read issue")
}

const TP_DISTILL_JSON: &str = r###"{"version":"v1","spec":"## 核心循环\n\n点格子得分。\n\n## 前 60 秒体验\n\n点第一格即得分。","assumptions":["玩家用鼠标操作"],"acceptance_checks":["棋盘可见","点击格子有分数反馈"]}"###;
const TP_PLAN_JSON: &str = r#"[{"title":"子任务甲","acceptance_criteria":"棋盘可见"},{"title":"子任务乙","depends_on":[0]}]"#;

/// 规格蒸馏闸 provider：蒸馏形态（prompt 含「原始愿望（看板单据」）回
/// 蒸馏 JSON，planner 形态回合法计划 JSON——分路计数可断言。
struct TpGateProvider {
    seen_distill: Arc<std::sync::Mutex<bool>>,
    seen_plan: Arc<std::sync::Mutex<bool>>,
}

#[async_trait::async_trait]
impl LlmProvider for TpGateProvider {
    async fn chat(
        &self,
        _: &str,
        messages: Vec<LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        let is_distill = messages
            .iter()
            .any(|m| m.content.contains("原始愿望（看板单据"));
        {
            let slot = if is_distill {
                &self.seen_distill
            } else {
                &self.seen_plan
            };
            *slot.lock().expect("provider slot lock") = true;
        }
        let content = if is_distill {
            TP_DISTILL_JSON.to_string()
        } else {
            TP_PLAN_JSON.to_string()
        };
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content,
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

// ---------------------------------------------------------------------------
// run_planner 编排（三臂 + 注入面）
// ---------------------------------------------------------------------------

/// 等待预算注入（run_planner 新参）：Some(secs) → user prompt 带
/// 「讨论评审等待预算」段与具体值；None → 段不渲染（字节与历史一致）。
#[tokio::test]
async fn agt_run_planner_discussion_wait_hint_injected() {
    let dir = unique_dir("agt-wait-hint");
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "预算注入父单".into(),
            ..Default::default()
        })
        .unwrap();

    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtPromptCaptureProvider(seen.clone())),
        AgentConfig::default(),
    ));
    run_planner(&al, &parent, Vec::new(), None, Some(600), None, None, None)
        .await
        .unwrap();
    let first = seen.lock().unwrap()[0].clone();
    assert!(first.contains("讨论评审等待预算"), "{first}");
    assert!(first.contains("review_wait_secs = 600"), "{first}");
    assert!(first.contains("0=不等直接裁决"), "{first}");
    // 本地档（无集群画像）节奏 = board_wait 事件化（等待事件化 2026-12-02
    // 批 4：盲睡退役 + 不再点名 worker 没有的 board_discuss）。
    assert!(
        first.contains("board_wait action=post"),
        "本地档模板点名 board_wait post: {first}"
    );
    assert!(
        first.contains("board_wait action=wait"),
        "本地档模板点名 board_wait wait: {first}"
    );
    assert!(
        !first.contains("board_discuss"),
        "本地档模板不得指挥使用集群 worker 专属工具: {first}"
    );

    // 集群档（集群画像在场）维持现节奏（board_discuss 跨节点专属——首批
    // 不做跨节点事件传导，严禁两套）。
    run_planner(
        &al,
        &parent,
        Vec::new(),
        Some("- node-b [role=worker tags=rust]".to_string()),
        Some(600),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let cluster = seen.lock().unwrap()[1].clone();
    assert!(
        cluster.contains("board_discuss 发帖 @all 邀请"),
        "{cluster}"
    );
    assert!(
        !cluster.contains("board_wait"),
        "集群档模板不点名本地专属工具: {cluster}"
    );

    // None = 不渲染（无该段——传导面关断时不污染既有 prompt 字节）。
    run_planner(&al, &parent, Vec::new(), None, None, None, None, None)
        .await
        .unwrap();
    let second = seen.lock().unwrap()[2].clone();
    assert!(!second.contains("讨论评审等待预算"), "{second}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// run_planner 三臂：解析失败重试 ≤2 → 3 轮后诚实放弃；LLM 调用失败
/// 不消耗解析轮（独立归类）；合法 JSON → 直接成功返回（含经验注入）。
#[tokio::test]
async fn agt_run_planner_surrender_llm_fail_and_success() {
    let dir = unique_dir("agt-planner");
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "拆解父单".into(),
            ..Default::default()
        })
        .unwrap();

    // 解析失败重试 ≤2 → 3 轮后诚实放弃（重试循环全臂）
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtBadPlannerProvider),
        AgentConfig::default(),
    ));
    let err = run_planner(&al, &parent, Vec::new(), None, None, None, None, None)
        .await
        .unwrap_err();
    assert!(err.contains("连续 3 轮无法解析"), "{err}");

    // LLM 调用失败：不消耗解析轮，独立归类
    let al_down = Arc::new(AgentLoop::new(
        Box::new(AgtDownProvider),
        AgentConfig::default(),
    ));
    let err2 = run_planner(&al_down, &parent, Vec::new(), None, None, None, None, None)
        .await
        .unwrap_err();
    assert!(err2.contains("planner LLM 调用失败"), "{err2}");

    // 合法 JSON → 直接成功返回（Ok 臂）
    let al_ok = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let (subs, downgrades, expansions) = run_planner(
        &al_ok,
        &parent,
        vec!["过往经验: 先补测试".into()],
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(subs.len(), 2);
    assert_eq!(subs[1].depends_on, vec![0]);
    assert!(downgrades.is_empty(), "严格可过的计划零降级");
    assert!(
        expansions.is_empty(),
        "裸数组兜底形态无 scope_expansions 申报"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// run_planner 重试轮带集群画像：解析连续失败 3 轮，第 2/3 轮 prompt
/// 追加 cluster_profile 段——放弃文案与无画像路径一致。
#[tokio::test]
async fn w5_run_planner_retry_appends_cluster_profile() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-planner-profile");
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "画像父单".into(),
            ..Default::default()
        })
        .unwrap();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtBadPlannerProvider),
        AgentConfig::default(),
    ));
    let err = run_planner(
        &al,
        &parent,
        Vec::new(),
        Some("- PyWorker [role=worker tags=python]".to_string()),
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(err.contains("连续 3 轮无法解析"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// execute_plan_chain 链路编排
// ---------------------------------------------------------------------------

/// planner 失败 → plan_failed 事件 + Err 透传；成功 + auto_confirm 关
///（home None fail-closed）→ planned + 预览待确认（confirm_plan 直调走
/// 建单 + 依赖边）；auto_confirm 开 → 直接发车 + 系统评论 + 决策审计。
#[tokio::test]
async fn agt_execute_plan_chain_planned_failure_and_auto_confirm() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("agt-chain");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "链父单".into(),
            ..Default::default()
        })
        .unwrap();
    let actor = Actor::admin("agt");
    let hub = EventHub::new();
    let al_bad = Arc::new(AgentLoop::new(
        Box::new(AgtBadPlannerProvider),
        AgentConfig::default(),
    ));

    // planner 失败 → 链内发布 plan_failed + Err 透传
    let err = execute_plan_chain(
        &store,
        None,
        al_bad.clone(),
        parent.clone(),
        actor.clone(),
        "agt-plan-fail",
        None,
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(err.contains("连续 3 轮无法解析"), "{err}");

    // 成功拆解 + auto_confirm 关（home None → fail-closed 回人工）→ planned
    let al_ok = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let out = execute_plan_chain(
        &store,
        None,
        al_ok.clone(),
        parent.clone(),
        actor.clone(),
        "agt-plan-ok",
        None,
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], serde_json::json!("planned"));
    assert_eq!(out["subs"], serde_json::json!(2));
    // 预览已入缓存 → 二段确认可消费（confirm_plan 直调——web WSAPI
    // issue.plan confirm 臂同一实现；接缝契约面由 web 侧测试覆盖）。
    let preview = nemesis_workflow_core::plan_chain::consume_plan_preview("agt-plan-ok", parent.id)
        .expect("预览应待确认");
    let out2 = confirm_plan(
        &store,
        &[],
        &|_: &str| None::<std::sync::Arc<dyn nemesis_workflow_core::backend::ExecutionBackend>>,
        &parent,
        preview.subs,
        &actor,
        &preview.downgrades,
    )
    .unwrap();
    assert_eq!(out2["created"].as_array().unwrap().len(), 2, "子单落库");
    // 依赖边落库：乙依赖甲
    let children = store.list_children(parent.id).unwrap();
    let with_dep = children.iter().find(|c| c.title == "子任务乙").unwrap();
    assert!(
        !store.dependencies_of(with_dep.id).unwrap().is_empty(),
        "depends_on → 依赖边"
    );

    // auto_confirm 开（home 下 config.json）→ 直接发车 + 系统评论 + 决策审计
    let home = unique_dir("agt-chain-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"board":{"plan":{"auto_confirm":true}}}"#,
    )
    .unwrap();
    let parent2 = store
        .create_issue(NewIssue {
            title: "自动发车父单".into(),
            ..Default::default()
        })
        .unwrap();
    let out3 = execute_plan_chain(
        &store,
        None,
        al_ok,
        parent2.clone(),
        actor,
        "agt-plan-auto",
        Some(&home),
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out3["status"], serde_json::json!("dispatched"), "{out3}");
    assert_eq!(
        store.list_children(parent2.id).unwrap().len(),
        2,
        "自动发车已建子单"
    );
    let comments = store.list_comments(parent2.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("auto_confirm 已开启")),
        "系统评论留痕: {:?}",
        comments
    );
    // 决策审计：auto_decide 已入活动流
    let acts = store.list_activity(parent2.id).unwrap();
    assert!(
        acts.iter().any(|a| a.action == "auto_decide"),
        "auto_decide 审计: {acts:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&home);
}

/// 预防层（AC 缺失根修）：父单 AC 为空 → 拆解链自动起草落库 +
/// 系统评论留痕；已有基线不动（用户显式 AC 最大）。
#[tokio::test]
async fn agt_execute_plan_chain_drafts_parent_ac_when_empty() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("agt-ac-draft");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let actor = Actor::admin("agt");
    let hub = EventHub::new();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtAcDraftProvider {
            draft_reply: Some("- 游戏可打开\n- 无脚本错误"),
        }),
        AgentConfig::default(),
    ));

    // 空基线父单：起草落库 + 评论留痕。契约更新：store 建单
    // 自动生成 AC——LLM 起草闸只在 AC 真空时触发（存量单形态），本地抹掉
    // 生成值保持该路径覆盖。
    let mut parent = store
        .create_issue(NewIssue {
            title: "无基线父单".into(),
            ..Default::default()
        })
        .unwrap();
    parent.acceptance_criteria = None;
    let out = execute_plan_chain(
        &store,
        None,
        al.clone(),
        parent.clone(),
        actor.clone(),
        "agt-ac-draft-1",
        None,
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], serde_json::json!("planned"), "{out}");
    let reloaded = store.get_issue(parent.id).unwrap();
    assert_eq!(
        reloaded.acceptance_criteria.as_deref(),
        Some("- 游戏可打开\n- 无脚本错误"),
        "父单 AC 已起草落库"
    );
    let comments = store.list_comments(parent.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("已依据子单计划自动起草")),
        "起草评论留痕: {comments:?}"
    );

    // 已有基线父单：不动（起草只补空，不覆盖用户显式 AC）
    let parent2 = store
        .create_issue(NewIssue {
            title: "有基线父单".into(),
            acceptance_criteria: Some("用户基线".into()),
            ..Default::default()
        })
        .unwrap();
    execute_plan_chain(
        &store,
        None,
        al,
        parent2.clone(),
        actor,
        "agt-ac-draft-2",
        None,
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    let reloaded2 = store.get_issue(parent2.id).unwrap();
    assert_eq!(
        reloaded2.acceptance_criteria.as_deref(),
        Some("用户基线"),
        "已有基线不被起草覆盖"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 预防层失败臂：起草产物为 JSON 形态（护栏拒绝）/ LLM 失败都不阻塞
/// 发车——链照常 planned，父单 AC 保持空，失败评论指路 AI 起草。
#[tokio::test]
async fn agt_execute_plan_chain_ac_draft_failure_does_not_block() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("agt-ac-draft-fail");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    // 契约更新：本地抹掉 store 生成值，保持「AC 真空 → 起草失败
    // 不落坏草稿」路径覆盖。
    let mut parent = store
        .create_issue(NewIssue {
            title: "起草失败父单".into(),
            ..Default::default()
        })
        .unwrap();
    parent.acceptance_criteria = None;
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtAcDraftProvider { draft_reply: None }),
        AgentConfig::default(),
    ));
    let out = execute_plan_chain(
        &store,
        None,
        al,
        parent.clone(),
        Actor::admin("agt"),
        "agt-ac-draft-fail",
        None,
        Some(&EventHub::new()),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        out["status"],
        serde_json::json!("planned"),
        "起草失败不阻塞: {out}"
    );
    // 契约更新：起草失败不落坏草稿——store 基线（建单自动生成
    // AC）逐字节不变，没有被失败产物污染。
    let ac_baseline = store
        .get_issue(parent.id)
        .unwrap()
        .acceptance_criteria
        .clone();
    assert!(
        ac_baseline.is_some(),
        "建单自动生成 AC 已在场（新契约基线）"
    );
    assert_eq!(
        store.get_issue(parent.id).unwrap().acceptance_criteria,
        ac_baseline,
        "护栏拒绝后父单 AC 基线不变（不落库坏草稿）"
    );
    let comments = store.list_comments(parent.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("自动起草失败") && c.content.contains("AI 起草")),
        "失败评论指路: {comments:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261225-024 夹具：planner 调用瞬间把父单转移终态——确定性复现
/// 「拆解窗口内父单被人工取消/验收」竞态（快照 Backlog，库态在 LLM 期间
/// 分叉）。planner 形态回合法计划 JSON；起草形态回固定文本（修复后不应
/// 到达——到达即 AC 被改写的直接证据）。转移幂等：已终态再转被状态机
/// 拒绝，忽略结果。
struct AgtSettleDuringPlannerProvider {
    store: Arc<BoardStore>,
    parent_id: i64,
    to: IssueStatus,
}

#[async_trait::async_trait]
impl LlmProvider for AgtSettleDuringPlannerProvider {
    async fn chat(
        &self,
        _: &str,
        messages: Vec<LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        let drafting = messages
            .iter()
            .rfind(|m| {
                m.role == "user" && !m.content.contains("# Current Time / Environment snapshot")
            })
            .map(|m| m.content.contains("起草"))
            .unwrap_or(false);
        if !drafting {
            let _ = self
                .store
                .transition_issue(self.parent_id, self.to, &Actor::system("board"));
        }
        let content = if drafting {
            "- 草稿不应到达".to_string()
        } else {
            AGT_PLAN_JSON.to_string()
        };
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content,
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// BUG-20261225-024：拆解窗口内父单被人工取消（快照 Backlog → 现态
/// Cancelled）——链回读现态整链放弃：不写父单 AC、不发「拆解完成」、
/// 不落预览缓存、不建子单，作废留痕。
#[tokio::test]
async fn agt_execute_discards_when_parent_cancelled_during_planning() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("agt-parent-cancel-window");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let hub = EventHub::new();
    let mut parent = store
        .create_issue(NewIssue {
            title: "拆解窗口父单".into(),
            ..Default::default()
        })
        .unwrap();
    parent.acceptance_criteria = None;
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtSettleDuringPlannerProvider {
            store: store.clone(),
            parent_id: parent.id,
            to: IssueStatus::Cancelled,
        }),
        AgentConfig::default(),
    ));
    let out = execute_plan_chain(
        &store,
        None,
        al,
        parent.clone(),
        Actor::admin("agt"),
        "agt-psettle-manual",
        None,
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], serde_json::json!("parent_settled"), "{out}");
    let live = store.get_issue(parent.id).unwrap();
    assert_ne!(
        live.acceptance_criteria.as_deref(),
        Some("- 草稿不应到达"),
        "终态父单 AC 不得被起草改写"
    );
    let comments = store.list_comments(parent.id).unwrap();
    assert!(
        comments.iter().any(|c| c.content.contains("拆解作废")),
        "作废留痕: {comments:?}"
    );
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("planner 拆解完成")),
        "终态父单不发「拆解完成」: {comments:?}"
    );
    assert!(
        !comments.iter().any(|c| c.content.contains("自动起草")),
        "终态父单不起草 AC: {comments:?}"
    );
    assert!(
        PLAN_CACHE.lock().values().all(|p| p.issue_id != parent.id),
        "预览不得落缓存"
    );
    assert!(
        store.list_children(parent.id).unwrap().is_empty(),
        "终态父单不得落子单"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261225-024 发起闸：父单已终态（快照时刻即终态——重拆/恢复重拉
/// 同样命中）不发起拆解：诚实 Err，不发「已开始拆解」评论、零子单。
#[tokio::test]
async fn agt_execute_refuses_when_parent_already_terminal() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("agt-parent-cancel-entry");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let hub = EventHub::new();
    let parent = store
        .create_issue(NewIssue {
            title: "发起前已取消父单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(parent.id, IssueStatus::Cancelled, &Actor::admin("agt"))
        .unwrap();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let out = execute_plan_chain(
        &store,
        None,
        al,
        parent.clone(),
        Actor::admin("agt"),
        "agt-psettle-entry",
        None,
        Some(&hub),
        1,
        None,
        None,
    )
    .await;
    let err = out.expect_err("终态父单不得发起拆解");
    assert!(err.contains("终态"), "发起闸诚实拒绝: {err}");
    let comments = store.list_comments(parent.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("已开始自动拆解") || c.content.contains("拆解完成")),
        "发起闸先行：无拆解评论: {comments:?}"
    );
    assert!(
        store.list_children(parent.id).unwrap().is_empty(),
        "终态父单不得落子单"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261225-024 自动发车臂：拆解窗口内父单被取消 → 不发车不落子单
///（此前形态 = 子单落到 cancelled 父单下成死单；done 父单更是直接派发）。
#[tokio::test]
async fn agt_auto_confirm_refuses_children_under_cancelled_parent() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("agt-parent-cancel-auto");
    std::fs::create_dir_all(&dir).unwrap();
    let home = unique_dir("agt-parent-cancel-auto-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"board":{"plan":{"auto_confirm":true}}}"#,
    )
    .unwrap();
    let store = test_store(&dir);
    let hub = EventHub::new();
    let parent = store
        .create_issue(NewIssue {
            title: "自动发车窗口父单".into(),
            ..Default::default()
        })
        .unwrap();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtSettleDuringPlannerProvider {
            store: store.clone(),
            parent_id: parent.id,
            to: IssueStatus::Cancelled,
        }),
        AgentConfig::default(),
    ));
    let out = execute_plan_chain(
        &store,
        None,
        al,
        parent.clone(),
        Actor::admin("agt"),
        "agt-psettle-auto",
        Some(&home),
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], serde_json::json!("parent_settled"), "{out}");
    assert!(
        store.list_children(parent.id).unwrap().is_empty(),
        "终态父单下不得自动落子单发车"
    );
    let comments = store.list_comments(parent.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("auto_confirm 已开启")),
        "终态父单不发车留痕: {comments:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&home);
}

/// prompt 带节点画像（tags「—」/空 caps 与非空两态都渲染）→ planned +
/// planner done 收尾。
#[tokio::test]
async fn w5_plan_chain_renders_cluster_profile() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("w5-chain-profile");
    let store = test_store(&dir);
    let actor = Actor::admin("w5");
    let hub = EventHub::new();
    let cluster = offline_cluster(&dir, "w5-cp-c");
    w5_inject_rpc(&cluster);
    w5_online_peer(&cluster, "node-py", &["python"], &["cpu"]);
    w5_online_peer(&cluster, "node-bare", &[], &[]);
    let parent = store
        .create_issue(NewIssue {
            title: "画像链父单".into(),
            ..Default::default()
        })
        .unwrap();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let out = execute_plan_chain(
        &store,
        Some(cluster),
        al,
        parent.clone(),
        actor,
        "w5-chain-cp",
        None,
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], serde_json::json!("planned"), "{out}");
    assert_eq!(out["subs"], serde_json::json!(2));
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 链路落账（成功/失败评论 + 事件 + running 条目守卫）
// ---------------------------------------------------------------------------

/// 一段拆解成功（mock provider 输出合法 plan JSON，home 无 config.json →
/// auto_confirm fail-closed 关）→ 预览在缓存 + 完成系统评论带 plan_id/
/// 子单数/TTL 提示 + 开始评论 + board.plan_started 事件 + running 条目
/// guard Drop 摘除。
#[tokio::test]
async fn planner_chain_success_comment_trace() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("planner-success-comment");
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "链路成功父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    let plan_json =
        r#"[{"title":"子单甲","depends_on":[]},{"title":"子单乙","depends_on":[0]}]"#.to_string();
    let agent_loop = Arc::new(AgentLoop::new(
        Box::new(PlanChainMockProvider {
            content: Some(plan_json),
        }),
        AgentConfig::default(),
    ));
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    let out = execute_plan_chain(
        &store,
        None, // 集群未装配 → 拆解照常，发车面不进本断言
        agent_loop,
        issue.clone(),
        Actor::admin("tester"),
        "pl-a3-chain-ok",
        Some(&dir),
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], "planned", "{out}");
    assert_eq!(out["plan_id"], "pl-a3-chain-ok");
    assert!(
        PLAN_CACHE.lock().get("pl-a3-chain-ok").is_some(),
        "成功拆解应留预览待确认"
    );
    let comments = store.list_comments(issue.id).unwrap();
    let trace = comments
        .iter()
        .find(|c| c.content.contains("🧩 planner 拆解完成"))
        .expect("应有完成系统评论");
    assert!(
        trace.content.contains("pl-a3-chain-ok"),
        "{:?}",
        trace.content
    );
    assert!(trace.content.contains("2 个子单"), "{:?}", trace.content);
    assert!(
        trace.content.contains("600s 内确认派发"),
        "人工确认模式应带 TTL 提示: {:?}",
        trace.content
    );
    assert!(
        matches!(trace.ctype, nemesis_board::models::CommentType::System),
        "留痕应为系统评论"
    );
    // 开始评论（运行期持久通道）：与完成评论成对。
    let comments = store.list_comments(issue.id).unwrap();
    let started = comments
        .iter()
        .find(|c| c.content.contains("已开始自动拆解"))
        .expect("应有「已开始自动拆解」系统评论");
    assert!(
        started.content.contains("3~8 分钟"),
        "开始评论应带预期时长: {:?}",
        started.content
    );
    // board.plan_started 事件（运行期实时通道）+ issue_number 附属。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let got_started = loop {
        match rx.try_recv() {
            Ok(evt) => {
                assert_eq!(evt.event_type, "board.plan_started", "{:?}", evt.event_type);
                assert_eq!(evt.data["issue_id"], issue.id);
                assert_eq!(evt.data["plan_id"], "pl-a3-chain-ok");
                assert_eq!(evt.data["issue_number"], issue.number);
                break true;
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "board.plan_started 事件未在 5s 内到达"
                );
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(e) => panic!("事件通道异常: {e}"),
        }
    };
    let _ = got_started;
    // 正常结束后 running 条目必须摘除（guard Drop）。
    assert!(
        RUNNING_PLANS.lock().get("pl-a3-chain-ok").is_none(),
        "链结束后 running 条目应被摘除"
    );

    PLAN_CACHE.lock().remove("pl-a3-chain-ok");
    let _ = std::fs::remove_dir_all(&dir);
}

/// LLM 调用失败（mock 恒 Err）→ 失败系统评论带原因，缓存不残留。
#[tokio::test]
async fn planner_chain_failure_comment_trace() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("planner-fail-comment");
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "链路失败父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    let agent_loop = Arc::new(AgentLoop::new(
        Box::new(PlanChainMockProvider { content: None }),
        AgentConfig::default(),
    ));
    let err = execute_plan_chain(
        &store,
        None,
        agent_loop,
        issue.clone(),
        Actor::admin("tester"),
        "pl-a3-chain-bad",
        Some(&dir),
        None, // hub=None：评论/落库链路照常（cron 路径同形态）
        1,
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(err.contains("planner LLM 调用失败"), "{err}");
    let comments = store.list_comments(issue.id).unwrap();
    let trace = comments
        .iter()
        .find(|c| c.content.contains("❌ planner 拆解失败"))
        .expect("应有失败系统评论");
    assert!(
        trace.content.contains("provider exploded"),
        "失败原因应留痕: {:?}",
        trace.content
    );
    assert!(
        PLAN_CACHE.lock().get("pl-a3-chain-bad").is_none(),
        "失败不得留缓存条目"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// panic 留痕闭环回归锁（planner 截断 panic 事故）：后台 plan
/// 链任务 panic 时，监视壳必须往 issue 落系统评论 + 发 `board.plan_failed`
/// 事件——无声死亡（用户体感「建了不动」）不得再发生。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_chain_panic_leaves_issue_comment_and_event() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("plan-chain-panic-watch");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "panic 留痕回归锁".into(),
            ..Default::default()
        })
        .unwrap();
    let hub = Arc::new(EventHub::new());
    let mut rx = hub.subscribe();

    spawn_plan_chain_watched(
        store.clone(),
        Some(hub.clone()),
        issue.id,
        "plan-watch-test".to_string(),
        async {
            panic!("截断中文 panic 靶点");
        },
    );

    // 轮询等监视任务落评论（任务 spawn 链两跳，不等固定时长）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let comments = store.list_comments(issue.id).unwrap();
        if comments
            .iter()
            .any(|c| c.content.contains("异常终止") && c.content.contains("panic 靶点"))
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "panic 评论未在 5s 内落盘"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    // board.plan_failed 事件同发（监视壳在评论之后 publish，同样轮询防竞速）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let got = loop {
        match rx.try_recv() {
            Ok(evt) => {
                assert_eq!(evt.event_type, "board.plan_failed");
                assert_eq!(evt.data["issue_id"], issue.id);
                assert!(
                    evt.data["error"].as_str().unwrap().contains("panic"),
                    "error 应带 panic 摘要: {:?}",
                    evt.data["error"]
                );
                break true;
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "board.plan_failed 事件未在 5s 内到达"
                );
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(e) => panic!("事件通道异常: {e}"),
        }
    };
    let _ = got;
    let _ = std::fs::remove_dir_all(&dir);
}

/// 后台 spawn 链失败（web w5_spawned_plan_chain_failure 的事件腿迁入）：
/// BadProvider → 链内失败进**自动重试臂**（retry_on_error 默认开）→
/// board.plan_retrying 事件（非终态——不发 plan_failed，横幅由重试链的
/// plan_started 续上）。事件订阅做确定性观察。
#[tokio::test]
async fn spawned_plan_chain_failure_publishes_retrying_event() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("bot-plan1-fail");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "失败链单".into(),
            ..Default::default()
        })
        .unwrap();
    let hub = Arc::new(EventHub::new());
    let mut rx = hub.subscribe();
    let env = Arc::new(PlanChainEnv {
        store: store.clone(),
        cluster: None,
        agent_loop: Arc::new(AgentLoop::new(
            Box::new(AgtBadPlannerProvider),
            AgentConfig::default(),
        )),
        issue: issue.clone(),
        actor: Actor::admin("tester"),
        home: None,
        hub: Some(hub.clone()),

        estop: None,
    });
    spawn_plan_chain(env, "bot-plan-fail".to_string(), 1, plan_chain_cfg(None));
    let mut got = false;
    for _ in 0..100 {
        match tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Ok(ev)) if ev.event_type == "board.plan_retrying" => {
                got = true;
                break;
            }
            Ok(Ok(_)) => continue,
            _ => continue,
        }
    }
    assert!(got, "后台链失败（重试臂）必须发布 board.plan_retrying");
    // 重试面非终态：短窗排干不得混入 board.plan_failed（终态停车才发）。
    for _ in 0..10 {
        match tokio::time::timeout(std::time::Duration::from_millis(20), rx.recv()).await {
            Ok(Ok(ev)) => assert_ne!(
                ev.event_type, "board.plan_failed",
                "重试臂不得发终态 plan_failed: {:?}",
                ev.data
            ),
            _ => break,
        }
    }
    // 🔄 评论持久留痕（SSE 只在线可见）。
    wait_for_comment(&store, issue.id, "🔄 planner 拆解失败", 1).await;
    // 收尾 warn 在事件发布之后落——再放几拍调度权（无断言）。
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    RUNNING_PLANS.lock().retain(|_, r| r.issue_id != issue.id);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 超时重拆监视（四臂）
// ---------------------------------------------------------------------------

/// 超时重拆主链路：短阈值注入 → 监视摘条目 → ⏰ 评论 → attempt+1
/// 新链（plan_started 载荷带 attempt=2）。mock 恒 Err → 新链快速失败收口
///（失败评论 + plan_failed），不影响本断言面。
#[tokio::test]
async fn plan_timeout_watch_replans_with_next_attempt() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    let dir = unique_dir("plan-timeout-replan");
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "超时重拆父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    let agent_loop = Arc::new(AgentLoop::new(
        Box::new(PlanChainMockProvider { content: None }),
        AgentConfig::default(),
    ));
    let hub = Arc::new(EventHub::new());
    let mut rx = hub.subscribe();
    let plan_id = "pl-to-1".to_string();
    RUNNING_PLANS.lock().insert(
        plan_id.clone(),
        RunningPlan {
            issue_id: issue.id,
            // checked_sub 而非裸减：Instant 自系统启动起算，CI 新启 VM 纪元余量
            // 不足会下溢 panic。监视超时只由 timeout_secs
            // 睡眠驱动（不读 started_at），回拨不出时用当下时刻语义不变。
            started_at: std::time::Instant::now()
                .checked_sub(std::time::Duration::from_secs(1201))
                .unwrap_or_else(std::time::Instant::now),
            attempt: 1,
            phase: "planning",
        },
    );
    let env = Arc::new(PlanChainEnv {
        store: store.clone(),
        cluster: None,
        agent_loop,
        issue: issue.clone(),
        actor: Actor::admin("tester"),
        home: Some(dir.clone()),
        hub: Some(hub.clone()),

        estop: None,
    });
    spawn_plan_timeout_watch(
        env,
        plan_id.clone(),
        1,
        BoardPlanConfig {
            timeout_secs: 1,
            max_attempts: 3,
            timeout_reattempt: true,
            restart_recover: true,
            ..Default::default()
        },
    );
    // 旧条目被监视摘除（新链用新 plan_id，本断言只盯旧 id）。
    wait_for_comment(&store, issue.id, "⏰ 拆解超时", 1).await;
    assert!(RUNNING_PLANS.lock().get("pl-to-1").is_none());
    let evt = wait_for_event(&mut rx, "board.plan_started").await;
    assert_eq!(evt.data["issue_id"], issue.id);
    assert_eq!(
        evt.data["attempt"], 2,
        "重拆链 plan_started 应带 attempt=2: {:?}",
        evt.data
    );
    assert_ne!(evt.data["plan_id"], "pl-to-1", "重拆链应用新 plan_id");
    // 新链真实发车：新链自己的「已开始自动拆解」评论（本测试未跑首链，
    // 手工只插了注册表条目——首条即重拆链所发）。
    wait_for_comment(&store, issue.id, "已开始自动拆解", 1).await;
    let started_count = store
        .list_comments(issue.id)
        .unwrap()
        .iter()
        .filter(|c| c.content.contains("已开始自动拆解"))
        .count();
    assert_eq!(started_count, 1, "重拆链应发自己的开始评论");
    // 清理：重拆链（默认 cfg）的监视任务不阻塞测试进程，条目兜底清。
    RUNNING_PLANS.lock().retain(|_, r| r.issue_id != issue.id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// attempt 耗尽停车：max_attempts=1 时第 1 次超时即停车——停车评论
/// + board.plan_failed 事件 + 无新链（无第二条开始评论）。
#[tokio::test]
async fn plan_timeout_watch_parks_when_attempts_exhausted() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    let dir = unique_dir("plan-timeout-park");
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "attempt 耗尽停车父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    let agent_loop = Arc::new(AgentLoop::new(
        Box::new(PlanChainMockProvider { content: None }),
        AgentConfig::default(),
    ));
    let hub = Arc::new(EventHub::new());
    let mut rx = hub.subscribe();
    let plan_id = "pl-park-1".to_string();
    RUNNING_PLANS.lock().insert(
        plan_id.clone(),
        RunningPlan {
            issue_id: issue.id,
            started_at: std::time::Instant::now(),
            attempt: 1,
            phase: "planning",
        },
    );
    let env = Arc::new(PlanChainEnv {
        store: store.clone(),
        cluster: None,
        agent_loop,
        issue: issue.clone(),
        actor: Actor::admin("tester"),
        home: Some(dir.clone()),
        hub: Some(hub.clone()),

        estop: None,
    });
    spawn_plan_timeout_watch(
        env,
        plan_id.clone(),
        1,
        BoardPlanConfig {
            timeout_secs: 1,
            max_attempts: 1,
            timeout_reattempt: true,
            restart_recover: true,
            ..Default::default()
        },
    );
    wait_for_comment(&store, issue.id, "已连续超时 1 次", 1).await;
    wait_for_comment(&store, issue.id, "请人工处理", 1).await;
    let evt = wait_for_event(&mut rx, "board.plan_failed").await;
    assert_eq!(evt.data["issue_id"], issue.id);
    // 停车 = 无新链：无「已开始自动拆解」评论（本测试没跑过首链）。
    let started = store
        .list_comments(issue.id)
        .unwrap()
        .iter()
        .filter(|c| c.content.contains("已开始自动拆解"))
        .count();
    assert_eq!(started, 0, "停车后不得有新拆解链");
    let _ = std::fs::remove_dir_all(&dir);
}

/// timeout_reattempt=false：超时不重拆直接转人工（开关语义独立于 attempt）。
#[tokio::test]
async fn plan_timeout_watch_parks_when_reattempt_disabled() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    let dir = unique_dir("plan-timeout-noretry");
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "reattempt 关停车父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    let agent_loop = Arc::new(AgentLoop::new(
        Box::new(PlanChainMockProvider { content: None }),
        AgentConfig::default(),
    ));
    let plan_id = "pl-noretry-1".to_string();
    RUNNING_PLANS.lock().insert(
        plan_id.clone(),
        RunningPlan {
            issue_id: issue.id,
            started_at: std::time::Instant::now(),
            attempt: 1,
            phase: "planning",
        },
    );
    let env = Arc::new(PlanChainEnv {
        store: store.clone(),
        cluster: None,
        agent_loop,
        issue: issue.clone(),
        actor: Actor::admin("tester"),
        home: Some(dir.clone()),
        hub: None,

        estop: None,
    });
    spawn_plan_timeout_watch(
        env,
        plan_id.clone(),
        1,
        BoardPlanConfig {
            timeout_secs: 1,
            max_attempts: 3,
            timeout_reattempt: false,
            restart_recover: true,
            ..Default::default()
        },
    );
    wait_for_comment(&store, issue.id, "自动重拆未开启", 1).await;
    let started = store
        .list_comments(issue.id)
        .unwrap()
        .iter()
        .filter(|c| c.content.contains("已开始自动拆解"))
        .count();
    assert_eq!(started, 0, "reattempt 关不得有新拆解链");
    let _ = std::fs::remove_dir_all(&dir);
}

/// timeout_secs=0 = 不限：不挂监视（条目原样保留、零评论零事件）。
#[tokio::test]
async fn plan_timeout_watch_disabled_when_zero() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    let dir = unique_dir("plan-timeout-zero");
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "不限时父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    let agent_loop = Arc::new(AgentLoop::new(
        Box::new(PlanChainMockProvider { content: None }),
        AgentConfig::default(),
    ));
    let plan_id = "pl-zero-1".to_string();
    RUNNING_PLANS.lock().insert(
        plan_id.clone(),
        RunningPlan {
            issue_id: issue.id,
            started_at: std::time::Instant::now(),
            attempt: 1,
            phase: "planning",
        },
    );
    let env = Arc::new(PlanChainEnv {
        store: store.clone(),
        cluster: None,
        agent_loop,
        issue: issue.clone(),
        actor: Actor::admin("tester"),
        home: Some(dir.clone()),
        hub: None,

        estop: None,
    });
    spawn_plan_timeout_watch(
        env,
        plan_id.clone(),
        1,
        BoardPlanConfig {
            timeout_secs: 0,
            ..Default::default()
        },
    );
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        RUNNING_PLANS.lock().get("pl-zero-1").is_some(),
        "0=不限：监视不摘条目"
    );
    assert!(store.list_comments(issue.id).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// superseded 双闸
// ---------------------------------------------------------------------------

/// superseded 双闸·成功路径：LLM 返回前条目被监视摘除（已被重拆链
/// 取代）→ 静默放弃：status=superseded、不落缓存、无完成评论、无 plan_ready。
#[tokio::test]
async fn plan_chain_superseded_success_path_is_silent() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    let dir = unique_dir("plan-superseded-ok");
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "被取代父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    let plan_id = "pl-sup-ok".to_string();
    RUNNING_PLANS.lock().insert(
        plan_id.clone(),
        RunningPlan {
            issue_id: issue.id,
            started_at: std::time::Instant::now(),
            attempt: 1,
            phase: "planning",
        },
    );
    let agent_loop = Arc::new(AgentLoop::new(
        Box::new(SupersededMockProvider {
            plan_id: plan_id.clone(),
            content: Some(r#"[{"title":"旧链子单","depends_on":[]}]"#.to_string()),
        }),
        AgentConfig::default(),
    ));
    let hub = Arc::new(EventHub::new());
    let mut rx = hub.subscribe();
    let out = execute_plan_chain(
        &store,
        None,
        agent_loop,
        issue.clone(),
        Actor::admin("tester"),
        &plan_id,
        Some(&dir),
        Some(hub.as_ref()),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], "superseded", "{out}");
    assert!(
        PLAN_CACHE.lock().get("pl-sup-ok").is_none(),
        "被取代链不得落预览缓存"
    );
    let comments = store.list_comments(issue.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("planner 拆解完成")),
        "被取代链不得发完成评论: {comments:?}"
    );
    // 事件面：只允许链起点自己的 plan_started（链自身发的），无 plan_ready /
    // plan_failed（旧链迟到事件会撤掉新链横幅——双闸本意）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
    while std::time::Instant::now() < deadline {
        match rx.try_recv() {
            Ok(evt) if evt.event_type == "board.plan_started" => continue,
            Ok(evt) => panic!("被取代链不得再发事件: {}", evt.event_type),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(e) => panic!("事件通道异常: {e}"),
        }
    }
    RUNNING_PLANS.lock().remove(&plan_id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// superseded 双闸·失败路径：旧链 planner 失败且已被取代 → 返回
/// Ok(superseded)（不外抛错误），无失败评论、无 plan_failed（旧链迟到的
/// 失败事件会撤掉新链横幅——双闸的本意）。
#[tokio::test]
async fn plan_chain_superseded_failure_path_is_silent() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    let dir = unique_dir("plan-superseded-err");
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "被取代且失败父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    let plan_id = "pl-sup-err".to_string();
    RUNNING_PLANS.lock().insert(
        plan_id.clone(),
        RunningPlan {
            issue_id: issue.id,
            started_at: std::time::Instant::now(),
            attempt: 1,
            phase: "planning",
        },
    );
    let agent_loop = Arc::new(AgentLoop::new(
        Box::new(SupersededMockProvider {
            plan_id: plan_id.clone(),
            content: None,
        }),
        AgentConfig::default(),
    ));
    let hub = Arc::new(EventHub::new());
    let mut rx = hub.subscribe();
    let out = execute_plan_chain(
        &store,
        None,
        agent_loop,
        issue.clone(),
        Actor::admin("tester"),
        &plan_id,
        Some(&dir),
        Some(hub.as_ref()),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], "superseded", "{out}");
    let comments = store.list_comments(issue.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("planner 拆解失败")),
        "被取代链不得发失败评论: {comments:?}"
    );
    // 事件面：只允许链起点自己的 plan_started，无 plan_failed。
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
    while std::time::Instant::now() < deadline {
        match rx.try_recv() {
            Ok(evt) if evt.event_type == "board.plan_started" => continue,
            Ok(evt) => panic!("被取代链不得再发事件: {}", evt.event_type),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(e) => panic!("事件通道异常: {e}"),
        }
    }
    RUNNING_PLANS.lock().remove(&plan_id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// sanitize_ac_draft 直测（BUG-20261128-022：围栏剥壳接单一真相源
/// strip_outer_code_fence——语言标签不得泄漏进正文首行；内层代码块与
/// 其后正文零触碰）。
#[test]
fn sanitize_ac_draft_strips_fence_without_leaking_language_tag() {
    // 语言标注围栏：只剥壳，标签不泄漏。
    assert_eq!(
        sanitize_ac_draft("```markdown\n- 条目一\n- 条目二\n```").unwrap(),
        "- 条目一\n- 条目二"
    );
    // 裸围栏。
    assert_eq!(sanitize_ac_draft("```\n正文\n```").unwrap(), "正文");
    // 无围栏 trim。
    assert_eq!(sanitize_ac_draft("  正文  ").unwrap(), "正文");
    // 内层代码块 + 其后正文：只动结尾。
    let wrapped = "```markdown\nHEAD\n```bash\nrun x\n```\nTAIL\n```";
    assert_eq!(
        sanitize_ac_draft(wrapped).unwrap(),
        "HEAD\n```bash\nrun x\n```\nTAIL",
        "内层围栏与其后正文必须原样保留"
    );
    // JSON 形态拒绝（误入拆解角色）语义不变。
    assert!(sanitize_ac_draft("```json\n[{\"a\":1}]\n```").is_err());
    // 空产出拒绝。
    assert!(sanitize_ac_draft("```markdown\n\n```").is_err());
}

/// superseded 双闸·规格蒸馏臂（等人版）：蒸馏成功但链已被超时重拆取代
/// → 静默放弃：不挂规格触点卡、不转承载单状态、不发挂卡后事件。缺此哨
/// = 双规格卡（两链并发蒸馏各挂一张）→ 双 settle → resume 钩子双发车。
#[tokio::test]
async fn plan_chain_superseded_spec_wait_arm_skips_card() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("plan-sup-spec-wait");
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "规格蒸馏被取代父单".to_string(),
            quality: "experience".into(),
            unattended: Some(false),
            creator: Actor::admin("tester"),
            ..Default::default()
        })
        .unwrap();
    let plan_id = "pl-sup-spec-wait".to_string();
    RUNNING_PLANS.lock().insert(
        plan_id.clone(),
        RunningPlan {
            issue_id: issue.id,
            started_at: std::time::Instant::now(),
            attempt: 1,
            phase: "spec-distill",
        },
    );
    // 蒸馏正常出稿（可解析 spec JSON）——证明「蒸馏成功但被取代」也放弃。
    let agent_loop = Arc::new(AgentLoop::new(
        Box::new(SupersededMockProvider {
            plan_id: plan_id.clone(),
            content: Some(
                r#"{"version":"v1","spec":"核心循环正文","assumptions":["鼠标操作"],"acceptance_checks":["棋盘可见"]}"#
                    .to_string(),
            ),
        }),
        AgentConfig::default(),
    ));
    let hub = Arc::new(EventHub::new());
    let mut rx = hub.subscribe();
    let out = execute_plan_chain(
        &store,
        None,
        agent_loop,
        issue.clone(),
        Actor::admin("tester"),
        &plan_id,
        Some(&dir),
        Some(hub.as_ref()),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], "superseded", "{out}");
    assert!(
        store
            .list_touchpoints_by_issue(issue.id)
            .unwrap()
            .is_empty(),
        "被取代链不得挂规格触点卡"
    );
    let after = store.get_issue(issue.id).unwrap();
    assert_eq!(
        after.status,
        nemesis_board::models::IssueStatus::Backlog,
        "被取代链不得转承载单状态"
    );
    let comments = store.list_comments(issue.id).unwrap();
    assert!(
        !comments.iter().any(|c| c.content.contains("触点已挂卡")),
        "被取代链不得发挂卡评论: {comments:?}"
    );
    // 事件面：只允许链起点自己的 plan_started。
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
    while std::time::Instant::now() < deadline {
        match rx.try_recv() {
            Ok(evt) if evt.event_type == "board.plan_started" => continue,
            Ok(evt) => panic!("被取代链不得再发事件: {}", evt.event_type),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(e) => panic!("事件通道异常: {e}"),
        }
    }
    RUNNING_PLANS.lock().remove(&plan_id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// superseded 双闸·规格蒸馏臂（无人值守直通版）：被取代 = 不评论、不挂卡、
/// 不烧录、不进 planner——新链重走 DistillProceed 全程，旧链在此之后做的
/// 一切都是与新链重复的副作用。
#[tokio::test]
async fn plan_chain_superseded_spec_proceed_arm_skips_defaults() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("plan-sup-spec-proceed");
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "无人值守规格被取代父单".to_string(),
            quality: "experience".into(),
            unattended: Some(true),
            creator: Actor::admin("tester"),
            ..Default::default()
        })
        .unwrap();
    let plan_id = "pl-sup-spec-proceed".to_string();
    RUNNING_PLANS.lock().insert(
        plan_id.clone(),
        RunningPlan {
            issue_id: issue.id,
            started_at: std::time::Instant::now(),
            attempt: 1,
            phase: "spec-distill",
        },
    );
    let agent_loop = Arc::new(AgentLoop::new(
        Box::new(SupersededMockProvider {
            plan_id: plan_id.clone(),
            content: Some(
                r#"{"version":"v1","spec":"直通规格正文","assumptions":["假设甲"],"acceptance_checks":["条款一"]}"#
                    .to_string(),
            ),
        }),
        AgentConfig::default(),
    ));
    let hub = Arc::new(EventHub::new());
    let mut rx = hub.subscribe();
    let out = execute_plan_chain(
        &store,
        None,
        agent_loop,
        issue.clone(),
        Actor::admin("tester"),
        &plan_id,
        Some(&dir),
        Some(hub.as_ref()),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], "superseded", "{out}");
    assert!(
        store
            .list_touchpoints_by_issue(issue.id)
            .unwrap()
            .is_empty(),
        "被取代链不得挂规格触点（含默认收口卡）"
    );
    let after = store.get_issue(issue.id).unwrap();
    assert!(
        !after.description.contains("## 📐 规格"),
        "被取代链不得烧录规格进描述: {}",
        after.description
    );
    let comments = store.list_comments(issue.id).unwrap();
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("无人值守：规格已蒸馏")),
        "被取代链不得发蒸馏完成评论: {comments:?}"
    );
    // 事件面：只允许链起点自己的 plan_started。
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
    while std::time::Instant::now() < deadline {
        match rx.try_recv() {
            Ok(evt) if evt.event_type == "board.plan_started" => continue,
            Ok(evt) => panic!("被取代链不得再发事件: {}", evt.event_type),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => break,
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => continue,
            Err(e) => panic!("事件通道异常: {e}"),
        }
    }
    RUNNING_PLANS.lock().remove(&plan_id);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 重启恢复
// ---------------------------------------------------------------------------

/// 重启恢复（单测臂）：中断形态命中（backlog/todo + 最新系统评论=
/// 拆解中 + 无子单 + 不在 RUNNING_PLANS）→ 自动重拆；守卫臂：开关关 /
/// estop 挂起 / 有子单 / 最新系统评论已被顶掉 / 非 backlog 状态均不恢复。
#[tokio::test]
async fn recover_interrupted_plans_scans_and_respects_guards() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    let dir = unique_dir("plan-recover-n1");
    let store = test_store(&dir);
    let agent_loop = Arc::new(AgentLoop::new(
        Box::new(PlanChainMockProvider { content: None }),
        AgentConfig::default(),
    ));
    let hub = Arc::new(EventHub::new());
    let started_comment = |id: i64| nemesis_board::models::NewComment {
        issue_id: id,
        author: nemesis_board::Actor::system("board"),
        content: "🧩 已开始自动拆解（planner 运行中，通常 3~8 分钟）".to_string(),
        parent_id: None,
        ctype: nemesis_board::models::CommentType::System,
    };
    // 命中形态。
    let hit = store
        .create_issue(NewIssue {
            title: "中断残留父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    store.add_comment(started_comment(hit.id)).unwrap();
    // 守卫臂 1：最新系统评论被失败评论顶掉（非中断形态）。
    let done = store
        .create_issue(NewIssue {
            title: "已收口父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    store.add_comment(started_comment(done.id)).unwrap();
    store
        .add_comment(nemesis_board::models::NewComment {
            issue_id: done.id,
            author: nemesis_board::Actor::system("board"),
            content: "❌ planner 拆解失败：provider exploded".to_string(),
            parent_id: None,
            ctype: nemesis_board::models::CommentType::System,
        })
        .unwrap();
    // 守卫臂 2：已有子单（拆解实际发过车）→ 让位。
    let parent = store
        .create_issue(NewIssue {
            title: "有子单父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    store.add_comment(started_comment(parent.id)).unwrap();
    store
        .create_issue(NewIssue {
            title: "历史子单".to_string(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    // 守卫臂 3：非 backlog 状态（in_progress 天然不在扫描集）。
    let active = store
        .create_issue(NewIssue {
            title: "进行中父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    store.add_comment(started_comment(active.id)).unwrap();
    store
        .transition_issue(
            active.id,
            nemesis_board::IssueStatus::InProgress,
            &nemesis_board::Actor::admin("tester"),
        )
        .unwrap();

    // 守卫臂 4：estop 挂起 → 全跳过（急停意志优先）。
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    estop.trigger();
    assert_eq!(
        recover_interrupted_plans(
            &store,
            None,
            agent_loop.clone(),
            Some(dir.clone()),
            Some(hub.clone()),
            Some(&estop)
        ),
        0,
        "estop 挂起不得恢复拆解"
    );
    estop.release();

    // 守卫臂 5：开关关（config.json board.plan.restart_recover=false）→ 0。
    std::fs::write(
        dir.join("config.json"),
        serde_json::json!({"board": {"plan": {"restart_recover": false}}}).to_string(),
    )
    .unwrap();
    assert_eq!(
        recover_interrupted_plans(
            &store,
            None,
            agent_loop.clone(),
            Some(dir.clone()),
            Some(hub.clone()),
            None
        ),
        0,
        "restart_recover=false 不得恢复拆解"
    );
    std::fs::remove_file(dir.join("config.json")).unwrap();

    // 主臂：恢复命中形态 1 个（done/parent/active 三守卫臂被排除）。
    let recovered = recover_interrupted_plans(
        &store,
        None,
        agent_loop,
        Some(dir.clone()),
        Some(hub.clone()),
        None,
    );
    assert_eq!(recovered, 1, "只有中断残留父单应被恢复");
    wait_for_comment(&store, hit.id, "检测到上次拆解因重启中断", 1).await;
    // 恢复链真实发车：恢复链自己的「已开始自动拆解」（夹具首评论同文——
    // 等第 2 条，防 wait 被夹具立即满足后 count 跑在 spawn 落盘前）。
    wait_for_comment(&store, hit.id, "已开始自动拆解", 2).await;
    let started_count = store
        .list_comments(hit.id)
        .unwrap()
        .iter()
        .filter(|c| c.content.contains("已开始自动拆解"))
        .count();
    assert_eq!(started_count, 2, "恢复应发起新拆解链");
    // 幂等：恢复后单子已在 RUNNING_PLANS（新链在途）——再扫不重复恢复。
    let again = recover_interrupted_plans(
        &store,
        None,
        Arc::new(AgentLoop::new(
            Box::new(PlanChainMockProvider { content: None }),
            AgentConfig::default(),
        )),
        Some(dir.clone()),
        Some(hub.clone()),
        None,
    );
    assert_eq!(again, 0, "在途链让位：不得重复恢复");
    // 清理：恢复链（默认 cfg 1200s 监视）条目兜底清。
    RUNNING_PLANS.lock().retain(|_, r| r.issue_id != hit.id);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 覆盖模型解析 + autopilot 发车
// ---------------------------------------------------------------------------

/// BUG `board.plan.model` dead-key 修复回归：覆盖解析 helper 的
/// 三臂（解析成功 / 未配置·空别名回落 None / 未知别名回落 None——不
/// fail-closed，warn 留痕）。
#[test]
fn board_plan_model_swap_resolution_arms() {
    // ① home 无 config.json → None（无覆盖 = 主模型，安静回落）。
    let dir = unique_dir("plan-swap-empty");
    std::fs::create_dir_all(&dir).unwrap();
    assert!(board_plan_model_swap(Some(&dir)).is_none());

    // ② 合法别名 → Some，模型名是解析后的裸名（provider 前缀剥掉）。
    let dir = unique_dir("plan-swap-ok");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        r#"{
            "model_list": [
                {"model_name": "planner-model", "model": "openai/planner-x", "api_key": "k"}
            ],
            "board": {"plan": {"model": "planner-model"}}
        }"#,
    )
    .unwrap();
    let swap = board_plan_model_swap(Some(&dir)).expect("alias resolves");
    assert_eq!(swap.1, "planner-x");

    // ③ 显式空串 = 显式不覆盖 → None。
    let dir = unique_dir("plan-swap-blank");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        r#"{"board": {"plan": {"model": ""}}}"#,
    )
    .unwrap();
    assert!(board_plan_model_swap(Some(&dir)).is_none());

    // ④ 未知别名 → None（warn + 回落主模型，不 panic 不 fail-closed）。
    let dir = unique_dir("plan-swap-unknown");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        r#"{"board": {"plan": {"model": "no-such-alias"}}}"#,
    )
    .unwrap();
    assert!(board_plan_model_swap(Some(&dir)).is_none());

    for d in [
        unique_dir("plan-swap-empty"),
        unique_dir("plan-swap-ok"),
        unique_dir("plan-swap-blank"),
        unique_dir("plan-swap-unknown"),
    ] {
        let _ = std::fs::remove_dir_all(&d);
    }
}

/// autopilot 发车（S3 效果层本体）：槽填充 → planning + plan_id + 后台链
/// 真实发车（预览按 plan_id 入缓存）。
#[tokio::test]
async fn fire_autopilot_plan_chain_filled_slot_writes_preview() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("bot-ap-filled");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "发车父单".into(),
            ..Default::default()
        })
        .unwrap();
    // 动态解析槽（RwLock 无 OnceLock 的 set-once 语义，直接填充）。
    let slot = Arc::new(parking_lot::RwLock::new(None::<Arc<AgentLoop>>));
    *slot.write() = Some(Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    )));
    let ap_ctx = AutoPlanContext {
        moderator_slot: slot,
        home: dir.clone(),
        hub: Some(Arc::new(EventHub::new())),
    };
    let out = fire_autopilot_plan_chain(
        &store,
        issue.id,
        &Actor::admin("tester"),
        Some(&ap_ctx),
        None,
        None,
    );
    assert_eq!(out["status"], serde_json::json!("planning"), "{out}");
    let plan_id = out["plan_id"].as_str().unwrap().to_string();
    let mut chained = false;
    for _ in 0..100 {
        if PLAN_CACHE.lock().contains_key(&plan_id) {
            chained = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(chained, "后台链应把预览写进缓存 plan_id={plan_id}");
    PLAN_CACHE.lock().remove(&plan_id);
    RUNNING_PLANS.lock().retain(|_, r| r.issue_id != issue.id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261209-039：同 issue 重复拆解 → 新预览插入前摘除同 issue 旧预览
/// （issue_plan 契约「新 plan_id 覆盖旧预览」此前未实现——PLAN_CACHE 只按
/// TTL 清扫，重复拆解后 plan.list find 恢复到最旧预览）。
#[tokio::test]
async fn agt_execute_plan_chain_evicts_stale_preview_for_same_issue() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与派发闸测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("agt-chain-evict");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "重复拆解父单".into(),
            ..Default::default()
        })
        .unwrap();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let hub = EventHub::new();

    // 预置同 issue 旧预览（回拨 120s，TTL 600s 内存活）；纪元余量不足诚实跳过。
    let Some(older) = std::time::Instant::now().checked_sub(std::time::Duration::from_secs(120))
    else {
        eprintln!("SKIP 驱逐断言：系统刚启动，Instant 纪元余量不足 120s");
        return;
    };
    PLAN_CACHE.lock().insert(
        "agt-plan-stale".to_string(),
        PlanPreview {
            issue_id: parent.id,
            subs: Vec::new(),
            downgrades: Vec::new(),
            scope_expansions: Vec::new(),
            created_at: older,
        },
    );

    let out = execute_plan_chain(
        &store,
        None,
        al,
        parent.clone(),
        Actor::admin("agt"),
        "agt-plan-fresh",
        None,
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], serde_json::json!("planned"), "{out}");
    let cache = PLAN_CACHE.lock();
    assert!(
        cache.contains_key("agt-plan-fresh"),
        "新预览应入缓存: {:?}",
        cache.keys().collect::<Vec<_>>()
    );
    assert!(
        !cache.contains_key("agt-plan-stale"),
        "同 issue 旧预览应被摘除（BUG-20261209-039）: {:?}",
        cache.keys().collect::<Vec<_>>()
    );
    drop(cache);
    // 防御清理：static 进程级共享。
    PLAN_CACHE.lock().remove("agt-plan-fresh");
    RUNNING_PLANS.lock().retain(|_, r| r.issue_id != parent.id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// autopilot 发车降级臂（web 空槽测试的语义腿迁入）：moderator 槽空 →
/// WARN + 系统评论 + skipped JSON（cron 回调不炸，下轮触发自动恢复）。
#[tokio::test]
async fn fire_autopilot_plan_chain_empty_slot_degrades_with_comment() {
    let dir = unique_dir("bot-ap-empty");
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "槽空发车父单".into(),
            ..Default::default()
        })
        .unwrap();
    let ap_ctx = AutoPlanContext {
        moderator_slot: Arc::new(parking_lot::RwLock::new(None)), // 永不填充
        home: dir.clone(),
        hub: None,
    };
    let out = fire_autopilot_plan_chain(
        &store,
        issue.id,
        &Actor::admin("admin"),
        Some(&ap_ctx),
        None,
        None,
    );
    assert_eq!(out["status"], serde_json::json!("skipped"));
    assert_eq!(out["reason"], serde_json::json!("moderator loop 未就绪"));
    // 系统评论落痕（下轮触发自动恢复的可观测性）。
    let comments = store.list_comments(issue.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("moderator agent 未就绪")),
        "应有降级系统评论: {comments:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// autopilot 发车 None 臂：入口无运行时上下文（CLI 手跑）→ skipped 说明，
/// 不碰链路不落评论。
#[test]
fn fire_autopilot_plan_chain_none_ctx_reports_skipped() {
    let dir = unique_dir("bot-ap-none");
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "None 臂父单".into(),
            ..Default::default()
        })
        .unwrap();
    let out = fire_autopilot_plan_chain(&store, issue.id, &Actor::admin("admin"), None, None, None);
    assert_eq!(out["status"], serde_json::json!("skipped"));
    assert!(
        out["reason"]
            .as_str()
            .unwrap()
            .contains("无 moderator/事件上下文"),
        "{out}"
    );
    assert!(store.list_comments(issue.id).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 规格蒸馏闸（触点链路——效果语义在 bot）
// ---------------------------------------------------------------------------

/// DistillWait 臂：有人值守体验单 → 蒸馏落账挂卡 → waiting_human 提前
/// 返回（planner 未消费、无拆解评论、描述未烧录）。
#[tokio::test]
async fn test_spec_gate_distill_wait_hangs_card_and_early_returns() {
    // RUNNING_PLANS/PLAN_CACHE 进程级全局——与 plan 链测试同锁串行。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("tp-gate-wait");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let issue = experience_issue(&store, "等人体验单", Some(false));
    let actor = Actor::admin("agt");
    let hub = EventHub::new();
    let seen_distill = Arc::new(std::sync::Mutex::new(false));
    let seen_plan = Arc::new(std::sync::Mutex::new(false));
    let al = Arc::new(AgentLoop::new(
        Box::new(TpGateProvider {
            seen_distill: Arc::clone(&seen_distill),
            seen_plan: Arc::clone(&seen_plan),
        }),
        AgentConfig::default(),
    ));

    let out = execute_plan_chain(
        &store,
        None,
        al,
        issue.clone(),
        actor,
        "tp-gate-wait",
        None,
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .expect("DistillWait 提前返回 Ok");

    assert_eq!(out["status"], serde_json::json!("waiting_human"));
    assert_eq!(out["phase"], serde_json::json!("spec-distill"));
    assert_eq!(out["distilled"], serde_json::json!(true));
    let tp_id = out["touchpoint_id"].as_i64().expect("touchpoint_id");

    // 卡已挂（pending spec）+ 蒸馏 payload 结构化落账。
    let tp = store
        .get_touchpoint(tp_id)
        .expect("tp query")
        .expect("tp exists");
    assert_eq!(tp.kind, TouchpointKind::Spec);
    assert_eq!(tp.status, TouchpointStatus::Pending);
    let payload_spec = spec_from_payload(&tp.payload).expect("payload parseable");
    assert!(payload_spec.spec.contains("核心循环"));
    assert!(
        payload_spec.spec.contains("前 60 秒体验"),
        "蒸馏 spec 应带必须章节：{}",
        payload_spec.spec
    );

    // 承载单停在 in_review（等人）；描述未烧录（烧录只发生在确认臂）。
    let after = store.get_issue(issue.id).expect("issue re-read");
    assert_eq!(after.status, IssueStatus::InReview);
    assert!(
        !after.description.contains("## 📐 规格"),
        "等人臂不烧录描述"
    );

    // 诚实链：📐 蒸馏评论在场；🧩 拆解评论绝不出现（提前返回没拆解）。
    let comments = store.list_comments(issue.id).expect("comments");
    assert!(
        comments.iter().any(|c| c.content.contains("📐")),
        "应有 📐 蒸馏评论"
    );
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("已开始自动拆解")),
        "提前返回不得谎称已开始拆解"
    );

    // planner 未消费（等待中不拆解）。
    assert!(*seen_distill.lock().expect("lock"), "蒸馏 LLM 应被调用");
    assert!(!*seen_plan.lock().expect("lock"), "等人臂不得进 planner");
    assert!(store.list_children(issue.id).expect("children").is_empty());
}

/// DistillProceed 臂：无人值守体验单 → 蒸馏直通 → 烧录描述 + [CHECK]
/// 锚点源 + 假设清单评论 → planner 消费 → planned。
#[tokio::test]
async fn test_spec_gate_distill_proceed_distills_then_plans() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("tp-gate-proceed");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let issue = experience_issue(&store, "无人值守体验单", Some(true));
    let actor = Actor::admin("agt");
    let hub = EventHub::new();
    let seen_distill = Arc::new(std::sync::Mutex::new(false));
    let seen_plan = Arc::new(std::sync::Mutex::new(false));
    let al = Arc::new(AgentLoop::new(
        Box::new(TpGateProvider {
            seen_distill: Arc::clone(&seen_distill),
            seen_plan: Arc::clone(&seen_plan),
        }),
        AgentConfig::default(),
    ));

    let out = execute_plan_chain(
        &store,
        None,
        al,
        issue.clone(),
        actor,
        "tp-gate-proceed",
        None,
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .expect("DistillProceed 直通拆解");

    // 直通臂走完 planner（home=None → auto_confirm fail-closed → planned）。
    assert_eq!(out["status"], serde_json::json!("planned"));

    // 规格已烧进单据（描述小节 + [CHECK] 锚点源——锚点管线数据源）。
    let after = store.get_issue(issue.id).expect("issue re-read");
    assert!(after.description.contains("## 📐 规格（触点 v1）"));
    assert!(after.description.contains("核心循环"));
    let ac = after.acceptance_criteria.as_deref().expect("ac");
    assert!(ac.contains("[CHECK] 棋盘可见"));

    // 假设清单落账（📐 无人值守评论）。
    let comments = store.list_comments(issue.id).expect("comments");
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("无人值守") && c.content.contains("假设清单")),
        "无人值守臂应有假设清单评论"
    );
    assert!(*seen_distill.lock().expect("lock"), "蒸馏 LLM 应被调用");
    assert!(*seen_plan.lock().expect("lock"), "直通臂应进 planner");
}

// ---------------------------------------------------------------------------
// planner 失败自动重试（BUG：终态失败无自动续拆）+ 停车档案归档
// ---------------------------------------------------------------------------

/// 重试退避公式：base × 2^(attempt-1) 封顶 300s；base=0 恒 0（立即重试）。
#[test]
fn retry_backoff_formula_exponential_capped() {
    assert_eq!(retry_backoff_secs(0, 1), 0, "base 0 = 立即重试");
    assert_eq!(retry_backoff_secs(0, 9), 0);
    assert_eq!(retry_backoff_secs(30, 1), 30);
    assert_eq!(retry_backoff_secs(30, 2), 60);
    assert_eq!(retry_backoff_secs(30, 3), 120);
    assert_eq!(retry_backoff_secs(30, 4), 240);
    assert_eq!(retry_backoff_secs(30, 5), 300, "第 5 次起封顶 300s");
    assert_eq!(retry_backoff_secs(30, 100), 300);
}

/// planner 失败 → 重试臂：🔄 评论留痕 + Ok(retrying) + respawn 闭包携带
/// attempt=2 新 plan_id 发车（home 配 retry_backoff_secs=0 免等待；
/// estop=None = 退避不可中断，0s 退避不经睡眠）。
#[tokio::test]
async fn test_retry_armed_on_planner_failure() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("bot-retry-on");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        r#"{"board":{"plan":{"retry_backoff_secs":0}}}"#,
    )
    .unwrap();
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "重试臂父单".into(),
            ..Default::default()
        })
        .unwrap();
    let hub = EventHub::new();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtDownProvider),
        AgentConfig::default(),
    ));
    let respawned: Arc<std::sync::Mutex<Vec<(String, u32)>>> = Default::default();
    let respawn: PlanRespawnFn = {
        let cap = respawned.clone();
        Arc::new(
            move |plan_id: String, attempt: u32, _cfg: BoardPlanConfig| {
                cap.lock().unwrap().push((plan_id, attempt));
            },
        )
    };
    let out = execute_plan_chain(
        &store,
        None,
        al,
        parent.clone(),
        Actor::admin("tester"),
        "bot-retry-1",
        Some(dir.as_path()),
        Some(&hub),
        1,
        Some(&respawn),
        None,
    )
    .await
    .expect("重试臂 = Ok(retrying)，非 Err 停车");
    assert_eq!(out["status"], serde_json::json!("retrying"));
    assert_eq!(out["attempt"], serde_json::json!(2));
    // 🔄 评论持久留痕；❌ 停车评论不存在（未到停车面）。
    wait_for_comment(&store, parent.id, "🔄 planner 拆解失败", 1).await;
    let comments = store.list_comments(parent.id).unwrap();
    assert!(
        !comments.iter().any(|c| c.content.contains("❌")),
        "重试臂不得落停车评论: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    // respawn 回调收到新链（新 plan_id + attempt 2），恰一次。
    let got = respawned.lock().unwrap();
    assert_eq!(got.len(), 1, "respawn 恰被调一次: {got:?}");
    assert_eq!(got[0].1, 2);
    assert!(got[0].0.starts_with("plan-"), "新链用标准 plan-id 形态");
    assert_ne!(got[0].0, "bot-retry-1", "新 plan_id 不与旧链同名");
    drop(got);
    RUNNING_PLANS.lock().retain(|_, r| r.issue_id != parent.id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// attempt 耗尽（attempt == max_attempts）→ 停车面：Err 透传 + ❌ 评论 +
/// respawn 不被调（无发车）。
#[tokio::test]
async fn test_retry_exhausted_parks_with_no_respawn() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("bot-retry-exhausted");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        r#"{"board":{"plan":{"retry_backoff_secs":0}}}"#,
    )
    .unwrap();
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "耗尽停车父单".into(),
            ..Default::default()
        })
        .unwrap();
    let hub = EventHub::new();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtDownProvider),
        AgentConfig::default(),
    ));
    let respawned: Arc<std::sync::Mutex<Vec<(String, u32)>>> = Default::default();
    let respawn: PlanRespawnFn = {
        let cap = respawned.clone();
        Arc::new(
            move |plan_id: String, attempt: u32, _cfg: BoardPlanConfig| {
                cap.lock().unwrap().push((plan_id, attempt));
            },
        )
    };
    let err = execute_plan_chain(
        &store,
        None,
        al,
        parent.clone(),
        Actor::admin("tester"),
        "bot-retry-x",
        Some(dir.as_path()),
        Some(&hub),
        5, // max_attempts 默认 5：attempt=5 已到顶 → 停车
        Some(&respawn),
        None,
    )
    .await
    .expect_err("耗尽 = Err 停车");
    assert!(err.contains("provider down"), "透传原始失败: {err}");
    wait_for_comment(&store, parent.id, "❌ planner 拆解失败", 1).await;
    assert!(
        respawned.lock().unwrap().is_empty(),
        "耗尽臂不得再发车: {:?}",
        *respawned.lock().unwrap()
    );
    RUNNING_PLANS.lock().retain(|_, r| r.issue_id != parent.id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// retry_on_error=false → 首败即停车（旧行为，开关可回退）：Err + ❌ 评论 +
/// respawn 不被调。
#[tokio::test]
async fn test_retry_disabled_parks_immediately() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("bot-retry-off");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.json"),
        r#"{"board":{"plan":{"retry_on_error":false,"retry_backoff_secs":0}}}"#,
    )
    .unwrap();
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "开关关停车父单".into(),
            ..Default::default()
        })
        .unwrap();
    let hub = EventHub::new();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtDownProvider),
        AgentConfig::default(),
    ));
    let respawned: Arc<std::sync::Mutex<Vec<(String, u32)>>> = Default::default();
    let respawn: PlanRespawnFn = {
        let cap = respawned.clone();
        Arc::new(
            move |plan_id: String, attempt: u32, _cfg: BoardPlanConfig| {
                cap.lock().unwrap().push((plan_id, attempt));
            },
        )
    };
    let err = execute_plan_chain(
        &store,
        None,
        al,
        parent.clone(),
        Actor::admin("tester"),
        "bot-retry-off",
        Some(dir.as_path()),
        Some(&hub),
        1,
        Some(&respawn),
        None,
    )
    .await
    .expect_err("开关关 = 首败即停车");
    assert!(err.contains("provider down"), "{err}");
    wait_for_comment(&store, parent.id, "❌ planner 拆解失败", 1).await;
    assert!(
        respawned.lock().unwrap().is_empty(),
        "开关关不得发车: {:?}",
        *respawned.lock().unwrap()
    );
    RUNNING_PLANS.lock().retain(|_, r| r.issue_id != parent.id);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 恢复扫描前缀族：🔄 planner 拆解失败（重试臂留痕）作为最新系统评论的
/// 单子，重启后同样被恢复扫描接续（旧形态只认 🧩 前缀——重启落在退避
/// 窗口/重试链中途 = 恢复断流，无人值守语义下停车待人工）。
#[tokio::test]
async fn recover_scan_accepts_retry_face_comment_prefix() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("plan-recover-retry-face");
    let store = test_store(&dir);
    let hub = Arc::new(EventHub::new());
    let hit = store
        .create_issue(NewIssue {
            title: "重试中断父单".to_string(),
            ..Default::default()
        })
        .unwrap();
    store
        .add_comment(nemesis_board::models::NewComment {
            issue_id: hit.id,
            author: nemesis_board::Actor::system("board"),
            content: "🔄 planner 拆解失败（attempt 1），30s 后自动重试（第 2 次）：planner LLM 调用失败: provider down".to_string(),
            parent_id: None,
            ctype: nemesis_board::models::CommentType::System,
        })
        .unwrap();
    // 良性 provider：恢复链跑通（planned fail-closed 回人工）不无限重试。
    let agent_loop = Arc::new(AgentLoop::new(
        Box::new(PlanChainMockProvider {
            content: Some(AGT_PLAN_JSON.to_string()),
        }),
        AgentConfig::default(),
    ));
    let recovered = recover_interrupted_plans(
        &store,
        None,
        agent_loop,
        Some(dir.clone()),
        Some(hub.clone()),
        None,
    );
    assert_eq!(recovered, 1, "重试面残留也应被恢复扫描接续");
    wait_for_comment(&store, hit.id, "检测到上次拆解因重启中断", 1).await;
    // 恢复链发车（夹具首评论是 🔄 面——恢复链的 🧩 是第一条「已开始」）。
    wait_for_comment(&store, hit.id, "已开始自动拆解", 1).await;
    RUNNING_PLANS.lock().retain(|_, r| r.issue_id != hit.id);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 标准确认触点（标准有效性闸批 3，无 PRD 流程）：拆解闸挂卡 + 续跑臂
// ---------------------------------------------------------------------------
// 触点漏斗层（respond 五动作/超时收口/workbench 投影）在 nemesis-web
// touchpoint_tests 钉死；这里测 bot 侧效果语义：execute_plan_chain 的
// 标准确认闸挂卡持有 + criteria_plan_resume 三臂。

/// 恒输出含宿主环境判据的计划：安卓实机验证（外族 OS 词 × 实测强制词
/// 共现——android 族与 windows/linux/macos 宿主都异族，跨平台确定性）。
const AGT_PLAN_ENV_JSON: &str = r#"[{"title":"安卓启动耗时子单","description":"在安卓实机上验证冷启动耗时","acceptance_criteria":"安卓实机冷启动 ≤ 2s 实测通过"}]"#;

struct AgtEnvPlannerProvider;

#[async_trait::async_trait]
impl LlmProvider for AgtEnvPlannerProvider {
    async fn chat(
        &self,
        _: &str,
        _: Vec<LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: AGT_PLAN_ENV_JSON.to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

#[tokio::test]
async fn criteria_gate_mount_holds_plan_and_hangs_card() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("crit-mount");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    // 用户原话点名安卓真机（豁免词在场 → 命中归 user_explicit_gaps 确认
    // 数据源，不是 AI 臆造违规）。
    let parent = store
        .create_issue(NewIssue {
            title: "标准确认拆解单".into(),
            description: "做个启动性能工具，我要求在安卓真机上看冷启动数据".into(),
            acceptance_criteria: Some("输出冷启动耗时数据".into()),
            ..Default::default()
        })
        .unwrap();
    let hub = EventHub::new();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtEnvPlannerProvider),
        AgentConfig::default(),
    ));
    let out = execute_plan_chain(
        &store,
        None,
        al,
        parent.clone(),
        Actor::admin("agt"),
        "crit-plan-mount",
        None,
        Some(&hub),
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        out["status"],
        serde_json::json!("criteria_confirm"),
        "{out}"
    );
    let tp_id = out["touchpoint_id"].as_i64().expect("touchpoint_id");
    let tp = store.get_touchpoint(tp_id).unwrap().unwrap();
    assert_eq!(tp.kind, TouchpointKind::Criteria);
    assert_eq!(tp.status, TouchpointStatus::Pending);
    let payload: serde_json::Value = serde_json::from_str(tp.payload.as_str()).unwrap();
    assert_eq!(payload["origin"], "plan_confirm");
    assert_eq!(payload["plan_id"], "crit-plan-mount");
    let gaps = payload["gaps"].as_array().expect("gaps array");
    assert!(
        !gaps.is_empty() && gaps[0].as_str().unwrap().contains("安卓"),
        "缺口应含安卓实机项: {gaps:?}"
    );

    // 持有计划在册（卡即窗口，无 TTL）；预览缓存不落（闸消费不进确认面板）。
    let held = CRITERIA_HELD_PLANS.lock().get(&parent.id).cloned();
    let held = held.expect("持有计划应在册");
    assert_eq!(held.plan_id, "crit-plan-mount");
    assert_eq!(held.subs.len(), 1);
    assert!(
        nemesis_workflow_core::plan_chain::consume_plan_preview("crit-plan-mount", parent.id)
            .is_err(),
        "标准确认挂卡时预览缓存不落（发车走持有表不走确认面板）"
    );

    // 挂卡评论 + 未物化子单 + 未走常规 planned 收尾评论。
    let comments = store.list_comments(parent.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("拆解出的验收标准需要你确认")
                && c.content.contains("宿主环境缺口")),
        "缺标准确认挂卡评论: {comments:?}"
    );
    assert!(
        !comments
            .iter()
            .any(|c| c.content.contains("planner 拆解完成")),
        "criteria_confirm 早退不走常规 planned 收尾"
    );
    assert!(
        store.list_children(parent.id).unwrap().is_empty(),
        "确认前不物化子单"
    );

    CRITERIA_HELD_PLANS.lock().remove(&parent.id);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn criteria_resume_confirm_dispatches_held_plan() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("crit-confirm");
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "标准确认发车单".into(),
            ..Default::default()
        })
        .unwrap();
    let subs: Vec<nemesis_board::PlannedSubIssue> =
        serde_json::from_str(AGT_PLAN_JSON).expect("plan json");
    CRITERIA_HELD_PLANS.lock().insert(
        parent.id,
        HeldPlan {
            plan_id: "crit-r1".into(),
            subs: subs.clone(),
            downgrades: vec![],
        },
    );

    criteria_plan_resume(&store, None, None, None, None, parent.id, "confirm", "").expect("resume");

    // 子单物化 + 确认评论 + 决策审计 + 持有表摘除。
    assert_eq!(store.list_children(parent.id).unwrap().len(), 2);
    let comments = store.list_comments(parent.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("标准确认通过") && c.content.contains("子单已建")),
        "缺标准确认发车评论: {comments:?}"
    );
    let acts = store.list_activity(parent.id).unwrap();
    assert!(
        acts.iter().any(|a| a.action == "auto_decide"
            && a.details
                .as_deref()
                .unwrap_or("")
                .contains("criteria_confirm_dispatch")),
        "缺 criteria_confirm_dispatch 决策审计: {acts:?}"
    );
    assert!(
        CRITERIA_HELD_PLANS.lock().get(&parent.id).is_none(),
        "发车后持有表应摘除"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn criteria_resume_confirm_without_held_plan_is_honest_err() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("crit-lost");
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "持有计划丢失单".into(),
            ..Default::default()
        })
        .unwrap();
    let err = criteria_plan_resume(&store, None, None, None, None, parent.id, "confirm", "")
        .expect_err("持有计划缺席应诚实报错");
    assert!(err.contains("持有计划已丢失"), "{err}");
    // 诚实路径留痕：人工重拆指引评论在盘。
    let comments = store.list_comments(parent.id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains("持有计划已丢失") && c.content.contains("重新拆解")),
        "缺丢失指引评论: {comments:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn criteria_resume_cut_injects_directive_and_drops_held_plan() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("crit-cut");
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "砍扩展单".into(),
            description: "做个计算器".into(),
            ..Default::default()
        })
        .unwrap();
    let subs: Vec<nemesis_board::PlannedSubIssue> =
        serde_json::from_str(AGT_PLAN_ENV_JSON).expect("plan json");
    CRITERIA_HELD_PLANS.lock().insert(
        parent.id,
        HeldPlan {
            plan_id: "crit-cut-1".into(),
            subs,
            downgrades: vec![],
        },
    );

    // agent_loop 缺席：重拆不发车（诚实 Err），但方向修订段已注入（裁决
    // 留痕不依赖 agent 在场——重启后人工重拆也读得到裁决）。
    let err = criteria_plan_resume(
        &store,
        None,
        None,
        None,
        None,
        parent.id,
        "cut_expansions",
        "GUI 面板超出我的原话范围",
    )
    .expect_err("agent 缺席应诚实报错");
    assert!(err.contains("主 agent 未就绪"), "{err}");
    let after = store.get_issue(parent.id).unwrap();
    assert!(
        after.description.contains("标准确认修订（人工裁决）")
            && after.description.contains("GUI 面板超出我的原话范围"),
        "方向修订段应注入描述: {}",
        after.description
    );
    assert!(
        CRITERIA_HELD_PLANS.lock().get(&parent.id).is_none(),
        "砍扩展应摘除持有计划"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn criteria_resume_cut_spawns_replan_chain_with_loop() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("cut-cut-spawn");
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "砍扩展重拆单".into(),
            description: "做个计算器".into(),
            ..Default::default()
        })
        .unwrap();
    let subs: Vec<nemesis_board::PlannedSubIssue> =
        serde_json::from_str(AGT_PLAN_ENV_JSON).expect("plan json");
    CRITERIA_HELD_PLANS.lock().insert(
        parent.id,
        HeldPlan {
            plan_id: "cut-cut-1".into(),
            subs,
            downgrades: vec![],
        },
    );
    // 良性 planner（无宿主判据的计划 → 重拆走常规 planned 路径收口）。
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    criteria_plan_resume(
        &store,
        Some(al),
        None,
        None,
        None,
        parent.id,
        "cut_expansions",
        "扩展不要",
    )
    .expect("resume");

    // 重拆链真实跑通：方向修订已注入 + 新链常规收尾评论落盘。
    let after = store.get_issue(parent.id).unwrap();
    assert!(
        after.description.contains("标准确认修订（人工裁决）"),
        "重拆前描述应带裁决段"
    );
    wait_for_comment(&store, parent.id, "planner 拆解完成", 1).await;
    assert!(
        CRITERIA_HELD_PLANS.lock().get(&parent.id).is_none(),
        "重拆链成功路径不回填持有表"
    );
    RUNNING_PLANS.lock().retain(|_, r| r.issue_id != parent.id);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn criteria_resume_unknown_action_is_loud() {
    let dir = unique_dir("crit-unknown");
    let store = test_store(&dir);
    let parent = store
        .create_issue(NewIssue {
            title: "未知动作单".into(),
            ..Default::default()
        })
        .unwrap();
    let err = criteria_plan_resume(&store, None, None, None, None, parent.id, "explode", "")
        .expect_err("未知动作应 loud 拒绝");
    assert!(err.contains("未知标准确认续跑动作"), "{err}");
    assert!(err.contains("confirm"), "报错应列动作词表: {err}");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 项目编排拆解闸端到端（2026-12-11 编排框架批1，计划 §七）
//
// 假流程经线程局部覆盖（orchestration::TestFlowOverrideGuard）进闸——
// 不动进程级 FLOWS 注册表，并行测试互不可见；#[tokio::test] 默认
// current_thread 运行时，测试体与被 await 的链路同线程，覆盖稳定可见。
// 四态：等人（提前返回 waiting_human 零副作用）/ 放行（链真到 planner）/
// Err 透传（诚实失败）/ 散单短路（现行为零编排）。
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// 假流程（static &'static 注入需要 Sync → 原子位驱动三态裁决）。
struct GateProbeFlow {
    verdict: AtomicU8,
    consulted: AtomicBool,
}

const GATE_AWAIT: u8 = 1;
const GATE_PROCEED: u8 = 2;
const GATE_FAIL: u8 = 3;

static GATE_PROBE_FLOW: GateProbeFlow = GateProbeFlow {
    verdict: AtomicU8::new(GATE_AWAIT),
    consulted: AtomicBool::new(false),
};

impl GateProbeFlow {
    fn arm(&self, v: u8) {
        self.verdict.store(v, Ordering::SeqCst);
        self.consulted.store(false, Ordering::SeqCst);
    }
}

impl ProjectOrchestration for GateProbeFlow {
    fn project_type(&self) -> &'static str {
        // 从不注册进 FLOWS——只经线程局部覆盖进闸。
        "test-gate-probe"
    }

    fn on_created(&self, _deps: &crate::board::review::BoardReviewDeps, _project_id: i64) {}

    fn before_plan(
        &self,
        _store: &Arc<BoardStore>,
        _issue: &nemesis_board::Issue,
    ) -> Result<PlanGate, String> {
        self.consulted.store(true, Ordering::SeqCst);
        match self.verdict.load(Ordering::SeqCst) {
            GATE_PROCEED => Ok(PlanGate::Proceed),
            GATE_FAIL => Err("流程闸内部失败（假流程注入）".to_string()),
            _ => Ok(PlanGate::AwaitHuman {
                reason: "流程环节未到：需求确认尚未完成（假流程注入）".to_string(),
            }),
        }
    }

    fn on_subtasks_complete(
        &self,
        _deps: &crate::board::review::BoardReviewDeps,
        _project_id: i64,
    ) {
    }

    fn recover(&self, _deps: &crate::board::review::BoardReviewDeps) {}

    fn on_touchpoint_resolved(
        &self,
        _deps: &crate::board::review::BoardReviewDeps,
        _project_id: i64,
        _issue_id: i64,
        _touchpoint_id: i64,
        _kind: nemesis_board::models::TouchpointKind,
        _action: &str,
        _human_input: &str,
    ) {
    }

    fn on_plan_dispatched(&self, _store: &Arc<BoardStore>, _project_id: i64, _sub_count: usize) {}

    fn on_project_pass(&self, _store: &Arc<BoardStore>, _project_id: i64) {}

    fn on_project_auto_pass(
        &self,
        _deps: &crate::board::review::BoardReviewDeps,
        _project_id: i64,
        _pass_note: &str,
    ) -> bool {
        false
    }
}

/// 等人臂：闸裁决 AwaitHuman → execute_plan_chain 提前返回 waiting_human
/// 载荷，零副作用（拆解评论不发、运行态不登记——超时监视与拆解恢复
/// 都因此不会误接手）。
#[tokio::test]
async fn flow_gate_awaits_human_before_any_side_effect() {
    // 写/读进程级 plan 全局——串行持锁 + 开场清残留（与链路测试同纪律）。
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    GATE_PROBE_FLOW.arm(GATE_AWAIT);
    let dir = unique_dir("flow-gate-await");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "流程闸等人单".into(),
            ..Default::default()
        })
        .unwrap();
    // 好 planner 在场：若闸失守，链会照常拆解——断言才能咬住「闸拦住了」。
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let _guard = TestFlowOverrideGuard::set(&GATE_PROBE_FLOW);
    let out = execute_plan_chain(
        &store,
        None,
        al,
        issue.clone(),
        Actor::admin("agt"),
        "flow-gate-await",
        None,
        None,
        1,
        None,
        None,
    )
    .await
    .unwrap();
    // 闸确实被咨询过（不是散单短路的巧合），且裁决 = 等人。
    assert!(
        GATE_PROBE_FLOW.consulted.load(Ordering::SeqCst),
        "假流程闸必须被咨询"
    );
    assert_eq!(out["status"], serde_json::json!("waiting_human"), "{out}");
    assert_eq!(out["phase"], serde_json::json!("flow-gate"));
    assert!(
        out["message"].as_str().unwrap().contains("环节未到"),
        "等人原因必须透出: {out}"
    );
    // 零副作用两证。
    assert!(
        store.list_comments(issue.id).unwrap().is_empty(),
        "流程闸等人不得发拆解评论"
    );
    assert!(
        nemesis_workflow_core::plan_chain::consume_plan_preview("flow-gate-await", issue.id)
            .is_err(),
        "流程闸等人不得登记拆解预览运行态"
    );
    drop(_guard);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 放行臂：闸裁决 Proceed → 链真跑到 planner（坏 planner 必败——链没跑
/// 就不会出现该错误文案，consulted 旗标钉住「过了闸」而非「没过闸」）。
#[tokio::test]
async fn flow_gate_proceed_lets_chain_reach_planner() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    GATE_PROBE_FLOW.arm(GATE_PROCEED);
    let dir = unique_dir("flow-gate-proceed");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "流程闸放行单".into(),
            ..Default::default()
        })
        .unwrap();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtBadPlannerProvider),
        AgentConfig::default(),
    ));
    let _guard = TestFlowOverrideGuard::set(&GATE_PROBE_FLOW);
    let err = execute_plan_chain(
        &store,
        None,
        al,
        issue.clone(),
        Actor::admin("agt"),
        "flow-gate-proceed",
        None,
        None,
        1,
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(
        GATE_PROBE_FLOW.consulted.load(Ordering::SeqCst),
        "假流程闸必须被咨询"
    );
    assert!(
        err.contains("连续 3 轮无法解析"),
        "放行后链必须真到 planner: {err}"
    );
    drop(_guard);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Err 透传臂：流程闸内部失败 → execute_plan_chain Err 透传（诚实失败
/// 不静默放行），同样零副作用。
#[tokio::test]
async fn flow_gate_err_passthrough_honest_failure() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    GATE_PROBE_FLOW.arm(GATE_FAIL);
    let dir = unique_dir("flow-gate-fail");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "流程闸失败单".into(),
            ..Default::default()
        })
        .unwrap();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let _guard = TestFlowOverrideGuard::set(&GATE_PROBE_FLOW);
    let err = execute_plan_chain(
        &store,
        None,
        al,
        issue.clone(),
        Actor::admin("agt"),
        "flow-gate-fail",
        None,
        None,
        1,
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(err.contains("流程闸内部失败"), "Err 原样透传: {err}");
    assert!(
        store.list_comments(issue.id).unwrap().is_empty(),
        "Err 透传同样零副作用（不发评论）"
    );
    assert!(
        nemesis_workflow_core::plan_chain::consume_plan_preview("flow-gate-fail", issue.id)
            .is_err(),
        "Err 透传同样零副作用（不登记运行态）"
    );
    drop(_guard);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 散单短路：无项目归属（无覆盖注入）→ 不咨询任何流程闸，链照常走
///（现行为零编排）。裁决位故意设 AWAIT——若编排被错误咨询，链会被拦成
/// waiting_human，断言当场咬住。
#[tokio::test]
async fn flow_gate_scattered_issue_skips_orchestration() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    GATE_PROBE_FLOW.arm(GATE_AWAIT);
    let dir = unique_dir("flow-gate-scatter");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let issue = store
        .create_issue(NewIssue {
            title: "散单零编排".into(),
            ..Default::default()
        })
        .unwrap();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let out = execute_plan_chain(
        &store,
        None,
        al,
        issue.clone(),
        Actor::admin("agt"),
        "flow-gate-scatter",
        None,
        None,
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], serde_json::json!("planned"), "{out}");
    assert_eq!(out["subs"], serde_json::json!(2));
    assert!(
        !GATE_PROBE_FLOW.consulted.load(Ordering::SeqCst),
        "散单不得咨询任何流程闸"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// requirement-dev 真实流程端到端回归锁（不走 TestFlowOverrideGuard，
// 直走真实 FLOWS 注册表路由 → RequirementDevFlow::before_plan）
// ---------------------------------------------------------------------------

/// 真实流程强闸端到端：requirement-dev 项目创建即 pending_confirm →
/// execute_plan_chain 提前返回 waiting_human，零副作用（评论不发、预览不记）。
#[cfg(feature = "requirement-dev")]
#[tokio::test]
async fn requirement_dev_pending_confirm_blocks_execute_plan_chain_with_zero_side_effects() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("reqdev-pending-confirm");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let proj = store
        .create_project(
            "reqdev-e2e-pending",
            "需求描述",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap();
    assert_eq!(proj.status, "pending_confirm");
    let issue = store
        .create_issue(NewIssue {
            title: "需求开发伞单".into(),
            project_id: Some(proj.id),
            ..Default::default()
        })
        .unwrap();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let out = execute_plan_chain(
        &store,
        None,
        al,
        issue.clone(),
        Actor::admin("agt"),
        "reqdev-pending-plan",
        None,
        None,
        1,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out["status"], serde_json::json!("waiting_human"), "{out}");
    assert_eq!(out["phase"], serde_json::json!("flow-gate"));
    assert!(
        out["message"]
            .as_str()
            .unwrap_or("")
            .contains("pending_confirm"),
        "等人原因须明示 pending_confirm: {out}"
    );
    assert!(
        store.list_comments(issue.id).unwrap().is_empty(),
        "方案未确认拦停不得发拆解评论"
    );
    assert!(
        nemesis_workflow_core::plan_chain::consume_plan_preview("reqdev-pending-plan", issue.id)
            .is_err(),
        "方案未确认拦停不得登记预览态"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 真实流程确认放行端到端：pending_confirm → active 转移完成后，
/// execute_plan_chain 放行进入 planner 并产出预期子单。
#[cfg(feature = "requirement-dev")]
#[tokio::test]
async fn requirement_dev_confirmed_active_lets_execute_plan_chain_succeed() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("reqdev-active-plan");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let proj = store
        .create_project(
            "reqdev-e2e-active",
            "需求描述",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap();
    store
        .update_project(
            proj.id,
            &nemesis_board::ProjectPatch {
                status: Some("active".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    let issue = store
        .create_issue(NewIssue {
            title: "已确认需求开发伞单".into(),
            project_id: Some(proj.id),
            ..Default::default()
        })
        .unwrap();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let out = execute_plan_chain(
        &store,
        None,
        al,
        issue.clone(),
        Actor::admin("agt"),
        "reqdev-active-plan",
        None,
        None,
        1,
        None,
        None,
    )
    .await
    .unwrap();
    // requirement-dev 确认卡=唯一人工点：链内按项目类型强制自动发车
    // （2026-12-13 live E2E 实证缺口修复；此前此处为 planned 等第二次
    // 人工确认）。无集群候选（cluster=None）→ 空池诚实停车，子单已建。
    assert_eq!(out["status"], serde_json::json!("dispatched"), "{out}");
    assert_eq!(out["subs"], serde_json::json!(2));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 真实流程两级任务树机器闸端到端：即使项目已 active，对子任务（已有
/// parent_issue_id）再发起 execute_plan_chain 必须 loud Err 且零副作用。
#[cfg(feature = "requirement-dev")]
#[tokio::test]
async fn requirement_dev_nested_subissue_rejected_with_zero_side_effects() {
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    let dir = unique_dir("reqdev-nested-reject");
    std::fs::create_dir_all(&dir).unwrap();
    let store = test_store(&dir);
    let proj = store
        .create_project(
            "reqdev-e2e-nested",
            "需求描述",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap();
    store
        .update_project(
            proj.id,
            &nemesis_board::ProjectPatch {
                status: Some("active".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    let parent = store
        .create_issue(NewIssue {
            title: "需求伞单".into(),
            project_id: Some(proj.id),
            ..Default::default()
        })
        .unwrap();
    let child = store
        .create_issue(NewIssue {
            title: "子任务甲".into(),
            project_id: Some(proj.id),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    let al = Arc::new(AgentLoop::new(
        Box::new(AgtGoodPlannerProvider),
        AgentConfig::default(),
    ));
    let err = execute_plan_chain(
        &store,
        None,
        al,
        child.clone(),
        Actor::admin("agt"),
        "reqdev-nested-plan",
        None,
        None,
        1,
        None,
        None,
    )
    .await
    .unwrap_err();
    assert!(
        err.contains("子任务不可再拆解"),
        "嵌套拆解应返回明确中文拒绝理由: {err}"
    );
    assert!(
        store.list_comments(child.id).unwrap().is_empty(),
        "嵌套拆解被拒不得留下拆解评论"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
