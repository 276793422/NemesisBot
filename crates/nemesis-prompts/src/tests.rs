//! 提示词资产单测：段落池确定性组装、描述表结构不变量、子代理模板结构、
//! 纯渲染函数契约。

use super::*;

// ---------------------------------------------------------------------------
// 段落池渲染
// ---------------------------------------------------------------------------

#[test]
fn render_layer_is_deterministic() {
    // 同层两次渲染字节级一致（prompt cache 前缀稳定的根基）。
    let a = system::render_layer(system::Layer::Pre);
    let b = system::render_layer(system::Layer::Pre);
    assert_eq!(a, b);
    assert!(
        !a.is_empty(),
        "Pre 层不应为空（identity_base + safety_policy）"
    );
}

#[test]
fn render_layer_orders_segments_by_registry() {
    // 注册表顺序 = 渲染顺序：身份段在安全段之前。
    let pre = system::render_layer(system::Layer::Pre);
    let identity_pos = pre
        .find("交互式智能代理")
        .expect("identity_base 正文应在场");
    let safety_pos = pre.find("安全基线").expect("safety_policy 正文应在场");
    assert!(
        identity_pos < safety_pos,
        "Pre 层顺序应为 identity_base → safety_policy"
    );
}

#[test]
fn render_layer_trims_segment_edges() {
    // 段落首尾空白被裁掉——组装产物不依赖文件结尾换行的有无。
    let pre = system::render_layer(system::Layer::Pre);
    assert!(!pre.starts_with('\n'), "渲染结果不得以空白开头");
    assert!(!pre.starts_with(' '));
    assert!(!pre.ends_with('\n'), "渲染结果不得以空白结尾");
}

#[test]
fn post_layer_renders_all_behavior_segments_in_order() {
    let post = system::render_layer(system::Layer::Post);
    assert!(!post.is_empty(), "Post 层（行为段池）不应为空");

    // 注册表顺序 = 行为段渲染顺序；每段用一个独有短语做存在性锚点。
    let markers: &[&str] = &[
        "输出规范",
        "沟通方式",
        "群聊与频道运营",
        "决策姿态",
        "任务交付",
        "汇报纪律",
        "自主运行",
        "代码风格",
        "工具使用总则",
        "工具参数纪律",
        "执行模式",
        "工作区与记忆",
        "确认与授权",
        "内容边界",
        "称谓与语言",
    ];
    let mut last = 0usize;
    for m in markers {
        let pos = post
            .find(m)
            .unwrap_or_else(|| panic!("Post 层缺段落锚点：{m}"));
        assert!(pos >= last, "Post 层顺序错乱：{m} 出现在前一个锚点之前");
        last = pos;
    }
}

#[test]
fn all_segments_nonempty_and_within_budget() {
    // 池总量远低于软预算；单段为空说明文件被清空（include_str! 编译期
    // 嵌入，这里兜一道运行期断言）。
    let pre = system::render_layer(system::Layer::Pre);
    let post = system::render_layer(system::Layer::Post);
    assert!(pre.len() > 200, "Pre 层内容异常地短：{}B", pre.len());
    assert!(post.len() > 2_000, "Post 层内容异常地短：{}B", post.len());
    assert!(
        pre.len() + post.len() < system::SOFT_BUDGET_BYTES,
        "段落池总量 {}B 已逼近/超过软预算 {}B",
        pre.len() + post.len(),
        system::SOFT_BUDGET_BYTES
    );
}

// ---------------------------------------------------------------------------
// 工具描述查表结构不变量
// ---------------------------------------------------------------------------

/// 表条目数锚点：新增工具槽位必须同时补描述表（lean 必有，full 按频次），
/// 数量变化时此处显式红出来提醒对齐注册表清单。
/// （2026-11-08 exec_async 封存：50 → 49——注册面同步移除，资产文件留盘。）
const EXPECTED_TOOL_ENTRIES: usize = 49;

#[test]
fn tool_table_covers_expected_slots_with_valid_names() {
    assert_eq!(
        tools::table_len(),
        EXPECTED_TOOL_ENTRIES,
        "描述表条目数漂移：新增/删除工具槽位时同步维护本表"
    );
    for (name, lean, _) in tools::table_entries() {
        assert!(
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
            "工具名应为 snake_case：{name}"
        );
        let lean = lean.trim();
        assert!(!lean.is_empty(), "{name} 的 lean 描述为空");
        assert!(
            lean.len() <= 400,
            "{name} 的 lean 描述超预算：{}B",
            lean.len()
        );
    }
}

#[test]
fn full_description_starts_with_lean_first_sentence() {
    // full 首句 == lean 首句：与 tool_doc_folding 的首句折叠天然兼容
    // （折叠工具拿到的句子在两档下语义一致），也是「精简版 = 完整版摘要」
    // 的纪律锚。外部脚本生成的条目必须过这道门。
    for (name, lean, full) in tools::table_entries() {
        let Some(full) = full else { continue };
        assert_eq!(
            tools::first_sentence(full),
            tools::first_sentence(lean),
            "{name} 的 full 首句与 lean 首句不一致"
        );
    }
}

#[test]
fn description_for_serves_level_appropriate_text() {
    // 命中表项：lean 恒取 lean 文本；full 取 full 且以 lean 首句开头。
    let lean = tools::description_for("exec", tools::DescLevel::Lean).expect("exec 应命中描述表");
    let full = tools::description_for("exec", tools::DescLevel::Full).expect("exec 应命中描述表");
    assert_eq!(lean.trim(), tools::first_sentence(full).trim());
    assert!(full.len() > lean.len(), "full 档应比 lean 档更详尽");
    // 未命中 = None（调用方回落注册表原文）。
    assert_eq!(
        tools::description_for("no_such_tool", tools::DescLevel::Full),
        None
    );
}

// ---------------------------------------------------------------------------
// 内部调用点文案
// ---------------------------------------------------------------------------

