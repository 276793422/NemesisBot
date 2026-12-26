//! 监督器测试支撑：假执行体（可编程定位 / 预检 / 拉起行为）+ 快速时序
//! + Rig（进程级串行锁 + 假桥已装 + 强杀替身）。
//!
//! 假执行体的「拉起」不起真进程——按行为起一个桥上假桌宠、或很快退出
//! （可附带后继假桌宠，模拟执行体的 panic 兜底自重启）。强杀路径的替身
//! 在 Rig 构造时注入：假桌宠的 pid 是编造的，任何测试路径都不许碰真进程。
//!
//! 桥注入纪律（B3）：Rig 构造时装好假桥并**清掉全局槽**——上一用例的
//! 假桌宠不许被本用例的监督线程误接管；测试预置「在场桌宠」一律在 Rig
//! 构造之后 `FakePet::start`（替换槽）。

#![allow(dead_code)]

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::executor::{ExecutorControl, Launched, Locate, Precheck};
use crate::policy::{Phase, Timing};
use crate::runtime::{KillFn, Runtime};
use crate::testutil::{self, FakePet, TempDir, wait_until};

/// 测试用时序：全部压到毫秒级（相对关系与生产一致）
pub fn fast_timing() -> Timing {
    Timing {
        handshake_wait: Duration::from_secs(2),
        handshake_poll: Duration::from_millis(20),
        probe_state_timeout: Duration::from_millis(800),
        command_timeout: Duration::from_secs(1),
        event_tick: Duration::from_millis(20),
        state_poll_interval: Duration::from_millis(120),
        successor_wait: Duration::from_millis(400),
        reprobe_step: Duration::from_millis(20),
        slow_poll: Duration::from_millis(60),
        user_stop_watch: Duration::from_millis(400),
        precheck_timeout: Duration::from_secs(1),
        stop_wait: Duration::from_secs(2),
        estop_stop_timeout: Duration::from_millis(500),
        tool_start_wait: Duration::from_secs(2),
        // quit 收尸窗：毫秒级即可（正常退出靠桥回执秒到；强杀兜底路径测试
        // 等它走完，真值 5s 会把用例拖成秒级）
        quit_kill_wait: Duration::from_millis(250),
        backoff_unit: Duration::from_millis(20),
    }
}

/// 假执行体的拉起行为（拉起本身 = 起一个桥上假桌宠；行为描述拉起之后的
/// 生命周期）
#[derive(Debug, Clone)]
pub enum Behavior {
    /// 假桌宠一直活着（正常执行体）
    Pet,
    /// 子进程很快退出，没有桌宠（起不来）
    DieAfter(Duration),
    /// 子进程很快退出，但一会儿之后出现一个后继假桌宠（panic 兜底自重启）
    SuccessorAfter(Duration),
}

/// 假执行体的可观测 / 可编程状态（快照）
#[derive(Debug, Clone)]
pub struct FakeState {
    /// 执行体路径（None = 缺席）
    pub exe: Option<PathBuf>,
    pub precheck: Precheck,
    pub behavior: Behavior,
    pub launches: u32,
    pub prechecks: u32,
    /// 起过的假桌宠（按拉起顺序；后继排在其后）
    pub pets: Vec<Arc<FakePet>>,
}

struct FakeExecState {
    exe: Option<PathBuf>,
    precheck: Precheck,
    behavior: Behavior,
    launches: u32,
    prechecks: u32,
    pets: Vec<Arc<FakePet>>,
    next_pid: u32,
}

/// 假执行体：不起真进程，行为全由 [`FakeExecState`] 决定
pub struct FakeExecutor {
    state: Arc<Mutex<FakeExecState>>,
    _dir: TempDir,
}

impl FakeExecutor {
    pub fn new(tag: &str) -> Self {
        // 执行体文件真实存在：预检缓存靠文件指纹（长度 + 修改时刻）命中
        let dir = TempDir::new(&format!("exe-{tag}"));
        let exe = testutil::write_fake_exe(
            &dir.path,
            "nemesisbot",
            "@echo fake executor",
            "echo fake executor",
        );
        Self {
            state: Arc::new(Mutex::new(FakeExecState {
                exe: Some(exe),
                precheck: Precheck::Capable,
                behavior: Behavior::Pet,
                launches: 0,
                prechecks: 0,
                pets: Vec::new(),
                next_pid: 5001,
            })),
            _dir: dir,
        }
    }

