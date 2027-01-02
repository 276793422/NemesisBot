//! Chat log module — append-only JSONL log for user-facing chat history.
//!
//! Session files (`sessions/`) serve LLM context recovery (summarization,
//! truncation). This module provides a separate, append-only log that never
//! gets truncated, ensuring the user-facing chat history is always complete.

use chrono::Local;
use nemesis_path::default_path_manager;
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use crate::r#loop::FileChange;
use crate::work_timeline::WorkTimeline;

/// 静态加密组件名（`security.storage_encryption.components` 值域；
/// `nemesis_utils::storage_enc` 以此寻 DEK——`vault:storage/chat_log`
/// 别名条目）。作用面 = 本模块的会话消息 jsonl 三个写入点
/// （write_chat_entry / fork 批写 / truncate 原子重写）与全部读点
/// （read_chat_log / patch_last_user_row_images）；boundary 侧车无消息
/// 正文不入 v1 加密范围（模块文档诚实边界）。
const STORAGE_ENC_COMPONENT: &str = "chat_log";

/// 进程单例访问口——本模块全部寻址（jsonl/meta/pending/boundary/迁移）的
/// 唯一入口。测试构建下首访先把单例 home 重定向到进程级临时目录
/// （`crate::test_home`），单元测试的 chat_log / meta 侧车写入不再泄漏
/// 真实 `~/.nemesisbot`；生产构建直通。
fn singleton() -> &'static nemesis_path::PathManager {
    #[cfg(test)]
    crate::test_home::ensure_redirected();
    default_path_manager()
}

/// （2026-10-13 机会项） 交付物条目单一真相源在 `nemesis_types::agent`
/// （`AgentEvent::DeliverablesRegistered` 载荷与本字段共用同一 serde 形态，
/// 不维护两份镜像 struct）；本模块 re-export 保持 `crate::chat_log::
/// PresentedFile` 路径稳定。与 D3 `file_changes` 的分工：file_changes 是
/// 「改了什么」（消息↔文件变更映射，服务 rewind/diff），deliverables 是
/// 「该看什么」（结果面向用户的产物指引，服务前端交付物卡片）。路径引用
/// 不落字节（与 images 同语义）。
pub use nemesis_types::agent::PresentedFile;

/// （devtool-upgrade 阶段 5） chat_log 条目在 `role`/`content` 之外的
/// 可选元数据。jsonl 行 shape 的单一真相源仍是 [`write_chat_entry`]；本
/// struct 是**写入 API** 的单一入口——扩字段只动这里，不再加位置参数
/// （`append_chat_log_full*` 旧签名保留为薄包装，存量调用点不动）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ChatLogMeta<'a> {
    /// `"model"` 字段（assistant 行的「供应商·模型名」徽标）。`None` 不写。
    pub model: Option<&'a str>,
    /// `"cron_job_id"` 字段（定时任务来源标记）。`None` 不写。
    pub cron_job_id: Option<&'a str>,
    /// `"cron_job_name"` 字段。`None` 不写。
    pub cron_job_name: Option<&'a str>,
    /// `"images"` 字段（图片**路径引用**，不落字节）。空切片不写。
    pub images: &'a [String],
    /// `"file_changes"` 字段——本 turn 声明式文件工具的变更清单
    /// （`[{path, kind}]`；AgentLoop 在 dispatch 瀑布经 `preview_all`
    /// 收集，assistant 最终回复落盘时去重随行）。消息↔文件变更映射；
    /// 会话级 diff 查看器的数据源。空切片不写——旧条目/无变更解析
    /// 不受影响。
    pub file_changes: &'a [FileChange],
    /// （2026-10-13 机会项） `"deliverables"` 字段——本 turn 的交付物
    /// 清单（`[{path, title, note}]`；`present_files` 工具登记，assistant
    /// 最终回复落盘时去重随行）。与 `file_changes` 并列不重叠：前者服务
    /// 变更映射（rewind/diff），后者服务交付展示。空切片不写。
    pub deliverables: &'a [PresentedFile],
    /// （devtool-upgrade 阶段 5） `"checkpoint_turn"` 字段——本行所属
    /// turn 的 checkpoint 序号（`turn_preamble` begin 的值随 admission 穿针
    /// 到行落盘点）。E3 消息级回退用它把 jsonl 行精确定位回 checkpoint
    /// turn（不靠内容/时间戳猜测）。`None` 不写——无 checkpoint store 的
    /// 行回退时只截断对话不回滚文件。
    pub checkpoint_turn: Option<usize>,
    /// BUG-20261025-19：`"steer"` 字段——本行是轮中间的 steer 注入行
    /// （run_loop 注入路径写入，`role` 仍是 `"user"` 但**不是轮首**）。
    /// rewind/fork 的轮边界判定（[`is_user_turn_boundary`]）据此跳过本行
    /// ——否则「撤销最后一轮」的截断点会切在 steer 行上，轮的提问与首轮
    /// 回复残留、只删掉 steer 尾巴。`false` 不写（缺字段 = 旧行/普通行，
    /// 一律按轮边界处理，与旧行为逐字节一致）。
    pub steer: bool,
    /// Work 时间线（2026-10-30 ChatPanel 长任务时间线改造）：本 turn 的
    /// 「中间轮叙述+工具调用」交错时间线（`work_timeline::WorkTimeline`），
    /// assistant 最终回复行随行落盘（`"work"` 键）。`None` 不写——直答
    /// （无中间轮）与旧条目读侧不受影响（与 file_changes 同一宽容读契约）。
    pub work: Option<&'a WorkTimeline>,
    /// 集群续行节点徽章（2026-09-23 集群续行归属，2026-11-12 续行回主路
    /// 收编进 meta）：`"source_node"` 字段 = 实际执行任务的集群节点名
    /// （`cluster_rpc` 派发的续行回复由主 LLM 转述，干活的是远端节点）。
    /// `Some` 时 Dashboard 渲染「节点 X」徽章（与模型徽章并列）；`None`
    /// （普通回复）不写该键——旧 jsonl 条目照常解析，读侧缺字段 = 无徽章。
    pub source_node: Option<&'a str>,
    /// 系统通知标记（2026-11-16 系统注入消息渲染成用户气泡 BUG）：本行是
    /// **系统注入**消息（后台任务完成唤醒/审批裁决回灌/Turn WAL 续轮等
    /// `sender_id=="system"` 的注入源）而非真人发言——role 仍是 `"user"`
    /// （通知轮是真实轮次：`is_projected_chat_row` 上下文重建投影与
    /// `is_user_turn_boundary` 轮边界判定全依赖 role=user，改 role 会破
    /// 重建与 rewind），但 Dashboard 据此渲染成系统通知条而非用户气泡。
    /// admission 落盘点按 `sender_id=="system"` 推导（metadata 显式值
    /// 优先）。`None` 不写——真人消息/旧条目缺字段 = 用户气泡，逐字节
    /// 旧行为。
    pub system_notice: Option<&'a str>,
    /// 用户行为学习采集（2026-11-24 批 C ⑥）：`"channel"` 字段——本行**
    /// 真人来源通道**（`InboundMessage.channel`：web/telegram/feishu/...）。
    /// userprofile 的 DialogueRow 据此做通道来源标记（IM vs Dashboard 分流
    /// 统计与风格读法）。admission 两处真人 user 行落盘点写入；assistant/
    /// system/委派行不写（`None` 不写键——缺字段 = 未知通道，读侧宽容，
    /// 旧条目照常解析）。
    pub channel: Option<&'a str>,
}

/// 全字段追加入口（`ChatLogMeta` 携带全部可选元数据）。
pub fn append_chat_log_meta(session_key: &str, role: &str, content: &str, meta: &ChatLogMeta<'_>) {
    write_chat_entry(
        session_key,
        role,
        content,
        meta.model,
        meta.cron_job_id,
        meta.cron_job_name,
        meta.images,
        meta.file_changes,
        meta.deliverables,
        meta.checkpoint_turn,
        meta.source_node,
        meta.steer,
        meta.work,
        meta.channel,
        None,
        meta.system_notice,
    );
}

/// 把本 turn 的 FileChange 流水按 `path` 去重——保留首次出现顺序，
/// `kind` 取**最后一次**声明（同文件先 Create 后 Modify，对消息级展示的
/// 语义就是「该文件被动过」；Create/Delete 的恢复语义由 checkpoint 保留，
/// 不受此投影影响）。AgentLoop drain 时调用（单一投影点，M3 依赖此形状）。
/// 字面键版——同文件双形态声明（绝对/相对、`\`/`/`，BUG-20261110-047
/// 实证现象）会产出重复条目；生产路径走
/// [`dedup_file_changes_with_key`]（checkpoint comparable 归一键）。
pub fn dedup_file_changes(changes: Vec<FileChange>) -> Vec<FileChange> {
    dedup_file_changes_with_key(changes, |p| p.to_string())
}

/// [`dedup_file_changes`] 的归一键版：`key` 把声明串映射到可比形态
/// （生产传 `CheckpointStore::comparable_path_form`），同文件双形态在
/// 投影中合并为一条（首现原文保留、kind 取最后）。
pub fn dedup_file_changes_with_key(
    changes: Vec<FileChange>,
    key: impl Fn(&str) -> String,
) -> Vec<FileChange> {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut out: Vec<FileChange> = Vec::with_capacity(changes.len());
    for c in changes {
        let k = key(&c.path);
        match seen.get(&k) {
            Some(&i) => out[i].kind = c.kind,
            None => {
                seen.insert(k, out.len());
                out.push(c);
            }
        }
    }
    out
}

/// 把本 turn 的交付物按 `path` 去重——与 [`dedup_file_changes`] 同规则：
/// 保留首次出现顺序（展示顺序稳定），`title`/`note` 取**最后一次**登记
/// （agent 对同一产物的最新描述胜出）。
pub fn dedup_presented_files(files: Vec<PresentedFile>) -> Vec<PresentedFile> {
    let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut out: Vec<PresentedFile> = Vec::with_capacity(files.len());
    for f in files {
        match seen.get(&f.path) {
            Some(&i) => {
                out[i].title = f.title;
                out[i].note = f.note;
            }
            None => {
                seen.insert(f.path.clone(), out.len());
                out.push(f);
            }
        }
    }
    out
}

/// Append a chat message to the JSONL log file.
pub fn append_chat_log(session_key: &str, role: &str, content: &str) {
    append_chat_log_full(session_key, role, content, None, None, None);
}

/// Append a chat message with an optional model badge (`provider/name`).
///
/// When `model` is `Some`, an extra `"model"` field is written so the
/// Dashboard can render a "供应商·模型名" badge on the assistant message after
/// a history reload. `None` (user rows, legacy callers) omits the field — old
/// jsonl entries without it parse fine (read side treats missing = no badge).
pub fn append_chat_log_with_model(
    session_key: &str,
    role: &str,
    content: &str,
    model: Option<&str>,
) {
    append_chat_log_full(session_key, role, content, model, None, None);
}

/// 集群续行归属（2026-09-23）：模型徽章 + worker 节点归属的追加变体。
///
/// `source_node` = 实际执行任务的集群节点名（`cluster_rpc` 派发的续行回复
/// 由主 LLM 转述，干活的是远端节点）。`Some` 时写入 `"source_node"` 字段，
/// Dashboard 渲染「节点 X」徽章（与模型徽章并列）；`None`（普通回复）不写
/// 该键——旧 jsonl 条目照常解析，读侧缺字段 = 无徽章。
pub fn append_chat_log_with_model_and_node(
    session_key: &str,
    role: &str,
    content: &str,
    model: Option<&str>,
    source_node: Option<&str>,
) {
    write_chat_entry(
        session_key,
        role,
        content,
        model,
        None,
        None,
        &[],
        &[],
        &[],
        None,
        source_node,
        false,
        None,
        None,
        None,
        None,
    );
}

/// Full append: optional model badge AND optional cron origin marker.
///
/// `cron_job_id` / `cron_job_name`: when `Some`, marks this entry as
/// originating from a scheduled (cron) task, so the Dashboard can label it
/// (🕒) and filter "只看定时任务" in the session browser. `None` (the common
/// case) omits the fields — old jsonl entries without them parse fine.
pub fn append_chat_log_full(
    session_key: &str,
    role: &str,
    content: &str,
    model: Option<&str>,
    cron_job_id: Option<&str>,
    cron_job_name: Option<&str>,
) {
    write_chat_entry(
        session_key,
        role,
        content,
        model,
        cron_job_id,
        cron_job_name,
        &[],
        &[],
        &[],
        None,
        None,
        false,
        None,
        None,
        None,
        None,
    );
}

/// （多模态） 带图片路径引用的追加变体（`append_chat_log_full` 的签名
/// 不动，媒体信息走此函数）。`images` 非空时写入 `"images": [路径...]`
/// 字段——只存**路径引用**，不落 base64 字节（与 SessionStore 的
/// `StoredMessage.image_refs` 同源同语义）；读侧缺字段 = 无图，旧条目解析
/// 不受影响。
#[allow(clippy::too_many_arguments)]
pub fn append_chat_log_full_with_images(
    session_key: &str,
    role: &str,
    content: &str,
    model: Option<&str>,
    cron_job_id: Option<&str>,
    cron_job_name: Option<&str>,
    images: &[String],
) {
    write_chat_entry(
        session_key,
        role,
        content,
        model,
        cron_job_id,
        cron_job_name,
        images,
        &[],
        &[],
        None,
        None,
        false,
        None,
        None,
        None,
        None,
    );
}

/// 压缩注记追加入口（2026-11-09 压缩提示徽标化）：system 行 +
/// `"note_kind": "compaction"` 展示形态标记——前端据此渲染折叠小徽标
/// （与工具调用卡同视觉族）而非整段蓝底气泡；历史重载与实时帧同一渲染
/// 分支。旧条目（无该键）由前端文案前缀兜底识别，落盘契约不迁移。
pub fn append_compaction_note(session_key: &str, content: &str) {
    write_chat_entry(
        session_key,
        "system",
        content,
        None,
        None,
        None,
        &[],
        &[],
        &[],
        None,
        None,
        false,
        None,
        None,
        Some("compaction"),
        None,
    );
}

/// 插话注入注记追加入口（2026-11-20 插话打断感修复；2026-11-21 二次改版
/// ——注记进 work 时间线）：system 行 + `"note_kind": "steer_inject"` 标记。
/// 注记的**渲染真相** = 同 turn assistant 行 work 键的注记轮
/// （WorkRecorder::record_steer_note——前端在时间线过程流里看插话落点）；
/// 本 jsonl 行是会话日志/审计面的持久真相（前端聊天视图隐藏渲染），文本
/// 自带插话内容摘要（如「⚡ 插话已注入本轮思考：<摘要>」）。实时帧由
/// claim_steer_messages 经同一 note_kind 发出（live 载体，前端并入
/// pendingWork）。
pub fn append_steer_inject_note(session_key: &str, content: &str) {
    write_chat_entry(
        session_key,
        "system",
        content,
        None,
        None,
        None,
        &[],
        &[],
        &[],
        None,
        None,
        false,
        None,
        None,
        Some("steer_inject"),
        None,
    );
}

/// 系统通告合并注入注记追加入口（2026-11-21 幻影通告根治）：system 行 +
/// `"note_kind": "bg_notice"` 标记。通告 busy 期间进 stash、轮边界合并注入
/// ——持久真相是本 system 注记行（全文可审计），**不是 user 行**（user 行
/// 即幻影通告：排队回执→软拒→物化假用户消息烧 token，本批根治的原始事故
/// 形态）。模型侧的注入载体 = claim_steer_messages 里 instance 历史 user
/// 消息（框注合并文本，不落 jsonl user 行）；实时徽标帧由同一调用点经
/// note_kind="bg_notice" 发出。
pub fn append_bg_notice_note(session_key: &str, content: &str) {
    write_chat_entry(
        session_key,
        "system",
        content,
        None,
        None,
        None,
        &[],
        &[],
        &[],
        None,
        None,
        false,
        None,
        None,
        Some("bg_notice"),
        None,
    );
}

/// message 工具中途回复注记追加入口（2026-12-07 中途回复接线批）：system
/// 行 + `"note_kind": "mid_reply"` 标记。注记的**渲染真相** = 同 turn
/// assistant 行 work 键的独立回复轮（WorkRecorder::record_mid_reply——
/// 前端在时间线过程流里看中途回复段）；本 jsonl 行是会话日志/审计面的
/// 持久真相（前端聊天视图整行隐藏渲染），内容 = 工具原始 content 全文。
/// 实时帧由接线点经同一 note_kind 发出（live 载体，前端并入 pendingWork
/// 与隐藏行锚，照 steer_inject 双载体纪律）。仅面向人的会话调用——机器
/// 会话（内部通道 + rpc）整个接线点跳过（B 端集群链路已有 request_logger
/// 全量转录，本行是重复）。行不被任何终局扫除逻辑清掉（bg_notice 同款
/// 「不被扫除」语义）——持久行，重载一致。
pub fn append_mid_reply_note(session_key: &str, content: &str) {
    write_chat_entry(
        session_key,
        "system",
        content,
        None,
        None,
        None,
        &[],
        &[],
        &[],
        None,
        None,
        false,
        None,
        None,
        Some("mid_reply"),
        None,
    );
}

/// 回退/重做注记追加入口（2026-12-31 回退注记持久面批）：system 行 +
/// `"note_kind": "rewind"` 标记。rewind/redo 机体在截断/回填提交成功后
/// 落盘——toast 一闪即逝的持久对位面（用户裁决方案 A）：撤掉/恢复多少
/// 消息、文件回滚写删明细、失败项、强制标志，随历史重载/回退后
/// resyncFromLog/撤销回退后 resyncFromLog 三路自然到场，刷新一致。追加
/// 恒发生在该函数内重写完成之后（不再有后续整文件重写，无「写了被吞」
/// 面）；redo 机体按 [`row_is_rewind_note`] 过滤口径比对与回写——撤销
/// 回退时本行随回退区间一并消失，且不触发 redo 陈旧性守卫（它不是新
/// 对话消息）。
pub fn append_rewind_note(session_key: &str, content: &str) {
    write_chat_entry(
        session_key,
        "system",
        content,
        None,
        None,
        None,
        &[],
        &[],
        &[],
        None,
        None,
        false,
        None,
        None,
        Some("rewind"),
        None,
    );
}

/// 该 jsonl 行是否为回退注记行（`note_kind=rewind`）。redo 机体守卫/回写
/// 的过滤口径单点（读侧宽容：缺键/非串 = false）。
pub fn row_is_rewind_note(entry: &serde_json::Value) -> bool {
    entry.get("note_kind").and_then(|v| v.as_str()) == Some("rewind")
}

