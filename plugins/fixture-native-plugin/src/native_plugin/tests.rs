//! Native Plugin ABI 契约测试：tools_list 校验漏斗 / 信封解析 / 工具面一致性。

use super::*;
use std::os::raw::{c_char, c_int};

// ---------------------------------------------------------------------------
// parse_tools_list
// ---------------------------------------------------------------------------

fn descriptor_json(name: &str, extra: &str) -> String {
    format!(
        r#"{{"name":"{name}","description":"d","parameters":null,"operation_type":"read","mode":"sync"{extra}}}"#
    )
}

#[test]
fn parse_tools_list_accepts_valid_mixed_modes() {
    let raw = format!(
        "[{},{}]",
        descriptor_json("scan_now", ""),
        r#"{"name":"long_run","description":"d","parameters":{"type":"object"},"operation_type":"exec","min_tier":"normal","mode":"async"}"#
    );
    let list = parse_tools_list(&raw).expect("合法清单必须通过");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].min_tier, "big"); // 缺省 big 最保守
    assert_eq!(list[0].operation_type, "read");
    assert_eq!(list[1].mode, "async");
    assert!(list[1].parameters.is_object());
}

#[test]
fn parse_tools_list_accepts_empty_array() {
    let list = parse_tools_list("[]").expect("空清单 = 有工具面但零工具，合法");
    assert!(list.is_empty());
}

