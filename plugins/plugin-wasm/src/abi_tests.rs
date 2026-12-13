//! 布局哨兵三臂识别回归锁（2026-11-03 自持写通道批）。
//!
//! 契约（abi.rs 布局演进纪律）：`struct_size` 哨兵恒在 8 函数之后的固定
//! offset，增补槽（llm-complete / secret-set / config-set）一律追加在哨兵
//! 之后；宿主按自身布局填整表字节数，壳先读哨兵判布局再读其余槽。回归
//! 隐患：若哨兵位随增补漂移，旧布局内存上读哨兵 = 越界读栈垃圾，三臂
//! 判定随机翻转（宿主/壳版本错配时从「诚实失败」劣化为「内存腐坏」）。
//!
//! 直测 [`crate::abi::recognize_callback_layout`] 纯函数——engine_init 的
//! 单例状态不被触碰。宿主短布局的模拟走哨兵形态（全尺寸结构 + 短布局
//! 的 struct_size = 识别分支读到的正是同布局前缀，全程有初始化内存，
//! 无越界读）。

use std::mem::offset_of;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::abi::{HostCallbacks, HostCallbacksLegacy, HostCallbacksLlmOnly};

// -- no-op 桩：每槽一址。函数体互异（各自 fetch_add 独立静态）防链接器
//    identical-folding 把地址合并——地址比对才有意义。

unsafe extern "C" fn s_free_str(_s: *mut c_char) {
    FN_FREE_STR.fetch_add(1, Ordering::Relaxed);
}
unsafe extern "C" fn s_log(_env: *mut c_void, _level: c_int, _msg: *const c_char) {
    FN_LOG.fetch_add(1, Ordering::Relaxed);
}
unsafe extern "C" fn s_now_millis(_env: *mut c_void, _out_ms: *mut u64) -> c_int {
    FN_NOW.fetch_add(1, Ordering::Relaxed);
    0
}
unsafe extern "C" fn s_config_get(
    _env: *mut c_void,
    _key: *const c_char,
    _out_found: *mut c_int,
    _out_value: *mut *mut c_char,
    _out_detail: *mut *mut c_char,
) -> c_int {
    FN_CONFIG_GET.fetch_add(1, Ordering::Relaxed);
    0
}
unsafe extern "C" fn s_secret_get(
    _env: *mut c_void,
    _name: *const c_char,
    _out_value: *mut *mut c_char,
    _out_detail: *mut *mut c_char,
) -> c_int {
    FN_SECRET_GET.fetch_add(1, Ordering::Relaxed);
    0
}
unsafe extern "C" fn s_workspace_read(
    _env: *mut c_void,
    _rel: *const c_char,
    _out_b64: *mut *mut c_char,
    _out_detail: *mut *mut c_char,
) -> c_int {
    FN_WS_READ.fetch_add(1, Ordering::Relaxed);
    0
}
unsafe extern "C" fn s_data_dir_path(
    _env: *mut c_void,
    _out_path: *mut *mut c_char,
    _out_detail: *mut *mut c_char,
) -> c_int {
    FN_DATA_DIR.fetch_add(1, Ordering::Relaxed);
    0
}
unsafe extern "C" fn s_http_send(
    _env: *mut c_void,
    _req: *const c_char,
    _out_json: *mut *mut c_char,
    _out_detail: *mut *mut c_char,
) -> c_int {
    FN_HTTP.fetch_add(1, Ordering::Relaxed);
    0
}
unsafe extern "C" fn s_tool_invoke(
    _env: *mut c_void,
    _tool: *const c_char,
    _args: *const c_char,
    _out: *mut *mut c_char,
    _out_detail: *mut *mut c_char,
) -> c_int {
    FN_TOOL.fetch_add(1, Ordering::Relaxed);
    0
}
unsafe extern "C" fn s_llm_complete(
    _env: *mut c_void,
    _prompt: *const c_char,
    _max_tokens: u32,
    _out: *mut *mut c_char,
    _out_detail: *mut *mut c_char,
) -> c_int {
    FN_LLM.fetch_add(1, Ordering::Relaxed);
    0
}

