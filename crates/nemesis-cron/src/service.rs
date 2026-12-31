//! Cron service for scheduled job execution.

use chrono::Local;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};

/// Cron schedule definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronSchedule {
    pub kind: String,
    pub at_ms: Option<i64>,
    pub every_ms: Option<i64>,
    pub expr: Option<String>,
    pub tz: Option<String>,
}

/// Cron job payload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronPayload {
    pub kind: String,
    pub message: String,
    pub command: Option<String>,
    /// Envelope field kept for store round-trip compat; not part of the declared
    /// schema and not consulted by the fire path — delivery is unconditional
    /// (documented verdict in nemesis-agent loop_tools cron tool). Honest-text
    /// pass: CLI/reference help must not claim it suppresses.
    pub deliver: bool,
    pub channel: Option<String>,
    pub to: Option<String>,
    /// Target agent conversation key (e.g. `agent:main:session:<sid>`). When
    /// set, the fired InboundMessage targets that conversation so the exchange
    /// is persisted into it (and, if a live WS tab is bound, pushed in real
    /// time). Empty/None = fall through to routing-derived keying.
    #[serde(default)]
    pub session_key: Option<String>,
    /// per-fire tool-round budget for continuation turns. When set,
    /// the fired turn's tool-iteration cap uses this value instead of the
    /// global `max_tool_iterations` (a scheduled continuation must not burn
    /// the full 100-round budget). Exhaustion stops gracefully via the
    /// existing grace-round path — the job is NOT deleted; the next fire
    /// re-budgets. Set by the CronTool `continue_session` path (enum 5/10/20)
    /// and consumed by the gateway fire handler as `cron_max_rounds`
    /// metadata. `None` = no per-job budget (global default applies).
    #[serde(default)]
    pub max_rounds: Option<u32>,
}

/// Partial update for a cron job. Each field is optional: `None` = leave
/// unchanged. For the nullable string fields (`channel`/`to`/`session_key`),
/// `Some("")` means "clear". Used by the web `tasks.cron.update` handler.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CronJobPatch {
    pub name: Option<String>,
    pub schedule: Option<CronSchedule>,
    pub message: Option<String>,
    pub channel: Option<String>,
    pub to: Option<String>,
    pub session_key: Option<String>,
    pub enabled: Option<bool>,
    /// (UI entry gap): per-fire tool-round budget, patchable.
    /// Three states — `None` = leave unchanged, `Some(None)` = clear the
    /// budget (global default applies), `Some(Some(n))` = set the budget.
    /// Mirrors the `max_rounds` semantics of `CronPayload` / `add_job_ext`.
    pub max_rounds: Option<Option<u32>>,
}

/// One executed run of a cron job (for the task's run-history view).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronRunRecord {
    pub at_ms: i64,
    /// "ok" | "error" | "executed" (mirrors `last_status`).
    pub status: String,
    pub error: Option<String>,
}

/// Cron job state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronJobState {
    pub next_run_at_ms: Option<i64>,
    pub last_run_at_ms: Option<i64>,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
    /// Recent run history (newest last), capped to `MAX_HISTORY`. `#[serde(default)]`
    /// so jobs created before this field existed load with an empty history.
    #[serde(default)]
    pub history: Vec<CronRunRecord>,
}

/// Maximum number of past runs kept per job in `history`.
const MAX_HISTORY: usize = 50;

impl CronJobState {
    /// Append a run record (newest last), trimming to `MAX_HISTORY`.
    pub fn push_history(&mut self, at_ms: i64, status: String, error: Option<String>) {
        self.history.push(CronRunRecord {
            at_ms,
            status,
            error,
        });
        if self.history.len() > MAX_HISTORY {
            let drop_n = self.history.len() - MAX_HISTORY;
            self.history.drain(..drop_n);
        }
    }
}

/// Cron job definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CronJob {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub schedule: CronSchedule,
    pub payload: CronPayload,
    pub state: CronJobState,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub delete_after_run: bool,
}

/// Cron store persistence（统一定义在 [`crate::store`]——CLI 与 gateway
/// 共用同一 loader/saver，禁止任何一方自行拼存储 JSON）。
use crate::store::CronStoreData;

/// Job handler callback type. Mirrors Go's `JobHandler func(job *CronJob) (string, error)`.
#[allow(dead_code)]
type JobHandlerFn = Box<dyn Fn(&CronJob) -> Result<String, String> + Send + Sync>;

/// panic 隔离：on_job handler 是 gateway 侧大闭包（board
/// autopilot / 记忆 dreaming / 消息投递多分支），一次 panic 沿调用栈炸掉
/// 常驻 tick 任务（spawn 于 [`CronService::run`]）→ cron 服务静默永久停摆
/// （running 残留 true、handle 无人 await、panic 零日志面）。对齐 heartbeat
/// 的隔离纪律：catch_unwind 把 panic 映射为 Err(合成串)
/// ——落进调用点既有失败记账面（ledger settle failed + job.last_status
/// =error + history），循环继续。诚实边界：panic=abort profile（iotsmall）
/// 接不住（进程死即任务死，既有取舍）；handler 半程副作用由 Err 记账诚实
/// 标注，不回滚。
fn invoke_handler_catch_panic(
    handler: Option<&Box<dyn Fn(&CronJob) -> Result<String, String> + Send + Sync>>,
    job: &CronJob,
) -> Option<Result<String, String>> {
    handler.map(|h| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| h(job))).unwrap_or_else(|p| {
            let msg = if let Some(s) = p.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = p.downcast_ref::<String>() {
                s.clone()
            } else {
                "opaque panic".to_string()
            };
            error!(
                "[Cron] on_job handler panicked (job name={}, id={}): {msg} — 映射为 Err，循环继续",
                job.name, job.id
            );
            Err(format!("handler panicked: {msg}"))
        })
    })
}

/// 系统内部 cron 作业的保留名字前缀。这些前缀是 gateway
/// on_job 分派分支（`ctx.rs` 按 `job.name.starts_with` 路由）与 board 启动
/// 孤儿清理（按前缀 + id 判定）的**按名约定**——用户作业撞名会被劫持
/// （message 被忽略、劫进系统分支）或被误删。用户面创建入口
/// （[`CronService::add_job`] / [`CronService::add_job_ext`]）loud 拒绝；
/// 内部装配点走 [`CronService::add_job_internal`]。
pub const RESERVED_NAME_PREFIXES: &[&str] = &["board-ap:", "memory-dreaming:"];

/// 名字命中的保留前缀（None = 不命中）。
pub fn reserved_prefix_hit(name: &str) -> Option<&'static str> {
    RESERVED_NAME_PREFIXES
        .iter()
        .copied()
        .find(|p| name.starts_with(p))
}

/// 停机补跑（misfire catch-up）默认宽限窗毫秒：5 分钟。网关停机期间错过
/// 的周期触发（cron/every），重启后若「持久化 next_run 已过点但过点时长
/// ≤ 宽限窗」→ 保旧值补跑一次（多拍合并为一拍，对齐调度器 misfire 惯例）；
/// 超窗不补（停机期间的长程错过不自动补演）。
pub const DEFAULT_MISFIRE_GRACE_MS: u64 = 300_000;

/// misfire 补跑判定（纯函数，[`CronService::recompute_next_runs`] 消费的
/// 单一真相源）：`grace_ms == 0` = 关；只认 `cron`/`every` 周期作业
/// （`at` 单发不走此路径——停机过点的单发由既有 disarmed-at 保留子句与
/// 单发停摆语义负责，保守不扩）；持久化 next_run `Some(t)` 且 `t <= now`
/// 且 `now - t <= grace` = 补跑（保旧值，armed 后首个 tick 触发一次）。
/// None / 未来值 / 过点超窗 = 不补。过点时长用受检减法：荒诞陈旧值
/// （极端时间戳）减法溢出 = 视为远超窗，诚实不补。
fn misfire_catch_up(
    next_run: Option<i64>,
    schedule_kind: &str,
    now_ms: i64,
    grace_ms: u64,
) -> bool {
    if grace_ms == 0 || (schedule_kind != "cron" && schedule_kind != "every") {
        return false;
    }
    match next_run {
        Some(t) if t <= now_ms => now_ms
            .checked_sub(t)
            .is_some_and(|delta| delta as u64 <= grace_ms),
        _ => false,
    }
}

/// Cron service.
pub struct CronService {
    store_path: String,
    store: Arc<Mutex<CronStoreData>>,
    running: Arc<Mutex<bool>>,
    stop_handle: Arc<Mutex<Option<JoinHandle<()>>>>,
    on_job: Arc<Mutex<Option<Box<dyn Fn(&CronJob) -> Result<String, String> + Send + Sync>>>>,
    /// 损坏守卫（gateway 侧补位）：store 加载失败
    /// （损坏/半截/迁移失败）后置位——此后一切落盘拒绝，防止「空内存 store
    /// 写穿盘上未知数据」。CLI（`commands/cron.rs` 的守卫）早已
    /// 拒绝对损坏 store 做任何改动，gateway 侧此前只 warn + 空转，且
    /// `start()` 无条件 save —— 一次重启即把用户全部定时任务静默顶掉。
    /// `reload()` 成功 = 解毒（文件修复后的恢复入口）。
    load_poisoned: Arc<Mutex<bool>>,
    /// Startup arm gate: a fresh process starts DISARMED —
    /// persisted jobs do not fire until the owning startup path calls
    /// [`CronService::arm`] (the gateway does this once bus+agent are ready).
    /// This is the "restart → paused pending confirmation" stance: a restart
    /// must not silently resume autonomous
    /// scheduling. Jobs created AFTER startup are unaffected (armed latches
    /// for the process lifetime; only `new()` re-arms the gate).
    pending_arm: Arc<Mutex<bool>>,
    /// 手动执行线程的 tokio 上下文供给（BUG-20261127-023）：
    /// `execute_job_detached` 在裸 `std::thread` 上调 on_job——裸线程无
    /// thread-local 运行时上下文，回调里的 `Handle::try_current()`（dreaming
    /// sweep fire_dreaming_sweep）与 `tokio::spawn`（board-ap 拆解链
    /// spawn_plan_chain）此前确定性失败/panic，Dashboard「立即运行」恒败。
    /// `start()` 必在 tokio 运行时内被调用（gateway 装配链），此处捕获
    /// Handle；detached 线程入口 enter()。未 start = None = 维持旧行为。
    exec_runtime: Arc<Mutex<Option<tokio::runtime::Handle>>>,
    /// misfire 补跑宽限窗毫秒（B75）。`start()` → `recompute_next_runs`
    /// 扫描时消费；gateway 装配经 [`Self::set_misfire_grace_secs`] 注入
    /// （config `cron.misfire_grace_secs`，None = 内置默认）。
    misfire_grace_ms: std::sync::atomic::AtomicU64,
    /// 测试钩子（仅 test 构建）：下一次落盘强制失败（一次性）——
    /// 并发交错红证用。
    #[cfg(test)]
    persist_fail_next: std::sync::atomic::AtomicBool,
    /// 测试钩子（仅 test 构建）：落盘前一次性停顿毫秒数（制造 mutate→save
    /// 窗口，红证）。
    #[cfg(test)]
    persist_delay_ms: std::sync::atomic::AtomicU64,
    /// 测试钩子（仅 test 构建）：停顿钩子消费后置位不清零（事实锁存）——
    /// 回归测试事件驱动等待并发方进窗，替代盲 sleep 时钟假设
    /// （BUG-20261202-036 横扫同族）。
    #[cfg(test)]
    persist_delay_entered: std::sync::atomic::AtomicBool,
    /// 测试钩子（仅 test 构建）：add_job_ext 死排程闸通过后、内部注册前
    /// 一次性停顿毫秒数——制造闸-写双时钟读窗口（BUG-20261114-056 红证）。
    #[cfg(test)]
    add_gate_delay_ms: std::sync::atomic::AtomicU64,
}

