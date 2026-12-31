//! 任务档案（Task Dossier）导出（2026-09-29 goal）。
//!
//! 把一个任务（含子单树）或整个项目相关的**全部记录**整合成一个自包含
//! 目录，用户拿到手即可离线翻阅，不必再到看板数据库 / 项目档案 / 收件箱
//! / 用量账本四处分别找：
//!
//! ```text
//! <out>/<NB-N|项目名>_<ts>/
//! ├── README.md            总览：任务树、状态、档案清单、缺口注记
//! ├── report.md            项目汇报包（树内单据同属一个项目时自嵌；
//! │                        混合树诚实缺席）
//! ├── timeline.md          人读时间线（board.db 活动/评论 + 项目档案
//! │                        timeline.jsonl 合并，按时间排序）
//! ├── audit/               原始记录（jsonl，机器可读全量）
//! │   ├── activities.jsonl  状态转移/决策/回滚等活动漏斗
//! │   ├── comments.jsonl    全部评论（含交付/决策留痕）
//! │   └── dispatches.jsonl  派发行（task_id/worker/状态/时刻）
//! ├── records/             项目档案里该任务的执行档案（worker 推回的
//! │                        逐轮 LLM 原文 + 交付），按 issue 分目录拷贝
//! ├── inbox-unplaced/      收件箱里尚未安置的执行档案（诚实可见）
//! ├── handoffs/            停车现场档案（U-A：有停车历史的单逐一拷入）
//! ├── usage.csv            per-task token 用量（调用方从 DataStore 聚合
//! │                        后传入；本模块不碰账本）
//! └── process/             过程材料包（回溯「当时怎么发生」的一手证据）
//!     ├── llm_calls/       每轮 LLM 调用完整报文（00.request.md 人类可读
//!     │                    /01.AI.Request/02.AI.Response/03.response）
//!     │   └── INDEX.tsv    归属索引（目录→chat_id→阶段→单据）
//!     ├── sessions/        会话统计 meta（工具调用计数；对话正文不落盘）
//!     ├── spill/           工具输出溢出存档全文（按会话分目录）
//!     ├── delivery_quarantine/ 交付卫生闸隔离区（污染证据）
//!     └── board.db         看板库导出时点一致快照（VACUUM INTO）
//! ```
//!
//! 过程材料收录锚（process/ 子树）：**项目会话 home 在场时（批次 4 归家，
//! 调用方按 §五A 在 bot/web 层解析后传 `home` 参数），llm_calls 直接从
//! `home/llm/` 取**（D4 换锚——批次 2 起项目链全轮次物理收拢在
//! home/llm/，收录 = 派发调用按 dispatches 表 task_id 精确匹配 + 其余
//! 目录全部按 master/评审轮次收录（物理归因已精确，前缀表退役为阶段
//! 命名提示），单树/整项目同口径（单树归一））；home 缺席（存量项目）
//! 走旧锚——request_logs 目录内 `00.request.md` 头部 `**Chat ID**:` 行
//! 是唯一判据——派发调用（`board_dispatch/<task>` / `board_dispatch:<task>`
//! 两形态）按 dispatches 表 task_id **精确匹配**收录；master 侧轮次
//! （planner 拆解/评审/重规划等 detached 子代理）无单据级锚，只按
//! chat_id 前缀收录且**仅整项目导出**（单树导出跳过并指路整项目导出）。
//! sessions 按同一 chat_id 集合的消毒名匹配（meta 侧车恒平面位，v3 锚
//! 纪律）；spill 在 home 在场时取 `home/spill/`（批次 2 spill 归属），
//! 缺席取平面位。home 在场时导出成功后追加 manifest 导出记录 +
//! dispatch 实态对账（§六，失败注记不炸导出）。
//!
//! 数据面**全部来自 master 本机**：board.db（单真相源）+ 项目档案目录
//! （worker 经 outbox/transfer 已推回）+ 收件箱 + 本机过程材料
//! （request_logs/session_logs/spill/quarantine）。不发起任何 RPC——跨节
//! 点汇集是既有档案管线的职责（离线节点由 sweep 补拉，补拉落地后再次
//! 导出即含）。节点离线导致的缺口以 README 注记诚实呈现，不静默。
//!
//! 过程材料是增值面（纪律同 report.md）：拷贝/快照失败只注记不炸导出；
//! 源目录缺席/零匹配是**收录情况**（README 过程材料节状态行），不是缺口
//! 注记——干净导出的缺口注记保持空。
//!
//! 纪律对齐 archive_writer：导出失败向上返回（调用方决定留痕方式）；本
//! 模块只创建目录与拷贝文件，**绝不删除任何东西**；`read_dir` 结果显式
//! 排序（顺序是平台实现细节）。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::models::{ActivityLog, Comment, DispatchRecord, Issue};
use crate::store::BoardStore;

/// per-task 用量（调用方闭包从 DataStore `aggregate_session_usage_by_task`
/// 解出；task_id 是唯一稳定锚——worker 段双身份不同源，见 board_review
/// `chain_token_usage_ds` 注释）。闭包返回 None = 该任务无账（usage.csv
/// 缺行，README 总量按有账部分计，诚实）。`reasoning_tokens`（B74）：
/// None = 窗口内无任何行上报（SQL SUM 语义，与上报零可区分）。
#[derive(Debug, Clone)]
pub struct DossierUsage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: Option<i64>,
}

/// 过程材料收录口径（单任务树导出 vs 整项目导出）。
///
/// 派发材料有单据级锚（dispatches 表 task_id ↔ request_logs Chat ID 行
/// 精确匹配）；master 侧轮次（planner 拆解/评审/重规划等 detached 子代理）
/// 没有单据级锚，只能按 chat_id 前缀归属到「本项目范围」——该口径在多
/// 项目并行期有误收可能，因此只在整项目导出时启用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessScope {
    /// 单任务树导出：只收派发执行材料（task_id 精确锚定）。
    DispatchAnchored,
    /// 整项目导出：派发材料 + master 侧轮次（chat_id 前缀口径）。
    ProjectWide,
}

/// master 侧 detached 轮次的 chat_id 前缀 → 阶段名（nemesisbot spawn
/// label 枚举的同源清单；新 label 出现时与 nemesisbot 侧 spawn 点同步
/// 维护，字面量漂移 = master 轮次静默漏收）。
const MASTER_CHAT_PREFIXES: &[(&str, &str)] = &[
    ("subagent:board-planner:", "planner 拆解"),
    ("subagent:board-draft-ac:", "AC 起草"),
    ("subagent:board-spec-distill:", "规格蒸馏"),
    ("subagent:board-review:", "评审"),
    ("subagent:board-replan:", "重规划"),
    ("subagent:board-playtest-quests:", "试玩单生成"),
];

