//! U-A（2026-10-12 停车现场工程）：停车现场标准化（handoff 交接文档）。
//!
//! 所有停车路径（熔断 / UNSURE 闸 / 预算 / 重评耗尽 / 重拆耗尽 / 派发无
//! 匹配 / LLM 封存）统一产出双轨现场：
//! - 人可读：系统评论（调用方既有形态，追加档案注记）；
//! - 机器可读：`<workspace>/board/handoffs/NB-x.json` 侧车（本模块）。
//!
//! **LLM 接手链路**：用户对节点说「继续 NB-x」→ agent 读 handoff JSON →
//! 按 `suggested_action` 行动——`manual_check` 类才需要人，`retry`/
//! `redispatch` 类走既有入口直接续流。把「转人工」变成「转下一个 LLM
//! 会话」。verdict_chain 由 U-C timeline 聚合提取；档案随
//! 单子保留（可追溯），由 dossier 收口导出汇总归档，不删。
//!
//! `stop_kind` 枚举稳定（供 Forge Reflect 远期消费）：`unsure_streak`
//! `fail_streak` `budget` `retry_exhausted` `worker_loop` `capability_fail`
//! `infra` `defect_gate` `parent_unresolved` `project_unresolved` `no_match`
//! `plan_exhausted` `llm_unavailable` `unsure` `redispatch_budget`
//! `required_checks`（后三者为回填：EscalateHuman 臂
//! verdict 分型与必需检查契约闸一直在写这三个值，词表缺席致徽标落兜底）。
//!
//! 挑战回路（2026-12 计划批 2-6）追加七型：`challenge_accepted` /
//! `amendment_unsure` / `amendment_apply_failed` / `intent_anchor_coarse` /
//! `challenge_replan` / `challenge_budget_exhausted` /
//! `challenge_project_chain_limit`；评审链其余停车分型四型：
//! `relay_exhausted` / `fail_class_freeze` / `range_gap` /
//! `prototype_gate_streak`。**新停车路径引入新 stop_kind 必须同步补词表**
//! [`stop_kind_label`]（缺表 = 徽标落兜底「停车待处理」，不报错只丢信息量；
//! 词表与生产写入面的一致性由 tests 的 PRODUCTION_KINDS 清单钉住）。
//!
//! `suggested_action` 枚举：`manual_check`（真机走查才需要人）/ `retry`
//! （环境修好后原入口重试）/ `redispatch`（换条件重派 worker）。

use crate::store::BoardStore;
use std::path::{Path, PathBuf};

/// 停车现场记录（调用方填写的增量字段；verdict_chain 单独传——数据源是
/// U-C timeline 聚合，由本模块统一提取）。
#[derive(Debug, Clone)]
pub struct HandoffSpec {
    /// stop_kind 枚举（见模块注释）。
    pub stop_kind: &'static str,
    /// suggested_action 枚举：manual_check | retry | redispatch。
    pub suggested_action: &'static str,
    /// 人工/LLM 裁决提示（一句话说清卡点与解法方向）。
    pub hint: String,
    /// 续做入口（CLI / WSAPI / 对话命令形态）。
    pub resume_entry: String,
    /// 环境快照（worker 节点 / 派发状态 / 节点 id 等可 cheaply 取得的字段）。
    pub environment: serde_json::Value,
    /// 已试动作 + 结果（`[{action, result}]`）。
    pub attempted: Vec<serde_json::Value>,
}

/// handoff 档案路径（`<workspace>/board/handoffs/<issue_number>.json`；
/// 每单一文件、最新停车覆盖写——verdict_chain 保全程历史，无需多版本）。
pub fn handoff_path(workspace: &Path, issue_number: &str) -> PathBuf {
    workspace
        .join("board")
        .join("handoffs")
        .join(format!("{issue_number}.json"))
}

