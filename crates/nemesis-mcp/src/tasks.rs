//! MCP Tasks（规范 2025-11-25 实验性扩展，SEP-1686）客户端侧支撑件：
//! 常量、任务对象解析、能力/工具级协商、轮询参数、持久任务日志（崩溃重启
//! 续轮询的句柄载体）。
//!
//! wire 契约真相源 = 规范页 `basic/utilities/tasks`（2025-11-25 版）+
//! 官方 TypeScript SDK 的 ext-core V1 schema / 参考客户端
//! （`task-protocol-v1`）。轮询循环本身需要 transport，住在 `client.rs`。
//!
//! # 2025-11-25 legacy 握手下的 Tasks 形态（V1）
//!
//! - 协商：`initialize` 提议 `protocolVersion = "2025-11-25"`；server 握手
//!   `capabilities.tasks.requests.tools.call = {}` = 允许客户端给
//!   `tools/call` 加 task 增强，`capabilities.tasks.cancel = {}` = 支持
//!   `tasks/cancel`。
//! - 工具级：`tools/list` 每个工具的 `execution.taskSupport` =
//!   `"required" | "optional" | "forbidden"`（见 [`TaskSupport`]）。
//! - 创建：`tools/call` 的 params 加 `"task": { "ttl": <ms> }`；响应
//!   result = `CreateTaskResult = { task: Task, _meta? }`——任务对象嵌在
//!   `task` 键下，**没有 `content`**（解析入口
//!   [`types::parse_tool_call_outcome`](crate::types::parse_tool_call_outcome)
//!   的第三态 [`ToolCallOutcome::TaskCreated`]）。
//! - 轮询：`tasks/get { taskId }` → Task；补输入/终态取数都走
//!   `tasks/result { taskId }`（阻塞到终态；`input_required` 期间 server
//!   的 `elicitation/create` 请求在**同一响应流**上到达，由传输层入站钩子
//!   实时应答）；协作取消 `tasks/cancel { taskId }`。
//!
//! # opt-in 纪律（双端显式）
//!
//! - 客户端：只在 server 条目显式打开 `tasks`（默认关）且握手协商成功
//!   时才给请求加 task；未加 task 却收到 `CreateTaskResult` = server 违规
//!   （规范：接收方不声明 task 能力时正常处理并忽略 task 元数据），响亮
//!   报错——静默把任务句柄当工具结果会回给模型一个空成功。
//! - 服务端：握手未宣告 `capabilities.tasks`（或协商到的版本早于
//!   2025-11-25）= 该 server 无 Tasks，按旧行为调用，零变化。
//!
//! # 解析宽容度
//!
//! schema 标 required 的 `createdAt` / `lastUpdatedAt` 本仓不消费——缺席
//! 放行（不因元数据字段缺失丢掉一个有效任务句柄）；**语义字段**严格：
//! `taskId` / `status` 缺失或类型错一律响亮报错（沿缺陷 19 纪律：形状
//! 非法静默成空结果比失败更难排查）。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::types::{McpTool, ServerCapabilities};

/// 引入 Tasks 的协议版本：客户端打开某 server 的 `tasks` 时在握手提议它
/// （规范：客户端 MUST 发其支持的版本；server 回同版本或其最新）。
pub const TASKS_PROTOCOL_VERSION: &str = "2025-11-25";

/// `tasks/get`：按 taskId 取任务当前状态（轮询方法）。
pub const METHOD_TASKS_GET: &str = "tasks/get";

/// `tasks/result`：取任务最终结果——非终态时阻塞到终态；`input_required`
/// 期间 server 的输入请求在同一响应流上送达。
pub const METHOD_TASKS_RESULT: &str = "tasks/result";

/// `tasks/cancel`：协作式取消（server 在响应前 MUST 把任务转
/// `cancelled`）。
pub const METHOD_TASKS_CANCEL: &str = "tasks/cancel";

/// 创建任务时请求的保留期（ms，自创建起）：给「崩溃重启续轮询」留窗口。
/// server 可覆盖 / 可不理（规范：ttl 是期望值，到期后 server MAY 删除）。
pub const TASK_TTL_MS: u64 = 3_600_000;

/// 重启续轮询的条目最大年龄（ms）：超过 = 不再续（任务早已过期，续也只会
/// 拿到 -32602），直接记终态。
pub const PENDING_MAX_AGE_MS: u64 = 7 * 24 * 3_600 * 1_000;

// ---------------------------------------------------------------------------
// Task status
// ---------------------------------------------------------------------------

