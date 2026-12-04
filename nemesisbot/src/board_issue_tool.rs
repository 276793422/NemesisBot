//! 全自动流转 /：`board_issue` 工具——主 agent 的看板建单 + AI 拆解入口。
//!
//! 产品语义「对 master 说一句话建单」：用户在对话里说「建个单把登录修了」，
//! LLM 调 `board_issue create`；「把 拆解发车」→ `board_issue plan`。
//!
//! 注册面：**仅主 agent**（`agent_factory.rs::build_agent_loop`；store 未装配
//! = 工具不注册）。cluster agent（worker）**不装**——worker 本地 board.db 是
//! dashboard 视图非权威，建单落不到 master 权威库（与 board_discuss 相反：
//! 发言经 RPC 上行即可，建单必须直写权威 store）。
//!
//! 复用：`create` 走 `nemesis_web::handlers::board::build_new_issue`
//! （WSAPI `issue.create` 同一解析/默认值）；`plan` 走同 crate 的
//! `execute_plan_chain`（WSAPI issue.plan / autopilot auto_plan / 项目
//! auto_start / 本工具四入口同一编排，含 auto_confirm 语义）。
//!
//! tier 策略：不进 `tier_allowed_tools`（与 board_discuss/cluster_rpc 同族，
//! 仅 Big/Unresolved 全量档可）；execute 内**显式 tier 闸**兜底（样板
//! `nemesis-web/src/handlers/cluster.rs::persona_generate`，拒 Mini）。

use std::sync::Arc;

use nemesis_agent::context::RequestContext;
use nemesis_board::assignment::Actor;

/// 工具注册名。
pub const TOOL_NAME: &str = "board_issue";

/// board_issue 工具：在权威看板上建单 / 触发 AI 拆解链。
pub struct BoardIssueTool {
    store: Arc<nemesis_board::BoardStore>,
    /// 集群引用（单节点 cluster.enabled=false 时 None——create/plan 仍可用，
    /// 派发诚实失败落系统评论，与 WSAPI issue.plan 同语义）。
    cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
    /// planner moderator 槽（gateway 级动态解析槽共享克隆；写者唯一 =
    /// AgentLoopServiceAdapter，agent 重启后解析到最新 loop）。
    moderator_slot: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    /// home 目录（`board.plan.auto_confirm` 旗标现读）。
    home: std::path::PathBuf,
    /// SSE 事件 hub（plan_ready/plan_failed 推送；None = 不推）。
    hub: Option<Arc<nemesis_web::events::EventHub>>,
}

impl BoardIssueTool {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: Arc<nemesis_board::BoardStore>,
        cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
        moderator_slot: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
        home: std::path::PathBuf,
        hub: Option<Arc<nemesis_web::events::EventHub>>,
    ) -> Self {
        Self {
            store,
            cluster,
            moderator_slot,
            home,
            hub,
        }
    }

    /// 解析后的 moderator loop（tier 闸 + plan 链共用）。
    fn moderator(&self) -> Result<Arc<nemesis_agent::r#loop::AgentLoop>, String> {
        self.moderator_slot
            .read()
            .clone()
            .ok_or_else(|| "board 服务未就绪（moderator agent 未运行），请稍后再试".to_string())
    }

    /// 建单/拆解的操作者身份：集群节点 id（单机 = "master"）。
    fn actor(&self) -> Actor {
        match &self.cluster {
            Some(c) => Actor::agent(c.node_id()),
            None => Actor::agent("master"),
        }
    }

    /// issue 引用 → Issue：纯数字 = DB id；`NB-<n>` = 单号。
    fn resolve_issue(&self, issue_ref: &str) -> Result<nemesis_board::Issue, String> {
        let r = issue_ref.trim();
        if let Some(n) = r.strip_prefix("NB-").or_else(|| r.strip_prefix("nb-")) {
            return self.store.get_issue_by_number(&format!("NB-{n}"));
        }
        r.parse::<i64>()
            .map_err(|_| format!("issue 引用 {r:?} 无法识别（应为数字 id 或 NB-<n> 单号）"))
            .and_then(|id| self.store.get_issue(id))
    }
}

/// 解析后的子命令（execute 内部；独立成纯函数便于单测）。
#[derive(Debug)]
pub(crate) enum BoardIssueCommand {
    Create {
        title: String,
        description: String,
        acceptance_criteria: Option<String>,
        priority: Option<i32>,
        project_id: Option<i64>,
    },
    Plan {
        issue_ref: String,
    },
    Status {
        issue_ref: String,
        status: String,
    },
    RetriggerReview {
        issue_ref: String,
    },
}

