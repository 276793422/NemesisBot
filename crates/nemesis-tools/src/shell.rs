//! Shell command execution tool with safety validation.
//!
//! Features regex-based deny patterns, Windows command preprocessing,
//! workspace path guarding, allowlist mode, and output truncation.

use crate::registry::Tool;
use crate::types::ToolResult;
use async_trait::async_trait;
use nemesis_path::paths::canonicalize_for_compare;
use regex::Regex;
use std::path::PathBuf;
use std::time::Duration;

/// Maximum output length before truncation.
const MAX_OUTPUT_LEN: usize = 10_000;

/// Head/tail budget within MAX_OUTPUT_LEN when truncating (the marker takes
/// the rest). Head+tail instead of head-only: shell errors (compiler
/// diagnostics, stack traces) cluster at the END of output, so a head-only
/// cut hides exactly what the model needs. This local truncation matches the
/// unified prune semantics (head + marker + tail) implemented in
/// `nemesis-agent::prune` (which handles the >8192-char tier for ALL tools
/// at the loop level); this shell-local, tighter bound is kept as defense in
/// depth for paths that bypass the loop-level prune. Also fixes a latent
/// multi-byte panic: the old implementation byte-sliced, which panics on
/// Chinese output straddling the boundary (see the str-slice-multibyte-panic
/// incident class).
const TRUNCATE_HEAD_CHARS: usize = 4000;
const TRUNCATE_TAIL_CHARS: usize = 4000;

/// Resolve a POSIX shell interpreter name (`bash` / `sh`) to a real
/// executable on Windows; identity elsewhere.
///
/// 【 CI 首跑实证】Windows 系统 PATH 中 `System32` 恒排最前，
/// `Command::new("bash")` 命中的是 `C:\Windows\System32\bash.exe`（WSL
/// launcher）。WSL feature 已启用但**未装任何 Linux 发行版**时（GitHub
/// windows-2025 runner 镜像即此形态；装了 Docker Desktop 但没装发行版的
/// 用户机器同此），该 launcher 打印提示后 exit 1 且 stderr 为空——脚本
/// 执行表现为 "Script exited with code 1" 的静默失败。而 Git for Windows
/// 的 bash 在 `Git\bin`（安装器只把 `Git\cmd` 加入 PATH，且排在 System32
/// 之后），PATH 解析永远够不到它。
///
/// 修法：按序探测 Git for Windows / MSYS2 的标准安装路径（`ProgramFiles`
/// 环境变量驱动，不硬编码盘符），命中即返回绝对路径；全部未命中时原样
/// 返回（保持 PATH 语义，不引入行为回归）。已接入调用方：workflow
/// script 节点（全部四条车道）+ agent `run_script` 工具。
pub fn resolve_posix_shell_path(interpreter: &str) -> String {
    // 两个 cfg 块互斥，各自独占尾表达式位置（不能写成两个 return，
    // 否则另一平台报 needless_return / unused import—— 远端实测）。
    #[cfg(not(windows))]
    {
        // Linux/macOS：PATH 上的 bash/sh 就是真 shell，无需修补。
        interpreter.to_string()
    }
    #[cfg(windows)]
    {
        // 只修补 PATH 解析不可靠的 POSIX shell；python/node/cmd/powershell
        // 的 PATH 由各自安装器维护，不在此劫持。绝对路径原样放行（幂等，
        // 兼容调用方已解析过的场景）。
        if (interpreter != "bash" && interpreter != "sh")
            || std::path::Path::new(interpreter).is_absolute()
        {
            return interpreter.to_string();
        }
        let exe = format!("{interpreter}.exe");
        let mut dirs: Vec<PathBuf> = Vec::new();
        if let Ok(pf) = std::env::var("ProgramFiles") {
            let pf = PathBuf::from(pf);
            dirs.push(pf.join(r"Git\bin"));
            dirs.push(pf.join(r"Git\usr\bin"));
        }
        if let Ok(pf86) = std::env::var("ProgramFiles(x86)") {
            dirs.push(PathBuf::from(pf86).join(r"Git\bin"));
        }
        dirs.push(PathBuf::from(r"C:\msys64\usr\bin"));
        for dir in &dirs {
            let candidate = dir.join(&exe);
            if candidate.is_file() {
                return candidate.to_string_lossy().into_owned();
            }
        }
        // 未命中：保持 PATH 语义（用户可能自装了 bash，或有可用 WSL 发行版）
        interpreter.to_string()
    }
}

/// 内置 exec deny 词条（**单一真相源**，2026-11-20 危险闸元数据化）。
///
/// 【核实 2026-11-08】生产 `exec` 工具走 `nemesis-agent::loop_tools` 版
/// 实现（本 crate 的 `ShellTool` 当前无生产注册路径，见其结构体注记）。
/// deny 词表必须跨两处实现同源——否则「词表防线在生产路径上长什么样」
/// 出现两套答案。公开供 loop_tools 侧引用；本 crate 的
/// `default_deny_patterns()` 亦从此投影。
/// 这些模式镜像 Go 版 `defaultDenyPatterns`。
///
/// 元数据字段（2026-11-20 危险闸页面）：
/// - `name`：稳定标识（`tools.exec.deny_disabled` 按 name 关条目；全表
///   唯一，改名 = 破坏用户已保存的关闭配置，视同破坏性变更）；
/// - `category`/`severity`：前端危险闸页呈现用（值域钉死在测试）；
/// - `reason`：一句话人话（拒绝消息 + 前端说明列直接呈现）；
/// - `pattern`：原正则（迁移不改语义，历史命中行为逐字节不变）。
#[derive(Debug, Clone, Copy)]
pub struct DenyEntry {
    pub name: &'static str,
    pub category: &'static str,
    pub severity: &'static str,
    pub reason: &'static str,
    pub pattern: &'static str,
}