/// 导出结果。
#[derive(Debug, Clone)]
pub struct DossierOutcome {
    /// 生成的档案根目录。
    pub root: PathBuf,
    /// 收进档案的任务编号（排序后）。
    pub issue_numbers: Vec<String>,
    /// 缺口/异常注记（诚实呈现，不静默）。
    pub notes: Vec<String>,
}

/// 单任务树导出入口：`number` = `NB-N`，树 = 该单 + 全部后代。
///
/// `home` = 项目会话 home（§五A：bot/web 层解析传参；None = 存量项目/
/// 未解析到——process 走旧锚 + 不记 manifest）。
pub fn export_issue_tree(
    store: &BoardStore,
    number: &str,
    workspace: &Path,
    out_root: &Path,
    usage_of: &dyn Fn(&str) -> Option<DossierUsage>,
    home: Option<&Path>,
) -> Result<DossierOutcome, String> {
    let issue = store
        .get_issue_by_number(number)
        .map_err(|e| format!("读取 issue {number} 失败: {e}"))?;
    let mut issues = vec![issue];
    let mut pre_notes = Vec::new();
    // BUG-20261204-043：子树遍历失败必须注记（旧静默截断后代）。
    if let Err(e) = collect_descendants(store, issues[0].id, &mut issues) {
        pre_notes.push(format!("子树遍历中断：{e}——档案可能缺后代单"));
    }
    export_core(
        store,
        issues,
        &format_dossier_title(number),
        workspace,
        out_root,
        usage_of,
        ProcessScope::DispatchAnchored,
        home,
        pre_notes,
    )
}

/// 整项目导出入口：项目下全部 issue（各顶层单与其子树天然含在内）。
pub fn export_project(
    store: &BoardStore,
    project_id: i64,
    workspace: &Path,
    out_root: &Path,
    usage_of: &dyn Fn(&str) -> Option<DossierUsage>,
    home: Option<&Path>,
) -> Result<DossierOutcome, String> {
    let project = store
        .get_project(project_id)
        .map_err(|e| format!("读取项目 {project_id} 失败: {e}"))?;
    let issues = store.list_issues(&crate::models::IssueFilter {
        project_id: Some(project_id),
        ..Default::default()
    })?;
    if issues.is_empty() {
        return Err(format!("项目 {project_id}「{}」下没有任务", project.name));
    }
    let title = crate::archive::sanitize_project_name(&project.name);
    export_core(
        store,
        issues,
        &title,
        workspace,
        out_root,
        usage_of,
        ProcessScope::ProjectWide,
        home,
        Vec::new(),
    )
}

