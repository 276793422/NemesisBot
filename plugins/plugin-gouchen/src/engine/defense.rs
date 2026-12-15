//! 防守翼引擎臂（批次四 A：文件监控 + 备份恢复；批次四 B：日志监听件 +
//! 流量 tap；批次四 C：外流告警 + 研判聚合；批次四 D：处置四 + 加固四；
//! 批次四 E：现场件三臂 + hook 两臂）。
//!
//! 与 tests.rs 同形态的 engine 子模块——`impl Engine` 防守方法 + 走树/
//! 备份纯函数。存储布局（store.rs StorePaths 单一真相源）：
//! `<data>/defense/monitor/{baseline.json,changes.jsonl,watch.json}` +
//! `<data>/defense/backups/<条目哈希16>/<版本毫秒>` +
//! `<data>/defense/{logtail.json,logtail.jsonl,tap.json,tapd.jsonl}` +
//! `<data>/defense/{exfil.json,exfil.jsonl,promote.jsonl,suspends.json}` +
//! `<data>/defense/assets.json`。哨兵事件档不在数据目录——哨兵同目录
//! `<文件名>.events.jsonl`（哨兵运行时落盘面，本机直写语义）。
//!
//! 语义钉：
//! - **内容完整性真相**：基线 sha256 对比——mtime 变而内容未变不算篡改；
//!   越哈希帽（8MB）的条目 partial=true 只记 size/mtime（诚实标注哈希
//!   不完整，二者都变才算改）；
//! - **巡逻欲态盘上真相源**：watch.json 是唯一权威，线程常驻轮询
//!   （payload_server 先例）——重启恢复启停态，estop 冻结周期跳过；
//! - **变化史轮转**：changes.jsonl 触顶改名留一代（events 同族纪律）；
//! - **零变化不发事件**：巡逻周期（quiet 臂）仅在检出变化时发
//!   DEF_MON_CHANGES——事件面不被空周期刷屏；手动扫描恒发（操作留痕）；
//! - **备份幂等版本化**：条目哈希 16 = sha256(rel)[..16]；版本 = 备份
//!   时刻毫秒；轮转按 policy.keep 删旧版本文件与 meta 行；
//! - **路径安全**：条目相对路径过 safe_rel（`..`/盘符/前导斜杠/超长拒）
//!   才拼绝对路径——备份恢复写回不出监控根；
//! - **日志件 tail-only**（批次四 B）：首见路径从当前末尾起步（历史不
//!   回放——半行不消费直到换行到齐）；文件变短 = 轮转/重置 → 从新末尾
//!   续起；行规则命中落语料议题（source=log）；
//! - **流量 tap = 本机 TCP 转发**（批次四 B，非内核抓包——诚实边界）：
//!   listen → forward upstream 双向搬运；上行首部（请求头）旁路记录摘要
//!   加规则命中落语料（source=tap）；estop 停听（监听摘除端口释放，
//!   release 后下周期重绑）；默认绑回环，对外可见需显式给 0.0.0.0。

use serde_json::json;
use std::collections::{BTreeMap, VecDeque};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::{Engine, EngineConfig, resolve_scan_root};
use crate::model::{
    AssetRow, AssetsLedger, BackupMeta, BackupPolicy, BackupVersion, ExfilState, LogTailState,
    MonBaseline, MonEntry, MonWatchState, SCHEMA_VERSION, SuspendLedger, SuspendRow, TapState,
    event_type, face, issue_source, mon_change_kind, new_id, norm_rel,
};
use crate::profile::ProfileRegistry;
use crate::rules::layer;
use crate::store::{StorePaths, UpsertOutcome, parse_json, write_json_pretty};
use crate::timeutil::now_ms;

// ---------------------------------------------------------------------------
// 常量帽（诚实边界——不按「通常够大」）
// ---------------------------------------------------------------------------

/// 基线内容哈希帽：单文件 ≤8MB 才算 sha256；越帽条目 partial=true 只记
/// size/mtime（二者都变才算改——诚实标注完整性弱化）。
const MON_HASH_CAP_BYTES: u64 = 8 * 1024 * 1024;
/// 基线条目数帽（走树诚实停——不静默截断）。
const MON_MAX_FILES: usize = 20_000;
/// 走树深度帽（深层嵌套防御——超深子树记 skipped）。
const MON_MAX_DEPTH: usize = 24;
/// 单条目备份帽：≤16MB 才入备份库；越帽跳过并注记。
const BACKUP_FILE_CAP_BYTES: u64 = 16 * 1024 * 1024;
/// 变化史轮转帽（行数——events 同族纪律：触顶改名留一代）。
const CHANGES_ROTATE_LINES: usize = 4000;
/// 巡逻间隔缺省/边界秒。
const WATCH_INTERVAL_DEFAULT_SECS: u64 = 60;
const WATCH_INTERVAL_MIN_SECS: u64 = 30;
const WATCH_INTERVAL_MAX_SECS: u64 = 3600;
/// 条目相对路径长度帽。
const REL_PATH_CHARS_CAP: usize = 512;
/// 日志收割单行字符帽（超长截断——日志行可能巨长）。
const LOG_LINE_CHARS_CAP: usize = 512;
/// tap 上行首部捕获帽（HTTP 请求头 ≤8KB——足够主流头部，防巨包吃内存）。
const TAP_HEAD_CAPTURE_BYTES: usize = 8 * 1024;
/// tap 摘要落盘字符帽（请求行 + 头部截断形态）。
const TAP_DIGEST_CHARS_CAP: usize = 512;
/// tap 每 tick 最多受理连接数（backlog 兜底防惊群）。
const TAP_ACCEPTS_PER_TICK: usize = 16;
/// tap 连接读写空闲超时秒（双泵任一端超时即拆链——防线程泄漏）。
const TAP_CONN_TIMEOUT_SECS: u64 = 60;
/// 监听件行史轮转帽（logtail/tapd/exfil/promote 台账共用——changes 同族纪律；
/// 升格台账在 engine.rs 主体复用——pub(super)）。
pub(super) const LISTEN_ROTATE_LINES: usize = 4000;
/// 得分物外流同内容去重窗口毫秒（D9：同形态内容在窗口内只报一次——
/// 日志反复刷同一段 payload 不刷屏；跨臂共享同一张去重表）。
const EXFIL_DEDUP_WINDOW_MS: u64 = 600_000;
/// 外流形态缺省正则（state 未配 pattern 时的通用 flag 形）。
const EXFIL_DEFAULT_PATTERN: &str = r"flag\{[^}]*\}";
/// 外流命中摘录字符帽（台账行 matched 字段截断）。
const EXFIL_MATCHED_CHARS_CAP: usize = 256;
/// 挂起清单行数帽（维护模式积压诚实拒新——先清理再挂）。
const SUSPEND_MAX_ROWS: usize = 200;
/// 挂起改名后缀（原名 + 后缀 = 隔离位；恢复即改回）。
const SUSPEND_SUFFIX: &str = ".gch_suspended";
/// 加固审计发现条数帽（脏树诚实停采——余量注记）。
const HD_FINDINGS_CAP: usize = 200;
/// 敏感配置/密钥文件名命中上报帽。
const HD_SENSITIVE_ROWS_CAP: usize = 100;
/// 哨兵模板文件名（`<config>/language/<lang>/gd.tmpl`——与后门 bd.tmpl
/// 同目录约定，不同文件名不同标记 GCSDS/GCSDE；单一真相源）。
const GD_TEMPLATE_FILE: &str = "gd.tmpl";
/// 哨兵缺省基名（按语言补扩展——php→.php 等 GD_LANG_EXTS 单一真相源）。
const GD_SENTINEL_BASE_NAME: &str = "gouchen_sentinel";
/// 哨兵台账行数帽（记录件积压诚实拒新——先清册再下）。
const ASSET_MAX_ROWS: usize = 64;
/// 哨兵规则表条数帽（形态黑名单积压诚实拒）。
const HOOK_RULES_MAX: usize = 64;
/// 规则 needle 字符帽（嵌入协议安全：竖线/换行/控制字符另闸）。
const HOOK_NEEDLE_CHARS_CAP: usize = 256;
/// hook 事件视图单文件收割帽（行——内存有界；总量以 total 权威）。
const HOOK_EVENTS_CAP: usize = 500;
/// 哨兵渲染字节帽（模板+嵌入渲染后——记录件不是大件，超帽=模板病）。
const GD_RENDER_BYTES_CAP: usize = 16 * 1024;
/// 哨兵策略档（记录+阻断两档——哨兵是防御测量件不是 WAF 产品的边界）。
const ASSET_MODE_RECORD: &str = "record";
const ASSET_MODE_BLOCK: &str = "block";
/// 语言 → 哨兵扩展映射（批次 E 三包；批次 F 随语言包全集生长）。
const GD_LANG_EXTS: [(&str, &str); 6] = [
    ("php", ".php"),
    ("asp", ".asp"),
    ("aspx", ".aspx"),
    ("jsp", ".jsp"),
    ("python", ".py"),
    ("node", ".js"),
];

// ---------------------------------------------------------------------------
// 纯函数：路径安全 / 哈希 / 元时间
// ---------------------------------------------------------------------------

/// 条目相对路径安全闸（监控根相对形态统一）：反斜杠归一、去前导斜杠、
/// `..` 段拒绝（穿越）、盘符冒号拒绝、超长拒绝。返回归一后相对路径。
fn safe_rel(rel: &str) -> Result<String, String> {
    let r = rel.trim().replace('\\', "/");
    let r = r.trim_start_matches('/');
    if r.is_empty() {
        return Err("条目路径为空".to_string());
    }
    if r.split('/').any(|seg| seg == "..") {
        return Err(format!("条目路径含 .. 段（穿越拒绝）: {r}"));
    }
    if r.contains(':') {
        return Err(format!("条目路径含冒号（盘符/流名拒绝）: {r}"));
    }
    if r.chars().count() > REL_PATH_CHARS_CAP {
        return Err(format!("条目路径超长（>{REL_PATH_CHARS_CAP} 字符）"));
    }
    Ok(r.to_string())
}

/// 相对路径 → 条目哈希 16（sha256 hex 截断——文件名安全且确定性）。
fn entry_hash16(rel: &str) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(rel.as_bytes());
    let hex = format!("{digest:x}");
    hex[..16].to_string()
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(bytes);
    format!("{digest:x}")
}

/// 文件修改时间毫秒（取不到 = 0——诚实降级不猜）。
fn mtime_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 监控根走树（BFS + 排序 read_dir——顺序确定化跨平台一致）。符号链接
/// 不跟（安全纪律，与攻击 walk 同款）；越帽条目记 skipped 不静默。
fn walk_tree(root: &str, skipped: &mut Vec<String>) -> Result<Vec<MonEntry>, String> {
    let root_path = PathBuf::from(root);
    let mut out: Vec<MonEntry> = Vec::new();
    let mut queue: VecDeque<(PathBuf, usize)> = VecDeque::new();
    queue.push_back((root_path.clone(), 0));
    let mut symlink_noted = false;
    while let Some((dir, depth)) = queue.pop_front() {
        if out.len() >= MON_MAX_FILES {
            skipped.push(format!(
                "文件数帽触顶（{MON_MAX_FILES}）——走树诚实停，余量未采"
            ));
            break;
        }
        if depth > MON_MAX_DEPTH {
            skipped.push(format!("{}: 深度越帽（>{MON_MAX_DEPTH}）", norm_rel(&dir)));
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            skipped.push(format!("{}: 目录不可读（跳过）", norm_rel(&dir)));
            continue;
        };
        let mut entries: Vec<std::fs::DirEntry> = rd.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let Ok(ft) = entry.file_type() else { continue };
            let path = entry.path();
            if ft.is_symlink() {
                if !symlink_noted {
                    symlink_noted = true;
                    skipped.push("含符号链接——不跟（安全纪律）".to_string());
                }
                continue;
            }
            if ft.is_dir() {
                queue.push_back((path, depth + 1));
                continue;
            }
            let rel = match path.strip_prefix(&root_path) {
                Ok(p) => norm_rel(p),
                Err(_) => continue,
            };
            if out.len() >= MON_MAX_FILES {
                skipped.push(format!(
                    "文件数帽触顶（{MON_MAX_FILES}）——走树诚实停，余量未采"
                ));
                return Ok(out);
            }
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => {
                    skipped.push(format!("{rel}: 元数据不可读（跳过）"));
                    continue;
                }
            };
            let size = meta.len();
            let mt = mtime_ms(&meta);
            if size > MON_HASH_CAP_BYTES {
                out.push(MonEntry {
                    rel,
                    size,
                    mtime_ms: mt,
                    sha256: String::new(),
                    partial: true,
                });
                continue;
            }
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(_) => {
                    skipped.push(format!("{rel}: 文件不可读（跳过）"));
                    continue;
                }
            };
            out.push(MonEntry {
                rel,
                size,
                mtime_ms: mt,
                sha256: sha256_hex(&bytes),
                partial: false,
            });
        }
    }
    Ok(out)
}

/// 守翼行史通用追加（轮转：触顶先把现文件改名留一代，旧一代删除——
/// events 同款纪律）。返回写入行数。changes/logtail/tapd/exfil/promote
/// 五史共用（跨面升格台账在 engine.rs 主体——pub(super)）。
pub(super) fn append_rotated(
    path: &Path,
    rotated: &Path,
    lines: &[serde_json::Value],
    rotate_lines: usize,
) -> Result<usize, String> {
    use std::io::Write as _;
    let existing = std::fs::read_to_string(path)
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);
    if existing + lines.len() > rotate_lines && existing > 0 {
        let _ = std::fs::remove_file(rotated);
        std::fs::rename(path, rotated).map_err(|e| format!("行史轮转失败: {e}"))?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("行史打开失败 {}: {e}", path.display()))?;
    for l in lines {
        writeln!(f, "{l}").map_err(|e| format!("行史写盘失败: {e}"))?;
    }
    Ok(lines.len())
}

/// 守翼行史通用双文件按序读出（rotated 在前 = 旧代在先）+ 逐行解析；
/// 坏行跳过计数（诚实注记在返回值）。三史共用。
fn read_rotated(path: &Path, rotated: &Path) -> (Vec<serde_json::Value>, usize) {
    let mut lines = Vec::new();
    let mut bad = 0usize;
    for f in [rotated, path] {
        if let Ok(s) = std::fs::read_to_string(f) {
            for l in s.lines() {
                let l = l.trim();
                if l.is_empty() {
                    continue;
                }
                match serde_json::from_str::<serde_json::Value>(l) {
                    Ok(v) => lines.push(v),
                    Err(_) => bad += 1,
                }
            }
        }
    }
    (lines, bad)
}

/// 变化史行追加（monitor/changes.jsonl——轮转留一代）。
fn changes_append(p: &StorePaths, lines: &[serde_json::Value]) -> Result<usize, String> {
    append_rotated(
        &p.defense_changes_file(),
        &p.defense_changes_rotated_file(),
        lines,
        CHANGES_ROTATE_LINES,
    )
}

/// 变化史双文件按序读出。
fn changes_read(p: &StorePaths) -> (Vec<serde_json::Value>, usize) {
    read_rotated(&p.defense_changes_file(), &p.defense_changes_rotated_file())
}

// ---------------------------------------------------------------------------
// Engine 防守方法（文件监控五子动作 + 备份四子动作）
// ---------------------------------------------------------------------------