/// （加固）：job 暂停句柄——供
/// `on_job` handler 在触发期 pause 自身 job（父会话已删除 → 诚实停车）。
///
/// 为什么绕开 `Arc<Mutex<CronService>>`：handler 可能在调用方已持有外层
/// 互斥时执行（web `tasks.cron.run` 即时运行的 `svc.lock().execute_job()`），
/// handler 内再锁外层 = 自死锁；本句柄只携带 store + 存储路径克隆，直接走
/// store 互斥（触发循环调 handler 在「outside lock」段，store 锁空闲）。
#[derive(Clone)]
pub struct JobPauseHandle {
    store: Arc<Mutex<CronStoreData>>,
    store_path: String,
}

impl JobPauseHandle {
    /// 置 `enabled=false` 并落盘（幂等；不删 job——用户可在任务管理手动
    /// 重新启用，恢复后若父会话仍未重建，下次触发会再次诚实暂停）。
    /// 返回是否发生了状态变化（job 不存在或已停用 = false）。
    pub fn pause_job(&self, job_id: &str) -> bool {
        let mut s = self.store.lock();
        let Some(job) = s.jobs.iter_mut().find(|j| j.id == job_id) else {
            return false;
        };
        if !job.enabled {
            return false;
        }
        job.enabled = false;
        // 不变量（对齐 toggle_job / enable_job / patch_job；
        // 补位）：停用作业不排程——残留旧 next_run 会让禁用作业带上幻影
        // 「下次触发」，且 recompute_next_runs 只碰 enabled 作业，幻影跨重启
        // 存留。生产触发期路径此刻 next_run 已被触发循环置 None（本行
        // no-op），此行封的是非触发期调用面的不变量缺口。
        job.state.next_run_at_ms = None;
        job.updated_at_ms = Local::now().timestamp_millis();
        // 落盘失败必须留痕——静默吞错会让「自动暂停」只
        // 活在内存，重启后 job 复活再触发（自愈但零痕迹，排障无从下手）。
        // 不改控制流：内存状态已真实推进，pause 语义在本进程内仍然成立。
        if let Err(e) = save_store_to_path(&self.store_path, &s) {
            warn!(
                "[Cron] pause_job persist failed (id={}): {} — 内存已停用，重启后该作业会恢复启用",
                job_id, e
            );
        }
        info!(
            "[Cron] Job paused via pause handle: id={} (disabled; manual re-enable allowed)",
            job_id
        );
        true
    }
}

/// 到期收集 + next_run 复位（**同一临界区**）。
///
/// 旧形态是两个锁段：collect（读锁挑出 due 列表）与 reset（写锁无条件把
/// due 列表的 `next_run_at_ms` 践踏回 `None`）之间，并发 `patch_job`/
/// `update_job` 可给已到期的 at 作业换入新未来 next_run——reset 仍按
/// 「曾经到期」把新排程清掉，执行后 at 分支见 `next_run_at_ms.is_none()`
/// 走失败臂（disable 停摆）或 delete_after_run 臂（整单删除），用户刚改好
/// 的排程 / 单发任务丢失。合并进单临界区后窗口结构性消除：并发 patch
/// 要么整体落在前（next_run 已是未来 → 不满足到期谓词 → 不被收集 → 改期
/// 被尊重），要么整体落在后（执行后 post-execution 保留臂接住——
/// 同源不变量：所有 patch 产出的 next_run 恒晚于本次
/// fire 循环的 now_ms）。due 非空才落盘（保持旧形态「无 due 零写盘」）。
fn collect_and_reset_due(
    store: &Mutex<CronStoreData>,
    store_path: &str,
    now_ms: i64,
) -> Vec<String> {
    let mut s = store.lock();
    let mut due = Vec::new();
    for job in s.jobs.iter_mut() {
        if job.enabled && job.state.next_run_at_ms.is_some_and(|t| t <= now_ms) {
            job.state.next_run_at_ms = None;
            due.push(job.id.clone());
        }
    }
    if !due.is_empty() {
        // 落盘失败必须留痕——内存 next_run 已复位而盘上
        // 仍是旧值，重启后 recompute（子句）会复活该触发点，本次触发
        // 的副作用在重启后被重放。停摆调度器不可取（内存状态真实，丢了
        // 就是丢任务），但零痕迹等于排障黑洞：warn 记下「本次触发可能被
        // 重放」的事实。
        if let Err(e) = save_store_to_path(store_path, &s) {
            warn!(
                "[Cron] due-collect persist failed: {} — {} 个到期作业的 next_run 复位未落盘，重启后可能重放本次触发",
                e,
                due.len()
            );
        }
    }
    due
}

impl CronService {
    /// Create a new cron service. Starts DISARMED (see [`Self::arm`]).
    pub fn new(store_path: &str) -> Self {
        info!(
            "[Cron] Service created, store_path={} (disarmed until arm())",
            store_path
        );
        let svc = Self {
            store_path: store_path.to_string(),
            store: Arc::new(Mutex::new(CronStoreData {
                version: 1,
                jobs: vec![],
            })),
            running: Arc::new(Mutex::new(false)),
            stop_handle: Arc::new(Mutex::new(None)),
            on_job: Arc::new(Mutex::new(None)),
            load_poisoned: Arc::new(Mutex::new(false)),
            pending_arm: Arc::new(Mutex::new(true)),
            exec_runtime: Arc::new(Mutex::new(None)),
            misfire_grace_ms: std::sync::atomic::AtomicU64::new(DEFAULT_MISFIRE_GRACE_MS),
            #[cfg(test)]
            persist_fail_next: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            persist_delay_ms: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            persist_delay_entered: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            add_gate_delay_ms: std::sync::atomic::AtomicU64::new(0),
        };
        if let Err(e) = svc.load_store() {
            warn!("[Cron] Failed to load store on init: {}", e);
        }
        svc
    }

    /// Arm the service: allow persisted jobs to fire. Called once by the
    /// gateway after startup completes (bus + agent ready). Idempotent.
    pub fn arm(&self) {
        let mut p = self.pending_arm.lock();
        if *p {
            info!("[Cron] Service armed: persisted jobs may now fire");
            *p = false;
        }
    }

    /// Whether the startup gate is still closed.
    pub fn is_disarmed(&self) -> bool {
        *self.pending_arm.lock()
    }

    /// 注入 misfire 补跑宽限窗（秒；`None` = 回落内置默认
    /// [`DEFAULT_MISFIRE_GRACE_MS`]，0 = 关闭补跑）。单一默认源在 cron
    /// crate——gateway 传 Option，缺省语义不散落两处。必须在
    /// [`Self::start`] 之前调用（start 内 recompute_next_runs 消费）。
    pub fn set_misfire_grace_secs(&self, secs: Option<u64>) {
        let ms = secs
            .unwrap_or(DEFAULT_MISFIRE_GRACE_MS)
            .saturating_mul(1000);
        self.misfire_grace_ms
            .store(ms, std::sync::atomic::Ordering::Relaxed);
    }

