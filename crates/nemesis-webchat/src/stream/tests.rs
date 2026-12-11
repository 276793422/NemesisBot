//! 完成判定状态机 + 页面 JS 形态 + base64 测试（独立文件；生产文件只留
//! `#[cfg(test)] mod tests;`）。

use crate::stream::{
    CompletionState, ProbeArgs, Snapshot, Verdict, b64_encode, mark_js, set_input_js, snapshot_js,
};

/// 快进状态机：直接置时间字段后 observe（绕开真实 sleep）。
fn state(quiet_ms: u64, first_token_ms: u64, max_turn_ms: u64, has_stop: bool) -> CompletionState {
    CompletionState::new(quiet_ms, first_token_ms, max_turn_ms, has_stop)
}

// ---------------------------------------------------------------------
// Verdict 判定序（墙钟 → 首字 → 完成）
// ---------------------------------------------------------------------

#[test]
fn wall_clock_takes_precedence_even_while_generating() {
    let mut s = state(2000, 30_000, 100_000, true);
    s.started = true;
    s.ms_since_send = 100_001;
    s.ms_since_change = 0;
    let v = s.observe(&Snapshot {
        generating: true,
        text: "还在生成".into(),
    });
    assert_eq!(v, Verdict::WallClockTimeout);
}

#[test]
fn first_token_timeout_only_when_never_started_and_not_generating() {
    // 从未见到文本 + 超首字窗 + 无 generating 信号 = 发送失败。
    let mut s = state(2000, 30_000, 300_000, false);
    s.ms_since_send = 30_001;
    let v = s.observe(&Snapshot {
        generating: false,
        text: String::new(),
    });
    assert_eq!(v, Verdict::FirstTokenTimeout);

    // 站点在生成中（stop 钮在场）= 继续等（生成信号压住首字超窗）。
    let mut s2 = state(2000, 30_000, 300_000, true);
    s2.ms_since_send = 40_000;
    let v2 = s2.observe(&Snapshot {
        generating: true,
        text: String::new(),
    });
    assert_eq!(v2, Verdict::Continue);
}

#[test]
fn done_requires_started_nonempty_quiet_and_min_turn() {
    // 全条件满足 = 完成。
    let mut s = state(2000, 30_000, 300_000, false);
    s.started = true;
    s.ms_since_change = 2001;
    s.ms_since_send = 1500; // > min_turn 500
    let v = s.observe(&Snapshot {
        generating: false,
        text: "答案".into(),
    });
    assert_eq!(v, Verdict::Done);

    // 未过静默窗 = 继续。
    let mut s2 = state(2000, 30_000, 300_000, false);
    s2.started = true;
    s2.ms_since_change = 1999;
    s2.ms_since_send = 1500;
    let v2 = s2.observe(&Snapshot {
        generating: false,
        text: "答案".into(),
    });
    assert_eq!(v2, Verdict::Continue);

    // 未过 min_turn（send 后立即有旧文本残留的假 started）= 继续。
    let mut s3 = state(2000, 30_000, 300_000, false);
    s3.started = true;
    s3.ms_since_change = 0;
    s3.ms_since_send = 100;
    let v3 = s3.observe(&Snapshot {
        generating: false,
        text: "答案".into(),
    });
    assert_eq!(v3, Verdict::Continue);
}

#[test]
fn done_with_stop_signal_requires_it_gone() {
    // 配置了 stop 钮：还在场（generating=true）= 未完成。
    let mut s = state(2000, 30_000, 300_000, true);
    s.started = true;
    s.ms_since_change = 5000;
    s.ms_since_send = 5000;
    let v = s.observe(&Snapshot {
        generating: true,
        text: "文本".into(),
    });
    assert_eq!(v, Verdict::Continue);

    // 消失了 = 完成。
    let v2 = s.observe(&Snapshot {
        generating: false,
        text: "文本".into(),
    });
    assert_eq!(v2, Verdict::Done);
}

