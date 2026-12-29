//! 【游离域标记 2026-12-11】自配速 loop（loops）域检出为游离域：现住主模块 nemesisbot/src，
//! 无归属 crate。未来要修复、独立、继续整合。
//!
//! 自配速 durable loop（项5）：`loops` 单工具六 action——
//! `create` / `wakeup` / `status` / `pause` / `finish` / `delete`。
//!
//! 绑定模型：loop 状态文件带 `session_key`（`agent:main:session:{id}` 形态），
//! 工具执行时按 `context.session_key` 反查绑定（`find_bound_loop`）。未绑定
//! 会话调用 = 诚实报错（工具恒注册但不假装可用——同 board_issue 未装配
//! 不注册的诚实边界不同：这里注册面无装配依赖，恒在；不可用面在语义层
//! 诚实报）。
//!
//! 防自锁（计划钦定，2026-12-09 六动作收编后边界重划）：agent 工具面新增
//! `pause`（active→paused，可逆）与 `create`/`delete`（自建自管），但
//! **resume 仍不在 agent 面**——`paused`/`parked` 只能由人经 CLI/WSAPI
//! 解除；`finish` 只能收尾（done），不能复活。预算耗尽 → 驱动器自动
//! parked（诚实停车留痕）。
//!
//! 创建者二分（2026-12-09 用户拍板，goal 机制先例）：`created_by` 字段
//! （`user`=人经 CLI/WSAPI 创建 / `agent`=本工具 create）；**agent 的
//! `delete` 只能删 `agent` 创建的 loop**，用户创建的诚实拒绝并指路人工
//! 通道。`finish`/`pause` 不做创建者限制（绑定会话内收尾/暂停是正常工作
//! 流且非删除——2026-12-09 裁决点）。存量文件 serde default = user
//! （升级后 agent 不可删，安全侧倾斜）。
//!
//! create 结构护栏（无审批卡方案的替代安全层，2026-12-09 拍板）：
//! ① 预算至少一维必填（turns/墙钟/tokens 任一 >0）——无预算自建循环 =
//! 无限燃烧；② 每会话同时只允许一个 active loop；③ goal 超长 loud 拒绝
//! （目标陈述截断 = 篡改意志，与 WSAPI/CLI 同语义，不同于 note/plan 的
//! journal 封顶哲学）；④ estop 冻结期 create/pause/wakeup 拒绝
//! （delete 允许——删状态文件不产生新活动面，冻结期清理无害）。
//!
//! estop 总表：`wakeup` 拒（排程也拒——全冻结语义，wake 不丢 release 补投）；
//! `create`/`pause` 拒；`delete` 允许；`status`/`finish` 允许（读与收尾
//! 不产生新调度）。驱动器侧 sweep 冻结期零动作（双保险）。
//!
//! 注册面：仅主 agent（`agent_factory` 8e；项目 loop 工具子集不带——
//! loop 绑定项目会话的形态 P1 不支持，见交付报告诚实边界）。
//!
//! tier 策略：不进 `tier_allowed_tools`（mini/normal 白名单天然不含，仅
//! big/Unresolved 全量档可见）——自配速是重决策面，小模型不供给。

use nemesis_agent::context::RequestContext;
use nemesis_loop::{
    LoopCreator, LoopState, LoopStatus, MAX_TEXT_CHARS, cap_text, create_loop, list_loops,
    load_loop, remove_loop, update_loop,
};
use std::path::PathBuf;
use std::sync::Arc;

pub const TOOL_NAME: &str = "loops";

