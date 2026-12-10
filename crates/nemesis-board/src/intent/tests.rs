//! 意图指纹回归锁（挑战回路计划批 5）：字段敏感性 / 稳定性 / 便捷封装。

use super::*;

#[test]
fn fingerprint_is_stable_and_field_sensitive() {
    let base = intent_fingerprint(
        "描述 A",
        Some("AC 1"),
        Some("dev:cpp"),
        &["t1".into()],
        Some("node-b"),
    );
    // 同输入同指纹（稳定性）。
    assert_eq!(
        base,
        intent_fingerprint(
            "描述 A",
            Some("AC 1"),
            Some("dev:cpp"),
            &["t1".into()],
            Some("node-b")
        )
    );
    // 各字段单独变化 → 指纹变化（字段敏感性）。
    assert_ne!(
        base,
        intent_fingerprint(
            "描述 B",
            Some("AC 1"),
            Some("dev:cpp"),
            &["t1".into()],
            Some("node-b")
        )
    );
    assert_ne!(
        base,
        intent_fingerprint(
            "描述 A",
            Some("AC 2"),
            Some("dev:cpp"),
            &["t1".into()],
            Some("node-b")
        )
    );
    assert_ne!(
        base,
        intent_fingerprint(
            "描述 A",
            Some("AC 1"),
            Some("dev"),
            &["t1".into()],
            Some("node-b")
        )
    );
    assert_ne!(
        base,
        intent_fingerprint(
            "描述 A",
            Some("AC 1"),
            Some("dev:cpp"),
            &["t2".into()],
            Some("node-b")
        )
    );
    assert_ne!(
        base,
        intent_fingerprint(
            "描述 A",
            Some("AC 1"),
            Some("dev:cpp"),
            &["t1".into()],
            Some("node-c")
        )
    );
}

#[test]
fn fingerprint_none_and_empty_equivalent_for_optional_fields() {
    // 缺省与空串等价（占位语义）；tags 顺序敏感（列表语义，不排序——
    // 排序会把「表述重排」误判为「intent 未变」，从严处理）。
    assert_eq!(
        intent_fingerprint("d", None, None, &[], None),
        intent_fingerprint("d", Some(""), Some(""), &[], Some(""))
    );
    assert_ne!(
        intent_fingerprint("d", None, None, &["a".into(), "b".into()], None),
        intent_fingerprint("d", None, None, &["b".into(), "a".into()], None)
    );
}

#[test]
fn issue_wrapper_reads_model_fields() {
    let dir = std::env::temp_dir().join(format!("nb-intent-issue-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = crate::store::BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let actor = crate::assignment::Actor::agent("node-a");
    let id = store
        .create_issue(crate::NewIssue {
            title: "t".into(),
            description: "描述".into(),
            acceptance_criteria: Some("AC".into()),
            required_profession: Some("dev".into()),
            required_tags: vec!["x".into()],
            creator: actor,
            ..Default::default()
        })
        .unwrap()
        .id;
    let issue = store.get_issue(id).unwrap();
    let fp = intent_fingerprint_of_issue(&issue, Some("self"));
    assert_eq!(
        fp,
        intent_fingerprint("描述", Some("AC"), Some("dev"), &["x".into()], Some("self"))
    );
    // target 不传 = 空位。
    assert_ne!(fp, intent_fingerprint_of_issue(&issue, None));
    // store 级单点辅助：无派发时 fallback=None，显式 override 优先。
    assert_eq!(latest_dispatch_target(&store, id), None);
    assert_eq!(
        intent_fingerprint_in_store(&store, &issue, Some("self")),
        fp
    );
    assert_eq!(
        intent_fingerprint_in_store(&store, &issue, None),
        intent_fingerprint_of_issue(&issue, None)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn c_line_intent_changed_warns_unless_inline_edit_exempts() {
    let r = check_manual_resume_intent(Some("hash_old"), "hash_new", 0, None, false);
    assert!(matches!(
        r,
        ManualResumeIntentCheck::IntentChanged { ref message, .. }
            if message.contains("需求已变化")
    ));
    // 人工行内编辑「保存并重派」免「需求已变化」警告（改单本身即知情确认）。
    let exempt = check_manual_resume_intent(Some("hash_old"), "hash_new", 2, None, true);
    assert_eq!(exempt, ManualResumeIntentCheck::Clear);
}

#[test]
fn c_line_unchanged_with_terminal_chain_warns_even_with_edit_flag() {
    // 需求未变 + 有终结挑战链 → 提示原样重派预计同样失败（NB-12 五连重放解药）。
    let r = check_manual_resume_intent(Some("hash_same"), "hash_same", 1, None, false);
    assert!(matches!(
        r,
        ManualResumeIntentCheck::UnchangedWithTerminalChain {
            terminal_chain_count: 1,
            ref message,
            ..
        } if message.contains("原样重派预计同样失败")
    ));
    // 即使走改单通道但实质未改动任何意图字段 → 仍提示（改单未真改意图的防呆）。
    let still = check_manual_resume_intent(Some("hash_same"), "hash_same", 2, None, true);
    assert!(matches!(
        still,
        ManualResumeIntentCheck::UnchangedWithTerminalChain { .. }
    ));
    // 无终结挑战链且需求未变 → Clear（普通停车单直接续做）。
    let clean = check_manual_resume_intent(Some("hash_same"), "hash_same", 0, None, false);
    assert_eq!(clean, ManualResumeIntentCheck::Clear);
}

#[test]
fn c_line_legacy_handoff_without_intent_hash_degrades_honestly() {
    // 旧档案无 intent_hash + 无终结链 → Clear（不瞎报需求已变）。
    assert_eq!(
        check_manual_resume_intent(None, "hash_cur", 0, None, false),
        ManualResumeIntentCheck::Clear
    );
    // 旧档案无 intent_hash + 有终结链且未偏离关闭锚 → 仍给原样重派提示。
    assert!(matches!(
        check_manual_resume_intent(None, "hash_cur", 1, Some("hash_cur"), false),
        ManualResumeIntentCheck::UnchangedWithTerminalChain { .. }
    ));
    // 若已偏离关闭锚（用户改过单）→ Clear。
    assert_eq!(
        check_manual_resume_intent(None, "hash_new", 1, Some("hash_old"), false),
        ManualResumeIntentCheck::Clear
    );
}
