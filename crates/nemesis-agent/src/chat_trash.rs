//! 会话回收站（2026-10-30）：`sessions.delete` 默认从硬删除改为「移入回收站」。
//!
//! 存储权威 = `<workspace>/logs/trash/sessions/{deleted_at_ms}_{safe_key}/`
//! （路径真相源 [`nemesis_path::resolve_trash_sessions_dir_in_workspace`]），
//! 每个子目录装原 chat_log 三件套的改名副本（`chat.jsonl` / `boundary.jsonl` /
//! `meta.json`）+ todo 文件副本（`todo.json`，2026-11-05：删除链路此前不感知
//! todo 文件，软删后 live 残留孤儿——BUG 根修四件套化）+ wip 中断现场 /
//! replay 台账副本（`wip.jsonl` / `replay.jsonl`，BUG-20261219-030）+
//! `trash.json` 清单。
//! 设计要点：
//!
//! - **移入 = rename**：同卷 rename 是元数据操作，文件字节原样；同键多次
//!   删除靠 `deleted_at_ms` 前缀并存，不互相覆盖。
//! - **目录名即寻址**：前端/WSAPI 只见条目名（entry），恢复/清除按名操作，
//!   不暴露原键给路径拼接（防注入：entry 名严格校验）。
//! - **清单缺失 = 孤儿目录**：手工拷入/半途失败诚实列出（字段按目录名反推），
//!   web 键（`agent:main:session:` 前缀，uuid 无 `_`）反推无损可恢复；复合
//!   通道键反推有损 → 诚实拒绝恢复。
//! - **logs/ 之下**：自动进 checkpoint 忽略表、logs sweeper 第六族按目录
//!   mtime 整目录 TTL 清扫（目录入站后不再变化，mtime ≈ 删除时刻）、不进
//!   `sessions.list`（只扫 session_logs jsonl）。
//!
//! # 整树回收站（v3 批次 5，2026-11-28）
//!
//! v3 会话资产收敛后，会话的内容面已不止 session_logs 三件套——typed 会话
//! 的记录集（chat_log/boundary/ledger/todo/wip/session.json）+ 资产
//! （plans/uploads/images）+ 报文（llm/）+ 诊断（capture/）全在 home 树
//! `agents/{type}/{id}/home/`。软删按两形态分派：
//!
//! - **整树形态**（锚 meta 带路由锚，[`crate::session_home::resolve_home_anchor`]
//!   同源判定）：`entry/home/` 整目录 rename（树 = 会话一切盘上资产的唯一
//!   载体）+ `entry/meta.json` 锚 meta。C17 原子序 = 清单先写 → 整树搬 →
//!   meta 最后搬（锚是会话存在性开关，最后摘除最小化半可见窗口）；任一步
//!   失败整体回滚（树搬回 + 条目清除）。**软删语义翻转（显式声明）**：
//!   ledger/capture 随树进站、恢复随树回带（平面形态 = ledger 摘除不回带 +
//!   capture 直接删——整树的「恢复 = 回到删除前」承诺覆盖全树）。
//! - **平面形态**（无锚）：四件套 rename 进条目（原行为不变）+ wip 中断
//!   现场 / replay 台账两份记录面侧车（`wip.jsonl` / `replay.jsonl`，
//!   BUG-20261219-030——恢复回带，落点与写侧记录根分派同源）。搬移逐件
//!   登记，任一步失败（次要件 / 对话主体 / 清单写入）逆序回滚，回滚未成
//!   = 条目保留为滞留条目，重试删除按滞留条目续作（BUG-20261220-012）。
//!   A3 两族（busy 指令队列 / 通告 stash）无投递承诺、不随恢复回带：在
//!   不可逆线之后即时作废（旧口径交 sweeper 收敛，gateway 外无 sweeper）。
//!
//! 恢复（C17 对偶）：meta 最先还位 → 平面 jsonl 残留回位 → 树回位（C16
//! 三元组按清单重算）→ 完整性验证 → 删条目。冲突检测 C10 扩展 = meta ∥
//! 读侧谓词 ∥ 重算树位。孤儿（清单缺失）整树条目：列表诚实反推，恢复
//! 拒绝（树落点不可重算），purge 照常。
//!
//! **存量扁平绑定**（锚只有 id 无类型段；树在 `agents/{id}/home`，记录面
//! 留全局平面位）：整树臂除树 + 锚 meta 外同收平面 jsonl 与平面材料
//! （pending(+残留)/boundary/todo/ledger/capture/wip/replay），恢复各回各
//! 位且不升格锚——寻址一律走纯平面公式，不走写位
//! [`TrashLocations::log_path`]（定形内联会把 id-only 锚升格 typed = 锚与
//! 资产树解绑）。BUG-20261219-026/027/028/030。平面位 A3 两族同平面形态
//! 在不可逆线后作废。
//! 删除/恢复中途滞留的条目（条目内无锚 meta、原键锚仍在）按滞留形态识别
//! 续作；回滚未成时条目保留（BUG-20261219-029）。平面形态同纪律：滞留
//! 条目 = 无清单 + 材料分居条目与原位两侧，重试删除续作、回收站恢复 =
//! 删除事务的逆操作，两侧并存诚实拒绝（BUG-20261220-012）。
//!
//! 冲突语义：恢复目标三件套（jsonl 或 meta）已存在 = 结构化
//! conflict 返回（调用方转提示）；web 键允许带 `new_sid` 改名恢复（新 sid 经
//! [`SessionStore::sanitize_session_id`] 消毒后重验），复合键改名不支持。
//!
//! 恢复事务（2026-11-02 复评）：三段 rename 中途失败会留下「半成品」——
//! 一部分材料已到目标键、其余还在条目目录。恢复在首次 rename 前往条目内写
//! 事务标记（`restore-in-progress.json`，含目标键）；重试按标记识别自己的
//! 半成品，跳过冲突检查续作；换键恢复遇材料已分裂诚实拒绝（防「chat 留原
//! 键、boundary/meta 去新键」的会话分裂假成功）。成功 = 整目录删除（标记
//! 随之消失），失败保留条目 = 可重试。
//!
//! # 寻址注入
//!
//! 核心函数全部走 [`TrashLocations`]（chat_log 三件套寻址 + 回收站根）。
//! 生产 = [`TrashLocations::production`]（进程单例 path manager，文件名格式
//! 由 chat_log 同源闭包决定）；测试一律 [`TrashLocations::with_dirs`] 注入
//! tempdir——进程单例 home 不可 per-test 重定向（OnceLock 固化，cov 系同款
//! 约束），而真实 home 是在用数据目录，测试写它 = 污染。惯例
//! `nemesis-plugins-wasm::PluginManager::new_with_dirs`。

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nemesis_path::{default_path_manager, resolve_trash_sessions_dir_in_workspace};
use serde_json::json;

use crate::cc_hooks::WEB_SESSION_KEY_PREFIX;
use crate::chat_log::{self, SessionMeta};
use crate::session::SessionStore;

/// `trash.json` 清单。全部字段带 default：清单损坏/缺字段不炸列表。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TrashManifest {
    /// 被删会话的原始 session_key（恢复寻址真相源）。
    pub original_session_key: String,
    /// 展示用 id（web 键 = session id；复合键 = 键原样）。
    #[serde(default)]
    pub display_id: String,
    /// meta.title 快照（进回收站时刻的名字；恢复后 meta 内 title 照旧）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// 删除时刻（毫秒；目录名前缀同源）。
    pub deleted_at_ms: u64,
    /// chat.jsonl 非空行数（≈ 消息条数）。
    #[serde(default)]
    pub message_count: u64,
    /// 四件套字节合计（整树形态 = 树 + 锚 meta + 平面 jsonl；存量扁平绑定
    /// 另计随条目进站的平面材料，BUG-20261219-026/027/028；两形态另计
    /// wip/replay 两份，BUG-20261219-030）。
    #[serde(default)]
    pub bytes: u64,
    /// 来源标记：`single`（单条删除）/ `batch`（批量删除）。
    #[serde(default)]
    pub source: String,
    /// 条目是否包含 todo 文件（2026-11-05 四件套化新增；旧清单缺字段 =
    /// false 兼容——旧条目无 todo 副本，恢复/清除按 absent 处理）。
    #[serde(default)]
    pub todo: bool,
    /// v3 批次 5（7A 整树回收站）：条目形态标记。`true` = 整树形态——
    /// `entry/home/` 装 home 资产树整目录 + `entry/meta.json` 装锚 meta
    /// （记录面 + 报文 llm/ + ledger + capture 随树同进同出，恢复**回带**——
    /// 软删语义翻转：平面形态 ledger 摘除不回带 / capture 直接删，整树形态
    /// 二者随树进站随树复活）；`false`/缺省 = 平面四件套形态（旧条目兼容）。
    /// 存量扁平绑定（`home_type` 缺席）的条目另含条目级平面材料副本
    /// （`pending.*` / `boundary.jsonl` / `todo.json` / `ledger.jsonl` /
    /// `capture/` / `wip.jsonl` / `replay.jsonl`），恢复各回平面位；平面
    /// 形态条目同样带 `wip.jsonl` / `replay.jsonl`（BUG-20261219-030，旧
    /// 条目缺这两份 = 不追加）。
    #[serde(default)]
    pub tree: bool,
    /// C16 三元组之二：home id（32-hex 受控 id）。恢复经分派函数重算原位
    /// `agents/{home_type}/{home_id}/home`（类型段缺席 = 存量扁平位
    /// `agents/{home_id}/home`，拍板 4 原地公式）。平面形态缺席。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_id: Option<String>,
    /// C16 三元组之三：类型段（`session_kind::TYPE_SEGMENTS` 八值之一）。
    /// 平面形态 / 存量扁平绑定缺席。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_type: Option<String>,
}

// ---------------------------------------------------------------------------
// 寻址注入面
// ---------------------------------------------------------------------------

/// 回收站寻址注入面：chat_log 三件套 + todo 文件寻址 + 回收站根。
///
/// 生产走 [`TrashLocations::production`]（与 chat_log 同源寻址，路径真相源
/// 不搬出 chat_log；todo 走 [`crate::chat_log::session_todo_candidates`]
/// v3 双根候选取现有位——typed 会话搬 home/todo.json，平面回落；缺席回落
/// 平面公式路径供幂等跳过）。测试走 [`TrashLocations::with_dirs`] 注入
/// tempdir（平面四件套 + 整树形态：workspace 注入根下摆
/// `agents/{type}/{id}/home`，锚读取与 meta_path 同源）。
#[derive(Clone)]
pub struct TrashLocations {
    trash_root: PathBuf,
    #[allow(clippy::type_complexity)]
    log_path: Arc<dyn Fn(&str) -> PathBuf + Send + Sync>,
    /// v3 读侧谓词（零副作用，不触发定形）：chat_log jsonl 是否在场。
    /// 生产 = [`chat_log::chat_log_exists`] 双根候选；注入 = 注入目录平面
    /// 位。读位（冲突/重生/分裂判定）一律走它——[`Self::log_path`] 自
    /// 批次 1 起带定形副作用（写位专用），读位误用会给 fresh 目标键造
    /// 锚 meta → spurious conflict / purge 假重生。
    #[allow(clippy::type_complexity)]
    log_exists: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    #[allow(clippy::type_complexity)]
    meta_path: Arc<dyn Fn(&str) -> PathBuf + Send + Sync>,
    #[allow(clippy::type_complexity)]
    boundary_path: Arc<dyn Fn(&str) -> PathBuf + Send + Sync>,
    /// 同 [`Self::log_exists`]：boundary 侧车在场谓词（零副作用）。
    #[allow(clippy::type_complexity)]
    boundary_exists: Arc<dyn Fn(&str) -> bool + Send + Sync>,
    #[allow(clippy::type_complexity)]
    todo_path: Arc<dyn Fn(&str) -> PathBuf + Send + Sync>,
    /// 会话审计账本摘除目标（2026-11-19 删除残留修复，软删级联用）。
    /// v3 批次 1（2026-11-28）：必须是**读侧候选**（零副作用）——级联
    /// 执行时点在四件套移走之后，锚 meta 已进回收站，写位寻址
    /// （`event_ledger::ledger_path`，定形内联）在此会给已删会话重绑
    /// 新 id + 物化第二 home + 重造锚 meta（假 occupied → 恢复假冲突 /
    /// purge 假重生 / 孤儿树残留）。与 delete_chat_log 的候选删除同纪
    /// 律（NotFound 在重试原语内部归一为成功）。
    #[allow(clippy::type_complexity)]
    ledger_remove_targets: Arc<dyn Fn(&str) -> Vec<PathBuf> + Send + Sync>,
    /// 恢复目标根物化（meta-first 恢复配套，2026-11-28）：锚先还位后
    /// dest 寻址走快路径不再建目录——树内 home 目录缺席（外力清理）时
    /// rename 无落点。生产 = 定形 + 树内 home create_dir_all；注入 =
    /// no-op（平面位父目录常在）。
    #[allow(clippy::type_complexity)]
    materialize_root: Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>,
    /// 工作区根（v3 批次 5 整树形态寻址）：home 资产树原位 =
    /// [`nemesis_path::resolve_typed_agent_home_in_workspace`] 按 C16
    /// 三元组重算（删除读锚定源位、恢复按清单重算落点共用）。生产 =
    /// 进程单例 workspace；注入 = 合成根（测试在
    /// `{workspace}/agents/{type}/{id}/home` 摆树）。
    workspace: PathBuf,
    /// 会话 home 路由锚读取（v3 批次 5 整树形态**删除模式判定**）：
    /// `Some((home_id, home_type))` = 锚 meta 带受控路由锚 → 整树形态；
    /// None = 平面形态。生产 =
    /// [`crate::session_home::resolve_home_anchor`]（读单例 meta + 双校验
    /// 同源）；注入 = 读注入 meta 目录的同形闭包（`with_dirs` 的
    /// meta_path 与锚读取必须同源——生产两读同为一份 meta，注入分裂会让
    /// 测试面语义漂移）。恢复侧模式判定走清单（`TrashManifest::tree`），
    /// 不消费本闭包。
    #[allow(clippy::type_complexity)]
    anchor_of: Arc<dyn Fn(&str) -> Option<(String, Option<String>)> + Send + Sync>,
    /// 诊断捕获根目录（`logs/capture`，2026-11-19 删除残留修复，软删级联
    /// 跟随删用；目录缺席 = capture 关闭态，删除幂等 no-op）。整树形态
    /// 不消费（capture 随树同进同出，语义翻转见 [`TrashManifest::tree`]）。
    capture_root: PathBuf,
    /// pending sidecar（L22 snooze 排队，BUG-20261215-010）读侧候选（零
    /// 副作用）：软删搬移源（**base 候选**；`.taking` 崩溃残留由搬移循环
    /// 逐候选 `with_extension("taking")` 派生收集，BUG-20261219-025——
    /// 候选本身不含 `.taking` 项）。生产 =
    /// [`chat_log::pending_read_candidates`]（树内优先 → 平面公式）；
    /// 注入 = 注入目录平面公式（同形态，仅 base）。整树形态不消费
    /// （pending 在树内随树进站）。
    #[allow(clippy::type_complexity)]
    pending_candidates: Arc<dyn Fn(&str) -> Vec<PathBuf> + Send + Sync>,
    /// pending sidecar 恢复 dest（写位）。恢复侧 meta-first 纪律保证 dest
    /// 寻址时锚已还位（与 chat/boundary dest 同一 push-time 快路径纪律）。
    /// 生产 = [`chat_log::pending_path`]；注入 = 注入目录平面公式。
    #[allow(clippy::type_complexity)]
    pending_dest: Arc<dyn Fn(&str) -> PathBuf + Send + Sync>,
    /// 全局平面位寻址（纯公式零副作用，整树形态专用）：jsonl / pending(+残留
    /// 派生) / boundary / todo / ledger / capture。生产 = chat_log / nemesis-path
    /// / event_ledger / capture_sink 各自的平面公式函数；注入 = 注入目录平面
    /// 公式。整树臂一律经它取平面位——[`Self::log_path`] 是写位（定形内联，
    /// 会把 id-only 锚升格 typed），读位/搬移位误用即 BUG-20261219-027。
    #[allow(clippy::type_complexity)]
    flat: Arc<dyn Fn(&str) -> FlatPositions + Send + Sync>,
    /// 记录面根解析（恢复侧专用，BUG-20261219-030）：返回会话的 typed home
    /// （`Some`）或非 typed（`None` = 存量扁平绑定 / 不分配档 / 锚缺席，
    /// 记录面在全局平面位）。生产 = `chat_log::resolve_session_record_root`
    /// （与 wip `register` / replay 台账写侧同一分派）；注入 = 恒 `None`
    /// （注入面无 typed 根，全部落平面位）。
    #[allow(clippy::type_complexity)]
    record_home_of: Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>,
}

