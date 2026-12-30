//! FallbackProvider with provider chain and auto-retry.
//!
//! 装配状态（扩展计划接线后更新，取代 2026-09-17「预留未装配」声明）：
//! 链已进入生产装配——启动路径（nemesisbot `agent_factory::wrap_fallback_chain`）
//! 与运行期热切路径（nemesis-web models handler `apply_runtime_swap`）共用
//! [`assemble_fallback_chain`] 单点：active 模型条目的 per-model extra 键
//! `fallback_to: ["alias-b",...]` 逐级构造。`fallback_to` 缺失/全不可用 =
//! 单模型装配（无本链，行为与单模型配置一致）。429 限流重试仍由
//! nemesis-agent loop 的独立重试环承担，不经过本链（本链只做跨模型故障转移）。

use crate::cooldown::CooldownTracker;
use crate::error_classifier::classify_error;
use crate::failover::FailoverError;
use crate::router::LLMProvider;
use crate::types::*;
use async_trait::async_trait;
use std::sync::Arc;
use tracing;

/// A single entry in the fallback chain.
pub struct FallbackEntry {
    pub provider: Arc<dyn LLMProvider>,
    pub model: String,
}

/// 冷却键（级唯一）：`provider.name()` 是 lane 级静态名——factory 对
/// HttpCompat 各级恒发 `"http-compat"`（anthropic/codex/cli lane 同理），
/// 同 lane 多级链若直接拿它当 CooldownTracker 键，第一级 retriable 失败
/// 会把后续各级一并打进冷却，**同一请求内**即被全部 skip，跨模型故障转移
/// 整链失效；冷却窗口内的新请求更是全链短路、返回不带真实根因的 Unknown。
/// 键必须区分到「级」：对齐 [`FallbackProvider::resolve_candidates`] 既有
/// 键形态，lane 名 + 本级生效模型名组合（生产装配各级 model_list 别名互异
/// → 键互异；同 lane 同模型名多级属配置歧义，本就应避免）。effective_model
/// 而非 entry.model：entry.model 缺失时请求面真实 Wire 模型才是健康单元。
fn cooldown_key(entry: &FallbackEntry, effective_model: &str) -> String {
    format!("{}:{}", entry.provider.name(), effective_model)
}

/// 该失败是否计入级冷却（BUG-20261212-060）：冷却是 provider 健康信号，
/// 上下文溢出是请求级错误（provider 健康），不计入。
fn cools_down_level(err: &FailoverError) -> bool {
    !matches!(
        nemesis_utils::llm_error_class::classify_llm_error(&err.to_string()),
        Some(nemesis_utils::llm_error_class::LlmErrorClass::ContextOverflow)
    )
}

/// Record of a single fallback attempt.
#[derive(Debug, Clone)]
pub struct FallbackAttempt {
    /// Provider name that was tried.
    pub provider: String,
    /// Model used in this attempt.
    pub model: String,
    /// Error that occurred, if any.
    pub error: Option<String>,
    /// Whether this attempt succeeded.
    pub success: bool,
}

/// Result of a fallback chain execution with detailed attempt information.
#[derive(Debug)]
pub struct FallbackResult {
    /// The final response if successful.
    pub response: Option<LLMResponse>,
    /// All attempts made during the fallback chain.
    pub attempts: Vec<FallbackAttempt>,
    /// The final error if all attempts failed.
    pub exhausted_error: Option<FallbackExhaustedError>,
}

/// Detailed error returned when all providers in the fallback chain have been exhausted.
#[derive(Debug, Clone)]
pub struct FallbackExhaustedError {
    /// Name of the fallback chain.
    pub chain_name: String,
    /// Total number of providers attempted.
    pub providers_attempted: usize,
    /// Total number of providers in the chain.
    pub total_providers: usize,
    /// Per-provider error details.
    pub errors: Vec<(String, String)>,
}

impl std::fmt::Display for FallbackExhaustedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "fallback chain '{}' exhausted: {}/{} providers attempted",
            self.chain_name, self.providers_attempted, self.total_providers
        )?;
        for (provider, error) in &self.errors {
            write!(f, "\n  - {}: {}", provider, error)?;
        }
        Ok(())
    }
}

impl std::error::Error for FallbackExhaustedError {}