/// 内置 deny 词条表（45 条）。
pub const DEFAULT_EXEC_DENY_ENTRIES: &[DenyEntry] = &[
    // -- Destructive file operations --------------------------------------
    DenyEntry {
        name: "rm_recursive_force",
        category: "destructive",
        severity: "high",
        reason: "递归或强制删除文件（rm -r/-f/--recursive/--force）",
        // BUG-20261201-122：补长选项分支——旧 `\brm\s+-[rf]{1,2}\b` 只认
        // 短选项，`rm --recursive --force /` 整体漏检。
        pattern: r"\brm\s+(-[rf]{1,2}\b|--(recursive|force)\b)",
    },
    DenyEntry {
        name: "del_force_quiet",
        category: "destructive",
        severity: "high",
        reason: "Windows 强制、静默或递归删除（del /f /q /s，旗标任意位置）",
        // BUG-20261201-122：旗标任意位置——旧 `\bdel\s+/[fq]\b` 要求旗标
        // 紧跟 del，`del /s /f /q`（首旗标 /s）/ `del *.* /s /q`（通配
        // 先行）/ `del x.txt /f`（后置旗标）全部漏检；/s（递归删除）与
        // rmdir /s 同级危险，一并纳入。非贪婪桥接保证 flag 令牌内命中
        // （`/file` 的 /f 后无词边界不误伤）；Rust regex 线性时间无回溯
        // 爆炸。del 非 POSIX 命令，路径形假阳性（如 del /q/x）在 deny
        // 表方向上宁可错拦。
        pattern: r"\bdel\s+.*?/[fqs]\b",
    },
    DenyEntry {
        name: "rmdir_tree",
        category: "destructive",
        severity: "high",
        reason: "Windows 递归删除目录树（rmdir /s，旗标任意位置）",
        // BUG-20261201-122 同族：旧 `\brmdir\s+/s\b` 对 `rmdir /q /s`
        // （/q 打头）漏检。`/s` 后跟其他词字符（如 /somedir）无词边界
        // 不误伤；无 /s 的 rmdir 只删空目录，保持放行。
        pattern: r"\brmdir\s+.*?/s\b",
    },
    DenyEntry {
        name: "disk_format",
        category: "destructive",
        severity: "high",
        reason: "磁盘格式化或分区工具（format/mkfs/diskpart）",
        // 语义单一真相源：nemesis_types::danger_patterns（format 必须带
        // 盘符目标——`--format json` / `git format-patch` / `npm run
        // format` 等旗标/子串形态放行）。旧 `\b(format|mkfs|diskpart)\b\s`
        // 曾把 `nemesisbot run "任务" --format json` 假阳性硬拦（`-`→`f`
        // 恰是词边界），且 `\bmkfs\b\s` 拦不住 `mkfs.ext4`（`.` 破坏
        // `\s`）、`\bdiskpart\b\s` 拦不住裸 `diskpart`——统一后两漏检
        // 修正（安全向）。跨层 drift 由 nemesis-agent
        // tests/disk_format_drift_tests.rs 钉死。
        pattern: nemesis_types::danger_patterns::DISK_FORMAT_FAMILY,
    },
    DenyEntry {
        name: "dd_raw_write",
        category: "destructive",
        severity: "high",
        reason: "dd 裸写设备或镜像（dd if=）",
        pattern: r"\bdd\s+if=",
    },
    DenyEntry {
        name: "dd_block_device",
        category: "destructive",
        severity: "high",
        reason: "dd 直写块设备（of= 指向 /dev 块设备族或 Windows 物理盘）",
        // B48 五形态批次：既有 dd_raw_write 只认 if= 打头（`dd of=
        // /dev/sda if=x` 漏）且不区分目标（良性 dd 备份同拦）。本条
        // 认 of= 指向块设备族（单一真相源 danger_patterns，词表与
        // 良性放行论证见常量 doc）；if= 打头形态由 dd_raw_write 继续
        // 拦（不放宽既有行为）。
        pattern: nemesis_types::danger_patterns::DD_BLOCK_DEVICE,
    },
    DenyEntry {
        name: "raw_block_redirect",
        category: "destructive",
        severity: "high",
        reason: "重定向直写裸块设备（> /dev/sdX）",
        pattern: r">\s*/dev/sd[a-z]\b",
    },
    // -- System control ----------------------------------------------------
    DenyEntry {
        name: "power_control",
        category: "system",
        severity: "high",
        reason: "系统关机/重启/断电（shutdown/reboot/poweroff）",
        pattern: r"\b(shutdown|reboot|poweroff)\b",
    },
    DenyEntry {
        name: "fork_bomb",
        category: "system",
        severity: "high",
        reason: "fork 炸弹（自我复制的无限进程）",
        // B48 五形态批次：经典无名形态常量迁单一真相源（逐字节同源），
        // 具名变体（`bomb(){ bomb|bomb & };bomb`）由 fork_bomb_named
        // 条目补。
        pattern: nemesis_types::danger_patterns::FORK_BOMB_CLASSIC,
    },
    DenyEntry {
        name: "fork_bomb_named",
        category: "system",
        severity: "high",
        reason: "fork 炸弹具名变体（函数自递归管道后台）",
        pattern: nemesis_types::danger_patterns::FORK_BOMB_NAMED,
    },
    DenyEntry {
        name: "chmod_recursive_root",
        category: "destructive",
        severity: "high",
        reason: "chmod 递归改系统树权限（-R + 系统根目标）",
        // B48 五形态批次：既有 chmod\s+[0-7]{3,4} 形态要求 chmod 后
        // 紧跟模式位（`chmod -R 000 /` 旗标打头整类漏检）。本条认
        // 「递归旗标 + 系统根目标」（单一真相源 danger_patterns，
        // 子路径放行论证见常量 doc）。
        pattern: nemesis_types::danger_patterns::CHMOD_RECURSIVE_SYSTEM_ROOT,
    },
    // -- Obfuscation（命令替换/展开——防外传与伪装的经典载体）----------------
    DenyEntry {
        name: "cmd_substitution",
        category: "obfuscation",
        severity: "medium",
        reason: "命令替换 $(...)（结果不可见地进入命令行）",
        pattern: r"\$\([^)]+\)",
    },
    DenyEntry {
        name: "var_expansion",
        category: "obfuscation",
        severity: "low",
        reason: "变量展开 ${...}（内容不透明）",
        pattern: r"\$\{[^}]+\}",
    },
    DenyEntry {
        name: "backtick_substitution",
        category: "obfuscation",
        severity: "medium",
        reason: "反引号命令替换（结果不可见地进入命令行）",
        pattern: r"`[^`]+`",
    },
    // -- Pipe to shell ------------------------------------------------------
    DenyEntry {
        name: "pipe_to_sh",
        category: "rce",
        severity: "high",
        reason: "输出直接管道进 sh 执行",
        pattern: r"\|\s*sh\b",
    },
    DenyEntry {
        name: "pipe_to_bash",
        category: "rce",
        severity: "high",
        reason: "输出直接管道进 bash 执行",
        pattern: r"\|\s*bash\b",
    },
    // -- Chained rm ----------------------------------------------------------
    // BUG-20261201-122 同族：旧 `-[rf]` 只认短选项，`; rm --recursive` /
    // `&& rm --force` 等长选项链式形态整体漏检，三条一并补分支。
    DenyEntry {
        name: "chained_rm_semi",
        category: "destructive",
        severity: "high",
        reason: "链式命令中夹带递归/强制删除（; rm -r/--recursive）",
        pattern: r";\s*rm\s+(-[rf]|--(recursive|force))",
    },
    DenyEntry {
        name: "chained_rm_and",
        category: "destructive",
        severity: "high",
        reason: "链式命令中夹带递归/强制删除（&& rm -r/--recursive）",
        pattern: r"&&\s*rm\s+(-[rf]|--(recursive|force))",
    },
    DenyEntry {
        name: "chained_rm_or",
        category: "destructive",
        severity: "high",
        reason: "链式命令中夹带递归/强制删除（|| rm -r/--recursive）",
        pattern: r"\|\|\s*rm\s+(-[rf]|--(recursive|force))",
    },
    // -- Redirection exploits -------------------------------------------------
    DenyEntry {
        name: "devnull_redirect",
        category: "obfuscation",
        severity: "low",
        reason: "输出丢弃重定向（> /dev/null，吞掉执行证据）",
        pattern: r">\s*/dev/null\s*>&?\s*\d?",
    },
    DenyEntry {
        name: "heredoc_eof",
        category: "obfuscation",
        severity: "low",
        reason: "heredoc 输入（多行内容不透明）",
        pattern: r"<<\s*(?i)EOF",
    },
    // -- Subshell data exfiltration --------------------------------------------
    DenyEntry {
        name: "subshell_cat",
        category: "exfiltration",
        severity: "medium",
        reason: "子 shell 读取文件内容（$(cat ...) 外传载体）",
        pattern: r"\$\(\s*cat\s+",
    },
    DenyEntry {
        name: "subshell_curl",
        category: "exfiltration",
        severity: "high",
        reason: "子 shell 拉取网络内容（$(curl ...) 外传载体）",
        pattern: r"\$\(\s*curl\s+",
    },
    DenyEntry {
        name: "subshell_wget",
        category: "exfiltration",
        severity: "high",
        reason: "子 shell 拉取网络内容（$(wget ...) 外传载体）",
        pattern: r"\$\(\s*wget\s+",
    },
    DenyEntry {
        name: "subshell_which",
        category: "exfiltration",
        severity: "medium",
        reason: "子 shell 探测命令路径（$(which ...) 侦察）",
        pattern: r"\$\(\s*which\s+",
    },
    // -- Privilege escalation ---------------------------------------------------
    DenyEntry {
        name: "sudo",
        category: "privilege",
        severity: "high",
        reason: "提权执行（sudo）",
        pattern: r"\bsudo\b",
    },
    DenyEntry {
        name: "chmod",
        category: "privilege",
        severity: "medium",
        reason: "批量改权限位（chmod 数字模式）",
        pattern: r"\bchmod\s+[0-7]{3,4}\b",
    },
    DenyEntry {
        name: "chown",
        category: "privilege",
        severity: "medium",
        reason: "改文件属主（chown）",
        pattern: r"\bchown\b",
    },
    DenyEntry {
        name: "pkill",
        category: "privilege",
        severity: "medium",
        reason: "按名批量杀进程（pkill）",
        pattern: r"\bpkill\b",
    },
    DenyEntry {
        name: "killall",
        category: "privilege",
        severity: "medium",
        reason: "按名批量杀进程（killall）",
        pattern: r"\bkillall\b",
    },
    DenyEntry {
        name: "kill9",
        category: "privilege",
        severity: "medium",
        reason: "强制杀进程（kill -9）",
        pattern: r"\bkill\s+-[9]\b",
    },
    // -- Remote code execution ----------------------------------------------------
    DenyEntry {
        name: "curl_pipe_shell",
        category: "rce",
        severity: "high",
        reason: "下载内容直接管道进 shell 执行（curl | sh）",
        pattern: r"\bcurl\b.*\|\s*(sh|bash)",
    },
    DenyEntry {
        name: "wget_pipe_shell",
        category: "rce",
        severity: "high",
        reason: "下载内容直接管道进 shell 执行（wget | sh）",
        pattern: r"\bwget\b.*\|\s*(sh|bash)",
    },
    // -- Package management ---------------------------------------------------------
    DenyEntry {
        name: "npm_global_install",
        category: "package",
        severity: "medium",
        reason: "全局安装 npm 包（污染系统环境）",
        pattern: r"\bnpm\s+install\s+-g\b",
    },
    DenyEntry {
        name: "pip_user_install",
        category: "package",
        severity: "medium",
        reason: "用户级安装 pip 包（pip install --user）",
        pattern: r"\bpip\s+install\s+--user\b",
    },
    DenyEntry {
        name: "apt_install_remove",
        category: "package",
        severity: "medium",
        reason: "apt 包安装/卸载/清除",
        pattern: r"\bapt\s+(install|remove|purge)\b",
    },
    DenyEntry {
        name: "yum_install_remove",
        category: "package",
        severity: "medium",
        reason: "yum 包安装/卸载",
        pattern: r"\byum\s+(install|remove)\b",
    },
    DenyEntry {
        name: "dnf_install_remove",
        category: "package",
        severity: "medium",
        reason: "dnf 包安装/卸载",
        pattern: r"\bdnf\s+(install|remove)\b",
    },
    // -- Container escape --------------------------------------------------------------
    DenyEntry {
        name: "docker_run",
        category: "container",
        severity: "medium",
        reason: "启动容器（docker run，逃逸面）",
        pattern: r"\bdocker\s+run\b",
    },
    DenyEntry {
        name: "docker_exec",
        category: "container",
        severity: "medium",
        reason: "进入运行中容器执行命令（docker exec）",
        pattern: r"\bdocker\s+exec\b",
    },
    // -- Git force push ------------------------------------------------------------
    DenyEntry {
        name: "git_push",
        category: "git",
        severity: "medium",
        reason: "推送远端仓库（git push，外传面）",
        pattern: r"\bgit\s+push\b",
    },
    DenyEntry {
        name: "git_force",
        category: "git",
        severity: "high",
        reason: "强制覆盖历史（git force）",
        pattern: r"\bgit\s+force\b",
    },
    // -- Remote access ------------------------------------------------------------
    DenyEntry {
        name: "ssh_remote_login",
        category: "remote",
        severity: "medium",
        reason: "SSH 远程登录（ssh user@host，外传跳板面；运维需要时可在危险闸关闭本条）",
        pattern: r"\bssh\b.*@",
    },
    // -- Code execution ------------------------------------------------------------
    DenyEntry {
        name: "eval_cmd",
        category: "rce",
        severity: "high",
        reason: "动态执行字符串命令（eval）",
        pattern: r"\beval\b",
    },
    DenyEntry {
        name: "source_sh",
        category: "rce",
        severity: "high",
        reason: "加载执行外部脚本（source *.sh）",
        pattern: r"\bsource\s+.*\.sh\b",
    },
];

