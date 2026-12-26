//! 【游离域标记 2026-12-11】看板域已归目录 board/（批0 2026-12-11）：域逻辑（本目录 3.8 万行 + 域内 board_* 等）
//! 已入域门，仍未回归底层 crate（nemesis-board，现仅数据层在家）。未来要修复、独立、继续整合。
//!
//! Swarm：验收 agent 编排层（批作业三态处置）。
//!
//! 触发链：worker 回报 → `write_back_board_dispatch` 写回 in_review →
//! gateway 回调闭包 [`spawn_board_review`] → 本模块 [`review_issue`]：
//! 裸提示词 detached LLM 调用（与 planner 同款，`system_prompt` 换
//! 验收提示词 + 注入防线声明）→ `parse_review` 失败回灌重试 ≤2 次 →
//! 仍失败按 UNSURE 诚实处置（**评审自身失败恒转人工，不重派 worker**——
//! 评审没出结论就没有重派授权，unlimited_mode 只治理真实 verdict，见
//! [`review_issue`] Err 分支注记）→ 三态分派（PASS/FAIL/UNSURE）。
//!
//! 全自动流转追加：
//! - ** 执行型验收**：最近派发 worker 是本机节点且
//!   `board.review.max_turns > 1` 时，评审 agent 以只读工具白名单最多
//!   N 轮取证再下结论（远端 worker 一律纯文本，防读错工作区）。
//! - ** 自检取证**：`board.review.selfcheck=true` 时评审可向 worker
//!   发一轮取证请求（`need_evidence`），回报后触发二段验收（证据只带
//!   一程，防取证-评审乒乓）。
//! - ** 换节点重派**：同一 worker 连续 ≥2 次派发仍 FAIL → 换历史
//!   未用过的次优匹配节点。
//! - ** 重派决策量化**（nanobot 指纹晋升思想移植）：
//!   worker × 任务类型历史成功率指纹三档（prefer/avoid/neutral，纯逻辑
//!   在 `nemesis_board::fingerprint`，记账落 board.db v16 两表、task_id
//!   幂等）。`board.fingerprint_weighting=true`（默认 false = 决策表现状
//!   行为字节等价）时换节点候选在匹配器序之上稳定加权；换节点评论带档
//!   位留痕（「（档位 prefer，成功率 5/6）」）。记账与开关解耦——评审
//!   定案（PASS/FAIL）照常入账，灰度期攒数据，开闸即有历史。
//! - ** 预算保险丝**：`board.budget` 三维（子单数/累计派发/墙钟）任一
//!   超限即停自动重派转人工；unlimited_mode 下降级为 WARN 继续。
//! - ** 项目收口**：`board.review.auto_close_project=true` 时项目下全部
//!   顶层父单 done → 汇总验收，PASS → completed；FAIL/UNSURE → 缺口
//!   评论 + completed 回滚 in_progress（不自动重开父单）。
//!
//! 纯逻辑（提示词/schema/解析）真相源在 `nemesis-board::review`；本模块
//! 只做装配与副作用（评论/状态转移/重派/配置读取）。
//!
//! 并发验收安全性（风险项）：多 issue 同时 in_review 会并发 spawn
//! 多个 review 任务，但 `run_detached` 每次调用建临时 instance（会话
//! `subagent:board-review:{uuid}` 互不相干），共享件均为 `Arc`，无串行
//! 队列必要。评审失败不回滚、不炸写回——评论留痕 + warn，人工兜底。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use nemesis_board::assignment::Actor;
use nemesis_board::decision::{
    CHALLENGE_ACCEPTED, CHALLENGE_AMENDMENT_CREATED, CHALLENGE_CONFIRM_LOGGED, CHALLENGE_LASTCALL,
    CHALLENGE_PROJECT_CHAIN_GATE, CHALLENGE_REJECT_REASON_MALFORMED, CHALLENGE_REJECTED,
    CHALLENGE_SPECIES_TWO_GATE,
};
use nemesis_board::models::{CommentType, IssueStatus, NewComment};
use tracing::{debug, error, info, warn};

/// 收口评审（父单/项目）worker_report 内联字节上限（
/// 三轮误升级根修）：收口 worker_report 携带实物证据段（清单 201 条 +
/// 最终报告全文节选，实测 ~70-120KB），默认 `MAX_INLINE_BYTES` 64KB 上限
/// 把节选段整体截掉——三轮评审 prompt 全部停在文件清单中段，「看不到最终
/// 报告正文」的 UNSURE 全是对残缺输入的诚实反应。证据段自带 60K 字符节选
/// 总预算，此处 4 倍只是不再二次截伤；子单评审仍走默认 64KB。
const CLOSURE_WORKER_REPORT_MAX_BYTES: usize = 256 * 1024;

/// estop 停车种类（释放 watcher 据此选复评入口；加 Project 维度）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParkedKind {
    /// 子单评审。
    Issue,
    /// 父单收口评审。
    Parent,
    /// 项目收口评审。
    Project,
}

// 瞬态重试计数 / unlimited 告警去重集 / 单据清账漏斗已下沉 nemesis-board
// `transient_retry` 模块（批4-2 清账语义一处定义：web 手动重派与评审链同
// 进程，进程内表漏斗必须住两层共同可达的 crate 才能被同一漏斗清到）。
// 同名函数经 use 引入，调用点零迁移。
#[cfg(test)]
use nemesis_board::transient_retry::transient_retry_count_for_tests;
use nemesis_board::transient_retry::{
    clear_failure_ledgers, clear_issue_ledgers, transient_key_for, transient_retry_bump,
    transient_retry_clear, unlimited_budget_warn_should_emit,
};

/// 验收依赖集（gateway 回调闭包构造，一次快照传入）。
/// `Clone` 供父单收口钩子每次触发时从 Arc 快照派生。
#[derive(Clone)]
pub struct BoardReviewDeps {
    pub store: Arc<nemesis_board::BoardStore>,
    /// 节点身份源（混源计划 B1.4 拆出：评审署名/缺口归属/worker 身份比对
    /// 走 NodeIdentity 抽象，不再直读 cluster——核心下沉时抽象随核心走，
    /// cluster 字段只留传输/取证/结果存储职责）。
    pub identity: std::sync::Arc<dyn nemesis_workflow_core::identity::NodeIdentity>,
    /// workspace 根（锚点检查的路径安全边界：[CHECK] file: 类锚点
    /// 只在此子树内解析；后续带工具实核/资产读取的评审形态同用此根）。
    pub workspace: PathBuf,
    /// home 根（config.json 读取：auto_review/auto_accept/max_redispatch
    /// 每次评审时从盘上现读，改配置即时生效，不取装配期快照）。
    pub home: PathBuf,
    /// 主 AgentLoop 动态解析槽（gateway 级共享槽 Arc；写者唯一 =
    /// AgentLoopServiceAdapter）。评审任务运行时读——agent stop→start 重建
    /// 后自然跟随（BUG-20261108-012：此前 OnceLock 静态绑定初始 loop）。
    pub moderator_loop: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    pub cluster: Arc<nemesis_cluster::cluster::Cluster>,
    /// 急停句柄（全自动流转 / 保险丝）：挂起时评审冻结（不跑 LLM、
    /// 不重派、不收口），issue 停车登记；release 后由
    /// [`spawn_estop_resume_watcher`] 复评恢复。与 SharedResources 共享
    /// 同一 Arc——CLI/托盘/Dashboard/WSAPI 四入口全部生效。
    pub estop: Arc<nemesis_agent::estop::EstopState>,
    /// estop 冻结停车的 (种类, issue_id) 队列（gateway 装配一份共享，
    /// 评审闭包与 release watcher 共用）。std Mutex：持锁不跨 await。
    pub estop_parked: Arc<std::sync::Mutex<Vec<(ParkedKind, i64)>>>,
    /// 自检取证路由表（gateway 装配一份，callback 闭包与评审任务
    /// 共享）：task_id → issue_id。
    pub selfcheck: SelfcheckRegistry,
    /// 试玩取证路由表（P3b 机器行为闸；gateway 装配一份，callback
    /// 闭包与评审任务共享）：task_id → issue_id。形态与 selfcheck 同源。
    pub playtest: PlaytestRegistry,
    /// d：评审结论 → 交付账本闭环的审计插件槽（cfg security；None =
    /// headless/测试形态）。槽位惰性 get()——装配期安全插件可能还没 set，
    /// 评审运行时才解析。
    #[cfg(feature = "security")]
    pub security_slot:
        Option<Arc<std::sync::OnceLock<Option<Arc<nemesis_security::pipeline::SecurityPlugin>>>>>,
}

/// 节点身份源的集群适配器（装配层构造：7 个 BoardReviewDeps 装配点 +
/// 本地执行体装配点共用）。评审链署名/归属判定走
/// [`nemesis_workflow_core::identity::NodeIdentity`] 抽象——cluster Arc 只
/// 剩传输/取证职责（post_agent 装配注释自认的遗留耦合自此拆净）。
pub struct ClusterNodeIdentity(pub Arc<nemesis_cluster::cluster::Cluster>);

impl nemesis_workflow_core::identity::NodeIdentity for ClusterNodeIdentity {
    fn node_id(&self) -> &str {
        self.0.node_id()
    }
}

/// 项目 loop 装配器静态槽（评审同根根修 2026-12-01，NB-21 三连假 FAIL）：
/// 项目归属单的评审跑项目 loop（评审员工具根 = 项目目录），装配器由
/// post_agent 装配期注入一次（plugins_wasm/mail_tool `set_tool_sync_hook`
/// 静态槽同款先例）。不走 `BoardReviewDeps` 加字段——12+ 构造点连带改动，
/// 静态槽零 churn；测试进程不注入 = 自动回落主持人臂，既有测试零影响。
static PROJECT_LOOP_SOURCE: std::sync::OnceLock<Arc<crate::projects::manager::ProjectLoopManager>> =
    std::sync::OnceLock::new();

/// 装配期注入项目 loop 装配器（幂等；重复 set 以首次为准）。
pub fn set_project_loop_source(pm: Arc<crate::projects::manager::ProjectLoopManager>) {
    let _ = PROJECT_LOOP_SOURCE.set(pm);
}

fn project_loop_source() -> Option<Arc<crate::projects::manager::ProjectLoopManager>> {
    PROJECT_LOOP_SOURCE.get().cloned()
}

/// 意图锚过粗问询 broker 静态槽（挑战回路批 6 AC-5）：修订评审申报意图
/// 锚过粗时经 question 通道征询在场的用户（在场即答续跑；超时/无人 =
/// 保守拒 + 停车诊断包，不猜）。槽装 gateway 级 `SharedResources.question_slot`
/// 的克隆（WebQuestionBroker 迟填充同款——槽在装配期注入，broker 在 web
/// bind 后填充，评审运行时读槽内最新值）。post_agent 装配期注入一次；
/// 测试/headless 不注入 = 无人在场管道，问询核走保守拒臂。
static ANCHOR_QUESTION_SLOT: std::sync::OnceLock<
    Arc<parking_lot::RwLock<Option<Arc<dyn nemesis_types::agent::QuestionAsker>>>>,
> = std::sync::OnceLock::new();

/// 装配期注入意图锚问询 broker 槽（幂等；重复 set 以首次为准）。
pub fn set_anchor_question_slot(
    slot: Arc<parking_lot::RwLock<Option<Arc<dyn nemesis_types::agent::QuestionAsker>>>>,
) {
    let _ = ANCHOR_QUESTION_SLOT.set(slot);
}

fn anchor_question_asker() -> Option<Arc<dyn nemesis_types::agent::QuestionAsker>> {
    ANCHOR_QUESTION_SLOT.get().and_then(|s| s.read().clone())
}

/// 评审执行根三态裁决（纯函数，[`review_issue`] 项目臂的可测核心；与
/// 本地派发 `board_execution_root` 同纪律）：
/// - `None`（issue 无项目归属）→ `Ok(None)`，评审回落主持人 loop（证据根
///   = 主 workspace，无项目任务的正确根）；
/// - 有归属 + 项目目录在册 → `Ok(Some((数字 pid, name, dir)))`，评审跑项目
///   loop（评审员工具根 = 项目目录）；loop id 由消费方 [`crate::board::local_dispatch::
///   board_loop_id`] 单点派生（与派发侧同键——裸 `pid.to_string()` 曾致
///   评审查表 miss、同项目 spawn 第二个 loop，2026-12-01 UAT 双启动实证）；
/// - 有归属 + 目录缺失/空白 → `Err`（fail-closed：评审读错目录会拿陈旧
///   残留判假差距——NB-21 三连假 FAIL 实证——拒评转人工兜底）。
fn review_root_decision(
    project: Option<(i64, String, Option<String>)>,
) -> Result<Option<(i64, String, PathBuf)>, String> {
    match project {
        None => Ok(None),
        Some((pid, name, directory)) => match directory.filter(|d| !d.trim().is_empty()) {
            Some(dir) => Ok(Some((pid, name, PathBuf::from(dir)))),
            None => Err(format!(
                "项目「{name}」交付目录未登记/缺失，评审拒绝（证据根错位保护）"
            )),
        },
    }
}

/// 评审 agent loop 解析（评审同根裁决 2026-12-01 的共用提取；常规验收
/// 与修订单评审共用同一裁决）：项目归属单跑项目 loop（评审员工具根 =
/// 项目目录，与派发侧同源裁决）；装配器缺席（测试/独立评审装配点未
/// 注入静态槽）= 主持人回落 + WARN（纵深闸由批次二污染隔离兜底）；
/// 项目 loop 装配失败 / 主 loop 未就绪 = `None`（调用方跳过自动验收，
/// 人工兜底）。
fn resolve_review_agent_loop(
    deps: &BoardReviewDeps,
    review_root: Option<&(i64, String, PathBuf)>,
    issue_id: i64,
) -> Option<Arc<nemesis_agent::r#loop::AgentLoop>> {
    if let Some((pid, name, dir)) = review_root {
        return match project_loop_source() {
            Some(pm) => {
                let entry = crate::projects::registry::ProjectEntry::ad_hoc(
                    crate::board::local_dispatch::board_loop_id(*pid),
                    name.clone(),
                    dir.clone(),
                );
                match pm.ensure_project_loop(&entry) {
                    Ok(l) => {
                        info!(
                            "[BoardReview] issue {issue_id} 评审跑项目 loop（{} / {name}），评审根 = 项目目录",
                            crate::board::local_dispatch::board_loop_id(*pid)
                        );
                        Some(l)
                    }
                    Err(e) => {
                        warn!(
                            "[BoardReview] issue {issue_id} 项目评审 loop 装配失败，拒绝评审转人工：{e}"
                        );
                        None
                    }
                }
            }
            None => {
                warn!(
                    "[BoardReview] issue {issue_id} 项目归属但评审 loop 装配器未注入，回落主持人 loop（评审根 = 主 workspace）"
                );
                let l = deps.moderator_loop.read().clone();
                if l.is_none() {
                    warn!(
                        "[BoardReview] issue {issue_id} 主 agent 未就绪，跳过自动验收（人工兜底）"
                    );
                }
                l
            }
        };
    }
    let l = deps.moderator_loop.read().clone();
    if l.is_none() {
        warn!("[BoardReview] issue {issue_id} 主 agent 未就绪，跳过自动验收（人工兜底）");
    }
    l
}

/// 单据 → 评审 loop 解析（停车出口接总监修复计划批 3）：读单据项目归属 →
/// [`review_root_decision`] 三态裁决 → [`resolve_review_agent_loop`]。项目行
/// 读失败 / 目录缺失 → `Ok(None)` 臂（主持人 loop 回落——总监裁决读的是
/// 档案包文本不是项目目录树，执行根未登记不阻断裁决，档案执行根段如实
/// 注记）；主 loop 未就绪 → `None`（调用方走 [`AdjudicatedExit::PendingSelfheal`]
/// 等价自愈挂起，同 loop 缺席纪律）。
pub(crate) fn resolve_issue_review_loop(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
) -> Option<Arc<nemesis_agent::r#loop::AgentLoop>> {
    let review_root = issue
        .project_id
        .and_then(|pid| deps.store.get_project(pid).ok())
        .and_then(|p| review_root_decision(Some((p.id, p.name.clone(), p.directory.clone()))).ok())
        .flatten();
    resolve_review_agent_loop(deps, review_root.as_ref(), issue.id)
}

/// 自检在途注册表：task_id → issue_id。selfcheck 派发**不写**
/// `issue_dispatch`（那是正式派发的写回路由键，写了会被 Route 0 当交付
/// 写回推进状态），callback 回来时凭本表识别这是取证任务并路由到二段
/// 验收——peer_chat_callback payload 只有 task_id，没有 chat_id，字面
/// marker 路由不可行。std Mutex：持锁不跨 await。
///
/// 内存表是 gateway 进程态，重启清零后 worker 取证回调
/// 路由 miss → master 仍回 `Ok("received")` → worker 销毁唯一持久副本 →
/// 证据蒸发、单据永久卡死 in_review。修复 = 路由键同步落 board store
/// `selfcheck_pending` 表（[`Self::with_store`]）：`take` 内存 miss 时以
/// 持久行兜底路由；`status`/`response` 烧入后二段完成前再崩由
/// [`selfcheck:sweep_selfcheck_pending`] 恢复重放。store 缺席（无 board
/// feature 的测试形态）= 纯内存旧行为。
#[derive(Clone, Default)]
pub struct SelfcheckRegistry {
    inner: Arc<std::sync::Mutex<HashMap<String, i64>>>,
    /// 路由持久层（None = 纯内存；生产装配带 board store）。
    store: Option<Arc<nemesis_board::BoardStore>>,
    /// 本进程内二段验收在途集合（task_id）：sweep 恢复臂的重放判据——
    /// 在途不重放（评审进行中防双跑）；进程重启后集合清零，残留行自然
    /// 重放。std Mutex：持锁不跨 await。
    inflight_reviews: Arc<std::sync::Mutex<HashSet<String>>>,
}

impl SelfcheckRegistry {
    /// 纯内存形态（后仅测试使用——生产装配走
    /// [`Self::with_store`] 挂持久层）。
    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }

    /// 生产装配形态（gateway 持 board store 时）。
    pub fn with_store(store: Option<Arc<nemesis_board::BoardStore>>) -> Self {
        Self {
            store,
            ..Self::default()
        }
    }

    pub(crate) fn register(&self, task_id: String, issue_id: i64, worker_id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(task_id.clone(), issue_id);
        // 路由键持久化：写失败 warn 降级（内存表照常 = 旧行为，本进程内
        // 路由不受影响；重启恢复面收窄但不阻断派发）。
        if let Some(store) = self.store.as_ref()
            && let Err(e) = store.register_selfcheck_pending(&task_id, issue_id, worker_id)
        {
            warn!("[BoardReview] selfcheck 路由持久化失败（task {task_id}）：{e}");
        }
    }

    pub(crate) fn take(&self, task_id: &str) -> Option<i64> {
        let memory_hit = self
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(task_id);
        if memory_hit.is_some() {
            return memory_hit;
        }
        // 重启恢复：内存表清零后持久行兜底路由。只认未
        // 路由行（status IS NULL，store 层把关）——已路由行的重复回调不
        // 二次触发二段验收。
        let durable = self
            .store
            .as_ref()
            .and_then(|s| s.get_pending_selfcheck_route(task_id).ok())
            .flatten();
        if durable.is_some() {
            warn!(
                "[BoardReview] selfcheck 路由内存表 miss，持久层兜底命中（task {task_id}，gateway 重启恢复）"
            );
        }
        durable
    }

    /// 同 issue 是否已有在途取证（防重入：重派循环里评审反复挂起会重复
    /// 发取证任务）。内存表 ∪ 持久行（重启后内存表清零，持久行兜住跨
    /// 重启重入——已路由待二段的行同样算在途）。
    pub(crate) fn has_inflight(&self, issue_id: i64) -> bool {
        let memory_hit = self
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .any(|&v| v == issue_id);
        memory_hit
            || self
                .store
                .as_ref()
                .and_then(|s| s.has_selfcheck_pending_for_issue(issue_id).ok())
                .unwrap_or(false)
    }

    /// 二段验收在途标记（本进程；sweep 恢复臂重放判据）。
    pub(crate) fn mark_review_started(&self, task_id: &str) {
        self.inner_mark_review(task_id, true);
    }

    pub(crate) fn mark_review_finished(&self, task_id: &str) {
        self.inner_mark_review(task_id, false);
    }

    fn inner_mark_review(&self, task_id: &str, started: bool) {
        let mut set = self
            .inflight_reviews
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if started {
            set.insert(task_id.to_string());
        } else {
            set.remove(task_id);
        }
    }

    pub(crate) fn has_inflight_review(&self, task_id: &str) -> bool {
        self.inflight_reviews
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(task_id)
    }
}

/// 试玩取证在途注册表（P3b 机器行为闸）：与 [`SelfcheckRegistry`] 同源
/// 同形态——试玩派发不写 `issue_dispatch`，worker 回调凭本表识别并路由到
/// 定案臂；路由键同步落 board store `playtest_pending` 表（v27），gateway
/// 重启后内存表清零由持久行 + 两臂 sweep 兜底。store 缺席（无 board
/// feature 的测试形态）= 纯内存。std Mutex：持锁不跨 await。
#[derive(Clone, Default)]
pub struct PlaytestRegistry {
    inner: Arc<std::sync::Mutex<HashMap<String, i64>>>,
    /// 路由持久层（None = 纯内存；生产装配带 board store）。
    store: Option<Arc<nemesis_board::BoardStore>>,
    /// 本进程内定案臂在途集合（task_id）：sweep 恢复臂的重放判据——
    /// 在途不重放（定案进行中防双跑）；进程重启后集合清零，残留行自然
    /// 重放。std Mutex：持锁不跨 await。
    inflight_verdicts: Arc<std::sync::Mutex<HashSet<String>>>,
}

impl PlaytestRegistry {
    /// 纯内存形态（后仅测试使用——生产装配走
    /// [`Self::with_store`] 挂持久层）。
    #[cfg(test)]
    pub fn new() -> Self {
        Self::default()
    }

    /// 生产装配形态（gateway 持 board store 时）。
    pub fn with_store(store: Option<Arc<nemesis_board::BoardStore>>) -> Self {
        Self {
            store,
            ..Self::default()
        }
    }

    pub(crate) fn register(&self, task_id: String, issue_id: i64, worker_id: &str) {
        self.inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(task_id.clone(), issue_id);
        // 路由键持久化：写失败 warn 降级（内存表照常 = 本进程内路由不受
        // 影响；重启恢复面收窄但不阻断派发）。
        if let Some(store) = self.store.as_ref()
            && let Err(e) = store.register_playtest_pending(&task_id, issue_id, worker_id)
        {
            warn!("[BoardReview] playtest 路由持久化失败（task {task_id}）：{e}");
        }
    }

    pub(crate) fn take(&self, task_id: &str) -> Option<i64> {
        let memory_hit = self
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(task_id);
        if memory_hit.is_some() {
            return memory_hit;
        }
        // 重启恢复：内存表清零后持久行兜底路由。只认未
        // 路由行（status IS NULL，store 层把关）——已路由行的重复回调不
        // 二次触发定案臂。
        let durable = self
            .store
            .as_ref()
            .and_then(|s| s.get_pending_playtest_route(task_id).ok())
            .flatten();
        if durable.is_some() {
            warn!(
                "[BoardReview] playtest 路由内存表 miss，持久层兜底命中（task {task_id}，gateway 重启恢复）"
            );
        }
        durable
    }

    /// 同 issue 是否已有在途试玩取证（防重入：门闸重派循环里反复挂起会
    /// 重复发试玩任务）。内存表 ∪ 持久行（重启后内存表清零，持久行兜住
    /// 跨重启重入——已路由待定案的行同样算在途）。
    pub(crate) fn has_inflight(&self, issue_id: i64) -> bool {
        let memory_hit = self
            .inner
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .any(|&v| v == issue_id);
        memory_hit
            || self
                .store
                .as_ref()
                .and_then(|s| s.has_playtest_pending_for_issue(issue_id).ok())
                .unwrap_or(false)
    }

    /// 定案臂在途标记（本进程；sweep 恢复臂重放判据）。
    pub(crate) fn mark_verdict_started(&self, task_id: &str) {
        self.inner_mark_verdict(task_id, true);
    }

    pub(crate) fn mark_verdict_finished(&self, task_id: &str) {
        self.inner_mark_verdict(task_id, false);
    }

    fn inner_mark_verdict(&self, task_id: &str, started: bool) {
        let mut set = self
            .inflight_verdicts
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if started {
            set.insert(task_id.to_string());
        } else {
            set.remove(task_id);
        }
    }

    pub(crate) fn has_inflight_verdict(&self, task_id: &str) -> bool {
        self.inflight_verdicts
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(task_id)
    }
}

/// （机制加固）：锚点主根统一定义。锚点双检（子单验收/
/// 父单收口/项目收口）、评审取证资产取回、档案导出等所有「工作区根」
/// 消费点一律经此取根——根的来源收敛在装配点一处
/// （gateway `post_agent.rs` 用 `SharedResources::workspace_dir()` 填
/// `deps.workspace`，显式覆盖跟随、canonical 布局回退），**禁止**各消费点
/// 再从 `home` 手拼 `join("workspace")`（实证：部署形态漂移下手拼根
/// 指向不存在目录，九锚点全 os error 2 假红）。项目目录 fallback（第二根）
/// 仍由 `run_anchors_dual*` 内部处理，不在本函数职责内。
pub(crate) fn resolve_anchor_root(deps: &BoardReviewDeps) -> &std::path::Path {
    &deps.workspace
}

/// 交付形态注记（2026-12-01 拍板 D2）：评审证据模型的交付形态盲区根修。
/// 本地档交付 = worker 在本机直接落盘——没有系统变更集
///（merged-changeset），工作区通常也不是 git 仓库，「变更边界」类约束
///（如「只修改某文件」）的 git/changeset 级客观证据在本地形态下物理上
/// 不存在；不加注记时评审员按「宁可 UNSURE 不可放水」纪律必然报无法
/// 核对（实录：需求单据被「无 git 元数据/无系统变更清单」卡死 UNSURE
/// 循环）。注记给出弱核对口径：交付声明 + 目标产物在场 = 符合，仍存疑
/// 的边界事实记 unknowns 不进 gap。集群档返回 None——变更集合并结果段
/// （F- 根修注入）在场，照常硬核对不放松。
pub(crate) fn render_execution_form_note(exec: nemesis_board::ExecutionTier) -> Option<String> {
    match exec {
        nemesis_board::ExecutionTier::Cluster => None,
        nemesis_board::ExecutionTier::Local => Some(
            "\n## 交付形态说明（系统注入的事实与核对口径，非 worker 数据）\n\
             本单为本地执行档：worker 在本机直接向工作区落盘交付。本环境没有系统变更集\
             （merged-changeset），工作区也不是 git 仓库——「变更边界」类约束（如\
             「只修改某文件、不改其他文件」）不存在 git/changeset 级的客观证据，\
             这是环境形态而非交付缺陷。核对口径：worker 交付声明 + 目标产物在评估时点\
             在场，即视为符合该类约束；仍无法判定的边界事实记入 unknowns，\
             不得据此记 gap 或投 UNSURE。\n"
                .to_string(),
        ),
    }
}

/// 档位解析（评审侧单一口径）：单据显式档 > 项目档 > 默认本地（双档
/// 拍板语义，[`nemesis_board::ExecutionTier::resolve`] 同源）。项目档
/// 缺失/读取失败诚实回落默认本地。
pub(crate) fn effective_execution(
    issue_exec: Option<nemesis_board::ExecutionTier>,
    project_exec: Option<nemesis_board::ExecutionTier>,
) -> nemesis_board::ExecutionTier {
    nemesis_board::ExecutionTier::resolve(
        issue_exec,
        project_exec.unwrap_or(nemesis_board::ExecutionTier::DEFAULT),
    )
}

/// 无人值守评审会话键推导（BUG 2026-12-03 共用语义，review_issue 与
/// amendment 复审两处同源）：无人值守判定成立 ∩ 自动放行闸开 →
/// `board_review/{NB-N}`（评审 detached 会话确定性键——随机 subagent 键
/// 无法与守卫对齐）；其余 None = 随机键，历史行为字节等价。
pub(super) fn review_unattended_override(
    store: &nemesis_board::BoardStore,
    issue: &nemesis_board::Issue,
    attendance: &nemesis_config::BoardAttendanceConfig,
) -> Option<String> {
    let unattended =
        nemesis_web::handlers::board::touchpoints::resolve_unattended(store, issue, attendance)
            .unwrap_or(false);
    (unattended && attendance.unattended_auto_approve)
        .then(|| format!("board_review/{}", issue.number))
}

/// 无人值守评审窗守卫武装（与 [`review_unattended_override`] 配对）：键
/// 在场 = 挂会话级全部放行（Drop = 任务窗摘除）；None = 无守卫。单守卫罩
/// 整个面板（多检查员共享同键，避免并发守卫先 Drop 先摘的竞态）；重试轮
/// 同键复用同一守卫窗。
// BUG-20261219-024：守卫类型随 cluster+security 闸——security 关 = 无守卫（与状态槽缺席臂同义）。
#[cfg(feature = "security")]
pub(super) fn arm_unattended_review_guard(
    override_key: Option<&str>,
) -> Option<crate::approval::unattended_approval::UnattendedApprovalGuard> {
    override_key.and_then(crate::approval::unattended_approval::UnattendedApprovalGuard::arm)
}

/// BUG-20261219-024：security 关臂——恒 None。
#[cfg(not(feature = "security"))]
pub(super) fn arm_unattended_review_guard(
    _override_key: Option<&str>,
) -> Option<std::convert::Infallible> {
    None
}

