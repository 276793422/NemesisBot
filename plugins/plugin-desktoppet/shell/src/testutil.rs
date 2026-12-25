//! 测试辅助（只在测试构建里编译）：临时目录、假执行体脚本、假桌宠。
//!
//! 假桌宠照协议真相源（`pet/src/server.rs` / `pet/src/engine.rs`）应答，
//! 并留出几个故障注入开关：挂起（引擎不应答）、半开（什么都不回）、
//! 崩溃（断掉全部连接且不广播事件）。

#![allow(dead_code)]

use std::io::{self, BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// 进程级临时目录（drop 时清理；Windows 上杀毒 / 索引器的瞬时句柄是常态，
/// 清理失败重试几次，仍失败就留着——不影响断言）
pub struct TempDir {
    pub path: PathBuf,
}

static SEQ: AtomicU64 = AtomicU64::new(0);

/// 进程级串行锁：触碰全局状态（宿主日志槽 / 插件状态槽 / 进程 env）的
/// 测试一律取此锁——同一测试二进制内测试默认多线程并行，全局态互扰 =
/// 假红。crate 单测（lib_tests / logging tests）与集成测试二进制各自持有
/// 自己的锁实例，互不相干。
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

/// 起一个只接一次连接的原始 TCP 服务，返回端口（给「不是桌宠的行协议
/// 程序」「超长行」这类畸形应答用）
pub fn raw_server(handler: impl FnOnce(TcpStream) + Send + 'static) -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("原始服务绑端口");
    let port = listener.local_addr().expect("原始服务取端口").port();
    std::thread::spawn(move || {
        if let Ok((stream, _)) = listener.accept() {
            handler(stream);
        }
    });
    port
}

/// 假桌宠对握手的反应方式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Greeting {
    /// 真桌宠：握手回 `{"ok":true}`
    Pet,
    /// 端口被别的行协议程序复用：握手回别的帧
    Foreign,
    /// 接受连接后立刻关闭
    Slam,
}

/// 假桌宠自报的版本号
pub const FAKE_PET_VERSION: &str = "9.9.9-fake";

struct FakeInner {
    pid: u32,
    greeting: Greeting,
    /// 引擎挂起：state 回桌宠侧超时帧
    suspended: AtomicBool,
    /// 半开：什么都不回
    muted: AtomicBool,
    /// 非握手命令一律拒绝
    rejecting: AtomicBool,
    /// 每次应答前先广播一个事件帧
    chatty: AtomicBool,
    open: AtomicBool,
    conn_seq: AtomicU64,
    listener: Mutex<Option<TcpListener>>,
    commands: Mutex<Vec<String>>,
    /// 在线连接（id, 写端）；连接线程退出时按 id 摘除
    conns: Mutex<Vec<(u64, TcpStream)>>,
    /// 覆盖 state 应答的原始行（None = 正常应答）
    state_line: Mutex<Option<String>>,
}

/// 假桌宠：照协议真相源应答的本地 TCP 服务
pub struct FakePet {
    inner: Arc<FakeInner>,
}

impl FakePet {
    /// 起一个假桌宠并把端口写进端口文件
    pub fn start(port_file: &Path, pid: u32) -> Self {
        Self::start_with(port_file, pid, Greeting::Pet)
    }

    pub fn start_with(port_file: &Path, pid: u32, greeting: Greeting) -> Self {
        Self::bind(port_file, pid, greeting, 0)
    }

    /// 起一个假桌宠，监听指定端口（考验「端口文件被改写」「端口被复用」
    /// 这类场景）
    pub fn start_on(port_file: &Path, pid: u32, port: u16) -> Self {
        Self::bind(port_file, pid, Greeting::Pet, port)
    }