/// 任务五态（闭集；`completed` / `failed` / `cancelled` 为终态，不可逆）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// 进行中，继续轮询。
    Working,
    /// 接收方需要请求方补输入（请求方 SHOULD 调 `tasks/result` 接输入请求）。
    InputRequired,
    /// 成功终态。
    Completed,
    /// 失败终态（对工具调用：含 `isError: true` 的结果）。
    Failed,
    /// 取消终态。
    Cancelled,
}

impl TaskStatus {
    /// 闭集解析：未知状态串 → `None`（调用方响亮报错，不猜）。
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "working" => Self::Working,
            "input_required" => Self::InputRequired,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            _ => return None,
        })
    }

    /// 规范 wire 字面（日志 / 任务日志落盘用）。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::InputRequired => "input_required",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// 终态判定（三终态之后不再轮询）。
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

// ---------------------------------------------------------------------------
// Task object（CreateTaskResult.task 与 tasks/get result 同形）
// ---------------------------------------------------------------------------

/// 任务对象的客户端视图。`tools/call` 加 task 后的响应
/// （`CreateTaskResult`，任务嵌在 `task` 键下）与 `tasks/get` 的 result
/// 同形，共用 [`parse_task`] 单一解析入口。
///
/// 注意 `CreateTaskResult` 的初始 status 就是五态闭集任一——任务可能在
/// 创建响应里已是终态或 `input_required`，不必先经过 `working`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskView {
    /// 任务句柄（崩溃重启后续轮询凭它）。
    pub task_id: String,
    /// 当前状态。
    pub status: TaskStatus,
    /// server 给的人类可读状态说明（可选；失败时通常是诊断信息）。
    pub status_message: Option<String>,
    /// 任务保留期（ms，自创建起；`null` / 缺席 = 无限期保留）。
    pub ttl: Option<u64>,
    /// server 建议的轮询间隔 ms（可选；使用时夹到配置区间）。
    pub poll_interval_ms: Option<u64>,
}

fn opt_string(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    task_id: &str,
) -> Result<Option<String>, String> {
    match obj.get(key) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(serde_json::Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("task '{task_id}' field '{key}' is not a string")),
    }
}

fn opt_u64(
    obj: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    task_id: &str,
) -> Result<Option<u64>, String> {
    let Some(raw) = obj.get(key) else {
        return Ok(None);
    };
    match raw {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::Number(n) => n
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("task '{task_id}' field '{key}' is not a non-negative integer")),
        _ => Err(format!("task '{task_id}' field '{key}' is not an integer")),
    }
}

/// 解析任务对象（`CreateTaskResult.task` / `tasks/get` result 共用）。
///
/// 只认语义字段：非空字符串 `taskId` + 五态闭集内的 `status`；其余字段
/// 类型错同样响亮（不让一个 `ttl: "soon"` 静默变成「无限保留」）。
pub fn parse_task(raw: &serde_json::Value) -> Result<TaskView, String> {
    let obj = raw
        .as_object()
        .ok_or_else(|| "task is not a JSON object".to_string())?;

    let task_id = obj
        .get("taskId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "task missing non-empty taskId".to_string())?
        .to_string();

    let status_raw = obj
        .get("status")
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("task '{task_id}' missing status"))?;
    let status = TaskStatus::parse(status_raw)
        .ok_or_else(|| format!("task '{task_id}' carries unknown status '{status_raw}'"))?;

    let status_message = opt_string(obj, "statusMessage", &task_id)?;
    let ttl = opt_u64(obj, "ttl", &task_id)?;
    let poll_interval_ms = opt_u64(obj, "pollInterval", &task_id)?;

    Ok(TaskView {
        task_id,
        status,
        status_message,
        ttl,
        poll_interval_ms,
    })
}

/// `tools/call` 响应 result 是否是 `CreateTaskResult` 形态：`task` 键下有
/// 字符串 `taskId`。纯探测（不解析其余字段）——`types::parse_tool_call_outcome`
/// 的分派依据，与是否请求过 task 增强无关（未请求却收到也要能识别出来
/// 才能响亮报错，而不是当空结果吞掉）。
pub fn is_create_task_result(result: &serde_json::Value) -> bool {
    result
        .get("task")
        .and_then(|t| t.get("taskId"))
        .is_some_and(serde_json::Value::is_string)
}

// ---------------------------------------------------------------------------
// Capability / per-tool negotiation
// ---------------------------------------------------------------------------

/// server 握手 `capabilities.tasks` 的解析视图（穷尽集：不在的能力 =
/// 不支持）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ServerTaskSupport {
    /// `tasks.requests.tools.call` 在场：客户端 MAY 给 `tools/call` 加 task。
    pub supports_tool_call: bool,
    /// `tasks.cancel` 在场：客户端 MAY 调 `tasks/cancel`。
    pub supports_cancel: bool,
}

