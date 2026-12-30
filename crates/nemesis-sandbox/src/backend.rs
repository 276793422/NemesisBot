//! 用户态沙盒后端（Linux landlock/bwrap、macOS Seatbelt）。
//!
//! Windows 不注册任何后端——Sandboxie（内核态驱动 + 盒虚拟化）是 Windows 上
//! 更强的方案，见 crate 根文档与本 goal 的条目「Windows 不动」。
//!
//! ## 两种后端形态
//!
//! - **进程内自装**（landlock）：`apply_to_self` 把限制装到**当前进程**上，
//!   之后所有后代进程继承，**不可逆**。Linux executor 子进程（exec_worker）
//!   启动时调用——无需外部监督者，也无 Start.exe 式包装。
//! - **包装式启动**（bwrap / Seatbelt `sandbox-exec`）：`wrap_command` 返回
//!   一个包好沙盒参数的 `Command`，由调用方 spawn。landlock 不可用（老内核）
//!   或需要网络隔离（landlock ABI<4 不管网络；bwrap `--unshare-net` 能）时用。
//!
//! ## enforcement full|partial 语义
//!
//! [`Enforcement::Partial`] = 规则**已装上**但能力集合有缺口（例如 landlock
//! ABI 3 内核缺 `Refer` 权限、或 `allow_network=false` 在 FS-only 后端上不可
//! 强制）。调用方拿到 Partial 应 **warn 并继续**（有盒好过没盒），缺口明细
//! 在 `gaps: Vec<String>` 供日志/报告——「降级不崩」验收的语义载体。
//! 完全装不上 = `Err`（调用方 warn + 无盒继续，见 exec_worker 装配点）。
//!
//! ## 网络选型判据（2026-09-25）
//!
//! [`detect_backend`] 带 `allow_network` 入参（选型上下文，不是配置读取——
//! 配置消费方先把 `executor.allow_network` 读出来再传进来）。Linux 决策表
//! （[`select_linux_backend`]，纯函数、单测钉死）：
//!
//! | landlock 可用 | bwrap 可用 | 要求禁网 | 选择 |
//! |---|---|---|---|
//! | ✅ | ✅ | 否 | **landlock**（允许网络场景，进程内自装优先） |
//! | ✅ | ✅ | 是 | **bwrap**（`--unshare-net` 是唯一真禁网面） |
//! | ✅ | ❌ | 任意 | **landlock**（禁网时 = 降级，gaps 诚实标注网络缺口） |
//! | ❌ | ✅ | 任意 | **bwrap** |
//! | ❌ | ❌ | 任意 | None（调用方 warn + 无盒降级） |
//!
//! 修复的洞：旧探测链恒 landlock 优先，`allow_network=false` 时该档位
//! FS-only、形同不禁网——现在禁网需求下 bwrap 优先上岗。
//!
//! 组合语义全文（选型期/强制期两阶段、「探测≠强制」的两个不对称、
//! 禁网=硬需求语义、失败出口三形态、裁决记录）：
//! linux-userland-sandbox-composition-semantics。
//!
//! ## Windows 用户态 ACL 轻量档（2026-09-25，实验性）
//!
//! Windows 此前只有 Sandboxie（内核态盒）一条路，用户态无轻量隔离。本波
//! 新增 [`AclBackend`]（`#[cfg(windows)]` + `acl` feature；其余平台/裁剪
//! 构建编译为诚实 stub）：工作区打 **Low 强制完整性标签** + executor 令牌
//! 降到 Low → No-Write-Up 让 Low 令牌写不了工作区外的 Medium+ 对象——
//! 零安装、零 UAC 的半档写围栏。机制细节、三件套落地程度（完整性标签 ✅ /
//! DACL deny 原语 ✅ 定向接线 ✗ / capability SID ✗）与诚实边界见
//! `acl_impl` 模块文档；**enforcement 恒 `Partial`**（禁不了网等结构性
//! 缺口如实入列 gaps，参照 landlock 的 Partial/gaps 诚实标注模式）。
//!
//! 选型决策表（[`select_windows_backend`]，纯函数、单测钉死），消费
//! config `executor.backend`（`auto|sandboxie|acl`，缺省 auto；解析见
//! [`parse_executor_backend`] / [`read_executor_backend`]）：
//!
//! | choice | 盒（Sandboxie）通道 | acl 可用 | 选择 |
//! |---|---|---|---|
//! | auto | 盒在场 | 任意 | **Sandboxie**（盒在场盒赢，选型表不参与） |
//! | auto | 盒缺位 | 任意 | None（**auto 不回落 ACL**—— 契约，见下） |
//! | sandboxie | 盒缺位 | 任意 | None（显式钉死就诚实失败，**不悄悄改道**） |
//! | acl | 盒缺位 | ✅（Full/Partial） | **Acl** |
//! | acl | 盒缺位 | ❌ | None |
//! | 其他/未知值 | 任意 | 任意 | None（诚实拒绝，调用方 warn） |
//!
//! **选型时机（契约，2026-09-26 对齐）**：本表只在**盒缺位的 stdio 通
//! 道**被消费（盒在场时盒照常上岗，`executor.backend` 不抢盒）。此前表里
//! 的「auto + 盒缺位 + acl 可用 → Acl」回落臂已删——auto 回落实验档会让
//! 既有 executor 子进程测试的「无盒 warn」静默变成「真实装围栏」、strict
//! 语义被改写（2026-09-26 全量回归实证），**显式钉 `acl` 才启用**。
//!
//! **接线状态**：exec_worker engage 已接线（读取 [`read_executor_backend`]，
//! 显式 Acl + 本机可用 → 构造 [`AclBackend`] 自装）；gateway 侧选型钩子同
//! 判据（nemesisbot exec_world 的 userland_fallback）。`detect_backend` 在
//! Windows 仍返回 None（它无 config 上下文，不参与本表）。
//!
//! ## 诚实边界
//!
//! - landlock 是**文件系统** LSM：读/写/执行粒度，不管 socket/net（ABI 4+
//!   的 TCP 规则本 crate 未接）。`allow_network=false` 在 LandlockBackend 上
//!   恒进 Partial 缺口清单。
//! - landlock 自装**不可逆**且只对本进程树生效——gateway 自身永不在列，只有
//!   executor 子进程装（与 Sandboxie 只盒 executor 的边界一致）。
//! - Seatbelt（macOS）路径无真机验证：`wrap_command` 的 SBPL profile 生成
//!   是纯函数有单测，`sandbox-exec` 调用形态按 Apple 文档实现——**交付代码 +
//!   诚实标注，mac 半边保留欠账。
//! - bwrap 需要发行版安装（Ubuntu 24.04 自带）；`availability()` 做**功能
//!   探针**（BUG-20261230-006：二进制在场但 userns 被关 = Unavailable——
//!   「检测到」≠「能跑」，探针 = 自身 wrap_command 以生产主形态（含
//!   `--unshare-net`，BUG-20261230-007：netns 失败形态 `Failed RTM_NEWADDR`
//!   只有带网隔离的探针测得到）包 trivial 命令实跑）。
//!   Unavailable 链条降级终止（warn + 无盒 / landlock 缺口档），不阻断执行。
//! - AclBackend（Windows）：半档隔离 + 实验性，见 `acl_impl` 文档与上节。

