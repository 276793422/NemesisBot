//! 评审回复等待原语（看板评审等待事件化，2026-12-02）：`board_wait`
//! 工具——本地派发 worker 的讨论发帖 + 阻塞等回复入口。
//!
//! 背景（NB-5 实录）：worker 等评审回复此前靠「sleep 预算 + 醒后轮询」
//! 盲睡节奏——回复早到也睡满预算（白等数十分钟）；任务模板还点名 worker
//! 没有的 `board_discuss`（gen-1 只能用 exec CLI 即兴替代，ProcessExec
//! CRITICAL 档比必要的重）。本工具双 action 一次修两处：
//!
//! - **`post`**：向本单评论线程发讨论评论（@all 邀请评审）——worker 有了
//!   原生发言面，作者身份 = 装配点注入的 worker 身份（审计可读，非
//!   admin/cli 冒名）；
//! - **`wait`**：**阻塞**等待本单新回复（tokio await，零 token 零 LLM 轮）
//!   ——回复到达秒级唤醒裁决；预算耗尽诚实超时（按角色分支：worker 定稿
//!   注记「评审不足」；master/主持人编排复评**不得**以「评审不足」收场
//!   ——那会留下无人跟进的悬置单据（NB-55 实录），改走 board_issue
//!   retrigger_review 系统评审管线或 @dashboard 升级人工）。
//!
//! 唤醒两臂（同判定单点 [`nemesis_board::accept_comment`]，严禁两套）：
//! - **进程内事件臂**：store 评论写收口（add_comment / post_message）成功
//!   后 notify——Dashboard 评论/评审链回复秒级醒；
//! - **外部写入兜底臂**：CLI（`nemesisbot issue comment`）与集群同步不经
//!   gateway 进程 store——wait 期间 ~5s 一次 SQLite 增量查兜底捞起；无
//!   waiter 时注册表空转（notify 立即返回），轮询只活在 wait 执行期。
//!
//! 过滤语义（排除 self/system actor）：wait 注册时以 `author_id` 为 self
//! 锚——自己的邀请评论与 system 机械写入（autopilot/停车注记/回流）不
//! 唤醒；admin（人）/agent（评审 agent）评论正常醒。
//!
//! 阻塞安全（先例 `question` 工具）：阻塞发生在工具 execute 的 async 上下
//! 文内，estop/会话取消的 dispatch chokepoint drop 在飞 future → RAII 守
//! 卫（[`nemesis_board::WaitRegistration`]）统一注销——零新增取消代码。
//!
//! 注册面（首批本地档）：主 loop（主持人回落臂执行派发任务）+ 项目 loop
//! （本地 worker 主执行处）；cluster worker loop **不装**（跨节点事件传导
//! 首批不做——集群档维持既有节奏，后续批次接同一内核，严禁两套实现）。
//!
//! tier 闸：`min_tier = normal`（双闸：供给面绕白名单秩比较 + dispatch 拒
//! 低档）——评审等待是 board 派发面，mini 误用成本高（阻塞占轮次）。

use std::sync::Arc;
use std::time::Duration;

use nemesis_agent::context::RequestContext;
use nemesis_board::assignment::Actor;

/// 工具注册名。
pub const TOOL_NAME: &str = "board_wait";

/// wait 缺省预算（秒）：评审等待预算的保守兜底（正常路径由任务描述里的
/// `board.discussion.review_wait_secs` 透传显式指定；模型漏传时此值兜底，
/// 与该配置缺省一致）。
pub const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 1800;

/// wait 预算硬上限（秒，24h）：防 mini 档模型自创超长等待（与 sleep 的
/// `tools.exec.max_timeout_secs` 同款防呆精神——预算治理 F2 管 sleep 累计，
/// 这里管 wait 单次上限）。
pub const MAX_WAIT_TIMEOUT_SECS: u64 = 86_400;

/// 外部写入兜底轮询间隔（秒）：CLI 写入/集群同步不经本进程 notify，wait
/// 期间轻量增量查兜底。进程内事件臂毫秒级唤醒，轮询只为跨进程路径兜底。
const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// board_wait 工具：讨论发帖（post）+ 阻塞等回复（wait）。
pub struct BoardWaitTool {
    store: Arc<nemesis_board::BoardStore>,
    /// self 身份（self 过滤锚 + post 作者）。装配点注入：主 loop =
    /// `"master"`，项目 loop = `"worker:{display_name}"`——同 kind 精确
    /// 等值过滤，用户（admin）与评审 agent 的评论不被误滤。
    author_id: String,
    /// 等待收场落痕开关（boardwait 落痕计划 2026-12-03）：true = 等待
    /// 结束时以 system/board 身份落一条系统评论（起止墙钟 + 预算 + 结果
    /// ——评审员可直接采信的独立证据面，根治「无法核实 board_wait 实际
    /// 执行」类 UNSURE）。estop/崩溃中途死 = 函数不再返回 = 不落痕（诚实
    /// 缺失，不造假证据）。缺省 on（装配点从 `board.discussion.
    /// wait_trace_comment` 透传）。
    trace_enabled: bool,
}

