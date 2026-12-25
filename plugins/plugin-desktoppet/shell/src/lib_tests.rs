//! 导出面状态机测试：身份 / 工具表 / UI 面 / 未初始化拒绝 / init / 启停 /
//! 急停冻结 / 活体 auto_stop。
//!
//! 全局槽（插件状态 / 宿主日志 / 进程 env）无天然隔离——每个测试一律先取
//! [`testutil::global_lock()`] 串行，再用 [`reset_state_for_tests`] 清槽。

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::sync::Mutex;

use serde_json::{Value, json};

use super::*;
use crate::host_services::HostServices;
use crate::native_plugin::{NpToolResult, NpUiResource, parse_tools_list, parse_ui_manifest};
use crate::policy::{Phase, UI_SOURCE};
use crate::testutil::{FakePet, TempDir, global_lock, wait_until};
use crate::{executor, platform, policy, tools, ui};

/// 工具的 quit 命令行（与 tools::QUIT_LINE 同形；停机只断连接不发它）
const QUIT_LINE_TEST: &str = r#"{"action":"quit"}"#;

// ---------------------------------------------------------------------------
// 捕获槽 + 测试宿主
// ---------------------------------------------------------------------------

static CAPTURED_LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
static DATA_DIR_REQUESTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static CONFIG_DIR_REQUESTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// 自有配置目录的测试指路牌：None = 缺省路径（不存在的目录——配置缺席形态）
static CONFIG_DIR_OVERRIDE: Mutex<Option<String>> = Mutex::new(None);

extern "C" fn capture_log(level: i32, tag: *const c_char, msg: *const c_char) {
    // SAFETY: 宿主契约——两个指针在调用期有效且以 \0 结尾
    let tag = unsafe { read_c(tag) }.unwrap_or_default();
    let msg = unsafe { read_c(msg) }.unwrap_or_default();
    CAPTURED_LOG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(format!("{level}|{tag}|{msg}"));
}

extern "C" fn capture_data_dir(
    plugin_name: *const c_char,
    buf: *mut c_char,
    buf_len: usize,
) -> i32 {
    // SAFETY: 插件名指针调用期有效且以 \0 结尾
    let name = unsafe { read_c(plugin_name) }.unwrap_or_default();
    DATA_DIR_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(name);
    write_path_to_buf("C:\\desktoppet-test-data", buf, buf_len)
}

extern "C" fn capture_config_dir(
    plugin_name: *const c_char,
    buf: *mut c_char,
    buf_len: usize,
) -> i32 {
    // SAFETY: 插件名指针调用期有效且以 \0 结尾
    let name = unsafe { read_c(plugin_name) }.unwrap_or_default();
    CONFIG_DIR_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(name);
    let dir = CONFIG_DIR_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| "C:\\desktoppet-test-config-absent".to_string());
    write_path_to_buf(&dir, buf, buf_len)
}

/// 照宿主契约把路径写进缓冲（返回写入字节数，不含 \0）
fn write_path_to_buf(path: &str, buf: *mut c_char, buf_len: usize) -> i32 {
    let bytes = path.as_bytes();
    if bytes.len() + 1 > buf_len {
        return -1;
    }
    // SAFETY: buf 由调用方（本 crate 的 plugin_data_dir）分配且容量 buf_len
    unsafe {
        for (i, b) in bytes.iter().enumerate() {
            buf.add(i).write(*b as c_char);
        }
        buf.add(bytes.len()).write(0);
    }
    bytes.len() as i32
}

fn test_host() -> HostServices {
    HostServices {
        version: 3,
        log: Some(capture_log),
        get_workspace_dir: None,
        get_plugin_data_dir: Some(capture_data_dir),
        get_plugin_config_dir: None,
        file_exists: None,
        file_size: None,
        download_file: None,
        free_string: None,
        decode_png: None,
        llm_complete: None,
        get_plugin_owned_config_dir: None,
        secret_get: None,
        request_consumer: None,
    }
}

/// 给了自有配置目录的宿主（目录由 `CONFIG_DIR_OVERRIDE` 指路，默认指一个
/// 不存在的路径 = 配置缺席形态）。
fn test_host_with_config() -> HostServices {
    HostServices {
        get_plugin_owned_config_dir: Some(capture_config_dir),
        ..test_host()
    }
}

