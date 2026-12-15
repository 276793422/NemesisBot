//! 挑战书（CHALLENGE block）schema + intake 门（挑战回路计划批 2）。
//!
//! worker 遇需求级矛盾时在交付文本输出结构化挑战块（`REDISPATCH_LOOP:`
//! 旧标记的 schema 升级形态）；本模块是**解析 + intake 判定**的单一真相源：
//! - 解析：`<CHALLENGE>` 块 → [`ChallengeBlock`]（容错分三态：无块/坏块/
//!   合法——坏块必须显式拒绝带指引，不许静默当没看见）；
//! - intake 门：证据门槛（无 evidence 的纯主张拒）+ 证据时效门
//!   （`text_hash` 与当前工件文本哈希机械比对——引用修订前旧文本弹回）；
//! - 诱导臂素材：[`render_nudge_comment`]（schema 全文 + 分叉指令 +
//!   上次循环声明）。
//!
//! 本模块只做纯判定；IO（评论扫描、工件文本读取、受理后的停车/建单）
//! 由调用方（nemesisbot board_review / workflow-core dispatch）组装。
//! 挑战类型受理路径（计划钦定）：`requirement_conflict` → 修订单回路
//! （批 3 接管；批 2 受理终点 = 记账停车）；`env_impossible` → 宿主环境
//! 情况 A/B 分流（标准有效性闸批 5：AI 臆造自动修订自愈 / 用户原话硬
//! 冲突停车交人）；`capability_gap` → 默认执行轨道升级，不建修订单。

use sha2::{Digest, Sha256};

/// 挑战类型（schema 值域，三臂受理路径不同——防「自报能力缺口绕过
/// 修订单直接砍需求」：capability_gap 默认不建修订单）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChallengeType {
    /// 需求级矛盾（约束冻结 × 验收不可达等）→ 修订单回路。
    RequirementConflict,
    /// 宿主物理/权限/OS 不可补壁垒（标准有效性闸批 5）：须附客观命令
    /// 输出（哪条命令、什么权限/环境缺失）。受理后走宿主环境分流——
    /// 对照用户原始需求原文：AI 臆造脏标准自动修订自愈（情况 A），用户
    /// 原话硬冲突停车交人（情况 B）；绝不落执行轨道空转重派。
    EnvImpossible,
    /// 执行能力缺口 → 既有执行轨道升级（FAIL 重派/专家阶梯）。
    CapabilityGap,
}

impl ChallengeType {
    pub fn as_str(&self) -> &'static str {
        match self {
            ChallengeType::RequirementConflict => "requirement_conflict",
            ChallengeType::EnvImpossible => "env_impossible",
            ChallengeType::CapabilityGap => "capability_gap",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "requirement_conflict" => Some(ChallengeType::RequirementConflict),
            "env_impossible" => Some(ChallengeType::EnvImpossible),
            "capability_gap" => Some(ChallengeType::CapabilityGap),
            _ => None,
        }
    }
}

/// 单条约束主张：source 是工件/单据引用（`file:<相对路径>` 或
/// `issue:<NB-N>` 形态，其他形态 intake 无法锚定现文本 = 时效门弹回）；
/// text_hash 是引用文本的 SHA-256 hex（worker 经 `sha256sum` /
/// `certutil -hashfile <f> SHA256` 机械取得；issue 形态可省略——省略 =
/// 该条目无时效保护）；evidence 是可复现证据原文（空 = 证据门槛拒）。
#[derive(Debug, Clone)]
pub struct ChallengeConstraint {
    pub source: String,
    pub text_hash: String,
    pub evidence: String,
}

/// 解析成功的挑战块。
#[derive(Debug, Clone)]
pub struct ChallengeBlock {
    pub challenge_type: ChallengeType,
    pub constraints: Vec<ChallengeConstraint>,
    pub proposal: String,
}

/// 挑战块解析三态：无块（多数交付）/ 坏块（有块但格式不合法——必须
/// 显式拒带指引，不许静默当无挑战）/ 合法。
#[derive(Debug)]
pub enum ChallengeIntake {
    NoChallenge,
    Malformed(String),
    Valid(ChallengeBlock),
}

/// intake 门判定结局。
#[derive(Debug, PartialEq, Eq)]
pub enum IntakeVerdict {
    /// 受理：全部条目有证据且时效核通过（或合法省略 hash）。
    Accept,
    /// 证据门槛拒：缺失 evidence 的条目序号（0 起）。
    RejectNoEvidence(Vec<usize>),
    /// 时效门拒：失效条目序号 + 原因（哈希不匹配/引用无法解析/hash 非法
    /// 形态）——引用修订前旧文本 = 非新证据，环的燃料被掐断。
    RejectStale(Vec<(usize, String)>),
}