    /// Start the cron service.
    pub async fn start(&self) -> Result<(), String> {
        info!("[Cron] Starting cron service");
        let mut running = self.running.lock();
        if *running {
            info!("[Cron] Cron service already running, skipping");
            return Ok(());
        }
        // 损坏守卫：毒态下 start 的无条件
        // recompute+save 正是把空内存 store 写穿损坏文件的元凶——先拒绝，
        // 不落盘、不 spawn（毒态下循环内的 save_store_to_path 不可达：
        // 解毒唯一入口是 load_store 成功，即 reload()/重建服务）。
        if *self.load_poisoned.lock() {
            return Err(format!(
                "cron store 加载失败（损坏/不可解析），调度器拒绝启动以防空内存 \
                 store 落盘顶掉盘上任务；请修复或删除后重启/reload: {}",
                self.store_path
            ));
        }
        self.recompute_next_runs();
        self.save_store()?;

        *running = true;
        // BUG-20261127-023：捕获当前 tokio 运行时，供手动执行线程 enter()。
        // start() 由 gateway 装配链（async 上下文）调用——此处的
        // Handle::current() 恒可用；重复 start（已 running 早退）不会走到这里。
        *self.exec_runtime.lock() = Some(tokio::runtime::Handle::current());
        let running_flag = self.running.clone();
        let store = self.store.clone();
        let on_job = self.on_job.clone();
        let store_path = self.store_path.clone();
        let pending_arm_flag = self.pending_arm.clone();

        let handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            loop {
                interval.tick().await;
                if !*running_flag.lock() {
                    break;
                }
                // Check jobs — mirrors Go's checkJobs()
                let now_ms = Local::now().timestamp_millis();
                // arm gate: while disarmed (fresh process, gateway startup
                // not yet complete), due jobs are NOT fired and their
                // next_run stays intact — they resume once arm() latches.
                if *pending_arm_flag.lock() {
                    continue;
                }
                // Collect due jobs and reset their next_run in ONE critical
                // section: the old two-lock-section shape
                // let a concurrent patch_job slip a new future next_run into a
                // due at-job between collect and reset — the reset then
                // clobbered it back to None and the post-execution at-branch
                // disabled/deleted the job. See collect_and_reset_due doc.
                let due = collect_and_reset_due(&store, &store_path, now_ms);
                if due.is_empty() {
                    continue;
                }
                debug!("[Cron] Found {} due job(s)", due.len());

                // Execute jobs outside lock — mirrors Go's checkJobs -> executeJobByID
                for job_id in &due {
                    // Read-lock: copy job for callback
                    let callback_job = {
                        let s = store.lock();
                        s.jobs.iter().find(|j| j.id == *job_id).cloned()
                    };
                    let Some(callback_job) = callback_job else {
                        continue;
                    };

                    info!(
                        "[Cron] Executing scheduled job: name={}, id={}",
                        callback_job.name, callback_job.id
                    );

                    // 触发账本开账（确定性 id=cron_job:{job}:{tick_ms}；
                    // 账本未安装=零变化，best-effort 不阻断触发）。单发
                    // 语义：进程死亡留给启动 sweep 诚实标 failed。
                    let ledger_run_id =
                        nemesis_taskstore::ledger::cron_job_run_id(&callback_job.id, now_ms);
                    nemesis_taskstore::ledger::begin_run(
                        &ledger_run_id,
                        "cron_job",
                        &callback_job.name,
                        "cron",
                        serde_json::json!({ "trigger": "schedule" }),
                    );

                    // Call on_job handler (outside store lock)——panic 隔离见
                    // invoke_handler_catch_panic。（on_job 槽位锁持穿 handler
                    // 执行期是刻意串行语义，BUG-20261114-048 诚实注记。）
                    let handler_result = {
                        let on_job = on_job.lock();
                        invoke_handler_catch_panic(on_job.as_ref(), &callback_job)
                    };

                    // 触发账本收口（无 handler 也算触发完成——与 cron
                    // 自身 last_status="ok" 同口径）。
                    match &handler_result {
                        Some(Ok(_)) | None => {
                            nemesis_taskstore::ledger::settle_run(&ledger_run_id, "succeeded", None)
                        }
                        Some(Err(e)) => {
                            nemesis_taskstore::ledger::settle_run(&ledger_run_id, "failed", Some(e))
                        }
                    }

                    // Write-lock: update job state after execution
                    let start_time = now_ms;
                    {
                        let mut s = store.lock();
                        // BUG-20261118-151：执行期并发 patch 判定——必须在下方
                        // `updated_at_ms` 覆盖之前读（覆盖后无法区分）。快照
                        // （callback_job）之后 store 侧 updated_at_ms 前进 ⟺
                        // handler 执行期间发生过并发 mutator（patch_job/
                        // update_job/toggle_job/enable_job 都写 updated_at_ms；
                        // 快照之前的 patch 已反映在快照里，updated_at 相等不
                        // 误判；remove_job 后 find 落 None，is_some_and 诚实
                        // 给 false；手动执行 run_job_execution 刻意**不**写
                        // updated_at_ms——它是运行态记账非定义 mutator，写了会
                        // 在交错窗口误判 patched（BUG-20261121-067））。此判定
                        // 封 retain 删除条件的最后一个口子：
                        // 旧形态只豁免「patch 换入 enabled 调度」（next_run=
                        // Some），patch 换入 enabled=false（disabled 不排程 →
                        // next_run=None）的「停用+改期保留」意图照删——用户
                        // 在 handler 执行期（分钟级 turn）内 patch 的任务被
                        // 静默吞掉。
                        let patched_during_exec = s
                            .jobs
                            .iter()
                            .find(|j| j.id == *job_id)
                            .is_some_and(|j| j.updated_at_ms > callback_job.updated_at_ms);
                        if let Some(job) = s.jobs.iter_mut().find(|j| j.id == *job_id) {
                            job.state.last_run_at_ms = Some(start_time);
                            job.updated_at_ms = Local::now().timestamp_millis();

                            match &handler_result {
                                Some(Ok(_)) => {
                                    job.state.last_status = Some("ok".to_string());
                                    job.state.last_error = None;
                                    info!(
                                        "[Cron] Scheduled job completed: name={}, id={}, status=ok",
                                        job.name, job.id
                                    );
                                }
                                Some(Err(e)) => {
                                    job.state.last_status = Some("error".to_string());
                                    job.state.last_error = Some(e.clone());
                                    error!(
                                        "[Cron] Scheduled job failed: name={}, id={}, error={}",
                                        job.name, job.id, e
                                    );
                                }
                                None => {
                                    // No handler configured
                                    job.state.last_status = Some("ok".to_string());
                                    job.state.last_error = None;
                                    debug!(
                                        "[Cron] Scheduled job executed (no handler): name={}, id={}",
                                        job.name, job.id
                                    );
                                }
                            }

                            // Append to run history (capped).
                            job.state.push_history(
                                start_time,
                                job.state.last_status.clone().unwrap_or_default(),
                                job.state.last_error.clone(),
                            );

                            // Compute next run time
                            if job.schedule.kind == "at" {
                                if job.delete_after_run
                                    && job.state.last_status.as_deref() == Some("ok")
                                {
                                    // 成功单发：下方 retain 删除，无需收尾。
                                } else if job.state.next_run_at_ms.is_some() {
                                    // 执行期内被并发 patch 换入
                                    // 新调度——next_run 指向 patch 刚建立的未来触
                                    // 发点（改期闸保证 enabled 单发的 at 恒在未来）。
                                    // 本次触发消费的是「改期前」的调度，单发停摆
                                    // 收尾（enabled=false + next_run=None）只对已
                                    // 消费的单发成立，不得把新排程一并停摆。
                                } else {
                                    // 非删除单发（成败皆然）/ 失败的删除单发：
                                    // 停摆保留。失败的 delete_after_run 任务被
                                    // retain 留作证据，但必须一并 disable——
                                    // 留着 enabled=true + 过期 at_ms 的僵尸会在
                                    // 下次启动被 recompute_next_runs 的子句
                                    // 复活成 stale due time，每次网关重启都
                                    // 重放一次已失败的单发（副作用重复：建单/
                                    // LLM turn）。
                                    job.enabled = false;
                                    job.state.next_run_at_ms = None;
                                }
                            } else if job.enabled {
                                job.state.next_run_at_ms = compute_next_run(
                                    &job.schedule,
                                    Local::now().timestamp_millis(),
                                );
                            } else {
                                // 作业在 handler 执行期内被并发
                                // 停用（pause_job 生产路径——触发期父会话已删
                                // 除自动暂停，pause 落盘先于本段）不得回填
                                // next_run。裸重算会让停用作业带幻影「下次触发」
                                // 持久化且跨重启存留（recompute_next_runs 只碰
                                // enabled 作业）——违反不变量（disabled 作业
                                // 不排程，与 toggle/enable/patch 同一约束）。
                                job.state.next_run_at_ms = None;
                            }
                        }
                        // Remove delete_after_run jobs that have completed
                        s.jobs.retain(|j| {
                            j.id != *job_id
                                // BUG-20261118-151：执行期被并发 patch 过的任务
                                // 不按「成功单发即删」移除——patch（含换入
                                // disabled 形态）是用户在本次触发之后表达的
                                // 保留意图，执行后收尾不得吞掉。
                                || patched_during_exec
                                || !j.delete_after_run
                                || j.state.last_status.as_deref() != Some("ok")
                                // 执行期内并发 patch 换入的新
                                // 调度若已建立 pending 未来触发（next_run=Some），
                                // 不得按「成功单发即删」移除——否则删掉的是用户
                                // 刚改好的新排程（patch 后 delete_after_run 跟随
                                // 新 kind，旧三条件在 cron→at 改期场景全部命中）。
                                || j.state.next_run_at_ms.is_some()
                        });
                        // 落盘失败必须留痕——执行后状态
                        // （last_status/history/停摆/删除）只活在内存，重启即
                        // 丢；失败单发的 disable 落盘失败会让修过的
                        // 「失败单发重启重放」僵尸复活。不置毒不改控制流：
                        // 内存状态真实，调度继续，但重启重放风险必须可追溯。
                        if let Err(e) = save_store_to_path(&store_path, &s) {
                            warn!(
                                "[Cron] post-execution persist failed: {} — last_status/停摆状态未落盘，重启后可能重放",
                                e
                            );
                        }
                    }
                }
            }
        });

        *self.stop_handle.lock() = Some(handle);
        info!("[Cron] Cron service started successfully");
        Ok(())
    }

    /// Stop the cron service.
    pub fn stop(&self) {
        info!("[Cron] Stopping cron service");
        *self.running.lock() = false;
        // 同步清空手动执行线程的 tokio 上下文供给（stop 后 spawn 已关停
        // 运行时的任务会 panic；清空让后续手动执行回落到无上下文的旧行为——
        // try_current Err 的诚实报错形态）。
        *self.exec_runtime.lock() = None;
        if let Some(h) = self.stop_handle.lock().take() {
            h.abort();
        }
        info!("[Cron] Cron service stopped");
    }

    /// Add a new job (legacy 6-param signature — kept for existing callers and
    /// tests). Delegates to [`add_job_ext`] with
    /// `session_key=None, max_rounds=None, enabled=true`.
    pub fn add_job(
        &self,
        name: &str,
        schedule: CronSchedule,
        message: &str,
        deliver: bool,
        channel: Option<&str>,
        to: Option<&str>,
    ) -> Result<CronJob, String> {
        self.add_job_ext(
            name, schedule, message, deliver, channel, to, None, None, true,
        )
    }

    /// Add a new job with full control over `session_key`, `max_rounds` and
    /// `enabled`. This is the path used by the web UI (`tasks.cron.add`) and
    /// the agent's CronTool (`continue_session` + `max_rounds`).
    ///
    /// 保留命名空间（[`RESERVED_NAME_PREFIXES`]）loud 拒绝——`board-ap:`/
    /// `memory-dreaming:` 前缀是系统内部作业的按名路由命名空间（on_job
    /// 分派分支与启动孤儿清理都按名字前缀判定），用户作业撞名会在触发时
    /// 被劫持进系统分支（message 被忽略）、在 gateway 启动 sync 被当孤儿
    /// 误删。内部注册走 [`Self::add_job_internal`]。
    ///
    /// 死排程闸：`enabled=true` 时若在创建时刻就算不出
    /// 任何下一次触发（过期 at / 非正或溢出的 every / 永不匹配的 cron /
    /// 未知 kind），loud 拒绝——否则任务会以「已排程」的假象永不触发。
    pub fn add_job_ext(
        &self,
        name: &str,
        schedule: CronSchedule,
        message: &str,
        deliver: bool,
        channel: Option<&str>,
        to: Option<&str>,
        session_key: Option<&str>,
        max_rounds: Option<u32>,
        enabled: bool,
    ) -> Result<CronJob, String> {
        // BUG-20261114-056：死排程闸检查与内部注册写入此前各读一次时钟
        // （本函数 compute_next_run(now₁) → add_job_internal 内
        // compute_next_run(now₂)）——at 类单发的 at_ms 落在两读之间时
        // （调度延迟 > at_ms 距 now₁ 的余量即触发，测试钩子可确定性放大）：
        // 闸放行（at_ms > now₁）、写入重算得 None（at_ms <= now₂）→
        // enabled + next_run=None 静默僵尸——恰是死排程闸存在要防的状态。
        // 修复 = 全漏斗单时钟读：now_ms 在此取一次，闸与内部注册共用
        // （同一纯函数同一输入 ⇒ 结果恒等，窗口结构性消除）。对照：
        // update/patch/toggle/enable 四路 gate 与 write 本就共用同一
        // now_ms（各自函数顶部单读），add 是唯一分体读成员。内部旁路
        // （add_job_internal 直调）语义不变——死排程闸只设在用户漏斗
        // （tests::add_job_internal_still_allows_legacy_dead_schedule 钉）。
        let now_ms = Local::now().timestamp_millis();
        if let Some(prefix) = reserved_prefix_hit(name) {
            return Err(format!(
                "cron job 名字以保留前缀 {prefix:?} 开头（系统内部作业命名空间），\
                 触发时会被劫持、启动同步时会被误删，请换名字: {name:?}"
            ));
        }
        // 死排程闸——enabled 作业在创建时刻就算不出任何
        // 下一次触发（过期 at / 非正 every / 间隔溢出 / 永不匹配的 cron
        // 表达式 / 未知 kind）＝ 永远不会 fire 的静默僵尸任务，loud 拒绝
        // 而非假装已排程。disabled 作业放行（语义：不排程不触发，
        // enable_job 重算时才落 next_run）。
        if enabled && compute_next_run(&schedule, now_ms).is_none() {
            return Err(format!(
                "调度永远不会有下一次触发，拒绝创建死排程任务: {name:?} \
                 （可能原因：at 已过期 / every 间隔非正或溢出 / cron 表达式永不匹配 / 调度类型未知）"
            ));
        }
        // 空 message 闸（死排程闸同族不变量）——enabled
        // 作业 message 空白 = 每次触发都落 on_job 的 "No message to
        // deliver"（status=ok）＝ 以已排程假象什么都不投递的静默僵尸，
        // loud 拒绝。disabled 放行（对称：不触发；enable/toggle/patch
        // 翻正路径同闸复检）。内部作业（board-ap/dreaming）message 恒空
        // 但走 add_job_internal 旁路，且 on_job 在 message 判空前按名分派
        // 拦截——不受本闸影响。
        if enabled && message.trim().is_empty() {
            return Err(format!(
                "message 为空白，拒绝创建空转定时任务: {name:?} \
                 （启用的任务每次触发都不会投递任何内容；请给出消息文本，或先创建为停用）"
            ));
        }
        // 红证钩子：闸全部通过后、写入前停顿（一次性消费）——回归锁用
        // 它把 at_ms 过期点挤进（修复前的）闸-写间隙，见回归锁测试。
        #[cfg(test)]
        {
            use std::sync::atomic::Ordering;
            let d = self.add_gate_delay_ms.swap(0, Ordering::SeqCst);
            if d > 0 {
                std::thread::sleep(std::time::Duration::from_millis(d));
            }
        }
        self.add_job_internal_at(
            now_ms,
            name,
            schedule,
            message,
            deliver,
            channel,
            to,
            session_key,
            max_rounds,
            enabled,
        )
    }

    /// 内部注册旁路：跳过保留命名空间检查（autopilot `board-ap:{id}`、
    /// dreaming `memory-dreaming:sweep` 等系统作业的装配点专用）。用户面
    /// 入口一律走 [`Self::add_job_ext`] / [`Self::add_job`]。
    pub fn add_job_internal(
        &self,
        name: &str,
        schedule: CronSchedule,
        message: &str,
        deliver: bool,
        channel: Option<&str>,
        to: Option<&str>,
        session_key: Option<&str>,
        max_rounds: Option<u32>,
        enabled: bool,
    ) -> Result<CronJob, String> {
        // BUG-20261124-011：幂等挂载——同名作业先摘再登记。保留命名空间
        // 作业的稳定身份是名字（`board-ap:{id}` / `memory-dreaming:sweep`，
        // on_job 分派按名字解析），映射 id 只是簿记；board arm（plan.rs
        // arm_autopilot_job_with）在「映射丢失/陈旧 + 同名旧作业仍挂」的
        // 半挂形态（cron add 落盘后 set_autopilot_cron_job 失败/进程崩溃
        // 窗口、或存量双挂）下走新登记路径，此前直接 push 第二份同名作业
        // ——每个调度点双触发（autopilot 双建单），且未登记份 disarm 按
        // 映射摘不到，要等下次启动 sync 孤儿清理才自愈；WSAPI
        // autopilot.update 即时 arm 不经过 sync，半挂 + 一次 update 即
        // 触发。摘除失败（落盘 Err）向上传播——Err 必须意味着「没换成」，
        // 带病叠加正是本缺陷。用户面不受影响：add_job / add_job_ext 走
        // add_job_internal_at，不经过本旁路（用户同名作业允许并存，既有
        // 语义不变）。
        // BUG-20261124-016：摘除与登记必须在**同一 store 锁临界区**。旧形态
        // 「收集同名 id（锁段①）→ 逐个 remove_job（锁段②）→
        // add_job_internal_at 登记（锁段③）」三段分离——并发同名挂载
        // （gateway 启动 sync 与 WSAPI autopilot.update 即时 arm 交错、
        // 两个 update 请求竞争）时，T2 的收集可落在 T1 摘除之后、登记之前：
        // 收集为空（remove_job 对已消失条目 Ok(false) 静默继续）然后照常
        // 登记 → 双份同名作业 = 每个调度点双触发——正是 011 要防的带病叠加，
        // 并发窗口是它的残面。合并进单临界区后：T2 整体在 T1 临界区外排队，
        // 进锁后 retain 连 T1 刚登记的作业一并摘除再登记，恒单份。save 失败
        // 整体快照回滚（Err 必须意味着「没换成」，011 语义不变，且比旧的
        // 逐条 remove 回滚更强：任何失败后 store 原样）。
        let mut s = self.store.lock();
        let before = s.clone();
        s.jobs.retain(|j| j.name != name);
        let now_ms = Local::now().timestamp_millis();
        let job = build_job_record(
            now_ms,
            name,
            &schedule,
            message,
            deliver,
            channel,
            to,
            session_key,
            max_rounds,
            enabled,
        );
        s.jobs.push(job.clone());
        if let Err(e) = self.save_store_locked(&s) {
            *s = before;
            return Err(e);
        }
        Ok(job)
    }

    /// [`Self::add_job_internal`] 的单时钟读核心（[`Self::add_job_ext`]
    /// 漏斗以闸侧同一 `now_ms` 调入，见 BUG-20261114-056 注）。私有——
    /// 公开面只有 `add_job` / `add_job_ext` / `add_job_internal` 三个入口。
    /// 记录构造复用 [`build_job_record`]（BUG-20261124-016：与并发原子的
    /// `add_job_internal` 共用单一形态，防两路径漂移）。
    fn add_job_internal_at(
        &self,
        now_ms: i64,
        name: &str,
        schedule: CronSchedule,
        message: &str,
        deliver: bool,
        channel: Option<&str>,
        to: Option<&str>,
        session_key: Option<&str>,
        max_rounds: Option<u32>,
        enabled: bool,
    ) -> Result<CronJob, String> {
        let job = build_job_record(
            now_ms,
            name,
            &schedule,
            message,
            deliver,
            channel,
            to,
            session_key,
            max_rounds,
            enabled,
        );
        {
            let mut s = self.store.lock();
            s.jobs.push(job.clone());
            // +：落盘、回滚与 mutate 同一临界
            // 区——save 失败时内存回退（Err 必须意味着「未创建」），且窗口内
            // 无并发 mutator 可借 save 缝隙插入。
            if let Err(e) = self.save_store_locked(&s) {
                s.jobs.retain(|j| j.id != job.id);
                return Err(e);
            }
        }
        Ok(job)
    }

    /// Remove a job. `Ok(false)` = 不存在；`Err` = 落盘失败（内存已回滚，
    /// 与 [`Self::add_job_ext`] / [`Self::enable_job`] 同一纪律：
    /// Err 必须意味着"没删成"——吞掉保存错误会造成内存/磁盘分叉，调用方
    /// 以为删了而盘上任务照常触发）。
    pub fn remove_job(&self, job_id: &str) -> Result<bool, String> {
        info!("[Cron] Job remove requested: id={}", job_id);
        let mut store = self.store.lock();
        let Some(idx) = store.jobs.iter().position(|j| j.id == job_id) else {
            return Ok(false);
        };
        let job = store.jobs.remove(idx);
        // sweep +：save、回滚与 mutate 同一临界区
        // ——save 失败按原下标插回（Err 必须意味着「没删成」），且回滚窗口
        // 内无并发 mutator（旧两段锁形态下，并发方的 save 可已把本方 removal
        // 持久化、本方回滚又在内存复活它——内存/盘分叉）。
        if let Err(e) = self.save_store_locked(&store) {
            let idx = idx.min(store.jobs.len());
            store.jobs.insert(idx, job);
            return Err(e);
        }
        Ok(true)
    }

    /// List jobs.
    pub fn list_jobs(&self, include_disabled: bool) -> Vec<CronJob> {
        let store = self.store.lock();
        let jobs: Vec<CronJob> = if include_disabled {
            store.jobs.clone()
        } else {
            store.jobs.iter().filter(|j| j.enabled).cloned().collect()
        };
        debug!(
            "[Cron] Listing jobs, count={}, include_disabled={}",
            jobs.len(),
            include_disabled
        );
        jobs
    }

    /// Get status. Matches Go's `Status()` return:
    /// `{"enabled": bool, "jobs": int, "nextWakeAtMS": Option<i64>}`
    pub fn status(&self) -> serde_json::Value {
        // 锁序纪律（BUG-20261119-189）：store 锁内只读数据、出临界区后再
        // 单独取 running——start() 全程持有 running guard 期间请求 store
        // （recompute_next_runs + save_store 写盘窗口），旧形态 status 持
        // store 嵌套取 running 与之构成 ABBA（两侧各持一锁互等 = 死锁；
        // parking_lot 无死锁检测，start 与并发 status 调用即互相挂死）。
        // running→store 是 start / fire loop 的既有单向序，status 收敛到
        // 「store 临界区不嵌套 running」即无环。
        let (jobs, next_wake) = {
            let store = self.store.lock();
            let next_wake = store
                .jobs
                .iter()
                .filter(|j| j.enabled)
                .filter_map(|j| j.state.next_run_at_ms)
                .min();
            (store.jobs.len(), next_wake)
        };
        serde_json::json!({
            "enabled": *self.running.lock(),
            "jobs": jobs,
            "nextWakeAtMS": next_wake,
        })
    }

    /// 本进程 fire loop 是否在跑（start() 置 true / stop() 置 false）。
    ///
    /// BUG-20261221-034：REPL（`nemesisbot agent`）/ headless（`run`/`acp`）
    /// 走 minimal 装配——工具注册齐全但从不调 start()，调度循环不存在；
    /// CronTool 据此在成功响应上追加诚实注记（延迟生效 / 瞬态），
    /// 与 CLI autopilot「cron 挂载于 gateway 启动同步时生效」注记先例同族。
    pub fn is_running(&self) -> bool {
        *self.running.lock()
    }

    /// 持久化 store 路径（空 = 纯内存形态：任务只在本进程内存，进程退出即
    /// 蒸发——SharedResources::default() 的 `CronService::new("")` 即此形态）。
    pub fn store_path(&self) -> &str {
        &self.store_path
    }

    /// Get a job by ID.
    pub fn get_job(&self, job_id: &str) -> Option<CronJob> {
        self.store
            .lock()
            .jobs
            .iter()
            .find(|j| j.id == job_id)
            .cloned()
    }

    /// Update a job's name and/or schedule.
    pub fn update_job(
        &self,
        job_id: &str,
        name: Option<&str>,
        schedule: Option<CronSchedule>,
    ) -> Result<(), String> {
        info!("[Cron] Job updated: id={}", job_id);
        // 改名同受保留命名空间约束（与 add_job_ext 同一统一定义）：改名
        // 绕过创建闸 = 用户作业可被改成 `board-ap:{i64}` 形态——启动孤儿
        // 清理按形态+未注册 id 静默删除、on_job 分派按形态劫持（message
        // 被忽略），创建时防线防的正是这两个危害。
        if let Some(n) = name
            && let Some(prefix) = reserved_prefix_hit(n)
        {
            return Err(format!(
                "新名字以保留前缀 {prefix:?} 开头（系统内部作业命名空间），\
                 改名后会被触发劫持、启动同步时会被误删，请换名字: {n:?}"
            ));
        }
        let now_ms = Local::now().timestamp_millis();
        let mut store = self.store.lock();
        let job = store
            .jobs
            .iter_mut()
            .find(|j| j.id == job_id)
            .ok_or_else(|| format!("job not found: {}", job_id))?;
        // 改名**出**保留命名空间同闸封死（BUG-20261111-069）：内部作业
        // （当前名命中保留前缀）的名字是 on_job 按名分派与启动同步按名查找
        // 的身份键——改名会让 autopilot/dreaming 同步 miss 挂载作业而重复
        // 装配（双触发）；且内部作业 message 恒空、靠当前名豁免空 message
        // 闸，改名后豁免依据失真 = enabled + 空 message 的用户名空转僵尸
        // 绕闸成立。schedule/message/enabled 照常更新（sync 调用形态不传
        // name，不受影响）。校验在任何变更应用前，Err = 无副作用。
        if name.is_some() && reserved_prefix_hit(&job.name).is_some() {
            return Err(format!(
                "作业 {:?} 是系统内部作业（保留命名空间），不可改名——名字是 \
                 on_job 按名分派与启动同步的身份键，请用对应专属管理面 \
                 （autopilot / Memory 设置）管理: {}",
                job.name, job_id
            ));
        }
        // 死排程闸延伸到更新路径（的闸只设
        // 在创建漏斗 add_job_ext）——给启用中的作业换入算不出任何下一次触发
        // 的调度 = 以「已排程」假象成为永不触发的静默僵尸，loud 拒绝。校验
        // 在任何变更应用前，Err = 无副作用。
        if let Some(s) = &schedule
            && job.enabled
            && compute_next_run(s, now_ms).is_none()
        {
            return Err(format!(
                "新调度永远不会有下一次触发，拒绝将启用中任务更新为死排程: {job_id} \
                 （可能原因：at 已过期 / every 间隔非正或溢出 / cron 表达式永不匹配 / 调度类型未知）"
            ));
        }
        // sweep: snapshot for rollback on save failure (see add_job_ext).
        let before = job.clone();
        if let Some(n) = name {
            job.name = n.to_string();
        }
        if let Some(s) = schedule {
            job.schedule = s;
            // delete_after_run 是 kind=="at" 的派生旗标（与
            // add_job_internal 同一派生式），换调度必须重算——at→周期的改期
            // 若保留旧 true，任务首次成功触发即被 retain 静默删除（周期任务
            // 无声消失、零日志）。
            job.delete_after_run = job.schedule.kind == "at";
            // 不变量（对齐 patch_job）：disabled 作业不排程——裸写
            // next_run 会让禁用作业带上幻影「下次触发」。
            if job.enabled {
                job.state.next_run_at_ms = compute_next_run(&job.schedule, now_ms);
            }
        }
        job.updated_at_ms = now_ms;
        // save、回滚与 mutate 同一临界区——save 窗口内并
        // 发 mutator 不得插入（否则本方失败回滚可抹掉对方已 Ok 的效果）。
        if let Err(e) = self.save_store_locked(&store) {
            if let Some(job) = store.jobs.iter_mut().find(|j| j.id == job_id) {
                *job = before;
            }
            return Err(e);
        }
        Ok(())
    }

    /// Patch a job's fields (name/schedule/message/channel/to/session_key/enabled).
    /// Each `None` field is left unchanged; for `channel`/`to`/`session_key`,
    /// `Some("")` clears the value. Returns the updated job. Used by the web
    /// `tasks.cron.update` handler.
    pub fn patch_job(&self, job_id: &str, patch: &CronJobPatch) -> Result<CronJob, String> {
        info!("[Cron] Job patched: id={}", job_id);
        // 改名同受保留命名空间约束（统一定义 [`reserved_prefix_hit`]，
        // 与 add_job_ext / update_job 同闸）：改名绕过创建闸 = 用户作业可被
        // 改成 `board-ap:{i64}` 形态——启动孤儿清理按形态+未注册 id 静默
        // 删除、on_job 分派按形态劫持。校验在任何变更应用前，Err = 无副作用。
        if let Some(n) = &patch.name
            && let Some(prefix) = reserved_prefix_hit(n)
        {
            return Err(format!(
                "新名字以保留前缀 {prefix:?} 开头（系统内部作业命名空间），\
                 改名后会被触发劫持、启动同步时会被误删，请换名字: {n:?}"
            ));
        }
        let now_ms = Local::now().timestamp_millis();
        let mut store = self.store.lock();
        let job = store
            .jobs
            .iter_mut()
            .find(|j| j.id == job_id)
            .ok_or_else(|| format!("job not found: {}", job_id))?;
        // 改名**出**保留命名空间同闸封死（BUG-20261111-069，与 update_job
        // 同一统一定义）——尤其封 name+message 同 patch 的绕闸形态：
        // 空 message 闸的内部作业豁免按当前名判定，改名后豁免失真。
        // 校验在任何变更应用前，Err = 无副作用。
        if patch.name.is_some() && reserved_prefix_hit(&job.name).is_some() {
            return Err(format!(
                "作业 {:?} 是系统内部作业（保留命名空间），不可改名——名字是 \
                 on_job 按名分派与启动同步的身份键，请用对应专属管理面 \
                 （autopilot / Memory 设置）管理: {}",
                job.name, job_id
            ));
        }
        // 死排程闸延伸到 patch 路径——按 patch 后的最终
        // (schedule, enabled) 组合判定：enabled 且算不出任何下一次触发 =
        // 永不触发的静默僵尸，loud 拒绝。校验在任何变更应用前，Err = 无副
        // 作用（与上方保留前缀检查同位）。禁用终态放行（不排程不触发，
        // 与 add_job_ext 对 disabled 死排程放行同语义；board 自动驾驶同步
        // 另有挂载防线前置，dreaming 更新失败走 warn 保留
        // 旧有效排程）。
        let final_schedule = patch
            .schedule
            .clone()
            .unwrap_or_else(|| job.schedule.clone());
        let final_enabled = patch.enabled.unwrap_or(job.enabled);
        if final_enabled && compute_next_run(&final_schedule, now_ms).is_none() {
            return Err(format!(
                "patch 后的调度永远不会有下一次触发，拒绝死排程更新: {job_id} \
                 （可能原因：at 已过期 / every 间隔非正或溢出 / cron 表达式永不匹配 / 调度类型未知）"
            ));
        }
        // 空 message 闸延伸到 patch 路径——按 patch 后的
        // 最终 (message, enabled) 组合判定（与上方死排程闸同构）：改空启用
        // 中作业的 message、或翻正休眠空 message 作业，都是空转僵尸，loud
        // 拒绝。校验在任何变更应用前，Err = 无副作用。
        // 保留前缀内部作业豁免：board-ap:/memory-dreaming:
        // 作业 message 恒空但 on_job 在 message 判空**之前**按名分派拦截
        // （add_job_internal 旁路同一理由）——无豁免时 autopilot 启动同步/
        // 规则更新（arm_autopilot_job_with → patch_job）与 dreaming 配置
        // 跟随全被本闸拒绝，排程更新永不生效。豁免依据 = **改名后的最终
        // 名**（BUG-20261111-069：按 patch 前旧名判定时，name+message 同
        // patch 可借内部豁免把用户名空 message 作业带出闸——改名出保留
        // 命名空间已在上方封死，本处按最终名判定是同一不变量的自洽写法）。
        // 改名进保留命名空间在上方保留前缀检查已 loud 拒绝，豁免不会被
        // 用户作业借道。
        let final_message = patch
            .message
            .clone()
            .unwrap_or_else(|| job.payload.message.clone());
        let final_name = patch.name.clone().unwrap_or_else(|| job.name.clone());
        if final_enabled
            && reserved_prefix_hit(&final_name).is_none()
            && final_message.trim().is_empty()
        {
            return Err(format!(
                "patch 后 message 为空白，拒绝空转更新: {job_id} \
                 （启用的任务每次触发都不会投递任何内容；请给出消息文本）"
            ));
        }
        // sweep: snapshot for rollback on save failure (see add_job_ext).
        let before = job.clone();
        if let Some(n) = &patch.name {
            job.name = n.clone();
        }
        if let Some(sched) = &patch.schedule {
            job.schedule = sched.clone();
            // delete_after_run 派生旗标随 kind 重算（同
            // update_job——at→周期改期后不得保留单发删除语义）。
            job.delete_after_run = job.schedule.kind == "at";
            if job.enabled {
                job.state.next_run_at_ms = compute_next_run(&job.schedule, now_ms);
            }
        }
        if let Some(m) = &patch.message {
            job.payload.message = m.clone();
        }
        if let Some(c) = patch.channel.as_ref() {
            job.payload.channel = if c.is_empty() { None } else { Some(c.clone()) };
        }
        if let Some(t) = patch.to.as_ref() {
            job.payload.to = if t.is_empty() { None } else { Some(t.clone()) };
        }
        if let Some(sk) = patch.session_key.as_ref() {
            job.payload.session_key = if sk.is_empty() {
                None
            } else {
                Some(sk.clone())
            };
        }
        // three-state budget patch — Some(None) clears (global default
        // applies), Some(Some(n)) sets; None leaves unchanged.
        if let Some(new_budget) = patch.max_rounds {
            job.payload.max_rounds = new_budget;
        }
        if let Some(en) = patch.enabled {
            job.enabled = en;
            job.state.next_run_at_ms = if en {
                compute_next_run(&job.schedule, now_ms)
            } else {
                None
            };
        }
        job.updated_at_ms = now_ms;
        let updated = job.clone();
        // save、回滚与 mutate 同一临界区——save 窗口内并
        // 发 mutator 不得插入（否则本方失败回滚可抹掉对方已 Ok 的效果）。
        if let Err(e) = self.save_store_locked(&store) {
            if let Some(job) = store.jobs.iter_mut().find(|j| j.id == job_id) {
                *job = before;
            }
            return Err(e);
        }
        Ok(updated)
    }

    /// Toggle a job's enabled state. Returns the new state.
    pub fn toggle_job(&self, job_id: &str) -> Result<bool, String> {
        let now_ms = Local::now().timestamp_millis();
        let mut store = self.store.lock();
        let job = store
            .jobs
            .iter_mut()
            .find(|j| j.id == job_id)
            .ok_or_else(|| format!("job not found: {}", job_id))?;
        // sweep: snapshot for rollback on save failure (see add_job_ext).
        // toggle is NOT idempotent — without rollback, a caller retrying after
        // a save failure would flip the job back.
        let before = job.clone();
        // 死排程闸延伸到 toggle 翻正方向（同 enable_job）
        // ——休眠死排程翻正 = 永不触发的静默僵尸，loud 拒绝。校验在任何变
        // 更应用前，Err = 无副作用（toggle 非幂等，拒绝后保持原状态）。
        let enabling = !job.enabled;
        let next = if enabling {
            compute_next_run(&job.schedule, now_ms)
        } else {
            None
        };
        if enabling && next.is_none() {
            return Err(format!(
                "调度永远不会有下一次触发，拒绝启用死排程任务: {job_id} \
                 （可能原因：at 已过期 / every 间隔非正或溢出 / cron 表达式永不匹配 / 调度类型未知）"
            ));
        }
        // 空 message 闸延伸到 toggle 翻正方向（同死排程
        // 闸家族）——休眠空 message 作业翻正 = 空转僵尸，loud 拒绝。校验
        // 在任何变更应用前，Err = 无副作用（toggle 非幂等，拒绝后保持原
        // 状态）。保留前缀内部作业豁免（同 patch_job）：
        // 内部作业 message 恒空但 on_job 按名分派先行，闸只管用户作业。
        if enabling
            && reserved_prefix_hit(&job.name).is_none()
            && job.payload.message.trim().is_empty()
        {
            return Err(format!(
                "message 为空白，拒绝启用空转任务: {job_id} \
                 （启用的任务每次触发都不会投递任何内容；请先 patch 补上消息文本）"
            ));
        }
        job.enabled = enabling;
        // 翻正 = 闸已保证 Some；停用 = 不变量（对齐 enable_job /
        // patch_job）：disabled 作业不排程——残留旧 next_run 会让禁用作业
        // 带上幻影「下次触发」。
        job.state.next_run_at_ms = next;
        let new_state = job.enabled;
        info!("[Cron] Job toggled: id={}, enabled={}", job_id, new_state);
        job.updated_at_ms = now_ms;
        // save、回滚与 mutate 同一临界区——save 窗口内并
        // 发 mutator 不得插入（否则本方失败回滚可抹掉对方已 Ok 的效果）。
        if let Err(e) = self.save_store_locked(&store) {
            if let Some(job) = store.jobs.iter_mut().find(|j| j.id == job_id) {
                *job = before;
            }
            return Err(e);
        }
        Ok(new_state)
    }

    /// Enable or disable a specific job. Mirrors Go's `EnableJob(jobID, enabled)`.
    /// Returns the updated job if found.
    pub fn enable_job(&self, job_id: &str, enabled: bool) -> Result<CronJob, String> {
        info!(
            "[Cron] Job enable/disable: id={}, enabled={}",
            job_id, enabled
        );
        let now_ms = Local::now().timestamp_millis();
        let mut store = self.store.lock();
        let job = store
            .jobs
            .iter_mut()
            .find(|j| j.id == job_id)
            .ok_or_else(|| format!("job not found: {}", job_id))?;
        // 死排程闸延伸到启用路径——休眠的死排程作业（如
        // 过期 at）启用 = 以「已启用」假象成为永不触发的静默僵尸，loud 拒
        // 绝。校验在任何变更应用前，Err = 无副作用。禁用方向不设闸。
        let next = if enabled {
            compute_next_run(&job.schedule, now_ms)
        } else {
            None
        };
        if enabled && next.is_none() {
            return Err(format!(
                "调度永远不会有下一次触发，拒绝启用死排程任务: {job_id} \
                 （可能原因：at 已过期 / every 间隔非正或溢出 / cron 表达式永不匹配 / 调度类型未知）"
            ));
        }
        // 空 message 闸延伸到启用路径（同死排程闸家族）
        // ——休眠空 message 作业启用 = 空转僵尸，loud 拒绝。校验在任何变
        // 更应用前，Err = 无副作用。禁用方向不设闸。保留前缀内部作业豁免
        // （同 patch_job/toggle_job）：内部作业 message
        // 恒空但 on_job 按名分派先行，闸只管用户作业。
        if enabled
            && reserved_prefix_hit(&job.name).is_none()
            && job.payload.message.trim().is_empty()
        {
            return Err(format!(
                "message 为空白，拒绝启用空转任务: {job_id} \
                 （启用的任务每次触发都不会投递任何内容；请先 patch 补上消息文本）"
            ));
        }
        // sweep: snapshot for rollback on save failure (see add_job_ext).
        let before = job.clone();
        job.enabled = enabled;
        job.state.next_run_at_ms = next;
        job.updated_at_ms = now_ms;
        let updated = job.clone();
        // save、回滚与 mutate 同一临界区——save 窗口内并
        // 发 mutator 不得插入（否则本方失败回滚可抹掉对方已 Ok 的效果）。
        if let Err(e) = self.save_store_locked(&store) {
            if let Some(job) = store.jobs.iter_mut().find(|j| j.id == job_id) {
                *job = before;
            }
            return Err(e);
        }
        Ok(updated)
    }

    /// Reload jobs from disk. Mirrors Go's `CronService.Load()`.
    /// 加载成功 = 清除毒态（文件修复后的恢复入口）；失败 = 置毒。
    pub fn reload(&self) -> Result<(), String> {
        self.load_store()
    }

    /// Set the job handler callback. Mirrors Go's `SetOnJob(handler)`.
    /// When set, the handler is called when a cron job fires.
    pub fn set_on_job(
        &self,
        handler: impl Fn(&CronJob) -> Result<String, String> + Send + Sync + 'static,
    ) {
        *self.on_job.lock() = Some(Box::new(handler));
    }

    /// （加固）：取 job 暂停句柄（见 [`JobPauseHandle`]）。
    /// 在 `set_on_job` 前调用，闭包捕获句柄，触发期可安全 pause 自身 job。
    pub fn job_pause_handle(&self) -> JobPauseHandle {
        JobPauseHandle {
            store: Arc::clone(&self.store),
            store_path: self.store_path.clone(),
        }
    }

    /// Execute a job immediately by ID. Unlike the scheduled fire loop this
    /// does NOT advance `next_run_at_ms` (the schedule still fires normally) —
    /// it's a manual "run now". Invokes the `on_job` handler so the agent
    /// actually runs (the previous implementation only updated state and never
    /// fired the handler, so "run now" was a no-op for delivery). State is
    /// marked `"executed"` on success / `"error"` on handler failure.
    ///
    /// 同步语义：返回 = handler 已执行完、状态已写盘。供测试与需要
    /// 「完成后才继续」的调用方使用；web「立即运行」走
    /// [`Self::execute_job_detached`]（同步形态会把
    /// 分钟级 agent turn 内联在 tokio worker + svc 外层锁内）。
    pub fn execute_job(&self, job_id: &str) -> Result<(), String> {
        if *self.load_poisoned.lock() {
            return Err(format!(
                "cron store 加载失败（损坏/不可解析），拒绝手动触发（状态无法落盘）;\
                 请修复或删除后重载: {}",
                self.store_path
            ));
        }
        let now_ms = Local::now().timestamp_millis();
        let callback_job = self.snapshot_job_for_execution(job_id)?;
        run_job_execution(
            &self.store,
            &self.on_job,
            &self.load_poisoned,
            &self.store_path,
            callback_job,
            job_id,
            now_ms,
        );
        Ok(())
    }

    /// 快照段：毒态闸已在调用方前置；拷贝 job 供锁外执行（与 fire loop
    /// 「Read-lock: copy job for callback」同形态）。
    fn snapshot_job_for_execution(&self, job_id: &str) -> Result<CronJob, String> {
        let callback_job = {
            let s = self.store.lock();
            s.jobs.iter().find(|j| j.id == job_id).cloned()
        };
        callback_job.ok_or_else(|| format!("job not found: {}", job_id))
    }

    /// Execute a job immediately, fire-and-forget。
    ///
    /// web「立即运行」（tasks.cron.run）此前同步内联 [`Self::execute_job`]
    /// ——handler 是分钟级 agent turn，期间：① tokio worker 被同步代码占住
    /// （handle_cmd 是 async 上下文，同步直跑阻塞 reactor，logs.rs 的
    /// spawn_blocking 纪律同款漏网）；② 调用方 `svc.lock()` 外层锁全程被
    /// 持有 → dashboard 全部 cron 操作（list/add/update/toggle/delete）
    /// 冻结到 turn 完成。**这两层本方法解除**：快照段（毒态闸 + store 锁内
    /// 拷 job）微秒级返回，handler 执行、状态写回、账本收口在独立线程完成。
    /// ③（诚实注记，BUG-20261114-048）on_job 锁仍持穿 handler 执行期（见
    /// [`run_job_execution`]）——手动触发与到期计划触发在 handler 体上串行
    /// 是**刻意语义**（handler 槽位互斥 + 「手动/计划执行串行是意图」既有
    /// 拍板，裁决链见 BUG-20261114-048 修复文档；R955 O1 / R1227 #2 /
    /// R1265 审计台账三度确认），且延迟不丢失（fire loop due 已收集复位，
    /// 恢复后补触发）。本方法解除的只有调用方侧的 ①②。旧注「三层阻塞
    /// 全部解除」对 ③ 是误述——生产三臂（消息 publish / dreaming 后台
    /// spawn / autopilot 建单派发）均快速返回，锁持穿时长远小于旧注宣称的
    /// 「分钟级」，而该误述曾连续误导审计复核（R978 照抄；R1280 初判亦被
    /// 诱导定罪后经既有拍板推翻）。勿据本注做锁语义改动——Box→Arc 锁内
    /// clone 并发化会推翻串行拍板，回归锁
    /// `test_bug_20261114_048_on_job_handler_bodies_never_overlap` 会红。
    /// 执行错误与 [`Self::execute_job`] 同径记账（last_status/账本/日志），
    /// 不经返回值上抛（调用方只消费「已接受」）。
    pub fn execute_job_detached(&self, job_id: &str) -> Result<(), String> {
        if *self.load_poisoned.lock() {
            return Err(format!(
                "cron store 加载失败（损坏/不可解析），拒绝手动触发（状态无法落盘）;\
                 请修复或删除后重载: {}",
                self.store_path
            ));
        }
        let now_ms = Local::now().timestamp_millis();
        let callback_job = self.snapshot_job_for_execution(job_id)?;
        let store = Arc::clone(&self.store);
        let on_job = Arc::clone(&self.on_job);
        let poisoned = Arc::clone(&self.load_poisoned);
        let store_path = self.store_path.clone();
        let job_id = job_id.to_string();
        let exec_runtime = Arc::clone(&self.exec_runtime);
        // 线程名截断必须走 char 边界：store 文件是用户可编辑持久化面（legacy
        // 迁移机制的存在即证明手编 store 在野外存在），非 hex 的合法 UTF-8 id
        // （如含 CJK）若按字节切片 `&id[..len.min(8)]` 会切在多字节 char 中间
        // 直接 panic（BUG-20261113-132）——调用方是 web tasks.cron.run handler。
        // chars().take(8) 对 ASCII hex id 字节级等价，任意 UTF-8 无 panic。
        std::thread::Builder::new()
            .name(format!(
                "cron-exec-{}",
                job_id.chars().take(8).collect::<String>()
            ))
            .spawn(move || {
                // BUG-20261127-023：进入 start() 捕获的 tokio 上下文——裸
                // std::thread 无 thread-local 运行时上下文，on_job 回调里的
                // `Handle::try_current()`（dreaming sweep「立即运行」此前恒
                // Err「无 tokio 运行时上下文」）与 `tokio::spawn`（board-ap
                // 拆解链 spawn_plan_chain 此前 panic 记 failed）在本线程上
                // 确定性失败。未 start = None = 不 enter（维持旧行为）；
                // enter() 可多线程并发、守卫随线程闭包结束撤销。
                let rt_handle = exec_runtime.lock().clone();
                let _rt_ctx = rt_handle.as_ref().map(|h| h.enter());
                run_job_execution(
                    &store,
                    &on_job,
                    &poisoned,
                    &store_path,
                    callback_job,
                    &job_id,
                    now_ms,
                );
            })
            .map_err(|e| format!("spawning cron execution thread: {e}"))?;
        Ok(())
    }

    /// Validate a cron expression. Supports both 5-field (min hour day month weekday)
    /// and 6-field (sec min hour day month weekday) expressions.
    /// Also supports L, W, #, JAN-DEC, SUN-SAT names — matching Go's gronx.
    pub fn validate_schedule(expr: &str) -> Result<(), String> {
        if expr.trim().is_empty() {
            return Err("cron expression is empty".to_string());
        }
        croner::Cron::from_str(expr)
            .map_err(|e| format!("invalid cron expression '{}': {}", expr, e))?;
        Ok(())
    }

    /// Parse a cron expression and return a human-readable description.
    pub fn describe_schedule(expr: &str) -> String {
        // Accept both 5-field and 6-field
        let parts: Vec<&str> = expr.split_whitespace().collect();
        if parts.len() < 5 || parts.len() > 6 {
            return format!("Invalid: {}", expr);
        }

        // Determine offset: 6-field has seconds at index 0
        let has_seconds = parts.len() == 6;
        let off = if has_seconds { 1 } else { 0 };

        let minute = parts[off];
        let hour = parts[off + 1];
        let day = parts[off + 2];
        let month = parts[off + 3];
        let weekday = parts[off + 4];

        // Every N seconds: seconds-slot step (6-field), rest all wildcard.
        // BUG-20261216-016：秒位 */N 此前被 all-wildcard 分支吞掉误标
        // "Every minute"（真实节拍由 croner 按秒调度，两处口径分裂）。
        if has_seconds
            && let Some(step) = parts[0].strip_prefix("*/")
            && minute == "*"
            && hour == "*"
            && day == "*"
            && month == "*"
            && weekday == "*"
        {
            return format!("Every {} seconds", step);
        }
        // Every minute: all wildcard
        if minute == "*" && hour == "*" && day == "*" && month == "*" && weekday == "*" {
            return "Every minute".to_string();
        }
        // Every N minutes
        if let Some(step) = minute.strip_prefix("*/")
            && hour == "*"
            && day == "*"
            && month == "*"
            && weekday == "*"
        {
            return format!("Every {} minutes", step);
        }
        // Daily at specific time
        if minute != "*" && hour != "*" && day == "*" && month == "*" && weekday == "*" {
            return format!("Daily at {}:{}", hour, minute);
        }
        // Weekday schedule
        if weekday != "*" && day == "*" && month == "*" {
            return format!("At {}:{} on weekdays {}", hour, minute, weekday);
        }

        expr.to_string()
    }

    fn load_store(&self) -> Result<(), String> {
        match crate::store::load(std::path::Path::new(&self.store_path)) {
            Ok(store) => {
                *self.store.lock() = store;
                // 加载成功 = 解毒（文件修复后 reload/restart 的恢复入口）。
                *self.load_poisoned.lock() = false;
                Ok(())
            }
            Err(e) => {
                // 加载失败 = 内存停在空 store，此态下任何落盘都会顶掉盘上
                // 未知数据——置毒，save/start/execute 全面拒绝（见 save_store）。
                *self.load_poisoned.lock() = true;
                Err(e)
            }
        }
    }

    /// 持有 store 锁期间的落盘（毒态闸 + 测试钩子）。：
    /// mutator 的 mutate→save→回滚必须整体在同一把 store 锁内完成——旧形态
    /// mutate 后 drop 锁再 save，save 窗口内并发 mutator 可插入并成功落盘
    /// （整 store 快照含本方 mutation），本方 save 失败的回滚会把对方已 Ok
    /// 的效果从内存抹掉（Ok 方效果丢失 + 内存/盘分叉）。同锁后窗口结构性
    /// 消除（对齐 「同一临界区」教训与 pause_job /
    /// collect_and_reset_due 的既有正确形态）。调用方必须已持有 store 锁
    /// （parking_lot 不可重入）。
    fn save_store_locked(&self, data: &CronStoreData) -> Result<(), String> {
        if *self.load_poisoned.lock() {
            return Err(format!(
                "cron store 加载失败（损坏/不可解析），拒绝落盘以防空内存 store \
                 顶掉盘上任务；请修复或删除后重载: {}",
                self.store_path
            ));
        }
        #[cfg(test)]
        {
            use std::sync::atomic::Ordering;
            let d = self.persist_delay_ms.swap(0, Ordering::SeqCst);
            if d > 0 {
                self.persist_delay_entered.store(true, Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(d));
            }
            if self.persist_fail_next.swap(false, Ordering::SeqCst) {
                return Err("test-injected persist failure".to_string());
            }
        }
        crate::store::save(std::path::Path::new(&self.store_path), data)
    }

    fn save_store(&self) -> Result<(), String> {
        let s = self.store.lock();
        self.save_store_locked(&s)
    }

    fn recompute_next_runs(&self) {
        let now_ms = Local::now().timestamp_millis();
        let disarmed = self.is_disarmed();
        let grace_ms = self
            .misfire_grace_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        let mut store = self.store.lock();
        for job in &mut store.jobs {
            if job.enabled {
                // B75 停机补跑：周期作业（cron/every）的持久化 next_run
                // 已过点且在宽限窗内 → 保旧值不重算，armed 后首个 1s tick
                // 经既有 collect_and_reset_due 正常触发（多拍合一），执行
                // 后 post-execution 分支推进到未来 + 落盘——补跑复用全部
                // 既有触发机器（账本/panic 隔离/history），零新触发路径。
                // 双重启幂等：首次触发消费旧值（置未来+落盘），第二次启动
                // 见未来值不再补。超窗 = 旧形态静默跳过（重算到未来）。
                if misfire_catch_up(
                    job.state.next_run_at_ms,
                    &job.schedule.kind,
                    now_ms,
                    grace_ms,
                ) {
                    info!(
                        "[Cron] Misfire catch-up: name={}, id={}, missed_at={} — will fire once after arm",
                        job.name,
                        job.id,
                        job.state
                            .next_run_at_ms
                            .and_then(chrono::DateTime::from_timestamp_millis)
                            .map(|d| d.to_string())
                            .unwrap_or_default(),
                    );
                    continue;
                }
                job.state.next_run_at_ms = compute_next_run(&job.schedule, now_ms);
                // while DISARMED, a past-due one-shot "at" job keeps its
                // stale due time instead of being recomputed to None — an
                // "at" job whose time passed during downtime must fire once
                // when the service arms (compute_next_run drops it because
                // at_ms <= now; that drop is correct only for a fully
                // restarted schedule, not a gated one).: 只限
                // 「从未执行过」的单发（last_run=None）——已执行失败的僵尸
                // （error 被 retain 留证）不得每次重启重放；last_run=Some =
                // 单发语义已消耗，重试走用户显式 update_job 换新 at_ms。
                if disarmed
                    && job.state.next_run_at_ms.is_none()
                    && job.schedule.kind == "at"
                    && job.state.last_run_at_ms.is_none()
                {
                    job.state.next_run_at_ms = job.schedule.at_ms;
                }
            }
        }
    }

    /// Get the next wake time in milliseconds (mirrors Go's getNextWakeMS).
    #[allow(dead_code)]
    fn get_next_wake_ms(&self) -> Option<i64> {
        let s = self.store.lock();
        s.jobs
            .iter()
            .filter(|j| j.enabled)
            .filter_map(|j| j.state.next_run_at_ms)
            .min()
    }
}

