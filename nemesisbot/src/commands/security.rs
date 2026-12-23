//! Security command - manage security settings, rules, approvals.

use crate::common;
use anyhow::Result;

// ---------------------------------------------------------------------------
// CLI action enums
// ---------------------------------------------------------------------------

#[derive(clap::Subcommand)]
pub enum SecurityAction {
    /// Show security status
    Status,
    /// Enable security module
    Enable,
    /// Disable security module
    Disable,
    /// Show or manage security configuration
    Config {
        #[command(subcommand)]
        action: Option<SecurityConfigAction>,
    },
    /// Show audit log
    Audit {
        #[command(subcommand)]
        action: Option<AuditAction>,
    },
    /// Manage security scanner
    // scanner feature 拆分后该子命令随 scanner 进出（implies security）
    #[cfg(feature = "scanner")]
    Scanner {
        #[command(subcommand)]
        action: ScannerAction,
    },
    /// Test a security check
    Test {
        /// Tool name to test
        #[arg(long)]
        tool: String,
        /// Arguments as JSON
        #[arg(long)]
        args: String,
    },
    /// Manage security rules
    Rules {
        #[command(subcommand)]
        action: RulesAction,
    },
    /// （#38 链式访问控制）Manage chain policies
    /// ({user → agent → tool/resource} 完整路径约束；声明命中的工具/实例
    /// 必须全链匹配任一条，否则送审批卡；未声明工具不受影响)
    Chains {
        #[command(subcommand)]
        action: ChainsAction,
    },
    /// Manage saved approval rules (always-allow memory)
    Approvals {
        #[command(subcommand)]
        action: ApprovalsAction,
    },
    /// Approve a pending operation
    Approve {
        /// Operation ID to approve
        id: String,
    },
    /// Deny a pending operation
    Deny {
        /// Operation ID to deny
        id: String,
        /// Reason for denial (optional)
        #[arg(trailing_var_arg = true)]
        reason: Vec<String>,
    },
    /// List pending approval requests
    Pending,
    /// Open security config in editor
    Edit,
    /// Reset security config to defaults
    #[command(name = "config-reset")]
    ConfigReset,
    /// Run an environment baseline check now (#12; report to logs/security_baseline/)
    Baseline,
    /// Run a behavior baseline analysis now (#54; report to logs/behavior_baseline/)
    Behavior,
    /// Run a per-user behavior baseline analysis now (#55 UEBA; report to logs/user_behavior_baseline/)
    UserBehavior,
    /// （引入）：安全校准——样本批量重放过规则
    /// 管线（**永不执行**），对照人工标注与（可选）guardian LLM 二审，产出
    /// 一致性报告到 workspace/logs/calibration/<ts>/（不改任何配置）。
    Calibrate {
        /// 样本文件（JSONL）：{"tool":"exec","args":{...},"actual":"block"|"allow","note":"可选"}
        #[arg(long)]
        samples: String,
        /// 额外跑 guardian LLM 二审（模型别名；缺省只对比规则层 vs 标注）
        #[arg(long)]
        judge_model: Option<String>,
        /// judge 逐样本间隔毫秒（防限流）
        #[arg(long, default_value_t = 200)]
        judge_interval_ms: u64,
    },
}

#[derive(clap::Subcommand)]
pub enum SecurityConfigAction {
    /// Show security configuration
    Show,
    /// Open security config in editor
    Edit,
    /// Reset security config to defaults
    Reset,
}

#[derive(clap::Subcommand)]
pub enum AuditAction {
    /// Show audit log entries
    Show {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Export audit log to file
    Export {
        /// Output file path
        output: String,
    },
    /// Show denied operations
    Denied,
}

/// Re-export ScannerAction from the standalone scanner module to avoid duplication.
#[cfg(feature = "scanner")]
pub use super::scanner::ScannerAction;

#[derive(clap::Subcommand)]
pub enum RulesAction {
    /// List security rules
    List {
        /// Filter by rule type (file/directory/process/network/hardware/registry)
        rule_type: Option<String>,
    },
    /// Add a security rule
    Add {
        /// Rule type: file, directory, process, network, hardware, registry
        rule_type: String,
        /// Operation to match
        operation: String,
        /// Pattern to match (supports * and ** wildcards)
        #[arg(long)]
        pattern: Option<String>,
        /// Action: allow, deny, or ask
        #[arg(long, default_value = "deny")]
        action: Option<String>,
    },
    /// Remove a security rule
    Remove {
        /// Rule type
        rule_type: String,
        /// Operation
        operation: String,
        /// Rule index
        index: usize,
    },
    /// Test a rule against a target path
    Test {
        /// Rule type
        rule_type: String,
        /// Operation
        operation: String,
        /// Target to test against rules
        target: String,
        /// Resource instance identity to test against rules
        /// (skill:<slug> / mcp:<server> / plugin:<slug>; rules with a
        /// `resource` constraint are skipped when omitted)
        #[arg(long)]
        resource: Option<String>,
    },
}

/// approvals 管理动作（always-allow 规则表）。
#[derive(clap::Subcommand)]
pub enum ApprovalsAction {
    /// List saved approval rules (always-allow memory)
    List,
    /// Clear all saved approval rules
    Clear,
}

/// （#38 链式访问控制）链条声明管理动作。
#[derive(clap::Subcommand)]
pub enum ChainsAction {
    /// List declared chains
    List,
    /// Add a chain rule (four glob dimensions; empty = unconstrained;
    /// `tool` is the applicability anchor and must be non-empty)
    Add {
        /// Tool name glob (e.g. `web_fetch`, `mcp_*`)
        #[arg(long)]
        tool: String,
        /// Resource instance glob (skill:<slug> / mcp:<server> / plugin:<slug>)
        #[arg(long, default_value = "")]
        resource: String,
        /// Initiating user glob (e.g. `human`, `cluster:*`)
        #[arg(long, default_value = "")]
        user: String,
        /// Source channel glob (e.g. `web`, `telegram`, `cluster`)
        #[arg(long, default_value = "")]
        source: String,
        /// Comment
        #[arg(long, default_value = "")]
        comment: String,
    },
    /// Remove a chain rule by list index (1-based from `chains list`)
    Remove {
        /// Chain index
        index: usize,
    },
    /// Preview chain evaluation for a request (PASS / APPROVAL / PASS-UNCONSTRAINED)
    Test {
        /// Tool name to test
        tool: String,
        /// Resource instance identity to test
        #[arg(long, default_value = "")]
        resource: String,
        /// Initiating user to test
        #[arg(long, default_value = "")]
        user: String,
        /// Source channel to test
        #[arg(long, default_value = "")]
        source: String,
    },
}

// ---------------------------------------------------------------------------
// Rule types and helpers
// ---------------------------------------------------------------------------

const VALID_RULE_TYPES: &[&str] = &[
    "file",
    "directory",
    "process",
    "network",
    "hardware",
    "registry",
];

/// Valid operations per rule type.
fn valid_operations_for_type(rule_type: &str) -> &[&str] {
    match rule_type {
        "file" => &["read", "write", "delete"],
        "directory" => &["read", "create", "delete"],
        "process" => &["exec", "spawn", "kill", "suspend"],
        "network" => &["request", "download", "upload"],
        "hardware" => &["i2c", "spi", "gpio"],
        "registry" => &["read", "write", "delete"],
        _ => &[],
    }
}

/// CFG-02（横扫存量加固）：rules 子命令曾读写死键 `rules.*`
/// （`{file:[],directory:[]...}` 平铺）——生产真相源是
/// `file_rules`/`dir_rules`/`process_rules`... 分节 + 每节按操作名分组的
/// `{pattern,action,comment}` 数组（见 security_setup::load_security_rules）。
/// 旧实现对死键的一切增删测试都不影响运行时行为（用户以为加白实际没加）。
/// 现全部对齐权威定义；类型→分节名单一映射如下。
fn section_name_for_type(rule_type: &str) -> Option<&'static str> {
    match rule_type {
        "file" => Some("file_rules"),
        "directory" => Some("dir_rules"),
        "process" => Some("process_rules"),
        "network" => Some("network_rules"),
        "hardware" => Some("hardware_rules"),
        "registry" => Some("registry_rules"),
        _ => None,
    }
}

