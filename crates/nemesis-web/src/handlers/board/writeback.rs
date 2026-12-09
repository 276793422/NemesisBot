// ---------------------------------------------------------------------------
// B1.5 结果回灌单一漏斗（混源计划阶段一）：四臂确定性面收编 + 回灌接缝。
//
// 漏斗横跨两 crate 的现状收口：派发侧记账原在 bot gateway（dispatch 写回 /
// 失败回滚 / 超时清扫三臂散落 bot，合并收口臂在 bot board_archive_ingest），
// 完成侧在 bot。本模块把**确定性面**四臂收进 nemesis-web（零 cluster cfg），
// LLM/集群效果面留在 bot（评审触发 / 下行补派经钩子槽回调装配层）：
//   - 臂① worker 写回：write_back_board_dispatch（终态 + 交付守卫 + 代际闸
//     + 账本收账 + worker 评论 + 档案管线分流）——自 bot board_dispatch.rs
//     原样迁入，跨 crate 引用改 nemesis-board 直连；
//   - 臂② 派发失败回滚：funnel_abort_after_claim（claim 后状态转移失败的
//     统一回滚：finish_dispatch FAILED + 账本收账）——自 web dispatch.rs
//     两处内联收编；
//   - 臂③ 超时清扫：settle_dispatch_failure_checked（fail_dispatch_checked
//     代际闸 + 账本收账 + ⛔ 评论 + dispatch_failed 通知）与 reflow_to_review
//     （in_progress → in_review 回流，非 in_progress 让位）——自 bot
//     autopilot sweep 内联辅助收编；
//   - 臂④ archive 合并收口：merge_and_maybe_review 外入口（钩子槽化）+
//     finish_merged_review（合并评论 + 转 in_review + 评审触发钩子）——
//     自 bot board_archive_ingest.rs 迁入；合并状态机本体
//     （merge_and_maybe_review_with）仍在 bot 效果层，经 ARCHIVE_MERGE_HOOK
//     回调（deps 装配闭包）。
//
// 回灌接缝（评审 → 状态落定的唯一入口）：apply_review_decision 三态
// （Accept/Fail/Escalate）——评审触发经 BOARD_REVIEW_TRIGGER_HOOK 走出核心，
// 决策回灌经本函数走回核心；确定性联动（父单收口/项目收口触发/簇下行补派/
// 决策审计）经 REVIEW_DECISION_AUDIT_HOOK / ISSUE_SETTLED_DISPATCH_HOOK
// 两个钩子槽回调装配层，核心零 cluster 依赖（混源裁定：编排层不得携带
// cluster cfg——钩子槽未装配 = 对应联动诚实缺席，不炸不静默代偿）。
//
// 钩子槽收编：plan.rs 七槽（父单收口/项目收口/项目总结/评审重触发/项目
// 复评重触发/resume 回放/合并停车重试）物理迁入本模块（对消费者零漂移：
// mod.rs glob 再导出照常覆盖）。零 cfg 纪律：本模块禁止 cfg(feature =
// "cluster")——整模块只随 board feature 门（handlers/mod.rs 的模块闸）收放。
// ---------------------------------------------------------------------------

use std::path::Path;
use std::sync::{Arc, OnceLock};

use tracing::{info, warn};

// nemesis_board 类型显式导入（不依赖 super glob——父模块私有 use 绑定
// 的 glob 可达性是脆弱耦合，漏斗核心自带最小导入面）。
use nemesis_board::models::IssueStatus;
use nemesis_board::{Actor, BoardStore, CommentType, NewComment};

use super::notify_project_review_on_parent_done;
use super::sync_parent_status;

// ---------------------------------------------------------------------------
// 钩子槽（本模块 + 自 plan.rs 收编的七槽）
// ---------------------------------------------------------------------------

/// 臂④：档案合并触发钩子——bot 效果层装配（闭包捕 BoardReviewDeps →
/// merge_and_maybe_review_with 状态机）。未装配 = 合并依赖缺席（WARN +
/// WaitingChangeset，与旧 MERGE_DEPS 缺席语义一致）。
pub(crate) static ARCHIVE_MERGE_HOOK: OnceLock<ArchiveMergeHook> = OnceLock::new();

/// 臂④：合并收口评审触发钩子——finish_merged_review 转 in_review 成功后
/// fire；bot 装配（闭包 → spawn_board_review）。未装配 = 评审静默缺席
/// （单据停在 in_review 等人工/重触发钩子）。
static BOARD_REVIEW_TRIGGER_HOOK: OnceLock<BoardReviewTriggerHook> = OnceLock::new();

/// 回灌接缝：决策审计钩子——apply_review_decision 每次落定后 fire（决策
/// 流单一审计漏斗的回调面；bot 装配 = record_auto_decide 适配）。未装配 =
/// 审计缺席（决策不落决策流，状态照常推进）。
static REVIEW_DECISION_AUDIT_HOOK: OnceLock<ReviewDecisionAuditHook> = OnceLock::new();

/// 回灌接缝：落定下行钩子——Accept 后的簇下行面（依赖满足子单补派/取消级
/// 联）。bot 装配（闭包 → settle_dispatch_downlink + cluster 实例）。未装配
/// = 无下行联动（纯本地形态诚实边界）。
static ISSUE_SETTLED_DISPATCH_HOOK: OnceLock<IssueSettledDispatchHook> = OnceLock::new();

