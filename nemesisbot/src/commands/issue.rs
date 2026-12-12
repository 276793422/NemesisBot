//! Issue command — managed-agent 看板 CLI。
//!
//! 直接操作与 gateway 共享的 SQLite store（`{workspace}/board/board.db`，
//! WAL + busy_timeout 支持多进程并发）。issue 参数接受人读编号（``）。

use crate::common;
use anyhow::Result;
use nemesis_board::BoardStore;
use nemesis_board::assignment::{Actor, AssignmentType};
use nemesis_board::models::{ExecutionTier, IssueFilter, IssueStatus, NewComment, NewIssue};

#[derive(clap::Subcommand)]
pub enum IssueAction {
    /// Create a new issue
    Create {
        /// Issue title (required)
        title: String,
        /// Description
        #[arg(long, default_value = "")]
        description: String,
        /// Priority: 0=low 1=medium 2=high 3=urgent
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(i32).range(0..=3))]
        priority: i32,
        /// Assignee as `type:id` (e.g. `worker:node-b`) or bare `manager_self`
        #[arg(long)]
        assignee: Option<String>,
        /// Project id
        #[arg(long)]
        project_id: Option<i64>,
        /// Acceptance criteria
        #[arg(long)]
        accept: Option<String>,
        /// Execution team tier: local | cluster（缺省 = 继承项目档）
        #[arg(long)]
        execution: Option<String>,
    },
    /// List issues (optionally filtered)
    List {
        /// Filter by status (backlog/todo/in_progress/in_review/done/blocked/cancelled)
        #[arg(long)]
        status: Option<String>,
        /// Filter by assignee as `type:id`
        #[arg(long)]
        assignee: Option<String>,
        /// Substring match on number/title
        #[arg(long)]
        query: Option<String>,
        /// Filter by project id
        #[arg(long)]
        project_id: Option<i64>,
    },
    /// Show one issue (number like, or numeric id) with comments/activity
    Get { issue: String },
    /// Assign (or with `--clear`, unassign) an issue
    Assign {
        issue: String,
        /// Assignee as `type:id` (e.g. `worker:node-b`) or bare `manager_self`
        #[arg(long)]
        assignee: Option<String>,
        /// Clear the assignee
        #[arg(long)]
        clear: bool,
    },
    /// Transition issue status (state machine enforced)
    Status { issue: String, status: String },
    /// 改执行团队档（看板执行团队双档）：tier = local | cluster | inherit
    /// （inherit = 清除显式覆盖回继承项目档；仅 backlog/todo 可改，在途必拦）
    Execution { issue: String, tier: String },
    /// Reopen a cancelled issue back to backlog (state machine's only
    /// terminal exit; audit comment is appended automatically)
    Reopen { issue: String },
    /// Add a comment to an issue
    Comment { issue: String, content: String },
    /// List projects
    Projects,
    /// Issue counts by status
    Stats,
}

/// Parse `type:id` / bare `manager_self` into (AssignmentType, id).
fn parse_assignee(s: &str) -> Result<(AssignmentType, String)> {
    if let Some((t, id)) = s.split_once(':') {
        let at = AssignmentType::from_str(t).ok_or_else(|| {
            anyhow::anyhow!("未知 assignee 类型: {t}（可选 manager_self/worker）")
        })?;
        if id.trim().is_empty() {
            anyhow::bail!("assignee id 不能为空（格式 type:id）");
        }
        Ok((at, id.to_string()))
    } else if s == "manager_self" {
        Ok((AssignmentType::ManagerSelf, "local".to_string()))
    } else {
        anyhow::bail!("assignee 格式应为 type:id（如 worker:node-b）或裸 manager_self")
    }
}

/// BoardStore 返回 `Result<_, String>` → anyhow（`?` 无法隐式转换）。
fn err(e: String) -> anyhow::Error {
    anyhow::Error::msg(e)
}

/// 归档停车档案（恢复类动作成功后，BUG-20261212-061）。CLI 进程未装配
/// 进程级工作区槽 → 直传本命令的工作区根调可测内核（无档案 = no-op）。
fn archive_parking_handoff(local: bool, issue_number: &str) {
    let ws = common::workspace_path(&common::resolve_home(local));
    nemesis_workflow_core::funnel::archive_handoff_best_effort_in(&ws, issue_number);
}

fn open_store(local: bool) -> Result<BoardStore> {
    let home = common::resolve_home(local);
    let db = common::workspace_path(&home).join("board").join("board.db");
    BoardStore::open(&db, "NB").map_err(|e| anyhow::anyhow!("打开看板库失败: {e}"))
}

