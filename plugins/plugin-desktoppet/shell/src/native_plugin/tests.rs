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
        ui_manifest: None,
        ui_resource: None,
        plugin_name: None,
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
// UI 面一致性校验（ui_face_error）
// ---------------------------------------------------------------------------

/// 在 handle_with 产物上按对填充 UI 面（manifest/resource/free 三位开关）。
fn with_ui(h: NativePluginHandle, manifest: bool, resource: bool) -> NativePluginHandle {
    unsafe extern "C" fn ret_null_0() -> *mut c_char {
        std::ptr::null_mut()
    }
    unsafe extern "C" fn ret_null_1(_a: *const c_char) -> *mut c_char {
        std::ptr::null_mut()
    }
    NativePluginHandle {
        ui_manifest: manifest.then_some(ret_null_0 as NpUiManifestFn),
        ui_resource: resource.then_some(ret_null_1 as NpUiResourceFn),
        ..h
    }
}

#[test]
fn ui_face_pure_no_ui_is_legal() {
    let h = with_ui(handle_with(false, false, false, false, false), false, false);
    assert_eq!(h.ui_face_error(), None, "无 UI 插件 = 合法形态");
}

#[test]
fn ui_face_full_set_is_legal() {
    let h = with_ui(handle_with(false, false, false, false, true), true, true);
    assert_eq!(h.ui_face_error(), None, "完整 UI 面 = 合法形态");
}

#[test]
fn ui_face_requires_paired_symbols() {
    let only_manifest = with_ui(handle_with(false, false, false, false, true), true, false);
    let err = only_manifest.ui_face_error().unwrap();
    assert!(err.contains("成对"), "报错点名成对纪律: {err}");

    let only_resource = with_ui(handle_with(false, false, false, false, true), false, true);
    assert!(only_resource.ui_face_error().is_some());
}

#[test]
fn ui_face_requires_free_string() {
    let h = with_ui(handle_with(false, false, false, false, false), true, true);
    let err = h.ui_face_error().unwrap();
    assert!(
        err.contains("np_free_string"),
        "报错点名 free_string: {err}"
    );
}

// ---------------------------------------------------------------------------
// parse_ui_manifest / parse_ui_resource / validate_ui_resource_name
// ---------------------------------------------------------------------------