use std::path::{Path, PathBuf};
use std::process::Command;

/// 沙盒配置（后端中立）。由调用方（exec_worker / 测试）从 workspace + config
/// 构造，后端只消费。
#[derive(Debug, Clone)]
pub struct SandboxConf {
    /// 允许**写**的根（executor 语义 = workspace 子树）。默认全拒写。
    pub writable_roots: Vec<PathBuf>,
    /// 允许**读+执行**的根（landlock deny-by-default 下工具进程要能跑
    /// /usr/bin、读 /etc）。默认 `[/]`（全放读，写仍全拒）。
    pub read_exec_roots: Vec<PathBuf>,
    /// false = 期望禁网。FS-only 后端强制不了 → Partial 缺口（见模块文档）。
    pub allow_network: bool,
    /// 诊断标签（日志用）。
    pub label: String,
}

impl SandboxConf {
    /// executor 子进程的标准配置：workspace 可写、全盘可读、按 config 禁网。
    pub fn for_executor(workspace: &Path, allow_network: bool) -> Self {
        Self {
            writable_roots: vec![workspace.to_path_buf()],
            read_exec_roots: vec![PathBuf::from("/")],
            allow_network,
            label: "executor".to_string(),
        }
    }
}

/// 沙盒装上后的强制程度。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Enforcement {
    /// 全部规则生效。
    Full,
    /// 规则已装，但能力集合有缺口（明细在 gaps，如「network: landlock ABI3
    /// 不覆盖」）。调用方 warn + 继续。
    Partial(Vec<String>),
}