static FN_FREE_STR: AtomicUsize = AtomicUsize::new(0);
static FN_LOG: AtomicUsize = AtomicUsize::new(0);
static FN_NOW: AtomicUsize = AtomicUsize::new(0);
static FN_CONFIG_GET: AtomicUsize = AtomicUsize::new(0);
static FN_SECRET_GET: AtomicUsize = AtomicUsize::new(0);
static FN_WS_READ: AtomicUsize = AtomicUsize::new(0);
static FN_DATA_DIR: AtomicUsize = AtomicUsize::new(0);
static FN_HTTP: AtomicUsize = AtomicUsize::new(0);
static FN_TOOL: AtomicUsize = AtomicUsize::new(0);
static FN_LLM: AtomicUsize = AtomicUsize::new(0);

/// 基础槽位期望表（三种布局的前缀字段同名同型——legacy 结构作基础形态，
/// 逐槽断言时按字段比对；fn 指针字段 `==` 即地址比对）。
const BASE: HostCallbacksLegacy = HostCallbacksLegacy {
    free_str: s_free_str,
    log: s_log,
    now_millis: s_now_millis,
    config_get: s_config_get,
    secret_get: s_secret_get,
    workspace_read: s_workspace_read,
    data_dir_path: s_data_dir_path,
    http_send: s_http_send,
    tool_invoke: s_tool_invoke,
    struct_size: 0,
};

/// llm 增补槽期望（Option 整值比对——不走 fn 指针裸 `==`，免
/// ambiguous_fn_ptr_comparisons 告警）。
const EXPECT_LLM: Option<
    unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        u32,
        *mut *mut c_char,
        *mut *mut c_char,
    ) -> c_int,
> = Some(s_llm_complete);

fn assert_base_mapped(got: &HostCallbacks) {
    // fn_addr_eq：双方同为 fn 指针字段（类型统一无碍）；地址比对在同
    // codegen unit 内有意义（桩函数体互异防 folding，见上）。逐点直呼
    // （泛型函数别名会钉死单一实例化，跨槽复用必炸）。
    assert!(
        std::ptr::fn_addr_eq(got.free_str, BASE.free_str),
        "free_str mis-mapped"
    );
    assert!(std::ptr::fn_addr_eq(got.log, BASE.log), "log mis-mapped");
    assert!(
        std::ptr::fn_addr_eq(got.now_millis, BASE.now_millis),
        "now_millis mis-mapped"
    );
    assert!(
        std::ptr::fn_addr_eq(got.config_get, BASE.config_get),
        "config_get mis-mapped"
    );
    assert!(
        std::ptr::fn_addr_eq(got.secret_get, BASE.secret_get),
        "secret_get mis-mapped"
    );
    assert!(
        std::ptr::fn_addr_eq(got.workspace_read, BASE.workspace_read),
        "workspace_read mis-mapped"
    );
    assert!(
        std::ptr::fn_addr_eq(got.data_dir_path, BASE.data_dir_path),
        "data_dir_path mis-mapped"
    );
    assert!(
        std::ptr::fn_addr_eq(got.http_send, BASE.http_send),
        "http_send mis-mapped"
    );
    assert!(
        std::ptr::fn_addr_eq(got.tool_invoke, BASE.tool_invoke),
        "tool_invoke mis-mapped"
    );
}

/// 哨兵同位性 + 三尺寸互异且递增（legacy < llm-only < full）。哨兵位
/// 漂移 = 本用例当场红，三臂判定不再可能读到栈垃圾。
#[test]
fn layout_sentinel_fixed_across_all_arms() {
    let legacy = offset_of!(HostCallbacksLegacy, struct_size);
    let mid = offset_of!(HostCallbacksLlmOnly, struct_size);
    let full = offset_of!(HostCallbacks, struct_size);
    assert_eq!(legacy, mid, "sentinel offset must match legacy arm");
    assert_eq!(legacy, full, "sentinel offset must match llm-only arm");

    let (l, m, f) = (
        std::mem::size_of::<HostCallbacksLegacy>(),
        std::mem::size_of::<HostCallbacksLlmOnly>(),
        std::mem::size_of::<HostCallbacks>(),
    );
    assert!(l < m, "legacy {l} < llm-only {m}");
    assert!(m < f, "llm-only {m} < full {f}");
}

