//! Logs handler — 17 commands for the Logs Dashboard.
//!
//! Reads from four on-disk data sources:
//! - `request_logs/{ts}_{rand}/` (markdown + raw.json files per LLM call)
//! - `cluster_logs/{device}/{ts_ms}_{task_id}/` (same format, per cluster task)
//! - `security_logs/security_audit_YYYY-MM-DD.log` (pipe-delimited audit events)
//! - `security_chain/audit_chain.jsonl` (+ rotations) (integrity chain, optional; BUG-6 存储独立化——原在 security_logs/)
//! - EpisodicStore (JSONL conversation episodes, via MemoryManager)
//!
//! All commands are pure read-only IO. No mutation of state.

use crate::handlers::require_workspace;
use crate::ws_router::{ModuleHandler, RequestContext};
use chrono::NaiveDateTime;
use nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX;
#[cfg(feature = "security")]
use nemesis_security::integrity::AuditEvent;
// 无 feature 门：下方目录 helper（request/cluster/security/session/boundary）
// 全部无门控使用 Path/PathBuf——门在导入上会让无 security 构建炸出 46 错
// 级联（2026-11-02 Windows 分片实录：Linux 带 security 绿、Windows 裸 feature 红）。
use std::path::{Path, PathBuf};

pub struct LogsHandler;

#[async_trait::async_trait]
impl ModuleHandler for LogsHandler {
    fn module_name(&self) -> &str {
        "logs"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "requests",
            "request_detail",
            "cluster_task_list",
            "cluster_task_detail",
            "security",
            "chain_list",
            "chain_verify",
            "session_list",
            "session_detail",
            "session_usage",
            "injection_summary",
            "replay_verify",
            "spill_status",
            "spill_cleanup",
            "history_search",
            "history_reindex",
            "usage",
        ]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?;
        // BUG-20261106-024：本 handler 的列表/详情命令全是同步全量扫描
        // （目录树 walk + 逐文件读 + 逐行 JSON parse / SHA-256 重算），
        // 直跑 tokio worker 会占住 worker（BUG-20261102-302 同族——该轮
        // 横向排查只扫了 read_chat_log/scan_session_logs 调用点，本文件
        // 其余命令不在其范围）。spawn_blocking 移出，session_list 同款
        // 纪律。重活一律 `LogsHandler.<cmd>`（unit struct 无状态，与
        // self 等价）；session_usage 的 data_store 点查（有索引）不在此列。
        match cmd {
            "requests" => {
                let limit = opt_u64(&data, "limit", 50);
                let offset = opt_u64(&data, "offset", 0);
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || LogsHandler.requests(&ws, limit, offset))
                    .await
                    .map_err(|e| format!("logs.requests task join failed: {e}"))?
            }
            "request_detail" => {
                let data = data.ok_or("missing data")?;
                let id = crate::handlers::get_str(&data, "id")
                    .or_else(|_| crate::handlers::get_str(&data, "session"))?;
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || LogsHandler.request_detail(&ws, &id))
                    .await
                    .map_err(|e| format!("logs.request_detail task join failed: {e}"))?
            }
            "cluster_task_list" => {
                let limit = opt_u64(&data, "limit", 50);
                let offset = opt_u64(&data, "offset", 0);
                let device_filter = data
                    .as_ref()
                    .and_then(|d| d.get("device_id"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                // local_node_id 只碰 ctx（便宜），先取再进阻塞线程。
                let local = local_node_id(ctx);
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || {
                    LogsHandler.cluster_task_list(local, &ws, limit, offset, device_filter)
                })
                .await
                .map_err(|e| format!("logs.cluster_task_list task join failed: {e}"))?
            }
            "cluster_task_detail" => {
                let data = data.ok_or("missing data")?;
                let task_id = crate::handlers::get_str(&data, "task_id")?;
                let perspective = data
                    .get("perspective")
                    .and_then(|v| v.as_str())
                    .unwrap_or("self")
                    .to_string();
                let local = local_node_id(ctx);
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || {
                    LogsHandler.cluster_task_detail(local, &ws, &task_id, &perspective)
                })
                .await
                .map_err(|e| format!("logs.cluster_task_detail task join failed: {e}"))?
            }
            "security" => {
                let limit = opt_u64(&data, "limit", 50);
                let offset = opt_u64(&data, "offset", 0);
                let risk_level = data
                    .as_ref()
                    .and_then(|d| d.get("risk_level"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || {
                    LogsHandler.security(&ws, limit, offset, risk_level.as_deref())
                })
                .await
                .map_err(|e| format!("logs.security task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "chain_list" => {
                let limit = opt_u64(&data, "limit", 100);
                let offset = opt_u64(&data, "offset", 0);
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || LogsHandler.chain_list(&ws, limit, offset))
                    .await
                    .map_err(|e| format!("logs.chain_list task join failed: {e}"))?
            }
            #[cfg(feature = "security")]
            "chain_verify" => {
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || LogsHandler.chain_verify(&ws))
                    .await
                    .map_err(|e| format!("logs.chain_verify task join failed: {e}"))?
            }
            "session_list" => {
                let limit = opt_u64(&data, "limit", 50);
                let offset = opt_u64(&data, "offset", 0);
                let query = data
                    .as_ref()
                    .and_then(|d| d.get("query"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                self.session_list(ctx, workspace, query, limit, offset)
                    .await
            }
            "session_detail" => {
                let data = data.ok_or("missing data")?;
                let session = crate::handlers::get_str(&data, "session")?;
                self.session_detail(ctx, workspace, &session).await
            }
            // （2026-09-05） 单会话用量聚合（tokens/cost）。`session_key`
            // 优先（精确键直查）；否则 `session_id`（sid 或 chat_log stem）
            // 按 [`session_usage_key`] 构造。消费方：ChatPanel 头部常驻条。
            "session_usage" => {
                let data = data.ok_or("missing data")?;
                let session_key = data
                    .get("session_key")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let session_id = data
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                self.session_usage(ctx, session_id, session_key.as_deref())
            }
            // injection-ledger visibility. `injection_summary`
            // aggregates the session's projection ledger (sources/positions,
            // NO raw content); `replay_verify` runs the byte-exact round
            // replay against the recorded raw request. Both depend only on
            // nemesis-agent (non-optional) — no feature gate.
            "injection_summary" => {
                let data = data.ok_or("missing data")?;
                let session = crate::handlers::get_str(&data, "session")?;
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || LogsHandler.injection_summary(&ws, &session))
                    .await
                    .map_err(|e| format!("logs.injection_summary task join failed: {e}"))?
            }
            "replay_verify" => {
                let data = data.ok_or("missing data")?;
                let session = crate::handlers::get_str(&data, "session")?;
                let round = data
                    .get("round")
                    .and_then(|v| v.as_u64())
                    .ok_or("round is required")? as usize;
                let request_id = data
                    .get("request_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                // trace_id 消歧同号轮（round 每回合从 1 重来；省略 = 最新命中）。
                let trace_id = data
                    .get("trace_id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                // store 解析只碰 ctx（便宜），重活（台账读 + 指纹扫 200 目录
                // + 逐字节比对）移阻塞线程。
                let store = replay_store_from_ctx(ctx)?;
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || {
                    LogsHandler.replay_verify(
                        store,
                        &ws,
                        &session,
                        round,
                        request_id.as_deref(),
                        trace_id.as_deref(),
                    )
                })
                .await
                .map_err(|e| format!("logs.replay_verify task join failed: {e}"))?
            }
            // spill 状态卡。`spill_status` 只读聚合 spill 树（文件数/
            // 字节/最老 mtime + 保留天数配置）；`spill_cleanup` 按配置保留
            // 期立即清理一次并返回删除数。依赖仅 nemesis-agent（非可选）。
            "spill_status" => {
                let (root, homes) = Self::spill_roots_for(ctx)
                    .ok_or_else(|| "cannot resolve spill root (no home)".to_string())?;
                tokio::task::spawn_blocking(move || LogsHandler.spill_status(&root, &homes))
                    .await
                    .map_err(|e| format!("logs.spill_status task join failed: {e}"))?
            }
            "spill_cleanup" => {
                let (root, homes) = Self::spill_roots_for(ctx)
                    .ok_or_else(|| "cannot resolve spill root (no home)".to_string())?;
                tokio::task::spawn_blocking(move || LogsHandler.spill_cleanup(&root, &homes))
                    .await
                    .map_err(|e| format!("logs.spill_cleanup task join failed: {e}"))?
            }
            // cross-session full-text search over session_logs.
            // Fresh-first: the mtime-incremental reindex runs before the
            // query so newly appended messages are findable (the FTS arm
            // does not fall back to a linear scan on an empty-but-stale
            // index). nemesis-agent is a non-optional dependency — no
            // feature gate needed.
            "history_search" => {
                let data = data.ok_or("missing data")?;
                let query = crate::handlers::get_str(&data, "query")?;
                if query.trim().is_empty() {
                    return Err("query must not be empty".to_string());
                }
                let limit = opt_u64(&Some(data), "limit", 20);
                tokio::task::spawn_blocking(move || LogsHandler.history_search(&query, limit))
                    .await
                    .map_err(|e| format!("logs.history_search task join failed: {e}"))?
            }
            "history_reindex" => tokio::task::spawn_blocking(move || LogsHandler.history_reindex())
                .await
                .map_err(|e| format!("logs.history_reindex task join failed: {e}"))?,
            // C（2026-11-22 批二）：十八族日志占用统计（数据治理 TAB 占用
            // 条）。on-demand 递归游走，request_logs 675MB 级单次打开可接受
            // ——重活移阻塞线程（本文件顶部纪律）。
            "usage" => {
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || LogsHandler.usage(&ws))
                    .await
                    .map_err(|e| format!("logs.usage task join failed: {e}"))?
            }
            _ => Err(format!("unknown command: logs.{}", cmd)),
        }
    }
}

// ---------------------------------------------------------------------------
// Path helpers
// ---------------------------------------------------------------------------

fn opt_u64(data: &Option<serde_json::Value>, field: &str, default: usize) -> usize {
    data.as_ref()
        .and_then(|d| d.get(field))
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(default)
}

/// 递归统计一棵目录树（bytes = 文件字节合计，entries = 文件件数；目录
/// 本身不计数）。显式栈（族树最深三层，栈仅防患）；条目不可读 = 诚实
/// 跳过（usage 是尽力而为的统计面，不反向报错）。
fn walk_dir_stats(path: &Path) -> (u64, u64) {
    let mut bytes = 0u64;
    let mut entries = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            match entry.file_type() {
                Ok(ft) if ft.is_dir() => stack.push(p),
                Ok(ft) if ft.is_file() => {
                    if let Ok(md) = entry.metadata() {
                        bytes += md.len();
                        entries += 1;
                    }
                }
                _ => {}
            }
        }
    }
    (bytes, entries)
}

/// 单文件统计（heartbeat 形态）：在场文件 =（size, 1）；缺席/非文件 = 0/0。
fn file_stats(path: &Path) -> (u64, u64) {
    match std::fs::metadata(path) {
        Ok(md) if md.is_file() => (md.len(), 1),
        _ => (0, 0),
    }
}

fn request_log_dir(workspace: &str) -> PathBuf {
    PathBuf::from(workspace).join("logs/request_logs")
}

/// v3 批次 3安全网一级目录名（写侧 request_logger observer 路由
/// 单点落位：不可解析归属的报文进 `request_logs/_no_session/{ts}_{rand}
/// [_tag]/`）。读侧（`requests`/`request_detail`）用同一常量拼路径，id
/// 以 `_no_session/{name}` 前缀编码 round-trip。
const NO_SESSION_DIR: &str = "_no_session";

fn cluster_log_dir(workspace: &str) -> PathBuf {
    // 路径唯一真相源 = nemesis-path（写方 observer 与本读方共用拼接点）。
    nemesis_path::resolve_cluster_logs_dir_in_workspace(Path::new(workspace))
}

fn security_log_dir(workspace: &str) -> PathBuf {
    nemesis_path::resolve_audit_log_dir_in_workspace(Path::new(workspace))
}

fn session_log_dir(workspace: &str) -> PathBuf {
    nemesis_path::resolve_session_logs_dir_in_workspace(Path::new(workspace))
}

/// 无锚 legacy 大桶启动归档（2026-12-04 根修配套，幂等）。
///
/// 无锚 chat.send 已在 websocket_handler 读循环守卫拒绝（`is_unanchored_chat_send`
/// ——web 聊天面「身份是持久化对话的代价」，协议噪音不再物化进共享大桶）；
/// 历史遗留的 `agent_main_session_legacy.jsonl`（+ `.meta.json` sidecar）在此
/// 一次性改名移出会话命名空间（`.bak` 后缀，scan 只枚举 `*.jsonl`、meta 锚
/// 只认 `*.meta.json` 后缀，两者都不再命中），列表/详情/历史读不再发现它，
/// 文件本体保留可查。目标已存在时不动（绝不覆盖）。best-effort：失败只
/// warn 不阻塞网关启动（旧文件残留 = 旧形态，不影响新语义）。
pub fn archive_unanchored_legacy_bucket(workspace: &str) {
    let dir = session_log_dir(workspace);
    for name in [
        "agent_main_session_legacy.jsonl",
        "agent_main_session_legacy.meta.json",
    ] {
        let src = dir.join(name);
        if !src.is_file() {
            continue;
        }
        let dst = dir.join(format!("{name}.bak"));
        if dst.exists() {
            tracing::warn!(
                "[session_logs] legacy bucket archive skipped: {} already exists",
                dst.display()
            );
            continue;
        }
        match std::fs::rename(&src, &dst) {
            Ok(()) => tracing::info!(
                "[session_logs] legacy unanchored bucket archived: {} -> {}",
                src.display(),
                dst.display()
            ),
            Err(e) => tracing::warn!(
                error = %e,
                "[session_logs] legacy bucket archive failed: {}",
                src.display()
            ),
        }
    }
}

/// 树内会话 home 固定文件名（真相源 `nemesis-agent::chat_log::home_files`；
/// nemesis-web 不依赖 agent crate 内部模块，字面量与对齐测试钉住）。
const CHAT_LOG_FILE: &str = "chat_log.jsonl";
const REPLAY_FILE: &str = "replay.jsonl";

/// v3（批次 1 (h)）双根读面解析：会话记录文件（chat_log / replay 台账）
/// 的存在感知路径。树内优先（树内是读面真相 first_existing 同口径；存量
/// 双残留时平面是旧残留）；meta 锚（`session_log_dir/{stem}.meta.json`，
/// 锚恒平面位）带 home_agent_id + home_type 才可解析树内臂；锚缺失 /
/// 字段非法 / 树内文件未物化 → 平面旧位（存量会话字节不变语义）。
/// id 段经 `sanitize_agent_id` 白名单（`resolve_typed_agent_home_in_workspace`
/// 内联），路径逃逸零暴露面；session 入参过 `sanitize_session_key`
/// 白名单消毒（SAN-05）。
///
/// BUG-20261206-076 裸 sid 归一共享核：仅当 session 为裸形（无冒号、无
/// `agent_main_session_` 前缀）、裸形在盘缺席（meta 缺席，且——有平面面时
/// ——平面记录缺席），而 web 前缀形在盘（meta 或平面任一命中）时返回补
/// 前缀的有效 stem；其余形态一律 None（调用方回落原消毒 stem）。`flat_probe`
/// 是无锚 legacy 会话的平面探测面（目录 + 文件名后缀），纯 meta 面调用方
/// 传 None。非 web 会话 stem（telegram_* 等）裸形即正确定位 = 永不进本臂，
/// 零回归；双双缺席维持诚实缺席。
fn heal_bare_session_stem(
    sess_dir: &Path,
    session: &str,
    flat_probe: Option<(&Path, &str)>,
) -> Option<String> {
    if session.contains(':') || session.starts_with("agent_main_session_") {
        return None;
    }
    let stem = sanitize_session_key(session);
    let bare_absent = !sess_dir.join(format!("{stem}.meta.json")).is_file()
        && flat_probe.is_none_or(|(dir, suffix)| !dir.join(format!("{stem}{suffix}")).is_file());
    if !bare_absent {
        return None;
    }
    let prefixed = format!("agent_main_session_{session}");
    let pstem = sanitize_session_key(&prefixed);
    let hit = sess_dir.join(format!("{pstem}.meta.json")).is_file()
        || flat_probe.is_some_and(|(dir, suffix)| dir.join(format!("{pstem}{suffix}")).is_file());
    hit.then_some(pstem)
}