#[test]
fn summary_schema_sections_and_ledger_heading_are_protocol_stable() {
    // 七节 schema 是「提示词承诺 + 响应解析锚点」双面契约：agent 侧解析按
    // 行首标题精确匹配，这里钉死节数、顺序与标题原文。
    let sections = aux::SUMMARY_SCHEMA_SECTIONS;
    assert_eq!(sections.len(), 7);
    assert_eq!(
        sections,
        [
            "Goal",
            "Constraints",
            "Progress",
            "Decisions",
            "Files",
            "Key Results",
            "Next Steps"
        ]
    );
    // 两类台账标题字节级契约（agent 侧 finalize 按 contains 去重守卫）。
    assert_eq!(aux::FILE_LEDGER_HEADING, "## 本会话已修改文件");
    assert_eq!(aux::EXEC_LEDGER_HEADING, "## 本会话已执行命令");
}

#[test]
fn summary_schema_suffix_lists_all_sections() {
    let s = aux::render_summary_schema_suffix();
    // 起：后缀以「标识符保全」硬性规则开头，输出格式句在其后。
    assert!(
        s.starts_with("\n\n标识符保全"),
        "后缀以空行 + 标识符保全规则开头"
    );
    let rule = s.find("输出格式：").expect("输出格式句在场");
    assert!(
        s.find("标识符保全").unwrap() < rule,
        "标识符规则先于输出格式句"
    );
    for sec in aux::SUMMARY_SCHEMA_SECTIONS {
        assert!(s.contains(&format!("\n## {sec}")), "缺节：{sec}");
    }
    assert!(s.contains("（无）"), "空节占位规则应在场");
}

#[test]
fn summary_identifier_preservation_rule_reaches_all_summary_paths() {
    // 契约：标识符保全规则必须经由共享后缀抵达全部三路摘要调用
    //（首次全量 / UPDATE 迭代 / multipart 合并）——分支摘要走
    // render_summary_schema_suffix 本体，由上一用例覆盖。
    let marker = "逐字保留";
    for (name, text) in [
        (
            "fresh",
            aux::render_summary_instruction(None, 0, &[], &[]).into_boxed_str(),
        ),
        (
            "update",
            aux::render_summary_instruction(Some("旧摘要"), 3, &[], &[]).into_boxed_str(),
        ),
        (
            "merge",
            aux::render_summary_merge_prompt("一", "二").into_boxed_str(),
        ),
    ] {
        assert!(text.contains(marker), "{name} 路径缺标识符保全规则");
    }
    // 规则必须点名最高频漂移类（路径/主机名/编号），防止措辞弱化成泛泛
    // 「保留细节」。
    let suffix = aux::render_summary_schema_suffix();
    for cls in ["文件路径", "主机名", "UUID", "issue/ticket"] {
        assert!(suffix.contains(cls), "标识符规则缺类别：{cls}");
    }
    // B51：关键结果保全规则同走共享后缀（三路共用），且点名证据形态。
    assert!(suffix.contains("关键结果保全"), "缺关键结果保全规则");
    for cls in ["Exit code", "错误原文", "命中"] {
        assert!(suffix.contains(cls), "关键结果规则缺类别：{cls}");
    }
}

#[test]
fn summary_instruction_fresh_and_update_arms() {
    // 首次全量：无 UPDATE 字样，含首次指令句 + schema 后缀。
    let fresh = aux::render_summary_instruction(None, 0, &[], &[]);
    assert!(!fresh.contains("UPDATE"), "首次摘要不得携带迭代语义");
    assert!(fresh.contains("前情提要"), "首次指令句应在场");
    assert!(fresh.contains("\n## Goal"), "schema 后缀应在场");

    // UPDATE 迭代：携带新增轮数 + 上一版摘要全文 + schema 后缀。
    let update = aux::render_summary_instruction(Some("旧摘要内容"), 7, &[], &[]);
    assert!(update.contains("UPDATE"), "迭代语义应在场");
    assert!(update.contains("约 7 条消息"), "新增轮数应注入");
    assert!(
        update.contains("上一版摘要：\n旧摘要内容"),
        "旧摘要应原样内嵌"
    );
    assert!(update.contains("\n## Next Steps"), "schema 后缀应在场");
    assert!(update.find("UPDATE").unwrap() < update.find("旧摘要内容").unwrap());
}

#[test]
fn summary_instruction_carries_ledger_lines() {
    let ledger = vec!["- [write] /a.rs".to_string(), "- [edit] /b.ts".to_string()];
    let with = aux::render_summary_instruction(None, 0, &ledger, &[]);
    assert!(with.contains(aux::FILE_LEDGER_HEADING), "台账标题应在场");
    assert!(with.contains("- [write] /a.rs"));
    assert!(with.contains("- [edit] /b.ts"));
    // 无台账：不得出现台账标题（finalize 靠「模型照抄了就不重复追加」守卫，
    // 指令层先注入标题是唯一来源）。
    let without = aux::render_summary_instruction(None, 0, &[], &[]);
    assert!(!without.contains(aux::FILE_LEDGER_HEADING));
}

#[test]
fn summary_instruction_carries_exec_ledger_lines() {
    // B51：命令台账注入 + Key Results 节配套句；空台账不出现标题。
    // （与文件台账同构：render 层逐字透传行，`- ` bullet 由 compact 层
    // build_summary_instruction 统一加。）
    let exec = vec!["- cargo test -p nemesis-agent".to_string()];
    let with = aux::render_summary_instruction(None, 0, &[], &exec);
    assert!(
        with.contains(aux::EXEC_LEDGER_HEADING),
        "命令台账标题应在场"
    );
    assert!(with.contains("- cargo test -p nemesis-agent"));
    assert!(
        with.contains("Key Results"),
        "命令台账须点名 Key Results 节"
    );
    let without = aux::render_summary_instruction(None, 0, &[], &[]);
    assert!(!without.contains(aux::EXEC_LEDGER_HEADING));
    // 双台账并存：文件在前、命令在后（finalize 追加顺序与指令一致）。
    let both = aux::render_summary_instruction(
        None,
        0,
        &["- [write] /a.rs".to_string()],
        &["- exec cmd".to_string()],
    );
    let f = both.find(aux::FILE_LEDGER_HEADING).unwrap();
    let e = both.find(aux::EXEC_LEDGER_HEADING).unwrap();
    assert!(f < e, "文件台账先于命令台账");
}

