//! 结果回灌单一漏斗（混源计划 B2.2 起步：④ 合并四件套静态槽先行入驻；
//! 漏斗本体——writeback 四臂 + 回灌接缝 apply_review_decision + 钩子槽
//! 收编面——B2.2 步③随 web writeback.rs 汇入本模块）。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

// ---------------------------------------------------------------------------
// ④ 合并四件套（原 nemesisbot/src/board_archive_ingest.rs 模块级 static；
//    ORPHAN_NOTED 原为 orphan_note 函数局部 static——函数局部 static 本就
//    进程全局，提升为模块级 pub 是零语义变更的形态归位）
// ---------------------------------------------------------------------------

/// 已安置执行档案注册表：task_id → 安置目录（records/<issue>/execution/<ts>）。
/// `ingest_landed` 成功安置后登记；合并消费（remove）。estop 挂起的合并
/// 条目保留在表内，release 后补跑。
pub static PLACED: LazyLock<Mutex<HashMap<String, PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 已合并 task 集合（幂等防线：同任务档案重推/合并触发重入时不再二次
/// 合并+二次评审；含空集宽容路径。进程重启清零——重启后 PLACED 同样为空，
/// 语义一致）。
pub static MERGED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// 合并全局串行闸（合并时序钦定串行；std Mutex 持锁不跨 await）。
/// 起冲突硬解的落盘 commit（commit_resolution）同走本闸——AI 硬解耗时
/// 与合并解耦，但落盘那一下必须与在途合并互斥。
pub static MERGE_SERIAL: Mutex<()> = Mutex::new(());

/// 档案无处安置去重表（同 (task, reason) 只记首次——重试静默；重启清零）。
pub static ORPHAN_NOTED: LazyLock<Mutex<HashSet<(String, String)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

// ---------------------------------------------------------------------------
// ② 臂：claim 后状态转移失败回滚 + 发车失败统一收账（B2.2 ③-b 自 web
//    writeback.rs / dispatch.rs 下沉，纯移动零语义）
// ---------------------------------------------------------------------------

/// claim 之后状态转移失败的统一回滚（漏斗②臂）：回滚本次 claim 的
/// dispatch 行（置 failed）+ 派发账本收账——行生命周期与派发决策同生共死，
/// 不留幽灵 dispatched（BUG-2 对称彻底）。集群形态调用方在此之外追加
/// fail_task（远端任务取消属集群效果面，经 ExecutionBackend::cancel 接缝
/// 到达）。幂等：回滚失败不掩盖主错误（调用方持有转移失败原文上抛）。
pub fn funnel_abort_after_claim(
    store: &std::sync::Arc<nemesis_board::store::BoardStore>,
    task_id: &str,
    reason: &str,
) {
    let _ = store.finish_dispatch(task_id, nemesis_board::models::dispatch_state::FAILED);
    // 状态转移失败收账。
    nemesis_taskstore::ledger::settle_run(
        &nemesis_taskstore::ledger::board_dispatch_run_id(task_id),
        "failed",
        Some(reason),
    );
}

