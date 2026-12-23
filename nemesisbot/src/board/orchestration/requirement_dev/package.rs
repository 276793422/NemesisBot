//! 需求开发流程（requirement-dev）步骤 6/8：验证构建（出包节点）。
//!
//! 职责边界（批 3 计划 §六.1，环节语义按拍板八步表）：
//! - **三层脚本解析**：
//!   1. 显式传入的 `user_script`（调用方/项目覆盖）；
//!   2. 人工确认后的 `<project_dir>/docs/plan.md` 中 `## 打包脚本` 代码块
//!      （复用 [`super::draft::extract_package_script_from_plan_md`]）；
//!   3. 按项目目录技术栈自动兜底（优先检测 `code/`，否则项目根）：
//!      `Cargo.toml` / `package.json`(含 `build` 脚本) / `pyproject.toml` / `go.mod` / `Makefile`；
//!   4. 三层全缺席 → **诚实跳过**（`PackageOutcome::Skipped`），落系统评论不伪造制品。
//! - **机器证据核验（红线：只退出码 0 不算，声明产物必须真落盘）**：
//!   - 脚本标准输出中若含 `ARTIFACT: <相对路径>` 声明行，逐条检查路径安全、磁盘存在、
//!     为常规非空文件并计算 SHA-256；任一声明缺失/空文件/逃逸目录 → 判 FAIL；
//!   - 未显式声明 `ARTIFACT:` 时，扫描常见构建产物目录（`target/release`、`dist`、`build`、
//!     `out`、`bin`）中在本次构建启动之后更新的常规非空文件并登记 SHA-256；
//!   - 核验通过的制品（体积 ≤ [`MAX_ASSET_COPY_BYTES`]）复制到 `<workspace>/board/assets/`
//!     并经 [`nemesis_board::BoardStore::register_asset`] 登记索引，同时将清单写入
//!     `<project_dir>/docs/package_manifest.json` 并登记为资产。
//! - **封存提交**：
//!   - 仅当项目目录已配置且非主 workspace 时，调用
//!     [`nemesis_workflow_core::seal::seal_delivery_commit_core`] 对项目目录封存提交；
//!     绝对禁止对主 workspace 执行 `git add -A`。
//! - **重试与回流**：
//!   - 打包命令非零退出或产物核验失败：先自动重试 [`PACKAGE_MAX_TRANSIENT_RETRIES`] 次（1 次）；
//!   - 重试仍失败 → 校验项目下 `req_fix` 修复轮数未达 [`MAX_FIX_ROUNDS`] 上限：
//!     - 未达上限：退回步骤 5/8（迭代实现，[`super::steps::retreat_to_step5`]），
//!       在伞单下新建可见修复单（`origin_type = req_fix`，`required_profession =
//!       Some("dev")`）并自动派发；
//!     - 达上限：停在步骤 5/8（迭代实现），落 🛑 人工介入评论（不无限循环）。

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nemesis_board::models::{
    CommentType, IssueFilter, NewAsset, NewComment, NewIssue, Project, ProjectPhase, TaskOrigin,
};
use nemesis_board::{Actor, Issue, IssueStatus, REQ_FIX_ORIGIN_TYPE};
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::board::review::BoardReviewDeps;

use super::draft::{PLAN_DOC_REL_PATH, ensure_umbrella_issue, extract_package_script_from_plan_md};

/// 打包产物清单相对路径（相对于项目目录）。
pub(crate) const PACKAGE_MANIFEST_REL_PATH: &str = "docs/package_manifest.json";

/// 瞬时打包失败自动重试次数（不含首次执行）。
pub(crate) const PACKAGE_MAX_TRANSIENT_RETRIES: usize = 1;

/// 单次打包脚本执行墙钟超时（秒）。
pub(crate) const PACKAGE_SCRIPT_TIMEOUT_SECS: u64 = 600;

/// 同一项目允许派生 `req_fix` 修复单的最大总轮数（出包失败与集成验证缺陷共享封顶，
/// 防止「打包失败 ↔ 验证失败 ↔ 修复」无限震荡）。
pub(crate) const MAX_FIX_ROUNDS: usize = 3;

/// 自动复制进 `board/assets/` 登记的单制品大小上限（64 MiB；超限仍记入 manifest 与 SHA-256）。
const MAX_ASSET_COPY_BYTES: u64 = 64 * 1024 * 1024;

/// 自动产物扫描单次最多登记的制品数量。
const MAX_AUTO_DISCOVERED_ARTIFACTS: usize = 32;

/// 命令输出截断上限（字节，用于评论/修复单描述）。
const MAX_CMD_OUTPUT_BYTES: usize = 4 * 1024;

/// 常见打包产物子目录。
const COMMON_ARTIFACT_DIRS: &[&str] = &["target/release", "dist", "build", "out", "bin"];

/// 脚本解析来源。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PackageScriptSource {
    /// 显式用户配置脚本。
    UserConfig,
    /// 来自人工确认版 `docs/plan.md` 的 `## 打包脚本` 章节。
    PlanDoc,
    /// 按技术栈清单文件自动探测兜底。
    TechStackAuto(String),
}

impl PackageScriptSource {
    pub(crate) fn label(&self) -> String {
        match self {
            Self::UserConfig => "用户配置".to_string(),
            Self::PlanDoc => "docs/plan.md（人工确认版）".to_string(),
            Self::TechStackAuto(stack) => format!("技术栈自动兜底（{stack}）"),
        }
    }
}

/// 三层解析得到的打包命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedPackageScript {
    pub source: PackageScriptSource,
    pub command: String,
    pub working_dir: PathBuf,
}

/// 单个已核验的打包产物证据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PackageArtifactEvidence {
    /// 相对于执行工作目录的路径（正斜杠归一）。
    pub rel_path: String,
    /// SHA-256 十六进制摘要（小写 64 字符）。
    pub sha256: String,
    /// 字节大小（> 0）。
    pub size: u64,
    /// 若已复制到 `board/assets/` 并登记到 `asset` 表，则记录 `asset.ref_name`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_ref: Option<String>,
}

