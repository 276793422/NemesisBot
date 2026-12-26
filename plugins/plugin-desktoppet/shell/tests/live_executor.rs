//! 活体执行体集成测试（B3 统一通道反连形态，窄化）：真实壳 DLL + 真实
//! nemesisbot.exe（pet 形态宿主），验证「反连枢纽缺席时诚实失败」全链：
//! 装载待机 → 面板唤出（launch 受理）→ 真执行体拉起 → 桥缺席探测不可达 →
//! 握手超时记账失败（last_error 含「没有上线」）→ backoff/gave_up →
//! 停机 → 执行体自退（首连看门狗）。
//!
//! B3 后的完整快乐链（反连在线 → running → query/act → quit → 重拉 →
//! 急停）需要真 gateway 装配（宿主桥 v5 `request_consumer` 槽指向真
//! pet_hub），由活体八景驱动脚本在真 gateway 进程内承接；测试宿主给不出
//! 真 hub，模拟 hub 只会测到替身自己的行为——不再进 cargo 集成测试。
//!
//! 运行条件：`NEMESIS_DESKTOPPET_LIVE=1`（会真在桌面短暂弹出桌宠窗口——
//! 无反连时 pet 侧 15s 首连看门狗自退）+ 主仓
//! `target/{debug,release}/nemesisbot.exe` 已构建（本测试不递归构建主仓，
//! 缺席诚实跳过）。无交互桌面（会话不可交互）按 phase=unavailable 诚实跳过。
//!
//! B3 pet 形态：不读 config、不建 workspace、不监听端口——无需注入
//! `NEMESISBOT_HOME`（历史注入已随行协议退役）。测试宿主 vtable 的
//! `request_consumer=None` → 反连枢纽缺席 = 壳侧握手探测恒不可达 +
//! pet 侧租约永不授予（首连看门狗自退），两路收敛到「没有上线」。

#![cfg(windows)]

mod common;

use common::{PluginDll, TempDir, ensure_dll, wait_until};
use std::path::{Path, PathBuf};
use std::time::Duration;

const LIVE_ENV: &str = "NEMESIS_DESKTOPPET_LIVE";
const EXE_OVERRIDE_ENV: &str = "NEMESIS_DESKTOPPET_EXE";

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

/// 预热 SAC + 能力自检：`--pet-check` 应打印能力声明行后立刻退出。Windows
/// SAC 对本地新编译 exe 的拦截是瞬时的（重试即放行）——连试 3 次，全败 =
/// 环境问题，诚实跳过（预检兼容性本身有单测，不在这里重复钉）。
fn warm_and_check(exe: &Path) -> bool {
    for attempt in 1..=3 {
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--pet-check");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        match cmd.output() {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                if stdout
                    .lines()
                    .any(|l| l.trim().starts_with("desktop-pet caps managed=1"))
                {
                    return true;
                }
                eprintln!(
                    "warm_and_check 第 {attempt} 次：无能力声明（stdout={:?} stderr={:?}）",
                    stdout.trim(),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Err(e) => eprintln!("warm_and_check 第 {attempt} 次：拉起失败：{e}"),
        }
        std::thread::sleep(Duration::from_millis(800));
    }
    false
}

/// 执行体已退出（进程不再映射 exe → 文件可删）。运行中的映像没有
/// FILE_SHARE_DELETE，删除必撞 sharing violation——删除成功/文件已消失 =
/// 全部 pet 进程已退。
fn exe_unlocked(exe: &Path) -> bool {
    match std::fs::remove_file(exe) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(_) => false,
    }
}

/// 失败现场：壳日志尾部 + status 关键字段 + 执行体 stderr（每次拉起截断）。
/// 拉起即退类失败的根因通常只在 stderr。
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
    if let Ok(err) = std::fs::read_to_string("C:\\desktoppet-it-data\\executor.err.log") {
        let tail: Vec<&str> = err.lines().rev().take(20).collect();
        for line in tail.iter().rev() {
            eprintln!("[executor.err] {line}");
        }
    }
}

/// 兜底清场：测试 panic/失败时也要停掉监督租约，不让桌宠在桌面上滞留。
/// 残留 pet 会由其自身首连看门狗（15s）自退，这里只保证壳侧停机。
struct LiveGuard {
    dll_path: PathBuf,
    finished: bool,
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        unsafe { std::env::remove_var(EXE_OVERRIDE_ENV) };
        if self.finished {
            return;
        }
        if let Some(dll) = PluginDll::try_load(&self.dll_path) {
            dll.np_stop();
            dll.np_shutdown();
        }
    }
}

