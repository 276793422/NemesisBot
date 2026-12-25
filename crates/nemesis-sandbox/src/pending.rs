//! Pending-file enumeration + commit (box virtual FS → real disk) + box clear.
//!
//! The box virtual FS lives under `FileRootPath` (=`<home>/workspace/tools/sandboxie/box/NemesisBox`)
//! and mirrors real paths in two forms (confirmed `user/current` empirically;
//! `drive/<L>` is the standard Sandboxie layout for non-userprofile paths):
//!   <box_root>/user/<marker>/<rest> ↔ %USERPROFILE%\<rest>
//!   <box_root>/drive/<L>/<rest> ↔ <L>:\<rest>
//! Box metadata (RegHive*, DONT-USE.TXT, desktop.ini) is not under `user`/`drive`
//! so it's naturally excluded — only mirrored real files are returned.
//!
//! **SAFETY (containment backstop):** pending/commit are scoped to the WORKSPACE
//! subtree. Files the box wrote OUTSIDE the workspace (exec damage, system paths)
//! are never offered for commit — the user only ever sees their own workspace
//! writes, never the contained damage. See sandboxie-integration plan.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// A pending file: its path inside the box + the real path it would restore to.
#[derive(Debug, Clone)]
pub struct PendingFile {
    pub box_path: PathBuf,
    pub real_path: PathBuf,
    pub size: u64,
}

/// Map a box file path to its real (outside-box) path, or `None` if it isn't a
/// mirrored real path (box metadata, or an unmapped location).
pub fn real_path_for_box(box_path: &Path, box_root: &Path, user_profile: &Path) -> Option<PathBuf> {
    let rel = box_path.strip_prefix(box_root).ok()?;
    let mut comps = rel.components();
    let first = comps.next()?.as_os_str().to_string_lossy().to_string();
    match first.as_str() {
        "user" => {
            // user/<marker>/<rest> → %USERPROFILE%\<rest> (marker is "current" / username)
            let _marker = comps.next()?;
            let rest: PathBuf = comps.collect();
            Some(user_profile.join(rest))
        }
        "drive" => {
            // drive/<L>/<rest> → <L>:\<rest>
            let letter = comps.next()?.as_os_str().to_string_lossy().to_string();
            let rest: PathBuf = comps.collect();
            Some(PathBuf::from(format!("{}:\\", letter)).join(rest))
        }
        _ => None, // RegHive*, DONT-USE.TXT, desktop.ini, anything else
    }
}

/// Walk the box virtual FS, returning every mirrored real file (no filter).
/// 粗略面形态（帽 [`MAX_BOX_FILES`]，截断无信号）——containment 面
/// （[`pending_workspace`]）走 [`enumerate_box_capped`] 完整形态，勿用本函数。
pub fn enumerate_box(box_root: &Path, user_profile: &Path) -> Result<Vec<PendingFile>> {
    Ok(enumerate_box_capped(box_root, user_profile, Some(MAX_BOX_FILES))?.0)
}

/// 走盒枚举（帽参数化）。`Some(n)` = 粗略面封顶（状态展示/防极端子树），
/// `None` = 完整走盒。`truncated` = 走盒因帽提前收束（**可能还有更多**——
/// 诚实信号；无帽恒 false）。
pub fn enumerate_box_capped(
    box_root: &Path,
    user_profile: &Path,
    cap: Option<usize>,
) -> Result<(Vec<PendingFile>, bool)> {
    let mut out = Vec::new();
    let mut truncated = false;
    if !box_root.exists() {
        return Ok((out, truncated));
    }
    walk(
        box_root,
        box_root,
        user_profile,
        &mut out,
        cap,
        &mut truncated,
    )?;
    Ok((out, truncated))
}

/// Maximum files to enumerate. Prevents slowness when the box has huge subtrees
/// (e.g. cargo build output, browser caches). The user can browse beyond this
/// via explorer (the 打开沙盒 button). **粗略面封顶 only**——containment 面
/// （[`pending_workspace`]）必须完整走盒：帽截断会让工作区写入被无声隐藏
/// （假「No pending」/ `commit --all` 静默不完整——BUG-20261215-021，同
/// BUG-8「枚举截断伪装成没有待提交」族，read_dir 错误臂已修、帽臂漏网）。
const MAX_BOX_FILES: usize = 5000;

fn walk(
    dir: &Path,
    box_root: &Path,
    user_profile: &Path,
    out: &mut Vec<PendingFile>,
    cap: Option<usize>,
    truncated: &mut bool,
) -> Result<()> {
    if cap.is_some_and(|c| out.len() >= c) {
        *truncated = true;
        return Ok(());
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        // BUG-8根修：此前静默吞掉（return Ok），枚举截断
        // 伪装成「没有待提交」。WARN 留痕 + 跳过该目录继续——Windows 上
        // AV/索引器瞬时句柄是常态不是异常，fail-loud 会把 `sandbox pending`
        // 变脆；诚实可观测优于静默截断。
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            tracing::warn!(
                "sandbox pending walk: read_dir {} denied, subtree skipped",
                dir.display()
            );
            return Ok(());
        }
        Err(e) => return Err(e).with_context(|| format!("read_dir {}", dir.display())),
    };
    for entry in rd {
        if cap.is_some_and(|c| out.len() >= c) {
            *truncated = true;
            return Ok(());
        }
        let entry = entry?;
        let path = entry.path();
        // 链接条目（symlink/junction）不跟进——agent 可在盒内造 junction 环，
        // Path::is_dir() 跟随链接会让 walk 无限递归栈溢出（entry.file_type()
        // 不跟随链接，链接环必须在此截断）。
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            walk(&path, box_root, user_profile, out, cap, truncated)?;
        } else if let Some(real) = real_path_for_box(&path, box_root, user_profile) {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            out.push(PendingFile {
                box_path: path,
                real_path: real,
                size,
            });
        }
    }
    Ok(())
}

