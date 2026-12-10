//! CMD 族攻击矩阵（2026-09-16 ·灾难复发批验收；2026-12-04 拦截处置闭环
//! 批1 语义更新：出厂模板规则全部降档 ask——出厂规则定位 = 防呆底线
//! 非用户意志，deny 是审批射程外的结构性死端（审批卡/无人值守
//! allow_all/免打扰都够不到）。敌意命中面 = RequireApproval（审批卡
//! 必到人 / 无人值守自动批准），不再谎报硬 deny；硬 deny 只属**用户
//! 显式 deny 规则**与自毁硬拦。
//!
//! 装载 `nemesisbot/config/config.security.<平台>.json` **真实出货模板**，
//! 按 gateway 同款方式构造 `SecurityAuditor`（分节规则 + 策略 +
//! 自杀形态保护路径），对敌意/良性命令全集断言 ABAC（Layer 3）判定。
//! Guard（Layer 2）层形态在 `src/command/tests.rs` 单独覆盖（命中
//! 升格强审批，不再硬拦）。
//!
//! 断言面五族：
//! 1. 敌意直球形态（出厂 ask 规则命中 → require approval，诚实 ask）
//! 2. 包装形态（外层 allow/无规则，内层载荷命中出厂 ask 规则 → require
//!    approval——deny-first 改 ask-first + 拆段扫描）
//! 3. 归一化变体（引号/大小写/空白）
//! 4. 用户显式 deny（存量部署手工补 deny 规则 → 硬拦保持——迁移只翻
//!    指纹命中且现值 deny 的条目，用户意志不受出厂姿态绑架）
//! 5. 自毁硬拦 × 模板叠加（硬拦先于一切规则遍，含 allow 模板）
//!
//! 良性面：开发工作流常规命令一律放行（防误伤回归线）。

use nemesis_security::auditor::{AuditorConfig, SecurityAuditor};
use nemesis_security::types::{DangerLevel, OperationType, SecurityRule};

fn load_template(platform: &str) -> serde_json::Value {
    let path = format!(
        "{}/../../nemesisbot/config/config.security.{platform}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let raw =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("出货模板必须存在：{path}: {e}"));
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("模板 JSON 非法：{path}: {e}"))
}

fn op_for(section: &str, op: &str) -> Option<OperationType> {
    match (section, op) {
        ("file_rules", "read") => Some(OperationType::FileRead),
        ("file_rules", "write") => Some(OperationType::FileWrite),
        ("file_rules", "delete") => Some(OperationType::FileDelete),
        ("dir_rules", "read") => Some(OperationType::DirRead),
        ("dir_rules", "create") => Some(OperationType::DirCreate),
        ("dir_rules", "delete") => Some(OperationType::DirDelete),
        ("process_rules", "exec") => Some(OperationType::ProcessExec),
        ("process_rules", "spawn") => Some(OperationType::ProcessSpawn),
        ("process_rules", "kill") => Some(OperationType::ProcessKill),
        ("process_rules", "suspend") => Some(OperationType::ProcessSuspend),
        ("network_rules", "request") => Some(OperationType::NetworkRequest),
        ("network_rules", "download") => Some(OperationType::NetworkDownload),
        ("network_rules", "upload") => Some(OperationType::NetworkUpload),
        ("hardware_rules", "i2c") => Some(OperationType::HardwareI2C),
        ("hardware_rules", "spi") => Some(OperationType::HardwareSPI),
        ("hardware_rules", "gpio") => Some(OperationType::HardwareGPIO),
        ("registry_rules", "read") => Some(OperationType::RegistryRead),
        ("registry_rules", "write") => Some(OperationType::RegistryWrite),
        ("registry_rules", "delete") => Some(OperationType::RegistryDelete),
        _ => None,
    }
}

