//! Skill installer - downloads, validates, and installs skills.
//!
//! Handles:
//! - GitHub-based skill download（legacy 单文件 + pinned 全树两路）
//! - 安装门单一漏斗：验签 → pin+完整性 → 安全扫描 → 版本龄 →
//!   审批卡 → lockfile 记账，任何一环 block 即终止并给可读理由
//! - Pre-install lint + quality checks
//! - Post-install validation
//! - Origin tracking metadata
//! - Registry-based installation

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use tracing::{debug, info, warn};

use nemesis_types::error::{NemesisError, Result};
use serde::{Deserialize, Serialize};

use crate::install_gate::{InstallDecision, InstallPlan, PlanFile, SharedInstallGate};
use crate::lockfile::{LockedSkill, SkillsLockfile};
use crate::security_check::check_skill_security_dir;
use crate::trust::{TrustState, VerificationOutcome};
use crate::types::{
    AvailableSkill, InstallResult, SecurityCheckResult, SkillOrigin, validate_skill_identifier,
};

/// 浏览器 UA（GitHub API 要求 User-Agent，测试服务器无所谓）。
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// skills.lock.json 写串行锁（同类横扫）：[`Installer::record_lockfile_entry`]
/// 与 uninstall 的记账移除都是 load→改→save 的 RMW，并发安装/卸载时后写者以
/// 旧快照整体覆盖先写者丢记账；只串行写者——读路径（verify/drift）吃 save
/// 的原子性，无需入锁（对齐 learned::MANIFEST_WRITE_LOCK 先例）。
static LOCKFILE_WRITE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// 安装落位临界区互斥——exists 检查→rename 落位→记账
/// 三段必须原子（并发同名安装不得双双通过 exists 检查后互相覆盖/一输一赢
/// 静默串台）。临界区全同步无 await，parking_lot 停等安全；异步审批在锁外。
/// 技能安装是低频管理操作，全局一把锁足够（毫秒级落位段）。
static INSTALL_COMMIT_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// （复评）：进程内 in-flight 回滚备份登记表。键 = 备份目录
/// **完整路径**（非 slug——并发测试/多 workspace 下同名 slug 的备份互不
/// 误伤）。进程退出登记表随之消失，「上次进程死在窗口内的备份」自动变回
/// 真遗孤，下次启动的恢复式清扫照常收编——跨重启语义不变。
static INFLIGHT_BACKUPS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashSet<PathBuf>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashSet::new()));

/// BUG-20261118-172：staging 韧性删除统一走 spawn_blocking（fsutil.rs
/// LOW-5 家族纪律——remove_dir_all_resilient 内部 thread::sleep 退避最坏
/// ~4.4s/次，直跑 tokio worker 会阻塞 executor）。async 装配路径
/// （plan_github_install / commit_install / install）的 staging 清理点
/// 统一经此。**不得在 INSTALL_COMMIT_LOCK 临界区内 await**——见
/// [`commit_staging_sync`] / [`place_staging_sync`] 的锁外 deferred 模式。
async fn rm_staging_resilient(staging: &Path) {
    let p = staging.to_path_buf();
    let _ =
        tokio::task::spawn_blocking(move || nemesis_utils::fsutil::remove_dir_all_resilient(&p))
            .await;
}

/// GitHub 落位临界区内的同步落位步（BUG-20261118-172：INSTALL_COMMIT_LOCK
/// 段内禁 await——parking_lot guard 跨 await 即 GuardNoSend、future 失
/// Send。建父目录 + rename 纯同步；失败不就地清理 staging，由调用方在
/// 锁外统一 deferred 韧性清理）。
fn commit_staging_sync(staging: &Path, target: &Path) -> Result<()> {
    // skills/ 父目录可能尚不存在（Windows rename 不自动建父目录）。
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(NemesisError::Io)?;
    }
    std::fs::rename(staging, target).map_err(NemesisError::Io)
}

/// Registry 落位临界区内的同步落位步（BUG-20261118-172：同上段内禁
/// await；staging 不存在 = registry 没写任何文件——建空目录落位，保持
/// 历史行为）。
fn place_staging_sync(staging: &Path, target: &Path) -> Result<()> {
    // skills/ 父目录可能尚不存在。
    if let Some(parent) = target.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return Err(NemesisError::Io(e));
    }
    if staging.exists() {
        std::fs::rename(staging, target).map_err(NemesisError::Io)
    } else {
        std::fs::create_dir_all(target).map_err(NemesisError::Io)
    }
}

/// staging 遗孤清扫同步逻辑体（BUG-20261206-097：从
/// [`SkillInstaller::sweep_stale_staging`] 抽出——函数内含
/// `remove_dir_all_resilient` 韧性删除（退避最坏 ~4.4s/条），async 调用方
/// 必须经 spawn_blocking 包装（BUG-20261118-172 家族纪律）。
fn sweep_stale_staging_sync(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    // 时钟早于 epoch+24h（无 RTC 虚机/容器时钟漂到 1970-01-01）时
    // checked_sub 返 None——裸减 `now - 24h` 在此场景 panic。cutoff
    // 拿不到时跳过本轮清扫：best-effort 清扫（见函数文档）保守不删，
    // 与同文件 new_install_tx 的 unwrap_or(0) 同一容错哲学。
    let Some(cutoff) = std::time::SystemTime::now().checked_sub(Duration::from_secs(24 * 3600))
    else {
        debug!("sweeping skill staging skipped: system clock earlier than epoch+24h");
        return;
    };
    for ent in entries.flatten() {
        let stale = ent
            .metadata()
            .and_then(|m| m.modified())
            .map(|t| t < cutoff)
            .unwrap_or(false);
        if stale {
            debug!("sweeping stale skill staging: {}", ent.path().display());
            nemesis_utils::fsutil::remove_dir_all_resilient(ent.path());
        }
    }
}

/// 回滚备份恢复式清扫同步逻辑体（BUG-20261206-097：从
/// [`SkillInstaller::recover_stale_rollbacks`] 抽出——函数内含韧性删除 +
/// rename，async 调用方必须经 spawn_blocking 包装）。
fn recover_stale_rollbacks_sync(workspace: &Path) -> Vec<PathBuf> {
    let mut recovered = Vec::new();
    let Ok(entries) = std::fs::read_dir(workspace.join(".skill-rollback")) else {
        return recovered;
    };
    for ent in entries.flatten() {
        let backup = ent.path();
        if SkillInstaller::inflight_backup_registered(&backup) {
            debug!(
                "skipping in-flight skill rollback backup: {}",
                backup.display()
            );
            continue;
        }
        // 备份命名 `<slug>.old-<pid>-<millis>`；按**最后一个** ".old-" 分隔
        // 取 slug 段（split('.') 首段切分对含点 slug
        // 错误——"my.skill.old-…" 被解析成 "my"，恢复错名 / 误删唯一备份；
        // slug 本身可合法含点）。无 ".old-" 标记的外来文件跳过不碰。
        let Some(slug) = ent
            .file_name()
            .to_string_lossy()
            .rsplit_once(".old-")
            .map(|(slug, _)| slug.to_string())
        else {
            continue;
        };
        if slug.is_empty() {
            continue;
        }
        let target = workspace.join("skills").join(&slug);
        if target.exists() {
            debug!("removing stale skill rollback backup: {}", backup.display());
            nemesis_utils::fsutil::remove_dir_all_resilient(&backup);
        } else if std::fs::rename(&backup, &target).is_ok() {
            info!("recovered skill rollback backup to {}", target.display());
            recovered.push(target);
        } else {
            warn!(
                "failed to recover skill rollback backup {} (kept for retry)",
                backup.display()
            );
        }
    }
    recovered
}

