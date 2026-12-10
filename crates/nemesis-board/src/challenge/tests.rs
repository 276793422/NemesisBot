//! challenge 模块回归锁（挑战回路计划批 2）：解析三态 / 证据门槛 /
//! 时效门 / 诱导臂文案契约。

use super::*;

// ---------------------------------------------------------------------------
// parse_challenge_block：三态与容错
// ---------------------------------------------------------------------------

fn sample_block() -> String {
    "交付说明在前。\n<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: file:docs/prd.md\n    text_hash: aabbccdd\n    evidence: 探针输出 InvokePattern=0\n  - source: issue:NB-12\n    text_hash: -\n    evidence: 描述要求 --locked 构建且禁改 Cargo.toml\nproposal: 拆放开 features 冻结的前置子单\n</CHALLENGE>\n后续文字。"
        .to_string()
}

#[test]
fn parse_valid_block_two_constraints() {
    match parse_challenge_block(&sample_block()) {
        ChallengeIntake::Valid(b) => {
            assert_eq!(b.challenge_type, ChallengeType::RequirementConflict);
            assert_eq!(b.constraints.len(), 2);
            assert_eq!(b.constraints[0].source, "file:docs/prd.md");
            assert_eq!(b.constraints[0].text_hash, "aabbccdd");
            assert_eq!(b.constraints[0].evidence, "探针输出 InvokePattern=0");
            assert_eq!(b.constraints[1].text_hash, "-", "issue 形态 hash 显式省略");
            assert!(b.proposal.contains("前置子单"));
        }
        other => panic!("合法块应解析成功，实际 {other:?}"),
    }
}

#[test]
fn parse_capability_gap_type() {
    let text = "<CHALLENGE>\ntype: capability_gap\nconstraints:\n  - source: file:x.md\n    text_hash: -\n    evidence: 缺 chrome 环境\nproposal: 改用纯计算方案\n</CHALLENGE>";
    match parse_challenge_block(text) {
        ChallengeIntake::Valid(b) => assert_eq!(b.challenge_type, ChallengeType::CapabilityGap),
        other => panic!("capability_gap 应解析成功，实际 {other:?}"),
    }
}

#[test]
fn parse_env_impossible_type() {
    // 标准有效性闸批 5：宿主物理/权限不可补壁垒第三臂（须附客观命令输出）。
    let text = "<CHALLENGE>\ntype: env_impossible\nconstraints:\n  - source: file:docs/prd.md\n    text_hash: -\n    evidence: netsh advfirewall 添加规则报 ACCESS DENIED，当前 shell ADMIN=NO\nproposal: 防火墙重跑场景换等价本机可验证方案\n</CHALLENGE>";
    match parse_challenge_block(text) {
        ChallengeIntake::Valid(b) => {
            assert_eq!(b.challenge_type, ChallengeType::EnvImpossible);
            assert_eq!(ChallengeType::EnvImpossible.as_str(), "env_impossible");
            assert_eq!(
                ChallengeType::parse("env_impossible"),
                Some(ChallengeType::EnvImpossible)
            );
        }
        other => panic!("env_impossible 应解析成功，实际 {other:?}"),
    }
}

#[test]
fn challenge_type_value_domain_frozen() {
    // 值域漂移哨：as_str/parse 双向 + schema 模板含全部合法值。
    for t in [
        ChallengeType::RequirementConflict,
        ChallengeType::EnvImpossible,
        ChallengeType::CapabilityGap,
    ] {
        assert_eq!(ChallengeType::parse(t.as_str()), Some(t));
    }
    let schema = render_challenge_schema();
    assert!(schema.contains("requirement_conflict"));
    assert!(schema.contains("env_impossible"));
    assert!(schema.contains("capability_gap"));
    assert!(schema.contains("三选一"), "schema type 注释应说明三选一");
}

#[test]
fn parse_no_challenge_and_unclosed() {
    assert!(matches!(
        parse_challenge_block("普通交付文本，没有挑战块"),
        ChallengeIntake::NoChallenge
    ));
    match parse_challenge_block("<CHALLENGE>\ntype: requirement_conflict\n") {
        ChallengeIntake::Malformed(why) => {
            assert!(why.contains("</CHALLENGE>"), "缺结束行原因须可见：{why}");
        }
        other => panic!("有开无合应 Malformed，实际 {other:?}"),
    }
}

