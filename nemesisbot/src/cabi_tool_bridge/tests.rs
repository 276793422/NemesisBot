//! 工具桥测试：信封映射 / 受理文案 / 伴生三件套 / FFI 遏制 / 量纲帽 /
//! 出站凭据复扫。合成句柄（函数指针拼装，无 DLL——native_plugin_loader
//! tests 同源纪律）；真 DLL 全链归夹具插件（⑥）与 P0 验收。

use super::*;
use std::os::raw::c_int;
use std::ptr;

use nemesis_agent::r#loop::Tool;
use nemesis_plugin::native_plugin::{NATIVE_PLUGIN_ABI_VERSION, NP_ERR_NOT_FOUND};

// ---------------------------------------------------------------------------
// 合成导出函数（插件侧形态：分配 CString::into_raw，宿主经 free_string 归还）
// ---------------------------------------------------------------------------

extern "C" fn synth_abi() -> u32 {
    NATIVE_PLUGIN_ABI_VERSION
}
extern "C" fn synth_rc0() -> c_int {
    0
}
unsafe extern "C" fn synth_np_init(
    _host: *const nemesis_plugin::HostServices,
    _config: *const c_char,
) -> c_int {
    0
}
extern "C" fn synth_estop_ok(_on: c_int) -> c_int {
    0
}
unsafe extern "C" fn synth_ret_null() -> *mut c_char {
    ptr::null_mut()
}
/// 三参形态的 NULL 返回（np_tool_execute 签名一致——工具面 NULL 测试消费）。
unsafe extern "C" fn synth_tool_null(
    _name: *const c_char,
    _args: *const c_char,
    _ctx: *const c_char,
) -> *mut c_char {
    ptr::null_mut()
}
unsafe extern "C" fn synth_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        drop(unsafe { CString::from_raw(ptr) });
    }
}

/// 把 NpToolResult 序列化成插件返回形态。
fn envelope_json(r: &NpToolResult) -> *mut c_char {
    let s = serde_json::to_string(r).unwrap();
    CString::new(s).unwrap().into_raw()
}

/// 把 NpJobStatus 序列化成插件返回形态。
fn job_json(s: NpJobStatus) -> *mut c_char {
    let s = serde_json::to_string(&s).unwrap();
    CString::new(s).unwrap().into_raw()
}

unsafe extern "C" fn synth_tool_ok(
    _name: *const c_char,
    _args: *const c_char,
    _ctx: *const c_char,
) -> *mut c_char {
    envelope_json(&NpToolResult::ok("hello 结果"))
}
unsafe extern "C" fn synth_tool_err(
    _name: *const c_char,
    _args: *const c_char,
    _ctx: *const c_char,
) -> *mut c_char {
    envelope_json(&NpToolResult::err("插件业务失败原因"))
}
unsafe extern "C" fn synth_tool_accept(
    _name: *const c_char,
    _args: *const c_char,
    _ctx: *const c_char,
) -> *mut c_char {
    envelope_json(&NpToolResult::accepted("job-42"))
}
unsafe extern "C" fn synth_tool_oversize(
    _name: *const c_char,
    _args: *const c_char,
    _ctx: *const c_char,
) -> *mut c_char {
    envelope_json(&NpToolResult::ok("x".repeat(300 * 1024)))
}
unsafe extern "C" fn synth_tool_credential(
    _name: *const c_char,
    _args: *const c_char,
    _ctx: *const c_char,
) -> *mut c_char {
    // 合成键（AKIA + 16 位 base36）——非真实凭据。刻意不用 AWS 文档
    // canonical 示例键（含 EXAMPLE 七连字）：凭据扫描豁免表把「含 example」
    // 判为文档占位符直接跳过，用它测不出脱敏通路。nemesis-security
    // cov_tests 同源选型（已证明命中 aws_access_key 且不在豁免表）。
    envelope_json(&NpToolResult::ok("the key is AKIANCDC6VFQTFGRMBKW in test"))
}
unsafe extern "C" fn synth_tool_accept_with_note(
    _name: *const c_char,
    _args: *const c_char,
    _ctx: *const c_char,
) -> *mut c_char {
    let mut r = NpToolResult::accepted("job-7");
    r.content = "排队中".to_string();
    envelope_json(&r)
}

