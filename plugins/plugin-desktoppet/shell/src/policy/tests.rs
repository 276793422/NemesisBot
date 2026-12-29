//! 监督决策的纯函数面测试（退避 / 熔断 / 存活判定 / 裁决表 / 闸与拦截）。

use std::time::Duration;

use super::*;

#[test]
fn phase_wire_names_are_snake_case_and_round_trip() {
    for phase in Phase::ALL {
        let wire = serde_json::to_value(phase).unwrap();
        assert_eq!(wire.as_str().unwrap(), phase.wire_name());
        assert!(
            phase
                .wire_name()
                .chars()
                .all(|c| c.is_ascii_lowercase() || c == '_'),
            "wire 名须是 snake_case：{}",
            phase.wire_name()
        );
        let back: Phase = serde_json::from_value(wire).unwrap();
        assert_eq!(back, phase);
        assert!(!phase.label().is_empty());
    }
    // 十个阶段的人话名互不重复（面板 / 日志靠它区分）
    let mut labels: Vec<&str> = Phase::ALL.iter().map(Phase::label).collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), Phase::ALL.len());
}

#[test]
fn backoff_ladder_climbs_and_caps() {
    assert_eq!(backoff_secs(0), 1);
    assert_eq!(backoff_secs(1), 1);
    assert_eq!(backoff_secs(2), 2);
    assert_eq!(backoff_secs(3), 4);
    assert_eq!(backoff_secs(6), 30);
    assert_eq!(backoff_secs(50), 30);
}

#[test]
fn give_up_counts_from_three() {
    assert!(!gives_up(0));
    assert!(!gives_up(2));
    assert!(gives_up(3));
    // 熔断线之下退避阶梯只走得到前两档——「首败 1 秒、再败 2 秒、三败停手」
    assert_eq!(GIVE_UP_AFTER, 3);
}

#[test]
fn early_death_boundary_is_exclusive() {
    assert!(early_death(Duration::ZERO));
    assert!(early_death(STABLE_AFTER - Duration::from_millis(1)));
    assert!(!early_death(STABLE_AFTER));
    assert!(!early_death(Duration::from_secs(3600)));
    assert_eq!(failures_after_loss(1, Duration::from_secs(3)), 2);
    assert_eq!(failures_after_loss(2, Duration::from_secs(30)), 0);
    assert_eq!(failures_after_loss(u32::MAX, Duration::ZERO), u32::MAX);
}

#[test]
fn clean_exit_code_is_user_stop() {
    // 退出码 0（clean_exit_desc 的观察描述）= 用户关闭
    assert!(is_user_stop(Some(clean_exit_desc())));
    assert_eq!(clean_exit_desc(), "退出码 0");
    // 其余（非 0 退出码 / 无描述的进程消失）= 崩溃类
    assert!(!is_user_stop(Some("退出码 1")));
    assert!(!is_user_stop(Some("退出码 -1073741819")));
    assert!(!is_user_stop(None));
    assert!(!is_user_stop(Some("")));
}

#[test]
fn request_verdict_table() {
    assert_eq!(request_verdict(Phase::Running), RequestVerdict::Go);
    assert_eq!(request_verdict(Phase::Starting), RequestVerdict::Starting);
    assert_eq!(request_verdict(Phase::Backoff), RequestVerdict::Starting);
    // 带细节槽的阶段：运行期记录的 last_error 要进人话原因
    for phase in [
        Phase::GaveUp,
        Phase::ExecutorMissing,
        Phase::ExecutorIncompatible,
    ] {
        assert_eq!(request_verdict(phase), RequestVerdict::Refused, "{phase:?}");
        let reason = refused_reason(phase, Some("细节"));
        assert!(
            reason.contains("细节"),
            "{phase:?} 的拒绝原因应带细节：{reason}"
        );
        let bare = refused_reason(phase, None);
        assert!(!bare.is_empty() && !bare.contains("："), "{phase:?} {bare}");
    }
    // 固定文案阶段：细节不进（待机 / 用户关闭 / 无桌面 / 停机的解释本身是完整的）
    for phase in [
        Phase::Standby,
        Phase::UserStopped,
        Phase::Unavailable,
        Phase::Stopped,
    ] {
        assert_eq!(request_verdict(phase), RequestVerdict::Refused, "{phase:?}");
        let reason = refused_reason(phase, Some("细节"));
        assert!(!reason.is_empty(), "{phase:?}");
        let bare = refused_reason(phase, None);
        assert_eq!(reason, bare, "{phase:?} 固定文案不应被细节改写");
    }
    assert_eq!(refused_reason(Phase::Running, Some("x")), "");
    // 空白细节不挂冒号
    let blank = refused_reason(Phase::GaveUp, Some("  "));
    assert!(!blank.contains("："), "{blank}");
}

