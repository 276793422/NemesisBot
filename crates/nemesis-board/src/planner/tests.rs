//! planner 纯逻辑测试（Swarm）：解析容错 / 校验规则 / 环检测 / 提示词。

use super::*;

// ---------------------------------------------------------------------------
// parse_plan： happy path + 容错
// ---------------------------------------------------------------------------

#[test]
fn parse_plan_happy_path() {
    let raw = r#"[
        {"title":"修编译错误","description":"先让 cargo build 过","required_role":"worker",
         "required_tags":["rust"],"acceptance_criteria":"cargo build 成功","depends_on":[]},
        {"title":"跑测试","description":"全量测试绿","required_role":"worker",
         "required_tags":[],"acceptance_criteria":"cargo test 全绿","depends_on":[0]}
    ]"#;
    let plan = parse_plan(raw).expect("合法拆解应通过");
    assert_eq!(plan.len(), 2);
    assert_eq!(plan[0].title, "修编译错误");
    assert_eq!(plan[1].depends_on, vec![0]);
    assert_eq!(plan[1].required_tags, Vec::<String>::new());
}

#[test]
fn parse_plan_tolerates_markdown_fence_and_prose() {
    let raw = "好的，以下是拆解：\n```json\n[{\"title\":\"任务A\",\"depends_on\":[]}]\n```\n以上。";
    let plan = parse_plan(raw).expect("围栏+杂散文字应被容忍");
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].title, "任务A");
}

// ---------------------------------------------------------------------------
// parse_plan_with_scope：双形态解析（对象主形态 + 裸数组兜底，批 2）
// ---------------------------------------------------------------------------

#[test]
fn scope_plan_object_shape_carries_expansions() {
    let raw = r#"{
        "subs": [
            {"title":"做计算器界面","description":"GUI 骨架","depends_on":[]},
            {"title":"写单元测试","description":"核心逻辑测试","depends_on":[0]}
        ],
        "scope_expansions": [
            {"feature":"主题商店","reason":"提升产品观感"}
        ]
    }"#;
    let plan = parse_plan_with_scope(raw).expect("对象形态应通过");
    assert_eq!(plan.subs.len(), 2);
    assert_eq!(plan.subs[1].depends_on, vec![0]);
    assert_eq!(plan.scope_expansions.len(), 1);
    assert_eq!(plan.scope_expansions[0].feature, "主题商店");
    assert_eq!(plan.scope_expansions[0].reason, "提升产品观感");
}

#[test]
fn scope_plan_bare_array_fallback_yields_empty_expansions() {
    let raw = "以下是计划：\n```json\n[{\"title\":\"任务A\",\"depends_on\":[]}]\n```";
    let plan = parse_plan_with_scope(raw).expect("裸数组兜底形态应通过");
    assert_eq!(plan.subs.len(), 1);
    assert!(
        plan.scope_expansions.is_empty(),
        "裸数组兜底 = 无扩展申报：{:?}",
        plan.scope_expansions
    );
}

#[test]
fn scope_plan_object_inside_prose_and_fence() {
    let raw =
        "拆解如下：\n```json\n{\"subs\":[{\"title\":\"A\"}],\"scope_expansions\":[]}\n```\n完毕。";
    let plan = parse_plan_with_scope(raw).expect("围栏+杂散文字包裹的对象应被容忍");
    assert_eq!(plan.subs.len(), 1);
    assert!(plan.scope_expansions.is_empty());
}

#[test]
fn scope_plan_malformed_object_is_error_with_repair_hint() {
    let err =
        parse_plan_with_scope(r#"{"subs": [{"title": "A",},]}"#).expect_err("坏 JSON 对象必须报错");
    assert!(
        err.message.contains("JSON 解析失败"),
        "回灌文本须可自纠: {err}"
    );
}

#[test]
fn scope_plan_object_with_empty_subs_is_error() {
    let err = parse_plan_with_scope(r#"{"subs": [], "scope_expansions": []}"#)
        .expect_err("空 subs 必须报错");
    assert!(
        err.message.contains("至少"),
        "校验语义与旧契约一致（subs 非空）: {err}"
    );
}

#[test]
fn scope_plan_legacy_parse_drops_expansions() {
    // 旧签名兼容：对象形态喂 parse_plan 只取 subs，申报丢弃不炸。
    let raw = r#"{"subs":[{"title":"A"}],"scope_expansions":[{"feature":"X"}]}"#;
    let subs = parse_plan(raw).expect("旧签名应照常解析对象形态");
    assert_eq!(subs.len(), 1);
}

#[test]
fn scope_expansion_reason_defaults_when_missing() {
    let raw = r#"{"subs":[{"title":"A"}],"scope_expansions":[{"feature":"只写 feature 的条目"}]}"#;
    let plan = parse_plan_with_scope(raw).expect("缺 reason 字段应 serde default 宽容");
    assert_eq!(plan.scope_expansions[0].reason, "");
}

/// （编写陷阱防线）拆解管线 sanity：AC 内的 ` # ` 注释锚点
/// 原样透传——planner 产出的 AC 文本逐字落 PlannedSubIssue，不剥离注释
/// （注释剥离是 anchor 解析层的职责，拆解层不做二次加工）。
#[test]
fn parse_plan_preserves_comment_anchor_ac_verbatim() {
    let raw = r#"[
        {"title":"跑测试","description":"全量绿","acceptance_criteria":"[CHECK] exec:cargo test # 跑全部用例\n[CHECK] re:^测试通过 # 汇报须含测试结论","depends_on":[]}
    ]"#;
    let plan = parse_plan(raw).expect("带注释锚点的拆解应通过");
    assert_eq!(plan.len(), 1);
    assert_eq!(
        plan[0].acceptance_criteria,
        "[CHECK] exec:cargo test # 跑全部用例\n[CHECK] re:^测试通过 # 汇报须含测试结论"
    );
    // 透传文本喂回锚点解析器 → pattern/命令只取 ` # ` 前段（端到端闭环）。
    let (anchors, _, rejected) = crate::parse_anchors(&plan[0].acceptance_criteria);
    assert_eq!(anchors.len(), 2, "{anchors:?}");
    assert!(rejected.is_empty());
    assert_eq!(anchors[0].target, "cargo test");
    assert_eq!(anchors[1].pattern.as_deref(), Some("^测试通过"));
}

#[test]
fn parse_plan_missing_array_is_error() {
    let err = parse_plan("我觉得这个任务不需要拆解。").expect_err("无 JSON 数组必须报错");
    assert!(
        err.message.contains("JSON 数组"),
        "回灌文本须指明问题: {err}"
    );
}

#[test]
fn parse_plan_broken_json_is_error() {
    let err = parse_plan(r#"[{"title":"A",}]"#).expect_err("坏 JSON 必须报错");
    assert!(
        err.message.contains("JSON 解析失败"),
        "回灌文本须可自纠: {err}"
    );
}

#[test]
fn parse_plan_empty_array_is_error() {
    let err = parse_plan("[]").expect_err("空拆解必须报错");
    assert!(err.message.contains("至少"), "回灌文本须说明要求: {err}");
}

#[test]
fn parse_plan_defaults_fill_optional_fields() {
    let plan = parse_plan(r#"[{"title":"只有标题"}]"#).expect("只有 title 应通过（serde 宽容）");
    assert_eq!(plan[0].description, "");
    assert_eq!(plan[0].required_role, "");
    assert!(plan[0].required_tags.is_empty());
    assert!(plan[0].depends_on.is_empty());
}

// ---------------------------------------------------------------------------
// parse_plan：校验规则
// ---------------------------------------------------------------------------

#[test]
fn parse_plan_rejects_over_limit() {
    let items: Vec<String> = (0..=MAX_SUBISSUES)
        .map(|i| format!(r#"{{"title":"任务{i}","depends_on":[]}}"#))
        .collect();
    let raw = format!("[{}]", items.join(","));
    let err = parse_plan(&raw).expect_err("超上限必须报错");
    assert!(err.message.contains("上限"), "回灌文本须说明上限: {err}");
}

#[test]
fn parse_plan_rejects_empty_title() {
    let err = parse_plan(r#"[{"title":"  "}]"#).expect_err("空标题必须报错");
    assert!(err.message.contains("title"), "回灌文本须指明字段: {err}");
}

#[test]
fn parse_plan_rejects_out_of_range_dep() {
    let err = parse_plan(r#"[{"title":"A","depends_on":[5]}]"#).expect_err("越界依赖必须报错");
    assert!(
        err.message.contains("序号 5"),
        "回灌文本须指明越界序号: {err}"
    );
}

#[test]
fn parse_plan_rejects_self_dependency() {
    let err = parse_plan(r#"[{"title":"A","depends_on":[0]}]"#).expect_err("自引用必须报错");
    assert!(
        err.message.contains("自引用"),
        "回灌文本须指明自引用: {err}"
    );
}

#[test]
fn parse_plan_rejects_cycle() {
    let raw = r#"[
        {"title":"A","depends_on":[1]},
        {"title":"B","depends_on":[0]}
    ]"#;
    let err = parse_plan(raw).expect_err("二环必须报错");
    assert!(err.message.contains("循环依赖"), "回灌文本须指明环: {err}");
    assert!(err.message.contains("0 -> 1 -> 0"), "环成员须可读: {err}");
}

#[test]
fn parse_plan_allows_diamond_dependencies() {
    // 菱形（A→B, A→C, B→D, C→D）不是环，必须放行。
    let raw = r#"[
        {"title":"A","depends_on":[]},
        {"title":"B","depends_on":[0]},
        {"title":"C","depends_on":[0]},
        {"title":"D","depends_on":[1,2]}
    ]"#;
    let plan = parse_plan(raw).expect("菱形依赖不是环");
    assert_eq!(plan.len(), 4);
}

// ---------------------------------------------------------------------------
// 变体对赌机械闸（刀3，2026-12-07）
// ---------------------------------------------------------------------------

/// 「计算器」轮直因形态：同一 PRD 拆 方案A/B/C 三单并行对赌 → 必拒，
/// 错误文案指明两条合法改法（选定唯一方案 / 拆需求澄清前置单）。
#[test]
fn parse_plan_rejects_variant_gambling() {
    let raw = r#"[
        {"title":"编写PRD文档（方案A：轻量版）","depends_on":[]},
        {"title":"编写PRD文档（方案B：企业版）","depends_on":[]},
        {"title":"编写PRD文档（方案C：标准版）","depends_on":[]}
    ]"#;
    let err = parse_plan(raw).expect_err("变体对赌拆解必须报错");
    assert!(
        err.message.contains("变体对赌"),
        "回灌文本须点名形态: {err}"
    );
    assert!(
        err.message.contains("需求澄清"),
        "回灌文本须指明改法: {err}"
    );
}

/// 词表直认形态（变体：/备选：）同样拒绝。
#[test]
fn parse_plan_rejects_variant_word_tails() {
    let raw = r#"[
        {"title":"实现登录模块变体：简版","depends_on":[]},
        {"title":"实现登录模块变体：完整版","depends_on":[]},
        {"title":"实现登录模块变体：企业版","depends_on":[]}
    ]"#;
    let err = parse_plan(raw).expect_err("变体词标对赌必须报错");
    assert!(
        err.message.contains("变体对赌"),
        "回灌文本须点名形态: {err}"
    );
}

/// 两张不构成簇（MIN_CLUSTER=3）：只有一对共享前缀不拦——宁漏勿滥。
#[test]
fn parse_plan_allows_two_member_variant_pair() {
    let raw = r#"[
        {"title":"编写方案A说明书","depends_on":[]},
        {"title":"编写方案B说明书","depends_on":[]}
    ]"#;
    parse_plan(raw).expect("仅两张同前缀不构成对赌簇");
}

/// 误伤负例（宁漏勿滥）：同前缀但尾段是测试类型正文（无变体记号）
/// ——「实现X的单元/集成/性能测试」是合法拆分，不得拦截。
#[test]
fn parse_plan_allows_test_suite_same_prefix() {
    let raw = r#"[
        {"title":"实现模块A的单元测试","depends_on":[]},
        {"title":"实现模块A的集成测试","depends_on":[]},
        {"title":"实现模块A的性能测试","depends_on":[]}
    ]"#;
    parse_plan(raw).expect("测试类型同前缀不是变体对赌");
}

/// 误伤负例（BUG-20261211-026 回归钉）：簇成员分叉早于种子对前缀时，
/// 尾段必须按**簇最小共享前缀**截取——按种子对前缀截会把分叉成员的正文
/// 中段误当尾段（假括号标记把 hits 从 1 推到 2 → 误拦三件正事）。
/// 修复后：真共享前缀=「优化缓存层的」（7 字），余段全是正文接续，零标记。
#[test]
fn parse_plan_allows_branching_cluster_misaligned_tails() {
    let raw = r#"[
        {"title":"优化缓存层：主键分片","depends_on":[]},
        {"title":"优化缓存层：范围分片","depends_on":[]},
        {"title":"优化缓存层的边界（性能口径）","depends_on":[]},
        {"title":"优化缓存层的验证（压测基线）","depends_on":[]}
    ]"#;
    parse_plan(raw).expect("分叉成员的正文中段不得被误当变体标记");
}

/// 宽和臂同样拒绝：变体对赌不可机械降级（对赌落库=需求决策被执行链
/// 接管），宁可 plan_failed 落人工。
#[test]
fn parse_plan_lenient_rejects_variant_gambling() {
    let raw = r#"[
        {"title":"编写PRD文档（方案A：轻量版）","depends_on":[]},
        {"title":"编写PRD文档（方案B：企业版）","depends_on":[]},
        {"title":"编写PRD文档（方案C：标准版）","depends_on":[]}
    ]"#;
    let err = parse_plan_lenient(raw).expect_err("宽和臂也不得放行变体对赌");
    assert!(err.message.contains("变体对赌"));
}