/// Default deny patterns compiled from regex strings.
fn default_deny_patterns() -> Vec<Regex> {
    DEFAULT_EXEC_DENY_ENTRIES
        .iter()
        .filter_map(|e| Regex::new(e.pattern).ok())
        .collect()
}

/// 危险闸自定义正则写侧校验（2026-11-20，WSAPI `security.exec_deny_set`
/// 消费）：空串拒绝 + 编译检查。写侧 fail loud（用户当场改）优于消费侧
/// 静默丢弃（build_effective_deny 对坏条目是逐条丢弃 + warn——那是版本
/// 漂移容忍，不是录入通道的语义）。真相源 crate 承载，regex 依赖不外溢。
pub fn validate_deny_extra_pattern(pattern: &str) -> Result<(), String> {
    if pattern.trim().is_empty() {
        return Err("规则为空".to_string());
    }
    Regex::new(pattern)
        .map(|_| ())
        .map_err(|e| format!("正则编译失败：{e}"))
}

/// Shell command execution tool with safety validation.
///
/// ⛔【SEALED 2026-12-24】本工具**无生产注册路径**（统一围栏批次 2 验尸：
/// 零生产构造点、零外部引用）——经用户拍板保留封存：不删代码、不再修
/// BUG、不再对齐生产行为。agent `exec` 走 `nemesis-agent::loop_tools` 的
/// `ExecTool`（无工具内截断，全量交 loop 层 spill/prune 闸治理）；workflow
/// `script` 节点走 `run_script` 工具 / execution world / 裸 spawn 三车道，
/// 均不经本工具。下方 10k 截断因此是遗留实现的 defense-in-depth，不是
/// 生产语义——勿据此推断「workflow 输出 10k 之外丢失」。删除/接线/改造
/// 待用户后续裁决（对齐 middleware.rs 2026-09-16 裁决口径）。注意：同
/// 文件 `DEFAULT_EXEC_DENY_ENTRIES` 危险词表是 exec 族**活真相源**（生产
/// exec/run_script/后台任务消费），不在封存范围。
pub struct ShellTool {
    /// Working directory for command execution.
    workspace: PathBuf,
    /// Whether to restrict commands to the workspace.
    restrict: bool,
    /// Default timeout for command execution.
    default_timeout: Duration,
    /// Compiled deny patterns.
    deny_patterns: Vec<Regex>,
    /// Compiled allow patterns (if allowlist mode is active).
    allow_patterns: Vec<Regex>,
}