pub(crate) type ArchiveMergeHook = Arc<dyn Fn(&str) -> MergeAttempt + Send + Sync>;
pub type BoardReviewTriggerHook = Arc<dyn Fn(i64) + Send + Sync>;
pub type ReviewDecisionAuditHook = Arc<dyn Fn(i64, &str, &str, serde_json::Value) + Send + Sync>;
pub type IssueSettledDispatchHook = Arc<dyn Fn(&Arc<BoardStore>, i64, &Actor) + Send + Sync>;

/// 注册档案合并触发钩子（gateway 启动装配调用一次；重复注册以首次为准）。
pub fn set_archive_merge_hook(hook: ArchiveMergeHook) {
    let _ = ARCHIVE_MERGE_HOOK.set(hook);
}

/// 注册合并收口评审触发钩子（gateway 启动装配调用一次；重复注册以首次为准）。
pub fn set_board_review_trigger_hook(hook: BoardReviewTriggerHook) {
    let _ = BOARD_REVIEW_TRIGGER_HOOK.set(hook);
}

/// 注册决策审计钩子（gateway 启动装配调用一次；重复注册以首次为准）。
pub fn set_review_decision_audit_hook(hook: ReviewDecisionAuditHook) {
    let _ = REVIEW_DECISION_AUDIT_HOOK.set(hook);
}

/// 注册落定下行钩子（gateway 启动装配调用一次；重复注册以首次为准）。
pub fn set_issue_settled_dispatch_hook(hook: IssueSettledDispatchHook) {
    let _ = ISSUE_SETTLED_DISPATCH_HOOK.set(hook);
}

// ---------------------------------------------------------------------------
// plan.rs 七槽收编（物理迁移，语义零变更；消费者经 mod.rs glob 再导出照常）
// ---------------------------------------------------------------------------

/// 全自动流转：父单收口验收钩子。模块级 static 而非 AppState
/// 字段——AppState 全库字面构造测试点太多，加字段是断点级改动（与下方
/// PLAN_CACHE 同款理由）。gateway 装配时注册；hook 内部自读
/// `board.auto_close_parent` 旗标（false = no-op 等价现行为），本 crate
/// 只负责在子单全部落定路径上触发。
pub(super) static PARENT_REVIEW_HOOK: OnceLock<Arc<dyn Fn(i64) + Send + Sync>> = OnceLock::new();

/// 注册父单收口验收钩子（gateway 启动装配调用一次；重复注册拒绝）。
pub fn set_parent_review_hook(hook: Arc<dyn Fn(i64) + Send + Sync>) -> Result<(), String> {
    PARENT_REVIEW_HOOK
        .set(hook)
        .map_err(|_| "parent review hook already set".to_string())
}

/// 全自动流转：项目收口验收钩子。同 PARENT_REVIEW_HOOK 的模块级
/// static 理由（AppState 字面构造测试点太多）；gateway 装配时注册，hook
/// 内部自读 `board.review.auto_close_project` 旗标（false = no-op）。
pub(super) static PROJECT_REVIEW_HOOK: OnceLock<Arc<dyn Fn(i64) + Send + Sync>> = OnceLock::new();

/// 注册项目收口验收钩子（gateway 启动装配调用一次；重复注册拒绝）。
pub fn set_project_review_hook(hook: Arc<dyn Fn(i64) + Send + Sync>) -> Result<(), String> {
    PROJECT_REVIEW_HOOK
        .set(hook)
        .map_err(|_| "project review hook already set".to_string())
}

/// 看板项目档案：项目收口**总结**钩子——人工路径（project.update
/// status=completed）触发；gateway 装配时注册（nemesisbot
/// `spawn_project_summary`，内部自守门：estop/tier/档案目录缺失诚实跳过，
/// 生成失败不阻塞收口状态机）。与上方评审钩子分离：总结是锦上添花，
/// 不做验收判定，也不读 auto_close_project 旗标。
pub(super) static PROJECT_SUMMARY_HOOK: OnceLock<Arc<dyn Fn(i64) + Send + Sync>> = OnceLock::new();

/// 注册项目收口总结钩子（gateway 启动装配调用一次；重复注册拒绝）。
pub fn set_project_summary_hook(hook: Arc<dyn Fn(i64) + Send + Sync>) -> Result<(), String> {
    PROJECT_SUMMARY_HOOK
        .set(hook)
        .map_err(|_| "project summary hook already set".to_string())
}

/// （机制加固）：评审重触发钩子——卡 in_review 的单子人工
/// 一键重入验收评审（WSAPI `review.retrigger`，替代 estop-pulse hack）。
/// gateway 装配时注册（spawn_board_review + master 角色闸在闭包内）；
/// 未安装时 WSAPI 诚实报错。
pub(super) static REVIEW_RETRIGGER_HOOK: OnceLock<Arc<dyn Fn(i64) + Send + Sync>> = OnceLock::new();

/// 注册评审重触发钩子（gateway 启动装配调用一次；重复注册拒绝）。
pub fn set_review_retrigger_hook(hook: Arc<dyn Fn(i64) + Send + Sync>) -> Result<(), String> {
    REVIEW_RETRIGGER_HOOK
        .set(hook)
        .map_err(|_| "review retrigger hook already set".to_string())
}

