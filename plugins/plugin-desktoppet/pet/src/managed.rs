//! 托管形态：桌宠由 nemesisbot pet 进程承载（2026-12-21 进程形态重构——
//! 壳拉起的是 pet 形态 nemesisbot：纯桌宠宿主、零 gateway 装配，进程内
//! LoadLibrary 直载本 crate 的 cdylib；旧的 desktop-pet.exe `--managed`
//! 启动参数已退役删除），生死绑定「监督者链路是否在线」。独立 exe 形态
//! 不走本模块的任何逻辑（`Lease::standalone()` 全部 no-op，
//! `is_managed()` 恒 false）。
//!
//! 监督者 = 统一通道反连链路（`ws_link.rs`，2026-12-25 批 B2 起）：反连
//! auth 成功 = 监督者连上（`supervisor_connected`），serve 终态（链路断开）
//! = 监督者断开（`supervisor_disconnected`）。旧行协议首行握手
//! `{"hello":"supervisor"}` 的监督者连接已退役——壳监督线程的行协议连接
//! 现在只做状态轮询（握手 `{"hello":"monitor"}`），不占租约。规则：
//! - 计数曾 >0 后降到 0，且持续 `zero_after`（默认 3 秒）内没有重连 →
//!   触发自退；窗口内又连上则取消。
//! - 托管启动后 `first_after`（默认 15 秒）内从未连上 → 同样自退。
//! - 自退动作只触发一次（幂等）；网关崩溃/被强杀时 WS 连接随进程消失，
//!   同样落进归零窗口——所以壳的生死监督不需要「结束桌宠进程」的代码
//!   （壳侧唯一强杀路径 = 用户显式 quit 超时兜底，壳 runtime 的
//!   `user_quit_kill`，与租约无关）。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// 归零窗口缺省值
pub const DEFAULT_ZERO_AFTER: Duration = Duration::from_secs(3);
/// 首连看门狗缺省值
pub const DEFAULT_FIRST_AFTER: Duration = Duration::from_secs(15);
/// 归零监视线程的复查步长
const POLL: Duration = Duration::from_millis(50);

/// 失去监督者自退已触发（进程内诊断标记；B3 起 quit 事件帧随行协议退役，
/// 不再外广播）。只由生产退出动作置位——租约本身是纯逻辑，测试触发租约不碰本标记。
static LOST: AtomicBool = AtomicBool::new(false);
/// 本进程是否为托管形态（ffi `pet_start` 的 `managed:true` 键置位，进程生命周期内不变）
static MANAGED: AtomicBool = AtomicBool::new(false);

/// 本进程是否为托管形态
pub fn is_managed() -> bool {
    MANAGED.load(Ordering::SeqCst)
}

/// 置托管形态标记（ffi `pet_start` 的 `managed:true` 键——2026-12-21 形态
/// 重构后唯一入口；旧 `--managed` 启动参数已随 desktop-pet.exe 退役删除）
pub(crate) fn mark_managed() {
    MANAGED.store(true, Ordering::SeqCst);
}

/// 失去监督者自退是否已触发
pub fn lost() -> bool {
    LOST.load(Ordering::SeqCst)
}

/// 标记自退已触发（仅 `server` 侧生产退出动作调用）
pub(crate) fn mark_lost() {
    LOST.store(true, Ordering::SeqCst);
}

/// 自退动作（置 quit 位、广播 quit 事件、兜底退出——由 server 侧生产入口注入；
/// 测试注入观察器）
pub type ExitAction = Box<dyn FnOnce() + Send>;

struct Inner {
    supervisors: usize,
    ever_had: bool,
    /// 归零起点：Some = 此刻起计数为 0，窗口计时中；None = 有监督者在线
    zero_since: Option<Instant>,
    exit: Option<ExitAction>,
    fired: bool,
}

/// 监督者租约：在线监督者连接数 → 是否该自退。
pub struct Lease {
    managed: bool,
    zero_after: Duration,
    first_after: Duration,
    inner: Mutex<Inner>,
}

impl Lease {
    fn new(
        managed: bool,
        zero_after: Duration,
        first_after: Duration,
        exit: Option<ExitAction>,
    ) -> Self {
        Self {
            managed,
            zero_after,
            first_after,
            inner: Mutex::new(Inner {
                supervisors: 0,
                ever_had: false,
                zero_since: None,
                exit,
                fired: false,
            }),
        }
    }