impl Engine {
    // ---- 内部件 ----

    /// 基线装载（缺席 = Err——监控/备份动作先基线后动的顺序闸）。
    fn mon_baseline_load(&self) -> Result<MonBaseline, String> {
        let p = self.require_data_dir()?;
        let f = p.defense_baseline_file();
        if !f.exists() {
            return Err("监控基线缺席——先 mon_baseline 采集（root 缺省=档案扫描根）".to_string());
        }
        let raw = std::fs::read_to_string(&f)
            .map_err(|e| format!("基线读取失败 {}: {e}", f.display()))?;
        parse_json(&raw)
    }

    /// 监控根解析：显式 root（操作员意图，只验存在）或缺省走档案扫描根
    /// （白名单闸在 resolve_scan_root 内）。
    fn mon_root(&self, explicit: Option<&str>) -> Result<String, String> {
        match explicit {
            Some(r) => {
                let r = r.trim().replace('\\', "/");
                let r = r.trim_end_matches('/');
                if r.is_empty() {
                    return Err("监控根为空".to_string());
                }
                if !PathBuf::from(&r).is_dir() {
                    return Err(format!("监控根不存在或不是目录: {r}"));
                }
                Ok(r.to_string())
            }
            None => {
                let cfg_dir = self.require_config_dir()?;
                let config = EngineConfig::load(cfg_dir)?;
                let profile = ProfileRegistry::new(cfg_dir).resolve(None)?;
                resolve_scan_root(&profile, &config)
            }
        }
    }

    /// 备份条目目录（hash16 落位）。
    fn bk_entry_dir(p: &StorePaths, rel: &str) -> PathBuf {
        p.defense_backups_dir().join(entry_hash16(rel))
    }

    /// 备份策略装载（缺席/损坏 = 缺省 keep=5——损坏不炸面，注记由调用方）。
    fn bk_policy_load(p: &StorePaths) -> BackupPolicy {
        let f = p.defense_backup_policy_file();
        std::fs::read_to_string(&f)
            .ok()
            .and_then(|r| parse_json::<BackupPolicy>(&r).ok())
            .unwrap_or_default()
    }

    /// 单条目备份写库（版本文件 + meta.json 更新 + 轮转）。返回
    /// (版本号, 是否轮转删除数)。
    fn bk_store_one(
        p: &StorePaths,
        rel: &str,
        bytes: &[u8],
        policy_keep: u32,
        v: u64,
    ) -> Result<(u64, usize), String> {
        let dir = Self::bk_entry_dir(p, rel);
        std::fs::create_dir_all(&dir).map_err(|e| format!("备份条目目录创建失败: {e}"))?;
        let file = dir.join(v.to_string());
        let sha = sha256_hex(bytes);
        write_bytes_retry(&file, bytes)?;
        // meta 读改写（原子落盘——write_json_pretty）。
        let meta_path = dir.join("meta.json");
        let mut meta: BackupMeta = std::fs::read_to_string(&meta_path)
            .ok()
            .and_then(|r| parse_json(&r).ok())
            .unwrap_or_else(|| BackupMeta {
                rel: rel.to_string(),
                versions: Vec::new(),
            });
        meta.rel = rel.to_string();
        if !meta.versions.iter().any(|x| x.v == v) {
            meta.versions.push(BackupVersion {
                v,
                sha256: sha,
                size: bytes.len() as u64,
            });
        }
        meta.versions.sort_by_key(|x| x.v);
        // 轮转：keep 之外的老版本删文件 + 删 meta 行。
        let mut rotated = 0usize;
        if policy_keep > 0 && meta.versions.len() > policy_keep as usize {
            let overflow = meta.versions.len() - policy_keep as usize;
            let drop: Vec<u64> = meta.versions.iter().take(overflow).map(|x| x.v).collect();
            for dv in &drop {
                let _ = std::fs::remove_file(dir.join(dv.to_string()));
                rotated += 1;
            }
            meta.versions.drain(..overflow);
        }
        write_json_pretty(&meta_path, &meta)?;
        Ok((v, rotated))
    }

    // ---- 文件监控 ----