#[test]
fn recognize_full_layout_passthrough() {
    let cb = HostCallbacks {
        free_str: BASE.free_str,
        log: BASE.log,
        now_millis: BASE.now_millis,
        config_get: BASE.config_get,
        secret_get: BASE.secret_get,
        workspace_read: BASE.workspace_read,
        data_dir_path: BASE.data_dir_path,
        http_send: BASE.http_send,
        tool_invoke: BASE.tool_invoke,
        struct_size: std::mem::size_of::<HostCallbacks>(),
        llm_complete: Some(s_llm_complete),
        secret_set: None,
        config_set: None,
    };
    let got = unsafe { crate::abi::recognize_callback_layout(&raw const cb) }
        .expect("full layout recognized");
    assert_base_mapped(&got);
    assert_eq!(
        got.struct_size,
        std::mem::size_of::<HostCallbacks>(),
        "sentinel passthrough"
    );
    assert!(
        got.llm_complete
            .is_some_and(|f| std::ptr::fn_addr_eq(f, EXPECT_LLM.unwrap())),
        "full arm keeps llm slot"
    );
}

#[test]
fn recognize_llm_only_layout_maps_llm_fills_writes_none() {
    // BUG-20261213-028：直接传入真实短布局 HostCallbacksLlmOnly 栈对象，
    // 经裸指针只读固定偏移哨兵与匹配长度，严禁构造越界 &HostCallbacks。
    let mid = HostCallbacksLlmOnly {
        free_str: BASE.free_str,
        log: BASE.log,
        now_millis: BASE.now_millis,
        config_get: BASE.config_get,
        secret_get: BASE.secret_get,
        workspace_read: BASE.workspace_read,
        data_dir_path: BASE.data_dir_path,
        http_send: BASE.http_send,
        tool_invoke: BASE.tool_invoke,
        struct_size: std::mem::size_of::<HostCallbacksLlmOnly>(),
        llm_complete: Some(s_llm_complete),
    };
    let got = unsafe { crate::abi::recognize_callback_layout((&raw const mid).cast()) }
        .expect("llm-only layout recognized");
    assert_base_mapped(&got);
    assert_eq!(got.struct_size, std::mem::size_of::<HostCallbacksLlmOnly>());
    assert!(
        got.llm_complete
            .is_some_and(|f| std::ptr::fn_addr_eq(f, EXPECT_LLM.unwrap())),
        "llm-only arm preserves llm slot"
    );
    assert!(got.secret_set.is_none(), "write slots absent in mid layout");
    assert!(got.config_set.is_none(), "write slots absent in mid layout");
}

#[test]
fn recognize_legacy_layout_fills_all_appended_slots_none() {
    // 直接传入真实 HostCallbacksLegacy 栈对象（长度小于 HostCallbacks）。
    let legacy = HostCallbacksLegacy {
        struct_size: std::mem::size_of::<HostCallbacksLegacy>(),
        ..BASE
    };
    let got = unsafe { crate::abi::recognize_callback_layout((&raw const legacy).cast()) }
        .expect("legacy layout recognized");
    assert_base_mapped(&got);
    assert_eq!(got.struct_size, std::mem::size_of::<HostCallbacksLegacy>());
    assert!(got.llm_complete.is_none(), "legacy arm has no llm slot");
    assert!(got.secret_set.is_none());
    assert!(got.config_set.is_none());
}