/// 全局平面位（存量公式，见 [`TrashLocations::flat_positions`]）。
#[derive(Clone, Debug)]
struct FlatPositions {
    log: PathBuf,
    pending: PathBuf,
    boundary: PathBuf,
    todo: PathBuf,
    ledger: PathBuf,
    capture: PathBuf,
    /// BUG-20261219-030 四族补位：A3 两族镜像位（busy 指令队列 / 通告
    /// stash，`.taking` / `.mirror.tmp` 残留由 `chat_log::void_a3_at` 按追加
    /// 后缀派生——软删在不可逆线后作废、不随条目走）；wip 中断现场 /
    /// replay 台账（记录面，随条目进站、恢复回带）。
    iqueue: PathBuf,
    notices: PathBuf,
    wip: PathBuf,
    replay: PathBuf,
}

/// 条目级平面材料（整树形态·存量扁平绑定专用）：`name` = 条目内文件名
/// （`src = entry.join(name)`），`flat` = 该键的全局平面位，`is_dir` = 目录型
/// （capture）。
#[derive(Clone)]
struct FlatMaterial {
    name: &'static str,
    flat: PathBuf,
    is_dir: bool,
}

/// 条目内平面 capture 目录名（与树内 `home/capture` 区分）。
const ENTRY_FLAT_CAPTURE: &str = "capture";

/// 条目内平面材料文件名（搬移顺序；与 [`flat_materials`] 的平面位按同序
/// 对应：pending `.taking` 残留 → pending → boundary → todo → ledger → wip
/// → replay）。wip / replay 两名（BUG-20261219-030）与平面形态软删臂的
/// 条目内名同名——两臂的条目形态在这两份上对齐，恢复侧同对回带。
const ENTRY_FLAT_FILES: [&str; 7] = [
    "pending.taking",
    "pending.sidecar",
    "boundary.jsonl",
    "todo.json",
    "ledger.jsonl",
    "wip.jsonl",
    "replay.jsonl",
];

/// 平面材料清单（顺序 = 搬移顺序；恢复侧同序回位）。与硬删
/// （`delete_chat_log`）/ 平面形态软删的级联面同集合：pending + `.taking`
/// 崩溃残留、boundary、todo、ledger、capture、wip、replay（后两族
/// BUG-20261219-030）。A3 两族不在此清单——无投递承诺、不随恢复回带，
/// 在删除的不可逆线之后即时作废（R6188 口径）。
fn flat_materials(flat: &FlatPositions) -> Vec<FlatMaterial> {
    let flats = [
        flat.pending.with_extension("taking"),
        flat.pending.clone(),
        flat.boundary.clone(),
        flat.todo.clone(),
        flat.ledger.clone(),
        flat.wip.clone(),
        flat.replay.clone(),
    ];
    let mut out: Vec<FlatMaterial> = ENTRY_FLAT_FILES
        .iter()
        .zip(flats)
        .map(|(name, flat)| FlatMaterial {
            name,
            flat,
            is_dir: false,
        })
        .collect();
    out.push(FlatMaterial {
        name: ENTRY_FLAT_CAPTURE,
        flat: flat.capture.clone(),
        is_dir: true,
    });
    out
}

impl TrashLocations {
    /// 生产寻址：chat_log 同源函数 + 进程单例回收站根（与 chat_log 同一
    /// 寻址惯例）。
    pub(crate) fn production() -> Self {
        let workspace = default_path_manager().workspace();
        Self {
            trash_root: trash_root(),
            log_path: Arc::new(chat_log::log_path),
            log_exists: Arc::new(chat_log::chat_log_exists),
            meta_path: Arc::new(chat_log::meta_path),
            boundary_path: Arc::new(chat_log::boundary_path),
            boundary_exists: Arc::new(chat_log::boundary_exists),
            todo_path: Arc::new({
                let workspace = workspace.clone();
                move |k: &str| {
                    // v3 批次 1：双根候选取**现有**文件位（软删搬移语义——
                    // 搬走的是盘上实际在场那份）；全部缺席回落平面公式路径
                    //（幂等跳过契约不变）。
                    crate::chat_log::session_todo_candidates(&workspace, k)
                        .into_iter()
                        .find(|p| p.is_file())
                        .unwrap_or_else(|| {
                            nemesis_path::session_todo_file_in_workspace(&workspace, k)
                        })
                }
            }),
            ledger_remove_targets: Arc::new(crate::event_ledger::ledger_read_candidates),
            pending_candidates: Arc::new(chat_log::pending_read_candidates),
            pending_dest: Arc::new(chat_log::pending_path),
            materialize_root: Arc::new(|k: &str| {
                if let crate::chat_log::RecordRoot::SessionHome(home) =
                    crate::chat_log::ensure_record_shaping(k)
                {
                    std::fs::create_dir_all(&home).map_err(|e| {
                        format!("session home 目录创建失败（{}）: {e}", home.display())
                    })?;
                }
                Ok(())
            }),
            workspace: workspace.clone(),
            anchor_of: Arc::new(crate::session_home::resolve_home_anchor),
            capture_root: workspace.join("logs").join("capture"),
            flat: Arc::new({
                let workspace = workspace.clone();
                let capture_root = workspace.join("logs").join("capture");
                move |k: &str| FlatPositions {
                    log: chat_log::flat_log_path(k),
                    pending: chat_log::flat_pending_path(k),
                    boundary: chat_log::flat_boundary_path(k),
                    todo: nemesis_path::session_todo_file_in_workspace(&workspace, k),
                    ledger: crate::event_ledger::flat_ledger_path(k),
                    capture: crate::capture_sink::capture_dir_at(&capture_root, k),
                    iqueue: chat_log::flat_iqueue_path(k),
                    notices: chat_log::flat_notices_path(k),
                    // wip 平面位的 root = 主工作区（生产全部 loop 的
                    // session_homes_root 链终点都是它）。
                    wip: crate::wip_journal::flat_wip_path(&workspace, k),
                    replay: crate::replay::flat_replay_ledger_path(k),
                }
            }),
            record_home_of: Arc::new(
                |k: &str| match crate::chat_log::resolve_session_record_root(k) {
                    crate::chat_log::RecordRoot::SessionHome(home) => Some(home),
                    crate::chat_log::RecordRoot::GlobalFlat => None,
                },
            ),
        }
    }

    /// 测试注入：回收站根 + session_logs 目录 + boundary 目录 + sessions 目录
    /// （todo 文件挂后者）+ ledger 目录 + capture 根 + workspace 根（整树
    /// 形态寻址——测试在 `{workspace}/agents/{type}/{id}/home` 摆树）。
    /// 文件名格式与 chat_log / nemesis-path / event_ledger / capture_sink
    /// 真相源同源（`{safe}.jsonl` / `{safe}.meta.json` / `todo_{safe}.json`
    /// / `{safe}.jsonl` / `{capture_safe}`，jsonl 族
    /// `safe = sanitize_path_segment`、capture 目录名 = capture_sink 私有
    /// sanitize；chat_log.rs::log_path 注释即契约）。
    pub fn with_dirs(
        trash_root: PathBuf,
        session_logs_dir: PathBuf,
        boundary_dir: PathBuf,
        sessions_dir: PathBuf,
        ledger_dir: PathBuf,
        capture_root: PathBuf,
        workspace: PathBuf,
    ) -> Self {
        let logs_dir = session_logs_dir.clone();
        let logs_dir_exists = session_logs_dir.clone();
        let boundary_dir_exists = boundary_dir.clone();
        let meta_dir_anchor = session_logs_dir.clone();
        let pending_dir = session_logs_dir.clone();
        let pending_taking_dir = session_logs_dir.clone();
        let flat_logs = session_logs_dir.clone();
        let flat_boundary = boundary_dir.clone();
        let flat_sessions = sessions_dir.clone();
        let flat_ledger = ledger_dir.clone();
        let flat_capture = capture_root.clone();
        let flat_sidecar_dir = session_logs_dir.clone();
        let flat_wip_workspace = workspace.clone();
        Self {
            trash_root,
            log_path: Arc::new(move |k: &str| {
                logs_dir.join(format!(
                    "{}.jsonl",
                    nemesis_utils::sanitize::sanitize_path_segment(k)
                ))
            }),
            log_exists: Arc::new(move |k: &str| {
                logs_dir_exists
                    .join(format!(
                        "{}.jsonl",
                        nemesis_utils::sanitize::sanitize_path_segment(k)
                    ))
                    .is_file()
            }),
            meta_path: Arc::new(move |k: &str| {
                session_logs_dir.join(format!(
                    "{}.meta.json",
                    nemesis_utils::sanitize::sanitize_path_segment(k)
                ))
            }),
            boundary_path: Arc::new(move |k: &str| {
                boundary_dir.join(format!(
                    "{}.jsonl",
                    nemesis_utils::sanitize::sanitize_path_segment(k)
                ))
            }),
            boundary_exists: Arc::new(move |k: &str| {
                boundary_dir_exists
                    .join(format!(
                        "{}.jsonl",
                        nemesis_utils::sanitize::sanitize_path_segment(k)
                    ))
                    .is_file()
            }),
            todo_path: Arc::new(move |k: &str| {
                sessions_dir.join(format!(
                    "todo_{}.json",
                    nemesis_utils::sanitize::sanitize_path_segment(k)
                ))
            }),
            ledger_remove_targets: Arc::new(move |k: &str| {
                vec![ledger_dir.join(format!(
                    "{}.jsonl",
                    nemesis_utils::sanitize::sanitize_path_segment(k)
                ))]
            }),
            pending_candidates: Arc::new(move |k: &str| {
                // BUG-20261219-025：注入面与生产闭包同形态——只返回 base
                // 候选（`.taking` 由搬移循环按 with_extension 逐候选派生，
                // 见 trash_chat_log_in）。旧注入面返回 [pending, taking]，
                // 是生产从不提供的形态（生产 = pending_read_candidates
                // [home_base, flat_base]），把搬移循环的 zip 槽位错位盖成
                // 测试假绿。
                let safe = nemesis_utils::sanitize::sanitize_path_segment(k);
                vec![pending_dir.join(format!("{safe}.pending"))]
            }),
            pending_dest: Arc::new(move |k: &str| {
                pending_taking_dir.join(format!(
                    "{}.pending",
                    nemesis_utils::sanitize::sanitize_path_segment(k)
                ))
            }),
            materialize_root: Arc::new(|_: &str| Ok(())),
            // 锚读取注入面（与 meta_path 同源一份 meta——生产
            // resolve_home_anchor 同构：读 meta → id 过受控形态校验 →
            // type 过白名单）。
            anchor_of: Arc::new(move |k: &str| {
                let p = meta_dir_anchor.join(format!(
                    "{}.meta.json",
                    nemesis_utils::sanitize::sanitize_path_segment(k)
                ));
                let Ok(raw) = std::fs::read_to_string(&p) else {
                    return None;
                };
                let Ok(meta) = serde_json::from_str::<SessionMeta>(&raw) else {
                    return None;
                };
                let id = meta.home_agent_id.filter(|id| {
                    !id.is_empty() && crate::session_home::is_controlled_home_id(id)
                })?;
                let t = meta
                    .home_type
                    .filter(|t| nemesis_path::session_kind::is_valid_type_segment(t));
                Some((id, t))
            }),
            workspace,
            capture_root,
            // 平面位注入（生产闭包同形：各目录平面公式；capture 走
            // capture_sink 同源 sanitize）。
            flat: Arc::new(move |k: &str| {
                let safe = nemesis_utils::sanitize::sanitize_path_segment(k);
                FlatPositions {
                    log: flat_logs.join(format!("{safe}.jsonl")),
                    pending: flat_logs.join(format!("{safe}.pending")),
                    boundary: flat_boundary.join(format!("{safe}.jsonl")),
                    todo: flat_sessions.join(format!("todo_{safe}.json")),
                    ledger: flat_ledger.join(format!("{safe}.jsonl")),
                    capture: crate::capture_sink::capture_dir_at(&flat_capture, k),
                    iqueue: flat_sidecar_dir.join(format!("{safe}.iqueue")),
                    notices: flat_sidecar_dir.join(format!("{safe}.notices")),
                    wip: crate::wip_journal::flat_wip_path(&flat_wip_workspace, k),
                    replay: flat_boundary.join(format!("{safe}.replay.jsonl")),
                }
            }),
            record_home_of: Arc::new(|_: &str| None),
        }
    }

    pub fn trash_root(&self) -> &Path {
        &self.trash_root
    }

    pub fn log_path(&self, session_key: &str) -> PathBuf {
        (self.log_path)(session_key)
    }

    /// v3 读侧在场谓词（零副作用，不触发定形）——冲突/重生/分裂判定读位
    /// 专用，见字段文档。
    pub fn log_exists(&self, session_key: &str) -> bool {
        (self.log_exists)(session_key)
    }

    pub fn meta_path(&self, session_key: &str) -> PathBuf {
        (self.meta_path)(session_key)
    }

    pub fn boundary_path(&self, session_key: &str) -> PathBuf {
        (self.boundary_path)(session_key)
    }

    /// 同 [`Self::log_exists`]：boundary 侧车零副作用在场谓词。
    pub fn boundary_exists(&self, session_key: &str) -> bool {
        (self.boundary_exists)(session_key)
    }

    pub fn todo_path(&self, session_key: &str) -> PathBuf {
        (self.todo_path)(session_key)
    }

    /// 会话审计账本摘除目标（读侧候选，零副作用；见字段文档）。
    pub fn ledger_remove_targets(&self, session_key: &str) -> Vec<PathBuf> {
        (self.ledger_remove_targets)(session_key)
    }

    /// 恢复目标根物化（见字段文档；meta-first 后 dest 快路径寻址的前提）。
    pub fn materialize_root(&self, session_key: &str) -> Result<(), String> {
        (self.materialize_root)(session_key)
    }

    /// 诊断捕获根目录（软删级联跟随删面；寻址走
    /// `capture_sink::capture_dir_at` 同源 sanitize）。
    pub fn capture_root(&self) -> &Path {
        &self.capture_root
    }