/// Write core shared by all append variants (single source of truth for the
/// jsonl entry shape). `images` non-empty → extra `"images"` array field.
/// `file_changes` non-empty → extra `"file_changes"` array field.
/// `deliverables` non-empty → extra `"deliverables"` array field.
/// `checkpoint_turn` Some → extra `"checkpoint_turn"` numeric field.
/// `steer` true → extra `"steer": true` field (BUG-20261025-19 轮边界标记).
/// `work` Some → extra `"work"` object field（2026-10-30 Work 时间线，turn
/// 中间过程交错随行；直答/旧条目缺字段读侧宽容）.
/// `note_kind` Some → extra `"note_kind"` 字段（2026-11-09 压缩注记徽标化
/// ——前端据此渲染小徽标而非整段气泡，缺省不写键=旧条目照常解析）.
/// `system_notice` Some → extra `"system_notice"` 字段（2026-11-16 系统通知
/// 标记——前端据此把 role=user 的系统注入行渲染成通知条而非用户气泡，
/// 缺省不写键=旧条目照常解析）.
/// `channel` Some → extra `"channel"` 字段（2026-11-24 批 C ⑥真人来源通道
/// 标记——admission 真人 user 行落盘点写入，缺省不写键=未知通道）.
#[allow(clippy::too_many_arguments)]
fn write_chat_entry(
    session_key: &str,
    role: &str,
    content: &str,
    model: Option<&str>,
    cron_job_id: Option<&str>,
    cron_job_name: Option<&str>,
    images: &[String],
    file_changes: &[FileChange],
    deliverables: &[PresentedFile],
    checkpoint_turn: Option<usize>,
    source_node: Option<&str>,
    steer: bool,
    work: Option<&WorkTimeline>,
    channel: Option<&str>,
    note_kind: Option<&str>,
    system_notice: Option<&str>,
) {
    let path = log_path(session_key);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut file = match OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!("[chat_log] Failed to open {}: {}", path.display(), e);
            // 写入失败面可观测——进降级登记表，gateway 泵到 SSE/健康面。
            nemesis_utils::degraded::report(
                "chat_log",
                format!("open failed: {} ({e})", path.display()),
            );
            return;
        }
    };
    // BUG-20261222-012：-009 的逐条 repair_torn_tail（尾无 `\n` 即补写）在
    // 多写者热路径是撕裂源——「安静好尾」与「他线程 write_all 半途的尾」在
    // append 时刻不可区分，补出的 `\n` 把别人的行劈成两条；r100 实测 1600
    // 行出 1610（竞态 10 连中）。逐条读-判-写破坏 R100 单次 write_all 原子
    // 性，撤；崩溃残留尾行由读侧逐行隔离兜底（粘行只损失粘住的那条，
    // torn_tail_tests 新契约钉）。
    let mut entry = serde_json::json!({
        "role": role,
        "content": content,
        "timestamp": Local::now().to_rfc3339(),
    });
    if let Some(m) = model {
        entry["model"] = serde_json::Value::String(m.to_string());
    }
    if let Some(id) = cron_job_id {
        entry["cron_job_id"] = serde_json::Value::String(id.to_string());
    }
    if let Some(name) = cron_job_name {
        entry["cron_job_name"] = serde_json::Value::String(name.to_string());
    }
    if let Some(node) = source_node {
        entry["source_node"] = serde_json::Value::String(node.to_string());
    }
    if !images.is_empty() {
        entry["images"] = serde_json::Value::Array(
            images
                .iter()
                .map(|p| serde_json::Value::String(p.clone()))
                .collect(),
        );
    }
    // 本 turn 声明式文件工具变更（`[{path, kind}]`）。缺字段 = 旧条目
    // /无变更，读侧解析不受影响（与 model/cron/images 同一宽容读法）。
    if !file_changes.is_empty() {
        entry["file_changes"] = serde_json::to_value(file_changes).unwrap_or(Value::Null);
    }
    // 本 turn 交付物（`[{path, title, note}]`）。缺字段 = 旧条目/无交付
    // 物，读侧解析不受影响（同一宽容读法）。
    if !deliverables.is_empty() {
        entry["deliverables"] = serde_json::to_value(deliverables).unwrap_or(Value::Null);
    }
    // 本行所属 turn 的 checkpoint 序号（消息级回退的行→turn 定位锚）。
    // 缺字段 = 无 store 时代的行，回退只截断对话不回滚文件。
    if let Some(t) = checkpoint_turn {
        entry["checkpoint_turn"] = serde_json::Value::from(t);
    }
    // BUG-20261025-19：steer 注入标记（轮边界判定据此跳过本行；缺字段 =
    // 旧行/普通行，一律按轮边界处理）。
    if steer {
        entry["steer"] = serde_json::Value::Bool(true);
    }
    // Work 时间线（2026-10-30 ChatPanel 长任务时间线改造）：本 turn 中间
    // 过程交错时间线（work_timeline::WorkTimeline serde 形态）。缺字段 =
    // 直答/旧条目，读侧宽容（与 file_changes 同纪律）。
    if let Some(w) = work {
        entry["work"] = serde_json::to_value(w).unwrap_or(Value::Null);
    }
    // 压缩注记徽标（2026-11-09）：system 行的展示形态标记——前端据此渲染
    // 折叠小徽标而非整段蓝底气泡。缺字段 = 旧行，前端走文案前缀兜底识别。
    if let Some(kind) = note_kind {
        entry["note_kind"] = serde_json::Value::String(kind.to_string());
    }
    // 系统通知标记（2026-11-16）：role=user 的系统注入行（后台任务完成
    // 唤醒/审批裁决回灌/Turn WAL 续轮/cron tick）——前端据此渲染成系统
    // 通知条而非用户气泡。缺字段 = 真人消息/旧条目，前端用户气泡逐字节
    // 旧行为（与 model/cron/note_kind 同一宽容读契约）。
    if let Some(kind) = system_notice {
        entry["system_notice"] = serde_json::Value::String(kind.to_string());
    }
    // 批 C ⑥（2026-11-24 用户行为学习采集增强）：真人来源通道标记——
    // admission 真人 user 行落盘点写入；缺键 = 未知通道/assistant 行/旧条目，
    // 读侧宽容（与 model/cron 同一宽容读契约）。
    if let Some(ch) = channel {
        entry["channel"] = serde_json::Value::String(ch.to_string());
    }
    // R100（BUG-20261025-25）：整行（含换行）先序列化成 String 再**单次**
    // write_all。此前 `writeln!(file, "{}", entry)` 对 Value 走 Display 的
    // 逐片段写（append 模式每片段独立定位 EOF），同会话并发写（spawned
    // 续行 final vs 主循环下一条 user 行）可把别人的行插进本行 JSON 片段
    // 中间 → 行撕裂。单次 write 的追加定位是原子的（POSIX O_APPEND /
    // Windows FILE_APPEND_DATA），行间只可能整体排序、不可能半行插入。
    // 静态加密：信封包在整行外侧（下方 ledger/FTS 吃明文 entry——
    // 账本与 FTS 索引面是 v1 明文范围的计划明文边界）；闸关/DEK 缺席 =
    // 明文原样（storage_enc 降级纪律，不 fail-closed）。
    let mut line =
        nemesis_utils::storage_enc::encrypt_line(STORAGE_ENC_COMPONENT, &entry.to_string());
    line.push('\n');
    // FTS 索引原子性：取增量插入互斥句柄并**持锁跨「文件写入 + 索引插行」**
    // ——reindex 的 mtime 采样在索引锁外、全量重读在锁内，不持锁的 append
    // 落进该缝隙时 reindex 已按文件行号索引到本行，随后的增量插入仍按
    // MAX(seq)+1 再插一行同内容（seq 指向不存在的行号），且 racing reindex
    // 已登记新 mtime、后续 reindex 恒跳过该文件 → 幻影重复行跨查询存活。
    // 锁毒化（None）= 回落无锁 best-effort（旧行为），下次全量 reindex 自愈。
    #[cfg(feature = "history-search")]
    let mut fts_guard = crate::history_search::append_guard();
    if let Err(e) = file.write_all(line.as_bytes()) {
        tracing::warn!("[chat_log] Failed to write to {}: {}", path.display(), e);
        // 写入失败面可观测（磁盘满/句柄失效等）。
        nemesis_utils::degraded::report(
            "chat_log",
            format!("write failed: {} ({e})", path.display()),
        );
        return;
    }
    // （扩展计划 D5） append 记账——旁路事件账本，sha-only（chat_log
    // 本体是正文真相源，账本职责是完整性证据）。best-effort，失败不阻断。
    crate::event_ledger::ledger_record(
        session_key,
        crate::event_ledger::LedgerOp::Append,
        "chat_log",
        vec![crate::event_ledger::LedgerRow::from_chat_row(&entry, false)],
    );
    // (sixth batch): lazy FTS index hook — best-effort, failures inside
    // are swallowed (the next full reindex repairs). Timestamp mirrors the
    // entry written above. history-search 关：整段不编译（FTS 索引随
    // rusqlite 进出，chat_log 本体照常写）。持锁走 guard 变体（同锁不可
    // 重入），毒化回落独立入口。
    #[cfg(feature = "history-search")]
    {
        let ts = entry
            .get("timestamp")
            .and_then(|t| t.as_str())
            .unwrap_or("");
        match fts_guard.as_mut() {
            Some(g) => g.index_append(session_key, role, content, ts),
            None => crate::history_search::index_append(session_key, role, content, ts),
        }
    }
}

/// Read chat log with pagination.
///
/// Returns `(page, total_count, has_more, oldest_index)`. `before_index` is the
/// exclusive upper bound — "give me items before this index". `None` means the
/// newest batch. Messages are returned in chronological order (oldest first).
///
/// 单遍实现（BUG 2026-09-22 历史加载秒卡）：一次文件读同时完成「数行
/// （total）」与「取窗口」——滑窗只保留 end 之前的最近 `limit` 行，不再
/// 全文件扫两遍（几十 MB 日志在慢盘 + Defender 实时扫描下旧实现秒级）。
/// `total`/`oldest_index` 保持 raw 行号坐标（分页契约：E3 rewind 的
/// message_index 锚 + 前端行编号链的基准），与旧两遍实现逐字段一致。
/// 全量读者形态（fork/rewind/export/share/CLI 传 `usize::MAX`）解析行直接
/// 滑入窗口（`Option` 占位保持 raw 行号对齐——不可解析行也占一位），无
/// 驱逐、内存与旧实现持平；小窗口形态存 raw 行、EOF 后只解析窗口。
pub fn read_chat_log(
    session_key: &str,
    limit: usize,
    before_index: Option<usize>,
) -> (Vec<Value>, usize, bool, usize) {
    read_chat_log_inner(session_key, limit, before_index, None)
}

/// role 过滤变体（2027-01-02 历史重发浮层）：只数/只收 `role_filter` 匹配
/// 的记录行。⚠️ 过滤形态的 `total`/`oldest_index` 是**过滤后序**坐标（与
/// raw 行号坐标不同源）——只可供「同一过滤器下自洽递推」的分页游标使用，
/// 严禁与 FTS `seq` / rewind `message_index` 等 raw 坐标混算。坏行（无
/// role）与 boundary 行天然不在过滤结果内。低频浏览面（重发浮层），过滤
/// 形态全量逐行 parse 换取游标语义集中在存储层。
pub fn read_chat_log_filtered(
    session_key: &str,
    limit: usize,
    before_index: Option<usize>,
    role_filter: &str,
) -> (Vec<Value>, usize, bool, usize) {
    read_chat_log_inner(session_key, limit, before_index, Some(role_filter))
}

fn read_chat_log_inner(
    session_key: &str,
    limit: usize,
    before_index: Option<usize>,
    role_filter: Option<&str>,
) -> (Vec<Value>, usize, bool, usize) {
    // lenient 双读（拍板 4；读侧零副作用不触发定形）：typed 会话先查树内
    // 固定名，miss 回落全局平面旧位。
    let Some(path) = first_existing_file(&record_read_candidates(
        session_key,
        home_files::CHAT_LOG,
        &flat_log_path(session_key),
    )) else {
        return (Vec::new(), 0, false, 0);
    };
    // BUG-20261222-009：读侧逐行隔离（006 家族同款 decode_jsonl_lines）。
    // 旧 BufReader::lines() 在非法 UTF-8 行（撕裂尾行）返 Err 即中断——
    // 其后全部记录从视图消失（写侧 repair 已保全的后续行同样被截断丢）。
    // 逐行隔离：坏行只损失自身（仍占 raw 行号坐标），后续记录照常加载。
    // std::fs::read 对目录 Err（Linux EISDIR；2026-09-01 首跑实录旧形态
    // 对目录 fd 无限自旋）走同臂——原 is_file 语义由 read 失败臂等价承接。
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(_) => return (Vec::new(), 0, false, 0),
    };
    let (raw_lines, invalid_lines) = nemesis_utils::file::decode_jsonl_lines(&bytes);
    // BUG-20261222-012：坏行（撕裂残留/粘行）只损失自身（-009 隔离），
    // 但丢行不允许无痕（boundary 写侧同纪律）——降级登记表泵健康面。
    if invalid_lines > 0 {
        nemesis_utils::degraded::report(
            "chat_log",
            format!(
                "read {}: {invalid_lines} invalid line(s) skipped",
                path.display()
            ),
        );
    }

    let whole_log = limit >= 100_000;
    let mut total = 0usize;
    let mut raw_window: std::collections::VecDeque<String> = Default::default();
    let mut parsed_window: std::collections::VecDeque<Option<Value>> = Default::default();
    for raw in raw_lines {
        // role 过滤形态（read_chat_log_filtered）：每行解析提 role，不匹配
        // （含坏行/boundary）不计总数不进窗——过滤后序坐标，见变体函数注。
        // 恒走解析窗口（浏览浮层 limit ≤ MAX_PAGE，内存可忽略）。
        if let Some(rf) = role_filter {
            let line = nemesis_utils::storage_enc::decrypt_line(&raw);
            let parsed = serde_json::from_str::<Value>(line.as_ref()).ok();
            let matched = parsed
                .as_ref()
                .and_then(|v| v.get("role"))
                .and_then(Value::as_str)
                == Some(rf);
            if !matched {
                continue;
            }
            total += 1;
            let i = total - 1;
            if let Some(bi) = before_index
                && i >= bi
            {
                continue; // bi 之后的行只计数不进窗（bi = 排他上界，过滤序）
            }
            parsed_window.push_back(parsed);
            if parsed_window.len() > limit {
                parsed_window.pop_front();
            }
            continue;
        }
        total += 1;
        // 静态加密：信封行先解密再进窗/解析（明文行零拷贝放行，
        // 新旧行平滑共存）；total 保持 raw 行号坐标（解密不改行数——
        // rewind message_index 锚与前端行编号链的契约不受影响）。
        let line = nemesis_utils::storage_enc::decrypt_line(&raw);
        let i = total - 1;
        if let Some(bi) = before_index
            && i >= bi
        {
            continue; // bi 之后的行只计数不进窗（bi = 排他上界）
        }
        if whole_log {
            let v = serde_json::from_str::<Value>(&line)
                .ok()
                .filter(|v| v.get("role").and_then(Value::as_str) != Some("boundary"));
            parsed_window.push_back(v);
            if parsed_window.len() > limit {
                parsed_window.pop_front();
            }
        } else {
            raw_window.push_back(line.into_owned());
            if raw_window.len() > limit {
                raw_window.pop_front();
            }
        }
    }

    let end = before_index.map_or(total, |bi| bi.min(total));
    let start = end.saturating_sub(limit);
    let page: Vec<Value> = if whole_log || role_filter.is_some() {
        parsed_window.into_iter().flatten().collect()
    } else {
        raw_window
            .iter()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            // ROUND-5 FIX: boundary events moved to a sidecar file (see
            // `boundary_path`), so the message jsonl can no longer contain them.
            // The filter stays as a one-line guard for dev machines that ran a
            // batch-3 build with interleaved boundaries — cheap and harmless.
            .filter(|v| v.get("role").and_then(|r| r.as_str()) != Some("boundary"))
            .collect()
    };

    (page, total, start > 0, start)
}

/// Async wrapper of [`read_chat_log`]（BUG 2026-09-22 历史加载秒卡的
/// worker 占用半边）：读日志是纯同步阻塞 IO，wire 历史路径（WSAPI
/// `chat.history`）跑在 tokio worker 上——大日志的秒级读会占住 worker、
/// 拖慢同进程全部异步任务。`spawn_blocking` 移出（crate 内既有模式，
/// 见 loop_tools.rs / loop.rs）。
pub async fn read_chat_log_async(
    session_key: &str,
    limit: usize,
    before_index: Option<usize>,
) -> (Vec<Value>, usize, bool, usize) {
    let key = session_key.to_string();
    tokio::task::spawn_blocking(move || read_chat_log(&key, limit, before_index))
        .await
        .unwrap_or_else(|e| {
            tracing::warn!("[chat_log] read_chat_log blocking task join failed: {e}");
            (Vec::new(), 0, false, 0)
        })
}

/// Read ONLY the boundary (audit) events of a session — replay/audit tooling
/// reads through here. Round-5 fix: these live in the sidecar file
/// (`logs/boundary/<safe_key>.jsonl`), not the message jsonl.
pub fn read_boundary_events(session_key: &str) -> Vec<Value> {
    // lenient 双读（拍板 4；读侧零副作用）：树内固定名 → 全局平面旧位。
    let Some(path) = first_existing_file(&record_read_candidates(
        session_key,
        home_files::BOUNDARY,
        &flat_boundary_path(session_key),
    )) else {
        return Vec::new();
    };
    // BUG-20261222-009：读侧逐行隔离——旧 lines().map_while(ok) 在非法
    // UTF-8 撕裂行处断流，其后事件从审计/重放视图消失（009 同族读侧）。
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(_) => return Vec::new(),
    };
    nemesis_utils::file::decode_jsonl_lines(&bytes)
        .0
        .iter()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

/// Resolve the JSONL file path for a session key.
/// `pub(crate)`：[`crate::chat_trash`] 的回收站 move/restore 按同键寻址
/// 同一三件套（路径真相源仍是本模块）。
///
/// v3 批次 1：**写侧分派 + 定形内联**——首次落盘前把会话钉进 v3 树
/// （[`ensure_record_shaping`]；定形内联在 log_path 是计划认可的选项 b，
/// 先于首行落盘，同会话历史永不分裂）；typed 会话 →
/// `agents/{类型}/{id}/home/chat_log.jsonl`（树内固定名），存量/不分配档
/// → 全局平面旧位（`{safe}.jsonl`，字节零迁移）。
pub(crate) fn log_path(session_key: &str) -> PathBuf {
    match ensure_record_shaping(session_key) {
        RecordRoot::SessionHome(home) => home.join(home_files::CHAT_LOG),
        RecordRoot::GlobalFlat => flat_log_path(session_key),
    }
}

/// Does this session have a chat_log jsonl on disk? (2026-08-25 fork 第三轮)
/// `session_fork::unique_key` consults this so a fork never APPENDS onto a
/// previous fork's surviving jsonl after its store json aged out of the
/// 7-day TTL (append would duplicate the whole prefix).
/// 读侧谓词（零副作用，不触发定形）：lenient 双读（拍板 4）。
pub fn chat_log_exists(session_key: &str) -> bool {
    first_existing_file(&record_read_candidates(
        session_key,
        home_files::CHAT_LOG,
        &flat_log_path(session_key),
    ))
    .is_some()
}

/// Does this session have a boundary sidecar on disk? 读侧谓词（零副作用，
/// 不触发定形，同 [`chat_log_exists`]）：回收站软删/恢复冲突判定、purge
/// 重生判定等**读位**消费——写侧 [`boundary_path`] 自批次 1 起带定形副
/// 作用，读位误用会给 fresh 会话造锚（spurious conflict 病根）。
pub(crate) fn boundary_exists(session_key: &str) -> bool {
    first_existing_file(&record_read_candidates(
        session_key,
        home_files::BOUNDARY,
        &flat_boundary_path(session_key),
    ))
    .is_some()
}

/// Does this session key have any materialized presence on disk — jsonl OR
/// meta sidecar? Single-source occupation predicate for CREATE paths
/// (`session_fork::unique_key` / `sessions.import` 预检)：meta 写入是
/// upsert（已写字段保留），复用只残留 meta 的键会继承陈旧字段——含
/// `allow_all=true`（安全装配 hydrate 后审批卡静默全自动放行）与
/// `branch_summary`（新会话首轮 build_messages 注入）。meta-only 状态的
/// Producer：trash 半途失败（jsonl 先移、meta rename 重试耗尽）/ 硬删
/// 单文件重试耗尽（warn-only）/ 删除链中途崩溃。占用语义与
/// `chat_trash::trash_restore_in` 的冲突判定对齐（jsonl ∥ meta）；
/// boundary 是审计 sidecar 不计（clear 截断保留文件，restore 同款排除）。
/// （BUG-20261106-038）
pub fn session_occupied(session_key: &str) -> bool {
    chat_log_exists(session_key) || meta_path(session_key).exists()
}

// --- v3 记录面根分派（2026-11-28 计划批次 0：分派骨架，零行为变化） ---

/// 记录面根（两维分派结果，P2 单点）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordRoot {
    /// 全局平面旧位置（存量会话 / 不分配档 / home 锚缺席——lenient 回落）。
    GlobalFlat,
    /// v3 会话目录 `<workspace>/agents/{类型}/{id}/home/`。
    SessionHome(PathBuf),
}

impl RecordRoot {
    /// 根目录：GlobalFlat = `logs/session_logs/`（现有平面位）；SessionHome
    /// = 会话 home（树内布局由消费方决定，批次 1 接线）。
    pub fn dir(&self) -> PathBuf {
        match self {
            RecordRoot::GlobalFlat => singleton().sessions_log_dir(),
            RecordRoot::SessionHome(p) => p.clone(),
        }
    }

    /// lenient 双读候选（拍板 4 永久机制）：home 在场时 `[home, 全局平面]`
    /// （读侧按序取首个存在者，两查永不省略）；GlobalFlat = `[全局平面]`。
    pub fn read_candidates(&self) -> Vec<PathBuf> {
        match self {
            RecordRoot::GlobalFlat => vec![self.dir()],
            RecordRoot::SessionHome(p) => vec![p.clone(), singleton().sessions_log_dir()],
        }
    }
}

/// meta mtime 失效缓存（对齐 config reload 先例）：`(mtime, len)` 双键
/// 命中即复用；写路径落盘后 mtime/len 变化天然失效。容量满清全表（分派
/// 热路径滚动窗口语义，无需 LRU）。
const META_CACHE_CAP: usize = 4096;

struct CachedSessionMeta {
    mtime: std::time::SystemTime,
    len: u64,
    meta: Option<SessionMeta>,
}

fn meta_cache() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, CachedSessionMeta>>
{
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, CachedSessionMeta>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 带缓存的 meta 读（分派热路径专用；语义 = [`read_session_meta_full`]）。
fn read_session_meta_full_cached(session_key: &str) -> Option<SessionMeta> {
    let path = meta_path(session_key);
    let Ok(st) = std::fs::metadata(&path) else {
        // 文件缺席：摘陈旧条目（文件刚被删的窗口）。
        meta_cache()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&path);
        return None;
    };
    let mtime = match st.modified() {
        Ok(m) => m,
        // mtime 不可得（平台边缘）：直读不缓存。
        Err(_) => return read_session_meta_full(session_key),
    };
    let len = st.len();
    {
        let map = meta_cache().lock().unwrap_or_else(|p| p.into_inner());
        if let Some(c) = map.get(&path)
            && c.mtime == mtime
            && c.len == len
        {
            return c.meta.clone();
        }
    }
    let meta = read_session_meta_full(session_key);
    let mut map = meta_cache().lock().unwrap_or_else(|p| p.into_inner());
    if map.len() >= META_CACHE_CAP {
        map.clear();
    }
    map.insert(
        path,
        CachedSessionMeta {
            mtime,
            len,
            meta: meta.clone(),
        },
    );
    meta
}

/// 解析器 workspace 身份（供 store 面树臂界内对账）：resolve_session_record_root
/// 派 home 的 workspace 根。生产恒 = `<ws>`；测试进程 = 共享 singleton 树
/// （`<temp>/nb-agent-test-home-<pid>/workspace`）——store 面拿它与自身
/// storage 推导根做**等值**比较，等值才启用树臂（见 session.rs
/// storage_derived_workspace 注释：前缀 starts_with 对账在「store=tempdir
/// 直挂系统 temp」形态下会把共享 singleton 树误判界内，s9 串台根因）。
pub(crate) fn resolver_workspace() -> PathBuf {
    singleton().workspace()
}

/// 记录面根分派（两维 = kind 维 × session 维；后续接族只加注册表规则）。
///
/// - **kind 维**：`nemesis_path::session_kind::session_kind` 前缀分类
///   （A5 归族表单一真相源）；不分配档（legacy / subagent / workflow-node /
///   eval 岛）恒 GlobalFlat；
/// - **session 维**：meta 路由锚（`home_agent_id` + `home_type`）——meta 是
///   真相源；`home_type` 缺席 = 存量绑定（扁平 `agents/{id}/home`，拍板 4
///   存量原地，记录面维持全局平面旧位置）；
/// - 任一锚缺席/非法 → GlobalFlat（lenient 回落）。
///
/// 批次 0 = 骨架：`home_type` 无写入方（写侧接线在批次 1/2），现网全键
/// 恒 GlobalFlat——**零行为变化**（本批验收线）。
pub fn resolve_session_record_root(session_key: &str) -> RecordRoot {
    let spec = nemesis_path::session_kind::session_kind(session_key);
    if !spec.assigned() {
        return RecordRoot::GlobalFlat;
    }
    let Some(meta) = read_session_meta_full_cached(session_key) else {
        return RecordRoot::GlobalFlat;
    };
    let Some(id) = meta
        .home_agent_id
        .as_deref()
        .filter(|id| !id.is_empty() && crate::session_home::is_controlled_home_id(id))
    else {
        return RecordRoot::GlobalFlat;
    };
    let Some(t) = meta
        .home_type
        .as_deref()
        .filter(|t| nemesis_path::session_kind::is_valid_type_segment(t))
    else {
        return RecordRoot::GlobalFlat;
    };
    RecordRoot::SessionHome(nemesis_path::resolve_typed_agent_home_in_workspace(
        &singleton().workspace(),
        Some(t),
        id,
    ))
}

// --- v3 记录面接线（2026-11-28 计划批次 1：树内固定名 + 定形 + 双读） ---

