//! guest 工具子集实现（宿主 MOVE_TOOLS 同形语义，musl Linux 栖息地）。
//!
//! 语义对齐锚点（文案同形，让模型对 guest 与本地 executor 无感知差异）：
//! - `exec` ↔ `nemesis-agent::loop_tools::ExecTool`（stdout / "(no output)" /
//!   "Exit code: N\nstdout: ...\nstderr: ..."；spawn 失败与超时为 Err）；
//! - 文件工具 ↔ `nemesis-tools/src/filesystem.rs`（"wrote N bytes to ..."、
//!   "created directory: ..."、"deleted file: ..." 等）+ edit_file
//!   action=append 对齐宿主 edit_file append 分支（"Appended N bytes to ..."；
//!   2026-11-06 append_file 并入 edit_file 后旧工具名消失，追加能力由
//!   edit_file 的 append 分支承载）。
//!
//! 差异（刻意，guest 栖息地语义）：
//! - shell 恒 `sh -c`（musl Linux）；宿主直跑（Windows 测试形态）退
//!   `cmd /C`——与宿主 ExecTool 的平台分派同形；
//! - 边界归一化用 std canonicalize（无 8.3 短名问题——VM 内没有）；
//! - env 注入前先剥继承凭据类变量的宿主 sanitize 不进来（VM 内无宿主
//!   凭据可泄），显式 env 照常透传。

use std::path::Path;
use std::time::Duration;

use crate::resolve_in_workspace;

/// exec 超时：缺省 60s（对齐宿主 shell 工具缺省）、上限 600s
/// （对齐宿主 ExecTool 的 `exec_timeout_secs` 口径）。
const EXEC_DEFAULT_TIMEOUT_SECS: u64 = 60;
const EXEC_MAX_TIMEOUT_SECS: u64 = 600;

/// 输出截断（guest 侧独立于宿主 spill/prune 体系——VM 通道的 spill 落盘
/// 归宿主管；这里只防单响应撑爆 TCP 帧的极端形态，head+tail 同宿主
/// shell.rs 的截断纪律）。
const TRUNCATE_HEAD_CHARS: usize = 4000;
const TRUNCATE_TAIL_CHARS: usize = 4000;

/// 派发一个工具调用。`args` 是 LLM 产出的原始 JSON 串（协议原样透传）。
///
/// 除 agent 工具子集外，本函数也路由 ** 内部方法**（bulk_write/
/// bulk_read/bulk_read_chunk/hash_tree）——它们经宿主 `internal_call`
/// 专用通道进入，宿主侧 `VM_GUEST_TOOLS` 子集闸不认识它们，agent
/// 工具面永不暴露（`transfers` 是 bulk 分块传输状态表）。
pub(crate) async fn dispatch(
    tool: &str,
    args: &str,
    workspace: &Path,
    transfers: &crate::bulk::TransferMap,
) -> Result<String, String> {
    let val: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("Invalid JSON arguments: {e}"))?;
    match tool {
        "exec" => exec(&val, workspace).await,
        "read_file" => read_file(&val, workspace).await,
        "write_file" => write_file(&val, workspace).await,
        // 2026-11-06 append_file 并入 edit_file：追加走 action=append；
        // action=edit（精确替换）guest 仍未实现，诚实拒绝（与收编前 VM
        // 档行为一致——彼时 edit_file 整体不在子集内同样被拒）。
        "edit_file" => edit_file(&val, workspace).await,
        "list_dir" => list_dir(&val, workspace).await,
        "create_dir" => create_dir(&val, workspace).await,
        "delete_file" => delete_file(&val, workspace).await,
        "delete_dir" => delete_dir(&val, workspace).await,
        // guest 内浏览器（headless chromium + CDP）：宿主 VmBrowserTool
        // 专用通道（ctx source:"browser"），不进 VM_GUEST_TOOLS 子集。
        "browser" => crate::browser::handle(&val, workspace).await,
        // 内部方法（vm_sync 同步引擎通道；不是 agent 工具）。
        "bulk_write" => crate::bulk::bulk_write(&val, workspace, transfers).await,
        "bulk_read" => crate::bulk::bulk_read(&val, workspace, transfers).await,
        "bulk_read_chunk" => crate::bulk::bulk_read_chunk(&val, transfers).await,
        "hash_tree" => crate::bulk::hash_tree(&val, workspace).await,
        // 内部方法（开工闸宿主删除传播）。
        "bulk_delete" => crate::bulk::bulk_delete(&val, workspace).await,
        // 诚实拒绝未实现项（edit_file action=edit / multiedit / grep / git
        // 往后续补）。
        other => Err(format!(
            "unknown tool: {other} (guest subset: exec, read_file, write_file, edit_file \
             [action=append], list_dir, create_dir, delete_file, delete_dir; internal: \
             bulk_write, bulk_read, bulk_read_chunk, hash_tree, bulk_delete; browser bridge: \
             browser)"
        )),
    }
}