/// 步骤 6/8 打包产物清单（写入 `<project_dir>/docs/package_manifest.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PackageManifest {
    pub project_id: i64,
    pub skipped: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_source: Option<PackageScriptSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_dir: Option<String>,
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default)]
    pub artifacts: Vec<PackageArtifactEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    pub created_at_ms: i64,
}

/// 阶段 6 执行结果。
#[derive(Debug, Clone)]
pub(crate) enum PackageOutcome {
    /// 打包成功并核验通过（可进入阶段 7 集成验证）。
    Succeeded(PackageManifest),
    /// 无脚本且无已知构建清单 → 诚实跳过（仍可进入阶段 7 集成验证）。
    Skipped(PackageManifest),
    /// 重试后仍失败并已派生可见 `req_fix` 修复单（退回 `phase = Implementing`）。
    RoutedToFix { fix_issue: Issue, reason: String },
    /// 修复轮数耗尽，停车转人工。
    ExhaustedHuman { reason: String },
}

/// 命令执行快照（可被测试替换或直接调用真实 shell）。
#[derive(Debug, Clone)]
pub(crate) struct CommandRunOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// 三层打包脚本解析：
/// 1. `user_script` 非空 → `UserConfig`；
/// 2. `<project_dir>/docs/plan.md` 含 `## 打包脚本` → `PlanDoc`；
/// 3. 项目目录（优先 `code/`，否则根）技术栈清单探测 → `TechStackAuto`；
/// 4. 均未命中 → `None`（诚实跳过）。
pub(crate) fn resolve_package_script(
    project_dir: &Path,
    user_script: Option<&str>,
) -> Option<ResolvedPackageScript> {
    let default_work_dir = preferred_build_root(project_dir);

    if let Some(cmd) = user_script.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(ResolvedPackageScript {
            source: PackageScriptSource::UserConfig,
            command: cmd.to_string(),
            working_dir: default_work_dir,
        });
    }

    let plan_path = project_dir.join(PLAN_DOC_REL_PATH);
    if let Ok(plan_md) = std::fs::read_to_string(&plan_path)
        && let Some(cmd) = extract_package_script_from_plan_md(&plan_md)
    {
        return Some(ResolvedPackageScript {
            source: PackageScriptSource::PlanDoc,
            command: cmd,
            working_dir: default_work_dir,
        });
    }

    detect_tech_stack_script(&default_work_dir)
}

/// 优先返回 `<project_dir>/code`（若其存在且含常见构建清单），否则返回 `<project_dir>`。
fn preferred_build_root(project_dir: &Path) -> PathBuf {
    let code_dir = project_dir.join("code");
    if code_dir.is_dir() && has_any_manifest(&code_dir) {
        return code_dir;
    }
    project_dir.to_path_buf()
}

fn has_any_manifest(dir: &Path) -> bool {
    [
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
        "Makefile",
    ]
    .iter()
    .any(|name| dir.join(name).is_file())
}

/// 技术栈自动兜底脚本探测（只针对存在真实清单文件的标准生态）。
fn detect_tech_stack_script(work_dir: &Path) -> Option<ResolvedPackageScript> {
    if work_dir.join("Cargo.toml").is_file() {
        return Some(ResolvedPackageScript {
            source: PackageScriptSource::TechStackAuto("rust/cargo".to_string()),
            command: "cargo build --release".to_string(),
            working_dir: work_dir.to_path_buf(),
        });
    }

    let pkg_json = work_dir.join("package.json");
    if pkg_json.is_file()
        && let Ok(raw) = std::fs::read_to_string(&pkg_json)
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw)
        && v.get("scripts")
            .and_then(|s| s.get("build"))
            .and_then(|b| b.as_str())
            .is_some_and(|s| !s.trim().is_empty())
    {
        return Some(ResolvedPackageScript {
            source: PackageScriptSource::TechStackAuto("node/npm".to_string()),
            command: "npm run build".to_string(),
            working_dir: work_dir.to_path_buf(),
        });
    }

    if work_dir.join("pyproject.toml").is_file() {
        return Some(ResolvedPackageScript {
            source: PackageScriptSource::TechStackAuto("python/pyproject".to_string()),
            command: "python -m build".to_string(),
            working_dir: work_dir.to_path_buf(),
        });
    }

    if work_dir.join("go.mod").is_file() {
        return Some(ResolvedPackageScript {
            source: PackageScriptSource::TechStackAuto("go".to_string()),
            command: "go build ./...".to_string(),
            working_dir: work_dir.to_path_buf(),
        });
    }

    if work_dir.join("Makefile").is_file() {
        return Some(ResolvedPackageScript {
            source: PackageScriptSource::TechStackAuto("make".to_string()),
            command: "make".to_string(),
            working_dir: work_dir.to_path_buf(),
        });
    }

    None
}

/// 从打包脚本标准输出提取显式声明的 `ARTIFACT: <rel_path>` 行（大小写不敏感前缀）。
pub(crate) fn parse_declared_artifacts(stdout: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        let rest = trimmed
            .strip_prefix("ARTIFACT:")
            .or_else(|| trimmed.strip_prefix("artifact:"))
            .or_else(|| trimmed.strip_prefix("Artifact:"));
        if let Some(p) = rest.map(str::trim).filter(|s| !s.is_empty()) {
            let normalized = p.replace('\\', "/");
            if !out.contains(&normalized) {
                out.push(normalized);
            }
        }
    }
    out
}

/// 安全解析产物相对路径（拒绝绝对路径、`..` 穿越与路径逃逸出 `base_dir`）。
fn resolve_safe_artifact_path(base_dir: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() {
        return Err(format!("产物路径不允许使用绝对路径：{rel}"));
    }
    for comp in rel_path.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("产物路径存在越界成分：{rel}"));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    let joined = base_dir.join(rel_path);
    if !joined.exists() {
        return Err(format!("声明的打包产物不存在于磁盘：{rel}"));
    }
    let canon_base = std::fs::canonicalize(base_dir).unwrap_or_else(|_| base_dir.to_path_buf());
    let canon_file =
        std::fs::canonicalize(&joined).map_err(|e| format!("无法规范化产物路径 {rel}：{e}"))?;
    if !canon_file.starts_with(&canon_base) {
        return Err(format!("产物符号链接越界项目目录：{rel}"));
    }
    if !canon_file.is_file() {
        return Err(format!("声明的打包产物不是常规文件：{rel}"));
    }
    Ok(canon_file)
}

