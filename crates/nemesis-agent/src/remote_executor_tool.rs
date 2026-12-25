//! Remote executor: run execution-class tools in a separate child process.
//!
//! Gateway-side bridge. Each MOVE tool (exec/file/grep/git/...) is wrapped in a
//! [`RemoteExecutorTool`] that delegates metadata (`description` / `parameters`
//! / `preview`) to the local tool impl — so the LLM sees byte-identical schemas
//! and the checkpoint (edit safety net) still snapshots file writes — but routes
//! `execute()` to a freshly-spawned `nemesisbot` child running in executor role.
//!
//! Two transports, picked by `sandbox`:
//! - **stdio** (sandbox=false, Layer 1): spawn child, exchange JSON over its
//!   stdin/stdout.
//! - **named pipe** (sandbox=true, Layer 2): `Start.exe` does not forward stdio
//!   across the box boundary, so the sandboxed path uses a Windows named pipe
//!   `\\.\pipe\NemesisBox_<id>` instead.
//!
//! The spawn command is controlled INDEPENDENTLY by `start_exe`:
//! - `None` → spawn the executor directly (Layer 1, or.1 transport testing).
//! - `Some` → wrap with `Start.exe /box:<box>` (.2 real Sandboxie containment).
//!
//! See `executor-separation` (Layer 1) and
//! `sandboxie-integration` (Layer 2).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nemesis_exec_protocol::MAX_FRAME_BYTES;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::context::RequestContext;
use crate::r#loop::{FileChange, Tool};

/// Tools that run in the executor child (the MOVE set): execution-class tools
/// with side effects that don't need gateway in-memory state — exactly the
/// LLM-driven dangerous-ops surface the sandbox (Layer 2) will wrap.
///
/// Kept local (STAY) because they need gateway objects (bus / vector store /
/// scheduler / engine / registries): `message`, `cluster_rpc`, `cron`,
/// `memory_*`, `find_skills` / `install_skill` / `skill_manage`, `workflow`,
/// `forge_bridge`, `mcp_*`（2026-11-06 workflow_run/create/capabilities 三合一
/// 为单 `workflow` 工具）。
///
/// Note: `exec_async` (background processes) is intentionally NOT here — a
/// per-call child exits after one tool call, so a background-process handle it
/// returned would be orphaned. It stays local until a long-lived executor model
/// is introduced. `sleep` likewise stays local (no isolation value). The
/// `background_start`/`background_output`/`background_kill` trio is local for
/// the same reason, more strictly: the job registry lives in the gateway
/// process (`SharedResources.background_registry`) and the exec_worker child
/// doesn't even register the tools (`SharedToolConfig.background_registry`
/// is `None` there).
pub const MOVE_TOOLS: &[&str] = &[
    "exec",
    "run_script",
    // run_checks spawns cargo/npm/go builds — same write
    // surface as exec (target/, node_modules/), so executor separation and
    // sandbox contain it identically. It waits in-call, so a per-call
    // subprocess is safe.
    "run_checks",
    "read_file",
    "write_file",
    "list_dir",
    "edit_file",
    // multiedit is a batch edit_file — same write surface,
    // contained identically (in-memory apply + write-all happens in the child).
    "multiedit",
    // 2026-11-06：append_file 并入 edit_file（action=append），追加的写面
    // 由 edit_file 条目一并承载（同罩隔离/沙盒）。
    "delete_file",
    "create_dir",
    "delete_dir",
    "grep",
    "git",
];

// ---------------------------------------------------------------------------
// Wire protocol — one JSON line per direction (newline-delimited)
// ---------------------------------------------------------------------------

// wire 结构收编到 [`crate::executor_transport`]（gateway / exec_worker
// 两侧单一权威定义；per-call 路径产出 v1 字节形态不变——`ExecutorRequestRef`
// 空 `v`/`call_id` 跳序列化）。
use crate::executor_transport::{ExecutorRequestRef, ExecutorResponseWire, StderrTail};

// ---------------------------------------------------------------------------
// ExecutorChannel — spawns a fresh child per call, one request → one response
// ---------------------------------------------------------------------------

/// Type alias for the strict fail-closed gate (keeps the struct decl and
/// `spawn_and_call` readable).
pub type StrictGate = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

/// Windows 盒 wrap 缺位时「用户态 ACL 档可否顶上」的选型钩子（gateway
/// 注入；nemesis-agent 刻意不依赖 nemesis-sandbox，决策以闭包传入——与
/// `sandbox_probe` 同款模式）。true = 降级改走 stdio + 用户态标记，子进程
/// engage 按 `executor.backend` 选型自装 ACL 围栏。
pub type UserlandFallback = Arc<dyn Fn() -> bool + Send + Sync>;

// ---------------------------------------------------------------------------
// DACL 定向档——受限令牌 spawn 事务的闭包 hook
// ---------------------------------------------------------------------------

/// DACL 定向档 spawn 请求（nemesis-agent 本地类型——刻意不依赖
/// nemesis-sandbox；gateway 注入的闭包把它转译成 `CreateProcessAsUserW`
/// + write-restricted 令牌的同步事务）。
pub struct DaclSpawnRequest {
    pub exe: PathBuf,
    /// executor 子进程无 CLI args（`NEMESISBOT_ROLE` env 检测路由）。
    pub args: Vec<String>,
    pub env_extra: Vec<(String, String)>,
    /// 单行 JSON 请求（与 stdio 路径同一协议行）。
    pub request_line: String,
    /// 事务内 `WaitForSingleObject` 超时窗（与 [`ExecutorChannel::timeout`] 同源）。
    pub timeout: Duration,
}

/// DACL 定向档 spawn 结果（与 nemesis-sandbox `TxnOutcome` 字段同构——
/// agent 侧类型本地定义，gateway 闭包负责逐字段转译）。
pub struct DaclSpawnOutcome {
    /// stdout 首行（executor 协议响应行；`None` = 无响应退出）。超帧帽
    /// 被截断时内容不完整——消费方须结合 [`Self::response_truncated`] 判定。
    pub response: Option<String>,
    /// 首行超帧帽被截断（BUG-20261126-090：协议失步诚实旗标——消费方
    /// 应拒绝解析而非当正常响应）。
    pub response_truncated: bool,
    pub exit_code: Option<u32>,
    pub stderr_tail: String,
}

/// 一次 DACL spawn 事务（同步阻塞 FFI——调用方 `spawn_blocking` 包住）。
pub type DaclSpawnFn =
    Arc<dyn Fn(DaclSpawnRequest) -> Result<DaclSpawnOutcome, String> + Send + Sync>;

/// 每次工具调用询问 gateway：DACL 定向档现在在场吗？（live 读
/// `executor.acl.dacl`，热生效语义与 `sandbox_probe` 一致。）
/// - `Ok(Some(fn))` = 在场（令牌已备）→ 走 DACL spawn 事务；
/// - `Ok(None)` = 未启用，或宽松模式下装配失败已降级 → 走现状路径；
/// - `Err(reason)` = `acl.strict` fail-closed → 拒绝执行（不静默降级）。
pub type DaclSpawnHook = Arc<dyn Fn() -> Result<Option<DaclSpawnFn>, String> + Send + Sync>;

// ---------------------------------------------------------------------------
// MXC 护栏后端 spawn hook（2026-11-14，nemesis-sandbox mxc_backend 转译）
// ---------------------------------------------------------------------------

/// MXC 护栏后端 spawn 请求（nemesis-agent 本地类型——刻意不依赖
/// nemesis-sandbox；gateway 注入的闭包把它转译成 mxc-sdk 容器事务，
/// 与 [`DaclSpawnRequest`] 同范式）。
pub struct MxcSpawnRequest {
    pub exe: PathBuf,
    /// 执行体运输层 env（`env_pairs()` 产出）。**不带**
    /// `NEMESISBOT_EXECUTOR_SANDBOX=1`——MXC 围栏是外部的（容器级），子
    /// 进程不应再自装 landlock/bwrap（双层叠加冗余且可能与容器策略冲突）。
    pub env_pairs: Vec<(String, String)>,
    /// 工作目录（容器 working_directory + 文件策略读写根）。
    pub working_dir: PathBuf,
    /// NEMESISBOT_HOME（只读放行给子进程读 config；workspace/config 下的
    /// credentials.yaml 与 auth.json 容器策略定向拒）。
    pub home: PathBuf,
    /// 容器额外读写根（项目 agent home 等，与 `extra_roots` 同源——容器
    /// 授权模型下 env 围栏放行而容器拒绝 = 自相矛盾，审查三轮补齐）。
    pub extra_roots: Vec<PathBuf>,
    /// 容器只读授权根（读族放行根透传，2026-12-25 R6 收口）：随
    /// `FilesystemPolicy.readonly_paths` 进容器（home 同档——读得到写
    /// 不了，写面零扩大）。缺位 = 「env 围栏放行、容器拒绝」自相矛盾
    /// （extra_roots 审查三轮同族；home 只读子树**外**的读根会真撞墙
    /// ——goals/ 只因 ⊂ home 才碰巧可读，机制不能依赖这种偶发覆盖）。
    pub read_extra_roots: Vec<PathBuf>,
    /// 单行 JSON 请求（与 stdio 路径同一协议行）。
    pub request_line: String,
    /// 事务超时（MXC 引擎按 request.timeout_ms 执行并回报 TimedOut）。
    pub timeout: Duration,
}