/// 后端在**本机**的可用性（探测结果，不装规则）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    /// 可用（或内核能力足以 BestEffort 装）。
    Full,
    /// 可用但已知缺口（如内核 ABI 老于编译目标）。
    Partial(Vec<String>),
    /// 不可用（原因字符串：内核无 landlock / bwrap 二进制缺失 /...）。
    Unavailable(String),
}

/// 后端形态（链条的分派依据）。
///
/// - [`BackendForm::SelfApply`]：进程内自装（landlock）——executor 子进程启动
///   时对自身 `apply_to_self`，后代全继承。
/// - [`BackendForm::WrapCommand`]：包装式（bwrap / sandbox-exec）——必须由
///   **父进程**（或子进程 re-exec 自身）组好包装参数再 spawn，`apply_to_self`
///   对本进程无意义。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendForm {
    SelfApply,
    WrapCommand,
}

/// 用户态沙盒后端统一接口（「统一 SandboxBackend trait」）。
pub trait SandboxBackend: Send + Sync {
    /// 后端名（日志/诊断）。
    fn name(&self) -> &str;

    /// 后端形态（决定链路上谁来执行：自装 vs 包装）。
    fn form(&self) -> BackendForm;

    /// 本机可用性探测（不装规则、可反复调用）。
    fn availability(&self) -> Availability;

    /// 进程内自装（landlock 形态）。装上后**不可逆**，只影响本进程树。
    /// 包装式后端默认不支持（返回 Err）。
    fn apply_to_self(&self, _conf: &SandboxConf) -> Result<Enforcement, String> {
        Err(format!(
            "backend '{}' does not support self-apply",
            self.name()
        ))
    }

    /// 包装式启动（bwrap / sandbox-exec 形态）：返回带沙盒参数的 `Command`
    /// （program 已替换为包装器），调用方继续补 args/env 并 spawn。
    /// 自装式后端默认不支持（返回 Err）。
    fn wrap_command(&self, _conf: &SandboxConf, _cmd: &Command) -> Result<Command, String> {
        Err(format!("backend '{}' does not wrap commands", self.name()))
    }
}

/// Linux 用户态后端选型结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxBackendKind {
    /// landlock 自装（FS-only；禁网不可强制 → gaps 标注）。
    Landlock,
    /// bubblewrap 包装（`--unshare-net` 可真禁网）。
    Bwrap,
}

/// 网络选型决策表（纯函数，跨平台可单测）。见模块文档的决策表——
/// 核心判据：**要求禁网且 bwrap 可用 → 恒选 bwrap**（landlock FS-only 强制
/// 不了网络）；landlock 仅在「允许网络」或「无 bwrap 降级」时上岗。
///
/// `Availability::Partial` 算可用（有缺口但规则装得上）；`Unavailable` 才
/// 算不可用。
pub fn select_linux_backend(
    landlock: &Availability,
    bwrap: &Availability,
    allow_network: bool,
) -> Option<LinuxBackendKind> {
    let landlock_ok = !matches!(landlock, Availability::Unavailable(_));
    let bwrap_ok = !matches!(bwrap, Availability::Unavailable(_));
    if !allow_network && bwrap_ok {
        // 禁网需求：bwrap --unshare-net 是本链条唯一真禁网面，优先上岗。
        return Some(LinuxBackendKind::Bwrap);
    }
    if landlock_ok {
        // 允许网络场景（landlock 足够）或无 bwrap 的降级（gaps 诚实标注）。
        return Some(LinuxBackendKind::Landlock);
    }
    if bwrap_ok {
        // landlock 内核不可用 → bwrap 兜底（旧行为保留）。
        return Some(LinuxBackendKind::Bwrap);
    }
    None
}

/// 探测并返回本机最优后端（起带 `allow_network` 选型上下文：Linux 禁网
/// 时 bwrap 可用 → bwrap `--unshare-net`；macOS Seatbelt 的 profile 本身就
/// 含 `(deny network*)`、两态都能强制，入参仅保持签名统一；Windows None
/// ——Sandboxie 承担）。无可用后端 = None（调用方 warn + 无盒降级，不崩）。
///
/// `allow_network` 由调用方从 config 读取（如
/// [`read_executor_allow_network`]），本函数不做 IO 读配置。
pub fn detect_backend(allow_network: bool) -> Option<std::sync::Arc<dyn SandboxBackend>> {
    detect_platform_backend(allow_network)
}

