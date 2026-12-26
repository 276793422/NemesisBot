//! 计划闸确定性伴生件（混源计划 B2.2 下沉：⑩ PLAN_CACHE / RUNNING_PLANS
//! 运行态族 + ⑦ 重规划起草去重闸——原 web core_state.rs / bot
//! board_replan.rs 槽区；纯移动零语义，cfg(cluster) 解除）。
//!
//! **cfg 解除语义（零行为变更论证）**：两族缓存在 board-only（无 cluster）
//! 编译形态下恒为空——写入面（plan 两段式拆解链 / 重规划起草）是 cluster
//! 编译才装配的效果层（B2.3 下沉），空缓存上读投影零输出，与旧 cfg 裁剪
//! 形态逐位等价；cluster 编译形态行为不变。
//!
//! 首次下沉 = 存储静态槽 + guard（本文件现状）；效果层（watched 壳 /
//! 超时监视 / superseded 双闸 / 重放）B2.3 随 plan.rs 三分汇入本模块。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use nemesis_board::{PlannedSubIssue, ScopeExpansion};

// ---------------------------------------------------------------------------
// ⑩ plan 两段式拆解运行态（Swarm）
// ---------------------------------------------------------------------------

/// plan 预览缓存条目（一段产出 → 二段确认的中间态）。
#[derive(Debug)]
pub struct PlanPreview {
    pub issue_id: i64,
    pub subs: Vec<PlannedSubIssue>,
    /// 末轮宽和降级明细：`(子单序号, 原始非法值)`——人工确认发车时
    /// 随 confirm_plan 落系统评论（auto_confirm 直发路径同源）。
    pub downgrades: Vec<(usize, String)>,
    /// planner 输出的越权扩展申报（标准有效性闸批 2：超出用户原话的
    /// 重型功能扩展）——预览投影/`board.plan_ready` 事件透传给确认面，
    /// 批 3 确认闸情况 2 判定数据源。空 = 无申报。
    pub scope_expansions: Vec<ScopeExpansion>,
    pub created_at: std::time::Instant,
}

/// plan 预览缓存（plan_id → 预览）。模块级 static 而非 AppState 字段：
/// AppState 在全库有大量字面构造测试点，加字段是断点级改动；缓存是本
/// handler 私有的进程内运行态，单例语义。插入时惰性清过期条目（无后台
/// 清扫任务）。
pub static PLAN_CACHE: std::sync::LazyLock<parking_lot::Mutex<HashMap<String, PlanPreview>>> =
    std::sync::LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));

/// 预览有效期：确认发车须在 10 分钟内，过期重拆（防陈旧 plan 覆盖用户
/// 在预览期间对父单的手工编辑）。
pub const PLAN_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// 拆解运行期观测面（「停着」第二次事故）：PLAN_CACHE 只在拆解
/// 完成后写入，planner 运行期（GLM 实测 4~7 分钟）查询返回空、SSE 无事件、
/// 父单无评论——编排者无法区分「拆解中」与「链路死亡」，同一表象连续两次
/// 误判。RUNNING_PLANS 记录 in-flight 拆解，`plan.list/get` 与 ready 条目
/// 并列输出（status 区分）；`board.plan_started` SSE + 父单「已开始拆解」
/// 评论补齐实时与持久两个通道。
pub struct RunningPlan {
    pub issue_id: i64,
    pub started_at: std::time::Instant,
    /// 第几次尝试（1 起）。超时重拆链每次 +1；列表投影/横幅
    /// 「第 N 次尝试」文案数据源。
    pub attempt: u32,
    /// 链阶段（观察窗口）：`planning`=planner LLM 运行中；
    /// `dispatching`=auto_confirm 发车派发中（子单已物化，首个可能已在
    /// worker 上执行——派发窗口实测可达分钟级）。plan.list / plan.get /
    /// issue.list 三处投影据此让前端区分「拆解中」与「发车中」，不再把
    /// 派发窗口误报成还在拆解。
    pub phase: &'static str,
}

pub static RUNNING_PLANS: std::sync::LazyLock<parking_lot::Mutex<HashMap<String, RunningPlan>>> =
    std::sync::LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));

/// 在途拆解快照（U-B trip 边沿逐一写中断档案用；也供探针 resume 前的
/// 在途双保险查询）：`[(plan_id, issue_id, attempt)]`。
pub fn running_plans_snapshot() -> Vec<(String, i64, u32)> {
    RUNNING_PLANS
        .lock()
        .iter()
        .map(|(plan_id, r)| (plan_id.clone(), r.issue_id, r.attempt))
        .collect()
}

/// RUNNING_PLANS 摘除 guard：Drop 语义保证正常返回 / 错误返回 / panic 展开
/// 三种退出路径都摘条目（watched 壳管留痕，guard 管注册表清洁，各管各的）。
pub struct RunningPlanGuard {
    pub plan_id: String,
}

impl Drop for RunningPlanGuard {
    fn drop(&mut self) {
        RUNNING_PLANS.lock().remove(&self.plan_id);
    }
}

