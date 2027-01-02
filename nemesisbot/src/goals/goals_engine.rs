//! 【游离域标记 2026-12-11】目标（goals）域已归目录 goals/（批0 2026-12-11）：goals_engine/goal_tool 已入域门，
//! 仍未回归底层 crate（无归属）。未来要修复、独立、继续整合。
//!
//! 目标系统评估闸驱动器（gateway 侧；feature=`goals`）。
//!
//! 计划真相源：`docs/REPORT/2026-11-16_目标系统计划.md`（D-Q0~Q12）。
//!
//! 职责单一：**watcher**——订阅 bus outbound（带会话键的终局回复 = turn
//! 结束）触发评估闸；评估（LLM 独立评审 goal.md + 申报 + 证据）→ ACCEPT
//! 落 done（唯一 done 出口）/ REJECT 注入缺口轮；无申报 = 默认续轮（零
//! LLM）。证据面 = `GoalMaterialRegistry`（gateway 建一次的单例 Arc，
//! ToolEventHook 捕获端写入，本模块评估时**读窥**——snapshot 不清，结论
//! 路径整段 clear）。全部裁决逻辑在 nemesis-goals `gate`（纯函数可单
//! 测），本模块只管 IO、LLM 调用与注入（nemesis-loop 驱动器同款分层）。
//!
//! 并发防护：进程级评估互斥锁 + chat_log total 行数单调 cursor（同一
//! turn 的多条终局帧只评第一次；人在场的新消息推进 cursor → 下一轮
//! 评估）。合格触发帧 spawn 独立评估任务（BUG-20261207-013：select 臂
//! 不得被分钟级评估 LLM 阻塞——阻塞即触发帧/事件帧广播 Lagged 永久丢
//! 失 = goal 自主链静默断链），eval_lock（tokio Mutex FIFO）串行真实
//! 评估。estop 冻结期跳过评估（goal 状态不动，release 后下一 turn
//! 照常）；评估途中急停在预算落账**之前**拦截（丢弃本轮 CONTINUE：
//! 不扣轮数预算、不注入——enable 只解 blocked 不重置 rounds_used，
//! 先扣后弃等于预算永久虚耗）。
//!
//! 会话 → AgentLoop 解析复刻 `resolve_session_loop` 单一裁决序（agents
//! bridge → projects bridge → 主槽 Weak-style 引用），评估用 LLM 走
//! `chore_completion_ex`（与 gateway 杂务同源：墙钟护栏 + 空输出拒绝 +
//! aux 账本；默认主模型，goal `eval_model="small"` 才走杂务槽，D-Q5）。
//!
//! 本模块同时提供 [`workspace_goals_guard`]——文件保护闭包（D-Q3 创建者
//! 二分）装进 WorkspaceBoundary（主 agent / 集群 worker / executor 子
//! 进程）；非 goals feature 构建 = None（不设防）。

// BUG-20261128-035：HashMap/PathBuf 仅 goals feature 门内使用，无条件
// use 在关 feature 构建（ET 裁剪矩阵等）产生 unused_imports 警告——按门拆分。
#[cfg(feature = "goals")]
use std::collections::HashMap;
use std::path::Path;
#[cfg(feature = "goals")]
use std::path::PathBuf;
use std::sync::Arc;

/// 目标系统文件保护闭包（WorkspaceBoundary.goals_guard 供给面）。
///
/// 非 goals feature 构建 = None（feature 裁剪形态不设防）；goals 构建 =
/// 读注册表取创建者 + `gate::fence_denial` 裁决。注册表读取失败
/// （损坏）= fail-open 放行 + WARN（注册表损坏是异常态，阻断全部文件写
/// 的代价高于放行——保护面由评估闸状态与 Dashboard 兜底）。
pub fn workspace_goals_guard(
    ws_root: &Path,
) -> Option<Arc<dyn Fn(&str) -> Option<String> + Send + Sync>> {
    #[cfg(feature = "goals")]
    {
        let root = ws_root.to_path_buf();
        Some(Arc::new(move |rel: &str| {
            let registry = match nemesis_goals::load_registry(&root) {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!("[Goals] registry read failed in guard, fail-open: {e}");
                    return None;
                }
            };
            nemesis_goals::fence_denial(rel, &|id: &str| {
                registry.iter().find(|e| e.id == id).map(|e| e.created_by)
            })
        }))
    }
    #[cfg(not(feature = "goals"))]
    {
        let _ = ws_root;
        None
    }
}

/// 出站订阅端 Lagged 处理（BUG-20261117-076）：丢帧先入 bus 出站丢失
/// 账本再 WARN。bus 记账协议（`nemesis-bus` `record_outbound_lagged`：
/// 全部订阅端 recv() 返回 Lagged(n) 时入账）此前在本 watcher 只 warn
/// 不入账——`lagged_outbound()` 指标漏计（其余生产订阅端 adapters/
/// web_init/local_dispatch/projects/channel_approval/post_agent/web
/// pump 均已入账，此处是家族横扫的唯一漏网点）。
#[cfg(feature = "goals")]
fn note_outbound_lagged(bus: &nemesis_bus::MessageBus, n: u64) {
    bus.record_outbound_lagged(n);
    tracing::warn!("[Goals] outbound stream lagged, dropped {n} frames");
}

/// 触发终局帧的投递面（BUG-20261217-004）：CONTINUE 注入回给绑定会话
/// 所在通道的原生去向——非 web 通道（telegram/IM 等）原样透传帧携带的
/// channel/chat_id（回复按会话原生通道投回），web 通道保留 conv_router
/// 活页绑定解析（tab 实时推送优化，回归锚 BUG-20261117-goals-echo）。
#[cfg(feature = "goals")]
#[derive(Clone, Debug)]
struct EvalOrigin {
    channel: String,
    chat_id: String,
}

/// 目标评估闸驱动器（watcher）。gateway 装配点 spawn 一次常驻。
#[cfg(feature = "goals")]
pub fn spawn_goals_engine(
    bus: Arc<nemesis_bus::MessageBus>,
    main_loop_ref: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    estop: Arc<nemesis_agent::estop::EstopState>,
    workspace: PathBuf,
    material: Option<Arc<nemesis_agent::goal_material::GoalMaterialRegistry>>,
    conv_router: nemesis_web::SharedConvRouter,
) -> tokio::task::JoinHandle<()> {
    spawn_goals_engine_with_engine(bus, main_loop_ref, estop, workspace, material, conv_router).0
}