// ---------------------------------------------------------------------------
// exec（对齐宿主 ExecTool）
// ---------------------------------------------------------------------------

async fn exec(val: &serde_json::Value, workspace: &Path) -> Result<String, String> {
    let command = val
        .get("command")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Missing 'command' argument".to_string())?;

    let timeout_secs = val
        .get("timeout")
        .and_then(|v| v.as_u64())
        // BUG-20261121-062：0 视作缺省（宿主 exec 工具同款，0 秒 = 立即
        // 超时无意义）。
        .filter(|n| *n > 0)
        .unwrap_or(EXEC_DEFAULT_TIMEOUT_SECS)
        .min(EXEC_MAX_TIMEOUT_SECS);

    let cwd = match val.get("cwd").and_then(|v| v.as_str()) {
        Some(dir) => resolve_in_workspace(workspace, dir)?,
        None => workspace.to_path_buf(),
    };

    let (shell, flag) = if cfg!(target_os = "windows") {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    let mut cmd = tokio::process::Command::new(shell);
    cmd.arg(flag);
    // raw_arg（BUG-20261114-002，对齐宿主 exec/cc_hooks/anchor 同型修复）：
    // Windows 默认 argv 转义把内嵌引号变 `\"`（MSVCRT 规则），cmd 不认
    // `\"`——guest 侧带引号的命令（`echo "a b"`、含空格引号路径）会被
    // 打挂或行为错乱。raw_arg 让 cmd 按原生语法逐字解析；Unix execv 无
    // 引号层，`.arg()` 本就逐字。
    #[cfg(target_os = "windows")]
    cmd.raw_arg(command);
    #[cfg(not(target_os = "windows"))]
    cmd.arg(command);
    cmd.current_dir(&cwd);
    // 显式 env 透传（模块文档「差异」节声明的语义；形态对齐宿主
    // ShellTool——args["env"] 只取字符串值逐键叠加）。此前实现缺失
    // 此消费点：模型带 env 调 guest exec 时变量被静默丢弃，违反
    // 「宿主 MOVE_TOOLS 同形语义」锚点。宿主的「先剥继承凭据再叠加」
    // sanitize 不进来（VM 内无宿主凭据可剥）。
    if let Some(env_obj) = val.get("env").and_then(|v| v.as_object()) {
        for (key, value) in env_obj {
            let Some(val_str) = value.as_str() else {
                continue;
            };
            // 环境块硬校验（BUG-20261116-025 横向同族）：与宿主
            // parse_env_slot 同源校验器（nemesis-utils::env_sanitize::
            // check_env_slot_pair）——病态键值（空 / `=` / NUL）诚实 Err
            // 带槽位指向，不裸奔到 std Command::env 的 panic 面
            //（Unix 即时 panic）/ spawn 期通用错误（Windows）。
            nemesis_utils::env_sanitize::check_env_slot_pair(key, val_str)?;
            cmd.env(key, val_str);
        }
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // 任何路径上 Child 被 drop（含早期返回）都兜底 kill，不留孤儿。
        .kill_on_drop(true);
    // 树杀前提（对齐宿主 background_registry::tree_kill）：Unix 侧
    // spawn 时 process_group(0)，超时才能整组 SIGKILL——只杀 sh 本体时
    // `a && b` 复合命令的载荷进程会孤儿化继续跑（僵尸 apt 占 dpkg 锁）。
    #[cfg(unix)]
    cmd.process_group(0);

    // 同款纪律：管道读取独立任务并发 drain——只 wait 会在写满管道缓冲时
    // 死锁；把管道移进被 timeout 包住的 future 会在超时取消时丢残余输出。
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to execute command: {e}"))?;
    let out_task = tokio::spawn(drain_pipe(child.stdout.take()));
    let err_task = tokio::spawn(drain_pipe(child.stderr.take()));

    let waited = tokio::time::timeout(Duration::from_secs(timeout_secs), child.wait()).await;
    match waited {
        Ok(Ok(status)) => {
            let stdout = join_drain(out_task).await;
            let stderr = join_drain(err_task).await;
            if status.success() {
                Ok(if stdout.trim().is_empty() {
                    "(no output)".to_string()
                } else {
                    truncate(stdout.trim())
                })
            } else {
                // 非零退出按宿主 ExecTool 语义 = Ok 带 Exit code 文本
                // （模型靠文本自纠，不是传输层错误）。
                Ok(truncate(&format!(
                    "Exit code: {}\nstdout: {}\nstderr: {}",
                    status.code().unwrap_or(-1),
                    stdout,
                    stderr
                )))
            }
        }
        Ok(Err(e)) => Err(format!("Failed to execute command: {e}")),
        Err(_) => {
            // 超时 = 终止整棵进程树并收尸后再报错。此前直接返回 Err，
            // Child 默认 drop 不 kill——被超时的命令继续在 VM 后台跑。
            // 树杀对齐宿主 background_registry::tree_kill；[`TREE_KILL_GUARD`]
            // 护栏防 kill 指令自身卡住应答。收尾 drain 走 [`join_drain`]
            // 帽（孙进程持管道时 EOF 不达，BUG-20261226-010），避免残余
            // 输出串扰与应答永挂。
            kill_tree(child.id()).await;
            let _ = child.start_kill();
            let _ = child.wait().await;
            join_drain(out_task).await;
            join_drain(err_task).await;
            Err(format!(
                "command timed out after {timeout_secs}s (process killed)"
            ))
        }
    }
}

/// 树杀指令护栏（BUG-20261223-026）：`taskkill /T` 先枚举整棵树、收尾才
/// 下杀；护栏内放弃等待后调用方紧随的直杀只覆盖直接子进程——护栏须容得
/// 下高负载下的指令运行时长。
const TREE_KILL_GUARD: Duration = Duration::from_secs(20);

/// 超时树杀（宿主 `background_registry::tree_kill` 同款语义）：
/// Windows = `taskkill /T /F`；Unix = 进程组 SIGKILL（配合 spawn 侧
/// `process_group(0)`）。尽力而为：[`TREE_KILL_GUARD`] 护栏，失败不阻塞
/// 超时错误返回（后续 `child.start_kill` 直杀 shell 本体兜底）。
async fn kill_tree(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = tokio::process::Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()]);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("kill");
        c.args(["-9", "--", &format!("-{pid}")]);
        c
    };
    let _ = tokio::time::timeout(TREE_KILL_GUARD, cmd.output()).await;
}

