//! 监督线程：桌宠的接管 / 拉起 / 丢失重拉 / 停机。
//!
//! 纪律：
//! - **壳不主动结束任何桌宠进程**（唯一例外：用户显式 quit 超时后的兜底
//!   核验强杀 `user_quit_kill`）——用户关闭桌宠记为 `UserStopped`，不重拉；
//!   关闭之后、退出之前的那一小会儿里它还在场，也不重新接管（见
//!   `closed_pid` 闩锁与 quit 在途窗口）；
//! - 只在探测为「不在场」时才拉起；挂起态（锁屏 / 睡眠）= 接管后等它醒；
//! - 丢失 / 拉起失败后先「等后继」：执行体的 panic 兜底会 spawn 后继再
//!   自退，壳手里的子进程退出 ≠ 桌宠死亡，直接重拉会留下双实例；
//! - 停机不发 quit——托管桌宠的寿命由 pet 侧监督者租约裁决，租约挂统一
//!   通道反连：gateway 停机时 WS 面关闭 → 租约归零自退；独立形态的桌宠
//!   原样留着。
//!
//! B3 起「在场」的判定与观察全部走宿主桥（host_bridge）→ 统一通道反连：
//! 探测/轮询 = 发 state 查询，丢失 = 查询不可达（hub 链路断）或本壳拉起的
//! 子进程退出（退出码分类）。链路断而子进程还活 = 链路观察模式（不重拉，
//! 看退出或恢复——防双实例）；接管形态（无句柄）链路断 = 按用户关闭保守
//! 记账。旧形态（本机 TCP 端口文件握手、SupervisorConn 状态/事件连接、
//! quit 事件监听）已退役。
//!
//! 状态在监督线程里单写（`Supervisor.core`），经 `Arc<Mutex<Snapshot>>`
//! 发布给工具面 / 状态查询；控制命令经 mpsc 通道进入线程。

use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::executor::{ExecutorControl, Launched, Locate, Precheck, PrecheckCache};
use crate::host_bridge;
use crate::logging;
use crate::platform::{self, interactive_session};
use crate::policy::{self, Phase, Timing};
use crate::protocol::{self, PetInfo};

/// 面板「最近动态」保留条数
pub const RECENT_CAP: usize = 12;

/// 强杀实现的注入缝：生产 = 平台的「核验映像名后强杀」（[`platform::terminate_pid_verified`]）；
/// 测试注入替身——假桌宠的 pid 是编造的（5000+n），绝不允许测试路径碰到
/// 本机真实进程。包一层共享 `RwLock`：监督线程拿到的不是启动时的克隆，
/// 注入在台子跑起来之后也热生效。
pub type KillFn = Arc<dyn Fn(u32, &str) -> Result<(), String> + Send + Sync>;

fn default_kill() -> Arc<RwLock<KillFn>> {
    Arc::new(RwLock::new(Arc::new(|pid: u32, image: &str| {
        platform::terminate_pid_verified(pid, image)
    })))
}

/// 状态查询的唯一实现：宿主桥 → 统一通道反连发 state 查询（桥缺席 =
/// 不可达）。测试在宿主桥 FFI 层注入替身（见 testutil 的 `FakePet`）——
/// 不设查询级注入缝，查询面只有一条真相链路，测试与生产同路。
fn state_query(timeout: Duration) -> protocol::Reply {
    match host_bridge::request_pet(protocol::STATE_LINE, timeout) {
        Ok(reply) => reply,
        Err(why) => protocol::Reply::Unreachable(why),
    }
}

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
    /// 丢失后重新接管的次数
    pub restarts: u32,
    pub consecutive_failures: u32,
    pub last_error: Option<String>,
    /// 最近动态（最新在前，至多 [`RECENT_CAP`] 条）
    pub recent: Vec<RecentEntry>,
    /// 受理过的面板唤出请求累计数（工具面据此判断「这次唤出已被处理」）
    pub relaunches: u64,
    /// 以失败收场的拉起尝试累计数（找不到执行体 / 不兼容 / 没等到上线 /
    /// 启动即退——工具面据此判断「这次唤出又失败了」）
    pub failed_attempts: u64,
    /// quit 超时兜底的强杀尝试累计数（工具面据此判断「这次强杀已落地」；
    /// 结果成败看 recent 首条）
    pub forced_kills: u32,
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
        restarts: 0,
        consecutive_failures: 0,
        last_error: None,
        recent: Vec::new(),
        relaunches: 0,
        failed_attempts: 0,
        forced_kills: 0,
    };

    fn clear_identity(&mut self) {
        self.pid = None;
        self.managed = None;
        self.pet_version = None;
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
            "restarts": self.restarts,
            "consecutive_failures": self.consecutive_failures,
            "last_error": self.last_error,
            "recent": recent,
            "frozen": frozen,
        })
    }
}