/// [`detect_backend`] 的异步形态（BUG-20261230-009）：非 Windows 选型含真实
/// 子进程探针（bwrap availability 实跑，墙钟上限 5s），async 上下文直接调用
/// 同步形态会阻塞 tokio worker——必须经 spawn_blocking 移出（与
/// BUG-20261205-064 的 argon2 移出同纪律）。JoinError（探测任务 panic）诚实
/// 落 None + warn，不假装「无后端」也不向上传播 panic。同步形态保留给同步
/// 调用方（CLI / exec_worker 子进程 / StrictGate 同步闭包——后者已有 per-call
/// 子进程 spawn 垫底，探针占比可忽略）。
pub async fn detect_backend_async(
    allow_network: bool,
) -> Option<std::sync::Arc<dyn SandboxBackend>> {
    match tokio::task::spawn_blocking(move || detect_backend(allow_network)).await {
        Ok(backend) => backend,
        Err(err) => {
            tracing::warn!("[UserlandSandbox] detect_backend 任务 join 失败: {err}");
            None
        }
    }
}

// ---------------------------------------------------------------------------
// 平台实现挂载点
// ---------------------------------------------------------------------------

// 平台实现模块（cfg 与 detect_platform_backend 的引用严格对齐——Windows 裁掉
// 全部三个：无引用也无编译）。
#[cfg(target_os = "linux")]
mod bwrap_impl;
#[cfg(target_os = "linux")]
mod landlock_impl;
#[cfg(target_os = "macos")]
mod seatbelt_impl;

// Windows ACL 用户态轻量档——真实现（Windows + `acl`
// feature）或诚实 stub（其余平台 / 裁剪构建）。两形态公共 API 面完全一致。
#[cfg(all(target_os = "windows", feature = "acl"))]
mod acl_impl;
#[cfg(not(all(target_os = "windows", feature = "acl")))]
mod acl_stub;

// DACL 定向档：workspace SID 确定性派生——纯逻辑，全平台
// 编译（消费方 acl_impl/token.rs 是 Windows + `acl` feature；供跨平台单测
// 钉纯函数行为）。设计：windows-acl-targeted-deny-design。
mod sid;

#[cfg(all(target_os = "windows", feature = "acl"))]
pub use sid::derive_workspace_sid;

// DACL 定向档：write-restricted 受限令牌 + CreateProcessAsUserW
// spawn 事务。独立 spawn 原语库——**不是 SandboxBackend trait 第三形态**：
// 受限令牌必须父进程施加，apply_to_self/wrap_command 均不适用（token.rs
// 模块文档有完整论证；与字面 BackendForm::SpawnToken 枚举的偏离写进报告）。
#[cfg(all(target_os = "windows", feature = "acl"))]
mod token;

#[cfg(all(target_os = "windows", feature = "acl"))]
pub use acl_impl::{
    AclBackend, GRANT_MASK, IntegrityLevel, add_deny_write_ace, current_process_integrity,
    ensure_grant_ace_tree, get_integrity_label, label_tree, lower_current_process_integrity,
    remove_integrity_label, revoke_ace, root_standing_ace_state, set_integrity_label,
};
#[cfg(not(all(target_os = "windows", feature = "acl")))]
pub use acl_stub::{
    AclBackend, GRANT_MASK, IntegrityLevel, add_deny_write_ace, current_process_integrity,
    ensure_grant_ace_tree, get_integrity_label, label_tree, lower_current_process_integrity,
    remove_integrity_label, revoke_ace, root_standing_ace_state, set_integrity_label,
};
// DACL 定向档 spawn 原语（真实现在 Windows + `acl` feature；availability 以
// dacl_availability 别名导出—— 状态面/选型消费）。
#[cfg(all(target_os = "windows", feature = "acl"))]
pub use token::{
    TxnOutcome, WriteRestrictedToken, attach_parent_console, create_write_restricted_token,
    dacl_availability, stdio_txn_raw,
};
#[cfg(target_os = "linux")]
fn detect_platform_backend(allow_network: bool) -> Option<std::sync::Arc<dyn SandboxBackend>> {
    let landlock = super::backend::landlock_impl::LandlockBackend::new();
    let bwrap = super::backend::bwrap_impl::BwrapBackend::new();
    match select_linux_backend(
        &landlock.availability(),
        &bwrap.availability(),
        allow_network,
    ) {
        Some(LinuxBackendKind::Landlock) => {
            if !allow_network {
                // 降级路径：要禁网但 bwrap 缺席 → landlock 顶上，缺口诚实
                //（apply_to_self 会把 network 缺口记进 gaps，这里再补一条
                // 选型层 warn 供装配日志检索）。
                tracing::warn!(
                    "[UserlandSandbox] network denial requested but bwrap is unavailable — \
                     degrading to landlock (filesystem-only; network is NOT enforced)"
                );
            }
            Some(std::sync::Arc::new(landlock))
        }
        Some(LinuxBackendKind::Bwrap) => {
            if allow_network {
                // 旧行为保留：landlock 不可用 → bwrap 兜底。
                tracing::warn!(
                    "[UserlandSandbox] landlock unavailable on this kernel — falling back to \
                     bubblewrap (install bwrap for a stronger chain)"
                );
            }
            Some(std::sync::Arc::new(bwrap))
        }
        None => {
            tracing::warn!(
                "[UserlandSandbox] no userland sandbox backend (landlock + bwrap both \
                 unavailable) — executor runs unsandboxed (config executor.sandbox stays \
                 honoured for Windows Sandboxie)"
            );
            None
        }
    }
}

