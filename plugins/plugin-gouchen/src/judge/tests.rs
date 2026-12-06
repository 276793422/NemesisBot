//! judge 单元测试——信封解析 / 失败码分类 / 结论解析诚实语义 / 强信号直出。
//!
//! 宿主调用包装用**假 vtable**（测试自定义 extern "C" fn 装进 HostServices
//! 的 Option 槽——Copy 结构可逐槽拼装），不依赖真宿主。

use super::*;
use crate::model::{source_kind, verdict};
use std::ffi::CString;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicUsize, Ordering};

static FREE_CALLS: AtomicUsize = AtomicUsize::new(0);

extern "C" fn fake_free_string(_ptr: *mut c_char) {
    FREE_CALLS.fetch_add(1, Ordering::SeqCst);
}

/// 成功路径假函数：返回固定成功信封。
static SUCCESS_ENVELOPE: &str = r#"{"content":"{\"verdict\":\"malicious\",\"confidence\":0.95,\"reason\":\"r\",\"entry\":\"—\",\"location\":\"a.php:1\",\"encoding\":\"—\",\"evidence\":[],\"suggestion\":\"probe\"}","model":"test-model","usage":{"input_tokens":10,"output_tokens":5}}"#;

extern "C" fn fake_llm_success(
    _req: *const c_char,
    _name: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let s = CString::new(SUCCESS_ENVELOPE).unwrap();
    unsafe { *out = s.into_raw() };
    0
}