/// 文本 SHA-256 hex 单点（时效门比对两侧同源：worker 侧经 sha256sum /
/// certutil 对**文件原始字节**取值，本函数对调用方读到的**原始字节**取值，
/// 不 trim 不归一）。
pub fn text_hash_of(content: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content);
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// 合法 hash 形态：64 位 hex（大小写不敏感——certutil 输出大写，归一小写比对）。
fn is_valid_hash_form(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// `<CHALLENGE>` 块解析。定位 = trim 后整行精确匹配起止行；内部逐行
/// 提取 `type:` / `constraints:` 条目族（`- source:` 开头）/
/// `proposal:`。schema 是自定轻格式，手写解析零新依赖；解析宽容缩进，
/// 不宽容值域（type 未知值 = Malformed）。
pub fn parse_challenge_block(delivery_text: &str) -> ChallengeIntake {
    const OPEN: &str = "<CHALLENGE>";
    const CLOSE: &str = "</CHALLENGE>";
    let mut lines = delivery_text.lines().peekable();
    let mut body: Option<Vec<&str>> = None;
    for line in lines.by_ref() {
        if line.trim() == OPEN {
            body = Some(Vec::new());
            continue;
        }
        if let Some(buf) = body.as_mut() {
            if line.trim() == CLOSE {
                return parse_block_body(buf);
            }
            buf.push(line);
        }
    }
    match body {
        // 有开无合 = 坏块（worker 输出截断/格式错——显式拒，不静默）。
        Some(_) => {
            ChallengeIntake::Malformed("发现 <CHALLENGE> 起始行但缺少 </CHALLENGE> 结束行".into())
        }
        None => ChallengeIntake::NoChallenge,
    }
}

/// 块体解析（OPEN/CLOSE 之间的行）。
fn parse_block_body(body: &[&str]) -> ChallengeIntake {
    let mut challenge_type: Option<ChallengeType> = None;
    let mut proposal: Option<String> = None;
    let mut constraints: Vec<ChallengeConstraint> = Vec::new();
    let mut malformed: Option<String> = None;

    let mut i = 0;
    while i < body.len() {
        let line = body[i].trim();
        if let Some(v) = line.strip_prefix("type:") {
            match ChallengeType::parse(v) {
                Some(t) => challenge_type = Some(t),
                None => {
                    malformed = Some(format!(
                        "type 值域非法：{v:?}（合法值 requirement_conflict | env_impossible | capability_gap）"
                    ));
                }
            }
        } else if let Some(v) = line.strip_prefix("proposal:") {
            let p = v.trim();
            if p.is_empty() {
                malformed = Some("proposal 为空（须一句话修订方向）".into());
            } else {
                proposal = Some(p.to_string());
            }
        } else if line == "constraints:" || line.starts_with("constraints:") {
            // 条目族：随后的 `- source:` 开头行起新条目，`key: value` 行
            // 归当前条目。缩进规则 = 条目族整体缩进，**无缩进行 = 块结束**
            // （`proposal:` 等顶层键合法地跟在后面，交回外层循环）；
            // evidence 轻格式单行值——证据太长写不下的场景 worker 应引用
            // 工件路径让评审端复现。
            i += 1;
            let mut cur: Option<(String, String, String)> = None; // (source, hash, evidence)
            let commit = |cur: &mut Option<(String, String, String)>,
                          constraints: &mut Vec<ChallengeConstraint>,
                          malformed: &mut Option<String>| {
                if let Some((source, hash, evidence)) = cur.take() {
                    if source.trim().is_empty() {
                        *malformed = Some("constraints 条目 source 为空".into());
                    } else {
                        constraints.push(ChallengeConstraint {
                            source,
                            text_hash: hash,
                            evidence,
                        });
                    }
                }
            };
            while i < body.len() {
                let raw = body[i];
                let t = raw.trim_start();
                if raw.len() == t.len() {
                    break; // 无缩进 = 顶层键行（proposal:/type: 等），块结束
                }
                if let Some(v) = t.strip_prefix("- source:") {
                    commit(&mut cur, &mut constraints, &mut malformed);
                    cur = Some((v.trim().to_string(), String::new(), String::new()));
                } else if let Some(c) = cur.as_mut() {
                    if let Some(v) = t.strip_prefix("text_hash:") {
                        c.1 = v.trim().to_string();
                    } else if let Some(v) = t.strip_prefix("evidence:") {
                        c.2 = v.trim().to_string();
                    } else if !t.starts_with('#') {
                        // 条目内的未知字段行 = 格式坏。
                        malformed = Some(format!(
                            "constraints 条目行格式非法：{t:?}（字段仅 text_hash:/evidence:，缩进对齐；`#` 开头注释行忽略）"
                        ));
                        break;
                    }
                } else if !t.starts_with('#') {
                    // 缩进行但还没有任何 `- source:` 条目 = 格式坏。
                    malformed = Some(format!(
                        "constraints 条目行格式非法：{t:?}（条目须以 `- source:` 开头）"
                    ));
                    break;
                }
                i += 1;
            }
            commit(&mut cur, &mut constraints, &mut malformed);
            continue; // 内层循环已推进 i
        }
        i += 1;
    }

    if let Some(why) = malformed {
        return ChallengeIntake::Malformed(why);
    }
    let Some(challenge_type) = challenge_type else {
        return ChallengeIntake::Malformed(
            "缺少 type: 行（requirement_conflict | env_impossible | capability_gap）".into(),
        );
    };
    if constraints.is_empty() {
        return ChallengeIntake::Malformed(
            "constraints 为空：至少一条 `constraints:` + `- source:` 条目（引用 + 证据）".into(),
        );
    }
    let Some(proposal) = proposal else {
        return ChallengeIntake::Malformed("缺少 proposal: 行（一句话修订方向）".into());
    };
    ChallengeIntake::Valid(ChallengeBlock {
        challenge_type,
        constraints,
        proposal,
    })
}

/// intake 门（纯判定）：`resolve_hash` = source → 当前工件文本哈希 hex
/// （调用方组装 IO：file: 双根读取 / issue: 单据文本重算；None = 引用
/// 无法解析）。判定序：证据门槛（任一条目 evidence 空 = 拒，不再看时效）
/// → 时效门（提供了 hash 的条目逐条机械比对；hash 形态非法/引用无法解析
/// = 拒；hash 合法省略 = 该条目跳过时效核）。
pub fn intake_review(
    block: &ChallengeBlock,
    resolve_hash: &dyn Fn(&str) -> Option<String>,
) -> IntakeVerdict {
    let missing_evidence: Vec<usize> = block
        .constraints
        .iter()
        .enumerate()
        .filter(|(_, c)| c.evidence.trim().is_empty())
        .map(|(i, _)| i)
        .collect();
    if !missing_evidence.is_empty() {
        return IntakeVerdict::RejectNoEvidence(missing_evidence);
    }
    let mut stale: Vec<(usize, String)> = Vec::new();
    for (i, c) in block.constraints.iter().enumerate() {
        let claimed = c.text_hash.trim();
        if claimed.is_empty() || claimed == "-" {
            continue; // 合法省略：无时效保护（issue 形态的诚实边界）
        }
        if !is_valid_hash_form(claimed) {
            stale.push((
                i,
                format!(
                    "text_hash 形态非法（应为 64 位 hex，sha256sum / certutil -hashfile <f> SHA256 输出）：{claimed:?}"
                ),
            ));
            continue;
        }
        match resolve_hash(&c.source) {
            Some(current) if current.eq_ignore_ascii_case(claimed) => {}
            Some(current) => stale.push((
                i,
                format!(
                    "引用文本已变化（申报 {claimed} vs 现值 {}）——条款可能已在修订中改写，请对照当前文本重新评估",
                    &current[..current.len().min(16)]
                ),
            )),
            None => stale.push((
                i,
                format!(
                    "引用无法解析（仅支持 file:<工作区相对路径> / issue:<NB-N> 形态，且文件须存在）：{:?}",
                    c.source
                ),
            )),
        }
    }
    if stale.is_empty() {
        IntakeVerdict::Accept
    } else {
        IntakeVerdict::RejectStale(stale)
    }
}

/// 挑战书 schema 模板（fenced 代码块；诱导段与拒因指引共用单点——
/// 格式改动两处同源）。
///
/// ⚠ 写法纪律（2026-12-04 BUG：`\` 行续行会吃掉下一行行首缩进，源码视觉
/// 缩进 ≠ 渲染输出，worker 照官方模板提交必被拒——NB-50/53/59 三例实证，
/// 看板全锁死）：本模板**禁止 `\` 行续行**，一律 `concat!` 逐行字面量 +
/// 显式 `\n` + 行首缩进直接写进字面量。指导性注释一律独立 `#` 行（解析器
/// 忽略）；**值行不得带内联注释**（值会连注释一起进值域比对/时效核）。
/// 咬合回归锁见 `challenge/tests.rs`：渲染输出（占位替换后）必须能被
/// [`parse_challenge_block`] + [`intake_review`] 接受，缩进字节另有直锁。
pub fn render_challenge_schema() -> String {
    concat!(
        "```\n",
        "<CHALLENGE>\n",
        "# type 三选一：requirement_conflict（需求级矛盾 → 系统建修订单自动修订重派）\n",
        "#              或 env_impossible（宿主物理/权限不可补壁垒 → 系统对照用户原话分流：\n",
        "#                AI 臆造脏标准自动修订自愈；用户原话硬冲突停车交人；须附客观命令输出）\n",
        "#              或 capability_gap（执行能力缺口 → 执行轨升级，不建修订单）\n",
        "type: requirement_conflict\n",
        "constraints:\n",
        "  # file 形态：text_hash = sha256sum <文件> 或 certutil -hashfile <文件> SHA256 的输出\n",
        "  - source: file:docs/prd.md\n",
        "    text_hash: <64 位 hex>\n",
        "    evidence: <可复现证据原文/命令输出>\n",
        "  # issue 形态：text_hash 可整行省略，evidence 不可省略\n",
        "  - source: issue:NB-12\n",
        "    evidence: <可复现证据原文/命令输出>\n",
        "proposal: <一句话修订方向>\n",
        "</CHALLENGE>\n",
        "```\n"
    )
    .to_string()
}

/// 诱导臂注入段（边沿评论正文）：失败第 2 拍起系统在重派前落板（无论
/// 签名形态——NB-30 实录缺口补齐：签名换形凑不满同签名计数，旧同签名
/// 边沿被绕过；2026-12-03 放宽为代际边沿 + 每单闩），worker 下一轮交付
/// 看到 schema 全文 + 分叉指令。`last_declaration` = 上次执行方的循环
/// 声明原文（有则带——worker 已说过的矛盾不必重说）。
pub fn render_nudge_comment(rounds: u32, last_declaration: Option<&str>) -> String {
    let mut s = format!(
        "⚡ 挑战诱导（失败第 {rounds} 拍）：本单反复失败。\
若你判断障碍是**需求级矛盾**（约束冻结 × 验收依赖该约束才能达成 / 验收客观不可达）\
而非实现问题：不要再用同一方法重写一轮——在最终回复正文里输出 `<CHALLENGE>` 挑战块\
（格式见下），带**可复现证据**（探针/命令输出原文）；系统受理后走修订回路自动改单重派，\
诚实升级好过无限重写。若障碍不是需求矛盾，忽略本段，针对失败签名修复。\n{}",
        render_challenge_schema()
    );
    if let Some(d) = last_declaration
        && !d.trim().is_empty()
    {
        s.push_str(&format!("\n上次执行方的循环声明（供对照）：{d}\n"));
    }
    s
}

/// 边沿评论识别标记（系统评论 content 起始前缀——dispatch 注入组装面靠
/// 它找最新诱导段、board_review 落板闩靠它防重复落板；文案改动时本常量
/// 与落板侧同步）。
pub const CHALLENGE_NUDGE_MARKER: &str = "⚡ 挑战诱导（失败第";

/// 最后通牒识别标记（通牒评论 content 内嵌子串——停车臂「每单至多一次」
/// 探针靠它判定通牒已发过；通牒评论**以 [`CHALLENGE_NUDGE_MARKER`] 开头**
/// 保 dispatch 注入 probe 兼容，通牒身份靠本常量区分）。
pub const CHALLENGE_LASTCALL_MARKER: &str = "最后通牒";

/// 挑战证据拒因通知（board_review 证据门拒绝臂用）：**以
/// [`CHALLENGE_NUDGE_MARKER`] 开头**——弹回评论自身成为轮次绑定注入载体
/// （dispatch `challenge_nudge_section` 用 starts_with 找最新诱导段），
/// worker 下一轮视野内必有修正版 schema。此前弹回不带 marker：诱导闩每单
/// 至多一次 + 弹回正文不进任务文本 → 弹回轮之后的新 worker 看不到任何
/// schema，无从修对只能重复失败或喊停（NB-50/53/59 实证死法）。
pub fn render_challenge_reject_notice(rounds: u32, reason: &str, detail: &str) -> String {
    format!(
        "{CHALLENGE_NUDGE_MARKER} {rounds} 拍·弹回伴随重发）⛔ 挑战拒绝（{reason}）：{detail}\n\n\
挑战书格式与要求（修订后可随下次交付重新提交）：\n{}",
        render_challenge_schema()
    )
}

/// 挑战格式弹回通知（board_review 格式弹回臂用）：契约同
/// [`render_challenge_reject_notice`]。
pub fn render_challenge_malformed_notice(rounds: u32, why: &str) -> String {
    format!(
        "{CHALLENGE_NUDGE_MARKER} {rounds} 拍·弹回伴随重发）⛔ 挑战块格式不合法：{why}\n\n\
挑战书格式与要求（修订后可随下次交付重新提交）：\n{}",
        render_challenge_schema()
    )
}

/// 循环声明最后通牒评论（board_review 停车臂最后通牒分支用）：worker 声明
/// 无解但挑战出口从未被有效使用 → 不停车改派最后一轮，本评论随重派轮次
/// 绑定注入任务文本。**以 [`CHALLENGE_NUDGE_MARKER`] 开头**（injection
/// probe 兼容），[`CHALLENGE_LASTCALL_MARKER`] 内嵌首行（每单至多一次
/// 探针）。本轮之后再次声明无解 = 停车（知情坚持语义）。
pub fn render_lastcall_comment(rounds: u32, last_declaration: Option<&str>) -> String {
    let mut s = format!(
        "{CHALLENGE_NUDGE_MARKER} {rounds} 拍·{CHALLENGE_LASTCALL_MARKER}）：\
本单执行方已声明「同一问题反复重派无解」，且挑战出口从未被有效使用\
（从未提交过挑战块，或此前提交均因模板缺陷被格式弹回）。系统不直接停车，\
改派**最后一轮**：若障碍确属需求级矛盾，请按下方模板提交挑战块\
（本轮模板为修正版，条目行带缩进，照抄即可）；若不属矛盾则正常修复交付。\
本轮之后再次声明无解将直接停车转人工。\n{}",
        render_challenge_schema()
    );
    if let Some(d) = last_declaration
        && !d.trim().is_empty()
    {
        s.push_str(&format!("\n上次执行方的循环声明（供对照）：{d}\n"));
    }
    s
}

// ---------------------------------------------------------------------------
// 修订单（挑战回路计划批 3）：AMENDMENT 块 schema + 修订单任务文本模板
// ---------------------------------------------------------------------------

/// 修订单 `issue.origin_type`（消费面：评审分流「这单是修订单走修订评
/// 审」+ 派发闸挂起文案「该源单挑战处理中」的活跃修订单识别）。
pub const AMENDMENT_ORIGIN_TYPE: &str = "challenge_amendment";

/// 涟漪对账单 `issue.origin_type`（挑战回路批 4 / 目标三）：修订生效后
/// 给引用被修订工件的 DONE 单开的轻量对账单。与修订单同族不同型——
/// is_amendment_order 不误判、派发闸挑战挂起文案不误伤；budget_breach
/// 子单计数豁免按挑战族（本常量 + [`AMENDMENT_ORIGIN_TYPE]`）旁路。
pub const RIPPLE_ORIGIN_TYPE: &str = "ripple_reconcile";

/// 零停车实现修复子单 `issue.origin_type`（零停车行动链批 3 单一真相源）：
/// 源单受禁改码约束且存在实现/产品缺陷时派生，定向 `dev` 修码，落定后
/// 自动唤醒源单重派复验。
pub const REMEDIATION_IMPL_ORIGIN_TYPE: &str = "remediation_impl";

/// 零停车环境补齐子单 `issue.origin_type`（零停车行动链批 4 单一真相源）：
/// 源单因可补软件依赖/工具/配置缺失受阻时派生，落定后自动唤醒源单重派。
pub const REMEDIATION_ENV_ORIGIN_TYPE: &str = "remediation_env";

/// 需求开发流程方案起草单 `issue.origin_type`（requirement-dev 批 2）：
/// 步骤 2 固定步骤单创建的**干活子单**（拍板：步骤单不干活、创建子 issue
/// 干活；parent = 步骤 2 步骤单，驳回返工 = 关旧单建新单，每轮一张），
/// 经同一派发底座让架构师/子代理产出 `docs/plan.md`，结果以系统评论返回
/// 步骤 2 单（确认卡挂步骤单，不挂本单）。属于辅助子单（不进主看板、
/// 不污染 `project_real_issues` / 拆解预算 / `FINISH` 闸）。
pub const REQ_DRAFT_ORIGIN_TYPE: &str = "req_draft";

/// 需求开发流程集成验证单 `issue.origin_type`（requirement-dev 批 3）：
/// 步骤 7/8（集成验证）的干活子单（parent = 步骤 7 步骤单），可见实单
/// （**不**进 `is_auxiliary_child_origin`——它是业务实单，其 `TEST_VERDICT`
/// 进 `scan_project_test_verdicts` 且落定后触发 `on_subtasks_complete`
/// 推进到步骤 8/8 `Delivering`）。
pub const REQ_VERIFY_ORIGIN_TYPE: &str = "req_verify";

/// 需求开发流程打包/集成失败修复单 `issue.origin_type`（requirement-dev 批 3）：
/// 步骤 6/8（验证构建）失败或步骤 7/8（集成验证）失败时派生的可见修复实单
/// （parent = 步骤 5 步骤单——回流迭代实现的干活子单；**不**进
/// `is_auxiliary_child_origin`——落定后重新触发 `on_subtasks_complete`
/// 走步骤 5 → 6 → 7 闭环）。
pub const REQ_FIX_ORIGIN_TYPE: &str = "req_fix";

/// 需求开发八步流程的**步骤单** `issue.origin_type`（每一步一张进度单，
/// parent = 伞单，`origin_meta.step_no` 标步骤号；点开单子看该步结果）。
/// 8 张固定单立项建齐、永不重建（拍板：步骤 2 也有自己的固定单）；步骤单
/// 自己不干活——需要干活时由步骤单创建子 issue（起草单/开发子单/验证单/
/// 修复单等），子单结果以系统评论返回步骤单，人工打回 = 步骤单再建新子单。
/// 步骤单是流程进度载体不是执行任务——计入辅助单（不计拆解预算、
/// 不进 `project_real_issues` / FINISH 闸、不触发收口评审）。
pub const REQ_STEP_ORIGIN_TYPE: &str = "req_step";

/// 辅助子单判定（单一真相源）：修订单、涟漪对账单、零停车补救子单、
/// 需求开发隐藏方案起草单、需求开发步骤单均属于辅助工序，不是业务
/// 父子拆解子单——
/// - 不把叶子执行单误判为业务父单（`review_issue` / sweep 叶子扫描）
/// - 不计入 `board.budget.max_subissues_per_parent` 拆解预算
/// - 不进入 `project_real_issues` / `FINISH` cancelled 闸。
pub fn is_auxiliary_child_origin(origin_type: &str) -> bool {
    matches!(
        origin_type,
        AMENDMENT_ORIGIN_TYPE
            | RIPPLE_ORIGIN_TYPE
            | REMEDIATION_IMPL_ORIGIN_TYPE
            | REMEDIATION_ENV_ORIGIN_TYPE
            | REQ_DRAFT_ORIGIN_TYPE
            | REQ_STEP_ORIGIN_TYPE
    )
}

/// 辅助单判定（建单前形态）：六类辅助 origin ∪ 「返工：」标题前缀——
/// 接受尚未落库的单据形态（[`crate::models::NewIssue`] 的 title + origin），
/// 供创建路径在自动推导验收标准前排除流程载体（[`crate::store`] ac_gen
/// 豁免：辅助单是工序挂件不是执行任务，套「可运行结果」尺子 = NB-31 假
/// FAIL 事故源头，2026-12-15 根修）。
pub fn is_auxiliary_new_issue(title: &str, origin: Option<&crate::models::TaskOrigin>) -> bool {
    origin.is_some_and(|o| is_auxiliary_child_origin(&o.origin_type))
        || title.starts_with("返工：")
        || title.starts_with("返工: ")
}

/// 辅助单判定（origin 四类 ∪ 返工单）：修订单/涟漪对账单/补救子单（origin
/// 标记）+ 返工单（无 origin 标记，仅标题前缀「返工：」识别，evidence.rs /
/// parent_project.rs 计数先例同款双前缀）。辅助单是挂在执行单下方的临时
/// 工序，其终态不代表业务进度——父单/项目收口判定一律排除（消费面：
/// [`crate::finish`] ⑤ cancelled 缺口闸、web 侧 `is_auxiliary_issue` /
/// `project_real_issues` / cascade 父单联动）。
pub fn is_auxiliary_issue(issue: &crate::models::Issue) -> bool {
    is_auxiliary_new_issue(&issue.title, issue.origin.as_ref())
}

/// 修订单交付的 `<AMENDMENT>` 块内文件修订条目：`target` = 被修订工件
/// （`file:<相对路径>`，双根解析与挑战书同款）；`staged` = 修订工作区内
/// 的新全文文件（相对修订工作区根）。
#[derive(Debug, Clone, PartialEq)]
pub struct AmendmentFile {
    pub target: String,
    pub staged: String,
}

/// 修订单受影响单文本编辑条目：新文本**走 staged 文件**（轻格式单行值
/// 装不下多行单据文本；空串 = 该字段不修订）。
#[derive(Debug, Clone, PartialEq)]
pub struct AmendmentIssueEdit {
    pub issue: String,
    pub description_file: String,
    pub ac_file: String,
}

/// 修订包结构化面（修订评审只看这个 + 复现记录，不看交付叙事）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AmendmentBlock {
    pub files: Vec<AmendmentFile>,
    pub issues: Vec<AmendmentIssueEdit>,
    /// 影响面清单条目（自由文本行；空 = 执行方未识别到影响面）。
    pub impact: Vec<String>,
}