    /// home 资产树原位（v3 批次 5 整树形态；C16 三元组重算单一真相源）。
    /// `home_type` 带 = `agents/{type}/{id}/home`；None = 存量扁平位
    /// `agents/{id}/home`（拍板 4 原地公式）。删除（读锚定源位）与恢复
    /// （清单重算落点）共用——路径只由 (workspace, type, id) 决定，无
    /// 定形副作用。
    pub fn home_tree_path(&self, home_type: Option<&str>, home_id: &str) -> PathBuf {
        nemesis_path::resolve_typed_agent_home_in_workspace(&self.workspace, home_type, home_id)
    }

    /// 会话 home 路由锚读取（v3 批次 5 删除模式判定；见字段文档）。
    pub fn anchor_of(&self, session_key: &str) -> Option<(String, Option<String>)> {
        (self.anchor_of)(session_key)
    }

    /// 全局平面位（纯公式零副作用；见字段文档）。
    fn flat_positions(&self, session_key: &str) -> FlatPositions {
        (self.flat)(session_key)
    }
}

/// 回收站根目录（进程单例 path manager；与 chat_log 同一寻址惯例）。
fn trash_root() -> PathBuf {
    resolve_trash_sessions_dir_in_workspace(&default_path_manager().workspace())
}

/// 条目目录名：`{deleted_at_ms}_{sanitize_path_segment(key)}`。ms 前缀让
/// 同键多次删除并存；字符串排序即时间排序。
fn entry_dir_name(session_key: &str, deleted_at_ms: u64) -> String {
    format!(
        "{}_{}",
        deleted_at_ms,
        nemesis_utils::sanitize::sanitize_path_segment(session_key)
    )
}

/// 展示 id：web 键剥前缀，其余原样。
fn display_id_of(key: &str) -> String {
    key.strip_prefix(WEB_SESSION_KEY_PREFIX)
        .unwrap_or(key)
        .to_string()
}

/// 条目名校验：非空、无路径分隔符、无 `..`。防注入的第一道闸——前端只见
/// 条目名，恢复/清除把它拼进路径前必须先过这里。
fn valid_entry_name(entry: &str) -> bool {
    !entry.is_empty()
        && entry != "."
        && entry != ".."
        && !entry.contains('/')
        && !entry.contains('\\')
        && !entry.contains("..")
}

/// 孤儿目录名反推（清单缺失时的 best-effort）：`(deleted_at_ms, derived_key)`。
/// web 键反推无损（uuid 段无 `_`）；其余键 naive `_`→`:` 有损（仅用于列表
/// 展示，恢复时拒绝——见 [`trash_restore_in`]）。
fn derive_from_entry_name(entry: &str) -> Option<(u64, String)> {
    let (ms, safe) = entry.split_once('_')?;
    let ms = ms.parse::<u64>().ok()?;
    let key = if let Some(rest) = safe.strip_prefix("agent_main_session_") {
        format!("{WEB_SESSION_KEY_PREFIX}{rest}")
    } else {
        safe.replace('_', ":")
    };
    Some((ms, key))
}

// ---------------------------------------------------------------------------
// 移动原语
// ---------------------------------------------------------------------------

/// 同卷 rename 短重试（Windows 瞬时句柄：AV/索引器/杀软扫打开是常态不是
/// 异常）。std::fs::rename 两平台都覆盖已存在目标（Windows =
/// MoveFileExW + MOVEFILE_REPLACE_EXISTING）；真正失败的形态是目标被
/// share-mode 占用（AV 抓着）——重试等句柄松手，恒占用时耗尽诚实 Err。
/// 恢复冲突检测靠前置检查（rename 会静默覆盖 live 会话 = 吞件），不靠
/// rename 竞态裁决。重试耗尽诚实 Err（调用方上浮，不静默丢件）。
fn move_file_retry(from: &Path, to: &Path) -> Result<(), String> {
    if !from.exists() {
        return Ok(()); // 缺席 = 跳过（boundary/meta 是 lazy 创建）
    }
    let mut last = None;
    for _ in 0..5 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Err(format!(
        "rename {} -> {} 重试耗尽: {}",
        from.display(),
        to.display(),
        last.map(|e| e.to_string()).unwrap_or_default()
    ))
}

/// 目录版 rename 短重试（v3 批次 5 整树搬移原语；语义同
/// [`move_file_retry`]——同卷目录 rename 是元数据操作，两平台都覆盖已
/// 存在目标（Windows = MoveFileExW + REPLACE_EXISTING，要求目标目录为空，
/// 本模块调用点目标恒不存在故等价；滞留/续作态的既存目标由两侧并存核验
/// 先行拒绝、空壳由 [`clear_empty_dir`] 先摘，BUG-20261220-013）；瞬时句柄
/// 重试后诚实 Err）。
fn move_dir_retry(from: &Path, to: &Path) -> Result<(), String> {
    if !from.is_dir() {
        return Ok(()); // 缺席 = 跳过（锚 meta-only 条目无树）
    }
    let mut last = None;
    for _ in 0..5 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
    Err(format!(
        "rename 目录 {} -> {} 重试耗尽: {}",
        from.display(),
        to.display(),
        last.map(|e| e.to_string()).unwrap_or_default()
    ))
}

/// 摘掉目标位的空目录壳（BUG-20261220-013：两侧并存核验放行的空目标，
/// 摘掉后搬移不依赖平台「替换空目录」语义）。非空 / 读不开 = 诚实 Err，
/// 绝不递归删。
fn clear_empty_dir(dst: &Path) -> Result<(), String> {
    if !dst.exists() {
        return Ok(());
    }
    std::fs::remove_dir(dst)
        .map_err(|e| format!("目标位目录非空或被占用（{}）: {e}", dst.display()))
}

/// 整树字节合计（清单 bytes 用；walk 失败的条目按 0 计，不阻塞删除——
/// bytes 是展示性字段）。
fn dir_size_recursive(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            total += dir_size_recursive(&p);
        } else if let Ok(m) = e.metadata() {
            total += m.len();
        }
    }
    total
}

/// home 树内聊天记录路径（清单 message_count 用；缺席 = 0 条）。
fn tree_chat_log_path(tree: &Path) -> PathBuf {
    tree.join(crate::chat_log::home_files::CHAT_LOG)
}

/// chat.jsonl 非空行数（read_chat_log 同语义：空行跳过）。
fn count_nonempty_lines(path: &Path) -> u64 {
    match std::fs::File::open(path) {
        Ok(f) => std::io::BufReader::new(f)
            .lines()
            .map_while(Result::ok)
            .filter(|l| !l.trim().is_empty())
            .count() as u64,
        Err(_) => 0,
    }
}

/// 路径字节合计（文件 = len；目录 = 递归；缺席 = 0）。
fn path_size(p: &Path) -> u64 {
    if p.is_dir() {
        dir_size_recursive(p)
    } else {
        std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
    }
}

/// 平面材料搬移（双向：删除 = 平面位 → 条目；恢复 = 条目 → 平面位）。
/// 落点父目录先建；文件 = rename（覆盖既存目标）；目录 = 既存目标先清
/// 再 rename（恢复侧的既存目标只可能是孤儿残留）。
fn move_flat_material(from: &Path, to: &Path, is_dir: bool) -> Result<(), String> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录失败（{}）: {e}", parent.display()))?;
    }
    if is_dir {
        if to.exists() {
            nemesis_utils::fsutil::remove_dir_all_retry(to)
                .map_err(|e| format!("清理既存目录失败（{}）: {e}", to.display()))?;
        }
        move_dir_retry(from, to)
    } else {
        move_file_retry(from, to)
    }
}

/// 一次搬移事务的登记项：`(现位置, 原位置, 是否目录)`，按搬移先后入列。
type MovedMaterial = (PathBuf, PathBuf, bool);

/// 逆序回滚（BUG-20261219-029）：逐项把现位置搬回原位；现位置缺席 = 该项
/// 未挪动/已回位，跳过。回滚失败的项收集上浮——调用方据此决定条目去留
/// （滞留材料是用户数据，条目保留才能从回收站找回）。文件项的原位在事务
/// 窗口内已有新写入 = 两侧都是用户数据，不覆盖、按回滚未成上浮
/// （BUG-20261220-012）。
fn rollback_moves(moves: &[MovedMaterial]) -> Vec<String> {
    let mut stuck = Vec::new();
    for (cur, origin, is_dir) in moves.iter().rev() {
        if !cur.exists() {
            continue;
        }
        if !*is_dir && origin.exists() {
            stuck.push(format!(
                "{} → {}: 原位已有新写入，未覆盖",
                cur.display(),
                origin.display()
            ));
            continue;
        }
        if let Some(parent) = origin.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let r = if *is_dir {
            move_dir_retry(cur, origin)
        } else {
            move_file_retry(cur, origin)
        };
        if let Err(e) = r {
            stuck.push(format!("{} → {}: {e}", cur.display(), origin.display()));
        }
    }
    stuck
}

/// 整树臂删除失败收口：回滚已登记搬移。全部回滚成功 = 会话回到删除前
/// 状态（本次新建的条目随之清除）；任一项回滚未成 = **条目保留**（滞留
/// 材料留在条目内，可从回收站恢复；重试删除按滞留条目续作）。
fn abort_tree_arm(entry: &Path, moves: &[MovedMaterial], cause: String, fresh: bool) -> String {
    let stuck = rollback_moves(moves);
    if !stuck.is_empty() {
        return format!(
            "{cause}；回滚未成，材料滞留回收站条目 {}（{}）——可在回收站恢复",
            entry.display(),
            stuck.join("、")
        );
    }
    if fresh {
        let _ = nemesis_utils::fsutil::remove_dir_all_retry(entry);
    }
    cause
}

/// 条目清单读取（损坏/缺席 = None）。
fn read_manifest(entry_dir: &Path) -> Option<TrashManifest> {
    std::fs::read_to_string(entry_dir.join("trash.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<TrashManifest>(&raw).ok())
}

/// 同键条目目录枚举：目录名 = `{ms}_{safe}` 或同毫秒换槽 `{ms}_{safe}-{n}`。
/// 链接条目/非目录项跳过（BUG-20261127-038 纪律：不确定的东西不动）。
fn key_entry_dirs(loc: &TrashLocations, session_key: &str) -> Vec<PathBuf> {
    let safe = nemesis_utils::sanitize::sanitize_path_segment(session_key);
    let Ok(entries) = std::fs::read_dir(loc.trash_root()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        if e.file_type().map(|ft| ft.is_symlink()).unwrap_or(true) {
            continue;
        }
        let path = e.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some((_, rest)) = name.split_once('_') else {
            continue;
        };
        let slot = rest
            .strip_prefix(&format!("{safe}-"))
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
        if rest == safe || slot {
            out.push(path);
        }
    }
    out
}

/// 滞留条目查找（BUG-20261219-029）：同键同锚、条目内无锚 meta 的整树条目
/// ——上次删除在树/记录搬走后失败且回滚未成（或进程崩溃），材料滞留条目
/// 内、锚 meta 仍在原键。取最新一条。
fn find_stranded_entry(
    loc: &TrashLocations,
    session_key: &str,
    home_id: &str,
    home_type: Option<&str>,
) -> Option<PathBuf> {
    let mut hits: Vec<PathBuf> = key_entry_dirs(loc, session_key)
        .into_iter()
        .filter(|path| !path.join("meta.json").is_file())
        .filter(|path| {
            read_manifest(path).is_some_and(|m| {
                m.tree
                    && m.original_session_key == session_key
                    && m.home_id.as_deref() == Some(home_id)
                    && m.home_type.as_deref() == home_type
            })
        })
        .collect();
    hits.sort();
    hits.pop()
}

/// 平面形态条目内材料文件名（搬移顺序）：次要件在前、对话主体 `chat.jsonl`
/// 最后 = 不可逆线（BUG-20261127-031）。寻址 / 滞留识别 / 回滚登记共用。
const FLAT_ARM_FILES: [&str; 8] = [
    "pending.taking",
    "pending.sidecar",
    "boundary.jsonl",
    "meta.json",
    "todo.json",
    "wip.jsonl",
    "replay.jsonl",
    "chat.jsonl",
];

/// 平面形态材料分布（BUG-20261220-012）：条目内在场 / 原位在场 / 两侧并存
/// （并存 = 滞留期间原位有新写入，两侧都是用户数据、无法合并）。
#[derive(Debug, Default)]
struct FlatSplit {
    in_entry: Vec<&'static str>,
    at_origin: Vec<&'static str>,
    both: Vec<&'static str>,
}

/// 平面形态原位材料寻址（[`FLAT_ARM_FILES`] 同序，只列在场项）。chat /
/// boundary 先走零副作用读位谓词、判在场后才取写位路径——`log_path` /
/// `boundary_path` 定形内联会给无记录的键物化锚 meta（见
/// [`trash_chat_log_in`] 守卫注释），在场键走快路径零写入。
fn flat_arm_origins(loc: &TrashLocations, key: &str) -> Vec<(&'static str, PathBuf)> {
    let mut out: Vec<(&'static str, PathBuf)> = Vec::new();
    for base in (loc.pending_candidates)(key) {
        let taking = base.with_extension("taking");
        if taking.exists() {
            out.push(("pending.taking", taking));
        }
        if base.exists() {
            out.push(("pending.sidecar", base));
        }
    }
    if (loc.boundary_exists)(key) {
        out.push(("boundary.jsonl", loc.boundary_path(key)));
    }
    let meta = loc.meta_path(key);
    if meta.exists() {
        out.push(("meta.json", meta));
    }
    let todo = loc.todo_path(key);
    if todo.exists() {
        out.push(("todo.json", todo));
    }
    let flat = loc.flat_positions(key);
    if flat.wip.exists() {
        out.push(("wip.jsonl", flat.wip));
    }
    if flat.replay.exists() {
        out.push(("replay.jsonl", flat.replay));
    }
    if (loc.log_exists)(key) {
        out.push(("chat.jsonl", loc.log_path(key)));
    }
    out
}

/// 条目 ∥ 原位的材料分布（原位寻址见 [`flat_arm_origins`]）。
fn flat_arm_split(loc: &TrashLocations, key: &str, entry: &Path) -> FlatSplit {
    let mut split = FlatSplit {
        in_entry: FLAT_ARM_FILES
            .iter()
            .copied()
            .filter(|n| entry.join(n).exists())
            .collect(),
        ..FlatSplit::default()
    };
    for (name, _) in flat_arm_origins(loc, key) {
        if !split.at_origin.contains(&name) {
            split.at_origin.push(name);
        }
    }
    split.both = FLAT_ARM_FILES
        .iter()
        .copied()
        .filter(|n| split.in_entry.contains(n) && split.at_origin.contains(n))
        .collect();
    split
}

/// 平面形态滞留条目判据（BUG-20261220-012）：材料分居条目与原位两侧，且
/// 对话主体不同时在两侧——删除事务在主体搬走前失败/崩溃留下的半成品
/// （主体在条目、原位干净 = 完整孤儿，按孤儿语义走；主体同在两侧 = 条目是
/// 另一份会话快照，不认领续作）。
fn is_stranded_flat(split: &FlatSplit) -> bool {
    !split.in_entry.is_empty() && !split.at_origin.is_empty() && !split.both.contains(&"chat.jsonl")
}

/// 平面形态滞留条目查找（BUG-20261220-012）：同键、无清单、无整树段、
/// 分布满足 [`is_stranded_flat`] 的条目，取最新一条。
fn find_stranded_flat_entry(
    loc: &TrashLocations,
    session_key: &str,
) -> Option<(PathBuf, FlatSplit)> {
    let mut hits: Vec<(PathBuf, FlatSplit)> = key_entry_dirs(loc, session_key)
        .into_iter()
        .filter(|path| !path.join(ENTRY_TREE_SEGMENT).exists())
        .filter(|path| read_manifest(path).is_none())
        .filter_map(|path| {
            let split = flat_arm_split(loc, session_key, &path);
            is_stranded_flat(&split).then_some((path, split))
        })
        .collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0));
    hits.pop()
}

/// BUG-20261220-013：恢复续作的两侧并存材料（条目内仍在场 ∥ 原位同件，
/// [`FLAT_ARM_FILES`] 同序）。rename 原子——本事务搬过去的件源即消失，两侧
/// 同在只可能是上次失败之后的新写入。全程只读：原位寻址只走零副作用谓词
/// 与纯公式。（核验先于锚回位与定形：无绑定锚此刻取不到 home，wip / replay
/// 按平面位核——定形新绑定的 home 此刻尚不存在，不可能有新写入。）
fn flat_resume_both_sides(loc: &TrashLocations, entry: &Path, key: &str) -> Vec<&'static str> {
    let pending = (loc.pending_candidates)(key);
    let home = (loc.record_home_of)(key);
    let flat = loc.flat_positions(key);
    let at_origin: Vec<&'static str> = [
        (
            "pending.taking",
            pending.iter().any(|p| p.with_extension("taking").exists()),
        ),
        ("pending.sidecar", pending.iter().any(|p| p.exists())),
        ("boundary.jsonl", loc.boundary_exists(key)),
        ("meta.json", loc.meta_path(key).exists()),
        ("todo.json", loc.todo_path(key).exists()),
        (
            "wip.jsonl",
            side_dst(home.as_deref(), crate::chat_log::home_files::WIP, &flat.wip).exists(),
        ),
        (
            "replay.jsonl",
            side_dst(
                home.as_deref(),
                crate::chat_log::home_files::REPLAY,
                &flat.replay,
            )
            .exists(),
        ),
        ("chat.jsonl", loc.log_exists(key)),
    ]
    .into_iter()
    .filter(|(_, there)| *there)
    .map(|(name, _)| name)
    .collect();
    FLAT_ARM_FILES
        .iter()
        .copied()
        .filter(|n| entry.join(n).exists() && at_origin.contains(n))
        .collect()
}