/// MXC 护栏后端 spawn 结果（与 [`DaclSpawnOutcome`] 字段同构）。
pub struct MxcSpawnOutcome {
    /// stdout 首行（executor 协议响应行；`None` = 无响应退出/引擎超时）。
    pub response: Option<String>,
    pub exit_code: Option<i32>,
    pub stderr_tail: String,
}

/// 一次 MXC 容器 spawn 事务（同步阻塞——调用方 `spawn_blocking` 包住）。
pub type MxcSpawnFn = Arc<dyn Fn(MxcSpawnRequest) -> Result<MxcSpawnOutcome, String> + Send + Sync>;

/// 每次工具调用询问 gateway：MXC 后端现在可选吗？（hook 内部 live 读
/// `executor.backend=="mxc"` + 探测缓存。）
/// - `Ok(Some(fn))` = 选中 mxc 且探测通过 → MXC 容器事务；
/// - `Ok(None)` = 未选 mxc（native/auto/sandboxie/acl）→ 走现状分支
///   （字节不变）；
/// - `Err(reason)` = 选了 mxc 但不可用（探测不通过/未编译）→ **拒绝执行**
///   （fail-closed——用户显式选了 MXC，静默降级成 Sandboxie/裸跑 = 撒谎）。
pub type MxcSpawnHook = Arc<dyn Fn() -> Result<Option<MxcSpawnFn>, String> + Send + Sync>;

/// #32 可验证执行体凭据签发钩子（gateway 装配侧注入，2026-12-05）：每次
/// spawn 前调用，返回**凭据 env 对清单**（token + 验证公钥两组——env 名
/// 由装配侧统一拼装，nemesis-agent 刻意不依赖 nemesis-security，与
/// strict_gate 决策闭包同款依赖方向）。`Err` = 签发失败 → fail-closed
/// 拒绝执行（env 半注入宁可拒绝，不给无凭据 spawn 放行）。
pub type CredentialIssuer = Arc<dyn Fn() -> Result<Vec<(String, String)>, String> + Send + Sync>;

/// Spawn configuration for executor children. Holds no mutable state, so a
/// single `Arc<ExecutorChannel>` is shared by every `RemoteExecutorTool`.
pub struct ExecutorChannel {
    /// Path to the nemesisbot executable (the gateway's own exe).
    pub exe_path: PathBuf,
    /// Resolved workspace path, passed to the child via env so it does not
    /// re-run path resolution (which depends on `--local` / NEMESISBOT_HOME).
    pub workspace: String,
    /// Live probe for "should this call go through the box?" — queried on
    /// EVERY tool call so toggling `executor.sandbox` takes effect without a
    /// gateway restart. Injected by the factory (which reads ConfigStore);
    /// nemesis-agent deliberately does not depend on nemesis-config, so the
    /// decision is passed in as a closure rather than a stored bool.
    pub sandbox_probe: Arc<dyn Fn() -> bool + Send + Sync>,
    /// 严格模式 fail-closed 闸门（跨平台统一语义）：`Some` 时，凡
    /// `sandbox_probe()` 为 true（本次调用**要求**沙盒）的调用先过闸门——
    /// 闸门 `Err` 则**拒绝执行**并返回明确错误（fail-closed），不再走
    /// "warn + 无盒降级"（fail-open，现状）。闸门内部自行 live 读
    /// `executor.strict`（经注入的 ConfigStore 闭包）：false 时秒过、行为
    /// 与现状逐字节一致；true 时做平台就绪性复检（Windows=Sandboxie
    /// 引擎；非 Windows=用户态后端可用性；trim 构建=恒拒）。`None` = 未
    /// 注入（测试/裸构造）= 无闸门 = 现状。
    pub strict_gate: Option<StrictGate>,
    /// Sandboxie `Start.exe` path. `Some` → spawn via `Start.exe /box:<box>`
    /// (real containment,.2). `None` → spawn the executor directly (Layer 1,
    /// or.1 transport testing without the box).
    pub start_exe: Option<PathBuf>,
    /// Sandboxie box name.
    pub box_name: String,
    /// App home（gateway 侧解析好的）。：传给子进程读
    /// `<home>/config.json` 的 `executor.allow_network`（用户态沙盒禁网
    /// 开关；`None` = 测试/裸构造，子进程按默认 false 处理）。
    pub home: Option<PathBuf>,
    /// ：gateway 侧租约开关透传——true 时 build_command 给子进程
    /// 设 `NEMESISBOT_LEASE=1`，executor 侧据此构造同根租约（写类工具互
    /// 斥跨进程）。子进程不读用户 config，装配语义由父进程钉死。
    pub lease_child: bool,
    /// Windows 盒 wrap 缺位时「用户态 ACL 档可顶」选型钩子（gateway
    /// 注入，见 [`UserlandFallback`]）。`None` = 未注入（测试/裸构造）=
    /// 现状（无盒直接 spawn）字节不变。
    pub userland_fallback: Option<UserlandFallback>,
    /// DACL 定向档 spawn hook（gateway 注入，见 [`DaclSpawnHook`]）。
    /// `None` = 未注入（测试/裸构造/trim 构建）= 现状字节不变。盒 wrap
    /// （`start_exe`）在场时本 hook 不抢（Sandboxie 更强，结构性防线）。
    pub dacl_spawn: Option<DaclSpawnHook>,
    /// MXC 护栏后端 spawn hook（gateway 注入，见 [`MxcSpawnHook`]；跨平台）。
    /// `None` = 未注入（backend≠mxc / feature 未编译 / 测试）= 现状字节不变。
    /// 装配侧铁律：backend="mxc" 时**不注入** start_exe / dacl_spawn
    /// （mxc 是独立后端，不与 Sandboxie/DACL 叠）。
    pub mxc_spawn: Option<MxcSpawnHook>,
    /// （项目 home 收编）：围栏第二根（项目 agent home）。
    /// `env_pairs()` 写 `NEMESISBOT_EXECUTOR_EXTRA_ROOTS`，子进程侧
    /// `exec_worker` 解析合并进子进程围栏——exec 分离开关两侧围栏同根。
    /// 空 = 单根旧行为（主 loop / 工作流引擎零变化）。
    pub extra_roots: Vec<PathBuf>,
    /// 读族专属放行根透传（goal 系统⑤，2026-12-25 复审残留缺口修复）：
    /// 镜像 gateway 侧 `WorkspaceBoundary.read_extra_roots`（项目 loop 挂
    /// 主 ws goals/ 读根——goal 轮注入要求 agent 重读 goals/{id}.goal.md
    /// 绝对路径）。`env_pairs()` 写 `NEMESISBOT_EXECUTOR_READ_EXTRA_ROOTS`，
    /// 子进程侧 `exec_worker` 解析进子进程围栏 `read_extra_roots`——读写
    /// 语义两侧同相（写删族照旧不认本根，写面零扩大）。此前恒缺：goal
    /// 绑定项目会话 + executor 分离时 gateway 侧放行、子进程拒读（两侧
    /// 围栏不同根，F8 同族）。空 = 不设 env（「缺省不设 env」家族纪律，
    /// 主 ws / 工作流引擎 / 老网关 spawn 字节不变）。MXC 容器形态：本清
    /// 单经 [`MxcSpawnRequest::read_extra_roots`] 进容器 `readonly_paths`
    /// 授权（home 同档——读得到写不了，写面零扩大；2026-12-25 R6 收口。
    /// R5 时「容器内不可见」的边界陈述有误——goals/ ⊂ home 只读子树本就
    /// 容器可读，显式授权是机制自足性收口，不依赖 home 的偶发覆盖）。
    pub read_extra_roots: Vec<PathBuf>,
    /// 子进程围栏 restrict 开关透传（BUG 修复）：镜像主进程
    /// `WorkspaceBoundary.restrict`（`agents.defaults.restrict_to_workspace`，
    /// 同为装配期值——loop 边界与通道同点装配，重启才变，两侧不会漂移）。
    /// false 时 `env_pairs()` 写 `NEMESISBOT_EXECUTOR_RESTRICT=0`，子进程
    /// 侧据此放开围栏只读闸；true / 缺省 = 不设 env，子进程按 true 处理
    /// （老网关 spawn 的子进程字节不变）。
    pub restrict_child: bool,
    /// 审计面日志树保护镜像（2026-11-26）：镜像 gateway 侧
    /// `WorkspaceBoundary.protect_log_tree`。false 时 `env_pairs()` 写
    /// `NEMESISBOT_PROTECT_LOG_TREE=0`，子进程侧据此豁免（项目会话形态
    /// root=项目目录，项目自身 logs/ 是项目内容不设防）；true / 缺省 =
    /// 不设 env，子进程按 true 处理（老网关/主 ws 形态字节不变）。
    pub protect_log_tree_child: bool,
    /// 实例治理配置树保护镜像（BUG-20261213-049）：子进程 boundary 的
    /// config/ 治理树保护闸——经 env `NEMESISBOT_PROTECT_CONFIG_TREE` 透传
    /// 给 `exec_worker`（缺省 true=保护，只在 false 时注入 0 值省 env）。
    /// 装配侧与 [`Self::protect_log_tree_child`] 同源取值。
    pub protect_config_tree_child: bool,
    /// 会话独立配置 overlay 守卫镜像（项目会话独立配置分层装载批 2）：
    /// 子进程 boundary 的 `protect_overlay_config`（overlay 文件精确守卫）
    /// ——`Some(path)` 时 `env_pairs()` 写 `NEMESISBOT_PROTECT_OVERLAY_CONFIG`
    /// 给 `exec_worker`（子进程围栏对同一文件设同款写删拒）。项目+executor
    /// 组合形态下 agent_home 在 extra_roots 内，overlay 是围栏放行的自我
    /// 提权点——开关一侧被绕即守卫失效，必须 env 镜像同根。
    /// `None` = 老网关/主 ws/裸构造 = 不设 env（子进程无守卫，字节不变；
    /// 「缺省不设 env」家族纪律）。
    pub protect_overlay_config_child: Option<PathBuf>,
    /// exec deny 自定义词表透传（2026-11-08 接线激活）：`Some(patterns)`
    /// 时 `env_pairs()` 写 `NEMESISBOT_EXECUTOR_DENY_PATTERNS`（\x1f 分隔，
    /// executor 分离形态下子进程 deny 词表与主进程同源——不透传则
    /// Layer 1 成为词表旁路）。主进程语义「开关开+词表非空才自定义，
    /// 否则内置默认词表」在装配侧折算：只有**自定义激活**形态才注入
    /// （词表缺席 = 子进程按现状内置默认词表装配，两侧一致）。
    /// `None` = 老网关/测试/裸构造 = 子进程现状（内置默认词表）。
    pub deny_patterns_child: Option<Vec<String>>,
    /// 知识库子进程重定向透传（天工系统 v1 第三轮横扫，2026-11-27）：
    /// `Some(path)` 时 `env_pairs()` 写 `NEMESISBOT_EXECUTOR_KNOWLEDGE_CONFIG`，
    /// 子进程侧 `exec_worker` 据此构造 `KnowledgeHandle` 并接进工具注册
    /// config——exec 分离形态下四文件工具（read/write/edit/multiedit）的
    /// 项目视角路径重定向在子进程内**真实发生**（此前只透传围栏根、
    /// 重定向缺席：LLM 发项目视角路径、围栏放行、工具按字面路径
    /// File not found）。`None` = 老网关/测试/裸构造 = 子进程不重定向
    /// （字节不变）。缺席不设 env（「缺省不设 env」家族纪律）。
    pub knowledge_config_path: Option<PathBuf>,
    /// #32 可验证凭据签发钩子（2026-12-05，gateway 装配侧注入；见
    /// [`CredentialIssuer`]）。`Some` 时 `env_pairs()` 追加凭据 env 对
    /// （token + 公钥），子进程 spawn 时刻验签 fail-closed；签发失败 =
    /// **拒绝执行**（`env_pairs` 是 fallible 强形态——全部四条 spawn 路径
    /// （stdio/pipe/dacl/mxc）必然同源拿到凭据 env 或共同失败，未来新
    /// 传输路径不可能忘）。`None` = 未注入（测试/裸构造/credential 关）=
    /// 不设 env（子进程侧双 env 缺席 = 跳过校验，兼容语义闭环）。
    pub credential_issuer: Option<CredentialIssuer>,
    /// Per-call hard timeout (the child must respond within this).
    pub timeout: Duration,
}