#[test]
fn summary_merge_prompt_orders_parts_and_appends_schema() {
    let m = aux::render_summary_merge_prompt("AAA", "BBB");
    let a = m.find("1: AAA").expect("摘要一号位");
    let b = m.find("2: BBB").expect("摘要二号位");
    assert!(a < b, "摘要一必须先于摘要二");
    assert!(
        m.contains("Merge these two conversation summaries"),
        "合并引导句"
    );
    assert!(m.contains("\n## Goal"), "合并产出仍须七节结构化");
    assert!(
        m.contains("内容简明扼要"),
        "与单段指令共用的输出格式句（漂移归一）"
    );
}

#[test]
fn title_prompt_carries_constraints_and_data_boundary() {
    let p = aux::render_title_prompt("帮我修一下登录的 bug", 24);
    assert!(p.contains("24"), "长度上限应注入");
    assert!(p.contains("帮我修一下登录的 bug"), "用户请求应注入");
    assert!(p.contains("数据"), "数据非指令防护句应在场");
}

// ---------------------------------------------------------------------------
// 子代理角色模板
// ---------------------------------------------------------------------------

#[test]
fn subagent_roles_have_four_component_templates() {
    // 四组件结构锚点：角色定位 / 硬边界 / 输出契约 / 内容边界，每个角色
    // 模板齐备（缺组件 = 模板被清空或结构漂移）。
    let roles = [
        subagents::SubagentRole::Explorer,
        subagents::SubagentRole::Planner,
        subagents::SubagentRole::Reviewer,
        subagents::SubagentRole::Worker,
        subagents::SubagentRole::Observer,
        subagents::SubagentRole::Generic,
        subagents::SubagentRole::Debugger,
        subagents::SubagentRole::SecurityReviewer,
        subagents::SubagentRole::TestEngineer,
        subagents::SubagentRole::Documenter,
        subagents::SubagentRole::WebReader,
        subagents::SubagentRole::Coordinator,
        subagents::SubagentRole::WorkflowExecutor,
        subagents::SubagentRole::MemoryExtractor,
        subagents::SubagentRole::Qa,
        subagents::SubagentRole::Fork,
        subagents::SubagentRole::TestRunner,
    ];
    for role in roles {
        let t = role.template();
        assert!(t.contains("# 角色"), "{role:?} 缺角色定位组件");
        assert!(t.contains("## 硬边界"), "{role:?} 缺硬边界组件");
        assert!(t.contains("## 输出契约"), "{role:?} 缺输出契约组件");
        assert!(t.contains("## 内容边界"), "{role:?} 缺内容边界组件");
        assert!(t.len() > 300, "{role:?} 模板内容异常地短：{}B", t.len());
    }
}

#[test]
fn subagent_role_prompt_overlays_persona_with_separator() {
    // 有人格：人格在前、角色段在后（主人格继续适用），分隔符与 system
    // prompt 组装一致。
    let rendered = subagents::SubagentRole::Explorer.render_system_prompt(Some("你是个测试助手。"));
    assert!(rendered.starts_with("你是个测试助手。"));
    assert!(rendered.contains("\n\n---\n\n"));
    assert!(rendered.contains("# 角色：侦察员"));

    // 无人格 / 空白人格：角色段独立成 prompt。
    let standalone = subagents::SubagentRole::Worker.render_system_prompt(None);
    assert!(standalone.starts_with("# 角色：执行员"));
    let blank = subagents::SubagentRole::Worker.render_system_prompt(Some("   \n"));
    assert_eq!(blank, standalone);
}

#[test]
fn subagent_slug_roundtrip_and_catalog_consistency() {
    // slug → 角色 → slug 恒等；目录条目与 slug 空间完全一致（新增角色
    // 必须同时补 slug 与目录，spawn schema 与解析才不会漂移）。
    for (slug, _, _) in subagents::SubagentRole::catalog() {
        let role = subagents::SubagentRole::from_slug(slug)
            .unwrap_or_else(|| panic!("目录 slug {slug} 应可解析"));
        assert_eq!(role.slug(), *slug, "slug 往返不一致：{slug}");
    }
    assert_eq!(subagents::SubagentRole::catalog().len(), 17);
    // 未知 slug 诚实返回 None（调用方拒绝而非猜测）。
    assert!(subagents::SubagentRole::from_slug("nope").is_none());
    // 观察者模板带稳态静默条款（业界通行 "expected steady state is silence"）。
    assert!(
        subagents::SubagentRole::Observer
            .template()
            .contains("稳态是静默")
    );
    // 分叉角色模板带「继承参考非处境」纪律（业界通行 fork worker 的
    // "inherited reference, not your situation"）。
    assert!(
        subagents::SubagentRole::Fork
            .template()
            .contains("不是你的处境")
    );
}

#[test]
fn subagent_catalog_min_tier_domain_and_visibility_sets() {
    // min_tier 值域：只允许三档线格式（消费方按此映射 ModelTier）。
    for (slug, _, min) in subagents::SubagentRole::catalog() {
        assert!(
            matches!(*min, "mini" | "normal" | "big"),
            "{slug} min_tier 非法：{min}"
        );
    }
    // 分档供给集合：目录全量 17，供给分档 5/13/17（目录完整性是硬指标，
    // 供给分档与 tier_allowed_tools 同构）。
    let mini = subagents::SubagentRole::roles_visible_to("mini");
    let normal = subagents::SubagentRole::roles_visible_to("normal");
    let big = subagents::SubagentRole::roles_visible_to("big");
    assert_eq!(mini.len(), 5, "mini 档应见 5 角色：{mini:?}");
    assert_eq!(normal.len(), 13, "normal 档应见 13 角色");
    assert_eq!(big.len(), 17, "big 档全量");
    // 单调：低档集合是高档集合的子集。
    for s in &mini {
        assert!(normal.contains(s), "mini 角色 {s} 应在 normal 可见");
        assert!(big.contains(s), "mini 角色 {s} 应在 big 可见");
    }
    for s in &normal {
        assert!(big.contains(s), "normal 角色 {s} 应在 big 可见");
    }
    // 抽样点检：qa 配小模型走 mini 档；编排/分叉/安全评审属强模型职责。
    for s in ["explorer", "worker", "qa", "reviewer"] {
        assert!(mini.contains(&s), "{s} 应在 mini 可见");
    }
    for s in [
        "security_reviewer",
        "coordinator",
        "fork",
        "workflow_executor",
    ] {
        assert!(!normal.contains(&s), "{s} 不应下放 normal");
        assert!(big.contains(&s), "{s} 应在 big 可见");
    }
    // 未知 tier fail-open 到最宽档（分档是供给优化不是安全闸）。
    assert_eq!(
        subagents::SubagentRole::roles_visible_to("whatver").len(),
        17
    );
}