#[test]
fn observe_changed_resets_quiet_clock_on_change() {
    let mut s = state(2000, 30_000, 300_000, false);
    s.started = true;
    s.ms_since_change = 1999;
    s.ms_since_send = 1500;
    let v = s.observe_changed(
        &Snapshot {
            generating: false,
            text: "新文本".into(),
        },
        true,
    );
    assert_eq!(v, Verdict::Continue, "changed=true 内部归零静默计时");
    assert_eq!(s.ms_since_change, 0);
    // changed=false 不归零：静默已过窗（2001 >= 2000）= 完成。
    let mut s2 = state(2000, 30_000, 300_000, false);
    s2.started = true;
    s2.ms_since_change = 2001;
    s2.ms_since_send = 1500;
    let v2 = s2.observe_changed(
        &Snapshot {
            generating: false,
            text: "旧文本".into(),
        },
        false,
    );
    assert_eq!(v2, Verdict::Done, "unchanged 不重置");
    assert_eq!(s2.ms_since_change, 2001);
}

#[test]
fn observe_marks_started_on_first_nonempty() {
    let mut s = state(2000, 30_000, 300_000, false);
    assert!(!s.started);
    let _ = s.observe(&Snapshot {
        generating: false,
        text: " ".into(),
    });
    assert!(!s.started, "纯空白不算 started");
    let _ = s.observe(&Snapshot {
        generating: false,
        text: "字".into(),
    });
    assert!(s.started);
}

// ---------------------------------------------------------------------
// 页面 JS 形态（字符串契约——引擎靠这些键名/属性名解析）
// ---------------------------------------------------------------------

fn probe_args() -> ProbeArgs {
    ProbeArgs {
        input: vec!["textarea#chat-input".to_string()],
        reply: vec!["div.markdown-body".to_string()],
        stop: vec!["div.stop".to_string()],
        challenge: vec!["input[type='password']".to_string()],
    }
}

#[test]
fn snapshot_js_embeds_all_selector_groups_and_contract_keys() {
    let js = snapshot_js(&probe_args());
    // 四组选择器全部内嵌。
    assert!(js.contains("textarea#chat-input"));
    assert!(js.contains("div.markdown-body"));
    assert!(js.contains("div.stop"));
    assert!(js.contains("input[type=\\'password\\']") || js.contains("input[type='password']"));
    // 返回契约键（engine 的 Probe 解析依赖）。
    for key in [
        "challenge",
        "url",
        "input",
        "generating",
        "text",
        "nodeCount",
        "inputLen",
    ] {
        assert!(js.contains(key), "探针 JS 缺契约键 {key}");
    }
    // 新鲜度 + 回显过滤逻辑在位。
    assert!(js.contains("data-nb-wc-seen"));
    assert!(js.contains("data-nb-wc-base"));
    assert!(js.contains("__nbwcEcho"));
    assert!(js.contains("startsWith"));
}

#[test]
fn mark_js_sets_seen_attributes_and_echo_baseline() {
    let js = mark_js(&["div.markdown-body".to_string()], "aGVsbG8=");
    assert!(js.contains("data-nb-wc-seen"));
    assert!(js.contains("data-nb-wc-base"));
    assert!(js.contains("__nbwcEcho"));
    assert!(js.contains("atob(\"aGVsbG8=\")"), "prompt b64 内嵌");
    assert!(js.contains("marked"));
}

#[test]
fn set_input_js_embeds_b64_and_native_setter() {
    let js = set_input_js(&["textarea#x".to_string()], "5L2g5aW9");
    assert!(js.contains("textarea#x"));
    assert!(js.contains("atob(\"5L2g5aW9\")"));
    assert!(js.contains("dispatchEvent"), "受控组件 input/change 事件");
    assert!(js.contains("isContentEditable"));
}

// ---------------------------------------------------------------------
// b64_encode
// ---------------------------------------------------------------------

#[test]
fn b64_known_vectors() {
    assert_eq!(b64_encode(""), "");
    assert_eq!(b64_encode("f"), "Zg==");
    assert_eq!(b64_encode("fo"), "Zm8=");
    assert_eq!(b64_encode("foo"), "Zm9v");
    assert_eq!(b64_encode("foob"), "Zm9vYg==");
    assert_eq!(b64_encode("fooba"), "Zm9vYmE=");
    assert_eq!(b64_encode("foobar"), "Zm9vYmFy");
}

#[test]
fn b64_multibyte_utf8() {
    // UTF-8 字节序列编码（页面 atob + decodeURIComponent(escape) 解回）。
    let enc = b64_encode("你好");
    assert_eq!(enc, "5L2g5aW9");
}