/// 机器证据核验：
/// - 若脚本通过 `ARTIFACT:` 声明了产物路径，逐个核验磁盘存在且字节数 > 0，任一缺失即 `Err`；
/// - 否则扫描常见产物目录（`target/release` / `dist` / `build` / `out` / `bin`）内本次构建产出的常规非空文件。
pub(crate) fn verify_package_artifacts(
    work_dir: &Path,
    started_at: SystemTime,
    stdout: &str,
) -> Result<Vec<PackageArtifactEvidence>, String> {
    let declared = parse_declared_artifacts(stdout);
    if !declared.is_empty() {
        let mut verified = Vec::with_capacity(declared.len());
        for rel in declared {
            let full = resolve_safe_artifact_path(work_dir, &rel)?;
            let meta =
                std::fs::metadata(&full).map_err(|e| format!("读取产物元数据失败 {rel}：{e}"))?;
            if meta.len() == 0 {
                return Err(format!("声明的打包产物为空文件（0 字节）：{rel}"));
            }
            let sha256 = nemesis_board::sha256_file(&full)?;
            verified.push(PackageArtifactEvidence {
                rel_path: rel,
                sha256,
                size: meta.len(),
                asset_ref: None,
            });
        }
        return Ok(verified);
    }

    // 未显式声明时：扫描常见构建产物目录中 mtime >= started_at - 2s 的常规非空文件。
    let threshold = started_at
        .checked_sub(Duration::from_secs(2))
        .unwrap_or(UNIX_EPOCH);
    let mut found = Vec::new();
    for dir_rel in COMMON_ARTIFACT_DIRS {
        let dir = work_dir.join(dir_rel);
        if !dir.is_dir() {
            continue;
        }
        collect_recent_artifacts(work_dir, &dir, threshold, 0, &mut found);
        if found.len() >= MAX_AUTO_DISCOVERED_ARTIFACTS {
            break;
        }
    }
    found.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(found)
}

fn collect_recent_artifacts(
    work_dir: &Path,
    dir: &Path,
    threshold: SystemTime,
    depth: usize,
    out: &mut Vec<PackageArtifactEvidence>,
) {
    if depth > 3 || out.len() >= MAX_AUTO_DISCOVERED_ARTIFACTS {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
    entries.sort();

    for path in entries {
        if out.len() >= MAX_AUTO_DISCOVERED_ARTIFACTS {
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if matches!(
                name,
                "deps" | "build" | "incremental" | ".fingerprint" | "examples"
            ) {
                continue;
            }
            collect_recent_artifacts(work_dir, &path, threshold, depth + 1, out);
            continue;
        }
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && matches!(
                ext,
                "d" | "rlib" | "rmeta" | "pdb" | "exp" | "lib" | "o" | "obj"
            )
        {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        if mtime < threshold {
            continue;
        }
        let Ok(rel) = path.strip_prefix(work_dir) else {
            continue;
        };
        let Ok(sha256) = nemesis_board::sha256_file(&path) else {
            continue;
        };
        out.push(PackageArtifactEvidence {
            rel_path: rel.to_string_lossy().replace('\\', "/"),
            sha256,
            size: meta.len(),
            asset_ref: None,
        });
    }
}

/// 树杀指令护栏（BUG-20261223-026）：`taskkill /T` 先枚举整棵树、收尾才
/// 下杀，护栏内中止指令 = 枚举未完成时整棵树杀被丢弃；护栏须容得下高
/// 负载下的指令运行时长。
const TREE_KILL_GUARD: Duration = Duration::from_secs(20);

/// 超时树杀（shell.rs `kill_child_tree` / background_registry::tree_kill`
/// 同款语义的同步形态）：Windows = `taskkill /T /F`（OS 级树遍历，无 PID
/// 重用窗口的收杀面由内核枚举整棵后代树）；Unix = 进程组 SIGKILL（配合
/// sh -c 的会话形态按 pid 组收）。尽力而为：[`TREE_KILL_GUARD`] 护栏
/// （try_wait 轮询），超护栏/失败不阻塞超时错误返回——调用方紧随的
/// `child.kill()` 兜底直杀包装 shell。同步上下文（std::process）无法复用
/// async 版，独立薄实现。
fn kill_package_tree(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    kill_tree_bounded(pid, tree_kill_command);
}

/// 树杀指令构造：Windows = `taskkill /T /F`（OS 级树遍历）+ CREATE_NO_WINDOW；
/// Unix = 进程组 SIGKILL。CREATE_NO_WINDOW 在 Windows 臂内应用——函数无外层
/// 绑定（外层 `mut` 在 Linux 面判 unused_mut；外层绑定再尾返回判 let_and_return）。
fn tree_kill_command(pid: u32) -> std::process::Command {
    if cfg!(windows) {
        let mut c = std::process::Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
        }
        c
    } else {
        let mut c = std::process::Command::new("kill");
        c.args(["-9", "--", &format!("-{pid}")]);
        c
    }
}

/// 同步有界树杀：指令进程最多等满 [`TREE_KILL_GUARD`]（try_wait 轮询）。
/// 指令构造经入参注入——回归锁以「先延迟再收杀」的慢替身钉护栏语义。
fn kill_tree_bounded(pid: u32, build_tree_kill: impl FnOnce(u32) -> std::process::Command) {
    let mut cmd = build_tree_kill(pid);
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    let mut guard = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return,
    };
    let deadline = std::time::Instant::now() + TREE_KILL_GUARD;
    while guard.try_wait().map(|s| s.is_none()).unwrap_or(false)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    if guard.try_wait().map(|s| s.is_none()).unwrap_or(true) {
        warn!(
            pid,
            guard_secs = TREE_KILL_GUARD.as_secs(),
            "树杀指令超护栏中止：整棵树可能未杀净（调用方直杀兜底只覆盖直接子进程）"
        );
    }
    let _ = guard.kill();
    let _ = guard.wait();
}