    fn bind(port_file: &Path, pid: u32, greeting: Greeting, port: u16) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", port)).expect("假桌宠绑端口");
        listener.set_nonblocking(true).expect("假桌宠监听设非阻塞");
        let port = listener.local_addr().expect("假桌宠取端口").port();
        if let Some(parent) = port_file.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(port_file, port.to_string()).expect("写端口文件");
        let inner = Arc::new(FakeInner {
            pid,
            greeting,
            suspended: AtomicBool::new(false),
            muted: AtomicBool::new(false),
            rejecting: AtomicBool::new(false),
            chatty: AtomicBool::new(false),
            open: AtomicBool::new(true),
            conn_seq: AtomicU64::new(0),
            listener: Mutex::new(Some(listener)),
            commands: Mutex::new(Vec::new()),
            conns: Mutex::new(Vec::new()),
            state_line: Mutex::new(None),
        });
        let worker = Arc::clone(&inner);
        std::thread::spawn(move || worker.serve());
        Self { inner }
    }

    pub fn pid(&self) -> u32 {
        self.inner.pid
    }

    /// 崩溃 / 被杀：断掉全部连接、停止监听，不广播任何事件（端口文件留着——
    /// 真桌宠退出时也不删它）
    pub fn kill(&self) {
        self.inner.open.store(false, Ordering::Relaxed);
        self.inner.listener.lock().expect("假桌宠监听锁").take();
        let mut conns = self.inner.conns.lock().expect("假桌宠连接表锁");
        for (_, conn) in conns.iter() {
            let _ = conn.shutdown(Shutdown::Both);
        }
        conns.clear();
    }

    /// 向全部在线连接广播一帧
    pub fn broadcast(&self, frame: &Value) {
        let mut line = frame.to_string();
        line.push('\n');
        self.inner.broadcast_line(&line);
    }

    /// 广播退出事件（`reason` = None 表示用户关闭）
    pub fn broadcast_quit(&self, reason: Option<&str>) {
        match reason {
            Some(reason) => self.broadcast(&json!({ "event": "quit", "reason": reason })),
            None => self.broadcast(&json!({ "event": "quit" })),
        }
    }

    /// 引擎挂起（锁屏 / 睡眠）：state 回桌宠侧超时帧
    pub fn set_suspended(&self, on: bool) {
        self.inner.suspended.store(on, Ordering::Relaxed);
    }

    /// 半开连接：收到什么都不回
    pub fn set_muted(&self, on: bool) {
        self.inner.muted.store(on, Ordering::Relaxed);
    }

    /// 非握手命令一律回 `ok:false`
    pub fn set_rejecting(&self, on: bool) {
        self.inner.rejecting.store(on, Ordering::Relaxed);
    }

    /// 每次应答前先广播一个动作事件（考验读应答时跳帧）
    pub fn set_chatty(&self, on: bool) {
        self.inner.chatty.store(on, Ordering::Relaxed);
    }

    /// 覆盖 state 应答的原始行（None = 正常应答）
    pub fn set_state_line(&self, line: Option<&str>) {
        *self.inner.state_line.lock().expect("假桌宠状态覆盖锁") = line.map(str::to_string);
    }

    /// 收到的全部命令行（含握手）
    pub fn commands(&self) -> Vec<String> {
        self.inner.commands.lock().expect("假桌宠命令表锁").clone()
    }

    /// 在线连接数
    pub fn connection_count(&self) -> usize {
        self.inner.conns.lock().expect("假桌宠连接表锁").len()
    }
}

impl std::fmt::Debug for FakePet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakePet")
            .field("pid", &self.inner.pid)
            .field("greeting", &self.inner.greeting)
            .finish_non_exhaustive()
    }
}