/// v3 树内固定文件名模板（评估文档「会话目录内模板（终版，全族同款）」
/// 单一真相源）。树内**不**用 sanitize 键名——home 目录本身已按会话隔离
/// （`agents/{类型}/{uuid}/home/`），树内一律固定名；全局平面位（存量）
/// 继续用 sanitize 键名，两套命名永不混用。
pub(crate) mod home_files {
    /// 聊天记录正文。单一真相源 = nemesis-path（v3 批次 6：锚驱动树枚举
    /// 跨 crate 消费同一常量，编译期同值有保证）。
    pub const CHAT_LOG: &str = nemesis_path::TYPED_HOME_CHAT_LOG;
    /// 暂停期排队 sidecar（`.pending` 追加式；树内同款后缀语义）。
    pub const PENDING: &str = "chat_log.jsonl.pending";
    /// busy 指令队列 sidecar（A3 镜像式）。
    pub const IQUEUE: &str = "chat_log.jsonl.iqueue";
    /// 通告 stash sidecar（A3 镜像式）。
    pub const NOTICES: &str = "chat_log.jsonl.notices";
    /// 边界事件 sidecar。
    pub const BOUNDARY: &str = "boundary.jsonl";
    /// 大对象库目录（无去重，各自存——P2=A）。
    pub const BOUNDARY_OBJECTS: &str = "boundary_objects";
    /// 失败重放账本。
    pub const REPLAY: &str = "replay.jsonl";
    /// 事件账本（hash 链）。
    pub const LEDGER: &str = "ledger.jsonl";
    /// WIP 侧车。
    pub const WIP: &str = "wip.jsonl";
    /// 信号捕获目录。
    pub const CAPTURE: &str = "capture";
    /// 上下文恢复（运行态，SessionStore）。
    pub const SESSION_JSON: &str = "session.json";
    /// 计划模式产物目录（每会话一份——P4=B）。
    pub const PLANS: &str = "plans";
    /// 任务清单（一会话一份）。
    pub const TODO: &str = "todo.json";
    /// LLM 请求快照目录（批次 3 接线，本批仅定名）。
    pub const LLM: &str = "llm";

    /// fork 资产复制的排除集：home 树内的「会话自有记录」条目名（v3 批次 1，
    /// [`crate::session_home::fork_copy_session_home`] 消费）。fork 合并复制
    /// 只携带资产（uploads/images/plans/memory 等），记录集留在源会话——
    /// 整树复制会把源的全量 chat_log.jsonl 带进新 home，遮蔽 fork 切断行
    /// （读侧树内优先，first_existing_file 命中复制副本），切断点静默丢失；
    /// 同理 session.json 遮蔽新 store、ledger/boundary 伪造审计链起点。
    /// memory/ 刻意不在排除集——分叉会话记忆域「随 fork 整树复制」（2026-11-12
    /// 拍板：只在分叉时分叉，域目录数据随树带走）。
    pub(crate) const RECORD_ENTRY_NAMES: &[&str] = &[
        CHAT_LOG,
        PENDING,
        IQUEUE,
        NOTICES,
        BOUNDARY,
        BOUNDARY_OBJECTS,
        REPLAY,
        LEDGER,
        WIP,
        CAPTURE,
        SESSION_JSON,
        TODO,
        LLM,
    ];

    /// 条目名是否属于 fork 排除集（OsStr 直比，目录项遍历用）。
    pub(crate) fn is_record_entry_name(name: &std::ffi::OsStr) -> bool {
        let s = name.to_string_lossy();
        RECORD_ENTRY_NAMES.contains(&s.as_ref())
    }
}

// --- 全局平面旧位置（存量公式；拍板 4 原地永迁） ---

/// 全局平面聊天记录路径（存量公式，与 [`log_path`] 的 GlobalFlat 臂同源）。
/// pub(crate)（BUG-20261219-027）：chat_trash 整树臂只读消费——纯公式零
/// 副作用，读位不得走 [`log_path`]（定形内联）。
pub(crate) fn flat_log_path(session_key: &str) -> PathBuf {
    let safe_key = nemesis_utils::sanitize::sanitize_path_segment(session_key);
    singleton()
        .sessions_log_dir()
        .join(format!("{}.jsonl", safe_key))
}

/// 全局平面 pending sidecar（chat_trash 注入面生产同源消费）。
pub(crate) fn flat_pending_path(session_key: &str) -> PathBuf {
    let safe_key = nemesis_utils::sanitize::sanitize_path_segment(session_key);
    singleton()
        .sessions_log_dir()
        .join(format!("{}.pending", safe_key))
}

/// 全局平面 busy 指令队列 sidecar。pub(crate)（BUG-20261219-030）：删除
/// 级联按纯公式位作废 A3 两族，零定形副作用。
pub(crate) fn flat_iqueue_path(session_key: &str) -> PathBuf {
    let safe_key = nemesis_utils::sanitize::sanitize_path_segment(session_key);
    singleton()
        .sessions_log_dir()
        .join(format!("{}.iqueue", safe_key))
}

/// 全局平面通告 stash sidecar。pub(crate)（BUG-20261219-030）：同上。
pub(crate) fn flat_notices_path(session_key: &str) -> PathBuf {
    let safe_key = nemesis_utils::sanitize::sanitize_path_segment(session_key);
    singleton()
        .sessions_log_dir()
        .join(format!("{}.notices", safe_key))
}

/// 追加后缀派生（A3 镜像 tmp / take 临时名 / 删除级联的公式单一真相源）。
///
/// **追加而非替换扩展**：三族侧车（pending/iqueue/notices）同会话并存，
/// [`Path::with_extension`] 会把 `.iqueue` 换掉造成跨族撞名；sanitize 白名单
/// 保留点号（`a.b` 形态直通），替换扩展还会截错名。
pub(crate) fn with_appended_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// 作废 A3 两族（busy 指令队列 + 通告 stash）在给定镜像位的全部盘上形态
/// （BUG-20261219-030）：镜像本体 + `.taking` 崩溃残留 + `.mirror.tmp` 残留。
///
/// 旧口径「删除级联不认领、交 sweeper『会话已删 = 作废』臂收敛」的漏洞：
/// sweeper 是 gateway 内 10s tick（headless `run` / 无 web 装配的实例根本没有
/// sweeper），窗口内同键重建的会话 hydrate 会把前任的排队/通告收走注入；
/// typed 会话的 A3 在树内随整树删除，只有全局平面档留下这条不对称。调用
/// 时点 = 会话删除的不可逆线**之后**（回滚不再可能）——提前作废会让一次
/// 失败回滚的删除白白丢掉在世会话的持有区。只删给定两位、不读锚不定形；
/// 返回删除失败的位及其错误（调用方按自身上下文 warn 留痕，不阻塞删除
/// 主流程；在世写入器可能重写镜像、或作废失败的残留，交 sweeper「会话已删
/// = 作废」臂兜底收敛）。
pub(crate) fn void_a3_at(iqueue: &Path, notices: &Path) -> Vec<(PathBuf, std::io::Error)> {
    let mut failed = Vec::new();
    for base in [iqueue, notices] {
        for path in [
            base.to_path_buf(),
            with_appended_suffix(base, ".taking"),
            with_appended_suffix(base, ".mirror.tmp"),
        ] {
            if let Err(e) = nemesis_utils::fsutil::remove_file_retry(&path) {
                failed.push((path, e));
            }
        }
    }
    failed
}

/// 全局平面边界事件 sidecar。pub(crate)（BUG-20261219-028）：chat_trash
/// 整树臂存量扁平绑定平面材料收集，纯公式零副作用。
pub(crate) fn flat_boundary_path(session_key: &str) -> PathBuf {
    let safe_key = nemesis_utils::sanitize::sanitize_path_segment(session_key);
    singleton()
        .boundary_events_dir()
        .join(format!("{}.jsonl", safe_key))
}

/// lenient 双读候选（拍板 4 永久机制；**只读路径用，不触发定形**——
/// 谓词/扫描面不得有分配副作用，写路径的定形在 [`ensure_record_shaping`]）。
/// typed 锚齐全 = `[home 树内固定名, 全局平面旧位]`；其余 =
/// `[全局平面旧位]`。读侧按序取首个存在者，两查永不省略。
pub(crate) fn record_read_candidates(
    session_key: &str,
    home_name: &str,
    flat_path: &Path,
) -> Vec<PathBuf> {
    match resolve_session_record_root(session_key) {
        RecordRoot::SessionHome(home) => vec![home.join(home_name), flat_path.to_path_buf()],
        RecordRoot::GlobalFlat => vec![flat_path.to_path_buf()],
    }
}

/// 双读候选取首个存在文件。
fn first_existing_file(candidates: &[PathBuf]) -> Option<PathBuf> {
    candidates.iter().find(|p| p.is_file()).cloned()
}

/// 存量判据（定形纪律真相源）：任一**全局平面记录资产**在场 = 存量会话，
/// 原地留全局、永不写类型段（写了 = 违反拍板 4 存量原地；meta 的
/// `home_type` 缺席同时是新①「存量标记」的判据来源——两判据同源成立）。
/// **meta 单独在场不算存量**（sessions.create 只写锚不写记录，不能误判）。
/// boundary 的 objects/ 是内容寻址附属（必有 boundary jsonl 在场）不单查；
/// capture 是 turn 内产物（必有 jsonl）不单查。
fn flat_record_presence_exists(session_key: &str) -> bool {
    let safe_key = nemesis_utils::sanitize::sanitize_path_segment(session_key);
    let logs_dir = singleton().sessions_log_dir();
    for name in [
        format!("{safe_key}.jsonl"),
        format!("{safe_key}.pending"),
        format!("{safe_key}.iqueue"),
        format!("{safe_key}.notices"),
    ] {
        if logs_dir.join(&name).is_file() {
            return true;
        }
    }
    let boundary_dir = singleton().boundary_events_dir();
    if boundary_dir.join(format!("{safe_key}.jsonl")).is_file()
        || boundary_dir
            .join(format!("{safe_key}.replay.jsonl"))
            .is_file()
    {
        return true;
    }
    // event_ledger 全局平面位：logs/event_ledger/{safe}.jsonl（与
    // event_ledger::ledger_path 同公式）。
    if let Some(logs_root) = logs_dir.parent() {
        if logs_root
            .join("event_ledger")
            .join(format!("{safe_key}.jsonl"))
            .is_file()
        {
            return true;
        }
        // wip 全局平面位：logs/wip/{safe}.jsonl（wip_journal 同公式）。
        if logs_root
            .join("wip")
            .join(format!("{safe_key}.jsonl"))
            .is_file()
        {
            return true;
        }
    }
    // todo 全局平面位：sessions/todo_{safe}.json（nemesis-path 单点同公式）。
    nemesis_path::session_todo_file_in_workspace(&singleton().workspace(), session_key).is_file()
}

/// 首次定形慢路径的进程级串行闸（[`ensure_record_shaping`] 双检锁的锁体；
/// 快路径零锁，仅「锚未建 + 分配档 + 无存量资产」的窗口内短暂持有）。
static SHAPING_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 定形（批次 1 核心写路径）：记录面首次物化时把会话钉进 v3 树。幂等、
/// 决策不可变（拍板 4 + 定形纪律）：
/// 1. 快路径：typed 锚（home_agent_id + home_type）齐全 → 直返，零副作用；
/// 2. 不分配档（legacy/subagent/workflow-node/eval 岛）→ GlobalFlat 永不进树；
/// 3. 任一全局平面记录资产在场 → 存量，原地留全局、**永不写类型段**；
/// 4. 新会话：按 kind 维（+ project 提升）定类型段 → 绑 home id → 写
///    `home_type` → 类型感知物化 home 目录 → 顺手摘除分配链早前可能留下的
///    空扁平壳（remove_dir 只删空目录，存量资产永不误伤）。
///
/// 任一步失败 = lenient 回落 GlobalFlat（warn 留痕，会话继续在平面位工作
/// ——不得绑架消息路径）。
///
/// 调用面 = 全部**写侧**路径函数（[`log_path`] / pending / iqueue / notices
/// / boundary）——定形内联在 log_path（计划认可的选项 b），先于首行落盘，
/// 同会话历史永不分裂。读侧走 [`record_read_candidates`]（零副作用）。
pub(crate) fn ensure_record_shaping(session_key: &str) -> RecordRoot {
    // 快路径零锁：typed 锚齐全直返（活会话常态，零争用）。
    if let RecordRoot::SessionHome(home) = resolve_session_record_root(session_key) {
        return RecordRoot::SessionHome(home);
    }
    let spec = nemesis_path::session_kind::session_kind(session_key);
    if !spec.assigned() {
        return RecordRoot::GlobalFlat;
    }
    if flat_record_presence_exists(session_key) {
        return RecordRoot::GlobalFlat;
    }
    // 首次定形慢路径进程级串行（r100 并发撕裂实证）：无锁并发首写各自
    // assign 会产出不同 uuid（后写锚覆盖前写），行按线程分流到两棵树——
    // 同一会话的历史从此分裂。锁内**重查**快路径：锁外败北的线程拿到
    // 赢家锚跟随，不再自铸。定形每会话一次，锁无热路径争用。
    let _shaping_gate = SHAPING_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let RecordRoot::SessionHome(home) = resolve_session_record_root(session_key) {
        return RecordRoot::SessionHome(home);
    }
    if flat_record_presence_exists(session_key) {
        return RecordRoot::GlobalFlat;
    }
    // placement 需要 meta.project_id（chat → project 提升）；meta 缺席时
    // 提升 ANSI 无从谈起（项目会话的 meta 由 sessions.create 先行写入），
    // 纯 kind 维类型段照常成立（IM/cluster 等不依赖 meta）。
    let project_id = read_session_meta_full_cached(session_key).and_then(|m| m.project_id);
    let Some(t) =
        nemesis_path::session_kind::placement_type_segment(session_key, project_id.as_deref())
    else {
        return RecordRoot::GlobalFlat;
    };
    let ws = singleton().workspace();
    // 绑 id（幂等；不物化目录）→ 写类型段 → 类型感知物化。三步分离的
    // 原因见 [`session_home::assign_session_home_id`] 注记（避免先落空
    // 扁平目录再落树内目录）。
    let id = match crate::session_home::assign_session_home_id(&ws, session_key) {
        Ok(id) => id,
        Err(e) => {
            tracing::warn!("[chat_log] 定形失败（id 绑定）：{session_key}: {e}");
            return RecordRoot::GlobalFlat;
        }
    };
    write_session_home_type(session_key, t);
    if let Err(e) = crate::session_home::assign_session_home(&ws, session_key) {
        tracing::warn!("[chat_log] 定形失败（目录物化）：{session_key}: {e}");
        return RecordRoot::GlobalFlat;
    }
    // 分配链早前（sessions.create / admission 惰性分配在定形之前跑）可能
    // 已物化过空扁平目录；typed 会话的记录面在树内，空壳摘除（remove_dir
    // 只删空目录——若壳内有任何内容则证明不是空壳，静默跳过不误伤）。
    // 扁平位显式 typed(None)（2026-11-30 实体 home 收口：实体函数已改指
    // agents/agent/ 段——这里要摘的是**会话**空壳，绝不能误删实体段）。
    let flat_home = nemesis_path::resolve_typed_agent_home_in_workspace(&ws, None, &id);
    if flat_home != nemesis_path::resolve_typed_agent_home_in_workspace(&ws, Some(t), &id) {
        let _ = std::fs::remove_dir(&flat_home);
        if let Some(shell) = flat_home.parent() {
            let _ = std::fs::remove_dir(shell);
        }
    }
    RecordRoot::SessionHome(nemesis_path::resolve_typed_agent_home_in_workspace(
        &ws,
        Some(t),
        &id,
    ))
}

/// 写入 meta 类型段（定形专用；upsert RMW 同 [`write_session_home_agent`]）。
/// 空串 = 摘除（fork 存量继承臂「源无类型段」用）。
pub fn write_session_home_type(session_key: &str, home_type: &str) {
    let t = home_type.trim();
    upsert_meta(session_key, |m| {
        m.home_type = if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        };
    });
}

/// 绑定锚一次写入（id + 类型段；fork 复制链用——两字段一个 RMW 原子落，
/// 避免「id 已写、类型未写」窗口里 jsonl 行被误派到 GlobalFlat）。
pub fn write_session_home_anchor(session_key: &str, home_agent_id: &str, home_type: Option<&str>) {
    upsert_meta(session_key, |m| {
        m.home_agent_id = Some(home_agent_id.to_string());
        m.home_type = home_type
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(|t| t.to_string());
    });
}

/// 遍历八类型根下的全部会话 home（读侧聚合扫描基座；`agents/{类型}/{id}/home/`）。
/// read_dir 顺序是平台实现细节——消费方各自排序去重（与平面扫描器同纪律）。
pub(crate) fn walk_session_homes(mut f: impl FnMut(&std::path::Path)) {
    let agents_root = nemesis_path::resolve_agents_root_in_workspace(&singleton().workspace());
    for seg in nemesis_path::session_kind::TYPE_SEGMENTS {
        let type_root = agents_root.join(seg);
        let Ok(entries) = fs::read_dir(&type_root) else {
            continue;
        };
        for entry in entries.flatten() {
            let home = entry.path().join(nemesis_path::HOME_SEGMENT);
            if home.is_dir() {
                f(&home);
            }
        }
    }
}

// —— 会话 todo 文件 v3 双根寻址（批次 1；nemesis-path 平面公式之上的
//    分派层——nemesis-path 不依赖本 crate，树内分派只能住这里）——

/// v3 批次 1：会话 todo 文件**写位分派**（todowrite 单一入口）。typed 会话
/// → `<home>/todo.json`（定形内联兜底，幂等）；存量/未定形 → 平面位
/// `sessions/todo_{safe}.json`（nemesis-path 公式，字节不变）。
pub fn session_todo_write_path(workspace: &std::path::Path, session_key: &str) -> PathBuf {
    if session_key.is_empty() {
        return nemesis_path::session_todo_file_in_workspace(workspace, session_key);
    }
    match ensure_record_shaping(session_key) {
        RecordRoot::SessionHome(home) => home.join(home_files::TODO),
        RecordRoot::GlobalFlat => {
            nemesis_path::session_todo_file_in_workspace(workspace, session_key)
        }
    }
}

/// v3 批次 1：会话 todo 文件**读/删候选**（lenient 双根，拍板 4；零定形）。
/// typed 锚齐全 → `[home/todo.json, 平面旧位]`；其余 → `[平面位]`。读侧
/// `first_existing` 语义、删除级联全遍历语义共用一份候选（todo 单文件，
/// 无族内派生位）。
pub fn session_todo_candidates(workspace: &std::path::Path, session_key: &str) -> Vec<PathBuf> {
    let flat = nemesis_path::session_todo_file_in_workspace(workspace, session_key);
    if session_key.is_empty() {
        return vec![flat];
    }
    match resolve_session_record_root(session_key) {
        RecordRoot::SessionHome(home) => vec![home.join(home_files::TODO), flat],
        RecordRoot::GlobalFlat => vec![flat],
    }
}

/// Write pre-read chat_log rows under `new_key`, VERBATIM (2026-08-25 fork
/// 第三轮). Each row is a complete jsonl `Value` — original timestamps,
/// model badges, cron markers, everything preserved byte-faithfully. This is
/// the fork's jsonl side: the fork dialog counts turns ON these rows, so the
/// copy must be exactly the rows the user picked, not a re-derived
/// projection. Returns the number of lines written.
/// 测试钩子登记表（BUG-20261030-205 回归锁）：登记的 key 下次进入
/// [`write_chat_log_rows_inner`]（即两个包装与
/// [`create_chat_log_exclusive`]）时模拟 open 失败（消费一次即摘除）。仅测试
/// 编译；key 定向而非全局开关——fork 测试并行跑，全局开关会串扰。
#[cfg(test)]
static TEST_FAIL_OPEN_KEYS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// 武装一次 fork 复制 open 失败注入（见 [`TEST_FAIL_OPEN_KEYS`]）。
#[cfg(test)]
pub(crate) fn arm_test_fail_open(key: &str) {
    TEST_FAIL_OPEN_KEYS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(key.to_string());
}

// —— 会话 jsonl 重写窗口登记表（BUG-20261031-231）——
//
// rewind/redo 的截断以「进闸时刻的快照」整文件重写本会话 jsonl——窗口内
// 经绕闸路径落盘的新行（busy 分支的 D-2 回绝留痕、snooze 到期唤醒行）会被
// 截断静默吞掉（不在 undo 条目里，redo 无法恢复）。登记表让**重写方**
// （rewind/redo 机体入口）宣告窗口、**绕闸追加方**在窗口内诚实跳过落盘，
// 消灭「写了就被吞」的静默丢失面。会话闸（under_history_gate）只覆盖 turn
// 生命周期与续行在途；busy 回绝与 web 侧 sweeper 天然在闸外，是本登记表
// 的两个消费方。
//
// 进程级注册表（键 = 会话键）：单 gateway 单进程内天然互斥可见；多实例
// --local 各自独立进程、无共享文件，跨进程无同步需求。

static REWRITE_INFLIGHT: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

fn rewrite_inflight_registry() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    REWRITE_INFLIGHT.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

/// 重写窗口 RAII 守卫：持有期间 [`history_rewrite_active`] 对该会话为真。
/// 构造即登记；drop 撤销（panic 展开也保证撤销，不留假窗口）。
pub struct HistoryRewriteGuard {
    key: String,
}

impl HistoryRewriteGuard {
    fn register(key: &str) -> Self {
        rewrite_inflight_registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.to_string());
        Self {
            key: key.to_string(),
        }
    }
}

impl Drop for HistoryRewriteGuard {
    fn drop(&mut self) {
        rewrite_inflight_registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.key);
    }
}

/// 登记一次会话 jsonl 重写窗口（rewind/redo 机体入口调用，守卫持至函数
/// 退出，覆盖全部早退路径）。
pub fn history_rewrite_begin(key: &str) -> HistoryRewriteGuard {
    HistoryRewriteGuard::register(key)
}

/// 该会话是否正处于 jsonl 重写窗口（绕闸追加方调用：真 = 跳过本次落盘，
/// 瞬态回执/标记保留等既有语义不变）。
pub fn history_rewrite_active(key: &str) -> bool {
    rewrite_inflight_registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(key)
}

/// 排他创建失败的分类（BUG-20261106-003）：AlreadyExists 与 IO 失败分开
/// ——import 据此回「会话已存在」诚实拒绝，fork 走 0 行回退臂。
#[derive(Debug)]
pub enum ChatLogCreateError {
    /// 目标已存在（check-then-create 竞态窗口的诚实败北——窗口内第二写方
    /// 不再以追加模式把两份内容拼进同一会话）。
    AlreadyExists,
    /// IO 失败（磁盘满/权限/瞬时句柄占用）。
    Io(String),
}