/// 比较键（BUG-20261226-009）：Windows 大小写不敏感 FS——盒镜像目录以盒内
/// 进程首次写入的大小写形态物化，drive/user 臂重建的 real path 可带漂移
/// 组件（与 workspace_real 的 env 派生形态分叉），判含与去重都按折叠键；
/// Linux 大小写敏感恒等（case 变体 = 真实不同路径，不判等不合并）。
fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if cfg!(windows) { s.to_lowercase() } else { s }
}

/// Pending files whose real path is under `workspace_real` (the safety-scoped set
/// the user is allowed to commit). `user_profile` is %USERPROFILE% (for the
/// user/ mapping).
///
/// **完整走盒（无帽）**（BUG-20261215-021）：containment 语义 = 用户看到
/// 全部自己的工作区写入——帽截断会把字典序靠后的工作区写入无声隐藏（假
/// 「No pending」/ `commit --all` 静默不完整，残留写入随后可能被
/// `sandbox clear` 一并丢弃）。盒内工作区外子树（盒内 exec 的 cargo/npm/
/// 浏览器缓存类写入）再大也只影响走盒耗时（read_dir 线性，秒级），不影响
/// 清单完整性。
///
/// **判含按折叠键**（BUG-20261226-009，Windows）：盒镜像目录以盒内进程
/// 首次写入的大小写物化，real path 组件大小写可与 workspace_real 分叉——
/// 折叠后按组件边界 `starts_with`（防 `workspace2` 误前缀）。
///
/// **双镜像去重（折叠键）**：同一 real path 可经 `user/<marker>/<rest>` 与
/// `drive/<L>/<rest>` 两个盒内镜像形态各出现一份（大小写形态漂移同理，
/// BUG-20261226-009），两次写经不同形态时内容可能分叉。去重保留盒内
/// mtime 最新的一份（`fs::copy` 保留源 mtime → 提交结果确定 = 最新版胜出，
/// 提交次序不再敏感）。
pub fn pending_workspace(
    box_root: &Path,
    workspace_real: &Path,
    user_profile: &Path,
) -> Result<Vec<PendingFile>> {
    let (all, _truncated) = enumerate_box_capped(box_root, user_profile, None)?;
    let ws_key = path_key(workspace_real);
    let mut newest: HashMap<String, (PendingFile, Option<std::time::SystemTime>)> = HashMap::new();
    for f in all {
        let real_key = path_key(&f.real_path);
        // 折叠键判含：组件边界语义保留（折叠不改分隔符，Path::starts_with
        // 仍按组件比较，`workspace2` 不会误判为 workspace 子路径）。
        if !Path::new(&real_key).starts_with(&ws_key) {
            continue;
        }
        let mtime = std::fs::metadata(&f.box_path)
            .and_then(|m| m.modified())
            .ok();
        match newest.get_mut(&real_key) {
            Some((old, old_mtime)) => {
                if mtime > *old_mtime {
                    *old = f;
                    *old_mtime = mtime;
                }
            }
            None => {
                newest.insert(real_key, (f, mtime));
            }
        }
    }
    let mut filtered: Vec<PendingFile> = newest.into_values().map(|(f, _)| f).collect();
    filtered.sort_by(|a, b| a.real_path.cmp(&b.real_path));
    Ok(filtered)
}

/// Copy one pending file from the box to its real path (creates parent dirs,
/// overwrites). Returns the bytes copied.
pub fn commit_file(pending: &PendingFile) -> Result<u64> {
    if let Some(parent) = pending.real_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create real dir {}", parent.display()))?;
    }
    let n = std::fs::copy(&pending.box_path, &pending.real_path).with_context(|| {
        format!(
            "commit {} -> {}",
            pending.box_path.display(),
            pending.real_path.display()
        )
    })?;
    Ok(n)
}

/// Delete one pending file from inside the box — removes the in-box virtual
/// file only; the real disk path is never touched. Use this to discard selected
/// sandbox writes without committing them. Returns `true` if a file was removed,
/// `false` if it was already gone (not an error).
///
/// Only the box file is removed; empty parent dirs are left in place (mirrors
/// [`commit_file`], which also doesn't prune dirs). [`delete_box_contents`]
/// clears the whole box — including dirs — when a full wipe is wanted.
pub fn delete_file(pending: &PendingFile) -> Result<bool> {
    match std::fs::remove_file(&pending.box_path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("delete box file {}", pending.box_path.display())),
    }
}

/// Delete the box's virtual-FS contents (discard pending). Uses Sandboxie's own
/// `Start.exe /box:<name> delete_sandbox`. The box should have no running
/// processes (the per-call executor exits between calls).
pub fn delete_box_contents(start_exe: &Path, box_name: &str) -> Result<()> {
    let mut c = std::process::Command::new(start_exe);
    c.arg(format!("/box:{box_name}")).arg("delete_sandbox");
    crate::suppress_console(&mut c);
    let out = c
        .output()
        .with_context(|| format!("spawn Start.exe delete_sandbox ({})", start_exe.display()))?;
    if !out.status.success() {
        bail!(
            "delete_sandbox failed (status {}): {}",
            out.status,
            nemesis_utils::child_decode::decode_child_output(&out.stderr)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod cov_tests;

// Wave6B 覆盖率收尾：见 cov_wave6b_tests.rs 头注释。
#[cfg(test)]
mod cov_wave6b_tests;
