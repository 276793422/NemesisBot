//! 子进程环境凭据清洗（扩展计划）。
//!
//! LLM 驱动的 exec 类工具 spawn 子进程时环境**默认全继承**——agent 进程里
//! 可见的模型 API key / vault 口令等凭据原样进入子进程环境（`exec` 里
//! `echo %ANTHROPIC_API_KEY%` 即可读出）。本模块在 spawn 前按黑名单剥敏感
//! 变量名；`security.sanitize_child_env` 可关（默认开，逃生值）。
//!
//! 白名单是安全底座（PATH/SYSTEMROOT/COMSPEC 等——Windows `cmd /C` 缺了
//! 起不来）：当前黑名单模式均不与其相交，列入只为防御未来模式扩充时误杀
//! 运行底座。
//!
//! **窄版闸**（`*_narrow`）：只剥 bot 内部命名空间
//! （`NEMESISBOT_*`），**不碰关键词黑名单**——消费场景是第三方 CLI 委派
//! （nemesis-agent `loop_tools::run_cli_delegation`）：第三方 CLI 自身
//! auth 依赖的 env key（如 `*_API_KEY*`）必须保留，全词表剥离会砍掉其
//! 登录态。受同一进程级开关门控（关=什么都不剥）。

use std::sync::atomic::{AtomicBool, Ordering};

/// 进程级开关：`security.sanitize_child_env`（默认开）。装配期由
/// security_setup 按配置同步；全部 LLM 驱动 exec 类 spawn 点（agent loop
/// 的 exec/run_checks 共用闸 + nemesis-tools shell/async_shell +
/// run_script/exec_async/git + background_start 平台 shell 等）直接查本
/// 静态——免逐工具穿 config（工具结构体无 config 通路）。**覆盖面靠
/// 家族清点维护，不数固定个数**（曾因「三处」计数
/// 口径漂移漏接 4 个同族 spawn 点；新增 spawn 点必须显式接闸）。
static CHILD_ENV_SANITIZE_ENABLED: AtomicBool = AtomicBool::new(true);

/// 装配期同步开关（security_setup.rs 构造期调用）。
pub fn set_child_env_sanitize_enabled(enabled: bool) {
    CHILD_ENV_SANITIZE_ENABLED.store(enabled, Ordering::Relaxed);
}

/// 查询当前开关。
pub fn child_env_sanitize_enabled() -> bool {
    CHILD_ENV_SANITIZE_ENABLED.load(Ordering::Relaxed)
}

/// 白名单：运行底座变量，永不剥（全大写精确匹配）。
const WHITELIST: &[&str] = &[
    "PATH",
    "PATHEXT",
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "COMSPEC",
    "WINDIR",
    "TMP",
    "TEMP",
    "PWD",
    "LANG",
    "TERM",
];

/// 黑名单子串（大小写不敏感）：变量名含任一即剥。
/// `PASSWD` 是 PASSWORD 的标准变体拼写（MYSQL_PASSWD / FTP_PASSWD /
/// ORACLE_PASSWD 等真实工具变量名）；`PASS`（BUG-20261211-028）覆盖不带
/// WD 的更常见形态——`MYSQL_PASS` / `DB_PASS` / `GPG_PASSPHRASE`（PASS 后
/// 跟 PHR 非 WD）此前全部漏剥，spawn 前剥除与 shell_bleed 泄漏检测两道
/// 防线同源词表同漏。误杀面（PASSTHROUGH/BYPASS/FTP_PASSIVE 等罕见良性
/// 名）由 `security.sanitize_child_env` 逃生开关兜底。
/// `PWD`（BUG-20261212-067）：官方口令族缩写——`MYSQL_PWD` / `DB_PWD` /
/// `ORACLE_PWD`（MySQL/Oracle 官方文档变量名）不含七子串任一而漏剥；
/// 裸 `PWD`（工作目录）由白名单精确匹配先行豁免，不受子串影响。
/// `WEBHOOK`（BUG-20261212-067 同批）：`SLACK_WEBHOOK_URL` /
/// `DISCORD_WEBHOOK_URL` / `TEAMS_WEBHOOK_URL` 等官方变量名内嵌长效
/// 密钥令牌，同族漏剥。
const BLACKLIST_SUBSTRINGS: &[&str] = &[
    "KEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "PASS",
    "CREDENTIAL",
    "PWD",
    "WEBHOOK",
];

/// 变量名是否属 bot 内部命名空间（`NEMESISBOT_` 前缀，大小写不敏感）。
/// 全词表闸与窄版闸共享的判定单点（两处前缀字面量不漂移）。
pub fn is_nemesisbot_namespaced(name: &str) -> bool {
    name.to_uppercase().starts_with("NEMESISBOT_")
}