fn capability_object<'a>(
    caps: &'a ServerCapabilities,
    path: &[&str],
) -> Option<&'a serde_json::Value> {
    let mut cur = caps.tasks.as_ref()?;
    for key in path {
        cur = cur.get(key)?;
    }
    cur.is_object().then_some(cur)
}

/// 解析 server 的 Tasks 能力。规范：server 没有
/// `tasks.requests.tools.call` 时，客户端 MUST NOT 用 task——**不论**工具
/// 的 `taskSupport` 写的是什么。
pub fn server_tasks_capability(caps: &ServerCapabilities) -> ServerTaskSupport {
    ServerTaskSupport {
        supports_tool_call: capability_object(caps, &["requests", "tools", "call"]).is_some(),
        supports_cancel: capability_object(caps, &["cancel"]).is_some(),
    }
}

/// `tools/list` 工具的 `execution.taskSupport`（工具级 task 协商）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskSupport {
    /// server MUST 以 task 形态执行该工具（不加 task 的调用回 -32601）。
    Required,
    /// server MAY 以 task 形态执行；本仓在 server 条目打开 `tasks` 后
    /// 一律走 task（长任务场景下拿到可续轮询的句柄优于一次阻塞到底）。
    Optional,
    /// server MUST NOT 以 task 形态执行（加了回 -32601）。缺席 / 未知值
    /// 同此处理。
    Forbidden,
}

impl TaskSupport {
    /// 闭集解析；缺席 / 未知值 → `Forbidden`（不因 server 多带一个值把
    /// 整张 tools/list 打挂，调用侧按「不可走 task」处理）。
    pub fn parse(raw: Option<&str>) -> Self {
        match raw {
            Some("required") => Self::Required,
            Some("optional") => Self::Optional,
            _ => Self::Forbidden,
        }
    }

    /// 从工具定义读取（老 server / 不带 `execution` → `Forbidden`）。
    pub fn from_tool(tool: &McpTool) -> Self {
        Self::parse(
            tool.execution
                .as_ref()
                .and_then(|e| e.task_support.as_deref()),
        )
    }

    /// 本工具是否可以 task 形态调用（`required` / `optional`）。
    pub fn allows_task(self) -> bool {
        matches!(self, Self::Required | Self::Optional)
    }

    /// 规范 wire 字面。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Required => "required",
            Self::Optional => "optional",
            Self::Forbidden => "forbidden",
        }
    }
}

// ---------------------------------------------------------------------------
// Polling parameters
// ---------------------------------------------------------------------------

/// 任务轮询行为参数（server 条目打开 `tasks` 时的客户端内建默认；防失控
/// 双保险 = 轮数上限 + 墙钟预算，任一触顶响亮失败并发协作式取消）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskSupportConfig {
    /// 单任务轮询墙钟预算（ms）。0 = 不限。默认 10 分钟——外层适配器
    /// 超时 = 本预算 + 单请求超时（每层必须大于内层，否则外层先死、
    /// 内层预算形同虚设）。等待用户补输入（elicitation）的时间不计入。
    pub poll_budget_ms: u64,
    /// 单任务最大轮询轮数（每轮一次 `tasks/get`）。默认 10000。
    pub max_poll_rounds: u32,
    /// 轮询间隔下限（ms）——server 建议值再小也夹到这里，防刷屏式轮询。
    pub poll_interval_min_ms: u64,
    /// 轮询间隔上限（ms）——server 建议值再大也夹到这里。
    pub poll_interval_max_ms: u64,
    /// server 未给建议间隔时的缺省值（ms）。
    pub poll_interval_default_ms: u64,
    /// 重启续轮询的单次扫一遍预算（ms）。0 = 只扫一遍（每任务一次
    /// `tasks/get`）。默认 10s。
    pub resume_sweep_budget_ms: u64,
}

impl TaskSupportConfig {
    /// 生产默认值。
    pub const DEFAULT: Self = Self {
        poll_budget_ms: 600_000,
        max_poll_rounds: 10_000,
        poll_interval_min_ms: 100,
        poll_interval_max_ms: 60_000,
        poll_interval_default_ms: 1_000,
        resume_sweep_budget_ms: 10_000,
    };
}

