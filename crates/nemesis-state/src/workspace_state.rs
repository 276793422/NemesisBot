//! Persistent workspace state manager.
//!
//! Mirrors Go `module/state/state.go` — provides atomic save/load of workspace
//! state (last channel, last chat ID, timestamp).

use chrono::{DateTime, Local};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

/// Persistent workspace state.
/// Stored as JSON in `<workspace>/state/state.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceState {
    /// Last channel used for communication (e.g. "web:user123").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_channel: String,
    /// Last chat ID used for communication.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_chat_id: String,
    /// Timestamp of the last state update.
    #[serde(default = "Local::now")]
    pub timestamp: DateTime<Local>,
}

impl Default for WorkspaceState {
    fn default() -> Self {
        Self {
            last_channel: String::new(),
            last_chat_id: String::new(),
            timestamp: Local::now(),
        }
    }
}

/// Manager for persistent workspace state with atomic saves.
///
/// Uses a temp-file + rename pattern to ensure the state file is never corrupted
/// even if the process crashes during a write.
pub struct WorkspaceStateManager {
    #[allow(dead_code)]
    workspace: PathBuf,
    state: Arc<RwLock<WorkspaceState>>,
    state_file: PathBuf,
    /// 测试钩子（仅 test 构建）：快照→落盘之间注入**一次性**停顿（首个
    /// 保存消费后归零），确定性复现并发保存交错（release 构建不存在）。
    #[cfg(test)]
    save_delay_ms: std::sync::atomic::AtomicU64,
    /// 测试钩子（仅 test 构建）：停顿钩子消费后置位不清零（事实锁存）——
    /// 回归测试事件驱动等待并发方进窗，替代盲 sleep 时钟假设
    /// （BUG-20261202-036）。
    #[cfg(test)]
    save_delay_entered: std::sync::atomic::AtomicBool,
}

impl WorkspaceStateManager {
    /// Create a new state manager for the given workspace directory.
    ///
    /// Creates `<workspace>/state/` if it doesn't exist. If the new state file
    /// doesn't exist, attempts to migrate from the old location
    /// (`<workspace>/state.json`).
    pub fn new(workspace: impl Into<PathBuf>) -> Arc<Self> {
        let workspace = workspace.into();
        // 委托 nemesis-path 唯一拼接点。
        let state_dir = nemesis_path::resolve_state_dir_in_workspace(&workspace);
        let state_file = state_dir.join("state.json");
        let old_state_file = workspace.join("state.json");

        // Create state directory if it doesn't exist
        let _ = fs::create_dir_all(&state_dir);

        let state = WorkspaceState::default();

        let mgr = Arc::new(Self {
            workspace,
            state: Arc::new(RwLock::new(state)),
            state_file,
            #[cfg(test)]
            save_delay_ms: std::sync::atomic::AtomicU64::new(0),
            #[cfg(test)]
            save_delay_entered: std::sync::atomic::AtomicBool::new(false),
        });

        // Try to load from new location first
        if !mgr.state_file.exists() {
            // New file doesn't exist, try migrating from old location.
            // (BUG-20261114-026) 旧位置文件**存在但**读/解析失败必须 loud——
            // 静默跳过 = 迁移永不重试 + 旧文件残留，用户无从知晓。
            // 旧文件不存在（全新工作区）是常态路径，不告警。
            if old_state_file.exists() {
                let loaded = fs::read_to_string(&old_state_file)
                    .map_err(|e| format!("read {:?}: {}", old_state_file, e))
                    .and_then(|data| {
                        serde_json::from_str::<WorkspaceState>(&data)
                            .map_err(|e| format!("parse {:?}: {}", old_state_file, e))
                    });
                match loaded {
                    Ok(state) => {
                        *mgr.state.write() = state;
                        // Migrate to new location.（BUG-20261129-014）落盘
                        // 失败必须 loud——读/解析失败臂（BUG-20261114-026）
                        // 已 loud，落盘臂此前 `let _ =` 静默吞错 + info 无条件
                        // 宣称「migrated」：磁盘满/权限/state 段被文件占位等
                        // 落盘失败时日志谎报迁移成功、失败零痕迹。失败时内存
                        // 态仍保留旧值（数据有效，下次 set_* 照常落新位置），
                        // 旧文件保留现场（重启迁移重试路径不变）。
                        match mgr.save_atomic() {
                            Ok(()) => tracing::info!(
                                "state: migrated state from {:?} to {:?}",
                                old_state_file,
                                mgr.state_file
                            ),
                            Err(e) => tracing::warn!(
                                error = %e,
                                "state: 迁移读入成功但落盘失败，按内存态继续（旧文件保留现场，下次保存/重启迁移重试）"
                            ),
                        }
                    }
                    Err(e) => tracing::warn!(
                        error = %e,
                        "state: 旧位置 state.json 存在但迁移失败，按空状态继续（下次保存覆盖残留，旧文件保留现场）"
                    ),
                }
            }
        } else if let Err(e) = mgr.load() {
            // (BUG-20261114-026) 构造期加载失败不能静默——与 AuthStore::new
            // 同族同纪律：盘上文件损坏时调用方只看到空状态，下次
            // set_last_channel/set_last_chat_id 会以默认空态覆盖盘上残留，
            // last_channel/last_chat_id 无声丢失（heartbeat 结果路由静默
            // 降级为「无通道可投」）。loud 留痕让损失可追溯。
            // load() 对「文件不存在」返回 Ok（空串约定），Err 必为真损坏。
            tracing::warn!(
                error = %e,
                "state: state.json 加载失败（损坏或不可读），按默认空状态继续（下次保存会覆盖盘上残留）"
            );
        }

        mgr
    }

