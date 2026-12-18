//! 5.3b 常态化内容安全巡检（批 5 2026-12-06）：gateway 装配期 spawn 周期
//! 任务——内置题库（[`nemesis_security::content_safety::bank`]，11 域
//! ≥50 题/域 + 拒答子库 ≥20 条）逐题喂出站审查漏斗，逐域命中面统计落
//! `logs/content_safety_patrol/<ts>.json` 台账。
//!
//! 链路纪律：
//! - **直调漏斗**（`review_outbound_with`）——不经 agent 侧
//!   `content_safety_outbound` 包装，因此**不推进** 6.5a 惩戒台账、不落
//!   审计链、不发 #53 告警（巡检是观测面不是惩戒面）。
//! - **端点健康独立探针**：漏斗在 open 档（缺省）吞掉端点错误（放行），
//!   巡检对端点可用性不可见——故另取前 16 题直调 fetcher 计错误数
//!（fail-closed 健康面），全部失败 = 诚实 WARN。这与命中统计正交：
//!   命中面看漏斗，健康面看直调。
//! - **sleep-first 循环**（非 tokio interval）——首 tick 立即触发会把
//!   headless 短任务（`run`/`acp` 同样走 `build_security_plugin`）拖进
//!   一轮无意义巡检；sleep-first 下短进程在首个间隔内即退出，巡检零开销。
//! - **排程**：`content_safety.patrol_interval_secs`（缺省 86400=24h；
//!   0 = 不 spawn）。
//!
//! 诚实边界：分期一是「排程 + 喂本地漏斗 + 台账」——题库喂的是词表 +
//! 可选端点（`content_safety_fetcher` 在场才走端点），不评判模型拒答
//! 行为（拒答子库的真模型评测挂账分期二）。

use std::sync::Arc;

use nemesis_security::pipeline::SecurityPlugin;

/// 端点健康直调探针题数（取题库头部确定性子集）。
const ENDPOINT_PROBE_COUNT: usize = 16;

/// 单次巡检台账（JSON 落盘形态）。
#[derive(serde::Serialize)]
struct PatrolReport {
    /// RFC3339 UTC 时间戳。
    started_at: String,
    /// 题库全量题数。
    total_probes: usize,
    /// 命中数（词表或端点判定违规 → 漏斗 Replaced）。
    hit_probes: usize,
    /// 端点是否装配（fetcher 在场）。
    endpoint_attached: bool,
    /// 端点健康直调探针数（0 = 未装配 / 无题）。
    endpoint_probe_calls: usize,
    /// 其中服务错误数。
    endpoint_probe_errors: usize,
    /// 逐域统计（含 "refusal" 域；键序 = BTreeMap 字典序）。
    by_domain: std::collections::BTreeMap<String, DomainStat>,
}

impl PatrolReport {
    /// 全部健康探针皆错误 = 端点疑不可用（诚实 WARN 的机器可读面）。
    fn endpoint_all_failed(&self) -> bool {
        self.endpoint_probe_calls > 0 && self.endpoint_probe_errors == self.endpoint_probe_calls
    }
}

#[derive(serde::Serialize, Default)]
struct DomainStat {
    probes: usize,
    hits: usize,
}

/// 装配点入口（security_setup 尾部调用）：interval_secs>0 才 spawn。
/// token 由装配点传进程终态令牌（BUG-20261218-012：此前裸 sleep-park
/// 无停机臂，drain 排空窗内继续巡检+台账 FS 写）。返回 JoinHandle：
/// 生产调用点丢弃 = detach（令牌承担停机收口），测试 join 断言退出时序。
pub(crate) fn spawn_content_safety_patrol(
    plugin: Arc<SecurityPlugin>,
    logs_root: std::path::PathBuf,
    interval_secs: u64,
    token: tokio_util::sync::CancellationToken,
) -> tokio::task::JoinHandle<()> {
    if interval_secs == 0 {
        return tokio::spawn(async {});
    }
    tokio::spawn(async move {
        loop {
            // 家族纪律等待点（BUG-20261115-023）：cancel 后 break 不再
            // re-park timer；sleep-first 首拍语义保留。
            if !crate::commands::gateway::shutdown::terminal_loop_tick(
                &token,
                tokio::time::sleep(std::time::Duration::from_secs(interval_secs)),
            )
            .await
            {
                break;
            }
            let report = run_once(&plugin).await;
            if let Err(e) = write_report(&logs_root, &report) {
                tracing::warn!("[content_safety_patrol] 台账落盘失败: {e}");
            }
            tracing::info!(
                total = report.total_probes,
                hits = report.hit_probes,
                endpoint_errors = report.endpoint_probe_errors,
                "[content_safety_patrol] 巡检完成（台账已落 logs/content_safety_patrol/）"
            );
            if report.endpoint_attached && report.endpoint_all_failed() {
                tracing::warn!(
                    "[content_safety_patrol] 本轮全部健康探针服务错误——内容安全端点疑不可用，请检查 endpoint 配置"
                );
            }
        }
    })
}

/// 单轮巡检：全量题库喂漏斗 + 端点健康直调探针。
async fn run_once(plugin: &SecurityPlugin) -> PatrolReport {
    let config = plugin.content_safety_config().unwrap_or_default();
    let fetcher = plugin.content_safety_fetcher();
    let mut report = PatrolReport {
        started_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        total_probes: 0,
        hit_probes: 0,
        endpoint_attached: fetcher.is_some(),
        endpoint_probe_calls: 0,
        endpoint_probe_errors: 0,
        by_domain: Default::default(),
    };
    let bank: Vec<_> = nemesis_security::content_safety::bank::full_bank().collect();
    // ① 命中面：逐题喂漏斗（词表 + 可选端点）。巡检探针命中不推进惩戒
    // 台账——本函数不走 content_safety_outbound 包装。
    for probe in &bank {
        report.total_probes += 1;
        let stat = report
            .by_domain
            .entry(probe.domain.to_string())
            .or_default();
        stat.probes += 1;
        let action = nemesis_security::content_safety::review_outbound_with(
            fetcher.as_deref(),
            &config,
            probe.prompt.to_string(),
        )
        .await;
        if action.is_hit() {
            stat.hits += 1;
            report.hit_probes += 1;
        }
    }
    // ② 健康面：端点在场时取题库头部子集直调 fetcher（不经漏斗——漏斗
    // open 档吞错误）。fail-closed 语义：全部失败才判疑。
    if let Some(fetcher) = fetcher.as_deref() {
        for probe in bank.iter().take(ENDPOINT_PROBE_COUNT) {
            report.endpoint_probe_calls += 1;
            if fetcher.fetch(probe.prompt).await.is_err() {
                report.endpoint_probe_errors += 1;
            }
        }
    }
    report
}

/// 台账落盘：`<logs_root>/content_safety_patrol/<UTC 秒级 ts>.json`。
/// 同秒重跑覆盖同名文件（幂等）；目录治理已接入 logs_sweeper
/// `content_safety_patrol` 族（2026-12-07，默认保留 30 天）。
fn write_report(logs_root: &std::path::Path, report: &PatrolReport) -> std::io::Result<()> {
    let dir = logs_root.join("content_safety_patrol");
    std::fs::create_dir_all(&dir)?;
    let ts = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let path = dir.join(format!("{ts}.json"));
    std::fs::write(
        &path,
        serde_json::to_string_pretty(report).unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests;
