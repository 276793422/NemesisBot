use super::*;

fn make_plugin() -> SecurityPlugin {
    SecurityPlugin::new(crate::pipeline::SecurityPluginConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    })
}

// ── drift_level 阈值矩阵（全组合） ──

#[test]
fn drift_level_threshold_matrix() {
    // basic（显式）。
    {
        let lvl = "basic";
        assert_eq!(drift_level(11, lvl), DriftLevel::None, "{lvl} @11");
        assert_eq!(drift_level(12, lvl), DriftLevel::Elevated, "{lvl} @12");
        assert_eq!(drift_level(17, lvl), DriftLevel::Elevated, "{lvl} @17");
        assert_eq!(drift_level(18, lvl), DriftLevel::Severe, "{lvl} @18");
    }
    // 缺省（空串）与未知值 = basic。
    for lvl in ["", "unknown-tier", "BASIC"] {
        assert_eq!(drift_level(11, lvl), DriftLevel::None, "{lvl:?} @11");
        assert_eq!(drift_level(12, lvl), DriftLevel::Elevated, "{lvl:?} @12");
        assert_eq!(drift_level(18, lvl), DriftLevel::Severe, "{lvl:?} @18");
    }
    // standard：6 / 18。
    assert_eq!(drift_level(5, "standard"), DriftLevel::None);
    assert_eq!(drift_level(6, "standard"), DriftLevel::Elevated);
    assert_eq!(drift_level(17, "standard"), DriftLevel::Elevated);
    assert_eq!(drift_level(18, "standard"), DriftLevel::Severe);
    // strict：3 / 12。
    assert_eq!(drift_level(2, "strict"), DriftLevel::None);
    assert_eq!(drift_level(3, "strict"), DriftLevel::Elevated);
    assert_eq!(drift_level(11, "strict"), DriftLevel::Elevated);
    assert_eq!(drift_level(12, "strict"), DriftLevel::Severe);
    // 大小写不敏感（档位解析层大小写宽容口径）。
    assert_eq!(drift_level(3, "STRICT"), DriftLevel::Elevated);
    assert_eq!(drift_level(6, "Standard"), DriftLevel::Elevated);
}

#[test]
fn drift_level_off_is_always_none() {
    for streak in [0u32, 3, 6, 12, 18, 24, 1000] {
        assert_eq!(
            drift_level(streak, "off"),
            DriftLevel::None,
            "off @{streak}"
        );
        assert_eq!(
            drift_level(streak, "OFF"),
            DriftLevel::None,
            "OFF @{streak}"
        );
        assert_eq!(
            drift_level(streak, " off "),
            DriftLevel::None,
            " off @{streak}"
        );
    }
}

// ── should_require_approval ──

#[test]
fn approval_requires_drift_and_high_danger() {
    // 无漂移 = 永不（无论危级）。
    for danger in ["LOW", "MEDIUM", "HIGH", "CRITICAL", ""] {
        assert!(
            !should_require_approval(DriftLevel::None, danger),
            "None level must never escalate (danger={danger:?})"
        );
    }
    // 漂移达标 + HIGH/CRITICAL（大小写不敏感）= 升格。
    for danger in ["HIGH", "high", "High", "CRITICAL", "critical"] {
        assert!(
            should_require_approval(DriftLevel::Elevated, danger),
            "elevated must escalate {danger}"
        );
        assert!(
            should_require_approval(DriftLevel::Severe, danger),
            "severe must escalate {danger}"
        );
    }
    // 漂移达标但 MEDIUM/LOW/空 = 不升格（外科手术式）。
    for danger in ["LOW", "medium", "", "  "] {
        assert!(
            !should_require_approval(DriftLevel::Elevated, danger),
            "elevated must not escalate {danger:?}"
        );
    }
}

// ── plugin 漂移表读写 + cap 逐出 ──

#[test]
fn plugin_session_drift_roundtrip_and_zero_clears() {
    let plugin = make_plugin();
    assert_eq!(plugin.session_drift_of("sess-a"), 0);
    plugin.set_session_drift("sess-a", 7);
    assert_eq!(plugin.session_drift_of("sess-a"), 7);
    // 隔离：另一会话不受影响。
    assert_eq!(plugin.session_drift_of("sess-b"), 0);
    plugin.set_session_drift("sess-b", 3);
    assert_eq!(plugin.session_drift_of("sess-b"), 3);
    // 0 = 清除（remove 而非存 0——turn 开始清零路径）。
    plugin.set_session_drift("sess-a", 0);
    assert_eq!(plugin.session_drift_of("sess-a"), 0);
    assert_eq!(plugin.session_drift_of("sess-b"), 3);
}

#[test]
fn plugin_session_drift_cap_evicts() {
    let plugin = make_plugin();
    let cap = super::super::pipeline::SESSION_DRIFT_CAP;
    for i in 0..(cap + 16) {
        plugin.set_session_drift(&format!("sess-{i}"), i as u32);
    }
    // 旧键被任意逐出（顺序不保证），新键必在。
    assert_eq!(plugin.session_drift_of("sess-latest"), 0);
    plugin.set_session_drift("sess-latest", 42);
    assert_eq!(plugin.session_drift_of("sess-latest"), 42);
    // 总量 ≤ cap。
    let retained = (0..cap + 16)
        .filter(|i| plugin.session_drift_of(&format!("sess-{i}")) > 0)
        .count();
    assert!(retained <= cap, "retained {retained} must be <= cap {cap}");
}