/// 「从批次创建会话 jsonl」原语（fork 复制 / import 重建）。
///
/// BUG-20261106-003：open 改排他 `create_new`——两个生产调用方（fork 的
/// unique_key、import 的 exists 预检）语义上都是「目标必须不存在」，此前
/// `create(true).append(true)` 使检查与落盘之间窗口内的并发第二写方把
/// 第二份内容**追加**进同一会话（双份拼接静默）。排他创建把契约下沉到
/// 原语层：窗口内败北方拿到 AlreadyExists（import 回诚实拒绝；fork 按 0
/// 行走既有原子回退臂）。追加写走 [`write_chat_entry`]，与此原语分工。
fn write_chat_log_rows_inner(new_key: &str, rows: &[Value]) -> Result<usize, ChatLogCreateError> {
    if rows.is_empty() {
        return Ok(0);
    }
    let target = log_path(new_key);
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    // 测试钩子（BUG-20261030-205 回归锁）：定向模拟 open 失败（消费一次
    // 即摘除）。key 定向而非全局开关——fork 测试并行跑，全局开关会串扰
    // 其他用例的正常写入。BUG-20261106-003 后失败形态 = Err(Io)（排他
    // 语义下 open 失败与新键成功不可再混同于「Ok(0)」）。
    #[cfg(test)]
    {
        let mut armed = TEST_FAIL_OPEN_KEYS
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(pos) = armed.iter().position(|k| k == new_key) {
            armed.swap_remove(pos);
            tracing::warn!(
                "[chat_log] (test hook) simulated fork copy open failure: {}",
                target.display()
            );
            return Err(ChatLogCreateError::Io("simulated open failure".to_string()));
        }
    }
    let mut written = 0usize;
    let mut written_rows: Vec<&Value> = Vec::new();
    // BUG-20261030-205：fork 复制的落盘失败不再无痕——open/write 失败与
    // write_chat_entry 同款 warn + M2 降级登记（健康面可见）；fork 侧据
    // 返回值诚实 Err 并原子回退（session_fork::fork_session_opts）。
    let mut f = match OpenOptions::new()
        .create_new(true)
        .append(true)
        .open(&target)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(ChatLogCreateError::AlreadyExists);
        }
        Err(e) => {
            tracing::warn!(
                "[chat_log] fork copy open failed {}: {}",
                target.display(),
                e
            );
            nemesis_utils::degraded::report(
                "chat_log",
                format!("fork copy open failed: {} ({e})", target.display()),
            );
            return Err(ChatLogCreateError::Io(format!(
                "fork copy open failed: {} ({e})",
                target.display()
            )));
        }
    };
    // R100（BUG-20261025-25）：整批先拼成一个缓冲再**单次** write_all
    // （同 write_chat_entry 的行原子性理由；批写还把 fork 复制从每行
    // 两次系统调用收敛成一次）。序列化失败的行跳过；write_all 失败 =
    // 整批未落盘（记账按 0 处理，不许多记）。
    let mut buf = String::new();
    for v in rows {
        let Ok(line) = serde_json::to_string(v) else {
            continue;
        };
        // 静态加密：fork 复制行落盘走同款信封（源行经 read_chat_log
        // 已解密成 Value；每行新 nonce，与源文件信封字节不同但语义等价）。
        let line = nemesis_utils::storage_enc::encrypt_line(STORAGE_ENC_COMPONENT, &line);
        buf.push_str(&line);
        buf.push('\n');
        written += 1;
        written_rows.push(v);
    }
    if buf.is_empty() {
        // 全部行序列化失败——rows 来自 read_chat_log 的合法 JSON，实际
        // 不可达；防御臂保持与写失败同等的可观测性（BUG-20261030-205）。
        written = 0;
        written_rows.clear();
        tracing::warn!(
            "[chat_log] fork copy {}: 全部行序列化失败",
            target.display()
        );
        nemesis_utils::degraded::report(
            "chat_log",
            format!("fork copy rows serialize failed: {}", target.display()),
        );
    } else if let Err(e) = f.write_all(buf.as_bytes()) {
        written = 0;
        written_rows.clear();
        tracing::warn!(
            "[chat_log] fork copy write failed {}: {}",
            target.display(),
            e
        );
        nemesis_utils::degraded::report(
            "chat_log",
            format!("fork copy write failed: {} ({e})", target.display()),
        );
    }
    // （扩展计划 D5） fork 记账（落新会话账本，sha-only——复制的行在
    // 源会话仍完整存在，正文不入账）。只记真正写出的行（序列化 + writeln
    // 双成功——账本是完整性证据，不许多记）。
    if written > 0 {
        crate::event_ledger::ledger_record(
            new_key,
            crate::event_ledger::LedgerOp::Fork,
            "chat_log",
            written_rows
                .iter()
                .map(|v| crate::event_ledger::LedgerRow::from_chat_row(v, false))
                .collect(),
        );
    }
    Ok(written)
}

/// 宽容包装（测试面消费）：排他创建，任何失败归一为 0 行。生产调用方
/// 已全部迁移 [`create_chat_log_exclusive`]（fork 按变体分臂回退、import
/// 回诚实拒绝——见 BUG-20261106-003）；保留 usize 形态只为既有测试群体
/// 的宽容边界断言（目录占位 → 0、注入失败 → 0）继续成立。
#[cfg(test)]
pub fn write_chat_log_rows(new_key: &str, rows: &[Value]) -> usize {
    match write_chat_log_rows_inner(new_key, rows) {
        Ok(n) => n,
        Err(ChatLogCreateError::AlreadyExists) => {
            tracing::warn!(
                "[chat_log] exclusive create hit existing target: {}",
                log_path(new_key).display()
            );
            0
        }
        Err(ChatLogCreateError::Io(_)) => 0,
    }
}

/// 排他创建 Result 变体（BUG-20261106-003，import 侧消费）：AlreadyExists
/// 单独分型——「导入不覆盖既有会话」契约由文件系统原子性背书，不再依赖
/// check-then-append 的竞态窗口。
pub fn create_chat_log_exclusive(
    new_key: &str,
    rows: &[Value],
) -> Result<usize, ChatLogCreateError> {
    write_chat_log_rows_inner(new_key, rows)
}

/// PLAN 234 C4 配套（2026-11-12）：早落盘 user 行的 `images` 字段回补。
///
/// admission 的 user 行落盘点在预处理链**之前**（聊天切会话竞态修复：前端
/// 轮中即时可见优先）——彼时 `attach_turn_images` 尚未产出路径引用，行内
/// `images` 恒缺。带图消息由此在 jsonl 里永远无图，fork 复制 / self-heal
/// 重建（共享映射 `projected_messages_from_rows`，F-E 语义）据行还原
/// `image_refs` 时拿到空表——分叉会话的带图上下文凭空消失（实锤：源 store
/// 有图、fork store 无图、fork 内续问回 NO_IMAGE）。本函数在 attach 产出
/// 引用后原位回补该行，恢复「一轮带图消息 = 行内 `images` 数组」不变量。
///
/// 幂等且保守：只改「末尾起第一行 role=user 且无 `images` 且非 steer」——
/// 即本轮早落盘行（带图 steer 行与已回补行原样跳过）；文件里任何一行解析
/// 失败即整体放弃（不做部分改写，防静默丢行）；重写窗口内跳过（与绕闸
/// 追加方同一守卫）；落盘走 [`truncate_chat_log_rows`] 的原子重写出口
/// （行数不变；被改写行的原始字节按 T6 保守方向入账一条 Truncate 记录
/// ——原行确实被替换，审计诚实；改写后的新行按 append 语义补账
/// （BUG-20261205-003，sha-only））。失败仅 warn——历史视图缺图片 chip
/// 的既有宽容语义，不阻塞轮次。
pub fn patch_last_user_row_images(session_key: &str, images: &[String]) {
    if images.is_empty() || history_rewrite_active(session_key) {
        return;
    }
    let path = log_path(session_key);
    // 撕裂尾安全读（BUG-20261123-015）：坏尾行不毒化整个文件，images
    // 回补照常解析前缀行。
    let Ok(raw) = nemesis_utils::file::read_lossy_to_string(&path) else {
        return;
    };
    // 静态加密：信封行解密后再解析（改写走 truncate 出口重新加密）。
    let raw = nemesis_utils::storage_enc::decrypt_content(&raw);
    let mut rows: Vec<Value> = Vec::new();
    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<Value>(line) {
            Ok(v) => rows.push(v),
            Err(_) => {
                tracing::warn!(
                    "[chat_log] images 回补放弃：{} 存在解析不出 JSON 的行，不做部分改写",
                    path.display()
                );
                return;
            }
        }
    }
    let mut patched_row: Option<Value> = None;
    for row in rows.iter_mut().rev() {
        let is_user = row.get("role").and_then(|r| r.as_str()) == Some("user");
        let has_images = row.get("images").is_some();
        let is_steer = row.get("steer").and_then(|s| s.as_bool()).unwrap_or(false);
        if is_user && !has_images && !is_steer {
            row["images"] = Value::Array(
                images
                    .iter()
                    .map(|p| Value::String(p.clone()))
                    .collect::<Vec<_>>(),
            );
            patched_row = Some(row.clone());
            break;
        }
    }
    let Some(patched) = patched_row else {
        return;
    };
    let n = truncate_chat_log_rows(session_key, &rows);
    // 调用方同款全量校验（n != cut）：原子写失败/前置读取拒绝返回
    // usize::MAX 未生效哨兵（BUG-20261211-007），序列化跳行使 n < len
    // ——任一非全量都视为回补未生效（对齐「不做部分改写」契约）。
    if n != rows.len() {
        tracing::warn!(
            "[chat_log] user 行 images 回补未全量落盘（{n}/{} 行）: {session_key}",
            rows.len()
        );
        return;
    }
    // BUG-20261205-003：改写后的行按 append 语义补账——truncate 重写的
    // 差集只记旧版被删行，新版行若无此事件，账本对会话现状的重建缺行。
    crate::event_ledger::ledger_record(
        session_key,
        crate::event_ledger::LedgerOp::Append,
        "chat_log",
        vec![crate::event_ledger::LedgerRow::from_chat_row(
            &patched, false,
        )],
    );
}

/// （devtool-upgrade 阶段 5） 把会话 jsonl **原位截断**为 `kept` 里
/// 的行（VERBATIM 逐字节保留）。消息级回退/重做（`AgentLoop::rewind_to_message`
/// / `redo_rewind`）的落盘原语。
///
/// 崩溃安全：`nemesis_utils::write_file_atomic` 单一出口（BUG-20261106-001
/// 横向同族）——同目录唯一临时文件 + `sync_all` 先于 rename，断电/崩溃
/// 要么原文件完好、要么截断后完好，不会出现半截文件。与 fork 的
/// [`write_chat_log_rows`] 同一宽容边界：不走 `history_search::index_append`
/// （原样重写不加新词），并主动 `invalidate_session` 摘除索引登记——重写
/// 后 DB 旧行 seq 与新文件行号失配，增量插入基线不可信；FTS 由下次全量
/// 重建时自愈。
///
/// 返回写入行数。`kept` 为空 = 清空文件（保留文件本身，会话仍可用）。
///
/// BUG-20261211-001：账本前置读取（fail-closed）——文件打开失败或任一行
/// 读取 IO Err 即 Err，破坏性操作（clear/truncate 重写）绝不在「原文件
/// 内容未知」状态下执行。decrypt_line 自身失败按明文放行（storage_enc
/// 语义，不产生 Err），不进本函数错误面。
fn read_plain_lines_for_ledger(path: &std::path::Path) -> Result<Vec<String>, String> {
    let f = fs::File::open(path).map_err(|e| format!("open: {e}"))?;
    std::io::BufReader::new(f)
        .lines()
        .map(|l| l.map(|l| nemesis_utils::storage_enc::decrypt_line(&l).into_owned()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("read: {e}"))
}

/// 原位截断/重写会话日志（verbatim 保留 kept 行，被删行全文入账）。
///
/// 返回实写行数；**前置读取拒绝或原子写失败 = `usize::MAX` 未生效哨兵**
/// （BUG-20261211-007：0 是「写 0 行成功」的合法值——空 kept 清空、以及
/// cut=0 调用方（undo_last_turn 单轮会话 / rewind_before_message 首轮
/// 重新生成）的 `n != cut` 等式校验拿 0 会把「未生效」误判成功。哨兵
/// 只在失败臂出现，既有等式校验天然拦截，重试安全）。
pub fn truncate_chat_log_rows(session_key: &str, kept: &[Value]) -> usize {
    let path = log_path(session_key);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    // （扩展计划 D5） 改写前先取原文件原始行——rename 成功后按
    // 「原行 vs kept 前缀」差集把**被删行全文**入账（永不丢已提交数据）。
    // 静态加密：信封行先解密——T6 差集记账与 kept 的明文序列化串
    // 可比（信封逐行新 nonce，密文形态永不字节相等；不解密则保留行也
    // 会被误记「被删」），被删行全文按明文入账（与加密前语义一致）。
    // BUG-20261211-001：前置读取 fail-closed——open 失败或读行 IO Err 时
    // 拒绝重写（BUG-20261211-007：失败臂返回 usize::MAX 未生效哨兵，不是
    // 0——0 是「写 0 行」的合法成功值，cut=0 调用方（rewind_last_turn
    // 单轮会话 / rewind_before_message 首轮重新生成）拿 0 与成功不可区分
    // → checkpoint 退役/store 清缓存/谱系落账照跑而 jsonl 未动 = 状态
    // 分裂。哨兵只可能出现在失败臂，调用方既有 `n != cut` 等式校验天然
    // 拦截）。旧形态 unwrap_or_default + map_while 截断后照常覆写：
    // AV 瞬时锁窗穿越（open 失败→锁释放→原子写成功）= 原行丢失且账本
    // 零/缺记录，与上方「永不丢已提交数据」保障直接矛盾。
    let raw_lines: Vec<String> = match read_plain_lines_for_ledger(&path) {
        Ok(lines) => lines,
        Err(e) => {
            tracing::warn!(
                "[chat_log] truncate 前置读取失败，拒绝重写 ({}): {e}",
                path.display()
            );
            nemesis_utils::degraded::report(
                "chat_log",
                format!("truncate pre-read failed: {} ({e})", path.display()),
            );
            return usize::MAX;
        }
    };
    let kept_lines: Vec<String> = kept
        .iter()
        .filter_map(|v| serde_json::to_string(v).ok())
        .collect();
    // 崩溃安全（BUG-20261106-001 横向同族）：委托
    // `nemesis_utils::write_file_atomic` 单一出口——create_new 临时文件 +
    // flush + `sync_all` 先于 rename：断电/内核崩溃后目标要么原文件完好、
    // 要么截断后完好，绝不半截（此前手搓 tmp+rename 无 sync_all，断电级
    // 只保进程崩溃语义）。失败时 helper 清临时文件、原文件不动；本侧照
    // BUG-20261030-205 纪律进降级登记表（健康面可见），rewind 侧按返回值
    // 诚实 commit_failed。
    let mut body = String::new();
    let mut written = 0usize;
    for v in kept {
        let Ok(line) = serde_json::to_string(v) else {
            continue;
        };
        // 静态加密：重写落盘走同款信封（kept 来自解密后的 Value；
        // 每行新 nonce）。原样重写的 VERBATIM 语义在加密开启下 = 「明文
        // 内容逐字节保留 + 每行新信封」——nonce 刷新不改变行语义，redo
        // 回填（undo 条目里的解密 Value）与本出口同源。
        body.push_str(&nemesis_utils::storage_enc::encrypt_line(
            STORAGE_ENC_COMPONENT,
            &line,
        ));
        body.push('\n');
        written += 1;
    }
    if let Err(e) =
        nemesis_utils::file::write_file_atomic(&path.to_string_lossy(), body.as_bytes(), 0o644)
    {
        tracing::warn!(
            "[chat_log] truncate rewrite failed ({}): {} — 原文件保留",
            path.display(),
            e
        );
        nemesis_utils::degraded::report(
            "chat_log",
            format!("truncate rewrite failed: {} ({e})", path.display()),
        );
        // BUG-20261211-007：失败臂同哨兵（0 是「写 0 行成功」合法值）。
        return usize::MAX;
    }
    // rename 生效后才记账（截断真正发生）。原行按序与 kept 序列化串
    // 前缀匹配；未匹配上的 = 被删行，全文（含解析不出 JSON 的裸行）入账。
    // 序列化两侧同走 serde_json::to_string(Value)（同 key 排序/转义），字节
    // 可比。差集记账是保守方向：匹配错位只会多记「被删」，不会漏记
    // （等长重写走下标精确比对，见 ledger_truncate_diff）。
    ledger_truncate_diff(session_key, &raw_lines, &kept_lines);
    // FTS 懒索引：整体重写后 DB 旧行 seq 与新文件行号失配，增量插入的
    // MAX(seq)+1 基线不可信——摘除登记让增量钩子让位，下次全量 reindex
    // 重建（消费方查询前恒先 reindex，自愈即时）。
    #[cfg(feature = "history-search")]
    crate::history_search::invalidate_session(session_key);
    written
}

/// （扩展计划 D5） 把 raw_lines 相对 kept_lines 的差集（=被删行）全文
/// 入账（truncate op）。truncate_chat_log_rows 与 clear_chat_log 共用。
/// BUG-20261205-003：等长重写（原位改写行，如 images 回补）按下标逐一
/// 比对只记被替换行——前缀算法会把改写位点之后的行全部误记「被删」。
fn ledger_truncate_diff(session_key: &str, raw_lines: &[String], kept_lines: &[String]) {
    let deleted_row = |line: &String| {
        let role = serde_json::from_str::<Value>(line)
            .ok()
            .and_then(|v| v.get("role").and_then(|r| r.as_str()).map(String::from))
            .unwrap_or_default();
        crate::event_ledger::LedgerRow {
            role,
            content_sha256: crate::event_ledger::sha256_hex(line.as_bytes()),
            content: Some(line.clone()),
        }
    };
    let mut deleted_rows = Vec::new();
    if raw_lines.len() == kept_lines.len() {
        for (line, kept) in raw_lines.iter().zip(kept_lines.iter()) {
            if line != kept {
                deleted_rows.push(deleted_row(line));
            }
        }
    } else {
        let mut ptr = 0usize;
        for line in raw_lines {
            if ptr < kept_lines.len() && line == &kept_lines[ptr] {
                ptr += 1;
                continue;
            }
            deleted_rows.push(deleted_row(line));
        }
    }
    if !deleted_rows.is_empty() {
        crate::event_ledger::ledger_record(
            session_key,
            crate::event_ledger::LedgerOp::Truncate,
            "chat_log",
            deleted_rows,
        );
    }
}

/// Z1 (Phase4-d): copy the first `at_turn` COMPLETE user turns of
/// `source_key`'s chat log to `new_key`, lines VERBATIM (original
/// timestamps and extra fields preserved — a fork must not re-stamp
/// history). Uses the same user-turn counting as the SessionStore-side
/// fork cut, so the Dashboard log and the model-context store stay aligned.
/// Returns the number of lines copied. The lazy FTS full-index picks the
/// new file up on first search; no per-line index_append needed here.
///
/// ⚠ SUPERSEDED TWICE — do not re-enable:
/// - Round 2 (2026-08-25 上午, fork 内容错位第一修): disabled in favor of
///   `write_chat_log_from_store` on the then-belief that SessionStore was
///   the single source of truth for turn semantics (see that note below).
/// - Round 3 (2026-08-25 深夜): the self-heal fix made jsonl the single
///   source of truth (store = rebuildable cache that compaction folds and
///   TTL deletes); the round-2 assumption was backwards, and forking off
///   the store produced garbage on real production sessions (store held a
///   truncated, tool-intermediate-polluted history while the user picked a
///   turn by the clean jsonl the UI renders). `fork_session` now reads the
///   rows itself and writes them via `create_chat_log_exclusive`.
///   Kept (not deleted) per the code-change discipline.
#[allow(dead_code)]
pub fn copy_chat_log_prefix(source_key: &str, new_key: &str, at_turn: usize) -> usize {
    // Whole-log read: fork is a one-shot admin op, not a hot path.
    let (all, _total, _more, _oldest) = read_chat_log(source_key, usize::MAX, None);
    let mut turns = 0usize;
    let mut lines: Vec<String> = Vec::new();
    for v in all {
        if v.get("role").and_then(|r| r.as_str()) == Some("user") {
            turns += 1;
            if turns > at_turn {
                break;
            }
        }
        if let Ok(line) = serde_json::to_string(&v) {
            lines.push(line);
        }
    }
    if lines.is_empty() {
        return 0;
    }
    let target = log_path(new_key);
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&target) {
        for l in &lines {
            let _ = writeln!(f, "{}", l);
        }
    }
    lines.len()
}

/// FIX (2026-08-25): single source of truth for "which rows become visible
/// chat rows" — used by the self-heal rebuild / fork store mapping
/// (`session::projected_messages_from_rows`) AND the turns endpoint's
/// `end_preview` computation (api_handlers). The call sites must never
/// drift apart, or the fork dialog's "分叉末条" preview would disagree with
/// what the fork actually ends on — the exact class of bug this round
/// fixed. Tool/system rows never project (chat_log is the UI bubble
/// source); an `assistant` row with empty/whitespace content is a pure
/// tool_calls intermediate, not a displayable reply.
pub fn is_projected_chat_row(role: &str, content: &str) -> bool {
    match role {
        "user" => true,
        "assistant" => !content.trim().is_empty(),
        _ => false,
    }
}

/// 轮边界判定单一真相源（BUG-20261025-19）：jsonl 行是否开启一个完整
/// user 轮。`role == "user"` 且非 steer 注入行——steer 是轮中间注入的
/// user 形态行（`"steer": true` 标记，run_loop 注入路径写入），不是轮首；
/// 把它当轮边界会把 rewind/fork 的截断点切进轮中间（「撤销最后一轮」只
/// 删掉 steer 尾巴、轮的提问与首轮回复残留；fork「分叉到第 N 轮」切出
/// 半轮）。消费方：rewind 三入口的截断点计算 + `session_fork` 的轮计数
/// 与切点。缺 `steer` 字段的行 = 旧形态（真正的轮首与 system/maintenance
/// 等无标记行）——一律按轮边界处理，与旧行为逐字节一致（修复前写入的
/// steer 行无标记，按旧行为退化，与 checkpoint_turn 的旧行纪律同款）。
pub fn is_user_turn_boundary(row: &Value) -> bool {
    row.get("role").and_then(|v| v.as_str()) == Some("user")
        && row.get("steer").and_then(|v| v.as_bool()) != Some(true)
}