/// 发车失败统一漏斗②臂（B1.4 ⑤）：`backend.submit` Err = 发车失败任务
/// 从未开始——统一收账（finish_dispatch FAILED + 账本 settle + 指派
/// 回滚 + ⛔ SEND_FAILURE_MARK 评论）后返回用户可见文案。本地与集群两臂
/// 共用（此前各臂内联镜像，语义漂移风险随镜像数线性增长）。
///
/// 集群臂注意：此处**不调** `cluster.fail_task`——A 端 task 的清理由
/// stale 安全网兜底（backend submit Err 的分类里 ACK 拒单/传输失败形态
/// 已由 backend 自身在提交前清理的只有 begin 臂残留；submit Err 臂的
/// A 端挂账与 G5 恢复链语义保持现状，零行为变更）。
pub fn handle_send_failure(
    store: &std::sync::Arc<nemesis_board::store::BoardStore>,
    issue_id: i64,
    task_id: &str,
    prev_status: nemesis_board::IssueStatus,
    prev_assignee: Option<nemesis_board::AssignmentType>,
    prev_assignee_id: Option<String>,
    category: &str,
    detail: &str,
) -> String {
    tracing::warn!("[Board] dispatch send failed (task_id={task_id}): [{category}] {detail}");
    // 送达失败收账（此分支不落 fail_task——本地 task 由 stale
    // 安全网兜底回收，账本面这里直接诚实收口）。
    nemesis_taskstore::ledger::settle_run(
        &nemesis_taskstore::ledger::board_dispatch_run_id(task_id),
        "failed",
        Some(&format!("[{category}] {detail}")),
    );
    let _ = store.finish_dispatch(task_id, nemesis_board::models::dispatch_state::FAILED);
    // 送达失败 = 任务从未开始 → 状态回退到
    // 派发前值 + 指派恢复（守卫内部自含：人工同刻挪过状态就让
    // 位）。失败仅留日志（⛔ 评论与审计已在下面/rollback 内落）。
    match store.rollback_dispatch_failure(
        issue_id,
        prev_status,
        prev_assignee,
        prev_assignee_id,
        &nemesis_board::Actor::system("board"),
    ) {
        Ok(true) => tracing::info!("[Board] 送达失败回退完成（issue={issue_id} → {prev_status}）"),
        Ok(false) => {}
        Err(e) => tracing::warn!("[Board] 送达失败回退未执行（让位或异常）：{e}"),
    }
    if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
        issue_id,
        author: nemesis_board::Actor::system("board"),
        content: format!(
            // 前缀走统一常量（sweep 重试候选按前缀识别，
            // 字面量漂移 = 重试静默失效）。
            "{}: [{category}] {detail}",
            nemesis_board::SEND_FAILURE_MARK,
        ),
        parent_id: None,
        ctype: nemesis_board::CommentType::System,
    }) {
        tracing::warn!("[Board] 系统评论落库失败：{ce}（流程照常，人工可见性受损）");
    }
    format!("发车失败：[{category}] {detail}")
}

// ---------------------------------------------------------------------------
// U-A 停车现场工程：派发/拆解侧停车档案的工作区根（B2.2 ③-b 自 web
//    dispatch.rs 下沉，纯移动零语义）
// ---------------------------------------------------------------------------

// handoff 落盘需要 `<workspace>/board/handoffs/`，而派发/拆解族全是
// store+backend 纯函数（AppState 字面量测试点太多，加参数是断点级改动）
// 同 BASELINE_PUSHER/BOARD_ESTOP 理由走模块级 OnceLock 注入，gateway
// 装配时注册；未装配（单测/极简装配）= 停车档案缺席但评论照常（诚实降级）。

static HANDOFF_WORKSPACE: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();

/// 装配停车档案工作区根（gateway 启动期调用一次；重复装配保留首份）。
pub fn install_handoff_workspace(ws: std::path::PathBuf) -> bool {
    HANDOFF_WORKSPACE.set(ws).is_ok()
}

/// 工作区根访问器（U-B 中断档案 `<workspace>/board/interruptions/` 与
/// handoffs 同根复用；未装配 = None——中断档案静默缺席）。
pub fn handoff_workspace_root() -> Option<&'static std::path::PathBuf> {
    HANDOFF_WORKSPACE.get()
}

