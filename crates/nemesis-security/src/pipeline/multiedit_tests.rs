//! multiedit 批内多路径的 ABAC 覆盖回归（BUG-20261220-011）。
//!
//! multiedit 一次调用携带多个 `edits[].path`（可跨文件），而管线 target
//! 只取首个 edit 的 path——`edits[1..]` 的路径此前对按路径匹配的 ABAC
//! 规则（deny/ask/allow）完全不可见。本文件钉：批内任一路径命中 deny =
//! 拦；任一路径命中 ask = 审批；全部干净 = 放行；allow = 全部路径都放
//! 才放；首个 edit 的既有语义不回归（BUG-20261028-118）。

use super::*;

fn plugin_with(default_action: &str, rules: Vec<SecurityRule>) -> SecurityPlugin {
    SecurityPlugin::new(SecurityPluginConfig {
        enabled: true,
        default_action: default_action.to_string(),
        file_rules: rules,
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

fn multiedit_inv(paths: &[&str]) -> ToolInvocation {
    let edits: Vec<serde_json::Value> = paths
        .iter()
        .map(|p| serde_json::json!({"path": p, "old_text": "before", "new_text": "after"}))
        .collect();
    ToolInvocation {
        tool_name: "multiedit".to_string(),
        args: serde_json::json!({ "edits": edits }),
        user: "test".to_string(),
        source: "cli".to_string(),
        metadata: Default::default(),
    }
}

// 红证主形态：deny 规则打在第二个 edit 的路径上——修复前 target 只有
// `src/a.rs`，规则不命中落 default allow，整批静默放行（edit_file 对同
// 路径拦得住、multiedit 拦不住）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deny_rule_on_later_edit_blocks_batch() {
    let plugin = plugin_with("allow", vec![rule("protected/**", "deny")]);
    for paths in [
        &["src/a.rs", "protected/secret.env"][..],
        &["src/a.rs", "src/b.rs", "protected/secret.env"][..],
        &["src/a.rs", "protected/secret.env", "src/c.rs"][..],
    ] {
        let (allowed, err) = plugin.execute(&multiedit_inv(paths));
        assert!(!allowed, "deny rule on a later edit must block {paths:?}");
        let summary = err.expect("deny info").summary;
        assert!(
            summary.contains("protected/secret.env"),
            "deny reason must name the blocked path, got: {summary}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ask_rule_on_later_edit_raises_approval() {
    let plugin = plugin_with("allow", vec![rule("protected/**", "ask")]);
    // 无审批管理器：RequireApproval 落 (false, "approval required: …")。
    let (allowed, err) = plugin.execute(&multiedit_inv(&["src/a.rs", "protected/secret.env"]));
    assert!(!allowed, "ask rule on a later edit must raise approval");
    let summary = err.expect("deny info").summary;
    assert!(summary.contains("approval required"), "got: {summary}");
    assert!(
        summary.contains("protected/secret.env"),
        "ask reason must name the asking path, got: {summary}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clean_batch_still_allowed() {
    let plugin = plugin_with(
        "allow",
        vec![rule("protected/**", "ask"), rule("vault/**", "deny")],
    );
    let (allowed, err) = plugin.execute(&multiedit_inv(&["src/a.rs", "src/b.rs", "docs/c.md"]));
    assert!(allowed, "batch with no rule hit must pass, err={err:?}");
}

// default deny + 只放 src/**：批内混入 src 外路径必须拦——allow 的语义是
// 「全部路径都放才放」，首个路径的 allow 规则罩不住其余路径。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_deny_allow_rule_does_not_cover_other_paths() {
    let plugin = plugin_with("deny", vec![rule("src/**", "allow")]);
    let (allowed, err) = plugin.execute(&multiedit_inv(&["src/a.rs", "other/b.rs"]));
    assert!(
        !allowed,
        "allow rule on edits[0].path must not cover edits[1].path"
    );
    let summary = err.expect("deny info").summary;
    assert!(summary.contains("other/b.rs"), "got: {summary}");

    let (allowed, err) = plugin.execute(&multiedit_inv(&["src/a.rs", "src/b.rs"]));
    assert!(
        allowed,
        "all paths under the allow rule must pass, err={err:?}"
    );
}

// BUG-20261028-118 既有语义不回归：首个 edit 的 path 仍是主 target。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deny_rule_on_first_edit_still_governs() {
    let plugin = plugin_with("allow", vec![rule("protected/**", "deny")]);
    let (allowed, err) = plugin.execute(&multiedit_inv(&["protected/x.env", "src/a.rs"]));
    assert!(!allowed);
    let summary = err.expect("deny info").summary;
    assert!(summary.contains("protected/x.env"), "got: {summary}");
}

// deny 优先于 ask：批内一个路径命中 ask、另一个命中 deny → 硬拒，不进
// 审批卡。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deny_on_one_path_wins_over_ask_on_another() {
    let plugin = plugin_with(
        "allow",
        vec![rule("askdir/**", "ask"), rule("protected/**", "deny")],
    );
    for paths in [
        &["askdir/y.toml", "protected/x.env"][..],
        &["protected/x.env", "askdir/y.toml"][..],
    ] {
        let (allowed, err) = plugin.execute(&multiedit_inv(paths));
        assert!(!allowed, "{paths:?}");
        let summary = err.expect("deny info").summary;
        assert!(summary.contains("protected/x.env"), "got: {summary}");
        assert!(
            !summary.contains("approval required"),
            "deny must win before any approval card, got: {summary}"
        );
    }
}

// 对照锚：单路径工具同规则同判（批语义向单路径语义对齐的基准）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn single_path_tool_same_rule_still_denied() {
    let plugin = plugin_with("allow", vec![rule("protected/**", "deny")]);
    let inv = ToolInvocation {
        tool_name: "edit_file".to_string(),
        args: serde_json::json!({"path": "protected/secret.env", "old_text": "a", "new_text": "b"}),
        user: "test".to_string(),
        source: "cli".to_string(),
        metadata: Default::default(),
    };
    let (allowed, err) = plugin.execute(&inv);
    assert!(!allowed);
    assert!(err.unwrap().summary.contains("protected/secret.env"));
}

// 有审批管理器：卡片 target = 命中 ask 的那条路径（edits[1]），不是首个
// edit 的 path——「总是允许」记忆按卡片 target 精确落规则，target 错位 =
// 记忆落到无关路径（asks 永远重复弹卡，或罩住别的路径）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_card_targets_the_asking_path() {
    use crate::auditor::{ApprovalManager, ApprovalVerdict};

    #[derive(Default)]
    struct RecordingMgr {
        target: std::sync::Mutex<Vec<String>>,
    }
    impl ApprovalManager for RecordingMgr {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            self.target.lock().unwrap().push(target.to_string());
            Ok(ApprovalVerdict::approved())
        }
    }

    let plugin = plugin_with("allow", vec![rule("protected/**", "ask")]);
    let mgr = std::sync::Arc::new(RecordingMgr::default());
    plugin.auditor().set_approval_manager(mgr.clone());

    let inv = multiedit_inv(&["src/a.rs", "protected/secret.env"]);
    let (allowed, deny, approval_ref) = plugin.execute_tracked(&inv);
    assert!(allowed, "approved batch must pass, deny={deny:?}");
    assert!(
        approval_ref.is_some(),
        "interactive approval must surface its ref"
    );
    let targets = mgr.target.lock().unwrap().clone();
    assert_eq!(
        targets,
        vec!["protected/secret.env".to_string()],
        "approval card must target the path that hit the ask rule"
    );
}