impl ExecutorChannel {
    /// Construct a channel in Layer-1 /.1 mode (direct spawn, no Start.exe
    /// wrap)..2 sets `start_exe` via the `with_start_exe` builder.
    /// `sandbox_probe` is called per tool call to pick stdio vs named-pipe
    /// transport, so it must reflect the live config (the factory wires it to
    /// ConfigStore).
    pub fn new(
        exe_path: PathBuf,
        workspace: String,
        sandbox_probe: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            exe_path,
            workspace,
            sandbox_probe,
            // None = 无严格闸门（fail-open，现状）；gateway 装配侧
            // （exec_world）按平台注入。
            strict_gate: None,
            start_exe: None,
            box_name: "NemesisBox".to_string(),
            home: None,
            lease_child: false,
            userland_fallback: None,
            dacl_spawn: None,
            mxc_spawn: None,
            extra_roots: Vec::new(),
            read_extra_roots: Vec::new(),
            restrict_child: true,
            protect_log_tree_child: true,
            protect_config_tree_child: true,
            protect_overlay_config_child: None,
            deny_patterns_child: None,
            knowledge_config_path: None,
            credential_issuer: None,
            timeout: Duration::from_secs(24 * 3600),
        }
    }

    /// 设置围栏第二根（项目 loop 装配侧注入；空 = 单根旧行为）。
    pub fn with_extra_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.extra_roots = roots;
        self
    }

    /// 设置子进程围栏读族专属放行根（goal 系统⑤镜像；见
    /// [`Self::read_extra_roots`] 字段文档）。空 = 缺省不设 env。
    pub fn with_read_extra_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.read_extra_roots = roots;
        self
    }

    /// BUG 修复：设置子进程围栏 restrict 镜像（装配侧从同一
    /// config 读主进程边界开关传入；true = 缺省不设 env，字节不变）。
    pub fn with_restrict_child(mut self, restrict: bool) -> Self {
        self.restrict_child = restrict;
        self
    }

    /// 审计面日志树保护镜像（2026-11-26）：项目 loop 装配侧传 false
    /// （root=项目目录，项目 logs/ 不设防）；主 ws 装配 = true 缺省不设
    /// env，字节不变。
    pub fn with_protect_log_tree_child(mut self, protect: bool) -> Self {
        self.protect_log_tree_child = protect;
        self
    }

    /// 实例治理配置树保护镜像（BUG-20261213-049）：项目 loop 装配侧传
    /// false（root=项目目录，项目 config/ 不设防）；主 ws 装配 = true 缺省
    /// 不设 env，字节不变。装配侧与日志树闸同源取值（「root 是否 bot
    /// workspace」单一语义）。
    pub fn with_protect_config_tree_child(mut self, protect: bool) -> Self {
        self.protect_config_tree_child = protect;
        self
    }

    /// 会话独立配置 overlay 守卫镜像：项目 loop 装配侧传
    /// `Some(<agent_home>/config/config.json)`（与 gateway 侧围栏
    /// `protect_overlay_config` 同源同值——同一 loop 装配点单点取值）；
    /// 主 ws 装配不调用 = 缺省 None 不设 env，字节不变。
    pub fn with_protect_overlay_config_child(mut self, overlay: Option<PathBuf>) -> Self {
        self.protect_overlay_config_child = overlay;
        self
    }

    /// exec deny 自定义词表透传（2026-11-08 接线激活）。gateway 装配侧
    /// （exec_world）只把「自定义激活」形态传入（开关开 + 词表非空）；
    /// `None` = 默认词表形态，不设 env（子进程按现状内置默认词表装配，
    /// 老网关/测试/裸构造字节不变）。传空 vec 等价 None（两侧都落
    /// 默认词表）。
    pub fn with_deny_patterns(mut self, patterns: Option<Vec<String>>) -> Self {
        self.deny_patterns_child = match patterns {
            Some(p) if !p.is_empty() => Some(p),
            _ => None,
        };
        self
    }

    /// Set the app home (child reads `executor.allow_network` from its
    /// config.json; userland sandbox network switch).
    pub fn with_home(mut self, home: PathBuf) -> Self {
        self.home = Some(home);
        self
    }

    /// Set the Sandboxie `Start.exe` path (.2: wraps the spawn for real box).
    #[allow(dead_code)]
    pub fn with_start_exe(mut self, start_exe: PathBuf) -> Self {
        self.start_exe = Some(start_exe);
        self
    }

    /// Set the strict fail-closed gate (see [`ExecutorChannel::strict_gate`]).
    /// Injected by the gateway assembly (`exec_world`); tests use it to prove
    /// refusal happens BEFORE any spawn.
    pub fn with_strict_gate(mut self, gate: StrictGate) -> Self {
        self.strict_gate = Some(gate);
        self
    }

    /// Set the per-call timeout (use a short one in tests).
    #[allow(dead_code)]
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// ：透传租约开关给 executor 子进程（见 [`Self::lease_child`]）。
    /// gateway 装配侧（exec_world）按 `agents.lease_enabled` 注入；测试/裸
    /// 构造默认 false（现状不变）。
    pub fn with_lease_child(mut self, lease: bool) -> Self {
        self.lease_child = lease;
        self
    }

    /// 注入 Windows 盒缺位时的用户态 ACL 选型钩子（仅 stdio 通道——
    /// 即无 `with_start_exe` 的构造——有意义；盒 wrap 在场时判定短路）。
    pub fn with_userland_fallback(mut self, fallback: UserlandFallback) -> Self {
        self.userland_fallback = Some(fallback);
        self
    }

    /// 注入 DACL 定向档 spawn hook（仅 Windows + gateway 装配侧；见
    /// [`ExecutorChannel::dacl_spawn`]）。盒 wrap 在场时 hook 不抢。
    pub fn with_dacl_spawn(mut self, hook: DaclSpawnHook) -> Self {
        self.dacl_spawn = Some(hook);
        self
    }

    /// 注入 MXC 护栏后端 spawn hook（跨平台 + gateway 装配侧；见
    /// [`ExecutorChannel::mxc_spawn`]）。装配铁律：backend="mxc" 时不注入
    /// start_exe / dacl_spawn。
    pub fn with_mxc_spawn(mut self, hook: MxcSpawnHook) -> Self {
        self.mxc_spawn = Some(hook);
        self
    }

    /// 注入知识库子进程重定向配置路径（天工系统 v1 第三轮横扫
    /// 2026-11-27；见 [`ExecutorChannel::knowledge_config_path`]）。gateway
    /// 装配侧（exec_world）从知识库句柄派生注入；测试/裸构造默认 None
    /// （子进程不重定向，现状不变）。Option 形态（与 `with_deny_patterns`
    /// 家族一致）——装配值本就是「句柄派生、None 合法」的透传。
    pub fn with_knowledge_config_path(mut self, path: Option<PathBuf>) -> Self {
        self.knowledge_config_path = path;
        self
    }

    /// 注入可验证凭据签发钩子（#32，2026-12-05；gateway 装配侧 exec_world
    /// 与 runtime persistent 装配各一份；见 [`ExecutorChannel::credential_issuer`]
    /// 与 [`CredentialIssuer`]）。注入即代表「本次 spawn 必须带凭据」——
    /// 签发失败在 `env_pairs` 强形态下让全部传输路径共同拒绝执行。
    pub fn with_credential_issuer(mut self, issuer: CredentialIssuer) -> Self {
        self.credential_issuer = Some(issuer);
        self
    }

    /// Windows dispatch 通道判定（纯函数，单测可达）——盒 wrap 缺位
    /// 且用户态 fallback 判定可顶 → stdio + 用户态标记（子进程自装 ACL）；
    /// 其余（盒在场 / 未注入 / 判定 false）→ 管道（现状）。
    #[cfg(windows)]
    pub(crate) fn picks_stdio_userland_fallback(&self) -> bool {
        self.start_exe.is_none() && self.userland_fallback.as_ref().is_some_and(|f| f())
    }

    /// 子进程 env 注入（stdio / 管道 / DACL / mxc 四条 spawn 路径同源——
    /// 单一真相源；DACL/mxc 路径在此基础上再叠 backend 标记，见
    /// [`Self::spawn_and_call_dacl`] / [`Self::spawn_and_call_mxc`]）。
    ///
    /// **fallible 强形态（#32，2026-12-05）**：凭据签发钩子在场时本函数
    /// 追加凭据 env 对，签发失败 → `Err`（fail-closed）。强形态的目的是
    /// 结构性防遗漏——每条 spawn 路径（含未来新增的第 5 条）要么拿到完整
    /// env（含凭据）要么共同失败，不存在「新路径忘带凭据 env」的静默旁路。
    fn env_pairs(&self) -> Result<Vec<(String, String)>, String> {
        let mut env = vec![
            ("NEMESISBOT_ROLE".to_string(), "executor".to_string()),
            (
                "NEMESISBOT_EXECUTOR_WORKSPACE".to_string(),
                self.workspace.clone(),
            ),
        ];
        // /：租约透传（true 时才设——省 env 不含语义，子进程缺省 false）。
        if self.lease_child {
            env.push(("NEMESISBOT_LEASE".to_string(), "1".to_string()));
        }
        if let Some(home) = &self.home {
            env.push((
                "NEMESISBOT_EXECUTOR_HOME".to_string(),
                home.to_string_lossy().into_owned(),
            ));
        }
        // BUG 修复：围栏 restrict 镜像透传——只在 false 时设
        // `NEMESISBOT_EXECUTOR_RESTRICT=0`（省 env 不含语义，子进程缺省
        // true = 旧行为：老网关/裸构造 spawn 的子进程围栏逐字节不变）。
        // 主进程 restrict=false 时子进程围栏同相放开（两侧同源 config，
        // 装配期钉死），不再出现「用户关了 restrict、gateway 侧放行、
        // executor 子进程仍拒写界外」的分叉。
        if !self.restrict_child {
            env.push(("NEMESISBOT_EXECUTOR_RESTRICT".to_string(), "0".to_string()));
        }
        // 审计面日志树保护镜像：只在 false 时设（省 env 不含语义，子进程
        // 缺省 true = 主 ws 形态旧行为）。
        if !self.protect_log_tree_child {
            env.push(("NEMESISBOT_PROTECT_LOG_TREE".to_string(), "0".to_string()));
        }
        // 实例治理配置树保护镜像（BUG-20261213-049）：只在 false 时设
        // `NEMESISBOT_PROTECT_CONFIG_TREE=0`（省 env 不含语义，子进程缺省
        // true = 主 ws 形态旧行为）。
        if !self.protect_config_tree_child {
            env.push((
                "NEMESISBOT_PROTECT_CONFIG_TREE".to_string(),
                "0".to_string(),
            ));
        }
        // 会话独立配置 overlay 守卫镜像（项目会话独立配置分层装载批 2）：
        // 只在有 overlay 路径时设（「缺省不设 env」家族纪律，老网关 spawn
        // 的子进程字节不变）。子进程 exec_worker 据此对同一文件装同款
        // 写删拒守卫——executor 分离形态下守卫两侧同根（开关一侧被绕即
        // 守卫失效，见 protect_overlay_config_child 字段 doc）。
        if let Some(overlay) = &self.protect_overlay_config_child {
            env.push((
                "NEMESISBOT_PROTECT_OVERLAY_CONFIG".to_string(),
                overlay.to_string_lossy().into_owned(),
            ));
        }
        // 围栏第二根透传（平台原生路径分隔符 join；空 = 不设 env——
        // 子进程缺省空 vec，单根行为与旧版逐字节一致）。join 失败（路径
        // 含平台分隔符，如 Windows `;`）= 子进程围栏降级单根（拒绝方向，
        // 不放大可写集），warn 留痕不静默。
        if !self.extra_roots.is_empty() {
            match std::env::join_paths(&self.extra_roots) {
                Ok(joined) => env.push((
                    "NEMESISBOT_EXECUTOR_EXTRA_ROOTS".to_string(),
                    joined.to_string_lossy().into_owned(),
                )),
                Err(e) => {
                    tracing::warn!("[Executor] extra_roots env 编码失败（子进程围栏降级单根）: {e}")
                }
            }
        }
        // 读族专属放行根透传（goal 系统⑤镜像，2026-12-25 复审残留缺口
        // 修复）：只在非空时设（「缺省不设 env」家族纪律）。join 失败 =
        // 子进程围栏无读根（拒绝方向，不放大读面），warn 留痕不静默。
        if !self.read_extra_roots.is_empty() {
            match std::env::join_paths(&self.read_extra_roots) {
                Ok(joined) => env.push((
                    "NEMESISBOT_EXECUTOR_READ_EXTRA_ROOTS".to_string(),
                    joined.to_string_lossy().into_owned(),
                )),
                Err(e) => {
                    tracing::warn!("[Executor] read_extra_roots env 编码失败（子进程无读根）: {e}")
                }
            }
        }
        // exec deny 自定义词表透传（2026-11-08 接线激活）：只在
        // 自定义激活形态注入（装配侧 with_deny_patterns 已折算）。
        // 分隔符 = \x1f（ASCII unit separator）——regex 词表不含控制字符，
        // join/parse 无歧义。缺席 = 子进程按内置默认词表装配（两侧一致）。
        if let Some(patterns) = &self.deny_patterns_child {
            env.push((
                "NEMESISBOT_EXECUTOR_DENY_PATTERNS".to_string(),
                patterns.join("\u{1f}"),
            ));
        }
        // 知识库子进程重定向透传（天工系统 v1 第三轮横扫 2026-11-27）：
        // 只在有配置路径时设（「缺省不设 env」家族纪律，老网关 spawn 的
        // 子进程字节不变）。子进程 exec_worker 据此构造 KnowledgeHandle
        // 接进工具注册——四文件工具的项目视角路径重定向在子进程真实发生。
        if let Some(kp) = &self.knowledge_config_path {
            env.push((
                "NEMESISBOT_EXECUTOR_KNOWLEDGE_CONFIG".to_string(),
                kp.to_string_lossy().into_owned(),
            ));
        }
        // #32 可验证凭据（2026-12-05）：签发钩子在场 → 追加凭据 env 对
        // （token + 验证公钥，env 名由装配侧闭包统一拼装——本 crate 不依赖
        // nemesis-security）。签发失败 fail-closed：Err 传播到 build_command
        // / 各 spawn 路径 → 拒绝执行（无凭据的 executor 子进程会因双 env
        // 缺席被跳过校验——那是兼容语义，网关侧不得用「签发失败」钻进去）。
        if let Some(issuer) = &self.credential_issuer {
            let pairs = issuer()
                .map_err(|e| format!("executor credential issue failed (fail-closed): {e}"))?;
            env.extend(pairs);
        }
        Ok(env)
    }

    /// Build the spawn command. The wrap is controlled by `start_exe`:
    /// - `Some` → `Start.exe /box:<box> nemesisbot.exe` (.2 real box).
    /// - `None` → `nemesisbot.exe` directly (Layer 1 /.1 transport-only).
    ///
    /// fallible（#32 强形态，见 [`Self::env_pairs`]）：env 组装失败 =
    /// `Err`，spawn 不发生。
    fn build_command(&self) -> Result<Command, String> {
        let mut cmd = if let Some(start) = &self.start_exe {
            let mut c = Command::new(start);
            c.arg(format!("/box:{}", self.box_name));
            // /hide_window → Start.exe passes SW_HIDE to the boxed child's
            // STARTUPINFO (start.cpp:754-759), preventing the console window
            // from flashing on each per-call sandboxed spawn.
            c.arg("/hide_window");
            c.arg(&self.exe_path);
            c
        } else {
            Command::new(&self.exe_path)
        };
        cmd.envs(self.env_pairs()?);
        // Prevent a console window from flashing on each per-call spawn (every
        // tool call spawns a fresh child; without this, Windows pops a black
        // console window that disappears when the child exits).
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        Ok(cmd)
    }

    /// Spawn a child, send one request, read one response, reap.
    pub async fn spawn_and_call(
        &self,
        tool: &str,
        args: &str,
        ctx: &RequestContext,
    ) -> Result<String, String> {
        let request_line = self.build_request_line(tool, args, ctx)?;
        // DACL 定向档 hook 最先询问（kernel 强制写围栏 > 子进程自装完
        // 整性档）。盒 wrap（start_exe）在场时不抢——Sandboxie 是更强档，
        // 这里是结构性防线，选型归 gateway 闭包语义管辖。
        // Ok(None) = 未启用/宽松降级 → 走现状分支（字节不变）；Err =
        // `acl.strict` fail-closed 拒绝。
        if self.start_exe.is_none()
            && let Some(hook) = &self.dacl_spawn
        {
            // BUG-20261207-008:hook 内含秒级阻塞面（整树 ACL 铺设/exec_out
            // 清扫），async 上下文守卫 offload——spawn_fn 事务已在
            // spawn_and_call_dacl 的 spawn_blocking 包裹，问询侧同样不让渡
            // 会阻塞 tokio worker。
            let hook = Arc::clone(hook);
            match nemesis_utils::blocking::run_off_worker(move || hook()) {
                Ok(Some(spawn_fn)) => {
                    return self
                        .spawn_and_call_dacl(spawn_fn, &request_line, tool)
                        .await;
                }
                Ok(None) => {}
                Err(reason) => {
                    tracing::warn!("[Executor] acl.strict refusing '{tool}': {reason}");
                    return Err(format!(
                        "executor.acl strict (fail-closed): {reason} — refusing to \
                         run '{tool}' without the workspace-dacl fence"
                    ));
                }
            }
        }
        if (self.sandbox_probe)() {
            // 严格模式（fail-closed）：本次调用要求沙盒（sandbox_probe
            // 为 true），先过严格闸门——不过则拒绝执行，绝不静默降级成无盒。
            // 闸门内部 live 读 executor.strict：false 时秒过（现状字节不变）。
            if let Some(gate) = &self.strict_gate
                && let Err(reason) = gate()
            {
                tracing::warn!(
                    "[Executor] strict mode refusing '{tool}': sandbox required \
                         but unavailable: {reason}"
                );
                return Err(format!(
                    "strict mode (fail-closed): executor.sandbox=true but the \
                         sandbox backend is unavailable ({reason}) — refusing to run \
                         '{tool}' unsandboxed"
                ));
            }
            // MXC 护栏后端 hook（跨平台，选型在 hook 内部 live 读
            // executor.backend）。Ok(None)=非 mxc → 走 Sandboxie 管道 /
            // 用户态平台分支（字节不变）；Err=选了 mxc 但不可用 → fail-closed
            // （诚实拒绝——opt-in 无降级链，降级 = 对用户撒谎）。
            if let Some(hook) = &self.mxc_spawn {
                match hook() {
                    Ok(Some(spawn_fn)) => {
                        return self.spawn_and_call_mxc(spawn_fn, &request_line, tool).await;
                    }
                    Ok(None) => {}
                    Err(reason) => {
                        tracing::warn!("[Executor] backend=mxc refusing '{tool}': {reason}");
                        return Err(format!(
                            "executor.backend=mxc unavailable (fail-closed): {reason} — \
                             切回 executor.backend=\"auto\" 并重启 Bot，或到沙盒页 \
                             MXC 面板的检测详情排查环境"
                        ));
                    }
                }
            }
            #[cfg(windows)]
            {
                // 盒 wrap 缺位且 gateway 选型判定「用户态
                // ACL 档可顶」→ 降级不走裸 spawn（无盒），改走 stdio +
                // 用户态标记——子进程 engage 按 executor.backend 选型自装
                // ACL 完整性围栏（恒 Partial，实验档）。未注入/false = 现状
                // 字节不变。注意 strict 闸门在上面已跑过且仍只认 Sandboxie
                // 引擎（ACL 不算 strict 合格沙盒）。
                if self.picks_stdio_userland_fallback() {
                    return self.spawn_and_call_stdio(tool, &request_line, true).await;
                }
                return self.spawn_and_call_pipe(tool, &request_line).await;
            }
            #[cfg(not(windows))]
            {
                // non-Windows userland sandbox (landlock 优先 / bwrap 兜底，
                // 见 nemesis_sandbox::backend)。与 Sandboxie 不同，用户态后端不
                // 改变 stdio 通路——子进程（exec_worker）看到 env 标记后在启动时
                // 对自身装上限制（自装式），stdio 传输照常。降级语义在子进程侧：
                // 后端不可用 → warn + 无盒继续（fail-open 默认；strict=true 时
                // gateway 侧闸门已在上面拒绝 + 子进程侧 engage 同样拒绝，双保险）。
                return self.spawn_and_call_stdio(tool, &request_line, true).await;
            }
        }
        self.spawn_and_call_stdio(tool, &request_line, false).await
    }

    fn build_request_line(
        &self,
        tool: &str,
        args: &str,
        ctx: &RequestContext,
    ) -> Result<String, String> {
        let context_value =
            serde_json::to_value(ctx).map_err(|e| format!("serialize context: {e}"))?;
        // per-call = v1 线形态（v/call_id 空值跳序列化，字节与历史一致）。
        let request = ExecutorRequestRef {
            v: 0,
            call_id: "",
            tool,
            args,
            context: context_value,
        };
        let mut line = serde_json::to_string(&request)
            .map_err(|e| format!("serialize executor request: {e}"))?;
        line.push('\n');
        Ok(line)
    }

    fn parse_response(resp_line: &str) -> Result<String, String> {
        let resp: ExecutorResponseWire =
            serde_json::from_str(resp_line).map_err(|e| format!("parse executor response: {e}"))?;
        if resp.ok {
            Ok(resp.result)
        } else if resp.error.is_empty() {
            Err("executor returned an error".to_string())
        } else {
            Err(resp.error)
        }
    }

    /// Drain child stderr in the background and retain the tail for failure
    /// diagnostics. 实现收编到 [`StderrTail`]（per-call 与 persistent
    /// 会话共用统一定义）。
    fn drain_stderr(child: &mut tokio::process::Child) -> StderrTail {
        StderrTail::spawn(child.stderr.take())
    }

    /// per-call 响应行带帽读（stdio 与 pipe 读侧统一形态；BUG-20261126-090）。
    ///
    /// `None` = 纯 EOF（对端未产出任何行——调用方按「无响应退出」处理）；
    /// `Some((line, truncated))` = 一行就绪（含 EOF 收尾的部分行），
    /// `truncated` = 行超 `cap` 被截断（前 `cap` 字节保留，剩余字节静默
    /// 丢弃直到行尾/EOF——毒丸行不再进内存，游标落在行尾后）。行字节收齐
    /// 后一次性 lossy 转换（分块 lossy 劈多字节字符的纪律见 line_cap 模块）。
    ///
    /// 帽 = 协议帧契约 [`MAX_FRAME_BYTES`]（thin crate 单一真相源；合法
    /// 响应 = 单工具结果，exec 输出帽 10K 量级，远低于帧帽）。对手模型 =
    /// 执行体隔离自身要防的对手（thin crate MAX_FRAME_BYTES 注释同款）：
    /// 执行体进程内失控代码（exec 命令同权限可注入 executor 进程）或被
    /// 替换的二进制可向 gateway-facing 写端灌无换行巨行——裸
    /// `lines().next_line()` 无界积累即可打爆 gateway 内存（同族先例：
    /// stderr 64KB 帽 = BUG-20261122-020；mxc 响应行 64KB 帽；persistent
    /// /VM = MAX_FRAME_BYTES）。`cap` 参数化仅为测试注入小帽。
    async fn read_resp_line_capped<R>(
        reader: &mut R,
        cap: usize,
    ) -> std::io::Result<Option<(String, bool)>>
    where
        R: tokio::io::AsyncBufRead + Unpin,
    {
        let Some((mut raw, truncated)) =
            nemesis_utils::line_cap::read_line_capped(reader, cap).await?
        else {
            return Ok(None);
        };
        if raw.last() == Some(&b'\n') {
            raw.pop();
        }
        if raw.last() == Some(&b'\r') {
            raw.pop();
        }
        let line = String::from_utf8_lossy(&raw).into_owned();
        Ok(Some((line, truncated)))
    }

    /// stdio transport (sandbox=false, or non-Windows userland sandbox): write
    /// stdin, read stdout. `userland_sandbox` sets the env marker the child
    /// (`exec_worker`) reads at startup to self-apply landlock/bwrap.
    async fn spawn_and_call_stdio(
        &self,
        tool: &str,
        request_line: &str,
        userland_sandbox: bool,
    ) -> Result<String, String> {
        let mut cmd = self.build_command()?;
        if userland_sandbox {
            cmd.env("NEMESISBOT_EXECUTOR_SANDBOX", "1");
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // 异常路径兜底：future 被取消（estop 中断/调用方 drop）时 Child 随
        // 之 drop——kill_on_drop 保证不留活孤儿进程（有序路径已在收尾
        // start_kill + wait，此开关不生效，无副作用）。
        cmd.kill_on_drop(true);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn executor child: {e}"))?;
        let stderr_tail = Self::drain_stderr(&mut child);

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "executor child has no stdout".to_string())?;
        // 读侧带帧帽（BUG-20261126-090）：超帽巨行诚实截断报错，不无界积累。
        let mut reader = BufReader::new(stdout);
        // BUG-20261204-004 横向（CDP send 无界同族）：请求写入与读响应同罩
        // per-call 超时——旧形态 write_all/flush 在超时罩外，子进程初始化
        // 挂死（AV 扫描/loader 锁）不读 stdin 且请求行超管道缓冲（>64KB）
        // 时永久阻塞，读侧超时永不开始。写入错误仍静默忽略（子进程早死
        // = 读侧 EOF 诚实报错，同旧形态）。
        let mut stdin = child.stdin.take();
        let outcome = tokio::time::timeout(self.timeout, async {
            if let Some(s) = stdin.as_mut() {
                let _ = s.write_all(request_line.as_bytes()).await;
                let _ = s.flush().await;
            }
            drop(stdin); // EOF 信号（子进程读循环依赖），读响应前必达。
            Self::read_resp_line_capped(&mut reader, MAX_FRAME_BYTES).await
        })
        .await;
        let (resp_line, resp_truncated) = match outcome {
            Err(_) => {
                let _ = child.start_kill();
                return Err(format!(
                    "executor timed out after {:?} (tool={tool})",
                    self.timeout
                ));
            }
            Ok(Err(e)) => {
                let _ = child.start_kill();
                return Err(format!("read executor response: {e}"));
            }
            Ok(Ok(None)) => {
                let _ = child.start_kill();
                // 带退出状态 + stderr tail（静默死亡=panic/OOM/启动失败的
                // 唯一诊断面；DACL 路径同款格式）。
                let status = child.wait().await;
                return Err(format!(
                    "executor child exited without a response (tool={tool}, \
                     exit={:?}); stderr: {}",
                    status.map(|s| s.to_string()),
                    stderr_tail.snapshot()
                ));
            }
            Ok(Ok(Some(pair))) => pair,
        };

        let _ = child.wait().await;
        if resp_truncated {
            return Err(format!(
                "executor response line exceeded the frame cap ({MAX_FRAME_BYTES} bytes, \
                 tool={tool}) — protocol breach, truncated instead of unbounded accumulation"
            ));
        }
        Self::parse_response(&resp_line)
    }

    /// DACL 定向档 spawn 事务：gateway 注入的 [`DaclSpawnFn`] 内部
    /// 完成 write-restricted 令牌铸造 + `CreateProcessAsUserW` + stdio 往返
    /// （同步 FFI——这里 `spawn_blocking` 包住，不占 async 线程）。请求行与
    /// env 走 [`Self::env_pairs`] 同源，额外注入：
    /// - `NEMESISBOT_EXECUTOR_SANDBOX=1`：两层叠加（推荐档，设计）——
    ///   子进程照常自装完整性标签，父进程再罩受限令牌写围栏；
    /// - `NEMESISBOT_SANDBOX_BACKEND=workspace-dacl`：拒绝台账 backend 标签
    ///   证据化（与 Start.exe wrap 注入 "sandboxie" 同一约定）。
    ///
    /// spawn 形态为 `DETACHED_PROCESS`（闭包层职责）：受限令牌下**新**
    /// console 分配必死 0xC0000142（nemesis-sandbox token.rs 模块文档实证），
    /// executor 协议 stdio 全管道无需 console。
    async fn spawn_and_call_dacl(
        &self,
        spawn_fn: DaclSpawnFn,
        request_line: &str,
        tool: &str,
    ) -> Result<String, String> {
        let mut env_extra = self.env_pairs()?;
        env_extra.push(("NEMESISBOT_EXECUTOR_SANDBOX".to_string(), "1".to_string()));
        env_extra.push((
            "NEMESISBOT_SANDBOX_BACKEND".to_string(),
            "workspace-dacl".to_string(),
        ));
        let req = DaclSpawnRequest {
            exe: self.exe_path.clone(),
            args: Vec::new(),
            env_extra,
            request_line: request_line.to_string(),
            timeout: self.timeout,
        };
        let outcome = tokio::task::spawn_blocking(move || spawn_fn(req))
            .await
            .map_err(|e| format!("dacl spawn task join error (tool={tool}): {e}"))?
            .map_err(|e| format!("dacl spawn transaction failed (tool={tool}): {e}"))?;
        match outcome.response {
            Some(line) => {
                // 响应行超帧帽 = 协议失步（BUG-20261126-090，DACL 读侧
                // drain_first_line_capped 已截断记账）——诚实拒绝不解析。
                if outcome.response_truncated {
                    return Err(format!(
                        "executor response line exceeded the frame cap ({MAX_FRAME_BYTES} bytes, \
                         tool={tool}) — protocol breach, truncated instead of unbounded accumulation"
                    ));
                }
                Self::parse_response(&line)
            }
            None => Err(format!(
                "executor (workspace-dacl) exited without a response \
                 (exit={:?}, tool={tool}); stderr: {}",
                outcome.exit_code, outcome.stderr_tail
            )),
        }
    }

    /// MXC 护栏后端事务（跨平台）：容器内 spawn 子进程 + 同一协议行 stdio
    /// 往返。**不带** `NEMESISBOT_EXECUTOR_SANDBOX` 标记——MXC 围栏是外部
    /// 的（容器级），子进程不再自装 landlock/bwrap（见 [`MxcSpawnRequest`]）。
    async fn spawn_and_call_mxc(
        &self,
        spawn_fn: MxcSpawnFn,
        request_line: &str,
        tool: &str,
    ) -> Result<String, String> {
        let home = self.home.clone().ok_or_else(|| {
            "mxc spawn requires home (assembly omitted it — bare test \
                            construct?)"
                .to_string()
        })?;
        // 拒绝台账 backend 标签（审查三轮补齐）：stdio 路径 "sandboxie"、
        // DACL 路径 "workspace-dacl" 同一约定——MXC 拦截在台账里也要有归因。
        let mut env_extra = self.env_pairs()?;
        env_extra.push(("NEMESISBOT_SANDBOX_BACKEND".to_string(), "mxc".to_string()));
        let req = MxcSpawnRequest {
            exe: self.exe_path.clone(),
            env_pairs: env_extra,
            working_dir: PathBuf::from(&self.workspace),
            home,
            extra_roots: self.extra_roots.clone(),
            read_extra_roots: self.read_extra_roots.clone(),
            request_line: request_line.to_string(),
            timeout: self.timeout,
        };
        // 客户端超时兜底（与 stdio 路径的 tokio::time::timeout 同语义）：
        // 引擎按 request.timeout_ms 执行并杀树，但「引擎失灵」不是零概率——
        // 客户端再兜一层（+10s 宽限），超时诚实返回 Err（不静默放行无响应
        // 调用）。**泄漏边界（诚实注记，2026-11-16 第四轮复审）**：
        // spawn_blocking 线程无法中止（Rust 语义）——「有慢输出」类子进程由
        // mxc_backend read-first 的 read_line 自然收口（引擎 wait 杀树生效）；
        // 「永不产出」类 read_line 永久阻塞 → wait 永不进入 → 引擎超时不兑现，
        // 线程+容器进程活到网关进程重启（PSEC kill-on-close 随进程死亡回收）。
        // 主链路 Err 兜底不受影响；泄漏是资源占用非安全缺口（容器围栏仍有效）。
        let join = tokio::task::spawn_blocking(move || spawn_fn(req));
        let outcome = tokio::time::timeout(self.timeout + std::time::Duration::from_secs(10), join)
            .await
            .map_err(|_| {
                format!(
                    "mxc spawn transaction timed out (tool={tool}, timeout={:?}+10s) — \
                     MXC 引擎超时未兑现，请检查容器内子进程行为",
                    self.timeout
                )
            })?
            .map_err(|e| format!("mxc spawn task join error (tool={tool}): {e}"))?
            .map_err(|e| format!("mxc spawn transaction failed (tool={tool}): {e}"))?;
        match outcome.response {
            Some(line) => Self::parse_response(&line),
            None => Err(format!(
                "executor (mxc) exited without a response (exit={:?}, tool={tool}); \
                 stderr: {}",
                outcome.exit_code, outcome.stderr_tail
            )),
        }
    }

    /// Named-pipe transport (sandbox=true)..1: works with or without the box
    /// — `start_exe=None` spawns directly (transport test); `start_exe=Some`
    /// wraps with Start.exe (real box,.2).
    #[cfg(windows)]
    async fn spawn_and_call_pipe(&self, tool: &str, request_line: &str) -> Result<String, String> {
        use crate::executor_pipe;

        let id = executor_pipe::unique_pipe_id();
        let pipe = executor_pipe::pipe_name(&id);

        // 1. Create the named pipe BEFORE spawn so the child can connect to it.
        let server = executor_pipe::create_server(&pipe)
            .map_err(|e| format!("create executor pipe: {e}"))?;

        // 2. Spawn the child with the pipe env. stdio is unused for transport
        //    (the pipe carries the JSON); null stdin/stdout, piped stderr for
        //    diagnosis.
        let mut cmd = self.build_command()?;
        cmd.env("NEMESISBOT_EXECUTOR_PIPE", &pipe)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        // 台账标签证据化：PIPE 传输 ≠ 盒内。只有真盒（Start.exe wrap）才注入
        // sandboxie 后端名，exec_worker 据此记拒绝台账——无盒 PIPE 传输
        // （transport test / 降级装配）不冒标（标签与 `NEMESISBOT_SANDBOX_
        // BACKEND` 既有语义同源：bwrap reexec 盒内实例同样用 env 注入后端名）。
        if self.start_exe.is_some() {
            cmd.env("NEMESISBOT_SANDBOX_BACKEND", "sandboxie");
        }
        // 同上：异常 drop 兜底杀子进程（有序路径显式 kill+wait 不受影响）。
        cmd.kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn executor child: {e}"))?;
        let stderr_tail = Self::drain_stderr(&mut child);

        // 3. Wait for the child to connect — 装配纪律：等待循环耦合子进程
        //    存活断言（child 启动即崩 = 立即报退出码 + stderr 现场，不傻等
        //    满 30s 超时）。connect 探针幂等可重入（NamedPipeServer::connect
        //    cancel-safe），单次尝试限窗 500ms，超窗下轮重试；connect 的 io
        //    错误按「本轮未就绪」重试（客户端连上又消失等病态形态最终落
        //    Timeout/ChildDied，主失败面 child 早死由存活断言即时收口）。
        //    server 挂 Arc<tokio Mutex>：poll 闭包每次 clone 一个 owned Arc
        //    进 async 块（&mut 借闭包状态的 future 会挂 FnMut 逃逸），等待
        //    结束后写/读路径经锁 guard 使用同一句柄。
        let server = std::sync::Arc::new(tokio::sync::Mutex::new(server));
        let connect_result = {
            let poll_server = server.clone();
            let mut poll = move || {
                let srv = poll_server.clone();
                async move { srv.lock().await.connect().await.ok() }
            };
            let mut aliveness = || {
                let death = match child.try_wait() {
                    Ok(Some(status)) => Some(format!(
                        "exit code: {}, stderr: {}",
                        status
                            .code()
                            .map(|c| c.to_string())
                            .unwrap_or_else(|| status.to_string()),
                        stderr_tail.snapshot()
                    )),
                    Ok(None) => None,
                    Err(e) => Some(format!("status check failed: {e}")),
                };
                std::future::ready(death)
            };
            nemesis_utils::wait_ready::wait_for_ready(
                Duration::from_millis(500),
                Duration::from_secs(30),
                &mut poll,
                &mut aliveness,
            )
            .await
        };
        match connect_result {
            Ok(()) => {}
            Err(nemesis_utils::wait_ready::ReadyError::ChildDied { detail }) => {
                let _ = child.start_kill();
                return Err(format!(
                    "executor child exited while connecting to pipe (tool={tool}, {detail})"
                ));
            }
            Err(nemesis_utils::wait_ready::ReadyError::Timeout) => {
                let _ = child.start_kill();
                return Err(format!(
                    "executor child did not connect to pipe within 30s (tool={tool})"
                ));
            }
        }

        // 4+5. BUG-20261204-004 横向（CDP send 无界同族）：请求写入与读响应
        // 同罩 per-call 超时——旧形态 write_all/flush 在超时罩外，executor
        // 子进程连上管道后挂死（初始化卡住不读请求）且请求行超管道缓冲时
        // 永久阻塞，读侧超时永不开始。
        let read_out = {
            let mut srv = server.lock().await;
            tokio::time::timeout(self.timeout, async {
                srv.write_all(request_line.as_bytes())
                    .await
                    .map_err(|e| format!("write executor pipe: {e}"))?;
                srv.flush()
                    .await
                    .map_err(|e| format!("flush executor pipe: {e}"))?;
                let mut reader = BufReader::new(&mut *srv);
                Self::read_resp_line_capped(&mut reader, MAX_FRAME_BYTES)
                    .await
                    .map_err(|e| format!("read executor pipe: {e}"))
            })
            .await
        };
        let (resp_line, resp_truncated) = match read_out {
            Err(_) => {
                let _ = child.start_kill();
                return Err(format!(
                    "executor timed out after {:?} (tool={tool})",
                    self.timeout
                ));
            }
            Ok(Err(e)) => {
                let _ = child.start_kill();
                return Err(e);
            }
            Ok(Ok(None)) => {
                let _ = child.start_kill();
                // 带退出状态 + stderr tail（静默死亡=panic/OOM/启动失败的
                // 唯一诊断面；stdio 路径同款格式）。
                let status = child.wait().await;
                return Err(format!(
                    "executor child closed pipe without a response (tool={tool}, \
                     exit={:?}); stderr: {}",
                    status.map(|s| s.to_string()),
                    stderr_tail.snapshot()
                ));
            }
            Ok(Ok(Some(pair))) => pair,
        };

        // 6. Close our end so the child's loop sees EOF and exits; then reap.
        //    (The per-call child loops waiting for the next request; without
        //    closing the pipe it would block forever and child.wait() hangs.)
        drop(server);
        let _ = child.wait().await;
        if resp_truncated {
            return Err(format!(
                "executor response line exceeded the frame cap ({MAX_FRAME_BYTES} bytes, \
                 tool={tool}) — protocol breach, truncated instead of unbounded accumulation"
            ));
        }
        Self::parse_response(&resp_line)
    }
}