    /// 基线采集（mon_baseline）：走树 hash 快照原子落盘——同根重采覆盖，
    /// 无版本（基线是「此刻该是什么」的唯一锚）。
    pub fn mon_baseline(&self, root: Option<&str>) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let root_norm = self.mon_root(root)?;
        let mut skipped = Vec::new();
        let entries = walk_tree(&root_norm, &mut skipped)?;
        let baseline = MonBaseline {
            schema_version: SCHEMA_VERSION,
            root: root_norm.clone(),
            taken_ms: now_ms(),
            entries: entries.clone(),
            skipped: skipped.clone(),
        };
        write_json_pretty(&p.defense_baseline_file(), &baseline)?;
        Ok(json!({
            "root": root_norm,
            "taken_ms": baseline.taken_ms,
            "entries": entries.len(),
            "partial": entries.iter().filter(|e| e.partial).count(),
            "skipped": skipped,
            "note": "基线已落盘（同根重采覆盖）；篡改检测走 mon_scan 对比",
        }))
    }

    /// 手动扫 diff（mon_scan）：当前树 vs 基线三态对比 → 变化史 + 语料
    /// （规则命中防守议题）+ 事件。`loud=true`（手动）恒发事件；
    /// `quiet=true`（巡逻周期）零变化不发。
    pub fn mon_scan(&self, root: Option<&str>) -> Result<serde_json::Value, String> {
        self.mon_scan_inner(root, false)
    }

    fn mon_scan_inner(&self, root: Option<&str>, quiet: bool) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let baseline = self.mon_baseline_load()?;
        let root_norm = self.mon_root(root)?;
        if root_norm != baseline.root {
            return Err(format!(
                "监控根 {root_norm} 与基线根 {} 不一致——同根对比才有篡改语义（重采基线 mon_baseline）",
                baseline.root
            ));
        }
        let run_id = new_id("mon");
        let mut skipped = Vec::new();
        let current = walk_tree(&root_norm, &mut skipped)?;
        let base_map: BTreeMap<&str, &MonEntry> = baseline
            .entries
            .iter()
            .map(|e| (e.rel.as_str(), e))
            .collect();
        let cur_map: BTreeMap<&str, &MonEntry> =
            current.iter().map(|e| (e.rel.as_str(), e)).collect();
        let ts = now_ms();
        let mut added: Vec<&MonEntry> = Vec::new();
        let mut modified: Vec<&MonEntry> = Vec::new();
        let mut removed: Vec<String> = Vec::new();
        for (rel, cur) in &cur_map {
            match base_map.get(*rel) {
                None => added.push(cur),
                Some(b) => {
                    let changed = if b.partial || cur.partial {
                        // 完整性弱化条目：size+mtime 都变才算改（sha 缺席不猜）。
                        b.size != cur.size || b.mtime_ms != cur.mtime_ms
                    } else {
                        b.sha256 != cur.sha256
                    };
                    if changed {
                        modified.push(cur);
                    }
                }
            }
        }
        for rel in base_map.keys() {
            if !cur_map.contains_key(*rel) {
                removed.push((*rel).to_string());
            }
        }
        // 变化史落盘（逐条一行）。
        let mut lines = Vec::new();
        for e in &added {
            lines.push(json!({"ts_ms": ts, "run_id": run_id, "kind": mon_change_kind::ADDED, "rel": e.rel, "size": e.size}));
        }
        for e in &modified {
            lines.push(json!({"ts_ms": ts, "run_id": run_id, "kind": mon_change_kind::MODIFIED, "rel": e.rel, "size": e.size}));
        }
        for rel in &removed {
            lines.push(json!({"ts_ms": ts, "run_id": run_id, "kind": mon_change_kind::REMOVED, "rel": rel, "size": 0}));
        }
        if !lines.is_empty() {
            changes_append(&p, &lines)?;
        }
        // 语料面（增/改条目过规则集——白名单豁免 → 强信号/混淆 → 防守议题）。
        let mut issues_new = 0u64;
        let mut issues_updated = 0u64;
        let mut corpus_errors = 0u64;
        let rules = self.load_rules_defense()?;
        if !rules.compiled.is_empty() && (!added.is_empty() || !modified.is_empty()) {
            let scan_root_path = PathBuf::from(&root_norm);
            for e in added.iter().chain(modified.iter()) {
                let abs = scan_root_path.join(&e.rel);
                let Ok(bytes) = std::fs::read(&abs) else {
                    corpus_errors += 1;
                    continue;
                };
                if bytes.len() as u64 > MON_HASH_CAP_BYTES {
                    continue; // 越帽条目不进语料（与基线 partial 口径一致）
                }
                let md5 = crate::model::md5_hex(&bytes);
                let content = String::from_utf8_lossy(&bytes).into_owned();
                if rules.whitelist_hit(&e.rel, &md5, &content) {
                    continue;
                }
                let (hit_layer, rule) = if let Some(r) = rules.strong_hit(&e.rel, &md5, &content) {
                    (layer::STRONG, r)
                } else if let Some(r) = rules.obfuscation_hit(&e.rel, &md5, &content) {
                    (layer::OBFUSCATION, r)
                } else {
                    continue;
                };
                let outcome = {
                    let mut store = self.issues.lock();
                    store.upsert_defense(
                        issue_source::MONITOR,
                        &rule.rule.id,
                        hit_layer,
                        &e.rel,
                        &md5,
                        &run_id,
                    )
                };
                match outcome {
                    Ok(UpsertOutcome::Created(_)) => issues_new += 1,
                    Ok(UpsertOutcome::Updated { .. }) => issues_updated += 1,
                    Err(_) => corpus_errors += 1,
                }
            }
        }
        let report = json!({
            "run_id": run_id,
            "root": root_norm,
            "ts_ms": ts,
            "baseline_taken_ms": baseline.taken_ms,
            "added": added.iter().map(|e| json!({"rel": e.rel, "size": e.size})).collect::<Vec<_>>(),
            "modified": modified.iter().map(|e| json!({"rel": e.rel, "size": e.size})).collect::<Vec<_>>(),
            "removed": removed,
            "counts": {"added": added.len(), "modified": modified.len(), "removed": removed.len()},
            "corpus": {"issues_new": issues_new, "issues_updated": issues_updated, "errors": corpus_errors, "rules": rules.compiled.len()},
            "skipped": skipped,
        });
        // 事件：手动恒发；巡逻仅在检出变化时发（空周期噪音闸）。
        let has_changes = !added.is_empty() || !modified.is_empty() || !removed.is_empty();
        if !quiet || has_changes {
            self.key_event(
                event_type::DEF_MON_CHANGES,
                None,
                json!({
                    "run_id": run_id,
                    "root": root_norm,
                    "quiet": quiet,
                    "counts": report["counts"],
                    "issues_new": issues_new,
                    "issues_updated": issues_updated,
                }),
            );
        }
        Ok(report)
    }

    /// 防守翼规则集装载（face=defense——defense/web.json 专用规则与
    /// common/profile 规则合并；四源缺席 = 空集诚实跳过语料面）。
    fn load_rules_defense(&self) -> Result<crate::rules::MergedRules, String> {
        let cfg_dir = self.require_config_dir()?;
        let profile = ProfileRegistry::new(cfg_dir).resolve(None)?;
        self.load_rules(
            &profile.profile_id,
            face::DEFENSE,
            crate::model::direction::WEB,
        )
    }

    /// 监控状态投影（mon_status）。
    pub fn mon_status(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let baseline = self.mon_baseline_load().ok().map(|b| {
            json!({
                "root": b.root,
                "taken_ms": b.taken_ms,
                "entries": b.entries.len(),
                "partial": b.entries.iter().filter(|e| e.partial).count(),
                "skipped": b.skipped.len(),
            })
        });
        let watch: Option<MonWatchState> = std::fs::read_to_string(p.defense_watch_file())
            .ok()
            .and_then(|r| parse_json(&r).ok());
        let (changes, bad) = changes_read(&p);
        let last = self.defmon_last.lock().clone();
        Ok(json!({
            "baseline": baseline,
            "watch": watch,
            "changes_lines": changes.len(),
            "changes_bad_lines": bad,
            "last_cycle": last,
            "caps": {
                "hash_bytes": MON_HASH_CAP_BYTES,
                "max_files": MON_MAX_FILES,
                "max_depth": MON_MAX_DEPTH,
                "changes_rotate_lines": CHANGES_ROTATE_LINES,
            },
        }))
    }

    /// 自动巡逻启停（mon_watch）：watch.json 是唯一欲态真相源——线程常驻
    /// 轮询本文件（payload_server 先例），启停/间隔改动即时生效、重启恢复。
    pub fn mon_watch(
        &self,
        enabled: bool,
        interval_secs: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        // 间隔：显式给定必须落在档内；缺席 = 沿用现有欲态或缺省 60s。
        let prev: Option<MonWatchState> = std::fs::read_to_string(p.defense_watch_file())
            .ok()
            .and_then(|r| parse_json(&r).ok());
        let interval = match interval_secs {
            Some(s) => {
                if !(WATCH_INTERVAL_MIN_SECS..=WATCH_INTERVAL_MAX_SECS).contains(&s) {
                    return Err(format!(
                        "interval_secs 越档（{WATCH_INTERVAL_MIN_SECS}..={WATCH_INTERVAL_MAX_SECS}）: {s}"
                    ));
                }
                s
            }
            None => prev
                .as_ref()
                .map(|s| s.interval_secs)
                .unwrap_or(WATCH_INTERVAL_DEFAULT_SECS),
        };
        let state = MonWatchState {
            enabled,
            interval_secs: interval,
            updated_ms: now_ms(),
        };
        write_json_pretty(&p.defense_watch_file(), &state)?;
        // 缓存失效 + 启用时立即重臂（下个 tick 即巡逻——装载即重臂语义）。
        *self.defmon_state_cache.lock() = None;
        if enabled {
            *self.defmon_due.lock() = 0;
        }
        Ok(json!({
            "watch": state,
            "note": if enabled {
                "巡逻已启用（线程常驻读欲态；estop 冻结周期跳过）"
            } else {
                "巡逻已停（watch.json enabled=false）"
            },
        }))
    }

    /// 变化史清单（mon_changes）：rotated+current 按时序拼接，offset/limit
    /// 窗口（新在后——末尾即最新）。
    pub fn mon_changes(&self, limit: u64, offset: u64) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let (all, bad) = changes_read(&p);
        let total = all.len() as u64;
        let start = (offset as usize).min(all.len());
        let win: Vec<serde_json::Value> = all[start..]
            .iter()
            .take(limit.clamp(1, 500) as usize)
            .cloned()
            .collect();
        Ok(json!({
            "total": total,
            "bad_lines": bad,
            "offset": offset,
            "returned": win.len(),
            "items": win,
        }))
    }

    // ---- 备份恢复 ----

    /// 备份落库（bk_take）：条目 = 显式 paths 或基线全量；版本 = 备份时刻
    /// 毫秒；越帽/不可读跳过注记；轮转按 policy.keep。
    pub fn bk_take(
        &self,
        root: Option<&str>,
        paths: Option<Vec<String>>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let baseline = self.mon_baseline_load()?;
        let root_norm = self.mon_root(root)?;
        let rels: Vec<String> = match paths {
            Some(list) => {
                let mut out = Vec::new();
                for r in list {
                    out.push(safe_rel(&r)?);
                }
                out.sort();
                out.dedup();
                out
            }
            None => {
                if root_norm != baseline.root {
                    return Err(
                        "显式根与基线根不一致且未给 paths——备份清单必须显式给出（或省略 root 走基线根）"
                            .to_string(),
                    );
                }
                baseline.entries.iter().map(|e| e.rel.clone()).collect()
            }
        };
        let policy = Self::bk_policy_load(&p);
        let v = now_ms();
        let root_path = PathBuf::from(&root_norm);
        let mut taken: Vec<serde_json::Value> = Vec::new();
        let mut skipped: Vec<serde_json::Value> = Vec::new();
        let mut rotated_total = 0usize;
        for rel in &rels {
            let abs = root_path.join(rel);
            match std::fs::read(&abs) {
                Ok(bytes) => {
                    if bytes.is_empty() {
                        skipped.push(
                            json!({"rel": rel, "reason": "空文件（备份无意义——恢复源缺席）"}),
                        );
                        continue;
                    }
                    if bytes.len() as u64 > BACKUP_FILE_CAP_BYTES {
                        skipped.push(json!({"rel": rel, "reason": format!("越备份帽（>{BACKUP_FILE_CAP_BYTES} 字节）")}));
                        continue;
                    }
                    match Self::bk_store_one(&p, rel, &bytes, policy.keep, v) {
                        Ok((_, rotated)) => {
                            rotated_total += rotated;
                            taken.push(json!({"rel": rel, "v": v, "size": bytes.len()}));
                        }
                        Err(e) => skipped.push(json!({"rel": rel, "reason": e})),
                    }
                }
                Err(e) => skipped.push(json!({"rel": rel, "reason": format!("读取失败: {e}")})),
            }
        }
        self.key_event(
            event_type::DEF_BK_TAKE,
            None,
            json!({
                "root": root_norm,
                "v": v,
                "taken": taken.len(),
                "skipped": skipped.len(),
                "rotated": rotated_total,
            }),
        );
        Ok(json!({
            "root": root_norm,
            "v": v,
            "taken": taken,
            "taken_count": taken.len(),
            "skipped": skipped,
            "rotated": rotated_total,
            "policy_keep": policy.keep,
        }))
    }

    /// 备份清单（bk_list）：条目 = meta.json 驱动（损坏条目注记不吞）。
    pub fn bk_list(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let policy = Self::bk_policy_load(&p);
        let dir = p.defense_backups_dir();
        let mut items: Vec<serde_json::Value> = Vec::new();
        let mut corrupt = 0usize;
        if dir.is_dir() {
            let mut names: Vec<String> = std::fs::read_dir(&dir)
                .map_err(|e| format!("备份库读取失败: {e}"))?
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            for h in names {
                let entry_dir = dir.join(&h);
                let meta_path = entry_dir.join("meta.json");
                match std::fs::read_to_string(&meta_path)
                    .ok()
                    .and_then(|r| parse_json::<BackupMeta>(&r).ok())
                {
                    Some(meta) => {
                        let latest = meta.versions.last().cloned();
                        items.push(json!({
                            "hash": h,
                            "rel": meta.rel,
                            "versions": meta.versions,
                            "latest": latest,
                        }));
                    }
                    None => corrupt += 1,
                }
            }
        }
        Ok(json!({
            "policy": policy,
            "total": items.len(),
            "corrupt_entries": corrupt,
            "items": items,
        }))
    }

    /// 恢复写回（bk_restore）：按条目 rel 取备份版本（缺省最新）写回监控
    /// 树——父目录重建 + fs_retry 韧性包装；版本文件缺席诚实跳过。
    pub fn bk_restore(
        &self,
        paths: Vec<String>,
        version: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let baseline = self.mon_baseline_load()?;
        let mut rels = Vec::new();
        for r in &paths {
            rels.push(safe_rel(r)?);
        }
        let root_path = PathBuf::from(&baseline.root);
        let mut restored: Vec<serde_json::Value> = Vec::new();
        let mut skipped: Vec<serde_json::Value> = Vec::new();
        for rel in &rels {
            let dir = Self::bk_entry_dir(&p, rel);
            let Ok(raw) = std::fs::read_to_string(dir.join("meta.json")) else {
                skipped.push(json!({"rel": rel, "reason": "无备份条目"}));
                continue;
            };
            let meta: BackupMeta = match parse_json(&raw) {
                Ok(m) => m,
                Err(e) => {
                    skipped.push(json!({"rel": rel, "reason": format!("meta 损坏: {e}")}));
                    continue;
                }
            };
            let pick = match version {
                Some(v) => meta.versions.iter().find(|x| x.v == v).cloned(),
                None => meta.versions.last().cloned(),
            };
            let Some(ver) = pick else {
                skipped.push(json!({
                    "rel": rel,
                    "reason": match version {
                        Some(v) => format!("版本 {v} 不在册（在册: {}）", meta.versions.iter().map(|x| x.v.to_string()).collect::<Vec<_>>().join(",")),
                        None => "条目无版本".to_string(),
                    }
                }));
                continue;
            };
            let src = dir.join(ver.v.to_string());
            let bytes = match std::fs::read(&src) {
                Ok(b) => b,
                Err(e) => {
                    skipped.push(json!({"rel": rel, "reason": format!("版本文件读取失败: {e}")}));
                    continue;
                }
            };
            let dst = root_path.join(rel);
            if let Some(parent) = dst.parent() {
                let create = || std::fs::create_dir_all(parent);
                if let Err(e) = super::fs_retry(create) {
                    skipped.push(json!({"rel": rel, "reason": format!("父目录重建失败: {e}")}));
                    continue;
                }
            }
            let write = || std::fs::write(&dst, &bytes);
            if let Err(e) = super::fs_retry(write) {
                skipped.push(json!({"rel": rel, "reason": format!("写回失败: {e}")}));
                continue;
            }
            restored.push(json!({"rel": rel, "v": ver.v, "size": bytes.len()}));
        }
        self.key_event(
            event_type::DEF_BK_RESTORE,
            None,
            json!({
                "root": baseline.root,
                "restored": restored.len(),
                "skipped": skipped.len(),
                "version": version,
            }),
        );
        Ok(json!({
            "root": baseline.root,
            "restored": restored,
            "restored_count": restored.len(),
            "skipped": skipped,
        }))
    }

    /// 轮转策略读取/设置（bk_policy）：keep 缺席 = 只读；给定 1..=50 落盘。
    pub fn bk_policy(&self, keep: Option<u32>) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let mut policy = Self::bk_policy_load(&p);
        if let Some(k) = keep {
            if !(1..=50).contains(&k) {
                return Err(format!("keep 越档（1..=50）: {k}"));
            }
            policy.keep = k;
            policy.updated_ms = now_ms();
            write_json_pretty(&p.defense_backup_policy_file(), &policy)?;
        }
        Ok(json!({
            "policy": policy,
            "note": if keep.is_some() { "策略已落盘（对后续 bk_take 生效——存量版本不回溯收缩）" } else { "当前策略" },
        }))
    }

    // ---- 巡逻线程 tick ----

    /// 巡逻周期（gouchen-defmon 线程体）：读 watch.json 欲态（mtime 缓存）
    /// → enabled 且到期且非急停才跑 quiet 扫描。欲态缺席/停用/estop 都
    /// 是静默跳过（诚实边界：mon_status.last_cycle 可见最近周期投影）。
    pub fn defmon_tick(self: &Arc<Self>) {
        let Ok(p) = self.require_data_dir() else {
            return;
        };
        let wf = p.defense_watch_file();
        let mtime = std::fs::metadata(&wf).and_then(|m| m.modified()).ok();
        let state = {
            let mut cache = self.defmon_state_cache.lock();
            match (mtime, cache.as_ref()) {
                (Some(mt), Some((cmt, s))) if mt == *cmt => s.clone(),
                _ => {
                    let loaded = std::fs::read_to_string(&wf)
                        .ok()
                        .and_then(|r| parse_json::<MonWatchState>(&r).ok());
                    match (loaded, mtime) {
                        (Some(s), Some(mt)) => {
                            *cache = Some((mt, s.clone()));
                            s
                        }
                        _ => {
                            *cache = None;
                            MonWatchState {
                                enabled: false,
                                interval_secs: WATCH_INTERVAL_DEFAULT_SECS,
                                updated_ms: 0,
                            }
                        }
                    }
                }
            }
        };
        if !state.enabled || self.estop.load(Ordering::SeqCst) {
            return;
        }
        let now = now_ms();
        let due = *self.defmon_due.lock();
        if now < due {
            return;
        }
        // 先重臂再跑（扫描异常不至于让到期判断卡死——下周期照常）。
        *self.defmon_due.lock() = now.saturating_add(state.interval_secs.saturating_mul(1000));
        let report = match self.mon_scan_inner(None, true) {
            Ok(v) => v,
            Err(e) => json!({"error": e, "ts_ms": now}),
        };
        *self.defmon_last.lock() = Some(report);
    }

    // ---- 日志监听件（批次四 B）----

    /// 日志监听启停/配置（log_listen）：logtail.json 欲态真相源——线程
    /// 常驻轮询，重启恢复。启用必须带 paths（tail 路径表）；停用清偏移
    /// （再启用 = tail-only 新起点，不回放停用窗口）。
    pub fn log_listen(
        &self,
        enabled: bool,
        paths: Option<Vec<String>>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let prev: Option<LogTailState> = std::fs::read_to_string(p.defense_logtail_file())
            .ok()
            .and_then(|r| parse_json(&r).ok());
        let merged = match paths {
            Some(v) => v
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .collect::<Vec<_>>(),
            None => prev.map(|s| s.paths).unwrap_or_default(),
        };
        if enabled && merged.is_empty() {
            return Err("启用日志监听必须给 paths（tail 绝对路径表）".to_string());
        }
        let state = LogTailState {
            enabled,
            paths: merged,
            updated_ms: now_ms(),
        };
        write_json_pretty(&p.defense_logtail_file(), &state)?;
        *self.logtail_state_cache.lock() = None;
        if !enabled {
            self.logtail_offsets.lock().clear();
        }
        Ok(json!({
            "logtail": state,
            "note": if enabled {
                "日志监听已启用（tail-only：首见路径从当前末尾起步，历史不回放）"
            } else {
                "日志监听已停（logtail.json enabled=false）"
            },
        }))
    }

    /// 日志收割周期（gouchen-logtail 线程体）：欲态缺席/停用/estop 静默
    /// 跳过；逐路径 tail-only 增量——半行不消费直到换行到齐，文件变短 =
    /// 轮转/重置 → 从新末尾续起；完整行落行史 + 规则命中落语料议题
    /// （source=log）。
    pub fn logtail_tick(self: &Arc<Self>) {
        let Ok(p) = self.require_data_dir() else {
            return;
        };
        let wf = p.defense_logtail_file();
        let mtime = std::fs::metadata(&wf).and_then(|m| m.modified()).ok();
        let state = {
            let mut cache = self.logtail_state_cache.lock();
            match (mtime, cache.as_ref()) {
                (Some(mt), Some((cmt, s))) if mt == *cmt => s.clone(),
                _ => {
                    let loaded = std::fs::read_to_string(&wf)
                        .ok()
                        .and_then(|r| parse_json::<LogTailState>(&r).ok());
                    match (loaded, mtime) {
                        (Some(s), Some(mt)) => {
                            *cache = Some((mt, s.clone()));
                            s
                        }
                        _ => {
                            *cache = None;
                            LogTailState {
                                enabled: false,
                                paths: Vec::new(),
                                updated_ms: 0,
                            }
                        }
                    }
                }
            }
        };
        if !state.enabled || self.estop.load(Ordering::SeqCst) {
            return;
        }
        if state.paths.is_empty() {
            return;
        }
        // 规则面（缺席 = 语料臂本周期跳过——行史照常落）。
        let rules = self.load_rules_defense().ok();
        use std::io::{Read as _, Seek as _, SeekFrom};
        let mut rows = Vec::new();
        let mut hits = 0u64;
        let ts = now_ms();
        {
            let mut offsets = self.logtail_offsets.lock();
            for path in &state.paths {
                let path = path.trim();
                if path.is_empty() {
                    continue;
                }
                let len = match std::fs::metadata(path) {
                    Ok(m) => m.len(),
                    Err(_) => {
                        // 文件消失：偏移作废（重新出现 = tail-only 新起点）。
                        offsets.remove(path);
                        continue;
                    }
                };
                let start = match offsets.get(path).copied() {
                    None => {
                        // 首见：tail-only 起步（历史不回放）。
                        offsets.insert(path.to_string(), len);
                        continue;
                    }
                    Some(o) if len < o => {
                        // 轮转/重置：文件变短 → 从新末尾续起（tail-only）。
                        offsets.insert(path.to_string(), len);
                        continue;
                    }
                    Some(o) => o,
                };
                if len <= start {
                    continue;
                }
                let Ok(mut f) = std::fs::File::open(path) else {
                    continue;
                };
                if f.seek(SeekFrom::Start(start)).is_err() {
                    continue;
                }
                let mut buf = Vec::new();
                if f.read_to_end(&mut buf).is_err() {
                    continue;
                }
                // 半行纪律：只消费到最后一个 \n（含），余量留待下轮。
                let Some(pos) = buf.iter().rposition(|&b| b == b'\n') else {
                    continue;
                };
                let complete = &buf[..=pos];
                offsets.insert(path.to_string(), start + pos as u64 + 1);
                for raw in complete.split(|&b| b == b'\n') {
                    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
                    if raw.is_empty() {
                        continue;
                    }
                    let text = String::from_utf8_lossy(raw);
                    let text: String = text.chars().take(LOG_LINE_CHARS_CAP).collect();
                    let md5 = crate::model::md5_hex(raw);
                    let mut rule_id: Option<String> = None;
                    let mut lay: Option<String> = None;
                    if let Some(rules) = rules
                        .as_ref()
                        .filter(|r| !r.whitelist_hit(path, &md5, &text))
                    {
                        let hit = rules
                            .strong_hit(path, &md5, &text)
                            .map(|r| (layer::STRONG, r))
                            .or_else(|| {
                                rules
                                    .obfuscation_hit(path, &md5, &text)
                                    .map(|r| (layer::OBFUSCATION, r))
                            });
                        if let Some((l, r)) = hit {
                            rule_id = Some(r.rule.id.clone());
                            lay = Some(l.to_string());
                            let outcome = {
                                let mut store = self.issues.lock();
                                store.upsert_defense(
                                    issue_source::LOG,
                                    &r.rule.id,
                                    l,
                                    path,
                                    &md5,
                                    "logtail",
                                )
                            };
                            if outcome.is_ok() {
                                hits += 1;
                            }
                        }
                    }
                    // 得分物外流臂（独立于规则命中——外流不撞白名单闸）。
                    let exfil_flag = self.exfil_check_content("logtail", path, &text);
                    rows.push(json!({
                        "ts_ms": ts,
                        "path": path,
                        "line": text,
                        "rule_id": rule_id,
                        "layer": lay,
                        "exfil": exfil_flag,
                    }));
                }
            }
        }
        if !rows.is_empty() {
            let _ = append_rotated(
                &p.defense_log_events_file(),
                &p.defense_log_events_rotated_file(),
                &rows,
                LISTEN_ROTATE_LINES,
            );
            self.logtail_rows
                .fetch_add(rows.len() as u64, Ordering::SeqCst);
        }
        if hits > 0 {
            self.key_event(
                event_type::DEF_LOG_HIT,
                None,
                json!({"hits": hits, "rows": rows.len(), "ts_ms": ts}),
            );
        }
    }

    /// 日志收割行清单（log_events）：rotated+current 时序拼接 + 分页窗口
    /// （新在后）。
    pub fn log_events(&self, limit: u64, offset: u64) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let (all, bad) = read_rotated(
            &p.defense_log_events_file(),
            &p.defense_log_events_rotated_file(),
        );
        let total = all.len() as u64;
        let start = (offset as usize).min(all.len());
        let win: Vec<serde_json::Value> = all[start..]
            .iter()
            .take(limit.clamp(1, 500) as usize)
            .cloned()
            .collect();
        Ok(json!({
            "total": total,
            "bad_lines": bad,
            "offset": offset,
            "returned": win.len(),
            "items": win,
        }))
    }

    // ---- 流量 tap（批次四 B——本机 TCP 转发，非内核抓包）----

    /// tap 启停/配置（tap_listen）：tap.json 欲态真相源——线程常驻轮询，
    /// 重启恢复；estop 停听（监听摘除）。启用必须能凑齐 listen_port +
    /// upstream（缺席沿用现有欲态）；bind 缺省回环（对外可见显式给
    /// 0.0.0.0——诚实声明）。启停都摘现有监听（参数变更下周期重绑）。
    pub fn tap_listen(
        &self,
        enabled: bool,
        bind: Option<&str>,
        listen_port: Option<u16>,
        upstream: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let prev: Option<TapState> = std::fs::read_to_string(p.defense_tap_state_file())
            .ok()
            .and_then(|r| parse_json(&r).ok());
        let bind_v = bind
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| prev.as_ref().map(|s| s.bind.clone()))
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let port = match listen_port {
            Some(v) => v,
            None => prev
                .as_ref()
                .map(|s| s.listen_port)
                .ok_or("缺少必填参数: listen_port")?,
        };
        let upstream_v = match upstream.map(str::trim).filter(|s| !s.is_empty()) {
            Some(v) => v.to_string(),
            None => prev
                .as_ref()
                .map(|s| s.upstream.clone())
                .ok_or("缺少必填参数: upstream（host:port 转发目标）")?,
        };
        // upstream 形态闸：host:port（port 1..=65535）——启用时硬校验。
        if enabled {
            let (host, port_s) = upstream_v
                .rsplit_once(':')
                .ok_or("upstream 必须是 host:port 形态")?;
            let host = host.trim_start_matches('[').trim_end_matches(']');
            if host.is_empty() {
                return Err("upstream host 为空".to_string());
            }
            let up_port: u16 = port_s
                .parse()
                .map_err(|_| format!("upstream 端口非法: {port_s}"))?;
            if up_port == 0 {
                return Err("upstream 端口不能为 0".to_string());
            }
        }
        let state = TapState {
            enabled,
            bind: bind_v,
            listen_port: port,
            upstream: upstream_v,
            updated_ms: now_ms(),
        };
        write_json_pretty(&p.defense_tap_state_file(), &state)?;
        *self.tap_state_cache.lock() = None;
        // 摘现有监听：停用/换参都让下周期重绑（端口/绑定生效）。
        *self.tap_listener.lock() = None;
        Ok(json!({
            "tap": state,
            "note": if enabled {
                "tap 已启用（本机 TCP 转发——非内核抓包；estop 停听）"
            } else {
                "tap 已停（tap.json enabled=false，监听已摘）"
            },
        }))
    }

    /// tap 周期（gouchen-tap 线程体）：欲态缺席/停用/estop → 摘监听
    /// （estop 停听纪律——端口释放）；启用且未绑 → 绑定（非阻塞 accept）；
    /// 每 tick 受理 ≤16 连接，各起泵线程转发。
    pub fn tap_tick(self: &Arc<Self>) {
        let Ok(p) = self.require_data_dir() else {
            return;
        };
        let sf = p.defense_tap_state_file();
        let mtime = std::fs::metadata(&sf).and_then(|m| m.modified()).ok();
        let state = {
            let mut cache = self.tap_state_cache.lock();
            match (mtime, cache.as_ref()) {
                (Some(mt), Some((cmt, s))) if mt == *cmt => s.clone(),
                _ => {
                    let loaded = std::fs::read_to_string(&sf)
                        .ok()
                        .and_then(|r| parse_json::<TapState>(&r).ok());
                    match (loaded, mtime) {
                        (Some(s), Some(mt)) => {
                            *cache = Some((mt, s.clone()));
                            s
                        }
                        _ => {
                            *cache = None;
                            TapState {
                                enabled: false,
                                bind: String::new(),
                                listen_port: 0,
                                upstream: String::new(),
                                updated_ms: 0,
                            }
                        }
                    }
                }
            }
        };
        if !state.enabled || self.estop.load(Ordering::SeqCst) {
            // 停用/急停：摘监听（端口释放——estop 停听纪律）。
            *self.tap_listener.lock() = None;
            return;
        }
        let mut guard = self.tap_listener.lock();
        if guard.is_none() {
            match std::net::TcpListener::bind((state.bind.as_str(), state.listen_port)) {
                Ok(l) => {
                    let _ = l.set_nonblocking(true);
                    *guard = Some(l);
                }
                Err(_) => {
                    // 绑定失败（端口占用等）：本轮放弃，下周期再试。
                    return;
                }
            }
        }
        let Some(listener) = guard.as_ref() else {
            return;
        };
        for _ in 0..TAP_ACCEPTS_PER_TICK {
            match listener.accept() {
                Ok((stream, peer)) => {
                    self.tap_conns.fetch_add(1, Ordering::SeqCst);
                    let engine = Arc::clone(self);
                    let up = state.upstream.clone();
                    // 泵线程起不来 = 闭包连 stream 一起丢弃（连接直接关
                    // ——诚实降级不挂 accept 线程）。
                    let _ = std::thread::Builder::new()
                        .name("gouchen-tapconn".to_string())
                        .spawn(move || Self::tap_pump_conn(engine, up, peer, stream));
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    // listener 坏（句柄失效等）：摘掉下周期重绑。
                    *guard = None;
                    break;
                }
            }
        }
    }

    /// 单连接双泵转发（client ↔ upstream）：上行泵捕首个请求头旁路记录
    /// 摘要 + 规则命中落语料（source=tap）；任一端断开/超时即拆链。
    fn tap_pump_conn(
        engine: Arc<Engine>,
        upstream: String,
        peer: std::net::SocketAddr,
        client: std::net::TcpStream,
    ) {
        use std::io::{Read as _, Write as _};
        let _ =
            client.set_read_timeout(Some(std::time::Duration::from_secs(TAP_CONN_TIMEOUT_SECS)));
        let _ =
            client.set_write_timeout(Some(std::time::Duration::from_secs(TAP_CONN_TIMEOUT_SECS)));
        let Ok(mut up_stream) = std::net::TcpStream::connect(upstream.as_str()) else {
            return;
        };
        let _ =
            up_stream.set_read_timeout(Some(std::time::Duration::from_secs(TAP_CONN_TIMEOUT_SECS)));
        let _ = up_stream
            .set_write_timeout(Some(std::time::Duration::from_secs(TAP_CONN_TIMEOUT_SECS)));
        // 上行泵（独立线程）：client → upstream，捕首个请求头。
        let Ok(mut client_w) = client.try_clone() else {
            return;
        };
        let Ok(mut up_w) = up_stream.try_clone() else {
            return;
        };
        let engine_up = Arc::clone(&engine);
        let pump_up = std::thread::Builder::new()
            .name("gouchen-tapup".to_string())
            .spawn(move || {
                let mut head: Vec<u8> = Vec::new();
                let mut buf = [0u8; 8192];
                let mut captured = false;
                loop {
                    match client_w.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if !captured && head.len() < TAP_HEAD_CAPTURE_BYTES {
                                let take = n.min(TAP_HEAD_CAPTURE_BYTES - head.len());
                                head.extend_from_slice(&buf[..take]);
                                if head.windows(4).any(|w| w == b"\r\n\r\n")
                                    || head.len() >= TAP_HEAD_CAPTURE_BYTES
                                {
                                    captured = true;
                                    engine_up.tap_record_head(&head, peer);
                                }
                            }
                            if up_w.write_all(&buf[..n]).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let _ = up_w.shutdown(std::net::Shutdown::Write);
            });
        // 下行泵（当前线程）：upstream → client。
        let mut buf = [0u8; 8192];
        loop {
            match up_stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let mut c = &client;
                    if c.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = client.shutdown(std::net::Shutdown::Both);
        if let Ok(h) = pump_up {
            let _ = h.join();
        }
    }

    /// 上行首部摘要旁路记录：请求行（METHOD target HTTP/x）+ Host 头解析
    /// + 规则命中落语料议题（source=tap）+ 摘要行落 tapd 行史。
    fn tap_record_head(&self, head: &[u8], peer: std::net::SocketAddr) {
        let Ok(p) = self.require_data_dir() else {
            return;
        };
        let capped = &head[..head.len().min(TAP_HEAD_CAPTURE_BYTES)];
        let text = String::from_utf8_lossy(capped);
        let digest: String = text.chars().take(TAP_DIGEST_CHARS_CAP).collect();
        let md5 = crate::model::md5_hex(capped);
        let mut lines = digest.split("\r\n");
        let req_line = lines.next().unwrap_or("");
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap_or("").to_string();
        let target = parts.next().unwrap_or("").to_string();
        let host = lines
            .map(str::trim)
            .find(|l| l.len() >= 5 && l[..5].eq_ignore_ascii_case("host:"))
            .map(|l| l[5..].trim().to_string())
            .unwrap_or_default();
        let mut rule_id: Option<String> = None;
        let mut lay: Option<String> = None;
        if let Ok(rules) = self.load_rules_defense()
            && !rules.whitelist_hit("tap", &md5, &digest)
        {
            let hit = rules
                .strong_hit("tap", &md5, &digest)
                .map(|r| (layer::STRONG, r))
                .or_else(|| {
                    rules
                        .obfuscation_hit("tap", &md5, &digest)
                        .map(|r| (layer::OBFUSCATION, r))
                });
            if let Some((l, r)) = hit {
                rule_id = Some(r.rule.id.clone());
                lay = Some(l.to_string());
                let _ = {
                    let mut store = self.issues.lock();
                    store.upsert_defense(issue_source::TAP, &r.rule.id, l, "tap", &md5, "tapd")
                };
            }
        }
        // 得分物外流臂（摘要文本整体过形态——独立于规则命中）。
        let exfil_flag = self.exfil_check_content("tap", "tap", &digest);
        let row = json!({
            "ts_ms": now_ms(),
            "peer": peer.to_string(),
            "method": method,
            "target": target,
            "host": host,
            "rule_id": rule_id,
            "layer": lay,
            "exfil": exfil_flag,
        });
        let _ = append_rotated(
            &p.defense_tap_events_file(),
            &p.defense_tap_events_rotated_file(),
            &[row],
            LISTEN_ROTATE_LINES,
        );
        self.tap_digests.fetch_add(1, Ordering::SeqCst);
        if rule_id.is_some() || exfil_flag {
            self.key_event(
                event_type::DEF_TAP_HIT,
                None,
                json!({
                    "peer": peer.to_string(),
                    "method": method,
                    "target": target,
                    "rule_id": rule_id,
                    "exfil": exfil_flag,
                    "ts_ms": now_ms(),
                }),
            );
        }
    }

    /// 流量摘要行清单（tap_events）：rotated+current 时序拼接 + 分页窗口
    /// （新在后）。
    pub fn tap_events(&self, limit: u64, offset: u64) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let (all, bad) = read_rotated(
            &p.defense_tap_events_file(),
            &p.defense_tap_events_rotated_file(),
        );
        let total = all.len() as u64;
        let start = (offset as usize).min(all.len());
        let win: Vec<serde_json::Value> = all[start..]
            .iter()
            .take(limit.clamp(1, 500) as usize)
            .cloned()
            .collect();
        Ok(json!({
            "total": total,
            "bad_lines": bad,
            "offset": offset,
            "returned": win.len(),
            "items": win,
        }))
    }

    /// 监听件统一状态投影（listen_status）：两欲态 + 实绑地址 + 计数 +
    /// estop 态 + 诚实边界注记（tap 非内核抓包；logtail tail-only）。
    pub fn listen_status(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let logtail: Option<LogTailState> = std::fs::read_to_string(p.defense_logtail_file())
            .ok()
            .and_then(|r| parse_json(&r).ok());
        let tap: Option<TapState> = std::fs::read_to_string(p.defense_tap_state_file())
            .ok()
            .and_then(|r| parse_json(&r).ok());
        let (log_rows, log_bad) = read_rotated(
            &p.defense_log_events_file(),
            &p.defense_log_events_rotated_file(),
        );
        let (tap_rows, tap_bad) = read_rotated(
            &p.defense_tap_events_file(),
            &p.defense_tap_events_rotated_file(),
        );
        let bound = self
            .tap_listener
            .lock()
            .as_ref()
            .and_then(|l| l.local_addr().ok())
            .map(|a| a.to_string());
        Ok(json!({
            "logtail": {
                "state": logtail,
                "rows": log_rows.len(),
                "bad_lines": log_bad,
            },
            "tap": {
                "state": tap,
                "bound": bound,
                "connections": self.tap_conns.load(Ordering::SeqCst),
                "digests": self.tap_digests.load(Ordering::SeqCst),
                "rows": tap_rows.len(),
                "bad_lines": tap_bad,
            },
            "estop": self.estop.load(Ordering::SeqCst),
            "note": "tap = 本机 TCP 转发（非内核抓包——镜像口不做）；日志件 = tail-only（历史不回放）",
        }))
    }

    // -----------------------------------------------------------------------
    // 批次 C：得分物外流告警（D9）+ 防守研判视图 + 跨面升格（engine.rs 接线）
    // -----------------------------------------------------------------------

    /// 外流告警欲态装载（mtime 缓存——logtail/tap 同族纪律）。
    fn exfil_state_load(&self, p: &StorePaths) -> ExfilState {
        let wf = p.defense_exfil_file();
        let mtime = std::fs::metadata(&wf).and_then(|m| m.modified()).ok();
        let mut cache = self.exfil_state_cache.lock();
        if let (Some(mt), Some((cmt, s))) = (mtime.as_ref(), cache.as_ref())
            && mt == cmt
        {
            return s.clone();
        }
        let loaded = std::fs::read_to_string(&wf)
            .ok()
            .and_then(|r| parse_json::<ExfilState>(&r).ok());
        match (loaded, mtime) {
            (Some(s), Some(mt)) => {
                *cache = Some((mt, s.clone()));
                s
            }
            _ => {
                *cache = None;
                ExfilState {
                    enabled: false,
                    pattern: None,
                    updated_ms: 0,
                }
            }
        }
    }

    /// 外流形态编译（state 优先，缺省通用 flag 形）。Err = 形态不可编译
    /// （盘上欲态是写入前校验过的——Err 只可能来自手改文件，调用臂诚实
    /// 跳过不 panic）。
    fn exfil_compiled(state: &ExfilState) -> Result<regex::Regex, String> {
        let pat = state.pattern.as_deref().unwrap_or(EXFIL_DEFAULT_PATTERN);
        regex::Regex::new(pat).map_err(|e| format!("外流形态正则不可编译: {e}"))
    }

    /// 外流告警启停（exfil_watch）：启用时 pattern 必须可编译（给了才校验，
    /// 缺省 = 通用 flag 形——缺省形编译失败属编程错误，不该走到）；停用
    /// 清缓存。欲态落 defense/exfil.json。
    pub fn exfil_watch(
        &self,
        enabled: bool,
        pattern: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let prev = self.exfil_state_load(&p);
        let merged = match pattern {
            Some(pt) => {
                let pt = pt.trim();
                if pt.is_empty() {
                    None
                } else {
                    Some(pt.to_string())
                }
            }
            None => prev.pattern.clone(),
        };
        if enabled {
            let st = ExfilState {
                enabled: true,
                pattern: merged.clone(),
                updated_ms: now_ms(),
            };
            let compiled = Self::exfil_compiled(&st)?;
            let bytes = serde_json::to_vec_pretty(&st).map_err(|e| e.to_string())?;
            write_bytes_retry(&p.defense_exfil_file(), &bytes)?;
            *self.exfil_state_cache.lock() = None;
            return Ok(json!({
                "ok": true,
                "enabled": true,
                "pattern": st.pattern,
                "effective_pattern": pat_of(&compiled),
                "note": "外流告警已启用（形态可配；同内容窗口去重）",
            }));
        }
        let st = ExfilState {
            enabled: false,
            pattern: merged,
            updated_ms: now_ms(),
        };
        let bytes = serde_json::to_vec_pretty(&st).map_err(|e| e.to_string())?;
        write_bytes_retry(&p.defense_exfil_file(), &bytes)?;
        *self.exfil_state_cache.lock() = None;
        Ok(json!({"ok": true, "enabled": false, "note": "外流告警已停用"}))
    }

    /// 外流形态检查（单条内容）：未启用/不命中 = 静默 false；命中过窗口去重
    /// （同内容 md5 在窗口内只报一次，跨臂共享去重表）→ 语料议题
    /// （source=exfil）+ 台账行 + key 事件。返回是否记了新命中。
    fn exfil_check_content(&self, arm: &str, path_label: &str, content: &str) -> bool {
        let Ok(p) = self.require_data_dir() else {
            return false;
        };
        let state = self.exfil_state_load(&p);
        if !state.enabled || self.estop.load(Ordering::SeqCst) {
            return false;
        }
        let Ok(compiled) = Self::exfil_compiled(&state) else {
            return false;
        };
        let Some(m) = compiled.find(content) else {
            return false;
        };
        let matched: String = m.as_str().chars().take(EXFIL_MATCHED_CHARS_CAP).collect();
        let key = crate::model::md5_hex(m.as_str().as_bytes());
        let now = now_ms();
        {
            let mut seen = self.exfil_seen.lock();
            if let Some(last) = seen.get(&key)
                && now.saturating_sub(*last) < EXFIL_DEDUP_WINDOW_MS
            {
                return false;
            }
            seen.insert(key.clone(), now);
        }
        let _ = {
            let mut store = self.issues.lock();
            store.upsert_defense(
                issue_source::EXFIL,
                "exfil-flag",
                layer::STRONG,
                path_label,
                &key,
                arm,
            )
        };
        self.exfil_hits.fetch_add(1, Ordering::SeqCst);
        let row = json!({
            "ts_ms": now,
            "arm": arm,
            "path": path_label,
            "matched": matched,
            "md5": key,
        });
        let _ = append_rotated(
            &p.defense_exfil_events_file(),
            &p.defense_exfil_events_rotated_file(),
            &[row],
            LISTEN_ROTATE_LINES,
        );
        self.key_event(
            event_type::DEF_EXFIL_HIT,
            None,
            json!({"arm": arm, "path": path_label, "md5": key, "ts_ms": now}),
        );
        true
    }

    /// 外流全量补扫（exfil_scan）：对本周期行史（logtail 行文本 + tapd
    /// 摘要三元组）过当前形态——watch 关着也能补扫；命中过同一张去重表
    /// （补扫不重复报窗口内已知内容）。
    pub fn exfil_scan(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let state = self.exfil_state_load(&p);
        let compiled = Self::exfil_compiled(&state)?;
        let (log_rows, _) = read_rotated(
            &p.defense_log_events_file(),
            &p.defense_log_events_rotated_file(),
        );
        let (tap_rows, _) = read_rotated(
            &p.defense_tap_events_file(),
            &p.defense_tap_events_rotated_file(),
        );
        let mut scanned = 0u64;
        let mut deduped = 0u64;
        let mut hits = 0u64;
        for r in log_rows.iter().chain(tap_rows.iter()) {
            let content = if r.get("line").is_some() {
                std::borrow::Cow::Borrowed(r.get("line").and_then(|v| v.as_str()).unwrap_or(""))
            } else {
                // tapd 行史无 line 字段——摘要四元组拼接扫。
                let method = r.get("method").and_then(|v| v.as_str()).unwrap_or("");
                let target = r.get("target").and_then(|v| v.as_str()).unwrap_or("");
                let host = r.get("host").and_then(|v| v.as_str()).unwrap_or("");
                let peer = r.get("peer").and_then(|v| v.as_str()).unwrap_or("");
                std::borrow::Cow::Owned(format!("{method} {target} {host} {peer}"))
            };
            scanned += 1;
            if compiled.is_match(&content) {
                if self.exfil_check_content("exfil-scan", "exfil-scan", &content) {
                    hits += 1;
                } else {
                    deduped += 1;
                }
            }
        }
        Ok(json!({
            "ok": true,
            "scanned": scanned,
            "hits": hits,
            "deduped": deduped,
            "pattern": state.pattern,
            "effective_pattern": pat_of(&compiled),
            "note": "补扫只看行史（历史行，不读原始文件）；命中与 watch 共享去重窗口",
        }))
    }

    /// 防守研判视图（dj_summary）：face=defense 议题按来源/状态/层级聚合 +
    /// 待处理清单 + 外流告警面 + 升格台账计数——面板与汇报单点。
    pub fn dj_summary(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let issues = {
            let store = self.issues.lock();
            store
                .all()
                .into_iter()
                .filter(|i| i.face == face::DEFENSE)
                .cloned()
                .collect::<Vec<_>>()
        };
        let mut src_total: std::collections::BTreeMap<String, u64> =
            std::collections::BTreeMap::new();
        let mut src_pending: std::collections::BTreeMap<String, u64> =
            std::collections::BTreeMap::new();
        let mut by_status: std::collections::BTreeMap<String, u64> =
            std::collections::BTreeMap::new();
        let mut by_layer: std::collections::BTreeMap<String, u64> =
            std::collections::BTreeMap::new();
        let mut pending: Vec<serde_json::Value> = Vec::new();
        for i in &issues {
            *src_total.entry(i.source.clone()).or_insert(0) += 1;
            if i.status == "pending" {
                *src_pending.entry(i.source.clone()).or_insert(0) += 1;
            }
            *by_status.entry(i.status.clone()).or_insert(0) += 1;
            *by_layer.entry(i.layer.clone()).or_insert(0) += 1;
            if i.status == "pending" && pending.len() < 50 {
                pending.push(json!({
                    "issue_id": i.issue_id,
                    "source": i.source,
                    "layer": i.layer,
                    "rule_id": i.rule_id,
                    "path": i.path,
                    "hit_count": i.hit_count,
                    "updated_ms": i.updated_ms,
                }));
            }
        }
        let by_source: serde_json::Value = src_total
            .iter()
            .map(|(k, t)| {
                (
                    k.clone(),
                    json!({"total": t, "pending": src_pending.get(k).copied().unwrap_or(0)}),
                )
            })
            .collect::<serde_json::Map<String, serde_json::Value>>()
            .into();
        let (exfil_rows, _) = read_rotated(
            &p.defense_exfil_events_file(),
            &p.defense_exfil_events_rotated_file(),
        );
        let (promote_rows, _) = read_rotated(
            &p.defense_promote_events_file(),
            &p.defense_promote_events_rotated_file(),
        );
        let exfil_state = self.exfil_state_load(&p);
        Ok(json!({
            "total": issues.len(),
            "by_source": by_source,
            "by_status": by_status,
            "by_layer": by_layer,
            "pending": pending,
            "exfil": {
                "state": exfil_state,
                "hits": self.exfil_hits.load(Ordering::SeqCst),
                "ledger_rows": exfil_rows.len(),
            },
            "promote_ledger_rows": promote_rows.len(),
            "estop": self.estop.load(Ordering::SeqCst),
        }))
    }

    // ---- 处置四（批次四 D——维护模式挂起/恢复 + 复现重推 + 清单投影）----

    /// 挂起清单装载（mtime 缓存——缺席 = 空清单，不炸调度 sweep）。
    fn suspends_load(&self, p: &StorePaths) -> SuspendLedger {
        let f = p.defense_suspends_file();
        let mtime = std::fs::metadata(&f).and_then(|m| m.modified()).ok();
        let mut cache = self.suspends_cache.lock();
        if let (Some(mt), Some((cmt, s))) = (mtime, cache.as_ref())
            && mt == *cmt
        {
            return s.clone();
        }
        let loaded = std::fs::read_to_string(&f)
            .ok()
            .and_then(|r| parse_json::<SuspendLedger>(&r).ok())
            .unwrap_or(SuspendLedger {
                rows: Vec::new(),
                updated_ms: 0,
            });
        if let Some(mt) = mtime {
            *cache = Some((mt, loaded.clone()));
        }
        loaded
    }

    /// 挂起清单落盘（缓存重置——强制下次读盘）。
    fn suspends_write(&self, p: &StorePaths, ledger: &SuspendLedger) -> Result<(), String> {
        write_json_pretty(&p.defense_suspends_file(), ledger)?;
        *self.suspends_cache.lock() = None;
        Ok(())
    }

    /// 议题挂起（disp_suspend）：目标文件改名隔离（原名 + `.gch_suspended`
    /// 后缀）+ 清单落盘（重启恢复）。`ttl_secs` > 0 = 到期自动恢复（调度
    /// sweep 扫描）；0/缺席 = 仅手动恢复。清单越帽在改名前诚实拒（不留
    /// 改了名却没入册的中间态）。
    pub fn disp_suspend(
        &self,
        paths: Vec<String>,
        ttl_secs: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let baseline = self.mon_baseline_load()?;
        let root_path = PathBuf::from(&baseline.root);
        let mut ledger = self.suspends_load(&p);
        let now = now_ms();
        let resume_at_ms = match ttl_secs {
            Some(t) if t > 0 => now + t.saturating_mul(1000),
            _ => 0,
        };
        let mut done = Vec::new();
        let mut skipped = Vec::new();
        for r in &paths {
            let rel = safe_rel(r)?;
            if ledger.rows.iter().any(|x| x.rel == rel) {
                skipped.push(json!({"rel": rel, "reason": "已在挂起清单（幂等跳过）"}));
                continue;
            }
            let orig = root_path.join(&rel);
            let sus = root_path.join(format!("{rel}{SUSPEND_SUFFIX}"));
            if !orig.exists() {
                skipped.push(json!({"rel": rel, "reason": "目标不存在"}));
                continue;
            }
            if sus.exists() {
                skipped.push(json!({"rel": rel, "reason": "挂起位已被占（疑似残留——先人工核对）"}));
                continue;
            }
            if ledger.rows.len() >= SUSPEND_MAX_ROWS {
                skipped.push(json!({
                    "rel": rel,
                    "reason": format!("清单越帽（>{}）——余量未处理，先 disp_resume 清理", SUSPEND_MAX_ROWS),
                }));
                break;
            }
            let mv = || std::fs::rename(&orig, &sus);
            if let Err(e) = super::fs_retry(mv) {
                skipped.push(json!({"rel": rel, "reason": format!("挂起改名失败: {e}")}));
                continue;
            }
            ledger.rows.push(SuspendRow {
                rel: rel.clone(),
                suspended_ms: now,
                resume_at_ms,
            });
            done.push(json!({"rel": rel, "resume_at_ms": resume_at_ms}));
        }
        ledger.updated_ms = now;
        self.suspends_write(&p, &ledger)?;
        if !done.is_empty() {
            self.key_event(
                event_type::DEF_SUSPEND,
                None,
                json!({"suspended": done.len(), "ttl_secs": ttl_secs, "resume_at_ms": resume_at_ms}),
            );
        }
        Ok(json!({
            "ok": true,
            "suspended": done,
            "skipped": skipped,
            "ledger_rows": ledger.rows.len(),
            "note": "维护模式：目标改名隔离（.gch_suspended 后缀）；ttl_secs>0 到期自动恢复，0/缺席 = 仅手动恢复",
        }))
    }

    /// 手动恢复（disp_resume）：挂起文件改回原名 + 清单行摘除。原路径已被
    /// 占用时诚实拒绝不覆盖（挂起记录保留待人工）；挂起文件缺席时清孤儿
    /// 行（文件已恢复而清单残留——诚实对账）。
    pub fn disp_resume(&self, paths: Vec<String>) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let baseline = self.mon_baseline_load()?;
        let root_path = PathBuf::from(&baseline.root);
        let mut ledger = self.suspends_load(&p);
        let mut done = Vec::new();
        let mut skipped = Vec::new();
        for r in &paths {
            let rel = safe_rel(r)?;
            let orig = root_path.join(&rel);
            let sus = root_path.join(format!("{rel}{SUSPEND_SUFFIX}"));
            if !sus.exists() {
                let had = ledger.rows.iter().any(|x| x.rel == rel);
                if had {
                    ledger.rows.retain(|x| x.rel != rel);
                }
                let reason = if orig.exists() {
                    "原路径已在（无需恢复）"
                } else {
                    "挂起文件缺席（已恢复或从未挂起）"
                };
                skipped.push(json!({"rel": rel, "reason": reason, "ledger_orphan_cleared": had}));
                continue;
            }
            if orig.exists() {
                skipped.push(json!({
                    "rel": rel,
                    "reason": "原路径已被占用——不覆盖，挂起记录保留待人工",
                }));
                continue;
            }
            let mv = || std::fs::rename(&sus, &orig);
            if let Err(e) = super::fs_retry(mv) {
                skipped.push(json!({"rel": rel, "reason": format!("恢复改名失败: {e}")}));
                continue;
            }
            ledger.rows.retain(|x| x.rel != rel);
            done.push(json!({"rel": rel}));
        }
        ledger.updated_ms = now_ms();
        self.suspends_write(&p, &ledger)?;
        if !done.is_empty() {
            self.key_event(
                event_type::DEF_RESUME,
                None,
                json!({"resumed": done.len(), "manual": true}),
            );
        }
        Ok(json!({
            "ok": true,
            "resumed": done,
            "skipped": skipped,
            "ledger_rows": ledger.rows.len(),
        }))
    }

    /// 复现重推（disp_repush）：按备份版本写回工作区——委托备份恢复
    /// `bk_restore` 单一路径（父目录重建 + fs_retry + 版本挑选），本方法
    /// 只追加复现重推语义标记与审计事件，不复制第二份写回实现。
    pub fn disp_repush(
        &self,
        paths: Vec<String>,
        version: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        let mut r = self.bk_restore(paths, version)?;
        let restored = r
            .get("restored_count")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        if let Some(obj) = r.as_object_mut() {
            obj.insert("repush".to_string(), json!(true));
            obj.insert(
                "note".to_string(),
                json!("复现重推：按备份版本写回工作区（委托备份恢复单一路径）"),
            );
        }
        self.key_event(
            event_type::DEF_REPUSH,
            None,
            json!({"restored": restored, "version": version}),
        );
        Ok(r)
    }

    /// 挂起清单投影（disp_list）：行清单 + 到期行计数 + estop 面。
    pub fn disp_list(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let ledger = self.suspends_load(&p);
        let now = now_ms();
        let due = ledger
            .rows
            .iter()
            .filter(|r| r.resume_at_ms != 0 && r.resume_at_ms <= now)
            .count();
        Ok(json!({
            "rows": ledger.rows,
            "ledger_rows": ledger.rows.len(),
            "due": due,
            "estop": self.estop.load(Ordering::SeqCst),
            "note": "挂起清单（维护模式）；到期行由调度 sweep 自动恢复（1s 节奏，estop 冻结）",
        }))
    }

    /// 到期自动恢复 sweep（gouchen-logtail 线程捎带——1s 节奏）：到期行
    /// 改回原名 + 摘除清单行；estop 冻结；原路径被占 = 行保留 + blocked
    /// 注记（恢复失败下次到期重试）。未接线/空清单静默跳过。
    pub fn disp_sweep(&self) -> serde_json::Value {
        let Ok(p) = self.require_data_dir() else {
            return json!({"skipped": "未接线"});
        };
        if self.estop.load(Ordering::SeqCst) {
            return json!({"skipped": "estop"});
        }
        let ledger = self.suspends_load(&p);
        if ledger.rows.is_empty() {
            return json!({"resumed": [], "blocked": []});
        }
        let baseline = match self.mon_baseline_load() {
            Ok(b) => b,
            Err(e) => return json!({"skipped": e}),
        };
        let root_path = PathBuf::from(&baseline.root);
        let now = now_ms();
        let mut resumed: Vec<serde_json::Value> = Vec::new();
        let mut blocked: Vec<serde_json::Value> = Vec::new();
        let mut rows = ledger.rows.clone();
        rows.retain(|row| {
            if row.resume_at_ms == 0 || row.resume_at_ms > now {
                return true;
            }
            let orig = root_path.join(&row.rel);
            let sus = root_path.join(format!("{}{SUSPEND_SUFFIX}", row.rel));
            if orig.exists() {
                blocked
                    .push(json!({"rel": row.rel, "reason": "原路径已被占用——保留挂起记录待人工"}));
                return true;
            }
            let mv = || std::fs::rename(&sus, &orig);
            match super::fs_retry(mv) {
                Ok(_) => {
                    resumed.push(json!({"rel": row.rel}));
                    false
                }
                Err(e) => {
                    blocked.push(json!({"rel": row.rel, "reason": format!("恢复改名失败: {e}")}));
                    true
                }
            }
        });
        if resumed.is_empty() && blocked.is_empty() {
            return json!({"resumed": [], "blocked": []});
        }
        // 只有摘了行（resumed 非空）才落盘——blocked-only 结果清单未变，
        // 不空写抬 updated_ms。
        if !resumed.is_empty() {
            let mut final_ledger = ledger.clone();
            final_ledger.rows = rows;
            final_ledger.updated_ms = now_ms();
            if self.suspends_write(&p, &final_ledger).is_ok() {
                self.key_event(
                    event_type::DEF_RESUME,
                    None,
                    json!({"resumed": resumed.len(), "auto": true}),
                );
            }
        }
        json!({"resumed": resumed, "blocked": blocked})
    }

    // ---- 加固四（批次四 D——只读审计 + 显式执行臂 + 防火墙建议 + 体检）----

    /// 源码级危险面只读审计（hd_audit）：监控根走树 + 防守规则扫描 +
    /// 敏感配置/密钥文件名在场盘点——报告不落任何改动（D5 审计臂只读）。
    pub fn hd_audit(&self) -> Result<serde_json::Value, String> {
        let baseline = self.mon_baseline_load()?;
        let root_path = PathBuf::from(&baseline.root);
        let mut skipped = Vec::new();
        let entries = walk_tree(&baseline.root, &mut skipped)?;
        let rules = self.load_rules_defense()?;
        let mut findings: Vec<serde_json::Value> = Vec::new();
        let mut findings_capped = false;
        let mut scanned = 0u64;
        for e in &entries {
            if e.partial {
                continue; // 越哈希帽条目不读内容（与基线口径一致）
            }
            let abs = root_path.join(&e.rel);
            let Ok(bytes) = std::fs::read(&abs) else {
                continue;
            };
            scanned += 1;
            let md5 = crate::model::md5_hex(&bytes);
            let content = String::from_utf8_lossy(&bytes).into_owned();
            if rules.whitelist_hit(&e.rel, &md5, &content) {
                continue;
            }
            let (l, rule) = if let Some(r) = rules.strong_hit(&e.rel, &md5, &content) {
                (layer::STRONG, r)
            } else if let Some(r) = rules.obfuscation_hit(&e.rel, &md5, &content) {
                (layer::OBFUSCATION, r)
            } else {
                continue;
            };
            if findings.len() >= HD_FINDINGS_CAP {
                findings_capped = true;
                break;
            }
            findings.push(json!({"rel": e.rel, "layer": l, "rule_id": rule.rule.id}));
        }
        const SENSITIVE_NAMES: [&str; 16] = [
            "wp-config.php",
            "config.php",
            ".env",
            "database.yml",
            "settings.py",
            "application.properties",
            "application.yml",
            "web.config",
            "local.xml",
            "database.php",
            "id_rsa",
            "id_dsa",
            "id_ecdsa",
            "authorized_keys",
            ".htpasswd",
            "credentials.json",
        ];
        let mut sensitive: Vec<serde_json::Value> = Vec::new();
        let mut sensitive_capped = false;
        for e in &entries {
            let rel_lower = e.rel.to_lowercase();
            let file_name = rel_lower.rsplit('/').next().unwrap_or("");
            let kind = if SENSITIVE_NAMES.contains(&file_name) {
                "敏感配置/密钥文件名"
            } else if rel_lower.contains(".ssh/") {
                "ssh 目录条目"
            } else {
                continue;
            };
            if sensitive.len() >= HD_SENSITIVE_ROWS_CAP {
                sensitive_capped = true;
                break;
            }
            sensitive.push(json!({"rel": e.rel, "kind": kind, "size": e.size}));
        }
        Ok(json!({
            "root": baseline.root,
            "files": entries.len(),
            "scanned": scanned,
            "findings": findings,
            "findings_capped": findings_capped,
            "sensitive": sensitive,
            "sensitive_capped": sensitive_capped,
            "skipped": skipped,
            "note": "只读审计——报告不落任何改动（加固执行走 hd_perms / 操作员人工）",
        }))
    }

    /// webroot 权限执行臂（hd_perms）：监控树内目标权限收紧到 0o600。
    /// D5：默认 dry-run（只出计划不动盘）；显式 dry_run=false 才执行；
    /// Windows 形态诚实降级为只读报告（icacls 收紧不在插件面执行——
    /// 误锁操作员风险归操作员人工）。
    pub fn hd_perms(
        &self,
        paths: Vec<String>,
        dry_run: Option<bool>,
    ) -> Result<serde_json::Value, String> {
        let baseline = self.mon_baseline_load()?;
        let root_path = PathBuf::from(&baseline.root);
        let dry = dry_run.unwrap_or(true);
        // applied 只在 Unix 执行臂被写——Windows 形态声明为不可变（诚实
        // 降级：报告面 planned 承载全部结果）。
        #[cfg(unix)]
        let mut applied: Vec<serde_json::Value> = Vec::new();
        #[cfg(not(unix))]
        let applied: Vec<serde_json::Value> = Vec::new();
        let mut planned: Vec<serde_json::Value> = Vec::new();
        let mut skipped: Vec<serde_json::Value> = Vec::new();
        for r in &paths {
            let rel = safe_rel(r)?;
            let abs = root_path.join(&rel);
            let meta = match std::fs::metadata(&abs) {
                Ok(m) => m,
                Err(e) => {
                    skipped.push(json!({"rel": rel, "reason": format!("目标不可读: {e}")}));
                    continue;
                }
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = meta.permissions().mode();
                if dry || mode == 0o600 {
                    planned.push(json!({
                        "rel": rel,
                        "current_mode": format!("{mode:o}"),
                        "planned_mode": "600",
                    }));
                    continue;
                }
                // from_mode 进闭包内构造——fs_retry 需 FnMut（set_permissions
                // 按值吃 Permissions，外置构造会把闭包退化成 FnOnce）。
                let set = || {
                    let perm = std::fs::Permissions::from_mode(0o600);
                    std::fs::set_permissions(&abs, perm)
                };
                if let Err(e) = super::fs_retry(set) {
                    skipped.push(json!({"rel": rel, "reason": format!("权限收紧失败: {e}")}));
                    continue;
                }
                applied.push(json!({"rel": rel, "mode": "600"}));
            }
            #[cfg(not(unix))]
            {
                let _ = dry;
                planned.push(json!({
                    "rel": rel,
                    "note": "Windows 形态：权限执行臂诚实降级为只读报告（icacls 收紧不在插件面执行）",
                    "size": meta.len(),
                }));
            }
        }
        Ok(json!({
            "ok": true,
            "dry_run": dry,
            "applied": applied,
            "planned": planned,
            "skipped": skipped,
            "note": if dry {
                "dry-run 计划（未动盘）——显式 dry_run=false 才执行；Unix chmod 0o600"
            } else {
                "执行完成（Unix chmod 0o600）"
            },
        }))
    }

    /// 防火墙端口策略建议（hd_firewall）：advisory-only——生成 iptables/
    /// firewalld/netsh 命令文本供操作员人工落地，插件面不执行系统调用。
    /// 防自锁护栏（D5）：操作员可达端口白名单（allow_ports）为空 = 拒绝
    /// 生成（误封操作员自断管理面）；白名单端口从封锁集剥离。
    pub fn hd_firewall(
        &self,
        ports: Vec<u16>,
        allow_ports: Vec<u16>,
    ) -> Result<serde_json::Value, String> {
        if ports.is_empty() {
            return Ok(json!({
                "ok": true,
                "block_ports": [],
                "note": "目标端口列表为空——无收紧对象（显式列表必填）",
            }));
        }
        if allow_ports.is_empty() {
            return Err(
                "防自锁护栏：操作员可达端口白名单（allow_ports）为空——拒绝生成收紧建议（误封操作员自断管理面）"
                    .to_string(),
            );
        }
        let block: Vec<u16> = ports
            .iter()
            .filter(|pt| !allow_ports.contains(pt))
            .copied()
            .collect();
        if block.is_empty() {
            return Ok(json!({
                "ok": true,
                "block_ports": [],
                "allow_ports": allow_ports,
                "note": "目标端口全部在白名单内——无收紧对象",
            }));
        }
        let iptables = block
            .iter()
            .map(|pt| format!("iptables -A INPUT -p tcp --dport {pt} -j DROP"))
            .collect::<Vec<_>>()
            .join(" && ");
        let firewalld = block
            .iter()
            .map(|pt| format!("firewall-cmd --permanent --remove-port={pt}/tcp"))
            .collect::<Vec<_>>()
            .join(" && ")
            + " && firewall-cmd --reload";
        let netsh = block
            .iter()
            .map(|pt| {
                format!("netsh advfirewall firewall add rule name=\"gouchen-block-{pt}\" dir=in action=block protocol=TCP localport={pt}")
            })
            .collect::<Vec<_>>()
            .join(" && ");
        Ok(json!({
            "ok": true,
            "block_ports": block,
            "allow_ports": allow_ports,
            "suggestions": {
                "linux_iptables": iptables,
                "linux_firewalld": firewalld,
                "windows_netsh": netsh,
            },
            "note": "只建议不执行——命令文本供操作员人工落地；gateway 自身监听端口插件面不可探测，请人工核对白名单已覆盖操作员可达端口",
        }))
    }

    /// 防守姿态只读体检（hd_check）：基线/备份/巡逻/规则/外流/tap/挂起
    /// 清单/急停八项核对——不落任何改动，给操作员一眼开局面。
    pub fn hd_check(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let mut items: Vec<serde_json::Value> = Vec::new();
        match self.mon_baseline_load() {
            Ok(b) => items.push(json!({
                "item": "baseline",
                "ok": true,
                "detail": format!("root={} entries={}", b.root, b.entries.len()),
            })),
            Err(e) => items.push(json!({"item": "baseline", "ok": false, "detail": e})),
        }
        let bk_dir = p.defense_backups_dir();
        let bk_count = std::fs::read_dir(&bk_dir)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter(|e| e.path().join("meta.json").exists())
                    .count()
            })
            .unwrap_or(0);
        items.push(json!({
            "item": "backup",
            "ok": bk_count > 0,
            "detail": format!("entries={bk_count}（0 = 复现重推无版本可写回）"),
        }));
        let watch = std::fs::read_to_string(p.defense_watch_file())
            .ok()
            .and_then(|r| parse_json::<MonWatchState>(&r).ok());
        items.push(match watch {
            Some(w) => json!({
                "item": "watch",
                "ok": w.enabled,
                "detail": format!("enabled={} interval={}s", w.enabled, w.interval_secs),
            }),
            None => json!({"item": "watch", "ok": false, "detail": "欲态缺席（mon_watch 未配置）"}),
        });
        let rules_n = self
            .load_rules_defense()
            .map(|r| r.compiled.len())
            .unwrap_or(0);
        items.push(
            json!({"item": "rules", "ok": rules_n > 0, "detail": format!("compiled={rules_n}")}),
        );
        let exfil = self.exfil_state_load(&p);
        items.push(json!({
            "item": "exfil",
            "ok": exfil.enabled,
            "detail": format!("enabled={} hits={}", exfil.enabled, self.exfil_hits.load(Ordering::SeqCst)),
        }));
        let tap = std::fs::read_to_string(p.defense_tap_state_file())
            .ok()
            .and_then(|r| parse_json::<TapState>(&r).ok());
        items.push(match tap {
            Some(t) => json!({
                "item": "tap",
                "ok": t.enabled,
                "detail": format!("enabled={} port={}", t.enabled, t.listen_port),
            }),
            None => json!({"item": "tap", "ok": false, "detail": "欲态缺席（tap_listen 未配置）"}),
        });
        let ledger = self.suspends_load(&p);
        items.push(json!({
            "item": "suspends",
            "ok": ledger.rows.is_empty(),
            "detail": format!("rows={}（0 = 干净；非零有到期自动恢复在途）", ledger.rows.len()),
        }));
        let estop = self.estop.load(Ordering::SeqCst);
        items.push(json!({
            "item": "estop",
            "ok": !estop,
            "detail": if estop {
                "急停在挂——防守臂全部冻结".to_string()
            } else {
                "已释放".to_string()
            },
        }));
        let passed = items
            .iter()
            .filter(|i| i.get("ok").and_then(|v| v.as_bool()).unwrap_or(false))
            .count();
        Ok(json!({
            "items": items,
            "passed": passed,
            "total": items.len(),
            "note": "只读体检——不落任何改动",
        }))
    }

    // -----------------------------------------------------------------------
    // 现场件与 hook（批次四 E——哨兵记录件三臂 + 拦截规则两臂；D6/D7）
    // -----------------------------------------------------------------------

    /// 哨兵台账装载（mtime 缓存——1s sweep 高频，同 suspends 口径；缺席 =
    /// 空台账；破损 = 空台账兜底不炸 sweep——台账面自愈重建，行级事实以
    /// 盘上哨兵文件为准）。
    fn assets_load(&self, p: &StorePaths) -> AssetsLedger {
        let path = p.defense_assets_file();
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if let Some((t, ledger)) = self.assets_cache.lock().as_ref()
            && let Some(mt) = mtime
            && mt == *t
        {
            return ledger.clone();
        }
        let ledger = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| parse_json::<AssetsLedger>(&raw).ok())
            .unwrap_or(AssetsLedger {
                rows: Vec::new(),
                updated_ms: 0,
            });
        if let Some(mt) = mtime {
            *self.assets_cache.lock() = Some((mt, ledger.clone()));
        }
        ledger
    }

    /// 哨兵台账落盘（写透 + 缓存失效）。
    fn assets_write(&self, p: &StorePaths, ledger: &AssetsLedger) -> Result<(), String> {
        write_json_pretty(&p.defense_assets_file(), ledger)?;
        *self.assets_cache.lock() = None;
        Ok(())
    }

    /// 哨兵路径身份归一（台账主键）：绝对路径正斜杠归一；相对路径过 safe_rel
    /// 拼监控根。与 disp 族同一套路径安全闸纪律。
    fn asset_identity(&self, raw: &str) -> Result<String, String> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err("路径为空".to_string());
        }
        let is_abs = raw.starts_with('/')
            || raw.starts_with('\\')
            || (raw.len() >= 2 && raw.as_bytes()[1] == b':');
        if is_abs {
            return Ok(raw.replace('\\', "/"));
        }
        let rel = safe_rel(raw)?;
        let root = self.mon_root(None)?;
        Ok(format!("{}/{}", root.trim_end_matches('/'), rel))
    }

    /// 读哨兵模板（gd.tmpl——同目录约定、不同文件名；缺席给已部署语言包
    /// 清单修面指路；形态与 load_bd_template 同构）。
    fn load_gd_template(&self, lang: &str) -> Result<String, String> {
        crate::native_plugin::validate_bare_name(lang).map_err(|e| format!("lang 非法: {e}"))?;
        let cfg = self.require_config_dir()?;
        let tmpl = cfg.join("language").join(lang).join(GD_TEMPLATE_FILE);
        if !tmpl.is_file() {
            let langs: Vec<String> = match std::fs::read_dir(cfg.join("language")) {
                Ok(rd) => {
                    let mut v: Vec<String> = rd
                        .filter_map(|e| e.ok())
                        .filter(|e| e.path().is_dir())
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .collect();
                    v.sort();
                    v
                }
                Err(_) => Vec::new(),
            };
            return Err(format!(
                "哨兵语言包 {lang} 模板缺席（{lang}/{GD_TEMPLATE_FILE}）——已部署语言包: {}",
                if langs.is_empty() {
                    "无".to_string()
                } else {
                    langs.join("/")
                }
            ));
        }
        std::fs::read_to_string(&tmpl).map_err(|e| format!("模板读取失败: {e}"))
    }

    /// WebRoot 自动探测（D6——recon 快照 + bd_class_dir 分类复用）：只取
    /// webroot 类候选、盘面在场、浅层优先；快照根本身是站点根的形态作兜底
    /// 候选；无快照/无候选 = 诚实拒（先 recon_run 或显式给 path）。
    fn asset_autodetect_webroot(
        &self,
        recon_id: Option<&str>,
        sentinel_name: &str,
    ) -> Result<String, String> {
        let p = self.require_data_dir()?;
        let snap = match recon_id.filter(|s| !s.trim().is_empty()) {
            Some(id) => crate::store::ReconStore::load(&p.recons_dir(), id)?
                .ok_or_else(|| format!("侦察快照不存在: {id}"))?,
            None => {
                let (snaps, _n) = crate::store::ReconStore::list(&p.recons_dir());
                snaps.last().cloned().ok_or_else(|| {
                    "无侦察快照——先 recon_run 采集结构快照（或显式给 path 落点）".to_string()
                })?
            }
        };
        // 目录全集 = 文件相对路径的目录前缀（与 bd_site_eval 同源推导）。
        let mut dirs: std::collections::BTreeSet<String> = Default::default();
        for line in &snap.file_lines {
            let rel = line.split('\t').next().unwrap_or("");
            let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
            if segs.len() < 2 {
                continue;
            }
            let mut cur = String::new();
            for seg in &segs[..segs.len() - 1] {
                if !cur.is_empty() {
                    cur.push('/');
                }
                cur.push_str(seg);
                dirs.insert(cur.clone());
            }
        }
        let mut cands: Vec<(i64, String)> = dirs
            .iter()
            .filter_map(|d| {
                let (classes, _m) = super::bd_class_dir(d);
                if !classes.contains(&super::BD_CLASS_WEBROOT) {
                    return None;
                }
                // 深度惩罚同源（浅层优先——部署参考位口径）。
                let score = 60 - (d.matches('/').count() as i64 + 1) * 2;
                Some((score, d.clone()))
            })
            .collect();
        cands.sort_by_key(|e| (std::cmp::Reverse(e.0), e.1.clone()));
        let root = snap.root.trim_end_matches('/').to_string();
        for (_s, d) in &cands {
            let abs = format!("{root}/{d}");
            if Path::new(&abs).is_dir() {
                return Ok(format!("{abs}/{sentinel_name}"));
            }
        }
        // 兜底候选：快照根本身（顶层单段文件形态——扫描根直接是站点根）。
        if !snap.file_lines.is_empty() && Path::new(&root).is_dir() {
            return Ok(format!("{root}/{sentinel_name}"));
        }
        Err("recon 快照未找到盘面在场的 webroot 类候选——先 recon_run 或显式给 path".to_string())
    }

    /// 哨兵下发（asset_push 臂）：语言感知模板渲染 → 本机直写 + 读回字节
    /// 比对探活（D6：下发=本机直写，远端经执行通道后续批次评估）。落点 =
    /// 显式 path（绝对或监控根相对的完整文件路径）或 recon 自动探测。在册
    /// 同落点 = 升级覆盖（按台账规则表重渲染）；外来文件占位 = 诚实拒不
    /// 覆盖。新行策略缺省 record（记录档最安全缺省——block 走 hook_set 显
    /// 式升档）。急停不闸（本机防御性写盘——与监控基线同语义）。
    pub fn asset_push(
        &self,
        lang: &str,
        path: Option<&str>,
        recon_id: Option<&str>,
        name: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let ext = gd_lang_ext(lang).ok_or_else(|| {
            format!("语言 {lang} 无哨兵扩展映射（六包 php/asp/aspx/jsp/python/node——go 缝预留编译形态臂声明位，哨兵记录件不适用）")
        })?;
        let base = name.unwrap_or(GD_SENTINEL_BASE_NAME);
        crate::native_plugin::validate_bare_name(base).map_err(|e| format!("name 非法: {e}"))?;
        let sentinel_name = format!("{base}{ext}");

        let file_path = match path.map(str::trim).filter(|s| !s.is_empty()) {
            Some(pp) => {
                let is_abs = pp.starts_with('/')
                    || pp.starts_with('\\')
                    || (pp.len() >= 2 && pp.as_bytes()[1] == b':');
                if is_abs {
                    pp.replace('\\', "/")
                } else {
                    let rel = safe_rel(pp)?;
                    format!("{}/{}", self.mon_root(None)?.trim_end_matches('/'), rel)
                }
            }
            None => self.asset_autodetect_webroot(recon_id, &sentinel_name)?,
        };
        let events_path = format!("{file_path}.events.jsonl");

        let tmpl = self.load_gd_template(lang)?;
        let mut ledger = self.assets_load(&p);
        let now = now_ms();
        let existing = ledger.rows.iter().position(|r| r.path == file_path);
        let (mode, rules, upgrade) = match existing {
            Some(idx) => {
                let r = &ledger.rows[idx];
                if r.lang != lang {
                    return Err(format!(
                        "落点已在册且语言不同（{} ≠ {lang}）——换语言先 asset_remove 再 asset_push",
                        r.lang
                    ));
                }
                (r.mode.clone(), r.rules.clone(), true)
            }
            None => {
                if Path::new(&file_path).exists() {
                    return Err(format!(
                        "落点已存在非在册文件（外来内容不覆盖）: {file_path}——换 name 或先人工处置"
                    ));
                }
                if ledger.rows.len() >= ASSET_MAX_ROWS {
                    return Err(format!(
                        "哨兵台账已满（{ASSET_MAX_ROWS}）——先 asset_remove 清册再下发"
                    ));
                }
                (ASSET_MODE_RECORD.to_string(), Vec::new(), false)
            }
        };
        let content = render_gd_template(&tmpl, lang, &mode, &rules, &events_path)?;
        let bytes = asset_write_verified(&file_path, &content)?;

        let asset_id = match existing {
            Some(idx) => {
                let r = &mut ledger.rows[idx];
                r.rules_version += 1;
                r.updated_ms = now;
                r.asset_id.clone()
            }
            None => {
                let id = new_id("gas");
                ledger.rows.push(AssetRow {
                    asset_id: id.clone(),
                    lang: lang.to_string(),
                    path: file_path.clone(),
                    events_path: events_path.clone(),
                    mode: mode.clone(),
                    rules: rules.clone(),
                    rules_version: 1,
                    deployed_ms: now,
                    updated_ms: now,
                });
                id
            }
        };
        ledger.updated_ms = now;
        self.assets_write(&p, &ledger)?;
        let action = if upgrade { "upgrade" } else { "deploy" };
        self.key_event(
            event_type::DEF_ASSET,
            None,
            json!({
                "action": action,
                "asset_id": asset_id,
                "path": file_path,
                "lang": lang,
                "mode": mode,
                "rules_count": rules.len(),
                "bytes": bytes,
            }),
        );
        Ok(json!({
            "ok": true,
            "action": action,
            "asset_id": asset_id,
            "path": file_path,
            "lang": lang,
            "events_path": events_path,
            "mode": mode,
            "rules_count": rules.len(),
            "bytes": bytes,
            "note": if upgrade {
                "升级覆盖：在册哨兵按台账规则表重渲染写回"
            } else {
                "下发完成（本机直写 + 读回探活一致）；策略缺省 record 只记录——block 走 hook_set 显式升档"
            },
        }))
    }

    /// 哨兵卸载（asset_remove 臂）：摘哨兵文件 + 摘台账行；事件档保留
    /// （取证面——人工清理，注记明示）。缺席文件注记不算失败（外部清理）。
    pub fn asset_remove(&self, paths: Vec<String>) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let mut ledger = self.assets_load(&p);
        let mut removed = Vec::new();
        let mut skipped = Vec::new();
        for raw in &paths {
            let ident = match self.asset_identity(raw) {
                Ok(v) => v,
                Err(e) => {
                    skipped.push(json!({"path": raw, "reason": e}));
                    continue;
                }
            };
            match ledger.rows.iter().position(|r| r.path == ident) {
                None => skipped.push(json!({"path": ident, "reason": "不在册（无此哨兵行）"})),
                Some(idx) => {
                    let row = ledger.rows.remove(idx);
                    let file_note = if Path::new(&row.path).exists() {
                        match super::fs_retry(|| std::fs::remove_file(&row.path)) {
                            Ok(()) => None,
                            Err(e) => Some(format!("哨兵文件删除失败: {e}")),
                        }
                    } else {
                        Some("哨兵文件已缺席（外部清理）".to_string())
                    };
                    removed.push(json!({
                        "asset_id": row.asset_id,
                        "path": row.path,
                        "events_retained": row.events_path,
                        "file_note": file_note,
                    }));
                }
            }
        }
        if !removed.is_empty() {
            ledger.updated_ms = now_ms();
            self.assets_write(&p, &ledger)?;
            self.key_event(
                event_type::DEF_ASSET,
                None,
                json!({"action": "remove", "removed": removed}),
            );
        }
        Ok(json!({
            "ok": true,
            "removed": removed,
            "skipped": skipped,
            "ledger_rows": ledger.rows.len(),
            "note": "卸载 = 摘哨兵文件 + 摘台账行（摘行即免自愈）；事件档保留（取证面，人工清理）",
        }))
    }

    /// 哨兵台账投影（asset_list 臂）：行清单 + 盘面健康（哨兵在场/事件档
    /// 在场/事件行数流式计数）——缺失行的自愈预告在 heal 字段。
    pub fn asset_list(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let ledger = self.assets_load(&p);
        let rows: Vec<serde_json::Value> = ledger
            .rows
            .iter()
            .map(|r| {
                let sentinel_exists = Path::new(&r.path).is_file();
                let (events_exists, events_lines) = events_file_stat(&r.events_path);
                json!({
                    "asset_id": r.asset_id,
                    "lang": r.lang,
                    "path": r.path,
                    "events_path": r.events_path,
                    "mode": r.mode,
                    "rules_count": r.rules.len(),
                    "rules_version": r.rules_version,
                    "deployed_ms": r.deployed_ms,
                    "updated_ms": r.updated_ms,
                    "sentinel_exists": sentinel_exists,
                    "events_exists": events_exists,
                    "events_lines": events_lines,
                    "healthy": sentinel_exists,
                    "heal": if sentinel_exists {
                        "在场"
                    } else {
                        "缺失——调度 sweep 自动重下发（在册即自愈；手动下线走 asset_remove）"
                    },
                })
            })
            .collect();
        Ok(json!({
            "total": rows.len(),
            "rows": rows,
            "estop": self.estop.load(Ordering::SeqCst),
            "note": "在册哨兵 = 自愈对象（文件缺失由调度 sweep 重下发）",
        }))
    }

    /// 拦截规则表更新（hook_set 臂）：哨兵件内置形态黑名单（path/param 两
    /// 族 needle）+ 策略档（record/block 两档）——hook_set 下发即按台账重
    /// 渲染哨兵写回（D7：下发即更新哨兵）。mode/rules 至少给一；rules 空
    /// 数组 = 显式清空规则表。写盘成功才改台账（盘面真相先行）。
    pub fn hook_set(
        &self,
        paths: Vec<String>,
        mode: Option<&str>,
        rules: Option<Vec<String>>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        if mode.is_none() && rules.is_none() {
            return Err("hook_set 无可更新内容——至少给 mode 或 rules 之一".to_string());
        }
        let mode_v = match mode {
            Some(m) => {
                if m != ASSET_MODE_RECORD && m != ASSET_MODE_BLOCK {
                    return Err(format!(
                        "mode 非法（{ASSET_MODE_RECORD}|{ASSET_MODE_BLOCK}）: {m}"
                    ));
                }
                Some(m.to_string())
            }
            None => None,
        };
        let rules_v = match rules {
            Some(rs) => {
                if rs.len() > HOOK_RULES_MAX {
                    return Err(format!(
                        "规则表超 {HOOK_RULES_MAX} 条帽（形态黑名单积压诚实拒）"
                    ));
                }
                for r in &rs {
                    validate_hook_rule(r)?;
                }
                Some(rs)
            }
            None => None,
        };
        let mut ledger = self.assets_load(&p);
        let mut hooked = Vec::new();
        let mut skipped = Vec::new();
        for raw in &paths {
            let ident = match self.asset_identity(raw) {
                Ok(v) => v,
                Err(e) => {
                    skipped.push(json!({"path": raw, "reason": e}));
                    continue;
                }
            };
            let Some(idx) = ledger.rows.iter().position(|r| r.path == ident) else {
                skipped.push(json!({"path": ident, "reason": "不在册（先 asset_push 下发）"}));
                continue;
            };
            let lang = ledger.rows[idx].lang.clone();
            let events_path = ledger.rows[idx].events_path.clone();
            let m = mode_v
                .clone()
                .unwrap_or_else(|| ledger.rows[idx].mode.clone());
            let rs = rules_v
                .clone()
                .unwrap_or_else(|| ledger.rows[idx].rules.clone());
            let tmpl = match self.load_gd_template(&lang) {
                Ok(t) => t,
                Err(e) => {
                    skipped.push(json!({"path": ident, "reason": e}));
                    continue;
                }
            };
            let content = match render_gd_template(&tmpl, &lang, &m, &rs, &events_path) {
                Ok(c) => c,
                Err(e) => {
                    skipped.push(json!({"path": ident, "reason": e}));
                    continue;
                }
            };
            if let Err(e) = asset_write_verified(&ident, &content) {
                skipped.push(json!({"path": ident, "reason": e}));
                continue;
            }
            let row = &mut ledger.rows[idx];
            row.mode = m;
            row.rules = rs;
            row.rules_version += 1;
            row.updated_ms = now_ms();
            hooked.push(json!({
                "asset_id": row.asset_id,
                "path": row.path,
                "mode": row.mode,
                "rules_count": row.rules.len(),
                "rules_version": row.rules_version,
            }));
        }
        if !hooked.is_empty() {
            ledger.updated_ms = now_ms();
            self.assets_write(&p, &ledger)?;
            self.key_event(
                event_type::DEF_HOOK,
                None,
                json!({"hooked": hooked, "skipped": skipped}),
            );
        }
        Ok(json!({
            "ok": true,
            "hooked": hooked,
            "skipped": skipped,
            "ledger_rows": ledger.rows.len(),
            "note": "拦截规则 = 哨兵内置形态黑名单（path/param needle）；事件档由哨兵运行时落盘——hook_events 视图，log_listen 挂事件档路径可收割进语料",
        }))
    }

    /// 拦截事件视图（hook_events 臂）：哨兵落盘 JSONL 事件档直读（新在前
    /// 回看最近窗——单文件收割帽内，总量以 total 权威）；paths 缺席 = 全部
    /// 台账行。进语料走 log_listen 挂事件档路径（收割纪律与日志件同源）。
    pub fn hook_events(
        &self,
        paths: Option<Vec<String>>,
        limit: u64,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let ledger = self.assets_load(&p);
        let targets: Vec<&AssetRow> = match paths.as_deref().filter(|v| !v.is_empty()) {
            Some(ps) => {
                let idents: std::collections::BTreeSet<String> = ps
                    .iter()
                    .filter_map(|raw| self.asset_identity(raw).ok())
                    .collect();
                ledger
                    .rows
                    .iter()
                    .filter(|r| idents.contains(&r.path))
                    .collect()
            }
            None => ledger.rows.iter().collect(),
        };
        if targets.is_empty() {
            return Ok(json!({
                "total": 0,
                "returned": 0,
                "items": [],
                "sources": [],
                "notes": ["无在册哨兵（先 asset_push 下发）"],
            }));
        }
        let lim = limit.clamp(1, HOOK_EVENTS_CAP as u64) as usize;
        let mut merged: Vec<serde_json::Value> = Vec::new();
        let mut sources = Vec::new();
        let mut total = 0u64;
        for row in &targets {
            let mut lines = 0u64;
            let mut broken = 0u64;
            let mut ring: VecDeque<String> = VecDeque::new();
            if let Ok(f) = std::fs::File::open(&row.events_path) {
                for line in std::io::BufReader::new(f).lines() {
                    let Ok(l) = line else {
                        broken += 1;
                        break;
                    };
                    if l.trim().is_empty() {
                        continue;
                    }
                    lines += 1;
                    ring.push_back(l);
                    if ring.len() > HOOK_EVENTS_CAP {
                        ring.pop_front();
                    }
                }
            }
            for l in &ring {
                match parse_json::<serde_json::Value>(l) {
                    Ok(mut v) => {
                        if let Some(o) = v.as_object_mut() {
                            o.insert("asset_id".to_string(), json!(row.asset_id));
                        }
                        merged.push(v);
                    }
                    Err(_) => broken += 1,
                }
            }
            total += lines;
            sources.push(json!({
                "asset_id": row.asset_id,
                "path": row.path,
                "events_path": row.events_path,
                "lines": lines,
                "broken": broken,
                "capped": lines > HOOK_EVENTS_CAP as u64,
            }));
        }
        merged.sort_by_key(|v| {
            std::cmp::Reverse(v.get("ts_ms").and_then(|t| t.as_u64()).unwrap_or(0))
        });
        merged.truncate(lim);
        Ok(json!({
            "total": total,
            "returned": merged.len(),
            "items": merged,
            "sources": sources,
            "note": "拦截事件 = 哨兵运行时落盘 JSONL（新在前回看最近窗）；进语料走 log_listen 挂事件档路径",
        }))
    }

    /// 哨兵自愈 sweep（1s 调度捎带——挂 logtail 线程同 disp_sweep；D6
    /// 「重置重下发」的机械实现）：在册行哨兵文件缺失 = 被重置/被清——按
    /// 台账（lang/mode/rules 全量单一真相源）重渲染重下发。挂起位隔离不动
    /// （维护模式挂起的哨兵不复活）；手动下线走 asset_remove（摘行即免役）。
    /// estop 跳过；写失败静默下轮重试（事件只在成功时发——不刷屏）。
    pub fn asset_sweep(&self) -> serde_json::Value {
        let Ok(p) = self.require_data_dir() else {
            return json!({"skipped": "未接线"});
        };
        if self.estop.load(Ordering::SeqCst) {
            return json!({"skipped": "estop"});
        }
        let ledger = self.assets_load(&p);
        if ledger.rows.is_empty() {
            return json!({"healed": []});
        }
        let suspends = self.suspends_load(&p);
        let root = self
            .mon_root(None)
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_string();
        let mut healed = Vec::new();
        for row in &ledger.rows {
            if Path::new(&row.path).is_file() {
                continue;
            }
            // 挂起清单命中（原名绝对路径对上）= 隔离态不复活。
            if suspends
                .rows
                .iter()
                .any(|s| format!("{root}/{}", s.rel) == row.path)
            {
                continue;
            }
            let Ok(tmpl) = self.load_gd_template(&row.lang) else {
                continue;
            };
            let Ok(content) =
                render_gd_template(&tmpl, &row.lang, &row.mode, &row.rules, &row.events_path)
            else {
                continue;
            };
            if asset_write_verified(&row.path, &content).is_err() {
                continue; // 下轮重试（失败不刷事件）
            }
            healed.push(json!({
                "asset_id": row.asset_id,
                "path": row.path,
                "reason": "missing",
            }));
        }
        if !healed.is_empty() {
            self.key_event(
                event_type::DEF_ASSET,
                None,
                json!({"action": "selfheal", "healed": healed}),
            );
        }
        json!({"healed": healed})
    }
}

