use super::*;
use std::ffi::CString;
use std::os::raw::c_char;

/// WORKSPACE_DIR_PTR / CONFIG_DIR_PTR 两个 OnceLock 的 set 不是原子对——
/// 并行测试各自 build_host_services 时可能交错（A 先占 WORKSPACE、B 先占
/// CONFIG），读取侧拿到互相矛盾的基准（Linux CI 实证假红）。全文件
/// build/getter 用例持本锁串行。
static VTABLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn build_sets_all_vtable_fields() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join("hs_test_build");
    std::fs::create_dir_all(&dir).unwrap();
    let hs = build_host_services(&dir);
    assert_eq!(hs.version, HOST_SERVICES_VERSION);
    assert!(hs.log.is_some());
    assert!(hs.get_workspace_dir.is_some());
    assert!(hs.get_plugin_data_dir.is_some());
    assert!(hs.get_plugin_config_dir.is_some());
    assert!(hs.file_exists.is_some());
    assert!(hs.file_size.is_some());
    assert!(hs.download_file.is_some());
    assert!(hs.free_string.is_some());
    // decode_png is left None — caller must set it if available.
    assert!(hs.decode_png.is_none());
}

#[test]
fn log_null_inputs_and_all_levels_no_panic() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let log = hs.log.unwrap();
    // null tag/msg → early return (no panic)
    log(2, std::ptr::null(), std::ptr::null());
    let tag = CString::new("tag").unwrap();
    let msg = CString::new("hello").unwrap();
    // every level branch (0..4 + default/error)
    for lvl in 0..6 {
        log(lvl, tag.as_ptr(), msg.as_ptr());
    }
}

#[test]
fn get_workspace_dir_writes_path_to_buf() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let mut buf = vec![0i8; 1024];
    let n = (hs.get_workspace_dir.unwrap())(buf.as_mut_ptr(), buf.len());
    assert!(n > 0, "should write a non-empty path");
}

#[test]
fn get_workspace_dir_small_buf_returns_negative() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let mut buf = vec![0i8; 2];
    let n = (hs.get_workspace_dir.unwrap())(buf.as_mut_ptr(), buf.len());
    assert!(n < 0, "buf too small → negative required-size");
}

#[test]
fn get_workspace_dir_null_buf_returns_negative() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let n = (hs.get_workspace_dir.unwrap())(std::ptr::null_mut(), 0);
    assert!(n < 0);
}

#[test]
fn file_exists_and_size_roundtrip() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let path = std::env::temp_dir().join("hs_test_file.txt");
    std::fs::write(&path, b"hello").unwrap();
    let cpath = CString::new(path.to_str().unwrap()).unwrap();

    assert_eq!((hs.file_exists.unwrap())(cpath.as_ptr()), 1);
    assert_eq!((hs.file_size.unwrap())(cpath.as_ptr()), 5);

    // null → error
    assert!((hs.file_exists.unwrap())(std::ptr::null()) < 0);
    assert!((hs.file_size.unwrap())(std::ptr::null()) < 0);

    // nonexistent → 0 / -1
    let ghost = CString::new("/nonexistent/hs_ghost_path").unwrap();
    assert_eq!((hs.file_exists.unwrap())(ghost.as_ptr()), 0);
    assert_eq!((hs.file_size.unwrap())(ghost.as_ptr()), -1);
}

#[test]
fn get_plugin_data_dir_null_inputs_return_negative() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let n = (hs.get_plugin_data_dir.unwrap())(std::ptr::null(), std::ptr::null_mut(), 0);
    assert!(n < 0);
}

/// 漏斗 helper 必须对 null src 诚实返回 -1，绝不解引用。
/// 旧代码 libc_strlen 的 null→0 守卫把 0 长度放行到 copy_nonoverlapping(
/// null, buf, 1)——从空指针读 1 字节 = UB（Windows 实测 ACCESS_VIOLATION
/// 崩测试进程，即本测试在旧代码下的红证形态）。OnceLock 未 set 时
/// host_get_workspace_dir / host_get_plugin_config_dir 会把 null src 传
/// 进来。直调 helper 不碰 statics，无需 VTABLE_LOCK。
#[test]
fn write_cstr_to_buf_null_src_returns_param_error() {
    let mut buf = [0 as c_char; 16];
    let rc = write_cstr_to_buf(std::ptr::null(), buf.as_mut_ptr(), buf.len());
    assert_eq!(
        rc, -1,
        "null src must return -1 (param invalid), never dereference"
    );
}

#[test]
fn get_plugin_data_dir_valid_writes_path() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let plugin = CString::new("test-plugin").unwrap();
    let mut buf = vec![0i8; 4096];
    let n = (hs.get_plugin_data_dir.unwrap())(plugin.as_ptr(), buf.as_mut_ptr(), buf.len());
    assert!(n > 0, "should write plugin data dir path");
}

#[test]
fn free_string_null_and_real_ptr_no_panic() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let free = hs.free_string.unwrap();
    free(std::ptr::null_mut()); // null → noop
    let s = CString::new("to free").unwrap().into_raw();
    free(s); // reclaim allocated string
}