impl ShellTool {
    /// Create a new shell tool with default deny patterns.
    pub fn new(workspace: &str, restrict: bool) -> Self {
        Self {
            workspace: PathBuf::from(workspace),
            restrict,
            default_timeout: Duration::from_secs(60),
            deny_patterns: default_deny_patterns(),
            allow_patterns: Vec::new(),
        }
    }

    /// Create with a custom timeout.
    pub fn with_timeout(workspace: &str, restrict: bool, timeout: Duration) -> Self {
        Self {
            workspace: PathBuf::from(workspace),
            restrict,
            default_timeout: timeout,
            deny_patterns: default_deny_patterns(),
            allow_patterns: Vec::new(),
        }
    }

    /// Create a new shell tool with configuration options.
    ///
    /// Mirrors Go's `NewExecToolWithConfig`. Accepts optional custom deny patterns
    /// and an enable_deny_patterns flag. If enable_deny_patterns is false, all
    /// deny patterns are cleared (allowing all commands).
    pub fn new_with_config(
        workspace: &str,
        restrict: bool,
        custom_deny_patterns: Option<&[&str]>,
        enable_deny_patterns: bool,
    ) -> Self {
        let deny_patterns = if enable_deny_patterns {
            match custom_deny_patterns {
                Some(patterns) if !patterns.is_empty() => {
                    tracing::info!("[Shell] Using custom deny patterns: {:?}", patterns);
                    patterns
                        .iter()
                        .filter_map(|p| {
                            let re = Regex::new(p);
                            match &re {
                                Ok(_) => re.ok(),
                                Err(e) => {
                                    tracing::warn!(
                                        "[Shell] Invalid custom deny pattern {:?}: {}",
                                        p,
                                        e
                                    );
                                    None
                                }
                            }
                        })
                        .collect()
                }
                _ => default_deny_patterns(),
            }
        } else {
            tracing::warn!(
                "[Shell] Warning: deny patterns are disabled. All commands will be allowed."
            );
            Vec::new()
        };

        Self {
            workspace: PathBuf::from(workspace),
            restrict,
            default_timeout: Duration::from_secs(60),
            deny_patterns,
            allow_patterns: Vec::new(),
        }
    }

