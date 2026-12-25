//! 监督线程：桌宠的接管 / 拉起 / 丢失重拉 / 停机。
//!
//! 纪律：
//! - **壳不结束任何桌宠进程**——用户关闭桌宠记为 `UserStopped`，不重拉；
//!   关闭之后、退出之前的那一小会儿里它还回握手，也不重新接管（见
//!   [`ClosedPet`]）；
//! - 只在探测为「不在场」时才拉起；挂起态（锁屏 / 睡眠）= 接管后等它醒；
//! - 丢失 / 拉起失败后先「等后继」：执行体的 panic 兜底会 spawn 后继再
//!   自退，壳手里的子进程退出 ≠ 桌宠死亡，直接重拉会留下双实例；
//! - 停机只断开监督者连接、不发 quit——托管桌宠靠租约归零自退，独立
//!   形态的桌宠原样留着。
//!
//! 状态在监督线程里单写（`Supervisor.core`），经 `Arc<Mutex<Snapshot>>`
//! 发布给工具面 / 状态查询；控制命令经 mpsc 通道进入线程。

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::executor::{ExecutorControl, Launched, Locate, Precheck, PrecheckCache};
use crate::logging;
use crate::platform::interactive_session;
use crate::policy::{self, Phase, Timing};
use crate::protocol::{self, PetInfo, Probe, SupervisorConn};

/// 面板「最近动态」保留条数
pub const RECENT_CAP: usize = 12;

/// 「最近动态」的一行
#[derive(Debug, Clone)]
pub struct RecentEntry {
    pub text: String,
    pub at: Instant,
}

/// 对外发布的运行态快照
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub phase: Phase,
    /// 桌宠进程号（挂起态下暂时读不到 = None）
    pub pid: Option<u32>,
    /// 桌宠自报的形态（true = 托管）
    pub managed: Option<bool>,
    pub pet_version: Option<String>,
    pub port: Option<u16>,
    /// 丢失后重新接管的次数
    pub restarts: u32,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
    /// 桌宠最近一个事件（动作 / 呼出控制台）
    pub last_event: Option<String>,
    /// 最近动态（最新在前，至多 [`RECENT_CAP`] 条）
    pub recent: Vec<RecentEntry>,
    /// 受理过的面板唤出请求累计数（工具面据此判断「这次唤出已被处理」）
    pub relaunches: u64,
    /// 以失败收场的拉起尝试累计数（找不到执行体 / 不兼容 / 没等到端口 /
    /// 启动即退——工具面据此判断「这次唤出又失败了」）
    pub failed_attempts: u64,
}

impl Snapshot {
    pub fn stopped() -> Self {
        Self {
            phase: Phase::Stopped,
            ..Self::EMPTY_BASE
        }
    }

    /// 「启动中」基线：与 `Runtime::start` 发布给共享快照的相位同相——
    /// 监督线程的私有 core 必须从它出发（`auto_launches` 闸一开始就是开
    /// 的），否则线程在第一次发布前会把 Stopped 当真，永远 park 不拉起。
    pub fn starting() -> Self {
        Self {
            phase: Phase::Starting,
            ..Self::EMPTY_BASE
        }
    }

    /// 「待机」基线：`auto_start` 关时的监督线程初相——同相纪律同
    /// [`Snapshot::starting`]（共享快照与线程私有 core 必须同相）。
    pub fn standby() -> Self {
        Self {
            phase: Phase::Standby,
            ..Self::EMPTY_BASE
        }
    }

    const EMPTY_BASE: Self = Self {
        phase: Phase::Stopped,
        pid: None,
        managed: None,
        pet_version: None,
        port: None,
        restarts: 0,
        consecutive_failures: 0,
        last_error: None,
        last_event: None,
        recent: Vec::new(),
        relaunches: 0,
        failed_attempts: 0,
    };

    fn clear_identity(&mut self) {
        self.pid = None;
        self.managed = None;
        self.pet_version = None;
        self.port = None;
    }

    /// `np_status` 的载荷（扁平 JSON + 急停位）
    pub fn to_json(&self, frozen: bool) -> Value {
        let recent: Vec<Value> = self
            .recent
            .iter()
            .map(|entry| {
                json!({
                    "text": entry.text,
                    "age_secs": entry.at.elapsed().as_secs(),
                })
            })
            .collect();
        json!({
            "phase": self.phase,
            "phase_label": self.phase.label(),
            "pid": self.pid,
            "managed": self.managed,
            "pet_version": self.pet_version,
            "port": self.port,
            "restarts": self.restarts,
            "consecutive_failures": self.consecutive_failures,
            "last_error": self.last_error,
            "last_event": self.last_event,
            "recent": recent,
            "frozen": frozen,
        })
    }
}