/// args JSON → 结构化子命令（缺字段 / 空 title / 非法 priority 一律诚实报错
/// ——args_validator 兜的是 schema 层，语义层这里自己守）。
pub(crate) fn parse_board_issue_args(args: &str) -> Result<BoardIssueCommand, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("invalid JSON args: {e}"))?;
    let sub = v
        .get("subcommand")
        .and_then(|x| x.as_str())
        .ok_or("missing field: subcommand (expected \"create\" or \"plan\")")?;
    match sub {
        "create" => {
            let title = v
                .get("title")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() {
                return Err("create requires a non-empty title".to_string());
            }
            let description = v
                .get("description")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let acceptance_criteria = v
                .get("acceptance_criteria")
                .and_then(|x| x.as_str())
                .map(str::to_string);
            // BUG-20261125-080：校验逻辑收拢到 nemesis-board 单一真相源
            // （parse_priority），与 WSAPI build_new_issue 同源——此前这里
            // 是独立手写副本，与 WSAPI 裸 cast 位点文案/范围双实现漂移。
            let priority = nemesis_board::models::priority::parse_priority(v.get("priority"))?;
            let project_id = v.get("project_id").and_then(|x| x.as_i64());
            Ok(BoardIssueCommand::Create {
                title,
                description,
                acceptance_criteria,
                priority,
                project_id,
            })
        }
        "plan" => {
            let issue_ref = v
                .get("issue")
                .and_then(|x| x.as_str())
                .or_else(|| v.get("issue_id").and_then(|x| x.as_str()))
                .unwrap_or("")
                .trim()
                .to_string();
            if issue_ref.is_empty() {
                return Err("plan requires \"issue\" (numeric id or NB-<n>)".to_string());
            }
            Ok(BoardIssueCommand::Plan { issue_ref })
        }
        "status" => {
            let issue_ref = v
                .get("issue")
                .and_then(|x| x.as_str())
                .or_else(|| v.get("issue_id").and_then(|x| x.as_str()))
                .unwrap_or("")
                .trim()
                .to_string();
            if issue_ref.is_empty() {
                return Err("status requires \"issue\" (numeric id or NB-<n>)".to_string());
            }
            // 只放行终态转移（done/cancelled）：联动面（父单同步/补派波/
            // 级联取消/封存）只在这两个落定点触发；非终态推列是人工编排
            // 语义，走 Dashboard 拖拽，agent 无需。
            let status = v
                .get("status")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if !matches!(status.as_str(), "done" | "cancelled") {
                return Err(format!(
                    "status requires \"done\" or \"cancelled\" (got {status:?})"
                ));
            }
            Ok(BoardIssueCommand::Status { issue_ref, status })
        }
        "retrigger_review" => {
            let issue_ref = v
                .get("issue")
                .and_then(|x| x.as_str())
                .or_else(|| v.get("issue_id").and_then(|x| x.as_str()))
                .unwrap_or("")
                .trim()
                .to_string();
            if issue_ref.is_empty() {
                return Err(
                    "retrigger_review requires \"issue\" (numeric id or NB-<n>)".to_string()
                );
            }
            Ok(BoardIssueCommand::RetriggerReview { issue_ref })
        }
        other => Err(format!(
            "unknown subcommand {other:?} (expected \"create\", \"plan\", \"status\" or \"retrigger_review\")"
        )),
    }
}

impl BoardIssueTool {
    /// 显式 tier 闸（样板 persona_generate）：mini 档拒。供给侧已把本工具从
    /// mini/normal 的工具表滤掉，这里是运行时兜底（tier 热切 / 直接调用）。
    fn check_tier(tier: nemesis_types::capability::ModelTier) -> Result<(), String> {
        if matches!(tier, nemesis_types::capability::ModelTier::Mini) {
            return Err(
                "当前模型能力档为 mini，看板建单/拆解需要 normal/big 档模型，请切换或升级模型后再试"
                    .to_string(),
            );
        }
        Ok(())
    }

