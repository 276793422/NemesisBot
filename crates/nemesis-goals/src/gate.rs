//! Goals 纯逻辑（零 IO，全部可单测）。
//!
//! 状态转移校验 / 预算判定 / 评估提示词构建 / 判定解析 / goal 轮注入消息
//! 构建 / 文件保护裁决。评估闸驱动器（gateway 侧 goals_engine）的全部
//! 裁决都收在此处，宿主只管 IO 与 LLM 调用（nemesis-loop wake.rs 同款
//! 分层）。

use crate::state::{EvalVerdict, GoalCreatedBy, GoalEntry, GoalStatus};
use crate::store::{GOALS_DIR_NAME, GOALS_REGISTRY_FILE};

/// outbond 帧是否构成「turn 结束」评估触发：带会话键的终局回复（回执卡
/// `receipt=true` 与瞬态帧 `occupies=Some(false)` 均非回合产物，跳过）。
pub fn should_eval_on_outbound(
    session_key: Option<&str>,
    receipt: bool,
    occupies: Option<bool>,
) -> bool {
    let Some(key) = session_key else {
        return false;
    };
    !key.is_empty() && !receipt && occupies != Some(false)
}

/// 状态转移校验（全表；非法转移调用方 loud 拒绝）。
///
/// - `active → paused`：人 disable；`active → blocked`：引擎停车（预算
///   耗尽 / 评估失败）；`active → done`：评估闸判定；
/// - `paused → active` / `blocked → active`：人 enable（blocked 解锁后
///   下一 turn 评估闸照常，预算/失败面不变）；
/// - `done` 终态：不转出（替换 = 新建 goal，D-Q8）。
pub fn transition_allowed(from: GoalStatus, to: GoalStatus) -> bool {
    use GoalStatus::*;
    matches!(
        (from, to),
        (Active, Paused)
            | (Active, Blocked)
            | (Active, Done)
            | (Paused, Active)
            | (Blocked, Active)
    )
}

/// 预算判定：耗尽返回 Some((code, message))——本轮**跳过评估**直接停车
/// （不猜 CONTINUE，D-Q10）。None = 继续评估。
///
/// BUG-20261217-001③：旧文案「人工评估后 enable 解锁或调整预算」把两步
/// 写成并列可选——实际语义是「调整预算**之后** enable 才有效」（enable
/// 只翻状态不碰 rounds_used，预算不调直接 enable = 下一 turn 评估闸再停
/// 回 blocked，空操作死胡同），人按旧文案只点 enable 会原地打转。
pub fn budget_block_reason(entry: &GoalEntry) -> Option<(String, String)> {
    if entry.max_rounds > 0 && entry.rounds_used >= entry.max_rounds {
        return Some((
            "round-limit".to_string(),
            format!(
                "轮数预算耗尽（{}/{} 轮），评估闸停车；请先编辑目标调整轮数预算（0=不限）再 enable 解锁——预算仍耗尽时 enable 会被拒绝",
                entry.rounds_used, entry.max_rounds
            ),
        ));
    }
    None
}

/// ToolStarted/ToolFinished 事件是否值得登记为本轮评估材料
/// （BUG-20261217-002）。`subagent:`（turn.rs 每次新 uuid 的临时实例键）
/// 与 `cluster_rpc:`（集群 worker 会话键）两族永无 outbound 终局帧（子代
/// 理 run_detached 无 outbound_tx；worker 走 peer_chat 回调链路）→
/// evaluate 对这些键永不触发 → 入口消费永不上门 = 每条目 ≤30 条 KB 级
/// 预览只进不出，长驻进程无界增长（BUG-20261116-001 同族）。登记面直接
/// 过滤：这些键也永远绑不了 goal（材料消费只看 Active goal 绑定的会话
/// 键），过滤零信息损失。
pub fn should_record_tool_event(session_key: &str) -> bool {
    !session_key.starts_with("subagent:") && !session_key.starts_with("cluster_rpc:")
}

/// 剥思考块（BUG-20261217 理论风险 T1 消除②）：恒思考模型（glm-5 族
/// 先例——cc-switch 后端无视 thinking:disabled）的评估输出可能带
/// `<think>…</think>` 块；max_tokens 截断后常见形态 = 思考占满预算只剩
/// 半截思考，真 JSON 在更早位置也可能被思考内 `{`/`}` 污染首尾定位。
/// 已闭合块整块剥除；**未闭合** `<think>`（截断形态）= 从标签处剥到
/// 结尾（思考已烧掉全部输出预算，其后不可能有 verdict）。
pub fn strip_think_blocks(raw: &str) -> String {
    const OPEN: &str = "<think>";
    const CLOSE: &str = "</think>";
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    loop {
        match rest.find(OPEN) {
            None => {
                out.push_str(rest);
                return out;
            }
            Some(i) => {
                out.push_str(&rest[..i]);
                match rest[i + OPEN.len()..].find(CLOSE) {
                    Some(rel) => rest = &rest[i + OPEN.len() + rel + CLOSE.len()..],
                    None => return out,
                }
            }
        }
    }
}