#[cfg(target_os = "macos")]
fn detect_platform_backend(allow_network: bool) -> Option<std::sync::Arc<dyn SandboxBackend>> {
    // Seatbelt 的 SBPL profile 按 allow_network 二选一生成网络规则
    // （禁网 `(deny network*)` / 放行 `(allow network*)`——`(deny default)`
    // 基线下放行必须显式，BUG-20261230-006）；禁网在其上是真强制，
    // 无需 bwrap 式换挡；入参仅保持签名统一。
    let _ = allow_network;
    let seatbelt = super::backend::seatbelt_impl::SeatbeltBackend::new();
    match seatbelt.availability() {
        Availability::Unavailable(reason) => {
            tracing::warn!(
                "[UserlandSandbox] Seatbelt unavailable ({reason}) — executor runs unsandboxed"
            );
            None
        }
        _ => Some(std::sync::Arc::new(seatbelt)),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn detect_platform_backend(_allow_network: bool) -> Option<std::sync::Arc<dyn SandboxBackend>> {
    // Windows：默认仍不注册用户态后端——Sandboxie（内核态盒）承担首选档。
    // 本 crate 有了用户态轻量档（[`AclBackend`]），但它只在
    // `executor.backend` 选型指向它时上岗（决策表见模块文档），接线点 =
    // exec_worker engage（读 read_executor_backend + select_windows_backend
    // 后构造）；本函数签名没有 config 上下文，维持 Windows → None 契约不变
    //（exec_worker 的 Sandboxie 管道路径字节不受影响）。
    None
}

// ---------------------------------------------------------------------------
// Windows 用户态轻量档选型（纯函数，跨平台可单测）
// ---------------------------------------------------------------------------

/// Windows 沙盒档选型结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsBackendKind {
    /// Sandboxie 盒（内核态驱动；Layer 2 既有路径）。
    Sandboxie,
    /// Windows 用户态 ACL 轻量档（[`AclBackend`]；完整性标签 No-Write-Up
    /// 围栏，实验性、恒 Partial）。
    Acl,
}

/// config `executor.backend` 的解析结果（[`parse_executor_backend`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutorBackendChoice {
    /// 缺省/空/`auto`：Sandboxie 就绪 → Sandboxie；否则 None（不回落
    /// ACL——显式钉 acl 才启用，契约，见下方决策表）。
    Auto,
    /// 显式钉 Sandboxie；未就绪 = 诚实 None，不悄悄改道。
    Sandboxie,
    /// 显式钉 ACL 档；不可用 = 诚实 None。
    Acl,
    /// 未知值：选型恒 None（诚实拒绝），原文保留供调用方 warn。
    Other(String),
}

/// `executor.backend` 值域解析（大小写不敏感、trim；None/空 = auto）。
/// 单一权威定义——config 读取器（[`read_executor_backend`]）与 Dashboard/
/// CLI 的校验文案都应走这里。
pub fn parse_executor_backend(s: Option<&str>) -> ExecutorBackendChoice {
    let v = s.map(str::trim).map(|x| x.to_ascii_lowercase());
    match v.as_deref() {
        None | Some("") | Some("auto") => ExecutorBackendChoice::Auto,
        Some("sandboxie") => ExecutorBackendChoice::Sandboxie,
        Some("acl") => ExecutorBackendChoice::Acl,
        Some(other) => ExecutorBackendChoice::Other(other.to_string()),
    }
}