async fn drain_pipe(pipe: Option<impl tokio::io::AsyncRead + Unpin + Send>) -> String {
    let Some(pipe) = pipe else {
        return String::new();
    };
    // 有界排干（横扫角度 B）：1 MiB 丢头保尾。与旧 is_ok
    // 分支的差异（刻意）：读错误时旧版丢弃已收字节返空串，本版保留部分
    // 数据——kill_tree 场景拿到的 pidlist 片段仍是证据， partial 好过空。
    // 解码走单一真相源（BUG-20261115-034）。
    nemesis_utils::child_decode::decode_child_output(
        &nemesis_utils::pipe_cap::drain_capped_async(pipe).await,
    )
}

/// 排水收尾帽（BUG-20261226-010）：shell 退出后孙进程可继承管道写端
/// （`cmd &` 形态），EOF 永不达——无帽 await 排水任务会让 exec 应答永挂
/// （宿主侧 VM 通路 GUEST_CALL_TIMEOUT 随之先死，超时阶梯违反）。
/// 帽内放弃 = 丢弃 JoinHandle（tokio detach 语义，不取消任务）：排水
/// 任务继续后台跑到孙进程 EOF/退出（daemon 形态下任务+管道读端随 guest
/// 进程存续，每次帽超时遗留一个）；已积攒部分字节随 future 丢弃不可达，
/// 调用方如实拿到空残余（宿主 `loop_tools::exec::join_pipe_task` 同款
/// 纪律，guest 此前漏帽）。（BUG-20261226-017：原注释误称「abort 排水
/// 任务」，drop 是 detach 非 abort，纠正表述零行为改动。）
const DRAIN_JOIN_CAP: Duration = Duration::from_secs(5);

async fn join_drain(handle: tokio::task::JoinHandle<String>) -> String {
    tokio::time::timeout(DRAIN_JOIN_CAP, handle)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default()
}

fn truncate(s: &str) -> String {
    let total = s.chars().count();
    if total <= TRUNCATE_HEAD_CHARS + TRUNCATE_TAIL_CHARS {
        return s.to_string();
    }
    let head: String = s.chars().take(TRUNCATE_HEAD_CHARS).collect();
    let tail: String = s.chars().skip(total - TRUNCATE_TAIL_CHARS).collect();
    format!(
        "{head}\n... (truncated, {} chars omitted in the middle; full output had {total} chars — \
         narrow the command or redirect to a file and read it with offset/limit)\n...{tail}",
        total - TRUNCATE_HEAD_CHARS - TRUNCATE_TAIL_CHARS
    )
}

// ---------------------------------------------------------------------------
// 文件工具（对齐 nemesis-tools filesystem.rs / loop_tools AppendFileTool）
// ---------------------------------------------------------------------------

fn arg_path(val: &serde_json::Value) -> Result<&str, String> {
    val.get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "missing 'path' argument".to_string())
}