/// 工具结果中截标记（P2 证据面捕获形态单一真相源）：捕获点对 >8KB 的
/// result 做头 3KB + 本标记 + 尾 4KB 压缩，头尾原样。评估纪律句与本标记
/// 字面量同源消费（[`build_proposal_eval_prompt`]），捕获侧
/// （nemesis-agent `goal_material`）导入本常量，两处不漂移。
pub const TOOL_RESULT_MIDDLE_TRUNCATED_MARKER: &str = "\n…[middle truncated]\n";

/// 单次工具调用的证据记录（P2 捕获注册表数据形态，2027-01-01 改造
/// 计划 §2.3）：hook 在 dispatch 出侧捕获**全量** args/result——result
/// 在捕获点中截压缩（≤8KB 原样；超限头 3KB +
/// [`TOOL_RESULT_MIDDLE_TRUNCATED_MARKER`] + 尾 4KB，尾大份额：工具结果
/// 开头是命令/路径、结尾是 summary/统计行）；args 同样中截（4KB 帽）。
/// `ok` 单值：捕获发生在调用完成后，成败已判定（无旧两阶段事件的
/// 「未观测到返回」形态）。
#[derive(Debug, Clone)]
pub struct ToolResultRecord {
    pub call_id: String,
    pub tool: String,
    pub args: String,
    pub ok: bool,
    pub result: String,
}

/// 提案评审 prompt 的工具记录段字节预算：捕获注册表自带上界（256KB/
/// 会话），拼窗时再收到此值——评估 prompt 总体积可控。
pub const TOOL_WINDOW_BUDGET_BYTES: usize = 32 * 1024;
/// 提案评审 prompt 的会话尾段字节预算（chat_log 尾部 user/assistant 行）。
pub const SESSION_TAIL_BUDGET_BYTES: usize = 16 * 1024;
/// 会话尾段单行字符帽（对齐旧 [`truncate_str`] 用量；超长行尾部保留——
/// 结论多在末尾）。
const SESSION_TAIL_LINE_CAP_CHARS: usize = 4000;

fn record_bytes(rec: &ToolResultRecord) -> usize {
    // +16：结构/序号/标点的拼窗体积估计余量。
    rec.call_id.len() + rec.tool.len() + rec.args.len() + rec.result.len() + 16
}

/// 工具记录窗口拼装（纯函数）：**从新到旧**逐条装入直到字节预算尽
/// （§2.3 尾部窗口第 1 段——最新证据优先保留）；返回 kept 恢复时序
/// （旧→新，评估器按时间先后读），omitted = 装不下的更早记录计数。
pub fn fit_tool_window(
    records: &[ToolResultRecord],
    budget_bytes: usize,
) -> (Vec<ToolResultRecord>, usize) {
    let mut kept_rev = Vec::new();
    let mut used = 0usize;
    let mut omitted = 0usize;
    for rec in records.iter().rev() {
        let b = record_bytes(rec);
        if used + b > budget_bytes {
            omitted = records.len() - kept_rev.len();
            break;
        }
        used += b;
        kept_rev.push(rec.clone());
    }
    kept_rev.reverse();
    (kept_rev, omitted)
}

/// 会话尾段拼装（纯函数，§2.3 尾部窗口第 2 段）：chat_log 行**从新到旧**
/// 逐行装入直到字节预算尽（提案可能引用前几轮工作，跨轮视野兜底）；
/// `<goal_round` 注入行与其他系统注入行照常入窗（评估器能看见自己发过的
/// 指令也是上下文的一部分）。单行 4000 字符帽（[`truncate_str`] 尾部
/// 保留形态）；content 非字符串行 serde_json compact 序列化（诚实入窗，
/// 不静默丢弃）。返回（渲染文本 旧→新，omitted 未装入的更早行数）。
pub fn build_session_tail(rows: &[serde_json::Value], budget_bytes: usize) -> (String, usize) {
    let mut lines_rev: Vec<String> = Vec::new();
    let mut used = 0usize;
    let mut omitted = 0usize;
    for row in rows.iter().rev() {
        let role = row.get("role").and_then(|v| v.as_str()).unwrap_or("system");
        let content = match row.get("content").and_then(|c| c.as_str()) {
            Some(s) => truncate_str(s, SESSION_TAIL_LINE_CAP_CHARS),
            None => serde_json::to_string(row).unwrap_or_else(|_| "（序列化失败）".to_string()),
        };
        let line = format!("{role}: {content}");
        if used + line.len() > budget_bytes {
            omitted = rows.len() - lines_rev.len();
            break;
        }
        used += line.len();
        lines_rev.push(line);
    }
    lines_rev.reverse();
    (lines_rev.join("\n"), omitted)
}

