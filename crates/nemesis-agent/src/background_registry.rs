//! （devtool-upgrade）：网关级后台进程注册表 + 四动词工具
//! （start / output / kill / steer，steer 为 2026-11-03 扩展）。
//!
//! 起一个长跑进程拿到句柄，随后分页读输出、随时终止、（可选）经 stdin
//! 活管道中途注入输入。此前唯一的异步形态
//! `exec_async` 是 fire-and-forget——`wait_seconds` 后 `Child` 直接 drop（无
//! kill_on_drop），管道被丢弃导致句柄与输出全部不可回读。
//!
//! 生命周期 = 网关进程：注册表是 gateway 级单例（`SharedResources` 持有），
//! 跨 AgentLoop 重启存活；注册表 Drop 时给所有存活任务发 kill 旗标（监督
//! 任务 ≤200ms 内收尸），`kill_on_drop(true)` 兜底 runtime 关停路径。
//!
//! **不进 [`MOVE_TOOLS`](crate::remote_executor_tool:MOVE_TOOLS)**：executor
//! 分离是 per-call 子进程，一次调用后退出——在子进程里起后台任务，句柄必然
//! 随子进程孤儿化。因此四动词固定在 gateway 进程内跑（与 `exec_async` 同一
//! 决策，见 remote_executor_tool.rs 顶部注记），`exec_worker` 侧不注入注册表
//! （SharedToolConfig.background_registry = None → 工具不注册）。
//!
//! 安全：`background_start` 语义等同 `exec`（起进程）→ 8 层管线按
//! ProcessExec 审查命令本体；`background_output` / `background_kill` 只操作
//! 本注册表内的自有任务（命令已在 start 时过闸，读缓冲/杀自属子进程不构成
//! 新的攻击面）→ 显式映射 `Internal`（LOW）。`background_steer`（
//! 2026-11-03）：向自有任务 stdin 注入文本 = 操控进程行为，风险与起进程
//! 同级 → 显式映射 `ProcessExec`（exec 类审批口径对齐，清单既定项）；steer
//! 文本作为工具入参照常过注入检测层。盲点修复后管线未知名 =
//! CRITICAL fail-closed，不再有「未知名放行」分支可搭（types.rs 表内
//! 显式条目，例外语义保留但不再依赖兜底行为）。
//!
//! stdin 活管道（2026-11-03）：`start(.., steerable=true)` 保留 child
//! stdin（此前恒 `Stdio::null()`），`background_steer` 向其写字节（text +
//! 换行 + flush）。registry 层只管字节——协议帧封装（stream-json /
//! app-server 帧协议）是 delegate_registry 的职责，不在本层重复。缺省
//! steerable=false 零行为变化（读 stdin 的命令照旧即刻 EOF，不会因活管道
//! 挂住）。写入队列 = stdin Mutex 的锁队列（tokio Mutex FIFO）——并发
//! steer 串行落盘不交错撕裂。
//!
//! 输出上限：每任务 [`DEFAULT_MAX_OUTPUT_BYTES`] 字节环形语义——超限丢头部
//! 保尾部，`dropped_bytes` 如实上报（offset 分页坐标按 `produced` 单调计）。
//! gateway 装配形态（`log_dir` 注入）另有**落盘 tee**（2026-11-22）：每任务
//! 输出双写 append-only 镜像文件（完整历史），内存窗口 + 盘上全量分工——
//! 环绕后的早期输出从文件兜（read_file/grep 可达），见 [`TeeFile`]。
//!
//! detach 跨重启存活（2026-12-31）：`start_detached_with_origin` 起的进程
//! stdout/stderr 直写 tee 文件句柄（无管道 = gateway 死后无 EPIPE）、
//! `kill_on_drop(false)`、注册表 Drop / `kill_all` 豁免——进程显式声明
//! 「不随注册表死」。持久化收养记录 `{log_dir}/registry.json`（只 persist
//! detach 任务，默认关零漂移）；gateway 重启后 [`BackgroundProcessRegistry::adopt_persisted`]
//! 按 pid 探活 + 命令行指纹复核收养：输出从镜像文件回灌（`log_offset`
//! 跳文件头保 offset 坐标连续）+ file-tail 泵续读 + 收养监督（无 Child
//! 句柄形态：探活轮询 + 树杀）。急停不豁免（engage 照杀 detach 任务，
//! 急停语义 = 全收）。持久化不含 secrets 掩码池 / 会话锚——收养后
//! secrets 遮蔽与会话盘点面丢失（诚实边界）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Mutex;
use tokio::time::sleep;
use tracing::debug;

use nemesis_path::paths::canonicalize_for_compare;

use crate::context::RequestContext;
use crate::r#loop::Tool;
use crate::loop_tools::{env_slot_schema, parse_env_slot};

/// 注册表默认任务上限（验收：16 上限拒绝）。满员时优先淘汰最旧的
/// **已完成**任务（输出仍可读期间照常挤占——超出 16 就得腾地方），全部
/// 在跑才拒绝新任务。
pub const DEFAULT_MAX_JOBS: usize = 16;

/// 每任务输出缓冲上限（丢头部保尾部）。
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 256 * 1024;

/// `background_output` 单次返回的 chunk 上限（模型友好分页粒度）。
pub const MAX_CHUNK_BYTES: usize = 8 * 1024;

/// 监督任务轮询子进程退出的间隔。
const SUPERVISE_INTERVAL: Duration = Duration::from_millis(200);

/// file-tail 泵单轮读块大小（BUG-20270102-005）：分块排干到 EOF——单轮
/// 内存有界，不再 `read_to_end` 把两轮 poll 之间的输出洪峰一次性装进
/// 临时 Vec（镜像文件设计上不设帽，洪峰可达数百 MB）。
const TAIL_PUMP_READ_CHUNK: usize = 64 * 1024;

/// `background_output wait_secs` 的钳制上限（秒）——工具调用不该长阻塞
/// dispatch（要任务终态就走本参数显式等待，不做 sleep 长轮询）。
pub const MAX_OUTPUT_WAIT_SECS: u64 = 30;

/// 发起会话锚（2026-11-17 会话资源盘点）：`background_start` 时从
/// [`RequestContext`] 捕获的三元组快照，随任务条目落库——
/// [`BackgroundProcessRegistry::list_by_session_snapshot`] 按会话盘点
/// （资源看板 background 类目）的数据面。完成唤醒已于 2026-11-22 摘除
/// （完成推送定性为流程 bug，产品层不该存在；零通知阵营——与 codex /
/// gemini 缺省 / goose 同侧），本结构只服务盘点面。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobOrigin {
    /// 发起通道（"web" 等——出站回复经同通道回投）。
    pub channel: String,
    /// 发起会话的 chat id。
    pub chat_id: String,
    /// 发起会话的 agent session key（round-trip 保会话归属）。
    pub session_key: String,
}

/// `background_kill` 等待子进程退出的上限（超时如实报 still running）。
const KILL_WAIT: Duration = Duration::from_secs(5);

/// 停止阶梯的宽限窗：优雅停（POSIX=进程组 SIGTERM）后等自然退出的
/// 时长。必须小于 [`KILL_WAIT`]（5s）——阶梯 3s 宽限 + 强杀生效（~0.5s）
/// 要落在 kill() 的等待窗内，否则调用方会在升级到强杀之前误报 stubborn。
pub(crate) const STOP_GRACE: Duration = Duration::from_secs(3);

/// 单个后台任务的终态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobStatus {
    /// 进程退出码；信号杀死（Unix）时为 None。
    pub exit_code: Option<i32>,
    /// 退出码 0（或 Windows 等价成功态）。
    pub success: bool,
    /// 是否经 `background_kill` / 注册表兜底路径终止。
    pub killed: bool,
}

impl JobStatus {
    fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "exit_code": self.exit_code,
            "success": self.success,
            "killed": self.killed,
        })
    }
}

/// detach 任务的持久化收养记录（`{log_dir}/registry.json` 单条，2026-12-31）。
/// 只 persist detach 任务（默认关零漂移）——非 detach 任务生命周期 =
/// 注册表进程，盘上无记录。`log_offset` = 镜像文件里**子进程输出起始字节**
/// （TeeFile 头注记长度）——收养回灌从该偏移读，内存 `produced` 坐标与
/// 重启前连续（`background_output` 的 offset 分页跨重启有效）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct PersistedJob {
    pub id: u64,
    pub pid: u32,
    pub cmd: String,
    pub cwd: String,
    pub started_at_unix_ms: u64,
    pub log_path: String,
    pub log_offset: u64,
}

/// `registry.json` envelope（cron store 同款惯例：version + jobs 数组）。
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct PersistedRegistry {
    version: u32,
    jobs: Vec<PersistedJob>,
}

/// 读收养记录：文件缺席 = 空表（首启常态）；解析失败 = 空表 + warn
/// （坏文件不阻断 gateway 启动，下次 persist 变更时整体重写自愈）。
fn persist_load(path: &Path) -> Vec<PersistedJob> {
    let raw = match std::fs::read_to_string(path) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    match serde_json::from_str::<PersistedRegistry>(&raw) {
        Ok(d) if d.version == 1 => d.jobs,
        Ok(_) => {
            tracing::warn!(
                path = %path.display(),
                "[BackgroundRegistry] persist file has unknown version — ignoring"
            );
            Vec::new()
        }
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "[BackgroundRegistry] persist file unreadable — ignoring (rewritten on next change)"
            );
            Vec::new()
        }
    }
}

/// 原子写收养记录全集（空集也写——最后一个 detach 任务死亡后留空清单，
/// 防下一次重启收养幽灵）。
fn persist_store(path: &Path, jobs: &[PersistedJob]) {
    let data = PersistedRegistry {
        version: 1,
        jobs: jobs.to_vec(),
    };
    match serde_json::to_string_pretty(&data) {
        Ok(json) => {
            if let Err(e) =
                nemesis_utils::write_file_atomic(&path.to_string_lossy(), json.as_bytes(), 0o600)
            {
                tracing::warn!(
                    path = %path.display(),
                    error = %e,
                    "[BackgroundRegistry] persist write failed — adopt-on-restart degraded for this change"
                );
            }
        }
        Err(e) => tracing::warn!(error = %e, "[BackgroundRegistry] persist serialize failed"),
    }
}

/// 任务输出缓冲：环形语义（超限丢头部保尾部）+ 单调字节坐标。
///
/// `produced` 是进程累计产出的字节数（永不回退），`dropped` 是头部被丢弃
/// 的字节数。offset 分页坐标基于 `produced` 空间：读 offset 若小于 `dropped`
/// 则自动钳到 `dropped`（数据已丢，调用方从 `dropped_bytes` 得知）。
///
/// `pub(crate)`：delegate_registry（委派三动词）复用同一
/// 环形缓冲语义——delegate 条目是「带 stdin 写口的条目 + 协议抽取」，
/// 缓冲语义必须逐字节一致（offset 坐标跨工具族可迁移）。
#[derive(Debug, Default)]
pub(crate) struct OutputBuffer {
    buf: Vec<u8>,
    produced: u64,
    dropped: u64,
    max: usize,
}

impl OutputBuffer {
    pub(crate) fn new(max: usize) -> Self {
        Self {
            max,
            ..Default::default()
        }
    }

    pub(crate) fn append(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.buf.extend_from_slice(data);
        self.produced += data.len() as u64;
        if self.buf.len() > self.max {
            let excess = self.buf.len() - self.max;
            self.buf.drain(..excess);
            self.dropped += excess as u64;
        }
    }

    /// 累计产出坐标（单调，offset 分页空间的「下一读位置」）。
    pub(crate) fn produced(&self) -> u64 {
        self.produced
    }

    /// 当前缓冲内还持有的字节（produced 空间的 `[dropped, produced)` 段）。
    /// delegate 侧做全缓冲协议抽取（assistant 文本）用。
    pub(crate) fn buf_bytes(&self) -> &[u8] {
        &self.buf
    }

    /// 从 `offset`（produced 空间）读至多 [`MAX_CHUNK_BYTES`] 字节。
    /// 返回 (chunk, 是否发生了头部钳制)。
    pub(crate) fn read_chunk(&self, offset: u64) -> (Vec<u8>, bool) {
        let clamped = offset.max(self.dropped);
        let skipped = offset < self.dropped;
        let start = (clamped - self.dropped).min(self.buf.len() as u64) as usize;
        let end = (start + MAX_CHUNK_BYTES).min(self.buf.len());
        (self.buf[start..end].to_vec(), skipped)
    }

    /// 分页 `next_offset` 单一真相源：钳到保留窗口起点后加本 chunk 实际
    /// 消费字节。`produced()` 不能当 next_offset——`read_chunk` 只返回至
    /// 多 [`MAX_CHUNK_BYTES`] 窗，坐标跳 produced 会让按 next_offset 分页
    /// 的调用方永久跳过中段字节（字节洞）。
    pub(crate) fn next_read_offset(&self, offset: u64, consumed: usize) -> u64 {
        offset.max(self.dropped) + consumed as u64
    }

    /// 收养回灌种子（BUG-20270102-005）：把真实 span 坐标与尾部字节一次
    /// 性装入——终态等价于「无界整读全量 append 后被环形挤掉头部」
    /// （produced=total_span、dropped=total_span-保留量），但零中间大分
    /// 配。`total_span` 是收养回灌段的真实字节数（坐标诚实性：total_bytes
    /// 报真实产量，不因有界回灌缩水）；`tail` 取末尾 ≤max 字节装缓冲。
    pub(crate) fn seed_tail(&mut self, total_span: u64, tail: &[u8]) {
        let keep = (tail.len() as u64).min(total_span).min(self.max as u64) as usize;
        let kept = &tail[tail.len() - keep..];
        self.buf = kept.to_vec();
        self.produced = total_span;
        self.dropped = total_span - keep as u64;
    }
}

/// chunk 尾部的 UTF-8 消费安全长度：[`MAX_CHUNK_BYTES`] 字节窗口可能把
/// 多字节字符劈在窗口边界，尾部不完整序列（`from_utf8` 报 `error_len ==
/// None`）此刻 lossy 转换会渲染成替换符，而它本可与**后续**输出拼成完整
/// 字符。返回「本 chunk 可安全消费的字节数」——截到 `valid_up_to`，剩余
/// 字节留给下一次 `read_chunk`（字节坐标单调，不丢不重）。
/// 中段真非法序列（`error_len == Some`，二进制/非 UTF-8 输出）不截：
/// lossy 诚实降级为替换符，且保证每轮必有推进。
pub(crate) fn utf8_safe_len(chunk: &[u8]) -> usize {
    match std::str::from_utf8(chunk) {
        Ok(_) => chunk.len(),
        // 尾部不完整序列（error_len() == None）：截到 valid_up_to（整段只有
        // 一个不完整序列时 = 0，空消费——等下一轮与后续字节拼齐）。
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        // 中段真非法序列（error_len() == Some）：不截——lossy 诚实降级为
        // 替换符，且保证每轮必有推进（二进制/非 UTF-8 输出不能卡住 tail）。
        _ => chunk.len(),
    }
}

