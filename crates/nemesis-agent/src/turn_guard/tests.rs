use super::*;

/// ⑥ The signature counter is NOT reset by intervening successes — this is
/// the exact scenario the plan calls out (edit→build→edit→build).
#[test]
fn alternating_loop_accumulates_across_successes() {
    let mut g = TurnGuard::new();
    let err = "Error: error[E0432]: unresolved import `winapi::user32`";
    assert!(g.record_tool_outcome("exec", Some(err)).is_none()); // count 1
    // Intervening success on a DIFFERENT tool must not reset exec's counter.
    assert!(g.record_tool_outcome("edit_file", None).is_none());
    assert!(g.record_tool_outcome("exec", Some(err)).is_none()); // count 2
    // Third identical failure → nudge.
    let nudge = g.record_tool_outcome("exec", Some(err));
    assert!(nudge.is_some());
    let nudge = nudge.unwrap();
    assert!(nudge.contains("loop guard"));
    assert!(nudge.contains("exec"));
}

/// ⑥ Genuinely-different errors do NOT accumulate together — fixing one
/// lint exposes the next, each is its own signature.
#[test]
fn alternating_loop_different_errors_dont_accumulate() {
    let mut g = TurnGuard::new();
    assert!(
        g.record_tool_outcome("exec", Some("Error: error[E0432]: a"))
            .is_none()
    );
    assert!(
        g.record_tool_outcome("exec", Some("Error: error[E0425]: b"))
            .is_none()
    );
    // seen again → its own count is 2 (not 3), still no nudge.
    assert!(
        g.record_tool_outcome("exec", Some("Error: error[E0432]: a"))
            .is_none()
    );
}

#[test]
fn successes_never_nudge() {
    let mut g = TurnGuard::new();
    for _ in 0..10 {
        assert!(g.record_tool_outcome("read_file", None).is_none());
    }
}

/// ⑥ Escalation: up to 23 cumulative identical failures there's only a
/// nudge (intervention ladder -); at 24 the hard-stop fires (terminal
/// card via check_escalation).
#[test]
fn alternating_loop_escalates_after_hard_stop_threshold() {
    let mut g = TurnGuard::new();
    let err = "Error: build failed: unresolved import";
    // Failures 1-23: no escalation (nudge fires from 3, tested elsewhere).
    for _ in 0..23 {
        g.record_tool_outcome("exec", Some(err));
        assert!(
            g.escalation_check().is_none(),
            "no escalation before hard-stop threshold"
        );
    }
    // 24th failure → escalation fires.
    g.record_tool_outcome("exec", Some(err));
    let stop = g.escalation_check().expect("escalation at 24th failure");
    assert!(stop.contains("exec"));
    assert!(stop.contains("无法打破"));
}

/// ⑥ Escalation survives intervening successes — the cumulative counter
/// (unlike storm's consecutive counter) is NOT reset, so an alternating
/// edit(ok)→build(fail) loop still escalates.
#[test]
fn escalation_survives_intervening_successes() {
    let mut g = TurnGuard::new();
    let err = "Error: timeout";
    for _ in 0..24 {
        g.record_tool_outcome("exec", Some(err));
        g.record_tool_outcome("edit_file", None); // success, does not reset ⑥
    }
    assert!(g.escalation_check().is_some());
}

