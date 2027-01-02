//! Sessions handler — Dashboard multi-session management (list/create/delete).
//!
//! Each conversation is identified by a client-chosen `session_id`; the
//! backend turns it into session_key `agent:main:session:{sid}`
//! (see `server.rs` process_messages + `loop.rs` handle_history_request).
//! List source = `session_logs/*.jsonl` (reuses `logs::scan_session_logs`),
//! filtered to web conversations. Delete clears SessionStore + session_logs.

use crate::handlers::logs::scan_session_logs;
use crate::handlers::require_workspace;
use crate::ws_router::{ModuleHandler, RequestContext};
use nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX;

pub struct SessionsHandler;

/// sessions.import 单次行数上限（与 export 读侧 100_000 上限同量级
/// 取整——正常会话远达不到，挡的是误传巨型载荷/恶意输入）。
const IMPORT_MAX_ROWS: usize = 50_000;

/// （B38 会话归档筛选，2026-12-18）最后活跃距今超过该天数的会话在
/// sessions.list 投影为 `archived=true`。纯读盘派生布尔：不落盘、无
/// 状态机、无迁移——任意新消息写入即刷新 lastTime，会话自然脱离归档。
const ARCHIVE_AFTER_DAYS: i64 = 14;

/// （2027-01-02 历史消息选择器）`sessions.messages` 单页行数上限（缺省
/// [`MESSAGES_DEFAULT_PAGE`]）。浮层是翻页浏览语义，单页用不到更大——挡
/// 的是误传巨型 limit 把整个 jsonl 投影成一份载荷。
const MESSAGES_MAX_PAGE: usize = 200;
const MESSAGES_DEFAULT_PAGE: usize = 50;

/// `sessions.history_search` 单次命中上限（缺省 [`HISTORY_SEARCH_DEFAULT`]；
/// 内核另有 100 硬闸，这里只为非法值钳边界）。
const HISTORY_SEARCH_MAX: usize = 100;
const HISTORY_SEARCH_DEFAULT: usize = 30;

/// `sessions.messages` 行投影——**白名单**。原始 jsonl 行还带 file_changes /
/// deliverables / work / tool_calls 等大字段，列表浏览与重发都用不到，
/// 透传虚胖。投影字段：
/// - `role` / `content`（归一纯文本，见 [`row_content_text`]）/ `ts`（原行
///   `timestamp`）；
/// - `images`（图片**路径引用**数组：user 行恒空——早落盘取舍；assistant
///   行可能带）/ `model` / `cronJobName` / `sourceNode` / `channel`；
/// - `steer`（轮中 steer 注入行）/ `systemNotice`（系统注入消息：role 仍
///   为 user 但非真人发言）——前端据此把系统注记行滤出列表并计数。
///
/// **不投影物理行号**：`read_chat_log` 的 page 行不携带 raw 行号（坏行被
/// 滤后数组序 ≠ 行号坐标），不给伪坐标；行定位走 `sessions.history_search`
/// 命中的 `seq` + `before_index = seq + 1`（同一 raw 行号坐标系）。
pub(super) fn project_message_row(row: &serde_json::Value) -> serde_json::Value {
    let s = |k: &str| row.get(k).and_then(|v| v.as_str());
    let mut out = serde_json::Map::new();
    out.insert("role".into(), serde_json::json!(s("role").unwrap_or("")));
    out.insert(
        "content".into(),
        serde_json::json!(row_content_text(row.get("content"))),
    );
    if let Some(ts) = s("timestamp") {
        out.insert("ts".into(), serde_json::json!(ts));
    }
    if let Some(images) = row.get("images").filter(|v| v.is_array()) {
        out.insert("images".into(), images.clone());
    }
    for (src, dst) in [
        ("model", "model"),
        ("cron_job_name", "cronJobName"),
        ("source_node", "sourceNode"),
        ("channel", "channel"),
        ("system_notice", "systemNotice"),
    ] {
        if let Some(v) = s(src) {
            out.insert(dst.into(), serde_json::json!(v));
        }
    }
    if row.get("steer").and_then(|v| v.as_bool()) == Some(true) {
        out.insert("steer".into(), serde_json::json!(true));
    }
    serde_json::Value::Object(out)
}

