//! `nemesisbot session homes-audit` — 孤儿 home 树对账（v3 批次 5 / 新③）。
//!
//! v3 全体会话目录化后，会话 home 资产树活在 `agents/{类型}/{id}/home/`
//! 八根之下；正常生命周期里树随会话 meta 的路由锚（`home_agent_id` +
//! `home_type`）生、随删除/清扫整树进回收站死。**孤儿树** = typed 根下
//! 存在、但全 workspace 没有任何 live meta 指向的树——来源只能是异常
//! 窗口（人工误删 meta / 历史缺陷残留 / 外力搬动）。本命令提供**手动**
//! 对账面（计划新③拍板：不做启动自动清扫——自动删树违背「保守方向」，
//! 列单 + 人工确认两段式）：
//!
//! ```text
//! nemesisbot session homes-audit                 # 列单（无副作用）
//! nemesisbot session homes-audit --delete --yes  # 删除全部「可删除孤儿」
//! ```
//!
//! 分类纪律（保守方向，宁多列不误删）：
//! - **可删除孤儿**：`{id}` 目录内容恰为 `home/` 一项、id 受控（32 位
//!   hex，[`nemesis_agent::session_home::is_controlled_home_id`] 单一真相
//!   源）、且**任何 meta 都不引用该 id**（typed / flat 引用一并计入——
//!   flat 引用指向 `agents/{id}/home` 旧位，但 id 级命中说明这个键仍被
//!   某会话持有，typed 根下的同名 id 树属可疑漂移，不归本命令裁）。
//! - **锚漂移（只列不删）**：id 被引用但 (type, id) 无一命中——meta 指向
//!   别处（flat 位 / 其他类型段），typed 根下的树是半迁移态，人工裁决。
//! - **形态异常（只列不删）**：id 不受控 / `{id}` 目录含 `home/` 之外的
//!   内容（未知内容 = 用户数据嫌疑，永不自动碰）。
//! - **扁平位永不判孤儿**（拍板 4 原地承诺）：只枚举八根 typed 子目录，
//!   `agents/{hex}/home` 一概不进射程。
//!
//! 删除走 [`nemesis_utils::fsutil`] 韧性包装（Windows AV/索引器瞬时句柄
//! 是常态）；删后 best-effort 摘 `{类型}` 空壳（非空即败 rmdir 护栏）。
//! 回收站在场与本命令无关：孤儿树**直接删除不进回收站**——回收站的
//! 恢复承诺以 trash.json 清单寻址（三元组重算落点），孤儿树无清单、
//! 恢复链不成立，塞进去只会造出恢复不了的僵尸条目。

use anyhow::{Result, bail};
use nemesis_path::session_kind::TYPE_SEGMENTS;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// 一处 typed 根下的候选条目（列单/删除共用行形态）。
pub(crate) struct AuditEntry {
    pub type_segment: &'static str,
    pub id: String,
    pub dir: PathBuf,
    pub size_bytes: u64,
    /// true = 可删除孤儿（干净形态 + 零引用）；false = 只列不删。
    pub deletable: bool,
    /// 只列不删的原因（deletable=false 时非空）。
    pub note: String,
}

/// 扫描报告（纯结构，测试断言面；打印与删除在 [`run_audit`] 分离）。
struct AuditReport {
    meta_count: usize,
    clean: Vec<AuditEntry>,
    flagged: Vec<AuditEntry>,
}

