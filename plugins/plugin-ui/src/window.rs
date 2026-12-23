//! Window creation logic for Dashboard and Approval windows (tao + wry).
//!
//! This module is only used on non-Linux platforms.
//! On Linux, window_gtk.rs provides the GTK + WebKitGTK implementation.

#[cfg(not(target_os = "macos"))]
use crate::bring_window_to_foreground;
use crate::ffi_barrier::barrier;
#[cfg(target_os = "windows")]
use crate::set_active_hwnd;
use crate::{
    is_close_requested, set_approval_result, take_bring_to_front_requested, WindowConfig,
    PLUGIN_ERR_WINDOW,
};

use tao::dpi::{LogicalSize, PhysicalPosition};
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoop};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::window::{Icon, WindowBuilder};
use wry::{WebContext, WebViewBuilder};

// Embedded brand icon (256x256 PNG, rendered from SVG by icon-tool)
const ICON_PNG: &[u8] = include_bytes!("../icons/icon.png");

// ---------------------------------------------------------------------------
// Dashboard window
// ---------------------------------------------------------------------------

/// Decode the embedded icon PNG into a Tao Icon using host's decode_png.
/// Returns None if host services are unavailable or decoding fails.
fn create_window_icon() -> Option<Icon> {
    let host_ptr = crate::HOST_PTR.load(std::sync::atomic::Ordering::SeqCst);
    if host_ptr.is_null() {
        return None;
    }
    let host = unsafe { &*host_ptr };
    let decode_fn = host.decode_png?;

    // First call: query required dimensions (out_rgba=null → returns -3 with w/h filled)
    let mut w: u32 = 0;
    let mut h: u32 = 0;
    decode_fn(
        ICON_PNG.as_ptr(),
        ICON_PNG.len(),
        std::ptr::null_mut(),
        0,
        &mut w,
        &mut h,
    );
    if w == 0 || h == 0 {
        return None;
    }

    let buf_len = (w * h * 4) as usize;
    let mut rgba = vec![0u8; buf_len];
    let rc = decode_fn(
        ICON_PNG.as_ptr(),
        ICON_PNG.len(),
        rgba.as_mut_ptr(),
        buf_len,
        &mut w,
        &mut h,
    );
    if rc != 0 {
        return None;
    }

    Icon::from_rgba(rgba, w, h).ok()
}

/// Create a Dashboard window that loads a URL directly.
///
/// The host process provides the URL and an optional initialization script.
/// No reverse proxy or token injection happens in the DLL — that's all
/// handled by the host process.
pub fn create_dashboard_window(config: &WindowConfig) -> Result<(), i32> {
    let url = config.url.clone().unwrap_or_default();

    if url.is_empty() {
        eprintln!("[plugin-ui] dashboard: url is required");
        return Err(PLUGIN_ERR_WINDOW);
    }

    let event_loop = EventLoop::new();
    let icon = create_window_icon();
    let mut builder = WindowBuilder::new()
        .with_title(&config.title)
        .with_inner_size(LogicalSize::new(config.width, config.height));
    if let Some(ico) = icon {
        builder = builder.with_window_icon(Some(ico));
    }
    let window = builder.build(&event_loop).map_err(|e| {
        eprintln!("[plugin-ui] failed to create window: {:?}", e);
        PLUGIN_ERR_WINDOW
    })?;

    // Center the window
    center_window(&window, config.width, config.height);

    // Capture HWND for bring-to-front dedup
    capture_hwnd(&window);

    // WebContext: data directory in %TEMP% so we don't pollute the exe directory
    let (mut web_context, data_dir) = create_web_context("dashboard");

    let mut builder = WebViewBuilder::with_web_context(&mut web_context)
        .with_url(&url)
        .with_devtools(true)
        // 剪贴板权限（2026-11-12 会话分叉入口批）：wry 的 clipboard 属性 =
        // WebView2 PermissionRequested 对 CLIPBOARD_READ 自动 Allow（静默放行，
        // 不弹权限提示）——自定义右键菜单「粘贴」与 Ctrl+V 依赖
        // navigator.clipboard.readText，零提示是本批的验收面。
        .with_clipboard(true);

    // Inject init script (e.g. window.__DASHBOARD_TOKEN__) before page loads
    if let Some(ref script) = config.init_script {
        builder = builder.with_initialization_script(script);
    }

    // Log navigation events for debugging (especially useful on Linux/WebKitGTK)
    builder = builder.with_navigation_handler(|url: String| {
        // BUG-20261222-001：wry 回调经 WebView2 COM 蹦床（extern "system"），
        // 闭包内 panic 在蹦床边界 abort 宿主——导出壳屏障拦不到。兜底放行
        // （本闭包只做日志，无状态）。
        barrier("win nav dashboard", || {
            eprintln!("[plugin-ui] navigation: {}", url);
            true
        })
        .unwrap_or(true)
    });

    let _webview = builder.build(&window).map_err(|e| {
        eprintln!("[plugin-ui] failed to create webview: {:?}", e);
        PLUGIN_ERR_WINDOW
    })?;

    eprintln!("[plugin-ui] Dashboard window created, loading {}", url);

    // Run event loop (blocking)
    run_event_loop(event_loop, window);

    // BUG-20261115-010：先 drop webview/web_context（关 WebView2 controller
    // → 浏览器进程开始退出）再清数据目录。旧序在 controller 仍持用户数据
    // 文件夹句柄时单发 remove_dir_all，Windows 上 sharing violation 必败。
    drop(_webview);
    drop(web_context);
    // Clean up WebView2 data directory
    cleanup_web_context(&data_dir);

    Ok(())
}