/// 发给监督线程的控制命令
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmd {
    /// 停机：监督线程退出（不发 quit；托管桌宠寿命由反连租约裁决，见模块
    /// 头纪律）
    Stop,
    /// 面板请求唤出（重新定位 + 重新预检 + 拉起）
    Launch,
    /// 重读一次状态（立刻把下一次状态轮询提前到现在）
    Kick,
    /// quit 工具兜底：桌宠没在时限内自行退出，按「用户关闭」记账后核验杀
    /// 进程（必须由监督线程执行——壳旁路直杀会让反连链路断开走
    /// lose → 自动重拉，违背「用户关闭不重拉」）
    UserQuit,
    /// quit 指令已送达桌宠（工具面在 send 成功后通知）：监督线程开一个
    /// 观察窗口——期间桌宠退出（子进程退出 / 反连链路断开）按「用户关闭」
    /// 记账，不走崩溃重拉。窗口 = quit_kill_wait + user_stop_watch
    /// （覆盖工具的等待与紧随其后的强制结束兜底）。
    QuitInflight,
}

/// 控制通道一轮读取的结论（多个标记可以同时成立）
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Control {
    stop: bool,
    relaunch: bool,
    kick: bool,
    user_quit: bool,
    quit_inflight: bool,
}

impl Control {
    const STOP: Control = Control {
        stop: true,
        relaunch: false,
        kick: false,
        user_quit: false,
        quit_inflight: false,
    };
}

/// 「确保桌宠在场」一步的结果
enum Ensure {
    Stop,
    /// 这一拍没成（已退避 / 已慢轮询），下一拍重来
    Lost,
    /// 桌宠已在场（身份或挂起形态已记账）
    Connected,
}

/// 在场观察一个回合的结局
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Stop,
    Again,
}

/// 探测 / 握手看到的桌宠在场形态
enum Probe {
    /// 桌宠在线且应答
    Alive(PetInfo),
    /// 链路在、引擎不应答（锁屏 / 睡眠挂起）——照样接管，等它醒
    Suspended,
    /// 没有桌宠：hub 无连接 / 应答形态对不上 / 拒绝
    Gone,
}

/// 拉起后等桌宠上线的结局
enum Handshake {
    Stop,
    Up(Probe),
    Exited(String),
    Timeout,
}

type SessionProbe = Arc<dyn Fn() -> Option<bool> + Send + Sync>;

// ---------------------------------------------------------------------------
// Runtime：工具面 / 导出面手里的句柄
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Worker {
    tx: Option<std::sync::mpsc::Sender<Cmd>>,
    thread: Option<JoinHandle<()>>,
    /// stop 的有界收尾超时了：Stop 已入队但线程还没退（多半卡在一个慢宿主
    /// 回调里）。带未消费 Stop 的线程必然在回调返回后的第一个命令检查点
    /// 退出——这期间 tx 还活着但不可信（BUG-20261230-005：此时 start 发
    /// Kick 会把「线程已在跑」答成假话）
    stop_pending: bool,
}

/// 桌宠监督器句柄（可克隆；线程在首次 [`Runtime::start`] 时拉起）
pub struct Runtime {
    shared: Arc<Mutex<Snapshot>>,
    worker: Mutex<Worker>,
    timing: Timing,
    session_probe: SessionProbe,
    kill: Arc<RwLock<KillFn>>,
}

impl Runtime {
    pub fn new(timing: Timing) -> Self {
        Self::with_session_probe(timing, interactive_session)
    }

    /// 带会话探针注入的构造器（测试用：不经真实登录会话判定）
    pub fn with_session_probe(
        timing: Timing,
        probe: impl Fn() -> Option<bool> + Send + Sync + 'static,
    ) -> Self {
        Self {
            shared: Arc::new(Mutex::new(Snapshot::stopped())),
            worker: Mutex::new(Worker::default()),
            timing,
            session_probe: Arc::new(probe),
            kill: default_kill(),
        }
    }

