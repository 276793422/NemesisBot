//! 覆盖率批次：replay.rs 剩余未覆盖行。
//! - 165：append_projection_record 的 ledger open 失败 warn——ledger 路径
//!   预置为目录 → OpenOptions open 失败（Windows 打开目录 → access denied）。
//! - 356-359 / 499-503：结构性不可达（LlmMessage 序列化永不失败；
//!   rebuild_request_messages 所有路径都返回 Ok），见报告豁免组。

use super::*;
use crate::test_support::capture_logs;

/// append_projection_record：ledger 文件位置是目录 → open 失败 → warn +
/// return，不 panic、不影响调用方（165）。
#[test]
fn append_projection_record_blocked_by_directory_warns() {
    let _logs = capture_logs();
    // 直调单例前显式重定向（幂等；账本写入走生产 replay，不经惰性 ensure）。
    crate::test_home::ensure_redirected();
    let key = format!("test:s9:replay:{}", std::process::id());
    // v3 双根感知：账本路径真相源取路——目录占位必须挡住真实写触点
    // （typed 会话树内固定名）才构成 open 失败臂。
    let ledger = replay_ledger_path(&key);
    let _ = std::fs::remove_file(&ledger);
    let _ = std::fs::remove_dir_all(&ledger);
    std::fs::create_dir_all(&ledger).unwrap(); // 目录挡住 open

    let rec = RequestProjectionRecord {
        trace_id: "trace-s9".to_string(),
        session_key: key.clone(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 2,
        roles: vec!["system".to_string(), "user".to_string()],
        history_len_at_build: 2,
        injections: Vec::new(),
        voice_append: None,
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    };
    append_projection_record(&rec); // 必须不 panic
    assert!(ledger.is_dir(), "blocker intact — open failed as intended");

    // 清理 + 对照：解除阻塞后正常追加
    std::fs::remove_dir(&ledger).unwrap();
    append_projection_record(&rec);
    let loaded = load_projection_records(&key);
    assert_eq!(loaded.len(), 1, "unblocked ledger appends fine");
    assert_eq!(loaded[0].trace_id, "trace-s9");
    let _ = std::fs::remove_file(&ledger);
}

// ── BUG-20261222-009/-019：撕裂尾粘行有界 + 读侧断流 ────────────────────

fn s9_rec(key: &str, trace: &str) -> RequestProjectionRecord {
    RequestProjectionRecord {
        trace_id: trace.to_string(),
        session_key: key.to_string(),
        round: 1,
        ts: now_rfc3339(),
        messages_count: 1,
        roles: vec!["user".to_string()],
        history_len_at_build: 1,
        injections: Vec::new(),
        voice_append: None,
        summary_as_of: None,
        vision_projected: false,
        vision_source: None,
        system_prompt_sha256: None,
        tools_sha256: None,
    }
}

/// BUG-20261222-019：append_projection_record 不逐条补尾（chat_log
/// BUG-20261222-012 同判据——spawned 续行 vs 主循环并发 append，补尾的
/// 探测+写与他写者 write_all 半途不可区分）。取代 BUG-20261222-009 的
/// 「补尾保全下一条」缺陷钉：崩溃残留尾行使其后第一条记录粘行（读端
/// decode_jsonl_lines 隔离丢弃，只损失粘住一条），其后记录完好。
#[test]
fn torn_tail_glue_loss_is_bounded_to_one_projection() {
    let _logs = capture_logs();
    crate::test_home::ensure_redirected();
    let key = format!("test:s9:torn:{}", std::process::id());
    let ledger = replay_ledger_path(&key);
    let _ = std::fs::remove_file(&ledger);
    append_projection_record(&s9_rec(&key, "t1"));
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&ledger)
            .unwrap();
        f.write_all(br#"{"trace_id":"to"#).unwrap();
    }
    append_projection_record(&s9_rec(&key, "t3"));
    append_projection_record(&s9_rec(&key, "t4"));
    let loaded = load_projection_records(&key);
    let ids: Vec<&str> = loaded.iter().map(|r| r.trace_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["t1", "t4"],
        "粘行只损失粘住的一条（t3 牺牲），前后记录完好（ids={ids:?}）"
    );
    let _ = std::fs::remove_file(&ledger);
}

/// 读侧断流：`lines()` 对非法 UTF-8 行返 Err，`map_while` 在坏行处停止
/// → 其后全部记录从视图消失（rebuild/verify 把「账本在场的轮次」误判成
/// NoLedger 的隐式降级）。修复后逐行隔离：坏行只损失自身。
#[test]
fn loader_continues_past_invalid_utf8_midfile() {
    let _logs = capture_logs();
    crate::test_home::ensure_redirected();
    let key = format!("test:s9:utf8:{}", std::process::id());
    let ledger = replay_ledger_path(&key);
    if let Some(parent) = ledger.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let line = |t: &str| serde_json::to_string(&s9_rec(&key, t)).unwrap();
    let mut bytes = Vec::new();
    for t in ["a", "c", "e"] {
        bytes.extend_from_slice(line(t).as_bytes());
        bytes.push(b'\n');
    }
    // 在 c 与 e 之间插两类坏行：JSON 损坏行（旧读法也跳过）+ 非法 UTF-8
    // 行（旧行为在此断流，e 丢失）。
    let mut out = Vec::new();
    out.extend_from_slice(line("a").as_bytes());
    out.push(b'\n');
    out.extend_from_slice(b"not-json-at-all\n");
    out.extend_from_slice(line("c").as_bytes());
    out.push(b'\n');
    out.extend_from_slice(&[0xFF, 0xFE]);
    out.push(b'\n');
    out.extend_from_slice(line("e").as_bytes());
    out.push(b'\n');
    std::fs::write(&ledger, &out).unwrap();
    let loaded = load_projection_records(&key);
    let ids: Vec<&str> = loaded.iter().map(|r| r.trace_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["a", "c", "e"],
        "坏行只损失自身，不得断流后续（ids={ids:?}）"
    );
    let _ = std::fs::remove_file(&ledger);
}
