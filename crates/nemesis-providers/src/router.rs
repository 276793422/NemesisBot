//! Provider Router - intelligent model selection and routing.

use crate::failover::FailoverError;
use crate::types::*;
use async_trait::async_trait;
use dashmap::DashMap;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// (.4): runtime-injected embedding function. Providers do NOT
/// depend on any embedding crate — the assembly layer (agent_factory)
/// injects this closure (typically wrapping nemesis-memory's vector store).
/// `None` = embedding unavailable for this text → caller degrades.
pub type SemanticEmbedder = Arc<dyn Fn(&str) -> Option<Vec<f32>> + Send + Sync>;

/// Selection policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum Policy {
    Cost,
    Quality,
    Latency,
    RoundRobin,
    #[default]
    Fallback,
    /// (.4): semantic routing — embed the conversation text and pick
    /// the candidate whose (embedded) description is closest by cosine.
    /// Requires an injected SemanticEmbedder at runtime; without one the
    /// selection degrades to Fallback (fail-open, never blocks).
    Semantic,
}

/// Policy configuration describing a named routing policy.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyConfig {
    /// Policy name.
    pub name: String,
    /// Human-readable description.
    pub description: String,
    /// The policy variant.
    pub policy: Policy,
    /// Optional weights for balanced policies.
    #[serde(default)]
    pub weights: PolicyWeights,
}

/// Get the built-in default alias mappings.
///
/// Short names map to full provider/model strings, allowing users to
/// reference models by simple names like "fast" or "smart".
pub fn default_aliases() -> HashMap<String, String> {
    let mut map = HashMap::new();
    map.insert(
        "fast".to_string(),
        "groq/llama-3.3-70b-versatile".to_string(),
    );
    map.insert(
        "smart".to_string(),
        "anthropic/claude-sonnet-4-20250514".to_string(),
    );
    map.insert("cheap".to_string(), "deepseek/deepseek-chat".to_string());
    map.insert("local".to_string(), "ollama/llama3.3".to_string());
    map.insert("reasoning".to_string(), "openai/o3-mini".to_string());
    map.insert(
        "code".to_string(),
        "anthropic/claude-sonnet-4-20250514".to_string(),
    );
    map
}

/// Resolve a short name through an alias map.
///
/// If the name is found in the map, returns the mapped value.
/// Otherwise returns the original name unchanged (returned via `None`).
pub fn resolve_alias(aliases: &HashMap<String, String>, name: &str) -> Option<String> {
    aliases.get(name).cloned()
}

/// Merge custom aliases with defaults.
///
/// Custom aliases take precedence over defaults when keys collide.
/// Neither input map is modified; a new map is returned.
pub fn merge_aliases(
    defaults: &HashMap<String, String>,
    custom: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut result = defaults.clone();
    for (k, v) in custom {
        result.insert(k.clone(), v.clone());
    }
    result
}

/// Predefined policy configurations.
fn predefined_policies() -> HashMap<String, PolicyConfig> {
    let mut map = HashMap::new();
    map.insert("fast".to_string(), PolicyConfig {
        name: "fast".to_string(),
        description: "Optimize for lowest latency. Selects the provider with the fastest response time based on recorded metrics.".to_string(),
        policy: Policy::Latency,
        weights: PolicyWeights { cost: 0.0, quality: 0.0, latency: 1.0 },
    });
    map.insert("balanced".to_string(), PolicyConfig {
        name: "balanced".to_string(),
        description: "Balance cost, quality, and latency equally. Uses weighted scoring across all three factors.".to_string(),
        policy: Policy::Quality,
        weights: PolicyWeights { cost: 0.33, quality: 0.34, latency: 0.33 },
    });
    map.insert(
        "cheap".to_string(),
        PolicyConfig {
            name: "cheap".to_string(),
            description:
                "Optimize for lowest cost. Always selects the cheapest provider per 1K tokens."
                    .to_string(),
            policy: Policy::Cost,
            weights: PolicyWeights {
                cost: 1.0,
                quality: 0.0,
                latency: 0.0,
            },
        },
    );
    map.insert("best".to_string(), PolicyConfig {
        name: "best".to_string(),
        description: "Optimize for highest quality. Always selects the provider with the highest quality score.".to_string(),
        policy: Policy::Quality,
        weights: PolicyWeights { cost: 0.0, quality: 1.0, latency: 0.0 },
    });
    map
}