/// Windows 档选型决策表（纯函数）。`sandboxie_ready` 由调用方探测
/// （Start.exe + SbieSvc 就绪态，crate `status` 模块语义）；`acl` 是
/// [`AclBackend::availability`] 的探测结果（Partial 算可用，与 Linux 表
/// 同判据；Unavailable 才算不可用）。语义（逐行单测在 selection_tests）：
///
/// - auto：Sandboxie 就绪 → Sandboxie；否则 **None（不回落 ACL——显式钉
///   acl 才启用，契约）**。
/// - 显式 sandboxie/acl：各自一条路，不可用 = None（诚实失败，不改道）。
/// - 未知值：None（调用方 warn——不静默猜测用户意图）。
pub fn select_windows_backend(
    choice: &ExecutorBackendChoice,
    sandboxie_ready: bool,
    acl: &Availability,
) -> Option<WindowsBackendKind> {
    let acl_ok = !matches!(acl, Availability::Unavailable(_));
    match choice {
        ExecutorBackendChoice::Auto => {
            // 契约（对齐）：auto 只认就绪的盒，不回落 ACL
            // 实验档（回落臂已删——见模块文档决策表的契约注记）。
            sandboxie_ready.then_some(WindowsBackendKind::Sandboxie)
        }
        ExecutorBackendChoice::Sandboxie => {
            sandboxie_ready.then_some(WindowsBackendKind::Sandboxie)
        }
        ExecutorBackendChoice::Acl => acl_ok.then_some(WindowsBackendKind::Acl),
        ExecutorBackendChoice::Other(_) => None,
    }
}

/// 读 `<home>/config.json` 的 `executor.backend`（缺失/空 = Auto；未知值 =
/// `Other(原文)`——调用方据此 warn，与 [`read_executor_strict`] 同款
/// 原始 JSON 读取模式：nemesis-sandbox 不依赖 nemesis-config）。
pub fn read_executor_backend(home: &Path) -> ExecutorBackendChoice {
    let raw = match nemesis_utils::fsutil::read_config_string(home.join("config.json")) {
        Ok(s) => s,
        Err(_) => return ExecutorBackendChoice::Auto,
    };
    let val: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return ExecutorBackendChoice::Auto,
    };
    parse_executor_backend(
        val.get("executor")
            .and_then(|e| e.get("backend"))
            .and_then(|v| v.as_str()),
    )
}

// ---------------------------------------------------------------------------
// 纯函数：命令行/profile 构造（跨平台可单测）
// ---------------------------------------------------------------------------

