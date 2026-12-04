//! gateway_lock 单元测试。

use super::*;
use std::fs;
use std::path::PathBuf;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "nemesisbot_gateway_lock_{}_{}_{}",
            tag,
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(&base).unwrap();
        TempDir(base)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = nemesis_utils::fsutil::remove_dir_all_resilient(&self.0);
    }
}

/// 绕过 acquire 直接构造持有者 pid/时刻戳为指定值的锁文件（测试现场注入）。
fn write_lock_with(ws: &Path, pid: u32, stamp: Option<u64>) {
    fs::write(
        ws.join(".gateway.lock"),
        format!(
            "pid={pid}\nproc_created={}\nstarted=2026-01-01T00:00:00Z\n",
            stamp.map(|s| s.to_string()).unwrap_or_default()
        ),
    )
    .unwrap();
}

/// 已退场子进程的 pid（wait 后必死）——陈锁强抢分支的确定性死 pid。
fn dead_pid() -> u32 {
    let mut child = if cfg!(windows) {
        std::process::Command::new("cmd")
            .args(["/C", "exit 0"])
            .spawn()
            .unwrap()
    } else {
        std::process::Command::new("sh")
            .arg("-c")
            .arg("exit 0")
            .spawn()
            .unwrap()
    };
    let pid = child.id();
    let _ = child.wait();
    pid
}

#[test]
fn acquire_then_release_then_reacquire() {
    let ws = TempDir::new("reacquire");
    let lock = acquire_workspace_lock(ws.path()).unwrap();
    drop(lock);
    let again = acquire_workspace_lock(ws.path()).unwrap();
    drop(again);
    assert!(!ws.path().join(".gateway.lock").exists());
}

#[test]
fn acquire_refuses_when_holder_alive() {
    let ws = TempDir::new("alive");
    // 本进程 pid + 本进程真实创建时刻戳 = 持有者在场的完整证据。
    write_lock_with(ws.path(), std::process::id(), current_process_start_stamp());
    let err = acquire_workspace_lock(ws.path()).unwrap_err();
    assert!(err.contains("另一个 gateway"), "err={err}");
    assert!(err.contains(&std::process::id().to_string()), "err={err}");
}

#[test]
fn stale_lock_takeover() {
    let ws = TempDir::new("stale");
    write_lock_with(ws.path(), dead_pid(), None);
    let lock = acquire_workspace_lock(ws.path()).unwrap();
    let content = fs::read_to_string(ws.path().join(".gateway.lock")).unwrap();
    assert!(
        content.contains(&format!("pid={}", std::process::id())),
        "content={content}"
    );
    drop(lock);
}

/// pid 复用形态：锁内 pid 是活进程（本进程）但创建时刻戳与记录失配 =
/// 原持有者已死（Windows pid 激进复用实测形态）→ 判死强抢而非误拒。
/// （时刻戳探测能力仅 Windows/Linux 具备；macOS probe 恒 None 退化
/// pid-only，失配形态在该平台不可判定——gate 防假红。）
#[cfg(any(windows, target_os = "linux"))]
#[test]
fn pid_reused_stamp_mismatch_takeover() {
    let ws = TempDir::new("reuse");
    write_lock_with(ws.path(), std::process::id(), Some(1));
    let lock = acquire_workspace_lock(ws.path()).unwrap();
    drop(lock);
}

/// 锁内 pid 活 + 记录时刻戳与本进程真实时刻戳同源匹配 = 持有者在场 → 拒绝
/// （时刻核对不误伤真实持有者）。（同上：时刻戳探测仅 Windows/Linux。）
#[cfg(any(windows, target_os = "linux"))]
#[test]
fn stamp_mismatch_not_triggered_for_real_holder() {
    let ws = TempDir::new("realstamp");
    let mine = current_process_start_stamp().expect("本进程创建时刻可取");
    write_lock_with(ws.path(), std::process::id(), Some(mine));
    let err = acquire_workspace_lock(ws.path()).unwrap_err();
    assert!(err.contains("另一个 gateway"), "err={err}");
}

/// 陈锁强抢互删复核：持有者身份未变才允许删；已被并发强抢者换成活持有者
/// （或文件消失）→ 不得删（防 Unix unlink 无句柄阻拦下的跨进程互删活锁
/// → 双持锁双开）。
#[test]
fn stale_confirm_blocks_removal_when_holder_replaced_or_gone() {
    let ws = TempDir::new("confirm");
    let path = ws.path().join(".gateway.lock");
    write_lock_with(ws.path(), dead_pid(), None);
    let h = parse_holder(&fs::read_to_string(&path).unwrap()).unwrap();
    // 同一陈锁持有者仍在 → 允许删
    assert!(stale_holder_still_current(&path, h), "同一陈锁应放行删除");
    // 持有者已被并发强抢者换成活进程（本进程）→ 不得删
    write_lock_with(ws.path(), std::process::id(), current_process_start_stamp());
    assert!(
        !stale_holder_still_current(&path, h),
        "持有者已被换新不得删（会干掉他人活锁）"
    );
    // 文件已消失（他人已抢先删）→ 不得删
    fs::remove_file(&path).unwrap();
    assert!(!stale_holder_still_current(&path, h), "文件消失不得删");
}

#[test]
fn unparseable_lock_content_refuses() {
    let ws = TempDir::new("garbage");
    fs::write(ws.path().join(".gateway.lock"), "not-a-lock\n").unwrap();
    let err = acquire_workspace_lock(ws.path()).unwrap_err();
    assert!(err.contains("无法解析"), "err={err}");
}

#[test]
fn lock_file_records_holder_pid_and_stamp() {
    let ws = TempDir::new("record");
    let lock = acquire_workspace_lock(ws.path()).unwrap();
    let content = fs::read_to_string(ws.path().join(".gateway.lock")).unwrap();
    assert!(
        content.contains(&format!("pid={}", std::process::id())),
        "content={content}"
    );
    assert!(
        content.contains(&format!(
            "proc_created={}",
            current_process_start_stamp()
                .map(|s| s.to_string())
                .unwrap_or_default()
        )),
        "content={content}"
    );
    drop(lock);
}

#[test]
fn pid_alive_current_process_true() {
    assert!(pid_alive(std::process::id()));
}

#[test]
fn holder_alive_dead_pid_false() {
    assert!(!holder_alive(Holder {
        pid: dead_pid(),
        stamp: None,
    }));
}