// ---------------------------------------------------------------------------
// Approval window
// ---------------------------------------------------------------------------

/// Create an Approval window with inline HTML content.
///
/// The host process provides the complete HTML page. The DLL serves it via
/// a custom `nemesis://` protocol and captures the user's response when
/// the JS navigates to `nemesis://localhost/__approval_result?action=...`.
pub fn create_approval_window(config: &WindowConfig) -> Result<(), i32> {
    let html = config.html.clone().unwrap_or_default();

    if html.is_empty() {
        eprintln!("[plugin-ui] approval: html content is required");
        return Err(PLUGIN_ERR_WINDOW);
    }

    let event_loop = EventLoop::new();
    let icon = create_window_icon();
    let mut builder = WindowBuilder::new()
        .with_title(&config.title)
        .with_inner_size(LogicalSize::new(750.0, 700.0))
        .with_resizable(true);
    if let Some(ico) = icon {
        builder = builder.with_window_icon(Some(ico));
    }
    let window = builder.build(&event_loop).map_err(|e| {
        eprintln!("[plugin-ui] failed to create window: {:?}", e);
        PLUGIN_ERR_WINDOW
    })?;

    // Capture HWND for bring-to-front dedup
    capture_hwnd(&window);

    // Approval windows are ephemeral — use temp data directory
    let (mut web_context, data_dir) = create_web_context("approval");

    // Use custom protocol to serve HTML (gives proper origin, unlike data: URIs)
    let html_for_protocol = html.clone();
    let _webview = WebViewBuilder::with_web_context(&mut web_context)
        .with_url("nemesis://localhost/__approval_page")
        // 与 Dashboard 同款剪贴板放行（审批页输入框粘贴路径同依赖）。
        .with_clipboard(true)
        .with_navigation_handler(|url: String| -> bool {
            // BUG-20261222-001：同上 COM 蹦床。兜底放行（结果槽未置位时
            // 超时兜底线程照常自动拒绝，审批语义不因 panic 降级为放行）。
            barrier("win nav approval", || {
                // Intercept approval result navigation from JS
                if url.contains("/__approval_result") {
                    let action = url
                        .split("action=")
                        .nth(1)
                        .map(|s| s.split('&').next().unwrap_or("rejected"))
                        .unwrap_or("rejected");
                    eprintln!(
                        "[plugin-ui] Navigation handler: approval result = {}",
                        action
                    );
                    set_approval_result(action);
                    return false; // Block navigation, we handled it
                }
                true // Allow all other navigations
            })
            .unwrap_or(true)
        })
        .with_asynchronous_custom_protocol(
            "nemesis".into(),
            move |_webview_id, request, responder| {
                // BUG-20261222-001：同上 COM 蹦床。屏障只包「算响应」（respond
                // 消费 responder，必须在屏障外恰好一次）；panic → 500 诚实响应
                // （WebView2 请求不回会挂起）。体内 .unwrap() 从此受屏障保护。
                let response = barrier("win custom protocol", || {
                    let uri = request.uri().path();

                    // Serve the approval HTML
                    if uri == "/__approval_page" {
                        wry::http::Response::builder()
                            .status(200)
                            .header("Content-Type", "text/html; charset=utf-8")
                            .body(html_for_protocol.as_bytes().to_vec())
                            .unwrap()
                    } else if uri.starts_with("/__approval_result") {
                        let action = request
                            .uri()
                            .query()
                            .and_then(|q| {
                                q.split('&').find_map(|pair| {
                                    let mut parts = pair.splitn(2, '=');
                                    let key = parts.next()?;
                                    let value = parts.next()?;
                                    if key == "action" {
                                        Some(value.to_string())
                                    } else {
                                        None
                                    }
                                })
                            })
                            .unwrap_or_else(|| "rejected".to_string());

                        eprintln!("[plugin-ui] Approval result: {}", action);
                        set_approval_result(&action);

                        wry::http::Response::builder()
                            .status(200)
                            .body("ok".as_bytes().to_vec())
                            .unwrap()
                    } else {
                        wry::http::Response::builder()
                            .status(404)
                            .body("not found".as_bytes().to_vec())
                            .unwrap()
                    }
                })
                .unwrap_or_else(|| {
                    wry::http::Response::builder()
                        .status(500)
                        .body("internal error".as_bytes().to_vec())
                        .unwrap_or_else(|_| {
                            wry::http::Response::new("internal error".as_bytes().to_vec())
                        })
                });
                responder.respond(response);
            },
        )
        .with_devtools(true)
        .build(&window)
        .map_err(|e| {
            eprintln!("[plugin-ui] failed to create webview: {:?}", e);
            PLUGIN_ERR_WINDOW
        })?;

    eprintln!("[plugin-ui] Approval window created");

    // Safety net timeout thread — auto-reject if user doesn't respond.
    // The HTML JS countdown fires first; this is a fallback.
    let timeout_secs = config.timeout_seconds;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(timeout_secs));
        // Only auto-reject if no result has been set yet
        if crate::get_approval_result_value().is_none() {
            eprintln!(
                "[plugin-ui] Approval timeout ({}s) — auto-rejecting",
                timeout_secs
            );
            set_approval_result("rejected");
        }
    });

    // Run event loop (blocking) — returns when ControlFlow::Exit is set
    eprintln!("[plugin-ui] Entering event loop...");
    run_event_loop(event_loop, window);
    eprintln!("[plugin-ui] Event loop exited");

    // BUG-20261115-010：先 drop webview/web_context（关 WebView2 controller
    // → 浏览器进程开始退出）再清数据目录（dashboard 同款，见那边注释）。
    drop(_webview);
    drop(web_context);
    // Clean up WebView2 data directory
    cleanup_web_context(&data_dir);

    eprintln!("[plugin-ui] create_approval_window returning Ok");
    Ok(())
}