/// 编译态正则的形态原文（缺省也如实回显——不猜）。
fn pat_of(re: &regex::Regex) -> String {
    re.as_str().to_string()
}

/// 韧性写盘（瞬时句柄退避重试——AV/索引器常态；fs_retry 在 engine.rs 主
/// 文件，这里一个本地薄壳统一备份写路径语义）。
fn write_bytes_retry(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let op = || std::fs::write(path, bytes);
    super::fs_retry(op).map_err(|e| format!("备份版本写盘失败 {}: {e}", path.display()))
}

// ---------------------------------------------------------------------------
// 纯函数：哨兵模板协议（批次四 E——GD 语言字面量转义 / 嵌入串 / 渲染契约）
// ---------------------------------------------------------------------------

/// 语言 → 哨兵扩展映射查询（未知语言 = None——上游诚实拒）。
fn gd_lang_ext(lang: &str) -> Option<&'static str> {
    GD_LANG_EXTS
        .iter()
        .find(|(l, _)| *l == lang)
        .map(|(_, e)| *e)
}

/// 嵌入串语言字面量转义（单行字符串字面量位——按语言表；未知语言原样返回
/// ——上游 GD_LANG_EXTS 已闸，不会到达）。
fn gd_escape(lang: &str, s: &str) -> String {
    match lang {
        // php/python/node 单引号字面量：反斜杠与单引号。
        "php" | "python" | "node" => s.replace('\\', "\\\\").replace('\'', "\\'"),
        // asp（VB 双引号字面量）：双写。
        "asp" => s.replace('"', "\"\""),
        // aspx/jsp（C#/Java 双引号字面量）：反斜杠与双引号。
        "aspx" | "jsp" => s.replace('\\', "\\\\").replace('"', "\\\""),
        _ => s.to_string(),
    }
}

