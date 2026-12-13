//! 交付面卫生闸（BUG 2026-12-01 #3，机器兜底臂）。
//!
//! 背景：本地派发 worker 曾把 bot workspace 整树 robocopy 导入项目目录
//! （`robocopy <主workspace> product /E ...`，排除表只挡 8 目录）——
//! identity.json / config/（asset_secret.key、nemesisbot_data.db）/ board/
//! （board.db stale fork）/ agents/ / 人格文件族全部混入交付树，round-2/3
//! worker 把预填充误当骨架继续在其上作业。派发侧工作目录契约
//!（[`crate::board::local_dispatch::workdir_contract_block`]）是行为引导，理论
//! 可违抗；本模块是机器判定的第二道闸：交付捕获前把**基线以来变更面**
//! 中的 bot 运行状态特征件 quarantine-move 出交付树（复制到
//! `<workspace>/logs/delivery_quarantine/<task_id>/` 后韧性删原件，不删
//! 字节、可回溯），WARN + 审计事件留痕（capture 先于写回先于评审——
//! 单收口点同时覆盖捕获与评审两侧）。
//!
//! 精度设计（防误杀项目自有内容）：
//! - 扫描面 = 基线 commit 以来的 git 变更（tree→workdir+index diff，
//!   含 untracked）——项目登记基线（`nemesis_board::ensure_git_baseline`）
//!   里已存在的用户自有内容零 delta，永不被隔离；
//! - 命中规则分两档：**目录级**（bot 专属族按目录归类，如 `agents/`、
//!   `board/`）优先于**文件级**（精确文件名，如 `identity.json`、
//!   `board.db`）——同一路径先查路径组件再查 basename，目录归类压过
//!   单件归类；隔离以 **delta 文件**为单位（整树导入形态下每个 blob 都
//!   是 delta，覆盖面等同整树；签名目录里的零 delta 基线自有内容绝不
//!   连带，BUG-20261203-013）；
//! - 隔离目的地在 bot 自有区域（workspace/logs/ 下，不在交付树内），
//!   相对路径结构保留。
//!
//! 诚实边界：基线里已有同名特征件、worker 又修改它（Modified delta）时
//! 特征规则仍然获胜（隔离副本可回溯）——机密/状态库泄漏风险压过项目
//! 内容假设；`.git/` 不进扫描面（worker 曾把人格件 commit 进交付仓库
//! ——仓库完整性优先，历史里的残留不做改写）。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// 文件级特征（basename 精确匹配，任意深度）：机密/身份/运行时状态库/
/// 运行时配置/人格文件族。大小写不敏感（Windows 文件系统语义）。清单按
/// calc_proj 事故现场盘点实锚（product/ 实际混入件）。
pub(crate) const BOT_STATE_FILE_SIGNATURES: &[&str] = &[
    // 身份与机密
    "identity.json",
    "asset_secret.key",
    "asset_node_id.txt",
    "asset_node_url.txt",
    "mandate_key.json",
    // 运行时配置（config.*.json bot 命名族全量 + 运行时账本）
    "config.cluster.json",
    "config.mail.json",
    "config.skills.json",
    "config.chat.json",
    "config.enhanced_memory.json",
    "config.forge.json",
    "config.mcp.json",
    "config.quic.json",
    "config.scanner.json",
    "config.security.json",
    "config.voice.json",
    "agent_charter.json",
    "approval_rules.json",
    "fail_streaks.json",
    "eval_rules.json",
    "eval_rules.readme.md",
    // 集群身份/状态（peers.toml/state.toml——目录名 cluster 通用性高不入
    // 目录表，靠这两个特征件兜）
    "peers.toml",
    "state.toml",
    // 运行时状态库（stale fork / 体积 / 锁面污染）
    "nemesisbot_data.db",
    "nemesisbot_data.db-wal",
    "nemesisbot_data.db-shm",
    "board.db",
    "board.db-wal",
    "board.db-shm",
    "tasks.db",
    "tasks.db-wal",
    "tasks.db-shm",
    // 人格/模板文件族（workspace 根模板整树导入形态）
    "IDENTITY.md",
    "SOUL.md",
    "USER.md",
    "AGENT.md",
    "BOOT.md",
    "BOOTSTRAP.md",
    "HEARTBEAT.md",
    "PRIVACY.md",
    "MEMORY.md",
    "MCP.md",
    "TOOLS.md",
    // workspace 模板脚本
    "install-clawhub-skill.bat",
    "install-clawhub-skill.sh",
];