// ---------------------------------------------------------------------------
// Event loop
// ---------------------------------------------------------------------------

/// Run the event loop until the window closes or close is requested.
///
/// Uses `WaitUntil` with a 100ms interval so the event loop periodically
/// checks `CLOSE_REQUESTED` and `BRING_TO_FRONT_REQUESTED` flags.
fn run_event_loop(mut event_loop: EventLoop<()>, window: tao::window::Window) {
    event_loop.run_return(move |event, _, control_flow| {
        // BUG-20261222-001：tao 事件回调经 wnd_proc（extern "system"），panic
        // 曾穿边界 abort 宿主——吞掉留痕；ControlFlow 维持上一迭代值继续轮询
        // （WaitUntil 100ms 节拍下 close 检测下一 tick 照常命中）。
        barrier("win event loop", || {
            *control_flow = ControlFlow::WaitUntil(
                std::time::Instant::now() + std::time::Duration::from_millis(100),
            );

            // Check for bring-to-front request (from parent via WebSocket)
            process_bring_to_front(&window);

            // Check for close request (set by set_approval_result or timeout thread)
            if is_close_requested() {
                eprintln!("[plugin-ui] Event loop: close requested, exiting");
                *control_flow = ControlFlow::Exit;
                return;
            }

            match event {
                Event::NewEvents(tao::event::StartCause::Init) => {
                    process_bring_to_front(&window);
                }
                Event::MainEventsCleared => {
                    process_bring_to_front(&window);
                    if is_close_requested() {
                        eprintln!("[plugin-ui] MainEventsCleared: close requested, exiting");
                        *control_flow = ControlFlow::Exit;
                    }
                }
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    ..
                } => {
                    eprintln!("[plugin-ui] CloseRequested event, exiting");
                    *control_flow = ControlFlow::Exit;
                }
                Event::WindowEvent {
                    event: WindowEvent::Destroyed,
                    ..
                } => {
                    eprintln!("[plugin-ui] Destroyed event, exiting");
                    *control_flow = ControlFlow::Exit;
                }
                _ => {}
            }
        });
    });
}

