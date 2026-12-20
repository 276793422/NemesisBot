//! 活体执行体集成测试：真实 DLL + 真实 desktop-pet.exe，全链监督
//! （启动→握手→工具→关闭→重拉→急停→停机租约释放）。
//!
//! 运行条件：`NEMESIS_DESKTOPPET_LIVE=1`（会真在桌面弹出桌宠窗口），
//! 未设时诚实跳过。无交互桌面（会话不可交互）时按 phase=unavailable 诚实跳过。

#![cfg(windows)]

mod common;

use common::{PluginDll, TempDir, ensure_dll, ensure_pet_exe, wait_until};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

const LIVE_ENV: &str = "NEMESIS_DESKTOPPET_LIVE";
const PORT_FILE_ENV: &str = "NEMESIS_DESKTOPPET_PORT_FILE";
const EXE_OVERRIDE_ENV: &str = "NEMESIS_DESKTOPPET_EXE";

fn live_enabled() -> bool {
    std::env::var(LIVE_ENV).ok().as_deref() == Some("1")
}

fn phase_of(dll: &PluginDll) -> String {
    match dll.status() {
        Some(s) => serde_json::from_str::<serde_json::Value>(&s)
            .ok()
            .and_then(|v| v["phase"].as_str().map(str::to_string))
            .unwrap_or_else(|| "<status-null>".into()),
        None => "<no-init>".into(),
    }
}

fn status_json(dll: &PluginDll) -> serde_json::Value {
    let s = dll.status().expect("status 非 null（已初始化）");
    serde_json::from_str(&s).expect("status JSON 解析")
}

fn port_open(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok()
}

/// 兜底清场：测试 panic/失败时也要停掉监督租约，不让桌宠在桌面上滞留。
struct LiveGuard {
    dll_path: PathBuf,
    port_file: PathBuf,
    finished: bool,
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        unsafe { std::env::remove_var(PORT_FILE_ENV) };
        if self.finished {
            return;
        }
        if let Some(dll) = PluginDll::try_load(&self.dll_path) {
            dll.np_stop();
            dll.np_shutdown();
            // 给桌宠一点自退时间（租约释放后约 1.5s）。
            let _ = wait_until(Duration::from_secs(8), Duration::from_millis(300), || {
                std::fs::read_to_string(&self.port_file)
                    .map(|c| c.trim().is_empty())
                    .unwrap_or(true)
            });
        }
    }
}