#[test]
fn tray_callbacks_copy_and_clone() {
    extern "C" fn cb(_ud: *mut c_void, _id: *const c_char) {}
    let tc = TrayCallbacks {
        user_data: std::ptr::null_mut(),
        on_menu_click: cb,
    };
    let tc2 = tc; // Copy
    let _tc3 = tc; // Clone
    assert!(tc2.user_data.is_null());
    assert!(std::ptr::eq(tc.on_menu_click as *const (), cb as *const ()));
}

// ==================== 补覆盖：get_plugin_config_dir / download_file ====================
// 对应 llvm-cov 未达行：160-166（config_dir 全函数）、220-240（download_file 全函数）。
// 注意：WORKSPACE_DIR_PTR / CONFIG_DIR_PTR 是进程级 OnceLock（先到先得），
// 本段所有断言都以 get_workspace_dir 的【实际返回值】为基准，
// 不假设进程里是哪个测试先把 workspace 设置成了哪个目录。

/// 从 i8 缓冲区读回前 len 字节并按 UTF-8 解码。
fn read_c_str(buf: &[i8], len: usize) -> String {
    let bytes: Vec<u8> = buf[..len].iter().map(|&b| b as u8).collect();
    String::from_utf8(bytes).expect("host path should be utf-8")
}

#[test]
fn get_plugin_config_dir_writes_workspace_config_plugins() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());

    // 基准：进程内实际生效的 workspace（OnceLock 先到先得）
    let mut ws_buf = vec![0i8; 4096];
    let ws_n = (hs.get_workspace_dir.unwrap())(ws_buf.as_mut_ptr(), ws_buf.len());
    assert!(ws_n > 0);
    let ws = read_c_str(&ws_buf, ws_n as usize);

    let mut buf = vec![0i8; 4096];
    let n = (hs.get_plugin_config_dir.unwrap())(buf.as_mut_ptr(), buf.len());
    assert!(n > 0, "config dir path should fit in 4096 bytes");
    let got = read_c_str(&buf, n as usize);

    let expect = native_plugin_config_root(Path::new(&ws));
    assert_eq!(Path::new(&got), expect, "config dir = <ws>/config/plugins");
}

#[test]
fn get_plugin_config_dir_bad_buf_returns_negative() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    // 缓冲区过小 → 返回 -(所需长度)
    let mut small = vec![0i8; 2];
    let n = (hs.get_plugin_config_dir.unwrap())(small.as_mut_ptr(), small.len());
    assert!(n < 0, "small buffer must return negative required size");
    // null buf / 长度 0 → -1
    let n2 = (hs.get_plugin_config_dir.unwrap())(std::ptr::null_mut(), 0);
    assert_eq!(n2, -1);
}

#[test]
fn get_plugin_data_dir_matches_workspace_join() {
    // 语义验证：data dir = <ws>/plugins/<name>（host 侧顺带保证目录存在）
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let mut ws_buf = vec![0i8; 4096];
    let ws_n = (hs.get_workspace_dir.unwrap())(ws_buf.as_mut_ptr(), ws_buf.len());
    assert!(ws_n > 0);
    let ws = read_c_str(&ws_buf, ws_n as usize);

    let plugin = CString::new("cov-plugin").unwrap();
    let mut buf = vec![0i8; 4096];
    let n = (hs.get_plugin_data_dir.unwrap())(plugin.as_ptr(), buf.as_mut_ptr(), buf.len());
    assert!(n > 0);
    let got = read_c_str(&buf, n as usize);
    assert_eq!(
        Path::new(&got),
        Path::new(&ws).join("plugins").join("cov-plugin")
    );
}

/// 起一个一次性裸 HTTP 服务器（std 同步线程），返回端口。
/// host_download_file 自建 current_thread runtime 再 block_on，
/// 配套服务器不能依赖外层 tokio runtime，直接用同步 socket 实现。
fn spawn_one_shot_http_server(body: &'static str) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind local server");
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf); // 丢弃请求（读到多少不影响直接回包）
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
            let _ = stream.flush();
        }
    });
    port
}

/// 挑一个保证无监听的回环端口（bind:0 后立刻 drop → 后续连接必被拒绝）。
fn dead_loopback_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let p = l.local_addr().unwrap().port();
    drop(l);
    p
}

#[test]
fn download_file_null_pointers_return_minus_1() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let dl = hs.download_file.unwrap();
    let url = CString::new("http://127.0.0.1:1/x").unwrap();
    let dest = CString::new("/definitely/not/used").unwrap();
    assert_eq!(dl(std::ptr::null(), dest.as_ptr()), -1);
    assert_eq!(dl(url.as_ptr(), std::ptr::null()), -1);
}

