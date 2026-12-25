//! 执行体抽象：桌宠执行体在哪、能不能用、怎么拉起。
//!
//! 监督线程只认 [`ExecutorControl`] 这三个动作（定位 / 预检 / 拉起），具体
//! 怎么做到由 [`LocalExecutor`] 实现（宿主可执行文件 `nemesisbot.exe`——壳
//! 跑在 gateway 进程内，`current_exe` 即它；可用环境变量覆盖路径）。测试注
//! 入假实现。
//!
//! 壳对执行体进程只有「拉起」与「观察是否已退出」两个动作——**不结束任何
//! 桌宠进程**（唯一的例外是预检 `--pet-check` 子进程超时：那是壳自己起的、
//! 不是桌宠实例）。

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use crate::platform::no_window_flags;
use crate::policy::Timing;

/// 执行体路径覆盖的环境变量（非空 = 以它为准）
pub const EXE_OVERRIDE_ENV: &str = "NEMESIS_DESKTOPPET_EXE";

/// 桌宠侧端口文件环境变量（拉起时恒显式透传——隔离实例的私有端口文件
/// 靠它生效）
pub const PET_PORT_FILE_ENV: &str = "DESKTOP_PET_PORT_FILE";

/// 壳侧端口文件覆盖的环境变量（非空 = 以它为准）。壳与桌宠必须看同一个
/// 端口文件——拉起时它恒经 [`PET_PORT_FILE_ENV`] 透传给桌宠。隔离实例与
/// 测试靠它把落点指到私有路径；不设 = 宿主自有配置目录下的私有落点
/// （2026-12-25 属主绑定：只有拉起者 gateway 知道路径），宿主没给自有
/// 目录才降级系统临时目录全局落点。
pub const PORT_FILE_OVERRIDE_ENV: &str = "NEMESIS_DESKTOPPET_PORT_FILE";

/// 端口文件名（真相源：`pet/src/lib.rs` 的默认落点）
pub const PORT_FILE_NAME: &str = "desktop-pet.port";

/// 能力声明行前缀（真相源：`pet/src/lib.rs` 的 `capability_line`——
/// nemesisbot 的 `--pet-check` 短路径输出同一行）
pub const CAPS_PREFIX: &str = "desktop-pet caps managed=1 supervisor=1 version=";

/// 拉起 pet 形态时注入的角色 env（nemesisbot 角色短路判据：
/// `NEMESISBOT_ROLE=desktoppet` + 无 CLI 参数 → pet_worker 完整装配）
pub const PET_ROLE_ENV: &str = "NEMESISBOT_ROLE";

/// 拉起 pet 形态时注入的托管标记 env（pet 进程侧经 `pet_start` config 的
/// `managed:true` 键开启监督者租约——生死绑定在线监督者连接）
pub const PET_MANAGED_ENV: &str = "NEMESISBOT_PET_MANAGED";

/// pet 独立 home 覆盖的环境变量（壳侧；非空 = 以它为准）
pub const PET_HOME_OVERRIDE_ENV: &str = "NEMESIS_DESKTOPPET_HOME";

/// pet 独立 home 的默认目录名（相对用户主目录）。**必须独立于托盘 bot 的
/// `~/.nemesisbot`**：pet 形态是完整 gateway，会取 `<home>/.gateway.lock`，
/// 与托盘 gateway 同 home 必撞锁（第二个进程起不来）。
pub const PET_HOME_DIR_NAME: &str = ".nemesisbot-pet";

/// 统一通道反连 WS 配置文件环境变量（拉起时条件注入——落点派生得出的实例
/// 才注；pet 侧每次连接尝试重读该文件拾最新 token，gateway 重启零停机跟进）
pub const PET_WS_CONNECT_ENV: &str = "NEMESIS_PET_WS_CONNECT";

/// WS 配置文件名。跨编译单元契约：真相源 = `nemesisbot/src/pet_hub.rs` 的
/// `PET_WS_CONFIG_FILE`，两侧字面量必须一致（pet 侧测试锁名）；落点 =
/// 插件自有配置目录下（gateway `build_pet_link` 写同一文件）。
pub const PET_WS_CONFIG_FILE_NAME: &str = "desktop-pet.ws.json";