/// BUG-20261206-076 裸 sid 归一：logs 族三命令（session_detail /
/// injection_summary / replay_verify）的 `session` 入参存在三形态——stem、
/// 冒号 session_key、裸 sid（sessions.create/sessions.list 语义）。同族
/// session_usage_key / sessions.llm_logs / request_detail 早已双形态兼容，
/// 本族三命令漂离：裸 sid 静默落「空消息/无台账」（消毒后 stem 对不上盘上
/// 前缀 stem → 锚+平面双缺席）而非归一命中。归一走 [`heal_bare_session_stem`]
/// 共享核（replay_verify 的报文目录臂 `resolve_session_llm_dir` 同根因位点
/// 一并接入）。`flat_suffix` 由调用方传文件名后缀（`".jsonl"` /
/// `".replay.jsonl"`），平面名以有效 stem（归一后）在本函数内合成——归一
/// 必须同时作用于锚臂与平面臂（legacy 会话无 meta 只有平面文件，裸 sid
/// 也要能对上）。
fn resolve_session_record_file(
    workspace: &str,
    session: &str,
    tree_file: &str,
    flat_dir: &Path,
    flat_suffix: &str,
) -> PathBuf {
    let sess_dir = session_log_dir(workspace);
    let stem_eff = heal_bare_session_stem(&sess_dir, session, Some((flat_dir, flat_suffix)))
        .unwrap_or_else(|| sanitize_session_key(session));
    let meta = sess_dir.join(format!("{stem_eff}.meta.json"));
    if let Ok(data) = std::fs::read_to_string(&meta)
        && let Ok(v) = serde_json::from_str::<serde_json::Value>(&data)
    {
        let id = v
            .get("home_agent_id")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty());
        let t = v
            .get("home_type")
            .and_then(|x| x.as_str())
            .filter(|t| nemesis_path::session_kind::is_valid_type_segment(t));
        if let (Some(id), Some(t)) = (id, t) {
            let tree = nemesis_path::resolve_typed_agent_home_in_workspace(
                Path::new(workspace),
                Some(t),
                id,
            )
            .join(tree_file);
            if tree.is_file() {
                return tree;
            }
        }
    }
    flat_dir.join(format!("{stem_eff}{flat_suffix}"))
}

/// v3 批次 3读侧：会话报文轮目录根 = meta 锚解析的会话 `home/llm`；
/// 树内定形（id+home_type 双全）走树内位，存量绑定（只有 id，拍板 4）走
/// 扁平位——写侧 `resolve_llm_log_dir` 同源两形态（BUG-20261204-031：
/// 本地复抄此前漏掉扁平臂，存量绑定报文 no_recording 误报）。未绑定 /
/// 锚非法返回 None——其报文落 `request_logs/_no_session/` 安全网，由调用
/// 方在 request_logs 侧扫描。不委派 agent 侧解析器：其 meta 读取绑定
/// 进程级 path 单例，本读面面向显式 workspace 参数。id 形态校验对齐
/// `nemesis_path::is_controlled_home_id` 单一真相源；id 段再经
/// `sanitize_agent_id` 内联白名单（resolve_typed_agent_home_in_workspace）。
fn resolve_session_llm_dir(workspace: &str, session: &str) -> Option<PathBuf> {
    // BUG-20261206-076：replay_verify 报文目录臂的第二处 session→路径解析
    // 点，裸 sid 同样要过归一共享核（只 meta 面，无平面探测）——台账臂命中
    // 而本臂缺席会把可重放轮误判成 no_recording。
    let sess_dir = session_log_dir(workspace);
    let stem = heal_bare_session_stem(&sess_dir, session, None)
        .unwrap_or_else(|| sanitize_session_key(session));
    let meta = sess_dir.join(format!("{stem}.meta.json"));
    let data = std::fs::read_to_string(&meta).ok()?;
    let v = serde_json::from_str::<serde_json::Value>(&data).ok()?;
    let id = v
        .get("home_agent_id")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty() && nemesis_path::is_controlled_home_id(s))?;
    let t = v
        .get("home_type")
        .and_then(|x| x.as_str())
        .filter(|t| nemesis_path::session_kind::is_valid_type_segment(t));
    let dir = nemesis_path::resolve_typed_agent_home_in_workspace(Path::new(workspace), t, id)
        .join("llm");
    dir.is_dir().then_some(dir)
}

/// replay-ledger sidecar dir (`<workspace>/logs/boundary`)，与
/// `PathManager::boundary_events_dir` 同经 nemesis-path 唯一拼接点，
/// 由 handler 的 workspace 派生（测试不依赖全局 path manager）。
fn boundary_dir(workspace: &str) -> PathBuf {
    nemesis_path::resolve_boundary_events_dir_in_workspace(Path::new(workspace))
}

/// Read all lines of a JSONL file as JSON values; malformed/blank lines skipped.
fn read_jsonl_lines(path: &Path) -> Vec<serde_json::Value> {
    use std::io::{BufRead, BufReader};
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        // 静态加密：信封行先解密再 parse（明文行零拷贝放行；DEK 取不到
        // / 篡改行按原串放行由 parse 失败跳过——与 agent 侧读纪律同源）。
        let line = nemesis_utils::storage_enc::decrypt_line(&line);
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(t) {
            out.push(v);
        }
    }
    out
}

/// v3 树内会话 chat_log 目标（批次 1 (h)）：`(树内 jsonl 路径, 平面消毒
/// stem)`。枚举源 = 平面 meta 侧车（锚恒平面位——锚必须落在不知道树的
/// 位置才可发现，v3 鸡生蛋锚点纪律）：`{safe}.meta.json` 锚字段
/// （home_agent_id + home_type）齐全且合法才产出目标；树内 jsonl 未物化
/// （meta 只有锚、无记录）跳过。id 段经 `sanitize_agent_id` 白名单（
/// `resolve_typed_agent_home_in_workspace` 内联），路径逃逸零暴露面。
/// 树内文件名固定 `chat_log.jsonl`（[`CHAT_LOG_FILE`]，真相源
/// `nemesis-agent::chat_log::home_files::CHAT_LOG`）。
fn tree_chat_log_targets(workspace: &str, dir: &Path) -> Result<Vec<(PathBuf, String)>, String> {
    // BUG-20261227-077：条目/目录错误 loud（发现面合同——meta 侧车读失败
    // 会让树内会话从列表无声消失）；只有目录不存在才容忍为空（新工作区）。
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "read session meta dir {}: {}（只有目录不存在才容忍为空）",
                dir.display(),
                e
            ));
        }
    };
    let ws = Path::new(workspace);
    let mut out = Vec::new();
    for ent in rd {
        let ent =
            ent.map_err(|e| format!("read session meta entry in {}: {}", dir.display(), e))?;
        let name = match ent.file_name().into_string() {
            Ok(n) => n,
            Err(_) => continue,
        };
        let Some(stem) = name.strip_suffix(".meta.json") else {
            continue;
        };
        let Ok(data) = std::fs::read_to_string(ent.path()) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) else {
            continue;
        };
        let Some(id) = v
            .get("home_agent_id")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(t) = v
            .get("home_type")
            .and_then(|x| x.as_str())
            .filter(|t| nemesis_path::session_kind::is_valid_type_segment(t))
        else {
            continue;
        };
        let jsonl = nemesis_path::resolve_typed_agent_home_in_workspace(ws, Some(t), id)
            .join(CHAT_LOG_FILE);
        if jsonl.is_file() {
            out.push((jsonl, stem.to_string()));
        }
    }
    Ok(out)
}

/// 单会话列表条目构建（scan_session_logs 平面/树内两臂共用，批次 1 (h)
/// 提取）。`jsonl` = 内容真相文件（读行）；`meta_jsonl` = meta 侧车推导
/// 基准（六个 read_meta_* 助手以 with_extension 派生 `{stem}.meta.json`
/// ——meta 恒平面位，树内臂传「虚拟平面 jsonl 路径」即命中）。None =
/// 零行文件（不进列表，平面/树内同口径）。
fn build_session_entry(
    dir: &Path,
    jsonl: &Path,
    meta_jsonl: &Path,
    id: &str,
) -> Option<serde_json::Value> {
    let lines = read_jsonl_lines(jsonl);
    if lines.is_empty() {
        return None;
    }
    let first = &lines[0];
    let last = lines.last().unwrap();
    let channel = id.split(['_', ':']).next().unwrap_or(id).to_string();
    let first_message = first["content"]
        .as_str()
        .unwrap_or("")
        .chars()
        .take(100)
        .collect::<String>();
    // User-editable title from sidecar meta ({stem}.meta.json); falls back
    // to firstMessage when absent.
    let title = read_meta_title(meta_jsonl).unwrap_or_else(|| first_message.clone());
    // Real agent session_key. chat_log stores `:` as `_` in the filename,
    // and sanitize_session_id keeps `_`, so a naive global replace would
    // corrupt sids that legitimately contain underscores. Web conversations
    // use the fixed prefix `agent_main_session_` → reconstruct only that
    // prefix; fall back to naive restore for non-web sessions.
    let session_key = if let Some(rest) = id.strip_prefix("agent_main_session_") {
        format!("{}{}", WEB_SESSION_KEY_PREFIX, rest)
    } else {
        id.replace('_', ":")
    };
    let mut entry = serde_json::json!({
        "id": id,
        "session_key": session_key,
        "channel": channel,
        "startTime": first["timestamp"].as_str().unwrap_or(""),
        "lastTime": last["timestamp"].as_str().unwrap_or(""),
        "messageCount": lines.len(),
        "model": "",
        "title": title,
        "firstMessage": first_message,
        "triggerCluster": false,
        "messages": [],
    });
    // (2026-09-05): fork 血缘回填（sidecar meta 的 parent/forked_at_turn，
    // fork_session 成功路径写入）。父会话标题就地解析一次（父已删/无 meta
    // 时缺省——前端回退显示 parent key）。meta 恒平面位：父标题一律经平面
    // 侧车读（树内父会话同式命中）。
    let (parent, forked_at) = read_meta_lineage(meta_jsonl);
    if let Some(p) = parent {
        entry["parent"] = serde_json::Value::String(p.clone());
        let parent_meta_jsonl = dir.join(format!("{}.jsonl", sanitize_session_key(&p)));
        if let Some(pt) = read_meta_title(&parent_meta_jsonl) {
            entry["parentTitle"] = serde_json::Value::String(pt);
        }
    }
    if let Some(t) = forked_at {
        entry["forkedAtTurn"] = serde_json::Value::from(t);
    }
    // L6++（2026-09-08）：项目归属回填（sidecar meta 的 project_id/
    // project_path，sessions.create / fork 继承写入）。前端以
    // projects.list 联结显示名（注册表在 nemesisbot，后端不解析名字）。
    // 无绑定的条目不加字段（对话组会话零增量）。
    let (project_id, project_path) = read_meta_project(meta_jsonl);
    if let Some(pid) = project_id {
        entry["projectId"] = serde_json::Value::String(pid);
    }
    if let Some(pp) = project_path {
        entry["projectPath"] = serde_json::Value::String(pp);
    }
    // （2026-09-11） 未送达 assistant 回复数（sidecar meta）。0 不加
    // 字段（对话组会话零增量）——前端以此渲染未读徽标。
    let undelivered = read_meta_undelivered(meta_jsonl);
    if undelivered > 0 {
        entry["undelivered"] = serde_json::Value::from(undelivered);
    }
    // 谱系扩展字段（sidecar meta 一次读全取）。分叉缘由
    // （fork 端点 reason 入参）、最近一次回退记录、分支摘要预览（~160
    // chars 截断——列表行不扛全文，注入全文在 agent 侧 meta 真相源）。
    // 无字段不加 = 老会话/无谱系事实零增量。
    let (fork_reason, last_rewind, branch_summary) = read_meta_lineage_ext(meta_jsonl);
    if let Some(r) = fork_reason {
        entry["forkReason"] = serde_json::Value::String(r);
    }
    if let Some(lr) = last_rewind {
        entry["lastRewind"] = lr;
    }
    if let Some(bs) = branch_summary {
        let preview: String = bs.chars().take(160).collect();
        entry["branchSummaryPreview"] = serde_json::Value::String(preview);
    }
    // （2026-10-18 snooze） 暂停到点（sidecar meta）。无字段不加 =
    // 未暂停会话零增量——前端据此灰显 + ⏰ 到期徽标；note 跟随投影
    // （tooltip 展示）。
    if let Some((snoozed_until, snooze_note)) = read_meta_snooze(meta_jsonl) {
        entry["snoozedUntil"] = serde_json::Value::String(snoozed_until);
        if let Some(note) = snooze_note {
            entry["snoozeNote"] = serde_json::Value::String(note);
        }
    }
    Some(entry)
}

/// Scan session_logs/*.jsonl + v3 树内 chat_log（批次 1 (h) 双根聚合）on
/// disk → one summary entry per file (messages are loaded on demand by
/// `session_detail`). This is the file-based source that does NOT depend on
/// the memory manager, so the dashboard's "对话历史" tab works even when
/// enhanced memory is disabled (ONNX unavailable). Each file's lines are
/// `{role, content, timestamp}` written by `chat_log::append_chat_log`.
pub fn scan_session_logs(workspace: &str) -> Result<Vec<serde_json::Value>, String> {
    // NOTE: also reused by `handlers::sessions` (Dashboard multi-session list).
    let dir = session_log_dir(workspace);
    // BUG-20261227-077：条目/目录错误 loud（发现面合同——读失败伪装空 =
    // 会话从对话历史/侧栏无声消失）；只有目录不存在才容忍为空（新工作区）。
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "read session logs dir {}: {}（只有目录不存在才容忍为空）",
                dir.display(),
                e
            ));
        }
    };
    // v3 双根聚合：树内目标先取（同 stem 双残留时平面条目让位——树内是
    // 读面真相 first_existing 树内优先，列表面同口径）。
    let tree = tree_chat_log_targets(workspace, &dir)?;
    let tree_stems: std::collections::HashSet<&str> =
        tree.iter().map(|(_, s)| s.as_str()).collect();
    let mut sessions = Vec::new();
    for ent in entries {
        let ent =
            ent.map_err(|e| format!("read session logs entry in {}: {}", dir.display(), e))?;
        let path = ent.path();
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let id = match path.file_stem().and_then(|s| s.to_str()) {
            Some(s) => s.to_string(),
            None => continue,
        };
        if tree_stems.contains(id.as_str()) {
            continue;
        }
        if let Some(e) = build_session_entry(&dir, &path, &path, &id) {
            sessions.push(e);
        }
    }
    // 树内臂：meta 六读助手传「虚拟平面 jsonl 路径」（`{stem}.jsonl` 的
    // with_extension 派生 = meta 恒平面位）。
    for (jsonl, stem) in &tree {
        let meta_jsonl = dir.join(format!("{stem}.jsonl"));
        if let Some(e) = build_session_entry(&dir, jsonl, &meta_jsonl, stem) {
            sessions.push(e);
        }
    }
    // 祖先链补全（一次后处理遍历）。把带 `parent` 的条目升格成
    // 完整 lineage 组合视图：{parent_session_id, fork_point_seq, reason,
    // ancestors: [{id, title}...]}——真相源仍是 meta 的平面字段（parent/
    // forked_at_turn/fork_reason），此处只投影不落盘（无嵌套重复记账）。
    // 链上游沿 parent 逐级上溯：stem id → (title, parent) 的 owned 快照
    // 建索引（避免借用冲突），seen 集防环，深度帽 8 防病态长链。跨列表
    // 边界（父会话已被删除）时链在上游断掉——诚实截断， ancestors 就近
    // 收尾。
    let nodes: std::collections::HashMap<String, (String, Option<String>)> = sessions
        .iter()
        .map(|s| {
            (
                s["id"].as_str().unwrap_or("").to_string(),
                (
                    s["title"].as_str().unwrap_or("").to_string(),
                    s["parent"].as_str().map(String::from),
                ),
            )
        })
        .collect();
    for entry in sessions.iter_mut() {
        let Some(parent_key) = entry["parent"].as_str().map(String::from) else {
            continue;
        };
        let mut ancestors: Vec<serde_json::Value> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        seen.insert(entry["id"].as_str().unwrap_or("").to_string());
        let mut cur = sanitize_session_key(&parent_key);
        while !cur.is_empty() && ancestors.len() < 8 && seen.insert(cur.clone()) {
            let Some((title, next_parent)) = nodes.get(&cur) else {
                break;
            };
            ancestors.push(serde_json::json!({ "id": cur, "title": title }));
            match next_parent.clone() {
                Some(p) => cur = sanitize_session_key(&p),
                None => break,
            }
        }
        entry["lineage"] = serde_json::json!({
            "parent_session_id": parent_key,
            "fork_point_seq": entry["forkedAtTurn"],
            "reason": entry
                .get("forkReason")
                .and_then(|r| r.as_str())
                .unwrap_or("fork"),
            "ancestors": ancestors,
        });
    }
    // BUG-20261102-325：会话列表确定性 + 最近活跃优先。read_dir 顺序是平台
    // 实现细节（NTFS 字典序 vs ext4 哈希序），前端侧栏「组内保持原排序」
    // 直接消费此序——无排序 = ext4 上每次启动列表漂移，且与新建会话乐观行
    // unshift 置顶（最近在前）语义矛盾。排序键与破平规则见
    // [`session_recency_cmp`]（BUG-20261116-011 起与 logs.session_list
    // 收尾重排共用同一实现——此前 session_list 重排用裸字典序，正是本条
    // 注释记录的错压形态）。
    sessions.sort_by(session_recency_cmp);
    Ok(sessions)
}

/// 会话 lastTime 排序键（BUG-20261102-325 纪律单一真相源）。lastTime 是
/// Local offset RFC3339 且 chrono 秒内小数位自适应（`22+08:00` 裸字典序
/// 会错压 `22.5+08:00`；混 offset 历史——时区变更前后的条目并存——裸字典
/// 序整段错序），必须解析成时间戳比较；解析失败（空/坏行/无偏移旧行）
/// 视为最旧沉底（仅向前语义：无时间锚不参与排序红利）。
fn last_time_rank(e: &serde_json::Value) -> i64 {
    e["lastTime"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.timestamp_millis())
        .unwrap_or(i64::MIN)
}