/// PLAN_CACHE 存活预览按 issue_id 索引（issue.list plan_ready 投影 /
/// issue.decision 共用；决策可见性批）。TTL 惰性过滤与 web 侧 `plan_list`
/// 同判据同锁（同一把锁里 retain，投影口径不漂）。
/// 返回 issue_id → (plan_id, 子单数, 创建距今秒数)。
pub fn plan_ready_by_issue() -> HashMap<i64, (String, usize, u64)> {
    let now = std::time::Instant::now();
    let mut cache = PLAN_CACHE.lock();
    cache.retain(|_, p| now.duration_since(p.created_at) <= PLAN_TTL);
    cache
        .iter()
        .map(|(plan_id, p)| {
            (
                p.issue_id,
                (
                    plan_id.clone(),
                    p.subs.len(),
                    now.duration_since(p.created_at).as_secs(),
                ),
            )
        })
        .collect()
}

// ---------------------------------------------------------------------------
// ⑦ 重规划起草 in-flight 去重（原 nemesisbot/src/board_replan.rs）
// ---------------------------------------------------------------------------

/// 起草中根单集合（进程内）。去重闸检查与建议落盘之间隔着分钟级 LLM
/// 起草，评审 FAIL / sweep ticker / 收口评审等多触发源可在窗口内对同一
/// 根单双过闸，各跑一次完整 LLM 后落两份重复建议（版本号同为 v1）。
/// claim 在 root 解析后立刻占位（spawn 层只有 trigger_issue_id 拿不到
/// root.id，必须放 draft 主体内），guard RAII 释放（`?` 早退路径覆盖）。
/// parking_lot Mutex（锁中毒不适用——原 bot 侧形态，调用点零 poison 处理）。
static REPLAN_INFLIGHT: std::sync::LazyLock<parking_lot::Mutex<HashSet<i64>>> =
    std::sync::LazyLock::new(|| parking_lot::Mutex::new(HashSet::new()));

/// 占位 guard：Drop 摘除在飞标记（正常返回 / 错误返回 / panic 展开全覆盖）。
pub struct ReplanInflightGuard(i64);

impl Drop for ReplanInflightGuard {
    fn drop(&mut self) {
        REPLAN_INFLIGHT.lock().remove(&self.0);
    }
}