/// 取 `<分节>.<操作>` 规则数组的可变引用（缺节/缺操作时创建空数组；
/// 已存在的 null 归一为空容器——typed 保存会为空分节写出 `null`，
/// `or_insert_with` 不替换已有键，不归一则 push 静默落空）。
fn op_rules_mut<'a>(
    cfg: &'a mut serde_json::Value,
    section: &str,
    operation: &str,
) -> Option<&'a mut Vec<serde_json::Value>> {
    cfg.as_object_mut()?
        .entry(section.to_string())
        .and_modify(|v| {
            if v.is_null() {
                *v = serde_json::Value::Object(serde_json::Map::new());
            }
        })
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
        .as_object_mut()?
        .entry(operation.to_string())
        .and_modify(|v| {
            if v.is_null() {
                *v = serde_json::Value::Array(vec![]);
            }
        })
        .or_insert_with(|| serde_json::Value::Array(vec![]))
        .as_array_mut()
}

/// 取 `<分节>.<操作>` 规则数组的只读引用（缺失 = None）。
fn op_rules<'a>(
    cfg: &'a serde_json::Value,
    section: &str,
    operation: &str,
) -> Option<&'a Vec<serde_json::Value>> {
    cfg.get(section)?.get(operation)?.as_array()
}

/// Read the security config raw（真相源即磁盘文件；缺失时给最小骨架）。
fn read_rules_config(security_cfg: &std::path::Path) -> Result<serde_json::Value> {
    if security_cfg.exists() {
        let data = nemesis_utils::fsutil::read_config_string(security_cfg)?;
        Ok(serde_json::from_str(&data)?)
    } else {
        Ok(default_security_config())
    }
}

/// 最小出厂骨架。注意（B- 复核）：这是「出厂模板形态」的
/// 近似（用户裁决值），**不是**「缺文件时 runtime 的默认」——
/// config.security.json 缺失时 load_security_rules 提前返回，auditor 保持
/// 构造默认 `default_action: "deny"`；而本骨架写盘后下次启动生效的是
/// `allow`。即：对一个缺文件系统执行 reset/写盘类命令 = 从 deny 放宽到
/// allow，属显式的出厂姿态选择（与出厂模板 default_action=allow 一致），
/// 非静默降级。
fn default_security_config() -> serde_json::Value {
    serde_json::json!({
        "default_action": "allow",
        "exec_unknown_policy": "allow",
        "guardian_failure_policy": "ask"
    })
}

fn write_rules_config(security_cfg: &std::path::Path, cfg: &serde_json::Value) -> Result<()> {
    let dir = security_cfg.parent().unwrap();
    let _ = std::fs::create_dir_all(dir);
    // 统一原子写入（security 规则配置）。
    nemesis_utils::write_file_atomic(
        &security_cfg.to_string_lossy(),
        serde_json::to_string_pretty(cfg)
            .unwrap_or_default()
            .as_bytes(),
        0o600,
    )
    .map_err(anyhow::Error::msg)?;
    Ok(())
}

/// `security rules test` 预览的路径臂匹配（file/registry 等路径型 op）。
/// 刻意薄委托 [`nemesis_security::matcher::match_path_rule`]——与 auditor
/// 执行管线同一真相源。此前本位置是一份本地 DP 双拷贝：缺「无分隔符通配
/// = 全局匹配」特例（`*.key` 打不中子目录 deny 目标）、无 Windows 大小写
/// 折叠（deny 规则被大小写变体预览漏判，fail-open 方向）、`?` 语义相反
/// （预览当单字符通配 / 运行时按字面转义）——三类场景预览与真实判定分叉
/// （闭环-13 只补了 exec 臂，路径半边漏网；回归锁 tests.rs 预览语义组）。
fn preview_path_match(pattern: &str, target: &str) -> bool {
    nemesis_security::matcher::match_path_rule(pattern, target)
}

// ---------------------------------------------------------------------------
// Rules sub-commands
// ---------------------------------------------------------------------------

/// 列出「总是允许」规则表（`<workspace>/config/approval_rules.json`，
/// 路径真相源 nemesis-path；文件缺失/为空都诚实展示空表）。
fn cmd_approvals_list(home: &std::path::Path) -> Result<()> {
    let path =
        nemesis_path::resolve_approval_rules_path_in_workspace(&common::workspace_path(home));
    println!("Approval Rules (always-allow memory)");
    println!("=====================================");
    println!("File: {}", path.display());
    if !path.exists() {
        println!("(none — no always-allow rules saved)");
        return Ok(());
    }
    // read_config_string 剥 BOM——与运行期 loader（approval_rules.rs 同文件
    // 已走 helper）同口径：BOM 文件运行期规则生效而 CLI 列表报 parse 错 =
    // 同文件读面分裂（BUG-20261103-334 同族）。
    let raw = nemesis_utils::fsutil::read_config_string(&path)?;
    let rules: Vec<serde_json::Value> = serde_json::from_str(&raw)?;
    if rules.is_empty() {
        println!("(empty)");
        return Ok(());
    }
    for (i, r) in rules.iter().enumerate() {
        let op = r.get("op").and_then(|v| v.as_str()).unwrap_or("?");
        let pattern = r.get("pattern").and_then(|v| v.as_str()).unwrap_or("?");
        let action = r.get("action").and_then(|v| v.as_str()).unwrap_or("?");
        let created = r.get("created_at").and_then(|v| v.as_str()).unwrap_or("");
        println!(
            "  [{}] {} pattern='{}' action={} created={}",
            i + 1,
            op,
            pattern,
            action,
            created
        );
    }
    Ok(())
}

/// 清空「总是允许」规则表（写回空表，文件保留；运行中 gateway 的
/// HotReloader 经 mtime 感知）。与「总是允许」写入侧（persist_auto_allow_rule
/// 的 RMW）互斥：全程持 config 家族写串行锁——计数读与清空写之间若插入
/// 并发 RMW，旧实现会把已清规则复活（last-write-wins 丢清空）而 CLI 仍
/// 打印 Cleared N。WSAPI approvals_clear 同锁（同类横扫四期）。
fn cmd_approvals_clear(home: &std::path::Path) -> Result<()> {
    // 旧实现不持锁，与 WSAPI 同名命令及 persist 侧
    // 「双写者互斥」不变量漂移——锁先于计数读与写盘（临界区覆盖全程）。
    let _cfg_serial = nemesis_config::config_write_lock();
    let path =
        nemesis_path::resolve_approval_rules_path_in_workspace(&common::workspace_path(home));
    let removed = if path.exists() {
        // read_config_string 剥 BOM（同 list 臂口径：BOM 文件计数不失真）。
        let raw = nemesis_utils::fsutil::read_config_string(&path)?;
        serde_json::from_str::<Vec<serde_json::Value>>(&raw)
            .map(|v| v.len())
            .unwrap_or(0)
    } else {
        0
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // 统一原子写入（approval 规则表清空）。
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), b"[]\n", 0o600)
        .map_err(anyhow::Error::msg)?;
    println!("Cleared {} approval rule(s): {}", removed, path.display());
    Ok(())
}

fn cmd_rules_list(security_cfg: &std::path::Path, rule_type: Option<&str>) -> Result<()> {
    let cfg = read_rules_config(security_cfg)?;

    println!("Security Rules");
    println!("==============");

    let types_to_show = if let Some(rt) = rule_type {
        if !VALID_RULE_TYPES.contains(&rt) {
            println!(
                "Invalid rule type: {}. Valid types: {:?}",
                rt, VALID_RULE_TYPES
            );
            return Ok(());
        }
        vec![rt]
    } else {
        VALID_RULE_TYPES.to_vec()
    };

    let mut found_any = false;
    for rt in &types_to_show {
        let Some(section) = section_name_for_type(rt) else {
            continue;
        };
        let valid_ops = valid_operations_for_type(rt);
        let mut type_has_rules = false;
        let mut type_output = String::new();
        for op in valid_ops {
            if let Some(arr) = op_rules(&cfg, section, op) {
                if arr.is_empty() {
                    continue;
                }
                if !type_has_rules {
                    type_has_rules = true;
                    found_any = true;
                    type_output.push_str(&format!("\n  [{}] ({})\n", rt, section));
                }
                for (i, entry) in arr.iter().enumerate() {
                    let pattern = entry.get("pattern").and_then(|v| v.as_str()).unwrap_or("*");
                    let action = entry
                        .get("action")
                        .and_then(|v| v.as_str())
                        .unwrap_or("deny");
                    type_output.push_str(&format!(
                        "    {} [{}]: pattern: {:<30} action: {}\n",
                        op, i, pattern, action
                    ));
                }
            }
        }
        print!("{}", type_output);
    }

    if !found_any {
        if rule_type.is_some() {
            println!("  No rules defined for this type.");
        } else {
            println!("  No rules defined.");
        }
    }
    Ok(())
}