// ---------------------------------------------------------------------------
// 提示词构造
// ---------------------------------------------------------------------------

#[test]
fn planner_user_prompt_renders_sections() {
    let prompt = build_planner_user_prompt(
        "实现登录",
        "登录接口 + 前端表单",
        Some("null 用户名返回 400"),
        &[],
        None,
        None,
        None,
    );
    assert!(prompt.contains("# 父任务"));
    assert!(prompt.contains("标题：实现登录"));
    assert!(prompt.contains("登录接口 + 前端表单"));
    assert!(prompt.contains("null 用户名返回 400"));
    assert!(!prompt.contains("团队经验"), "空经验不得渲染该段");
    assert!(prompt.ends_with("只输出符合格式的 JSON 对象。"));
}

#[test]
fn planner_user_prompt_injects_team_experience() {
    let prompt = build_planner_user_prompt(
        "标题",
        "",
        None,
        &["cargo 镜像用 rsproxy".to_string()],
        None,
        None,
        None,
    );
    assert!(prompt.contains("（未提供）"), "空描述/验收须占位");
    assert!(prompt.contains("# 团队经验"));
    assert!(prompt.contains("- cargo 镜像用 rsproxy"));
}

#[test]
fn retry_prompt_carries_error_and_prev_output() {
    let err = parse_plan("不是 JSON").expect_err("构造错误");
    let prompt = build_retry_prompt("上一次的坏输出", &err);
    assert!(prompt.contains("无法通过校验"));
    assert!(prompt.contains("上一次的坏输出"));
    assert!(prompt.contains("JSON 数组"));
}

#[test]
fn retry_prompt_truncates_long_prev_output() {
    let err = PlanParseError {
        message: "e".to_string(),
    };
    let long = "x".repeat(5000);
    let prompt = build_retry_prompt(&long, &err);
    assert!(prompt.len() < long.len(), "超长原输出须截断");
    assert!(prompt.contains("已截断"));
}

/// 回归锁（真机实证）：裸字节切片 `&prev_output[..4000]` 在
/// 中文输出上第 4000 字节落在多字节字符内部 → panic → 整个规划 tokio
/// 任务无声死亡、看板零留痕（用户项目两次「建了不动」的根因）。截断
/// 必须走 rune 边界安全版。
#[test]
fn retry_prompt_truncates_long_cjk_output_at_char_boundary() {
    let long = "中".repeat(3000); // 9000 字节 > 4000，且字节 4000 恰在「中」内部
    let err = PlanParseError {
        message: "e".to_string(),
    };
    let prompt = build_retry_prompt(&long, &err); // 修复前此处 panic
    assert!(prompt.contains("（已截断）"));
    assert!(prompt.contains('中'));
    // 截断头部必须完整落在字符边界上（按 rune 边界回退，不得撕裂「中」）
    let idx = prompt.find("…（已截断）").expect("截断注记在 prompt 中");
    let _head = &prompt[..idx]; // 非边界则此处 panic
}

// ---------------------------------------------------------------------------
// system prompt 静态自检（提示词与解析器契约一致：改一处必须同步另一处）
// ---------------------------------------------------------------------------

#[test]
fn system_prompt_declares_the_schema_fields() {
    for field in [
        "title",
        "description",
        "required_role",
        "required_tags",
        "required_backend",
        "acceptance_criteria",
        "depends_on",
    ] {
        assert!(
            PLANNER_SYSTEM_PROMPT.contains(field),
            "system prompt 必须声明字段 {field}（与 PlannedSubIssue schema 同步）"
        );
    }
    assert!(
        PLANNER_SYSTEM_PROMPT.contains(&format!("不超过 {MAX_SUBISSUES} 个")),
        "system prompt 的数量上限声明须与 MAX_SUBISSUES 常量同步"
    );
}

/// 验收标准自主可达纪律（三道人工门禁根修）防误删快照：
/// planner prompt 必须携带「AC 每条须自主 agent 可达成并留证」硬约束 +
/// 三类禁止形态（人工签字/外部资源/长时实测）+ 等价证据改写指引。
/// 删段则拆解器再次发明自主链路永远无法闭环的门禁，验收阶段必然弹人工。
#[test]
fn system_prompt_declares_ac_autonomous_reachability() {
    for marker in ["自主可达", "人工签字", "等价证据", "待人工签核"] {
        assert!(
            PLANNER_SYSTEM_PROMPT.contains(marker),
            "system prompt 必须含验收标准自主可达纪律标记 {marker}"
        );
    }
}