/// 尝试占位：插入成功返回 guard，已有在飞起草返回 None。
pub fn claim_replan_inflight(root_id: i64) -> Option<ReplanInflightGuard> {
    let mut g = REPLAN_INFLIGHT.lock();
    if g.insert(root_id) {
        Some(ReplanInflightGuard(root_id))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// plan 链确定性伴生件（B2.3 ④-a 下沉：配置现读两件 + 预览一次性消费内核；
// 原 web plan.rs 同名件，纯移动零语义，cfg(cluster) 解除——三件均为
// 纯 config 读取 / 内存缓存操作，零集群类型依赖，board-only 编译形态
// 下消费面（plan 两段式效果层）本就缺席，等价于旧裁剪形态）。
// ---------------------------------------------------------------------------

/// `board.plan` 段现读（home 缺失/读取失败 = 缺省值；不 fail-closed——
/// 超时/重试上限走缺省是安全方向，与 auto_confirm 的 fail-closed 语义
/// 不同：发车是副作用，超时监视只是兜底）。**每调用现读 config.json**
/// ——改配置对下一链即时生效（热读语义，禁改一次性读取/加缓存）。
pub fn plan_chain_cfg(home: Option<&std::path::Path>) -> nemesis_config::BoardPlanConfig {
    home.and_then(|h| {
        nemesis_config::load_config(&std::path::Path::new(h).join("config.json")).ok()
    })
    .map(|c| c.board.unwrap_or_default().plan)
    .unwrap_or_default()
}

/// 等待预算现读（`board.discussion.review_wait_secs`；home 缺失/读取
/// 失败 = 缺省 1800——与 [`plan_chain_cfg`] 同款缺省方向：等待节奏是
/// 提示词纪律，读不到配置走保守默认，不 fail-closed）。每调用现读。
pub fn board_discussion_wait_secs(home: Option<&std::path::Path>) -> u32 {
    home.and_then(|h| {
        nemesis_config::load_config(&std::path::Path::new(h).join("config.json")).ok()
    })
    .and_then(|c| c.board)
    .map(|b| b.discussion.review_wait_secs)
    .unwrap_or(1800)
}

/// 二段确认的预览一次性消费内核（原 `issue_plan` confirm 臂内联段，④-a
/// 提取）：取出且仅取出「issue 匹配 + 未过 [`PLAN_TTL`]」的预览。三态
/// 语义逐位保真：
/// - 匹配且未过期 → 取出返回（`remove` = 一次性消费，每个 plan 只能确认
///   一次）；
/// - 存在但 guard 不匹配（issue 不符**或已过期**——旧形态两因共用一个
///   分支与文案）→ **放回**（可能是用户在别的 issue 表单里贴错了 plan_id，
///   不应误伤那个在途预览；过期条目放回后由各读投影的 TTL 惰性过滤清走）
///   + Err「plan 与该 issue 不匹配，请重新拆解」；
/// - 不存在（含已被消费）→ Err「plan_id 不存在或已被消费（每个 plan 只能
///   确认一次）」。
pub fn consume_plan_preview(plan_id: &str, issue_id: i64) -> Result<PlanPreview, String> {
    let mut cache = PLAN_CACHE.lock();
    match cache.remove(plan_id) {
        Some(p) if p.issue_id == issue_id && p.created_at.elapsed() <= PLAN_TTL => Ok(p),
        Some(p) => {
            // 与该 issue 不匹配（或已过期）→ 放回（可能是用户在别的 issue
            // 表单里贴错了 plan_id，不应误伤那个在途预览）。
            cache.insert(plan_id.to_string(), p);
            Err("plan 与该 issue 不匹配，请重新拆解".to_string())
        }
        None => Err("plan_id 不存在或已被消费（每个 plan 只能确认一次）".to_string()),
    }
}

// ---------------------------------------------------------------------------
// plan 链后台监视壳（B2.3 ④-b 下沉：panic 留痕壳 + 超时重拆被顶替双闸；
// 原 web plan.rs 同名件，编排本体纯移动零语义——web 依赖经参数化接缝注入：
// publish 闭包 + 重拆回调。cfg(cluster) 解除论证同上节：监视壳是确定性
// 编排（评论/注册表/档案/回调），零集群类型依赖）。
// ---------------------------------------------------------------------------

/// SSE/WS 事件发布接缝（core 零 web 依赖的参数化形态）：装配侧从
/// `Option<Arc<EventHub>>` 构造闭包传入。**cron 路径 None = 诚实降级**
/// （无实时推送，评论/落库/发车链路完整）——语义逐位保留，禁止全局化
/// hub（事件面语义跟装配走，全局化会改变 cron 形态行为）。
pub type PublishFn = dyn Fn(&str, serde_json::Value) + Send + Sync;

/// 拆解链 panic 留痕监视壳（原 web `spawn_plan_chain_watched`，④-b 下沉）：
/// 任务 panic → ERROR 日志 + 系统评论 + `board.plan_failed`（有发布接缝时）；
/// 任务被取消（关机/estop，JoinError 非 panic）= 正常流静默返回。guard/注册
/// 表清洁由 [`RunningPlanGuard`] 管，本壳只管留痕，各管各的。
pub fn spawn_plan_chain_watched_core(
    store: Arc<nemesis_board::store::BoardStore>,
    publish: Option<std::sync::Arc<PublishFn>>,
    issue_id: i64,
    plan_id: String,
    fut: impl std::future::Future<Output = ()> + Send + 'static,
) {
    let handle = tokio::spawn(fut);
    tokio::spawn(async move {
        if let Err(je) = handle.await {
            if !je.is_panic() {
                return; // 任务被取消（关机/estop）= 正常流
            }
            let msg = nemesis_utils::string_utils::panic_message(je.into_panic());
            let short: String = msg.chars().take(300).collect();
            tracing::error!("[Board] plan chain PANIC issue={issue_id} plan={plan_id}: {short}");
            if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                issue_id,
                author: nemesis_board::Actor::system("board"),
                content: format!(
                    "❌ 拆解链后台任务异常终止（内部错误 panic）：{short}——该单未完成自动流转，请重试拆解或人工处置"
                ),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            }) {
                tracing::warn!("[Board] 系统评论落库失败：{ce}（流程照常，人工可见性受损）");
            }
            if let Some(publish) = publish.as_ref() {
                publish(
                    "board.plan_failed",
                    serde_json::json!({ "plan_id": plan_id, "issue_id": issue_id, "error": format!("后台任务异常终止（panic）：{short}") }),
                );
            }
        }
    });
}