// ---------------------------------------------------------------------------
// persistent 子进程的 env 白名单 + home 重定向
// ---------------------------------------------------------------------------

/// persistent（常驻）执行体子进程的 env 白名单——常驻 spawn 走
/// `Command::env_clear()` 后只回填本表内的宿主变量 + 显式注入项（workspace /
/// home / agent id / browser profile 等），宿主凭据（`*_API_KEY` / `*_TOKEN`
/// 及其余一切不在表内的变量）对常驻 agent 不可见。per-call 路径不消费本表
/// （env_clear 是 persistent 专属形态，v1 线零变化）。
///
/// 白名单只收「OS 运行时基线」：shell / 编译器 / 解释器能启动的最低需求 +
/// 本机身份定位符。刻意**不收**：
/// - 凭据类（`*_API_KEY` / `*_TOKEN` / `*_SECRET`——白名单语义本身即闸：
///   不在表内即剥，不依赖名字模式猜测）；
/// - `NEMESISBOT_*`（workspace / home / role 等由 spawn 侧显式注入；宿主的
///   `NEMESISBOT_HOME` 语义指向宿主工作区，对 agent home 是错的，必须剥）；
/// - home 族（`USERPROFILE` / `HOME` / `APPDATA` / `LOCALAPPDATA` / `XDG_*`
///   ——persistent 模式重定向到 agent home，见 [`home_redirect_env_pairs`]，
///   不从宿主继承宿主值）。
pub const EXECUTOR_ENV_ALLOWLIST: &[&str] = &[
    // 可执行定位器
    "PATH",
    "PATHEXT",
    // Windows 系统基线（工具链 / 子进程探测最低需求）
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "OS",
    // 本机身份定位符（主机名输出 / 工具链探测需要）
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
    // 临时目录（OS 惯例跨进程共享，非凭据面；持久模式不重定向）
    "TEMP",
    "TMP",
    // Unix 基线
    "LANG",
    "LC_ALL",
    "TERM",
];

