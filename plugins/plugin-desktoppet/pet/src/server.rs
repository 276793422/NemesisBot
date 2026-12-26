//! 桌宠侧的本地 TCP JSON 服务（127.0.0.1，端口动态分配）。
//! 控制台是独立进程；所有 JSON 命令原样转发给动作引擎（engine.rs）处理。
//! 这条通道同时面向 AI Agent 开放（DLL FFI 也走同一条 lines 通道）。
//!
//! 首行握手标记连接种类：`{"hello":"console"}` = 控制台；`{"hello":"supervisor"}`
//! = 托管形态的监督者（网关侧插件壳，计入 managed.rs 的租约）；
//! `{"hello":"channel"}` = desktoppet 通道（gateway 进程内通道的反向连接，对话
//! 上行/回复下行的载体，只计在线数不计租约；**单属主**——2026-12-25 属主
//! 绑定，先到先得，属主在场时后来 gateway 诚实拒绝
//! `{"ok":false,"err":"chat_owned"}`，属主断开自动让位）；其余首行（含
//! `{"action":"hello"}` 探测）不标记。握手由本模块线程直接应答，不进
//! 引擎——锁屏/睡眠挂起态事件循环停摆时握手照常成立。
//!
//! 对话平面走事件广播（不经引擎）：对话窗输入 → `{"event":"chat","text",..}`
//! 广播（通道客户端转发进网关总线）；通道下行的 bot 回复 → 行协议
//! `{"action":"chat_show","text":..}` → `{"event":"chat_reply",..}` 广播
//! （对话窗入史，同进程直调）。裁决集中在 `chat.rs::classify`。
//!
//! 广播的第二类订阅方是统一通道反连线程（[`subscribe_events`]，
//! `ws_link.rs`）：它把同一份事件帧经 WS 上行给网关；下行命令同样以
//! [`LineReq`] 进引擎命令通道——引擎与对话窗对「帧从哪条连接来」无感。

use std::io::{BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, Mutex as SyncMutex};
use std::time::{Duration, Instant};

use crate::managed::Lease;
use crate::skins::{Appearance, PartColors};

/// 在线的控制台/客户端连接注册表（pet → client 推送 {"event":"show"} 用）
static EVENT_CLIENTS: SyncMutex<Vec<(u64, Sender<String>)>> = SyncMutex::new(Vec::new());
/// 测试专用：进程级广播注册表意味着所有触发广播的用例彼此互斥
/// （managed 与 chat 两族测试共享——串行约定见 managed/tests.rs 头注释）
#[cfg(test)]
pub(crate) static EVENT_BROADCAST_LOCK: Mutex<()> = Mutex::new(());
static NEXT_CONN: AtomicU64 = AtomicU64::new(1);
/// 在线控制台连接数（托管形态呼出控制台时据此判断「是否已有控制台在线」）
static CONSOLES: AtomicUsize = AtomicUsize::new(0);
/// 在线的 desktoppet 通道连接数（`{"hello":"channel"}` 握手计数；不计租约、
/// 断开不触发控制台重拉——对话窗状态条经 [`channels_online`] 每帧直读）
static CHANNELS: AtomicUsize = AtomicUsize::new(0);
/// 对话链路单属主（2026-12-25 属主绑定，BUG「桌宠通道多脑互连」的 pet 侧
/// 防线）：`{"hello":"channel"}` 握手先到先得——属主连接活着期间，后来
/// gateway 的握手诚实拒绝（`{"ok":false,"err":"chat_owned"}`），属主断开
/// 自动释放。存连接 id（NEXT_CONN 口径），与 EVENT_CLIENTS 注册表对账。
static CHAT_OWNER: SyncMutex<Option<u64>> = SyncMutex::new(None);
/// chat 事件序号（进程级单调递增；对话上行/回复下行共用，供下游排序与排障）
static CHAT_SEQ: AtomicU64 = AtomicU64::new(1);
/// 控制台呼出器：拉起一个控制台进程并让它连到本桌宠
type ConsoleSpawner = Arc<dyn Fn() + Send + Sync>;

/// 托管形态登记的控制台呼出器 + 上次呼出时刻（独立形态不登记：它的控制台
/// 由连接线程的「断开重拉」负责，不走 notify_show）
static CONSOLE_SPAWNER: SyncMutex<Option<(ConsoleSpawner, Option<Instant>)>> = SyncMutex::new(None);