#[test]
fn launch_verdict_table() {
    assert_eq!(
        launch_verdict(Phase::Running),
        LaunchVerdict::AlreadyRunning
    );
    assert_eq!(launch_verdict(Phase::Starting), LaunchVerdict::Starting);
    assert_eq!(launch_verdict(Phase::Backoff), LaunchVerdict::Starting);
    // 待机 = 唤出的解法目标之一（不自动拉起，等人唤出）
    assert_eq!(launch_verdict(Phase::Standby), LaunchVerdict::Relaunch);
    assert_eq!(launch_verdict(Phase::UserStopped), LaunchVerdict::Relaunch);
    assert_eq!(launch_verdict(Phase::GaveUp), LaunchVerdict::Relaunch);
    // 执行体缺席 / 不兼容：人点一次就重新定位 + 重新预检（刚放进去的执行体、
    // 预检撞上机器瞬时卡顿——都该再试一次，而不是只能重启网关）
    assert_eq!(
        launch_verdict(Phase::ExecutorMissing),
        LaunchVerdict::Relaunch
    );
    assert_eq!(
        launch_verdict(Phase::ExecutorIncompatible),
        LaunchVerdict::Relaunch
    );
    assert_eq!(launch_verdict(Phase::Unavailable), LaunchVerdict::Refused);
    assert_eq!(launch_verdict(Phase::Stopped), LaunchVerdict::Refused);
    // 失败态 = 唤出受理之后还会停回来的终局：熔断 / 执行体缺席或不兼容 /
    // 无桌面 / 已停机（工具面靠它如实回「这次没起来」）。UserStopped 与
    // Standby 是唤出的解法目标、Starting/Backoff 还在路上、Running 已在位
    // ——都不算
    for phase in [
        Phase::GaveUp,
        Phase::ExecutorMissing,
        Phase::ExecutorIncompatible,
        Phase::Unavailable,
        Phase::Stopped,
    ] {
        assert!(launch_failed(phase), "{phase:?} 应是唤出失败的终局");
    }
    for phase in [
        Phase::Running,
        Phase::Starting,
        Phase::Backoff,
        Phase::Standby,
        Phase::UserStopped,
    ] {
        assert!(!launch_failed(phase), "{phase:?} 不应算唤出失败");
    }
}

#[test]
fn ui_only_gate_and_blocked_config_key() {
    assert!(ui_only_allowed("ui-direct"));
    assert!(!ui_only_allowed("web"));
    assert!(!ui_only_allowed("plugin-ui"));
    assert!(!ui_only_allowed(""));
    assert_eq!(UI_ONLY_TOOLS, &["launch", "quit", "auto_start"]);
    assert!(is_ui_only_tool("launch"));
    assert!(is_ui_only_tool("quit"));
    assert!(is_ui_only_tool("auto_start"));
    assert!(!is_ui_only_tool("act"));
    assert!(!is_ui_only_tool(""));
    assert!(blocked_config_key("auto_run"));
    assert!(blocked_config_key(" auto_run "));
    assert!(!blocked_config_key("autonomy"));
    assert!(!blocked_config_key("auto_run_x"));
}

#[test]
fn act_life_or_death_gate_spares_the_autonomy_switch() {
    // BUG-20261230-005：act 的生死闸只拦 launch / quit。工具名清单里的
    // auto_start（随网关自动拉起）与动作词表里的 auto_start（自主模式
    // 开关）同名不同物，闸必须分清单
    assert_eq!(UI_ONLY_ACT_ACTIONS, &["launch", "quit"]);
    assert!(is_ui_only_act_action("launch"));
    assert!(is_ui_only_act_action("quit"));
    assert!(!is_ui_only_act_action("auto_start"));
    assert!(!is_ui_only_act_action("auto_stop"));
    assert!(!is_ui_only_act_action("say"));
    assert!(!is_ui_only_act_action(""));
    // 两份清单分工互证：工具清单的正主不该被动作闸拦，反之亦然
    assert!(is_ui_only_tool("auto_start"));
    assert!(!is_ui_only_act_action("auto_start"));
}

#[test]
fn auto_launch_phases_are_exactly_the_operational_ones() {
    for phase in Phase::ALL {
        let expect = matches!(
            phase,
            Phase::Starting | Phase::Running | Phase::Backoff | Phase::ExecutorMissing
        );
        assert_eq!(phase.auto_launches(), expect, "{phase:?}");
    }
}

#[test]
fn production_timing_is_well_ordered() {
    let t = Timing::default();
    assert!(
        t.probe_state_timeout > Duration::from_secs(2),
        "桌宠服务线程 2 秒才回 timeout 帧，探测等待必须更长"
    );
    assert!(
        t.handshake_wait < Duration::from_secs(15),
        "托管桌宠 15 秒内没有监督者会自退，握手等待必须留出接管余量"
    );
    assert!(
        t.successor_wait > Duration::from_secs(3),
        "崩溃兜底 3 秒后才拉后继"
    );
    assert!(
        t.state_poll_interval <= Duration::from_secs(5),
        "状态轮询兼死亡探针（无句柄桌宠），检出要快于 quit 工具的等待窗口"
    );
    assert!(
        t.quit_kill_wait > t.state_poll_interval,
        "quit 的等待窗口必须盖住至少一次状态轮询（退出观察靠轮询发现链路消失）"
    );
    assert!(t.tool_start_wait >= t.handshake_wait);
    assert!(
        t.tool_start_wait >= t.precheck_timeout + t.handshake_wait,
        "唤出要等得到确定结局：等得盖住一次完整拉起（预检 + 等上线）"
    );
    assert!(t.reprobe_step < t.slow_poll);
    assert!(t.user_stop_watch > t.reprobe_step);
    assert!(t.user_stop_watch < t.slow_poll);
    assert_eq!(t.backoff_unit, Duration::from_secs(1), "退避阶梯按秒计");
    for d in [
        t.handshake_wait,
        t.handshake_poll,
        t.probe_state_timeout,
        t.command_timeout,
        t.event_tick,
        t.state_poll_interval,
        t.successor_wait,
        t.reprobe_step,
        t.slow_poll,
        t.user_stop_watch,
        t.precheck_timeout,
        t.stop_wait,
        t.estop_stop_timeout,
        t.tool_start_wait,
        t.quit_kill_wait,
        t.backoff_unit,
    ] {
        assert!(!d.is_zero(), "时序参数不允许 0（0 超时 = 永久阻塞）");
    }
}