/// AMENDMENT 块解析三态：无块（复现失败诚实申报 / 交付未到修订步）/
/// 坏块 / 合法。
#[derive(Debug)]
pub enum AmendmentIntake {
    NoBlock,
    Malformed(String),
    Valid(AmendmentBlock),
}

/// 修订包合法性闸（纯判定）：`resolve_staged` = staged 相对路径 → 绝对
/// 路径存在性核（调用方组装修订工作区 IO）。机器预检：files/issues 至
/// 少一者非空（空修订包拒）+ staged 文件全部在场（缺文件 = 包不完整，
/// 评审没有可核对象）。
pub fn amendment_pack_review(
    block: &AmendmentBlock,
    resolve_staged: &dyn Fn(&str) -> Option<std::path::PathBuf>,
) -> Result<(), String> {
    if block.files.is_empty() && block.issues.is_empty() {
        return Err(
            "修订包为空：files 与 issues 至少一者非空（纯复现失败请不输出块、在交付正文诚实申报）"
                .into(),
        );
    }
    for f in &block.files {
        if resolve_staged(&f.staged).is_none() {
            return Err(format!(
                "staged 文件不在修订工作区：{:?}（修订包不完整，评审没有可核对象）",
                f.staged
            ));
        }
    }
    for e in &block.issues {
        if e.description_file.is_empty() && e.ac_file.is_empty() {
            return Err(format!(
                "issue 条目 {:?} 未提供任何修订文本（description_file / ac_file 至少一者）",
                e.issue
            ));
        }
        for key in [&e.description_file, &e.ac_file] {
            if !key.is_empty() && resolve_staged(key).is_none() {
                return Err(format!(
                    "staged 文件不在修订工作区：{key:?}（issue 条目 {:?}）",
                    e.issue
                ));
            }
        }
    }
    Ok(())
}