/// 单个 env 键是否在白名单内。Windows env 名大小写不敏感（`Path`/`path`/
/// `PathExt` 都是同一个变量），按忽略大小写匹配；非 Windows 精确匹配。
pub fn env_allowlisted(key: &str) -> bool {
    #[cfg(windows)]
    {
        EXECUTOR_ENV_ALLOWLIST
            .iter()
            .any(|a| a.eq_ignore_ascii_case(key))
    }
    #[cfg(not(windows))]
    {
        EXECUTOR_ENV_ALLOWLIST.contains(&key)
    }
}

/// 从宿主 env 迭代里过白名单（persistent spawn 的 `env_clear()` 回填面）。
/// 纯函数（消费任意迭代器）——测试无需进程级 env 竞态。
pub fn filter_env_allowlist<I>(vars: I) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (String, String)>,
{
    vars.into_iter()
        .filter(|(k, _)| env_allowlisted(k))
        .collect()
}

/// 宿主 env 的标准收集形态（`filter_env_allowlist` 的喂入面单一来源）：
/// `vars_os` + `to_string_lossy`。禁裸 `std::env::vars()`——任一变量名/值
/// 非 valid Unicode 时当场 panic（Windows 环境块允许非配对代理项码元，
/// BUG-20261125-014 同族）：persistent spawn 线程会反复炸。白名单语义下
/// 非法变量本就会被丢弃，lossy 只影响假想的白名单收录形态，合法 env 零
/// 行为差异。
pub fn env_vars_lossy() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os().map(|(k, v)| {
        (
            k.to_string_lossy().into_owned(),
            v.to_string_lossy().into_owned(),
        )
    })
}