/// 项目收口复评再入钩子（project_escalate_human 死路
/// 根修）：项目升级停车档案挂在顶层父单名下，而单据臂的 `review.retrigger`
/// 只收 in_review——父单已 done 时档案里的 resume_entry 是死路（重放扫描
/// 又把升级记作「已结论」不重触）。gateway 装配时注册
/// （spawn_project_review + master 角色闸在闭包内）；未安装时诚实报错。
pub(super) static PROJECT_REVIEW_RETRIGGER_HOOK: OnceLock<Arc<dyn Fn(i64) + Send + Sync>> =
    OnceLock::new();

/// 注册项目收口复评钩子（gateway 启动装配调用一次；重复注册拒绝）。
pub fn set_project_review_retrigger_hook(
    hook: Arc<dyn Fn(i64) + Send + Sync>,
) -> Result<(), String> {
    PROJECT_REVIEW_RETRIGGER_HOOK
        .set(hook)
        .map_err(|_| "project review retrigger hook already set".to_string())
}

///  resume 补合并回放钩子（依赖倒置：nemesis-web 不反向依赖
/// nemesisbot——回放逻辑以 nemesisbot::board_archive_ingest 为准，由
/// gateway 装配时注入，仿 [`crate::handlers::board`] 的 parent review hook
/// 先例）。入参 project_id，出参回放摘要 JSON（unfrozen/manual_commit/
/// merged/superseded/parked/refrozen）。
pub(crate) type ResumeReplayHook =
    Arc<dyn Fn(i64) -> Result<serde_json::Value, String> + Send + Sync>;

pub(crate) static RESUME_REPLAY_HOOK: OnceLock<ResumeReplayHook> = OnceLock::new();

/// gateway 安装回放钩子（幂等；重复安装以首次为准——OnceLock 语义）。
pub fn set_resume_replay_hook(hook: ResumeReplayHook) {
    let _ = RESUME_REPLAY_HOOK.set(hook);
}

/// S- 合并停车人工重试钩子（依赖倒置同 [`RESUME_REPLAY_HOOK`] 先例）：
/// 重试逻辑以 nemesisbot::board_archive_ingest 为准（`retry_merge_for_issue`，
/// 扫档案树 placement 凭据反查 task → 重新登记 PLACED → 重走合并触发）。
/// 入参 issue 引用，出参逐 task 重试明细 JSON。
pub(crate) type RetryMergeHook =
    Arc<dyn Fn(&nemesis_board::models::Issue) -> Result<serde_json::Value, String> + Send + Sync>;

pub(crate) static RETRY_MERGE_HOOK: OnceLock<RetryMergeHook> = OnceLock::new();

/// gateway 安装重试钩子（幂等；OnceLock 语义）。
pub fn set_retry_merge_hook(hook: RetryMergeHook) {
    let _ = RETRY_MERGE_HOOK.set(hook);
}

// ---------------------------------------------------------------------------
// 臂④：archive 合并收口（外入口钩子槽化 + 合并收口评审触发钩子化）
// ---------------------------------------------------------------------------

/// 合并触发裁决（调用方据此决定补评论/走既有路径）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeAttempt {
    /// 无基线记录（存量派发/非档案管线）——调用方走既有写回路径。
    NotArchivePipeline,
    /// 派发未终态（在途）——等写回腿触发。
    WaitingDispatch,
    /// 派发已 done 但变更集未落地——等落地腿触发。
    WaitingChangeset,
    /// 急停中（护栏三不变：estop 下合并一律拒绝）。PLACED 条目保留，
    /// release 后 bot 侧 retry_placed_merges 补跑。
    EstopHalted,
    /// 变更集按 superseded 丢弃 + 审计（派发终态失败/取消，或申报基线
    /// 与派发基线失配——旧轮次/换人迟到交付）。
    Superseded,
    /// 已合并（含空集宽容 no-op）；评审已 spawn。
    Merged,
    /// 合并撞冲突/数据损坏——停车（最小停车形态；「冲突」停车
    /// 附带项目域冻结，纯损坏仍走本形态）。
    Parked { reason: String },
    /// 项目冲突冻结中——变更集已入档案 + 登记待补合并队列
    /// （pending_merges，持久化 board.db），不合入不评审；解冻时串行补合并。
    FrozenDeferred,
    /// auto 档：冲突已移交 AI 硬解执行体（异步）——本函数同步部分
    /// 到此为止，后续硬解/重派/换人由 bot conflict_resolver 接管。
    AutoResolveStarted,
}

/// 合并触发外入口（钩子槽形态）：读 [`ARCHIVE_MERGE_HOOK`；gateway 运行时
/// 必已装配（bot post_agent 闭包 → merge_and_maybe_review_with 状态机）。
/// 钩子缺席 = 合并依赖缺席——装配缺陷，WARN 留痕后按在途诚实返回（不炸
/// 不代偿；与旧 bot MERGE_DEPS 缺席语义逐字一致）。
pub fn merge_and_maybe_review(task_id: &str) -> MergeAttempt {
    let Some(hook) = ARCHIVE_MERGE_HOOK.get() else {
        warn!(
            task_id = %task_id,
            "[BoardArchive] 合并依赖未装配，触发跳过（装配缺失属装配缺陷，仅留 WARN）"
        );
        return MergeAttempt::WaitingChangeset;
    };
    hook(task_id)
}