/// 内容锚定位（2026-11-11 slash 回声漂移机制解；2026-11-23 fork 链复用
/// 后从 rewind 抽此为单一真相源）：前端 message_index 由「历史批次推导 +
/// live 递增」混合而来——被后端拦截不落盘的 slash 命令，其入环回声帧会把
/// 前端 live 计行抬高（虚高随 slash 条数累积），直接按 index 截断会错行。
/// `anchor_content` = 前端在 index 处看到的消息正文，后端按**内容**（trim
/// 后相等——前端 planRegenerate 交出的是 trim 后文本）重定位真实行：
///
/// - index 处内容已相等 = 无漂移最快路径；
/// - 否则全量扫描内容相等行：唯一命中即用；多个命中取距 index 最近
///   （重复提问同一文本时，点击意图由最近性近似）；
/// - 零命中 = fail-closed 拒绝（锚不在会话里：会话已切换/已被截断——
///   绝不按可能漂移的 index 盲截）。
///
/// `None`/空锚 = 旧前端兼容路径，行为与漂移修复前完全一致。消费方：
/// rewind 族（rewind_to_message / turn-start 截断）+ fork HTTP 端点的
/// message_index 形态（BUG-2 修复，漂移防护与 rewind 对称）。
pub fn resolve_anchor_index(
    rows: &[Value],
    message_index: usize,
    anchor_content: Option<&str>,
) -> Result<usize, String> {
    let Some(anchor) = anchor_content.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(message_index);
    };
    fn row_content(r: &Value) -> Option<&str> {
        r.get("content").and_then(|v| v.as_str()).map(str::trim)
    }
    if rows.get(message_index).and_then(|r| row_content(r)) == Some(anchor) {
        return Ok(message_index);
    }
    let hits: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| row_content(r) == Some(anchor))
        .map(|(i, _)| i)
        .collect();
    match hits.len() {
        0 => Err(format!(
            "锚内容定位失败：message_index {message_index} 处的锚文本与会话中任何行都不匹配\
             （会话已切换或已被截断？）——未做任何截断"
        )),
        1 => Ok(hits[0]),
        _ => {
            let picked = hits
                .iter()
                .copied()
                .min_by_key(|i| i.abs_diff(message_index))
                .unwrap_or(message_index);
            tracing::warn!(
                anchor_hits = hits.len(),
                requested = message_index,
                anchored_at = picked,
                "[chat_log] anchor_content 多行命中，取距 message_index 最近行"
            );
            Ok(picked)
        }
    }
}

/// FIX (2026-08-25 分叉内容错位, round 2): generate `new_key`'s chat_log by
/// PROJECTING a SessionStore history prefix — the replacement for
/// `copy_chat_log_prefix` (see its ⚠ SUPERSEDED note for the divergence
/// bug this fixes).
///
/// ⚠ SUPERSEDED (2026-08-25 round 3, fork 第三轮): this function's premise —
/// "SessionStore is the single source of truth for turn semantics" — was
/// inverted by the self-heal fix later the same day: jsonl is the truth,
/// the store is a lossy, compaction-folded, TTL-deleted cache. Projecting
/// the fork's chat_log FROM the store made the fork inherit every store
/// defect (truncated history, tool-intermediate pollution, folded turns),
/// producing garbage forks on real production sessions. `fork_session` now
/// copies the jsonl rows verbatim (`create_chat_log_exclusive`) and derives the
/// store FROM those rows (`session::projected_messages_from_rows`) — the
/// store→jsonl direction is dead. Kept (not deleted) per the code-change
/// discipline.
///
/// Projection semantics (historical, for when this was live):
/// - only `user` / `assistant` rows are written (chat_log is the UI bubble
///   source; tool/system rows were never logged there);
/// - `assistant` rows with empty/whitespace content are skipped — those are
///   pure tool_calls intermediate messages; the final per-turn reply has
///   content. (A non-empty intermediate reply is real model output and is
///   kept — honest content beats byte-parity with a source log that may
///   itself be stale.)
/// - timestamps come from the stored messages (a fork must not re-stamp
///   history);
/// - model badge / cron markers are NOT carried over (the store does not
///   record them; a missing badge degrades to "no badge" on the read side,
///   which parses fine — an acceptable display-only cost for guaranteed
///   store↔log alignment).
///
/// By construction the new session's two stores agree: the Dashboard's
/// last displayed message == the last user/assistant message of
/// `messages`. The lazy FTS full-index picks the new file up on first
/// search; no per-line index_append needed here (same as the old copy).
/// Returns the number of lines written.
#[allow(dead_code)]
pub fn write_chat_log_from_store(
    new_key: &str,
    messages: &[crate::session::StoredMessage],
) -> usize {
    let mut lines: Vec<String> = Vec::new();
    for m in messages {
        if !is_projected_chat_row(&m.role, &m.content) {
            continue;
        }
        let entry = serde_json::json!({
            "role": m.role,
            "content": m.content,
            "timestamp": m.timestamp,
        });
        if let Ok(line) = serde_json::to_string(&entry) {
            // 静态加密：self-heal 重建/import 落盘同走信封（与 append
            // 单点同源；明文行 = 加密关窗降级语义）。
            lines.push(nemesis_utils::storage_enc::encrypt_line(
                STORAGE_ENC_COMPONENT,
                &line,
            ));
        }
    }
    if lines.is_empty() {
        return 0;
    }
    let target = log_path(new_key);
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut written = 0usize;
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&target) {
        for l in &lines {
            if writeln!(f, "{}", l).is_ok() {
                written += 1;
            }
        }
    }
    written
}

/// Delete a session's chat log file (JSONL). Used by session management
/// (delete conversation) to clear the user-facing history. Also deletes the
/// boundary-events sidecar (so a re-created session doesn't inherit stale
/// audit rows) and the title meta sidecar (2026-08-25: it used to survive as
/// an orphan — invisible to `sessions.list` which scans jsonl only, but dead
/// bytes on disk; `clear` deliberately KEEPS the meta because the
/// conversation stays alive with its title). No-op if absent.
pub fn delete_chat_log(session_key: &str) {
    // BUG-20261025-35 同族：会话删除的落盘面必须真删——裸单发 remove 被
    // Windows 瞬时句柄（Defender/索引器）打败时 jsonl 残留，`sessions.list`
    // 扫 jsonl 会把「已删除」的会话复活。走 fsutil 韧性重试（NotFound 在
    // 重试原语内部已归一为成功），耗尽才 warn 留痕。
    // 删除级联寻址走 lenient 候选（**零副作用不触发定形**——删除不得给
    // fresh 会话物化树：log_path 的定形内联只属于写路径）。双根全清。
    //
    // v3 修复（2026-11-28 goal 族4/5 实测抓出，硬删树内残留三态）：
    // 锚 meta（home_agent_id/home_type）是树内寻址的**真相源**——必须在
    // 任何删除动作之前解析。此前 ledger/capture 臂排在 meta 删除之后，重读
    // 锚已失效 → resolve 回落 GlobalFlat → 树内 ledger.jsonl / capture/ 漏删；
    // 且 replay.jsonl / llm/ / boundary_objects/ 树内条目完全无删除臂。
    // 软删链（trash）是整树进站（回收站 tree 形态），硬删对称语义 = 整树
    // 回收——预解析的 typed 根（`agents/{type}/{id}`）在 meta 删除后整树
    // 韧性删除，与软删链「树消失」的终态对齐。
    let typed_root = match resolve_session_record_root(session_key) {
        RecordRoot::SessionHome(home) => Some(home),
        RecordRoot::GlobalFlat => None,
    };
    let mut _jsonl_removed = false;
    for path in record_read_candidates(
        session_key,
        home_files::CHAT_LOG,
        &flat_log_path(session_key),
    ) {
        match nemesis_utils::fsutil::remove_file_retry(&path) {
            Ok(()) => _jsonl_removed = true,
            Err(e) => {
                tracing::warn!("[chat_log] Failed to delete {}: {}", path.display(), e);
            }
        }
    }
    // FTS 懒索引：jsonl 真删后摘除索引登记——同键重建会话的增量插入若仍
    // 按旧 DB 行推 seq，会插出与文件行号错位的幻影行。
    // 下划线前缀：唯一消费点在 history-search cfg 块内，feature 关掉的
    // 构建组合（如 -p nemesis-web 单独构建，workspace 级 default-features
    // = false）下不 warns——删除 IO 本身两种 cfg 都必须执行，不能双声明。
    #[cfg(feature = "history-search")]
    if _jsonl_removed {
        crate::history_search::invalidate_session(session_key);
    }
    for bpath in record_read_candidates(
        session_key,
        home_files::BOUNDARY,
        &flat_boundary_path(session_key),
    ) {
        if let Err(e) = nemesis_utils::fsutil::remove_file_retry(&bpath) {
            tracing::warn!("[chat_log] Failed to delete {}: {}", bpath.display(), e);
        }
    }
    // 审计账本（event_ledger）随会话落盘面级联删除——同键重建的会话（fork
    // 失败回退后键复用是已知形态：`{orig}__fork_{n}` 按现存 fork 数编号）
    // 不得继承前任的审计事件；普通会话删除同样受益（否则 ledger 孤儿滞留
    // 到 30 天 TTL 才被清扫）。双根候选删除（零定形副作用）。
    // 时序：必须在 meta 删除之前（候选解析读锚）。
    for lpath in crate::event_ledger::ledger_read_candidates(session_key) {
        if let Err(e) = nemesis_utils::fsutil::remove_file_retry(&lpath) {
            tracing::warn!(
                "[chat_log] Failed to delete ledger {}: {}",
                lpath.display(),
                e
            );
        }
    }
    // 诊断捕获（capture）跟随删（2026-11-19 删除残留修复）：capture 目录
    // 是会话内容的副本（工具入参/回执全文），隐私清理语义下硬删必须同步
    // 清；失败降级交 capture 族 TTL 清扫兜底。
    // 时序：必须在 meta 删除之前（capture_delete_candidates 读锚）。
    crate::capture_sink::remove_session_capture(
        &nemesis_path::default_path_manager().workspace(),
        session_key,
    );
    // BUG-20261220-002：会话错误记录跟随删（硬删臂补齐）——软删/purge 臂
    // 自 BUG-20261215-013 起级联过滤本会话 episode 行（含全量对话快照，
    // 比 capture 更敏感），硬删（不可恢复语义更强）反而漏级联，报文滞留
    // 到写满才轮转。目录按 workspace 真相源寻址（dir_for），失败 fail-open
    // （行留存交后续删除/purge 重试）。清空（clear）刻意不级联：会话保留
    // 语义，错误取证与被清内容账本同一保留决策。
    crate::r#loop::session_error_recorder::SessionErrorRecorder::forget_session_in(
        &crate::r#loop::session_error_recorder::dir_for(
            &nemesis_path::default_path_manager().workspace(),
        ),
        session_key,
    );
    let mpath = meta_path(session_key);
    if let Err(e) = nemesis_utils::fsutil::remove_file_retry(&mpath) {
        tracing::warn!("[chat_log] Failed to delete {}: {}", mpath.display(), e);
    }
    // 树内整树回收（v3 硬删对称软删整树进站）：typed 根
    // `agents/{type}/{id}` 在锚解析成功时整目录韧性删除——覆盖 replay.jsonl /
    // llm/ 报文面 / boundary_objects/ 大对象库 / wip.jsonl / session.json /
    // todo.json 等树内记录面全集（软删链同域：tree 形态整树进站后终态 =
    // id 目录消失）。锚缺席（存量平面会话）= 无树内位，跳过。
    // home_id 已过 is_controlled_home_id（32-hex）+ home_type 白名单双校验
    // （resolve_session_record_root 内），整删范围受控。
    if let Some(home) = typed_root
        && let Some(id_dir) = home.parent()
        && let Err(e) = nemesis_utils::fsutil::remove_dir_all_retry(id_dir)
    {
        tracing::warn!(
            "[chat_log] Failed to remove session tree {}: {}",
            id_dir.display(),
            e
        );
    }
    // （2026-11-03 snooze 排队） 第四件套——暂停期 pending 队列随会话
    // 删除级联清理（会话没了，重放无主；滞留会被 orphan sweep 无限重试）。
    delete_session_pending(session_key);
    // BUG-20261219-030：A3 两族（busy 指令队列 / 通告 stash，含 `.taking` /
    // `.mirror.tmp` 残留）随删——旧口径交 sweeper 收敛，但 sweeper 是 gateway
    // 内 10s tick（headless `run` 没有），窗口内同键重建的会话 hydrate 会把
    // 前任持有区收走注入。平面位全删（与 delete_session_pending「双根全删」
    // 同口径）；typed 会话自有 A3 在树内，随上方整树回收。
    for (path, e) in void_a3_at(
        &flat_iqueue_path(session_key),
        &flat_notices_path(session_key),
    ) {
        tracing::warn!(
            "[chat_log] Failed to void A3 sidecar {}: {}",
            path.display(),
            e
        );
    }
    // BUG-20261219-030：wip 中断现场 / replay 台账随删（平面位；树内位随整树
    // 回收）。BUG-20261220-001：级联收敛到 [`cascade_record_sidecars`] 单点
    // （双根候选 + todo 同面覆盖；此前本块只删平面位两件，且删除入口与
    // 清空入口的副产物级联面不一致）。
    cascade_record_sidecars(session_key);
}

/// BUG-20261220-001：清空/删除共用的记录面副产物级联（wip 中断现场 /
/// replay 投影台账 / todo 清单；lenient 双根候选，零定形副作用——寻址走
/// [`record_read_candidates`] / [`session_todo_candidates`]，与删除级联同
/// 纪律）。此前 clear 只截 jsonl + boundary：wip 滞留 = 同键会话首轮
/// consume_previous 注入前任「中断现场」（headless `run` 无 sweeper，无
/// 收敛臂）；replay 台账滞留 = 已清对话的注入内容（摘要/记忆注入正文）仍
/// 在 Logs 面可读；`/clear` 与 `chat.clear` 入口连 todo 也不清（sessions.
/// clear 在 web 层单独清 todo，三入口级联面不一致）。best-effort：单件
/// 失败 warn 留痕不阻塞主操作。A3 两族（iqueue/notices）**不在此列**：
/// 清空语义 = 会话保留，busy 排队指令照常投递（删除的 A3 级联见
/// [`delete_chat_log`] 的 `void_a3_at`）。
fn cascade_record_sidecars(session_key: &str) {
    let ws = nemesis_path::default_path_manager().workspace();
    let mut targets: Vec<PathBuf> = Vec::new();
    targets.extend(record_read_candidates(
        session_key,
        home_files::WIP,
        &crate::wip_journal::flat_wip_path(&ws, session_key),
    ));
    targets.extend(record_read_candidates(
        session_key,
        home_files::REPLAY,
        &crate::replay::flat_replay_ledger_path(session_key),
    ));
    targets.extend(session_todo_candidates(&ws, session_key));
    for path in targets {
        if let Err(e) = nemesis_utils::fsutil::remove_file_retry(&path) {
            tracing::warn!(
                "[chat_log] Failed to cascade record sidecar {}: {}",
                path.display(),
                e
            );
        }
    }
}

/// Clear (truncate) a session's chat log, keeping the file. Used by session
/// management "clear" — empties history but the session id stays usable.
/// Also truncates the boundary-events sidecar (same lifecycle).
///
/// BUG-20261030-205：返回 `Result`——主日志写失败不再静默成功。旧形态
/// warn-only，两个消费方（WSAPI `sessions.clear` / `/clear` slash）都无
/// 条件报「已清空」，而 jsonl 残留 + store 先清 = 下次 self-heal 把「已清」
/// 内容复活（正是 jsonl-first 纪律注释里描述要防的形态）。boundary 侧车
/// 写失败仍是 warn 降级（主日志成功 = 操作成立，账本差集已入账）。
pub fn clear_chat_log(session_key: &str) -> Result<(), String> {
    let path = log_path(session_key);
    // 零历史会话幂等（BUG-20261116-033）：jsonl 不存在 = 无事可清，直接
    // Ok——不为空会话创建空文件。此前对全新会话（session_logs/ 目录尚未
    // 懒创建）fs::write 直接撞「系统找不到指定的路径 (os error 3)」，
    // CLI /clear（BUG-20261116-032 修复后走本函数）与 WSAPI chat.clear
    // 对零历史会话都会误报失败。
    if !path.exists() {
        // BUG-20261220-001：零历史幂等不清主语义，但异常路径滞留的副产物
        // （wip/replay/todo）照清——残留不清则同键下轮注入前任中断现场。
        cascade_record_sidecars(session_key);
        return Ok(());
    }
    // （扩展计划 D5） 清空即全删——清空前取原始行，成功后全额按
    // truncate 语义入账（被清内容全文可从账本找回，与 rewind 同一保障）。
    // 静态加密：信封行先解密再入账（账本按明文全文，与加密前一致）。
    // BUG-20261211-001：前置读取 fail-closed——open 失败或读行 IO Err 时
    // 拒绝清空（内容保留，可重试）。旧形态 unwrap_or_default 空 vec /
    // map_while 截断后照常清空 = 账本零/缺记录，注释声称的「全文可从
    // 账本找回」保障破。
    let raw_lines: Vec<String> = match read_plain_lines_for_ledger(&path) {
        Ok(lines) => lines,
        Err(e) => {
            tracing::warn!(
                "[chat_log] clear 前置读取失败，拒绝清空 ({}): {e}",
                path.display()
            );
            nemesis_utils::degraded::report(
                "chat_log",
                format!("clear pre-read failed: {} ({e})", path.display()),
            );
            return Err(format!(
                "清空会话日志失败（前置读取失败，内容已保留）({}): {e}",
                path.display()
            ));
        }
    };
    if let Err(e) = fs::write(&path, "") {
        tracing::warn!("[chat_log] Failed to clear {}: {}", path.display(), e);
        nemesis_utils::degraded::report(
            "chat_log",
            format!("clear write failed: {} ({e})", path.display()),
        );
        return Err(format!("清空会话日志失败 ({}): {e}", path.display()));
    }
    ledger_truncate_diff(session_key, &raw_lines, &[]);
    // FTS 懒索引：清空后 DB 旧行全部失配（文件 0 行），摘除登记让增量
    // 钩子让位，下次全量 reindex 重建。
    #[cfg(feature = "history-search")]
    crate::history_search::invalidate_session(session_key);
    let bpath = boundary_path(session_key);
    if bpath.exists()
        && let Err(e) = fs::write(&bpath, "")
    {
        tracing::warn!("[chat_log] Failed to clear {}: {}", bpath.display(), e);
        nemesis_utils::degraded::report(
            "chat_log",
            format!("clear boundary write failed: {} ({e})", bpath.display()),
        );
    }
    // BUG-20261220-001：副产物级联（wip/replay/todo）——前置读取失败路径
    // 不级联（fail-closed：内容保留 = 现场一并保留，可重试）。
    cascade_record_sidecars(session_key);
    Ok(())
}

/// Path for the sidecar title meta file (`{safe_key}.meta.json`, next to the
/// `.jsonl`). Stores a user-editable conversation title for multi-session
/// management without touching the lazy-created SessionStore.
pub(crate) fn meta_path(session_key: &str) -> PathBuf {
    let safe_key = nemesis_utils::sanitize::sanitize_path_segment(session_key);
    singleton()
        .sessions_log_dir()
        .join(format!("{}.meta.json", safe_key))
}

/// Write the conversation title to the sidecar meta file.
///
/// (2026-09-05): read-modify-write UPSERT — preserves `parent` /
/// `forked_at_turn` already recorded by `write_session_parent` (fork writes
/// lineage first, then the fork endpoint writes a title; a blind overwrite
/// would erase the lineage).
pub fn write_session_meta(session_key: &str, title: &str) {
    upsert_meta(session_key, |m| m.title = Some(title.to_string()));
}

/// 手动标题写入（rename / 建会话时用户显式命名）——置 `title_manual`
/// 标记，自动标题（`write_session_meta_auto_title`）永不覆盖。
pub fn write_session_meta_manual(session_key: &str, title: &str) {
    upsert_meta(session_key, |m| {
        m.title = Some(title.to_string());
        m.title_manual = true;
    });
}

/// P6-R4（预留）：会话 → principal 首绑（`process_admitted` 会话首建
/// 时一次写入；只写不读，空串 = 无主体不落盘）。RMW 保留既有 lineage/
/// title 等字段（upsert_meta 同源语义）。
pub fn write_session_meta_principal(session_key: &str, principal: &str) {
    if principal.trim().is_empty() {
        return;
    }
    upsert_meta(session_key, |m| m.principal = Some(principal.to_string()));
}

/// 会话侧栏的默认占位标题（sessions create 未显式命名时写入）。
/// 自动标题允许覆盖它（占位符不是用户意志）。
pub const DEFAULT_SESSION_TITLE: &str = "新对话";

/// 自动标题写入。只填充「无标题 / 仅默认占位符」的会话；手动改名或
/// 建会话时显式命名的（`title_manual=true`）与已有真实标题的一律不动。
/// 返回是否实际写入。
///
/// BUG-20261104-385：资格判定在 [`META_LOCK`] 下 check-then-write 原子。
/// 旧形态检查在锁外（`auto_title_eligible` 读 → 锁内 upsert 盲写）——
/// 检查与写盘之间用户 rename（`write_session_meta_manual`，锁内置
/// `title_manual=true`）插入时，自动标题照样落盘覆盖手动名，击穿 E7
/// 「手动改名永不覆盖」契约。与 [`write_session_branch_summary`] 的
/// detach 封印位同构（检查必须在 upsert 闭包/锁内，锁外预检只配当
/// 优化）。判定逻辑与 [`auto_title_eligible`] 共用 [`auto_title_writable`]
/// 单一真相源——两消费点不得漂移。
pub fn write_session_meta_auto_title(session_key: &str, title: &str) -> bool {
    let _guard = META_LOCK.lock();
    let path = meta_path(session_key);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    // corrupt/unreadable 既有档 → 空基线起写（与 upsert_meta_result 同姿态；
    // read_meta_full 对损坏已 warn 留痕）。
    let mut meta = read_meta_full(session_key).unwrap_or_default();
    if !auto_title_writable(&meta) {
        return false;
    }
    meta.title = Some(title.to_string());
    if let Err(e) = write_meta_file_atomic(&path, &meta) {
        tracing::warn!(
            "[chat_log] failed to write auto title {}: {e}",
            path.display()
        );
        return false;
    }
    true
}

