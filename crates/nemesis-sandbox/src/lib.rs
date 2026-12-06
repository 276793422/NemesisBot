//! Sandboxie integration — install/use/uninstall the official Sandboxie Classic
//! kernel driver + service under our app's control, so the executor (Layer 1)
//! can run sandboxed.
//!
//! Layer 2 of the executor-separation plan. See
//! `sandboxie-integration`.
//!
//! .0 scope (this crate's first cut): download + verify + 7z extract the
//! official release; KmdUtil install/uninstall/start/stop the driver + service;
//! write Sandboxie.ini (NemesisBox). Does NOT touch the executor yet — that's
//! .1+ (named-pipe transport, Start.exe spawn).
//!
//! Windows-only at runtime; non-Windows compiles to stubs that return errors
//! (so `cargo check --workspace` stays green cross-platform).
//!
//! userland backends (Linux landlock/bwrap, macOS Seatbelt) live in
//! [`backend`] — cross-platform trait layer with cfg'd platform impls; Windows
//! registers no userland backend in `detect_backend` by design (Sandboxie
//! owns the default path). （2026-09-25）adds an **opt-in
//! experimental Windows userland ACL backend** ([`backend::AclBackend`],
//! feature `acl`): mandatory-integrity-label No-Write-Up fence, half-tier
//! isolation, always `Partial` — engaged via `executor.backend` **explicit
//! `acl` only** (auto never falls back to it, contract), on the
//! box-missing stdio channel; wired in exec_worker engage + gateway
//! selection hook (2026-09-26 contract alignment).

use std::path::{Path, PathBuf};

pub mod backend;
pub mod denial;
pub mod download;
pub mod elevation;
pub mod exec_world;
pub mod extract;
pub mod ini;
pub mod install;
pub mod kmdutil;
// MXC 护栏后端（2026-11-14）：feature `mxc` 门控——关 = 整个模块不编译，
// executor.backend="mxc" 诚实报未编译。见模块文档 + docs/PLAN/
// 2026-11-14_mxc-sandbox-integration.md。
#[cfg(feature = "mxc")]
pub mod mxc_backend;
pub mod pending;
pub mod selftest;
pub mod status;
// （桌面级 VM）：第三类隔离后端（独立内核整机隔离）。feature
// `vm` 门控——关 = 整个 vm 模块不编译（IoT/云端裁剪位）。
#[cfg(feature = "vm")]
pub mod vm;

// ---------------------------------------------------------------------------
// Constants (from C:/AI/NemesisBot/Sandboxie/ source research,)
// ---------------------------------------------------------------------------

/// Plus release tag (the GitHub release tag differs from the Classic file version).
pub const RELEASE_TAG: &str = "v1.17.9";
/// Classic file version embedded in the binary (`common/my_version.h:27-29`).
pub const CLASSIC_VERSION: &str = "5.72.9";
/// Exact asset filename to download.
pub const INSTALLER_FILENAME: &str = "Sandboxie-Classic-x64-v5.72.9.exe";

/// Download URL (tag = Plus version, file = Classic version).
pub const INSTALLER_URL: &str = "https://github.com/sandboxie-plus/Sandboxie/releases/download/v1.17.9/Sandboxie-Classic-x64-v5.72.9.exe";
/// SHA-256 checksums file attached to the same release (`.github/workflows/hash.yml`).
pub const CHECKSUMS_URL: &str =
    "https://github.com/sandboxie-plus/Sandboxie/releases/download/v1.17.9/sha256-checksums.txt";

/// Kernel driver service name.
pub const DRIVER_SERVICE: &str = "SbieDrv";
/// User-mode service name.
pub const USERMODE_SERVICE: &str = "SbieSvc";
/// Mini-filter altitude (`common/my_version.h:92`) — do not change.
pub const FILTER_ALTITUDE: &str = "86900";
/// Default box name we launch the executor into.
pub const DEFAULT_BOX_NAME: &str = "NemesisBox";

