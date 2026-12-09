//! Migration utilities for NemesisBot data.

pub mod config;
pub mod migrate;
pub mod openclaw_config;
pub mod workspace;

/// src 与 dst 内容相同（幂等短路判定，BUG-20261205-039）。
/// dst 缺席或读侧任一失败按「不同」处理——保守走备份+覆盖原路径。
pub(crate) fn content_identical(src: &std::path::Path, dst: &std::path::Path) -> bool {
    if !dst.exists() {
        return false;
    }
    match (std::fs::read(src), std::fs::read(dst)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub use config::{
    MigrateConfig, get_bool, get_bool_or_default, get_float, get_int, get_map, get_string,
    get_string_slice, hashmap_to_value, rewrite_workspace_path,
};
pub use migrate::{
    FullMigrationAction, FullMigrationActionType, FullMigrationResult, MigrateOptions, Migrator,
    confirm, execute, plan, print_plan, print_summary, run_full_migration,
};
pub use openclaw_config::{
    convert_config, find_openclaw_config, load_openclaw_config, merge_config,
};
pub use workspace::{MigrationPlan, MigrationResult, WorkspaceMigrator, migrate_workspace};