/// 登记托管形态的控制台呼出器（`None` = 注销）。仅生产入口 `spawn` 与测试调用。
pub(crate) fn set_console_spawner(spawner: Option<ConsoleSpawner>) {
    let mut slot = CONSOLE_SPAWNER.lock().unwrap_or_else(|e| e.into_inner());
    // 换入新的呼出器时上次呼出时刻清零（首次呼出不受冷却限制）
    *slot = spawner.map(|f| (f, None));
}

/// 在线控制台连接数
pub fn console_online() -> usize {
    CONSOLES.load(Ordering::Relaxed)
}

/// 在线 desktoppet 通道连接数（对话窗状态条的「网关通道未连接」诚实提示供数）
pub fn channels_online() -> usize {
    CHANNELS.load(Ordering::Relaxed)
}

/// 对话链路单属主认领（先到先得）：属主缺席或已死（事件通道 send 探针
/// 失败 = 连接半死态，陈旧属主就地逐出）→ 认领成功；属主在场 → false
/// （调用方诚实拒绝）。`pub(crate)` 供测试直接驱动（纯进程态，无 socket）。
pub(crate) fn chat_owner_claim(id: u64) -> bool {
    let mut owner = CHAT_OWNER.lock().unwrap_or_else(|e| e.into_inner());
    match *owner {
        Some(cur) if chat_owner_alive(cur) => false,
        _ => {
            *owner = Some(id);
            true
        }
    }
}

/// 属主活性探测：EVENT_CLIENTS 里找到其事件发送端，send 探针帧——
/// send 失败 = 事件写线程已死（半开连接的 reader 还没超时退场的窗口），
/// 陈旧条目就地摘除并判死；注册表里已不在 = 该连接从未入册（try_clone
/// 失败的降级形态）或清理已过，同样判死（降级形态的属主收不到上行
/// chat 事件，对话链路实质无效，让位合理）。探针帧 `{"event":"ping"}` 对
/// 既有消费方全是未知事件（通道 classify_upstream 非 chat 忽略、控制台/
/// 探针静默落空），无可见副作用。
fn chat_owner_alive(id: u64) -> bool {
    let mut clients = EVENT_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    match clients.iter_mut().find(|(cid, _)| *cid == id) {
        Some((_, tx)) => tx.send("{\"event\":\"ping\"}\n".to_string()).is_ok(),
        None => false,
    }
}

/// 释放认领（守卫式：只清自己的——被接管后旧属主断开不清新属主）。
pub(crate) fn chat_owner_release(id: u64) {
    let mut owner = CHAT_OWNER.lock().unwrap_or_else(|e| e.into_inner());
    if *owner == Some(id) {
        *owner = None;
    }
}