/// 共享导出核心。`title` 已sanitize（目录名片段）。`scope` 定过程材料
/// 收录口径（单树=派发锚定 / 整项目=含 master 轮次；home 在场时口径
/// 归一——见 collect_process_materials）。`home` = 项目会话 home
/// （None = 存量项目旧锚，不记 manifest）。`pre_notes` = 入口预注记
/// （子树遍历中断等，BUG-20261204-043）。
#[allow(clippy::too_many_arguments)]
fn export_core(
    store: &BoardStore,
    mut issues: Vec<Issue>,
    title: &str,
    workspace: &Path,
    out_root: &Path,
    usage_of: &dyn Fn(&str) -> Option<DossierUsage>,
    scope: ProcessScope,
    home: Option<&Path>,
    pre_notes: Vec<String>,
) -> Result<DossierOutcome, String> {
    // 确定性顺序：编号**数值**序（NB-N 编号即序；直排字典序在 N≥10 错乱
    // ——"NB-10" < "NB-2"——见 models::sort_issues_deterministically）。
    crate::models::sort_issues_deterministically(&mut issues);
    let by_id: BTreeMap<i64, &Issue> = issues.iter().map(|i| (i.id, i)).collect();

    let ts = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let base = format!("{title}_{ts}");
    // BUG-20261230-004/008：同秒碰撞或并发导出都绝不复用已存在目录（导出只写
    // 不清，复用会混入外来残留）——原子认领取根，细节见 BUG_FIX。
    let root = claim_free_dir(out_root, &base)?;
    let audit_dir = root.join("audit");
    std::fs::create_dir_all(&audit_dir).map_err(|e| format!("创建 audit 目录失败: {e}"))?;

    let mut notes: Vec<String> = pre_notes;

    // ---- 项目档案根解析（records/ 拷贝源）----
    let archive_root: Option<PathBuf> = issues
        .iter()
        .find_map(|i| i.project_id)
        .and_then(|pid| store.get_project(pid).ok())
        .and_then(|p| p.directory)
        .map(PathBuf::from)
        .filter(|p| p.is_dir());
    if issues.iter().any(|i| i.project_id.is_some()) && archive_root.is_none() {
        notes
            .push("项目未绑定档案目录（或目录缺失）：records/ 执行档案与项目 timeline 缺席".into());
    }

    // ---- per-issue 原始记录 + records 拷贝 + 收件箱补收 ----
    let inbox_root = nemesis_path::resolve_cluster_inbox_dir_in_workspace(workspace);
    let mut all_dispatches: Vec<(String, DispatchRecord)> = Vec::new(); // (number, dispatch)
    let mut activities: Vec<(String, ActivityLog)> = Vec::new();
    let mut comments: Vec<(String, Comment)> = Vec::new();

    // BUG-20261204-043：读失败必须注记——旧 `if let Ok` 把该单记录静默
    // 丢出 audit jsonl 且 notes 干净（部分导出伪装完整导出，审计面不可信）。
    for issue in &issues {
        match store.list_activity(issue.id) {
            Ok(list) => {
                for a in list {
                    activities.push((issue.number.clone(), a));
                }
            }
            Err(e) => notes.push(format!(
                "读取 {} 活动记录失败：{e}——audit/activities.jsonl 缺该单记录",
                issue.number
            )),
        }
        match store.list_comments(issue.id) {
            Ok(list) => {
                for c in list {
                    comments.push((issue.number.clone(), c));
                }
            }
            Err(e) => notes.push(format!(
                "读取 {} 评论记录失败：{e}——audit/comments.jsonl 缺该单记录",
                issue.number
            )),
        }
        match store.list_dispatches(issue.id) {
            Ok(list) => {
                for d in list {
                    all_dispatches.push((issue.number.clone(), d));
                }
            }
            Err(e) => notes.push(format!(
                "读取 {} 派发记录失败：{e}——audit/dispatches.jsonl 缺该单记录",
                issue.number
            )),
        }

        // records/<number>/ 子树拷贝（存在才拷；布局由 ingest_landed 定）。
        if let Some(arch) = &archive_root {
            let src = arch.join("records").join(&issue.number);
            if src.is_dir() {
                copy_dir_sorted(&src, &root.join("records").join(&issue.number))?;
            }
        }
    }

    // 收件箱补收：派发行 task_id 在收件箱里 = 执行档案未安置（无处安置/
    // 存量项目/落地竞态）——拷进档案诚实可见。
    // 读侧（三轮审计）：收件箱目录名由 transfer 落地侧消毒
    // （nemesis-cluster fsutil::safe_task_file_name → sanitize_path_segment，
    // 统一定义），读侧必须同源同函数——否则「写入消毒名、读取裸名」
    // 错位漏收，且裸拼 task_id 可逃导出树。
    for (number, d) in &all_dispatches {
        let safe_task_id = nemesis_utils::sanitize::sanitize_path_segment(&d.task_id);
        let src = inbox_root.join(&safe_task_id);
        if src.is_dir() {
            copy_dir_sorted(&src, &root.join("inbox-unplaced").join(&safe_task_id))?;
        }
        let _ = number; // 目录按 task_id 组织（与 cluster_logs 目录名同源）
    }

    // ---- U-A 停车现场归档（handoffs）：导出树里有停车档案的单逐一拷入
    // （存在才拷；缺席不注记——多数单子无停车历史是常态）。
    for issue in &issues {
        let src = crate::handoff::handoff_path(workspace, &issue.number);
        if src.is_file() {
            let dst_dir = root.join("handoffs");
            std::fs::create_dir_all(&dst_dir)
                .map_err(|e| format!("创建 handoffs 目录失败: {e}"))?;
            std::fs::copy(&src, dst_dir.join(format!("{}.json", issue.number)))
                .map_err(|e| format!("拷贝 {} 停车档案失败: {e}", issue.number))?;
        }
    }

    // ---- 执行档案落位核对（notes）----
    let records_base = root.join("records");
    let unplaced_base = root.join("inbox-unplaced");
    for (number, d) in &all_dispatches {
        let landed = records_base.join(number).join("execution").is_dir()
            || walk_has_dir(&records_base.join(number), "execution")
            // 读侧同源消毒（见上方收件箱补收）。
            || unplaced_base
                .join(nemesis_utils::sanitize::sanitize_path_segment(&d.task_id))
                .is_dir();
        if !landed {
            // 提示语按派发形态分叉（2026-12-01 批次 5 定性）：集群形态
            // 档案经 transfer 回灌，缺席 = worker 离线可等补拉；本地形态
            //（worker_id="self"，backend.rs canonical 身份文档钉住）不走
            // transfer——执行证据在交付账本（deliveries/patch）与请求日志，
            // 「等补拉」是误导。
            notes.push(if d.worker_id == "self" {
                format!(
                    "执行档案未落地：{} 的任务 {} → {}（状态 {}）——本地派发形态不走集群档案回灌链，执行证据在交付账本（deliveries）与请求日志",
                    number, d.task_id, d.worker_id, d.state
                )
            } else {
                format!(
                    "执行档案未落地：{} 的任务 {} → {}（状态 {}）——节点可能离线未推送，等补拉后重新导出",
                    number, d.task_id, d.worker_id, d.state
                )
            });
        }
    }

    // ---- audit jsonl（全量原始）----
    write_jsonl(
        &audit_dir.join("activities.jsonl"),
        &activities,
        |(n, a)| {
            serde_json::json!({
                "issue": n,
                "id": a.id,
                "ts": a.created_at,
                "actor": format!("{}/{}", a.actor.kind, a.actor.id),
                "action": a.action.clone(),
                "details": a.details.clone(),
            })
        },
    )?;
    write_jsonl(&audit_dir.join("comments.jsonl"), &comments, |(n, c)| {
        serde_json::json!({
            "issue": n,
            "id": c.id,
            "ts": c.created_at,
            "author": format!("{}/{}", c.author.kind, c.author.id),
            "type": c.ctype.as_str(),
            "content": c.content.clone(),
        })
    })?;
    write_jsonl(
        &audit_dir.join("dispatches.jsonl"),
        &all_dispatches,
        |(n, d)| {
            serde_json::json!({
                "issue": n,
                "task_id": d.task_id.clone(),
                "worker": d.worker_id.clone(),
                "state": d.state.clone(),
                "dispatched_at": d.dispatched_at,
                "completed_at": d.completed_at,
            })
        },
    )?;

    // ---- usage.csv（闭包解账；None = 无账，缺行诚实）----
    // 第 5 元 = reasoning tokens（B74）：None → 空单元格（未上报≠零）；
    // total 数学不变（input+output，reasoning 是 output 子集不重复计）。
    let mut usage_rows: Vec<(String, String, i64, i64, Option<i64>)> = Vec::new();
    for (_, d) in &all_dispatches {
        if let Some(u) = usage_of(&d.task_id) {
            usage_rows.push((
                d.task_id.clone(),
                d.worker_id.clone(),
                u.input_tokens,
                u.output_tokens,
                u.reasoning_tokens,
            ));
        }
    }
    usage_rows.sort_by(|a, b| a.0.cmp(&b.0));
    let mut csv =
        String::from("task_id,worker,input_tokens,output_tokens,total,reasoning_tokens\n");
    for (task_id, worker, input, output, reasoning) in &usage_rows {
        // task_id/worker_id 是外部影响字段（worker_id = 用户自设节点名，
        // 无字符集校验）——CSV 字段消毒防错位移列（统一定义
        // nemesis_utils::sanitize:sanitize_csv，与审计链同源；数字列免消毒）。
        csv.push_str(&format!(
            "{},{},{},{},{},{}\n",
            nemesis_utils::sanitize::sanitize_csv(task_id),
            nemesis_utils::sanitize::sanitize_csv(worker),
            input,
            output,
            input + output,
            // 未上报 = 空单元格（与「上报 0」可区分）。
            reasoning.map(|v| v.to_string()).unwrap_or_default()
        ));
    }
    std::fs::write(root.join("usage.csv"), csv).map_err(|e| format!("写 usage.csv 失败: {e}"))?;

    // ---- report.md（项目汇报包自嵌，计划 §8；仅树内全部单据同属一个
    // 项目才渲染——混合树无项目身份，诚实缺席）。渲染/写盘失败只注记
    // 不炸导出——汇报包是增值面，档案主体（时间线/审计/记录）照常。
    let project_id = issues
        .first()
        .and_then(|i| i.project_id)
        .filter(|pid| issues.iter().all(|i| i.project_id == Some(*pid)));
    let mut report_written = false;
    if let Some(pid) = project_id {
        match crate::wrapup::render_project_report(store, pid, &usage_rows) {
            Ok(report) => match std::fs::write(root.join("report.md"), &report) {
                Ok(()) => report_written = true,
                Err(e) => notes.push(format!("汇报包 report.md 写盘失败：{e}")),
            },
            Err(e) => notes.push(format!("汇报包渲染失败：{e}")),
        }
    }

    // ---- timeline.md ----
    let timeline_md = render_timeline(store, &by_id, &issues, archive_root.as_deref())?;
    std::fs::write(root.join("timeline.md"), timeline_md)
        .map_err(|e| format!("写 timeline.md 失败: {e}"))?;

    // ---- 过程材料包（process/）：回溯「当时怎么发生」的一手证据。
    // 增值面纪律（同 report.md）：失败注记不炸导出；源缺席/零匹配是收录
    // 情况（README 过程材料节状态行），不进缺口注记（干净导出 notes 空）。
    let mut process_notes = Vec::new();
    let process_bullets = collect_process_materials(
        store,
        workspace,
        &root,
        &all_dispatches,
        scope,
        home,
        &mut process_notes,
    );
    notes.extend(process_notes);

    // ---- README.md ----
    let readme = render_readme(
        store,
        &issues,
        title,
        &notes,
        &usage_rows,
        report_written,
        &process_bullets,
    );
    std::fs::write(root.join("README.md"), readme)
        .map_err(|e| format!("写 README.md 失败: {e}"))?;

    // ---- manifest 导出记录 + dispatch 实态对账（批次 4：§六追加记录，
    // 对账同点）。增值面纪律：manifest 缺席/损坏 = 注记不炸导出（真相
    // 档案已完整落盘，总账是增量能力；缺席报错点名先 init 不静默自建）。
    if let (Some(h), Some(pid)) = (home, project_id) {
        if let Err(e) = crate::home_manifest::record_dossier_export(
            h,
            crate::home_manifest::DossierExportEntry {
                root: root.display().to_string(),
                scope: match scope {
                    ProcessScope::ProjectWide => "whole_project",
                    ProcessScope::DispatchAnchored => "dispatch_anchored",
                }
                .into(),
                exported_at: String::new(),
            },
        ) {
            notes.push(format!("manifest 导出记录失败：{e}"));
        }
        if let Err(e) = crate::home_manifest::reconcile_dispatch_references(h, store, pid) {
            notes.push(format!("manifest dispatch 对账失败：{e}"));
        }
    }

    Ok(DossierOutcome {
        root,
        issue_numbers: issues.iter().map(|i| i.number.clone()).collect(),
        notes,
    })
}