/// 超时重拆监视（原 web `spawn_plan_timeout_watch`，④-b 下沉；D）：
/// `timeout_secs`（0=不限，不监视）后醒来检查 RUNNING_PLANS——条目仍在 =
/// 超时（正常完成 / panic / 错误路径的 guard 都已摘条目）。处置：摘除本
/// plan_id（旧链 LLM 返回后 superseded 自检静默放弃——tokio 任务不可取消，
/// 双闸防双发车）→ 评论 → 经 `respawn_chain` 回调重拆或停车。`cfg` 由调用
/// 方注入（生产读 config，测试传秒级短值——#1 裁决）。
///
/// `respawn_chain` = 重拆回调（装配侧闭包，捕获各自 env/spawn 能力；core
/// 不持有效果面）：新链走装配侧同一 spawn 入口，panic 壳/超时监视对新链
/// 自动续上（递归语义逐位保真）。新链配置现读在本监视内完成（`home` 入参
/// ——热生效：改阈值/上限对重拆链即时生效）。
pub fn spawn_plan_timeout_watch_core(
    store: Arc<nemesis_board::store::BoardStore>,
    issue: nemesis_board::Issue,
    home: Option<std::path::PathBuf>,
    publish: Option<std::sync::Arc<PublishFn>>,
    plan_id: String,
    attempt: u32,
    cfg: nemesis_config::BoardPlanConfig,
    respawn_chain: std::sync::Arc<
        dyn Fn(String, u32, nemesis_config::BoardPlanConfig) + Send + Sync,
    >,
) {
    if cfg.timeout_secs == 0 {
        return; // 0 = 不限：不挂监视
    }
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(cfg.timeout_secs)).await;
        {
            let mut reg = RUNNING_PLANS.lock();
            match reg.get(&plan_id) {
                Some(rp) if rp.issue_id == issue.id => {
                    reg.remove(&plan_id);
                }
                _ => return, // 已完成/已失败/已被其它链取代 = 未超时
            }
        }
        tracing::warn!(
            "[Board] plan chain timeout issue={} plan={plan_id} attempt={attempt} ({}s)",
            issue.id,
            cfg.timeout_secs
        );
        let minutes = cfg.timeout_secs / 60;
        let can_retry =
            cfg.timeout_reattempt && (cfg.max_attempts == 0 || attempt < cfg.max_attempts);
        if !can_retry {
            // 停车：不重拆（reattempt 关或 attempt 耗尽），等人工。
            let why = if !cfg.timeout_reattempt {
                "自动重拆未开启（board.plan.timeout_reattempt=false）".to_string()
            } else {
                format!(
                    "已连续超时 {} 次（board.plan.max_attempts={}），已停止自动重试",
                    attempt, cfg.max_attempts
                )
            };
            tracing::warn!("[Board] plan chain 停车 issue={}：{why}", issue.id);
            // U-A：拆解停车档案（手动重拆 = issue.plan 入口）。
            crate::funnel::write_side_handoff(
                &store,
                &issue,
                "plan_exhausted",
                "retry",
                format!("拆解超时 {why}：核查模型端点后手动重拆（issue.plan），或人工直接创建子单"),
                "issue.plan（number=NB-x）手动重拆；或人工拆解",
                serde_json::json!({
                    "attempt": attempt,
                    "max_attempts": cfg.max_attempts,
                    "timeout_secs": cfg.timeout_secs,
                }),
                vec![serde_json::json!({
                    "action": "plan_chain",
                    "result": format!("第 {attempt} 次拆解超时（{} 分钟）", minutes),
                })],
            );
            if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                issue_id: issue.id,
                author: nemesis_board::Actor::system("board"),
                content: format!(
                    "❌ 拆解超时（{} 分钟），{why}，请人工处理（可手动重拆）",
                    minutes
                ),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            }) {
                tracing::warn!(
                    "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                    issue.id
                );
            }
            if let Some(publish) = publish.as_ref() {
                publish(
                    "board.plan_failed",
                    serde_json::json!({
                        "plan_id": plan_id,
                        "issue_id": issue.id,
                        "error": format!("拆解超时（{} 分钟），{why}", minutes),
                    }),
                );
            }
            return;
        }
        let next = attempt + 1;
        if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::system("board"),
            content: format!(
                "⏰ 拆解超时（{} 分钟），自动重试（第 {} 次）",
                minutes, next
            ),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        }) {
            tracing::warn!(
                "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                issue.id
            );
        }
        // 新链配置现读（热生效：改阈值/上限对重拆链即时生效）。
        let new_cfg = plan_chain_cfg(home.as_deref());
        let new_plan_id = format!("plan-{}", uuid::Uuid::new_v4());
        tracing::info!(
            "[Board] plan chain 重新拆解 issue={} new_plan={new_plan_id} attempt={next}",
            issue.id
        );
        respawn_chain(new_plan_id, next, new_cfg);
    });
}

// ---------------------------------------------------------------------------
// plan 链重启恢复 / 中断续拆内核（B2.3 ④-c 下沉：recover_interrupted_plans
// + respawn_plan_chain；原 web plan.rs 同名件，扫描/评论/双保险/发车回调
// 纯移动零语义——web 依赖经三接缝注入：role 闸布尔化（调用方从 cluster
// role 现场求值）+ estop 探针化（`gates::EstopProbe`，gates 先例同形）+
// spawn 闭包化（新链效果面回调）。cfg(cluster) 解除论证同上节：恢复/
// 续拆是确定性编排，零集群类型依赖）。
// ---------------------------------------------------------------------------

