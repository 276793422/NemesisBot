//! 双向分块传输通道（看板项目档案 goal）。
//!
//! 既有集群 RPC 之上的可靠文件传输：worker→master（执行记录回传；起
//! 变更集同路）、master→worker（基线下发复用同一机制）。设计裁决：
//!
//! - **分块 + 逐块确认**：每个 chunk 是一次独立 RPC request/response
//!   （chunk ACK = master 已把该块**先落盘**），禁止一次性大包/base64
//!   整包（1.33x 膨胀 + 内存尖峰）。chunk payload 本身 base64 进 JSON
//!   ——逐块有界（默认 1 MiB，帧上限 16 MB 富余），与「整包」禁令不冲突。
//! - **幂等去重**：`(task_id, content_hash)` 去重，at-least-once
//!   语义下重复投递无害；去重索引持久化（master 重启不失效）。
//! - **断点续传**：begin 回复 `have`（staging 已收块序号），sender 跳过
//!   已收块——传输中断/进程重启后重推只补缺块。staging 布局确定性
//!   （manifest 决定 seq→(file,offset) 映射），双方无需协商额外状态。
//! - **端到端完整性**：manifest.json 携带文件清单 + SHA-256；
//!   end 组装后逐文件核验，缺失/校验败 = 诚实报错（不 ACK，sender 保留
//!   本地重试）。
//! - **体积护栏**：`max_bytes` 超限 = begin 直接诚实拒绝
//!   （`over_limit`），绝不截断。
//! - **路径围栏**：manifest 声明的相对路径经 [`safe_relative_path`]
//!   单点校验——拒 `..`/绝对路径/盘符/反斜杠/8.3 短名。
//!
//! 本模块只做**传输 + 中立落盘**（`<workspace>/cluster/inbox/<task_id>/`），
//! 不依赖 board；档案投影（records/execution 挂载 + project.json 缺失标记
//! + 决策流卡片）由宿主（gateway）经 [`TransferSink::set_on_landed`] /
//!   [`TransferSink::set_on_overlimit`] 回调接线。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

// ---------------------------------------------------------------------------
// 协议常量与 action 名（ActionType::Custom 扩展位，query_task_result 先例）
// ---------------------------------------------------------------------------

pub const ACTION_TRANSFER_BEGIN: &str = "transfer_begin";
pub const ACTION_TRANSFER_CHUNK: &str = "transfer_chunk";
pub const ACTION_TRANSFER_END: &str = "transfer_end";
pub const ACTION_TRANSFER_PULL: &str = "transfer_pull";
pub const ACTION_TRANSFER_OVERLIMIT: &str = "transfer_overlimit";

/// 传输类别（`kind`；只用 execution_records，基线/变更集复用通道）。
pub const TRANSFER_KIND_EXECUTION_RECORDS: &str = "execution_records";

/// ：项目档案基线快照（master 派发时 HEAD 树同步推送 worker）。
pub const TRANSFER_KIND_PROJECT_BASELINE: &str = "project_baseline";

/// ：agent home 迁移载荷（A 端把 `<workspace>/agents/<id>/` 的
/// home/** + memory/** 经 push_transfer_dir 推到 B 端 inbox；凭据密文
/// 另走 commit RPC，不混入本通道）。B 端 sink 落地路径与既有类别一致
/// （`<workspace>/cluster/inbox/<task_id>/files/`），迁移方自行 rename。
pub const TRANSFER_KIND_AGENT_HOME: &str = "agent_home";

/// 默认 chunk 大小：1 MiB（base64 后 ~1.4 MB JSON，16 MB 帧上限富余；
/// 速率限制 30 req/10s 下有效吞吐 ~3 MiB/s，2 GiB 极限载荷 ~11 分钟——
/// 可接受，正常执行记录是 KB~MB 级）。
pub const DEFAULT_CHUNK_BYTES: usize = 1024 * 1024;
/// begin manifest 文件条目上限（推导见 validate_manifest）。
const MAX_MANIFEST_FILES: usize = 100_000;

/// chunk 大小环境变量覆盖（UAT「调小块大小」用，免重编；钳到
/// 4 KiB..8 MiB——太小拖死速率限制，太大逼近帧上限）。
const CHUNK_ENV: &str = "NEMESISBOT_TRANSFER_CHUNK_BYTES";

/// end 组装块数上限。BUG-20261123-042：声明的 chunk_count 只过一致性
/// 对账（与 sizes/chunk_size 自洽即可），绝对量不受体积护栏间接钳制
/// （chunk_size=1 + total=2GiB = 2.1e9 块）——plan_chunks 物化计划 Vec
/// （24B/块）在组装前分配，无界声明 = OOM 面。上限推导：诚实发送方
/// chunk_size 钳 4KiB..8MiB（resolve_chunk_bytes），默认 2GiB 护栏 ÷ 4KiB
/// = 524,288 块为诚实上界；4M 留 8 倍余量（覆盖 0=不限配置下 16GiB@4KiB
/// 的巨型合法传输；4M×24B ≈ 96MB 瞬时物化可控）。更大的合法传输走增大
/// chunk_size（1MiB 块 16GiB 也只 16k 块）。
const MAX_ASSEMBLY_CHUNKS: usize = 4_000_000;

/// chunk 大小：env 覆盖 > 默认。每次调用现读（UAT 进程启动前置即可生效）。
pub fn chunk_bytes() -> usize {
    resolve_chunk_bytes(
        std::env::var(CHUNK_ENV)
            .ok()
            .and_then(|v| v.parse::<usize>().ok()),
    )
}

/// env 原始值 → 生效块大小（纯函数；越界回落默认并 WARN）。
pub fn resolve_chunk_bytes(raw: Option<usize>) -> usize {
    match raw {
        Some(n) if (4096..=8 * 1024 * 1024).contains(&n) => n,
        Some(bad) => {
            tracing::warn!(
                "[Transfer] {CHUNK_ENV}={bad} 越界（4KiB..8MiB），用默认 {DEFAULT_CHUNK_BYTES}"
            );
            DEFAULT_CHUNK_BYTES
        }
        None => DEFAULT_CHUNK_BYTES,
    }
}

/// 8.3 短名组件判定（与 nemesis-board anchor.rs `has_83_short_name`
/// 同语义：`NAME~<数字>` 后跟组件结尾或 `.`；代码独立——nemesis-cluster
/// 不依赖 nemesis-board，语义对齐防漂移）。
fn is_short_name(comp: &str) -> bool {
    let bytes = comp.as_bytes();
    for i in 1..bytes.len() {
        if bytes[i] == b'~' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            let after = &bytes[i + 2..];
            let digits = after.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits == after.len() || after[digits] == b'.' {
                return true;
            }
        }
    }
    false
}