/// 深度优先收集全部后代（防环：visited 集合）。读失败向上传播
/// （BUG-20261204-043：调用方注记，不静默截断树）。
fn collect_descendants(store: &BoardStore, id: i64, out: &mut Vec<Issue>) -> Result<(), String> {
    let children = store
        .list_children(id)
        .map_err(|e| format!("读取单 {id} 子单失败: {e}"))?;
    for c in children {
        if out.iter().any(|i| i.id == c.id) {
            continue;
        }
        let cid = c.id;
        out.push(c);
        collect_descendants(store, cid, out)?;
    }
    Ok(())
}

/// 单条 request_logs 目录的归属判定结果。
enum ProcessChat {
    /// 收录：阶段名 + 归属单据编号（master 轮次 None）。
    Collect {
        stage: &'static str,
        issue: Option<String>,
    },
    /// 跳过：原因（README 收录情况行聚合计数）。
    Skip { reason: &'static str },
}

/// chat_id → 归属判定（收录锚见模块头）。派发臂 strip 双前缀
/// （`board_dispatch/` 与 admission 形态 `board_dispatch:`，sanitize 后
/// 同名落盘）后与 task_id **精确相等**才收录——前缀子串不得误收。
/// master 臂分两态：home 源 = 物理归因本 home 全收（前缀表退役为阶段
/// 命名提示——批次 4 单树归一）；平面旧源 = chat_id 前缀门 + 仅整项目
/// 导出（存量项目行为不变）。
fn classify_process_chat(
    chat_id: &str,
    task_issue: &BTreeMap<&str, &str>,
    scope: ProcessScope,
    home_sourced: bool,
) -> ProcessChat {
    let dispatch_rest = chat_id
        .strip_prefix("board_dispatch/")
        .or_else(|| chat_id.strip_prefix("board_dispatch:"));
    if let Some(task_id) = dispatch_rest {
        return match task_issue.get(task_id) {
            Some(issue) => ProcessChat::Collect {
                stage: "派发执行",
                issue: Some((*issue).to_string()),
            },
            None => ProcessChat::Skip {
                reason: "派发调用（task 不在本档案）",
            },
        };
    }
    let stage = MASTER_CHAT_PREFIXES
        .iter()
        .find(|(prefix, _)| chat_id.starts_with(*prefix))
        .map(|(_, s)| *s);
    // web:（dashboard 对话）在 home 全收臂之前短路——管理对话 ≠ 项目过程
    // （拍板 3，物理上批次 2 也不把它路由进 home/llm/；防御性保持一致）。
    if chat_id.starts_with("web:") {
        return ProcessChat::Skip {
            reason: "dashboard 对话",
        };
    }
    // home 源 = 物理归因本 home：llm/ 里除派发锚定外的全部轮次收录
    // （批次 2 已保证只有项目链轮次物理在场；前缀表退役为阶段命名提示，
    // 未命中前缀按「master/评审轮次」兜底标注——单树/整项目同口径）。
    if home_sourced {
        return ProcessChat::Collect {
            stage: stage.unwrap_or("master/评审轮次"),
            issue: None,
        };
    }
    if let Some(stage) = stage {
        return match scope {
            ProcessScope::ProjectWide => ProcessChat::Collect { stage, issue: None },
            ProcessScope::DispatchAnchored => ProcessChat::Skip {
                reason: "master 轮次（整项目导出收录）",
            },
        };
    }
    ProcessChat::Skip {
        reason: "其他会话（不归属看板）",
    }
}

/// `00.request.md` 头部 `**Chat ID**:` 行解析（request_logger 固定头部在
/// 文件前部；只读前 4KB 防大报文 IO）。None = 文件缺席/行缺席/空值
/// （不可归属，跳过计数）。
fn parse_request_chat_id(dir: &Path) -> Option<String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(dir.join("00.request.md")).ok()?;
    let mut head = Vec::new();
    file.by_ref().take(4096).read_to_end(&mut head).ok()?;
    for line in String::from_utf8_lossy(&head).lines() {
        if let Some(rest) = line.strip_prefix("**Chat ID**") {
            let value = rest.trim_start_matches(':').trim();
            return (!value.is_empty()).then(|| value.to_string());
        }
    }
    None
}

/// 增值面拷贝（纪律同 report.md）：失败注记返回 false，不炸导出。
fn copy_dir_best_effort(src: &Path, dst: &Path, what: &str, notes: &mut Vec<String>) -> bool {
    match copy_dir_sorted(src, dst) {
        Ok(()) => true,
        Err(e) => {
            notes.push(format!(
                "过程材料：{what}（{}）拷贝失败: {e}",
                src.display()
            ));
            false
        }
    }
}

