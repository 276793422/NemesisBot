//! 批内多目标的 auditor 折叠语义（BUG-20261220-011）。
//!
//! `request_permission_tracked_batch` 对一次调用携带的多条路径逐条评估：
//! 审批记忆必须覆盖**全部**待审批路径才自动放行；force 请求不吃记忆；
//! 命令行 op 不看 `extra_targets`；判定归因到非主 target 时第四返回值
//! 上报该路径（拒绝文案 / 待批台账 / 审批卡 target 同源）。

use super::*;

fn allow_auditor() -> SecurityAuditor {
    SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    })
}

fn rule(pattern: &str, action: &str) -> SecurityRule {
    SecurityRule {
        pattern: pattern.to_string(),
        action: action.to_string(),
        comment: String::new(),
        ..Default::default()
    }
}

fn write_req(id: &str, target: &str) -> OperationRequest {
    OperationRequest {
        id: id.to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: target.to_string(),
        timestamp: None,
        ..Default::default()
    }
}

fn extras(paths: &[&str]) -> Vec<String> {
    paths.iter().map(|p| p.to_string()).collect()
}

/// 写一个规则文件并返回挂到 auditor 上的热载器。
fn rules_hot(
    dir: &tempfile::TempDir,
    rules: &[crate::approval_rules::ApprovalRule],
) -> Arc<nemesis_config::HotReloader<Vec<crate::approval_rules::ApprovalRule>>> {
    let path = dir.path().join("approval_rules.json");
    crate::approval_rules::save_rules(&path, rules).unwrap();
    Arc::new(nemesis_config::HotReloader::new(
        path,
        crate::approval_rules::load_rules,
    ))
}

fn memory_rule(pattern: &str) -> crate::approval_rules::ApprovalRule {
    crate::approval_rules::ApprovalRule {
        op: "file_write".to_string(),
        pattern: pattern.to_string(),
        action: "allow".to_string(),
        created_at: "t".to_string(),
        scope: None,
    }
}

fn ask_auditor_with(
    dir: &tempfile::TempDir,
    memory: &[crate::approval_rules::ApprovalRule],
) -> SecurityAuditor {
    let auditor = allow_auditor();
    auditor.set_rules(
        OperationType::FileWrite,
        vec![
            rule("protected/**", "ask"),
            rule("askdir/**", "ask"),
            rule("vault/**", "deny"),
        ],
    );
    let log = dir.path().join("audit.jsonl");
    auditor.set_log_file(log.to_str().unwrap());
    auditor.set_approval_rules(rules_hot(dir, memory));
    auditor
}

fn audit_log(dir: &tempfile::TempDir) -> String {
    std::fs::read_to_string(dir.path().join("audit.jsonl")).unwrap_or_default()
}

// 待审批路径全部有记忆规则 → 整批自动放行，审计标 auto_by_rule。
#[test]
fn batch_all_askers_memory_covered_auto_allows() {
    // 主 target Allowed + 唯一 asker 是 edits[1]：它有记忆 → 放行。
    let dir = tempfile::tempdir().unwrap();
    let auditor = ask_auditor_with(&dir, &[memory_rule("protected/a.env")]);
    let (allowed, err, approval_ref, eff) = auditor.request_permission_tracked_batch(
        &write_req("b1", "src/a.rs"),
        None,
        &extras(&["protected/a.env"]),
    );
    assert!(allowed, "err={err:?}");
    assert!(err.is_none());
    assert_eq!(approval_ref, None, "规则表放行不算审批引用");
    assert_eq!(eff, None);
    let log = audit_log(&dir);
    assert!(log.contains("auto_by_rule:protected/a.env"), "log: {log}");
    assert!(log.contains("batch 1 paths"), "log: {log}");

    // 两条路径都要审批、都有记忆 → 同样放行（文案计 2 条）。
    let dir2 = tempfile::tempdir().unwrap();
    let auditor = ask_auditor_with(
        &dir2,
        &[
            memory_rule("protected/a.env"),
            memory_rule("protected/b.env"),
        ],
    );
    let (allowed, err, _, _) = auditor.request_permission_tracked_batch(
        &write_req("b1b", "protected/a.env"),
        None,
        &extras(&["protected/b.env"]),
    );
    assert!(allowed, "err={err:?}");
    let log = audit_log(&dir2);
    assert!(log.contains("batch 2 paths"), "log: {log}");
    assert!(
        log.contains("auto_by_rule:protected/a.env,protected/b.env"),
        "log: {log}"
    );
}

