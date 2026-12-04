//! CI 宿主 VM 测试 tempdir 基座（家族档案
//! botservice-tempdir-instant-death-family，BUG-20261203-025）。
//!
//! GitHub Windows 宿主 VM 会周期性清扫 `%TEMP%`：活跃 tempdir 在创建后
//! 微秒~毫秒级整体消失（nemesis-skills 两轮实录：`test_extract_zip_to_dir`
//! 首轮 `Os { code: 183, AlreadyExists }`、次轮 `Os { code: 3, NotFound }`
//! ——父目录被抽走的两种形态；本地确定性全绿）。`%TEMP%` 下的 `.tmp*`
//! 目录在 CI 运行期不受保护；workspace 的 `target/` 树只随 checkout/job
//! 终结清理，运行中无外部清扫者——测试 tempdir 一律锚到
//! `target/tmp/nemesis-skills-tests/`。本地开发同锚（cargo target 本就是
//! 重 io 面），TempDir drop 仍自清理，无行为差异。

pub(crate) fn test_tempdir() -> tempfile::TempDir {
    // join 字面量里的 `../` 是正斜杠；PathBuf 不改写组件，拼出的路径在
    // Windows 上是混合分隔符。普通 fs API 两种斜杠通吃，但把路径作为
    // 参数喂给 cmd 内建（lockfile 的 junction 测试 spawn `cmd /C mklink
    // /J <path>`）时 cmd 会把 `/tmp` 当开关解析 → `Invalid switch`。
    // 故在 Windows 上把分隔符归一化（Unix 上 MAIN_SEPARATOR 本就是 `/`，
    // 替换为无操作）。
    let base = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/nemesis-skills-tests");
    let base = std::path::PathBuf::from(
        base.to_string_lossy()
            .replace('/', std::path::MAIN_SEPARATOR_STR),
    );
    let anchored = std::fs::create_dir_all(&base).and_then(|()| tempfile::tempdir_in(&base));
    if let Ok(dir) = anchored {
        return dir;
    }
    // target 不可写（理论上不发生）→ 回落系统临时目录，保持测试可跑。
    tempfile::tempdir().expect("test tempdir unavailable")
}