/// 环境变量覆盖取值（纯函数形态；空白 = 没设）——执行体路径与端口文件共用
pub fn override_from(value: Option<String>) -> Option<PathBuf> {
    let raw = value?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

/// 执行体路径覆盖的环境变量取值（纯函数形态；空白 = 没设）
pub fn exe_override_from(value: Option<String>) -> Option<PathBuf> {
    override_from(value)
}

/// pet 独立 home 落点决策（纯函数形态）：壳侧覆盖 env 优先，否则用户主目录
/// 下的 [`PET_HOME_DIR_NAME`]；连用户主目录都取不到 = None（调用方诚实报错，
/// 不猜落点——猜错就是撞托盘 gateway 的锁）。
pub fn pet_home_from(
    override_path: Option<PathBuf>,
    user_profile: Option<&Path>,
) -> Option<PathBuf> {
    override_path.or_else(|| user_profile.map(|h| h.join(PET_HOME_DIR_NAME)))
}

/// 端口文件落点决策（纯函数形态）：覆盖路径优先（隔离实例/测试显式钉死）；
/// 其次宿主自有配置目录下的 [`PORT_FILE_NAME`]——**本 gateway 私有会合**
/// （Dashboard 模型「地址即身份」：只有拉起者知道路径，外来 gateway 拿不到）；
/// 宿主连自有目录都没给 = 降级 `temp_dir` 全局落点（与桌宠独立运行时的
/// 默认落点同一个文件，多脑互连在降级形态下靠 pet 侧单属主认领兜底）。
pub fn port_file_from(
    override_path: Option<PathBuf>,
    owned_dir: Option<&Path>,
    temp_dir: &Path,
) -> PathBuf {
    if let Some(p) = override_path {
        return PathBuf::from(p.to_string_lossy().trim());
    }
    if let Some(dir) = owned_dir {
        return dir.join(PORT_FILE_NAME);
    }
    temp_dir.join(PORT_FILE_NAME)
}

/// WS 配置文件落点决策（纯函数形态）：宿主自有配置目录下的
/// [`PET_WS_CONFIG_FILE_NAME`]——gateway 装配期经同源 vtable 槽写同一文件，
/// 壳侧派生即指向 gateway 写的地址；目录缺席 = None（不注入 env，pet 无
/// WS 客户端，兼容窗口）。文件此刻不在场是合法态：装配时序上 gateway 在
/// np_start 之后才写出，pet 侧每次连接尝试重读、缺席退避。
pub fn ws_config_file_from(owned_dir: Option<&Path>) -> Option<PathBuf> {
    owned_dir.map(|dir| dir.join(PET_WS_CONFIG_FILE_NAME))
}

/// 定位结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Locate {
    Found(PathBuf),
    /// 没找到；内附人话原因（面板 / 工具回包直接展示）
    Missing(String),
}

/// 预检结果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Precheck {
    /// 能力声明对得上，可以拉起
    Capable,
    /// 执行体明确不具备托管能力（`--pet-check` 跑完了输出对不上，或对
    /// `--pet-check` 无响应——不认识这个参数的旧版本会把它当普通启动）
    Incompatible(String),
    /// 瞬时错误（拉不起来 / 状态读取失败）——不缓存，下一轮重跑
    Unavailable(String),
}

/// 监督线程眼里的执行体控制面
pub trait ExecutorControl: Send + Sync {
    /// 执行体在哪
    fn resolve(&self) -> Locate;
    /// 执行体能不能用
    fn precheck(&self, exe: &Path) -> Precheck;
    /// 拉起托管形态的桌宠
    fn launch(&self, exe: &Path) -> io::Result<Box<dyn Launched>>;
}

/// 一个已拉起的执行体进程（壳只观察，不结束）
pub trait Launched: Send {
    /// 进程已退出则返回退出描述
    fn try_exit(&mut self) -> Option<String>;
}

/// 定位决策（纯函数）：覆盖路径优先，其次宿主可执行文件（壳跑在 gateway
/// 进程内，`current_exe` 就是 nemesisbot.exe——pet 形态执行体与宿主同一份）。
pub fn locate_exe(override_path: Option<&Path>, host_exe: Option<&Path>) -> Locate {
    if let Some(path) = override_path {
        return if path.is_file() {
            Locate::Found(path.to_path_buf())
        } else {
            Locate::Missing(format!(
                "{EXE_OVERRIDE_ENV} 指定的执行体不存在：{}",
                path.display()
            ))
        };
    }
    match host_exe {
        Some(exe) => Locate::Found(exe.to_path_buf()),
        None => Locate::Missing("取不到宿主程序路径，无法定位执行体".into()),
    }
}