/// 测试专用：进程级 CHAT_OWNER 跨用例残留归零（CORE 同款「自带归零」纪律）。
#[cfg(test)]
pub(crate) fn chat_owner_reset_for_tests() {
    *CHAT_OWNER.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// 测试专用：当前属主观察（认领/逐出/释放语义的直接断言面）。
#[cfg(test)]
pub(crate) fn chat_owner_get_for_tests() -> Option<u64> {
    CHAT_OWNER.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// chat 事件广播：用户在对话窗输入（desktoppet 通道订阅后转发进总线）。
/// `{"event":"chat","text":..,"seq":N}`。
pub fn notify_chat_message(text: &str) {
    let seq = CHAT_SEQ.fetch_add(1, Ordering::Relaxed);
    let msg = serde_json::json!({"event": "chat", "text": text, "seq": seq}).to_string() + "\n";
    let mut clients = EVENT_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    clients.retain(|(_, tx)| tx.send(msg.clone()).is_ok());
}

/// chat_reply 事件广播：通道下行的 bot 回复。对话窗自己不经这条广播入史
/// （同进程直接 [`crate::chat::push_reply`]）——广播面向其余在线客户端
/// （控制台/测试探针的订阅显示）。
/// `{"event":"chat_reply","text":..,"seq":N}`。
pub fn notify_chat_reply(text: &str) {
    let seq = CHAT_SEQ.fetch_add(1, Ordering::Relaxed);
    let msg =
        serde_json::json!({"event": "chat_reply", "text": text, "seq": seq}).to_string() + "\n";
    let mut clients = EVENT_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    clients.retain(|(_, tx)| tx.send(msg.clone()).is_ok());
}

/// 请求控制台窗口显示（右键菜单/热键/面板的"控制台"）：广播给所有在线
/// 客户端；托管形态下没有控制台在线时就地拉起一个（独立形态启动即带控制台）。
pub fn notify_show() {
    let msg = "{\"event\":\"show\"}\n".to_string();
    {
        let mut clients = EVENT_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
        eprintln!("[server] notify_show 在线客户端={}", clients.len());
        // 发送失败的（进程已断）顺带清理
        clients.retain(|(_, tx)| tx.send(msg.clone()).is_ok());
    }
    if console_online() > 0 {
        return;
    }
    let spawner = {
        let mut slot = CONSOLE_SPAWNER.lock().unwrap_or_else(|e| e.into_inner());
        slot.as_mut().and_then(|(spawn, last)| {
            // 2 秒冷却：连点两次菜单不拉出两个控制台（拉起→连上之间有间隙）
            let cooled = last.is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
            cooled.then(|| {
                *last = Some(Instant::now());
                Arc::clone(spawn)
            })
        })
    };
    // 拉起进程是阻塞调用：出了注册表与呼出器两把锁再做
    if let Some(spawn) = spawner {
        spawn();
    }
}

/// quit 事件帧文本。失去监督者自退时附带 reason（托管形态专用，监督者据此
/// 区分「网关没了」与「用户关闭」）；其余退出路径不带，帧形态与旧版一致。
pub(crate) fn quit_event_message(lost_supervisor: bool) -> String {
    if lost_supervisor {
        "{\"event\":\"quit\",\"reason\":\"supervisor_lost\"}\n".to_string()
    } else {
        "{\"event\":\"quit\"}\n".to_string()
    }
}

/// 桌宠即将退出：广播 quit 事件让控制台进程立即跟随退出。
/// 没有这一步时，控制台要等 1.5s 离线判定才自退，且自退曾被自身 X-否决逻辑拦截
/// （"桌宠退了、控制台进程还挂着"实录）。
pub fn notify_quit() {
    let msg = quit_event_message(crate::managed::lost());
    let mut clients = EVENT_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    eprintln!("[server] notify_quit 在线客户端={}", clients.len());
    clients.retain(|(_, tx)| tx.send(msg.clone()).is_ok());
}

/// 动作事件推送：组合动作 start/done 广播给所有在线客户端（控制台忽略未知
/// 事件，AI Agent 用来订阅"动作何时结束"而不是轮询 queue）。
pub fn notify_action(name: &str, phase: &str) {
    let msg =
        serde_json::json!({"event": "action", "name": name, "phase": phase}).to_string() + "\n";
    let mut clients = EVENT_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    clients.retain(|(_, tx)| tx.send(msg.clone()).is_ok());
}

/// 订阅进程级事件广播（统一通道反连 [`crate::ws_link`] 用：把 `{"event":..}`
/// 帧经 WS 上行给网关）。返回 `(订阅 id, 接收端)`；接收端存活期间
/// [`notify_chat_message`] 等各广播每条投递一份，帧文本与行协议连接收到的
/// 逐字节相同（带尾 `\n`，上行前由订阅方剥）。退订走 [`unsubscribe_events`]
/// （或丢弃接收端——下一次广播 send 失败时注册表顺手摘除）。
///
/// 只订阅事件：**不计**对话属主（[`chat_owner_claim`] 只属 `{"hello":"channel"}`
/// 行协议握手）、不计 [`channels_online`]。
pub(crate) fn subscribe_events() -> (u64, Receiver<String>) {
    let id = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = mpsc::channel();
    EVENT_CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((id, tx));
    (id, rx)
}

/// 退订事件广播（[`subscribe_events`] 的对称收尾；未知 id = no-op）。
pub(crate) fn unsubscribe_events(id: u64) {
    EVENT_CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(cid, _)| *cid != id);
}

/// 一条命令请求 + 回应通道（app 侧处理后经它同步返回）
pub struct LineReq(pub String, pub Sender<String>);

/// 桌宠共享设置（引擎的 config_get/config_set 落点）
pub struct Shared {
    pub scheme: usize,
    pub scale: f32,
    pub anim_speed: f32,
    pub auto_roam: bool,
    /// AI 自主模式：LLM 放养（引擎空闲时自己散步做动作），false = 只听命令
    pub autonomy: bool,
    pub gravity: bool,
    pub follow: bool,
    /// 音效开关（跳舞合成鼓点）；默认关闭
    pub sound: bool,
    /// 全局穿透：窗口对一切点击透明（含人物本体），点击全落桌面。
    /// 出口=全局热键呼出控制台；热键不可用时禁止开启（防死局）。
    pub click_through: bool,
    /// 总在最前：窗口置顶不被其他窗口遮挡（默认开=历史行为）。
    pub always_on_top: bool,
    /// 开机自启（HKCU Run 键；config_set 时写入/删除，不随启动回写）
    pub auto_run: bool,
    /// 期望的全局热键（如 "Ctrl+Alt+P"）；注册失败自动沿内置候选链降级
    pub console_hotkey: String,
    /// 热键注册健康（App 注册后回写）；false 时禁止进入全局穿透
    pub hotkey_ok: bool,
    /// 桌宠下行通知：App 帧循环取出显示为气泡（拒绝操作等一次性提示）
    pub toast: Option<String>,
    /// 自定义步行范围（逻辑像素 x,y,w,h）；None = 全屏
    pub roam_area: Option<[f32; 4]>,
    pub colors: PartColors,
    pub appearance: Appearance,
    pub quit: bool,
    /// DLL 暂停态：窗口移出屏幕、行为冻结
    pub stopped: bool,
    /// 桌宠 → 控制台的状态摘要
    pub status: String,
}

impl Default for Shared {
    fn default() -> Self {
        let s0 = &crate::skins::SCHEMES[0];
        Self {
            scheme: 0,
            scale: 1.0,
            anim_speed: 1.0,
            auto_roam: false,
            autonomy: false,
            gravity: false,
            follow: true,
            sound: false,
            click_through: false,
            always_on_top: true,
            auto_run: false,
            console_hotkey: "Ctrl+Alt+P".into(),
            hotkey_ok: false,
            toast: None,
            roam_area: None,
            colors: s0.colors,
            appearance: s0.appearance,
            quit: false,
            stopped: false,
            status: "待机（AI 遥控模式）".into(),
        }
    }
}

/// 生产入口：缺省落点 + 按进程形态装配租约与控制台呼出器。
/// 返回分配的端口。测试走 [`spawn_with`]（注入临时端口文件路径、不碰全局
/// `%TEMP%\desktop-pet.port`）。
pub fn spawn(shared: Arc<Mutex<Shared>>, lines_tx: Sender<LineReq>, auto_console: bool) -> u16 {
    let lease = if crate::managed::is_managed() {
        let sh = shared.clone();
        Lease::managed(
            crate::managed::DEFAULT_ZERO_AFTER,
            crate::managed::DEFAULT_FIRST_AFTER,
            Box::new(move || lost_supervisor_exit(&sh)),
        )
    } else {
        Lease::standalone()
    };
    let managed = lease.is_managed();
    let opts = ServerOpts {
        port_file: crate::port_file_path(),
        auto_console,
        lease,
    };
    let port = spawn_with(shared, lines_tx, opts);
    if managed && !crate::ffi::dll_host() {
        // 托管形态不自动带控制台：呼出请求（菜单/热键/面板）时没有控制台
        // 在线就就地拉一个。dll 宿主形态（nemesisbot pet 形态）除外——
        // 宿主进程不带 `--console` 短路径，呼出器装了也拉不起来，诚实缺席
        //（ffi::dll_host 判定，2026-12-21 进程形态重构批）。
        set_console_spawner(Some(Arc::new(move || spawn_console_process(port))));
    }
    port
}

/// 托管形态失去监督者：置退出位 + 广播带 reason 的 quit 事件。
fn lost_supervisor_exit(shared: &Arc<Mutex<Shared>>) {
    crate::log::error("托管形态失去监督者（在线监督者归零超时），桌宠自退");
    shared.lock().unwrap_or_else(|e| e.into_inner()).quit = true;
    crate::managed::mark_lost();
    notify_quit();
    // 锁屏/睡眠挂起态事件循环不轮询 quit 位（见 app.rs about_to_wait）：
    // 2 秒后进程还在就兜底退出。配置与自定义动作按变更即时落盘，不丢。
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(0);
    });
}