// 部分覆盖：已覆盖路径剔除，剩余待批路径继续走审批——待批台账的 target
// = 未覆盖的那条，第四返回值上报它。
#[test]
fn batch_partial_memory_coverage_stays_pending_on_uncovered_path() {
    let dir = tempfile::tempdir().unwrap();
    let auditor = ask_auditor_with(&dir, &[memory_rule("protected/a.env")]);

    let (allowed, err, _, eff) = auditor.request_permission_tracked_batch(
        &write_req("b2", "protected/a.env"),
        None,
        &extras(&["protected/b.env"]),
    );
    assert!(!allowed, "a.env 有记忆不得罩住 b.env");
    let err = err.expect("pending message");
    assert!(err.contains("approval required"), "{err}");
    assert!(
        err.contains("protected/b.env"),
        "文案须点名未覆盖路径: {err}"
    );
    assert!(
        !err.contains("protected/a.env"),
        "已覆盖路径不再是待批对象: {err}"
    );
    assert_eq!(eff.as_deref(), Some("protected/b.env"));
    let pending = auditor.get_pending_requests();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].target, "protected/b.env", "待批台账按生效路径");
}

// 主 target 的记忆规则罩不住 ask 的是 edits[1] 的批。
#[test]
fn batch_rule_for_primary_alone_does_not_cover_asking_extra() {
    let dir = tempfile::tempdir().unwrap();
    let auditor = ask_auditor_with(&dir, &[memory_rule("src/a.rs")]);

    let (allowed, err, _, eff) = auditor.request_permission_tracked_batch(
        &write_req("b3", "src/a.rs"),
        None,
        &extras(&["protected/b.env"]),
    );
    assert!(!allowed, "src/a.rs 的规则与 protected/b.env 无关");
    let err = err.expect("pending message");
    assert!(err.contains("approval required"), "{err}");
    assert!(err.contains("protected/b.env"), "{err}");
    assert_eq!(eff.as_deref(), Some("protected/b.env"));
}

// 带 force_approval 的请求跳过记忆（卡片必须到达人）——批形态同语义。
#[test]
fn batch_force_approval_skips_memory() {
    let dir = tempfile::tempdir().unwrap();
    let auditor = ask_auditor_with(
        &dir,
        &[
            memory_rule("protected/a.env"),
            memory_rule("protected/b.env"),
        ],
    );
    let mut req = write_req("b4", "protected/a.env");
    req.force_approval = Some("pre-exec script scan".to_string());
    let (allowed, err, _, eff) =
        auditor.request_permission_tracked_batch(&req, None, &extras(&["protected/b.env"]));
    assert!(!allowed, "force 请求不得被记忆自动放行");
    let err = err.expect("pending message");
    assert!(err.contains("approval required"), "{err}");
    assert!(err.contains("pre-exec script scan"), "{err}");
    // 全部路径都要审批 = 整批同一判定，文案不逐条标注、归因仍是主 target。
    assert!(!err.contains("[path="), "{err}");
    assert_eq!(eff, None);
}

// 命令行 op 的 target 是命令不是路径：extra_targets 不参与评估。
#[test]
fn command_op_ignores_extra_targets() {
    let auditor = allow_auditor();
    auditor.set_rules(OperationType::ProcessExec, vec![rule("rm *", "deny")]);
    let req = OperationRequest {
        id: "b5".to_string(),
        op_type: OperationType::ProcessExec,
        danger_level: DangerLevel::Critical,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "cargo test".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, err, _, eff) =
        auditor.request_permission_tracked_batch(&req, None, &extras(&["rm -rf ./build"]));
    assert!(allowed, "err={err:?}");
    assert_eq!(eff, None);
}

// deny 命中 edits[2]：拒绝文案与第四返回值都是那条路径。
#[test]
fn batch_deny_reports_effective_path() {
    let auditor = allow_auditor();
    auditor.set_rules(OperationType::FileWrite, vec![rule("protected/**", "deny")]);
    let (allowed, err, _, eff) = auditor.request_permission_tracked_batch(
        &write_req("b6", "src/a.rs"),
        None,
        &extras(&["src/b.rs", "protected/x.env", "src/c.rs"]),
    );
    assert!(!allowed);
    let err = err.expect("deny message");
    assert!(
        err.contains("Security policy denied file_write on 'protected/x.env'"),
        "{err}"
    );
    assert_eq!(eff.as_deref(), Some("protected/x.env"));

    // 主 target 自己命中 deny = 原判定优先（不因批内路径换归因）。
    let (allowed, err, _, eff) = auditor.request_permission_tracked_batch(
        &write_req("b6b", "protected/first.env"),
        None,
        &extras(&["protected/second.env"]),
    );
    assert!(!allowed);
    assert!(
        err.unwrap()
            .contains("Security policy denied file_write on 'protected/first.env'"),
    );
    assert_eq!(eff, None);
}