unsafe extern "C" fn synth_poll_running(_job_id: *const c_char) -> *mut c_char {
    job_json(NpJobStatus::running())
}
unsafe extern "C" fn synth_poll_done(_job_id: *const c_char) -> *mut c_char {
    job_json(NpJobStatus::done("job 完成", false))
}
unsafe extern "C" fn synth_poll_done_err(_job_id: *const c_char) -> *mut c_char {
    job_json(NpJobStatus::done("job 失败", true))
}
unsafe extern "C" fn synth_poll_unknown(_job_id: *const c_char) -> *mut c_char {
    job_json(NpJobStatus::unknown())
}
unsafe extern "C" fn synth_cancel_ok(_job_id: *const c_char) -> c_int {
    0
}
unsafe extern "C" fn synth_cancel_notfound(_job_id: *const c_char) -> c_int {
    NP_ERR_NOT_FOUND
}
unsafe extern "C" fn synth_cancel_boom(_job_id: *const c_char) -> c_int {
    -9
}

// ---------------------------------------------------------------------------
// 句柄 / 桥拼装
// ---------------------------------------------------------------------------

fn tool_handle(tool_execute: NpToolExecuteFnAlias) -> NativePluginHandle {
    NativePluginHandle {
        abi_version: synth_abi,
        init: synth_np_init,
        start: synth_rc0,
        stop: synth_rc0,
        status: synth_ret_null,
        shutdown: synth_rc0,
        emergency_stop: synth_estop_ok,
        tools_list: None,
        tool_execute: Some(tool_execute),
        job_poll: None,
        job_cancel: None,
        free_string: Some(synth_free),
        ui_manifest: None,
        ui_resource: None,
        plugin_name: None,
    }
}

fn job_handle(
    job_poll: Option<NpJobPollFnAlias>,
    job_cancel: Option<NpJobCancelFnAlias>,
) -> NativePluginHandle {
    NativePluginHandle {
        abi_version: synth_abi,
        init: synth_np_init,
        start: synth_rc0,
        stop: synth_rc0,
        status: synth_ret_null,
        shutdown: synth_rc0,
        emergency_stop: synth_estop_ok,
        tools_list: None,
        tool_execute: None,
        job_poll,
        job_cancel,
        free_string: Some(synth_free),
        ui_manifest: None,
        ui_resource: None,
        plugin_name: None,
    }
}

type NpToolExecuteFnAlias =
    unsafe extern "C" fn(*const c_char, *const c_char, *const c_char) -> *mut c_char;
type NpJobPollFnAlias = unsafe extern "C" fn(*const c_char) -> *mut c_char;
type NpJobCancelFnAlias = unsafe extern "C" fn(*const c_char) -> c_int;

