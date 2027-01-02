//! gate 纯逻辑测试（状态机/预算/解析/注入消息/文件保护）。

use crate::gate::{
    budget_block_reason, build_proposal_eval_prompt, build_round_message, build_session_tail,
    fence_denial, fit_tool_window, parse_verdict, should_eval_on_outbound,
    should_record_tool_event, strip_think_blocks, transition_allowed, ToolResultRecord,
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
    // 纯 JSON / 带围栏 / 前后杂讯 / 大小写（提案式评估闸值域 accept/reject）
    assert_eq!(
        parse_verdict("{\"verdict\":\"ACCEPT\"}").unwrap().0,
        EvalVerdict::Accept
    );
    let r =
        parse_verdict("```json\n{\"verdict\":\"REJECT\",\"reason\":\"还差测试\"}\n```").unwrap();
    assert_eq!(r.0, EvalVerdict::Reject);
    assert_eq!(r.1.as_deref(), Some("还差测试"));
    let r = parse_verdict("评估结果如下：{\"verdict\": \"Accept\"} 以上。").unwrap();
    assert_eq!(r.0, EvalVerdict::Accept);
    assert_eq!(r.1, None);
    // reason 空串归一为 None
    let r = parse_verdict("{\"verdict\":\"REJECT\",\"reason\":\"  \"}").unwrap();
    assert_eq!(r.1, None);
    // reason 键缺席回退 gap 键（容错；输出契约只写 reason）
    let r = parse_verdict("{\"verdict\":\"REJECT\",\"gap\":\"gap 键容错\"}").unwrap();
    assert_eq!(r.0, EvalVerdict::Reject);
    assert_eq!(r.1.as_deref(), Some("gap 键容错"));
    // 旧值域不做兼容（done/continue = 非法判定，§2.5b 输出契约）
    assert!(parse_verdict("{\"verdict\":\"DONE\"}").is_err());
    assert!(parse_verdict("{\"verdict\":\"CONTINUE\",\"gap\":\"x\"}").is_err());
    // 失败面
    assert!(parse_verdict("我觉得完成了").is_err());
    assert!(parse_verdict("{\"verdict\":\"MAYBE\"}").is_err());
    assert!(parse_verdict("{\"status\":\"done\"}").is_err());
    assert!(parse_verdict("{broken").is_err());
}

#[test]
fn round_message_shape() {
    let path = std::path::Path::new("/home/user/.nemesisbot/workspace/goals/G7.goal.md");
    let msg = build_round_message("G7", 3, 256, Some("缺回归测试"), path);
    assert!(msg.contains("<goal_round id=\"G7\" round=\"3\" max=\"256\">"));
    // reject 反馈轮：REJECT reason 原文注入 + 驳回标注
    assert!(msg.contains("缺回归测试"));
    assert!(msg.contains("驳回"));
    // 预算行（报进度 + 剩余轮数）
    assert!(msg.contains("第 3 轮 / 上限 256（剩 253 轮）"));
    // ⑤ 绝对路径注入（路径错位根修：项目会话执行根=项目目录，相对
    // 路径被 join 错位）。
    assert!(msg.contains("/home/user/.nemesisbot/workspace/goals/G7.goal.md"));
    // 申报纪律教学句（§2.5a：done action 申报 + 评估闸独立核验）
    assert!(msg.contains("`done` action 申报完成"));
    assert!(msg.contains("评估闸将独立核验"));
    // 反滥报动机教学（不许因预算将尽/想停工/工作困难而申报）
    assert!(msg.contains("不许因预算将尽"));
    // ⑦ 等人契约行（question 优先、stall 停车、不无限重试）。
    assert!(msg.contains("question"));
    assert!(msg.contains("stall"));
    assert!(msg.contains("</goal_round>"));
    // 44+ 轮死循环字节纪律：短教学块不带目标全文（goal.md 以文件为单一
    // 真相源，注入只指路径）
    assert!(!msg.contains("# 长期目标"));
    // 0=不限形态
    let msg = build_round_message(
        "G1",
        1,
        0,
        None,
        std::path::Path::new("/ws/goals/G1.goal.md"),
    );
    assert!(msg.contains("轮数预算：0=不限"));
    // 默认续轮（reject_reason=None）：无驳回块，也无旧「未给出缺口注记」
    // 兜底文案（无评估发生，无缺口可报——诚实缺省）
    let msg = build_round_message(
        "G1",
        1,
        256,
        None,
        std::path::Path::new("/ws/goals/G1.goal.md"),
    );
    assert!(!msg.contains("驳回"));
    assert!(!msg.contains("未给出缺口注记"));
}