/// 读 `<home>/config.json` 的 `executor.allow_network`（缺失/损坏默认 false——
/// 与 Sandboxie ini 的 `AllowNetworkAccess=n` 默认一致；install.rs 的
/// `read_allow_network` 是同一语义的 Windows 侧消费，已委托到此）。
///
/// 用户态沙盒用它决定 bwrap 是否加 `--unshare-net`（landlock 不碰网络，
/// 只影响 Partial 缺口文案）。
pub fn read_executor_allow_network(home: &Path) -> bool {
    let raw = match nemesis_utils::fsutil::read_config_string(home.join("config.json")) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let val: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return false,
    };
    val.get("executor")
        .and_then(|e| e.get("allow_network"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

/// 读 `<home>/config.json` 的 `executor.strict`（严格模式开关）。
/// 返回 `Some(v)` = 现读成功、意图明确（键缺席 = `Some(false)` 默认档）；
/// 返回 `None` = **意图不可证实**（config 读失败——瞬时锁/权限等 IO 错，
/// 或内容解析失败/strict 键类型非法）。executor 子进程（`exec_worker`
/// 的 `engage`）用它决定「无后端 / 自装失败」时是降级 warn 继续还是拒绝
/// 执行（fail-closed）——`None` 时调用方必须按保守拒绝处理，**不得**回落
/// `false` 继续降级（BUG-20261129-026：读失败回落默认值继续降级 =
/// 034/019 裁纪律点名的 fail-open 方向，`executor.strict` 是降级面，
/// 不可逆代价不对称）。与 [`read_executor_allow_network`] 同形不同向：
/// 后者读失败落 `false` = 拒网 = 安全方向，不得互相类比。
pub fn read_executor_strict(home: &Path) -> Option<bool> {
    let raw = match nemesis_utils::fsutil::read_config_string(home.join("config.json")) {
        Ok(s) => s,
        Err(_) => return None,
    };
    let val: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(_) => return None,
    };
    // 键缺席 = 默认档 Some(false)；键存在但类型非法 = None（意图不可证实，
    // 不猜）。
    match val.get("executor").and_then(|e| e.get("strict")) {
        Some(v) => v.as_bool(),
        None => Some(false),
    }
}

// ---------------------------------------------------------------------------
// 逐后端探测（诊断/状态展示，沙盒页「后端探测状态」）
// ---------------------------------------------------------------------------

/// 单个用户态后端的探测结果（不参与 [`detect_backend`] 的优先级选择——
/// 状态页要把 landlock / bwrap 各自的可用性**并列展示**，选了 landlock 也
/// 要告诉用户 bwrap 装没装）。
#[derive(Debug, Clone)]
pub struct UserlandBackendProbe {
    /// 后端名（landlock / bwrap / sandbox-exec）。
    pub name: String,
    /// 形态（自装 vs 包装）。
    pub form: BackendForm,
    /// 本机可用性（探测，不装规则）。
    pub availability: Availability,
}

/// 逐个探测本机**全部**用户态后端（不排序、不选择）。Windows 也列
/// acl 档（feature 裁掉时其 availability 如实报 Unavailable；Sandboxie 是
/// 内核态盒、不属 userland 探测面——就绪态看 crate `status` 模块）。
pub fn probe_userland_backends() -> Vec<UserlandBackendProbe> {
    probe_platform_userland_backends()
}

/// [`probe_userland_backends`] 的异步形态（BUG-20261230-009）：探测含真实
/// 子进程实跑（bwrap 探针墙钟上限 5s），async 上下文必须经 spawn_blocking
/// 移出 tokio worker（BUG-20261205-064 同纪律）。JoinError 诚实落空表 +
/// warn——状态页按「无可探测」呈现，不假装全档可用。同步形态保留给同步
/// 调用方（crate `status` 模块 baseline_probe / CLI）。
pub async fn probe_userland_backends_async() -> Vec<UserlandBackendProbe> {
    match tokio::task::spawn_blocking(probe_userland_backends).await {
        Ok(probes) => probes,
        Err(err) => {
            tracing::warn!("[UserlandSandbox] probe_userland_backends 任务 join 失败: {err}");
            Vec::new()
        }
    }
}

#[cfg(target_os = "linux")]
fn probe_platform_userland_backends() -> Vec<UserlandBackendProbe> {
    let landlock = super::backend::landlock_impl::LandlockBackend::new();
    let bwrap = super::backend::bwrap_impl::BwrapBackend::new();
    vec![
        UserlandBackendProbe {
            name: landlock.name().to_string(),
            form: landlock.form(),
            availability: landlock.availability(),
        },
        UserlandBackendProbe {
            name: bwrap.name().to_string(),
            form: bwrap.form(),
            availability: bwrap.availability(),
        },
    ]
}

#[cfg(target_os = "macos")]
fn probe_platform_userland_backends() -> Vec<UserlandBackendProbe> {
    let seatbelt = super::backend::seatbelt_impl::SeatbeltBackend::new();
    vec![UserlandBackendProbe {
        name: seatbelt.name().to_string(),
        form: seatbelt.form(),
        availability: seatbelt.availability(),
    }]
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn probe_platform_userland_backends() -> Vec<UserlandBackendProbe> {
    // Windows 用户态轻量档（acl）进入并列探测面——
    // 状态页要能「Sandboxie 之外还有什么」。detect_backend 的 Windows 契约
    // 维持 None 不变（选型与接线见模块文档小节）。feature 裁掉时
    // acl_stub 的 availability = Unavailable，探测面如实展示。
    let acl = AclBackend::new();
    vec![UserlandBackendProbe {
        name: acl.name().to_string(),
        form: acl.form(),
        availability: acl.availability(),
    }]
}

/// bubblewrap 参数构造（纯函数）。写 = `--bind`（读写挂载），读+执行 =
/// `--ro-bind`。根挂载 `--ro-bind / /` 后对 writable_roots 再 `--bind`
/// （后项覆盖先项）。`--unshare-net` 只在 `allow_network=false` 时加（会断
/// 工具的网能力——executor 禁网语义）。
pub fn bwrap_args(conf: &SandboxConf) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "--ro-bind".into(),
        "/".into(),
        "/".into(),
        "--dev".into(),
        "/dev".into(),
        "--proc".into(),
        "/proc".into(),
        "--tmpfs".into(),
        "/tmp".into(),
        "--die-with-parent".into(),
        "--unshare-pid".into(),
    ];
    for root in &conf.read_exec_roots {
        // "/" is already ro-bound above; skip duplicates (component-wise).
        if root != Path::new("/") {
            let p = root.to_string_lossy().to_string();
            args.push("--ro-bind".into());
            args.push(p.clone());
            args.push(p);
        }
    }
    for root in &conf.writable_roots {
        let p = root.to_string_lossy().to_string();
        args.push("--bind".into());
        args.push(p.clone());
        args.push(p);
    }
    if !conf.allow_network {
        args.push("--unshare-net".into());
    }
    args
}