/// staged 相对路径形态闸（解析期，防修订包越界写）：拒绝对路径 / `..`
/// 上溯 / 空串——staged 只许修订工作区内的相对路径。
fn is_valid_staged_shape(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    if t.starts_with('/') || t.starts_with('\\') {
        return false;
    }
    if std::path::Path::new(t).is_absolute() {
        return false;
    }
    t.split(['/', '\\']).all(|seg| seg != ".." && seg != ".")
}

/// AMENDMENT 块解析（缩进规则与 [`parse_challenge_block`] 同款：块定位 =
/// trim 后整行精确匹配；条目族缩进，无缩进行 = 块结束/顶层键；解析宽容
/// 缩进不宽容值域）。
pub fn parse_amendment_block(delivery_text: &str) -> AmendmentIntake {
    const OPEN: &str = "<AMENDMENT>";
    const CLOSE: &str = "</AMENDMENT>";
    let mut lines = delivery_text.lines().peekable();
    let mut body: Option<Vec<&str>> = None;
    for line in lines.by_ref() {
        if line.trim() == OPEN {
            body = Some(Vec::new());
            continue;
        }
        if let Some(buf) = body.as_mut() {
            if line.trim() == CLOSE {
                return parse_amendment_body(buf);
            }
            buf.push(line);
        }
    }
    match body {
        Some(_) => {
            AmendmentIntake::Malformed("发现 <AMENDMENT> 起始行但缺少 </AMENDMENT> 结束行".into())
        }
        None => AmendmentIntake::NoBlock,
    }
}

