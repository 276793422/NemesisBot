// （BUG-20261215-012）：[capture] 块位置纪律钉——CaptureSink::init（含
// armed info!）必须在 init_logger_from_config **之后**。gateway 装配在
// logger init 前无 subscriber，tracing 事件静默蒸发：首版 armed info! 落在
// subscriber 安装前，「Diagnostic capture armed」在任何 gateway 日志中不可见
// （死观测面；sink 行为本身正常——测试只钉了行为没钉日志行所以漏网）。
// 同文件两先例同纪律：persona archive 回迁（Step 5a-前置）、agent env 注入
// （Step 5a），都是「早于 subscriber 安装日志蒸发、e2e 抓出后挪位」。
// 本测试按源码文本断言顺序，位移回退即红（v31 string-protocol grep 钉同款）。
#[test]
fn capture_init_follows_logger_init_in_assemble() {
    let src = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/commands/gateway/ctx.rs"),
    )
    .expect("read ctx.rs source");
    let logger = src
        .find("common::init_logger_from_config(&config_path")
        .expect("Step 5 logger init line present");
    let capture = src
        .find("CaptureSink::init")
        .expect("[capture] init line present");
    assert!(
        capture > logger,
        "[capture] 块必须位于 init_logger_from_config 之后（BUG-20261215-012 位置纪律，否则 armed info! 蒸发）：logger@{} capture@{}",
        logger,
        capture
    );
}