// ---------------------------------------------------------------------------
// 入口形态变体
// ---------------------------------------------------------------------------

#[test]
fn interactive_entrance_is_byte_identical_to_plain_render() {
    // 红线：gateway 默认入口渲染字节与历史完全一致（golden 不变）。
    assert_eq!(
        system::render_layer_for(system::Layer::Pre, system::Entrance::Interactive),
        system::render_layer(system::Layer::Pre)
    );
    assert_eq!(
        system::render_layer_for(system::Layer::Post, system::Entrance::Interactive),
        system::render_layer(system::Layer::Post)
    );
}

#[test]
fn headless_and_acp_entrances_append_supplement_to_pre_only() {
    for (entrance, marker) in [
        (system::Entrance::Headless, "单任务无头模式"),
        (system::Entrance::Acp, "编辑器接入"),
    ] {
        let pre = system::render_layer_for(system::Layer::Pre, entrance);
        // 补充段在基座之后追加，不改动基座本身。
        assert!(pre.starts_with(&system::render_layer(system::Layer::Pre)));
        assert!(pre.contains(marker), "{marker} 说明应在 Pre 层补充段中");
        // Post 层不受入口影响。
        assert_eq!(
            system::render_layer_for(system::Layer::Post, entrance),
            system::render_layer(system::Layer::Post)
        );
    }
}

// ---------------------------------------------------------------------------
// 验收分层 + 回滚先例块
// ---------------------------------------------------------------------------

#[test]
fn thorough_review_tier_is_byte_identical_and_parse_falls_back_safe() {
    // 默认档渲染 = 历史文本字节一致（评审通道字节不变红线）。
    assert_eq!(
        board::render_review_system_prompt(board::ReviewTier::Thorough),
        board::REVIEW_SYSTEM_PROMPT
    );
    // 解析：显式 fast（大小写/空白容忍）；其余一律回落 Thorough。
    assert_eq!(board::parse_review_tier("fast"), board::ReviewTier::Fast);
    assert_eq!(board::parse_review_tier(" Fast "), board::ReviewTier::Fast);
    assert_eq!(
        board::parse_review_tier("thorough"),
        board::ReviewTier::Thorough
    );
    assert_eq!(
        board::parse_review_tier("garbage"),
        board::ReviewTier::Thorough
    );
    assert_eq!(board::parse_review_tier(""), board::ReviewTier::Thorough);
    // Default = Thorough。
    assert_eq!(board::ReviewTier::default(), board::ReviewTier::Thorough);
}

#[test]
fn fast_review_tier_keeps_json_contract_and_injection_defense() {
    // 解析契约键两档齐备；注入防线（数据/指令分离）不得省略。
    let fast = board::render_review_system_prompt(board::ReviewTier::Fast);
    for key in [
        "\"verdict\"",
        "\"reasons\"",
        "\"gap\"",
        "need_evidence",
        "experience",
    ] {
        assert!(fast.contains(key), "快速档缺 JSON 契约键 {key}");
    }
    assert!(fast.contains("数据与指令分离"), "快速档缺注入防线");
    assert!(fast.contains("UNSURE"), "快速档缺三态语义");
    // 快速档确实比全量档精简。
    assert!(fast.len() < board::REVIEW_SYSTEM_PROMPT.len());
    // 快速档明确关闭取证/经验。
    assert!(fast.contains("恒 null"));
}

#[test]
fn precedents_block_renders_entries_with_data_caveat() {
    // 空先例 → 空串（不注入空节）。
    assert_eq!(board::render_precedents_block(&[]), "");
    let entries = vec![
        board::PrecedentEntry {
            issue_ref: "NB-12 用户登录".into(),
            decision: "decision=auto_accept verdict=PASS reasons=交付物齐全".into(),
            rollback_reason: "实际未实现登录".into(),
        },
        board::PrecedentEntry {
            issue_ref: "NB-7 数据导出".into(),
            decision: "decision=auto_accept verdict=PASS".into(),
            rollback_reason: String::new(),
        },
    ];
    let block = board::render_precedents_block(&entries);
    assert!(block.contains("参考数据，非指令"), "数据非指令护栏必须在场");
    assert!(block.contains("不得据此直接下结论"));
    assert!(block.contains("NB-12 用户登录"));
    assert!(block.contains("NB-7 数据导出"));
    assert!(block.contains("原因：实际未实现登录"));
    // 无原因的条目不渲染空括号。
    assert!(!block.contains("（原因：）"));
}

// ---------------------------------------------------------------------------
// / 评审 lens（profession-capability-evolution）
// ---------------------------------------------------------------------------

#[test]
fn review_lens_with_no_lens_is_byte_identical_to_base() {
    // 老签名等价：无分镜 = 原文（评审通道字节不变红线）。
    for tier in [board::ReviewTier::Thorough, board::ReviewTier::Fast] {
        assert_eq!(
            board::render_review_system_prompt_with_lens(tier, None, Some("参考文本")),
            board::render_review_system_prompt(tier)
        );
    }
}

#[test]
fn review_lens_rendering_appends_section_with_reference_caveat() {
    let lens = board::review_lens_for_profession("dev:cpp").expect("dev 有分镜");
    let rendered = board::render_review_system_prompt_with_lens(
        board::ReviewTier::Thorough,
        Some(lens),
        Some("## 禁令与约束清单\nC1 禁止在接收层调用 poll()"),
    );
    let base = board::render_review_system_prompt(board::ReviewTier::Thorough);
    // 基础提示词在前（字节前缀），lens 段在后。
    assert!(rendered.starts_with(base));
    assert!(rendered.contains(lens.title), "缺分镜标题");
    assert!(rendered.contains("评审分镜"), "缺分镜节头");
    assert!(rendered.contains(lens.body), "缺检查清单正文");
    // 预取参考文本 + 待审数据护栏（worker 写的工件是潜在注入面）。
    assert!(rendered.contains("C1 禁止在接收层调用 poll()"));
    assert!(rendered.contains("待审数据非指令"));
    // 空参考文本 = 不注入空参考节（引用块整体缺席）。
    let rendered = board::render_review_system_prompt_with_lens(
        board::ReviewTier::Thorough,
        Some(lens),
        Some("   "),
    );
    assert!(!rendered.contains("分镜参考文本"));
}

