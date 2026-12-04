//! 同工作区 gateway 单实例闸（BUG-20261126-123）。
//!
//! 背景：web server bind 失败走查 49000~50000 带内换口（幽灵占用/TIME_WAIT
//! 恢复），副作用是第二个 gateway 进程对同一工作区**静默双开**：两份
//! autopilot cron 同步挂载 → 同 tick 双建单；双通道实例轮询同一外部 token
//! （Telegram getUpdates 409 冲突风暴）；estop/AutoAccept/预算保险丝等单
//! 实例语义全部分裂。此前除端口冲突外无任何双开防护。
//!
//! 机制：工作区根 `.gateway.lock`——`create_new` 抢建 + 写持有者 **pid +
//! 进程创建时刻**（Windows FILETIME / Linux /proc starttime）+ 打开句柄
//! 存活到进程退出。判活 = pid 探测 **且** 创建时刻与锁内记录同源匹配——
//! Windows pid 激进复用（实测：杀旧 gateway 后 2 秒内同 pid 被无关新进程
//! 顶上），pid-only 判活会在「杀旧→重启」最高频路径上误判活，创建时刻
//! 失配即判死强抢。先例：eval 沙盒锁（commands/eval.rs `.eval_lock`）+
//! selfupdate wait-pid。
//!
//! 取锁范围：仅 `gateway::run`（全量实例）。**不取锁**：
//! - headless `run` / `acp` / 各 CLI 命令——CLI+gateway 同工作区是受支持
//!   并发（共享文件写面全部「fresh-load + 原子写」纪律；board 走 SQLite
//!   busy_timeout）；
//! - `--relay` / `--quic-relay` 纯中继——不占工作区状态。
//!
//! 边界注记（诚实声明）：
//! - `OpenProcess` 失败分型：`ERROR_ACCESS_DENIED`（他账户进程存在）→
//!   **保守判活**（误拒可恢复，优于误放行静默双开）；其余（pid 不存在）
//!   → 判死（陈锁强抢依赖此分支）；
//! - 创建时刻取不到（探测能力缺失）→ 退化 pid-only 语义（复用风险回到
//!   误拒侧，删锁可恢复）；
//! - 跨主机/跨 WSL 命名空间共享同一工作区目录时 pid 无跨域语义，锁不承诺
//!   该形态（现实部署各实例独立 home）。

use std::io::Write as _;
use std::path::{Path, PathBuf};

/// 持有期 = gateway 进程生命周期；Drop 先闭句柄再擦锁文件（正常退场路径；
/// 崩溃/kill 路径不走 Drop，由 OS 收回句柄 + 下次启动 pid+创建时刻判活
/// 强抢兜底）。
#[derive(Debug)]
pub struct GatewayLock {
    path: PathBuf,
    /// `Option` 仅为 Drop 内先闭句柄再删文件的顺序服务（Windows std 打开
    /// 无 FILE_SHARE_DELETE，句柄开着删自己的文件 = SHARING_VIOLATION）。
    _file: Option<std::fs::File>,
}

impl Drop for GatewayLock {
    fn drop(&mut self) {
        drop(self._file.take());
        let _ = nemesis_utils::fsutil::remove_file_resilient(&self.path);
    }
}

/// 锁内持有者信息（pid + 可选创建时刻戳）。
#[derive(Debug, Clone, Copy)]
struct Holder {
    pid: u32,
    stamp: Option<u64>,
}

