//! 极简日志：`%APPDATA%\desktop-pet\pet.log`。不引入 log/tracing（依赖纪律），
//! stderr 与文件双写；>1MB 轮转一代（.log.1）。panic 钩子一并接入——
//! 资源管理器启动时 stderr 无处可去，日志文件是崩溃的唯一诊断出口。

use std::io::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

static INITED: AtomicBool = AtomicBool::new(false);

fn path() -> std::path::PathBuf {
    let base = std::env::var("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    base.join("desktop-pet").join("pet.log")
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn info(msg: &str) {
    write("INFO", msg);
}

pub fn warn(msg: &str) {
    write("WARN", msg);
}

pub fn error(msg: &str) {
    write("ERR ", msg);
}

fn write(level: &str, msg: &str) {
    let line = format!("[{} {level}] {msg}\n", now_secs());
    let _ = std::io::stderr().write_all(line.as_bytes());
    append(&line);
}

fn append(line: &str) {
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    // 轮转：超 1MB 挪到 .log.1（只留一代，总量有界）
    if let Ok(meta) = std::fs::metadata(&p) {
        if meta.len() > 1_000_000 {
            let _ = std::fs::rename(&p, p.with_extension("log.1"));
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
    {
        let _ = f.write_all(line.as_bytes());
    }
}

/// 进程级 panic 钩子：崩溃现场（消息+位置+回溯）入日志。幂等（DLL/exe 双形态
/// 都可能调用）；已有钩子保留在其后继续执行，不改变原有行为。
pub fn init() {
    if INITED.swap(true, Ordering::SeqCst) {
        return;
    }
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let loc = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let bt = std::backtrace::Backtrace::force_capture().to_string();
        error(&format!("panic: {info} @ {loc}\n{bt}"));
        default(info);
    }));
}