/// Get a named policy configuration.
///
/// Returns the "balanced" policy if the name is not recognized.
pub fn get_policy(name: &str) -> PolicyConfig {
    let policies = predefined_policies();
    match policies.get(name) {
        Some(p) => p.clone(),
        None => policies
            .get("balanced")
            .expect("balanced always exists")
            .clone(),
    }
}

/// Get all predefined policy configurations.
pub fn all_policies() -> HashMap<String, PolicyConfig> {
    predefined_policies()
}

/// Get the names of all predefined policies.
pub fn policy_names() -> Vec<String> {
    predefined_policies().keys().cloned().collect()
}

/// Router configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouterConfig {
    #[serde(default)]
    pub default_policy: Policy,
    #[serde(default)]
    pub aliases: HashMap<String, String>,
}

impl Default for RouterConfig {
    fn default() -> Self {
        let mut aliases = HashMap::new();
        aliases.insert("fast".to_string(), "groq/llama-3".to_string());
        aliases.insert(
            "smart".to_string(),
            "anthropic/claude-sonnet-4-6".to_string(),
        );
        aliases.insert("cheap".to_string(), "deepseek/deepseek-chat".to_string());
        aliases.insert("local".to_string(), "ollama/llama3".to_string());
        Self {
            default_policy: Policy::Fallback,
            aliases,
        }
    }
}

/// A routing candidate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candidate {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub cost_per_1k: f64,
    #[serde(default = "default_quality")]
    pub quality_score: f64,
    #[serde(default)]
    pub priority: i32,
    /// (.4): natural-language "what this model is good at". Used by
    /// Policy::Semantic (embedded at selection time, cached by description
    /// hash). Empty = not considered for semantic matching.
    #[serde(default)]
    pub semantic_description: String,
}

fn default_quality() -> f64 {
    0.5
}

/// Policy weights for weighted selection.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PolicyWeights {
    #[serde(default = "default_weight")]
    pub cost: f64,
    #[serde(default = "default_weight")]
    pub quality: f64,
    #[serde(default = "default_weight")]
    pub latency: f64,
}

fn default_weight() -> f64 {
    0.33
}

impl Default for PolicyWeights {
    fn default() -> Self {
        Self {
            cost: 0.33,
            quality: 0.33,
            latency: 0.34,
        }
    }
}

/// A single metric sample.
#[derive(Debug, Clone)]
pub struct Metric {
    pub provider: String,
    pub latency_ms: u64,
    pub success: bool,
    pub tokens_used: i64,
    pub cost: f64,
    pub timestamp: chrono::DateTime<chrono::Local>,
}

/// Aggregated provider metrics.
#[derive(Debug, Clone, Default)]
pub struct ProviderMetrics {
    pub provider: String,
    pub avg_latency_ms: f64,
    pub success_rate: f64,
    pub total_requests: i64,
    pub total_failures: i64,
    pub avg_cost_per_1k: f64,
}

/// Ring buffer metrics collector.
pub struct MetricsCollector {
    samples: DashMap<String, Vec<Metric>>,
    max_per_provider: usize,
}

impl MetricsCollector {
    pub fn new(max_per_provider: usize) -> Self {
        Self {
            samples: DashMap::new(),
            max_per_provider,
        }
    }

    /// Record a metric sample.
    pub fn record(&self, metric: Metric) {
        let mut entry = self.samples.entry(metric.provider.clone()).or_default();
        if entry.len() >= self.max_per_provider {
            entry.remove(0);
        }
        entry.push(metric);
    }