/// 目录级特征（路径组件匹配）：bot 专属族整树隔离。`state/`/`data/`/
/// `memory/`/`config/`/`logs/` 等通用名**刻意不入表**（项目自有内容
/// 撞名概率不可忽略）——它们的危险内容靠文件级特征兜（tasks.db、
/// nemesisbot_data.db、MEMORY.md 等）。
pub(crate) const BOT_STATE_DIR_SIGNATURES: &[&str] = &[
    ".nemesisbot",
    "personas",
    "plugin-data",
    "memory_vector",
    "handoffs",
    "agents",
    "board",
    "backups",
    "cron",
    "forge",
    "goals",
];

/// 扫描跳过目录（任意层组件命中 = 整条 delta 跳过）：构建垃圾归
/// .gitignore 管辖（非本闸语义），bot 状态也不会住在这些目录里；
/// `.git` 跳过 = 仓库完整性优先（见模块头诚实边界）。
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target"];

/// 卫生闸报告（moved/failed 均为仓库相对路径显示形态）。
#[derive(Debug, Default)]
pub(crate) struct HygieneReport {
    pub moved: Vec<String>,
    pub failed: Vec<String>,
}

impl HygieneReport {
    pub(crate) fn is_empty(&self) -> bool {
        self.moved.is_empty() && self.failed.is_empty()
    }
}

/// 变更面卫生扫描（capture 前调用）：`repo_dir` + 发车前钉住的
/// `baseline_commit` → 基线以来 delta 面上的 bot 状态特征件 →
/// quarantine-move 到 `quarantine_dir`（相对结构保留）。仓库打不开 /
/// 基线 commit 无效 = 空 report + debug（本闸是兜底不是阻断闸——捕获
/// 主链路的 WARN 通道已在调用方）。
pub(crate) fn sweep_changed_bot_state(
    repo_dir: &Path,
    baseline_commit: &str,
    quarantine_dir: &Path,
) -> HygieneReport {
    let mut report = HygieneReport::default();
    let repo = match git2::Repository::open_ext(
        repo_dir,
        git2::RepositoryOpenFlags::NO_SEARCH,
        Path::new("/"),
    ) {
        Ok(r) => r,
        Err(e) => {
            tracing::debug!("[DeliveryHygiene] 仓库打不开，卫生闸跳过：{e}");
            return report;
        }
    };
    let baseline_tree = (|| -> Option<git2::Tree> {
        let oid = git2::Oid::from_str(baseline_commit).ok()?;
        repo.find_commit(oid).ok()?.tree().ok()
    })();
    let Some(baseline_tree) = baseline_tree else {
        tracing::debug!("[DeliveryHygiene] 基线 commit 无效，卫生闸跳过");
        return report;
    };
    let mut opts = git2::DiffOptions::new();
    opts.include_untracked(true);
    opts.recurse_untracked_dirs(true);
    let diff = match repo.diff_tree_to_workdir_with_index(Some(&baseline_tree), Some(&mut opts)) {
        Ok(d) => d,
        Err(e) => {
            tracing::debug!("[DeliveryHygiene] 基线 diff 失败，卫生闸跳过：{e}");
            return report;
        }
    };
    // delta 路径 → 分类命中 → 逐 delta 文件隔离，BTreeSet 去重 + 确定性
    // 顺序执行。整树导入形态下每个 blob 都是 delta——逐 delta 移动覆盖面
    // 等同整树，且签名目录里的零 delta 基线自有内容绝不被连带
    //（BUG-20261203-013：整树 move 会把基线自有件删出工作树，交付 patch
    // 记入伪删除）。
    let mut targets: BTreeSet<PathBuf> = BTreeSet::new();
    for delta in diff.deltas() {
        if delta.status() == git2::Delta::Deleted {
            continue; // workdir 已无此内容，无可隔离物
        }
        let Some(path) = delta.new_file().path().or_else(|| delta.old_file().path()) else {
            continue;
        };
        if quarantine_target_for(path).is_some() {
            targets.insert(path.to_path_buf());
        }
    }
    for rel in &targets {
        match move_to_quarantine(repo_dir, rel, quarantine_dir) {
            Ok(()) => report.moved.push(display_rel(rel)),
            Err(e) => {
                tracing::warn!("[DeliveryHygiene] 隔离失败 {}：{e}", rel.display());
                report.failed.push(display_rel(rel));
            }
        }
    }
    report
}