/// 落盘 tee 句柄（2026-11-22 输出落盘）：每任务一个 append-only 镜像文件
/// `{log_dir}/bg_{millis}_{job_id}.log`（job_id 是进程内 AtomicU64 从 1 起
/// **跨重启必撞名**——毫秒前缀防碰撞，对齐 capture_sink `logs/capture/{ts}_`
/// 先例）。
///
/// 语义纪律：
/// - **原始字节直写**（不过 secrets 掩码）：与老 exec 文件捕获 / terminal
///   审计日志（含回显密码 + 文件头注记）同级既有实践；文件头带敏感注记；
///   `read_file` 读出参照常过凭据扫描层（安全 8 层第④层）；
/// - **文件不设帽**：完整历史镜像（内存 256KB 环帽语义不变——「内存窗口 +
///   盘上全量」分工）；失控进程磁盘风险与老 exec 文件捕获形态同级；
/// - **best-effort 写穿**：IO 失败（盘满等）不阻断内存缓冲与 pump——
///   只警告一次，后续静默（失败进程不该淹日志）；
/// - **不删文件**：条目移除 / kill / 注册表 Drop 均不删——盘上日志是档案
///   （gateway 重启杀全部 job 时文件保留已产出内容，本机制的意义所在）。
///   唯一保留面 = 7 天 TTL 清扫（BUG-20261123-005，[`sweep_expired_tee_logs`]：
///   与 uploads / task_result / chat_log spill 同惯例；kill/Drop 语义不变；
///   活跃守卫在册的镜像跳过——见 [`sweep_expired_tee_logs`] 文档）。
pub(crate) struct TeeFile {
    file: std::sync::Mutex<std::fs::File>,
    path: PathBuf,
    warn_once: AtomicBool,
    /// 活跃守卫（BUG-20261126-112）：句柄开着 = 路径在册。TTL 清扫删除前
    /// 检查 [`nemesis_utils::active_files::is_active`]，静默超龄任务（无
    /// 输出 → mtime 停在最后 append）的活跃镜像不被误删——Unix unlink
    /// 不受打开句柄阻挡，Windows sharing-violation 只是平台巧合。守卫随
    /// 本结构体退场（Arc<TeeFile> 最后一个 pump 退出）注销，此后恢复可清扫。
    _active: nemesis_utils::active_files::ActiveFile,
}

impl TeeFile {
    /// 创建镜像文件并写文件头（目录不存在则建）。`job_id` 进文件名，
    /// `cmd`/`cwd` 进头注记（档案自描述）。
    fn create(dir: &Path, job_id: u64, cmd: &str, cwd: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        // pay-as-you-go TTL 清扫（BUG-20261123-005）：每个新任务创建镜像
        // 时顺带清走 7 天前的旧档案——清扫挂创建点保证长驻 gateway 任意
        // 运行时长下目录有界。best-effort，失败不影响本任务镜像创建。
        let swept = sweep_expired_tee_logs(dir, TEE_LOG_RETENTION_DAYS);
        if swept > 0 {
            debug!(
                dir = %dir.display(),
                swept,
                "[BackgroundRegistry] tee log TTL sweep"
            );
        }
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = dir.join(format!("bg_{}_{}.log", millis, job_id));
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        use std::io::Write as _;
        // 文件头注记：原始字节直写可能含敏感信息（terminal 审计同款诚实注记）。
        let _ = writeln!(file, "# NemesisBot background job log (raw output mirror)");
        let _ = writeln!(file, "# job_id={} started_at_unix_ms={}", job_id, millis);
        let _ = writeln!(file, "# command: {}", cmd);
        let _ = writeln!(file, "# cwd: {}", cwd);
        let _ = writeln!(
            file,
            "# 注意：本文件是进程原始输出的逐字节镜像（append-only），可能包含敏感信息（凭据/密钥回显）。"
        );
        let _ = writeln!(file);
        Ok(Self {
            file: std::sync::Mutex::new(file),
            path: path.clone(),
            warn_once: AtomicBool::new(false),
            _active: nemesis_utils::active_files::ActiveFile::acquire(path),
        })
    }

    /// 镜像文件路径。
    fn path(&self) -> &Path {
        &self.path
    }

    /// 克镜像文件的独立 append 句柄（detach 形态专用，2026-12-31）：child
    /// stdout/stderr 各持一份直写（append 模式每次 write 原子追加，双句柄
    /// 同文件字节级交错不撕裂单条 write——与 pump 合流语义一致）。
    fn try_clone_handle(&self) -> std::io::Result<std::fs::File> {
        match self.file.lock() {
            Ok(f) => f.try_clone(),
            Err(_) => Err(std::io::Error::other("tee file mutex poisoned")),
        }
    }

    /// 当前文件字节长度（detach 形态记录 `log_offset` 用——头注记写完后
    /// 调用，得到的值 = 子进程输出在文件中的起始偏移）。
    fn byte_len(&self) -> u64 {
        match self.file.lock() {
            Ok(f) => f.metadata().map(|m| m.len()).unwrap_or(0),
            Err(_) => 0,
        }
    }

    /// 收养守卫重建（detach 收养专用，2026-12-31）：为上一进程留下的镜像
    /// 文件重建 TTL 活跃守卫 + append 句柄载体。本句柄**不写**（子进程经
    /// 继承句柄继续写）——只当守卫与路径的载体（条目 keepalive 持 Arc，
    /// 防 7 天 TTL 清扫误删活任务镜像）。
    fn adopt_guard(path: PathBuf) -> std::io::Result<Self> {
        let file = std::fs::OpenOptions::new().append(true).open(&path)?;
        Ok(Self {
            file: std::sync::Mutex::new(file),
            path: path.clone(),
            warn_once: AtomicBool::new(false),
            _active: nemesis_utils::active_files::ActiveFile::acquire(path),
        })
    }

    /// 追加原始字节（best-effort 写穿：IO 失败警告一次后静默）。
    fn append(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        use std::io::Write as _;
        if let Ok(mut f) = self.file.lock()
            && f.write_all(data).and_then(|_| f.flush()).is_err()
            && !self.warn_once.swap(true, Ordering::Relaxed)
        {
            debug!(
                path = %self.path.display(),
                "[BackgroundRegistry] tee write failed (disk full? io error) — \
                 further tee errors silent for this job"
            );
        }
    }
}

/// Tee 镜像的保留天数（BUG-20261123-005）。7 = 全仓原始输出/暂存族的
/// 既有惯例值（uploads / task_result_store / chat_log spill 同为 7 天
/// TTL）；tee（2026-11-22 新增）此前是唯一零保留的镜像族——长跑任务的
/// stdout 镜像（每任务可达数百 MB）永久累积无人清。0 = 禁用闸（惯例
/// 形态），当前无常量调用方传 0，保留给未来 config 化。
const TEE_LOG_RETENTION_DAYS: u64 = 7;

/// Tee 镜像日志 7 天 TTL 清扫（BUG-20261123-005）。只认 `bg_*.log`
/// 命名（专用目录 + 模式守卫双保险，外来文件不动）；mtime < cutoff
/// 判过期。**活跃保护**（BUG-20261126-112）：删除前查
/// [`nemesis_utils::active_files::is_active`]，守卫在册 = 句柄仍开着
/// （活着但静默的任务——7 天无输出 mtime 照旧过期，append 恒新鲜
/// 的假设只对有输出的任务成立）——跳过不删。Unix unlink 不受打开
/// 句柄阻挡，删了会把后续 append 引进已断链 inode（档案静默丢失 +
/// `log_path` 悬空）；Windows sharing-violation 只是平台巧合不是
/// 保护，注册表守卫才是跨平台单一真相源。句柄退场（任务结束，
/// pump 管道 EOF）后守卫注销，镜像恢复常规 TTL 判定。清扫是家务
/// 不是正确性路径：单文件失败 warn 后继续，目录缺席/不可读 =
/// 无可清扫返回 0。
///
/// **挂载点 = [`TeeFile::create`]（pay-as-you-go）**：每个新后台任务
/// 创建镜像时顺带清扫超龄档案——启动期单点清扫（task_result_store
/// 形态）在长驻 gateway（周级不重启）上不收敛，逐任务清扫保证任意
/// 运行时长下目录都有界。与结构体文档「不删文件」的关系：kill / Drop
/// / 条目移除不删档案的语义不变，TTL 只清**超龄**档案（档案语义 =
/// 可回查，不是永久保留——全仓同惯例）。
fn sweep_expired_tee_logs(dir: &Path, retention_days: u64) -> usize {
    if retention_days == 0 {
        return 0;
    }
    // 受检换算（spill::cleanup_expired 同款纪律）：saturating_mul 封顶
    // 乘积 + checked_sub 防 SystemTime 溢出——巨值 retention 落「什么都不
    // 删」而非 cutoff 回绕成「现在」误删新鲜档案。
    let Some(cutoff) = std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(
        retention_days.saturating_mul(24 * 3600),
    )) else {
        return 0;
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(_) => return 0, // 目录缺席/不可读 = 无可清扫
    };
    let mut deleted = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_tee_log = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with("bg_") && n.ends_with(".log"));
        if !is_tee_log || path.is_dir() {
            continue;
        }
        let expired = path
            .metadata()
            .and_then(|m| m.modified())
            .map(|mt| mt < cutoff)
            .unwrap_or(false);
        if expired {
            // 活跃守卫在册（BUG-20261126-112）= 句柄仍开着：跳过留给
            // 句柄退场后的后续轮次（Unix unlink 不受打开句柄阻挡）。
            if nemesis_utils::active_files::is_active(&path) {
                continue;
            }
            // fsutil 韧性删除（Windows AV/索引器瞬时句柄是常态，裸
            // remove_file 会把家务失败放大成 warn 噪声；重试耗尽仍失败
            // 才返回 false——留给下个任务启动再试）。
            if nemesis_utils::fsutil::remove_file_resilient(&path) {
                deleted += 1;
            }
        }
    }
    deleted
}

/// 注册表中的单个任务条目。
struct JobEntry {
    cmd: String,
    cwd: String,
    started_at: std::time::SystemTime,
    /// stdout+stderr 合流输出（两个 pump task 追加）。
    output: Arc<Mutex<OutputBuffer>>,
    /// tee 文件路径（tee 关 = None）——`background_output` / start 响应
    /// `log_path` 字段来源（模型可发现的「最差读文件」路径）。tee 句柄
    /// 本体不存条目：两个 pump task 持 Arc 克隆写文件，管道 EOF 后随任务
    /// 退场关闭（条目只存路径供响应透出）。
    log_path: Option<PathBuf>,
    /// 终态；None = 还在跑。
    status: Arc<Mutex<Option<JobStatus>>>,
    /// kill 请求旗标（监督任务看到即树杀；注册表 Drop 同步置位）。
    /// pid 由监督任务闭包持有（Drop 路径无法异步树杀，用不上）。
    kill_flag: Arc<AtomicBool>,
    /// stdin 活管道：Some = steerable 启动且未关闭；None = 非可操控
    /// 启动（null stdin）或已关闭。写入队列 = 本 Mutex 的锁队列。
    stdin: Arc<Mutex<Option<tokio::process::ChildStdin>>>,
    /// 是否以 steerable=true 启动（区分「没开过 stdin」与「开过但已断」
    /// 两种 None 形态，steer 拒绝文案诚实分流）。
    steerable: bool,
    /// 本 job 掩码池（vault 计划 P2++，2026-11-11）：background_start 调用
    /// 的 dispatch 注入池（`ctx.secrets`）原样捕获——env 槽注入的凭据真值
    /// （含会话占位符展开值）若被任务输出回显，`output()` 与完成通告两个
    /// 读出面据此就地遮蔽（明文不进 session_log / LLM 上下文）。纯内存态：
    /// JobEntry 不序列化，明文不出进程；空池 = 零成本直通。
    secrets: Arc<Vec<String>>,
    /// 发起会话锚快照（2026-11-17 会话资源盘点）：watcher 闭包持原件之外
    /// 在条目上留一份只读投影，供 `list_by_session` 按会话盘点（资源看板
    /// background 类目）。None = 基线 start() 路径（无会话归属——不进任何
    /// 会话的盘点，delegate 等系统面任务不出现在看板）。
    origin: Option<JobOrigin>,
    /// detach 跨重启存活形态（2026-12-31）：注册表 Drop / `kill_all` 对本
    /// 条目豁免（进程显式声明「不随注册表死」，靠 `registry.json` 收养记录
    /// 在下一次 gateway 启动时收养）。急停不豁免（engage 照置旗）。
    detached: bool,
    /// tee 句柄 keepalive（detach 专用）：子进程直写形态下没有 pump 持
    /// Arc——条目持一份防 ActiveFile 守卫提前退场（7 天 TTL 清扫误删活任务
    /// 镜像——Unix unlink 不受打开句柄阻挡）。非 detach 恒 None（pump 持）。
    _tee_keepalive: Option<Arc<TeeFile>>,
}

impl JobEntry {
    async fn is_running(&self) -> bool {
        self.status.lock().await.is_none()
    }
}

/// 任务行投影的单一真相源（`list()` 与 `list_by_session_snapshot()` 共用
/// ——两读路径字段漂移 = WSAPI 与看板行不一致，抽此处钉死）。`None` 字节
/// 计数（快照遇输出锁忙）序列化为 `null`；`status_json`（终态投影）的
/// 键值平铺进行——exit_code/success/killed 与 [`Self::output`] 的终态
/// 平铺同构。
fn background_job_row(
    id: u64,
    cmd: &str,
    cwd: &str,
    started_at_unix: u64,
    running: bool,
    steerable: bool,
    detached: bool,
    total_bytes: Option<u64>,
    dropped_bytes: Option<u64>,
    status_json: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut row = serde_json::json!({
        "id": id,
        "command": cmd,
        "cwd": cwd,
        "started_at_unix": started_at_unix,
        "running": running,
        "steerable": steerable,
        "detached": detached,
        "total_bytes": total_bytes,
        "dropped_bytes": dropped_bytes,
    });
    if let Some(obj) = status_json.as_ref().and_then(serde_json::Value::as_object) {
        for (k, v) in obj {
            row[k.as_str()] = v.clone();
        }
    }
    row
}

/// `registry.json` 读-改-写串行闸（Arc 共享：death-cleaner 任务的生命周期
/// 独立于注册表——任务死亡时 registry 可能已被 drop，清理器必须还能落盘）。
/// 路径 None = persist 关闭（detach 整体不可用——测试/基线形态）。
/// 单写者语义：registry.json 只由本 gateway 进程写（跨进程无锁，与配置
/// 写入「不做跨进程锁」惯例一致）；进程内并发（death-cleaner 并发收档、
/// 收档与 spawn push 撞窗）经本 Mutex **全程持锁**互斥——锁跨整个
/// load→闭包→store，后写者基于先写者的最新盘面，不会互相复活条目。
#[derive(Debug)]
struct PersistHandle {
    path: parking_lot::Mutex<Option<PathBuf>>,
}