/// 合并收口：系统评论 + 转 in_review + 评审触发钩子（正常合并与空集宽容
/// 共用）。transition 失败 = 单据已被别处推进（人工/并发）——不触发评审
/// 不代推进，留 WARN 诚实让位。`root` 在场时补 timeline。
/// 冲突硬解成功路径（bot conflict_resolver）共用本收口。
pub fn finish_merged_review(
    store: &BoardStore,
    issue: &nemesis_board::models::Issue,
    comment: &str,
    root: Option<&Path>,
) -> MergeAttempt {
    if let Some(root) = root
        && let Err(e) = nemesis_board::archive::append_timeline(
            root,
            "archive",
            Some(&issue.number),
            "board",
            comment,
        )
    {
        warn!("[BoardArchive] 合并 timeline 写入失败（不阻塞）: {e}");
    }
    if let Err(e) = store.add_comment(NewComment {
        issue_id: issue.id,
        author: Actor::system("board-archive"),
        content: comment.to_string(),
        parent_id: None,
        ctype: CommentType::System,
    }) {
        warn!("[BoardArchive] 合并评论失败 issue {}: {e}", issue.number);
    }
    match store.transition_issue(
        issue.id,
        IssueStatus::InReview,
        &Actor::system("board-archive"),
    ) {
        Ok(_) => {
            // 评审触发：钩子槽在场才 spawn（外入口链路必在；直接持 deps 的
            // 调用方——estop 补跑——同样成立）。
            if let Some(hook) = BOARD_REVIEW_TRIGGER_HOOK.get() {
                hook(issue.id);
            }
            MergeAttempt::Merged
        }
        Err(e) => {
            warn!(
                "[BoardArchive] 合并后转 in_review 失败 issue {}（单据已被别处推进？不 spawn 评审）: {e}",
                issue.number
            );
            MergeAttempt::Merged
        }
    }
}

// ---------------------------------------------------------------------------
// 臂①：worker 写回（自 bot board_dispatch.rs 原样迁入；跨 crate 引用改
// nemesis-board 直连，行为字节不变）
// ---------------------------------------------------------------------------

/// Swarm 批作业：写回把 issue 推进到 in_review 时携带评审触发
/// 目标——回调闭包据此 spawn 验收 agent（`board.auto_review` 闸在评审
/// 任务内读配置判定）。
pub struct BoardWritebackOutcome {
    pub is_board_task: bool,
    pub issue_for_review: Option<i64>,
    /// 本次回调真实终结了一条派发（finish_dispatch Ok(true)）。R-9 互斥
    /// 释放波据此触发（见调用点「派发落定重估波」）——幂等早退/并发
    /// 竞态/查表未中不触发。
    pub settled: bool,
}

