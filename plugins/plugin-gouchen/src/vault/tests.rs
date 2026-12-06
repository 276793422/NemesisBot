//! vault 消费单元测试——四路错误码分类 / 命名空间预检 / free_string 纪律。
//!
//! 假 vtable 同 judge/tests 纪律（测试自定义 extern "C" fn 装槽）。

use super::*;
use std::ffi::CString;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicUsize, Ordering};

static FREE_CALLS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn fake_free_string(_ptr: *mut c_char) {
    FREE_CALLS.fetch_add(1, Ordering::SeqCst);
}

extern "C" fn fake_secret_ok(
    _name: *const c_char,
    _alias: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let s = CString::new("S3CRET-TOKEN").unwrap();
    unsafe { *out = s.into_raw() };
    0
}

extern "C" fn fake_secret_missing(
    _name: *const c_char,
    _alias: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let s = CString::new("no such alias").unwrap();
    unsafe { *out = s.into_raw() };
    -3
}

extern "C" fn fake_secret_locked(
    _name: *const c_char,
    _alias: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let s = CString::new("vault locked").unwrap();
    unsafe { *out = s.into_raw() };
    -4
}

extern "C" fn fake_secret_badarg(
    _name: *const c_char,
    _alias: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let s = CString::new("namespace violation").unwrap();
    unsafe { *out = s.into_raw() };
    -1
}

type FakeSecretFn = extern "C" fn(*const c_char, *const c_char, *mut *mut c_char) -> i32;

fn host_with(f: Option<FakeSecretFn>) -> HostServices {
    HostServices {
        version: 4,
        log: None,
        get_workspace_dir: None,
        get_plugin_data_dir: None,
        get_plugin_config_dir: None,
        file_exists: None,
        file_size: None,
        download_file: None,
        free_string: Some(fake_free_string),
        decode_png: None,
        llm_complete: None,
        get_plugin_owned_config_dir: None,
        secret_get: f,
    }
}

/// 宿主调用四路分类：成功 / -3 别名不存在 / -4 不可用 / -1 参数拒 / 未接线。
#[test]
fn host_secret_get_paths() {
    let alias = format!("{ALIAS_PREFIX}submit_token");
    let ok = host_secret_get(&host_with(Some(fake_secret_ok)), &alias).unwrap();
    assert_eq!(ok, "S3CRET-TOKEN");
    assert!(
        FREE_CALLS.load(Ordering::SeqCst) >= 1,
        "秘密指针必须经 free_string 归还"
    );

    assert_eq!(
        host_secret_get(&host_with(Some(fake_secret_missing)), &alias),
        Err(VaultFail::AliasMissing),
        "-3 → AliasMissing"
    );
    assert_eq!(
        host_secret_get(&host_with(Some(fake_secret_locked)), &alias),
        Err(VaultFail::Unavailable("vault locked".into())),
        "-4 → Unavailable 且细节透出"
    );
    assert_eq!(
        host_secret_get(&host_with(Some(fake_secret_badarg)), &alias),
        Err(VaultFail::Invalid("namespace violation".into())),
        "-1 → Invalid（组装侧缺陷）"
    );
    assert_eq!(
        host_secret_get(&host_with(None), &alias),
        Err(VaultFail::NotWired),
        "槽缺席 → NotWired（诚实拒，不静默降级）"
    );
}

/// 命名空间预检：本插件前缀必须、空/越界/纯前缀都拒——错误现场在
/// channel_set（配置面）拦下，不等到提交现场。
#[test]
fn alias_prefix_gate() {
    assert!(alias_valid(&format!("{ALIAS_PREFIX}submit_token")));
    assert!(!alias_valid(""), "空别名 = 无凭据（配置层语义，不经预检）");
    assert!(
        !alias_valid("plugin/other/submit_token"),
        "他插件命名空间拒"
    );
    assert!(!alias_valid("submit_token"), "裸名拒");
    assert!(!alias_valid(ALIAS_PREFIX), "纯前缀（空名段）拒");
    // 消息面：NotWired 点名槽缺席；AliasMissing 点名别名。
    let msg = VaultFail::AliasMissing.message("plugin/plugin_gouchen/x");
    assert!(msg.contains("plugin/plugin_gouchen/x"));
    let msg = VaultFail::NotWired.message("");
    assert!(msg.contains("secret_get"), "未接线文案点名槽名");
}