/// 块体解析（OPEN/CLOSE 之间的行）：三个顶层段 `files:` / `issues:` /
/// `impact:` 各自接条目族；未知顶层行 = Malformed。
fn parse_amendment_body(body: &[&str]) -> AmendmentIntake {
    let mut files: Vec<AmendmentFile> = Vec::new();
    let mut issues: Vec<AmendmentIssueEdit> = Vec::new();
    let mut impact: Vec<String> = Vec::new();
    let mut malformed: Option<String> = None;

    let mut i = 0;
    while i < body.len() {
        let line = body[i].trim();
        if line == "files:" {
            i = parse_file_entries(body, i + 1, &mut files, &mut malformed);
            continue;
        }
        if line == "issues:" {
            i = parse_issue_entries(body, i + 1, &mut issues, &mut malformed);
            continue;
        }
        if line == "impact:" {
            i += 1;
            while i < body.len() {
                let raw = body[i];
                let t = raw.trim_start();
                if raw.len() == t.len() {
                    break; // 无缩进 = 段结束
                }
                if let Some(v) = t.strip_prefix("- ") {
                    if !v.trim().is_empty() {
                        impact.push(v.trim().to_string());
                    }
                } else if !t.starts_with('#') {
                    malformed = Some(format!(
                        "impact 条目行格式非法：{t:?}（每行一条 `- <说明>`）"
                    ));
                    break;
                }
                i += 1;
            }
            continue;
        }
        if !line.starts_with('#') && !line.is_empty() {
            malformed = Some(format!(
                "AMENDMENT 块内未知行：{line:?}（顶层仅 files: / issues: / impact: 三段）"
            ));
            break;
        }
        i += 1;
    }

    if let Some(why) = malformed {
        return AmendmentIntake::Malformed(why);
    }
    AmendmentIntake::Valid(AmendmentBlock {
        files,
        issues,
        impact,
    })
}

