//! 测试辅助（只在测试构建里编译）：临时目录、假执行体脚本、假桌宠。
//!
//! 假桌宠经宿主桥（[`crate::host_bridge`] 的 FFI 槽）接进请求链路（B3 形态
//! ——行协议 TCP 已退役，替身随之从「TCP 假服务器」改成「桥层的假消费方」）。
//! 故障注入开关对齐桥语义：挂起（引擎不应答 → hub 超时信封）、链路断开
//! （进程活着但反连链路丢了 → `consumer connection lost`）、退出（进程没了
//! → `no active consumer connection`）。
//!
//! 纪律：
//! - 路由名校验与宿主同源：[`fake_request`] 只认 [`HUB_REGISTERED_NAME`]，
//!   路由名回归（把裸身份名当路由键投递）会在测试面现形，而不是被替身
//!   放过去。
//! - 全局槽跨测试存活：[`FakePet::start`] 替换槽内旧替身；[`clear_active_pet`]
//!   供测试台构造时清槽，防上一用例的假桌宠被本用例的监督线程误接管。

#![allow(dead_code)]

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// 进程级临时目录（drop 时清理；Windows 上杀毒 / 索引器的瞬时句柄是常态，
/// 清理失败重试几次，仍失败就留着——不影响断言）
pub struct TempDir {
    pub path: PathBuf,
}

static SEQ: AtomicU64 = AtomicU64::new(0);

/// 进程级串行锁：触碰全局状态（宿主桥槽 / 假桌宠槽 / 宿主日志槽 / 进程
/// env）的测试一律取此锁——同一测试二进制内测试默认多线程并行，全局态
/// 互扰 = 假红。crate 单测（lib_tests / logging tests）与集成测试二进制
/// 各自持有自己的锁实例，互不相干。
pub fn global_lock() -> std::sync::MutexGuard<'static, ()> {
    static GLOBAL: Mutex<()> = Mutex::new(());
    GLOBAL.lock().unwrap_or_else(|e| e.into_inner())
}

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let unique = format!(
            "desktoppet-shell-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&path).expect("建临时目录");
        Self { path }
    }

    /// 目录下的一个子路径
    pub fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        for attempt in 0..4 {
            if std::fs::remove_dir_all(&self.path).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50 * (attempt + 1)));
        }
    }
}

/// 写一个假执行体：Windows = 批处理（`name.bat`），类 Unix = shell 脚本
/// （`name`，可执行位）。返回可直接交给 `Command::new` 的路径。
pub fn write_fake_exe(dir: &Path, name: &str, batch: &str, _shell: &str) -> PathBuf {
    #[cfg(windows)]
    let path = {
        let path = dir.join(format!("{name}.bat"));
        std::fs::write(&path, batch.replace('\n', "\r\n")).expect("写假执行体");
        path
    };
    #[cfg(not(windows))]
    let path = {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{_shell}")).expect("写假执行体");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("假执行体加可执行位");
        path
    };
    path
}

/// 轮询到 `cond` 成立或超时（返回是否成立）
pub fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 宿主枢纽登记的插件注册名（= [`crate::PLUGIN_FILE_STEM`]）。替身按这个
/// 名字校验路由：假桥与真宿主必须认同一个名字，B2 的路由名混淆缺陷在这
/// 道闸上现形。
pub const HUB_REGISTERED_NAME: &str = "plugin_desktoppet";

/// 假桌宠的状态行版本号（state 应答里的 version 字段）
pub const FAKE_PET_VERSION: &str = "9.9.9-fake";

/// 宿主 -6 信封消息（桥断开、进程不在）——与真实 hub 的错误串同形，
/// `classify_host_error` 据此分类
const ERR_NO_CONNECTION: &str = "no active consumer connection";
const ERR_LINK_LOST: &str = "consumer connection lost";
const ERR_REQUEST_TIMEOUT: &str = "consumer request timeout after 3s";

/// 全局假桌宠槽：`request_consumer` 桥的替身按它找「当前在场的假桌宠」。
/// `FakePet::start` 替换（模拟新实例接管桥），进程退出 / drop 不摘（槽由
/// 下一次 start 覆盖，测试台构造时清槽防串扰）。
static BRIDGE_INNER: Mutex<Option<Arc<FakeInner>>> = Mutex::new(None);

fn slot_lock() -> std::sync::MutexGuard<'static, Option<Arc<FakeInner>>> {
    BRIDGE_INNER.lock().unwrap_or_else(|e| e.into_inner())
}

/// 装假桥（幂等：`install_raw` 直接覆盖两个函数指针槽）。每个会碰请求链路
/// 的测试台 / 替身构造前调一次。
pub fn ensure_bridge_installed() {
    crate::host_bridge::install_raw(Some(fake_request), Some(fake_free));
}

/// 清掉全局槽里的假桌宠（测试台构造时调：上一用例的替身不许被本用例
/// 误接管）
pub fn clear_active_pet() {
    *slot_lock() = None;
}