impl BoardWaitTool {
    /// 装配（`trace_enabled` = 等待收场落痕开关，从
    /// `board.discussion.wait_trace_comment` 透传；缺省 on）。
    pub fn new_with_trace(
        store: Arc<nemesis_board::BoardStore>,
        author_id: impl Into<String>,
        trace_enabled: bool,
    ) -> Self {
        Self {
            store,
            author_id: author_id.into(),
            trace_enabled,
        }
    }

    /// self 作者身份（post 写入 + wait 过滤共用）。
    fn actor(&self) -> Actor {
        Actor::agent(&self.author_id)
    }

    /// issue 引用 → Issue：纯数字 = DB id；`NB-<n>` = 单号（board_evidence
    /// / board_issue 同形——薄解析，语义单点在 store）。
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
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum BoardWaitCommand {
    /// 发讨论评论（@all 邀请评审）。
    Post { issue_ref: String, content: String },
    /// 阻塞等待本单新回复。
    Wait {
        issue_ref: String,
        timeout_secs: u64,
    },
}

/// args JSON → 结构化子命令（缺字段 / 空 content / 非法 timeout 一律诚实
/// 报错——args_validator 兜 schema 层，语义层这里自己守）。
pub(crate) fn parse_board_wait_args(args: &str) -> Result<BoardWaitCommand, String> {
    let v: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("invalid JSON args: {e}"))?;
    let action = v
        .get("action")
        .and_then(|x| x.as_str())
        .ok_or("missing field: action (expected \"post\" or \"wait\")")?;
    let issue_ref = v
        .get("issue")
        .and_then(|x| x.as_str())
        .or_else(|| v.get("issue_id").and_then(|x| x.as_str()))
        .unwrap_or("")
        .trim()
        .to_string();
    if issue_ref.is_empty() {
        return Err("missing field: issue (numeric id or NB-<n>)".to_string());
    }
    match action {
        "post" => {
            let content = v
                .get("content")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if content.is_empty() {
                return Err("post requires a non-empty content".to_string());
            }
            Ok(BoardWaitCommand::Post { issue_ref, content })
        }
        "wait" => {
            let timeout_secs = match v.get("timeout_secs") {
                None | Some(serde_json::Value::Null) => DEFAULT_WAIT_TIMEOUT_SECS,
                Some(n) => {
                    let raw = n
                        .as_u64()
                        .ok_or("timeout_secs must be a non-negative integer")?;
                    raw.clamp(1, MAX_WAIT_TIMEOUT_SECS)
                }
            };
            Ok(BoardWaitCommand::Wait {
                issue_ref,
                timeout_secs,
            })
        }
        other => Err(format!(
            "unknown action {other:?} (expected \"post\" or \"wait\")"
        )),
    }
}