/// files 条目族（`i` 指向段头后第一行；返回段结束位置）。
fn parse_file_entries(
    body: &[&str],
    mut i: usize,
    files: &mut Vec<AmendmentFile>,
    malformed: &mut Option<String>,
) -> usize {
    let mut cur: Option<(String, String)> = None; // (target, staged)
    let commit = |cur: &mut Option<(String, String)>,
                  files: &mut Vec<AmendmentFile>,
                  malformed: &mut Option<String>| {
        if let Some((target, staged)) = cur.take() {
            if target.trim().is_empty() {
                *malformed = Some("files 条目 target 为空".into());
            } else if !target.starts_with("file:") {
                *malformed = Some(format!(
                    "files 条目 target 形态非法：{target:?}（只支持 file:<相对路径>）"
                ));
            } else if !is_valid_staged_shape(&staged) {
                *malformed = Some(format!(
                    "staged 路径形态非法：{staged:?}（须为修订工作区内相对路径，拒绝绝对路径与 ..）"
                ));
            } else {
                files.push(AmendmentFile { target, staged });
            }
        }
    };
    while i < body.len() {
        let raw = body[i];
        let t = raw.trim_start();
        if raw.len() == t.len() {
            break;
        }
        if let Some(v) = t.strip_prefix("- target:") {
            commit(&mut cur, files, malformed);
            cur = Some((v.trim().to_string(), String::new()));
        } else if let Some(c) = cur.as_mut() {
            if let Some(v) = t.strip_prefix("staged:") {
                c.1 = v.trim().to_string();
            } else if !t.starts_with('#') {
                *malformed = Some(format!(
                    "files 条目行格式非法：{t:?}（字段仅 staged:，缩进对齐；`#` 注释行忽略）"
                ));
                break;
            }
        } else if !t.starts_with('#') {
            *malformed = Some(format!(
                "files 条目行格式非法：{t:?}（条目须以 `- target:` 开头）"
            ));
            break;
        }
        i += 1;
    }
    commit(&mut cur, files, malformed);
    i
}