/// 数量档与拆解形态防漂移快照（2026-12-08 用户拍板改回）：
/// prompt 数量档必须是 20（用户演示形态：深水瀑布计划，先需求拆解/PRD
/// 组装→评审→定稿→架构/UX，14-20 步），且不得再携带「仪式单禁令」类
/// 流程单收缩纪律——2026-12-07 刀3 曾把数量档砍到 12 并禁流程单独立成单，
/// 直接把 PRD 链从拆解里消灭（8 步扁平计划），用户当场否决。钉住双向：
/// 数量档 20 在场 + 仪式单收缩纪律不在场，将来无论往哪边改都要撞测试显式拍板。
#[test]
fn system_prompt_declares_variant_and_ritual_discipline() {
    assert!(
        PLANNER_SYSTEM_PROMPT.contains("子任务总数不超过 20 个"),
        "system prompt 数量档必须是 20（用户拍板的拆解形态）"
    );
    for marker in [
        "仪式单禁令",
        "删掉这张单，最终交付会不会少东西",
        "无仪式单：",
    ] {
        assert!(
            !PLANNER_SYSTEM_PROMPT.contains(marker),
            "system prompt 不得再携带仪式单收缩纪律标记 {marker}（2026-12-08 用户拍板改回深水瀑布拆解形态）"
        );
    }
}

/// 防误删快照：planner prompt 必须携带 `[CHECK]` 锚点指令段
/// （与 `crate::anchor::ANCHOR_PREFIX` 及 anchor 解析器同步演化——删段
/// 则 planner 不再产出锚点，双检退化回纯语义）。
#[test]
fn system_prompt_declares_check_anchor_instructions() {
    for marker in ["[CHECK]", "file:", "contains:", "re:", "相对路径"] {
        assert!(
            PLANNER_SYSTEM_PROMPT.contains(marker),
            "system prompt 必须含锚点指令标记 {marker}（与 anchor 模块同步）"
        );
    }
}

/// （exec 锚点激活）防误删快照：exec 锚点产出指令（对可运行
/// 时验证的子任务**应**产出，按交付物技术栈选命令）+ 命令纪律（只读/测试类，
/// 黑名单拒绝破坏性形态）+ 跨节点安全说明 + 环境依赖缺失诚实跳过语义；
/// 叠加输入/输出资源声明纪律（[READ]/[TOUCH] 与 depends_on 互相印证）。
/// 删段则 exec 产出激励与输入清单声明回归无提示词闸。
#[test]
fn system_prompt_declares_exec_gate_and_resource_declarations() {
    for marker in [
        "应优先为本形态选一条命令",
        "按交付物技术栈选",
        "只读/测试类",
        "黑名单",
        "跨节点安全",
        "诚实跳过（不计失败）",
        "[READ]",
        "输入/输出文件清单",
        "互相印证",
    ] {
        assert!(
            PLANNER_SYSTEM_PROMPT.contains(marker),
            "system prompt 必须含 exec 产出指令/资源声明标记 {marker}"
        );
    }
}

/// 拓扑纪律防误删快照（双端真机根修）：planner prompt
/// 必须声明「远端任务禁止 file: 锚点」——删掉这段 planner 会继续给远端
/// 子任务配 file: 锚点（硬闸会拦，但每次派发都炸成诚实错误，规划面劣化）。
/// （2026-12-02 三类归位改造后：条件收紧为「集群画像含远端节点」——
/// 单机/本地档部署按三类归位放心写 file:，集群档远端子任务仍禁 file:。）
#[test]
fn system_prompt_declares_anchor_topology_discipline() {
    for marker in ["拓扑纪律", "远端", "禁用 `file:` 锚点", "硬闸会拒绝派发"] {
        assert!(
            PLANNER_SYSTEM_PROMPT.contains(marker),
            "system prompt 必须含锚点拓扑纪律标记 {marker}（远端任务禁 file: 锚点）"
        );
    }
}

/// 三类归位编写纪律防误删快照（NB-6 锚点编写语义错位根修）：planner
/// prompt 必须携带「工件类→file: / 执行类→exec: / 声明类→re:」判定口诀
/// 与路径纪律（禁凭空造路径）——删掉这段 planner 回归「工件意图写 re:」
/// 的默认编写风格（worker 修文件而锚点查汇报，努力与闸门永不相交）。
#[test]
fn system_prompt_declares_anchor_authoring_discipline() {
    for marker in [
        "三类归位",
        "工件类 → file:",
        "执行类 → exec:",
        "声明类 → re:",
        "禁凭空造路径",
        "努力与验收永不相交",
    ] {
        assert!(
            PLANNER_SYSTEM_PROMPT.contains(marker),
            "system prompt 必须含锚点编写纪律标记 {marker}（三类归位口诀）"
        );
    }
}

/// re: 编写细则防误删快照（NB-11 融合单行 + 措辞赌博反面教材固化）：
/// 单意图单锚点 / 模式宽容（自然汇报可命中）/ 精确措辞须任务文本契约化 /
/// 单行匹配语义（跨行拆多锚点）——删掉这段融合正则与措辞赌博回归无闸。
#[test]
fn system_prompt_declares_re_authoring_rules() {
    for marker in [
        "一条锚点只表达",
        "禁止融合进一条正则",
        "自然汇报",
        "契约化该措辞",
        "正则不跨换行",
    ] {
        assert!(
            PLANNER_SYSTEM_PROMPT.contains(marker),
            "system prompt 必须含 re: 编写细则标记 {marker}（融合拆分/措辞契约）"
        );
    }
}

/// （件②）父单锚点下放纪律防误删快照：父任务 AC 含锚点时必须由子任务
/// 继承——删掉这段 planner 拆解会丢父任务锚点（父单收口评审锚点必败）。
#[test]
fn system_prompt_declares_anchor_downgrade_discipline() {
    for marker in ["父单锚点下放", "至少被一个子任务", "永远无法通过核验"] {
        assert!(
            PLANNER_SYSTEM_PROMPT.contains(marker),
            "system prompt 必须含父单锚点下放纪律标记 {marker}"
        );
    }
}

/// （编写陷阱防线）防误删快照：planner prompt 必须携带
/// ` # ` 注释语法与反例——删掉这段 planner 会继续把描述文本写进 re:
/// pattern（核验几乎必然失败 → 无谓重派，与 anchor 解析器的显式注释
/// 切分同步演化）。
#[test]
fn system_prompt_declares_anchor_comment_syntax() {
    for marker in [" # ", "反例", "只用前半段匹配"] {
        assert!(
            PLANNER_SYSTEM_PROMPT.contains(marker),
            "system prompt 必须含锚点注释语法标记 {marker}（与 anchor 模块同步）"
        );
    }
}

/// 编排者数量优先级防缩编快照（web-FPS 拆解三连跑偏固化）：
/// planner 默认数量档（3-7 为佳/宁少勿滥）不得压过父任务显式数量指定——
/// 真机实证：glm-5.3-flash 对硬性「恰好 8-10 单」的父单三次按默认档缩编
/// （subs=4/1/5），模型把系统默认当硬约束、冲突时取保守端。删掉优先级
/// 声明则缩编回归无提示词闸。
#[test]
fn system_prompt_declares_parent_count_precedence() {
    for marker in [
        "以父任务的指定为准",
        "不得自行缩编",
        "只适用于父任务未指定数量",
    ] {
        assert!(
            PLANNER_SYSTEM_PROMPT.contains(marker),
            "system prompt 必须含父任务数量优先级声明 {marker}（拆解缩编三连跑偏固化）"
        );
    }
}

/// 压测③/⑦（三设备）防误删快照：需求保真对照拆解（漏项/外卡
/// 双向闸）+ 拆解自检段（输出前逐项核对，锚点下放第 3 次强化）——删段则
/// 保真度回归无提示词闸（场景 A 漏 2 章/场景 B 7 张外卡的教训固化）。
#[test]
fn system_prompt_declares_requirement_fidelity_and_self_check() {
    for marker in [
        "需求保真",
        "清单之外的内容不得拆出子任务",
        "拆解自检",
        "漏项即拆解不合格",
        "外卡即拆解不合格",
    ] {
        assert!(
            PLANNER_SYSTEM_PROMPT.contains(marker),
            "system prompt 必须含需求保真/自检标记 {marker}（压测③⑦固化）"
        );
    }
}

/// 有效标准三原则（标准有效性闸批 2）：planner 必须声明宿主可行性边界
/// 与契约对齐原则（PRD 交付物形态与各单 [TOUCH] 契约一致、禁凑数清单
/// 文件树）——拆解期拦截臆造标准的提示面回归锁。
#[test]
fn system_prompt_declares_valid_criteria_principles() {
    for marker in [
        "有效标准三原则",
        "宿主可行性原则",
        "宿主执行环境事实",
        "等价证据",
        "环境缺口",
        "契约对齐原则",
        "[TOUCH]",
        "凑数",
    ] {
        assert!(
            PLANNER_SYSTEM_PROMPT.contains(marker),
            "system prompt 必须含有效标准三原则标记 {marker}（批 2 机器对账的提示面）"
        );
    }
}