impl Default for TaskSupportConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// 本轮轮询间隔（ms）：server 建议值优先，夹到配置区间；server 未给
/// 建议用缺省值。纯函数（向量集单测）。
pub(crate) fn resolve_poll_interval(cfg: &TaskSupportConfig, server_hint_ms: Option<u64>) -> u64 {
    let base = server_hint_ms.unwrap_or(cfg.poll_interval_default_ms);
    base.clamp(
        cfg.poll_interval_min_ms,
        cfg.poll_interval_max_ms.max(cfg.poll_interval_min_ms),
    )
}

/// 单任务轮询墙钟预算（ms）。配置预算与任务 TTL（server 给的结果保留
/// 期——过了 TTL 任务可能被回收，再轮询无意义）取收窄的一边；任一为 0 =
/// 该维不限。纯函数（向量集单测）。
pub(crate) fn effective_poll_budget_ms(cfg: &TaskSupportConfig, task_ttl_ms: Option<u64>) -> u64 {
    let configured = cfg.poll_budget_ms;
    let ttl = task_ttl_ms.unwrap_or(0);
    match (configured, ttl) {
        (0, ttl) => ttl,
        (configured, 0) => configured,
        (configured, ttl) => configured.min(ttl),
    }
}

// ---------------------------------------------------------------------------
// Task journal（持久句柄：崩溃重启续轮询的载体）
// ---------------------------------------------------------------------------

/// 任务日志条目——一个未终态任务的持久句柄。**不落工具入参**：MCP 工具
/// 入参可能夹带凭据（token / 连接串），日志面不承载秘密。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskJournalEntry {
    /// 任务句柄。
    pub task_id: String,
    /// 所属 server（config 条目名）。
    pub server: String,
    /// 发起任务的工具名（仅诊断用）。
    pub tool: String,
    /// 客户端首见该任务的时间（Unix ms）。
    pub created_at_ms: u64,
}

/// 任务日志抽象：`created` 落盘必须先于第一次轮询（句柄先持久化再使用，
/// 崩溃发生在任意两次轮询之间都不丢句柄）；终态落盘后条目不再出现在
/// `pending_tasks`。
///
/// 同步 trait（文件 IO）：async 上下文里调用方包 `spawn_blocking`，不把
/// 磁盘等待压在 tokio worker 上。
///
/// 实现方自行决定失败语义；文件实现 [`FileTaskJournal`] 的 IO 错误原样
/// 上抛，由 client 侧决定是否降级（日志失败不吞任务结果，见
/// `client.rs`）。
pub trait TaskJournal: Send + Sync {
    /// 记录新任务（首次见到 taskId 时）。
    fn record_created(&self, entry: &TaskJournalEntry) -> std::io::Result<()>;

    /// 记录终态（三终态任一；客户端主动放弃并取消成功也记
    /// `cancelled`——客户端视角不再跟踪）。
    fn record_terminal(&self, task_id: &str, status: TaskStatus) -> std::io::Result<()>;

    /// 当前未终态的任务（重启后续轮询的输入）。顺序 = 创建顺序。
    fn pending_tasks(&self) -> std::io::Result<Vec<TaskJournalEntry>>;
}

/// JSONL 事件（append-only 日志的一行）。
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum JournalEvent {
    Created {
        #[serde(flatten)]
        entry: TaskJournalEntry,
    },
    Terminal {
        task_id: String,
        status: TaskStatus,
        at_ms: u64,
    },
}

/// 事件行数超过该阈值触发压实（重写为「仅未终态任务」）——append-only
/// 日志长期运行无界增长的第 0 道闸。
const COMPACT_AT_EVENTS: usize = 4_096;

/// 单次 IO 失败的重试次数（Windows 上刚写的文件被 Defender/索引器瞬时
/// 持有句柄是常态，与 `nemesis_utils::fsutil` 同纪律）。
const IO_RETRIES: u32 = 3;

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 基于 JSONL 文件的任务日志（每 server 一个文件，append-only 事件流）。
///
/// `created` 与 `terminal` 都是追加一行；`pending_tasks` 回放事件流得到
/// 「有 created 无 terminal」的条目。两个事件追加各自原子（append 模式
/// 单次 write），无需跨进程锁；热重载产生的先后两代 client 各持一份本
/// 类型实例时追加互不覆盖。
pub struct FileTaskJournal {
    path: PathBuf,
}

impl FileTaskJournal {
    /// `dir` 下建 `<sanitize(server)>.jsonl`（目录懒创建，首次追加时建）。
    pub fn new(dir: impl AsRef<Path>, server: &str) -> Self {
        Self {
            path: dir.as_ref().join(format!(
                "{}.jsonl",
                nemesis_utils::sanitize_path_segment(server)
            )),
        }
    }

