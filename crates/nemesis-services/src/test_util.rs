//! CI 宿主 VM 测试 tempdir 基座（家族档案
//! botservice-tempdir-instant-death-family）。
//!
//! GitHub Windows 宿主 VM 会周期性清扫 %TEMP%：活跃 tempdir 在创建后
//! 微秒~毫秒级整体消失（BUG-20261201-167 实录：fs::write 撞 Os code 3
//! ERROR_PATH_NOT_FOUND「系统找不到指定的路径」，即父目录被抽走；
//! df6946be 的 ~7ms 弹性重试预算被整段清扫窗碾压，bot_service/
//! helpers/service_manager 三个测试文件 5 测齐倒）。%TEMP% 下的
//! .tmp* 目录在 CI 运行期不受保护；workspace 的 target/ 树只随
//! checkout/job 终结清理，运行中无外部清扫者——测试 tempdir 一律
//! 锚到 target/tmp/。本地开发同锚（cargo target 本就是重 io 面），
//! TempDir drop 仍自清理，无行为差异。

pub(crate) fn test_tempdir() -> tempfile::TempDir {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/nemesis-services-tests");
    let anchored = std::fs::create_dir_all(&base).and_then(|()| tempfile::tempdir_in(&base));
    if let Ok(dir) = anchored {
        return dir;
    }
    // target 不可写（理论上不发生）→ 回落系统临时目录，保持测试可跑。
    tempfile::tempdir().expect("test tempdir unavailable")
}