/// 职能框架同步钉：完整形态 `planner_system_prompt()`（基础契约 +
/// 拆解方法论段）必须 (a) 在 schema 里声明 `required_profession` 字段，
/// (b) 值域清单逐 slug 覆盖 nemesis-prompts 内置目录 CATALOG——prompt 是
/// 字面文本（const 不能插值），目录增删时本测试红出来强制同步。
#[test]
fn planner_prompt_declares_profession_field_and_full_slug_catalog() {
    let p = super::super::planner_system_prompt();
    assert!(
        p.contains("required_profession"),
        "完整 planner prompt 必须声明 required_profession 字段"
    );
    assert!(
        p.contains("无职能需求填空串"),
        "required_profession 的空值语义必须声明"
    );
    for m in nemesis_prompts::professions::meta::CATALOG {
        assert!(
            p.contains(&format!("`{}`", m.slug)),
            "planner prompt 值域清单缺内置职能 `{}`（与 CATALOG 同步）",
            m.slug
        );
    }
    // 精确匹配纪律（无继承）必须传达到 planner。
    assert!(
        p.contains("精确匹配"),
        "职能匹配语义（精确匹配无继承）必须出现在 planner 方法论段"
    );
}

/// 两级拆解约束提示词钉（看板 requirement-dev 计划 §四.4）：全局拆解系统
/// 提示词必须明写单层拆解规则（与 requirement_dev::before_plan 机器闸构成
/// 双重防线——提示词层 + 机器层同守，防止规则被后续精简提示词误删）。
#[test]
fn planner_system_prompt_pins_single_layer_decomposition() {
    assert!(
        PLANNER_SYSTEM_PROMPT.contains("单层拆解")
            && PLANNER_SYSTEM_PROMPT.contains("子任务不再嵌套拆解"),
        "PLANNER_SYSTEM_PROMPT 必须保留规则 1「单层拆解：子任务不再嵌套拆解」"
    );
}

/// planner 提示词软预算钉（对齐 nemesis-prompts 对主 prompt
/// `SOFT_BUDGET_BYTES` 的测试先例）：完整形态必须低于预算——lens/变体规则
/// 等新增段落叠加把体量推过线时，本测试红出来强制治理（超限运行期只 WARN
/// 不截断；这里是防患闸门）。
#[test]
fn planner_prompt_under_soft_budget() {
    let p = super::super::planner_system_prompt();
    assert!(
        p.len() < nemesis_prompts::board::PLANNER_SOFT_BUDGET_BYTES,
        "planner 提示词 {} 字节超过软预算 {} 字节——提示词资产失控，检查新增长度",
        p.len(),
        nemesis_prompts::board::PLANNER_SOFT_BUDGET_BYTES
    );
}

/// R-10（goal）：集群画像注入——有画像时渲染专用段+约束语，无则不渲染。
#[test]
fn planner_user_prompt_renders_cluster_profile() {
    let profile = "- Alex [role=worker tags=python]\n- Bob [role=worker tags=node]";
    let prompt = build_planner_user_prompt("标题", "描述", None, &[], Some(profile), None, None);
    assert!(prompt.contains("# 可用执行节点"));
    assert!(prompt.contains("Alex"));
    assert!(prompt.contains("拆解必须"), "约束语必须出现");
}

#[test]
fn planner_user_prompt_no_profile_no_section() {
    let prompt = build_planner_user_prompt("标题", "描述", None, &[], None, None, None);
    assert!(!prompt.contains("可用执行节点"), "无画像不得渲染空段");
}

/// code/ 执行根事实段注入（判据错位死结根修）：Some = 项目单注入执行根
/// 坐标系（激活 PLANNER_SYSTEM_PROMPT code/ 段适用前提）。
#[test]
fn planner_user_prompt_injects_project_exec_root_note() {
    let ctx = nemesis_prompts::board::project_exec_root_note(r"C:\proj\计算器4");
    let prompt = build_planner_user_prompt("标题", "描述", None, &[], None, Some(&ctx), None);
    assert!(prompt.contains("# 项目目录与执行根"));
    assert!(prompt.contains(r"C:\proj\计算器4"), "项目目录路径必须在场");
    assert!(
        prompt.contains("file:code/"),
        "锚点形态纪律（统一 file:code/...）必须出现"
    );
    assert!(
        prompt.contains("一律指执行根"),
        "目录词语义映射纪律必须出现——判据「项目根目录」按执行根解释"
    );
}

/// None / 空串 = 零注入字节：prompt 与历史形态一致（非项目单保 prompt cache）。
#[test]
fn planner_user_prompt_no_project_context_zero_injection() {
    let baseline = build_planner_user_prompt("标题", "描述", None, &[], None, None, None);
    let empty = build_planner_user_prompt("标题", "描述", None, &[], None, Some("   "), None);
    assert_eq!(baseline, empty, "空串 project_context 不得产生任何字节");
    assert!(!baseline.contains("执行根"), "无注入不得出现执行根段");
}

/// R-9：[TOUCH] 行解析（去重/trim/非 TOUCH 行忽略）。
#[test]
fn test_parse_touch_paths() {
    let ac = "[TOUCH] client/game.js\n[TOUCH] server/server.py\n普通文字行\n[TOUCH] client/game.js";
    let paths = super::super::parse_touch_paths(ac);
    assert_eq!(paths, vec!["client/game.js", "server/server.py"]);
    assert!(super::super::parse_touch_paths("no touch here").is_empty());
}

// ---------------------------------------------------------------------------
// [READ] 输入声明解析 + 在场性核验（NB-43：输入基线缺失事故）
// ---------------------------------------------------------------------------

/// parse_read_paths 与 parse_touch_paths 同构：行首声明、去重、无声明返回空。
#[test]
fn test_parse_read_paths() {
    let ac = "[READ] docs/plan.md\n[READ] code/src/lib.rs\n普通文字行\n[READ] docs/plan.md";
    let paths = super::super::parse_read_paths(ac);
    assert_eq!(paths, vec!["docs/plan.md", "code/src/lib.rs"]);
    assert!(super::super::parse_read_paths("no read here").is_empty());
    assert!(
        super::super::parse_read_paths("[READ]   ").is_empty(),
        "裸声明行不算路径"
    );
}

/// 在场性核验：命中任一候选根=在场；全缺席/绝对路径/`..`/无根=缺席并带原因。
#[test]
fn test_missing_read_inputs() {
    let dir = std::env::temp_dir().join(format!(
        "nmb-planner-read-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("docs")).unwrap();
    std::fs::write(dir.join("docs/plan.md"), "# plan").unwrap();

    let ac = "[READ] docs/plan.md\n[READ] docs/absent.md\n[READ] ../escape.md\n[READ] C:/abs.md";
    let missing = super::super::missing_read_inputs(ac, &[dir.as_path()]);
    let names: Vec<&str> = missing.iter().map(|(p, _)| p.as_str()).collect();
    // plan.md 在场；absent.md 全根缺席；../ 与绝对路径形态非法计缺席
    assert_eq!(names, vec!["docs/absent.md", "../escape.md", "C:/abs.md"]);
    assert!(
        missing[0].1.contains("所有候选根均无此文件"),
        "缺席原因须可读: {:?}",
        missing[0]
    );
    assert!(
        missing[1].1.contains(".."),
        "`..` 形态原因须点明越界: {:?}",
        missing[1]
    );
    // C:/abs.md：Windows 判绝对路径形态非法；Linux 判相对路径全根缺席——两平台都缺席
    // （is_absolute 平台相关，原因文本不跨平台断言），names 集合一致才是契约。

    // 无候选根（调用方未提供项目目录）= 全缺席（fail-closed）
    let all = super::super::missing_read_inputs("[READ] docs/plan.md", &[]);
    assert_eq!(all.len(), 1);
    assert!(all[0].1.contains("无候选根可核"));

    std::fs::remove_dir_all(&dir).ok();
}

// ---------------------------------------------------------------------------
// 共享文件分析（看板项目档案 goal）：并行写同路径 → 回灌重试
// ---------------------------------------------------------------------------

/// 两个子任务 [TOUCH] 同一路径且无依赖边 → 校验失败，回灌文本点名双方与路径。
#[test]
fn shared_touch_without_dep_edge_is_rejected() {
    let raw = r#"[
        {"title":"改协议头","acceptance_criteria":"[TOUCH] common.h","depends_on":[]},
        {"title":"改实现","acceptance_criteria":"[TOUCH] common.h","depends_on":[]}
    ]"#;
    let err = parse_plan(raw).expect_err("并行写同文件必须拦下回灌");
    assert!(
        err.message.contains("共享文件冲突"),
        "回灌须指明冲突类型: {err}"
    );
    assert!(
        err.message.contains("common.h"),
        "回灌须点名冲突路径: {err}"
    );
    assert!(
        err.message.contains("第 0") && err.message.contains("第 1"),
        "回灌须点名双方序号: {err}"
    );
    assert!(
        err.message.contains("depends_on"),
        "回灌须给出修正方向: {err}"
    );
}

/// 同路径但有依赖边（串行链）→ 放行：后者基线已含前者合入。
#[test]
fn shared_touch_with_dep_edge_is_accepted() {
    let raw = r#"[
        {"title":"改协议头","acceptance_criteria":"[TOUCH] common.h","depends_on":[]},
        {"title":"改实现","acceptance_criteria":"[TOUCH] common.h","depends_on":[0]}
    ]"#;
    let plan = parse_plan(raw).expect("有依赖边的串行写同文件应放行");
    assert_eq!(plan.len(), 2);
}