/// 会话列表「最近活跃优先」全序比较（scan_session_logs 与
/// logs.session_list 收尾重排共用，BUG-20261116-011；sessions.list 后端
/// 收尾也用它——BUG-20261118-168；MCP `sessions_list` 工具截断前重排
/// 同源——BUG-20261126-117）：lastTime 解析序 desc + id 字典序
/// asc 破平——全键有序 = 跨平台逐位一致。
pub fn session_recency_cmp(a: &serde_json::Value, b: &serde_json::Value) -> std::cmp::Ordering {
    last_time_rank(b)
        .cmp(&last_time_rank(a))
        .then_with(|| a["id"].as_str().cmp(&b["id"].as_str()))
}

/// Read the user-editable title from the sidecar meta file
/// (`{jsonl_stem}.meta.json` next to the chat log). None if absent/malformed.
fn read_meta_title(jsonl_path: &Path) -> Option<String> {
    let meta = jsonl_path.with_extension("meta.json");
    let data = std::fs::read_to_string(&meta).ok()?;
    let v: serde_json::Value = serde_json::from_str(&data).ok()?;
    v.get("title")
        .and_then(|t| t.as_str())
        .map(|s| s.to_string())
}

/// (2026-09-05): fork lineage from the sidecar meta —
/// `(parent_session_key, forked_at_turn)`, both `None` for pre-E4 meta files
/// (only `title`) or absent sidecars.
fn read_meta_lineage(jsonl_path: &Path) -> (Option<String>, Option<usize>) {
    let meta = jsonl_path.with_extension("meta.json");
    let v = std::fs::read_to_string(&meta)
        .ok()
        .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok());
    match v {
        Some(v) => (
            v.get("parent").and_then(|p| p.as_str()).map(String::from),
            v.get("forked_at_turn")
                .and_then(|t| t.as_u64())
                .map(|t| t as usize),
        ),
        None => (None, None),
    }
}

/// L6++（2026-09-08）：项目归属 from the sidecar meta —
/// `(project_id, project_path)`，pre-L6++ meta（只有 title/血缘）或缺席
/// sidecar 时双 `None`。
fn read_meta_project(jsonl_path: &Path) -> (Option<String>, Option<String>) {
    let meta = jsonl_path.with_extension("meta.json");
    let v = std::fs::read_to_string(&meta)
        .ok()
        .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok());
    match v {
        Some(v) => (
            v.get("project_id")
                .and_then(|p| p.as_str())
                .map(String::from),
            v.get("project_path")
                .and_then(|p| p.as_str())
                .map(String::from),
        ),
        None => (None, None),
    }
}

/// （2026-09-11 真机日志） 未送达 assistant 回复计数 from the sidecar
/// meta（`mark_undelivered_reply` 打点 / `sessions.mark_delivered` 清零）。
/// 无字段/缺席 sidecar = 0。
fn read_meta_undelivered(jsonl_path: &Path) -> u32 {
    let meta = jsonl_path.with_extension("meta.json");
    std::fs::read_to_string(&meta)
        .ok()
        .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok())
        .and_then(|v| v.get("undelivered").and_then(|u| u.as_u64()))
        .map(|u| u as u32)
        .unwrap_or(0)
}

/// （2026-10-18 snooze） 读 sidecar meta 里的暂停标记（`sessions.
/// snooze` 写入 / sweeper 或 `unsnooze` 摘除）。无字段/缺席 sidecar =
/// None；返回 `(snoozed_until, snooze_note)`——note 跟随投影供前端
/// tooltip 展示。
fn read_meta_snooze(jsonl_path: &Path) -> Option<(String, Option<String>)> {
    let meta = jsonl_path.with_extension("meta.json");
    std::fs::read_to_string(&meta)
        .ok()
        .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok())
        .and_then(|v| {
            let until = v.get("snoozed_until").and_then(|u| u.as_str())?;
            let note = v
                .get("snooze_note")
                .and_then(|n| n.as_str())
                .map(String::from);
            Some((String::from(until), note))
        })
}
/// 谱系扩展三字段一次 meta 读全取——`(fork_reason, last_rewind,
/// branch_summary)`。缺席 sidecar / 旧形态文件 = 三 `None`（调用方逐项
/// 判空，条目零增量）。`last_rewind` 以原样 JSON 对象透传（结构真相源在
/// agent 侧 `RewindLineage`，这里只搬运不复制 schema）。
fn read_meta_lineage_ext(
    jsonl_path: &Path,
) -> (Option<String>, Option<serde_json::Value>, Option<String>) {
    let meta = jsonl_path.with_extension("meta.json");
    let v = std::fs::read_to_string(&meta)
        .ok()
        .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok());
    match v {
        Some(v) => (
            v.get("fork_reason")
                .and_then(|p| p.as_str())
                .map(String::from),
            v.get("last_rewind").cloned().filter(|x| x.is_object()),
            v.get("branch_summary")
                .and_then(|p| p.as_str())
                .map(String::from),
        ),
        None => (None, None, None),
    }
}

/// 会话 id → `RequestLog.session_key`。接受 sid（`s1`，Dashboard
/// sessions.list 语义）或 chat_log 文件 stem（`agent_main_session_s1`，
/// scan_session_logs 的 id 语义）；构造规则与 chat handler / server.rs
/// pump 同源（`agent:main:session:{sanitize(sid)}`）。
fn session_usage_key(session_id: &str) -> String {
    let sid = session_id
        .strip_prefix("agent_main_session_")
        .unwrap_or(session_id);
    format!(
        "{}{}",
        WEB_SESSION_KEY_PREFIX,
        nemesis_agent::session::SessionStore::sanitize_session_id(sid)
    )
}

/// （2026-09-05） 会话条目就地回填 `tokens` / `cost` 两字段（best-effort
/// ——无 usage store 或单条聚合失败时静默跳过，字段缺省即前端不展示）。
/// `logs.session_list`（日志页会话浏览器）与 `sessions.list`（聊天侧栏）
/// 两个消费方共用同一实现。页 ≤limit 条、`request_logs.session_key` 有
/// 索引，逐条点查开销可忽略。
pub(crate) fn backfill_session_usage(ctx: &RequestContext, sessions: &mut [serde_json::Value]) {
    let Some(ref ds) = ctx.state.data_store else {
        return;
    };
    for s in sessions.iter_mut() {
        let key = s["session_key"].as_str().unwrap_or("");
        if key.is_empty() {
            continue;
        }
        if let Ok(agg) = ds.aggregate_session_usage(key) {
            s["tokens"] = serde_json::json!(agg.input_tokens);
            s["cost"] = serde_json::json!(agg.total_cost_usd);
        }
    }
}

#[cfg(feature = "security")]
fn audit_chain_path(workspace: &str) -> PathBuf {
    // BUG-6（2026-11-25 远程 home 取证）：链落盘已迁 workspace 顶层
    // `security_chain/`（不再与 logs/ 域同生共死）。路径单一真相源
    // nemesis-path（写方 security_setup 同源拼接）。
    nemesis_path::resolve_audit_chain_path_in_workspace(std::path::Path::new(workspace))
}

fn local_node_id(ctx: &RequestContext) -> Option<String> {
    #[cfg(feature = "cluster")]
    {
        ctx.state.cluster.as_ref().map(|c| c.node_id().to_string())
    }
    #[cfg(not(feature = "cluster"))]
    {
        let _ = ctx;
        None
    }
}

/// replay_verify 的 store 解析（只碰 ctx，便宜）：live loop 的 store 优先
/// （fork 可见性），否则盘载回退——与 fork API 同一裁决。调用方在 async
/// 侧解析完毕，再把 Arc 交给阻塞线程做重活（BUG-20261106-024）。
fn replay_store_from_ctx(
    ctx: &RequestContext,
) -> Result<std::sync::Arc<nemesis_agent::session::SessionStore>, String> {
    if let Some(al) = ctx.state.agent_loop.read().as_ref()
        && let Some(s) = al.session_store()
    {
        return Ok(s.clone());
    }
    let home = crate::handlers::require_home(ctx)?;
    // home 是 home 根：先经 nemesis-path 转 workspace 再取
    // sessions 目录（勿把 home 直接当 workspace 传入）。
    Ok(std::sync::Arc::new(
        nemesis_agent::session::SessionStore::new_with_storage(
            nemesis_path::resolve_sessions_dir_in_workspace(&nemesis_path::workspace_dir(
                Path::new(home),
            )),
        ),
    ))
}

// ---------------------------------------------------------------------------
// Markdown helpers (for *.request.md / *.response.md / *.Local.md)
// ---------------------------------------------------------------------------

/// Extract a `**Key**: value` header line from markdown.
///
/// Matches lines starting with optional `- `/`* ` list marker + `**{key}**:`.
pub(crate) fn extract_md_header(content: &str, key: &str) -> Option<String> {
    let prefix = format!("**{}**", key);
    for line in content.lines() {
        let trimmed = line.trim_start();
        let after_marker = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .unwrap_or(trimmed);
        let plen = prefix.len();
        if after_marker.len() >= plen {
            // prefix is ASCII (**key**); floor prevents split_at from slicing
            // mid-codepoint on non-matching multibyte log lines.
            let cut = nemesis_types::utils::floor_char_boundary(after_marker, plen);
            if cut == plen {
                let (head, rest) = after_marker.split_at(plen);
                if head.eq_ignore_ascii_case(&prefix) {
                    let rest = rest.trim_start_matches(':').trim_start_matches(' ').trim();
                    if !rest.is_empty() {
                        return Some(rest.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Read the content between `## {header}` and the next `#`-prefixed line.
/// 围栏内的行不算节边界——消息正文可能含 markdown 标题行与反引号行
/// （写盘形态把正文包进自适应反引号围栏，见 request_logger::md_fence_len）。
/// 围栏判定按 CommonMark：开栏 = ≥4 反引号开头且 info 串不含反引号；
/// 闭栏 = ≥开栏长度的纯反引号行（首尾空白可容忍）——正文里的 ````abc /
/// ``` 行都不闭栏。定长 4 反引号写盘的正文若贴 4+ 反引号行同样按此语义
/// 正确闭栏（与渲染器一致）。旧文件（无 ≥4 反引号行）→ 行为与 historic
/// 一致（'#' 行断节）。
pub(crate) fn read_md_section(content: &str, header: &str) -> Option<String> {
    let prefix = format!("## {}", header);
    let mut in_section = false;
    // 开栏围栏的反引号长度（None = 不在围栏内）。
    let mut fence_open: Option<usize> = None;
    let mut out = String::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if in_section {
            let run = trimmed.chars().take_while(|&c| c == '`').count();
            if run >= 4 {
                let rest = &trimmed[run..];
                if let Some(open) = fence_open {
                    if run >= open && rest.chars().all(char::is_whitespace) {
                        fence_open = None; // 闭栏（≥开栏长 + 纯反引号行）
                    }
                } else if !rest.contains('`') {
                    fence_open = Some(run); // 开栏（info 串可有，反引号不可有）
                }
            }
            if fence_open.is_none() && trimmed.starts_with('#') {
                break;
            }
            out.push_str(line);
            out.push('\n');
        } else if trimmed.starts_with(&prefix) {
            in_section = true;
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Strip the adaptive-fence boundary lines produced by the writers.
/// 只剥首尾边界行（新文件首行恒 ≥4 反引号 + `text`、末行恒纯反引号，
/// 长度随正文自适应——starts_with("````") 对更长围栏同样命中）；正文内部的
/// ``` 代码块行是用户内容，原样保留。旧无围栏文件首末非空行是正文
/// 本身 → 不剥，一字不动。
fn strip_md_fence_lines(body: &str) -> String {
    let lines: Vec<&str> = body.lines().collect();
    let first_non_empty = lines.iter().position(|l| !l.trim().is_empty());
    let last_non_empty = lines.iter().rposition(|l| !l.trim().is_empty());
    match (first_non_empty, last_non_empty) {
        (Some(f), Some(l))
            if f < l
                && lines[f].trim_start().starts_with("````")
                && lines[l].trim_start().starts_with("````") =>
        {
            let mut out: Vec<&str> = Vec::with_capacity(lines.len() - 2);
            out.extend_from_slice(&lines[..f]);
            out.extend_from_slice(&lines[f + 1..l]);
            out.extend_from_slice(&lines[l + 1..]);
            out.join("\n")
        }
        _ => body.to_string(),
    }
}

/// Local.md 是否含**结构性** `### Error` 节标题行（围栏感知 + 精确整行匹配）。
///
/// 旧实现 `content.contains("### Error")` 是全文子串扫描——Local.md 的
/// Result/Arguments 节把工具结果原文嵌进围栏，agent 读取的文档/命令输出里
/// 出现「### Error」字样是常态（任何含错误章节的 markdown 文档都命中）
/// → 完成的任务被误标 failed（has_error → status "failed"）。现按行判定：
/// 标题行（trim 后全等 `### Error`）且不在围栏内才算。围栏语义兼容历史
/// 定长 ```（3 反引号）与写盘端自适应 ≥4 围栏：开栏 = ≥3 反引号行且
/// info 串不含反引号；闭栏 = ≥开栏长度的纯反引号行（判定规则与
/// `read_md_section`/CommonMark 一致，仅开栏阈值放宽到 3 覆盖旧文件）。
pub(crate) fn local_md_has_error_section(content: &str) -> bool {
    let mut fence_open: Option<usize> = None;
    for line in content.lines() {
        let trimmed = line.trim();
        let run = trimmed.chars().take_while(|&c| c == '`').count();
        if run >= 3 {
            let rest = &trimmed[run..];
            if let Some(open) = fence_open {
                if run >= open && rest.chars().all(char::is_whitespace) {
                    fence_open = None; // 闭栏（≥开栏长度 + 纯反引号行）
                    continue;
                }
            } else if !rest.contains('`') {
                fence_open = Some(run); // 开栏（info 串可有，反引号不可有）
                continue;
            }
        }
        if fence_open.is_none() && trimmed == "### Error" {
            return true;
        }
    }
    false
}

/// Pull the first user message under `## Message`（列表行预览：上限 2000
/// 字符，超出裁断并附全文字符量注记——本地记录不少的是落盘与详情页
/// fullMessage，列表预览保留可读上限即可）。
pub(crate) fn extract_md_first_message(content: &str) -> String {
    let body = strip_md_fence_lines(&read_md_section(content, "Message").unwrap_or_default());
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let limit = 2000;
    let total = trimmed.chars().count();
    if total <= limit {
        return trimmed.to_string();
    }
    let end = trimmed
        .char_indices()
        .nth(limit)
        .map(|(i, _)| i)
        .unwrap_or(trimmed.len());
    format!("{}…（全文共 {} 字符，见详情）", &trimmed[..end], total)
}

/// 用户消息全文（不截断）：request_detail 的 fullMessage 字段。
pub(crate) fn extract_md_message_full(content: &str) -> String {
    let body = strip_md_fence_lines(&read_md_section(content, "Message").unwrap_or_default());
    body.trim().to_string()
}

// ---------------------------------------------------------------------------
// Filename helpers
// ---------------------------------------------------------------------------

/// Parse a request_logs dir name `{YYYY-MM-DD_HH-MM-SS[.微秒]}_{rand}[_aux]`
/// into (timestamp, suffix)。微秒形态与 `_aux` 尾缀（压缩杂务目录，
/// request_logger `new_with_session_suffix`）都接受——时间戳段同形可进
/// 时间线排序，尾缀由调用方以 `name.ends_with("_aux")` 识别打「杂务」
/// 徽标。旧 `aux_` 前缀目录 parse 不通过=保持不可见（不迁移）。
pub(crate) fn parse_request_dir_name(name: &str) -> Option<(String, String)> {
    // 防穿越前置闸（BUG-20261123-033）：本函数的返回值会被调用方拿去
    // `request_log_dir(workspace).join(name)`（logs.replay 的 request_id 是
    // HTTP 参数直入）。时间戳段被 chrono 全串严格匹配锁死，但 `_` 之后的
    // suffix 段此前完全放行——`"2026-01-01_00-00-00_../../x"` 会以 index
    // 19 的 `_` 分割让 ts 段 parse 成功、`../../x` 原样回传，join 后相对
    // 组件逃出 request_logs 目录。合法目录名由 request_logger 生成
    // （`ts[.微秒]_{:03x}[_aux]` 十六进制 rand + 固定尾缀），永不含路径
    // 分隔符与 `..`，这里拒绝不影响任何合法形态。
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return None;
    }
    for split_pos in name.rmatch_indices('_').map(|(i, _)| i) {
        let candidate = &name[..split_pos];
        let ok_micros = NaiveDateTime::parse_from_str(candidate, "%Y-%m-%d_%H-%M-%S%.6f").is_ok();
        let ok_plain = NaiveDateTime::parse_from_str(candidate, "%Y-%m-%d_%H-%M-%S").is_ok();
        if ok_micros || ok_plain {
            return Some((candidate.to_string(), name[split_pos + 1..].to_string()));
        }
    }
    None
}

/// Parse a cluster_logs dir name `{YYYY-MM-DD_HH-MM-SS[-MS]}_{task_id}`.
pub(crate) fn parse_cluster_dir_name(name: &str) -> Option<(String, String)> {
    // 防穿越前置闸：同 parse_request_dir_name（BUG-20261123-033）。
    // task_id 是 UUID/任务编号形态，合法名不含路径元字符。
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return None;
    }
    for split_pos in name.rmatch_indices('_').map(|(i, _)| i) {
        let candidate = &name[..split_pos];
        let ok_ms = NaiveDateTime::parse_from_str(candidate, "%Y-%m-%d_%H-%M-%S-%3f").is_ok();
        let ok_plain = NaiveDateTime::parse_from_str(candidate, "%Y-%m-%d_%H-%M-%S").is_ok();
        if ok_ms || ok_plain {
            return Some((candidate.to_string(), name[split_pos + 1..].to_string()));
        }
    }
    None
}

/// List subdirs of `dir`, sorted by name descending.
/// BUG-20261227-077：条目/目录错误 loud（发现面合同——调用方全部是清单/
/// 详情发现面，读失败伪装空 = 任务/请求无声消失）；NotFound = 合法空集。
pub(crate) fn list_subdirs_sorted_desc(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "read dir {}: {}（只有目录不存在才容忍为空）",
                dir.display(),
                e
            ));
        }
    };
    subdirs_in(entries, dir)
}

/// [`list_subdirs_sorted_desc`] 的条目流核（注入测试形态，BUG-035/076
/// 先例）：条目 Err → Err；目录子目录按名降序。
pub(crate) fn subdirs_in(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    dir: &Path,
) -> Result<Vec<PathBuf>, String> {
    let mut subs: Vec<PathBuf> = Vec::new();
    for e in entries {
        let e = e.map_err(|err| format!("read dir entry in {}: {}", dir.display(), err))?;
        if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            subs.push(e.path());
        }
    }
    subs.sort_by(|a, b| {
        let an = a.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let bn = b.file_name().and_then(|n| n.to_str()).unwrap_or("");
        bn.cmp(an)
    });
    Ok(subs)
}

/// [`LogsHandler::cluster_task_detail`] 候选轮收集的条目流核
/// （BUG-20261223-057）：截断候选集会让「最新轮 + perspective」裁决跑在
/// 不可信集合上（旧轮冒充详情 / 本地候选缺席误报 not found）——根层与
/// 设备层逐条目 Err = `Err`；设备目录读时已消失（NotFound，列表与读取
/// 之间的轮转竞态）= 跳过。
fn cluster_task_candidates_in(
    root_entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    sanitized_target: &str,
    task_id: &str,
) -> Result<Vec<(PathBuf, String)>, String> {
    let mut candidates = Vec::new();
    for dev_entry in root_entries {
        let dev_entry =
            dev_entry.map_err(|e| format!("failed to read cluster_logs entry: {}", e))?;
        if !dev_entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let dev_path = dev_entry.path();
        let dev_sub = match std::fs::read_dir(&dev_path) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(format!(
                    "failed to read cluster_logs device dir {}: {}",
                    dev_path.display(),
                    e
                ));
            }
        };
        for sub in dev_sub {
            let sub = sub.map_err(|e| {
                format!(
                    "failed to read cluster_logs device entry {}: {}",
                    dev_path.display(),
                    e
                )
            })?;
            let name = sub.file_name().to_string_lossy().to_string();
            if let Some((_ts, id)) = parse_cluster_dir_name(&name)
                && (id == sanitized_target || id == task_id)
            {
                let dev_name = dev_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                candidates.push((sub.path(), dev_name));
            }
        }
    }
    Ok(candidates)
}