/// gateway 重启拆解恢复内核（原 web `recover_interrupted_plans`，④-c 下沉；
/// 无人值守闭环）：RUNNING_PLANS 是内存态、重启杀拆解任务——旧行为 = 父单
/// 停留「已开始自动拆解」评论态等手动重拆（无人值守语义下 = 流程中断）。
/// 启动恢复扫描：状态仍 backlog/todo + 最新系统评论为拆解中形态 + 无子单 +
/// 不在 RUNNING_PLANS 的单子 = 中断残留 → 经 `spawn_chain` 回调重新发起
/// 拆解（同一超时重拆链，attempt 重计）。手动 cancel 的单子状态非
/// backlog/todo 天然排除；恢复拆解同受 `board.plan.max_attempts` 闸。
///
/// 守卫链（顺序逐位保真）：`board.plan.restart_recover`（默认开，关=关回
/// 旧行为）→ estop 挂起跳过（急停意志优先，恢复不抢跑；estop release 不
/// 自动补拆——用户释放后可手动重拆或重启）→ `role_allows=false` 跳过
/// （worker 镜像不跑拆解链；调用方从 cluster role 现场求值，None 集群 =
/// true）。返回恢复发起数。
pub fn recover_interrupted_plans_core(
    store: &Arc<nemesis_board::store::BoardStore>,
    role_allows: bool,
    estop: Option<&dyn crate::gates::EstopProbe>,
    home: Option<&std::path::Path>,
    spawn_chain: &dyn Fn(nemesis_board::Issue, String, u32, nemesis_config::BoardPlanConfig),
) -> usize {
    let cfg = plan_chain_cfg(home);
    if !cfg.restart_recover {
        tracing::info!("[Board] 拆解恢复扫描跳过：board.plan.restart_recover=false");
        return 0;
    }
    if let Some(estop) = estop
        && estop.is_engaged()
    {
        tracing::warn!("[Board] 拆解恢复扫描跳过：estop 挂起（释放后请手动重拆或重启再试）");
        return 0;
    }
    if !role_allows {
        return 0; // worker 镜像不跑拆解链（与评审钩子同款角色闸）
    }
    let mut recovered = 0usize;
    for status in [
        nemesis_board::IssueStatus::Backlog,
        nemesis_board::IssueStatus::Todo,
    ] {
        let issues = match store.list_issues(&nemesis_board::models::IssueFilter {
            status: Some(status),
            ..Default::default()
        }) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("[Board] 拆解恢复扫描 {status:?} 单据失败：{e}");
                continue;
            }
        };
        for issue in issues {
            // 拆解中形态 = 最新系统评论命中「链仍在跑」评论前缀族（完成/
            // 失败/超时/停车 ❌ 评论都在其后顶掉它——latest-wins 语义使
            // 恢复自愈；用户手动评论是普通类型不影响系统序列）。前缀族 =
            // 已开始（首发）+ 超时重拆/重启恢复/失败重试/端点恢复续拆
            // （自动重试/恢复链中途形态，退避与重试链重启后同样要接续）。
            const RECOVER_PREFIXES: [&str; 5] = [
                "🧩 已开始自动拆解",
                "⏰ 拆解超时",
                "🔄 检测到上次拆解因重启中断",
                "🔄 planner 拆解失败",
                "🔄 LLM 端点已恢复",
            ];
            let interrupted = store
                .list_comments(issue.id)
                .map(|cs| {
                    cs.iter()
                        .rev()
                        .find(|c| c.ctype == nemesis_board::CommentType::System)
                        .is_some_and(|c| RECOVER_PREFIXES.iter().any(|p| c.content.starts_with(p)))
                })
                .unwrap_or(false);
            if !interrupted {
                continue;
            }
            // 双保险：已有子单（拆解实际发过车）/ 已有在途链（扫描期间用户
            // 手动触发）→ 让位。
            if store
                .list_children(issue.id)
                .map(|c| !c.is_empty())
                .unwrap_or(true)
            {
                continue;
            }
            if RUNNING_PLANS
                .lock()
                .values()
                .any(|r| r.issue_id == issue.id)
            {
                continue;
            }
            tracing::info!(
                "[Board] 拆解恢复：issue {}（{}）重启中断残留 → 自动重新发起拆解",
                issue.number,
                issue.title
            );
            if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                issue_id: issue.id,
                author: nemesis_board::Actor::system("board"),
                content: "🔄 检测到上次拆解因重启中断，自动重新发起拆解".to_string(),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            }) {
                tracing::warn!(
                    "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                    issue.id
                );
            }
            let plan_id = format!("plan-{}", uuid::Uuid::new_v4());
            spawn_chain(issue, plan_id, 1, cfg.clone());
            recovered += 1;
        }
    }
    if recovered > 0 {
        tracing::info!("[Board] 拆解恢复扫描完成：恢复 {recovered} 个中断拆解");
    }
    recovered
}

