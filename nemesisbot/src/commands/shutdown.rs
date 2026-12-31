//! Shutdown command - graceful shutdown of a running gateway.
//!
//! POSTs `{"cmd":"shutdown"}` to the gateway's internal endpoint
//! (`/api/internal`), which drives the same graceful-shutdown path as
//! Ctrl+C. Target port = gateway state file（`real_port` 唯一真相源,
//! BUG-20261231-009）——config 端口臂整臂移除（端口走查换口后 config 口 =
//! 错误目标）；state 缺席/不健康 = 诚实报错不发送。auth token 从
//! config.json 读取。

use crate::common;
use anyhow::Result;

pub fn run(local: bool) -> Result<()> {
    let home = common::resolve_home(local);

    println!("Sending shutdown signal...");

    // (BUG-20261114-025 根修) 旧 PID 臂（读 `{home}/gateway.pid` → Windows
    // `taskkill /PID`（无 /F）/ Unix SIGTERM）整臂移除。移除依据：
    // 1) 死臂：全仓库没有任何代码写 gateway.pid（读侧仅本文件，旧模块头注释
    //    「gateway 启动写 PID」与事实相反）——臂在真实部署里从未执行过；
    // 2) 唯一激活形态是假成功（隔离 home + 手放 PID 文件实测复现）：
    //    `taskkill` 无 /F 只向目标进程顶层窗口投递 WM_CLOSE 即返回 success，
    //    而 gateway 唯一顶层窗口是托盘 winit 隐藏窗口——winit 拦截 WM_CLOSE
    //    只发 CloseRequested 事件，systray 事件循环没有该处理臂 → 事件被
    //    忽略、窗口不销毁、进程不停。命令却打印「Shutdown signal sent」并
    //    删除 PID 文件（湮灭现场），gateway 继续运行；
    // 3) Unix 臂 SIGTERM 全仓无 handler（只有 tokio ctrl_c = SIGINT）→
    //    默认动作 = 进程立即终止（硬杀），与命令「优雅停机」语义不符。
    // 优雅停机的唯一真相源 = 下方 HTTP `/api/internal` 臂（与 Ctrl+C 同源，
    // 实测隔离 gateway 优雅退出）。

    // (, quality-hardening goal 冲刺) legacy 无消费方：全仓库没有
    // 任何代码读取 shutdown.signal 文件（PID 臂与 HTTP 臂是仅有的两条活路径）。
    // 仅为外部脚本兼容保留写入；成功走 HTTP 后仍会清理。
    let signal_path = home.join("shutdown.signal");
    std::fs::write(&signal_path, chrono::Local::now().to_rfc3339())?;
    println!("  Shutdown signal file written: {}", signal_path.display());

    // (, quality-hardening goal 冲刺) Method 3 重写：旧实现打
    // `/api/shutdown` —— 该路由在 nemesis-web 从未注册，必 404，是一条死臂。
    // 现在打既有内部控制端点 `POST /api/internal` body {"cmd":"shutdown"}
    // （gateway 经 InternalCommand mpsc 走 Ctrl+C 同源的优雅停机），鉴权用
    // config.json 的 channels.web.auth_token（未配置则不发 header——服务端
    // 空 token 可过的既有约定不变）。

    // BUG-20261231-009：停机目标只认 gateway state file（real_port 唯一
    // 真相源）。config 端口被占走查换口后 config 口 = 无关进程/他实例，
    // 停机 POST（含 X-Auth-Token）会打到错误目标（实测双 home 复现：homeA
    // 的 shutdown 杀掉 homeB 的网关、己方网关存活且打印成功）；且自家网关
    // 已停（优雅退出删 state）+ 他实例占 config 口时同样误杀——「config 口
    // = 网关位置」前提已被端口走查结构性打破，config 臂整臂移除（estop/
    // dashboard/selfupdate/vm/ziwei 全家族同源 state file，无一回落
    // config）。state 缺席/损坏/web_port 越域/健康预检失败 = 诚实报错不
    // 发送。token 仍取 config.json（凭据真相源不变）。
    let token = nemesis_utils::fsutil::read_config_string(common::config_path(&home))
        .ok()
        .and_then(|data| serde_json::from_str::<serde_json::Value>(&data).ok())
        .and_then(|cfg| {
            cfg.pointer("/channels/web/auth_token")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    let state_path = nemesis_path::resolve_gateway_state_path_in_workspace(
        &crate::common::workspace_path(&home),
    );
    match crate::commands::dashboard::read_gateway_state_or_err(&state_path) {
        Ok(info) if info.web_port > 0 && info.web_port <= 65535 => {
            // health 预检：凭据头只发给健康网关端点，state 陈旧（网关已死
            // /换口重启）不盲发。
            if health_probe_sync(&info.web_host, info.web_port as u16) {
                match post_internal_shutdown(info.web_port as u16, &token) {
                    Ok(200) => {
                        println!("  Shutdown requested via HTTP API (/api/internal).");
                        let _ = nemesis_utils::fsutil::remove_file_resilient(&signal_path);
                        return Ok(());
                    }
                    Ok(401) => {
                        println!("  Gateway rejected shutdown (HTTP 401): auth_token mismatch.");
                    }
                    Ok(status) => {
                        println!("  Gateway responded with status: {}", status);
                    }
                    Err(err) => {
                        println!(
                            "  Gateway HTTP API not reachable at port {}: {}",
                            info.web_port, err
                        );
                    }
                }
            } else {
                println!(
                    "  State file port {}:{} health check failed (gateway stopped or port stale), not sending shutdown.",
                    info.web_host, info.web_port
                );
            }
        }
        Ok(_) => {
            println!(
                "  Gateway state file has no usable web_port (placeholder or corrupt), not sending shutdown."
            );
        }
        Err(reason) => {
            println!(
                "  No usable gateway state ({reason}); cannot locate gateway, not sending shutdown."
            );
        }
    }

    println!();
    println!("  Could not reach a running gateway.");
    println!("  The gateway will complete in-progress operations before stopping.");
    println!("  Make sure the gateway is running: nemesisbot gateway");
    Ok(())
}

/// BUG-20261231-009：state file 端口健康预检（estop `check_health` 同款
/// 语义的 sync 形态——`run()` 签名同步，线程结构镜像
/// [`post_internal_shutdown`]：独立线程 + 私有 runtime）。GET
/// `/api/health` 3s 超时，2xx = 健康；任何失败（transport/非 2xx/panicked）
/// = 不健康（调用方回落 config 臂）。
fn health_probe_sync(host: &str, port: u16) -> bool {
    let url = format!("http://{host}:{port}/api/health");
    let handle = std::thread::spawn(move || -> Option<bool> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .ok()?;
        rt.block_on(async move {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(3))
                .build()
                .ok()?;
            let resp = client.get(&url).send().await.ok()?;
            Some(resp.status().is_success())
        })
    });
    handle.join().ok().flatten().unwrap_or(false)
}

