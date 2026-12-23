//! 平台探针测试（只钉「不 panic + 取值合法」——具体值取决于运行环境）。

use super::*;

#[test]
fn interactive_session_probe_never_panics() {
    // CI 可能是无桌面会话，断言不了具体值；只钉三态探针不 panic
    let _ = interactive_session();
}

#[test]
fn no_window_flags_match_the_platform() {
    if cfg!(windows) {
        assert_eq!(no_window_flags(), 0x0800_0000);
    } else {
        assert_eq!(no_window_flags(), 0);
    }
}