impl FakeInner {
    fn serve(self: Arc<Self>) {
        loop {
            if !self.open.load(Ordering::Relaxed) {
                return;
            }
            let accepted = {
                let guard = self.listener.lock().expect("假桌宠监听锁");
                match guard.as_ref() {
                    Some(listener) => listener.accept(),
                    None => return,
                }
            };
            match accepted {
                Ok((stream, _)) => {
                    let _ = stream.set_nodelay(true);
                    let worker = Arc::clone(&self);
                    std::thread::spawn(move || worker.serve_conn(stream));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    fn serve_conn(self: Arc<Self>, stream: TcpStream) {
        let conn_id = self.conn_seq.fetch_add(1, Ordering::Relaxed);
        // 监听套接字是非阻塞的：被接受的连接显式回到阻塞模式（各平台对
        // 「接受出的套接字继不继承非阻塞」不一致），下面的读超时才成立
        let _ = stream.set_nonblocking(false);
        let registered = stream.try_clone().expect("假桌宠连接写端克隆");
        self.conns
            .lock()
            .expect("假桌宠连接表锁")
            .push((conn_id, registered));
        self.serve_loop(&stream);
        self.conns
            .lock()
            .expect("假桌宠连接表锁")
            .retain(|(id, _)| *id != conn_id);
    }

    fn serve_loop(self: &Arc<Self>, stream: &TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
        let Ok(mut writer) = stream.try_clone() else {
            return;
        };
        let Ok(reader) = stream.try_clone() else {
            return;
        };
        let mut reader = BufReader::new(reader);
        loop {
            if !self.open.load(Ordering::Relaxed) {
                return;
            }
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) => return,
                Ok(_) => {
                    let trimmed = line.trim_end().to_string();
                    self.commands
                        .lock()
                        .expect("假桌宠命令表锁")
                        .push(trimmed.clone());
                    if self.greeting == Greeting::Slam {
                        return;
                    }
                    if let Some(reply) = self.reply(&trimmed)
                        && writeln!(writer, "{reply}").is_err()
                    {
                        return;
                    }
                }
                Err(ref e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(_) => return,
            }
        }
    }

    fn reply(&self, line: &str) -> Option<String> {
        let frame: Value = match serde_json::from_str(line) {
            Ok(frame) => frame,
            Err(_) => return Some(r#"{"ok":false,"err":"bad json"}"#.to_string()),
        };
        let action = frame.get("action").and_then(Value::as_str).unwrap_or("");
        let is_hello = action == "hello" || frame.get("hello").is_some();
        if is_hello {
            if self.greeting == Greeting::Foreign {
                return Some(r#"{"ok":false,"err":"who are you"}"#.to_string());
            }
            return Some(r#"{"ok":true}"#.to_string());
        }
        if self.greeting != Greeting::Pet {
            return None;
        }
        // 半开 / 服务线程停摆：握手照常回（监听线程还活着，探测才能判定
        // 「桌宠还在场」），握手之后的任何请求都不回
        if self.muted.load(Ordering::Relaxed) {
            return None;
        }
        if self.chatty.load(Ordering::Relaxed) {
            self.broadcast_line("{\"event\":\"action\",\"name\":\"say\",\"phase\":\"start\"}\n");
        }
        if self.rejecting.load(Ordering::Relaxed) {
            return Some(r#"{"ok":false,"err":"no such action"}"#.to_string());
        }
        // 引擎挂起：服务线程照常收命令，引擎 2 秒没处理——回桌宠侧超时帧
        if self.suspended.load(Ordering::Relaxed) {
            return Some(r#"{"ok":false,"err":"timeout"}"#.to_string());
        }
        if action == "state" {
            if let Some(custom) = self.state_line.lock().expect("假桌宠状态覆盖锁").as_ref()
            {
                return Some(custom.clone());
            }
            return Some(self.state_frame().to_string());
        }
        if action == "list" {
            return Some(r#"{"ok":true,"actions":[]}"#.to_string());
        }
        if action == "config_get" {
            let key = frame.get("key").cloned().unwrap_or(Value::Null);
            return Some(json!({ "ok": true, "key": key, "value": false }).to_string());
        }
        Some(r#"{"ok":true,"queued":1}"#.to_string())
    }

    /// 正常的 state 应答帧
    fn state_frame(&self) -> Value {
        json!({
            "ok": true,
            "state": {
                "status": "idle",
                "pid": self.pid,
                "managed": true,
                "version": FAKE_PET_VERSION,
            }
        })
    }

    fn broadcast_line(&self, line: &str) {
        let mut conns = self.conns.lock().expect("假桌宠连接表锁");
        conns.retain_mut(|(_, conn)| conn.write_all(line.as_bytes()).is_ok());
    }
}