/// E7/BUG-20261104-385：自动标题资格判定的单一真相源（纯函数，无 IO）。
/// `auto_title_eligible`（读侧预检，锁外——只配当优化）与
/// [`write_session_meta_auto_title`]（写点裁决，锁内）共用。
fn auto_title_writable(meta: &SessionMeta) -> bool {
    !meta.title_manual
        && meta
            .title
            .as_deref()
            .is_none_or(|t| t == DEFAULT_SESSION_TITLE)
}

/// 自动标题资格判定——无 meta / 无标题 / 仅默认占位符，且未被手动
/// 改名。生成端（loop 的标题任务 spawn 预检）与写入端共用，双端一致。
/// 锁外读：只承担「不值得 spawn 就别 spawn」的优化裁决；**写盘前的最终
/// 裁决在 [`write_session_meta_auto_title`] 锁内重做**（本函数与写点之间
/// 无原子性，BUG-20261104-385）。
pub fn auto_title_eligible(session_key: &str) -> bool {
    match read_meta_full(session_key) {
        None => true,
        Some(m) => auto_title_writable(&m),
    }
}

/// 本会话 chat log 中首条非空 user 消息（截到 `max_chars` 字符，
/// char 边界安全；自动标题的输入）。
pub fn first_user_message(session_key: &str, max_chars: usize) -> Option<String> {
    // 撕裂尾安全读（BUG-20261123-015）：首条 user 消息在文件前部，
    // 坏尾行不应让标题输入整文件丢失。
    let data = nemesis_utils::file::read_lossy_to_string(&log_path(session_key)).ok()?;
    for line in data.lines() {
        // 静态加密：信封行先解密再解析（BUG-20261227-053）——此前漏解密，
        // 加密档信封行 JSON 可解析但无 role 字段恒 continue，首条 user 消息
        // 恒取不到，E7 会话标题自动生成静默失效；明文行 decrypt_line 零拷贝
        // 放行（与 read_chat_log 读面同一纪律）。
        let Ok(v) = serde_json::from_str::<serde_json::Value>(
            &nemesis_utils::storage_enc::decrypt_line(line),
        ) else {
            continue;
        };
        if v.get("role").and_then(|r| r.as_str()) != Some("user") {
            continue;
        }
        let content = v.get("content").and_then(|c| c.as_str()).unwrap_or("");
        let trimmed = content.trim();
        if trimmed.is_empty() {
            continue;
        }
        return Some(trimmed.chars().take(max_chars).collect());
    }
    None
}

/// record fork lineage (`parent` = source session key, `forked_at_turn`
/// = the kept-turn count) in the sidecar meta. Upsert — preserves `title`.
/// 重新上血缘同时解除 BUG-20261030-197 的 detach 封印位（「clear 是摘除
/// 不是封禁」的镜像面：re-fork 后新摘要可照常落盘）。
pub fn write_session_parent(session_key: &str, parent: &str, forked_at_turn: usize) {
    upsert_meta(session_key, |m| {
        m.parent = Some(parent.to_string());
        m.forked_at_turn = Some(forked_at_turn);
        m.lineage_detached = false;
    });
}

/// 分支摘要落盘的硬上限（chars，非 bytes；`write_session_branch_summary`
/// 截断用）。WS9/P18 生成侧同用此常量，双保险单一真相源。
pub const BRANCH_SUMMARY_MAX_CHARS: usize = 4000;

/// 记录分叉缘由（fork_session 侧「为什么分出去」的一段话）。
/// Upsert——已有 title/血缘/项目归属等字段全部保留；空串不写（无意义的
/// 缘由不落盘，保持 meta 精简）。
pub fn write_session_fork_reason(session_key: &str, reason: &str) {
    let reason = reason.trim();
    if reason.is_empty() {
        return;
    }
    upsert_meta(session_key, |m| {
        m.fork_reason = Some(reason.to_string());
    });
}

/// 记录一次消息级回退（rewind 也是谱系事件——本会话在此丢掉了
/// 哪些行/轮）。Upsert；只保留**最近一次**（`last_rewind` 语义，完整历史
/// 在 undo 栈/审计里，不重复记账）。
pub fn write_session_rewind(
    session_key: &str,
    at_index: usize,
    dropped_rows: usize,
    dropped_turns: usize,
) {
    upsert_meta(session_key, |m| {
        m.last_rewind = Some(RewindLineage {
            at_index,
            dropped_rows,
            dropped_turns,
            ts: Local::now().to_rfc3339(),
        });
    });
}

/// 把分支摘要落盘（fork/rewind 丢弃后缀 ≥3 turn 时由小模型通道
/// 生成；这里 trim + 空跳过 + 硬上限截断兜底——生成侧已按预算裁剪，此处
/// 防御性二次钳制，两边共用 [`BRANCH_SUMMARY_MAX_CHARS`]）。
/// BUG-20261030-197：detach 封印位在册时拒绝落盘——摘要 spawn 于
/// detach 之前、LLM 往返数秒后才到这里，无条件 upsert 会把
/// `clear_session_lineage` 刚摘除的 branch_summary 复活（Branch Context
/// 恢复注入，detach 契约违约）。检查在 upsert 闭包内（META_LOCK 下
/// check-then-write 原子）。
pub fn write_session_branch_summary(session_key: &str, summary: &str) {
    let summary = summary.trim();
    if summary.is_empty() {
        return;
    }
    let clipped: String = summary.chars().take(BRANCH_SUMMARY_MAX_CHARS).collect();
    upsert_meta(session_key, |m| {
        if m.lineage_detached {
            return;
        }
        m.branch_summary = Some(clipped);
    });
}

/// 快照复活封堵（2026-11-24）：会话上下文存活性判据（续行投递闸的盘上
/// 真相）。快照保存发生在 turn 中段（user 行恒已在轮首落盘），故续行
/// 回调到达时 jsonl「缺失或零行」= 保存之后上下文已被删除（session
/// delete）或清空（chat.clear——truncate 后文件存在但为空）。进程内删除
/// 族有 under_history_gate 在途拒绝，能走到续行执行的剩余来源：CLI/
/// 跨进程盘上直删、gateway 重启恢复窗口（内存闸重启即失，G5 捞回快照
/// 重投递）。false = 续行不得执行（执行 = 已删内容经快照回填整体复活
/// + 轮末全量持久化坐实）。
pub fn session_context_alive(session_key: &str) -> bool {
    let Ok(f) = File::open(log_path(session_key)) else {
        return false;
    };
    let mut reader = std::io::BufReader::new(f);
    // BUG-20261226-034：带帽读首行（64KB）替代裸 read_line——只判「有字节
    // = 活」，LLM 可写的 jsonl 单行毒丸不再无界积累。
    matches!(
        nemesis_utils::line_cap::read_line_capped_sync(&mut reader, 64 * 1024),
        Ok(Some(_))
    )
}

/// 清除会话分支摘要（rewind 删除语义，2026-11-24）：rewind 不再把被删
/// 轮的结构化前情提要写回本会话（Branch Context 注入点每轮重读 meta，
/// 摘要回注 = 已删内容以摘要形态回流模型上下文，且与 403 内容风控同族
/// 互斥——rewind 正是清除风控毒内容的手段，回注会再次触发上游拒绝），
/// 已有的一并清除。fork 保持生成（fork 非删除：遗弃内容仍活在父会话，
/// Branch Context 是新分支的合法背景供给，写入新会话 meta）。
pub fn clear_session_branch_summary(session_key: &str) {
    upsert_meta(session_key, |m| m.branch_summary = None);
}

/// meta 文件原子落盘单一出口（2026-10-24 R1）：序列化 → 同目录 temp 唯一
/// 后缀 → rename 替换（Windows `MoveFileEx(REPLACE_EXISTING)` 语义）。此前
/// 六处 meta 写全部直写 `fs::write`：进程中途死 = 半截 JSON（读取侧按
/// corrupt 起空 meta 静默吃掉），写失败 = 吞错。调用方决定 warn 还是上浮。
///
/// BUG-20261106-001：落盘委托 `nemesis_utils::write_file_atomic` 权威
/// helper（REL-002「不在各模块重复自制 tmp+rename」）。此前手搓版缺
/// flush/sync_all——断电/内核崩溃下 rename 元数据可先于数据块落盘，目标
/// 呈零长度/半截 JSON；叠加读取侧 `unwrap_or_default()` 以空 meta 为基线，
/// 下一次任意字段 upsert 把其余全部字段静默抹掉（snooze/血缘/放行记忆
/// 蒸发）。share.rs 同族缺陷（BUG-20261101-278 族）已修，此处为横向扫漏点。
fn write_meta_file_atomic(path: &std::path::Path, meta: &SessionMeta) -> Result<(), String> {
    let data = serde_json::to_string(meta).map_err(|e| format!("serialize: {e}"))?;
    nemesis_utils::file::write_file_atomic(&path.to_string_lossy(), data.as_bytes(), 0o644)
}

/// Shared read-modify-write for the sidecar meta (single fs read + write).
///
/// 进程级互斥（2026-09-26 复查 F3）：read-modify-write 期间持锁——并发
/// upsert（如 outbound 路径 `mark_undelivered_reply` × 标题写入）各自读到
/// 同一基线会互相覆盖丢更新。临界区 = 单个小文件读写，阻塞锁可接受；
/// 跨进程一致性不在此担保（sidecar 是单 gateway 进程私有）。
static META_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// Result 变体（R1）：持久化失败上浮给关心持久语义的调用方
/// （`write_session_allow_all`——撤销放行写失败必须让 handler 诚实响应）。
fn upsert_meta_result(session_key: &str, f: impl FnOnce(&mut SessionMeta)) -> Result<(), String> {
    let _guard = META_LOCK.lock();
    let path = meta_path(session_key);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    // Corrupt / unreadable existing file → start from an empty meta (same
    // warn-and-continue posture as before; nothing readable is lost).
    let mut meta = read_meta_full(session_key).unwrap_or_default();
    f(&mut meta);
    write_meta_file_atomic(&path, &meta)
}

fn upsert_meta(session_key: &str, f: impl FnOnce(&mut SessionMeta)) {
    if let Err(e) = upsert_meta_result(session_key, f) {
        tracing::warn!("[chat_log] failed to write meta: {e}");
    }
}

/// L6++（2026-09-08）：项目归属烧入（创建项目会话时一次写入；归属不可变
/// ——无改移 API，改归属 = 新会话，行业共识）。Upsert 语义同
/// write_session_parent（已写过的 title 等字段保留）。
pub fn write_session_project(session_key: &str, project_id: &str, project_path: &str) {
    upsert_meta(session_key, |m| {
        m.project_id = Some(project_id.to_string());
        m.project_path = Some(project_path.to_string());
    });
}

/// 会话资产区绑定写入（2026-11-12）：`home_agent_id` 落 sidecar meta。
/// 调用点 = sessions.create / 首条消息惰性分配 / fork 复制成功后（copy-on-fork
/// 顺序契约：先复制 home 树，成功后才写本字段——绑定即资产已在）。
pub fn write_session_home_agent(session_key: &str, home_agent_id: &str) {
    upsert_meta(session_key, |m| {
        m.home_agent_id = Some(home_agent_id.to_string());
    });
}

/// L6++（2026-09-08，M4 sessions.delete/clear 的 forget 联动）：摘除项目
/// 归属两字段（title/血缘/manual 标记全部保留）。语义：
/// - 文件缺失 = no-op（delete 路径 meta 已随 delete_chat_log 一并删除）；
/// - 本就无归属 = no-op（不空写文件）；
/// - 有归属 = 读改写摘除（防 owner_of 的 sidecar 兜底把绑定「复活」）。
///
/// 返回是否实际摘除了归属。
pub fn clear_session_project(session_key: &str) -> bool {
    // 与 upsert_meta 同锁（check-then-write 原子性：并发写入不得插在
    // 判定与落盘之间）。
    let _guard = META_LOCK.lock();
    let Some(mut meta) = read_meta_full(session_key) else {
        return false;
    };
    if meta.project_id.is_none() && meta.project_path.is_none() {
        return false;
    }
    meta.project_id = None;
    meta.project_path = None;
    let path = meta_path(session_key);
    if let Err(e) = write_meta_file_atomic(&path, &meta) {
        tracing::warn!(
            "[chat_log] failed to clear session project {}: {}",
            path.display(),
            e
        );
        return false;
    }
    true
}

/// 会话「脱离父分支」（2026-10-20）：摘除 fork 血缘四字段（parent /
/// forked_at_turn / fork_reason / branch_summary），其余 meta（title /
/// project 归属 / manual 标记 / last_rewind / snooze / undelivered）全部
/// 保留，并置 `lineage_detached` 封印位（BUG-20261030-197：挡住 spawn 于
/// detach 之前的 in-flight 分支摘要迟到复活；write_session_parent 解除）。
/// 语义：
/// - meta 缺失 / 本就无血缘 = no-op 返 false（调用方诚实报「没有父分支」）；
/// - 有血缘 = 读改写摘除（META_LOCK 下 check-then-write 原子，同
///   clear_session_project）；
/// - 消息内容零改动——fork 时新会话 jsonl 本就是整段 VERBATIM 拷贝，脱离
///   只断 meta 派生视图（谱系树 / 祖先链 / Branch Context 注入 gate 只看
///   branch_summary，清空后下一轮自然停止）。
///
/// 返回是否实际摘除了血缘。
pub fn clear_session_lineage(session_key: &str) -> bool {
    let _guard = META_LOCK.lock();
    let Some(mut meta) = read_meta_full(session_key) else {
        return false;
    };
    if meta.parent.is_none()
        && meta.forked_at_turn.is_none()
        && meta.fork_reason.is_none()
        && meta.branch_summary.is_none()
    {
        return false;
    }
    meta.parent = None;
    meta.forked_at_turn = None;
    meta.fork_reason = None;
    meta.branch_summary = None;
    // BUG-20261030-197：封印位——spawn 于 detach 之前的分支摘要还在 LLM
    // 途中，落盘时若不挡，branch_summary 会被复活、Branch Context 恢复
    // 注入（detach 契约违约）。re-fork（write_session_parent）解除。
    meta.lineage_detached = true;
    let path = meta_path(session_key);
    if let Err(e) = write_meta_file_atomic(&path, &meta) {
        tracing::warn!(
            "[chat_log] failed to clear session lineage {}: {}",
            path.display(),
            e
        );
        return false;
    }
    true
}

/// Read the conversation title from the sidecar meta file, if present.
pub fn read_session_meta(session_key: &str) -> Option<String> {
    read_meta_full(session_key).and_then(|m| m.title)
}

/// （2026-09-11 真机日志） assistant 回复实时推送失败时 +1——会话没有
/// 活动 WS 连接（如恢复回复回到已断开的 ws-send 驱动端）时内容仍照常落盘
/// （chat_log 是真相源），本标记只承载「有未读」这一通知事实。
pub fn mark_undelivered_reply(session_key: &str) {
    upsert_meta(session_key, |m| {
        m.undelivered = m.undelivered.saturating_add(1);
    });
}

/// 前端拉取会话历史后清零未读标记。返回是否确实清掉了非零计数。
pub fn clear_undelivered_replies(session_key: &str) -> bool {
    // 与 upsert_meta 同锁（同 clear_session_project 的原子性理由）。
    let _guard = META_LOCK.lock();
    let Some(mut meta) = read_meta_full(session_key) else {
        return false;
    };
    if meta.undelivered == 0 {
        return false;
    }
    meta.undelivered = 0;
    let path = meta_path(session_key);
    if let Err(e) = write_meta_file_atomic(&path, &meta) {
        tracing::warn!(
            "[chat_log] failed to clear undelivered marker {}: {}",
            path.display(),
            e
        );
        return false;
    }
    true
}

/// （2026-10-18 snooze） 把会话暂停到 `until_rfc3339`（RFC3339，含时区）。
/// 幂等 upsert（重复 snooze = 改期，旧 note 一并覆盖）。
pub fn write_session_snooze(session_key: &str, until_rfc3339: &str, note: Option<&str>) {
    upsert_meta(session_key, |m| {
        m.snoozed_until = Some(until_rfc3339.to_string());
        m.snooze_note = note.map(|n| n.to_string());
    });
}

/// 摘除暂停标记（与 upsert_meta 同锁——check-then-write 原子性）。
/// 返回被摘除的 `(until, note)`；无标记/无 meta = `None`（不空写文件）；
/// 落盘失败也返回 `None`（BUG-20261028-122：写失败 = 标记仍在盘上，谎报
/// 「已摘除」会让 sweeper append 恢复行后下一轮 sweep 再来一遍——磁盘故障
/// 持续期间每 10s 刷一条重复恢复行。返 None 让 sweeper 跳过下轮重试、
/// unsnooze 臂回 unsnoozed:false 诚实）。
pub fn clear_session_snooze(session_key: &str) -> Option<(String, Option<String>)> {
    let _guard = META_LOCK.lock();
    let mut meta = read_meta_full(session_key)?;
    let until = meta.snoozed_until.take()?;
    let note = meta.snooze_note.take();
    let path = meta_path(session_key);
    if let Err(e) = write_meta_file_atomic(&path, &meta) {
        tracing::warn!(
            "[chat_log] failed to clear snooze {}: {}",
            path.display(),
            e
        );
        return None;
    }
    Some((until, note))
}

/// 扫描全部暂停中的会话，返回 `(safe_stem, until, note)`。`safe_stem`
/// 是 sanitize 后的 meta 文件名去 `.meta.json` 后缀（调用方按
/// `agent_main_session_{sid}` 前缀还原裸 sid，logs.rs 同款规则）。输出按
/// stem 排序——消费与条目顺序无关（每条独立处理），排序只为测试确定性。
pub fn snoozed_sessions() -> Vec<(String, String, Option<String>)> {
    let dir = singleton().sessions_log_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".meta.json") else {
            continue;
        };
        let Ok(data) = fs::read_to_string(&path) else {
            continue;
        };
        // BUG-20261025-44：损坏 meta 留痕（静默跳过 = 暂停中的会话永不唤醒
        // 且无迹可查）；跳过语义不变。同族口径见 read_meta_full。
        let meta = match serde_json::from_str::<SessionMeta>(&data) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("[chat_log] Corrupt meta file {}: {}", path.display(), e);
                continue;
            }
        };
        if let Some(until) = meta.snoozed_until {
            out.push((stem.to_string(), until, meta.snooze_note));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// 单读暂停标记（gate 同步分类点用）：`(until, note)`。无 meta /
/// 无标记 = `None`（热路径一次 stat 失败即走，不引入每消息可感开销）。
pub fn session_snoozed_until(session_key: &str) -> Option<(String, Option<String>)> {
    let meta = read_meta_full(session_key)?;
    Some((meta.snoozed_until?, meta.snooze_note))
}

// ---------------------------------------------------------------------------
// （2026-11-03 snooze 排队） 暂停期入站 pending sidecar
// ---------------------------------------------------------------------------

/// 暂停期 pending 队列上限。超限 = 诚实拒收（gate 回执），不挤掉旧条——
/// 挤掉等于丢消息，与「暂停期消息不丢」验收直接冲突。
pub const SESSION_PENDING_CAP: usize = 64;

/// 暂停期 pending sidecar 路径（`{safe_key}.pending`，与 log/meta 同族
/// 命名）。内容是 jsonl 行（每行一条序列化 `InboundMessage`），但**刻意
/// 不用 `.jsonl` 后缀**——boundary sidecar 的先例：session_logs 目录按
/// `*.jsonl` 扫描为会话，`.jsonl` 后缀会造出幻影会话条目。
/// pending sidecar 路径（写侧分派 + 定形内联，同 [`log_path`]：typed →
/// `home/chat_log.jsonl.pending`；存量/不分配档 → 全局平面 `{safe}.pending`）。
pub(crate) fn pending_path(session_key: &str) -> PathBuf {
    match ensure_record_shaping(session_key) {
        RecordRoot::SessionHome(home) => home.join(home_files::PENDING),
        RecordRoot::GlobalFlat => flat_pending_path(session_key),
    }
}

/// pending 双读候选（读侧零副作用）：树内 `chat_log.jsonl.pending` →
/// 全局平面 `{safe}.pending`。`.taking` 临时名由调用方按候选各派生
/// （with_extension 语义逐候选一致）。
pub(crate) fn pending_read_candidates(session_key: &str) -> Vec<PathBuf> {
    record_read_candidates(
        session_key,
        home_files::PENDING,
        &flat_pending_path(session_key),
    )
}

/// 暂停期入站消息排队：整行 serde 序列化追加到 pending sidecar。返回排队
/// 后的条数；超 [`SESSION_PENDING_CAP`] = `Err`（诚实拒收，gate 侧回执）。
/// 上限检查与追加非原子（并发双 append 可微越限）——软上限，微越限无害；
/// 强一致需要文件锁，排队语义不需要。
///
/// 存储前把裁决好的会话键烧入副本：gate 的键是 `route_message` 现裁的，
/// msg 自带 `session_key` 字段可能为空/未定，而 [`pending_sessions`] 与
/// 重放路径靠**行内** `session_key` 还原真实键（文件名 stem 是 sanitize
/// 有损形态，不可逆）。
pub fn append_session_pending(
    session_key: &str,
    msg: &nemesis_types::channel::InboundMessage,
) -> Result<usize, String> {
    let existing = session_pending_count(session_key);
    if existing >= SESSION_PENDING_CAP {
        return Err(format!(
            "暂停期排队已满（{SESSION_PENDING_CAP} 条上限），本条未接收"
        ));
    }
    let mut stamped = msg.clone();
    stamped.session_key = session_key.to_string();
    let line = serde_json::to_string(&stamped).map_err(|e| format!("pending 序列化失败: {e}"))?;
    let path = pending_path(session_key);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut f = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("pending 写入失败: {e}"))?;
    // 整行（含换行）单次 write_all（writeln! 两段写并发插段粘行，receipt
    // 016 同款）。逐条 repair_torn_tail 撤除（BUG-20261222-012，
    // write_chat_entry 同注：多写者热路径补尾竞态）。
    let mut buf = line;
    buf.push('\n');
    f.write_all(buf.as_bytes())
        .map_err(|e| format!("pending 写入失败: {e}"))?;
    Ok(existing + 1)
}