/// 工具调用记录渲染（逐行编号；结果为捕获点中截压缩后的形态——头尾
/// 原样，中段被 [`TOOL_RESULT_MIDDLE_TRUNCATED_MARKER`] 替换）。
fn render_tool_calls(records: &[ToolResultRecord]) -> String {
    if records.is_empty() {
        return "（窗口内无工具记录）".to_string();
    }
    let mut lines = Vec::with_capacity(records.len());
    for (i, c) in records.iter().enumerate() {
        let outcome = if c.ok { "成功" } else { "失败" };
        let args = c.args.trim();
        let args = if args.is_empty() { "-" } else { args };
        let result = c.result.trim();
        let result = if result.is_empty() {
            "（空）"
        } else {
            result
        };
        lines.push(format!(
            "{}. [{}] {} — 参数: {} → {}，结果: {}",
            i + 1,
            c.call_id,
            c.tool,
            args,
            outcome,
            result
        ));
    }
    lines.join("\n")
}

/// 构建提案评审提示词（提案式评估闸，2027-01-01 改造计划 §2.5b/P2）：
/// 评估闸只在 agent 申报完成（`goal done` → `pending_done`）时调用一次，
/// 判断申报是否被证据支持。评估对象是「完成主张」——claim 不是证据，
/// 每条验收标准都要指到工具结果。
///
/// 材料（P2 尾部窗口两段拼装）：goal.md 全文 +
/// 申报 reason 全文（claim）+
/// 工具结果记录窗口（注册表缓冲拼窗到 [`TOOL_WINDOW_BUDGET_BYTES`]，
/// 从新到旧装入，omitted 计数）+
/// 会话尾部行（chat_log 拼窗到 [`SESSION_TAIL_BUDGET_BYTES`]，
/// omitted 计数）+ 轮数上下文。
pub fn build_proposal_eval_prompt(
    goal_md: &str,
    claim: &str,
    tool_records: &[ToolResultRecord],
    session_tail_rows: &[serde_json::Value],
    round: u64,
    max_rounds: u64,
) -> String {
    let (kept, tools_omitted) = fit_tool_window(tool_records, TOOL_WINDOW_BUDGET_BYTES);
    let mut tools = render_tool_calls(&kept);
    if tools_omitted > 0 {
        tools.push_str(&format!(
            "\n（另有更早 {tools_omitted} 条工具记录未装入窗口）"
        ));
    }
    if tool_records.is_empty() {
        tools = "（本轮无工具调用记录）".to_string();
    }
    let (tail, tail_omitted) = build_session_tail(session_tail_rows, SESSION_TAIL_BUDGET_BYTES);
    let mut tail_section = tail;
    if tail_omitted > 0 {
        tail_section.push_str(&format!("\n（另有更早 {tail_omitted} 行会话未装入窗口）"));
    }
    if tail_section.is_empty() {
        tail_section = "（空）".to_string();
    }
    format!(
        "你是目标评估闸（独立评审）。执行方刚提交了完成申报。判断这份申报是否被证据支持。\n\n\
         # 长期目标（goal.md 全文）\n{goal_md}\n\n\
         # 完成申报（执行方的主张）\n{claim}\n\n\
         # 工具结果记录（按时间先后，评估证据）\n{tools}\n\n\
         # 会话尾部（最近对话行，跨轮上下文）\n{tail}\n\n\
         # 轮数进度\n第 {round} 轮 / 上限 {max}（{unlimited}）\n\n\
         评估纪律：\n\
         - 申报 reason 是主张不是证据；效果主张以工具结果记录中的实际返回为证据。\n\
         - 逐条核验：目标里的每条验收标准都要能指到支持它的工具结果记录；\
         claim 与证据不匹配（说读过某文件但窗口里没有该文件的读取结果）= REJECT。\n\
         - 窗口内的截断标记不证明内容不完整——工具结果中段的\
         「…[middle truncated]」表示头尾原样、中段被压缩；行首\
         「…（前文截断）」是窗口压缩注记。不要因截断标记本身判 REJECT；\
         read_file 类分段读取的 header（offset/chars_returned/total_chars）\
         是工具的诚实输出，可采信用于完整性判断。\n\
         - 省略计数>0 时：若申报所需证据可能在被省略的更早记录/更早消息里\
         = REJECT（证据不足是 REJECT，永远不是 ACCEPT）。\n\
         - ACCEPT 只在每条验收标准都有窗口内证据支持时。\n\
         - REJECT 时 reason 必须具体：缺哪条证据 / 下一步做什么。\n\n\
         只输出一行 JSON，不要输出其他内容：\n\
         {{\"verdict\":\"ACCEPT\"}}\n或\n\
         {{\"verdict\":\"REJECT\",\"reason\":\"<具体缺口/下一步>\"}}",
        goal_md = goal_md.trim(),
        claim = claim.trim(),
        tools = tools,
        tail = tail_section,
        round = round,
        max = max_rounds,
        unlimited = if max_rounds == 0 {
            "0=不限"
        } else {
            "达到上限将停车"
        },
    )
}

