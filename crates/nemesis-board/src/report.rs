//! Swarm （交付线程）：worker 汇报格式解析——交付线程首评与
//! 验收 agent 的共同地基（统一定义：`REPORT_FORMAT_SECTION` 与
//! 本解析器必须同步演化，`build_dispatch_prompt` 直接引用本模块）。
//!
//! 解析从宽（与主持人裁决同一信任模型）：worker 的最终回复经 LLM 生成，
//! 可能带人格前后缀——按「段标题是否出现」判定格式，段落内容取标题行
//! 之后到下一个已知标题之间；前导散文忽略。核心三段（结论/交付物清单/
//! 自检结果）齐备才算结构化汇报；「风险与未尽事项」「经验与坑」缺失时
//! 按空串处理（五段形态）。不满足 → `None`（调用方诚实降级为普通评论）。

use serde::{Deserialize, Serialize};

/// 汇报格式五段标题（派发提示词结尾原样下发；worker 按此组织最终回复）。
pub const REPORT_FORMAT_SECTION: &str = "\
## 结论
（一句话：完成 / 部分完成 / 失败）
## 交付物清单
（branch、commits、改动/新建文件路径，逐条列出；没有则写\"无\"）
## 自检结果
（对照上面的验收标准逐条自检）
## 风险与未尽事项
（没有则写\"无\"）
## 经验与坑
（本次踩过的坑/可复用的做法，写清适用范围；没有则写\"无\"）";

/// 段标题（判定与切分的词表；与 `REPORT_FORMAT_SECTION` 同步）。
const SECTION_HEADERS: [&str; 5] = [
    "## 结论",
    "## 交付物清单",
    "## 自检结果",
    "## 风险与未尽事项",
    "## 经验与坑",
];

/// 评论内联字节上限（diff/汇报 ≤64KB 内联，超限截断 + 引用注记，
/// 全文走层 2 HTTP 资产拉取）。
pub const MAX_INLINE_BYTES: usize = 64 * 1024;

/// 任务卡头（`# 看板任务 NB-n`，`build_dispatch_prompt` / 评审 prompt 共用
/// 形态）。worker 最终回复以此开头 = 任务 prompt 回显，不是汇报。
pub const TASK_CARD_HEADER: &str = "# 看板任务";

/// 结构化汇报（交付线程首评 / 验收 agent 输入的统一形状）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryReport {
    /// 「## 结论」段。
    pub conclusion: String,
    /// 「## 交付物清单」段。
    pub deliverables: String,
    /// 「## 自检结果」段。
    pub self_check: String,
    /// 「## 风险与未尽事项」段（缺失 = 空串）。
    pub risks: String,
    /// 「## 经验与坑」段缺失 = 空串——旧四段汇报向后兼容）。
    #[serde(default)]
    pub experience: String,
}

/// 标题的全部出现位置（首现之后还有重复标题时，重复处也切段——
/// 「首现段」到重复处为止，读取时自然取到干净的首段内容）。
fn all_header_positions(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for header in SECTION_HEADERS {
        let mut from = 0;
        while let Some(rel) = text[from..].find(header) {
            out.push(from + rel);
            from += rel + header.len();
        }
    }
    out.sort_unstable();
    out
}

/// 解析 worker 结构化汇报。核心三段（结论/交付物清单/自检结果）任一
/// 缺失 → None。段内容 trim 后原样保留（验收 agent 要读原文）；末段
/// 之后的尾部散文并入末段（从宽——无法区分正文与人格后缀）。
pub fn parse_delivery_report(text: &str) -> Option<DeliveryReport> {
    // 任务 prompt 回显闸（UAT ③ 实证）：回显文本里带着
    // 引述的「## 汇报格式」模板（五段标题齐全）与验收标准原文，仅凭
    // 「段标题出现」会被误判为结构化汇报——回显随 ctype='delivery' 落
    // 交付首评后，re: 锚点在引文里自命中 → 假 PASS 自动收货。以此开头
    // 的一律按非汇报处理（调用方诚实降级为普通评论）。
    if text.trim_start().starts_with(TASK_CARD_HEADER) {
        return None;
    }
    // 核心段缺失 → 非结构化汇报（调用方诚实降级为普通评论）。
    for header in &SECTION_HEADERS[..3] {
        text.find(header)?;
    }

    let mut bounds = all_header_positions(text);
    bounds.push(text.len());

    let section_text = |header: &str| -> String {
        let start = match text.find(header) {
            Some(p) => p + header.len(),
            None => return String::new(),
        };
        let end = bounds
            .iter()
            .find(|b| **b > start)
            .copied()
            .unwrap_or(text.len());
        text[start..end].trim().to_string()
    };

    Some(DeliveryReport {
        conclusion: section_text("## 结论"),
        deliverables: section_text("## 交付物清单"),
        self_check: section_text("## 自检结果"),
        risks: section_text("## 风险与未尽事项"),
        experience: section_text("## 经验与坑"),
    })
}

/// agent 引擎系统终态文本判定（run_loop.rs / recovery.rs / tool_batch.rs /
/// turn_guard.rs 的 Done 文本）：急停 / 取消 / 轮次预算暂停 / LLM hook 拦截 /
/// 退化输出放弃。评审链拿这类文本当模型输出是污染源（压测①），回灌重试
/// 只会放大——检测到直接诚实失败。特征串均为引擎独有措辞，评审 JSON 正常
/// 内容不可能逐字命中；「已取消」引擎产出恒为整串，用整串比对避免理由段
/// 偶含同词的误伤。
///
/// 双侧公共词汇（B1.5 回灌漏斗收编下沉）：写回路径（交付守卫——系统暂停/
/// 取消文本不是 worker 汇报，不得当交付收货）与评审链（防污染回灌）两侧
/// 消费，落 nemesis-board 单一真相源（回灌漏斗与评审效果层的共同依赖）。
pub fn is_system_terminal_text(raw: &str) -> bool {
    if raw.trim() == "已取消" {
        return true;
    }
    const MARKERS: [&str; 5] = [
        "(E-STOP)",                             // 急停三形态（任务/LLM 调用/工具调用）
        "轮工具调用后暂停，已完成的工作已保存", // max_turns 暂停（预算/非预算两分支）
        "HOOK BLOCKED",                         // LLM hook 拦截终局
        "模型多次未给出有效答复",               // turn_guard 退化输出 GiveUp
        "以下为取消前已完成的结论",             // 取消合成形态（2026-12-24 续跑吞结论修复：
                                                // 「已取消」整串比对对合成文本失效，靠澄清行识别）
    ];
    MARKERS.iter().any(|m| raw.contains(m))
}

#[cfg(test)]
mod tests;