/// wip / replay 回带落点（typed → 树内固定名；存量扁平绑定 / 不分配档 →
/// 全局平面位）——续作核验与 [`trash_restore_in`] 搬移同一公式。
fn side_dst(home: Option<&Path>, home_name: &str, flat: &Path) -> PathBuf {
    match home {
        Some(h) => h.join(home_name),
        None => flat.to_path_buf(),
    }
}

/// 两侧并存核验的**目录对**判据（BUG-20261220-013）：目标目录在场但为空
/// 不算并存——空壳里没有可丢的数据，搬移前先摘掉（[`clear_empty_dir`]）；
/// 非空 = 失败之后原位有新写入。读不开按并存论（保守）。
fn dir_both_sides(src: &Path, dst: &Path) -> bool {
    src.exists()
        && dst.exists()
        && std::fs::read_dir(dst)
            .map(|mut it| it.next().is_some())
            .unwrap_or(true)
}

/// BUG-20261220-013：恢复续作的两侧并存拒绝文案（两条恢复臂共用）。
fn resume_both_sides_err(entry: &str, names: &[&str]) -> String {
    format!(
        "条目 {entry} 上次恢复中途失败，此后原位有新写入（{} 两侧并存，无法自动合并）——\
         条目保留、材料未动，二选一后重试：① 以条目内容为准：先备份并清空原位的这几件，\
         再重试恢复；② 放弃条目内的旧副本：直接在回收站清除该条目",
        names.join("、")
    )
}

/// 条目删除时刻（目录名前缀；不成形态 = None）。
fn entry_deleted_at_ms(entry: &Path) -> Option<u64> {
    entry
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(derive_from_entry_name)
        .map(|(ms, _)| ms)
}

/// 文件搬移 + 登记（回滚用）：缺席源跳过；搬移成功才入列（rename 原子，
/// Err = 未挪动）。
fn move_tracked(moves: &mut Vec<MovedMaterial>, from: &Path, to: &Path) -> Result<(), String> {
    if !from.exists() {
        return Ok(());
    }
    move_file_retry(from, to)?;
    moves.push((to.to_path_buf(), from.to_path_buf(), false));
    Ok(())
}

/// 平面形态删除失败收口（BUG-20261220-012）：逆序回滚已登记搬移。全部回滚
/// 成功 = 会话回到本次删除前（本次新建的条目随之清除；续作滞留条目则条目
/// 连同其原有材料保留）；任一项回滚未成 = **条目保留**（滞留材料是用户数据
/// ——可从回收站恢复，重试删除按滞留条目续作）。
fn abort_flat_arm(entry: &Path, moves: &[MovedMaterial], cause: String, fresh: bool) -> String {
    let entry_name = entry
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| entry.display().to_string());
    let stuck = rollback_moves(moves);
    if !stuck.is_empty() {
        return format!(
            "{cause}；回滚未成，材料滞留回收站条目 {entry_name}（{}）——可在回收站恢复，\
             重试删除按滞留条目续作",
            stuck.join("、")
        );
    }
    if fresh {
        let _ = nemesis_utils::fsutil::remove_dir_all_retry(entry);
    }
    if fresh {
        format!("{cause}（已回滚，会话未变动，可重试）")
    } else {
        format!("{cause}（已回滚，滞留条目保持原状，可重试）")
    }
}

/// 条目级平面文件字节合计（列表孤儿反推用）：平面四件 + pending 两态 +
/// ledger + capture 目录。
fn entry_flat_files_size(entry: &Path) -> u64 {
    ["chat.jsonl", "meta.json"]
        .iter()
        .chain(ENTRY_FLAT_FILES.iter())
        .map(|f| path_size(&entry.join(f)))
        .sum::<u64>()
        + path_size(&entry.join(ENTRY_FLAT_CAPTURE))
}

// ---------------------------------------------------------------------------
// 写侧：移入回收站
// ---------------------------------------------------------------------------

/// 把会话记录移入回收站，返回条目目录名。
///
/// v3 批次 5（7A 整树回收站）双形态：
/// - **整树形态**（锚 meta 带 home 路由锚，[`crate::session_home::resolve_home_anchor`]
///   同源判定）：记录面 + home 资产树 + 报文 llm/ + ledger + capture 整树
///   进**同一个**条目（`entry/home/` 整目录 rename + `entry/meta.json` 锚
///   meta + `entry/chat.jsonl` 平面 jsonl 残留——定形前旧半段，读侧 first-hit
///   树内优先遮蔽或树内记录缺席时的可见记录），连带删除后不留 home 目录。
///   ledger/capture **随树进站随树复活**（软删语义翻转：平面形态 ledger 摘
///   除不回带 / capture 直接删——整树形态显式翻转，恢复即回带）。C17 原子
///   序 = 清单先写 → 整树搬 → meta 最后搬（meta 是会话存在性开关，最后摘
///   除最小化半可见窗口），任一步失败**整体回滚**（树/平面 jsonl 搬回原位 +
///   条目清除）后诚实 Err；回滚未成 = 条目保留、Err 点名条目，重试删除按
///   滞留条目续作（BUG-20261219-029）。存量扁平绑定（锚无类型段）另收
///   平面材料（pending(+残留)/boundary/todo/ledger/capture + wip/replay，
///   BUG-20261219-026/028/030）；平面位寻址一律纯公式（BUG-20261219-027）。
/// - **平面形态**（无锚 / 锚缺类型段前的纯平面会话）：四件套 + wip/replay
///   （BUG-20261219-030）rename 进条目（ledger 摘除 + capture 跟随删，恢复
///   不回带）。搬移逐件登记，任一步失败（次要件 / 对话主体 / 清单写入）
///   逆序回滚后会话回到删除前；回滚未成 = 条目保留为滞留条目，重试删除
///   续作同一事务，滞留条目的恢复 = 删除事务的逆操作，两侧并存（滞留期间
///   原位有新写入）诚实拒绝（BUG-20261220-012）。两形态的全局平面 A3 两族
///   （busy 指令队列 / 通告 stash）不随条目走——不可逆线之后即时作废
///   （BUG-20261219-030）。
///
/// 全部缺席（从未物化的空会话）= 没有可恢复的东西 → 不建目录，返回
/// `Ok(None)`（删除即完成，handler 报 `trashed: false`）。
pub fn trash_chat_log(session_key: &str, source: &str) -> Result<Option<String>, String> {
    trash_chat_log_in(&TrashLocations::production(), session_key, source)
}

