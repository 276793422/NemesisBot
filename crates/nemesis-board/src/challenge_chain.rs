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
//!
//! 入口关闭记录（gate）**不在本账本**：批 4 评论去 IPC 化迁入 board.db
//! 表 `challenge_gate`（[`crate::models::ChallengeGate`]；store 三方法
//! `close_challenge_gate` / `challenge_gate_of` / `clear_challenge_gate`）。
//! 旧形态 gate 住本文件 `gates` 段，而 dispatch prompt 组装侧
//! （workflow-core）无 workspace 根读不到 JSON 账本，只能靠解析「⛔ 挑战
//! 入口关闭」评论首行投影——评论首行成了机器契约。入表后机器消费面
//! 全部走表；本文件 `gates` 段只剩迁移读取（[`migrate_legacy_gates`]，
//! 迁完即抹）。

use std::path::{Path, PathBuf};

use crate::models::ChallengeGate;
use crate::store::BoardStore;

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

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct LedgerFile {
    chains: Vec<ChainRecord>,
    /// **遗留段**（批 5 起写入、批 4 迁入 board.db 后只读）：旧版入口
    /// 关闭记录，字段与 [`ChallengeGate`] 同形。只供
    /// [`migrate_legacy_gates`] 读取；迁完即清，空段不序列化。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    gates: Vec<ChallengeGate>,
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
// 入口关闭通知评论（人读镜像）
// ---------------------------------------------------------------------------

/// 入口关闭系统评论前缀（挑战回路批 5 引入）。批 4 评论去 IPC 化后**只是
/// 人读通知**：gate 的机器事实在 board.db `challenge_gate` 表，消费面
/// （bot 受理闸 / dispatch 廉价确认段 / 人工重派意图检查）一律读表——
/// 本评论不承载任何解析契约，改文案不影响机器行为。
pub const CHALLENGE_GATE_MARKER: &str = "⛔ 挑战入口关闭";

/// 渲染入口关闭通知评论（纯人读；首次关闭时落一条）。
pub fn render_gate_marker(chains: u32) -> String {
    format!(
        "{CHALLENGE_GATE_MARKER}：本单终结挑战链 {chains} 条达上限，挑战入口已关闭（单据内容变化后自动重开）。\
         后续重派将前置廉价确认段；重复挑战只记账确认、不再开修订循环。"
    )
}

/// 旧 JSON 账本 `gates` 段一次性迁入 board.db `challenge_gate` 表（批 4
/// 评论去 IPC 化）：gateway 启动装配期调用，须先于派发面注入（廉价确认
/// 段/人工重派意图检查改读表——迁移前的窗口期读到空 gate = 入口误开）。
///
/// 迁入 = set-or-keep（表内已有同单记录不动，`closed_at` 原样保留）→
/// 全部成功后抹掉文件里的 `gates` 段（下次启动零工作）。单据已不存在
/// 的旧记录（JSON 账本与 board.db 失配，如库被重建）跳过不迁——gate 对
/// 不存在的单没有意义。任一条写入失败 = 文件不动、返回 Err（下次启动
/// 重试，gate 记录不丢）。返回（实际迁入条数, 跳过条数）；无 `gates`
/// 段 / 文件缺席 = Ok((0, 0))。
pub fn migrate_legacy_gates(
    store: &BoardStore,
    workspace: &Path,
) -> Result<(usize, usize), String> {
    let _io = LEDGER_IO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut ledger = ChallengeChainLedger::load(workspace);
    if ledger.inner.gates.is_empty() {
        return Ok((0, 0));
    }
    let mut migrated = 0usize;
    let mut skipped = 0usize;
    for gate in &ledger.inner.gates {
        if store.import_challenge_gate(gate)? {
            migrated += 1;
        } else {
            skipped += 1;
        }
    }
    ledger.inner.gates.clear();
    ledger.save();
    Ok((migrated, skipped))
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