/// Fire-and-forget POST `{ "cmd": "shutdown" }` to `/api/internal`.
///
/// Returns `Ok(http_status)` on a completed round-trip (the CLI inspects
/// success/non-success), `Err(message)` for transport failure.
///
/// (/ 同类横向, quality-hardening goal 冲刺；机制勘误
/// 见,) 为什么是「独立线程 + 私有 runtime + 【异步】client」
/// 而不是 `reqwest::blocking`：本命令以同步签名被 main.rs 的 async
/// `run_command` 直接调用（本批次不允许改 main.rs 把它 await 化），而
/// `run_command` 运行在 multi-thread runtime 的 block_on 上下文里。
/// `reqwest::blocking::Client` 在该上下文的问题分两层：
///   1. debug 构建：new() 内部 wait::enter() 的嵌套-runtime 守卫（reqwest
///      0.12.28 src/blocking/wait.rs，**带 `#[cfg(debug_assertions)]`**）会让
///      守卫 shell runtime 在 async 上下文内建+弃 → tokio panic「Cannot drop
///      a runtime in a context where blocking is not allowed」（#27 实证）。
///   2. release 构建：守卫被编译掉、不 panic——但 new()/drop 会 park/join
///      一个 worker 线程，满载下可把 multi-thread runtime 饿死（同样不可用，
///      只是死法不同）。
///      这里把整段 HTTP 调用搬到一条全新 OS 线程上执行：新线程没有任何 ambient
///      runtime context，私有 runtime 的创建与销毁都合法；且全程使用异步 client，
///      两种 profile 下都安全。
///      探针测试见 shutdown/tests.rs（红对照按 profile 断言）。
fn post_internal_shutdown(port: u16, token: &str) -> Result<u16, String> {
    let url = format!("http://127.0.0.1:{}/api/internal", port);
    let token = token.to_string();

    // 手工设 Content-Type/body，不依赖 reqwest 的.json() 序列化路径，
    // 保持显式可控的请求形状。
    let body = serde_json::to_vec(&serde_json::json!({ "cmd": "shutdown" }))
        .map_err(|e| format!("serialize body: {e}"))?;

    let handle = std::thread::Builder::new()
        .name("shutdown-http".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .map_err(|e| format!("runtime: {e}"))?;
            rt.block_on(async move {
                let client = reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(5))
                    // BUG-20261115-045：X-Auth-Token 凭据面不跟随跨主机重定向
                    // （reqwest 默认只剥标准四头）——同源跟随 + 跨源终止。
                    .redirect(nemesis_utils::http_redirect::no_cross_host_redirect_policy())
                    .build()
                    .map_err(|e| format!("http client: {e}"))?;
                let mut req = client
                    .post(&url)
                    .header("Content-Type", "application/json")
                    .body(body);
                // 未配置 token（空）→ 不发 header；服务端对空 auth_token 放行。
                if !token.is_empty() {
                    req = req.header("X-Auth-Token", token);
                }
                let resp = req.send().await.map_err(|e| format!("send: {e}"))?;
                Ok::<u16, String>(resp.status().as_u16())
            })
        })
        .map_err(|e| format!("spawn thread: {e}"))?;

    match handle.join() {
        Ok(result) => result,
        Err(_) => Err("http worker panicked".to_string()),
    }
}

#[cfg(test)]
mod tests;
