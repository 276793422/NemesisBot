//! Reflector - analyzes collected experiences and produces reflections.
//!
//! Performs simple statistical analysis (success rates, average durations,
//! error patterns) and generates a `Reflection` with insights, patterns
//! and recommendations. Supports:
//! - Stage 1: Statistical analysis (pure code, zero tokens)
//! - Stage 1.7: Closed-loop learning integration
//! - Stage 4: Cluster sharing integration
//!
//! Also provides disk operations for reflection reports: writing markdown
//! reports, cleaning old reports, and finding the latest report.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::TimeZone as _;
use uuid::Uuid;

use nemesis_types::forge::Reflection;

use crate::types::{CollectedExperience, ExperienceStats, ToolStats};

// ---------------------------------------------------------------------------
// Trace stats (Stage 1.5 / 1.7)
// ---------------------------------------------------------------------------

/// Conversation-level statistical analysis results.
#[derive(Debug, Clone, Default)]
pub struct TraceStats {
    /// Total number of traces analyzed.
    pub total_traces: usize,
    /// 含 ≥1 llm_turn 的轨迹数（eligible——avg_rounds /
    /// avg_tool_calls_per_round 只统计这些；低于 total_traces 的差值 =
    /// 窗口内旧轨迹（agent 未发 llm_turn 事件），报告诚实注记。
    pub traces_with_rounds: usize,
    /// Average number of rounds per conversation（eligible 轨迹的真
    /// llm_turn 计数均值；非 eligible 的旧轨迹不进分母）。
    pub avg_rounds: f64,
    /// Average tool calls per round（eligible 轨迹：tool_call 事件总数 /
    /// llm_turn 事件总数——效率的真实形态，取代同义反复的
    /// efficiency_score 假分）。
    pub avg_tool_calls_per_round: f64,
    /// Average duration in milliseconds（步级 duration_ms 池化均值）。
    pub avg_duration_ms: i64,
    /// Tool chain patterns detected.
    pub tool_chain_patterns: Vec<ToolChainPattern>,
    /// Retry patterns detected.
    pub retry_patterns: Vec<RetryPattern>,
    /// Summary of signals detected.
    pub signal_summary: HashMap<String, i32>,
}

/// A frequently occurring tool call sequence.
#[derive(Debug, Clone)]
pub struct ToolChainPattern {
    /// Chain description (e.g. "read_file->edit_file->exec").
    pub chain: String,
    /// Number of occurrences.
    pub count: i32,
    /// Average rounds for this chain（A2：该链所在轨迹的真实 llm_turn
    /// 均值——不再拿出现次数伪造）。
    pub avg_rounds: f64,
    /// Success rate [0, 1].
    pub success_rate: f64,
}

/// A tool that failed at least once（A3：retry_count → error_count 改名
/// ——统计的是失败步数，不是「重试」次数；旧名暗示了从未实现的
/// 「同轨迹失败后再成功」配对逻辑）。
#[derive(Debug, Clone)]
pub struct RetryPattern {
    /// Tool name.
    pub tool_name: String,
    /// Number of failed steps（eligible 轨迹内该工具失败步计数）。
    pub error_count: i32,
    /// Success rate after retry [0, 1].
    pub success_rate: f64,
}

/// Reflection report data.
#[derive(Debug, Clone)]
pub struct ReflectionReport {
    /// Report date (YYYY-MM-DD).
    pub date: String,
    /// Analysis period.
    pub period: String,
    /// Focus area.
    pub focus: String,
    /// Statistical analysis results.
    pub stats: ReflectionStats,
    /// LLM-generated insights (if available).
    pub llm_insights: Option<String>,
    /// Conversation-level trace stats.
    pub trace_stats: Option<TraceStats>,
    /// Learning cycle result.
    pub learning_cycle: Option<nemesis_types::forge::LearningCycle>,
    /// 学习闭环开关状态（A5：Some = 报告头部渲染「学习闭环」行；
    /// None = 调用方未注入（如纯测试构造）不渲染）。
    pub learning_enabled: Option<bool>,
    /// 用户会话教训（批 D：userprofile 反思分流的 lesson 队列经 Forge
    /// 消费——主语=助手/LLM 的教训，**永不进用户画像注入面**；此处只
    /// 进反思报告留痕 + 语义分析提示词）。空 = 本轮无消费。
    pub user_lessons: Vec<String>,
    /// 用户否决/遗忘的归纳摘要（批 D veto 回传：userprofile events.jsonl
    /// veto/forget 行——语义分析的负样本注记，勿重提同类结论）。空 = 无。
    pub veto_notes: Vec<String>,
}

/// Statistical analysis results from experience data.
#[derive(Debug, Clone, Default)]
pub struct ReflectionStats {
    /// Total number of records.
    pub total_records: usize,
    /// Number of unique patterns.
    pub unique_patterns: usize,
    /// Average success rate across all patterns.
    pub avg_success_rate: f64,
    /// Top patterns by frequency.
    pub top_patterns: Vec<PatternInsight>,
    /// Patterns with low success rate.
    pub low_success: Vec<PatternInsight>,
    /// Tool frequency map.
    pub tool_frequency: HashMap<String, i32>,
}

/// Insight data for a tool usage pattern.
#[derive(Debug, Clone)]
pub struct PatternInsight {
    /// Tool name.
    pub tool_name: String,
    /// Frequency count.
    pub count: i32,
    /// Average duration in milliseconds.
    pub avg_duration_ms: i64,
    /// Success rate [0, 1].
    pub success_rate: f64,
    /// Improvement suggestion.
    pub suggestion: String,
}

/// Result of merging local and remote reflection reports.
#[derive(Debug, Clone)]
pub struct MergedInsights {
    /// Patterns from local analysis.
    pub local_patterns: Vec<PatternInsight>,
    /// Patterns from remote reports.
    pub remote_patterns: Vec<PatternInsight>,
    /// Merged (combined) patterns.
    pub merged_patterns: Vec<PatternInsight>,
    /// Tools present in both local and remote data, with remote count.
    pub common_tools: HashMap<String, i32>,
    /// Tools unique to remote reports.
    pub unique_remote_tools: Vec<String>,
}