/// issues 条目族（`i` 指向段头后第一行；返回段结束位置）。
fn parse_issue_entries(
    body: &[&str],
    mut i: usize,
    issues: &mut Vec<AmendmentIssueEdit>,
    malformed: &mut Option<String>,
) -> usize {
    let mut cur: Option<AmendmentIssueEdit> = None;
    let commit = |cur: &mut Option<AmendmentIssueEdit>,
                  issues: &mut Vec<AmendmentIssueEdit>,
                  malformed: &mut Option<String>| {
        if let Some(e) = cur.take() {
            if e.issue.trim().is_empty() {
                *malformed = Some("issues 条目 issue 为空（NB-x 形态）".into());
            } else {
                issues.push(e);
            }
        }
    };
    while i < body.len() {
        let raw = body[i];
        let t = raw.trim_start();
        if raw.len() == t.len() {
            break;
        }
        if let Some(v) = t.strip_prefix("- issue:") {
            commit(&mut cur, issues, malformed);
            cur = Some(AmendmentIssueEdit {
                issue: v.trim().to_string(),
                description_file: String::new(),
                ac_file: String::new(),
            });
        } else if let Some(c) = cur.as_mut() {
            if let Some(v) = t.strip_prefix("description_file:") {
                let v = v.trim().to_string();
                if !v.is_empty() && !is_valid_staged_shape(&v) {
                    *malformed = Some(format!("description_file 路径形态非法：{v:?}"));
                    break;
                }
                c.description_file = v;
            } else if let Some(v) = t.strip_prefix("ac_file:") {
                let v = v.trim().to_string();
                if !v.is_empty() && !is_valid_staged_shape(&v) {
                    *malformed = Some(format!("ac_file 路径形态非法：{v:?}"));
                    break;
                }
                c.ac_file = v;
            } else if !t.starts_with('#') {
                *malformed = Some(format!(
                    "issues 条目行格式非法：{t:?}（字段仅 description_file:/ac_file:；新文本写 staged 文件，不内联）"
                ));
                break;
            }
        } else if !t.starts_with('#') {
            *malformed = Some(format!(
                "issues 条目行格式非法：{t:?}（条目须以 `- issue:` 开头）"
            ));
            break;
        }
        i += 1;
    }
    commit(&mut cur, issues, malformed);
    i
}

