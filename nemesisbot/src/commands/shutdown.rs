//! Shutdown command - graceful shutdown of a running gateway.
//!
//! POSTs `{"cmd":"shutdown"}` to the gateway's internal endpoint
//! (`/api/internal`), which drives the same graceful-shutdown path as
//! Ctrl+C. The gateway's web port and auth token are read from the
//! local `config.json`.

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
    if let Ok(data) = nemesis_utils::fsutil::read_config_string(common::config_path(&home))
        && let Ok(cfg) = serde_json::from_str::<serde_json::Value>(&data)
    {
        let token = cfg
            .pointer("/channels/web/auth_token")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        match resolve_shutdown_port(&cfg) {
            Ok(port) => match post_internal_shutdown(port, &token) {
                Ok(200) => {
                    println!("  Shutdown requested via HTTP API (/api/internal).");
                    let _ = nemesis_utils::fsutil::remove_file_resilient(&signal_path);
                    return Ok(());
                }
                Ok(401) => {
                    // Token 配置不一致：gateway 的 web.auth_token 与本地 config
                    // 不匹配。如实提示，与原实现一致地继续走收尾提示。
                    println!("  Gateway rejected shutdown (HTTP 401): auth_token mismatch.");
                }
                Ok(status) => {
                    println!("  Gateway responded with status: {}", status);
                }
                Err(err) => {
                    println!("  Gateway HTTP API not reachable at port {}: {}", port, err);
                }
            },
            // (BUG-20261122-009) 越域/非法 = 诚实跳过 HTTP 臂：gateway 同配置
            // 根本起不来（装配侧同字段 loud 拒绝），打任何端口都无意义。
            Err(reason) => {
                println!("  HTTP shutdown arm skipped: {reason}");
            }
        }
    }

    println!();
    println!("  Could not reach a running gateway.");
    println!("  The gateway will complete in-progress operations before stopping.");
    println!("  Make sure the gateway is running: nemesisbot gateway");
    Ok(())
}

/// config → 停机目标端口（真相源 [`nemesis_config::config_port_to_u16`]）。
///
/// (BUG-20261122-009) 旧形态 `as_u64().unwrap_or(8080)` + 裸 `port as u16`
/// 是裸截断——config `channels.web.port: 70000` 静默回绕成 4464，POST
/// /api/internal（含 X-Auth-Token 凭据头）打到回绕端口的无关本机服务。
/// gateway 装配侧同字段早走 `config_port_to_u16` loud 拒绝
///（commands/gateway/web_init.rs channels.web.port），本命令是该家族
/// 横扫漏网站点（port_normalization_tests 钦定纪律）。语义：
/// - 缺键 / null = 默认 8080（既有约定不变）；
/// - 整数 / 字符串整数 = 归一（字符串形态与 gateway typed 侧
///   `deserialize_flexible_i64` 兼容历史 CLI 写入的口径一致——raw 读侧
///   若拒字符串会制造「gateway 跑着、shutdown 拒发」的口径分裂）；
/// - 其余（负数 / 越域 / 非整数形态）= Err 诚实拒绝走 HTTP 臂；
/// - env overlay 钉住的端口（`NEMESISBOT_CHANNELS_WEB_PORT`，BUG-20261206-085）
///   最优先——gateway 按 env 端口监听时读 raw 文件端口，会把停机请求（含
///   X-Auth-Token）打到文件端口上的无关本机服务；同走 `config_port_to_u16`
///   值域闸，不可解析 = 不钉（与 io.rs overlay 一致，沿用文件值）。
fn resolve_shutdown_port(cfg: &serde_json::Value) -> Result<u16, String> {
    if let Some(port_i) = nemesis_config::env_web_port() {
        return nemesis_config::config_port_to_u16(port_i, "channels.web.port")
            .map_err(|e| e.to_string());
    }
    let raw = cfg
        .get("channels")
        .and_then(|c| c.get("web"))
        .and_then(|w| w.get("port"));
    let value = match raw {
        None | Some(serde_json::Value::Null) => return Ok(8080),
        Some(v) => v,
    };
    let Some(port_i) = value
        .as_i64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
    else {
        return Err(format!(
            "channels.web.port 值非法（{value}），gateway 同配置也无法启动"
        ));
    };
    nemesis_config::config_port_to_u16(port_i, "channels.web.port").map_err(|e| e.to_string())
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
