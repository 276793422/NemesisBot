//! 宿主日志槽：壳的日志经宿主 `log` 回调走 gateway 的 tracing 输出。
//!
//! `np_init` 收到的 HostServices 指针只在调用期保证有效——这里只摘出 `log`
//! 函数指针存起来（函数指针是宿主进程内的代码地址，Library 永不 unload，
//! 所以长期持有成立），整张 vtable 不留。没有宿主日志（未 init / 宿主没给
//! `log`）时回落 stderr。

use std::ffi::CString;
use std::os::raw::c_char;
use std::sync::RwLock;

use crate::host_services::HostServices;

/// 宿主日志级别（HostServices.log 契约：0=trace 1=debug 2=info 3=warn 4=error）
pub const LEVEL_INFO: i32 = 2;
pub const LEVEL_WARN: i32 = 3;
pub const LEVEL_ERROR: i32 = 4;

type LogFn = extern "C" fn(level: i32, tag: *const c_char, msg: *const c_char);

static HOST_LOG: RwLock<Option<LogFn>> = RwLock::new(None);

/// 日志标签（gateway 日志流里按它过滤本插件）
const TAG: &str = "desktoppet";

/// 装上宿主日志回调（`np_init` 调一次；宿主没给 `log` = 回落 stderr）
pub fn install(host: &HostServices) {
    *HOST_LOG.write().unwrap_or_else(|p| p.into_inner()) = host.log;
}

/// 是否有宿主日志回调（测试断言装槽/拔槽用；生产日志路径只经 [`log`）
#[cfg(test)]
pub fn installed() -> bool {
    slot().is_some()
}

fn slot() -> Option<LogFn> {
    *HOST_LOG.read().unwrap_or_else(|p| p.into_inner())
}

/// 输出一行日志。宿主回调拿的是 C 串——消息里的 `\0` 会截断，换成空格不丢
/// 内容。
pub fn log(level: i32, msg: &str) {
    let (Ok(tag), Ok(text)) = (CString::new(TAG), CString::new(msg.replace('\0', " "))) else {
        return;
    };
    match slot() {
        Some(host_log) => host_log(level, tag.as_ptr(), text.as_ptr()),
        None => eprintln!("[{TAG}] {msg}"),
    }
}

pub fn info(msg: &str) {
    log(LEVEL_INFO, msg);
}

pub fn warn(msg: &str) {
    log(LEVEL_WARN, msg);
}

pub fn error(msg: &str) {
    log(LEVEL_ERROR, msg);
}

#[cfg(test)]
mod tests;