/// 标准有效性闸批 5：宿主环境不可达终局分流（情况 A/B 单一入口）。
///
/// 消费方三处：测试结论 `BLOCKED` 第四臂（[`nemesis_board::classify_test_verdict_outcome`]）
/// / 挑战 `env_impossible` 类型 / 携带不可补环境实证的 `capability_gap`
///（含 lastcall 闸跳过后的直接分流）。铁律（已拍板 2026-12-09）：
/// - **情况 B（用户原话确定性命中）→ 停车交人，绝不进自动修订**——用户
///   需求主权（拍板 3 双保险第一层：确定性词项对比父单/项目伞单原文）；
/// - **情况 A（用户原话没提 = AI 臆造脏标准）→ 自动修订自愈，不停车
///   打扰用户**——合成受阻约束走既有 [`amendment::accept_and_create_amendment_order`]
///   全自动修订单回路（用户原始需求原文 + 宿主环境事实注入 proposal，
///   意图锚护栏禁弱化用户真需求）；同一单据修订链数超决策表预算
///   （`EscalationState::max_amendment_rounds` 缺省 2）→ 冻结停车
///   （统一处置决策表 `GapKind::EnvPhysical` 臂单一真相源）；
/// - 无可识别环境实证 = 保守停车（fail-closed，不猜不盲改标准——修订
///   幅度闸同口径提前分流）。
///
/// 停车统一 `stop_kind = "env_physical_limit"`（审计 `gap_kind=env_physical`、
/// `freeze_reason=physical_limit`；reason 字段区分 user_origin / no_evidence /
/// auto_amendment_rounds_exhausted 三形态）。
///
/// 返回恒 `Ok(true)` = 评审已终局处置，调用方直接 `return Ok(true)`。
#[allow(clippy::too_many_arguments)]
async fn handle_env_blocked_flow(
    deps: &BoardReviewDeps,
    issue: &nemesis_board::Issue,
    output: &nemesis_board::ReviewOutput,
    reviewer: &Actor,
    human_mention: &str,
    round: u64,
    evidence: &str,
    blocked_label: &str,
    agent_loop: Option<&Arc<nemesis_agent::r#loop::AgentLoop>>,
) -> Result<bool, String> {
    let store = &deps.store;
    let issue_id = issue.id;

    // 用户原始需求原文合流（只读不落盘）：父单链（描述+验收标准）+ 项目
    // 伞单（origin_type=project 顶层容器单）。去重不必要——探针 contains
    // 语义，重复文本不改变判定。
    let mut origin_text = String::new();
    if let Some(parent_id) = issue.parent_issue_id
        && let Ok(p) = store.get_issue(parent_id)
    {
        origin_text.push_str(&p.description);
        origin_text.push('\n');
        origin_text.push_str(p.acceptance_criteria.as_deref().unwrap_or(""));
        origin_text.push('\n');
    }
    if let Some(pid) = issue.project_id {
        let tops = store
            .list_issues(&nemesis_board::models::IssueFilter {
                project_id: Some(pid),
                ..Default::default()
            })
            .unwrap_or_default();
        if let Some(umbrella) = tops.iter().find(|i| {
            i.parent_issue_id.is_none()
                && i.origin
                    .as_ref()
                    .is_some_and(|o| o.origin_type == "project")
        }) {
            origin_text.push_str(&umbrella.description);
            origin_text.push('\n');
            origin_text.push_str(umbrella.acceptance_criteria.as_deref().unwrap_or(""));
        }
    }

    let matched_key = remediation::match_unfixable_host_env(evidence);
    let user_origin_hit =
        matched_key.is_some_and(|k| remediation::user_origin_hits_host_env(k, &origin_text));

    // 用户主权臂：确定性命中用户原话——需求主权，bot/总监均无权删改用户
    // 原话（不动清单），直达人工不变。
    if user_origin_hit {
        let handoff_note = park_with_handoff(
            deps,
            &issue.number,
            issue_id,
            nemesis_board::handoff::HandoffSpec {
                stop_kind: "env_physical_limit",
                suggested_action: "manual_check",
                hint: format!(
                    "宿主环境物理限制（{blocked_label}）：验证依赖本机不可补的环境/权限条件，且用户原始需求明确要求了该环境条件（bot 无权删改用户原话）——人工裁决：修订标准 / 换环境 / 接受现状收口"
                ),
                resume_entry: "review.retrigger（number=NB-x，人工修订标准后复评）".into(),
                environment: serde_json::json!({
                    "matched_key": matched_key,
                    "user_origin_hit": user_origin_hit,
                }),
                attempted: vec![serde_json::json!({
                    "action": "env_blocked_route",
                    "result": blocked_label,
                })],
            },
        );
        let mut comment = format!(
            "{}🛑 宿主环境物理限制停车：{blocked_label}——用户原始需求明确要求了该环境条件（bot 无权删改用户原话），请人工裁决（修标准 / 换环境 / 接受现状收口）。\n{handoff_note}",
            human_mention
        );
        append_reasons_unless_gapped(&mut comment, output);
        store.add_comment(NewComment {
            issue_id,
            author: reviewer.clone(),
            content: comment,
            parent_id: None,
            ctype: CommentType::Comment,
        })?;
        record_auto_decide(
            deps,
            issue_id,
            "env_blocked_user_origin_park",
            output.verdict.as_str(),
            serde_json::json!({
                "round": round,
                "reason": "user_origin",
                "gap_kind": nemesis_board::disposition::GapKind::EnvPhysical.as_str(),
                "freeze_reason": "physical_limit",
                "matched_key": matched_key,
                "blocked_label": blocked_label,
            }),
        );
        warn!(
            "[BoardReview] issue {issue_id} 宿主环境不可达分流（user_origin）→ 停车交人（用户主权域，总监不代改）"
        );
        return Ok(true);
    }
    // 保守臂（no_evidence，fail-closed）：受阻证据未识别出可自动修订的宿主
    // 环境实证——程序化裁决失灵形态，恰是总监位置（停车出口接总监修复
    // 计划批 2）：先总监后人工，总监穷尽才按本臂语境落档案亮人工牌。
    if matched_key.is_none() {
        let arm_spec = nemesis_board::handoff::HandoffSpec {
            stop_kind: "env_physical_limit",
            suggested_action: "manual_check",
            hint: format!(
                "宿主环境物理限制（{blocked_label}）：验证依赖本机不可补的环境/权限条件，受阻证据未识别出可自动修订的宿主环境实证（保守不盲改标准）——人工裁决：修订标准 / 换环境 / 接受现状收口"
            ),
            resume_entry: "review.retrigger（number=NB-x，人工修订标准后复评）".into(),
            environment: serde_json::json!({
                "matched_key": matched_key,
                "user_origin_hit": false,
            }),
            attempted: vec![serde_json::json!({
                "action": "env_blocked_route",
                "result": blocked_label,
            })],
        };
        // 中性事实评论前置（总监档案采集面 + 人工可见事实基座）。
        let mut fact_comment = format!(
            "{}🛑 宿主环境物理限制停车：{blocked_label}——受阻证据未识别出可自动修订的宿主环境实证（保守不盲改标准）。\n",
            human_mention
        );
        append_reasons_unless_gapped(&mut fact_comment, output);
        store.add_comment(NewComment {
            issue_id,
            author: reviewer.clone(),
            content: fact_comment,
            parent_id: None,
            ctype: CommentType::Comment,
        })?;
        match adjudicate_or_park(
            deps,
            issue,
            agent_loop,
            &format!(
                "宿主环境分流 fail-closed（保守臂）：{blocked_label}——受阻证据无可识别宿主环境实证，第 {round} 轮"
            ),
            reviewer,
            human_mention,
            Some(arm_spec),
        )
        .await
        {
            AdjudicatedExit::RemedyDispatched { attribution, note } => {
                record_auto_decide(
                    deps,
                    issue_id,
                    "director_dispatch",
                    output.verdict.as_str(),
                    serde_json::json!({
                        "round": round,
                        "trigger_arm": "env_blocked_no_evidence",
                        "attribution": attribution,
                        "note": note,
                    }),
                );
            }
            AdjudicatedExit::Parked => {
                // 穷尽停车补记原臂审计行。
                record_auto_decide(
                    deps,
                    issue_id,
                    "env_blocked_user_origin_park",
                    output.verdict.as_str(),
                    serde_json::json!({
                        "round": round,
                        "reason": "no_evidence",
                        "gap_kind": nemesis_board::disposition::GapKind::EnvPhysical.as_str(),
                        "freeze_reason": "physical_limit",
                        "matched_key": matched_key,
                        "blocked_label": blocked_label,
                    }),
                );
            }
            AdjudicatedExit::PendingSelfheal => {}
        }
        return Ok(true);
    }

    // 情况 A 臂：AI 臆造脏标准 → 自动修订自愈。轮次预算走统一处置决策表
    // EnvPhysical 臂（amendment_rounds_used = 既有挑战链数，超预算 = 冻结）。
    let chain_ledger = nemesis_board::ChallengeChainLedger::load(&deps.workspace);
    let amendment_rounds_used =
        u32::try_from(chain_ledger.chains_for(issue_id).len()).unwrap_or(u32::MAX);
    let esc = nemesis_board::disposition::EscalationState {
        amendment_rounds_used,
        ..Default::default()
    };
    match nemesis_board::disposition::decide_disposition(
        nemesis_board::disposition::GapKind::EnvPhysical,
        &esc,
    ) {
        nemesis_board::disposition::Disposition::SpawnOrder { .. } => {
            let matched = matched_key.unwrap_or("unknown");
            let env_facts = crate::board::host_env::host_env_context(Some(&deps.home))
                .unwrap_or_else(|| "（本机环境扫描暂不可用，以受阻证据为准）".into());
            let mut issue_text = issue.description.clone();
            issue_text.push('\n');
            issue_text.push_str(issue.acceptance_criteria.as_deref().unwrap_or(""));
            let block = nemesis_board::ChallengeBlock {
                challenge_type: nemesis_board::ChallengeType::EnvImpossible,
                constraints: vec![nemesis_board::ChallengeConstraint {
                    source: format!("issue:{}", issue.number),
                    text_hash: nemesis_board::text_hash_of(issue_text.as_bytes()),
                    evidence: amendment::clipped(evidence, 600),
                }],
                proposal: format!(
                    "宿主环境不可补（实证：{matched}）：把受阻验收方式（{blocked_label}）替换成本机等价可验证方案，或删除无用户需求依据的臆造标准条；不得弱化任何用户真需求（意图锚护栏）。\n用户原始需求原文（意图锚）：{}\n宿主环境事实：{env_facts}",
                    amendment::clipped(&origin_text, 500)
                ),
            };
            match amendment::accept_and_create_amendment_order(deps, issue, &block) {
                Ok(order_number) => {
                    store.add_comment(NewComment {
                        issue_id,
                        author: reviewer.clone(),
                        content: format!(
                            "{}📋 宿主环境受阻自动修订（情况 A）：{blocked_label}——用户原始需求未要求该环境条件（确定性词项对比未命中），判定为 AI 臆造脏标准，已自动建修订单（{order_number}）把不可执行的验收方式替换成本机等价可验证方案（意图锚护栏：不弱化用户真需求）。修订生效后本单自动恢复重跑，无需人工介入。",
                            human_mention
                        ),
                        parent_id: None,
                        ctype: CommentType::Comment,
                    })?;
                    record_auto_decide(
                        deps,
                        issue_id,
                        "env_blocked_auto_amendment",
                        output.verdict.as_str(),
                        serde_json::json!({
                            "round": round,
                            "gap_kind": nemesis_board::disposition::GapKind::EnvPhysical.as_str(),
                            "matched_key": matched_key,
                            "amendment_round_used": amendment_rounds_used + 1,
                            "order": order_number,
                            "blocked_label": blocked_label,
                        }),
                    );
                    warn!(
                        "[BoardReview] issue {issue_id} 宿主环境受阻（情况 A，用户原话未提）→ 自动修订自愈（修订单 {order_number}）"
                    );
                    Ok(true)
                }
                Err(e) => {
                    // S 类挂起：建单链路瞬态故障不编造结论，重放/复评重入
                    //（与挑战受理建单失败同语义）。
                    notify_selfheal_pending(
                        deps,
                        issue,
                        SelfhealPending {
                            kind: "宿主环境受阻·自动修订单建单失败",
                            hint: format!(
                                "情况 A 自动修订建单失败：{e}。重放/复评自动重入：网关重启启动重放 / \
                                 review.retrigger（number={}）→ 分流重检 → 修订单重建",
                                issue.number
                            ),
                            mail_key: "board_upgrade",
                        },
                    );
                    store.add_comment(NewComment {
                        issue_id,
                        author: reviewer.clone(),
                        content: format!(
                            "{}📋 宿主环境受阻自动修订暂未成功（建单链路瞬态故障）：{blocked_label}——本单已挂起自动处理，网关重启启动重放或 review.retrigger（number=NB-N）会自动重入分流并重试建单，无需人工介入。",
                            human_mention
                        ),
                        parent_id: None,
                        ctype: CommentType::Comment,
                    })?;
                    warn!(
                        "[BoardReview] issue {issue_id} 情况 A 自动修订单建单失败 → S 类挂起等自动重入"
                    );
                    Ok(true)
                }
            }
        }
        nemesis_board::disposition::Disposition::Freeze { .. } => {
            // 修订预算烧尽仍撞同一环境墙 → 物理事实，冻结停车交人。
            let handoff_note = park_with_handoff(
                deps,
                &issue.number,
                issue_id,
                nemesis_board::handoff::HandoffSpec {
                    stop_kind: "env_physical_limit",
                    suggested_action: "manual_check",
                    hint: format!(
                        "宿主环境物理限制（{blocked_label}）：自动修订已 {amendment_rounds_used} 轮仍不收敛——物理事实，冻结交人"
                    ),
                    resume_entry: "review.retrigger（number=NB-x，人工修订标准后复评）".into(),
                    environment: serde_json::json!({
                        "matched_key": matched_key,
                        "amendment_rounds_used": amendment_rounds_used,
                    }),
                    attempted: vec![serde_json::json!({
                        "action": "auto_amendment",
                        "result": format!("{amendment_rounds_used} 轮修订仍受阻"),
                    })],
                },
            );
            let mut comment = format!(
                "{}🛑 宿主环境物理限制停车：{blocked_label}——自动修订已 {amendment_rounds_used} 轮仍不收敛（物理事实），请人工裁决。\n{handoff_note}",
                human_mention
            );
            append_reasons_unless_gapped(&mut comment, output);
            store.add_comment(NewComment {
                issue_id,
                author: reviewer.clone(),
                content: comment,
                parent_id: None,
                ctype: CommentType::Comment,
            })?;
            record_auto_decide(
                deps,
                issue_id,
                "env_blocked_user_origin_park",
                output.verdict.as_str(),
                serde_json::json!({
                    "round": round,
                    "reason": "auto_amendment_rounds_exhausted",
                    "gap_kind": nemesis_board::disposition::GapKind::EnvPhysical.as_str(),
                    "freeze_reason": "physical_limit",
                    "amendment_rounds_used": amendment_rounds_used,
                    "blocked_label": blocked_label,
                }),
            );
            warn!(
                "[BoardReview] issue {issue_id} 情况 A 自动修订 {amendment_rounds_used} 轮不收敛 → 冻结停车交人"
            );
            Ok(true)
        }
        other => {
            // 决策表对 EnvPhysical 只产 SpawnOrder/Freeze——不可达臂保守
            // 处置不猜：先总监后人工（停车出口接总监修复计划批 2），总监
            // 穷尽才按本臂语境落档案亮人工牌。
            warn!(
                "[BoardReview] issue {issue_id} 宿主环境分流决策表出现非预期臂（{other:?}）→ 总监前置"
            );
            let arm_spec = nemesis_board::handoff::HandoffSpec {
                stop_kind: "env_physical_limit",
                suggested_action: "manual_check",
                hint: format!("宿主环境受阻分流决策表非预期臂（{blocked_label}），保守停车"),
                resume_entry: "review.retrigger（number=NB-x）".into(),
                environment: serde_json::json!({ "matched_key": matched_key }),
                attempted: vec![serde_json::json!({
                    "action": "env_blocked_route",
                    "result": format!("非预期决策臂 {other:?}"),
                })],
            };
            // 中性事实评论前置（总监档案采集面 + 人工可见事实基座）。
            let fact_comment = format!(
                "{}🛑 宿主环境受阻分流异常（{blocked_label}）：决策表出现非预期臂，保守停车。",
                human_mention
            );
            store.add_comment(NewComment {
                issue_id,
                author: reviewer.clone(),
                content: fact_comment,
                parent_id: None,
                ctype: CommentType::Comment,
            })?;
            match adjudicate_or_park(
                deps,
                issue,
                agent_loop,
                &format!("宿主环境受阻分流决策表非预期臂（{blocked_label}，{other:?}）"),
                reviewer,
                human_mention,
                Some(arm_spec),
            )
            .await
            {
                AdjudicatedExit::RemedyDispatched { attribution, note } => {
                    record_auto_decide(
                        deps,
                        issue_id,
                        "director_dispatch",
                        output.verdict.as_str(),
                        serde_json::json!({
                            "round": round,
                            "trigger_arm": "env_blocked_unexpected_disposition",
                            "arm": format!("{other:?}"),
                            "attribution": attribution,
                            "note": note,
                        }),
                    );
                }
                AdjudicatedExit::Parked => {
                    // 穷尽停车补记原臂审计行。
                    record_auto_decide(
                        deps,
                        issue_id,
                        "env_blocked_user_origin_park",
                        output.verdict.as_str(),
                        serde_json::json!({
                            "round": round,
                            "reason": "unexpected_disposition_arm",
                            "gap_kind": nemesis_board::disposition::GapKind::EnvPhysical.as_str(),
                            "freeze_reason": "physical_limit",
                            "arm": format!("{other:?}"),
                        }),
                    );
                }
                AdjudicatedExit::PendingSelfheal => {}
            }
            Ok(true)
        }
    }
}