// 多条路径各自命中不同 ask 规则：文案逐条标注路径，归因 = 首个待批路径。
#[test]
fn batch_ask_reason_lists_each_asking_path() {
    let dir = tempfile::tempdir().unwrap();
    let auditor = ask_auditor_with(&dir, &[]);

    let (allowed, err, _, eff) = auditor.request_permission_tracked_batch(
        &write_req("b7", "src/a.rs"),
        None,
        &extras(&["askdir/y.toml", "src/b.rs", "protected/x.env"]),
    );
    assert!(!allowed);
    let err = err.expect("pending message");
    assert!(err.contains("approval required"), "{err}");
    assert!(
        err.contains("path=askdir/y.toml") && err.contains("path=protected/x.env"),
        "{err}"
    );
    assert!(!err.contains("path=src/"), "免审批路径不进文案: {err}");
    assert_eq!(eff.as_deref(), Some("askdir/y.toml"));

    // 待批台账存的是生效路径。
    assert_eq!(auditor.get_pending_requests()[0].target, "askdir/y.toml");
}

// 全部路径都要审批但理由不同（各命中不同规则）：文案同样逐条标注——只
// 留主 target 的理由 = 另一条路径「因何要审批」在卡片上不可见。
#[test]
fn batch_mixed_ask_rules_label_paths_uniform_rule_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let auditor = ask_auditor_with(&dir, &[]);
    let (allowed, err, _, eff) = auditor.request_permission_tracked_batch(
        &write_req("b7m", "protected/x.env"),
        None,
        &extras(&["askdir/y.toml"]),
    );
    assert!(!allowed);
    let err = err.expect("pending message");
    assert!(
        err.contains("rule matched: pattern=protected/** [path=protected/x.env]")
            && err.contains("rule matched: pattern=askdir/** [path=askdir/y.toml]"),
        "{err}"
    );
    // 主 target 自己就是首个待批路径：归因不变。
    assert_eq!(eff, None);
    assert_eq!(auditor.get_pending_requests()[0].target, "protected/x.env");

    // 同一条规则罩住全部路径：整批同一判定，保留原判定文案、不标注路径。
    let dir2 = tempfile::tempdir().unwrap();
    let auditor = ask_auditor_with(&dir2, &[]);
    let (allowed, err, _, eff) = auditor.request_permission_tracked_batch(
        &write_req("b7u", "protected/x.env"),
        None,
        &extras(&["protected/y.env", "protected/z.env"]),
    );
    assert!(!allowed);
    let err = err.expect("pending message");
    assert!(
        err.contains("approval required: rule matched: pattern=protected/**"),
        "{err}"
    );
    assert!(!err.contains("[path="), "{err}");
    assert_eq!(eff, None);
}

// 审批卡被拒：拒绝文案点名生效路径，第四返回值同源（pipeline 拦截审计
// 按它归因）。
#[test]
fn batch_card_rejection_names_effective_path() {
    struct RejectMgr;
    impl ApprovalManager for RejectMgr {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict {
                approved: false,
                note: Some("not this file".to_string()),
                system: false,
            })
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let auditor = ask_auditor_with(&dir, &[]);
    auditor.set_approval_manager(Arc::new(RejectMgr));

    let (allowed, err, approval_ref, eff) = auditor.request_permission_tracked_batch(
        &write_req("b8", "src/a.rs"),
        None,
        &extras(&["protected/x.env"]),
    );
    assert!(!allowed);
    let err = err.expect("reject message");
    assert!(
        err.contains("User rejected file_write on 'protected/x.env'"),
        "{err}"
    );
    assert!(err.ends_with(": not this file"), "{err}");
    assert_eq!(approval_ref, None);
    assert_eq!(eff.as_deref(), Some("protected/x.env"));
}

// 免打扰 + 集群来源：每条待审批路径各落一条规则（单目标语义逐路径化）。
#[test]
fn batch_auto_approve_cluster_persists_rule_per_asking_path() {
    use crate::approval_auto::ApprovalAutoApproveState;

    let dir = tempfile::tempdir().unwrap();
    let auditor = ask_auditor_with(&dir, &[]);
    auditor.set_approval_auto_approve(Arc::new(ApprovalAutoApproveState::new(true)));
    let ctx = ApprovalContext {
        channel: "cluster".to_string(),
        ..Default::default()
    };

    let (allowed, err, _, _) = auditor.request_permission_tracked_batch(
        &write_req("b9", "src/a.rs"),
        Some(&ctx),
        &extras(&["protected/x.env", "askdir/y.toml", "src/b.rs"]),
    );
    assert!(allowed, "err={err:?}");
    let rules = crate::approval_rules::load_rules(&dir.path().join("approval_rules.json"));
    let mut patterns: Vec<String> = rules.into_iter().map(|r| r.pattern).collect();
    patterns.sort();
    assert_eq!(
        patterns,
        vec!["askdir/y.toml".to_string(), "protected/x.env".to_string()],
        "只对待审批路径落规则"
    );
    // 审计事件的 target = 首个待批路径。
    let log = audit_log(&dir);
    assert!(log.contains("auto_by_config"), "log: {log}");
    assert!(log.contains("protected/x.env"), "log: {log}");
}