/// 反向依赖边（后者 depend 前者）同样放行（串行即安全，方向无关）。
#[test]
fn shared_touch_reverse_dep_edge_is_accepted() {
    let raw = r#"[
        {"title":"A","acceptance_criteria":"[TOUCH] f.rs","depends_on":[1]},
        {"title":"B","acceptance_criteria":"[TOUCH] f.rs","depends_on":[]}
    ]"#;
    parse_plan(raw).expect("任一方向依赖边都应放行");
}

/// 不同路径互不干扰；同子任务内重复声明同一路径不误报。
#[test]
fn distinct_paths_and_intra_sub_dup_are_accepted() {
    let raw = r#"[
        {"title":"A","acceptance_criteria":"[TOUCH] a.rs\n[TOUCH] a.rs","depends_on":[]},
        {"title":"B","acceptance_criteria":"[TOUCH] b.rs","depends_on":[]}
    ]"#;
    parse_plan(raw).expect("不同路径/单内重复声明不应拦");
}

/// 多处冲突一次性全列（回灌自纠一轮修完，不挤牙膏）。
#[test]
fn multiple_shared_touch_violations_all_reported() {
    let raw = r#"[
        {"title":"A","acceptance_criteria":"[TOUCH] x.h\n[TOUCH] y.h","depends_on":[]},
        {"title":"B","acceptance_criteria":"[TOUCH] x.h","depends_on":[]},
        {"title":"C","acceptance_criteria":"[TOUCH] y.h","depends_on":[]}
    ]"#;
    let err = parse_plan(raw).expect_err("两组冲突必须全报");
    assert!(
        err.message.contains("x.h") && err.message.contains("y.h"),
        "两组冲突都须点名: {err}"
    );
    assert_eq!(
        err.message.matches("没有依赖边").count(),
        2,
        "冲突对数应全部列出: {err}"
    );
}

/// 三方同写一路径 → 列出全部无依赖边对（3 对）。
#[test]
fn three_way_shared_touch_reports_all_pairs() {
    let raw = r#"[
        {"title":"A","acceptance_criteria":"[TOUCH] z.h","depends_on":[]},
        {"title":"B","acceptance_criteria":"[TOUCH] z.h","depends_on":[]},
        {"title":"C","acceptance_criteria":"[TOUCH] z.h","depends_on":[]}
    ]"#;
    let err = parse_plan(raw).expect_err("三方同写必须拦下");
    assert_eq!(
        err.message.matches("没有依赖边").count(),
        3,
        "0-1/0-2/1-2 三对全列: {err}"
    );
}

/// 传递串行（链上穿插中间任务）放行：0 初稿 → 1 评审 → 2 定稿同写
/// prd.md，0-2 无直接边但传递可达（拓扑序强制先后）——planner 自然
/// 计划形态，直接边检查曾误杀（2026-12-09 NB-17 真机 18/18 误拒实证）。
#[test]
fn shared_touch_transitive_chain_is_accepted() {
    let raw = r#"[
        {"title":"PRD 初稿","acceptance_criteria":"[TOUCH] docs/prd.md","depends_on":[]},
        {"title":"可测性评审","acceptance_criteria":"评审通过后放行","depends_on":[0]},
        {"title":"整改定稿","acceptance_criteria":"[TOUCH] docs/prd.md","depends_on":[1]}
    ]"#;
    let plan = parse_plan(raw).expect("传递串行应放行（有依赖链=不并行）");
    assert_eq!(plan.len(), 3);
}

// ---------------------------------------------------------------------------
// BUG-20270102-010：[TOUCH] 路径比较键归一——分隔符/./前缀/尾斜杠恒归一，
// 大小写折叠仅 Windows（Linux 上 case 变体是真实不同文件）。
// ---------------------------------------------------------------------------

/// 分隔符变体（`\` vs `/`）归一后判交（两平台恒拦）：Windows 上反斜杠
/// 声明与正斜杠同文件；Linux 上反斜杠文件名是病态形态，归一取舍与
/// checkpoint path_key 家族一致。
#[test]
fn shared_touch_separator_variant_is_rejected() {
    let raw = r#"[
        {"title":"甲","acceptance_criteria":"[TOUCH] src\\common.h","depends_on":[]},
        {"title":"乙","acceptance_criteria":"[TOUCH] src/common.h","depends_on":[]}
    ]"#;
    let err = parse_plan(raw).expect_err("分隔符变体归一后必须判交");
    assert!(err.message.contains("共享文件冲突"), "{err}");
    assert!(
        err.message.contains("src/common.h"),
        "回灌须点名归一形态路径: {err}"
    );
}

/// `./` 前缀与尾斜杠变体归一后判交（两平台恒拦）。
#[test]
fn shared_touch_prefix_and_trailing_slash_variants_are_rejected() {
    let raw = r#"[
        {"title":"甲","acceptance_criteria":"[TOUCH] ./src/common.h","depends_on":[]},
        {"title":"乙","acceptance_criteria":"[TOUCH] src/common.h/","depends_on":[]}
    ]"#;
    let err = parse_plan(raw).expect_err("./前缀与尾斜杠变体归一后必须判交");
    assert!(
        err.message.contains("src/common.h"),
        "回灌须点名归一形态路径: {err}"
    );
}

/// 大小写变体（Windows-only 判交）：NTFS 大小写不敏感，`SRC/Common.h`
/// 与 `src/common.h` 同文件，精确等值假阴性 = R-9 旁路（对齐
/// BUG-20261226-008/009 判例）。
#[cfg(windows)]
#[test]
fn shared_touch_case_variant_is_rejected_on_windows() {
    let raw = r#"[
        {"title":"甲","acceptance_criteria":"[TOUCH] SRC/Common.h","depends_on":[]},
        {"title":"乙","acceptance_criteria":"[TOUCH] src/common.h","depends_on":[]}
    ]"#;
    let err = parse_plan(raw).expect_err("Windows 上大小写变体必须判交");
    assert!(err.message.contains("共享文件冲突"), "{err}");
}

/// 大小写变体（Linux 放行）：case-sensitive 文件系统上两声明是真实不同
/// 文件——折叠会制造假冲突延后风暴；平台分叉语义在此钉死。
#[cfg(not(windows))]
#[test]
fn shared_touch_case_variants_are_distinct_on_linux() {
    let raw = r#"[
        {"title":"甲","acceptance_criteria":"[TOUCH] SRC/Common.h","depends_on":[]},
        {"title":"乙","acceptance_criteria":"[TOUCH] src/common.h","depends_on":[]}
    ]"#;
    parse_plan(raw).expect("Linux 上 case 变体是不同文件，必须放行");
}

/// 单子单内重复声明按归一键去重（`common.h` 与 `COMMON.h` Windows 记 1
/// 条；Linux 记 2 条——语义与判交口径一致）。
#[test]
fn parse_touch_paths_dedups_by_normalized_key() {
    let ac = "[TOUCH] common.h\n[TOUCH] ./common.h\n[TOUCH] common.h/";
    let paths = parse_touch_paths(ac);
    assert_eq!(paths.len(), 1, "前缀/尾斜杠变体必须去重为一条: {paths:?}");
    assert_eq!(paths[0], "common.h");
    let ac_case = "[TOUCH] common.h\n[TOUCH] COMMON.H";
    let paths_case = parse_touch_paths(ac_case);
    if cfg!(windows) {
        assert_eq!(
            paths_case.len(),
            1,
            "Windows case 变体必须去重: {paths_case:?}"
        );
    } else {
        assert_eq!(
            paths_case.len(),
            2,
            "Linux case 变体是不同路径: {paths_case:?}"
        );
    }
}

/// 长链 + 分支汇合形态（真实 planner 输出形状）放行：main.rs 由 8 骨架
/// → 9 锁文件 → 10 核心 → 11 集成四段链串行（11 触 main.rs，8 也触），
/// 8-11 传递可达；另一路径组（a.md/b.md 各自独立）不干扰。
#[test]
fn shared_touch_long_chain_with_branches_is_accepted() {
    let raw = r#"[
        {"title":"骨架","acceptance_criteria":"[TOUCH] src/main.rs","depends_on":[]},
        {"title":"锁文件","acceptance_criteria":"锁定依赖版本","depends_on":[0]},
        {"title":"核心","acceptance_criteria":"实现计算","depends_on":[1]},
        {"title":"集成","acceptance_criteria":"[TOUCH] src/main.rs","depends_on":[2]},
        {"title":"文档A","acceptance_criteria":"[TOUCH] a.md","depends_on":[]},
        {"title":"文档B","acceptance_criteria":"[TOUCH] b.md","depends_on":[]}
    ]"#;
    parse_plan(raw).expect("0-3 传递串行应放行；独立路径组不受影响");
}

/// 混合形态：一对传递串行放行、另一对真并行仍拦——报错只点名无序对。
#[test]
fn mixed_transitive_and_parallel_only_reports_parallel_pair() {
    let raw = r#"[
        {"title":"初稿","acceptance_criteria":"[TOUCH] docs/p.md","depends_on":[]},
        {"title":"定稿","acceptance_criteria":"[TOUCH] docs/p.md","depends_on":[0]},
        {"title":"并行甲","acceptance_criteria":"[TOUCH] q.h","depends_on":[]},
        {"title":"并行乙","acceptance_criteria":"[TOUCH] q.h","depends_on":[]}
    ]"#;
    let err = parse_plan(raw).expect_err("q.h 真并行仍须拦下");
    assert!(
        !err.message.contains("docs/p.md"),
        "传递串行对不得误报: {err}"
    );
    assert!(
        err.message.contains("q.h") && err.message.contains("第 2 和第 3"),
        "只点名真并行对 2-3: {err}"
    );
}