impl PersistHandle {
    fn off() -> Arc<Self> {
        Arc::new(Self {
            path: parking_lot::Mutex::new(None),
        })
    }

    fn mutate<F>(&self, mutate: F)
    where
        F: FnOnce(&mut Vec<PersistedJob>) -> bool,
    {
        // guard 绑定存活到函数尾：锁窗口 = load→闭包→store 全程（只护
        // path clone 的话两个 cleaner 并发 retain 会丢更新——先删条目
        // 被后写快照复活）。persist IO 低频，持锁代价可接受。
        let guard = self.path.lock();
        let Some(path) = guard.clone() else {
            return;
        };
        let mut jobs = persist_load(&path);
        if mutate(&mut jobs) {
            persist_store(&path, &jobs);
        }
    }
}

/// 网关级后台进程注册表。
///
/// 单线程语义由调用方保证（工具调用天然串行穿 dispatch）；内部状态全部
/// `Arc<Mutex<..>>` 共享给监督/pump 任务，注册表本体只存句柄表。
pub struct BackgroundProcessRegistry {
    jobs: Arc<Mutex<HashMap<u64, JobEntry>>>,
    next_id: AtomicU64,
    max_jobs: usize,
    max_output: usize,
    /// 输出落盘目录（2026-11-22 输出落盘 tee）：Some = 每个 job 的输出
    /// chunk 双写 `{log_dir}/bg_{millis}_{job_id}.log` append-only 镜像；
    /// None = tee 关（默认——基线/测试/executor 分离形态零磁盘副作用；
    /// gateway 装配期注入 `<workspace>/logs/background`）。
    log_dir: Option<PathBuf>,
    /// estop 联动（BUG-20261205-004）：急停态挂点——`attach_estop` 注入
    /// gateway / headless run 装配的同一 EstopState，engage 沿对全部在跑
    /// 任务置 kill 旗标（监督任务走既有停止阶梯收尸）。None = 未装配
    /// （测试/子集装配形态，无联动）。
    estop: parking_lot::RwLock<Option<Arc<crate::estop::EstopState>>>,
    /// estop watcher lazy-spawn 一次性守卫（delegate_registry 同款先例）。
    estop_watcher_spawned: AtomicBool,
    /// detach 跨重启存活总闸（2026-12-31，config `tools.background_detach`）：
    /// false = `start_detached_with_origin` 诚实拒绝。默认关（零漂移）。
    detach_enabled: AtomicBool,
    /// 收养记录文件读-改-写串行闸（路径在闸内；death-cleaner 持 Arc 克隆
    /// ——registry drop 后清理器仍能落盘）。
    persist: Arc<PersistHandle>,
}

impl Default for BackgroundProcessRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for BackgroundProcessRegistry {
    fn drop(&mut self) {
        // 同步 best-effort：给所有存活任务置 kill 旗标，监督任务（持全部
        // Arc 克隆、生命周期独立于注册表）≤SUPERVISE_INTERVAL 内收尸。
        // runtime 关停路径由 Child 的 kill_on_drop(true) 兜底。tee 镜像
        // 文件不删——盘上日志是档案（本机制的意义所在）。
        // detach 条目豁免（2026-12-31）：跨重启存活是特性本体——Drop 不置
        // 旗，进程经 registry.json 收养记录在下一次 gateway 启动时被收养。
        if let Ok(jobs) = self.jobs.try_lock() {
            let mut raised = 0usize;
            let mut skipped_detached = 0usize;
            for job in jobs.values() {
                if job.detached {
                    skipped_detached += 1;
                    continue;
                }
                job.kill_flag.store(true, Ordering::Relaxed);
                raised += 1;
            }
            debug!(
                raised,
                skipped_detached,
                "[BackgroundRegistry] dropped — kill flags raised (detached exempt)"
            );
        }
    }
}