    /// 旗标现读的 home 入参（未装配 home → None，链内 fail-closed）。
    fn home_ref(&self) -> Option<&std::path::Path> {
        if self.home.as_os_str().is_empty() {
            None
        } else {
            Some(self.home.as_path())
        }
    }
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::Tool for BoardIssueTool {
    fn description(&self) -> String {
        "Create a board issue, run AI planning on an existing one, settle an issue to a \
         terminal state, or re-trigger the system review pipeline. Use `create` when the \
         user asks to file a task/issue on the board (\"帮我在看板建个单…\"); use `plan` \
         to decompose a parent issue into sub-issues with the planner and (if \
         board.plan.auto_confirm is on) auto-dispatch them; use `status` to settle an \
         issue as done/cancelled after adjudication (triggers the full settlement \
         cascade: parent sync, re-dispatch wave, cascade cancel, archive); use \
         `retrigger_review` to run the system review pipeline on a stuck in_review \
         issue (async verdict posted as system comments, with retry budget and \
         park-with-handoff guarantees) — 复评/验收重触发一律走此动作，不要用 \
         board_wait 等评审应答（0 派发单没有应答者，等待必然超时）. Returns the \
         created issue number, the plan result (plan_id / sub-issue count / dispatch \
         status), the settled issue, or a retrigger confirmation."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        // 拍平平铺 schema（压测 D 场景）：此前是 `oneOf` 分支形态
        // （顶层无 properties、`subcommand: {const}` 藏在分支里），glm-5.3-flash
        // 实测连续 4 轮构造不出 `subcommand`（错误回灌也无法自纠），agent 只能
        // 改走 CLI 兜底。平铺后顶层直接声明全部字段，required 只留 subcommand，
        // 分支专属 required（title/issue）由 parse_board_issue_args 语义守兜底
        // ——两分支字段集不相交，平铺无歧义，所有档位模型可直读。
        serde_json::json!({
            "type": "object",
            "properties": {
                "subcommand": {
                    "type": "string",
                    "enum": ["create", "plan", "status", "retrigger_review"],
                    "description": "\"create\" = file a new issue; \"plan\" = decompose an existing issue with the planner; \"status\" = settle an existing issue to a terminal state; \"retrigger_review\" = run the system review pipeline on a stuck in_review issue (async verdict, no waiting for responders)."
                },
                "title": { "type": "string", "description": "create: issue title (concise imperative). Required for create." },
                "description": { "type": "string", "description": "create: background / context for the task." },
                "acceptance_criteria": { "type": "string", "description": "create: optional acceptance criteria (one per line)." },
                "priority": { "type": "integer", "enum": [0, 1, 2, 3], "description": "create: 0=low 1=medium (default) 2=high 3=urgent." },
                "project_id": { "type": "integer", "description": "create: optional project to attach the issue to. REQUIRED-IN-PRACTICE for execution issues (acceptance criteria with exec: anchors) — dispatch is rejected without it because anchor verification runs at the project root." },
                "issue": { "type": "string", "description": "plan/status/retrigger_review: issue reference, numeric id or NB-<n> number. Required for plan, status and retrigger_review." },
                "status": { "type": "string", "enum": ["done", "cancelled"], "description": "status: target terminal state. Required for status." }
            },
            "required": ["subcommand"]
        })
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let cmd = parse_board_issue_args(args)?;
        match cmd {
            BoardIssueCommand::Create {
                title,
                description,
                acceptance_criteria,
                priority,
                project_id,
            } => {
                let moderator = self.moderator()?;
                Self::check_tier(moderator.tier())?;
                let payload = serde_json::json!({
                    "title": title,
                    "description": description,
                    "acceptance_criteria": acceptance_criteria,
                    "priority": priority,
                    "project_id": project_id,
                });
                let new_issue =
                    nemesis_web::handlers::board::build_new_issue(&payload, self.actor())?;
                let issue = self.store.create_issue(new_issue)?;
                tracing::info!(
                    "[BoardIssueTool] created issue {} (id {}) via agent tool",
                    issue.number,
                    issue.id
                );
                // 无项目归属注记（NB-52 三连链修复①）：执行型单据（带 exec
                // 类锚点）的锚点执行根 = 项目目录，未挂项目回落主 workspace
                // 根——worker 在项目目录跑通的验证命令评审端必然错根失败
                // （could not find Cargo.toml 假 FAIL 烧熔断实证）。建单不
                // 强制（手工单/讨论单合法无项目），但建单结果必须让 agent
                // 当轮看到后果与补救路径（issue.update project_id）。
                let project_note = if issue.project_id.is_none() {
                    "\n⚠ 无项目归属：执行型单据（验收标准含 exec: 锚点）派发会被拒绝——锚点执行根=项目目录，未挂项目会与 worker 实际工作目录错位。补挂路径：Dashboard 单据编辑器 / WSAPI issue.update（project_id 字段）；若目标项目已明确，建议直接重建并带 project_id。"
                } else {
                    ""
                };
                Ok(format!(
                    "已建单 {}：{}\n状态 {} · 优先级 {} · 项目 {:?}{}\n可继续用 board_issue plan 对它做 AI 拆解。",
                    issue.number,
                    issue.title,
                    issue.status,
                    issue.priority,
                    issue.project_id,
                    project_note,
                ))
            }
            BoardIssueCommand::Plan { issue_ref } => {
                let moderator = self.moderator()?;
                Self::check_tier(moderator.tier())?;
                let issue = self.resolve_issue(&issue_ref)?;
                let plan_id = format!("plan-{}", uuid::Uuid::new_v4());
                // 同步 await（调用方决定阻塞）：agent 拿完整链结果向用户汇报，
                // SSE 事件照发（hub 在手）。
                let out = crate::board_plan_effect::execute_plan_chain(
                    &self.store,
                    self.cluster.clone(),
                    moderator,
                    issue,
                    self.actor(),
                    &plan_id,
                    self.home_ref(),
                    self.hub.as_deref(),
                    1,    // attempt：agent 工具入口无后台超时监视，恒首发
                    None, // respawn：同步入口无自动重试（park_ctx 有注明）
                    None, // estop：同步入口退避不可中断（本就无退避重试）
                )
                .await?;
                Ok(serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string()))
            }
            BoardIssueCommand::Status { issue_ref, status } => {
                let issue = self.resolve_issue(&issue_ref)?;
                let to = match status.as_str() {
                    "done" => nemesis_board::models::IssueStatus::Done,
                    _ => nemesis_board::models::IssueStatus::Cancelled,
                };
                // 挑战挂起闸（WSAPI issue.status 同款）：源单挑战处理中禁止
                // 翻状态（防修订期间并发状态漂移）。
                if nemesis_web::handlers::board::is_challenge_suspended(&self.store, &issue) {
                    let num =
                        nemesis_web::handlers::board::active_amendment_child(&self.store, issue.id)
                            .map(|a| a.number)
                            .unwrap_or_default();
                    return Err(
                        nemesis_web::handlers::board::challenge_suspended_status_error(&num),
                    );
                }
                let issue = self.store.transition_issue(issue.id, to, &self.actor())?;
                // 已裁决（通过/取消）= 恢复动作之一：归档停车档案（清「在
                // 等人」徽标；best-effort）。
                nemesis_web::handlers::board::archive_handoff_best_effort(&issue.number);
                // NB-55 修复②：agent 收场回到联动正路——此前 board_issue 只有
                // create/plan，agent 转移单据唯一路径是落 CLI，CLI 直写 store
                // 绕过 on_issue_settled（cascade.rs 已知边界）→ 父单联动丢失
                // 静默卡死。此处走 WSAPI issue.status 同款全家桶（父单同步 +
                // 补派波 + 级联取消 + 项目收口触发）。
                let cascaded = nemesis_web::handlers::board::on_issue_settled(
                    &self.store,
                    self.cluster.as_ref(),
                    issue.id,
                    &self.actor(),
                );
                tracing::info!(
                    "[BoardIssueTool] settled issue {} -> {} via agent tool (cascade-cancelled: {})",
                    issue.number,
                    issue.status,
                    cascaded.join(", ")
                );
                let cascade_note = if cascaded.is_empty() {
                    String::new()
                } else {
                    format!("\n级联取消：{}", cascaded.join("、"))
                };
                Ok(format!(
                    "已收场 {}：{}\n状态 {} · 项目 {:?}{}\n父单/项目联动已触发（子树全落定时父单进评审）。",
                    issue.number, issue.title, issue.status, issue.project_id, cascade_note,
                ))
            }
            BoardIssueCommand::RetriggerReview { issue_ref } => {
                // 权威闸（与 REVIEW_RETRIGGER_HOOK 闭包内同源判定）：非权威
                // 节点（fleet worker）不跑评审——工具侧先行诚实报错，而非
                // 钩子内静默 no-op 让 agent 误以为已触发。standalone（无
                // 集群引用）= 本机即权威。
                if let Some(c) = &self.cluster
                    && !crate::commands::gateway::post_agent::board_orchestration_authority(
                        true,
                        c.role().as_str(),
                    )
                {
                    return Err(
                        "本节点非 board 编排权威（worker 本地看板仅 dashboard 视图），复评触发应在 master/权威节点执行"
                            .to_string(),
                    );
                }
                let issue = self.resolve_issue(&issue_ref)?;
                let escalated = nemesis_web::handlers::board::retrigger_issue_review(
                    &self.store,
                    issue.clone(),
                    self.actor(),
                )
                .map_err(|e| format!("复评触发失败：{e}"))?;
                tracing::info!(
                    "[BoardIssueTool] retrigger_review issue {} via agent tool (escalated_reopen={escalated})",
                    issue.number
                );
                Ok(format!(
                    "已触发 {} 的系统评审管线（异步，{}）。评审结论/缺口将以系统评论落到单据——管线自带失败重试预算与停车保证（评审自身失败自动停车转人工），**无需等待、也不要用 board_wait 等评审应答**：0 派发单在 standalone 下没有应答者，广播等待必然超时。若单据带未闭合的人工裁决缺口（如子单 cancelled），复评会诚实注明缺口而非强出结论。",
                    issue.number,
                    if escalated {
                        "escalated 打回重开，返工预算已重置"
                    } else {
                        "复评入口"
                    },
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests;