    /// Get aggregated metrics for a provider.
    pub fn get_metrics(&self, provider: &str) -> ProviderMetrics {
        let entry = self.samples.get(provider);
        let samples = match entry {
            Some(s) => s,
            None => {
                return ProviderMetrics {
                    provider: provider.to_string(),
                    ..Default::default()
                };
            }
        };

        if samples.is_empty() {
            return ProviderMetrics {
                provider: provider.to_string(),
                ..Default::default()
            };
        }

        let total = samples.len() as i64;
        let successes = samples.iter().filter(|s| s.success).count();
        let avg_latency = samples.iter().map(|s| s.latency_ms as f64).sum::<f64>() / total as f64;
        // 饱和折叠：tokens_used 是 provider 可控 i64，裸 sum() 多样本
        // i64::MAX 级上报 debug panic / release 回绕（BUG-20261119-175）。
        let total_tokens: i64 = samples
            .iter()
            .fold(0i64, |acc, s| acc.saturating_add(s.tokens_used));
        let total_cost: f64 = samples.iter().map(|s| s.cost).sum();

        ProviderMetrics {
            provider: provider.to_string(),
            avg_latency_ms: avg_latency,
            success_rate: successes as f64 / total as f64,
            total_requests: total,
            total_failures: total - successes as i64,
            avg_cost_per_1k: if total_tokens > 0 {
                total_cost / (total_tokens as f64 / 1000.0)
            } else {
                0.0
            },
        }
    }

    /// Get aggregated metrics for all providers.
    pub fn get_all_metrics(&self) -> HashMap<String, ProviderMetrics> {
        let providers: Vec<String> = self.samples.iter().map(|e| e.key().clone()).collect();
        providers
            .into_iter()
            .map(|p| (p.clone(), self.get_metrics(&p)))
            .collect()
    }

    /// Reset (clear) all recorded metrics for a specific provider.
    pub fn reset(&self, provider: &str) {
        self.samples.remove(provider);
    }

    /// Prune (remove) samples older than the given duration from all providers.
    pub fn prune(&self, older_than: std::time::Duration) {
        // BUG-20261228-097：from_std 失败回落 seconds(0) 方向反转（cutoff=now
        // = 清光全部样本）——回落改 200 年界内值（语义不变：荒谬大
        // older_than = 不剪任何样本）。
        let cutoff = chrono::Local::now()
            - chrono::Duration::from_std(older_than).unwrap_or(chrono::Duration::days(365 * 200));
        let providers: Vec<String> = self.samples.iter().map(|e| e.key().clone()).collect();
        for provider in providers {
            if let Some(mut entry) = self.samples.get_mut(&provider) {
                let original_len = entry.len();
                entry.retain(|s| s.timestamp > cutoff);
                let removed = original_len - entry.len();
                if removed > 0 {
                    tracing::debug!(
                        provider = %provider,
                        removed = removed,
                        "Pruned old metric samples"
                    );
                }
            }
        }
    }
}

