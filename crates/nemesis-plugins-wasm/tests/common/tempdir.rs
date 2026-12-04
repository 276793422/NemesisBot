//! 测试临时目录（BUG-20261201-167 同族根修）：锚到 workspace
//! `target/tmp/<crate>-tests/` 下，不走系统临时目录。
//!
//! GitHub Windows 宿主 VM 会周期清扫 `%TEMP%`，活动中的用例目录在创建后
//! 瞬息蒸发（`Os { code: 3, NotFound }`：`stage_plugin` 的 mkdir / write wasm
//! 即死）；重试窗敌不过清扫窗口，根修 = 离开 `%TEMP%`。泄漏物（本 crate
//! 按 `mem::forget` 持有 TempDir 免清理竞态）随之落在 target/tmp 下：dev
//! 机由 `cargo clean` 回收；CI 的 rust-cache 落盘前会递归删光 target 下非
//! 构建产物文件（`cleanTargetDir`，只留空目录骨架），缓存不膨胀。
//!
//! 独立成文件而非并入 `common/mod.rs`：`degradation.rs` 按设计是只含一个
//! 用例的独立进程（不挂 common 的回归锁用例），`#[path]` 只挂本件。
//! 单测侧同体副本：`src/test_support.rs::test_tempdir`（集成测试是独立
//! crate、看不到 `#[cfg(test)]` 件）。

use std::path::PathBuf;

pub fn test_tempdir() -> tempfile::TempDir {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/nemesis-plugins-wasm-tests");
    let anchored = std::fs::create_dir_all(&base).and_then(|()| tempfile::tempdir_in(&base));
    if let Ok(dir) = anchored {
        return dir;
    }
    // target 不可写（理论上不发生）→ 回落系统临时目录，保持测试可跑。
    tempfile::tempdir().expect("test tempdir unavailable")
}