#[test]
fn download_file_unreachable_upstream_returns_minus_3() {
    // 连接拒绝（本地回环确定性失败）→ download_file Err → -3
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let dl = hs.download_file.unwrap();
    let port = dead_loopback_port();
    let url = CString::new(format!("http://127.0.0.1:{port}/model.bin")).unwrap();
    let dest_path = std::env::temp_dir().join("hs_dl_refused.bin");
    let _ = std::fs::remove_file(&dest_path); // 清掉历史残留，保证 exists 断言干净
    let dest = CString::new(dest_path.to_str().unwrap()).unwrap();
    assert_eq!(
        dl(url.as_ptr(), dest.as_ptr()),
        -3,
        "connection refused must map to -3"
    );
    assert!(
        !dest_path.exists(),
        "failed download must not write dest file"
    );
    let _ = std::fs::remove_file(&dest_path);
}

#[test]
fn download_file_local_http_success_writes_dest() {
    // 本地回环一次性 HTTP 服务器 → 下载成功返回 0 且落盘内容一致
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let dl = hs.download_file.unwrap();
    let port = spawn_one_shot_http_server("MODEL_BYTES_12345");
    let url = CString::new(format!("http://127.0.0.1:{port}/model.bin")).unwrap();
    let dest_path = std::env::temp_dir().join(format!("hs_dl_ok_{}.bin", std::process::id()));
    let _ = std::fs::remove_file(&dest_path);
    let dest = CString::new(dest_path.to_str().unwrap()).unwrap();

    assert_eq!(
        dl(url.as_ptr(), dest.as_ptr()),
        0,
        "local http download should succeed"
    );
    assert_eq!(
        std::fs::read(&dest_path).expect("dest file should be written"),
        b"MODEL_BYTES_12345".to_vec()
    );
    let _ = std::fs::remove_file(&dest_path);
}

#[test]
fn s12b_libc_strlen_null_pointer_returns_zero() {
    // batch（quality-hardening goal 冲刺）：libc_strlen 的 null 防御臂此前
    // 从未单独触达。注意只能直接调 strlen 本身——经 write_cstr_to_buf 传 null
    // 会在后续 copy_nonoverlapping 解引用 null（这正是该臂只守 strlen 的原因）。
    unsafe {
        assert_eq!(libc_strlen(std::ptr::null()), 0usize);
        // 对照：非空 C 字符串返回长度
        let s = b"abc\0";
        assert_eq!(libc_strlen(s.as_ptr() as *const c_char), 3usize);
    }
}

// BUG-20261119-183：host 下载此前走无帽 download_file（u64::MAX = 全量
// 缓冲进内存再落盘），恶意/失控 URL 可把任意大响应灌进 gateway 内存。
// 修复 = 走 download_file_capped（帽 2GiB 对齐 embedding 模型下载帽）。
// 本锁用小帽实跑帽闸：超帽 -3 且不落盘，合帽成功且内容一致。
#[test]
fn download_file_impl_cap_exceeded_is_loud_error() {
    let port = spawn_one_shot_http_server("MODEL_BYTES_12345"); // 17 字节
    let url = format!("http://127.0.0.1:{port}/model.bin");
    let dest_path = std::env::temp_dir().join(format!("hs_dl_cap_{}.bin", std::process::id()));
    let _ = std::fs::remove_file(&dest_path);
    let dest = dest_path.to_str().unwrap().to_string();

    // 帽 10 < 17：Content-Length 预检即拒，返回 -3 且不落盘
    assert_eq!(host_download_file_impl(&url, &dest, 10), -3);
    assert!(!dest_path.exists(), "超帽下载不得在盘上留下产物");

    // 帽 1000 ≥ 17：同 helper 服务器是一次性的，重开一个跑合帽臂
    let port2 = spawn_one_shot_http_server("MODEL_BYTES_12345");
    let url2 = format!("http://127.0.0.1:{port2}/model.bin");
    assert_eq!(host_download_file_impl(&url2, &dest, 1000), 0);
    assert_eq!(
        std::fs::read(&dest_path).expect("dest file should be written"),
        b"MODEL_BYTES_12345".to_vec()
    );
    let _ = std::fs::remove_file(&dest_path);
}

// ==================== v3：llm_complete + get_plugin_owned_config_dir ====================
// （Native Plugin ABI 基建轮 2026-12-03 尾插；llm 调用器是全局 RwLock 可置可清，
// 相关测试用 INVOKER_LOCK 串行防并行互踩。）

static INVOKER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn v3_slots_present_in_built_vtable() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    assert!(
        hs.llm_complete.is_some(),
        "v3 llm_complete 槽必须恒填（未接线 = 调用时诚实报错）"
    );
    assert!(
        hs.get_plugin_owned_config_dir.is_some(),
        "v3 配置子目录槽必须恒填"
    );
}

#[test]
fn validate_plugin_dir_name_accepts_legal_and_rejects_traversal() {
    for ok in ["my-plugin", "plugin_2", "a"] {
        assert!(validate_plugin_dir_name(ok), "{ok:?} 必须放行");
    }
    for bad in [
        "",
        ".",
        "..",
        "../evil",
        "a/b",
        "a\\b",
        "with space",
        "CON",
        "con",
        "nul",
        "com1",
        "含中文",
        &"a".repeat(65),
    ] {
        assert!(!validate_plugin_dir_name(bad), "{bad:?} 必须拒绝");
    }
}