/// 写停车现场档案（向后兼容入口，不记录 intent_hash；有 store 时优先调
/// [`write_handoff_with_intent`] 以支持 C 线意图哈希双向警告）。
pub fn write_handoff(
    workspace: &Path,
    issue_number: &str,
    issue_id: i64,
    spec: &HandoffSpec,
    verdict_chain: Vec<serde_json::Value>,
) -> Result<PathBuf, String> {
    write_handoff_with_intent(workspace, issue_number, issue_id, spec, verdict_chain, None)
}

/// 写停车现场档案（含 C 线 `intent_hash` 快照）。返回落盘路径；IO 失败 =
/// Err（调用方降级：停车评论照发，档案缺席诚实 WARN——停车流程不因档案
/// 写失败而失败）。`intent_hash` 为 `Some(h)` 且非空时落盘顶层
/// `"intent_hash"` 字段，供人工续做停车单时做双向警告（批 6 C 线）；
/// 缺省则不写该键（与旧版档案结构兼容）。
pub fn write_handoff_with_intent(
    workspace: &Path,
    issue_number: &str,
    issue_id: i64,
    spec: &HandoffSpec,
    verdict_chain: Vec<serde_json::Value>,
    intent_hash: Option<&str>,
) -> Result<PathBuf, String> {
    let mut doc = serde_json::json!({
        "schema": 1,
        "issue": issue_number,
        "issue_id": issue_id,
        "stopped_at": chrono::Utc::now().to_rfc3339(),
        "stop_kind": spec.stop_kind,
        "verdict_chain": verdict_chain,
        "environment": spec.environment,
        "attempted": spec.attempted,
        "suggested_action": spec.suggested_action,
        "hint": spec.hint,
        "resume_entry": spec.resume_entry,
    });
    if let Some(h) = intent_hash.map(str::trim).filter(|s| !s.is_empty())
        && let Some(obj) = doc.as_object_mut()
    {
        obj.insert(
            "intent_hash".to_string(),
            serde_json::Value::String(h.to_string()),
        );
    }
    let path = handoff_path(workspace, issue_number);
    let parent = path
        .parent()
        .ok_or_else(|| format!("handoff 路径异常：{}", path.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| format!("建 handoff 目录失败: {e}"))?;
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("写 handoff 失败: {e}"))?;
    Ok(path)
}

