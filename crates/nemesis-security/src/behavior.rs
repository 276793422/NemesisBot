//! #54 AEBA 行为统计基线（W5 智能与路由批，2026-12-05）。
//!
//! 数据源 = 审计链（第 8 层台账，防篡改 append-only）——工具调用行为的
//! 权威记录。每轮：读链家族文件（主文件 + `_segNNNN` 轮转段，#59 信封行
//! 解密）→ 按本地日聚合 → 7 天滚动基线（D-7..D-1）→ 今日观测对比 →
//! 阈值偏离检测 → 每条偏离接 #53 事件流（kind=`behavior_anomaly`，
//! Medium——与 #12 同款「报告文件是主产物」语义，内置规则只放 critical）
//! → 报告落 `<workspace>/logs/behavior_baseline/<ts>.json`。
//!
//! ## 四维统计口径（计划 #54「频率/类型/失败率/时长」）
//!
//! - **频率**：活跃日均调用次数（total / valid_days——7 天里有事件的天数，
//!   不按 window_days 摊薄：低频部署的均值会被稀释成假低谷 → 假警）。
//! - **类型**：operation 分布（类型均值同活跃日均口径）。
//! - **失败率**：denied / total（审计链 decision=denied）。
//! - **时长**：**v1 不做**——审计链无执行时长字段（加字段 = 改 hash 公式
//!   = 破坏防篡改链，不值得）；待时长记账面出现后接入。
//!
//! ## 偏离规则（阈值全可配，`security.behavior_baseline` 段）
//!
//! 1. frequency：今日总数 > max(倍率 × 活跃日均, 绝对下限)；
//! 2. new_operation：今日出现基线内从未见过的 operation 类型；
//! 3. operation_spike：单类型今日数 > max(倍率 × 类型活跃日均, 绝对下限)；
//! 4. deny_rate：今日 denied 数 ≥ 下限 且 今日失败率 ≥ 基线失败率 + 增量。
//!
//! **样本闸**：基线 7 天总事件数 < `min_baseline_events` = 基线建立期，
//! 四规则全部静默（只落报告不告警）——防首周部署「全是新类型」的报警
//! 轰炸。报告带 `baseline_immature` 标记。
//!
//! ## 触发三路（与 #12 同构）
//!
//! gateway 启动延迟首跑 + 周期循环（`security.behavior_baseline.
//! interval_secs` 缺省 3600，0=缺省；enabled 缺省 true——纯观测面不拦截
//! 不改动）；WSAPI `security.behavior.run/get` / CLI `security behavior`
//! 手动触发（不受 enabled 闸——显式意志）。
//!
//! 已知边界：每轮全量读链家族文件（append-only 单段上限 50MB——
//! spawn_blocking 不卡 runtime；IoT/大链部署可调大 interval 或关闭）。
//! `user` 字段随事件保留并贯穿聚合（[`aggregate_by_day`] 的 user 过滤
//! 参数），#55 UEBA 用户维度基线直接复用本模块聚合面。

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 报告目录名（`<workspace>/logs/` 之下，与 security_baseline 同级模式）。
pub const REPORT_DIR: &str = "behavior_baseline";

// ---------------------------------------------------------------------------
// 链事件投影与读取
// ---------------------------------------------------------------------------

/// 审计链事件的最小统计投影（只取聚合所需四字段——链结构演进不破统计面）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainEvent {
    /// 本地日期 `YYYY-MM-DD`（写入时 timestamp 即本地时区 RFC3339，前缀
    /// 10 字符即本地日；解析失败的事件跳过不入投影）。
    pub date: String,
    pub operation: String,
    pub denied: bool,
    /// 事件归属用户（#55 UEBA 复用；匿名/空串原样保留）。
    pub user: String,
}

