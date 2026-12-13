//! 测试临时目录 RAII 守卫（#[cfg(test)] 专用）。
//!
//! 此前 profile/store 两族用例的 temp_dir/temp_root 只建不删（用例断言
//! panic 时更无清理路径）——系统临时目录下 gouchen-profile-*/gouchen-store-*
//! 残骸无界累积（2026-12-08 实录 ~42 个）。统一收敛到本守卫：
//! - `TempDir`：Drop 即删（短重试三拍——Windows AV/索引器瞬时句柄是常态）；
//!   断言 panic 走 unwind 也照删，正常路径不再依赖用例末尾的手动 remove；
//! - 陈骸清扫：守卫首次构造时（每测试进程一次）顺手删掉修改时间 >24h 的
//!   `gouchen-*` 目录残骸——只碰超龄目录，在跑测试的活目录（分钟级寿命）
//!   不可能命中，并行测试进程互不影响。

use std::ops::Deref;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Once;
use std::time::Duration;

static SWEEP_ONCE: Once = Once::new();

const STALE_MS: u128 = 24 * 60 * 60 * 1000;

pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// 在系统临时目录下创建 `gouchen-<tag>-<pid>-<uniq>/`（唯一，不冲突）。
    pub(crate) fn new(tag: &str, uniq: u128) -> Self {
        sweep_stale();
        let path =
            std::env::temp_dir().join(format!("gouchen-{tag}-{}-{uniq}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Windows AV/索引器瞬时句柄是常态不是异常——best-effort 短重试，
        // 三拍后仍失败留残骸不炸用例（残骸由下次 sweep 兜底）。
        for _ in 0..3 {
            match std::fs::remove_dir_all(&self.path) {
                Ok(()) => return,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }
}

/// 陈骸清扫（每测试进程一次）：删系统临时目录下 mtime >24h 的 `gouchen-*`
/// 目录。只认目录形态 + 超龄两条，正在被任何测试进程使用的目录都不会命中。
fn sweep_stale() {
    SWEEP_ONCE.call_once(|| {
        let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
            return;
        };
        let now = u128::from(crate::timeutil::now_ms());
        let cutoff = now.saturating_sub(STALE_MS);
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.starts_with("gouchen-") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_dir() {
                continue;
            }
            let Ok(modified) = meta.modified() else {
                continue;
            };
            let Ok(age) = modified.duration_since(std::time::UNIX_EPOCH) else {
                continue;
            };
            if age.as_millis() >= cutoff {
                continue;
            }
            // 超龄残骸：删（失败留残骸不炸用例——下次 sweep 再试）。
            let _ = std::fs::remove_dir_all(entry.path());
        }
    });
}