/// jsonl 行 `content` → 纯文本。落盘侧恒写字符串；Parts 数组形态（多模态
/// 消息内容）宽容读拼 text part；其他形态（缺字段/错型）= 空串。
pub(super) fn row_content_text(content: Option<&serde_json::Value>) -> String {
    match content {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// 归档筛选请求参数语义（`archived` 键）：`all`=不过滤（默认，向后
/// 兼容零行为变化——仅新增行投影字段）/ `hide`=只看活跃 / `only`=只看
/// 归档。缺 key / null = all；非法值响亮报错（不静默纠偏）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ArchiveFilter {
    All,
    Hide,
    Only,
}

pub(super) fn parse_archive_filter(
    data: Option<&serde_json::Value>,
) -> Result<ArchiveFilter, String> {
    match data.and_then(|d| d.get("archived")) {
        None | Some(serde_json::Value::Null) => Ok(ArchiveFilter::All),
        Some(v) => match v.as_str() {
            Some("all") => Ok(ArchiveFilter::All),
            Some("hide") => Ok(ArchiveFilter::Hide),
            Some("only") => Ok(ArchiveFilter::Only),
            other => Err(format!(
                "invalid archived filter: {other:?}（合法值 all|hide|only）"
            )),
        },
    }
}

/// lastTime（Local offset RFC3339）→ millis；解析失败/缺席 = None。
/// 与 logs.rs `last_time_rank` 同一解析形状，但语义分叉刻意：排序键把
/// 失败沉底（i64::MIN）是「仅向前」视觉次序；归档是分组决策，无时间
/// 锚宁可不归档也不误归档（诚实缺省）——故这里用 Option 不复用沉底。
fn parse_last_time_ms(row: &serde_json::Value) -> Option<i64> {
    row["lastTime"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.timestamp_millis())
}

/// 归档判定纯函数：lastTime 距今 > [`ARCHIVE_AFTER_DAYS`] 天 = 归档。
/// 边界恰等于 14 天不算（严格大于）；None（解析失败/缺席）不归档。
pub(super) fn session_is_archived(last_time_ms: Option<i64>, now_ms: i64) -> bool {
    match last_time_ms {
        Some(t) => now_ms.saturating_sub(t) > ARCHIVE_AFTER_DAYS * 24 * 60 * 60 * 1000,
        None => false,
    }
}

#[async_trait::async_trait]
impl ModuleHandler for SessionsHandler {
    fn module_name(&self) -> &str {
        "sessions"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "list",
            "create",
            "set_binding",
            "remove_binding",
            "rename",
            "delete",
            "clear",
            "export",
            "import",
            "changed_files",
            "messages",
            "history_search",
            "rewind_to_message",
            "redo",
            "file_diff",
            "ledger_verify",
            "share_create",
            "share_list",
            "share_revoke",
            "mark_delivered",
            "snooze",
            "unsnooze",
            "detach",
            "trash_list",
            "trash_restore",
            "trash_purge",
            "trash_purge_all",
            "stats",
            "llm_logs",
            "status",
        ]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        match cmd {
            "list" => {
                let workspace = require_workspace(ctx)?.to_string();
                // BUG-20261102-302：scan_session_logs 对目录内每个 jsonl 全量
                // 解析（read_jsonl_lines 逐行 JSON parse）——侧栏热路径的同步
                // 阻塞 IO 直跑 tokio worker 会占住 worker（read_chat_log_async
                // 同款纪律），spawn_blocking 移出。
                let all = {
                    let ws = workspace.clone();
                    // BUG-20261227-077：内层扫描读失败 loud（清单不可信）。
                    tokio::task::spawn_blocking(move || scan_session_logs(&ws))
                        .await
                        .map_err(|e| format!("sessions.list task join failed: {e}"))?? // 双 ? = join + 内层扫描 Result
                };
                // Web multi-session conversations only: files are named
                // `agent_main_session_{sid}.jsonl` (session_key
                // `agent:main:session:{sid}` with `:`→`_`). Strip the prefix
                // so the client gets the bare `sid` — exactly what it sends
                // back as moduleData.session_id. (Legacy `agent_main_main`
                // migration is Phase 2.)
                let web: Vec<_> = all
                    .into_iter()
                    .filter_map(|mut s| {
                        let id = s["id"].as_str()?.to_string();
                        let sid = id.strip_prefix("agent_main_session_")?.to_string();
                        s["id"] = serde_json::Value::String(sid);
                        Some(s)
                    })
                    .collect();
                // （B38 会话归档筛选，2026-12-18）归档投影 + 三态筛选。
                // now 取一次统一判定（同一响应内口径一致，不逐行取钟）；
                // 投影+筛选置于 usage/allow/pending/home 回填之前——hide/
                // only 视图不为被滤掉的行做无用回填（all 视图行为与旧版
                // 全同，仅多一个 archived 字段）。
                let archived_mode = parse_archive_filter(data.as_ref())?;
                let now_ms = chrono::Utc::now().timestamp_millis();
                let mut web: Vec<_> = web
                    .into_iter()
                    .filter_map(|mut s| {
                        let archived = session_is_archived(parse_last_time_ms(&s), now_ms);
                        s["archived"] = serde_json::Value::Bool(archived);
                        match archived_mode {
                            ArchiveFilter::All => Some(s),
                            ArchiveFilter::Hide => (!archived).then_some(s),
                            ArchiveFilter::Only => archived.then_some(s),
                        }
                    })
                    .collect();
                // （2026-09-05） 侧栏条目回填 tokens/cost（session_key
                // 聚合；无记录时缺省，前端不展示）。
                crate::handlers::logs::backfill_session_usage(ctx, &mut web);
                // 会话级全部放行投影（2026-10-24 长任务无人值守计划）：列表
                // 一眼可见哪个会话在放行（读运行态内存——gateway 启动 hydrate
                // 先于 WS 服务可用，无「sidecar 真但内存假」窗口）。
                // security feature 关闭时状态模块不编译，投影恒 false（诚实
                // 缺省）——引用必须同闸，否则裁剪 feature 集编译破损。
                #[cfg(feature = "security")]
                {
                    let allow_keys = crate::handlers::security::session_allow_enabled_keys();
                    for row in web.iter_mut() {
                        let Some(sid) = row["id"].as_str() else {
                            continue;
                        };
                        let key = format!(
                            "{}{}",
                            WEB_SESSION_KEY_PREFIX,
                            nemesis_agent::session::SessionStore::sanitize_session_id(sid)
                        );
                        row["allow_all"] = serde_json::Value::Bool(allow_keys.contains(&key));
                    }
                }
                #[cfg(not(feature = "security"))]
                {
                    for row in web.iter_mut() {
                        row["allow_all"] = serde_json::Value::Bool(false);
                    }
                }
                // （2026-11-03 snooze 排队） 暂停期排队条数投影（>0 才
                // 加字段，前端据此渲染 💤+n 徽标）。一次 stat + 小文件读，
                // 无 pending 的会话（常态）接近零开销。
                for row in web.iter_mut() {
                    let Some(sid) = row["id"].as_str() else {
                        continue;
                    };
                    let key = format!(
                        "{}{}",
                        WEB_SESSION_KEY_PREFIX,
                        nemesis_agent::session::SessionStore::sanitize_session_id(sid)
                    );
                    let pending = nemesis_agent::chat_log::session_pending_count(&key);
                    if pending > 0 {
                        row["pendingCount"] = serde_json::Value::from(pending);
                    }
                }
                // 会话资产区投影（2026-11-12）：已绑定 home 的会话带 `home`
                // 解析路径（会话信息模态展示行）。根恒主 workspace（2026-11-16
                // 污染修复：项目会话 home 树统一锚主 workspace，不再随项目
                // 归属落项目目录）；未绑定（存量 lenient）不加字段——前端
                // 缺席即不渲染，无假缺省。每会话先惰性迁移（存量项目树搬
                // 回主 workspace，幂等 no-op 为主），再投影。
                for row in web.iter_mut() {
                    let Some(sid) = row["id"].as_str() else {
                        continue;
                    };
                    let key = format!(
                        "{}{}",
                        WEB_SESSION_KEY_PREFIX,
                        nemesis_agent::session::SessionStore::sanitize_session_id(sid)
                    );
                    let root = std::path::PathBuf::from(&workspace);
                    nemesis_agent::session_home::migrate_stale_project_session_home(&root, &key);
                    nemesis_agent::session_home::migrate_stale_project_session_todo(&root, &key);
                    if let Some(home) =
                        nemesis_agent::session_home::resolve_session_home(&root, &key)
                            .filter(|p| p.is_dir())
                    {
                        // 显示串归一（nemesis_path::normalize_lexical）：混合
                        // 分隔符（正斜杠 env 根 + std join）统一到平台原生。
                        row["home"] = serde_json::Value::String(
                            nemesis_path::normalize_lexical(&home)
                                .to_string_lossy()
                                .into_owned(),
                        );
                    }
                }
                // B（2026-09-23 多会话并行清账）：回带绑定表（仅存活绑定，
                // key → 裸 sid）——前端删掉 localStorage 映射，绑定真相源
                // 上移服务端。
                let bindings = crate::session_bindings::live_bindings(&workspace);
                // BUG-20261118-168（同链路第三处：BUG-20261102-325 扫描纪律
                // → BUG-20261116-011 logs.session_list 收尾重排）：scan_session_logs
                // 返回序 = read_dir 枚举序（平台实现细节，NTFS 字典序 vs ext4
                // 哈希序）。前端 SessionSidebar 对非 pinned 会话自排序，但
                // pinned 组语义是「互相对序=列表原序不变」——原序即本列表序，
                // 直传枚举序会让置顶区排列跨平台不一致。收尾统一「最近活跃
                // 优先」全序（session_recency_cmp：lastTime 解析序 desc + id
                // 破平），与 logs.session_list 同源同键。
                web.sort_by(crate::handlers::logs::session_recency_cmp);
                Ok(Some(
                    serde_json::json!({ "sessions": web, "bindings": bindings }),
                ))
            }
            "status" => {
                // （2026-12-10 会话列表实时状态显示）批量忙/闲快照：前端
                // 重播种基线（列表装载 / session.created / resync 后调用，
                // 与 `session_busy` SSE 增量互补——事件管增量、快照管基线）。
                // 入参只收客户端已知 sid 列表——不扫 jsonl（BUG-20261102-302
                // 热路径纪律），纯内存查询。loop 解析失败（loop 缺席 / 项目
                // 不可用）= false 诚实缺省：无 loop 引擎即无在飞回合。
                let d = data.as_ref().ok_or_else(|| "missing data".to_string())?;
                let ids = d
                    .get("session_ids")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| "missing session_ids".to_string())?;
                let mut statuses = serde_json::Map::new();
                for id in ids {
                    let Some(sid) = id.as_str() else {
                        continue;
                    };
                    let session_key = format!(
                        "{}{}",
                        WEB_SESSION_KEY_PREFIX,
                        nemesis_agent::session::SessionStore::sanitize_session_id(sid)
                    );
                    let busy = crate::handlers::projects::resolve_session_loop(ctx, &session_key)
                        .map(|al| al.is_session_busy(&session_key))
                        .unwrap_or(false);
                    statuses.insert(sid.to_string(), serde_json::Value::Bool(busy));
                }
                Ok(Some(serde_json::json!({ "statuses": statuses })))
            }
            "mark_delivered" => {
                // （2026-09-11 真机日志） 前端拉取会话历史后清零未送达
                // 标记（adapters 推送失败时打点）。零计数/缺席 sidecar 幂等。
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?;
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(session_id)
                );
                let cleared = nemesis_agent::chat_log::clear_undelivered_replies(&session_key);
                Ok(Some(serde_json::json!({ "cleared": cleared })))
            }
            "snooze" => {
                // （2026-10-18 snooze） 暂停会话到指定时刻（相对秒或
                // RFC3339）。幂等 upsert（重复 snooze = 改期）；到期由
                // gateway snooze sweeper 摘标记 + 注入恢复 system 行。
                // 期间用户消息不处理而是排队（admission snooze 闸 →
                // pending sidecar + 💤 诚实回执），唤醒重放投递（旧
                // 「照常处理」说法已废，BUG-20261215-009）。
                let d = data.as_ref().ok_or_else(|| "missing data".to_string())?;
                let session_id = d
                    .get("session_id")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?;
                let raw_until = d
                    .get("until")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing until".to_string())?;
                let note = d
                    .get("note")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let sid = nemesis_agent::session::SessionStore::sanitize_session_id(session_id);
                let session_key = format!("{}{}", WEB_SESSION_KEY_PREFIX, sid);
                if !nemesis_agent::chat_log::chat_log_exists(&session_key) {
                    return Err(format!("会话不存在: {sid}"));
                }
                let until = parse_snooze_until(raw_until)?;
                nemesis_agent::chat_log::write_session_snooze(
                    &session_key,
                    &until,
                    note.as_deref(),
                );
                ctx.state.event_hub.publish(
                    "session.updated",
                    serde_json::json!({ "session_id": sid, "snoozed_until": until }),
                );
                Ok(Some(
                    serde_json::json!({ "session_id": sid, "snoozed_until": until }),
                ))
            }
            "detach" => {
                // 脱离父分支（2026-10-20）：清血缘 meta 四字段（parent /
                // forked_at_turn / fork_reason / branch_summary）——UI 谱系
                // 视图回平、Branch Context 停止注入。消息内容零改动（fork
                // 时整段 VERBATIM 拷贝，零共享状态）；子分支跟随独立（子树
                // 挂在本会话下，本会话成根后树自动重组）。不可逆；boundary
                // 审计行保留（jsonl 内部，UI 不可见）。无血缘 = 诚实拒绝。
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?;
                let sid = nemesis_agent::session::SessionStore::sanitize_session_id(session_id);
                let session_key = format!("{}{}", WEB_SESSION_KEY_PREFIX, sid);
                if !nemesis_agent::chat_log::chat_log_exists(&session_key) {
                    return Err(format!("会话不存在: {sid}"));
                }
                if !nemesis_agent::chat_log::clear_session_lineage(&session_key) {
                    return Err(format!("会话 {sid} 没有父分支血缘（非分支会话，无需脱离）"));
                }
                ctx.state.event_hub.publish(
                    "session.updated",
                    serde_json::json!({ "session_id": sid, "detached": true }),
                );
                Ok(Some(
                    serde_json::json!({ "session_id": sid, "detached": true }),
                ))
            }
            "unsnooze" => {
                // 立即解除暂停。无标记 = 幂等成功（unsnoozed=false 仍回
                // 200，前端刷新列表即可）。L22：解除后立即重放暂停期排队的
                // 消息（同 wake 重放语义；幂等臂无标记也照调——幂等调用的
                // 前提通常是前一次唤醒失败滞留，重放是无害的单次消费）。
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?;
                let sid = nemesis_agent::session::SessionStore::sanitize_session_id(session_id);
                let session_key = format!("{}{}", WEB_SESSION_KEY_PREFIX, sid);
                let cleared = nemesis_agent::chat_log::clear_session_snooze(&session_key).is_some();
                let delivered = replay_pending_for(&session_key);
                ctx.state.event_hub.publish(
                    "session.updated",
                    serde_json::json!({
                        "session_id": sid,
                        "snoozed_until": serde_json::Value::Null,
                    }),
                );
                Ok(Some(
                    serde_json::json!({ "session_id": sid, "unsnoozed": cleared, "delivered": delivered }),
                ))
            }
            "create" => {
                let workspace = require_workspace(ctx)?;
                // B（2026-09-23 多会话并行清账）：可选 binding_key —— 原子
                // get-or-create。key 已绑且会话存活 → 返回既有会话（零新
                // 建，前端 localStorage 误判重建的复制机器在服务端终结）；
                // 未绑/陈旧 → 新建并写绑定。与 project_id 互斥设计：绑定
                // 场景是自由会话（agentGen），带 project_id 的调用方不传
                // binding_key。
                if let Some(binding_key) = data
                    .as_ref()
                    .and_then(|d| d.get("binding_key"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    // 同款 title 解析（显式命名 = manual）。
                    let explicit_title = data
                        .as_ref()
                        .and_then(|d| d.get("title"))
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| {
                            !s.is_empty() && *s != nemesis_agent::chat_log::DEFAULT_SESSION_TITLE
                        });
                    let title = explicit_title.clone().unwrap_or_else(|| {
                        nemesis_agent::chat_log::DEFAULT_SESSION_TITLE.to_string()
                    });
                    // BUG-20261102-302：get_or_create_session 在 BINDING_LOCK
                    // 持锁段内做全目录扫描（session_title→scan_session_logs）
                    // ——持锁 + 阻塞 IO 双重占位，spawn_blocking 整体移出
                    // （锁在阻塞线程内自旋，不占 tokio worker）。
                    let has_explicit = explicit_title.is_some();
                    let outcome = {
                        let ws = workspace.to_string();
                        tokio::task::spawn_blocking(move || {
                            crate::session_bindings::get_or_create_session(
                                &ws,
                                &binding_key,
                                &title,
                                has_explicit,
                            )
                        })
                        .await
                        .map_err(|e| format!("sessions.create task join failed: {e}"))??
                    };
                    return Ok(Some(serde_json::json!({
                        "session_id": outcome.session_id,
                        "title": outcome.title,
                        "reused": !outcome.created,
                    })));
                }
                // Backend generates the id; the conversation lazily
                // materializes in session_logs on the first message. Title is
                // written to a sidecar meta file immediately.
                let session_id = uuid::Uuid::new_v4().to_string();
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(&session_id)
                );
                // L6++ G4（2026-09-08）：可选 project_id——先校验+烧归属
                // （bridge bind_session：项目存在 + 目录在 → sidecar project
                // 字段 + 内存索引），失败则整个 create 失败、不落任何 meta
                // （放在 title 写入之前：归属失败不产生半途副作用）。
                // 会话资产区（2026-11-16 污染修复）：项目会话的 home 树
                // **恒锚主 workspace**——项目目录是用户真实工作树，派生
                // 资产（uploads/images/plans/memory 域）不得污染（checkpoint
                // 影子库主 ws 锚同原则）；项目 loop 围栏已把主 ws agents 树
                // 设为第二放行根，资产读写不受项目围栏拦截。
                if let Some(project_id) = data
                    .as_ref()
                    .and_then(|d| d.get("project_id"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                {
                    let bridge = crate::handlers::projects::projects_bridge().ok_or_else(|| {
                        "项目管理未装配（projects bridge 未接线，无法创建项目会话）".to_string()
                    })?;
                    bridge.bind_session(&session_key, &project_id)?;
                }
                // 显式命名 = 用户意志（manual，自动标题永不覆盖）；
                // 未带 title = 默认占位符（自动标题可覆盖）。
                let explicit_title = data
                    .as_ref()
                    .and_then(|d| d.get("title"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| {
                        !s.is_empty() && *s != nemesis_agent::chat_log::DEFAULT_SESSION_TITLE
                    });
                let title = explicit_title
                    .clone()
                    .unwrap_or_else(|| nemesis_agent::chat_log::DEFAULT_SESSION_TITLE.to_string());
                if explicit_title.is_some() {
                    nemesis_agent::chat_log::write_session_meta_manual(&session_key, &title);
                } else {
                    nemesis_agent::chat_log::write_session_meta(&session_key, &title);
                }
                // 会话资产区分配（2026-11-12）：新建即绑 `agents/<id>/home`。
                // 根恒主 workspace（2026-11-16 污染修复：项目会话不再锚项目
                // 目录）。v3 批次 2（A1 统一收口）：升级为全族定形入口——
                // id + 类型段 + 树内物化一次完成（新会话首次装配即定型，
                // 首条消息前的资产直接落树内 home）。None = 存量平面 / 定形
                // 失败（内部 warn 留痕）：资产区是增量能力，lenient 不绑架
                // create 主流程——会话照常返回，走全局旧位置。
                let _ = nemesis_agent::session_home::get_or_create_session_home(&session_key);
                Ok(Some(
                    serde_json::json!({ "session_id": session_id, "title": title }),
                ))
            }
            // B（2026-09-23 多会话并行清账）：重绑——draft_apply 成功后把
            // 当前会话绑到新目标（键 upsert，旧持有者让出；目标不存在诚实
            // 拒绝，孤儿绑定不可能产生）。
            "set_binding" => {
                let workspace = require_workspace(ctx)?;
                let binding_key = data
                    .as_ref()
                    .and_then(|d| d.get("binding_key"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing binding_key".to_string())?;
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?;
                crate::session_bindings::set_binding(workspace, binding_key, session_id)?;
                Ok(Some(serde_json::json!({
                    "ok": true,
                    "binding_key": binding_key.trim(),
                    "session_id": session_id,
                })))
            }
            // B（2026-09-23 多会话并行清账）：摘键——draft_apply 后释放
            // 「__new__」引导键（会话已重绑到正式工作流名）。键不存在幂等。
            "remove_binding" => {
                let workspace = require_workspace(ctx)?;
                let binding_key = data
                    .as_ref()
                    .and_then(|d| d.get("binding_key"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing binding_key".to_string())?;
                let removed = crate::session_bindings::remove_binding(workspace, binding_key)?;
                Ok(Some(serde_json::json!({
                    "ok": true,
                    "binding_key": binding_key.trim(),
                    "removed": removed,
                })))
            }
            "rename" => {
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?
                    .to_string();
                let title = data
                    .as_ref()
                    .and_then(|d| d.get("title"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing title".to_string())?
                    .to_string();
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(&session_id)
                );
                // rename 是用户意志——置 manual 标记，自动标题永不覆盖。
                nemesis_agent::chat_log::write_session_meta_manual(&session_key, &title);
                Ok(Some(
                    serde_json::json!({ "session_id": session_id, "title": title }),
                ))
            }
            "delete" => {
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?
                    .to_string();
                // 回收站（2026-10-30 拍板③）：默认移入回收站（可恢复，90d
                // TTL 清扫）；`hard: true` = 旧硬删除语义原样保留。
                let hard = data
                    .as_ref()
                    .and_then(|d| d.get("hard"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                // 回收站条目来源（2026-10-30 浏览器 E2E T4 根修）：单删
                // 缺席/未知值落 "single"；侧栏批量循环显式传 "batch"。
                let source = match data
                    .as_ref()
                    .and_then(|d| d.get("source"))
                    .and_then(|v| v.as_str())
                {
                    Some("batch") => "batch",
                    _ => "single",
                };
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(&session_id)
                );
                // 会话闸（BUG-HUNT R6，同 rewind 家族——admission
                // under_history_gate）：turn 在飞时的 delete 与在飞回合竞态，
                // jsonl 删掉后回合尾巴把内存会话回写，被删会话以孤儿行复活。
                // 经 resolve_session_loop 拿归属 loop（busy 旗标 per-loop，
                // 项目会话必须闸在项目 loop 上）；持有期间新消息排队/诚实
                // 拒绝，操作完成（含错误路径）释放 + 排空。参数解析在闸外
                // （零副作用）。无 loop（退化 ctx）诚实降级为不闸——没有
                // 回合引擎就没有在飞回合，竞态窗口不存在；S10b 记录的跳臂
                // 行为（store 臂跳过、jsonl 幸存）保持原样。
                match crate::handlers::projects::resolve_session_loop(ctx, &session_key) {
                    Ok(al) => {
                        al.under_history_gate(&session_key, "删除", || {
                            delete_session_body(ctx, &session_id, &session_key, hard, source)
                        })
                        .await
                    }
                    Err(_) => {
                        delete_session_body(ctx, &session_id, &session_key, hard, source).await
                    }
                }
            }
            "clear" => {
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?
                    .to_string();
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(&session_id)
                );
                // 会话闸（BUG-HUNT R6，同 delete 臂）：clear 的 jsonl 截断
                // 与在飞回合竞态——截空后回合尾巴回写孤儿行。归属 loop 真互斥；
                // 无 loop 诚实降级（理由同 delete 臂）。
                match crate::handlers::projects::resolve_session_loop(ctx, &session_key) {
                    Ok(al) => {
                        al.under_history_gate(&session_key, "清空", || {
                            clear_session_body(ctx, &session_key)
                        })
                        .await?
                    }
                    Err(_) => clear_session_body(ctx, &session_key).await?,
                }
                Ok(Some(serde_json::json!({ "cleared": session_id })))
            }
            "export" => {
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?
                    .to_string();
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(&session_id)
                );
                // BUG-20261102-302：export 全量读会话日志，同步阻塞 IO 直跑
                // tokio worker，spawn_blocking 移出（read_chat_log_async 同款
                // 纪律）。BUG-20261106-002：limit 用全量读者契约 `usize::MAX`
                // ——此前传 100_000 触发 whole_log 旗标但滑窗仍在 >limit 时
                // 从头驱逐，超 10 万行会话的最旧历史被静默截掉（count 照报
                // 真实总数，迁移副本永久缺前缀且无任何告警）。
                let (messages, total, _, _) = {
                    let key = session_key;
                    tokio::task::spawn_blocking(move || {
                        nemesis_agent::chat_log::read_chat_log(&key, usize::MAX, None)
                    })
                    .await
                    .map_err(|e| format!("sessions.export task join failed: {e}"))?
                };
                Ok(Some(serde_json::json!({
                    "session_id": session_id,
                    "messages": messages,
                    "count": total,
                })))
            }
            "import" => {
                // （2026-11-03 跨设备移动） sessions.export 的配对面——
                // 导入导出消息行重建会话（搬运最小形态）。messages 行保持
                // 导出形态（jsonl Value 数组，逐行 VERBATIM 落盘——时间戳/
                // 模型徽标等全保真）；session_id 可选（缺省生成 uuid）；
                // 目标已存在 = 诚实拒绝（导入不覆盖既有会话）。落盘后零
                // store 触碰——SessionStore 首次 get_or_create 时按 jsonl
                // 自愈水合（fork 写入同机制），不双写两处真相源。
                let d = data.as_ref().ok_or_else(|| "missing data".to_string())?;
                let messages = d
                    .get("messages")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| "missing messages".to_string())?;
                if messages.is_empty() {
                    return Err("messages 为空".to_string());
                }
                if messages.len() > IMPORT_MAX_ROWS {
                    return Err(format!(
                        "messages 超上限（{IMPORT_MAX_ROWS} 行，收到 {} 行）",
                        messages.len()
                    ));
                }
                // 行校验：必须是 object 且带 role + content（导出契约的最小
                // 形状——其余字段不白名单不剥离，VERBATIM 保真）。
                let mut rows = Vec::with_capacity(messages.len());
                for (i, v) in messages.iter().enumerate() {
                    let obj = v
                        .as_object()
                        .ok_or_else(|| format!("messages[{i}] 不是对象"))?;
                    if !obj.contains_key("role") || !obj.contains_key("content") {
                        return Err(format!("messages[{i}] 缺 role/content 字段"));
                    }
                    rows.push(v.clone());
                }
                let sid = match data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    Some(raw) => {
                        let sid = nemesis_agent::session::SessionStore::sanitize_session_id(raw);
                        let key = format!("{}{}", WEB_SESSION_KEY_PREFIX, sid);
                        // session_occupied（非裸 jsonl）：meta-only 残留键同样
                        // 拒绝——meta 写入是 upsert，导入复用会继承陈旧
                        // allow_all/branch_summary/title（BUG-20261106-038）。
                        // store 面（内存 + 盘）同查：store json 是
                        // get_or_create 磁盘回落的优先源（live store file
                        // always wins），store-only 残留键（detach 的 store
                        // json 删除为单发 remove_file 无重试）被导入会复活被
                        // 删会话的全部 LLM 上下文——横向排查同根同修。
                        let store_taken = {
                            let guard = ctx.state.agent_loop.read();
                            guard
                                .as_ref()
                                .and_then(|al| al.session_store())
                                .map(|s| s.contains(&key) || s.file_exists(&key))
                                .unwrap_or(false)
                        };
                        if store_taken || nemesis_agent::chat_log::session_occupied(&key) {
                            return Err(format!("会话已存在: {sid}（导入不覆盖既有会话）"));
                        }
                        sid
                    }
                    None => uuid::Uuid::new_v4().to_string(),
                };
                let session_key = format!("{}{}", WEB_SESSION_KEY_PREFIX, sid);
                // BUG-20261106-003：落盘走排他创建（create_new）——上面的
                // exists 预检只是友好快速路径，真实「不覆盖」契约由文件系统
                // 原子性背书（check-then-create 竞态窗口不再能覆盖既有会话）。
                let written = {
                    let key = session_key.clone();
                    tokio::task::spawn_blocking(move || {
                        nemesis_agent::chat_log::create_chat_log_exclusive(&key, &rows)
                    })
                    .await
                    .map_err(|e| format!("sessions.import task join failed: {e}"))?
                    .map_err(|e| match e {
                        nemesis_agent::chat_log::ChatLogCreateError::AlreadyExists => {
                            format!("会话已存在: {sid}（导入不覆盖既有会话）")
                        }
                        nemesis_agent::chat_log::ChatLogCreateError::Io(m) => m,
                    })?
                };
                if written != messages.len() {
                    return Err(format!(
                        "落盘不完整: {written}/{} 行（会话 {sid} 已部分写入，请删除后重试）",
                        messages.len()
                    ));
                }
                // title（可选，manual 标记——自动标题永不覆盖，同 rename 语义）。
                if let Some(t) = d
                    .get("title")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    nemesis_agent::chat_log::write_session_meta_manual(&session_key, t);
                }
                ctx.state.event_hub.publish(
                    "session.updated",
                    serde_json::json!({ "session_id": sid, "imported": written }),
                );
                Ok(Some(
                    serde_json::json!({ "session_id": sid, "imported": written }),
                ))
            }
            "changed_files" => {
                // session PR（最小形态）：分支会话的变更文件清单——
                // jsonl assistant 行 `file_changes` 聚合去重（按首次出现序）。
                // 前端拿清单逐文件调 `sessions.file_diff` 展示 unified diff。
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?
                    .to_string();
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(&session_id)
                );
                let files = {
                    let key = session_key;
                    tokio::task::spawn_blocking(move || {
                        nemesis_agent::chat_log::session_file_changes(&key)
                    })
                    .await
                    .map_err(|e| format!("sessions.changed_files task join failed: {e}"))?
                };
                Ok(Some(
                    serde_json::json!({ "session_id": session_id, "files": files }),
                ))
            }
            // （2027-01-02 历史消息选择器）会话消息分页读——浮层列表数据面。
            // 刻意不复用聊天流 WS history 通道（那边响应消费与 store 翻页
            // 游标/seq 剔除深度纠缠，第二消费者会污染游标）。读盘内核同源
            // `read_chat_log`（坏行隔离/静态加密/lenient 双读全部继承）；
            // 直读磁盘不经 loop——会话忙/流式中照常可用。dumb reader：
            // role 不过滤（system 行/系统注入行由前端过滤+计数）。
            // wire `messages` 序 = 文件序（旧到新）；显示层倒序由前端做
            // （HistoryPickerModal 渲染前 reverse——新到旧展示）。
            // `oldestIndex` = 下一页 `before_index`（raw 行号坐标，调用方
            // 自管游标）；`hasMore=false` 即已到会话开头。
            "messages" => {
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?
                    .to_string();
                let limit = data
                    .as_ref()
                    .and_then(|d| d.get("limit"))
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize)
                    .unwrap_or(MESSAGES_DEFAULT_PAGE)
                    .clamp(1, MESSAGES_MAX_PAGE);
                let before_index = data
                    .as_ref()
                    .and_then(|d| d.get("before_index"))
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize);
                // role 过滤（2027-01-02 历史重发浮层）：data.role 非空时只回
                // 该 role 的行（浮层浏览态传 "user"——AI 行无重发语义）。
                // ⚠️ 过滤形态 total/oldestIndex 是过滤后序坐标，仅供同过滤
                // 器分页递推；不带 role 的调用（FTS 上下文窗口）仍是 raw 行号
                // 坐标，两条路径游标互不混用。
                let role = data
                    .as_ref()
                    .and_then(|d| d.get("role"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|r| !r.is_empty())
                    .map(str::to_string);
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(&session_id)
                );
                let (page, total, has_more, oldest_index) = {
                    let key = session_key;
                    // join 失败 loud（本文件纪律；read_chat_log_async 的
                    // 静默空回会把任务故障伪装成「空会话」）。
                    tokio::task::spawn_blocking(move || match role.as_deref() {
                        Some(r) => nemesis_agent::chat_log::read_chat_log_filtered(
                            &key,
                            limit,
                            before_index,
                            r,
                        ),
                        None => nemesis_agent::chat_log::read_chat_log(&key, limit, before_index),
                    })
                    .await
                    .map_err(|e| format!("sessions.messages task join failed: {e}"))?
                };
                let messages: Vec<serde_json::Value> =
                    page.iter().map(project_message_row).collect();
                Ok(Some(serde_json::json!({
                    "session_id": session_id,
                    "messages": messages,
                    "total": total,
                    "hasMore": has_more,
                    "oldestIndex": oldest_index,
                })))
            }
            // （2027-01-02 历史消息选择器）会话内全文检索——FTS 内核包一层
            // 会话过滤（`search_in_session`）。命中 `seq` = jsonl raw 行号，
            // 与 `sessions.messages` 的 `before_index` 同坐标系：取命中行
            // 及其上下文 = `messages { before_index: seq + 1, limit: N }`
            // （返回窗口的最后一条即命中行）。dumb 过滤：role 不筛。
            "history_search" => {
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?
                    .to_string();
                let query = data
                    .as_ref()
                    .and_then(|d| d.get("query"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|q| !q.is_empty())
                    .ok_or_else(|| "query must not be empty".to_string())?
                    .to_string();
                let limit = data
                    .as_ref()
                    .and_then(|d| d.get("limit"))
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize)
                    .unwrap_or(HISTORY_SEARCH_DEFAULT)
                    .clamp(1, HISTORY_SEARCH_MAX);
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(&session_id)
                );
                // history-search 关：FTS 模块未编译——诚实报错（不冒充
                // 「无结果」；logs.history_search 同款）。
                #[cfg(not(feature = "history-search"))]
                {
                    let _ = (query, limit, session_key);
                    return Err("会话全文检索未编译进本构建（history-search 关）".to_string());
                }
                #[cfg(feature = "history-search")]
                {
                    let hits = {
                        let key = session_key.clone();
                        let q = query.clone();
                        tokio::task::spawn_blocking(move || {
                            // fresh-first：mtime 增量重建——工作但陈旧的索引
                            // 不会回落线性臂（logs.history_search 同款纪律）。
                            let _ = nemesis_agent::history_search::reindex_session_logs();
                            nemesis_agent::history_search::search_in_session(&q, limit, &key)
                        })
                        .await
                        .map_err(|e| format!("sessions.history_search task join failed: {e}"))?
                    };
                    let hits: Vec<serde_json::Value> = hits
                        .iter()
                        .map(|h| {
                            serde_json::json!({
                                "seq": h.seq,
                                "role": h.role,
                                "ts": h.timestamp,
                                "snippet": h.snippet,
                            })
                        })
                        .collect();
                    let count = hits.len();
                    Ok(Some(serde_json::json!({
                        "session_id": session_id,
                        "hits": hits,
                        "count": count,
                        "query": query,
                        "limit": limit,
                    })))
                }
            }
            // （devtool-upgrade 阶段 5） 消息级回退——会话截断 + 文件恢复
            // 到锚 turn 开始时的状态 + 压 undo 栈。message_index 契约：本模块
            // `export`（= logs.session_detail 的行序，同一 jsonl）里
            // messages 数组下标。编排在 AgentLoop（checkpoint/undo 栈都住
            // 那边），这里只做参数解析与 agent_loop 装配检查。
            // （2026-09-25 能力扩展） 可选 `force`（bool，默认 false）——
            // 冲突预检检出「文件在 checkpoint 后被外部修改」时默认零副作用
            // 拒绝（blocked:true + 结构化冲突清单），force=true 强过（回执
            // 与日志留痕）。
            // mode（2026-10-20 重新生成修复）：缺省/"turn" = turn 对齐
            // （index 所在整轮保留，其后截掉）；"before" = 按轮首回退（保留
            // index 之前，该行及其后移除——前端「重新生成」：目标=提问行，
            // 文件滚回提问前，支持 cut=0 首轮）。未知值 loud 拒绝。
            "rewind_to_message" => {
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?
                    .to_string();
                let message_index = data
                    .as_ref()
                    .and_then(|d| d.get("message_index"))
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| "missing message_index".to_string())?
                    as usize;
                let force = data
                    .as_ref()
                    .and_then(|d| d.get("force"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let mode = data
                    .as_ref()
                    .and_then(|d| d.get("mode"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("turn");
                // 锚定（2026-11-11 slash 回声漂移机制解）：可选锚内容 =
                // 前端在 message_index 处看到的消息正文——后端按内容重定位
                // 真实行（漂移的 live 计行不盲信）；缺省 = 旧前端兼容路径。
                let anchor_content = data
                    .as_ref()
                    .and_then(|d| d.get("anchor_content"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                // keep_files（B76 保留文件变更选项）：缺省 false = 现行为
                // 不变（对话截断 + 文件滚回 checkpoint 锚点）；true = 只截
                // 断对话，工作区文件保留不动（重生成/换思路但留产物场景）。
                let keep_files = data
                    .as_ref()
                    .and_then(|d| d.get("keep_files"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(&session_id)
                );
                // L6++ G6（2026-09-08）：undo 栈与 checkpoint store 都住 loop
                // 实例——项目会话的回退必须由项目 loop 执行（此前硬编码主
                // 槽，项目会话回退拿到主 loop 的空 checkpoint 索引，文件恢
                // 复静默 no-op 只截对话）。无归属/bridge 未装配回主槽不变。
                let al = crate::handlers::projects::resolve_session_loop(ctx, &session_key)?;
                let mut out = match mode {
                    "turn" => {
                        al.rewind_to_message(
                            &session_key,
                            message_index,
                            force,
                            anchor_content.as_deref(),
                            keep_files,
                        )
                        .await?
                    }
                    "before" => {
                        al.rewind_before_message(
                            &session_key,
                            message_index,
                            force,
                            anchor_content.as_deref(),
                            keep_files,
                        )
                        .await?
                    }
                    other => {
                        return Err(format!("未知 mode: {other}（支持 turn | before）"));
                    }
                };
                // 负样本事件面（Forge 化重构 G7）：回退 = 用户对近期 agent
                // 行为的否定投票，落 `forge/userprofile/events.jsonl` 供反思
                // 通道当「不要再提同类结论」的注记素材。fire-and-forget，
                // 不影响回退主路径。
                #[cfg(feature = "forge")]
                if let Some(ws) = ctx.workspace.as_deref() {
                    nemesis_forge::userprofile::collection::append_event(
                        std::path::Path::new(ws),
                        // home = 存储即隐私闸（复查 2026-11-25 批 F3）。
                        ctx.home.as_deref(),
                        &serde_json::json!({
                            "kind": "rewind",
                            "session_key": session_key,
                            "mode": mode,
                            "message_index": message_index,
                            "ts_ms": chrono::Utc::now().timestamp_millis(),
                        }),
                    );
                }
                // 回执带上调用方的裸 session_id（前端用它回显）。
                out["session_id"] = serde_json::Value::String(session_id);
                Ok(Some(out))
            }
            // redo：弹本会话 undo 栈顶反向恢复（行回填 + 文件前向恢复；
            // 陈旧性守卫在 AgentLoop 侧）。undo 栈是内存态，网关重启即失。
            "redo" => {
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?
                    .to_string();
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(&session_id)
                );
                // L6++ G6：redo 的 undo 栈住 loop 实例，同 rewind 路由项目会话。
                // （2026-10-27 整改） 可选 force——冲突预检（回退窗口内
                // 外部漂移）拒绝时前端确认后带 force 重试。
                let force = data
                    .as_ref()
                    .and_then(|d| d.get("force"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let al = crate::handlers::projects::resolve_session_loop(ctx, &session_key)?;
                let mut out = al.redo_rewind_with_force(&session_key, force).await?;
                out["session_id"] = serde_json::Value::String(session_id);
                Ok(Some(out))
            }
            // （devtool-upgrade 阶段 5） 会话级文件 diff——聚合侧在
            // 前端（session_detail 行的 file_changes），这里按 (session_id,
            // path) 取「最早 checkpoint 基线 vs 现盘」unified diff。编排
            // 在 AgentLoop 侧（checkpoint store 住那边）。
            "file_diff" => {
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?
                    .to_string();
                let path = data
                    .as_ref()
                    .and_then(|d| d.get("path"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing path".to_string())?
                    .to_string();
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(&session_id)
                );
                // L6++ G6：checkpoint 索引住 loop 实例，同 rewind 路由项目会话。
                let al = crate::handlers::projects::resolve_session_loop(ctx, &session_key)?;
                let mut out = al.session_file_diff(&session_key, &path).await?;
                out["session_id"] = serde_json::Value::String(session_id);
                Ok(Some(out))
            }
            // （扩展计划 D5） 会话事件账本全链重算验证。链断裂/篡改 =
            // Err（消息即失败原因），成功返回统计。
            "ledger_verify" => {
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?
                    .to_string();
                let session_key = format!(
                    "{}{}",
                    WEB_SESSION_KEY_PREFIX,
                    nemesis_agent::session::SessionStore::sanitize_session_id(&session_id)
                );
                // lenient 双读（v3 记录面迁移拍板 4；读侧零副作用）：树内
                // 固定名优先，miss 回落全局平面旧位。
                let path = nemesis_agent::event_ledger::ledger_read_candidates(&session_key)
                    .into_iter()
                    .find(|p| p.is_file());
                let Some(path) = path else {
                    return Err(format!(
                        "会话 {session_id} 无事件账本（会话从未写入或账本文件缺失）"
                    ));
                };
                // BUG-20261208-052：账本全量读 + 链验证重算，spawn_blocking
                // 防阻塞 tokio worker（BUG-20261102-302 家族纪律）。
                let stats = tokio::task::spawn_blocking(move || {
                    nemesis_agent::event_ledger::ledger_verify(&path)
                })
                .await
                .map_err(|e| format!("ledger_verify task join failed: {e}"))??;
                Ok(Some(serde_json::json!({
                    "session_id": session_id,
                    "events": stats.events,
                    "appends": stats.appends,
                    "truncates": stats.truncates,
                    "forks": stats.forks,
                    "rows_total": stats.rows_total,
                })))
            }
            // （devtool-upgrade 阶段 7） 会话分享——创建/列出/撤销只读
            // 分享 token（存储 + 白名单投影 + 公开 GET 端点都在 crate::share）。
            "share_create" => {
                let workspace = require_workspace(ctx)?;
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?
                    .to_string();
                let entry = crate::share::create_share(workspace, &session_id)?;
                Ok(Some(serde_json::json!({
                    "token": entry.token,
                    "path": format!("/share/?t={}", entry.token),
                    "created_at": entry.created_at,
                })))
            }
            "share_list" => {
                let workspace = require_workspace(ctx)?.to_string();
                // 标题实时解析（会话改名/删除跟随 live 语义）。
                // BUG-20261102-302：list_shares + 每条 session_title（每次 =
                // scan_session_logs 全目录全量解析）——N 条分享 = N 次全目录
                // 扫描，同步阻塞 IO 直跑 tokio worker，spawn_blocking 整体移出。
                let shares: Vec<serde_json::Value> = tokio::task::spawn_blocking(move || {
                    crate::share::list_shares(&workspace)
                        .into_iter()
                        .map(|s| {
                            // BUG-20261227-077：标题扫描读失败 → title 落
                            // null（展示面，保守方向吞掉；session_title
                            // 本体已 loud 化）。
                            let title = crate::share::session_title(&workspace, &s.session_id)
                                .ok()
                                .flatten();
                            serde_json::json!({
                                "token": s.token,
                                "session_id": s.session_id,
                                "created_at": s.created_at,
                                "revoked": s.revoked,
                                "title": title,
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .map_err(|e| format!("sessions.share_list task join failed: {e}"))?;
                Ok(Some(serde_json::json!({ "shares": shares })))
            }
            "share_revoke" => {
                let workspace = require_workspace(ctx)?;
                let token = data
                    .as_ref()
                    .and_then(|d| d.get("token"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing token".to_string())?;
                let found = crate::share::revoke_share(workspace, token)?;
                if !found {
                    return Err(format!("分享不存在: {token}"));
                }
                Ok(Some(serde_json::json!({ "ok": true })))
            }
            // 会话回收站（2026-10-30）：sessions.delete 默认移入
            // `logs/trash/sessions/`，这里四个读侧命令管理它。条目寻址只见
            // 目录名（core 侧严格校验，防注入）；无在飞竞态（对象不是活会话），
            // 不进 history gate。
            "trash_list" => {
                // BUG-20261208-052：目录扫描 + 孤儿条目整树递归字节统计，
                // spawn_blocking 防阻塞 tokio worker（BUG-20261102-302 家族纪律）。
                let entries = tokio::task::spawn_blocking(nemesis_agent::chat_trash::trash_list)
                    .await
                    .map_err(|e| format!("trash_list task join failed: {e}"))?;
                Ok(Some(serde_json::json!({ "entries": entries })))
            }
            "trash_restore" => {
                let entry = data
                    .as_ref()
                    .and_then(|d| d.get("entry"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing entry".to_string())?
                    .to_string();
                let new_sid = data
                    .as_ref()
                    .and_then(|d| d.get("new_sid"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                // BUG-20261031-248：trash_restore 内部 move_file_retry 带
                // 100ms×5 退避重试，spawn_blocking 包裹防阻塞 tokio worker
                // （LOW-5 同款纪律，与 nemesis-cluster 内 4 处先例对齐）。
                let out = {
                    let entry = entry.clone();
                    tokio::task::spawn_blocking(move || {
                        nemesis_agent::chat_trash::trash_restore(&entry, new_sid.as_deref())
                    })
                    .await
                    .map_err(|e| format!("trash_restore task join failed: {e}"))??
                };
                // 恢复成功（非 conflict）→ 项目归属重挂：meta 快照里的
                // project_id 仍注册则 bind 回去；已移除/未注册 = 摘除陈旧
                // sidecar 字段（会话落未分组，不进孤儿灰组）。
                let mut out = out;
                if out.get("conflict") != Some(&serde_json::Value::Bool(true)) {
                    // 恢复后放行态重注（2026-11-19 删除残留修复）：meta
                    // sidecar（持久真相源）随四件套回到 session_logs，运行态
                    // 投影按缓存语义单条重注（hydrate 同族语义——保留 sidecar
                    // 的开启时刻，不生成新 since）。allow_all 缺省 = 默认关
                    // 无需动作；security 未装配 = 无放行语义跳过。
                    // ⚠ 读侧必须走 read_session_meta_full（SessionMeta 结构体）
                    // ——read_session_meta 返回的是 title 字段（历史命名陷阱），
                    // 拿它当 JSON 解析恒失败 = 重注静默死代码（回归锁
                    // trash_restore_rehydrates_allow_all_from_sidecar 抓出）。
                    #[cfg(feature = "security")]
                    {
                        let restored_key = out["restored"].as_str().unwrap_or_default().to_string();
                        if !restored_key.is_empty()
                            && let Some(meta) =
                                nemesis_agent::chat_log::read_session_meta_full(&restored_key)
                            && meta.allow_all
                            && let Some(st) = crate::handlers::security::session_allow_all_state()
                        {
                            let since = meta.allow_all_since.unwrap_or_default();
                            st.hydrate(vec![(restored_key, since)]);
                        }
                    }
                    if let Some(pid) = out
                        .get("project_id")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                    {
                        let restored = out["restored"].as_str().unwrap_or_default().to_string();
                        let rebound = match crate::handlers::projects::projects_bridge() {
                            Some(bridge) => match bridge.bind_session(&restored, &pid) {
                                Ok(()) => Some(pid),
                                Err(_) => {
                                    bridge.forget_session(&restored);
                                    None
                                }
                            },
                            None => None,
                        };
                        out["project_rebound"] = match rebound {
                            Some(p) => serde_json::Value::String(p),
                            None => serde_json::Value::Null,
                        };
                    }
                }
                Ok(Some(out))
            }
            "trash_purge" => {
                let entry = data
                    .as_ref()
                    .and_then(|d| d.get("entry"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing entry".to_string())?
                    .to_string();
                // BUG-20261208-052：trash_purge_in 内 remove_file_retry +
                // remove_dir_all_retry 退避最坏 ~8.8s，spawn_blocking 防阻塞
                // tokio worker（BUG-20261118-172 家族纪律，trash_restore 同款）。
                let e2 = entry.clone();
                tokio::task::spawn_blocking(move || nemesis_agent::chat_trash::trash_purge(&e2))
                    .await
                    .map_err(|e| format!("trash_purge task join failed: {e}"))??;
                Ok(Some(serde_json::json!({ "purged": entry })))
            }
            "trash_purge_all" => {
                // BUG-20261208-052：逐条 purge 退避 × N 条无界，spawn_blocking
                // 防阻塞 tokio worker（BUG-20261118-172 家族纪律）。
                let n = tokio::task::spawn_blocking(nemesis_agent::chat_trash::trash_purge_all)
                    .await
                    .map_err(|e| format!("trash_purge_all task join failed: {e}"))??;
                Ok(Some(serde_json::json!({ "purged": n })))
            }
            // 会话执行统计：8 字段只读视图（工具调用/失败/重试/校验失败/
            // 压缩/审批三面）。读盘不读内存——先经聚合器 flush pending 增量
            // 落盘再读 sidecar meta，进程重启后统计不归零。聚合器未装配
            // （headless 形态或老 gateway）= 诚实报错。
            "stats" => {
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?;
                // 双形态兼容：LogsView 会话浏览器传文件 stem
                // （`agent_main_session_*`，logs.session_list 口径），侧栏传
                // 裸 sid——统一剥前缀后走 sanitize。
                let bare = session_id
                    .strip_prefix("agent_main_session_")
                    .unwrap_or(session_id);
                let sid = nemesis_agent::session::SessionStore::sanitize_session_id(bare);
                let session_key = format!("{}{}", WEB_SESSION_KEY_PREFIX, sid);
                if !nemesis_agent::chat_log::chat_log_exists(&session_key) {
                    return Err(format!("会话不存在: {sid}"));
                }
                let reader = ctx
                    .state
                    .session_stats
                    .as_ref()
                    .ok_or_else(|| "会话执行统计未装配（聚合器未运行）".to_string())?;
                let s = reader.flush_and_read(&session_key);
                Ok(Some(serde_json::json!({
                    "session_id": sid,
                    "stats": s,
                })))
            }
            // v3 批次 3：会话报文子页（llm/ 直读快路径）。
            // `{session_id, dir?}`——无 dir 列轮清单，带 dir 回传该轮文件
            // 内容。读盘纪律同 sessions.list（同步阻塞 IO 移出 tokio worker）。
            "llm_logs" => {
                let workspace = require_workspace(ctx)?.to_string();
                let session_id = data
                    .as_ref()
                    .and_then(|d| d.get("session_id"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "missing session_id".to_string())?;
                // 双形态兼容（stats 同款）：LogsView 会话浏览器传文件 stem，
                // 侧栏传裸 sid——统一剥前缀后走 sanitize。
                let bare = session_id
                    .strip_prefix("agent_main_session_")
                    .unwrap_or(session_id);
                let sid = nemesis_agent::session::SessionStore::sanitize_session_id(bare);
                let session_key = format!("{}{}", WEB_SESSION_KEY_PREFIX, sid);
                let round = data
                    .as_ref()
                    .and_then(|d| d.get("dir"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                tokio::task::spawn_blocking(move || {
                    SessionsHandler::llm_logs_view(&workspace, &session_key, round.as_deref())
                })
                .await
                .map_err(|e| format!("sessions.llm_logs task join failed: {e}"))?
            }
            _ => Err(format!("unknown sessions cmd: {}", cmd)),
        }
    }
}

/// 单文件回传封顶：raw envelope（save_raw=true）载荷可达 MB 级，
/// 详情页只需要可读性预览，不做字节级全量回传。
const LLM_LOG_FILE_CAP: u64 = 2 * 1024 * 1024;

impl SessionsHandler {
    /// v3 批次 3：会话报文直读（会话 home `llm/` 的 LLM 请求日志）。
    ///
    /// - `round=None`：列轮目录（名称降序），轻量清单（名称 + 文件名 +
    ///   杂务尾缀标记 `_aux`/`_subagent`）。
    /// - `round=Some(轮目录名)`：回传该轮全部文本文件内容（单文件封顶
    ///   [`LLM_LOG_FILE_CAP`]，超限回空内容 + `truncated:true`）。
    ///
    /// 安全面：session_key 服务端派生（不接受裸路径）；round 目录名过
    /// 白名单消毒（SAN-05 家族同款——`..`/分隔符塌成扁平段后诚实
    /// not found）；llm 根 = `resolve_llm_log_dir` 读侧解析（零写副作用，
    /// 不为查询铸 home）。键不可解析（未绑定/不分配档）= 诚实空清单
    /// （安全网 `_no_session` 面归 logs.requests 全局时间流，不在此重复）。
    /// pub(crate) 供测试直调（replay_pending_for 同先例）。
    pub(crate) fn llm_logs_view(
        workspace: &str,
        session_key: &str,
        round: Option<&str>,
    ) -> Result<Option<serde_json::Value>, String> {
        let Some(llm_dir) = nemesis_agent::session_home::resolve_llm_log_dir(
            std::path::Path::new(workspace),
            session_key,
        ) else {
            return Ok(Some(serde_json::json!({ "rounds": [] })));
        };
        match round {
            None => {
                // BUG-20261227-077：轮目录打开/条目读失败 loud（发现面合同
                // ——概览清单谎报少一轮 = 会话报文凭空消失；原内层
                // read_dir().ok()? + filter_map(e.ok()) 两级静默）。
                let mut rounds: Vec<serde_json::Value> = Vec::new();
                for p in crate::handlers::logs::list_subdirs_sorted_desc(&llm_dir)? {
                    // 非 UTF-8 目录名跳过：名字失真 ≠ IO 失败（BUG-076 同款）。
                    let Some(name) = p.file_name().and_then(|n| n.to_str()).map(str::to_string)
                    else {
                        continue;
                    };
                    let rd = std::fs::read_dir(&p)
                        .map_err(|e| format!("读报文轮目录 {}: {e}", p.display()))?;
                    let mut files: Vec<String> = Vec::new();
                    for e in rd {
                        let e = e.map_err(|e| format!("读报文轮条目 {}: {e}", p.display()))?;
                        if e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                            files.push(e.file_name().to_string_lossy().to_string());
                        }
                    }
                    // BUG-20261210-032：概览臂 files 必须显式排序（详情臂
                    // 同款）——read_dir 顺序是平台实现细节，直回前端顺序
                    // 跨平台不稳定。
                    files.sort();
                    rounds.push(serde_json::json!({
                        "name": name,
                        "is_aux": name.ends_with("_aux"),
                        "is_subagent": name.ends_with("_subagent"),
                        "files": files,
                    }));
                }
                Ok(Some(serde_json::json!({ "rounds": rounds })))
            }
            Some(r) => {
                // SAN-05 家族契约：轮目录名进路径前过白名单消毒（轮名
                // `{ts}_{rand}[_aux]` 全字符在白名单内逐字节不变）。
                let dir = llm_dir.join(nemesis_utils::sanitize::sanitize_path_segment(r));
                if !dir.is_dir() {
                    return Err(format!("报文轮不存在: {r}"));
                }
                let rd = std::fs::read_dir(&dir).map_err(|e| format!("报文轮读取失败: {e}"))?;
                let mut files: Vec<serde_json::Value> = Vec::new();
                // BUG-20261227-077：条目错误 loud（原 .flatten() 把中途 Err
                // 折叠成跳过——详情页文件清单不可信）。metadata/内容读取的
                // .ok() 跳过语义不动（文件级瞬态是既有容忍面，非本次条目
                // IO 合同）。
                for e in rd {
                    let e = e.map_err(|e| format!("报文轮条目读取失败: {e}"))?;
                    if !e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                        continue;
                    }
                    let name = e.file_name().to_string_lossy().to_string();
                    let Ok(meta) = e.metadata() else {
                        continue;
                    };
                    if meta.len() > LLM_LOG_FILE_CAP {
                        files.push(serde_json::json!({
                            "name": name,
                            "content": "",
                            "truncated": true,
                        }));
                    } else if let Ok(content) = std::fs::read_to_string(e.path()) {
                        files.push(serde_json::json!({
                            "name": name,
                            "content": content,
                            "truncated": false,
                        }));
                    }
                }
                files.sort_by(|a, b| {
                    a["name"]
                        .as_str()
                        .unwrap_or_default()
                        .cmp(b["name"].as_str().unwrap_or_default())
                });
                Ok(Some(serde_json::json!({ "round": r, "files": files })))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-HUNT R6（2026-10-23）：delete/clear 操作体抽出——原 inline 臂原样搬移，
// 供 handle_cmd 在 `under_history_gate` 持闸下调用（归属 loop 在场时）；
// 无 loop（退化 ctx）直调不闸。本节函数自身不闸（参数解析同样留在闸外，
// 保证 busy 拒绝路径零副作用）。
// ---------------------------------------------------------------------------

/// sessions.delete 操作体：store 删除（内存 + sessions/*.json + jsonl）→
/// 方言 SessionEnd → cron 级联停用 → 项目归属/绑定摘除。
///
/// `hard=false`（默认，2026-10-30 回收站）：store 只 detach 内存/json
/// 上下文（不删 chat_log 三件套），三件套 rename 进
/// `logs/trash/sessions/{ms}_{safe}/`（可恢复，90d TTL 清扫）。顺序刻意
/// 先 detach 后移文件：两步间崩溃 = 会话从 store 消失但 jsonl 还在
/// sessions.list —— 表现为「没删掉」，重试即成；反序则 self-heal 会把
/// 已进回收站的会话复活成空 jsonl（删除丢失，方向错误）。
/// `hard=true` = 旧语义原样（store 删除含 jsonl + meta，不可恢复）。
/// pub(crate)（新④ / v3 批次 5）：`projects.remove` 显式 `delete_sessions`
/// 逐会话复用同一级联（同闸同链，不再复制第二份删除逻辑）。
pub(crate) async fn delete_session_body(
    ctx: &RequestContext,
    session_id: &str,
    session_key: &str,
    hard: bool,
    source: &str,
) -> Result<Option<serde_json::Value>, String> {
    // Clear SessionStore (in-memory + sessions/*.json) +
    // session_logs/*.jsonl. Best-effort; absence is not an error.
    let mut trash_entry: Option<String> = None;
    // BUG-20261118-172：hard 删除级联 delete_chat_log 走 remove_file_retry
    // （thread::sleep 退避最坏 ~4.4s×4 + pending sidecar ×2）——与软删
    // trash 路径（BUG-20261031-248 已 spawn_blocking）同族，hard 臂此前
    // 漏包。BUG-20261208-052：软删臂 detach_session 同族漏网（store json
    // 候选逐个 remove_file_retry，且此前在 agent_loop 读锁持锁期间同步
    // 直调）——两臂统一克隆 Arc 出 guard 作用域再 spawn_blocking
    // （guard 不跨 await，与下方 session_end_bridge 同纪律）。
    let mut store_delete_off_worker: Option<(
        std::sync::Arc<nemesis_agent::session::SessionStore>,
        String,
        bool,
    )> = None;
    {
        let guard = ctx.state.agent_loop.read();
        if let Some(al) = guard.as_ref()
            && let Some(store) = al.session_store()
        {
            store_delete_off_worker =
                Some((std::sync::Arc::clone(store), session_key.to_string(), hard));
        }
    }
    if let Some((store, key, hard)) = store_delete_off_worker {
        let _ = if hard {
            tokio::task::spawn_blocking(move || store.delete_session(&key)).await
        } else {
            tokio::task::spawn_blocking(move || store.detach_session(&key)).await
        };
    }
    // 删除残留级联（2026-11-19）：软删/硬删两路同源——
    // ① 会话级全部放行内存态摘除（I1 重开干净：同键重建不得继承前任
    //    放行；sidecar 持久真相源已随 meta 走回收站/删除，运行态投影
    //    必须同步消失，否则 auditor 继续放行 = 安全面）。
    // ② chat_event_log 内存环摘桶（I2 删即不可见：chat.sync 不得再回放
    //    已删会话的帧；环是易逝缓存但删除到重启之间的窗口必须清）。
    // ③ episodic 记忆随删（memory 装配时检索面不再命中已删会话）；
    //    best-effort，失败留痕不阻塞删除主链。
    // ④ 任务内审批规则随删（任务粒度回收）：「🧷 本任务内允许」规则
    //    以 session_key 为 scope——同键重建不得继承前任授权；集群会话键
    //    有确定性复用形态（board:{n}），残留会把前任授权泄漏给下一任任务
    //    （软删/硬删都清）。best-effort，失败留痕不阻塞删除主链。
    #[cfg(feature = "security")]
    if let Some(st) = crate::handlers::security::session_allow_all_state() {
        st.remove(session_key);
    }
    crate::chat_event_log::evict_session(session_key);
    #[cfg(feature = "security")]
    if let Some(ws) = ctx.workspace.as_deref() {
        let rules_path = nemesis_security::approval_rules::resolve_rules_path_in_workspace(
            std::path::Path::new(ws),
        );
        match nemesis_security::approval_rules::purge_rules_for_scope(&rules_path, session_key) {
            Ok(0) => {}
            Ok(n) => tracing::info!(
                "[sessions] delete cascade: purged {n} task-scoped approval rule(s) of {}",
                session_key
            ),
            Err(e) => tracing::warn!(
                "[sessions] delete cascade: task-scoped rule purge failed for {}: {}",
                session_key,
                e
            ),
        }
    }
    #[cfg(feature = "memory")]
    if let Some(mgr) = ctx.state.memory_manager.as_ref() {
        match mgr.get_episodic_store().delete_session(session_key).await {
            Ok(n) if n > 0 => tracing::info!(
                "[sessions] delete cascade: removed {n} episodic episode(s) of {}",
                session_key
            ),
            Ok(_) => {}
            Err(e) => tracing::warn!(
                "[sessions] delete cascade: episodic cleanup failed for {}: {}",
                session_key,
                e
            ),
        }
    }
    // BUG①（2026-11-05）：hard=true 不走回收站（旧语义不可恢复），todo/
    // wip/replay 副产物级联。BUG-20261220-001：级联收敛进
    // `chat_log::delete_chat_log`（`cascade_record_sidecars` 单点，双根
    // 候选），web 层不再单列 todo 臂；软删（!hard）的 todo 由 trash_chat_log
    // 四件套化 rename 进条目，无需此处动作。
    if !hard {
        // 移入回收站（guard 作用域外——trash 不持 store 锁）。三件套全
        // 缺席（从未物化）= Ok(None)，删除即完成（trashed:false）。
        // source 由调用方声明（单删 single / 批量循环 batch——回收站列表
        // 来源徽标的依据；展示性字段，未知值由 dispatch 层落 single）。
        // 移入回收站（guard 作用域外——trash 不持 store 锁）。三件套全
        // 缺席（从未物化）= Ok(None)，删除即完成（trashed:false）。
        // source 由调用方声明（单删 single / 批量循环 batch——回收站列表
        // 来源徽标的依据；展示性字段，未知值由 dispatch 层落 single）。
        // BUG-20261031-248：trash_chat_log 内部 move_file_retry 带
        // 100ms×5 退避重试，spawn_blocking 包裹防阻塞 tokio worker。
        trash_entry = {
            let key = session_key.to_string();
            let src = source.to_string();
            tokio::task::spawn_blocking(move || {
                nemesis_agent::chat_trash::trash_chat_log(&key, &src)
            })
            .await
            .map_err(|e| format!("trash_chat_log task join failed: {e}"))?
        }?;
    }
    // 方言 SessionEnd（观察型，2026-08-29 T3）：显式删除也触发
    // （桥经 AgentLoop 的 cc_hooks_bridge 访问；未装配 = 跳过）。
    // BUG-20261212-042：桥按会话归属取（项目/agents loop 各有自己的
    // CcHookBridge，project_dir=归属根；主桥会把项目会话钩子跑在主工作区）
    // ——解析失败回退主桥，详见 resolve_session_cc_bridge。
    let session_end_bridge = crate::handlers::projects::resolve_session_cc_bridge(ctx, session_key);
    if let Some(bridge) = session_end_bridge {
        bridge.on_session_end(session_key, "deleted").await;
    }
    // Cron cascade (2026-08-25): a scheduled job pinned to this
    // session_key would otherwise FIRE on a deleted conversation
    // and resurrect it — an empty jsonl re-created + cron rows
    // appended, a session the user explicitly deleted coming
    // back as a zombie. Disable (NOT remove: the job definition
    // stays on the Tasks page for re-pointing/re-enabling) every
    // ENABLED job whose payload targets this session, and report
    // what was paused. Disabled jobs are left untouched.
    let mut paused: Vec<serde_json::Value> = Vec::new();
    if let Some(svc) = ctx.state.cron.as_ref()
        && let Ok(svc) = svc.lock()
    {
        for job in svc.list_jobs(true) {
            if !job.enabled {
                continue;
            }
            if job.payload.session_key.as_deref() != Some(session_key) {
                continue;
            }
            match svc.enable_job(&job.id, false) {
                Ok(j) => paused.push(serde_json::json!({
                    "id": j.id,
                    "name": j.name,
                })),
                Err(e) => tracing::warn!(
                    "[sessions] delete cascade: failed to pause cron job {} ({}): {}",
                    job.id,
                    job.name,
                    e
                ),
            }
        }
    }
    // （三期 2026-11-03） 看板 autopilot 父会话绑定级联——绑定本会话
    // 的启用规则自动暂停 + 评论留痕（父会话删除后规则孤儿运行 = 绑定语义
    // 破约；回收站软删同样移走 chat_log → 一致裁决）。board 未装配 = 无
    // 绑定语义，跳过。
    #[cfg(feature = "board")]
    let paused_autopilots: Vec<i64> = match ctx.state.board.as_ref() {
        Some(svc) => crate::handlers::board::pause_autopilots_bound_to(
            svc.store(),
            session_key,
            "会话被删除",
        ),
        None => Vec::new(),
    };
    // L6++ G4（2026-09-08）：项目归属联动摘除（内存索引 + sidecar
    // project 字段——meta 已随 delete_chat_log 删除时为 no-op）。
    // bridge 未装配 = 无项目分组语义，跳过。
    if let Some(bridge) = crate::handlers::projects::projects_bridge() {
        bridge.forget_session(session_key);
    }
    // B（2026-09-23 多会话并行清账）：绑定注册表级联摘除（指向
    // 该会话的键全清，不留悬空绑定）。best-effort：workspace 缺
    // 席（退化 ctx）= 跳过；删除会话后绑定残留会让 get-or-create
    // 误判「已绑」，产生「保存了却找不到会话」的错觉。
    if let Some(ws) = ctx.workspace.as_deref() {
        let removed = crate::session_bindings::remove_session(ws, session_id);
        if removed > 0 {
            tracing::info!(
                "[sessions] delete cascade: removed {} binding(s) for {}",
                removed,
                session_id
            );
        }
    }
    let out = serde_json::json!({
        "deleted": session_id,
        "trashed": trash_entry.is_some(),
        "trash_entry": trash_entry,
        "paused_cron_jobs": paused,
    });
    // board 缺席时 out 不可变（影子投影——无 feature 不产 unused_mut）。
    #[cfg(feature = "board")]
    let out = {
        let mut out = out;
        out["paused_autopilots"] = serde_json::json!(paused_autopilots);
        out
    };
    Ok(Some(out))
}

/// sessions.clear 操作体：jsonl 先截 + store 清（self-heal 顺序）+
/// 项目归属摘除。clear 不做 cron 级联（会话还在，job 跟着空会话合法）。
async fn clear_session_body(ctx: &RequestContext, session_key: &str) -> Result<(), String> {
    // Clear SessionStore messages + session_logs jsonl (keep meta/key).
    // Order matters (2026-08-25 self-heal note): truncate the
    // chat_log FIRST, then drop the store json. If we crashed
    // between the two steps the other way round, the surviving
    // jsonl would let `rebuild_from_chat_log` resurrect the
    // content the user just asked to clear. jsonl-first keeps the
    // rebuild path unable to revive cleared data.
    // BUG-20261208-052：clear_chat_log 全量 jsonl 读 + 截断写 + ledger/
    // boundary 级联，spawn_blocking 防阻塞 tokio worker（export 同款
    // BUG-20261102-302 家族纪律）。
    let clear_key = session_key.to_string();
    tokio::task::spawn_blocking(move || nemesis_agent::chat_log::clear_chat_log(&clear_key))
        .await
        .map_err(|e| format!("清空会话 task join failed: {e}"))?
        .map_err(|e| format!("清空会话失败: {e}"))?;
    // BUG①（2026-11-05）：清空 = 全新会话语义，todo 清单一并清（不参与
    // self-heal 重建）。BUG-20261220-001：todo/wip/replay 副产物级联收敛
    // 进 `chat_log::clear_chat_log`（`cascade_record_sidecars` 单点，与
    // `/clear`、`chat.clear` 入口同面），web 层不再单列 todo 臂。
    let guard = ctx.state.agent_loop.read();
    if let Some(al) = guard.as_ref()
        && let Some(store) = al.session_store()
    {
        store.clear_session(session_key);
    }
    drop(guard);
    // L6++ G4（2026-09-08）：clear 重置会话 → 项目归属一并解除
    // （摘索引 + sidecar project 字段，title 保留——防 owner_of
    // 的 sidecar 兜底把绑定「复活」）。bridge 未装配 = 跳过。
    if let Some(bridge) = crate::handlers::projects::projects_bridge() {
        bridge.forget_session(session_key);
    }
    // （三期 2026-11-03） 看板 autopilot 父会话绑定级联——clear 后
    // 父会话账本空（chat_log 截空 = L23 存活判据不成立），绑定规则自动
    // 暂停（规格明确 clear 也在裁决范围：空会话继承零上下文 = 绑定无意义，
    // 与 cron job 的「clear 不级联」刻意不同——那边会话骨架还在）。board
    // 未装配 = 无绑定语义，跳过。
    #[cfg(feature = "board")]
    if let Some(svc) = ctx.state.board.as_ref() {
        let paused = crate::handlers::board::pause_autopilots_bound_to(
            svc.store(),
            session_key,
            "会话被清空",
        );
        if !paused.is_empty() {
            tracing::info!(
                "[sessions] clear cascade: paused {} board autopilot(s) bound to {}",
                paused.len(),
                session_key
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// （2026-10-18 snooze） 暂停时刻解析 + 到期唤醒 sweeper
// ---------------------------------------------------------------------------

/// 解析暂停时刻：i64 相对秒（自现在起）或 RFC3339 绝对时刻，统一归一为
/// RFC3339（本地时区）。过去时刻/非正秒数 = 诚实报错——「立即恢复」是
/// unsnooze 的语义，不静默吞掉（否则用户输错单位会把 8h 暂停变成 8s）。
pub(crate) fn parse_snooze_until(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if let Ok(secs) = raw.parse::<i64>() {
        if secs <= 0 {
            return Err(format!("相对秒数必须为正整数: {raw}"));
        }
        // 用户可控秒数双重坏带：panicking 构造带（>~9.2e15s chrono 内部
        // 毫秒 i64 溢出）+ 加法溢出带（>~7.5e12s 溢出 NaDateTime 年域，
        // `+` 对 None expect panic）——try_seconds + checked_add_signed
        // 双闸，越界诚实报错不炸 handler。
        let delta = chrono::TimeDelta::try_seconds(secs)
            .ok_or_else(|| format!("秒数超出可表示范围: {raw}"))?;
        let due = chrono::Local::now()
            .checked_add_signed(delta)
            .ok_or_else(|| format!("暂停时刻超出可表示范围: {raw}"))?;
        return Ok(due.to_rfc3339());
    }
    let dt = chrono::DateTime::parse_from_rfc3339(raw).map_err(|_| {
        format!("until 需为相对秒数（如 3600）或 RFC3339（如 2026-10-19T09:00:00+08:00）: {raw}")
    })?;
    if dt.with_timezone(&chrono::Local) <= chrono::Local::now() {
        return Err(format!("暂停时刻已过去: {raw}"));
    }
    Ok(dt.with_timezone(&chrono::Local).to_rfc3339())
}

/// 到期唤醒 sweeper（gateway 常驻；upload sweeper 同款装配形态）。每 10s
/// 扫一遍 meta sidecar——量级 = 会话数（每个一个小 JSON 读），可忽略。
///
/// `shutdown` = gateway 终态令牌（runtime.rs 传
/// `shutdown::terminal_cancel_token().clone()`）。BUG-20261119-208：本循环
/// 是 BUG-20261115-023 停机家族的 nemesis-web 侧漏网成员（023 横扫只扫了
/// nemesisbot crate）——裸 timer park 无停机臂，gateway Step 24
/// `cancel_terminal_tasks()` 后本循环还在 10s park 上活着，排空窗内每
/// 10s 继续唤醒到期会话注入新 turn（对抗 drain「在途 turn 归零」不变量）
/// 并补投滞留 pending。等待点换装同族契约：前置 `is_cancelled` 检查
/// （预取消零工作）+ select 令牌优先于 tick（取消后确定性退出，不
/// re-park）。工作在等待点之后——取消抢占发生在任何一轮工作之前。
/// 返回任务 JoinHandle（生产调用点丢弃 = detach，令牌承担停机收口；
/// 测试用 join 断言退出时序）。
pub fn spawn_snooze_sweeper(
    shutdown: tokio_util::sync::CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(10));
        interval.tick().await; // 首 tick 立即返回（启动期无需抢跑——A3 孤儿
        // 已在装配期 drain_orphan_a3_once 抢跑扫过（BUG-20261223-032），
        // pending 族 append 模型无覆写丢失面；本循环 +10s 首拍只是稳态兜底）
        loop {
            // 前置取消检查：收口语义优先于最后一拍工作量（预取消形态
            // wake/drain 都不跑）。
            if shutdown.is_cancelled() {
                break;
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = interval.tick() => {}
            }
            let woken = wake_due_sessions();
            if woken > 0 {
                tracing::info!("[sessions] snooze sweeper 唤醒 {woken} 个会话");
            }
            drain_orphan_pending();
            // A3 滞留补投（msg_class 单轨 §10-8）：busy 指令队列 + 通告
            // stash 的重启 hydrate——同轮跑两族（量级常态零文件零开销）。
            drain_orphan_instruction_queues();
            drain_orphan_notice_stashes();
        }
    })
}

// —— L22（2026-11-03 snooze 排队）：暂停期消息重放 hook ——

/// 重放 hook 签名：按会话键取走全部 pending（[`nemesis_agent::chat_log::
/// take_session_pending`]）并经该会话归属 loop 的 reinject 通道逐条重放，
/// 返回成功注入条数。loop 缺席（停机窗口/未装配）= 0——pending 落盘保
/// 留，sweeper 下轮重试（自愈不丢失）。
pub type SnoozeReplayHook = std::sync::Arc<dyn Fn(&str) -> usize + Send + Sync>;

/// 进程级 hook 槽。**设计偏差说明**（vs OnceLock，PROJECTS_BRIDGE 同款）：
/// OnceLock 只能 set 一次，crate 测试需要「无 hook」与「假 hook」形态并
/// 存（并行测试共享槽）——`RwLock<Option<_>>` 生产语义相同（gateway 装配
/// 期安装一次、sweeper/unsnooze 只读）且测试可置换。
static SNOOZE_REPLAY_HOOK: std::sync::RwLock<Option<SnoozeReplayHook>> =
    std::sync::RwLock::new(None);

/// gateway 装配期安装重放 hook（runtime.rs：三臂 loop 解析 + inject_inbound）。
pub fn set_snooze_replay_hook(hook: Option<SnoozeReplayHook>) {
    *SNOOZE_REPLAY_HOOK.write().expect("snooze replay hook lock") = hook;
}

/// 调 hook 重放某会话的 pending；无 hook（单测/未装配）= 0（pending 保
/// 留在盘上，不丢）。pub(crate) 供测试直调（wake_due_sessions 同先例）。
pub(crate) fn replay_pending_for(session_key: &str) -> usize {
    let hook = SNOOZE_REPLAY_HOOK
        .read()
        .expect("snooze replay hook lock")
        .clone();
    match hook {
        Some(h) => h(session_key),
        None => 0,
    }
}

/// 滞留兜底（sweeper 每轮）：摘标记后 loop 短暂不可用的停机窗口会把
/// pending 滞留在盘上（标记已摘，正常唤醒不再覆盖）——每轮扫 pending
/// 残留，对「非暂停中」的会话补投。会话已删除（jsonl 没了）= 重放无主，
/// 就地清 pending（防复活已删会话 + 防无限重试）。hook 返 0（loop 仍缺
/// 席）= 文件保留下轮重试。量级：pending 文件只在暂停窗口/滞留场景存在，
/// 常态零文件零开销。pub(crate) 供测试直调。
pub(crate) fn drain_orphan_pending() {
    for key in nemesis_agent::chat_log::pending_sessions() {
        if nemesis_agent::chat_log::session_snoozed_until(&key).is_some() {
            continue; // 仍在暂停期——正常唤醒流程负责
        }
        if !nemesis_agent::chat_log::chat_log_exists(&key) {
            // 会话已删除：pending 随之作废（delete_chat_log 级联遗漏的
            // 竞态残留在此收敛）。直接 take 后丢弃——**不能**走 hook：
            // loop 解析对已删会话仍命中主槽，注入会让 process_admitted
            // 早落盘复活已删会话。
            // BUG-20261215-010：软删（回收站）不再进本臂——pending sidecar
            // 随 trash 条目进站（滞留形态不出现），restore 带回排队；本臂
            // 只服务硬删竞态窗口。
            let discarded = nemesis_agent::chat_log::take_session_pending(&key);
            tracing::info!(
                "[sessions] 会话已删除，作废滞留 pending {} 条: {key}",
                discarded.len()
            );
            continue;
        }
        let delivered = replay_pending_for(&key);
        if delivered > 0 {
            tracing::info!("[sessions] 滞留 pending 补投 {delivered} 条: {key}");
        }
    }
}

// —— A3（msg_class 单轨 §10-8，2026-11-21 拍板）：指令队列 / 通告 stash
//    滞留补投——snooze pending 之上补齐其余两个持有区，进程重启零丢失 ——

/// A3 重放 hook 签名：按会话键注入一批已 hydrate 的 InboundMessage（指令
/// 条目 / 通告条目由调用方分别构造为正确 class），返回**按序注入的前缀
/// 长度**——遇败即断（见 [`inject_in_prefix_order`]），调用方把
/// `msgs[delivered..]` 写回侧车（restore_*），sweeper 下轮重试（与
/// [`SnoozeReplayHook`] 同纪律：不丢，等恢复）。
pub type PersistedReplayHook = std::sync::Arc<
    dyn Fn(&str, Vec<nemesis_types::channel::InboundMessage>) -> usize + Send + Sync,
>;

/// 进程级 hook 槽（与 [`SNOOZE_REPLAY_HOOK`] 同款 RwLock<Option<_>> 形态
/// ——gateway 装配期安装一次，测试可置换）。
static PERSISTED_REPLAY_HOOK: std::sync::RwLock<Option<PersistedReplayHook>> =
    std::sync::RwLock::new(None);

/// gateway 装配期安装 A3 重放 hook（runtime.rs：三臂 loop 解析 +
/// inject_inbound）。
pub fn set_persisted_replay_hook(hook: Option<PersistedReplayHook>) {
    *PERSISTED_REPLAY_HOOK
        .write()
        .expect("persisted replay hook lock") = hook;
}

/// 调 hook 注入一批持久化消息；无 hook（单测/未装配）= 0（调用方写回侧车）。
fn replay_persisted_for(
    session_key: &str,
    msgs: Vec<nemesis_types::channel::InboundMessage>,
) -> usize {
    let hook = PERSISTED_REPLAY_HOOK
        .read()
        .expect("persisted replay hook lock")
        .clone();
    match hook {
        Some(h) => h(session_key, msgs),
        None => 0,
    }
}

/// A3 活阴影探针槽（BUG-20261202-032）：gateway 装配期安装，判定某会话
/// 的持有区是否握有镜像对应的活条目（Inbox::holds_persisted——Instruction
/// 类排队行或通告 stash 非空）。true = 侧车是活写穿镜像（内存态=盘上态），
/// sweeper 必须跳过 take——活会话持有区被周期性盗取 → busy 闸重持有 →
/// 每 10s sweep 指数级复制（非 cron 指令每副本烧一轮真 LLM；通告重复
/// 文本挤占 stash 容量逐出异类通告）。与 [`drain_orphan_pending`] 的
/// 「仍在暂停期 → continue」守卫同纪律（族早有，A3 族补齐）。
/// None（单测/未装配）= false = 照常 take（孤儿 hydrate 行为不变）。
/// 竞态注记：探针-then-take 窗口内新到持有条目仍可能单份重复（探针判空
/// 后恰有消息入持）——有界一次，与设计声明的崩溃窗口重复同类，至少一次
/// 语义可容忍；不修复该窗口（无共享锁下的完备互斥需要 inbox 级协议，
/// 复杂度不成比例）。
pub type PersistedHoldProbe = std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>;

static PERSISTED_HOLD_PROBE: std::sync::RwLock<Option<PersistedHoldProbe>> =
    std::sync::RwLock::new(None);

/// gateway 装配期安装 A3 活阴影探针（runtime.rs：三臂 loop 解析 +
/// holds_persisted）。
pub fn set_persisted_hold_probe(probe: Option<PersistedHoldProbe>) {
    *PERSISTED_HOLD_PROBE
        .write()
        .expect("persisted hold probe lock") = probe;
}

/// 查探针：某会话持有区是否握有镜像对应活条目。无探针 = false（孤儿臂）。
fn session_holds_persisted(session_key: &str) -> bool {
    let probe = PERSISTED_HOLD_PROBE
        .read()
        .expect("persisted hold probe lock")
        .clone();
    match probe {
        Some(p) => p(session_key),
        None => false,
    }
}

/// A3 前缀投递内核：按序逐条注入，**遇败即断**，返回前缀长度。sweeper
/// 把 `msgs[delivered..]` 写回侧车（[`drain_orphan_instruction_queues`] /
/// [`drain_orphan_notice_stashes`] 尾部切片）——delivered 必须是前缀长度，
/// 不能是「成功条数」：注入目标通道满/关闭时首条失败、并发消费腾出槽位
/// 后续条目可能成功，filter-continue 形态返回的非前缀计数会让首条既未
/// 注入也未写回（丢失）、后续条目已注入又写回（下轮重复）——至少一次
/// 语义（取「不丢」为优先不变量）两头破。BUG-20261127-030。
/// pub：gateway 侧两个 hook 闭包（runtime.rs）与测试同源消费。
pub fn inject_in_prefix_order(
    msgs: &[nemesis_types::channel::InboundMessage],
    mut inject: impl FnMut(&nemesis_types::channel::InboundMessage) -> bool,
) -> usize {
    let mut delivered = 0usize;
    for m in msgs {
        if inject(m) {
            delivered += 1;
        } else {
            break;
        }
    }
    delivered
}

/// A3 滞留补投内核（sweeper 每轮对一族侧车跑一遍）：会话已删 = take 后
/// 作废（防复活已删会话——与 [`drain_orphan_pending`] 同臂）；**活阴影会话
/// = skip**（持有区握有 Instruction 活条目 = 侧车是活写穿镜像非孤儿，
/// BUG-20261202-032——take 重注入会经 busy 闸重持有，每轮 sweep 指数级
/// 复制）；其余（孤儿：崩溃残留/loop 缺席/持有区空）= take-first 注入，
/// 失败余量写回侧车下轮重试。**至少一次语义**：注入后崩溃的窗口内条目
/// 会重复投递（指令类重入闸有幂等面——cron 合闸/goals 评估重入），取
/// 「不丢」为优先不变量。
pub(crate) fn drain_orphan_instruction_queues() {
    for key in nemesis_agent::chat_log::instruction_queue_sessions() {
        if !nemesis_agent::chat_log::chat_log_exists(&key) {
            let discarded = nemesis_agent::chat_log::take_instruction_queue(&key);
            if !discarded.is_empty() {
                tracing::info!(
                    "[sessions] 会话已删除，作废滞留指令队列 {} 条: {key}",
                    discarded.len()
                );
            }
            continue;
        }
        // 活阴影守卫（BUG-20261202-032）：持有区握有 Instruction 活条目 =
        // 侧车是活写穿镜像，take 重注入 = busy 闸重持有 → 每轮 sweep 指数
        // 级复制。跳过（与 drain_orphan_pending 的 snooze-skip 同纪律）。
        if session_holds_persisted(&key) {
            continue;
        }
        let msgs = nemesis_agent::chat_log::take_instruction_queue(&key);
        if msgs.is_empty() {
            continue;
        }
        let delivered = replay_persisted_for(&key, msgs.clone());
        if delivered < msgs.len() {
            // 余量写回（snooze 重放写回同纪律）：loop 缺席/注入失败不丢，
            // 等下轮。写回走 restore（镜像写全量）。
            nemesis_agent::chat_log::restore_instruction_queue(
                &key,
                &msgs[delivered.min(msgs.len())..],
            );
            tracing::info!(
                "[sessions] 指令队列补投 {delivered}/{} 条（余量写回下轮重试）: {key}",
                msgs.len()
            );
        } else {
            tracing::info!("[sessions] 指令队列滞留补投 {} 条: {key}", msgs.len());
        }
    }
}

/// 通告 stash 滞留补投：行格式 PersistedNotice → 构造器重建 Notice 条目
/// （kind 烤死 class）→ 同一 hook 注入；失败余量按原始行写回
/// （InboundMessage 投影与 PersistedNotice 一一对应，尾部切片同序）。
/// 活阴影守卫同指令队列臂（BUG-20261202-032）：stash 非空的活会话跳过。
pub(crate) fn drain_orphan_notice_stashes() {
    for key in nemesis_agent::chat_log::notice_stash_sessions() {
        if !nemesis_agent::chat_log::chat_log_exists(&key) {
            let discarded = nemesis_agent::chat_log::take_notice_stash(&key);
            if !discarded.is_empty() {
                tracing::info!(
                    "[sessions] 会话已删除，作废滞留通告 stash {} 条: {key}",
                    discarded.len()
                );
            }
            continue;
        }
        // 活阴影守卫（BUG-20261202-032）：同指令队列臂——stash 非空的
        // 活会话，侧车是活镜像，take 重注入会重复膨胀 stash 并挤占容量
        // 逐出异类通告。跳过。
        if session_holds_persisted(&key) {
            continue;
        }
        let persisted = nemesis_agent::chat_log::take_notice_stash(&key);
        if persisted.is_empty() {
            continue;
        }
        let msgs = persisted
            .iter()
            .map(|p| {
                nemesis_types::channel::InboundMessage::notice(
                    p.entry.kind.clone(),
                    p.entry.channel.clone(),
                    p.entry.chat_id.clone(),
                    p.session_key.clone(),
                    p.entry.content.clone(),
                )
            })
            .collect::<Vec<_>>();
        let delivered = replay_persisted_for(&key, msgs);
        if delivered < persisted.len() {
            let tail = &persisted[delivered.min(persisted.len())..];
            nemesis_agent::chat_log::restore_notice_stash(&key, tail);
            tracing::info!(
                "[sessions] 通告 stash 补投 {delivered}/{} 条（余量写回下轮重试）: {key}",
                persisted.len()
            );
        } else {
            tracing::info!(
                "[sessions] 通告 stash 滞留补投 {} 条: {key}",
                persisted.len()
            );
        }
    }
}

/// A3 两族孤儿补投的一次性装配期入口（BUG-20261223-032）：gateway 在
/// init_services（通道/web/cron 三个 Instruction 流量源启动）之前调用——
/// sweeper 首个工作拍在 spawn+10s，且 cron arm 早于 hydrate 的旧时序下，
/// 窗口内任何 admission 突变的镜像全量写穿（新指令入队覆写孤儿行 /
/// notice stash 把 iqueue 侧写空删除）会把未 hydrate 的孤儿行静默吞掉，
/// 违反「不丢为优先不变量」。装配期先扫一轮：此刻 hook/探针已在位、
/// reinject 通道有界缓冲（空载必成功），hydrate 语义与 sweeper 完全同源
/// （loop 缺席臂照常写回下轮重试）。pub：gateway 装配（gateway.rs）消费。
pub fn drain_orphan_a3_once() {
    drain_orphan_instruction_queues();
    drain_orphan_notice_stashes();
}

/// 扫描到期暂停项并执行唤醒，返回唤醒数（pub(crate) 供测试直调）。
///
/// 唤醒编排五件套：摘标记（chat_log 真相源，竞速安全——并发 sweeper/
/// unsnooze 只有一方拿到 Some）→ 注入恢复 system 行（jsonl 真相源）→
/// `chat_event_log::record` 入环 + chat.activity 广播（sweep 不经 web 的
/// record 点，已开 ChatPanel 窗口的活同步必须在这里手动补）→
/// `publish_global_event("session.updated")`（侧栏 force 刷新信号）→
/// **重放暂停期排队的消息**（L22：经 replay hook 逐条 inject_inbound；
/// 标记已摘所以重放消息过 gate 不再被排队——顺序不可颠倒，先重放会被
/// 本闸再度排队成环）。
pub(crate) fn wake_due_sessions() -> usize {
    let now = chrono::Local::now();
    let mut woken = 0;
    for (stem, until, _) in nemesis_agent::chat_log::snoozed_sessions() {
        // 只认 web 命名空间（snooze 写入路径只有 sessions handler，只收
        // web sid）；其他 stem 防御性跳过，不做有损还原。
        let Some(sid) = stem.strip_prefix("agent_main_session_") else {
            continue;
        };
        let Ok(due) = chrono::DateTime::parse_from_rfc3339(&until) else {
            // 坏标记不阻塞其他项。写入路径只产 RFC3339，坏标记只会来自手
            // 工改盘——静默跳过（sweeper 10s 一轮，WARN 会周期刷屏）。
            continue;
        };
        if due.with_timezone(&chrono::Local) > now {
            continue;
        }
        let session_key = format!("{}{}", WEB_SESSION_KEY_PREFIX, sid);
        // BUG-20261031-231：会话 jsonl 重写窗口（rewind/redo）进行中 →
        // 本轮整条目跳过（标记保留，10s 后下轮重试——窗口通常亚秒级）。
        // 必须先于摘标记：旧序「摘标记 → 落唤醒行」在窗口内行被截断吞掉
        // = 标记已摘、留痕永久丢失。
        if nemesis_agent::chat_log::history_rewrite_active(&session_key) {
            continue;
        }
        let Some((_, note)) = nemesis_agent::chat_log::clear_session_snooze(&session_key) else {
            continue; // 已被并发方摘掉
        };
        // 会话可能在暂停期间被删除——不复活（no jsonl = scan 不可见）。
        if !nemesis_agent::chat_log::chat_log_exists(&session_key) {
            continue;
        }
        let content = match note {
            Some(n) => format!("⏰ 会话暂停已到期，自动恢复（{n}）"),
            None => "⏰ 会话暂停已到期，自动恢复".to_string(),
        };
        nemesis_agent::chat_log::append_chat_log(&session_key, "system", &content);
        // BUG-HUNT R9：record 键空间契约是完整会话键（send_to_session
        // 「记录键优先会话键（跨连接稳定）」、record_tool「与 send_to_session
        // 同域」），chat.sync 按完整键重建桶查。此前传裸 sid——恢复行落进
        // 无人查询的孤儿桶，断线窗口内唤醒的会话重连补拉看不到此行
        // （jsonl 有、补拉无）。publish_activity 内部剥前缀还原裸 sid，
        // chat.activity 信号形态不变。恢复行已落盘（上方 append_chat_log
        // system 行）→ occupies=Some(true) 占行号锚（行号锚漂移根修）。
        crate::chat_event_log::record(
            &session_key,
            "system",
            &content,
            None,
            None,
            None,
            Some(true),
        );
        crate::chat_event_log::publish_global_event(
            "session.updated",
            serde_json::json!({
                "session_id": sid,
                "snoozed_until": serde_json::Value::Null,
            }),
        );
        // 重放暂停期排队的消息（标记已摘——重放消息过 gate 不再被
        // 排队）。loop 缺席（停机窗口）= 0，pending 落盘保留，sweeper 下
        // 轮的 orphan 兜底臂补投（自愈不丢失）。
        let delivered = replay_pending_for(&session_key);
        if delivered > 0 {
            tracing::info!("[sessions] snooze 唤醒重放 {delivered} 条暂停期消息: {session_key}");
        }
        woken += 1;
    }
    woken
}