fn cmd_rules_add(
    security_cfg: &std::path::Path,
    rule_type: &str,
    operation: &str,
    pattern: Option<&str>,
    action: Option<&str>,
) -> Result<()> {
    if !VALID_RULE_TYPES.contains(&rule_type) {
        // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
        anyhow::bail!(
            "Invalid rule type '{}'. Valid types: {:?}",
            rule_type,
            VALID_RULE_TYPES
        );
    }

    // Validate operation for this type
    let valid_ops = valid_operations_for_type(rule_type);
    if !valid_ops.contains(&operation) {
        // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
        anyhow::bail!(
            "Invalid {} operation '{}'. Valid: {}",
            rule_type,
            operation,
            valid_ops.join(", ")
        );
    }

    let action_val = action.unwrap_or("deny");
    if action_val != "allow" && action_val != "deny" && action_val != "ask" {
        // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
        anyhow::bail!(
            "Invalid action '{}'. Must be 'allow', 'deny', or 'ask'.",
            action_val
        );
    }

    let Some(section) = section_name_for_type(rule_type) else {
        return Ok(());
    };
    let mut cfg = read_rules_config(security_cfg)?;

    match op_rules_mut(&mut cfg, section, operation) {
        Some(arr) => {
            arr.push(serde_json::json!({
                "pattern": pattern.unwrap_or("*"),
                "action": action_val,
                "comment": ""
            }));
        }
        None => {
            // 复核：此前无条件打印成功——`op_rules_mut` 返回
            // None（分节/操作层是 null 或类型不符）时规则根本没写进去，
            // 「以为加白实际没加」的假姿态复发。诚实报错退出。
            // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
            anyhow::bail!(
                "failed to add rule: section '{}.{}' exists but is not a rules array (malformed config?). Fix or remove the '{}' section manually.",
                section,
                operation,
                section
            );
        }
    }

    write_rules_config(security_cfg, &cfg)?;
    println!(
        "Rule added: [{} {}] {} -> {}",
        section,
        operation,
        pattern.unwrap_or("*"),
        action_val
    );
    if action_val == "ask" {
        println!("NOTE: 'ask' = requires interactive approval (an approval card is shown).");
    }
    println!("NOTE: Restart the gateway (or reload config) for the change to take effect.");
    Ok(())
}

fn cmd_rules_remove(
    security_cfg: &std::path::Path,
    rule_type: &str,
    operation: &str,
    index: usize,
) -> Result<()> {
    if !VALID_RULE_TYPES.contains(&rule_type) {
        println!(
            "Invalid rule type: {}. Valid types: {:?}",
            rule_type, VALID_RULE_TYPES
        );
        return Ok(());
    }

    let Some(section) = section_name_for_type(rule_type) else {
        return Ok(());
    };
    let mut cfg = read_rules_config(security_cfg)?;

    // index 与 `rules list` 输出的操作内序号一致（同源数组位置）。
    let removed = op_rules_mut(&mut cfg, section, operation).and_then(|arr| {
        if index < arr.len() {
            Some(arr.remove(index))
        } else {
            None
        }
    });

    match removed {
        Some(entry) => {
            write_rules_config(security_cfg, &cfg)?;
            println!(
                "Rule removed: [{} {}] #{} pattern={}",
                section,
                operation,
                index,
                entry.get("pattern").and_then(|v| v.as_str()).unwrap_or("?")
            );
            println!("NOTE: Restart the gateway (or reload config) for the change to take effect.");
        }
        None => {
            println!("Rule not found: [{} {}] #{}", section, operation, index);
        }
    }
    Ok(())
}

