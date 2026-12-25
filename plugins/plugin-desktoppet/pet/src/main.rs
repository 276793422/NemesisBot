//! 方块桌宠 —— 零贴图，方块、颜色、动画全部由代码生成。
//! 带 --console 参数时运行为控制台进程；--mcp/--no-mcp 控制 MCP Server。
//!
//! 2026-12-21 进程形态重构（工序 4 退役清理）：托管拉起与能力预检由
//! nemesisbot 宿主承载（壳拉 `nemesisbot.exe` 完整 pet 形态；`--pet-check`
//! 预解析臂在 nemesisbot 侧）——本 exe 的 --managed / --check 进程模式随之
//! 退役删除。对话框不是进程模式：它是桌宠事件循环上的第二个窗口
//! （chatwin.rs），两种形态都由双击/菜单呼出。
//!
//! 崩溃兜底：桌宠进程 panic / 事件循环异常退出时自动重启（60 秒窗口内最多
//! 2 次，防崩溃循环）；正常退出（quit）不重启。崩溃现场见 pet.log。

/// 桌宠宿主：异常退出时自动重启自身。返回正常退出后的清理。
fn run_pet_guarded(args: &[String]) {
    desktop_pet::log::init();
    let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_pet_args(args);
    }))
    .is_err();
    if !crashed {
        // 正常退出：清崩溃计数，下次崩溃重新计数
        let _ = std::fs::remove_file(std::env::temp_dir().join("desktop-pet.crash"));
        return;
    }
    // 60 秒窗口内连续崩溃计数（>2 不再重启，防崩溃循环刷屏）
    let flag = std::env::temp_dir().join("desktop-pet.crash");
    let mut count: u32 = std::fs::read_to_string(&flag)
        .ok()
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0);
    let stale = std::fs::metadata(&flag)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|d| d.as_secs() > 60)
        .unwrap_or(true);
    if stale {
        count = 0;
    }
    count += 1;
    let _ = std::fs::write(&flag, count.to_string());
    if count > 2 {
        desktop_pet::log::error("连续崩溃超过 2 次（60 秒内），放弃自动重启");
        return;
    }
    desktop_pet::log::error("异常退出，3 秒后自动重启");
    std::thread::sleep(std::time::Duration::from_secs(3));
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return,
    };
    let mut cmd = std::process::Command::new(exe);
    cmd.args(args);
    let _ = cmd.spawn();
}

/// 按命令行参数分发桌宠启动形态（供崩溃兜底重入）
fn run_pet_args(args: &[String]) {
    let mut it = args.iter();
    match it.next().map(|s| s.as_str()).unwrap_or_default() {
        "--mcp" => {
            let addr = it.next().cloned().unwrap_or_else(|| "0.0.0.0:8808".into());
            desktop_pet::run_standalone(Some(addr));
        }
        "--no-mcp" => desktop_pet::run_standalone(Some("off".into())),
        _ => desktop_pet::run_standalone(None),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let first = args.first().map(|s| s.as_str()).unwrap_or_default();
    match first {
        "--console" => {
            desktop_pet::console::run_client(args.get(1).cloned().unwrap_or_default());
        }
        _ => run_pet_guarded(&args),
    }
}
