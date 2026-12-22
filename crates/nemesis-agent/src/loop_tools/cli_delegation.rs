//! (/ +): shared CLI-delegation execution layer.
//!
//! 's ClaudeCodeTool and 's CodexTool grew ~150 lines of byte-identical
//! spawn/timeout/tree-kill/CREATE_NO_WINDOW/structured-error plumbing (the
//! duplication debt). This module is the single home for that logic; the two
//! tools shrink to "argument construction + config" shells around
//! [`run_cli_delegation`].
//!
//! also adds the FIXED (non-interactive) permission tiers the original
//! item required — config-driven, NEVER model-selectable (absent from the
//! tool schema on purpose):
//! - claude: `agents.claude_code_tool.permission_mode` → `--permission-mode`
//!   (CLI camelCase enum acceptEdits/auto/bypassPermissions/manual/dontAsk/
//!   plan, default acceptEdits; legacy snake_case config values map over)
//! - codex: `agents.codex_tool.sandbox` → `--sandbox <kebab>` (enum
//!   read_only/workspace_write/danger_full_access, default read_only) +
//!   implied `--ask-for-approval never`

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;

/// One delegation request: everything needed to spawn the CLI. The arg
/// vector is pre-assembled by the caller (the tool shell) — this layer does
/// NOT know about tool-specific flags.
pub struct CliDelegationSpec<'a> {
    /// Resolved CLI path (already probed by the tool shell).
    pub cli: &'a str,
    /// Human label for error messages, e.g. "claude CLI".
    pub cli_label: &'a str,
    /// Full argument vector, including the prompt and permission flags.
    pub args: Vec<String>,
    /// Wall-clock budget in seconds.
    pub timeout_secs: u64,
    /// Working directory for the child.
    pub cwd: &'a Path,
    /// 会话键（SESSION_TREES 注册；estop sweep 按会话收树，超时臂
    /// 显式 terminate）。与 exec 族 family discipline 同源。
    pub session_key: &'a str,
}