fn cmd_rules_test(
    security_cfg: &std::path::Path,
    rule_type: &str,
    operation: &str,
    target: &str,
    resource: Option<&str>,
) -> Result<()> {
    if !VALID_RULE_TYPES.contains(&rule_type) {
        println!(
            "Invalid rule type: {}. Valid types: {:?}",
            rule_type, VALID_RULE_TYPES
        );
        return Ok(());
    }
    let valid_ops = valid_operations_for_type(rule_type);
    if !valid_ops.contains(&operation) {
        // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
        anyhow::bail!(
            "Invalid {} operation '{}'. Valid: {}",
            rule_type,
            operation,
            valid_ops.join(", ")
        );
    }

    let Some(section) = section_name_for_type(rule_type) else {
        return Ok(());
    };
    let cfg = read_rules_config(security_cfg)?;
    let rules = op_rules(&cfg, section, operation);

    println!("Rule Test Result");
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    println!("  Section:    {} ({})", section, rule_type);
    println!("  Operation:  {}", operation);
    println!("  Target:     {}", target);
    println!(
        "  Resource:   {}",
        resource.unwrap_or("(未给——资源约束规则不参与)")
    );
    println!();

    // CMD-01 对齐：与运行时 auditor 相同的 deny→ask→allow 三遍扫 +
    // 匹配语义（process 类走命令归一化 + 锚定命令匹配；其余走路径
    // 通配匹配）。无命中落 default_action。CMD-12 同款 + 复检批桶语义：
    // deny/ask = 任一段命中即拦（另并整串锚定兜底）；allow = 全部段
    // 命中才放；段先剥透明前缀（env 赋值 + 透传包装器，与归约端同一
    // 判定核心）再匹配，透明/原样双形态（显式包装头规则照常生效）。
    // 闭环-13：exec 段准备/桶匹配消费
    // `matcher::{exec_rule_prepare, exec_rule_bucket_match}`，路径臂消费
    // `matcher::match_path_rule`（[`preview_path_match`] 薄委托）——两臂
    // 与 auditor 执行管线同一真相源（此前是字节级双拷贝，漂移即预览与
    // 真实判定分叉）。
    // 诚实边界：本预览**不含**解释器内层载荷扫描（auditor 内层载荷扫描的
    // glob_contains + 危险结构词表第二道）——`security rules test` 对
    // `python -c "os.system('rm -rf /')"` 可能显示无命中，运行时仍会被
    // 内层扫描拦下；预览偏松方向，结论以运行时审计为准。放行臂与无规则
    // 出口的 flag/env 二次校验已同源（见下方 `second_check` / 出口校验）。
    let is_command_op = rule_type == "process";
    // BUG-20261116-037：network 族与运行时 auditor 同源消费
    // `matcher::match_network_rule`（URL host 归位 + 整串兜底）——此前
    // 预览走路径通配语义（`preview_path_match`），同一批网络规则在预览
    // 与运行时是两种语义（闭环-13 单一真相源缺口）。
    let is_network_op = rule_type == "network";
    // 命令行 op（exec/spawn）：不透明包装闸与放行臂二次校验只对它们
    // 生效（kill/suspend 的 target 是 PID 非命令行，与运行时同界）。
    let is_exec_or_spawn = matches!(operation, "exec" | "spawn");
    // 段准备产物：三遍扫、不透明闸、放行臂二次校验共用一次。
    let exec_segs = is_command_op.then(|| nemesis_security::matcher::exec_rule_prepare(target));
    let pattern_matches = |bucket: &str, pattern: &str| -> bool {
        if let Some(segs) = exec_segs.as_ref() {
            nemesis_security::matcher::exec_rule_bucket_match(
                bucket,
                pattern,
                &nemesis_security::matcher::normalize_exec_command(target),
                segs,
            )
        } else if is_network_op {
            nemesis_security::matcher::match_network_rule(pattern, target)
        } else {
            preview_path_match(pattern, target)
        }
    };

    let mut matched: Option<(usize, String, String)> = None;
    if let Some(arr) = rules {
        for want in ["deny", "ask", "allow"] {
            for (i, rule) in arr.iter().enumerate() {
                let action = rule
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("deny");
                let bucket = match action {
                    "deny" | "denied" => "deny",
                    "ask" | "require_approval" | "approval" | "pending" => "ask",
                    "allow" | "allowed" => "allow",
                    _ => "deny",
                };
                if bucket != want {
                    continue;
                }
                let pattern = rule.get("pattern").and_then(|v| v.as_str()).unwrap_or("*");
                // （#37 实例级权限）资源闸与 auditor 同源
                // （`match_resource_rule`）：实例规则不打身份不明的请求
                // （--resource 缺席 → 资源约束规则整体不参与，与运行时
                // 「请求身份缺席 = 实例规则不命中」同一语义）。
                let rule_resource = rule.get("resource").and_then(|v| v.as_str()).unwrap_or("");
                if !rule_resource.is_empty() {
                    let req_res = resource.unwrap_or("");
                    if req_res.is_empty()
                        || !nemesis_security::matcher::match_resource_rule(rule_resource, req_res)
                    {
                        continue;
                    }
                }
                if pattern_matches(bucket, pattern) {
                    matched = Some((i, pattern.to_string(), action.to_string()));
                    break;
                }
            }
            if matched.is_some() {
                break;
            }
        }
    }

    // 放行出口二次校验（复核批，2026-12-18）——与运行时 auditor 同序：
    // 不透明包装闸 → 敏感 flag → 危险 env 键 → 命令替换。此前预览只带
    // flag 一道且无命中臂不读 `exec_unknown_policy`，同一命令在预览与
    // 运行时是两种结论（闭环-13 单一真相源缺口的 CLI 侧）。
    let opaque_reason = "opaque wrapper (透传包装器选项不可解析，内层命令静态不可见，需要人工确认)";
    let second_check = |pattern: &str| -> Option<(&'static str, String)> {
        if !is_exec_or_spawn {
            return None;
        }
        if exec_segs.as_ref().is_some_and(|s| s.has_opaque) {
            return Some(("ASK", opaque_reason.to_string()));
        }
        let flags = nemesis_security::matcher::scan_dangerous_flags(target);
        if !flags.is_empty() {
            return Some((
                "ASK",
                format!(
                    "sensitive flag_hit={} behind allow rule `{}` (需要重新确认)",
                    flags.join(","),
                    pattern
                ),
            ));
        }
        let env_keys = nemesis_security::matcher::scan_dangerous_env_assignments(target);
        if !env_keys.is_empty() {
            return Some((
                "ASK",
                format!(
                    "sensitive env_hit={} behind allow rule `{}` (env 赋值注入执行面，需要重新确认)",
                    env_keys.join(","),
                    pattern
                ),
            ));
        }
        if nemesis_security::matcher::has_dynamic_expansion(target)
            && !nemesis_security::matcher::pattern_has_dynamic_sigil(pattern)
        {
            return Some((
                "ASK",
                format!(
                    "command substitution/expansion behind allow rule `{}` (动态构造命令静态不可解析，需要人工确认)",
                    pattern
                ),
            ));
        }
        None
    };
    // 无规则放行出口二次校验（复核批）：运行时 auditor 的出口闸同源
    // （`matcher::no_rule_allow_exit_hit`——git 族 + 危险 env 键 + 动态
    // 展开形态）。
    let exit_check = |via: &str| -> Option<String> {
        if !is_exec_or_spawn {
            return None;
        }
        nemesis_security::matcher::no_rule_allow_exit_hit(target, via).map(|(_, reason)| reason)
    };

    let action_label = |action: &str| match action {
        "allow" | "allowed" => ("ALLOWED", "allowed"),
        "ask" | "require_approval" => ("ASK", "requires approval"),
        _ => ("DENIED", "denied"),
    };
    let (icon, reason): (&'static str, String) = match matched {
        Some((i, pattern, action)) => {
            println!("  Matched rule [{}]: {} -> {}", i, pattern, action);
            let (icon, label) = action_label(&action);
            let downgraded = if action == "allow" || action == "allowed" {
                second_check(&pattern)
            } else {
                None
            };
            downgraded.unwrap_or_else(|| (icon, format!("Matched rule ({})", label)))
        }
        None => {
            // exec/spawn 无命中：运行时先过不透明包装闸（位置在 allow 遍
            // 之前），再落 `exec_unknown_policy`（键缺席或值非法 = 落
            // default_action，与 security_setup「键存在才注入」同语义）。
            let opaque = is_exec_or_spawn && exec_segs.as_ref().is_some_and(|s| s.has_opaque);
            let unknown_policy = if is_exec_or_spawn {
                cfg.get("exec_unknown_policy")
                    .and_then(|v| v.as_str())
                    .map(str::to_lowercase)
                    .filter(|p| matches!(p.as_str(), "allow" | "ask" | "deny"))
            } else {
                None
            };
            if opaque {
                ("ASK", opaque_reason.to_string())
            } else if let Some(policy) = unknown_policy {
                // 出口闸先于放行（allow 臂）：命中 = 降级 ASK，其余姿态
                // （ask/deny）不经过出口闸，与运行时同序。
                let exit_hit = if policy == "allow" {
                    exit_check(&format!("exec_unknown_policy={policy}"))
                } else {
                    None
                };
                match exit_hit {
                    Some(reason) => ("ASK", reason),
                    None => {
                        let (icon, label) = action_label(&policy);
                        (
                            icon,
                            format!(
                                "No rule matched; exec_unknown_policy={policy} ({label}) applies"
                            ),
                        )
                    }
                }
            } else {
                let default_action = cfg
                    .get("default_action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("deny");
                let exit_hit = if matches!(default_action, "allow" | "allowed") {
                    exit_check(&format!("default_action={default_action}"))
                } else {
                    None
                };
                match exit_hit {
                    Some(reason) => ("ASK", reason),
                    None => {
                        let (icon, label) = action_label(default_action);
                        (
                            icon,
                            format!(
                                "No rule matched; default_action={default_action} ({label}) applies"
                            ),
                        )
                    }
                }
            }
        }
    };

    println!();
    println!("  Result:  {}", icon);
    println!("  Reason:  {}", reason);
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    Ok(())
}

// ---------------------------------------------------------------------------
// （#38 链式访问控制）Chains sub-commands
// ---------------------------------------------------------------------------

/// 读盘上 chains 数组（真相源 = config.security.json 顶层键 `chains`）。
fn read_chains(security_cfg: &std::path::Path) -> Result<Vec<serde_json::Value>> {
    let cfg = read_rules_config(security_cfg)?;
    Ok(cfg
        .get("chains")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default())
}

fn cmd_chains_list(security_cfg: &std::path::Path) -> Result<()> {
    let chains = read_chains(security_cfg)?;
    println!("Chain Policies (#38 链式访问控制)");
    println!("=====================================");
    println!("File: {}", security_cfg.display());
    if chains.is_empty() {
        println!("(empty — 链条闸关闭，所有工具维持原样)");
        return Ok(());
    }
    for (i, c) in chains.iter().enumerate() {
        let g = |k: &str| {
            c.get(k)
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("*（任意）")
        };
        println!(
            "  [{}] tool='{}' resource='{}' user='{}' source='{}'",
            i + 1,
            g("tool"),
            g("resource"),
            g("user"),
            g("source")
        );
        if let Some(comment) = c
            .get("comment")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            println!("      comment: {comment}");
        }
    }
    Ok(())
}

fn cmd_chains_add(
    security_cfg: &std::path::Path,
    tool: &str,
    resource: &str,
    user: &str,
    source: &str,
    comment: &str,
) -> Result<()> {
    anyhow::ensure!(
        !tool.trim().is_empty(),
        "tool 是适用域锚点，必须非空（如 --tool web_fetch / --tool \"mcp_*\"）"
    );
    let _cfg_serial = nemesis_config::config_write_lock();
    let mut cfg = read_rules_config(security_cfg)?;
    let entry = serde_json::json!({
        "tool": tool,
        "resource": resource,
        "user": user,
        "source": source,
        "comment": comment,
    });
    if !cfg.get("chains").is_some_and(|v| v.is_array()) {
        cfg["chains"] = serde_json::Value::Array(vec![]);
    }
    cfg.get_mut("chains")
        .and_then(|v| v.as_array_mut())
        .expect("chains array ensured above")
        .push(entry);
    write_rules_config(security_cfg, &cfg)?;
    println!("Chain added: tool='{tool}' resource='{resource}' user='{user}' source='{source}'");
    println!("（运行中 gateway 需重启或重载 config.security.json 后生效）");
    Ok(())
}

fn cmd_chains_remove(security_cfg: &std::path::Path, index: usize) -> Result<()> {
    anyhow::ensure!(index >= 1, "index 从 1 开始（chains list 的编号）");
    let _cfg_serial = nemesis_config::config_write_lock();
    let mut cfg = read_rules_config(security_cfg)?;
    let arr = cfg
        .get_mut("chains")
        .and_then(|v| v.as_array_mut())
        .ok_or_else(|| anyhow::anyhow!("no chains declared"))?;
    anyhow::ensure!(
        index <= arr.len(),
        "index {index} 超界（当前 {} 条）",
        arr.len()
    );
    let removed = arr.remove(index - 1);
    write_rules_config(security_cfg, &cfg)?;
    println!("Removed chain [{index}]: {}", removed);
    Ok(())
}