#[test]
fn recognize_unknown_size_and_null_honest_failure() {
    let Err(err) = (unsafe { crate::abi::recognize_callback_layout(std::ptr::null()) }) else {
        panic!("null callbacks pointer must fail honestly");
    };
    assert!(err.contains("null"), "{err}");

    let mut cb = HostCallbacks {
        free_str: BASE.free_str,
        log: BASE.log,
        now_millis: BASE.now_millis,
        config_get: BASE.config_get,
        secret_get: BASE.secret_get,
        workspace_read: BASE.workspace_read,
        data_dir_path: BASE.data_dir_path,
        http_send: BASE.http_send,
        tool_invoke: BASE.tool_invoke,
        struct_size: 3, // 三臂都不认的垃圾哨兵
        llm_complete: None,
        secret_set: None,
        config_set: None,
    };
    let Err(err) = (unsafe { crate::abi::recognize_callback_layout(&raw const cb) }) else {
        panic!("unknown sentinel must fail honestly");
    };
    assert!(err.contains("struct size mismatch"), "{err}");
    // 哨兵漂移位（host 半更新：比 full 大但不等于任一已知臂）同样拒——
    // 这是哨兵纪律要防的「增补槽插到哨兵之前」形态。
    cb.struct_size = std::mem::size_of::<HostCallbacks>() + 8;
    let Err(err) = (unsafe { crate::abi::recognize_callback_layout(&raw const cb) }) else {
        panic!("half-updated host sentinel must fail honestly");
    };
    assert!(err.contains("struct size mismatch"), "{err}");
}

/// BUG-20261213-028：nvwa_call_export 收到空 out_json 指针必须诚实返回 BAD_ARGS，不解引用崩溃。
#[test]
fn call_export_rejects_null_out_json_honestly() {
    let rc = unsafe {
        crate::nvwa_call_export(
            999,
            c"execute".as_ptr(),
            c"{}".as_ptr(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, crate::abi::status::BAD_ARGS);
}

/// BUG-20261213-029：缓存根目录含单引号（如 O'Brien）时 wasmtime-cache.toml 仍可正常加载。
#[test]
fn enable_workspace_cache_handles_apostrophe_in_path() {
    let root = std::env::temp_dir().join(format!("plugin_wasm_o'brien_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let res = crate::abi::enable_workspace_cache(&root);
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        res.is_ok(),
        "apostrophe path must load cache cleanly: {:?}",
        res.err()
    );
}

#[test]
fn enable_workspace_cache_handles_del_char_in_path() {
    // BUG-20261213-033 回归锁：U+007F（DEL）在 TOML basic string 中必须转义，
    // serde_json 不转义它（JSON 与 TOML 转义集唯一分歧）。NTFS/ext4 均允许
    // 0x7F 出现在目录名——未转义时 wasmtime 的 TOML 解析必败退回无缓存。
    let root = std::env::temp_dir().join(format!(
        "plugin_wasm_del\u{7f}char_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    let res = crate::abi::enable_workspace_cache(&root);
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        res.is_ok(),
        "path containing U+007F must load cache cleanly: {:?}",
        res.err()
    );
}

// ---------------------------------------------------------------------------
// BUG-20261211-005：错误槽/字符串归还两导出补屏障后的契约不变
// ---------------------------------------------------------------------------

#[test]
fn last_error_and_free_string_contract_holds_behind_barrier() {
    use std::ffi::CStr;

    // 空错误槽也必须是非空 C 串（NULL 是 panic 兜底专属形态）。
    let p = crate::nvwa_last_error();
    assert!(!p.is_null());
    // 内容是线程局部的：本线程未写过错误 → 空串。
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    assert_eq!(s, "");
    // 归还真实指针 + 空指针容忍，均不 panic。
    unsafe { crate::nvwa_free_string(p) };
    unsafe { crate::nvwa_free_string(std::ptr::null_mut()) };

    // 写槽后读回原文（屏障不吞数据）。
    crate::set_err("probe detail 7");
    let p = crate::nvwa_last_error();
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    assert_eq!(s, "probe detail 7");
    unsafe { crate::nvwa_free_string(p) };
    crate::set_err("");
}