/// 黑窗根修：本 crate 的外部工具 spawn（sc/reg/KmdUtil/7z/where/
/// Start.exe）统一压 `CREATE_NO_WINDOW`。release gateway 是 windows 子系统
/// 进程（main.rs `windows_subsystem = "windows"`，自身无 console），console
/// 子进程以默认 flags 从无 console 父进程 spawn 时系统分配**新的可见
/// console** → Dashboard 沙盒页每次状态探测（sc query ~160ms/个）、eval
/// 预检、引擎装卸每次闪黑窗。CREATE_NO_WINDOW 只压 console（conhost）分
/// 配：管道输出/退出码不受影响；GUI 程序窗口（Start.exe 的错误框、盒内
/// explorer）是程序自建，与此 flags 无关。CLI 终端调用本继承 console 不
/// 闪，加旗标无副作用。非 Windows：std 无 creation_flags 概念，no-op。
pub(crate) fn suppress_console(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

// ---------------------------------------------------------------------------
// Paths — everything Sandboxie lives under <home>/workspace/tools/sandboxie/,
// never C:\Windows
// ---------------------------------------------------------------------------

/// Resolved on-disk locations for the Sandboxie install under our app home.
/// `IniPath` is redirected here via the SbieDrv service-key registry value
/// (`core/drv/conf.c:256-269`), so no file lands in `C:\Windows`.
#[derive(Debug, Clone)]
pub struct SandboxPaths {
    /// The `<home>/workspace/tools/sandboxie/` base — the single join point for
    /// the Sandboxie subtree; every other location derives from it.
    pub base_dir: PathBuf,
    /// Where the extracted runtime binaries (SbieDrv.sys, SbieSvc.exe, Start.exe,
    /// KmdUtil.exe,...) live.
    pub runtime_dir: PathBuf,
    /// Sandboxie.ini location (redirected via IniPath).
    pub ini_path: PathBuf,
    /// Box virtual-FS root (where the box mirrors paths).
    pub box_root: PathBuf,
    /// The app home these paths are under (`<home>/workspace/tools/sandboxie/`).
    /// Stored so install/start can read `<home>/config.json` (e.g. the
    /// `executor.allow_network` box-network switch) when rewriting Sandboxie.ini —
    /// nemesis-sandbox does not depend on nemesis-config, so it reads the JSON
    /// directly.
    pub home: PathBuf,
}

impl SandboxPaths {
    /// Build paths under `<home>/workspace/tools/sandboxie/` — same `workspace/tools/`
    /// convention as ClamAV (`workspace/tools/clamav/`) and voice models. Keeps all
    /// Sandboxie files out of `C:\Windows` (IniPath registry redirect points here).
    pub fn new(home: &Path) -> Self {
        let base = home.join("workspace").join("tools").join("sandboxie");
        Self {
            base_dir: base.clone(),
            home: home.to_path_buf(),
            runtime_dir: base.join("runtime"),
            ini_path: base.join("Sandboxie.ini"),
            box_root: base.join("box").join(DEFAULT_BOX_NAME),
        }
    }

    pub fn kmdutil(&self) -> PathBuf {
        self.runtime_dir.join("KmdUtil.exe")
    }
    pub fn start_exe(&self) -> PathBuf {
        self.runtime_dir.join("Start.exe")
    }

    /// 盒引擎就绪判定（② 常驻盒 + exec_world 通道装配同源）：Start.exe
    /// 在场 + SbieSvc Running + 引擎（驱动/服务）归属本方安装。三元组单一
    /// 权威定义——`exec_world::build_executor_channel` 的 `will_attach` 收口
    /// 到这里，勿在调用点重抄条件。
    pub fn engine_ready(&self) -> bool {
        self.start_exe().exists()
            && matches!(
                status::service_state(USERMODE_SERVICE),
                status::ServiceState::Running
            )
            && status::engine_owned(self)
    }
    pub fn sbiedrv_sys(&self) -> PathBuf {
        self.runtime_dir.join("SbieDrv.sys")
    }
    pub fn sbiesvc_exe(&self) -> PathBuf {
        self.runtime_dir.join("SbieSvc.exe")
    }
    pub fn sbiemsg_dll(&self) -> PathBuf {
        self.runtime_dir.join("SbieMsg.dll")
    }

    /// Verify the minimum runtime file set exists after extraction.
    pub fn verify_runtime(&self) -> anyhow::Result<()> {
        for (name, path) in [
            ("SbieDrv.sys", self.sbiedrv_sys()),
            ("SbieSvc.exe", self.sbiesvc_exe()),
            ("SbieMsg.dll", self.sbiemsg_dll()),
            ("KmdUtil.exe", self.kmdutil()),
            ("Start.exe", self.start_exe()),
        ] {
            if !path.exists() {
                anyhow::bail!(
                    "expected runtime file missing after extract: {name} at {}",
                    path.display()
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

// 沙盒拒绝台账测试（独立测试文件，全平台编译）。
#[cfg(test)]
mod denial_tests;

#[cfg(test)]
pub(crate) mod test_util;

// ---------------------------------------------------------------------------
// #12 环境基线核查探针（W3 批二 2026-12-05）
// ---------------------------------------------------------------------------

/// 沙盒健康度探针（nemesis-security::baseline 第 5 族消费）。
///
/// 返回 `(status, detail)`，status ∈ {"pass","warn","fail","info"}——与
/// `nem_security::baseline::CheckStatus` 词表对齐的**字符串解耦形态**：
/// nemesis-sandbox 不反向依赖 nemesis-security（依赖方向 = 宿主把本函数
/// 包进探针闭包注入 baseline，一行 `CheckStatus::from_str_lossy` 映射）。
///
/// Windows：runtime 未装 = Info（可选子系统）；装了但引擎未就绪 =
/// WARN（已装未就绪是真实漂移）；就绪 = Pass（engine_ready 三元组单一
/// 权威，勿在调用点重抄条件）。非 Windows：U11 用户态后端 trivial 探针。
pub fn baseline_probe(home: &std::path::Path) -> (&'static str, String) {
    #[cfg(windows)]
    {
        let paths = SandboxPaths::new(home);
        if !paths.start_exe().exists() {
            return (
                "info",
                "Sandboxie runtime 未安装（可选子系统，缺席不判）".to_string(),
            );
        }
        if paths.engine_ready() {
            return (
                "pass",
                "Start.exe 在场 + SbieSvc 运行中 + 引擎本方安装".to_string(),
            );
        }
        let drv = status::service_state(DRIVER_SERVICE);
        let svc = status::service_state(USERMODE_SERVICE);
        (
            "warn",
            format!("runtime 已装但引擎未就绪（SbieDrv={drv:?}, SbieSvc={svc:?}）"),
        )
    }
    #[cfg(not(windows))]
    {
        // home 仅 Windows 臂（SandboxPaths 锚点）消费；非 Windows U11 用户态
        // 后端探针无 home 形参面——显式消费压 unused_variables（-D warnings）。
        let _ = home;
        let probes = backend::probe_userland_backends();
        if probes.is_empty() {
            return ("info", "无用户态沙盒后端可探测".to_string());
        }
        let mut full = Vec::new();
        let mut partial = Vec::new();
        let mut unavailable = Vec::new();
        for p in probes {
            match p.availability {
                backend::Availability::Full => full.push(p.name),
                backend::Availability::Partial(gaps) => {
                    partial.push(format!("{}（{}）", p.name, gaps.join("/")))
                }
                backend::Availability::Unavailable(reason) => {
                    unavailable.push(format!("{}: {}", p.name, reason))
                }
            }
        }
        if !full.is_empty() {
            ("pass", format!("可用后端: {}", full.join(", ")))
        } else if !partial.is_empty() {
            ("warn", format!("后端有缺口: {}", partial.join("; ")))
        } else {
            ("info", format!("后端不可用: {}", unavailable.join("; ")))
        }
    }
}