/// AMENDMENT schema 模板（fenced；修订单任务文本与拒因指引共用单点）。
///
/// ⚠ 写法纪律同 [`render_challenge_schema`]：禁 `\` 行续行（续行吃缩进，
/// 2026-12-04 BUG 同病预防性同修——修订单交付一旦真机走到提交步必弹回），
/// `concat!` 逐行字面量；注释独立 `#` 行，值行不带内联注释。咬合回归锁见
/// `challenge/tests.rs`：渲染输出**原样**（示例值即合法值，无需替换）必须
/// 过 [`parse_amendment_block`] + [`amendment_pack_review`]。
pub fn render_amendment_schema() -> String {
    concat!(
        "```\n",
        "<AMENDMENT>\n",
        "# files：工件修订（每文件一条）；target = 被修订工件（file:<相对路径>；系统按主 workspace / 项目档案目录 / 执行根 code/ 三根依次定位——含或不含 code/ 前缀均合法）\n",
        "#        staged = 修订工作区内的修订后全文文件（相对路径）\n",
        "files:\n",
        "  - target: file:docs/prd.md\n",
        "    staged: prd.revised.md\n",
        "# issues：受影响单任务文本修订（射程 = description 约束段 + 验收标准；新文本写 staged 文件，不内联）\n",
        "issues:\n",
        "  - issue: NB-12\n",
        "    description_file: revised/nb12.desc.md\n",
        "    ac_file: revised/nb12.ac.md\n",
        "# impact：影响面清单（每行一条 `- <说明>`）\n",
        "impact:\n",
        "  - NB-13 的 AC 引用 prd.md §B-02\n",
        "</AMENDMENT>\n",
        "```\n"
    )
    .to_string()
}

/// 修订单 required_profession 映射（intake 按挑战书 constraints 引用的
/// 工件类型；计划钦定：PRD/架构 BAN → architecture，UI-spec → ui-design，
/// 无映射缺省 architecture——ui 词表命中即 ui-design，其余全 architecture）。
pub fn profession_for_constraints(sources: &[&str]) -> &'static str {
    let joined = sources.join(" ").to_ascii_lowercase();
    if joined.contains("ui-spec") || joined.contains("ui/") || joined.contains("界面") {
        "ui-design"
    } else {
        "architecture"
    }
}

/// 修订单任务文本（机械模板——系统组装，非 LLM 创作）。注入**结构化
/// 事实面**（约束 + 证据 + proposal 草图，剥离挑战者叙事论证）；复现
/// 第一步 + 修订包三件套规格 + AMENDMENT 交付契约。
pub fn render_amendment_order_description(
    source_number: &str,
    constraints: &[ChallengeConstraint],
    proposal: &str,
    scratch_display: &str,
) -> String {
    let mut s = format!(
        "## 挑战背景（系统注入的结构化事实面）\n\
挑战源单 {source_number} 的执行方出示了可复现证据、申报需求级矛盾，挑战已受理。\
本单是修订单：验证矛盾成立并产出修订包（修订作者 ≠ 挑战者——独立验证）。\n\n\
### 受质疑约束（修订必须覆盖全部条目，不许挤牙膏）\n"
    );
    for (i, c) in constraints.iter().enumerate() {
        s.push_str(&format!(
            "{}. 引用：{}\n   证据：{}\n",
            i + 1,
            c.source,
            c.evidence
        ));
    }
    s.push_str(&format!(
        "\n### 执行方修订方向草图（供参考，不约束你的结论）\n{proposal}\n\n\
### 第一步：复现实验（修订准入，不是可选步骤）\n\
在修订工作区 `{scratch_display}` 内构造最小复现（探针/脚本/命令，输出留档到 \
`{scratch_display}/reproduction.md`）：客观证明或证伪「约束冻结 × 验收不可达」。\
复现实验不受原任务约束面约束（可以触碰被质疑的约束来验证），安全管线照常。\n\
**复现失败 → 在交付正文诚实说明，不输出 <AMENDMENT> 块**——修订不会被受理，\
这是物种判定（需求矛盾 vs 执行能力不足）的执行器。\n\n\
### 第二步：产出修订包（三件套）\n\
1. 工件修订文本：每个被修订工件的**完整新全文**写到修订工作区（staged 文件）——\
系统只在评审通过后由生效面落盘，你不要直接改真盘工件；\n\
2. 受影响单任务文本：射程 = description 约束段 + acceptance_criteria（约束禁令\
常写在 description，只改 AC 等于墙还在）；约束段改写须做联动检查（如放开冻结后 \
`--locked` 构建语义同步改写为「更新后仍 --locked」）；新全文写 staged 文件；\n\
3. 影响面清单：列出可能受修订影响的其他单据（编号 + 一句话原因）。\n\n\
### 交付契约（最终回复正文）\n\
输出 `<AMENDMENT>` 块 + 简短交付说明。修订评审只看结构化事实面（约束/证据/\
复现记录/修订内容对照），交付叙事论证不进评审——不要写说服性文字，把内容写进\
文件与结构化块。schema：\n{}\n",
        render_amendment_schema()
    ));
    s
}

/// 修订单验收标准（机械模板）。
pub fn render_amendment_order_acceptance(scratch_display: &str) -> String {
    format!(
        "- 复现实验记录在修订工作区（reproduction.md），结论明确（成立或不成立）\n\
- 若复现成立：<AMENDMENT> 块随交付输出且 schema 合法，staged 引用的文件全部在场\n\
- 若复现不成立：交付正文诚实申报，不输出 <AMENDMENT> 块\n\
- 修订工作区：{scratch_display}"
    )
}

#[cfg(test)]
mod tests;