/// LLM Provider trait.
#[async_trait]
pub trait LLMProvider: Send + Sync {
    /// Send a chat completion request.
    async fn chat(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError>;

    /// Send a streaming chat completion request.
    ///
    /// 流式协议上 trait（B 根修）：此前 `chat_stream` 只是
    /// HttpProvider 的固有方法，SSE/persona 侧槽只能装配裸 HttpProvider
    /// （只讲 OpenAI wire），主模型切 anthropic 协议后整条 lane 断粮
    /// （CC Switch 对 OpenAI 路径回 200 包装错误 → 空响应静默成功）。
    /// 默认实现诚实报「不支持」——未实现流式的 provider（CLI 型等）调用方
    /// 拿到明确错误而非静默空流。非 async（内部 spawn，返回 receiver）。
    fn chat_stream(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> tokio::sync::mpsc::Receiver<Result<crate::http_provider::StreamChunk, FailoverError>> {
        let _ = (messages, tools, model, options);
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        let _ = tx.try_send(Err(FailoverError::Unknown {
            provider: self.name().to_string(),
            message: "streaming (chat_stream) not implemented for this provider".to_string(),
        }));
        rx
    }

    /// 流式偏好裁决（根修）：当前配置下该 provider 的
    /// LLM wire 请求是否应为流式。显式 per-model `stream` 键恒赢（yes=流 /
    /// no=非流），缺省（auto）按 lane 缺省——codex lane 流式（上游排队墙钟
    /// 语义），anthropic / openai 兼容 lane 非流式。
    ///
    /// 唯一消费点是 llm_bridge 的 `chat_streamed`（观测 lane）：偏好非
    /// 流式时静默回落 `chat()`——流式路径 raw 请求/响应体恒 None 且 usage
    /// 依赖上游 chunk 自带，越权走流式曾致集群 usage 回传断粮 + raw 日志
    /// 响应件缺失（观测 lane 不得改写 wire 语义）。默认 false：CLI 型 /
    /// 无流式 lane 的 provider 一律非流式。
    fn stream_preferred(&self, model: &str) -> bool {
        let _ = model;
        false
    }

    /// Get the default model for this provider.
    fn default_model(&self) -> &str;

    /// Get the provider name.
    fn name(&self) -> &str;
}

/// 流式不支持判定（统一定义）：provider 未覆写
/// [`LLMProvider::chat_stream`] 时 trait 缺省实现发出的错误。消费方：
/// llm_bridge `chat_streamed` 回落非流式、openai_compat 裸转发流式回落
/// 非流式——两条链路同判一处，不各自维护子串匹配。
///
/// 按错误 Display 含 `not implemented` 判定（与历史 llm_bridge 私有实现
/// 逐字节同语义）；该词表锚定 trait 缺省实现的错误文本，上游真实错误
/// 不应出现该短语（出现即视为不支持流式，回落行为仍安全——只是多一次
/// 非流式重放，非流式调用本身还会诚实报上游错误）。
pub fn is_stream_unsupported(e: &FailoverError) -> bool {
    format!("{e}").contains("not implemented")
}

/// Provider router with intelligent model selection.
pub struct Router {
    providers: DashMap<String, Arc<dyn LLMProvider>>,
    candidates: RwLock<Vec<Candidate>>,
    metrics: Arc<MetricsCollector>,
    config: RwLock<RouterConfig>,
    rr_counters: DashMap<String, AtomicU64>,
    /// (.4): injected embedder (None ⇒ Semantic degrades to Fallback).
    semantic_embedder: RwLock<Option<SemanticEmbedder>>,
    /// cached description vectors, keyed by the description text.
    semantic_desc_cache: DashMap<String, Arc<Vec<f64>>>,
}

impl Router {
    pub fn new(config: RouterConfig) -> Self {
        Self {
            providers: DashMap::new(),
            candidates: RwLock::new(Vec::new()),
            metrics: Arc::new(MetricsCollector::new(1000)),
            config: RwLock::new(config),
            rr_counters: DashMap::new(),
            semantic_embedder: RwLock::new(None),
            semantic_desc_cache: DashMap::new(),
        }
    }

    /// (.4): inject the embedding closure (assembly-time; providers
    /// stays free of embedding-crate dependencies). Without a call,
    /// Policy::Semantic selection degrades to Fallback. Swapping the
    /// embedder also invalidates the cached description vectors (fix:
    /// a new backend produces a different vector space — stale entries
    /// would be compared against nothing).
    pub fn set_semantic_embedder(&self, embedder: SemanticEmbedder) {
        self.semantic_desc_cache.clear();
        *self.semantic_embedder.write() = Some(embedder);
    }

    /// Register a provider.
    pub fn register_provider(&self, name: &str, provider: Arc<dyn LLMProvider>) {
        tracing::info!(
            provider = name,
            default_model = %provider.default_model(),
            "[Provider] Registered provider"
        );
        self.providers.insert(name.to_string(), provider);
    }

    /// Add a routing candidate.
    pub fn add_candidate(&self, candidate: Candidate) {
        self.candidates.write().push(candidate);
    }

    /// Resolve a model alias to actual model name.
    pub fn resolve_alias(&self, model: &str) -> String {
        let config = self.config.read();
        if let Some(resolved) = config.aliases.get(model) {
            resolved.clone()
        } else {
            model.to_string()
        }
    }

    /// Select the best candidate based on the current policy.
    pub fn select(&self, model: &str) -> Option<Candidate> {
        let resolved = self.resolve_alias(model);
        let candidates = self.candidates.read();

        // Filter candidates that match the requested model
        let matching: Vec<&Candidate> = candidates
            .iter()
            .filter(|c| model_matches(c.model.as_str(), &resolved))
            .collect();

        if matching.is_empty() {
            // Return first candidate as fallback
            return candidates.first().cloned();
        }

        if matching.len() == 1 {
            return Some(matching[0].clone());
        }

        let policy = self.config.read().default_policy;
        self.select_by_policy(&policy, &matching)
    }

    /// Select the best candidate using an explicit policy override.
    ///
    /// Mirrors Go's `Router.SelectWithPolicy`. The given policy overrides
    /// the default routing policy for this single selection.
    pub fn select_with_policy(&self, policy: Policy, model: &str) -> Option<Candidate> {
        let resolved = self.resolve_alias(model);
        let candidates = self.candidates.read();

        // Filter candidates that match the requested model
        let matching: Vec<&Candidate> = candidates
            .iter()
            .filter(|c| model_matches(c.model.as_str(), &resolved))
            .collect();

        if matching.is_empty() {
            return candidates.first().cloned();
        }

        if matching.len() == 1 {
            return Some(matching[0].clone());
        }

        self.select_by_policy(&policy, &matching)
    }

    /// Internal selection by policy applied to a slice of matching candidates.
    ///
    /// 浮点比较统一 `unwrap_or(Equal)`（同族先例：agent loop messages.rs /
    /// memory vector store / web logs handler——`partial_cmp().unwrap()` 在
    /// NaN 进比较器时 panic；Router 当前生产未接线，接线日即活，防御补齐）。
    fn select_by_policy(&self, policy: &Policy, matching: &[&Candidate]) -> Option<Candidate> {
        match policy {
            Policy::Cost => matching
                .iter()
                .min_by(|a, b| {
                    a.cost_per_1k
                        .partial_cmp(&b.cost_per_1k)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .cloned()
                .cloned(),
            Policy::Quality => matching
                .iter()
                .max_by(|a, b| {
                    a.quality_score
                        .partial_cmp(&b.quality_score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .cloned()
                .cloned(),
            Policy::Latency => {
                let metrics = self.metrics.clone();
                matching
                    .iter()
                    .min_by(|a, b| {
                        let ma = metrics.get_metrics(&a.provider);
                        let mb = metrics.get_metrics(&b.provider);
                        ma.avg_latency_ms
                            .partial_cmp(&mb.avg_latency_ms)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .cloned()
                    .cloned()
            }
            Policy::RoundRobin => {
                if let Some(first) = matching.first() {
                    let counter = self
                        .rr_counters
                        .entry(first.provider.clone())
                        .or_insert_with(|| AtomicU64::new(0));
                    let idx = counter.fetch_add(1, Ordering::Relaxed) as usize % matching.len();
                    Some(matching[idx].clone())
                } else {
                    None
                }
            }
            Policy::Fallback => matching
                .iter()
                .max_by(|a, b| a.priority.cmp(&b.priority))
                .cloned()
                .cloned(),
            Policy::Semantic => self.select_semantic(matching),
        }
    }

    /// (.4): semantic selection. Embeds nothing per candidate unless a
    /// SemanticEmbedder is injected; every text must embed (None anywhere ⇒
    /// degrade to Fallback with a single warn — fail-open).
    fn select_semantic(&self, matching: &[&Candidate]) -> Option<Candidate> {
        // This internal path (select_by_policy) carries NO intent text, so
        // semantic matching is impossible — degrades deterministically to
        // priority order. fix: the warning fires ONCE per process
        // (select() can be called per request; per-call warns flood logs).
        static SEMANTIC_DEGRADE_WARNED: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);
        if !SEMANTIC_DEGRADE_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            if self.semantic_embedder.read().is_none() {
                tracing::warn!(
                    "[Router] semantic policy selected without intent/embedder — degrading to priority order (use select_with_semantic; warning shown once)"
                );
            } else {
                tracing::warn!(
                    "[Router] semantic policy needs intent text — use select_with_semantic(); degrading to priority order (warning shown once)"
                );
            }
        }
        matching
            .iter()
            .max_by(|a, b| a.priority.cmp(&b.priority))
            .cloned()
            .cloned()
    }

    /// (.4): semantic selection with an explicit INTENT text (the
    /// conversation excerpt or the routing alias description). Weights the
    /// conversation: last user message is the dominant signal (0.7), last
    /// assistant reply secondary (0.3) — callers pass the already-weighted
    /// blend or simply the last user message; this fn embeds ONE text.
    pub fn select_with_semantic(
        &self,
        intent_text: &str,
        matching: &[Candidate],
    ) -> Option<Candidate> {
        // Round-5 fix: once-per-process degrade warns, mirroring the
        // select_semantic guard above — this fn is per-request hot path once
        // the Router gets a production consumer; per-call warns would flood.
        static SEMANTIC_NO_EMBEDDER_WARNED: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);
        static SEMANTIC_NO_INTENT_WARNED: std::sync::atomic::AtomicBool =
            std::sync::atomic::AtomicBool::new(false);
        let embedder = self.semantic_embedder.read().clone();
        let Some(embedder) = embedder else {
            if !SEMANTIC_NO_EMBEDDER_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::warn!(
                    "[Router] semantic selection without injected embedder — fallback order (warning shown once)"
                );
            }
            return matching
                .iter()
                .max_by(|a, b| a.priority.cmp(&b.priority))
                .cloned();
        };
        // Intent embed unavailable (e.g. unknown domain) — degrade to
        // priority order, NOT None (fail-open: routing always answers).
        let Some(q) = embedder(intent_text) else {
            if !SEMANTIC_NO_INTENT_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::warn!(
                    "[Router] semantic intent embedding unavailable — fallback order (warning shown once)"
                );
            }
            return matching.iter().max_by_key(|c| c.priority).cloned();
        };
        let q: Vec<f64> = q.into_iter().map(f64::from).collect();

        let embed_cached = |text: &str| -> Option<Arc<Vec<f64>>> {
            if let Some(hit) = self.semantic_desc_cache.get(text) {
                return Some(hit.clone());
            }
            let v = embedder(text)?;
            let v: Vec<f64> = v.into_iter().map(f64::from).collect();
            let arc = Arc::new(v);
            self.semantic_desc_cache
                .insert(text.to_string(), arc.clone());
            Some(arc)
        };

        let mut best: Option<(f64, &Candidate)> = None;
        for c in matching
            .iter()
            .filter(|c| !c.semantic_description.is_empty())
        {
            let Some(dv) = embed_cached(&c.semantic_description) else {
                continue; // this candidate's description won't embed — skip
            };
            let score = cosine(&q, &dv);
            if best.as_ref().is_none_or(|(bs, _)| score > *bs) {
                best = Some((score, c));
            }
        }
        best.map(|(_, c)| c.clone()).or_else(|| {
            // All descriptions failed to embed — deterministic fallback.
            matching.iter().max_by_key(|c| c.priority).cloned()
        })
    }
    /// Set the default routing policy.
    ///
    /// Mirrors Go's `Router.SetPolicy`.
    pub fn set_policy(&self, policy: Policy) {
        self.config.write().default_policy = policy;
    }

    /// Get the current default routing policy.
    ///
    /// Mirrors Go's `Router.GetPolicy`.
    pub fn get_policy(&self) -> Policy {
        self.config.read().default_policy
    }

    /// Update the alias mappings.
    ///
    /// Mirrors Go's `Router.SetAliases`. Replaces all existing aliases.
    pub fn set_aliases(&self, aliases: HashMap<String, String>) {
        self.config.write().aliases = aliases;
    }

    /// Chat with automatic provider selection and failover.
    pub async fn chat(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        let resolved = self.resolve_alias(model);

        // Try primary
        if let Some(candidate) = self.select(&resolved)
            && let Some(provider) = self.providers.get(&candidate.provider)
        {
            let start = std::time::Instant::now();
            match provider
                .chat(messages, tools, &candidate.model, options)
                .await
            {
                Ok(resp) => {
                    self.metrics.record(Metric {
                        provider: candidate.provider.clone(),
                        latency_ms: start.elapsed().as_millis() as u64,
                        success: true,
                        tokens_used: resp.usage.as_ref().map(|u| u.total_tokens).unwrap_or(0),
                        cost: candidate.cost_per_1k
                            * resp.usage.as_ref().map(|u| u.total_tokens).unwrap_or(0) as f64
                            / 1000.0,
                        timestamp: chrono::Local::now(),
                    });
                    return Ok(resp);
                }
                Err(e) => {
                    tracing::warn!(
                        provider = %candidate.provider,
                        model = %candidate.model,
                        error = %e,
                        "[Provider] Primary provider failed, attempting fallback"
                    );
                    self.metrics.record(Metric {
                        provider: candidate.provider.clone(),
                        latency_ms: start.elapsed().as_millis() as u64,
                        success: false,
                        tokens_used: 0,
                        cost: 0.0,
                        timestamp: chrono::Local::now(),
                    });
                    if e.is_retriable() {
                        // Try fallback candidates. Snapshot the vec inside
                        // the read lock and drop it before awaiting chat —
                        // the guard must not cross the network call.
                        let candidates = self.candidates.read().clone();
                        for alt in candidates.iter().filter(|c| {
                            // 判据与上方 select 同源（model_matches）：前缀
                            // 请求 + 裸名候选时主级可被选中，fallback 若用
                            // `c.model == resolved` 精确相等就匹配不到任何
                            // 候选 → 跨 provider 故障转移静默失效。
                            model_matches(c.model.as_str(), &resolved)
                                && c.provider != candidate.provider
                        }) {
                            if let Some(alt_provider) = self.providers.get(&alt.provider) {
                                tracing::warn!(
                                    from_provider = %candidate.provider,
                                    to_provider = %alt.provider,
                                    model = %alt.model,
                                    "[Provider] Fallback triggered"
                                );
                                match alt_provider
                                    .chat(messages, tools, &alt.model, options)
                                    .await
                                {
                                    Ok(resp) => return Ok(resp),
                                    Err(_) => continue,
                                }
                            }
                        }
                    }
                    return Err(e);
                }
            }
        }

        Err(FailoverError::Unknown {
            provider: "router".to_string(),
            message: format!("no provider available for model: {}", resolved),
        })
    }

    /// Get the metrics collector.
    pub fn metrics(&self) -> Arc<MetricsCollector> {
        Arc::clone(&self.metrics)
    }
}

/// Candidate 的 model 与请求的 model 匹配：全名相等，或（请求带 provider
/// 前缀时）裸名也匹配——`deepseek/deepseek-chat` 的请求能命中
/// `model: "deepseek-chat"` 的候选。
///
/// 历史：这里曾写成 `c.model == resolved || resolved.contains('/') &&
/// c.model == resolved`——右半边是左半边的子集，整个表达式恒等于
/// `c.model == resolved`，前缀形态从未匹配过（clippy overly_complex_bool_expr
/// 抓出，修复）。model 的 `provider/name` 双形态是真实需求
///（config.model_list 存全名、agents.defaults.llm 存裸名，见
/// nemesisbot/src/commands/eval.rs 的 model_ref 组装）。
fn model_matches(candidate_model: &str, requested: &str) -> bool {
    if candidate_model == requested {
        return true;
    }
    match requested.rsplit_once('/') {
        Some((_, bare)) if !bare.is_empty() => candidate_model == bare,
        _ => false,
    }
}

#[cfg(test)]
mod tests;

/// Cosine similarity; 0.0 when either vector is empty or lengths differ
/// (embedding dimension mismatch = incomparable, treat as orthogonal).
/// Round-5 dedup: delegates to the shared f32 implementation in
/// nemesis-types (router vectors are f64-cast from f32 embeddings).
fn cosine(a: &[f64], b: &[f64]) -> f64 {
    if a.is_empty() || b.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let af: Vec<f32> = a.iter().map(|x| *x as f32).collect();
    let bf: Vec<f32> = b.iter().map(|x| *x as f32).collect();
    nemesis_types::utils::cosine_similarity_f32(&af, &bf)
}