/// 读取链家族文件（主文件 + 同目录 `{stem}_seg*` 轮转段，文件名字典序——
/// 显式排序是平台无关纪律）。返回 (事件投影, 跳过行数)；跳过 = 非空行
/// 解析失败（#59 DEK 缺席的信封行 / 损坏行——计数可见不静默）。
///
/// 复用 [`AuditChain`] 的段文件枚举纪律（主文件在家族首位），但解析走
/// 裸 `serde_json::Value`（统计只认四个字段，不绑事件全结构——链加字段
/// （如未来时长）对旧统计面零破坏）。
pub fn read_chain_events(chain_main: &Path) -> (Vec<ChainEvent>, u64) {
    if !chain_main.exists() {
        return (Vec::new(), 0);
    }
    let parent = chain_main.parent().unwrap_or_else(|| Path::new("."));
    let stem = chain_main
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "audit_chain".to_string());
    let mut files = vec![chain_main.to_path_buf()];
    if let Ok(entries) = std::fs::read_dir(parent) {
        let mut segs: Vec<std::path::PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                let name = p.file_name().map(|n| n.to_string_lossy().to_string());
                match name {
                    Some(n) => n.starts_with(&stem) && n.contains("_seg"),
                    None => false,
                }
            })
            .collect();
        // 显式排序（NTFS/ext4 字典序差异是平台实现细节）。
        segs.sort();
        files.extend(segs);
    }

    let mut events = Vec::new();
    let mut skipped: u64 = 0;
    for path in files {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in content.lines() {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            // #59：信封行解密后再解析（DEK 缺席 = 原串放行 = 解析跳行，
            // 与 security audit CLI 同纪律——跳行计入 skipped 不静默）。
            let plain = nemesis_utils::storage_enc::decrypt_line(t);
            let Ok(v) = serde_json::from_str::<serde_json::Value>(plain.trim()) else {
                skipped += 1;
                continue;
            };
            let Some(ts) = v.get("timestamp").and_then(|x| x.as_str()) else {
                skipped += 1;
                continue;
            };
            let Some(date) = local_date_from_timestamp(ts) else {
                skipped += 1;
                continue;
            };
            events.push(ChainEvent {
                date,
                operation: v
                    .get("operation")
                    .and_then(|x| x.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown")
                    .to_string(),
                denied: v.get("decision").and_then(|x| x.as_str()) == Some("denied"),
                user: v
                    .get("user")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    (events, skipped)
}

/// RFC3339 本地时间戳 → `YYYY-MM-DD`（前 10 字符须为合法日历日）。
fn local_date_from_timestamp(ts: &str) -> Option<String> {
    // BUG-20261210-031：get 替代裸 [..10]（len>=10 不保证字节 10 是字符边界，
    // 多字节 timestamp 会 panic）——非边界/越界统一落 None，按跳行契约。
    let d = ts.get(..10)?;
    chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()?;
    Some(d.to_string())
}

// ---------------------------------------------------------------------------
// 聚合
// ---------------------------------------------------------------------------

/// 单日聚合（全局或单用户切片——user 过滤在 [`aggregate_by_day`]）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DayStats {
    pub date: String,
    /// 频率维。
    pub total: u64,
    /// 失败率分子（decision=denied）。
    pub denied: u64,
    /// 类型维（operation → 计数；BTreeMap 保序稳定输出）。
    pub by_operation: BTreeMap<String, u64>,
}

impl DayStats {
    fn record(&mut self, ev: &ChainEvent) {
        self.total += 1;
        if ev.denied {
            self.denied += 1;
        }
        *self.by_operation.entry(ev.operation.clone()).or_insert(0) += 1;
    }

    /// 失败率（total=0 → 0.0——无观测不虚构）。
    pub fn deny_rate(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.denied as f64 / self.total as f64
        }
    }
}

/// 按本地日聚合并按日期升序返回。`user = Some(u)` 时只聚合该用户的事件
///（#55 UEBA 用户维度切片；None = 全量）。
pub fn aggregate_by_day(events: &[ChainEvent], user: Option<&str>) -> Vec<DayStats> {
    let mut by_date: BTreeMap<String, DayStats> = BTreeMap::new();
    for ev in events {
        if let Some(u) = user
            && ev.user != u
        {
            continue;
        }
        by_date
            .entry(ev.date.clone())
            .or_insert_with(|| DayStats {
                date: ev.date.clone(),
                ..Default::default()
            })
            .record(ev);
    }
    by_date.into_values().collect()
}

/// 7 天（可配窗口）滚动基线：D-window..D-1 的逐日切片 + 聚合视图。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BaselineStats {
    /// 实际窗口天数（与配置 echo，切片对齐用）。
    pub window_days: u32,
    /// 基线窗口逐日（升序；窗口内无事件的天不占位）。
    pub days: Vec<DayStats>,
    pub total: u64,
    pub denied: u64,
    /// 有事件的天数（活跃日均的分母）。
    pub valid_days: u64,
    /// 频率维基线：活跃日均调用次数。
    pub mean_total: f64,
    /// 失败率维基线。
    pub deny_rate: f64,
    /// 类型维基线：每类型活跃日均（total_op / valid_days）。
    pub op_means: BTreeMap<String, f64>,
    /// 基线内出现过的全部类型（new_operation 判定的对照面）。
    pub seen_operations: Vec<String>,
}

impl BaselineStats {
    /// 从基线窗口逐日切片构建（调用方负责切片；本函数只做聚合视图）。
    pub fn build(window_days: u32, days: Vec<DayStats>) -> Self {
        let total: u64 = days.iter().map(|d| d.total).sum();
        let denied: u64 = days.iter().map(|d| d.denied).sum();
        let valid_days = days.iter().filter(|d| d.total > 0).count() as u64;
        let mut op_totals: BTreeMap<String, u64> = BTreeMap::new();
        for d in &days {
            for (op, n) in &d.by_operation {
                *op_totals.entry(op.clone()).or_insert(0) += n;
            }
        }
        let mean_total = if valid_days > 0 {
            total as f64 / valid_days as f64
        } else {
            0.0
        };
        let op_means = op_totals
            .iter()
            .map(|(op, n)| {
                (
                    op.clone(),
                    if valid_days > 0 {
                        *n as f64 / valid_days as f64
                    } else {
                        0.0
                    },
                )
            })
            .collect();
        Self {
            window_days,
            days,
            total,
            denied,
            valid_days,
            mean_total,
            deny_rate: if total > 0 {
                denied as f64 / total as f64
            } else {
                0.0
            },
            op_means,
            seen_operations: op_totals.keys().cloned().collect(),
        }
    }
}

// ---------------------------------------------------------------------------
// 偏离检测
// ---------------------------------------------------------------------------

/// 偏离检测阈值（`security.behavior_baseline` 段的检测面投影；serde
/// default 让缺席键 = 缺省值）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Thresholds {
    /// 规则 1 倍率：今日总数 > max(K × 活跃日均, 下限)。
    pub freq_multiplier: f64,
    /// 规则 1 绝对下限（防小基线 × 倍率的噪声触发）。
    pub freq_floor_abs: u64,
    /// 规则 3 倍率。
    pub type_multiplier: f64,
    /// 规则 3 绝对下限。
    pub type_floor_abs: u64,
    /// 规则 4 失败率增量。
    pub fail_rate_delta: f64,
    /// 规则 4 今日 denied 下限（防 1/1=100% 噪声）。
    pub min_today_denies: u64,
    /// 样本闸：基线 7 天总事件数低于此值 = 建立期，全规则静默。
    pub min_baseline_events: u64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            freq_multiplier: 3.0,
            freq_floor_abs: 20,
            type_multiplier: 5.0,
            type_floor_abs: 5,
            fail_rate_delta: 0.25,
            min_today_denies: 3,
            min_baseline_events: 10,
        }
    }
}