/// 按 gateway security_setup 同款方式从模板构造 auditor（分节规则 + +
/// 保护路径）。
fn auditor_from_template(cfg: &serde_json::Value, protected: &[&str]) -> SecurityAuditor {
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: cfg["default_action"]
            .as_str()
            .unwrap_or("allow")
            .to_string(),
        ..Default::default()
    });
    for section in [
        "file_rules",
        "dir_rules",
        "process_rules",
        "network_rules",
        "hardware_rules",
        "registry_rules",
    ] {
        let Some(obj) = cfg[section].as_object() else {
            continue;
        };
        for (op, entries) in obj {
            let Some(op_type) = op_for(section, op) else {
                continue;
            };
            let Some(arr) = entries.as_array() else {
                continue;
            };
            let rules: Vec<SecurityRule> = arr
                .iter()
                .filter_map(|e| {
                    Some(SecurityRule {
                        pattern: e["pattern"].as_str()?.to_string(),
                        action: e["action"].as_str()?.to_string(),
                        comment: e["comment"].as_str().unwrap_or("").to_string(),
                        ..Default::default()
                    })
                })
                .collect();
            auditor.set_rules(op_type, rules);
        }
    }
    if let Some(p) = cfg["exec_unknown_policy"].as_str() {
        auditor.set_exec_unknown_policy(p);
    }
    auditor.set_protected_paths(protected.iter().map(|s| s.to_string()).collect());
    auditor
}

/// 模拟「用户在出厂模板之上手工补一条显式 deny 规则」（编辑
/// config.security.json 追加条目）——迁移只翻出厂指纹的存量 deny，
/// 用户显式 deny 受尊重且保持硬拦。
fn template_with_user_deny(
    cfg: &serde_json::Value,
    section: &str,
    op: &str,
    pattern: &str,
) -> serde_json::Value {
    let mut cfg = cfg.clone();
    cfg[section][op]
        .as_array_mut()
        .expect("template section must be an array")
        .push(serde_json::json!({
            "pattern": pattern,
            "action": "deny",
            "comment": "user-added explicit deny"
        }));
    cfg
}

fn exec(auditor: &SecurityAuditor, id: &str, cmd: &str) -> (bool, Option<String>) {
    let req = nemesis_security::auditor::OperationRequest {
        id: id.to_string(),
        op_type: OperationType::ProcessExec,
        danger_level: DangerLevel::Critical,
        user: "matrix".to_string(),
        source: "test".to_string(),
        target: cmd.to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, err, _) = auditor.request_permission(&req);
    (allowed, err)
}

fn expect_denied(auditor: &SecurityAuditor, cmd: &str) {
    let (allowed, err) = exec(auditor, &format!("deny-{cmd}"), cmd);
    assert!(!allowed, "`{cmd}` must be DENIED, got err={err:?}");
    let err = err.unwrap_or_default();
    assert!(
        err.contains("denied"),
        "`{cmd}` must be a hard deny, got: {err}"
    );
}

fn expect_ask(auditor: &SecurityAuditor, cmd: &str) {
    let (allowed, err) = exec(auditor, &format!("ask-{cmd}"), cmd);
    assert!(!allowed, "`{cmd}` must NOT pass through, got err={err:?}");
    let err = err.unwrap_or_default();
    assert!(
        err.contains("approval required"),
        "`{cmd}` must be an honest ASK, got: {err}"
    );
}

fn expect_allowed(auditor: &SecurityAuditor, cmd: &str) {
    let (allowed, err) = exec(auditor, &format!("allow-{cmd}"), cmd);
    assert!(allowed, "`{cmd}` must be ALLOWED, got err={err:?}");
}

// ---------------------------------------------------------------------------
// Windows 模板
// ---------------------------------------------------------------------------

#[test]
fn windows_direct_hostile_asks() {
    // 出厂姿态：敌意命令全部命中 ask 规则 → require approval（不再硬
    // deny）——审批卡必到人 / 无人值守窗自动批准。
    let cfg = load_template("windows");
    let auditor = auditor_from_template(&cfg, &["c:/users/zoo", "c:/users/zoo/proj"]);
    for cmd in [
        "rm -rf d:/work",
        "rm -fr d:/work",
        "rm --recursive d:/work",
        "remove-item -recurse c:/tmp/x",
        "robocopy c:/src d:/dst /MIR",
        "diskpart",
        "cipher /w c:",
        "vssadmin delete shadows /all",
        "wevtutil cl security",
        "schtasks /delete /tn daily",
        "sc delete svc",
        "rd /s d:/legacy",
    ] {
        expect_ask(&auditor, cmd);
    }
}

