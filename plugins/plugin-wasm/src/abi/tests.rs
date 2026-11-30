//! [`abi`] 缓存目录 verbatim 归一单测（BUG-20261130-078 回归锁，
//! 对齐宿主 nemesis-plugins-wasm engine/tests.rs）。

use super::strip_verbatim_prefix;

/// UNC 形态转回常规 `\\server\share`；盘符形态剥前缀；普通路径透传。
#[test]
fn strip_verbatim_unc_and_drive_arms() {
    assert_eq!(
        strip_verbatim_prefix(r"\\?\UNC\server\share\cache\wasm"),
        r"\\server\share\cache\wasm"
    );
    assert_eq!(
        strip_verbatim_prefix(r"\\?\C:\ws\cache\wasm"),
        r"C:\ws\cache\wasm"
    );
    assert_eq!(
        strip_verbatim_prefix(r"C:\ws\cache\wasm"),
        r"C:\ws\cache\wasm"
    );
}