/// prompt 同步声明共享文件纪律（规则 6）与锁文件/生成物独立成单。
#[test]
fn system_prompt_declares_shared_file_discipline() {
    let p = PLANNER_SYSTEM_PROMPT;
    assert!(p.contains("共享文件纪律"), "prompt 须含共享文件规则: ");
    assert!(p.contains("锁文件"), "prompt 须含锁文件独立成单: ");
}

// -----------------------------------------------------------------------
// required_profession（集群专业职能框架，三臂）
// -----------------------------------------------------------------------

use crate::planner::{parse_plan, parse_plan_lenient};

/// 臂 1（严格常规路径）：职能格式非法 → PlanParseError 回灌（不产计划）。
#[test]
fn profession_format_invalid_rejected_in_strict_parse() {
    // 缺冒号形态错（大写）。
    let raw = r#"[{"title":"子甲","required_profession":"Dev:CPP"}]"#;
    let err = parse_plan(raw).unwrap_err();
    assert!(err.message.contains("required_profession"), "{err}");
    assert!(err.message.contains("格式非法"), "{err}");
    // 非法字符（空格）。
    let err = parse_plan(r#"[{"title":"子甲","required_profession":"dev cpp"}]"#).unwrap_err();
    assert!(err.message.contains("格式非法"), "{err}");
    // 冒号双段非法。
    let err = parse_plan(r#"[{"title":"子甲","required_profession":"dev:cpp:win"}]"#).unwrap_err();
    assert!(err.message.contains("格式非法"), "{err}");
}

/// 臂 1 补充：合法 slug（含目录外合法形态）→ 保留派发（匹配端诚实找
/// 不到；明文不拦用户自定义职能）。
#[test]
fn profession_legal_but_unknown_slug_preserved() {
    let plan = parse_plan(r#"[{"title":"子甲","required_profession":"dev:cuda"}]"#).unwrap();
    assert_eq!(plan[0].required_profession, "dev:cuda");
    let plan = parse_plan(r#"[{"title":"子甲","required_profession":"dev:cpp"}]"#).unwrap();
    assert_eq!(plan[0].required_profession, "dev:cpp");
}

/// 臂 1 补充：缺字段 / 空串 / 空白 = 无职能需求（serde default 零迁移）。
#[test]
fn profession_absent_or_blank_means_none() {
    let plan = parse_plan(r#"[{"title":"子甲"}]"#).unwrap();
    assert_eq!(plan[0].required_profession, "");
    let plan = parse_plan(r#"[{"title":"子甲","required_profession":"  "}]"#).unwrap();
    assert_eq!(plan[0].required_profession, "  ");
}

/// 臂 2（末轮宽和）：格式非法 → 置空收进计划 + 降级明细返回；其余校验
/// 照常严校（title 空、依赖越界仍报错）。
#[test]
fn lenient_final_round_downgrades_invalid_profession() {
    let raw = r#"[
        {"title":"子甲","required_profession":"BAD SLUG"},
        {"title":"子乙","required_profession":"dev:cpp"},
        {"title":"子丙"}
    ]"#;
    let lp = parse_plan_lenient(raw).unwrap();
    assert_eq!(lp.plan.len(), 3);
    assert_eq!(lp.plan[0].required_profession, "", "非法职能置空");
    assert_eq!(lp.plan[1].required_profession, "dev:cpp", "合法项原样保留");
    assert_eq!(lp.plan[2].required_profession, "");
    assert_eq!(
        lp.downgraded,
        vec![(0, "BAD SLUG".to_string())],
        "降级明细 = (序号, 原始值)"
    );

    // 宽和臂不放宽其他校验。
    let err = parse_plan_lenient(r#"[{"title":"","required_profession":"BAD"}]"#).unwrap_err();
    assert!(err.message.contains("title 为空"), "{err}");
    let err = parse_plan_lenient(r#"[{"title":"子甲","depends_on":[5]}]"#).unwrap_err();
    assert!(err.message.contains("depends_on"), "{err}");
    // 宽和臂对整体非 JSON 的失败面与严格版一致。
    assert!(parse_plan_lenient("not json").is_err());
}

/// 严格可过的计划在宽和臂下零降级原样通过（宽和 = 严格超集，末轮直用
/// 宽和版对成功路径无差）。
#[test]
fn lenient_is_superset_of_strict() {
    let raw = r#"[
        {"title":"子甲","required_profession":"architecture","acceptance_criteria":"[CHECK] file:docs/prd.md exists:## 验收标准"},
        {"title":"子乙","required_profession":"dev","depends_on":[0]}
    ]"#;
    let strict = parse_plan(raw).unwrap();
    let lenient = parse_plan_lenient(raw).unwrap();
    assert_eq!(strict, lenient.plan);
    assert!(lenient.downgraded.is_empty());
}

// -----------------------------------------------------------------------
// [REVIEW] 评审单声明（BUG 2026-12-08 结论主语）
// -----------------------------------------------------------------------

/// 严格臂：非 test-\* 职能写 [REVIEW] → 回灌自纠（结论主语悬空 = 无消费
/// 方；BUG 2026-12-08 评审单分类校验）。
#[test]
fn review_marker_rejected_on_non_test_profession() {
    let raw = r#"[{"title":"子甲","required_profession":"product","acceptance_criteria":"[REVIEW] code/docs/prd.md"}]"#;
    let err = parse_plan(raw).unwrap_err();
    assert!(err.message.contains("[REVIEW]"), "{err}");
    assert!(err.message.contains("test-whitebox"), "{err}");
    // 空职能同样拒绝（无职能 = 非测试单）。
    let err = parse_plan(r#"[{"title":"子甲","acceptance_criteria":"[REVIEW] code/docs/prd.md"}]"#)
        .unwrap_err();
    assert!(err.message.contains("[REVIEW]"), "{err}");
}

/// 严格臂：test-\* 职能 + 合法 [REVIEW] 路径 → 通过且 AC 原样透传
///（行留在 AC 里给 worker/评审 LLM 看，分类靠 `is_review_ticket`）。
#[test]
fn review_marker_legal_on_test_profession_preserved() {
    let raw = r#"[{"title":"评审PRD可测性","required_profession":"test-whitebox","acceptance_criteria":"[REVIEW] code/docs/prd.md\n[TOUCH] code/docs/testability-review.md"}]"#;
    let plan = parse_plan(raw).unwrap();
    assert_eq!(
        plan[0].acceptance_criteria,
        "[REVIEW] code/docs/prd.md\n[TOUCH] code/docs/testability-review.md"
    );
    // 分类闭环：同样的字段喂 is_review_ticket 必须判评审单。
    assert!(crate::is_review_ticket(
        Some(&plan[0].required_profession),
        Some(&plan[0].acceptance_criteria)
    ));
}

/// 严格臂：test-\* 职能写 [REVIEW] 但缺路径 / 路径形态非法（绝对路径 /
/// `..` 越界）→ 回灌（与 file: 锚点同族安全契约）。
#[test]
fn review_marker_illegal_path_rejected_in_strict_parse() {
    // 缺路径。
    let err = parse_plan(
        r#"[{"title":"子甲","required_profession":"test-whitebox","acceptance_criteria":"[REVIEW]"}]"#,
    )
    .unwrap_err();
    assert!(err.message.contains("缺被评审文档路径"), "{err}");
    // 绝对路径。
    let err = parse_plan(
        r#"[{"title":"子甲","required_profession":"test-whitebox","acceptance_criteria":"[REVIEW] C:\\evil\\prd.md"}]"#,
    )
    .unwrap_err();
    assert!(err.message.contains("[REVIEW] 行路径非法"), "{err}");
    // `..` 越界。
    let err = parse_plan(
        r#"[{"title":"子甲","required_profession":"test-whitebox","acceptance_criteria":"[REVIEW] ../outside/prd.md"}]"#,
    )
    .unwrap_err();
    assert!(err.message.contains("[REVIEW] 行路径非法"), "{err}");
}

/// 没写 [REVIEW] 的单（测试单 / 普通单）零摩擦——校验臂只对声明行负责。
#[test]
fn review_marker_absent_means_no_extra_check() {
    parse_plan(
        r#"[{"title":"白盒测试","required_profession":"test-whitebox","acceptance_criteria":"[TOUCH] code/docs/coverage.md"}]"#,
    )
    .unwrap();
    parse_plan(r#"[{"title":"普通单","acceptance_criteria":"改完自测"}]"#).unwrap();
}

/// 宽和臂：[REVIEW] 形态非法只 warn 放行、**保留原行**（绝不摘除——摘了
/// 会把评审单翻回测试单，FAIL 结论落进收口数据面 = 本 BUG 的错位本身）；
/// 不记 downgrades（该台账是 required_profession 专属）。
#[test]
fn lenient_arm_preserves_illegal_review_marker() {
    let raw = r#"[{"title":"子甲","required_profession":"product","acceptance_criteria":"[REVIEW] code/docs/prd.md"}]"#;
    let lp = parse_plan_lenient(raw).unwrap();
    assert_eq!(
        lp.plan[0].acceptance_criteria, "[REVIEW] code/docs/prd.md",
        "原行保留不摘除"
    );
    assert!(lp.downgraded.is_empty());
}

// -----------------------------------------------------------------------
// required_capabilities（16，环境能力硬闸）
// -----------------------------------------------------------------------

/// 严格臂：能力词形态非法（含空格/空串/超 64 字符）→ PlanParseError 回灌。
#[test]
fn capabilities_format_invalid_rejected_in_strict_parse() {
    // 含空格（节点宣告的 capabilities 都是单段词，含空格永不命中）。
    let err =
        parse_plan(r#"[{"title":"子甲","required_capabilities":["chrome browser"]}]"#).unwrap_err();
    assert!(err.message.contains("required_capabilities"), "{err}");
    // 空串项。
    let err = parse_plan(r#"[{"title":"子甲","required_capabilities":[""]}]"#).unwrap_err();
    assert!(err.message.contains("required_capabilities"), "{err}");
    // 超 64 字符。
    let long = "x".repeat(65);
    let raw = format!(r#"[{{"title":"子甲","required_capabilities":["{long}"]}}]"#);
    let err = parse_plan(&raw).unwrap_err();
    assert!(err.message.contains("required_capabilities"), "{err}");
}

/// 缺字段 / 空数组 / 合法短词 = 零摩擦（serde default；合法词原样保留）。
#[test]
fn capabilities_absent_or_empty_means_none() {
    let plan = parse_plan(r#"[{"title":"子甲"}]"#).unwrap();
    assert!(plan[0].required_capabilities.is_empty());
    let plan = parse_plan(r#"[{"title":"子甲","required_capabilities":[]}]"#).unwrap();
    assert!(plan[0].required_capabilities.is_empty());
    let plan =
        parse_plan(r#"[{"title":"子甲","required_capabilities":["chrome","docker"]}]"#).unwrap();
    assert_eq!(plan[0].required_capabilities, vec!["chrome", "docker"]);
}

/// 宽和臂：非法项剔除、合法项保留；不记 downgrades（该台账是
/// required_profession 专属）；其余校验照常严校。
#[test]
fn lenient_final_round_drops_invalid_capabilities() {
    let raw = r#"[
        {"title":"子甲","required_capabilities":["chrome","bad word","","docker","LONGWORD_PLACEHOLDER"]},
        {"title":"子乙","required_capabilities":["rust"]}
    ]"#;
    let raw = raw.replace("LONGWORD_PLACEHOLDER", &"x".repeat(65));
    let lp = parse_plan_lenient(&raw).unwrap();
    assert_eq!(
        lp.plan[0].required_capabilities,
        vec!["chrome", "docker"],
        "非法项剔除（空/含空白/超长），合法项保留"
    );
    assert_eq!(lp.plan[1].required_capabilities, vec!["rust"]);
    assert!(lp.downgraded.is_empty(), "能力词不进职能降级台账");
}

/// 提示词同步钉：完整 planner prompt 必须声明 `required_capabilities`
/// 字段（schema）+ 硬条件语义 + 词表纪律（拆解纪律第 9 条）；user 段集群
/// 画像约束行带 caps 词表来源。缺任一段，拆解端就不知道这个词表的存在。
#[test]
fn planner_prompt_declares_required_capabilities_contract() {
    let p = super::super::planner_system_prompt();
    assert!(p.contains("required_capabilities"), "schema 必须声明字段");
    assert!(
        p.contains("环境能力硬闸"),
        "拆解纪律必须声明硬条件语义（无节点具备=无法派发）"
    );
    assert!(p.contains("caps="), "词表纪律必须指向集群画像 caps= 词源");
    assert!(
        p.contains("改按第 8 条拆「装配环境」前置子任务"),
        "普遍缺能力时必须走装配前置子单路径（第 8 条联动）"
    );
    let user = crate::planner::build_planner_user_prompt(
        "标题",
        "描述",
        None,
        &[],
        Some("节点甲 role=worker tags=rust caps=chrome,docker"),
        None,
        None,
    );
    assert!(
        user.contains("required_capabilities 只能从上述节点 caps="),
        "user 段约束必须声明能力词表来源"
    );
}

// -----------------------------------------------------------------------
// required_backend（运行时后端硬闸）
// -----------------------------------------------------------------------

/// 严格臂：值域外（docker/podman/空格形态等）→ PlanParseError 回灌（模型
/// 下轮自纠）；大小写不敏感是设计语义——"VM" 归一为合法值；修复6 归一
/// 兜底——"process" 与空串同义（全节点皆可进程执行，process 闸无信息量），
/// 归一为空串放行、不拒绝（老输出/手填容错）。
#[test]
fn backend_invalid_value_rejected_and_normalized_in_strict_parse() {
    // 值域外 → 回灌。
    let err = parse_plan(r#"[{"title":"子甲","required_backend":"docker"}]"#).unwrap_err();
    assert!(err.message.contains("required_backend"), "{err}");
    assert!(err.message.contains("process"), "{err}");
    // 大小写 + 前后空白归一（就地写回归一值）。
    let plan = parse_plan(r#"[{"title":"子甲","required_backend":"VM"}]"#).unwrap();
    assert_eq!(plan[0].required_backend, "vm");
    // 修复6：process → 空串（归一不拒绝；与「无后端需求」同义）。
    let plan = parse_plan(r#"[{"title":"子甲","required_backend":"  Process  "}]"#).unwrap();
    assert_eq!(plan[0].required_backend, "", "process 必须归一为空串");
    let plan = parse_plan(r#"[{"title":"子甲","required_backend":"process"}]"#).unwrap();
    assert_eq!(plan[0].required_backend, "", "process 必须归一为空串");
}

/// 缺字段 / 空串 / 空白 = 无后端需求（serde default 零迁移；闸不过）。
#[test]
fn backend_absent_or_blank_means_none() {
    let plan = parse_plan(r#"[{"title":"子甲"}]"#).unwrap();
    assert_eq!(plan[0].required_backend, "");
    let plan = parse_plan(r#"[{"title":"子甲","required_backend":""}]"#).unwrap();
    assert_eq!(plan[0].required_backend, "");
    let plan = parse_plan(r#"[{"title":"子甲","required_backend":"   "}]"#).unwrap();
    assert_eq!(plan[0].required_backend, "   ", "空白不归一（无需求语义）");
}

/// 宽和臂：合法值归一保留；非法值置空 + **不进** required_profession 专属
/// 降级台账（照能力词「剔除非法」先例）；其余校验照常严校。
#[test]
fn lenient_final_round_clears_invalid_backend_without_downgrade_entry() {
    let raw = r#"[
        {"title":"子甲","required_backend":"lxc"},
        {"title":"子乙","required_backend":"VM"},
        {"title":"子丙","required_backend":"process"},
        {"title":"子丁"}
    ]"#;
    let lp = parse_plan_lenient(raw).unwrap();
    assert_eq!(lp.plan[0].required_backend, "", "非法后端置空");
    assert_eq!(lp.plan[1].required_backend, "vm", "合法项归一保留");
    assert_eq!(lp.plan[2].required_backend, "", "修复6：process 归一为空串");
    assert_eq!(lp.plan[3].required_backend, "");
    assert!(lp.downgraded.is_empty(), "backend 不进职能降级台账");
    // 宽和臂对整体非 JSON 的失败面与严格版一致。
    assert!(parse_plan_lenient("not json").is_err());
}

/// 提示词同步钉：planner prompt 必须声明 `required_backend` 字段 + 值域
/// 语义 + 拆解纪律条款（何时标 vm：浏览器/GUI/隔离环境需求）。
#[test]
fn planner_prompt_declares_required_backend_contract() {
    let p = super::super::planner_system_prompt();
    assert!(p.contains("required_backend"), "schema 必须声明字段");
    assert!(
        p.contains("process") && p.contains("vm"),
        "拆解纪律必须声明值域 process|vm"
    );
    assert!(p.contains("运行时后端"), "拆解纪律必须含运行时后端硬闸条款");
}

// ---------------------------------------------------------------------------
// /（profession-capability-evolution）：方法论段落内容钉
// ---------------------------------------------------------------------------

/// dev 子单禁令→锚点翻译规则必须出现在完整 planner prompt（方法论段）。
/// 同一禁令在开发前置必读、拆解锚点、评审分镜三处同源生效——拆解侧缺文
/// 本条规则，翻译链就断在第一环。
#[test]
fn system_prompt_declares_dev_ban_anchor_translation() {
    let p = super::super::planner_system_prompt();
    // 规则 7 三要素：读哪（架构工件禁令节）、译成什么（引用编号的
    // [CHECK] re: 锚点）、缺席语义（跳过不造空锚点）。
    assert!(p.contains("禁令与约束清单"), "缺「禁令与约束清单」出处声明");
    assert!(
        p.contains("翻译为该子单 acceptance_criteria 里的锚点行"),
        "缺禁令→锚点翻译规则"
    );
    assert!(
        p.contains("引用禁令编号"),
        "锚点必须引用禁令编号（评审分镜核对的抓手）"
    );
    assert!(
        p.contains("禁令清单缺席时跳过"),
        "禁令清单缺席语义必须是跳过（不造空锚点）"
    );
}

/// 多变体规则（分歧轴三分 + 分歧声明 + 定稿单裁决工件）必须出现在
/// 完整 planner prompt——变体拆解形态是方法论段的编排规则，不在基础
/// 契约里（基础契约只管 JSON schema）。
#[test]
fn system_prompt_declares_variant_and_finalize_rules() {
    let p = super::super::planner_system_prompt();
    // 三条分歧轴（定向不采样——少任何一条，变体退化为随机文档）。
    for axis in ["最保守解读", "字面最大化解读", "重新框定"] {
        assert!(p.contains(axis), "变体分歧轴缺「{axis}」");
    }
    // 分歧声明节（变体的自我声明——没有它讨论无从聚焦）。
    assert!(p.contains("分歧声明"), "变体头部强制分歧声明节未声明");
    // 定稿单裁决工件：「需求评审记录」节 + 胜者定稿路径。
    assert!(
        p.contains("需求评审记录"),
        "定稿单「需求评审记录」工件未声明"
    );
    assert!(p.contains("docs/prd.md"), "胜者定稿路径 docs/prd.md 未声明");
    // 需求模糊触发条件（何时拆变体——不拆变体的判据也要传达）。
    assert!(p.contains("需求模糊"), "变体触发条件（需求模糊判定）未声明");
}

// ---------------------------------------------------------------------------
// 里程碑单标记（触点体系 P3）：milestone 字段解析 + 至多一个校验。
// ---------------------------------------------------------------------------

/// milestone 缺省 false（serde default）——旧形态拆解输出零迁移。
#[test]
fn milestone_defaults_false() {
    let raw = r#"[{"title":"子任务","depends_on":[]}]"#;
    let plan = super::parse_plan(raw).unwrap();
    assert_eq!(plan.len(), 1);
    assert!(!plan[0].milestone);
}

/// 恰一个 milestone = 合法，字段保真。
#[test]
fn milestone_single_is_legal() {
    let raw = r#"[
      {"title":"可运行原型","acceptance_criteria":"[CHECK] re:构建通过","milestone":true,"depends_on":[]},
      {"title":"迭代打磨","depends_on":[0]}
    ]"#;
    let plan = super::parse_plan(raw).unwrap();
    assert!(plan[0].milestone);
    assert!(!plan[1].milestone);
}

/// 多个 milestone = 严格臂报错回灌（错误信息可自纠：指出数量与期望）。
#[test]
fn milestone_multiple_strict_errors() {
    let raw = r#"[
      {"title":"a","milestone":true,"depends_on":[]},
      {"title":"b","milestone":true,"depends_on":[]},
      {"title":"c","depends_on":[]}
    ]"#;
    let err = super::parse_plan(raw).unwrap_err();
    assert!(err.message.contains("milestone"), "{}", err.message);
    assert!(err.message.contains('2'), "{}", err.message);
    assert!(err.message.contains("重新输出"), "{}", err.message);
}

/// 末轮宽和臂：保留首个 milestone，其余清零（不报错、计划照常落地）。
#[test]
fn milestone_multiple_lenient_keeps_first() {
    let raw = r#"[
      {"title":"a","milestone":true,"depends_on":[]},
      {"title":"b","milestone":true,"depends_on":[]},
      {"title":"c","milestone":true,"depends_on":[]}
    ]"#;
    let lp = super::parse_plan_lenient(raw).unwrap();
    assert!(lp.plan[0].milestone);
    assert!(!lp.plan[1].milestone);
    assert!(!lp.plan[2].milestone);
    // 里程碑降级不进 downgrades 台账（该台账语义是 required_profession 专属）。
    assert!(lp.downgraded.is_empty());
}

/// planner 系统提示词声明 milestone 字段语义（schema + 纪律 14 +
/// 自检 4；漏一条 = 提示词与解析器漂移）。
#[test]
fn system_prompt_declares_milestone_field() {
    let p = super::super::planner_system_prompt();
    assert!(p.contains("\"milestone\": false"), "schema 字段未声明");
    assert!(p.contains("里程碑单（体验型任务专用）"), "纪律 14 未声明");
    assert!(p.contains("## 📐 规格"), "体验型判据（规格小节）未声明");
    assert!(p.contains("标了 milestone:true"), "自检 4 未声明");
}

/// 可实现性纪律防漂移快照（2026-12-08 二次考证改回在场）：拆解纪律 15
/// （冻结 × 能力反模式）与自检 5 是 2026-12-04 e6c380d79 提交的老纪律，
/// 12-07 19:26 深水瀑布拆解时代即在场且未挡瀑布——「改回去」以瀑布时代
/// 状态为准，15/自检5 必须在场；刀3 新增的仪式单禁令 16/17 与自检 6/7
/// 仍保持撤出（另测钉住）。机械粗筛（feasibility_scan，⚡自查提示非拦截）
/// 照常在场。钉住在场，将来重撤要撞测试显式拍板。
#[test]
fn system_prompt_declares_feasibility_discipline() {
    let p = super::super::planner_system_prompt();
    for marker in [
        "可实现性纪律（冻结 × 能力反模式",
        "没有任何子任务同时携带冻结依赖类约束与能力开放类验收",
    ] {
        assert!(
            p.contains(marker),
            "system prompt 必须携带可实现性纪律标记 {marker}（瀑布时代在场纪律，2026-12-08 二次考证恢复）"
        );
    }
}

/// 深水瀑布拆解纪律防漂移快照（2026-12-08 用户拍板明文规定）：一句话
/// 新产品单必须按纪律 16 瀑布结构拆（需求拆解→组装 PRD→可测性评审→
/// 定稿→架构+UI 并行→实现链→白盒→黑盒），自检 6 同步在场。触发词与
/// 豁免条款一并钉住；标题差异化要求防变体对赌闸误伤。
#[test]
fn system_prompt_declares_waterfall_structure() {
    let p = super::super::planner_system_prompt();
    for marker in [
        "16. 深水瀑布拆解（一句话新产品单的固定结构）",
        "组装 PRD",
        "PRD 可测性评审",
        "PRD 整改定稿",
        "白盒测试",
        "黑盒验收",
        "6. 深水瀑布：",
        "标题彼此差异化",
    ] {
        assert!(
            p.contains(marker),
            "system prompt 必须携带深水瀑布纪律标记 {marker}（2026-12-08 用户拍板明文规定瀑布拆解结构）"
        );
    }
}

/// 机械粗筛：NB-12 形态命中——description 冻结约束 × AC 能力开放验收
/// 交叉命中，两侧词都上报（提示素材完整）。
#[test]
fn feasibility_scan_cross_hit_nb12_shape() {
    let text = "实现控件自动化测试支持。\n禁改 Cargo.toml 与 Cargo.lock，构建必须 --locked。\
                验收：[CHECK] re:UIA InvokePattern 可驱动";
    let (frozen, capability) = feasibility_cross_scan(text);
    assert!(
        frozen.contains(&"--locked") || frozen.contains(&"禁改"),
        "冻结侧须命中，实际 {frozen:?}"
    );
    assert!(
        capability.iter().any(|t| t.contains("UIA")),
        "能力侧须命中 UIA，实际 {capability:?}"
    );
}

/// 机械粗筛：单侧命中不交叉——只有冻结词或只有能力词都返回空对侧
/// （交叉判定 = 双侧同时命中，防单词误报落评论）。
#[test]
fn feasibility_scan_single_side_no_cross() {
    let (frozen, capability) = feasibility_cross_scan("禁改 src/config.rs，其余自由发挥");
    assert!(!frozen.is_empty());
    assert!(
        capability.is_empty(),
        "无能力词=不交叉，实际 {capability:?}"
    );

    let (frozen, capability) = feasibility_cross_scan("引入依赖 serde_yaml 解析配置");
    assert!(frozen.is_empty(), "无冻结词=不交叉，实际 {frozen:?}");
    assert!(!capability.is_empty());
}

/// 机械粗筛：干净文本双空；小写子串不命中缩写词（大小写敏感降噪）；
/// 「事件驱动/数据驱动」不命中（驱动用多字形态控制噪音）。
#[test]
fn feasibility_scan_clean_and_noise() {
    let (frozen, capability) = feasibility_cross_scan("重构登录流程，补充单元测试");
    assert!(frozen.is_empty() && capability.is_empty(), "干净文本须双空");

    let (_, capability) = feasibility_cross_scan("先 commit 再跑 command，输出打到 com 端口日志");
    assert!(
        capability.is_empty(),
        "小写子串不得命中缩写词表，实际 {capability:?}"
    );

    let (frozen, capability) = feasibility_cross_scan("事件驱动的数据流改造，性能达标");
    assert!(
        frozen.is_empty() && capability.is_empty(),
        "「事件驱动/数据驱动」不得命中驱动多字词，实际 frozen={frozen:?} capability={capability:?}"
    );
}

/// 提示文案：两侧命中词都进文案（人工/后续轮次可见矛盾原词）。
#[test]
fn feasibility_hint_comment_carries_hit_terms() {
    let hint = feasibility_hint_comment(&["禁改", "--locked"], &["UIA", "FFI"]);
    assert!(hint.contains("禁改") && hint.contains("--locked"));
    assert!(hint.contains("UIA") && hint.contains("FFI"));
    assert!(hint.contains("前置子单"), "文案须带自查出口指引");
    assert!(hint.contains("不拦截派发"), "文案须声明提示非闸语义");
}
