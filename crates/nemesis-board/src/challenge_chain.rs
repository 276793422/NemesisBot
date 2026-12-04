//! 挑战链账本（挑战回路计划批 3）：链生命周期与修订轮次预算的单一真相源。
//!
//! 链身份 = 挑战源单 + 链序号（同一源单第几条链，1 起）。链生命周期：
//! `open`（挑战受理 → 建修订单）→ `active`（修订单进行中；修订评审拒绝
//! 计轮）→ 终态两臂：`settled`（修订生效 → 挑战源单自动重派——链的目的
//! 已达成；源单重派后再挑战 = 新链）/ `failed`（修订轮数预算耗尽 → 源
//! 单停车 + 人工诊断包）。同链再拒不开新链（链 = 同一挑战源单上由首轮
//! 挑战引发的「修订-拒绝」循环整体）。
//!
//! 持久化：`<workspace>/board/challenge_chains.json`（[`crate::fail_streak`]
//! 同款纪律：原子写落盘 + 进程级 IO 互斥 + 损坏 WARN 诚实从空账本起，
//! 不为记账阻塞决策链）。本模块住在 nemesis-board：bot 评审链与 web 层
//! （修订工单治理/视图投影）两个潜在消费方共用同一 JSON 文件，跨 crate
//! 公开避免反向依赖。

use std::path::{Path, PathBuf};

/// 单条挑战链的在账记录。
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct ChainRecord {
    /// 挑战源单 id（链身份锚）。
    pub source_issue_id: i64,
    /// 该源单第几条链（1 起）。
    pub seq: u32,
    /// 本链的修订单 id。
    pub order_issue_id: i64,
    /// 已消耗修订轮数（修订评审拒绝次数；`max_amendment_rounds` 预算闸
    /// 判据——拒绝第 N 轮后 rounds=N，N ≥ 上限 = 链失败）。
    pub rounds: u32,
    /// `active` | `settled` | `failed`。
    pub state: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// 修订评审复现审查结果（挑战回路批 5 终局三分流判据）：`Some(true)`
    /// = 修订评审 PASS（复现审查成立——「复现已证可行」）；`Some(false)` =
    /// 复现失败申报成立（挑战被否证）；`None` = 未到评审/评审中。
    #[serde(default)]
    pub repro_passed: Option<bool>,
    /// 挑战约束源列表（受理时从挑战书 constraints 抽取；物种二判定
    /// 「同一约束」的比对键 + 终局诊断包的约束图素材）。
    #[serde(default)]
    pub constraint_sources: Vec<String>,
}

impl ChainRecord {
    pub fn is_active(&self) -> bool {
        self.state == "active"
    }

    /// 终结链（settled/failed——链计数上限的计数口径：累计终结链数）。
    pub fn is_terminal(&self) -> bool {
        !self.is_active()
    }
}