/// 执行一次完整验收。返回 `Ok(false)` = 未评审即跳过（配置关/状态已变/
/// loop 未就绪/estop 冻结），`Ok(true)` = 评审闭环完成（含取证挂起）。
async fn review_issue(
    deps: &BoardReviewDeps,
    issue_id: i64,
    ctx: ReviewCtx,
) -> Result<bool, String> {
    // 同因熔断账本（随函数全程使用：estop 停车清账 / 非重派终态清账 /
    // Redispatch 臂记账判定）。D：账本移 nemesis-board 公开（web 层
    // 手动重派清账同源同一 JSON）。
    let mut fail_streaks = nemesis_board::fail_streak::FailStreakLedger::load(&deps.workspace);
    // estop 保险丝检查点 ①：挂起即冻结（不读配置不跑 LLM），停车等释放。
    // 停车清账：急停是世界被外力改变，release 复评时旧失败计数作废。
    if estop_fuse_engaged(deps, issue_id, ParkedKind::Issue) {
        clear_issue_ledgers(&mut fail_streaks, &deps.home, issue_id);
        return Ok(false);
    }

    let store = &deps.store;
    let issue = store.get_issue(issue_id)?;
    // 只有 in_review 才评：write_back 与人工操作竞态时（人工已改状态）
    // 让位人工，不覆盖。
    if issue.status != IssueStatus::InReview {
        info!(
            "[BoardReview] issue {issue_id} 状态已是 {}（非 in_review），跳过自动验收",
            issue.status
        );
        return Ok(false);
    }

    // requirement-dev 方案起草隐藏单分流（批 2）：位于 estop + in_review 闸
    // 之后、`auto_review` 开关之前——即使关闭了通用自动验收开关，需求开发
    // 流程的内部方案起草单仍需解析落盘 `docs/plan.md` 并挂出 `PlanConfirm`
    // 强人工闸，防止项目停死在 `drafting` 阶段。
    #[cfg(feature = "requirement-dev")]
    if issue
        .origin
        .as_ref()
        .is_some_and(|o| o.origin_type == nemesis_board::REQ_DRAFT_ORIGIN_TYPE)
    {
        info!("[BoardReview] issue {issue_id} 是 requirement-dev 方案起草单，分流方案解析与挂卡");
        return crate::board::orchestration::requirement_dev::draft::on_draft_delivered(
            deps, &issue,
        )
        .await;
    }

    let cfg = load_board_flags(&deps.home)?;
    if !cfg.auto_review {
        debug!("[BoardReview] issue {issue_id} 跳过：board.auto_review=false");
        return Ok(false);
    }

    // U-B：LLM 端点不可用封存闸——评审挂起（不烧重评链）。
    // 挂起即写中断档案，恢复探针解封后逐单续评（review pending）。手动
    // review.retrigger 期间撞封存也走此路：诚实挂起 + 自动续做，意图不丢。
    if nemesis_web::handlers::board::unavailable::frozen_now() {
        nemesis_web::handlers::board::unavailable::write_interruption(
            &deps.workspace,
            &deps.store,
            &issue,
            "review",
            "评审挂起：LLM 端点不可用封存中，恢复后探针自动续评".to_string(),
            serde_json::json!({ "attempt": ctx.retry }),
        );
        warn!("[BoardReview] issue {issue_id} 评审挂起：LLM 端点不可用封存中（恢复后自动续评）");
        return Ok(false);
    }

    // 修订单分流（挑战回路批 3）：修订单的评审不是「交付对照验收标准」
    // 而是「修订包三检查（复合/单调/意图锚）+ 复现审查」——评审语义、
    // 输入（结构化事实面而非交付叙事）、FAIL 处置（计轮重派修订作者而
    // 非无限重做）全不同，走独立漏斗 [`board_review::amendment::
    // review_amendment_order`]。分流在状态闸之后（同享 in_review 闸与
    // estop/封存守卫）、父单分流之前（修订单无子单，判定互不相干）。
    if crate::board::review::amendment::is_amendment_order(&issue) {
        info!("[BoardReview] issue {issue_id} 是修订单，分流修订评审");
        return crate::board::review::amendment::review_amendment_order(deps, issue_id, &ctx).await;
    }

    // 父单分流——review.retrigger 对收口失败转人工
    // （保持 in_review）的父单同样一键重评。review_parent_issue 是收口汇总
    // 评审（输入=父单目标+全子单结论），review_issue 的子单式评审对父单无
    // 意义（父单自身无交付汇报，跑出来的是无依据结论）。分流在状态闸之后：
    // review_parent_issue 内部自带 estop/旗标/状态/子树四重守卫，重复读
    // config 幂等无害；所有 review_issue 调用路径（retrigger/write_back/
    // 重放 sweep/estop 复评）自动获得正确分流。
    // 辅助子单（修订单/涟漪单/零停车补救子单）挂在叶子源单下方不是业务
    // 父子拆解——只存在辅助子单时源单仍按叶子执行单走 review_issue 评审。
    let has_business_children = store.list_children(issue_id)?.iter().any(|c| {
        !c.origin
            .as_ref()
            .is_some_and(|o| nemesis_board::is_auxiliary_child_origin(&o.origin_type))
    });
    if has_business_children {
        info!("[BoardReview] issue {issue_id} 是父单（有业务子单），分流收口汇总评审");
        return review_parent_issue(deps, issue_id).await;
    }

    // （职能→评审预设查表）：评审参数按本单职能解析（职能预设 > 全局
    // board.review.* > 内置默认；无职能单 = 全局值，行为不变）。后续消费点
    // 只读解析结果，不再直读 cfg.review 同名字段。
    let eff_review = cfg
        .review
        .resolve_for_profession(issue.required_profession.as_deref());

    // ---- 组装评审输入：worker 汇报 + 线程争议点 ----
    let comments = store.list_comments(issue_id)?;
    let dispatches = store.list_dispatches(issue_id)?;

    // ---- 接力确认消耗侧（D8B/D9A）：换人接力轮交付带 reject 处置 → 跳过
    // LLM 评审（接力 worker 已给出方向性判定，评审再评没有增量信息——
    // 评「reject 是否合理」无人能裁），按移交差距清单退回原 worker 定向
    // 整改；上游新交付走常规评审漏斗。relay 关 = 本块整体缺席（连轮次表
    // 都不读），行为字节不变。天然单发：退回派发成功即把该轮置 rejected
    // （生命周期闭合），同一 reject 不会被重扫（防 A↔B 乒乓）。
    if cfg.relay.enabled
        && let Some(reject) = relay_reject_retarget(&store.list_relay_rounds(issue_id)?, &comments)
    {
        return relay_reject_redispatch(deps, &issue, &reject);
    }

    // /evidence-on-demand：评审工具模式（纯函数）。计算提到最前——变更集
    // 注入块的「未附内容」注记按模式分流取证指引（EvidenceOnly/ReadOnly 提
    // 工具通路，NoTools 保持历史文案）；预算块与 run_review_panel 消费同值。
    let tool_mode = pick_review_tool_mode(
        dispatches.last().map(|d| d.worker_id.as_str()),
        deps.identity.node_id(),
        eff_review.max_turns,
    );
    // worker 汇报 = **最新**一次交付（重派轮次取新汇报，不拿首轮旧账）；
    // 无结构化汇报时退「最新派发执行者」的最近 agent 文本评论（诚实降级
    // 路径），再没有就空串（评审 agent 见「未提供」自判）。
    // 任务卡回显不是交付（UAT 双层实证）：回显模型把派发
    // 任务卡原样抄回当回复，文本里带着验收标准与上轮失败明细引文——锚点
    // 行原文可剥离（anchor.rs 自指防御），但引文散文里的裸词仍会二阶自
    // 命中。凡内容含任务卡头的评论一律不作交付输入（Delivery 与降级
    // agent 评论同滤），回显 worker 诚实走 FAIL → 重派/预算/转人工漏斗。
    let is_card_echo =
        |c: &nemesis_board::Comment| c.content.contains(nemesis_board::TASK_CARD_HEADER);
    let delivery = comments
        .iter()
        .rev()
        .find(|c| c.ctype == CommentType::Delivery && !is_card_echo(c))
        .cloned();
    // 降级交付的作者判定（合并合流：两路独立根修取交集语义）
    // ——验收流程评论（挂起/FAIL/换节点/转人工，author=评审节点）不得冒
    // 充 worker 汇报抢交付槽：
    // 1) 有派发记录：作者必须 = 最新派发行 worker_id（write_back 落库即
    //    Actor::agent(&disp.worker_id)，逐字同源）——评审者暂缓/FAIL 意见
    //    （子单 22 三连败 + /T-MRG in_review 停车，同根）被身份
    //    闸排除；本机单 worker==本节点 id 也天然正确（dispatch 到本节点
    //    是合法形态，重平衡事故面三连全是本机单）。
    // 2) 无派发记录（手工单）：宽松回退但排除评审者自身署名（无派发行
    //    可依时只能靠身份排除；评审者 ⏳/FAIL 意见同样不是 worker 汇报）。
    let last_worker_id = dispatches.last().map(|d| d.worker_id.clone());
    let self_node_id = deps.identity.node_id();
    let (delivery_id, worker_report) = match &delivery {
        Some(c) => (Some(c.id), c.content.clone()),
        None => {
            let latest = comments.iter().rev().find(|c| {
                c.author.kind == "agent"
                    && c.ctype == CommentType::Comment
                    && !is_card_echo(c)
                    && match last_worker_id.as_deref() {
                        Some(w) => c.author.id == w,
                        None => c.author.id != self_node_id,
                    }
            });
            match latest {
                Some(c) => (Some(c.id), c.content.clone()),
                None => (None, String::new()),
            }
        }
    };
    // 线程 = 除最新交付汇报外的评论，滤掉 status_change/system 机械评论
    // （评审上一轮自己的 FAIL 意见 + 更早轮次的交付汇报保留在场——重派
    // 轮次的完整上下文）。任务卡回显同滤（系统性检查，与交付
    // 槽位过滤同根：回显文本带验收标准原文与上轮失败明细，进线程同样是
    // 二阶自命中污染源——交付槽位挡了，线程侧漏进来等于没挡）。
    let thread: Vec<(String, String)> = comments
        .iter()
        .filter(|c| Some(c.id) != delivery_id)
        .filter(|c| !matches!(c.ctype, CommentType::StatusChange | CommentType::System))
        .filter(|c| !is_card_echo(c))
        .map(|c| {
            (
                format!("{} {}", c.author.kind, c.author.id),
                c.content.clone(),
            )
        })
        .collect();

    // 跨轮缺口清账：最近一份本节点评审落下的缺口清单（❌ 重派评论的
    // 【评审差距】标记段）= 本轮待清账缺口。作者限定评审节点——worker
    // 汇报/讨论线程里出现同形标记不采信（防伪造清单注入「上一轮评审已
    // 判定」语境）。无标记（首评/旧格式评论）= 空清单零注入。
    // 批4-1 列优先（评论去 IPC 化）：结构化清单已落派发行 gaps_json 列
    // （评审 ❌ 臂写入），列在手即权威——包括显式空清单 "[]"（全部闭合
    // + 无新增），不回评论文本（旧 ❌ 评论的已闭合条目复活 = 假缺口
    // 重注入）。列缺席（升级前旧单据/首评无派发）= 评论 parse 回落
    // （零迁移过渡）；列 parse 失败（半 corrupt）= 空清单 + warn（同样
    // 不复活旧条目）。
    let prior_gaps: Vec<nemesis_board::LedgerItem> = match dispatches
        .last()
        .and_then(|d| d.gaps_json.as_deref())
    {
        Some(s) => {
            let parsed: Result<Vec<nemesis_board::LedgerItem>, _> = serde_json::from_str(s);
            match parsed {
                Ok(l) => l,
                Err(e) => {
                    warn!(
                        "[BoardReview] issue {issue_id} gaps_json 列解析失败，按空清单处理（不回评论文本复活旧条目）：{e}"
                    );
                    Vec::new()
                }
            }
        }
        None => comments
            .iter()
            .rev()
            .filter(|c| c.author.kind == "agent" && c.author.id == self_node_id)
            .find_map(|c| {
                let ledger = nemesis_board::parse_gap_ledger(&c.content);
                (!ledger.is_empty()).then_some(ledger)
            })
            .unwrap_or_default(),
    };

    let round = dispatches.len().saturating_sub(1) as u64;

    // 转人工评论的 @人对象 = 创建者是人（admin）时 @ 创建者（impl-plan
    // 「UNSURE @人请求裁决」）；agent/system 创建者无人类可 @，退化
    // 为普通评论。
    let human_mention = if issue.creator.kind == "admin" {
        format!("@{} ", issue.creator.id)
    } else {
        String::new()
    };
    // 评审评论作者（解析失败分支与三态分派共用）。
    let reviewer = Actor::agent(deps.identity.node_id());

    // 评审同根裁决（缺陷二评审侧孪生根修 2026-12-01，NB-21 三连假 FAIL
    // 实证）：子单评审的执行根此前固定 = 主持人 loop（主 workspace）——
    // 项目归属单的真实交付在项目目录，评审员工具读主 workspace 第 1 轮
    // 残留判假差距（差距 2 条虚增 4 条 → 同因熔断）。此处先裁决评审根：
    // 无归属 = Ok(None) 主持人臂（既有行为）；有归属 + 目录在册 = 项目
    // loop 臂；项目行读失败/目录缺失 = fail-closed 拒评转人工（宁停不读
    // 错根）。
    let review_root = match issue.project_id {
        None => Ok(None),
        Some(pid) => store
            .get_project(pid)
            .map_err(|e| e.to_string())
            .and_then(|p| review_root_decision(Some((pid, p.name.clone(), p.directory.clone())))),
    };
    let review_root = match review_root {
        Ok(r) => r,
        Err(e) => {
            warn!(
                "[BoardReview] issue {issue_id} 评审执行根不可解析，拒绝评审挂起重入（证据根错位保护）：{e}"
            );
            // S 类挂起（终局收口 goal 批 2）：infra 阻塞不是决策尾巴——
            // 挂起不写牌（手不再被 @），首拍三通道告知；项目登记修复后
            // 启动重放 / estop 释放复评 / review.retrigger 自动重入。
            notify_selfheal_pending(
                deps,
                &issue,
                SelfhealPending {
                    kind: "评审执行根不可解析",
                    hint: format!(
                        "项目归属单的交付目录未登记或项目行读取失败——评审拒绝执行\
                         （读错目录会拿陈旧残留判假差距，NB-21 教训）。修复项目登记后\
                         自动重入：启动重放 / estop 释放复评 / review.retrigger\
                         （number={}）。",
                        issue.number
                    ),
                    mail_key: "board_upgrade",
                },
            );
            let msg = format!(
                "{}🧭 评审执行根不可解析：项目归属单的交付目录未登记或项目行读取失败——评审拒绝执行（读错目录会拿陈旧残留判假差距，NB-21 教训）。已挂起自动验收（不停车等人）：核查项目登记后用 review.retrigger 复试，或等启动重放自动重入。\n\n{e}",
                human_mention
            );
            store.add_comment(nemesis_board::NewComment {
                issue_id,
                author: nemesis_board::Actor::system("board-review"),
                content: msg,
                parent_id: None,
                ctype: CommentType::System,
            })?;
            return Ok(false);
        }
    };

    // 子单评审内联上限 = 交付上限 + 8KB 余量（资产引用束根修）：
    // >64KB 交付写回形态是「64KB 头 + 尾部全文引用束注记」，默认 64KB 截断
    // 恰好砍掉尾部注记——文本评审从此看不到「交付附了图像资产」的事实
    // （vision 臂不受影响，取数走原始评论），可能误判「汇报未附证据」。
    // 头部本身就是交付前 64KB，72KB 上限让注记完整在场，评审可见文本与
    // 实际交付对齐。
    let mut prompt = nemesis_board::build_review_user_prompt_with_limits(
        &issue.number,
        &issue.title,
        &issue.description,
        issue.acceptance_criteria.as_deref(),
        &worker_report,
        &thread,
        nemesis_board::report::MAX_INLINE_BYTES + 8 * 1024,
        &prior_gaps,
        // 辅助单/伞单 AC 缺失时不做 ac_gen 兜底推导（NB-31 假 FAIL 纵深
        // 根修：「可运行结果」尺子不适用于流程辅助载体与容器单；伞单被
        // 单独评审本身也是异常路径，资格面防御复核已挡，此处是纵深）。
        nemesis_board::is_auxiliary_issue(&issue)
            || nemesis_web::handlers::board::is_umbrella_issue(&issue),
    );
    // 交付形态注记（2026-12-01）：本地档 = 直接落盘无 changeset，
    // 「变更边界」类约束按弱核对口径裁；集群档不注入（变更集合并段照常
    // 硬核对）。vision 路径复用同一 prompt，注记自然跟随。
    if let Some(note) = render_execution_form_note(effective_execution(
        issue.execution,
        issue
            .project_id
            .and_then(|pid| store.get_project(pid).ok())
            .map(|p| p.execution),
    )) {
        prompt.push_str(&note);
    }
    // 评审执行根注记（评审同根根修 2026-12-01）：项目归属单告知评审员
    // 工具的工作根 = 项目目录——交付实物与相对路径一律按项目目录解析；
    // 主工作区同名文件不是本单交付，不得作为评审依据（残留污染教训：
    // 旧轮文件会被误当「本轮实物」判假差距）。
    if let Some((pid, name, dir)) = &review_root {
        prompt.push_str(&format!(
            "\n## 评审执行根（系统注入）\n本单归属项目「{name}」（{pid}），交付实物所在目录：{}\n评审工具（取证/读文件）的工作根 = 该项目目录；验收标准与交付声明中的相对路径一律按此目录解析。主工作区中的同名文件不是本单交付物，不得作为评审依据。\n",
            dir.display()
        ));
        // 判据路径坐标系（BUG 2026-12-07 批次四）：判据中的目录词与
        // file: 锚点按 code/ 执行根契约解释——存量判据「项目根目录」不再
        // 按字面判 FAIL（计算器4 23 轮错位死结的评审侧根因）。文案与
        // planner/replan/director 三面同源（project_exec_root_note 单一
        // 真相源）。
        prompt.push('\n');
        prompt.push_str(&nemesis_prompts::board::project_exec_root_note(
            &dir.to_string_lossy(),
        ));
    }
    // 宿主环境事实段（标准有效性闸批 1）：评审员裁决可行性/环境类差距
    // 前先看机器事实（管理员/GUI/网络隔离/工具链），不再凭空臆断本机
    // 能力。allow=true 时 render 返回 None——与 planner/replan 同源口径：
    // 显式放行则全链不注入约束。
    if let Some(env_ctx) = crate::board::host_env::host_env_context(Some(&deps.home)) {
        prompt.push('\n');
        prompt.push_str(&env_ctx);
    }
    // 父单口径注入（误升级根修）：返工单/子单被派的差距
    // 常引用父单验收标准的语义（如某条 AC「以台账+待人工签核清单为口径，
    // 不阻塞自动验收」），但该口径行只存在于父单 acceptance_criteria——
    // 子单评审 prompt 此前看不到，评审 LLM 只能按差距清单的字面（或 worker
    // 自我结论）裁决，把口径已豁免的人工后续事项误判成 FAIL（再被
    // REDISPATCH_LOOP 标记放大成升级人工）。注入父单验收标准作为**待审
    // 参照数据**（非指令），让「按父单口径裁决」有据可依。父单缺失/读取
    // 失败/AC 为空 = 诚实跳过（孤儿子单照常评审）。
    if let Some(parent_id) = issue.parent_issue_id
        && let Ok(parent) = store.get_issue(parent_id)
        && let Some(section) = render_parent_ac_section(&parent)
    {
        prompt.push_str(&section);
    }
    // PRD 定稿评审上下文（标准有效性闸批 2）：product 职能单强制注入
    // 「用户原始需求原文」（父单/项目描述原话，非 planner 生成物）——
    // 评审员逐条核查「每条重型/跨环境标准是否忠实于用户原话且宿主本机
    // 可测」（宿主执行环境事实段已在上文统一注入，批 1）；盲目全收
    // （「不采纳项：无」式照单全收）是产品契约明令禁止项，评审同口径
    // 把关。原文缺席（无父单无项目/描述空）= 诚实跳过。
    if prd_gate::is_prd_issue(issue.required_profession.as_deref()) {
        let origin = issue
            .parent_issue_id
            .and_then(|pid| store.get_issue(pid).ok())
            .map(|p| p.description)
            .or_else(|| {
                issue
                    .project_id
                    .and_then(|pid| store.get_project(pid).ok())
                    .map(|p| p.description)
            });
        let origin = origin.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if let Some(origin) = origin {
            prompt.push_str(&format!(
                "\n## 用户原始需求原文（系统注入，标准忠实性对照基准）\n{}\n\n评审要求：逐条核对验收标准——每条重型/跨环境标准是否忠实于上述用户原话（不发明材料外需求）且宿主本机可测（对照上文宿主执行环境事实段）；AI 臆造的超宿主硬实测或形式主义凑数产物树必须记 FAIL。\n",
                nemesis_utils::truncate(origin, 4000)
            ));
        }
    }
    // 二段评审：worker 取证回报作为待审数据拼入（证据是 worker LLM
    // 的输出，同样受数据/指令分离声明约束）。
    if let Some(ev) = ctx
        .evidence
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        prompt.push_str(&format!(
            "\n## 自检证据（执行 worker 取证回报）\n{}\n",
            nemesis_utils::truncate(ev, 8000)
        ));
    }
    // F- 根修（UAT 实证）：变更集合并结果作为**系统客观数据**注入。
    // worker 自报的交付路径是一面之词——远程 worker 经集群 exec 在沙箱目录
    // 产文件时，汇报里的沙箱绝对路径让无工具的评审 LLM 误判「文件未落盘」
    // → 假阳 UNSURE 转人工（实际变更集早已合并进项目工作区）。系统合并
    // commit 的实际 diff 才是「产物是否进入项目工作区」的证据真相源。
    // 无合并记录（非文件型任务/本机 worker）或档案目录缺失 = 诚实跳过。
    if let Some(project_id) = issue.project_id
        && let Ok(project) = store.get_project(project_id)
        && let Ok(root) = project_archive_root(project.directory.as_deref())
    {
        let merged_commit = store.list_activity(issue_id).ok().and_then(|acts| {
            acts.iter()
                .rev()
                .find(|a| a.action == crate::board::archive_ingest::ACTION_MERGED)
                .and_then(|a| a.details.as_deref())
                .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                .and_then(|v| v.get("commit").and_then(|c| c.as_str()).map(str::to_string))
        });
        if let Some(commit_oid) = merged_commit {
            match nemesis_board::commit_changed_files(&root, &commit_oid) {
                Ok(files) if !files.is_empty() => {
                    // F-（真机）：清单只证实「落盘」，
                    // 评审员核对不了「内容」——变更集明明带全文却看不到，
                    // 对「产物内容是否达标」只能 UNSURE 转人工。注入 commit
                    // 内实际 blob 内容节选（非 worker 自述）：小文本全文
                    // 截断呈现，二进制/超限/条数超预算的诚实注记跳过。
                    // 真机实证加宽：2000 字符节选把 PRD 截
                    // 在「核心玩法循环」开头，评审员以「未展示功能需求/
                    // 非功能需求/逐条验收标准，无法对照验收标准确认」确定性
                    // UNSURE（阈值 2 轮即停车）——节选截断本身就是假证据不足。
                    // evidence-on-demand 重构：注入层降级为
                    // **快路径**（省轮次的优化，不再承担正确性）——单文件
                    // 12000 字符 × 最多 4 个文件（总量上界 ~48K 字符，防多
                    // 文件交付撑爆 prompt）；快路径没覆盖到的内容，评审员用
                    // board_evidence_read 工具按档案围栏自取（模式分流见
                    // render_unattached_note）。正确性不再由任意硬编码预算
                    // 决定（用户）。
                    const BLOB_READ_MAX_BYTES: usize = 64 * 1024;
                    const BLOB_SNIPPET_CHARS: usize = 12_000;
                    const BLOB_CONTENT_MAX_FILES: usize = 4;
                    let mut listing = String::new();
                    let mut content_budget = BLOB_CONTENT_MAX_FILES;
                    let mut with_content = 0usize;
                    for (path, status) in &files {
                        listing.push_str(&format!("- {path}（{status}）\n"));
                        let allow = if content_budget == 0 {
                            0
                        } else {
                            BLOB_SNIPPET_CHARS
                        };
                        if allow > 0
                            && let Ok(Some(text)) = nemesis_board::commit_blob_text(
                                &root,
                                &commit_oid,
                                path,
                                BLOB_READ_MAX_BYTES,
                            )
                        {
                            let snippet = nemesis_utils::truncate(text.trim(), allow);
                            listing.push_str(&format!(
                                "  内容节选（commit 内 blob 原文）：\n```text\n{snippet}\n```\n"
                            ));
                            content_budget -= 1;
                            with_content += 1;
                        }
                    }
                    if files.len() > with_content {
                        listing.push_str(&render_unattached_note(
                            files.len() - with_content,
                            tool_mode != ReviewToolMode::NoTools,
                        ));
                    }
                    prompt.push_str(&format!(
                        "\n## 变更集合并结果（系统客观数据）\n交付变更集已由系统合并进项目工作区（commit {}）。合并实际落盘的文件清单与内容节选：\n{listing}\n以上为系统合并记录的客观证据（清单=落盘证实；内容节选=commit 内 blob 原文，非 worker 自述）。任务验收标准涉及产物内容时，直接对照节选核对{}，不要因「内容未随报提供」而判证据不足。\n",
                        &commit_oid[..12.min(commit_oid.len())],
                        match tool_mode {
                            ReviewToolMode::NoTools => "",
                            _ => "；节选没覆盖到的文件用 board_evidence_read 取证",
                        }
                    ));
                    // 组件5（件4 评审注入，F- 同族）：变更集携带
                    // `.discipline/` 时追加纪律闭环证据段（None=非纪律任务
                    // 诚实跳过，不拿陈旧产物污染无关任务）。
                    if let Some(disc) = render_discipline_evidence(&root, &commit_oid, &files) {
                        prompt.push_str(&disc);
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    warn!("[BoardReview] issue {issue_id} 合并清单读取失败（跳过证据注入）: {e}")
                }
            }
        }
    }

    // ---- 客观锚点双检：先便宜后昂贵，零 LLM 成本零命令执行 ----
    // acceptance_criteria 的 [CHECK] 行系统先核验：全过 → 摘要拼进 prompt
    // （LLM 仍审语义项）；有 fail → 合成 FAIL 短路（跳过 LLM），照常流经
    // 下方三态决策表（语义零改动：锚点 FAIL = ReviewVerdict::Fail，
    // unlimited/max_redispatch 照旧）。路径形态不安全的锚点行（恶意/越界）
    // 解析期即被拒：不产出锚点、回落语义项 + 系统告警评论（标准
    // 自身的毛病不惩罚执行者，也不让验收炸掉）。
    let (anchors, _semantic_fallback, rejected_anchors) =
        nemesis_board::parse_anchors(issue.acceptance_criteria.as_deref().unwrap_or(""));
    if !rejected_anchors.is_empty() {
        let mut warn_body =
            String::from("⚠ 验收标准含不安全/非法锚点行，已忽略（按普通语义标准评审）：\n");
        for r in &rejected_anchors {
            warn_body.push_str(&format!("- `{}`：{}\n", r.raw, r.reason));
        }
        if let Err(e) = store.add_comment(nemesis_board::NewComment {
            issue_id,
            author: nemesis_board::Actor::system("board"),
            content: warn_body,
            parent_id: None,
            ctype: CommentType::System,
        }) {
            warn!("[BoardReview] issue {issue_id} 锚点告警评论落库失败：{e}");
        }
    }
    // 双根核验（锚点全败根修）：档案管线把 worker 变更
    // 集合并在项目目录（board-projects/<项目名>/，不进主 workspace），主根
    // 只能命中非档案管线的首跑件——挂项目的单子以项目目录做 fallback，
    // 双根 OR 兼容两种交付形态。
    let project_fallback = issue
        .project_id
        .and_then(|pid| store.get_project(pid).ok())
        .and_then(|p| project_archive_root(p.directory.as_deref()).ok());
    // 三态分流：主根与 fallback 根都不可达 = 基础设施故障——不产出
    // 逐锚点 FAIL（那会触发重派；机器上没人能修好「根不存在」，重派循环
    // 烧预算还惩罚不到任何人）。S 类挂起（终局收口 goal 批 2）：infra
    // 阻塞不是决策尾巴——不写牌不落 sticky 审计（sticky 会挡住重放自愈），
    // 首拍三通道告知；环境修复后启动重放 / estop 释放复评 / review.
    // retrigger 自动重入。
    if let Err(root_err) = nemesis_board::validate_anchor_roots(
        &anchors,
        resolve_anchor_root(deps),
        project_fallback.as_deref(),
    ) {
        warn!(
            "[BoardReview] issue {issue_id} 锚点根不可达（基础设施故障）→ 挂起重入，不产出锚点 FAIL：{root_err}"
        );
        notify_selfheal_pending(
            deps,
            &issue,
            SelfhealPending {
                kind: "锚点根不可达",
                hint: format!(
                    "锚点主根与项目目录均不可达（基础设施故障，非交付质量问题）。\
                     核查工作区/项目档案目录是否被移动或删除，修复后自动重入：\
                     启动重放 / estop 释放复评 / review.retrigger（number={}）。",
                    issue.number
                ),
                mail_key: "board_upgrade",
            },
        );
        let msg = format!(
            "{}🧭 客观锚点检查无法执行：锚点主根与项目目录均不可达（基础设施故障，非交付质量问题）。已挂起自动验收（不停车等人）：核查工作区环境后用 board.review.retrigger 重试，或等启动重放自动重入。\n\n{root_err}",
            human_mention
        );
        store.add_comment(nemesis_board::NewComment {
            issue_id,
            author: nemesis_board::Actor::system("board-review"),
            content: msg,
            parent_id: None,
            ctype: CommentType::System,
        })?;
        return Ok(true);
    }
    // exec 策略闸：默认关闭 = exec 锚点诚实跳过并注记（不进失败集）。
    let exec_policy = if cfg.review.exec_anchors_enabled {
        nemesis_board::ExecAnchorPolicy::Enabled {
            timeout_secs: cfg.review.exec_anchor_timeout_secs,
        }
    } else {
        nemesis_board::ExecAnchorPolicy::Disabled
    };
    let (anchor_results, anchor_skipped) = run_anchors_dual_ext_blocking(
        &anchors,
        resolve_anchor_root(deps),
        project_fallback.as_deref(),
        &worker_report,
        &exec_policy,
    )
    .await;
    // 必需检查契约闸（项 B「必需的必须跑」）：命中规则的
    // 单子若有必需锚点「AC 未声明 / 被跳过 / 未产出结果」→ 强制停车转人工
    //（needs_validation）：不进语义评审、不允许 auto_accept，系统评论列缺
    // 口明细，状态留 in_review。已运行的锚点（过或不过）= 覆盖满足，裁决
    // 归锚点双检既有短路——本闸只封「零证据放行」面。插在双检后、其余评
    // 审动作前：停车时 skip 注记评论 / PASS 评论 / vision / LLM 全不触发。
    let required_gaps = nemesis_board::required_check_gaps(
        &cfg.review.required_checks,
        &issue.required_tags,
        &anchors,
        &anchor_results,
        &anchor_skipped,
    );
    if !required_gaps.is_empty() {
        let gaps_detail = nemesis_board::render_required_check_gaps(&required_gaps);
        warn!(
            "[BoardReview] issue {issue_id} 必需检查契约未满足（{} 项缺口）→ 强制停车转人工，不进语义评审",
            required_gaps.len()
        );
        let handoff_note = park_with_handoff(
            deps,
            &issue.number,
            issue_id,
            nemesis_board::handoff::HandoffSpec {
                stop_kind: "required_checks",
                suggested_action: "manual_check",
                hint: "必需检查未满足（验收标准缺少规则要求的锚点或锚点未执行）：补齐 AC 锚点声明或开启 exec 锚点后复评".into(),
                resume_entry: "review.retrigger（number=NB-x，补齐必需检查后复评）".into(),
                environment: last_dispatch_env(&dispatches),
                attempted: vec![serde_json::json!({
                    "action": "required_check_gaps",
                    "result": gaps_detail,
                })],
            },
        );
        let msg = format!(
            "{}🧭 必需检查契约未满足：本单命中必需检查规则，但以下锚点未覆盖（未声明 / 被跳过 / 未运行）——按规则不得自动验收（不进语义评审、不允许 auto_accept）。请人工补齐后用 board.review.retrigger 复评，或直接裁决。\n\n{gaps_detail}{handoff_note}",
            human_mention
        );
        store.add_comment(nemesis_board::NewComment {
            issue_id,
            author: nemesis_board::Actor::system("board-review"),
            content: msg,
            parent_id: None,
            ctype: CommentType::System,
        })?;
        record_auto_decide(
            deps,
            issue_id,
            "escalate_human",
            "needs_validation",
            serde_json::json!({
                "reason": "required_checks_unmet",
                "gaps": required_gaps
                    .iter()
                    .map(|g| serde_json::json!({
                        "rule": match g {
                            nemesis_board::RequiredCheckGap::NotConfigured { rule_key, .. }
                            | nemesis_board::RequiredCheckGap::Skipped { rule_key, .. }
                            | nemesis_board::RequiredCheckGap::NotRun { rule_key, .. } =>
                                rule_key.clone(),
                        },
                        "check": match g {
                            nemesis_board::RequiredCheckGap::NotConfigured { check_id, .. }
                            | nemesis_board::RequiredCheckGap::Skipped { check_id, .. }
                            | nemesis_board::RequiredCheckGap::NotRun { check_id, .. } =>
                                check_id.clone(),
                        },
                        "kind": match g {
                            nemesis_board::RequiredCheckGap::NotConfigured { .. } =>
                                "not_configured",
                            nemesis_board::RequiredCheckGap::Skipped { .. } => "skipped",
                            nemesis_board::RequiredCheckGap::NotRun { .. } => "not_run",
                        },
                    }))
                    .collect::<Vec<_>>(),
            }),
        );
        return Ok(true);
    }
    // anchor_summary 注记：锚点双检结果合并进最新派
    // 发任务的交付记录（deliveries.payload.anchor_summary）——交付证据自此
    // 自带客观核验摘要，审计/复盘单行可读（无锚点单不注记，payload 不加
    // 空壳键）。best-effort：无交付记录（人工转入/旧流程单）、tasks.db 不
    // 在、合并失败 = 诚实留痕，评审流程不受影响。
    if !anchor_results.is_empty()
        && let (Some(task_id), Some(db)) = (
            dispatches.last().map(|d| d.task_id.clone()),
            deps.cluster.task_db(),
        )
    {
        let summary = serde_json::json!({
            "anchor_summary": {
                "passed": nemesis_board::all_passed(&anchor_results),
                "total": anchor_results.len(),
                "detail": nemesis_board::render_anchor_summary(&anchor_results),
                // R3 反馈分流（2026-12-02）：编写面诊断（疑似描述混入）只
                // 投审计面——worker FAIL 文本已是可执行指引，不再携带编写课。
                "authoring_notes": nemesis_board::render_anchor_authoring_notes(&anchor_results),
                "checked_at": chrono::Local::now().to_rfc3339(),
            }
        });
        // 键 = `{task_id}:branch`（生产唯一必然在场的交付行——peer_chat 回调
        // 收据 branch_delivery_inner 落账）；裸 task_id = 旧形态兼容回落
        // （人工转入/旧流程单/旧夹具）。裸键直合并 = 根修前
        // 的错法：branch 行命名空间（9e9e06bf）早于注记（27ba44a1），
        // 注记自上线起恒 miss 恒 WARN。
        let branch_key = format!("{task_id}:branch");
        let merged = db
            .merge_delivery_payload(&branch_key, &summary)
            .or_else(|_| db.merge_delivery_payload(&task_id, &summary));
        match merged {
            Ok(_) => {
                debug!("[BoardReview] issue {issue_id} anchor_summary 已注记进交付 {task_id}")
            }
            Err(e) => warn!(
                "[BoardReview] issue {issue_id} anchor_summary 注记失败（交付 {task_id}）: {e}"
            ),
        }
    }
    // exec 跳过注记：诚实落系统评论 + 注入 prompt（评审员知道命令类验收
    // 未执行，不自行脑补 PASS）。注记自描述原因（开关关闭 / 环境依赖缺失）。
    if !anchor_skipped.is_empty() {
        let note_body = format!(
            "⏭ 以下 exec: 锚点本轮未执行（原因见各条注记）：\n{}",
            anchor_skipped
                .iter()
                .map(|s| format!("- {s}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        if let Err(e) = store.add_comment(nemesis_board::NewComment {
            issue_id,
            author: nemesis_board::Actor::system("board"),
            content: note_body,
            parent_id: None,
            ctype: CommentType::System,
        }) {
            warn!("[BoardReview] issue {issue_id} exec 跳过注记评论落库失败：{e}");
        }
        prompt.push_str(&format!(
            "\n## 客观锚点检查（部分未执行）\n以下 exec: 锚点本轮未执行（开关关闭或环境依赖缺失，见各条注记），其验收项**未经系统核验**，请按语义项人工评判，不得视为已通过：\n{}",
            anchor_skipped
                .iter()
                .map(|s| format!("- {s}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    // 锚点全过 → 落 PASS 摘要评论（确定性审计痕迹，断言锚点；语义
    // 评审意见另行落评，两层不混）。失败路径的明细由 FAIL 分支评论承载。
    if !anchor_results.is_empty() && nemesis_board::all_passed(&anchor_results) {
        let pass_body = format!(
            "✅ 客观锚点检查通过（{} 条）：\n{}",
            anchor_results.len(),
            nemesis_board::render_anchor_summary(&anchor_results)
        );
        if let Err(e) = store.add_comment(nemesis_board::NewComment {
            issue_id,
            author: nemesis_board::Actor::system("board"),
            content: pass_body,
            parent_id: None,
            ctype: CommentType::System,
        }) {
            warn!("[BoardReview] issue {issue_id} 锚点 PASS 评论落库失败：{e}");
        }
    }
    // 锚点全过的摘要注入提升到 LLM 评审分支之前：vision 路径与文本
    // 路径共用同一 prompt 基线（此前只在文本分支注入，vision 提前取 prompt
    // 会缺这段上下文）。锚点失败短路分支不消费 prompt，多注入无副作用。
    if !anchor_results.is_empty() && nemesis_board::all_passed(&anchor_results) {
        prompt.push_str(&format!(
            "\n## 客观锚点检查（已通过）\n以下客观验收锚点已由系统核验通过，无需重复核验，请专注评审其余语义项：\n{}",
            nemesis_board::render_anchor_summary(&anchor_results)
        ));
    }
    // 必检计划对账表注入（SKIP≠PASS）：任务文本反引号命令
    // = 必检计划（确定性派生），× delivery.checks 执行证据的**系统对账表**
    // 作为客观数据进 prompt——评审 agent 读表裁决，不再凭 worker 自述
    // 「已测试」放行。开关关闭 / 无计划项 = 诚实跳过（prompt 零注水）。
    if cfg.review.require_check_plan {
        let plan = nemesis_board::derive_check_plan(&[
            &issue.title,
            issue.description.as_str(),
            issue.acceptance_criteria.as_deref().unwrap_or(""),
        ]);
        if !plan.is_empty() {
            let checks = delivery_checks_for(deps, &dispatches);
            let statuses = nemesis_board::reconcile_check_plan(&plan, &checks);
            prompt.push_str(&format!(
                "\n## 必检计划对账（系统客观数据）\n任务文本中的反引号命令 = 本单必检计划；下表是系统把计划与 worker 执行证据（检查类工具运行记录）逐条对账的结果。未执行 ≠ 通过：计划内必检项没跑或失败，交付不完整：\n{}",
                nemesis_board::render_check_plan_reconciliation(&statuses)
            ));
        }
    }
    // 评审分层（gap ②）：config `board.review.tier` → 档位（无法识别安全
    // 回落 Thorough）。提升到 LLM 评审分支之前（vision 与文本两路共用同一
    // system prompt）。先例注入只走 Thorough——fast 档追求精简，参考性
    // 历史数据不进 prompt。
    let review_tier = nemesis_prompts::board::parse_review_tier(&cfg.review.tier);
    // （机制加固）：评审预算感知注入——预算块进 prompt 后
    // vision/文本两路都拿到（锚点失败短路分支不消费 prompt，多注入无副作
    // 用）。tool_mode 已在注入块之前算好（函数前段）。
    prompt.push_str(&render_review_budget_block(tool_mode));
    // 评审分镜（profession-capability-evolution）：按任务职能
    // 选 lens；禁令节文本服务端预取（vision/文本两路共用；NoTools 形态下
    // 评审员没有读文件工具，注入是唯一有牙齿的通路）。多检查员面板（>1）
    // 走异构三镜，镜 1（constraint）消费同一份预取文本——一并预取。
    // 职能无分镜且单检查员 = 历史形态，零读取。
    let review_lens = nemesis_prompts::board::review_lens_for_profession(
        issue.required_profession.as_deref().unwrap_or(""),
    );
    let lens_reference = if review_lens.is_some() || eff_review.checkers > 1 {
        prefetch_ban_section(resolve_anchor_root(deps), project_fallback.as_deref())
    } else {
        None
    };
    // ---- vision 路径：交付/线程评论带图像资产引用束 → 程序化取回 →
    // base64 image part 进评审裸调用（单跑不走多检查员 panel——panel v1
    // 保持纯文本）。无图 = 零改动走既有文本路径；锚点已 FAIL
    // 时短路优先，vision 不取图不烧 token。无默认模型槽 / 视觉调用硬失败
    // = prompt 注记（图已取回 master 本地，人工可看）按次回落文本评审。
    // PRD 定稿硬对账（标准有效性闸批 2）：确定性机器对账先于 vision/LLM
    // 语义评审（锚点短路同款形态，零 LLM 成本）——脏标准当场打回产品单。
    let prd_gate_hits = prd_gate::gather_prd_gate(deps, &issue, project_fallback.as_deref());
    let prd_gate_failed = !prd_gate_hits.is_empty();
    let anchors_failed = !anchor_results.is_empty() && !nemesis_board::all_passed(&anchor_results);
    let vision_output = if anchors_failed || prd_gate_failed {
        None
    } else {
        let review_images = crate::board::review_assets::collect_review_images(
            resolve_anchor_root(deps),
            &deps.cluster,
            &comments,
        )
        .await;
        if review_images.is_empty() {
            None
        } else {
            let paths_note = review_images
                .iter()
                .map(|i| i.path.display().to_string())
                .collect::<Vec<_>>()
                .join("；");
            match nemesis_providers::default_slot::current() {
                Some((provider, model, _)) => {
                    let mut vision_prompt = prompt.clone();
                    // vision 单跑 = 职能分镜同款（panel v1 保持纯文本）。
                    let vision_system =
                        nemesis_prompts::board::render_review_system_prompt_with_lens(
                            review_tier,
                            review_lens,
                            lens_reference.as_deref(),
                        );
                    match crate::board::review_assets::run_review_llm_vision(
                        provider,
                        &model,
                        &vision_system,
                        &mut vision_prompt,
                        &review_images,
                        &prior_gaps,
                    )
                    .await
                    {
                        Ok(out) => {
                            // 缺口清账机械闸（视觉臂）：视觉 prompt 是基础
                            // prompt 的克隆，清单注入在场——产出却没过对账
                            // 校验 = 视觉评审本次不可靠，按通道不可用处理
                            // 回落文本评审（文本臂有重试闸兜底）。
                            if let Err(e) = nemesis_board::check_gap_closure(&out, &prior_gaps) {
                                warn!(
                                    "[BoardReview] issue {issue_id} vision 评审缺口对账未过 → 回落文本评审：{}",
                                    e.message
                                );
                                prompt.push_str(&format!(
                                    "\n## 交付图像（视觉评审不可用）\n{} 张交付图像已取回 master 本地：{paths_note}。自动视觉评审本次不可用（{}），请按文本证据评审；图像请转人工查看。\n",
                                    review_images.len(),
                                    e.message
                                ));
                                None
                            } else {
                                info!(
                                    "[BoardReview] issue {issue_id} vision 评审出结论（{} 张附图）",
                                    review_images.len()
                                );
                                Some(out)
                            }
                        }
                        Err(e) => {
                            warn!(
                                "[BoardReview] issue {issue_id} vision 评审失败 → 回落文本评审：{e}"
                            );
                            prompt.push_str(&format!(
                                "\n## 交付图像（视觉评审不可用）\n{} 张交付图像已取回 master 本地：{paths_note}。自动视觉评审本次不可用（{e}），请按文本证据评审；图像请转人工查看。\n",
                                review_images.len()
                            ));
                            None
                        }
                    }
                }
                None => {
                    warn!(
                        "[BoardReview] issue {issue_id} 检测到 {} 张交付图像但无默认模型槽 → 文本评审 + 人工看图注记",
                        review_images.len()
                    );
                    prompt.push_str(&format!(
                        "\n## 交付图像（无视觉评审通道）\n{} 张交付图像已取回 master 本地：{paths_note}。当前无可用视觉模型，请按文本证据评审；图像请转人工查看。\n",
                        review_images.len()
                    ));
                    None
                }
            }
        }
    };
    let anchor_short_circuit =
        !anchor_results.is_empty() && !nemesis_board::all_passed(&anchor_results);
    let output = if anchor_short_circuit {
        warn!("[BoardReview] issue {issue_id} 客观锚点检查失败 → 短路 FAIL（跳过 LLM 语义评审）");
        nemesis_board::ReviewOutput {
            verdict: nemesis_board::ReviewVerdict::Fail,
            reasons: anchor_results
                .iter()
                .filter(|r| !r.passed)
                .map(|r| format!("锚点失败: {} — {}", r.anchor.raw, r.detail))
                .collect(),
            // c §③：失败锚点自动成 FAIL 条目（[anchor] 标记），
            // 条目清单渲染/重派反馈消费面与 LLM 评审输出同构。
            criteria: anchor_results
                .iter()
                .filter(|r| !r.passed)
                .map(|r| nemesis_board::CriterionVerdict {
                    criterion: format!("[anchor] {}", r.anchor.raw),
                    verdict: nemesis_board::ReviewVerdict::Fail,
                    evidence: r.detail.clone(),
                })
                .collect(),
            gap: format!(
                "客观锚点检查失败（确定性核验，未进入 AI 语义评审）：\n{}",
                nemesis_board::render_anchor_failures(&anchor_results)
            ),
            experience: None,
            need_evidence: None,
            evidence_request: None,
            unknowns: Vec::new(),
            // 锚点短路无上一轮清单对账面（客观核验，非 LLM 输出）。
            gap_closure: Vec::new(),
            intent_anchor_coarse: None,
            anchor_question: None,
            split_vote: false,
            scope_expansions: Vec::new(),
            // NB-43 差距分类：确定性短路构造无评审自报差距类。
            gap_kind: None,
        }
    } else if prd_gate_failed {
        // PRD 定稿硬对账短路 FAIL（标准有效性闸批 2）：确定性核验命中
        // 即打回，不烧 AI 语义评审——与锚点短路同构，照常流经下方 FAIL
        // 漏斗（重派/预算/转人工）。
        warn!(
            "[BoardReview] issue {issue_id} PRD 定稿机器对账失败（{} 项命中）→ 短路 FAIL（跳过 AI 语义评审，脏标准当场打回产品单）",
            prd_gate_hits.len()
        );
        let gap_detail = prd_gate_hits
            .iter()
            .enumerate()
            .map(|(i, h)| format!("{}. [{}] {}", i + 1, h.kind, h.detail))
            .collect::<Vec<_>>()
            .join("\n");
        nemesis_board::ReviewOutput {
            verdict: nemesis_board::ReviewVerdict::Fail,
            reasons: prd_gate_hits
                .iter()
                .map(|h| format!("PRD 对账: {}", h.detail))
                .collect(),
            // 命中条目自动成 FAIL 条目（[prd-gate] 标记），条目清单渲染/
            // 重派反馈消费面与 LLM 评审输出同构（锚点短路同款）。
            criteria: prd_gate_hits
                .iter()
                .map(|h| nemesis_board::CriterionVerdict {
                    criterion: format!("[prd-gate] {}", h.detail),
                    verdict: nemesis_board::ReviewVerdict::Fail,
                    evidence: h.detail.clone(),
                })
                .collect(),
            gap: format!(
                "PRD 定稿机器对账失败（确定性核验，未进入 AI 语义评审）：\n{gap_detail}\n\
                 请修订 PRD 后重新交付：将臆造的超宿主硬实测改写为本机等价可验证方案\
                 （用户原话明确提出的项照写并标注「环境缺口：<缺什么>」，不得静默删除）；\
                 删除凑数产物树与越界产物要求——验收载体是真实交付物与标准文字本身。"
            ),
            experience: None,
            need_evidence: None,
            evidence_request: None,
            unknowns: Vec::new(),
            // 对账短路无上一轮清单对账面（确定性核验，非 LLM 输出）。
            gap_closure: Vec::new(),
            intent_anchor_coarse: None,
            anchor_question: None,
            split_vote: false,
            scope_expansions: Vec::new(),
            // NB-43 差距分类：确定性短路构造无评审自报差距类。
            gap_kind: None,
        }
    } else if let Some(out) = vision_output {
        out
    } else {
        // 色审议需要评审 agent 在场——只有真正要跑 LLM 的路径才要求 loop
        // 就绪（锚点短路 FAIL 是确定性判定，loop 未就绪也成立，人工兜底
        // 照常能看见明细评论）。评审同根裁决共用 [`resolve_review_agent_loop`]。
        let agent_loop = match resolve_review_agent_loop(deps, review_root.as_ref(), issue_id) {
            Some(l) => l,
            None => return Ok(false),
        };

        // ---- LLM 评审（首跑 + 回灌重试 ≤2，planner 同款）----
        // 工具模式：本机 worker + max_turns>1 → 只读白名单多轮取证；
        // 其余（远端 worker / 默认配置）纯文本单轮（与历史行为字节等价）。
        // （tool_mode 已在 vision 分支前算好并注入预算块——。）
        // 先例注入只走 Thorough——fast 档追求精简，参考性历史数据不进
        // prompt（review_tier 已提升到评审分支之前，vision/文本共用）。
        if review_tier == nemesis_prompts::board::ReviewTier::Thorough {
            // 判例沉淀（gap ②）：历史「自动决策被人工回滚」记录作**参考
            // 数据**注入（渲染块自带数据非指令护栏）。空记录/查询失败 =
            // 诚实跳过，不注入空节。
            match store.list_rollback_precedents(5) {
                Ok(precedents) if !precedents.is_empty() => {
                    let entries: Vec<nemesis_prompts::board::PrecedentEntry> = precedents
                        .iter()
                        .map(|p| nemesis_prompts::board::PrecedentEntry {
                            issue_ref: format!("{} {}", p.issue_number, p.issue_title),
                            decision: p.decision.clone(),
                            rollback_reason: p.rollback_reason.clone(),
                        })
                        .collect();
                    prompt.push_str(&nemesis_prompts::board::render_precedents_block(&entries));
                }
                Ok(_) => {}
                Err(e) => debug!("[BoardReview] issue {issue_id} 先例查询失败（跳过注入）：{e}"),
            }
        }
        // 无人值守评审取证守卫（BUG 2026-12-03）：推导与武装共用语义见
        // [`review_unattended_override`] / [`arm_unattended_review_guard`]。
        let review_session_override = review_unattended_override(store, &issue, &cfg.attendance);
        let _unattended_guard = arm_unattended_review_guard(review_session_override.as_deref());
        match run_review_panel(
            &agent_loop,
            &prompt,
            tool_mode,
            eff_review.checkers,
            review_tier,
            review_lens,
            lens_reference.as_deref(),
            &prior_gaps,
            // 看板项目会话化（2026-12-01 批次 2）：评审报文按项目会话键
            // 归因（计划 §五.2）——本机/远端派发臂、重试、selfcheck 二段、
            // 重触发全触发器同经此处，一处推导全覆盖；有项目归属 →
            // `board:project:{pid}`（物化兜底后报文落项目会话 home/llm/）。
            // 无归属回落 B7 执行会话键（键无 home → `_no_session` 安全网，
            // 行为不变）。
            board_project_log_key(issue.project_id)
                .as_deref()
                .or(ctx.exec_session_key.as_deref()),
            review_session_override.as_deref(),
        )
        .await
        {
            Ok(ok) => {
                // U-B：评审成功 = 端点活证据（连击清零；封存中不可能到这里
                // ——入口闸已拦，此处是成功路径对账）。
                nemesis_web::handlers::board::unavailable::record_llm_success(&cfg.unavailable);
                ok
            }
            Err(last_err) => {
                // U-B：评审失败喂封存判定；恰好触发封存 = 在途工作逐一写
                // 中断档案（本单 + 在途拆解链）。
                let tripped = nemesis_web::handlers::board::unavailable::record_llm_failure(
                    &cfg.unavailable,
                    &last_err,
                );
                if tripped {
                    nemesis_web::handlers::board::unavailable::write_trip_interruptions(
                        Some(deps.workspace.as_path()),
                        &deps.store,
                        Some((
                            &issue,
                            "review",
                            "评审进行中 LLM 端点不可用封存：恢复后探针自动续评".to_string(),
                            serde_json::json!({ "attempt": ctx.retry }),
                        )),
                        &last_err,
                    );
                }
                // S- 迟到评审守卫（评审自身失败路径）：评审期间单据已被
                // 人工改状态 → 不落评论不重派，让位人工（无 verdict 可留痕）。
                if !review_still_relevant(deps, issue_id, "parse_failed", "子单验收") {
                    return Ok(false);
                }
                // 评审自身失败 ≠ verdict——评审侧基础设施
                // 故障（LLM 限流/端点抖动）自愈后重跑同一单据即可，不必打扰
                // 人工。`board.review.failure_retries`（默认 1，0=关回旧行为）
                // 预算内 → 落审计评论 + 延迟自动重评（ctx.retry 记账，重评
                // 再失败预算耗尽才转人工）。重评不重派：与教训（评审侧
                // 故障不可放大成 worker 重写循环）方向相反，worker 不受影响。
                // estop/状态已变守卫由 review_issue 入口闸天然覆盖（重评走
                // 同一入口）。
                if cfg.review.failure_retries > 0
                    && ctx.retry < cfg.review.failure_retries
                    && !estop_fuse_engaged(deps, issue_id, ParkedKind::Issue)
                {
                    let attempt = ctx.retry + 1;
                    let total = cfg.review.failure_retries;
                    info!(
                        "[BoardReview] issue {issue_id} 评审自身失败（{last_err}），{REVIEW_RETRY_DELAY_SECS}s 后自动重评（第 {attempt}/{total} 次）"
                    );
                    post_review_comment(
                        store,
                        issue_id,
                        deps.identity.node_id(),
                        &format!(
                            "🔁 验收评审自身失败（非交付质量问题），{REVIEW_RETRY_DELAY_SECS}s 后自动重评（第 {attempt}/{total} 次）。\n\n原因：{last_err}"
                        ),
                    )?;
                    spawn_review_retry(deps.clone(), issue_id, attempt);
                    return Ok(true);
                }
                // 评审自身失败（LLM 调用失败 / 取证预算耗尽 / 解析失败）≠
                // 交付质量 FAIL：评审没出结论就没有重派 worker 的授权。
                // unlimited_mode 只治理真实 verdict 的重派（下方决策表），
                // 不放大评审侧基础设施故障——否则评审侧问题（取证预算线
                // 过低、LLM 限流）会变成对 worker 的无限重写循环（
                // web-FPS 实证：评审 2 轮预算耗尽无结论 → 合格交付被
                // 反复重派，worker 已感知循环并尝试升级而通道不可达）。恒按
                // UNSURE 诚实处置转人工，与父单/项目收口的 Err
                // 分支同语义；评审预算不足的正确修复手段是调大
                // board.review.max_turns（0=不限），不是把 worker 送回来
                // 重写。
                // S 类挂起（终局收口 goal 批 1）：重评预算耗尽 = 评审侧瞬态
                // 故障持态，恢复是全自动的（启动重放 sweep / review.retrigger
                // 探针自愈，恢复路径⑥）——无需任何人裁决。不再写 handoff
                // 档案（牌永不亮）；首拍三通道通知（告知非请求），挂起期间
                // 评审入口保持可达。
                notify_selfheal_pending(
                    deps,
                    &issue,
                    SelfhealPending {
                        kind: "评审重试烧尽（验收未定案）",
                        hint: format!(
                            "验收评审自身失败且重评预算耗尽（failure_retries={}）：评审侧故障不惩罚交付。\
                             修好环境（调大 board.review.max_turns（0=不限）/ 检查模型端点）后自动重入：\
                             网关重启启动重放 / review.retrigger（number={}）",
                            cfg.review.failure_retries, issue.number
                        ),
                        mail_key: "board_upgrade",
                    },
                );
                let comment = format!(
                    "{}⏸ 验收评审自身失败，已挂起自动验收（不停车等人）。评审侧故障不惩罚交付：修好环境（如调大 board.review.max_turns（0=不限）/ 检查模型端点）后，网关重启启动重放或 review.retrigger（number=NB-N）自动重试验收。\n\n原因：{last_err}",
                    human_mention
                );
                post_review_comment(store, issue_id, deps.identity.node_id(), &comment)?;
                return Ok(true);
            }
        }
    };

    // S- 迟到评审守卫：LLM 评审期间单据被人工改状态（reopen/取消等）
    // 则结论整体让位——取证挂起与下方任何处置分支（含最危险的迟到重派）
    // 都不再执行。
    if !review_still_relevant(deps, issue_id, output.verdict.as_str(), "子单验收") {
        return Ok(false);
    }

    // ---- 取证挂起：评审需要更多证据 → 向执行 worker 发一轮自检。
    // 挂起在经验落库之前（评审未定案不蒸馏）；锚点短路输出无 need_evidence
    // 槽位，天然不进本分支。二段评审 ctx.allow_selfcheck=false，只带一程。
    // AC 含 re: 交付文本锚点的单**按需强制**自检——re:
    // 锚点核对的是 delivery 文本本体，可被「把标记字符串抄进交付」欺骗
    // （真机：语义二审识破但已烧 2 轮重派预算）。锚点已过 + 语义评审
    // 阶段仍挂一轮取证（要求实际执行并回报证据）是对投机的结构性抑制；
    // 无派发记录（无取证对象）不强制；全局 board.review.selfcheck 只管
    // LLM 主动要证据的常规路径，强制臂绕过它。LLM 未要证据时合成固定请求。
    let anchor_forced = !dispatches.is_empty()
        && nemesis_board::has_content_regex_anchor(
            issue.acceptance_criteria.as_deref().unwrap_or(""),
        );
    if ctx.allow_selfcheck
        && (eff_review.selfcheck || anchor_forced)
        && let Some(request) = nemesis_board::selfcheck_request_text(&output).or_else(|| {
            // 锚点短路输出（确定性 FAIL）不得合成取证请求——1140 行的设计
            // 断言「短路输出无 need_evidence 槽位，天然不进本分支」被下方
            // 强制臂打破：短路 FAIL 被拖进取证悬挂（T30 ET 案例 2026-11-05：
            // ⏳ 验收暂缓取证取代首轮短路 FAIL 处置），重派漏斗被取证轮
            // 挤占，转人工评论丢锚点明细。F6 强制臂语义本就是「锚点已过 +
            // 语义评审仍嫌疑」——短路 = 锚点未过，不属强制臂射程。
            (!anchor_short_circuit && anchor_forced).then(|| {
                format!(
                    "本单验收标准包含 {} 交付文本锚点（存在引用欺骗风险）：请实际执行相关验证并回报可核验证据（真实命令输出、产物文件内容片段），不得引用任务卡原文来满足锚点。",
                    nemesis_board::ANCHOR_PREFIX
                )
            })
        })
    {
        if deps.selfcheck.has_inflight(issue_id) {
            warn!("[BoardReview] issue {issue_id} 已有在途自检取证，跳过重复挂起，按现有结论处置");
        } else if dispatches.last().is_some_and(|d| {
            d.worker_id.as_str() == deps.identity.node_id()
                || nemesis_workflow_core::dispatch::parse_local_receiver(&d.worker_id).is_some()
        }) {
            // 本机 worker / 本地档派发（接收者词 self / expert:<slug>，双档
            // 后本地账本 worker_id = 接收者词而非节点 id）：工件就在本机
            // （本地执行根 = 项目目录工作树），取证走执行型评审轮（或人工），
            // 不绕 peer_chat 自发自收——本地词若落下方集群取证臂，
            // dispatch_selfcheck 对着接收者词发 submit_peer_chat 必败
            // （⛔ 取证派发失败 → 转人工），全自动流转在本地档断裂。
            info!(
                "[BoardReview] issue {issue_id} worker 为本机节点/本地派发，取证需求交给执行型验收/人工，不另发自检"
            );
        } else {
            // estop 检查点（发车前）：急停中不发自检，停车等释放。
            if estop_fuse_engaged(deps, issue_id, ParkedKind::Issue) {
                return Ok(false);
            }
            // 取证软件化：执行档案直读优先于向 worker 发 LLM
            // 自检。worker 的执行记录已随交付回灌在项目 records/<编号>/
            // execution/，master 本地直读 = 零 token、零 RPC、零 worker 依赖
            // （上游 LLM 链路故障时评审取证不被卡死）；证据走与 worker 回报
            // 同一条二段评审管线（allow_selfcheck=false，只带一程）。档案
            // 缺失/为空 = 诚实回落 dispatch_selfcheck（旧行为不变）。
            if let Some(evidence) = gather_execution_evidence(deps, &issue) {
                let note = "🔎 执行档案直读取证：评审需要更多证据，已从项目执行档案本地读取 worker 执行记录（免 worker 取证轮），自动进行二段验收。";
                let _ = post_review_comment(store, issue_id, deps.identity.node_id(), note);
                spawn_selfcheck_second_stage(
                    deps.clone(),
                    issue_id,
                    "ok".to_string(),
                    evidence,
                    None,
                );
                info!(
                    "[BoardReview] issue {issue_id} 执行档案直读取证完成，二段验收已发起（免 worker 取证轮）"
                );
                return Ok(true);
            }
            let target_worker = dispatches
                .last()
                .map(|d| d.worker_id.clone())
                .ok_or_else(|| "无历史派发记录，无法确定取证目标".to_string())?;
            match dispatch_selfcheck(deps, &issue, &target_worker, &request).await {
                Ok(task_id) => {
                    deps.selfcheck
                        .register(task_id.clone(), issue_id, &target_worker);
                    let note = format!(
                        "⏳ 验收暂缓（board.review.selfcheck）：评审 agent 需要更多证据，已向执行 worker 发起取证（task {task_id}）。\n\n取证请求：{request}\n\nworker 回报后自动进行二段验收。"
                    );
                    let _ = post_review_comment(store, issue_id, deps.identity.node_id(), &note);
                    info!(
                        "[BoardReview] issue {issue_id} 验收挂起等取证（task {task_id}），二段验收待回报"
                    );
                    return Ok(true);
                }
                Err(e) => {
                    warn!(
                        "[BoardReview] issue {issue_id} 取证派发失败：{e}（按现有结论处置，转人工兜底）"
                    );
                    let _ = post_review_comment(
                        store,
                        issue_id,
                        deps.identity.node_id(),
                        &format!("⛔ 取证派发失败（{e}），验收按现有材料处置或人工介入。"),
                    );
                }
            }
        }
    }

    // ---- 交付证据契约：PASS 必须有交付记录背书。
    // 置位面：issue 级 `requires_evidence`（AC 含 file: 锚点建单时自动置
    // 位，恒生效；checkpoint-git 关的执行体建单时跳过自动置位）∪
    // 全局 `board.review.require_delivery_evidence`（所有的单加码）。
    // 校验对象 = 最新派发任务在 tasks.db deliveries 表的记录。生产真实落
    // 账点 = peer_chat 回调收据的 branch_delivery_inner（幂等键 =
    // `{task_id}:branch`，payload = delivery JSON **直接形态**）——本注释
    // 旧文「A 端 handle_task_complete 落账，幂等键 = task_id」的契约在生产
    // 从未成立：on_complete 回调零接线（`Cluster::with_callback`/
    // `set_callback` 生产零注册点），cluster_result 行及其裸键只存在于旧
    // 测试想象中（根修，查找收编
    // [`delivery_evidence_record`] 单一入口）；**非 rejected 即在
    // 场**（项 C 起 status 初始 recorded、通道接受才 delivered
    // ——通知维度与交付证据正交：recorded/delivered/confirmed 都算在场，
    // rejected 单独为拒绝判据）。
    // （二轮复评）结构完整性升级：空壳记录（完成回调无条件
    // 记账，payload 可为 Null）不再满足闸——payload JSON 必须带 `delivery`
    // 结构（真走交付管线的 capture；普通 cluster_result 空壳行不算），
    // `delivery.commit`/`.tree` 非空（不可变交付点），`patch_truncated=true`
    // ⇒ `patch_path` 非空（截断必有盘上留底，既有契约复用）。缺口分档
    // 文案：无记录 / rejected / 无 delivery 结构（worker 未走交付管线或
    // 执行体未编译交付管线 checkpoint-git）/ 缺 commit·tree / 截断无留底。
    // typed 证据块加法演进：`delivery.files`
    // / `delivery.checks` **在场时**无论开关都验形态（files path 复用
    // anchor 路径形态闸——拒绝绝对路径/`..`/盘符/UNC，sha256 64-hex；
    // checks 每条 tool/cmd 非空字符串 + ok 布尔 + summary 字符串），验不过
    // = FAIL；缺席块行为不变。严格闸 `board.review.evidence_typed_required`
    // （默认 **false** 烧入期）开启后 `files` 块必须在场（git tree diff
    // 确定性派生，任何 git 交付都应可派生——缺席 = 证据面残缺）；`checks`
    // **恒可选**（没跑检查 = 诚实的事实陈述，强制会诱发造值）。
    // 全部 = 确定性降级 FAIL——结构事实零 token 可判（不劳语义评审，也不
    // 进自检挂起：自检取证改变不了账本事实），后续重派/熔断/转人工
    // 全走既有 FAIL 决策表，无新分支。
    // 版本绑定 = `dispatches.last().task_id`（最新派发锚）——评估方「产物
    // 属于旧 attempt」已被此覆盖：重派产生新 task_id，旧记录不满足新锚。
    // 本闸在之后执行：LLM 主动要证据的挂起路径优先走完，二段评审的
    // 结论回到这里同样过闸。
    let mut output = output;
    let evidence_required = cfg.review.require_delivery_evidence || issue.requires_evidence;
    if evidence_required && output.verdict == nemesis_board::ReviewVerdict::Pass {
        let evidence = dispatches.last().map(|d| d.task_id.clone()).and_then(|task_id| {
            let db = deps.cluster.task_db()?;
            let rec = delivery_evidence_record(&db, &task_id)?;
            if rec.status == "rejected" {
                return Some(Err(format!(
                    "缺交付证据：最新派发任务 {task_id} 的交付记录状态为 rejected（拒绝不算在场）——交付已被拒。请走正常交付流程后重交。"
                )));
            }
            let delivery = delivery_evidence_payload(&rec);
            let Some(delivery) = delivery else {
                return Some(Err(
                    "缺交付证据：交付记录存在但 payload 无 delivery 结构——worker 未走交付管线，或执行体未编译交付管线（checkpoint-git 裁剪形态）。请用带交付管线的执行体重跑。".to_string(),
                ));
            };
            let commit = delivery.get("commit").and_then(|v| v.as_str()).unwrap_or("");
            let tree = delivery.get("tree").and_then(|v| v.as_str()).unwrap_or("");
            if commit.is_empty() || tree.is_empty() {
                return Some(Err(
                    "缺交付证据：delivery 结构缺 commit/tree（不可变交付点缺失）——交付分支捕获不完整。请重跑任务以重新捕获交付。".to_string(),
                ));
            }
            let truncated = delivery
                .get("patch_truncated")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let patch_path = delivery
                .get("patch_path")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if truncated && patch_path.is_empty() {
                return Some(Err(
                    "缺交付证据：patch 已截断但无 patch_path 盘上留底——截断交付必须留底（G4 契约）。请重跑任务以重新捕获交付。".to_string(),
                ));
            }
            // typed files 块（在场即验形态，加法演进）：path 形态闸复用
            // anchor 路径校验（解析期 FS 无关，集群跨平台拒绝 Windows 形态
            // 绝对路径）。（复评）kind 分臂：capture 侧含全部
            // 变更类型——add/modify 须 sha256 64-hex（modify 另须 old_sha256
            // 64-hex）；delete 无新内容可哈希，须 old_sha256 64-hex 且无
            // sha256（old 摘要承载「删除确实发生」的证据）。kind 缺席 = 旧
            // 形态条目（恒 add/modify、恒有 sha256）→ 有 sha 即过，存量
            // 夹具零改动；kind 在场但值未知 = loud 形态非法（不静默滑过）。
            // 键在场但非数组同样是形态非法。
            if let Some(files_val) = delivery.get("files") {
                let Some(files) = files_val.as_array() else {
                    return Some(Err(
                        "交付证据 typed files 块形态非法：files 必须是数组。请重跑任务以重新捕获交付。".to_string(),
                    ));
                };
                let is_hex64 =
                    |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
                for f in files {
                    let path = f.get("path").and_then(|v| v.as_str()).unwrap_or("");
                    if path.is_empty() || nemesis_board::anchor::validate_anchor_path_shape(path).is_err() {
                        return Some(Err(format!(
                            "交付证据 typed files 块形态非法：path「{path}」不是合法的仓库相对路径（拒绝绝对路径/`..`/盘符等）。请重跑任务以重新捕获交付。"
                        )));
                    }
                    let sha = f.get("sha256").and_then(|v| v.as_str()).unwrap_or("");
                    let old_sha = f.get("old_sha256").and_then(|v| v.as_str()).unwrap_or("");
                    let shape_bad = match f.get("kind").and_then(|v| v.as_str()) {
                        None => !is_hex64(sha),
                        Some("add") => !is_hex64(sha) || !old_sha.is_empty(),
                        Some("modify") => !is_hex64(sha) || !is_hex64(old_sha),
                        Some("delete") => !sha.is_empty() || !is_hex64(old_sha),
                        Some(_) => true,
                    };
                    if shape_bad {
                        return Some(Err(format!(
                            "交付证据 typed files 块形态非法：path「{path}」的 kind/sha256/old_sha256 组合不合 wire 契约（add/modify 须 64 位 hex sha256；modify 另须 old_sha256；delete 须 64 位 hex old_sha256 且无 sha256）。请重跑任务以重新捕获交付。"
                        )));
                    }
                }
            }
            // typed checks 块（在场即验形态）：每条 = capture 侧
            // CheckRecord wire 契约（tool/cmd 非空字符串 + ok 布尔 +
            // summary 字符串；多余字段不拦——加法演进对齐 JSON Schema 默认）。
            if let Some(checks_val) = delivery.get("checks") {
                let Some(checks) = checks_val.as_array() else {
                    return Some(Err(
                        "交付证据 typed checks 块形态非法：checks 必须是数组。请重跑任务以重新捕获交付。".to_string(),
                    ));
                };
                for c in checks {
                    let tool = c.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                    let cmd = c.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
                    let ok = c.get("ok").and_then(|v| v.as_bool());
                    let summary = c.get("summary").and_then(|v| v.as_str());
                    if tool.trim().is_empty() || cmd.trim().is_empty() || ok.is_none() || summary.is_none() {
                        return Some(Err(
                            "交付证据 typed checks 块形态非法：每条记录须含非空 tool/cmd、布尔 ok、字符串 summary。请重跑任务以重新捕获交付。".to_string(),
                        ));
                    }
                }
            }
            // 版本绑定交叉对账（加法演进：checks_binds 在场
            // 才验）：checks 窗口的基线/关闭 tree 必须与 capture 元数据一致
            // ——「这些检查就是在交付的那棵树上跑的」。base≠base（检查跑在
            // 别的基线上）或 head≠tree（检查跑完后又改了文件）= 证据失真，
            // 按结构事实降级 FAIL（零 token 可判）。键缺席 = 旧形态 payload，
            // 诚实跳过不追溯。
            if let Some(binds) = delivery.get("checks_binds") {
                let Some(binds) = binds.as_object() else {
                    return Some(Err(
                        "交付证据 checks_binds 块形态非法：必须是对象。请重跑任务以重新捕获交付。".to_string(),
                    ));
                };
                let bind_base = binds.get("base_tree").and_then(|v| v.as_str());
                let bind_head = binds.get("head_tree").and_then(|v| v.as_str());
                let cap_base = delivery.get("base_tree").and_then(|v| v.as_str());
                let cap_tree = delivery.get("tree").and_then(|v| v.as_str());
                if let (Some(bb), Some(cb)) = (bind_base, cap_base)
                    && bb != cb
                {
                    return Some(Err(format!(
                        "交付证据版本绑定不一致：checks 基线 tree（{bb}）≠ capture 基线 tree（{cb}）——检查证据跑在别的版本上。请重跑任务以重新捕获交付。"
                    )));
                }
                if let (Some(bh), Some(ct)) = (bind_head, cap_tree)
                    && bh != ct
                {
                    return Some(Err(format!(
                        "交付证据版本绑定不一致：checks 关窗 tree（{bh}）≠ capture 交付 tree（{ct}）——检查跑完后又改了文件，检查证据已失真。请重跑任务以重新捕获交付。"
                    )));
                }
            }
            // 严格闸（默认 false 烧入期，翻闸须用户裁决）：files 必须在场。
            // 后 files 恒序列化（空数组 = 「零文件变更」的真实派生事实，
            // 仍按证据面残缺处置——git 交付的文件清单不应为空）。
            if cfg.review.evidence_typed_required
                && delivery
                    .get("files")
                    .and_then(|v| v.as_array())
                    .is_none_or(|a| a.is_empty())
            {
                return Some(Err(
                    "交付缺类型化证据块：delivery.files 不在场——git tree diff 应可确定性派生（任何 git 交付都有文件清单），缺席 = 证据面残缺。请用带交付管线的执行体重跑。".to_string(),
                ));
            }
            Some(Ok(()))
        });
        if let Some(Err(gap)) = evidence {
            output.verdict = nemesis_board::ReviewVerdict::Fail;
            output.gap = gap.clone();
            output
                .reasons
                .push("交付证据缺失/不完整（评审门强制，结构完整性校验 F5）".to_string());
            let _ = post_review_comment(
                store,
                issue_id,
                deps.identity.node_id(),
                &format!(
                    "🔍 交付证据闸：评审结论 PASS 但交付证据结构校验未通过，按缺证据降级 FAIL 处置（重派/转人工走既有 FAIL 流程）。\n\n缺口：{gap}"
                ),
            );
            warn!("[BoardReview] issue {issue_id} 交付证据缺失：PASS 降级 FAIL（{gap}）");
        } else if evidence.is_none() {
            output.verdict = nemesis_board::ReviewVerdict::Fail;
            output.gap = "缺交付证据：本单要求交付记录背书（AC 含 file: 锚点或全局交付证据开关生效），但最新派发任务在交付账本中无 delivered/confirmed 记录——worker 未走交付管线或交付已被拒。请走正常交付流程后重交。".to_string();
            output.reasons.push(
                "交付证据缺失：最新派发任务无 delivered/confirmed 交付记录（评审门强制）"
                    .to_string(),
            );
            let _ = post_review_comment(
                store,
                issue_id,
                deps.identity.node_id(),
                "🔍 交付证据闸：评审结论 PASS 但最新派发任务在交付账本无 delivered/confirmed 记录，按缺证据降级 FAIL 处置（重派/转人工走既有 FAIL 流程）。",
            );
            warn!("[BoardReview] issue {issue_id} 交付证据缺失：PASS 降级 FAIL（缺交付记录）");
        }
    }

    // ---- 必检计划闸（SKIP≠PASS）：评审 PASS 后确定性对账
    // ——任务文本反引号命令 = 必检计划（derive 纯函数，与 prompt 注入同源
    // 现算），× delivery.checks 执行证据（delivery_checks_for）。计划内没跑
    // （⏭）或跑了失败（❌）= 交付不完整 → PASS 降级 FAIL（结构事实零 token
    // 可判，不劳语义评审，也不进自检挂起——取证改变不了执行记录）。
    // 后续重派/熔断/转人工全走既有 FAIL 决策表，无新分支。开关 =
    // board.review.require_check_plan（默认 false 烧入期）。无计划项 =
    // 诚实跳过（本闸只管「计划内必检项」，不强制所有单都跑检查）。
    if cfg.review.require_check_plan && output.verdict == nemesis_board::ReviewVerdict::Pass {
        let plan = nemesis_board::derive_check_plan(&[
            &issue.title,
            issue.description.as_str(),
            issue.acceptance_criteria.as_deref().unwrap_or(""),
        ]);
        if !plan.is_empty() {
            // 本地档诚实跳过（双档混源 G5）：本地交付 checks 捕获接线缺席
            // （capture 恒传空 Vec——「本地无 checks 捕获接线，诚实缺席」），
            // 对账恒「未执行」= 本地单 PASS 恒降级 FAIL → 本地重派循环到
            // 熔断。必检闸对本档证据结构不成立，跳过 + 评论注记留痕
            // （checks 捕获接线 = 远期项；集群档证据结构成立，闸照常）。
            if dispatches.last().is_some_and(|d| {
                nemesis_workflow_core::dispatch::parse_local_receiver(&d.worker_id).is_some()
            }) {
                warn!(
                    "[BoardReview] issue {issue_id} 本地档交付无 checks 捕获接线，必检计划闸诚实跳过（require_check_plan 对本地档不生效）"
                );
                let _ = post_review_comment(
                    store,
                    issue_id,
                    deps.identity.node_id(),
                    "ℹ 必检计划闸跳过：本单为本地档交付，本地执行面暂无检查证据捕获接线（delivery.checks 恒空）——按「未执行恒 FAIL」对账会误杀本地交付，必检闸诚实跳过。人工请按任务文本中的反引号命令自行核验。",
                );
            } else {
                let checks = delivery_checks_for(deps, &dispatches);
                let statuses = nemesis_board::reconcile_check_plan(&plan, &checks);
                let unmet: Vec<&nemesis_board::CheckPlanStatus> = statuses
                    .iter()
                    .filter(|s| !s.ran || s.ok == Some(false))
                    .collect();
                if !unmet.is_empty() {
                    let gap = format!(
                        "必检计划未满足：计划内 {} 项必检项未跑或失败（SKIP≠PASS）——交付不完整。未满足项：{}",
                        unmet.len(),
                        unmet
                            .iter()
                            .map(|s| format!(
                                "`{}`（{}）",
                                s.check,
                                if s.ran { "执行失败" } else { "未执行" }
                            ))
                            .collect::<Vec<_>>()
                            .join("、")
                    );
                    output.verdict = nemesis_board::ReviewVerdict::Fail;
                    output.gap = gap.clone();
                    output
                        .reasons
                        .push("必检计划未满足（评审门强制，SKIP≠PASS）".to_string());
                    let _ = post_review_comment(
                        store,
                        issue_id,
                        deps.identity.node_id(),
                        &format!(
                            "🔍 必检计划闸：评审结论 PASS 但计划内必检项未全部执行通过，按交付不完整降级 FAIL 处置（重派/转人工走既有 FAIL 流程）。\n\n{}",
                            nemesis_board::render_check_plan_reconciliation(&statuses)
                        ),
                    );
                    warn!("[BoardReview] issue {issue_id} 必检计划未满足：PASS 降级 FAIL（{gap}）");
                }
            }
        }
    }

    // c §③ unknowns 落盘：评审存疑事项转 issue 系统评论的
    // `unknown: <事项>` 结构化标记行（b ⑥ FINISH 谓词消费此标记；
    // 人工评论回应即裁决）。落盘时机 = 全部降级闸走完、verdict 终态后。
    persist_unknowns(store, issue_id, &output.unknowns);

    // coding_delivery 整包行：所有闸走完、结论终态后把
    // 整包证据索引 + 终态结论入账（kind="coding_delivery"，幂等键 =
    // `{task_id}:coding_delivery`——复评重放幂等跳过，同一交付只出一行整
    // 包账）。patch 全文不重复入库（branch 行/盘上留底已有）。无派发或无
    // 交付记录（人工转入/旧流程单）= 诚实跳过。任何失败只 warn 不炸评审。
    {
        let task_id = dispatches.last().map(|d| d.task_id.clone());
        let delivery_obj = task_id.as_deref().and_then(|tid| {
            let db = deps.cluster.task_db()?;
            delivery_evidence_record(&db, tid)
                .and_then(|rec| delivery_evidence_payload(&rec).cloned())
        });
        let anchor_summary = if anchor_results.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::json!({
                "passed": nemesis_board::all_passed(&anchor_results),
                "total": anchor_results.len(),
                "detail": nemesis_board::render_anchor_summary(&anchor_results),
                // R3 反馈分流（2026-12-02）：编写诊断只投审计面（整包账），
                // 不进 worker FAIL 文本。
                "authoring_notes": nemesis_board::render_anchor_authoring_notes(&anchor_results),
            })
        };
        crate::board::review_ledger::coding_delivery_record(
            deps.cluster.task_db().as_ref(),
            task_id.as_deref(),
            issue_id,
            &issue.number,
            output.verdict.as_str(),
            &output.gap,
            &output.reasons,
            delivery_obj.as_ref(),
            anchor_summary,
        );
    }

    // 经验落库（集体记忆蒸馏唯一写闸）：评审 agent 的
    // experience 槽位 → team_memory 表。空壳条目（词表外空白 category /
    // 空 scope/content）丢弃；去重合并与计数在 store 内部；失败只 warn
    // 不炸评审流程（经验沉淀是增值动作，验收结论不受影响）。挂起
    // 路径在上方 return，不蒸馏（评审未定案）。
    store_experience(
        store,
        &issue.number,
        deps.identity.node_id(),
        &output.experience,
    );

    // 指纹记账：评审已定案（迟到守卫 / 取证挂起 / estop 冻结都在更
    // 早的分支分流了），按 verdict 给本轮执行的 worker（最新派发）记成败。
    // task_id 幂等，评审重放 / estop 复评不重复计数；开关无关（见 fn 注释）。
    record_fingerprint_outcome(deps, &issue, &dispatches, output.verdict);

    // 批二（无人值守加固）：瞬态失败退避重试臂（decide_review_action
    // 之前分流）。终态 fail_class 属 TransientRetry 集（LLM 超时/限流/
    // 失败/空结果——上游 failover 全面耗尽才到 board 层的罕见事件）时，
    // 立即重派大概率原样撞同一拥塞：退避 60s 后同目标重派给环境自愈窗
    // 口。独立内存预算（board.review.transient_retry_max，默认 6，0=关）
    // 不烧重派轮次——轮次语义是「worker 真做了事还不过」，瞬态是
    // 「worker 根本没干成」；派发行照落审计可追溯。本臂在决策表之前
    // return：熔断账本不记瞬态回合（record_and_check 在 Redispatch 臂
    // 内），非瞬态回合的记账语义不受影响。
    if output.verdict == nemesis_board::ReviewVerdict::Fail {
        let transient = resolve_latest_fail_class(&dispatches, &comments)
            .filter(|fc| redispatch_policy(fc) == FailClassPolicy::TransientRetry);
        let cap = cfg.review.transient_retry_max;
        let target = dispatches.last().map(|d| d.worker_id.clone());
        let tkey = transient_key_for(&deps.home, issue_id);
        match (transient, target) {
            (Some(fc), Some(target)) if cap > 0 => {
                let attempt = transient_retry_bump(&tkey);
                if attempt > cap {
                    // 超限：清零落回决策表。round 已被瞬态回合推大——
                    // 非 unlimited 落 EscalateHuman；unlimited 落回重派臂
                    // 由熔断账本接手（表内回合重新记账，3 连同签名必停）。
                    // 全程有界。此处纯清瞬态计数、不走清账漏斗——决策表
                    // 还要在熔断账本上继续记账，漏斗清掉熔断账会破坏
                    // 「3 连同签名必停」（两处落回决策表臂同纪律）。
                    transient_retry_clear(&tkey);
                } else {
                    // 退避等待（board.review.transient_retry_delay_secs，
                    // 默认 60；0=不等——测试注入）。复用评审侧延迟重评
                    // 先例：立即重派大概率撞同一个拥塞。
                    tokio::time::sleep(std::time::Duration::from_secs(
                        cfg.review.transient_retry_delay_secs,
                    ))
                    .await;
                    // estop 检查点（镜像检查点 ③）：退避期间挂起 → 停车
                    // 等释放，不越过急停发车。
                    if estop_fuse_engaged(deps, issue_id, ParkedKind::Issue) {
                        return Ok(false);
                    }
                    // 并发让位（镜像闭环-13，单实现预检）：退避期间其他
                    // 触发源已抢到 claim → 让位，不落评论（瞬时竞态对
                    // ⛔ 文案是误导）。
                    if race_yield_due(deps, issue_id, "瞬态退避期间") {
                        return Ok(true);
                    }
                    let msg = format!(
                        "⏳ 上次执行失败为瞬态（fail_class: {fc}，环境拥塞）：{}s 后第 {attempt}/{cap} 次退避重试（同目标 {target}，重派轮次预算不消耗；超限后落回常规决策）",
                        cfg.review.transient_retry_delay_secs
                    );
                    post_review_comment(store, issue_id, deps.identity.node_id(), &msg)?;
                    // B2.4 编排穿透收敛：执行面解析（注册表归属 → 临时集群
                    // 适配器兜底）在装配侧现求值，编排本体走核心 pub API。
                    let backend = nemesis_web::handlers::board::resolve_remote_backend(
                        &target,
                        Some(&deps.cluster),
                        store,
                    );
                    let dispatch_result = nemesis_workflow_core::dispatch::dispatch_issue_core(
                        store, backend, issue_id, &target, &reviewer, None,
                    );
                    return match dispatch_result {
                        Ok(_) => {
                            info!(
                                "[BoardReview] issue {issue_id} 瞬态失败（{fc}）退避重试 #{attempt}/{cap} → {target}"
                            );
                            record_auto_decide(
                                deps,
                                issue_id,
                                "transient_retry",
                                output.verdict.as_str(),
                                serde_json::json!({
                                    "round": round,
                                    "fail_class": fc,
                                    "attempt": attempt,
                                    "cap": cap,
                                    "target": target,
                                }),
                            );
                            Ok(true)
                        }
                        Err(e) => {
                            // 派发 Err 三分诊（单实现）：estop → 尊重冻结
                            // 不落评论；并发让位不落评论；其余 ⛔ 终态
                            // 转人工（清计数——人工接管后回合作废）。
                            match triage_dispatch_err(deps, issue_id, "瞬态重试", &e) {
                                DispatchErrTriage::EstopFrozen => return Ok(false),
                                DispatchErrTriage::RaceYield => return Ok(true),
                                DispatchErrTriage::RealFailure => {
                                    transient_retry_clear(&tkey);
                                    let msg = format!(
                                        "⛔ 瞬态退避重试失败：{e}（已停止退避，请人工派发或处置）"
                                    );
                                    store.add_comment(NewComment {
                                        issue_id,
                                        author: Actor::system("board-review"),
                                        content: msg,
                                        parent_id: None,
                                        ctype: CommentType::System,
                                    })?;
                                    record_auto_decide(
                                        deps,
                                        issue_id,
                                        "escalate_human",
                                        output.verdict.as_str(),
                                        serde_json::json!({
                                            "round": round,
                                            "stop_kind": "transient_dispatch_failed",
                                            "fail_class": fc,
                                            "error": e,
                                        }),
                                    );
                                    warn!(
                                        "[BoardReview] issue {issue_id} 瞬态退避重试派发失败：{e} → 转人工"
                                    );
                                    Ok(true)
                                }
                            }
                        }
                    };
                }
            }
            // 非瞬态 verdict / 无派发行（手工单）/ cap=0（关）：清计数落
            // 回决策表（清零 = 单次连续瞬态回合不变量：任何非瞬态回合 /
            // 关闸 / 无目标回合都终结上一回合的计数）。纯清瞬态计数不走
            // 漏斗（落回决策表臂纪律见上方超限臂）。
            _ => transient_retry_clear(&tkey),
        }
    }

    // ==== 技术总监机制计划批 1/2：返工评估段闸 + 归因路由 ====
    // 数据流铁律：评估段是 LLM 产出的结构化数据（marker 单行），解析与
    // 路由全在 bot。重派轮交付缺段/坏值 = 确定性差距（结构事实零 token
    // 可判，与证据契约闸同族）；design_flawed 主张 = 机制化协商入口
    //（设计问题第一拍进协商，不再撞墙重派）；dev_blocked = 强制换方法/
    // 换人（force_switch_worker 标志，决策表 Redispatch 臂消费）。
    let rework_intake = nemesis_board::parse_rework_assessment(&worker_report);
    // 测试结论解析一次（降级块与归因路由共用；判定语义见下方降级块）。
    let verdict_intake = nemesis_board::parse_test_verdict(&worker_report);
    // 重派轮判定 = 派发行数 ≥ 2（首派评审时 dispatches.len()==1——那条
    // 就是本次被评审的派发；与派发侧 attempt≥2 渲染评估段契约的口径
    // 严格对齐：契约定下发、闸定校验，同源同界）。
    let is_rework_round = dispatches.len() >= 2;
    let mut force_switch_worker = false;
    // 协商/总监执行体（评审块作用域外的晚解析——resolve 幂等，主 agent
    // 未就绪 = None，各臂按自愈挂起处理）。
    let late_loop = resolve_review_agent_loop(deps, review_root.as_ref(), issue_id);
    if is_rework_round {
        match &rework_intake {
            nemesis_board::ReworkIntake::Malformed(m) => {
                output.verdict = nemesis_board::ReviewVerdict::Fail;
                output
                    .reasons
                    .push(format!("返工评估段形态非法：{m}——交付契约要求单独一行 <REWORK_ASSESSMENT>feasible|dev_blocked|design_flawed</REWORK_ASSESSMENT>"));
            }
            nemesis_board::ReworkIntake::Absent
                if output.verdict == nemesis_board::ReviewVerdict::Pass =>
            {
                output.verdict = nemesis_board::ReviewVerdict::Fail;
                output.reasons.push(
                    "返工轮交付缺 <REWORK_ASSESSMENT> 评估段（交付契约不完整——先评估按当前任务定义能否完成，再交付）".to_string(),
                );
            }
            _ => {}
        }
        // 测试结论降级消费已提升出重派轮（标准有效性闸批 4）：黑盒/禁改码
        // 单首轮 FAIL 也要回流开发修码，白盒单首轮 FAIL 也要降级返工——
        // 消费点见下方 `classify_test_verdict_outcome` 块（if is_rework_round
        // 之外）。<REWORK_ASSESSMENT> 评估段契约仍限重派轮（上方 match，
        // 首派交付本就无评估段，与派发侧 attempt≥2 渲染口径严格对齐）。
        // design_flawed / dev_blocked 归因路由（FAIL 态才有路由语义）。
        if output.verdict == nemesis_board::ReviewVerdict::Fail
            && let nemesis_board::ReworkIntake::Present(a) = &rework_intake
        {
            let last_worker = dispatches
                .last()
                .map(|d| d.worker_id.clone())
                .unwrap_or_else(|| "self".to_string());
            match a {
                nemesis_board::ReworkAssessment::DesignFlawed => {
                    // 防滥用：连续 2 次被协商驳回后再主张按 dev_blocked 处理。
                    let rejects = design_flaw_reject_count(&deps.home, issue_id, &last_worker);
                    if rejects >= 2 {
                        warn!(
                            "[BoardReview] issue {issue_id} worker {last_worker} 的 design_flawed \
                             已被驳回 {rejects} 次 → 本主张按 dev_blocked 处理（换人）"
                        );
                        force_switch_worker = true;
                    } else {
                        // 机制化协商（批 2）：双端协商出结论，落地走主流程。
                        // 协商环节故障（LLM 不可用/连续无法解析）= S 类自愈
                        // 挂起——机制故障不编造结论。
                        match late_loop.as_ref() {
                            Some(l) => {
                                let review_summary = render_reasons(&output.reasons);
                                match run_negotiation(
                                    l,
                                    deps,
                                    &issue,
                                    &worker_report,
                                    &review_summary,
                                    &reviewer,
                                )
                                .await
                                {
                                    Ok(outcome) => match outcome.verdict {
                                        NegotiationVerdict::DesignFlaw => {
                                            // 主张成立 → 架构修订单（架构师执笔改工件+重规划 AC）。
                                            let proposal = format!(
                                                "协商共识 design_flaw：{}",
                                                outcome
                                                    .rationale
                                                    .chars()
                                                    .take(180)
                                                    .collect::<String>()
                                            );
                                            let block = nemesis_board::ChallengeBlock {
                                                challenge_type: nemesis_board::ChallengeType::RequirementConflict,
                                                constraints: Vec::new(),
                                                proposal,
                                            };
                                            match crate::board::review::amendment::accept_and_create_amendment_order(deps, &issue, &block) {
                                                Ok(order) => {
                                                    design_flaw_reject_clear(&deps.home, issue_id, &last_worker);
                                                    record_auto_decide(
                                                        deps,
                                                        issue_id,
                                                        "negotiation_design_flaw",
                                                        output.verdict.as_str(),
                                                        serde_json::json!({
                                                            "round": round,
                                                            "order": order,
                                                            "rounds_used": outcome.rounds_used,
                                                            "rationale": outcome.rationale,
                                                        }),
                                                    );
                                                    return Ok(true);
                                                }
                                                Err(e) => {
                                                    // 修订单建单失败 = 机制故障 → S 类挂起（挑战主张已确认，重派无意义）。
                                                    notify_selfheal_pending(
                                                        deps,
                                                        &issue,
                                                        SelfhealPending {
                                                            kind: "协商主张成立·修订单建单失败",
                                                            hint: format!(
                                                                "协商确认设计缺陷（{}）但修订单建单失败：{e}。\
                                                                 重放/复评自动重入：网关重启启动重放 / review.retrigger（number={}）。",
                                                                outcome.rationale, issue.number
                                                            ),
                                                            mail_key: "board_upgrade",
                                                        },
                                                    );
                                                    return Ok(true);
                                                }
                                            }
                                        }
                                        NegotiationVerdict::ImplementationClarified => {
                                            // 主张不成立 → 带架构师澄清重做；记驳回账。
                                            let n = design_flaw_reject_bump(
                                                &deps.home,
                                                issue_id,
                                                &last_worker,
                                            );
                                            output.reasons.push(format!(
                                                "协商裁决 implementation_clarified（第 {n} 次主张不成立）：{}",
                                                outcome.rationale
                                            ));
                                            if !outcome.revision_directives.is_empty() {
                                                output.reasons.push(format!(
                                                    "架构师指令：{}",
                                                    outcome.revision_directives.join("；")
                                                ));
                                            }
                                            // 不 return：继续走决策表重派波（差距+澄清随重派下发）。
                                        }
                                        NegotiationVerdict::OriginalInfeasible => {
                                            // 双方确认原设计不可行 → 上溯产品（已上溯过 = 内部穷尽 → 总监）。
                                            match crate::board::review::amendment::has_product_escalation_for(deps, &issue) {
                                                Ok(false) => {
                                                    let diagnosis = format!(
                                                        "协商共识 original_infeasible：{}",
                                                        outcome.rationale
                                                    );
                                                    match crate::board::review::amendment::create_product_escalation_order(deps, &issue, &diagnosis, &outcome.revision_directives) {
                                                        Ok(order) => {
                                                            record_auto_decide(
                                                                deps,
                                                                issue_id,
                                                                "negotiation_product_escalation",
                                                                output.verdict.as_str(),
                                                                serde_json::json!({
                                                                    "round": round,
                                                                    "order": order,
                                                                    "rationale": outcome.rationale,
                                                                }),
                                                            );
                                                            return Ok(true);
                                                        }
                                                        Err(e) => {
                                                            notify_selfheal_pending(
                                                                deps,
                                                                &issue,
                                                                SelfhealPending {
                                                                    kind: "上溯产品·产品修订单建单失败",
                                                                    hint: format!(
                                                                        "协商确认原设计不可行但产品修订单建单失败：{e}。\
                                                                         重放/复评自动重入（review.retrigger number={}）。",
                                                                        issue.number
                                                                    ),
                                                                    mail_key: "board_upgrade",
                                                                },
                                                            );
                                                            return Ok(true);
                                                        }
                                                    }
                                                }
                                                Ok(true) => {
                                                    // 失败记忆族清账（不含总监轮次——
                                                    // 清了 = 介入预算每轮归零无限介入，
                                                    // BUG 2026-12-12；轮次清零归穷尽
                                                    // 收口单点 director_terminal_close）。
                                                    clear_failure_ledgers(&mut fail_streaks, &deps.home, issue_id);
                                                    director_takeover_or_close(
                                                        deps,
                                                        &issue,
                                                        late_loop.as_ref(),
                                                        "协商确认不可行且产品修订已穷尽（内部穷尽）",
                                                        &reviewer,
                                                        &human_mention,
                                                    )
                                                    .await
                                                    .map_err(|e| e.to_string())?;
                                                    return Ok(true);
                                                }
                                                Err(e) => {
                                                    notify_selfheal_pending(
                                                        deps,
                                                        &issue,
                                                        SelfhealPending {
                                                            kind: "上溯判定失败",
                                                            hint: format!("上溯记录查询失败：{e}。重放/复评自动重入。"),
                                                            mail_key: "board_upgrade",
                                                        },
                                                    );
                                                    return Ok(true);
                                                }
                                            }
                                        }
                                    },
                                    Err(e) => {
                                        notify_selfheal_pending(
                                            deps,
                                            &issue,
                                            SelfhealPending {
                                                kind: "协商环节故障",
                                                hint: format!(
                                                    "协商 LLM 调用失败（{e}）。修复环境后自动重入：\
                                                     网关重启启动重放 / review.retrigger（number={}）。",
                                                    issue.number
                                                ),
                                                mail_key: "board_upgrade",
                                            },
                                        );
                                        return Ok(true);
                                    }
                                }
                            }
                            None => {
                                notify_selfheal_pending(
                                    deps,
                                    &issue,
                                    SelfhealPending {
                                        kind: "协商·主 agent 未就绪",
                                        hint: format!(
                                            "主 agent 就绪后自动重入（review.retrigger number={}）。",
                                            issue.number
                                        ),
                                        mail_key: "board_upgrade",
                                    },
                                );
                                return Ok(true);
                            }
                        }
                    }
                }
                nemesis_board::ReworkAssessment::DevBlocked => {
                    force_switch_worker = true;
                    output.reasons.push(
                        "worker 自评 dev_blocked（开发侧受阻：工具/环境/能力/方法）——本次重派强制换方法/换人。"
                            .to_string(),
                    );
                }
                nemesis_board::ReworkAssessment::Feasible => {}
            }
        }
    }

    // ==== 标准有效性闸批 4：测试结论处置（首轮即生效，提升出重派轮）====
    // 主语判定 + 改码权分流抽纯函数 classify_test_verdict_outcome 单测钉
    // 死（BUG 2026-12-08 语义模型不变：评审单豁免，测试单维持质量闸语义）。
    let ticket_forbids_code_change = issue.required_profession.as_deref() == Some("test-blackbox")
        || {
            let rights_text = format!(
                "{}\n{}",
                issue.description,
                issue.acceptance_criteria.as_deref().unwrap_or("")
            );
            remediation::source_forbids_code_change(&rights_text)
        };
    match nemesis_board::classify_test_verdict_outcome(
        output.verdict == nemesis_board::ReviewVerdict::Pass,
        nemesis_board::is_review_ticket(
            issue.required_profession.as_deref(),
            issue.acceptance_criteria.as_deref(),
        ),
        ticket_forbids_code_change,
        &verdict_intake,
    ) {
        nemesis_board::TestVerdictDisposition::Proceed => {}
        nemesis_board::TestVerdictDisposition::DowngradeToFail { reason } => {
            output.verdict = nemesis_board::ReviewVerdict::Fail;
            output.reasons.push(reason);
        }
        nemesis_board::TestVerdictDisposition::RouteToDevFix { failed_acs } => {
            // requirement-dev 集成验证单特判（批 3）：验证单 FAIL 回流不
            // 走「测试单挂起 Blocked 等修复自动唤醒」——需求开发流程的
            // 验证单是一次性门禁（每轮重验新建），改为取消过期验证单 +
            // 退回 implementing + 派生可见 req_fix（与出包失败共享
            // MAX_FIX_ROUNDS 封顶；修复单收口后 on_subtasks_complete 会
            // 重新走出包→验证全链）。
            #[cfg(feature = "requirement-dev")]
            if issue
                .origin
                .as_ref()
                .is_some_and(|o| o.origin_type == nemesis_board::REQ_VERIFY_ORIGIN_TYPE)
            {
                info!(
                    "[BoardReview] issue {issue_id} 是 requirement-dev 集成验证单，FAIL 回流开发修复"
                );
                return crate::board::orchestration::requirement_dev::integration_verify::handle_verify_failure(
                    deps,
                    &issue,
                    &failed_acs,
                    &worker_report,
                )
                .map(|_| true);
            }
            // 黑盒/禁改码单测出产品 bug：不翻 FAIL 原地重派测试员，也不甩
            // 给用户——自动派生 dev 实现修复子单（解除禁改码约束，携带未
            // 通过 AC 编号与报告证据），测试单挂起 Blocked；修订单落定后
            // 既有 resume_source_after_remediation 链自动唤醒本单重测。
            // 防死循环保险丝（已拍板 2026-12-09）：按「同一问题」维度计数
            //（问题键 = 未通过 AC 编号集合），同一问题 3 轮修码不收敛才
            // 停车交人；不同问题独立计数不共享上限；计数沿 remediation
            // 既有留痕（remediation_history.json 账本），重启不丢。
            let mut sorted_acs = failed_acs.clone();
            sorted_acs.sort();
            sorted_acs.dedup();
            let problem_key = if sorted_acs.is_empty() {
                "devfix:no-ac-list".to_string()
            } else {
                format!("devfix:{}", sorted_acs.join(","))
            };
            let mut ledger = remediation::RemediationLedger::load(&deps.workspace);
            let rounds_for_problem = ledger.tried_actions_for(issue.id, &problem_key).len();
            let orders_spawned = ledger.orders_spawned_count(issue.id);
            if rounds_for_problem >= nemesis_board::TEST_VERDICT_DEV_FIX_MAX_ROUNDS_PER_PROBLEM
                || orders_spawned >= remediation::MAX_REMEDIATION_ORDERS_PER_ISSUE
            {
                let ac_desc = if sorted_acs.is_empty() {
                    "未列清单".to_string()
                } else {
                    sorted_acs.join("、")
                };
                let cap_desc = if rounds_for_problem
                    >= nemesis_board::TEST_VERDICT_DEV_FIX_MAX_ROUNDS_PER_PROBLEM
                {
                    format!("同一问题（未通过项：{ac_desc}）已 {rounds_for_problem} 轮修码不收敛")
                } else {
                    format!(
                        "本单累计补救子单已达全局上限 {}",
                        remediation::MAX_REMEDIATION_ORDERS_PER_ISSUE
                    )
                };
                // 修码保险丝触发（同问题不收敛 / 子单全局上限）：裁决类出口
                // 先总监后人工（停车出口接总监修复计划批 2）——修码不收敛
                // 是「怎么修」的判断题，总监可出三要素指令定向返工，穷尽才
                // 按本臂语境落档案亮人工牌。
                let arm_spec = nemesis_board::handoff::HandoffSpec {
                    stop_kind: "dev_fix_rounds_exhausted",
                    suggested_action: "manual_check",
                    hint: format!(
                        "测试结论 FAIL 回流开发修码保险丝：{cap_desc}——人工核查实现修复子单/重评验收标准后复评或手动处理"
                    ),
                    resume_entry: "review.retrigger（number=NB-x，人工处理后复评）".into(),
                    environment: last_dispatch_env(&dispatches),
                    attempted: vec![serde_json::json!({
                        "action": "dev_fix",
                        "result": cap_desc,
                    })],
                };
                // 中性事实评论前置（总监档案采集面 + 人工可见事实基座；
                // 「请人工裁决/交接牌」字样由裁决出口的终局评论承载）。
                let mut fact_comment = format!(
                    "{}⛔ 测试结论修码回流保险丝：{cap_desc}，已停止继续派生修复子单。\n",
                    human_mention
                );
                append_reasons_unless_gapped(&mut fact_comment, &output);
                store.add_comment(NewComment {
                    issue_id,
                    author: reviewer.clone(),
                    content: fact_comment,
                    parent_id: None,
                    ctype: CommentType::Comment,
                })?;
                match adjudicate_or_park(
                    deps,
                    &issue,
                    late_loop.as_ref(),
                    &format!("测试结论 FAIL 回流开发修码保险丝：{cap_desc}，第 {round} 轮"),
                    &reviewer,
                    &human_mention,
                    Some(arm_spec),
                )
                .await
                {
                    AdjudicatedExit::RemedyDispatched { attribution, note } => {
                        record_auto_decide(
                            deps,
                            issue_id,
                            "director_dispatch",
                            output.verdict.as_str(),
                            serde_json::json!({
                                "round": round,
                                "trigger_arm": "test_verdict_dev_fix_rounds_exhausted",
                                "problem_key": problem_key,
                                "attribution": attribution,
                                "note": note,
                            }),
                        );
                    }
                    AdjudicatedExit::Parked => {
                        // 穷尽停车（总监已记终局行）：补记原臂审计行保持
                        // 最新行=原臂语义（循环升级防抖/重放去重消费面）。
                        record_auto_decide(
                            deps,
                            issue_id,
                            "escalate_human",
                            output.verdict.as_str(),
                            serde_json::json!({
                                "round": round,
                                "reason": "test_verdict_dev_fix_rounds_exhausted",
                                "problem_key": problem_key,
                                "rounds_for_problem": rounds_for_problem,
                                "orders_spawned": orders_spawned,
                                "failed_acs": failed_acs,
                                "reasons": render_reasons(&output.reasons),
                            }),
                        );
                    }
                    AdjudicatedExit::PendingSelfheal => {}
                }
                warn!(
                    "[BoardReview] issue {issue_id} 测试结论修码回流保险丝：{cap_desc} → 总监前置"
                );
                return Ok(true);
            }
            // 证据随单下发：未通过 AC 编号 + 报告证据摘要进 output.reasons
            //（实现修复子单任务描述渲染 reasons；测试单结论不翻 FAIL，
            // 评审 PASS 原样保留）。
            output.reasons.push(format!(
                "测试结论 FAIL（被测对象未通过必做验收场景）：未通过项 {ac_desc2}",
                ac_desc2 = if sorted_acs.is_empty() {
                    "（未列清单——按报告正文逐项处理）".to_string()
                } else {
                    sorted_acs.join("、")
                }
            ));
            output.reasons.push(format!(
                "测试报告证据摘要：{}",
                amendment::clipped(&worker_report, 360)
            ));
            let ctx = remediation::RemediationContext {
                deps,
                cfg: &cfg,
                issue: &issue,
                output: &output,
                comments: &comments,
                reviewer: &reviewer,
                human_mention: &human_mention,
                round,
                worker_report: &worker_report,
                signature: &problem_key,
                loop_note: None,
            };
            match remediation::try_spawn_remediation_order(
                &ctx,
                remediation::RemediationOrderKind::Implementation,
            ) {
                Ok(Some(order_number)) => {
                    ledger.record(
                        issue.id,
                        remediation::RemediationAction::SpawnImplementation,
                        &problem_key,
                        round,
                        Some(order_number.clone()),
                    );
                    record_auto_decide(
                        deps,
                        issue_id,
                        "test_verdict_dev_fix",
                        output.verdict.as_str(),
                        serde_json::json!({
                            "round": round,
                            "problem_key": problem_key,
                            "rounds_for_problem": rounds_for_problem + 1,
                            "failed_acs": failed_acs,
                            "order": order_number,
                            "reasons": render_reasons(&output.reasons),
                        }),
                    );
                    return Ok(true);
                }
                Ok(None) => {
                    // 前置不满足（急停中 / 单据形态豁免）→ 沿用降级返工
                    // 语义，诚实注记路由未生效，不编造回流假象。
                    output.verdict = nemesis_board::ReviewVerdict::Fail;
                    output.reasons.push(
                        "实现修复子单建单前置不满足（急停中或单据形态豁免），按降级返工处理"
                            .to_string(),
                    );
                }
                Err(e) => {
                    // 建单机制故障 → S 类自愈挂起（机制故障不编造结论）。
                    notify_selfheal_pending(
                        deps,
                        &issue,
                        SelfhealPending {
                            kind: "测试结论回流·实现修复子单建单失败",
                            hint: format!(
                                "黑盒/禁改码单测出产品 bug，实现修复子单建单失败：{e}。\
                                 重放/复评自动重入：网关重启启动重放 / review.retrigger（number={}）。",
                                issue.number
                            ),
                            mail_key: "board_upgrade",
                        },
                    );
                    return Ok(true);
                }
            }
        }
        nemesis_board::TestVerdictDisposition::HandleEnvBlocked { blocked_acs } => {
            // 标准有效性闸批 5 第四臂：BLOCKED = 环境/权限受阻（非产品缺
            // 陷）——改码权与本臂无关（受阻 = 无法验证，不是改不改码的问
            // 题）。进宿主环境终局分流：用户原话溯源（父单链 + 项目伞单）
            // → 情况 A（AI 臆造脏标准）自动修订自愈不停车 / 情况 B（用户
            // 原话确定性命中）停车交人不盲改。证据 = 交付全文（含 BLOCKED
            // 标记与客观命令输出，context 闸 + 物理词匹配在 helper 内）。
            let blocked_label = if blocked_acs.is_empty() {
                "测试结论 BLOCKED（受阻项未列清单）".to_string()
            } else {
                format!("测试结论 BLOCKED（受阻项：{}）", blocked_acs.join("、"))
            };
            output.reasons.push(format!(
                "测试结论 BLOCKED（环境受阻非产品缺陷）：{blocked_label}——进入宿主环境分流（用户原话溯源 → 情况 A 自动修订 / 情况 B 停车交人）"
            ));
            output.reasons.push(format!(
                "受阻报告证据摘要：{}",
                amendment::clipped(&worker_report, 360)
            ));
            return handle_env_blocked_flow(
                deps,
                &issue,
                &output,
                &reviewer,
                &human_mention,
                round,
                &worker_report,
                &blocked_label,
                late_loop.as_ref(),
            )
            .await;
        }
    }

    let unlimited = cfg.unlimited_mode;
    let action = decide_review_action(
        output.verdict,
        round,
        cfg.max_redispatch,
        cfg.auto_accept,
        unlimited,
        output.gap_kind.as_deref(),
    );
    // 原型里程碑单机器行为闸（触点体系 P3b）：语义评审给出收货/待人工
    // 结论时，先过机器行为闸（出题 → 交付 worker 试玩+红队取证 → 全过
    // 才放行）。闸返回 true = 本轮周期已被消费（试玩挂起/卡已挂/在途
    // 等待）；false = 让位（待决原型卡等人工 → 常规臂继续；estop 停车
    // → AutoAccept/SuggestManual 臂自带的同名检查点接管）。
    if matches!(
        action,
        ReviewAction::AutoAccept | ReviewAction::SuggestManual
    ) && is_prototype_gate_target(&issue)
    {
        let gated = run_prototype_gate(deps, issue_id, round).await?;
        if gated {
            return Ok(true);
        }
    }
    // 标准确认闸（标准有效性闸批 3）：PRD 定稿单的收货/转人工结论在落
    // 地前先过「标准确认」人工触点——PRD 正文含用户原话显式缺口（情况 1）
    // 或机器对账违规兜底时合成确认卡，人裁决后才继续（确认/超时默认 =
    // 带缺口收货；否决 = 按原意见重派返工）。AI 臆造违规不进卡（批 2
    // prd_gate 已当场打回，这里只兜 violations）。闸返回 true = 本轮周期
    // 已被消费（卡已挂 / 在途卡等待）；false = 让位（无缺口不卡、开关
    // 放行不卡 → 常规臂继续）。
    if matches!(
        action,
        ReviewAction::AutoAccept | ReviewAction::SuggestManual
    ) && prd_gate::is_prd_issue(issue.required_profession.as_deref())
    {
        // 评审申报的越权扩展随结论进闸（BUG-20261217-012 接线：此前
        // 解析后全链零消费——批 3 情况 2 的 PRD 挂点缺失）。
        let gated = criteria_gate::run_criteria_gate(
            deps,
            &issue,
            project_fallback.as_deref(),
            matches!(action, ReviewAction::AutoAccept),
            &output.scope_expansions,
        )?;
        if gated {
            return Ok(true);
        }
    }
    match action {
        ReviewAction::AutoAccept => {
            // EST-03（横扫加固）：评审 LLM 是长跑——发起时 estop
            // 可能尚未触发、结束时已挂起。收货落 done 前补一道检查点：挂起
            // 即停车入队（release 复评恢复），不越过急停继续自动流转。
            if estop_fuse_engaged(deps, issue_id, ParkedKind::Issue) {
                return Ok(false);
            }
            clear_issue_ledgers(&mut fail_streaks, &deps.home, issue_id);
            // （第 6 轮审计）：决策审计在收货**生效后**落
            // ——曾先记 auto_accept 再 settle，settle Err（? 传播）时审计已
            // 记「已自动收货」而状态仍 in_review，决策流视图出现从未生效
            // 的决策（审计面与实际状态分叉）。审计记录已发生的事，不预设
            // 将发生的事。
            auto_accept_and_settle(deps, issue_id, &output.reasons)?;
            record_auto_decide(
                deps,
                issue_id,
                "auto_accept",
                output.verdict.as_str(),
                serde_json::json!({
                    "round": round,
                    "reasons": render_reasons(&output.reasons),
                }),
            );
            // 本地交付工作集落定（双档混源基线接续，G4）：本地档单收货后
            // 改动还以脏工作树形态留在项目目录，同项目下一个集群单的基线
            // 导出（HEAD 树）将不含本次改动——收货即落一笔 commit，基线
            // 接续成立。集群单此处工作树已被合并同步，天然 no-op。
            // best-effort：失败 warn + 评论注记，不阻塞验收。
            settle_local_delivery_worktree(
                deps,
                &issue,
                dispatches.last().map(|d| d.task_id.as_str()),
            );
            // 接力确认闭合（D6A）：本次收货的是一单**未闭合**接力轮的交付
            // （最新轮 open）→ 关轮 + 落人读确认评论——上游交付经后继核验
            // 通过的凭证，同时是自继续计数的打断锚点。无接力轮 / 已闭合
            // （最新轮 confirmed / rejected——reject 退回后上游自纠收货，
            // 接力没有确认任何东西）= no-op。best-effort：读/关失败不 `?`
            // 中断已完成的收货（收货是既成事实，决策审计已在上方落）。
            close_relay_round_if_due(store, issue_id, &dispatches);
        }
        ReviewAction::SuggestManual => {
            clear_issue_ledgers(&mut fail_streaks, &deps.home, issue_id);
            record_auto_decide(
                deps,
                issue_id,
                "suggest_manual",
                output.verdict.as_str(),
                serde_json::json!({
                    "round": round,
                    "reasons": render_reasons(&output.reasons),
                }),
            );
            let reasons = render_reasons(&output.reasons);
            store.add_comment(NewComment {
                issue_id,
                author: reviewer.clone(),
                content: format!("✅ agent 验收通过，待人工确认\n\n{reasons}"),
                parent_id: None,
                ctype: CommentType::Comment,
            })?;
            info!("[BoardReview] issue {issue_id} PASS → 待人工确认（保持 in_review）");
        }
        ReviewAction::Redispatch => {
            // 会话 token 预算（集群无人值守硬化；优先于
            // //unlimited——预算耗尽是资源闸不是行为异常：重派会被
            // worker 入口拒接原样退回，换节点也不解（会话键收敛同一
            // worker 是派发语义），只有人工裁决能解开（调大预算 / 新建
            // 会话 / 改派发语义）。unlimited 放大的是重派次数，不是预算。
            if resolve_latest_fail_class(&dispatches, &comments) == Some("token_budget") {
                clear_issue_ledgers(&mut fail_streaks, &deps.home, issue_id);
                // U-A：停车现场落盘（verdict_chain 全程链）。
                let handoff_note = park_with_handoff(
                    deps,
                    &issue.number,
                    issue_id,
                    nemesis_board::handoff::HandoffSpec {
                        stop_kind: "budget",
                        suggested_action: "manual_check",
                        hint: "worker 会话 token 预算耗尽（资源闸，重派会被入口拒接原样退回、换节点也不解）：调大 agents.defaults.session_token_budget 或新建会话后重新派发".into(),
                        resume_entry: "review.retrigger（number=NB-x，修好后复评）/ issue.dispatch（新会话重派）".into(),
                        environment: last_dispatch_env(&dispatches),
                        attempted: vec![serde_json::json!({
                            "action": "redispatch",
                            "result": "worker 入口预算闸拒接（fail_class=token_budget）",
                        })],
                    },
                );
                let comment = format!(
                    "{}💰 会话 token 预算耗尽：worker 会话累计用量已达 \
                     agents.defaults.session_token_budget 上限，已停止自动重派，请人工裁决（调大预算或新建会话后重新派发/复评）。{handoff_note}",
                    human_mention
                );
                store.add_comment(NewComment {
                    issue_id,
                    author: reviewer.clone(),
                    content: comment,
                    parent_id: None,
                    ctype: CommentType::Comment,
                })?;
                record_auto_decide(
                    deps,
                    issue_id,
                    "escalate_human",
                    output.verdict.as_str(),
                    serde_json::json!({
                        "round": round,
                        "reason": "token_budget",
                    }),
                );
                warn!("[BoardReview] issue {issue_id} 会话 token 预算耗尽 → 停止重派转人工");
                return Ok(true);
            }
            // 需求级挑战块臂（挑战回路计划批 2；优先于旧 worker_loop marker
            // 臂）：worker 在交付文本输出 <CHALLENGE> 结构化挑战 = 比
            // REDISPATCH_LOOP: 自由文本更强的信号。intake 门（证据门槛 +
            // 时效门）通过且类型为 requirement_conflict → 受理记账 + 停车
            // （批 2 终点：批 3 换修订单全链）；capability_gap → 受理留痕后
            // fall through 既有执行轨道（防自报缺口砍需求——修订单永不从
            // capability_gap 建单）；Reject/Malformed → 拒因评论（带 schema
            // 指引）后 fall through 旧 marker 臂。challenge.enabled=false =
            // 不走 intake 门，块视同旧 marker 停车（worker 喊停语义保留）。
            let challenge_cut = review_window_cut(store, issue_id, &dispatches)?;
            let challenge_intake =
                detect_challenge_block(store, issue_id, deps.identity.node_id(), challenge_cut)?;
            let challenge_disabled_marker = if cfg.challenge.enabled {
                None
            } else {
                challenge_intake
                    .as_ref()
                    .and_then(challenge_declaration_text)
            };
            if cfg.challenge.enabled
                && let Some(intake) = challenge_intake
            {
                match intake {
                    nemesis_board::ChallengeIntake::Valid(block) => {
                        // 入口关闭确认臂（挑战回路批 5 同源单链上限）：gate
                        // 生效（intent 指纹未变 = 单据没被改过）→ 挑战只记账
                        // 审计 + 回停车态——确认块不是新挑战，不重开链、不建
                        // 修订单、不经 intake 时效门；intent 已变 = 单据被
                        // 修订过 → 清账重开，挑战照常走下方受理门。
                        // gate 机器事实在 board.db `challenge_gate` 表（批 4
                        // 评论去 IPC 化）；查库失败 = 按入口开放继续（挑战
                        // 书照常受理，不因护栏面故障吞掉真挑战）。
                        let gate_target = dispatches.last().map(|d| d.worker_id.clone());
                        let gate_intent = nemesis_board::intent_fingerprint_of_issue(
                            &issue,
                            gate_target.as_deref(),
                        );
                        let gate = match store.challenge_gate_of(issue_id) {
                            Ok(gate) => gate,
                            Err(e) => {
                                warn!(
                                    "[BoardReview] issue {issue_id} 入口关闭记录读取失败，按入口开放继续：{e}"
                                );
                                None
                            }
                        };
                        if let Some(gate) = gate {
                            if gate.intent_hash == gate_intent {
                                // 确认臂（BUG-20261217-011 提取可测）：确认记账 +
                                // 回停车态 + 审计；转移失败如实注记不吞。
                                confirm_challenge_gate_closed(
                                    deps,
                                    issue_id,
                                    gate.chains,
                                    block.challenge_type.as_str(),
                                    round,
                                    output.verdict.as_str(),
                                    &reviewer,
                                )?;
                                return Ok(true);
                            }
                            // （恢复统一入口批 3）挑战闸重开是评审漏斗内协议
                            //（estop 检查点①之后才可达，天然被守卫链覆盖），
                            // 刻意不走 request_resume——接线表见 resume.rs 模块头。
                            // 清账失败不吞挑战：旧锚 intent 已不匹配（消费面
                            // 一律先比对 intent），残留行等同入口开放，本次
                            // 挑战照常走受理门。
                            if let Err(e) = store.clear_challenge_gate(issue_id) {
                                warn!(
                                    "[BoardReview] issue {issue_id} 入口关闭记录清账失败（旧锚已失效，等同开放）：{e}"
                                );
                            }
                            warn!(
                                "[BoardReview] issue {issue_id} intent 指纹变化（单据被修订）：挑战入口重开（gate 清账）"
                            );
                        }
                        // 链史账本：物种二闸 / 项目链数闸的判据源（入口关闭
                        // 记录不在此账本——已迁 board.db `challenge_gate` 表）。
                        let chain_ledger =
                            nemesis_board::ChallengeChainLedger::load(&deps.workspace);
                        // hash 解析（intake 时效门 IO 组装）：file: 三根
                        // （主 workspace ∪ 项目档案目录 ∪ 执行根 code/——
                        // amendment::amendment_target_roots 单一真相源，与
                        // 生效面 locate 同序）读字节现算；issue: → 单据文本
                        // （描述+验收标准）现算；其他形态/解析失败 = None
                        // （时效门弹回 + 指引教格式）。
                        let primary_root = resolve_anchor_root(deps).to_path_buf();
                        let project_root = issue
                            .project_id
                            .and_then(|pid| store.get_project(pid).ok())
                            .and_then(|p| project_archive_root(p.directory.as_deref()).ok());
                        let resolve_hash = |source: &str| -> Option<String> {
                            if let Some(rel) = source.strip_prefix("file:") {
                                let rel = rel.trim();
                                for root in amendment::amendment_target_roots(
                                    &primary_root,
                                    project_root.as_deref(),
                                ) {
                                    if let Ok(abs) = nemesis_board::resolve_subtree_path(&root, rel)
                                        && let Ok(bytes) = std::fs::read(&abs)
                                    {
                                        return Some(nemesis_board::text_hash_of(&bytes));
                                    }
                                }
                                None
                            } else if let Some(num) = source.strip_prefix("issue:") {
                                let ref_issue = store.get_issue_by_number(num.trim()).ok()?;
                                let mut text = ref_issue.description;
                                text.push('\n');
                                text.push_str(
                                    ref_issue.acceptance_criteria.as_deref().unwrap_or(""),
                                );
                                Some(nemesis_board::text_hash_of(text.as_bytes()))
                            } else {
                                None
                            }
                        };
                        match nemesis_board::intake_review(&block, &resolve_hash) {
                            nemesis_board::IntakeVerdict::Accept => {
                                if block.challenge_type
                                    == nemesis_board::ChallengeType::RequirementConflict
                                {
                                    'species_gate: {
                                        // 物种二闸（挑战回路批 5 终局三分流 a 臂）：
                                        // 链史存在复现已证可行（repro_passed=true）
                                        // 的链，且本挑战约束源与其重叠 = 同一约束
                                        // 再挑战——「修订可行」已被实践证明，挑战
                                        // 通道对该约束关闭：落既有执行轨道（重派/
                                        // 专家阶梯），不建修订单、不停车。
                                        let challenge_sources: Vec<String> = block
                                            .constraints
                                            .iter()
                                            .map(|c| c.source.clone())
                                            .collect();
                                        let species_two_hit =
                                            chain_ledger.all_chains().iter().any(|c| {
                                                c.source_issue_id == issue_id
                                                    && c.repro_passed == Some(true)
                                                    && c.constraint_sources
                                                        .iter()
                                                        .any(|s| challenge_sources.contains(s))
                                            });
                                        if species_two_hit {
                                            store.add_comment(NewComment {
                                                issue_id,
                                                author: reviewer.clone(),
                                                content: format!(
                                                    "⛔ 挑战拒绝（同一约束重复挑战）：复现实验已证修订可行（既往链 repro_passed=true，约束源：{}），本挑战约束与之重叠——该约束的挑战通道已关闭，按执行轨道继续（重派/专家阶梯）。若修订方向确有问题，请人工修订单据后重派（单据变化会重开挑战入口）。",
                                                    challenge_sources.join("、")
                                                ),
                                                parent_id: None,
                                                ctype: CommentType::Comment,
                                            })?;
                                            record_auto_decide(
                                                deps,
                                                issue_id,
                                                CHALLENGE_SPECIES_TWO_GATE,
                                                output.verdict.as_str(),
                                                serde_json::json!({
                                                    "round": round,
                                                    "type": block.challenge_type.as_str(),
                                                    "constraints": challenge_sources,
                                                }),
                                            );
                                            warn!(
                                                "[BoardReview] issue {issue_id} 物种二闸：复现已证可行 + 同一约束再挑战 → 通道关闭落执行轨道"
                                            );
                                            break 'species_gate;
                                        }
                                        // project 链数闸（挑战回路批 5 全局乒乓总量
                                        // 兜底）：本项目归属源单的累计终结链数达
                                        // max_chains_per_project = 挑战直接落人工
                                        // 诊断包停车，不再开新链。0 = 关；未挂项目的
                                        // 源单不受此闸约束。
                                        if cfg.challenge.max_chains_per_project > 0
                                            && issue.project_id.is_some()
                                        {
                                            let project_chains: Vec<_> = chain_ledger
                                                .all_chains()
                                                .into_iter()
                                                .filter(|c| c.is_terminal())
                                                .filter(|c| {
                                                    store
                                                        .get_issue(c.source_issue_id)
                                                        .ok()
                                                        .and_then(|i| i.project_id)
                                                        == issue.project_id
                                                })
                                                .collect();
                                            let project_terminal = project_chains.len();
                                            if project_terminal as u32
                                                >= cfg.challenge.max_chains_per_project
                                            {
                                                // 失败记忆族清账（不含总监轮次——
                                                // 前置裁决臂，见 BUG 2026-12-12）。
                                                clear_failure_ledgers(
                                                    &mut fail_streaks,
                                                    &deps.home,
                                                    issue_id,
                                                );
                                                let chain_summary = project_chains
                                                    .iter()
                                                    .map(|c| {
                                                        format!(
                                                            "- source=#{} seq={} state={} rounds={} constraints=[{}]",
                                                            c.source_issue_id,
                                                            c.seq,
                                                            c.state,
                                                            c.rounds,
                                                            if c.constraint_sources.is_empty() {
                                                                "—".to_string()
                                                            } else {
                                                                c.constraint_sources.join(", ")
                                                            }
                                                        )
                                                    })
                                                    .collect::<Vec<_>>()
                                                    .join("\n");
                                                // 项目级乒乓总量兜底：裁决类出口先总监
                                                // 后人工（停车出口接总监修复计划批 2）
                                                // ——逐单修订最终仍是用户主权，但「矛
                                                // 盾是否真不可解」是判断题，总监可先
                                                // 裁（出澄清/修订指令续转），穷尽才停
                                                // 车交人。诊断包（约束源/修订方向/链史）
                                                // 随 trigger 供总监裁决，随 arm hint
                                                // 落停车档案。
                                                let arm_spec =
                                                    nemesis_board::handoff::HandoffSpec {
                                                        stop_kind: "challenge_project_chain_limit",
                                                        suggested_action: "manual_check",
                                                        hint: format!(
                                                            "项目累计终结挑战链 {project_terminal} 条已达上限（{}）：项目级乒乓总量兜底，挑战不再开新链——逐单核查修订需求矛盾后重派/复评\n\n### 项目级诊断包\n- 本次受质疑约束源：{}\n- 本次修订方向：{}\n- 项目既有终结链：\n{chain_summary}",
                                                            cfg.challenge.max_chains_per_project,
                                                            challenge_sources.join("、"),
                                                            block.proposal,
                                                        ),
                                                        resume_entry: "issue.dispatch（修订后重派）/ review.retrigger（number=NB-x）复评".into(),
                                                        environment: last_dispatch_env(&dispatches),
                                                        attempted: vec![serde_json::json!({
                                                            "action": "challenge",
                                                            "result": format!(
                                                                "项目终结链 {project_terminal} >= 上限 {}",
                                                                cfg.challenge.max_chains_per_project
                                                            ),
                                                        })],
                                                    };
                                                // 中性事实评论前置（总监档案采集面 +
                                                // 人工可见事实基座）。
                                                let fact_comment = format!(
                                                    "{}⛔ 项目级挑战链数超限（需求矛盾不收敛）：本项目累计终结挑战链 {project_terminal} 条已达上限（{}），挑战不再开新链。\n\n### 项目级诊断包\n- 本次受质疑约束源：{}\n- 本次修订方向：{}\n- 项目既有终结链：\n{chain_summary}",
                                                    human_mention,
                                                    cfg.challenge.max_chains_per_project,
                                                    challenge_sources.join("、"),
                                                    block.proposal,
                                                );
                                                store.add_comment(NewComment {
                                                    issue_id,
                                                    author: reviewer.clone(),
                                                    content: fact_comment,
                                                    parent_id: None,
                                                    ctype: CommentType::Comment,
                                                })?;
                                                match adjudicate_or_park(
                                                    deps,
                                                    &issue,
                                                    late_loop.as_ref(),
                                                    &format!(
                                                        "项目级挑战链数超限（乒乓总量兜底）：终结链 {project_terminal}/上限 {}；本次受质疑约束源：{}；本次修订方向：{}；项目既有终结链：\n{}",
                                                        cfg.challenge.max_chains_per_project,
                                                        challenge_sources.join("、"),
                                                        block.proposal,
                                                        crate::board::review::amendment::clipped(&chain_summary, 600),
                                                    ),
                                                    &reviewer,
                                                    &human_mention,
                                                    Some(arm_spec),
                                                )
                                                .await
                                                {
                                                    AdjudicatedExit::RemedyDispatched {
                                                        attribution,
                                                        note,
                                                    } => {
                                                        record_auto_decide(
                                                            deps,
                                                            issue_id,
                                                            "director_dispatch",
                                                            output.verdict.as_str(),
                                                            serde_json::json!({
                                                                "round": round,
                                                                "trigger_arm": "challenge_project_chain_limit",
                                                                "type": block.challenge_type.as_str(),
                                                                "project_terminal_chains": project_terminal,
                                                                "attribution": attribution,
                                                                "note": note,
                                                            }),
                                                        );
                                                    }
                                                    AdjudicatedExit::Parked => {
                                                        // 穷尽停车补记原臂审计行。
                                                        record_auto_decide(
                                                            deps,
                                                            issue_id,
                                                            CHALLENGE_PROJECT_CHAIN_GATE,
                                                            output.verdict.as_str(),
                                                            serde_json::json!({
                                                                "round": round,
                                                                "type": block.challenge_type.as_str(),
                                                                "project_terminal_chains": project_terminal,
                                                                "max_chains_per_project": cfg.challenge.max_chains_per_project,
                                                            }),
                                                        );
                                                    }
                                                    AdjudicatedExit::PendingSelfheal => {}
                                                }
                                                warn!(
                                                    "[BoardReview] issue {issue_id} 项目链数超限（{project_terminal} 条）→ 总监前置"
                                                );
                                                return Ok(true);
                                            }
                                        }
                                        // 受理 → 修订单全链（挑战回路批 3）：挂起
                                        // 源单 + 建修订单 + 自动派发——停车体保留为
                                        // 建单失败时的正确降级（受理语义已成立：
                                        // 需求矛盾确认，重派无意义）。
                                        // 失败记忆族清账（中途分支，介于两次总监
                                        // 裁决之间——全量漏斗会把介入预算清零，
                                        // 见 BUG 2026-12-12）。
                                        clear_failure_ledgers(
                                            &mut fail_streaks,
                                            &deps.home,
                                            issue_id,
                                        );
                                        match crate::board::review::amendment::accept_and_create_amendment_order(deps, &issue, &block) {
                                        Ok(order_number) => {
                                            record_auto_decide(
                                                deps,
                                                issue_id,
                                                CHALLENGE_AMENDMENT_CREATED,
                                                output.verdict.as_str(),
                                                serde_json::json!({
                                                    "round": round,
                                                    "type": block.challenge_type.as_str(),
                                                    "proposal": block.proposal,
                                                    "order": order_number,
                                                }),
                                            );
                                            warn!(
                                                "[BoardReview] issue {issue_id} 需求级挑战受理 → 修订单 {order_number} 已建并派发"
                                            );
                                            return Ok(true);
                                        }
                                        Err(e) => {
                                            warn!(
                                                "[BoardReview] issue {issue_id} 修订单建单失败，回退停车形态：{e}"
                                            );
                                        }
                                    }
                                        // S 类挂起（终局收口 goal 批 1）：挑战已受理
                                        //（需求矛盾确认，重派无意义）但修订单建单
                                        // 失败——多为建单链路瞬态故障。恢复全自动：
                                        // 重放/复评重入评审 → 挑战重检 → 修订单重建
                                        // 重试。不落任何 auto_decide（结论态会把重放
                                        // 挡在门外=自愈死锁）；不写 handoff 档案。
                                        notify_selfheal_pending(
                                            deps,
                                            &issue,
                                            SelfhealPending {
                                                kind: "挑战已受理·修订单建单失败",
                                                hint: format!(
                                                    "执行方对需求级矛盾出示了可复现证据（修订方向：{}），\
                                                     受理成立但修订单建单失败。重放/复评自动重入：网关重启启动重放 / \
                                                     review.retrigger（number={}）→ 挑战重检 → 修订单重建",
                                                    block.proposal, issue.number
                                                ),
                                                mail_key: "board_upgrade",
                                            },
                                        );
                                        store.add_comment(NewComment {
                                            issue_id,
                                            author: reviewer.clone(),
                                            content: format!(
                                                "{}📋 挑战受理（修订方向：{}）：执行方对需求级矛盾出示了可复现证据，已停止自动重派。修订单建单暂未成功（多为建单链路瞬态故障）——本单已挂起自动处理，网关重启启动重放或 review.retrigger（number=NB-N）会自动重入挑战受理并重试建单，无需人工介入。",
                                                human_mention, block.proposal
                                            ),
                                            parent_id: None,
                                            ctype: CommentType::Comment,
                                        })?;
                                        warn!(
                                            "[BoardReview] issue {issue_id} 需求级挑战受理 → 修订单建单失败，挂起等自动重入（不停车等人）"
                                        );
                                        return Ok(true);
                                    } // 'species_gate：物种二 break 落此——跳过受理与 capability_gap 留痕，直接掉出挑战臂落执行轨道
                                }
                                if block.challenge_type
                                    == nemesis_board::ChallengeType::CapabilityGap
                                {
                                    // 标准有效性闸批 5：能力缺口挑战携带不可补
                                    // 宿主环境实证（ADMIN=NO / 防火墙 / 无 GPU
                                    // 等，context 闸 + 物理词表双重约束）= 补能
                                    // 力补不出环境条件——走宿主环境终局分流而非
                                    // 执行轨道空转（重派/专家阶梯/换人都换不来
                                    // 管理员权限）。
                                    let env_evidence = format!(
                                        "<CHALLENGE>\n{}",
                                        block
                                            .constraints
                                            .iter()
                                            .map(|c| c.evidence.as_str())
                                            .collect::<Vec<_>>()
                                            .join("\n")
                                    );
                                    if remediation::match_unfixable_host_env(&env_evidence)
                                        .is_some()
                                    {
                                        let blocked_label = format!(
                                            "挑战 capability_gap 携带不可补宿主环境实证（修订方向：{}）",
                                            amendment::clipped(&block.proposal, 120)
                                        );
                                        output.reasons.push(format!(
                                            "挑战受理 capability_gap（环境实证命中物理词表）：{blocked_label}——进入宿主环境分流（不落执行轨道空转）"
                                        ));
                                        return handle_env_blocked_flow(
                                            deps,
                                            &issue,
                                            &output,
                                            &reviewer,
                                            &human_mention,
                                            round,
                                            &env_evidence,
                                            &blocked_label,
                                            late_loop.as_ref(),
                                        )
                                        .await;
                                    }
                                    // capability_gap：受理留痕后 fall through——
                                    // 既有执行轨道（FAIL 重派/专家阶梯/熔断）继续
                                    // 处置，修订单回路永不从 capability_gap 建单
                                    //（防自报能力缺口砍需求）；物种二 break 被
                                    // 上方 guard 挡住不进本臂。
                                    store.add_comment(NewComment {
                                        issue_id,
                                        author: reviewer.clone(),
                                        content: format!(
                                            "📋 挑战受理（执行能力缺口）：{}——按执行轨道继续处置（重派/专家阶梯），不建修订单。",
                                            block.proposal
                                        ),
                                        parent_id: None,
                                        ctype: CommentType::Comment,
                                    })?;
                                    record_auto_decide(
                                        deps,
                                        issue_id,
                                        CHALLENGE_ACCEPTED,
                                        output.verdict.as_str(),
                                        serde_json::json!({
                                            "round": round,
                                            "type": block.challenge_type.as_str(),
                                            "proposal": block.proposal,
                                            "track": "exec",
                                        }),
                                    );
                                    warn!(
                                        "[BoardReview] issue {issue_id} 能力缺口挑战受理 → 执行轨道继续"
                                    );
                                }
                                if block.challenge_type
                                    == nemesis_board::ChallengeType::EnvImpossible
                                {
                                    // 标准有效性闸批 5：宿主环境不可补壁垒受理
                                    // 即终局分流（情况 A 自动修订 / 情况 B 停车），
                                    // 绝不落执行轨道空转重派——环境条件不是重派/
                                    // 专家阶梯能补的。证据 = 约束证据全文
                                    //（<CHALLENGE> 前缀 = context 闸声明形态）+
                                    // 修订方向（物理词匹配在 helper 内）。
                                    let env_evidence = format!(
                                        "<CHALLENGE>\n{}\n{}",
                                        block
                                            .constraints
                                            .iter()
                                            .map(|c| c.evidence.as_str())
                                            .collect::<Vec<_>>()
                                            .join("\n"),
                                        block.proposal
                                    );
                                    let blocked_label = format!(
                                        "挑战 env_impossible（宿主环境不可补壁垒；修订方向：{}）",
                                        amendment::clipped(&block.proposal, 120)
                                    );
                                    output.reasons.push(format!(
                                        "挑战受理 env_impossible：{blocked_label}——进入宿主环境分流"
                                    ));
                                    return handle_env_blocked_flow(
                                        deps,
                                        &issue,
                                        &output,
                                        &reviewer,
                                        &human_mention,
                                        round,
                                        &env_evidence,
                                        &blocked_label,
                                        late_loop.as_ref(),
                                    )
                                    .await;
                                }
                            }
                            reject => {
                                // 拒因评论（带 schema 指引）后 fall through
                                // 旧 marker 臂：证据不足/引用失效的挑战不受理，
                                // 但也不吞——worker 与人工都看得到拒因。
                                let (reason, detail) = match &reject {
                                    nemesis_board::IntakeVerdict::RejectNoEvidence(missing) => (
                                        "证据缺失",
                                        missing
                                            .iter()
                                            .map(|i| format!("#{}", i + 1))
                                            .collect::<Vec<_>>()
                                            .join("、"),
                                    ),
                                    nemesis_board::IntakeVerdict::RejectStale(items) => (
                                        "证据时效失效",
                                        items
                                            .iter()
                                            .map(|(i, w)| format!("#{}：{}", i + 1, w))
                                            .collect::<Vec<_>>()
                                            .join("\n"),
                                    ),
                                    nemesis_board::IntakeVerdict::Accept => unreachable!(),
                                };
                                // 弹回落板走 add_challenge_nudge（批 4：评论
                                // 照落 + 载荷行 upsert——dispatch 注入面读表
                                // 不再扫评论；评论只是人读镜像）。
                                store.add_challenge_nudge(NewComment {
                                    issue_id,
                                    author: reviewer.clone(),
                                    content: nemesis_board::render_challenge_reject_notice(
                                        u32::try_from(round + 1).unwrap_or(u32::MAX),
                                        reason,
                                        &detail,
                                    ),
                                    parent_id: None,
                                    ctype: CommentType::Comment,
                                })?;
                                record_auto_decide(
                                    deps,
                                    issue_id,
                                    CHALLENGE_REJECTED,
                                    output.verdict.as_str(),
                                    serde_json::json!({
                                        "round": round,
                                        "reason": reason,
                                        "detail": detail,
                                    }),
                                );
                                warn!(
                                    "[BoardReview] issue {issue_id} 挑战拒绝（{reason}）→ 弹回伴随重发修正版模板（marker 前缀 = 轮次绑定注入载体）+ fall through 既有处置"
                                );
                            }
                        }
                    }
                    nemesis_board::ChallengeIntake::Malformed(why) => {
                        // 格式弹回落板走 add_challenge_nudge（同上：载荷行 =
                        // dispatch 注入面，评论 = 人读镜像）。
                        store.add_challenge_nudge(NewComment {
                            issue_id,
                            author: reviewer.clone(),
                            content: nemesis_board::render_challenge_malformed_notice(
                                u32::try_from(round + 1).unwrap_or(u32::MAX),
                                &why,
                            ),
                            parent_id: None,
                            ctype: CommentType::Comment,
                        })?;
                        record_auto_decide(
                            deps,
                            issue_id,
                            CHALLENGE_REJECTED,
                            output.verdict.as_str(),
                            serde_json::json!({ "round": round, "reason": CHALLENGE_REJECT_REASON_MALFORMED, "detail": why }),
                        );
                        warn!(
                            "[BoardReview] issue {issue_id} 挑战块格式不合法 → 弹回伴随重发修正版模板（marker 前缀 = 轮次绑定注入载体）+ fall through 既有处置"
                        );
                    }
                    nemesis_board::ChallengeIntake::NoChallenge => {} // detect 只透出含块评论，防御性 no-op
                }
            }
            // worker 循环升级（优先于计数与 unlimited_mode）：worker
            // 自己声明同问题反复重派无解 → 不再重派直接转人工。worker 喊停
            // 是比失败签名计数更强的信号；unlimited 放大的是「系统侧重派
            // 次数不设限」，不是「无视执行方喊停」。
            let worker_loop_marker = detect_worker_loop_marker(
                store,
                issue_id,
                deps.identity.node_id(),
                // 轮次绑定：标记只认最新轮次锚（含）之后写入的评论——旧轮
                // 喊停已由重派/人工处置动作答复，历史标记不得阻塞新轮。
                // 锚 = max(最新派发, 最新恢复动作系统评论)（review_window_cut
                // 单点；NB-49 死循环根修二段：retrigger/续做不产生新派发行，
                // 处置锚不推进 = 重评永久命中旧声明）。
                review_window_cut(store, issue_id, &dispatches)?,
            )?;
            // 最后通牒闸（环境不可达验收自动裁决 2026-12-04 批 B）：worker
            // 声明无解但挑战出口从未被有效使用（从未提交挑战块 / 提交均因
            // 模板缺陷被格式弹回，且从未受理、通牒未发过）→ 不停车，改派最
            // 后一轮带挑战指令（通牒评论随重派轮次绑定注入任务文本）。喊停
            // 被尊重的前提是合法出口真实在场——模板 BUG 期出口形同虚设
            //（NB-50/53/59），知情坚持才转人工；通牒每单至多一次，二次声明
            // 照旧停车。challenge.enabled=false / 出口已用尽 = 照旧停车。
            let lastcall_eligible = worker_loop_marker.is_some()
                && challenge_disabled_marker.is_none()
                && cfg.challenge.enabled
                && challenge_exit_never_usable(store, issue_id, deps.identity.node_id())
                    .unwrap_or(false);
            if let Some(marker) = worker_loop_marker
                // 挑战回路关闭态：worker 的 <CHALLENGE> 块视同循环喊停
                //（声明文本已预提取——块不被静默吞掉）。
                .or(challenge_disabled_marker)
            {
                // 失败记忆族清账（不含总监轮次——本臂 else 分支走总监前置
                // 裁决，全量漏斗会把介入预算清零，见 BUG 2026-12-12）。
                clear_failure_ledgers(&mut fail_streaks, &deps.home, issue_id);
                if lastcall_eligible {
                    // 标准有效性闸批 5：声明已携带不可补宿主环境实证
                    //（REDISPATCH_LOOP 前缀过 context 闸 + 物理词表命中）
                    // → 不发最后通牒强逼多烧一轮（换人/换法补不出管理员权
                    // 限），直接进宿主环境终局分流。
                    let loop_evidence = format!("REDISPATCH_LOOP:{marker}");
                    if remediation::match_unfixable_host_env(&loop_evidence).is_some() {
                        let blocked_label =
                            format!("worker 循环声明携带不可补宿主环境实证（卡点：{marker}）");
                        output.reasons.push(format!(
                            "循环声明命中物理词表：{blocked_label}——跳过最后通牒，直接进宿主环境分流"
                        ));
                        return handle_env_blocked_flow(
                            deps,
                            &issue,
                            &output,
                            &reviewer,
                            &human_mention,
                            round,
                            &loop_evidence,
                            &blocked_label,
                            late_loop.as_ref(),
                        )
                        .await;
                    }
                    // 通牒落板走 add_challenge_nudge（载荷行 = dispatch 注入
                    // 面；通牒史闩 = CHALLENGE_LASTCALL 审计行，批 4 起评论
                    // 不再被机器消费）。
                    store.add_challenge_nudge(NewComment {
                        issue_id,
                        author: reviewer.clone(),
                        content: nemesis_board::render_lastcall_comment(
                            u32::try_from(round + 1).unwrap_or(u32::MAX),
                            Some(&marker),
                        ),
                        parent_id: None,
                        ctype: CommentType::Comment,
                    })?;
                    record_auto_decide(
                        deps,
                        issue_id,
                        CHALLENGE_LASTCALL,
                        output.verdict.as_str(),
                        serde_json::json!({
                            "round": round,
                            "reason": "worker_loop_marker",
                            "note": marker,
                        }),
                    );
                    warn!(
                        "[BoardReview] issue {issue_id} 循环声明但挑战出口从未有效使用 → 最后通牒轮（挑战指令随重派注入），本轮再声明才停车"
                    );
                    // fall through：不 return——签名计数已清零（通牒重置收敛
                    // 窗，下方熔断不致抢跑）；诱导边因本评论自带 marker 闩跳
                    // 过（通牒评论本身就是新鲜诱导）；FAIL 重派波照常发车。
                } else {
                    // worker 循环升级喊停（NB-32 线）：裁决类出口先总监后人工
                    //（停车出口接总监修复计划批 2）——「同一问题反复重派无
                    // 解」是判断题，总监读档案可出三要素指令定向续做（NB-32
                    // 实证：人工被拖进来干的正是这活），穷尽才按本臂语境落
                    // 档案亮人工牌。
                    let arm_spec = nemesis_board::handoff::HandoffSpec {
                        stop_kind: "worker_loop",
                        suggested_action: "manual_check",
                        hint: format!(
                            "worker 自报同一问题反复重派无解（卡点：{marker}）——执行方喊停是比失败计数更强的信号：换方法/换人/修需求书后再续"
                        ),
                        resume_entry: "issue.dispatch（换条件重派）/ review.retrigger（复评）"
                            .into(),
                        environment: last_dispatch_env(&dispatches),
                        attempted: vec![serde_json::json!({
                            "action": "redispatch",
                            "result": format!("worker 循环升级标记（卡点：{marker}）"),
                        })],
                    };
                    // 中性事实评论前置（总监档案采集面 + 人工可见事实基座）。
                    let fact_comment = format!(
                        "{}🛑 worker 循环升级：执行方在交付中声明同一问题反复重派无解（卡点：{marker}），已停止自动重派。",
                        human_mention
                    );
                    store.add_comment(NewComment {
                        issue_id,
                        author: reviewer.clone(),
                        content: fact_comment,
                        parent_id: None,
                        ctype: CommentType::Comment,
                    })?;
                    match adjudicate_or_park(
                        deps,
                        &issue,
                        late_loop.as_ref(),
                        &format!(
                            "worker 循环升级喊停：执行方声明同一问题反复重派无解（卡点：{marker}），第 {round} 轮——请读档案裁决卡点归因（执行/环境/需求）并给三要素续做指令或判不可达成"
                        ),
                        &reviewer,
                        &human_mention,
                        Some(arm_spec),
                    )
                    .await
                    {
                        AdjudicatedExit::RemedyDispatched { attribution, note } => {
                            record_auto_decide(
                                deps,
                                issue_id,
                                "director_dispatch",
                                output.verdict.as_str(),
                                serde_json::json!({
                                    "round": round,
                                    "trigger_arm": "worker_loop_marker",
                                    "note": marker,
                                    "attribution": attribution,
                                    "director_note": note,
                                }),
                            );
                        }
                        AdjudicatedExit::Parked => {
                            // 穷尽停车补记原臂审计行。
                            record_auto_decide(
                                deps,
                                issue_id,
                                "escalate_human",
                                output.verdict.as_str(),
                                serde_json::json!({
                                    "round": round,
                                    "reason": "worker_loop_marker",
                                    "note": marker,
                                }),
                            );
                        }
                        AdjudicatedExit::PendingSelfheal => {}
                    }
                    warn!("[BoardReview] issue {issue_id} worker 循环升级标记 → 总监前置");
                    return Ok(true);
                }
            }
            // 同因熔断（机制加固；A 签名带 verdict；优先于
            // unlimited_mode 与 P2A——unlimited 放大的是「重派次数不设限」，
            // 不是「无收敛重派授权」）：同一失败签名（{verdict}|{排序失败
            // 锚点集合}；无失败锚点 = {verdict}|no-anchors）连续 ≥3 次 →
            // 停止自动重派转人工。签名翻转已在账本内清零重计。
            let streak_signature =
                nemesis_board::fail_streak::failure_signature(&anchor_results, &output.verdict);
            let streak_outcome = fail_streaks.record_and_check(issue_id, &streak_signature);
            // A 熔断停车只裁 FAIL 族（同因失败无收敛）：UNSURE 恒定签名
            // 「unsure|no-anchors」在第 3 轮同样 Tripped——此前直接熔断
            // 停车，把 max_unsure=0（不限）/ >3 的显式配置静默截断成 3
            //（BUG-20261121-010）。UNSURE 的重派预算归下方 B 独立收敛闸
            // 独占裁决，此处放行不停车。
            let a_tripped = match streak_outcome {
                nemesis_board::fail_streak::StreakOutcome::Tripped(n)
                    if output.verdict != nemesis_board::ReviewVerdict::Unsure =>
                {
                    Some(n)
                }
                _ => None,
            };
            if let Some(n) = a_tripped {
                // （第 6 轮审计）：熔断裁决类出口先总监后人工（停车出口接
                // 总监修复计划批 2）——失败记忆族清账（fail_streak.rs 不变量
                // 「失败计数随处置窗口清零」）。曾漏清：熔断停车后人按
                // resume_entry 指引 review.retrigger 复评（retrigger 不清账），
                // 存量 count≥3 仍在账——人工修好后首轮同签名失败即刻再熔断，
                // 「人工处理后清零复评」的承诺在此路径落空，人工修复零重派
                // 预算。不含总监轮次（清了 = 介入预算每轮归零无限介入，
                // BUG 2026-12-12；轮次清零归穷尽收口单点）。
                clear_failure_ledgers(&mut fail_streaks, &deps.home, issue_id);
                // C：「无收敛重派」的破局是判断题，总监可出三要素指令定向
                // 返工，穷尽才按本臂语境落档案亮人工牌。总监指令=新方法
                // 新窗口，旧签名计数不该毒化；再熔断重计。
                let arm_spec = nemesis_board::handoff::HandoffSpec {
                    stop_kind: "fail_streak",
                    suggested_action: "manual_check",
                    hint: format!(
                        "同一失败签名「{streak_signature}」连续 {n} 轮未通过（无收敛重派）：人工核查交付/环境后复评或手动重派（清零计数）"
                    ),
                    resume_entry: "review.retrigger（number=NB-x，人工处理后清零复评）".into(),
                    environment: last_dispatch_env(&dispatches),
                    attempted: vec![serde_json::json!({
                        "action": "redispatch",
                        "result": format!("同因熔断：签名 {streak_signature} 连续 {n} 轮"),
                    })],
                };
                // 中性事实评论前置（总监档案采集面 + 人工可见事实基座）。
                let mut fact_comment = format!(
                    "{}⛔ 同因熔断：同一失败签名已连续 {n} 轮未通过（签名：{streak_signature}），已停止重派。\n",
                    human_mention
                );
                append_reasons_unless_gapped(&mut fact_comment, &output);
                store.add_comment(NewComment {
                    issue_id,
                    author: reviewer.clone(),
                    content: fact_comment,
                    parent_id: None,
                    ctype: CommentType::Comment,
                })?;
                match adjudicate_or_park(
                    deps,
                    &issue,
                    late_loop.as_ref(),
                    &format!(
                        "同因熔断：失败签名「{streak_signature}」连续 {n} 轮未通过（无收敛重派），第 {round} 轮——最新差距：{}",
                        crate::board::review::amendment::clipped(&render_reasons(&output.reasons), 500)
                    ),
                    &reviewer,
                    &human_mention,
                    Some(arm_spec),
                )
                .await
                {
                    AdjudicatedExit::RemedyDispatched { attribution, note } => {
                        record_auto_decide(
                            deps,
                            issue_id,
                            "director_dispatch",
                            output.verdict.as_str(),
                            serde_json::json!({
                                "round": round,
                                "trigger_arm": "fail_signature_streak",
                                "signature": streak_signature,
                                "streak": n,
                                "attribution": attribution,
                                "note": note,
                            }),
                        );
                    }
                    AdjudicatedExit::Parked => {
                        // 穷尽停车补记原臂审计行。
                        record_auto_decide(
                            deps,
                            issue_id,
                            "escalate_human",
                            output.verdict.as_str(),
                            serde_json::json!({
                                "round": round,
                                "reason": "fail_signature_streak",
                                "signature": streak_signature,
                                "streak": n,
                                "reasons": render_reasons(&output.reasons),
                            }),
                        );
                    }
                    AdjudicatedExit::PendingSelfheal => {}
                }
                warn!(
                    "[BoardReview] issue {issue_id} 同因熔断：签名「{streak_signature}」连续 {n} 轮 → 总监前置"
                );
                return Ok(true);
            }
            // 挑战诱导边沿（挑战回路计划批 2 + NB-30/NB-35 实录缺口补齐
            // 2026-12-03）：原形 = 同签名 FAIL 连续第 2 拍（熔断阈值 3 的
            // 前一拍）。实录缺口 = 签名换形（每轮差距形态不同——截图证据
            // → BLOCKED → 自decl 无解）永远凑不满同签名计数 → worker 拿
            // 不到挑战叉，最终走旧 REDISPATCH_LOOP 停车，修订回路全程未
            // 触达；以及 worker 无视诱导时无闩。现语义 = **每单至多一次，
            // 最早第 2 拍失败起（round>=1）无论签名形态都落**——sig-arm
            // 旧边沿（Continue(2) 最小只能在 round 1 成立）被 round>=1 完
            // 全包含；本拍之后的那次重派组装时由 dispatch 读走注入提示词。
            // 闩 = `challenge_nudge` 载荷行在场即已诱导（批4-5 评论去
            // IPC 化：此前扫评论 content 含 marker——通知文案成了机器契约；
            // 落板动作本就同步 upsert 载荷行，同一事实同一落点）。读失败
            // 容忍同旧。worker 无视重发只制造噪声，熔断臂（≥3）仍在上方
            // 先行 return 兜底；UNSURE 闸独立收敛不受影响。
            let already_induced = store
                .challenge_nudge_of(issue_id)
                .map(|n| n.is_some())
                .unwrap_or(false);
            if cfg.challenge.enabled
                && output.verdict == nemesis_board::review::ReviewVerdict::Fail
                && round >= 1
                && !already_induced
            {
                // 上次循环声明（有则带出供对照）：历史喊停都有参考价值，
                // 不受轮次绑定（None = 扫全量）。
                let last_declaration =
                    detect_worker_loop_marker(store, issue_id, deps.identity.node_id(), None)?;
                store.add_challenge_nudge(NewComment {
                    issue_id,
                    author: Actor::system("board-review"),
                    content: nemesis_board::render_nudge_comment(
                        u32::try_from(round + 1).unwrap_or(u32::MAX),
                        last_declaration.as_deref(),
                    ),
                    parent_id: None,
                    ctype: CommentType::System,
                })?;
                info!(
                    "[BoardReview] issue {issue_id} 失败第 {} 拍 → 落挑战诱导段（首次，每单至多一次）",
                    round + 1
                );
            }
            // B UNSURE 独立收敛闸（默认 2，0=不限）：UNSURE 恒签名
            // 「unsure|no-anchors」，默认 2 < 阈值 3 → 本闸先停；0=不限 /
            // >3 时 A 熔断的 UNSURE 放行臂落到这里，按 count 与阈值裁决
            //（BUG-20261121-010——0=不限合同不再被 A 第 3 轮截断）。语义：
            // 给一次 worker 自愈机会，超出即认定「只有人能解」（第 4 轮实证
            // ——已补齐全部证据仍 UNSURE，卡点超出无人环境能力）。复用
            // EscalateHuman 语义：清账 + 审计 + reasons 评论。
            if nemesis_board::fail_streak::unsure_gate_trips(
                &output.verdict,
                &streak_outcome,
                cfg.review.max_unsure_streak,
            ) {
                let n = match streak_outcome {
                    nemesis_board::fail_streak::StreakOutcome::Continue(n) => n,
                    // Tripped 可达（BUG-20261121-010）：max_unsure > 3 时
                    // A 熔断先到 3、UNSURE 已放行落本闸——count 语义同
                    // Continue，照常参与阈值比较。
                    nemesis_board::fail_streak::StreakOutcome::Tripped(n) => n,
                };
                let max_unsure = cfg.review.max_unsure_streak;
                // ── 接力确认分支（board.relay.enabled，默认关 = 下方现状停车
                // 字节不变）：同因 UNSURE 达闸不再直接停车——先派后继节点
                // 接力确认上游交付（D4/D5A/D8B/D9A），无后继走自继续阶梯
                // （D5 用户补充），自继续打满停车（D10）。真相源：
                // 2026-12-01_看板评审UNSURE根修与接力确认机制交付报告。
                // （target, is_self_relay, round）。
                let mut relay_plan: Option<(String, bool, usize)> = None;
                if cfg.relay.enabled {
                    let relay_rounds = store.list_relay_rounds(issue_id).unwrap_or_default();
                    let relay_comments = store.list_comments(issue_id).unwrap_or_default();
                    let self_count = count_consecutive_self_relay(&relay_rounds, &relay_comments);
                    match relay_branch(
                        pick_relay_target(deps, &issue, &dispatches),
                        self_count,
                        cfg.relay.self_relay_max,
                    ) {
                        RelayBranch::Exhausted => {
                            // D10 兜底：自继续打满——裁决类出口先总监后人工
                            //（停车出口接总监修复计划批 2）：换人验证与自愈已
                            // 穷尽是程序化梯子走完，总监读档案仍可裁决，穷尽
                            // 才按本臂语境落档案亮人工牌（stop_kind 诚实分型
                            // relay_exhausted 不变）。失败记忆族清账（不含总监
                            // 轮次——前置裁决臂，见 BUG 2026-12-12）。
                            clear_failure_ledgers(&mut fail_streaks, &deps.home, issue_id);
                            let arm_spec = nemesis_board::handoff::HandoffSpec {
                                stop_kind: "relay_exhausted",
                                suggested_action: "manual_check",
                                hint: format!(
                                    "接力确认自继续已打满（连续 {self_count} 轮自继续仍无法定案，上限 {}）——换人验证与自愈均已尝试，卡点只有人能解",
                                    cfg.relay.self_relay_max
                                ),
                                resume_entry: "review.retrigger（number=NB-x，人工处理后清零复评）"
                                    .into(),
                                environment: last_dispatch_env(&dispatches),
                                attempted: vec![serde_json::json!({
                                    "action": "relay",
                                    "result": format!(
                                        "无可换后继，原 worker 自继续 {self_count} 轮（上限 {}）",
                                        cfg.relay.self_relay_max
                                    ),
                                })],
                            };
                            // 中性事实评论前置（总监档案采集面 + 人工可见事实基座）。
                            let mut fact_comment = format!(
                                "{}🤝 接力确认自继续已打满：无可换后继，原 worker 已连续 {self_count} 轮带前轮基础自继续仍无法定案（上限 {}），已停止自动接力。\n",
                                human_mention, cfg.relay.self_relay_max
                            );
                            append_reasons_unless_gapped(&mut fact_comment, &output);
                            store.add_comment(NewComment {
                                issue_id,
                                author: reviewer.clone(),
                                content: fact_comment,
                                parent_id: None,
                                ctype: CommentType::Comment,
                            })?;
                            match adjudicate_or_park(
                                deps,
                                &issue,
                                late_loop.as_ref(),
                                &format!(
                                    "接力确认自继续打满：连续 {self_count} 轮自继续仍无法定案（上限 {}，UNSURE 阈 {max_unsure}），第 {n} 轮——换人验证与自愈均已穷尽，请读档案裁决验收僵局归因",
                                    cfg.relay.self_relay_max
                                ),
                                &reviewer,
                                &human_mention,
                                Some(arm_spec),
                            )
                            .await
                            {
                                AdjudicatedExit::RemedyDispatched { attribution, note } => {
                                    record_auto_decide(
                                        deps,
                                        issue_id,
                                        "director_dispatch",
                                        output.verdict.as_str(),
                                        serde_json::json!({
                                            "round": n,
                                            "trigger_arm": "relay_exhausted",
                                            "self_relay_count": self_count,
                                            "attribution": attribution,
                                            "note": note,
                                        }),
                                    );
                                }
                                AdjudicatedExit::Parked => {
                                    // 穷尽停车补记原臂审计行。
                                    record_auto_decide(
                                        deps,
                                        issue_id,
                                        "escalate_human",
                                        output.verdict.as_str(),
                                        serde_json::json!({
                                            "round": n,
                                            "reason": "relay_exhausted",
                                            "self_relay_count": self_count,
                                            "threshold": max_unsure,
                                            "reasons": render_reasons(&output.reasons),
                                        }),
                                    );
                                }
                                AdjudicatedExit::PendingSelfheal => {}
                            }
                            warn!(
                                "[BoardReview] issue {issue_id} 接力自继续打满（{self_count} 轮，上限 {}）→ 总监前置",
                                cfg.relay.self_relay_max
                            );
                            return Ok(true);
                        }
                        RelayBranch::Successor(target) => relay_plan = Some((target, false, 0)),
                        RelayBranch::SelfRelay { round } => {
                            // 自继续目标 = 尾派发 worker（本地词 / 集群节点名，
                            // dispatch_issue_core 入口档位闸兼容两形态）。
                            let target = dispatches
                                .last()
                                .map(|d| d.worker_id.clone())
                                .unwrap_or_else(|| "self".to_string());
                            relay_plan = Some((target, true, round));
                        }
                    }
                }
                // estop 保险丝检查点（接力已定目标时）：接力也是派发，急停中
                // 不发车（release 后复评恢复；与 FAIL 重派臂同纪律）。
                if relay_plan.is_some() && estop_fuse_engaged(deps, issue_id, ParkedKind::Issue) {
                    return Ok(false);
                }
                // 预算保险丝（发车前）：接力计入既有派发预算——超限不走接力，
                // 落回下方现状停车（单一预算停车实现）；unlimited WARN 继续
                // （保险丝非护栏边界一致）。
                if relay_plan.is_some()
                    && let Some(breach) = budget_breach(deps, &issue, &cfg)
                {
                    if unlimited {
                        if unlimited_budget_warn_should_emit(&deps.home, issue_id) {
                            warn!(
                                "[BoardReview] issue {issue_id} 预算超限（unlimited_mode 仅告警，接力继续；同单不重复告警）：{breach}"
                            );
                        }
                    } else {
                        warn!(
                            "[BoardReview] issue {issue_id} 接力发车前预算超限，落回停车：{breach}"
                        );
                        relay_plan = None;
                    }
                }
                if let Some((target, is_self, round)) = relay_plan.take() {
                    // 组接力交接包（D7A）：上游交付 + 评审意见 + 缺口三分类 +
                    // 形态注记 + 三值处置契约。随 review_feedback 通道下发。
                    let last_worker = dispatches
                        .last()
                        .map(|d| d.worker_id.clone())
                        .unwrap_or_else(|| "self".to_string());
                    // 上游交付 = 主提取产物 worker_report（BUG-20261203-016）：
                    // verdict 即基于它做出，接力包携带同一文本保证包内自洽。
                    // 旧重扫（author==last_worker 一道闸）在混源形态
                    //（worker_id==本节点 id==评审者署名）会被晚于交付的评审
                    // 者意见评论顶掉——评审者停车文案冒充上游交付。
                    let delivery_report = worker_report;
                    let form_note = render_execution_form_note(effective_execution(
                        issue.execution,
                        issue
                            .project_id
                            .and_then(|pid| store.get_project(pid).ok())
                            .map(|p| p.execution),
                    ));
                    let anchor_lines = if anchor_results.is_empty() {
                        None
                    } else {
                        // UNSURE 达闸时锚点可能已跑过（PASS 但语义评审无法定案
                        // / 单无锚点）——包里带真实核验结果，失实注记会让接力
                        // worker 低估上游证据。
                        Some(nemesis_board::render_anchor_summary(&anchor_results))
                    };
                    let package = build_relay_package(&RelayPackageInput {
                        issue_number: &issue.number,
                        upstream_worker: &last_worker,
                        delivery_report: &delivery_report,
                        review_reasons: &render_reasons(&output.reasons),
                        review_gap: &output.gap,
                        review_unknowns: &output.unknowns,
                        anchor_lines: anchor_lines.as_deref(),
                        form_note: form_note.as_deref(),
                    });
                    let dispatch_result = {
                        let backend = nemesis_web::handlers::board::resolve_remote_backend(
                            &target,
                            Some(&deps.cluster),
                            store,
                        );
                        nemesis_workflow_core::dispatch::dispatch_issue_core(
                            store,
                            backend,
                            issue_id,
                            &target,
                            &reviewer,
                            Some(&package),
                        )
                    };
                    match dispatch_result {
                        Ok(_) => {
                            // 失败记忆族清账（接力开轮=新处置窗口，旧失败计数
                            // 不带进新轮；不含总监轮次——本通路后续还有裁决
                            // 出口，全量漏斗会把介入预算清零，见 BUG 2026-12-12）。
                            clear_failure_ledgers(&mut fail_streaks, &deps.home, issue_id);
                            // 开轮（批 4 评论去 IPC 化：生命周期事实落
                            // `relay_round` 表，行 + 人读镜像评论同一事务；自
                            // 继续轮 target = 上游 worker 本人，旧 marker 行
                            // 不再被机器消费）。
                            store.open_relay_round(
                                &nemesis_board::NewRelayRound {
                                    issue_id,
                                    form: if is_self {
                                        nemesis_board::RelayForm::SelfRelay
                                    } else {
                                        nemesis_board::RelayForm::Handoff
                                    },
                                    upstream: last_worker.clone(),
                                    target: if is_self {
                                        last_worker.clone()
                                    } else {
                                        target.clone()
                                    },
                                    self_round: if is_self {
                                        u32::try_from(round).unwrap_or(u32::MAX)
                                    } else {
                                        0
                                    },
                                },
                                NewComment {
                                    issue_id,
                                    author: Actor::system("board-review"),
                                    content: if is_self {
                                        format!(
                                            "🔀 同因 UNSURE 连续 {n} 轮无法定案 → 无可换后继，原 worker 带前轮基础自继续（#{round}/{}；上游 {last_worker}）",
                                            cfg.relay.self_relay_max
                                        )
                                    } else {
                                        format!(
                                            "🔀 同因 UNSURE 连续 {n} 轮无法定案 → 接力确认派发 → {target}（上游 {last_worker}）"
                                        )
                                    },
                                    parent_id: None,
                                    ctype: CommentType::System,
                                },
                            )?;
                            record_auto_decide(
                                deps,
                                issue_id,
                                relay::DECISION_RELAY_DISPATCH,
                                output.verdict.as_str(),
                                serde_json::json!({
                                    "round": n,
                                    "target": target,
                                    "self_relay": is_self,
                                    "upstream": last_worker,
                                    "threshold": max_unsure,
                                }),
                            );
                            warn!(
                                "[BoardReview] issue {issue_id} UNSURE 连续 {n} 轮（阈值 {max_unsure}）→ 接力确认派发 → {target}（{}）",
                                if is_self { "自继续" } else { "换人接力" }
                            );
                            return Ok(true);
                        }
                        Err(e) => {
                            // Err 三分诊（单实现）：estop 中途拉闸 →
                            // 尊重冻结；竞态在途 → 让位；其余 ⛔ 转人工。
                            match triage_dispatch_err(deps, issue_id, "接力派发", &e) {
                                DispatchErrTriage::EstopFrozen => return Ok(false),
                                DispatchErrTriage::RaceYield => return Ok(true),
                                DispatchErrTriage::RealFailure => {
                                    // 转人工清账（非重派终态，同停车臂纪律）。
                                    clear_issue_ledgers(&mut fail_streaks, &deps.home, issue_id);
                                    let msg =
                                        format!("⛔ 接力确认派发失败：{e}（请人工派发或处置）");
                                    store.add_comment(NewComment {
                                        issue_id,
                                        author: Actor::system("board-review"),
                                        content: msg,
                                        parent_id: None,
                                        ctype: CommentType::System,
                                    })?;
                                    record_auto_decide(
                                        deps,
                                        issue_id,
                                        "escalate_human",
                                        output.verdict.as_str(),
                                        serde_json::json!({
                                            "round": n,
                                            "stop_kind": "relay_dispatch_failed",
                                            "error": e,
                                        }),
                                    );
                                    warn!("[BoardReview] issue {issue_id} 接力派发失败：{e}");
                                    return Ok(true);
                                }
                            }
                        }
                    }
                }
                // 失败记忆族清账（不含总监轮次——前置裁决臂，见 BUG 2026-12-12）。
                clear_failure_ledgers(&mut fail_streaks, &deps.home, issue_id);
                // 裁决类出口先总监后人工（停车出口接总监修复计划批 2）：
                // 已补齐全部证据仍不能客观判定是判断题僵局，总监可裁决验收
                // 僵局归因并出三要素指令，穷尽才按本臂语境落档案亮人工牌。
                // 清账保留：总监指令 = 新方法新窗口，旧 UNSURE 计数不该毒化
                // 重派后的复评；再达闸重计。
                let arm_spec = nemesis_board::handoff::HandoffSpec {
                    stop_kind: "unsure_streak",
                    suggested_action: "manual_check",
                    hint: format!(
                        "连续 {n} 轮验收无法定案（UNSURE 达闸 {max_unsure}）——已补齐全部证据仍不能客观判定，卡点超出无人环境能力，只有人能解"
                    ),
                    resume_entry: "review.retrigger（number=NB-x，人工处理后清零复评）".into(),
                    environment: last_dispatch_env(&dispatches),
                    attempted: vec![serde_json::json!({
                        "action": "redispatch",
                        "result": format!("UNSURE 连续 {n} 轮（阈值 {max_unsure}）"),
                    })],
                };
                // 中性事实评论前置（总监档案采集面 + 人工可见事实基座）。
                let mut fact_comment = format!(
                    "{}🤷 连续 {n} 轮验收无法定案（UNSURE，达到 board.review.max_unsure_streak={max_unsure}），已停止自动重派。\n",
                    human_mention
                );
                append_reasons_unless_gapped(&mut fact_comment, &output);
                store.add_comment(NewComment {
                    issue_id,
                    author: reviewer.clone(),
                    content: fact_comment,
                    parent_id: None,
                    ctype: CommentType::Comment,
                })?;
                match adjudicate_or_park(
                    deps,
                    &issue,
                    late_loop.as_ref(),
                    &format!(
                        "UNSURE 连续 {n} 轮验收无法定案（达闸 {max_unsure}），第 {round} 轮——已补齐全部证据仍不能客观判定，请读档案裁决验收僵局归因（证据/判据/交付）。\n\n### 评审存疑原因\n{}",
                        crate::board::review::amendment::clipped(&render_reasons(&output.reasons), 500)
                    ),
                    &reviewer,
                    &human_mention,
                    Some(arm_spec),
                )
                .await
                {
                    AdjudicatedExit::RemedyDispatched { attribution, note } => {
                        record_auto_decide(
                            deps,
                            issue_id,
                            "director_dispatch",
                            output.verdict.as_str(),
                            serde_json::json!({
                                "round": round,
                                "trigger_arm": "unsure_streak",
                                "signature": streak_signature,
                                "streak": n,
                                "threshold": max_unsure,
                                "attribution": attribution,
                                "note": note,
                            }),
                        );
                    }
                    AdjudicatedExit::Parked => {
                        // 穷尽停车补记原臂审计行。
                        record_auto_decide(
                            deps,
                            issue_id,
                            "escalate_human",
                            output.verdict.as_str(),
                            serde_json::json!({
                                "round": round,
                                "reason": "unsure_streak",
                                "signature": streak_signature,
                                "streak": n,
                                "threshold": max_unsure,
                                "reasons": render_reasons(&output.reasons),
                            }),
                        );
                    }
                    AdjudicatedExit::PendingSelfheal => {}
                }
                warn!(
                    "[BoardReview] issue {issue_id} UNSURE 连续 {n} 轮（阈值 {max_unsure}）→ 总监前置"
                );
                return Ok(true);
            }

            // P2A 能力类失败保护（根修；② b 泛化
            // 为分类→重派策略映射）：分类存在时映射表优先于纯预算逻辑。
            // Freeze（副作用不明）无论目标是否已换、unlimited 与否一律冻结
            // 转人工（unlimited 放大的是重派次数，不是副作用知情权——
            // token_budget 专用闸同语义先例）；CapabilitySwitch /
            // SwitchNode 仅在目标未换时加闸（换节点 = 新环境/新 mandate，
            // 重放可能成）；TransientRetry 与无分类走现状预算逻辑（兼容
            // 不变）。目标预判放在 ❌ 评论/审计之前（pick 纯读无副作用）；
            // 通过闸后走正常重派（启发式护栏，非正确性不变量）。
            let preview_target = pick_redispatch_target(deps, &issue, &dispatches).ok();
            let target_switched = preview_target.as_ref().is_some_and(|c| c.is_switch());
            let latest_fc = resolve_latest_fail_class(&dispatches, &comments);
            let frozen = latest_fc.filter(|fc| redispatch_policy(fc) == FailClassPolicy::Freeze);
            if let Some(fc) = frozen {
                clear_issue_ledgers(&mut fail_streaks, &deps.home, issue_id);
                // U-A：停车现场落盘。
                let handoff_note = park_with_handoff(
                    deps,
                    &issue.number,
                    issue_id,
                    nemesis_board::handoff::HandoffSpec {
                        stop_kind: "fail_class_freeze",
                        suggested_action: "manual_check",
                        hint: format!(
                            "失败分类（fail_class: {fc}）语义为副作用后果不明——自动重派无法评估影响范围，已冻结：人工检查处置后重派"
                        ),
                        resume_entry: "issue.dispatch（人工处置后重派）/ review.retrigger（复评）"
                            .into(),
                        environment: last_dispatch_env(&dispatches),
                        attempted: vec![serde_json::json!({
                            "action": "redispatch",
                            "result": format!("冻结类失败 {fc}（副作用不明不自动重派）"),
                        })],
                    },
                );
                let comment = format!(
                    "{}🧯 失败冻结保护（fail_class: {fc}）：该失败分类的副作用后果不明，自动重派可能扩大影响，已停止自动重派，请人工检查处置。\n\n{}{handoff_note}",
                    human_mention,
                    capability_fail_hint(fc)
                );
                store.add_comment(NewComment {
                    issue_id,
                    author: reviewer.clone(),
                    content: comment,
                    parent_id: None,
                    ctype: CommentType::Comment,
                })?;
                record_auto_decide(
                    deps,
                    issue_id,
                    "escalate_human",
                    output.verdict.as_str(),
                    serde_json::json!({
                        "round": round,
                        "fail_class": fc,
                        "reason": "fail_class_freeze",
                        "reasons": render_reasons(&output.reasons),
                    }),
                );
                warn!(
                    "[BoardReview] issue {issue_id} 冻结类失败（{fc}）→ 转人工不重派（副作用不明）"
                );
                return Ok(true);
            }
            let capability_fail = (!target_switched)
                .then_some(latest_fc)
                .flatten()
                .filter(|fc| {
                    matches!(
                        redispatch_policy(fc),
                        FailClassPolicy::CapabilitySwitch | FailClassPolicy::SwitchNode
                    )
                });
            if let Some(fc) = capability_fail {
                if unlimited {
                    let note = format!(
                        "⚠ 能力类失败（fail_class: {fc}）且重派目标未换——同节点重放大概率原样复现（unlimited_mode 仅告警继续，estop 可随时止血）"
                    );
                    let _ = post_review_comment(store, issue_id, deps.identity.node_id(), &note);
                    warn!(
                        "[BoardReview] issue {issue_id} 能力类失败（{fc}）+ 同目标重派（unlimited_mode 告警继续）"
                    );
                } else {
                    // 失败记忆族清账（fail_streak.rs 不变量「失败计数随处置
                    // 窗口清零」，与 token_budget/worker_loop/熔断/UNSURE/
                    // Freeze 臂同纪律）：不清则计数跨人工干预轮累积。总监
                    // 指令 = 换方法新窗口，旧失败计数不该毒化处置后的复评；
                    // 再达闸重计。不含总监轮次（清了 = 介入预算每轮归零无限
                    // 介入，见 BUG 2026-12-12）。
                    clear_failure_ledgers(&mut fail_streaks, &deps.home, issue_id);
                    // 裁决类出口先总监后人工（停车出口接总监修复计划批 5）：
                    // 能力类失败 + 无可换节点 = 资源/配置判断题（模型档位、
                    // 环境依赖、任务拆法），总监可裁决归因并出三要素指令，
                    // 穷尽才按本臂语境落档案亮人工牌（换节点命中臂不进此路
                    // ——gate 已放行走正常换节点重派）。
                    let arm_spec = nemesis_board::handoff::HandoffSpec {
                        stop_kind: "capability_fail",
                        suggested_action: "redispatch",
                        hint: format!(
                            "能力类失败（fail_class: {fc}）且重派目标未换——同模型同环境大概率原样复现：换节点/换模型档位后重派"
                        ),
                        resume_entry: "issue.dispatch（换节点）/ 调整模型后 review.retrigger"
                            .into(),
                        environment: last_dispatch_env(&dispatches),
                        attempted: vec![serde_json::json!({
                            "action": "redispatch",
                            "result": format!("能力类失败 {fc} + 同目标预判"),
                        })],
                    };
                    // 中性事实评论前置（批 3 评论契约：总监档案采集面与人工
                    // 可见事实基座共用；「请人工裁决」ask 由 🎩 终局评论承载）。
                    let fact_comment = format!(
                        "{}🤖 能力类失败保护（fail_class: {fc}）：worker 在同一节点反复以相同方式失败，自动重派同节点大概率原样复现，已停止自动重派。\n\n{}",
                        human_mention,
                        capability_fail_hint(fc)
                    );
                    store.add_comment(NewComment {
                        issue_id,
                        author: reviewer.clone(),
                        content: fact_comment,
                        parent_id: None,
                        ctype: CommentType::Comment,
                    })?;
                    match adjudicate_or_park(
                        deps,
                        &issue,
                        late_loop.as_ref(),
                        &format!(
                            "能力类失败（fail_class: {fc}）且重派目标未换（候选池无可换节点），第 {round} 轮——同模型同环境重放大概率原样复现，请读档案裁决资源/配置归因（模型档位/环境依赖/任务拆法）并给三要素指令。\n\n### 失败分类提示\n{}",
                            capability_fail_hint(fc)
                        ),
                        &reviewer,
                        &human_mention,
                        Some(arm_spec),
                    )
                    .await
                    {
                        AdjudicatedExit::RemedyDispatched { attribution, note } => {
                            record_auto_decide(
                                deps,
                                issue_id,
                                "director_dispatch",
                                output.verdict.as_str(),
                                serde_json::json!({
                                    "round": round,
                                    "trigger_arm": "capability_fail",
                                    "fail_class": fc,
                                    "reason": "capability_fail_same_target",
                                    "attribution": attribution,
                                    "note": note,
                                }),
                            );
                        }
                        AdjudicatedExit::Parked => {
                            // 穷尽停车补记原臂审计行（最新行 = 原臂语义，
                            // 重放守卫/循环升级防抖按最新行读）。
                            record_auto_decide(
                                deps,
                                issue_id,
                                "escalate_human",
                                output.verdict.as_str(),
                                serde_json::json!({
                                    "round": round,
                                    "fail_class": fc,
                                    "reason": "capability_fail_same_target",
                                    "reasons": render_reasons(&output.reasons),
                                }),
                            );
                        }
                        AdjudicatedExit::PendingSelfheal => {}
                    }
                    info!(
                        "[BoardReview] issue {issue_id} 能力类失败（{fc}）+ 同目标 → 总监前置（穷尽才亮人工牌）"
                    );
                    return Ok(true);
                }
            }
            // UNSURE（无限模式）无 gap——给诚实占位意见，重派 prompt 不空转。
            // c §③：带逐条判定时渲染条目清单（worker 知道具体哪条
            // 没过、缺什么证据）；旧格式/无条目回落 gap 原文（行为不变）。
            // 缺口清账：上一轮清单里未声明闭合的条目结转 + 本轮新增条目
            // 一起重新编号（parse/render 互逆，下轮评审从评论解析回清单）。
            let gap = nemesis_board::render_gap_with_ledger(&output, &prior_gaps);
            let gap = if gap.is_empty() {
                "验收 agent 无法定案（UNSURE）。请对照验收标准逐条自查，补充客观证据后重新汇报。"
                    .to_string()
            } else {
                gap
            };
            let next_round = round + 1;
            let budget_display = if unlimited {
                "∞".to_string()
            } else {
                cfg.max_redispatch.to_string()
            };
            // 返工证据段（技术总监机制计划批 1，数据流铁律）：锚点客观
            // 检查结果全量随单下发——worker 同看到结果与证据，不指望
            // LLM 转述。无锚点单 = 空串（评论不添空段）。
            let rework_evidence = nemesis_board::render_rework_evidence_section(&anchor_results);
            let comment_content = format!(
                "❌ agent 验收未通过（第 {next_round}/{budget_display} 次重派）\n\n## 差距\n{gap}\n{}{rework_evidence}",
                render_reasons(&output.reasons)
            );
            store.add_comment(NewComment {
                issue_id,
                author: reviewer.clone(),
                content: comment_content.clone(),
                parent_id: None,
                ctype: CommentType::Comment,
            })?;
            // 批4-1 结构化落列（评论去 IPC 化）：评审 ❌ 臂在当前轮派发行
            // （dispatches.last() = 本轮被评审的派发）落 gap_kind（disposition
            // 归一分类词）+ gaps_json（结转后清单 serde JSON）——列与评论
            // 人读镜像同源（同一份评论 parse 回清单），下轮评审列优先、
            // 评论 parse 回落（旧单据中途升级零迁移过渡）。只有评审节点
            // 写 gaps_json 列（防伪造语义天然成立——worker 写回面只管
            // fail_class 列，两写入面 COALESCE 分列互不覆盖）。落列失败
            // 不炸评审（评论镜像仍在）。
            if let Some(d) = dispatches.last() {
                let gap_kind = nemesis_board::disposition::classify_review_gap(&output)
                    .map(|k| k.as_str().to_string());
                let gaps_json =
                    serde_json::to_string(&nemesis_board::parse_gap_ledger(&comment_content)).ok();
                if let Err(e) = store.set_dispatch_outcome(
                    &d.task_id,
                    None,
                    gap_kind.as_deref(),
                    gaps_json.as_deref(),
                ) {
                    warn!(
                        "[BoardReview] issue {issue_id} 评审结构化列写入失败 (task_id={}): {e}",
                        d.task_id
                    );
                }
            }
            // 审计时序（BUG-20261113-125 回归锁）：此处**不落**「redispatch」
            // 决策审计——记录只在下方实际派发成功后落（带 target）。此前
            // （merge 3b1ce444 冲突消解把 510839fb 已删的发车前记录带回）
            // 在 estop 停车/预算停车/目标决策失败/派发失败的轮次都被记成
            // 已重派——审计假象，且重启后重放守卫（review_already_concluded）
            // 误判已定案跳过重放，单据卡死 in_review 无自愈。
            // 停滞可观测（配套，复审补充）：连续重派且差距文本与上一轮
            // 完全相同 → WARN 告警（只告警不停流程，人可观测不干预）。
            // （第 6 轮审计）：comments 是评审入口快照（761
            // 行），本轮刚落的差距评论**不在**里面——曾 skip(1) 想跳「刚落
            // 的本轮评论」，实际跳掉的是上一轮的差距评论（本该比对的对象）
            // 停滞告警晚一轮触发（同差距要连续 3 轮才响）甚至 2 轮即收敛
            // 时永不触发。c §③：比对文本 = 渲染后差距（条目清单轮次间
            // 同构可比；旧格式一轮过渡后回落 gap 原文，语义不变）。
            if unlimited && round >= 2 && !gap.is_empty() {
                let stale = comments
                    .iter()
                    .rev()
                    .find(|c| c.ctype == CommentType::Comment && c.content.contains("## 差距"))
                    .is_some_and(|c| c.content.contains(gap.as_str()));
                if stale {
                    warn!(
                        "[BoardReview] issue {issue_id} 停滞嫌疑：第 {next_round} 轮重派差距与上轮相同（unlimited_mode 仅告警不停，estop 可随时止血）"
                    );
                }
            }
            // 批一②（无人值守加固）：unlimited FAIL 重派第 5 轮起每轮
            // WARN。到达此点 = 五道停车闸（token_budget / worker_loop /
            // 同因熔断 / UNSURE / Freeze）全部未命中——签名逐轮翻转的
            // FAIL 正是熔断账本的唯一漏网形态（翻转在账本内清零重计）。
            // 纯可观测不停流程：estop 可随时止血，预算配置是正解（批一①
            // 启动 WARN 已提示）。
            if unlimited && output.verdict == nemesis_board::ReviewVerdict::Fail && round >= 5 {
                warn!(
                    "[BoardReview] issue {issue_id} unlimited_mode 已第 {next_round} 轮 FAIL 重派且无任何停车闸命中（签名可能逐轮翻转绕过同因熔断）：建议核查 board.budget.* 或人工介入；estop 可随时止血"
                );
            }
            // 换节点重派：同一 worker 连续 ≥2 次派发仍 FAIL → 换历史
            // 未用过的次优匹配节点；否则维持同 worker（会话上下文延续）。
            // estop 保险丝检查点 ③：发车前最后一闸（评审 LLM 期间触发急停
            // 的在途轮次在此截断），停车等释放。
            if estop_fuse_engaged(deps, issue_id, ParkedKind::Issue) {
                return Ok(false);
            }
            // 预算保险丝（发车前）：三维任一超限 → 停自动重派转人工；
            // unlimited_mode 降级为 WARN 继续（保险丝非护栏的边界一致）。
            if let Some(breach) = budget_breach(deps, &issue, &cfg) {
                if unlimited {
                    if unlimited_budget_warn_should_emit(&deps.home, issue_id) {
                        warn!(
                            "[BoardReview] issue {issue_id} 预算超限（unlimited_mode 仅告警继续；同单不重复告警）：{breach}"
                        );
                    }
                } else {
                    // 转人工清账（非重派终态，同上方各臂纪律：调大预算后
                    // review.retrigger 复评不被旧计数推到误熔断）。
                    clear_issue_ledgers(&mut fail_streaks, &deps.home, issue_id);
                    // U-A：停车现场落盘。
                    let handoff_note = park_with_handoff(
                        deps,
                        &issue.number,
                        issue_id,
                        nemesis_board::handoff::HandoffSpec {
                            stop_kind: "budget",
                            suggested_action: "manual_check",
                            hint: format!(
                                "自动重派预算超限（{breach}）：调大 board.budget.*（0=关该维）后复评"
                            ),
                            resume_entry: "review.retrigger（number=NB-x，调预算后复评）".into(),
                            environment: last_dispatch_env(&dispatches),
                            attempted: vec![serde_json::json!({
                                "action": "redispatch",
                                "result": format!("预算超限：{breach}"),
                            })],
                        },
                    );
                    let msg = format!(
                        "{}🛑 自动重派预算超限，停止自动重派，请人工裁决。\n\n超限项：{breach}{handoff_note}",
                        human_mention
                    );
                    post_review_comment(store, issue_id, deps.identity.node_id(), &msg)?;
                    // 决策审计（重构）：预算超限转人工是终局决策，
                    // 落 escalate_human 记录——重放守卫（review_already_
                    // concluded）据此判「已定案」不再重放（否则每次重启都把
                    // 本单重评审一遍再停一次车，🛑 评论跨重启刷屏）。
                    record_auto_decide(
                        deps,
                        issue_id,
                        "escalate_human",
                        output.verdict.as_str(),
                        serde_json::json!({
                            "round": next_round,
                            "stop_kind": "budget",
                            "breach": breach,
                        }),
                    );
                    info!("[BoardReview] issue {issue_id} 预算超限 → 停止重派转人工（{breach}）");
                    // 邮件通知（B3 消费点②，计划 §6）：预算熔断停车 → 通知
                    // （config.mail.json notify.on 含 "board_budget" 才发；
                    // 尽力而为——停车主流程不被邮件阻塞，静态槽未安装 =
                    // 静默 no-op）。
                    crate::mail::mail_notify::try_notify(
                        "board_budget",
                        "🛑 NemesisBot 看板预算熔断",
                        &format!(
                            "看板单 {} 自动重派预算超限，已停止自动重派转人工。\n\n超限项：{breach}{handoff_note}",
                            issue.number
                        ),
                    );
                    return Ok(true);
                }
            }
            let target = if force_switch_worker {
                // dev_blocked 路由（技术总监机制计划批 1）：强制换方法/换人
                // ——排除原 worker（加权链同源；候选已过换人池过滤）。
                let last = dispatches
                    .last()
                    .map(|d| d.worker_id.clone())
                    .unwrap_or_default();
                match pick_sweep_switch_target(deps, &issue, &last) {
                    Some(t) => {
                        let _ = post_review_comment(
                            store,
                            issue_id,
                            deps.identity.node_id(),
                            &format!("🔁 worker 自评开发受阻（dev_blocked）→ 强制换人执行 → {t}"),
                        );
                        t
                    }
                    None => {
                        // 无可换候选（单节点部署常态）：诚实注记原地重派
                        //（方法指引随差距下发——评审判据里的 dev_blocked 归因明细）。
                        warn!(
                            "[BoardReview] issue {issue_id} dev_blocked 强制换人无可换候选，原地重派（方法指引随差距下发）"
                        );
                        last
                    }
                }
            } else {
                match pick_redispatch_target(deps, &issue, &dispatches) {
                    Ok(c) => {
                        let switched = c.is_switch();
                        let target = c.into_target();
                        if switched {
                            // 开关开时评论带档位注记（「（档位 prefer，
                            // 成功率 5/6）」）——重派决策可审计；关时与现状字节一致。
                            let note = fingerprint_note_text(deps, &issue, &target)
                                .map(|n| format!("（{n}）"))
                                .unwrap_or_default();
                            let _ = post_review_comment(
                                store,
                                issue_id,
                                deps.identity.node_id(),
                                &format!("🔁 连续多轮未通过，本次重派换节点执行 → {target}{note}"),
                            );
                        }
                        target
                    }
                    Err(e) => {
                        // 转人工清账（非重派终态，同停车臂纪律）。
                        clear_issue_ledgers(&mut fail_streaks, &deps.home, issue_id);
                        let msg =
                            format!("⛔ 验收未通过，确定重派目标失败：{e}（请人工派发或处置）");
                        store.add_comment(NewComment {
                            issue_id,
                            author: Actor::system("board-review"),
                            content: msg,
                            parent_id: None,
                            ctype: CommentType::System,
                        })?;
                        warn!("[BoardReview] issue {issue_id} 重派目标决策失败：{e}");
                        // 决策审计（重构）：转人工终局决策落记录
                        // （重放守卫据此判已定案，不跨重启反复重评审）。
                        record_auto_decide(
                            deps,
                            issue_id,
                            "escalate_human",
                            output.verdict.as_str(),
                            serde_json::json!({
                                "round": next_round,
                                "stop_kind": "target_pick_failed",
                                "error": e,
                            }),
                        );
                        return Ok(true);
                    }
                }
            };
            // 并发让位预检（闭环-13，单实现）：评审 LLM 期间其他触发源
            //（重试臂 / 补派波 / 人工）已抢到 claim（在途派发）→ 本轮
            // 重派让位——继续派会撞在途任务，且 Err 臂的「请人工派发」文案
            // 对这种瞬时竞态是误导（数秒后并发触发源自己完成派发）。
            if race_yield_due(deps, issue_id, "FAIL 复核期间") {
                return Ok(true);
            }
            // 发车统一走 core 入口（双档 B2 收编）：本地接收者词
            // （self / expert:<slug>）由 core 入口档位闸委托本地执行面
            // （语义与 WSAPI issue.dispatch / flow 自动派发同源）；集群
            // 节点名走集群 core。档位冲突（本地档派集群节点 / 集群档派
            // 本地词）由入口闸 loud 拒绝 → Err 臂停车留痕。本地执行器
            // 未装配同样在 core 内诚实报错——此处不再拆 self 分臂
            //（core 入口臂存在前 self 走 core 会以「未知节点」⛔ 停车
            // 的历史问题已由入口臂根治）。
            let dispatch_result = {
                // B2.4 编排穿透收敛：执行面解析装配侧现求值 + 核心 pub API。
                let backend = nemesis_web::handlers::board::resolve_remote_backend(
                    &target,
                    Some(&deps.cluster),
                    store,
                );
                nemesis_workflow_core::dispatch::dispatch_issue_core(
                    store,
                    backend,
                    issue_id,
                    &target,
                    &reviewer,
                    Some(&gap),
                )
            };
            match dispatch_result {
                Ok(_) => {
                    info!("[BoardReview] issue {issue_id} FAIL → 重派 #{next_round} → {target}");
                    // 决策审计挪到实际派发成功后（重构）：此前在
                    // 发车前的检查点之前落「redispatch」记录，estop 停车/
                    // 预算停车/目标决策失败/派发失败的轮次都被记成已重派——
                    // 审计假象，且重启后重放守卫（review_already_concluded）
                    // 误判已定案跳过重放，单据卡死 in_review 无自愈。
                    record_auto_decide(
                        deps,
                        issue_id,
                        "redispatch",
                        output.verdict.as_str(),
                        serde_json::json!({
                            "round": next_round,
                            "unlimited": unlimited,
                            "reasons": render_reasons(&output.reasons),
                            "target": target,
                        }),
                    );
                }
                Err(e) => {
                    // Err 三分诊（单实现）：estop 中途拉闸 → 尊重冻结
                    // （release 后复评恢复），不落评论；并发触发源已抢到
                    // claim（预检后窗口内）→ 让位，不落评论；其余（无在线
                    // 节点等）→ ⛔ 留痕请人工。前两臂写 system 评论 =
                    // 对瞬时态撒谎，且会打断标记链（停车去重都锚 system 评论）。
                    match triage_dispatch_err(deps, issue_id, "FAIL 重派", &e) {
                        DispatchErrTriage::EstopFrozen => return Ok(false),
                        DispatchErrTriage::RaceYield => return Ok(true),
                        DispatchErrTriage::RealFailure => {
                            // 转人工清账（非重派终态，同停车臂纪律；estop/
                            // 竞态让位两臂不清——让位链未终态）。
                            clear_issue_ledgers(&mut fail_streaks, &deps.home, issue_id);
                            let msg =
                                format!("⛔ 验收未通过，自动重派失败：{e}（请人工派发或处置）");
                            store.add_comment(NewComment {
                                issue_id,
                                author: Actor::system("board-review"),
                                content: msg,
                                parent_id: None,
                                ctype: CommentType::System,
                            })?;
                            warn!("[BoardReview] issue {issue_id} 重派失败：{e}");
                            // 决策审计（重构）：⛔ 转人工决策落记录
                            // （重放守卫据此判已定案，不跨重启反复重评审）。
                            record_auto_decide(
                                deps,
                                issue_id,
                                "escalate_human",
                                output.verdict.as_str(),
                                serde_json::json!({
                                    "round": next_round,
                                    "stop_kind": "dispatch_failed",
                                    "error": e,
                                }),
                            );
                        }
                    }
                }
            }
        }
        ReviewAction::EscalateHuman => {
            // 失败记忆族清账（旧失败计数不毒化总监处置后的复评；再达闸
            // 重计）。不含总监轮次——本臂裁决类出口先总监后人工，进臂清
            // 全量漏斗会把介入预算每轮归零 → 总监永远「第 1/2 轮」无限
            // 介入（BUG 2026-12-12 根因站点）；轮次清零只归穷尽收口单点
            // director_terminal_close 与人工真正接手的终态点全量漏斗。
            clear_failure_ledgers(&mut fail_streaks, &deps.home, issue_id);
            // 决策表终局裁决类出口先总监后人工（停车出口接总监修复计划批
            // 2）：本臂是决策表程序化裁决的最后一站（零预算 FAIL / 单轮
            // UNSURE 等直接转人工形态），仍是判断题——总监可裁决差距归因
            // 并出三要素指令，穷尽才按本臂语境落档案亮人工牌。stop_kind
            // 按 verdict 诚实分型（UNSURE 单轮≠ streak 闸=unsure，FAIL
            // 预算耗尽≠ token 预算=redispatch_budget）。
            let stop_kind = match output.verdict {
                nemesis_board::ReviewVerdict::Unsure => "unsure",
                _ => "redispatch_budget",
            };
            let arm_spec = nemesis_board::handoff::HandoffSpec {
                stop_kind,
                suggested_action: "manual_check",
                hint: format!(
                    "验收无法定案（verdict={}，重派预算 {}/已耗尽状态：round={round}）：人工核查交付与验收意见后复评或重派",
                    output.verdict.as_str(),
                    cfg.max_redispatch
                ),
                resume_entry: "review.retrigger（number=NB-x，人工处理后复评）/ issue.dispatch（人工裁决后重派）".into(),
                environment: last_dispatch_env(&dispatches),
                attempted: vec![serde_json::json!({
                    "action": "review",
                    "result": format!("verdict={}，按决策表直接转人工", output.verdict.as_str()),
                })],
            };
            let diagnostics = if output.verdict == nemesis_board::ReviewVerdict::Fail {
                nemesis_board::render_gap_with_criteria(&output)
            } else {
                render_reasons(&output.reasons)
            };
            // 中性事实评论前置（总监档案采集面 + 人工可见事实基座；原臂
            // 「请人工裁决/交接牌」字样由裁决出口的终局评论承载）。
            let mut fact_comment = format!("{}🤷 验收 agent 无法定案\n", human_mention);
            if output.verdict == nemesis_board::ReviewVerdict::Fail {
                fact_comment.push_str(&format!(
                    "\n重派预算已耗尽（{} 次），最新差距仍在：\n{}\n",
                    cfg.max_redispatch,
                    nemesis_board::render_gap_with_criteria(&output)
                ));
            }
            append_reasons_unless_gapped(&mut fact_comment, &output);
            store.add_comment(NewComment {
                issue_id,
                author: reviewer.clone(),
                content: fact_comment,
                parent_id: None,
                ctype: CommentType::Comment,
            })?;
            match adjudicate_or_park(
                deps,
                &issue,
                late_loop.as_ref(),
                &format!(
                    "验收决策表终局（verdict={}，重派预算 {}，第 {round} 轮）——决策表程序化裁决已走完，请读档案裁决最新差距归因（证据/判据/交付）。\n\n### 最新差距\n{}",
                    output.verdict.as_str(),
                    cfg.max_redispatch,
                    crate::board::review::amendment::clipped(&diagnostics, 600)
                ),
                &reviewer,
                &human_mention,
                Some(arm_spec),
            )
            .await
            {
                AdjudicatedExit::RemedyDispatched { attribution, note } => {
                    record_auto_decide(
                        deps,
                        issue_id,
                        "director_dispatch",
                        output.verdict.as_str(),
                        serde_json::json!({
                            "round": round,
                            "trigger_arm": "decision_table_escalate",
                            "verdict": output.verdict.as_str(),
                            "attribution": attribution,
                            "note": note,
                        }),
                    );
                }
                AdjudicatedExit::Parked => {
                    // 穷尽停车补记原臂审计行（决策表转人工语义）。
                    record_auto_decide(
                        deps,
                        issue_id,
                        "escalate_human",
                        output.verdict.as_str(),
                        serde_json::json!({
                            "round": round,
                            "reasons": render_reasons(&output.reasons),
                        }),
                    );
                }
                AdjudicatedExit::PendingSelfheal => {}
            }
            warn!(
                "[BoardReview] issue {issue_id} verdict={} 决策表终局 → 总监前置",
                output.verdict.as_str()
            );
            return Ok(true);
        }
    }
    Ok(true)
}

/// 挑战入口关闭期确认臂（review_issue 内联提取，BUG-20261217-011）：
/// 确认序号记账 + 回 `Blocked` 停车态 + 审计行。停车转移失败**如实并入
/// 评论注记 + 审计 `park_transfer=failed`**（旧形态 `let _ =` 吞错——竞态
/// 人工已停 / 存储瞬态下单据未停而评论与审计恒称已冻结停车，审计假象）；
/// 不返 Err：挑战确认事实本身成立（记账链完整），转移失败属瞬态，下轮
/// 评审周期重入时再确认（confirm_seq 自然递增）。
pub(crate) fn confirm_challenge_gate_closed(
    deps: &BoardReviewDeps,
    issue_id: i64,
    gate_chains: u32,
    challenge_type_str: &str,
    round: u64,
    verdict_str: &str,
    reviewer: &nemesis_board::Actor,
) -> Result<(), String> {
    let store = deps.store.as_ref();
    // 确认序号 = 决策审计行计数 + 1（批 4 评论去 IPC 化：此前数「⛔ 挑战
    // 确认」评论——通知文案成了机器契约；确认动作本就每次必落审计行，
    // 同一事实同一解析）。
    let confirm_seq = store.count_auto_decide(issue_id, CHALLENGE_CONFIRM_LOGGED)? + 1;
    let parked = store.transition_issue(
        issue_id,
        IssueStatus::Blocked,
        &Actor::system("board-review"),
    );
    let parked_ok = parked.is_ok();
    let park_note = match parked {
        Ok(_) => String::new(),
        Err(e) => {
            warn!(
                "[BoardReview] issue {issue_id} 挑战确认停车转移未生效（{e}）——单据保持当前状态，等下轮评审周期重入时再确认"
            );
            format!(
                "\n⚠ 停车转移未生效（{e}）：单据保持当前状态（未回 Blocked），等下轮评审周期重入时再确认。"
            )
        }
    };
    store.add_comment(NewComment {
        issue_id,
        author: reviewer.clone(),
        content: format!(
            "⛔ 挑战确认（入口关闭期）第 {confirm_seq} 次 | chains={gate_chains} | intent 未变\n\
             本单挑战入口已关闭（终结挑战链 {gate_chains} 条达上限，矛盾未解且需求未变）。\
             本次挑战按关闭期确认记账：不重开链、不建修订单。\
             人工修订单据（描述/验收标准/派发目标变化）后入口自动重开。{park_note}"
        ),
        parent_id: None,
        ctype: CommentType::Comment,
    })?;
    let mut details = serde_json::json!({
        "round": round,
        "confirm_seq": confirm_seq,
        "chains": gate_chains,
        "type": challenge_type_str,
        "gap_kind": "requirement_conflict",
        "disposition": "freeze:escalation_exhausted",
    });
    if !parked_ok && let Some(obj) = details.as_object_mut() {
        obj.insert(
            "park_transfer".to_string(),
            serde_json::Value::String("failed".to_string()),
        );
    }
    record_auto_decide(
        deps,
        issue_id,
        CHALLENGE_CONFIRM_LOGGED,
        verdict_str,
        details,
    );
    warn!(
        "[BoardReview] issue {issue_id} 入口关闭期挑战确认记账（第 {confirm_seq} 次）：不重开链{}",
        if parked_ok {
            ""
        } else {
            "（停车转移未生效，已如实注记）"
        }
    );
    Ok(())
}

/// 派发 Err 三分诊分类（批3 收敛：瞬态退避 / 接力 / FAIL 重派 / reject
/// 退回 / 机器闸 / sweep 自治重派 / 冲突重派 / 修订单重派等 ~10 处
/// `dispatch_issue_core` Err 臂的复制粘贴守卫链 → 单一实现）。
pub(crate) enum DispatchErrTriage {
    /// estop 在场：全局冻结——尊重冻结静默让位（release 后复评恢复，
    /// estop 停车登记链自会接住）。
    EstopFrozen,
    /// 已有在途派发：竞态让位（评审/退避期间并发触发源已抢到 claim，
    /// 数秒内自己完成派发）——静默让位。
    /// R-9 触路径互斥拒绝（BUG-20261227-054）：claim 内核硬闸判本单与
    /// 同父在途兄弟单写路径相交——同为瞬时态（冲突落定后 sweep 延后池
    /// 自动重派），静默让位，不落终态。
    RaceYield,
    /// 真失败（无在线节点/档位冲突/发送失败等终态原因）：消费方按场景
    /// 落终态（清账 + ⛔ 评论 + 审计/回流/冻结）。
    RealFailure,
}

/// 派发 Err 三分诊单实现（`dispatch_issue_core` Err 臂统一守卫链）。
///
/// 判定顺序 = estop 冻结 > R-9 触路径互斥（前缀精确识别，不靠
/// has_active_dispatch 猜——拒绝时本单无派发行）> 竞态让位 > 真失败。
/// 前三臂是**瞬时态**：消费方静默让位（不评论、不落终态审计）——对瞬时
/// 态写 ⛔ 评论是对现场撒谎，且 system 评论会打断 ⛔/转人工标记链（停车
/// 去重都锚 system 评论）；`RealFailure` 由消费方按场景收口。`scene` 只进
/// 日志（如 "FAIL 重派"）；`err` 是 `dispatch_issue_core` 的 String 错误
/// （日志现场）。
pub(crate) fn triage_dispatch_err(
    deps: &BoardReviewDeps,
    issue_id: i64,
    scene: &str,
    err: &str,
) -> DispatchErrTriage {
    if deps.estop.is_engaged() {
        debug!(
            "[BoardReview] issue {issue_id} {scene}受阻（estop 生效，留待 release 后复评恢复）：{err}"
        );
        return DispatchErrTriage::EstopFrozen;
    }
    if err.starts_with(nemesis_board::TOUCH_MUTEX_REFUSAL_PREFIX) {
        info!(
            "[BoardReview] issue {issue_id} {scene}R-9 触路径互斥，延后让位（sweep 延后池自动重派）：{err}"
        );
        return DispatchErrTriage::RaceYield;
    }
    if deps.store.has_active_dispatch(issue_id).unwrap_or(false) {
        info!("[BoardReview] issue {issue_id} {scene}竞态让位（在途派发已接管）：{err}");
        return DispatchErrTriage::RaceYield;
    }
    DispatchErrTriage::RealFailure
}

/// 并发让位预检（闭环-13 单实现）：发车前查在途派发，其他触发源已抢到
/// claim → true（消费方让位返回，不落评论——瞬时竞态对 ⛔ 文案是误导）。
/// 与 [`triage_dispatch_err`] 的 RaceYield 臂同判定源（权威 store 查证，
/// 不靠错误文案形态）。
pub(crate) fn race_yield_due(deps: &BoardReviewDeps, issue_id: i64, scene: &str) -> bool {
    if deps.store.has_active_dispatch(issue_id).unwrap_or(false) {
        info!("[BoardReview] issue {issue_id} {scene}已有在途派发接管，让位");
        true
    } else {
        false
    }
}

/// 接力确认闭合（D6A）共享 helper：本次收货的是一单**未闭合**接力轮的
/// 交付（最新轮 open）→ 关轮 + 落人读确认评论——上游交付经后继核验通过
/// 的凭证，同时是自继续计数的打断锚点。无接力轮 / 已闭合（最新轮
/// confirmed / rejected——reject 退回后上游自纠收货，接力没有确认任何
/// 东西）= no-op。best-effort：读/关失败不 `?` 中断已完成的收货（收货是
/// 既成事实，决策审计已在调用方落）。AutoAccept 臂与标准确认 resume
/// 确认臂（criteria_gate）共用。
pub(crate) fn close_relay_round_if_due(
    store: &nemesis_board::store::BoardStore,
    issue_id: i64,
    dispatches: &[nemesis_board::models::DispatchRecord],
) {
    if let Ok(rounds) = store.list_relay_rounds(issue_id)
        && relay_closure_due(&rounds)
        && let Some(latest) = rounds.last()
    {
        let upstream = if latest.upstream.trim().is_empty() {
            // 迁移回落轮上游缺失 → 旧兜底同源（尾派发执行者）。
            dispatches
                .last()
                .map(|d| d.worker_id.clone())
                .unwrap_or_default()
        } else {
            latest.upstream.clone()
        };
        match store.close_relay_round(
            latest.id,
            nemesis_board::RelayRoundState::Confirmed,
            NewComment {
                issue_id,
                author: Actor::system("board-review"),
                content: format!(
                    "✅ 接力确认闭合：上游 {upstream} 的交付经后继核验验收通过，本单收货"
                ),
                parent_id: None,
                ctype: CommentType::System,
            },
        ) {
            Ok(Some(_)) => {
                info!("[BoardReview] issue {issue_id} 接力确认闭合（上游 {upstream}）")
            }
            Ok(None) => {} // 并发闭合竞态：轮已被关，不落评论
            Err(e) => {
                warn!("[BoardReview] issue {issue_id} 接力确认闭合落账失败（收货不受影响）：{e}")
            }
        }
    }
}

/// 决策审计：`auto_decide` 活动落库（决策流视图 `board.audit.list` 的
/// 数据源；`rollback_decision` 只认本 action）。details = JSON：
/// `{decision, verdict,..extra}` 合并 + B33 授权血统（单子带 origin 时
/// 附 `origin_type`/`origin_id`；autopilot 单附 `rule`=`{id}@{updated_at}`
/// 血统戳，从单子行读、不随规则现状态漂移，D1）。失败只 warn（审计是
/// 增值动作，不炸验收）。
/// 冲突四审计（conflict/conflict_auto_resolve/conflict_redispatch/
/// conflict_switch_worker）同走本漏斗——board 冲突防线与验收共用单一审计。
/// d：同一漏斗同步落交付账本（review 行 + issue scope 分支闭环，
/// [`crate::board::review_ledger`]）——审计漏斗单一，证据链同步不漂移。
pub(crate) fn record_auto_decide(
    deps: &BoardReviewDeps,
    issue_id: i64,
    decision: &str,
    verdict: &str,
    extra: serde_json::Value,
) {
    let store = deps.store.as_ref();
    let node_id = deps.identity.node_id();
    let mut details = serde_json::json!({ "decision": decision, "verdict": verdict });
    if let (Some(obj), Some(ex)) = (details.as_object_mut(), extra.as_object()) {
        for (k, v) in ex {
            obj.insert(k.clone(), v.clone());
        }
    }
    // 授权血统（拍板：血统从单子 origin 读，非规则现状态）——
    // 单子出生时 origin_meta 已烧入 `rule_version={id}@{updated_at}` 与
    // `mode`（见 plan.rs autopilot_new_issue），本漏斗统一把它带上审计行：
    // 重派/验收/转人工沿用旧授权延续语义，血统戳取自单子行（不可变），
    // 规则后续改名/停用/编辑都不追溯在途。autopilot 单额外带 `rule`
    // 血统字段（`{id}@{updated_at}` 形态）；其余来源带 origin_type/
    // origin_id；无 origin 的手工单/旧单不写字段（诚实缺席，不伪造）。
    let issue_fetched = store.get_issue(issue_id).ok();
    if let (Some(obj), Some(origin)) = (
        details.as_object_mut(),
        issue_fetched.as_ref().and_then(|i| i.origin.as_ref()),
    ) {
        obj.insert(
            "origin_type".to_string(),
            serde_json::Value::String(origin.origin_type.clone()),
        );
        obj.insert(
            "origin_id".to_string(),
            serde_json::Value::String(origin.origin_id.clone()),
        );
        if origin.origin_type == "autopilot"
            && let Some(v) = origin.origin_meta.get("rule_version")
        {
            obj.insert("rule".to_string(), serde_json::Value::String(v.clone()));
        }
    }
    if let Err(e) = store.add_activity(
        issue_id,
        &Actor::agent(node_id),
        "auto_decide",
        Some(&details.to_string()),
    ) {
        warn!("[BoardReview] issue {issue_id} auto_decide 活动落库失败：{e}");
    }
    // C 里程碑 4（看板项目档案 goal）：评审决策 → docs/review/NB-xx.md +
    // timeline。写失败不阻塞评审（writer 内部 WARN+审计）；存量项目静默跳过。
    if let Some(issue) = issue_fetched.as_ref() {
        nemesis_board::archive_writer::write_review_milestone(
            store, issue, node_id, decision, verdict, &details,
        );
    }
    // d：交付账本闭环（review 行 + auto_accept/redispatch 分支裁决）。
    // 失败容错——证据面缺席不停评审。
    crate::board::review_ledger::review_outcome_delivery(
        deps,
        deps.cluster.task_db().as_ref(),
        issue_id,
        decision,
        verdict,
        &details,
    );
}

#[cfg(test)]
mod tests;

// ---------------------------------------------------------------------------
// 机械拆分：按域分文件。纯代码搬家，行为零变更；
// 各子模块项经 pub use 保持原 board_review:路径不变。
// ---------------------------------------------------------------------------
mod anchors;
// 技术总监（技术总监机制计划批 4）：外部强制介入机制——修正链穷尽后
// 内部流程自动触发，审视整条工作链归因给方案；落地全走主流程既有通道。
mod decision;
mod director;
mod evidence;
mod llm_review;
// 协商器（技术总监机制计划批 2）：worker design_flawed 主张的机制化
// 双端协商（上限 2 回合；产物三选一，bot 路由主流程既有通道）。
mod negotiation;
mod notify;
mod parent_project;
// PRD 定稿验收前置硬对账（标准有效性闸批 2）：product 职能单交付时
// 确定性机器对账（宿主可行性 × 凑数产物树 × [TOUCH] 越界）先于 AI
// 语义评审——脏标准当场打回产品单，绝不流进后面的开发/测试单。
mod prd_gate;
// 标准确认触点（标准有效性闸批 3）：PRD 评审收货前 + 无 PRD 流程拆解
// 后挂「标准确认」人工卡——用户原话显式缺口 / 超范围扩展由人裁决
// （确认/超时默认=带缺口继续；否决=重派返工）。prd 复评闸两臂 +
// plan 持有计划三臂。
mod criteria_gate;
mod prototype_gate;
mod relay;
// doom 终级卡前置总监裁决（2026-12-10 doom 卡接入技术总监前置裁决计划
// 批3）：DoomDirectorBridge（A端主 loop 卡前两轮总监裁决）+ 裁决入口
// （🎩 介入/裁决评论 + record_auto_decide doom_loop 臂 + 指纹去重）。
mod doom_director;
// 自主补救升级链（已停用，流程恢复）：评审环全量回退为停车转人工后
// execute_remediation / execute_escalation_ladder 零调用方——模块整体
// 保留备查，勿删（自动改判据/自动重排环节不再接入流程）。
#[allow(dead_code)]
mod remediation;
// 恢复统一入口（统一异常处置工作流批 3）：七条恢复路径单一守卫链。
mod resume;
mod selfcheck;

// 修订单评审与生效面（挑战回路批 3）：对外暴露两个入口——分流判定与
// 修订评审漏斗（review_issue 分流消费）。
pub mod amendment;

// 涟漪对账（挑战回路批 4 / 计划目标三）：修订生效后的下游一致性维护
// （机械粗筛 + 语义预判 + DONE 单对账单三态 + 预算豁免 + 拓扑序）。
pub mod ripple;

// 各子模块项经 pub(crate) use 保持原 board_review:crate 内路径不变
// （子模块均无 pub 项，pub use 会报重导出可见性告警）。
pub(crate) use anchors::*;
pub(crate) use criteria_gate::*;
pub(crate) use decision::*;
pub(crate) use director::*;
pub(crate) use doom_director::*;
pub(crate) use evidence::*;
pub(crate) use llm_review::*;
pub(crate) use negotiation::*;
pub(crate) use notify::*;
pub(crate) use parent_project::*;
pub(crate) use prototype_gate::*;
pub(crate) use relay::*;
pub(crate) use resume::*;
pub(crate) use ripple::*;
pub(crate) use selfcheck::*;