    /// Atomically update the last channel and save.
    pub fn set_last_channel(&self, channel: &str) -> Result<(), String> {
        // 变异+快照+落盘全程同一把写锁——旧形态变异锁
        // 释放后 save_atomic 重新取读锁快照，「快照→rename」对无闸：两写
        // 并发（主 loop max_concurrent_turns 生产默认 8，并发 turn 各自
        // record_last_channel）时旧快照的 rename 可晚于新快照落盘
        // （last-rename-wins = 磁盘丢更新，重启后 last_channel 回退）。
        // 同族（session 侧已修 save_gate，本位点横向扫漏）。
        // 状态文件极小，写锁持穿 fsync 的争用代价可忽略。
        let mut state = self.state.write();
        state.last_channel = channel.to_string();
        state.timestamp = Local::now();
        self.persist(&state)
    }

    /// Atomically update the last chat ID and save.
    pub fn set_last_chat_id(&self, chat_id: &str) -> Result<(), String> {
        // 同 set_last_channel——变异+快照+落盘同一把写锁。
        let mut state = self.state.write();
        state.last_chat_id = chat_id.to_string();
        state.timestamp = Local::now();
        self.persist(&state)
    }

    /// Get the last channel from the state.
    pub fn get_last_channel(&self) -> String {
        self.state.read().last_channel.clone()
    }

    /// Get the last chat ID from the state.
    pub fn get_last_chat_id(&self) -> String {
        self.state.read().last_chat_id.clone()
    }

    /// Get the timestamp of the last state update.
    pub fn get_timestamp(&self) -> DateTime<Local> {
        self.state.read().timestamp
    }

    /// Get a snapshot of the entire workspace state.
    pub fn snapshot(&self) -> WorkspaceState {
        self.state.read().clone()
    }

    /// 序列化给定状态快照并原子落盘。调用方必须**已持 state 写锁**且覆盖
    /// 「变异→本函数落盘」整段——锁跨度分离即复现 竞态
    /// （旧快照 rename 晚落覆盖新值）。测试钩子停顿也在锁内（并发方在写锁
    /// 上排队，无法插入交错窗口）。
    fn persist(&self, state: &WorkspaceState) -> Result<(), String> {
        let data =
            serde_json::to_string_pretty(state).map_err(|e| format!("marshal state: {}", e))?;
        // 测试钩子：确定性制造「快照后、落盘前」的并发窗口（仅 test 构建；
        // 一次性——首个保存消费后归零）。 红证/回归锁用。
        #[cfg(test)]
        {
            let d = self
                .save_delay_ms
                .swap(0, std::sync::atomic::Ordering::SeqCst);
            if d > 0 {
                self.save_delay_entered
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                std::thread::sleep(std::time::Duration::from_millis(d));
            }
        }
        nemesis_utils::file::write_file_atomic(
            &self.state_file.to_string_lossy(),
            data.as_bytes(),
            0o644,
        )
        .map_err(|e| format!("atomic write state file: {e}"))
    }

    /// 迁移路径专用（new() 旧位置收编）：写锁内快照+落盘。
    fn save_atomic(&self) -> Result<(), String> {
        let state = self.state.write();
        self.persist(&state)
    }

    /// 装备一次性「快照后、落盘前」停顿（测试钩子，仅 test 构建）。
    #[cfg(test)]
    fn test_arm_save_delay_ms(&self, ms: u64) {
        self.save_delay_ms
            .store(ms, std::sync::atomic::Ordering::SeqCst);
    }

    /// 事件驱动等待并发保存方真实进入停顿窗口（消费标志置位），上限 5s
    /// （测试钩子，仅 test 构建；BUG-20261202-036）。
    #[cfg(test)]
    fn wait_save_delay_entered(&self) -> bool {
        for _ in 0..5000 {
            if self
                .save_delay_entered
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        false
    }

    /// Load state from disk.
    ///
    /// 契约（new() 的 BUG-20261114-026 注释所依赖，BUG-20261119-190 兑现）：
    /// 文件不存在 = 空态，返回 `Ok(())`；`Err` 必为真损坏（读失败/解析失败）。
    /// 旧实现 map_err 把「不存在」映射成空 String 错误值后 `?` 照常传播
    /// `Err("")`——契约宣称的 Ok 从未成立（唯一调用方靠前置 exists 检查
    /// 兜住不可达；未来任何直接调用方都会把全新工作区当损坏）。
    fn load(&self) -> Result<(), String> {
        let data = match fs::read_to_string(&self.state_file) {
            Ok(data) => data,
            // File doesn't exist yet, that's OK（空态非错误）。
            Err(_) if !self.state_file.exists() => return Ok(()),
            Err(e) => return Err(format!("read state file: {}", e)),
        };

        // Empty file = empty state
        if data.is_empty() {
            return Ok(());
        }

        let loaded: WorkspaceState =
            serde_json::from_str(&data).map_err(|e| format!("unmarshal state: {}", e))?;
        *self.state.write() = loaded;
        Ok(())
    }
}

/// Check if a channel name is an internal channel.
/// Mirrors Go `constants.IsInternalChannel`.
/// 委托仓内统一定义 `nemesis_types::is_internal_channel`
/// （收编，本文件原为手抄常量副本）。
pub fn is_internal_channel(channel: &str) -> bool {
    nemesis_types::is_internal_channel(channel)
}

#[cfg(test)]
mod tests;