impl BackgroundProcessRegistry {
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_JOBS, DEFAULT_MAX_OUTPUT_BYTES)
    }

    /// 测试/定制形态：指定任务数与输出上限（tee 关——零磁盘副作用）。
    pub fn with_limits(max_jobs: usize, max_output: usize) -> Self {
        Self {
            jobs: Arc::new(Mutex::new(HashMap::new())),
            next_id: AtomicU64::new(1),
            max_jobs,
            max_output,
            log_dir: None,
            estop: parking_lot::RwLock::new(None),
            estop_watcher_spawned: AtomicBool::new(false),
            detach_enabled: AtomicBool::new(false),
            persist: PersistHandle::off(),
        }
    }

    /// gateway 装配形态：注入输出落盘目录（tee 开——每任务输出双写
    /// append-only 镜像文件，见 [`TeeFile`]）。
    pub fn with_log_dir(mut self, dir: PathBuf) -> Self {
        self.log_dir = Some(dir);
        self
    }

    /// detach 跨重启存活装配（2026-12-31）：注入收养记录文件路径 + 开关。
    /// gateway 装配点传 `<workspace>/logs/background/registry.json` 与
    /// config `tools.background_detach`；headless/测试不注入 = detach
    /// 诚实拒绝。开关关 = persist 面零动作（已有记录不读不清——保守：
    /// 关闸不等于抹账，用户重开闸后旧记录仍可收养）。
    pub fn with_detach(self, persist_path: PathBuf, enabled: bool) -> Self {
        // 内部可变性（Mutex + Atomic）：接收者绑定无需 mut。
        *self.persist.path.lock() = Some(persist_path);
        self.detach_enabled.store(enabled, Ordering::Relaxed);
        self
    }

    /// estop 联动挂点（BUG-20261205-004）：gateway / headless run 装配期
    /// 注入与本进程 agent loop 同源的 EstopState。触发语义对齐 delegate
    /// registry（engaged = 全部子进程收杀）：engage 沿对全部在跑任务置
    /// kill 旗标，监督任务走既有停止阶梯收尸；release 不动作（旗标已置，
    /// 后续 start 走 dispatch 入口 estop 检查拒绝）。watcher 在首个任务
    /// start / 收编时 lazy spawn（本方法同步、无 runtime 依赖）。
    pub fn attach_estop(&self, estop: Arc<crate::estop::EstopState>) {
        *self.estop.write() = Some(estop);
    }

    /// estop watcher lazy spawn（BUG-20261205-004）：首个任务 start / 收编
    /// 时一次性装配。engage 沿 → 对全部在跑任务置 kill 旗标（收杀归监督
    /// 任务，watcher 只置旗不等待——对齐 [`Self::kill_all`] 的旗标语义，
    /// 不重复其收尸等待循环）。
    fn ensure_estop_watcher(&self) {
        if self.estop_watcher_spawned.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(estop) = self.estop.read().clone() else {
            self.estop_watcher_spawned.store(false, Ordering::Release);
            return;
        };
        let jobs = Arc::clone(&self.jobs);
        // 订阅必须在 spawn 前同步完成（BUG-20261205-004 调试实录）：
        // tokio watch 的 send 撞零订阅者时不更新通道值直接 Err——订阅
        // 放进任务体，首 poll 前的 engage 沿会整体丢失（AtomicBool 已
        // true、watch 值停 false），changed() 永不醒来。先建接收端再
        // spawn，send 必有消费者。
        let mut rx = estop.subscribe();
        tokio::spawn(async move {
            // 接线时序兜底：spawn 时刻已 engaged 也扫一遍（旗标幂等）。
            // 权威面 = AtomicBool：watch 值在零订阅者窗口的 send 会丢沿。
            if estop.is_engaged() {
                let n = raise_kill_flags(&jobs).await;
                if n > 0 {
                    tracing::info!(
                        "[BackgroundRegistry] estop already engaged at watcher spawn: \
                         kill flags raised on {n} running job(s)"
                    );
                }
            }
            while rx.changed().await.is_ok() {
                if *rx.borrow_and_update() {
                    let n = raise_kill_flags(&jobs).await;
                    if n > 0 {
                        tracing::info!(
                            "[BackgroundRegistry] estop engaged: kill flags raised on \
                             {n} running job(s) (supervisors reap via stop ladder)"
                        );
                    }
                }
            }
        });
    }

    /// 当前任务数（含已完成——完成后条目保留至被淘汰/注册表销毁）。
    pub async fn job_count(&self) -> usize {
        self.jobs.lock().await.len()
    }

    /// 全量任务投影（WSAPI `background.list` 消费；按 id 倒序 = 新任务在前）。
    /// 只投影元数据与产出计数，不含输出内容（内容走 [`Self::output`] 按单调
    /// 坐标分页拉）。终态任务把 exit_code/success/killed 平铺进行（与
    /// [`Self::output`] 的终态平铺同构）。
    pub async fn list(&self) -> Vec<serde_json::Value> {
        let jobs = self.jobs.lock().await;
        let mut ids: Vec<u64> = jobs.keys().copied().collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        let mut rows = Vec::with_capacity(ids.len());
        for id in ids {
            let job = &jobs[&id];
            let running = job.is_running().await;
            let buf = job.output.lock().await;
            let status = job.status.lock().await;
            rows.push(background_job_row(
                id,
                &job.cmd,
                &job.cwd,
                job.started_at
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
                running,
                job.steerable,
                job.detached,
                Some(buf.produced),
                Some(buf.dropped),
                status.as_ref().map(|s| s.to_json()),
            ));
        }
        rows
    }

    /// 按发起会话盘点（2026-11-17 会话资源看板 background 类目）：
    /// **同步 try_lock 快照**——`GlobalResourceProvider::collect` 是 sync
    /// 契约，注册表主锁是 tokio Mutex（async），不能 `blocking_lock`（
    /// runtime 内调用会 panic/deadlock）。全部走 `try_lock` 不等待：注册表
    /// 主锁拿不到（起任务/收割窗口）= `Err` 忙，看板该拍 Unavailable、
    /// 下拍自愈；输出锁拿不到（pump 写窗口）= 字节计数 `null`（诚实缺省，
    /// 不是 0）；status 锁拿不到（完成写窗口，微秒级）= running best-effort
    /// 视作仍在跑，下一拍自愈。try_lock 零等待 = 本方法与任何持锁任务
    /// 结构性无死锁。
    ///
    /// 只返回 `origin.session_key` 精确匹配的条目，行形状与 [`Self::list`]
    /// 一致（[`background_job_row`] 单一真相源）。基线 `start()` 路径
    /// （origin=None，delegate 等系统面任务）不进任何会话的盘点——无归属
    /// 即不归属，诚实口径。
    pub fn list_by_session_snapshot(
        &self,
        session_key: &str,
    ) -> Result<Vec<serde_json::Value>, &'static str> {
        let Ok(jobs) = self.jobs.try_lock() else {
            return Err("后台进程注册表忙，请稍后刷新");
        };
        let mut ids: Vec<u64> = jobs
            .iter()
            .filter(|(_, j)| j.origin.as_ref().map(|o| o.session_key.as_str()) == Some(session_key))
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        let mut rows = Vec::with_capacity(ids.len());
        for id in ids {
            let job = &jobs[&id];
            // running 判据与 is_running 同源：status 槽 None = 仍在跑。
            let status_guard = job.status.try_lock().ok();
            let running = status_guard.as_ref().map(|s| s.is_none()).unwrap_or(true);
            let status_json = status_guard
                .as_ref()
                .and_then(|s| s.as_ref())
                .map(|st| st.to_json());
            let (total_bytes, dropped_bytes) = match job.output.try_lock() {
                Ok(buf) => (Some(buf.produced), Some(buf.dropped)),
                Err(_) => (None, None),
            };
            rows.push(background_job_row(
                id,
                &job.cmd,
                &job.cwd,
                job.started_at
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
                running,
                job.steerable,
                job.detached,
                total_bytes,
                dropped_bytes,
                status_json,
            ));
        }
        Ok(rows)
    }

    /// 起一个后台任务。`command` 经平台 shell 解释（cmd /C 或 sh -c）。
    /// `steerable=false` → stdin 恒 null（旧行为，读 stdin 的命令即刻 EOF）；
    /// `steerable=true` → stdin 活管道（[`Self::steer`] 可注入，任务不读
    /// stdin 也无害——管道缓冲写满前子进程照常跑）。
    pub async fn start(
        &self,
        command: &str,
        cwd: &str,
        steerable: bool,
    ) -> Result<serde_json::Value, String> {
        self.start_inner(
            command,
            cwd,
            steerable,
            None,
            Arc::new(Vec::new()),
            None,
            false,
        )
        .await
    }

    /// [`Self::start`] 的 env 槽形态（vault 计划方案 A，2026-11-11）：
    /// `env` = 显式环境变量（`background_start` 工具解析传入；值已由
    /// dispatch 注入层把 `vault:` 别名改写为真值）。`start()` 原签名保留
    /// ——基线注册（delegate_registry）与既有测试零改动。
    /// `secrets`（vault 计划 P2++，2026-11-11）：本调用 dispatch 注入池
    /// （`ctx.secrets` 原样捕获）——存进 JobEntry，供 output()/完成通告
    /// 两个读出面遮蔽任务回显的真值；空池 = 零成本直通。
    ///
    /// `origin`（2026-11-19 会话资源看板 G1 定性修复）：发起会话锚随
    /// 条目落库——此前 `start_with_origin` 只把 origin 传给完成唤醒
    /// watcher，条目上恒 `origin: None`，`list_by_session_snapshot` 按
    /// 会话盘点永远空（资源看板 background 类目对任何会话都 total=0，
    /// 直起的后台进程在面板不可见；实录 probe-g9：job_id=1/2 在跑、
    /// 面板双零）。修 = origin 下穿进 start_inner，条目出生即带锚；
    /// None（基线 `start()` 路径）行为不变。
    async fn start_inner(
        &self,
        command: &str,
        cwd: &str,
        steerable: bool,
        env: Option<&[(String, String)]>,
        secrets: Arc<Vec<String>>,
        origin: Option<JobOrigin>,
        detach: bool,
    ) -> Result<serde_json::Value, String> {
        // detach 闸（2026-12-31）：总闸关 / persist 路径缺席 / log_dir 缺席
        // 各自诚实拒绝——detach 的输出面是收养回灌的真相源（tee 文件），三
        // 者缺一不可。置于满员淘汰之前（不为一个将被拒绝的请求腾位置）。
        if detach {
            if !self.detach_enabled.load(Ordering::Relaxed) {
                return Err("background detach is not enabled — set \
                     \"tools\": { \"background_detach\": true } in config.json to \
                     allow jobs that survive gateway restarts"
                    .to_string());
            }
            if self.persist.path.lock().is_none() {
                return Err(
                    "background detach unavailable: this registry has no persist \
                     path (detach requires the gateway assembly)"
                        .to_string(),
                );
            }
            if self.log_dir.is_none() {
                return Err(
                    "background detach unavailable: no log dir injected (the child \
                     writes stdout/stderr to a log file directly, no pipes)"
                        .to_string(),
                );
            }
        }
        // detach 恒不可 steer：新 gateway 进程拿不到旧 stdin 句柄，活管道
        // 语义跨重启不成立（工具 schema 注记诚实）。
        let steerable = steerable && !detach;

        // 满员处理：先淘汰最旧的已完成任务；全在跑才拒绝。
        {
            let mut jobs = self.jobs.lock().await;
            if jobs.len() >= self.max_jobs {
                let oldest_finished = jobs
                    .iter()
                    .filter(|(_, j)| j.status.try_lock().map(|s| s.is_some()).unwrap_or(false))
                    .map(|(id, _)| *id)
                    .min();
                match oldest_finished {
                    Some(id) => {
                        jobs.remove(&id);
                        debug!(evicted = id, "[BackgroundRegistry] evicted finished job");
                    }
                    None => {
                        return Err(format!(
                            "background job limit reached ({} running); \
                             kill one with background_kill first",
                            self.max_jobs
                        ));
                    }
                }
            }
        }

        // job_id 先于 spawn 分配：detach 形态 tee 文件名需要在 spawn 前就位
        // （bg_{millis}_{id}.log——child 直写句柄在 spawn 时传入）。spawn 失败
        // 路径不回收（id 序列出现空洞）——id 是不透明句柄，无害。
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);

        // detach 形态 tee 预建（头注记 + TTL 簿记 + log_offset 坐标），child
        // stdout/stderr 各克隆一份 append 句柄直写——无管道 = gateway 死后
        // 无 EPIPE/SIGPIPE，进程可跨重启存活。tee 建失败 = 诚实 Err（非
        // detach 形态的「降级内存缓冲」在这里不成立：tee 文件是收养回灌的
        // 真相源，缺席 = 重启后输出全丢，不可接受）。
        let mut detach_stdio: Option<(std::fs::File, std::fs::File)> = None;
        let mut detach_keepalive: Option<Arc<TeeFile>> = None;
        let mut detach_log_offset = 0u64;
        let mut log_path: Option<PathBuf> = None;
        if detach {
            let dir = self.log_dir.as_ref().expect("detach gate verified log_dir");
            match TeeFile::create(dir, id, command, cwd) {
                Ok(t) => {
                    let out = t
                        .try_clone_handle()
                        .map_err(|e| format!("background detach: clone stdout handle: {e}"))?;
                    let err = t
                        .try_clone_handle()
                        .map_err(|e| format!("background detach: clone stderr handle: {e}"))?;
                    detach_log_offset = t.byte_len();
                    log_path = Some(t.path().to_path_buf());
                    detach_keepalive = Some(Arc::new(t));
                    detach_stdio = Some((out, err));
                }
                Err(e) => {
                    return Err(format!(
                        "background detach requires the tee log file (the child \
                         writes to it directly and adoption backfills from it): \
                         create failed: {e}"
                    ));
                }
            }
        }

        let mut child = {
            let mut c = build_platform_shell(command);
            c.current_dir(cwd)
                // 显式 env 槽在 sanitize 之后追加（build_platform_shell 内置
                // sanitize——声明意图语义，同 exec 工具族）。
                .envs(env.iter().flat_map(|pairs| pairs.iter().cloned()));
            match detach_stdio {
                Some((out, err)) => {
                    // detach：stdin 恒 null（不可 steer）；句柄直写；
                    // kill_on_drop(false)——Child 句柄丢弃不点火强杀，跨重启
                    // 存活由本特性本体保证（注册表 Drop / kill_all 豁免，
                    // 急停例外照收）。
                    c.stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::from(out))
                        .stderr(std::process::Stdio::from(err))
                        .kill_on_drop(false);
                }
                None => {
                    c.stdin(if steerable {
                        // 活管道——保留写半端供 background_steer 注入。
                        std::process::Stdio::piped()
                    } else {
                        std::process::Stdio::null()
                    })
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    // 任务条目/监督任务都销毁时强杀子进程——孤儿进程兜底。
                    .kill_on_drop(true);
                }
            }
            c.spawn()
                .map_err(|e| format!("Failed to start background command: {}", e))?
        };
        let pid = child.id();

        let output = Arc::new(Mutex::new(OutputBuffer::new(self.max_output)));
        let status: Arc<Mutex<Option<JobStatus>>> = Arc::new(Mutex::new(None));
        let kill_flag = Arc::new(AtomicBool::new(false));
        let stdin = Arc::new(Mutex::new(if steerable {
            child.stdin.take()
        } else {
            None
        }));

        // 输出落盘 tee（2026-11-22）：log_dir 注入形态创建 append-only 镜像
        // 文件；创建失败诚实降级 = 无 tee（内存缓冲语义不变，warn 一次）。
        // detach 形态已在 spawn 前预建（keepalive 挂条目防 ActiveFile 守卫
        // 提前退场）——本块只服务非 detach 路径。
        let tee = if detach {
            detach_keepalive
        } else {
            match self.log_dir.as_ref() {
                Some(dir) => match TeeFile::create(dir, id, command, cwd) {
                    Ok(t) => {
                        log_path = Some(t.path().to_path_buf());
                        Some(Arc::new(t))
                    }
                    Err(e) => {
                        tracing::warn!(
                            job = id,
                            error = %e,
                            "[BackgroundRegistry] tee file create failed — output stays memory-only"
                        );
                        None
                    }
                },
                None => None,
            }
        };

        // 同 exec 的管道必须由独立任务并发排干——否则长输出
        // 写满 ~64KB 管道缓冲会把子进程卡死在 write 上。stdout/stderr 合流
        // 追加进同一缓冲（保持产出顺序交错，与终端观感一致）；tee 在场时
        // 双写落盘（append-only 完整镜像）。JoinHandle 直接丢弃——任务随
        // 管道 EOF 自行退出。detach 形态 stdout/stderr 是 None（句柄直写）
        // → spawn_pump 空管道直返（无泵、无双写——child 本身就是写者）。
        spawn_pump(child.stdout.take(), output.clone(), tee.clone());
        spawn_pump(child.stderr.take(), output.clone(), tee.clone());

        // 监督任务：轮询 try_wait（微秒级持锁）→ 记录终态；见 kill 旗标先
        // 树杀。不持锁跨 await，background_output 的读路径永不被阻塞。
        // detach 形态照用（Child 句柄在册、kill_on_drop(false) 不影响
        // try_wait/停止阶梯；kill 旗标由 kill()/estop 置，Drop 豁免）。
        let child = Arc::new(Mutex::new(child));
        // estop 联动 watcher lazy spawn（BUG-20261205-004）：首个任务
        // start 时一次性装配（守卫幂等；未 attach = no-op）。
        self.ensure_estop_watcher();
        tokio::spawn(supervise(
            pid.expect("freshly spawned child always has a pid"),
            child,
            status.clone(),
            kill_flag.clone(),
        ));

        // payload 用落盘路径的显示串（log_path 本体随 JobEntry 入册）。
        let log_path_display = log_path.as_ref().map(|p| p.to_string_lossy().to_string());

        let started_now = std::time::SystemTime::now();
        self.jobs.lock().await.insert(
            id,
            JobEntry {
                cmd: command.to_string(),
                cwd: cwd.to_string(),
                started_at: started_now,
                output: output.clone(),
                status: status.clone(),
                log_path,
                kill_flag,
                stdin,
                steerable,
                secrets,
                origin,
                detached: detach,
                _tee_keepalive: if detach { tee } else { None },
            },
        );
        debug!(
            job = id,
            pid = pid.map(|p| p as u64),
            steerable,
            detach,
            "[BackgroundRegistry] started"
        );

        // detach persist（2026-12-31）：spawn 成功 + 入册后写收养记录（只
        // persist detach 任务——默认关零漂移）。写入失败的 warn 在
        // persist_store 内部——降级 = 本次任务重启后不被收养（诚实边界）。
        if detach {
            let rec = PersistedJob {
                id,
                pid: pid.expect("freshly spawned child always has a pid"),
                cmd: command.to_string(),
                cwd: cwd.to_string(),
                started_at_unix_ms: started_now
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0),
                log_path: log_path_display.clone().unwrap_or_default(),
                log_offset: detach_log_offset,
            };
            self.persist.mutate(|jobs| {
                jobs.push(rec);
                true
            });
            // 死亡收档：任务到达终态即从 registry.json 移除该条（盘上不再
            // 有活进程记录；重启后不会收养已死进程）。清理器持 persist Arc
            // 克隆——registry drop 后仍能落盘。
            let status_c = Arc::clone(&status);
            let persist = Arc::clone(&self.persist);
            tokio::spawn(async move {
                loop {
                    if status_c.lock().await.is_some() {
                        break;
                    }
                    sleep(SUPERVISE_INTERVAL).await;
                }
                persist.mutate(|jobs| {
                    let before = jobs.len();
                    jobs.retain(|j| j.id != id);
                    before != jobs.len()
                });
            });
        }

        let mut note = "poll background_output with job_id (+offset) to read output; \
                         background_kill to stop"
            .to_string();
        if steerable {
            note.push_str("; background_steer to inject input via stdin");
        }

        let mut payload = serde_json::json!({
            "job_id": id,
            "pid": pid,
            "command": command,
            "cwd": cwd,
            "running": true,
            "steerable": steerable,
            "note": note,
        });
        // 落盘 tee 在场时透出镜像文件路径（模型可发现的「最差读文件」面
        // ——内存环形窗口环绕后，早期输出从文件兜）。
        if let Some(p) = log_path_display {
            payload["log_path"] = serde_json::json!(p);
        }
        if detach {
            payload["detached"] = serde_json::json!(true);
            payload["note"] = serde_json::json!(
                "detached job: survives gateway restarts (adopted by the next \
                 gateway start); steering unavailable; full output in log_path"
            );
        }
        Ok(payload)
    }

    /// 分页读任务输出。`offset` 是 produced 字节空间坐标（上一轮返回的
    /// `next_offset`）。任务不存在（从未有/已被淘汰）→ Err。
    pub async fn output(&self, id: u64, offset: u64) -> Result<serde_json::Value, String> {
        let jobs = self.jobs.lock().await;
        let job = jobs.get(&id).ok_or_else(|| {
            format!(
                "background_output: no such job_id {} (never started, \
                                    already killed-and-evicted, or evicted to make room)",
                id
            )
        })?;
        let running = job.is_running().await;
        let buf = job.output.lock().await;
        let (mut chunk, skipped) = buf.read_chunk(offset);
        // BUG-20261108-027：运行中把尾部不完整 UTF-8 序列截到字符边界——
        // MAX_CHUNK_BYTES 字节窗口劈开多字节字符时，lossy 转换会把「本可
        // 与后续输出拼完整」的尾巴渲染成替换符（CJK 输出高频命中）。截掉
        // 的字节留在缓冲区由下一轮 offset 重读拼接（next_offset 只推进
        // 已消费字节，坐标单调不丢不重）。终态不截：没有后续输出可拼接，
        // 且「追平即停」的轮询语义要求终态推进到底（next_offset ==
        // total_bytes），未完成序列按既有语义诚实渲染替换符。
        if running {
            let safe = utf8_safe_len(&chunk);
            chunk.truncate(safe);
        }
        // vault 计划 P2++（2026-11-11）：分页读出过本 job 掩码池——env 槽
        // 真值被任务回显时不随工具结果落 session_log / 进 LLM 上下文。
        // next_offset 仍按原始字节坐标推进（掩码改写长度不回写坐标）；
        // 凭据恰被分页边界切开的极端时序尽力而为（同实时尾窗滑窗边界，
        // 权威面 = 无回显即无暴露）。
        let chunk_text = {
            // 解码走单一真相源（BUG-20261115-034）：cmd /C 后台任务的无控制台
            // 管道输出按 OEM 码页产出，lossy UTF-8 会打成 U+FFFD。CJK 码页
            // 机器上 GBK 等 8 位编码文本就地恢复。已知边界（诚实降级）：
            // 码页多字节序列恰在 MAX_CHUNK_BYTES 窗口边界劈开时两半皆损
            // （无增量码页解码；utf8_safe_len 只护 UTF-8 尾，对非 UTF-8
            // 字节不截）——UTF-8 输出（绝大多数后台任务）边界安全不变。
            let raw = nemesis_utils::child_decode::decode_child_output(&chunk);
            if job.secrets.is_empty() {
                raw
            } else {
                crate::r#loop::session_secrets::mask_secrets_in_result(&raw, job.secrets.as_ref())
            }
        };
        let mut payload = serde_json::json!({
            "job_id": id,
            "running": running,
            "command": job.cmd,
            "cwd": job.cwd,
            // steerable 随 output 面透出：UI 详情态据此决定是否渲染 stdin
            // 注入框（与 start()/list() 同源，不另设查询命令）。
            "steerable": job.steerable,
            // detach 形态透出（2026-12-31）：重启收养的任务照常四动词，
            // 但 steer 恒拒（无 stdin）——消费方据本字段诚实分流。
            "detached": job.detached,
            "started_at_unix": job
                .started_at
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            "total_bytes": buf.produced,
            "dropped_bytes": buf.dropped,
            "offset": offset,
            "next_offset": buf.next_read_offset(offset, chunk.len()),
            "chunk": chunk_text,
        });
        // 落盘 tee 在场时透出完整历史镜像路径（2026-11-22 输出落盘）：内存
        // 环形窗口环绕后早期输出从文件兜（read_file/grep 可达）——模型可
        // 发现的「最差读文件」路径。
        if let Some(p) = &job.log_path {
            payload["log_path"] = serde_json::json!(p.to_string_lossy());
        }
        if skipped {
            payload["note"] = serde_json::json!(
                "requested offset precedes the retained window (head dropped by the \
                 output cap); chunk starts at the oldest retained byte"
            );
        }
        // 终态平铺进响应（exit_code/success/killed 与 kill() 返回同构）。
        let flat = if !running {
            let status = job.status.lock().await;
            status.as_ref().map(|s| s.to_json())
        } else {
            None
        };
        if let Some(obj) = flat.as_ref().and_then(|j| j.as_object()) {
            for (k, v) in obj {
                payload[k.as_str()] = v.clone();
            }
        }
        Ok(payload)
    }

    /// 起一个带发起会话锚的后台任务（origin 盘点面形态）。
    ///
    /// 与 [`Self::start`] 同一装配路径（`start()` 原样保留、不签名变更——
    /// 基线注册与既有测试继续走它）；origin 在场时随条目落库，供
    /// [`Self::list_by_session_snapshot`] 按会话盘点（资源看板 background
    /// 类目）。`origin = None` → 行为与 `start()` 完全一致。
    ///
    /// **完成唤醒已摘除（2026-11-22 拍板）**：完成推送定性为流程 bug——
    /// 后台化的产品语义就是「去干活、不用告诉我」，要结果由 agent 自己
    /// 选（轮询 `background_output` / `wait_secs` 显式等待）。原 notify
    /// 参数随本体一并退场（「给错误功能加开关」不再有存在意义）。
    ///
    /// `env`（vault 计划方案 A，2026-11-11）：显式环境变量槽（同
    /// [`Self::start_inner`]；工具 execute 解析传入，None = 零行为变化）。
    /// `secrets`（vault 计划 P2++，2026-11-11）：本调用 dispatch 注入池
    /// （`ctx.secrets` 原样捕获）——随 JobEntry 存档，`output()` 读出面
    /// 据此遮蔽回显真值。
    pub async fn start_with_origin(
        &self,
        command: &str,
        cwd: &str,
        steerable: bool,
        origin: Option<JobOrigin>,
        env: Option<&[(String, String)]>,
        secrets: Arc<Vec<String>>,
    ) -> Result<serde_json::Value, String> {
        self.start_inner(command, cwd, steerable, env, secrets, origin, false)
            .await
    }

    /// detach 形态起点（2026-12-31 跨重启存活）：spawn 时 stdout/stderr 直
    /// 写 tee 文件（无管道），注册表 Drop / kill_all 均豁免，条目写进
    /// `{log_dir}/registry.json` 供下次 gateway 启动收养。`steerable` 恒
    /// false（新进程拿不到旧 stdin 句柄）。前提：gateway 装配已
    /// [`Self::with_detach`] 且 config 总闸开——否则诚实 Err。
    pub async fn start_detached_with_origin(
        &self,
        command: &str,
        cwd: &str,
        origin: Option<JobOrigin>,
        env: Option<&[(String, String)]>,
        secrets: Arc<Vec<String>>,
    ) -> Result<serde_json::Value, String> {
        self.start_inner(command, cwd, false, env, secrets, origin, true)
            .await
    }

    /// exec 超时收编（2026-11-16 B43：exec 超时自动后台化）。
    ///
    /// 把一个**已 spawn、超时未退**的前台 exec 子进程原样收进注册表——
    /// 不杀，进程继续跑；四动词（output / kill / steer 诚实拒绝）照常
    /// 生效。调用方（ExecTool 超时臂）在收编前已把 stdout/stderr
    /// 排水切换为经 `stdout_rx` / `stderr_rx` 通道实时转发；
    /// `seed_output` = 超时前已累积的输出快照（先入缓冲与 tee 镜像，
    /// 保住超时前的可见性——环形 cap 照常裁头、`dropped_bytes` 如实）。
    /// 通道关闭 = 管道 EOF。
    ///
    /// 与 [`Self::start`] 的差异：不 spawn 子进程（child 由调用方移交，
    /// 含其 `kill_on_drop(true)` 兜底——条目被淘汰 / 注册表 Drop 时随
    /// Child drop 收杀，与 start 路径同语义）；stdin 恒 None（exec 以
    /// null stdin spawn，`steer` 走诚实拒绝文案）；pid 由调用方在 spawn
    /// 后即捕获传入（超时时刻 `child.id()` 可能已 None——进程已退未收尸
    /// 的窗口）。收编失败（满员全在跑 / pid 缺席）时 Err 返回，child 随
    /// 失败路径 drop（kill_on_drop 收杀兜底），调用方回落树杀旧路径。
    ///
    /// tee（2026-11-22 输出落盘）：log_dir 注入形态下，收编即建镜像文件
    /// ——seed（超时前输出）先行落盘，后续转发 chunk 双写（收编时刻起
    /// 落盘 = 已知历史的完整镜像）。
    #[allow(clippy::too_many_arguments)]
    pub async fn adopt_exec(
        &self,
        command: &str,
        cwd: &str,
        child: tokio::process::Child,
        pid: Option<u32>,
        seed_output: Vec<u8>,
        stdout_rx: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
        stderr_rx: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
        origin: Option<JobOrigin>,
        secrets: Arc<Vec<String>>,
    ) -> Result<serde_json::Value, String> {
        let Some(pid) = pid else {
            return Err("child pid unavailable (already reaped?)".to_string());
        };
        // 满员处理：与 start_inner 同款——先淘汰最旧的已完成任务；全在
        // 跑才拒绝（收编是尽力而为，拒绝即回落树杀）。
        {
            let mut jobs = self.jobs.lock().await;
            if jobs.len() >= self.max_jobs {
                let oldest_finished = jobs
                    .iter()
                    .filter(|(_, j)| j.status.try_lock().map(|s| s.is_some()).unwrap_or(false))
                    .map(|(id, _)| *id)
                    .min();
                match oldest_finished {
                    Some(id) => {
                        jobs.remove(&id);
                        debug!(
                            evicted = id,
                            "[BackgroundRegistry] evicted finished job (adopt)"
                        );
                    }
                    None => {
                        return Err(format!(
                            "background job limit reached ({} running); \
                             kill one with background_kill first",
                            self.max_jobs
                        ));
                    }
                }
            }
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let output = Arc::new(Mutex::new(OutputBuffer::new(self.max_output)));
        // 超时前快照先入缓冲（保住超时前的输出可见性）。
        output.lock().await.append(&seed_output);
        let status: Arc<Mutex<Option<JobStatus>>> = Arc::new(Mutex::new(None));
        let kill_flag = Arc::new(AtomicBool::new(false));

        // tee（2026-11-22）：收编即建镜像文件；创建失败诚实降级 = 无 tee。
        let (tee, log_path) = match self.log_dir.as_ref() {
            Some(dir) => match TeeFile::create(dir, id, command, cwd) {
                Ok(t) => {
                    t.append(&seed_output);
                    let p = t.path().to_path_buf();
                    (Some(Arc::new(t)), Some(p))
                }
                Err(e) => {
                    tracing::warn!(
                        job = id,
                        error = %e,
                        "[BackgroundRegistry] tee file create failed (adopt) — output stays memory-only"
                    );
                    (None, None)
                }
            },
            None => (None, None),
        };

        // 转发泵：调用方排水任务经通道送 chunk（stdout/stderr 合流追加，
        // 与 start 路径的 pump 语义一致；tee 在场时双写落盘）。JoinHandle
        // 直接丢弃——任务随通道关闭（双管道 EOF）自行退出。
        tokio::spawn(pump_forward(stdout_rx, output.clone(), tee.clone()));
        tokio::spawn(pump_forward(stderr_rx, output.clone(), tee.clone()));

        let child = Arc::new(Mutex::new(child));
        // estop 联动 watcher lazy spawn（BUG-20261205-004）：收编路径同
        // start（守卫幂等；未 attach = no-op）。
        self.ensure_estop_watcher();
        tokio::spawn(supervise(pid, child, status.clone(), kill_flag.clone()));

        // payload 用落盘路径的显示串（log_path 本体随 JobEntry 入册）。
        let log_path_display = log_path.as_ref().map(|p| p.to_string_lossy().to_string());

        self.jobs.lock().await.insert(
            id,
            JobEntry {
                cmd: command.to_string(),
                cwd: cwd.to_string(),
                started_at: std::time::SystemTime::now(),
                output,
                status,
                log_path,
                kill_flag,
                stdin: Arc::new(Mutex::new(None)),
                steerable: false,
                secrets: Arc::clone(&secrets),
                origin,
                detached: false,
                _tee_keepalive: None,
            },
        );
        debug!(
            job = id,
            pid,
            adopted = true,
            "[BackgroundRegistry] adopted timed-out exec"
        );

        let note = "timed-out exec adopted into the background registry; it is still \
                    running — read output with background_output (wait_secs blocks for \
                    the exit code), stop with background_kill";
        let mut payload = serde_json::json!({
            "job_id": id,
            "pid": pid,
            "command": command,
            "cwd": cwd,
            "running": true,
            "steerable": false,
            "adopted": true,
            "note": note,
        });
        if let Some(p) = log_path_display {
            payload["log_path"] = serde_json::json!(p);
        }
        Ok(payload)
    }

    /// 分页读任务输出，可选阻塞等待任务退出（2026-11-08）。`wait_secs = 0`
    /// → 行为与 [`Self::output`] 逐字节一致（即取即返）；>0 → 每
    /// [`SUPERVISE_INTERVAL`] 复查一次任务状态，等**退出**（不是等新输出
    /// ——退出才是模型要的状态翻转信号，见 PLAN 决策记录）或超窗，返回
    /// 停止等待时刻的 output payload（含期间到达的新字节与终态平铺）。
    /// 上限 [`MAX_OUTPUT_WAIT_SECS`]（30s）——工具调用不该长阻塞 dispatch。
    pub async fn output_with_wait(
        &self,
        id: u64,
        offset: u64,
        wait_secs: u64,
    ) -> Result<serde_json::Value, String> {
        let clamped = wait_secs.min(MAX_OUTPUT_WAIT_SECS);
        if clamped == 0 {
            return self.output(id, offset).await;
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(clamped);
        loop {
            let payload = self.output(id, offset).await?;
            let running = payload
                .get("running")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !running || tokio::time::Instant::now() >= deadline {
                return Ok(payload);
            }
            sleep(SUPERVISE_INTERVAL).await;
        }
    }

    /// 终止任务：置旗标（监督任务 ≤[`SUPERVISE_INTERVAL`] 内树杀），随后
    /// 等终态（≤[`KILL_WAIT`]）。已完成的任务照常返回其终态（幂等，不报
    /// 错）。
    pub async fn kill(&self, id: u64) -> Result<serde_json::Value, String> {
        let kill_flag = {
            let jobs = self.jobs.lock().await;
            let job = jobs
                .get(&id)
                .ok_or_else(|| format!("background_kill: no such job_id {}", id))?;
            job.kill_flag.clone()
        };
        kill_flag.store(true, Ordering::Relaxed);

        // 等监督任务记录终态（它持有 Child 锁做 start_kill；这里只等
        // status 槽，无锁竞争）。已在 kill 前 natural-exit 的也会落到这里。
        let deadline = tokio::time::Instant::now() + KILL_WAIT;
        loop {
            {
                let jobs = self.jobs.lock().await;
                if let Some(job) = jobs.get(&id) {
                    let status = job.status.lock().await;
                    if let Some(s) = status.as_ref() {
                        let mut payload = s.to_json();
                        payload["job_id"] = serde_json::json!(id);
                        return Ok(payload);
                    }
                } else {
                    return Err(format!(
                        "background_kill: job {} vanished while killing (registry evicted it)",
                        id
                    ));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(format!(
                    "background_kill: kill signal sent to job {} but it has not exited \
                     within {}s (stubborn process; it WILL be reaped by the supervisor)",
                    id,
                    KILL_WAIT.as_secs()
                ));
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    /// steer：向运行中任务的 stdin 写入 `text`（字节级
    /// ——registry 层不做协议帧封装；text 后补换行 + flush，行协议 CLI 直读）。
    /// 并发 steer 经 stdin Mutex 的锁队列串行落盘，不交错撕裂。
    ///
    /// 诚实拒绝面：任务不存在 / 已结束 / 非 steerable 启动（stdin 从未开）
    /// / stdin 已断（进程死了写半端随之收走）——各自独立文案。
    pub async fn steer(&self, id: u64, text: &str) -> Result<serde_json::Value, String> {
        let (stdin, steerable, running) = {
            let jobs = self.jobs.lock().await;
            let job = jobs
                .get(&id)
                .ok_or_else(|| format!("background_steer: no such job_id {}", id))?;
            let running = job.is_running().await;
            (Arc::clone(&job.stdin), job.steerable, running)
        };
        if !running {
            return Err(format!("background_steer: job {} is not running", id));
        }
        if !steerable {
            return Err(format!(
                "background_steer: job {} was started without steerable=true \
                 (stdin is closed; restart with steerable=true to steer)",
                id
            ));
        }
        {
            use tokio::io::AsyncWriteExt;
            let mut guard = stdin.lock().await;
            let Some(s) = guard.as_mut() else {
                return Err(format!(
                    "background_steer: job {} stdin is closed (process exited?)",
                    id
                ));
            };
            s.write_all(text.as_bytes())
                .await
                .map_err(|e| format!("failed to write to job {} stdin: {}", id, e))?;
            s.write_all(b"\n")
                .await
                .map_err(|e| format!("failed to write to job {} stdin: {}", id, e))?;
            s.flush()
                .await
                .map_err(|e| format!("failed to flush job {} stdin: {}", id, e))?;
        }
        Ok(serde_json::json!({
            "job_id": id,
            "running": true,
            "note": "text delivered to the job's stdin (read its reaction via background_output)",
        }))
    }

    /// 用户面移除单个任务条目（Dashboard「清除」；仅终态行——运行中诚实
    /// 拒绝并指引先 kill）。移除后 agent 工具通道再读 output 报 no such
    /// job_id（前端 tail 的「输出已过期」态兜住）。返回移除确认。
    pub async fn remove(&self, id: u64) -> Result<serde_json::Value, String> {
        let mut jobs = self.jobs.lock().await;
        let running = match jobs.get(&id) {
            Some(job) => job.is_running().await,
            None => {
                return Err(format!("background.remove: no such job_id {}", id));
            }
        };
        if running {
            return Err(format!(
                "background.remove: job {} is still running; stop it with \
                 background_kill first",
                id
            ));
        }
        jobs.remove(&id);
        debug!(job = id, "[BackgroundRegistry] removed by user");
        Ok(serde_json::json!({ "removed": true, "id": id }))
    }

    /// 用户面批量清除全部终态条目（Dashboard「清除已完成」）。运行中条目
    /// 保留（无从确认死活的条目不擅杀）。状态判定用 `try_lock`（持 jobs
    /// 锁期间不 await status——与 start_inner 满员淘汰同一形态）。
    pub async fn clear_finished(&self) -> serde_json::Value {
        let mut jobs = self.jobs.lock().await;
        let victims: Vec<u64> = jobs
            .iter()
            .filter(|(_, j)| j.status.try_lock().map(|s| s.is_some()).unwrap_or(false))
            .map(|(id, _)| *id)
            .collect();
        for id in &victims {
            jobs.remove(id);
        }
        debug!(
            removed = victims.len(),
            remaining = jobs.len(),
            "[BackgroundRegistry] cleared finished jobs"
        );
        serde_json::json!({ "removed": victims.len(), "remaining": jobs.len() })
    }

    /// 进程退出前的批量收尾（BUG-20261130-092）：给全部**在跑**任务置 kill
    /// 旗标（各监督任务 ≤[`SUPERVISE_INTERVAL`] 内并发跑停止阶梯），随后
    /// 有界等全部终态（总窗 [`KILL_WAIT`]——阶梯 3s + 强杀与 kill() 同一
    /// 预算纪律）。返回确认收尸数（只计调用时刻还在跑的任务；已终态的不
    /// 算）。超窗仍有顽固幸存者时如实返回已收数，幸存者的最终收尸仍归监督
    /// 任务（它持有 Child；runtime 关停路径另有 kill_on_drop 兜底）。
    ///
    /// 服务对象：`run` headless 错误退出路径——main.rs 错误臂 process::exit
    /// 会跳过 Drop 与 shutdown_timeout，kill_on_drop 兜底失效，只能靠这里
    /// 在返回前先行收割（空表零开销直通）。
    pub async fn kill_all(&self) -> usize {
        let victims = {
            let jobs = self.jobs.lock().await;
            let mut victims = 0usize;
            for job in jobs.values() {
                // detach 条目豁免（2026-12-31）：kill_all 服务于「本进程要
                // 死了，清理我起的子进程」；detach = 显式声明「不随注册表
                // 死」——收养记录留给下次启动（两个计数循环都要豁免：置旗
                // 与等终态计数都不算它，否则豁免条目会拖死等窗）。
                if job.detached {
                    continue;
                }
                // try_lock 失败（监督任务正在记终态）按在跑保守计——置旗
                // 对已终态任务无害（监督任务已返回，无人再读它）。
                if job.status.try_lock().map(|s| s.is_none()).unwrap_or(true) {
                    job.kill_flag.store(true, Ordering::Relaxed);
                    victims += 1;
                }
            }
            victims
        };
        if victims == 0 {
            return 0;
        }
        let deadline = tokio::time::Instant::now() + KILL_WAIT;
        loop {
            let running = {
                let jobs = self.jobs.lock().await;
                jobs.values()
                    .filter(|j| {
                        !j.detached && j.status.try_lock().map(|s| s.is_none()).unwrap_or(true)
                    })
                    .count()
            };
            if running == 0 {
                return victims;
            }
            if tokio::time::Instant::now() >= deadline {
                debug!(
                    reaped = victims - running,
                    stubborn = running,
                    "[BackgroundRegistry] kill_all deadline reached; \
                     stubborn jobs left to the supervisor"
                );
                return victims - running;
            }
            sleep(Duration::from_millis(100)).await;
        }
    }

    /// 收养上次 gateway 留下的 detach 任务（2026-12-31 跨重启存活的启动侧
    /// 一半）。gateway 装配点在服务就绪前调用一次（async）：读
    /// `registry.json`，逐条「pid 探活 + 命令行指纹复核」双检——活进程同
    /// id 入册（id 空间 `fetch_max` 让位）+ 日志回灌（从 `log_offset` 读，
    /// 内存 `produced` 坐标与重启前连续）+ file-tail 泵 + 收养监督（无
    /// Child 句柄形态，探活轮询收档）；死进程 / 指纹不符 = 删记录 + warn
    /// （**拍板偏差**：不插 failed 行——收养形态终态 exit_code 不可知，
    /// 造一条假终态污染 list 面；诚实边界 = 该任务从账面上消失，只剩
    /// warn 日志与 tee 镜像档案）。
    ///
    /// 返回收养条数（gateway info 日志用）。总闸关 / persist 路径缺席 =
    /// 0（no-op；关闸不读不清——保守，重开闸后旧记录仍可收养）。
    pub async fn adopt_persisted(&self) -> usize {
        if !self.detach_enabled.load(Ordering::Relaxed) {
            return 0;
        }
        let Some(persist_path) = self.persist.path.lock().clone() else {
            return 0;
        };
        let records = persist_load(&persist_path);
        if records.is_empty() {
            return 0;
        }
        let mut adopted = 0usize;
        for rec in records {
            // 活性检：pid 已死（gateway 停机期间自然退完）= 无可收养。
            if !pid_alive(rec.pid) {
                tracing::warn!(
                    job = rec.id,
                    pid = rec.pid,
                    "[BackgroundRegistry] adopt skipped: pid not alive — dropping record"
                );
                self.persist.mutate(|jobs| {
                    let before = jobs.len();
                    jobs.retain(|j| j.id != rec.id);
                    before != jobs.len()
                });
                continue;
            }
            // 指纹复核：PID 复用窗口内同 pid 可能已是无关进程——实际命令行
            // 不含记录的 cmd 串 = 拒收（保守：宁可漏收养，不收养错进程）。
            if !probe_cmdline(rec.pid, &rec.cmd).await {
                tracing::warn!(
                    job = rec.id,
                    pid = rec.pid,
                    "[BackgroundRegistry] adopt skipped: cmdline fingerprint mismatch \
                     (pid reuse?) — dropping record"
                );
                self.persist.mutate(|jobs| {
                    let before = jobs.len();
                    jobs.retain(|j| j.id != rec.id);
                    before != jobs.len()
                });
                continue;
            }
            // id 撞册防御（同 id 已在册 / 记录内重复）：跳过 + 删多余记录。
            if self.jobs.lock().await.contains_key(&rec.id) {
                tracing::warn!(
                    job = rec.id,
                    "[BackgroundRegistry] adopt skipped: id already registered — dropping record"
                );
                self.persist.mutate(|jobs| {
                    let before = jobs.len();
                    jobs.retain(|j| j.id != rec.id);
                    before != jobs.len()
                });
                continue;
            }
            let log_path = PathBuf::from(&rec.log_path);
            // 日志回灌（有界，BUG-20270102-005）：从 log_offset（子进程
            // 输出起始字节）到 EOF 只读**尾部 ≤max_output 字节**——镜像
            // 文件设计上不设帽，旧行为 read_to_end 会把重启期间的全量输
            // 出一次性装进临时 Vec（数百 MB 级内存尖峰）。坐标经
            // seed_tail 对齐真实 span（与旧全量回灌的环形终态逐坐标等
            // 价）。文件缺席 = 回灌跳过（warn；进程活着照常收养——输出
            // 可见性降级，不炸收养）。
            let output = Arc::new(Mutex::new(OutputBuffer::new(self.max_output)));
            // 回灌终点（produced 空间坐标）：泵从这里的文件字节位置续读，
            // 与回灌内容无缝衔接（零重复零缺口的接缝坐标）。
            let mut backfill_end = rec.log_offset;
            match std::fs::File::open(&log_path) {
                Ok(mut f) => {
                    let (span, tail, end) =
                        read_backfill_tail(&mut f, rec.log_offset, self.max_output);
                    if !tail.is_empty() {
                        output.lock().await.seed_tail(span, &tail);
                    }
                    backfill_end = end;
                }
                Err(e) => tracing::warn!(
                    job = rec.id,
                    path = %log_path.display(),
                    error = %e,
                    "[BackgroundRegistry] adopted log file unreadable — backfill skipped"
                ),
            }
            // TTL 活跃守卫重建：子进程仍经继承句柄写镜像——收养条目持守卫
            // 防清扫误删活镜像（句柄载体不写，子进程才是写者）。
            let keepalive = match TeeFile::adopt_guard(log_path.clone()) {
                Ok(t) => Some(Arc::new(t)),
                Err(_) => None,
            };
            let status: Arc<Mutex<Option<JobStatus>>> = Arc::new(Mutex::new(None));
            let kill_flag = Arc::new(AtomicBool::new(false));
            self.jobs.lock().await.insert(
                rec.id,
                JobEntry {
                    cmd: rec.cmd.clone(),
                    cwd: rec.cwd.clone(),
                    started_at: std::time::UNIX_EPOCH
                        + std::time::Duration::from_millis(rec.started_at_unix_ms),
                    output: output.clone(),
                    status: status.clone(),
                    log_path: Some(log_path.clone()),
                    kill_flag: kill_flag.clone(),
                    stdin: Arc::new(Mutex::new(None)),
                    steerable: false,
                    secrets: Arc::new(Vec::new()),
                    origin: None,
                    detached: true,
                    _tee_keepalive: keepalive,
                },
            );
            // id 空间让位：后续新 start 不得撞收养 id（fetch_max 单调）。
            self.next_id.fetch_max(rec.id + 1, Ordering::Relaxed);
            // file-tail 泵：轮询镜像文件新字节 → 内存缓冲（子进程是 tee
            // 写者，泵只喂内存不双写文件）；起始坐标 = 回灌终点（
            // BUG-20270102-005：旧行为从 0 起泵——整个镜像文件（含头注
            // 记 + 已回灌段）被重读一遍进缓冲：头注记污染模型可见输出 +
            // 重启前输出全量重复 + produced 坐标虚增，违反「坐标单调不
            // 丢不重」分页契约）；终态后做最后一轮排干再退场。
            tokio::spawn(file_tail_pump(
                log_path,
                output,
                status.clone(),
                backfill_end,
            ));
            // 收养监督：无 Child 句柄——pid 探活轮询 + kill 旗标走 detach
            // 停止阶梯（外部 kill 指令形态）。
            tokio::spawn(supervise_detached(rec.pid, status.clone(), kill_flag));
            // 死亡收档：终态即删 registry.json 条目（与 start_inner 侧
            // 同款清理器；persist Arc 克隆跨注册表 drop 存活）。
            let status_c = Arc::clone(&status);
            let persist = Arc::clone(&self.persist);
            let rid = rec.id;
            tokio::spawn(async move {
                loop {
                    if status_c.lock().await.is_some() {
                        break;
                    }
                    sleep(SUPERVISE_INTERVAL).await;
                }
                persist.mutate(|jobs| {
                    let before = jobs.len();
                    jobs.retain(|j| j.id != rid);
                    before != jobs.len()
                });
            });
            adopted += 1;
            tracing::info!(
                job = rec.id,
                pid = rec.pid,
                "[BackgroundRegistry] adopted detached job from previous gateway run"
            );
        }
        adopted
    }
}

/// estop engage 沿的旗标提升（BUG-20261205-004）：对全部在跑任务置
/// kill 旗标（try_lock 失败按在跑保守计——同 [`Self::kill_all`] 口径）。
/// 返回置旗数；收尸归各任务的监督任务（既有停止阶梯）。
async fn raise_kill_flags(jobs: &Mutex<HashMap<u64, JobEntry>>) -> usize {
    let mut n = 0usize;
    for job in jobs.lock().await.values() {
        if job.status.try_lock().map(|s| s.is_none()).unwrap_or(true) {
            job.kill_flag.store(true, Ordering::Relaxed);
            n += 1;
        }
    }
    n
}

// ---------------------------------------------------------------------------
// detach 收养（2026-12-31）：探活 / 指纹 / 收养监督 / file-tail 泵
// ---------------------------------------------------------------------------

/// pid 探活（收养双检第一臂 + 收养监督轮询原语）。零 spawn 轻量实现：
/// - Windows：`OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`——句柄拿
///   到 = 活；拿不到 = 死（或 SYSTEM 级拒访——本机制只收养自产同用户
///   进程，不存在拒访面）。
/// - Unix：`kill(pid, 0)`——0 = 活；ESRCH = 死；EPERM = 活（存在但非
///   本用户，照常收养监督——kill 旗标臂的信号会失败，阶梯再兜）。
pub(crate) fn pid_alive(pid: u32) -> bool {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return false;
            }
            CloseHandle(h);
            true
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        // safety: kill 是纯 syscall；pid 0 信号（探测语义）无副作用。
        unsafe {
            libc::kill(pid as libc::pid_t, 0) == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    }
}

/// 命令行指纹复核（收养双检第二臂）：实际进程命令行含记录的 cmd 串才
/// 认领（防 PID 复用收养错进程）。一次性调用（收养时各一条），进程
/// spawn 成本可接受：
/// - Windows：PowerShell `Get-CimInstance`（Win11 26300 已移除 wmic；
///   `stop` 类运维脚本同款）。15s 护栏（慢机 PowerShell 启动不挂收养）。
/// - Unix：`/proc/{pid}/cmdline`（NUL 分隔，读不出 = 死/无权 = 不认领）。
async fn probe_cmdline(pid: u32, cmd: &str) -> bool {
    #[cfg(target_os = "windows")]
    {
        let script =
            format!("(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').CommandLine");
        let mut c = tokio::process::Command::new("powershell");
        c.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let out = match tokio::time::timeout(Duration::from_secs(15), c.output()).await {
            Ok(Ok(o)) => o,
            _ => return false, // 超时/失败 = 复核不通过（保守拒收）
        };
        let cmdline = String::from_utf8_lossy(&out.stdout);
        cmdline.contains(cmd)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let raw = match std::fs::read(format!("/proc/{pid}/cmdline")) {
            Ok(r) => r,
            Err(_) => return false,
        };
        let cmdline = String::from_utf8_lossy(&raw).replace('\0', " ");
        cmdline.contains(cmd)
    }
}

/// 收养任务的停止阶梯（无 Child 句柄形态）：优雅停（Windows=树杀强杀
/// / Unix=进程组 SIGTERM）→ 宽限窗内 pid 探活轮询 → 超窗强杀升级。
/// 无 `start_kill` 兜底（没有句柄可直杀）——阶梯指令 + 探活判死已闭环；
/// PID 复用窗口（进程死后 pid 被复用导致探活恒真）是平台固有竞态，量级
/// 毫秒且与 [`tree_kill`] 同级不做缓解。
async fn stop_detached_ladder(pid: u32) {
    graceful_stop(pid).await;
    let deadline = tokio::time::Instant::now() + STOP_GRACE;
    while pid_alive(pid) && tokio::time::Instant::now() < deadline {
        sleep(Duration::from_millis(100)).await;
    }
    if pid_alive(pid) {
        force_kill(pid).await;
    }
}

/// 收养任务的监督任务（对照 [`supervise`] 的无句柄形态）：kill 旗标 →
/// [`stop_detached_ladder`]；pid 探活判死收档。**退出码不可知**（无
/// Child 句柄可 try_wait）——终态诚实记 `exit_code: None` + `success:
/// false`（未知 ≠ 成功；`killed` 旗标如实）。自然退完的收养任务同形态
/// （消费方读 `exit_code: null + killed: false` 可分辨未知终态）。
async fn supervise_detached(
    pid: u32,
    status: Arc<Mutex<Option<JobStatus>>>,
    kill_flag: Arc<AtomicBool>,
) {
    let mut kill_sent = false;
    loop {
        if kill_flag.load(Ordering::Relaxed) && !kill_sent {
            kill_sent = true;
            stop_detached_ladder(pid).await;
        }
        if !pid_alive(pid) {
            *status.lock().await = Some(JobStatus {
                exit_code: None,
                success: false,
                killed: kill_flag.load(Ordering::Relaxed),
            });
            return;
        }
        sleep(SUPERVISE_INTERVAL).await;
    }
}

/// 有界回灌读侧（BUG-20270102-005）：从镜像文件读 `[log_offset, EOF)` 的
/// **尾部 ≤max_output 字节**（超帽先 seek 跳到尾窗起点——与
/// `exec::read_capture_file_capped` 同纪律；不跳 = 读成 span 头部）。
/// 调用方无需预 seek。返回 `(坐标 span, 尾字节, 读终点)`——`坐标 span`
/// 语义：完整读到（含超帽被钳形态，got==want）= 真实 span（seed_tail 后
/// produced=span，total_bytes 诚实不缩水）；IO 部分读失败（got<want，近
/// 死代码）= 实读字节数（泵从断点续传坐标最终对齐）。纯文件操作，收养
/// 路径与测试共用。
fn read_backfill_tail(
    f: &mut std::fs::File,
    log_offset: u64,
    max_output: usize,
) -> (u64, Vec<u8>, u64) {
    use std::io::{Read, Seek, SeekFrom};
    let span = f
        .metadata()
        .map(|m| m.len())
        .unwrap_or(0)
        .saturating_sub(log_offset);
    let want = span.min(max_output as u64) as usize;
    // 尾窗起点：未钳 = log_offset（span 起点）；钳 = span 终点前推 want。
    let start_pos = log_offset + span - want as u64;
    if f.seek(SeekFrom::Start(start_pos)).is_err() {
        return (0, Vec::new(), log_offset);
    }
    let mut tail = vec![0u8; want];
    let mut got = 0usize;
    while got < want {
        match f.read(&mut tail[got..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => got += n,
        }
    }
    tail.truncate(got);
    let coord_span = if got == want && span > 0 {
        span
    } else {
        got as u64
    };
    (coord_span, tail, start_pos + got as u64)
}

/// 收养任务的 file-tail 泵：短开短关轮询镜像文件新字节 → 内存输出缓冲
/// （**不双写文件**——子进程经继承句柄才是 tee 写者，泵只喂内存）。
/// `start_offset` 是文件字节起始坐标（收养路径传回灌终点，BUG-20270102-005
/// 前 hardcoded 0 导致整文件重读）。
/// 排干顺序保证：先读后查终态——监督任务判死置终态后泵再做最后一轮
/// 排干（进程死了文件即终局，不会漏尾字节）。单轮**分块排干到 EOF**
/// （[`TAIL_PUMP_READ_CHUNK`] 步进，BUG-20270102-005：`read_to_end` 会把
/// 两轮 poll 之间的输出洪峰一次性装进临时 Vec，镜像文件不设帽=数百 MB
/// 级内存尖峰面；分块后单块内存有界，洪峰字节照常全部流经环形缓冲）。
/// 文件消失（守卫在册不该发生；防御臂）= 泵空转至终态退场。
async fn file_tail_pump(
    path: PathBuf,
    output: Arc<Mutex<OutputBuffer>>,
    status: Arc<Mutex<Option<JobStatus>>>,
    start_offset: u64,
) {
    let mut offset: u64 = start_offset;
    let mut warned = false;
    loop {
        match std::fs::File::open(&path) {
            Ok(mut f) => {
                use std::io::{Read, Seek, SeekFrom};
                warned = false;
                if f.seek(SeekFrom::Start(offset)).is_ok() {
                    let mut chunk = vec![0u8; TAIL_PUMP_READ_CHUNK];
                    loop {
                        match f.read(&mut chunk) {
                            Ok(0) | Err(_) => break, // EOF / 读失败：本轮排干结束
                            Ok(n) => {
                                offset += n as u64;
                                output.lock().await.append(&chunk[..n]);
                            }
                        }
                    }
                }
            }
            Err(_) if !warned => {
                warned = true;
                tracing::warn!(
                    path = %path.display(),
                    "[BackgroundRegistry] adopted log file gone — tail pump idle"
                );
            }
            Err(_) => {}
        }
        if status.lock().await.is_some() {
            return;
        }
        sleep(SUPERVISE_INTERVAL).await;
    }
}

/// 监督任务：轮询 try_wait → 记录终态；见 kill 旗标跑一次停止阶梯
/// （优雅停→宽限窗→强杀升级），再以 start_kill 兜底直杀 shell
/// （阶梯指令丢失时至少不漏直接子进程）。
///
/// `pub(crate)`：delegate_registry 复用同一监督语义（kill
/// 旗标 + 自然退出收尸）；delegate 侧另有独立的墙钟上限 watch 任务只置
/// 旗标，不重复实现树杀循环。
pub(crate) async fn supervise(
    pid: u32,
    child: Arc<Mutex<tokio::process::Child>>,
    status: Arc<Mutex<Option<JobStatus>>>,
    kill_flag: Arc<AtomicBool>,
) {
    let mut kill_sent = false;
    loop {
        if kill_flag.load(Ordering::Relaxed) {
            if !kill_sent {
                kill_sent = true;
                // 停止阶梯：优雅停 → 宽限窗 → 强杀升级（内含等待，
                // 只跑一次；此后每轮仅剩收尸轮询 + start_kill 兜底）。
                stop_ladder(pid, &child, STOP_GRACE).await;
            }
            // 兜底直杀：阶梯已生效时这里是已退出进程上的 Err——忽略。
            let _ = child.lock().await.start_kill();
        }
        let exited = {
            let mut c = child.lock().await;
            c.try_wait().ok().flatten()
        };
        if let Some(st) = exited {
            *status.lock().await = Some(JobStatus {
                exit_code: st.code(),
                success: st.success(),
                killed: kill_flag.load(Ordering::Relaxed),
            });
            return;
        }
        sleep(SUPERVISE_INTERVAL).await;
    }
}

/// 排干管道追加进共享输出缓冲（stdout/stderr 各一个任务）；`tee` 在场时
/// 双写落盘（2026-11-22 输出落盘——append-only 完整镜像）。任务随管道
/// EOF 自行退出（调用方不需要 JoinHandle）。
///
/// `pub(crate)`：delegate_registry 复用（delegate 子进程同样
/// 必须并发排干，否则 64KB 管道缓冲写满卡死子进程—— 教训同源）；
/// delegate 无落盘面，恒传 `None`。
pub(crate) fn spawn_pump(
    pipe: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>,
    output: Arc<Mutex<OutputBuffer>>,
    tee: Option<Arc<TeeFile>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut pipe = match pipe {
            Some(p) => p,
            None => return,
        };
        let mut chunk = [0u8; 8192];
        loop {
            match tokio::io::AsyncReadExt::read(&mut pipe, &mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    output.lock().await.append(&chunk[..n]);
                    if let Some(t) = tee.as_ref() {
                        t.append(&chunk[..n]);
                    }
                }
            }
        }
    })
}

/// 收编路径的转发泵（2026-11-16 B43）：消费 exec 侧排水任务经通道送来的
/// chunk，追加进注册表输出缓冲（stdout/stderr 合流，与 [`spawn_pump`]
/// 语义一致）；`tee` 在场时双写落盘。unbounded 通道 = 发送端（exec 侧
/// 排水任务）永不阻塞；通道关闭 = 对应管道 EOF，任务退出。
async fn pump_forward(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    output: Arc<Mutex<OutputBuffer>>,
    tee: Option<Arc<TeeFile>>,
) {
    while let Some(chunk) = rx.recv().await {
        output.lock().await.append(&chunk);
        if let Some(t) = tee.as_ref() {
            t.append(&chunk);
        }
    }
}

/// 平台 shell 命令构造——与 `ExecTool` / `AsyncExecTool` 同语义：
/// Windows 用 `cmd /C` + `raw_arg`（`.arg()` 的自动加引号会打碎 cmd.exe
/// 自己的引号处理），Unix 用 `sh -c`。stdin 由调用方决定。
///
/// 额外两条（树杀前提）：
/// - Unix `process_group(0)`：子进程自成一进程组（pgid == pid），树杀用
///   `kill -- -PGID` 一锅端（shell 的孙进程不会孤儿化）。
/// - Windows `CREATE_NO_WINDOW`：后台任务不该弹控制台窗口（网关以托盘/
///   服务形态运行时尤其如此；cc_hooks 同款旗标）。
pub(crate) fn build_platform_shell(command: &str) -> tokio::process::Command {
    #[cfg(target_os = "windows")]
    let mut c = {
        let mut c = tokio::process::Command::new("cmd");
        c.raw_arg(format!("/C {}", command));
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    };
    #[cfg(not(target_os = "windows"))]
    let mut c = {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        // tokio Command 自带 process_group（镜像 std API），无需 CommandExt。
        c.process_group(0);
        c
    };
    // 环境凭据剥离：本函数自注释「与 ExecTool /
    // AsyncExecTool 同语义」——语义含剥离，此前漏接（后台命令与前台
    // exec 同为 LLM 驱动 spawn，echo 环境即可读凭据）。
    let stripped = nemesis_utils::env_sanitize::sanitize_tokio_command(&mut c);
    if stripped > 0 {
        debug!("[Background] env sanitized: {stripped} vars stripped");
    }
    c
}

/// 停止阶梯：优雅停。
///
/// - POSIX：向进程组发 SIGTERM（shell 捕获后优雅收尾、子树随之退出；
///   默认处理同样直接终止）。
/// - Windows：控制台子进程没有真优雅终止通道（`taskkill` 无 `/F` 靠
///   窗口消息，控制台程序基本无效）——即树杀强杀，宽限窗实际
///   演变为「强杀后的收尸等待」（诚实边界，不虚报优雅语义）。
///
/// `pub(crate)`：delegate_registry 经 supervise 共用同一阶梯。
pub(crate) async fn graceful_stop(pid: u32) {
    #[cfg(not(target_os = "windows"))]
    {
        let mut c = tokio::process::Command::new("kill");
        c.args(["-TERM", "--", &format!("-{}", pid)]);
        // 2s 上限：指令本身不该卡住阶梯（与 tree_kill 同纪律）。
        let _ = tokio::time::timeout(Duration::from_secs(2), c.output()).await;
    }
    #[cfg(target_os = "windows")]
    tree_kill(pid).await;
}

/// 停止阶梯：强杀升级（优雅段超窗后的兜底）。
///
/// - POSIX：向进程组发 SIGKILL——此前缺失（[`tree_kill`] 对 POSIX 只发
///   TERM，trap/僵死进程永不升级，`start_kill` 只杀 shell 本体会漏孙
///   进程）。
/// - Windows：复用树杀（幂等；已是强杀，走到这里说明进程连 `/F`
///   都还没死透——多补一轮，`stop_ladder` 末尾另有 `start_kill` 兜底）。
pub(crate) async fn force_kill(pid: u32) {
    #[cfg(not(target_os = "windows"))]
    {
        let mut c = tokio::process::Command::new("kill");
        c.args(["-KILL", "--", &format!("-{}", pid)]);
        let _ = tokio::time::timeout(Duration::from_secs(2), c.output()).await;
    }
    #[cfg(target_os = "windows")]
    tree_kill(pid).await;
}

/// 子进程停止阶梯（**长命进程路径专用**：background 任务与 delegate
/// 经 [`supervise`] 共用；exec 等 per-call 短命子进程保持 [`tree_kill`]
/// 直杀语义，避免过度工程）：优雅停 → 宽限窗内轮询等自然退出 → 超窗
/// 强杀升级 → `start_kill` 兜底直杀 shell 本体。
///
/// 调用方随后照常 try_wait 收尸记录终态（真相源不变）。指令丢失一律
/// 忽略错误——收尸才为权威依据（与 tree_kill 同纪律）；PID 复用窗口同
/// tree_kill（毫秒级固有竞态，不做缓解）。
pub(crate) async fn stop_ladder(
    pid: u32,
    child: &Arc<Mutex<tokio::process::Child>>,
    grace: Duration,
) {
    graceful_stop(pid).await;
    let deadline = tokio::time::Instant::now() + grace;
    loop {
        let exited = {
            let mut c = child.lock().await;
            c.try_wait().ok().flatten()
        };
        if exited.is_some() {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    force_kill(pid).await;
    // 进程组指令丢失时至少不漏直接子进程（已退出进程上调用无害）。
    let _ = child.lock().await.start_kill();
}

/// 树杀指令护栏（BUG-20261223-026）：`taskkill /T` 先枚举整棵树、收尾才
/// 下杀；护栏内放弃等待后调用方紧随的直杀只覆盖直接子进程——护栏须容得
/// 下高负载下的指令运行时长。
const TREE_KILL_GUARD: Duration = Duration::from_secs(20);

/// 树杀：干掉 pid 及其整棵子树。
///
/// - Windows：`taskkill /T /F /PID`（OS 级树遍历）。
/// - Unix：`kill -TERM -- -PGID`（进程组杀；pgid == pid，见
///   `build_platform_shell` 的 process_group(0)）。
///
/// 指令丢失（进程已退/PID 复用/kill 不存在）一律忽略错误——调用方随后
/// 的 try_wait 收尸才为权威依据。PID 复用窗口（进程退出→树杀之间）是平台
/// 固有竞态，量级为毫秒且后果止于误杀同名树，不做缓解。
///
/// `pub(crate)`：exec/run_checks/run_script 的超时收尸共用
/// 同一树杀（此前 start_kill 只杀 shell 本体，cargo/rustc 等整棵子树存活
/// ——产品验证实验 #1 实证：run_checks 声明 600s 超时后 cargo 树继续跑了
/// 25 分钟直到手工杀树）。Unix 侧前提是 spawn 时 `process_group(0)`
/// （`make_piped_shell_command` / run_script 同款）。
pub(crate) async fn tree_kill(pid: u32) {
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = tokio::process::Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()]);
        // BUG-20261122-017：gateway 以 windows 子系统构建（main.rs
        // `windows_subsystem = "windows"`），控制台子进程缺
        // CREATE_NO_WINDOW 会弹黑窗（本文件 cmd spawn 旗标对齐）。
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    };
    #[cfg(not(target_os = "windows"))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("kill");
        c.args(["-TERM", "--", &format!("-{}", pid)]);
        c
    };
    // 护栏上限：树杀指令本身不该无限期卡住监督循环；超护栏按失败处理
    // （监督循环里 kill 旗标只发一次，兜底还有 start_kill 直杀 shell）。
    if tokio::time::timeout(TREE_KILL_GUARD, cmd.output())
        .await
        .is_err()
    {
        tracing::warn!(
            pid,
            guard_secs = TREE_KILL_GUARD.as_secs(),
            "树杀指令超护栏：放弃等待，整棵树可能未杀净"
        );
    }
}