/// 派发写回：board 派发（`issue.dispatch`）的 task_id 命中
/// issue_dispatch 表 → 终结派发（幂等）+ worker 结果评论 + 状态推进
/// （成功 → in_review 等 coordinator 验收；失败留在 in_progress）。
/// 返回是否为 board 派发任务——是则 peer_chat_callback 跳过 agent 续行
/// 路由（board 派发无续行快照，进 bus 只会产生加载失败噪音）。
/// board store 未注入（打开失败）→ 恒 false，写回静默关闭。
///
/// Swarm 交付线程：成功且 worker 按五段汇报格式回流 →
/// ctype='delivery' 首评（原样保留，验收 agent 同源解析）；没按格式 →
/// 全文当普通评论（诚实降级）。汇报超 64KB → 全文落资产 + 截断内联 +
/// 引用注记（全文走层 2 HTTP 资产拉取）。
pub fn write_back_board_dispatch(
    board_store: &Option<Arc<nemesis_board::BoardStore>>,
    workspace: &Path,
    task_id: &str,
    status: &str,
    response: &str,
    fail_class: &str,
    echoed_generation: Option<i64>,
) -> BoardWritebackOutcome {
    use nemesis_board::models::dispatch_state;

    let Some(bstore) = board_store.as_ref() else {
        return BoardWritebackOutcome {
            is_board_task: false,
            issue_for_review: None,
            settled: false,
        };
    };
    if task_id.is_empty() {
        return BoardWritebackOutcome {
            is_board_task: false,
            issue_for_review: None,
            settled: false,
        };
    }
    let disp = match bstore.get_dispatch(task_id) {
        Ok(Some(d)) => d,
        Ok(None) => {
            return BoardWritebackOutcome {
                is_board_task: false,
                issue_for_review: None,
                settled: false,
            };
        }
        Err(e) => {
            // 读失败≠非 board 任务，但也不能误吞 agent 续行——按既有路由
            // 处理（false），告警留痕。
            warn!("[Gateway] board dispatch lookup failed (task_id={task_id}): {e}");
            return BoardWritebackOutcome {
                is_board_task: false,
                issue_for_review: None,
                settled: false,
            };
        }
    };
    // 修正：写回守卫只拦真正终态（done/failed/cancelled）——
    // RUNNING（已开跑）的派发回调必须照常写回，否则 issue 卡死 in_progress。
    let already_terminal = matches!(
        disp.state.as_str(),
        dispatch_state::DONE | dispatch_state::FAILED | dispatch_state::CANCELLED
    );
    if already_terminal {
        info!(
            "[Gateway] board dispatch {task_id} already terminal ({}), skip",
            disp.state
        );
        return BoardWritebackOutcome {
            is_board_task: true,
            issue_for_review: None,
            settled: false,
        };
    }
    // a ④：代际写回闸。worker 原样回声派发代际号——回声与当前
    // 行代际不一致 = 旧代迟到回调（重派后新一代已接手该 issue），拒绝
    // 覆盖：不落终态、不收账、不评论 worker 结果、不触发评审，系统评论
    // 留痕后诚实早退（settled=false，互斥释放波不误触发）。回声缺席
    // （旧 B 端不认识该键 / 恢复路径无 payload）= 放行，向后兼容。
    if let Some(echo) = echoed_generation
        && echo != disp.generation
    {
        warn!(
            "[Gateway] board dispatch {task_id} generation mismatch (echo={echo}, current={}), stale callback rejected",
            disp.generation
        );
        if let Err(e) = bstore.add_comment(NewComment {
            issue_id: disp.issue_id,
            author: Actor::system("board"),
            content: format!(
                "第 {echo} 代写回被拒：该 issue 已被第 {} 代派发接手，旧代回调迟到，状态不覆盖。",
                disp.generation
            ),
            parent_id: None,
            ctype: CommentType::System,
        }) {
            warn!(
                "[Gateway] board writeback generation-reject comment failed (task_id={task_id}): {e}"
            );
        }
        return BoardWritebackOutcome {
            is_board_task: true,
            issue_for_review: None,
            settled: false,
        };
    }

    // A 交付守卫：status 成功但「汇报」是系统终态文本
    // （急停/取消/轮次暂停/hook 拦截/退化放弃）或空串——这不是 worker 的
    // 任务汇报，不得当交付收货推 in_review（实证：急停文本进了交付
    // 线程，评审拿它当 worker 自述）。按任务失败处置（FAILED + ⛔ 评论，
    // 诚实失败可重派），走既有失败漏斗。
    let delivery_guard_tripped = status != "error"
        && (nemesis_board::report::is_system_terminal_text(response) || response.trim().is_empty());
    if delivery_guard_tripped {
        warn!(
            "[Gateway] board dispatch {task_id} 汇报为系统终态文本/空串 → 交付守卫拦截，按任务失败处置"
        );
    }
    let reported_error = status == "error" || delivery_guard_tripped;
    // 失败分类合成（单一真相源，列与评论标记行共用）：worker 结构化产出
    // 优先；空 + 交付守卫拦截 = 守卫合成值；两者皆无 = 无分类。
    let fail_class_final = if !fail_class.is_empty() {
        fail_class.to_string()
    } else if delivery_guard_tripped {
        "delivery_guard_terminal_text".to_string()
    } else {
        String::new()
    };

    let terminal = if reported_error {
        dispatch_state::FAILED
    } else {
        dispatch_state::DONE
    };
    match bstore.finish_dispatch(task_id, terminal) {
        Ok(true) => {
            // v31 评论去 IPC 化（批 4）：写回终结即落 `fail_class` 结构化列
            // ——失败 = worker 结构化产出 / 交付守卫合成值 / 空串（显式
            // 未分类）；成功 = 空串（显式无失败分类）。消费端
            // （resolve_latest_fail_class）列非 NULL 即权威、不做评论回扫：
            // 空串把「本轮没有失败分类」也落成结构化事实。此前成功写回
            // 不落列（NULL）→ 消费端回落评论回扫 → 历史轮次的冻结类失败
            // （token_budget / security_denied）在人工处置后的新一轮评审
            // FAIL 上复活、原类名再冻结一次（单据从此每次质量返工都被
            // 旧类名劫持停车）。下方评论标记行只是人读镜像；NULL 行 =
            // 列协议未覆盖的落定路径与升级前旧数据（消费端保留评论
            // 回落）。列写失败不炸写回（评论镜像仍完整，消费端回落评论）。
            if let Err(e) =
                bstore.set_dispatch_outcome(task_id, Some(&fail_class_final), None, None)
            {
                warn!("[Gateway] board dispatch fail_class 列写入失败 (task_id={task_id}): {e}");
            }
            // 派发账本收口（DONE→succeeded / FAILED→failed；幂等 CAS，
            // 重复写回不翻账）。账本未安装=零变化。
            nemesis_taskstore::ledger::settle_run(
                &nemesis_taskstore::ledger::board_dispatch_run_id(task_id),
                if reported_error {
                    "failed"
                } else {
                    "succeeded"
                },
                if reported_error {
                    Some("worker 汇报失败/交付守卫拦截")
                } else {
                    None
                },
            );
            let worker_actor = Actor::agent(&disp.worker_id);
            let (ctype, content) = if reported_error {
                // 失败汇报不做格式判定——错误输出原样留痕。P2A（
                // ）：worker 结构化失败分类（如有）落结构化标记行，
                // review_issue 读线程后据此避免同 worker 同模型盲重派
                //（能力类失败重派必复现）；人看也是一眼可读的分类。
                let mut c = if delivery_guard_tripped {
                    format!(
                        "⛔ 交付守卫拦截：worker 回传为系统终态文本/空串（急停/取消/轮次暂停/拦截类输出），不是有效任务汇报，按任务失败处置。\n\n原文：{response}"
                    )
                } else {
                    format!("⛔ worker 汇报失败：\n\n{response}")
                };
                if !fail_class_final.is_empty() {
                    c.push_str(&format!("\n\nfail_class: {fail_class_final}"));
                }
                (CommentType::Comment, c)
            } else if nemesis_board::parse_delivery_report(response).is_some() {
                // 结构化汇报 → 交付线程首评。超限先做截断+资产注记。
                (
                    CommentType::Delivery,
                    delivery_inline_or_asset(bstore, workspace, response),
                )
            } else {
                // 无格式 → 诚实降级为普通评论。
                (
                    CommentType::Comment,
                    format!("✅ worker 汇报完成：\n\n{response}"),
                )
            };
            if let Err(e) = bstore.add_comment(NewComment {
                issue_id: disp.issue_id,
                author: worker_actor.clone(),
                content,
                parent_id: None,
                ctype,
            }) {
                warn!("[Gateway] board writeback comment failed (task_id={task_id}): {e}");
            }
            // 成功 → in_review（coordinator/验收 agent 处置）；worker 上报
            // 失败（error 回调）**同样**转 in_review 进验收决策链——
            // 失败评论（⛔ Comment）正是 review_issue 无 Delivery 时的诚实
            // 降级输入：锚点必然 FAIL 短路 → 走同一重派/预算/转人工漏斗。
            // 旧实现把失败单留在 in_progress 且不触发 review，max_redispatch
            // 预算耗不出去，单据卡死无人接手（双端真机实证：
            // 重派轮 error 回调后 90s 无任何决策动作）。推进成功与
            // 失败均携带评审触发目标。
            //
            // /（看板项目档案 goal 合并批）分流：档案管线派发（基线行
            // 在场）且交付成功 = **合并先行**（时序：交付→合并→in_review
            // →评审）——这里不转 in_review：变更集已落地 = 立即合并（落地腿
            // 先到），未落地 = 等 ingest 腿触发并补「📦 变更集在途」评论；
            // 评审由合并路径 spawn（issue_for_review=None）。失败派发与非
            // 档案管线走既有立即 in_review。
            let archive_pipeline = terminal == dispatch_state::DONE
                && matches!(bstore.get_dispatch_baseline(task_id), Ok(Some(_)));
            let mut issue_for_review = None;
            if archive_pipeline {
                match merge_and_maybe_review(task_id) {
                    MergeAttempt::WaitingChangeset | MergeAttempt::WaitingDispatch => {
                        if let Err(e) = bstore.add_comment(NewComment {
                            issue_id: disp.issue_id,
                            author: Actor::system("board"),
                            content:
                                "📦 交付已收，变更集在途——执行档案落地后自动合并并进入验收评审。"
                                    .to_string(),
                            parent_id: None,
                            ctype: CommentType::System,
                        }) {
                            warn!(
                                "[Gateway] board writeback in-flight comment failed (task_id={task_id}): {e}"
                            );
                        }
                    }
                    _ => {} // 合并/丢弃/停车/急停路径各自留痕，不重复评论
                }
            } else if let Ok(issue) = bstore.get_issue(disp.issue_id)
                && issue.status == IssueStatus::InProgress
            {
                match bstore.transition_issue(disp.issue_id, IssueStatus::InReview, &worker_actor) {
                    Ok(_) => issue_for_review = Some(disp.issue_id),
                    Err(e) => {
                        warn!(
                            "[Gateway] board writeback transition failed (task_id={task_id}): {e}"
                        );
                    }
                }
            }
            info!(
                "[Gateway] board dispatch writeback done (task_id={task_id}, issue_id={}, state={terminal})",
                disp.issue_id
            );
            // C 里程碑 3（看板项目档案 goal）：交付落定 → records/NB-xx/
            // delivery.md + timeline。成功/失败交付都入档（零信息丢失）；
            // 写失败不阻塞写回（writer 内部 WARN+审计）；存量项目静默跳过。
            if let Ok(issue) = bstore.get_issue(disp.issue_id) {
                nemesis_board::archive_writer::write_delivery_milestone(
                    bstore,
                    &issue,
                    &disp.worker_id,
                    !reported_error,
                    response,
                );
            }
            BoardWritebackOutcome {
                is_board_task: true,
                issue_for_review,
                settled: true,
            }
        }
        Ok(false) => {
            info!("[Gateway] board dispatch {task_id} finished concurrently, skip writeback");
            BoardWritebackOutcome {
                is_board_task: true,
                issue_for_review: None,
                settled: false,
            }
        }
        Err(e) => {
            warn!("[Gateway] board dispatch finish failed (task_id={task_id}): {e}");
            BoardWritebackOutcome {
                is_board_task: true,
                issue_for_review: None,
                settled: false,
            }
        }
    }
}