/// 按会话键反查绑定 loop（同键多条时取 updated_at 最新——理论不可达，
/// 防御性收敛）。
pub fn find_bound_loop(
    dir: &std::path::Path,
    session_key: &str,
) -> Result<Option<LoopState>, String> {
    let mut best: Option<LoopState> = None;
    for st in list_loops(dir) {
        if st.session_key == session_key {
            let newer = best
                .as_ref()
                .map(|b| st.updated_at_ms > b.updated_at_ms)
                .unwrap_or(true);
            if newer {
                best = Some(st);
            }
        }
    }
    Ok(best)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn estop_frozen_msg() -> String {
    "急停（estop）已触发，loop 排程/创建/暂停冻结——释放急停后再试".to_string()
}

/// 自配速 durable loop 单工具六 action（2026-12-09 收编：原
/// loop_wakeup/loop_status/loop_finish 三工具 + 新增 create/pause/delete）。
pub struct LoopsTool {
    loops_dir: PathBuf,
    estop: Arc<nemesis_agent::estop::EstopState>,
    /// usage 台账（token 基线记账；None = 记账跳过，token 预算按全量现值
    /// 计——与 CLI create 台账缺席分支同语义）。
    data_store: Option<Arc<nemesis_data::DataStore>>,
}

impl LoopsTool {
    pub fn new(
        loops_dir: PathBuf,
        estop: Arc<nemesis_agent::estop::EstopState>,
        data_store: Option<Arc<nemesis_data::DataStore>>,
    ) -> Self {
        Self {
            loops_dir,
            estop,
            data_store,
        }
    }
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::Tool for LoopsTool {
    fn description(&self) -> String {
        "Manage the durable loop bound to this session (self-pacing). \
         Actions: `create` — start a new loop bound to THIS session; a budget \
         is mandatory (at least one of budget_turns / budget_wall_clock_secs / \
         budget_tokens > 0); optionally schedule the first wake via `delay_secs` \
         (one-shot) or `cron` (recurring, mutually exclusive); only one active \
         loop per session. `wakeup` — schedule the next wake-up (delay_secs or \
         cron, exactly one) with optional progress `note` and `plan` update. \
         `status` — read state: goal, plan, budget vs spent, next wake, \
         progress log tail. `pause` — pause the active loop (only a human can \
         resume it). `finish` — mark done with a required final `summary` \
         (terminal, irreversible). `delete` — remove the loop state file; \
         ONLY loops created by you (created_by=agent) can be deleted — \
         user-created loops are refused. Refused while e-stop is engaged \
         (except status/finish/delete)."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["create", "wakeup", "status", "pause", "finish", "delete"],
                    "description": "Which loop operation to perform."
                },
                "goal": { "type": "string", "description": "create: goal text (quoted verbatim in wake messages)." },
                "budget_turns": { "type": "integer", "minimum": 0, "description": "create: max wake-ups (0 = unlimited; at least one budget dim must be > 0)." },
                "budget_wall_clock_secs": { "type": "integer", "minimum": 0, "description": "create: wall-clock budget seconds from creation (0 = unlimited)." },
                "budget_tokens": { "type": "integer", "minimum": 0, "description": "create: token budget for the loop period via usage ledger (0 = unlimited)." },
                "delay_secs": { "type": "integer", "minimum": 1, "description": "create/wakeup: one-shot — wake in N seconds." },
                "cron": { "type": "string", "description": "create/wakeup: recurring — cron expression (local time), e.g. \"0 9 * * *\" (mutually exclusive with delay_secs)." },
                "note": { "type": "string", "description": "wakeup: progress note appended to the loop progress log." },
                "plan": { "type": "string", "description": "wakeup: replacement plan text (agent-maintained)." },
                "summary": { "type": "string", "description": "finish: final summary (required) — what was achieved, what remains." },
                "loop_id": { "type": "string", "description": "delete: target loop id (default = the loop bound to this session)." }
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
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("缺少 action（必填：create/wakeup/status/pause/finish/delete）")?;
        match action {
            "create" => self.action_create(&parsed, context).await,
            "wakeup" => self.action_wakeup(&parsed, context).await,
            "status" => self.action_status(context).await,
            "pause" => self.action_pause(&parsed, context).await,
            "finish" => self.action_finish(&parsed, context).await,
            "delete" => self.action_delete(&parsed, context).await,
            other => Err(format!(
                "未知 action `{other}`（合法：create/wakeup/status/pause/finish/delete）"
            )),
        }
    }
}

// ── 通用提取 helper ─────────────────────────────────────────────────

fn opt_str<'a>(parsed: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    parsed
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn opt_u64(parsed: &serde_json::Value, key: &str) -> Option<u64> {
    parsed.get(key).and_then(|v| v.as_u64())
}

/// create/wakeup 共用：排程参数（delay_secs | cron 互斥）→ (next, cron)。
/// 两者都不给 = None（create 合法——等后续 wakeup 自配速；wakeup 面
/// 由 compute_next_wake 的「必给其一」拒绝）。
fn resolve_schedule(
    parsed: &serde_json::Value,
    ts: i64,
) -> Result<Option<(Option<i64>, Option<String>)>, String> {
    // 显式非法值（delay_secs=0）直达真相源 loud 拒，不静默折叠成「未给」，
    // 与 wakeup 面同口径（BUG-20261229-016）。
    let delay = opt_u64(parsed, "delay_secs");
    let cron = opt_str(parsed, "cron").map(String::from);
    if delay.is_none() && cron.is_none() {
        return Ok(None);
    }
    let (next, cron_set) = nemesis_loop::compute_next_wake(ts, delay, cron.as_deref())?;
    Ok(Some((next, cron_set)))
}

impl LoopsTool {
    // ── create ─────────────────────────────────────────────────────

    async fn action_create(
        &self,
        parsed: &serde_json::Value,
        context: &RequestContext,
    ) -> Result<String, String> {
        let goal = opt_str(parsed, "goal")
            .ok_or("缺少 goal（必填——loop 的目标陈述，唤醒消息原文引用）")?;

        // estop 全冻结：创建也拒（新活动面；delete 例外见模块头总表）。
        if self.estop.is_engaged() {
            return Err(estop_frozen_msg());
        }

        // 超长 loud 拒绝（BUG-20261128-012 同族）：目标陈述截断 = 篡改
        // 意志，与 WSAPI/CLI create 同语义（note/plan 走 journal 封顶是
        // 另一哲学——进度记录保持流动）。
        if goal.chars().count() > MAX_TEXT_CHARS {
            return Err(format!(
                "goal 超长（>{} 字符），请精简后再创建",
                MAX_TEXT_CHARS
            ));
        }

        // 结构护栏①：预算至少一维必填——agent 无预算自建循环 = 无限燃烧。
        let budget = nemesis_loop::LoopBudget {
            max_turns_total: opt_u64(parsed, "budget_turns").unwrap_or(0),
            wall_clock_budget_secs: opt_u64(parsed, "budget_wall_clock_secs").unwrap_or(0),
            max_tokens: opt_u64(parsed, "budget_tokens").unwrap_or(0),
        };
        if budget.max_turns_total == 0
            && budget.wall_clock_budget_secs == 0
            && budget.max_tokens == 0
        {
            return Err(
                "预算缺失：budget_turns / budget_wall_clock_secs / budget_tokens 至少给一维 > 0（无预算的循环会无限唤醒烧 token——这是硬性护栏）"
                    .to_string(),
            );
        }

        // 排程参数面校验先于状态面闸（都不给 = 等 wakeup 自配速；同时给
        // delay+cron 的互斥报错不该被单 active 闸掩蔽——模型自纠需要准确
        // 的参数错误信号）。
        let ts = now_ms();
        let schedule = resolve_schedule(parsed, ts)?;

        // 结构护栏②：每会话同时只允许一个 active loop。
        if let Some(existing) = list_loops(&self.loops_dir)
            .into_iter()
            .find(|st| st.session_key == context.session_key && st.status == LoopStatus::Active)
        {
            return Err(format!(
                "本会话已有 active loop {}（每会话同时只允许一个）——先 loops(action=status) 查看，收尾用 finish、废弃用 delete",
                existing.id
            ));
        }

        let session_key = context.session_key.clone();
        let st = create_loop(&self.loops_dir, |id| {
            let mut st = LoopState::new(id.clone(), goal.to_string(), session_key.clone(), ts);
            st.created_by = LoopCreator::Agent;
            st.budget = budget;
            if let Some((next, cron_set)) = schedule {
                st.next_wake_ms = next;
                st.cron = cron_set;
            }
            // token 基线：显式配了 budget_tokens 且台账在场 → 记创建时刻
            // 已耗 token（spent.tokens = 现值 − 基线，只算 loop 期间）；
            // 台账缺席 = 基线 0（按全量现值计，CLI create 同分支语义）。
            if st.budget.max_tokens > 0
                && let Some(ref ds) = self.data_store
                && let Ok(agg) = ds.aggregate_session_usage(&session_key)
            {
                st.tokens_base = (agg.input_tokens.max(0) + agg.output_tokens.max(0)) as u64;
            }
            st.push_progress(ts, format!("[create] 目标：{goal}（agent 自建）"));
            Ok(st)
        })?;

        let when = st
            .next_wake_ms
            .map(nemesis_loop::format_wake_time)
            .unwrap_or_else(|| "未排程（等 wakeup 自配速）".to_string());
        Ok(format!(
            "已创建 loop {}（created_by=agent）绑定本会话。目标：{}。首次唤醒：{}。预算 turns<={} 墙钟<={}s tokens<={}。",
            st.id,
            st.goal,
            when,
            st.budget.max_turns_total,
            st.budget.wall_clock_budget_secs,
            st.budget.max_tokens
        ))
    }

    // ── wakeup ─────────────────────────────────────────────────────

    async fn action_wakeup(
        &self,
        parsed: &serde_json::Value,
        context: &RequestContext,
    ) -> Result<String, String> {
        let note = opt_str(parsed, "note");
        let plan = opt_str(parsed, "plan");

        // estop 全冻结：排程也拒（计划钦定「注入闸 + loop 工具拒绝」双保险
        // 之二；驱动器 sweep 冻结期零动作是之一）。
        if self.estop.is_engaged() {
            return Err(estop_frozen_msg());
        }

        // 快照预检只作提前失败优化（提示语用）；状态机校验与落盘在锁内以
        // 盘上最新状态重做（BUG-20261125-003 RMW 串行化）。
        let snap = find_bound_loop(&self.loops_dir, &context.session_key)?
            .ok_or_else(|| "本会话未绑定任何 loop（可 loops(action=create) 自建，或由人经 CLI/WSAPI 创建并绑定）".to_string())?;
        if snap.status != LoopStatus::Active {
            return Err(match snap.status {
                LoopStatus::Paused | LoopStatus::Parked => format!(
                    "loop {} 当前状态 {}（仅人可暂停/恢复）——请告知用户经 CLI `loop resume` 或 WSAPI loops.resume 解除",
                    snap.id,
                    snap.status.as_str()
                ),
                t => format!("loop {} 已终态（{}），无法再排程", snap.id, t.as_str()),
            });
        }

        let ts = now_ms();
        // 排程合法性纯函数校验锁外做（不依赖状态）；裁决与落盘锁内。
        let (next, cron_set) = nemesis_loop::compute_next_wake(
            ts,
            opt_u64(parsed, "delay_secs"),
            opt_str(parsed, "cron"),
        )?;
        let st = update_loop(&self.loops_dir, &snap.id, |st| {
            if st.status != LoopStatus::Active {
                return Err(format!(
                    "loop {} 当前状态 {}，无法排程（仅 active 可自配速）",
                    st.id,
                    st.status.as_str()
                ));
            }
            st.next_wake_ms = next;
            st.cron = cron_set;
            if let Some(p) = plan {
                // 超长封顶（BUG-20261128-012）：agent 面不拒绝（journal 保持
                // 流动，拒绝烧轮次），存储侧截断。
                st.plan = cap_text(p);
            }
            if let Some(n) = note {
                st.push_progress(ts, n.to_string());
            }
            Ok(true)
        })?;
        let when = st
            .next_wake_ms
            .map(nemesis_loop::format_wake_time)
            .unwrap_or_else(|| "unknown".to_string());
        Ok(format!(
            "已排程：loop {} 将在 {} 唤醒本会话（{}）。届时你会收到唤醒消息并自主决定继续/调整/收尾。",
            st.id,
            when,
            if st.cron.is_some() {
                "周期 cron"
            } else {
                "一次性"
            }
        ))
    }

    // ── status ─────────────────────────────────────────────────────

    async fn action_status(&self, context: &RequestContext) -> Result<String, String> {
        let st = find_bound_loop(&self.loops_dir, &context.session_key)?
            .ok_or_else(|| "本会话未绑定任何 loop（可 loops(action=create) 自建）".to_string())?;
        // spent 墙钟现算（BUG-20261129-032：旧 spent.wall_clock_secs 零写入
        // 点恒 0，agent 会拿假账做自配速决策；换算单一真相源在 nemesis-loop）。
        let spent = serde_json::json!({
            "turns": st.spent.turns,
            "tokens": st.spent.tokens,
            "wall_clock_secs": nemesis_loop::wall_clock_elapsed_secs(st.started_at_ms, now_ms()),
        });
        serde_json::to_string(&serde_json::json!({
            "id": st.id,
            "status": st.status.as_str(),
            "created_by": st.created_by.as_str(),
            "goal": st.goal,
            "plan": st.plan,
            "next_wake": st.next_wake_ms.map(nemesis_loop::format_wake_time),
            "cron": st.cron,
            "budget": st.budget,
            "spent": spent,
            "progress_tail": st.progress_tail(5).iter().map(|e| e.text.clone()).collect::<Vec<_>>(),
            "finish_summary": st.finish_summary,
        }))
        .map_err(|e| format!("serialize failed: {e}"))
    }

    // ── pause ──────────────────────────────────────────────────────

    async fn action_pause(
        &self,
        parsed: &serde_json::Value,
        context: &RequestContext,
    ) -> Result<String, String> {
        let note = opt_str(parsed, "note");

        // estop 全冻结：暂停也拒（状态变更面；冻结期 sweep 本就零动作，
        // 拒绝保持语义单纯——见模块头总表）。
        if self.estop.is_engaged() {
            return Err(estop_frozen_msg());
        }

        let snap = find_bound_loop(&self.loops_dir, &context.session_key)?
            .ok_or_else(|| "本会话未绑定任何 loop（可 loops(action=create) 自建）".to_string())?;
        let ts = now_ms();
        let st = update_loop(&self.loops_dir, &snap.id, |st| {
            if st.status != LoopStatus::Active {
                return Err(format!(
                    "loop {} 当前状态 {}，仅 active 可暂停",
                    st.id,
                    st.status.as_str()
                ));
            }
            st.status = LoopStatus::Paused;
            st.push_progress(
                ts,
                match note {
                    Some(n) => format!("[paused-by-agent] {n}"),
                    None => "[paused-by-agent] agent 主动暂停".to_string(),
                },
            );
            Ok(true)
        })?;
        Ok(format!(
            "loop {} 已暂停。resume 不在 agent 工具面——请告知用户经 CLI `loop resume` / WSAPI loops.resume / Dashboard 解除。",
            st.id
        ))
    }

    // ── finish ─────────────────────────────────────────────────────

    async fn action_finish(
        &self,
        parsed: &serde_json::Value,
        context: &RequestContext,
    ) -> Result<String, String> {
        let summary = opt_str(parsed, "summary").ok_or("缺少 summary（必填——收尾必须留下总结）")?;

        let snap = find_bound_loop(&self.loops_dir, &context.session_key)?
            .ok_or_else(|| "本会话未绑定任何 loop".to_string())?;
        if snap.status.is_terminal() {
            return Ok(format!(
                "loop {} 已是终态（{}），无需重复收尾{}",
                snap.id,
                snap.status.as_str(),
                snap.finish_summary
                    .as_deref()
                    .map(|s| format!("；已有总结：{s}"))
                    .unwrap_or_default()
            ));
        }
        let ts = now_ms();
        // 锁内 RMW（BUG-20261125-003）：终态判定用锁内最新状态（快照预检
        // 与落盘之间驱动器可能刚 park / 人可能刚 remove）。返回锁内终态
        // 供消息生成。
        let st = update_loop(&self.loops_dir, &snap.id, |st| {
            if st.status.is_terminal() {
                // 已终态：幂等命中，不重复写（消息按返回态生成）。
                return Ok(false);
            }
            st.status = LoopStatus::Done;
            // 超长封顶（BUG-20261128-012）：summary 同 plan 语义。
            st.finish_summary = Some(cap_text(summary));
            st.next_wake_ms = None;
            st.cron = None;
            st.push_progress(ts, format!("[finish] {summary}"));
            Ok(true)
        })?;
        if st.status.is_terminal() && st.finish_summary.is_some() {
            Ok(format!(
                "loop {} 已收尾（done）。驱动器不再唤醒本会话。总结已入进度日志。",
                st.id
            ))
        } else {
            // 锁内刚被判终态（他人收尾/预算 park）——诚实上报不假装成功。
            Ok(format!(
                "loop {} 在收尾前已进入终态（{}）——无需重复收尾{}",
                st.id,
                st.status.as_str(),
                st.finish_summary
                    .as_deref()
                    .map(|s| format!("；已有总结：{s}"))
                    .unwrap_or_default()
            ))
        }
    }

    // ── delete（创建者二分——用户拍板核心约束）─────────────────────

    async fn action_delete(
        &self,
        parsed: &serde_json::Value,
        context: &RequestContext,
    ) -> Result<String, String> {
        let named_id = opt_str(parsed, "loop_id");
        // 目标裁决：显式 loop_id 点名（可删历史 done loop 清理）；缺省 =
        // 当前绑定。estop 冻结期允许（删状态文件不产生新活动面——模块头
        // 总表明文例外）。
        let target = match named_id {
            Some(id) => {
                load_loop(&self.loops_dir, id)?.ok_or_else(|| format!("loop {id} 不存在"))?
            }
            None => find_bound_loop(&self.loops_dir, &context.session_key)?
                .ok_or_else(|| "本会话未绑定任何 loop（也可用 loop_id 点名删除）".to_string())?,
        };

        // 创建者二分（2026-12-09 用户拍板）：agent 只能删自己创建的。
        if target.created_by != LoopCreator::Agent {
            return Err(format!(
                "loop {} 由用户创建（created_by=user），agent 无法删除——请告知用户经 CLI `loop remove {}` / WSAPI loops.remove / Dashboard 循环页移除",
                target.id, target.id
            ));
        }

        // remove_loop 进程锁内执行（与 update/create 串行——防删后写回复活）。
        let existed = remove_loop(&self.loops_dir, &target.id)?;
        if !existed {
            // 锁外快照在场、锁内已被他人删——幂等诚实上报。
            return Ok(format!("loop {} 已不存在（可能已被移除）", target.id));
        }
        Ok(format!(
            "loop {} 已删除（agent 自建自清）。状态文件已移除，驱动器不再扫描。",
            target.id
        ))
    }
}

#[cfg(all(test, feature = "loop"))]
mod tests;
