//! 监督器测试支撑：假执行体（可编程定位 / 预检 / 拉起行为）+ 快速时序。
//!
//! 假执行体的「拉起」不起真进程——按行为直接起一个假桌宠（写端口文件）、
//! 或报告子进程很快退出（可附带后继假桌宠，模拟执行体的 panic 兜底自重启）。

#![allow(dead_code)]

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::executor::{ExecutorControl, Launched, Locate, Precheck};
use crate::policy::{Phase, Timing};
use crate::runtime::Runtime;
use crate::testutil::{FakePet, TempDir, wait_until};

/// 测试用时序：全部压到毫秒级（相对关系与生产一致）
pub fn fast_timing() -> Timing {
    Timing {
        connect_timeout: Duration::from_millis(80),
        handshake_wait: Duration::from_secs(2),
        handshake_poll: Duration::from_millis(20),
        probe_hello_timeout: Duration::from_millis(500),
        probe_state_timeout: Duration::from_millis(800),
        command_timeout: Duration::from_secs(1),
        event_tick: Duration::from_millis(20),
        // 保活间隔必须大于超时窗（生产 120s > 10s）：下一发保活会重置在途
        // 时刻，间隔更短 = 半开连接永远探不出来
        keepalive_interval: Duration::from_millis(400),
        keepalive_timeout: Duration::from_millis(150),
        unresponsive_refresh: Duration::from_millis(60),
        successor_wait: Duration::from_millis(400),
        reprobe_step: Duration::from_millis(20),
        slow_poll: Duration::from_millis(60),
        user_stop_watch: Duration::from_millis(400),
        precheck_timeout: Duration::from_secs(1),
        stop_wait: Duration::from_secs(2),
        estop_stop_timeout: Duration::from_millis(500),
        tool_start_wait: Duration::from_secs(2),
        backoff_unit: Duration::from_millis(20),
    }
}

/// 假执行体的拉起行为
#[derive(Debug, Clone)]
pub enum Behavior {
    /// 拉起 = 起一个假桌宠并写端口文件（正常执行体）
    Pet,
    /// 子进程很快退出，没有桌宠（起不来）
    DieAfter(Duration),
    /// 子进程很快退出，但一会儿之后出现一个后继假桌宠（panic 兜底自重启）
    SuccessorAfter(Duration),
}

/// 假执行体的可观测 / 可编程状态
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

/// 假执行体：不碰磁盘，行为全由 [`FakeState`] 决定
pub struct FakeExecutor {
    state: Arc<Mutex<FakeState>>,
    port_file: PathBuf,
}

impl FakeExecutor {
    pub fn new(port_file: PathBuf, exe: PathBuf) -> Self {
        // 执行体文件真实存在：预检缓存靠文件指纹（长度 + 修改时刻）命中
        std::fs::write(&exe, b"fake executor").expect("写假执行体文件");
        Self {
            state: Arc::new(Mutex::new(FakeState {
                exe: Some(exe),
                precheck: Precheck::Capable,
                behavior: Behavior::Pet,
                launches: 0,
                prechecks: 0,
                pets: Vec::new(),
            })),
            port_file,
        }
    }

    pub fn state(&self) -> FakeState {
        self.lock().clone()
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

    /// 登记一个不是由「拉起」产生的假桌宠（测试预置的在场桌宠），
    /// 测试台 drop 时一并停掉
    pub fn track(&self, pet: FakePet) -> Arc<FakePet> {
        let pet = Arc::new(pet);
        self.lock().pets.push(Arc::clone(&pet));
        pet
    }

    /// 假执行体文件的路径
    pub fn exe_path(&self) -> PathBuf {
        self.lock().exe.clone().expect("测试里的执行体路径应已设置")
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FakeState> {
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
        match state.behavior.clone() {
            Behavior::Pet => {
                let pid = 5000 + state.launches;
                let pet = Arc::new(FakePet::start(&self.port_file, pid));
                state.pets.push(Arc::clone(&pet));
                Ok(Box::new(FakeLaunched {
                    exits_at: None,
                    _pet: Some(pet),
                }))
            }
            Behavior::DieAfter(after) => Ok(Box::new(FakeLaunched {
                exits_at: Some(Instant::now() + after),
                _pet: None,
            })),
            Behavior::SuccessorAfter(after) => {
                let state = Arc::clone(&self.state);
                let port_file = self.port_file.clone();
                thread::spawn(move || {
                    thread::sleep(after);
                    state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .pets
                        .push(Arc::new(FakePet::start(&port_file, 7000)));
                });
                Ok(Box::new(FakeLaunched {
                    exits_at: Some(Instant::now() + Duration::from_millis(30)),
                    _pet: None,
                }))
            }
        }
    }
}

/// 假的已拉起进程：到点就报告退出
struct FakeLaunched {
    exits_at: Option<Instant>,
    /// 保活引用（假桌宠的线程本来就持有自身状态，这里只是语义上对齐
    /// 「子进程句柄」）
    _pet: Option<Arc<FakePet>>,
}

impl Launched for FakeLaunched {
    fn try_exit(&mut self) -> Option<String> {
        self.exits_at
            .is_some_and(|at| Instant::now() >= at)
            .then(|| "退出状态 1".to_string())
    }
}

/// 一个监督器测试台：临时目录 + 端口文件 + 假执行体 + Runtime（会话探针
/// 恒回「有可交互桌面」）。drop 时停监督线程、停掉全部假桌宠。
pub struct Rig {
    _tmp: TempDir,
    pub port_file: PathBuf,
    pub executor: Arc<FakeExecutor>,
    pub rt: Runtime,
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
        let tmp = TempDir::new(tag);
        let port_file = tmp.join("pet.port");
        let executor = Arc::new(FakeExecutor::new(
            port_file.clone(),
            tmp.join("nemesisbot.exe"),
        ));
        let rt = Runtime::with_session_probe(port_file.clone(), timing, probe);
        Self {
            _tmp: tmp,
            port_file,
            executor,
            rt,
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
}

impl Drop for Rig {
    fn drop(&mut self) {
        for pet in self.executor.pets() {
            pet.kill();
        }
        self.rt.stop();
    }
}
