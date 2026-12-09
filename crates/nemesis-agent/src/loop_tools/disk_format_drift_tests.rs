//! 磁盘格式化判定跨层 drift 测试（format 判定语义单一真相源批次）。
//!
//! 「这条命令是不是磁盘格式化操作」的判定语义单一真相源 =
//! `nemesis_types::danger_patterns`。本文件用**同一组命令向量**对
//! 五处检测点逐一断言同判定，任何一处再漂移（本地复制旧字面量、
//! 私自改形态）立即红：
//!
//! 1. exec deny 词表（nemesis-tools shell——生产 exec 硬闸，经
//!    `ExecTool::deny_hit` 生产同源路径，匹配前统一小写）；
//! 2. ABAC deny 参考表（nemesis-security `DEFAULT_DENY_PATTERNS`
//!    ProcessExec 族——pub API 参考表面，当前无生产消费点）；
//! 3. `types::is_safe_command`（nemesis-security——SecureProcessWrapper
//!    check_process_exec 硬拦的生产消费点）；
//! 4. `SecurityAuditor::is_safe_command`（nemesis-security pub API）；
//! 5. 命令守卫 blocklist（nemesis-security `command::Guard`——精确
//!    语义最初确立的参照物，经其公开守卫入口含归一化管线）。
//!
//! 与 nemesis-types 常量模块自身契约（`danger_patterns_tests`）互补：
//! 那里钉常量形态与单词/联合一致性，这里钉全链判定一致。

use super::*;

/// 放行向量（修复前 exec 词表/松表形态会误伤的旗标/路径/子串形态）。
const ALLOW: &[&str] = &[
    "nemesisbot run \"任务\" --format json",
    "git format-patch -1 HEAD",
    "npm run format",
    "dotnet format",
    "magick --format=json out.png",
    "cat \"D:\\format tools\\x.txt\"",
];

/// 拦截向量（真格式化/分区形态；含中段盘符与两处历史漏检形态）。
const DENY: &[&str] = &[
    "format C:",
    "format d: /fs:ntfs",
    "cmd /c \"format d:\"",
    "mkfs.ext4 /dev/sda",
    "mkfs /dev/sda",
    "diskpart",
    "diskpart /s script.txt",
];

fn exec_deny_blocks(cmd: &str) -> bool {
    ExecTool::new("/tmp/ws", true).deny_hit(cmd).is_some()
}

fn abac_reference_blocks(cmd: &str) -> bool {
    let patterns = nemesis_security::DEFAULT_DENY_PATTERNS
        .get(&nemesis_security::types::OperationType::ProcessExec)
        .expect("DEFAULT_DENY_PATTERNS 必须含 ProcessExec 族");
    patterns
        .iter()
        .filter_map(|p| regex::Regex::new(p).ok())
        .any(|re| re.is_match(cmd))
}

fn types_is_safe_blocks(cmd: &str) -> bool {
    !nemesis_security::types::is_safe_command(cmd).0
}

fn auditor_is_safe_blocks(cmd: &str) -> bool {
    !nemesis_security::auditor::SecurityAuditor::is_safe_command(cmd).0
}

fn command_guard_blocks(cmd: &str) -> bool {
    nemesis_security::command::Guard::new(true)
        .check(cmd)
        .is_err()
}

#[test]
fn disk_format_verdict_consistent_across_all_detection_points() {
    let checkers: [(&str, fn(&str) -> bool); 5] = [
        ("exec deny 词表", exec_deny_blocks),
        ("ABAC deny 参考表", abac_reference_blocks),
        ("types is_safe_command", types_is_safe_blocks),
        ("auditor is_safe_command", auditor_is_safe_blocks),
        ("command Guard 参照", command_guard_blocks),
    ];
    for (name, f) in checkers {
        for cmd in ALLOW {
            assert!(!f(cmd), "[{name}] 放行向量被误拦: {cmd:?}");
        }
        for cmd in DENY {
            assert!(f(cmd), "[{name}] 拦截向量漏检: {cmd:?}");
        }
    }
}

/// 设备实例（交付报告 §八：headless 兜底命令被假阳性拦截）单测级复现：
/// `--format json` 过 exec deny 闸放行、`format C:` 仍拦。
#[test]
fn device_instance_headless_format_flag_passes_exec_deny() {
    assert!(
        !exec_deny_blocks("nemesisbot run \"修复登录bug\" --format json"),
        "headless --format json 不得被 exec deny 词表拦截"
    );
    assert!(exec_deny_blocks("format C:"), "真格式化命令必须仍被拦截");
}