#[test]
fn owned_config_dir_creates_and_writes_subdir_under_config_plugins() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    // 基准：进程内实际生效的 workspace（OnceLock 先到先得）
    let mut ws_buf = vec![0i8; 4096];
    let ws_n = (hs.get_workspace_dir.unwrap())(ws_buf.as_mut_ptr(), ws_buf.len());
    assert!(ws_n > 0);
    let ws = read_c_str(&ws_buf, ws_n as usize);

    let name = CString::new("hs-v3-owned-config-test").unwrap();
    let mut buf = vec![0i8; 4096];
    let n = (hs.get_plugin_owned_config_dir.unwrap())(name.as_ptr(), buf.as_mut_ptr(), buf.len());
    assert!(n > 0, "合法名必须写回路径");
    let got = read_c_str(&buf, n as usize);
    let expect = native_plugin_owned_config_dir(Path::new(&ws), "hs-v3-owned-config-test");
    assert_eq!(
        Path::new(&got),
        expect,
        "owned config dir = <ws>/config/plugins/<name>"
    );
    assert!(expect.is_dir(), "host 必须保证目录已创建");
}

/// 派生纯函数与 vtable 同源：同一 workspace 下两者写出同一路径
#[test]
fn native_plugin_config_dir_helpers_match_vtable() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let mut ws_buf = vec![0i8; 4096];
    let ws_n = (hs.get_workspace_dir.unwrap())(ws_buf.as_mut_ptr(), ws_buf.len());
    assert!(ws_n > 0);
    let ws = read_c_str(&ws_buf, ws_n as usize);
    let ws_path = Path::new(&ws);

    // 纯函数形状直断
    assert_eq!(
        native_plugin_config_root(ws_path),
        ws_path.join("config").join("plugins"),
        "config root = <ws>/config/plugins"
    );
    assert_eq!(
        native_plugin_owned_config_dir(ws_path, "some_plugin"),
        ws_path.join("config").join("plugins").join("some_plugin"),
        "owned dir = <ws>/config/plugins/<name>"
    );

    // 与 vtable 派生同源
    let name = CString::new("some_plugin").unwrap();
    let mut buf = vec![0i8; 4096];
    let n = (hs.get_plugin_owned_config_dir.unwrap())(name.as_ptr(), buf.as_mut_ptr(), buf.len());
    assert!(n > 0);
    let got = read_c_str(&buf, n as usize);
    assert_eq!(
        Path::new(&got),
        native_plugin_owned_config_dir(ws_path, "some_plugin"),
        "vtable 与纯函数必须同源"
    );
}

#[test]
fn owned_config_dir_rejects_traversal_and_reserved_names() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.get_plugin_owned_config_dir.unwrap();
    let mut buf = vec![0i8; 4096];
    let call = |s: &str, buf: &mut Vec<i8>| -> i32 {
        let c = CString::new(s).unwrap();
        f(c.as_ptr(), buf.as_mut_ptr(), buf.len())
    };
    assert_eq!(call("../evil", &mut buf), -2, "目录遍历必须 -2 拒绝");
    assert_eq!(call("a/b", &mut buf), -2, "路径分隔符必须 -2 拒绝");
    assert_eq!(call("", &mut buf), -2, "空名必须 -2 拒绝");
    assert_eq!(call("con", &mut buf), -2, "Windows 保留名必须 -2 拒绝");
    assert_eq!(
        f(std::ptr::null(), buf.as_mut_ptr(), buf.len()),
        -1,
        "null 名必须 -1"
    );
}

#[test]
fn llm_complete_null_args_return_minus_1() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.llm_complete.unwrap();
    let req = CString::new("{}").unwrap();
    let name = CString::new("p").unwrap();
    let mut out: *mut c_char = std::ptr::null_mut();
    assert_eq!(f(std::ptr::null(), name.as_ptr(), &mut out), -1);
    assert_eq!(f(req.as_ptr(), std::ptr::null(), &mut out), -1);
    assert_eq!(f(req.as_ptr(), name.as_ptr(), std::ptr::null_mut()), -1);
    assert!(out.is_null(), "参数无效路径不得写 out");
}

#[test]
fn llm_complete_unwired_returns_minus_4() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_llm_complete_invoker(None); // 摘除（并行套件里可能已被其他测试注入过）
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.llm_complete.unwrap();
    let req = CString::new(r#"{"lane":"judge","messages":[]}"#).unwrap();
    let name = CString::new("p").unwrap();
    let mut out: *mut c_char = std::ptr::null_mut();
    assert_eq!(
        f(req.as_ptr(), name.as_ptr(), &mut out),
        -4,
        "未接线必须 -4"
    );
    assert!(out.is_null(), "未接线无细节，不写 out");
}