/// Resolve `` / `1` → issue id.
fn resolve_issue_id(store: &BoardStore, spec: &str) -> Result<i64> {
    let trimmed = spec.trim();
    if let Ok(id) = trimmed.parse::<i64>() {
        return Ok(id);
    }
    let issue = store.get_issue_by_number(trimmed).map_err(|e| {
        // store 错误原文透传（dossier.rs 同款形态）：not-found 时 store
        // 自述「issue NB-9 not found」，真 store 错误（BUSY/库损坏/行反
        // 序列化）带真实根因——此前 |_| 把任何失败都捏造成「找不到」。
        anyhow::anyhow!("读取 issue {trimmed} 失败: {e}（支持编号 NB-1 或数字 id）")
    })?;
    Ok(issue.id)
}

fn print_issue(issue: &nemesis_board::Issue) {
    let assignee = match (&issue.assignee, &issue.assignee_id) {
        (Some(a), Some(id)) => format!("{a}/{id}"),
        _ => "-".to_string(),
    };
    // 执行团队档：显式值直出；None = 未表态（继承项目档，生效档位随项目）。
    let execution = issue
        .execution
        .map(|t| t.as_str().to_string())
        .unwrap_or_else(|| "继承".to_string());
    println!(
        "#{} [{}] P{} {} — {}（创建者 {}/{}）团队:{}",
        issue.number,
        issue.status,
        issue.priority,
        issue.title,
        assignee,
        issue.creator.kind,
        issue.creator.id,
        execution
    );
}

