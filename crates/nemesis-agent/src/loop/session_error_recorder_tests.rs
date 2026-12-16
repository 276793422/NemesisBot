//! 会话错误记录框架单测（v1，2026-11-25）。
//!
//! 纪律：直接构造 `SessionErrorRecorder::new` 实例，**不碰 OnceLock 全局**
//! （与 session/tests.rs 的 CaptureSink「测试二进制唯一 init 调用者」毒化
//! 规避同款）；生产路径的薄包装（global()）由编译器保证形态，行为与实例
//! 方法一致。覆盖：四元组完整性 / JSONL 两行追加 / disabled 零副作用 /
//! fail-open / 图片引用降维 / 分类锚点 / hook_block 合并行。

use std::path::PathBuf;

use super::llm_types::{LlmMessage, LlmResponse};
use super::session_error_recorder::{
    SessionErrorOutcome, SessionErrorRecorder, classify_session_error, snapshot_request,
};
use crate::image_attach::LlmImage;
use crate::types::{ChatOptions, ToolDefinition, ToolFunctionDef};

fn temp_dir(tag: &str) -> PathBuf {
    // CI 宿主 VM 周期性清扫 %TEMP%，活跃用例目录瞬灭 → read_lines
    // NotFound（家族档案 botservice-tempdir-instant-death-family；
    // nemesis-services test_util 同款锚修）。target/ 树运行期无外部
    // 清扫者，tempdir 一律锚 target/tmp/<crate>-tests；base 不可写
    // 理论外回落系统 TEMP。
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/tmp/nemesis-agent-tests");
    if std::fs::create_dir_all(&base).is_err() {
        return std::env::temp_dir().join(format!(
            "nb-se-recorder-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    }
    base.join(format!(
        "{}-{}-{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn today_day() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

fn today_file(dir: &std::path::Path) -> PathBuf {
    dir.join(format!("{}.jsonl", today_day()))
}

fn read_lines(dir: &std::path::Path) -> Vec<serde_json::Value> {
    let content = std::fs::read_to_string(today_file(dir)).unwrap();
    content
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn sample_message() -> LlmMessage {
    LlmMessage {
        role: "user".to_string(),
        content: "帮我把登录页改成深色主题".to_string(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    }
}

fn sample_tool_defs() -> Vec<ToolDefinition> {
    vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDef {
            name: "exec".to_string(),
            description: "run a shell command".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }]
}

fn sample_response() -> LlmResponse {
    LlmResponse {
        content: "被 hook 拒绝的响应内容".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        finish_reason: Some("stop".to_string()),
        escalated_to: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }
}

#[test]
fn occurrence_then_outcome_recovered_two_lines() {
    let dir = temp_dir("two-lines");
    let rec = SessionErrorRecorder::new(dir.clone(), true);
    let opts = ChatOptions {
        reasoning_effort: Some("medium".to_string()),
        ..Default::default()
    };
    let snap = snapshot_request("m-1", &[sample_message()], &sample_tool_defs(), &opts);
    rec.record_occurrence(
        "agent:main:session:s1",
        "trace-x",
        3,
        "m-1",
        Some(&snap),
        "429 Too Many Requests: rate limited",
    );
    rec.record_outcome(
        "trace-x",
        3,
        &SessionErrorOutcome::recovered("rate_limit", None),
    );

    let lines = read_lines(&dir);
    assert_eq!(lines.len(), 2, "episode = 发生行 + outcome 行");

    let occ = &lines[0];
    assert_eq!(occ["kind"], "occurrence");
    assert_eq!(occ["trace_id"], "trace-x");
    assert_eq!(occ["round"], 3);
    assert_eq!(occ["model"], "m-1");
    assert_eq!(occ["sid"], "agent:main:session:s1");
    assert_eq!(occ["event"]["class"], "rate_limit");
    assert!(
        occ["event"]["raw"]
            .as_str()
            .unwrap()
            .contains("429 Too Many Requests")
    );
    // 四元组之请求：messages 完整 + tool_defs 完整 + opts 完整 + model。
    assert_eq!(occ["request"]["model"], "m-1");
    assert_eq!(
        occ["request"]["messages"][0]["content"],
        "帮我把登录页改成深色主题"
    );
    assert_eq!(occ["request"]["messages"].as_array().unwrap().len(), 1);
    assert_eq!(occ["request"]["tool_defs"][0]["function"]["name"], "exec");
    assert_eq!(occ["request"]["opts"]["reasoning_effort"], "medium");
    // 四元组之应答：错误 episode 的应答 = 上游错误原文。
    assert_eq!(
        occ["response"]["raw"],
        "429 Too Many Requests: rate limited"
    );
    assert_eq!(occ["outcome"], "pending");

    let out = &lines[1];
    assert_eq!(out["kind"], "outcome");
    assert_eq!(out["trace_id"], "trace-x");
    assert_eq!(out["round"], 3);
    assert_eq!(out["outcome"]["recovered_by"], "rate_limit");
    // 4b 次数不外露：retries 键诚实省略（skip_serializing_if）。
    assert!(out["outcome"].get("retries").is_none());
    assert!(out["outcome"].get("terminal").is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn terminal_outcome_includes_outbound() {
    let dir = temp_dir("terminal");
    let rec = SessionErrorRecorder::new(dir.clone(), true);
    rec.record_occurrence(
        "sid-t",
        "trace-t",
        1,
        "m-1",
        None,
        "session_blocked_by_cyber_policy: content blocked",
    );
    rec.record_outcome(
        "trace-t",
        1,
        &SessionErrorOutcome::terminal(
            "no_retry",
            None,
            Some("Error: 已被拒绝（提示）".to_string()),
        ),
    );

    let lines = read_lines(&dir);
    assert_eq!(lines.len(), 2);
    // 会话级封禁：sub 锚命中 + class 归 Forbidden。
    assert_eq!(lines[0]["event"]["class"], "forbidden");
    assert_eq!(lines[0]["event"]["sub"], "session_blocked");
    let out = &lines[1];
    assert_eq!(out["outcome"]["terminal"], "no_retry");
    assert_eq!(out["outcome"]["outbound"], "Error: 已被拒绝（提示）");
    assert!(out["outcome"].get("recovered_by").is_none());
    // 无环终局：retries 键诚实省略。
    assert!(out["outcome"].get("retries").is_none());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn disabled_recorder_writes_nothing() {
    let dir = temp_dir("disabled");
    let rec = SessionErrorRecorder::new(dir.clone(), false);
    assert!(!rec.is_enabled());
    let snap = snapshot_request("m", &[sample_message()], &[], &ChatOptions::default());
    rec.record_occurrence("sid", "trace", 0, "m", Some(&snap), "boom");
    rec.record_outcome(
        "trace",
        0,
        &SessionErrorOutcome::recovered("transient", Some(2)),
    );
    rec.record_hook_block(
        "sid",
        "trace",
        0,
        "m",
        Some(&snap),
        "reason",
        &sample_response(),
    );
    // 零成本旁路：文件与目录都不落。
    assert!(!today_file(&dir).exists());
    assert!(!dir.exists());
}

#[test]
fn fail_open_broken_dir_no_panic() {
    // 目录位置被一个**文件**占用：create_dir_all/open 都会失败——记录调用
    // 必须静默丢弃（warn），绝不 panic、绝不影响 turn。
    let base = temp_dir("fail-open");
    std::fs::create_dir_all(&base).unwrap();
    let occupied = base.join("occupied");
    std::fs::write(&occupied, "i am a file").unwrap();
    let rec = SessionErrorRecorder::new(occupied.clone(), true);
    rec.record_occurrence("sid", "trace", 0, "m", None, "boom");
    rec.record_outcome(
        "trace",
        0,
        &SessionErrorOutcome::terminal("no_retry", None, None),
    );
    // 文件原样存在（没有被目录化/破坏）。
    assert!(occupied.is_file());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn snapshot_image_downscale_hash_not_bytes() {
    // 图片引用降维（拍板 A）：base64 字节不落记录，换 sha256 引用 + 长度；
    // path/media_type 保留；正文文本字节完整。
    let msg = LlmMessage {
        role: "user".to_string(),
        content: "看这张图".to_string(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: vec![LlmImage {
            path: "/uploads/a.png".to_string(),
            media_type: "image/png".to_string(),
            data: "aGVsbG8gcG5nIGJ5dGVz".to_string(),
        }],
    };
    let snap = snapshot_request("m-v", &[msg], &[], &ChatOptions::default());
    let v = serde_json::to_value(&snap).unwrap();
    let img = &v["messages"][0]["images"][0];
    assert_eq!(img["path"], "/uploads/a.png");
    assert_eq!(img["media_type"], "image/png");
    assert_eq!(img["data_base64_len"], 20);
    // data 换降维注记，base64 字节绝不入记录。
    assert!(img["data"].as_str().unwrap().contains("引用降维"));
    assert!(
        !serde_json::to_string(&v)
            .unwrap()
            .contains("aGVsbG8gcG5nIGJ5dGVz")
    );
    // hash 可对账：对被降维的同一 base64 串求 sha256 应一致。
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(b"aGVsbG8gcG5nIGJ5dGVz");
    assert_eq!(img["data_sha256"], format!("{:x}", hasher.finalize()));
    // 正文文本不裁剪。
    assert_eq!(v["messages"][0]["content"], "看这张图");
}

#[test]
fn classify_anchors_sub_and_class() {
    // 会话级封禁（码族形态起头 → class_by_code 命中 Forbidden）。
    let (c, sub) = classify_session_error("session_blocked_by_cyber_policy: content blocked");
    assert_eq!(c, "forbidden");
    assert_eq!(sub, Some("session_blocked"));
    // connect error（诚实化前缀）→ timeout + sub。
    let (c, sub) = classify_session_error("connect error (model m): tcp reset by peer");
    assert_eq!(c, "timeout");
    assert_eq!(sub, Some("connect_error"));
    // 流中断前缀 → timeout + sub。
    let (c, sub) =
        classify_session_error("Stream interrupted from provider x: partial content saved");
    assert_eq!(c, "timeout");
    assert_eq!(sub, Some("stream_interrupted"));
    // 已知类无子形态。
    let (c, sub) = classify_session_error("429 Too Many Requests");
    assert_eq!(c, "rate_limit");
    assert_eq!(sub, None);
    // 分类盲区 → unknown（原文全文在 event.raw 不丢信息）。
    let (c, sub) = classify_session_error("mysterious upstream hiccup");
    assert_eq!(c, "unknown");
    assert_eq!(sub, None);
}

#[test]
fn hook_block_merged_line() {
    let dir = temp_dir("hook-block");
    let rec = SessionErrorRecorder::new(dir.clone(), true);
    let snap = snapshot_request("m-h", &[sample_message()], &[], &ChatOptions::default());
    rec.record_hook_block(
        "sid-h",
        "trace-h",
        2,
        "m-h",
        Some(&snap),
        "policy violated",
        &sample_response(),
    );

    let lines = read_lines(&dir);
    assert_eq!(lines.len(), 1, "hook Block = 发生+终局合并单行");
    let l = &lines[0];
    assert_eq!(l["kind"], "hook_block");
    assert_eq!(l["event"]["class"], "hook_block");
    assert_eq!(l["event"]["sub"], serde_json::Value::Null);
    assert_eq!(l["event"]["raw"], "policy violated");
    assert_eq!(l["sid"], "sid-h");
    assert_eq!(l["request"]["model"], "m-h");
    assert_eq!(l["response"]["raw"], "被 hook 拒绝的响应内容");
    assert_eq!(l["outcome"]["terminal"], "hook_block");

    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261126-130 回归锁：重开句柄时撕裂尾巴必须修复（补换行）——
/// 上一会话写失败/崩溃留下的无换行尾巴不粘连恢复后第一条记录（不修复
/// 时两条 JSONL 记录拼成一行、解析全丢）。摘掉 write_line 重开臂的
/// repair_torn_tail 调用 → 本测试红。
#[test]
fn reopen_repairs_torn_tail_next_record_stays_parseable() {
    let dir = temp_dir("torn-tail");
    std::fs::create_dir_all(&dir).unwrap();
    let path = today_file(&dir);
    // 预置撕裂尾巴（模拟上一会话 write 中途断头：半截 JSON、无换行）。
    std::fs::write(&path, "{\"kind\":\"torn\"").unwrap();

    let rec = SessionErrorRecorder::new(dir.clone(), true);
    rec.record_occurrence("sid-r", "trace-r", 1, "m-1", None, "boom");

    let content = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(
        lines.len(),
        2,
        "撕裂尾巴 + 新记录各占一行（不粘连）: {content:?}"
    );
    // 恢复记录独占整行、可解析（修复前它被拼进撕裂尾巴 = 解析失败丢失）。
    let recovered: serde_json::Value =
        serde_json::from_str(lines[1]).expect("恢复记录必须完整可解析");
    assert_eq!(recovered["kind"], "occurrence");
    assert_eq!(recovered["trace_id"], "trace-r");
    // 后续记录走已持有句柄（不重开），追加语义不受修复影响。
    rec.record_outcome(
        "trace-r",
        1,
        &SessionErrorOutcome::recovered("transient", None),
    );
    let content2 = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = content2.lines().collect();
    assert_eq!(lines.len(), 3);
    let out: serde_json::Value = serde_json::from_str(lines[2]).expect("outcome 行可解析");
    assert_eq!(out["kind"], "outcome");

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 删除级联（BUG-20261215-013）：forget_session_in 按 sid 过滤重写
// ---------------------------------------------------------------------------

/// 手工落一行 episode 形态 JSON（绕开记录器，自由控制 sid/撕裂行）。
fn plant_line(dir: &std::path::Path, day: &str, sid: Option<&str>, trace: &str) {
    let line = serde_json::json!({
        "kind": "occurrence",
        "trace_id": trace,
        "sid": sid,
    });
    use std::io::Write;
    std::fs::create_dir_all(dir).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("{day}.jsonl")))
        .unwrap();
    writeln!(f, "{line}").unwrap();
}

#[test]
fn forget_session_removes_target_keeps_others() {
    let dir = temp_dir("forget-mixed");
    // 手编种植必须落「今日」文件（read_lines 走 today_file）——硬编码
    // 日期是日期炸弹（写作日 2026-12-15，UTC/CST 翻日后恒 NotFound）。
    let day = today_day();
    plant_line(&dir, &day, Some("agent:main:session:s-del"), "t-del");
    plant_line(&dir, &day, Some("agent:main:session:s-keep"), "t-keep");
    // outcome 行无 sid（trace_id 关联）——不得被误删
    plant_line(&dir, &day, None, "t-keep");

    let removed = SessionErrorRecorder::forget_session_in(&dir, "agent:main:session:s-del");
    assert_eq!(removed, 1, "只删目标 sid 的行");

    let remain = read_lines(&dir);
    assert_eq!(remain.len(), 2, "其他 sid occurrence + 别家无 sid 行幸存");
    assert_eq!(remain[0]["sid"], "agent:main:session:s-keep");
    assert_eq!(remain[1]["trace_id"], "t-keep");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forget_session_all_lines_removed_drops_day_file() {
    let dir = temp_dir("forget-all");
    plant_line(&dir, "2026-12-15", Some("agent:main:session:s1"), "t1");
    let file = dir.join("2026-12-15.jsonl");
    assert!(file.exists());

    let removed = SessionErrorRecorder::forget_session_in(&dir, "agent:main:session:s1");
    assert_eq!(removed, 1);
    assert!(!file.exists(), "全部行属于被删会话：空日文件直接摘除");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forget_session_keeps_unparsable_lines_and_clean_files() {
    let dir = temp_dir("forget-torn");
    std::fs::create_dir_all(&dir).unwrap();
    // 撕裂/非 JSON 行（fail-safe 留存）+ 目标行
    std::fs::write(
        dir.join("2026-12-15.jsonl"),
        "not-a-json-line\n{\"kind\":\"occurrence\",\"sid\":\"agent:main:session:s1\"}\n",
    )
    .unwrap();
    // clean 文件（无目标 sid）——零改写
    plant_line(&dir, "2026-12-14", Some("agent:main:session:other"), "t2");

    let removed = SessionErrorRecorder::forget_session_in(&dir, "agent:main:session:s1");
    assert_eq!(removed, 1);

    let today = std::fs::read_to_string(dir.join("2026-12-15.jsonl")).unwrap();
    assert!(
        today.contains("not-a-json-line"),
        "解析失败行 fail-safe 保留"
    );
    assert!(!today.contains("\"s1\""), "目标行已摘除");
    assert!(dir.join("2026-12-14.jsonl").exists(), "clean 文件在场");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forget_session_absent_dir_is_zero() {
    let dir = temp_dir("forget-absent");
    assert_eq!(
        SessionErrorRecorder::forget_session_in(&dir, "agent:main:session:s1"),
        0
    );
}

/// outcome 行无 sid、仅 trace_id = `{session_key}-{nanos}`——级联按
/// trace_id 内嵌键同清（终局文案也是被删会话内容，漏清 = 幸存者）。
#[test]
fn forget_session_drops_outcome_lines_via_trace_id() {
    let dir = temp_dir("forget-outcome");
    std::fs::create_dir_all(&dir).unwrap();
    let key = "agent:main:session:s-del";
    // 手编种植落「今日」文件（同 404 测试：硬编码日期=日期炸弹）。
    let day = today_day();
    let day_file = dir.join(format!("{}.jsonl", day));
    // occurrence（带 sid）+ outcome（无 sid，trace_id 内嵌键）
    plant_line(&dir, &day, Some(key), &format!("{key}-1797330159328565600"));
    plant_line(&dir, &day, None, &format!("{key}-1797330159328565600"));
    // 补 outcome 专属字段（plant_line 落的是 occurrence 形态，这里重写为 outcome 形态）
    let lines: Vec<String> = std::fs::read_to_string(&day_file)
        .unwrap()
        .lines()
        .map(|l| l.to_string())
        .collect();
    let outcome_line = serde_json::json!({
        "kind": "outcome",
        "trace_id": format!("{key}-1797330159328565600"),
        "outcome": {"terminal": "transient_exhausted", "retries": 3}
    });
    let mut body = String::new();
    for (i, l) in lines.iter().enumerate() {
        let v: serde_json::Value = serde_json::from_str(l).unwrap();
        if v["kind"] == "occurrence" && v["sid"] == key {
            body.push_str(l);
        } else if i == lines.len() - 1 {
            body.push_str(&outcome_line.to_string());
        } else {
            body.push_str(l);
        }
        body.push('\n');
    }
    std::fs::write(&day_file, body).unwrap();
    // 别家 outcome（trace_id 不含目标键）幸存
    plant_line(&dir, &day, None, "agent:main:session:s-other-999");

    let removed = SessionErrorRecorder::forget_session_in(&dir, key);
    assert_eq!(removed, 2, "occurrence + outcome 两行同清");

    let remain = read_lines(&dir);
    assert_eq!(remain.len(), 1, "只剩别家 outcome");
    assert_eq!(remain[0]["trace_id"], "agent:main:session:s-other-999");

    let _ = std::fs::remove_dir_all(&dir);
}