/// `security chains test` 预览：与 runtime `evaluate_chains` 同一真相源
/// （matcher::match_resource_rule / match_chain_dim 薄委托）。三臂输出：
/// PASS-UNCONSTRAINED（无适用链条）/ PASS（第 N 条全配）/ APPROVAL（适用
/// 但无一全配 → 审批卡）。
fn cmd_chains_test(
    security_cfg: &std::path::Path,
    tool: &str,
    resource: &str,
    user: &str,
    source: &str,
) -> Result<()> {
    use nemesis_security::matcher::{match_chain_dim, match_resource_rule};
    let chains = read_chains(security_cfg)?;
    println!("Chain Policy Test");
    println!("  tool='{tool}' resource='{resource}' user='{user}' source='{source}'");
    let mut any_applicable = false;
    for (idx, c) in chains.iter().enumerate() {
        let dim = |k: &str| c.get(k).and_then(|v| v.as_str()).unwrap_or("");
        let c_tool = dim("tool");
        let c_resource = dim("resource");
        let c_user = dim("user");
        let c_source = dim("source");
        if c_tool.is_empty() || !match_resource_rule(c_tool, tool) {
            continue;
        }
        let resource_ok = c_resource.is_empty()
            || (!resource.is_empty() && match_resource_rule(c_resource, resource));
        if !resource_ok {
            continue;
        }
        any_applicable = true;
        let user_ok = match_chain_dim(c_user, user);
        let source_ok = match_chain_dim(c_source, source);
        println!(
            "  chain [{}] tool✓ resource{} user{} source{}",
            idx + 1,
            if c_resource.is_empty() {
                "=*"
            } else if resource_ok {
                "✓"
            } else {
                "✗"
            },
            if c_user.is_empty() {
                "=*"
            } else if user_ok {
                "✓"
            } else {
                "✗"
            },
            if c_source.is_empty() {
                "=*"
            } else if source_ok {
                "✓"
            } else {
                "✗"
            },
        );
        if user_ok && source_ok {
            println!("  Result: PASS (chain [{}] fully matches)", idx + 1);
            println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
            return Ok(());
        }
    }
    if any_applicable {
        println!("  Result: APPROVAL（适用链条无一全配 → 审批卡人工裁决）");
    } else {
        println!("  Result: PASS-UNCONSTRAINED（无适用链条，维持原样）");
    }
    println!("━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━");
    Ok(())
}

fn cmd_approve(security_cfg: &std::path::Path, id: &str) -> Result<()> {
    let pending_path = security_cfg
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("workspace")
        .join("security")
        .join("pending.json");

    if !pending_path.exists() {
        println!("No pending operations found.");
        return Ok(());
    }

    let data = std::fs::read_to_string(&pending_path)?;
    let mut pending: Vec<serde_json::Value> = serde_json::from_str(&data)?;
    let before = pending.len();
    pending.retain(|p| p.get("id").and_then(|v| v.as_str()) != Some(id));

    if pending.len() < before {
        // 统一原子写入（security 待审批清单）。
        nemesis_utils::write_file_atomic(
            &pending_path.to_string_lossy(),
            serde_json::to_string_pretty(&pending)
                .unwrap_or_default()
                .as_bytes(),
            0o600,
        )
        .map_err(anyhow::Error::msg)?;
        println!("Operation {} approved.", id);
    } else {
        println!("Operation {} not found.", id);
    }
    Ok(())
}

fn cmd_deny(security_cfg: &std::path::Path, id: &str, reason: Option<&str>) -> Result<()> {
    let pending_path = security_cfg
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("workspace")
        .join("security")
        .join("pending.json");

    if !pending_path.exists() {
        println!("No pending operations found.");
        return Ok(());
    }

    let data = std::fs::read_to_string(&pending_path)?;
    let mut pending: Vec<serde_json::Value> = serde_json::from_str(&data)?;
    let before = pending.len();
    pending.retain(|p| p.get("id").and_then(|v| v.as_str()) != Some(id));

    if pending.len() < before {
        // 统一原子写入（security 待审批清单）。
        nemesis_utils::write_file_atomic(
            &pending_path.to_string_lossy(),
            serde_json::to_string_pretty(&pending)
                .unwrap_or_default()
                .as_bytes(),
            0o600,
        )
        .map_err(anyhow::Error::msg)?;
        println!(
            "Operation {} denied.{}",
            id,
            reason
                .map(|r| format!(" Reason: {}", r))
                .unwrap_or_default()
        );
    } else {
        println!("Operation {} not found.", id);
    }
    Ok(())
}

/// pending.json 解析（BUG-20261126-119）：腐坏文件必须响亮报错——原
/// `unwrap_or_default()` 形态把解析失败塌缩成空列表，CLI 谎报
/// 「No pending operations」（文件存在且腐坏 ≠ 无待审批）。安全状态
/// 展示的读侧失败不得洗白成合法空态；空数组 `[]` 是合法空态照常放行。
fn parse_pending(data: &str) -> Result<Vec<serde_json::Value>> {
    serde_json::from_str(data)
        .map_err(|e| anyhow::anyhow!("pending.json 解析失败（文件损坏）：{e}"))
}

fn cmd_pending(security_cfg: &std::path::Path) -> Result<()> {
    let pending_path = security_cfg
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("workspace")
        .join("security")
        .join("pending.json");

    println!("Pending Approvals");
    println!("==================");

    if !pending_path.exists() {
        println!("  No pending operations.");
        return Ok(());
    }

    let data = std::fs::read_to_string(&pending_path)?;
    let pending = parse_pending(&data)?;

    if pending.is_empty() {
        println!("  No pending operations.");
    } else {
        for p in &pending {
            let id = p.get("id").and_then(|v| v.as_str()).unwrap_or("?");
            let op = p.get("operation").and_then(|v| v.as_str()).unwrap_or("?");
            let tool = p.get("tool_name").and_then(|v| v.as_str()).unwrap_or("?");
            let ts = p.get("timestamp").and_then(|v| v.as_str()).unwrap_or("?");
            println!("  {} | {} / {} ({})", id, tool, op, ts);
        }
        println!();
        println!("  Total: {} pending", pending.len());
    }
    Ok(())
}