/// [`trash_chat_log`] 的注入形态（测试用；语义逐字节同源）。
pub fn trash_chat_log_in(
    loc: &TrashLocations,
    session_key: &str,
    source: &str,
) -> Result<Option<String>, String> {
    // 模式判定：live 锚 meta 的 home 路由锚（id + 类型段）齐全 = 整树形态
    // （typed 新建 + 存量扁平绑定都在内——后者的树在扁平位，拍板 4 原地
    // 公式重算）。锚缺席/不受控 = 平面形态（原行为）。
    let anchor = loc.anchor_of(session_key);
    if let Some((home_id, home_type)) = anchor {
        return trash_chat_log_tree_in(loc, session_key, source, &home_id, home_type);
    }

    // 守卫走零副作用读位判定（写位 log_path/boundary_path 定形内联会给
    // 幽灵键物化锚 meta（落平面位）→ src_meta.exists() 自激命中 → 移走
    // 刚物化的锚 → 幽灵条目（唯一载荷 = 锚 meta）；与 ledger 摘除走读侧
    // 候选同纪律，chat_log_exists/boundary_exists 注释明文读位消费场景）。
    // meta_path 纯 join、todo_path 生产实现 = candidates find + 公式回落
    // （纯读零定形），两者 .exists() 安全。守卫命中后才走下方写位定址
    // （真实在场会话行为零变化）。
    let jsonl_present = (loc.log_exists)(session_key);
    let meta_present = loc.meta_path(session_key).exists();
    let boundary_present = (loc.boundary_exists)(session_key);
    let todo_present = loc.todo_path(session_key).exists();
    if !jsonl_present && !meta_present && !boundary_present && !todo_present {
        return Ok(None);
    }

    // BUG-20261220-012：上次删除中途滞留的条目（搬移失败回滚未成或进程
    // 崩溃——部分材料在条目内、对话主体仍在原键、无清单）：重试删除续作
    // 同一事务，不另开条目。旧实现无回滚、清单最后写：次要件搬移失败后
    // 已进条目的材料原地遗留成无清单条目，重试另开条目 = 同键材料分居两
    // 份条目（旧条目的次要件恢复受限）。
    let stranded = find_stranded_flat_entry(loc, session_key);
    let fresh = stranded.is_none();
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let new_name = entry_dir_name(session_key, now_ms);
    let entry = match &stranded {
        Some((p, _)) => p.clone(),
        None => create_entry_dir(loc, &new_name)?,
    };
    if let Some((_, split)) = &stranded {
        // 续作前提：每件材料只在条目内或原位之一。两侧并存 = 滞留期间原位
        // 有新写入（两侧都是用户数据、无法合并）——诚实拒绝：先在回收站
        // 恢复该条目（恢复同样要求并存材料先备份清空）或直接清除它。
        let entry_name = entry
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !split.both.is_empty() {
            // 滞留条目的恢复对并存材料同样拒绝（见 trash_restore_in）——两条
            // 出路如实点名，不把用户指向一条走不通的「恢复」。
            return Err(format!(
                "上次删除未完成的回收站条目 {entry_name} 仍滞留本会话材料，且滞留期间原位有新写入\
                 （{} 两侧并存，无法自动合并）——二选一后重试删除：① 备份并清空原位的这几件，\
                 在回收站恢复该条目；② 直接在回收站清除该条目（条目内这几件的旧副本随之丢弃）",
                split.both.join("、")
            ));
        }
        // 续作是新事务：上次遗留的恢复标记作废（否则后续恢复会把它当
        // 「自己的半成品」跳过冲突检测）。作废不了 = 不续作（材料未动）。
        if let Err(e) = nemesis_utils::fsutil::remove_file_retry(entry.join(RESTORE_MARKER_FILE)) {
            return Err(format!(
                "作废滞留条目内的恢复标记失败（条目原样，可重试）: {e}"
            ));
        }
    }

    // BUG-20261215-010：pending sidecar（L22 snooze 排队）+ `.taking` 崩溃
    // 残留随条目进站。滞留危害：软删窗口内 drain_orphan_pending 的「会话
    // 已删除」臂只认 jsonl 缺席，不区分硬删（不可恢复）与回收站（90d 可
    // 恢复）——pending 滞留原点会在下一个 sweep tick 被作废（take 后丢弃
    // 防复活语义），restore 后唤醒重放空队，💤 回执「恢复后自动投递」
    // 破约且恢复行空响。随条目进站 = 滞留形态不出现（pending_sessions()
    // 不再列出该键，drain 天然跳过），restore 带回排队、唤醒重放完整。
    // 次要件纪律：先于 jsonl（不可逆线）移动，失败可重试收敛。
    //
    // BUG-20261219-025：搬移按「候选 × 各自 `.taking` 派生」收集
    // （with_extension 同 [`crate::chat_log::delete_session_pending`] /
    // take 的派生纪律）。旧实现 zip 固定槽位名 ["pending.sidecar",
    // "pending.taking"]，假设候选形态是 [base, taking]——那只与测试注入
    // 面一致；生产闭包 = pending_read_candidates = [home_base, flat_base]
    // （无 .taking 项），后果：①`.taking` 崩溃残留从不进站（滞留原点 →
    // pending_sessions 仍列出 → drain「会话已删除」臂在恢复窗口内
    // take+丢弃 → restore 排队丢失，恰是 010 要消灭的形态）；②typed 会话
    // 的候选[1]（平面 base）被错标进 taking 槽位名，restore 落到
    // with_extension("taking") 残留路径。写侧单点分派保证 pending 至多
    // 一根在场（含残留），单槽位语义成立。（收集实现 = [`flat_arm_origins`]。）
    //
    // BUG-20261127-031：移动顺序 = 次要件在前、jsonl（对话主体）最后。
    // 不可逆线是「jsonl 离开 session_logs」——此后 sessions.list 扫不到该
    // 会话，move_file_retry 的 Err 上浮就成了调用方无重试路径的误报（会话
    // 看似报错实际已收走）。
    //
    // BUG-20261219-030：wip 中断现场 / replay 台账属记录面，同列次要件随条目
    // 进站（恢复回带）。旧实现级联面早于这两族上线——滞留原位无任何清扫
    // 臂：同键重建的会话首轮 consume_previous 读到前任「中断现场」被要求
    // 续做前任未完成的工作，已删对话的完整请求投影（含历史正文）仍可读。
    //
    // BUG-20261220-012：搬移逐件登记（顺序与寻址单一来源
    // [`flat_arm_origins`]），任一步失败——次要件 / 对话主体 / 下方清单
    // 写入——逆序回滚，会话回到本次删除前；回滚未成 = 条目保留为滞留
    // 条目，重试按上方续作。
    let flat = loc.flat_positions(session_key);
    let mut moves: Vec<MovedMaterial> = Vec::new();
    let abort = |moves: Vec<MovedMaterial>, e: String| abort_flat_arm(&entry, &moves, e, fresh);
    for (name, from) in flat_arm_origins(loc, session_key) {
        if let Err(e) = move_tracked(&mut moves, &from, &entry.join(name)) {
            return Err(abort(moves, e));
        }
    }

    // 清单字段取自条目内（搬移之后）：标题 / 六件字节合计（pending 两态
    // 不计，口径不变）/ todo 在场标记；meta 解析失败不阻塞移入。
    let title = std::fs::read_to_string(entry.join("meta.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<SessionMeta>(&raw).ok())
        .and_then(|m| m.title);

    let manifest = TrashManifest {
        original_session_key: session_key.to_string(),
        display_id: display_id_of(session_key),
        title,
        // 续作沿用滞留条目的删除时刻（目录名前缀同源）。
        deleted_at_ms: match &stranded {
            Some((p, _)) => entry_deleted_at_ms(p).unwrap_or(now_ms),
            None => now_ms,
        },
        message_count: count_nonempty_lines(&entry.join("chat.jsonl")),
        bytes: [
            "boundary.jsonl",
            "meta.json",
            "todo.json",
            "wip.jsonl",
            "replay.jsonl",
            "chat.jsonl",
        ]
        .iter()
        .map(|f| path_size(&entry.join(f)))
        .sum(),
        source: source.to_string(),
        todo: entry.join("todo.json").exists(),
        tree: false,
        home_id: None,
        home_type: None,
    };
    // 清单最后写，失败同样回滚：对话主体此刻已在条目内，清单写不进去 =
    // 会话从列表消失、回收站里只剩恢复受限的孤儿条目（复合通道键的孤儿
    // 不可恢复）。回滚把对话主体搬回，会话照旧可见、可重试。
    if let Err(e) = write_manifest(&entry, &manifest) {
        return Err(abort(moves, e));
    }

    // BUG-20261219-030：A3 两族（busy 指令队列 / 通告 stash，含 `.taking` /
    // `.mirror.tmp` 残留）在不可逆线之后即时作废。旧口径「不认领、交
    // sweeper『会话已删 = 作废』臂」有窗口——sweeper 是 gateway 内 10s tick
    // （headless `run` 没有），窗口内同键重建的会话 hydrate 会把前任持有区
    // 收走注入。A3 无投递承诺、不随恢复回带（R6188 口径），故作废而非
    // 进站；作废先于不可逆线会让失败回滚的删除白丢在世会话的持有区。
    // 作废失败只 warn（删除已不可逆；残留交 sweeper 兜底）。
    for (path, e) in chat_log::void_a3_at(&flat.iqueue, &flat.notices) {
        tracing::warn!(
            "[chat_trash] Failed to void A3 sidecar {}: {}",
            path.display(),
            e
        );
    }

    // FTS 懒索引：jsonl 已离开 session_logs，摘除索引登记——同键复用（复合
    // 通道键同节点同 chat 重开真实可达）的增量插入不得以旧 DB 行为基线推
    // seq（与 delete_chat_log 的级联清理同族；见 history_search::invalidate_session）。
    #[cfg(feature = "history-search")]
    crate::history_search::invalidate_session(session_key);

    // 审计账本（event_ledger）随软删级联摘除（2026-11-19 删除残留修复）——
    // 与硬删（delete_chat_log）同语义对齐：回收站已收走对话本体，ledger
    // 不跟走会以孤儿滞留到 30 天 TTL 才被清扫，且同键重建的会话不得继承
    // 前任审计事件。恢复（trash_restore）不回带 ledger——回收站承诺恢复的
    // 是对话本体（chat/boundary/meta/todo 四件套 + pending sidecar
    // BUG-20261215-010），审计账本以删除时刻为
    // 终点不随恢复复活（删除期间无新事件，账本空档如实反映）。
    // v3 批次 1（2026-11-28）：摘除寻址走读侧候选（零副作用不触发定
    // 形）——执行时点在四件套移走之后，锚 meta 已进回收站，旧实现的写位
    // ledger_path（定形内联）在此会给已删会话重绑新 id + 物化第二 home +
    // 重造锚 meta（假 occupied：恢复假冲突 / purge 假重生 / 孤儿树残留
    // 的病根；与 delete_chat_log 候选删除同纪律）。
    // v3 批次 5 边界注记：本摘除面只属于平面形态——整树形态的 ledger 在
    // 树内随树进站随树恢复（语义翻转见 [`TrashManifest::tree`]）。
    for lpath in (loc.ledger_remove_targets)(session_key) {
        if let Err(e) = nemesis_utils::fsutil::remove_file_retry(&lpath) {
            tracing::warn!(
                "[chat_trash] Failed to delete ledger {}: {}",
                lpath.display(),
                e
            );
        }
    }

    // 诊断捕获（capture）跟随删（2026-11-19 删除残留修复）：capture 目录
    // 是会话内容的副本（工具入参/回执全文），隐私清理语义下软删必须同步
    // 清；不进回收站（诊断证据非对话本体，恢复承诺只覆盖四件套）。失败
    // 降级交 capture 族 TTL 清扫兜底。整树形态不消费（树内 capture 随树
    // 同进同出，语义翻转）。
    crate::capture_sink::remove_capture_at(&loc.capture_root, session_key);

    // 会话错误记录跟随删（BUG-20261215-013）：episode 行含全量对话快照
    // （messages+tool_defs），比 capture 的工具证据更敏感——同隐私清理
    // 语义（「会话内容的副本，软删必须同步清」）级联过滤。目录按 workspace
    // 真相源寻址（dir_for），与会话形态无关（平面/整树都落工作区级按日
    // 文件，故整树臂同样级联——树内随树进站的翻转语义不适用）。失败
    // fail-open（行留存交后续删除/purge 重试），不影响软删主流程。
    crate::r#loop::session_error_recorder::SessionErrorRecorder::forget_session_in(
        &crate::r#loop::session_error_recorder::dir_for(&loc.workspace),
        session_key,
    );

    // 返回实际占位条目名：同毫秒双删时第二删落在 `name-2` 槽位，返回循环前
    // 的 `name` 会让调用方拿到第一删的名字——按名 purge/restore 会误指前删
    //（CI Linux 快机同毫秒实证，Windows 慢盘天然跨毫秒测不出来）。
    Ok(Some(
        entry
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(new_name),
    ))
}

/// 整树形态移入（C17 原子序：清单先写 → 存量平面材料 → 整树搬 → 平面
/// jsonl → meta 最后搬，失败整体回滚）。语义见 [`trash_chat_log_in`] 文档。
fn trash_chat_log_tree_in(
    loc: &TrashLocations,
    session_key: &str,
    source: &str,
    home_id: &str,
    home_type: Option<String>,
) -> Result<Option<String>, String> {
    let tree_src = loc.home_tree_path(home_type.as_deref(), home_id);
    let tree_present = tree_src.is_dir();
    let meta_src = loc.meta_path(session_key);
    let meta_present = meta_src.is_file();
    if !tree_present && !meta_present {
        return Ok(None);
    }

    // 平面位一律走纯公式（BUG-20261219-027）：写位 log_path 定形内联会把
    // id-only 锚升格 typed（锚与资产树解绑）；typed 会话的写位 = 树内路径，
    // 当平面位用会把树内字节重复计入清单。
    let flat = loc.flat_positions(session_key);
    let flat_present = flat.log.is_file();
    // BUG-20261219-026/028：存量扁平绑定（无类型段）的记录面留全局平面
    // 位——随条目进站（滞留原位 = 排队被 drain 作废 / ledger·boundary 被
    // 同键重建的会话继承 / capture 隐私面滞留到 TTL）。typed 会话的这些
    // 文件在树内随树走，平面位不属它，恒不收。wip / replay 两族同属
    // 平面记录面（BUG-20261219-030），在 flat_materials 清单内同进同出。
    let materials = if home_type.is_none() {
        flat_materials(&flat)
    } else {
        Vec::new()
    };

    // BUG-20261219-029：上次删除中途滞留的条目（回滚未成或进程崩溃——材料
    // 留在条目内、锚 meta 仍在原键）：重试删除续作同一事务，不另开条目。
    let stranded = find_stranded_entry(loc, session_key, home_id, home_type.as_deref());
    let fresh = stranded.is_none();
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let new_name = entry_dir_name(session_key, now_ms);
    let entry = match &stranded {
        Some(p) => p.clone(),
        None => create_entry_dir(loc, &new_name)?,
    };
    let tree_in_entry = entry.join(ENTRY_TREE_SEGMENT);
    let jsonl_in_entry = entry.join("chat.jsonl");
    if !fresh {
        // 续作前提：每件材料只在条目内或原位之一。两侧并存 = 滞留期间原键
        // 有新写入（树重建 / 新排队 / 新对话），两侧都是用户数据、无法合并
        // ——诚实拒绝，先在回收站恢复该条目再重试删除。
        let entry_name = entry
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let diverged = (tree_in_entry.is_dir() && tree_present)
            || (jsonl_in_entry.is_file() && flat_present)
            || materials
                .iter()
                .any(|m| entry.join(m.name).exists() && m.flat.exists());
        if diverged {
            return Err(format!(
                "上次删除未完成的回收站条目 {entry_name} 仍滞留本会话材料，且滞留期间原位有新写入\
                 （两侧并存无法合并）——请先在回收站恢复该条目，再重试删除"
            ));
        }
        // 续作是新事务：上次遗留的恢复标记作废（否则后续恢复会把它当
        // 「自己的半成品」跳过冲突检测）。作废不了 = 不续作（材料未动）。
        if let Err(e) = nemesis_utils::fsutil::remove_file_retry(entry.join(RESTORE_MARKER_FILE)) {
            return Err(format!(
                "作废滞留条目内的恢复标记失败（条目原样，可重试）: {e}"
            ));
        }
    }

    // 移动前抓取清单字段（C17 清单先写——所有展示性字段先算好；续作时
    // 删除时刻沿用滞留条目的）。
    let title = std::fs::read_to_string(&meta_src)
        .ok()
        .and_then(|raw| serde_json::from_str::<SessionMeta>(&raw).ok())
        .and_then(|m| m.title);
    // 记录面计数（读侧 first-hit 同序——见 record_read_candidates）：树内
    // chat_log（原位，或续作时已进条目的树）→ 平面 jsonl（定形前旧半段）→
    // 条目内 jsonl（续作已进站）。树在场但树内无记录不截断回落链（存量
    // 扁平绑定的资产树不含聊天记录，记录在平面位）。
    let tree_log_count = |tree: &Path| -> Option<u64> {
        let log = tree_chat_log_path(tree);
        log.is_file().then(|| count_nonempty_lines(&log))
    };
    let message_count = [
        tree_present.then(|| tree_log_count(&tree_src)).flatten(),
        tree_in_entry
            .is_dir()
            .then(|| tree_log_count(&tree_in_entry))
            .flatten(),
        flat_present.then(|| count_nonempty_lines(&flat.log)),
        jsonl_in_entry
            .is_file()
            .then(|| count_nonempty_lines(&jsonl_in_entry)),
    ]
    .into_iter()
    .flatten()
    .next()
    .unwrap_or(0);
    let mut bytes = path_size(&tree_src)
        + path_size(&tree_in_entry)
        + path_size(&meta_src)
        + path_size(&flat.log)
        + path_size(&jsonl_in_entry);
    let mut todo = false;
    for m in &materials {
        let in_entry = entry.join(m.name);
        todo |= m.name == "todo.json" && (m.flat.exists() || in_entry.exists());
        bytes += path_size(&m.flat) + path_size(&in_entry);
    }

    let manifest = TrashManifest {
        original_session_key: session_key.to_string(),
        display_id: display_id_of(session_key),
        title,
        deleted_at_ms: match &stranded {
            Some(p) => read_manifest(p).map(|m| m.deleted_at_ms).unwrap_or(now_ms),
            None => now_ms,
        },
        message_count,
        bytes,
        source: source.to_string(),
        // 平面 todo 副本只在存量扁平绑定时进站（typed 的 todo 恒在树内，
        // 无平面副本——标记位如实 false）。
        todo,
        tree: true,
        home_id: Some(home_id.to_string()),
        home_type: home_type.clone(),
    };
    // ① 清单先写（C17）：条目可见性锚点先落——任一后续步骤失败，条目
    // 仍可被列表诚实呈现（清单描述的移动要么没开始要么已回滚/滞留）。
    if let Err(e) = write_manifest(&entry, &manifest) {
        if fresh {
            // 尚未搬任何材料：新条目只可能是空目录，清掉不留 0 字节孤儿。
            let _ = nemesis_utils::fsutil::remove_dir_all_retry(&entry);
        }
        return Err(e);
    }
    // 搬移登记（回滚用）：任一步失败 → 逆序搬回原位；回滚未成 = 条目保留。
    let mut moves: Vec<MovedMaterial> = Vec::new();
    let abort = |moves: Vec<MovedMaterial>, e: String| abort_tree_arm(&entry, &moves, e, fresh);

    // ①-b 存量平面材料（次要件先行：失败时主体未动，会话仍可见、重试
    // 收敛——BUG-20261127-031 的顺序纪律）。
    for m in &materials {
        if !m.flat.exists() {
            continue;
        }
        let in_entry = entry.join(m.name);
        if let Err(e) = move_flat_material(&m.flat, &in_entry, m.is_dir) {
            return Err(abort(moves, e));
        }
        moves.push((in_entry, m.flat.clone(), m.is_dir));
    }

    // ② 整树搬（rename 元数据操作；树缺席 = meta-only 条目 / 续作已进站
    // 跳过）。
    if tree_present && let Err(e) = move_dir_retry(&tree_src, &tree_in_entry) {
        return Err(abort(moves, e));
    }
    if tree_present {
        moves.push((tree_in_entry.clone(), tree_src.clone(), true));
    }
    // 树搬走后摘空壳父目录（agents/{type}/{id}/ 与 agents/{type}/——best
    // effort 非空即败 rmdir：残留其他会话/并发写入时诚实留下，竞态护栏）。
    // 恒只摘两层（{id}、{type}），`agents/` 共享根不碰（扁平存量 home 同住
    // 此根；真空了由下次物化按需重建）。
    if tree_present {
        let mut shell = tree_src.parent().map(Path::to_path_buf);
        for _ in 0..2 {
            let Some(dir) = shell.take() else { break };
            if dir.file_name().is_none() {
                break;
            }
            let _ = std::fs::remove_dir(&dir); // 非空即败 = 护栏
            shell = dir.parent().map(Path::to_path_buf);
        }
    }

    // ③ 平面 jsonl（定形前旧半段——树内优先已遮蔽或树内记录缺席时它是
    // 读侧可见记录）：随条目走，tree arm = 会话全部记录位的完整快照。
    if flat_present && let Err(e) = move_file_retry(&flat.log, &jsonl_in_entry) {
        return Err(abort(moves, e));
    }
    if flat_present {
        moves.push((jsonl_in_entry.clone(), flat.log.clone(), false));
    }

    // ④ meta 最后搬（C17）：锚 meta 是会话存在性开关，最后摘除最小化
    // 「会话半可见」窗口。失败 = 整体回滚（已挪动的全部搬回原位）。
    if meta_present && let Err(e) = move_file_retry(&meta_src, &entry.join("meta.json")) {
        return Err(abort(moves, e));
    }

    // BUG-20261219-030：存量扁平绑定的 A3 两族（busy 指令队列 / 通告
    // stash）在全局平面位——不可逆线（锚 meta 已摘、回滚不再可能）之后
    // 即时作废（平面形态软删臂同款；提前到搬移段会让失败回滚的删除白丢
    // 在世会话的持有区）。typed 会话的 A3 在树内随整树进站回带，不在此面。
    if home_type.is_none() {
        for (path, e) in chat_log::void_a3_at(&flat.iqueue, &flat.notices) {
            tracing::warn!(
                "[chat_trash] Failed to void A3 sidecar {}: {}",
                path.display(),
                e
            );
        }
    }

    // FTS 懒索引摘除（与平面形态同族；jsonl 已随树离开读侧候选位）。
    #[cfg(feature = "history-search")]
    crate::history_search::invalidate_session(session_key);

    // 整树形态显式翻转面（不做什么也是语义）：typed 会话的 ledger / capture
    // 都在树内随树进站、恢复随树回带（平面形态 = ledger 摘除不回带 /
    // capture 直接删；存量扁平绑定的平面 ledger/capture 随 ①-b 进站回带）。
    // 报文 llm/ 同树生死（新②：树内资产不单独设 TTL）。
    // 例外：会话错误记录不在树内（工作区级按日文件，BUG-20261215-013）——
    // 隐私清理语义与形态无关，整树软删同样级联过滤。
    crate::r#loop::session_error_recorder::SessionErrorRecorder::forget_session_in(
        &crate::r#loop::session_error_recorder::dir_for(&loc.workspace),
        session_key,
    );

    Ok(Some(
        entry
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(new_name),
    ))
}