fn sync_bridge(handle: NativePluginHandle, bare: &str) -> NativeToolBridge {
    NativeToolBridge {
        plugin: "plugin_test".to_string(),
        full_name: format!("fx_{bare}"),
        bare_name: bare.to_string(),
        desc: NpToolDescriptor {
            name: bare.to_string(),
            description: "测试工具".to_string(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
            operation_type: "read".to_string(),
            min_tier: "big".to_string(),
            mode: "sync".to_string(),
        },
        prefix: "fx".to_string(),
        handle,
        workspace: ".".to_string(),
        audit: None,
    }
}

fn job_bridge(handle: NativePluginHandle, kind: JobToolKind) -> NativeJobToolBridge {
    NativeJobToolBridge {
        plugin: "plugin_test".to_string(),
        prefix: "fx".to_string(),
        kind,
        min_tier: "big".to_string(),
        handle,
        audit: None,
    }
}

fn ctx() -> RequestContext {
    RequestContext::new("web", "chat-1", "tester", "agent:main:session:t1")
}

// ---------------------------------------------------------------------------
// 主工具桥：信封映射
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sync_tool_ok_roundtrip() {
    let out = sync_bridge(tool_handle(synth_tool_ok), "ping")
        .execute("{}", &ctx())
        .await
        .unwrap();
    assert_eq!(out, "hello 结果");
}

#[tokio::test]
async fn sync_tool_is_error_maps_to_err() {
    let err = sync_bridge(tool_handle(synth_tool_err), "boom")
        .execute("{}", &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("插件业务失败原因"), "{err}");
}

#[tokio::test]
async fn async_acceptance_message_names_companions() {
    let out = sync_bridge(tool_handle(synth_tool_accept), "spawn_thing")
        .execute("{}", &ctx())
        .await
        .unwrap();
    assert!(out.contains("job-42"), "{out}");
    assert!(out.contains("fx_job_output"), "{out}");
    assert!(out.contains("fx_job_wait"), "{out}");
    assert!(out.contains("fx_job_cancel"), "{out}");
}

#[tokio::test]
async fn async_acceptance_note_passthrough() {
    // 受理信封附 content = 插件备注行透传（不丢信息）。
    let out = sync_bridge(tool_handle(synth_tool_accept_with_note), "queued")
        .execute("{}", &ctx())
        .await
        .unwrap();
    assert!(out.contains("job-7"), "{out}");
    assert!(out.contains("插件备注: 排队中"), "{out}");
}

#[tokio::test]
async fn ffi_null_returns_honest_error() {
    let err = sync_bridge(tool_handle(synth_tool_null), "nullish")
        .execute("{}", &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("NULL"), "{err}");
}

#[tokio::test]
async fn args_with_nul_rejected_before_ffi() {
    let err = sync_bridge(tool_handle(synth_tool_ok), "ping")
        .execute("{}\u{0}", &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("NUL"), "{err}");
}

#[tokio::test]
async fn oversize_output_capped_with_note() {
    let out = sync_bridge(tool_handle(synth_tool_oversize), "big_out")
        .execute("{}", &ctx())
        .await
        .unwrap();
    assert!(out.len() < 300 * 1024, "必须被帽截断");
    assert!(out.contains("已截断"), "截断注记缺失: {out}");
}

#[tokio::test]
async fn output_credentials_redacted() {
    let out = sync_bridge(tool_handle(synth_tool_credential), "leaky")
        .execute("{}", &ctx())
        .await
        .unwrap();
    assert!(
        !out.contains("AKIANCDC6VFQTFGRMBKW"),
        "凭据原文不得出桥: {out}"
    );
}

// ---------------------------------------------------------------------------
// FFI 遏制（宿主侧闭包 panic → 结构化错误）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn host_side_panic_contained_by_catch_unwind() {
    let err = plugin_string_call(tool_handle(synth_tool_ok), || -> *mut c_char {
        panic!("宿主胶水 panic");
    })
    .await
    .unwrap_err();
    assert!(err.contains("panic"), "{err}");
}

// ---------------------------------------------------------------------------
// 伴生 job 三件套
// ---------------------------------------------------------------------------