/// Cron job 记录构造单一形态（[`CronService::add_job_internal_at`] 与
/// 并发原子的 [`CronService::add_job_internal`] 共用——BUG-20261124-016
/// 重构抽出，防两条登记路径构造漂移）：同日志、同派生旗标
/// （delete_after_run = kind=="at"）、同初始 state（enabled 才排程）。
fn build_job_record(
    now_ms: i64,
    name: &str,
    schedule: &CronSchedule,
    message: &str,
    deliver: bool,
    channel: Option<&str>,
    to: Option<&str>,
    session_key: Option<&str>,
    max_rounds: Option<u32>,
    enabled: bool,
) -> CronJob {
    let cron_expr = schedule.expr.as_deref().unwrap_or(schedule.kind.as_str());
    info!(
        "[Cron] Job added: name={}, schedule_kind={}, cron={}, enabled={}",
        name, schedule.kind, cron_expr, enabled
    );
    let delete_after_run = schedule.kind == "at";
    CronJob {
        id: generate_id(),
        name: name.to_string(),
        enabled,
        schedule: schedule.clone(),
        payload: CronPayload {
            kind: "agent_turn".to_string(),
            message: message.to_string(),
            command: None,
            deliver,
            channel: channel.map(|s| s.to_string()),
            to: to.map(|s| s.to_string()),
            session_key: session_key.map(|s| s.to_string()),
            max_rounds,
        },
        state: CronJobState {
            next_run_at_ms: if enabled {
                compute_next_run(schedule, now_ms)
            } else {
                None
            },
            last_run_at_ms: None,
            last_status: None,
            last_error: None,
            history: Vec::new(),
        },
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        delete_after_run,
    }
}

