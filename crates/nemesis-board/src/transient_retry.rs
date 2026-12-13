// ---------------------------------------------------------------------------
// 瞬态重试计数 + unlimited 告警去重集 + 单据清账单一漏斗
// （统一异常处置工作流批 4-2：账本清账 bug 类根除）。
//
// **为什么住 nemesis-board 而不是 nemesisbot**：清账时刻散布在两层——
// nemesisbot 评审链（estop 停车 / 非重派终态 / 挑战受理 / 收货……）与
// nemesis-web 手动重派（人类接管）。进程内静态表若住 nemesisbot，web 层
// 够不到（依赖方向 nemesisbot → nemesis-web），手动重派就永远清不了
// 瞬态计数——这正是散布手清漏清伴生账本的历史 bug 形态。三账本的
// 清账语义一处定义在本模块：任何「该单据的失败记忆作废」时刻必须
// [`clear_issue_ledgers`] 三件套齐清。
// ---------------------------------------------------------------------------

use std::collections::{HashMap, HashSet};

use crate::fail_streak::FailStreakLedger;

/// 批二（无人值守加固）：瞬态退避重试内存计数（per-issue，进程内）。
/// 语义 = 单次连续瞬态回合内的累计尝试数；不变量：任一非瞬态 verdict /
/// 超限落决策表 / 派发终态都清零（评审瞬态臂 + [`clear_issue_ledgers`]）。
/// 重启清零可接受（拥塞窗分钟级，重启即环境剧变——计划定案）。std
/// Mutex：持锁不跨 await。
///
/// 键 = home 路径 + issue_id（[`transient_key_for`] 单一来源）：生产里
/// 一进程一 home，等价 per-issue；带 home 段是测试并行的隔离必需——各
/// 测试独立 BoardStore 的 issue id 都从 1 起，裸 id 键在进程级全局表里
/// 必然串台（全量套件实录：锚点 FAIL 夹具测试的清零臂互抹他人计数）。
static TRANSIENT_RETRY_COUNTS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, u32>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// 计数键单一真相源：home + issue_id 复合（生产恒同 home = per-issue
/// 语义；测试独立 temp home 天然互不相扰）。
pub fn transient_key_for(home: &std::path::Path, issue_id: i64) -> String {
    format!("{}:{issue_id}", home.display())
}

/// unlimited_mode 预算告警去重集（缺陷⑤修复）：评审触发器周期重跑 +
/// FAIL 重派循环每轮都撞同一 breach——每轮 WARN 是刷屏不是增量信号
/// （NB-58 接力循环实证：同单同 breach 反复打满日志）。首告警后进程内
/// 静默接力（重启后首轮再告警一次可接受——告警幂等粒度 = 进程生命
/// 周期；停车臂的 🛑 评论 + 决策审计不受本表影响，那些本来就是一次
/// 性动作）。键复用 [`transient_key_for`]（测试并行串台教训同款）。
/// std Mutex：持锁不跨 await。
static UNLIMITED_BUDGET_WARNED: std::sync::LazyLock<std::sync::Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));

/// unlimited 预算告警节流：进程内每单首 breach 返回 true（登记），
/// 后续轮返回 false（静默）。锁中毒 = 保守放行（宁刷屏不吞告警）。
pub fn unlimited_budget_warn_should_emit(home: &std::path::Path, issue_id: i64) -> bool {
    let key = transient_key_for(home, issue_id);
    UNLIMITED_BUDGET_WARNED
        .lock()
        .map(|mut s| s.insert(key))
        .unwrap_or(true)
}

/// unlimited 告警去重集摘除（清账漏斗专用）：回合终局后下次 breach 需
/// 重新告警（新回合新告警，不沿用旧静默）。锁中毒 = 保守保留（与
/// should_emit 的保守放行同向——宁可少静默不可吞告警）。
fn unlimited_budget_warn_reset(home: &std::path::Path, issue_id: i64) {
    let key = transient_key_for(home, issue_id);
    let _ = UNLIMITED_BUDGET_WARNED.lock().map(|mut s| s.remove(&key));
}

/// 计数 +1 并返回新值（原子取增，防并发评审双计）。
pub fn transient_retry_bump(key: &str) -> u32 {
    let mut m = TRANSIENT_RETRY_COUNTS
        .lock()
        .expect("transient retry 计数锁中毒");
    let e = m.entry(key.to_string()).or_insert(0);
    *e += 1;
    *e
}