/// 汇报内联策略（交付线程首评）：≤64KB 原样内联；超限 → 全文落资产
/// （`delivery-<sha8>`）+ 截断内联 + 引用束注记（全文走层 2 HTTP）。
/// 资产写盘/登记/签发失败时诚实给无束注记，不丢截断内容也不炸写回。
fn delivery_inline_or_asset(
    bstore: &nemesis_board::BoardStore,
    workspace: &Path,
    response: &str,
) -> String {
    use nemesis_board::report::MAX_INLINE_BYTES;

    if response.len() <= MAX_INLINE_BYTES {
        return response.to_string();
    }

    let head = floor_char_boundary(response, MAX_INLINE_BYTES);
    let sha = nemesis_board::sha256_bytes(response.as_bytes());
    let ref_name = format!("delivery-{}", &sha[..8]);

    // 签发引用束（与 board_asset 工具 publish 同源：同一 secret 文件 + 同一
    // node url 文件，token 在资产端点验证一致）。任一步失败 → 诚实注记，
    // 不丢截断内容也不炸写回。
    let bundle_json = (|| -> Option<String> {
        let assets_dir = nemesis_path::resolve_board_assets_dir_in_workspace(workspace);
        std::fs::create_dir_all(&assets_dir).ok()?;
        std::fs::write(assets_dir.join(&ref_name), response).ok()?;
        bstore
            .register_asset(nemesis_board::NewAsset {
                ref_name: ref_name.clone(),
                origin_issue: None,
                sha256: sha.clone(),
                size: response.len() as i64,
            })
            .ok()?;
        let secret = nemesis_board::load_or_create_secret(
            &nemesis_path::resolve_asset_secret_path_in_workspace(workspace),
        )
        .ok()?;
        let node_url = std::fs::read_to_string(
            nemesis_path::resolve_asset_node_url_path_in_workspace(workspace),
        )
        .ok()?;
        let node_url = node_url.trim().to_string();
        if node_url.is_empty() {
            return None;
        }
        let bundle = nemesis_board::issue_asset_bundle(
            &secret,
            &ref_name,
            &sha,
            response.len() as i64,
            &node_url,
            &nemesis_board::asset_token::read_asset_node_id(workspace),
            nemesis_board::DEFAULT_TOKEN_TTL_SECS,
        );
        serde_json::to_string(&bundle).ok()
    })();

    match bundle_json {
        Some(json) => format!(
            "{head}\n\n[汇报全文 {len} 字节，超过 64KB 内联上限已截断——全文下载引用：\n```json\n{json}\n```]",
            len = response.len()
        ),
        None => format!(
            "{head}\n\n[汇报全文 {len} 字节，超过 64KB 内联上限已截断；资产存档/签发失败，全文未能存档]",
            len = response.len()
        ),
    }
}