/// escalating_signature exposes the hard-stopped (sig, count); both
/// escalation_check and escalation_message derive from the same text, and
/// clear_signature removes exactly one signature (the terminal-card approve
/// path) while leaving other stuck loops' cumulative evidence intact.
#[test]
fn escalating_signature_and_clear_signature() {
    let mut g = TurnGuard::new();
    let err_a = "Error: build failed: unresolved import";
    let err_b = "Error: test failed: assert_eq";
    for _ in 0..24 {
        g.record_tool_outcome("exec", Some(err_a));
    }
    // At threshold: signature carries the raw key and the count.
    let (sig, count) = g.escalating_signature().expect("at hard-stop threshold");
    assert_eq!(count, 24);
    assert!(sig.starts_with("exec\x00"), "sig is the raw key: {}", sig);
    // Derivation consistency: escalation_check text == escalation_message(sig).
    let checked = g.escalation_check().expect("check derives from signature");
    assert_eq!(checked, TurnGuard::escalation_message(&sig, count));

    // A second stuck signature exists alongside; clearing the first leaves it.
    for _ in 0..24 {
        g.record_tool_outcome("cargo_test", Some(err_b));
    }
    g.clear_signature(&sig);
    assert!(
        g.escalating_signature().is_some(),
        "other stuck signature survives the clear"
    );
    // The cleared signature restarts from zero — a fresh failure is 1, far
    // from the threshold (approve = re-count, not permanent exemption).
    g.record_tool_outcome("exec", Some(err_a));
    let (_, count) = g.escalating_signature().expect("other sig still at 24");
    assert_eq!(count, 24, "the surviving signature's count is untouched");
    // Its identity is the cargo_test one, not a resurrected exec one.
    let (sig2, _) = g.escalating_signature().unwrap();
    assert!(sig2.starts_with("cargo_test\x00"));
    g.clear_signature(&sig2);
    assert!(g.escalating_signature().is_none());
    assert!(g.escalation_check().is_none());
}

/// 循环干预阶梯：阶梯级别是累计次数的纯函数——3-5 次=
/// （原文案逐字节保留）、6-11=（换方法）、12-17=（换路径/分解）、
/// 18-23=（绕过+记录缺口）。边界值逐一钉死（含换级首拍）。
/// 隔次插入其他工具的成功破开 ④ 连败链（storm nudge 优先级更高会盖掉
/// 阶梯文案），让 ⑥ 累计计数的阶梯文案显形——与真实 edit(ok)→build(fail)
/// 交替形态同构。
#[test]
fn alternating_nudge_ladder_levels_are_pure_function_of_count() {
    let err = "Error: build failed: unresolved import";
    let nudge_at = |count: u32| {
        let mut g = TurnGuard::new();
        for _ in 0..(count - 1) {
            g.record_tool_outcome("exec", Some(err));
            g.record_tool_outcome("edit_file", None); // 破连败链，不清 ⑥ 累计
        }
        g.record_tool_outcome("exec", Some(err))
            .expect("nudge fires from 3")
    };

    // （3-5）：原文案（byte-identical 契约，锚定原 nudge 的关键短语）。
    for count in [3u32, 4, 5] {
        let nudge = nudge_at(count);
        assert!(
            nudge.contains("根因可能在别处"),
            "L0 keeps the original nudge text (count={count}): {nudge}"
        );
        assert!(
            nudge.contains(&format!("已 {count} 次")),
            "L0 carries the count (count={count}): {nudge}"
        );
    }
    // （6-11）：换方法。
    for count in [6u32, 11] {
        let nudge = nudge_at(count);
        assert!(
            nudge.contains("换一个工具、换一条命令或换一种完全不同的实现方式"),
            "L1 = switch method (count={count}): {nudge}"
        );
    }
    // （12-17）：换路径/分解。
    for count in [12u32, 17] {
        let nudge = nudge_at(count);
        assert!(
            nudge.contains("换一条根本不同的实现路径，或把任务分解成更小的子步骤"),
            "L2 = switch path / decompose (count={count}): {nudge}"
        );
    }
    // （18-23）：绕过 + 记录缺口。
    for count in [18u32, 23] {
        let nudge = nudge_at(count);
        assert!(
            nudge.contains("绕过该阻塞点完成其余能完成的工作"),
            "L3 = bypass + record gap (count={count}): {nudge}"
        );
        assert!(
            nudge.contains("不要再次重试同一调用"),
            "L3 forbids retrying (count={count}): {nudge}"
        );
    }
}

#[test]
fn signature_strips_error_prefix() {
    // "Error:" and "Tool error:" prefixes should not leak into the sig
    // (so a retry-emitted error and the original compare equal).
    let s1 = error_signature("exec", "Error: boom: details");
    let s2 = error_signature("exec", "boom: details");
    assert_eq!(s1, s2);
}