/// 扫描八根 + live meta 引用集 → 分类报告（零副作用，纯读）。
fn audit_scan(ws: &Path) -> AuditReport {
    let session_logs = nemesis_path::resolve_session_logs_dir_in_workspace(ws);
    let (referenced_ids, meta_count) = collect_live_references(&session_logs);

    let mut entries: Vec<AuditEntry> = Vec::new();
    for seg in TYPE_SEGMENTS {
        let root = nemesis_path::resolve_agents_root_in_workspace(ws).join(seg);
        let Ok(rid) = std::fs::read_dir(&root) else {
            continue; // 根不存在 = 该类型段无树（诚实静默）
        };
        // BUG-20261212-066：根下条目按「不解引用的 dir 事实」入候选——
        // `DirEntry::file_type()` 不跟随符号链接。旧 `is_dir()` 跟随语义把
        // 目录 symlink 当真目录穿读目标内容做分类（外来数据当分类依据，
        // 可判成可删除孤儿；删除面 std 不穿链接只摘链接本体——分类与被删
        // 对象错位）。symlink 条目与平铺文件同待遇：不进射程。R6010 同族
        // 纪律：fs 枚举做资产裁决不得跟随链接。
        let mut ids: Vec<PathBuf> = rid
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
            .map(|e| e.path())
            .collect();
        ids.sort();
        for dir in ids {
            if !dir.is_dir() {
                continue; // 根下意外平铺文件：未知形态，不进射程
            }
            let Some(id) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let id = id.to_string();
            let controlled = nemesis_agent::session_home::is_controlled_home_id(&id);
            let contents = match dir_contents(&dir) {
                Some(c) => c,
                None => continue, // 枚举失败 = 不确定，不动
            };
            let has_home = contents.iter().any(|n| n == nemesis_path::HOME_SEGMENT);
            let foreign: Vec<&String> = contents
                .iter()
                .filter(|n| *n != nemesis_path::HOME_SEGMENT)
                .collect();
            let size = if has_home { dir_size(&dir) } else { 0 };
            let referenced_any = referenced_ids.contains(&id);
            let referenced_typed = meta_count > 0 && referenced_typed_pair(&session_logs, seg, &id);
            let note = if !controlled {
                "id 形态不受控（非 32 位 hex，非分配点产物）".to_string()
            } else if !foreign.is_empty() {
                let names: Vec<String> = foreign.iter().map(|s| (*s).clone()).collect();
                format!("目录含 home/ 之外内容: {}", names.join(", "))
            } else if !has_home {
                "无 home/ 树（空壳或未知形态）".to_string()
            } else if referenced_typed {
                continue; // 有锚指向：活树，根本不是孤儿（连列都不列）
            } else if referenced_any {
                "锚漂移：id 被其他 meta 引用但 (类型段,id) 无一命中".to_string()
            } else {
                String::new()
            };
            entries.push(AuditEntry {
                type_segment: seg,
                id,
                dir,
                size_bytes: size,
                deletable: note.is_empty(),
                note,
            });
        }
    }
    let (clean, flagged) = entries.into_iter().partition(|e| e.deletable);
    AuditReport {
        meta_count,
        clean,
        flagged,
    }
}