/// 挑战入口关闭记录（挑战回路批 5 同源单链上限）：源单终结链数达
/// `max_chains_per_issue` 后挑战入口关闭，直到 intent 指纹变化（单据被
/// 改过）才重开。intent 锚 = 关闭时点的源单 intent 指纹（重开判据 =
/// 现算指纹 ≠ 锚 → 重开并清记录）。
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct GateRecord {
    pub issue_id: i64,
    /// 关闭时点的源单 intent 指纹（[`crate::intent::intent_fingerprint`]）。
    pub intent_hash: String,
    /// 关闭时点的终结链数（廉价确认段文案素材）。
    pub chains: u32,
    pub closed_at: i64,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct LedgerFile {
    chains: Vec<ChainRecord>,
    /// 挑战入口关闭记录（批 5；旧账本文件无此段 = serde default 空表）。
    #[serde(default)]
    gates: Vec<GateRecord>,
}

/// 挑战链账本（随 workspace 走，按次落盘）。
#[derive(Default)]
pub struct ChallengeChainLedger {
    path: PathBuf,
    inner: LedgerFile,
}

/// 进程级 IO 互斥（[`crate::fail_streak`] 同款：并行评审各持快照会
/// last-writer-wins 互踩；读-改-写全部锁内先 reload 磁盘最新为底）。
static LEDGER_IO_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// 入口关闭 marker（gate 的 dispatch 投影）
// ---------------------------------------------------------------------------

/// 入口关闭系统评论前缀（挑战回路批 5）。gate 落账时 bot 侧同步落一条
/// 本前缀评论——dispatch prompt 组装侧（workflow-core）无 workspace 根、
/// 构造不了账本实例，改从评论面读 gate 投影（与挑战诱导段同构：marker
/// 评论驱动，零新依赖）。解析见 [`parse_gate_marker`]。
pub const CHALLENGE_GATE_MARKER: &str = "⛔ 挑战入口关闭";

/// 渲染入口关闭 marker 评论（首行机械字段 = 解析契约；正文人读）。
pub fn render_gate_marker(chains: u32, intent_hash: &str) -> String {
    format!(
        "{CHALLENGE_GATE_MARKER} | chains={chains} | intent={intent_hash}\n\
         本单终结挑战链 {chains} 条达上限，挑战入口已关闭（单据内容变化后自动重开）。\
         后续重派将前置廉价确认段；重复挑战只记账确认、不再开修订循环。"
    )
}

/// 解析入口关闭 marker（返回 (终结链数, intent 指纹)）；形态不合法 =
/// None（调用方诚实降级为无 gate）。
pub fn parse_gate_marker(content: &str) -> Option<(u32, String)> {
    let head = content.trim_start().lines().next()?;
    let rest = head.strip_prefix(CHALLENGE_GATE_MARKER)?;
    let mut chains: Option<u32> = None;
    let mut intent: Option<String> = None;
    for seg in rest.split('|') {
        let seg = seg.trim();
        if let Some(v) = seg.strip_prefix("chains=") {
            chains = v.trim().parse().ok();
        } else if let Some(v) = seg.strip_prefix("intent=") {
            intent = Some(v.trim().to_string());
        }
    }
    Some((chains?, intent?))
}

impl ChallengeChainLedger {
    /// 从 `<workspace>/board/challenge_chains.json` 加载；缺失/损坏 = 空账本。
    pub fn load(workspace: &Path) -> Self {
        Self {
            path: workspace.join("board").join("challenge_chains.json"),
            inner: LedgerFile::default(),
        }
        .reload()
    }

    /// 以磁盘最新内容重载 inner（锁内调用；磁盘缺失回落当前快照）。
    fn reload(self) -> Self {
        let inner = match std::fs::read_to_string(&self.path) {
            Ok(s) => match serde_json::from_str::<LedgerFile>(&s) {
                Ok(parsed) => Some(parsed),
                Err(e) => {
                    tracing::warn!(
                        "[BoardReview] challenge_chains.json 损坏（解析失败），从空账本起——链轮次预算丢失：{e}"
                    );
                    None
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                tracing::warn!("[BoardReview] challenge_chains.json 读取失败，从空账本起：{e}");
                None
            }
        }
        .unwrap_or(self.inner);
        Self {
            path: self.path,
            inner,
        }
    }

    /// 开新链（挑战受理建修订单时调用）。seq = 该源单已有链数 + 1；
    /// 若该源单已有 active 链仍照开（调用方的受理闸负责不重复受理——
    /// 账本层诚实记账不掩盖调用方 bug，重复链有迹可查）。
    pub fn open_chain(&mut self, source_issue_id: i64, order_issue_id: i64) -> ChainRecord {
        let _io = LEDGER_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *self = std::mem::take(self).reload();
        let seq = self
            .inner
            .chains
            .iter()
            .filter(|c| c.source_issue_id == source_issue_id)
            .map(|c| c.seq)
            .max()
            .unwrap_or(0)
            + 1;
        let now = now_secs();
        let record = ChainRecord {
            source_issue_id,
            seq,
            order_issue_id,
            rounds: 0,
            state: "active".to_string(),
            created_at: now,
            updated_at: now,
            repro_passed: None,
            constraint_sources: Vec::new(),
        };
        self.inner.chains.push(record.clone());
        self.save();
        record
    }

    /// 该源单的活跃链（至多一条——受理闸保证；多条时取最新一条）。
    pub fn active_chain_for(&self, source_issue_id: i64) -> Option<ChainRecord> {
        self.inner
            .chains
            .iter()
            .rfind(|c| c.source_issue_id == source_issue_id && c.is_active())
            .cloned()
    }

    /// 该源单的全部链（历史 + 活跃；批 5 链计数上限消费面）。
    pub fn chains_for(&self, source_issue_id: i64) -> Vec<ChainRecord> {
        self.inner
            .chains
            .iter()
            .filter(|c| c.source_issue_id == source_issue_id)
            .cloned()
            .collect()
    }

    /// 全量链（项目级链计数消费面：bot 侧按源单 project 归属过滤）。
    pub fn all_chains(&self) -> Vec<ChainRecord> {
        self.inner.chains.clone()
    }

    /// 该源单的累计终结链数（settled + failed；`max_chains_per_issue`
    /// 上限的计数口径——活跃链不在册：它还没证明矛盾治不治得）。
    pub fn terminal_chain_count(&self, source_issue_id: i64) -> usize {
        self.inner
            .chains
            .iter()
            .filter(|c| c.source_issue_id == source_issue_id && c.is_terminal())
            .count()
    }

    /// 活跃链写约束源（受理建单时调用；物种二判定 + 诊断包的比对键）。
    /// 无活跃链 = false（幂等无害——链已收口后到达的迟到写拒绝）。
    pub fn set_chain_constraints(&mut self, source_issue_id: i64, sources: Vec<String>) -> bool {
        let _io = LEDGER_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *self = std::mem::take(self).reload();
        let Some(chain) = self
            .inner
            .chains
            .iter_mut()
            .rfind(|c| c.source_issue_id == source_issue_id && c.is_active())
        else {
            return false;
        };
        chain.constraint_sources = sources;
        chain.updated_at = now_secs();
        self.save();
        true
    }

    /// 活跃链写复现审查结果（修订评审出结论时调用；批 5 终局三分流的
    /// 物种判定判据）。无活跃链 = false。
    pub fn mark_repro(&mut self, source_issue_id: i64, passed: bool) -> bool {
        let _io = LEDGER_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *self = std::mem::take(self).reload();
        let Some(chain) = self
            .inner
            .chains
            .iter_mut()
            .rfind(|c| c.source_issue_id == source_issue_id && c.is_active())
        else {
            return false;
        };
        chain.repro_passed = Some(passed);
        chain.updated_at = now_secs();
        self.save();
        true
    }

    /// 入口关闭记录（链收口点查终结链数达上限时落账）。已有记录 = 不动
    /// （关闭锚 intent 以首次关闭时点为准，重复收口不改锚——锚漂移会让
    /// 「intent 变化重开」判据失真）。
    pub fn close_gate(&mut self, issue_id: i64, intent_hash: &str, chains: u32) {
        let _io = LEDGER_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *self = std::mem::take(self).reload();
        if self.inner.gates.iter().any(|g| g.issue_id == issue_id) {
            return;
        }
        self.inner.gates.push(GateRecord {
            issue_id,
            intent_hash: intent_hash.to_string(),
            chains,
            closed_at: now_secs(),
        });
        self.save();
    }

    /// 入口关闭记录读取（受理闸/廉价确认段消费面）。
    pub fn gate_of(&self, issue_id: i64) -> Option<GateRecord> {
        self.inner
            .gates
            .iter()
            .find(|g| g.issue_id == issue_id)
            .cloned()
    }

    /// 清除入口关闭记录（intent 指纹变化 = 单据被改过 = 重开挑战入口）。
    pub fn clear_gate(&mut self, issue_id: i64) {
        let _io = LEDGER_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *self = std::mem::take(self).reload();
        let before = self.inner.gates.len();
        self.inner.gates.retain(|g| g.issue_id != issue_id);
        if self.inner.gates.len() != before {
            self.save();
        }
    }

    /// 活跃链修订轮次 +1（修订评审拒绝时调用），返回记账后的轮次；
    /// 无活跃链 = None（调用方状态错乱的诚实信号，不静默造链）。
    pub fn record_round(&mut self, source_issue_id: i64) -> Option<u32> {
        let _io = LEDGER_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *self = std::mem::take(self).reload();
        let chain = self
            .inner
            .chains
            .iter_mut()
            .rfind(|c| c.source_issue_id == source_issue_id && c.is_active())?;
        chain.rounds += 1;
        chain.updated_at = now_secs();
        let rounds = chain.rounds;
        self.save();
        Some(rounds)
    }

    /// 活跃链终态（settled = 修订生效 / failed = 预算耗尽）；返回是否
    /// 有链被收口（无活跃链 = false，幂等无害）。
    pub fn close_chain(&mut self, source_issue_id: i64, state: &str) -> bool {
        debug_assert!(matches!(state, "settled" | "failed"));
        let _io = LEDGER_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        *self = std::mem::take(self).reload();
        let Some(chain) = self
            .inner
            .chains
            .iter_mut()
            .rfind(|c| c.source_issue_id == source_issue_id && c.is_active())
        else {
            return false;
        };
        chain.state = state.to_string();
        chain.updated_at = now_secs();
        self.save();
        true
    }

    /// 落盘（原子写；失败只 WARN 不炸决策链——记账是护栏不是主路径）。
    fn save(&self) {
        match serde_json::to_string_pretty(&self.inner) {
            Ok(json) => {
                if let Err(e) = nemesis_utils::file::write_file_atomic(
                    &self.path.to_string_lossy(),
                    json.as_bytes(),
                    0o644,
                ) {
                    tracing::warn!(
                        "[BoardReview] challenge_chains.json 写盘失败（账本未持久化）：{e}"
                    );
                }
            }
            Err(e) => tracing::warn!("[BoardReview] challenge_chains.json 序列化失败：{e}"),
        }
    }
}

#[cfg(test)]
mod tests;