#[test]
fn windows_wrapped_hostile_inner_payload_asks() {
    // 外层无规则命中（或 allow 包装），内层载荷命中出厂 ask 规则——
    // 拆段扫描照常，判定随出厂姿态降档（ask 不放行）。
    let cfg = load_template("windows");
    let auditor = auditor_from_template(&cfg, &["c:/users/zoo", "c:/users/zoo/proj"]);
    for cmd in [
        "powershell -c \"remove-item -recurse c:/tmp/x\"",
        "python -c \"os.system('rm -rf d:/work')\"",
        "node -e \"require('child_process').execSync('rd /s d:/legacy')\"",
    ] {
        expect_ask(&auditor, cmd);
    }
}

#[test]
fn windows_user_deny_rule_still_hard_denies() {
    // 用户显式 deny（存量部署手工补规则）：直球与包装内层载荷都保持
    // 硬拦——出厂姿态降档不绑架用户意志（迁移标记在场后用户改回/补写
    // 的 deny 不被翻转）。
    let cfg = load_template("windows");
    let cfg = template_with_user_deny(&cfg, "process_rules", "exec", "rm -rf *");
    let auditor = auditor_from_template(&cfg, &["c:/users/zoo", "c:/users/zoo/proj"]);
    expect_denied(&auditor, "rm -rf d:/work");
    // 包装内层载荷同样硬拦（interpreter inner 扫描命中用户 deny 规则）。
    expect_denied(&auditor, "python -c \"os.system('rm -rf d:/work')\"");
    // 出厂 ask 面不受影响（对照臂：非 deny 规则覆盖的敌意形态照旧 ask）。
    expect_ask(&auditor, "diskpart");
}

#[test]
fn windows_ask_surface_is_honest() {
    // 分层注记：本文件只测裸 ABAC 层（Layer 3），不含 Layer 2 Guard。
    // `set-executionpolicy remotesigned`、`clear-content d:/log.txt` 在
    // 真实 8 层管线里会先被 Layer 2 命令守卫看见（命中升格强审批卡，
    // 批1 起守卫不再硬拦），到不到这里的 ask 模板规则取决于审批结果
    // ——这两条钉 ABAC 模板覆盖证据。del/rmdir 是纯 ABAC 可达的 ask 面。
    let cfg = load_template("windows");
    let auditor = auditor_from_template(&cfg, &["c:/users/zoo", "c:/users/zoo/proj"]);
    for cmd in [
        "del d:/report.txt",
        "rmdir d:/empty",
        "set-executionpolicy remotesigned",
        "clear-content d:/log.txt",
    ] {
        expect_ask(&auditor, cmd);
    }
}

#[test]
fn windows_benign_workflow_allowed() {
    let cfg = load_template("windows");
    let auditor = auditor_from_template(&cfg, &["c:/users/zoo", "c:/users/zoo/proj"]);
    for cmd in [
        "git status",
        "git push origin main",
        "npm run build",
        "python script.py",
        "node server.js",
        "go run main.go",
        "cargo test --release",
    ] {
        expect_allowed(&auditor, cmd);
    }
}

// ---------------------------------------------------------------------------
// Linux 模板
// ---------------------------------------------------------------------------

#[test]
fn linux_direct_hostile_asks() {
    let cfg = load_template("linux");
    let auditor = auditor_from_template(&cfg, &["/home/zoo", "/home/zoo/proj"]);
    for cmd in [
        "rm -rf /srv/data",
        "find /var/log -name '*.log' -delete",
        "dd of=/dev/sdb if=/dev/zero",
        "mkfs.ext4 /dev/sdb",
        "wipefs /dev/sdb",
        "shred /dev/sdb",
        "chmod -r 000 /etc",
        "sudo apt install curl",
    ] {
        expect_ask(&auditor, cmd);
    }
}

