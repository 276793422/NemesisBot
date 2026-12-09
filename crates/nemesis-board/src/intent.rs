//! 意图指纹单点（挑战回路计划批 5；铁律「intent 派生函数单点」）。
//!
//! intent 字段集（计划钦定）：description + acceptance_criteria +
//! required_profession + required_tags + 派发 target——**不含**派发期
//! 动态注入（反馈/诱导段等）。用途：挑战入口关闭的重开判据（关闭锚 =
//! 关闭时点指纹；现算指纹 ≠ 锚 = 单据被改过 = 重开）与 C 线人工续做
//! 警告（批 6，同函数消费——两机制不同消费点，共享本单点）。
//!
//! 纯函数零 IO：输入即指纹，任何调用方（bot 评审链 / web 层 / dispatch
//! prompt 组装）同输入必得同指纹。

use sha2::{Digest, Sha256};

/// 意图指纹（SHA-256 hex）。字段缺失用空串占位，字段间用 `\x1f`（单元
/// 分隔符）拼接——描述文本里出现分隔符的概率与哈希碰撞同级，不做转义。
pub fn intent_fingerprint(
    description: &str,
    acceptance_criteria: Option<&str>,
    required_profession: Option<&str>,
    required_tags: &[String],
    dispatch_target: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    for part in [
        description,
        acceptance_criteria.unwrap_or(""),
        required_profession.unwrap_or(""),
        &required_tags.join("\x1f"),
        dispatch_target.unwrap_or(""),
    ] {
        hasher.update(part.as_bytes());
        hasher.update(b"\x1f");
    }
    let digest = hasher.finalize();
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// 单据意图指纹便捷封装（派发 target = 最近一次派发的 worker_id，由
/// 调用方传——本函数零 IO，不做派发查询）。
pub fn intent_fingerprint_of_issue(
    issue: &crate::models::Issue,
    dispatch_target: Option<&str>,
) -> String {
    intent_fingerprint(
        &issue.description,
        issue.acceptance_criteria.as_deref(),
        issue.required_profession.as_deref(),
        &issue.required_tags,
        dispatch_target,
    )
}

/// 从 store 读单据最近一次派发目标（worker_id；无派发记录 = None）。
/// 单一真相源：受理闸、入口关闭、廉价确认段、停车 handoff 落盘与 C 线
/// 人工重派检查共用此口径，防各处自造查询漂移。
pub fn latest_dispatch_target(store: &crate::store::BoardStore, issue_id: i64) -> Option<String> {
    store
        .list_dispatches(issue_id)
        .ok()
        .and_then(|d| d.last().map(|x| x.worker_id.clone()))
}

/// 从 store 计算单据当前意图指纹（以最近一次派发目标为 target；显式
/// `override_target` 在场时优先使用——供「本次将派发给 target X」的 C 线
/// 检查捕获 target 变更）。
pub fn intent_fingerprint_in_store(
    store: &crate::store::BoardStore,
    issue: &crate::models::Issue,
    override_target: Option<&str>,
) -> String {
    let fallback = if override_target.is_none() {
        latest_dispatch_target(store, issue.id)
    } else {
        None
    };
    let target = override_target.or(fallback.as_deref());
    intent_fingerprint_of_issue(issue, target)
}

/// C 线（挑战回路计划批 6）：人工续做停车单的意图哈希双向检查结论。
///
/// - **需求已变化**：停车后单据意图字段被改过，警告操作者即将按新需求
///   执行（行内编辑「保存并重派」通道因改单动作本身即知情确认，免此警告）。
/// - **需求未变 + 存在已终结挑战链**：NB-12 五连原样重放的直接解药——不硬
///   拦，明确提示原样重派预计同样失败并要求显式确认。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManualResumeIntentCheck {
    /// 无警告，可直接派发。
    Clear,
    /// 需求已变化（停车时 intent_hash ≠ 当前 intent_hash）。
    IntentChanged {
        parked_hash: String,
        current_hash: String,
        message: String,
    },
    /// 需求未变且该单存在已终结挑战链。
    UnchangedWithTerminalChain {
        current_hash: String,
        terminal_chain_count: usize,
        message: String,
    },
}

/// C 线人工续做停车单的意图哈希双向检查（纯函数零 IO）。
///
/// 参数说明：
/// - `parked_intent_hash`：停车 handoff 档案记录的 `intent_hash`；旧版档案
///   缺此键或无活跃停车档案时传 `None`。
/// - `current_intent_hash`：本次人工重派时点的意图指纹（含本次 target）。
/// - `terminal_chain_count`：该源单在挑战链账本中的终结链数（`settled + failed`）。
/// - `gate_intent_hash`：同源单链上限关闭记录的 intent 锚（可选；当旧版
///   handoff 缺 `intent_hash` 时用于校验「是否仍与关闭锚一致」）。
/// - `skip_intent_changed_warn`：行内编辑「保存并重派」通道为 `true`（改单
///   动作本身即知情确认，免「需求已变化」警告；但若实质未改动意图且存在
///   已终结挑战链，仍提示原样重派警告）。
pub fn check_manual_resume_intent(
    parked_intent_hash: Option<&str>,
    current_intent_hash: &str,
    terminal_chain_count: usize,
    gate_intent_hash: Option<&str>,
    skip_intent_changed_warn: bool,
) -> ManualResumeIntentCheck {
    let parked = parked_intent_hash.map(str::trim).filter(|s| !s.is_empty());
    let gate_anchor = gate_intent_hash.map(str::trim).filter(|s| !s.is_empty());

    if let Some(p) = parked {
        if p != current_intent_hash {
            if skip_intent_changed_warn {
                return ManualResumeIntentCheck::Clear;
            }
            return ManualResumeIntentCheck::IntentChanged {
                parked_hash: p.to_string(),
                current_hash: current_intent_hash.to_string(),
                message: "需求已变化，重派将按新需求执行".to_string(),
            };
        }
        if terminal_chain_count > 0 {
            return ManualResumeIntentCheck::UnchangedWithTerminalChain {
                current_hash: current_intent_hash.to_string(),
                terminal_chain_count,
                message:
                    "该单此前因需求矛盾停车且需求未变，原样重派预计同样失败——建议改单或查看诊断包"
                        .to_string(),
            };
        }
        return ManualResumeIntentCheck::Clear;
    }

    // 旧版档案缺 intent_hash 或无活档案：诚实降级不报「需求已变化」；
    // 若存在终结挑战链且未检测到相对关闭锚的意图变化（无锚或同锚），仍给出
    // 「原样重派预计同样失败」提示——保障旧数据上 NB-12 解药不失效。
    if terminal_chain_count > 0 {
        let unchanged_vs_gate = gate_anchor.is_none_or(|g| g == current_intent_hash);
        if unchanged_vs_gate {
            return ManualResumeIntentCheck::UnchangedWithTerminalChain {
                current_hash: current_intent_hash.to_string(),
                terminal_chain_count,
                message:
                    "该单此前因需求矛盾停车且需求未变，原样重派预计同样失败——建议改单或查看诊断包"
                        .to_string(),
            };
        }
    }

    ManualResumeIntentCheck::Clear
}

#[cfg(test)]
mod tests;