async fn read_file(val: &serde_json::Value, workspace: &Path) -> Result<String, String> {
    let path = resolve_in_workspace(workspace, arg_path(val)?)?;
    tokio::fs::read_to_string(&path)
        .await
        .map_err(|e| format!("failed to read file: {e}"))
}

async fn write_file(val: &serde_json::Value, workspace: &Path) -> Result<String, String> {
    let path_str = arg_path(val)?.to_string();
    let content = val
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or("missing 'content' argument")?;
    let path = resolve_in_workspace(workspace, &path_str)?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("failed to create directories: {e}"))?;
    }
    tokio::fs::write(&path, content)
        .await
        .map_err(|e| format!("failed to write file: {e}"))?;
    Ok(format!("wrote {} bytes to {}", content.len(), path_str))
}

/// edit_file 二形态（2026-11-06 append_file 并入后）：
/// - `action = "append"`：追加（旧 append_file 实现逐字节搬运，文案同形
///   "Appended N bytes to ..."——模型对 guest 与宿主无感知差异）。
/// - `action = "edit"`（缺省）：精确替换 guest **未实现**，诚实拒绝并
///   指路 read_file + write_file——静默实现一套降级匹配语义反而制造
///   guest/宿主行为分裂。
async fn edit_file(val: &serde_json::Value, workspace: &Path) -> Result<String, String> {
    let action = val.get("action").and_then(|v| v.as_str()).unwrap_or("edit");
    if action != "append" {
        return Err(format!(
            "edit_file action='{action}' is not implemented in the guest subset yet \
             (only action=append is supported) — use read_file + write_file to \
             rewrite the file instead"
        ));
    }
    let path_str = arg_path(val)?.to_string();
    let content = val
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or("missing 'content' argument")?;
    let path = resolve_in_workspace(workspace, &path_str)?;
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| format!("failed to create directories: {e}"))?;
    }
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .await
        .map_err(|e| format!("Failed to open file: {e}"))?;
    file.write_all(content.as_bytes())
        .await
        .map_err(|e| format!("Failed to append to file: {e}"))?;
    file.flush()
        .await
        .map_err(|e| format!("Failed to flush file: {e}"))?;
    Ok(format!(
        "Appended {} bytes to {}",
        content.len(),
        path.display()
    ))
}

async fn list_dir(val: &serde_json::Value, workspace: &Path) -> Result<String, String> {
    let path_str = val.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let path = resolve_in_workspace(workspace, path_str)?;
    let mut entries = tokio::fs::read_dir(&path)
        .await
        .map_err(|e| format!("failed to list directory: {e}"))?;
    let mut listing = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().to_string();
        let suffix = match entry.file_type().await {
            Ok(ft) if ft.is_dir() => "/",
            _ => "",
        };
        listing.push(format!("{name}{suffix}"));
    }
    // 有序消费 read_dir 结果（diff 纪律：目录顺序是平台实现细节）。
    listing.sort();
    Ok(listing.join("\n"))
}

async fn create_dir(val: &serde_json::Value, workspace: &Path) -> Result<String, String> {
    let path_str = arg_path(val)?.to_string();
    let path = resolve_in_workspace(workspace, &path_str)?;
    tokio::fs::create_dir_all(&path)
        .await
        .map_err(|e| format!("failed to create directory: {e}"))?;
    Ok(format!("created directory: {path_str}"))
}

async fn delete_file(val: &serde_json::Value, workspace: &Path) -> Result<String, String> {
    let path_str = arg_path(val)?.to_string();
    let path = resolve_in_workspace(workspace, &path_str)?;
    if !path.exists() {
        return Err(format!("File not found: {path_str}"));
    }
    // 韧性删除（同文件 delete_dir 家族纪律）：Defender/索引器瞬时句柄
    // 单发失败 = 对端假报错；重试变体把窗口内 NotFound 吞成成功，
    // 「删不存在文件要报错」由前置存在性检查保留（宿主同款语义）。
    nemesis_utils::fsutil::remove_file_retry_async(&path)
        .await
        .map_err(|e| format!("failed to delete file: {e}"))?;
    Ok(format!("deleted file: {path_str}"))
}

async fn delete_dir(val: &serde_json::Value, workspace: &Path) -> Result<String, String> {
    let path_str = arg_path(val)?.to_string();
    let path = resolve_in_workspace(workspace, &path_str)?;
    match tokio::fs::metadata(&path).await {
        Ok(meta) if !meta.is_dir() => return Err(format!("'{path_str}' is not a directory")),
        Ok(_) => {}
        Err(e) => return Err(format!("failed to access directory '{path_str}': {e}")),
    }
    nemesis_utils::fsutil::remove_dir_all_retry_async(&path)
        .await
        .map_err(|e| format!("failed to delete directory: {e}"))?;
    Ok(format!("Directory deleted: {path_str}"))
}
