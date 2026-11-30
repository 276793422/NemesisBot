//! [`system`] CLI 安装目录归一单测（BUG-20261130-078 回归锁）。

use super::{normalize_dir, strip_verbatim_prefix};

/// UNC verbatim 形态转回常规 `\\server\share`——旧实现只剥 `\\?\`，
/// 产出 `UNC\server\share\X` 破碎路径静默流入注册表/快捷方式。
#[test]
fn unc_verbatim_converted_to_regular_share() {
    assert_eq!(
        strip_verbatim_prefix(r"\\?\UNC\server\share\nemesisbot"),
        r"\\server\share\nemesisbot"
    );
    assert_eq!(
        strip_verbatim_prefix(r"\\?\UNC\host\c$\apps\bot"),
        r"\\host\c$\apps\bot"
    );
}

/// 盘符 verbatim 形态剥前缀；普通路径（盘符/UNC 常规形态/相对）透传。
#[test]
fn drive_verbatim_stripped_and_plain_passthrough() {
    assert_eq!(
        strip_verbatim_prefix(r"\\?\C:\apps\nemesisbot"),
        r"C:\apps\nemesisbot"
    );
    assert_eq!(
        strip_verbatim_prefix(r"C:\apps\nemesisbot"),
        r"C:\apps\nemesisbot"
    );
    assert_eq!(
        strip_verbatim_prefix(r"\\server\share\ws"),
        r"\\server\share\ws"
    );
    assert_eq!(strip_verbatim_prefix("relative/path"), "relative/path");
}

/// normalize_dir 端到端：真实目录 → 绝对、无 verbatim 前缀、尾部锚定；
/// 目录缺席诚实报错（错误信息带原始输入）。
#[test]
fn normalize_dir_resolves_real_dir_and_reports_missing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let nested = tmp.path().join("install");
    std::fs::create_dir_all(&nested).expect("mkdir");
    let got = normalize_dir(nested).expect("normalize");
    let s = got.to_string_lossy().to_string();
    assert!(!s.starts_with(r"\\?\"), "verbatim 前缀必须剥除: {s}");
    assert!(s.ends_with("install"), "尾部锚定: {s}");

    let err = normalize_dir(tmp.path().join("no-such-dir")).unwrap_err();
    assert!(
        err.to_string().contains("安装目录不可用"),
        "缺席报错: {err}"
    );
}
