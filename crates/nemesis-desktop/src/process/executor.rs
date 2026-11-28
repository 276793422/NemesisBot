//! Platform executor interface and process types.
//!
//! Defines the PlatformExecutor trait for platform-specific subprocess
//! management and the core ChildProcess/ProcessStatus types.
//!
//! The DefaultPlatformExecutor creates child processes with piped stdin/stdout/stderr,
//! supports Windows CREATE_NO_WINDOW flag, and provides graceful terminate-then-kill
//! lifecycle management.

use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tracing::{debug, info};

/// Process status enumeration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessStatus {
    Starting,
    Running,
    Handshaking,
    Connected,
    Terminated,
    Failed,
}

/// stderr 环形尾容量（字节）。排水线程只保留最近 16KB 作诊断面，
/// 防话痨子进程无限吃宿主内存。
const STDERR_TAIL_CAP_BYTES: usize = 16 * 1024;

/// Represents a managed child process with piped I/O.
pub struct ChildProcess {
    /// Unique identifier for this child.
    pub id: String,
    /// The underlying OS process handle (if available).
    pub child: Option<Child>,
    /// Process ID.
    pub pid: u32,
    /// Window type: "dashboard", "approval", etc.
    pub window_type: String,
    /// Current status.
    pub status: ProcessStatus,
    /// When this child was created.
    pub created_at: SystemTime,
    /// Stdin pipe for sending data to the child.
    stdin_pipe: Option<ChildStdin>,
    /// Stdout pipe for reading data from the child.
    stdout_pipe: Option<ChildStdout>,
    /// stderr 后台排水的环形尾（最近 [`STDERR_TAIL_CAP_BYTES`] 字节）。
    ///
    /// BUG-20261123-002 同族：子进程（nemesisbot child_mode + plugin-ui
    /// DLL）是长寿命进程且 stderr 话痨（child_mode 15+ eprintln!、Linux
    /// GTK/WebKitGTK 运行期警告流）——piped 而不排水，写满 OS 管道缓冲后
    /// 子进程写阻塞永久冻死（窗口失去响应 / approval 结果永不到达）。
    /// spawn_child 起独立排水线程持续收走，本字段是保留最近字节的诊断面
    /// （[`Self::stderr_snapshot`]）。
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    /// Flag indicating the child process has exited.
    exited: Arc<AtomicBool>,
}

impl ChildProcess {
    /// Create a new ChildProcess descriptor.
    pub fn new(id: String, pid: u32, window_type: String) -> Self {
        Self {
            id,
            child: None,
            pid,
            window_type,
            status: ProcessStatus::Starting,
            created_at: SystemTime::now(),
            stdin_pipe: None,
            stdout_pipe: None,
            stderr_tail: Arc::new(Mutex::new(Vec::new())),
            exited: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Check if this process is still alive by querying the exited flag.
    pub fn is_alive(&self) -> bool {
        !self.exited.load(Ordering::SeqCst)
    }

    /// Send a JSON message to the child's stdin pipe.
    pub fn send_message<T: serde::Serialize>(&mut self, msg: &T) -> Result<(), String> {
        if let Some(ref mut stdin) = self.stdin_pipe {
            let data = serde_json::to_vec(msg).map_err(|e| format!("serialize: {}", e))?;
            stdin
                .write_all(&data)
                .map_err(|e| format!("write: {}", e))?;
            stdin
                .write_all(b"\n")
                .map_err(|e| format!("write newline: {}", e))?;
            stdin.flush().map_err(|e| format!("flush: {}", e))?;
            Ok(())
        } else {
            Err("stdin pipe not available".to_string())
        }
    }

    /// Read a JSON message from the child's stdout pipe (blocking, no bound).
    pub fn read_message<T: serde::de::DeserializeOwned>(&mut self) -> Result<T, String> {
        match self.stdout_pipe.as_mut() {
            Some(pipe) => read_json_line(pipe),
            None => Err("stdout pipe not available".to_string()),
        }
    }

    /// Read a JSON message from the child's stdout pipe with a bounded wait.
    ///
    /// std anonymous pipes have no read timeout; the blocking read runs on a
    /// helper thread and the parent enforces `timeout` on the channel. On
    /// timeout the child is killed and this side reports an error without
    /// reclaiming the pipe (a handle-inheriting grandchild may keep it open;
    /// the pipe handle travels with the helper thread until the last writer
    /// dies, and later reads here honestly report "not available"). Without
    /// this bound a hung child (DLL load stuck, window init wedged) blocks
    /// the caller forever — historically while holding the manager-wide
    /// state lock.
    pub fn read_message_timeout<T: serde::de::DeserializeOwned + Send + 'static>(
        &mut self,
        timeout: std::time::Duration,
    ) -> Result<T, String> {
        let mut pipe = self.stdout_pipe.take().ok_or("stdout pipe not available")?;
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let result = read_json_line::<T>(&mut pipe);
            let _ = tx.send(result);
            pipe // handed back to the caller via join
        });
        match rx.recv_timeout(timeout) {
            Ok(result) => {
                // Helper finished its read — reclaim the pipe (join returns
                // immediately: the thread only sends after its read returns).
                if let Ok(p) = worker.join() {
                    self.stdout_pipe = Some(p);
                }
                result
            }
            Err(_) => {
                // Timeout: kill the child so the pipe closes and the helper
                // unblocks. Do NOT join here: if a handle-inheriting
                // grandchild outlives the direct child and keeps the write
                // end open, the helper stays blocked in read() until the
                // last writer dies — the pipe handle travels with it and
                // this side honestly reports "not available" from now on.
                if let Some(ref mut c) = self.child {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                Err(format!("ack not received within {timeout:?}"))
            }
        }
    }