/// estop 假函数：-5 + 错误信封。
extern "C" fn fake_llm_estop(
    _req: *const c_char,
    _name: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let s = CString::new(r#"{"error":"急停冻结"}"#).unwrap();
    unsafe { *out = s.into_raw() };
    -5
}

/// 模型失败假函数：-6 + 错误信封。
extern "C" fn fake_llm_model_fail(
    _req: *const c_char,
    _name: *const c_char,
    out: *mut *mut c_char,
) -> i32 {
    let s = CString::new(r#"{"error":"模型 502"}"#).unwrap();
    unsafe { *out = s.into_raw() };
    -6
}

type FakeLlmFn = extern "C" fn(*const c_char, *const c_char, *mut *mut c_char) -> i32;

fn host_with(f: Option<FakeLlmFn>) -> HostServices {
    HostServices {
        version: 3,
        log: None,
        get_workspace_dir: None,
        get_plugin_data_dir: None,
        get_plugin_config_dir: None,
        file_exists: None,
        file_size: None,
        download_file: None,
        free_string: Some(fake_free_string),
        decode_png: None,
        llm_complete: f,
        get_plugin_owned_config_dir: None,
        secret_get: None,
    }
}

/// 宿主调用四路分类：成功信封 / estop / 模型失败 / 未接线。
#[test]
fn host_call_paths() {
    let ok = host_llm_complete(&host_with(Some(fake_llm_success)), "gouchen", "{}").unwrap();
    assert_eq!(ok.model.as_deref(), Some("test-model"));
    assert_eq!(ok.input_tokens, 10);
    assert_eq!(ok.output_tokens, 5);
    assert!(ok.content.contains("malicious"));
    assert!(
        FREE_CALLS.load(Ordering::SeqCst) >= 1,
        "信封必须经 free_string 归还"
    );

    assert_eq!(
        host_llm_complete(&host_with(Some(fake_llm_estop)), "gouchen", "{}"),
        Err(JudgeFail::Estop),
        "-5 → Estop（议题保持待研判的触发器）"
    );
    assert_eq!(
        host_llm_complete(&host_with(Some(fake_llm_model_fail)), "gouchen", "{}"),
        Err(JudgeFail::ModelFailed("模型 502".into())),
        "-6 → ModelFailed 且错误细节透出"
    );
    assert_eq!(
        host_llm_complete(&host_with(None), "gouchen", "{}"),
        Err(JudgeFail::NotWired),
        "llm_complete 缺席 → NotWired（诚实停）"
    );
}

/// 提示词组装：四段齐 + 词表进文 + 截断内容进文 + 目标语境段（批次 C）。
#[test]
fn prompt_assembly() {
    let p = build_prompt(
        "面向 Web 后门的研判视角。",
        "赛制档案: 样例赛制\n术语表: 得分物=flag",
        &["probe".to_string(), "track".to_string()],
        "uploads/sh.php",
        "规则 ob-1（混淆特征）",
        "<?php eval($_POST['x']);",
        "当前目标: web-01（tgt-x）\n入口清单（1）:\n- [entry] 测试入口 GET http://x/\n",
    );
    assert!(p.contains("## 任务"));
    assert!(p.contains("面向 Web 后门的研判视角"));
    assert!(p.contains("得分物=flag"));
    assert!(p.contains("probe / track"));
    assert!(p.contains("## 目标语境"));
    assert!(p.contains("当前目标: web-01（tgt-x）"));
    assert!(p.contains("uploads/sh.php"));
    assert!(p.contains("ob-1"));
    assert!(p.contains("eval($_POST['x']);"));
    assert!(p.contains("## 输出格式"));
    // 空词表/空段不产空标题。
    let p2 = build_prompt("", "", &[], "a.php", "", "x", "");
    assert!(!p2.contains("## 分析视角"));
    assert!(!p2.contains("## 目标语境"));
    assert!(!p2.contains("## 建议处置词表"));
}

/// 结论解析：干净 JSON / 围栏包裹 / 彻底垃圾 / verdict 越表。
#[test]
fn parse_conclusion_honesty() {
    let vocab = vec!["probe".to_string(), "track".to_string()];

    // 干净 JSON。
    let raw = r#"{"entry":"POST /u","location":"a.php:3","encoding":"—","verdict":"suspicious","confidence":1.7,"reason":"r","evidence":[{"line":3,"snippet":"s"}],"suggestion":"probe"}"#;
    let (f, failed) = parse_conclusion(raw, "iss-1", "a.php", &vocab, "probe", 120);
    assert!(!failed);
    assert_eq!(f.core.verdict, verdict::SUSPICIOUS);
    assert_eq!(f.core.confidence, 1.0, "置信度越程钳位");
    assert_eq!(f.core.suggestion, "probe");

    // 围栏包裹（代码围栏 + 闲话）。
    let fenced = "好的，结论如下：\n```json\n{\"verdict\":\"benign\",\"confidence\":0.5,\"reason\":\"干净\",\"evidence\":[],\"suggestion\":\"track\"}\n```\n以上。";
    let (f, failed) = parse_conclusion(fenced, "iss-1", "a.php", &vocab, "probe", 120);
    assert!(!failed, "围栏包裹应容错提取");
    assert_eq!(f.core.verdict, verdict::BENIGN);
    assert_eq!(f.core.suggestion, "track");

    // 彻底垃圾 → unknown + 失败标记（raw 留存由调用方写 meta）。
    let (f, failed) = parse_conclusion(
        "完全不是 JSON 的胡话",
        "iss-1",
        "a.php",
        &vocab,
        "probe",
        120,
    );
    assert!(failed);
    assert_eq!(f.core.verdict, verdict::UNKNOWN);
    assert_eq!(f.core.location, "a.php", "location 回落议题路径");

    // verdict 越表 → unknown + 失败标记。
    let bad =
        r#"{"verdict":"danger","confidence":0.9,"reason":"r","evidence":[],"suggestion":"probe"}"#;
    let (f, failed) = parse_conclusion(bad, "iss-1", "a.php", &vocab, "probe", 120);
    assert!(failed);
    assert_eq!(f.core.verdict, verdict::UNKNOWN);

    // suggestion 越表 → 词表首选兜底（字段级钳位不算失败）。
    let bads = r#"{"verdict":"malicious","confidence":0.9,"reason":"r","evidence":[],"suggestion":"nuke_everything"}"#;
    let (f, failed) = parse_conclusion(bads, "iss-1", "a.php", &vocab, "probe", 120);
    assert!(!failed);
    assert_eq!(f.core.suggestion, "probe");
}

/// evidence 钳位：snippet 截断帽 + 条数帽。
#[test]
fn evidence_caps() {
    let vocab = vec!["probe".to_string()];
    let items: Vec<String> = (0..12)
        .map(|i| format!(r#"{{"line":{i},"snippet":"{}"}}"#, "x".repeat(200)))
        .collect();
    let raw = format!(
        r#"{{"verdict":"malicious","confidence":0.9,"reason":"r","evidence":[{}],"suggestion":"probe"}}"#,
        items.join(",")
    );
    let (f, failed) = parse_conclusion(&raw, "iss-1", "a.php", &vocab, "probe", 50);
    assert!(!failed);
    assert_eq!(f.core.evidence.len(), 8, "条数帽 8");
    assert!(
        f.core.evidence[0].snippet.chars().count() <= 50,
        "片段帽 50"
    );
}

/// 强信号直出：机械结论形态 + meta 侧账（source=rule / 零 token）。
#[test]
fn strong_direct_shape() {
    let (fields, meta) = strong_direct(
        "iss-9",
        "shell.php",
        "s-eval-post",
        Some((3, "eval($_POST[\"c\"]);".to_string())),
        "probe",
        "fp-1",
        12345,
    );
    assert_eq!(fields.issue_id, "iss-9");
    assert_eq!(fields.core.verdict, verdict::MALICIOUS);
    assert_eq!(fields.core.confidence, 1.0);
    assert_eq!(fields.core.location, "shell.php:3");
    assert_eq!(fields.core.evidence.len(), 1);
    assert_eq!(meta.source, source_kind::RULE);
    assert_eq!(
        meta.input_tokens + meta.output_tokens,
        0,
        "零 LLM 调用零计费"
    );
    assert_eq!(meta.model, None);
    assert_eq!(meta.at_ms, 12345);
    // 无证据行也成立。
    let (fields, _) = strong_direct("iss-9", "s.php", "r", None, "probe", "fp", 0);
    assert!(fields.core.evidence.is_empty());
}