    pub fn state(&self) -> FakeState {
        let s = self.lock();
        FakeState {
            exe: s.exe.clone(),
            precheck: s.precheck.clone(),
            behavior: s.behavior.clone(),
            launches: s.launches,
            prechecks: s.prechecks,
            pets: s.pets.clone(),
        }
    }

    pub fn set_exe(&self, exe: Option<PathBuf>) {
        self.lock().exe = exe;
    }

    pub fn set_precheck(&self, precheck: Precheck) {
        self.lock().precheck = precheck;
    }

    pub fn set_behavior(&self, behavior: Behavior) {
        self.lock().behavior = behavior;
    }

    pub fn launches(&self) -> u32 {
        self.lock().launches
    }

    /// 预检次数（能力预检 / 缓存作废重检的断言面）
    pub fn prechecks(&self) -> u32 {
        self.lock().prechecks
    }

    pub fn pets(&self) -> Vec<Arc<FakePet>> {
        self.lock().pets.clone()
    }

    /// 最近一次拉起的假桌宠
    pub fn pet(&self) -> Arc<FakePet> {
        self.lock()
            .pets
            .last()
            .cloned()
            .expect("假执行体应已拉起过假桌宠")
    }

    /// 登记一个不是由「拉起」产生的后继假桌宠（占用下一个编造 pid，接管
    /// 桥——模拟 pet 侧自重启 / 独立形态的新实例）
    pub fn spawn_successor(&self) -> Arc<FakePet> {
        Self::spawn_successor_in(&self.state)
    }

    /// 后继登记的实现面：拉起句柄只持状态锁的弱引用，不经执行体本身
    fn spawn_successor_in(state: &Arc<Mutex<FakeExecState>>) -> Arc<FakePet> {
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        let pet = Arc::new(FakePet::start(s.next_pid));
        s.next_pid += 1;
        s.pets.push(Arc::clone(&pet));
        pet
    }