/// 单文件版增值拷贝（sessions meta/jsonl）。
fn copy_file_best_effort(src: &Path, dst: &Path, what: &str, notes: &mut Vec<String>) -> bool {
    match std::fs::copy(src, dst) {
        Ok(_) => true,
        Err(e) => {
            notes.push(format!(
                "过程材料：{what}（{}）拷贝失败: {e}",
                src.display()
            ));
            false
        }
    }
}

/// 收集过程材料包到 `<root>/process/`，返回 README「过程材料」节 bullets。
/// 失败/缺席语义见模块头：增值面失败 → notes（不炸导出）；源缺席/零匹配
/// → 收录情况 bullets（不是缺口）。
///
/// 子树布局：
/// - `llm_calls/<原目录名>/` 逐目录拷贝 + `INDEX.tsv`（归属索引——人工
///   INDEX.tsv 管线化的替代物；源目录在场即恒写，空表 = 无匹配调用）；
/// - `sessions/` `spill/` 按收录 chat_id 集合的消毒名（sanitize 同源落盘
///   侧）匹配；派发会话键直接从 dispatches 导出（不依赖 request_logs 在
///   场），master 轮次键从已收录 request 目录的 chat_id 回填（uuid 只在
///   chat_id 里）；
/// - `delivery_quarantine/{task_id}/` 按派发 task_id 原名/消毒名双候选；
/// - `board.db` 一致快照（[`BoardStore::snapshot_into`]）。
fn collect_process_materials(
    store: &BoardStore,
    workspace: &Path,
    root: &Path,
    all_dispatches: &[(String, DispatchRecord)],
    scope: ProcessScope,
    home: Option<&Path>,
    notes: &mut Vec<String>,
) -> Vec<String> {
    let process = root.join("process");
    if let Err(e) = std::fs::create_dir_all(&process) {
        notes.push(format!("过程材料：process/ 目录创建失败，整包缺席: {e}"));
        return vec![format!("`process/` — 创建失败，过程材料整包缺席（{e}）")];
    }
    let mut bullets = Vec::new();

    // task_id → issue 编号（同 task_id 多派发行后写覆盖，键一致无碍）。
    let task_issue: BTreeMap<&str, &str> = all_dispatches
        .iter()
        .map(|(number, d)| (d.task_id.as_str(), number.as_str()))
        .collect();

    // 会话/溢出材料的收录键：派发会话键直接从 dispatches 导出。
    let mut session_keys: BTreeSet<String> = all_dispatches
        .iter()
        .map(|(_, d)| format!("board_dispatch/{}", d.task_id))
        .collect();

    // ---- ① llm 报文 → llm_calls/ + INDEX.tsv ----
    // 换锚（批次 4）：home 在场 → 源 = `home/llm/`（批次 2 起项目链
    // 全轮次物理收拢于此；缺席 = 零匹配收录情况，**不回落平面旧锚**——
    // 新旧锚混收会造假象）；home 缺席（存量项目）→ 平面 request_logs 旧锚。
    let (llm_src, home_sourced) = match home {
        Some(h) => (h.join("llm"), true),
        None => (workspace.join("logs").join("request_logs"), false),
    };
    let mut llm_calls_written = false;
    if llm_src.is_dir() {
        let llm_calls = process.join("llm_calls");
        bullets.push(if home_sourced {
            "`process/llm_calls/` 收录口径：项目会话 home/llm/ 全量轮次——派发执行按 dispatch task_id 精确锚定；master/评审轮次物理归因本 home（单树/整项目同口径收录）".into()
        } else {
            match scope {
                ProcessScope::ProjectWide => "`process/llm_calls/` 收录口径：派发调用按 dispatch task_id 精确锚定；master 侧轮次（planner 拆解/评审/重规划等）按 chat_id 前缀收录——无单据级锚，多项目并行期需对照 timeline 时间戳甄别".into(),
                ProcessScope::DispatchAnchored => "`process/llm_calls/` 收录口径：仅收派发执行调用（task_id 精确锚定）；master 侧轮次不在本档案——整项目导出（CLI `dossier export --project-id <id>` / WSAPI `dossier.export`）含".into(),
            }
        });
        let mut index_rows: Vec<(String, String, &'static str, String)> = Vec::new();
        let mut skipped: BTreeMap<&'static str, usize> = BTreeMap::new();
        let (mut dispatch_llm_n, mut master_llm_n) = (0usize, 0usize);
        match std::fs::read_dir(&llm_src) {
            Err(e) => notes.push(format!("过程材料：llm 报文源目录读取失败: {e}")),
            Ok(rd) => {
                let mut entries: Vec<std::fs::DirEntry> = match rd.collect::<Result<Vec<_>, _>>() {
                    Ok(v) => v,
                    Err(e) => {
                        notes.push(format!("过程材料：llm 报文源目录遍历失败: {e}"));
                        Vec::new()
                    }
                };
                // read_dir 顺序是平台实现细节，显式排序（模块纪律）。
                entries.sort_by_key(|e| e.file_name());
                for entry in entries {
                    if !entry.path().is_dir() {
                        continue;
                    }
                    let Ok(name) = entry.file_name().into_string() else {
                        continue;
                    };
                    let Some(chat_id) = parse_request_chat_id(&entry.path()) else {
                        *skipped.entry("无 Chat ID 行").or_default() += 1;
                        continue;
                    };
                    match classify_process_chat(&chat_id, &task_issue, scope, home_sourced) {
                        ProcessChat::Skip { reason } => {
                            *skipped.entry(reason).or_default() += 1;
                        }
                        ProcessChat::Collect { stage, issue } => {
                            let is_master = issue.is_none();
                            if is_master {
                                // uuid 只存在于 chat_id——回填会话收录键。
                                session_keys.insert(chat_id.clone());
                            }
                            if copy_dir_best_effort(
                                &entry.path(),
                                &llm_calls.join(&name),
                                "llm_calls",
                                notes,
                            ) {
                                if is_master {
                                    master_llm_n += 1;
                                } else {
                                    dispatch_llm_n += 1;
                                }
                                index_rows.push((name, chat_id, stage, issue.unwrap_or_default()));
                            }
                        }
                    }
                }
            }
        }
        // INDEX.tsv 恒写（源目录在场即有索引产物；空表 = 导出时点无匹配）。
        // 目录先行创建（BUG-20261202-028①）：零匹配时上方无任何拷贝，
        // llm_calls/ 从未被 copy_dir_sorted 建出——裸 fs::write 父目录缺席
        // 恒失败，README 宣称「INDEX.tsv 为归属索引」而盘上无产物 +
        // notes 出现假缺口（与「零匹配是收录情况不是缺口」承诺矛盾）。
        let tsv = {
            let mut tsv = String::from("dir\tchat_id\tstage\tissue\n");
            for (dir, chat, stage, issue) in &index_rows {
                // 字段消毒（BUG-20261202-028②）：chat_id 是 **Chat ID** 行
                // 的原样 value（外部通道轮次的 chat_id 部分外部可控；home
                // 全收臂防批次 2 收拢缺口），tab/CR 直拼会错位移列——
                // usage.csv 的 CSV 注入前科（BUG-20261024-06）在 TSV 写手
                // 重犯。dir/stage/issue 现实面安全（OS 文件名/静态字面量/
                // NB-N 白名单），统一走消毒是防御深度零成本。
                tsv.push_str(&format!(
                    "{}\t{}\t{}\t{}\n",
                    nemesis_utils::sanitize::sanitize_tsv(dir),
                    nemesis_utils::sanitize::sanitize_tsv(chat),
                    nemesis_utils::sanitize::sanitize_tsv(stage),
                    nemesis_utils::sanitize::sanitize_tsv(issue),
                ));
            }
            tsv
        };
        let write_result = std::fs::create_dir_all(&llm_calls)
            .and_then(|()| std::fs::write(llm_calls.join("INDEX.tsv"), &tsv));
        if let Err(e) = write_result {
            notes.push(format!("过程材料：INDEX.tsv 写盘失败: {e}"));
        }
        bullets.push(format!(
            "`process/llm_calls/` — 每轮 LLM 调用完整报文：收录 {} 个调用目录（派发执行 {dispatch_llm_n} / master 轮次 {master_llm_n}），`INDEX.tsv` 为归属索引",
            dispatch_llm_n + master_llm_n
        ));
        if !skipped.is_empty() {
            let detail = skipped
                .iter()
                .map(|(reason, n)| format!("{reason}：{n} 个"))
                .collect::<Vec<_>>()
                .join("，");
            bullets.push(format!("llm_calls 不归属跳过：{detail}"));
        }
        llm_calls_written = true;
    }
    if !llm_calls_written {
        bullets.push(if home_sourced {
            "`process/llm_calls/` — 源 home/llm/ 缺席（项目链轮次尚未产生）：无 LLM 调用报文".into()
        } else {
            "`process/llm_calls/` — 源 `logs/request_logs/` 缺席（未产生或已清扫）：无 LLM 调用报文"
                .into()
        });
    }

    // ---- ② session_logs → sessions/（meta/jsonl 在场即收）----
    let session_logs = workspace.join("logs").join("session_logs");
    let mut session_files = 0usize;
    if session_logs.is_dir() && !session_keys.is_empty() {
        let dst = process.join("sessions");
        // 单文件拷贝不建父目录（copy_dir_sorted 才会）——先建一次。
        if let Err(e) = std::fs::create_dir_all(&dst) {
            notes.push(format!("过程材料：sessions 目录创建失败: {e}"));
        } else {
            for key in &session_keys {
                let safe = nemesis_utils::sanitize::sanitize_path_segment(key);
                for tail in ["jsonl", "meta.json"] {
                    let file_name = format!("{safe}.{tail}");
                    let src = session_logs.join(&file_name);
                    if src.is_file()
                        && copy_file_best_effort(&src, &dst.join(&file_name), "sessions", notes)
                    {
                        session_files += 1;
                    }
                }
            }
        }
    }
    bullets.push(match session_files {
        0 => "`process/sessions/` — 源 `logs/session_logs/` 无匹配会话文件（派发/子代理会话通常只有工具调用统计 meta；对话正文不落盘，过程在 llm_calls 报文里）".into(),
        n => format!("`process/sessions/` — 会话统计/记录 {n} 件（按 chat_id 消毒名匹配；对话正文不落盘，过程在 llm_calls 报文里）"),
    });

    // ---- ③ spill → spill/（工具输出溢出存档全文）----
    // home 在场 → 源 = `home/spill/`（批次 2 spill 归属收拢位；缺席 =
    // 零匹配，不回落平面旧锚）；home 缺席（存量）→ 平面 logs/spill/。
    let spill_root = match home {
        Some(h) => h.join("spill"),
        None => workspace.join("logs").join("spill"),
    };
    let mut spill_dirs = 0usize;
    if spill_root.is_dir() && !session_keys.is_empty() {
        let dst = process.join("spill");
        for key in &session_keys {
            let safe = nemesis_utils::sanitize::sanitize_path_segment(key);
            let src = spill_root.join(&safe);
            if src.is_dir() && copy_dir_best_effort(&src, &dst.join(&safe), "spill", notes) {
                spill_dirs += 1;
            }
        }
    }
    bullets.push(match spill_dirs {
        0 => format!(
            "`process/spill/` — 源 {} 无匹配会话目录（工具输出溢出存档按会话分目录）",
            spill_root.display()
        ),
        n => format!(
            "`process/spill/` — 工具输出溢出存档 {n} 个会话目录（run_checks 等超长输出全文）"
        ),
    });

    // ---- ④ delivery_quarantine → delivery_quarantine/（污染证据）----
    // 落盘命名 = logs/delivery_quarantine/{task_id}（本机派发隔离面）；
    // 历史残留可能是消毒名——原名/消毒名双候选探测，按实际目录名收。
    let quarantine_root = workspace.join("logs").join("delivery_quarantine");
    let mut quarantine_dirs = 0usize;
    if quarantine_root.is_dir() && !all_dispatches.is_empty() {
        let dst = process.join("delivery_quarantine");
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for (_, d) in all_dispatches {
            let mut candidates = vec![d.task_id.clone()];
            let safe = nemesis_utils::sanitize::sanitize_path_segment(&d.task_id);
            if safe != d.task_id {
                candidates.push(safe);
            }
            for cand in candidates {
                let src = quarantine_root.join(&cand);
                if src.is_dir()
                    && seen.insert(cand.clone())
                    && copy_dir_best_effort(&src, &dst.join(&cand), "delivery_quarantine", notes)
                {
                    quarantine_dirs += 1;
                }
            }
        }
    }
    bullets.push(match quarantine_dirs {
        0 => "`process/delivery_quarantine/` — 源 `logs/delivery_quarantine/` 无本项目隔离目录（交付卫生闸零触发）".into(),
        n => format!("`process/delivery_quarantine/` — 交付卫生闸隔离区 {n} 个任务目录（污染证据）"),
    });

    // ---- ⑤ board.db 一致快照 ----
    match store.snapshot_into(&process.join("board.db")) {
        Ok(()) => bullets.push(
            "`process/board.db` — 看板库导出时点一致快照（VACUUM INTO；可直接 sqlite 打开查询）"
                .into(),
        ),
        Err(e) => {
            notes.push(format!("过程材料：board.db 快照失败: {e}"));
            bullets.push("`process/board.db` — 快照失败（见缺口注记）".into());
        }
    }

    bullets
}

/// 递归拷贝目录（read_dir 结果显式排序；只拷常规文件与子目录）。
fn copy_dir_sorted(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("创建目录 {} 失败: {e}", dst.display()))?;
    let mut entries: Vec<std::fs::DirEntry> = std::fs::read_dir(src)
        .map_err(|e| format!("读目录 {} 失败: {e}", src.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("遍历目录 {} 失败: {e}", src.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let target = dst.join(e.file_name());
        // 目录符号链接跳过。file_type() 不穿越链接——
        // 旧代码 p.is_dir() 跟随链接，链接环下整子树以「loop\loop\...」
        // 假路径重复拷贝，直到 OS 路径长度上限才收敛。
        if e.file_type().map(|t| t.is_symlink()).unwrap_or(false) && p.is_dir() {
            continue;
        }
        if p.is_dir() {
            copy_dir_sorted(&p, &target)?;
        } else if p.is_file() {
            std::fs::copy(&p, &target)
                .map_err(|err| format!("拷贝 {} 失败: {err}", p.display()))?;
        }
    }
    Ok(())
}

/// 目录树下任意深度存在名为 `name` 的子目录（执行档案落位核对用；
/// ingest 布局是 records/<issue>/execution/<ts>/，深度探测不依赖层数）。
fn walk_has_dir(root: &Path, name: &str) -> bool {
    let Ok(rd) = std::fs::read_dir(root) else {
        return false;
    };
    let mut entries: Vec<std::fs::DirEntry> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        // 链接条目不下探（同上环防护）
        if e.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
            continue;
        }
        if !p.is_dir() {
            continue;
        }
        if e.file_name() == name {
            return true;
        }
        if walk_has_dir(&p, name) {
            return true;
        }
    }
    false
}