/// U-B 中断续拆内核（原 web `respawn_plan_chain`，④-c 下沉）：探针解封后
/// 对 `pending=plan` 中断档案重建拆解链（与 [`recover_interrupted_plans_core`]
/// 同链——经 `spawn_chain` 回调发车，attempt 重计 1）。在途双保险：该单已有
/// 在途链 = 让位（扫描/探针/手动三方竞态防双发车）。返回是否实际发车。
pub fn respawn_plan_chain_core(
    store: &Arc<nemesis_board::store::BoardStore>,
    issue: nemesis_board::Issue,
    home: Option<&std::path::Path>,
    spawn_chain: &dyn Fn(nemesis_board::Issue, String, u32, nemesis_config::BoardPlanConfig),
) -> bool {
    if RUNNING_PLANS
        .lock()
        .values()
        .any(|r| r.issue_id == issue.id)
    {
        tracing::info!("[Board] 中断续拆让位：issue {} 已有在途拆解链", issue.id);
        return false;
    }
    if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
        issue_id: issue.id,
        author: nemesis_board::Actor::system("board"),
        content: "🔄 LLM 端点已恢复，中断的拆解自动续做".to_string(),
        parent_id: None,
        ctype: nemesis_board::CommentType::System,
    }) {
        tracing::warn!(
            "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
            issue.id
        );
    }
    let plan_id = format!("plan-{}", uuid::Uuid::new_v4());
    let cfg = plan_chain_cfg(home);
    spawn_chain(issue, plan_id, 1, cfg);
    true
}

// ---------------------------------------------------------------------------
// 二段确认落库 + 派发波（④-e confirm_plan 核心化，backend_of 化）
// ---------------------------------------------------------------------------