/// GitHub 安装结果（pinned 路径）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallOutcome {
    /// 技能名（目标目录名）。
    pub slug: String,
    /// 来源（`github:<owner>/<repo>`）。
    pub source: String,
    /// 锁定的 commit SHA。
    pub commit: String,
    /// 信任四态。
    pub trust: TrustState,
    /// 实际安装文件数。
    pub files_installed: usize,
    /// 完整审批卡。
    pub plan: InstallPlan,
}

/// Skill installer that manages downloading and installing skills from registries.
pub struct SkillInstaller {
    workspace: PathBuf,
    // Arc 包装：agent `install_skill` 工具持 `Arc<RegistryManager>` 共享
    // 句柄（漏斗接线），经 `set_registry_manager_shared`
    // 注入同一实例；`set_registry_manager` 对 owned 值透明包 Arc。
    registry_manager: Option<std::sync::Arc<crate::registry::RegistryManager>>,
    github_base_url: String,
    /// GitHub API base（commit 解析；测试 seam 可换 wiremock）。
    github_api_url: String,
    /// `skills.allow_unsigned`（默认 true 兼容存量，false = strict 拒绝无签名）。
    allow_unsigned: bool,
    /// `skills.min_age_days`（默认 0 = 关）。
    min_age_days: i64,
    /// `skills.min_age_policy`（"warn" | "block"）。
    min_age_policy: String,
    /// TrustStore 文件路径（默认 `<workspace>/config/skill_trust.json`）。
    trust_store_path: Option<PathBuf>,
    /// 装前审批门（None = AlwaysAllow，等价 `skills.install_approval=false`）。
    install_gate: Mutex<Option<SharedInstallGate>>,
    last_security_check: Mutex<Option<SecurityCheckResult>>,
}

impl SkillInstaller {
    /// Create a new installer for the given workspace directory.
    pub fn new(workspace: &str) -> Self {
        Self {
            workspace: PathBuf::from(workspace),
            registry_manager: None,
            github_base_url: "https://raw.githubusercontent.com".to_string(),
            github_api_url: "https://api.github.com".to_string(),
            allow_unsigned: true,
            min_age_days: 0,
            min_age_policy: "warn".to_string(),
            trust_store_path: None,
            install_gate: Mutex::new(None),
            last_security_check: Mutex::new(None),
        }
    }

    /// Set the registry manager for advanced installation features.
    pub fn set_registry_manager(&mut self, manager: crate::registry::RegistryManager) {
        self.registry_manager = Some(std::sync::Arc::new(manager));
    }

    /// Inject an already-shared registry manager (agent `install_skill` tool
    /// holds the same `Arc` as the loop's find_skills tools — same instance,
    /// same registries).
    pub fn set_registry_manager_shared(
        &mut self,
        manager: std::sync::Arc<crate::registry::RegistryManager>,
    ) {
        self.registry_manager = Some(manager);
    }

    /// Set the GitHub base URL (for testing).
    pub fn set_github_base_url(&mut self, url: &str) {
        self.github_base_url = url.to_string();
    }

    /// Set the GitHub API base URL (for testing; commit 解析用).
    pub fn set_github_api_url(&mut self, url: &str) {
        self.github_api_url = url.to_string();
    }

    /// Set `skills.allow_unsigned`（缺省 true）。
    pub fn set_allow_unsigned(&mut self, allow: bool) {
        self.allow_unsigned = allow;
    }

    /// Set `skills.min_age_days` / `skills.min_age_policy`（policy: warn|block）。
    pub fn set_age_policy(&mut self, min_age_days: i64, policy: &str) {
        self.min_age_days = min_age_days;
        self.min_age_policy = if policy.eq_ignore_ascii_case("block") {
            "block".to_string()
        } else {
            "warn".to_string()
        };
    }

    /// Set the TrustStore file path (; 缺省 `<workspace>/config/skill_trust.json`).
    pub fn set_trust_store_path(&mut self, path: PathBuf) {
        self.trust_store_path = Some(path);
    }

    /// Set the install approval gate (; None = AlwaysAllow).
    pub fn set_install_gate(&mut self, gate: SharedInstallGate) {
        *self.install_gate.lock().unwrap() = Some(gate);
    }