#[test]
fn live_full_chain_with_real_pet() {
    if !live_enabled() {
        // 诚实跳过：活体测试需要显式点名（会真弹桌宠窗口）。
        return;
    }

    let dll_src = ensure_dll();
    let exe_src = ensure_pet_exe();
    let tmp = TempDir::new("live");
    let dll_path = tmp.path().join("plugin_desktoppet.dll");
    std::fs::copy(&dll_src, &dll_path).expect("拷贝壳 DLL 到私有目录");
    std::fs::copy(&exe_src, tmp.path().join("desktop-pet.exe")).expect("拷贝执行体");

    let port_file = tmp.path().join("pet.port");
    unsafe { std::env::remove_var(EXE_OVERRIDE_ENV) };
    unsafe {
        std::env::set_var(PORT_FILE_ENV, &port_file);
    }

    let dll = PluginDll::load(&dll_path);
    let mut guard = LiveGuard {
        dll_path: dll_path.clone(),
        port_file: port_file.clone(),
        finished: false,
    };

    assert_eq!(dll.np_init(&common::test_host()), 0);
    assert_eq!(dll.np_start(), 0, "监督器启动");

    // —— 全链一：拉起到 running（真实 precheck+launch+握手）。 ——
    let ok = wait_until(Duration::from_secs(45), Duration::from_millis(500), || {
        phase_of(&dll) == "running"
    });
    let phase_now = phase_of(&dll);
    if !ok && phase_now == "unavailable" {
        // 无交互桌面（服务会话）——诚实跳过。
        eprintln!("SKIP live_full_chain_with_real_pet：会话不可交互（phase=unavailable）");
        dll.np_stop();
        dll.np_shutdown();
        guard.finished = true;
        return;
    }
    assert!(ok, "45s 内未到 running（当前 phase={phase_now}）");

    let st = status_json(&dll);
    let pid = st["pid"].as_u64().expect("pid 在场");
    assert!(pid > 0, "真实进程 pid");
    assert_eq!(st["managed"], true, "托管拉起");
    let port = st["port"].as_u64().expect("端口在场") as u16;
    assert!(port > 0);
    let pet_version = st["pet_version"].as_str().unwrap_or_default().to_string();
    assert!(!pet_version.is_empty(), "握手拿到桌宠版本");
    assert!(port_open(port), "桌宠端口在听");

    // —— 全链二：工具三连（query state / query list / act say）。 ——
    let ctx = r#"{"source":"agent"}"#;
    let state_res: serde_json::Value =
        serde_json::from_str(&dll.tool_execute("query", r#"{"query":"state"}"#, ctx))
            .expect("query 结果 JSON");
    assert_eq!(state_res["is_error"], false, "query state 成功");
    let state_payload: serde_json::Value =
        serde_json::from_str(state_res["content"].as_str().expect("content")).expect("载荷 JSON");
    assert_eq!(state_payload["ok"], true, "桌宠 state 应答 ok");

    let list_res: serde_json::Value =
        serde_json::from_str(&dll.tool_execute("query", r#"{"query":"list_actions"}"#, ctx))
            .expect("query list 结果 JSON");
    assert_eq!(list_res["is_error"], false);

    let say_res: serde_json::Value = serde_json::from_str(&dll.tool_execute(
        "act",
        r#"{"action":"say","text":"插件壳活体测试"}"#,
        ctx,
    ))
    .expect("act 结果 JSON");
    assert_eq!(say_res["is_error"], false, "act say 成功");

    // —— 全链三：quit（UI 源）→ user_stopped → 端口消失。 ——
    let quit_res: serde_json::Value =
        serde_json::from_str(&dll.tool_execute("quit", "null", r#"{"source":"ui-direct"}"#))
            .expect("quit 结果 JSON");
    assert_eq!(quit_res["is_error"], false, "quit（UI 源）放行");
    assert!(
        wait_until(Duration::from_secs(15), Duration::from_millis(300), || {
            phase_of(&dll) == "user_stopped"
        }),
        "quit 后应入 user_stopped（当前 {}）",
        phase_of(&dll)
    );
    assert!(
        wait_until(Duration::from_secs(8), Duration::from_millis(300), || {
            !port_open(port)
        }),
        "桌宠退出后端口应关闭"
    );

    // —— 全链四：launch（UI 源）→ 重新 running（监督者换装新进程）。 ——
    let launch_res: serde_json::Value =
        serde_json::from_str(&dll.tool_execute("launch", "null", r#"{"source":"ui-direct"}"#))
            .expect("launch 结果 JSON");
    assert_eq!(launch_res["is_error"], false, "launch（UI 源）放行");
    assert!(
        wait_until(Duration::from_secs(45), Duration::from_millis(500), || {
            phase_of(&dll) == "running"
        }),
        "launch 后应回 running（当前 {}）",
        phase_of(&dll)
    );
    let st2 = status_json(&dll);
    let pid2 = st2["pid"].as_u64().expect("pid 在场");
    assert_ne!(pid2, pid, "重拉后是新进程");
    let port2 = st2["port"].as_u64().expect("端口在场") as u16;
    assert!(port_open(port2));

    // —— 全链五：急停冻结工具面，桌宠进程保持在场（auto_stop 只停自主）。 ——
    assert_eq!(dll.emergency_stop(1), 0);
    let frozen_res: serde_json::Value =
        serde_json::from_str(&dll.tool_execute("query", r#"{"query":"state"}"#, ctx))
            .expect("冻结期 query 结果 JSON");
    assert_eq!(frozen_res["is_error"], true);
    let frozen_msg = frozen_res["content"].as_str().expect("content");
    assert!(
        frozen_msg.contains("急停"),
        "冻结文案必点急停：{frozen_msg}"
    );
    assert!(port_open(port2), "急停期间桌宠进程保持在场");
    assert_eq!(dll.emergency_stop(0), 0);

    // —— 全链六：np_stop 释放租约 → 桌宠自退 → 端口关闭。 ——
    assert_eq!(dll.np_stop(), 0);
    assert!(
        wait_until(Duration::from_secs(12), Duration::from_millis(300), || {
            !port_open(port2)
        }),
        "租约释放后桌宠应自退（当前 {}）",
        phase_of(&dll)
    );
    let stopped: serde_json::Value =
        serde_json::from_str(&dll.status().expect("status")).expect("status JSON");
    assert_eq!(stopped["phase"], "stopped");

    assert_eq!(dll.np_shutdown(), 0);
    guard.finished = true;
}
