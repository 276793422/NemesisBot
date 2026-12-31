//! Linux bubblewrap（bwrap）包装式后端（链条第二档）。
//!
//! 定位：landlock 不可用（老内核 / 容器禁用）时的兜底，以及**唯一能真禁网**
//! 的档（`--unshare-net`）。包装式语义与 Sandboxie Start.exe 同构：父进程
//! 组好沙盒参数再 spawn 子进程。
//!
//! ⚠️ bwrap 的 mount-namespace 隔离需要用户命名空间支持（Ubuntu 24.04 默认
//! 开；受限容器 / CI runner 可能被 sysctl `kernel.unprivileged_userns_clone=0`
//! 或 AppArmor `apparmor_restrict_unprivileged_userns` 关掉）。二进制在场
//! ≠ 可用，因此 [`BwrapBackend::availability`] 做**功能探针**
//! （BUG-20261230-006）：用自身 `wrap_command` 以生产主形态（含
//! `--unshare-net`——netns 失败形态 `Failed RTM_NEWADDR` 只有带网隔离的
//! 探针测得到，BUG-20261230-007）包一个 trivial 命令实跑，
//! 跑不动 = `Unavailable`——「检测到」≠「能跑」（同款判据见本 crate
//! backend/tests.rs `bwrap_sandbox_capable` 与 nemesisbot/tests/executor.rs；
//! Ubuntu 24.04 runner 实录：bwrap 在场、沙盒起不来 `Failed RTM_NEWADDR`）。
//! 探针失败后选型链与「二进制缺席」同路降级（禁网场景落 landlock Partial +
//! 网络缺口诚实标注，不再让每次 MOVE_TOOLS 调用硬死在 reexec spawn）。
//! 探针通过但后续 reexec 仍死（竞争窗口 / 参数面差异）时，spawn 失败走
//! **诚实失败**出口（engage Err → 协议错误回 gateway，非 strict 也失败——
//! 禁网承诺不静默丢失），不是「降级 warn + 无盒继续」路径；完整组合语义
//! 见 linux-userland-sandbox-composition-semantics。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{Availability, SandboxBackend, SandboxConf, bwrap_args};

/// bubblewrap 包装式后端（构造时探测 bwrap 二进制，一次）。
pub struct BwrapBackend {
    bwrap_path: Option<PathBuf>,
}

impl BwrapBackend {
    pub fn new() -> Self {
        Self {
            bwrap_path: which_bwrap(),
        }
    }

    /// 探测到的 bwrap 路径（诊断用；lib 非测试构建无调用方，allow 死码）。
    #[allow(dead_code)]
    pub fn path(&self) -> Option<&PathBuf> {
        self.bwrap_path.as_ref()
    }
}

impl Default for BwrapBackend {
    fn default() -> Self {
        Self::new()
    }
}