fn set_config_dir(dir: &TempDir) {
    *CONFIG_DIR_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(dir.path.to_string_lossy().into_owned());
}

fn clear_config_dir() {
    *CONFIG_DIR_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
}

// ---------------------------------------------------------------------------
// 测试辅助
// ---------------------------------------------------------------------------

/// 进程 env 写入守卫（写 env 是进程全局态——持 global_lock 期间使用）
struct EnvGuard {
    keys: Vec<&'static str>,
}

impl EnvGuard {
    fn set(vars: &[(&'static str, &str)]) -> Self {
        for (key, value) in vars {
            // SAFETY: 测试进程持 testutil::global_lock() 期间单线程写 env
            unsafe { std::env::set_var(key, value) };
        }
        Self {
            keys: vars.iter().map(|(k, _)| *k).collect(),
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for key in &self.keys {
            // SAFETY: 同上
            unsafe { std::env::remove_var(key) };
        }
    }
}

fn status_json() -> Option<Value> {
    // SAFETY: 导出函数按 FFI 契约调用；返回指针经 np_free_string 归还
    unsafe {
        let ptr = np_status();
        if ptr.is_null() {
            return None;
        }
        let text = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        np_free_string(ptr);
        Some(serde_json::from_str(&text).expect("np_status 载荷应是 JSON"))
    }
}

fn call_tool(name: &str, args: Option<&str>, ctx: Option<&str>) -> NpToolResult {
    let name_c = CString::new(name).expect("工具名可编码");
    let args_c = args.map(|a| CString::new(a).expect("args 可编码"));
    let ctx_c = ctx.map(|c| CString::new(c).expect("ctx 可编码"));
    // SAFETY: 入参 C 串在本调用期存活；返回指针随后归还
    unsafe {
        let ptr = np_tool_execute(
            name_c.as_ptr(),
            args_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
            ctx_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
        );
        assert!(!ptr.is_null(), "工具返回不应是 NULL");
        let text = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        np_free_string(ptr);
        NpToolResult::parse(&text).expect("工具结果应是合法信封")
    }
}

fn ctx_json(source: &str) -> String {
    json!({
        "session_key": "agent:lib-test:session:s1",
        "source": source,
        "user": "tester",
        "workspace": "C:\\tmp",
    })
    .to_string()
}

fn tool_err(name: &str, args: Option<&str>, ctx: Option<&str>) -> String {
    let result = call_tool(name, args, ctx);
    assert!(
        result.is_error,
        "应是错误信封，得到 {name} -> {}",
        result.content
    );
    result.content
}

fn init_with_test_host() -> c_int {
    let host = test_host();
    // SAFETY: host 指向调用期有效的栈上 vtable；config 传 null
    unsafe { np_init(&host, std::ptr::null()) }
}

/// 每个动全局槽的测试的起手式：取串行锁 + 清状态槽 + 清急停旗标
fn begin_case() -> std::sync::MutexGuard<'static, ()> {
    let guard = global_lock();
    reset_state_for_tests();
    let _ = np_emergency_stop(0);
    guard
}

/// 隔离 env：私有端口文件 + 不存在的执行体覆盖（监督器不会真的拉起桌宠）
fn isolated_env(dir: &TempDir) -> EnvGuard {
    EnvGuard::set(&[
        (
            executor::PORT_FILE_OVERRIDE_ENV,
            dir.join("pet.port").to_str().expect("端口文件路径可编码"),
        ),
        (
            executor::EXE_OVERRIDE_ENV,
            "C:\\nonexistent\\desktop-pet.exe",
        ),
    ])
}

// ---------------------------------------------------------------------------
// 纯函数面
// ---------------------------------------------------------------------------

#[test]
fn path_from_cbuf_round_trips_unicode_path() {
    let text = "C:\\用户\\三科道长\\desktop-pet.port";
    // 宿主契约形态：缓冲带 \0 槽位，written 不含 \0
    let mut buf: Vec<c_char> = text.bytes().map(|b| b as c_char).collect();
    buf.push(0);
    let restored = path_from_cbuf(&buf, text.len() as i32);
    assert_eq!(restored.as_ref(), Some(&std::path::PathBuf::from(text)));
}

#[test]
fn path_from_cbuf_rejects_non_success_writes() {
    let text = "C:\\somewhere\\pet.port";
    let buf: Vec<c_char> = text.bytes().map(|b| b as c_char).collect();
    // 负数 = 错误码；0 = 没写字节
    assert_eq!(path_from_cbuf(&buf, -1), None);
    assert_eq!(path_from_cbuf(&buf, 0), None);
    // 截断形态：written >= 缓冲长度
    assert_eq!(path_from_cbuf(&buf, buf.len() as i32), None);
    // 空白路径不采纳
    let blank: Vec<c_char> = "   ".bytes().map(|b| b as c_char).collect();
    assert_eq!(path_from_cbuf(&blank, blank.len() as i32 - 1), None);
    // 内嵌 NUL（半个 C 串）不采纳
    let mut with_nul: Vec<c_char> = "C:\\a\0b".bytes().map(|b| b as c_char).collect();
    with_nul.pop(); // 去掉末尾 NUL，把内嵌 NUL 留在 written 范围内
    assert_eq!(path_from_cbuf(&with_nul, with_nul.len() as i32), None);
}

// ---------------------------------------------------------------------------
// 身份 / 工具表 / UI 面（不依赖 init 态）
// ---------------------------------------------------------------------------

#[test]
fn identity_exports_report_abi_and_name() {
    let _guard = begin_case();
    assert_eq!(np_abi_version(), NATIVE_PLUGIN_ABI_VERSION);
    assert_eq!(np_abi_version(), 3);
    // SAFETY: 纯读导出；返回指针经 np_free_string 归还
    let name = unsafe {
        let ptr = np_plugin_name();
        let text = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        np_free_string(ptr);
        text
    };
    assert_eq!(name, "desktoppet");
}

#[test]
fn tools_list_has_five_tools() {
    let _guard = begin_case();
    // SAFETY: 纯读导出；返回指针经 np_free_string 归还
    let raw = unsafe {
        let ptr = np_tools_list();
        let text = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        np_free_string(ptr);
        text
    };
    let list = parse_tools_list(&raw).expect("工具表应通过宿主侧校验");
    let names: Vec<&str> = list.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            tools::TOOL_QUERY,
            tools::TOOL_ACT,
            tools::TOOL_LAUNCH,
            tools::TOOL_QUIT,
            tools::TOOL_AUTO_START
        ]
    );
    let ops: Vec<&str> = list.iter().map(|d| d.operation_type.as_str()).collect();
    assert_eq!(ops, vec!["read", "write", "write", "write", "write"]);
    assert!(list.iter().all(|d| d.min_tier == "big"), "五工具全 big");
    assert!(list.iter().all(|d| d.mode == "sync"), "全同步（无 job 面）");
    assert!(list[0].parameters.is_object(), "query 带参数 schema");
    assert!(list[1].parameters.is_object(), "act 带参数 schema");
    assert!(list[2].parameters.is_null(), "launch 无参");
    assert!(list[3].parameters.is_null(), "quit 无参");
    assert!(list[4].parameters.is_object(), "auto_start 带 enabled 参数");
}