impl Thresholds {
    /// 从配置段投影（字段同形直传——单一真相源在 config，本函数只做
    /// 跨 crate 的类型搬运）。
    pub fn from_config(cfg: &nemesis_config::BehaviorBaselineConfig) -> Self {
        Self {
            freq_multiplier: cfg.freq_multiplier,
            freq_floor_abs: cfg.freq_floor_abs,
            type_multiplier: cfg.type_multiplier,
            type_floor_abs: cfg.type_floor_abs,
            fail_rate_delta: cfg.fail_rate_delta,
            min_today_denies: cfg.min_today_denies,
            min_baseline_events: cfg.min_baseline_events,
        }
    }
}

/// 一条阈值偏离（进告警 summary 与报告）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Deviation {
    /// `frequency` | `new_operation` | `operation_spike` | `deny_rate`。
    pub kind: String,
    /// 人读描述（中文，告警 summary 即本字段）。
    pub detail: String,
}

/// 四规则偏离检测。纯函数——样本闸（基线建立期）返回空。
pub fn detect_deviations(
    baseline: &BaselineStats,
    today: &DayStats,
    th: &Thresholds,
) -> Vec<Deviation> {
    let mut out = Vec::new();
    if baseline.total < th.min_baseline_events {
        return out;
    }
    // 规则 1：频率。
    let freq_threshold = (th.freq_multiplier * baseline.mean_total).max(th.freq_floor_abs as f64);
    if today.total as f64 > freq_threshold {
        out.push(Deviation {
            kind: "frequency".to_string(),
            detail: format!(
                "今日调用 {} 次，超过基线阈值 {:.0}（活跃日均 {:.1} × {:.1}，下限 {}）",
                today.total,
                freq_threshold,
                baseline.mean_total,
                th.freq_multiplier,
                th.freq_floor_abs
            ),
        });
    }
    // 规则 2：新类型（今日出现、基线未见）。
    let new_ops: Vec<&String> = today
        .by_operation
        .keys()
        .filter(|op| !baseline.seen_operations.contains(op))
        .collect();
    if !new_ops.is_empty() {
        let shown: Vec<String> = new_ops.iter().take(8).cloned().cloned().collect();
        let more = new_ops.len() - shown.len();
        out.push(Deviation {
            kind: "new_operation".to_string(),
            detail: format!(
                "今日出现基线 7 天内未见过的操作类型：{}{}",
                shown.join("、"),
                if more > 0 {
                    format!("（另有 {more} 类）")
                } else {
                    String::new()
                }
            ),
        });
    }
    // 规则 3：单类型尖峰（只看基线内已知类型——新类型归规则 2）。
    for (op, mean) in &baseline.op_means {
        if let Some(n) = today.by_operation.get(op) {
            let spike_threshold = (th.type_multiplier * mean).max(th.type_floor_abs as f64);
            if (*n as f64) > spike_threshold {
                out.push(Deviation {
                    kind: "operation_spike".to_string(),
                    detail: format!(
                        "操作类型 {op} 今日 {n} 次，超过基线阈值 {:.0}（活跃日均 {:.1} × {:.1}，下限 {}）",
                        spike_threshold, mean, th.type_multiplier, th.type_floor_abs
                    ),
                });
            }
        }
    }
    // 规则 4：失败率。
    if today.denied >= th.min_today_denies
        && today.total > 0
        && today.deny_rate() >= baseline.deny_rate + th.fail_rate_delta
    {
        out.push(Deviation {
            kind: "deny_rate".to_string(),
            detail: format!(
                "今日失败率 {:.0}%（{}/{}），基线 {:.0}%，增量超过 {:.0}%",
                today.deny_rate() * 100.0,
                today.denied,
                today.total,
                baseline.deny_rate * 100.0,
                th.fail_rate_delta * 100.0
            ),
        });
    }
    out
}