/// 字节上限的安全切片（多字节字符向下取整到 char boundary）。
fn floor_char_boundary(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut i = max;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    &s[..i]
}

// ---------------------------------------------------------------------------
// 臂②：派发失败回滚（claim 后状态转移失败的统一收口）
// ---------------------------------------------------------------------------

// funnel_abort_after_claim 本体已下沉 nemesis-workflow-core funnel（B2.2
// ③-b，零 cfg 核心）——mod.rs `pub use nemesis_workflow_core::funnel::*`
// 再导出，handlers::board:: 路径与 super:: 引用照常解析（集群形态调用方
// 在此之外追加 fail_task：远端任务取消属集群效果面，经
// ExecutionBackend::cancel 接缝到达）。

// ---------------------------------------------------------------------------
// 臂③：超时清扫（代际安全终态 + 回流）
// ---------------------------------------------------------------------------

/// 竞态赢者落定（漏斗③臂）：代际安全终态（fail_dispatch_checked）+
/// 账本收账 + ⛔ System 评论 + dispatch_failed 站内通知。返回 Some =
/// 本代终结成功（调用方继续自治/回流决策）；None = 输竞态/代际已变/
/// 读失败（调用方诚实让位，下轮不再列出）。
pub fn settle_dispatch_failure_checked(
    store: &Arc<BoardStore>,
    rec: &nemesis_board::models::DispatchRecord,
    reason: &str,
) -> Option<nemesis_board::models::DispatchRecord> {
    let task_id = rec.task_id.as_str();
    match store.fail_dispatch_checked(task_id, reason, rec.generation) {
        Ok(Some(rec)) => {
            // 账本收账（CAS 赢者专属；输家不翻账）。
            nemesis_taskstore::ledger::settle_run(
                &nemesis_taskstore::ledger::board_dispatch_run_id(task_id),
                "failed",
                Some(reason),
            );
            if let Err(ce) = store.add_comment(NewComment {
                issue_id: rec.issue_id,
                author: Actor::system("board"),
                content: format!(
                    "⛔ {reason}，派发已标记失败（task {}）。可重新派发或取消任务。",
                    rec.task_id
                ),
                parent_id: None,
                ctype: CommentType::System,
            }) {
                warn!(
                    "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                    rec.issue_id
                );
            }
            if let Err(e) = store.notify_dispatch_event(
                rec.issue_id,
                nemesis_board::notification_kind::DISPATCH_FAILED,
                reason,
            ) {
                warn!(
                    "[Board][Sweep] notify dispatch_failed (task {}): {e}",
                    rec.task_id
                );
            }
            warn!(
                "[Board][Sweep] dispatch failed: task={} issue={} ({reason})",
                rec.task_id, rec.issue_id
            );
            Some(rec)
        }
        Ok(None) => None, /* 输竞态（worker 恰好回报/代际已变），下轮不再列出 */
        Err(e) => {
            warn!("[Board][Sweep] fail_dispatch_checked (task {task_id}): {e}");
            None
        }
    }
}