    /// 测试注入：换掉强杀实现（默认 = 平台核验强杀；测试台在构造时就换成
    /// 替身，任何测试路径都碰不到真进程）。监督线程与这里共享同一槽位，
    /// 台子跑起来之后注入照样生效。
    #[cfg(test)]
    pub fn set_kill_for_tests(&mut self, kill: KillFn) {
        *self.kill.write().unwrap_or_else(|p| p.into_inner()) = kill;
    }

    /// 起监督线程（幂等：已在跑就只踢一脚）。`auto_start` = 是否随网关
    /// 启动自动拉起（壳配置 `auto_start`，缺省关）：开 = 直接进入启动中；
    /// 关 = 待机（等人唤出，或接管独立形态的桌宠）。
    pub fn start(&self, executor: Arc<dyn ExecutorControl>, auto_start: bool) -> bool {
        let mut worker = self.lock_worker();
        if worker.tx.is_some() {
            if worker.stop_pending {
                return self.restart_after_zombie(&mut worker, executor, auto_start);
            }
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
        self.spawn_supervisor(&mut worker, executor, auto_start, None)
    }

    /// 停机收尾超时后的重启（BUG-20261230-005）。旧线程带着未消费的 Stop
    /// 必然自行退出，此刻多半还卡在一个慢宿主回调里。此前这里发 Kick 就把
    /// 「线程已在跑」答成 true——Kick 排在 Stop 之后会被吞，旧线程退场时
    /// 把 stopped 发布出来，np_start 的「成功」成了假话，工具面全部拒答，
    /// 插件无声死亡。现在补一个接续线程：先 join 旧线程（串行化两代的
    /// 发布——旧代的 stopped 落定后新一代才起步，快照不会先 running 又被
    /// 翻面），再跑新的监督循环。接续窗口内快照如实停在旧代留下的状态。
    fn restart_after_zombie(
        &self,
        worker: &mut Worker,
        executor: Arc<dyn ExecutorControl>,
        auto_start: bool,
    ) -> bool {
        worker.stop_pending = false;
        let prev = worker.thread.take();
        worker.tx = None;
        self.spawn_supervisor(worker, executor, auto_start, prev)
    }

    /// 起监督线程（`prev` = 需要先 join 的上一代线程，见
    /// [`Runtime::restart_after_zombie`]；None = 常规路径）。
    fn spawn_supervisor(
        &self,
        worker: &mut Worker,
        executor: Arc<dyn ExecutorControl>,
        auto_start: bool,
        prev: Option<JoinHandle<()>>,
    ) -> bool {
        // 先定初相再起线程：线程的第一次发布会覆盖它，不会反过来。线程
        // 私有 core 与共享快照同相——若从 stopped 起步，`auto_launches` 闸
        // 在第一次发布前是关的，线程会永远 park 不拉起（待机同相语义见
        // [`Snapshot::standby`]）。接续路径不预发布：初相由接续线程在
        // join 完旧线程后随第一次发布落定（保持发布顺序串行化）。
        let initial = if auto_start {
            Snapshot::starting()
        } else {
            Snapshot::standby()
        };
        if prev.is_none() {
            self.publish(|snapshot| *snapshot = initial.clone());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let supervisor = Supervisor {
            executor,
            core: initial,
            shared: Arc::clone(&self.shared),
            rx,
            precheck: PrecheckCache::default(),
            timing: self.timing,
            session_probe: Arc::clone(&self.session_probe),
            alive_since: None,
            awaiting_successor: false,
            lost: false,
            lost_at: None,
            reprobe_until: None,
            closed_pid: None,
            quit_in_flight: None,
            child: None,
            pre_unavailable: None,
            pet_image: None,
            kill: Arc::clone(&self.kill),
        };
        match std::thread::Builder::new()
            .name("desktoppet-supervisor".into())
            .spawn(move || {
                if let Some(prev) = prev {
                    let _ = prev.join();
                }
                supervisor.run()
            }) {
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
    /// 不发 quit（托管桌宠寿命由反连租约裁决）。
    pub fn stop(&self) -> bool {
        let mut worker = self.lock_worker();
        if let Some(tx) = worker.tx.as_ref() {
            let _ = tx.send(Cmd::Stop);
        }
        let finished = Self::reap(&mut worker, self.timing.stop_wait);
        if finished {
            worker.tx = None;
        } else {
            // 有界收尾超时：线程还在退（慢回调里），Stop 已在队列里——
            // 记「停机在途」，之后的 start 走接续重启而不是 Kick 假成功
            //（BUG-20261230-005）
            worker.stop_pending = true;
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

    /// quit 兜底：请求监督线程按「用户关闭」记账并核验强杀挂起的桌宠
    /// （true = 已受理；false = 监督线程已停，兜底不可用）
    pub fn request_user_quit(&self) -> bool {
        self.send(Cmd::UserQuit)
    }

    /// quit 指令已送达桌宠：让监督线程开「在途观察窗口」（见
    /// [`Cmd::QuitInflight`]）。false = 监督线程已停（quit 链路本就断了，
    /// 无所谓）
    pub fn notify_quit_inflight(&self) -> bool {
        self.send(Cmd::QuitInflight)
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
            worker.stop_pending = false;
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
        worker.stop_pending = false;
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
    /// 用户刚关闭的那只桌宠的进程号（闩锁）：它退出前还连着反连链路、还回
    /// state，探测命中同 pid 就按不在场处理，不重新接管。挂起态 quit-kill
    /// 路径 pid 读不到 = None——闩锁不匹配任何 Alive，靠 quit 在途窗口兜底。
    /// pid 键下新桌宠 pid 必不同（复用概率极小，时间窗自愈），无需证明
    /// 「它走了」的撤闸机制。接管任意桌宠 / 唤出重拉都会清掉它。
    closed_pid: Option<u32>,
    /// quit 指令在途（工具面送达后通知）：观察窗口的起点。窗口内桌宠退出
    /// （子进程退出 / 链路断开）按「用户关闭」记账不走崩溃重拉；窗口内
    /// 挂起残影按不在场处理；窗口过后恢复常理
    quit_in_flight: Option<Instant>,
    /// 本壳拉起的桌宠子进程（fresh launch 装入；接管来路不明 = None）。
    /// 在场期间按拍轮询退出状态——退出码是「用户关闭 vs 崩溃」分类的
    /// 最直接证据
    child: Option<Box<dyn Launched>>,
    /// 进入「不可用」前的阶段（无桌面时桌宠本来的去留意图）。恢复后按它
    /// 回位——待机恢复回待机（不拉起），启动意图恢复继续拉起
    pre_unavailable: Option<Phase>,
    /// 本壳拉起的执行体映像名（quit 强杀核验用；接管来路不明的桌宠 = None，
    /// 回落融合形态的宿主映像名）
    pet_image: Option<String>,
    /// 强杀实现（测试注入缝；见 [`KillFn`]）
    kill: Arc<RwLock<KillFn>>,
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
                self.handle_control(control);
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
            if matches!(self.ensure_pet(), Ensure::Stop) {
                break;
            }
            if self.run_connected() == End::Stop {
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

    /// 探测 → 接管；不在场时（按当前阶段）拉起。返回 Connected = 已接管。
    fn ensure_pet(&mut self) -> Ensure {
        loop {
            let cmd = self.poll_cmds();
            if cmd.stop {
                return Ensure::Stop;
            }
            self.handle_control(cmd);
            if self.awaiting_successor && self.core.phase.auto_launches() {
                // 刚丢失 / 刚拉起失败：先等后继（内含探测与接管），没等到
                // 再退避，然后往下走拉起
                match self.await_successor() {
                    Ensure::Stop => return Ensure::Stop,
                    Ensure::Connected => return Ensure::Connected,
                    Ensure::Lost => {}
                }
            } else {
                match self.probe_presence() {
                    Probe::Alive(info) => {
                        return match self.adopt(Probe::Alive(info), false) {
                            Ensure::Connected => Ensure::Connected,
                            _ => Ensure::Lost,
                        };
                    }
                    Probe::Suspended => {
                        return match self.adopt(Probe::Suspended, false) {
                            Ensure::Connected => Ensure::Connected,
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
                    self.handle_control(control);
                    continue;
                }
            }
            if self.poll_cmds().stop {
                return Ensure::Stop;
            }
            // quit 在途：用户刚要求关闭——不拉起（窗口过后恢复常理）
            if self.quit_in_flight.is_some() {
                let control = self.wait_for(self.timing.slow_poll);
                if control.stop {
                    return Ensure::Stop;
                }
                self.handle_control(control);
                continue;
            }
            match self.launch_sequence() {
                Ensure::Connected => return Ensure::Connected,
                Ensure::Stop => return Ensure::Stop,
                Ensure::Lost => continue,
            }
        }
    }

    /// 等执行体的后继接管（至多 `successor_wait`，期间持续探测；窗口同时
    /// 保护 ws_link 瞬时断连的 blip——窗口内重连上来的桌宠直接接管）
    fn await_successor(&mut self) -> Ensure {
        let deadline = Instant::now() + self.timing.successor_wait;
        loop {
            let cmd = self.poll_cmds();
            if cmd.stop {
                return Ensure::Stop;
            }
            self.handle_control(cmd);
            let found = match self.probe_presence() {
                Probe::Alive(info) => self.adopt(Probe::Alive(info), false),
                Probe::Suspended => self.adopt(Probe::Suspended, false),
                Probe::Gone => Ensure::Lost,
            };
            match found {
                Ensure::Connected => return Ensure::Connected,
                Ensure::Stop => return Ensure::Stop,
                Ensure::Lost => {}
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
            self.handle_control(control);
            Ensure::Lost
        }
    }

    /// 定位 → 预检 → 拉起 → 等上线
    fn launch_sequence(&mut self) -> Ensure {
        let exe = match self.executor.resolve() {
            Locate::Found(exe) => {
                self.pet_image = exe.file_name().and_then(|n| n.to_str()).map(str::to_string);
                exe
            }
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
        match self.executor.launch(&exe) {
            Ok(child) => self.child = Some(child),
            Err(e) => {
                self.fail(format!("拉起执行体失败：{e}"));
                return Ensure::Lost;
            }
        }
        match self.wait_handshake() {
            Handshake::Stop => Ensure::Stop,
            Handshake::Up(probe) => self.adopt(probe, true),
            Handshake::Timeout => {
                self.fail(format!(
                    "拉起执行体后 {} 秒内桌宠没有上线",
                    self.timing.handshake_wait.as_secs()
                ));
                Ensure::Lost
            }
            Handshake::Exited(why) => {
                self.fail(format!("执行体启动后即退出（{why}），桌宠没有上线"));
                Ensure::Lost
            }
        }
    }

    /// 拉起后等桌宠上线（子进程退出 = 这一发失败；先于探测判定）
    fn wait_handshake(&mut self) -> Handshake {
        let deadline = Instant::now() + self.timing.handshake_wait;
        loop {
            if self.poll_cmds().stop {
                return Handshake::Stop;
            }
            if let Some(why) = self.child.as_mut().and_then(|c| c.try_exit()) {
                self.child = None;
                return Handshake::Exited(why);
            }
            let probe = self.probe_presence();
            if !matches!(probe, Probe::Gone) {
                return Handshake::Up(probe);
            }
            if Instant::now() >= deadline {
                return Handshake::Timeout;
            }
            std::thread::sleep(self.timing.handshake_poll);
        }
    }

    /// 接管在场的桌宠（记账 + 等它醒）。`fresh` = 刚由本壳拉起（此时引擎
    /// 不应答是还在初始化，不是挂起）。
    fn adopt(&mut self, presence: Probe, fresh: bool) -> Ensure {
        let (pid, managed, version, note) = match presence {
            Probe::Alive(info) => (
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
            Probe::Suspended => (
                None,
                None,
                None,
                if fresh {
                    "已接管桌宠（引擎还在初始化，稍后自动恢复应答）".to_string()
                } else {
                    "已接管桌宠（引擎暂时不应答——可能锁屏或睡眠挂起，醒来后恢复）".to_string()
                },
            ),
            // 调用方（握手 / ensure_pet）都先滤掉不在场的探测结果才来接管；
            // 真到了这里按「这一拍没接管成」处理——不记账，下一拍重来
            Probe::Gone => return Ensure::Lost,
        };
        if !fresh {
            // 接管来路不明的桌宠：壳手里若有旧拉起句柄，作废（不是它的）
            self.child = None;
        }
        // 接管的是另一只（用户刚关闭的那只在探测时已被滤掉）：闸撤掉
        self.closed_pid = None;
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
        self.core.phase = Phase::Running;
        self.core.last_error = None;
        self.alive_since = Some(Instant::now());
        self.awaiting_successor = false;
        self.lost_at = None;
        self.push_recent(note.clone());
        self.publish();
        logging::info(&note);
        Ensure::Connected
    }

    // ---- 阶段 B：在场观察 ------------------------------------------------

    /// 在场观察回合：子进程退出观察按拍轮询 + 状态轮询（身份刷新 / 无句柄
    /// 桌宠的死亡探针 / quit 窗口的退出信号）。链路不可达 = 桌宠退出或反连
    /// 断开，按退出分类收场。
    fn run_connected(&mut self) -> End {
        // 接管后立刻查一次身份（fresh 拉起后引擎可能还在初始化，答不上来
        // 不算丢失）
        let mut next_poll = Instant::now();
        // 链路观察模式：反连链路断了但本壳拉起的子进程还活着——此刻按丢失
        // 重拉会在旧进程还活着时再拉一只（双实例）。转入观察：进程退出 =
        // 真结局；链路恢复 = 虚惊一场（桌宠侧租约到期自退兜底，观察不会
        // 无限期悬着）
        let mut link_watch = false;
        loop {
            let control = self.poll_cmds();
            if control.stop {
                return End::Stop;
            }
            if let Some(end) = self.apply_control(&control) {
                return end;
            }
            if control.kick {
                next_poll = Instant::now();
            }
            // 退出观察（本壳拉起的桌宠：退出码是结局分类的最直接证据，
            // 优先于一切推断）
            if let Some(why) = self.child.as_mut().and_then(|c| c.try_exit()) {
                if link_watch {
                    // 链路已断、进程刚退出：退出码仍是分类证据，注记带上
                    // 链路背景。干净退出分不清是用户点了关闭还是租约到期
                    // 自退——按用户关闭记账不重拉（此时重拉多半撞上还没
                    // 恢复的链路，徒增拉起失败与窗口闪现）
                    self.child = None;
                    if self.quit_in_flight.is_some() || policy::is_user_stop(Some(&why)) {
                        self.user_stopped();
                    } else {
                        self.lose(format!("桌宠进程已退出（{why}）——反连链路此前已断开"));
                    }
                    return End::Again;
                }
                return self.on_exit(why);
            }
            let now = Instant::now();
            if now >= next_poll {
                next_poll = now + self.timing.state_poll_interval;
                match self.query(self.timing.probe_state_timeout) {
                    protocol::Reply::Ok(reply) => {
                        if link_watch {
                            link_watch = false;
                            self.push_recent("桌宠反连链路已恢复");
                            self.publish();
                        }
                        self.on_state(reply);
                    }
                    // 引擎挂起（timeout 帧）/ 拒绝：链接还在，不判丢失
                    protocol::Reply::Timeout | protocol::Reply::Err(_) => {}
                    protocol::Reply::Unreachable(why) => {
                        if self.child.is_some() {
                            // 子进程还活着 = 桌宠没死，只是反连链路断了：
                            // 不判丢失，转入链路观察
                            if !link_watch {
                                link_watch = true;
                                let text = format!(
                                    "桌宠反连链路已断开（{why}）：进程还在，观察退出或链路恢复"
                                );
                                self.push_recent(text.clone());
                                logging::warn(&text);
                                self.publish();
                            }
                        } else {
                            // 无句柄（接管形态）：消失无法按退出码分类
                            return self.on_link_lost(why);
                        }
                    }
                }
            }
            // quit 在途窗口过期：恢复常理（桌宠没退出也没断链 = 继续看管）
            if self.quit_in_expired() {
                self.quit_in_flight = None;
            }
            // 等到下一次轮询（可被停机 / 唤出 / quit 在途打断），单段至多
            // event_tick——退出观察与命令响应都保持这个粒度
            let idle = next_poll
                .saturating_duration_since(Instant::now())
                .min(self.timing.event_tick)
                .max(Duration::from_millis(1));
            let control = self.wait_for(idle);
            if control.stop {
                return End::Stop;
            }
            if let Some(end) = self.apply_control(&control) {
                return end;
            }
            if control.kick {
                next_poll = Instant::now();
            }
        }
    }

    /// 状态轮询应答：刷新身份（挂起态醒来 = pid 回来）
    fn on_state(&mut self, reply: Value) {
        let Some(info) = protocol::parse_state(&reply) else {
            return;
        };
        let woke = self.core.pid.is_none();
        self.core.pid = Some(info.pid);
        self.core.managed = Some(info.managed);
        self.core.pet_version = Some(info.version);
        if woke {
            self.push_recent(format!("桌宠恢复应答（pid {}）", info.pid));
        }
        self.publish();
    }

    // ---- 状态迁移 --------------------------------------------------------

    /// 本壳拉起的桌宠进程退出。退出码 0 = 用户关闭；非 0 = 崩溃类。
    /// quit 在途窗口内的退出一律按用户关闭记账（指令是我们发的，结局归我们）。
    fn on_exit(&mut self, why: String) -> End {
        self.child = None;
        if self.quit_in_flight.is_some() || policy::is_user_stop(Some(&why)) {
            self.user_stopped();
        } else {
            self.lose(format!("桌宠进程退出（{why}）"));
        }
        End::Again
    }

    /// 反连链路断开且无句柄可观察（接管形态，[`run_connected`] 链路观察
    /// 模式之外唯一入口）：quit 在途 = 用户关闭；否则消失无法按退出码分类
    /// ——保守按用户关闭记账（不重拉、不强杀），链路恢复后探测照常重新
    /// 接管。
    fn on_link_lost(&mut self, why: String) -> End {
        if self.quit_in_flight.is_some() {
            self.user_stopped();
        } else {
            self.user_stopped_with(format!(
                "桌宠反连链路已断开（{why}）：无法确认桌宠退出，按用户关闭记账——不自动重拉"
            ));
            // 不是「用户刚关闭的那只」——不设闩锁，链路恢复后探测照常接管
            self.closed_pid = None;
        }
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
        self.child = None;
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

    /// 一次拉起没成（找不到执行体 / 不兼容 / 子进程即退 / 没等到上线）
    fn fail(&mut self, why: String) {
        self.core.consecutive_failures = self.core.consecutive_failures.saturating_add(1);
        self.core.failed_attempts += 1;
        self.core.last_error = Some(why.clone());
        self.core.phase = self.failed_phase();
        self.core.clear_identity();
        self.child = None;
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
        self.user_stopped_with("用户关闭了桌宠——不自动重拉（面板「唤出」可再开）");
    }

    /// 按「用户关闭」记账（不自动重拉；面板唤出可再开）。`note` 是落面板
    /// 最近动态的原文——正常用户关闭与链路断开的保守记账措辞不同。
    fn user_stopped_with(&mut self, note: impl Into<String>) {
        // 先记下被关闭的是哪一只（下面会清掉身份）
        self.closed_pid = self.core.pid;
        self.quit_in_flight = None;
        self.child = None;
        self.core.phase = Phase::UserStopped;
        self.core.clear_identity();
        self.core.last_error = None;
        self.core.consecutive_failures = 0;
        self.alive_since = None;
        self.awaiting_successor = false;
        self.lost = false;
        self.lost_at = None;
        self.reprobe_until = Some(Instant::now() + self.timing.user_stop_watch);
        self.push_recent(note);
        self.publish();
    }

    /// 面板请求唤出：作废预检缓存、清零失败计数、进入启动中
    fn relaunch(&mut self) {
        self.precheck.invalidate();
        // quit 在途窗口作废：人点了唤出，就是要它回来
        self.quit_in_flight = None;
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

    /// 探测在场的桌宠（一次 state 查询的三态分类）。命中「用户刚关闭的那只」
    /// 同 pid = 不在场（见 `closed_pid`）；quit 在途窗口内的挂起残影认不出
    /// 身份，也按不在场处理（用户刚要求关闭：不重新接管）。
    fn probe_presence(&mut self) -> Probe {
        match self.query(self.timing.probe_state_timeout) {
            protocol::Reply::Ok(reply) => match protocol::parse_state(&reply) {
                // state 形态对不上（没有 pid）= 对面不是桌宠
                None => Probe::Gone,
                Some(info) if self.closed_pid == Some(info.pid) => Probe::Gone,
                Some(info) => Probe::Alive(info),
            },
            // 引擎不应答（挂起）：桌宠进程多半在场，但挂起残影认不出身份
            protocol::Reply::Timeout => {
                if self.quit_in_flight.is_some() {
                    Probe::Gone
                } else {
                    Probe::Suspended
                }
            }
            // 拒绝（ok:false）/ 不可达（hub 无连接或链路丢失）= 不在场
            protocol::Reply::Err(_) | protocol::Reply::Unreachable(_) => Probe::Gone,
        }
    }

    /// quit 在途窗口是否已过期（窗口 = quit_kill_wait + user_stop_watch，
    /// 覆盖工具的等待与紧随其后的强制结束兜底）
    fn quit_in_expired(&self) -> bool {
        self.quit_in_flight.is_some_and(|at| {
            at.elapsed() >= self.timing.quit_kill_wait + self.timing.user_stop_watch
        })
    }

    /// 只接管不拉起的阶段里等一拍（慢轮询）。唤出请求在这里受理——
    /// 熔断 / 执行体缺席的停车阶段，面板唤出是唯一的出路，不能被等掉
    fn park(&mut self) -> Ensure {
        let control = self.wait_for(self.timing.slow_poll);
        if control.stop {
            Ensure::Stop
        } else {
            self.handle_control(control);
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

    /// 一次状态查询（宿主桥 → 统一通道反连；测试在桥 FFI 层注入替身）
    fn query(&self, timeout: Duration) -> protocol::Reply {
        state_query(timeout)
    }

    /// 控制标记统一受理点。user_quit 先于 relaunch——强杀会改阶段并立
    /// closed_pid 闩锁，反过来先唤出会在用户刚要求关闭时把桌宠拉回来。
    fn handle_control(&mut self, control: Control) {
        if control.user_quit {
            self.user_quit_kill();
        }
        if control.relaunch {
            self.relaunch();
        }
    }

    /// 在场观察回合里的控制受理。返回 Some = 结束本回合（Again 回主循环）。
    fn apply_control(&mut self, control: &Control) -> Option<End> {
        if control.user_quit {
            self.user_quit_kill();
            return Some(End::Again);
        }
        if control.quit_inflight && self.quit_in_flight.is_none() {
            self.quit_in_flight = Some(Instant::now());
        }
        None
    }

    /// quit 工具兜底：桌宠没有在时限内自行退出。先按「用户关闭」记账
    /// （closed_pid 闩锁在位——探测命中它按不在场处理），再核验映像名后
    /// 强杀进程。挂起态下 pid 读不到（引擎不应答连 state 都答不上来）=
    /// 诚实记「进程号未知」，不猜不误杀。
    fn user_quit_kill(&mut self) {
        if self.core.phase == Phase::UserStopped {
            return; // 已按用户关闭记账（闩锁在位）——幂等闸
        }
        let pid = self.core.pid;
        self.user_stopped();
        let Some(pid) = pid else {
            self.push_recent("桌宠进程号未知，无法强制结束——等引擎恢复后按用户关闭处理");
            self.publish();
            return;
        };
        let image = self
            .pet_image
            .as_deref()
            .unwrap_or(crate::executor::PET_IMAGE_FALLBACK);
        self.core.forced_kills = self.core.forced_kills.saturating_add(1);
        let kill = self.kill.read().unwrap_or_else(|p| p.into_inner()).clone();
        match kill(pid, image) {
            Ok(()) => self.push_recent(format!("桌宠未在时限内退出，已强制结束进程（pid {pid}）")),
            Err(e) => {
                // 强杀失败：进程多半还活着——撤掉闩锁让探测能重新接管，
                // 否则「若它自行恢复会照常接管」被闩锁挡死（探测命中同 pid
                // 恒按不在场处理）
                self.closed_pid = None;
                self.push_recent(format!(
                    "强制结束桌宠失败（pid {pid}）：{e}——若它自行恢复会照常接管"
                ));
            }
        }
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
                Cmd::UserQuit => control.user_quit = true,
                Cmd::QuitInflight => control.quit_inflight = true,
            }
        }
        control
    }

    /// 可被停机 / 唤出打断的等待（踢一脚与 quit 在途不打断——等满后由
    /// 调用方读到标记）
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
                Ok(Cmd::UserQuit) => {
                    control.user_quit = true;
                    return control;
                }
                Ok(Cmd::QuitInflight) => control.quit_inflight = true,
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