/// 路径围栏：manifest 声明的相对路径单点校验（语义复用 anchor
/// `resolve_anchor_path`，代码独立——nemesis-cluster 不依赖 nemesis-board）。
/// 拒绝：空串、绝对路径、盘符、反斜杠、`..`/`.` 组件、8.3 短名组件、
/// Windows 保留设备名组件（含主干带尾随空格的设备名形态）、尾随 `.`/空格
/// 组件、非 UTF-8。返回以 `/` 为分隔的相对 PathBuf
/// （落地时 join 到接收目录）。
pub fn safe_relative_path(rel: &str) -> Result<PathBuf, String> {
    let t = rel.trim();
    if t.is_empty() {
        return Err("空路径".into());
    }
    if t.contains('\\') {
        return Err(format!("拒绝反斜杠路径（统一 '/' 分隔）：{t}"));
    }
    if t.contains(':') {
        return Err(format!("拒绝含盘符/冒号组件：{t}"));
    }
    let p = Path::new(t);
    if p.is_absolute() {
        return Err(format!("拒绝绝对路径：{t}"));
    }
    for comp in p.components() {
        match comp {
            std::path::Component::Normal(c) => {
                let s = c
                    .to_str()
                    .ok_or_else(|| format!("非 UTF-8 路径组件：{t}"))?;
                if s == ".." || s == "." {
                    return Err(format!("拒绝特殊路径组件：{t}"));
                }
                if is_short_name(s) {
                    return Err(format!("拒绝 8.3 短名组件：{t}"));
                }
                // BUG-20261124-030：Win32 对路径中保留设备名组件（CON/NUL/
                // COM1-9 等 22 名，带扩展同拒）映射到设备而非文件，`\\?\`
                // 才逃逸——size=0 条目组装 `fs::write` 写进设备（磁盘无文件）
                // → 空文件核验恒过 → end ACK ok 但落地档案缺文件（静默完整
                // 性破坏）；非空条目 = 组装写失败诚实卡死。Linux worker 交付
                // 树可合法含这些名（意外触发），认证对端可恶意构造（SAN-03/05
                // 同档威胁模型）。名单单一真相源 nemesis-utils::sanitize
                // （BUG-20261112-087 同源；`CONST` 等仅前缀重合的普通名不误伤）。
                // BUG-20261218-017：Win32 先剥组件尾随点/空格再解析——
                // `NUL .`（主干带尾随空格）过首 `.` 主干闸、size=0 同样写进
                // 设备骗过核验；`b.txt.` 与 `b.txt` 别名互覆。组件级判定改走
                // zip_util 真相源（保留名主干含尾随空格形态 + 尾随点/空格）。
                if nemesis_utils::zip_util::is_windows_unsafe_component(s) {
                    return Err(format!("拒绝 Windows 保留设备名/尾随点空格组件：{t}"));
                }
            }
            _ => return Err(format!("拒绝非普通路径组件：{t}")),
        }
    }
    Ok(PathBuf::from(t))
}

/// SHA-256 hex（小写）。
pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    sha256_digest_hex(&h.finalize())
}

/// 摘要 → 小写 hex（单一编码点：sha256_hex 与流式哈希共用，杜绝
/// hash-of-hash 形态的错位—— LOW-8 回归实测抓出）。
fn sha256_digest_hex(digest: &[u8]) -> String {
    let mut s = String::with_capacity(64);
    for b in digest {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// 流式文件哈希：返回 (size, sha256_hex)。固定 256 KiB 缓冲逐块喂，
/// 不整文件进内存。
///
/// LOW-8（四轮审计）：收集路径此前 `read` 整文件再哈希——
/// 大工件=单文件级内存尖峰，且总量护栏要收集完才算得出。exec 侧
/// diff_walk 同规则复用本函数（同 crate 单一实现）。
pub fn sha256_file_streaming(path: &Path) -> Result<(u64, String), String> {
    use std::io::Read;
    let mut file =
        std::fs::File::open(path).map_err(|e| format!("打开 {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut size = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("读 {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((size, sha256_digest_hex(&hasher.finalize())))
}

// ---------------------------------------------------------------------------
// wire 类型
// ---------------------------------------------------------------------------

/// manifest 文件条目（路径统一 `/` 分隔相对路径）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TransferFileEntry {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// transfer_begin 载荷。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferBegin {
    pub transfer_id: String,
    pub task_id: String,
    /// [`TRANSFER_KIND_EXECUTION_RECORDS`] 等。
    pub kind: String,
    /// 发送方节点 id（审计/回执用）。
    pub source_node: String,
    pub total_bytes: u64,
    pub chunk_size: usize,
    pub chunk_count: usize,
    pub files: Vec<TransferFileEntry>,
    /// 全量内容指纹（排序清单哈希；去重键的一半）。
    pub content_hash: String,
}

/// transfer_begin 回复。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferBeginReply {
    /// ok = 可推块；dedup = master 已有同 (task_id, content_hash) 档案，
    /// sender 可删本地；over_limit = 超护栏诚实拒绝。
    pub status: String,
    /// 断点续传：master staging 已收到的块序号（sender 跳过）。
    #[serde(default)]
    pub have: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// transfer_chunk 载荷。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferChunk {
    pub transfer_id: String,
    /// 全局块序号（manifest 确定性计划的下标）。
    pub seq: usize,
    pub total: usize,
    /// 原始块字节 base64。
    pub data_b64: String,
    /// 原始块字节 SHA-256（逐块完整性）。
    pub sha256: String,
}

/// transfer_end 载荷 / 回复。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferEndReply {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
}

/// transfer_pull 载荷（master→worker，兜底拉取）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferPull {
    pub task_id: String,
}

/// transfer_pull 回复。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferPullReply {
    /// queued = worker 已（重新）入队并触发推送；dead/over_limit = 条目
    /// 停车（不会被推送循环拾取—— 诚实态词，master 落
    /// no_archive_seen 停拉，手动重放后由收件箱重灌腿恢复）；no_archive =
    /// worker 本地无该任务执行记录（诚实回答，master 侧记缺失）；
    /// assembling = 瞬态观望态（master **不记**缺失，下轮 sweep 重拉）——
    /// 两种来源：① 装配未完（baseline sidecar + `.assembling-*` 标记，
    /// 此刻重推只会送出无变更集的执行记录）；② 执行记录目录枚举不可信
    /// （打开失败/中途 Err，BUG-20261223-045——不可答 no_archive：残缺
    /// 清单 ≠ 无档，答 no_archive 会让 master 停拉固化粘滞；也不得新造
    /// 未知态词——落入 master 缺省臂同样停拉）。
    pub status: String,
}

/// transfer_overlimit 载荷（worker→master 通知：本地护栏拦下，档案未传）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferOverlimit {
    pub task_id: String,
    pub source_node: String,
    pub total_bytes: u64,
    pub limit: u64,
    pub kind: String,
}

// ---------------------------------------------------------------------------
// sender 侧：目录收集 + 确定性分块计划
// ---------------------------------------------------------------------------

/// 递归收集目录内全部文件（相对 `/` 路径按字典序——确定性，保证同内容
/// 两次收集 content_hash 一致；符号链接跳过）。目录不存在 = Ok(空)。
pub fn collect_dir_files(root: &Path) -> Result<Vec<TransferFileEntry>, String> {
    let mut out = Vec::new();
    if !root.exists() {
        return Ok(out);
    }
    walk(root, root, &mut out)?;
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<TransferFileEntry>) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("读目录 {}: {e}", dir.display()))?;
    walk_in(entries, root, dir, out)
}