#[test]
fn llm_complete_wired_success_and_failure_envelopes() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.llm_complete.unwrap();
    let req =
        CString::new(r#"{"lane":"small","messages":[{"role":"user","content":"hi"}]}"#).unwrap();
    let name = CString::new("fixture").unwrap();

    // 成功臂：0 + 响应信封 + free_string 归还
    set_llm_complete_invoker(Some(std::sync::Arc::new(|_req: &str, plugin: &str| {
        assert_eq!(
            plugin, "fixture",
            "plugin_name 必须透传给调用器（记账主体）"
        );
        Ok(
            r#"{"content":"answer","model":"m","usage":{"input_tokens":1,"output_tokens":2}}"#
                .to_string(),
        )
    })));
    let mut out: *mut c_char = std::ptr::null_mut();
    assert_eq!(f(req.as_ptr(), name.as_ptr(), &mut out), 0);
    assert!(!out.is_null());
    let resp = unsafe { std::ffi::CStr::from_ptr(out) }
        .to_string_lossy()
        .into_owned();
    let v: serde_json::Value = serde_json::from_str(&resp).expect("响应必须是合法 JSON 信封");
    assert_eq!(v["content"], "answer");
    assert_eq!(v["usage"]["output_tokens"], 2);
    (hs.free_string.unwrap())(out);
    out = std::ptr::null_mut();

    // 失败臂：-6 + {"error":...} 信封（也归插件，free_string 归还）
    set_llm_complete_invoker(Some(std::sync::Arc::new(|_req: &str, _p: &str| {
        Err("judge chain unreachable".to_string())
    })));
    assert_eq!(f(req.as_ptr(), name.as_ptr(), &mut out), -6);
    assert!(!out.is_null(), "失败时 error 信封必须可得");
    let err_resp = unsafe { std::ffi::CStr::from_ptr(out) }
        .to_string_lossy()
        .into_owned();
    let ev: serde_json::Value = serde_json::from_str(&err_resp).expect("失败信封必须是合法 JSON");
    assert!(
        ev["error"]
            .as_str()
            .map(|s| s.contains("judge chain unreachable"))
            .unwrap_or(false),
        "error 信封必须携带根因: {err_resp}"
    );
    (hs.free_string.unwrap())(out);

    set_llm_complete_invoker(None); // 恢复未接线态，不污染其他测试
}

#[test]
fn llm_complete_estop_gate_returns_minus_5_with_error_envelope() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 闸与调用器是两个独立槽：闸测试自持闸锁纪律（GATE_LOCK 于此测试内
    // 置清；与 INVOKER_LOCK 分开是因为未接线态 -4 优先于闸——顺序契约由
    // 专用测试钉）。
    static GATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = GATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.llm_complete.unwrap();
    let req =
        CString::new(r#"{"lane":"judge","messages":[{"role":"user","content":"hi"}]}"#).unwrap();
    let name = CString::new("fixture").unwrap();
    let mut out: *mut c_char = std::ptr::null_mut();

    // 已接线 + 闸命中 → -5 + error 信封（调用器不被触达——冻结优先）。
    set_llm_complete_invoker(Some(std::sync::Arc::new(|_req: &str, _p: &str| {
        panic!("急停冻结时调用器不得被触达（闸在能力面之前）");
    })));
    // 冻结态启动（AtomicBool::new(true)——闸命中臂先跑）。
    let frozen: std::sync::Arc<std::sync::atomic::AtomicBool> =
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let gate_flag = frozen.clone();
    set_llm_estop_gate(Some(std::sync::Arc::new(move || {
        gate_flag.load(std::sync::atomic::Ordering::SeqCst)
    })));
    let rc = f(req.as_ptr(), name.as_ptr(), &mut out);
    assert_eq!(rc, -5, "闸命中必须 -5");
    assert!(!out.is_null(), "-5 也要给 error 信封（细节可得即填）");
    let ev: serde_json::Value =
        serde_json::from_str(&unsafe { std::ffi::CStr::from_ptr(out) }.to_string_lossy())
            .expect("失败信封必须是合法 JSON");
    assert!(
        ev["error"]
            .as_str()
            .map(|s| s.contains("estop"))
            .unwrap_or(false),
        "error 信封点名急停: {ev}"
    );
    (hs.free_string.unwrap())(out);

    // 闸解除 → 调用器恢复可达（0 + 响应信封）。
    frozen.store(false, std::sync::atomic::Ordering::SeqCst);
    set_llm_complete_invoker(Some(std::sync::Arc::new(|_req: &str, _p: &str| {
        Ok(r#"{"content":"ok","model":"m"}"#.to_string())
    })));
    // 上面的调用器冻结臂没跑过（闸先行）——此处解除后换个正常调用器。
    let mut out2: *mut c_char = std::ptr::null_mut();
    assert_eq!(
        f(req.as_ptr(), name.as_ptr(), &mut out2),
        0,
        "闸解除必须放行"
    );
    assert!(!out2.is_null());
    (hs.free_string.unwrap())(out2);

    // 摘闸 + 摘调用器：恢复未接线态（-4），不污染其他测试。
    set_llm_estop_gate(None);
    set_llm_complete_invoker(None);
    let mut out3: *mut c_char = std::ptr::null_mut();
    assert_eq!(f(req.as_ptr(), name.as_ptr(), &mut out3), -4);
}

#[test]
fn llm_complete_unwired_takes_precedence_over_estop_gate() {
    // 顺序契约：未接线（-4 = 能力缺席）先于急停闸（-5 = 冻结已装配能力）
    // ——没接线的东西谈不上「冻结」。
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    static GATE_LOCK2: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _g = GATE_LOCK2.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.llm_complete.unwrap();
    let req = CString::new(r#"{"lane":"judge","messages":[]}"#).unwrap();
    let name = CString::new("p").unwrap();
    set_llm_complete_invoker(None);
    set_llm_estop_gate(Some(std::sync::Arc::new(|| true)));
    let mut out: *mut c_char = std::ptr::null_mut();
    assert_eq!(
        f(req.as_ptr(), name.as_ptr(), &mut out),
        -4,
        "未接线优先于闸"
    );
    set_llm_estop_gate(None);
}

// ==================== v4：secret_get（凭据命名空间取回） ====================
// （得分物提交通道轮 2026-12-06 尾插；调用器是全局 RwLock 可置可清，
// 与 v3 共用 INVOKER_LOCK 串行防并行互踩。）

#[test]
fn v4_slot_present_in_built_vtable() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    assert!(
        hs.secret_get.is_some(),
        "v4 secret_get 槽必须恒填（未接线 = 调用时诚实报 -4）"
    );
}

#[test]
fn secret_get_param_and_namespace_gates_return_minus_1() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_secret_get_invoker(None); // 闸测试不依赖接线态
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.secret_get.unwrap();
    let name = CString::new("p").unwrap();
    let alias = CString::new("plugin/p/k").unwrap();
    let mut out: *mut c_char = std::ptr::null_mut();
    // null 三参各自 -1。
    assert_eq!(f(std::ptr::null(), alias.as_ptr(), &mut out), -1);
    assert_eq!(f(name.as_ptr(), std::ptr::null(), &mut out), -1);
    assert_eq!(f(name.as_ptr(), alias.as_ptr(), std::ptr::null_mut()), -1);
    assert!(out.is_null(), "参数无效路径不得写 out");
    // 名段非法（消毒与 owned-config-dir 同源）。
    for bad in ["a/b", "con", "", "含中文"] {
        let bad_name = CString::new(bad).unwrap();
        assert_eq!(
            f(bad_name.as_ptr(), alias.as_ptr(), &mut out),
            -1,
            "非法名段 {bad:?} 必须 -1"
        );
    }
    // 命名空间越界（宿主权威单点）。
    let cases = [
        ("p", "plugin/other/k", "跨插件别名"),
        ("p", "k", "裸别名（无前缀）"),
        ("p", "plugin/p/", "纯前缀（名后为空）"),
        ("p", "plugin/p", "只有插件段（无别名段）"),
    ];
    for (n, a, why) in cases {
        let n = CString::new(n).unwrap();
        let a = CString::new(a).unwrap();
        assert_eq!(
            f(n.as_ptr(), a.as_ptr(), &mut out),
            -1,
            "{why} 必须 -1 拒绝"
        );
    }
    assert!(out.is_null(), "拒绝路径不写 out");
}