/// 执行单条打包命令（带墙钟超时与 Windows `CREATE_NO_WINDOW` 禁弹窗约束）。
pub(crate) fn run_package_command(
    working_dir: &Path,
    command: &str,
    timeout_secs: u64,
) -> Result<CommandRunOutput, String> {
    let mut cmd = if cfg!(windows) {
        // raw_arg/creation_flags 同源于 CommandExt（Windows）。
        #[cfg(windows)]
        use std::os::windows::process::CommandExt;
        let mut c = std::process::Command::new("cmd");
        c.arg("/C");
        // BUG-20261221-024：raw_arg 原样传串（anchor.rs / cc_hooks.rs 同型
        // 先例）——默认 argv 转义把内嵌引号变 `\"`，cmd 不认，带引号打包
        // 命令假 FAIL。
        #[cfg(windows)]
        c.raw_arg(command);
        #[cfg(not(windows))]
        c.arg(command);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            c.creation_flags(CREATE_NO_WINDOW);
        }
        c
    } else {
        let mut c = std::process::Command::new("sh");
        c.args(["-c", command]);
        c
    };

    cmd.current_dir(working_dir)
        // BUG-20261221-024：stdin 钉 null（anchor 同款）——读 stdin 的打包
        // 脚本在无人值守形态下会挂到超时。
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // BUG-20261221-024：env 凭据剥离（BUG-20261117-048 家族闸；anchor 同款
    // ）——打包命令是 LLM 起草产物，`%VAR%` 展开可经 stdout 摘要外泄凭据。
    let _stripped = nemesis_utils::env_sanitize::sanitize_command(&mut cmd);
    // 树杀前提：Unix 侧进程组（BUG-20261220-016；对齐 shell.rs
    // kill_child_tree 配套——`kill -9 -- -pid` 按进程组定向，子进程须是组长）。
    // process_group 是 CommandExt trait 方法，cfg(unix) 块内导入才可见
    // （commands/channel.rs 同款；漏导入 = Linux face E0599，BUG-20261222-011）。
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动打包命令进程失败（{command}）：{e}"))?;

    // 独立读取 stdout / stderr 线程防止大输出塞满管道死锁。读线程经
    // mpsc 回传（BUG-20261220-017，对齐 anchor.rs run_exec_anchor「exit
    // 后带超时回收」形态）——后台化孙进程持住管道写端时读线程等 EOF
    // 不到，裸 join() 会无限阻塞，超时契约被正常退出路径绕过。
    // BUG-20261221-024：有界读循环（anchor 同款丢头保尾）——超长构建日志
    // 不再整段驻留内存；ARTIFACT: 声明行在脚本末尾，保尾不伤标记契约。
    let (out_tx, out_rx) = std::sync::mpsc::channel::<String>();
    let (err_tx, err_rx) = std::sync::mpsc::channel::<String>();
    let stdout_pipe = child.stdout.take();
    let _stdout_handle = std::thread::spawn(move || {
        let _ = out_tx.send(bounded_pipe_capture(stdout_pipe.map(|p| Box::new(p) as _)));
    });
    let stderr_pipe = child.stderr.take();
    let _stderr_handle = std::thread::spawn(move || {
        let _ = err_tx.send(bounded_pipe_capture(stderr_pipe.map(|p| Box::new(p) as _)));
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs.max(5));
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    timed_out = true;
                    // 树杀先行（BUG-20261220-016；shell.rs kill_child_tree
                    // 同款语义）：打包命令经 cmd /C / sh -c 包装，真实工作
                    // 进程（npm/node、cargo/rustc）是孙进程——只杀直接子进程
                    // 会留下孤儿工作树（持文件锁 → 重试轮撞 Windows sharing
                    // violation 烧尽预算假停车；残留孙进程写产物还污染重试
                    // 轮的 mtime 证据面）。
                    kill_package_tree(Some(child.id()));
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(format!("等待打包命令退出失败：{e}"));
            }
        }
    };

    // 排水回收（BUG-20261220-017）：2s 宽限/流，到点诚实放弃（对齐
    // anchor.rs「孙进程占住管道时诚实放弃，不阻塞」语义）。超时臂同样
    // 受益：taskkill 留下韧性孙进程时读线程仍有界。放弃即丢弃管道内
    // 未 EOF 的残余输出（anchor 同款边界），stderr 注记指明不完整。
    let drain_grace = Duration::from_secs(2);
    let out_res = out_rx.recv_timeout(drain_grace);
    let err_res = err_rx.recv_timeout(drain_grace);
    let stdout = out_res.clone().unwrap_or_default();
    let mut stderr = err_res.clone().unwrap_or_default();
    if out_res.is_err() || err_res.is_err() {
        stderr.push_str("\n[打包命令输出排水超宽限：后台子进程仍占住管道，输出可能不完整]");
    }
    let exit_code = if timed_out {
        -1
    } else {
        status.and_then(|s| s.code()).unwrap_or(-1)
    };

    Ok(CommandRunOutput {
        exit_code,
        stdout,
        stderr,
        timed_out,
    })
}

/// BUG-20261221-024：有界管道捕获（anchor.rs `spawn_pipe_reader` 同款丢头
/// 保尾 1MiB 上限）——超长构建日志不整段驻留内存；`ARTIFACT:` 声明行在
/// 脚本末尾，保尾不伤标记契约（标记被裁时 `verify_package_artifacts`
/// 回落磁盘 mtime 扫描）。
fn bounded_pipe_capture(pipe: Option<Box<dyn std::io::Read + Send>>) -> String {
    const PIPE_CAPTURE_CAP_BYTES: usize = 1 << 20;
    let mut buf = std::collections::VecDeque::new();
    if let Some(mut p) = pipe {
        use std::io::Read;
        let mut chunk = [0u8; 8192];
        loop {
            match p.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    buf.extend(&chunk[..n]);
                    if buf.len() > PIPE_CAPTURE_CAP_BYTES {
                        let drop = buf.len() - PIPE_CAPTURE_CAP_BYTES;
                        buf.drain(..drop);
                    }
                }
            }
        }
    }
    String::from_utf8_lossy(buf.make_contiguous()).to_string()
}