pub fn run(action: IssueAction, local: bool) -> Result<()> {
    let store = open_store(local)?;
    let actor = Actor::admin("cli");
    match action {
        IssueAction::Create {
            title,
            description,
            priority,
            assignee,
            project_id,
            accept,
            execution,
        } => {
            // 执行团队档：显式值词表校验（unknown loud 拒绝）；缺省 = 未表态
            // 继承项目档（NULL 落库）。写入走收口单点 setter（新建单恒
            // backlog/todo，窗口闸必过）。
            let tier = execution
                .as_deref()
                .map(|s| {
                    ExecutionTier::from_str(s).ok_or_else(|| {
                        anyhow::anyhow!("未知 execution 档位: {s}（合法值：local/cluster）")
                    })
                })
                .transpose()?;
            let mut ni = NewIssue {
                title,
                description,
                priority,
                project_id,
                acceptance_criteria: accept,
                creator: actor.clone(),
                ..NewIssue::default()
            };
            if let Some(a) = assignee {
                let (at, aid) = parse_assignee(&a)?;
                ni.assignee = Some(at);
                ni.assignee_id = Some(aid);
            }
            let mut issue = store.create_issue(ni).map_err(err)?;
            if let Some(t) = tier {
                issue = store
                    .set_issue_execution(issue.id, Some(t), &actor)
                    .map_err(err)?;
            }
            println!("已创建 {}", issue.number);
            print_issue(&issue);
        }
        IssueAction::List {
            status,
            assignee,
            query,
            project_id,
        } => {
            let filter = IssueFilter {
                status: status
                    .as_deref()
                    .map(|s| {
                        IssueStatus::from_str(s).ok_or_else(|| anyhow::anyhow!("未知 status: {s}"))
                    })
                    .transpose()?,
                assignee: assignee.as_deref().map(parse_assignee).transpose()?,
                project_id,
                priority: None,
                query,
                // CLI 是管理面：全量可见（含取消/hidden/归档项目单）。
                ..Default::default()
            };
            let issues = store.list_issues(&filter).map_err(err)?;
            if issues.is_empty() {
                println!("（无匹配 issue）");
                return Ok(());
            }
            for issue in &issues {
                print_issue(issue);
            }
            println!("共 {} 条", issues.len());
        }
        IssueAction::Get { issue } => {
            let id = resolve_issue_id(&store, &issue)?;
            let issue = store.get_issue(id).map_err(err)?;
            print_issue(&issue);
            if !issue.description.is_empty() {
                println!("描述: {}", issue.description);
            }
            for c in store.list_comments(id).map_err(err)? {
                println!("  💬 [{}/{}] {}", c.author.kind, c.author.id, c.content);
            }
            for a in store.list_activity(id).map_err(err)? {
                println!(
                    "  🕘 {} {} {} {}",
                    a.created_at,
                    a.actor.kind,
                    a.action,
                    a.details.as_deref().unwrap_or("")
                );
            }
        }
        IssueAction::Assign {
            issue,
            assignee,
            clear,
        } => {
            let id = resolve_issue_id(&store, &issue)?;
            let (at, aid) = if clear {
                (None, None)
            } else {
                let a = assignee
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("需要 --assignee type:id 或 --clear"))?;
                let (t, i) = parse_assignee(a)?;
                (Some(t), Some(i))
            };
            let issue = store.assign_issue(id, at, aid, &actor).map_err(err)?;
            println!("已更新指派");
            print_issue(&issue);
        }
        IssueAction::Status { issue, status } => {
            let id = resolve_issue_id(&store, &issue)?;
            let to = IssueStatus::from_str(&status)
                .ok_or_else(|| anyhow::anyhow!("未知 status: {status}"))?;
            // 挑战挂起闸（BUG-20261212-061）：源单挑战处理中禁止人工翻状态，
            // 与 WSAPI issue.status / board_issue 工具同一单点谓词。
            let cur = store.get_issue(id).map_err(err)?;
            if nemesis_web::handlers::board::is_challenge_suspended(&store, &cur) {
                let num = nemesis_web::handlers::board::active_amendment_child(&store, id)
                    .map(|a| a.number)
                    .unwrap_or_default();
                return Err(anyhow::anyhow!(
                    "{}",
                    nemesis_web::handlers::board::challenge_suspended_status_error(&num)
                ));
            }
            let issue = store.transition_issue(id, to, &actor).map_err(err)?;
            println!("状态已转移");
            // 落定 = 恢复动作之一：归档停车档案（BUG-20261212-061，WSAPI
            // issue.status 同款；best-effort，失败只 WARN）。
            if matches!(to, IssueStatus::Done | IssueStatus::Cancelled) {
                archive_parking_handoff(local, &issue.number);
            }
            // 落定联动（终态死锁横扫补齐）：done/cancelled 走全仓单一出口
            // on_issue_settled（环节封存/父单同步/项目收口触发/级联阻塞-
            // 补派波），与 WSAPI issue.status / issue.move / board_issue
            // 工具同一落定语义。此前 CLI 直写 store 绕过联动（cascade.rs
            // 文档点名的已知边界）：父单悬挂黄字 / 下游依赖单死链 / 项目
            // 永不收口。CLI 进程不装配集群（cluster=None）= 集群侧动作
            // 诚实降级（无下行 task_cancel、补派自然停车），store-only
            // 联动（父单 sync/项目收口/级联阻塞/留痕）全生效。
            // cluster 未编译形态保持旧直写（联动面随 feature 进出）。
            #[cfg(feature = "cluster")]
            if matches!(to, IssueStatus::Done | IssueStatus::Cancelled) {
                let store = std::sync::Arc::new(store);
                let cascaded =
                    nemesis_web::handlers::board::on_issue_settled(&store, None, id, &actor);
                if !cascaded.is_empty() {
                    println!(
                        "已级联阻塞下游 {} 单：{}",
                        cascaded.len(),
                        cascaded.join("、")
                    );
                }
            }
            print_issue(&issue);
        }
        IssueAction::Execution { issue, tier } => {
            let id = resolve_issue_id(&store, &issue)?;
            // inherit = 清除显式覆盖回继承项目档（setter 的 None 臂）；
            // 其余值词表校验 loud 拒绝。窗口闸（backlog/todo）在 setter。
            let t = match tier.as_str().trim() {
                "inherit" => None,
                s => Some(ExecutionTier::from_str(s).ok_or_else(|| {
                    anyhow::anyhow!("未知档位: {s}（合法值：local/cluster/inherit）")
                })?),
            };
            let issue = store.set_issue_execution(id, t, &actor).map_err(err)?;
            match t {
                None => println!("已清除显式档位（回继承项目档）"),
                Some(v) => println!("执行团队已切换为 {}", v.as_str()),
            }
            print_issue(&issue);
        }
        IssueAction::Reopen { issue } => {
            let id = resolve_issue_id(&store, &issue)?;
            let issue = store.reopen_issue(id, &actor).map_err(err)?;
            // 重开 = 用户接手（恢复动作之一）：归档停车档案（BUG-20261212-061）。
            archive_parking_handoff(local, &issue.number);
            println!("已 reopen 回 backlog");
            print_issue(&issue);
        }
        IssueAction::Comment { issue, content } => {
            let id = resolve_issue_id(&store, &issue)?;
            let comment = store
                .add_comment(NewComment {
                    issue_id: id,
                    author: actor,
                    content,
                    parent_id: None,
                    ctype: nemesis_board::models::CommentType::Comment,
                })
                .map_err(err)?;
            println!("评论已添加");
            // （终判 👍/👎，计划 §8）：CLI 评论同过终判闸（与 WSAPI 同
            // 源语义）；失败 eprintln 不阻塞——反馈是增值动作。
            if let Err(e) = nemesis_board::process_final_verdict_comment(
                &store,
                id,
                comment.id,
                &comment.author.kind,
                &comment.content,
            ) {
                eprintln!("终判处理失败（不影响评论）：{e}");
            }
        }
        IssueAction::Projects => {
            for p in store.list_projects().map_err(err)? {
                println!("#{} [{}] {}（{}）", p.id, p.status, p.name, p.description);
            }
        }
        IssueAction::Stats => {
            for (st, n) in store.count_by_status().map_err(err)? {
                println!("{st}: {n}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod issue_tests;