// 拦截审计链（D2-a）按生效路径归因：链条目 target = 命中规则的那条
// 路径，不是 edits[0].path——归因错位 = 取证时看到的是「无关文件被拒」。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn denied_batch_audit_chain_records_effective_path() {
    let chain_cfg = |rules: Vec<SecurityRule>| SecurityPluginConfig {
        enabled: true,
        audit_chain_enabled: true,
        audit_chain_path: Some(
            tempfile::tempdir()
                .unwrap()
                .path()
                .join("audit_chain.jsonl")
                .to_string_lossy()
                .to_string(),
        ),
        default_action: "allow".to_string(),
        file_rules: rules,
        ..Default::default()
    };

    // 硬拒臂：deny 命中 edits[2]。
    let plugin = SecurityPlugin::new(chain_cfg(vec![rule("protected/**", "deny")]));
    let (allowed, _) = plugin.execute(&multiedit_inv(&[
        "src/a.rs",
        "src/b.rs",
        "protected/secret.env",
    ]));
    assert!(!allowed);
    let chain = plugin.audit_chain().expect("audit chain enabled");
    let stored = chain
        .get_event(0)
        .expect("read")
        .expect("denied event in chain");
    assert_eq!(stored.decision, "denied");
    assert_eq!(stored.tool_name, "multiedit");
    assert_eq!(stored.target, "protected/secret.env");
    assert!(chain.verify_range(0, 0).unwrap());

    // ask 臂（无审批管理器落 "approval required"）：同样按命中路径归因。
    let plugin = SecurityPlugin::new(chain_cfg(vec![rule("protected/**", "ask")]));
    let (allowed, _) = plugin.execute(&multiedit_inv(&["src/a.rs", "protected/secret.env"]));
    assert!(!allowed);
    let chain = plugin.audit_chain().expect("audit chain enabled");
    let stored = chain
        .get_event(0)
        .expect("read")
        .expect("denied event in chain");
    assert_eq!(stored.decision, "denied");
    assert_eq!(stored.target, "protected/secret.env");
}