// ---------------------------------------------------------------------------
// 四动词工具（start / output / kill / steer）
// ---------------------------------------------------------------------------

/// cwd 解析 + 工作区边界（与 `ExecTool` 同形态：相对 cwd join workspace，
/// 双侧 canonicalize_for_compare 归一化防 8.3 短名/大小写失配）。
/// 返回**解析后的绝对路径**——`Command::current_dir` 对相对路径按父进程
/// cwd 解释，与工作区基准脱钩（exec 侧传原始串是历史行为，这里不复制）。
///
/// `gate`：editor 开关（Full Access）围栏闸——界外 cwd 拒绝分支先问一次
/// （exec 族 = 整体放行族，见 `loop_tools::cwd_gate_allows` 注）。None =
/// 旧行为。`pub(crate)`：delegate_registry 的 delegate_start 复用同一
/// 语义（子代理工作目录与后台任务同规约束）。
///
/// `boundary`（2026-12-23 统一围栏）：放行域判定单点。在场 =
/// `WorkspaceBoundary::allows_cwd`（主根 ∪ 附加放行根——项目会话扩展目录
/// 经 extra_roots 并入，执行域与文件域永远同一份清单）；缺席（基线注册 /
/// 既有测试构造）= 单根比对旧行为，逐字节不变。exec / run_script /
/// run_checks / background_start / delegate_start / git `repo_root` 全部走
/// 本函数——新增「带目录参数的工具」只接这一个入口。
pub(crate) fn resolve_cwd(
    workspace: &str,
    restrict: bool,
    cwd: Option<&str>,
    gate: Option<&crate::loop_tools::EditorGate>,
    boundary: Option<&crate::loop_tools::WorkspaceBoundary>,
) -> Result<String, String> {
    let raw = cwd.unwrap_or(workspace);
    let target = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        Path::new(workspace).join(raw)
    };
    if restrict {
        // ── exec 族工作区围栏（全 exec 族共用）──
        // 与 ExecTool 同形态同闸（editor 开关 × exec 围栏两层不认账修复）：
        // 界外 cwd 先问闸再拒。产线形态**恒上膛**（registry/background
        // 注册点硬编码 restrict=true，config 关不掉），editor 开关闸是唯一
        // 运行时解锁。闸口径 = 整体放行族（读族臂，见
        // [`crate::loop_tools::cwd_gate_allows`] 注）；闸缺席 / false =
        // 维持拒绝（旧行为，消息带解锁指引）。
        let inside = match boundary {
            Some(b) => b.allows_cwd(&target),
            None => canonicalize_for_compare(&target)
                .starts_with(canonicalize_for_compare(Path::new(workspace))),
        };
        if !inside && !crate::loop_tools::cwd_gate_allows(gate, raw) {
            return Err(crate::loop_tools::cwd_denied_message(raw));
        }
    }
    Ok(target.to_string_lossy().to_string())
}