/// 取走全部 pending（唤醒重放单次消费）。原子性：先 rename 到 `.taking`
/// 临时名——并发 drain（unsnooze 与 sweeper 唤醒同刻竞态）只有一方成功，
/// 防双投；读临时名后删除。删除失败 warn 照常返回（重复投递可容忍，丢
/// 消息不可）。崩溃残留恢复臂：rename 后、删除前进程终止会留 `.taking`，
/// 下一次 take 优先收走它（Windows rename 不覆盖已存在目标，先收残留是
/// 顺序必需）；残留臂的并发双读理论可双投（残留只在崩溃后出现），接受。
/// 「下一次 take」的触发保证 = [`pending_sessions`] 把 `.taking` 纳入扫描
/// 名单（BUG-20261112-119）——web 侧 drain_orphan_pending 每 10s 依它
/// 补投，否则标记已摘的会话再无 take 机会（残留永久滞留）。
pub fn take_session_pending(session_key: &str) -> Vec<nemesis_types::channel::InboundMessage> {
    // lenient 双读 take（拍板 4）：按候选序逐根尝试收走（pending 文件只
    // 会存在于其中一根——写入侧经分派单点落盘），`.taking` 残留同理逐根
    // 优先收（BUG-20261112-119 纪律保持）。
    for path in pending_read_candidates(session_key) {
        let tmp = path.with_extension("taking");
        let src = if tmp.exists() {
            tmp.clone()
        } else {
            if !path.exists() {
                continue;
            }
            if fs::rename(&path, &tmp).is_err() {
                continue; // 并发方已取走
            }
            tmp.clone()
        };
        let mut rows = Vec::new();
        // 撕裂尾安全读（BUG-20261123-015）：pending take 同防线，坏尾行
        // 走下方「行损坏跳过」分支。
        match nemesis_utils::file::read_lossy_to_string(&src) {
            Ok(data) => {
                for l in data.lines() {
                    match serde_json::from_str::<nemesis_types::channel::InboundMessage>(l) {
                        Ok(m) => rows.push(m),
                        Err(e) => {
                            tracing::warn!("[chat_log] pending 行损坏跳过 {}: {e}", src.display())
                        }
                    }
                }
            }
            Err(e) => tracing::warn!("[chat_log] pending 读取失败 {}: {e}", src.display()),
        }
        if let Err(e) = fs::remove_file(&src) {
            tracing::warn!("[chat_log] pending 删除失败 {}: {e}", src.display());
        }
        return rows;
    }
    Vec::new()
}

/// 当前 pending 条数（列表投影/测试用）。读不到文件 = 0。
pub fn session_pending_count(session_key: &str) -> usize {
    // lenient 双读：取首个存在候选（写入侧分派单点保证 pending 只在
    // 一根在场——存量判定闸保证 typed 会话不可能另有平面残留）。
    let Some(path) = first_existing_file(&pending_read_candidates(session_key)) else {
        return 0;
    };
    // 撕裂尾安全读（BUG-20261123-015）：坏尾行不毒化计数；且计数口径 =
    // 可投递消息数（与 take_session_pending 同 parse 闸）——撕裂残行
    // parse 失败不计入，徽标显示与 CAP 闸不虚报。
    match nemesis_utils::file::read_lossy_to_string(&path) {
        Ok(data) => data
            .lines()
            .filter(|l| serde_json::from_str::<nemesis_types::channel::InboundMessage>(l).is_ok())
            .count(),
        Err(_) => 0,
    }
}

/// 列出全部有 pending 残留的会话键（读**首行**行内 `session_key` 还原
/// 真实键——文件名 stem 是 sanitize 有损形态不可逆；写入侧
/// [`append_session_pending`] 烧入裁决键保证本函数可靠）。空文件/坏首行
/// 跳过（warn 留痕）。输出按键排序去重（read_dir 顺序是平台实现细节，
/// 消费与顺序无关，排序只为测试确定性）。
///
/// BUG-20261112-119：扫描面同时含 `.taking`（[`take_session_pending`]
/// rename 后、删除前进程终止的崩溃残留，同格式同首行键还原）。不扫它
/// 则滞留兜底（web drain_orphan_pending，每 10s）对这种残留失明——唤醒
/// 流程（snooze 标记已摘）与兜底扫描都没有下一个 take，注释假设的
/// 「下一次 take 优先收走它」永远不会发生，暂停期排队消息静默永久滞留。
///
/// v3 批次 1 读侧聚合：全局平面位 + 八类型根 home 树内固定名双源并扫
/// （树内 `.taking` 形态 = `with_extension` 变体 `chat_log.jsonl.taking`，
/// 与平面位 `{safe}.taking` 命名机制不同——写侧机制决定）。
pub fn pending_sessions() -> Vec<String> {
    let mut out = pending_sessions_flat();
    out.extend(pending_sessions_in_homes());
    out.sort();
    out.dedup();
    out
}

/// 全局平面位 pending 扫描（原 [`pending_sessions`] 主体）。
fn pending_sessions_flat() -> Vec<String> {
    let dir = singleton().sessions_log_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str());
        if ext != Some("pending") && ext != Some("taking") {
            continue;
        }
        // A3 族排除（msg_class 单轨 §10-8）：`.iqueue.taking` /
        // `.notices.taking` 的扩展名也是 `taking`——裸 `.taking` 才是
        // 本族（pending）残留；带 A3 族后缀的 stem 归各自扫描器。
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str())
            && (stem.ends_with(".iqueue") || stem.ends_with(".notices"))
        {
            continue;
        }
        if let Some(k) = sidecar_first_line_session_key(&path) {
            out.push(k);
        }
    }
    out
}

/// home 树内 pending 扫描（批次 1 读侧聚合）。
fn pending_sessions_in_homes() -> Vec<String> {
    let names = [
        home_files::PENDING.to_string(),
        // take_session_pending 的 `.taking` 临时名（with_extension 变体）。
        "chat_log.jsonl.taking".to_string(),
    ];
    sidecar_sessions_in_homes(&names)
}

/// 侧车首行会话键还原（撕裂尾安全读 BUG-20261123-015：只取首行也整读
/// ——坏尾行不让首行 session_key 还原陪葬；行格式统一带 `session_key`
/// 字段——InboundMessage 自带 / PersistedNotice 包络，按 Value 抠键）。
fn sidecar_first_line_session_key(path: &std::path::Path) -> Option<String> {
    let Ok(data) = nemesis_utils::file::read_lossy_to_string(path) else {
        return None;
    };
    let Some(first) = data.lines().find(|l| !l.trim().is_empty()) else {
        return None; // 空文件
    };
    match serde_json::from_str::<serde_json::Value>(first) {
        Ok(v) => v
            .get("session_key")
            .and_then(|s| s.as_str())
            .filter(|k| !k.is_empty())
            .map(|k| k.to_string()),
        Err(e) => {
            tracing::warn!("[chat_log] 侧车首行损坏 {}: {e}", path.display());
            None
        }
    }
}

/// home 树内侧车扫描内核（批次 1 读侧聚合）：遍历八类型根全部 home，
/// 文件名精确命中 `names` 的侧车文件逐一还原首行会话键。
fn sidecar_sessions_in_homes(names: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    walk_session_homes(|home| {
        let Ok(entries) = fs::read_dir(home) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match path.file_name().and_then(|s| s.to_str()) {
                Some(name) if names.iter().any(|n| name == n) => {}
                _ => continue,
            }
            if let Some(k) = sidecar_first_line_session_key(&path) {
                out.push(k);
            }
        }
    });
    out
}

/// 删除 pending sidecar（含 `.taking` 临时名残留）。会话删除级联清理；
/// 无文件时 no-op。双根全删（删除级联必须彻底：typed 与平面位都不留）。
pub(crate) fn delete_session_pending(session_key: &str) {
    for path in pending_read_candidates(session_key) {
        if let Err(e) = nemesis_utils::fsutil::remove_file_retry(&path) {
            tracing::warn!("[chat_log] Failed to delete {}: {}", path.display(), e);
        }
        let tmp = path.with_extension("taking");
        if tmp.exists()
            && let Err(e) = nemesis_utils::fsutil::remove_file_retry(&tmp)
        {
            tracing::warn!("[chat_log] Failed to delete {}: {}", tmp.display(), e);
        }
    }
}

// ---------------------------------------------------------------------------
// A3（msg_class 单轨 §10-8，2026-11-21 拍板）：busy 指令队列 + 通告 stash
// 写穿侧车——三持有区持久化（snooze pending 之上补齐其余两区），进程重启
// 零丢失。设计同 pending sidecar 家族：
//   - 后缀刻意避开 `.jsonl`（session_logs 按 *.jsonl 扫描为会话，防幻影
//     会话条目）；
//   - **镜像写**（tmp + rename 覆盖）而非追加——持有区是「有界活状态」
//     （容量帽 + 丢最旧），镜像 = 盘上状态恒等于内存状态，无追加式漂移；
//     rename 覆盖是目录内原子操作，崩溃窗口 = 旧镜像或新镜像二选一，
//     不存在半行；
//   - hydrate/补投走 take-first（rename 收走 → 注入 → 失败回写），与
//     [`take_session_pending`] 的 `.taking` 崩溃残留臂同型。
// ---------------------------------------------------------------------------

/// busy 指令队列侧车路径（写侧分派 + 定形内联：typed →
/// `home/chat_log.jsonl.iqueue`；存量/不分配档 → 全局平面 `{safe}.iqueue`）。
pub(crate) fn instruction_queue_path(session_key: &str) -> PathBuf {
    match ensure_record_shaping(session_key) {
        RecordRoot::SessionHome(home) => home.join(home_files::IQUEUE),
        RecordRoot::GlobalFlat => flat_iqueue_path(session_key),
    }
}

/// 通告 stash 侧车路径（写侧分派 + 定形内联，同上）。
pub(crate) fn notices_stash_path(session_key: &str) -> PathBuf {
    match ensure_record_shaping(session_key) {
        RecordRoot::SessionHome(home) => home.join(home_files::NOTICES),
        RecordRoot::GlobalFlat => flat_notices_path(session_key),
    }
}

/// 镜像写通用内核：内容写 `{path}.mirror.tmp` 后 rename 覆盖目标（同目录
/// rename 是原子替换；崩溃窗口留下的是完整旧镜像或完整新镜像）。tmp 名
/// **追加后缀而非替换扩展**——三族侧车（pending/iqueue/notices）同会话
/// 并存，`with_extension` 会把 `.iqueue` 换掉造成跨族撞名。空内容 = 目标
/// 存在则删（镜像语义：内存空 = 盘上空）。写失败 = 响亮 warn 不炸调用
/// 方（闸门热路径；丢持久性有内存态顶住，重启后该条丢失 = A3 至少一次
/// 语义的诚实降级）。
pub(crate) fn mirror_write(path: &PathBuf, lines: &[String]) {
    let tmp = with_appended_suffix(path, ".mirror.tmp");
    if lines.is_empty() {
        if path.exists()
            && let Err(e) = nemesis_utils::fsutil::remove_file_retry(path)
        {
            tracing::warn!("[chat_log] 镜像删除失败 {}: {}", path.display(), e);
        }
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let write = || -> Result<(), String> {
        let mut f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| format!("镜像 tmp 写入失败: {e}"))?;
        for l in lines {
            writeln!(f, "{l}").map_err(|e| format!("镜像行写入失败: {e}"))?;
        }
        f.sync_all().map_err(|e| format!("镜像 sync 失败: {e}"))?;
        fs::rename(&tmp, path).map_err(|e| format!("镜像 rename 失败: {e}"))?;
        Ok(())
    };
    if let Err(e) = write() {
        tracing::warn!("[chat_log] A3 镜像写失败 {}: {}", path.display(), e);
        let _ = fs::remove_file(&tmp);
    }
}

/// 镜像读通用内核：读全部非空行逐条解析，坏行 warn 跳过（不炸整文件）。
/// 撕裂尾安全读（BUG-20261123-015）：坏尾行降级为 U+FFFD → 该行 parse
/// 失败走下方坏行分支，前缀行保全。
fn mirror_read<T: serde::de::DeserializeOwned>(path: &Path) -> Vec<T> {
    let Ok(data) = nemesis_utils::file::read_lossy_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for l in data.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<T>(l) {
            Ok(v) => out.push(v),
            Err(e) => tracing::warn!("[chat_log] 侧车行损坏跳过 {}: {e}", path.display()),
        }
    }
    out
}

/// take 通用内核（hydrate/补投单次消费）：目标在则 rename 到
/// `{path}.taking` 族临时名（追加后缀不换扩展——三族侧车 tmp 撞名防护，
/// 见 [`mirror_write`]；并发双 take 只有一方成功）、读临时名、删除。
/// 崩溃残留（rename 后删除前终止）由扫描器把 `{stem}.{own}.taking` 纳入
/// 名单（与 pending 同纪律）。
fn mirror_take_raw(path: &PathBuf) -> Option<String> {
    let tmp = with_appended_suffix(path, ".taking");
    let src = if tmp.exists() {
        tmp.clone()
    } else {
        if !path.exists() {
            return None;
        }
        if fs::rename(path, &tmp).is_err() {
            return None; // 并发方已取走
        }
        tmp.clone()
    };
    // 撕裂尾安全读（BUG-20261123-015）：take 读侧同防线（收走的侧车
    // 文件含坏尾行时前缀行仍可逐行解析）。
    let data = nemesis_utils::file::read_lossy_to_string(&src).ok();
    if let Err(e) = fs::remove_file(&src) {
        tracing::warn!("[chat_log] 侧车 take 删除失败 {}: {}", src.display(), e);
    }
    data
}

/// 指令队列镜像读（hydrate 用）：每条经 [`legacy 改判`] 由调用方处理，
/// 本层只管字节。
pub fn read_instruction_queue(session_key: &str) -> Vec<nemesis_types::channel::InboundMessage> {
    mirror_read(&instruction_queue_path(session_key))
}

/// 指令队列整文件收走（hydrate take-first）。等价于
/// [`take_session_pending`] 的两段式（rename → 读 → 删）。
pub fn take_instruction_queue(session_key: &str) -> Vec<nemesis_types::channel::InboundMessage> {
    match mirror_take_raw(&instruction_queue_path(session_key)) {
        Some(data) => {
            let mut out = Vec::new();
            for l in data.lines().filter(|l| !l.trim().is_empty()) {
                match serde_json::from_str::<nemesis_types::channel::InboundMessage>(l) {
                    Ok(mut m) => {
                        // 旧格式改判（§10-7）：无 class 条目按章/标记改判，
                        // 退役生产者残留（Drop）诚实跳过。
                        match m.legacy_class_coerce() {
                            nemesis_types::channel::LegacyVerdict::Drop => {
                                tracing::warn!(
                                    "[chat_log] 旧格式指令条目无合法语义章，hydrate 丢弃: {session_key}"
                                );
                            }
                            _ => out.push(m),
                        }
                    }
                    Err(e) => tracing::warn!("[chat_log] iqueue 行损坏跳过: {e}"),
                }
            }
            out
        }
        None => Vec::new(),
    }
}

/// 指令队列镜像写回（hydrate 注入失败臂的余量回写——与 snooze 重放
/// 写回同纪律：不丢，等下轮重试）。pub 供 web sweeper 用。
pub fn restore_instruction_queue(
    session_key: &str,
    msgs: &[nemesis_types::channel::InboundMessage],
) {
    let lines: Vec<String> = msgs
        .iter()
        .filter_map(|m| serde_json::to_string(m).ok())
        .collect();
    mirror_write(&instruction_queue_path(session_key), &lines);
}

/// 通告 stash 镜像读（hydrate 用）。行格式 =
/// [`crate::inbox::PersistedNotice`]（session_key 包络 + NoticeEntry）。
pub fn read_notice_stash(session_key: &str) -> Vec<crate::inbox::PersistedNotice> {
    mirror_read(&notices_stash_path(session_key))
}

/// 通告 stash 整文件收走（hydrate take-first）。行格式 =
/// [`crate::inbox::PersistedNotice`]（session_key 包络 + NoticeEntry）。
pub fn take_notice_stash(session_key: &str) -> Vec<crate::inbox::PersistedNotice> {
    match mirror_take_raw(&notices_stash_path(session_key)) {
        Some(data) => {
            let mut out = Vec::new();
            for l in data.lines().filter(|l| !l.trim().is_empty()) {
                match serde_json::from_str::<crate::inbox::PersistedNotice>(l) {
                    Ok(v) => out.push(v),
                    Err(e) => tracing::warn!("[chat_log] notices 行损坏跳过: {e}"),
                }
            }
            out
        }
        None => Vec::new(),
    }
}

/// 通告 stash 镜像写回（hydrate 注入失败臂余量回写）。
pub fn restore_notice_stash(session_key: &str, entries: &[crate::inbox::PersistedNotice]) {
    let lines: Vec<String> = entries
        .iter()
        .filter_map(|e| serde_json::to_string(e).ok())
        .collect();
    mirror_write(&notices_stash_path(session_key), &lines);
}

/// 列出全部有指令队列侧车残留的会话键（含 `.taking` 崩溃残留——
/// rename 后删除前终止的窗口，与 [`pending_sessions`] 同纪律）。输出按
/// 键排序去重。删除级联自 BUG-20261219-030 起认领全局平面位
/// （[`void_a3_at`]：软删在不可逆线后、硬删收尾）；本扫描器 + sweeper 的
/// 「会话已删 = 作废」臂仍是兜底——在世写入器在作废之后重写镜像、或作废
/// 失败的残留由它收敛（与 drain_orphan_pending 同型）。
/// v3 批次 1：双源并扫（全局平面 + home 树内固定名）。
pub fn instruction_queue_sessions() -> Vec<String> {
    let mut out = sidecar_sessions(&["iqueue", "taking"], "iqueue");
    out.extend(sidecar_sessions_in_homes(&[
        home_files::IQUEUE.to_string(),
        format!("{}.taking", home_files::IQUEUE),
    ]));
    out.sort();
    out.dedup();
    out
}

/// 列出全部有通告 stash 侧车残留的会话键（含崩溃残留，同上）。
pub fn notice_stash_sessions() -> Vec<String> {
    let mut out = sidecar_sessions(&["notices", "taking"], "notices");
    out.extend(sidecar_sessions_in_homes(&[
        home_files::NOTICES.to_string(),
        format!("{}.taking", home_files::NOTICES),
    ]));
    out.sort();
    out.dedup();
    out
}

/// 侧车会话键扫描内核（全局平面位）：sessions_log_dir 里枚举指定扩展名 +
/// `.taking` 残留（文件名形如 `{stem}.{sidecar}.taking` 或 `{stem}.taking`
/// ——后者无法区分归属（pending/iqueue/notices 三族共用 `.taking` 后缀），
/// 按 `own` 扩展名的 stem 端序优先识别：只认 `{stem}.{own}.taking` 形态，
/// 裸 `.taking` 归 pending 扫描器所有）。首行解析还原真实会话键（树内
/// 双源扫描见 [`sidecar_sessions_in_homes`]）。
fn sidecar_sessions(exts: &[&str], own: &str) -> Vec<String> {
    let dir = singleton().sessions_log_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str());
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let matched = exts.iter().any(|e| Some(*e) == ext)
            && (ext == Some(own) || stem.ends_with(&format!(".{own}")));
        if !matched {
            continue;
        }
        if let Some(k) = sidecar_first_line_session_key(&path) {
            out.push(k);
        }
    }
    out.sort();
    out.dedup();
    out
}