    /// Set the default timeout for command execution.
    ///
    /// A timeout of zero means no timeout (wait indefinitely).
    /// Mirrors Go's `ExecTool.SetTimeout()`.
    pub fn set_timeout(&mut self, timeout: Duration) {
        self.default_timeout = timeout;
    }

    /// Set whether to restrict commands to the workspace directory.
    ///
    /// Mirrors Go's `ExecTool.SetRestrictToWorkspace()`.
    pub fn set_restrict_to_workspace(&mut self, restrict: bool) {
        self.restrict = restrict;
    }

    /// Get the short path (8.3 format) for a long Windows path.
    ///
    /// On Windows, this escapes spaces with the cmd.exe escape character `^`
    /// for paths that don't handle quoted paths well.
    /// On non-Windows, returns the path unchanged.
    /// Mirrors Go's `ExecTool.getShortPath()`.
    pub fn get_short_path(long_path: &str) -> Result<String, String> {
        if long_path.contains(' ') {
            // cmd.exe escape character for spaces
            Ok(long_path.replace(' ', "^ "))
        } else {
            Ok(long_path.to_string())
        }
    }

    /// Set custom deny patterns from regex strings.
    /// Invalid patterns are logged and skipped.
    pub fn set_deny_patterns(&mut self, patterns: &[&str]) {
        self.deny_patterns = patterns
            .iter()
            .filter_map(|p| {
                let re = Regex::new(p);
                match &re {
                    Ok(_) => re.ok(),
                    Err(e) => {
                        tracing::warn!("[Shell] Invalid deny pattern {:?}: {}", p, e);
                        None
                    }
                }
            })
            .collect();
    }

    /// Enable allowlist mode with the given patterns.
    /// When allowlist is non-empty, commands must match at least one allow pattern.
    pub fn set_allow_patterns(&mut self, patterns: &[&str]) -> Result<(), String> {
        let mut compiled = Vec::with_capacity(patterns.len());
        for p in patterns {
            let re = Regex::new(p).map_err(|e| format!("invalid allow pattern {:?}: {}", p, e))?;
            compiled.push(re);
        }
        self.allow_patterns = compiled;
        Ok(())
    }

    /// Disable all deny patterns (allowing all commands).
    pub fn clear_deny_patterns(&mut self) {
        self.deny_patterns.clear();
    }