/// 发给监督线程的控制命令
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    /// 停机：断开监督者连接、线程退出（不发 quit）
    Stop,
    /// 面板请求唤出（重新定位 + 重新预检 + 拉起）
    Launch,
    /// 重读一次状态
    Kick,
}

/// 控制通道一轮读取的结论（多个标记可以同时成立）
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Control {
    stop: bool,
    relaunch: bool,
    kick: bool,
}

impl Control {
    const STOP: Control = Control {
        stop: true,
        relaunch: false,
        kick: false,
    };
}

/// 「确保桌宠在场」一步的结果
enum Ensure {
    Stop,
    /// 这一拍没成（已退避 / 已慢轮询），下一拍重来
    Lost,
    Connected(SupervisorConn),
}

/// 事件连接一个回合的结局
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Stop,
    Again,
}

/// 探测 / 握手看到的桌宠在场形态
enum Presence {
    Alive(PetInfo),
    Suspended(u16),
}

/// 拉起后等握手的结果
enum Handshake {
    Stop,
    Up(Presence),
    Exited(String),
    Timeout,
}

/// 用户刚关闭的那只桌宠。
///
/// 桌宠关闭自己是两步：先把退出事件广播给监督者，下一帧循环才真正退出。
/// 事件到达之后的一小会儿里它还在监听、还回握手，但引擎已经不应答指令——
/// 这时去探测，看到的是「挂起态」。不设防的话监督线程会把它当成在场的桌宠
/// 重新接管，紧接着连接断开、判成丢失、自动重拉：用户亲手关掉的桌宠又回来
/// 了。记下被关闭的是哪一只（进程号 + 监听端口），探测命中它就按不在场处理。
///
/// 这道闸只认这一只：别的端口、或同一端口上换了一只，照常接管；它真的走了
/// （端口文件还指着它的端口，却已经连不上）闸就撤掉。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClosedPet {
    /// 关闭时已知的进程号（挂起态下读不到 = None，只按端口认）
    pid: Option<u32>,
    port: u16,
}

impl ClosedPet {
    /// 这次探测看到的是不是这只已关闭的桌宠
    fn matches(self, probe: &Probe) -> bool {
        match probe {
            // 同一个端口上换了一只（进程号不同）= 新的桌宠，不是它
            Probe::Alive(info) => {
                info.port == self.port && self.pid.is_none_or(|pid| pid == info.pid)
            }
            // 挂起态读不到进程号：只按端口认
            Probe::Unresponsive { port } => *port == self.port,
            Probe::Gone => false,
        }
    }

    /// 这次探测能不能证明它已经走了：端口文件还指着它的端口，却已经连不上
    /// （桌宠的监听套接字随进程一起关——连不上就是进程不在了）
    fn proven_gone(self, probe: &Probe, port_file_port: Option<u16>) -> bool {
        matches!(probe, Probe::Gone) && port_file_port == Some(self.port)
    }
}

type SessionProbe = Arc<dyn Fn() -> Option<bool> + Send + Sync>;

// ---------------------------------------------------------------------------
// Runtime：工具面 / 导出面手里的句柄
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Worker {
    tx: Option<Sender<Cmd>>,
    thread: Option<JoinHandle<()>>,
}

/// 桌宠监督器句柄（可克隆；线程在首次 [`Runtime::start`] 时拉起）
pub struct Runtime {
    shared: Arc<Mutex<Snapshot>>,
    worker: Mutex<Worker>,
    port_file: PathBuf,
    timing: Timing,
    session_probe: SessionProbe,
}

impl Runtime {
    pub fn new(port_file: PathBuf, timing: Timing) -> Self {
        Self::with_session_probe(port_file, timing, interactive_session)
    }

    /// 带会话探针注入的构造器（测试用：不经真实登录会话判定）
    pub fn with_session_probe(
        port_file: PathBuf,
        timing: Timing,
        probe: impl Fn() -> Option<bool> + Send + Sync + 'static,
    ) -> Self {
        Self {
            shared: Arc::new(Mutex::new(Snapshot::stopped())),
            worker: Mutex::new(Worker::default()),
            port_file,
            timing,
            session_probe: Arc::new(probe),
        }
    }