/// Provider that tries multiple providers in order, with cooldown tracking
/// and automatic failover on retriable errors.
pub struct FallbackProvider {
    chain: Vec<FallbackEntry>,
    cooldown: Arc<CooldownTracker>,
    name: String,
    /// 链最近一次真实失败（BUG-20261230-013）。全冷却跳过路径的回退值：
    /// 此前零尝试时返回合成 `Unknown{"all providers in fallback chain
    /// exhausted"}`——非 retriable 且不在任何恢复环词表，agent loop 全部
    /// 恢复环（限流/瞬态/网络等待）都不接、直接终局，与本文件头注「429
    /// 限流重试仍由 nemesis-agent loop 的独立重试环承担」违约，且文案
    /// 撒谎（exhausted 暗示已尝试，实际零尝试）。存链的真实失败（冷却
    /// 正是它记账的），全跳过时原样返回：分类/可重试语义与真实根因都
    /// 保住，恢复环接手后按梯子重试，冷却到期自然恢复。仅在链上无任何
    /// 失败史（共享 tracker 预标记等测试/边缘形态）才落合成兜底。
    last_chain_error: parking_lot::Mutex<Option<FailoverError>>,
}

/// 一级 fallback 的装配输入（扩展计划）：config 无关——调用方（启动
/// 装配 / 运行期热切）把模型条目解析成本类型后交给装配单点。
pub struct FallbackLevel {
    /// config 里的模型别名（自引用跳过判定 + 日志定位用）。
    pub alias: String,
    /// 该级实际请求的模型名（resolve 后的去前缀名）。
    pub model: String,
    /// 该级 provider 构造参数。
    pub factory: crate::factory::FactoryConfig,
}

/// 装配 fallback 链（启动装配与运行期热切共用的**单一装配点**）。
///
/// 语义：`alias == primary_model` 的自引用级跳过（链里出现自己只会空转
/// 冷却）；单级 provider 构造失败 warn 跳过（诚实降级不阻断）；链只有
/// 主级（级别为空/全不可用）= 原样返回 `primary`（与无 fallback 声明的
/// 行为字节一致）；否则 [`FallbackProvider`] 包住（冷却/重试语义沿用
/// 既有实现，不重写）。
pub fn assemble_fallback_chain(
    primary_model: &str,
    primary: Arc<dyn LLMProvider>,
    levels: Vec<FallbackLevel>,
) -> Arc<dyn LLMProvider> {
    if levels.is_empty() {
        return primary;
    }
    let mut chain = vec![FallbackEntry {
        provider: primary,
        model: primary_model.to_string(),
    }];
    for level in levels {
        if level.alias == primary_model {
            tracing::debug!(
                "[Provider] fallback level '{}' is the primary itself — skipped",
                level.alias
            );
            continue;
        }
        match crate::factory::create_provider_or_null(&level.factory) {
            (p, None) => {
                tracing::info!(
                    "[Provider] fallback level '{}' ({}) resolved",
                    level.alias,
                    level.model
                );
                chain.push(FallbackEntry {
                    provider: p,
                    model: level.model,
                });
            }
            (_, Some(w)) => {
                tracing::warn!(
                    "[Provider] fallback '{}' provider create failed: {} — 跳过该级",
                    level.alias,
                    w
                );
            }
        }
    }
    if chain.len() > 1 {
        Arc::new(FallbackProvider::new(
            &format!("auto:{primary_model}"),
            chain,
        ))
    } else {
        tracing::warn!("[Provider] fallback levels configured but none usable — 单模型装配");
        chain.remove(0).provider
    }
}

impl FallbackProvider {
    /// Create a new fallback provider with the given chain.
    /// Providers are tried in order; unavailable ones (in cooldown) are skipped.
    pub fn new(name: &str, chain: Vec<FallbackEntry>) -> Self {
        tracing::info!(
            name = name,
            chain_length = chain.len(),
            "[Provider] Created fallback provider chain"
        );
        Self {
            chain,
            cooldown: Arc::new(CooldownTracker::new()),
            name: name.to_string(),
            last_chain_error: parking_lot::Mutex::new(None),
        }
    }