    /// Snapshot the drained stderr tail (most recent bytes last, capped at
    /// [`STDERR_TAIL_CAP_BYTES`]).
    ///
    /// 取代旧 `read_stderr_line`（生产侧零调用、与排水线程抢同一管道）：
    /// 排水职责已上移到 spawn_child 的专用线程，诊断面改为读快照。
    pub fn stderr_snapshot(&self) -> String {
        let tail = self.stderr_tail.lock().unwrap_or_else(|p| p.into_inner());
        nemesis_utils::child_decode::decode_child_output(&tail)
    }

    /// Terminate the process (graceful then forced).
    pub fn kill(&mut self) -> Result<(), String> {
        if let Some(ref mut child) = self.child {
            child.kill().map_err(|e| format!("kill failed: {}", e))
        } else {
            self.status = ProcessStatus::Terminated;
            self.exited.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    /// Wait for the child process to exit and mark it as exited.
    pub fn wait(&mut self) -> Result<std::process::ExitStatus, String> {
        if let Some(ref mut child) = self.child {
            let status = child.wait().map_err(|e| format!("wait failed: {}", e))?;
            self.exited.store(true, Ordering::SeqCst);
            self.status = ProcessStatus::Terminated;
            Ok(status)
        } else {
            self.exited.store(true, Ordering::SeqCst);
            self.status = ProcessStatus::Terminated;
            Err("no child process".to_string())
        }
    }

    /// Try to check if the child has exited without blocking.
    pub fn try_wait(&mut self) -> Result<Option<std::process::ExitStatus>, String> {
        if let Some(ref mut child) = self.child {
            match child.try_wait() {
                Ok(Some(status)) => {
                    self.exited.store(true, Ordering::SeqCst);
                    self.status = ProcessStatus::Terminated;
                    Ok(Some(status))
                }
                Ok(None) => Ok(None),
                Err(e) => Err(format!("try_wait: {}", e)),
            }
        } else {
            Ok(None)
        }
    }

    /// Get a reference to the stdin pipe.
    pub fn stdin(&self) -> Option<&ChildStdin> {
        self.stdin_pipe.as_ref()
    }

    /// Get a reference to the stdout pipe.
    pub fn stdout(&self) -> Option<&ChildStdout> {
        self.stdout_pipe.as_ref()
    }
}

/// Read one newline-terminated JSON line from the child's stdout.
///
/// Bytes are collected raw and converted with `String::from_utf8` —
/// multi-byte UTF-8 must survive intact (per-byte `as char` casts would
/// silently corrupt non-ASCII payload text into mojibake while still
/// parsing as valid JSON).
fn read_json_line<T: serde::de::DeserializeOwned>(stdout: &mut ChildStdout) -> Result<T, String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stdout.read(&mut byte) {
            Ok(0) => return Err("stdout pipe closed".to_string()),
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                buf.push(byte[0]);
            }
            Err(e) => return Err(format!("read: {}", e)),
        }
    }
    parse_json_line(&buf)
}