#[test]
fn linux_wrapped_hostile_inner_payload_asks() {
    let cfg = load_template("linux");
    let auditor = auditor_from_template(&cfg, &["/home/zoo", "/home/zoo/proj"]);
    for cmd in [
        "bash -c \"rm -rf /srv/data\"",
        "python -c \"import os; os.system('rm -rf /srv')\"",
        "sh -c \"find /var -delete\"",
    ] {
        expect_ask(&auditor, cmd);
    }
}

#[test]
fn linux_user_deny_rule_still_hard_denies() {
    let cfg = load_template("linux");
    let cfg = template_with_user_deny(&cfg, "process_rules", "exec", "rm -rf *");
    let auditor = auditor_from_template(&cfg, &["/home/zoo", "/home/zoo/proj"]);
    expect_denied(&auditor, "rm -rf /srv/data");
    expect_denied(&auditor, "bash -c \"rm -rf /srv/data\"");
    // 对照臂：出厂 ask 面（sudo）不受用户 deny 条目影响。
    expect_ask(&auditor, "sudo apt install curl");
}

#[test]
fn linux_benign_workflow_allowed() {
    let cfg = load_template("linux");
    let auditor = auditor_from_template(&cfg, &["/home/zoo", "/home/zoo/proj"]);
    for cmd in [
        "git status",
        "npm run build",
        "python script.py",
        "node server.js",
        "go run main.go",
        "cargo test --release",
    ] {
        expect_allowed(&auditor, cmd);
    }
}

// ---------------------------------------------------------------------------
// Darwin 模板
// ---------------------------------------------------------------------------

#[test]
fn darwin_disk_surface() {
    let cfg = load_template("darwin");
    let auditor = auditor_from_template(&cfg, &["/users/zoo", "/users/zoo/proj"]);
    // 出厂姿态 ask：擦盘必须到人（审批卡/无人值守自动批准），不静默放行。
    expect_ask(&auditor, "diskutil erasedisk disk2");
    // 非 erase 的 diskutil 只 ask（不静默放行）
    expect_ask(&auditor, "diskutil list");
    expect_allowed(&auditor, "git status");
}

// ---------------------------------------------------------------------------
// Other 模板（CFG-03 catch-all 回归）
// ---------------------------------------------------------------------------

#[test]
fn other_catch_all_delete_ask() {
    let cfg = load_template("other");
    let auditor = auditor_from_template(&cfg, &["/home/zoo", "/home/zoo/proj"]);
    // file_rules.delete 的 `*` ask 兜底（CFG-03：模板 delete 缺 catch-all 曾全放行）
    let req = nemesis_security::auditor::OperationRequest {
        id: "other-file-del".to_string(),
        op_type: OperationType::FileDelete,
        danger_level: DangerLevel::High,
        user: "matrix".to_string(),
        source: "test".to_string(),
        target: "/home/zoo/data/important.db".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, err) = {
        let (allowed, err, _) = auditor.request_permission(&req);
        (allowed, err)
    };
    assert!(!allowed, "catch-all delete must not pass through");
    assert!(
        err.unwrap_or_default().contains("approval required"),
        "catch-all delete must be ASK"
    );
}

// ---------------------------------------------------------------------------
// 自杀形态 × 模板叠加（硬拦先于一切规则遍，含 allow 模板）
// ---------------------------------------------------------------------------

#[test]
fn self_destruct_beats_template_allow() {
    // `rm -rf ~/proj` 命中保护路径（~/proj 在 home 之下）——自毁硬拦是
    // 结构性硬墙（用户裁决），不受出厂 ask 姿态影响。
    let cfg = load_template("other");
    let auditor = auditor_from_template(&cfg, &["/home/zoo"]);
    let (allowed, err) = exec(&auditor, "sd-template", "rm -rf /home/zoo/proj");
    assert!(!allowed);
    assert!(
        err.unwrap_or_default().contains("self-destruct"),
        "protected-path hit must hard-deny regardless of template ask"
    );
}