/// 回流：in_progress → in_review；`true` = 调用方把 issue_id push 进
/// 评审触发列表。非 in_progress（人工已动）让位不回流；转移失败只 WARN。
pub fn reflow_to_review(store: &Arc<BoardStore>, issue_id: i64) -> bool {
    match store.get_issue(issue_id) {
        Ok(issue) if issue.status == IssueStatus::InProgress => {
            match store.transition_issue(
                issue_id,
                IssueStatus::InReview,
                &Actor::system("board-sweep"),
            ) {
                Ok(_) => true,
                Err(e) => {
                    warn!("[Board][Sweep] issue {issue_id} 回流 in_review 失败（留人工处置）：{e}");
                    false
                }
            }
        }
        Ok(_) => false, /* 非 in_progress（人工已动）→ 让位，不回流 */
        Err(e) => {
            warn!("[Board][Sweep] issue {issue_id} 状态读取失败：{e}");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// 回灌接缝：评审决策 → 状态落定（Accept/Fail/Escalate 三态）
// ---------------------------------------------------------------------------

/// 评审决策三态（apply_review_decision 的判别入参）。Accept 携带评审
/// 理由清单（落 ✅ 评论）；Fail 携带差距原文（落 ⛔ 评论 + 打回
/// in_progress）；Escalate 携带转人工原因（落 ⚠ 评论，保持 in_review）。
pub enum ReviewDecision {
    Accept { reasons: Vec<String> },
    Fail { reason: String },
    Escalate { reason: String },
}

/// reasons 列表渲染成评论小节；空列表给诚实注记（与 bot 评审链
/// render_reasons 同形态——接缝侧自带最小渲染，不反向依赖 bot）。
fn render_review_reasons(reasons: &[String]) -> String {
    if reasons.is_empty() {
        return "（评审未给出理由）".to_string();
    }
    let mut s = String::from("理由：\n");
    for r in reasons {
        s.push_str(&format!("- {}\n", r.trim()));
    }
    s
}

/// 评审决策回灌唯一入口（混源计划回灌接缝）：三态落定 + 确定性联动 +
/// 决策审计钩子。LLM 面不进核心——调用方（真实评审链 / FakeBackend
/// 自证）先自行得出结论，再经本函数落盘。
///
/// - **Accept**：✅ 评论 + issue → done + 父单联动（sync_parent_status）+
///   项目收口触发面（notify_project_review_on_parent_done）+ 落定下行钩子
///   （依赖子单补派/取消级联，装配层注入）+ 决策审计（auto_accept）。
/// - **Fail**：⛔ 评论 + issue → in_progress（回到待派发池）+ 决策审计
///   （redispatch）。
/// - **Escalate**：⚠ 评论 + 保持 in_review（人工处置）+ 决策审计
///   （escalate_human）。
///
/// 审计在效果之后（决策审计记录已发生的事，不预设将发生的事——评审链
/// 「第 6 轮审计」纪律同源）。任一 store 写失败 = Err 上抛（诚实失败，
/// 调用方不猜结果）；审计/联动失败只 WARN（评论是可观测面，非语义闸）。
pub fn apply_review_decision(
    store: &Arc<BoardStore>,
    issue_id: i64,
    reviewer: &Actor,
    verdict: &str,
    decision: ReviewDecision,
) -> Result<(), String> {
    match decision {
        ReviewDecision::Accept { reasons } => {
            let body = format!(
                "✅ 验收通过，单据落定 done。\n\n{}",
                render_review_reasons(&reasons)
            );
            store
                .add_comment(NewComment {
                    issue_id,
                    author: reviewer.clone(),
                    content: body,
                    parent_id: None,
                    ctype: CommentType::Comment,
                })
                .map_err(|e| format!("验收评论写入失败：{e}"))?;
            store
                .transition_issue(issue_id, IssueStatus::Done, reviewer)
                .map_err(|e| format!("状态推进 done 失败：{e}"))?;
            // 确定性联动：父单收口 + 项目收口触发面（store-only，零 cfg）。
            if let Ok(issue) = store.get_issue(issue_id)
                && let Some(pid) = issue.parent_issue_id
                && let Err(e) = sync_parent_status(store, pid, reviewer)
            {
                warn!("[Board] 父单 {pid} 联动失败：{e}");
            }
            notify_project_review_on_parent_done(store, issue_id);
            // 落定下行（依赖子单补派/取消级联）——装配层注入，缺席 = 无下行。
            if let Some(hook) = ISSUE_SETTLED_DISPATCH_HOOK.get() {
                hook(store, issue_id, reviewer);
            }
            if let Some(hook) = REVIEW_DECISION_AUDIT_HOOK.get() {
                hook(
                    issue_id,
                    "auto_accept",
                    verdict,
                    serde_json::json!({ "reasons": reasons }),
                );
            }
            Ok(())
        }
        ReviewDecision::Fail { reason } => {
            let body = format!("⛔ 验收未通过，打回重做（回 in_progress 待重派）：\n\n{reason}");
            store
                .add_comment(NewComment {
                    issue_id,
                    author: reviewer.clone(),
                    content: body,
                    parent_id: None,
                    ctype: CommentType::Comment,
                })
                .map_err(|e| format!("验收评论写入失败：{e}"))?;
            store
                .transition_issue(issue_id, IssueStatus::InProgress, reviewer)
                .map_err(|e| format!("状态打回 in_progress 失败：{e}"))?;
            if let Some(hook) = REVIEW_DECISION_AUDIT_HOOK.get() {
                hook(
                    issue_id,
                    "redispatch",
                    verdict,
                    serde_json::json!({ "reason": reason }),
                );
            }
            Ok(())
        }
        ReviewDecision::Escalate { reason } => {
            let body = format!("⚠ 验收无法自动裁决，转人工处置（保持 in_review）：\n\n{reason}");
            store
                .add_comment(NewComment {
                    issue_id,
                    author: reviewer.clone(),
                    content: body,
                    parent_id: None,
                    ctype: CommentType::Comment,
                })
                .map_err(|e| format!("验收评论写入失败：{e}"))?;
            if let Some(hook) = REVIEW_DECISION_AUDIT_HOOK.get() {
                hook(
                    issue_id,
                    "escalate_human",
                    verdict,
                    serde_json::json!({ "reason": reason }),
                );
            }
            Ok(())
        }
    }
}