/// 瞬态计数清零（终结当前瞬态回合）——**仅限**「落回决策表」语义的
/// 纯计数清零（决策表还要在熔断账本上继续记账，走漏斗清掉熔断账会
/// 破坏「3 连同签名必停」）；回合终局（转人工/停车/收货/受理）一律走
/// [`clear_issue_ledgers`]。
pub fn transient_retry_clear(key: &str) {
    TRANSIENT_RETRY_COUNTS
        .lock()
        .expect("transient retry 计数锁中毒")
        .remove(key);
}

/// 测试观测面（跨 crate 测试读计数；生产勿用）。
#[doc(hidden)]
pub fn transient_retry_count_for_tests(key: &str) -> Option<u32> {
    TRANSIENT_RETRY_COUNTS
        .lock()
        .expect("transient retry 计数锁中毒")
        .get(key)
        .copied()
}

// ---------------------------------------------------------------------------
// 技术总监机制计划批 1/4 新账本 ×2（住本模块同因：清账时刻散布两层，
// web 手动重派也要清——依赖方向决定必须住 nemesis-board）：
// - DIRECTOR_ROUNDS：总监介入轮次 + 上一轮方案 hash（预算闸 + 方案去重）。
// - DESIGN_FLAW_REJECTS：worker 的 design_flawed 主张被协商驳回的累计数
//   （连续 2 次驳回后再主张按 dev_blocked 处理——乱贴标签有代价）。
// 两表随 [`clear_issue_ledgers`] 漏斗齐清（收货/终局/手动接管）。
// ---------------------------------------------------------------------------

/// 总监轮次账本值：(已用轮次, 上一轮方案 hash)。
pub type DirectorRounds = (u32, u64);

static DIRECTOR_ROUNDS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, DirectorRounds>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

static DESIGN_FLAW_REJECTS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, u32>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// 总监账本键（home:issue_id 复合——测试并行隔离先例同款）。
pub fn director_key_for(home: &std::path::Path, issue_id: i64) -> String {
    format!("{}:{issue_id}", home.display())
}

/// doom 总监记录键（2026-12-10 doom 卡前置裁决计划 批3）：`{home}:{issue_id}:doom`
/// ——与评审链总监键（[`director_key_for`]）**分命名空间**互不挤占（同单
/// 先后吃两种总监时轮次/指纹互不串账）。值同 [`DirectorRounds`] 形态：
/// (本轮介入序号, 上轮方案 hash)——loop 侧 TurnState 只管 per-turn 预算
/// 计数，这里的键只落记录（评论/审计的常驻伴随账），随
/// [`clear_issue_ledgers`] 漏斗齐清。
pub fn doom_key_for(home: &std::path::Path, issue_id: i64) -> String {
    format!("{}:{issue_id}:doom", home.display())
}

/// design_flawed 驳回账本键（home:issue:worker 复合）。
pub fn design_flaw_reject_key_for(home: &std::path::Path, issue_id: i64, worker: &str) -> String {
    format!("{}:{issue_id}:{worker}", home.display())
}

/// 总监轮次读取（缺席 = (0, 0)）。
pub fn director_rounds_get(key: &str) -> DirectorRounds {
    DIRECTOR_ROUNDS
        .lock()
        .map(|m| m.get(key).copied().unwrap_or((0, 0)))
        .unwrap_or((0, 0))
}

/// 总监轮次写入（第 this_round 轮完成，方案 hash 入账）。
pub fn director_rounds_set(key: &str, round: u32, remedy_hash: u64) {
    if let Ok(mut m) = DIRECTOR_ROUNDS.lock() {
        m.insert(key.to_string(), (round, remedy_hash));
    }
}

/// design_flawed 驳回计数 +1，返回累计值。
pub fn design_flaw_reject_bump(key: &str) -> u32 {
    let mut m = DESIGN_FLAW_REJECTS
        .lock()
        .expect("design_flaw 驳回计数锁中毒");
    let e = m.entry(key.to_string()).or_insert(0);
    *e += 1;
    *e
}