#[test]
fn secret_get_unwired_returns_minus_4() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_secret_get_invoker(None);
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.secret_get.unwrap();
    let name = CString::new("fixture").unwrap();
    let alias = CString::new("plugin/fixture/token").unwrap();
    let mut out: *mut c_char = std::ptr::null_mut();
    assert_eq!(f(name.as_ptr(), alias.as_ptr(), &mut out), -4, "未接线 -4");
    assert!(out.is_null(), "未接线无细节，不写 out");
}

#[test]
fn secret_get_wired_success_and_failure_envelopes() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.secret_get.unwrap();
    let name = CString::new("fixture").unwrap();
    let alias = CString::new("plugin/fixture/token").unwrap();

    // 成功臂：0 + 原文 + free_string 归还；plugin_name 透传（记账主体）。
    set_secret_get_invoker(Some(std::sync::Arc::new(
        |plugin: &str, a: &str| -> Result<String, SecretLookupFail> {
            assert_eq!(plugin, "fixture", "plugin_name 必须透传给调用器");
            assert_eq!(a, "plugin/fixture/token", "alias 全文透传");
            Ok("sekrit-value".to_string())
        },
    )));
    let mut out: *mut c_char = std::ptr::null_mut();
    assert_eq!(f(name.as_ptr(), alias.as_ptr(), &mut out), 0);
    assert!(!out.is_null());
    let got = unsafe { std::ffi::CStr::from_ptr(out) }
        .to_string_lossy()
        .into_owned();
    assert_eq!(got, "sekrit-value", "成功臂回原文不回信封");
    (hs.free_string.unwrap())(out);
    out = std::ptr::null_mut();

    // -3 臂：别名不存在 + error 信封（归插件，free_string 归还）。
    set_secret_get_invoker(Some(std::sync::Arc::new(
        |_p: &str, _a: &str| -> Result<String, SecretLookupFail> {
            Err(SecretLookupFail::AliasMissing)
        },
    )));
    assert_eq!(f(name.as_ptr(), alias.as_ptr(), &mut out), -3);
    assert!(!out.is_null(), "-3 信封必须可得");
    let ev: serde_json::Value =
        serde_json::from_str(&unsafe { std::ffi::CStr::from_ptr(out) }.to_string_lossy())
            .expect("失败信封必须是合法 JSON");
    assert!(
        ev["error"]
            .as_str()
            .map(|s| s.contains("别名不存在"))
            .unwrap_or(false),
        "-3 信封必须点名别名不存在"
    );
    (hs.free_string.unwrap())(out);
    out = std::ptr::null_mut();

    // -4 臂：vault 不可用 + 细节信封。
    set_secret_get_invoker(Some(std::sync::Arc::new(
        |_p: &str, _a: &str| -> Result<String, SecretLookupFail> {
            Err(SecretLookupFail::Unavailable("vault locked".to_string()))
        },
    )));
    assert_eq!(f(name.as_ptr(), alias.as_ptr(), &mut out), -4);
    assert!(!out.is_null(), "-4 信封必须可得");
    let ev4: serde_json::Value =
        serde_json::from_str(&unsafe { std::ffi::CStr::from_ptr(out) }.to_string_lossy())
            .expect("失败信封必须是合法 JSON");
    assert!(
        ev4["error"]
            .as_str()
            .map(|s| s.contains("vault locked"))
            .unwrap_or(false),
        "-4 信封必须携带根因"
    );
    (hs.free_string.unwrap())(out);

    set_secret_get_invoker(None); // 恢复未接线态，不污染其他测试
}