#[test]
fn live_launch_without_hub_fails_honestly() {
    if !live_enabled() {
        // 诚实跳过：活体测试需要显式点名（会真弹桌宠窗口）。
        return;
    }

    let Some(exe_src) = host_exe() else {
        eprintln!(
            "SKIP live_launch_without_hub_fails_honestly：主仓 nemesisbot.exe 未构建（target/{{debug,release}}）"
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
    // 进 plugins/ 子目录（候选序 exe 旁 plugins/）。
    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("创建私有 plugins 目录");
    std::fs::copy(&dll_src, plugins_dir.join("plugin_desktoppet.dll"))
        .expect("拷贝插件 dll（壳 + 桌宠 UI 单 dll）进私有 plugins/");

    // 测试宿主的插件数据目录（executor.err.log 落点）——宿主不创建，壳
    // File::create 失败会把执行体 stderr 丢掉，失败现场就只剩 exit code。
    let data_dir = std::path::Path::new("C:\\desktoppet-it-data");
    let _ = std::fs::create_dir_all(data_dir);

    if !warm_and_check(&exe_path) {
        eprintln!(
            "SKIP live_launch_without_hub_fails_honestly：执行体 --pet-check 三次未给出能力声明（SAC/陈旧 exe）"
        );
        return;
    }

    unsafe { std::env::set_var(EXE_OVERRIDE_ENV, &exe_path) };

    let dll = PluginDll::load(&dll_path);
    let mut guard = LiveGuard {
        dll_path: dll_path.clone(),
        finished: false,
    };

    assert_eq!(dll.np_init(&common::test_host()), 0);
    assert_eq!(dll.np_start(), 0, "监督器启动");

    // —— 全链零：装载 ≠ 拉起（待机初态契约）。测试宿主没给自有配置目录 →
    // 壳配置缺席 → auto_start 缺省 false → 进 Standby，不探测不拉起。 ——
    let ok0 = wait_until(Duration::from_secs(3), Duration::from_millis(200), || {
        phase_of(&dll) == "standby"
    });
    assert!(ok0, "np_start 后应进 standby（当前 {}）", phase_of(&dll));
    let st0 = status_json(&dll);
    assert_eq!(st0["auto_start"], false, "无配置目录 = 缺省不自动拉起");
    assert_eq!(st0["pid"], serde_json::Value::Null, "待机期无桌宠进程");

    // —— 全链一：面板唤出（launch）→ 反连枢纽缺席的诚实失败。 ——
    // launch 工具会等确定结局（至多 tool_start_wait=15s）：本场景握手必超时
    // （~10s）记账失败 #1，deadline 到时回「已受理」+ last_error。
    let launch_res: serde_json::Value =
        serde_json::from_str(&dll.tool_execute("launch", "null", r#"{"source":"ui-direct"}"#))
            .expect("launch 结果 JSON");
    if launch_res["is_error"] == true {
        let msg = launch_res["content"].as_str().unwrap_or_default();
        if msg.contains("可交互") {
            eprintln!(
                "SKIP live_launch_without_hub_fails_honestly：会话不可交互（phase=unavailable）"
            );
            dll.np_stop();
            dll.np_shutdown();
            guard.finished = true;
            return;
        }
        dump_live_failure(&dll, "全链一：launch 被拒");
        panic!("launch 不应被拒（反连缺席场景预期是受理后退避）：{msg}");
    }

    // 记账失败必须落在状态上：consecutive_failures ≥ 1 + last_error 含
    // 「没有上线」+ 阶段 ∈ {backoff, gave_up}（时序决定落在哪一档）。
    let ok1 = wait_until(Duration::from_secs(20), Duration::from_millis(300), || {
        status_json(&dll)["consecutive_failures"]
            .as_u64()
            .unwrap_or(0)
            >= 1
    });
    if !ok1 {
        dump_live_failure(&dll, "全链一：失败未记账");
    }
    assert!(ok1, "20s 内应见到第一次拉起失败记账");
    let st1 = status_json(&dll);
    let last_error = st1["last_error"].as_str().unwrap_or_default().to_string();
    assert!(
        last_error.contains("没有上线"),
        "last_error 应含「没有上线」：{last_error}"
    );
    let phase1 = phase_of(&dll);
    assert!(
        phase1 == "backoff" || phase1 == "gave_up",
        "失败后应处退避/熔断（当前 {phase1}，last_error={last_error}）"
    );

    // —— 全链二：np_stop 停机（不再自动重拉）→ stopped。 ——
    assert_eq!(dll.np_stop(), 0);
    assert!(
        wait_until(Duration::from_secs(5), Duration::from_millis(200), || {
            phase_of(&dll) == "stopped"
        }),
        "np_stop 后应进 stopped（当前 {}）",
        phase_of(&dll)
    );
    assert_eq!(dll.np_shutdown(), 0);

    // —— 全链三：执行体自退（首连看门狗 15s；可能有一只在停机前刚拉起的
    // 重试，同样自退）——等 exe 文件解锁（≤30s 盖住两只的看门狗窗口）。 ——
    let exited = wait_until(Duration::from_secs(30), Duration::from_millis(500), || {
        exe_unlocked(&exe_path)
    });
    if !exited {
        eprintln!(
            "残留桌宠进程可能在场（exe 仍被映射）：{}——请按核验过的 PID 清理",
            exe_path.display()
        );
        dump_live_failure(&dll, "全链三：执行体未自退");
    }
    assert!(
        exited,
        "30s 内执行体应自退（首连看门狗 15s × 至多两只在途）"
    );

    guard.finished = true;
}