#[test]
fn indicates_error_detects_exit_code_prefix() {
    use super::tool_result_indicates_error;
    assert!(tool_result_indicates_error("Error: boom"));
    assert!(tool_result_indicates_error("Tool error: bad args"));
    // ExecTool non-zero-exit format (the original stuck case).
    assert!(tool_result_indicates_error(
        "Exit code: 101\nstdout: \nstderr: error[E0432]: x"
    ));
    // ExecTool timeout-kill format (`Ok("Command timed out …")` — the third
    // exec failure shape per `loop_tools::exec_output_passed`). Missing here,
    // a hung-command loop (interactive prompt wait, long test suite) looks
    // like a stream of successes to the guards / WAL / observer / Forge.
    assert!(tool_result_indicates_error(
        "Command timed out after 30 seconds. Partial output:\nstderr (tail):\nerror: test hung"
    ));
    // Genuine success.
    assert!(!tool_result_indicates_error("compilation successful"));
    assert!(!tool_result_indicates_error("File edited: /a/b.rs"));
}

#[test]
fn signature_skips_exec_boilerplate_to_actual_error() {
    // Two DIFFERENT build errors must get distinct signatures so that
    // fix-one-expose-next progress is not a false-positive loop. The sig
    // skips "Exit code:" / "stdout:" / "stderr:" headers.
    let s1 = error_signature(
        "exec",
        "Exit code: 101\nstdout: \nstderr: error[E0432]: unresolved import `winapi::user32`",
    );
    let s2 = error_signature(
        "exec",
        "Exit code: 101\nstdout: \nstderr: error[E0425]: cannot find function `MessageBoxA`",
    );
    assert_ne!(s1, s2, "distinct build errors must not collide");
    assert!(s1.contains("E0432"));
    assert!(s2.contains("E0425"));
}

/// ⑦ Two retries, then give up on the third degenerate answer.
#[test]
fn empty_final_answer_retries_then_gives_up() {
    let mut g = TurnGuard::new();
    assert!(matches!(
        g.check_final_answer(""),
        FinalAnswerVerdict::RetryWithNudge(_)
    ));
    assert!(matches!(
        g.check_final_answer("   \n  "),
        FinalAnswerVerdict::RetryWithNudge(_)
    ));
    assert!(matches!(
        g.check_final_answer(""),
        FinalAnswerVerdict::GiveUp(_)
    ));
}

#[test]
fn non_empty_final_answer_accepted() {
    let mut g = TurnGuard::new();
    assert!(matches!(
        g.check_final_answer("hello"),
        FinalAnswerVerdict::Accept
    ));
    assert!(matches!(
        g.check_final_answer("  x  "),
        FinalAnswerVerdict::Accept
    ));
    // Accept does not consume a retry budget.
    assert!(matches!(
        g.check_final_answer("again"),
        FinalAnswerVerdict::Accept
    ));
}

/// ④ Storm fires on the Nth CONSECUTIVE identical failure, and the nudge is
/// preferred over the ⑥ alternating nudge when both apply.
#[test]
fn storm_fires_on_consecutive_identical_failure() {
    let mut g = TurnGuard::new();
    let err = "Error: connection refused";
    assert!(g.record_tool_outcome("exec", Some(err)).is_none()); // storm 1
    assert!(g.record_tool_outcome("exec", Some(err)).is_none()); // storm 2
    let nudge = g.record_tool_outcome("exec", Some(err)); // storm 3
    assert!(nudge.is_some());
    // Storm nudge mentions "连续" (consecutive), the alternating one does not.
    assert!(nudge.unwrap().contains("连续"));
}

/// ④ A success between failures resets the storm run (consecutive broken),
/// but NOT the ⑥ cumulative counter.
#[test]
fn storm_resets_on_success_but_alternating_does_not() {
    let mut g = TurnGuard::new();
    let err = "Error: timeout";
    assert!(g.record_tool_outcome("exec", Some(err)).is_none()); // alt 1, storm 1
    assert!(g.record_tool_outcome("exec", Some(err)).is_none()); // alt 2, storm 2
    assert!(g.record_tool_outcome("exec", None).is_none()); // success → storm reset, alt stays 2
    // 3rd cumulative failure (storm run is only 1 long now after the reset):
    // alt hits 3 → nudge, but storm does not fire.
    let nudge = g.record_tool_outcome("exec", Some(err)); // alt 3, storm 1
    assert!(nudge.is_some());
    // Storm didn't fire (run only 1 long), so the nudge is the alternating
    // one — no "连续" wording.
    assert!(!nudge.unwrap().contains("连续"));
}