/// 导出目录原子认领（BUG-20261230-004 + BUG-20261230-008）：`{base}` 已被
/// 占用时追加 `_2`/`_3`… 后缀，以 **`create_dir` 原子认领**（mkdir 在
/// Windows/Unix 均原子——空闲则建成、被占则 AlreadyExists 失败）取第一个
/// 空闲路径并占住。绝不复用已存在目录（导出只写不清，复用会混入外来
/// 残留）。004 首版的 exists 轮询把「判存在」与「认领」拆成两步，CLI/
/// WSAPI 双入口并发导出（双 dashboard 连接 / CLI 与 gateway 并行）可双双
/// 穿过窗口落同一目录混写——原子认领消除该窗口（008）。
fn claim_free_dir(out_root: &Path, base: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(out_root).map_err(|e| format!("创建档案目录失败: {e}"))?;
    let mut root = out_root.join(base);
    let mut seq = 2u32;
    loop {
        match std::fs::create_dir(&root) {
            Ok(()) => return Ok(root),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                root = out_root.join(format!("{base}_{seq}"));
                seq += 1;
            }
            Err(err) => return Err(format!("创建档案目录失败: {err}")),
        }
    }
}

/// jsonl 落盘（按 issue 编号**数值**序 = 跨 issue 稳定时间线；同 crate
/// 其余出口（任务树/timeline）同一 convention——直排字典序在 N≥10 错乱
///（"NB-10" < "NB-2"），单一真相源 [`crate::models::issue_number_sort_key`]。
/// 单据内部保持 store 返回序（活动/评论/派发各自的时间线序）——sort 稳定）。
fn write_jsonl<T>(
    path: &Path,
    rows: &[(String, T)],
    render: impl Fn(&(String, T)) -> serde_json::Value,
) -> Result<(), String> {
    let mut sorted: Vec<&(String, T)> = rows.iter().collect();
    sorted.sort_by(|a, b| {
        crate::models::issue_number_sort_key(&a.0).cmp(&crate::models::issue_number_sort_key(&b.0))
    });
    let mut body = String::new();
    for row in sorted {
        body.push_str(&render(row).to_string());
        body.push('\n');
    }
    std::fs::write(path, body).map_err(|e| format!("写 {} 失败: {e}", path.display()))
}