// ---------------------------------------------------------------------------
// Reflector
// ---------------------------------------------------------------------------

/// The reflector analyzes a batch of collected experiences and produces
/// reflection reports.
// Clone（BUG-20261201-128）：forge 清理周期把清扫臂挪进 spawn_blocking，
// 需要 owned 值过 'static 闭包。手写 impl——parking_lot::RwLock 不实现
// Clone，锁内 Option<Arc> 读锁 clone 后装新锁（加性，无行为变化）。
impl Clone for Reflector {
    fn clone(&self) -> Self {
        Self {
            cluster_enabled: self.cluster_enabled,
            reflections_dir: self.reflections_dir.clone(),
            llm_caller: parking_lot::RwLock::new(self.llm_caller.read().clone()),
        }
    }
}

pub struct Reflector {
    /// Whether cluster sharing is enabled (Stage 4).
    cluster_enabled: bool,
    /// Directory for storing reflection report files.
    reflections_dir: PathBuf,
    /// LLM caller for semantic analysis (optional).
    /// Uses RwLock for interior mutability so set_provider can take &self.
    /// Uses Arc for shared ownership with other subsystems.
    llm_caller: parking_lot::RwLock<Option<Arc<dyn crate::reflector_llm::LLMCaller>>>,
}

impl Reflector {
    /// Create a new reflector with a default (empty) reflections directory.
    pub fn new() -> Self {
        Self {
            cluster_enabled: false,
            reflections_dir: PathBuf::new(),
            llm_caller: parking_lot::RwLock::new(None),
        }
    }

    /// Create a new reflector with cluster sharing enabled.
    pub fn with_cluster() -> Self {
        Self {
            cluster_enabled: true,
            reflections_dir: PathBuf::new(),
            llm_caller: parking_lot::RwLock::new(None),
        }
    }

    /// Create a new reflector with an explicit reflections directory.
    pub fn with_reflections_dir(reflections_dir: PathBuf) -> Self {
        Self {
            cluster_enabled: false,
            reflections_dir,
            llm_caller: parking_lot::RwLock::new(None),
        }
    }

    /// Create a new reflector with both cluster sharing and reflections dir.
    pub fn with_cluster_and_dir(reflections_dir: PathBuf) -> Self {
        Self {
            cluster_enabled: true,
            reflections_dir,
            llm_caller: parking_lot::RwLock::new(None),
        }
    }

    /// Set cluster sharing enabled/disabled.
    pub fn set_cluster_enabled(&mut self, enabled: bool) {
        self.cluster_enabled = enabled;
    }

    /// Set the reflections directory for disk operations.
    pub fn set_reflections_dir(&mut self, dir: PathBuf) {
        self.reflections_dir = dir;
    }

    /// Set the LLM caller for semantic analysis.
    pub fn set_provider(&self, caller: Arc<dyn crate::reflector_llm::LLMCaller>) {
        tracing::info!("[Forge/Reflector] LLM provider set for semantic analysis");
        *self.llm_caller.write() = Some(caller);
    }