/// persistent 模式的 home 族重定向对：agent home 就是子进程的「家」——
/// `HOME` / `USERPROFILE` 直指 agent home，应用配置/数据目录（APPDATA、
/// XDG_*）落进 home 的常规子目录。浏览器身份由此天然隔离在 home 内。
pub fn home_redirect_env_pairs(home: &Path) -> Vec<(String, String)> {
    let home_str = home.to_string_lossy().into_owned();
    let mut v = vec![("HOME".to_string(), home_str.clone())];
    #[cfg(windows)]
    {
        let join = |rel: &str| home.join(rel).to_string_lossy().into_owned();
        v.push(("USERPROFILE".to_string(), home_str));
        v.push(("APPDATA".to_string(), join("AppData/Roaming")));
        v.push(("LOCALAPPDATA".to_string(), join("AppData/Local")));
    }
    #[cfg(not(windows))]
    {
        let join = |rel: &str| home.join(rel).to_string_lossy().into_owned();
        v.push(("XDG_CONFIG_HOME".to_string(), join(".config")));
        v.push(("XDG_DATA_HOME".to_string(), join(".local/share")));
        v.push(("XDG_CACHE_HOME".to_string(), join(".cache")));
    }
    v
}

// ---------------------------------------------------------------------------
// Persistent route — resident executor attachment point
// ---------------------------------------------------------------------------