/// Consume a pending bring-to-front request and act on the window.
///
/// Platform dispatch (runs on the event loop's main thread — both backends
/// require window calls there):
/// - **macOS**: restore from the Dock (`set_minimized(false)`) then focus.
///   `ACTIVE_HWND` is only populated on Windows, so the hwnd path is a no-op
///   here; and tao's `set_focus()` skips minimized windows, so the restore
///   must run first.
/// - **Windows**: Win32 `ShowWindow` + `SetForegroundWindow` via the captured
///   hwnd (unchanged behavior).
#[cfg_attr(not(target_os = "macos"), allow(unused_variables))]
fn process_bring_to_front(window: &tao::window::Window) {
    if !take_bring_to_front_requested() {
        return;
    }

    #[cfg(target_os = "macos")]
    {
        window.set_minimized(false);
        window.set_focus();
    }

    #[cfg(not(target_os = "macos"))]
    {
        bring_window_to_foreground();
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Extract the native window handle (HWND on Windows) and store it globally.
#[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
fn capture_hwnd(window: &tao::window::Window) {
    #[cfg(target_os = "windows")]
    {
        use raw_window_handle::HasWindowHandle;
        if let Ok(handle) = window.window_handle() {
            if let raw_window_handle::RawWindowHandle::Win32(win32_handle) = handle.as_raw() {
                let hwnd = win32_handle.hwnd.get() as isize;
                set_active_hwnd(hwnd);
            }
        }
    }
}

/// Create a WebContext with a unique data directory in %TEMP%.
fn create_web_context(window_type: &str) -> (WebContext, std::path::PathBuf) {
    let id = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);

    let data_dir = std::env::temp_dir()
        .join("nemesisbot-webview2")
        .join(format!("{}-{}", window_type, id));

    let _ = std::fs::create_dir_all(&data_dir);

    let path = data_dir.clone();
    (WebContext::new(Some(data_dir)), path)
}

/// Remove the WebView2 data directory created for a window session.
///
/// BUG-20261115-010 韧性删除（fsutil 同款纪律的模块内联版）：WebView2
/// 浏览器进程（msedgewebview2.exe）在 controller 关闭后**异步**退出，短
/// 窗口内仍持用户数据文件夹句柄；AV/索引器瞬时句柄同族。单发删除撞
/// sharing violation → %TEMP%\nemesisbot-webview2 每开一次窗泄漏一个完整
/// profile（目录名毫秒级唯一，永不复用）。退避重试 + 尽力而为语义：
/// 最终失败 warn 不 panic（残留只影响 TEMP 整洁度）。
fn cleanup_web_context(data_dir: &std::path::Path) {
    for _attempt in 0..10u32 {
        match std::fs::remove_dir_all(data_dir) {
            Ok(()) => {
                eprintln!("[plugin-ui] cleaned up WebView2 data dir: {:?}", data_dir);
                return;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
        }
    }
    eprintln!(
        "[plugin-ui] warning: failed to clean up WebView2 data dir {:?} (browser process still exiting?)",
        data_dir
    );
}

/// Center a window on the primary monitor.
fn center_window(window: &tao::window::Window, width: f64, height: f64) {
    if let Some(monitor) = window
        .primary_monitor()
        .or_else(|| window.current_monitor())
    {
        let monitor_size = monitor.size();
        let scale = monitor.scale_factor();
        let x = (monitor_size.width as f64 / scale - width) / 2.0;
        let y = (monitor_size.height as f64 / scale - height) / 2.0;
        let _ =
            window.set_outer_position(PhysicalPosition::new(x.max(0.0) as i32, y.max(0.0) as i32));
    }
}

// BUG-20261115-010 回归锁：WebView2 数据目录韧性删除（drop 序 + 退避重试）。
#[cfg(test)]
mod window_cleanup_tests;