/// 统计项目已派生的 `req_fix` 修复单总数（用于预算封顶）。
pub(crate) fn count_project_fix_rounds(
    deps: &BoardReviewDeps,
    project_id: i64,
) -> Result<usize, String> {
    let issues = deps.store.list_issues(&IssueFilter {
        project_id: Some(project_id),
        ..Default::default()
    })?;
    Ok(issues
        .iter()
        .filter(|i| {
            i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == REQ_FIX_ORIGIN_TYPE)
        })
        .count())
}

/// 派生可见开发修复单（`origin_type = req_fix`，`required_profession = Some("dev")`）并自动派发。
///
/// 步骤 6/8（验证构建）与步骤 7/8（集成验证）失败共用同一入口与同一轮次封顶；
/// `from_step` 为回流发起的步骤号（6 或 7），phase 退回与档案时间线回流事件经
/// [`super::steps::retreat_to_step5`] 单点收口。修复单是步骤 5（迭代实现）的
/// 工单：parent 挂步骤 5 固定步骤单（拍板：步骤单创建子 issue 干活），缺席
/// 回落伞单。
pub(crate) fn spawn_dev_fix_issue(
    deps: &BoardReviewDeps,
    project: &Project,
    source_stage: &str,
    from_step: u8,
    title_suffix: &str,
    diagnostic_body: &str,
) -> Result<Result<Issue, String>, String> {
    let system = Actor::system("board");
    let umbrella = ensure_umbrella_issue(&deps.store, project, &system)?;
    let fix_parent = super::step_issues::find_step_issue(&deps.store, project.id, 5)
        .ok()
        .flatten()
        .map(|s5| s5.id)
        .unwrap_or(umbrella.id);
    let used_rounds = count_project_fix_rounds(deps, project.id)?;
    if used_rounds >= MAX_FIX_ROUNDS {
        let stop_msg = format!(
            "🛑 需求开发流程：项目修复轮数已达上限（{used_rounds}/{MAX_FIX_ROUNDS}），\
             {source_stage}仍未通过，已停止自动回流并保持在步骤 5/8（迭代实现），请人工介入排查。\n\n\
             最新失败诊断：\n{diagnostic_body}"
        );
        super::steps::retreat_to_step5(
            &deps.store,
            project.id,
            from_step,
            &format!("修复预算耗尽（{used_rounds}/{MAX_FIX_ROUNDS}），停车转人工"),
        );
        let _ = deps.store.add_comment(NewComment {
            issue_id: fix_parent,
            author: system,
            content: stop_msg.clone(),
            parent_id: None,
            ctype: CommentType::System,
        });
        return Ok(Err(stop_msg));
    }

    let next_round = used_rounds + 1;
    super::steps::retreat_to_step5(
        &deps.store,
        project.id,
        from_step,
        &format!("未通过，退回迭代实现（第 {next_round}/{MAX_FIX_ROUNDS} 轮修复）"),
    );

    let mut meta = BTreeMap::new();
    meta.insert("source_stage".to_string(), source_stage.to_string());
    meta.insert("round".to_string(), next_round.to_string());

    let description = format!(
        "## 来源\n\n来自需求开发流程 `{source_stage}` 自动回流（第 {next_round}/{MAX_FIX_ROUNDS} 轮修复）。\n\n\
         ## 失败诊断与必须修复的问题\n\n{diagnostic_body}\n\n\
         ## 修复与交付要求\n\n\
         1. 在项目目录定位根因并完成修复；\n\
         2. 本地复现并验证上述失败命令/验收场景已全部通过；\n\
         3. 交付时给出修改文件清单、执行的验证命令及完整退出码与关键输出。"
    );

    let fix_issue = deps.store.create_issue(NewIssue {
        title: format!(
            "缺陷修复（第 {next_round} 轮，{title_suffix}）：{}",
            project.name
        ),
        description,
        priority: nemesis_board::models::priority::HIGH,
        creator: system.clone(),
        project_id: Some(project.id),
        parent_issue_id: Some(fix_parent),
        required_profession: Some("dev".to_string()),
        acceptance_criteria: Some(format!(
            "修复 {source_stage} 报告的全部失败项，重新构建/验证退出码为 0 并提供可核验输出。"
        )),
        origin: Some(TaskOrigin {
            origin_type: REQ_FIX_ORIGIN_TYPE.to_string(),
            origin_id: format!("project:{}:fix:{}", project.id, next_round),
            origin_meta: meta,
        }),
        ..Default::default()
    })?;

    let _ = deps.store.add_comment(NewComment {
        issue_id: fix_parent,
        author: system.clone(),
        content: format!(
            "🔧 {source_stage}未通过，已退回步骤 5/8（迭代实现）并创建可见修复单 {}（第 {next_round}/{MAX_FIX_ROUNDS} 轮，职能 dev，挂本单）。",
            fix_issue.number
        ),
        parent_id: None,
        ctype: CommentType::System,
    });

    match nemesis_workflow_core::dispatch::dispatch_subissue_auto_core(
        nemesis_web::handlers::board::live_board_config().as_ref(),
        &deps.store,
        &nemesis_web::handlers::board::matcher_candidates(&deps.store, &deps.cluster),
        &|t: &str| {
            nemesis_web::handlers::board::resolve_remote_backend(
                t,
                Some(&deps.cluster),
                &deps.store,
            )
        },
        &nemesis_web::handlers::experts::live_experts_roster(),
        fix_issue.id,
        &system,
        true,
    ) {
        Ok(Some(res)) => info!(
            "[ReqDev] 项目 {} 修复单 {} 已自动派发 → {}",
            project.id,
            fix_issue.number,
            res.get("target").and_then(|v| v.as_str()).unwrap_or("?")
        ),
        Ok(None) => warn!(
            "[ReqDev] 项目 {} 修复单 {} 暂未匹配到 dev 节点，等待后续补派",
            project.id, fix_issue.number
        ),
        Err(e) => warn!(
            "[ReqDev] 项目 {} 修复单 {} 自动派发返回错误：{e}",
            project.id, fix_issue.number
        ),
    }

    Ok(Ok(fix_issue))
}