/// 当前槽里的假桌宠（测试台强杀替身按它定位「活跃消费者」）
pub fn active_pet() -> Option<FakePet> {
    slot_lock().as_ref().map(|inner| FakePet {
        inner: Arc::clone(inner),
    })
}

/// 假桌宠内部状态（[`FakePet`] 是它的借用面）
#[derive(Debug)]
struct FakeInner {
    pid: u32,
    /// 桥上有没有活的消费者连接（进程退出 = false）
    open: AtomicBool,
    /// -1 = 还活着；>= 0 = 已退出（退出码）
    exit_status: AtomicI32,
    /// 挂起：引擎不应答，一切请求回 hub 超时信封（分类 = Reply::Timeout）
    suspended: AtomicBool,
    /// 拒绝一切指令（`no such action`）——先于挂起判定
    rejecting: AtomicBool,
    /// 反连链路断开（进程活着）：请求在桥上就断掉（Unreachable）
    link_down: AtomicBool,
    /// 收到 quit 不退出（滞留形态：监督线程按用户关闭记账 + 强杀）
    quit_no_exit: AtomicBool,
    /// 覆盖 state 应答的原始行（None = 标准帧）
    state_line: Mutex<Option<String>>,
    /// 桥应答延迟（慢宿主回调形态：监督线程会整个卡在里面，
    /// BUG-20261230-005 停机收尾超时用例）
    hub_delay: Mutex<Duration>,
    /// 收到的指令（按序，带毫秒时间戳——收进即记录，挂起 / 拒绝不影响）
    commands: Mutex<Vec<(String, u64)>>,
    t0: Instant,
}

impl FakeInner {
    fn record(&self, line: &str) {
        let at = self.t0.elapsed().as_millis() as u64;
        self.commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((line.to_string(), at));
    }

    fn commands(&self) -> Vec<String> {
        self.commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(line, _)| line.clone())
            .collect()
    }
}

/// 假桌宠（桥注入形态）：`start` 把自己挂上全局槽，后续一切经宿主桥的
/// 请求（监督线程的探测 / 工具的指令）都会落到它头上。
#[derive(Debug)]
pub struct FakePet {
    inner: Arc<FakeInner>,
}

impl FakePet {
    /// 起一个假桌宠并接上桥（替换槽内旧替身——模拟新实例接管）
    pub fn start(pid: u32) -> Self {
        ensure_bridge_installed();
        let pet = Self {
            inner: Arc::new(FakeInner {
                pid,
                open: AtomicBool::new(true),
                exit_status: AtomicI32::new(-1),
                suspended: AtomicBool::new(false),
                rejecting: AtomicBool::new(false),
                link_down: AtomicBool::new(false),
                quit_no_exit: AtomicBool::new(false),
                state_line: Mutex::new(None),
                hub_delay: Mutex::new(Duration::ZERO),
                commands: Mutex::new(Vec::new()),
                t0: Instant::now(),
            }),
        };
        *slot_lock() = Some(Arc::clone(&pet.inner));
        pet
    }

    pub fn pid(&self) -> u32 {
        self.inner.pid
    }

    /// 退出码（-1 = 还活着）
    pub fn exit_status(&self) -> i32 {
        self.inner.exit_status.load(Ordering::SeqCst)
    }

    /// 以给定退出码结束进程（桥上连接随之消失；槽保留，等下一次 start 覆盖）
    pub fn exit_with(&self, status: i32) {
        self.inner.exit_status.store(status, Ordering::SeqCst);
        self.inner.open.store(false, Ordering::SeqCst);
    }

    /// 崩溃（退出码 1）
    pub fn kill(&self) {
        self.exit_with(1);
    }

    /// 挂起 / 恢复（引擎不应答 ↔ 一切请求回超时信封）
    pub fn set_suspended(&self, on: bool) {
        self.inner.suspended.store(on, Ordering::SeqCst);
    }

    /// 拒绝 / 恢复指令处理
    pub fn set_rejecting(&self, on: bool) {
        self.inner.rejecting.store(on, Ordering::SeqCst);
    }

    /// 断开 / 恢复反连链路（进程活着，请求在桥上断掉）
    pub fn set_link_down(&self, on: bool) {
        self.inner.link_down.store(on, Ordering::SeqCst);
    }

    /// 收到 quit 不退出（滞留形态）
    pub fn set_quit_no_exit(&self, on: bool) {
        self.inner.quit_no_exit.store(on, Ordering::SeqCst);
    }

    /// 覆盖 state 应答的原始行（畸形应答注入面）
    pub fn set_state_line(&self, line: Option<&str>) {
        *self
            .inner
            .state_line
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = line.map(str::to_string);
    }

    /// 桥应答延迟（慢宿主回调形态：请求会卡在桥里再应答）
    pub fn set_hub_delay(&self, delay: Duration) {
        *self
            .inner
            .hub_delay
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = delay;
    }