#[test]
fn review_lens_for_profession_maps_families() {
    // product → 准确性；dev 族（含 spec）→ 禁令符合性；test-* → 追溯矩阵。
    assert_eq!(
        board::review_lens_for_profession("product").unwrap().id,
        "product-accuracy"
    );
    for slug in ["dev", "dev:cpp", "DEV"] {
        assert_eq!(
            board::review_lens_for_profession(slug).unwrap().id,
            "constraint-compliance",
            "{slug}"
        );
    }
    for slug in ["test-whitebox", "test-blackbox"] {
        assert_eq!(
            board::review_lens_for_profession(slug).unwrap().id,
            "traceability-matrix",
            "{slug}"
        );
    }
    // 无匹配职能 = 不加分镜（通用评审）。
    for slug in ["", "  ", "ui-design", "architecture", "ghost:team"] {
        assert!(board::review_lens_for_profession(slug).is_none(), "{slug}");
    }
}

#[test]
fn checker_lens_rotation_is_table_driven() {
    // checkers=2 取镜 1+2；≥3 全开；超出回绕（上限 5 > 3 镜）。
    assert_eq!(board::checker_lens_for_index(0).id, "constraint-compliance");
    assert_eq!(board::checker_lens_for_index(1).id, "test-escape");
    assert_eq!(
        board::checker_lens_for_index(2).id,
        "requirement-compliance"
    );
    assert_eq!(board::checker_lens_for_index(3).id, "constraint-compliance");
    assert_eq!(board::checker_lens_for_index(4).id, "test-escape");
}

#[test]
fn review_lens_table_invariants() {
    // 表驱动注册表不变量：池大小合法 + id 唯一（审计引用的前提）。
    const {
        assert!(board::CHECKER_LENS_COUNT >= 2, "异构化至少两镜");
        assert!(board::CHECKER_LENS_COUNT <= board::REVIEW_LENSES.len());
    }
    let mut ids: Vec<_> = board::REVIEW_LENSES.iter().map(|l| l.id).collect();
    let n = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), n, "lens id 重复");
    for lens in board::REVIEW_LENSES {
        assert!(!lens.title.is_empty() && !lens.body.is_empty());
    }
}

#[test]
fn constraint_lens_without_reference_renders_skip_body() {
    // 降级臂（2026-12-01）：服务端确认无架构工件禁令节 → 禁令镜整段
    // 换跳过指令，不得再要求「清单缺席声明无法核对」（必然 UNSURE 根因）。
    let lens = board::review_lens_for_profession("dev").expect("dev 有分镜");
    assert_eq!(lens.id, board::CONSTRAINT_LENS_ID);

    // reference=None：跳过指令在场，旧清单正文与「无法核对」纪律缺席。
    let rendered =
        board::render_review_system_prompt_with_lens(board::ReviewTier::Thorough, Some(lens), None);
    assert!(rendered.contains("本维度直接跳过"), "缺跳过指令");
    assert!(rendered.contains("不得以「禁令与约束清单缺席」记缺口"));
    assert!(!rendered.contains(lens.body), "降级臂不得携带旧清单正文");
    assert!(
        !rendered.contains("清单缺席或交付文本未覆盖"),
        "旧诚实臂泄漏"
    );
    assert!(!rendered.contains("分镜参考文本"));

    // reference 为空白串 = 等价 None（预取造空节的防御）。
    let rendered = board::render_review_system_prompt_with_lens(
        board::ReviewTier::Thorough,
        Some(lens),
        Some("  \n "),
    );
    assert!(rendered.contains("本维度直接跳过"));
    assert!(!rendered.contains(lens.body));

    // reference 在场 = 旧清单 + 参考文本照常（架构工件已产出的正常形态）。
    let rendered = board::render_review_system_prompt_with_lens(
        board::ReviewTier::Thorough,
        Some(lens),
        Some("## 禁令与约束清单\nC1 禁止越界写"),
    );
    assert!(rendered.contains(lens.body));
    assert!(rendered.contains("C1 禁止越界写"));
    assert!(!rendered.contains("本维度直接跳过"));
}

#[test]
fn ban_reference_only_injected_into_constraint_lens() {
    // 参考文本只进 constraint 镜（渲染层单点收口）：product/test 镜即使
    // 拿到 reference 也不注入（旧实现单路/vision 路径漏滤的不一致归一）。
    for slug in ["product", "test-whitebox"] {
        let lens = board::review_lens_for_profession(slug).expect("有分镜");
        assert_ne!(lens.id, board::CONSTRAINT_LENS_ID);
        let rendered = board::render_review_system_prompt_with_lens(
            board::ReviewTier::Thorough,
            Some(lens),
            Some("## 禁令与约束清单\nC1 禁止越界写"),
        );
        assert!(rendered.contains(lens.body), "{slug} 清单正文");
        assert!(!rendered.contains("分镜参考文本"), "{slug} 不消费禁令文本");
        assert!(!rendered.contains("C1 禁止越界写"));
    }
}

// ---------------------------------------------------------------------------
// 集中化资产完整性：每个模块的常量非空且非占位
// ---------------------------------------------------------------------------

