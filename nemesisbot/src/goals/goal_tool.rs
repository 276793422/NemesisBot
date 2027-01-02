//! 目标系统 agent 工具面（2026-11-17 计划）：`goal` 单工具 action——
//! `add`（自建目标绑定当前会话）/ `delete`（仅删自建）/ `disable`
//! （停用当前会话目标；人建目标受 `goals.allow_agent_disable` 全局开关）/
//! `stall`（等人停车：blocked+stalled，2026-12-15 goal 链⑥——agent 缺
//! 材料/授权/裁决时诚实停车而非无限重试，人经 Dashboard goals.enable
//! 解锁；闸与 disable 同款）/ `done`（完成申报，提案式评估闸
//! 2027-01-01 改造：提案落注册表 `pending_done`，评估闸只评申报）。
//!
//! ⚠ 钦定变更（2027-01-01_goal提案式评估闸改造计划 §2.1）：原钦定
//! 「agent 工具面不含 enable / done——done 唯一出口是评估闸判定」**有意
//! 推翻 done 一半**：agent 获得 done **申报**通道（`goal done` 落
//! `pending_done` 提案，磁盘真相），但**申报 ≠ 生效**——评估闸仍是唯一
//! 判定者（accept 才 done，reject 带缺口注入下一轮）。核证权归属不变，
//! 改的只是「发现完成」的主动权从闸转给模型。enable 仍归人（防自锁
//! 不变）。done 无状态转移（只写提案），不受 `goals.allow_agent_disable`
//! 约束（提案免费：人建目标同样接受申报，评估闸核证兜底）。
//!
//! 绑定模型：goal 注册表条目带 `session_key`，工具执行时按
//! `context.session_key` 反查——agent 无 id 参数，只动**本会话**的目标
//!（不能跨会话操作，add 撞既有未完成目标诚实拒）。
//!
//! 人建 goal.md 文件保护由 WorkspaceBoundary.goals_guard 承担
//!（创建者二分：人建对 agent 只读）；本工具绕过文件工具直写 goals/
//! 目录，是注册目标内容的合法通道（等价于 Dashboard create——人的
//!意志经 LLM 转达，文件保护只防文件工具的越权写，不防本工具）。
//!
//! 注册面：主 agent + 项目 loop 同装（`agent_factory` 8g / spec.rs 项目
//! 装配，2026-12-10 放开项目会话；cluster worker 仍不装——远端任务会话
//! 无 goals 语义）。storage 恒锚主 workspace（goals/ + config/goals.json）。
//!
//! tier 策略：不进 `tier_allowed_tools`（mini/normal 白名单天然不含，仅
//! big/Unresolved 全量档可见）——目标自建是重决策面，小模型不供给。

use nemesis_agent::context::RequestContext;
use nemesis_goals::{GoalCreatedBy, GoalStatus, load_registry, update_registry, write_goal_md};
use std::path::PathBuf;

pub const GOAL_TOOL_NAME: &str = "goal";

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// `goals.allow_agent_disable` 读取（config.json 单一真相源；缺省/读取
/// 失败 = true 允许——fail-open，与 GoalsConfig serde default 同值）。
pub fn allow_agent_disable(config_path: Option<&std::path::Path>) -> bool {
    let Some(path) = config_path else {
        return true;
    };
    match nemesis_config::load_config(path) {
        Ok(cfg) => cfg.goals.map(|g| g.allow_agent_disable).unwrap_or(true),
        Err(_) => true,
    }
}

/// 当前会话绑定的 goal（同键多条时取 updated_at 最新——理论不可达，
/// 防御性收敛；done 条目跳过——done 是历史，不再占用会话）。
pub fn find_bound_goal(
    workspace: &std::path::Path,
    session_key: &str,
) -> Result<Option<nemesis_goals::GoalEntry>, String> {
    let entries = load_registry(workspace)?;
    let mut best: Option<nemesis_goals::GoalEntry> = None;
    for e in entries {
        if e.session_key == session_key && e.status != GoalStatus::Done {
            let newer = best
                .as_ref()
                .map(|b| e.updated_at_ms > b.updated_at_ms)
                .unwrap_or(true);
            if newer {
                best = Some(e);
            }
        }
    }
    Ok(best)
}