    /// Create with a shared cooldown tracker.
    pub fn with_cooldown(
        name: &str,
        chain: Vec<FallbackEntry>,
        cooldown: Arc<CooldownTracker>,
    ) -> Self {
        Self {
            chain,
            cooldown,
            name: name.to_string(),
            last_chain_error: parking_lot::Mutex::new(None),
        }
    }

    /// Get the cooldown tracker reference.
    pub fn cooldown(&self) -> Arc<CooldownTracker> {
        Arc::clone(&self.cooldown)
    }

    /// Get the number of entries in the chain.
    pub fn chain_len(&self) -> usize {
        self.chain.len()
    }

    /// Execute the fallback chain for image/vision requests.
    ///
    /// Simpler than `execute_detailed`: no cooldown checks (image endpoints
    /// have different rate limits). Image dimension/size errors abort immediately
    /// (non-retriable).
    pub async fn execute_image(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> FallbackResult {
        let mut attempts = Vec::new();
        let mut errors = Vec::new();

        if self.chain.is_empty() {
            return FallbackResult {
                response: None,
                attempts,
                exhausted_error: Some(FallbackExhaustedError {
                    chain_name: self.name.clone(),
                    providers_attempted: 0,
                    total_providers: 0,
                    errors: vec![],
                }),
            };
        }

        for (i, entry) in self.chain.iter().enumerate() {
            let provider_name = entry.provider.name();
            // 每级恒用本级装配模型名（entry.model），级名
            // 缺失才退调用方请求名——详见 chat() 内同款注记。
            let effective_model = if entry.model.is_empty() {
                model
            } else {
                &entry.model
            };

            match entry
                .provider
                .chat(messages, tools, effective_model, options)
                .await
            {
                Ok(resp) => {
                    attempts.push(FallbackAttempt {
                        provider: provider_name.to_string(),
                        model: effective_model.to_string(),
                        error: None,
                        success: true,
                    });
                    return FallbackResult {
                        response: Some(resp),
                        attempts,
                        exhausted_error: None,
                    };
                }
                Err(err) => {
                    let error_msg = format!("{}", err);
                    errors.push((provider_name.to_string(), error_msg.clone()));

                    // Image dimension/size errors are non-retriable.
                    let msg_lower = error_msg.to_lowercase();
                    if crate::error_classifier::is_image_dimension_error(&msg_lower)
                        || crate::error_classifier::is_image_size_error(&msg_lower)
                    {
                        attempts.push(FallbackAttempt {
                            provider: provider_name.to_string(),
                            model: effective_model.to_string(),
                            error: Some(error_msg),
                            success: false,
                        });
                        return FallbackResult {
                            response: None,
                            attempts,
                            exhausted_error: Some(FallbackExhaustedError {
                                chain_name: self.name.clone(),
                                providers_attempted: errors.len(),
                                total_providers: self.chain.len(),
                                errors,
                            }),
                        };
                    }

                    attempts.push(FallbackAttempt {
                        provider: provider_name.to_string(),
                        model: effective_model.to_string(),
                        error: Some(error_msg),
                        success: false,
                    });

                    // If this was the last candidate, return exhausted.
                    if i == self.chain.len() - 1 {
                        return FallbackResult {
                            response: None,
                            attempts,
                            exhausted_error: Some(FallbackExhaustedError {
                                chain_name: self.name.clone(),
                                providers_attempted: errors.len(),
                                total_providers: self.chain.len(),
                                errors,
                            }),
                        };
                    }
                }
            }
        }

        FallbackResult {
            response: None,
            attempts,
            exhausted_error: Some(FallbackExhaustedError {
                chain_name: self.name.clone(),
                providers_attempted: errors.len(),
                total_providers: self.chain.len(),
                errors,
            }),
        }
    }

    /// Resolve fallback candidates from a configuration string.
    ///
    /// Takes a comma-separated list of "provider/model" entries and deduplicates them.
    pub fn resolve_candidates<'a>(
        chain: &'a [FallbackEntry],
        _model_override: &str,
    ) -> Vec<&'a FallbackEntry> {
        let mut seen = std::collections::HashSet::new();
        chain
            .iter()
            .filter(|entry| {
                let key = format!("{}:{}", entry.provider.name(), entry.model);
                if seen.contains(&key) {
                    false
                } else {
                    seen.insert(key);
                    true
                }
            })
            .collect()
    }

    /// Execute the fallback chain with detailed attempt tracking.
    pub async fn execute_detailed(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> FallbackResult {
        let mut attempts = Vec::new();
        let mut errors = Vec::new();

        if self.chain.is_empty() {
            return FallbackResult {
                response: None,
                attempts,
                exhausted_error: Some(FallbackExhaustedError {
                    chain_name: self.name.clone(),
                    providers_attempted: 0,
                    total_providers: 0,
                    errors: vec![],
                }),
            };
        }

        for entry in &self.chain {
            let provider_name = entry.provider.name();
            // 同 chat() 同款——entry.model 优先。
            let effective_model = if entry.model.is_empty() {
                model
            } else {
                &entry.model
            };
            // 冷却键级唯一（同 chat()，见 cooldown_key 注记）。
            let cooldown_k = cooldown_key(entry, effective_model);

            if !self.cooldown.is_available(&cooldown_k) {
                tracing::debug!(
                    provider = provider_name,
                    model = effective_model,
                    "[Provider] Skipping provider in cooldown during detailed execution"
                );
                attempts.push(FallbackAttempt {
                    provider: provider_name.to_string(),
                    model: effective_model.to_string(),
                    error: Some("skipped: in cooldown".to_string()),
                    success: false,
                });
                continue;
            }

            match entry
                .provider
                .chat(messages, tools, effective_model, options)
                .await
            {
                Ok(resp) => {
                    self.cooldown.mark_success(&cooldown_k);
                    tracing::info!(
                        provider = provider_name,
                        model = effective_model,
                        "[Provider] Fallback chain succeeded"
                    );
                    attempts.push(FallbackAttempt {
                        provider: provider_name.to_string(),
                        model: effective_model.to_string(),
                        error: None,
                        success: true,
                    });
                    return FallbackResult {
                        response: Some(resp),
                        attempts,
                        exhausted_error: None,
                    };
                }
                Err(err) => {
                    // 冷却作用域闸（BUG-20261212-060）：请求级错误不计入。
                    if cools_down_level(&err) {
                        let reason = err.reason();
                        // 服务端 Retry-After 优先于公式退避（hint 为 None 时公式生效）。
                        self.cooldown
                            .mark_failure(&cooldown_k, reason, err.retry_after_hint());
                    }
                    let error_msg = format!("{}", err);
                    tracing::warn!(
                        provider = provider_name,
                        model = effective_model,
                        error = %error_msg,
                        retriable = err.is_retriable(),
                        "[Provider] Fallback attempt failed"
                    );
                    errors.push((provider_name.to_string(), error_msg.clone()));
                    attempts.push(FallbackAttempt {
                        provider: provider_name.to_string(),
                        model: effective_model.to_string(),
                        error: Some(error_msg),
                        success: false,
                    });

                    if !err.is_retriable() {
                        return FallbackResult {
                            response: None,
                            attempts,
                            exhausted_error: Some(FallbackExhaustedError {
                                chain_name: self.name.clone(),
                                providers_attempted: errors.len(),
                                total_providers: self.chain.len(),
                                errors,
                            }),
                        };
                    }
                }
            }
        }

        FallbackResult {
            response: None,
            attempts,
            exhausted_error: Some(FallbackExhaustedError {
                chain_name: self.name.clone(),
                providers_attempted: errors.len(),
                total_providers: self.chain.len(),
                errors,
            }),
        }
    }
}