fn manifest_json(sections: &str) -> String {
    format!(r#"{{"version":"1.0.0","title":"工作台","sections":[{sections}]}}"#)
}

fn section_json(id: &str, extra: &str) -> String {
    format!(r#"{{"id":"{id}","label":"按钮"{extra}}}"#)
}

#[test]
fn ui_manifest_accepts_valid() {
    let raw = manifest_json(&format!(
        "{},{}",
        section_json("overview", r#","icon":"◈","entry":true"#),
        section_json("about", r#","group":"信息""#)
    ));
    let m = parse_ui_manifest(&raw).expect("合法清单必须通过");
    assert_eq!(m.sections.len(), 2);
    assert!(m.sections[0].entry, "entry 缺省 false、显式 true 生效");
    assert_eq!(m.sections[1].group, "信息");
    assert!(!m.sections[1].entry);
}

#[test]
fn ui_manifest_rejects_empty_sections() {
    let err = parse_ui_manifest(&manifest_json("")).unwrap_err();
    assert!(err.contains("sections"), "报错点名 sections: {err}");
}

#[test]
fn ui_manifest_rejects_duplicate_ids() {
    let raw = manifest_json(&format!(
        "{},{}",
        section_json("dup", ""),
        section_json("dup", "")
    ));
    let err = parse_ui_manifest(&raw).unwrap_err();
    assert!(err.contains("重复"), "报错点名重名: {err}");
}

#[test]
fn ui_manifest_rejects_multiple_entry() {
    let raw = manifest_json(&format!(
        "{},{}",
        section_json("a", r#","entry":true"#),
        section_json("b", r#","entry":true"#)
    ));
    let err = parse_ui_manifest(&raw).unwrap_err();
    assert!(err.contains("entry"), "报错点名 entry: {err}");
}

#[test]
fn ui_manifest_rejects_illegal_id_and_overlong_label() {
    let bad_id = manifest_json(&section_json("../evil", ""));
    assert!(parse_ui_manifest(&bad_id).is_err(), "路径穿越 id 必须被拒");

    let long_label = "标".repeat(65);
    let raw = format!(
        r#"{{"version":"1","title":"t","sections":[{{"id":"a","label":"{long_label}"}}]}}"#
    );
    assert!(parse_ui_manifest(&raw).is_err(), "65 字符 label 必须被拒");
}

#[test]
fn ui_manifest_rejects_bad_version_and_title() {
    let raw = r#"{"version":"","title":"t","sections":[{"id":"a","label":"b"}]}"#;
    assert!(parse_ui_manifest(raw).is_err(), "空 version 必须被拒");

    let raw = r#"{"version":"1","title":"","sections":[{"id":"a","label":"b"}]}"#;
    assert!(parse_ui_manifest(raw).is_err(), "空 title 必须被拒");
}

#[test]
fn ui_manifest_badge_parse_cap_and_default() {
    // 拆参先落绑定——短行跨 edition 2021/2024 的 rustfmt 排版一致
    // （四拷贝字节等价纪律要求两个工作区 fmt 都不动它）。
    let with_badge = section_json("a", r#","badge":"三""#);
    let m = parse_ui_manifest(&manifest_json(&with_badge)).expect("合法 badge 必须通过");
    assert_eq!(m.sections[0].badge, "三");
    let plain = section_json("plain", "");
    let m = parse_ui_manifest(&manifest_json(&plain)).expect("badge 缺席 = 空");
    assert_eq!(m.sections[0].badge, "");

    // 帽 16：16 字符放行、17 字符拒。
    let tmpl = |n: usize| {
        format!(
            r#"{{"version":"1","title":"t","sections":[{{"id":"a","label":"b","badge":"{}"}}]}}"#,
            "批".repeat(n)
        )
    };
    let ok = tmpl(16);
    assert!(parse_ui_manifest(&ok).is_ok(), "16 字符 badge 放行");
    let raw = tmpl(17);
    let err = parse_ui_manifest(&raw).unwrap_err();
    assert!(err.contains("badge"), "报错点名 badge: {err}");
}

#[test]
fn ui_manifest_tool_scope_defaults_read_and_typed_values() {
    // 缺省 read（P0.7：ui_tool_scope 可选，缺省 = 最保守档）。
    let m = parse_ui_manifest(&manifest_json(&section_json("a", ""))).unwrap();
    assert_eq!(m.ui_tool_scope, UiToolScope::Read);
    // 显式三值各归其位。
    for (decl, want) in [
        ("read", UiToolScope::Read),
        ("write", UiToolScope::Write),
        ("all", UiToolScope::All),
    ] {
        let raw = format!(
            r#"{{"version":"1","title":"t","ui_tool_scope":"{decl}","sections":[{{"id":"a","label":"b"}}]}}"#
        );
        let m = parse_ui_manifest(&raw).expect("合法 ui_tool_scope 必须通过");
        assert_eq!(m.ui_tool_scope, want, "decl={decl}");
    }
}

#[test]
fn ui_manifest_tool_scope_unknown_value_fails_closed_to_read() {
    // 未知值不拒载——反序列化 fail-closed 归 read（WARN 在 parse 点补）。
    let raw = r#"{"version":"1","title":"t","ui_tool_scope":"sudo-everything","sections":[{"id":"a","label":"b"}]}"#;
    let m = parse_ui_manifest(raw).expect("未知 ui_tool_scope 值按 read 保守处理，不拒载");
    assert_eq!(m.ui_tool_scope, UiToolScope::Read);
    // 非字符串值同归 read。
    let raw =
        r#"{"version":"1","title":"t","ui_tool_scope":42,"sections":[{"id":"a","label":"b"}]}"#;
    assert_eq!(
        parse_ui_manifest(raw).unwrap().ui_tool_scope,
        UiToolScope::Read
    );
}

#[test]
fn ui_tool_scope_ladder_is_cumulative() {
    // read ⊂ write ⊂ all 累计阶梯（对工具声明 operation_type 预筛）。
    assert!(UiToolScope::Read.allows("read"));
    assert!(!UiToolScope::Read.allows("write"));
    assert!(!UiToolScope::Read.allows("exec"));
    assert!(!UiToolScope::Read.allows("network"));
    assert!(UiToolScope::Write.allows("read"));
    assert!(UiToolScope::Write.allows("write"));
    assert!(!UiToolScope::Write.allows("exec"));
    assert!(!UiToolScope::Write.allows("network"));
    for op in ["read", "write", "exec", "network"] {
        assert!(UiToolScope::All.allows(op), "all 放行 {op}");
    }
    // 未知 op 串：只有 all 放行（read/write 档不猜，保守拒绝）。
    assert!(!UiToolScope::Read.allows("unknown"));
    assert!(!UiToolScope::Write.allows("unknown"));
    assert!(UiToolScope::All.allows("unknown"));
}

#[test]
fn ui_resource_parse_and_rejects_bad_base64() {
    use base64::Engine as _;
    let body = base64::engine::general_purpose::STANDARD.encode("<h1>hi</h1>");
    let raw = format!(r#"{{"mime":"text/html","data_base64":"{body}"}}"#);
    let r = NpUiResource::parse(&raw).expect("合法信封必须通过");
    assert_eq!(r.mime, "text/html");

    let err = NpUiResource::parse(r#"{"mime":"text/html","data_base64":"!!!"}"#).unwrap_err();
    assert!(err.contains("data_base64"), "报错点名 base64: {err}");

    let err = NpUiResource::parse(r#"{"mime":"noslash","data_base64":"aGk="}"#).unwrap_err();
    assert!(err.contains("mime"), "报错点名 mime: {err}");

    let err = NpUiResource::parse(r#"{"mime":"text/html","data_base64":""}"#).unwrap_err();
    assert!(
        err.contains("空"),
        "空载荷必须被拒（资源不存在请返 NULL）: {err}"
    );
}

#[test]
fn ui_resource_name_boundaries() {
    assert!(validate_ui_resource_name("index.html").is_ok());
    assert!(validate_ui_resource_name("assets/app.css").is_ok());
    assert!(validate_ui_resource_name("app-2.js").is_ok());
    assert!(validate_ui_resource_name("").is_err());
    assert!(validate_ui_resource_name("/abs.html").is_err());
    assert!(validate_ui_resource_name("a\\b.html").is_err());
    assert!(validate_ui_resource_name("a/../b.html").is_err());
    assert!(validate_ui_resource_name("./a.html").is_err());
    assert!(validate_ui_resource_name("a//b.html").is_err());
    assert!(validate_ui_resource_name("dir/").is_err());
    assert!(validate_ui_resource_name("A.html").is_err());
    assert!(validate_ui_resource_name("含中文.html").is_err());
    let long = format!("{}.html", "a".repeat(252)); // 257 字符 > 256 帽
    assert!(validate_ui_resource_name(&long).is_err(), "超 256 必须被拒");
    let exact = format!("{}.html", "a".repeat(246)); // 恰 256 字符 = 限内
    assert!(validate_ui_resource_name(&exact).is_ok(), "恰 256 必须放行");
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

/// BUG-20261216-007：多字节超长输入——长度闸先于词表闸，错误面预览
/// 曾直接字节切片 `&name[..8]`（byte 8 落在 3 字节 CJK 字符中间 = 越字符
/// 边界 panic）。修后走字符边界安全截断，诚实 Err 不 panic。
#[test]
fn bare_name_and_ui_resource_multibyte_overlong_honest_err() {
    let cjk65: String = "名".repeat(65); // chars 65 > 64，byte 8 非字符边界
    let e = validate_bare_name(&cjk65).unwrap_err();
    assert!(e.contains("超长"), "{e}");
    let cjk90: String = "名".repeat(90); // 270 字节 > 256，byte 8 非字符边界
    let e = validate_ui_resource_name(&cjk90).unwrap_err();
    assert!(e.contains("超长"), "{e}");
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