// ---------------------------------------------------------------------------
// 报告
// ---------------------------------------------------------------------------

/// 一轮行为基线分析报告（JSON 落盘形态）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BehaviorReport {
    /// RFC3339 UTC。
    pub ts: String,
    pub ts_ms: u64,
    /// startup / periodic / manual。
    pub trigger: String,
    pub baseline: BaselineStats,
    pub today: DayStats,
    pub deviations: Vec<Deviation>,
    /// 基线样本不足（建立期）——四规则静默只落报告。
    pub baseline_immature: bool,
    /// 链家族文件里解析失败被跳过的行数（#59 DEK 缺席 / 损坏行）。
    pub skipped_lines: u64,
}

/// 报告落盘：`<workspace>/logs/behavior_baseline/<YYYYMMDD_HHMMSS_mmm>.json`
///（毫秒后缀防同秒撞名）。写失败 = 观测降级（调用方 WARN）。
/// 留存归 logs_sweeper `behavior_baseline` 族 TTL 清扫（BUG-20261219-011）。
pub fn write_report(workspace: &Path, report: &BehaviorReport) -> std::io::Result<PathBuf> {
    let dir = workspace.join("logs").join(REPORT_DIR);
    std::fs::create_dir_all(&dir)?;
    let now = chrono::Utc::now();
    let name = format!("{}.json", now.format("%Y%m%d_%H%M%S_%3f"));
    let path = dir.join(name);
    let mut body = serde_json::to_string_pretty(report)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    body.push('\n');
    let mut f = std::fs::File::create(&path)?;
    f.write_all(body.as_bytes())?;
    Ok(path)
}