/// 装配变体：同时返回引擎句柄（回归锁需要从外部持 eval_lock 模拟评估
/// 慢、检查证据消费面；生产走 [`spawn_goals_engine`] 薄壳）。
#[cfg(feature = "goals")]
pub(crate) fn spawn_goals_engine_with_engine(
    bus: Arc<nemesis_bus::MessageBus>,
    main_loop_ref: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    estop: Arc<nemesis_agent::estop::EstopState>,
    workspace: PathBuf,
    material: Option<Arc<nemesis_agent::goal_material::GoalMaterialRegistry>>,
    conv_router: nemesis_web::SharedConvRouter,
) -> (tokio::task::JoinHandle<()>, Arc<GoalsEngine>) {
    let engine = Arc::new(GoalsEngine {
        bus,
        main_loop_ref,
        estop,
        workspace,
        conv_router,
        eval_lock: tokio::sync::Mutex::new(()),
        cursors: tokio::sync::Mutex::new(HashMap::new()),
        material,
        idle_signatures: std::sync::Mutex::new(HashMap::new()),
    });
    let task_engine = Arc::clone(&engine);
    let handle = tokio::spawn(async move {
        let engine = task_engine;
        let mut outbound_rx = engine.bus.subscribe_outbound();
        loop {
            match outbound_rx.recv().await {
                Ok(outbound) => {
                    let sk = outbound.meta.session_key.as_deref();
                    if nemesis_goals::should_eval_on_outbound(
                        sk,
                        outbound.meta.receipt,
                        outbound.meta.occupies,
                    ) {
                        let key = outbound.meta.session_key.clone().unwrap_or_default();
                        // 触发帧投递面（BUG-20261217-004）：goal 绑定
                        // 会话可活在任何通道，CONTINUE 注入去向以本轮
                        // 终局帧的 channel/chat_id 为准（非 web 透传）。
                        let origin = EvalOrigin {
                            channel: outbound.channel.clone(),
                            chat_id: outbound.chat_id.clone(),
                        };
                        // 独立任务评估（BUG-20261207-013）：recv 循环不得被
                        // 分钟级评估 LLM 阻塞——内联 await 会把 watcher 停在
                        // 评估窗（单次 ≤300s 墙钟 ×3 次尝试）里，期间出站
                        // 触发帧堆积进广播缓冲，溢出即 Lagged 永久丢失：丢
                        // 的正是 goal 会话的 turn 终局触发帧 → Continue 注
                        // 入不发 → 自主链静默断链（无人值守是本模块主场景，
                        // 且本 watcher 无 SSE 同款 resync 兜底，丢帧不可恢
                        // 复）。spawn 后循环微秒级返回继续消费；评估串行由
                        // eval_lock 保证（tokio Mutex FIFO，触发帧顺序 =
                        // 评估顺序），排队任务量以广播缓冲容量为上界，burst
                        // 安全。
                        let eng = Arc::clone(&engine);
                        tokio::spawn(async move { eng.evaluate(&key, Some(origin)).await });
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    note_outbound_lagged(&engine.bus, n);
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        tracing::info!("[Goals] engine watcher exited (bus closed)");
    });

    (handle, engine)
}

/// 注入入站 chat_id 解析（回归锚 BUG-20261117-goals-echo）：委托
/// `post_agent::resolve_inject_chat_id` 单一真相源（events/loops 注入器
/// 同款）——conv_router 活页绑定优先（回复推回打开的 Dashboard tab），
/// 无绑定回落 `web:<会话id>` 通道原生形态（死会话软失败，回复仍按
/// session_key 落历史）。
#[cfg(feature = "goals")]
fn inject_chat_id(router: &nemesis_web::SharedConvRouter, session_key: &str) -> String {
    crate::commands::gateway::post_agent::resolve_inject_chat_id(session_key, router)
}

#[cfg(feature = "goals")]
pub(crate) struct GoalsEngine {
    bus: Arc<nemesis_bus::MessageBus>,
    /// 主 loop 引用（与 AppState 同源的 `Arc<RwLock<Option<Arc<AgentLoop>>>>`，
    /// agent 重启自动跟进；评估 LLM 调用与注入都经它解析）。
    main_loop_ref: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    estop: Arc<nemesis_agent::estop::EstopState>,
    workspace: PathBuf,
    /// 会话→活跃 web 连接路由（conv_router，cron 同源）：CONTINUE 注入的
    /// 入站 chat_id 用它解析出 `web:<conn>` 实时推回打开的 Dashboard
    /// tab；无绑定（tab 已关/服务端形态）回落裸 session_key——回复仍按
    /// session_key 落历史，只少实时推送（软失败语义与 cron 投递一致）。
    conv_router: nemesis_web::SharedConvRouter,
    /// 评估互斥（进程级单评估——并发终局帧串行进闸）。
    eval_lock: tokio::sync::Mutex<()>,
    /// session → 已评估时的 chat_log total 行数（同 turn 双评防线）。
    cursors: tokio::sync::Mutex<HashMap<String, usize>>,
    /// 证据捕获注册表（提案式评估闸 P2）：ToolEventHook 捕获端写入，
    /// 评估时读窥（snapshot）；结论路径整段 clear。None（headless /
    /// 装配变体 / 非 goals 构建形态）= 空证据诚实降级（评估照常，提示
    /// 词呈现「无工具记录」——不反向阻塞评估闸）。
    material: Option<Arc<nemesis_agent::goal_material::GoalMaterialRegistry>>,
    /// session → 上一轮 (tool,args) 有序序列签名（空转闸条件 B 判定素材，
    /// §2.4）。内存态与 cursors 同款（结论路径才推进，BUG-20270102-013）
    /// ——重启清零 = 空转计数重新累计，无害：计数误零的方向是「多给一轮
    /// 产出机会」而非「误停」。
    idle_signatures: std::sync::Mutex<HashMap<String, Option<u64>>>,
}

/// 单次评估的 LLM 调用上限（解析失败重试；全败 = blocked(eval-failure)）。
#[cfg(feature = "goals")]
const EVAL_ATTEMPTS: usize = 3;

/// 空转停车阈值（提案式评估闸 §2.4；常量非配置——qwen 三连空转同款，阈值
/// 暴露成配置 = 可被误调成永远不停或一轮就停，两向都是坑；真人消息在场 /
/// 产出轮即归零，误停方向被「多停一次 enable 即回」托底）。
#[cfg(feature = "goals")]
const IDLE_ROUNDS_LIMIT: u32 = 3;

#[cfg(feature = "goals")]
impl GoalsEngine {
    /// 证据读窥（提案式评估闸 P2）：snapshot 时序 clone、**不清**——
    /// 清除权在结论路径（[`Self::clear_material`]）。注册表缺席（装配
    /// 变体）= 空证据诚实降级。
    fn snapshot_material(&self, session_key: &str) -> Vec<nemesis_goals::ToolResultRecord> {
        self.material
            .as_ref()
            .map(|reg| reg.snapshot(session_key))
            .unwrap_or_default()
    }

    /// 结论路径证据清除（提案式评估闸 P2）：评估结论落定（accept/reject
    /// / eval-failure 停车 / budget 墙 / idle-pause / 注入落定）即整段
    /// 清除——下一 turn 从零累积；无结论路径（LLM 硬失败 / 停机窗口 /
    /// estop 丢弃 / 会话缺席）不清——同 turn 补评帧仍拿全量证据。
    ///
    /// 与 P1 take/restore 消费语义 1:1 对齐：P1 的 restore 点（无结论）
    /// = 本形态的「不清」点；P1 的消费点（take 后未 restore）= 本形态的
    /// clear 点。注册表自带会话预算帽（256KB/会话 + 128 会话 LRU），即使
    /// 某 clear 点被未来改动漏掉也不会无界增长（BUG-20261116-001 家族
    /// 防线下沉到注册表层）。
    fn clear_material(&self, session_key: &str) {
        if let Some(reg) = &self.material {
            reg.clear(session_key);
        }
    }

    /// 会话 → AgentLoop 解析（复刻 resolve_session_loop 单一裁决序：
    /// agents bridge → projects bridge → 主槽）。None = 停机窗口/会话
    /// 归属不可解析——本轮评估诚实跳过。
    fn loop_for_session(&self, session_key: &str) -> Option<Arc<nemesis_agent::r#loop::AgentLoop>> {
        if let Some(agent_id) = nemesis_web::handlers::agents::agent_owner_of(session_key)
            && let Some(bridge) = nemesis_web::handlers::agents::agents_bridge()
            && let Ok(l) = bridge.loop_for_agent(&agent_id)
        {
            return Some(l);
        }
        if let Some(bridge) = nemesis_web::handlers::projects::projects_bridge() {
            match bridge.owner_of(session_key) {
                Ok(Some(pid)) => {
                    if let Some(l) = bridge.loop_for_session(&pid) {
                        return Some(l);
                    }
                }
                Ok(None) => {}
                // BUG-20261224-002：归属读不出 ≠ 无绑定——None = 本轮
                // 评估诚实跳过（静默落主槽会在主工作区上下文里评估项目
                // 会话，评估语义错位）。
                Err(e) => {
                    tracing::warn!("[goals] 会话归属暂不可判，本轮评估跳过：{e}");
                    return None;
                }
            }
        }
        self.main_loop_ref.read().clone()
    }

    /// 评估闸主体（turn 结束触发；提案式评估闸 §2.2 流程反转）。
    ///
    /// 入口段（estop / 证据读窥 / registry / cursor / goal.md）与旧形态
    /// 一致；分叉点 = `entry.pending_done`：有申报走提案评审路径（评估
    /// LLM 调一次，accept/reject），无申报走默认续轮路径（零 LLM，
    /// budget-first + 空转硬闸 + 短教学块注入）。done 只能由评估闸 accept
    /// 判定（D-Q7 精化：agent 申报 ≠ 生效）。
    ///
    /// 证据面（P2，替代 P1 take/restore）：入口只**读窥**（snapshot 不
    /// 清）——BUG-20261118-154 的「入口消费防无界增长」职责已下沉到注册
    /// 表自带预算帽（256KB/会话 + 128 会话 LRU），引擎侧按结论语义精确
    /// 清除：结论落定 = 整段 clear（[`Self::clear_material`]），无结论 =
    /// 保留（同 turn 补评帧拿全量证据）。无 goal 绑定会话的注册表条目由
    /// 会话数上限兜底逐出，不再需要「入口无差别消费」兜结构洞。
    ///
    /// `origin` = 触发终局帧的投递面（BUG-20261217-004）；None 只出现在
    /// 测试直呼形态。
    async fn evaluate(&self, session_key: &str, origin: Option<EvalOrigin>) {
        let _guard = self.eval_lock.lock().await;
        // estop 冻结：评估闸全冻结，goal 状态不动（release 后下一 turn 照常）。
        if self.estop.is_engaged() {
            return;
        }
        // 证据读窥（不清；结论路径 clear——见 snapshot_material/clear_material
        // doc）。捕获端过滤（subagent:/cluster_rpc: 键族不进注册表）在
        // GoalMaterialRegistry::record 内（BUG-20261217-002 家族）。
        let tool_records = self.snapshot_material(session_key);
        let entries = match nemesis_goals::load_registry(&self.workspace) {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!("[Goals] registry read failed, skip eval: {e}");
                return;
            }
        };
        let Some(entry) = entries
            .iter()
            .find(|e| e.session_key == session_key && e.status == nemesis_goals::GoalStatus::Active)
            .cloned()
        else {
            return;
        };
        // 同 turn 双评防线：chat_log total 行数未变 = 该 turn 已评过。
        //
        // BUG-20261217-003：cursor 语义收严为「该 total 已成功评估」——
        // 此处只检查**不写入**，写入收口到 [`Self::advance_cursor`]，且只在
        // 评估结论落定后调用。prev_total 顺带快照（空转闸「本轮新增行」
        // 真人判定的素材边界，§2.4）。
        let (rows, total, _has_more, _oldest) =
            nemesis_agent::chat_log::read_chat_log(session_key, 60, None);
        let prev_total = {
            let cursors = self.cursors.lock().await;
            if cursors.get(session_key) == Some(&total) {
                return;
            }
            cursors.get(session_key).copied()
        };
        // 材料：goal.md 全文（每次评估重读——单一真相源，人改下轮生效）。
        let goal_md = match nemesis_goals::read_goal_md(&self.workspace, &entry.id) {
            Ok(Some(md)) => md,
            Ok(None) => {
                tracing::warn!(
                    "[Goals] goal {} md file missing (deleted by hand?), skip eval",
                    entry.id
                );
                return;
            }
            Err(e) => {
                tracing::warn!("[Goals] goal {} md read failed, skip eval: {e}", entry.id);
                return;
            }
        };
        // 提案分叉（§2.2）：申报在注册表 = 提案评审；缺席 = 默认续轮。
        match entry.pending_done.clone() {
            Some(pending) => {
                self.evaluate_proposal(
                    &entry,
                    &pending,
                    &goal_md,
                    &tool_records,
                    &rows,
                    total,
                    origin,
                )
                .await;
            }
            None => {
                self.default_continuation(&entry, &tool_records, &rows, total, prev_total, origin)
                    .await;
            }
        }
    }

    /// 提案评审路径（§2.2/§2.5b）：评估 LLM 只调一次，判断申报是否被
    /// 工具记录支持。**预算豁免**（三轮复查修订 #13）：budget-first 只
    /// 属于默认续轮路径——预算耗尽的最后一轮申报被无视 + 墙上 enable 被
    /// 拒（budget 文案钦定「调整预算之后 enable 才有效」）会把「申报 =
    /// 唯一完成出口」卡死成「出口 = 人先调预算」的陷阱放大形态；豁免后
    /// accept 就地收口 / reject 就地 blocked，额外成本 ≤1 次 eval 有界。
    #[allow(clippy::too_many_arguments)]
    async fn evaluate_proposal(
        &self,
        entry: &nemesis_goals::GoalEntry,
        pending: &nemesis_goals::PendingDone,
        goal_md: &str,
        tool_records: &[nemesis_goals::ToolResultRecord],
        rows: &[serde_json::Value],
        total: usize,
        origin: Option<EvalOrigin>,
    ) {
        let prefer_small = entry.eval_model.as_deref() == Some("small");
        let started = std::time::Instant::now();
        let model_label = if prefer_small { "small" } else { "main" };
        let mut last_raw = String::new();
        for attempt in 0..EVAL_ATTEMPTS {
            let Some(loop_h) = self.loop_for_session(&entry.session_key) else {
                tracing::warn!(
                    "[Goals] goal {}: no agent loop for session (shutdown window?), skip proposal eval",
                    entry.id
                );
                // BUG-20261217-003：停机窗口是瞬态——不推 cursor、不记
                // 台账（无评估发生）、pending 保留；证据保留（读窥不清，
                // 同 turn 下一帧补评）。
                return;
            };
            let prompt = nemesis_goals::build_proposal_eval_prompt(
                goal_md,
                &pending.reason,
                tool_records,
                rows,
                entry.rounds_used,
                entry.max_rounds,
            );
            // T1①（BUG-20261217 理论风险）：4096——恒思考模型（glm-5 族
            // 先例：后端无视 thinking:disabled）思考吃光输出预算后 verdict
            // JSON 被截断；4096 给思考 + 单行 JSON 留足余量（配合
            // parse_verdict 前剥 `<think>` 块，截断形态也能落解）。
            match loop_h
                .chore_completion_ex("goal_eval", prompt, 4096, prefer_small)
                .await
            {
                Ok(raw) => match nemesis_goals::parse_verdict(&raw) {
                    Ok((verdict, reason)) => {
                        // BUG-20261217-003 + 落定契约：只有结论落定（apply
                        // 返回 true）才清证据 + 推 cursor。estop 丢弃臂返回
                        // false：证据保留（读窥不清）+ cursor 不推——release
                        // 后同 turn 残帧/下 turn 重评拿全量证据再评同一申报
                        // （pending 保留，评估 token 不白费；同 turn 残帧由
                        // cursor 检查放行重走评估）。
                        let settled = self.apply_proposal_verdict(
                            entry,
                            verdict,
                            reason,
                            model_label,
                            started,
                            &raw,
                            origin,
                        );
                        if settled {
                            // 评估结论已落定（台账留痕），推 cursor 关闭本
                            // turn。证据整段清除（结论路径，P2）：下一 turn
                            // 从零累积。
                            self.clear_material(&entry.session_key);
                            self.advance_cursor(&entry.session_key, total).await;
                        }
                        return;
                    }
                    Err(e) => {
                        last_raw = raw;
                        tracing::warn!(
                            "[Goals] goal {} proposal verdict parse failed (attempt {}/{}): {e}",
                            entry.id,
                            attempt + 1,
                            EVAL_ATTEMPTS
                        );
                    }
                },
                Err(e) => {
                    // LLM 调用硬失败（网络/配置）：诚实跳过本轮（同 turn
                    // 下帧补评），不进 blocked——与解析失败（确定性坏输出）
                    // 分性。pending 保留 + **证据保留**（P2 读窥不清；同
                    // turn 补评帧拿全量证据，P1 回插语义的读窥化）；
                    // 台账留 error 行可观测；不推 cursor。
                    self.record_eval(entry, "error", None, model_label, started, "");
                    tracing::warn!(
                        "[Goals] goal {} proposal eval llm call failed: {e}",
                        entry.id
                    );
                    return;
                }
            }
        }
        // 解析 EVAL_ATTEMPTS 次全败 → blocked(eval-failure) 诚实停车，不猜。
        // T1③：提示评估模型可调整。pending 保留（enable 后同提案重评——
        // 人修的是解析面不是主张面）。
        let message = format!(
            "评估输出连续 {EVAL_ATTEMPTS} 次无法解析为 JSON 判定，评估闸停车；检查评估模型（可在 Dashboard 编辑目标把评估模型改为 small 走杂务槽）后 enable 解锁"
        );
        self.record_eval(entry, "error", None, model_label, started, &last_raw);
        self.block_goal(&entry.id, "eval-failure", &message);
        // BUG-20261217-003：本 turn 已评（结论 = 停车落盘），推 cursor——
        // enable 解锁后同 turn 残帧不再重评重停。证据整段清除（结论
        // 路径，P2）。
        self.clear_material(&entry.session_key);
        self.advance_cursor(&entry.session_key, total).await;
    }

    /// cursor 推进（BUG-20261217-003）：唯一写入点，语义 =「该 total 行数
    /// 的 turn 已完成一次有结论的评估」。只在 apply_verdict 结论落定或
    /// eval-failure 停车后调用；estop 丢弃（结论未落定）/ 传输失败 / 停机
    /// 窗口不调用（同 turn 下帧可补评）。
    async fn advance_cursor(&self, session_key: &str, total: usize) {
        self.cursors
            .lock()
            .await
            .insert(session_key.to_string(), total);
    }

    /// 空转签名推进（BUG-20270102-013）：唯一写入点，与 cursor 同纪律——
    /// 只在结论路径调用（idle-pause 落盘 / inject-failure 停车 / 注入落定
    /// bump）。丢弃臂（estop / 占用闸 / bump 写盘失败 / 状态机让位）不推
    /// ——丢弃轮未消费，同 turn 重评必须与上一 turn 比较；判定期先插会把
    /// 本轮签名当 prev 自比较，产出轮被误计空转（方向 = 误停）。
    fn advance_idle_signature(&self, session_key: &str, sig: Option<u64>) {
        self.idle_signatures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(session_key.to_string(), sig);
    }

    /// 提案评审判定落地（§2.2 estop 两臂对称 + 状态机闸 + 占用闸 + 注入
    /// 接受度临界区全保留）：Accept → done（消费申报）；Reject → 缺口
    /// 反馈轮（预算墙上 = 就地 blocked 不注入）。`origin` = 触发终局帧
    /// 投递面（BUG-20261217-004，注入去向；None = 测试直呼，按 web 形态
    /// 解析）。
    ///
    /// 返回「结论是否落定」：`true` = 评估已出结论且台账留痕（外层据此
    /// 清证据 + 推 cursor）；`false` = 仅 estop 丢弃臂（台账已记但注册
    /// 表未动、pending 保留——外层保留证据 + 不推 cursor，release 后
    /// 同 turn 残帧/下 turn 重评拿全量证据再评同一申报，评估 token 不
    /// 白费）。
    #[allow(clippy::too_many_arguments)]
    fn apply_proposal_verdict(
        &self,
        entry: &nemesis_goals::GoalEntry,
        verdict: nemesis_goals::EvalVerdict,
        reason: Option<String>,
        model_label: &str,
        started: std::time::Instant,
        raw: &str,
        origin: Option<EvalOrigin>,
    ) -> bool {
        match verdict {
            nemesis_goals::EvalVerdict::Accept => {
                // 台账 verdict 值域沿旧名 "done"（§2.6：Dashboard 投影与
                // evals 历史兼容——accept 的语义就是旧 done）。
                self.record_eval(entry, "done", None, model_label, started, raw);
                // estop 途中急停（accept 臂）：在不可逆落账之前拦截——丢弃
                // 本轮 ACCEPT 且不动注册表（goal 保持 Active，申报保留）。
                // done 是终态（转移表无出边，重启=新建），estop 窗口内一次
                // ACCEPT 落账 = 永久关闭 goal，违背模块头「estop 冻结期
                // goal 状态不动」；评估 LLM 链路（chore_completion_ex）无
                // estop 闸，窗口（秒~分钟级，含 3 次重试）内用户可触发急停。
                // 评估留痕（record_eval）照常——审计面记录「评过、结论
                // accept、被急停丢弃」。返回 false（结论未落定）：外层
                // 不清证据、不推 cursor——release 后同 turn 残帧/下 turn
                // 重评拿全量证据可再次 accept。
                if self.estop.is_engaged() {
                    tracing::info!(
                        "[Goals] estop engaged during eval window, drop ACCEPT without state write"
                    );
                    return false;
                }
                // 状态机闸（BUG-20261118-154）：评估 LLM 窗口（秒~分钟级，
                // 含 3 次重试）内人可能已 disable——paused→done 是转移表
                // 禁止的非法态。闭包在注册表锁内重读 fresh 态，仅 Active
                // 才落 done；状态已变 = 引擎让位人操作（跳过 + warn）。
                // 消费申报（pending_done=None）：accept 已生效，重复消费
                // 无意义；idle/pause 计数一并清（终态干净）。
                let mut wrote = false;
                if let Err(e) = nemesis_goals::update_registry(&self.workspace, |entries| {
                    match entries.iter_mut().find(|e| e.id == entry.id) {
                        Some(e) if e.status == nemesis_goals::GoalStatus::Active => {
                            e.status = nemesis_goals::GoalStatus::Done;
                            e.blocked_code = None;
                            e.blocked_message = None;
                            e.pending_done = None;
                            e.idle_rounds = 0;
                            e.pause_reason = None;
                            e.updated_at_ms = now_ms();
                            wrote = true;
                        }
                        Some(e) => tracing::warn!(
                            "[Goals] goal {} state moved to {} during eval window, done write skipped (transition table)",
                            entry.id,
                            e.status.as_str()
                        ),
                        None => {}
                    }
                    Ok(())
                }) {
                    tracing::warn!("[Goals] goal {} done transition failed: {e}", entry.id);
                    // 台账已记 accept（结论落定）；写盘失败不影响落定判定。
                    return true;
                }
                if wrote {
                    tracing::info!(
                        "[Goals] goal {} ACCEPT — evaluation gate closed the loop (rounds {})",
                        entry.id,
                        entry.rounds_used
                    );
                }
                true
            }
            nemesis_goals::EvalVerdict::Reject => {
                // 台账 gap 键复用 reject 理由（§2.6：缺口注记通道不新增键）。
                self.record_eval(
                    entry,
                    "reject",
                    reason.as_deref(),
                    model_label,
                    started,
                    raw,
                );
                // estop 途中急停（reject 臂）：在预算落账之前拦截——丢弃
                // 本轮 REJECT 且不动注册表（rounds_used 不 bump、不注入、
                // 不 block）。enable 只解 blocked 不重置 rounds_used，先
                // bump 后丢弃 = 丢弃轮的预算永久虚耗。pending_done 保留。
                // 返回 false（结论未落定）：外层不清证据、不推 cursor——
                // release 后同 turn 残帧/下 turn 重评拿全量证据再评同一
                // 申报（评估已花掉的 token 不白费）。
                if self.estop.is_engaged() {
                    tracing::info!(
                        "[Goals] estop engaged during eval window, drop REJECT without budget"
                    );
                    return false;
                }
                // 墙上 reject（§2.2）：预算已耗尽 → 就地 blocked 不注入。
                // reject 反馈轮会 bump 预算，墙上无预算可扣——诚实停车；
                // 预算判定基于评估开始时的条目快照（与 block_goal 同口径：
                // 申报路径全程不 bump，快照即准），人调预算 enable 后
                // pending 保留同提案重评。
                if let Some((code, message)) = nemesis_goals::budget_block_reason(entry) {
                    self.block_goal(&entry.id, &code, &message);
                    return true;
                }
                // 占用闸（BUG-20261212-046，预算落账**之前**）：会话不在
                // 盘上 = 注入无处可去，先 bump 后 skip 等于轮数预算虚耗。
                if !nemesis_agent::chat_log::session_occupied(&entry.session_key) {
                    tracing::warn!(
                        "[Goals] goal {} target session {} missing, skip reject round (budget not burned)",
                        entry.id,
                        entry.session_key
                    );
                    return true;
                }
                let mut bumped = false;
                let mut inject_rejected = false;
                // BUG-20261214-021：注入接受度并入预算落账临界区——publish
                // （同步广播 send，无 await，REGISTRY_LOCK 锁内安全）在 bump
                // 之前：拒绝 = 整表放弃不落盘 + blocked(inject-failure)
                // 诚实停车。状态机闸保持：publish 只在锁内 fresh Active 臂
                // 执行。BUG-20261217-004：非 web 通道原样透传，web 保留
                // conv_router 活页绑定解析（详注见 git 历史旧 Continue 臂）。
                let (inject_channel, inject_chat_id) = match origin {
                    Some(o) if !o.channel.is_empty() && o.channel != "web" => {
                        (o.channel.clone(), o.chat_id.clone())
                    }
                    _ => (
                        "web".to_string(),
                        inject_chat_id(&self.conv_router, &entry.session_key),
                    ),
                };
                if let Err(e) = nemesis_goals::update_registry(&self.workspace, |entries| {
                    match entries.iter_mut().find(|e| e.id == entry.id) {
                        Some(e) if e.status == nemesis_goals::GoalStatus::Active => {
                            let fresh_round = e.rounds_used + 1;
                            let content = nemesis_goals::build_round_message(
                                &entry.id,
                                fresh_round,
                                e.max_rounds,
                                reason.as_deref(), // reject 反馈轮：reason 原文注入（§2.5a）
                                // 目标文件绝对路径（⑤ 路径错位根修）：
                                // 项目会话执行根=项目目录，相对路径被 agent
                                // 按执行根 join 出不存在的位置；配套围栏
                                // read_extra_roots 放行主 ws goals/ 读面
                                // （spec.rs 装配点）。
                                &nemesis_goals::goal_md_path(&self.workspace, &entry.id),
                            );
                            // 指令注入（Instruction(GoalRound)，msg_class
                            // 单轨 2026-11-21）：开真轮语义（busy 静默排队
                            // 零回执；构造器烤死 class + instruction_kind
                            // 章）。通道/chat_id 见上方 BUG-20261217-004。
                            if self.bus.publish_inbound(
                                nemesis_types::channel::InboundMessage::instruction(
                                    nemesis_types::channel::InstructionKind::GoalRound,
                                    &inject_channel,
                                    &inject_chat_id,
                                    &entry.session_key,
                                    content,
                                ),
                            ) {
                                e.rounds_used = fresh_round;
                                // 提案评审路径不触碰 idle_rounds（§2.4）：
                                // 申报被评 = 产出信号，空转计数不增不减。
                                e.updated_at_ms = now_ms();
                                bumped = true;
                            } else {
                                inject_rejected = true;
                            }
                        }
                        Some(e) => tracing::warn!(
                            "[Goals] goal {} state moved to {} during eval window, round bump skipped (transition table)",
                            entry.id,
                            e.status.as_str()
                        ),
                        None => {}
                    }
                    Ok(())
                }) {
                    tracing::warn!("[Goals] goal {} round bump failed: {e}", entry.id);
                    // 台账已记 reject（结论落定）；写盘失败不影响落定判定。
                    return true;
                }
                if inject_rejected {
                    let message = "目标轮注入被总线拒绝（无活跃入站订阅者——agent 停机/重启窗口），评估闸停车；恢复 agent 后 enable 解锁".to_string();
                    self.block_goal(&entry.id, "inject-failure", &message);
                    return true;
                }
                if !bumped {
                    // 状态机让位人操作（评估窗口内状态已变）——结论落定。
                    return true;
                }
                tracing::info!(
                    "[Goals] goal {} REJECT → round {} injected (reason: {})",
                    entry.id,
                    entry.rounds_used + 1,
                    reason.as_deref().unwrap_or("-")
                );
                true
            }
        }
    }

    /// 默认续轮路径（§2.2/§2.4/§2.5a）：零 LLM。budget-first（不变）→
    /// 空转硬闸（双条件机器判定 + 真人在场归零）→ 短教学块注入 +
    /// rounds_used bump。
    ///
    /// cursor 语义（BUG-20261217-003 延伸）：注入落定 / inject-failure
    /// 停车落盘才推；budget block / idle-pause / estop 丢弃 / 会话缺席
    /// 不推——本路径零 LLM 成本，不推 cursor = 同 turn 残帧重走机器判定
    /// 无害且保留 liveness（该 turn 仍可被真人消息/申报激活成有效评估）。
    #[allow(clippy::too_many_arguments)]
    async fn default_continuation(
        &self,
        entry: &nemesis_goals::GoalEntry,
        tool_records: &[nemesis_goals::ToolResultRecord],
        rows: &[serde_json::Value],
        total: usize,
        prev_total: Option<usize>,
        origin: Option<EvalOrigin>,
    ) {
        // 预算墙先于一切（默认续轮路径 budget-first 不变；提案评审路径才
        // 豁免——见 evaluate_proposal doc）。耗尽 → blocked，不注入。证据
        // 整段清除（结论路径，P2）。
        if let Some((code, message)) = nemesis_goals::budget_block_reason(entry) {
            self.block_goal(&entry.id, &code, &message);
            self.clear_material(&entry.session_key);
            return;
        }
        // 空转判定（§2.4，机器可数）：条件 A = 零工具调用；条件 B = 有工具
        // 调用但 (tool,args) 有序序列签名与上一轮相同（成功与否不计——同样
        // 的调用失败重试同样是空转信号）。真人消息在场 = 归零（人 steering
        // 的轮不构成空转）；两者皆否 = 产出轮归零。签名缺失（首轮/重启）
        // 按产出轮处理（fail-open：计数误零方向 = 多给一轮产出机会）。
        let human_present = has_real_human_message(rows, total, prev_total);
        let sig = calls_signature(tool_records);
        let prev_sig = self
            .idle_signatures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&entry.session_key)
            .copied()
            .flatten();
        let next_idle = if human_present {
            0
        } else {
            let idle = match (sig, prev_sig) {
                // 条件 A：零工具调用（P2 证据面 = hook 捕获注册表，空 =
                // 本轮真无调用或捕获端缺席）
                (None, _) => true,
                // 条件 B：与上一轮签名相同
                (Some(cur), Some(prev)) => cur == prev,
                // 上轮签名缺失（首轮/重启）= 产出轮
                (Some(_), None) => false,
            };
            if idle {
                entry.idle_rounds.saturating_add(1)
            } else {
                0
            }
        };
        // 签名推进收口到结论路径（BUG-20270102-013）：丢弃臂（estop /
        // 占用闸 / bump 失败 / 状态机让位）不插签名——否则同 turn 重评把
        // 「本轮自己的签名」当 prev 自比较恒等 → 产出轮被误计空转 +1
        // （方向 = 误停，违背空转计数 fail-open 原则；budget-block 路径
        // 在本函数顶部先返，天然不插，是原正确形态）。
        // 空转停车（IDLE_ROUNDS_LIMIT）：Paused + pause_reason="idle"
        // （复用既有 (Active, Paused) 边，状态机零改动）；evals 记
        // "idle-pause"；不注入不推 cursor。resume = 用户要求再跑一轮
        // （handlers enable 臂清 idle_rounds），pause_reason 人 disable
        // 不写、引擎写 "idle"（投影面区分两种停车）。
        if next_idle >= IDLE_ROUNDS_LIMIT {
            // estop 两臂对称（默认续轮臂 = 状态写前检查）；estop 丢弃不记
            // 台账（无评估发生，留行 = 假审计）——下方 paused 成功后照记
            // "idle-pause"（停车判定是评估闸的结论活动，台账留痕）。
            if self.estop.is_engaged() {
                tracing::info!(
                    "[Goals] estop engaged during eval window, drop idle-pause without state write"
                );
                return;
            }
            // 停车落定 = 结论（P2）：证据整段清除。
            self.clear_material(&entry.session_key);
            let mut paused = false;
            if let Err(e) = nemesis_goals::update_registry(&self.workspace, |entries| {
                match entries.iter_mut().find(|e| e.id == entry.id) {
                    Some(e) if e.status == nemesis_goals::GoalStatus::Active => {
                        e.status = nemesis_goals::GoalStatus::Paused;
                        e.pause_reason = Some("idle".to_string());
                        e.idle_rounds = next_idle;
                        e.updated_at_ms = now_ms();
                        paused = true;
                    }
                    Some(e) => tracing::warn!(
                        "[Goals] goal {} state moved to {} during eval window, idle pause skipped (transition table)",
                        entry.id,
                        e.status.as_str()
                    ),
                    None => {}
                }
                Ok(())
            }) {
                tracing::warn!("[Goals] goal {} idle pause failed: {e}", entry.id);
                return;
            }
            if paused {
                self.advance_idle_signature(&entry.session_key, sig);
                self.record_eval(
                    entry,
                    "idle-pause",
                    None,
                    "none",
                    std::time::Instant::now(),
                    "",
                );
                tracing::warn!(
                    "[Goals] goal {} idle {} consecutive rounds (limit {}), paused for human — enable to resume",
                    entry.id,
                    next_idle,
                    IDLE_ROUNDS_LIMIT
                );
            }
            return;
        }
        // 未达限（或产出轮/真人轮）：rounds_used+1 + 短教学块注入。
        // estop 臂：丢弃不 bump 不注入（预算落账前检查；本路径无评估可记
        // 台账）；证据保留（读窥不清，同 turn 下帧重评）。
        if self.estop.is_engaged() {
            tracing::info!(
                "[Goals] estop engaged during eval window, drop default continuation without budget"
            );
            return;
        }
        // 占用闸（BUG-20261212-046，预算落账**之前**）：会话不在盘上 =
        // 注入无处可去，先 bump 后 skip 等于轮数预算虚耗。不推 cursor
        // （无结论；会话恢复后同帧重试）。证据保留（无结论路径）。
        if !nemesis_agent::chat_log::session_occupied(&entry.session_key) {
            tracing::warn!(
                "[Goals] goal {} target session {} missing, skip round (budget not burned)",
                entry.id,
                entry.session_key
            );
            return;
        }
        let mut bumped = false;
        let mut inject_rejected = false;
        // 注入通道/临界区（BUG-20261214-021 / BUG-20261217-004）：
        // 与 reject 反馈轮同构，详注见 apply_proposal_verdict。
        let (inject_channel, inject_chat_id) = match origin {
            Some(o) if !o.channel.is_empty() && o.channel != "web" => {
                (o.channel.clone(), o.chat_id.clone())
            }
            _ => (
                "web".to_string(),
                inject_chat_id(&self.conv_router, &entry.session_key),
            ),
        };
        if let Err(e) = nemesis_goals::update_registry(&self.workspace, |entries| {
            match entries.iter_mut().find(|e| e.id == entry.id) {
                Some(e) if e.status == nemesis_goals::GoalStatus::Active => {
                    let fresh_round = e.rounds_used + 1;
                    let content = nemesis_goals::build_round_message(
                        &entry.id,
                        fresh_round,
                        e.max_rounds,
                        None, // 默认续轮：无评估发生，无缺口/reject 理由可报
                        &nemesis_goals::goal_md_path(&self.workspace, &entry.id),
                    );
                    if self.bus.publish_inbound(
                        nemesis_types::channel::InboundMessage::instruction(
                            nemesis_types::channel::InstructionKind::GoalRound,
                            &inject_channel,
                            &inject_chat_id,
                            &entry.session_key,
                            content,
                        ),
                    ) {
                        e.rounds_used = fresh_round;
                        e.idle_rounds = next_idle;
                        e.pause_reason = None;
                        e.updated_at_ms = now_ms();
                        bumped = true;
                    } else {
                        inject_rejected = true;
                    }
                }
                Some(e) => tracing::warn!(
                    "[Goals] goal {} state moved to {} during eval window, round bump skipped (transition table)",
                    entry.id,
                    e.status.as_str()
                ),
                None => {}
            }
            Ok(())
        }) {
            tracing::warn!("[Goals] goal {} round bump failed: {e}", entry.id);
            return;
        }
        if inject_rejected {
            let message = "目标轮注入被总线拒绝（无活跃入站订阅者——agent 停机/重启窗口），评估闸停车；恢复 agent 后 enable 解锁".to_string();
            self.block_goal(&entry.id, "inject-failure", &message);
            // 停车落盘 = 结论（P2）：证据整段清除，推 cursor
            //（BUG-20261217-003 语义延伸）。签名随结论推进（BUG-20270102-013）。
            self.advance_idle_signature(&entry.session_key, sig);
            self.clear_material(&entry.session_key);
            self.advance_cursor(&entry.session_key, total).await;
            return;
        }
        if !bumped {
            // 状态机让位臂（评估窗口内人已 disable 等）：无结论保留证据。
            return;
        }
        // 注入落定 = 结论（P2）：证据整段清除——下一 turn 从零累积。
        self.advance_idle_signature(&entry.session_key, sig);
        self.clear_material(&entry.session_key);
        self.advance_cursor(&entry.session_key, total).await;
        tracing::info!(
            "[Goals] goal {} default continuation → round {} injected (idle: {}/{}{})",
            entry.id,
            entry.rounds_used + 1,
            next_idle,
            IDLE_ROUNDS_LIMIT,
            if human_present { ", human present" } else { "" }
        );
    }

    /// blocked 停车（预算耗尽 / 评估失败合并失败面，D-Q11）。
    fn block_goal(&self, id: &str, code: &str, message: &str) {
        // 状态机闸（BUG-20261118-154）：仅 Active 可入 blocked——budget
        // 判定基于评估开始时的条目快照，eval-failure 路径距快照已隔多次
        // LLM 重试，窗口内人 pause/done 的 goal 不被引擎覆盖成 blocked。
        let mut blocked = false;
        if let Err(e) = nemesis_goals::update_registry(&self.workspace, |entries| {
            match entries.iter_mut().find(|e| e.id == id) {
                Some(e) if e.status == nemesis_goals::GoalStatus::Active => {
                    e.status = nemesis_goals::GoalStatus::Blocked;
                    e.blocked_code = Some(code.to_string());
                    e.blocked_message = Some(message.to_string());
                    e.updated_at_ms = now_ms();
                    blocked = true;
                }
                Some(e) => tracing::warn!(
                    "[Goals] goal {id} state is {} during eval window, block write skipped (transition table)",
                    e.status.as_str()
                ),
                None => {}
            }
            Ok(())
        }) {
            tracing::warn!("[Goals] goal {id} block transition failed: {e}");
            return;
        }
        if blocked {
            tracing::warn!("[Goals] goal {id} blocked ({code}): {message}");
        }
    }

    /// 评估台账留痕（逐轮判定 + 模型 + 缺口 + 原始输出摘录）。
    fn record_eval(
        &self,
        entry: &nemesis_goals::GoalEntry,
        verdict: &str,
        gap: Option<&str>,
        model_label: &str,
        started: std::time::Instant,
        raw: &str,
    ) {
        let rec = nemesis_goals::EvalRecord {
            at_ms: now_ms(),
            round: entry.rounds_used,
            verdict: verdict.to_string(),
            gap: gap.map(|s| s.to_string()),
            model: model_label.to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
            raw_excerpt: raw.chars().take(512).collect(),
        };
        if let Err(e) = nemesis_goals::append_eval(&self.workspace, &entry.id, &rec) {
            tracing::warn!("[Goals] goal {} eval record failed: {e}", entry.id);
        }
    }
}

#[cfg(feature = "goals")]
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 本轮 (tool,args) 有序序列签名（空转闸条件 B 判定素材，§2.4；纯函数可
/// 单测）。None = 零工具调用（条件 A）。成功与否不计——同样的调用失败重试
/// 同样是空转信号。P2 证据面切换后 args 是全量中截形态（非 preview 截断）
/// ——preview 只保头部曾让「同一调用换尾巴参数」判同签名（假空转面），
/// 全量 args 根除。
#[cfg(feature = "goals")]
fn calls_signature(tool_records: &[nemesis_goals::ToolResultRecord]) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    if tool_records.is_empty() {
        return None;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for rec in tool_records {
        rec.tool.hash(&mut h);
        0u8.hash(&mut h); // 分隔符防相邻字段拼接碰撞（ab+c vs a+bc）
        rec.args.hash(&mut h);
    }
    Some(h.finish())
}

/// 本轮新增行中是否存在真人 user 消息（空转闸归零条件之一，§2.4；纯函数
/// 可单测）。「新增」= cursor total 之上的行（窗口内取尾段；cursor 缺席 =
/// 首轮评估，整窗都算新增——idle_rounds 本就是 0，方向安全）。真人判定 =
/// role=user 且 content 不以 `<goal_round ` 前缀开头（GoalRound 注入经
/// process_admitted 落 user 行；steer 行带 `[steer] ` 前缀也是真人——前缀
/// 判据足够）。content 非 user/非字符串 = 视作非真人（false 只代表「未
/// 检出」，材料面异常按无真人处理——空转计数方向错误最多多停一次，人
/// enable 即回，不堵产出轮）。
#[cfg(feature = "goals")]
fn has_real_human_message(
    rows: &[serde_json::Value],
    total: usize,
    prev_total: Option<usize>,
) -> bool {
    let new_count = match prev_total {
        None => rows.len(),
        Some(prev) => total.saturating_sub(prev),
    };
    let start = rows.len().saturating_sub(new_count);
    rows[start..].iter().any(|row| {
        row.get("role").and_then(|v| v.as_str()) == Some("user")
            && row
                .get("content")
                .and_then(|c| c.as_str())
                .map(|c| !c.starts_with("<goal_round "))
                .unwrap_or(false)
    })
}

#[cfg(all(test, feature = "goals"))]
mod goals_engine_tests;