/// Save store data to a file path. Used by both the service method and the spawn loop.
fn save_store_to_path(path: &str, data: &CronStoreData) -> Result<(), String> {
    crate::store::save(std::path::Path::new(path), data)
}

/// u64 秒 → i64 毫秒的唯一受检换算（CLI `cron add --every` 与 agent
/// CronTool 共用的统一定义）。溢出 = 诚实 Err，绝不回绕：回绕成负值
/// 会产生永不触发的静默僵尸任务（`compute_next_run` 按 ms > 0 过滤），
/// 正值错拍则产生错误间隔。
pub fn secs_to_ms_checked(secs: u64) -> Result<i64, String> {
    i64::try_from(secs)
        .ok()
        .and_then(|s| s.checked_mul(1000))
        .ok_or_else(|| "seconds value too large".to_string())
}

/// cron 表达式「能否触发」组合判定（语法 + 语义的单一
/// 真相源）：解析失败 = false；解析通过但从 `now_ms` 起算不出任何下一次
/// 触发（永不匹配，如 `0 0 30 2 *`——2 月没有 30 日）= false。挂载面用
/// 它在 enabled 作业上拒绝死排程（不变量覆盖
/// add_job_internal 内部装配路径——autopilot/dreaming 挂载都走旁路）。
pub fn cron_expr_can_fire(expr: &str, now_ms: i64) -> bool {
    if CronService::validate_schedule(expr).is_err() {
        return false;
    }
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some(expr.to_string()),
        tz: None,
    };
    compute_next_run(&schedule, now_ms).is_some()
}

