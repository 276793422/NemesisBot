//! 活体执行体集成测试：真实壳 DLL + 真实 nemesisbot.exe（pet 形态宿主），
//! 全链监督（装载待机→面板唤出→握手→工具→关闭→重拉→急停→停机租约释放；
//! 2026-12-25 单 dll 融合 + 待机初态契约对齐）。
//!
//! 运行条件：`NEMESIS_DESKTOPPET_LIVE=1`（会真在桌面弹出桌宠窗口）+ 主仓
//! `target/{debug,release}/nemesisbot.exe` 已构建（本测试不递归构建主仓，
//! 缺席诚实跳过），未设时诚实跳过。无交互桌面（会话不可交互）时按
//! phase=unavailable 诚实跳过。
//!
//! 2026-12-21 进程形态重构对齐：执行体从 desktop-pet.exe 换成 nemesisbot.exe
//! （`--pet-check` / `--managed` 语义由 nemesisbot 宿主承载）；pet 进程是
//! 完整 gateway，会取 `<NEMESISBOT_HOME>/.gateway.lock`——测试注入私有
//! pet home（`NEMESIS_DESKTOPPET_HOME` → tmp），绝不碰用户真实 pet home。

#![cfg(windows)]

mod common;

use common::{PluginDll, TempDir, ensure_dll, wait_until};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::Duration;

const LIVE_ENV: &str = "NEMESIS_DESKTOPPET_LIVE";
const PORT_FILE_ENV: &str = "NEMESIS_DESKTOPPET_PORT_FILE";
const EXE_OVERRIDE_ENV: &str = "NEMESIS_DESKTOPPET_EXE";
const PET_HOME_OVERRIDE_ENV: &str = "NEMESIS_DESKTOPPET_HOME";

fn live_enabled() -> bool {
    std::env::var(LIVE_ENV).ok().as_deref() == Some("1")
}

/// 找主仓现成 nemesisbot.exe（debug 优先，其次 release）；缺席 = None（调用方
/// 诚实 SKIP——活体测试不递归构建主仓，分钟级构建违背活体快路径）。
fn repo_root() -> Option<PathBuf> {
    // ws_root() = plugin-desktoppet 目录；两级父 = 主仓根（CARGO_MANIFEST_DIR
    // 是 shell/，一层父到 plugin-desktoppet/，两层父到主仓根）。
    common::ws_root()
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
}

