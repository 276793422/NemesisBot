//! NemesisBot - Core shared types
//!
//! This crate defines all shared types, traits, error types, and constants
//! used across the NemesisBot system.

pub mod agent;
pub mod approval_journal;
pub mod capability;
pub mod channel;
pub mod cluster;
pub mod config;
pub mod constants;
pub mod danger_patterns;
pub mod error;
pub mod forge;
pub mod memory;
pub mod provider;
pub mod resources;
pub mod safety;
pub mod security;
pub mod token_estimate;
pub mod tools;
pub mod traits;
pub mod utils;
pub mod workflow;

// Re-export commonly used constants
// （零消费死常量已删除；运行参数唯一依据在各子系统，
// 见 constants.rs 模块注释。）
pub use constants::{
    BUS_CHANNEL_CAPACITY, CLEANUP_INTERVAL_SECS, CLUSTER_CONTINUATION_PREFIX, INTERNAL_CHANNELS,
    RPC_CHANNEL_TIMEOUT_SECS, RPC_CORRELATION_PREFIX, is_internal_channel,
};
// Test modules
#[cfg(test)]
mod tests;

#[cfg(test)]
mod additional_tests;

#[cfg(test)]
mod constants_tests;

#[cfg(test)]
mod danger_patterns_tests;

#[cfg(test)]
mod memory_tests;

#[cfg(test)]
mod resources_tests;

#[cfg(test)]
mod safety_tests;

#[cfg(test)]
mod token_estimate_tests;