/// 派发/拆解侧停车档案落盘（board_review::park_with_handoff 的 web 侧
/// 简化形态：无 deps/评论拼接职责，只写档案；失败 WARN 不阻塞停车流）。
pub fn write_side_handoff(
    store: &nemesis_board::store::BoardStore,
    issue: &nemesis_board::Issue,
    stop_kind: &'static str,
    suggested_action: &'static str,
    hint: String,
    resume_entry: &str,
    environment: serde_json::Value,
    attempted: Vec<serde_json::Value>,
) {
    let Some(ws) = HANDOFF_WORKSPACE.get() else {
        return; // 未装配（单测/极简装配）：档案缺席，评论照常
    };
    let spec = nemesis_board::handoff::HandoffSpec {
        stop_kind,
        suggested_action,
        hint,
        resume_entry: resume_entry.to_string(),
        environment,
        attempted,
    };
    let chain = nemesis_board::handoff::verdict_chain_from(store, issue.id);
    let intent_hash = nemesis_board::intent_fingerprint_in_store(store, issue, None);
    if let Err(e) = nemesis_board::handoff::write_handoff_with_intent(
        ws,
        &issue.number,
        issue.id,
        &spec,
        chain,
        Some(&intent_hash),
    ) {
        tracing::warn!("[Board] {} 停车档案写失败（评论照发）：{e}", issue.number);
    }
}

/// 恢复类动作成功后的停车档案归档（决策可见性-15）：移入
/// `handoffs/archive/` 保留追溯、清空「在等人」集合（issue.list 的
/// needs_user 徽标随之熄灭）。best-effort：失败只 WARN 不阻塞动作——档案
/// 残留只影响徽标时效，status 闸（done/cancelled/backlog 不亮牌）兜底正确性。
pub fn archive_handoff_best_effort(issue_number: &str) {
    if let Some(ws) = handoff_workspace_root() {
        archive_handoff_best_effort_in(ws, issue_number);
    }
}

/// [`archive_handoff_best_effort`] 的可测内核（HANDOFF_WORKSPACE 是进程
/// 级 OnceLock——判定/动作逻辑走纯函数、全局接线由 gateway 装配保证，
/// 同 [`scan_live_handoffs_in`] 先例）。消费方：薄壳 + 「plan 确认发车
/// 清档」回归锁（缺陷⑦：拆解确认 = 恢复动作，needs_user 徽标必须熄灭
/// ——清档接线断掉时本锁红）。
pub fn archive_handoff_best_effort_in(workspace: &std::path::Path, issue_number: &str) {
    if let Err(e) = nemesis_board::handoff::archive_handoff(workspace, issue_number) {
        tracing::warn!("[Board] {issue_number} 停车档案归档失败（动作照常）：{e}");
    }
}

/// 活跃停车档案扫描（issue.list needs_user 投影 / issue.decision 共用）：
/// handoffs 目录一次性读（每单一文件小 JSON、最新停车覆盖写，条目数 ≤
/// 停车单数），返回 issue_number → 档案 JSON。`archive/` 子目录不扫（归档
/// 即「不在等人」）；未装配工作区根 / 目录缺席 / 单文件损坏 = 跳过（诚实
/// 无信号，不报错——投影面不为脏文件炸列表）。read_dir 结果不按序消费
/// （按 issue_number 建 map，每单至多一文件），无需排序。
pub fn scan_live_handoffs() -> std::collections::HashMap<String, serde_json::Value> {
    match handoff_workspace_root() {
        Some(ws) => scan_live_handoffs_in(ws),
        None => Default::default(),
    }
}

/// [`scan_live_handoffs`] 的可测内核（HANDOFF_WORKSPACE 是进程级
/// OnceLock——判定逻辑走纯函数，全局接线由 gateway 装配保证，同
/// estop_dispatch_frozen「单测不装配零波及」先例）。
pub fn scan_live_handoffs_in(
    workspace: &std::path::Path,
) -> std::collections::HashMap<String, serde_json::Value> {
    let Ok(entries) = std::fs::read_dir(workspace.join("board").join("handoffs")) else {
        return Default::default();
    };
    let mut out = std::collections::HashMap::new();
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(body) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) else {
            continue;
        };
        if let Some(number) = v.get("issue").and_then(|x| x.as_str()) {
            out.insert(number.to_string(), v);
        }
    }
    out
}

#[cfg(test)]
mod tests;