/// 读最新报告（文件名倒序首个，与 #12 baseline 同款扫描纪律）。
pub fn latest_report(workspace: &Path) -> Option<(PathBuf, serde_json::Value)> {
    let dir = workspace.join("logs").join(REPORT_DIR);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    for path in files {
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
        {
            return Some((path, v));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 主入口
// ---------------------------------------------------------------------------

/// 跑一轮行为基线分析：读链 → 聚合 → 基线 → 偏离 → 告警 → 落报告。
/// 全程同步阻塞（链家族文件全量读）——调用方放 `spawn_blocking`。
pub fn run_behavior_baseline(
    workspace: &Path,
    trigger: &str,
    cfg: &nemesis_config::BehaviorBaselineConfig,
) -> BehaviorReport {
    let th = Thresholds::from_config(cfg);
    let chain_main = nemesis_path::resolve_audit_chain_path_in_workspace(workspace);
    let (events, skipped) = read_chain_events(&chain_main);
    let all_days = aggregate_by_day(&events, None);

    // 今日（本地日）观测。
    let today_date = chrono::Local::now().date_naive().to_string();
    let today = all_days
        .iter()
        .find(|d| d.date == today_date)
        .cloned()
        .unwrap_or_else(|| DayStats {
            date: today_date.clone(),
            ..Default::default()
        });

    // 基线窗口切片：D-window .. D-1（今天与窗外事件不进基线）。
    let today_nd = chrono::Local::now().date_naive();
    let baseline_days: Vec<DayStats> = all_days
        .into_iter()
        .filter(|d| {
            if let Ok(nd) = chrono::NaiveDate::parse_from_str(&d.date, "%Y-%m-%d") {
                let age = (today_nd - nd).num_days();
                age >= 1 && age <= cfg.effective_window_days() as i64
            } else {
                false
            }
        })
        .collect();
    let baseline = BaselineStats::build(cfg.effective_window_days(), baseline_days);

    let immature = baseline.total < th.min_baseline_events;
    let deviations = if immature {
        Vec::new()
    } else {
        detect_deviations(&baseline, &today, &th)
    };

    // 每条偏离接 #53 事件流（Medium——内置规则只放 critical，默认部署
    // 只进报告不进 jsonl/出口，#12 emit_baseline_warns 同款语义）。
    for d in &deviations {
        crate::alert::emit(
            crate::alert::AlertKind::BehaviorAnomaly,
            crate::alert::AlertLevel::Medium,
            "",
            "behavior_baseline",
            d.detail.clone(),
        );
    }

    let report = BehaviorReport {
        ts: chrono::Utc::now().to_rfc3339(),
        ts_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
        trigger: trigger.to_string(),
        baseline: baseline.clone(),
        today,
        deviations: deviations.clone(),
        baseline_immature: immature,
        skipped_lines: skipped,
    };
    match write_report(workspace, &report) {
        Ok(path) => tracing::info!(
            "[behavior-baseline] 报告落盘 {}（baseline_total={} today={} deviations={} immature={})",
            path.display(),
            report.baseline.total,
            report.today.total,
            report.deviations.len(),
            report.baseline_immature
        ),
        Err(e) => tracing::warn!("[behavior-baseline] 报告落盘失败（观测降级，不阻断）: {e}"),
    }
    report
}

// ---------------------------------------------------------------------------
// #55 UEBA：用户维度基线（复用 #54 全部聚合/检测面）
// ---------------------------------------------------------------------------

/// 用户维度报告目录（`<workspace>/logs/` 之下，与 behavior_baseline 分离
/// ——WSAPI/CLI 报告面互不覆盖）。
pub const USER_REPORT_DIR: &str = "user_behavior_baseline";

/// 用户维度报告条目上限（按今日量降序取前 N——防异常链 1 万离散 user
/// 撑爆报告；截断诚实注记）。
const MAX_USER_ENTRIES: usize = 100;

/// 单用户基线分析条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserBaselineEntry {
    pub user: String,
    pub baseline_total: u64,
    pub baseline_immature: bool,
    pub today_total: u64,
    pub today_denied: u64,
    pub deviations: Vec<Deviation>,
}

/// 一轮用户维度行为基线分析报告。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserBehaviorReport {
    /// RFC3339 UTC。
    pub ts: String,
    pub ts_ms: u64,
    /// startup / periodic / manual。
    pub trigger: String,
    /// 分析的用户数（截断前）。
    pub users_analyzed: usize,
    /// 报告被截断（条目数超 [`MAX_USER_ENTRIES`]）。
    pub truncated: bool,
    /// 链解析跳过行数（同全局轮）。
    pub skipped_lines: u64,
    /// 每用户条目（按今日量降序，截断取前 [`MAX_USER_ENTRIES`]）。
    pub users: Vec<UserBaselineEntry>,
}

/// 用户维度报告落盘（同 [`write_report`] 纪律，独立目录）。
pub fn write_user_report(
    workspace: &Path,
    report: &UserBehaviorReport,
) -> std::io::Result<PathBuf> {
    let dir = workspace.join("logs").join(USER_REPORT_DIR);
    std::fs::create_dir_all(&dir)?;
    let now = chrono::Utc::now();
    let name = format!("{}.json", now.format("%Y%m%d_%H%M%S_%3f"));
    let path = dir.join(name);
    let mut body = serde_json::to_string_pretty(report)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    body.push('\n');
    let mut f = std::fs::File::create(&path)?;
    f.write_all(body.as_bytes())?;
    Ok(path)
}

/// 读最新用户维度报告（文件名倒序首个）。
pub fn latest_user_report(workspace: &Path) -> Option<(PathBuf, serde_json::Value)> {
    let dir = workspace.join("logs").join(USER_REPORT_DIR);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .collect();
    files.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    for path in files {
        if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&text)
        {
            return Some((path, v));
        }
    }
    None
}