/// `background_start`：起长跑进程，立刻返回 job_id。
pub struct BackgroundStartTool {
    workspace: String,
    restrict: bool,
    registry: Arc<BackgroundProcessRegistry>,
    /// editor 开关（Full Access）围栏闸（见 [`crate::loop_tools::EditorGate`]）。
    editor_gate: Option<crate::loop_tools::EditorGate>,
    /// 统一围栏（2026-12-23）：cwd 放行域走
    /// `WorkspaceBoundary::allows_cwd`（见 [`resolve_cwd`]）。None = 旧行为
    /// （单根比对——基线/既有测试构造）。
    boundary: Option<std::sync::Arc<crate::loop_tools::WorkspaceBoundary>>,
    /// exec 家族 deny 门（BUG-20261212-086）：None = 旧行为（基线/既有
    /// 测试构造——零评估字节不变；registry 生产装配注入共享门）。
    deny_gate: Option<std::sync::Arc<crate::loop_tools::ExecFamilyDenyGate>>,
}

impl BackgroundStartTool {
    pub fn new(workspace: &str, restrict: bool, registry: Arc<BackgroundProcessRegistry>) -> Self {
        Self {
            workspace: workspace.to_string(),
            restrict,
            registry,
            editor_gate: None,
            boundary: None,
            deny_gate: None,
        }
    }