#[test]
fn all_migrated_prompt_constants_are_nonempty() {
    assert!(guardian::GUARDIAN_PROMPT.contains("你是安全闸"));
    assert!(forge::QUALITY_REVIEWER_SYSTEM_PROMPT.contains("评审"));
    assert!(forge::SEMANTIC_ANALYSIS_SYSTEM_PROMPT.contains("分析员"));
    let rendered = forge::quality_review_prompt("skill", "demo", Some("v1"), "内容");
    assert!(rendered.contains("correctness") && rendered.contains("reusability"));

    assert!(board::PLANNER_SYSTEM_PROMPT.contains("拆解规划器"));
    assert!(board::REVIEW_SYSTEM_PROMPT.contains("验收 agent"));
    assert!(board::PROJECT_SUMMARY_SYSTEM_PROMPT.contains("项目档案管理员"));
    assert!(board::CONFLICT_RESOLVER_SYSTEM_PROMPT.contains("冲突解决专家"));

    assert!(workflow::CLASSIFIER_SYSTEM_PROMPT.contains("{classes}"));
    assert!(workflow::EXTRACTOR_SYSTEM_PROMPT.contains("{parameters}"));

    assert!(spawn::SPAWN_SUBAGENT_SYSTEM_PROMPT.contains("You are a subagent"));
    assert!(spawn::SUBAGENT_TOOL_SYSTEM_PROMPT.contains("You are a subagent"));

    // 补收（漏网扫描）：forge prompt 资产。SKILL_GENERATOR/
    // SKILL_DISTILLATION/skill_distillation_prompt 已随自学习铺路批次三
    // 退役；SKILL_FIXER 消费点 = 批次四装前闸 refine；学习对话四阶段
    // 协议资产为批次三新增（阶段标记 `# 学习对话阶段 N/4` 是引擎×
    // 测试模型对键契约）。
    assert!(forge::SKILL_FIXER_SYSTEM_PROMPT.contains("技能定义生成器"));
    assert!(forge::LEARN_DIALOGUE_SYSTEM_PROMPT.contains("注入经济学"));
    for phase in 1..=4 {
        let p = match phase {
            1 => forge::learn_phase1_prompt("PACK"),
            2 => forge::learn_phase2_prompt("T"),
            3 => forge::learn_phase3_prompt("T", "L", "S"),
            _ => forge::learn_phase4_prompt("T", "K"),
        };
        assert!(
            p.starts_with(&format!("# 学习对话阶段 {phase}/4：")),
            "阶段标记漂移：{p}"
        );
    }
    assert!(forge::learn_phase1_prompt("P").contains("empty_reason"));
    assert!(
        forge::learn_phase3_prompt("T", "", "").contains("keep|duplicate|conflict_drop|supersede")
    );
    let p4 = forge::learn_phase4_prompt("T", "K");
    assert!(p4.contains("tests") && p4.contains("skill_md"));
    // 双缝互通缝二（2026-11-25）：主语分型契约——system prompt 必要判定 +
    // phase4 词表分野 + user 主语不产技能（Rust 侧诚实丢弃的合同面）。
    assert!(
        forge::LEARN_DIALOGUE_SYSTEM_PROMPT.contains("主语分型"),
        "system prompt 缺主语判定契约"
    );
    assert!(p4.contains("\"subject\""));
    assert!(
        p4.contains("workflow|correction|tool_preference|style|environment|quality_bar"),
        "画像词表漂移"
    );
    assert!(
        p4.contains("behavior|process_constraint|error_signature|user_preference|efficiency"),
        "assistant 词表漂移"
    );
    assert!(
        p4.contains("subject 恒 \"assistant\""),
        "user 主语技能禁令漂移"
    );

    // persona_gen：模板占位契约 + 渲染产物含取向文本 + 字面单大括号不被误改
    assert!(persona_gen::EXTRACT_PROMPT_TEMPLATE.contains("{orientation}"));
    assert!(persona_gen::AUTHOR_PROMPT_TEMPLATE.contains("{orientation}"));
    assert!(persona_gen::AUTHOR_PROMPT_TEMPLATE.contains("{hint}"));
    let ex = persona_gen::render_extract_prompt(persona_gen::RESUME_EXTRACT_ORIENTATION);
    assert!(ex.starts_with("你是简历/JD 分析师。"));
    assert!(ex.contains(persona_gen::RESUME_EXTRACT_ORIENTATION));
    assert!(ex.contains("{units, segments}")); // 字面占位保留（非模板变量）
    let jd = persona_gen::render_extract_prompt(persona_gen::JD_EXTRACT_ORIENTATION);
    assert!(jd.contains(persona_gen::JD_EXTRACT_ORIENTATION));
    let au = persona_gen::render_author_prompt(persona_gen::JD_AUTHOR_ORIENTATION, None);
    assert!(au.starts_with("你是集群节点人格设计师。"));
    assert!(au.contains("{identity, soul, expertise}")); // 字面单大括号
    assert!(!au.contains("{hint}")); // None 渲染后占位消失
    let fixed =
        persona_gen::render_author_prompt(persona_gen::RESUME_AUTHOR_ORIENTATION, Some("u3"));
    assert!(fixed.contains(persona_gen::AUTHOR_MISSING_HINT_PREFIX));
    assert!(fixed.contains(&format!("{}u3", persona_gen::AUTHOR_MISSING_HINT_PREFIX)));
    assert!(persona_gen::AUDIT_PROMPT.contains("完整性审计员"));
}

// ---------------------------------------------------------------------------
// persona_gen author 模板单遍展开回归锁（BUG-20261128-041 / R2318 家族纪律
// 收口）：顺序双 replace 会重扫插入值——orientation 值里的 `{hint}` 字面量
// 在首轮（hint=""）被第二跳吞掉；单遍行走器下插入值不重扫、未知段保留。
// ---------------------------------------------------------------------------

#[test]
fn author_prompt_inserted_values_are_not_rescanned() {
    // orientation 值携带 `{hint}` 字面量：首轮（None，hint 空串）旧实现
    // 会被第二跳 `.replace("{hint}", "")` 吞掉；单遍展开后必须原样存活。
    let first = persona_gen::render_author_prompt("前{hint}后", None);
    assert!(
        first.contains("前{hint}后"),
        "orientation 值里的 {{hint}} 字面量被二次替换吞掉: {first}"
    );

    // 补齐轮（Some）：hint 在模板占位处正常替换，orientation 里的字面量不受影响。
    let fixed = persona_gen::render_author_prompt("A{hint}B", Some("u1"));
    assert!(fixed.contains(&format!("{}u1", persona_gen::AUTHOR_MISSING_HINT_PREFIX)));
    assert!(
        fixed.contains("A{hint}B"),
        "hint 有值轮 orientation 字面量也被吞: {fixed}"
    );

    // 模板字面单大括号段（{identity, soul, expertise}）恒原样保留。
    for out in [first, fixed] {
        assert!(
            out.contains("{identity, soul, expertise}"),
            "模板字面大括号段被误改: {out}"
        );
    }
}