/// 条目目录原子占位（同毫秒双删防覆盖）：create_dir 占位 + `-2`/`-3` 换
/// 槽位。绝不复用已有目录——复用会让第二次 move 覆掉第一删的材料（真丢
/// 件）。返回实际占位路径。
fn create_entry_dir(loc: &TrashLocations, name: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(loc.trash_root()).map_err(|e| format!("创建回收站根目录失败: {e}"))?;
    let mut n = 1u32;
    loop {
        let candidate = if n == 1 {
            loc.trash_root().join(name)
        } else {
            loc.trash_root().join(format!("{name}-{n}"))
        };
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(format!("创建回收站目录失败: {e}")),
        }
    }
}

/// 清单原子写（write_file_atomic）：trash.json 是回收站条目的可见性清单，
/// 半截 = 条目从列表静默消失（材料还在 entry 里但读不出清单）。
fn write_manifest(entry: &Path, manifest: &TrashManifest) -> Result<(), String> {
    let raw = serde_json::to_string_pretty(manifest).map_err(|e| format!("清单序列化失败: {e}"))?;
    nemesis_utils::file::write_file_atomic(
        &entry.join("trash.json").to_string_lossy(),
        raw.as_bytes(),
        0o644,
    )
    .map_err(|e| format!("清单写入失败: {e}"))
}

// ---------------------------------------------------------------------------
// 读侧：列表
// ---------------------------------------------------------------------------

/// 列出回收站全部条目（新删在前）。清单缺席的孤儿目录诚实列出（`orphan:
/// true`，字段按目录名反推）。跳过非目录项；不因个别目录读取失败整体失败。
pub fn trash_list() -> Vec<serde_json::Value> {
    trash_list_in(&TrashLocations::production())
}

/// [`trash_list`] 的注入形态（测试用；语义逐字节同源）。
pub fn trash_list_in(loc: &TrashLocations) -> Vec<serde_json::Value> {
    let root = loc.trash_root();
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return out; // 根目录不存在 = 空回收站
    };
    for e in entries.flatten() {
        // BUG-20261127-038：链接条目跳过（BUG-20261127-033 同款守卫纪律）
        // ——junction 条目会按目标形态进清单（读侧穿链接披露外部目录内容），
        // 「不确定的东西不动」。file_type 非跟随；读取失败按不可信跳过。
        if e.file_type().map(|ft| ft.is_symlink()).unwrap_or(true) {
            continue;
        }
        let path = e.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let manifest = read_manifest(&path);
        let (key, deleted_at_ms, orphan) = match &manifest {
            Some(m) => (m.original_session_key.clone(), m.deleted_at_ms, false),
            None => match derive_from_entry_name(name) {
                Some((ms, k)) => (k, ms, true),
                None => continue, // 目录名都不成形态：彻底不可解，跳过
            },
        };
        let (message_count, bytes) = match &manifest {
            Some(m) => (m.message_count, m.bytes),
            None => {
                // 孤儿条目（清单缺失）反推：条目级平面文件（四件套 + pending
                // + ledger + capture）逐个合计；整树残骸（`home/` 在场 =
                // 清单丢失的整树条目）按树内 chat_log 数行 + 整树递归字节，
                // 条目级平面文件另计。
                let home = path.join(ENTRY_TREE_SEGMENT);
                if home.is_dir() {
                    (
                        count_nonempty_lines(&tree_chat_log_path(&home)),
                        dir_size_recursive(&home) + entry_flat_files_size(&path),
                    )
                } else {
                    (
                        count_nonempty_lines(&path.join("chat.jsonl")),
                        entry_flat_files_size(&path),
                    )
                }
            }
        };
        let title = match &manifest {
            Some(m) => m.title.clone(),
            None => std::fs::read_to_string(path.join("meta.json"))
                .ok()
                .and_then(|raw| serde_json::from_str::<SessionMeta>(&raw).ok())
                .and_then(|m| m.title),
        };
        let source = manifest.map(|m| m.source).unwrap_or_default();
        out.push(json!({
            "entry": name,
            "original_session_key": key,
            "display_id": display_id_of(&key),
            "title": title,
            "deleted_at_ms": deleted_at_ms,
            "message_count": message_count,
            "bytes": bytes,
            "source": if source.is_empty() { "unknown" } else { &source },
            "orphan": orphan,
        }));
    }
    out.sort_by(|a, b| {
        let ka = (
            a["deleted_at_ms"].as_u64().unwrap_or(0),
            a["entry"].as_str().unwrap_or_default(),
        );
        let kb = (
            b["deleted_at_ms"].as_u64().unwrap_or(0),
            b["entry"].as_str().unwrap_or_default(),
        );
        kb.cmp(&ka)
    });
    out
}

// ---------------------------------------------------------------------------
// 恢复 / 清除
// ---------------------------------------------------------------------------

/// 回收站条目内整树子目录名。条目**自有格式**（`trash.json` 清单 +
/// `home/` 整树 + 平面四件套），不是 workspace 树形状——与 nemesis-path
/// 词表无关，格式知识本地承载；搬入（[`trash_tree_in`]）与恢复
/// （[`trash_restore_in`] / 孤儿反推 / 树判别）两端同源。
const ENTRY_TREE_SEGMENT: &str = "home";

/// 恢复事务标记文件名（复评）：条目目录内、首次 rename 前写入、
/// 成功随整目录删除消失；语义见 [`trash_restore_in`]。
const RESTORE_MARKER_FILE: &str = "restore-in-progress.json";

/// [`RESTORE_MARKER_FILE`] 的内容。只记目标键，不记已移动清单——续作按盘面
/// 事实对账（rename 同卷原子：源消失 = 目标在场），落盘清单反而多一个
/// 「rename 成功但清单未更新」的不一致窗口。
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct RestoreMarker {
    /// 本次恢复事务的目标键。
    target_key: String,
}

/// 恢复条目到原键（或 `new_sid` 改名后的新 web 键）。
///
/// 返回两态（都是 `Ok`，handler 按字段转前端）：
/// - `{"restored": <key>,...}` —— 移回成功（含 project_id/project_path/title
///   投影，handler 据此重挂项目归属或摘除陈旧字段）；
/// - `{"conflict": true, "suggested_sid":...}` —— 目标已存在（结构化冲突，
///   拒绝 + 提示；前端提示界面带 `new_sid` 重试即改名恢复）。
///
/// 改名恢复**仅限 web 会话键**（`agent:main:session:` 前缀）；复合通道键
/// （cluster B 端 `node/chat`）语义非裸 sid，诚实拒绝。孤儿目录（清单缺失）
/// 反推键是有损的：非 web 键拒绝恢复。
pub fn trash_restore(entry: &str, new_sid: Option<&str>) -> Result<serde_json::Value, String> {
    trash_restore_in(&TrashLocations::production(), entry, new_sid)
}

