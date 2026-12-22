//! capture —— 使用期数据回流落盘（决议 3）。
//!
//! 布局：`<workspace>/ziwei/runs/<profile_id>/capture.jsonl`，每行一条
//! JSON（ts + 来源工具 + 数据快照）。保留策略：7 天 TTL +
//! 每 profile 512 MB 上限，超限删最旧一半（重写文件，尾部新数据保住）。
//! 快照可能带目标业务数据 → 审计只记 hash+size，不落全文（对齐图片管线）。

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// 默认保留策略（config 可覆盖，经 ZiweiConfig runs_ttl_days）。
pub const DEFAULT_TTL_DAYS: u64 = 7;
/// 每 profile capture.jsonl 上限（字节）。
pub const MAX_BYTES_PER_PROFILE: u64 = 512 * 1024 * 1024;

/// 使用期捕获存储（每 profile 一个 jsonl）。
pub struct CaptureStore {
    runs_dir: PathBuf,
}

/// 清扫报告（诚实计数）。
#[derive(Debug, Default, PartialEq)]
pub struct SweepReport {
    /// 按 TTL 删除的 profile 目录数。
    pub expired_profiles: usize,
    /// 按容量截断的文件数。
    pub size_truncated: usize,
    /// 清扫后仍存在的 profile 数。
    pub kept: usize,
}

impl CaptureStore {
    pub fn new(workspace: &Path) -> CaptureStore {
        CaptureStore {
            runs_dir: workspace.join("ziwei").join("runs"),
        }
    }

    fn profile_file(&self, profile_id: &str) -> PathBuf {
        self.runs_dir.join(profile_id).join("capture.jsonl")
    }

    /// 追加一条捕获记录（`{"ts":<rfc3339>,"profile":..,"tool":..,..}` 形态
    /// 由调用方组好；这里只补 ts 缺省）。坏 JSON 行不可能是自己的产物——
    /// 调用方传 serde_json::Value 保证。
    pub fn append(&self, profile_id: &str, mut record: serde_json::Value) -> std::io::Result<()> {
        let path = self.profile_file(profile_id);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if record.get("ts").is_none()
            && let Some(obj) = record.as_object_mut()
        {
            obj.insert(
                "ts".into(),
                serde_json::Value::String(chrono::Utc::now().to_rfc3339()),
            );
        }
        // 逐条撕裂尾修复撤除（BUG-20261222-019，chat_log BUG-20261222-012
        // 同判据）：CaptureStore 是 Arc 共享的无锁多写者（scheduler 定时
        // 捕获与 session 操作并发 append 同一 profile 文件），补尾的探测+写
        // 与他写者 write_all 半途不可区分，补出的 `\n` 劈行。崩溃残留尾行
        // 由读端逐行隔离兜底（read_recent 坏行只损失自身）。整行（含换行）
        // 单次 write_all——`writeln!` 两段写并发插段粘行（receipt 016 同款）。
        let mut f = std::fs::OpenOptions::new()
            .read(true)
            .create(true)
            .append(true)
            .open(&path)?;
        let record_line = record.to_string();
        let mut buf = record_line;
        buf.push('\n');
        f.write_all(buf.as_bytes())?;
        Ok(())
    }