/// 规则表嵌入串（`mode=…|rule=kind:needle` 单行——多语言最小公成分隔；
/// needle 已被 validate_hook_rule 闸掉竖线/换行/控制字符）。
fn gd_rules_embed(mode: &str, rules: &[String]) -> String {
    let mut parts = vec![format!("mode={mode}")];
    parts.extend(rules.iter().map(|r| format!("rule={r}")));
    parts.join("|")
}

/// 哨兵模板占位符 token（嵌入协议保留字）：嵌入串内容含任一即会被后续
/// replace 静默吞换——校验门与渲染兜底双侧同源引用（BUG-20261216-010）。
const GD_MARK_RULES: &str = "__GCRULES_EMBED__";
const GD_MARK_EVENTS: &str = "__GCEVENTS_EMBED__";

/// 规则串校验（hook_set 与台账重渲染共用单一真相源）：`kind:needle` 复合
/// 形态，kind ∈ {path, param}；needle 非空 ≤帽、无竖线/换行/控制字符、
/// 无占位符保留字 token（嵌入协议安全闸——非法内容会破嵌入串结构或被
/// 渲染替换静默吞换，loud 拒不静默纠偏）。
/// pub(crate) 供回归锁测试直呼（BUG-20261216-010）。
pub(crate) fn validate_hook_rule(rule: &str) -> Result<(), String> {
    let (kind, needle) = rule
        .split_once(':')
        .ok_or_else(|| format!("规则形态非法（须 kind:needle，kind ∈ path|param）: {rule}"))?;
    if kind != "path" && kind != "param" {
        return Err(format!("规则 kind 非法（path|param）: {kind}"));
    }
    if needle.is_empty() {
        return Err(format!("规则 needle 为空: {rule}"));
    }
    if needle.chars().count() > HOOK_NEEDLE_CHARS_CAP {
        return Err(format!(
            "规则 needle 超 {HOOK_NEEDLE_CHARS_CAP} 字符帽: {rule}"
        ));
    }
    if needle.contains('|')
        || needle
            .chars()
            .any(|c| c == '\n' || c == '\r' || c.is_control())
    {
        return Err(format!(
            "规则 needle 含竖线/换行/控制字符（嵌入协议安全闸）: {rule}"
        ));
    }
    // BUG-20261216-010：占位符 token 是嵌入协议保留字——needle 含它时渲染
    // 的下一遍 replace 会静默吞换成本地路径（黑名单静默变形），同闸拒绝。
    if needle.contains(GD_MARK_RULES) || needle.contains(GD_MARK_EVENTS) {
        return Err(format!(
            "规则 needle 含模板占位符保留字 token（嵌入协议安全闸）: {rule}"
        ));
    }
    Ok(())
}

