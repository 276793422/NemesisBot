//! 合规增强包裁剪态降级测试（批 0 编译裁剪 2026-12-06）：security feature
//! 在、compliance feature 缺的组合下——① commands() 只含 8 层基础命令段，
//! W1-W6 增强段整段缺席（清单面）；② handle_cmd 对增强命令臂落 unknown
//! command 兜底（match 臂随 cfg 缺席 = 诚实错误，不 500 不假成功）。
//! 定向跑法：`cargo test -p nemesis-web --features "security" compliance_off`
//! （默认全量构建下本模块不进编译——增强态清单由 baseline/endpoint/
//! behavior/residency 各自 drift 锁看管）。

use crate::handlers::security::SecurityHandler;
use crate::ws_router::ModuleHandler;

/// 裁剪态清单面：基础段在、W1-W6 增强段整段缺席。
#[test]
fn compliance_off_commands_exclude_w1_w6_segment() {
    let cmds = SecurityHandler::new().commands();
    // 基础段（8 层面）仍在——不随 compliance 裁。
    assert!(cmds.contains(&"config.get"), "基础段 config.get 在");
    assert!(cmds.contains(&"level.get"), "基础段 level.get 在");
    assert!(cmds.contains(&"level.set"), "基础段 level.set 在");
    // W1-W6 增强段整段缺席（COMPLIANCE_SCOPE_CMDS 全量逐条）。
    for absent in [
        "prompt_eval.list",
        "response.config",
        "response.status",
        "baseline.run",
        "baseline.get",
        "behavior.run",
        "behavior.get",
        "user_behavior.run",
        "user_behavior.get",
        "endpoint.probe",
        "endpoint.status",
        "residency.evidence",
        "evidence",
    ] {
        assert!(
            !cmds.contains(&absent),
            "增强命令 `{absent}` 在裁剪态不应进清单（清单必须随 feature 诚实收缩）"
        );
    }
}