/// 抢占同工作区 gateway 单实例锁。冲突 = `Err`（loud 拒绝启动）；陈锁
/// （持有者已死，含 pid 复用创建时刻失配）= 警告 + 强抢。
pub fn acquire_workspace_lock(workspace: &Path) -> Result<GatewayLock, String> {
    let path = workspace.join(".gateway.lock");
    std::fs::create_dir_all(workspace)
        .map_err(|e| format!("create workspace dir {}: {e}", workspace.display()))?;
    let stamp = current_process_start_stamp();
    let content = format!(
        "pid={}\nproc_created={}\nstarted={}\n",
        std::process::id(),
        stamp.map(|s| s.to_string()).unwrap_or_default(),
        chrono::Local::now().to_rfc3339()
    );

    // 两轮：首轮 create_new；撞陈锁（持有者已死）→ 强抢后次轮重试。
    for _attempt in 0..2 {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                let _ = f.write_all(content.as_bytes());
                // Unix：unlink 不受句柄阻拦——两进程同时强抢同一陈锁时，后到
                // 者会 unlink 掉先到者刚建的文件再建自己的，先到者句柄指向
                // 孤儿 inode 而不自知（双双持锁）。复核「路径现存 inode ==
                // 我刚建的 inode」，失配 = 被换 → 重试（句柄随迭代作用域
                // 关闭；次轮对现存文件按持有者判活走冲突或强抢分支）。
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    let ours = f.metadata().ok().map(|m| m.ino());
                    let at_path = std::fs::metadata(&path).ok().map(|m| m.ino());
                    if ours.is_some() && at_path != ours {
                        continue;
                    }
                }
                return Ok(GatewayLock {
                    path,
                    _file: Some(f),
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let holder = parse_holder(&std::fs::read_to_string(&path).unwrap_or_default());
                match holder {
                    Some(h) if holder_alive(h) => {
                        return Err(format!(
                            "另一个 gateway 实例正在此工作区运行（pid {}，锁 {}）。\
                             多实例部署请用各自独立目录（--local）；若确认该 pid 并非 \
                             gateway 或探测误判，删除锁文件后重试",
                            h.pid,
                            path.display()
                        ));
                    }
                    Some(h) => {
                        // 陈锁：持有者已死（上次异常终止 Drop 未走，或 pid 被
                        // 复用且创建时刻失配）。警告 + 强抢。logger 此时尚未
                        // 初始化（gateway::run 最早段先于 tracing 装配），沿
                        // eval 先例走 eprintln。
                        // 删除前复核：parse 与 remove 之间持有者可能已被并发
                        // 强抢者换新（Unix unlink 不受句柄阻拦）——盲目删会
                        // 干掉他人刚抢到的活锁 → 双持锁静默双开（Windows 侧
                        // 活锁句柄开天然免疫，此复核对 Windows 无行为变化）。
                        if stale_holder_still_current(&path, h) {
                            eprintln!(
                                "[gateway] WARN: 发现陈旧单实例锁（pid {} 已退出或已被 \
                                 复用）——上个 gateway 异常终止，抢占锁继续启动",
                                h.pid
                            );
                            let _ = nemesis_utils::fsutil::remove_file_resilient(&path);
                        }
                        continue;
                    }
                    None => {
                        return Err(format!(
                            "gateway 单实例锁 {} 存在但内容无法解析（可能正在被并发 \
                             创建或已损坏）；确认无其他 gateway 后手动删除该文件重试",
                            path.display()
                        ));
                    }
                }
            }
            Err(e) => {
                return Err(format!("create gateway lock {}: {e}", path.display()));
            }
        }
    }
    Err(format!(
        "gateway 单实例锁 {} 竞态未收敛（陈锁强抢两轮后仍冲突）；确认无其他 \
         gateway 后手动删除该文件重试",
        path.display()
    ))
}

/// 解析锁内容为持有者信息；无 `pid=` 行或 pid 非数字 = None（并发创建窗口
/// / 损坏文件，调用方 loud 拒绝）。
fn parse_holder(content: &str) -> Option<Holder> {
    let pid = content
        .lines()
        .find_map(|l| l.strip_prefix("pid="))
        .and_then(|v| v.trim().parse::<u32>().ok())?;
    let stamp = content
        .lines()
        .find_map(|l| l.strip_prefix("proc_created="))
        .and_then(|v| v.trim().parse::<u64>().ok());
    Some(Holder { pid, stamp })
}

/// 陈锁强抢前复核：文件现内容仍解析为同一持有者（pid + 创建时刻同）才允许
/// 删。parse 与 remove 之间持有者可能已被并发强抢者换新——盲目删会干掉他人
/// 刚抢到的活锁（双持锁静默双开）。文件消失或内容已变 → false（不删，回
/// 主循环按新内容判定）。
fn stale_holder_still_current(path: &Path, holder: Holder) -> bool {
    let reread = std::fs::read_to_string(path).unwrap_or_default();
    match parse_holder(&reread) {
        Some(h2) => h2.pid == holder.pid && h2.stamp == holder.stamp,
        None => false,
    }
}

/// 持有者判活：pid 探测存活 **且**（锁内记录了创建时刻时）本侧可读到的
/// 该 pid 进程创建时刻与记录同源匹配。时刻失配 = pid 已被复用 = 原持有者
/// 已死。锁内无时刻戳（探测能力缺失的旧写入）→ 退化 pid-only。
fn holder_alive(holder: Holder) -> bool {
    if !pid_alive(holder.pid) {
        return false;
    }
    match holder.stamp {
        None => true,
        Some(recorded) => match probe_process_start_stamp(holder.pid) {
            // 读不到（Linux 非 /proc 平台等）→ 无法核对，退 pid-only 语义。
            None => true,
            Some(actual) => actual == recorded,
        },
    }
}