/// 从停车档案读取停车时点的 `intent_hash`（C 线消费面）。旧版档案缺此键
/// 或值为空串时返回 `None`（诚实降级：不虚构旧哈希）。
pub fn handoff_intent_hash(doc: &serde_json::Value) -> Option<&str> {
    doc.get("intent_hash")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 读取停车现场档案（「继续 NB-x」LLM 接手链路 / dossier 汇总导出）。
/// 不存在 = Err（调用方诚实告知：该单当前无停车现场）。
pub fn read_handoff(workspace: &Path, issue_number: &str) -> Result<serde_json::Value, String> {
    let path = handoff_path(workspace, issue_number);
    let body = std::fs::read_to_string(&path)
        .map_err(|e| format!("读 handoff 失败（{}）: {e}", path.display()))?;
    serde_json::from_str(&body).map_err(|e| format!("handoff JSON 解析失败: {e}"))
}

/// 归档停车档案（恢复类动作成功后调用）：移入 `handoffs/archive/<NB-x>.<ts>.json`
/// 保留追溯、清空「在等人」集合。档案不存在 = Ok(None)（幂等——大多数恢复
/// 动作本就发生在无档案的单上，不报错）；调用方 best-effort，失败只 WARN。
pub fn archive_handoff(workspace: &Path, issue_number: &str) -> Result<Option<PathBuf>, String> {
    let path = handoff_path(workspace, issue_number);
    if !path.exists() {
        return Ok(None);
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("handoff 路径异常：{}", path.display()))?;
    let archive_dir = parent.join("archive");
    std::fs::create_dir_all(&archive_dir).map_err(|e| format!("建 handoff 归档目录失败: {e}"))?;
    let ts = chrono::Utc::now().format("%Y%m%d_%H%M%S%3f");
    let dest = archive_dir.join(format!("{issue_number}.{ts}.json"));
    std::fs::rename(&path, &dest).map_err(|e| format!("归档 handoff 失败: {e}"))?;
    Ok(Some(dest))
}

/// stop_kind → 人话标签（决策面板/徽标 tooltip 用；前端只渲染不翻译，
/// 单一真相源在后端——29 种停车类型 + 未知兜底；词表与生产写入面的一致
/// 性由 tests::test_stop_kind_label_covers_production_kinds 钉住，
/// 新停车路径引入新 stop_kind 必须同步补本表）。
pub fn stop_kind_label(stop_kind: &str) -> &'static str {
    match stop_kind {
        "unsure_streak" => "连续不确定",
        "fail_streak" => "连续失败熔断",
        "budget" => "预算耗尽",
        "retry_exhausted" => "重试耗尽",
        "worker_loop" => "worker 循环异常",
        "capability_fail" => "能力不足",
        "infra" => "基础设施故障",
        "defect_gate" => "缺陷闸拦截",
        "parent_unresolved" => "父单收口未决",
        "project_unresolved" => "项目收口未决",
        "no_match" => "无匹配节点",
        "plan_exhausted" => "拆解重试耗尽",
        "llm_unavailable" => "LLM 不可用",
        // 回填（生产写入面在册、词表缺席三类）：
        // EscalateHuman 臂 verdict 诚实分型——单轮 UNSURE ≠ streak 闸、
        // 评审重派预算耗尽 ≠ token 预算（board_review.rs 停车漏斗）。
        "unsure" => "单轮评审不确定",
        "redispatch_budget" => "重派预算耗尽",
        // 必需检查契约闸（既定项 B：零证据不放行）。
        "required_checks" => "必需检查未满足",
        // 挑战回路（批 2-6）：受理挂起 / 修订评审待裁决 / 修订生效失败 /
        // 意图锚过粗保守拒 / 终局三分流。
        "challenge_accepted" => "挑战受理待修订",
        "amendment_unsure" => "修订评审待裁决",
        "amendment_apply_failed" => "修订生效失败",
        "intent_anchor_coarse" => "意图锚过粗待确认",
        "challenge_replan" => "挑战触发重规划",
        "challenge_budget_exhausted" => "挑战修订预算耗尽",
        "challenge_project_chain_limit" => "项目挑战链超限",
        // 评审链其余停车分型（接力自继续 / 失败类别冻结 / 父单范围
        // 缺口 / 原型闸熔断）。
        "relay_exhausted" => "自继续耗尽",
        "fail_class_freeze" => "失败类别冻结",
        "range_gap" => "范围缺口",
        "prototype_gate_streak" => "原型闸连续失败",
        // 安全拦截处置闭环（批3）：worker 执行被安全策略拦停，
        // 重派必再拦——停车转人工裁决拦截合理性。
        "security_denied" => "安全拦截停车",
        // 技术总监链终态（流程恢复）：内部修正链与外部总监全穷尽仍无法
        // 收口——停车转人工裁决（改方向 / 终止 / 复评），不终局取消。
        "director_exhausted" => "技术总监穷尽",
        _ => "停车待处理",
    }
}

/// verdict_chain 提取（统一定义 = U-C timeline 聚合）：auto_decide 活动
/// 行 = 每轮决策（决策词 + verdict + reasons 全程链，不只最后一轮）。
pub fn verdict_chain_from(store: &BoardStore, issue_id: i64) -> Vec<serde_json::Value> {
    crate::timeline::collect_issue_timeline(store, issue_id, Vec::new())
        .into_iter()
        .filter(|e| e.source == "activity" && e.kind == "auto_decide")
        .map(|e| {
            let details = e
                .detail
                .as_deref()
                .and_then(|d| serde_json::from_str::<serde_json::Value>(d).ok())
                .unwrap_or(serde_json::Value::Null);
            let decision = details
                .get("decision")
                .and_then(|v| v.as_str())
                .unwrap_or("auto_decide")
                .to_string();
            let verdict = details
                .get("verdict")
                .and_then(|v| v.as_str())
                .unwrap_or("?")
                .to_string();
            serde_json::json!({
                "at": e.ts,
                "decision": decision,
                "verdict": verdict,
                "details": details,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