/// 解析评估输出（宽松：先剥思考块（[`strip_think_blocks`]，恒思考模型
/// 截断形态），再剥 markdown 围栏后取首个 `{` 到末个 `}`；verdict 大小写
/// 不敏感，值域 accept/reject（提案式评估闸；不做旧值 done/continue 兼容
/// ——内部调用无外部消费者）；reject reason 读 `reason` 键（回退 `gap`
/// 键容错），缺省 None）。解析失败 = Err（调用方重试后停车）。
pub fn parse_verdict(raw: &str) -> Result<(EvalVerdict, Option<String>), String> {
    let stripped = strip_think_blocks(raw);
    let body = stripped.trim();
    let body = body
        .strip_prefix("```json")
        .or_else(|| body.strip_prefix("```"))
        .unwrap_or(body)
        .strip_suffix("```")
        .unwrap_or(body)
        .trim();
    let start = body.find('{').ok_or("no JSON object found")?;
    let end = body.rfind('}').ok_or("no JSON object closing")?;
    if end < start {
        return Err("malformed JSON object".to_string());
    }
    let json: serde_json::Value =
        serde_json::from_str(&body[start..=end]).map_err(|e| format!("JSON parse failed: {e}"))?;
    let verdict_raw = json
        .get("verdict")
        .and_then(|v| v.as_str())
        .ok_or("missing \"verdict\" string field")?;
    let verdict = match verdict_raw.to_ascii_lowercase().as_str() {
        "accept" => EvalVerdict::Accept,
        "reject" => EvalVerdict::Reject,
        other => return Err(format!("unknown verdict: {other}")),
    };
    let gap = json
        .get("reason")
        .or_else(|| json.get("gap"))
        .and_then(|g| g.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok((verdict, gap))
}

/// 构建 goal 轮注入消息（`<goal_round>` 块惯例；经 bus 入站注入开启下一轮）。
///
/// 提案式评估闸形态（2027-01-01 改造计划 §2.5a）：**短教学块**——评估
/// 不再每轮审读，注入只做三件事：报预算进度、教申报纪律、指 goal.md
/// 绝对路径（**不带目标全文**——44+ 轮死循环根修的字节纪律，目标以文件
/// 为单一真相源每次动手前重读，改造不得回退撑爆注入消息）。
///
/// `reject_reason`：Some = 提案驳回反馈轮（REJECT reason 原文注入）；
/// None = 默认续轮（无评估发生，无缺口可报）。
///
/// `goal_path` = 目标文件**绝对路径**（调用方由 workspace 根派生）：
/// 注入文案不再写相对路径——项目会话执行根 = 项目目录，相对路径
/// `goals/{id}.goal.md` 会被 agent 按执行根 join 出不存在的位置（44+ 轮
/// File not found 死循环的根因；评估闸读主 workspace 恒成功，错位只打
/// agent 侧）。配套：项目 loop 围栏 `read_extra_roots` 放行主 workspace
/// goals 子目录（读族专属，见 WorkspaceBoundary::read_extra_roots）——
/// 只改文案不放开读面是假修。
pub fn build_round_message(
    id: &str,
    round: u64,
    max_rounds: u64,
    reject_reason: Option<&str>,
    goal_path: &std::path::Path,
) -> String {
    let budget_line = if max_rounds == 0 {
        "轮数预算：0=不限。".to_string()
    } else {
        let remaining = max_rounds.saturating_sub(round);
        format!("轮数预算：第 {round} 轮 / 上限 {max_rounds}（剩 {remaining} 轮）。")
    };
    let reject_block = match reject_reason {
        Some(r) if !r.trim().is_empty() => format!(
            "完成申报被评估闸驳回（证据不足）。评估闸理由：\n{}\n\n",
            r.trim()
        ),
        _ => String::new(),
    };
    format!(
        "<goal_round id=\"{id}\" round=\"{round}\" max=\"{max}\">\n\
         {budget_line}\n\
         {reject_block}继续推进目标。目标全文见 {goal_path}，每次动手前重读。\n\
         目标已完整达成、没有剩余工作时，调用 `goal` 工具的 `done` action 申报完成（附完成主张：逐条验收标准怎么被满足）；评估闸将独立核验，accept 才算完成。不许因预算将尽、想停工或工作困难而申报；申报前逐条验收标准找到证明它的工具结果——不在最近的工具记录里就现在重新执行（评估闸只看最近的记录）。\n\
         需要用户提供材料/授权/裁决才能推进时，必须调用 `question` 工具发\
         结构化提问（不要只在回复正文里喊话）；question 超时或不可用、或\
         材料短期无法到位时，调用 `goal` 工具的 `stall` action 诚实停车\
         （状态转 blocked/stalled），由人在 Dashboard 解锁，不要无限重试。\n\
         </goal_round>",
        max = max_rounds,
        goal_path = goal_path.display()
    )
}

/// 文件保护裁决（创建者二分）：`rel` 为相对 workspace 根的路径字符串
/// （`/` 或 `\` 分隔皆可，内部归一），`created_by_of` 按目标 id 回查创建
/// 者（未知 id = None）。返回 Some(理由) = 拒绝写/删；None = 放行。
///
/// 保护面（仅 WriteDelete family 消费，读放行）：
/// - `config/goals.json` 注册表恒拒（agent 无状态写面）；
/// - `config/` 目录节点本身恒拒（父目录删除连带注册表，BUG-20261206-073）；
/// - `goals/{id}.goal.md` 人建拒（只读，改走 Dashboard）、agent 自建放行；
/// - `goals/{id}.evals.jsonl` 评估台账恒拒；
/// - `goals/` 下其余任何路径（杂散新文件/子目录）与 `goals` 目录本身
///   （整目录删除）恒拒。
pub fn fence_denial(
    rel: &str,
    created_by_of: &dyn Fn(&str) -> Option<GoalCreatedBy>,
) -> Option<String> {
    let norm = rel.replace('\\', "/");
    let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        // 目录本身或其下任何内容
        [head, rest @ ..] if head.eq_ignore_ascii_case(GOALS_DIR_NAME) => {
            match rest {
                [name] => {
                    if let Some(id) = name.strip_suffix(".goal.md") {
                        match created_by_of(id) {
                            Some(GoalCreatedBy::Agent) => None, // 自有，放行
                            Some(GoalCreatedBy::Human) => {
                                Some("人工创建的目标文件对 agent 只读；如需调整请通过 Dashboard 编辑或与用户确认".to_string())
                            }
                            None => Some(format!(
                                "goals/ 下出现未注册文件 {name}；goal 文件须由 goal 工具或 Dashboard 创建"
                            )),
                        }
                    } else if name.to_ascii_lowercase().ends_with(".evals.jsonl") {
                        Some("评估台账（evals.jsonl）由评估闸维护，agent 不可写".to_string())
                    } else {
                        Some(format!(
                            "goals/ 目录只接受 goal 文件（{{id}}.goal.md），拒绝其他写入：{name}"
                        ))
                    }
                }
                _ => Some("goals/ 目录内不允许子目录或批量写入".to_string()),
            }
        }
        // BUG-20261206-073：config 目录节点同拒（delete_dir 整删连带注册表，
        // goals 目录节点同款防护）+ 头段大小写折叠（消费方 canonicalize 返回
        // 磁盘真实大小写，Windows 盘上 Config/ 与 config/ 同目录；goals
        // 头段同域先例）。
        [head, rest @ ..] if head.eq_ignore_ascii_case("config") => match rest {
            [] => {
                Some("config/ 目录由系统维护（含目标注册表），agent 不可整体删除或重建".to_string())
            }
            [name] if name.eq_ignore_ascii_case(GOALS_REGISTRY_FILE) => {
                Some("目标注册表（config/goals.json）由系统维护，agent 不可写".to_string())
            }
            _ => None,
        },
        _ => None,
    }
}

/// 提示词材料截断封顶（评估材料防超长烧 token；尾部保留——结论多在末尾）。
fn truncate_str(s: &str, cap: usize) -> String {
    if s.chars().count() <= cap {
        return s.to_string();
    }
    let skip = s.chars().count() - cap;
    let tail: String = s.chars().skip(skip).collect();
    format!("…（前文截断）{tail}")
}