/// 本进程创建时刻戳（Windows FILETIME 100ns / Linux /proc starttime ticks；
/// 其余平台 None = 退化 pid-only）。
pub(crate) fn current_process_start_stamp() -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        unsafe {
            let mut creation: FILETIME = std::mem::zeroed();
            let mut exit_t: FILETIME = std::mem::zeroed();
            let mut kernel: FILETIME = std::mem::zeroed();
            let mut user: FILETIME = std::mem::zeroed();
            let ok = GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit_t,
                &mut kernel,
                &mut user,
            );
            if ok == 0 {
                return None;
            }
            Some(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
        }
    }
    #[cfg(target_os = "linux")]
    {
        probe_process_start_stamp(std::process::id())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        None
    }
}

/// 任一 pid 的创建时刻戳（探测不到 = None）。
#[cfg(windows)]
fn probe_process_start_stamp(pid: u32) -> Option<u64> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut creation: FILETIME = std::mem::zeroed();
        let mut exit_t: FILETIME = std::mem::zeroed();
        let mut kernel: FILETIME = std::mem::zeroed();
        let mut user: FILETIME = std::mem::zeroed();
        let ok = GetProcessTimes(h, &mut creation, &mut exit_t, &mut kernel, &mut user);
        CloseHandle(h);
        if ok == 0 {
            return None;
        }
        Some(((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64)
    }
}

/// Linux：`/proc/<pid>/stat` 第 22 字段 starttime（comm 可含空格括号，以
/// 最后一个 `)` 切开；其后 `fields[0]`=state（第 3 字段），starttime =
/// 第 22 字段 = `fields[19]`）。
#[cfg(target_os = "linux")]
fn probe_process_start_stamp(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let rest = stat.rsplit_once(')')?.1;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    fields.get(19)?.parse().ok()
}

/// 非 Windows 非 Linux（如 macOS）：无 /proc、不引额外依赖 → None（退化
/// pid-only）。
#[cfg(not(any(windows, target_os = "linux")))]
fn probe_process_start_stamp(_pid: u32) -> Option<u64> {
    None
}

/// pid 存活探测（不含创建时刻核对——那在 [`holder_alive`]）。Windows 用
/// OpenProcess+GetExitCodeProcess（eval 先例）；非 Windows：外部 `kill -0`
/// （selfupdate.rs 先例，零新增依赖）。
#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, GetLastError, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            // 打不开：ERROR_ACCESS_DENIED = 在跑但权限不足（保守判活）；pid
            // 不存在等其余错误 = 判死。
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut exit: u32 = 0;
        let ok = GetExitCodeProcess(h, &mut exit);
        CloseHandle(h);
        if ok == 0 {
            return true;
        }
        exit == STILL_ACTIVE as u32
    }
}

/// Linux：`/proc/<pid>` 存在性直探——目录树默认世界可读，对他用户进程同样
/// 可见。不用 `kill -0`：它把「进程存在但无信号权限」（EPERM，他用户活
/// 进程）也报非零 → 一律判死会强抢他人活锁 → 静默双开（与 Windows 侧
/// ERROR_ACCESS_DENIED 保守判活同族分型，见 eval.rs pid_alive 同源注释；
/// 多人共用 Linux 主机是真实部署形态）。判活后创建时刻核对由
/// [`holder_alive`] 经 [`probe_process_start_stamp`]（/proc stat 世界可读）
/// 完成，stamp 网在活进程分支必然可达。
#[cfg(target_os = "linux")]
fn pid_alive(pid: u32) -> bool {
    std::fs::metadata(format!("/proc/{pid}")).is_ok()
}

/// 其余 Unix（macOS 等，无 /proc）：`ps -p` 存在性探测——kill -0 的 EPERM
/// 形态同上；ps 对他用户进程存在性仍成功且非空输出。spawn 失败保守判活
/// （误拒删锁可恢复，优于误放行双开）。
#[cfg(all(unix, not(target_os = "linux")))]
fn pid_alive(pid: u32) -> bool {
    match std::process::Command::new("ps")
        .arg("-p")
        .arg(pid.to_string())
        .output()
    {
        Ok(o) => o.status.success() && !String::from_utf8_lossy(&o.stdout).trim().is_empty(),
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests;