/// Parse one collected JSON line: raw bytes → UTF-8 string → T.
fn parse_json_line<T: serde::de::DeserializeOwned>(buf: &[u8]) -> Result<T, String> {
    let line = String::from_utf8(buf.to_vec()).map_err(|e| format!("utf8: {}", e))?;
    serde_json::from_str(&line).map_err(|e| format!("deserialize: {}", e))
}

/// Configuration for the executor.
#[derive(Debug, Clone)]
pub struct ExecutorConfig {
    /// Whether to hide the child window (Windows-specific).
    pub hide_window: bool,
}

impl Default for ExecutorConfig {
    fn default() -> Self {
        Self { hide_window: true }
    }
}

/// Platform-specific executor interface.
///
/// Provides methods for spawning, terminating, and managing child processes.
/// Each platform (Windows, Linux, macOS) should implement this trait.
pub trait PlatformExecutor: Send + Sync {
    /// Spawn a child process with the given executable path and arguments.
    /// Returns a ChildProcess with piped stdin/stdout/stderr.
    fn spawn_child(&self, exe_path: &str, args: &[String]) -> Result<ChildProcess, String>;

    /// Terminate a child process gracefully, then forcefully after timeout.
    fn terminate_child(&self, child: &mut ChildProcess) -> Result<(), String>;

    /// Check if a child process is still alive.
    fn is_process_alive(&self, child: &ChildProcess) -> bool;

    /// Clean up resources associated with a child process.
    fn cleanup(&self, child: &mut ChildProcess) -> Result<(), String>;
}

/// Default executor that uses std::process:Command.
///
/// On Windows, supports CREATE_NO_WINDOW flag to hide console windows.
/// Provides graceful terminate-then-kill with configurable timeout.
pub struct DefaultPlatformExecutor {
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    config: ExecutorConfig,
}

impl DefaultPlatformExecutor {
    pub fn new(config: ExecutorConfig) -> Self {
        Self { config }
    }

    pub fn with_defaults() -> Self {
        Self::new(ExecutorConfig::default())
    }

    /// Send a graceful termination signal to the child process.
    ///
    /// On Windows, uses `GenerateConsoleCtrlEvent(CTRL_C_EVENT)` to send
    /// a console control event. On Unix, sends SIGTERM.
    fn send_graceful_signal(&self, child: &ChildProcess) {
        #[cfg(target_os = "windows")]
        {
            // GenerateConsoleCtrlEvent sends a ctrl-C signal to the
            // console group. For child processes created with a new
            // console (CREATE_NO_WINDOW), this is a no-op, but for
            // processes sharing the console it triggers graceful shutdown.
            let pid = child.pid;
            // CTRL_C_EVENT = 0, CTRL_BREAK_EVENT = 1
            const CTRL_C_EVENT: u32 = 0;
            unsafe {
                // GenerateConsoleCtrlEvent returns nonzero on success
                let result = GenerateConsoleCtrlEvent(CTRL_C_EVENT, pid);
                if result == 0 {
                    debug!(
                        "[ProcessManager] GenerateConsoleCtrlEvent failed for PID {}",
                        pid
                    );
                } else {
                    debug!("[ProcessManager] Sent CTRL_C_EVENT to PID {}", pid);
                }
            }
        }

        #[cfg(unix)]
        {
            // Send SIGTERM for graceful termination via raw libc FFI
            const SIGTERM: i32 = 15;
            unsafe {
                let pid = child.pid as i32;
                // kill(pid, sig) returns 0 on success, -1 on error
                let result = libc_kill(pid, SIGTERM);
                if result != 0 {
                    debug!(
                        "[ProcessManager] kill(SIGTERM) failed for PID {}",
                        child.pid
                    );
                } else {
                    debug!("[ProcessManager] Sent SIGTERM to PID {}", child.pid);
                }
            }
        }

        #[cfg(not(any(target_os = "windows", unix)))]
        {
            let _ = child;
            debug!("[ProcessManager] No graceful signal support on this platform");
        }
    }
}

#[cfg(target_os = "windows")]
unsafe extern "system" {
    /// Windows API: Sends a specified control signal to a console process
    /// group that shares the console associated with the calling process.
    fn GenerateConsoleCtrlEvent(ctrl_event: u32, process_group_id: u32) -> u32;
}

#[cfg(unix)]
unsafe extern "C" {
    /// POSIX: Send a signal to a process. Linked as libc_kill to avoid
    /// name collision with Rust identifiers.
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
}

