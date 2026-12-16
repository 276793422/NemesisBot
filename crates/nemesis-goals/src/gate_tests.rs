//! gate 纯逻辑测试（状态机/预算/解析/注入消息/文件保护）。

use crate::gate::{
    budget_block_reason, build_eval_prompt, build_round_message, fence_denial, parse_verdict,
    should_eval_on_outbound, should_record_tool_event, strip_think_blocks, transition_allowed,
    ToolCallMaterial,
};
use crate::state::{EvalVerdict, GoalCreatedBy, GoalEntry, GoalStatus};

fn entry(status: GoalStatus, max_rounds: u64, rounds_used: u64) -> GoalEntry {
    let mut e = GoalEntry::new(
        "G1".to_string(),
        "agent:main:session:s1".to_string(),
        GoalCreatedBy::Human,
        Some(max_rounds),
        None,
        1_000,
    );
    e.status = status;
    e.rounds_used = rounds_used;
    e
}

#[test]
fn eval_trigger_filter() {
    // 带会话键的终局回复 = 触发
    assert!(should_eval_on_outbound(
        Some("agent:main:session:s1"),
        false,
        None
    ));
    // 回执卡 / 瞬态帧 / 无会话键 / 空会话键 = 不触发
    assert!(!should_eval_on_outbound(
        Some("agent:main:session:s1"),
        true,
        None
    ));
    assert!(!should_eval_on_outbound(
        Some("agent:main:session:s1"),
        false,
        Some(false)
    ));
    assert!(!should_eval_on_outbound(None, false, None));
    assert!(!should_eval_on_outbound(Some(""), false, None));
}

#[test]
fn transition_matrix() {
    use GoalStatus::*;
    // 合法：人面 enable/disable + 引擎停车 + 评估闸判定
    assert!(transition_allowed(Active, Paused));
    assert!(transition_allowed(Active, Blocked));
    assert!(transition_allowed(Active, Done));
    assert!(transition_allowed(Paused, Active));
    assert!(transition_allowed(Blocked, Active));
    // 非法：done 终态不转出；paused/blocked 不直达 done；同态；乱转
    assert!(!transition_allowed(Done, Active));
    assert!(!transition_allowed(Done, Paused));
    assert!(!transition_allowed(Paused, Done));
    assert!(!transition_allowed(Blocked, Done));
    assert!(!transition_allowed(Paused, Blocked));
    assert!(!transition_allowed(Active, Active));
    assert!(!transition_allowed(Done, Done));
}

#[test]
fn budget_exhaustion_and_unlimited() {
    // 未耗尽
    assert!(budget_block_reason(&entry(GoalStatus::Active, 256, 100)).is_none());
    // 耗尽（rounds_used >= max_rounds）
    let (code, msg) = budget_block_reason(&entry(GoalStatus::Active, 3, 3)).unwrap();
    assert_eq!(code, "round-limit");
    assert!(msg.contains("3/3"));
    // BUG-20261217-001：文案必须自指解锁路径（旧文案只报耗尽，enable
    // 无效 = 死胡同——新文案明示「先编辑调预算再 enable」）。
    assert!(
        msg.contains("调整轮数预算") && msg.contains("enable"),
        "停车文案必须给出解锁二步形态（编辑预算 → enable）：{msg}"
    );
    // 超限（防御性）
    assert!(budget_block_reason(&entry(GoalStatus::Active, 3, 5)).is_some());
    // 0 = 不限
    assert!(budget_block_reason(&entry(GoalStatus::Active, 0, 9_999)).is_none());
}

#[test]
fn verdict_parse_matrix() {
    // 纯 JSON / 带围栏 / 前后杂讯 / 大小写
    assert_eq!(
        parse_verdict("{\"verdict\":\"DONE\"}").unwrap().0,
        EvalVerdict::Done
    );
    let r = parse_verdict("```json\n{\"verdict\":\"CONTINUE\",\"gap\":\"还差测试\"}\n```").unwrap();
    assert_eq!(r.0, EvalVerdict::Continue);
    assert_eq!(r.1.as_deref(), Some("还差测试"));
    let r = parse_verdict("评估结果如下：{\"verdict\": \"Done\"} 以上。").unwrap();
    assert_eq!(r.0, EvalVerdict::Done);
    assert_eq!(r.1, None);
    // gap 空串归一为 None
    let r = parse_verdict("{\"verdict\":\"CONTINUE\",\"gap\":\"  \"}").unwrap();
    assert_eq!(r.1, None);
    // 失败面
    assert!(parse_verdict("我觉得完成了").is_err());
    assert!(parse_verdict("{\"verdict\":\"MAYBE\"}").is_err());
    assert!(parse_verdict("{\"status\":\"done\"}").is_err());
    assert!(parse_verdict("{broken").is_err());
}

