//! 宿主日志槽测试。槽是进程级全局，且同一测试二进制里其他模块的监督线程
//! 也会并发发日志行——断言一律按本测试自己的 nonce 前缀过滤，全部测试取
//! `testutil::global_lock()` 串行装/读槽。

use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::Mutex;

use super::*;
use crate::testutil::global_lock;

static CAPTURED: Mutex<Vec<(i32, String, String)>> = Mutex::new(Vec::new());
static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 本测试二进制独有的 nonce 前缀（pid + 进程内序号），过滤监督线程的并发日志
fn nonce() -> String {
    format!(
        "logtest-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

extern "C" fn capture(level: i32, tag: *const c_char, msg: *const c_char) {
    // SAFETY: 宿主契约——两个指针在回调期间有效且以 \0 结尾
    unsafe {
        CAPTURED.lock().unwrap_or_else(|p| p.into_inner()).push((
            level,
            CStr::from_ptr(tag).to_string_lossy().into_owned(),
            CStr::from_ptr(msg).to_string_lossy().into_owned(),
        ));
    }
}

fn host_with_log(log: LogFn) -> HostServices {
    HostServices {
        version: 3,
        log: Some(log),
        get_workspace_dir: None,
        get_plugin_data_dir: None,
        get_plugin_config_dir: None,
        file_exists: None,
        file_size: None,
        download_file: None,
        free_string: None,
        decode_png: None,
        llm_complete: None,
        get_plugin_owned_config_dir: None,
        secret_get: None,
        request_consumer: None,
    }
}

fn own_lines(prefix: &str) -> Vec<(i32, String)> {
    CAPTURED
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .filter(|(_, _, msg)| msg.starts_with(prefix))
        .map(|(level, _, msg)| (*level, msg.clone()))
        .collect()
}

#[test]
fn host_log_receives_level_tag_and_message() {
    let _serial = global_lock();
    install(&host_with_log(capture));
    assert!(installed());

    let prefix = nonce();
    info(format!("{prefix} 信息一行").as_str());
    warn(format!("{prefix} 警告一行").as_str());
    error(format!("{prefix} 错误一行").as_str());
    // 内嵌 \0 换成空格（CString 遇 \0 直接报错——不处理就整行丢失）
    error(format!("{prefix} 前半\0后半").as_str());

    let got = own_lines(&prefix);
    assert_eq!(
        got,
        vec![
            (LEVEL_INFO, format!("{prefix} 信息一行")),
            (LEVEL_WARN, format!("{prefix} 警告一行")),
            (LEVEL_ERROR, format!("{prefix} 错误一行")),
            (LEVEL_ERROR, format!("{prefix} 前半 后半")),
        ]
    );
}

#[test]
fn installed_tracks_slot_state() {
    let _serial = global_lock();
    // 装槽后 installed()==true；拔槽（None log）后回落 false
    install(&host_with_log(capture));
    assert!(installed());
    install(&HostServices {
        version: 3,
        log: None,
        get_workspace_dir: None,
        get_plugin_data_dir: None,
        get_plugin_config_dir: None,
        file_exists: None,
        file_size: None,
        download_file: None,
        free_string: None,
        decode_png: None,
        llm_complete: None,
        get_plugin_owned_config_dir: None,
        secret_get: None,
        request_consumer: None,
    });
    assert!(!installed());
}

#[test]
fn host_without_log_slot_falls_back_without_panicking() {
    let _serial = global_lock();
    // 回落分支只钉「不 panic」：stderr 输出不进断言
    install(&HostServices {
        version: 3,
        log: None,
        get_workspace_dir: None,
        get_plugin_data_dir: None,
        get_plugin_config_dir: None,
        file_exists: None,
        file_size: None,
        download_file: None,
        free_string: None,
        decode_png: None,
        llm_complete: None,
        get_plugin_owned_config_dir: None,
        secret_get: None,
        request_consumer: None,
    });
    log(LEVEL_INFO, "回落 stderr 的一行");
}