/// 变量名是否敏感（应剥）。大小写不敏感；白名单优先。
pub fn is_sensitive_env_name(name: &str) -> bool {
    let upper = name.to_uppercase();
    if WHITELIST.iter().any(|w| *w == upper) {
        return false;
    }
    // 执行体运输层内部变量（NEMESISBOT_ROLE / EXECUTOR_WORKSPACE /
    // EXECUTOR_PIPE 等）一律剥——子进程不需要知道自己是执行体。
    if is_nemesisbot_namespaced(name) {
        return true;
    }
    BLACKLIST_SUBSTRINGS.iter().any(|s| upper.contains(s))
}

/// std Command 清洗：枚举本进程环境，敏感变量逐个 env_remove。
/// 返回剥除数（开关关时恒 0，且不做任何改动）。
///
/// 用 `vars_os` 而非 `vars`：后者遇非 UTF-8 变量名会 panic——spawn 路径
/// 不引入 panic 面；非 UTF-8 名按 lossy 形态匹配后以 OsStr 原样剥除。
pub fn sanitize_command(cmd: &mut std::process::Command) -> usize {
    if !child_env_sanitize_enabled() {
        return 0;
    }
    let mut stripped = 0;
    for (name, _) in std::env::vars_os() {
        if is_sensitive_env_name(&name.to_string_lossy()) {
            cmd.env_remove(&name);
            stripped += 1;
        }
    }
    stripped
}

/// tokio Command 清洗（同 [`sanitize_command`]）。
pub fn sanitize_tokio_command(cmd: &mut tokio::process::Command) -> usize {
    if !child_env_sanitize_enabled() {
        return 0;
    }
    let mut stripped = 0;
    for (name, _) in std::env::vars_os() {
        if is_sensitive_env_name(&name.to_string_lossy()) {
            cmd.env_remove(&name);
            stripped += 1;
        }
    }
    stripped
}

/// std Command 窄版清洗（备用形态，当前生产消费点是 tokio 版）：只剥 bot
/// 内部命名空间（`NEMESISBOT_*`），不碰关键词黑名单——第三方 CLI 委派
/// 场景（见模块文档「窄版闸」）。返回剥除数（开关关时恒 0，且不做任何改动）。
pub fn sanitize_command_narrow(cmd: &mut std::process::Command) -> usize {
    if !child_env_sanitize_enabled() {
        return 0;
    }
    let mut stripped = 0;
    for (name, _) in std::env::vars_os() {
        if is_nemesisbot_namespaced(&name.to_string_lossy()) {
            cmd.env_remove(&name);
            stripped += 1;
        }
    }
    stripped
}

/// tokio Command 窄版清洗（同 [`sanitize_command_narrow`]）。
pub fn sanitize_tokio_command_narrow(cmd: &mut tokio::process::Command) -> usize {
    if !child_env_sanitize_enabled() {
        return 0;
    }
    let mut stripped = 0;
    for (name, _) in std::env::vars_os() {
        if is_nemesisbot_namespaced(&name.to_string_lossy()) {
            cmd.env_remove(&name);
            stripped += 1;
        }
    }
    stripped
}

/// 显式 env 槽单对键值硬校验（BUG-20261116-025）——模型侧 env 注入点
/// 共用的**单一真相源**：std::process::Command::env 对空键 / 含 `=` 键 /
/// 含 NUL 键（Unix 四查齐 panic：空、`=`、NUL、值 NUL）与含 NUL 值
/// （全平台）的处理不可依赖——Unix 即时 panic（release 被 agent loop
/// tool_dispatch catch_unwind 兜成合成错误；iotsmall panic=abort 直接
/// 炸进程），Windows 推迟到 spawn 报不带槽位指向的通用错误。校验前移
/// 为诚实 Err（消息带 env 槽位指向，模型可自纠）。`=` 键全平台一律拒
/// （Windows 环境块对该形态同样病态）。
///
/// 消费方：nemesis-agent `parse_env_slot`（exec / run_checks /
/// run_script / background_start 四工具共用解析单点）+
/// nemesis-guest exec（VM 执行世界侧自建解析，crate 边界不共享
/// parse_env_slot，但错误消息形态与本函数同源）。
pub fn check_env_slot_pair(key: &str, value: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("Invalid 'env' argument: variable name must not be empty".to_string());
    }
    if key.contains('=') {
        return Err(format!(
            "Invalid 'env' argument: variable name '{key}' must not contain '='"
        ));
    }
    if key.contains('\0') {
        return Err(format!(
            "Invalid 'env' argument: variable name '{key}' must not contain NUL"
        ));
    }
    if value.contains('\0') {
        return Err(format!(
            "Invalid 'env' argument: value of '{key}' must not contain NUL"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