/// [`trash_restore`] 的注入形态（测试用；语义逐字节同源）。
pub fn trash_restore_in(
    loc: &TrashLocations,
    entry: &str,
    new_sid: Option<&str>,
) -> Result<serde_json::Value, String> {
    if !valid_entry_name(entry) {
        return Err(format!("非法条目名: {entry:?}"));
    }
    let entry_dir = loc.trash_root().join(entry);
    if !entry_dir.is_dir() {
        return Err(format!("回收站条目不存在: {entry}"));
    }

    let manifest = read_manifest(&entry_dir);
    // v3 批次 5 整树形态分派：清单 `tree:true` 或条目含 `home/` 子目录
    // （清单丢失的整树条目——按平面协议恢复会假成功只还 meta、树滞留
    // 条目成孤儿）。整树恢复需要清单重算树落点（C16 三元组），孤儿整树
    // 条目诚实拒绝（可 purge 清除）。
    let is_tree_entry = manifest
        .as_ref()
        .map(|m| m.tree)
        .unwrap_or_else(|| entry_dir.join(ENTRY_TREE_SEGMENT).is_dir());
    if is_tree_entry {
        let Some(m) = manifest else {
            return Err(format!(
                "回收站条目 {entry} 缺少 trash.json 清单——整树条目的树落点不可重算，\
                 不支持恢复（可 purge 清除）"
            ));
        };
        return trash_restore_tree_in(loc, entry, entry_dir.clone(), m, new_sid);
    }
    let original_key = match &manifest {
        Some(m) => m.original_session_key.clone(),
        None => match derive_from_entry_name(entry) {
            Some((_, k)) if k.starts_with(WEB_SESSION_KEY_PREFIX) => k, // web 键反推无损
            Some((_, k)) => {
                return Err(format!(
                    "孤儿目录 {entry} 反推键 {k:?} 有损（复合通道键不支持孤儿恢复）"
                ));
            }
            None => return Err(format!("回收站条目不可解: {entry}")),
        },
    };

    // 决定目标键：原名 or 改名（web 键限定）。
    let (target_key, renamed) = match new_sid {
        None => (original_key.clone(), false),
        Some(sid) => {
            if !original_key.starts_with(WEB_SESSION_KEY_PREFIX) {
                return Err("复合通道键不支持改名恢复（键语义非裸 session id）".to_string());
            }
            let sanitized = SessionStore::sanitize_session_id(sid);
            if sanitized.is_empty() {
                return Err("新 session id 为空".to_string());
            }
            (format!("{WEB_SESSION_KEY_PREFIX}{sanitized}"), true)
        }
    };

    // 恢复事务标记（复评）：三段 rename 中途失败会把一部分
    // 材料留在目标键（chat 最先移、通常已过去）——不识别的话，重试的冲突
    // 检测把自己的半成品当成「别的会话占位」（conflict:true 永久卡死原名
    // 恢复），用户改道改名恢复更会把剩余材料移到另一个键（chat 留原键、
    // boundary/meta 去新键 = 会话分裂还报成功）。标记在首次 rename 前写入，
    // 成功随整目录删除一起消失；失败保留条目 + 标记 = 可重试。续作三态：
    // - 同目标 = 上次半途失败的重试：目标上的占用是本事务自己的半成品，
    //   跳过冲突检查续作；
    // - 换目标 = 改道：旧目标已有任何一件材料 = 已分裂，改道必然造出会话
    //   分裂，诚实拒绝；旧目标干净 = 上次死在第一个 rename 前，允许改道
    //   （标记下面覆写）；
    // - 无标记 = 全新恢复。标记在但读不出（半截 JSON）同此：标记只在移动
    //   开始前写入（换目标覆写同样先于移动且已核实旧目标干净），写坏 = 死
    //   在移动前、材料全在条目内——按全新处理，覆写坏标记。
    //   （不变量：标记写入永远不进移动循环。）
    let marker_path = entry_dir.join(RESTORE_MARKER_FILE);
    let marker: Option<RestoreMarker> = std::fs::read_to_string(&marker_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok());
    let resuming = match &marker {
        Some(m) if m.target_key == target_key => true,
        Some(m) => {
            // 读位零副作用（log/boundary 走在场谓词——log_path/boundary_path
            // 写侧带定形副作用，读位误用会给目标键造锚，见字段文档）；
            // meta 纯平面公式无副作用。
            let split = loc.log_exists(&m.target_key)
                || loc.boundary_exists(&m.target_key)
                || loc.meta_path(&m.target_key).exists();
            if split {
                return Err(format!(
                    "条目 {entry} 的恢复曾在目标 {} 中途失败（材料已分裂到该键），\
                     换键恢复会造出会话分裂——请用与上次相同的目标重试完成",
                    m.target_key
                ));
            }
            false
        }
        None => false,
    };

    // BUG-20261220-012：平面形态滞留条目（无清单 + 材料分居条目与原位两侧
    // + 对话主体不同时在两侧）= 删除事务中途失败/崩溃留下的半成品——
    // 恢复 = 删除事务的逆操作：条目内材料回原键、原位材料不动。旧实现把
    // 「原键对话主体在场」当目标已占位报 conflict:true（原键恢复永久卡
    // 死），改名恢复则把次要件搬到另一个键（会话分裂还报成功）。原位寻址
    // 只在读位谓词判在场后取写位路径（幽灵键零定形，同删除臂纪律）。
    let stranded_split = match manifest
        .is_none()
        .then(|| flat_arm_split(loc, &original_key, &entry_dir))
    {
        Some(s) if is_stranded_flat(&s) => Some(s),
        _ => None,
    };
    if let Some(split) = &stranded_split {
        if renamed {
            return Err(format!(
                "条目 {entry} 是删除中途滞留的条目（材料与对话主体分居两侧）——\
                 材料只能回原键，不支持改名恢复"
            ));
        }
        if !split.both.is_empty() {
            return Err(format!(
                "条目 {entry} 滞留期间原位有新写入（{} 两侧并存，无法自动合并）——\
                 条目保留，请先备份并清空原位后重试（或直接清除该条目）",
                split.both.join("、")
            ));
        }
    }

    // BUG-20261220-013：续作先核两侧并存（条目内仍在场 ∥ 原位同件）——平面
    // 形态无回滚，失败后会话已重新可见，两侧同在只可能是失败之后的新写入，
    // 续作照搬会覆盖它还报成功。只读核验，先于任何搬移与定形。
    if resuming {
        let both = flat_resume_both_sides(loc, &entry_dir, &target_key);
        if !both.is_empty() {
            return Err(resume_both_sides_err(entry, &both));
        }
    }

    // 冲突检测：目标 jsonl 或 meta 已存在 = 该会话已物化（meta 单独存在 =
    // 建了但没消息的会话，同样拦截）。boundary 是审计 sidecar，clear 截断
    // 保留文件，不参与冲突判定（恢复覆盖之）。续作路径跳过——目标上的占用
    // 是本事务自己的半成品。判据语义与 [`crate::chat_log::session_occupied`]
    // 对齐（jsonl ∥ meta）；jsonl 在场走零副作用谓词 [`Self::log_exists`]
    // （log_path 读位误用会定形目标键 → 锚 meta 落盘 → 下半句恒真 =
    // spurious conflict，生产 sessions_trash 回归三连红病根）。滞留条目
    // 跳过——原键的对话主体就是本条目自己的删除事务留下的那一半。
    let conflict = !resuming
        && stranded_split.is_none()
        && (loc.log_exists(&target_key) || loc.meta_path(&target_key).exists());
    if conflict {
        let display_sid = display_id_of(&target_key);
        let ms = manifest
            .as_ref()
            .map(|m| m.deleted_at_ms)
            .unwrap_or_else(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64
            });
        return Ok(json!({
            "conflict": true,
            "entry": entry,
            "original_session_key": original_key,
            "target_session_key": target_key,
            "suggested_sid": format!("{}-restored-{ms}", display_sid),
            "renamed": renamed,
        }));
    }

    // 项目归属/title 投影在移走 meta 前抓取（meta.json 马上要 rename）；
    // 续作时 meta 可能已被上次移到目标键——回落读目标键的（同为本事务移入）。
    let meta = std::fs::read_to_string(entry_dir.join("meta.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<SessionMeta>(&raw).ok())
        .or_else(|| {
            std::fs::read_to_string(loc.meta_path(&target_key))
                .ok()
                .and_then(|raw| serde_json::from_str::<SessionMeta>(&raw).ok())
        });
    let (project_id, project_path, title) = match &meta {
        Some(m) => (
            m.project_id.clone(),
            m.project_path.clone(),
            m.title.clone(),
        ),
        None => (None, None, manifest.as_ref().and_then(|m| m.title.clone())),
    };

    // 写事务标记（首次恢复 / 改道覆写坏标记），先于任何 rename。
    if !resuming {
        let raw = serde_json::to_string(&RestoreMarker {
            target_key: target_key.clone(),
        })
        .map_err(|e| format!("恢复标记序列化失败: {e}"))?;
        // 原子写（write_file_atomic）：与 trash.json 同面——标记是恢复
        // 事务锚点，读侧虽兜「读不出=全新恢复+覆写」（上方 561-563 注释），
        // 原子化把「半截」形态从窗口里直接消除，协议不依赖时序巧合。
        nemesis_utils::file::write_file_atomic(
            &marker_path.to_string_lossy(),
            raw.as_bytes(),
            0o644,
        )
        .map_err(|e| format!("恢复标记写入失败: {e}"))?;
    }

    // 移回材料。meta（v3 锚）必须**最先**移回（2026-11-28 定形内联病
    // 根第二层）：log_path/boundary_path 写侧带定形副作用——锚还在条目
    // 里时寻址会先给目标键新绑 id + 物化新 home，随后 meta 移回把新锚
    // 覆写成旧绑定（旧 home id），jsonl 却已落新 home → 键 ↔ 资产区
    // 解绑（恢复后 read/存在性判定全部落空，内容凭空丢失）。先还锚再
    // 寻址：dest 全部经快路径解析回锚指向的原 home，恢复 = 回到删除前
    // 状态。（boundary/todo 缺席 = 跳过；续作时已移走的同样按缺席跳过。
    // todo 副本只在条目内存在时追加（2026-11-05 四件套化；旧条目无此文
    // 件不追加，expected 完成性验证对「两侧都缺席」成员本就不参与）。）
    let meta_src = entry_dir.join("meta.json");
    let meta_dst = loc.meta_path(&target_key);
    move_file_retry(&meta_src, &meta_dst)?;
    // 锚就位后物化目标根（快路径零写入；legacy 无绑定锚在此按缺席定形
    // 新绑定，upsert 保 title/project 字段），树内 home 显式落目录——
    // rename 才有落点。
    loc.materialize_root(&target_key)?;
    let mut restore_pairs: Vec<(&str, PathBuf, PathBuf)> = vec![
        (
            "chat.jsonl",
            entry_dir.join("chat.jsonl"),
            loc.log_path(&target_key),
        ),
        (
            "boundary.jsonl",
            entry_dir.join("boundary.jsonl"),
            loc.boundary_path(&target_key),
        ),
        ("meta.json", meta_src, meta_dst),
    ];
    let todo_src = entry_dir.join("todo.json");
    if todo_src.exists() {
        // 目标键 live todo 先清：它只可能是已删会话的孤儿残留（BUG① 形态，
        // 2026-11-05 之前旧条目恢复时必撞）或本事务上次半途已移走的半成品
        //（后者 todo_src 已不在条目内，走不进本分支）。restore 语义 = 条目
        // 内容为准（rename 两平台都会覆盖已存在目标——显式清是语义声明与
        // 失败面收窄，不是防覆盖）。todo 不参与冲突判定（meta/jsonl 才是
        // 会话存在性权威）。
        let live = loc.todo_path(&target_key);
        if live.exists() {
            nemesis_utils::fsutil::remove_file_retry(&live)
                .map_err(|e| format!("清理目标键 live todo 失败: {e}"))?;
        }
        restore_pairs.push(("todo.json", todo_src, loc.todo_path(&target_key)));
    }
    // pending sidecar 回站（BUG-20261215-010）：与 todo 同款「条目内有才算
    // 期望」纪律；冲突检测不参与（meta/jsonl 才是会话存在性权威）。dest 与
    // chat/boundary 同一 push-time 快路径纪律（meta-first 已还锚）。
    // `.taking` 崩溃残留同款跟回。
    let pend_src = entry_dir.join("pending.sidecar");
    if pend_src.exists() {
        restore_pairs.push(("pending.sidecar", pend_src, (loc.pending_dest)(&target_key)));
    }
    let pendt_src = entry_dir.join("pending.taking");
    if pendt_src.exists() {
        restore_pairs.push((
            "pending.taking",
            pendt_src,
            (loc.pending_dest)(&target_key).with_extension("taking"),
        ));
    }
    // BUG-20261219-030：wip 中断现场 / replay 台账随条目回带（条目内有才算
    // 期望——修复前的旧条目无这两份，不追加；冲突检测不参与，同 todo/
    // pending）。落点与**写侧同一分派**（materialize_root 之后锚已定）：纯
    // 平面会话恢复时平面资产都还在条目里 → 存量闸不认 → 按缺席定形新
    // typed 绑定，此刻若把两份放回平面位，typed 读侧 lenient 回落会读到
    // 它们、而 `register` 只截断树内位——中断现场每轮重复注入、永不清除；
    // replay 新投影追加进树内后平面旧位被遮蔽滞留。typed → 树内固定名；
    // 存量扁平绑定 / 不分配档 → 全局平面位（读侧候选同样以它们为唯一位）。
    // dest 父目录显式预建（rename 不建目录；原位目录可能已被清扫臂摘走）。
    {
        let flat = loc.flat_positions(&target_key);
        let home = (loc.record_home_of)(&target_key);
        for (name, src, dst) in [
            (
                "wip.jsonl",
                entry_dir.join("wip.jsonl"),
                side_dst(home.as_deref(), crate::chat_log::home_files::WIP, &flat.wip),
            ),
            (
                "replay.jsonl",
                entry_dir.join("replay.jsonl"),
                side_dst(
                    home.as_deref(),
                    crate::chat_log::home_files::REPLAY,
                    &flat.replay,
                ),
            ),
        ] {
            if src.exists() {
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| format!("创建侧车目录失败（{}）: {e}", parent.display()))?;
                }
                restore_pairs.push((name, src, dst));
            }
        }
    }
    // 完成性验证基线：移动前「条目内有 或 目标键已有（续作半成品）」的成员
    // = 期望集合；两侧都缺席 = 本来就 lazy 不存在，不参与验证。
    let expected: Vec<usize> = restore_pairs
        .iter()
        .enumerate()
        .filter(|(_, (_, src, dst))| src.exists() || dst.exists())
        .map(|(i, _)| i)
        .collect();
    for (_, from, to) in &restore_pairs {
        move_file_retry(from, to)?;
    }
    // 完成性验证：期望集合逐一核实在目标键——rename 同卷原子（源消失
    // = 目标在场），缺位 = 语义被破坏，诚实 Err 不报假成功（条目 + 标记保留
    // 可重试）。
    for i in &expected {
        let (name, _, dst) = &restore_pairs[*i];
        if !dst.exists() {
            return Err(format!(
                "恢复完成性校验失败: {name} 未落到目标位置（条目保留，可重试）"
            ));
        }
    }
    // 残留（trash.json / 恢复标记）整目录清掉——标记随之消失，此后同键再删
    // 是全新事务。
    nemesis_utils::fsutil::remove_dir_all_retry(&entry_dir)
        .map_err(|e| format!("清理回收站条目失败: {e}"))?;

    Ok(json!({
        "restored": target_key,
        "display_id": display_id_of(&target_key),
        "renamed": renamed,
        "project_id": project_id,
        "project_path": project_path,
        "title": title,
    }))
}