pub fn compute_next_run(schedule: &CronSchedule, now_ms: i64) -> Option<i64> {
    match schedule.kind.as_str() {
        "at" => schedule.at_ms.filter(|&t| t > now_ms),
        "every" => schedule
            .every_ms
            .filter(|&ms| ms > 0)
            // 受检加法——超大间隔把 next_run 推出 i64
            // 毫秒时间戳时 honest None，绝不回绕成负值（裸加法回绕负值
            // 会让 next_run <= now 恒真 → 每 tick 自旋触发 = 触发风暴）。
            .and_then(|ms| now_ms.checked_add(ms)),
        "cron" => {
            let expr = match &schedule.expr {
                Some(e) if !e.is_empty() => e,
                _ => return None,
            };

            let now = chrono::DateTime::from_timestamp_millis(now_ms)
                .map(|dt| dt.with_timezone(&chrono::Local))
                .unwrap_or_else(chrono::Local::now);

            let cron = match croner::Cron::from_str(expr) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!("[cron] failed to parse expr '{}': {}", expr, e);
                    return None;
                }
            };

            // Interpret the cron fields in the configured timezone, or LOCAL
            // when none is specified. The web UI never sets tz, so an expression
            // like "0 9 * * *" must mean 09:00 local — the previous default of
            // UTC made "0 9" fire at 09:00 UTC (e.g. 17:00 in UTC+8). `now` is
            // already DateTime<Local>, so passing it to croner directly makes it
            // evaluate the fields against local time.
            let tz_to_use: Option<chrono_tz::Tz> = match schedule.tz.as_deref() {
                Some(tz_str) => match tz_str.parse() {
                    Ok(tz) => Some(tz),
                    Err(_) => {
                        tracing::warn!("[cron] invalid timezone '{}', using local", tz_str);
                        None
                    }
                },
                None => None,
            };
            let next_ms = match tz_to_use {
                Some(tz) => cron
                    .find_next_occurrence(&now.with_timezone(&tz), false)
                    .map(|dt| dt.with_timezone(&chrono::Local).timestamp_millis()),
                None => cron
                    .find_next_occurrence(&now, false)
                    .map(|dt| dt.with_timezone(&chrono::Local).timestamp_millis()),
            };
            match next_ms {
                Ok(ms) => Some(ms),
                Err(e) => {
                    tracing::warn!(
                        "[cron] failed to compute next run for expr '{}': {}",
                        expr,
                        e
                    );
                    None
                }
            }
        }
        _ => None,
    }
}