/// 服务的运行期落点与形态开关
pub struct ServerOpts {
    /// 端口文件（外部程序发现用）
    pub port_file: PathBuf,
    /// 是否自动拉起控制台进程（exe 独立形态 true；DLL 与托管形态 false）
    pub auto_console: bool,
    /// 监督者租约（独立形态 = `Lease::standalone()`，全 no-op）
    pub lease: Arc<Lease>,
}

/// 启动 TCP 服务，返回分配的端口
pub fn spawn_with(shared: Arc<Mutex<Shared>>, lines_tx: Sender<LineReq>, opts: ServerOpts) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定本地端口失败");
    let port = listener.local_addr().unwrap().port();
    // 把端口写给外部程序（AI Agent）发现用
    let _ = std::fs::write(&opts.port_file, port.to_string());
    if opts.auto_console {
        spawn_console_process(port);
    }
    opts.lease.arm();
    std::thread::Builder::new()
        .name("pet-server".into())
        .spawn(move || {
            loop {
                if let Ok((stream, _)) = listener.accept() {
                    let _ = stream.set_nodelay(true);
                    let shared = shared.clone();
                    let lines_tx = lines_tx.clone();
                    let lease = Arc::clone(&opts.lease);
                    let auto_console = opts.auto_console;
                    // 每个连接一个线程：控制台与 AI Agent 可同时在线
                    std::thread::Builder::new()
                        .name("pet-server-conn".into())
                        .spawn(move || {
                            let was_console = handle_conn(stream, &lines_tx, &lease);
                            // 只有控制台断开才重新拉起（AI Agent 的断连不触发）
                            if was_console
                                && !shared.lock().unwrap_or_else(|e| e.into_inner()).quit
                                && auto_console
                            {
                                spawn_console_process(port);
                            }
                        })
                        .ok();
                }
            }
        })
        .expect("启动服务线程失败");
    port
}