#[test]
fn fit_tool_window_newest_first_budget() {
    let rec = |id: &str, size: usize| ToolResultRecord {
        call_id: id.to_string(),
        tool: "exec".to_string(),
        args: String::new(),
        ok: true,
        result: "x".repeat(size),
    };
    // 从新到旧装入：预算只装得下最新两条 → kept 恢复时序（旧→新），
    // omitted = 装不下的更早记录计数（§2.3 尾部窗口第 1 段）。
    // record_bytes(call-*) = 3(id) + 4(exec) + 0(args) + 64(result) + 16 = 87。
    let records = vec![rec("old", 64), rec("mid", 64), rec("new", 64)];
    let (kept, omitted) = fit_tool_window(&records, 174);
    assert_eq!(omitted, 1);
    assert_eq!(
        kept.iter().map(|r| r.call_id.as_str()).collect::<Vec<_>>(),
        ["mid", "new"]
    );
    // 预算为 0 → 全部省略（kept 空）
    let (kept, omitted) = fit_tool_window(&records, 0);
    assert!(kept.is_empty());
    assert_eq!(omitted, 3);
    // 预算充足 → 全部保留、时序不变
    let (kept, omitted) = fit_tool_window(&records, 10_000);
    assert_eq!(omitted, 0);
    assert_eq!(
        kept.iter().map(|r| r.call_id.as_str()).collect::<Vec<_>>(),
        ["old", "mid", "new"]
    );
}

#[test]
fn session_tail_shape() {
    // 预算充足：按时序（旧→新）逐行拼装
    let rows = vec![
        serde_json::json!({"role": "user", "content": "第一问"}),
        serde_json::json!({"role": "assistant", "content": "第一答"}),
        serde_json::json!({"role": "user", "content": "第二问"}),
    ];
    let (tail, omitted) = build_session_tail(&rows, 64 * 1024);
    assert_eq!(omitted, 0);
    assert_eq!(tail, "user: 第一问\nassistant: 第一答\nuser: 第二问");
    // 预算耗尽（首行都装不下）→ 全部省略、空串兜底
    let (tail, omitted) = build_session_tail(&rows, 10);
    assert_eq!(omitted, 3);
    assert!(tail.is_empty());
    // 部分装入：从新到旧保留、omitted 兜底计数
    // 「user: 第二问」≈15B、「assistant: 第一答」≈22B、预算 40 装两条
    let (tail, omitted) = build_session_tail(&rows, 40);
    assert_eq!(omitted, 1);
    assert_eq!(tail, "assistant: 第一答\nuser: 第二问");
    // 单行超长截断（4000 字符帽，尾部保留——结论多在末尾）
    let long = "长".repeat(5000);
    let rows = vec![serde_json::json!({"role": "user", "content": long})];
    let (tail, omitted) = build_session_tail(&rows, 64 * 1024);
    assert_eq!(omitted, 0);
    assert!(tail.starts_with("user: …（前文截断）"));
    assert!(tail.ends_with(&"长".repeat(100)));
    // content 非字符串形态：整行 serde_json compact 序列化（诚实入窗，
    // 不静默丢弃；键序 = serde_json BTreeMap 字典序）
    let rows = vec![serde_json::json!({"role": "tool", "content": {"k": 1}})];
    let (tail, omitted) = build_session_tail(&rows, 64 * 1024);
    assert_eq!(omitted, 0);
    assert_eq!(tail, "tool: {\"content\":{\"k\":1},\"role\":\"tool\"}");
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
        "<think>先看目标：验收是「测试全绿」；本轮输出 { 有杂讯 } 继续推理…</think>\n{\"verdict\":\"REJECT\",\"reason\":\"缺回归测试\"}",
    )
    .unwrap();
    assert_eq!(r.0, EvalVerdict::Reject);
    assert_eq!(r.1.as_deref(), Some("缺回归测试"));
    // 截断形态（max_tokens 吃光 = verdict JSON 缺席）仍诚实失败，不猜
    assert!(parse_verdict("<think>思考吃光预算被截断，verdict 从未输出…").is_err());
}

// ============================================================
// 提案式评估闸（2027-01-01 改造）：提案评审 prompt 形态
// ============================================================