    /// exec 家族 deny 门链式注入（BUG-20261212-086）。None = 旧行为。
    pub(crate) fn with_deny_gate(
        mut self,
        gate: std::sync::Arc<crate::loop_tools::ExecFamilyDenyGate>,
    ) -> Self {
        self.deny_gate = Some(gate);
        self
    }

    /// editor 开关（Full Access）围栏闸链式注入（registry 从
    /// `SharedToolConfig.workspace_boundary.editor_gate` 提取分发）。None = 旧行为。
    pub fn with_editor_gate(mut self, gate: Option<crate::loop_tools::EditorGate>) -> Self {
        self.editor_gate = gate;
        self
    }

    /// 统一围栏链式注入（2026-12-23）：registry 从
    /// `SharedToolConfig.workspace_boundary` 分发（exec 族同款）。
    pub fn with_boundary(
        mut self,
        boundary: std::sync::Arc<crate::loop_tools::WorkspaceBoundary>,
    ) -> Self {
        self.boundary = Some(boundary);
        self
    }
}

#[async_trait]
impl Tool for BackgroundStartTool {
    fn description(&self) -> String {
        "Start a long-running shell command in the background and return immediately \
         with a job_id. Use for dev servers, watchers, builds, GUI apps (notepad, \
         calc), or any command that outlives a normal exec timeout. Read output \
         incrementally with background_output (offset paging); stop with \
         background_kill. The job's full output is also teed to a log file on disk \
         (log_path in responses) — the in-memory window is capped at 256KB, so read \
         the log_path file for very early output that has scrolled out. Use \
         background_output wait_secs (max 30) when you deliberately want to block \
         for the exit code; do not loop it with sleeps. Pass steerable=true to keep \
         a live stdin pipe and inject input later with background_steer. \
         Pass detach=true for a job that survives gateway restarts (adopted by the \
         next gateway start; steering unavailable; requires the gateway-side \
         background_detach switch, otherwise rejected). \
         Credentials/secrets go via the env parameter as vault:<alias> references \
         — never in the command string (it is echoed back in job listings)."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Shell command to run in the background"},
                "cwd": {"type": "string", "description": "Working directory (default: workspace root; confined to the workspace and its allowed extra dirs)"},
                "steerable": {"type": "boolean", "description": "Keep a live stdin pipe so the job can receive input via background_steer (default false)"},
                "detach": {"type": "boolean", "description": "Survive gateway restarts: the job keeps running and is adopted by the next gateway start (default false; requires config tools.background_detach=true; steering unavailable)"},
                "env": env_slot_schema()
            },
            "required": ["command"]
        })
    }

    // vault 计划方案 A（2026-11-11）：env 槽承载凭据别名（同 ExecTool——
    // dispatch 最内层对象叶改写真值，job 条目不记 env，list/output 面
    // 天然零真值）。
    fn credential_arg_keys(&self) -> &[&str] {
        &["env"]
    }

    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String> {
        let val: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("Invalid arguments: {}", e))?;
        let command = val
            .get("command")
            .and_then(|v| v.as_str())
            .ok_or("Missing 'command' argument")?;
        // BUG-20261212-086：deny 词表家族执法——command 直入 shell 的
        // 兄弟面此前零评估零留痕（与 exec/run_script/run_checks 同一
        // 真相源同一收口）。
        if let Some(gate) = &self.deny_gate {
            gate.check(command)?;
        }
        let cwd = resolve_cwd(
            &self.workspace,
            self.restrict,
            val.get("cwd").and_then(|v| v.as_str()),
            self.editor_gate.as_ref(),
            self.boundary.as_deref(),
        )?;
        let steerable = val
            .get("steerable")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        // 显式 env 槽（vault 计划方案 A）：值已由 dispatch 注入层改写
        // 真值（credential_arg_keys=["env"] 声明槽）。
        let env_pairs = parse_env_slot(&val)?;
        // [SEALED 2026-11-08] 旧模式（轮询形态）：不带 origin 起任务。保留
        // 备查；恢复 = 把下面 start_with_origin 调用换回这行并删掉 origin
        // 捕获段。
        // let payload = self.registry.start(command, &cwd, steerable).await?;
        // ── origin 捕获（2026-11-17 会话资源盘点）：任务条目锚定发起会话
        // （list_by_session_snapshot 盘点面）。**完成唤醒已摘除（2026-11-22
        // 拍板：完成推送定性流程 bug）**——origin 只服务盘点，不再驱动任何
        // 回灌/通告；任务要终态就显式 background_output(wait_secs) 或轮询。
        // channel/chat_id 缺席（无会话上下文的调用形态）→ None。
        let origin = if context.channel.is_empty() || context.chat_id.is_empty() {
            None
        } else {
            Some(JobOrigin {
                channel: context.channel.clone(),
                chat_id: context.chat_id.clone(),
                session_key: context.session_key.clone(),
            })
        };
        // detach 分流（2026-12-31 跨重启存活）：detach=true 且 steerable=true
        // 时后者被注册表层静默压掉（收养形态无 stdin）——schema 注记诚实，
        // 不额外报错（参数组合的语义压平在闸内一次说清，见 start 响应 note）。
        let detach = val.get("detach").and_then(|v| v.as_bool()).unwrap_or(false);
        let payload = if detach {
            self.registry
                .start_detached_with_origin(
                    command,
                    &cwd,
                    origin,
                    env_pairs.as_deref(),
                    // vault 计划 P2++：同 start_with_origin——回显遮蔽池
                    // 原样捕获（收养后新进程无池，诚实边界见模块文档）。
                    context.secrets.clone(),
                )
                .await?
        } else {
            self.registry
                .start_with_origin(
                    command,
                    &cwd,
                    steerable,
                    origin,
                    env_pairs.as_deref(),
                    // vault 计划 P2++（2026-11-11）：本调用 dispatch 注入池
                    // 原样捕获进 JobEntry——任务回显的凭据真值在 output()
                    // 读出面就地遮蔽（空池零成本直通）。
                    context.secrets.clone(),
                )
                .await?
        };
        Ok(payload.to_string())
    }
}