/// 条目流注入核（BUG-20261223-045 回归锁经故障拼接——std ReadDir 两平台
/// 均无真 OS 确定性中途失败触发形态）。递归下钻仍走真实 [`walk`]。
fn walk_in(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    root: &Path,
    dir: &Path,
    out: &mut Vec<TransferFileEntry>,
) -> Result<(), String> {
    // BUG-20261223-045：`.flatten()` 吞中途 Err = 残缺清单照常成档——载荷
    // 缺文件但 collect_dir_files 照报完整。与 read_dir 打开失败同哲学：诚实
    // Err 上抛，不产半档。
    for entry in entries {
        let entry = entry
            .map_err(|e| format!("枚举中断 {}：{e}——清单不可信，收集诚实失败", dir.display()))?;
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let Some(rel_str) = rel.to_str() else {
            return Err(format!("非 UTF-8 路径：{}", path.display()));
        };
        // 围栏自检：收集器自身产物也必须过围栏。拒绝 = **诚实失败**（与本
        // 函数 read_dir/UTF-8/哈希失败同哲学）而非静默跳过——静默会让文件
        // 从管线双向蒸发且零感知（BUG-20261124-031：Linux master 基线树合
        // 法含 `CON` 等保留名 → staging 静默丢入基线 → worker sidecar 缺
        // 该文件 → worker 对它的改动也静默不进变更集；严格 Err 让基线下发
        // 诚实弃派，现场可见可修）。
        let normalized = rel_str.replace('\\', "/");
        if let Err(e) = safe_relative_path(&normalized) {
            return Err(format!("路径围栏拒绝 {normalized}：{e}"));
        }
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if meta.is_symlink() {
            continue;
        }
        if meta.is_dir() {
            // 排除判定见 is_noise_dir（VCS 内部 + 无争议依赖/缓存目录）。
            if is_noise_dir(&normalized) {
                continue;
            }
            walk(root, &path, out)?;
        } else if meta.is_file() {
            if is_noise_file(&normalized) {
                continue;
            }
            // 流式哈希（LOW-8）：不整文件进内存。
            match sha256_file_streaming(&path) {
                Ok((size, sha)) => out.push(TransferFileEntry {
                    path: normalized,
                    size,
                    sha256: sha,
                }),
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

/// 目录级排除（任意层级；按归一化相对路径末段名匹配）：
/// - VCS 内部：`.git` 对象库混入变更集会让 master 三方合并 upsert 保留
///   路径失败（F-， showcase 实证：worker 在 exec 副本 git
///   init 后 `.git/COMMIT_EDITMSG` 被收进变更集 → 合并停车）；
/// - 依赖/缓存目录（S）：`__pycache__` 等生态固定名目录是运行副产物，
///   入库是纯噪音。黑名单只收**无争议名**——`target`/`dist`/`build` 等
///   通用名不排（静默丢真实交付比噪音入库严重；大目录交给字节护栏）。
///
/// SAN-09 起 pub：评审证据列举器（nemesisbot board_review）与 transfer
/// walk 共用同一排除谓词——两处漂移会让 venv/缓存条目挤占 200 条上限、
/// 把真实交付证据挤出评审 prompt（蒙眼症状复发通道）。
pub fn is_noise_dir(rel: &str) -> bool {
    let last = rel.rsplit('/').next().unwrap_or(rel);
    matches!(
        last,
        ".git"
            | "__pycache__"
            | "node_modules"
            | ".pytest_cache"
            | ".mypy_cache"
            | ".ruff_cache"
            | ".tox"
            | ".venv"
            | "venv"
    )
}

/// 文件级排除（任意层级）：字节码/系统垃圾 + worktree 形态的 `.git`
/// 指针文件（同样过不了 master 合并的保留路径校验）。SAN-09 起 pub
/// （与评审证据列举器共用，见 [`is_noise_dir`]）。
pub fn is_noise_file(rel: &str) -> bool {
    let last = rel.rsplit('/').next().unwrap_or(rel);
    matches!(last, ".git" | ".DS_Store" | "Thumbs.db")
        || last.ends_with(".pyc")
        || last.ends_with(".pyo")
}

/// 内容指纹：排序清单的 SHA-256（`path:size:sha256\n` 逐行拼接）。
/// 同内容必同指纹（去重键），不同内容几乎必不同。
pub fn content_hash(files: &[TransferFileEntry]) -> String {
    let mut buf = String::new();
    for f in files {
        buf.push_str(&f.path);
        buf.push(':');
        buf.push_str(&f.size.to_string());
        buf.push(':');
        buf.push_str(&f.sha256);
        buf.push('\n');
    }
    sha256_hex(buf.as_bytes())
}

/// 确定性分块计划：manifest（文件顺序 + chunk_size）唯一决定
/// seq → (文件下标, 文件内偏移, 长度)。收发双方各自推导，零额外协商。
/// 空文件（size=0）不产块，end 组装时直接创建空文件。
pub fn plan_chunks(files: &[TransferFileEntry], chunk_size: usize) -> Vec<(usize, u64, usize)> {
    assert!(chunk_size > 0, "chunk_size must be > 0");
    let mut plan = Vec::new();
    for (idx, f) in files.iter().enumerate() {
        let mut off = 0u64;
        while off < f.size {
            let len = ((f.size - off) as usize).min(chunk_size);
            plan.push((idx, off, len));
            off += len as u64;
        }
    }
    plan
}

/// 总块数——**算术式**（Σ ceil(size/chunk_size)，O(files) 不物化计划）。
///
/// F-NEW-2（四轮审计）：validate 路径此前走 [`plan_chunks`]
/// 逐块物化，远端 manifest 的 `f.size=u64::MAX`（total 绕加匹配可过校验）
/// = 无界循环 + OOM DoS；校验只需要数量，计划物化留给真正组装的位置
/// （`end`/推送——那里的 manifest 已过本函数校验 + 护栏）。
pub fn chunk_count(files: &[TransferFileEntry], chunk_size: usize) -> usize {
    debug_assert!(chunk_size > 0);
    files
        .iter()
        .map(|f| f.size.div_ceil(chunk_size as u64) as usize)
        .fold(0usize, usize::saturating_add)
}

/// seq → 计划块长（算术推导，不物化 O(chunks) 计划——begin 路径不得给
/// 远端声明的尺寸/块数开物化口，F-NEW-2 同款约束）。越界 = None。
fn planned_chunk_len(files: &[TransferFileEntry], chunk_size: usize, seq: usize) -> Option<usize> {
    debug_assert!(chunk_size > 0);
    let mut base = 0usize;
    for f in files {
        let n = f.size.div_ceil(chunk_size as u64) as usize;
        if seq >= base && seq < base.saturating_add(n) {
            let within = seq - base;
            return Some(if within + 1 == n {
                (f.size - within as u64 * chunk_size as u64) as usize
            } else {
                chunk_size
            });
        }
        base = base.saturating_add(n);
    }
    None
}

/// base64 编解码薄封装（统一 engine，收发两侧不漂移）。
pub fn b64_encode(data: &[u8]) -> String {
    B64.encode(data)
}

pub fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    B64.decode(s).map_err(|e| format!("base64 解码失败: {e}"))
}

// ---------------------------------------------------------------------------
// 接收侧状态机：TransferSink（先落盘后 ACK + 去重 + 核验 + 落地）
// ---------------------------------------------------------------------------

/// 去重索引条目（磁盘形态：`<inbox>/.dedup.json` 的 map 值）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DedupEntry {
    pub content_hash: String,
    pub landed_at: String,
    pub file_count: usize,
    pub total_bytes: u64,
}

/// 落地回调（宿主接线：档案投影/决策流卡片）。`(task_id, landed_dir)`。
pub type LandedCallback = Arc<dyn Fn(&str, &Path) + Send + Sync>;
/// 超限通知回调（worker→master 通知到卡）。`(payload)`。
pub type OverlimitCallback = Arc<dyn Fn(&TransferOverlimit) + Send + Sync>;

/// master/接收侧传输汇聚点。所有节点都可注册（任一节点都可能是 A 端
/// dispatcher）；board 档案投影回调只由 master 接线。
pub struct TransferSink {
    /// 中立收件箱根：`<workspace>/cluster/inbox`。
    inbox_root: PathBuf,
    /// staging 根：`<inbox>/.staging/<transfer_id>/`。
    staging_root: PathBuf,
    /// 去重索引（内存镜像 + `.dedup.json` 持久化）：task_id → 条目。
    dedup: RwLock<HashMap<String, DedupEntry>>,
    /// 体积护栏（字节；0 = 不限）。AtomicU64：gateway 周期从 config
    /// 现读刷新（热生效）。
    max_bytes: AtomicU64,
    on_landed: Mutex<Option<LandedCallback>>,
    on_overlimit: Mutex<Option<OverlimitCallback>>,
}

impl TransferSink {
    /// 创建 sink（构造期同步建目录 + 加载持久化去重索引）。
    pub fn new(workspace: &Path, max_bytes: u64) -> Self {
        let inbox_root = nemesis_path::resolve_cluster_inbox_dir_in_workspace(workspace);
        let staging_root = inbox_root.join(".staging");
        let _ = std::fs::create_dir_all(&staging_root);
        let dedup = load_dedup(&inbox_root);
        Self {
            inbox_root,
            staging_root,
            dedup: RwLock::new(dedup),
            max_bytes: AtomicU64::new(max_bytes),
            on_landed: Mutex::new(None),
            on_overlimit: Mutex::new(None),
        }
    }

    /// 护栏现值刷新（gateway sweep 周期调用；0 = 不限）。
    pub fn set_max_bytes(&self, max_bytes: u64) {
        self.max_bytes.store(max_bytes, Ordering::Relaxed);
    }

    /// `.staging/<transfer_id>/` 按龄清扫（BUG-2）。
    ///
    /// 永不续传的传输（发送端死亡 / 任务取消 / 内容变更换 transfer_id）
    /// 留下的孤儿分块目录没有别的清理路径（旧同 id 清理只覆盖「同 id
    /// 重传且 hash 不同」分支）。只动 mtime 早于 `max_age` 的目录：分块
    /// 写入会持续刷新目录 mtime，进行中的传输不受影响。删除走 fsutil
    /// 韧性包装（尽力而为，残留交下轮）；非目录条目不碰。返回清除数。
    pub fn sweep_stale_staging(&self, max_age: std::time::Duration) -> usize {
        let Ok(entries) = std::fs::read_dir(&self.staging_root) else {
            return 0;
        };
        let now = std::time::SystemTime::now();
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            // 无 mtime / 未来时间戳（时钟偏斜）= 保守视为新鲜，跳过。
            let fresh = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .map(|age| age < max_age)
                .unwrap_or(true);
            if fresh {
                continue;
            }
            tracing::info!(
                dir = %path.display(),
                "[Transfer] sweeping stale staging dir (transfer never resumed)"
            );
            if crate::fsutil::remove_dir_all_resilient(&path) {
                removed += 1;
            }
        }
        removed
    }

    /// 已落地未消费 `inbox/<task_id>/` 按龄清扫（横扫四轮，2026-11-06）。
    ///
    /// 落地的消费方全是事件驱动（基线解包=派发时 / 档案重灌=派发绑定
    /// 在场 / migrate commit=A 端提交到达 / dossier 导出=inbox-unplaced
    /// 收编）：任务取消、board 重置、A 端永久崩溃等路径下落地目录永远
    /// 不到达消费点，且全仓无删除路径（`.staging` 中转有
    /// sweep_stale_staging，落地侧此前没有）。只动 mtime 早于 `max_age`
    /// 的任务目录——正常消费分钟级完成，7 天远大于一切合法驻留
    /// （dispatch_timeout 默认 3600s / A 端收敛安全网 24h+）。删除同步
    /// 摘除 dedup 索引条目并持久化（begin 侧去重闸本就要求实体在场，
    /// 实体已摘的条目是死重量；键=原始 task_id、目录名=消毒后形态，
    /// 按消毒映射对账）。`.staging`/`.done`/`.dedup.json` 等隐藏条目与
    /// 非目录条目不碰——唯一例外：根层 `.tmp-` 前缀原子写孤儿按固定宽限
    /// 清扫（BUG-20261223-037，见循环内注释）。返回清除数（任务目录 +
    /// 超龄孤儿）。
    pub fn sweep_stale_landed(&self, max_age: std::time::Duration) -> usize {
        let Ok(entries) = std::fs::read_dir(&self.inbox_root) else {
            return 0;
        };
        let now = std::time::SystemTime::now();
        // tmp 孤儿臂固定宽限，checked 算术（BUG-20261124-047 同款防御）。
        let tmp_cutoff =
            std::time::SystemTime::now().checked_sub(nemesis_utils::ATOMIC_TMP_ORPHAN_GRACE);
        let mut swept_names: Vec<String> = Vec::new();
        let mut tmp_orphans_removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            // BUG-20261223-037：inbox 根层 `.tmp-` 原子写孤儿清扫。
            // `.dedup.json` 经 write_file_atomic 落盘，崩溃/断电留在
            // create↔rename 窗口的孤儿此前落进下方「隐藏条目与非目录条目
            // 不碰」的跳过臂永不清扫。固定 1h 保守宽限（与 max_age 无关，
            // ZERO「清全部」也绝不误删在写临时文件）；超龄韧性删除，失败
            // warn-and-continue；元数据读不到按新鲜处理。任务目录内的孤儿
            // 随目录生命周期死，无需文件级处理。
            let is_tmp_orphan = entry
                .file_name()
                .to_string_lossy()
                .starts_with(nemesis_utils::ATOMIC_TMP_PREFIX)
                && path.is_file();
            if is_tmp_orphan {
                let stale = tmp_cutoff.is_some_and(|c| {
                    entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .map(|modified| modified < c)
                        .unwrap_or(false)
                });
                if stale {
                    if crate::fsutil::remove_file_resilient(&path) {
                        tmp_orphans_removed += 1;
                    } else {
                        tracing::warn!(
                            path = %path.display(),
                            "[Transfer] failed to delete stale tmp orphan（下轮 sweep 重试）"
                        );
                    }
                }
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            // 隐藏抽屉（.staging/.done）、去重索引文件、非目录条目不碰
            //（`.tmp-` 前缀文件已在上臂按宽限闸处置）。
            if name.starts_with('.') || !path.is_dir() {
                continue;
            }
            // 无 mtime / 未来时间戳（时钟偏斜）= 保守视为新鲜，跳过。
            let fresh = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .map(|age| age < max_age)
                .unwrap_or(true);
            if fresh {
                continue;
            }
            tracing::info!(
                dir = %entry.path().display(),
                "[Transfer] sweeping stale landed inbox dir (task never consumed)"
            );
            if crate::fsutil::remove_dir_all_resilient(entry.path()) {
                swept_names.push(name);
            }
        }
        if swept_names.is_empty() {
            // 只有孤儿被清：无需 dedup 同步（孤儿不携带任务身份）。
            return tmp_orphans_removed;
        }
        {
            let mut dedup = self.dedup.write();
            dedup.retain(|k, _| !swept_names.contains(&crate::fsutil::safe_task_file_name(k)));
        }
        save_dedup(&self.inbox_root, &self.dedup.read());
        swept_names.len() + tmp_orphans_removed
    }

    /// 幂等重放回执 `.done/<transfer_id>.json` 按龄清扫（横扫六轮，
    /// 2026-11-06）。
    ///
    /// end() 成功落地后写入（写点=end 步骤 5），唯一用途 = end ACK 丢失
    /// 后 sender 短窗重试时幂等重放成功回复（防 outbox 零丢失语义下
    /// sender 永远重试的死锁）。transfer_id 每次传输新生成 → 回执只增
    /// 不删，长跑节点永久积累小 JSON。重放窗口上界 = sender 侧
    /// dispatch_timeout（默认 3600s）/ RPC ACK 等待（60min），远小于本
    /// 仓 7 天 TTL 口径——按龄清扫安全；回执缺席时重放诚实落 Err
    /// 「staging 不存在」（sender 保留本地重试，语义不变）。只动
    /// `.done/` 抽屉内 mtime 早于 `max_age` 的 `*.json` 条目；缺/未来
    /// mtime 保守视为新鲜；抽屉外与非 .json 条目不碰。删除走 fsutil
    /// 韧性包装（尽力而为，残留交下轮）。返回清除数。
    pub fn sweep_stale_done_receipts(&self, max_age: std::time::Duration) -> usize {
        let done_dir = self.inbox_root.join(".done");
        let Ok(entries) = std::fs::read_dir(&done_dir) else {
            return 0;
        };
        let now = std::time::SystemTime::now();
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() || path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            // 无 mtime / 未来时间戳（时钟偏斜）= 保守视为新鲜，跳过。
            let fresh = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .map(|age| age < max_age)
                .unwrap_or(true);
            if fresh {
                continue;
            }
            tracing::info!(
                file = %path.display(),
                "[Transfer] sweeping stale .done replay receipt (retry window long past)"
            );
            if crate::fsutil::remove_file_resilient(&path) {
                removed += 1;
            }
        }
        removed
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes.load(Ordering::Relaxed)
    }

    /// 接线落地回调（档案投影）。只在装配期调用一次。
    pub fn set_on_landed(&self, cb: LandedCallback) {
        // 恢复式：回调 panic 毒化过锁后，装配期重接线
        // 仍可用——对齐 outbox 同仓先例。
        *self.on_landed.lock().unwrap_or_else(|p| p.into_inner()) = Some(cb);
    }

    /// 接线超限通知回调（决策流卡片）。
    pub fn set_on_overlimit(&self, cb: OverlimitCallback) {
        *self.on_overlimit.lock().unwrap_or_else(|p| p.into_inner()) = Some(cb);
    }

    /// 去重快照（测试/诊断用）。
    pub fn dedup_entry(&self, task_id: &str) -> Option<DedupEntry> {
        self.dedup.read().get(task_id).cloned()
    }

    /// begin：护栏 → 校验 → 去重/超限/续传三分支。
    pub fn begin(&self, req: &TransferBegin) -> TransferBeginReply {
        // 1. 护栏**先行**（F-NEW-2，四轮审计）：远端声明
        //    的 total_bytes 超限直接诚实拒绝——此前 validate_manifest 在
        //    前，攻击载荷先撞进校验逻辑（chunk_count 物化）才轮到护栏。
        //    0 = 不限。
        let limit = self.max_bytes();
        if limit > 0 && req.total_bytes > limit {
            return TransferBeginReply {
                status: "over_limit".into(),
                have: vec![],
                error: Some(format!(
                    "传输体积 {} 字节超护栏 {limit}（诚实拒绝，不截断）",
                    req.total_bytes
                )),
            };
        }
        // 2. manifest 结构校验（路径围栏 + 总量一致 + 计划一致——块数走
        //    算术式 chunk_count，不物化计划，见 F-NEW-2）。
        if let Err(e) = validate_manifest(req) {
            return TransferBeginReply {
                status: "error".into(),
                have: vec![],
                error: Some(e),
            };
        }
        // 3. 去重：(task_id, content_hash) 已落地 **且档案实体仍在收件箱**
        //    → 免传。ingest 会把 inbox/<task_id> 移走安置进项目档案——此时
        //    索引虽在、实体已不在 master，必须放行重传：否则兜底拉取
        //    被 dedup 挡死（worker 推 → dedup → 删发件箱 → sweep 永远补不回
        //    档案，无限空转）。
        if let Some(entry) = self.dedup.read().get(&req.task_id)
            && entry.content_hash == req.content_hash
            && self
                .inbox_root
                // （三轮审计）：task_id 远端可控——探针与落地
                // 同源消毒，与 end 侧 landed 目录名一致。
                .join(crate::fsutil::safe_task_file_name(&req.task_id))
                .join("landed.json")
                .exists()
        {
            // 去重命中可观测（UAT/运维 grep 定位；信息量 = 免传了多少块）。
            tracing::info!(
                task_id = %req.task_id,
                transfer_id = %req.transfer_id,
                "[Transfer] dedup：同 (task_id, content_hash) 档案已在收件箱，免传"
            );
            return TransferBeginReply {
                status: "dedup".into(),
                have: vec![],
                error: None,
            };
        }
        // 4. staging：同 transfer_id 且同 content_hash **且同 chunk_size**
        //    = 断点续传（收集已收块）；否则新建（旧 staging 属不同传输，
        //    清掉）。chunk_size 必须同——content_hash 是文件清单指纹不含
        //    块大小（BUG-20261123-009），计划不同则旧块序号到新计划错位
        //    （长度恰好一致的块可混进 have，end 组装 sha256 兜住报 Err，
        //    sender 重试 begin 又拿到同一批错位 have = 死循环，且重试持续
        //    刷新 staging mtime 令按龄清扫永不清——staging 卡死）。正常
        //    sender 的 transfer_id 编码 chunk_size（outbox 确定性 id 公式）
        //    保证同 id 同块大小；此处校验把不变式升格为双方约束，异常/
        //    异实现对端违反时诚实走全新 staging 自愈。
        let st = self.staging_dir(&req.transfer_id);
        let resume = read_staging_manifest(&st)
            .map(|m| m.content_hash == req.content_hash && m.chunk_size == req.chunk_size)
            .unwrap_or(false);
        if resume {
            write_staging_manifest(&st, req);
            let have = list_received_chunks(&st, req);
            return TransferBeginReply {
                status: "ok".into(),
                have,
                error: None,
            };
        }
        // 韧性删除（删除实现已提升 nemesis_utils::fsutil
        // 全仓共享）：Windows AV/索引器瞬时句柄是常态，裸 remove_dir_all
        // 单发必胜假设在 CI runner 实证不成立（T-MRG-1 先例）——退避重试
        // 窗口内仍失败且目录仍在才对端报错，由 create_dir_all 兜底。
        if let Err(e) = nemesis_utils::fsutil::remove_dir_all_retry(&st)
            && st.exists()
        {
            return TransferBeginReply {
                status: "error".into(),
                have: vec![],
                error: Some(format!("清理旧 staging 失败：目录重试后仍被占用: {e}")),
            };
        }
        if let Err(e) = std::fs::create_dir_all(&st) {
            return TransferBeginReply {
                status: "error".into(),
                have: vec![],
                error: Some(format!("创建 staging 失败: {e}")),
            };
        }
        // begin manifest 落盘（断电/重启后续传依据 + 审计）。
        write_staging_manifest(&st, req);
        TransferBeginReply {
            status: "ok".into(),
            have: vec![],
            error: None,
        }
    }

    /// chunk：**先落盘后 ACK**——staging 块文件写成功才回 Ok；写失败回
    /// Err（RPC error 帧），sender 重试同块。同 seq 重写幂等（覆盖）。
    pub fn chunk(&self, req: &TransferChunk) -> Result<(), String> {
        let data = b64_decode(&req.data_b64)?;
        if sha256_hex(&data) != req.sha256 {
            return Err("chunk sha256 不匹配".into());
        }
        let st = self.staging_dir(&req.transfer_id);
        if !st.exists() {
            return Err("staging 不存在（begin 未到达或已被清理）".into());
        }
        // LOW-7（四轮审计）：按 staging manifest 闸块序号与块
        // 大小——认证对端不再能写任意多/任意大块文件进 staging（磁盘填充
        // 面）。manifest 缺失（begin manifest 落盘前的窄窗口）诚实拒绝，
        // sender 重试即可。
        let manifest = read_staging_manifest(&st)
            .ok_or_else(|| "staging manifest 缺失（begin 未完成）".to_string())?;
        if req.seq >= manifest.chunk_count {
            return Err(format!(
                "块序号 {} 超出计划 {}（chunk_count）",
                req.seq, manifest.chunk_count
            ));
        }
        if data.len() > manifest.chunk_size {
            return Err(format!(
                "块大小 {} 超出计划 {}（chunk_size）",
                data.len(),
                manifest.chunk_size
            ));
        }
        // 块文件名固定宽度：字典序 = 数值序。原子写（唯一 tmp + rename）：
        // 裸 fs::write 中途崩溃会留下撕裂半块，被 begin 续传按「存在性」
        // 当已收永久跳过 → end 组装长度失配死循环。
        let path = st.join(format!("chunk_{:06}.bin", req.seq));
        nemesis_utils::file::write_file_atomic(&path.to_string_lossy(), &data, 0o644)
            .map_err(|e| format!("写 staging 块失败: {e}"))?;
        Ok(())
    }

    /// end：组装 staging → 逐文件 SHA-256 核验→ 落地 inbox → 更新
    /// 去重索引 → 清 staging → 触发落地回调。任何一步失败 = 诚实 Err
    /// （不 ACK，sender 保留本地重试；staging 保留供诊断/续传）。
    pub fn end(&self, transfer_id: &str) -> Result<TransferEndReply, String> {
        let st = self.staging_dir(transfer_id);
        if !st.exists() {
            // 幂等重放：staging 已清 = 该传输此前已成功落地（end ACK 丢失后
            // sender 重试 end）。`.done/` 标记保存了当时的成功回复——重放之，
            // 不然 sender 拿到 Err 会永远重试（outbox 零丢失语义的死锁）。
            let done = self
                .inbox_root
                .join(".done")
                .join(format!("{}.json", sanitize_transfer_id(transfer_id)));
            if let Ok(raw) = std::fs::read_to_string(&done)
                && let Ok(reply) = serde_json::from_str::<TransferEndReply>(&raw)
            {
                return Ok(reply);
            }
            return Err(format!("staging 不存在（transfer {transfer_id}）"));
        }
        let begin = read_staging_manifest(&st)
            .ok_or_else(|| format!("staging manifest 缺失（transfer {transfer_id}）"))?;

        // BUG-20261123-042 组装闸（见 MAX_ASSEMBLY_CHUNKS 推导）：在
        // plan_chunks 物化之前用算术式块数对账拒绝无界声明——0=不限体积
        // 护栏配置下本闸是组装面唯一绝对上界。
        let declared_chunks = chunk_count(&begin.files, begin.chunk_size);
        if declared_chunks > MAX_ASSEMBLY_CHUNKS {
            return Err(format!(
                "组装块数 {declared_chunks} 超上限 {MAX_ASSEMBLY_CHUNKS}（chunk_size 过小或清单异常）——请增大 chunk_size 后重传"
            ));
        }

        // 1. 组装 + 核验到临时 out/ 目录（载荷放 files/ 子层，manifest/回执
        //    在落地根——不污染 inbox，核验过了才落地）。
        let out = st.join("out");
        let files_root = out.join("files");
        crate::fsutil::remove_dir_all_resilient(&out);
        std::fs::create_dir_all(&files_root).map_err(|e| format!("创建 out 失败: {e}"))?;
        let plan = plan_chunks(&begin.files, begin.chunk_size);
        // 空文件（size=0）不产块，直接创建空文件（plan_chunks 契约）。
        for file in &begin.files {
            if file.size == 0 {
                let rel = safe_relative_path(&file.path)?;
                let dest = files_root.join(&rel);
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("创建目录 {}: {e}", parent.display()))?;
                }
                std::fs::write(&dest, b"").map_err(|e| format!("创建空文件 {}: {e}", file.path))?;
            }
        }
        for (seq, (file_idx, offset, len)) in plan.iter().enumerate() {
            let chunk_path = st.join(format!("chunk_{seq:06}.bin"));
            let data = std::fs::read(&chunk_path)
                .map_err(|e| format!("staging 块 {seq} 缺失或不可读: {e}"))?;
            if data.len() != *len {
                return Err(format!("块 {seq} 长度 {} ≠ 计划 {len}", data.len()));
            }
            let file = &begin.files[*file_idx];
            let rel = safe_relative_path(&file.path)?;
            let dest = files_root.join(&rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("创建目录 {}: {e}", parent.display()))?;
            }
            // 定长偏移写入（乱序块也能拼对——按计划位置落；truncate(false)
            // 显式声明保留已有字节，先到的后位块不被先到的前位块清掉）。
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&dest)
                .map_err(|e| format!("打开 {}: {e}", dest.display()))?;
            use std::io::{Seek, SeekFrom, Write};
            f.seek(SeekFrom::Start(*offset))
                .map_err(|e| format!("seek {}: {e}", dest.display()))?;
            f.write_all(&data)
                .map_err(|e| format!("写 {}: {e}", dest.display()))?;
        }
        // 2. 逐文件 SHA-256 核验（端到端完整性；流式读，不整文件进内存）。
        for file in &begin.files {
            let rel = safe_relative_path(&file.path)?;
            let (size, got) = sha256_file_streaming(&files_root.join(&rel))
                .map_err(|e| format!("组装后读 {} 失败: {e}", file.path))?;
            if size != file.size {
                return Err(format!(
                    "文件 {} 长度 {} ≠ manifest {}",
                    file.path, size, file.size
                ));
            }
            if got != file.sha256 {
                return Err(format!(
                    "文件 {} SHA-256 核验失败（期望 {} 实得 {got}）",
                    file.path, file.sha256
                ));
            }
        }
        // 3. 落地：inbox/<task_id>/（已存在则整体替换——同 task_id 新内容
        //    以最新为准）。含 files/ + manifest.json + landed.json 回执。
        // （三轮审计）：task_id 远端可控，落地目录名消毒
        // （与 begin 去重探针、nemesis-board dossier 读侧同源同函数），
        // 否则 `../` 可把暂存载荷改名落到 inbox 外任意路径。真实 uuid/
        // 单号 task_id 映射恒等，存量落地目录不受影响。
        let landed = self
            .inbox_root
            .join(crate::fsutil::safe_task_file_name(&begin.task_id));
        // 韧性删除（同 begin 侧，实现已提升 nemesis_utils::fsutil 共享）。
        if landed.exists()
            && let Err(e) = nemesis_utils::fsutil::remove_dir_all_retry(&landed)
            && landed.exists()
        {
            return Err(format!("清理旧收件目录失败: {e}"));
        }
        std::fs::create_dir_all(self.inbox_root.parent().unwrap_or(&landed))
            .map_err(|e| format!("创建 inbox 父目录失败: {e}"))?;
        if let Err(e) = std::fs::rename(&out, &landed) {
            // rename 失败（跨卷等）退化为 copy。
            if let Err(e2) = copy_dir_recursive(&out, &landed) {
                return Err(format!("落地失败: rename {e} / copy {e2}"));
            }
            crate::fsutil::remove_dir_all_resilient(&out);
        }
        // 落地内容镜像 manifest + 回执（审计：谁、何时、何指纹）。
        write_staging_manifest(&landed, &begin);
        let receipt = serde_json::json!({
            "transfer_id": transfer_id,
            "task_id": begin.task_id,
            "kind": begin.kind,
            "source_node": begin.source_node,
            "content_hash": begin.content_hash,
            "file_count": begin.files.len(),
            "total_bytes": begin.total_bytes,
            "landed_at": chrono::Local::now().to_rfc3339(),
        });
        // 横向同族：landed.json 是基线解包的 kind 探针，
        // 半截文件 = unpack_baseline 误判「空树基线」开跑（真实基线被丢）。
        // 原子写对齐全仓持久化纪律；序列化失败也诚实上抛不落空文件（横扫
        // 族 C 五轮，2026-11-06——空 landed.json 同样是「空树」假信号）。
        let receipt_json = serde_json::to_string_pretty(&receipt)
            .map_err(|e| format!("序列化 landed.json 失败: {e}——staging 保留，重试 end 将重落"))?;
        nemesis_utils::file::write_file_atomic(
            &landed.join("landed.json").to_string_lossy(),
            receipt_json.as_bytes(),
            0o644,
        )
        .map_err(|e| format!("写 landed.json 失败: {e}"))?;
        // 4. 去重索引更新 + 持久化。
        self.dedup.write().insert(
            begin.task_id.clone(),
            DedupEntry {
                content_hash: begin.content_hash.clone(),
                landed_at: chrono::Local::now().to_rfc3339(),
                file_count: begin.files.len(),
                total_bytes: begin.total_bytes,
            },
        );
        save_dedup(&self.inbox_root, &self.dedup.read());
        // 5. 幂等重放标记先行 + staging 清理殿后（横扫族 C 四轮，2026-11-06）：
        //    旧序先清 staging 再写标记且两步均静默——标记写失败 = staging 已
        //    清 + 无重放标记，sender 重试 end 恒 Err「staging 不存在」= 标记
        //    本要防的零丢失死锁换个入口复发；撕裂半截标记 json 同样让 replay
        //    解析失败（landed.json BUG-20261104-365 的横向同族）。改为：标记
        //    三步（目录/序列化/原子写）任一失败 → 保留 staging 诚实报错，
        //    sender 重试 end 全量重落（落地整体替换幂等）；标记成功才清
        //    staging——清理失败 resilient WARN 留痕，残留 staging 的重放仍走
        //    标记臂返回缓存回复，无害。
        let done_reply = TransferEndReply {
            status: "ok".into(),
            error: None,
            file_count: Some(begin.files.len()),
            total_bytes: Some(begin.total_bytes),
        };
        let done_dir = self.inbox_root.join(".done");
        std::fs::create_dir_all(&done_dir).map_err(|e| {
            format!("写幂等重放标记失败（.done 目录）: {e}——staging 保留，重试 end 将全量重落")
        })?;
        let done_json = serde_json::to_string(&done_reply).map_err(|e| {
            format!("写幂等重放标记失败（序列化）: {e}——staging 保留，重试 end 将全量重落")
        })?;
        nemesis_utils::file::write_file_atomic(
            &done_dir
                .join(format!("{}.json", sanitize_transfer_id(transfer_id)))
                .to_string_lossy(),
            done_json.as_bytes(),
            0o644,
        )
        .map_err(|e| format!("写幂等重放标记失败: {e}——staging 保留，重试 end 将全量重落"))?;
        let _ = crate::fsutil::remove_dir_all_resilient(&st);
        // 6. 落地回调（档案投影接线；失败不影响 ACK——数据已安全落地）。
        //    锁内 clone、锁外调用：回调慢/panic/重入
        //    都不持锁——持锁调回调会让回调内 set_* 重入死锁、panic 毒化锁。
        let cb = self
            .on_landed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(cb) = cb.as_ref() {
            cb(&begin.task_id, &landed);
        }
        Ok(done_reply)
    }

    /// worker→master 超限通知入口（诚实失败路径的 master 侧可见性）。
    pub fn note_overlimit(&self, req: &TransferOverlimit) {
        tracing::warn!(
            task_id = %req.task_id,
            total = req.total_bytes,
            limit = req.limit,
            "[Transfer] worker 报告传输超限（档案未回传）"
        );
        // 锁内 clone、锁外调用（理由见 begin 落地回调处）。
        let cb = self
            .on_overlimit
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(cb) = cb.as_ref() {
            cb(req);
        }
    }

    fn staging_dir(&self, transfer_id: &str) -> PathBuf {
        self.staging_root.join(sanitize_transfer_id(transfer_id))
    }

    /// inbox 根（sweep 复用：master 检查本地已收档案）。
    pub fn inbox_root(&self) -> &Path {
        &self.inbox_root
    }
}