/// 单行长度上限（字节）：防恶意超长行把内存吃爆。say 长文本/define 大组合
/// 1MB 绰绰有余。
pub(crate) const MAX_LINE_BYTES: usize = 1_000_000;

/// 受限读一行（\n 结尾）。逐字节读性能足够（每行一条命令），换来硬长度上限：
/// read_line 无法限长，恶意客户端一条无限长行即可吃爆内存。控制台读线程
/// （console.rs）共用——服务端→控制台方向同受此帽约束（BUG-20261226-034）。
pub(crate) enum ReadLine {
    /// 正常一行（不含 \n）
    Line,
    /// 超过 MAX_LINE_BYTES：已丢弃到行尾，连接仍可用
    Overflow,
    /// 对端关闭
    Eof,
    /// 读错误 / 读超时（半开连接）——调用方应断开
    TimedOut,
}

pub(crate) fn read_line_capped(
    reader: &mut BufReader<std::net::TcpStream>,
    out: &mut String,
) -> ReadLine {
    let mut raw: Vec<u8> = Vec::with_capacity(256);
    let mut overflow = false;
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => {
                // EOF：有残行先交付（无 \n 结尾的最后一行），空则视为断开
                if raw.is_empty() && !overflow {
                    return ReadLine::Eof;
                }
                break;
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                if raw.len() < MAX_LINE_BYTES {
                    raw.push(byte[0]);
                } else {
                    overflow = true; // 继续读到行尾丢弃
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return ReadLine::TimedOut;
            }
            Err(_) => return ReadLine::TimedOut,
        }
    }
    if overflow {
        return ReadLine::Overflow;
    }
    out.push_str(&String::from_utf8_lossy(&raw));
    ReadLine::Line
}