/// unix 秒 → 本地时间字符串（board.db 全部时刻 = Utc timestamp 秒）。
fn fmt_ts(secs: i64) -> String {
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| secs.to_string())
}

/// 人读时间线：每单一段 + 合并事件流。U-C起与 WSAPI
/// `board.timeline` 复用同一聚合入口 [`timeline::collect_issue_timeline`]——
/// 收口导出与运行态查询不两套逻辑。事件按 (ts, source_rank)
/// 统一时间排序（旧实现档案事件恒排最前的分层序已随同源化消除）。
fn render_timeline(
    store: &BoardStore,
    by_id: &BTreeMap<i64, &Issue>,
    issues: &[Issue],
    archive_root: Option<&Path>,
) -> Result<String, String> {
    use crate::timeline::{TimelineEvent, collect_issue_timeline};
    use std::fmt::Write as _;
    let _ = by_id;
    let mut out = String::new();
    let _ = writeln!(out, "# 任务时间线");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "> 时刻全部为 master 本机时间；原始 jsonl 在 `audit/`。"
    );

    // 项目档案 timeline.jsonl 按 issue 聚合（存在才读；坏行跳过——投影
    // 文件允许手改，不因一行坏 JSON 拒绝整个档案）。转成结构化事件后
    // 经 extra 注入聚合入口。
    let mut archive_events: BTreeMap<String, Vec<TimelineEvent>> = BTreeMap::new();
    if let Some(arch) = archive_root
        && let Ok(raw) = std::fs::read(arch.join("timeline.jsonl"))
    {
        // 逐行解码（BUG-20261222-006）：撕裂尾劈中多字节字符只损失该行，
        // 不整文件读失败静默吞掉整段档案时间线。坏 JSON 行照旧跳过
        //（投影文件允许手改，不因一行坏 JSON 拒绝整个档案）。
        let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
        for line in &lines {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let Some(issue) = v.get("issue").and_then(|x| x.as_str()) else {
                continue;
            };
            let ts_text = v
                .get("ts")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            archive_events
                .entry(issue.to_string())
                .or_default()
                .push(TimelineEvent {
                    ts: crate::timeline::parse_ts_to_epoch(&ts_text),
                    source: "archive",
                    kind: v
                        .get("kind")
                        .and_then(|x| x.as_str())
                        .unwrap_or("?")
                        .to_string(),
                    actor: String::new(),
                    summary: v
                        .get("summary")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    detail: None,
                });
        }
    }

    for issue in issues {
        let _ = writeln!(
            out,
            "\n## {} {}  `[{}]`",
            issue.number,
            // BUG-20261210-003：timeline 标题行同族补消毒——换行标题把标题行
            // 拆成正文行（create_issue 只查 trim 非空，036 已证可入）。
            nemesis_utils::sanitize::md_table_cell(&issue.title),
            issue.status
        );

        let extra = archive_events
            .get(&issue.number)
            .cloned()
            .unwrap_or_default();
        let events = collect_issue_timeline(store, issue.id, extra);
        if events.is_empty() {
            let _ = writeln!(out, "\n（无记录）");
        }
        for ev in events {
            let _ = writeln!(out, "{}", render_timeline_line(&ev));
        }
    }
    Ok(out)
}