#[test]
fn round_message_shape() {
    let msg = build_round_message(
        "G7",
        3,
        256,
        Some("缺回归测试"),
        std::path::Path::new("/home/user/.nemesisbot/workspace/goals/G7.goal.md"),
    );
    assert!(msg.contains("<goal_round id=\"G7\" round=\"3\" max=\"256\">"));
    assert!(msg.contains("缺回归测试"));
    // ⑤ 绝对路径注入（路径错位根修：项目会话执行根=项目目录，相对
    // 路径被 join 错位）。
    assert!(msg.contains("/home/user/.nemesisbot/workspace/goals/G7.goal.md"));
    // ⑦ 等人契约行（question 优先、stall 停车、不无限重试）。
    assert!(msg.contains("question"));
    assert!(msg.contains("stall"));
    assert!(msg.contains("</goal_round>"));
    // gap 缺省兜底文案
    let msg = build_round_message(
        "G1",
        1,
        256,
        None,
        std::path::Path::new("/ws/goals/G1.goal.md"),
    );
    assert!(msg.contains("未给出缺口注记"));
}

#[test]
fn eval_prompt_carries_materials() {
    let calls = vec![
        ToolCallMaterial {
            tool: "exec".to_string(),
            args_preview: r#"{"cmd":"cargo test"}"#.to_string(),
            ok: Some(true),
            result_preview: "test result: ok. 13 passed".to_string(),
        },
        ToolCallMaterial {
            tool: "edit_file".to_string(),
            args_preview: String::new(),
            ok: None,
            result_preview: String::new(),
        },
    ];
    let p = build_eval_prompt(
        "修复登录 bug\n验收:测试全绿",
        "请修复",
        "已修复并跑通测试",
        &calls,
        2,
        256,
    );
    assert!(p.contains("修复登录 bug"));
    assert!(p.contains("请修复"));
    assert!(p.contains("已修复并跑通测试"));
    // 工具调用记录：工具名 + 参数 + 实际返回逐条带出
    assert!(p.contains("本轮工具调用记录"));
    assert!(p.contains(
        "1. exec — 参数: {\"cmd\":\"cargo test\"} → 成功，结果: test result: ok. 13 passed"
    ));
    // 未观测到返回（ToolFinished 缺席）诚实标注，不伪装成成功
    assert!(p.contains("2. edit_file — 参数: - → 未观测到返回，结果: （空）"));
    assert!(p.contains("第 2 轮 / 上限 256"));
    // 无工具轮
    let p = build_eval_prompt("g", "u", "r", &[], 1, 0);
    assert!(p.contains("本轮未调用工具"));
    assert!(p.contains("0=不限"));
    // 失败调用标注
    let calls = vec![ToolCallMaterial {
        tool: "read_file".to_string(),
        args_preview: r#"{"path":"a.txt"}"#.to_string(),
        ok: Some(false),
        result_preview: "Tool error: not found".to_string(),
    }];
    let p = build_eval_prompt("g", "u", "r", &calls, 1, 256);
    assert!(p.contains("→ 失败，结果: Tool error: not found"));
}

#[test]
fn fence_protection_matrix() {
    let human = |_id: &str| Some(GoalCreatedBy::Human);
    let agent = |_id: &str| Some(GoalCreatedBy::Agent);
    let none = |_id: &str| None;

    // 人建 goal.md：写/删拒；agent 自建放行
    assert!(fence_denial("goals/G1.goal.md", &human).is_some());
    assert!(fence_denial("goals\\G1.goal.md", &human).is_some()); // 反斜杠归一
    assert!(fence_denial("goals/G1.goal.md", &agent).is_none());
    // 评估台账恒拒（不论创建者）
    assert!(fence_denial("goals/G1.evals.jsonl", &agent).is_some());
    assert!(fence_denial("goals/G1.evals.jsonl", &human).is_some());
    // 注册表恒拒
    assert!(fence_denial("config/goals.json", &agent).is_some());
    assert!(fence_denial("config\\goals.json", &human).is_some());
    // 未注册 id / 杂散文件 / 子目录 / 目录本身
    assert!(fence_denial("goals/G9.goal.md", &none).is_some());
    assert!(fence_denial("goals/notes.txt", &human).is_some());
    assert!(fence_denial("goals/sub/x.md", &agent).is_some());
    assert!(fence_denial("goals", &agent).is_some());
    // goals 之外的路径放行
    assert!(fence_denial("src/main.rs", &human).is_none());
    assert!(fence_denial("config/config.json", &agent).is_none());
    // BUG-20261206-073：config 目录节点同拒（delete_dir 整删连带注册表）
    assert!(fence_denial("config", &agent).is_some());
    // 头段大小写折叠（消费方 canonicalize 返回磁盘真实大小写）
    assert!(fence_denial("Config", &agent).is_some());
    assert!(fence_denial("Config/goals.json", &agent).is_some());
    assert!(fence_denial("CONFIG\\GOALS.JSON", &agent).is_some());
    // config/ 下非注册表路径照旧放行
    assert!(fence_denial("config/notes.txt", &agent).is_none());
    assert!(fence_denial("config/sub/x.md", &agent).is_none());
}