/// goal 工具（单工具 action 制）。
pub struct GoalTool {
    workspace: PathBuf,
    config_path: Option<PathBuf>,
}

impl GoalTool {
    pub fn new(workspace: PathBuf, config_path: Option<PathBuf>) -> Self {
        Self {
            workspace,
            config_path,
        }
    }
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::Tool for GoalTool {
    fn description(&self) -> String {
        "Manage a self-supervision goal bound to this session. Actions: \
         `add` (create a goal file for this session — write concrete \
         acceptance criteria into it), `delete` (remove your own goal; \
         human-created goals cannot be deleted by agent), `disable` (pause \
         the session goal until a human re-enables it; human-created goals \
         may be blocked by config `goals.allow_agent_disable`), `stall` \
         (block the goal as stalled and stop retrying — use when you are \
         missing user input, authorization or a decision to make progress; \
         provide a human-readable `reason`; a human re-enables it from the \
         Dashboard), `done` (declare the goal complete — provide a `reason` \
         stating how each acceptance criterion is met; the evaluation gate \
         independently verifies the claim against actual tool results and \
         accepts (goal done) or rejects (its reason is injected as \
         next-round feedback). Declare only when the objective is fully \
         achieved with no remaining work — never because the budget is \
         nearly exhausted, you want to stop, or the work is hard. Before \
         declaring, make sure each acceptance criterion is backed by a tool \
         result in recent records — if not, re-run it now; the gate only \
         sees recent records). You cannot re-enable a disabled/blocked \
         goal — only a human unlocks. For long tasks (likely dozens of \
         tool rounds), call `add` at the start with verifiable acceptance \
         criteria — declare `done` when done; the gate, not \
         self-reporting, decides completion."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["add", "delete", "disable", "stall", "done"], "description": "Which goal operation to perform." },
                "content": { "type": "string", "description": "add: goal text with concrete acceptance criteria." },
                "max_rounds": { "type": "integer", "minimum": 0, "description": "add: goal-round budget (0 = unlimited, default 256)." },
                "eval_model": { "type": "string", "description": "add: evaluation model slot; \"small\" uses the chore model, omit for the main model." },
                "reason": { "type": "string", "description": "stall: human-readable reason you are blocked (missing input / authorization / decision) — shown on the Dashboard. done: your completion claim (how each acceptance criterion is met — the evaluation gate verifies it against tool results)." }
            },
            "required": ["action"]
        })
    }

    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String> {
        let parsed: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("args 不是合法 JSON: {e}"))?;
        let action = parsed
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or("缺少 action（add/delete/disable/stall/done）")?;
        if context.session_key.is_empty() {
            return Err("本会话无会话键，无法绑定目标".to_string());
        }
        match action {
            "add" => self.add(&parsed, context).await,
            "delete" => self.delete(context).await,
            "disable" => self.disable(context).await,
            "stall" => self.stall(&parsed, context).await,
            "done" => self.done(&parsed, context).await,
            other => Err(format!(
                "未知 action: {other}（add/delete/disable/stall/done）"
            )),
        }
    }
}

impl GoalTool {
    async fn add(
        &self,
        parsed: &serde_json::Value,
        context: &RequestContext,
    ) -> Result<String, String> {
        let content = parsed
            .get("content")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("缺少 content（目标全文，含具体验收标准）")?;
        let max_rounds = match parsed.get("max_rounds") {
            None | Some(serde_json::Value::Null) => None,
            Some(v) => Some(v.as_u64().ok_or("max_rounds 必须是非负整数")?),
        };
        let eval_model = parsed
            .get("eval_model")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);