/// 整树条目恢复（v3 批次 5；[`trash_restore_in`] 的树形态臂）。
///
/// 协议（C17 对偶，meta-first 纪律）：① 冲突检测 **C10 扩展**——目标键
/// meta 在场 ∥ 读侧谓词在场 ∥ **重算树位在场**（同名树 = home 资产已被
/// 占用，与目标键无关照拦）；续作跳过（目标占用是本事务半成品）。树位
/// 按 C16 三元组（workspace + home_type + home_id）重算，零定形副作用。
/// **滞留条目**（条目内无锚 meta、原键锚 = 清单三元组；BUG-20261219-029）
/// = 删除事务的逆操作：锚本来就在原键，冲突检测同样跳过，条目内材料按
/// 盘面事实各回各位；某件材料两侧并存 = 滞留期间原位有新写入，诚实拒绝
/// 不覆盖。② meta 最先还位（锚是会话存在性开关 + 树路由真相源）。③ 平面
/// jsonl 回**平面公式位** + 存量扁平绑定的平面材料各回平面位（寻址不走
/// 写位 log_path——定形内联会把存量 id-only 锚升格 typed，锚与资产树解
/// 绑，BUG-20261219-027/028）。④ 树回位：父目录先建（删除时摘过壳）→
/// `entry/home` → 树位 rename；缺席（meta-only 条目 / 续作已回位）跳过。
/// ⑤ 完整性验证（期望集纪律）+ 条目内零材料守卫，缺位诚实 Err。⑥ 删
/// 条目（标记随之消失）。任一步失败：已挪动的逆序回滚（锚回条目 = 会话
/// 存在性恢复），条目 + 标记保留可重试。
///
/// **改名恢复树位不变**：树按 home_id 寻址，与目标键无关——meta 文件名
/// 随新键、meta 内容锚不变，树回原位即完成「改名恢复」。改道（换目标）
/// 的分裂数据面：meta 在旧目标键 = 已分裂拒绝；树位与目标键无关不构成
/// 分裂信号（任何目标共用同一落点）。滞留条目不支持改名（锚留在原键，
/// 改名 = 锚与材料分键）。
fn trash_restore_tree_in(
    loc: &TrashLocations,
    entry: &str,
    entry_dir: PathBuf,
    manifest: TrashManifest,
    new_sid: Option<&str>,
) -> Result<serde_json::Value, String> {
    let original_key = manifest.original_session_key.clone();
    let home_id = manifest
        .home_id
        .clone()
        .ok_or_else(|| format!("条目 {entry} 清单损坏（tree:true 缺 home_id）——树落点不可重算"))?;
    let home_type = manifest.home_type.clone();

    // BUG-20261206-095：清单是盘上文件（回收站条目内、agent 可写域），C16
    // 三元组的清单分量必须过形态闸树落点才可信——类型段白名单 + home id
    // 受控形态。违例 = 清单损坏/被篡改：诚实拒绝（条目保留可 purge），不
    // 向重算落点移动任何材料。
    let type_ok = home_type
        .as_deref()
        .map(nemesis_path::session_kind::is_valid_type_segment)
        .unwrap_or(true);
    if !type_ok || !crate::session_home::is_controlled_home_id(&home_id) {
        return Err(format!(
            "条目 {entry} 清单损坏（home_type/home_id 非法）——树落点不可信，不支持恢复（可 purge 清除）"
        ));
    }

    // 改名恢复（web 键限定）——约束与平面形态同源。
    let (target_key, renamed) = match new_sid {
        None => (original_key.clone(), false),
        Some(sid) => {
            if !original_key.starts_with(WEB_SESSION_KEY_PREFIX) {
                return Err("复合通道键不支持改名恢复（键语义非裸 session id）".to_string());
            }
            let sanitized = SessionStore::sanitize_session_id(sid);
            if sanitized.is_empty() {
                return Err("新 session id 为空".to_string());
            }
            (format!("{WEB_SESSION_KEY_PREFIX}{sanitized}"), true)
        }
    };

    // 树落点（C16 三元组重算；路径只由 (workspace, type, id) 决定）。
    let tree_dst = loc.home_tree_path(home_type.as_deref(), &home_id);

    // 恢复事务标记（协议与平面形态同源：续作三态——同目标续作 / 改道
    // 分裂拒绝 / 无标记全新）。
    let marker_path = entry_dir.join(RESTORE_MARKER_FILE);
    let marker: Option<RestoreMarker> = std::fs::read_to_string(&marker_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok());
    let resuming = match &marker {
        Some(m) if m.target_key == target_key => true,
        Some(m) => {
            let split = loc.meta_path(&m.target_key).exists() || loc.log_exists(&m.target_key);
            if split {
                return Err(format!(
                    "条目 {entry} 的恢复曾在目标 {} 中途失败（材料已分裂到该键），\
                     换键恢复会造出会话分裂——请用与上次相同的目标重试完成",
                    m.target_key
                ));
            }
            false
        }
        None => false,
    };

    // 滞留条目识别（BUG-20261219-029）：条目内无锚 meta + 原键锚 = 清单
    // 三元组 = 删除事务中途失败/崩溃留下的形态（材料在条目、锚在原键）。
    // 旧实现把它当「目标键会话已重建」永久 conflict（只能 purge 丢树）。
    let meta_src = entry_dir.join("meta.json");
    let meta_dst = loc.meta_path(&target_key);
    let meta_in_entry = meta_src.is_file();
    let stranded = !resuming
        && !meta_in_entry
        && loc.anchor_of(&original_key) == Some((home_id.clone(), home_type.clone()));
    if stranded && renamed {
        return Err(format!(
            "条目 {entry} 是删除中途滞留的条目（锚 meta 仍在原键）——材料只能回原键，\
             不支持改名恢复"
        ));
    }
    if !meta_in_entry && !meta_dst.is_file() {
        return Err(format!(
            "条目 {entry} 不含锚 meta、目标键也无锚 meta——无可恢复的会话锚，\
             不支持恢复（可 purge 清除）"
        ));
    }

    // C10 冲突扩展：meta 在场 ∥ 读侧谓词在场 ∥ 重算树位在场。滞留条目
    // 跳过——原键的占用就是本条目自己的锚（两侧并存的材料在下方逐件拒绝）。
    let conflict = !(resuming || stranded)
        && (meta_dst.exists() || loc.log_exists(&target_key) || tree_dst.is_dir());
    if conflict {
        let display_sid = display_id_of(&target_key);
        let ms = manifest.deleted_at_ms;
        return Ok(json!({
            "conflict": true,
            "entry": entry,
            "original_session_key": original_key,
            "target_session_key": target_key,
            "suggested_sid": format!("{}-restored-{ms}", display_sid),
            "renamed": renamed,
        }));
    }

    // 平面位（纯公式；BUG-20261219-027）+ 存量扁平绑定的平面材料
    // （BUG-20261219-026/028）。
    let flat = loc.flat_positions(&target_key);
    let materials = if home_type.is_none() {
        flat_materials(&flat)
    } else {
        Vec::new()
    };
    let jsonl_src = entry_dir.join("chat.jsonl");
    let tree_src = entry_dir.join(ENTRY_TREE_SEGMENT);
    // BUG-20261220-013：两侧并存逐件拒绝——滞留（BUG-20261219-029）与续作
    // （崩溃/回滚未成留下的半成品；续作同样跳过冲突检测）同核，两侧同在 =
    // 失败之后原位有新写入，照搬会覆盖它。目录对（树 / capture）目标为空
    // 不算并存（[`dir_both_sides`]）。
    if stranded || resuming {
        let both = |a: &Path, b: &Path| a.exists() && b.exists();
        let mut names: Vec<&str> = Vec::new();
        if both(&meta_src, &meta_dst) {
            names.push("meta.json");
        }
        if dir_both_sides(&tree_src, &tree_dst) {
            names.push(ENTRY_TREE_SEGMENT);
        }
        if both(&jsonl_src, &flat.log) {
            names.push("chat.jsonl");
        }
        for m in &materials {
            let src = entry_dir.join(m.name);
            let clash = if m.is_dir {
                dir_both_sides(&src, &m.flat)
            } else {
                both(&src, &m.flat)
            };
            if clash {
                names.push(m.name);
            }
        }
        if !names.is_empty() {
            return Err(if stranded {
                format!(
                    "条目 {entry} 滞留期间原位有新写入（{} 两侧并存，无法自动合并）——\
                     条目保留，请先备份并清空原位后重试",
                    names.join("、")
                )
            } else {
                resume_both_sides_err(entry, &names)
            });
        }
    }

    // title 投影（移走 meta 前抓取；续作/滞留回落目标键的——同为本条目的锚）。
    let meta = std::fs::read_to_string(&meta_src)
        .ok()
        .and_then(|raw| serde_json::from_str::<SessionMeta>(&raw).ok())
        .or_else(|| {
            std::fs::read_to_string(&meta_dst)
                .ok()
                .and_then(|raw| serde_json::from_str::<SessionMeta>(&raw).ok())
        });
    let (project_id, project_path, title) = match &meta {
        Some(m) => (
            m.project_id.clone(),
            m.project_path.clone(),
            m.title.clone(),
        ),
        None => (None, None, manifest.title.clone()),
    };

    // 写事务标记（先于任何 rename；原子写与平面形态同面）。
    if !resuming {
        let raw = serde_json::to_string(&RestoreMarker {
            target_key: target_key.clone(),
        })
        .map_err(|e| format!("恢复标记序列化失败: {e}"))?;
        nemesis_utils::file::write_file_atomic(
            &marker_path.to_string_lossy(),
            raw.as_bytes(),
            0o644,
        )
        .map_err(|e| format!("恢复标记写入失败: {e}"))?;
    }

    // 搬移登记 + 失败收口：已挪动的逆序回滚。全部回位 = 事务未发生，
    // 标记一并摘除（留着会让重试跳过冲突检测）；回滚未成 = 半成品，条目
    // 与标记保留，按同一目标重试续作。
    let mut moves: Vec<MovedMaterial> = Vec::new();
    let abort = |moves: &[MovedMaterial], e: String| -> String {
        let stuck = rollback_moves(moves);
        if stuck.is_empty() {
            let _ = nemesis_utils::fsutil::remove_file_retry(&marker_path);
            return e;
        }
        format!(
            "{e}；回滚未成（{}）——条目与标记保留，按同一目标重试可续作",
            stuck.join("、")
        )
    };

    // ② meta 最先还位（滞留条目的锚本就在原键，不搬）。
    if meta_in_entry && let Err(e) = move_file_retry(&meta_src, &meta_dst) {
        return Err(abort(&moves, e));
    }
    if meta_in_entry {
        moves.push((meta_dst.clone(), meta_src.clone(), false));
    }

    // ③ 平面 jsonl 回平面公式位：树缺 chat_log.jsonl 时它是读侧可见记录
    // （first-hit 回落平面位）必须回；树已有 chat_log.jsonl 时回位仅是惰性
    // 残留（树内优先遮蔽，族 TTL 照常收敛）。
    let jsonl_expected = jsonl_src.is_file();
    if jsonl_expected && let Err(e) = move_flat_material(&jsonl_src, &flat.log, false) {
        return Err(abort(&moves, e));
    }
    if jsonl_expected {
        moves.push((flat.log.clone(), jsonl_src.clone(), false));
    }

    // ③-b 存量扁平绑定的平面材料各回平面位（条目内有才算期望——续作
    // 已回位的 / 修复前入站滞留原位的按缺席跳过）。
    let mut materials_expected: Vec<&FlatMaterial> = Vec::new();
    for m in &materials {
        let src = entry_dir.join(m.name);
        if !src.exists() {
            continue;
        }
        if let Err(e) = move_flat_material(&src, &m.flat, m.is_dir) {
            return Err(abort(&moves, e));
        }
        moves.push((m.flat.clone(), src, m.is_dir));
        materials_expected.push(m);
    }

    // ④ 树回位（父目录先建——删除时摘过壳）。
    let tree_expected = tree_src.is_dir();
    if tree_expected {
        let parent_result = tree_dst.parent().map(std::path::Path::to_path_buf);
        if let Some(parent) = parent_result
            && let Err(e) = std::fs::create_dir_all(&parent)
        {
            return Err(abort(
                &moves,
                format!("树落点父目录创建失败（{}）: {e}", parent.display()),
            ));
        }
        // 空壳目标目录先摘（两侧并存核验放行的那一种；常规路径冲突检测
        // 已保证树位不在场，此处恒为 no-op）。
        if let Err(e) = clear_empty_dir(&tree_dst) {
            return Err(abort(&moves, e));
        }
        if let Err(e) = move_dir_retry(&tree_src, &tree_dst) {
            return Err(abort(&moves, e));
        }
        moves.push((tree_dst.clone(), tree_src.clone(), true));
    }

    // ⑤ 完整性验证（期望集纪律）+ 条目内零材料守卫（⑥ 整目录删除前的
    // 最后闸：条目里还剩任何材料就不许删）。
    let mut missing: Vec<String> = Vec::new();
    if !meta_dst.is_file() {
        missing.push("meta.json".to_string());
    }
    if jsonl_expected && !flat.log.is_file() {
        missing.push("chat.jsonl".to_string());
    }
    for m in &materials_expected {
        if !m.flat.exists() {
            missing.push(m.name.to_string());
        }
    }
    if tree_expected && !tree_dst.is_dir() {
        missing.push("home 树".to_string());
    }
    if !missing.is_empty() {
        return Err(format!(
            "恢复完成性校验失败: {} 未落到目标位置（条目保留，可重试）",
            missing.join(" / ")
        ));
    }
    let mut leftover: Vec<&str> = Vec::new();
    for (name, p) in [
        ("meta.json", &meta_src),
        ("chat.jsonl", &jsonl_src),
        (ENTRY_TREE_SEGMENT, &tree_src),
    ] {
        if p.exists() {
            leftover.push(name);
        }
    }
    for m in &materials {
        if entry_dir.join(m.name).exists() {
            leftover.push(m.name);
        }
    }
    if !leftover.is_empty() {
        return Err(format!(
            "回收站条目内仍有材料未回位（{}）——条目保留，可重试",
            leftover.join("、")
        ));
    }

    // ⑥ 删条目（标记随之消失，此后同键再删是全新事务）。
    nemesis_utils::fsutil::remove_dir_all_retry(&entry_dir)
        .map_err(|e| format!("清理回收站条目失败: {e}"))?;

    Ok(json!({
        "restored": target_key,
        "display_id": display_id_of(&target_key),
        "renamed": renamed,
        "project_id": project_id,
        "project_path": project_path,
        "title": title,
    }))
}

/// 彻底删除单个条目（整目录物理删除，不可恢复）。
///
/// 2026-11-05 四件套化：删除条目前顺带清原键的 live todo——回收站语义 =
/// 该会话已删，live todo 是 BUG① 的孤儿形态（2026-11-05 之前的旧条目 +
/// 残留），purge 是最后一次清扫机会。todo 清理失败 = 诚实 Err（条目保留
/// 可重试），不删条目装成功。
pub fn trash_purge(entry: &str) -> Result<(), String> {
    trash_purge_in(&TrashLocations::production(), entry)
}

/// [`trash_purge`] 的注入形态（测试用；语义逐字节同源）。
pub fn trash_purge_in(loc: &TrashLocations, entry: &str) -> Result<(), String> {
    if !valid_entry_name(entry) {
        return Err(format!("非法条目名: {entry:?}"));
    }
    let entry_dir = loc.trash_root().join(entry);
    if !entry_dir.is_dir() {
        return Err(format!("回收站条目不存在: {entry}"));
    }
    // 清 live todo：清单在 = 原键可寻址（不按 manifest.todo 闸——旧形态清单
    // 无 todo 字段但 live 残留同样要清）。**同键复用守卫（BUG-20261112-100）**：
    // 「键是 uuid，误清新会话不可能」的前提不成立——复合通道键同节点同 chat
    // 重开真实可达（BUG-20261107-024 同键复用实证），import 亦接受自定义
    // sid。目标键已有在世会话（jsonl/meta 在场，与 trash_restore 冲突检测
    // 同判据）= live todo 归属复用后的**新会话**，purge 旧条目不得清它；
    // 键无在世会话 = 旧纪元孤儿残留，照旧收口。
    let manifest = read_manifest(&entry_dir);
    if let Some(m) = &manifest {
        let original_key = &m.original_session_key;
        // 读位零副作用谓词（log_path 定形副作用病根同族：误用会给自己
        // 造锚 meta → 假「重生」→ 跳过 live todo 清扫还留垃圾锚）。
        let reincarnated = loc.log_exists(original_key) || loc.meta_path(original_key).exists();
        if !reincarnated {
            let live_todo = loc.todo_path(original_key);
            if live_todo.exists() {
                nemesis_utils::fsutil::remove_file_retry(&live_todo)
                    .map_err(|e| format!("清理 live todo 失败（条目保留可重试）: {e}"))?;
            }
            // 会话错误记录跟随 purge（BUG-20261215-013）：软删级联（同
            // BUG）已清新删会话；本臂兜住「级联上线前软删的存量条目」——
            // purge = 用户硬删，全部会话内容面在此归零，episode 行不例外。
            // 转世守卫同 live todo（键被复用时行归属新会话，不得清）。
            crate::r#loop::session_error_recorder::SessionErrorRecorder::forget_session_in(
                &crate::r#loop::session_error_recorder::dir_for(&loc.workspace),
                original_key,
            );
            // BUG-20261219-028：存量扁平绑定的整树条目——修复前入站的条目
            // 平面材料滞留原位（修复后随条目进站，原位为空 = 逐件幂等跳
            // 过）。purge = 硬删归零，滞留的平面材料一并清；失败 = 诚实
            // Err（条目保留可重试），不删条目装成功。
            //
            // BUG-20261219-030：四族侧车同归本臂（修复前入站的条目四族滞留
            // 原位；修复后 wip/replay 在条目内随条目目录删除、A3 已在软删
            // 时作废，原位为空 = 幂等跳过）。归属判定与两臂的搬移面对齐：
            // 平面条目 + 存量扁平绑定的整树条目认领全局平面位；typed 条目
            // 不认领（平面位不属它）。A3 best-effort 只 warn（无投递承诺，
            // 残留交 sweeper 兜底）；wip/replay 失败 = 诚实 Err。
            let flat = loc.flat_positions(original_key);
            if !m.tree || m.home_type.is_none() {
                for (path, e) in chat_log::void_a3_at(&flat.iqueue, &flat.notices) {
                    tracing::warn!(
                        "[chat_trash] Failed to void A3 sidecar {}: {}",
                        path.display(),
                        e
                    );
                }
            }
            if m.tree && m.home_type.is_none() {
                for mat in flat_materials(&flat) {
                    let r = if mat.is_dir {
                        nemesis_utils::fsutil::remove_dir_all_retry(&mat.flat)
                    } else {
                        nemesis_utils::fsutil::remove_file_retry(&mat.flat)
                    };
                    r.map_err(|e| {
                        format!("清理滞留平面材料失败（{}，条目保留可重试）: {e}", mat.name)
                    })?;
                }
            } else if !m.tree {
                for (name, path) in [("wip.jsonl", &flat.wip), ("replay.jsonl", &flat.replay)] {
                    nemesis_utils::fsutil::remove_file_retry(path)
                        .map_err(|e| format!("清理滞留侧车失败（{name}，条目保留可重试）: {e}"))?;
                }
            }
        }
    }
    nemesis_utils::fsutil::remove_dir_all_retry(&entry_dir)
        .map_err(|e| format!("删除回收站条目失败: {e}"))
}

/// 清空回收站，返回清除条目数。个别失败不中断其余（失败明细上浮）。
pub fn trash_purge_all() -> Result<usize, String> {
    trash_purge_all_in(&TrashLocations::production())
}

/// [`trash_purge_all`] 的注入形态（测试用；语义逐字节同源）。逐条走
/// [`trash_purge_in`]（2026-11-05：live todo 清扫单一收敛点；条目名来自
/// read_dir 不含路径分隔符，valid_entry_name 校验天然通过）。
pub fn trash_purge_all_in(loc: &TrashLocations) -> Result<usize, String> {
    let root = loc.trash_root();
    // BUG-20261127-038：根位链接守卫——回收站根本身是 junction 时，枚举会
    // 穿透链接列出外部真实子目录并逐一 remove_dir_all（数据破坏面，
    // BUG-20261127-033 同威胁模型在回收站清空臂的漏网；触发面 = WSAPI
    // trash_purge_all「清空回收站」）。链接根 = 诚实 no-op（Ok(0)，与根
    // 目录缺席同形态）；symlink_metadata 非跟随，读取失败按不可信跳过。
    if std::fs::symlink_metadata(root)
        .map(|m| m.is_symlink())
        .unwrap_or(true)
    {
        return Ok(0);
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return Ok(0); // 根目录不存在 = 无事可清
    };
    let mut purged = 0usize;
    let mut failures = Vec::new();
    for e in entries.flatten() {
        // BUG-20261127-038：链接条目整条跳过（不确定的东西不动）——
        // remove_dir_all 对 junction 虽只删链接本体（外部完好），但属
        // 033 修复纪律里「未知形态不动」之外的行为，对齐为跳过。
        if e.file_type().map(|ft| ft.is_symlink()).unwrap_or(true) {
            continue;
        }
        let path = e.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(String::from) else {
            continue;
        };
        match trash_purge_in(loc, &name) {
            Ok(()) => purged += 1,
            Err(e) => failures.push(format!("{name}: {e}")),
        }
    }
    if failures.is_empty() {
        Ok(purged)
    } else {
        Err(format!(
            "{} 个条目清除失败: {}",
            failures.len(),
            failures.join("; ")
        ))
    }
}

#[cfg(test)]
mod trash_tests;