    /// 起监督线程（幂等：已在跑就只踢一脚）。`auto_start` = 是否随网关
    /// 启动自动拉起（壳配置 `auto_start`，缺省关）：开 = 直接进入启动中；
    /// 关 = 待机（等人唤出，或接管独立形态的桌宠）。
    pub fn start(&self, executor: Arc<dyn ExecutorControl>, auto_start: bool) -> bool {
        let mut worker = self.lock_worker();
        if worker.tx.is_some() {
            let alive = worker
                .tx
                .as_ref()
                .is_some_and(|tx| tx.send(Cmd::Kick).is_ok());
            if alive {
                return true;
            }
            // 上一个线程已经退出，收尸后重起
            Self::reap(&mut worker, self.timing.stop_wait);
        }
        // 先定初相再起线程：线程的第一次发布会覆盖它，不会反过来。线程
        // 私有 core 与共享快照同相——若从 stopped 起步，`auto_launches` 闸
        // 在第一次发布前是关的，线程会永远 park 不拉起（待机同相语义见
        // [`Snapshot::standby`]）。
        let initial = if auto_start {
            Snapshot::starting()
        } else {
            Snapshot::standby()
        };
        self.publish(|snapshot| *snapshot = initial.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        let supervisor = Supervisor {
            executor,
            core: initial,
            shared: Arc::clone(&self.shared),
            rx,
            precheck: PrecheckCache::default(),
            timing: self.timing,
            port_file: self.port_file.clone(),
            session_probe: Arc::clone(&self.session_probe),
            alive_since: None,
            awaiting_successor: false,
            lost: false,
            lost_at: None,
            reprobe_until: None,
            closed_pet: None,
            pre_unavailable: None,
        };
        match std::thread::Builder::new()
            .name("desktoppet-supervisor".into())
            .spawn(move || supervisor.run())
        {
            Ok(handle) => {
                worker.tx = Some(tx);
                worker.thread = Some(handle);
                true
            }
            Err(e) => {
                self.publish(|snapshot| snapshot.phase = Phase::Stopped);
                logging::error(&format!("监督线程起不来：{e}"));
                false
            }
        }
    }

    /// 停机：发 Stop 并有界等待线程退出。返回线程是否已退出（没在跑也算）。
    /// 只断开监督者连接，不发 quit。
    pub fn stop(&self) -> bool {
        let mut worker = self.lock_worker();
        if let Some(tx) = worker.tx.as_ref() {
            let _ = tx.send(Cmd::Stop);
        }
        let finished = Self::reap(&mut worker, self.timing.stop_wait);
        if finished {
            worker.tx = None;
        }
        finished
    }

    /// 面板请求唤出
    pub fn request_launch(&self) -> bool {
        self.send(Cmd::Launch)
    }

    /// 让监督线程立刻重读一次状态
    pub fn kick(&self) -> bool {
        self.send(Cmd::Kick)
    }

    fn send(&self, cmd: Cmd) -> bool {
        self.lock_worker()
            .tx
            .as_ref()
            .is_some_and(|tx| tx.send(cmd).is_ok())
    }

    pub fn snapshot(&self) -> Snapshot {
        self.lock_shared().clone()
    }

    /// 当前阶段（测试与夹具读；生产快照走 [`Runtime::snapshot`]）
    #[cfg(test)]
    pub fn phase(&self) -> Phase {
        self.lock_shared().phase
    }

    pub fn timing(&self) -> Timing {
        self.timing
    }

    fn lock_worker(&self) -> std::sync::MutexGuard<'_, Worker> {
        self.worker.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_shared(&self) -> std::sync::MutexGuard<'_, Snapshot> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, edit: impl FnOnce(&mut Snapshot)) {
        edit(&mut self.lock_shared());
    }