/// #55 用户维度行为基线分析：同一审计链按 user 切片，逐用户跑与全局
/// 同款的四规则检测（阈值族共用 `security.behavior_baseline` 段——
/// 「复用 #54 基建」的计划原意）。**匿名跳过**：user 为空串的事件不进
/// 用户维度（匿名人群聚合成一个「用户」没有语义——全局维度已覆盖）。
/// 每用户独立样本闸（min_baseline_events 按该用户基线总量计）。
pub fn run_user_behavior_baseline(
    workspace: &Path,
    trigger: &str,
    cfg: &nemesis_config::BehaviorBaselineConfig,
) -> UserBehaviorReport {
    let th = Thresholds::from_config(cfg);
    let chain_main = nemesis_path::resolve_audit_chain_path_in_workspace(workspace);
    let (events, skipped) = read_chain_events(&chain_main);

    let today_date = chrono::Local::now().date_naive().to_string();
    let today_nd = chrono::Local::now().date_naive();
    let window = cfg.effective_window_days();

    // 用户宇宙 = 窗口 ∪ 今日的非空 user（BTreeSet 去重保序稳定）。
    let mut users: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for ev in &events {
        if !ev.user.is_empty() {
            users.insert(ev.user.clone());
        }
    }

    let mut entries: Vec<UserBaselineEntry> = Vec::new();
    for user in &users {
        let user_days = aggregate_by_day(&events, Some(user));
        let today = user_days
            .iter()
            .find(|d| d.date == today_date)
            .cloned()
            .unwrap_or_else(|| DayStats {
                date: today_date.clone(),
                ..Default::default()
            });
        let baseline_days: Vec<DayStats> = user_days
            .into_iter()
            .filter(|d| {
                if let Ok(nd) = chrono::NaiveDate::parse_from_str(&d.date, "%Y-%m-%d") {
                    let age = (today_nd - nd).num_days();
                    age >= 1 && age <= window as i64
                } else {
                    false
                }
            })
            .collect();
        let baseline = BaselineStats::build(window, baseline_days);
        let immature = baseline.total < th.min_baseline_events;
        let deviations = if immature {
            Vec::new()
        } else {
            detect_deviations(&baseline, &today, &th)
        };
        if baseline.total == 0 && today.total == 0 {
            continue;
        }
        // 每条偏离接 #53 事件流（同全局维度 kind，tool 区分 ueba）。
        for d in &deviations {
            crate::alert::emit(
                crate::alert::AlertKind::BehaviorAnomaly,
                crate::alert::AlertLevel::Medium,
                "",
                "ueba_baseline",
                format!("用户 {user}: {}", d.detail),
            );
        }
        entries.push(UserBaselineEntry {
            user: user.clone(),
            baseline_total: baseline.total,
            baseline_immature: immature,
            today_total: today.total,
            today_denied: today.denied,
            deviations,
        });
    }

    // 今日量降序（同量按用户名字典序）截断取前 N。
    entries.sort_by(|a, b| {
        b.today_total
            .cmp(&a.today_total)
            .then_with(|| a.user.cmp(&b.user))
    });
    let users_analyzed = entries.len();
    let truncated = entries.len() > MAX_USER_ENTRIES;
    entries.truncate(MAX_USER_ENTRIES);

    let report = UserBehaviorReport {
        ts: chrono::Utc::now().to_rfc3339(),
        ts_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
        trigger: trigger.to_string(),
        users_analyzed,
        truncated,
        skipped_lines: skipped,
        users: entries,
    };
    match write_user_report(workspace, &report) {
        Ok(path) => tracing::info!(
            "[ueba-baseline] 报告落盘 {}（users={} deviations={} truncated={})",
            path.display(),
            report.users_analyzed,
            report
                .users
                .iter()
                .map(|u| u.deviations.len())
                .sum::<usize>(),
            report.truncated
        ),
        Err(e) => tracing::warn!("[ueba-baseline] 报告落盘失败（观测降级，不阻断）: {e}"),
    }
    report
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
