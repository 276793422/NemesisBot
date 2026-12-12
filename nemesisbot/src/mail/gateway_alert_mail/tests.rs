//! gateway_alert_mail 测试：meta 构造契约 + 缺席臂（测试进程无 DLL）。

use super::*;

fn sample_event() -> SecurityAlertEvent {
    SecurityAlertEvent {
        kind: "pipeline_intercept".to_string(),
        level: "medium".to_string(),
        ts_ms: 1_733_600_000_000,
        session_key: String::new(),
        tool: "exec".to_string(),
        summary: "abac: approval required: rule matched: pattern=rm -r* (request ID: deny-1)"
            .to_string(),
        tool_name: "exec".to_string(),
        target: String::new(),
    }
}

#[test]
fn record_meta_carries_level_kind_summary_in_subject() {
    let meta = record_meta(&sample_event());
    assert_eq!(meta["mailbox"], "security", "专用分库，与默认主库隔离");
    assert_eq!(
        meta["subject"],
        "[medium] pipeline_intercept: abac: approval required: rule matched: pattern=rm -r* (request ID: deny-1)",
        "subject = [级别] 类型: 摘要原文（layer/policy 在 summary 里）"
    );
    assert_eq!(
        meta["message_id"], "security-alert.1733600000000@nemesisbot.local",
        "message_id 由 ts_ms 构造——同事件重放被插件去重"
    );
    let body = meta["body"].as_str().expect("body is pretty JSON text");
    assert!(
        body.contains("pipeline_intercept"),
        "body 含事件类型: {body}"
    );
    assert!(body.contains("rm -r*"), "body 含摘要原文: {body}");
}

#[test]
fn record_meta_message_id_stable_per_ts() {
    // 同 ts 两次构造同 message_id（重放幂等）；不同 ts 不同 id。
    let a = record_meta(&sample_event());
    let b = record_meta(&sample_event());
    assert_eq!(a["message_id"], b["message_id"]);
    let mut other = sample_event();
    other.ts_ms += 1;
    assert_ne!(a["message_id"], record_meta(&other)["message_id"]);
}

#[test]
fn deliver_absent_handle_is_silent_noop() {
    // 测试进程无 plugin-mail DLL → plugin_handle() None → 提前返回不
    // panic（三原则：mail 不在则不记 mail，告警链其余出口不受影响）。
    // 字面量构造（SecurityAlertEvent::now 是 alert 模块私有构造）。
    let event = SecurityAlertEvent {
        kind: "pipeline_intercept".to_string(),
        level: "medium".to_string(),
        ts_ms: 1_733_600_000_001,
        session_key: String::new(),
        tool: "exec".to_string(),
        summary: "absent-handle probe".to_string(),
        tool_name: "exec".to_string(),
        target: String::new(),
    };
    deliver(&event);
}