/// 阻塞等待的公共实现（事件臂 + 轮询兜底臂 + 超时臂共用过滤单点）。
/// 返回 Ok(文本) = 唤醒或超时（模型可读的结果，不是错误）；Err = 环境故障。
/// `poll_interval` 参数化（生产 = [`POLL_INTERVAL`]；单测注入短间隔验证
/// 跨进程兜底臂，不真等 5s）。
/// `trace` = 等待收场落痕（boardwait 落痕计划 2026-12-03）：等待结束时
/// 往 issue 线程以 system/board 身份落一条系统评论（起止墙钟 + 预算 +
/// 结果）——等待证据由基础设施落痕，不靠 worker 自述；评审员读看板
/// 线程即可独立核实「等没等、等多久、结果如何」，根治「无法核实
/// board_wait 实际执行」类 UNSURE/FAIL（NB-35 实录）。estop/崩溃中途死
/// = 本函数不再返回 = 不落痕（诚实缺失，不造假证据）。system 评论不经
/// `accept_comment` 唤醒任何 waiter——落痕写入自身零唤醒副作用。
async fn wait_for_replies(
    store: &nemesis_board::BoardStore,
    issue: &nemesis_board::Issue,
    me: &Actor,
    timeout_secs: u64,
    poll_interval: Duration,
    trace: bool,
) -> Result<String, String> {
    let registry = store.wait_registry();
    let start_wall = chrono::Local::now();
    // 增量锚：注册前快照最新评论 id——历史评论（含自己的邀请评论）不触发。
    let mut anchor = store
        .list_comments(issue.id)?
        .last()
        .map(|c| c.id)
        .unwrap_or(0);
    let (mut rx, _guard) = registry.register(issue.id, me.clone());
    // RAII 守卫在函数返回时 drop = 注销（唤醒/超时/estop-cancel drop 三路
    // 统一收口，零新增取消代码——dispatch chokepoint drop 在飞 future 时
    // 本 future 连同守卫一并 drop）。
    let deadline_sleep = tokio::time::sleep(Duration::from_secs(timeout_secs));
    let poll_sleep = tokio::time::sleep(poll_interval);
    tokio::pin!(deadline_sleep, poll_sleep);

    tracing::info!(
        "[BoardWait] waiting for replies on {} (budget {}s)",
        issue.number,
        timeout_secs
    );

    let outcome = 'wait: loop {
        tokio::select! {
            biased; // 唤醒优先于超时（同刻竞态取真值）
            msg = rx.recv() => match msg {
                Some(reply) => break 'wait Ok(reply.comment),
                // 实际不可达（守卫在作用域内 → 条目不会被摘）；防御性诚实报错。
                None => {
                    return Err("等待注册失效（接收端被清理），请重新调用 wait".to_string());
                }
            },
            _ = &mut poll_sleep => {
                // 外部写入兜底臂：CLI/集群同步不经本进程 store notify——
                // 增量扫 >anchor 的新评论，过滤判定与事件臂同点
                // （[`nemesis_board::accept_comment`]）。
                poll_sleep
                    .as_mut()
                    .reset(tokio::time::Instant::now() + poll_interval);
                for c in store.list_comments(issue.id)?.iter() {
                    if c.id <= anchor {
                        continue;
                    }
                    if nemesis_board::accept_comment(c, me) {
                        break 'wait Ok(c.clone());
                    }
                    anchor = c.id; // self/system 评论推进锚（不重扫）
                }
            }
            _ = &mut deadline_sleep => {
                break 'wait Err(format!(
                    "等待超时（预算 {timeout_secs}s），{} 期间无新回复。后续动作按你的角色分两支：\
                     ① 你在完成自己的交付、等评审反馈 → 基于现有信息定稿，并在交付评论中注记「评审不足」。\
                     ② 你是 master/主持人在编排验收或复评 → **不得以「评审不足」收场**（那会留下无人跟进的悬置单据）：\
                     改用 board_issue subcommand=retrigger_review 触发系统评审管线（异步出结论，自带重试与停车保证），\
                     或发 @dashboard 系统评论升级人工，说明等待无法成立的原因。",
                    issue.number
                ));
            }
        }
    };

    // 收场落痕（boardwait 落痕计划 2026-12-03）：唤醒与超时两臂统一在此
    // 写——单条系统评论携带全部要素（起止时间戳证明顺序与时长 + 结果），
    // 噪声最小。写失败 best-effort（tracing warn，不影响等待结果）。
    if trace {
        let end_wall = chrono::Local::now();
        let outcome_text = match &outcome {
            Ok(comment) => format!(
                "唤醒，收到 1 条实质回复（#{} {}/{}）",
                comment.id, comment.author.kind, comment.author.id
            ),
            Err(_) => "超时，实质回复 0 条".to_string(),
        };
        let content = format!(
            "⏳ board_wait 落痕：起 {} → 止 {}（预算 {}s，结果：{}）",
            start_wall.format("%H:%M:%S"),
            end_wall.format("%H:%M:%S"),
            timeout_secs,
            outcome_text
        );
        if let Err(e) = store.add_comment(nemesis_board::models::NewComment {
            issue_id: issue.id,
            author: Actor::system("board"),
            content,
            parent_id: None,
            ctype: nemesis_board::models::CommentType::System,
        }) {
            tracing::warn!("[BoardWait] 等待落痕评论写入失败（不影响等待结果）: {e}");
        }
    }

    match outcome {
        Ok(comment) => {
            tracing::info!(
                "[BoardWait] woke on reply from {}/{} on {}",
                comment.author.kind,
                comment.author.id,
                issue.number
            );
            Ok(format!(
                "收到新回复（{}/{}）：\n{}\n\n可基于该回复继续裁决；若需继续等待更多意见，可再次调用 wait。",
                comment.author.kind, comment.author.id, comment.content
            ))
        }
        Err(timeout_text) => {
            tracing::info!(
                "[BoardWait] timeout on {} after {timeout_secs}s",
                issue.number
            );
            Ok(timeout_text) // 超时是诚实结果非错误——模型自行走定稿分支
        }
    }
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::Tool for BoardWaitTool {
    fn description(&self) -> String {
        "Board discussion primitives for task threads. \
         `post` = publish a comment on the issue thread (e.g. an @all review \
         invitation); `wait` = block until a new reply arrives on the issue \
         thread (wakes within seconds of a human/agent reply; returns honestly \
         on budget timeout). Timeout guidance depends on your role: a \
         **dispatched worker** finalizing its own delivery notes \
         \"评审不足\" in the delivery comment; **master/moderator orchestrating \
         review or re-review must NOT end with \"评审不足\"** — that strands the \
         issue with no follow-up. Instead call board_issue \
         subcommand=retrigger_review (system review pipeline, async verdict \
         with retry/park guarantees) or escalate via an @dashboard system \
         comment. Self-authored and system comments never wake the waiter."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        // 拍平平铺 schema（board_issue 同款）：顶层声明全部字段，required
        // 只留 action/issue，分支专属（content）由 parse 语义守兜底。
        serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["post", "wait"],
                    "description": "\"post\" = publish a comment on the issue thread; \"wait\" = block until a new reply arrives."
                },
                "issue": {
                    "type": "string",
                    "description": "Issue reference (NB-<n> number or numeric id) — the current task's issue."
                },
                "content": {
                    "type": "string",
                    "description": "post: comment text (use @all to invite review; subscribers and the assignee are notified automatically). Required for post."
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": "wait: budget in seconds (default 1800; cap 86400). On timeout, finalize with what you have."
                }
            },
            "required": ["action", "issue"]
        })
    }

    /// 最低调用档：normal（mini 双闸拒——board 派发面工具）。
    fn min_tier(&self) -> Option<&str> {
        Some("normal")
    }

    /// per-action 操作投影（workflow/mail 同款机制）：post 写 board.db =
    /// file_write（board_issue 同档看板数据面）；wait 纯阻塞等待 + 只读
    /// 增量查 = internal（sleep/question 同档纯会话机制）。args 非对象 /
    /// action 缺席或未知 = None（静态表兜底 FileWrite——写能力分支主导的
    /// 安全过度分类，宁过勿漏）。
    fn operation_override(&self, args: &str) -> Option<nemesis_agent::r#loop::OperationOverride> {
        let v: serde_json::Value = serde_json::from_str(args).ok()?;
        let op = match v.get("action")?.as_str()? {
            "post" => "file_write",
            "wait" => "internal",
            _ => return None,
        };
        Some(nemesis_agent::r#loop::OperationOverride {
            op_type: op.to_string(),
            force_approval: None,
            receipt_ctx: None,
        })
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let cmd = parse_board_wait_args(args)?;
        match cmd {
            BoardWaitCommand::Post { issue_ref, content } => {
                let issue = self.resolve_issue(&issue_ref)?;
                let comment = self.store.add_comment(nemesis_board::models::NewComment {
                    issue_id: issue.id,
                    author: self.actor(),
                    content,
                    parent_id: None,
                    ctype: nemesis_board::models::CommentType::Discussion,
                })?;
                tracing::info!(
                    "[BoardWait] posted discussion comment {} on {} (author {}/{}). \
                     Use action=wait to block for replies.",
                    comment.id,
                    issue.number,
                    comment.author.kind,
                    comment.author.id
                );
                Ok(format!(
                    "已发布讨论评论（{} #{comment_id}）。下一步调用 action=wait 阻塞等待回复（预算来自任务描述的评审等待预算）；\
                     回复到达秒级唤醒，预算耗尽诚实超时。",
                    issue.number,
                    comment_id = comment.id,
                ))
            }
            BoardWaitCommand::Wait {
                issue_ref,
                timeout_secs,
            } => {
                let issue = self.resolve_issue(&issue_ref)?;
                wait_for_replies(
                    &self.store,
                    &issue,
                    &self.actor(),
                    timeout_secs,
                    POLL_INTERVAL,
                    self.trace_enabled,
                )
                .await
            }
        }
    }
}

#[cfg(test)]
mod tests;