/// 常驻执行体调用的分型错误。语义边界只有一条线：**调用有没有发生**。
/// `Unavailable` = 调用未发生（实体未就绪 / 槽满 / spawn 失败在握手前）；
/// `ToolFailed` = 调用已送达执行体（可能已有副作用），回落会造成重复执行——
/// 必须原样上抛。这是 supervisor 侧 `SupervisorError` 的 agent crate 侧镜像
/// （nemesis-agent 不依赖 nemesisbot，依赖倒置：trait 定义在本 crate，bot 侧
/// 实现）。
///
/// 回落策略由错误**携带**（`host_fallback` 位）——只有产生
/// 错误的执行体自己知道当时路由到哪个后端：process 档宿主同文件视图，回落
/// 语义安全；vm 档 guest 异文件视图，静默落宿主 = 在不同文件视图上执行 =
/// 文件视图切换正确性 bug，必须禁。路由层无权代答（静态判断做不到——
/// `PersistentRoute` 是单路由服务双档位）。
#[derive(Debug, Clone)]
pub enum PersistentCallError {
    /// 调用未发生。`host_fallback = true` → 可回落 per-call 宿主路径；
    /// `false` → 不得回落（当前后端与宿主文件视图不同，回落即文件视图
    /// 切换），调用方上抛诚实错误。
    Unavailable {
        message: String,
        host_fallback: bool,
    },
    /// （三轮复评）：身份生命周期已终结（删除/注销/代次失效）
    /// 的拒绝——调用未发生**且**该身份不该再执行任何工具。与 `Unavailable`
    /// 的区别：即便宿主同文件视图（process 档）也**禁止回落**——回落 =
    /// 已删身份的工具在宿主照常执行（探针实证的事故面）。调用方必须终止
    /// 本次调用。
    LifecycleRejected(String),
    /// 调用已尝试（可能已有副作用）——绝不回落，原样上抛。
    ToolFailed(String),
}