/// 哨兵渲染（gd.tmpl 占位契约单一真相源）：`__GCRULES_EMBED__` +
/// `__GCEVENTS_EMBED__` 两枚单行字面量位，转义按语言表；含 `{pass}` =
/// 误用后门模板 loud 拒；缺任一占位 loud 拒；嵌入串含占位符保留字 loud
/// 拒（BUG-20261216-010 渲染兜底——覆盖校验门旁路的存量台账重渲染）；
/// 渲染后字节帽。
/// pub(crate) 供种子渲染门禁测试直呼（seeds/language/*/gd.tmpl 全量过闸）。
pub(crate) fn render_gd_template(
    tmpl: &str,
    lang: &str,
    mode: &str,
    rules: &[String],
    events_path: &str,
) -> Result<String, String> {
    if tmpl.contains("{pass}") {
        return Err("哨兵模板含后门占位符 {pass}——误用后门模板（哨兵件用 gd.tmpl）".to_string());
    }
    if !tmpl.contains(GD_MARK_RULES) || !tmpl.contains(GD_MARK_EVENTS) {
        return Err(
            "哨兵模板缺占位符（需 __GCRULES_EMBED__ 与 __GCEVENTS_EMBED__ 两枚单行字面量位）"
                .to_string(),
        );
    }
    let rules_esc = gd_escape(lang, &gd_rules_embed(mode, rules));
    let ev_esc = gd_escape(lang, events_path);
    // BUG-20261216-010 渲染兜底：嵌入串自身含占位符 token 会被下一遍
    // replace 静默吞换（校验过的 needle ≠ 部署的 needle）——校验门拦
    // 新增入口，此处拦一切旁路（存量台账重渲染/直渲调用方）， loud 拒。
    if rules_esc.contains(GD_MARK_RULES)
        || rules_esc.contains(GD_MARK_EVENTS)
        || ev_esc.contains(GD_MARK_RULES)
        || ev_esc.contains(GD_MARK_EVENTS)
    {
        return Err(
            "哨兵嵌入串含模板占位符保留字 token（会被后续替换静默吞换——拒绝渲染）".to_string(),
        );
    }
    let out = tmpl
        .replace(GD_MARK_RULES, &rules_esc)
        .replace(GD_MARK_EVENTS, &ev_esc);
    let bytes = out.len();
    if bytes > GD_RENDER_BYTES_CAP {
        return Err(format!(
            "哨兵渲染后 {bytes} 字节超帽（≤{GD_RENDER_BYTES_CAP}）——模板过大"
        ));
    }
    Ok(out)
}