/// Unified CLI delegation runner: spawn → collect output → timeout with
/// process-tree kill → structured errors. Extracted verbatim from the two
/// per-tool copies.
pub async fn run_cli_delegation(spec: CliDelegationSpec<'_>) -> Result<String, String> {
    let mut cmd = Command::new(spec.cli);
    // Timeout safety: if tokio::time:timeout drops the output() future
    // at the deadline, the spawned child must die with it — without
    // kill_on_drop the CLI process would outlive the tool call as an
    // orphan (second-pass review fix).
    cmd.kill_on_drop(true);
    cmd.args(&spec.args)
        .current_dir(spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        // Never open a console window (project background-process rule).
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }

    // env 窄版闸（家族闸纪律，spawn 点必须显式
    // 接闸）：第三方 CLI 子进程不继承 bot 内部命名空间变量
    // （NEMESISBOT_VAULT_PASSPHRASE 等）。刻意窄剥——关键词黑名单不适用
    // （第三方 CLI 自身 auth 依赖的 env key 必须保留，全剥砍登录态）。
    // 超时臂 taskkill / find_cli_on_path 的 `where` 属系统工具、不携数据，
    // 无 env 暴露面，不接闸（窄版语义见 nemesis-utils::env_sanitize 模块文档）。
    let stripped_env = nemesis_utils::env_sanitize::sanitize_tokio_command_narrow(&mut cmd);
    if stripped_env > 0 {
        tracing::debug!(
            stripped_env,
            cli = spec.cli_label,
            "narrow env sanitize before CLI delegation spawn (NEMESISBOT_* only)"
        );
    }

    // 树杀前提（家族纪律，同 `make_piped_shell_command` /
    // `build_platform_shell`）：Unix 子进程自成一进程组（pgid == pid），
    // 守卫组杀（`exec_tree::kill_tree_now` 的 `kill(-PGID, SIGKILL)`）与
    // 兜底 `tree_kill` 才能一锅端 CLI 派生的 worker 树——缺此设置时记录的
    // pgid 不是真实组号，组杀静默 ESRCH 落空。
    #[cfg(not(windows))]
    {
        cmd.process_group(0);
    }

    // Spawn explicitly so a timeout KILLS THE PROCESS TREE: killing
    // only the direct child (bat wrapper) leaves grandchildren holding
    // the inherited stdout/stderr pipes open, and output() futures hang
    // on pipe close until every holder exits (Windows inheritance
    // classic — this is why kill_on_drop alone did not shorten the
    // timeout path).
    //
    // spawn 即挂会话进程树守卫（exec 族 family discipline，BUG
    // 横扫对齐）：Windows Job Object / Unix 进程组（attach 内含
    // `process_group(0)` spawn 前提）+ SESSION_TREES 注册——超时臂显式
    // terminate 收整棵树、gateway estop sweep 可达（exec 族在飞树同轨道，
    // 此前委派树不在册 = 急停扫不到）、守卫 Drop RAII 兜底（正常完成
    // mark_complete 后 Drop 无操作，零行为变化）。此前 POSIX 超时臂只剩
    // kill_on_drop 直杀 CLI 本体，CLI 派生的 worker 树孤儿化存活——委派
    // 对象是编码 agent（claude/codex），孤儿面比 cargo 树更重。
    let (guard, child) =
        crate::exec_tree::ExecTreeGuard::attach_and_register(&mut cmd, Some(spec.session_key))
            .map_err(|e| format!("Error: failed to spawn {}: {}", spec.cli_label, e))?;
    // pid spawn 后即捕获：超时臂的兜底树杀需要 pid（守卫挂载降级
    // job=0/pgid=0 时 terminate 不杀；`child` 已移入 wait_with_output）。
    let child_pid = child.id();
    let out = match tokio::time::timeout(
        // BUG-20261117-061 纵深：0 不允许（tokio timeout(0) 立即超时 =
        // spawn 即 tree-kill）；构造方已把 0 归缺省，此 max(1) 只兜未来
        // 新调用方漏滤。
        Duration::from_secs(spec.timeout_secs.max(1)),
        child.wait_with_output(),
    )
    .await
    {
        Ok(r) => {
            // 正常退出（含非零退出码 / estop sweep 中途收树后 wait 返回）：
            // 摘守卫（Drop 不再杀），原因已由守卫记录可查。
            guard.mark_complete();
            r.map_err(|e| format!("Error: {} output wait failed: {}", spec.cli_label, e))?
        }
        Err(_) => {
            // 超时：守卫先记超时原因（estop sweep 后到来的超时不得降级其
            // 标注）再收整棵树（Job Object 单内核调用 / 进程组 SIGKILL）；
            // 随后无条件补一轮共享树杀兜底（挂载降级 job=0 时守卫不杀，
            // 本步是真正的收树；挂载成功时对已死树诚实 no-op——与 exec 族
            // 同款 belt-and-suspenders，见 `background_registry::tree_kill`）。
            // kill_on_drop 随 wait_with_output future 取消仍直杀 CLI 本体
            // （第三层防御）。指令丢失一律忽略——超时报错即权威出口。
            guard.terminate(crate::exec_tree::TerminationReason::Timeout);
            if let Some(pid) = child_pid {
                crate::background_registry::tree_kill(pid).await;
            }
            return Err(format!(
                "Error: {} delegation timed out after {}s",
                spec.cli_label, spec.timeout_secs
            ));
        }
    };

    // 解码走单一真相源（BUG-20261115-034）：Windows 上 CLI 经 .cmd 包装
    // （cmd.exe 解释），CLI 自身 UTF-8 输出字节精确直通，cmd 层码页文本
    // （错误横幅等）就地恢复。
    let stdout = nemesis_utils::child_decode::decode_child_output(&out.stdout);
    let stderr = nemesis_utils::child_decode::decode_child_output(&out.stderr);
    if !out.status.success() {
        return Ok(format!(
            "Error: {} exited with {}.\nstdout:\n{}\nstderr:\n{}",
            spec.cli_label, out.status, stdout, stderr
        ));
    }
    Ok(stdout.trim().to_string())
}

/// Resolve the cwd for a delegation: the session_key is NOT a path in
/// general (e.g. "web:chat123"), so only use it as a cwd base when its
/// parent actually exists on disk; otherwise fall back to the process cwd.
pub fn delegation_cwd(session_key: &str) -> PathBuf {
    let p = Path::new(session_key).parent().map(|p| p.to_path_buf());
    match p {
        Some(dir) if dir.is_dir() => dir,
        _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    }
}

/// Locate a CLI on PATH: `where <name>` (Windows) / `which <name>`.
/// Returns the resolved path, or None when not installed.
///
/// Windows nuance (真机揭的 bug）：npm 风格安装会在 PATH 上
/// 同时落一个**无扩展名的 POSIX sh shim** 和一个 `.cmd` 包装（`where claude`
/// 先吐 shim）。`Command::new(<无扩展名>)` 在 Windows 上必失败（os error 193
/// "不是有效的 Win32 应用程序"）——所以这里不能盲取第一行，要优先挑带
/// Windows 可执行扩展名的候选。
pub fn find_cli_on_path(name: &str) -> Option<String> {
    let finder = if cfg!(windows) { "where" } else { "which" };
    let mut probe = std::process::Command::new(finder);
    probe.arg(name).stdout(Stdio::piped()).stderr(Stdio::null());
    // 黑窗根修（BUG-20261223-021 横向同族）：release gateway 无 console，
    // where.exe 默认 flags 分配新可见 console（与下方 run_cli_delegation
    // 的主 spawn 同纪律，探针位点此前漏接）。
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        probe.creation_flags(CREATE_NO_WINDOW);
    }
    let out = probe.output().ok()?;
    if !out.status.success() {
        return None;
    }
    // 解码走单一真相源（BUG-20261129-018 补接线）：where/which 输出是
    // spawn 路径消费——CJK 码页机器上中文安装目录经 OEM 解码恢复，lossy
    // 会把路径打成 U+FFFD 致 spawn 失败误报「未安装」。
    let s = nemesis_utils::child_decode::decode_child_output(&out.stdout);
    let lines: Vec<&str> = s
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .collect();
    let first = lines.first().copied()?;
    #[cfg(windows)]
    {
        if let Some(picked) = pick_windows_exec_candidate(&lines) {
            return Some(picked);
        }
    }
    // 非 Windows（或 Windows 上没有任何带可执行扩展名的候选——保留旧行为，
    // 让 spawn 错误如实暴露而不是误报"未安装"）。
    Some(first.to_string())
}