/// 从 `--pet-check` 的标准输出里取版本号（某一行须精确等于能力声明行）
pub fn parse_capability_line(stdout: &str) -> Option<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter_map(|line| line.strip_prefix(CAPS_PREFIX))
        .map(str::trim)
        .find(|version| !version.is_empty())
        .map(str::to_string)
}

/// 跑一次预检：执行体 `--pet-check` 应当打印能力声明后立刻退出（nemesisbot
/// 的 pet 形态短路径）。
///
/// 超时结束的是**壳自己起的预检子进程**（旧版执行体不认识 `--pet-check`，会把
/// 它当普通启动参数拉出一个可见桌宠——必须由壳收掉）。
pub fn run_capability_check(exe: &Path, timeout: Duration) -> Precheck {
    let mut child = match Command::new(exe)
        .arg("--pet-check")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .no_window()
        .spawn()
    {
        Ok(child) => child,
        Err(e) => return Precheck::Unavailable(format!("预检拉起失败：{e}")),
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Precheck::Incompatible(
                        "执行体对 --pet-check 无响应（可能是不支持托管形态的旧版本）".into(),
                    );
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Precheck::Unavailable(format!("预检进程状态读取失败：{e}"));
            }
        }
    }
    match child.wait_with_output() {
        Ok(out) => match parse_capability_line(&String::from_utf8_lossy(&out.stdout)) {
            Some(_) => Precheck::Capable,
            None => Precheck::Incompatible(
                "执行体对 --pet-check 的输出里没有能力声明（需要支持 pet 形态的版本）".into(),
            ),
        },
        Err(e) => Precheck::Unavailable(format!("预检输出读取失败：{e}")),
    }
}

/// 拉起托管形态的桌宠（nemesisbot pet 形态：纯桌宠宿主 + 进程内 dll 桌宠
/// UI，零 gateway 装配）。stdin / stdout 丢弃；stderr 落日志文件（每次拉起截断；文件开不出
/// 来就丢弃）。环境注入四件套 + 反连信封：
/// - [`PET_PORT_FILE_ENV`]：端口文件落点（既有链，不变）；
/// - [`PET_ROLE_ENV`]＝`desktoppet`：nemesisbot 角色短路的判据；
/// - [`PET_MANAGED_ENV`]＝`1`：托管形态（监督者租约生死绑定本壳）；
/// - `NEMESISBOT_HOME`＝[`pet_home_from`](fn@pet_home_from) 的落点：独立
///   home 防与托盘 gateway 撞 `.gateway.lock`；
/// - [`PET_WS_CONNECT_ENV`]＝`ws_config_file`：统一通道反连 WS 配置文件
///   落点（None = 不注入，pet 无 WS 客户端——行协议兼容窗口）。
pub fn launch_managed(
    exe: &Path,
    port_file: &Path,
    ws_config_file: Option<&Path>,
    pet_home: &Path,
    err_log: Option<&Path>,
) -> io::Result<Child> {
    let mut cmd = Command::new(exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .env(PET_PORT_FILE_ENV, port_file)
        .env(PET_ROLE_ENV, "desktoppet")
        .env(PET_MANAGED_ENV, "1")
        .env("NEMESISBOT_HOME", pet_home);
    if let Some(ws) = ws_config_file {
        cmd.env(PET_WS_CONNECT_ENV, ws);
    }
    cmd.stderr(match err_log.map(std::fs::File::create) {
        Some(Ok(file)) => Stdio::from(file),
        _ => Stdio::null(),
    });
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    cmd.no_window().spawn()
}

/// 本机执行体：宿主可执行文件（`nemesisbot.exe`，可用 [`EXE_OVERRIDE_ENV`] 覆盖）
pub struct LocalExecutor {
    exe_override: Option<PathBuf>,
    pet_home_override: Option<PathBuf>,
    port_file: PathBuf,
    ws_config_file: Option<PathBuf>,
    err_log: Option<PathBuf>,
    timing: Timing,
}

impl LocalExecutor {
    pub fn new(port_file: PathBuf, timing: Timing) -> Self {
        Self {
            exe_override: None,
            pet_home_override: None,
            port_file,
            ws_config_file: None,
            err_log: None,
            timing,
        }
    }

    /// 执行体 stderr 的落点
    pub fn with_err_log(mut self, path: PathBuf) -> Self {
        self.err_log = Some(path);
        self
    }

    /// 统一通道反连 WS 配置文件落点（`ws_config_file_from` 的派生结果；
    /// None = 不注入 env，pet 无 WS 客户端）
    pub fn with_ws_config_file(mut self, path: PathBuf) -> Self {
        self.ws_config_file = Some(path);
        self
    }

    /// 从环境变量读执行体路径与 pet 独立 home 覆盖（空白 = 没设）。pet home
    /// 落点 = [`PET_HOME_OVERRIDE_ENV`] > 用户主目录下的
    /// [`PET_HOME_DIR_NAME`]；主目录也取不到 = None（launch 诚实报错）。
    pub fn with_env_override(mut self) -> Self {
        self.exe_override = exe_override_from(std::env::var(EXE_OVERRIDE_ENV).ok());
        self.pet_home_override = override_from(std::env::var(PET_HOME_OVERRIDE_ENV).ok());
        self
    }

    /// pet 独立 home 落点（构造期决策的展开；None = 诚实报错不猜）
    fn pet_home(&self) -> Option<PathBuf> {
        let user_profile = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty());
        pet_home_from(self.pet_home_override.clone(), user_profile.as_deref())
    }
}