/// 结构化事件 → 人读 markdown 行（图标按源；时刻 = master 本机时间）。
fn render_timeline_line(ev: &crate::timeline::TimelineEvent) -> String {
    let ts = fmt_ts(ev.ts);
    // BUG-20261210-008：timeline 正文行插值统一走 md_table_cell 消毒——
    // dispatch/archive summary 内嵌 worker 名（announce/peers 无字符集校验，
    // 003 修复注释亲证 R76 同源），换行标题/派发名把正文行拆成独立行（markdown
    // 结构污染）。与 003 的 timeline `##` 标题行同一消毒纪律（正文上下文复用
    // md_table_cell，`\|` 渲染还原为 `|` 无视觉差异）。评论 summary 为首行
    // 截断天然无换行，actor/summary 同纪律照消（author id 与首行内 `|`/`\r`
    // 同族严谨度）。
    match ev.source {
        "comment" => format!(
            "- `{}` 💬[{}]（{}）{}",
            ts,
            nemesis_utils::sanitize::md_table_cell(&ev.kind),
            nemesis_utils::sanitize::md_table_cell(&ev.actor),
            nemesis_utils::sanitize::md_table_cell(&ev.summary)
        ),
        "dispatch" => format!(
            "- `{}` 📤 {}",
            ts,
            nemesis_utils::sanitize::md_table_cell(&ev.summary)
        ),
        "archive" => format!(
            "- `{}` **{}** {}",
            ts,
            nemesis_utils::sanitize::md_table_cell(&ev.kind),
            nemesis_utils::sanitize::md_table_cell(&ev.summary)
        ),
        // activity / cluster_task / continuation 及未来新增源：机械行形态。
        _ => {
            let detail = ev.detail.as_deref().unwrap_or("");
            format!(
                "- `{}` **{}**（{}）{}",
                ts,
                nemesis_utils::sanitize::md_table_cell(&ev.kind),
                nemesis_utils::sanitize::md_table_cell(&ev.actor),
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", nemesis_utils::sanitize::md_table_cell(detail))
                }
            )
        }
    }
}

/// README 总览。
fn render_readme(
    store: &BoardStore,
    issues: &[Issue],
    title: &str,
    notes: &[String],
    usage_rows: &[(String, String, i64, i64, Option<i64>)],
    report_written: bool,
    process_bullets: &[String],
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(out, "# 任务档案：{title}",);
    let _ = writeln!(
        out,
        "\n生成于 {}（master 本机时间）。自包含导出：离线可读，不依赖系统在线。",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
    );

    // 项目信息。
    if let Some(pid) = issues.iter().find_map(|i| i.project_id)
        && let Ok(p) = store.get_project(pid)
    {
        let _ = writeln!(
            out,
            "\n## 项目\n\n- {}（状态 {}，id {}）",
            // BUG-20261210-003：项目名用户可控，同族补消毒（换行拆行）。
            nemesis_utils::sanitize::md_table_cell(&p.name),
            p.status,
            p.id
        );
    }

    let _ = writeln!(out, "\n## 任务树\n");
    let _ = writeln!(out, "| 编号 | 状态 | 优先级 | 指派 | 标题 |");
    let _ = writeln!(out, "|---|---|---|---|---|");
    for i in issues {
        let assignee = match (&i.assignee, &i.assignee_id) {
            (Some(a), Some(id)) => format!("{a}/{id}"),
            _ => "-".into(),
        };
        let _ = writeln!(
            out,
            "| {} | {} | P{} | {} | {} |",
            i.number,
            i.status,
            i.priority,
            // BUG-20261210-003：assignee（worker/节点名用户可控，R76 已证无
            // 字符集校验）与标题同表同险——`|` 破列、换行拆行；036 只修了
            // 标题列漏了相邻指派列（横向扫描不完整）。消毒统一走
            // nemesis_utils::sanitize::md_table_cell（单一真相源）。
            nemesis_utils::sanitize::md_table_cell(&assignee),
            // BUG-20261209-036：标题可含换行（create_issue 只查 trim 非空），
            // 只转义 `|` 漏 `\n`/`\r`——README 任务树表被拆行破表。消毒统一
            // 走 nemesis_utils::sanitize::md_table_cell（与 wrapup 同源）。
            nemesis_utils::sanitize::md_table_cell(&i.title)
        );
    }

    let total_in: i64 = usage_rows.iter().map(|(_, _, i, _, _)| *i).sum();
    let total_out: i64 = usage_rows.iter().map(|(_, _, _, o, _)| *o).sum();
    let _ = writeln!(
        out,
        "\n## 用量\n\n- 记录到账的任务 {} 个：input {total_in} + output {total_out} = {} tokens（明细 usage.csv）",
        usage_rows.len(),
        total_in + total_out
    );

    if !notes.is_empty() {
        let _ = writeln!(out, "\n## 缺口注记\n");
        for n in notes {
            // BUG-20261230-025：缺口注记内嵌派发 worker 名（用户自设节点名，
            // 无字符集校验）——渲染汇点统一消毒，防换行拆行。
            let _ = writeln!(out, "- ⚠ {}", nemesis_utils::sanitize::md_table_cell(n));
        }
    }

    let _ = writeln!(out, "\n## 目录说明\n");
    let _ = writeln!(
        out,
        "- `timeline.md` — 人读时间线（活动/评论/派发/项目档案事件合并）"
    );
    let _ = writeln!(
        out,
        "- `audit/*.jsonl` — 原始记录全量（activities / comments / dispatches）"
    );
    let _ = writeln!(
        out,
        "- `records/` — 项目档案中本任务的执行档案（worker 逐轮 LLM 原文 + 交付）"
    );
    let _ = writeln!(
        out,
        "- `inbox-unplaced/` — 收件箱里尚未安置的执行档案（诚实可见）"
    );
    let _ = writeln!(out, "- `usage.csv` — per-task token 用量");
    if report_written {
        let _ = writeln!(
            out,
            "- `report.md` — 项目汇报包（做了什么/替决假设/迷路报告/行为闸/预算/复核清单/八步执行记录）"
        );
    }

    // 过程材料节：收录口径 + 各子源收录情况（由收集器生成，缺席/零匹配
    // 也是状态行不是缺口）。
    let _ = writeln!(out, "\n## 过程材料（process/）\n");
    for b in process_bullets {
        // BUG-20261230-025：收录情况行含本机路径（spill 源目录 display）
        // ——汇点统一折行，一个子源恒占一行。
        let _ = writeln!(out, "- {}", nemesis_utils::sanitize::md_single_line(b));
    }
    out
}

/// 档案目录名片段：编号原样（NB-N 形态安全），项目名已经 sanitize。
fn format_dossier_title(number: &str) -> String {
    number
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