/// Sort files in a dir by their filename prefix numeric value (00, 01, ...).
/// BUG-20261227-077：条目/目录错误 loud（详情/摘要构建合同——读失败伪装空
/// 会把摘要归零、replay 验证误报 no_recording）；NotFound = 合法空集。
fn sorted_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "read dir {}: {}（只有目录不存在才容忍为空）",
                dir.display(),
                e
            ));
        }
    };
    files_in(entries, dir)
}

/// [`sorted_files`] 的条目流核（注入测试形态）：条目 Err → Err；文件按
/// (数字前缀, 文件名) 排序。
fn files_in(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    dir: &Path,
) -> Result<Vec<PathBuf>, String> {
    let mut files: Vec<(usize, String, PathBuf)> = Vec::new();
    for e in entries {
        let e = e.map_err(|err| format!("read dir entry in {}: {}", dir.display(), err))?;
        if e.file_type().map(|t| t.is_file()).unwrap_or(false) {
            let name = e.file_name().to_string_lossy().to_string();
            let prefix_str = name.split('.').next().unwrap_or("0");
            let prefix_num: usize = prefix_str.parse().unwrap_or(usize::MAX);
            files.push((prefix_num, name, e.path()));
        }
    }
    sort_files_by_prefix_then_name(&mut files);
    Ok(files.into_iter().map(|(_, _, p)| p).collect())
}

/// BUG-20261127-032：排序键 = (数字前缀, 文件名)。此前只按数字前缀排
/// （stable sort），同前缀 tie 组内的相对顺序留给 read_dir 返回序——
/// 那是平台实现细节（NTFS 字典序恰合写序，ext4 哈希序可任意翻转）。
/// 同一轮 idx 内 `AI.Request.raw.json` / `AI.Response.raw.json` /
/// `Local.md` 的消费顺序对 [`parse_request_iterations`] 有语义：
/// Response 先于 Request 被消费时按轮回溯不中 → 挂到上一迭代并覆盖其
/// response；Local 先于 Request 时挂错迭代。副键=文件名，ASCII 序与
/// 写序一致（`AI.Request.*` < `AI.Response.*` < `Local.md`），跨平台
/// 确定性复现写序。
fn sort_files_by_prefix_then_name(files: &mut [(usize, String, PathBuf)]) {
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
}

/// Strip the `NN.` numeric prefix from a filename. Returns the rest (e.g. "AI.Request.raw.json").
fn file_type_name(filename: &str) -> &str {
    match filename.split_once('.') {
        Some((_, rest)) => rest,
        None => filename,
    }
}

// ---------------------------------------------------------------------------
// Audit chain segment collection + hashing
// ---------------------------------------------------------------------------

#[cfg(feature = "security")]
/// 审计链段全集（主链在场则首位 + 同族 `_seg` 轮转段，排序）。
/// 枚举纪律（BUG-20261223-053）：父目录打开失败（非 NotFound）/ 条目
/// 中途 Err = `Err` 上抛——截断清单让链视图/证据包静默缺段，诊断面把
/// 残链当全链；NotFound = 合法无段。
fn collect_audit_segments(main_path: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    if main_path.exists() {
        files.push(main_path.to_path_buf());
    }
    let Some(parent) = main_path.parent() else {
        return Ok(files);
    };
    let entries = match std::fs::read_dir(parent) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(files),
        Err(e) => return Err(e),
    };
    let stem = main_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("audit_chain");
    let mut segs = audit_segment_names_in(entries, stem)?;
    segs.sort();
    files.extend(segs);
    Ok(files)
}

/// `_seg` 族段路径收集（条目流注入面；`stem` = 主链词干）。
fn audit_segment_names_in(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    stem: &str,
) -> std::io::Result<Vec<PathBuf>> {
    let mut segs: Vec<PathBuf> = Vec::new();
    for e in entries {
        let e = e.map_err(|e| {
            std::io::Error::other(format!(
                "审计链段枚举中断：{e}——清单不可信（BUG-20261223-053）"
            ))
        })?;
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with(stem) && name.contains("_seg") {
            segs.push(e.path());
        }
    }
    Ok(segs)
}

#[cfg(feature = "security")]
/// 链段全集读取（解密 + 解析单一真相源）：logs 链视图与 security
/// residency.evidence（证据包，W6）共用——加密段读面分裂会重演
/// 「诊断面把加密链读成残链」的 BUG 族。
///
/// BUG-20261226-047：段枚举失败 / 段文件读失败 = `Err`（不降级不跳段）。
/// 旧形态枚举 Err 退回主链单段、单文件读失败 `continue` 静默跳段——
/// chain_verify 在残子集上出 valid 裁决 = 篡改落丢失段时假绿；
/// residency 证据包违规台账静默缺段。行级坏行跳过维持不变
///（中段缺口可被 prev 链接检查检出，BUG-20261205-016 撕裂恢复契约不动）。
pub(crate) fn read_all_audit_events(main_path: &Path) -> Result<Vec<AuditEvent>, String> {
    let mut events = Vec::new();
    let paths = collect_audit_segments(main_path)
        .map_err(|e| format!("审计链段枚举失败：{e}——链视图拒绝给出（BUG-20261226-047）"))?;
    for path in paths {
        // BUG-20261205-016：read_to_string 对无效 UTF-8 全量失败 = 整段审计
        // 记录静默消失；lossy 解码让坏行落进逐行 JSON 容错、其余照常回收。
        let raw = std::fs::read(&path).map_err(|e| {
            format!(
                "审计链段读取失败（{}）：{e}——链视图不完整，拒绝给出（BUG-20261226-047）",
                path.display()
            )
        })?;
        let content = String::from_utf8_lossy(&raw);
        for line in content.lines() {
            if line.trim().is_empty() {
                continue;
            }
            // 静态加密：信封行解密后再解析（Dashboard 链视图与
            // AuditChain 读面同源——不解密则加密链在诊断面读成残链）。
            let line = nemesis_utils::storage_enc::decrypt_line(line);
            if let Ok(ev) = serde_json::from_str::<AuditEvent>(line.trim()) {
                events.push(ev);
            }
        }
    }
    Ok(events)
}

/// 链文件里是否存在信封行（raw 扫描，不解密）。chain_verify 的诚实注记
/// 消费：加密行在场 = 盘上是加密链；叠 DEK 不可用 = 部分行读不进来。
#[cfg(feature = "security")]
fn audit_chain_has_envelope_lines(main_path: &Path) -> bool {
    let paths = match collect_audit_segments(main_path) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(
                "[logs] 审计链段枚举不可信：{e}——信封行探测按无加密行处理（可能漏判加密链）"
            );
            return false;
        }
    };
    paths.iter().any(|path| {
        // BUG-20261227-057：探测面读纪律与真相面（read_all_audit_events）
        // 对齐 read+lossy——read_to_string 严格 UTF-8 对撕裂段（截断多字节
        // 字符）整文件失败 → 信封行漏检 → DEK 锁定加密链出无注记 valid=true。
        std::fs::read(path)
            .map(|raw| {
                String::from_utf8_lossy(&raw)
                    .lines()
                    .any(|l| l.starts_with(nemesis_utils::storage_enc::ENVELOPE_PREFIX))
            })
            .unwrap_or(false)
    })
}

/// 事件 hash 单一真相源委托（BUG-20261102-305：此处原是
/// `AuditChain::append_with_sign` 七字段公式的手抄拷贝——v1 公式追加
/// source+reason 后拷贝版对追加事件恒算出「hash mismatch」假阳性）。
/// 版本守卫已收进 `compute_event_hash` 单点（BUG-20261120-002；#31 v2 /
/// 审计 hash v3 的 cap 漂移教训同源）：未知版本返回空串 → 与任何存 hash
/// 不等 → 上层诊断自然报 hash mismatch（与 verify_chain fail-closed 同
/// 语义）——本处不再重复实现版本闸（双闸漂移会重演 305 假阳性事故）。
#[cfg(feature = "security")]
fn compute_audit_hash(ev: &AuditEvent) -> String {
    nemesis_security::integrity::AuditChain::compute_event_hash(ev)
}

/// SAN-05：薄包装委托仓内单一真相源白名单消毒（原黑名单
/// `/\:*?\"<>|`→`_` 对运行时键族映射一致；`..`/超长由公共函数兜住）。
fn sanitize_session_key(key: &str) -> String {
    nemesis_utils::sanitize::sanitize_path_segment(key)
}

// ---------------------------------------------------------------------------
// Security audit log parsing (pipe-delimited text format)
// ---------------------------------------------------------------------------

/// Parse a `security_audit_YYYY-MM-DD.log` file into AuditEntry JSON objects.
///
/// File format (first 3 lines are header `#` comments, ignored):
/// ```text
/// TIMESTAMP | EVENT_ID | DECISION | OPERATION | USER | SOURCE | TARGET | DANGER | REASON | POLICY
/// ```
fn parse_security_audit_file(path: &Path) -> Vec<serde_json::Value> {
    // BUG-20261205-016：read_to_string 对无效 UTF-8 全量失败 = 整份审计日志
    // 静默变空；lossy 解码让坏行落进既有逐行 parse 容错、好行照常回收。
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let content = String::from_utf8_lossy(&bytes);
    let mut out = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split(" | ").collect();
        if parts.len() < 10 {
            continue;
        }
        let timestamp = parts[0].trim().to_string();
        let event_id = parts[1].trim().to_string();
        let decision_raw = parts[2].trim().to_string();
        let operation = parts[3].trim().to_string();
        let user = parts[4].trim().to_string();
        let _source = parts[5].trim();
        let target = parts[6].trim().to_string();
        let danger = parts[7].trim().to_string();
        let reason = parts[8].trim().to_string();
        let policy = parts[9].trim().to_string();

        let result = if decision_raw.to_lowercase().starts_with("allow")
            || decision_raw.eq_ignore_ascii_case("approved")
        {
            "allow"
        } else {
            "deny"
        };

        out.push(serde_json::json!({
            "id": event_id,
            "timestamp": timestamp,
            "operation": operation,
            "risk_level": danger,
            "target": target,
            "result": result,
            "decision": decision_raw,
            "user": user,
            "reason": reason,
            "policy": policy,
            "raw": {
                "timestamp": timestamp,
                "event_id": event_id,
                "decision": decision_raw,
                "operation": operation,
                "user": user,
                "source": _source,
                "target": target,
                "danger": danger,
                "reason": reason,
                "policy": policy,
            },
        }));
    }
    out
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