    /// 假执行体文件的路径
    pub fn exe_path(&self) -> PathBuf {
        self.lock().exe.clone().expect("测试里的执行体路径应已设置")
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeExecState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl ExecutorControl for FakeExecutor {
    fn resolve(&self) -> Locate {
        match &self.lock().exe {
            Some(exe) => Locate::Found(exe.clone()),
            None => Locate::Missing("测试注入：执行体缺席".into()),
        }
    }

    fn precheck(&self, _exe: &Path) -> Precheck {
        let mut state = self.lock();
        state.prechecks += 1;
        state.precheck.clone()
    }

    fn launch(&self, _exe: &Path) -> io::Result<Box<dyn Launched>> {
        let mut state = self.lock();
        state.launches += 1;
        let pid = state.next_pid;
        state.next_pid += 1;
        let behavior = state.behavior.clone();
        // 只有 Pet 行为真的起「进程里的桌宠」；DieAfter/SuccessorAfter 的
        // 子进程没活到握手——桥上没有桌宠，探测永远「不在场」
        let pet = match behavior {
            Behavior::Pet => {
                let pet = Arc::new(FakePet::start(pid));
                state.pets.push(Arc::clone(&pet));
                Some(pet)
            }
            _ => None,
        };
        drop(state);
        Ok(Box::new(FakeLaunched {
            pet,
            executor: Arc::downgrade(&self.state),
            behavior,
            launched_at: Instant::now(),
            exited: None,
        }))
    }
}

/// 假的已拉起进程：真实退出（[`FakePet::exit_with`]）即报退出；行为定时器
/// 到点替进程按剧本退出（可附带后继）。
struct FakeLaunched {
    /// `Behavior::Pet` 时在场的假桌宠；其余行为为 None（探测不可见）
    pet: Option<Arc<FakePet>>,
    /// 回指执行体状态的弱引用：行为 `SuccessorAfter` 要在退出瞬间补一个
    /// 后继假桌宠（trait 方法里只有 `&self` 拿不到外层 `Arc`，所以指状态锁）
    executor: std::sync::Weak<Mutex<FakeExecState>>,
    behavior: Behavior,
    launched_at: Instant,
    /// 无 pet 形态的退出证据（行为到点后置位；pet 形态的退出看 pet 本身）
    exited: Option<String>,
}

impl Launched for FakeLaunched {
    fn try_exit(&mut self) -> Option<String> {
        if let Some(pet) = &self.pet {
            let status = pet.exit_status();
            return (status >= 0).then(|| format!("退出码 {status}"));
        }
        let deadline = match self.behavior {
            Behavior::Pet => return None,
            Behavior::DieAfter(after) => after,
            Behavior::SuccessorAfter(after) => after,
        };
        if self.exited.is_none() && self.launched_at.elapsed() >= deadline {
            if let Some(state) = self
                .executor
                .upgrade()
                .filter(|_| matches!(self.behavior, Behavior::SuccessorAfter(_)))
            {
                FakeExecutor::spawn_successor_in(&state);
            }
            self.exited = Some("退出码 1".to_string());
        }
        self.exited.clone()
    }
}

/// 一个监督器测试台：假执行体 + Runtime（会话探针恒回「有可交互桌面」）+
/// 进程级串行锁（Rig 持锁期间同进程内其他测试台拿不到全局态）。drop 时
/// 停监督线程、停掉全部假桌宠。
pub struct Rig {
    pub executor: Arc<FakeExecutor>,
    pub rt: Runtime,
    kills: Arc<Mutex<Vec<(u32, String)>>>,
    _serial: MutexGuard<'static, ()>,
}

impl Rig {
    pub fn new(tag: &str) -> Self {
        Self::with_timing(tag, fast_timing())
    }

    pub fn with_timing(tag: &str, timing: Timing) -> Self {
        Self::with_timing_and_probe(tag, timing, || Some(true))
    }

    /// 带会话探针注入的测试台（测「没有可交互桌面」的阶段）
    pub fn with_timing_and_probe(
        tag: &str,
        timing: Timing,
        probe: impl Fn() -> Option<bool> + Send + Sync + 'static,
    ) -> Self {
        let serial = testutil::global_lock();
        testutil::ensure_bridge_installed();
        testutil::clear_active_pet();
        let executor = Arc::new(FakeExecutor::new(tag));
        let mut rt = Runtime::with_session_probe(timing, probe);
        let kills: Arc<Mutex<Vec<(u32, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&kills);
        // 测试台默认换掉强杀实现：只杀桥上活跃的那只假桌宠（pid 对得上才
        // 动手，对不上诚实报错）——测试路径绝不许碰真进程
        rt.set_kill_for_tests(Arc::new(move |pid: u32, image: &str| {
            log.lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((pid, image.to_string()));
            match testutil::active_pet() {
                Some(pet) if pet.pid() == pid => {
                    pet.exit_with(1);
                    Ok(())
                }
                Some(pet) => Err(format!("进程号不匹配（活跃 {} ≠ 请求 {pid}）", pet.pid())),
                None => Err("没有活跃的假桌宠".to_string()),
            }
        }) as KillFn);
        Self {
            executor,
            rt,
            kills,
            _serial: serial,
        }
    }

    /// 以「自动拉起」启动（auto_start=true：监督线程直接进启动中）
    pub fn start(&self) {
        assert!(
            self.rt.start(self.executor.clone(), true),
            "监督线程应能启动"
        );
    }

    /// 以「待机」启动（auto_start=false：不自动拉起，等人唤出或接管）
    pub fn start_standby(&self) {
        assert!(
            self.rt.start(self.executor.clone(), false),
            "监督线程（待机）应能启动"
        );
    }

    /// 等到指定阶段（返回是否等到）
    pub fn wait_phase(&self, want: Phase, timeout: Duration) -> bool {
        wait_until(timeout, || self.rt.phase() == want)
    }

    /// 等到不是 `phase`（返回离开后的阶段）
    pub fn wait_leaving(&self, phase: Phase, timeout: Duration) -> Phase {
        wait_until(timeout, || self.rt.phase() != phase);
        self.rt.phase()
    }

    /// 强杀替身的调用记录（pid, image）
    pub fn kills(&self) -> Vec<(u32, String)> {
        self.kills.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.rt.stop();
        for pet in self.executor.pets() {
            pet.exit_with(1);
        }
    }
}