// ==================== BUG-20261211-005：host 回调 C ABI panic 屏障 ====================
// 回调体 panic 的 unwind 穿 extern "C" 边界 = 宿主进程 abort。屏障机制级回归锁
// 在 ffi_barrier/tests.rs；这里经 vtable 函数指针打真实回调 host_log——
// subscriber 在 event 内 panic 即一次真实的回调体 panic（屏障缺失时本测试
// 直接 abort 测试进程，是进程级红不是断言红）。

/// event 落盘即 panic 的 subscriber。
struct PanickingSubscriber;

impl tracing::Subscriber for PanickingSubscriber {
    fn enabled(&self, _meta: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, _event: &tracing::Event<'_>) {
        panic!("subscriber exploded");
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

#[test]
fn log_callback_survives_panicking_subscriber() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let log = hs.log.unwrap();
    let tag = CString::new("tag").unwrap();
    let msg = CString::new("hello").unwrap();

    // vtable 函数指针直调真实回调；with_default 是线程级作用域，并行安全。
    tracing::subscriber::with_default(PanickingSubscriber, || {
        for lvl in 0..6 {
            log(lvl, tag.as_ptr(), msg.as_ptr());
        }
    });

    // 屏障拦下 panic 后回调仍可用（没有毒化任何进程级状态）。
    log(2, tag.as_ptr(), msg.as_ptr());
}

// ==================== v3/v4 回调屏障补齐（合并跟进） ====================
// host_llm_complete / host_secret_get 的调用器是装配期注入的闭包——闭包体
// panic 与 subscriber panic 同性质：unwind 穿 extern "C" = 宿主进程 abort。
// 经 vtable 函数指针打真实回调 + 注入 panicking invoker，锁「屏障在场」：
// 回 HOST_E_PANIC（-9）而非测试进程直接死掉（屏障缺失时本测试 abort 测试
// 进程，是进程级红不是断言红）。

#[test]
fn llm_complete_panicking_invoker_returns_panic_code_not_abort() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.llm_complete.unwrap();
    let req =
        CString::new(r#"{"lane":"judge","messages":[{"role":"user","content":"hi"}]}"#).unwrap();
    let name = CString::new("fixture").unwrap();
    let mut out: *mut c_char = std::ptr::null_mut();

    set_llm_complete_invoker(Some(std::sync::Arc::new(
        |_req: &str, _p: &str| -> Result<String, String> {
            panic!("invoker exploded");
        },
    )));
    assert_eq!(f(req.as_ptr(), name.as_ptr(), &mut out), HOST_E_PANIC);
    assert!(out.is_null(), "panic 路径不得写 out");

    // 屏障拦下后回调仍可用：换回正常调用器即刻恢复（无进程级毒化）。
    set_llm_complete_invoker(Some(std::sync::Arc::new(|_req: &str, _p: &str| {
        Ok(r#"{"content":"ok","model":"m"}"#.to_string())
    })));
    let mut out2: *mut c_char = std::ptr::null_mut();
    assert_eq!(f(req.as_ptr(), name.as_ptr(), &mut out2), 0);
    assert!(!out2.is_null());
    (hs.free_string.unwrap())(out2);

    set_llm_complete_invoker(None); // 恢复未接线态，不污染其他测试
}

#[test]
fn secret_get_panicking_invoker_returns_panic_code_not_abort() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.secret_get.unwrap();
    let name = CString::new("fixture").unwrap();
    let alias = CString::new("plugin/fixture/token").unwrap();
    let mut out: *mut c_char = std::ptr::null_mut();

    set_secret_get_invoker(Some(std::sync::Arc::new(
        |_p: &str, _a: &str| -> Result<String, SecretLookupFail> {
            panic!("vault invoker exploded");
        },
    )));
    assert_eq!(f(name.as_ptr(), alias.as_ptr(), &mut out), HOST_E_PANIC);
    assert!(out.is_null(), "panic 路径不得写 out");

    set_secret_get_invoker(None); // 恢复未接线态，不污染其他测试
}

// ==================== v5：request_consumer（消费方请求投递） ====================
// （桌宠统一通道反连批 B1 2026-12-25 尾插；调用器是全局 RwLock 可置可清，
// 与 v3/v4 共用 INVOKER_LOCK 串行防并行互踩。）

#[test]
fn v5_slot_present_in_built_vtable() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    assert!(
        hs.request_consumer.is_some(),
        "v5 request_consumer 槽必须恒填（未接线 = 调用时诚实报 -4）"
    );
}