impl LogsHandler {
    fn requests(
        &self,
        workspace: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Option<serde_json::Value>, String> {
        let dir = request_log_dir(workspace);
        if !dir.exists() {
            return Ok(Some(serde_json::json!({
                "entries": [],
                "total": 0,
                "limit": limit,
                "offset": offset,
            })));
        }

        // (ts, id, dir, is_aux) 统一收集后按 ts 段「最近优先」排序分页。
        // v3 批次 3读侧跟进：安全网报文住在 `_no_session/` 二级
        // （写侧 observer 路由单点），此前只扫一级 = B6 落位的报文对
        // Logs 页「LLM 调用」失明。二级条目 id 以固定前缀 `_no_session/`
        // 编码回传（detail 端对称拆分；前端拿到的 id 不透明）。
        let mut all: Vec<(String, String, PathBuf, bool)> = Vec::new();
        for sub in list_subdirs_sorted_desc(&dir)? {
            let name = match sub.file_name().and_then(|n| n.to_str()) {
                Some(n) => n.to_string(),
                None => continue,
            };
            // `{秒.微秒}_{rand}_aux` 尾缀 = 压缩杂务目录，前端据 isAux
            // 打「杂务」徽标；旧 aux_ 前缀目录 parse 不通过保持不可见。
            let Some((ts, _suffix)) = parse_request_dir_name(&name) else {
                continue;
            };
            let is_aux = name.ends_with("_aux");
            all.push((ts, name.clone(), sub, is_aux));
        }
        let no_session = dir.join(NO_SESSION_DIR);
        if no_session.is_dir() {
            for sub in list_subdirs_sorted_desc(&no_session)? {
                let name = match sub.file_name().and_then(|n| n.to_str()) {
                    Some(n) => n.to_string(),
                    None => continue,
                };
                let Some((ts, _suffix)) = parse_request_dir_name(&name) else {
                    continue;
                };
                let is_aux = name.ends_with("_aux");
                all.push((ts, format!("{NO_SESSION_DIR}/{name}"), sub, is_aux));
            }
        }
        // ts 字符串同形时间戳字典序 = 时间序；id 升序破平（v3 前「目录名
        // 降序」对本表 ts 前缀形态语义等价，合并二级后显式化）。
        all.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let total = all.len();
        let page = all
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(ts, id, path, is_aux)| build_request_entry(&path, &id, &ts, is_aux))
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Some(serde_json::json!({
            "entries": page,
            "total": total,
            "limit": limit,
            "offset": offset,
        })))
    }

    fn request_detail(
        &self,
        workspace: &str,
        id: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        // SAN-05：id 进路径前过白名单消毒（合法 `{ts}_{rand}` 目录名全字符
        // 在白名单内逐字节不变；`..`/分隔符/绝对路径塌成扁平段后诚实
        // not found——裸 join 可被穿越读到 request_logs 之外，BUG-HUNT R7）。
        // v3 B6 读侧对称：`_no_session/{name}` 前缀编码的安全网条目在此
        // 拆分——前缀是常量段不进消毒（消毒会把 `/` 塌成 `_` 破路径），
        // name 段照旧单段消毒后 join 固定二级目录。
        let root = request_log_dir(workspace);
        let (base, name) = match id.strip_prefix(&format!("{NO_SESSION_DIR}/")) {
            Some(rest) => (root.join(NO_SESSION_DIR), rest),
            None => (root, id),
        };
        let dir = base.join(sanitize_session_key(name));
        if !dir.exists() {
            return Err(format!("request '{}' not found", id));
        }

        let name = name.to_string();
        let (ts, _suffix) = parse_request_dir_name(&name).unwrap_or((String::new(), String::new()));
        let is_aux = name.ends_with("_aux");
        let mut entry = build_request_entry(&dir, id, &ts, is_aux)?;

        let iterations = parse_request_iterations(&dir)?;
        entry
            .as_object_mut()
            .map(|m| m.insert("iterations".into(), iterations));
        // 用户消息全文（不截断）：00.request.md Message 段原样回传——列表
        // firstMessage 是 2000 字符预览，全文在详情页独立成节。
        let full_message = std::fs::read_to_string(dir.join("00.request.md"))
            .map(|c| extract_md_message_full(&c))
            .unwrap_or_default();
        entry.as_object_mut().map(|m| {
            m.insert(
                "fullMessage".into(),
                serde_json::Value::String(full_message),
            )
        });
        Ok(Some(entry))
    }

    fn cluster_task_list(
        &self,
        local: Option<String>,
        workspace: &str,
        limit: usize,
        offset: usize,
        device_filter: Option<String>,
    ) -> Result<Option<serde_json::Value>, String> {
        let root = cluster_log_dir(workspace);
        if !root.exists() {
            return Ok(Some(serde_json::json!({
                "entries": [],
                "total": 0,
                "limit": limit,
                "offset": offset,
            })));
        }

        let device_dirs: Vec<PathBuf> = if let Some(ref dev) = device_filter {
            // SAN-05 家族契约：id 形参数进路径前过白名单消毒（同文件
            // cluster_task_detail 的 task_id、request_detail 的 id 同纪律）。
            // device_id 来自 WSAPI 参数，穿越/绝对路径形态不消毒会把树外
            // 目录当 device 行列出来（列表泄漏 + 语义错乱）；消毒后不存在的
            // 名字与「无此设备」同语义，自然落到空 entries。
            vec![root.join(sanitize_session_key(dev))]
                .into_iter()
                .filter(|p| p.exists())
                .collect()
        } else {
            // BUG-20261227-077：条目错误 loud（发现面合同——目录打开已在
            // 上一行报错，条目中途 Err 伪装空 = 设备从任务清单无声消失）。
            let mut device_dirs = Vec::new();
            for e in std::fs::read_dir(&root)
                .map_err(|e| format!("failed to read cluster_logs: {}", e))?
            {
                let e = e.map_err(|e| format!("failed to read cluster_logs entry: {}", e))?;
                if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    device_dirs.push(e.path());
                }
            }
            device_dirs
        };

        let mut rows: Vec<(String, PathBuf, String, String, String)> = Vec::new();
        for dev_dir in &device_dirs {
            let device = dev_dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            for task_dir in list_subdirs_sorted_desc(dev_dir)? {
                let name = match task_dir.file_name().and_then(|n| n.to_str()) {
                    Some(n) => n.to_string(),
                    None => continue,
                };
                let Some((ts_str, task_id)) = parse_cluster_dir_name(&name) else {
                    continue;
                };
                rows.push((ts_str.clone(), task_dir, device.clone(), task_id, ts_str));
            }
        }

        rows.sort_by(|a, b| b.0.cmp(&a.0));
        let total = rows.len();

        let page = rows.into_iter().skip(offset).take(limit);
        let mut entries = Vec::new();
        for (_, dir, device, task_id, ts_str) in page {
            entries.push(build_cluster_task_entry(
                &dir, &device, &task_id, &ts_str, &local,
            )?);
        }

        Ok(Some(serde_json::json!({
            "entries": entries,
            "total": total,
            "limit": limit,
            "offset": offset,
        })))
    }

    fn cluster_task_detail(
        &self,
        local: Option<String>,
        workspace: &str,
        task_id: &str,
        perspective: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let root = cluster_log_dir(workspace);
        let sanitized_target = sanitize_session_key(task_id);

        let mut candidates: Vec<(PathBuf, String)> = Vec::new();
        if root.exists() {
            let entries =
                std::fs::read_dir(&root).map_err(|e| format!("read cluster_logs: {}", e))?;
            candidates = cluster_task_candidates_in(entries, &sanitized_target, task_id)?;
        }

        if candidates.is_empty() {
            return Err(format!("cluster task '{}' not found", task_id));
        }

        // BUG-20261115-011：多轮执行（同 task_id 多个 ts 前缀目录）取字典序
        // 最大 = 最新轮（outbox `find_task_dir` 同纪律）。read_dir 顺序是
        // 平台实现细节（NTFS 字典序 vs ext4 哈希序），无序基上 first-match
        // 在 Windows 恒取最旧轮，与 cluster_task_list 的 ts 倒序逐轮展示相
        // 矛盾。目录名 ts 前缀定宽（%Y-%m-%d_%H-%M-%S[-%3f]），字典序 =
        // 时间序；perspective 过滤与 first() 兜底作用在有序基上即确定性。
        candidates.sort_by(|a, b| {
            b.0.file_name()
                .unwrap_or_default()
                .cmp(a.0.file_name().unwrap_or_default())
        });

        let chosen = match perspective {
            "peer" => candidates
                .iter()
                .find(|(_, dev)| Some(dev) != local.as_ref())
                .or_else(|| candidates.first())
                .cloned()
                .unwrap(),
            _ => candidates
                .iter()
                .find(|(_, dev)| Some(dev) == local.as_ref())
                .or_else(|| candidates.first())
                .cloned()
                .unwrap(),
        };

        let (dir, device) = chosen;
        let name = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let (ts_str, task_part) =
            parse_cluster_dir_name(&name).unwrap_or((String::new(), String::new()));
        let mut entry = build_cluster_task_entry(&dir, &device, &task_part, &ts_str, &local)?;
        let iterations = parse_request_iterations(&dir)?;
        entry
            .as_object_mut()
            .map(|m| m.insert("iterations".into(), iterations));
        Ok(Some(entry))
    }

    fn security(
        &self,
        workspace: &str,
        limit: usize,
        offset: usize,
        risk_level: Option<&str>,
    ) -> Result<Option<serde_json::Value>, String> {
        let dir = security_log_dir(workspace);
        if !dir.exists() {
            return Ok(Some(serde_json::json!({
                "entries": [],
                "total": 0,
                "limit": limit,
                "offset": offset,
            })));
        }

        let mut entries = Vec::new();
        let read_dir = std::fs::read_dir(&dir)
            .map_err(|e| format!("failed to read security log dir: {}", e))?;

        for entry in read_dir {
            let entry = entry.map_err(|e| format!("failed to read entry: {}", e))?;
            let path = entry.path();
            let fname = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            // Only read security_audit_*.log files (pipe-delimited text).
            // Skip audit_chain* (integrity chain, exposed via logs.chain_list).
            if !fname.starts_with("security_audit_") || !fname.ends_with(".log") {
                continue;
            }
            for mut ev in parse_security_audit_file(&path) {
                if let Some(filter) = risk_level {
                    let level = ev.get("risk_level").and_then(|v| v.as_str()).unwrap_or("");
                    if !level.eq_ignore_ascii_case(filter) {
                        continue;
                    }
                }
                // Attach the source file for the detail panel.
                if let Some(obj) = ev.as_object_mut() {
                    obj.insert(
                        "_source_file".into(),
                        serde_json::Value::String(fname.clone()),
                    );
                }
                entries.push(ev);
            }
        }

        // Sort by timestamp descending
        entries.sort_by(|a, b| {
            let ts_a = a.get("timestamp").and_then(|v| v.as_str()).unwrap_or("");
            let ts_b = b.get("timestamp").and_then(|v| v.as_str()).unwrap_or("");
            ts_b.cmp(ts_a)
        });

        let total = entries.len();
        let page: Vec<_> = entries.into_iter().skip(offset).take(limit).collect();
        Ok(Some(serde_json::json!({
            "entries": page,
            "total": total,
            "limit": limit,
            "offset": offset,
        })))
    }

    #[cfg(feature = "security")]
    fn chain_list(
        &self,
        workspace: &str,
        limit: usize,
        offset: usize,
    ) -> Result<Option<serde_json::Value>, String> {
        let main_path = audit_chain_path(workspace);
        let events = read_all_audit_events(&main_path)?;

        let mut segments: Vec<serde_json::Value> = Vec::with_capacity(events.len());
        let mut prev_hash: Option<String> = None;
        for (i, ev) in events.iter().enumerate() {
            let computed = compute_audit_hash(ev);
            let hash_match = computed == ev.hash;
            let prev_match = match prev_hash.as_ref() {
                Some(p) => p == &ev.prev_hash,
                None => true,
            };
            let prev_ok = if i == 0 {
                ev.prev_hash.chars().all(|c| c == '0') || ev.prev_hash.is_empty()
            } else {
                prev_match
            };
            let valid = hash_match && prev_ok;

            let break_reason = if !hash_match {
                Some("hash mismatch".to_string())
            } else if !prev_ok {
                Some("prev_hash mismatch".to_string())
            } else {
                None
            };

            let summary = format!("{} | {} | {}", ev.operation, ev.target, ev.decision);

            segments.push(serde_json::json!({
                "index": i,
                "timestamp": ev.timestamp,
                "hash": ev.hash,
                "prevHash": ev.prev_hash,
                "valid": valid,
                "breakReason": break_reason,
                "payloadSummary": summary,
            }));
            prev_hash = Some(ev.hash.clone());
        }

        let total = segments.len();
        let page: Vec<_> = segments.into_iter().skip(offset).take(limit).collect();
        Ok(Some(serde_json::json!({
            "segments": page,
            "total": total,
            "limit": limit,
            "offset": offset,
        })))
    }

    #[cfg(feature = "security")]
    fn chain_verify(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let main_path = audit_chain_path(workspace);
        let events = read_all_audit_events(&main_path)?;
        let total = events.len() as u64;

        // 静态加密配套（W3 计划原文：加密链锁定时诚实报「需解锁
        // vault」不猜）：盘上存在信封行而 DEK 当前取不到 → 加密段未
        // 参与校验，结论不完整（计数偏小 / 在拼接点误报断裂）——注记
        // 随响应带出。DEK 可用时加密段已随 read_all_audit_events 解密，
        // 走同一条校验路径，注记恒 None。
        let enc_note = if audit_chain_has_envelope_lines(&main_path)
            && nemesis_utils::storage_enc::dek_unavailable("audit_chain")
        {
            Some(
                "链文件含加密行但 DEK 当前不可用（vault 未解锁或未初始化）——加密段未参与本次校验，结论不完整；解锁 vault 后重新校验",
            )
        } else {
            None
        };

        let valid = nemesis_security::integrity::AuditChain::verify_chain(&events);
        if valid {
            return Ok(Some(serde_json::json!({
                "valid": true,
                "total_segments": total,
                "first_broken_index": null,
                "broken_count": 0,
                "note": enc_note,
            })));
        }

        let mut first_broken: Option<u64> = None;
        let mut broken_count = 0u64;
        for (i, ev) in events.iter().enumerate() {
            let computed = compute_audit_hash(ev);
            let hash_ok = computed == ev.hash;
            let prev_ok = if i == 0 {
                ev.prev_hash.chars().all(|c| c == '0') || ev.prev_hash.is_empty()
            } else {
                events[i - 1].hash == ev.prev_hash
            };
            if !hash_ok || !prev_ok {
                broken_count += 1;
                if first_broken.is_none() {
                    first_broken = Some(i as u64);
                }
            }
        }

        Ok(Some(serde_json::json!({
            "valid": false,
            "total_segments": total,
            "first_broken_index": first_broken,
            "broken_count": broken_count,
            "note": enc_note,
        })))
    }

    // cross-session full-text search via the agent-side FTS5
    // index (crates/nemesis-agent/src/history_search.rs). NOTE: that module
    // resolves session_logs through the GLOBAL default path manager, not
    // this handler's `workspace` param — the two point at the same home in
    // production (the dashboard serves the process that owns the logs).
    fn history_search(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Option<serde_json::Value>, String> {
        // Fresh-first: mtime-incremental reindex so messages appended since
        // the last index pass are findable (search_fts does NOT fall back to
        // a linear scan on a working-but-stale index).
        // history-search 关：FTS 模块未编译——诚实报错（不冒充「无结果」）。
        #[cfg(feature = "history-search")]
        {
            let _ = nemesis_agent::history_search::reindex_session_logs();
            let hits = nemesis_agent::history_search::search(query, limit);
            let count = hits.len();
            Ok(Some(serde_json::json!({
                "hits": hits,
                "count": count,
                "query": query,
                "limit": limit,
            })))
        }

        #[cfg(not(feature = "history-search"))]
        {
            let _ = (query, limit);
            Err("会话全文检索未编译进本构建（history-search 关）".to_string())
        }
    }

    fn history_reindex(&self) -> Result<Option<serde_json::Value>, String> {
        #[cfg(feature = "history-search")]
        {
            let reindexed_sessions = nemesis_agent::history_search::reindex_session_logs();
            Ok(Some(serde_json::json!({
                "reindexed_sessions": reindexed_sessions,
            })))
        }

        #[cfg(not(feature = "history-search"))]
        Err("会话全文检索未编译进本构建（history-search 关）".to_string())
    }

    #[cfg_attr(not(feature = "memory"), allow(unused_variables))]
    async fn session_list(
        &self,
        ctx: &RequestContext,
        workspace: &str,
        query: Option<String>,
        limit: usize,
        offset: usize,
    ) -> Result<Option<serde_json::Value>, String> {
        // File-based scan is the primary source — works even without the memory
        // manager (when enhanced memory / ONNX is disabled). Each *.jsonl is one
        // session. This decouples the dashboard's "对话历史" from the vector stack.
        // BUG-20261102-302：全目录全量解析（逐行 JSON parse）直跑 tokio
        // worker 会占住 worker，spawn_blocking 移出（sessions.list 同款纪律）。
        let ws = workspace.to_string();
        let mut sessions = tokio::task::spawn_blocking(move || scan_session_logs(&ws))
            .await
            .map_err(|e| format!("logs.session_list task join failed: {e}"))??;

        // When episodic memory is available, enrich file entries with metadata
        // (model, triggerCluster) the raw chat log does not carry. Match by both
        // the file-stem id and its ':'-restored form (chat_log replaces ':' → '_').
        #[cfg(feature = "memory")]
        {
            if let Some(ref mgr) = ctx.state.memory_manager {
                let store = mgr.get_episodic_store();
                for s in sessions.iter_mut() {
                    let id = s["id"].as_str().unwrap_or("").to_string();
                    for key in [id.clone(), id.replace('_', ":")] {
                        if let Ok(eps) = store.get_session(&key).await {
                            if let Some(first) = eps.first() {
                                if let Some(m) = first.metadata.get("model").cloned() {
                                    s["model"] = serde_json::Value::String(m);
                                }
                                if eps.iter().any(|e| e.tags.iter().any(|t| t == "cluster")) {
                                    s["triggerCluster"] = serde_json::Value::Bool(true);
                                }
                            }
                            break;
                        }
                    }
                }
            }
        }

        // Optional BM25 keyword **filter** over session summaries (lexical,
        // independent of the memory manager). Drops non-matching sessions
        // (score <= 0) when `query` is supplied. NOTE: the inner relevance
        // sort here is immediately overridden by the recency re-sort below
        // (`session_recency_cmp`) — ordering is recency-first **by design**
        // (BUG-20261116-011); BM25 contributes matching only, not rank.
        #[cfg(feature = "memory")]
        {
            if let Some(q) = query.as_deref() {
                let qterms = nemesis_memory::retrieval::query_terms(q);
                if !qterms.is_empty() {
                    let docs: Vec<_> = sessions
                        .iter()
                        .map(|s| {
                            let text = format!(
                                "{} {} {}",
                                s["id"].as_str().unwrap_or(""),
                                s["firstMessage"].as_str().unwrap_or(""),
                                s["channel"].as_str().unwrap_or("")
                            );
                            nemesis_memory::retrieval::term_counts(
                                &nemesis_memory::retrieval::tokens(&text),
                            )
                        })
                        .collect();
                    let df = nemesis_memory::retrieval::document_frequency(&docs);
                    let total = docs.len();
                    let avg_len = if total == 0 {
                        0.0
                    } else {
                        docs.iter()
                            .map(|d| d.values().sum::<usize>() as f64)
                            .sum::<f64>()
                            / total as f64
                    };
                    let mut scored: Vec<_> = sessions
                        .into_iter()
                        .zip(docs)
                        .map(|(s, dc)| {
                            let len: usize = dc.values().sum();
                            let sc = nemesis_memory::retrieval::bm25_score(
                                &dc, len, &qterms, &df, total, avg_len,
                            );
                            (s, sc)
                        })
                        .filter(|(_, sc)| *sc > 0.0)
                        .collect();
                    scored
                        .sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                    sessions = scored.into_iter().map(|(s, _)| s).collect();
                }
            }
        }

        // 收尾恢复「最近活跃优先」（BM25 相关性排序之后）。BUG-20261116-011：
        // 此前用 lastTime 裸字典序重排——scan_session_logs 的 BUG-20261102-325
        // 纪律（解析成时间戳 + id 破平）没有跟进到本位点，秒内小数位自适应
        // 错压 + 混 offset 历史错序两形态都在。共用 [`session_recency_cmp`]。
        sessions.sort_by(session_recency_cmp);

        let total = sessions.len();
        let mut page: Vec<_> = sessions.into_iter().skip(offset).take(limit).collect();
        backfill_session_usage(ctx, &mut page);
        Ok(Some(serde_json::json!({
            "sessions": page,
            "total": total,
            "limit": limit,
            "offset": offset,
        })))
    }

    /// （2026-09-05） `logs.session_usage` —— 单会话的 LLM 用量聚合
    /// （请求条数 / 输入 token（完整输入 = prompt + cache_creation +
    /// cache_read，R2 2026-10-22 口径）/ 输出 token / 总成本）。
    /// 数据来自 `request_logs`（RequestLog.session_key 精确匹配）；无
    /// 数据库（usage 统计未启用）时诚实报错，前端静默降级为不展示。
    fn session_usage(
        &self,
        ctx: &RequestContext,
        session_id: &str,
        session_key: Option<&str>,
    ) -> Result<Option<serde_json::Value>, String> {
        let key = match session_key {
            Some(k) if !k.is_empty() => k.to_string(),
            _ if !session_id.is_empty() => session_usage_key(session_id),
            _ => return Err("session_id or session_key is required".to_string()),
        };
        let ds = ctx
            .state
            .data_store
            .as_ref()
            .ok_or_else(|| "usage data store not available".to_string())?;
        let agg = ds.aggregate_session_usage(&key)?;
        Ok(Some(serde_json::json!({
            "session_id": session_id,
            "session_key": key,
            "requests": agg.requests,
            "input_tokens": agg.input_tokens,
            "output_tokens": agg.output_tokens,
            "total_cost_usd": agg.total_cost_usd,
        })))
    }

    #[cfg_attr(not(feature = "memory"), allow(unused_variables))]
    async fn session_detail(
        &self,
        ctx: &RequestContext,
        workspace: &str,
        session: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        // Primary: read the session_logs file directly (decoupled from memory manager).
        // SAN-05：客户端 session 串进路径前过白名单消毒（磁盘 stem 本就是
        // sanitize_path_segment(key) 的产物，见 chat_log::log_path，对合法
        // 输入逐字节不变）——裸 join 可被 `..`/绝对路径顶替读工作区外
        // jsonl（同 fs.rs tree_in 的 F7 闸，BUG-HUNT R7）。
        // v3 双根（批次 1 (h)）：树内会话经 meta 锚解析（树内优先），
        // 存量/legacy 落平面旧位。
        let path = resolve_session_record_file(
            workspace,
            session,
            CHAT_LOG_FILE,
            &session_log_dir(workspace),
            ".jsonl",
        );
        // BUG-20261102-302：整会话 jsonl 全量解析（逐行 JSON parse）在 wire
        // 路径直跑 tokio worker，spawn_blocking 移出（sessions.export 同款
        // 纪律）。
        let raw_lines = {
            tokio::task::spawn_blocking(move || read_jsonl_lines(&path))
                .await
                .map_err(|e| format!("logs.session_detail task join failed: {e}"))?
        };
        #[cfg_attr(not(feature = "memory"), allow(unused_mut))]
        let mut messages: Vec<serde_json::Value> = raw_lines
            .into_iter()
            .map(|ln| {
                let mut msg = serde_json::json!({
                    "role": ln["role"].as_str().unwrap_or("user"),
                    "content": ln["content"].as_str().unwrap_or(""),
                    "timestamp": ln["timestamp"].as_str().unwrap_or(""),
                });
                // Surface cron origin marker (if this turn was fired by a
                // scheduled task) so the session browser can label/filter it.
                if let Some(id) = ln["cron_job_id"].as_str() {
                    msg["cron_job_id"] = serde_json::Value::String(id.to_string());
                }
                if let Some(name) = ln["cron_job_name"].as_str() {
                    msg["cron_job_name"] = serde_json::Value::String(name.to_string());
                }
                // 集群续行归属（2026-09-23）：刷新后历史重放同样显示「节点 X」
                // 徽章。缺字段 = 旧条目/非集群，不带该键。
                if let Some(node) = ln["source_node"].as_str() {
                    msg["source_node"] = serde_json::Value::String(node.to_string());
                }
                // 本 turn 声明式文件工具的变更清单（消息↔文件变更映射；
                // 会话级 diff 查看器的数据源）。缺字段 = 旧条目/无变更，
                // 不带该键。
                if let Some(fc) = ln["file_changes"].as_array() {
                    msg["file_changes"] = serde_json::Value::Array(fc.clone());
                }
                msg
            })
            .collect();

        // Best-effort: enrich messages with episodic tags (triggerCluster, toolCalls)
        // by index, when episodic memory is available and the session key matches.
        #[cfg(feature = "memory")]
        {
            if let Some(ref mgr) = ctx.state.memory_manager {
                let store = mgr.get_episodic_store();
                for key in [session.to_string(), session.replace('_', ":")] {
                    if let Ok(eps) = store.get_session(&key).await
                        && !eps.is_empty()
                    {
                        for (i, ep) in eps.iter().enumerate() {
                            if let Some(msg) = messages.get_mut(i) {
                                if ep.tags.iter().any(|t| t == "cluster") {
                                    msg["triggerCluster"] = serde_json::Value::Bool(true);
                                }
                                if let Some(n) = ep
                                    .metadata
                                    .get("tool_calls")
                                    .and_then(|s| s.parse::<u32>().ok())
                                {
                                    msg["toolCalls"] = serde_json::Value::Number(n.into());
                                }
                            }
                        }
                        break;
                    }
                }
            }
        }

        Ok(Some(serde_json::json!({
            "session": session,
            "messages": messages,
        })))
    }

    /// aggregate the session's projection ledger WITHOUT raw
    /// content — per round: injection sources with final-vec positions and
    /// content sizes, summary-cache usage, the voice-append marker. This is
    /// the「本轮注入了什么」view the session browser lacked. `available:false`
    /// when no ledger exists (pre-feature sessions / boundary-exempt turns).
    fn injection_summary(
        &self,
        workspace: &str,
        session: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        // v3 双根（批次 1 (h)）：台账写侧已分派（typed → home/replay.jsonl），
        // 读侧同式解析（树内优先，存量平面旧位）。
        let ledger = resolve_session_record_file(
            workspace,
            session,
            REPLAY_FILE,
            &boundary_dir(workspace),
            ".replay.jsonl",
        );
        let records = nemesis_agent::replay::load_projection_records_from(&ledger);
        if records.is_empty() {
            return Ok(Some(serde_json::json!({
                "available": false,
                "session": session,
                "rounds": [],
                "total_rounds": 0,
                "total_injections": 0,
            })));
        }

        let mut rounds = Vec::with_capacity(records.len());
        let mut total_injections = 0usize;
        for rec in &records {
            let injections: Vec<serde_json::Value> = rec
                .injections
                .iter()
                .map(|inj| {
                    // Aggregates only — never the raw content (the panel is a
                    // visibility aid, not a second copy of the prompt bytes).
                    serde_json::json!({
                        "source": inj.source,
                        "index": inj.index,
                        "role": inj.role,
                        "chars": inj.content.chars().count(),
                    })
                })
                .collect();
            total_injections += injections.len();
            let mut round = serde_json::json!({
                "round": rec.round,
                "trace_id": rec.trace_id,
                "ts": rec.ts,
                "messages_count": rec.messages_count,
                "history_len": rec.history_len_at_build,
                "injections": injections,
                "voice_append": rec.voice_append.is_some(),
                "summary_used": rec.summary_as_of.is_some(),
                "summary_covers_up_to":
                    rec.summary_as_of.as_ref().map(|s| s.covers_up_to),
            });
            // snapshot hashes when recorded (hash-only — the bodies live
            // in the content-addressed store, the panel stays a visibility
            // aid, not a second copy of the prompt bytes).
            if let Some(h) = &rec.system_prompt_sha256 {
                round["system_prompt_sha256"] = serde_json::json!(h);
            }
            if let Some(h) = &rec.tools_sha256 {
                round["tools_sha256"] = serde_json::json!(h);
            }
            rounds.push(round);
        }

        Ok(Some(serde_json::json!({
            "available": true,
            "session": session,
            "rounds": rounds,
            "total_rounds": rounds.len(),
            "total_injections": total_injections,
        })))
    }

    /// verify one recorded round end-to-end — rebuild the message
    /// list from the session store + projection ledger, then byte-compare
    /// against the recorded `NN.AI.Request.raw.json` `body.messages`.
    ///
    /// `request_id` (a `logs.requests` dir id) pins the recording directly;
    /// when omitted the dir is auto-resolved by fingerprint: latest dir whose
    /// envelope carries the requested round AND the ledger record's exact
    /// role sequence (scanned newest-first, capped — audit path, not hot).
    /// store 由调用方先经 [`replay_store_from_ctx`] 解析（BUG-20261106-024：
    /// 只碰 ctx 的便宜部分留在 async 侧，重活整体进阻塞线程）。
    fn replay_verify(
        &self,
        store: std::sync::Arc<nemesis_agent::session::SessionStore>,
        workspace: &str,
        session: &str,
        round: usize,
        request_id: Option<&str>,
        trace_id: Option<&str>,
    ) -> Result<Option<serde_json::Value>, String> {
        // v3 双根（批次 1 (h)）：同 injection_summary 的台账读面解析。
        let ledger = resolve_session_record_file(
            workspace,
            session,
            REPLAY_FILE,
            &boundary_dir(workspace),
            ".replay.jsonl",
        );
        let records = nemesis_agent::replay::load_projection_records_from(&ledger);
        let rec = match records
            .iter()
            .rev()
            .find(|r| r.round == round && trace_id.is_none_or(|t| r.trace_id == t))
        {
            Some(r) => r.clone(),
            None => {
                return Ok(Some(serde_json::json!({
                    "ok": false,
                    "verdict": "no_ledger",
                    "session": session,
                    "round": round,
                    "note": "该会话/轮次没有注入台账记录（旧会话或豁免轮次），无法逐字节重放",
                })));
            }
        };

        // Locate the recorded request envelope.
        // v3 批次 3读侧跟进（与 logs.requests 同根的失明修复）：树内
        // 会话的报文住在会话 `llm/`（meta 锚解析；树内定形与存量绑定
        // 扁平位两形态），安全网落
        // `request_logs/_no_session/` 二级。自动匹配按会话 llm/ →
        // request_logs 一级 → _no_session 二级顺序扫描（v3 前单臂只扫
        // 一级 = 定形入树会话的重放定位失明）。显式 request_id 照旧
        // （parse 闸 + 裸名 join 一级——参数语义 = request_logs 家族目录 id，
        // 带路径段的 id 被 parse 闸诚实拒绝）。
        let resolved_dir: Result<Option<PathBuf>, String> = match request_id {
            Some(id) => {
                if parse_request_dir_name(id).is_none() {
                    return Ok(Some(serde_json::json!({
                        "ok": false,
                        "verdict": "no_recording",
                        "session": session,
                        "round": round,
                        "request_id": id,
                        "note": "request_id 不是合法的请求目录名（{ts}_{rand}）",
                    })));
                }
                Ok(Some(request_log_dir(workspace).join(id)))
            }
            None => {
                // BUG-20261227-077：候选目录/信封读取错误 loud——伪装成
                // 「没找到」= replay_verify 误报 no_recording（与本函数
                // 「不得把整个目录当成无记录」的逐文件纪律同源，升至
                // 目录/条目层）。
                let roles = &rec.roles;
                let count = rec.messages_count;
                let mut found: Option<PathBuf> = None;
                let mut search_err: Option<String> = None;
                // ① 会话 llm/（树内定形 + 存量绑定扁平位的主位；与写侧
                // resolve_llm_log_dir 同源两形态——本地复抄漏扁平臂 =
                // BUG-20261204-031；未绑定/目录缺席 = 跳过）
                if let Some(llm) = resolve_session_llm_dir(workspace, session) {
                    match list_subdirs_sorted_desc(&llm) {
                        Ok(subs) => {
                            for dir in subs.into_iter().take(200) {
                                match envelope_matches_round(&dir, round, roles, count) {
                                    Ok(true) => {
                                        found = Some(dir);
                                        break;
                                    }
                                    Ok(false) => {}
                                    Err(e) => {
                                        search_err = Some(e);
                                        break;
                                    }
                                }
                            }
                        }
                        Err(e) => search_err = Some(e),
                    }
                }
                // ② request_logs 一级（存量平面会话报文 + 历史目录）
                if found.is_none() && search_err.is_none() {
                    match list_subdirs_sorted_desc(&request_log_dir(workspace)) {
                        Ok(subs) => {
                            for dir in subs.into_iter().take(200) {
                                match envelope_matches_round(&dir, round, roles, count) {
                                    Ok(true) => {
                                        found = Some(dir);
                                        break;
                                    }
                                    Ok(false) => {}
                                    Err(e) => {
                                        search_err = Some(e);
                                        break;
                                    }
                                }
                            }
                        }
                        Err(e) => search_err = Some(e),
                    }
                }
                // ③ _no_session 二级（安全网：不可解析归属的报文）
                if found.is_none() && search_err.is_none() {
                    let ns = request_log_dir(workspace).join(NO_SESSION_DIR);
                    match list_subdirs_sorted_desc(&ns) {
                        Ok(subs) => {
                            for dir in subs.into_iter().take(200) {
                                match envelope_matches_round(&dir, round, roles, count) {
                                    Ok(true) => {
                                        found = Some(dir);
                                        break;
                                    }
                                    Ok(false) => {}
                                    Err(e) => {
                                        search_err = Some(e);
                                        break;
                                    }
                                }
                            }
                        }
                        Err(e) => search_err = Some(e),
                    }
                }
                if let Some(e) = search_err {
                    return Err(e);
                }
                Ok(found)
            }
        };
        let resolved_dir = resolved_dir?;
        let Some(dir) = resolved_dir else {
            return Ok(Some(serde_json::json!({
                "ok": false,
                "verdict": "no_recording",
                "session": session,
                "round": round,
                "note": "在会话 llm/ 与 request_logs（含 _no_session 安全网）中都找不到匹配该轮次的原始请求目录（可显式传 request_id；注：raw envelope 依赖 logging.llm.save_raw=true——出厂默认 false 从不落盘 raw.json，开启前的旧轮次不会补录）",
            })));
        };
        let Some(recorded) = read_round_envelope(&dir, round)? else {
            return Ok(Some(serde_json::json!({
                "ok": false,
                "verdict": "no_recording",
                "session": session,
                "round": round,
                "request_id": dir.file_name().and_then(|n| n.to_str()).unwrap_or(""),
                "note": "该请求目录中没有此轮次的 raw.json 记录（raw envelope 依赖 logging.llm.save_raw=true——出厂默认 false 只有 markdown 形态）",
            })));
        };

        // Session store resolution moved to [`replay_store_from_ctx`] —
        // the caller resolves it (ctx access only) before the blocking
        // thread picks up the heavy scan/verify work.
        // Store lookups key on the RAW session key; the ledger record carries
        // it (the request `session` param is the sanitized file stem).
        let store_key = if rec.session_key.is_empty() {
            session.to_string()
        } else {
            rec.session_key.clone()
        };

        let request_id_str = dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let base = serde_json::json!({
            "session": session,
            "round": round,
            "request_id": request_id_str,
        });
        let obj = base.as_object().expect("base is an object").clone();

        match nemesis_agent::replay::verify_session_round_in(
            &store, &ledger, &store_key, round, trace_id, &recorded,
        ) {
            Ok(nemesis_agent::replay::ReplayCheck::ByteExact) => {
                let mut o = obj;
                o.insert("ok".into(), serde_json::json!(true));
                o.insert("verdict".into(), serde_json::json!("byte_exact"));
                o.insert("note".into(), serde_json::json!("重放与原始请求逐字节一致"));
                Ok(Some(serde_json::Value::Object(o)))
            }
            Ok(nemesis_agent::replay::ReplayCheck::DegradedSubsequence { note, verdict }) => {
                let mut o = obj;
                let ok = verdict.is_ok();
                o.insert("ok".into(), serde_json::json!(ok));
                o.insert("verdict".into(), serde_json::json!("degraded_subsequence"));
                o.insert("note".into(), serde_json::json!(note));
                if let Err(ref msg) = verdict {
                    o.insert(
                        "first_diff".into(),
                        serde_json::json!({
                            "index": 0, "kind": "subsequence", "detail": msg,
                        }),
                    );
                }
                Ok(Some(serde_json::Value::Object(o)))
            }
            Ok(nemesis_agent::replay::ReplayCheck::Unavailable { needed, available }) => {
                let mut o = obj;
                o.insert("ok".into(), serde_json::json!(false));
                o.insert("verdict".into(), serde_json::json!("unavailable"));
                o.insert(
                    "note".into(),
                    serde_json::json!("台账存在，但所需历史已被裁剪，无法逐字节重放（不伪造）"),
                );
                o.insert("needed".into(), serde_json::json!(needed));
                o.insert("available".into(), serde_json::json!(available));
                Ok(Some(serde_json::Value::Object(o)))
            }
            Err(diff) => {
                let mut o = obj;
                o.insert("ok".into(), serde_json::json!(false));
                o.insert("verdict".into(), serde_json::json!("mismatch"));
                o.insert(
                    "first_diff".into(),
                    serde_json::json!({
                        "index": diff.index,
                        "kind": diff.kind,
                        "detail": diff.detail,
                    }),
                );
                Ok(Some(serde_json::Value::Object(o)))
            }
        }
    }

    /// resolve the spill root the same way the agent factory points it —
    /// the live loop's root first, else `<workspace>/logs/spill`（2026-08-31
    /// 迁回 workspace，U4 设计指定位置；restrict_to_workspace 内 agent 可回读）。
    fn spill_root_for(ctx: &RequestContext) -> Option<PathBuf> {
        if let Some(al) = ctx.state.agent_loop.read().as_ref()
            && let Some(root) = al.spill_root_path()
        {
            return Some(root);
        }
        let home = crate::handlers::require_home(ctx).ok()?;
        Some(nemesis_path::resolve_spill_dir_in_workspace(
            &nemesis_path::workspace_dir(Path::new(home)),
        ))
    }

    /// 全部 spill 根（BUG-20261213-041）：写入位 2026-12-01 批次 2 起优先
    /// 会话 home（`agents/<…>/home/spill/<session>/`），本解析在 loop 根之外
    /// 枚举会话 home 树全部 `home/spill`——状态卡/清理面跟写入位同视野。
    fn spill_roots_for(ctx: &RequestContext) -> Option<(PathBuf, Vec<PathBuf>)> {
        let root = Self::spill_root_for(ctx)?;
        let home = crate::handlers::require_home(ctx).ok()?;
        let workspace = nemesis_path::workspace_dir(Path::new(home));
        let homes = nemesis_agent::spill::session_home_spill_dirs(&workspace);
        Some((root, homes))
    }

    /// (spill 状态卡): read-only spill-tree aggregate + the retention
    /// config so the card can explain what cleanup WOULD do. root 由调用方
    /// 先经 [`Self::spill_root_for`] 解析（BUG-20261106-024：树 walk 移
    /// 阻塞线程）。
    fn spill_status(
        &self,
        root: &Path,
        home_roots: &[PathBuf],
    ) -> Result<Option<serde_json::Value>, String> {
        // BUG-20261213-041：跨根聚合（loop 平面位 + 会话 home 树全部
        // `home/spill`）——写入位优先会话 home 后单根视野恒空卡。
        let mut st = nemesis_agent::spill::status(root);
        for r in home_roots {
            let s = nemesis_agent::spill::status(r);
            st.files += s.files;
            st.bytes += s.bytes;
            if st.oldest.is_none() {
                st.oldest = s.oldest;
            }
        }
        let retention_days = spill_retention_days();
        Ok(Some(serde_json::json!({
            "root": root.display().to_string(),
            "home_roots": home_roots.len(),
            "files": st.files,
            "bytes": st.bytes,
            "oldest": st.oldest,
            "retention_days": retention_days,
            "threshold_chars": nemesis_agent::spill::SPILL_THRESHOLD_CHARS,
        })))
    }

    /// (spill 状态卡): run one retention sweep NOW (config retention; 0 =
    /// disabled → no-op) and return the deleted count plus the fresh status.
    fn spill_cleanup(
        &self,
        root: &Path,
        home_roots: &[PathBuf],
    ) -> Result<Option<serde_json::Value>, String> {
        let retention_days = spill_retention_days();
        let mut deleted = 0usize;
        if retention_days > 0 {
            deleted += nemesis_agent::spill::cleanup_expired(root, retention_days);
            for r in home_roots {
                deleted += nemesis_agent::spill::cleanup_expired(r, retention_days);
            }
        }
        let mut st = nemesis_agent::spill::status(root);
        for r in home_roots {
            let s = nemesis_agent::spill::status(r);
            st.files += s.files;
            st.bytes += s.bytes;
            if st.oldest.is_none() {
                st.oldest = s.oldest;
            }
        }
        Ok(Some(serde_json::json!({
            "deleted": deleted,
            "retention_days": retention_days,
            "root": root.display().to_string(),
            "home_roots": home_roots.len(),
            "files": st.files,
            "bytes": st.bytes,
            "oldest": st.oldest,
        })))
    }

    /// C（2026-11-22 批二）：十八族日志占用统计（数据治理 TAB 占用条）。
    /// on-demand 递归游走，返回每族 `{bytes, entries}`；族→路径映射与
    /// 清扫器 `nemesisbot::logs_sweeper::sweep_workspace_logs` 同构（可独立
    /// resolver 的族复用 nemesis-path 写端真相源，无 resolver 的族与写端
    /// 同构拼装——清扫侧真相源在 nemesisbot crate，本表是读侧镜像；
    /// BUG-20261127-035：族增删两侧需同步，2026-11-24 补 forge_learn 族时
    /// 曾漏本表；2026-12-07 补 content_safety_patrol 族两侧同批落地）。
    /// `entries` = 递归文件件数（目录不计数；heartbeat 单文件在场=1；
    /// ziwei 三根合计）。族缺席 = 0/0（诚实上报，不区分「没开过」与
    /// 「TTL 刚清完」）。纯只读，不动任何文件。
    fn usage(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let ws = Path::new(workspace);
        let logs_root = nemesis_path::logs_dir_in_workspace(ws);
        let mut families = serde_json::Map::new();
        let mut total_bytes = 0u64;
        let mut total_entries = 0u64;
        let mut push = |name: &str, stats: (u64, u64)| {
            total_bytes += stats.0;
            total_entries += stats.1;
            families.insert(
                name.to_string(),
                serde_json::json!({ "bytes": stats.0, "entries": stats.1 }),
            );
        };
        // 十六目录族（次序 = 清扫器 sweep_workspace_logs 同构）。
        for (name, dir) in [
            (
                "session_logs",
                nemesis_path::resolve_session_logs_dir_in_workspace(ws),
            ),
            (
                "boundary",
                nemesis_path::resolve_boundary_events_dir_in_workspace(ws),
            ),
            (
                "request_logs",
                nemesis_path::resolve_request_logs_dir_in_workspace(ws),
            ),
            ("terminal", logs_root.join("terminal")),
            ("event_ledger", logs_root.join("event_ledger")),
            (
                "trash",
                nemesis_path::resolve_trash_sessions_dir_in_workspace(ws),
            ),
            (
                "gateway",
                nemesis_path::resolve_gateway_logs_dir_in_workspace(ws),
            ),
            (
                "cluster_logs",
                nemesis_path::resolve_cluster_logs_dir_in_workspace(ws),
            ),
            ("eval", logs_root.join("eval")),
            ("capture", logs_root.join("capture")),
            ("dreaming", logs_root.join("dreaming")),
            ("calibration", logs_root.join("calibration")),
            ("deliveries", logs_root.join("deliveries")),
            ("exec_checkpoints", logs_root.join("exec_checkpoints")),
            // BUG-20261127-035：forge_learn 第十七族（2026-11-24 清扫器补族
            // 时漏了本读侧镜像）——不在 logs/ 根下，写端 forge.rs trace_dir
            // = `<ws>/forge/learn/{ts}_{trigger}/`，与清扫器 sweep_workspace_logs
            // 同构拼装（ziwei 跨根先例同款）。
            ("forge_learn", ws.join("forge").join("learn")),
            // content_safety_patrol 第十八族（2026-12-07 国标巡检台账批，
            // 与清扫器补族两侧同批）：`logs/content_safety_patrol/
            // {UTC 秒级 ts}.json` 平铺报告文件族，写端
            // content_safety_patrol.rs 同构拼装。
            (
                "content_safety_patrol",
                logs_root.join("content_safety_patrol"),
            ),
        ] {
            push(name, walk_dir_stats(&dir));
        }
        // 非目录形态两族：heartbeat 已知单文件；ziwei 混合三根
        // （logs/ziwei + reports/ziwei-verify + reports/ziwei-recover，
        // reports/{dest} 用户点名输出不在族内——清扫器同口径）。
        push("heartbeat", file_stats(&logs_root.join("heartbeat.log")));
        let mut zy = (0u64, 0u64);
        for root in [
            logs_root.join("ziwei"),
            ws.join("reports").join("ziwei-verify"),
            ws.join("reports").join("ziwei-recover"),
        ] {
            let part = walk_dir_stats(&root);
            zy.0 += part.0;
            zy.1 += part.1;
        }
        push("ziwei", zy);
        Ok(Some(serde_json::json!({
            "families": families,
            "total_bytes": total_bytes,
            "total_entries": total_entries,
        })))
    }
}