/// Windows 可执行扩展名（`where` 候选筛选用）。
#[cfg(windows)]
const WINDOWS_EXEC_EXTENSIONS: [&str; 4] = ["exe", "cmd", "bat", "com"];

/// 从 `where` 输出行里挑第一个带 Windows 可执行扩展名的候选；
/// 全都不带扩展名（如纯 shim 布局）则 None（调用方回退第一行）。
#[cfg(windows)]
fn pick_windows_exec_candidate(lines: &[&str]) -> Option<String> {
    lines
        .iter()
        .find(|l| {
            std::path::Path::new(l)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| WINDOWS_EXEC_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
                .unwrap_or(false)
        })
        .map(|l| l.to_string())
}

// ---------------------------------------------------------------------------
// fixed permission tiers (config-driven, NOT model-selectable)
// ---------------------------------------------------------------------------

/// Valid claude `--permission-mode` values — the CLI's own camelCase set
/// (verified against claude CLI 2.1.240 `--help`: acceptEdits / auto /
/// bypassPermissions / manual / dontAsk / plan). 真机揭的第二个 bug
/// 原来硬编码 snake_case（default/accept_edits/...），
/// 真实 CLI 直接拒收 `accept_edits`（exit 2 "invalid choice"），委派从未
/// 在真机上跑通过——mock 测试钉的是错误假设。Default `acceptEdits` —
/// the non-interactive-safe tier.
pub const CC_PERMISSION_MODES: [&str; 6] = [
    "acceptEdits",
    "auto",
    "bypassPermissions",
    "manual",
    "dontAsk",
    "plan",
];
pub const CC_PERMISSION_MODE_DEFAULT: &str = "acceptEdits";

/// Legacy snake_case aliases (era config values / old docs). The feature
/// never worked end-to-end with these (the CLI rejects them), but configs in
/// the wild may carry them — map instead of silently degrading to default.
const CC_PERMISSION_MODE_LEGACY_ALIASES: [(&str, &str); 4] = [
    ("default", "acceptEdits"),
    ("accept_edits", "acceptEdits"),
    ("bypass_permissions", "bypassPermissions"),
    ("plan", "plan"),
];

/// Normalize a configured claude permission mode: exact camelCase match wins;
/// legacy snake_case maps over; empty/unknown → default (fail-safe, matching
/// the crate's graceful config-degradation style).
pub fn resolve_cc_permission_mode(cfg: &str) -> &'static str {
    if let Some(m) = CC_PERMISSION_MODES.iter().find(|m| **m == cfg) {
        return m;
    }
    if let Some((_, mapped)) = CC_PERMISSION_MODE_LEGACY_ALIASES
        .iter()
        .find(|(old, _)| *old == cfg)
    {
        return CC_PERMISSION_MODES
            .iter()
            .find(|m| *m == mapped)
            .unwrap_or(&CC_PERMISSION_MODE_DEFAULT);
    }
    CC_PERMISSION_MODE_DEFAULT
}

/// Valid codex sandbox tiers (config side, snake_case).
pub const CODEX_SANDBOX_MODES: [&str; 3] = ["read_only", "workspace_write", "danger_full_access"];
pub const CODEX_SANDBOX_DEFAULT: &str = "read_only";

/// Normalize a configured codex sandbox tier: empty/unknown → default.
pub fn resolve_codex_sandbox(cfg: &str) -> &'static str {
    match CODEX_SANDBOX_MODES.iter().find(|m| **m == cfg) {
        Some(m) => m,
        None => CODEX_SANDBOX_DEFAULT,
    }
}

/// Map a validated snake_case sandbox tier to codex's kebab-case CLI value
/// (`--sandbox read-only|workspace-write|danger-full-access`). Anything not
/// in the enum maps to the default tier's CLI form (callers pass an
/// already-normalized value in production; the fallback covers raw strings).
pub fn codex_sandbox_kebab(snake: &str) -> &'static str {
    match snake {
        "workspace_write" => "workspace-write",
        "danger_full_access" => "danger-full-access",
        _ => "read-only",
    }
}

#[cfg(test)]
pub(crate) mod tests;