    /// 日志文件路径（可观测面）。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 回放事件流（文件缺席 = 空日志；脏行跳过并 warn 留痕——不因一行
    /// 损坏丢掉整本日志）。
    fn read_events(&self) -> std::io::Result<Vec<JournalEvent>> {
        let bytes = match nemesis_utils::fsutil::read_file_retry(&self.path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let text = String::from_utf8_lossy(&bytes);
        let mut events = Vec::new();
        let mut bad = 0usize;
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<JournalEvent>(line) {
                Ok(ev) => events.push(ev),
                Err(_) => bad += 1,
            }
        }
        if bad > 0 {
            tracing::warn!(
                journal = %self.path.display(),
                bad_lines = bad,
                "[TaskJournal] 跳过无法解析的日志行"
            );
        }
        Ok(events)
    }

    /// 追加一行（带退避重试）。
    fn append_line(&self, line: &str) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut last_err = None;
        for attempt in 0..IO_RETRIES {
            let outcome = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.path)
                .and_then(|mut f| {
                    use std::io::Write;
                    writeln!(f, "{line}")
                });
            match outcome {
                Ok(()) => return Ok(()),
                Err(e) => {
                    tracing::debug!(
                        journal = %self.path.display(),
                        attempt,
                        error = %e,
                        "[TaskJournal] 追加失败，退避重试"
                    );
                    last_err = Some(e);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(15 * (attempt as u64 + 1)));
        }
        Err(last_err.unwrap_or_else(|| std::io::Error::other("append retry exhausted")))
    }

    /// 事件行数超阈值时压实为「仅未终态任务」：写临时文件 + rename 覆盖。
    /// best-effort——rename 在 Windows 上可能被瞬时句柄挡住，失败只 warn
    /// （终态事件已追加，正确性不受影响，只是日志暂不收缩）。
    fn compact_if_large(&self) -> std::io::Result<()> {
        let events = self.read_events()?;
        if events.len() <= COMPACT_AT_EVENTS {
            return Ok(());
        }
        let pending = replay_pending(events);
        let tmp = self.path.with_extension("jsonl.compact");
        let mut body = String::new();
        for entry in &pending {
            body.push_str(
                &serde_json::to_string(&JournalEvent::Created {
                    entry: entry.clone(),
                })
                .map_err(std::io::Error::other)?,
            );
            body.push('\n');
        }
        std::fs::write(&tmp, body)?;
        match std::fs::rename(&tmp, &self.path) {
            Ok(()) => {
                tracing::debug!(
                    journal = %self.path.display(),
                    pending = pending.len(),
                    "[TaskJournal] 任务日志已压实"
                );
                Ok(())
            }
            Err(e) => {
                tracing::warn!(
                    journal = %self.path.display(),
                    error = %e,
                    "[TaskJournal] 任务日志压实 rename 失败（保持追加态，下次再试）"
                );
                nemesis_utils::fsutil::remove_file_resilient(&tmp);
                Err(e)
            }
        }
    }
}

/// 事件流回放：有 created 无 terminal 的条目。事件流本身就是时序——
/// terminal 抹掉同 id 的未终态条目，其后同 id 的新 created 重新入账
/// （server 复用 taskId 不丢句柄）；未终态期间的重复 created 去重。
fn replay_pending(events: Vec<JournalEvent>) -> Vec<TaskJournalEntry> {
    let mut order: Vec<TaskJournalEntry> = Vec::new();
    for ev in events {
        match ev {
            JournalEvent::Created { entry } => {
                if order.iter().any(|e| e.task_id == entry.task_id) {
                    continue;
                }
                order.push(entry);
            }
            JournalEvent::Terminal { task_id, .. } => {
                order.retain(|e| e.task_id != task_id);
            }
        }
    }
    order
}

impl TaskJournal for FileTaskJournal {
    fn record_created(&self, entry: &TaskJournalEntry) -> std::io::Result<()> {
        let line = serde_json::to_string(&JournalEvent::Created {
            entry: entry.clone(),
        })
        .map_err(std::io::Error::other)?;
        self.append_line(&line)
    }

    fn record_terminal(&self, task_id: &str, status: TaskStatus) -> std::io::Result<()> {
        let line = serde_json::to_string(&JournalEvent::Terminal {
            task_id: task_id.to_string(),
            status,
            at_ms: unix_now_ms(),
        })
        .map_err(std::io::Error::other)?;
        self.append_line(&line)?;
        self.compact_if_large()
    }

    fn pending_tasks(&self) -> std::io::Result<Vec<TaskJournalEntry>> {
        Ok(replay_pending(self.read_events()?))
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests;