/// retention config with the same default as `AgentDefaults`
/// (`default_spill_retention_days` = 7); the live ConfigStore when absent
/// (tests / early boot) falls back to that default.
fn spill_retention_days() -> u64 {
    nemesis_config::load_live()
        .map(|c| c.agents.defaults.spill_retention_days.max(0) as u64)
        .unwrap_or(7)
}

// ---------------------------------------------------------------------------
// Request / cluster log entry builders (parse raw.json + .md files)
// ---------------------------------------------------------------------------

/// Build a top-level LlmRequestEntry summary from a request_logs/{ts}_{rand}/ dir.
fn build_request_entry(
    dir: &Path,
    id: &str,
    ts: &str,
    is_aux: bool,
) -> Result<serde_json::Value, String> {
    let files = sorted_files(dir)?;

    let mut model = String::new();
    let mut total_duration_ms: u64 = 0;
    let mut total_tool_calls: usize = 0;
    let mut max_round: usize = 0;
    let mut first_message = String::new();
    let mut final_duration_ms: u64 = 0;
    let mut final_rounds: usize = 0;

    for path in &files {
        let name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        let ftype = file_type_name(&name);

        if ftype == "request.md" {
            if let Ok(content) = std::fs::read_to_string(path) {
                first_message = extract_md_first_message(&content);
            }
        } else if ftype == "AI.Request.raw.json" {
            if let Ok(content) = std::fs::read_to_string(path)
                && let Ok(envelope) = serde_json::from_str::<serde_json::Value>(&content)
            {
                if model.is_empty() {
                    model = envelope
                        .get("body")
                        .and_then(|b| b.get("model"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                }
                if let Some(r) = envelope.get("round").and_then(|v| v.as_u64())
                    && (r as usize) > max_round
                {
                    max_round = r as usize;
                }
            }
        } else if ftype == "AI.Response.raw.json" {
            if let Ok(content) = std::fs::read_to_string(path)
                && let Ok(envelope) = serde_json::from_str::<serde_json::Value>(&content)
            {
                if let Some(d) = envelope.get("duration_ms").and_then(|v| v.as_u64()) {
                    total_duration_ms = total_duration_ms.saturating_add(d);
                }
                let tool_count = envelope
                    .get("body")
                    .and_then(|b| b.get("choices"))
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("message"))
                    .and_then(|m| m.get("tool_calls"))
                    .and_then(|t| t.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                total_tool_calls += tool_count;
            }
        } else if ftype == "response.md"
            && let Ok(content) = std::fs::read_to_string(path)
        {
            if let Some(d) = extract_md_header(&content, "Total Duration")
                && let Some(ms) = parse_duration_seconds(&d)
            {
                final_duration_ms = ms;
            }
            if let Some(r) = extract_md_header(&content, "LLM Rounds")
                && let Ok(n) = r.parse::<usize>()
            {
                final_rounds = n;
            }
        }
    }

    // Prefer the final-response.md Total Duration (covers all rounds including
    // local tool execution time between LLM calls); fall back to sum of raw response durations.
    let duration_ms = if final_duration_ms > 0 {
        final_duration_ms
    } else {
        total_duration_ms
    };
    let message_count = if final_rounds > 0 {
        final_rounds
    } else {
        max_round
    };

    Ok(serde_json::json!({
        "id": id,
        "timestamp": ts,
        "model": model,
        "duration_ms": duration_ms,
        "toolCallCount": total_tool_calls,
        "messageCount": message_count,
        "firstMessage": first_message,
        "isAux": is_aux,
        "iterations": [],
    }))
}

/// Build a top-level ClusterTaskEntry summary from a cluster task dir.
fn build_cluster_task_entry(
    dir: &Path,
    device: &str,
    task_id: &str,
    ts_str: &str,
    local_node: &Option<String>,
) -> Result<serde_json::Value, String> {
    let files = sorted_files(dir)?;

    let mut first_message = String::new();
    let mut total_tool_calls: usize = 0;
    let mut total_duration_ms: u64 = 0;
    let mut has_error = false;
    let mut last_was_response = false;
    let mut final_duration_ms: u64 = 0;

    for path in &files {
        let name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        let ftype = file_type_name(&name);

        if ftype == "request.md" {
            if let Ok(content) = std::fs::read_to_string(path) {
                first_message = extract_md_first_message(&content);
            }
        } else if ftype == "AI.Response.raw.json" {
            if let Ok(content) = std::fs::read_to_string(path)
                && let Ok(envelope) = serde_json::from_str::<serde_json::Value>(&content)
            {
                if let Some(d) = envelope.get("duration_ms").and_then(|v| v.as_u64()) {
                    total_duration_ms = total_duration_ms.saturating_add(d);
                }
                let tool_count = envelope
                    .get("body")
                    .and_then(|b| b.get("choices"))
                    .and_then(|c| c.get(0))
                    .and_then(|c| c.get("message"))
                    .and_then(|m| m.get("tool_calls"))
                    .and_then(|t| t.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                total_tool_calls += tool_count;
            }
        } else if ftype == "Local.md" {
            if let Ok(content) = std::fs::read_to_string(path)
                && local_md_has_error_section(&content)
            {
                has_error = true;
            }
            last_was_response = false;
        } else if ftype == "response.md" {
            if let Ok(content) = std::fs::read_to_string(path)
                && let Some(d) = extract_md_header(&content, "Total Duration")
                && let Some(ms) = parse_duration_seconds(&d)
            {
                final_duration_ms = ms;
            }
            last_was_response = true;
        }
    }

    let direction = match local_node {
        Some(local) if local == device => "outbound",
        Some(_) => "inbound",
        None => "unknown",
    };
    let peer_node = if direction == "inbound" {
        device.to_string()
    } else {
        String::new()
    };
    let status = if has_error {
        "failed"
    } else if last_was_response {
        "completed"
    } else {
        "unknown"
    };
    let duration_ms = if final_duration_ms > 0 {
        final_duration_ms
    } else {
        total_duration_ms
    };

    Ok(serde_json::json!({
        "id": task_id,
        "timestamp": ts_str,
        "duration_ms": duration_ms,
        "direction": direction,
        "peerNode": peer_node,
        "action": "",
        "firstMessage": first_message,
        "toolCallCount": total_tool_calls,
        "status": status,
        "iterations": [],
    }))
}

/// Parse "**Duration**: 4.2s" → 4200 (ms).
fn parse_duration_seconds(value: &str) -> Option<u64> {
    let s = value.trim().trim_end_matches('s');
    let f: f64 = s.parse().ok()?;
    if f.is_finite() && f >= 0.0 {
        Some((f * 1000.0) as u64)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Iteration parsing (group by `round` field in raw.json envelopes)
// ---------------------------------------------------------------------------

#[derive(Default)]
struct IterationFiles {
    request: Option<PathBuf>,
    response: Option<PathBuf>,
    locals: Vec<PathBuf>,
    round: usize,
}

/// Walk the files of a dir, grouping them into iterations by the `round` field
/// in `*.AI.Request.raw.json` / `*.AI.Response.raw.json` envelopes.
///
/// Rules:
/// - Each AI.Request.raw.json opens a new iteration (round taken from envelope).
/// - The matching AI.Response.raw.json is the one with the same `round`.
/// - All Local.md files between the iteration's AI.Request and the next iteration's
///   AI.Request attach to this iteration.
fn parse_request_iterations(dir: &Path) -> Result<serde_json::Value, String> {
    let files = sorted_files(dir)?;

    // First pass: collect raw.json envelopes by file path so we know their round.
    let mut iterations: Vec<IterationFiles> = Vec::new();
    let mut pending_locals: Vec<PathBuf> = Vec::new();

    for path in &files {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let ftype = file_type_name(name);

        match ftype {
            "AI.Request.raw.json" => {
                let round = read_json_round(path).unwrap_or(iterations.len() + 1);
                // Attach any pending locals to the previous iteration (if any).
                if let Some(prev) = iterations.last_mut() {
                    prev.locals.append(&mut pending_locals);
                } else {
                    // Locals appeared before any AI.Request — drop them.
                    pending_locals.clear();
                }
                iterations.push(IterationFiles {
                    request: Some(path.clone()),
                    response: None,
                    locals: Vec::new(),
                    round,
                });
            }
            "AI.Response.raw.json" => {
                let round = read_json_round(path).unwrap_or(0);
                // Match against the iteration with the same round, fallback to last.
                let len = iterations.len();
                let target_idx = iterations
                    .iter()
                    .rev()
                    .position(|it| it.round == round)
                    .map(|rev_idx| len.saturating_sub(1).saturating_sub(rev_idx));
                let target = match target_idx {
                    Some(idx) => iterations.get_mut(idx),
                    None => iterations.last_mut(),
                };
                if let Some(it) = target {
                    it.response = Some(path.clone());
                } else {
                    // Response without request — create stub.
                    iterations.push(IterationFiles {
                        request: None,
                        response: Some(path.clone()),
                        locals: Vec::new(),
                        round,
                    });
                }
            }
            "Local.md" => {
                if let Some(it) = iterations.last_mut() {
                    it.locals.push(path.clone());
                } else {
                    pending_locals.push(path.clone());
                }
            }
            _ => {}
        }
    }

    let result: Vec<serde_json::Value> = iterations
        .iter()
        .enumerate()
        .map(|(idx, group)| build_iteration_json(group, idx))
        .collect();
    Ok(serde_json::Value::Array(result))
}

/// Read the `round` field from a raw.json envelope. Returns None on any IO/parse error.
fn read_json_round(path: &Path) -> Option<usize> {
    let content = std::fs::read_to_string(path).ok()?;
    let envelope: serde_json::Value = serde_json::from_str(&content).ok()?;
    envelope
        .get("round")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
}

/// cheap fingerprint check — does this request dir contain a raw
/// request envelope for `round` whose role sequence matches the ledger record?
/// The request envelope itself carries no session key, so role-sequence +
/// round + messages-count is the identity proxy used to auto-locate it.
fn envelope_matches_round(
    dir: &Path,
    round: usize,
    roles: &[String],
    messages_count: usize,
) -> Result<bool, String> {
    let recorded = match read_round_envelope(dir, round)? {
        Some(r) => r,
        None => return Ok(false),
    };
    if recorded.len() != messages_count {
        return Ok(false);
    }
    Ok(recorded
        .iter()
        .zip(roles.iter())
        .all(|(msg, role)| msg.get("role").and_then(|v| v.as_str()) == Some(role.as_str())))
}

/// read `body.messages` from the raw.json envelope in `dir` that
/// carries the requested `round` (files are `{NN}.{TYPE}` pairs; only
/// `AI.Request.raw.json` entries qualify). Returns None if no such file.
fn read_round_envelope(dir: &Path, round: usize) -> Result<Option<Vec<serde_json::Value>>, String> {
    for f in sorted_files(dir)? {
        // 单个文件的异常（损坏/非 UTF8 名/被占用）只跳过该文件，不得把
        // 整个目录当成「无记录」（否则 replay_verify 误报 no_recording）。
        let Some(name) = f.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if file_type_name(name) != "AI.Request.raw.json" {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&f) else {
            continue;
        };
        let Ok(envelope) = serde_json::from_str::<serde_json::Value>(&content) else {
            continue;
        };
        if envelope.get("round").and_then(|v| v.as_u64()) != Some(round as u64) {
            continue;
        }
        return Ok(envelope
            .pointer("/body/messages")
            .and_then(|m| m.as_array())
            .cloned());
    }
    Ok(None)
}

/// Build a single LlmIteration JSON from a grouped set of files.
fn build_iteration_json(group: &IterationFiles, index: usize) -> serde_json::Value {
    // Request: model + messages
    let (model, messages) = group
        .request
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|c| serde_json::from_str::<serde_json::Value>(&c).ok())
        .map(|env| {
            let body = env.get("body");
            let model = body
                .and_then(|b| b.get("model"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let messages = body
                .and_then(|b| b.get("messages"))
                .and_then(|m| m.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|m| {
                            let role = m
                                .get("role")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            // content may be a string or an array of content parts.
                            let content = stringify_message_content(m.get("content"));
                            serde_json::json!({ "role": role, "content": content })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            (model, messages)
        })
        .unwrap_or_default();

    // Response: content + tool_calls + duration_ms + finish_reason
    let (response_content, response_tool_calls, duration_ms, finish_reason, usage) = group
        .response
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|c| serde_json::from_str::<serde_json::Value>(&c).ok())
        .map(|env| {
            let dur = env.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(0);
            let body = env.get("body");
            let choice = body.and_then(|b| b.get("choices")).and_then(|c| c.get(0));
            let message = choice.and_then(|c| c.get("message"));
            let content = stringify_message_content(message.and_then(|m| m.get("content")));
            let finish = choice
                .and_then(|c| c.get("finish_reason"))
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let tool_calls = message
                .and_then(|m| m.get("tool_calls"))
                .and_then(|t| t.as_array())
                .map(|arr| {
                    arr.iter()
                        .map(|tc| {
                            let id = tc
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let func = tc.get("function");
                            let name = func
                                .and_then(|f| f.get("name"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let args_str = func
                                .and_then(|f| f.get("arguments"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let args_val: serde_json::Value = serde_json::from_str(&args_str)
                                .unwrap_or_else(|_| serde_json::Value::String(args_str.clone()));
                            serde_json::json!({
                                "id": id,
                                "name": name,
                                "args": args_val,
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let usage = body
                .and_then(|b| b.get("usage"))
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            (content, tool_calls, dur, finish, usage)
        })
        .unwrap_or_default();

    // Tool results: parse Local.md files. Multiple Local.md may exist for one round.
    let tool_results: Vec<serde_json::Value> = group
        .locals
        .iter()
        .flat_map(|p| match std::fs::read_to_string(p) {
            Ok(content) => parse_local_tool_results(&content),
            Err(_) => Vec::new(),
        })
        .collect();

    let mut response = serde_json::json!({
        "content": response_content,
        "toolCalls": response_tool_calls,
        "duration_ms": duration_ms,
    });
    if !finish_reason.is_empty() {
        response.as_object_mut().map(|m| {
            m.insert(
                "finish_reason".into(),
                serde_json::Value::String(finish_reason),
            )
        });
    }
    if !usage.is_null() {
        response
            .as_object_mut()
            .map(|m| m.insert("usage".into(), usage));
    }

    serde_json::json!({
        "index": index,
        "round": group.round,
        "request": {
            "model": model,
            "messages": messages,
        },
        "response": response,
        "toolResults": tool_results,
    })
}

/// Convert an OpenAI-style `content` field (string OR array of parts) into a plain string.
fn stringify_message_content(content: Option<&serde_json::Value>) -> String {
    match content {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(arr)) => arr
            .iter()
            .filter_map(|part| {
                part.get("text")
                    .and_then(|v| v.as_str())
                    .or_else(|| part.get("content").and_then(|v| v.as_str()))
                    .map(|s| s.to_string())
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

/// Parse `## Operation N: Tool Execution` blocks from a Local.md.
///
/// BUG-20261201-124：围栏感知解析。写入端（`request_logger::log_local_operations`）
/// 对 Arguments/Result/Error 内容自适应反引号围栏化（BUG-20261126-122 横扫
/// 7 处写点），本读端是那次横扫漏收编的消费方——旧实现只跳过围栏边界行
/// （```` ``` ```` 前缀 continue），围栏内内容行照常进结构指令解析：工具
/// 输出含 `### Error` 行 → 成功结果伪造成 `{"status","error"}` 形态；含
/// `## Operation` 行 → 幻影操作；含 `**Name**:`/`**Status**:` 行 → 字段
/// 污染；含 `---` 行 → 提前 flush 截断尾段。现跟踪围栏开闭，语义镜像
/// `local_md_has_error_section`（122 读端修复范本）：开栏 = ≥3 反引号行
/// 且 info 串不含反引号（阈值 3 兼容历史定长围栏；写盘端自适应围栏恒
/// ≥4，同样命中）；闭栏 = ≥开栏长度的纯反引号行（首尾空白可容忍）。
/// 围栏内内容行只归档进当前活跃节正文，绝不当结构指令。
fn parse_local_tool_results(content: &str) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let mut current_name = String::new();
    let mut current_status = String::new();
    let mut current_args = String::new();
    let mut current_result = String::new();
    let mut current_error = String::new();
    let mut current_duration_ms: u64 = 0;
    let mut in_op = false;
    let mut in_args = false;
    let mut in_result = false;
    let mut in_error = false;
    let mut in_duration = false;
    // BUG-20261201-124：当前开放围栏的反引号长度（None = 不在围栏内）。
    let mut fence_open: Option<usize> = None;

    let flush = |out: &mut Vec<serde_json::Value>,
                 name: &mut String,
                 status: &mut String,
                 args: &mut String,
                 result: &mut String,
                 error: &mut String,
                 duration_ms: &mut u64| {
        if name.is_empty() {
            return;
        }
        let result_val: serde_json::Value = if !error.is_empty() {
            serde_json::json!({ "status": status.clone(), "error": error.clone() })
        } else {
            serde_json::json!({
                "status": status.clone(),
                "output": result.clone(),
            })
        };
        let mut obj = serde_json::json!({
            "callId": name.clone(),
            "name": name.clone(),
            "result": result_val,
        });
        if let Some(o) = obj.as_object_mut() {
            if !args.is_empty() {
                let parsed: serde_json::Value = serde_json::from_str(args.trim())
                    .unwrap_or_else(|_| serde_json::Value::String(args.trim().to_string()));
                o.insert("args".into(), parsed);
            }
            if *duration_ms > 0 {
                o.insert(
                    "duration_ms".into(),
                    serde_json::Value::Number((*duration_ms).into()),
                );
            }
        }
        out.push(obj);
        name.clear();
        status.clear();
        args.clear();
        result.clear();
        error.clear();
        *duration_ms = 0;
    };

    for line in content.lines() {
        let trimmed = line.trim();
        // BUG-20261201-124：围栏开闭检测（语义镜像 local_md_has_error_section，
        // 判定规则与 read_md_section/CommonMark 一致，仅开栏阈值放宽到 3
        // 覆盖历史定长围栏）。闭栏 = ≥开栏长度 + 纯反引号行；开栏 = ≥3
        // 反引号且 info 串不含反引号；两者都不满足的反引号行（如 4 反引号
        // 围栏内的 ``` 行）是内容。run 是 ASCII 反引号计数 = 字节索引，
        // `&trimmed[run..]` 切片安全。位置必须在 `## Operation` 头检查**之前**
        // （循环体最顶部）——围栏内内容行不得命中任何结构分支，含最顶部的
        // op 头。
        let run = trimmed.chars().take_while(|&c| c == '`').count();
        if run >= 3 {
            let rest = &trimmed[run..];
            if let Some(open) = fence_open {
                if run >= open && rest.chars().all(char::is_whitespace) {
                    fence_open = None; // 闭栏（≥开栏长度 + 纯反引号行）
                    continue;
                }
            } else if !rest.contains('`') {
                fence_open = Some(run); // 开栏（info 串可有，反引号不可有）
                continue;
            }
        }
        if fence_open.is_some() {
            // 围栏内内容行：只归档进当前活跃节正文，绝不当结构指令/字段
            // 头/分隔符（写入端对 Arguments/Result/Error 自适应围栏化，
            // 正文里的 `### Error` / `---` / `**Name**:` 行是工具输出原文）。
            // Duration 值行消费保留（写入端 Duration 节无围栏，此臂只为
            // 手写日志的畸形围栏保留旧宽容行为）。
            if in_duration {
                in_duration = false;
                let s = trimmed.trim_end_matches('s');
                if let Ok(f) = s.parse::<f64>() {
                    current_duration_ms = (f * 1000.0) as u64;
                }
                continue;
            }
            if in_args {
                current_args.push_str(line);
                current_args.push('\n');
            } else if in_result {
                current_result.push_str(line);
                current_result.push('\n');
            } else if in_error {
                current_error.push_str(line);
                current_error.push('\n');
            }
            continue;
        }
        if trimmed.starts_with("## Operation ") {
            // flush previous
            if in_op {
                flush(
                    &mut out,
                    &mut current_name,
                    &mut current_status,
                    &mut current_args,
                    &mut current_result,
                    &mut current_error,
                    &mut current_duration_ms,
                );
            }
            in_op = true;
            in_args = false;
            in_result = false;
            in_error = false;
            in_duration = false;
            continue;
        }
        if !in_op {
            continue;
        }
        // Section markers within an operation
        if trimmed.starts_with("### Arguments") {
            in_args = true;
            in_result = false;
            in_error = false;
            continue;
        }
        if trimmed.starts_with("### Result") {
            in_args = false;
            in_result = true;
            in_error = false;
            continue;
        }
        if trimmed.starts_with("### Error") {
            in_args = false;
            in_result = false;
            in_error = true;
            continue;
        }
        if trimmed.starts_with("### Duration") {
            in_args = false;
            in_result = false;
            in_error = false;
            in_duration = true;
            // BUG-20261106-023：写入端（request_logger.rs `### Duration
            // \n{:.3}s\n\n`）的值在标题的**下一行**。内联形态（`###
            // Duration 0.02s`）是旧夹具/手写日志的宽容臂——解析成功就地
            // 消费；失败则旗保持立起，留给下一行的值行消费。
            if let Some(rest) = trimmed.strip_prefix("### Duration") {
                let s = rest.trim().trim_end_matches('s');
                if let Ok(f) = s.parse::<f64>() {
                    current_duration_ms = (f * 1000.0) as u64;
                    in_duration = false;
                }
            }
            continue;
        }
        if trimmed.starts_with("---") {
            // Section separator within Local.md; flush current op
            flush(
                &mut out,
                &mut current_name,
                &mut current_status,
                &mut current_args,
                &mut current_result,
                &mut current_error,
                &mut current_duration_ms,
            );
            in_op = false;
            in_args = false;
            in_result = false;
            in_error = false;
            in_duration = false;
            continue;
        }
        // （旧「Strip code fences」裸前缀跳过已被上方围栏跟踪收编——此处
        // 能到达的 ``` 形态行只能是围栏内容（如 4 反引号围栏内的 ```python），
        // 由 fence_open 分支归档，不得再剥。）
        // BUG-20261106-023：Duration 值行（两行形态的下一行）。无论解析
        // 成败都消费该行并清旗——坏值行不得落进正文累积。
        if in_duration {
            in_duration = false;
            let s = trimmed.trim_end_matches('s');
            if let Ok(f) = s.parse::<f64>() {
                current_duration_ms = (f * 1000.0) as u64;
            }
            continue;
        }
        // Field headers
        if let Some(rest) = trimmed.strip_prefix("**Name**: ") {
            current_name = rest.to_string();
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("**Status**: ") {
            current_status = rest.to_string();
            continue;
        }
        // Body accumulation
        if in_args {
            current_args.push_str(line);
            current_args.push('\n');
        } else if in_result {
            current_result.push_str(line);
            current_result.push('\n');
        } else if in_error {
            current_error.push_str(line);
            current_error.push('\n');
        }
    }
    if in_op {
        flush(
            &mut out,
            &mut current_name,
            &mut current_status,
            &mut current_args,
            &mut current_result,
            &mut current_error,
            &mut current_duration_ms,
        );
    }
    out
}

#[cfg(all(test, feature = "security"))]
mod tests;

// history_search/history_reindex tests. Deliberately NOT
// security-gated: these commands depend only on nemesis-agent (non-optional)
// ——但 FTS 本体随 history-search feature 进出（rusqlite），测试随之门控。
#[cfg(all(test, feature = "history-search"))]
mod history_tests;

// Phase 3 覆盖率（2026-08-25）：requests/cluster_task/session 浏览面
// （分页、device 过滤、self/peer perspective、cron 标记、BM25 过滤）。
#[cfg(test)]
mod browse_tests;

// Phase 3 批次 18（2026-08-25）：security/chain_list/chain_verify 命令 +
// 管道格式解析 + meta sidecar + markdown helper 直测。链夹具用真实
// AuditChain（integrity.rs 写入端）生成，保证格式断言钉的是真磁盘契约。
#[cfg(all(test, feature = "security"))]
mod wweb2_tests;

// R4 覆盖率（2026-08-27）：episodic 富集（memory 门控）+ 审计链
// prev_hash mismatch 分支（security 门控），测试按 feature 各自包裹。
#[cfg(all(test, any(feature = "memory", feature = "security")))]
mod r4_tests;

// （注入/replay 可见性，2026-08-28） injection_summary 聚合（无原文）
// + replay_verify 逐字节校验（指纹定位 + 显式 request_id + no_ledger）。
// 不依赖 security/memory，纯 nemesis-agent replay 契约。
#[cfg(test)]
mod g2_tests;

// （spill 状态卡，2026-08-28） spill_status 只读聚合 + spill_cleanup
// 按保留期立即清理。不依赖 security/memory。
#[cfg(test)]
mod g3_tests;

// （fork 血缘标记，2026-09-05） scan_session_logs 的 parent/parentTitle/
// forkedAtTurn 回填 + pre-E4 meta / 父会话已删的缺省分支。不依赖 security/memory。
#[cfg(test)]
mod e4_lineage_tests;

// L6++（2026-09-08，项目归属回填）：scan_session_logs 的 projectId/
// projectPath 回填 + 无绑定（对话组/pre-L6++ meta）缺省分支。不依赖
// security/memory。
#[cfg(test)]
mod project_binding_tests;

// （2026-10-18 snooze） scan_session_logs 的 snoozedUntil/snoozeNote
// 回填 + 无标记 meta / 无 meta 文件的零增量缺省。不依赖 security/memory。
#[cfg(test)]
mod b11_snooze_tests;

// AGT 覆盖率批次（2026-09-24）：dispatch 层参数提取兜底臂、parse_cluster_dir_name
// None 与 sorted_files 缺目录、scan_session_logs 空文件/undelivered 回填、审计链
// 段收集（根无 parent/段目录不可读/空行）与 prev_hash mismatch、request/cluster
// entry 坏 JSON 与无头 md 落穿、parse_request_iterations stub 迭代 + Local.md 挂接、
// read_round_envelope/envelope_matches_round 拒绝臂、replay 显式目录缺轮 →
// no_recording 与空记录键 → DegradedSubsequence、parse_local_tool_results 空名
// flush/栅栏/坏 Duration、build_iteration_json 不可读 Local.md。结构性豁免见
// agt_tests 文件头注。
#[cfg(test)]
mod agt_tests;

// BUG-20261115-011 回归锁：cluster_task_detail 多轮执行（同 task_id 多个
// ts 前缀目录）必须取最新轮——候选按目录名降序（定宽 ts 字典序=时间序）
// 后再 perspective 过滤/first 兜底。旧 first-match 在 NTFS 恒取最旧轮。
#[cfg(test)]
mod cluster_task_detail_tests;

// C（2026-11-22 批二）：logs.usage 十八族占用统计——族表齐全恰 18、
// 逐族 bytes/entries 与盘上实测一致（单文件族/混合根族/缺席全零）、
// totals=逐族合计。命令本体无 feature 门，测试同门。
#[cfg(test)]
mod usage_tests;

// BUG-20261206-076 回归锁：session 入参三形态归一——裸 sid 在「裸形双缺席、
// web 前缀形在盘」时补前缀命中（树内臂/legacy 平面臂/boundary 后缀探测）；
// 非 web stem、前缀 stem、冒号 key 永不进归一臂；双双缺席保持诚实缺席。
#[cfg(test)]
mod dual_form_tests;