impl ExecutorControl for LocalExecutor {
    fn resolve(&self) -> Locate {
        locate_exe(
            self.exe_override.as_deref(),
            std::env::current_exe().ok().as_deref(),
        )
    }

    fn precheck(&self, exe: &Path) -> Precheck {
        run_capability_check(exe, self.timing.precheck_timeout)
    }

    fn launch(&self, exe: &Path) -> io::Result<Box<dyn Launched>> {
        let Some(home) = self.pet_home() else {
            return Err(io::Error::other(format!(
                "pet 独立 home 落点取不到（{PET_HOME_OVERRIDE_ENV} 与用户主目录都缺席）"
            )));
        };
        launch_managed(
            exe,
            &self.port_file,
            self.ws_config_file.as_deref(),
            &home,
            self.err_log.as_deref(),
        )
        .map(|child| Box::new(ChildProcess { child }) as Box<dyn Launched>)
    }
}

/// 真实子进程的 [`Launched`]
struct ChildProcess {
    child: Child,
}

impl Launched for ChildProcess {
    fn try_exit(&mut self) -> Option<String> {
        match self.child.try_wait() {
            Ok(Some(status)) => Some(format!("退出状态 {status}")),
            Ok(None) => None,
            Err(e) => Some(format!("退出状态读取失败：{e}")),
        }
    }
}

/// 进程创建的无窗旗标（执行体是控制台子系统程序——不设会冒出一个黑框）
trait NoWindow {
    fn no_window(&mut self) -> &mut Command;
}

impl NoWindow for Command {
    fn no_window(&mut self) -> &mut Command {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            self.creation_flags(no_window_flags());
        }
        #[cfg(not(windows))]
        {}
        self
    }
}

/// 文件指纹（长度 + 修改时刻）：执行体换没换
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
}

/// 取文件指纹（读不到 = None，调用方按「不缓存」处理）
pub fn file_fingerprint(path: &Path) -> Option<FileFingerprint> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileFingerprint {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

/// 预检缓存：同一个执行体（指纹相同）只预检一次；只缓存终局判定
/// （[`Precheck::Capable`] / [`Precheck::Incompatible`]），瞬时错误每轮重跑。
/// 执行体换了（指纹变化）或人点了「唤出」（[`Self::invalidate`]）就重检。
#[derive(Debug, Default)]
pub struct PrecheckCache {
    fingerprint: Option<FileFingerprint>,
    verdict: Option<Precheck>,
}

impl PrecheckCache {
    /// 命中缓存直接回；否则跑 `run` 并按结果决定缓存与否
    pub fn check(&mut self, exe: &Path, run: impl FnOnce(&Path) -> Precheck) -> Precheck {
        let fingerprint = file_fingerprint(exe);
        if let (Some(now), Some(cached)) = (fingerprint, self.verdict.as_ref())
            && self.fingerprint == Some(now)
        {
            return cached.clone();
        }
        let verdict = run(exe);
        *self = if matches!(verdict, Precheck::Unavailable(_)) {
            Self::default()
        } else {
            Self {
                fingerprint,
                verdict: Some(verdict.clone()),
            }
        };
        verdict
    }

    /// 作废缓存（下一次定位后重新预检）
    pub fn invalidate(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests;