#[test]
fn parse_rejects_missing_type_or_proposal_or_constraints() {
    let no_type =
        "<CHALLENGE>\nconstraints:\n  - source: file:x\n    evidence: e\nproposal: p\n</CHALLENGE>";
    assert!(matches!(
        parse_challenge_block(no_type),
        ChallengeIntake::Malformed(_)
    ));
    let no_proposal = "<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: file:x\n    evidence: e\n</CHALLENGE>";
    assert!(matches!(
        parse_challenge_block(no_proposal),
        ChallengeIntake::Malformed(_)
    ));
    let no_constraints = "<CHALLENGE>\ntype: requirement_conflict\nproposal: p\n</CHALLENGE>";
    assert!(matches!(
        parse_challenge_block(no_constraints),
        ChallengeIntake::Malformed(_)
    ));
    let bad_type = "<CHALLENGE>\ntype: vibes\nconstraints:\n  - source: file:x\n    evidence: e\nproposal: p\n</CHALLENGE>";
    match parse_challenge_block(bad_type) {
        ChallengeIntake::Malformed(why) => assert!(why.contains("值域非法"), "{why}"),
        other => panic!("非法 type 应 Malformed，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// intake_review：证据门槛 → 时效门
// ---------------------------------------------------------------------------

#[test]
fn intake_rejects_missing_evidence_before_staleness() {
    let text = "<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: file:x.md\n    text_hash: -\n    evidence: \nproposal: p\n</CHALLENGE>";
    let ChallengeIntake::Valid(b) = parse_challenge_block(text) else {
        panic!("空 evidence 应解析成功（门判定拒绝，不是解析拒绝）");
    };
    match intake_review(&b, &|_| Some(text_hash_of("任意正文".as_bytes()))) {
        IntakeVerdict::RejectNoEvidence(missing) => assert_eq!(missing, vec![0]),
        other => panic!("无证据应 RejectNoEvidence，实际 {other:?}"),
    }
}

#[test]
fn intake_accepts_when_hashes_match_or_omitted() {
    let current = text_hash_of("PRD v2 正文".as_bytes());
    let text = format!(
        "<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: file:docs/prd.md\n    text_hash: {current}\n    evidence: e1\n  - source: issue:NB-12\n    text_hash: -\n    evidence: e2\nproposal: p\n</CHALLENGE>"
    );
    let ChallengeIntake::Valid(b) = parse_challenge_block(&text) else {
        panic!("应解析成功");
    };
    let resolved = move |source: &str| {
        if source == "file:docs/prd.md" {
            Some(current.clone())
        } else {
            None // issue 引用 resolver 缺席，但 hash 省略 = 跳过时效核
        }
    };
    assert_eq!(intake_review(&b, &resolved), IntakeVerdict::Accept);
}

#[test]
fn intake_rejects_stale_hash_case_insensitive() {
    let text = "<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: file:docs/prd.md\n    text_hash: AAAA1111BBBB2222CCCC3333DDDD4444EEEE5555FFFF6666AAAA1111BBBB2222\n    evidence: e\nproposal: p\n</CHALLENGE>";
    let ChallengeIntake::Valid(b) = parse_challenge_block(text) else {
        panic!("应解析成功");
    };
    // 现值同串小写 = 哈希匹配（大小写不敏感比对）→ 通过；
    let lower = "aaaa1111bbbb2222cccc3333dddd4444eeee5555ffff6666aaaa1111bbbb2222";
    assert_eq!(
        intake_review(&b, &move |_: &str| Some(lower.to_string())),
        IntakeVerdict::Accept
    );
    // 现值不同 = 时效弹回。
    match intake_review(&b, &|_| Some(text_hash_of(b"revised"))) {
        IntakeVerdict::RejectStale(items) => {
            assert_eq!(items.len(), 1);
            assert!(items[0].1.contains("引用文本已变化"), "{:?}", items[0]);
        }
        other => panic!("旧证据应 RejectStale，实际 {other:?}"),
    }
}

#[test]
fn intake_rejects_bad_hash_form_and_unresolvable_source() {
    let text = "<CHALLENGE>\ntype: requirement_conflict\nconstraints:\n  - source: prd.md §B-02\n    text_hash: short\n    evidence: e\nproposal: p\n</CHALLENGE>";
    let ChallengeIntake::Valid(b) = parse_challenge_block(text) else {
        panic!("应解析成功");
    };
    match intake_review(&b, &|_| None) {
        IntakeVerdict::RejectStale(items) => {
            assert_eq!(items.len(), 1);
            let why = &items[0].1;
            assert!(
                why.contains("形态非法") || why.contains("无法解析"),
                "拒因须可读：{why}"
            );
        }
        other => panic!("坏 hash 形态应 RejectStale，实际 {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// text_hash_of：sha256 已知向量（worker 侧 sha256sum 语义对齐）
// ---------------------------------------------------------------------------

#[test]
fn text_hash_matches_known_sha256_vector() {
    assert_eq!(
        text_hash_of(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

// ---------------------------------------------------------------------------
// render_nudge_comment：诱导臂文案契约
// ---------------------------------------------------------------------------

#[test]
fn nudge_comment_carries_schema_fork_and_declaration() {
    let with_decl = render_nudge_comment(2, Some("卡点：Cargo.toml 禁改"));
    assert!(with_decl.contains("失败第 2 拍"));
    assert!(with_decl.contains("<CHALLENGE>"));
    assert!(with_decl.contains("requirement_conflict"));
    assert!(with_decl.contains("capability_gap"));
    assert!(with_decl.contains("evidence"));
    assert!(with_decl.contains("针对失败签名修复"), "分叉指令须在场");
    assert!(with_decl.contains("Cargo.toml 禁改"), "上次声明须带出");
    let without = render_nudge_comment(3, None);
    assert!(!without.contains("上次执行方"), "无声明时不渲染该行");
    assert!(without.starts_with(CHALLENGE_NUDGE_MARKER));
}

// ---------------------------------------------------------------------------
// 修订单 AMENDMENT 面（挑战回路计划批 3）
// ---------------------------------------------------------------------------

#[test]
fn parse_amendment_block_valid_files_issues_impact() {
    let text = "交付说明在前。\n<AMENDMENT>\nfiles:\n  - target: file:docs/prd.md\n    staged: prd.revised.md\nissues:\n  - issue: NB-12\n    description_file: revised/nb12.desc.md\n    ac_file: revised/nb12.ac.md\nimpact:\n  - NB-13 的 AC 引用 prd.md §B-02\n</AMENDMENT>\n尾巴。\n";
    let AmendmentIntake::Valid(block) = parse_amendment_block(text) else {
        panic!("合法块应解析为 Valid");
    };
    assert_eq!(
        block.files,
        vec![AmendmentFile {
            target: "file:docs/prd.md".into(),
            staged: "prd.revised.md".into()
        }]
    );
    assert_eq!(block.issues.len(), 1);
    assert_eq!(block.issues[0].issue, "NB-12");
    assert_eq!(block.issues[0].description_file, "revised/nb12.desc.md");
    assert_eq!(block.issues[0].ac_file, "revised/nb12.ac.md");
    assert_eq!(block.impact, vec!["NB-13 的 AC 引用 prd.md §B-02"]);
}

#[test]
fn parse_amendment_block_empty_and_missing_forms() {
    // 无块 = NoBlock（复现失败的诚实申报形态）。
    assert!(matches!(
        parse_amendment_block("复现失败，矛盾不成立。"),
        AmendmentIntake::NoBlock
    ));
    // 有开无合 = Malformed。
    let text = "<AMENDMENT>\nfiles:\n";
    let AmendmentIntake::Malformed(why) = parse_amendment_block(text) else {
        panic!("未闭合块应为 Malformed");
    };
    assert!(why.contains("</AMENDMENT>"));
    // 空块（三段全缺）= Valid 但修订包审查拒。
    let empty = "<AMENDMENT>\n</AMENDMENT>";
    assert!(matches!(
        parse_amendment_block(empty),
        AmendmentIntake::Valid(_)
    ));
}

#[test]
fn parse_amendment_block_rejects_unknown_and_bad_shapes() {
    // 未知顶层行。
    let bad_top = "<AMENDMENT>\nsneaky: x\n</AMENDMENT>";
    assert!(matches!(
        parse_amendment_block(bad_top),
        AmendmentIntake::Malformed(_)
    ));
    // target 非 file: 前缀。
    let bad_target = "<AMENDMENT>\nfiles:\n  - target: docs/prd.md\n    staged: a.md\n</AMENDMENT>";
    let AmendmentIntake::Malformed(why) = parse_amendment_block(bad_target) else {
        panic!("非 file: target 应 Malformed");
    };
    assert!(why.contains("file:"));
    // staged 越界（..）。
    let escape =
        "<AMENDMENT>\nfiles:\n  - target: file:docs/prd.md\n    staged: ../evil.md\n</AMENDMENT>";
    let AmendmentIntake::Malformed(why) = parse_amendment_block(escape) else {
        panic!("越界 staged 应 Malformed");
    };
    assert!(why.contains(".."));
    // staged 绝对路径。
    let abs = "<AMENDMENT>\nfiles:\n  - target: file:a.md\n    staged: /etc/x.md\n</AMENDMENT>";
    assert!(matches!(
        parse_amendment_block(abs),
        AmendmentIntake::Malformed(_)
    ));
    // issues 条目未知字段。
    let bad_issue = "<AMENDMENT>\nissues:\n  - issue: NB-1\n    inline_text: 偷渡\n</AMENDMENT>";
    assert!(matches!(
        parse_amendment_block(bad_issue),
        AmendmentIntake::Malformed(_)
    ));
}

#[test]
fn amendment_pack_review_gates_empty_and_missing_staged() {
    let block = AmendmentBlock {
        files: vec![AmendmentFile {
            target: "file:docs/prd.md".into(),
            staged: "prd.revised.md".into(),
        }],
        issues: Vec::new(),
        impact: Vec::new(),
    };
    // staged 在场 → 过。
    let ok = amendment_pack_review(&block, &|s| {
        (s == "prd.revised.md").then_some(std::path::PathBuf::from("/ws/prd.revised.md"))
    });
    assert!(ok.is_ok());
    // staged 缺席 → 拒且点名。
    let missing = amendment_pack_review(&block, &|_| None);
    assert!(missing.is_err());
    assert!(missing.unwrap_err().contains("prd.revised.md"));
    // 空修订包 → 拒。
    let empty = AmendmentBlock::default();
    let err = amendment_pack_review(&empty, &|_| None).unwrap_err();
    assert!(err.contains("修订包为空"));
    // issue 条目两个文件字段全空 → 拒。
    let bare = AmendmentBlock {
        files: vec![AmendmentFile {
            target: "file:a.md".into(),
            staged: "a.md".into(),
        }],
        issues: vec![AmendmentIssueEdit {
            issue: "NB-1".into(),
            description_file: String::new(),
            ac_file: String::new(),
        }],
        impact: Vec::new(),
    };
    let err = amendment_pack_review(&bare, &|s| {
        (s == "a.md").then_some(std::path::PathBuf::from("/ws/a.md"))
    })
    .unwrap_err();
    assert!(err.contains("NB-1"));
}

#[test]
fn profession_mapping_follows_plan_table() {
    assert_eq!(
        profession_for_constraints(&["file:docs/prd.md"]),
        "architecture"
    );
    assert_eq!(
        profession_for_constraints(&["ban:架构基线", "file:docs/adr.md"]),
        "architecture"
    );
    assert_eq!(
        profession_for_constraints(&["ui-spec:设计规范"]),
        "ui-design"
    );
    // 缺省（无任何可识别来源）。
    assert_eq!(profession_for_constraints(&[]), "architecture");
}

#[test]
fn amendment_order_description_carries_facts_repro_and_schema() {
    let constraints = vec![ChallengeConstraint {
        source: "file:docs/prd.md".into(),
        text_hash: String::new(),
        evidence: "AC 要求 X 且约束禁 Y".into(),
    }];
    let desc = render_amendment_order_description(
        "NB-9",
        &constraints,
        "放开 --locked 冻结",
        "<ws>/board/amendments/NB-9-R1",
    );
    // 事实面：约束引用 + 证据逐条注入。
    assert!(desc.contains("NB-9"));
    assert!(desc.contains("file:docs/prd.md"));
    assert!(desc.contains("AC 要求 X 且约束禁 Y"));
    assert!(desc.contains("放开 --locked 冻结"));
    // 复现准入第一步 + 修订单工作区路径。
    assert!(desc.contains("复现"));
    assert!(desc.contains("board/amendments/NB-9-R1"));
    assert!(desc.contains("reproduction.md"));
    // 复现失败 = 不输出块的诚实出口。
    assert!(desc.contains("不输出 <AMENDMENT> 块"));
    // schema 模板在场。
    assert!(desc.contains("<AMENDMENT>"));
    assert!(desc.contains("staged:"));
    // 修订作者独立（≠ 挑战者）。
    assert!(desc.contains("独立验证"));
    // AC 模板同款锚点。
    let ac = render_amendment_order_acceptance("<ws>/board/amendments/NB-9-R1");
    assert!(ac.contains("<AMENDMENT>"));
    assert!(ac.contains("reproduction.md"));
}

// ---------------------------------------------------------------------------
// 渲染器 ↔ 解析器咬合回归锁（2026-12-04 BUG：`\` 行续行吃掉下一行行首
// 缩进，渲染器教的格式与解析器要的格式相反，worker 照官方模板提交必被
// 拒——NB-50/53/59 三例实证，看板全锁死。模板已改 concat! 逐行字面量；
// 本组锁保证任何后续模板改动违反缩进/注释纪律当场红。）
// ---------------------------------------------------------------------------

#[test]
fn rendered_challenge_schema_parses_after_placeholder_substitution() {
    let real_hash = text_hash_of("docs/prd.md 当前正文".as_bytes());
    let schema = render_challenge_schema()
        .replace("<64 位 hex>", &real_hash)
        .replace(
            "<可复现证据原文/命令输出>",
            "DisplayConfigSetDeviceInfo(-4) failed: 5",
        )
        .replace("<一句话修订方向>", "放开显示缩放冻结，验收改用 100% 缩放档");
    // worker 现实形态：fenced 块连同前后说明一起贴进交付正文。
    let text = format!("评审说明在前。\n{schema}\n补充说明在后。");
    let ChallengeIntake::Valid(b) = parse_challenge_block(&text) else {
        panic!("渲染器输出的挑战 schema 经占位替换后必须能被解析器接受（咬合契约）");
    };
    assert_eq!(b.challenge_type, ChallengeType::RequirementConflict);
    assert_eq!(b.constraints.len(), 2, "两条示例条目都必须成条");
    assert_eq!(b.constraints[0].source, "file:docs/prd.md");
    assert_eq!(b.constraints[0].text_hash, real_hash);
    assert!(b.constraints[0].evidence.contains("failed"));
    assert_eq!(b.constraints[1].source, "issue:NB-12");
    assert!(
        b.constraints[1].text_hash.is_empty(),
        "issue 形态 hash 缺省"
    );
    assert!(!b.constraints[1].evidence.is_empty());
    assert_eq!(b.proposal, "放开显示缩放冻结，验收改用 100% 缩放档");
    // 受理门全链咬合：file 条目 hash 机械比对 + issue 条目省略跳过时效核。
    let hash_for_resolver = real_hash.clone();
    let resolved =
        move |source: &str| (source == "file:docs/prd.md").then(|| hash_for_resolver.clone());
    assert_eq!(intake_review(&b, &resolved), IntakeVerdict::Accept);
}

#[test]
fn rendered_challenge_schema_indent_bytes_locked() {
    let s = render_challenge_schema();
    assert!(
        s.contains("\nconstraints:\n") && s.contains("\n  - source: file:"),
        "条目族缩进丢失（续行吃缩进病复发，照模板提交必被拒）：{s:?}"
    );
    assert!(s.contains("\n    text_hash:"), "子字段缩进丢失：{s:?}");
    assert!(s.contains("\n    evidence:"), "子字段缩进丢失：{s:?}");
    assert!(
        !s.contains("\n- source:"),
        "顶格条目 = 解析器族结束判据，模板不得出现：{s:?}"
    );
    assert!(
        !s.contains("type: requirement_conflict   #"),
        "type 值后不得内联注释（trim 后值域比对会连注释一起失败）：{s:?}"
    );
}

#[test]
fn nudge_comment_embedded_schema_parses() {
    // worker 照抄诱导段骨架（占位值原样）也必须格式合法——弹回只该发生在
    // 证据/时效门，不该发生在格式门。
    let nudge = render_nudge_comment(2, Some("卡点：Cargo.toml 禁改"));
    let ChallengeIntake::Valid(b) = parse_challenge_block(&nudge) else {
        panic!("诱导段内嵌 schema 必须可被解析器原样接受（咬合契约）");
    };
    assert_eq!(b.constraints.len(), 2);
}

// ---------------------------------------------------------------------------
// 弹回/拒因通知 + 最后通牒评论（环境不可达验收自动裁决 2026-12-04 批 A/B）：
// 评论以 CHALLENGE_NUDGE_MARKER 开头 = dispatch 轮次绑定注入 probe
//（starts_with）兼容——弹回评论自身就是修正版模板的注入载体。
// ---------------------------------------------------------------------------

#[test]
fn reject_notice_carries_marker_and_parses() {
    let notice = render_challenge_reject_notice(3, "证据缺失", "#1");
    assert!(notice.starts_with(CHALLENGE_NUDGE_MARKER), "{notice:?}");
    assert!(notice.contains("⛔ 挑战拒绝（证据缺失）"), "{notice}");
    assert!(notice.contains("#1"));
    let ChallengeIntake::Valid(b) = parse_challenge_block(&notice) else {
        panic!("拒因通知内嵌 schema 必须可被解析器原样接受（咬合契约）");
    };
    assert_eq!(b.constraints.len(), 2);
}

#[test]
fn malformed_notice_carries_marker_and_parses() {
    let notice = render_challenge_malformed_notice(2, "constraints 为空：至少一条条目");
    assert!(notice.starts_with(CHALLENGE_NUDGE_MARKER), "{notice:?}");
    assert!(notice.contains("⛔ 挑战块格式不合法"), "{notice}");
    let ChallengeIntake::Valid(b) = parse_challenge_block(&notice) else {
        panic!("格式弹回通知内嵌 schema 必须可被解析器原样接受（咬合契约）");
    };
    assert_eq!(b.constraints.len(), 2);
}

#[test]
fn lastcall_comment_marker_contract() {
    let lc = render_lastcall_comment(4, Some("卡点：并发窗口无法收敛"));
    // injection probe 兼容（starts_with nudge marker）+ 通牒身份标记在场。
    assert!(lc.starts_with(CHALLENGE_NUDGE_MARKER), "{lc:?}");
    assert!(lc.contains(CHALLENGE_LASTCALL_MARKER), "{lc}");
    assert!(lc.contains("停车"), "二次声明停车警示必须在场：{lc}");
    assert!(
        lc.contains("卡点：并发窗口无法收敛"),
        "上次声明须带出：{lc}"
    );
    let ChallengeIntake::Valid(b) = parse_challenge_block(&lc) else {
        panic!("通牒评论内嵌 schema 必须可被解析器原样接受（咬合契约）");
    };
    assert_eq!(b.constraints.len(), 2);
}

#[test]
fn rendered_amendment_schema_parses_and_pack_reviews() {
    let s = render_amendment_schema();
    assert!(
        s.contains("\nfiles:\n  - target:"),
        "files 条目族缩进丢失（续行吃缩进病复发）：{s:?}"
    );
    assert!(s.contains("\n    staged:"), "staged 子字段缩进丢失：{s:?}");
    assert!(
        !s.contains("\n- target:"),
        "顶格条目 = 族结束判据，模板不得出现：{s:?}"
    );
    // 模板值即合法示例值：原样（无需替换）必须过解析 + 修订包预检。
    let AmendmentIntake::Valid(block) = parse_amendment_block(&s) else {
        panic!("渲染器输出的修订 schema 必须能被解析器原样接受（咬合契约）");
    };
    assert_eq!(block.files.len(), 1);
    assert_eq!(block.files[0].target, "file:docs/prd.md");
    assert_eq!(block.files[0].staged, "prd.revised.md");
    assert_eq!(block.issues.len(), 1);
    assert_eq!(block.issues[0].issue, "NB-12");
    assert_eq!(block.issues[0].description_file, "revised/nb12.desc.md");
    assert_eq!(block.issues[0].ac_file, "revised/nb12.ac.md");
    assert_eq!(block.impact, vec!["NB-13 的 AC 引用 prd.md §B-02"]);
    let staged_ok = |k: &str| {
        matches!(
            k,
            "prd.revised.md" | "revised/nb12.desc.md" | "revised/nb12.ac.md"
        )
        .then(|| std::path::PathBuf::from("/ws").join(k))
    };
    assert!(amendment_pack_review(&block, &staged_ok).is_ok());
}