/// 手动执行主体（[`CronService::execute_job`] 与
/// [`CronService::execute_job_detached`] 共用统一定义）：账本开账 →
/// handler（on_job 锁内 + panic 隔离）→ 账本收口 → 状态写回落盘。
/// 参数全值化/Arc 化——detached 形态在独立线程调用，不借 `&CronService`。
///
/// 落盘纪律：毒态复查+ 失败 warn 留痕（同族
/// ——写回失败时 handler 副作用已发生，状态只在内存，重启后手动执行的
/// 记账丢失必须可追溯；不改控制流）。测试钩子（persist_fail_next/
/// persist_delay_ms）不进本路径——它们的唯一消费是 mutator 并发红证
/// （w1b_tests），手动执行写回不参与该交错。
fn run_job_execution(
    store: &Mutex<CronStoreData>,
    on_job: &Mutex<Option<Box<dyn Fn(&CronJob) -> Result<String, String> + Send + Sync>>>,
    poisoned: &Mutex<bool>,
    store_path: &str,
    callback_job: CronJob,
    job_id: &str,
    now_ms: i64,
) {
    let start = std::time::Instant::now();
    info!(
        "[Cron] Executing job: name={}, id={}",
        callback_job.name, job_id
    );

    // 手动触发同款账本（trigger=manual 与计划触发区分；账本未
    // 安装=零变化）。
    let ledger_run_id = nemesis_taskstore::ledger::cron_job_run_id(job_id, now_ms);
    nemesis_taskstore::ledger::begin_run(
        &ledger_run_id,
        "cron_job",
        &callback_job.name,
        "cron",
        serde_json::json!({ "trigger": "manual" }),
    );

    // Call on_job handler (outside store lock)——panic 隔离见
    // invoke_handler_catch_panic。
    let handler_result = {
        let on_job = on_job.lock();
        invoke_handler_catch_panic(on_job.as_ref(), &callback_job)
    };

    // 手动触发收口（None=无 handler，同 execute 语义视为完成）。
    match &handler_result {
        Some(Ok(_)) | None => {
            nemesis_taskstore::ledger::settle_run(&ledger_run_id, "succeeded", None)
        }
        Some(Err(e)) => nemesis_taskstore::ledger::settle_run(&ledger_run_id, "failed", Some(e)),
    }

    // Write-lock: update state after execution.
    {
        let mut s = store.lock();
        if let Some(job) = s.jobs.iter_mut().find(|j| j.id == job_id) {
            job.state.last_run_at_ms = Some(now_ms);
            // 不推进 updated_at_ms（BUG-20261121-067）：updated_at 前进是执行
            // 后 retain 的「执行期被并发 patch」代理信号（BUG-20261118-151 判
            // 定，patch/update/toggle/enable 四个定义 mutator 专属）。手动执行
            // 是运行态记账（last_run/last_status/history），推进它会让交错窗
            // 口——手动 handler 持 on_job 槽位锁期间定时触发完成 due 收集+快
            // 照并阻塞在 on_job 锁上，手动写回落进定时 handler 的执行窗口——
            // 把 patched_during_exec 误判为 true，成功单发（delete_after_run）
            // 逃过 retain 删除，滞留为 disabled 僵尸条目。回归锁
            // tests::test_bug_20261121_067_manual_exec_does_not_masquerade_as_patch_for_retain。
            match &handler_result {
                Some(Ok(_)) | None => {
                    job.state.last_status = Some("executed".to_string());
                    job.state.last_error = None;
                }
                Some(Err(e)) => {
                    job.state.last_status = Some("error".to_string());
                    job.state.last_error = Some(e.clone());
                    error!(
                        "[Cron] Manual execute failed: name={}, id={}, error={}",
                        job.name, job.id, e
                    );
                }
            }
            // Append to run history (capped).
            job.state.push_history(
                now_ms,
                job.state.last_status.clone().unwrap_or_default(),
                job.state.last_error.clone(),
            );
        }
        // 毒态复查 + 落盘（毒态 = 盘上文件已被判定不可信，拒绝以
        // 本进程视角覆盖；失败 warn 留痕，见函数头纪律注）。
        if *poisoned.lock() {
            warn!(
                "[Cron] manual execute persist skipped (store poisoned): id={}",
                job_id
            );
        } else if let Err(e) = crate::store::save(std::path::Path::new(store_path), &s) {
            warn!(
                "[Cron] manual execute persist failed: {} — last_status/history 未落盘，重启后手动执行记账丢失",
                e
            );
        }
    }
    let elapsed = start.elapsed().as_millis();
    info!(
        "[Cron] Job executed: name={}, id={}, duration_ms={}",
        callback_job.name, job_id, elapsed
    );
}

fn generate_id() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let bytes: [u8; 8] = rng.r#gen();
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod w1b_tests;