    /// 等线程退出（至多 `limit`）；返回是否已退出
    fn reap(worker: &mut Worker, limit: Duration) -> bool {
        let Some(handle) = worker.thread.take() else {
            worker.tx = None;
            return true;
        };
        let deadline = Instant::now() + limit;
        while !handle.is_finished() {
            if Instant::now() >= deadline {
                worker.thread = Some(handle);
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = handle.join();
        worker.tx = None;
        true
    }
}

// ---------------------------------------------------------------------------
// Supervisor：监督线程本体
// ---------------------------------------------------------------------------

struct Supervisor {
    executor: Arc<dyn ExecutorControl>,
    core: Snapshot,
    shared: Arc<Mutex<Snapshot>>,
    rx: Receiver<Cmd>,
    precheck: PrecheckCache,
    timing: Timing,
    port_file: PathBuf,
    session_probe: SessionProbe,
    /// 桌宠在线的起点（算存活时长：早夭与稳定运行后丢失区别对待）
    alive_since: Option<Instant>,
    /// 刚丢失 / 刚拉起失败：下一次探测到不在场时先等后继，不急着重拉
    awaiting_successor: bool,
    /// 这一段「不在场」是从丢失算起的（重新接管时计一次 restarts）
    lost: bool,
    /// 最近一次丢失 / 拉起失败的时刻（判断等后继的窗口是否早已过去）
    lost_at: Option<Instant>,
    /// 用户关闭桌宠后的加密复查窗口的截止时刻
    reprobe_until: Option<Instant>,
    /// 用户刚关闭的那只桌宠（退出前的一小会儿里还回握手，不重新接管）
    closed_pet: Option<ClosedPet>,
    /// 进入「不可用」前的阶段（无桌面时桌宠本来的去留意图）。恢复后按它
    /// 回位——待机恢复回待机（不拉起），启动意图恢复继续拉起
    pre_unavailable: Option<Phase>,
}

impl Supervisor {
    fn run(mut self) {
        logging::info("桌宠监督线程启动");
        loop {
            if (self.session_probe)() == Some(false) {
                if self.core.phase != Phase::Unavailable {
                    // 记下进不可用前的阶段（去留意图），恢复时按它回位
                    self.pre_unavailable = Some(self.core.phase);
                    self.core.phase = Phase::Unavailable;
                    self.core.last_error = None;
                    self.push_recent("当前登录会话没有可交互桌面——桌宠不可用");
                    self.publish();
                }
                let control = self.wait_for(self.timing.slow_poll);
                if control.stop {
                    break;
                }
                // 唤出请求照常受理（面板计数得动；无桌面时下一拍回到不可用）
                if control.relaunch {
                    self.relaunch();
                }
                continue;
            }
            if self.core.phase == Phase::Unavailable {
                // 恢复回位：待机回待机（不拉起）；待拉起的意图继续拉起。
                // 记忆缺席（防御臂）按旧语义进启动中。
                self.core.phase = match self.pre_unavailable {
                    Some(pre) if !pre.auto_launches() => pre,
                    _ => Phase::Starting,
                };
                self.publish();
            }
            let conn = match self.ensure_pet() {
                Ensure::Stop => break,
                Ensure::Lost => continue,
                Ensure::Connected(conn) => conn,
            };
            if self.run_connected(conn) == End::Stop {
                break;
            }
        }
        self.core.phase = Phase::Stopped;
        self.core.clear_identity();
        self.core.last_error = None;
        self.push_recent("桌宠插件已停机（桌宠本身保持原样）");
        self.publish();
        logging::info("桌宠监督线程已停止");
    }

    // ---- 阶段 A：确保桌宠在场 -------------------------------------------

    /// 探测 → 接管；不在场时（按当前阶段）拉起。返回连接 = 已接管。
    fn ensure_pet(&mut self) -> Ensure {
        loop {
            let cmd = self.poll_cmds();
            if cmd.stop {
                return Ensure::Stop;
            }
            if cmd.relaunch {
                self.relaunch();
            }
            if self.awaiting_successor && self.core.phase.auto_launches() {
                // 刚丢失 / 刚拉起失败：先等后继（内含探测与接管），没等到
                // 再退避，然后往下走拉起
                match self.await_successor() {
                    Ensure::Stop => return Ensure::Stop,
                    Ensure::Connected(conn) => return Ensure::Connected(conn),
                    Ensure::Lost => {}
                }
            } else {
                match self.probe_presence() {
                    Probe::Alive(info) => {
                        return match self.adopt(Presence::Alive(info), false) {
                            Ensure::Connected(conn) => Ensure::Connected(conn),
                            _ => Ensure::Lost,
                        };
                    }
                    Probe::Unresponsive { port } => {
                        return match self.adopt(Presence::Suspended(port), false) {
                            Ensure::Connected(conn) => Ensure::Connected(conn),
                            _ => Ensure::Lost,
                        };
                    }
                    Probe::Gone => {}
                }
                // 只接管不拉起的阶段：等它自己回来或等人点唤出
                if !self.core.phase.auto_launches() {
                    let idle = if self.watching_user_stop() {
                        self.timing.reprobe_step
                    } else {
                        self.timing.slow_poll
                    };
                    // wait_for 会把 Cmd::Launch 从通道里取走——在这里受理，
                    // 否则唤出请求被这一拍等待吞掉，面板点了没反应
                    let control = self.wait_for(idle);
                    if control.stop {
                        return Ensure::Stop;
                    }
                    if control.relaunch {
                        self.relaunch();
                    }
                    continue;
                }
            }
            if self.poll_cmds().stop {
                return Ensure::Stop;
            }
            match self.launch_sequence() {
                Ensure::Connected(conn) => return Ensure::Connected(conn),
                Ensure::Stop => return Ensure::Stop,
                Ensure::Lost => continue,
            }
        }
    }

    /// 等执行体的后继接管（至多 `successor_wait`，期间持续探测）
    fn await_successor(&mut self) -> Ensure {
        let deadline = Instant::now() + self.timing.successor_wait;
        loop {
            let cmd = self.poll_cmds();
            if cmd.stop {
                return Ensure::Stop;
            }
            if cmd.relaunch {
                self.relaunch();
            }
            let found = match self.probe_presence() {
                Probe::Alive(info) => self.adopt(Presence::Alive(info), false),
                Probe::Unresponsive { port } => self.adopt(Presence::Suspended(port), false),
                Probe::Gone => Ensure::Lost,
            };
            if let Ensure::Connected(conn) = found {
                return Ensure::Connected(conn);
            }
            if let Ensure::Stop = found {
                return Ensure::Stop;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(self.timing.reprobe_step);
        }
        self.awaiting_successor = false;
        if !self.core.phase.auto_launches() {
            return Ensure::Lost;
        }
        let wait = self.backoff_duration();
        logging::info(&format!("没有等到后继，{wait:?} 后重拉"));
        // 这里的唤出请求同样不能被等待吞掉（wait_for 会取走命令）
        let control = self.wait_for(wait);
        if control.stop {
            Ensure::Stop
        } else {
            if control.relaunch {
                self.relaunch();
            }
            Ensure::Lost
        }
    }

    /// 定位 → 预检 → 拉起 → 等握手
    fn launch_sequence(&mut self) -> Ensure {
        let exe = match self.executor.resolve() {
            Locate::Found(exe) => exe,
            Locate::Missing(why) => {
                if self.core.phase != Phase::ExecutorMissing {
                    self.core.phase = Phase::ExecutorMissing;
                    self.push_recent(format!("找不到桌宠执行体：{why}"));
                }
                self.core.last_error = Some(why);
                self.core.failed_attempts += 1;
                self.publish();
                return self.park();
            }
        };
        match self.precheck.check(&exe, |exe| self.executor.precheck(exe)) {
            Precheck::Capable => {}
            // 明确不兼容：只接管不拉起（人放对版本后点唤出会重新预检）
            Precheck::Incompatible(why) => {
                if self.core.phase != Phase::ExecutorIncompatible {
                    self.core.phase = Phase::ExecutorIncompatible;
                    self.push_recent(format!("桌宠执行体不可用：{why}"));
                }
                self.core.last_error = Some(why);
                self.core.failed_attempts += 1;
                self.publish();
                return self.park();
            }
            // 瞬时错误（预检子进程都拉不起来）：按一次拉起失败计，退避重试
            Precheck::Unavailable(why) => {
                self.fail(why);
                return Ensure::Lost;
            }
        }
        if self.core.phase != Phase::Starting {
            self.core.phase = Phase::Starting;
            self.publish();
        }
        logging::info(&format!("拉起桌宠执行体 {}", exe.display()));
        let mut child = match self.executor.launch(&exe) {
            Ok(child) => child,
            Err(e) => {
                self.fail(format!("拉起执行体失败：{e}"));
                return Ensure::Lost;
            }
        };
        match self.wait_handshake(child.as_mut()) {
            Handshake::Stop => Ensure::Stop,
            Handshake::Up(presence) => self.adopt(presence, true),
            Handshake::Timeout => {
                self.fail(format!(
                    "拉起执行体后 {} 秒内没有等到监听端口",
                    self.timing.handshake_wait.as_secs()
                ));
                Ensure::Lost
            }
            Handshake::Exited(why) => {
                self.fail(format!("执行体启动后即退出（{why}），没有等到监听端口"));
                Ensure::Lost
            }
        }
    }

    /// 拉起后等监听端口出现（子进程退出 = 这一发失败；先于探测判定）
    fn wait_handshake(&mut self, child: &mut dyn Launched) -> Handshake {
        let deadline = Instant::now() + self.timing.handshake_wait;
        loop {
            if self.poll_cmds().stop {
                return Handshake::Stop;
            }
            if let Some(why) = child.try_exit() {
                return Handshake::Exited(why);
            }
            match self.probe_presence() {
                Probe::Alive(info) => return Handshake::Up(Presence::Alive(info)),
                Probe::Unresponsive { port } => return Handshake::Up(Presence::Suspended(port)),
                Probe::Gone => {}
            }
            if Instant::now() >= deadline {
                return Handshake::Timeout;
            }
            std::thread::sleep(self.timing.handshake_poll);
        }
    }

    /// 接管在场的桌宠：握手认领监督者身份 + 打开事件连接。
    /// `fresh` = 刚由本壳拉起（此时引擎不应答是还在初始化，不是挂起）
    fn adopt(&mut self, presence: Presence, fresh: bool) -> Ensure {
        let (port, pid, managed, version, note) = match presence {
            Presence::Alive(info) => (
                info.port,
                Some(info.pid),
                Some(info.managed),
                Some(info.version.clone()),
                format!(
                    "已接管桌宠（pid {}，版本 {}{}）",
                    info.pid,
                    info.version,
                    if info.managed { "" } else { "，独立形态" }
                ),
            ),
            Presence::Suspended(port) => (
                port,
                None,
                None,
                None,
                if fresh {
                    "已接管桌宠（引擎还在初始化，稍后自动恢复应答）".to_string()
                } else {
                    "已接管桌宠（引擎暂时不应答——可能锁屏或睡眠挂起，醒来后恢复）".to_string()
                },
            ),
        };
        let conn = match SupervisorConn::connect(port, &self.timing) {
            Ok(conn) => conn,
            Err(e) => {
                self.alive_since = None;
                self.lose(format!("接管桌宠失败：{e}"));
                return Ensure::Lost;
            }
        };
        // 接管的是另一只（用户刚关闭的那只在探测时已被滤掉）：闸撤掉
        self.closed_pet = None;
        let note = if self.lost {
            self.core.restarts += 1;
            self.lost = false;
            format!("桌宠已回来：{note}")
        } else {
            note
        };
        self.core.pid = pid;
        self.core.managed = managed;
        self.core.pet_version = version;
        self.core.port = Some(port);
        self.core.phase = Phase::Running;
        self.core.last_error = None;
        self.alive_since = Some(Instant::now());
        self.awaiting_successor = false;
        self.lost_at = None;
        self.push_recent(note.clone());
        self.publish();
        logging::info(&note);
        Ensure::Connected(conn)
    }

    // ---- 阶段 B：事件连接在位 -------------------------------------------

    fn run_connected(&mut self, mut conn: SupervisorConn) -> End {
        if let Err(e) = conn.request_state() {
            return self.on_disconnect(format!("接管后首读发送失败：{e}"));
        }
        let mut next_keepalive = Instant::now() + self.timing.keepalive_interval;
        let mut next_refresh = Instant::now() + self.timing.unresponsive_refresh;
        loop {
            let cmd = self.poll_cmds();
            if cmd.stop {
                return End::Stop;
            }
            // 已经在场：唤出请求无事可做（阶段不动）；踢一脚 = 立刻重读状态
            // （工具面连不上桌宠时用，省得等下一个保活周期）
            if cmd.kick && !conn.has_inflight() {
                let _ = conn.request_state();
            }
            match conn.poll(&self.timing) {
                Ok(protocol::Poll::Event(frame)) => {
                    if let Some(reason) = self.on_event(&frame) {
                        return self.on_quit(reason.as_deref());
                    }
                }
                Ok(protocol::Poll::Reply(reply)) => self.on_reply(reply),
                Ok(protocol::Poll::Idle) => {}
                Err(e) => return self.on_disconnect(format!("事件连接已断开：{e}")),
            }
            if conn.inflight_expired(&self.timing) {
                return self.on_disconnect("保活无应答（连接半开或桌宠服务线程停摆）".to_string());
            }
            let now = Instant::now();
            if now >= next_keepalive {
                let _ = conn.request_state();
                next_keepalive = now + self.timing.keepalive_interval;
            } else if self.core.pid.is_none()
                && now >= next_refresh
                // 上一发还没回：不再叠发（在途时刻保持是最早未应答的那一发，
                // 保活超时判定才成立）
                && !conn.has_inflight()
            {
                let _ = conn.request_state();
                next_refresh = now + self.timing.unresponsive_refresh;
            }
        }
    }

    /// 处理一帧事件；返回 Some = 桌宠退出了（值 = reason）
    fn on_event(&mut self, frame: &Value) -> Option<Option<String>> {
        let event = frame.get("event").and_then(Value::as_str)?;
        match event {
            "quit" => {
                return Some(
                    frame
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                );
            }
            "show" => self.set_last_event("桌宠呼出了控制台"),
            "action" => {
                let name = frame.get("name").and_then(Value::as_str).unwrap_or("");
                let phase = frame.get("phase").and_then(Value::as_str).unwrap_or("");
                if phase == "done" {
                    self.set_last_event(&format!("动作结束：{name}"));
                } else {
                    self.set_last_event(&format!("动作开始：{name}"));
                }
            }
            other => self.set_last_event(&format!("事件：{other}")),
        }
        None
    }

    /// 处理一帧应答：state 应答刷新身份（挂起态醒来 = pid 回来）；
    /// 桌宠侧超时帧（引擎还挂着）不算丢失
    fn on_reply(&mut self, reply: Value) {
        if !reply.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            return;
        }
        let Some(port) = self.core.port else {
            return;
        };
        if let Some(info) = protocol::parse_state(port, &reply) {
            let woke = self.core.pid.is_none();
            self.core.pid = Some(info.pid);
            self.core.managed = Some(info.managed);
            self.core.pet_version = Some(info.version);
            if woke {
                self.push_recent(format!("桌宠恢复应答（pid {}）", info.pid));
            }
            self.publish();
        }
    }

    // ---- 状态迁移 --------------------------------------------------------

    fn on_quit(&mut self, reason: Option<&str>) -> End {
        if policy::is_user_stop(reason) {
            self.user_stopped();
        } else {
            let why = match reason {
                Some(reason) => format!("桌宠退出了（{reason}）"),
                None => "桌宠退出了".to_string(),
            };
            self.lose(why);
        }
        End::Again
    }

    fn on_disconnect(&mut self, why: String) -> End {
        self.lose(why);
        End::Again
    }

    /// 丢失在场桌宠：按存活时长计失败，退避或熔断，之后先等后继
    fn lose(&mut self, why: String) {
        let alive = self
            .alive_since
            .take()
            .map(|since| since.elapsed())
            .unwrap_or_default();
        self.core.consecutive_failures =
            policy::failures_after_loss(self.core.consecutive_failures, alive);
        self.core.last_error = Some(why.clone());
        self.core.phase = self.failed_phase();
        self.core.clear_identity();
        self.awaiting_successor = true;
        self.lost = true;
        self.lost_at = Some(Instant::now());
        let text = if self.core.phase == Phase::GaveUp {
            format!(
                "连续 {} 次丢失桌宠，已停止自动重拉：{why}",
                self.core.consecutive_failures
            )
        } else {
            format!("丢失桌宠：{why}")
        };
        self.push_recent(text.clone());
        logging::warn(&text);
        self.publish();
    }

    /// 一次拉起没成（找不到监听端口 / 子进程即退 / 拉起报错）
    fn fail(&mut self, why: String) {
        self.core.consecutive_failures = self.core.consecutive_failures.saturating_add(1);
        self.core.failed_attempts += 1;
        self.core.last_error = Some(why.clone());
        self.core.phase = self.failed_phase();
        self.core.clear_identity();
        self.alive_since = None;
        self.awaiting_successor = true;
        self.lost = true;
        self.lost_at = Some(Instant::now());
        // 到熔断线：动态首行换成「已停止自动重拉」——面板上这才是当下
        // 最要紧的事实（「第 N 次拉起失败」仍在 recent 里留着）
        let text = if self.core.phase == Phase::GaveUp {
            format!(
                "连续 {} 次拉起失败，已停止自动重拉：{why}",
                self.core.consecutive_failures
            )
        } else {
            format!("第 {} 次拉起失败：{why}", self.core.consecutive_failures)
        };
        self.push_recent(text.clone());
        logging::warn(&text);
        self.publish();
    }

    fn user_stopped(&mut self) {
        // 先记下被关闭的是哪一只（下面会清掉身份）
        self.closed_pet = self.core.port.map(|port| ClosedPet {
            pid: self.core.pid,
            port,
        });
        self.core.phase = Phase::UserStopped;
        self.core.clear_identity();
        self.core.last_error = None;
        self.core.consecutive_failures = 0;
        self.alive_since = None;
        self.awaiting_successor = false;
        self.lost = false;
        self.lost_at = None;
        self.reprobe_until = Some(Instant::now() + self.timing.user_stop_watch);
        self.push_recent("用户关闭了桌宠——不自动重拉（面板「唤出」可再开）");
        self.publish();
    }

    /// 面板请求唤出：作废预检缓存、清零失败计数、进入启动中
    fn relaunch(&mut self) {
        self.precheck.invalidate();
        // 等后继的窗口早就过了（熔断 / 长时间等不到之后人点唤出）：不再空等。
        // 窗口内保留等待——执行体的后继可能马上就来，抢跑会留下双实例
        if self
            .lost_at
            .is_some_and(|at| at.elapsed() >= self.timing.successor_wait)
        {
            self.awaiting_successor = false;
        }
        self.core.relaunches += 1;
        self.core.consecutive_failures = 0;
        self.core.last_error = None;
        if self.core.phase != Phase::Starting {
            self.core.phase = Phase::Starting;
            self.push_recent("面板请求唤出桌宠");
        }
        // 已经在「启动中」也要发布一次：受理计数得让工具面看到
        self.publish();
    }

    fn failed_phase(&self) -> Phase {
        if policy::gives_up(self.core.consecutive_failures) {
            Phase::GaveUp
        } else {
            Phase::Backoff
        }
    }

    fn backoff_duration(&self) -> Duration {
        let secs =
            u32::try_from(policy::backoff_secs(self.core.consecutive_failures)).unwrap_or(u32::MAX);
        self.timing.backoff_unit.saturating_mul(secs)
    }

    /// 用户刚关闭桌宠：短窗口内加密复查（用户自己重开、或另一个桌宠实例
    /// 接管了旧实例时尽快跟上）
    fn watching_user_stop(&self) -> bool {
        self.core.phase == Phase::UserStopped
            && self
                .reprobe_until
                .is_some_and(|until| Instant::now() < until)
    }

    /// 探测在场的桌宠。命中「用户刚关闭的那只」= 不在场（见 [`ClosedPet`]）；
    /// 探测能证明它已经走了，闸就撤掉。
    fn probe_presence(&mut self) -> Probe {
        // 端口只读一次：探测用的端口和「证明它走了」比对的是同一个
        let port = protocol::read_port(&self.port_file);
        let probe = port.map_or(Probe::Gone, |port| protocol::probe_port(port, &self.timing));
        let Some(closed) = self.closed_pet else {
            return probe;
        };
        if closed.matches(&probe) {
            return Probe::Gone;
        }
        if closed.proven_gone(&probe, port) {
            self.closed_pet = None;
        }
        probe
    }

    /// 只接管不拉起的阶段里等一拍（慢轮询）。唤出请求在这里受理——
    /// 熔断 / 执行体缺席的停车阶段，面板唤出是唯一的出路，不能被等掉
    fn park(&mut self) -> Ensure {
        let control = self.wait_for(self.timing.slow_poll);
        if control.stop {
            Ensure::Stop
        } else {
            if control.relaunch {
                self.relaunch();
            }
            Ensure::Lost
        }
    }

    // ---- 小工具 ----------------------------------------------------------

    fn publish(&mut self) {
        *self.shared.lock().unwrap_or_else(|e| e.into_inner()) = self.core.clone();
    }

    fn push_recent(&mut self, text: impl Into<String>) {
        self.core.recent.insert(
            0,
            RecentEntry {
                text: text.into(),
                at: Instant::now(),
            },
        );
        self.core.recent.truncate(RECENT_CAP);
    }

    fn set_last_event(&mut self, text: &str) {
        self.core.last_event = Some(text.to_string());
        self.publish();
    }

    /// 非阻塞排空控制通道
    fn poll_cmds(&self) -> Control {
        let mut control = Control::default();
        while let Ok(cmd) = self.rx.try_recv() {
            match cmd {
                Cmd::Stop => return Control::STOP,
                Cmd::Launch => control.relaunch = true,
                Cmd::Kick => control.kick = true,
            }
        }
        control
    }

    /// 可被停机 / 唤出打断的等待（踢一脚不打断——等满后由调用方读到标记）
    fn wait_for(&self, total: Duration) -> Control {
        let deadline = Instant::now() + total;
        let mut control = Control::default();
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return control;
            }
            match self.rx.recv_timeout(remaining.min(self.timing.event_tick)) {
                Ok(Cmd::Stop) => return Control::STOP,
                Ok(Cmd::Launch) => {
                    control.relaunch = true;
                    return control;
                }
                Ok(Cmd::Kick) => control.kick = true,
                Err(RecvTimeoutError::Timeout) => return control,
                Err(RecvTimeoutError::Disconnected) => return Control::STOP,
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