fn host_exe() -> Option<PathBuf> {
    let repo = repo_root()?;
    ["debug", "release"]
        .iter()
        .map(|profile| {
            repo.join("target")
                .join(profile)
                .join(format!("nemesisbot{}", std::env::consts::EXE_SUFFIX))
        })
        .find(|p| p.is_file())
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

/// 失败现场：壳日志尾部 + status 关键字段（e2e 失败信息必须自带现场，
/// 不允许盲猜重跑）。
fn dump_live_failure(dll: &PluginDll, stage: &str) {
    eprintln!("—— 失败现场（{stage}）——");
    let logs = common::CAPTURED_LOG.lock().expect("日志捕获锁");
    let tail: Vec<&String> = logs.iter().rev().take(30).collect();
    for line in tail.iter().rev() {
        eprintln!("[shell-log] {line}");
    }
    drop(logs);
    if let Some(s) = dll.status() {
        eprintln!("[status] {s}");
    }
    // 执行体 stderr（每次拉起截断；测试宿主数据目录下）。拉起即退类失败
    // 的根因通常只在这里。
    if let Ok(err) = std::fs::read_to_string("C:\\desktoppet-it-data\\executor.err.log") {
        let tail: Vec<&str> = err.lines().rev().take(20).collect();
        for line in tail.iter().rev() {
            eprintln!("[executor.err] {line}");
        }
    }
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
        unsafe { std::env::remove_var(EXE_OVERRIDE_ENV) };
        unsafe { std::env::remove_var(PET_HOME_OVERRIDE_ENV) };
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

    let Some(exe_src) = host_exe() else {
        eprintln!(
            "SKIP live_full_chain_with_real_pet：主仓 nemesisbot.exe 未构建（target/{{debug,release}}）"
        );
        return;
    };
    let dll_src = ensure_dll();
    let tmp = TempDir::new("live");
    let dll_path = tmp.path().join("plugin_desktoppet.dll");
    std::fs::copy(&dll_src, &dll_path).expect("拷贝壳 DLL 到私有目录");
    let exe_path = tmp
        .path()
        .join(format!("nemesisbot{}", std::env::consts::EXE_SUFFIX));
    std::fs::copy(&exe_src, &exe_path).expect("拷贝执行体（宿主 nemesisbot.exe）");
    // pet 进程 LoadLibrary plugin_desktoppet.dll——单 dll 融合（2026-12-25）
    // 后 pet 宿主消费与 gateway 装载是同一文件，私有部署 = 壳 dll 再拷一份
    // 进 plugins/ 子目录（候选序 exe 旁 plugins/）。此前双 dll 时代拷的是
    // pet crate 独立 cdylib desktop_pet.dll，该产物已退役。
    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("创建私有 plugins 目录");
    std::fs::copy(&dll_src, plugins_dir.join("plugin_desktoppet.dll"))
        .expect("拷贝插件 dll（壳 + 桌宠 UI 单 dll）进私有 plugins/");

    // 测试宿主的插件数据目录（executor.err.log 落点）——宿主不创建，壳
    // File::create 失败会把执行体 stderr 丢掉，失败现场就只剩 exit code。
    // 活体测试要抓 stderr，先建好目录。
    let data_dir = std::path::Path::new("C:\\desktoppet-it-data");
    let _ = std::fs::create_dir_all(data_dir);

    let port_file = tmp.path().join("pet.port");
    let pet_home = tmp.path().join("pet-home");
    std::fs::create_dir_all(&pet_home).expect("创建私有 pet home");
    unsafe { std::env::set_var(EXE_OVERRIDE_ENV, &exe_path) };
    unsafe {
        std::env::set_var(PORT_FILE_ENV, &port_file);
    }
    unsafe {
        std::env::set_var(PET_HOME_OVERRIDE_ENV, &pet_home);
    }

    let dll = PluginDll::load(&dll_path);
    let mut guard = LiveGuard {
        dll_path: dll_path.clone(),
        port_file: port_file.clone(),
        finished: false,
    };

    assert_eq!(dll.np_init(&common::test_host()), 0);
    assert_eq!(dll.np_start(), 0, "监督器启动");

    // —— 全链零：装载 ≠ 拉起（2026-12-25 待机初态拍板）。私有部署无壳配置
    // 目录 → auto_start 缺省 false → 进 Standby，不探测不拉起。 ——
    let ok0 = wait_until(Duration::from_secs(3), Duration::from_millis(200), || {
        phase_of(&dll) == "standby"
    });
    assert!(ok0, "np_start 后应进 standby（当前 {}）", phase_of(&dll));
    let st0 = status_json(&dll);
    assert_eq!(st0["auto_start"], false, "无配置目录 = 缺省不自动拉起");
    assert_eq!(st0["pid"], serde_json::Value::Null, "待机期无桌宠进程");

    // —— 全链一：面板唤出（launch）→ running（真实 precheck+launch+握手）——
    // 单 dll 融合验收点：pet 宿主 LoadLibrary 同一 plugin_desktoppet.dll。
    let launch_res: serde_json::Value =
        serde_json::from_str(&dll.tool_execute("launch", "null", r#"{"source":"ui-direct"}"#))
            .expect("launch 结果 JSON");
    assert_eq!(launch_res["is_error"], false, "面板唤出放行");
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
    if !ok {
        dump_live_failure(&dll, "全链一：拉起到 running");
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
    let ok4 = wait_until(Duration::from_secs(45), Duration::from_millis(500), || {
        phase_of(&dll) == "running"
    });
    if !ok4 {
        dump_live_failure(&dll, "全链四：launch 重拉");
    }
    assert!(ok4, "launch 后应回 running（当前 {}）", phase_of(&dll));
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