#[test]
fn plugin_policy_security_level_snapshot() {
    // 未注入 = 空串 = basic 语义。
    let plugin = make_plugin();
    assert_eq!(plugin.policy_security_level(), "");
    let plugin = plugin.with_security_level(Some("strict".to_string()));
    assert_eq!(plugin.policy_security_level(), "strict");
    let plugin = plugin.with_security_level(None);
    assert_eq!(plugin.policy_security_level(), "");
}

// ── gate 端到端（无审批管理器环境） ──

#[test]
fn gate_zero_drift_is_pass_through() {
    let plugin = make_plugin();
    // 零漂移：HIGH 也放行（行为不变性——快路径不触 auditor）。
    assert_eq!(
        drift_escalation_gate(&plugin, "sess-x", "exec", "HIGH", None),
        None
    );
}

#[test]
fn gate_drift_low_danger_passes_through() {
    let plugin = make_plugin().with_security_level(Some("basic".to_string()));
    plugin.set_session_drift("sess-y", 20); // Severe
    // MEDIUM 不升格——不触审批（无审批管理器，若触审批会走 fail-closed
    // 返回 Some，断言 None 即证明没触）。
    assert_eq!(
        drift_escalation_gate(&plugin, "sess-y", "read_file", "MEDIUM", None),
        None
    );
}

#[test]
fn gate_off_level_never_escalates() {
    let plugin = make_plugin().with_security_level(Some("off".to_string()));
    plugin.set_session_drift("sess-z", 100);
    assert_eq!(
        drift_escalation_gate(&plugin, "sess-z", "exec", "CRITICAL", None),
        None
    );
}

#[test]
fn gate_drift_high_no_approval_channel_fails_closed() {
    // alert::tests 同款纪律：drift gate 触发即在审批判定前向进程级 alert
    // HUB 实发 PolicyDriftEscalation——与持锁断言 HUB 的测试互斥。
    let _serial = crate::alert::HUB_TEST_LOCK.lock();
    let plugin = make_plugin().with_security_level(Some("basic".to_string()));
    plugin.set_session_drift("sess-w", 12); // Elevated @basic
    let blocked = drift_escalation_gate(&plugin, "sess-w", "exec", "HIGH", None)
        .expect("elevated drift + HIGH must gate (fail-closed, no approval manager)");
    assert!(blocked.contains("POLICY ESCALATION"), "{blocked}");
    assert!(blocked.contains("Do NOT retry"), "{blocked}");
    // 未达阈值的同会话不拦。
    plugin.set_session_drift("sess-w", 11);
    assert_eq!(
        drift_escalation_gate(&plugin, "sess-w", "exec", "HIGH", None),
        None
    );
}

#[test]
fn gate_strict_threshold_escalates_earlier() {
    // 同款纪律：与持锁断言 HUB 的测试互斥（见 gate_drift_high_no_approval）。
    let _serial = crate::alert::HUB_TEST_LOCK.lock();
    let plugin = make_plugin().with_security_level(Some("strict".to_string()));
    plugin.set_session_drift("sess-s", 3);
    let blocked = drift_escalation_gate(&plugin, "sess-s", "exec", "CRITICAL", None)
        .expect("strict @3 must escalate");
    assert!(blocked.contains("POLICY ESCALATION"), "{blocked}");
}

// ── gate 审批裁决消费（BUG-20270101-013 回归锁） ──

/// 系统裁决（denied_system——超时/清理的常态化结果）经 drift 升格闸
/// 消费时，回灌按系统语义呈现（AUTO-DENIED BY SYSTEM），不得叙述成
/// 「USER REJECTED / the user declined」（伪造用户动作）。
#[test]
fn gate_system_denied_verdict_reports_system_semantics() {
    // gate 触发即实发 alert——与持锁断言 HUB 的测试互斥（同款纪律）。
    let _serial = crate::alert::HUB_TEST_LOCK.lock();
    struct MockSystemDeny;
    impl crate::auditor::ApprovalManager for MockSystemDeny {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<crate::auditor::ApprovalVerdict, String> {
            Ok(crate::auditor::ApprovalVerdict::denied_system(
                "审批超时自动拒绝",
            ))
        }
    }
    let plugin = make_plugin().with_security_level(Some("basic".to_string()));
    plugin
        .auditor()
        .set_approval_manager(std::sync::Arc::new(MockSystemDeny));
    plugin.set_session_drift("sess-sys", 12); // Elevated @basic
    let blocked = drift_escalation_gate(&plugin, "sess-sys", "exec", "HIGH", None)
        .expect("elevated drift + HIGH must gate");
    assert!(
        blocked.contains("POLICY ESCALATION — AUTO-DENIED BY SYSTEM"),
        "系统裁决必须按系统语义回灌: {blocked}"
    );
    assert!(blocked.contains("审批超时自动拒绝"), "{blocked}");
    assert!(
        !blocked.contains("USER REJECTED") && !blocked.contains("the user declined"),
        "系统裁决不得叙述成用户拒绝: {blocked}"
    );
}