/// 仓库相对路径 → git 正斜杠显示形态。git delta 恒用 `/`；Windows 下
/// components collect 重建的目录级目标产 `\`——报告/审计统一归一
/// （跨平台可 grep），实际移动仍用 OS 原生 PathBuf 不受影响。
fn display_rel(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// delta 相对路径 → bot 状态分类命中（Some = 该 delta 文件须隔离；返回
/// 值为归类根：目录特征返回整树根 or 文件特征返回自身。扫描侧只取
/// `is_some`，移动单位是 delta 文件本身，BUG-20261203-013）。SKIP_DIRS
/// 组件任意层出现 = 整条跳过。目录匹配取**首个（最浅）命中组件**为整树
/// 根；末段组件不做目录匹配（git delta 恒指向 blob 文件，末段是文件名）。
fn quarantine_target_for(rel: &Path) -> Option<PathBuf> {
    let total = rel.components().count();
    let mut matched_dir: Option<PathBuf> = None;
    for (i, comp) in rel.components().enumerate() {
        let name = comp.as_os_str().to_string_lossy();
        if SKIP_DIRS.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
            return None;
        }
        if matched_dir.is_none()
            && i + 1 < total
            && BOT_STATE_DIR_SIGNATURES
                .iter()
                .any(|s| s.eq_ignore_ascii_case(&name))
        {
            matched_dir = Some(rel.components().take(i + 1).collect::<PathBuf>());
        }
    }
    if let Some(d) = matched_dir {
        return Some(d);
    }
    let basename = rel.file_name()?.to_string_lossy().into_owned();
    BOT_STATE_FILE_SIGNATURES
        .iter()
        .any(|s| s.eq_ignore_ascii_case(&basename))
        .then(|| rel.to_path_buf())
}

/// quarantine-move：复制（目录递归）到 quarantine_dir 保留相对结构 →
/// 原件韧性删除（nemesis-utils fsutil——Windows AV/索引器瞬时句柄是
/// 常态不是异常）。复制失败 = 原地不动（交付树完整，失败计数可观测）；
/// 复制成功但删除失败 = 隔离区已有副本 + 失败计数（双份状态可观测，
/// 不静默）。
fn move_to_quarantine(repo_dir: &Path, rel: &Path, quarantine_dir: &Path) -> std::io::Result<()> {
    let src = repo_dir.join(rel);
    let dst = quarantine_dir.join(rel);
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if src.is_dir() {
        copy_dir_recursive(&src, &dst)?;
        if !nemesis_utils::fsutil::remove_dir_all_resilient(&src) {
            return Err(std::io::Error::other(format!(
                "原件目录删除失败（隔离区副本已在 {}）",
                dst.display()
            )));
        }
    } else {
        std::fs::copy(&src, &dst)?;
        if !nemesis_utils::fsutil::remove_file_resilient(&src) {
            return Err(std::io::Error::other(format!(
                "原件文件删除失败（隔离区副本已在 {}）",
                dst.display()
            )));
        }
    }
    Ok(())
}

/// 目录递归复制。有序消费 read_dir 结果（NTFS 字典序 vs ext4 哈希序——
/// 顺序是平台实现细节，复制产物必须确定性）。
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    let mut entries: Vec<std::fs::DirEntry> =
        std::fs::read_dir(src)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let target = dst.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir_recursive(&e.path(), &target)?;
        } else {
            std::fs::copy(e.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
