//! 态势页 alert jsonl 读端撕裂尾隔离（BUG-20261222-019）。
//!
//! 核心契约：`read_to_string` 对含非法 UTF-8 行（撕裂尾劈中多字节字符）的
//! 日文件整体 Err → continue = 整日告警从 timeline/summary 消失（receipt
//! 读端 BUG-20261205-016 同族，态势页两个读臂漏网）。修复后逐行解码
//! （decode_jsonl_lines），坏行只损失自身。

use super::*;

#[test]
fn alert_timeline_survives_torn_multibyte_tail() {
    let dir = tempfile::tempdir().unwrap();
    let alerts = dir.path().join("logs").join("security_alerts");
    std::fs::create_dir_all(&alerts).unwrap();
    let path = alerts.join("2026-12-22.jsonl");
    // 两条完好行 + 劈中多字节字符的撕裂尾（合法 UTF-8 序列被腰斩成非法）。
    let mut raw = Vec::new();
    raw.extend_from_slice(b"{\"ts_ms\":1,\"kind\":\"k1\",\"level\":\"HIGH\",\"summary\":\"s1\"}\n");
    raw.extend_from_slice(b"{\"ts_ms\":2,\"kind\":\"k2\",\"level\":\"LOW\",\"summary\":\"s2\"}\n");
    raw.extend_from_slice(&"撕裂尾".as_bytes()[..4]);
    std::fs::write(&path, &raw).unwrap();

    let ws = dir.path().to_str().unwrap();
    let timeline = SecurityHandler::alert_events_timeline(ws, 100);
    assert_eq!(
        timeline.len(),
        2,
        "撕裂尾只损失自身，两条完好告警必须可见（修复前 read_to_string 整文件 Err = 0 条）"
    );
    assert_eq!(timeline[0]["summary"], "s2", "新→旧顺序保持");

    let summary = SecurityHandler::alerts_summary(ws);
    assert_eq!(
        summary["total"], 2,
        "summary 计数臂同款毒化：撕裂尾不得吞掉整日计数"
    );
    assert_eq!(summary["by_kind"]["k1"], 1);
    assert_eq!(summary["by_kind"]["k2"], 1);
}

#[test]
fn alert_timeline_bad_json_line_is_skipped_not_fatal() {
    let dir = tempfile::tempdir().unwrap();
    let alerts = dir.path().join("logs").join("security_alerts");
    std::fs::create_dir_all(&alerts).unwrap();
    // 坏 JSON 行（UTF-8 合法但非 JSON——粘行形态）夹在两条完好行之间。
    let raw = concat!(
        "{\"ts_ms\":1,\"kind\":\"k1\",\"level\":\"HIGH\",\"summary\":\"s1\"}\n",
        "{\"ts_ms\":2,\"kind\":\"broken\",\n",
        "{\"ts_ms\":3,\"kind\":\"k3\",\"level\":\"LOW\",\"summary\":\"s3\"}\n",
    );
    std::fs::write(alerts.join("2026-12-22.jsonl"), raw).unwrap();

    let ws = dir.path().to_str().unwrap();
    let timeline = SecurityHandler::alert_events_timeline(ws, 100);
    assert_eq!(timeline.len(), 2, "坏 JSON 行跳过，不中断流水读取");
    assert_eq!(timeline[0]["summary"], "s3", "新→旧顺序保持");
}