#[test]
fn ui_manifest_and_resources_round_trip() {
    let _guard = begin_case();
    // SAFETY: 纯读导出；返回指针经 np_free_string 归还
    let manifest_raw = unsafe {
        let ptr = np_ui_manifest();
        let text = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        np_free_string(ptr);
        text
    };
    let manifest = parse_ui_manifest(&manifest_raw).expect("清单应通过宿主侧校验");
    assert_eq!(manifest.title, "桌宠");
    assert!(
        manifest
            .sections
            .iter()
            .any(|s| s.id == "status" && s.entry),
        "status 应是默认分区"
    );

    use base64::Engine as _;
    for (name, expected) in [
        ("index.html", ui::INDEX_HTML),
        ("style.css", ui::STYLE_CSS),
        ("app.js", ui::APP_JS),
    ] {
        // SAFETY: name 以 \0 结尾；返回指针经 np_free_string 归还
        let raw = unsafe {
            let name_c = CString::new(name).expect("资源名可编码");
            let ptr = np_ui_resource(name_c.as_ptr());
            assert!(!ptr.is_null(), "{name} 应存在");
            let text = CStr::from_ptr(ptr).to_string_lossy().into_owned();
            np_free_string(ptr);
            text
        };
        let envelope = NpUiResource::parse(&raw).unwrap_or_else(|e| panic!("{name}: {e}"));
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&envelope.data_base64)
            .unwrap_or_else(|e| panic!("{name} base64: {e}"));
        assert_eq!(String::from_utf8(decoded).unwrap_or_default(), expected);
    }

    // 未知名 / null 名 = NULL（宿主诚实 404）
    // SAFETY: 同上
    let missing = unsafe {
        let name_c = CString::new("nope.css").expect("资源名可编码");
        np_ui_resource(name_c.as_ptr())
    };
    assert!(missing.is_null());
    // SAFETY: null 入参按契约处理
    let null_name = unsafe { np_ui_resource(std::ptr::null()) };
    assert!(null_name.is_null());
}