/// transfer_id 安全化（目录名成分）。SAN-03/SAN-05：委托仓内单一真相源
/// 白名单消毒——旧实现无条件放行 `.`，`..` 作 transfer_id 会逃 staging
/// 一级目录；公共函数补点守卫 + 80 字符上限。对真实 uuid task id /
/// transfer id（alnum-_.）映射不变。outbox 条目目录名/发件箱 transfer_id
/// 同源复用（身份不漂移）。
pub fn sanitize_transfer_id(id: &str) -> String {
    if id.is_empty() {
        return "transfer".into();
    }
    nemesis_utils::sanitize::sanitize_path_segment(id)
}

/// begin 载荷校验：全部路径过围栏 + 总量/块计划一致 + 条数闸。
fn validate_manifest(req: &TransferBegin) -> Result<(), String> {
    if req.transfer_id.is_empty() || req.task_id.is_empty() {
        return Err("transfer_id/task_id 不能为空".into());
    }
    // files 条数闸——病态海量小文件的 begin JSON 可超
    // 16MiB 传输帧上限（直连 TCP 与桥接 ws 同为 MAX_FRAME_SIZE），到传输
    // 层才被拒时错误不可诊断（"帧过大"，无结构化指引）。上限推导：16MiB
    // ÷ ~160B/条 ≈ 10 万条安全余量；真实项目档案（源码树 + 执行记录）
    // 5 万条已极端。超闸 = 诚实拒绝 + 打包建议。
    if req.files.len() > MAX_MANIFEST_FILES {
        return Err(format!(
            "manifest 文件条目 {} 超上限 {MAX_MANIFEST_FILES}——病态海量小文件目录请先归档为单文件再传",
            req.files.len()
        ));
    }
    if req.chunk_size == 0 {
        return Err("chunk_size 必须为正".into());
    }
    let mut total = 0u64;
    for f in &req.files {
        safe_relative_path(&f.path)?;
        // F-NEW-2（四轮审计）：饱和加法——release 下旧 `+=`
        // 溢出回绕可让伪造总量绕过一致校验（debug 直接 panic，更糟）。
        // 回绕后 ≠ 声明总量 → 诚实拒绝；真实传输总量远离 u64 上界不触达。
        total = total.saturating_add(f.size);
    }
    if total != req.total_bytes {
        return Err(format!("manifest 总量 {total} ≠ 声明 {}", req.total_bytes));
    }
    let expect = chunk_count(&req.files, req.chunk_size);
    if expect != req.chunk_count {
        return Err(format!("块数 {expect} ≠ 声明 {}", req.chunk_count));
    }
    if req.content_hash.is_empty() {
        return Err("content_hash 不能为空".into());
    }
    // content_hash 必须与 files 清单一致（BUG-20261123-009）：去重键与
    // 确定性 transfer_id 全建立在此指纹上，远端可任意声明——只查非空
    // 等于防线开洞。同 task_id 换内容重传（worker 改进交付）声明旧
    // hash 可误命中 dedup 闸 → 新交付被「dedup」假命中挡死；重算清单
    // 指纹比对 = 零成本闭环（sender 侧 hash 本就是 content_hash(&files)
    // 的输出，恒过）。与 chunk_size 续传闸（begin resume）同族：协议
    // 不变式不能只靠 sender 自觉。
    let expect_hash = content_hash(&req.files);
    if expect_hash != req.content_hash {
        return Err(format!(
            "content_hash 与清单不一致（声明 {} 实算 {expect_hash}）",
            req.content_hash
        ));
    }
    Ok(())
}