/// 二段确认：预览 → 落库（parent/required_*/origin=planner）→ 依赖边
/// （批内序号 → 真实 id）→ 依赖闸派发波（无依赖的立即派，其余留 backlog
/// 等补派触发器）→ 父单联动。单张派发失败不回滚整批（落库已成事实），
/// 系统评论留痕继续。
///
/// 混源形态（④-e）：派发波经 [`crate::dispatch::dispatch_subissue_auto_core`]
/// ——候选池/执行面解析留装配侧（`candidates` + `backend_of`，③-c-2 先例
/// 同形）；父单联动（子树闭包 + FINISH 闸 + PARENT_REVIEW_HOOK，cascade
/// 面）留装配侧，经 `sync_parent` 接缝注入（spawn_chain 先例同形；web
/// 包装闭包内忽略联动 Err——原调用点 `let _ =` 语义逐位保留）。
///
/// pub（全自动流转）：WSAPI `issue.plan` confirm 与 agent 工具 /
/// autopilot auto_plan / 项目 auto_start 共用。
pub fn confirm_plan_core(
    board_cfg: Option<&nemesis_config::BoardFlagConfig>,
    store: &Arc<nemesis_board::store::BoardStore>,
    candidates: &[nemesis_board::PeerCandidate],
    backend_of: &dyn Fn(&str) -> Option<Arc<dyn crate::backend::ExecutionBackend>>,
    experts: &[crate::expert_match::LocalExpertCandidate],
    parent: &nemesis_board::Issue,
    subs: Vec<PlannedSubIssue>,
    actor: &nemesis_board::Actor,
    downgrades: &[(usize, String)],
    sync_parent: &dyn Fn(&Arc<nemesis_board::store::BoardStore>, i64, &nemesis_board::Actor),
) -> Result<serde_json::Value, String> {
    // BUG-20261225-024：确认闸——落库前按现态回读父单，终态父单拒发
    //（预览从生成到确认隔着人工窗口；读失败诚实上抛，不按快照放行）。
    let live_parent = store
        .get_issue(parent.id)
        .map_err(|e| format!("父单回读失败（{}）：{e}", parent.number))?;
    if live_parent.status.is_terminal() {
        return Err(format!(
            "父单已终态（{}），拆解计划不再落库发车",
            live_parent.status
        ));
    }
    // 1) 落库（保持批内顺序；id_by_idx 供依赖映射）。required_profession
    //    随拆解落库；末轮宽和降级明细逐条落被降级子单的系统评论
    //    「required_profession=`…` 非法，已降级无职能」（审计可回查）。
    //    降级子单**强制置空职能**再落库（防御性双保险：清空语义在
    //    confirm_plan 定案，不依赖上游 parse_plan_lenient 是否已剥）。
    let mut id_by_idx: Vec<i64> = Vec::with_capacity(subs.len());
    for (idx, sub) in subs.iter().enumerate() {
        let ac = sub.acceptance_criteria.trim();
        let role = sub.required_role.trim();
        let downgraded = downgrades.iter().any(|(di, _)| *di == idx);
        let prof = if downgraded {
            ""
        } else {
            sub.required_profession.trim()
        };
        // required_backend 已在 parse_plan 归一（严格臂校验写回/宽和臂非法
        // 置空），此处只做空白防波；不参与职能降级（backend 闸与职能正交）。
        // 修复6 confirm 级防御归一："process" 与空串同义——全节点皆可进程
        // 执行，process 闸无信息量（提示词规则 10 同步「不要填 process」；
        // parse 两臂已归一，此处兜住绕过 parse 的直填路径：旧快照重放/
        // 手工 confirm/replan）。前提：未来出现不可跑进程的节点类型时回看。
        let mut backend = sub.required_backend.trim();
        if backend.eq_ignore_ascii_case("process") {
            backend = "";
        }
        // 里程碑单标记归一（触点体系 P3）：只有父单是体验型（experience
        // 档）才落库 planner 的 milestone 标记——父单非体验档时该标记
        // 无消费方，清零（防上游误标把普通单挂进原型闸）。档位判定走
        // `is_experience_quality` 单一真相源（与规格闸/原型闸同口径）。
        let milestone = parent.is_experience_quality() && sub.milestone;
        // BUG-20261211-012：落库中断臂补父单系统评论留痕（与 step3 派发失败
        // 臂同纪律——不回滚整批、不放回预览防重复建单），Err 照常上抛。
        let created = match store.create_issue(nemesis_board::NewIssue {
            title: sub.title.clone(),
            description: sub.description.clone(),
            acceptance_criteria: (!ac.is_empty()).then(|| ac.to_string()),
            parent_issue_id: Some(parent.id),
            required_role: (!role.is_empty()).then(|| role.to_string()),
            required_tags: sub.required_tags.clone(),
            required_profession: (!prof.is_empty()).then(|| prof.to_string()),
            required_backend: (!backend.is_empty()).then(|| backend.to_string()),
            required_capabilities: sub.required_capabilities.clone(),
            // 子单归属父单所在项目（首派联动读子单的 project_id 推进
            // 项目 active→in_progress；缺继承则联动早退、项目永远 active）。
            project_id: parent.project_id,
            milestone,
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: "planner".to_string(),
                origin_id: parent.number.clone(),
                origin_meta: Default::default(),
            }),
            creator: actor.clone(),
            ..nemesis_board::NewIssue::default()
        }) {
            Ok(created) => created,
            Err(e) => {
                tracing::warn!(
                    "[Board] 拆解落库中断：已建 {}/{} 张子单后失败：{e}",
                    id_by_idx.len(),
                    subs.len()
                );
                let _ = store.add_comment(nemesis_board::models::NewComment {
                    issue_id: parent.id,
                    author: nemesis_board::Actor::system("board"),
                    content: format!(
                        "⛔ 拆解落库中断：已建 {}/{} 张子单后失败（{e}）。整批确认未完成，预览已消费不可重试（重试会重复建单）；已建子单留在本单下，请人工检查后决定补建或重拆。",
                        id_by_idx.len(),
                        subs.len()
                    ),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::System,
                });
                return Err(format!(
                    "拆解落库中断（已建 {}/{} 张）：{e}",
                    id_by_idx.len(),
                    subs.len()
                ));
            }
        };
        if milestone {
            // 里程碑单标记留痕：评审链会先跑机器行为闸（试玩+红队）再
            // 挂原型卡，不走 Done 直通——单上可见，防「为什么它卡评审」。
            if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                issue_id: created.id,
                author: nemesis_board::Actor::system("board"),
                content: "🎯 里程碑单：完成后先过机器行为闸（试玩+红队取证）再挂原型卡等人工把玩，不直接进验收。".to_string(),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            }) {
                tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", created.id);
            }
        }
        if downgraded
            && let Some((_, original)) = downgrades.iter().find(|(di, _)| *di == idx)
            && let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                issue_id: created.id,
                author: nemesis_board::Actor::system("board"),
                content: format!(
                    "⚠ required_profession=`{original}` 非法，已降级无职能（planner 末轮宽和）"
                ),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            })
        {
            tracing::warn!(
                "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                created.id
            );
        }
        // A 线可实现性机械粗筛（冻结 × 能力反模式确定性网）：单条子单
        // description/AC 同时命中冻结类词 × 能力开放类词 = 落系统评论提示
        // + WARN。提示不是闸（不拦截派发、不回灌 LLM、不消耗重试轮），
        // 误报由 planner 自纠/人工忽略零成本吸收；词表与判定单点在
        // nemesis_board::planner::feasibility_cross_scan（不外溢配置）。
        let scan_text = format!("{}\n{}", sub.description, sub.acceptance_criteria);
        let (frozen, capability) = nemesis_board::planner::feasibility_cross_scan(&scan_text);
        if !frozen.is_empty() && !capability.is_empty() {
            tracing::warn!(
                "[Board] 可实现性粗筛交叉命中 issue={} frozen={frozen:?} capability={capability:?}",
                created.id
            );
            if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                issue_id: created.id,
                author: nemesis_board::Actor::system("board"),
                content: nemesis_board::planner::feasibility_hint_comment(&frozen, &capability),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            }) {
                tracing::warn!(
                    "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                    created.id
                );
            }
        }
        id_by_idx.push(created.id);
    }

    // 2) 依赖边（批内序号 → 真实 id；越界 parse_plan 已挡，防御再钳一次）。
    for (idx, sub) in subs.iter().enumerate() {
        let deps: Vec<i64> = sub
            .depends_on
            .iter()
            .filter(|&&d| d < id_by_idx.len() && d != idx)
            .map(|&d| id_by_idx[d])
            .collect();
        // BUG-20261211-012：依赖边挂载中断臂补父单系统评论留痕——缺依赖边
        // 的子单依赖闸恒过，会被补派/sweep 提前派出执行残缺批次；Err 照常上抛。
        if let Err(e) = store.set_issue_dependencies(id_by_idx[idx], &deps) {
            tracing::warn!(
                "[Board] 依赖边挂载中断 issue={}（第 {}/{} 张）：{e}",
                id_by_idx[idx],
                idx + 1,
                subs.len()
            );
            let _ = store.add_comment(nemesis_board::models::NewComment {
                issue_id: parent.id,
                author: nemesis_board::Actor::system("board"),
                content: format!(
                    "⛔ 依赖边挂载中断：{} 张子单已全部落库，但依赖边挂到第 {}/{} 张（issue={}）时失败（{e}）。前 {} 张已挂依赖边，其后子单缺依赖边会被依赖闸提前放行派出；请人工检查并补挂依赖边。",
                    subs.len(),
                    idx + 1,
                    subs.len(),
                    id_by_idx[idx],
                    idx
                ),
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            });
            return Err(format!(
                "依赖边挂载中断（第 {}/{} 张）：{e}",
                idx + 1,
                subs.len()
            ));
        }
    }

    // C 里程碑 1（看板项目档案 goal）：拆解落库 → docs/plan.md +
    // timeline。档案写入失败不阻塞发车（writer 内部 WARN+审计，goal C 纪律）；
    // 存量项目（无 directory）静默跳过。
    nemesis_board::archive_writer::write_plan_milestone(store, parent, &subs);

    // 3) 派发波：依赖闸放行的立即派，其余留 backlog 等补派触发器。
    let mut dispatched = 0usize;
    let mut deferred: Vec<i64> = Vec::new();
    for &cid in &id_by_idx {
        match crate::dispatch::dispatch_subissue_auto_core(
            board_cfg, store, candidates, backend_of, experts, cid, actor, true,
        ) {
            Ok(Some(_)) => dispatched += 1,
            Ok(None) => deferred.push(cid),
            Err(e) => {
                tracing::warn!("[Board] 子单 {cid} 自动派发失败：{e}");
                if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
                    issue_id: cid,
                    author: nemesis_board::Actor::system("board"),
                    content: format!("⛔ 自动派发失败：{e}"),
                    parent_id: None,
                    ctype: nemesis_board::CommentType::System,
                }) {
                    tracing::warn!(
                        "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                        cid
                    );
                }
            }
        }
    }

    // 4) 父单联动（首派 → in_progress 已在 dispatch_subissue_auto 内处理）。
    sync_parent(store, parent.id, actor);

    // 5) 件③：父单锚点下放防御性后置检查——提示词纪律（件②）LLM
    //    不保证遵守：父单 AC 含 `[CHECK] re:` 锚点但没有任何子单继承 →
    //    系统评论提醒人工补（不阻塞发车；评论就是持久记录，详情弹窗可）。
    if nemesis_board::has_content_regex_anchor(parent.acceptance_criteria.as_deref().unwrap_or(""))
        && !subs
            .iter()
            .any(|s| nemesis_board::has_content_regex_anchor(&s.acceptance_criteria))
    {
        if let Err(ce) = store.add_comment(nemesis_board::models::NewComment {
            issue_id: parent.id,
            author: nemesis_board::Actor::system("board"),
            content: "⚠ 锚点下放检查：父单验收标准含 [CHECK] re: 锚点，但拆解出的子单均未继承任何 re: 锚点——父单收口时这些锚点没有交付文本可核验，验收将失败。请给至少一个子单补上可独立核验的锚点行，或修正父单验收标准。".to_string(),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        }) {
            tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", parent.id);
        }
        tracing::warn!(
            "[Board] 父单 {} AC 含 re: 锚点但子单均未继承（已落评论提醒人工）",
            parent.id
        );
    }

    // BUG-20261211-012：拆解/落库/派发已全部落定——尾部视图组装是显示层
    // 事实，失败降级最小视图不反转调用结果（BUG-20261202-009 同原则）；
    // `?` 上抛会让调用方误判整批确认失败，而预览已消费不可重试。
    let minimal_parent_view = || {
        serde_json::json!({
            "id": parent.id,
            "number": parent.number.clone(),
            "status": parent.status.as_str(),
            "title": parent.title.clone(),
            "view_degraded": true,
        })
    };
    let issue_view = match store.get_issue(parent.id) {
        Ok(fresh) => crate::dispatch::issue_to_view(store, &fresh).unwrap_or_else(|e| {
            tracing::warn!(
                "[Board] 父单 #{} 拆解确认成功但视图组装失败（降级最小视图）：{e}",
                parent.number
            );
            minimal_parent_view()
        }),
        Err(e) => {
            tracing::warn!(
                "[Board] 父单 #{} 拆解确认成功但父单回读失败（降级最小视图）：{e}",
                parent.number
            );
            minimal_parent_view()
        }
    };

    Ok(serde_json::json!({
        "created": id_by_idx,
        "dispatched": dispatched,
        "deferred": deferred,
        "issue": issue_view,
    }))
}

#[cfg(test)]
mod tests;