// ---------------------------------------------------------------------------
// 未初始化态
// ---------------------------------------------------------------------------

#[test]
fn before_init_everything_honestly_refuses() {
    let _guard = begin_case();
    assert!(status_json().is_none(), "未 init = np_status NULL");
    assert_eq!(
        tool_err(tools::TOOL_QUERY, Some(r#"{"query":"state"}"#), None),
        NOT_INITIALIZED
    );
    assert_eq!(np_start(), NP_ERR_INTERNAL, "未 init 不能启动监督器");
    assert_eq!(np_stop(), NP_OK, "停机幂等（没东西可停也是成功）");
    assert_eq!(np_shutdown(), NP_OK);
}

#[test]
fn init_rejects_null_or_version_zero_host() {
    let _guard = begin_case();
    // SAFETY: null host 按契约拒绝
    assert_eq!(
        unsafe { np_init(std::ptr::null(), std::ptr::null()) },
        NP_ERR_INVALID_ARG
    );
    let zero = HostServices {
        version: 0,
        ..test_host()
    };
    // SAFETY: version 0 = 宿主没给 vtable，按无效参数拒
    assert_eq!(
        unsafe { np_init(&zero, std::ptr::null()) },
        NP_ERR_INVALID_ARG
    );
}

// ---------------------------------------------------------------------------
// init / 状态 / 停机
// ---------------------------------------------------------------------------

#[test]
fn init_records_port_file_and_plugin_keys() {
    let _guard = begin_case();
    let dir = TempDir::new("lib-init");
    let _env = isolated_env(&dir);
    assert_eq!(init_with_test_host(), NP_OK);

    // 数据目录请求收到了注册名
    let requests = DATA_DIR_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert!(
        requests.iter().any(|n| n == "plugin_desktoppet"),
        "数据目录请求应带注册名，得到 {requests:?}"
    );
    // 宿主日志槽收到了初始化日志（level=info, tag=desktoppet）
    let logs = CAPTURED_LOG
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert!(
        logs.iter()
            .any(|l| l.starts_with("2|desktoppet|") && l.contains("桌宠插件已初始化")),
        "应有初始化日志，得到 {logs:?}"
    );

    let status = status_json().expect("init 后应有状态");
    assert_eq!(status["phase"], "stopped");
    assert_eq!(status["phase_label"], Phase::Stopped.label());
    assert_eq!(status["plugin"], "desktoppet");
    assert_eq!(status["frozen"], false);
    assert_eq!(status["relaunches"], 0);
    assert_eq!(status["failed_attempts"], 0);
    let port_file = status["port_file"].as_str().expect("port_file 应是字符串");
    assert!(
        port_file.ends_with("pet.port") && port_file.contains("desktoppet-shell-lib-init"),
        "端口文件应是隔离私有路径，得到 {port_file}"
    );
}

/// 无 override env 时，端口文件缺省落在宿主自有配置目录（本 gateway 私有会合点）
#[test]
fn init_port_file_defaults_to_owned_config_dir() {
    let _guard = begin_case();
    let dir = TempDir::new("lib-owned");
    set_config_dir(&dir);
    assert_eq!(
        // SAFETY: host 指向调用期有效的栈上 vtable；config 传 null
        unsafe { np_init(&test_host_with_config(), std::ptr::null()) },
        NP_OK
    );
    let status = status_json().expect("init 后应有状态");
    let port_file = status["port_file"].as_str().expect("port_file 应是字符串");
    assert!(
        port_file.ends_with(executor::PORT_FILE_NAME) && port_file.contains("lib-owned"),
        "无 override env 时端口文件应落在宿主自有配置目录，得到 {port_file}"
    );
    clear_config_dir();
}

/// 显式 override env 优先于宿主自有配置目录（测试隔离缝保留）
#[test]
fn init_port_file_env_override_beats_owned_config_dir() {
    let _guard = begin_case();
    let owned = TempDir::new("lib-owned-pre");
    let dir = TempDir::new("lib-override");
    set_config_dir(&owned);
    let explicit = dir.path.join("explicit.pet.port");
    let _env = EnvGuard::set(&[(
        executor::PORT_FILE_OVERRIDE_ENV,
        explicit.to_str().expect("端口文件路径可编码"),
    )]);
    assert_eq!(
        // SAFETY: host 指向调用期有效的栈上 vtable；config 传 null
        unsafe { np_init(&test_host_with_config(), std::ptr::null()) },
        NP_OK
    );
    let status = status_json().expect("init 后应有状态");
    let port_file = status["port_file"].as_str().expect("port_file 应是字符串");
    assert_eq!(
        std::path::Path::new(port_file),
        explicit.as_path(),
        "显式 override env 应压过自有配置目录，得到 {port_file}"
    );
    drop(_env);
    clear_config_dir();
}

/// 宿主未给自有配置目录（vtable 缺席）且无 override env → 降级全局 temp（独立形态发现）
#[test]
fn init_port_file_falls_back_to_global_temp_without_owned_dir() {
    let _guard = begin_case();
    assert_eq!(init_with_test_host(), NP_OK);
    let status = status_json().expect("init 后应有状态");
    let port_file = status["port_file"].as_str().expect("port_file 应是字符串");
    let expected = std::env::temp_dir().join(executor::PORT_FILE_NAME);
    assert_eq!(
        std::path::Path::new(port_file),
        expected.as_path(),
        "自有目录缺席应降级全局 temp 兜底，得到 {port_file}"
    );
}

#[test]
fn tools_before_start_refuse_with_stopped_reason() {
    let _guard = begin_case();
    let dir = TempDir::new("lib-stopped");
    let _env = isolated_env(&dir);
    assert_eq!(init_with_test_host(), NP_OK);

    // 停机阶段的拒绝文案（监督器槽空 = Phase::Stopped）
    assert_eq!(
        tool_err(
            tools::TOOL_QUERY,
            Some(r#"{"query":"state"}"#),
            Some(&ctx_json("web"))
        ),
        policy::refused_reason(Phase::Stopped, None)
    );
    // 参数解析先于阶段裁决：坏 JSON 给参数文案
    assert!(
        tool_err(tools::TOOL_QUERY, Some("{bad json"), None).starts_with("工具参数不是合法 JSON"),
        "坏 JSON 应给参数文案"
    );
    // 未知名也要先过阶段闸：监督器不在 = 停机文案（不是「未知工具」）
    assert_eq!(
        tool_err("dance", None, None),
        policy::refused_reason(Phase::Stopped, None)
    );
}

#[test]
fn stop_and_shutdown_are_idempotent_and_reset_frozen() {
    let _guard = begin_case();
    let dir = TempDir::new("lib-halt");
    let _env = isolated_env(&dir);
    assert_eq!(init_with_test_host(), NP_OK);
    assert_eq!(np_emergency_stop(1), NP_OK);
    assert_eq!(np_stop(), NP_OK);
    assert_eq!(np_stop(), NP_OK, "np_stop 幂等");
    assert_eq!(status_json().expect("状态在场")["phase"], "stopped");
    assert_eq!(np_shutdown(), NP_OK);
    assert_eq!(np_shutdown(), NP_OK, "np_shutdown 幂等");
    assert_eq!(
        status_json().expect("shutdown 保留状态槽")["frozen"],
        false,
        "shutdown 复位急停"
    );
}

// ---------------------------------------------------------------------------
// 启动后的工具面（执行体缺席——监督器在跑但桌宠永远起不来）
// ---------------------------------------------------------------------------

/// 起一个「执行体缺席」的插件（监督器在跑，阶段稳定在 executor_missing
/// 与 backoff 之间摆动）；返回后 np_stop 由调用方负责（或靠 begin_case 收）。
fn start_plugin_missing_executor(_dir: &TempDir) {
    assert_eq!(init_with_test_host(), NP_OK);
    // 测试宿主没给自有配置目录（auto_start 缺省关）：经面板工具把运行态
    // 镜像拨到开——待机只接管不拉起，监督线程要看到「随网关启动自动拉起」
    // 才会走启动路径（探测 → 执行体缺席）
    let out = call_tool(
        tools::TOOL_AUTO_START,
        Some(r#"{"enabled":true}"#),
        Some(&ctx_json(UI_SOURCE)),
    );
    assert!(!out.is_error, "拨镜像应成功：{}", out.content);
    assert_eq!(np_start(), NP_OK, "首次启动应成功");
    assert_eq!(np_start(), NP_OK, "np_start 幂等（已在跑只 Kick）");
    let reached = wait_until(std::time::Duration::from_secs(15), || {
        matches!(
            status_json().as_ref().and_then(|s| s["phase"].as_str()),
            Some("executor_missing") | Some("unavailable")
        )
    });
    assert!(
        reached,
        "监督器应报告执行体缺席或无桌面，状态 {:?}",
        status_json()
    );
}

#[test]
fn start_is_idempotent_and_missing_executor_refuses_tools() {
    let _guard = begin_case();
    let dir = TempDir::new("lib-start");
    let _env = isolated_env(&dir);
    start_plugin_missing_executor(&dir);

    // 查询被阶段裁决拒绝：等一个稳定窗口（executor_missing 档）核对文案
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut matched = false;
    while std::time::Instant::now() < deadline {
        let Some(status) = status_json() else { break };
        if status["phase"] == "executor_missing" {
            let err = tool_err(tools::TOOL_QUERY, Some(r#"{"query":"state"}"#), None);
            assert!(
                err.contains("找不到桌宠执行体"),
                "executor_missing 阶段应给缺席文案，得到 {err}"
            );
            matched = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(matched, "应等到一个 executor_missing 窗口");

    assert_eq!(np_stop(), NP_OK);
    assert_eq!(status_json().expect("状态在场")["phase"], "stopped");
}

#[test]
fn launch_quit_and_auto_start_are_ui_only() {
    let _guard = begin_case();
    let dir = TempDir::new("lib-uionly");
    let _env = isolated_env(&dir);
    start_plugin_missing_executor(&dir);

    for name in [tools::TOOL_LAUNCH, tools::TOOL_QUIT] {
        let err = tool_err(name, None, Some(&ctx_json("web")));
        assert!(
            err.contains("只能由用户在桌宠面板里操作"),
            "{name} 对 agent 源应给 ui-only 文案，得到 {err}"
        );
    }
    // auto_start 走拦截分流（停机闸之前），来源闸在分流函数里照常生效
    let err = tool_err(
        tools::TOOL_AUTO_START,
        Some(r#"{"enabled":true}"#),
        Some(&ctx_json("web")),
    );
    assert!(
        err.contains("只能由用户在桌宠面板里操作"),
        "auto_start 对 agent 源应给 ui-only 文案，得到 {err}"
    );
    assert_eq!(np_stop(), NP_OK);
}

#[test]
fn unknown_tool_reports_unknown_tool_after_start() {
    let _guard = begin_case();
    let dir = TempDir::new("lib-unknown");
    let _env = isolated_env(&dir);
    start_plugin_missing_executor(&dir);

    assert_eq!(
        tool_err("dance", None, None),
        format!("未知工具：dance"),
        "监督器在跑时未知名给未知工具文案"
    );
    assert_eq!(np_stop(), NP_OK);
}

// ---------------------------------------------------------------------------
// 急停（冻结面；活体 auto_stop 见下一个测试）
// ---------------------------------------------------------------------------

#[test]
fn estop_freezes_all_tools_and_unfreeze_restores() {
    let _guard = begin_case();
    let dir = TempDir::new("lib-estop");
    let _env = isolated_env(&dir);
    assert_eq!(init_with_test_host(), NP_OK);

    assert_eq!(np_emergency_stop(1), NP_OK);
    // 冻结先于参数解析：坏 JSON 也给冻结文案（闸序判别）
    assert_eq!(
        tool_err(tools::TOOL_QUERY, Some("{bad"), None),
        tools::FROZEN_MESSAGE
    );
    // UI 源的唤出 / 关闭同样冻结
    assert_eq!(
        tool_err(tools::TOOL_LAUNCH, None, Some(&ctx_json(UI_SOURCE))),
        tools::FROZEN_MESSAGE
    );
    assert_eq!(status_json().expect("状态在场")["frozen"], true);

    // 重复通知幂等（不重复动作）
    assert_eq!(np_emergency_stop(1), NP_OK);

    // 解除后回到停机拒绝（不再是冻结文案）
    assert_eq!(np_emergency_stop(0), NP_OK);
    assert_eq!(
        tool_err(tools::TOOL_QUERY, Some(r#"{"query":"state"}"#), None),
        policy::refused_reason(Phase::Stopped, None)
    );
    assert_eq!(status_json().expect("状态在场")["frozen"], false);
}

// ---------------------------------------------------------------------------
// 急停活体：真监督器 + 假桌宠——auto_stop 沿上通知 + 停机不发 quit
// ---------------------------------------------------------------------------

#[test]
fn estop_notifies_live_pet_auto_stop_and_stop_never_quits() {
    let _guard = begin_case();
    if platform::interactive_session() == Some(false) {
        // 无交互桌面的会话里监督器恒判 Unavailable，活体链路走不到——诚实跳过
        eprintln!("SKIP：当前会话无可交互桌面，急停活体链路无法验证");
        return;
    }
    let dir = TempDir::new("lib-estop-live");
    let port_file = dir.join("pet.port");
    let _env = EnvGuard::set(&[
        (
            executor::PORT_FILE_OVERRIDE_ENV,
            port_file.to_str().expect("端口文件路径可编码"),
        ),
        (
            executor::EXE_OVERRIDE_ENV,
            "C:\\nonexistent\\desktop-pet.exe",
        ),
    ]);
    let pet = FakePet::start_on(&port_file, 424_242, 0);
    assert_eq!(init_with_test_host(), NP_OK);
    assert_eq!(np_start(), NP_OK);

    // 监督器应探测到假桌宠并接管（假桌宠自报托管形态 + 版本）
    let reached = wait_until(std::time::Duration::from_secs(15), || {
        status_json().is_some_and(|s| s["phase"] == "running")
    });
    assert!(reached, "应接管在场的假桌宠，状态 {:?}", status_json());
    let status = status_json().expect("状态在场");
    assert_eq!(status["pid"], 424242);
    assert_eq!(status["managed"], true);
    assert!(status["port"].as_u64().is_some());

    // 急停：工具面冻结 + auto_stop 沿上送达假桌宠
    assert_eq!(np_emergency_stop(1), NP_OK);
    let notified = wait_until(std::time::Duration::from_secs(5), || {
        pet.commands().iter().any(|c| c == AUTO_STOP_LINE)
    });
    assert!(
        notified,
        "急停应给在场桌宠发 auto_stop，桌宠收到 {:?}",
        pet.commands()
    );

    // 停机只断监督者连接：不发 quit（壳不结束任何桌宠进程）
    assert_eq!(np_shutdown(), NP_OK);
    std::thread::sleep(std::time::Duration::from_millis(300));
    let commands = pet.commands();
    assert!(
        !commands.iter().any(|c| c == QUIT_LINE_TEST),
        "停机不应发 quit，桌宠收到 {commands:?}"
    );
}

// ---------------------------------------------------------------------------
// auto_start 开关：init 读盘初值 + 拦截面（停机可切 / 来源闸 / 冻结闸）
// ---------------------------------------------------------------------------

#[test]
fn auto_start_flag_flows_from_disk_through_init_and_tool() {
    let _guard = begin_case();
    let dir = TempDir::new("lib-autostart-flow");
    let _env = isolated_env(&dir);
    set_config_dir(&dir);

    // 缺文件 = 默认关（存量升级不蹦）
    // SAFETY: host 指向调用期有效的栈上 vtable；config 传 null
    assert_eq!(
        unsafe { np_init(&test_host_with_config(), std::ptr::null()) },
        NP_OK
    );
    assert_eq!(
        status_json().expect("状态在场")["auto_start"],
        false,
        "配置文件缺席 = 默认关"
    );
    // 自有配置目录请求收到了注册名
    let requests = CONFIG_DIR_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    assert!(
        requests.iter().any(|n| n == "plugin_desktoppet"),
        "自有配置目录请求应带注册名，得到 {requests:?}"
    );

    // 面板热切：镜像 + 盘上真相一起翻（status 立即可见）
    let out = call_tool(
        tools::TOOL_AUTO_START,
        Some(r#"{"enabled":true}"#),
        Some(&ctx_json(UI_SOURCE)),
    );
    assert!(!out.is_error, "{}", out.content);
    let payload: Value = serde_json::from_str(&out.content).expect("auto_start 回包应是 JSON");
    assert_eq!(payload["auto_start"], true);
    assert!(
        payload["note"].as_str().unwrap().contains("唤出"),
        "{payload}"
    );
    assert_eq!(
        status_json().expect("状态在场")["auto_start"],
        true,
        "热切应立即反映到状态"
    );
    assert!(
        crate::shell_config::ShellConfigStore::new(&dir.path).load(),
        "盘上应存住 true"
    );

    // 重 init（替换状态槽）：初值跟盘上走
    // SAFETY: 同上
    assert_eq!(
        unsafe { np_init(&test_host_with_config(), std::ptr::null()) },
        NP_OK
    );
    assert_eq!(
        status_json().expect("状态在场")["auto_start"],
        true,
        "重 init 应从盘上读到 true"
    );

    // 关闭：镜像回 false，盘上跟着回 false
    let out = call_tool(
        tools::TOOL_AUTO_START,
        Some(r#"{"enabled":false}"#),
        Some(&ctx_json(UI_SOURCE)),
    );
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(status_json().expect("状态在场")["auto_start"], false);
    assert!(
        !crate::shell_config::ShellConfigStore::new(&dir.path).load(),
        "盘上应存住 false"
    );
    clear_config_dir();
}

#[test]
fn auto_start_is_intercepted_before_the_supervisor_gate() {
    let _guard = begin_case();
    let dir = TempDir::new("lib-autostart-gate");
    let _env = isolated_env(&dir);
    set_config_dir(&dir);
    // SAFETY: host 指向调用期有效的栈上 vtable；config 传 null
    assert_eq!(
        unsafe { np_init(&test_host_with_config(), std::ptr::null()) },
        NP_OK
    );
    // 监督器没起（停机）：query 被停机闸拒绝，auto_start 照常受理
    assert_eq!(
        tool_err(
            tools::TOOL_QUERY,
            Some(r#"{"query":"state"}"#),
            Some(&ctx_json("web"))
        ),
        policy::refused_reason(Phase::Stopped, None)
    );
    let out = call_tool(
        tools::TOOL_AUTO_START,
        Some(r#"{"enabled":true}"#),
        Some(&ctx_json(UI_SOURCE)),
    );
    assert!(!out.is_error, "停机态也该能切：{}", out.content);
    assert_eq!(status_json().expect("状态在场")["auto_start"], true);

    // 面板但缺参数：参数文案（来源闸之后的第二道）
    let err = tool_err(
        tools::TOOL_AUTO_START,
        Some("{}"),
        Some(&ctx_json(UI_SOURCE)),
    );
    assert!(err.contains("缺少 enabled"), "{err}");

    // 冻结先于 auto_start：急停连开关也冻结
    assert_eq!(np_emergency_stop(1), NP_OK);
    assert_eq!(
        tool_err(
            tools::TOOL_AUTO_START,
            Some(r#"{"enabled":true}"#),
            Some(&ctx_json(UI_SOURCE))
        ),
        tools::FROZEN_MESSAGE
    );
    clear_config_dir();
}