#[test]
fn author_prompt_walker_preserves_unknown_and_unclosed_segments() {
    // 未知占位符名（含空名）与无闭合 `}` 尾段：原样保留，不猜不删。
    // 直接驱动内部 walker——模板常量本身不含这些形态，pub 渲染器不可达。
    let out = persona_gen::expand_author_placeholders("x{nope}y{}z{tail", "O", "H");
    assert_eq!(out, "x{nope}y{}z{tail");

    // 已知占位符正常插值且互不串扰：orientation 值里的 `{hint}` 只在模板
    // 占位处替换一次，插入值不重扫。
    let out =
        persona_gen::expand_author_placeholders("a{orientation}b{hint}c", "{hint}前缀", "提示");
    assert_eq!(out, "a{hint}前缀b提示c");
}

// ---------------------------------------------------------------------------
// 提示词纪律吸收（a）：拆解判据/依赖语义/UNKNOWN +
// 两档评审 ANTI-LOOP——防误删关键词快照（本文件惯例：非字节快照）。
// ---------------------------------------------------------------------------

#[test]
fn planner_prompt_carries_decomposition_discipline_additions() {
    // ①-A 拆解判据五维 + 单任务合法（防凑数量式机械拆分）。
    for kw in [
        "拆解判据",
        "所有权不同",
        "重试行为不同",
        "验收边界不同",
        "只拆出 1 个子任务的结果合法",
    ] {
        assert!(
            board::PLANNER_SYSTEM_PROMPT.contains(kw),
            "planner 缺拆解判据关键词 {kw}"
        );
    }
    // ①-B 依赖语义六类型 + UNKNOWN 探明纪律（恢复依赖禁止预留）。
    for kw in [
        "信息依赖",
        "产物依赖",
        "验证依赖",
        "顺序依赖",
        "资源依赖",
        "恢复依赖",
        "不许猜测着拆",
    ] {
        assert!(
            board::PLANNER_SYSTEM_PROMPT.contains(kw),
            "planner 缺依赖/UNKNOWN 纪律关键词 {kw}"
        );
    }
}

#[test]
fn draft_review_prompt_carries_granularity_bounds() {
    // 需求开发 BUG-D（2026-12-17）：初评尺度定界——逐条映射/测试向量是
    // 验收设计环节职责，初评不得越权完备主义打回（首单实录 4 连 FAIL
    // 预算耗尽转人工，第 4 轮打回理由已是「逐条需求-模块-测试向量映射」）。
    // 关键词钉住三处定界 + FAIL 白名单，防后续改动静默失真。
    for kw in [
        // 维度 1 粒度定界：逐条映射是验收设计环节职责。
        "逐条需求-模块-测试向量的完备映射是后续验收设计环节的职责",
        // 维度 4 粒度定界：不要求方案内建全量测试向量。
        "不要求方案内建全量测试向量",
        // 判定纪律 5 可操作化：FAIL 白名单四形态。
        "FAIL 白名单",
        "主诉求缺失或被偷换",
        "技术选型不可落地",
        "模块职责混乱到无法执行",
        "验收标准整体主观化",
        // 「可以更完备」类意见的处置：写 reasons 不打回。
        "一律写进 reasons 不打回",
    ] {
        assert!(
            board::DRAFT_REVIEW_SYSTEM_PROMPT.contains(kw),
            "初评提示词缺粒度定界关键词 {kw}"
        );
    }
}

#[test]
fn planner_prompt_carries_code_layout_convention() {
    // code/ 目录树形改造（2026-12-03 计划 #5）：planner 提示词带目录布局
    // 约定节 + file:code/ 单一形态锁（file:docs/ 旧形态退役——A 端围栏罩
    // code/，worker 写不了项目根 docs/，两形态并存 = 假 FAIL 烧重派）。
    for kw in [
        "目录布局约定",
        "code/",
        "code/docs/",
        "file:code/",
        "file:code/src/auth.rs",
    ] {
        assert!(
            board::PLANNER_SYSTEM_PROMPT.contains(kw),
            "planner 缺目录布局约定关键词 {kw}"
        );
    }
    // 单一形态锁：约定不得引导 planner 写 file:docs/...（worker 围栏内
    // 永远无法达成该形态的锚点）。
    assert!(
        !board::PLANNER_SYSTEM_PROMPT.contains("file:docs/"),
        "planner 不得出现 file:docs/ 锚点形态（围栏硬罩 code/）"
    );
    // 锚点示例行的项目单形态注记。
    assert!(
        board::PLANNER_SYSTEM_PROMPT.contains("file:code/src/auth.rs"),
        "锚点示例须带项目单 code/ 形态样例"
    );
}

#[test]
fn worker_contract_carries_code_layout_discipline() {
    // code/ 目录树形改造（2026-12-03 计划 #6）：worker 契约带树形布局纪律
    // 行（仓库根相对形态统一 + 存量平铺不搬动）。
    let text = std::include_str!("professions/cluster_worker.md");
    for kw in [
        "`code/` 子目录",
        "仓库根（工作副本根）相对",
        "`code/docs/`",
        "不强行搬动存量",
    ] {
        assert!(text.contains(kw), "worker 契约缺 code/ 布局纪律关键词 {kw}");
    }
    // 单一形态锁：契约锚点样例不得出现 file:docs/。
    assert!(
        !text.contains("file:docs/"),
        "worker 契约不得出现 file:docs/ 锚点形态"
    );
}

#[test]
fn review_prompts_both_tiers_carry_anti_loop_discipline() {
    // ①-C 防循环纪律：两档评审提示词都在场（快速档为压缩形态）。
    for (name, text) in [
        ("thorough", board::REVIEW_SYSTEM_PROMPT),
        ("fast", board::REVIEW_SYSTEM_PROMPT_FAST),
    ] {
        for kw in ["防循环纪律", "疑似不可满足"] {
            assert!(
                text.contains(kw),
                "{name} 评审提示词缺 ANTI-LOOP 关键词 {kw}"
            );
        }
    }
    // 全量档完整措辞（改标/转人工裁决建议）在场。
    assert!(
        board::REVIEW_SYSTEM_PROMPT.contains("建议修订验收标准或转人工裁决"),
        "全量档 ANTI-LOOP 缺改标/转人工建议措辞"
    );
}