/// session PR：聚合会话内全部 `file_changes`（assistant 行 meta 的
/// 去重路径清单，按首次出现序）。分支对比视图的文件清单真相源——前端
/// 拿清单逐文件调 `sessions.file_diff` 展示 unified diff。
pub fn session_file_changes(session_key: &str) -> Vec<String> {
    // BUG-20261106-002：全量读者契约是 `usize::MAX`（无驱逐滑窗）——此前传
    // 100_000 会触发 whole_log 旗标但仍在 >limit 时从头驱逐，超 10 万行会话
    // 最旧的 assistant 行 file_changes 被静默漏聚合（分支对比文件清单缺头部）。
    let (rows, _, _, _) = read_chat_log(session_key, usize::MAX, None);
    let mut out: Vec<String> = Vec::new();
    for row in &rows {
        if row["role"].as_str() != Some("assistant") {
            continue;
        }
        let Some(changes) = row["file_changes"].as_array() else {
            continue;
        };
        for c in changes {
            if let Some(p) = c["path"].as_str()
                && !out.iter().any(|e| e == p)
            {
                out.push(p.to_string());
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 会话级全部放行（2026-10-24 长任务无人值守计划）：sidecar 持久位
// ---------------------------------------------------------------------------

/// 写会话级全部放行的 sidecar 持久位（WSAPI set 的持久半边；运行态内存半边
/// 在 `nemesis_security::SessionAllowAllState`，由 handler 双写）。
///
/// - enabled=true：记 `allow_all=true` + `allow_all_since=since` +
///   `session_key`（真实键随行烧入——hydrate 靠它，文件名 stem 是 sanitize
///   有损形态）。`since` 由调用方传入（内存态 `set()` 的返回值——单一真相，
///   两半边不各打各的时间戳）；空串回落现在（防御性，正常调用不触发）。
/// - enabled=false：摘除 `allow_all`/`allow_all_since`（关闭即回默认，不留
///   陈旧真值；`session_key` 字段保留无害）。无 meta / 本就没开 = no-op
///   返 `Ok`（同 clear_session_snooze 姿态）。
///
/// 返回 `Err` = 持久化失败（2026-10-24 R1）：磁盘半边与本意不一致——调用方
/// （WSAPI handler）必须诚实响应（`persisted:false` + warning），不得静默
/// 当成功。写路径走 [`write_meta_file_atomic`] 原子替换，不再直写。
pub fn write_session_allow_all(
    session_key: &str,
    enabled: bool,
    since: &str,
) -> Result<(), String> {
    if enabled {
        let since = if since.is_empty() {
            Local::now().to_rfc3339()
        } else {
            since.to_string()
        };
        return upsert_meta_result(session_key, |m| {
            m.allow_all = true;
            m.allow_all_since = Some(since);
            m.session_key = Some(session_key.to_string());
        });
    }
    // 关 = 摘除（与 upsert_meta 同锁——check-then-write 原子性）。
    let _guard = META_LOCK.lock();
    let Some(mut meta) = read_meta_full(session_key) else {
        return Ok(());
    };
    if !meta.allow_all {
        return Ok(());
    }
    meta.allow_all = false;
    meta.allow_all_since = None;
    write_meta_file_atomic(&meta_path(session_key), &meta)
}

/// 读会话级全部放行持久位 `(enabled, since)`；无 meta / 未记 = `None`。
pub fn read_session_allow_all(session_key: &str) -> Option<(bool, String)> {
    let meta = read_meta_full(session_key)?;
    Some((meta.allow_all, meta.allow_all_since.unwrap_or_default()))
}

/// hydrate 扫描：全部 meta 中 `allow_all=true` 的 `(session_key, since)`
/// 列表（真实会话键来自 meta 内烧入的 `session_key` 字段；缺字段/空键的
/// 条目防御性跳过——旧形态不可能有 allow_all，此臂只兜手工改盘）。输出按
/// 会话键排序（read_dir 顺序是平台实现细节，消费与顺序无关，排序只为
/// 测试确定性）。
pub fn allow_all_sessions() -> Vec<(String, String)> {
    let dir = singleton().sessions_log_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .ends_with(".meta.json")
        {
            continue;
        }
        let Ok(data) = fs::read_to_string(&path) else {
            continue;
        };
        // BUG-20261025-44：损坏 meta 留痕（静默跳过 = 放行状态 hydrate 静默
        // 失效且无迹可查——fail-safe 但不可观测）；跳过语义不变。同族口径
        // 见 read_meta_full。
        let meta = match serde_json::from_str::<SessionMeta>(&data) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("[chat_log] Corrupt meta file {}: {}", path.display(), e);
                continue;
            }
        };
        if meta.allow_all
            && let Some(key) = meta.session_key
            && !key.is_empty()
        {
            out.push((key, meta.allow_all_since.unwrap_or_default()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Read the full sidecar meta by session key. `None` when absent/unparsable.
fn read_meta_full(session_key: &str) -> Option<SessionMeta> {
    let path = meta_path(session_key);
    let data = fs::read_to_string(&path).ok()?;
    match serde_json::from_str::<SessionMeta>(&data) {
        Ok(m) => Some(m),
        Err(e) => {
            // BUG-20261025-44：损坏 meta 不再静默当 None——upsert 路径会以
            // 空基线重写、静默抹掉 title/血缘/项目归属/allow_all 全部字段，
            // 损坏必须留痕（与 auth.json / 分享注册表 / checkpoint 镜像同族
            // 口径；上方 upsert_meta_result 注释声称的 "warn-and-continue
            // posture" 由此才真正成立）。跳过语义不变。
            tracing::warn!("[chat_log] Corrupt meta file {}: {}", path.display(), e);
            None
        }
    }
}

/// read the full sidecar meta (title + fork lineage). `None` when the
/// file is absent or unparsable. Legacy files (`{"title": ...}` only)
/// deserialize with lineage fields `None` (compatible read).
pub fn read_session_meta_full(session_key: &str) -> Option<SessionMeta> {
    read_meta_full(session_key)
}

/// full sidecar meta (`{safe_key}.meta.json`). All fields optional —
/// pre-E4 files carry only `title`; serde defaults keep them compatible.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SessionMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Source session key this session was forked from (fork_session writes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Turn boundary the fork was taken at (user-turn count kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_at_turn: Option<usize>,
    /// 用户手动命名过（rename / 建会话显式标题）——自动标题永不覆盖。
    #[serde(default, skip_serializing_if = "is_false")]
    pub title_manual: bool,
    /// L6++：项目归属（创建项目会话时烧入，不可变；None = 对话组）。
    /// 真相源 = 本 sidecar；`StoredSession` 的同名字段只是缓存镜像。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// L6++：canonical 项目目录绝对路径（与 project_id 同批写入）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    /// （2026-09-11 真机日志） 实时推送失败（会话无活动连接，如崩溃恢复
    /// 回复回到已断开的驱动端）的 assistant 消息条数。前端拉取历史后经
    /// `sessions.mark_delivered` 清零。0 不落盘，兼容旧文件形态。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub undelivered: u32,
    /// 分叉缘由（fork_session 时的一段说明文字；None = 旧分叉无
    /// 记录，谱系视图回退显示「fork」）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_reason: Option<String>,
    /// 最近一次消息级回退的谱系记录（回退也是谱系事件；只记最近
    /// 一次）。None = 本会话从未回退过。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_rewind: Option<RewindLineage>,
    /// 分支摘要（fork/rewind 丢弃后缀 ≥3 turn 时由小模型生成的
    /// 结构化前情提要（compact 七节 schema）；新会话首轮 build_messages 注入）。None = 无摘要
    /// （未达阈值 / 小模型未配置——诚实跳过）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_summary: Option<String>,
    /// BUG-20261030-197：本会话已「脱离父分支」（sessions.detach →
    /// clear_session_lineage）。true = 迟到的分支摘要后台写不再落盘——
    /// detach 契约「Branch Context 停止注入」不被 spawn 于 detach 之前的
    /// in-flight 摘要（LLM 往返数秒后落盘）复活击穿；re-fork
    /// （write_session_parent 重新上血缘）解除封印。
    #[serde(default, skip_serializing_if = "is_false")]
    pub lineage_detached: bool,
    /// （2026-10-18 snooze） 会话暂停到点（RFC3339，含时区）。None =
    /// 未暂停。到期由 gateway 的 snooze sweeper 摘除标记并注入恢复 system
    /// 行；期间消息照常处理（snooze 只是 UI 标记 + 到期唤醒语义，不拦截
    /// 入站消息）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snoozed_until: Option<String>,
    /// 暂停备注（用户可选说明，唤醒注入行尾追加；None = 无）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snooze_note: Option<String>,
    /// P6-R4（预留）：会话首绑 principal（`{channel}/{sender_id}`，映射
    /// 单一真相源 `nemesis_types::channel::principal_for_channel`）。只写
    /// 不读——多租户闸不做，消费方出现前任何代码不得据它分叉行为。
    /// None = 未绑定（cron/heartbeat/system 等无主体来源，或旧文件）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<String>,
    /// 会话级全部放行（2026-10-24 长任务无人值守计划）：true = 本会话的
    /// 安全审批卡全自动放行（含 CRITICAL 与 ziwei force 卡；硬 deny / estop
    /// 不受影响）。持久真相源 = 本字段；gateway 的 SessionAllowAllState 是
    /// 运行期镜像（启动 hydrate 回载）。无 TTL 无自动关闭（用户裁决）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_all: bool,
    /// 放行开启时刻（RFC3339 本地时区；前端「自 HH:MM 放行中」+ hydrate 种
    /// SessionAllowAllState 的 since）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_all_since: Option<String>,
    /// 真实会话键（写 allow_all 时随行烧入——文件名 stem 是 sanitize 后的
    /// 有损形态还原不了，hydrate 直接读本字段）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    /// （2026-11-01） 会话执行统计（聚合器累加，节流落盘；重启读回
    /// 不归零）。全零不落盘，兼容旧文件形态。
    #[serde(default, skip_serializing_if = "is_default_exec_stats")]
    pub stats: SessionExecStats,
    /// 会话资产区绑定（2026-11-12）：`agents/<home_agent_id>/home` 是本会话
    /// 专属资产区（plans/uploads/images/memory_vector 落点）。分配点 =
    /// sessions.create / 首条消息惰性兜底；fork 产物 = 源会话 home 整树
    /// 复制后的新 id（copy-on-fork）。None = 未绑定（存量会话 lenient，
    /// 资产落全局旧位置，行为零变化）。消费方 = `session_home::resolve_`
    /// 系（单一解析点）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_agent_id: Option<String>,
    /// v3 全体会话目录类型段（2026-11-28 计划批次 0）：会话 home 的类型段
    /// （`agents/{类型}/{id}/home`，值域 =
    /// `nemesis_path::session_kind::TYPE_SEGMENTS` 八值）。定形纪律：只在
    /// 记录面首次物化时随分配写入（写侧接线在批次 1/2）——惰性分配对已有
    /// 平面 jsonl 的存量会话只补资产 home、**不写本字段**（写了 = 违反拍板
    /// 4 存量原地；同时是自决新①「存量标记」的判据来源）。None = 存量
    /// 绑定（扁平位）或未绑定——记录面维持全局平面旧位置。读侧白名单
    /// 过滤（`nemesis_path::session_kind::is_valid_type_segment`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_type: Option<String>,
}

/// （2026-11-01） 会话执行统计（session sidecar meta 的 `stats` 字段）。
/// 计数语义：tool_calls=工具调用发起数；tool_failures=执行失败数；
/// retries=LLM 瞬态错误重试次数；validation_failures=args 校验失败回灌次数；
/// compactions=上下文压缩成功次数（auto+manual）；approvals_*=审批卡
/// 产生/批准/未批准（denied、超时、孤儿清理都归「未批准」）。
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SessionExecStats {
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tool_calls: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub tool_failures: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub retries: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub validation_failures: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub compactions: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub approvals_total: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub approvals_approved: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub approvals_denied: u64,
}

impl SessionExecStats {
    /// 增量合并（聚合器 flush 载荷应用；逐字段饱和加，防溢出）。
    pub fn add(&mut self, delta: &Self) {
        self.tool_calls = self.tool_calls.saturating_add(delta.tool_calls);
        self.tool_failures = self.tool_failures.saturating_add(delta.tool_failures);
        self.retries = self.retries.saturating_add(delta.retries);
        self.validation_failures = self
            .validation_failures
            .saturating_add(delta.validation_failures);
        self.compactions = self.compactions.saturating_add(delta.compactions);
        self.approvals_total = self.approvals_total.saturating_add(delta.approvals_total);
        self.approvals_approved = self
            .approvals_approved
            .saturating_add(delta.approvals_approved);
        self.approvals_denied = self.approvals_denied.saturating_add(delta.approvals_denied);
    }

    /// 是否有任一非零字段（全零 = 无需落盘）。
    pub fn is_zero(&self) -> bool {
        *self == SessionExecStats::default()
    }
}

/// `skip_serializing_if` 助手（全零 stats 不落盘，兼容旧文件形态）。
fn is_default_exec_stats(s: &SessionExecStats) -> bool {
    s.is_zero()
}

/// `skip_serializing_if` 助手（0 不落盘）。
fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// （2026-11-01） 会话执行统计累加（聚合器节流调用的唯一写入口）。
/// 读 meta（缺省 Default）→ 闭包改 stats → 原子替换，与
/// `write_session_project` 同款模式（META_LOCK 互斥 + upsert 语义）。
pub fn update_session_stats(session_key: &str, f: impl FnOnce(&mut SessionExecStats)) {
    upsert_meta(session_key, |m| f(&mut m.stats));
}

/// （2026-11-01） 读会话执行统计（meta 缺失/字段缺席 = Default）。
pub fn read_session_stats(session_key: &str) -> SessionExecStats {
    read_meta_full(session_key)
        .map(|m| m.stats)
        .unwrap_or_default()
}

/// 一次消息级回退的谱系记录（`last_rewind` 的载荷）。
/// `dropped_rows == 0`（末尾 no-op 回退）不落盘——回退未发生时没有谱系
/// 事实可记（rewind 侧 no-op 路径本就不调用写入）。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct RewindLineage {
    /// 回退锚定的行 index（`rewind_to_message` 的入参）。
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub at_index: usize,
    /// 被截掉的 jsonl 行数。
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub dropped_rows: usize,
    /// 被截掉的完整 user 轮数（rows → turn 换算后）。
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub dropped_turns: usize,
    /// 回退发生时间（RFC3339 本地时区，与 chat_log 行时间戳同形）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ts: String,
}

/// `skip_serializing_if` 助手（0 不落盘，兼容旧文件形态）。
fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

/// `skip_serializing_if` 助手（0 不落盘）。
fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// `skip_serializing_if` 助手（false 不落盘，兼容旧文件形态）。
fn is_false(b: &bool) -> bool {
    !*b
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod continuation_gate_tests;

// ---------------------------------------------------------------------------
// boundary events (round-5 fix: sidecar file)
// ---------------------------------------------------------------------------

/// Resolve the boundary-events SIDECAR path.
///
/// Round-5 review fix: boundary events used to be interleaved into the
/// message jsonl — which skewed `read_chat_log` pagination counts (total
/// counted boundary lines, pages underfilled or came back empty with
/// has_more=true), made every NEW session's first line a `turn_start` row
/// (blank title/preview in the Dashboard session list, which reads
/// `lines[0]["content"]`), and rendered empty bubbles in raw readers
/// (`logs.rs` session_detail / scan_session_logs bypass read_chat_log).
/// A separate file fixes all of them at the storage layer. Deliberately NOT
/// inside `session_logs/`: that dir is scanned for `*.jsonl` as sessions —
/// a sidecar there would appear as a phantom session.
///
/// v3 批次 1：写侧分派 + 定形内联（同 [`log_path`]）。typed 会话 →
/// `home/boundary.jsonl`（树内固定名）；存量/不分配档 → 全局平面旧位
/// `logs/boundary/{safe}.jsonl`。
pub(crate) fn boundary_path(session_key: &str) -> PathBuf {
    match ensure_record_shaping(session_key) {
        RecordRoot::SessionHome(home) => home.join(home_files::BOUNDARY),
        RecordRoot::GlobalFlat => flat_boundary_path(session_key),
    }
}

/// Append a turn/step boundary event to the session's boundary sidecar.
/// Lightweight durable markers for replay/audit: `turn_start` / `turn_end`
/// (with a reason) / `llm_request` (model + token estimate) /
/// `steer_injected`. Never contains message bodies.
pub fn append_boundary_event(session_key: &str, kind: &str, detail: &str) {
    let path = boundary_path(session_key);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut file = match OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!(
                "[chat_log] boundary event open failed {}: {}",
                path.display(),
                e
            );
            return;
        }
    };
    // 逐条 repair_torn_tail 撤除（BUG-20261222-012，write_chat_entry 同注）。
    let entry = serde_json::json!({
        "role": "boundary",
        "event": kind,
        "detail": detail,
        "timestamp": Local::now().to_rfc3339(),
    });
    // R100（BUG-20261025-25）：与 write_chat_entry 同一行原子性理由——
    // 整行含换行单次 write_all，boundary 侧车并发写不撕行。
    if let Ok(line) = serde_json::to_string(&entry) {
        let mut buf = line;
        buf.push('\n');
        // 写失败与 open 失败同款可见（BUG 2026-10-29 横扫角度 A）：侧车是
        // 重放/审计的轻量证据面，丢行不允许无痕。
        if let Err(e) = file.write_all(buf.as_bytes()) {
            tracing::warn!(
                "[chat_log] boundary event write failed {}: {}",
                path.display(),
                e
            );
        }
    }
}

// ---------------------------------------------------------------------------
// SAN-01/D4 启动迁移：旧「只替换 `:`」映射产生的嵌套目录平化
// ---------------------------------------------------------------------------

/// 把 `sessions_log_dir` / `boundary_events_dir` 下旧映射写出的嵌套子目录
/// 平化到顶层。B 端复合键 `{node}/{chat}` 在旧 `replace(':', "_")` 映射下
/// 会落成 `<root>/{node}/{chat}.jsonl`（目录逃逸，SAN-01；2026-09-15 真机
/// F-U4-4 同根因在 todo 路径已修、本族漏网）；白名单消毒
/// （[`nemesis_utils::sanitize::sanitize_path_segment`]）写平面
/// `<root>/{node}_{chat}.jsonl`。本函数按「目录名_文件名」拼接平移，与
/// 新白名单对原始键的映射一致。
///
/// 语义：只平移文件；目标已存在则跳过并 WARN（不覆盖）；平移后目录为空
/// 则顺手删除；幂等（平化后无子目录，二次运行零操作）；全程 best-effort
/// （失败 WARN 不阻断启动——旧文件留在原地，读不到但不损坏）。
///
/// D-2（复核 2026-09-16）：本迁移在部分入口早于 tracing logger 装配执行
/// （gateway Step 3-2），纯 tracing 事件会静默丢失——凡有实际动作（移动/
/// 跳过/失败）的点同时 eprintln 到 stderr 兜底；无迁移时零输出（幂等），
/// 不产生启动噪音。
pub fn migrate_nested_session_logs() {
    let pm = singleton();
    for root in [pm.sessions_log_dir(), pm.boundary_events_dir()] {
        if let Err(msg) = flatten_legacy_nested_dirs(&root) {
            migration_log(&msg);
        }
    }
}

/// 迁移可见性兜底（D-2）：tracing（常规日志面）+ stderr（logger 未装配时
/// 的可见面）双写。只用于本迁移的实际动作点。
fn migration_log(msg: &str) {
    tracing::warn!("[chat_log] {msg}");
    eprintln!("[chat_log] {msg}");
}

/// 根目录 NotFound = 无历史零操作（Ok）；其余根级读失败 = Err 上抛，由
/// 调用方 [`migration_log`] 落 WARN（BUG-20261226-042：静默 return 违反
/// 本函数声明的 D-2「凡失败 WARN」纪律——读不到 ≠ 没有，迁移无声未执行）。
/// 子目录级/条目级失败 = [`migration_log`] 后继续（best-effort 文档口径）。
fn flatten_legacy_nested_dirs(root: &std::path::Path) -> Result<(), String> {
    let entries = match fs::read_dir(root) {
        Ok(e) => e,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(format!(
                "平化迁移列根目录 {} 失败（迁移未执行）: {err}",
                root.display()
            ));
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(err) => {
                migration_log(&format!("平化迁移枚举 {} 条目失败: {err}", root.display()));
                continue;
            }
        };
        let child = entry.path();
        if !child.is_dir() {
            continue;
        }
        let Ok(dir_name) = entry.file_name().into_string() else {
            migration_log(&format!("平化迁移跳过非 UTF-8 目录: {}", child.display()));
            continue;
        };
        let files = match fs::read_dir(&child) {
            Ok(f) => f,
            // BUG-20261226-042：子目录读失败原为静默 continue，同违 D-2。
            Err(err) => {
                migration_log(&format!("平化迁移读子目录 {} 失败: {err}", child.display()));
                continue;
            }
        };
        let mut moved = 0usize;
        for f in files {
            let f = match f {
                Ok(f) => f,
                Err(err) => {
                    migration_log(&format!("平化迁移枚举 {} 条目失败: {err}", child.display()));
                    continue;
                }
            };
            let fp = f.path();
            if !fp.is_file() {
                continue; // 更深的嵌套不追（现实键只一层 `/`）
            }
            let Some(name) = fp.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let target = root.join(format!("{dir_name}_{name}"));
            if target.exists() {
                migration_log(&format!(
                    "平化迁移跳过（目标已存在，不覆盖）: {}",
                    target.display()
                ));
                continue;
            }
            match fs::rename(&fp, &target) {
                Ok(()) => moved += 1,
                Err(e) => migration_log(&format!(
                    "平化迁移失败 {} -> {}: {}",
                    fp.display(),
                    target.display(),
                    e
                )),
            }
        }
        if moved > 0 {
            migration_log(&format!(
                "平化迁移 {}: 移动 {} 个文件（目录名={dir_name:?}）",
                root.display(),
                moved
            ));
        }
        let _ = fs::remove_dir(&child); // 空了就删；非空（跳过/子目录）留着
    }
    Ok(())
}

// S9 (quality-hardening goal 冲刺 S9): 独立测试文件挂载（声明式，无内联测试）。
#[cfg(test)]
mod s9_tests;

// (devtool-upgrade 阶段 5)：ChatLogMeta 全字段入口 + file_changes 字段
// 写入 + dedup_file_changes 投影测试。
#[cfg(test)]
mod d3_tests;

// (devtool-upgrade 阶段 5)：checkpoint_turn 行标记 + truncate_chat_log_rows
// 原位截断（消息级回退的落盘原语）测试。
#[cfg(test)]
mod e3_tests;

// （扩展计划 D5，2026-09-24） append/truncate/fork 三写路径的事件账本
// 记账集成测试。
#[cfg(test)]
mod t6_tests;

// PLAN 234 C4（2026-11-12）：早落盘 user 行 images 回补——fork/self-heal
// 链路端到端（行回补 → projected_messages_from_rows 还原 image_refs）。
#[cfg(test)]
mod c4_image_patch_tests;

// 覆盖率补充测试（全字段 meta / 行写截断原语 / sidecar meta 分支）。
#[cfg(test)]
mod cov_tests;

// Wave6B 覆盖率收尾批次（读/截断/复制 IO 错误分支 + whole-log 滑窗 +
// sidecar 写失败 + 平化迁移各分支）。
#[cfg(test)]
mod cov2_tests;

// （2026-10-13 机会项） deliverables 字段写入 + dedup_presented_files
// 投影 + PresentedFile serde 缺省契约测试。
#[cfg(test)]
mod n5_tests;

// （2026-10-18 snooze） SessionMeta 暂停标记三函数（write 幂等 upsert /
// clear 摘除返回原值 / snoozed_sessions 扫描过滤）测试。
#[cfg(test)]
mod b11_tests;

// detach（2026-10-20「脱离父分支」）：clear_session_lineage 血缘四字段摘除
// + 其余 meta 保留 + 无血缘诚实返 false 测试。
#[cfg(test)]
mod detach_tests;

// 会话级全部放行（2026-10-24）：write/read 持久位 round-trip + 旧 meta 兼容
// + allow_all_sessions 扫描过滤测试。
#[cfg(test)]
mod allow_all_tests;

// A3（msg_class 单轨 §10-8，2026-11-21 拍板）：指令队列/通告 stash 写穿
// 侧车——镜像往返 / take-first / 旧格式改判 / 扫描器三形态 / pending
// 扫描器排除。
#[cfg(test)]
mod a3_sidecar_tests;

// cov 系文件型测试的共享串行锁（2026-09-28 复查新增）：目录型夹具（rewind
// tmp 目录 / rename 目标目录 / legacy 嵌套目录 / boundary sidecar 目录）与

// R100（2026-10-25 会话持久化面审计）：并发追加的行原子性——多线程同会话
// 高频写入断言行数精确 + 逐行完整可解析（jsonl 撕行回归锁）。
#[cfg(test)]
mod r100_concurrent_append_tests;

// BUG-20261025-44（BUG-HUNT R121，会话持久化面读侧损坏静默吞 → loud 留痕）：
// read_meta_full / snoozed_sessions / allow_all_sessions 三读取点跳过语义
// 回归锁（warn 不可进程内断言，BUG-43 同族诚实边界）。
#[cfg(test)]
mod r44_tests;

// Work 时间线（2026-10-30 ChatPanel 长任务时间线改造）：assistant 行
// `"work"` 键写入形状（有中间轮才带 / 直答不带 / serde 形态与前端镜像）。
#[cfg(test)]
mod work_tests;

// （2026-11-03 snooze 排队） 暂停期入站 pending sidecar 设施——
// append/take 原子取走（rename 防双投 + `.taking` 崩溃残留臂）/ 上限诚实
// 拒收 / 行内会话键烧入还原 / delete 级联 / session_file_changes 聚合。
#[cfg(test)]
mod l22_pending_tests;

// BUG-20261104-385（R522 会话持久化域）：自动标题写入 check-then-write
// 原子化——拒绝臂不落盘（meta 逐字节保持）+ 判定/写点同源矩阵 +
// 成功路径既有字段保留。
#[cfg(test)]
mod b385_tests;

// BUG-20261123-015（R2480 jsonl/行帧面）：撕裂尾安全读回归锁——坏一行
// 不得毒化整个文件。
#[cfg(test)]
mod torn_tail_tests;