/// ⑤ Repeat-success: a write-like tool succeeding with identical args
/// nudges past the threshold; non-write tools are ignored.
#[test]
fn repeat_success_nudges_on_identical_writes() {
    let mut g = TurnGuard::new();
    let args = r#"{"path":"a.rs","new_text":"x"}"#;
    // Threshold is 2 → allowed counts are 1 and 2; the 3rd nudges.
    assert!(g.record_write_success("edit_file", args).is_none());
    assert!(g.record_write_success("edit_file", args).is_none());
    let nudge = g.record_write_success("edit_file", args);
    assert!(nudge.is_some());
    assert!(nudge.unwrap().contains("edit_file"));

    // Non-write tools never nudge.
    for _ in 0..5 {
        assert!(g.record_write_success("read_file", args).is_none());
    }
}

/// 写类成功置位 `had_writes`（预算暂停探针
/// 触发闸）；读类不置位；新 guard 初始 false。
#[test]
fn had_writes_tracks_write_like_successes_only() {
    let mut g = TurnGuard::new();
    assert!(!g.had_writes(), "新 guard 未写");

    // 读类成功不置位。
    assert!(
        g.record_write_success("read_file", r#"{"path":"a.rs"}"#)
            .is_none()
    );
    assert!(!g.had_writes(), "read_file 不算写");

    // 写类成功置位（且重复写 nudge 不影响置位语义）。
    assert!(
        g.record_write_success("edit_file", r#"{"path":"a.rs"}"#)
            .is_none()
    );
    assert!(g.had_writes(), "edit_file 成功即写");
}

/// ⑤ Whitespace-only differences in args do not bypass the guard.
#[test]
fn repeat_success_canonicalizes_whitespace() {
    let mut g = TurnGuard::new();
    assert!(
        g.record_write_success("write_file", "{ \"a\": 1 }")
            .is_none()
    );
    assert!(g.record_write_success("write_file", "{\"a\":1}").is_none());
    // Third call (semantically identical) nudges.
    assert!(
        g.record_write_success("write_file", " {\"a\": 1} ")
            .is_some()
    );
}

/// ⑧ Two near-identical consecutive contents nudge; a different content resets.
#[test]
fn text_repetition_nudges_then_resets() {
    let mut g = TurnGuard::new();
    let a = "我已经检查了文件，发现问题是依赖配置不对，需要修改 Cargo.toml。";
    // First round: establishes baseline, no nudge.
    assert!(g.check_text_repetition(a).is_none());
    // Second round: near-identical → nudge.
    let a2 = "我已经检查了文件，发现问题是依赖配置不对，需要修改 Cargo.toml 哦。";
    assert!(g.check_text_repetition(a2).is_some());
    // A clearly different content resets the streak (no nudge).
    assert!(
        g.check_text_repetition("完全不同的一句新内容，开始新任务。")
            .is_none()
    );
}

/// ⑧ Empty content is ignored (does not establish a baseline).
#[test]
fn text_repetition_ignores_empty() {
    let mut g = TurnGuard::new();
    assert!(g.check_text_repetition("").is_none());
    assert!(g.check_text_repetition("   ").is_none());
    // No baseline was set, so the first real content does not nudge.
    assert!(g.check_text_repetition("hello world").is_none());
}

/// ⑧ similarity sanity checks.
#[test]
fn similarity_basics() {
    assert_eq!(similarity("", ""), 1.0);
    assert_eq!(similarity("abcdefg", "abcdefg"), 1.0);
    assert!(
        similarity(
            "completely different content one",
            "totally unrelated text two"
        ) < 0.4
    );
}

/// ⑤′ Read-side repeat: a read-like tool succeeding with identical args
/// nudges from the 3rd call on; 2 calls stay silent. Write-like tools are not
/// counted here (⑤ owns them with its own threshold).
#[test]
fn test_read_side_repeat_success_nudge() {
    let mut g = TurnGuard::new();
    let args = r#"{"pattern":"foo","path":"src"}"#;
    // Threshold is 3 → calls 1 and 2 are silent…
    assert!(g.record_read_success("grep", args).is_none());
    assert!(g.record_read_success("grep", args).is_none());
    // …the 3rd nudges.
    let nudge = g.record_read_success("grep", args);
    assert!(nudge.is_some());
    let text = nudge.unwrap();
    assert!(text.contains("grep"));
    // Softer wording than the write-side nudge: no "确认结果（读回 / 测试）",
    // the ask is re-consume / change query / conclude.
    assert!(text.contains("重读上一次的结果"));

    // Different args reset nothing but count separately (no nudge).
    assert!(
        g.record_read_success("grep", r#"{"pattern":"bar","path":"src"}"#)
            .is_none()
    );

    // Write-like tools are ignored by the read side entirely (⑤ owns them).
    for _ in 0..5 {
        assert!(g.record_read_success("write_file", args).is_none());
    }
}

/// ⑤′ Read-side and write-side counters are independent maps: interleaved
/// read/write calls with the same tool-name shape never cross-contaminate.
#[test]
fn test_read_side_counts_independent_of_write_side() {
    let mut g = TurnGuard::new();
    let args = r#"{"path":"a.rs"}"#;
    // Two reads (below read threshold) then a write — the write still uses the
    // write-side counter and does not see the reads.
    assert!(g.record_read_success("read_file", args).is_none());
    assert!(g.record_read_success("read_file", args).is_none());
    // read_file is NOT in WRITE_LIKE_TOOLS, so the write side ignores it; the
    // two sides only overlap on disjoint tool sets, verified here.
    assert!(g.record_write_success("read_file", args).is_none());
    // And a genuinely write-like tool is invisible to the read side.
    assert!(g.record_read_success("edit_file", args).is_none());
}

/// P2A：escalation 文案必须以稳定前缀 [`ESCALATION_MARKER`]
/// 开头——集群 worker 侧按此前缀识别「升级停轮」交付并按失败上报
/// （fail_class=escalation），跨 crate 识别依赖此前缀不被改写。
#[test]
fn test_escalation_message_carries_stable_marker_prefix() {
    let msg = TurnGuard::escalation_message("exec\x00boom", 6);
    assert!(
        msg.starts_with(ESCALATION_MARKER),
        "escalation 文案必须以 ESCALATION_MARKER 开头: {msg}"
    );
    assert!(msg.contains("exec"));
    assert!(msg.contains("6"));
}

/// （扩展计划）：带收据的成功 = 正常路径（无 nudge、收据入环、
/// escalation 不触发）。
#[test]
fn verified_success_is_normal() {
    let mut g = TurnGuard::new();
    for i in 0..ALTERNATING_LOOP_HARD_STOP {
        assert!(
            g.record_tool_outcome_verified("exec", None, Some(("nmb-receipt-1-abc", i as u64)))
                .is_none()
        );
    }
    assert!(g.escalation_check().is_none());
    assert_eq!(g.receipt_count(), ALTERNATING_LOOP_HARD_STOP as usize);
}

/// 无收据的"成功"（谎报/绕过执行点注入）= 合成失败签名——每次
/// 返回 nudge，累计到硬停阈值触发 escalation。
#[test]
fn unverified_success_synthesizes_failure_and_escalates() {
    let mut g = TurnGuard::new();
    for i in 1..ALTERNATING_LOOP_HARD_STOP {
        let nudge = g.record_tool_outcome_verified("exec", None, None);
        assert!(nudge.is_some(), "synthetic nudge at call {i}");
        assert!(
            g.escalation_check().is_none(),
            "no escalation before hard-stop (call {i})"
        );
    }
    // 第 6 次：escalation 触发，签名指向该工具 + 收据缺失标记。
    assert!(g.record_tool_outcome_verified("exec", None, None).is_some());
    let (sig, count) = g.escalating_signature().expect("escalation at hard-stop");
    assert_eq!(count, ALTERNATING_LOOP_HARD_STOP);
    assert!(sig.contains("exec"));
    assert!(sig.contains(RECEIPT_MISSING_MARKER));
}

/// 收据环 cap 32 FIFO 驱逐——入 37 张只留最新 32 张。
#[test]
fn receipt_ring_cap_evicts_oldest() {
    let mut g = TurnGuard::new();
    for i in 0..RECEIPT_RING_CAP + 5 {
        g.record_tool_outcome_verified(
            "exec",
            None,
            Some((format!("nmb-receipt-{i}-sig").as_str(), i as u64)),
        );
    }
    assert_eq!(g.receipt_count(), RECEIPT_RING_CAP);
}

/// 失败结果照旧入账（收据存在不影响失败语义），混合路径不串扰。
#[test]
fn verified_failure_uses_existing_semantics() {
    let mut g = TurnGuard::new();
    let err = "Error: boom";
    assert!(
        g.record_tool_outcome_verified("exec", Some(err), Some(("nmb-receipt-1-x", 1)))
            .is_none()
    );
    assert!(
        g.record_tool_outcome_verified("exec", Some(err), None)
            .is_none()
    );
    // 失败不要求收据，也不入环。
    assert_eq!(g.receipt_count(), 1);
    assert!(g.escalating_signature().is_none());
}

// ---------------------------------------------------------------------------
// wave5 补充：⑧ 文本重复连续第二次 nudge（升级臂 290）+ similarity 短串
// 空 shingle 集边界（401）。
// ---------------------------------------------------------------------------

#[test]
fn text_repetition_third_consecutive_still_nudges() {
    let mut g = TurnGuard::new();
    let base = "我已经检查了文件，发现问题是依赖配置不对，需要修改 Cargo.toml。";
    assert!(g.check_text_repetition(base).is_none());
    let a2 = "我已经检查了文件，发现问题是依赖配置不对，需要修改 Cargo.toml 哦。";
    assert!(g.check_text_repetition(a2).is_some());
    // 仍近似 → 同级文案逐次重现（⑧ 无计数阶梯，第三轮不升级）。
    let a3 = "我已经检查了文件，发现问题是依赖配置不对，需要修改 Cargo.toml 呀。";
    assert!(g.check_text_repetition(a3).is_some());
}

#[test]
fn similarity_short_strings_have_empty_shingle_sets() {
    // 两个都短于 n-gram 窗口 → shingle 集全空 → 并集 0 → 0.0。
    assert_eq!(similarity("ab", "cd"), 0.0);
}

// ---------------------------------------------------------------------------
// （引入）：guard_events 计数——本轮守卫事件
// 总数（`finalize_turn` 落账用）。判定未触发不计数；六类触发点各自 +1。
// ---------------------------------------------------------------------------

#[test]
fn guard_events_count_triggers_not_clean_checks() {
    let mut g = TurnGuard::new();
    assert_eq!(g.guard_event_count(), 0);

    // 干净路径（无判定触发）：不计。
    assert!(g.record_tool_outcome("read_file", None).is_none());
    assert!(
        g.record_read_success("read_file", "{\"path\":\"a.rs\"}")
            .is_none()
    );
    assert_eq!(g.guard_event_count(), 0);
    assert!(matches!(
        g.check_final_answer("正常答复"),
        FinalAnswerVerdict::Accept
    ));
    assert_eq!(g.guard_event_count(), 0);

    // 失败环 nudge：+1（nudge 阈值 3——前两次失败只入环不计，nudge 才算事件）。
    let err = "Error: build failed: unresolved import";
    g.record_tool_outcome("exec", Some(err));
    g.record_tool_outcome("exec", Some(err));
    assert_eq!(g.guard_event_count(), 0);
    assert!(g.record_tool_outcome("exec", Some(err)).is_some());
    assert_eq!(g.guard_event_count(), 1);

    // 空答复重试：+1（未到 GiveUp 阈值）。
    assert!(matches!(
        g.check_final_answer("   "),
        FinalAnswerVerdict::RetryWithNudge(_)
    ));
    assert_eq!(g.guard_event_count(), 2);
}

#[test]
fn guard_events_each_trigger_class_counts_once() {
    let mut g = TurnGuard::new();
    // 写重复 nudge（⑤ 阈值 2：第 3 次同参成功才 nudge）——前两次干净不计。
    let wargs = "{\"path\":\"a.rs\",\"content\":\"x\"}";
    assert!(g.record_write_success("write_file", wargs).is_none());
    assert!(g.record_write_success("write_file", wargs).is_none());
    assert_eq!(g.guard_event_count(), 0);
    assert!(g.record_write_success("write_file", wargs).is_some());
    assert_eq!(g.guard_event_count(), 1);

    // 读风暴（⑤′ 阈值 3：第 3 次同参起每次 nudge，每次计一格）。
    let rargs = "{\"path\":\"same.rs\"}";
    let mut read_nudges = 0;
    for _ in 0..5 {
        if g.record_read_success("read_file", rargs).is_some() {
            read_nudges += 1;
        }
    }
    assert_eq!(read_nudges, 3, "reads 3/4/5 nudge");
    assert_eq!(g.guard_event_count(), 1 + 3);
}

/// #41 通用授权决策器：`max_failure_streak` = turn 内最坏签名连击数。
#[test]
fn max_failure_streak_tracks_worst_signature() {
    let mut g = TurnGuard::new();
    assert_eq!(g.max_failure_streak(), 0, "no failures = 0");
    let err_a = "Error: error[E0432]: a";
    let err_b = "Error: error[E0425]: b";
    assert!(g.record_tool_outcome("exec", Some(err_a)).is_none());
    assert!(g.record_tool_outcome("exec", Some(err_a)).is_none());
    // 另一签名 1 次——最坏值仍取 2。
    assert!(g.record_tool_outcome("grep", Some(err_b)).is_none());
    assert_eq!(g.max_failure_streak(), 2);
    // 最坏签名再 +1。
    assert!(g.record_tool_outcome("exec", Some(err_a)).is_some()); // 阈值 3 nudge
    assert_eq!(g.max_failure_streak(), 3);
    // 清零单一签名后回落到次坏。
    let (sig, _) = g
        .fail_freq
        .iter()
        .find(|(s, c)| **c >= 3 && s.split('\x00').next() == Some("exec"))
        .map(|(s, c)| (s.clone(), *c))
        .expect("exec signature should be at 3");
    g.clear_signature(&sig);
    assert_eq!(g.max_failure_streak(), 1, "worst is now grep@1");
}

/// #41 跨 crate drift lock：policy_engine 升格阈值 == turn_guard 干预阶梯
/// 锚（两族常量必须同源漂移——一侧改阈值另一侧测试即红，防「阶梯已放宽
/// 而升格仍按旧锚」类语义分叉）。security feature 未开时无需锁（漂移升格
/// 整体缺席）。compliance 双闸（批 0 编译裁剪）：阈值常量随 policy_engine
/// 模块挂 compliance。
#[test]
#[cfg(all(feature = "security", feature = "compliance"))]
fn drift_lock_policy_engine_thresholds_match_ladder_anchors() {
    // 完整路径引用（非 use 别名）：锁的是 crate 间契约，不是本文件局部符号。
    assert_eq!(
        nemesis_security::policy_engine::ELEVATED_STRICT,
        crate::turn_guard::ALTERNATING_LOOP_THRESHOLD,
        "strict Elevated must anchor at the first ladder intervention"
    );
    let bounds = crate::turn_guard::LADDER_LEVEL_BOUNDS;
    assert_eq!(
        nemesis_security::policy_engine::ELEVATED_STANDARD,
        bounds[0],
        "standard Elevated anchors at ladder L1"
    );
    assert_eq!(
        nemesis_security::policy_engine::ELEVATED_BASIC,
        bounds[1],
        "basic Elevated anchors at ladder L2"
    );
    assert_eq!(
        nemesis_security::policy_engine::SEVERE_STRICT,
        bounds[1],
        "strict Severe anchors at ladder L2"
    );
    assert_eq!(
        nemesis_security::policy_engine::SEVERE_BASIC,
        bounds[2],
        "basic/standard Severe anchors at ladder L3"
    );
}