    /// 收到的指令（按序；只取指令行，不带时间戳）
    pub fn commands(&self) -> Vec<String> {
        self.inner.commands()
    }

    /// 距上一条指令过去了多久（静默断言面）
    pub fn quiet_for(&self) -> Duration {
        let last = self
            .inner
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .map(|(_, at)| *at)
            .unwrap_or(0);
        self.inner
            .t0
            .elapsed()
            .saturating_sub(Duration::from_millis(last))
    }
}

/// 假桥的 request_consumer：把宿主桥的 FFI 调用送进全局槽里的假桌宠。
///
/// 应答契约（对齐真 hub + [`crate::host_bridge::request`] 的分类面）：
/// - 路由名不是 [`HUB_REGISTERED_NAME`] → -6 信封（B2 纪律：假桥不放行）
/// - 槽空 / 进程已退出 → -6 `no active consumer connection`
/// - 链路断开 → -6 `consumer connection lost`
/// - 拒绝态 → 0 `{"ok":false,"err":"no such action"}`（先于挂起判定）
/// - 挂起态 → -6 hub 超时信封（分类 = Reply::Timeout）
/// - 其余按动作分发（state / list / config_get / quit / 通用回执）
extern "C" fn fake_request(
    plugin_name: *const c_char,
    payload: *const c_char,
    _timeout_ms: u32,
    out_response: *mut *mut c_char,
) -> i32 {
    let route = unsafe {
        if plugin_name.is_null() {
            String::new()
        } else {
            CStr::from_ptr(plugin_name).to_string_lossy().into_owned()
        }
    };
    let line = unsafe {
        if payload.is_null() {
            String::new()
        } else {
            CStr::from_ptr(payload).to_string_lossy().into_owned()
        }
    };
    let (code, body) = serve_via_bridge(&route, &line);
    match CString::new(body) {
        Ok(body) => {
            unsafe { *out_response = body.into_raw() };
            code
        }
        Err(_) => -2,
    }
}

/// 假桥的 free_string（配平 [`fake_request`] 分配的应答串）
extern "C" fn fake_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe { drop(CString::from_raw(ptr)) };
    }
}

/// 假桥的应答编排（路由校验 → 在场判定 → 记账 → 故障闸 → 分发）
fn serve_via_bridge(route: &str, line: &str) -> (i32, String) {
    if route != HUB_REGISTERED_NAME {
        return (
            -6,
            json!({ "error": format!("no consumer hub for plugin '{route}'") }).to_string(),
        );
    }
    let Some(inner) = slot_lock().clone() else {
        return (-6, json!({ "error": ERR_NO_CONNECTION }).to_string());
    };
    let pet = FakePet { inner };
    // 慢桥形态：应答前先卡指定时长——监督线程会整个停在这个回调里
    //（BUG-20261230-005 停机收尾超时用例的注入面）
    let delay = *pet
        .inner
        .hub_delay
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if !delay.is_zero() {
        std::thread::sleep(delay);
    }
    if pet.exit_status() >= 0 || !pet.inner.open.load(Ordering::SeqCst) {
        return (-6, json!({ "error": ERR_NO_CONNECTION }).to_string());
    }
    if pet.inner.link_down.load(Ordering::SeqCst) {
        return (-6, json!({ "error": ERR_LINK_LOST }).to_string());
    }
    // 指令收进即记账（挂起 / 拒绝形态也留痕——监督线程与工具面都能断言
    // 「指令送到过」）
    pet.inner.record(line);

    if pet.inner.rejecting.load(Ordering::SeqCst) {
        return (
            0,
            json!({ "ok": false, "err": "no such action" }).to_string(),
        );
    }
    if pet.inner.suspended.load(Ordering::SeqCst) {
        return (-6, json!({ "error": ERR_REQUEST_TIMEOUT }).to_string());
    }

    let Ok(parsed) = serde_json::from_str::<Value>(line) else {
        return (0, json!({ "ok": false, "err": "bad json" }).to_string());
    };
    let reply = match parsed.get("action").and_then(Value::as_str) {
        Some("state") => match pet
            .inner
            .state_line
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            Some(overridden) => overridden,
            None => json!({
                "ok": true,
                "state": {
                    "status": "idle",
                    "pid": pet.pid(),
                    "managed": true,
                    "version": FAKE_PET_VERSION,
                }
            })
            .to_string(),
        },
        Some("list") => json!({ "ok": true, "actions": [] }).to_string(),
        Some("config_get") => {
            let key = parsed.get("key").cloned().unwrap_or(Value::Null);
            json!({ "ok": true, "key": key, "value": false }).to_string()
        }
        Some("quit") => {
            if !pet.inner.quit_no_exit.load(Ordering::SeqCst) {
                pet.exit_with(0);
            }
            json!({ "ok": true, "queued": 1 }).to_string()
        }
        _ => json!({ "ok": true, "queued": 1 }).to_string(),
    };
    (0, reply)
}