/// `background_output`：分页读后台任务输出（≤8KB/次，offset 坐标）。
pub struct BackgroundOutputTool {
    registry: Arc<BackgroundProcessRegistry>,
}

impl BackgroundOutputTool {
    pub fn new(registry: Arc<BackgroundProcessRegistry>) -> Self {
        Self { registry }
    }
}

#[async_trait]
impl Tool for BackgroundOutputTool {
    fn description(&self) -> String {
        "Read accumulated output from a background job started with background_start. \
         Pass the job_id; on repeated calls pass the previous response's next_offset \
         to get only new bytes. Response includes running/done status and exit code \
         when the job has finished. There is no completion notice — jobs never \
         notify on exit; when you want the exit code, call this with wait_secs \
         (blocks up to 30s), otherwise poll with offset paging. If the in-memory \
         window has scrolled past early output, read the job's log_path file \
         (returned in responses) which holds the complete history."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "job_id": {"type": "integer", "description": "Job id returned by background_start"},
                "offset": {"type": "integer", "description": "Byte offset to read from (default 0; use next_offset from the previous call)"},
                "wait_secs": {"type": "integer", "description": "Optional: block up to N seconds (max 30) waiting for the job to exit before returning (default 0 = return immediately)"}
            },
            "required": ["job_id"]
        })
    }

    /// 纯读自有缓冲（并行读池安全）；wait_secs>0 的等待也只轮询自有
    /// 状态槽，不产生新的攻击面。
    fn is_read_only(&self) -> bool {
        true
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let val: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("Invalid arguments: {}", e))?;
        let job_id = val
            .get("job_id")
            .and_then(|v| v.as_u64())
            .ok_or("Missing 'job_id' argument")?;
        let offset = val.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
        // [SEALED 2026-11-08] 旧模式：即取即返，等待语义缺失——模型想等
        // 任务结束只能本工具与 sleep 交替空转（2026-11-08 用户实测）。保留
        // 备查；恢复 = 把下面 output_with_wait 调用换回这行并删掉
        // wait_secs 解析段（parameters 里的 wait_secs 属性一并还原）。
        // let payload = self.registry.output(job_id, offset).await?;
        // ── 新模式：wait_secs>0 阻塞等退出（≤30s 钳制），0 = 旧行为。
        let wait_secs = val
            .get("wait_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
            .min(crate::background_registry::MAX_OUTPUT_WAIT_SECS);
        let payload = self
            .registry
            .output_with_wait(job_id, offset, wait_secs)
            .await?;
        Ok(payload.to_string())
    }
}

/// `background_kill`：终止后台任务并等待退出。
pub struct BackgroundKillTool {
    registry: Arc<BackgroundProcessRegistry>,
}

impl BackgroundKillTool {
    pub fn new(registry: Arc<BackgroundProcessRegistry>) -> Self {
        Self { registry }
    }
}

#[async_trait]
impl Tool for BackgroundKillTool {
    fn description(&self) -> String {
        "Stop a background job started with background_start. Sends a kill signal and \
         waits up to 5 seconds for the process to exit; returns the final status. \
         Killing an already-finished job reports its exit status (idempotent)."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "job_id": {"type": "integer", "description": "Job id returned by background_start"}
            },
            "required": ["job_id"]
        })
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let val: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("Invalid arguments: {}", e))?;
        let job_id = val
            .get("job_id")
            .and_then(|v| v.as_u64())
            .ok_or("Missing 'job_id' argument")?;
        let payload = self.registry.kill(job_id).await?;
        Ok(payload.to_string())
    }
}

/// `background_steer`：向运行中后台任务的 stdin 注入文本。
///
/// 安全档 = ProcessExec（exec 类审批口径对齐——注入指令 = 操控进程，风险
/// 同级，见 nemesis-security types.rs 注记）；steer 文本作为工具入参
/// 照常过注入检测层（dispatch 瀑布自动覆盖，工具内不重复扫描）。
pub struct BackgroundSteerTool {
    registry: Arc<BackgroundProcessRegistry>,
}

impl BackgroundSteerTool {
    pub fn new(registry: Arc<BackgroundProcessRegistry>) -> Self {
        Self { registry }
    }
}

#[async_trait]
impl Tool for BackgroundSteerTool {
    fn description(&self) -> String {
        "Inject a line of input into a running background job's stdin (steer). The \
         job must have been started with background_start using steerable=true. \
         Use this to drive interactive CLI processes mid-run (answer prompts, send \
         new commands) without restarting them; read the reaction via \
         background_output."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "job_id": {"type": "integer", "description": "Job id returned by background_start"},
                "text": {"type": "string", "description": "Input line to write to the job's stdin (a newline is appended)"}
            },
            "required": ["job_id", "text"]
        })
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let val: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("Invalid arguments: {}", e))?;
        let job_id = val
            .get("job_id")
            .and_then(|v| v.as_u64())
            .ok_or("Missing 'job_id' argument")?;
        let text = val
            .get("text")
            .and_then(|v| v.as_str())
            .ok_or("Missing 'text' argument")?;
        if text.trim().is_empty() {
            return Err("text is empty".to_string());
        }
        let payload = self.registry.steer(job_id, text).await?;
        Ok(payload.to_string())
    }
}

#[cfg(test)]
mod tests;

// 覆盖率补充批次：OutputBuffer 钳制 / Drop·Default / 头部丢弃注记 /
// 工具参数校验错误面 / kill 幂等真停。
#[cfg(test)]
mod cov_tests;