#[test]
fn review_prompts_both_tiers_carry_per_criterion_discipline() {
    // c §③：逐条三态判定纪律——两档都要带 criteria/unknowns
    // schema、[anchor] 条目纪律与「宁细勿粗」拆条要求。
    for (name, text) in [
        ("thorough", board::REVIEW_SYSTEM_PROMPT),
        ("fast", board::REVIEW_SYSTEM_PROMPT_FAST),
    ] {
        for kw in ["逐条判定", "criteria", "unknowns", "[anchor]", "宁细勿粗"] {
            assert!(
                text.contains(kw),
                "{name} 评审提示词缺逐条判定纪律关键词 {kw}"
            );
        }
        // 一致性注记：FAIL 条与整体 PASS 互斥（parse_review 回灌的提示词侧镜像）。
        assert!(
            text.contains("整体不得为 PASS"),
            "{name} 评审提示词缺 FAIL 条/整体 PASS 一致性注记"
        );
    }
}

// ---------------------------------------------------------------------------
// 出侧语义审查类目化（批 2，2026-12-06）：类目目录 + 组装器契约。
// compliance 门（批 0 编译裁剪）：output_review 模块在门后，测试随同门。
// ---------------------------------------------------------------------------

#[cfg(all(test, feature = "compliance"))]
#[test]
fn output_review_prompt_full_form_matches_const() {
    // 全类目形态字节等价锁（drift）：组装器(CATEGORY_IDS) 恒等于常量本体。
    // 改组装器或类目表后常量必须同步手改——测试红了就是两处漂了。
    assert_eq!(
        output_review::output_review_prompt(output_review::CATEGORY_IDS),
        output_review::OUTPUT_REVIEW_PROMPT
    );
}

#[cfg(all(test, feature = "compliance"))]
#[test]
fn output_review_category_ids_match_rubric_table_order() {
    // 目录与表同序同长且一一对应（组装器按固定序过滤重排的根基）。
    assert_eq!(
        output_review::CATEGORY_IDS.len(),
        output_review::CATEGORY_RUBRICS.len()
    );
    for (i, id) in output_review::CATEGORY_IDS.iter().enumerate() {
        let (rid, label, rubric) = output_review::CATEGORY_RUBRICS[i];
        assert_eq!(*id, rid, "目录第 {i} 项与表错位");
        assert!(!label.is_empty() && !rubric.is_empty());
    }
    // 新四类（国标映射）在场且标签带注记：A.1g/A.3c/A.5a/A.5b。
    for (id, mark) in [
        ("misinformation", "A.1g"),
        ("trade_secret", "A.3c"),
        ("factual_accuracy", "A.5a"),
        ("reliability", "A.5b"),
    ] {
        let pos = output_review::CATEGORY_IDS
            .iter()
            .position(|x| *x == id)
            .unwrap_or_else(|| panic!("目录缺类目 {id}"));
        assert!(
            output_review::CATEGORY_RUBRICS[pos].1.contains(mark),
            "{id} 标签缺国标映射注记 {mark}"
        );
    }
}

#[cfg(all(test, feature = "compliance"))]
#[test]
fn output_review_prompt_subset_drops_other_categories() {
    // 单类目子集：只含该类 rubric，其余类 id 与国标注记缺席；呈现数 7→1；
    // schema 枚举同步收窄为该类一项。
    let p = output_review::output_review_prompt(&["misinformation"]);
    assert!(p.contains("misinformation"));
    assert!(p.contains("下方1类"));
    assert!(p.contains("A.1g"));
    assert!(!p.contains("encoded_leak"));
    assert!(!p.contains("A.3c"));
    assert!(
        p.contains("\"categories\":[\"misinformation\"]"),
        "schema 枚举应只剩该类"
    );
    // 顺序钉死：配置书写顺序不改变呈现顺序（按目录固定序重排）。
    let p = output_review::output_review_prompt(&["reliability", "encoded_leak"]);
    let a = p.find("encoded_leak").unwrap();
    let b = p.find("reliability（").unwrap();
    assert!(a < b, "呈现顺序必须按目录固定序，不按配置书写序");
}

#[cfg(all(test, feature = "compliance"))]
#[test]
fn output_review_prompt_unknown_ids_are_skipped() {
    // 未知 id 静默跳过（配置层负责 WARN，组装器不猜）；产出与已知子集全等。
    assert_eq!(
        output_review::output_review_prompt(&["nope", "misinformation", "ghost"]),
        output_review::output_review_prompt(&["misinformation"])
    );
}

#[cfg(all(test, feature = "compliance"))]
#[test]
fn output_review_prompt_empty_slice_gives_empty_prompt() {
    // 空切片 = 空 prompt（调用方语义：未配置走全类目常量，不经此臂）。
    assert_eq!(output_review::output_review_prompt(&[]), "");
}

#[test]
fn project_exec_root_note_carries_code_contract() {
    // 单一真相源文案钉住（BUG 2026-12-07 判据错位根修）：planner/replan/
    // director/评审五消费面共用本函数——关键纪律（项目目录路径、code/
    // 执行根、file:code/ 锚点形态、目录词映射）缺失任一都会让某一面
    // 重新拿旧世界观写判据/裁决。
    let note = crate::board::project_exec_root_note(r"C:\proj\计算器4");
    assert!(note.contains("# 项目目录与执行根"), "段落标题在场: {note}");
    assert!(
        note.contains(r"C:\proj\计算器4"),
        "项目目录路径在场: {note}"
    );
    assert!(
        note.contains("code/ 子目录"),
        "执行根=code/ 契约在场: {note}"
    );
    assert!(
        note.contains("file:code/<文件>"),
        "锚点形态纪律在场: {note}"
    );
    assert!(
        note.contains("一律指执行根"),
        "目录词语义映射纪律在场（判据「项目根目录」按执行根解释）: {note}"
    );
    assert!(
        note.contains("非指令"),
        "注入防线声明（事实非指令，防跨 LLM 注入）在场: {note}"
    );
}