#[tokio::test]
async fn job_output_maps_running_done_unknown() {
    let ctx = ctx();
    // running → Ok 诚实「运行中」
    let out = job_bridge(
        job_handle(Some(synth_poll_running), None),
        JobToolKind::Output,
    )
    .execute(r#"{"job_id":"j1"}"#, &ctx)
    .await
    .unwrap();
    assert!(out.contains("运行中"), "{out}");
    // done → Ok 结果文本
    let out = job_bridge(job_handle(Some(synth_poll_done), None), JobToolKind::Output)
        .execute(r#"{"job_id":"j1"}"#, &ctx)
        .await
        .unwrap();
    assert_eq!(out, "job 完成");
    // done + is_error → Err
    let err = job_bridge(
        job_handle(Some(synth_poll_done_err), None),
        JobToolKind::Output,
    )
    .execute(r#"{"job_id":"j1"}"#, &ctx)
    .await
    .unwrap_err();
    assert!(err.contains("job 失败"), "{err}");
    // unknown → Ok 诚实「已回收」
    let out = job_bridge(
        job_handle(Some(synth_poll_unknown), None),
        JobToolKind::Output,
    )
    .execute(r#"{"job_id":"gone"}"#, &ctx)
    .await
    .unwrap();
    assert!(out.contains("不存在或已被回收"), "{out}");
}

#[tokio::test]
async fn job_wait_done_and_honest_timeout() {
    let ctx = ctx();
    // done 即返
    let out = job_bridge(job_handle(Some(synth_poll_done), None), JobToolKind::Wait)
        .execute(r#"{"job_id":"j1"}"#, &ctx)
        .await
        .unwrap();
    assert_eq!(out, "job 完成");
    // running + 1s 上限 → 诚实超时（POLL_INTERVAL 500ms → 约 2 轮）
    let out = job_bridge(
        job_handle(Some(synth_poll_running), None),
        JobToolKind::Wait,
    )
    .execute(r#"{"job_id":"j1","timeout_secs":1}"#, &ctx)
    .await
    .unwrap();
    assert!(out.contains("等待超时"), "{out}");
    assert!(out.contains("仍在运行"), "{out}");
}

#[tokio::test]
async fn job_cancel_maps_rc() {
    let ctx = ctx();
    // 0 = 受理
    let out = job_bridge(job_handle(None, Some(synth_cancel_ok)), JobToolKind::Cancel)
        .execute(r#"{"job_id":"j1"}"#, &ctx)
        .await
        .unwrap();
    assert!(out.contains("已受理"), "{out}");
    // NOT_FOUND = 回收
    let out = job_bridge(
        job_handle(None, Some(synth_cancel_notfound)),
        JobToolKind::Cancel,
    )
    .execute(r#"{"job_id":"j1"}"#, &ctx)
    .await
    .unwrap();
    assert!(out.contains("不存在或已被回收"), "{out}");
    // 其余 rc = 诚实报错
    let err = job_bridge(
        job_handle(None, Some(synth_cancel_boom)),
        JobToolKind::Cancel,
    )
    .execute(r#"{"job_id":"j1"}"#, &ctx)
    .await
    .unwrap_err();
    assert!(err.contains("rc=-9"), "{err}");
}

#[tokio::test]
async fn job_tools_reject_bad_args() {
    let ctx = ctx();
    let b = job_bridge(job_handle(Some(synth_poll_done), None), JobToolKind::Output);
    // 非法 JSON
    let err = b.execute("not-json", &ctx).await.unwrap_err();
    assert!(err.contains("解析失败"), "{err}");
    // 缺 job_id
    let err = b.execute("{}", &ctx).await.unwrap_err();
    assert!(err.contains("job_id"), "{err}");
    // 空 job_id
    let err = b.execute(r#"{"job_id":""}"#, &ctx).await.unwrap_err();
    assert!(err.contains("非法"), "{err}");
}

// ---------------------------------------------------------------------------
// 纯函数：伴生档位取最宽 / 截断 char boundary
// ---------------------------------------------------------------------------

#[test]
fn companion_min_tier_takes_widest() {
    let mk = |min_tier: &str, mode: &str| NpToolDescriptor {
        name: "t".to_string(),
        description: String::new(),
        parameters: serde_json::Value::Null,
        operation_type: "read".to_string(),
        min_tier: min_tier.to_string(),
        mode: mode.to_string(),
    };
    // async mini + async big → mini（最宽——伴生工具必须同档可用）
    assert_eq!(
        companion_min_tier(&[mk("mini", "async"), mk("big", "async")]),
        "mini"
    );
    // 只有 sync 工具 → big 兜底（不会被注册，纯防御）
    assert_eq!(companion_min_tier(&[mk("big", "sync")]), "big");
    // 空 → big 兜底
    assert_eq!(companion_min_tier(&[]), "big");
    // 未知档位值按 big 兜底（与 plugin_min_tier_rank 语义一致）
    assert_eq!(companion_min_tier(&[mk("garbage", "async")]), "big");
}

#[test]
fn truncate_respects_char_boundary() {
    // 中文字符 3 字节——300 字节边界落在多字节中间必须收缩
    let long = "汉".repeat(200); // 600 字节
    let cut = truncate_err(long.clone());
    assert!(cut.len() <= ERR_TRUNCATE_BYTES + 3, "截断注记内");
    assert!(cut.ends_with('…'));
    assert!((cut.len() - 3).is_multiple_of(3), "完整字符数");
}