/// macOS Seatbelt SBPL profile 构造（纯函数）。策略：全默认放行，**拒绝写**
/// 整个文件系统，再对 writable_roots 逐个放行写。网络规则按 allow_network
/// 二选一追加：禁网 `(deny network*)`；放行 `(allow network*)`
/// （BUG-20261230-006：`(deny default)` 基线吞掉一切未显式放行的操作——
/// 含网络；只省略 deny 不等于放行，true 臂零规则 = 网络静默全断，与
/// bwrap/landlock 的「allow_network=true = 网络可用」语义相悖）。
///
/// SBPL 语法按 Apple `sandbox-exec(1)` 手册：`(subpath PATH)` 是 filter、
/// 直接接路径字符串——**不接受 filter 嵌套**。历史缺陷（BUG-20261126-113）：
/// 旧形态 `(subpath (literal "..."))` 是非法 SBPL，sandbox-exec parse error
/// 拒绝**整个 profile** → 包装启动必失败（payload 根本不执行，比无盒降级
/// 更糟）。路径字符串经 [`sbpl_escape`] 转义（`\`/`"`），含特殊字符的路径
/// 不破坏 profile 语法。
///
/// ⚠️ 无真机验证（goal mac 半边保留欠账）——profile 形态按手册对齐并有
/// 单测钉形状，但端到端验收（写外拒/写内放行）仍需 mac 真机销账。
pub fn seatbelt_profile(conf: &SandboxConf) -> String {
    let mut allow_write = String::new();
    for root in &conf.writable_roots {
        allow_write.push_str(&format!(
            "(allow file-write* (subpath \"{}\"))\n",
            sbpl_escape(&root.to_string_lossy())
        ));
    }
    let net_rule = if conf.allow_network {
        // BUG-20261230-006：true 臂必须显式放行——`(deny default)` 在场时
        // 零规则 = 网络仍被默认拒绝（静默禁网）。
        "(allow network*)\n".to_string()
    } else {
        "(deny network*)\n".to_string()
    };
    format!(
        "(version 1)\n(deny default)\n(allow process-exec*)\n(allow process-fork)\n\
         (allow file-read*)\n{allow_write}{net_rule}\
         ; generated by nemesis-sandbox seatbelt_profile (label: {})\n",
        sbpl_escape(&conf.label)
    )
}

/// SBPL 字符串字面量转义（`\` 与 `"`）；路径/标签含特殊字符时保 profile
/// 语法完整（手册：profile 字符串支持 `\\` 与 `\"` 转义）。
fn sbpl_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests;

// 网络选型决策表测试（独立测试文件，跨平台纯函数）。
#[cfg(test)]
mod selection_tests;

// Windows ACL 沙盒档测试（独立测试文件，全平台编译；
// Windows 形态用例逐个挂 #[cfg(windows)]，stub 契约用例全平台跑）。
#[cfg(test)]
mod acl_tests;

// DACL 定向档：workspace SID 派生测试（纯函数面全平台跑；
// Windows 的 canonicalize 收敛与 ConvertStringSidToSidW 往返挂 #[cfg(windows)]）。
#[cfg(test)]
mod sid_tests;

// DACL 定向档：write-restricted 令牌 + spawn 事务测试。
// 令牌铸造/restricting SIDs 查证/spawn 真进程都在 Windows 才有意义——整文件
// 挂 Windows + `acl` feature（与 token.rs 同门控，跨平台构建不编译）。
#[cfg(all(test, target_os = "windows", feature = "acl"))]
mod token_tests;
