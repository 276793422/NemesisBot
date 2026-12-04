//! NemesisBot - Skills System
//!
//! Skill loading, remote registry, linting, quality scoring, signing,
//! security checking, and management.

pub mod clawhub_registry;
pub mod github_registry;
pub mod github_tree;
pub mod install_gate;
pub mod installer;
pub mod learned;
pub mod lint;
pub mod loader;
pub mod lockfile;
pub mod mock_registry;
pub mod modelscope_registry;
pub mod quality;
pub mod registry;
pub mod search_cache;
pub mod security_check;
pub mod security_rules;
#[cfg(feature = "security")]
pub mod signer;
#[cfg(test)]
mod test_util;
pub mod trust;
pub mod types;
pub mod url_enc;