/// 对账主入口（CLI 装配点：`session.rs` 已完成 home 解析与一致性校验）。
///
/// `delete=false` 纯列单；`delete=true` 必须携带 `yes`（两段式确认——
/// 先跑一次列单看清再显式 `--delete --yes`），否则 loud 拒绝。
pub fn run_audit(home: &Path, delete: bool, yes: bool) -> Result<()> {
    if delete && !yes {
        bail!(
            "删除需要显式确认：先跑 `session homes-audit` 看清单，\
             确认无误后加 --delete --yes 重跑。"
        );
    }
    let ws = crate::common::workspace_path(home);
    let report = audit_scan(&ws);
    let AuditReport {
        meta_count,
        clean,
        flagged,
    } = report;
    println!(
        "孤儿 home 树对账（workspace: {}）\n  扫描 live meta: {} 份 / 八类型根",
        ws.display(),
        meta_count
    );
    if clean.is_empty() && flagged.is_empty() {
        println!("✅ 无孤儿：八根之下所有树都有 live meta 指向（或根不存在）");
        return Ok(());
    }
    if !clean.is_empty() {
        println!("\n[可删除孤儿] {} 处:", clean.len());
        for e in &clean {
            println!(
                "  - {}/{}  ({})",
                e.type_segment,
                e.id,
                fmt_bytes(e.size_bytes)
            );
        }
    }
    if !flagged.is_empty() {
        println!("\n[只列不删] {} 处（人工裁决）:", flagged.len());
        for e in &flagged {
            println!("  - {}/{}  — {}", e.type_segment, e.id, e.note);
        }
    }

    if !delete {
        if !clean.is_empty() {
            println!(
                "\n（列单模式，未删除任何内容；确认后加 --delete --yes 重跑删除全部可删除孤儿）"
            );
        }
        return Ok(());
    }
    if clean.is_empty() {
        println!("\n无可删除孤儿（--delete 无事发生）");
        return Ok(());
    }
    println!();
    let mut deleted = 0usize;
    let mut failed = 0usize;
    for e in &clean {
        if nemesis_utils::fsutil::remove_dir_all_resilient(&e.dir) {
            deleted += 1;
            println!("  🗑 已删除 {}/{}", e.type_segment, e.id);
            // 空壳摘除：{类型} 根清空后 rmdir（非空即败 = 竞态护栏）；
            // agents/ 共享根不碰（扁平存量 home 同住）。
            // BUG-20261210-028：audit CLI 一次性位点，瞬时句柄走韧性退避。
            let root = nemesis_path::resolve_agents_root_in_workspace(&ws).join(e.type_segment);
            nemesis_utils::fsutil::remove_dir_resilient(&root);
        } else {
            failed += 1;
            println!(
                "  ⚠ 删除失败（韧性重试耗尽，残留交人工复查）: {}/{}",
                e.type_segment, e.id
            );
        }
    }
    println!("\n删除完成：{deleted} 成功 / {failed} 失败");
    if failed > 0 {
        bail!("{failed} 处删除失败（见上方清单）");
    }
    Ok(())
}

/// 全 workspace live meta 引用集：读 `logs/session_logs/*.meta.json`，
/// 返回（被引用的 home id 集, 扫描的 meta 份数）。用 `serde_json::Value`
/// 宽松解析（meta schema 演进不炸对账；home_agent_id/home_type 取字符串
/// 字段，其余忽略）。
fn collect_live_references(session_logs: &Path) -> (BTreeSet<String>, usize) {
    let mut ids = BTreeSet::new();
    let mut count = 0usize;
    let Ok(rd) = std::fs::read_dir(session_logs) else {
        return (ids, 0);
    };
    for e in rd.filter_map(|e| e.ok()) {
        let p = e.path();
        if !p
            .file_name()
            .is_some_and(|n| n.to_string_lossy().ends_with(".meta.json"))
        {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue; // 坏 meta = 无引用贡献（对账是读侧面，不修数据）
        };
        count += 1;
        if let Some(id) = v.get("home_agent_id").and_then(|x| x.as_str()) {
            ids.insert(id.to_string());
        }
    }
    (ids, count)
}

/// (类型段, id) 精确引用判定：是否存在 meta 同时带该 id 与该类型段。
/// 与 [`collect_live_references`] 分开（id 级集合复用，typed 级按需
/// 二次读——孤儿数量 << meta 数量，反向枚举便宜）。
fn referenced_typed_pair(session_logs: &Path, seg: &str, id: &str) -> bool {
    let Ok(rd) = std::fs::read_dir(session_logs) else {
        return false;
    };
    for e in rd.filter_map(|e| e.ok()) {
        let p = e.path();
        if !p
            .file_name()
            .is_some_and(|n| n.to_string_lossy().ends_with(".meta.json"))
        {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let mid = v.get("home_agent_id").and_then(|x| x.as_str());
        let mty = v.get("home_type").and_then(|x| x.as_str());
        if mid == Some(id) && mty == Some(seg) {
            return true;
        }
    }
    false
}

/// 目录直接子项名（排序；枚举失败 = None → 调用方跳过）。
fn dir_contents(dir: &Path) -> Option<Vec<String>> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
        .collect();
    v.sort();
    Some(v)
}

/// 目录递归字节量（与 logs_sweeper::dir_size 同源复用——链接条目不跟随
/// 守卫单一真相源）。
fn dir_size(dir: &Path) -> u64 {
    crate::session::logs_sweeper::dir_size(dir)
}

fn fmt_bytes(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
}

#[cfg(test)]
mod tests;