    /// 读回某 profile 的最近 `limit` 条记录（WSAPI 会话视图「最近捕获」用）。
    /// 只保留尾部 limit 条的滑动窗口——旧形态全量
    /// collect 后再切片，capture.jsonl 上限 512MB，读侧一次性载入即数百
    /// MB 级瞬时峰值（gateway 常驻进程反复触发 = 内存压力）。
    pub fn read_recent(&self, profile_id: &str, limit: usize) -> Vec<serde_json::Value> {
        let path = self.profile_file(profile_id);
        let Ok(f) = std::fs::File::open(&path) else {
            return Vec::new();
        };
        let mut recent: std::collections::VecDeque<serde_json::Value> =
            std::collections::VecDeque::with_capacity(limit.min(1024));
        for l in BufReader::new(f).lines() {
            // 逐行隔离（BUG-20261222-006）：坏 UTF-8 行只损失自身——旧
            // `map_while(|l| l.ok())` 在首个坏行处停转，坏行之后的全部
            // 记录从「最近捕获」视图静默消失（BUG-20261121-058② 同根因）。
            let Ok(l) = l else { continue };
            if limit == 0 {
                break; // 旧形态 limit=0 返回空，语义不变
            }
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&l) {
                if recent.len() == limit {
                    recent.pop_front();
                }
                recent.push_back(v);
            }
        }
        recent.into_iter().collect()
    }

    /// 清扫：TTL + 每 profile 容量上限（网关启动时 + 每 10 分钟周期）。
    pub fn sweep(&self, ttl: std::time::Duration, max_bytes: u64) -> SweepReport {
        let mut report = SweepReport::default();
        let Ok(entries) = std::fs::read_dir(&self.runs_dir) else {
            return report;
        };
        let now = std::time::SystemTime::now();
        let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        dirs.sort(); // read_dir 顺序是平台细节——显式排序（CLAUDE.md 环境速查）
        for dir in dirs {
            if !dir.is_dir() {
                continue;
            }
            let file = dir.join("capture.jsonl");
            let meta = match std::fs::metadata(&file) {
                Ok(m) => m,
                Err(_) => continue, // 无 capture.jsonl 的目录不碰（非本 store 资产）
            };
            // TTL：mtime 早于 cutoff → 删整个 profile 目录
            match meta.modified() {
                Ok(mtime) if now.duration_since(mtime).unwrap_or_default() > ttl => {
                    // 清理面语义（横扫族 C 二轮，2026-11-06）：sweep 是后台
                    // 清扫，删除失败不炸 sweep 但必须 WARN 留痕（旧实现
                    // `_retry().is_ok()` 静默跳过——过期目录滞留无任何线索）。
                    if nemesis_utils::fsutil::remove_dir_all_resilient(&dir) {
                        report.expired_profiles += 1;
                    }
                    continue;
                }
                Err(_) => continue,
                Ok(_) => {}
            }
            // 容量：超限删最旧一半（行级重写）；截断失败 WARN 留痕不计数
            //（文件仍超限，下轮 sweep 重试）
            if meta.len() > max_bytes {
                match truncate_keep_newest(&file, max_bytes) {
                    Ok(()) => report.size_truncated += 1,
                    Err(e) => {
                        tracing::warn!("[ziwei][capture] 截断失败（{}）：{e}", file.display())
                    }
                }
            }
            report.kept += 1;
        }
        report
    }
}

/// 保留文件尾部（最新）行，使重写后 ≤ max_bytes（至少保留最后一行，
/// 即使它自己超限——单条超大记录不静默丢）。
fn truncate_keep_newest(file: &Path, max_bytes: u64) -> std::io::Result<()> {
    let f = std::fs::File::open(file)?;
    let len = f.metadata()?.len();
    // 从尾部向前找起点：简化实现——逐行读入并从尾部累计（512MB 上限内
    // 内存可承受；超上限场景是滥用，此时诚实占用而非静默丢数据）。
    // 读失败/非 UTF-8 行诚实上浮放弃截断（BUG-20261121-058②：旧
    // `map_while(|l| l.ok())` 在错误点静默掐断，重写后错误点之后全部
    // 行永久丢失——与「单条超大记录不静默丢」同一不变量，截断永远
    // 不得静默丢行）。
    let lines: Vec<String> = BufReader::new(f)
        .lines()
        .collect::<std::io::Result<Vec<String>>>()?;
    let mut keep_from = lines.len();
    let mut acc = 0u64;
    for (i, line) in lines.iter().enumerate().rev() {
        acc += line.len() as u64 + 1; // +\n
        if acc > max_bytes {
            keep_from = i + 1;
            break;
        }
        keep_from = i;
    }
    if keep_from >= lines.len() {
        if lines.is_empty() {
            return Ok(()); // 空文件无可截
        }
        // 最新一条自己就超限：仍保它（单条超大记录不静默丢，注释承诺）
        keep_from = lines.len() - 1;
    }
    let mut content = String::new();
    for line in &lines[keep_from..] {
        content.push_str(line);
        content.push('\n');
    }
    // 原子重写（BUG-20261121-058①，bug59/唯一临时名家族收编）：旧手写
    // 固定名 `capture.jsonl.tmp` 被残留垃圾占用（目录形态最顽固）时
    // File::create 必败，该 profile 的容量截断从此每轮 sweep WARN 空转
    // 永久失效。helper 自带唯一临时名 create_new + sync_all 先于 rename
    // + 失败清理（同族收编参照 experience_store trim / memory graph
    // persist，20+ 站点既有惯例）。
    nemesis_utils::file::write_file_atomic(&file.to_string_lossy(), content.as_bytes(), 0o644)
        .map_err(std::io::Error::other)?;
    tracing::info!(
        "[ziwei] capture 截断：{} → {}（保留尾部 {} 行）",
        len,
        max_bytes,
        lines.len() - keep_from
    );
    Ok(())
}

#[cfg(test)]
mod tests;