    /// 独立/DLL 形态：全部方法 no-op，永不自退。
    pub fn standalone() -> Arc<Self> {
        Arc::new(Self::new(
            false,
            DEFAULT_ZERO_AFTER,
            DEFAULT_FIRST_AFTER,
            None,
        ))
    }

    /// 托管形态：按两个窗口计时，到点执行 `exit`（只执行一次）。
    pub fn managed(zero_after: Duration, first_after: Duration, exit: ExitAction) -> Arc<Self> {
        Arc::new(Self::new(true, zero_after, first_after, Some(exit)))
    }

    pub fn is_managed(&self) -> bool {
        self.managed
    }

    pub fn supervisors(&self) -> usize {
        self.lock().supervisors
    }

    pub fn ever_had_supervisor(&self) -> bool {
        self.lock().ever_had
    }

    pub fn fired(&self) -> bool {
        self.lock().fired
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 服务启动时调用：托管形态挂首连看门狗（超时仍无监督者 → 自退）。
    pub fn arm(self: &Arc<Self>) {
        if !self.managed {
            return;
        }
        let lease = Arc::clone(self);
        std::thread::Builder::new()
            .name("pet-lease-first".into())
            .spawn(move || {
                std::thread::sleep(lease.first_after);
                lease.fire_if(|g| !g.ever_had);
            })
            .ok();
    }

    pub fn supervisor_connected(&self) {
        if !self.managed {
            return;
        }
        let mut g = self.lock();
        g.supervisors += 1;
        g.ever_had = true;
        g.zero_since = None;
    }

    /// 监督者连接断开。计数归零（且曾有监督者）时起归零窗口。
    pub fn supervisor_disconnected(self: &Arc<Self>) {
        if !self.managed {
            return;
        }
        let start_watch = {
            let mut g = self.lock();
            g.supervisors = g.supervisors.saturating_sub(1);
            if g.supervisors == 0 && g.ever_had && !g.fired {
                g.zero_since = Some(Instant::now());
                true
            } else {
                false
            }
        };
        if start_watch {
            self.spawn_zero_watch();
        }
    }

    fn spawn_zero_watch(self: &Arc<Self>) {
        let lease = Arc::clone(self);
        std::thread::Builder::new()
            .name("pet-lease-zero".into())
            .spawn(move || loop {
                let due = {
                    let g = lease.lock();
                    if g.fired {
                        return;
                    }
                    match g.zero_since {
                        // 窗口内又有监督者连上：本线程收工
                        None => return,
                        Some(t0) => t0.elapsed() >= lease.zero_after,
                    }
                };
                if due {
                    lease.fire_if(|_| true);
                    return;
                }
                std::thread::sleep(POLL);
            })
            .ok();
    }

    /// 锁内判定 `should_fire`，成立则取出自退动作；**放锁之后**才执行动作
    /// （动作内部会进 `Shared` 与连接注册表的锁，不能带着本锁进去）。
    fn fire_if(&self, should_fire: impl FnOnce(&Inner) -> bool) {
        let exit = {
            let mut g = self.lock();
            if should_fire(&g) {
                Self::take_exit_locked(&mut g)
            } else {
                None
            }
        };
        if let Some(exit) = exit {
            exit();
        }
    }

    /// 置 `fired` 并交出自退动作（幂等：只有第一次返回 `Some`）
    fn take_exit_locked(g: &mut Inner) -> Option<ExitAction> {
        if g.fired {
            return None;
        }
        g.fired = true;
        g.exit.take()
    }
}

/// 开机自启写入的裁决。托管形态桌宠随网关启停，开机自启项没有意义——只对
/// 「开启」方向拒绝；关闭方向照常放行（清掉独立形态留下的自启项）。非托管
/// 开启方向恒拒绝（B3 起独立 exe 形态退役：剩下的非托管形态都是三方 ctypes
/// 宿主，`current_exe()` 是宿主程序——不能把宿主写进自启；此前的
/// `exe_form` 放行分支只服务于已退役的 desktop-pet.exe，一并摘除）。
#[derive(Debug, PartialEq, Eq)]
pub enum AutoRunVerdict {
    /// 照常写/删注册表（关闭方向）
    Proceed,
    /// 托管形态拒绝开启
    RejectManaged,
    /// 三方宿主形态拒绝开启
    RejectDll,
}

/// `on` = 是否要开启。
pub fn auto_run_verdict(on: bool, managed: bool) -> AutoRunVerdict {
    if !on {
        return AutoRunVerdict::Proceed;
    }
    if managed {
        AutoRunVerdict::RejectManaged
    } else {
        AutoRunVerdict::RejectDll
    }
}

#[cfg(test)]
mod tests;