/// 将已核验产物复制到 `<workspace>/board/assets/` 并经 `register_asset` 登记索引。
fn register_verified_artifacts(
    deps: &BoardReviewDeps,
    project_id: i64,
    umbrella_id: i64,
    work_dir: &Path,
    artifacts: &mut [PackageArtifactEvidence],
) {
    let assets_dir = deps.workspace.join("board").join("assets");
    if std::fs::create_dir_all(&assets_dir).is_err() {
        return;
    }
    for (idx, art) in artifacts.iter_mut().enumerate() {
        if art.size > MAX_ASSET_COPY_BYTES {
            continue;
        }
        let src = work_dir.join(&art.rel_path);
        if !src.is_file() {
            continue;
        }
        let base_name = Path::new(&art.rel_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("artifact.bin");
        let raw_ref = format!("reqdev-p{project_id}-{idx}-{base_name}");
        let safe_ref = sanitize_single_segment_ref(&raw_ref);
        if nemesis_board::sanitize_asset_ref(&safe_ref).is_err() {
            continue;
        }
        let dest = assets_dir.join(&safe_ref);
        if std::fs::copy(&src, &dest).is_ok()
            && deps
                .store
                .register_asset(NewAsset {
                    ref_name: safe_ref.clone(),
                    origin_issue: Some(umbrella_id),
                    sha256: art.sha256.clone(),
                    size: art.size as i64,
                })
                .is_ok()
        {
            art.asset_ref = Some(safe_ref);
        }
    }
}

/// 将清单 JSON 落盘到 `<project_dir>/docs/package_manifest.json`，并同步登记到 `board/assets/`。
/// 返回清单文件是否真实落盘（BUG-20261221-025：出包评论的「清单已落盘」
/// 断言以真实写盘结果为准；序列化/写盘失败 warn 留痕不再静默吞掉）。
fn persist_manifest(
    deps: &BoardReviewDeps,
    project_dir: &Path,
    umbrella_id: i64,
    manifest: &PackageManifest,
) -> bool {
    let Ok(pretty) = serde_json::to_string_pretty(manifest) else {
        warn!(
            "[ReqDev] 项目 {} 清单序列化失败，清单未落盘",
            manifest.project_id
        );
        return false;
    };
    let manifest_path = project_dir.join(PACKAGE_MANIFEST_REL_PATH);
    // BUG-20261221-025：清单走原子写（tmp+sync+rename，失败清理）——
    // 半截清单 = 后续验证/档案环节的证据面静默损坏。
    if let Err(e) = nemesis_utils::write_file_atomic(
        &manifest_path.to_string_lossy(),
        format!("{pretty}\n").as_bytes(),
        0o600,
    ) {
        warn!(
            "[ReqDev] 项目 {} 清单落盘失败（{}）：{e}",
            manifest.project_id,
            manifest_path.display()
        );
        return false;
    }

    let assets_dir = deps.workspace.join("board").join("assets");
    if std::fs::create_dir_all(&assets_dir).is_ok() {
        let ref_name = format!("reqdev-p{}-package-manifest.json", manifest.project_id);
        if nemesis_board::sanitize_asset_ref(&ref_name).is_ok() {
            let dest = assets_dir.join(&ref_name);
            if std::fs::write(&dest, pretty.as_bytes()).is_ok()
                && let Ok(sha) = nemesis_board::sha256_file(&dest)
            {
                let _ = deps.store.register_asset(NewAsset {
                    ref_name,
                    origin_issue: Some(umbrella_id),
                    sha256: sha,
                    size: pretty.len() as i64,
                });
            } else {
                warn!(
                    "[ReqDev] 项目 {} 清单副本登记 board/assets 失败（索引缺条，主清单不受影响）",
                    manifest.project_id
                );
            }
        }
    }
    true
}

/// 仅对「独立于主 workspace 的项目目录」执行封存提交（严禁对主 workspace `git add -A`）。
fn maybe_seal_project_dir(
    deps: &BoardReviewDeps,
    project_dir: &Path,
    umbrella: &Issue,
    artifact_count: usize,
) -> Option<String> {
    let canon_ws =
        std::fs::canonicalize(&deps.workspace).unwrap_or_else(|_| deps.workspace.clone());
    let canon_proj =
        std::fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
    if canon_proj == canon_ws {
        warn!("[ReqDev] 项目目录与主 workspace 相同，拒绝执行步骤 6/8 git 封存提交");
        return None;
    }

    let summary = format!("步骤 6/8（验证构建）出包完成（核验产物 {artifact_count} 项）");
    let req = nemesis_workflow_core::seal::SealRequest {
        exec_root: project_dir,
        issue_number: &umbrella.number,
        issue_title: &umbrella.title,
        summary: &summary,
        worker: "requirement-dev/package",
    };
    match nemesis_workflow_core::seal::seal_delivery_commit_core(&deps.store, umbrella.id, &req) {
        Ok(Some(outcome)) => Some(outcome.commit_sha),
        Ok(None) => None,
        Err(e) => {
            warn!("[ReqDev] 步骤 6/8 封存提交失败（不阻断验证推进）：{e}");
            None
        }
    }
}

/// 执行阶段 6 出包节点主逻辑（生产路径使用真实 shell 执行器；测试可注入执行器）。
pub(crate) fn run_package_stage(
    deps: &BoardReviewDeps,
    project_id: i64,
    user_script: Option<&str>,
) -> Result<PackageOutcome, String> {
    run_package_stage_with_runner(deps, project_id, user_script, |work_dir, cmd| {
        run_package_command(work_dir, cmd, PACKAGE_SCRIPT_TIMEOUT_SECS)
    })
}

/// 可注入命令执行器的阶段 6 出包内核（生产与单测同源）。
pub(crate) fn run_package_stage_with_runner<F>(
    deps: &BoardReviewDeps,
    project_id: i64,
    user_script: Option<&str>,
    mut runner: F,
) -> Result<PackageOutcome, String>
where
    F: FnMut(&Path, &str) -> Result<CommandRunOutput, String>,
{
    let project = deps.store.get_project(project_id)?;
    let system = Actor::system("board");
    let umbrella = ensure_umbrella_issue(&deps.store, &project, &system)?;
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    // 推进步骤 6/8（验证构建）：步骤 5 完成留痕 + 进入步骤 6（phase 经 steps
    // 单点收口；重启恢复重入时 phase 已是 packaging，幂等跳过留痕）。
    super::steps::complete_step5_enter_step6(&deps.store, project.id, "执行打包脚本并核验产物");

    // 出包结果落点 = 步骤 6 固定步骤单（拍板：步骤单创建子 issue 干活、
    // 结果返回步骤单；缺席回落伞单）。
    let step6_host = super::step_issues::find_step_issue(&deps.store, project.id, 6)
        .ok()
        .flatten()
        .map(|s6| s6.id)
        .unwrap_or(umbrella.id);

    let Some(dir_str) = project
        .directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        let reason = "项目未配置本地目录，无法定位打包脚本与制品——诚实跳过步骤 6/8（验证构建）出包"
            .to_string();
        let manifest = PackageManifest {
            project_id: project.id,
            skipped: true,
            skip_reason: Some(reason.clone()),
            script_source: None,
            command: None,
            working_dir: None,
            exit_code: 0,
            artifacts: Vec::new(),
            commit_sha: None,
            created_at_ms: now_ms,
        };
        let _ = deps.store.add_comment(NewComment {
            issue_id: step6_host,
            author: system,
            content: format!("ℹ 步骤 6/8（验证构建）：{reason}，直接进入步骤 7/8（集成验证）。"),
            parent_id: None,
            ctype: CommentType::System,
        });
        return Ok(PackageOutcome::Skipped(manifest));
    };

    let project_dir = PathBuf::from(dir_str);
    let Some(resolved) = resolve_package_script(&project_dir, user_script) else {
        let reason =
            "未配置打包脚本、docs/plan.md 无打包命令，且未探测到已知技术栈构建清单——诚实跳过步骤 6/8（验证构建）出包"
                .to_string();
        let manifest = PackageManifest {
            project_id: project.id,
            skipped: true,
            skip_reason: Some(reason.clone()),
            script_source: None,
            command: None,
            working_dir: Some(project_dir.to_string_lossy().to_string()),
            exit_code: 0,
            artifacts: Vec::new(),
            commit_sha: None,
            created_at_ms: now_ms,
        };
        persist_manifest(deps, &project_dir, umbrella.id, &manifest);
        let _ = deps.store.add_comment(NewComment {
            issue_id: step6_host,
            author: system,
            content: format!("ℹ 步骤 6/8（验证构建）：{reason}，直接进入步骤 7/8（集成验证）。"),
            parent_id: None,
            ctype: CommentType::System,
        });
        return Ok(PackageOutcome::Skipped(manifest));
    };

    // 首次执行 + 最多 PACKAGE_MAX_TRANSIENT_RETRIES 次自动重试。
    let total_attempts = 1 + PACKAGE_MAX_TRANSIENT_RETRIES;
    let mut last_failure = String::new();

    for attempt in 1..=total_attempts {
        if deps.estop.is_engaged() {
            return Err("急停已激活，中止阶段 6 出包".to_string());
        }
        let started_at = SystemTime::now();
        let run_res = runner(&resolved.working_dir, &resolved.command);
        match run_res {
            Ok(out) if !out.timed_out && out.exit_code == 0 => {
                match verify_package_artifacts(&resolved.working_dir, started_at, &out.stdout) {
                    Ok(mut artifacts) => {
                        register_verified_artifacts(
                            deps,
                            project.id,
                            umbrella.id,
                            &resolved.working_dir,
                            &mut artifacts,
                        );
                        let commit_sha =
                            maybe_seal_project_dir(deps, &project_dir, &umbrella, artifacts.len());
                        let manifest = PackageManifest {
                            project_id: project.id,
                            skipped: false,
                            skip_reason: None,
                            script_source: Some(resolved.source.clone()),
                            command: Some(resolved.command.clone()),
                            working_dir: Some(resolved.working_dir.to_string_lossy().to_string()),
                            exit_code: 0,
                            artifacts: artifacts.clone(),
                            commit_sha: commit_sha.clone(),
                            created_at_ms: now_ms,
                        };
                        // BUG-20261221-025：评论的「清单已落盘」断言以真实
                        // 写盘结果为准，失败臂诚实注记不再无条件宣称。
                        let manifest_written =
                            persist_manifest(deps, &project_dir, umbrella.id, &manifest);
                        let manifest_note = if manifest_written {
                            format!("清单已落盘 `{PACKAGE_MANIFEST_REL_PATH}`")
                        } else {
                            "⚠ 清单落盘失败（详情见网关日志），出包产物在但清单证据缺失".to_string()
                        };

                        let art_summary = if artifacts.is_empty() {
                            "命令退出码 0（未显式声明独立制品文件）".to_string()
                        } else {
                            artifacts
                                .iter()
                                .map(|a| {
                                    format!(
                                        "- `{}`（{} 字节，sha256: `{}`）",
                                        a.rel_path,
                                        a.size,
                                        &a.sha256[..12.min(a.sha256.len())]
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n")
                        };
                        let sha_line = commit_sha
                            .as_deref()
                            .map(|s| format!("\n封存提交：`{}`", &s[..8.min(s.len())]))
                            .unwrap_or_default();
                        let _ = deps.store.add_comment(NewComment {
                            issue_id: step6_host,
                            author: system,
                            content: format!(
                                "📦 步骤 6/8（验证构建）出包成功（来源：{}，命令：`{}`，第 {attempt} 次尝试）。\n{}\
                                 {sha_line}\n{manifest_note}。",
                                resolved.source.label(),
                                resolved.command,
                                art_summary
                            ),
                            parent_id: None,
                            ctype: CommentType::System,
                        });
                        return Ok(PackageOutcome::Succeeded(manifest));
                    }
                    Err(verify_err) => {
                        last_failure = format!(
                            "第 {attempt}/{total_attempts} 次打包命令退出码为 0，但机器产物核验失败：\n\
                             - 命令：`{}`\n- 错误：{verify_err}\n- stdout 摘要：\n```\n{}\n```",
                            resolved.command,
                            tail_utf8(&out.stdout, MAX_CMD_OUTPUT_BYTES)
                        );
                        warn!("[ReqDev] 项目 {} {last_failure}", project.id);
                    }
                }
            }
            Ok(out) => {
                let kind = if out.timed_out {
                    format!("执行超时（>{PACKAGE_SCRIPT_TIMEOUT_SECS}s）")
                } else {
                    format!("非零退出码 {}", out.exit_code)
                };
                last_failure = format!(
                    "第 {attempt}/{total_attempts} 次打包失败（{kind}）：\n\
                     - 命令：`{}`\n- 工作目录：`{}`\n- stderr 摘要：\n```\n{}\n```\n\
                     - stdout 摘要：\n```\n{}\n```",
                    resolved.command,
                    resolved.working_dir.display(),
                    tail_utf8(&out.stderr, MAX_CMD_OUTPUT_BYTES),
                    tail_utf8(&out.stdout, MAX_CMD_OUTPUT_BYTES)
                );
                warn!(
                    "[ReqDev] 项目 {} 步骤 6/8 打包失败（第 {attempt} 次）：{kind}",
                    project.id
                );
            }
            Err(spawn_err) => {
                last_failure = format!(
                    "第 {attempt}/{total_attempts} 次打包进程启动失败：\n- 命令：`{}`\n- 错误：{spawn_err}",
                    resolved.command
                );
                warn!("[ReqDev] 项目 {} {last_failure}", project.id);
            }
        }
    }

    // 全部尝试失败 → 派生可见开发修复单（或超预算停车转人工）。
    match spawn_dev_fix_issue(
        deps,
        &project,
        "步骤 6/8（验证构建）",
        6,
        "出包失败",
        &last_failure,
    )? {
        Ok(fix_issue) => Ok(PackageOutcome::RoutedToFix {
            fix_issue,
            reason: last_failure,
        }),
        Err(stop_msg) => Ok(PackageOutcome::ExhaustedHuman { reason: stop_msg }),
    }
}

/// 将任意名称清洗为 `sanitize_asset_ref` 允许的单段安全文件名（`[A-Za-z0-9._-]`）。
fn sanitize_single_segment_ref(raw: &str) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() || s.starts_with('.') {
        s.insert(0, 'a');
    }
    if s.len() > 96 {
        s.truncate(96);
    }
    s
}

/// 取文本尾部（UTF-8 字符边界安全，用于 stderr/stdout 诊断摘要）。
pub(crate) fn tail_utf8(s: &str, max_bytes: usize) -> String {
    let trimmed = s.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    let mut start = trimmed.len().saturating_sub(max_bytes);
    while start < trimmed.len() && !trimmed.is_char_boundary(start) {
        start += 1;
    }
    format!("…(已截断前部)…\n{}", &trimmed[start..])
}

/// 检查项目下是否存在活跃未终态的 `req_fix` 修复单（防并发重复建单）。
#[allow(dead_code)]
pub(crate) fn has_active_fix_issue(
    deps: &BoardReviewDeps,
    project_id: i64,
) -> Result<bool, String> {
    let issues = deps.store.list_issues(&IssueFilter {
        project_id: Some(project_id),
        ..Default::default()
    })?;
    Ok(issues.iter().any(|i| {
        i.origin
            .as_ref()
            .is_some_and(|o| o.origin_type == REQ_FIX_ORIGIN_TYPE)
            && !matches!(i.status, IssueStatus::Done | IssueStatus::Cancelled)
    }))
}

/// 重启恢复（步骤 6/8 验证构建段）：`phase = Packaging` 的项目重启后重跑出包
///（幂等——命令重入安全；清单/资产登记均 upsert）。活跃 `req_fix` 在场时
/// 跳过（修复回流进行中，等修复收口再由 `on_subtasks_complete` 复跑）。
pub(crate) fn recover_packaging(deps: &BoardReviewDeps) {
    let Ok(projects) = deps.store.list_projects() else {
        return;
    };
    for project in projects
        .into_iter()
        .filter(|p| p.project_type == nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV)
        .filter(|p| p.phase == ProjectPhase::Packaging.as_str())
        .filter(|p| !super::steps::is_terminal_project_status(&p.status))
    {
        if has_active_fix_issue(deps, project.id).unwrap_or(false) {
            continue;
        }
        match run_package_stage(deps, project.id, None) {
            Ok(PackageOutcome::Succeeded(_)) | Ok(PackageOutcome::Skipped(_)) => {
                if let Err(e) = super::integration_verify::enter_integration_verify(
                    deps,
                    project.id,
                    Some("重启恢复：复跑出包后进入"),
                ) {
                    warn!("[ReqDev] 恢复：项目 {} 进入集成验证失败：{e}", project.id);
                }
            }
            Ok(PackageOutcome::RoutedToFix { fix_issue, .. }) => warn!(
                "[ReqDev] 恢复：项目 {} 出包失败已回流修复单 {}",
                project.id, fix_issue.number
            ),
            Ok(PackageOutcome::ExhaustedHuman { .. }) => {}
            Err(e) => warn!("[ReqDev] 恢复：项目 {} 出包节点执行失败：{e}", project.id),
        }
    }
}

#[cfg(test)]
#[path = "package_tests.rs"]
mod package_tests;