        let ts = now_ms();
        let id = update_registry(&self.workspace, |entries| {
            if let Some(existing) = entries
                .iter()
                .find(|e| e.session_key == context.session_key && e.status != GoalStatus::Done)
            {
                return Err(format!(
                    "本会话已有未完成目标 {}（{}）——先 disable 或 delete 后再新建；目标详情见 goals/{}.goal.md",
                    existing.id,
                    existing.status.as_str(),
                    existing.id
                ));
            }
            let id = nemesis_goals::alloc_id(&self.workspace)?;
            // BUG-20261124-037：内容先于登记提交——md 写失败时闭包 Err =
            // update_registry 整表放弃不落盘（store.rs 契约），注册表不留
            // 无内容的 Active 条目。旧序（登记先落盘、md 写 `?` 在闭包外）
            // 下 md 写失败 = Active 条目永久 skip eval（"md file missing"）
            // + add 拒新建（非 Done 条目占会话）= 会话目标楔死需人工删。
            // 反向残渣（md 成功而注册表 save 失败）= 仅孤儿 md（id 单调
            // 跳号无消费方，nemesis-loop create_loop 作废语义同款，良性）。
            write_goal_md(&self.workspace, &id, content)?;
            entries.push(nemesis_goals::GoalEntry::new(
                id.clone(),
                context.session_key.clone(),
                GoalCreatedBy::Agent,
                max_rounds,
                eval_model.clone(),
                ts,
            ));
            Ok(id)
        })?;
        Ok(format!(
            "目标 {id} 已创建并绑定本会话（created_by=agent）。从下一个回合结束起：目标已完整达成、没有剩余工作时主动调用 done action 申报（附完成主张），评估闸核验 accept 才完成；未申报则自动续轮。目标全文：goals/{id}.goal.md。"
        ))
    }

    async fn delete(&self, context: &RequestContext) -> Result<String, String> {
        let goal = find_bound_goal(&self.workspace, &context.session_key)?
            .ok_or_else(|| "本会话未绑定任何未完成目标".to_string())?;
        if goal.created_by != GoalCreatedBy::Agent {
            return Err(format!(
                "目标 {} 由人工创建，agent 不可删除——请与用户确认后由用户经 Dashboard 或 WSAPI goals.delete 删除",
                goal.id
            ));
        }
        nemesis_goals::remove_goal(&self.workspace, &goal.id)?;
        Ok(format!(
            "目标 {} 已删除（goal.md + 评估台账 + 注册表行三清）。",
            goal.id
        ))
    }

    async fn disable(&self, context: &RequestContext) -> Result<String, String> {
        let goal = find_bound_goal(&self.workspace, &context.session_key)?
            .ok_or_else(|| "本会话未绑定任何未完成目标".to_string())?;
        if goal.created_by != GoalCreatedBy::Agent
            && !allow_agent_disable(self.config_path.as_deref())
        {
            return Err(format!(
                "目标 {} 由人工创建，且配置 goals.allow_agent_disable=false 禁止 agent 停用人工目标——请与用户确认后由用户经 Dashboard goals.disable 操作",
                goal.id
            ));
        }
        let status = update_registry(&self.workspace, |entries| {
            let e = entries
                .iter_mut()
                .find(|e| e.id == goal.id)
                .ok_or_else(|| format!("goal {} 不存在", goal.id))?;
            if !nemesis_goals::transition_allowed(e.status, GoalStatus::Paused) {
                return Err(format!(
                    "goal {} 当前状态 {}，不允许转移到 paused（评估闸判定/人工操作优先）",
                    e.id,
                    e.status.as_str()
                ));
            }
            e.status = GoalStatus::Paused;
            e.updated_at_ms = now_ms();
            Ok(e.status.as_str())
        })?;
        Ok(format!(
            "目标 {} 已停用（{}）。评估闸不再触发；恢复需人工经 Dashboard goals.enable。",
            goal.id, status
        ))
    }

    /// ⑥ 等人停车（2026-12-15 goal 链）：Active → blocked(stalled) +
    /// 人读原因。闸与 disable 同款纪律：自有 goal 直接停，人建 goal 受
    /// `goals.allow_agent_disable` 全局开关；非 Active（评估闸已判
    /// done / 已被人 paused / 已 blocked）诚实拒。恢复面零新增——
    /// WSAPI goals.enable 既有解锁路径（blocked→active + 清 code）。
    async fn stall(
        &self,
        parsed: &serde_json::Value,
        context: &RequestContext,
    ) -> Result<String, String> {
        let reason = parsed
            .get("reason")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("缺少 reason（人工可读的停车原因：缺什么材料/授权/裁决）")?;
        let goal = find_bound_goal(&self.workspace, &context.session_key)?
            .ok_or_else(|| "本会话未绑定任何未完成目标".to_string())?;
        if goal.created_by != GoalCreatedBy::Agent
            && !allow_agent_disable(self.config_path.as_deref())
        {
            return Err(format!(
                "目标 {} 由人工创建，且配置 goals.allow_agent_disable=false 禁止 agent 停车人工目标——请经 question 工具向用户说明后等待用户处理",
                goal.id
            ));
        }
        update_registry(&self.workspace, |entries| {
            let e = entries
                .iter_mut()
                .find(|e| e.id == goal.id)
                .ok_or_else(|| format!("goal {} 不存在", goal.id))?;
            if !nemesis_goals::transition_allowed(e.status, GoalStatus::Blocked) {
                return Err(format!(
                    "goal {} 当前状态 {}，不允许转移到 blocked（仅 active 可等人停车）",
                    e.id,
                    e.status.as_str()
                ));
            }
            e.status = GoalStatus::Blocked;
            e.blocked_code = Some("stalled".to_string());
            e.blocked_message = Some(reason.to_string());
            e.updated_at_ms = now_ms();
            Ok(())
        })?;
        Ok(format!(
            "目标 {} 已停车（blocked/stalled）。评估闸不再注入；原因已记录，\
             由人工经 Dashboard goals.enable 解锁后继续。不要继续重试该目标——解锁前再做也是白烧轮次。",
            goal.id
        ))
    }

    /// 完成申报（提案式评估闸，2027-01-01 改造 §2.1）：落 `pending_done`
    /// 提案（磁盘真相），本轮结束后评估闸只评这份申报——accept 才 done，
    /// reject 带缺口注入下一轮。**无状态转移**（只写提案字段）；不受
    /// `goals.allow_agent_disable` 约束（提案免费，评估闸核证兜底）；
    /// 幂等：已有未消费申报再调 = 新主张覆盖旧申报（评估闸只看最新）。
    /// 非 Active（paused/blocked）诚实拒——评估闸不触发，申报会静默
    /// 搁置误导模型；done 终态由 find_bound_goal 跳过 = 同款「未绑定」。
    async fn done(
        &self,
        parsed: &serde_json::Value,
        context: &RequestContext,
    ) -> Result<String, String> {
        let reason = parsed
            .get("reason")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("缺少 reason（完成主张：逐条验收标准怎么被满足——评估闸对照工具记录核证）")?;
        let goal = find_bound_goal(&self.workspace, &context.session_key)?
            .ok_or_else(|| "本会话未绑定任何未完成目标".to_string())?;
        let ts = now_ms();
        let replaced = update_registry(&self.workspace, |entries| {
            let e = entries
                .iter_mut()
                .find(|e| e.id == goal.id)
                .ok_or_else(|| format!("goal {} 不存在", goal.id))?;
            if e.status != GoalStatus::Active {
                return Err(format!(
                    "goal {} 当前状态 {}，评估闸不触发——先由人工经 Dashboard goals.enable 解锁后再申报",
                    e.id,
                    e.status.as_str()
                ));
            }
            let replaced = e.pending_done.is_some();
            e.pending_done = Some(nemesis_goals::PendingDone {
                reason: reason.to_string(),
                at_ms: ts,
                round: e.rounds_used,
            });
            e.updated_at_ms = ts;
            Ok(replaced)
        })?;
        if replaced {
            Ok(format!(
                "目标 {} 的完成申报已更新（新主张覆盖旧申报）。本轮结束后评估闸将核验：accept 才完成；\
                 reject 会带具体缺口注入下一轮——按缺口补齐证据后可再申报。",
                goal.id
            ))
        } else {
            Ok(format!(
                "目标 {} 的完成申报已提交。本轮结束后评估闸将独立核验：accept 才完成；\
                 reject 会带具体缺口注入下一轮——按缺口补齐证据后可再申报。在此之前不要自行宣告完成。",
                goal.id
            ))
        }
    }
}

#[cfg(all(test, feature = "goals"))]
mod tests;