/// 处理一条连接；返回对方是否是控制台进程（首行 hello 握手判定）
fn handle_conn(mut stream: TcpStream, lines_tx: &Sender<LineReq>, lease: &Arc<Lease>) -> bool {
    let id = NEXT_CONN.fetch_add(1, Ordering::Relaxed);
    // 半开连接防线：对端僵死不发 FIN 时 read 会永久阻塞（该连接 2 线程+
    // 事件表条目永久泄漏）。10 分钟无任何数据即断开——控制台 0.3s 轮询、
    // Agent 命令间隔远小于此，不会误伤活连接。
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(600)));

    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut line = String::new();
    let mut is_console = false;
    let mut is_supervisor = false;
    let mut is_channel = false;
    let mut first = true;
    loop {
        line.clear();
        match read_line_capped(&mut reader, &mut line) {
            ReadLine::Eof | ReadLine::TimedOut => break, // 断开（含半开超时）
            ReadLine::Overflow => {
                // 超长行：回错误并丢弃该行剩余部分，连接继续存活
                let _ = stream.write_all(b"{\"ok\":false,\"err\":\"line too long (cap 1MB)\"}\n");
                continue;
            }
            ReadLine::Line => {
                if first {
                    first = false;
                    // 握手四种形式：{"hello":"console"}（控制台标记自己，断开时
                    // 重新拉起）、{"hello":"supervisor"}（托管形态的监督者，计入
                    // 租约）、{"hello":"channel"}（desktoppet 通道，只计在线数）
                    // 与 {"action":"hello"}（Agent 探测，不标记——否则 Agent
                    // 每次断连都会误拉一个多余的控制台进程，实测双控制台）
                    let v = serde_json::from_str::<serde_json::Value>(&line).ok();
                    let hello = v
                        .as_ref()
                        .and_then(|v| v.get("hello").and_then(|h| h.as_str()));
                    let is_probe = v
                        .as_ref()
                        .and_then(|v| v.get("action").and_then(|a| a.as_str()))
                        == Some("hello");
                    if hello.is_some() || is_probe {
                        match hello {
                            Some("console") => {
                                is_console = true;
                                CONSOLES.fetch_add(1, Ordering::Relaxed);
                            }
                            Some("supervisor") => {
                                is_supervisor = true;
                                lease.supervisor_connected();
                            }
                            Some("channel") => {
                                // desktoppet 通道：只计数（在线态探测供数），
                                // 不计租约、断开不触发控制台重拉。单属主认领
                                // （2026-12-25）：先到先得，属主在场时后来者
                                // 诚实拒绝且不入册（CHANNELS 计数不再被外来
                                // gateway 污染）；拒绝不进正常握手面（无事件
                                // 注册、无 ok:true），连接即断。
                                if !chat_owner_claim(id) {
                                    let _ = stream
                                        .write_all(b"{\"ok\":false,\"err\":\"chat_owned\"}\n");
                                    return false;
                                }
                                is_channel = true;
                                CHANNELS.fetch_add(1, Ordering::Relaxed);
                            }
                            _ => {}
                        }
                        // BUG-20261224-007：事件订阅挂首行读取之后、应答写出之前。
                        // 旧实现 accept 即入册，握手窗口内的广播会抢在 {"ok":true}
                        // 前成为对端读到的首行（探测误判不在场→重拉风暴；通道/
                        // 监督者误判握手失败→丢连接）。先读首行再入册，广播只会
                        // 落在本连接自己的应答之后。try_clone 失败则降级为无事件
                        // 连接（命令应答面不受影响），不再整条拒绝。
                        if let Ok(mut evt_writer) = stream.try_clone() {
                            let (evt_tx, evt_rx) = mpsc::channel::<String>();
                            EVENT_CLIENTS
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push((id, evt_tx));
                            std::thread::Builder::new()
                                .name("pet-server-evt".into())
                                .spawn(move || {
                                    for msg in evt_rx {
                                        if evt_writer.write_all(msg.as_bytes()).is_err() {
                                            break;
                                        }
                                    }
                                })
                                .ok();
                        }
                        let _ = stream.write_all(b"{\"ok\":true}\n");
                        continue;
                    }
                }
                let (resp_tx, resp_rx) = mpsc::channel();
                if lines_tx
                    .send(LineReq(line.trim().to_string(), resp_tx))
                    .is_err()
                {
                    break;
                }
                match resp_rx.recv_timeout(std::time::Duration::from_secs(2)) {
                    Ok(resp) => {
                        // 单次原子写（响应+换行一体），避免与事件写线程交错串行
                        let mut frame = resp.into_bytes();
                        frame.push(b'\n');
                        if stream.write_all(&frame).is_err() {
                            break;
                        }
                    }
                    Err(_) => {
                        let _ = stream.write_all(b"{\"ok\":false,\"err\":\"timeout\"}\n");
                    }
                }
            }
        }
    }
    EVENT_CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|(cid, _)| *cid != id);
    if is_console {
        CONSOLES.fetch_sub(1, Ordering::Relaxed);
    }
    if is_supervisor {
        lease.supervisor_disconnected();
    }
    if is_channel {
        // 通道断开：计数归还 + 认领释放（守卫式，被接管后不清新属主）
        CHANNELS.fetch_sub(1, Ordering::Relaxed);
        chat_owner_release(id);
    }
    is_console
}

/// 重新拉起控制台进程
fn spawn_console_process(port: u16) {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(_) => return,
    };
    let addr = format!("127.0.0.1:{port}");
    let err = std::fs::File::create(std::env::temp_dir().join("console_err.log")).ok();
    let out = std::fs::File::create(std::env::temp_dir().join("console_out.log")).ok();
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["--console", &addr]).creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    if let Some(e) = err {
        cmd.stderr(e);
    }
    if let Some(o) = out {
        cmd.stdout(o);
    }
    let _ = cmd.spawn();
}

/// 读取线程辅助（预留：控制台也可能监听来自桌宠的更多事件类型）
#[allow(dead_code)]
pub type EventRx = Receiver<String>;