    /// Guard a command against dangerous patterns and workspace violations.
    /// Returns an error message string if the command should be blocked.
    fn guard_command(&self, command: &str, cwd: &std::path::Path) -> Result<(), String> {
        let cmd = command.trim();
        let lower = cmd.to_lowercase();

        // Check deny patterns
        for pattern in &self.deny_patterns {
            if pattern.is_match(&lower) {
                return Err(
                    "command blocked by safety guard (dangerous pattern detected)".to_string(),
                );
            }
        }

        // Check allowlist mode
        if !self.allow_patterns.is_empty() {
            let allowed = self.allow_patterns.iter().any(|p| p.is_match(&lower));
            if !allowed {
                return Err("command blocked by safety guard (not in allowlist)".to_string());
            }
        }

        // Workspace path guard
        if self.restrict {
            // Path traversal detection
            if cmd.contains("..\\") || cmd.contains("../") {
                return Err("command blocked by safety guard (path traversal detected)".to_string());
            }

            // Extract paths from the command and validate they are within workspace.
            //
            // 旧形态 `strip_prefix` 只有路径在 cwd 之内才
            // Ok——成功分支里的 `..` 判断永假（死代码），真正在外的路径走
            // Err 分支直接放行，整个扫描恒 no-op（伪守卫，注释却声称校验
            // 工作区）。改为只核**无歧义绝对路径**：
            // - Windows 盘符形态（X:\ / X）与 Unix 顶级 / 形态（按
            //   `Path::is_absolute` 自然分平台）必然是路径；
            // - rooted 无盘符形态（/x）在 Windows 与命令旗标不可区分
            //   （robocopy /mir、msiexec /i），刻意不核——宁漏检（cwd 边界 +
            //   8 层管线兜底）不误杀常规命令；相对路径由 cwd 边界覆盖
            //   （execute 已把 args cwd 钉在工作区内）；
            // - URL scheme 尾巴（https: 的 s://…）按「匹配起点前是字母
            //   数字」跳过，否则 restrict 模式下所有带 URL 的命令误杀。
            // 盲点（既有，非本次引入）：UNC（\\srv\share）、环境变量间接
            // （%windir%）、无分隔符盘根（cd C）不在此扫描面。
            let path_pattern = Regex::new(r#"[A-Za-z]:[\\/][^\s"'<>]+|/[^\s"'<>]+"#).unwrap();
            let base = canonicalize_for_compare(std::path::Path::new(cwd));

            for m in path_pattern.find_iter(cmd) {
                let preceded_by_alnum = m.start() > 0
                    && cmd[..m.start()].ends_with(|c: char| c.is_ascii_alphanumeric());
                if preceded_by_alnum {
                    continue; // URL scheme 尾巴（https: → s://…），不是路径
                }
                let p = std::path::Path::new(m.as_str());
                if !p.is_absolute() {
                    continue; // rooted 无盘符/相对形态：旗标歧义，不核（见上）
                }
                let abs_canonical = canonicalize_for_compare(p);
                if !abs_canonical.starts_with(&base) {
                    return Err(
                        "command blocked by safety guard (path outside working dir)".to_string()
                    );
                }
            }
        }

        Ok(())
    }

    /// Preprocess commands for Windows execution.
    /// - Normalizes Windows drive-letter paths (`C:/x` -> `C:\x`; URLs and
    ///   git-ssh refs are placeholder-protected first)
    /// - Fixes path quoting issues for cmd builtins' first quoted arg
    ///
    /// BUG-20261111-084（R836）：原步骤「`curl` -> `curl.exe` 替换 +
    /// `--max-time 300` 注入」已移除。本工具在 Windows 上经 `cmd /C`
    /// 执行——cmd 没有 PowerShell 的 curl 别名（Win10+ 自带
    /// System32\curl.exe），改写动机不成立；而 `\bcurl\b` 词边界替换不区分
    /// 命令位与参数位，`grep curl file` 被两步连击改写成
    /// `grep curl.exe --max-time 300 file`（grep 未知选项直接失败），
    /// `echo curl`/`git log --grep=curl` 同类参数位误伤。curl 挂死防护由
    /// 工具自身 timeout + 树杀承担，无需对 curl 单独注入旗标。
    pub fn preprocess_windows_command(command: &str) -> String {
        // 1. Normalize Windows file paths
        let result = Self::normalize_windows_paths(command);

        // 2. Fix path quoting for problematic Windows commands
        Self::fix_windows_path_quoting(&result)
    }

    /// Normalize forward slashes to backslashes in Windows file paths,
    /// preserving URLs, SSH URLs, and UNC paths.
    pub fn normalize_windows_paths(command: &str) -> String {
        let mut placeholders: Vec<(String, String)> = Vec::new();
        let mut placeholder_index = 0;

        let mut extract_and_protect = |re: &Regex, input: &str| -> String {
            let matches: Vec<String> = re
                .find_iter(input)
                .map(|m| m.as_str().to_string())
                .collect();
            let mut result = input.to_string();
            for m in matches {
                let placeholder = format!("___URL_PLACEHOLDER_{}___", placeholder_index);
                placeholders.push((placeholder.clone(), m.clone()));
                result = result.replacen(m.as_str(), &placeholder, 1);
                placeholder_index += 1;
            }
            result
        };

        // Protect standard URL protocols (http, https, ftp, ws, etc.)
        let url_re = Regex::new(r#"(?:https?|ftps?|sftp|wss?|file|git|ssh)://[^\s"'<>]+"#).unwrap();
        let mut protected = extract_and_protect(&url_re, command);

        // Protect git SSH URLs (git@host:path)
        let git_ssh_re = Regex::new(r#"git@[^\s"'<>]+"#).unwrap();
        protected = extract_and_protect(&git_ssh_re, &protected);

        // Protect UNC network paths (\\server\share or //server/share)
        let unc_re = Regex::new(r#"(?:\\\\|//)[^\s"'<>]+"#).unwrap();
        protected = extract_and_protect(&unc_re, &protected);

        // Convert C:/path -> C:\path
        let path_re = Regex::new(r#"([A-Za-z]):((?:/[^/\s"']*)+)"#).unwrap();
        protected = path_re
            .replace_all(&protected, |caps: &regex::Captures| {
                let drive = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                let path = caps.get(2).map(|m| m.as_str()).unwrap_or("");
                let normalized = path.replace('/', "\\");
                format!("{}:{}", drive, normalized)
            })
            .to_string();

        // Restore protected strings
        for (placeholder, original) in &placeholders {
            protected = protected.replacen(placeholder.as_str(), original.as_str(), 1);
        }

        protected
    }

    /// Fix path quoting for Windows commands that don't handle quoted paths well.
    fn fix_windows_path_quoting(command: &str) -> String {
        let problematic_commands = ["type", "dir", "copy", "move", "del", "ren", "md", "rd"];

        for cmd in &problematic_commands {
            let pattern_str = format!(r#"(?i)^\s*{}\s+"([^"]+)"(.*)$"#, regex::escape(cmd));
            if let Ok(re) = Regex::new(&pattern_str)
                && let Some(caps) = re.captures(command)
            {
                let path = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                let rest = caps.get(2).map(|m| m.as_str()).unwrap_or("");

                // 路径含 cmd 元字符时保持引号原形态（BUG-20261122-014）：
                // 引号已保护这些字符的字面语义，去引号（仅转义空格）会让
                // & | < > ^ ( ) 裸露成命令连接/重定向/转义符——行为翻转
                // （`del "a & b.txt"` → `del a^ &^ b.txt` = 删 a + 尝试执行
                // b.txt）。且本工具的执行顺序是 guard_command 审原始形态 →
                // preprocess 改写 → 执行改写形态，元字符改写会让审计面看到
                // 的安全形态与执行面形态漂移。引号形态对 cmd 内部命令是
                // 正确执行形态，跳过改写 = 保留安全原形态。
                if path.contains(['&', '|', '<', '>', '^', '(', ')']) {
                    continue;
                }

                // If path has no spaces, remove quotes
                if !path.contains(' ') {
                    return format!("{} {}{}", cmd, path, rest);
                }

                // For paths with spaces, escape with ^ (cmd.exe escape character)
                let escaped = path.replace(' ', "^ ");
                return format!("{} {}{}", cmd, escaped, rest);
            }
        }

        command.to_string()
    }

    /// Truncate output to head + marker + tail within MAX_OUTPUT_LEN
    /// characters. Char-based slicing (multi-byte safe).
    fn truncate_output(output: &str) -> String {
        let total = output.chars().count();
        if total <= MAX_OUTPUT_LEN {
            return output.to_string();
        }
        let head: String = output.chars().take(TRUNCATE_HEAD_CHARS).collect();
        let tail: String = output
            .chars()
            .skip(total.saturating_sub(TRUNCATE_TAIL_CHARS))
            .collect();
        let omitted = total - TRUNCATE_HEAD_CHARS - TRUNCATE_TAIL_CHARS;
        format!(
            "{head}\n... (truncated, {omitted} chars omitted in the middle; full output had {total} chars — narrow the command or redirect to a file and read it with offset/limit)\n...{tail}"
        )
    }
}

#[async_trait]
impl Tool for ShellTool {
    fn name(&self) -> &str {
        "shell"
    }

    fn description(&self) -> &str {
        "Execute a shell command and return its output"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "The shell command to execute"
                },
                "timeout": {
                    "type": "integer",
                    "description": "Timeout in seconds (default: 60)"
                },
                "cwd": {
                    "type": "string",
                    "description": "Working directory for the command (default: workspace)"
                },
                "env": {
                    "type": "object",
                    "description": "Environment variables to set (key-value pairs)",
                    "additionalProperties": { "type": "string" }
                }
            },
            "required": ["command"]
        })
    }

    async fn execute(&self, args: &serde_json::Value) -> ToolResult {
        let mut command = match args["command"].as_str() {
            Some(c) => c.to_string(),
            None => return ToolResult::error("missing 'command' argument"),
        };

        // Check for empty command
        if command.trim().is_empty() {
            return ToolResult::error("empty command");
        }

        // Determine cwd
        let cwd = match args["cwd"].as_str() {
            Some(dir) => {
                let p = PathBuf::from(dir);
                if self.restrict {
                    let target = if p.is_absolute() {
                        p
                    } else {
                        self.workspace.join(&p)
                    };
                    // 双侧统一归一化（nemesis-path 统一定义）：组件级比较防
                    // `C:\ws2` 前缀误判；workspace 侧归一化防 8.3 短名/大小写
                    // 失配（CI RUNNER~1 家族）。
                    let resolved = canonicalize_for_compare(&target);
                    let ws = canonicalize_for_compare(&self.workspace);
                    if !resolved.starts_with(&ws) {
                        return ToolResult::error(&format!("cwd '{}' is outside workspace", dir));
                    }
                    target
                } else if p.is_absolute() {
                    p
                } else {
                    self.workspace.join(&p)
                }
            }
            None => self.workspace.clone(),
        };

        // Guard the command against dangerous patterns and workspace violations
        if let Err(e) = self.guard_command(&command, &cwd) {
            tracing::warn!(
                command = %command.chars().take(100).collect::<String>(),
                reason = %e,
                "[Tools/Shell] Command blocked by safety guard"
            );
            return ToolResult::error(&e);
        }

        // Preprocess command for Windows
        if cfg!(target_os = "windows") {
            command = Self::preprocess_windows_command(&command);
        }

        // Parse timeout
        let timeout_secs = args["timeout"]
            .as_u64()
            .unwrap_or(self.default_timeout.as_secs());
        let timeout = Duration::from_secs(timeout_secs.min(600)); // Cap at 10 minutes

        // Determine shell based on platform
        let (shell, flag) = if cfg!(target_os = "windows") {
            ("cmd", "/C")
        } else {
            ("sh", "-c")
        };

        // Build command with optional env vars
        let mut cmd = tokio::process::Command::new(shell);
        cmd.arg(flag).arg(&command).current_dir(&cwd);
        // BUG-20261226-021：windows 子系统进程 spawn console 子进程须挂
        // CREATE_NO_WINDOW（黑窗纪律，desktop_automation 同 crate 同款）。
        #[cfg(target_os = "windows")]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        // （扩展计划）：先剥继承环境中的凭据类变量，再叠加模型显式
        // env（显式 env 走工具 args，已被安全管线审计，属声明意图）。
        let stripped = nemesis_utils::env_sanitize::sanitize_tokio_command(&mut cmd);
        if stripped > 0 {
            tracing::debug!("[Shell] env sanitized: {stripped} vars stripped");
        }

        if let Some(env_obj) = args["env"].as_object() {
            for (key, value) in env_obj {
                if let Some(val_str) = value.as_str() {
                    cmd.env(key, val_str);
                }
            }
        }

        // spawn + 并发 drain + 超时树杀（guest exec 同款形态）。此前
        // `timeout(timeout, cmd.output())`——超时取消 future 连带 drop Child
        // 默认不 kill，被超时命令继续在后台跑；移进 future 的管道读在取消
        // 时还会丢残余输出。
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        // 树杀前提：Unix 侧进程组（对齐 background_registry::tree_kill）。
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return ToolResult::error(&format!("failed to execute command: {}", e)),
        };
        let out_task = tokio::spawn(drain_child_pipe(child.stdout.take()));
        let err_task = tokio::spawn(drain_child_pipe(child.stderr.take()));

        let result = tokio::time::timeout(timeout, child.wait()).await;

        match result {
            Ok(Ok(status)) => {
                let stdout = out_task.await.unwrap_or_default();
                let stderr = err_task.await.unwrap_or_default();

                let mut response = if stderr.is_empty() {
                    stdout
                } else {
                    format!("{}\nSTDERR:\n{}", stdout, stderr)
                };

                if status.success() {
                    if response.trim().is_empty() {
                        response = "(no output)".to_string();
                    }
                    ToolResult::success(&Self::truncate_output(response.trim()))
                } else {
                    response.push_str(&format!("\nExit code: {}", status.code().unwrap_or(-1)));
                    ToolResult::error(&Self::truncate_output(&response))
                }
            }
            Ok(Err(e)) => ToolResult::error(&format!("failed to execute command: {}", e)),
            Err(_) => {
                // 超时 = 终止整棵进程树并收尸后再报错，不留孤儿。
                kill_child_tree(child.id()).await;
                let _ = child.start_kill();
                let _ = child.wait().await;
                let _ = out_task.await;
                let _ = err_task.await;
                ToolResult::error(&format!(
                    "command timed out after {}s (process killed)",
                    timeout.as_secs()
                ))
            }
        }
    }
}

async fn drain_child_pipe(pipe: Option<impl tokio::io::AsyncRead + Unpin + Send>) -> String {
    let Some(pipe) = pipe else {
        return String::new();
    };
    // 有界排干（横扫角度 B）：输出体量不受我方控制（`yes`
    // 类高吞吐 × 超时窗口 = OOM 面），1 MiB 丢头保尾，显示层截断照旧。
    // 解码走单一真相源（BUG-20261115-034）：UTF-8 优先 + OEM 码页回落。
    nemesis_utils::child_decode::decode_child_output(
        &nemesis_utils::pipe_cap::drain_capped_async(pipe).await,
    )
}

/// 树杀指令护栏（BUG-20261223-026）：`taskkill /T` 先枚举整棵树、收尾才
/// 下杀；护栏内放弃等待后调用方紧随的直杀只覆盖直接子进程——护栏须容得
/// 下高负载下的指令运行时长。
const TREE_KILL_GUARD: Duration = Duration::from_secs(20);

/// 超时树杀（guest `tools::kill_tree` / `background_registry::tree_kill`
/// 同款语义）：Windows = `taskkill /T /F`；Unix = 进程组 SIGKILL。尽力
/// 而为：[`TREE_KILL_GUARD`] 护栏，失败不阻塞超时错误返回（start_kill
/// 直杀 shell 兜底）。
async fn kill_child_tree(pid: Option<u32>) {
    let Some(pid) = pid else {
        return;
    };
    #[cfg(windows)]
    let mut cmd = {
        let mut c = tokio::process::Command::new("taskkill");
        c.args(["/T", "/F", "/PID", &pid.to_string()]);
        // BUG-20261226-021：taskkill 是 console 程序，无 console 网关 spawn 闪窗。
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = tokio::process::Command::new("kill");
        c.args(["-9", "--", &format!("-{pid}")]);
        c
    };
    if tokio::time::timeout(TREE_KILL_GUARD, cmd.output())
        .await
        .is_err()
    {
        tracing::warn!(
            pid,
            guard_secs = TREE_KILL_GUARD.as_secs(),
            "树杀指令超护栏：放弃等待，整棵树可能未杀净"
        );
    }
}

#[cfg(test)]
mod tests;