// ============================================================
// T1②：parse_verdict 前剥 `<think>` 块（恒思考模型适配）
// ============================================================

/// 恒思考模型（glm-5 族先例：后端无视 thinking:disabled）的评估输出
/// 带 `<think>…</think>` 包裹；旧 parse_verdict 在「先 JSON 找 { 再贪
/// 心配 }」的杂讯容忍下可碰巧落解，但思考内容含 `}` 时贪心配对取到
/// 思考尾部 = 解析错位假失败。剥离是确定性根修：闭合块整块剥除、
/// 未闭合（max_tokens 截断形态）从标签处剥到结尾。
#[test]
fn strip_think_blocks_matrix() {
    // 已闭合块：整块剥除，前后 JSON 保留
    assert_eq!(
        strip_think_blocks("<think>推理过程 { 带花括号 } </think>{\"verdict\":\"DONE\"}"),
        "{\"verdict\":\"DONE\"}"
    );
    // 前置闭合块
    assert_eq!(
        strip_think_blocks("{\"verdict\":\"DONE\"}<think>尾部思考</think>"),
        "{\"verdict\":\"DONE\"}"
    );
    // 未闭合（截断形态）：从标签处剥到结尾
    assert_eq!(
        strip_think_blocks("{\"verdict\":\"DONE\"}<think>思考被截断…"),
        "{\"verdict\":\"DONE\"}"
    );
    // 多块：全部剥除
    assert_eq!(
        strip_think_blocks("<think>a</think>{\"verdict\":\"DONE\"}<think>b</think>"),
        "{\"verdict\":\"DONE\"}"
    );
    // 无 think 块 = 原样
    assert_eq!(
        strip_think_blocks("{\"verdict\":\"DONE\"}"),
        "{\"verdict\":\"DONE\"}"
    );
}

/// parse_verdict 全链路：think 包裹的 verdict 必须落解（含块内伪 JSON
/// 污染定位——块内 `}` 会把旧贪心配对骗到错误闭合点）。
#[test]
fn parse_verdict_strips_think_wrapped_output() {
    // 闭合块包裹 + 块内花括号污染（旧贪心配对在此形态解出错位）
    let r = parse_verdict(
        "<think>先看目标：验收是「测试全绿」；本轮输出 { 有杂讯 } 继续推理…</think>\n{\"verdict\":\"CONTINUE\",\"gap\":\"缺回归测试\"}",
    )
    .unwrap();
    assert_eq!(r.0, EvalVerdict::Continue);
    assert_eq!(r.1.as_deref(), Some("缺回归测试"));
    // 截断形态（max_tokens 吃光 = verdict JSON 缺席）仍诚实失败，不猜
    assert!(parse_verdict("<think>思考吃光预算被截断，verdict 从未输出…").is_err());
}

// ============================================================
// BUG-20261217-002：工具事件登记过滤矩阵
// ============================================================

/// 两族会话键（subagent:/cluster_rpc:）永无 outbound 终局帧 → evaluate
/// 永不触发 → 登记条目永无消费点 = 无界增长。`agent:` 族照常登记。
#[test]
fn tool_event_recording_filter_matrix() {
    assert!(!should_record_tool_event("subagent:abc-123"));
    assert!(!should_record_tool_event("cluster_rpc:Node-B/task-9"));
    // 正常形态照常
    assert!(should_record_tool_event("agent:main:session:s1"));
    assert!(should_record_tool_event("agent:proj:session:fix-login"));
    // 前缀必须在头部（含子串不算）
    assert!(should_record_tool_event("agent:main:session:subagent:like"));
    // 边角：裸前缀与空串
    assert!(!should_record_tool_event("subagent:"));
    assert!(!should_record_tool_event("cluster_rpc:"));
    assert!(should_record_tool_event(""));
}