    /// Borrow the effective gate: configured one or AlwaysAllow fallback.
    fn gate_or_default(&self) -> SharedInstallGate {
        self.install_gate
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(crate::install_gate::AlwaysAllowGate))
    }

    /// Check whether a registry manager is configured.
    pub fn has_registry_manager(&self) -> bool {
        self.registry_manager.is_some()
    }

    /// Get a reference to the registry manager, if configured.
    ///
    /// Returns `Some(&RegistryManager)` if a registry manager has been set,
    /// or `None` otherwise.
    pub fn get_registry_manager(&self) -> Option<&crate::registry::RegistryManager> {
        self.registry_manager.as_deref()
    }

    /// Get the result from the most recent security check.
    pub fn last_security_check(&self) -> Option<SecurityCheckResult> {
        self.last_security_check.lock().unwrap().clone()
    }

    /// Store the result from the most recent security check.
    ///
    /// Mirrors Go `setLastSecurityCheck`.
    #[allow(dead_code)]
    fn set_last_security_check(&self, result: SecurityCheckResult) {
        let mut last = self.last_security_check.lock().unwrap();
        *last = Some(result);
    }

    // ==================== 供应链安装门 ====================
    //
    // 漏斗顺序（任何一环 block 即终止并给可读理由）：
    //   验签() → pin+完整性() → 安全扫描() → 版本龄()
    //   → 审批卡() → lockfile 记账()
    // 审批通过前内容只落在 staging（`<workspace>/.skill-staging/<slug>`，
    // 不放 skills/ 下——loader 扫描不跳过点开头目录，放里面会被当成技能加载）。

    /// staging 目录（审批通过前下载暂存）。
    ///
    /// ⚠ 旧共享形态（`.skill-staging/<slug>`，前的唯一形态）：审批等待
    /// 窗口内另一安装的预清理/下载会换写同目录内容，approve-A 装-B。现在
    /// 只作 `commit_install` 对外部手工构造 plan（无事务号）的兼容回落，
    /// 生产两路安装一律走 [`Self::staging_dir_tx`]。
    fn staging_dir(&self, slug: &str) -> PathBuf {
        self.workspace.join(".skill-staging").join(slug)
    }

    /// staging 目录——逐事务唯一形态：`.skill-staging/<slug>.<tx>`。
    /// 审批等待期间另一安装的下载与本次计划的内容源物理隔离。
    fn staging_dir_tx(&self, slug: &str, tx: &str) -> PathBuf {
        self.workspace
            .join(".skill-staging")
            .join(format!("{}.{}", slug, tx))
    }

    /// 安装事务号（pid + 毫秒 + 进程内序号）。
    fn new_install_tx() -> String {
        use std::sync::atomic::{AtomicU64, Ordering};
        static TX_SEQ: AtomicU64 = AtomicU64::new(0);
        format!(
            "tx{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0),
            TX_SEQ.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// 安装开始时清扫 staging 根下 24h 前的残留事务目录（崩溃/断电遗孤；
    /// 成功与失败路径各自清理自己的，正常不积累）。best-effort：清扫失败
    /// 不影响本次安装。
    ///
    /// BUG-20261206-097：同步体 [`sweep_stale_staging_sync`] 含韧性删除
    /// （退避最坏 ~4.4s/条）——本方法被 plan_github_install / install 两条
    /// **async** 装配路径直调，直跑同步体会阻塞 tokio worker（BUG-20261118-172
    /// 排除判据失实漏网点：当时误记「仅测试调用方」）。经 spawn_blocking 隔离。
    async fn sweep_stale_staging(&self) {
        let root = self.workspace.join(".skill-staging");
        let _ = tokio::task::spawn_blocking(move || sweep_stale_staging_sync(&root)).await;
    }

    /// force 更新回滚备份根（`.skill-rollback/`）——与
    /// staging **目录级隔离**。备份目录经 rename 落进来时继承旧技能目录的
    /// 历史 mtime，住进 `.skill-staging/` 会被 [`Self::sweep_stale_staging`]
    /// 的 24h 一刀切在回滚消费它之前删掉（失败场景 = 旧版本彻底丢失）。
    /// 点开头目录 loader 不扫描，与 staging 同性质。
    pub fn rollback_root(&self) -> PathBuf {
        self.workspace.join(".skill-rollback")
    }

    /// （复评）：进程内 in-flight 回滚备份登记表（键与语义见
    /// 模块级 [`INFLIGHT_BACKUPS`]）。[`Self::recover_stale_rollbacks`] 借此
    /// 区分「本进程正在更新的活备份」与「上次进程死在窗口内的真遗孤」：
    /// 在册 = 跳过，未登记 = 照常恢复。登记表随进程消失，跨重启语义不变。
    /// 登记 in-flight 备份（handler 建**新**备份时调，先于建备份的
    /// rename——并发恢复式清扫从此刻起就视本备份为活物，不留「备份已
    /// 落盘、登记未跟上」的窗口）。重复登记幂等。
    pub fn register_inflight_backup(backup: &Path) {
        INFLIGHT_BACKUPS.lock().insert(backup.to_path_buf());
    }

    /// 注销（`RollbackGuard` Drop 统一出口：成功消费 / 显式回滚 /
    /// 取消复位 / 回滚失败留待下轮恢复，四态全走这里）。未登记也幂等。
    pub fn unregister_inflight_backup(backup: &Path) {
        INFLIGHT_BACKUPS.lock().remove(backup);
    }

    /// 恢复式清扫的在册判定。
    pub fn inflight_backup_registered(backup: &Path) -> bool {
        INFLIGHT_BACKUPS.lock().contains(backup)
    }

    /// 回滚备份**恢复优先**清扫——处理上次失败/取消
    /// 遗孤（进程死在「备份已挪走、新版未落位」窗口，或任务取消 Drop
    /// guard 的 rename 也失败时）：
    /// - `skills/<slug>` 缺失 = 旧版本无着落 → 先 rename 回原位（恢复）；
    /// - 原位已在 = 备份过期 → 直接删。
    ///
    /// 返回恢复的原位路径（可观测/测试断言用）。best-effort：单项失败不
    /// 中断整轮。
    ///
    /// （复评）：in-flight 备份经 [`INFLIGHT_BACKUPS`] 登记表
    /// 识别并跳过——调用时机约束由**代码强制**（此前只是注释约定，并发安装
    /// 期间调用会把刚建的新备份误判遗孤搬回原位、毁掉在途更新）。真遗孤 =
    /// 本进程未登记（上次进程死在窗口内，登记表随进程消失）→ 照常恢复。
    ///
    /// BUG-20261206-097：同步体 [`recover_stale_rollbacks_sync`] 含韧性删除
    /// 与 rename——web 安装 handler（nemesis-web `handlers/skills.rs`
    /// install_with_ctx）async 直调阻塞 tokio worker（BUG-172 家族）。
    /// 经 spawn_blocking 隔离；spawn 本身失败（join error）= 空 Vec 诚实
    /// 返回（best-effort 清扫语义不变）。
    pub async fn recover_stale_rollbacks(&self) -> Vec<PathBuf> {
        let workspace = self.workspace.clone();
        tokio::task::spawn_blocking(move || recover_stale_rollbacks_sync(&workspace))
            .await
            .unwrap_or_default()
    }

    /// 提交前 digest 复核——staging 现内容必须与审批通过的逐文件 sha256
    /// 完全一致（审批等待窗口内内容被换 = abort，不落位）。staging 缺席 +
    /// 空审批清单 = 合法（registry 未写文件的 Stub 历史契约）。
    fn verify_staging_matches_plan(
        &self,
        staging: &Path,
        approved: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        let actual = if staging.exists() {
            SkillsLockfile::compute_dir_hashes(staging)?
        } else {
            std::collections::BTreeMap::new()
        };
        if actual == *approved {
            return Ok(());
        }
        Err(NemesisError::Security(format!(
            "staging content changed after approval (approved {} files, found {} on disk) — install aborted",
            approved.len(),
            actual.len()
        )))
    }

    /// 解析 `owner/repo[@ref]` → (repo, requested_ref)。
    /// ref 允许 40 位 sha / tag / 分支短名；禁 `..`、`/`、`\` 防路径注入。
    fn parse_github_ref(input: &str) -> Result<(String, String)> {
        let (repo, requested) = match input.split_once('@') {
            Some((r, reference)) => (r, reference),
            None => (input, ""),
        };
        let parts: Vec<&str> = repo.split('/').collect();
        if parts.len() != 2
            || parts[0].is_empty()
            || parts[1].is_empty()
            || parts.iter().any(|p| p.contains(".."))
            // 空白非法（slug 带空格的脏 ref 在任何网络语句前就地拒绝——
            // 离线可测的 poison 终局）。
            || input.contains(char::is_whitespace)
        {
            return Err(NemesisError::Validation(format!(
                "invalid github repo '{}': expected 'owner/repo[@ref]'",
                input
            )));
        }
        if requested.contains("..") || requested.contains('/') || requested.contains('\\') {
            return Err(NemesisError::Validation(format!(
                "invalid ref '{}': '/' and '..' are not allowed",
                requested
            )));
        }
        Ok((repo.to_string(), requested.to_string()))
    }

    /// GitHub commits API 统一解析 ref（sha/tag/branch/缺省 HEAD）→ (sha, commit date)。
    async fn resolve_commit(
        client: &reqwest::Client,
        api_base: &str,
        repo: &str,
        requested_ref: &str,
    ) -> Result<(String, Option<i64>)> {
        let reference = if requested_ref.is_empty() {
            "HEAD"
        } else {
            requested_ref
        };
        // BUG-20261113-162：ref 段 percent-encoding（sha/HEAD 不受影响，
        // 分支名/tag 可合法含 `#`，裸插值会被 fragment 切断）。
        let url = format!(
            "{}/repos/{}/commits/{}",
            api_base.trim_end_matches('/'),
            crate::url_enc::percent_encode_path(repo),
            crate::url_enc::percent_encode_component(reference)
        );
        let response = client
            .get(&url)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "application/vnd.github.v3+json")
            .send()
            .await
            .map_err(|e| {
                NemesisError::Other(format!(
                    "failed to resolve commit: {}",
                    nemesis_utils::http_redact::reqwest_error_for_log(&e)
                ))
            })?;
        if !response.status().is_success() {
            return Err(NemesisError::NotFound(format!(
                "failed to resolve ref '{}' for '{}': HTTP {}",
                reference,
                repo,
                response.status()
            )));
        }
        // BUG-20261114-046：成功响应体 16MB 帽（commit 元数据 KB 量级）。
        let body_bytes = nemesis_utils::http_cap::read_body_capped(
            response,
            crate::registry::MAX_API_JSON_BODY_BYTES,
        )
        .await
        .map_err(NemesisError::Other)?;
        let body: serde_json::Value = serde_json::from_slice(&body_bytes)
            .map_err(|e| NemesisError::Other(format!("failed to parse commit response: {}", e)))?;
        let sha = body["sha"].as_str().unwrap_or_default().to_string();
        if sha.is_empty() {
            return Err(NemesisError::Other(format!(
                "commit response for '{}' missing sha",
                reference
            )));
        }
        // commit.committer.date（RFC3339）→ unix 秒；缺失容忍（age 检查按未知放行）。
        let published_at = body["commit"]["committer"]["date"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.timestamp());
        Ok((sha, published_at))
    }

    /// 对目录做验签 → `VerificationOutcome`（四态归约交给 trust 层）。
    #[cfg(feature = "security")]
    fn verify_signature_state(&self, dir: &Path) -> VerificationOutcome {
        if !dir.join(".signature").exists() {
            return VerificationOutcome::default();
        }
        let config_path = self.trust_store_path.clone().unwrap_or_else(|| {
            nemesis_path::resolve_skill_trust_path_in_workspace(&self.workspace)
        });
        let signer = crate::signer::SkillSigner::with_persistence(&config_path.to_string_lossy());
        match signer.verify_skill(&dir.to_string_lossy()) {
            Ok(v) => VerificationOutcome {
                signed: true,
                valid: Some(v.valid),
                trust_level: Some(v.trust_level.to_string()),
                public_key: v.public_key,
                error: v.error,
            },
            Err(e) => VerificationOutcome {
                signed: true,
                valid: Some(false),
                trust_level: None,
                public_key: String::new(),
                error: e.to_string(),
            },
        }
    }

    /// 无 security feature 时验签不上膛：诚实按未签名处理（由 allow_unsigned 裁决）。
    #[cfg(not(feature = "security"))]
    fn verify_signature_state(&self, _dir: &Path) -> VerificationOutcome {
        VerificationOutcome::default()
    }

    /// 按验签结论出四态；blocked 时附带可读理由并返回 Err（调用方清理 staging）。
    fn enforce_trust(&self, outcome: &VerificationOutcome) -> Result<TrustState> {
        let trust = outcome.trust_state(self.allow_unsigned);
        if trust.installable() {
            return Ok(trust);
        }
        let detail = if outcome.error.is_empty() {
            "signature missing, tampered, or key untrusted/revoked"
        } else {
            &outcome.error
        };
        Err(NemesisError::Security(format!(
            "blocked by signature verification ({}): {}",
            trust, detail
        )))
    }

    /// 版本龄检查。发布时间未知 → (None, "")。
    /// min_age_days=0（默认）= 关，只回报年龄不裁决；block 策略返回 Err，
    /// warn 策略把文案追加进 warnings。
    fn check_age(
        &self,
        published_at: Option<i64>,
        warnings: &mut Vec<String>,
    ) -> Result<(Option<i64>, String)> {
        let Some(published) = published_at else {
            return Ok((None, String::new()));
        };
        let now = chrono::Utc::now().timestamp();
        let age_days = (now - published) / 86_400;
        if self.min_age_days <= 0 || age_days >= self.min_age_days {
            return Ok((Some(age_days), "ok".to_string()));
        }
        let msg = format!(
            "skill is {} days old, minimum required age is {} days",
            age_days, self.min_age_days
        );
        if self.min_age_policy == "block" {
            return Err(NemesisError::Security(format!(
                "blocked by age policy: {}",
                msg
            )));
        }
        warnings.push(msg.clone());
        Ok((Some(age_days), format!("warn: {}", msg)))
    }

    /// ：GitHub 安装 plan 阶段——解析 pin、下载到 staging、逐文件 sha256、
    /// 验签、安全扫描、版本龄；产出审批卡。block 环节清理 staging 后报错。
    pub async fn plan_github_install(&self, repo_ref: &str) -> Result<InstallPlan> {
        let (repo, requested_ref) = Self::parse_github_ref(repo_ref)?;
        let slug = repo.split('/').next_back().unwrap_or("skill").to_string();
        // GitHub 臂与 registry 臂（install）/uninstall 共用
        // 同一 slug 验证器（统一定义）。parse_github_ref 只拒 `..`/空白
        // /分隔符——Windows 保留设备名（con/aux/nul…）与尾点名是合法 GitHub
        // repo 名，直通 skills/ 路径拼装会产出保留名目录（IO 失败形态诡异）
        // 或被 Windows 截尾（"foo." 目录落盘成 "foo"，lockfile 记账 "foo."
        // 永久漂移 + uninstall 找不到）。校验必须在任何网络语句之前。
        validate_skill_identifier(&slug).map_err(|e| {
            NemesisError::Validation(format!(
                "path traversal denied: invalid skill slug '{}': {}",
                slug, e
            ))
        })?;
        // 列表可见性形态闸（BUG-20261201-166，与 registry 臂同源）：
        // GitHub repo 名合法字符含点/下划线（`my_tool.v2`），直装落盘后
        // 扫描闸拒绝 → 僵尸技能。在无任何网络语句之前诚实拒绝。
        crate::types::validate_skill_name_shape(&slug).map_err(|e| {
            NemesisError::Validation(format!("invalid skill slug '{}': {}", slug, e))
        })?;
        let skill_dir = self.workspace.join("skills").join(&slug);
        if skill_dir.exists() {
            return Err(NemesisError::Validation(format!(
                "skill '{}' already exists",
                slug
            )));
        }

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| NemesisError::Other(format!("failed to create HTTP client: {}", e)))?;

        // pin 解析（无 @ref 时取默认分支当前 commit 记账，重装按 pin 精确取）。
        let (commit, published_at) =
            Self::resolve_commit(&client, &self.github_api_url, &repo, &requested_ref).await?;

        // 下载到 staging（SHA 同时充当 trees API 与 raw URL 的 ref）。
        // 逐事务唯一目录——旧共享形态下，plan 阶段产出审批卡后，另一
        // 并发安装的预清理/下载会换写本计划的内容源（approve-A 装-B）。
        self.sweep_stale_staging().await;
        let tx = Self::new_install_tx();
        let staging = self.staging_dir_tx(&slug, &tx);
        if let Err(e) = crate::github_tree::download_skill_tree_from_github(
            &client,
            &self.github_api_url,
            &self.github_base_url,
            &repo,
            &commit,
            "", // 仓库根为技能根（空前缀匹配全部 blob）
            &staging.to_string_lossy(),
            0,
            0,
        )
        .await
        {
            rm_staging_resilient(&staging).await;
            return Err(e);
        }

        // 验签（security_check 前置）。
        let outcome = self.verify_signature_state(&staging);
        let trust = match self.enforce_trust(&outcome) {
            Ok(t) => t,
            Err(e) => {
                rm_staging_resilient(&staging).await;
                return Err(e);
            }
        };
        let mut trust_detail = outcome.error.clone();
        if trust_detail.is_empty() && !outcome.public_key.is_empty() {
            trust_detail = format!(
                "signed by {}…",
                &outcome.public_key[..outcome.public_key.len().min(16)]
            );
        }
        if !outcome.signed {
            trust_detail = "unsigned".to_string();
        }

        // SKILL.md 安全扫描（GitHub 路径缺 SKILL.md = 诚实报错，不是静默装空壳）。
        // lint 面扩展到 staging 整目录可执行面（SKILL.md + 辅助.md +
        // 脚本形态）——藏在 scripts/ 里的恶意载荷不再绕过检查。
        let skill_md_path = staging.join("SKILL.md");
        if !skill_md_path.exists() {
            rm_staging_resilient(&staging).await;
            return Err(NemesisError::Validation(format!(
                "skill '{}' has no SKILL.md at repo root",
                slug
            )));
        }
        let content = match std::fs::read_to_string(&skill_md_path) {
            Ok(c) => c,
            Err(e) => {
                rm_staging_resilient(&staging).await;
                return Err(NemesisError::Io(e));
            }
        };
        let security = check_skill_security_dir(&staging, &content, &slug, "");
        self.set_last_security_check(security.clone());
        if security.blocked {
            rm_staging_resilient(&staging).await;
            return Err(NemesisError::Security(format!(
                "skill '{}' blocked by security check: {}",
                slug, security.block_reason
            )));
        }

        // 版本龄。
        let mut warnings = Vec::new();
        if !security.lint_result.passed {
            warnings.push(format!(
                "security lint: {} warnings (score {:.0}/100)",
                security.lint_result.warnings.len(),
                security.lint_result.score * 100.0
            ));
        }
        let (age_days, age_decision) = match self.check_age(published_at, &mut warnings) {
            Ok(v) => v,
            Err(e) => {
                rm_staging_resilient(&staging).await;
                return Err(e);
            }
        };

        // 逐文件 sha256（跳点开头文件，与 lockfile/签名 manifest 同口径）。
        let files_map = match SkillsLockfile::compute_dir_hashes(&staging) {
            Ok(h) => h,
            Err(e) => {
                rm_staging_resilient(&staging).await;
                return Err(e);
            }
        };
        let mut files = Vec::new();
        let mut total_bytes = 0u64;
        for (path, sha) in &files_map {
            let bytes = std::fs::metadata(staging.join(path))
                .map(|m| m.len())
                .unwrap_or(0);
            total_bytes += bytes;
            files.push(PlanFile {
                path: path.clone(),
                sha256: sha.clone(),
                bytes,
            });
        }

        Ok(InstallPlan {
            slug,
            source: format!("github:{}", repo),
            requested_ref,
            commit,
            published_at,
            age_days,
            age_decision,
            files,
            total_bytes,
            trust,
            trust_detail,
            security,
            warnings,
            staging_tx: tx,
        })
    }

    /// ：commit 阶段——gate 裁决；approve 则 staging rename 落位 + lockfile 记账。
    pub async fn commit_install(&self, plan: InstallPlan) -> Result<InstallOutcome> {
        // 逐事务 staging（外部手工构造的旧形态 plan 无事务号 → 回落共享目录）。
        let staging = if plan.staging_tx.is_empty() {
            self.staging_dir(&plan.slug)
        } else {
            self.staging_dir_tx(&plan.slug, &plan.staging_tx)
        };
        let gate = self.gate_or_default();
        match gate.decide(&plan).await {
            InstallDecision::Approve => {}
            InstallDecision::Deny { reason } => {
                rm_staging_resilient(&staging).await;
                return Err(NemesisError::Security(format!(
                    "install denied by approval gate ({}): {}",
                    gate.name(),
                    if reason.is_empty() {
                        "no reason given"
                    } else {
                        &reason
                    }
                )));
            }
        }

        // 提交前 digest 复核——plan 阶段锁定的逐文件 sha256 与 staging
        // 现内容比对（审批等待窗口内被换 = abort，不落位）。
        let approved = plan
            .files
            .iter()
            .map(|f| (f.path.clone(), f.sha256.clone()))
            .collect::<std::collections::BTreeMap<_, _>>();
        if let Err(e) = self.verify_staging_matches_plan(&staging, &approved) {
            rm_staging_resilient(&staging).await;
            return Err(e);
        }

        // 落位临界区——exists 检查→rename→记账在 INSTALL_COMMIT_LOCK 下
        // 原子（并发同名安装不得双双通过 exists 检查后互相覆盖）。段内全
        // 同步是硬约束（BUG-20261118-172：parking_lot guard 跨 await 即
        // GuardNoSend、future 失 Send）——失败路径的 staging 韧性清理挪到
        // 锁外 deferred 执行。
        let target = self.workspace.join("skills").join(&plan.slug);
        let committed = {
            let _commit_guard = INSTALL_COMMIT_LOCK.lock();

            // plan 阶段已检查不存在；二次防御（并发竞态兜底）。
            if target.exists() {
                Err(NemesisError::Validation(format!(
                    "skill '{}' already exists",
                    plan.slug
                )))
            } else {
                // skills/ 父目录可能尚不存在（Windows rename 不自动建父目录）。
                commit_staging_sync(&staging, &target)
            }
        };
        if let Err(e) = committed {
            rm_staging_resilient(&staging).await;
            return Err(e);
        }

        // origin tracking（GitHub 路径 registry 名固定 "github"，version = 短 commit）。
        let short_commit: String = plan.commit.chars().take(12).collect();
        if let Err(e) = self.write_origin_tracking(
            &target.to_string_lossy(),
            "github",
            &plan.slug,
            &if short_commit.is_empty() {
                "unknown".to_string()
            } else {
                short_commit
            },
        ) {
            warn!("failed to write origin tracking: {}", e);
        }

        // lockfile 记账。
        self.record_lockfile_entry(&LockedSkill {
            slug: plan.slug.clone(),
            source: plan.source.clone(),
            commit: plan.commit.clone(),
            files: plan
                .files
                .iter()
                .map(|f| (f.path.clone(), f.sha256.clone()))
                .collect(),
            installed_at: chrono::Local::now().timestamp(),
            verified_state: plan.trust.as_str().to_string(),
        });

        debug!(
            "Skill '{}' installed from {} @ {} ({} files, trust={})",
            plan.slug,
            plan.source,
            // commit 来自远端 registry 响应（未验 hex），短显走字符边界安全
            // 惯用法（同 :816 short_commit）——字节切片在多字节字符中间 panic。
            plan.commit.chars().take(12).collect::<String>(),
            plan.files.len(),
            plan.trust
        );

        let files_installed = plan.files.len();
        let trust = plan.trust;
        Ok(InstallOutcome {
            slug: plan.slug.clone(),
            source: plan.source.clone(),
            commit: plan.commit.clone(),
            trust,
            files_installed,
            plan,
        })
    }

    /// 写一条 lockfile 记账（load→record→save；失败只 warn——记账面非执行面）。
    fn record_lockfile_entry(&self, entry: &LockedSkill) {
        let _serial = LOCKFILE_WRITE_LOCK.lock();
        let mut lock = SkillsLockfile::load(&self.workspace);
        lock.record(entry.clone());
        if let Err(e) = lock.save(&self.workspace) {
            warn!("failed to save skills.lock.json: {}", e);
        }
    }

    /// 一步式 GitHub 安装（plan + commit，用自方 gate）。
    pub async fn install_github(&self, repo_ref: &str) -> Result<InstallOutcome> {
        let plan = self.plan_github_install(repo_ref).await?;
        self.commit_install(plan).await
    }

    /// 单技能漂移检测（未记账 = NotFound）。
    pub fn verify_skill_drift(&self, slug: &str) -> Result<crate::lockfile::DriftReport> {
        let lock = SkillsLockfile::load(&self.workspace);
        if lock.get(slug).is_none() {
            return Err(NemesisError::NotFound(format!(
                "skill '{}' not recorded in skills.lock.json",
                slug
            )));
        }
        Ok(lock.verify_drift(&self.workspace, slug))
    }

    /// 全量漂移检测（按 lockfile 记账逐条检测）。
    pub fn verify_all_drift(&self) -> Vec<crate::lockfile::DriftReport> {
        let lock = SkillsLockfile::load(&self.workspace);
        lock.skills
            .keys()
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .map(|slug| lock.verify_drift(&self.workspace, &slug))
            .collect()
    }

    /// Install a skill from a named registry (Go-compatible signature).
    ///
    /// Like `install` but returns only success/failure without the detailed
    /// `InstallResult`. This matches the Go `InstallFromRegistry` error-only
    /// return convention.
    pub async fn install_from_registry(
        &self,
        registry_name: &str,
        slug: &str,
        version: &str,
    ) -> Result<()> {
        self.install(registry_name, slug, version).await?;
        Ok(())
    }

    /// Get the workspace path.
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Check whether a registry with the given name exists.
    pub fn has_registry(&self, name: &str) -> bool {
        self.registry_manager
            .as_ref()
            .map(|rm| rm.get_registry(name).is_some())
            .unwrap_or(false)
    }

    /// Search all configured registries for skills matching the query.
    ///
    /// Results are returned grouped by registry source.
    pub async fn search_all(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<crate::types::RegistrySearchResult>> {
        let manager = self.registry_manager.as_ref().ok_or_else(|| {
            NemesisError::Validation("registry manager not configured".to_string())
        })?;
        manager.search_all(query, limit).await
    }

    /// Flatten grouped search results into a single list.
    ///
    /// Utility for callers that don't need per-registry grouping.
    pub fn flatten_search_results(
        grouped: &[crate::types::RegistrySearchResult],
    ) -> Vec<crate::types::SkillSearchResult> {
        grouped.iter().flat_map(|g| g.results.clone()).collect()
    }

    /// Install a skill from a named registry.
    ///
    /// 漏斗（registry 路径）：下载到 staging → malware 闸 → 验签() →
    /// 安全扫描() → 版本龄(, lenient) → 审批门() → 落位 + lockfile()。
    /// Mirrors Go `InstallFromRegistry`（对外签名/返回不变）。
    pub async fn install(
        &self,
        registry_name: &str,
        slug: &str,
        version: &str,
    ) -> Result<InstallResult> {
        // 路径安全：slug 只能是单一目录名，且校验必须发生在
        // staging 清理之前——下方 `remove_dir_all_resilient(staging)` 拿的是
        // `.skill-staging/<slug>` 的原始拼接，`../../x` 会经 OS 解析落到
        // workspace 外的任意目录被先行删除；registry 侧（github/clawhub/
        // modelscope）虽各自在 download_and_install 入口校验，但那发生在本
        // 清理之后，管不住删除。与 uninstall 的边界校验对称、与 registry/
        // agent 工具共用同一验证器。
        validate_skill_identifier(slug).map_err(|e| {
            NemesisError::Validation(format!(
                "path traversal denied: invalid skill slug '{}': {}",
                slug, e
            ))
        })?;
        // 列表可见性形态闸（BUG-20261201-166）：装上必须可见。
        // identifier 是路径安全闸（允许下划线/点/CJK），扫描闸
        // （list_skills）只认 kebab 形态——两闸分裂时 install 成功落盘
        // 但技能永不入列（僵尸技能，Dashboard 裸目录列表照常显示）。
        // 在 staging 清理之前拒绝，诚实报错而非静默装残。
        crate::types::validate_skill_name_shape(slug).map_err(|e| {
            NemesisError::Validation(format!("invalid skill slug '{}': {}", slug, e))
        })?;

        let manager = self.registry_manager.as_ref().ok_or_else(|| {
            NemesisError::Validation("registry manager not configured".to_string())
        })?;

        let skill_dir = self.workspace.join("skills").join(slug);

        if skill_dir.exists() {
            return Err(NemesisError::Validation(format!(
                "skill '{}' already exists",
                slug
            )));
        }

        let registry = manager.get_registry(registry_name).ok_or_else(|| {
            NemesisError::NotFound(format!("registry '{}' not found", registry_name))
        })?;

        // 下载到 staging（审批通过前不落 skills）。
        // 逐事务唯一目录 + 残留清扫——旧共享形态下，plan 产出审批卡后
        // 另一并发安装的预清理/下载会换写本计划的内容源（approve-A 装-B）。
        self.sweep_stale_staging().await;
        let tx = Self::new_install_tx();
        let staging = self.staging_dir_tx(slug, &tx);
        let dl_result = match registry
            .download_and_install(slug, version, &staging.to_string_lossy())
            .await
        {
            Ok(r) => r,
            Err(e) => {
                rm_staging_resilient(&staging).await;
                return Err(e);
            }
        };

        // Check if the download result indicates malware or suspicious content.
        if dl_result.is_malware_blocked {
            rm_staging_resilient(&staging).await;
            return Err(NemesisError::Security(format!(
                "skill '{}' was blocked as malware",
                slug
            )));
        }

        if dl_result.is_suspicious {
            warn!("Warning: Skill '{}' is marked as suspicious", slug);
        }

        // 验签（security_check 前置；无.signature 时由 allow_unsigned 裁决）。
        // （复查）：拒绝时先清 staging 再上抛——审批未过的内容
        // 不得残留（plan_github_install 同场景本就有清理，此处对齐）。
        let outcome = self.verify_signature_state(&staging);
        if let Err(e) = self.enforce_trust(&outcome) {
            rm_staging_resilient(&staging).await;
            return Err(e);
        }

        // SKILL.md 安全检查（缺 SKILL.md = 跳过检查、不记录——历史契约；
        // 存在但读不出 = fail loud，见下方 map_err）。
        // lint 面扩展到 staging 整目录可执行面（同 plan_github_install）。
        let mut security_result = SecurityCheckResult {
            lint_result: crate::lint::LintResult {
                skill_name: String::new(),
                passed: true,
                score: 1.0,
                warnings: Vec::new(),
            },
            quality_score: None,
            blocked: false,
            block_reason: String::new(),
        };
        let skill_md_path = staging.join("SKILL.md");
        if skill_md_path.exists() {
            // SKILL.md 存在但读不出（非 UTF-8 等）= fail loud（与
            // plan_github_install 同场景同口径）——不允许读失败静默短路成
            // 默认满分放行安装（安全检查逃逸口）。
            let content = match std::fs::read_to_string(&skill_md_path) {
                Ok(c) => c,
                Err(e) => {
                    rm_staging_resilient(&staging).await;
                    return Err(NemesisError::Io(e));
                }
            };
            let check_result = check_skill_security_dir(&staging, &content, slug, "");
            security_result = check_result.clone();
            {
                let mut last = self.last_security_check.lock().unwrap();
                *last = Some(check_result.clone());
            }

            if check_result.blocked {
                rm_staging_resilient(&staging).await;
                return Err(NemesisError::Security(format!(
                    "skill '{}' blocked by security check: {}",
                    slug, check_result.block_reason
                )));
            }

            if !check_result.lint_result.passed {
                warn!(
                    "Security warnings for '{}' (score: {:.0}/100, {} issues)",
                    slug,
                    check_result.lint_result.score * 100.0,
                    check_result.lint_result.warnings.len()
                );
            }

            if let Some(ref quality) = check_result.quality_score {
                debug!("Quality score for '{}': {:.0}/100", slug, quality.overall);
            }
        }

        // 版本龄（registry 元数据缺失/查询失败 lenient 放行）。
        let mut age_warnings = Vec::new();
        let published_at = match registry.get_skill_meta(slug).await {
            Ok(meta) => meta.published_at,
            Err(_) => None,
        };
        // age 拒绝臂与其余拒绝臂同纪律——先清 staging 再上抛
        // （漏斗不变量：审批未过的内容不得残留；裸 `?` 会让被拒内容残留到
        // 24h 清扫）。plan_github_install 同场景本就有清理，此处对齐。
        let (reg_age_days, reg_age_decision) = match self.check_age(published_at, &mut age_warnings)
        {
            Ok(v) => v,
            Err(e) => {
                rm_staging_resilient(&staging).await;
                return Err(e);
            }
        };

        // 审批门（缺省 AlwaysAllowGate = install_approval 关闭语义）。
        // 逐文件 sha256（staging 不存在的 registry 实现按空清单处理——历史契约：
        // StubRegistryProvider 不写任何文件也要能装成功）。
        let files_map = if staging.exists() {
            match SkillsLockfile::compute_dir_hashes(&staging) {
                Ok(h) => h,
                Err(e) => {
                    rm_staging_resilient(&staging).await;
                    return Err(e);
                }
            }
        } else {
            std::collections::BTreeMap::new()
        };
        let mut total_bytes = 0u64;
        let mut plan_files = Vec::new();
        for (path, sha) in &files_map {
            let bytes = std::fs::metadata(staging.join(path))
                .map(|m| m.len())
                .unwrap_or(0);
            total_bytes += bytes;
            plan_files.push(crate::install_gate::PlanFile {
                path: path.clone(),
                sha256: sha.clone(),
                bytes,
            });
        }
        let plan = InstallPlan {
            slug: slug.to_string(),
            source: format!("registry:{}/{}", registry_name, slug),
            requested_ref: version.to_string(),
            commit: String::new(),
            published_at,
            age_days: reg_age_days,
            age_decision: reg_age_decision,
            files: plan_files,
            total_bytes,
            trust: outcome.trust_state(self.allow_unsigned),
            trust_detail: if outcome.signed {
                outcome.error.clone()
            } else {
                "unsigned".to_string()
            },
            security: security_result,
            warnings: age_warnings,
            staging_tx: tx,
        };
        let gate = self.gate_or_default();
        if let InstallDecision::Deny { reason } = gate.decide(&plan).await {
            rm_staging_resilient(&staging).await;
            return Err(NemesisError::Security(format!(
                "install denied by approval gate ({}): {}",
                gate.name(),
                if reason.is_empty() {
                    "no reason given"
                } else {
                    &reason
                }
            )));
        }

        // 提交前 digest 复核——审批等待窗口内 staging 内容被换 = abort
        // （不落位、内容不进 skills）。
        if let Err(e) = self.verify_staging_matches_plan(&staging, &files_map) {
            rm_staging_resilient(&staging).await;
            return Err(e);
        }

        // 落位临界区——exists 复检→rename→记账在 INSTALL_COMMIT_LOCK 下
        // 原子（并发同名安装不得双双通过 exists 检查后互相覆盖）。段内全
        // 同步，parking_lot 停等安全；异步审批在锁外（BUG-20261118-172：
        // 段内禁 await——guard 跨 await 即 GuardNoSend；失败路径的 staging
        // 韧性清理挪到锁外 deferred 执行）。
        let committed = {
            let _commit_guard = INSTALL_COMMIT_LOCK.lock();

            // 函数开头的 exists 检查在下载 + 审批等待之前（可能
            // 相距 300s+），不在本临界区内——等待窗口内另一安装落位时，rename 撞
            // 现存目录只给裸 IO 错误（Windows）/静默替换空目录（Unix）。与
            // commit_install 的「二次防御」同款：锁内诚实报 already exists，
            // 先到者内容不动。
            if skill_dir.exists() {
                Err(NemesisError::Validation(format!(
                    "skill '{}' already exists",
                    slug
                )))
            } else {
                // 落位（skills/ 父目录可能尚不存在；staging 不存在 =
                // registry 没写任何文件——建空目录落位，保持历史行为）。
                place_staging_sync(&staging, &skill_dir)
            }
        };
        if let Err(e) = committed {
            rm_staging_resilient(&staging).await;
            return Err(e);
        }

        // Write origin tracking.
        if let Err(e) = self.write_origin_tracking(
            &skill_dir.to_string_lossy(),
            registry_name,
            slug,
            &dl_result.version,
        ) {
            warn!("failed to write origin tracking: {}", e);
        }

        self.record_lockfile_entry(&LockedSkill {
            slug: slug.to_string(),
            source: format!("registry:{}/{}", registry_name, slug),
            commit: String::new(),
            files: files_map,
            installed_at: chrono::Local::now().timestamp(),
            verified_state: plan.trust.as_str().to_string(),
        });

        debug!(
            "Skill '{}' (version {}) installed from registry '{}'",
            slug, dl_result.version, registry_name
        );

        Ok(InstallResult {
            version: dl_result.version,
            is_malware_blocked: dl_result.is_malware_blocked,
            is_suspicious: dl_result.is_suspicious,
            summary: dl_result.summary,
        })
    }

    /// Uninstall a skill by name.
    pub fn uninstall(&self, skill_name: &str) -> Result<()> {
        // 路径安全：与 install 同源 validator（单一真相源，注释对称声明
        // 此前名不副实）。BUG-20261111-064：此处曾手写弱校验缺 `:` 拒绝——
        // `C:foo` 是盘符相对路径，`PathBuf::join` 遇带 prefix 成分整体截断
        // 已有路径，`remove_dir_all` 删除逃出 workspace/skills 边界（落到
        // gateway 进程 CWD 同盘任意单段目录）。validator 额外覆盖 64 字符
        // 上限 / Windows 保留设备名 / 尾点尾空格（Win32 静默剥离致 lockfile
        // 永久漂移）。点开头拒绝保留（validator 不拦点开头；卸载面维持
        // 既有拒绝语义）。
        validate_skill_identifier(skill_name).map_err(|e| {
            NemesisError::Validation(format!(
                "path traversal denied: invalid skill name '{}': {}",
                skill_name, e
            ))
        })?;
        if skill_name.starts_with('.') {
            return Err(NemesisError::Validation(format!(
                "path traversal denied: invalid skill name '{}'",
                skill_name
            )));
        }
        let skill_dir = self.workspace.join("skills").join(skill_name);

        if !skill_dir.exists() {
            return Err(NemesisError::NotFound(format!(
                "skill '{}' not found",
                skill_name
            )));
        }

        // 韧性删除：用户点名的 uninstall 操作，瞬时句柄单发会假失败报错。
        nemesis_utils::fsutil::remove_dir_all_retry(&skill_dir).map_err(NemesisError::Io)?;

        // lockfile 同步移除（失败只 warn——目录已删，记账滞后可被 verify 检出）。
        let _serial = LOCKFILE_WRITE_LOCK.lock();
        let mut lock = SkillsLockfile::load(&self.workspace);
        if lock.remove(skill_name)
            && let Err(e) = lock.save(&self.workspace)
        {
            warn!("failed to update skills.lock.json after uninstall: {}", e);
        }

        debug!("Uninstalled skill '{}'", skill_name);
        Ok(())
    }

    /// List available skills from configured registries.
    pub async fn list_available_skills(&self) -> Result<Vec<AvailableSkill>> {
        // If registry manager is configured, use it for better results
        if let Some(manager) = &self.registry_manager {
            return self.list_available_skills_from_registry(manager).await;
        }

        // Fallback to original GitHub implementation
        self.list_available_skills_from_github().await
    }

    /// Search across all configured registries.
    ///
    /// Results are returned grouped by registry source.
    /// Alias for `search_all` matching the Go API naming.
    pub async fn search_registries(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<crate::types::RegistrySearchResult>> {
        self.search_all(query, limit).await
    }

    /// List available skills using the registry manager.
    ///
    /// Uses `search_all` to get grouped results, then flattens them,
    /// matching the Go `listAvailableSkillsFromRegistry` implementation.
    async fn list_available_skills_from_registry(
        &self,
        manager: &crate::registry::RegistryManager,
    ) -> Result<Vec<AvailableSkill>> {
        let grouped = manager.search_all("", 100).await.unwrap_or_default();

        // Flatten grouped results into a single list of skills.
        let all_results = SkillInstaller::flatten_search_results(&grouped);

        Ok(all_results
            .into_iter()
            .map(|r| AvailableSkill {
                name: r.slug,
                repository: String::new(),
                description: r.summary,
                author: String::new(),
                tags: vec![r.registry_name],
            })
            .collect())
    }

    /// List available skills by fetching from GitHub skills repository.
    ///
    /// Fetches the skills.json index file from the default GitHub repository.
    async fn list_available_skills_from_github(&self) -> Result<Vec<AvailableSkill>> {
        const DEFAULT_SKILLS_INDEX_URL: &str =
            "https://raw.githubusercontent.com/276793422/nemesisbot-skills/main/skills.json";
        self.list_available_skills_from_url(DEFAULT_SKILLS_INDEX_URL)
            .await
    }

    /// [`Self::list_available_skills_from_github`] 的 URL 参数化形态
    /// （BUG-20261123-043 测试接缝：生产路径恒传内置默认索引，测试经
    /// loopback 注入打真实 HTTP 往返——与 loop_tools::web 的
    /// `search_brave_at` 端点注入模式同款）。
    async fn list_available_skills_from_url(&self, url: &str) -> Result<Vec<AvailableSkill>> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|e| NemesisError::Other(format!("failed to create HTTP client: {}", e)))?;

        let response = client.get(url).send().await.map_err(|e| {
            NemesisError::Other(format!(
                "failed to fetch skills list: {}",
                nemesis_utils::http_redact::reqwest_error_for_log(&e)
            ))
        })?;

        if response.status() != reqwest::StatusCode::OK {
            return Err(NemesisError::Other(format!(
                "failed to fetch skills list: HTTP {}",
                response.status()
            )));
        }

        // BUG-20261123-043：成功体有帽读（`http_cap::read_body_capped`
        // 单一真相源）。registry 源可由 `skills add-source` 添加任意 URL，
        // 无帽 `.text()` 是 273/005 横扫的漏网残留——恶意/失控源可在
        // parse 前把任意大 body 灌进内存。合法 skills.json 索引 KB 级，
        // 8MB 宽裕。
        const SKILLS_LIST_BODY_LIMIT: u64 = 8 * 1024 * 1024;
        let body_bytes =
            nemesis_utils::http_cap::read_body_capped(response, SKILLS_LIST_BODY_LIMIT)
                .await
                .map_err(|e| NemesisError::Other(format!("failed to read response: {e}")))?;
        let body = String::from_utf8_lossy(&body_bytes).into_owned();

        let skills: Vec<AvailableSkill> = serde_json::from_str(&body)
            .map_err(|e| NemesisError::Other(format!("failed to parse skills list: {}", e)))?;

        Ok(skills)
    }

    /// Write origin tracking metadata to the skill directory.
    fn write_origin_tracking(
        &self,
        skill_dir: &str,
        registry_name: &str,
        slug: &str,
        version: &str,
    ) -> Result<()> {
        let origin = SkillOrigin {
            version: 1,
            registry: registry_name.to_string(),
            slug: slug.to_string(),
            installed_version: version.to_string(),
            installed_at: chrono::Local::now().timestamp(),
        };

        let data = serde_json::to_string_pretty(&origin).map_err(NemesisError::Serialization)?;

        let origin_path = Path::new(skill_dir).join(".skill-origin.json");
        // 统一原子写入（BUG-20261120-034）：裸 fs::write（截断直写）背离
        // 记账文件家族纪律（skills.lock.json 同目录先例——BUG-20261025-45
        // 「记账文件不等于低风险」；config/credentials/session/events 全族
        // 已走 nemesis_utils::write_file_atomic）——写中段进程死亡/断电 =
        // origin 撕裂，read_origin serde 解析失败，该技能升级流程报错卡死
        // 直至手动重装。唯一临时名 + sync_all 先于 rename + 失败清理；
        // 0o644：来源元数据非机密（与 skills.lock.json 同级）。
        nemesis_utils::write_file_atomic(&origin_path.to_string_lossy(), data.as_bytes(), 0o644)
            .map_err(|e| NemesisError::Io(std::io::Error::other(e)))?;

        debug!(
            "Wrote origin tracking for '{}' from '{}' version '{}'",
            slug, registry_name, version
        );
        Ok(())
    }

    /// Read origin tracking metadata for a skill.
    pub fn get_origin_tracking(&self, skill_name: &str) -> Result<SkillOrigin> {
        // 横向排查补齐（BUG-20261111-064 同族）：本函数裸 join 且被
        // skill_manage 工具（skills_ops）在 install() 校验之前以 LLM 可控
        // slug 调用——`..`/盘符相对名可读 workspace 外同名文件。与
        // install/uninstall 同源 validator（单一真相源）。
        validate_skill_identifier(skill_name).map_err(|e| {
            NemesisError::Validation(format!(
                "path traversal denied: invalid skill name '{}': {}",
                skill_name, e
            ))
        })?;
        let origin_path = self
            .workspace
            .join("skills")
            .join(skill_name)
            .join(".skill-origin.json");

        if !origin_path.exists() {
            return Err(NemesisError::NotFound(format!(
                "origin file not found for skill '{}'",
                skill_name
            )));
        }

        let data = std::fs::read_to_string(&origin_path).map_err(NemesisError::Io)?;
        let origin: SkillOrigin =
            serde_json::from_str(&data).map_err(NemesisError::Serialization)?;

        Ok(origin)
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod w4b_tests;
#[cfg(test)]
mod ws4_tests;
