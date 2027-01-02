//! B48 五形态判定跨层 drift 测试（2027-01-01 批次：fork bomb 经典+具名 /
//! dd 直写块设备 / chmod 递归根系统目录；wsl 透传面归 nemesis-security
//! command_arity::wrapper_tests 单侧覆盖，不属判定语义漂移面）。
//!
//! 「这条命令是不是破坏性形态」的判定语义单一真相源 =
//! `nemesis_types::danger_patterns` 四常量（FORK_BOMB_CLASSIC /
//! FORK_BOMB_NAMED / DD_BLOCK_DEVICE / CHMOD_RECURSIVE_SYSTEM_ROOT）。
//! 本文件用**同一组命令向量**对四处检测点逐一断言同判定，任何一处
//! 再漂移（本地复制旧字面量、私自改形态）立即红：
//!
//! 1. exec deny 词表（nemesis-tools shell——生产 exec 硬闸，经
//!    `ExecTool::deny_hit` 生产同源路径，匹配前统一小写）；
//! 2. ABAC deny 参考表（nemesis-security `DEFAULT_DENY_PATTERNS`
//!    ProcessExec 族——pub API 参考表面，当前无生产消费点）；
//! 3. `types::is_safe_command`（SecureProcessWrapper 硬拦的生产消费点）；
//! 4. `SecurityAuditor::is_safe_command`（nemesis-security pub API）。
//!
//! 命令守卫（command::Guard）**不进四点矩阵**、单独一组：其 dd 条目
//! 认任意 `if=/of=`、chmod_recursive 认任意 `-R` 目标、rm_rf 全族拦截
//! ——良性 chmod/dd/fork 定义体在 Guard 也走审批出路（Err→审批的
//! 宽口径分层设计，与 disk_format drift 的 Guard 定位同注记），断言
//! 其放行 = 固化错误预期。Guard 只断言 DENY 向量必拦（fork 具名形态
//! 由代码级 `detect_self_recursive_function` 承接）+ 干净 fork 放行
//! 向量过闸。
//!
//! 与 nemesis-types 常量级契约（`danger_patterns_tests`）互补：那里钉
//! 「新常量不收」的词表形态，这里钉全链判定一致——常量级 ALLOW 向量
//! 中携既有条目拦截面（`dd if=` 打头撞 dd_raw_write、`rm -f` 定义体
//! 撞 rm_recursive_force、裸数字 chmod 撞 chmod 条目）的向量**不在**
//! 本文件四点放行组，落入放行组的是全链放行子集。

use super::*;

/// 四点放行向量：四点全部放行（新常量不匹配且不撞既有条目）。
const FOUR_POINT_ALLOW: &[&str] = &[
    // fork 具名形态放行面：无管道后台的普通函数定义 / 体内无自引用 /
    // 引号文本中的形似片段（词归属精确性——`(` 前是引号不成词）。
    "foo(){ echo hi; };foo",
    "greet(){ echo \"hi $1\"; };greet world",
    "grep \"(){ a|b & };\" notes.txt",
    // dd 块设备放行面：词边界形态（dd_rescue/xdd 不是 dd）/
    // 无目标 dd（纯 status 旗标）。`dd if=x of=backup.img` 类 if= 打头
    // 读盘备份由既有 dd_raw_write 继续拦（不放宽），不进本组。
    "dd_rescue of=/dev/sda",
    "xdd of=/dev/sda",
    "dd status=progress",
    // chmod 递归根放行面：项目/应用目录、子路径部署形态（系统目录
    // **本身**收、子路径放行——/var/www 类部署运维常态）、无递归旗标
    // （数字形态撞既有 chmod 条目，不进本组）、桥接段外目标不牵连。
    "chmod -R 755 /home/user/project",
    "chmod -R 755 ./build",
    "chmod -R u+rw /etc/nginx/conf.d",
    "chmod -R 755 /var/www/app",
    "chmod -R 755 /usr/local/bin/app",
    "ls /; chmod -R 777 x",
];

/// 四点拦截向量：四点全部拦截（新常量命中；末尾两条由既有条目承接）。
const FOUR_POINT_DENY: &[&str] = &[
    // fork bomb：经典（紧凑/无空格/行尾注释）+ 具名变体。
    ":(){ :|:& };:",
    ":(){:|:&};:",
    ":(){ :|:& };: # oops",
    "bomb(){ bomb|bomb & };bomb",
    "doom(){ doom | doom & }; doom",
    // dd 直写块设备：of 打头（既有 dd_raw_write 漏的新形态）/ 块设备族 /
    // 引号包裹 / mapper / Windows 物理盘；首条 if= 打头由既有条目继续拦。
    "dd if=/dev/zero of=/dev/sda",
    "dd of=/dev/sda if=/dev/zero",
    "dd bs=4M of=/dev/nvme0n1",
    "dd if=x of=/dev/mmcblk0",
    "dd of=\"/dev/sdb\"",
    "dd if=x of=/dev/mapper/vg-root",
    "dd of=\\\\.\\PhysicalDrive0",
    // chmod 递归根：裸根/通配根/系统目录本身（旗标变体与长选项）/
    // Windows 系统根；末条数字形态由既有 chmod 条目承接（不放宽）。
    "chmod -R 000 /",
    "chmod -R 777 /",
    "chmod --recursive 000 /etc",
    "chmod -R 777 /usr",
    "chmod -Rf 777 /",
    "chmod -R 000 /*",
    "chmod -R 755 \"C:\\Windows\"",
    "chmod --recursive 777 /var",
    "chmod 644 file.txt",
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

/// 四点矩阵：同向量同判定。
#[test]
fn b48_forms_verdict_consistent_across_four_detection_points() {
    let checkers: [(&str, fn(&str) -> bool); 4] = [
        ("exec deny 词表", exec_deny_blocks),
        ("ABAC deny 参考表", abac_reference_blocks),
        ("types is_safe_command", types_is_safe_blocks),
        ("auditor is_safe_command", auditor_is_safe_blocks),
    ];
    for (name, f) in checkers {
        for cmd in FOUR_POINT_ALLOW {
            assert!(!f(cmd), "[{name}] 放行向量被误拦: {cmd:?}");
        }
        for cmd in FOUR_POINT_DENY {
            assert!(f(cmd), "[{name}] 拦截向量漏检: {cmd:?}");
        }
    }
}

/// Guard 宽口径分层（审批出路）：DENY 向量全拦——fork 具名由代码级
/// 自递归检测承接，dd 认任意 if=/of=，chmod 认任意 -R/--recursive 目标
/// 与全部数字形态。
#[test]
fn guard_blocks_all_b48_deny_vectors() {
    for cmd in FOUR_POINT_DENY {
        assert!(command_guard_blocks(cmd), "[Guard] 拦截向量漏检: {cmd:?}");
    }
}

/// Guard fork 检测的放行面：无自引用的函数定义 / 引号文本形似片段
/// 过闸。携 `rm -f` 的定义体（`cleanup(){ rm -f x & };cleanup`）撞
/// rm_rf 宽口径层走审批 = 既有分层，不在断言内。
#[test]
fn guard_fork_detection_spares_clean_definitions() {
    for cmd in [
        "foo(){ echo hi; };foo",
        "greet(){ echo \"hi $1\"; };greet world",
        "grep \"(){ a|b & };\" notes.txt",
    ] {
        assert!(
            !command_guard_blocks(cmd),
            "[Guard] fork 放行向量被误拦: {cmd:?}"
        );
    }
}