fn which_bwrap() -> Option<PathBuf> {
    // 常见显式路径优先（PATH 可能被清洗过），再扫 PATH。
    for candidate in ["/usr/bin/bwrap", "/bin/bwrap", "/usr/local/bin/bwrap"] {
        if std::path::Path::new(candidate).exists() {
            return Some(PathBuf::from(candidate));
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let p = dir.join("bwrap");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// 功能探针的墙钟上限（trivial 命令通常 <100ms；卡死按不可用收口，
/// 不拖住选型 / 状态页）。
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// bwrap 可用性功能探针（BUG-20261230-006）：用后端自身的 `wrap_command`
/// 组生产主形态参数（`for_executor` + 全盘 ro-bind + dev/proc/tmpfs +
/// **`--unshare-net`**）包一个 trivial 命令实跑。成功 = `Full`；失败 /
/// 超时 = `Unavailable`（reason 带退出形态与 bwrap stderr，状态页直接可读）。
///
/// conf 必须带 `--unshare-net`（`allow_network=false`，BUG-20261230-007）：
/// 决策表里 bwrap 的生产主形态就是禁网面（`--unshare-net` 是唯一真禁网；
/// 放网场景优先 landlock），而 006 修复批自引的失败形态
/// `Failed RTM_NEWADDR (Operation not permitted)` 恰是 netns 内 loopback
/// 带起失败——netns 带起是纯本地内核操作、不依赖任何外部网络或策略，
/// 网外探针在这类宿主（userns/mount 可用、net 带起被限）谎报 Full，
/// 禁网 exec 照样每次 reexec 硬死；同 crate 测试层先例
/// `bwrap_sandbox_capable` 与 nemesisbot/tests/executor.rs 判据也都以
/// 带网隔离形态实跑。探针必须测真正要跑的那个形态。代价（诚实标注）：
/// 放网 + landlock 缺内核 + netns 坏的宿主上 bwrap 兜底臂同样报
/// Unavailable（None → 调用方 warn 无盒降级——超收敛方向诚实，不硬死）。
/// 每调用一次实跑不缓存：与 landlock availability（每次构造 Ruleset 探测）
/// 同频同级，选型 / 状态页 / 每任务 executor 子进程各付一次 trivial spawn，
/// 量级可忽略。
pub(crate) fn probe_runnable(bwrap: &Path) -> Availability {
    let probe_backend = BwrapBackend {
        bwrap_path: Some(bwrap.to_path_buf()),
    };
    // BUG-20261230-007：allow_network=false——探针 conf 必须含
    // --unshare-net（生产主形态；见函数 doc 的保真度论证）。
    let conf = SandboxConf::for_executor(Path::new("/tmp"), false);
    let mut wrapped = match probe_backend.wrap_command(&conf, &Command::new("true")) {
        Ok(cmd) => cmd,
        Err(err) => return Availability::Unavailable(format!("bwrap probe wrap failed: {err}")),
    };
    wrapped
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // BUG-20261231-011：刚落盘的 shim/二进制 exec 偶发 ETXTBSY（CI 满载
    // 实证，同日两腿 MXC+coverage 先后中招）。spawn 失败是瞬时返回，重试
    // 代价近零；只对 spawn 臂重试——timeout/非零退出是探针的真实判定，
    // 不重试。
    let mut child = None;
    for attempt in 0..3u32 {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(250));
        }
        match wrapped.spawn() {
            Ok(c) => {
                child = Some(c);
                break;
            }
            Err(err) => {
                if attempt == 2 {
                    return Availability::Unavailable(format!("bwrap probe spawn failed: {err}"));
                }
            }
        }
    }
    let mut child = match child {
        Some(c) => c,
        None => {
            return Availability::Unavailable(
                "bwrap probe spawn failed: exhausted retries".to_string(),
            );
        }
    };
    let deadline = Instant::now() + PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Availability::Full;
                }
                let mut stderr = String::new();
                if let Some(mut pipe) = child.stderr.take() {
                    let _ = pipe.read_to_string(&mut stderr);
                }
                let stderr = stderr.trim();
                return Availability::Unavailable(format!(
                    "bwrap probe failed ({status}){}",
                    if stderr.is_empty() {
                        String::new()
                    } else {
                        format!(": {stderr}")
                    }
                ));
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Availability::Unavailable(format!(
                    "bwrap probe timed out after {PROBE_TIMEOUT:?}"
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(err) => {
                return Availability::Unavailable(format!("bwrap probe wait failed: {err}"));
            }
        }
    }
}

impl SandboxBackend for BwrapBackend {
    fn name(&self) -> &str {
        "bwrap"
    }

    fn form(&self) -> super::BackendForm {
        super::BackendForm::WrapCommand
    }

    fn availability(&self) -> Availability {
        match &self.bwrap_path {
            // BUG-20261230-006：二进制在场 ≠ 可用——功能探针实跑定档
            // （userns 被 sysctl/AppArmor 关掉的宿主上，此前恒 Full，
            // 禁网选型落 bwrap → 每次 reexec spawn 硬死；诚实 Unavailable
            // 让选型链走 landlock 缺口降级，与二进制缺席同路）。
            Some(path) => probe_runnable(path),
            None => Availability::Unavailable(
                "bwrap binary not found (install bubblewrap: apt install bubblewrap)".to_string(),
            ),
        }
    }

    fn wrap_command(&self, conf: &SandboxConf, cmd: &Command) -> Result<Command, String> {
        let bwrap = self
            .bwrap_path
            .as_ref()
            .ok_or_else(|| "bwrap binary not found".to_string())?;
        let mut wrapped = Command::new(bwrap);
        for arg in bwrap_args(conf) {
            wrapped.arg(arg);
        }
        // 原命令作为 bwrap 的 payload（program + args + env + cwd 原样搬运）。
        wrapped.arg(cmd.get_program());
        for arg in cmd.get_args() {
            wrapped.arg(arg);
        }
        if let Some(dir) = cmd.get_current_dir() {
            wrapped.current_dir(dir);
        }
        for (key, val) in cmd.get_envs() {
            match val {
                Some(v) => {
                    wrapped.env(key, v);
                }
                None => {
                    wrapped.env_remove(key);
                }
            }
        }
        Ok(wrapped)
    }
}