#[test]
fn request_consumer_param_gates_return_minus_1() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_consumer_request_invoker(None); // 参数闸先于接线闸，不依赖接线态
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.request_consumer.unwrap();
    let name = CString::new("plugin_desktoppet").unwrap();
    let payload = CString::new(r#"{"action":"state"}"#).unwrap();
    let mut out: *mut c_char = std::ptr::null_mut();
    // null 三参各自 -1。
    assert_eq!(f(std::ptr::null(), payload.as_ptr(), 3000, &mut out), -1);
    assert_eq!(f(name.as_ptr(), std::ptr::null(), 3000, &mut out), -1);
    assert_eq!(
        f(name.as_ptr(), payload.as_ptr(), 3000, std::ptr::null_mut()),
        -1
    );
    assert!(out.is_null(), "参数无效路径不得写 out");
}

#[test]
fn request_consumer_unwired_returns_minus_4() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    set_consumer_request_invoker(None);
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.request_consumer.unwrap();
    let name = CString::new("plugin_desktoppet").unwrap();
    let payload = CString::new(r#"{"action":"state"}"#).unwrap();
    let mut out: *mut c_char = std::ptr::null_mut();
    assert_eq!(
        f(name.as_ptr(), payload.as_ptr(), 3000, &mut out),
        -4,
        "未接线 -4"
    );
    assert!(out.is_null(), "未接线无细节，不写 out");
}

#[test]
fn request_consumer_wired_success_failure_and_routing_args() {
    let _v = VTABLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _i = INVOKER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let hs = build_host_services(&std::env::temp_dir());
    let f = hs.request_consumer.unwrap();
    let name = CString::new("plugin_desktoppet").unwrap();
    let payload = CString::new(r#"{"action":"state"}"#).unwrap();

    // 成功臂：0 + 回复行 + free_string 归还；plugin_name/payload/timeout 全透传。
    set_consumer_request_invoker(Some(std::sync::Arc::new(
        |plugin: &str, line: &str, timeout_ms: u64| -> Result<String, String> {
            assert_eq!(plugin, "plugin_desktoppet", "plugin_name 必须透传给调用器");
            assert_eq!(line, r#"{"action":"state"}"#, "payload 原样透传");
            assert_eq!(timeout_ms, 3000, "timeout_ms 必须透传给调用器");
            Ok(r#"{"ok":true}"#.to_string())
        },
    )));
    let mut out: *mut c_char = std::ptr::null_mut();
    assert_eq!(f(name.as_ptr(), payload.as_ptr(), 3000, &mut out), 0);
    assert!(!out.is_null());
    let got = unsafe { std::ffi::CStr::from_ptr(out) }
        .to_string_lossy()
        .into_owned();
    assert_eq!(got, r#"{"ok":true}"#, "成功臂回回复行不回信封");
    (hs.free_string.unwrap())(out);
    out = std::ptr::null_mut();

    // -6 臂：请求失败（无连接/超时）+ error 信封（归插件，free_string 归还）。
    set_consumer_request_invoker(Some(std::sync::Arc::new(
        |_p: &str, _l: &str, _t: u64| -> Result<String, String> {
            Err("no active consumer connection".to_string())
        },
    )));
    assert_eq!(f(name.as_ptr(), payload.as_ptr(), 3000, &mut out), -6);
    assert!(!out.is_null(), "-6 信封必须可得");
    let ev: serde_json::Value =
        serde_json::from_str(&unsafe { std::ffi::CStr::from_ptr(out) }.to_string_lossy())
            .expect("失败信封必须是合法 JSON");
    assert!(
        ev["error"]
            .as_str()
            .map(|s| s.contains("no active consumer connection"))
            .unwrap_or(false),
        "-6 信封必须携带根因"
    );
    (hs.free_string.unwrap())(out);
    out = std::ptr::null_mut();

    // panic 臂：调用器 panic = 屏障拦下回 HOST_E_PANIC，不 abort 测试进程。
    set_consumer_request_invoker(Some(std::sync::Arc::new(
        |_p: &str, _l: &str, _t: u64| -> Result<String, String> {
            panic!("consumer invoker exploded");
        },
    )));
    assert_eq!(
        f(name.as_ptr(), payload.as_ptr(), 3000, &mut out),
        HOST_E_PANIC
    );
    assert!(out.is_null(), "panic 路径不得写 out");

    set_consumer_request_invoker(None); // 恢复未接线态，不污染其他测试
}