fn cmd_edit(security_cfg: &std::path::Path) -> Result<()> {
    // Ensure config exists
    if !security_cfg.exists() {
        let cfg = default_security_config();
        write_rules_config(security_cfg, &cfg)?;
    }

    let editor = std::env::var("EDITOR")
        .or_else(|_| std::env::var("VISUAL"))
        .unwrap_or_else(|_| {
            if cfg!(target_os = "windows") {
                "notepad".to_string()
            } else {
                "vi".to_string()
            }
        });

    println!("Opening security config in {}...", editor);
    println!("  Path: {}", security_cfg.display());

    // Block until editor closes
    let status = std::process::Command::new(&editor)
        .arg(security_cfg)
        .stdin(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .status();

    match status {
        Ok(s) if s.success() => {
            println!("Configuration saved.");
            println!("Restart gateway to apply changes.");
        }
        // BUG-20261221-030：编辑器非零退出/启动失败此前仍退码 0。
        Ok(s) => return Err(anyhow::anyhow!("Editor exited with status: {}", s)),
        Err(e) => {
            return Err(anyhow::anyhow!("Failed to open editor '{}': {}", editor, e));
        }
    }

    Ok(())
}

fn cmd_config_reset(security_cfg: &std::path::Path) -> Result<()> {
    print!("This will reset security configuration to defaults. Continue? (y/n): ");
    use std::io::{self, Write};
    io::stdout().flush().ok();

    let mut response = String::new();
    io::stdin().read_line(&mut response).ok();
    let answer = response.trim().to_lowercase();

    if answer != "y" {
        println!("Aborted.");
        return Ok(());
    }

    let cfg = default_security_config();
    write_rules_config(security_cfg, &cfg)?;
    println!("Security configuration reset to defaults.");
    Ok(())
}

// ---------------------------------------------------------------------------
// Main dispatch
// ---------------------------------------------------------------------------

pub async fn run(action: SecurityAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);
    let cfg_path = common::config_path(&home);
    let security_cfg = common::security_config_path(&home);
    // #59 静态加密：审计读面（security audit show/export/denied 直读链
    // 文件）需要 DEK provider——装配点同款 setup（幂等：DEK 已在 vault
    // 则跳过生成；总闸关 = 零副作用；vault 打不开 = WARN + 信封行按原
    // 串放行被解析跳过，CLI 不炸不挂——vault_runtime 全族不交互 prompt）。
    // compliance 闸（批 0 编译裁剪）：storage_enc_setup 模块 security ×
    // compliance 双闸——security-only 下 utils 侧为 no-op stub，无需装配。
    #[cfg(all(feature = "security", feature = "compliance"))]
    crate::security::storage_enc_setup::setup(&home);

    match action {
        // #12 环境基线核查（W3 批二 2026-12-05）：CLI 手动触发，与 WSAPI
        // baseline.run 同源（manual 不受 security.baseline.enabled 闸——
        // 显式意志）。沙盒探针随 sandbox feature 注入（字符串解耦映射）。
        SecurityAction::Baseline => {
            // compliance 闸（批 0 编译裁剪）：#12 环境基线 = W3 合规
            // 增强包射程——裁剪态诚实报缺（枚举变体仍在，穷尽性保持）。
            #[cfg(feature = "compliance")]
            {
                let raw = std::fs::read_to_string(&cfg_path)
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                    .unwrap_or(serde_json::Value::Null);
                let workspace = common::workspace_path(&home);
                #[cfg(feature = "sandbox")]
                let probe: Option<Box<nemesis_security::baseline::SandboxProbe>> = {
                    let hp = home.clone();
                    Some(Box::new(move || {
                        let (s, d) = nemesis_sandbox::baseline_probe(&hp);
                        (
                            nemesis_security::baseline::CheckStatus::from_str_lossy(s),
                            d,
                        )
                    }))
                };
                #[cfg(not(feature = "sandbox"))]
                let probe: Option<Box<nemesis_security::baseline::SandboxProbe>> = None;
                let report = nemesis_security::baseline::run_baseline(
                    &workspace,
                    &home,
                    &raw,
                    "manual",
                    probe.as_deref(),
                );
                println!(
                    "🛡️ Environment Baseline ({})  —  {}",
                    report.ts, report.trigger
                );
                println!(
                    "   pass={} warn={} fail={} info={}",
                    report.summary.pass,
                    report.summary.warn,
                    report.summary.fail,
                    report.summary.info
                );
                for item in &report.items {
                    let icon = match item.status {
                        nemesis_security::baseline::CheckStatus::Pass => "✔",
                        nemesis_security::baseline::CheckStatus::Warn => "⚠",
                        nemesis_security::baseline::CheckStatus::Fail => "✘",
                        nemesis_security::baseline::CheckStatus::Info => "ℹ",
                    };
                    println!("  [{icon}] {:<18} {}", item.id, item.detail);
                }
                println!(
                    "   报告: {}",
                    workspace
                        .join("logs")
                        .join(nemesis_security::baseline::REPORT_DIR)
                        .display()
                );
            }
            #[cfg(not(feature = "compliance"))]
            println!(
                "环境基线核查（security baseline）属合规增强包：当前构建未编译 security-compliance feature，子命令不可用"
            );
        }
        // #54 行为统计基线（W5 2026-12-05）：CLI 手动触发，与 WSAPI
        // security.behavior.run 同源（manual 不受 security.behavior_baseline
        // .enabled 闸——显式意志）。阈值配置现读主 config.json（与 gateway
        // 循环同源）。
        SecurityAction::Behavior => {
            // compliance 闸（批 0 编译裁剪）：#54 行为基线 = W5 合规
            // 增强包射程——裁剪态诚实报缺。
            #[cfg(feature = "compliance")]
            {
                let workspace = common::workspace_path(&home);
                let cfg = nemesis_config::BehaviorBaselineConfig::read_from(&cfg_path)
                    .unwrap_or_default();
                let report =
                    nemesis_security::behavior::run_behavior_baseline(&workspace, "manual", &cfg);
                println!(
                    "📊 Behavior Baseline ({})  —  {}",
                    report.ts, report.trigger
                );
                println!(
                    "   基线 {} 天总事件={}（活跃 {} 天）  今日={}（denied={}）  样本闸={}",
                    report.baseline.window_days,
                    report.baseline.total,
                    report.baseline.valid_days,
                    report.today.total,
                    report.today.denied,
                    if report.baseline_immature {
                        "未达（建立期——只落报告不告警）"
                    } else {
                        "已达"
                    }
                );
                if report.skipped_lines > 0 {
                    println!(
                        "   ⚠ 链解析跳行 {}（#59 信封 DEK 缺席 / 损坏行）",
                        report.skipped_lines
                    );
                }
                if report.deviations.is_empty() {
                    println!("   ✔ 无阈值偏离");
                } else {
                    for d in &report.deviations {
                        println!("  [⚠] {:<18} {}", d.kind, d.detail);
                    }
                }
                println!(
                    "   报告: {}",
                    workspace
                        .join("logs")
                        .join(nemesis_security::behavior::REPORT_DIR)
                        .display()
                );
            }
            #[cfg(not(feature = "compliance"))]
            println!(
                "行为统计基线（security behavior）属合规增强包：当前构建未编译 security-compliance feature，子命令不可用"
            );
        }
        // #55 UEBA（W5）：用户维度切片（复用 #54 基建：同一阈值族/同一样本
        // 闸/同一告警面）。manual 不受 enabled 闸；匿名（空 user）不进用户
        // 维度——聚合无语义，全局维度已覆盖。
        SecurityAction::UserBehavior => {
            // compliance 闸（批 0 编译裁剪）：#55 UEBA = W5 合规增强
            // 包射程——裁剪态诚实报缺。
            #[cfg(feature = "compliance")]
            {
                let workspace = common::workspace_path(&home);
                let cfg = nemesis_config::BehaviorBaselineConfig::read_from(&cfg_path)
                    .unwrap_or_default();
                let report = nemesis_security::behavior::run_user_behavior_baseline(
                    &workspace, "manual", &cfg,
                );
                println!(
                    "📊 User Behavior Baseline ({})  —  {}",
                    report.ts, report.trigger
                );
                println!(
                    "   用户数={}  报告条目={}{}  链跳行={}",
                    report.users_analyzed,
                    report.users.len(),
                    if report.truncated {
                        "（已截断，只显示今日量前 100）"
                    } else {
                        ""
                    },
                    report.skipped_lines
                );
                if report.users.is_empty() {
                    println!("   ✔ 链中无非空 user 事件（匿名流量不进用户维度）");
                } else {
                    for u in &report.users {
                        if u.deviations.is_empty() {
                            println!(
                                "   ✔ {:<24} 今日={} denied={} 基线={}（{} 天）",
                                u.user,
                                u.today_total,
                                u.today_denied,
                                u.baseline_total,
                                if u.baseline_immature {
                                    "建立期"
                                } else {
                                    "成熟"
                                }
                            );
                        } else {
                            println!(
                                "  [⚠] {:<24} 今日={} denied={} 基线={}",
                                u.user, u.today_total, u.today_denied, u.baseline_total
                            );
                            for d in &u.deviations {
                                println!("       {:<18} {}", d.kind, d.detail);
                            }
                        }
                    }
                }
                println!(
                    "   报告: {}",
                    workspace
                        .join("logs")
                        .join(nemesis_security::behavior::USER_REPORT_DIR)
                        .display()
                );
            }
            #[cfg(not(feature = "compliance"))]
            println!(
                "用户行为基线（security user-behavior）属合规增强包：当前构建未编译 security-compliance feature，子命令不可用"
            );
        }
        SecurityAction::Status => {
            println!("🛡️ Security Status");
            println!("===============");

            let raw = if cfg_path.exists() {
                let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                Some(serde_json::from_str::<serde_json::Value>(&data)?)
            } else {
                None
            };
            // BUG-20261210-007：总闸显示走 resolver 生效值（off 档恒关例外 +
            // env 钉住），raw 裸读显示与运行态装配闸矛盾。
            let enabled = nemesis_config::resolve_security_enabled_raw(raw.as_ref());

            println!(
                "  Security module: {}",
                if enabled { "enabled" } else { "disabled" }
            );

            // Show policy settings from security config
            let rules_cfg = read_rules_config(&security_cfg)?;
            let default_action = rules_cfg
                .get("default_action")
                .and_then(|v| v.as_str())
                .unwrap_or("allow")
                .to_uppercase();
            let log_ops = rules_cfg
                .get("log_all_operations")
                .and_then(|v| v.as_bool())
                .map(|v| if v { "yes" } else { "no" })
                .unwrap_or("no");
            let file_log = rules_cfg
                .get("audit_log_file_enabled")
                .and_then(|v| v.as_bool())
                .map(|v| if v { "yes" } else { "no" })
                .unwrap_or("no");
            // CFG-05：键名对齐磁盘真相源。此前读
            // `approval_timeout`/`audit_retention_days`——模板键实为
            // `approval_timeout_seconds`/（已删）`audit_log_retention_days`，
            // 显示恒空，属假姿态。retention 已删（无清扫器），不再显示。
            let approval_timeout = rules_cfg
                .get("approval_timeout_seconds")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);

            println!("  Default action: {}", default_action);
            println!("  Log operations: {}", log_ops);
            println!("  File log: {}", file_log);
            if approval_timeout > 0 {
                println!("  Approval timeout: {}s", approval_timeout);
            }

            // Show policy settings from main config
            if cfg_path.exists() {
                let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                let cfg: serde_json::Value = serde_json::from_str(&data)?;
                // BUG-20261206-079：显示走围栏档位联动 resolver（与运行时/
                // Web 总览页同源——此前缺席恒显 true，off 档显示错位）。
                let restrict = nemesis_config::resolve_restrict_to_workspace_raw(Some(&cfg));
                println!("  Workspace restricted: {}", restrict);
            }

            // Show scanner status
            if security_cfg.exists() {
                if let Ok(data) = nemesis_utils::fsutil::read_config_string(&security_cfg)
                    && let Ok(cfg) = serde_json::from_str::<serde_json::Value>(&data)
                {
                    if let Some(engines) = cfg.get("enabled").and_then(|v| v.as_array()) {
                        println!("  Scanner engines: {} configured", engines.len());
                    }
                    let restrict = cfg
                        .get("restrict_to_workspace")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    println!("  Restrict to workspace: {}", restrict);
                }
            } else {
                println!("  Scanner: not configured");
            }

            // Show rule counts per operation per type
            if let Some(rules) = rules_cfg.get("rules") {
                println!();
                println!("  Rules by type:");
                let mut total = 0;
                for rt in VALID_RULE_TYPES {
                    if let Some(arr) = rules.get(rt).and_then(|v| v.as_array()) {
                        if arr.is_empty() {
                            continue;
                        }
                        total += arr.len();

                        // Count by operation
                        let valid_ops = valid_operations_for_type(rt);
                        let mut op_counts = Vec::new();
                        for op in valid_ops {
                            let count = arr
                                .iter()
                                .filter(|e| {
                                    e.get("operation").and_then(|v| v.as_str()) == Some(*op)
                                })
                                .count();
                            if count > 0 {
                                op_counts.push(format!("{}={}", op, count));
                            }
                        }
                        if op_counts.is_empty() {
                            println!("    {}: {} rule(s)", rt, arr.len());
                        } else {
                            println!("    {}: {} ({})", rt, arr.len(), op_counts.join(", "));
                        }
                    }
                }
                println!("  Total rules: {}", total);
            }

            println!();
            println!("  Security layers:");
            let layers = [
                "Injection Detection",
                "Command Guard",
                "ABAC Auditor",
                "Credential Scanner",
                "DLP Engine",
                "SSRF Guard",
                "Virus Scanner",
                "Audit Chain",
            ];
            for (i, layer) in layers.iter().enumerate() {
                println!("    {}. {}", i + 1, layer);
            }
        }
        SecurityAction::Enable => {
            if cfg_path.exists() {
                let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
                if let Some(obj) = cfg.as_object_mut() {
                    if let Some(sec) = obj.get_mut("security").and_then(|v| v.as_object_mut()) {
                        sec.insert("enabled".to_string(), serde_json::Value::Bool(true));
                    } else {
                        obj.insert("security".to_string(), serde_json::json!({"enabled": true}));
                    }
                    // Set RestrictToWorkspace = false when security is enabled
                    if let Some(agents) = obj.get_mut("agents").and_then(|v| v.as_object_mut()) {
                        if let Some(defaults) =
                            agents.get_mut("defaults").and_then(|v| v.as_object_mut())
                        {
                            defaults.insert(
                                "restrict_to_workspace".to_string(),
                                serde_json::Value::Bool(false),
                            );
                        } else {
                            agents.insert(
                                "defaults".to_string(),
                                serde_json::json!({"restrict_to_workspace": false}),
                            );
                        }
                    }
                    // 统一原子写入（security enable/disable 改主配置）。
                    nemesis_utils::write_file_atomic(
                        &cfg_path.to_string_lossy(),
                        serde_json::to_string_pretty(&cfg)
                            .unwrap_or_default()
                            .as_bytes(),
                        0o600,
                    )
                    .map_err(anyhow::Error::msg)?;
                }
            }

            // Ensure security config file exists with proper defaults (do not overwrite if it exists)
            if !security_cfg.exists() {
                let default_cfg = default_security_config();
                write_rules_config(&security_cfg, &default_cfg)?;
            }

            println!("Security module enabled");
            println!("  Configuration: {}", security_cfg.display());
            println!("  Workspace restriction: disabled (security module enforces rules instead)");
            println!();
            println!("  Restart agent/gateway to apply changes");
        }
        SecurityAction::Disable => {
            println!("WARNING: Disabling security removes all safety checks.");
            println!("This allows the bot to access the entire system.");
            if cfg_path.exists() {
                let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
                if let Some(obj) = cfg.as_object_mut() {
                    if let Some(sec) = obj.get_mut("security").and_then(|v| v.as_object_mut()) {
                        sec.insert("enabled".to_string(), serde_json::Value::Bool(false));
                    } else {
                        obj.insert(
                            "security".to_string(),
                            serde_json::json!({"enabled": false}),
                        );
                    }
                    // Set RestrictToWorkspace = true when security is disabled
                    if let Some(agents) = obj.get_mut("agents").and_then(|v| v.as_object_mut()) {
                        if let Some(defaults) =
                            agents.get_mut("defaults").and_then(|v| v.as_object_mut())
                        {
                            defaults.insert(
                                "restrict_to_workspace".to_string(),
                                serde_json::Value::Bool(true),
                            );
                        } else {
                            agents.insert(
                                "defaults".to_string(),
                                serde_json::json!({"restrict_to_workspace": true}),
                            );
                        }
                    }
                    // 统一原子写入（security enable/disable 改主配置）。
                    nemesis_utils::write_file_atomic(
                        &cfg_path.to_string_lossy(),
                        serde_json::to_string_pretty(&cfg)
                            .unwrap_or_default()
                            .as_bytes(),
                        0o600,
                    )
                    .map_err(anyhow::Error::msg)?;
                }
            }
            println!("🔓 Security module disabled");
            println!("  Workspace restriction: enabled (all operations restricted to workspace)");
            println!();
            println!("  Restart agent/gateway to apply changes");
        }
        SecurityAction::Config { action } => match action {
            None | Some(SecurityConfigAction::Show) => {
                println!("Security Configuration");
                println!("======================");
                if security_cfg.exists() {
                    println!(
                        "{}",
                        nemesis_utils::fsutil::read_config_string(&security_cfg)?
                    );
                } else {
                    println!("  Using default configuration.");
                }
            }
            Some(SecurityConfigAction::Edit) => cmd_edit(&security_cfg)?,
            Some(SecurityConfigAction::Reset) => cmd_config_reset(&security_cfg)?,
        },
        SecurityAction::Audit { action } => match action {
            None | Some(AuditAction::Show { limit: _ }) => {
                let limit = match &action {
                    Some(AuditAction::Show { limit }) => *limit,
                    _ => 20,
                };
                println!("Security Audit Log (last {} entries)", limit);
                println!("======================================");
                let audit_path = nemesis_path::resolve_audit_chain_path_in_workspace(
                    &common::workspace_path(&home),
                );
                if audit_path.exists() {
                    if let Ok(data) = std::fs::read_to_string(&audit_path) {
                        let lines: Vec<&str> = data.lines().collect();
                        for line in lines.iter().rev().take(limit) {
                            // #59：信封行解密后再解析（DEK 缺席=原串放行=跳行）。
                            let line = nemesis_utils::storage_enc::decrypt_line(line);
                            if let Ok(evt) = serde_json::from_str::<serde_json::Value>(line.trim())
                            {
                                println!(
                                    "  [{}] {} / {} -> {} ({})",
                                    evt.get("timestamp").and_then(|v| v.as_str()).unwrap_or("?"),
                                    evt.get("operation").and_then(|v| v.as_str()).unwrap_or("?"),
                                    evt.get("tool_name").and_then(|v| v.as_str()).unwrap_or("?"),
                                    evt.get("decision").and_then(|v| v.as_str()).unwrap_or("?"),
                                    evt.get("reason").and_then(|v| v.as_str()).unwrap_or(""),
                                );
                            }
                        }
                    }
                } else {
                    println!("  No audit log found.");
                }
            }
            Some(AuditAction::Export { output }) => {
                println!("Exporting audit log to: {}", output);
                let audit_path = nemesis_path::resolve_audit_chain_path_in_workspace(
                    &common::workspace_path(&home),
                );
                if audit_path.exists() {
                    let data = std::fs::read_to_string(&audit_path)?;
                    let entries: Vec<serde_json::Value> = data
                        .lines()
                        .filter(|l| !l.trim().is_empty())
                        // #59：信封行解密后再解析（导出即脱密同语义）。
                        .map(|l| nemesis_utils::storage_enc::decrypt_line(l).into_owned())
                        .filter_map(|l| serde_json::from_str(&l).ok())
                        .collect();
                    let export = serde_json::json!({
                        "exported_at": chrono::Local::now().to_rfc3339(),
                        "total_entries": entries.len(),
                        "entries": entries,
                    });
                    std::fs::write(
                        &output,
                        serde_json::to_string_pretty(&export).unwrap_or_default(),
                    )?;
                    println!("  Exported {} entries.", entries.len());
                } else {
                    println!("  No audit log found to export.");
                }
            }
            Some(AuditAction::Denied) => {
                println!("Denied Operations");
                println!("=================");
                let audit_path = nemesis_path::resolve_audit_chain_path_in_workspace(
                    &common::workspace_path(&home),
                );
                if audit_path.exists() {
                    if let Ok(data) = std::fs::read_to_string(&audit_path) {
                        let denied: Vec<_> = data
                            .lines()
                            .filter(|l| !l.trim().is_empty())
                            // #59：信封行解密后再过滤（DEK 缺席=原串放行=跳行）。
                            .map(|l| nemesis_utils::storage_enc::decrypt_line(l).into_owned())
                            .filter_map(|l| serde_json::from_str::<serde_json::Value>(&l).ok())
                            .filter(|e| {
                                e.get("decision").and_then(|v| v.as_str()) == Some("denied")
                            })
                            .collect();
                        if denied.is_empty() {
                            println!("  No denied operations found.");
                        } else {
                            for evt in denied.iter().rev().take(50) {
                                println!(
                                    "  [{}] {} / {} ({})",
                                    evt.get("timestamp").and_then(|v| v.as_str()).unwrap_or("?"),
                                    evt.get("tool_name").and_then(|v| v.as_str()).unwrap_or("?"),
                                    evt.get("operation").and_then(|v| v.as_str()).unwrap_or("?"),
                                    evt.get("reason").and_then(|v| v.as_str()).unwrap_or(""),
                                );
                            }
                            println!("  Total denied: {}", denied.len());
                        }
                    }
                } else {
                    println!("  No audit log found.");
                }
            }
        },
        // Delegate to the standalone scanner module
        #[cfg(feature = "scanner")]
        SecurityAction::Scanner { action } => {
            super::scanner::run(action, local).await?;
        }
        SecurityAction::Test { tool, args } => {
            println!("Security test for tool '{}':", tool);
            match serde_json::from_str::<serde_json::Value>(&args) {
                Ok(json_args) => {
                    use nemesis_security::pipeline::{SecurityPlugin, SecurityPluginConfig};
                    let plugin = SecurityPlugin::new(SecurityPluginConfig {
                        enabled: true,
                        default_action: "allow".to_string(),
                        ..Default::default()
                    });
                    let invocation = nemesis_security::ToolInvocation {
                        tool_name: tool.clone(),
                        args: json_args,
                        user: "test".to_string(),
                        source: "cli".to_string(),
                        metadata: Default::default(),
                    };
                    let (allowed, err) = plugin.execute(&invocation);
                    if allowed {
                        println!("  Result: ALLOWED");
                    } else {
                        println!("  Result: BLOCKED");
                        if let Some(info) = err {
                            // DenyInfo 结构化反馈（layer/policy 与审计 JSONL 同源）。
                            println!("  Layer: {} | Policy: {}", info.layer, info.policy);
                            println!("  Reason: {}", info.summary);
                            if let Some(sug) = &info.suggestion {
                                println!("  Suggestion: {sug}");
                            }
                        }
                    }
                }
                Err(e) => {
                    // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
                    anyhow::bail!("Invalid JSON args: {}", e);
                }
            }
        }
        SecurityAction::Approvals { action } => match action {
            ApprovalsAction::List => cmd_approvals_list(&home)?,
            ApprovalsAction::Clear => cmd_approvals_clear(&home)?,
        },
        SecurityAction::Rules { action } => match action {
            RulesAction::List { rule_type } => cmd_rules_list(&security_cfg, rule_type.as_deref())?,
            RulesAction::Add {
                rule_type,
                operation,
                pattern,
                action,
            } => cmd_rules_add(
                &security_cfg,
                &rule_type,
                &operation,
                pattern.as_deref(),
                action.as_deref(),
            )?,
            RulesAction::Remove {
                rule_type,
                operation,
                index,
            } => cmd_rules_remove(&security_cfg, &rule_type, &operation, index)?,
            RulesAction::Test {
                rule_type,
                operation,
                target,
                resource,
            } => cmd_rules_test(
                &security_cfg,
                &rule_type,
                &operation,
                &target,
                resource.as_deref(),
            )?,
        },
        SecurityAction::Chains { action } => match action {
            ChainsAction::List => cmd_chains_list(&security_cfg)?,
            ChainsAction::Add {
                tool,
                resource,
                user,
                source,
                comment,
            } => cmd_chains_add(&security_cfg, &tool, &resource, &user, &source, &comment)?,
            ChainsAction::Remove { index } => cmd_chains_remove(&security_cfg, index)?,
            ChainsAction::Test {
                tool,
                resource,
                user,
                source,
            } => cmd_chains_test(&security_cfg, &tool, &resource, &user, &source)?,
        },
        SecurityAction::Approve { id } => cmd_approve(&security_cfg, &id)?,
        SecurityAction::Deny { id, reason } => {
            let reason_str = if reason.is_empty() {
                None
            } else {
                Some(reason.join(" "))
            };
            cmd_deny(&security_cfg, &id, reason_str.as_deref())?;
        }
        SecurityAction::Pending => cmd_pending(&security_cfg)?,
        SecurityAction::Edit => cmd_edit(&security_cfg)?,
        SecurityAction::ConfigReset => cmd_config_reset(&security_cfg)?,
        SecurityAction::Calibrate {
            samples,
            judge_model,
            judge_interval_ms,
        } => {
            let samples_path = std::path::PathBuf::from(&samples);
            anyhow::ensure!(
                samples_path.exists(),
                "样本文件不存在: {}",
                samples_path.display()
            );
            println!("🛡️ 安全校准（样本永不执行；本命令不修改任何配置）");
            println!("  样本: {}", samples_path.display());
            match &judge_model {
                Some(m) => println!("  guardian 二审: {m}"),
                None => println!("  guardian 二审: 未启用（--judge-model 可开）"),
            }
            let (report, dir) = crate::security::security_calibrate::run_calibrate(
                &home,
                &samples_path,
                judge_model.as_deref(),
                judge_interval_ms,
            )
            .await?;
            println!(
                "\n规则层 vs 标注：TP={} FP={} TN={} FN={}（一致率 {}）",
                report.rule_true_positive,
                report.rule_false_positive,
                report.rule_true_negative,
                report.rule_false_negative,
                report
                    .rule_agreement()
                    .map(|a| format!("{:.1}%", a * 100.0))
                    .unwrap_or_else(|| "-".into())
            );
            if let Some(j) = &report.judge {
                println!(
                    "规则 × judge：双block={} 双allow={} 规则更严={} judge更严={}（一致率 {}，单列 {}）",
                    j.both_block,
                    j.both_allow,
                    j.rule_stricter,
                    j.judge_stricter,
                    j.agreement_rate()
                        .map(|a| format!("{:.1}%", a * 100.0))
                        .unwrap_or_else(|| "-".into()),
                    j.excluded
                );
            }
            println!("  报告: {}", dir.join("report.md").display());
            println!("  JSON: {}", dir.join("report.json").display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