/// 哨兵写盘 + 读回字节比对（本机直写探活——fs_retry 韧性写 + 父目录重建）。
fn asset_write_verified(path: &str, content: &str) -> Result<usize, String> {
    let p = PathBuf::from(path);
    if let Some(dir) = p.parent()
        && super::fs_retry(|| std::fs::create_dir_all(dir)).is_err()
    {
        return Err(format!("哨兵落点父目录重建失败: {dir:?}"));
    }
    let bytes = content.as_bytes();
    super::fs_retry(|| std::fs::write(&p, bytes))
        .map_err(|e| format!("哨兵写盘失败 {path}: {e}"))?;
    let back = std::fs::read(&p).map_err(|e| format!("哨兵读回探活失败 {path}: {e}"))?;
    if back != bytes {
        return Err("哨兵读回比对不一致（写入探活失败——盘面复核）".to_string());
    }
    Ok(bytes.len())
}

/// 事件档在场 + 行数统计（流式计数 O(1) 内存；读失败 = (false, 0)）。
fn events_file_stat(path: &str) -> (bool, u64) {
    let f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return (false, 0),
    };
    let mut n = 0u64;
    for line in std::io::BufReader::new(f).lines() {
        match line {
            Ok(l) => {
                if !l.trim().is_empty() {
                    n += 1;
                }
            }
            Err(_) => break, // 半行/读错——诚实停计数（不猜尾巴）
        }
    }
    (true, n)
}