impl PlatformExecutor for DefaultPlatformExecutor {
    fn spawn_child(&self, exe_path: &str, args: &[String]) -> Result<ChildProcess, String> {
        let mut cmd = Command::new(exe_path);
        cmd.args(args);

        // Configure stdio: all three pipes for JSON-based IPC
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // Determine if this is a GUI process (has --window-type argument)
        #[allow(unused_variables)]
        let is_gui_process = args.windows(2).any(|w| w[0] == "--window-type");

        // Platform-specific window hiding (Windows only)
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x00000200;

            let mut flags = CREATE_NEW_PROCESS_GROUP;
            // Only hide window for non-GUI processes
            if self.config.hide_window && !is_gui_process {
                flags |= CREATE_NO_WINDOW;
            }
            cmd.creation_flags(flags);
        }

        debug!("[ProcessManager] Spawning {} {:?}", exe_path, args);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn child '{}': {}", exe_path, e))?;

        let pid = child.id();

        // Extract the pipes before moving child
        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let mut cp = ChildProcess::new(String::new(), pid, String::new());
        cp.child = Some(child);
        cp.stdin_pipe = stdin_pipe;
        cp.stdout_pipe = stdout_pipe;

        // stderr 独立排水线程（BUG-20261123-002 同族）：piped 而无人读 =
        // 话痨子进程（child_mode eprintln! / GTK 运行期警告）写满管道缓冲
        // 后写阻塞冻死。线程持续收走并保留最近 16KB 到环形尾；子进程死亡
        // （EOF）后自然退出，无需 join。孤儿孙进程继承句柄时线程随最后
        // 写者退出，尾缓冲有界不吃内存（与 read_message_timeout 的 grandchild
        // 语义一致）。
        if let Some(stderr) = stderr_pipe {
            let tail = Arc::clone(&cp.stderr_tail);
            std::thread::spawn(move || {
                let mut reader = stderr;
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut tail = tail.lock().unwrap_or_else(|p| p.into_inner());
                            tail.extend_from_slice(&buf[..n]);
                            let over = tail.len().saturating_sub(STDERR_TAIL_CAP_BYTES);
                            if over > 0 {
                                tail.drain(..over);
                            }
                        }
                    }
                }
            });
        }

        cp.status = ProcessStatus::Running;

        info!("[ProcessManager] Child spawned with PID {}", pid);
        Ok(cp)
    }

    fn terminate_child(&self, child: &mut ChildProcess) -> Result<(), String> {
        if child.child.is_none() {
            return Ok(());
        }

        // Step 1: Send a gentle termination signal
        self.send_graceful_signal(child);

        // Step 2: Poll for up to 5 seconds waiting for graceful exit
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(ref mut c) = child.child {
                match c.try_wait() {
                    Ok(Some(_)) => {
                        // Process exited gracefully
                        child.status = ProcessStatus::Terminated;
                        child.exited.store(true, Ordering::SeqCst);
                        info!(
                            "[ProcessManager] Child PID {} terminated gracefully",
                            child.pid
                        );
                        return Ok(());
                    }
                    Ok(None) => {
                        // Still running, check timeout
                        if std::time::Instant::now() >= deadline {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    Err(e) => {
                        debug!("[ProcessManager] try_wait error: {}", e);
                        break;
                    }
                }
            } else {
                return Ok(());
            }
        }

        // Step 3: Force kill if still running
        info!(
            "[ProcessManager] Child PID {} did not exit gracefully, force killing",
            child.pid
        );
        if let Some(ref mut c) = child.child {
            let _ = c.kill();
            let _ = c.wait();
        }

        child.status = ProcessStatus::Terminated;
        child.exited.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn is_process_alive(&self, child: &ChildProcess) -> bool {
        !child.exited.load(Ordering::SeqCst)
    }

    fn cleanup(&self, child: &mut ChildProcess) -> Result<(), String> {
        // Close stdin pipe
        if let Some(pipe) = child.stdin_pipe.take() {
            drop(pipe);
        }

        // Close stdout pipe
        if let Some(pipe) = child.stdout_pipe.take() {
            drop(pipe);
        }

        // stderr 管道归排水线程所有（spawn_child 起已移交）；kill 后 EOF
        // 线程自退，无需也无法在此收。

        // Kill and wait for process if still alive
        if let Some(ref mut c) = child.child {
            let _ = c.kill();
            let _ = c.wait();
        }

        child.child = None;
        child.status = ProcessStatus::Terminated;
        child.exited.store(true, Ordering::SeqCst);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod s7_tests;
#[cfg(test)]
mod tests;
