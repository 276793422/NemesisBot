//! BUG-20261215-001 记忆面接线测试（headless run / ACP 与 gateway 同源闸）。
//!
//! 覆盖面：
//! - [`memory_assembly_decision`] 纯函数全枚举（enabled × 四种 GateOutcome）；
//! - 装配常量真实性：`maybe_memory_manager` 的非 memory 编译态诚实缺席
//!   由 cfg 门保证（编译期），memory 态的闸/构造与 gateway ctx.rs 同源
//!   （1:1 镜像，闸开放环境的活体验证归实机——本机无 plugin_onnx.dll +
//!   无编译期签名锚，恒 DefaultOff = None，与 gateway 现状一致）。
//!
//! 纯函数零 IO：不触 gate_load / 不触 with_config_dir（无下载风险），
//! 无需 GLOBAL_STATE_LOCK。

use super::shared::memory_assembly_decision;
use crate::plugins::native_plugins::{GateOutcome, GateSignature};

fn allow() -> GateOutcome {
    GateOutcome::Allow {
        path: None,
        signature: GateSignature::Valid,
    }
}

#[test]
fn decision_enabled_and_allow_assembles() {
    assert!(memory_assembly_decision(true, &allow()));
}

#[test]
fn decision_disabled_never_assembles_even_if_gate_allows() {
    assert!(!memory_assembly_decision(false, &allow()));
    assert!(!memory_assembly_decision(false, &GateOutcome::DefaultOff));
}

#[test]
fn decision_enabled_but_gate_closed_honest_absent() {
    // 缺省态（无 DLL / 无编译期签名锚——dev 机常态）：缺省不装。
    assert!(!memory_assembly_decision(true, &GateOutcome::DefaultOff));
    // 用户开关关：诚实跳过。
    assert!(!memory_assembly_decision(
        true,
        &GateOutcome::DisabledBySwitch
    ));
    // 签名策略拦截：不装配（拦的是装配不是降级）。
    assert!(!memory_assembly_decision(
        true,
        &GateOutcome::BlockedBySignature("tampered".to_string())
    ));
    // Allow 但签名裁定非 Valid（warn 放行态 Abnormal / 休眠态 Dormant）
    // ——闸裁决胜负只看 Allow 与否，签名裁定随行携带：放行（与 ctx.rs
    // `matches!(gate, Allow { .. })` 判定同源）。
    let abnormal = GateOutcome::Allow {
        path: None,
        signature: GateSignature::Abnormal("warn-detail".to_string()),
    };
    assert!(memory_assembly_decision(true, &abnormal));
    let dormant = GateOutcome::Allow {
        path: None,
        signature: GateSignature::Dormant,
    };
    assert!(memory_assembly_decision(true, &dormant));
}