impl std::fmt::Display for PersistentCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable { message, .. } => {
                write!(f, "persistent executor unavailable: {message}")
            }
            Self::LifecycleRejected(m) => {
                write!(f, "persistent executor lifecycle rejected: {m}")
            }
            Self::ToolFailed(m) => write!(f, "persistent executor call failed: {m}"),
        }
    }
}

/// 常驻执行体的抽象（依赖倒置）。生产实现 = nemesisbot 侧
/// `AgentRuntimeSupervisor`（按 agent_id 复用常驻子进程 + journal 语义）。
#[async_trait]
pub trait PersistentExecutor: Send + Sync {
    /// 在 `agent_id` 的常驻执行体内执行一次工具调用。`exec_root` 是本次
    /// 调用的工作区锚（main=workspace / project=项目目录 / selfbuilt=home，
    /// 来自 agents 表记录——统一定义），监督器 spawn 时写进子进程 env。
    async fn execute_persistent(
        &self,
        agent_id: &str,
        exec_root: &std::path::Path,
        tool: &str,
        args: &str,
        context: &RequestContext,
    ) -> Result<String, PersistentCallError>;
}

/// 挂在 [`RemoteExecutorTool`] 上的常驻路由：agent 身份惰性解析 +
/// 常驻执行体句柄。`resolve` 在**每次工具调用时**执行（loop 建成早于实体
/// seed——首次 boot 时装配完成时 agents 表还没种，静态绑定必空）；返回
/// `None` = 实体未就绪，调用方回落 per-call 路径。
#[derive(Clone)]
pub struct PersistentRoute {
    /// 返回 `(agent_id, exec_root)`；None = 实体未就绪 → per-call 回落。
    pub resolve: std::sync::Arc<dyn Fn() -> Option<(String, std::path::PathBuf)> + Send + Sync>,
    pub executor: std::sync::Arc<dyn PersistentExecutor>,
}

// ---------------------------------------------------------------------------
// RemoteExecutorTool — the Tool the agent loop sees
// ---------------------------------------------------------------------------

/// Gateway-side bridge: a normal `Tool` to the agent loop, but `execute()` is
/// proxied to an executor child. Metadata + `preview` delegate to the wrapped
/// local impl, so the LLM sees identical schemas and the checkpoint safety net
/// still snapshots file writes.
///
/// `persistent` 有值时 execute 先询问常驻路由（身份解析成功 → 常驻
/// 执行体；`Unavailable` → 回落本通道 per-call 链；`ToolFailed` → 原样上抛
/// 不回落）。per-call 路径行为与前逐字节一致（回落即兼容）。
pub struct RemoteExecutorTool {
    name: String,
    local: Box<dyn Tool>,
    channel: std::sync::Arc<ExecutorChannel>,
    persistent: Option<PersistentRoute>,
}

impl RemoteExecutorTool {
    pub fn new(
        name: String,
        local: Box<dyn Tool>,
        channel: std::sync::Arc<ExecutorChannel>,
    ) -> Self {
        Self {
            name,
            local,
            channel,
            persistent: None,
        }
    }

    /// 挂常驻路由（gateway 装配期调用；不挂 = 纯 per-call，行为与
    /// 既有 Layer 1/2 一致）。
    pub fn with_persistent(mut self, route: PersistentRoute) -> Self {
        self.persistent = Some(route);
        self
    }
}

#[async_trait]
impl Tool for RemoteExecutorTool {
    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String> {
        // 常驻路由前置询问：身份解析成功 → 常驻执行体优先。安全 8 层 /
        // estop / plan 模式闸全部在 loop dispatch 层先于本函数执行（构造性
        // 覆盖），常驻调用不构成旁路。
        if let Some(route) = &self.persistent
            && let Some((agent_id, exec_root)) = (route.resolve)()
        {
            match route
                .executor
                .execute_persistent(&agent_id, &exec_root, &self.name, args, context)
                .await
            {
                Ok(out) => return Ok(out),
                Err(PersistentCallError::ToolFailed(e)) => {
                    // 调用已发生（可能已有副作用）——回落会重复执行，原样上抛。
                    return Err(e);
                }
                Err(PersistentCallError::LifecycleRejected(message)) => {
                    // （三轮复评）：身份已终结（删除/注销/代次
                    // 失效）——无论哪个后端档位都终止本次调用，绝不落 per-call
                    // 宿主路径（回落 = 已删身份的工具照常执行）。文案表达生命
                    // 周期拒绝，不再复用「文件视图不同」的档位切换指引。
                    return Err(format!(
                        "persistent executor lifecycle rejected: {message}；\
                         该执行体身份已被删除或注销，本次工具调用终止——\
                         不回落宿主执行"
                    ));
                }
                Err(PersistentCallError::Unavailable {
                    message,
                    host_fallback,
                }) => {
                    if !host_fallback {
                        // 产生错误的执行体声明「宿主回落不安全」（vm 档
                        // guest 异文件视图）——静默落 per-call = 在宿主文件
                        // 视图上执行 = 文件视图切换。上抛诚实错误，附切换
                        // 指引；不 spawn 宿主执行器。
                        return Err(format!(
                            "persistent executor unavailable (host fallback forbidden): {message}；\
                             当前执行档位的后端不可用，不回落宿主（文件视图不同）——\
                             切回 process 档或恢复 VM 后重试"
                        ));
                    }
                    // 调用未发生且宿主同视图——诚实降级到 per-call 路径（兼容
                    // 回退是 PLAN 验收门明文；info 留痕不 warn——回落是设计
                    // 内形态）。
                    tracing::info!(
                        tool = %self.name,
                        agent_id = %agent_id,
                        reason = %message,
                        "persistent executor unavailable; falling back to per-call"
                    );
                }
            }
        }
        self.channel
            .spawn_and_call(&self.name, args, context)
            .await
            .map_err(|e| format!("executor unavailable: {e}"))
    }

    fn set_context(&self, channel: &str, chat_id: &str) {
        self.local.set_context(channel, chat_id);
    }

    fn description(&self) -> String {
        self.local.description()
    }

    fn parameters(&self) -> serde_json::Value {
        self.local.parameters()
    }

    // vault 计划方案 A（2026-11-11）：env 槽凭据注入留在 gateway dispatch
    // （子进程是哑执行体、无 vault 访问）——转发让注入层按本地工具同一
    // 声明识别 env 槽（schema 随本地 parameters() 自动流，无需另行同步）。
    fn credential_arg_keys(&self) -> &[&str] {
        self.local.credential_arg_keys()
    }

    fn preview(&self, args: &str) -> Option<FileChange> {
        self.local.preview(args)
    }
}

#[cfg(test)]
mod tests;
// 独立测试文件挂载（声明式，无内联测试）。
#[cfg(test)]
mod s9_tests;
// 覆盖率补充批次：stdio 成功回路 + stderr drain / userland 标记 / 超时 / 无响应退出。
// 假子进程是.cmd 批处理（Windows spawn 语义），整文件 Windows 形态。
#[cfg(all(test, windows))]
mod cov_tests;
