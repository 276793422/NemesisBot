//! NemesisBot - LLM Providers
//!
//! Provider management, routing strategies, failover, and LLM driver implementations.

/// Provider 成功响应体有帽读取（BUG-20261115-024 统一入口）。
pub mod body_cap;
pub mod failover;
pub mod http_provider;
pub mod null_provider;
pub mod openai_compat;
pub mod router;
pub mod stream_util;
pub mod tool_call_repair;
pub mod types;

pub mod anthropic;
pub mod claude_cli;
pub mod cli_child;
pub mod codex;
pub mod codex_cli;
pub mod codex_credentials;
pub mod cooldown;
/// SEC-002 Debug 脱敏共享件（BUG-20261111-068 家族 providers 侧补漏）。
pub(crate) mod debug_redact;
pub mod default_slot;
/// 强度翻译：reasoning_effort → openai 兼容请求体补丁（HttpCompat lane）。
pub mod effort_translate;
pub mod error_classifier;
pub mod factory;
pub mod fallback_provider;
pub mod github_copilot;
/// 图像生成独立 lane（images-openai；集群专业职能框架）。
pub mod images;
pub mod lane_hook;
pub mod model_ref;
pub mod think_strip;
pub mod tool_call_extract;

#[cfg(test)]
mod debug_redact_tests;