/// design_flawed 驳回计数读取。
pub fn design_flaw_reject_count(key: &str) -> u32 {
    DESIGN_FLAW_REJECTS
        .lock()
        .map(|m| m.get(key).copied().unwrap_or(0))
        .unwrap_or(0)
}

/// design_flawed 驳回计数清零（主张成立 / 收货）。
pub fn design_flaw_reject_reset(key: &str) {
    if let Ok(mut m) = DESIGN_FLAW_REJECTS.lock() {
        m.remove(key);
    }
}

/// FNV-1a 64（总监方案去重比较用，非安全摘要）。
pub fn fnv1a64_of(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// 失败记忆族清账（2026-12-12 总监轮次账本保护拆分）：同因熔断账本
/// （`fail_streaks`，盘上 JSON）+ 瞬态重试计数 + unlimited 告警去重集 +
/// design_flawed 驳回账本（进程内表）——**不含**总监轮次双键
/// （[`director_key_for`] 评审链 + [`doom_key_for`] doom 卡）。
///
/// 适用时刻：总监前置裁决臂的进臂清账 / 修订单受理等中途清账——意图是
/// 「旧失败计数不毒化总监处置后的复评」，清掉总监轮次会把介入预算每轮
/// 归零（2026-12-10 da5aba1cd 总监前置改造后进臂清账抢跑，总监永远
/// 「第 1/2 轮」无限介入，UAT T28/T30/T34/T35/T36/T-MRG-5 六项确定性
/// 失败的根因）。总监轮次的清零只归 [`clear_issue_ledgers`]（人工真正
/// 接手的终态点）与 [`director_rounds_set`](&key, 0, 0)（穷尽收口单点）。
pub fn clear_failure_ledgers(
    fail_streaks: &mut FailStreakLedger,
    home: &std::path::Path,
    issue_id: i64,
) {
    fail_streaks.clear(issue_id);
    transient_retry_clear(&transient_key_for(home, issue_id));
    unlimited_budget_warn_reset(home, issue_id);
    // design_flawed 驳回账本按 worker 键——漏斗只有 issue 维度，扫缀清
    //（键前缀 home:issue: 全摘）。表小（活跃返工单级别），线性扫无压力。
    let prefix = format!("{}:{issue_id}:", home.display());
    if let Ok(mut m) = DESIGN_FLAW_REJECTS.lock() {
        m.retain(|k, _| !k.starts_with(&prefix));
    }
}

/// 单据清账单一漏斗：任何「该单据的失败记忆作废」时刻必须五件套齐清——
/// 同因熔断账本（`fail_streaks`，盘上 JSON）+ 瞬态重试计数 + unlimited
/// 告警去重集 + 总监轮次账本 + design_flawed 驳回账本（进程内表 ×4）。
/// 多账本三种存储形态，各臂只记得清自己知道的那件是历史真实不一致的
/// 来源（estop 停车臂只清熔断账不清瞬态计数——release 复评后残留计数
/// 顶格下一轮瞬态重试预算；web 手动重派同病）。新清账时刻一律走本漏斗，
/// 禁止散布手清（消费方纪律测试钉住）。
///
/// 总监前置裁决臂的进臂清账**不适用本漏斗**（清掉总监轮次 = 介入预算
/// 每轮归零无限介入）——那些时刻走 [`clear_failure_ledgers`]；本漏斗
/// 只归人工真正接手的终态点（真停车 / ⛔ 转人工 / 收货 / 手动重派）。
pub fn clear_issue_ledgers(
    fail_streaks: &mut FailStreakLedger,
    home: &std::path::Path,
    issue_id: i64,
) {
    clear_failure_ledgers(fail_streaks, home, issue_id);
    let dkey = director_key_for(home, issue_id);
    let _ = DIRECTOR_ROUNDS.lock().map(|mut m| {
        m.remove(&dkey);
    });
    // doom 总监记录键（2026-12-10 批3）：分命名空间同漏斗齐清——漏斗纪律
    // 「多账本各臂只清自己知道的那件」的历史不一致不在这里复发。
    let doom_key = doom_key_for(home, issue_id);
    let _ = DIRECTOR_ROUNDS.lock().map(|mut m| {
        m.remove(&doom_key);
    });
}

#[cfg(test)]
#[path = "transient_retry/tests.rs"]
mod tests;