fn staging_manifest_path(dir: &Path) -> PathBuf {
    dir.join("manifest.json")
}

fn write_staging_manifest(dir: &Path, begin: &TransferBegin) {
    // 横扫族 C 四轮（2026-11-06）：写失败 WARN 留痕不再静默——staging 侧缺
    // manifest 的后果已有诚实下游（块写入/end 读 None 拒绝），landed 侧是
    // 审计镜像，但两侧缺写入现在都该有迹可循。
    if let Err(e) = std::fs::create_dir_all(dir) {
        tracing::warn!(
            dir = %dir.display(),
            error = %e,
            "[transfer] staging manifest dir create failed"
        );
        return;
    }
    match serde_json::to_string_pretty(begin) {
        Ok(json) => {
            if let Err(e) = std::fs::write(staging_manifest_path(dir), json) {
                tracing::warn!(
                    dir = %dir.display(),
                    error = %e,
                    "[transfer] staging manifest write failed"
                );
            }
        }
        Err(e) => {
            tracing::warn!(
                dir = %dir.display(),
                error = %e,
                "[transfer] staging manifest serialize failed"
            );
        }
    }
}

fn read_staging_manifest(dir: &Path) -> Option<TransferBegin> {
    let raw = std::fs::read_to_string(staging_manifest_path(dir)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// 列出 staging 已收到的合法块序号（0..chunk_count 内）。合法性 = 文件
/// 在场**且长度与计划一致**——只看存在性会把崩溃撕裂的半块当「已收」，
/// sender 永久跳过 → end 组装长度失配死循环，直到 staging 被按龄清扫
/// （写入侧已改原子写，此处读侧双保险兜住存量/异源
/// 半块）。长度不符 = 不进 have，sender 重发覆盖自愈。
fn list_received_chunks(st: &Path, begin: &TransferBegin) -> Vec<usize> {
    // BUG-20261123-042：旧实现按**远端声明的** chunk_count 逐 seq stat——
    // 声明值只过 validate_manifest 的算术一致性对账（与 sizes/chunk_size
    // 自洽即可），绝对量不受体积护栏间接钳制：total=2GiB（护栏 `>` 恰好
    // 不拦）+ chunk_size=1（只查 `>0`）→ chunk_count=2^31，2.1e9 次
    // fs::metadata 全打在不存在的路径上 = begin 处理线程挂死数小时/次，
    // 同参数重发 begin 即可重复触发（0=不限护栏配置下上界 u64::MAX =
    // 永久挂死）。改为 read_dir 单遍枚举**实际落盘**的 chunk 文件——
    // O(已收块数)，工作集只由真实传输行为产生；对正常续传语义等价
    // （不存在的 seq 本来就不在 have 里；resume 要求同 content_hash+
    // chunk_size，计划一致，不存在声明外的合法 seq）。
    let mut have = Vec::new();
    let Ok(entries) = std::fs::read_dir(st) else {
        return have;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(seq) = name
            .strip_prefix("chunk_")
            .and_then(|s| s.strip_suffix(".bin"))
            .and_then(|s| s.parse::<usize>().ok())
        else {
            continue; // manifest.json 等非块文件/畸形名不进判定
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if Some(meta.len() as usize) == planned_chunk_len(&begin.files, begin.chunk_size, seq) {
            have.push(seq);
        }
    }
    have.sort_unstable(); // 升序对齐旧 `0..chunk_count` 顺序（协议形态不变）
    have
}

/// 递归复制目录（rename 跨卷退化路径；outbox 入队复制同源复用）。
pub fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    for entry in std::fs::read_dir(src).map_err(|e| format!("readdir {}: {e}", src.display()))? {
        let entry = entry.map_err(|e| format!("readdir entry: {e}"))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        // 链接一律不物化（BUG-20261126-093）：目录链接防环之外，文件链接
        // 此前「按内容照常拷贝」走 fs::copy 跟随目标——界外文件内容被吸进
        // 目的树并物化成普通文件，下游 diff/清单面（collect_dir_files /
        // diff_walk 均按 symlink_metadata 跳链接）无法再识别，界外敏感
        // 文件经变更集/基线档外泄。与 session_home 同款纪律：文件+目录
        // 链接一律 skip。
        let ft = entry
            .file_type()
            .map_err(|e| format!("entry type {}: {e}", from.display()))?;
        if ft.is_symlink() {
            continue;
        }
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)
                .map_err(|e| format!("copy {} → {}: {e}", from.display(), to.display()))?;
        }
    }
    Ok(())
}

/// 去重索引持久化（`.dedup.json`，tmp+rename 原子）。
fn save_dedup(inbox_root: &Path, dedup: &HashMap<String, DedupEntry>) {
    let path = inbox_root.join(".dedup.json");
    let Ok(json) = serde_json::to_string_pretty(dedup) else {
        return;
    };
    // 委托唯一临时名权威 helper（固定 `.dedup.json.tmp`
    // 并发互踩；失败静默容忍语义保留）。
    let _ = nemesis_utils::file::write_file_atomic(&path.to_string_lossy(), json.as_bytes(), 0o644);
}

fn load_dedup(inbox_root: &Path) -> HashMap<String, DedupEntry> {
    let path = inbox_root.join(".dedup.json");
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;

// 覆盖率补充批次：围栏剩余面 / begin staging 失败臂 / end 幂等重放 +
// 块长·SHA 不符 + 落地替换失败 / validate_manifest 三态 / collect 排除。
#[cfg(test)]
mod cov_tests;