#[async_trait]
impl LLMProvider for FallbackProvider {
    async fn chat(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        if self.chain.is_empty() {
            return Err(FailoverError::Unknown {
                provider: self.name.clone(),
                message: "no providers in fallback chain".to_string(),
            });
        }

        let mut last_error: Option<FailoverError> = None;

        for (chain_idx, entry) in self.chain.iter().enumerate() {
            let provider_name = entry.provider.name();

            // 根修：每级恒用**本级装配模型名**（entry.model），
            // 级名缺失才退调用方请求名。旧语义（调用方非空名覆盖所有级）在
            // 生产装配形态下恒错：agent_factory fallback_to 链每级带自己的
            // resolve 模型名，而 ProviderAdapter 对 loop 的调用恒传非空主模
            // 型别名 → 备用 provider 的 api_base 收到主模型名 → 真实上游
            // 400 model not exist（不可重试）→ 跨模型故障转移从未生效过。
            // mock 测试不模拟 400，错误语义被测试钉住未暴露。主级
            // entry.model == 调用方名（装配契约：primary_model），字节不变。
            let effective_model = if entry.model.is_empty() {
                model
            } else {
                &entry.model
            };
            // 冷却键级唯一（lane 名恒同，不能单独做键——见 cooldown_key 注记）。
            let cooldown_k = cooldown_key(entry, effective_model);

            // Skip providers in cooldown
            if !self.cooldown.is_available(&cooldown_k) {
                tracing::debug!(
                    provider = provider_name,
                    model = effective_model,
                    "[Provider] Skipping provider in cooldown"
                );
                continue;
            }

            match entry
                .provider
                .chat(messages, tools, effective_model, options)
                .await
            {
                Ok(mut resp) => {
                    self.cooldown.mark_success(&cooldown_k);
                    // 降级事实章（fallback 用户面标注第一跳）：应答来自
                    // 非首级（主级本次失败或冷却中被跳过）= 用户应知道的
                    // 降级——在 extra 内部键盖章随响应上行，llm_bridge
                    // ProviderAdapter 取件后从 extra 移除（内部键不进
                    // raw 日志/序列化面）。首级成功零开销直通。
                    if chain_idx > 0 {
                        let primary = if self.chain[0].model.is_empty() {
                            model.to_string()
                        } else {
                            self.chain[0].model.clone()
                        };
                        resp.extra.insert(
                            "_served_by_fallback".to_string(),
                            serde_json::json!(format!(
                                "{primary} → {provider_name}/{effective_model}"
                            )),
                        );
                    }
                    return Ok(resp);
                }
                Err(err) => {
                    // 冷却作用域闸（BUG-20261212-060）：请求级错误不计入。
                    if cools_down_level(&err) {
                        let reason = err.reason();
                        // 同 detailed 路径——Retry-After hint 优先于公式退避。
                        self.cooldown
                            .mark_failure(&cooldown_k, reason, err.retry_after_hint());
                    }
                    // 链失败史记账（BUG-20261230-013）：全冷却跳过路径的
                    // 回退值。retriable/终态都记——终态失败同样让级进冷却，
                    // 冷却窗口内的全跳过请求同样需要一个可分类的错误。
                    *self.last_chain_error.lock() = Some(err.clone());

                    // Classify the error for additional context
                    let error_msg = format!("{}", err);
                    if let Some(classified) =
                        classify_error(&error_msg, provider_name, effective_model)
                    {
                        tracing::warn!(
                            provider = provider_name,
                            model = effective_model,
                            reason = ?classified.reason(),
                            "provider failed, classified error"
                        );
                    }

                    if !err.is_retriable() {
                        // Non-retriable: return immediately
                        return Err(err);
                    }

                    last_error = Some(err);
                }
            }
        }

        // All providers exhausted
        if let Some(e) = last_error {
            return Err(e);
        }
        // 全冷却跳过（零尝试）路径（BUG-20261230-013）：优先返回链的真实
        // 失败（冷却正是它记账的），分类/可重试语义与真实根因都保住——
        // agent loop 恢复环接手、冷却到期自然恢复；仅链上无任何失败史
        // （共享 tracker 预标记等边缘形态）才落合成兜底。
        if let Some(e) = self.last_chain_error.lock().clone() {
            return Err(e);
        }
        Err(FailoverError::Unknown {
            provider: self.name.clone(),
            message: "all providers in fallback chain exhausted".to_string(),
        })
    }

    fn stream_preferred(&self, model: &str) -> bool {
        // 与 default_model 同约定：主级（chain 首）的偏好即整链 wire 形态——
        // 非流式回落最终走 chat() 全链轮转，这里只定主级形态。
        self.chain
            .first()
            .map(|e| e.provider.stream_preferred(model))
            .unwrap_or(false)
    }

    fn default_model(&self) -> &str {
        self.chain
            .first()
            .map(|e| e.provider.default_model())
            .unwrap_or("")
    }

    fn name(&self) -> &str {
        &self.name
    }
}

#[cfg(test)]
mod cooldown_scope_tests;
#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