/// 提案评审提示词（§2.5b + P2 尾部窗口）：角色句（申报核证者）+ 申报
/// 独立区 + 工具记录证据面 + 会话尾段 + 评估纪律关键句（主张≠证据 /
/// 中截标记不因本身判 REJECT / 证据不足恒 REJECT）+ ACCEPT/REJECT 输出
/// 契约 + 轮数上下文。
#[test]
fn proposal_eval_prompt_shape() {
    let records = vec![ToolResultRecord {
        call_id: "call-1".to_string(),
        tool: "exec".to_string(),
        args: r#"{"cmd":"cargo test"}"#.to_string(),
        ok: true,
        result: "test result: ok. 13 passed".to_string(),
    }];
    let rows = vec![
        serde_json::json!({"role": "user", "content": "请修复"}),
        serde_json::json!({"role": "assistant", "content": "已修复并申报完成"}),
    ];
    let p = build_proposal_eval_prompt(
        "修复登录 bug\n验收:测试全绿",
        "测试已全绿，完成。",
        &records,
        &rows,
        2,
        256,
    );
    // 角色句（申报核证者，非每轮审查者）
    assert!(p.contains("执行方刚提交了完成申报"));
    // 材料面：goal.md 全文 + claim + 工具记录（call_id 逐条带出）+ 会话尾段
    assert!(p.contains("修复登录 bug"));
    assert!(p.contains("测试已全绿，完成。"));
    assert!(p.contains(
        "1. [call-1] exec — 参数: {\"cmd\":\"cargo test\"} → 成功，结果: test result: ok. 13 passed"
    ));
    assert!(p.contains("会话尾部"));
    assert!(p.contains("user: 请修复"));
    assert!(p.contains("assistant: 已修复并申报完成"));
    // 纪律关键句（P2：中截标记 + 行首前文截断注记 + omitted 纪律）
    assert!(p.contains("主张不是证据"));
    assert!(p.contains("…[middle truncated]"));
    assert!(p.contains("…（前文截断）"));
    assert!(p.contains("证据不足是 REJECT"));
    // 输出契约（不做旧值兼容）
    assert!(p.contains("\"verdict\":\"ACCEPT\""));
    assert!(p.contains("\"verdict\":\"REJECT\",\"reason\""));
    // 轮数上下文
    assert!(p.contains("第 2 轮 / 上限 256"));
    // 空记录 + 空会话 + 0=不限
    let p = build_proposal_eval_prompt("g", "claim", &[], &[], 1, 0);
    assert!(p.contains("（本轮无工具调用记录）"));
    assert!(p.contains("0=不限"));
    // 失败调用标注 + call_id 逐条带出
    let records = vec![ToolResultRecord {
        call_id: "call-9".to_string(),
        tool: "read_file".to_string(),
        args: r#"{"path":"a.txt"}"#.to_string(),
        ok: false,
        result: "Tool error: not found".to_string(),
    }];
    let p = build_proposal_eval_prompt("g", "claim", &records, &[], 1, 256);
    assert!(p.contains("[call-9]"));
    assert!(p.contains("→ 失败，结果: Tool error: not found"));
}

/// P2 证据面纪律句锚定：窗口预算耗尽时 omitted 计数诚实入窗（评估器能
/// 区分「窗口内没有」与「全都没有」，两者都是证据不足 → REJECT）。
#[test]
fn proposal_eval_prompt_omitted_notes() {
    // 工具窗口预算耗尽 → 工具记录 omitted 计数入窗
    let records: Vec<ToolResultRecord> = (0..64)
        .map(|i| ToolResultRecord {
            call_id: format!("call-{i}"),
            tool: "exec".to_string(),
            args: String::new(),
            ok: true,
            result: "x".repeat(1024),
        })
        .collect();
    let p = build_proposal_eval_prompt("g", "claim", &records, &[], 1, 256);
    assert!(p.contains("条工具记录未装入窗口"));
    // 会话尾段预算耗尽 → 会话行 omitted 计数入窗
    let rows: Vec<serde_json::Value> = (0..16)
        .map(|i| {
            serde_json::json!({
                "role": "user",
                "content": format!("行{}{}", i, "x".repeat(4096))
            })
        })
        .collect();
    let p = build_proposal_eval_prompt("g", "claim", &[], &rows, 1, 256);
    assert!(p.contains("行会话未装入窗口"));
}

// ============================================================
// BUG-20261217-002：工具证据捕获过滤矩阵（P2：捕获注册表消费此函数）
// ============================================================

/// 两族会话键（subagent:/cluster_rpc:）永无 outbound 终局帧 → evaluate
/// 永不触发 → 捕获条目永无结论清除点。`agent:` 族照常捕获。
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