    /// Get a reference to the LLM caller (if set).
    pub fn llm_caller(
        &self,
    ) -> parking_lot::RwLockReadGuard<'_, Option<Arc<dyn crate::reflector_llm::LLMCaller>>> {
        self.llm_caller.read()
    }

    /// Compute aggregate statistics over a slice of collected experiences.
    pub fn analyze(&self, experiences: &[CollectedExperience]) -> ExperienceStats {
        let mut tool_data: HashMap<String, Vec<(bool, u64)>> = HashMap::new();
        let mut total_duration: u64 = 0;
        let mut success_count: usize = 0;

        for ce in experiences {
            let e = &ce.experience;
            total_duration += e.duration_ms;
            if e.success {
                success_count += 1;
            }
            tool_data
                .entry(e.tool_name.clone())
                .or_default()
                .push((e.success, e.duration_ms));
        }

        let total_count = experiences.len();
        let mut tool_counts: HashMap<String, ToolStats> = HashMap::new();
        for (name, records) in &tool_data {
            let count = records.len();
            let sc = records.iter().filter(|(s, _)| *s).count();
            let avg_dur = records.iter().map(|(_, d)| *d as f64).sum::<f64>() / count as f64;
            tool_counts.insert(
                name.clone(),
                ToolStats {
                    count,
                    success_count: sc,
                    avg_duration_ms: avg_dur,
                },
            );
        }

        ExperienceStats {
            total_count,
            success_count,
            failure_count: total_count - success_count,
            avg_duration_ms: if total_count > 0 {
                total_duration as f64 / total_count as f64
            } else {
                0.0
            },
            tool_counts,
        }
    }

    /// Generate a reflection report from the given experiences.
    ///
    /// This is a purely statistical / rule-based analysis. In a full
    /// implementation an LLM call would be made here for deeper semantic
    /// analysis.
    pub fn generate_reflection(&self, experiences: &[CollectedExperience]) -> Reflection {
        tracing::debug!(
            experience_count = experiences.len(),
            "[Forge/Reflector] Generating reflection from experiences"
        );
        let stats = self.analyze(experiences);

        let mut insights: Vec<String> = Vec::new();
        let mut patterns: Vec<String> = Vec::new();
        let mut recommendations: Vec<String> = Vec::new();

        if stats.total_count == 0 {
            insights.push("No experiences collected yet.".into());
            return self.build_reflection(insights, patterns, recommendations, &stats);
        }

        // Overall success rate insight
        let success_rate = stats.success_count as f64 / stats.total_count as f64 * 100.0;
        insights.push(format!(
            "Overall success rate: {:.1}% ({}/{})",
            success_rate, stats.success_count, stats.total_count
        ));

        // Average duration insight
        insights.push(format!(
            "Average tool call duration: {:.1}ms",
            stats.avg_duration_ms
        ));

        // Per-tool analysis
        for (tool_name, ts) in &stats.tool_counts {
            let tool_sr = if ts.count > 0 {
                ts.success_count as f64 / ts.count as f64 * 100.0
            } else {
                0.0
            };

            // Pattern: tools with low success rate
            if tool_sr < 50.0 && ts.count >= 3 {
                patterns.push(format!(
                    "Tool '{}' has low success rate ({:.1}%) over {} calls",
                    tool_name, tool_sr, ts.count
                ));
                recommendations.push(format!(
                    "Investigate failures in tool '{}' and consider adding error handling or fallbacks.",
                    tool_name
                ));
            }

            // Pattern: tools that are slow
            if ts.avg_duration_ms > 5000.0 && ts.count >= 2 {
                patterns.push(format!(
                    "Tool '{}' is consistently slow (avg {:.0}ms)",
                    tool_name, ts.avg_duration_ms
                ));
                recommendations.push(format!(
                    "Consider optimizing or caching results for tool '{}'.",
                    tool_name
                ));
            }

            // Pattern: frequently used tools
            if ts.count >= 5 {
                patterns.push(format!(
                    "Tool '{}' is frequently used ({}) times",
                    tool_name, ts.count
                ));
            }
        }

        // General recommendations
        if stats.failure_count > 0 && success_rate < 80.0 {
            recommendations.push(
                "Overall success rate is below 80%. Review error logs for common failure modes."
                    .into(),
            );
        }

        if insights.len() == 1 {
            // Only the generic success-rate insight; nothing more to say.
            insights.push("All tools performing within normal parameters.".into());
        }

        self.build_reflection(insights, patterns, recommendations, &stats)
    }

    /// Perform Stage 1.5/1.7 trace analysis.
    ///
    /// 缺陷整改批次 A1/A2/A3：改读 TraceStore 真轨迹
    /// （`build_conversation_traces` 产物），不再拿 experiences 按
    /// session_key 数数冒充会话级统计。指标只统计含 ≥1 llm_turn 的
    /// 轨迹（eligible）——旧轨迹无 llm_turn 事件，混算会把 0 轮灌进
    /// 分母；报告层对差值诚实注记「数据不足」。
    pub fn analyze_traces(
        &self,
        traces: &[crate::monitor::ConversationTrace],
        learning_cycle: Option<&nemesis_types::forge::LearningCycle>,
    ) -> TraceStats {
        if traces.is_empty() {
            return TraceStats::default();
        }

        let mut stats = TraceStats::default();
        stats.total_traces = traces.len();

        // eligible = 含 ≥1 llm_turn 的轨迹（D2 语义：total_rounds 即
        // llm_turn 计数）。
        let eligible: Vec<&crate::monitor::ConversationTrace> =
            traces.iter().filter(|t| t.total_rounds > 0).collect();
        stats.traces_with_rounds = eligible.len();

        if !eligible.is_empty() {
            let total_rounds: f64 = eligible.iter().map(|t| t.total_rounds as f64).sum();
            stats.avg_rounds = total_rounds / eligible.len() as f64;

            let total_tool_calls: usize = eligible.iter().map(|t| t.tool_steps.len()).sum();
            stats.avg_tool_calls_per_round = total_tool_calls as f64 / total_rounds.max(1.0);

            // 步级时长池化（同语义：轨迹级 span 会被长会话拉爆）。
            let total_step_ms: i64 = eligible
                .iter()
                .flat_map(|t| t.tool_steps.iter())
                .map(|s| s.duration_ms)
                .sum();
            let total_steps: usize = eligible.iter().map(|t| t.tool_steps.len()).sum();
            if total_steps > 0 {
                stats.avg_duration_ms = total_step_ms / total_steps as i64;
            }
        }

        // 工具链模式：eligible 轨迹内 3 连续步滑窗。avg_rounds 填真值
        // （A2）——该链所在轨迹的真实 llm_turn 均值，替换 `*count as f64`
        // 伪造；success_rate = 全 ok 窗口 / 窗口总数。
        let mut chain_counts: HashMap<String, (i32, i32, f64)> = HashMap::new(); // (count, all-ok, rounds_sum)
        for t in &eligible {
            if t.tool_steps.len() < 3 {
                continue;
            }
            for w in t.tool_steps.windows(3) {
                let chain = format!("{}->{}->{}", w[0].tool_name, w[1].tool_name, w[2].tool_name);
                let entry = chain_counts.entry(chain).or_insert((0, 0, 0.0));
                entry.0 += 1;
                if w.iter().all(|s| s.ok) {
                    entry.1 += 1;
                }
                entry.2 += t.total_rounds as f64;
            }
        }
        for (chain, (count, all_ok, rounds_sum)) in &chain_counts {
            stats.tool_chain_patterns.push(ToolChainPattern {
                chain: chain.clone(),
                count: *count,
                avg_rounds: if *count > 0 {
                    rounds_sum / *count as f64
                } else {
                    0.0
                },
                success_rate: if *count > 0 {
                    *all_ok as f64 / *count as f64
                } else {
                    0.0
                },
            });
        }
        // count 平局按 chain 字典序决胜——chain_counts 底座 HashMap 迭代序
        // 进程随机，stable sort 平局保留随机前序，truncate(5) 后名单成员漂移
        // （BUG-20261230-002 同族）。
        stats
            .tool_chain_patterns
            .sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.chain.cmp(&b.chain)));
        stats.tool_chain_patterns.truncate(5);

        // 失败模式（A3 改名 error_count）：eligible 轨迹内每工具失败步
        // 计数；success_rate = (total - errors) / total。
        let mut tool_counts: HashMap<String, (i32, i32)> = HashMap::new(); // (total, errors)
        for t in &eligible {
            for s in &t.tool_steps {
                let entry = tool_counts.entry(s.tool_name.clone()).or_insert((0, 0));
                entry.0 += 1;
                if !s.ok {
                    entry.1 += 1;
                }
            }
        }
        for (tool, (total, errors)) in &tool_counts {
            if *total >= 2 && *errors > 0 {
                stats.retry_patterns.push(RetryPattern {
                    tool_name: tool.clone(),
                    error_count: *errors,
                    success_rate: (*total - *errors) as f64 / *total as f64,
                });
            }
        }
        // error_count 平局按 tool_name 字典序决胜（同上，HashMap 底座；
        // BUG-20261230-002 同族）。
        stats.retry_patterns.sort_by(|a, b| {
            b.error_count
                .cmp(&a.error_count)
                .then_with(|| a.tool_name.cmp(&b.tool_name))
        });
        stats.retry_patterns.truncate(5);

        // Stage 1.7: Integrate learning cycle data
        if let Some(cycle) = learning_cycle {
            stats.signal_summary.insert(
                "learning_patterns_found".to_string(),
                cycle.patterns_found as i32,
            );
            stats.signal_summary.insert(
                "learning_actions_taken".to_string(),
                cycle.actions_taken as i32,
            );
        }

        stats
    }

    /// 反思报告 Period 标签的单一真相源（A4，2026-11-14 缺陷整改批次）。
    ///
    /// 三个反思入口（`run_reflection_cycle` / Dashboard 手动反思 / CLI
    /// `forge reflect`）同源渲染实际数据窗口（最近 N 条 + 首末时间戳），
    /// 不再各自硬编码 "today"——period 在 report 里是纯展示标签
    ///（experiences 已由调用方整批读入，不经 filter_by_period 过滤），
    /// 必须反映数据真实覆盖面。
    pub fn compute_reflection_period(experiences: &[CollectedExperience]) -> String {
        if experiences.is_empty() {
            return "empty".to_string();
        }
        let first = experiences[0].experience.timestamp.as_str();
        let last = experiences[experiences.len() - 1]
            .experience
            .timestamp
            .as_str();
        format!(
            "最近 {} 条：{} ~ {}",
            experiences.len(),
            first.get(..19).unwrap_or(first),
            last.get(..19).unwrap_or(last)
        )
    }

    /// Perform full reflection cycle (Stages 1-4).
    ///
    /// Stage 1: Statistical analysis
    /// Stage 1.5: Trace analysis
    /// Stage 1.7: Learning engine integration
    /// Stage 4: Cluster sharing (if enabled)
    ///
    /// `traces`：TraceStore 真轨迹（A1——调用方经
    /// `build_conversation_traces` 构建；空切片 = 反思报告不带 Trace
    /// Analysis 段，而非拿 experiences 冒充）。
    pub fn reflect(
        &self,
        experiences: &[CollectedExperience],
        traces: &[crate::monitor::ConversationTrace],
        learning_cycle: Option<&nemesis_types::forge::LearningCycle>,
        period: &str,
        focus: &str,
        user_lessons: &[String],
        negative_notes: &[String],
    ) -> ReflectionReport {
        // Stage 1: Statistical analysis
        let stats = self.statistical_analysis(experiences);

        // Stage 1.5: Trace analysis（真轨迹数据源）
        let trace_stats = if !traces.is_empty() {
            Some(self.analyze_traces(traces, learning_cycle))
        } else {
            None
        };

        // Stage 4: Cluster sharing integration
        if self.cluster_enabled {
            tracing::info!(
                "[Reflector] Stage 4: Cluster sharing enabled, report will be shared after generation"
            );
        }

        ReflectionReport {
            date: chrono::Local::now().format("%Y-%m-%d").to_string(),
            period: period.to_string(),
            focus: focus.to_string(),
            stats,
            llm_insights: None,
            trace_stats,
            learning_cycle: learning_cycle.cloned(),
            learning_enabled: None,
            user_lessons: user_lessons.to_vec(),
            veto_notes: negative_notes.to_vec(),
        }
    }

    /// Perform full reflection cycle with LLM semantic analysis (Stage 4 LLM).
    ///
    /// This mirrors Go's `Reflector.Reflect()` which calls `semanticAnalysis()`
    /// when a provider is available. The synchronous stages (1-3) run first,
    /// then LLM is invoked asynchronously for semantic insights.
    ///
    /// `max_tokens`：语义分析请求的输出预算（思考系模型思考 token 计入
    /// max_tokens，None=provider 默认会间歇烧穿——生产调用方传
    /// [`crate::reflector_llm::AUX_FORGE_MAX_TOKENS`]；测试可传 None）。
    pub async fn reflect_with_llm(
        &self,
        experiences: &[CollectedExperience],
        traces: &[crate::monitor::ConversationTrace],
        artifacts: &[crate::types::Artifact],
        learning_cycle: Option<&nemesis_types::forge::LearningCycle>,
        period: &str,
        focus: &str,
        max_tokens: Option<i64>,
        user_lessons: &[String],
        negative_notes: &[String],
    ) -> ReflectionReport {
        let mut report = self.reflect(
            experiences,
            traces,
            learning_cycle,
            period,
            focus,
            user_lessons,
            negative_notes,
        );

        // Stage 4 LLM: Semantic analysis (if provider available).
        // Clone the Arc inside the lock and drop the guard before awaiting —
        // the parking_lot read guard must not cross the LLM call.
        let caller = self.llm_caller.read().clone();
        if let Some(caller) = caller {
            match crate::reflector_llm::semantic_analysis(
                caller.as_ref(),
                &report.stats,
                artifacts,
                report.trace_stats.as_ref(),
                report.learning_cycle.as_ref(),
                max_tokens,
                user_lessons,
                negative_notes,
            )
            .await
            {
                Ok(insights) => {
                    tracing::info!(
                        len = insights.len(),
                        "[Reflector] LLM semantic analysis completed"
                    );
                    report.llm_insights = Some(insights);
                }
                Err(e) => {
                    tracing::warn!(error = %e, "[Reflector] LLM semantic analysis failed, skipping");
                }
            }
        }

        report
    }

    /// Perform statistical analysis on collected experiences and return
    /// structured reflection stats.
    pub fn statistical_analysis(&self, experiences: &[CollectedExperience]) -> ReflectionStats {
        let mut stats = ReflectionStats {
            tool_frequency: HashMap::new(),
            ..Default::default()
        };

        let mut tool_data: HashMap<String, (i32, i64, i32, i32)> = HashMap::new(); // (count, total_duration, successes, failures)
        let mut total_rate = 0.0f64;
        let mut total_weighted = 0i32;

        for ce in experiences {
            let e = &ce.experience;
            stats.total_records += 1;
            *stats.tool_frequency.entry(e.tool_name.clone()).or_insert(0) += 1;

            let entry = tool_data.entry(e.tool_name.clone()).or_insert((0, 0, 0, 0));
            entry.0 += 1;
            entry.1 += e.duration_ms as i64;
            if e.success {
                entry.2 += 1;
                total_rate += 1.0;
            } else {
                entry.3 += 1;
            }
            total_weighted += 1;
        }

        stats.unique_patterns = tool_data.len();

        if stats.total_records > 0 {
            stats.avg_success_rate = total_rate / total_weighted as f64;
        }

        // Build top patterns (sorted by count)。count 平局按工具名字典序决胜
        // ——tool_data 底座 HashMap 迭代序进程随机，take(10) 后名单成员漂移
        // （BUG-20261230-002 同族）。
        let mut sorted_tools: Vec<_> = tool_data.iter().collect();
        sorted_tools.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(b.0)));

        for (tool, (count, total_dur, successes, _)) in sorted_tools.iter().take(10) {
            let sr = if *count > 0 {
                *successes as f64 / *count as f64
            } else {
                0.0
            };
            stats.top_patterns.push(PatternInsight {
                tool_name: (*tool).clone(),
                count: *count,
                avg_duration_ms: *total_dur / *count as i64,
                success_rate: sr,
                suggestion: self.generate_suggestion(*count, sr),
            });
        }

        // Low success patterns (success rate < 0.7)
        for (tool, (count, total_dur, successes, _)) in &tool_data {
            let sr = if *count > 0 {
                *successes as f64 / *count as f64
            } else {
                0.0
            };
            if sr < 0.7 && *count >= 3 {
                stats.low_success.push(PatternInsight {
                    tool_name: tool.clone(),
                    count: *count,
                    avg_duration_ms: total_dur / *count as i64,
                    success_rate: sr,
                    suggestion:
                        "Low success rate - investigate failure causes and improve error handling"
                            .to_string(),
                });
            }
        }

        stats
    }

    /// Resolve a period string to a cutoff timestamp.
    ///
    /// Supported values: "today", "week", "all" (default: "today").
    /// Returns `None` for "all" (meaning no time filter).
    ///
    /// `today` 分支此前把 naive 本地午夜 `.and_utc()` 误贴
    /// UTC 偏移（东八区 = 实际截到昨天 16:00），与 filter_by_period 的字符
    /// 串序比较凑成「双重 bug 相消」才表现为正确（本地日期段 >= 今天）。
    /// 两侧同时修正：截止点带真实本地偏移，比较走时刻解析（与
    /// trace_store::read_since 同一形态），未来任何一侧单独变动不再静默
    /// 破坏语义。
    pub fn resolve_period(period: &str) -> Option<String> {
        let local_midnight_rfc3339 = || {
            let now = chrono::Local::now();
            let naive = now.date_naive().and_hms_opt(0, 0, 0).unwrap_or_default();
            match chrono::Local.from_local_datetime(&naive) {
                chrono::LocalResult::Single(dt) => dt.to_rfc3339(),
                // DST 春跳等本地午夜不存在的罕见时区：取最早可行时刻兜底，
                // 再不行退回旧 UTC 形态（宁可用旧语义也不 panic）。
                chrono::LocalResult::Ambiguous(dt, _) => dt.to_rfc3339(),
                chrono::LocalResult::None => naive.and_utc().to_rfc3339(),
            }
        };
        match period {
            "today" => Some(local_midnight_rfc3339()),
            "week" => {
                let cutoff = chrono::Local::now() - chrono::Duration::days(7);
                Some(cutoff.to_rfc3339())
            }
            "all" => None,
            _ => {
                // Default: today
                Some(local_midnight_rfc3339())
            }
        }
    }

    /// Filter experiences by period string.
    ///
    /// Returns only experiences whose timestamp is after the resolved cutoff.
    ///
    /// 比较从 RFC3339 字符串序改为时刻解析（不同偏移的
    /// 字符串序与时刻序不一致，`+00:00` 截止点配 `+08:00` 时间戳此前靠
    /// 双重 bug 相消才正确；解析失败 = 不入本期视图，与
    /// trace_store::read_since 同一纪律）。
    pub fn filter_by_period<'a>(
        &self,
        experiences: &'a [CollectedExperience],
        period: &str,
    ) -> Vec<&'a CollectedExperience> {
        let cutoff = Self::resolve_period(period);
        match cutoff {
            None => experiences.iter().collect(),
            Some(cutoff_str) => {
                let cutoff_dt = chrono::DateTime::parse_from_rfc3339(&cutoff_str)
                    .map(|dt| dt.with_timezone(&chrono::Local));
                experiences
                    .iter()
                    .filter(|ce| {
                        chrono::DateTime::parse_from_rfc3339(&ce.experience.timestamp)
                            .map(|dt| {
                                cutoff_dt.is_ok_and(|c| dt.with_timezone(&chrono::Local) >= c)
                            })
                            .unwrap_or(false)
                    })
                    .collect()
            }
        }
    }

    /// Filter experiences by focus string.
    ///
    /// If focus is "all" or empty, returns all. Otherwise only experiences
    /// whose tool_name matches the focus.
    pub fn filter_by_focus<'a>(
        &self,
        experiences: &'a [CollectedExperience],
        focus: &str,
    ) -> Vec<&'a CollectedExperience> {
        if focus.is_empty() || focus == "all" {
            experiences.iter().collect()
        } else {
            experiences
                .iter()
                .filter(|ce| ce.experience.tool_name == focus)
                .collect()
        }
    }

    /// Generate a basic improvement suggestion.
    fn generate_suggestion(&self, count: i32, success_rate: f64) -> String {
        if success_rate >= 0.9 && count >= 5 {
            format!(
                "High frequency ({} uses), consider creating a Skill for this pattern",
                count
            )
        } else if success_rate >= 0.7 {
            "Stable pattern, monitor for potential Skill creation".to_string()
        } else if success_rate < 0.7 {
            "Review failure modes and consider adding error handling".to_string()
        } else {
            "Normal usage pattern".to_string()
        }
    }

    // ----- Remote reflection merging (Stage 4) -----

    /// Merge remote reflection reports with local patterns.
    ///
    /// Reads tool usage patterns from remote report files and combines them
    /// with local statistical data for richer cross-node analysis.
    /// Mirrors Go's `Reflector.MergeRemoteReflections`.
    pub fn merge_remote_reflections(
        &self,
        remote_reports: &[PathBuf],
        experiences: &[CollectedExperience],
    ) -> MergedInsights {
        // Collect local patterns for comparison
        let local_stats = self.get_local_patterns(experiences);

        let mut result = MergedInsights {
            local_patterns: local_stats.top_patterns.clone(),
            remote_patterns: Vec::new(),
            merged_patterns: Vec::new(),
            common_tools: HashMap::new(),
            unique_remote_tools: Vec::new(),
        };

        // Track local tool names
        let local_tools: HashMap<String, bool> = local_stats
            .top_patterns
            .iter()
            .map(|p| (p.tool_name.clone(), true))
            .collect();

        // Extract patterns from remote reports
        let mut remote_tool_freq: HashMap<String, i32> = HashMap::new();
        for report_path in remote_reports {
            let tool_freq = self.extract_tool_patterns_from_report(report_path);
            for (tool, count) in tool_freq {
                *remote_tool_freq.entry(tool).or_insert(0) += count;
            }
        }

        // Build remote patterns（确定性纪律：remote_tool_freq 是 HashMap，
        // 迭代序是进程随机态——remote_patterns/unique_remote_tools/merged_patterns
        // 直出比对报告，无序迭代 = 报告行序随重启洗牌。按工具名排序迭代，
        // BUG-20261125-078。）
        let mut ordered_remote: Vec<(&String, &i32)> = remote_tool_freq.iter().collect();
        ordered_remote.sort_by(|a, b| a.0.cmp(b.0));
        for (tool, count) in ordered_remote {
            result.remote_patterns.push(PatternInsight {
                tool_name: tool.clone(),
                count: *count,
                avg_duration_ms: 0,
                success_rate: 0.0,
                suggestion: String::new(),
            });
            if local_tools.contains_key(tool) {
                result.common_tools.insert(tool.clone(), *count);
            } else {
                result.unique_remote_tools.push(tool.clone());
            }
        }

        // Merge: start with local patterns, add unique remote patterns
        let mut merged = local_stats.top_patterns.clone();
        for rp in &result.remote_patterns {
            let mut found = false;
            for mp in &mut merged {
                if mp.tool_name == rp.tool_name {
                    mp.count += rp.count;
                    found = true;
                    break;
                }
            }
            if !found {
                merged.push(rp.clone());
            }
        }
        result.merged_patterns = merged;

        result
    }

    /// Run a lightweight statistical analysis on local experiences.
    /// Mirrors Go's `Reflector.getLocalPatterns`.
    fn get_local_patterns(&self, experiences: &[CollectedExperience]) -> ReflectionStats {
        if experiences.is_empty() {
            return ReflectionStats::default();
        }
        self.statistical_analysis(experiences)
    }

    /// Read a remote report file and extract tool usage patterns by scanning
    /// for common markdown table markers.
    /// Mirrors Go's `Reflector.extractToolPatternsFromReport`.
    fn extract_tool_patterns_from_report(&self, report_path: &PathBuf) -> HashMap<String, i32> {
        let mut freq: HashMap<String, i32> = HashMap::new();

        let content = match std::fs::read_to_string(report_path) {
            Ok(c) => c,
            Err(_) => return freq,
        };

        // Look for tool names in common report sections
        // Pattern: lines like "| tool_name | count |" in markdown tables
        for line in content.lines() {
            let line = line.trim();
            // Skip separator lines
            if line.starts_with("|-") || line.starts_with("| ---") {
                continue;
            }
            // Look for table rows with tool data
            if line.starts_with('|') && line.matches('|').count() >= 3 {
                let fields: Vec<&str> = line.split('|').map(|f| f.trim()).collect();
                // Try to find tool name + count pattern
                for i in 1..fields.len().saturating_sub(1) {
                    let tool_name = fields[i];
                    if tool_name.is_empty()
                        || tool_name.contains("---")
                        || tool_name.contains("Tool")
                        || tool_name.contains("Name")
                    {
                        continue;
                    }
                    // Check if next field looks like a count
                    if let Ok(count) = fields.get(i + 1).unwrap_or(&"").parse::<i32>()
                        && count > 0
                    {
                        *freq.entry(tool_name.to_string()).or_insert(0) += count;
                        break; // one tool per row
                    }
                }
            }
        }

        // Also look for known tool keywords in text
        let tool_keywords = [
            "read_file",
            "write_file",
            "edit_file",
            "exec",
            "file_read",
            "file_write",
            "file_edit",
            "process_exec",
            "network_request",
            "http_request",
            "web_search",
            "code_execute",
            "shell",
            "bash",
        ];
        for tool in &tool_keywords {
            let count = content.matches(tool).count() as i32;
            if count > 0 {
                *freq.entry(tool.to_string()).or_insert(0) += count;
            }
        }

        freq
    }

    // ----- Disk operations -----

    /// Write a reflection report as a markdown file to the reflections directory.
    ///
    /// The file is named `reflection_{date}_{timestamp}.md`. Returns the path
    /// of the written file.
    pub fn write_report(&self, report: &ReflectionReport) -> Result<PathBuf, String> {
        if self.reflections_dir.as_os_str().is_empty() {
            return Err("reflections directory not configured".to_string());
        }

        std::fs::create_dir_all(&self.reflections_dir)
            .map_err(|e| format!("failed to create reflections dir: {}", e))?;

        let now = chrono::Local::now();
        let filename = format!("reflection_{}_{}.md", report.date, now.format("%H%M%S"));
        let path = self.reflections_dir.join(&filename);

        let md_content = self.format_report_markdown(report);

        std::fs::write(&path, md_content).map_err(|e| format!("failed to write report: {}", e))?;

        tracing::info!(path = %path.display(), "[Reflector] Wrote reflection report");
        Ok(path)
    }

    /// Delete report files older than `max_age_days` days from the reflections directory.
    ///
    /// Returns the number of files deleted.
    pub fn cleanup_reports(&self, max_age_days: u64) -> usize {
        if self.reflections_dir.as_os_str().is_empty() || !self.reflections_dir.exists() {
            return 0;
        }

        // 入口钳制（R735）：u64→i64 回绕负值 = cutoff 落未来 = 全删报告；
        // 上界单一真相源 time_bounds::MAX_AGE_DAYS。
        let max_age_days = max_age_days.min(nemesis_utils::time_bounds::MAX_AGE_DAYS as u64);
        let cutoff = chrono::Local::now() - chrono::Duration::days(max_age_days as i64);
        let mut deleted = 0;

        if let Ok(entries) = std::fs::read_dir(&self.reflections_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                if path.extension().map(|e| e == "md").unwrap_or(false)
                    && let Ok(metadata) = path.metadata()
                    && let Ok(modified) = metadata.modified()
                {
                    let modified_time: chrono::DateTime<chrono::Local> = modified.into();
                    // BUG-20261201-128 横扫同族：裸 remove 换 fsutil 清理类
                    // 变体（瞬时句柄退避重试吸收，耗尽内部 warn）；静默跳过
                    // 语义不变（is_ok → bool），残留交下一轮清理周期。
                    if modified_time < cutoff && nemesis_utils::fsutil::remove_file_resilient(&path)
                    {
                        deleted += 1;
                        tracing::debug!(
                            path = %path.display(),
                            "[Reflector] Deleted old reflection report"
                        );
                    }
                }
            }
        }

        if deleted > 0 {
            tracing::info!(
                deleted,
                max_age_days,
                "[Reflector] Cleaned up old reflection reports"
            );
        }
        deleted
    }

    /// Find the most recent report file in the reflections directory.
    ///
    /// Returns `None` if no report files exist or the directory is not configured.
    pub fn get_latest_report(&self) -> Option<PathBuf> {
        if self.reflections_dir.as_os_str().is_empty() || !self.reflections_dir.exists() {
            return None;
        }

        let mut latest: Option<(PathBuf, std::time::SystemTime)> = None;

        if let Ok(entries) = std::fs::read_dir(&self.reflections_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                if path.extension().map(|e| e == "md").unwrap_or(false)
                    && let Ok(metadata) = path.metadata()
                    && let Ok(modified) = metadata.modified()
                    && latest.as_ref().is_none_or(|(_, t)| modified > *t)
                {
                    latest = Some((path, modified));
                }
            }
        }

        latest.map(|(p, _)| p)
    }

    /// Read the content of the latest report file.
    ///
    /// Returns `Err` if no reports exist or the file cannot be read.
    pub fn get_latest_report_content(&self) -> Result<String, String> {
        match self.get_latest_report() {
            Some(path) => {
                std::fs::read_to_string(&path).map_err(|e| format!("failed to read report: {}", e))
            }
            None => Err("no reflection reports found".to_string()),
        }
    }

    /// Delete report files older than `max_age_days` days.
    ///
    /// Returns `Ok()` on success. Errors during individual file deletion
    /// are logged but do not cause the overall operation to fail.
    pub fn cleanup_reports_result(&self, max_age_days: i64) -> Result<(), String> {
        if self.reflections_dir.as_os_str().is_empty() {
            return Err("reflections directory not configured".to_string());
        }
        if !self.reflections_dir.exists() {
            return Ok(());
        }

        let cutoff = chrono::Local::now() - chrono::Duration::days(max_age_days);
        let mut errors = Vec::new();

        if let Ok(entries) = std::fs::read_dir(&self.reflections_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                if path.extension().map(|e| e == "md").unwrap_or(false)
                    && let Ok(metadata) = path.metadata()
                    && let Ok(modified) = metadata.modified()
                {
                    let modified_time: chrono::DateTime<chrono::Local> = modified.into();
                    // BUG-20261201-128 横扫同族：retry 变体吸收瞬时句柄，
                    // 真实失败（readonly 等）重试耗尽后才进 errors 上抛——
                    // 健康系统不再因 AV 瞬时持有报假错。
                    if modified_time < cutoff
                        && let Err(e) = nemesis_utils::fsutil::remove_file_retry(&path)
                    {
                        errors.push(format!("failed to delete {}: {}", path.display(), e));
                    }
                }
            }
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "{} errors during cleanup: {}",
                errors.len(),
                errors.join("; ")
            ))
        }
    }

    /// Format a reflection report as a markdown string.
    fn format_report_markdown(&self, report: &ReflectionReport) -> String {
        // BUG-20261230-025：记录行（标题 / Period / Focus 元信息、模式、链、
        // 教训 bullet）只折行——工具名含模型幻觉出的未知名，链与教训为自由
        // 文本；Period 标签取自 experience.timestamp 前 19 字节（experience
        // store 文件可手改），渲染汇点不对任何字段做字符集假设。
        let line = |s: &str| nemesis_utils::sanitize::md_single_line(s);
        let mut md = String::new();
        md.push_str(&format!("# Reflection Report: {}\n\n", line(&report.date)));
        md.push_str(&format!("**Period:** {}\n\n", line(&report.period)));
        md.push_str(&format!("**Focus:** {}\n\n", line(&report.focus)));

        // A5：学习闭环状态行（调用方注入；None = 不渲染）。
        if let Some(enabled) = report.learning_enabled {
            md.push_str(&format!(
                "**学习闭环:** {}\n\n",
                if enabled { "enabled" } else { "disabled" }
            ));
        }

        md.push_str("## Statistics\n\n");
        md.push_str(&format!(
            "- Total records: {}\n",
            report.stats.total_records
        ));
        md.push_str(&format!(
            "- Unique patterns: {}\n",
            report.stats.unique_patterns
        ));
        md.push_str(&format!(
            "- Average success rate: {:.1}%\n",
            report.stats.avg_success_rate * 100.0
        ));

        if !report.stats.top_patterns.is_empty() {
            md.push_str("\n### Top Patterns\n\n");
            for p in &report.stats.top_patterns {
                md.push_str(&format!(
                    "- **{}**: {} uses, {:.0}% success, {:.0}ms avg\n",
                    line(&p.tool_name),
                    p.count,
                    p.success_rate * 100.0,
                    p.avg_duration_ms
                ));
            }
        }

        if !report.stats.low_success.is_empty() {
            md.push_str("\n### Low Success Patterns\n\n");
            for p in &report.stats.low_success {
                md.push_str(&format!(
                    "- **{}**: {:.0}% success over {} calls\n",
                    line(&p.tool_name),
                    p.success_rate * 100.0,
                    p.count
                ));
            }
        }

        if let Some(ref trace_stats) = report.trace_stats {
            md.push_str("\n## Trace Analysis\n\n");
            md.push_str(&format!("- Total traces: {}\n", trace_stats.total_traces));
            // A1 诚实注记：eligible 差值 = 窗口内未发 llm_turn 事件的旧轨迹。
            if trace_stats.traces_with_rounds < trace_stats.total_traces {
                md.push_str(&format!(
                    "- 含 llm_turn 轮次数据的轨迹: {}/{}（其余为旧轨迹或纯工具会话，不进轮数统计）\n",
                    trace_stats.traces_with_rounds, trace_stats.total_traces
                ));
            }
            if trace_stats.traces_with_rounds == 0 {
                md.push_str(
                    "- 轮数数据不足（窗口内轨迹均无 llm_turn 事件——需 agent 发射数据积累）\n",
                );
            } else {
                md.push_str(&format!("- Avg rounds: {:.2}\n", trace_stats.avg_rounds));
                md.push_str(&format!(
                    "- Avg tool calls per round: {:.2}\n",
                    trace_stats.avg_tool_calls_per_round
                ));
            }
            md.push_str(&format!(
                "- Avg duration: {}ms\n",
                trace_stats.avg_duration_ms
            ));
            if !trace_stats.tool_chain_patterns.is_empty() {
                md.push_str("\n### Tool Chains\n\n");
                for p in &trace_stats.tool_chain_patterns {
                    md.push_str(&format!(
                        "- `{}` ×{}, {:.0}% success, {:.1} rounds avg\n",
                        line(&p.chain),
                        p.count,
                        p.success_rate * 100.0,
                        p.avg_rounds
                    ));
                }
            }
            if !trace_stats.retry_patterns.is_empty() {
                md.push_str("\n### Frequent Failures\n\n");
                for p in &trace_stats.retry_patterns {
                    md.push_str(&format!(
                        "- **{}**: {} failed steps, {:.0}% success overall\n",
                        line(&p.tool_name),
                        p.error_count,
                        p.success_rate * 100.0
                    ));
                }
            }
        }

        if let Some(ref insights) = report.llm_insights {
            md.push_str("\n## LLM Insights\n\n");
            md.push_str(insights);
            md.push('\n');
        }

        // 批 D：用户会话教训节（Forge 消费留痕——内容同时进了语义分析
        // 提示词；veto 注记只进提示词不进报告节，避免报告被否决条目刷屏）。
        if !report.user_lessons.is_empty() {
            md.push_str("\n## 用户会话教训\n\n");
            md.push_str("以下教训来自用户会话反思分流（主语=助手/LLM，永不进用户画像注入面），已作为本轮语义分析输入：\n\n");
            for l in &report.user_lessons {
                md.push_str(&format!("- {}\n", line(l)));
            }
        }

        md
    }

    fn build_reflection(
        &self,
        insights: Vec<String>,
        patterns: Vec<String>,
        recommendations: Vec<String>,
        stats: &ExperienceStats,
    ) -> Reflection {
        let mut statistics = serde_json::to_value(stats).unwrap_or(serde_json::Value::Null);
        // Embed detected patterns into the statistics JSON so they are not lost.
        if let Some(obj) = statistics.as_object_mut() {
            obj.insert(
                "patterns".into(),
                serde_json::Value::Array(
                    patterns
                        .into_iter()
                        .map(serde_json::Value::String)
                        .collect(),
                ),
            );
        }
        Reflection {
            id: Uuid::new_v4().to_string(),
            period_start: String::new(),
            period_end: String::new(),
            insights,
            recommendations,
            statistics,
            is_remote: false,
        }
    }
}

impl Default for Reflector {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