#[test]
fn parse_tools_list_rejects_bad_operation_type() {
    let raw = format!("[{}]", descriptor_json("t1", r#","operation_type":"sudo""#));
    let err = parse_tools_list(&raw).unwrap_err();
    assert!(err.contains("operation_type"), "报错点名字段: {err}");
}

#[test]
fn parse_tools_list_rejects_bad_mode() {
    let raw = format!("[{}]", descriptor_json("t1", r#","mode":"maybe""#));
    let err = parse_tools_list(&raw).unwrap_err();
    assert!(err.contains("mode"), "报错点名字段: {err}");
}

#[test]
fn parse_tools_list_rejects_bad_min_tier() {
    let raw = format!("[{}]", descriptor_json("t1", r#","min_tier":"ultra""#));
    let err = parse_tools_list(&raw).unwrap_err();
    assert!(err.contains("min_tier"), "报错点名字段: {err}");
}

#[test]
fn parse_tools_list_rejects_duplicate_names() {
    let raw = format!(
        "[{},{}]",
        descriptor_json("dup", ""),
        descriptor_json("dup", "")
    );
    let err = parse_tools_list(&raw).unwrap_err();
    assert!(err.contains("重复"), "报错点名重名: {err}");
}

#[test]
fn parse_tools_list_rejects_illegal_bare_names() {
    for bad in ["UpperCase", "with/slash", "", "含中文", "with space"] {
        let raw = format!("[{}]", descriptor_json(bad, ""));
        assert!(parse_tools_list(&raw).is_err(), "裸名 {bad:?} 必须被拒");
    }
}

#[test]
fn parse_tools_list_rejects_overlong_name() {
    let long = "a".repeat(65);
    let raw = format!("[{}]", descriptor_json(&long, ""));
    assert!(parse_tools_list(&raw).is_err(), "65 字符裸名必须被拒");
    let ok = "a".repeat(64);
    let raw = format!("[{}]", descriptor_json(&ok, ""));
    assert!(parse_tools_list(&raw).is_ok(), "64 字符裸名必须放行");
}

#[test]
fn parse_tools_list_rejects_non_object_parameters() {
    let raw = format!("[{}]", descriptor_json("t1", r#","parameters":[1,2]"#));
    let err = parse_tools_list(&raw).unwrap_err();
    assert!(err.contains("parameters"), "报错点名字段: {err}");
}

#[test]
fn parse_tools_list_rejects_overlong_description() {
    let long_desc = "x".repeat(4001);
    let raw = format!(
        r#"[{{"name":"t1","description":"{long_desc}","parameters":null,"operation_type":"read","mode":"sync"}}]"#
    );
    assert!(
        parse_tools_list(&raw).is_err(),
        "4001 字节 description 必须被拒"
    );
}

#[test]
fn parse_tools_list_rejects_non_array_json() {
    assert!(parse_tools_list(r#"{"name":"t1"}"#).is_err());
    assert!(parse_tools_list("not json").is_err());
}

// ---------------------------------------------------------------------------
// NpToolResult 信封
// ---------------------------------------------------------------------------

#[test]
fn tool_result_sync_and_accepted_shapes() {
    let ok = NpToolResult::parse(r#"{"is_error":false,"content":"done"}"#).unwrap();
    assert!(!ok.is_error && ok.job_id.is_none() && ok.content == "done");

    let acc = NpToolResult::parse(r#"{"is_error":false,"content":"","job_id":"j-1"}"#).unwrap();
    assert_eq!(acc.job_id.as_deref(), Some("j-1"));

    // 缺省字段宽容：is_error/content 可省
    let minimal = NpToolResult::parse(r#"{"job_id":"j-2"}"#).unwrap();
    assert_eq!(minimal.job_id.as_deref(), Some("j-2"));
    assert!(!minimal.is_error);
}

#[test]
fn tool_result_rejects_empty_job_id() {
    let err = NpToolResult::parse(r#"{"is_error":false,"content":"","job_id":""}"#).unwrap_err();
    assert!(err.contains("job_id"), "报错点名字段: {err}");
}

#[test]
fn tool_result_constructors_roundtrip() {
    let acc = NpToolResult::accepted("job-x");
    assert!(acc.content.is_empty() && !acc.is_error);
    let json = serde_json::to_string(&acc).unwrap();
    assert_eq!(NpToolResult::parse(&json).unwrap(), acc);

    let e = NpToolResult::err("boom");
    assert!(e.is_error);
}

// ---------------------------------------------------------------------------
// NpJobStatus 信封
// ---------------------------------------------------------------------------

#[test]
fn job_status_three_states_roundtrip() {
    for (raw, expect) in [
        (r#"{"status":"running"}"#, NpJobStatus::running()),
        (
            r#"{"status":"done","content":"res","is_error":false}"#,
            NpJobStatus::done("res", false),
        ),
        (
            r#"{"status":"done","content":"bad","is_error":true}"#,
            NpJobStatus::done("bad", true),
        ),
        (r#"{"status":"unknown"}"#, NpJobStatus::unknown()),
    ] {
        assert_eq!(NpJobStatus::parse(raw).unwrap(), expect);
    }
}

#[test]
fn job_status_rejects_unknown_state_value() {
    let err = NpJobStatus::parse(r#"{"status":"maybe"}"#).unwrap_err();
    assert!(err.contains("status"), "报错点名状态值: {err}");
}

// ---------------------------------------------------------------------------
// 工具面一致性校验（tool_face_error）
// ---------------------------------------------------------------------------

/// 构造 handle 的测试缝：全生命周期符号填 no-op，工具面按入参选择性填充。
/// （构造句柄只是函数指针拼装，无 unsafe 操作；unsafe fn 定义本身合法。）
fn handle_with(
    tools: bool,
    exec: bool,
    poll: bool,
    cancel: bool,
    free: bool,
) -> NativePluginHandle {
    unsafe extern "C" fn np_init(
        _host: *const crate::host_services::HostServices,
        _config: *const c_char,
    ) -> c_int {
        0
    }
    unsafe extern "C" fn ret_null_0() -> *mut c_char {
        std::ptr::null_mut()
    }
    unsafe extern "C" fn ret_status() -> *mut c_char {
        std::ptr::null_mut()
    }
    unsafe extern "C" fn ret_null_3(
        _a: *const c_char,
        _b: *const c_char,
        _c: *const c_char,
    ) -> *mut c_char {
        std::ptr::null_mut()
    }
    unsafe extern "C" fn ret_null_1(_a: *const c_char) -> *mut c_char {
        std::ptr::null_mut()
    }
    unsafe extern "C" fn free_ptr(_p: *mut c_char) {}
    extern "C" fn abi() -> u32 {
        NATIVE_PLUGIN_ABI_VERSION
    }
    extern "C" fn rc() -> c_int {
        0
    }
    extern "C" fn rc_on(_on: c_int) -> c_int {
        0
    }
    extern "C" fn rc_1(_a: *const c_char) -> c_int {
        0
    }
    NativePluginHandle {
        abi_version: abi,
        init: np_init,
        start: rc,
        stop: rc,
        status: ret_status,
        shutdown: rc,
        emergency_stop: rc_on,
        tools_list: tools.then_some(ret_null_0 as NpToolsListFn),
        tool_execute: exec.then_some(ret_null_3 as NpToolExecuteFn),
        job_poll: poll.then_some(ret_null_1 as NpJobPollFn),
        job_cancel: cancel.then_some(rc_1 as NpJobCancelFn),
        free_string: free.then_some(free_ptr as NpFreeStringFn),
    }
}

#[test]
fn tool_face_pure_lifecycle_is_legal() {
    let h = handle_with(false, false, false, false, false);
    assert_eq!(h.tool_face_error(), None, "纯生命周期插件 = 合法形态");
}

#[test]
fn tool_face_full_set_is_legal() {
    let h = handle_with(true, true, true, true, true);
    assert_eq!(h.tool_face_error(), None, "完整工具面 = 合法形态");
}

#[test]
fn tool_face_requires_paired_tools_list_and_execute() {
    let only_list = handle_with(true, false, false, false, true);
    let err = only_list.tool_face_error().unwrap();
    assert!(err.contains("成对"), "报错点名成对纪律: {err}");

    let only_exec = handle_with(false, true, false, false, true);
    assert!(only_exec.tool_face_error().is_some());
}

#[test]
fn tool_face_requires_free_string() {
    let h = handle_with(true, true, true, true, false);
    let err = h.tool_face_error().unwrap();
    assert!(
        err.contains("np_free_string"),
        "报错点名 free_string: {err}"
    );
}

// ---------------------------------------------------------------------------
// 裸名 / ctx / 常量
// ---------------------------------------------------------------------------

#[test]
fn bare_name_boundaries() {
    assert!(validate_bare_name("a").is_ok());
    assert!(validate_bare_name("scan_now-2").is_ok());
    assert!(validate_bare_name("").is_err());
    assert!(validate_bare_name("../etc").is_err());
    assert!(validate_bare_name("ABC").is_err());
}

#[test]
fn ctx_json_roundtrip_defaults() {
    let ctx = NpToolContext::default();
    assert_eq!(ctx.to_json(), "{}");
    let full = NpToolContext {
        session_key: "agent:main:session:s1".to_string(),
        source: "web".to_string(),
        user: "u".to_string(),
        workspace: "/w".to_string(),
    };
    let parsed: NpToolContext = serde_json::from_str(&full.to_json()).unwrap();
    assert_eq!(parsed, full);
}
