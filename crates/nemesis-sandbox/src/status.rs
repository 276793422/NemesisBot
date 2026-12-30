//! Service state detection via `sc.exe query` (.0 scaffolding — direct SCM
//! API via the `windows` crate is a cleanup option).

use nemesis_utils::child_decode::decode_child_output;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    Running,
    /// Installed but not running (stopped / paused / start-pending).
    Stopped,
    /// Service not installed.
    NotFound,
}

/// Query a Windows service's state by name (e.g. "SbieSvc", "SbieDrv").
pub fn service_state(name: &str) -> ServiceState {
    let mut c = std::process::Command::new("sc");
    c.arg("query").arg(name);
    crate::suppress_console(&mut c);
    let out = match c.output() {
        Ok(o) => o,
        Err(_) => return ServiceState::NotFound,
    };
    classify_sc_query(
        out.status.code(),
        // BUG-20261231-006：sc.exe 管道输出走 OEM 码页，正确 GBK 解码吸收
        // 双字节对内字节，防 RUNNING 关键词被对内字节伪造。
        &decode_child_output(&out.stdout),
        &decode_child_output(&out.stderr),
    )
}

/// sc.exe 结果分类（BUG-20261105-038 抽纯函数——真实 sc spawn 没法在测试里
/// 注入输出）。服务不存在的权威信号是**退出码** 1060
/// （ERROR_SERVICE_DOES_NOT_EXIST，sc.exe 透传 Win32 错误码）——旧实现查
/// `combined.contains("1060")` stdout/stderr 子串，而正常查询输出含
/// `PID : 1060` 形态的行（PID 数字撞串，运行中的机器任何时刻都有 ~0.1%
/// 概率命中）→ 已注册服务（哪怕 RUNNING）被误判 NotFound：`engine_owned`
/// 所有权闸把「外国 Sandboxie 已注册」当「名字空闲」放行 install 覆盖，
/// `wait_for_installed` 对我们刚装好的服务轮询到超时假报失败。RUNNING 仍
/// 按 stdout 文本判（STATE 行值关键词不随 locale 本地化；退出码 0 只代表
/// 服务在册，不代表在跑）。
fn classify_sc_query(exit_code: Option<i32>, stdout: &str, stderr: &str) -> ServiceState {
    if exit_code == Some(1060) {
        return ServiceState::NotFound;
    }
    let combined = format!("{stdout}\n{stderr}");
    if combined.contains("RUNNING") {
        ServiceState::Running
    } else {
        ServiceState::Stopped
    }
}

/// Return a service's registered binary path (`BINARY_PATH_NAME` from
/// `sc qc <name>`), with surrounding quotes stripped. `None` if the service
/// doesn't exist or the line can't be parsed. Used to decide whether a running
/// service (e.g. SbieSvc) is OURS — i.e. its binary lives under our runtime dir
/// — vs a system / someone-else's Sandboxie, so we stop only our own on exit.
pub fn service_binary_path(name: &str) -> Option<String> {
    let mut c = std::process::Command::new("sc");
    c.arg("qc").arg(name);
    crate::suppress_console(&mut c);
    let out = c.output().ok()?;
    if !out.status.success() {
        return None;
    }
    // BUG-20261231-006：BINARY_PATH_NAME 值是安装路径——CJK 用户名机器上
    // 路径含非 ASCII，lossy 会打成 U+FFFD 使 engine_owned 所有权比对恒假。
    let text = decode_child_output(&out.stdout);
    for line in text.lines() {
        if let Some(idx) = line.find("BINARY_PATH_NAME") {
            // e.g. ` BINARY_PATH_NAME: "C:\...\SbieSvc.exe"`
            let after = &line[idx + "BINARY_PATH_NAME".len()..];
            let path = after.trim_start_matches([' ', ':', '\t']).trim();
            return Some(path.trim_matches('"').to_string());
        }
    }
    None
}

/// True if no FOREIGN Sandboxie is registered — i.e. every registered
/// `SbieDrv` / `SbieSvc` either isn't registered (name free) or has its binary
/// under our runtime dir. **False if any registered one is NOT ours** (a system
/// / someone-else's Sandboxie owns the name → we must not touch it, and can't
/// install ours over the name conflict). Use this as the ownership gate before
/// touching (stop/start/reuse/install) the engine.
pub fn engine_owned(paths: &crate::SandboxPaths) -> bool {
    let runtime = paths.runtime_dir.to_string_lossy().to_lowercase();
    engine_owned_with_states(
        &runtime,
        &[
            (crate::DRIVER_SERVICE, service_state(crate::DRIVER_SERVICE)),
            (
                crate::USERMODE_SERVICE,
                service_state(crate::USERMODE_SERVICE),
            ),
        ],
    )
}

/// 判定已注册服务的二进制路径是否落在本方 runtime 目录下（component 前缀，
/// 两侧 lowercased 保 Windows 大小写不敏感语义）。
///
/// BUG-20261126-125：此前是 `binary.to_lowercase().contains(runtime)` 字符串
/// 子串判定——`...\sandboxie\runtime` 是 `...\sandboxie\runtime.bak\SbieSvc.exe`
/// 的前缀子串，runtime 的**兄弟目录**（备份/副本形态的旧注册）会被误判为本方
/// 引擎：归属门（拒装外国 Sandboxie / 退出只停自己的服务）对这一形态失守。
/// `Path::starts_with` 按 component 比较，`runtime` ≠ `runtime.bak` 兄弟名
/// 不匹配。纯函数（无 sc spawn），跨平台可测（测试用 `/` 分隔形态，两平台
/// Path 解析同构）。
fn binary_in_runtime(binary: &str, runtime: &str) -> bool {
    Path::new(binary.to_lowercase().as_str())
        .starts_with(Path::new(runtime.to_lowercase().as_str()))
}

/// [`engine_owned`] 的预计算变体：调用方（如 web handler 的 overview）已经
/// 为 `sbiesvc_running` / `driver_installed` 探测查过 service state 时复用
/// 同一批结果，避免重复 spawn `sc query`（每个 ~160ms，挂载路径去重）。
/// 仍会按需 spawn `sc qc` 查 binary path（注册中的服务才查）。
pub fn engine_owned_with_states(runtime: &str, states: &[(&str, ServiceState)]) -> bool {
    for (name, state) in states {
        if matches!(state, ServiceState::NotFound) {
            continue; // not registered — name free, fine
        }
        // registered — must be ours (binary under our runtime dir)
        let ours = service_binary_path(name)
            .map(|b| binary_in_runtime(&b, runtime))
            .unwrap_or(false);
        if !ours {
            return false; // registered but not ours → foreign Sandboxie
        }
    }
    true
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cov_tests;

// Wave6B 覆盖率收尾：见 cov_wave6b_tests.rs 头注释。
#[cfg(test)]
mod cov_wave6b_tests;
