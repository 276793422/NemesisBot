//! worker 侧持久化发件箱（看板项目档案 goal）。
//!
//! 任务任一终态（交付成功/FAIL/取消/超时）经 [`super::rpc::peer_chat_handler::TaskResultPersister::on_task_terminal`]
//! 钩子入队：把 `workspace/logs/cluster_logs/{source_node}/{ts}_{task_id}/`
//! 执行记录**先复制落盘**到 `<workspace>/cluster/outbox/<task_id>/`（防日志
//! 轮换丢原件），后台推送循环再分块推给 master；master 落盘 ACK（end ok）
//! 才删本地。**绝不依赖 worker LLM 主动拉取**（用户红线）。
//!
//! - **零丢失闭环**：推送失败/掉线 → 留 `pending` 周期重试（15s tick +
//!   Notify 即时踢）；worker 重启 → [`TransferOutbox::sweep_startup`]
//!   把 `pushing` 重置回 `pending` 续推，并对「有执行残留但无发件箱记录」
//!   的任务目录补入队（崩溃兜底）。
//! - **幂等**：master 侧 `(task_id, content_hash)` 去重+ end 幂等
//!   重放标记——at-least-once 语义下重复投递无害。
//! - ** 体积护栏（worker 侧同适用）**：载荷超 `max_bytes`（现读 provider，
//!   热生效）→ 本地标记 `over_limit` + 向 master 发 `transfer_overlimit`
//!   通知（决策流出卡），**绝不截断**。护栏调大后启动清扫自动重新武装。
//! - **transfer_id 确定性**：`{task_id}-{content_hash12}-{chunk_size}`——
//!   同内容同块大小跨重启得到同一 id（master staging 断点续传依据）；
//!   块大小变更 = 新传输（旧 staging 不复用，防跨界拼接腐坏）。
//!
//! 同构先例 = task_result_store（磁盘模式 + confirm 双删 + 启动清扫）。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::changeset;
use crate::transfer::{
    ACTION_TRANSFER_BEGIN, ACTION_TRANSFER_CHUNK, ACTION_TRANSFER_END, ACTION_TRANSFER_OVERLIMIT,
    TRANSFER_KIND_EXECUTION_RECORDS, TransferBegin, TransferBeginReply, TransferChunk,
    TransferEndReply, TransferOverlimit, b64_encode, chunk_bytes, chunk_count, collect_dir_files,
    content_hash, copy_dir_recursive, plan_chunks, sanitize_transfer_id, sha256_hex,
};

/// 推送循环空转周期（无 kick 时的兜底节拍；失败重试的天然退避）。
const PUSH_TICK_SECS: u64 = 15;

/// UAT 测试钩子：chunk 间强制延迟（毫秒，env
/// `NEMESISBOT_TRANSFER_CHUNK_DELAY_MS`，仅 [`push_transfer_dir`] 逐块发送
/// 路径读取）。全速推送 17 块 ≈240ms 就完（每 RPC 仅 4-8ms，无限速），
/// master 侧 staging 非空窗口小于 UAT 的 500ms 轮询周期，T-XFER-3 的
/// 「master 半程死亡 → staging 持久 → 重启 have 续传」场景永远制造不出来
/// （取证：A 端档案安置/合并/B 发件箱清空全链正常，
/// 纯测试窗口竞争）。UAT 由此拉长推送窗口；生产默认 0 = 零 sleep，行为
/// 与钩子引入前逐字节一致。
fn chunk_delay_ms() -> u64 {
    std::env::var("NEMESISBOT_TRANSFER_CHUNK_DELAY_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

// -- （用户⑪）：退避封顶 + 死信 + 日志降频 -----------

/// 推送失败退避起步（秒）——15s 起步指数爬升（= PUSH_TICK_SECS）。
const PUSH_BACKOFF_BASE_SECS: u64 = 15;
/// 退避封顶（秒）——10 分钟。
const PUSH_BACKOFF_CAP_SECS: u64 = 600;
/// 死信 age 闸（秒）——7 天，绑定 task_result TTL 单一真相源
///（[`crate::task_result_store::RESULT_TTL_SECS`]；此前纯注释「对齐」，
/// 真相源漂移不会红——BUG-20261126-132 收敛）。
const DEAD_LETTER_AGE_SECS: i64 = crate::task_result_store::RESULT_TTL_SECS;
/// 死信 attempts 闸——与 age 先到先死。
const DEAD_LETTER_MAX_ATTEMPTS: u32 = 1000;
/// 日志降频阈值——attempts 超过此后每 [`PUSH_WARN_EVERY`] 次一条 WARN
/// （裁决⑪；封顶退避下 ≈ 10 分钟一条）。
const PUSH_WARN_QUIET_AFTER: u32 = 50;
const PUSH_WARN_EVERY: u32 = 40;

/// 推送失败退避秒数——15s 起步指数爬升，600s（10 分钟）封顶。
/// `attempts` 从 1 起计（首次失败 = 第 1 次）。
fn push_backoff_secs(attempts: u32) -> u64 {
    let shift = attempts.saturating_sub(1).min(6);
    PUSH_BACKOFF_BASE_SECS
        .saturating_mul(1u64 << shift)
        .min(PUSH_BACKOFF_CAP_SECS)
}

/// 条目年龄（秒；created_at 距今）。created_at 解析失败 = None。
fn entry_age_secs(entry: &OutboxEntry) -> Option<i64> {
    let created = chrono::DateTime::parse_from_rfc3339(&entry.created_at).ok()?;
    Some(
        chrono::Local::now()
            .signed_duration_since(created)
            .num_seconds(),
    )
}

/// created_at 解析比较（BUG-20261117-064）。created_at 产自
/// `Local::now().to_rfc3339()`（带本地 offset），条目持久化落盘后跨 DST
/// 切换 / 系统时区变更会混存不同 offset 形态——裸字符串字典序按本地钟面
/// 数字排，与真实时刻序不一致（"09:00+09:00"=00:00Z 实际早于
/// "08:30+08:00"=00:30Z，字面序却排其后）。解析成 `DateTime<FixedOffset>`
/// 比较（chrono Ord 按 UTC 时刻）；解析失败排最后——stable sort 保持
/// 同组原序，不丢条目。与 cluster_task.rs / task_manager.rs 的既有纪律
/// 同源（RFC3339 一律解析后比较，不信字面序）。
fn created_at_order(a: &str, b: &str) -> std::cmp::Ordering {
    match (
        chrono::DateTime::parse_from_rfc3339(a),
        chrono::DateTime::parse_from_rfc3339(b),
    ) {
        (Ok(x), Ok(y)) => x.cmp(&y),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => std::cmp::Ordering::Equal,
    }
}

/// cluster_logs 任务目录名 `{ts}_{task_id}` 的 ts 前缀定长：
/// `%Y-%m-%d_%H-%M-%S-%3f`（23 字符）+ `_`（1）= 24。task_id 从下标 24 起。
/// （ts 格式由 cluster_request_logger_observer 决定；变更须同步这里。）
const TASK_DIR_TS_PREFIX: usize = 24;

/// F-NEW-3（四轮审计）：启动清扫补入队的**年龄闸**。已送达任务
/// 的发件箱条目被双删而 cluster_logs 原件保留，「已送达」与「崩溃残留」在
/// 磁盘上不可区分——无闸时每次 worker 重启把保留期内全部历史重新入队重推
/// （master ingest 搬走落地实体后 dedup 放行，刻意语义）。年龄闸语义：
/// 只补「新近」目录（崩溃窗口兜底的本来意图），更早的历史不自动重推——
/// master 侧 `request_pull` 兜底拉取语义不变，仍可点名救取。
const RESIDUAL_BACKFILL_MAX_AGE_SECS: i64 = 24 * 3600;

/// 目录名 ts 前缀（`%Y-%m-%d_%H-%M-%S-%3f`，本地时区）距今是否超龄。
/// 解析失败（含字节切片非 char boundary——畸形/外来目录名）= 视为超龄
/// 跳过：真实执行记录目录恒带 logger 时间戳前缀，解析不出的形态不是
/// 崩溃残留，「宁缺毋错键」与 derive_task_id_from_dir 同哲学。
pub(crate) fn residual_dir_older_than(
    dir_name: &str,
    now: chrono::DateTime<chrono::Local>,
    max_age_secs: i64,
) -> bool {
    let Some(prefix) = dir_name.get(..TASK_DIR_TS_PREFIX - 1) else {
        return true;
    };
    let Ok(naive) = chrono::NaiveDateTime::parse_from_str(prefix, "%Y-%m-%d_%H-%M-%S-%3f") else {
        return true;
    };
    match chrono::TimeZone::from_local_datetime(&chrono::Local, &naive).single() {
        Some(created) => now.signed_duration_since(created).num_seconds() > max_age_secs,
        None => true, // 本地时区歧义/不存在时刻（DST）——同解析失败处理
    }
}

/// 进程级入队互斥：enqueue 的 check→remove→copy→write
/// 序列必须原子——四路触发源（终态钩子 `finish_task_exec` / master 兜底
/// pull 的 RPC handler / 启动清扫 / 周期残留清扫的独立线程）可对同一
/// task_id 并发入队，无锁时 B 侧 `remove_dir_all` 会删掉 A 侧复制到一半
/// 的载荷，最坏留下「entry.json 在场 + payload 半套」——「entry.json 在场
/// = 载荷完整」不变量被破坏，半套载荷推送 master content_hash 校验永不
/// 过 → 卡死信且手动重放救不了（payload 不会自愈）。与推送循环的单任务
/// 串行哲学一致；enqueue 是同步 fn，std Mutex 不跨 await，tokio 上下文
/// 与 std::thread 上下文都安全。
static OUTBOX_ENQUEUE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

// ---------------------------------------------------------------------------
// 传输抽象（可注入：单测用 fake，生产用 RpcClient）
// ---------------------------------------------------------------------------

/// 单次 RPC 调用抽象（worker → master 方向）。
#[async_trait::async_trait]
pub trait TransferTransport: Send + Sync {
    /// 发一次请求并等待回复（对端 error 帧 / 传输失败 = Err）。
    async fn call(
        &self,
        peer: &str,
        action: &str,
        payload: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, String>;
}

/// 生产实现：既有集群 RPC 客户端（AEAD 鉴权 + 速率限制 30req/10s 自 pacing）。
pub struct RpcTransferTransport {
    rpc: Arc<crate::rpc::client::RpcClient>,
    self_node_id: String,
}

impl RpcTransferTransport {
    pub fn new(rpc: Arc<crate::rpc::client::RpcClient>, self_node_id: String) -> Self {
        Self { rpc, self_node_id }
    }
}

#[async_trait::async_trait]
impl TransferTransport for RpcTransferTransport {
    async fn call(
        &self,
        peer: &str,
        action: &str,
        payload: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let request = crate::rpc_types::RPCRequest {
            id: uuid::Uuid::new_v4().to_string(),
            action: crate::rpc_types::ActionType::Custom(action.to_string()),
            payload,
            // 发送方身份必须显式填：RpcClient 不代填（真机教训——留空
            // 对端 `_rpc.from` 拿空串，master 无法定位回执/记账）。
            source: self.self_node_id.clone(),
            target: Some(peer.to_string()),
        };
        let resp = self
            .rpc
            .call_with_timeout(peer, request, timeout)
            .await
            .map_err(|e| format!("[Transfer] RPC {action} → {peer} 失败: {e}"))?;
        if let Some(err) = resp.error {
            return Err(format!("[Transfer] {action} 对端错误: {err}"));
        }
        Ok(resp.result.unwrap_or(serde_json::Value::Null))
    }
}

// ---------------------------------------------------------------------------
// 条目（磁盘形态：`<outbox>/<task_id>/entry.json`）
// ---------------------------------------------------------------------------

/// 通用目录推送结果（[`push_transfer_dir`]；outbox 与基线推送共用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushDirOutcome {
    /// master/对端已落盘确认（或 dedup——对端已有同档）。
    Delivered,
    /// 目录为空 → 无档可传。
    NothingToSend,
    /// 超护栏（不发 overlimit 通知——调用方决定语义：outbox 标记
    /// over_limit + 出卡；基线推送 = 派发诚实停车）。
    Overlimit { total_bytes: u64, limit: u64 },
}

// ---------------------------------------------------------------------------

/// 发件箱条目。entry.json 在场 = 载荷复制完整（enqueue 先写 payload 后写
/// entry.json）；状态机 `pending → pushing → (删) | over_limit`，后
/// pending 失败侧新增 `→ dead`（age 7 天 / attempts 1000 死信停车，可见
/// + 可手动重放——与零丢失红线不冲突：死信是可见的诚实停车，不是静默丢弃）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboxEntry {
    pub task_id: String,
    /// 推送目标（派发来源节点 id；cluster_logs device 目录名同源）。
    pub source_node: String,
    /// pending | pushing | over_limit | dead。
    pub state: String,
    pub created_at: String,
    pub attempts: u32,
    /// 入队时载荷总量（over_limit 重武装判断用）。
    pub total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// 下次重试时刻（RFC3339）——退避窗口内跳过该条目。None/缺省 =
    /// 立即可推（存量条目兼容，保留原地不迁移）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_retry_at: Option<String>,
}

/// 单条推送结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PushOutcome {
    /// master 已落盘确认（或 dedup——已有同档）→ 删本地。
    Delivered,
    /// 载荷为空（无执行记录）→ 无档可传，删本地。
    NothingToSend,
    /// 超护栏 → 携带实测载荷与护栏值；调用方先落盘 over_limit 再通知
    /// master（顺序倒转：master 出卡出现时本地状态必已就位）。
    Overlimit { total_bytes: u64, limit: u64 },
}

// ---------------------------------------------------------------------------
// 死信面（Dashboard 可见 + 手动重放口）
//
// 状态全在磁盘（entry.json），不需要活实例——web 层持 outbox 根路径即可
// 操作；重放只翻状态落盘，推送循环下一 tick（≤15s）自然拾取。
// ---------------------------------------------------------------------------

/// 列举死信条目（`state == "dead"`，按 created_at 升序）。
pub fn list_dead_letter_entries(outbox_root: &Path) -> Vec<OutboxEntry> {
    let mut out = Vec::new();
    let Ok(dirs) = std::fs::read_dir(outbox_root) else {
        return out;
    };
    for d in dirs.flatten() {
        let Ok(raw) = std::fs::read_to_string(d.path().join("entry.json")) else {
            continue;
        };
        if let Ok(entry) = serde_json::from_str::<OutboxEntry>(&raw)
            && entry.state == "dead"
        {
            out.push(entry);
        }
    }
    out.sort_by(|a, b| created_at_order(&a.created_at, &b.created_at));
    out
}

/// 手动重放死信条目：`dead → pending`，attempts / 退避窗口 / 错误清零——
/// 下个推送 tick 按新条目重推（零丢失闭环照常：master 落盘 ACK 才删本地）。
/// 返回重放后的条目（task_id 未知 / 条目非 dead 态 = Err）。
pub fn replay_dead_letter_entry(outbox_root: &Path, task_id: &str) -> Result<OutboxEntry, String> {
    let dir = outbox_root.join(sanitize_transfer_id(task_id));
    let raw = std::fs::read_to_string(dir.join("entry.json"))
        .map_err(|e| format!("发件箱条目不存在或不可读: {e}"))?;
    let mut entry: OutboxEntry =
        serde_json::from_str(&raw).map_err(|e| format!("条目损坏: {e}"))?;
    if entry.state != "dead" {
        return Err(format!("条目非死信态（当前 {}）", entry.state));
    }
    entry.state = "pending".into();
    entry.attempts = 0;
    entry.next_retry_at = None;
    entry.last_error = None;
    // created_at 同步刷新：age 死信闸按入队时间起算，重放表达的是「现在
    // 重新入队」——不刷新的话过闸条目下个 tick 会被 age 闸再次判死，重放
    // 口形同虚设。
    entry.created_at = chrono::Local::now().to_rfc3339();
    write_entry_json(&dir, &entry)?;
    tracing::info!(
        task_id = %task_id,
        "[Transfer] 死信条目已手动重放（dead → pending）"
    );
    Ok(entry)
}

/// 原子写 entry.json（临时文件 + rename，与 `TransferOutbox::write_entry_at`
/// 同款时序）。
fn write_entry_json(dir: &Path, entry: &OutboxEntry) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("建目录失败: {e}"))?;
    let json = serde_json::to_string_pretty(entry).map_err(|e| e.to_string())?;
    // 委托唯一临时名权威 helper（固定 `.entry.json.tmp`
    // 同目录并发写互踩——两个任务同时落 entry 即撞名）。
    nemesis_utils::file::write_file_atomic(
        &dir.join("entry.json").to_string_lossy(),
        json.as_bytes(),
        0o644,
    )
    .map_err(|e| format!("entry 落盘失败: {e}"))
}

// ---------------------------------------------------------------------------
// TransferOutbox
// ---------------------------------------------------------------------------

/// worker 侧发件箱。状态全在磁盘（entry.json），无内存镜像——重启即恢复。
pub struct TransferOutbox {
    /// `<workspace>/cluster/outbox`。
    outbox_root: PathBuf,
    /// `<workspace>/logs/cluster_logs`（入队源；nemesis-path 唯一拼接点）。
    logs_root: PathBuf,
    /// `<workspace>/cluster/exec`（档案管线工作副本根；兜底拉取的装配
    /// 观望探针用）。
    exec_root: PathBuf,
    self_node_id: String,
    transport: Arc<dyn TransferTransport>,
    /// 护栏现读 provider（gateway 从 config 现读注入，热生效；0=不限）。
    max_bytes: Box<dyn Fn() -> u64 + Send + Sync>,
    kick: tokio::sync::Notify,
    /// （裁决）：健康联动——目标对端离线时暂停该条目（跳过本轮，不计数
    /// 不打日志不推进退避），回 Online 后下一 tick（≤15s）自然恢复推送。
    /// 注入口 = RpcClient 在线状态只读口（`is_peer_online`）；None = 不联动
    /// （旧行为照发）。`Option<bool>` 语义由注入方裁决（未知节点建议 true，
    /// 让推送 fast-fail 诚实暴露）。
    online_check: std::sync::Mutex<Option<Box<dyn Fn(&str) -> bool + Send + Sync>>>,
    /// 推送循环停机令牌（BUG-20261114-019）：heartbeat r9 / devices
    /// BUG-20261114-015 停机 panic 家族第三例的根修。旧形态 select 只有
    /// {kick.notified, sleep(15s)} 两臂且 JoinHandle 在 spawn 点被丢弃——
    /// 全进程无任何通路能终止它，gateway 停机排空窗（rt.shutdown_timeout(5s)）
    /// 内存活任务被最后 poll：醒来跑 process_once（文件 IO + 网络推送，
    /// 撞上已停的 RPC server）、回到 select 再注册新 TimerEntry = 停机
    /// panic（heartbeat r9 家族注释的机制原文）。cancelled 挂第一臂
    /// （臂序铁律：停机后被唤醒的任务先 poll 到取消即退，根本轮到不了
    /// sleep 注册）。仅 terminal 停机链消费（runtime.rs 收尾块）——tray/
    /// Dashboard 的动态 cluster start/stop 周期不碰它，保持「进程生命周期
    /// 常驻」语义不变。
    stop_token: tokio_util::sync::CancellationToken,
    /// 推送全局并发上限（同时在途 worker 数上限）。默认 8；0 按 1。
    push_concurrency: std::sync::atomic::AtomicUsize,
    /// 单目标推送并发上限（对同一 master 的同时在途数）。默认 2；0 按 1。
    per_target_push_concurrency: std::sync::atomic::AtomicUsize,
}

impl TransferOutbox {
    pub fn new(
        workspace: &Path,
        self_node_id: String,
        transport: Arc<dyn TransferTransport>,
        max_bytes: Box<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        let outbox_root = nemesis_path::cluster_dir_in_workspace(workspace).join("outbox");
        let _ = std::fs::create_dir_all(&outbox_root);
        Self {
            outbox_root,
            logs_root: nemesis_path::resolve_cluster_logs_dir_in_workspace(workspace),
            exec_root: crate::exec_workspace::exec_root_in_workspace(workspace),
            self_node_id,
            transport,
            max_bytes,
            kick: tokio::sync::Notify::new(),
            online_check: std::sync::Mutex::new(None),
            stop_token: tokio_util::sync::CancellationToken::new(),
            push_concurrency: std::sync::atomic::AtomicUsize::new(8),
            per_target_push_concurrency: std::sync::atomic::AtomicUsize::new(2),
        }
    }

    /// 注入推送并发上限（gateway 从 config.cluster.json 读入；测试注入
    /// 小值驱动并发场景）。0 按 1 处理（串行旧行为）。
    pub fn set_push_caps(&self, global: usize, per_target: usize) {
        self.push_concurrency
            .store(global.max(1), std::sync::atomic::Ordering::Relaxed);
        self.per_target_push_concurrency
            .store(per_target.max(1), std::sync::atomic::Ordering::Relaxed);
    }

    /// 注入健康联动查询（见字段 doc）。gateway 装配时注入一次。
    pub fn set_online_check(&self, check: Box<dyn Fn(&str) -> bool + Send + Sync>) {
        *self.online_check.lock().unwrap_or_else(|e| e.into_inner()) = Some(check);
    }

    pub fn outbox_root(&self) -> &Path {
        &self.outbox_root
    }

    /// 传输通路（master 基线推送复用节点同一 RPC 通路，不另装配）。
    pub fn transport(&self) -> &Arc<dyn TransferTransport> {
        &self.transport
    }

    /// 即时踢推送循环（入队后调用；循环不在等也在下个 tick 兜底）。
    pub fn kick(&self) {
        self.kick.notify_one();
    }

    // -- 入队 ---------------------------------------------------------------

    /// 任务终态入队：复制 `cluster_logs/{source_node}/…_{task_id}` 到发件箱。
    /// 幂等（已有条目 = no-op）。成功后即时踢推送循环。
    pub fn enqueue(&self, task_id: &str, source_node: &str) -> Result<(), String> {
        self.enqueue_with_changeset(task_id, source_node, None)
    }

    /// 任务终态入队（扩展）：执行记录之外，把 `changeset_dir`（变更集，
    /// `changeset.json` + `files/`，见 [`crate::changeset`]）搭进同一载荷——
    /// 同一次分块传输原子落地，master 收到回执时变更集必已随行（保序：
    /// 合并不可能抢在交付前）。`None` = 等价 [`Self::enqueue`]（纯记录交付）。
    pub fn enqueue_with_changeset(
        &self,
        task_id: &str,
        source_node: &str,
        changeset_dir: Option<&Path>,
    ) -> Result<(), String> {
        if task_id.is_empty() || source_node.is_empty() {
            return Err("task_id/source_node 为空，无法入队".into());
        }
        // 变更集先验（破坏目录前拒绝——半套变更集不进载荷，也不丢执行记录）。
        if let Some(cs) = changeset_dir
            && !cs.join(changeset::CHANGESET_MANIFEST_NAME).exists()
        {
            return Err(format!(
                "变更集清单缺失（{}）——半套变更集不入队",
                cs.display()
            ));
        }
        let src = match self.find_task_dir(source_node, task_id)? {
            Some(p) => p,
            None => {
                return Err(format!(
                    "cluster_logs 无该任务执行记录（{source_node}/…_{task_id}）"
                ));
            }
        };
        self.enqueue_from_src(task_id, source_node, &src, changeset_dir)
    }

    /// 从已知源目录入队（BUG-20261225-018 抽取）：锁内幂等闸 + payload
    /// 构建 + entry 写盘 + 踢循环。调用方自带定位——不在此处二次枚举，
    /// 消除「定位扫描 × 入队扫描」对同一目录的双重读取（045 的不可信
    /// Err 原会在第二触点被外层吞成 no_archive 定性 → 粘滞固化）。
    fn enqueue_from_src(
        &self,
        task_id: &str,
        source_node: &str,
        src: &Path,
        changeset_dir: Option<&Path>,
    ) -> Result<(), String> {
        // 入队全程互斥（见 OUTBOX_ENQUEUE_LOCK）。
        let _enqueue = OUTBOX_ENQUEUE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let dir = self.entry_dir(task_id);
        if dir.join("entry.json").exists() {
            return Ok(()); // 幂等
        }
        // payload 先落，entry.json 最后写（在场 = 完整）。
        crate::fsutil::remove_dir_all_resilient(&dir);
        let payload = dir.join("payload");
        std::fs::create_dir_all(&dir).map_err(|e| format!("建发件箱目录失败: {e}"))?;
        copy_dir_recursive(src, &payload)?;
        if let Some(cs) = changeset_dir {
            copy_dir_recursive(cs, &payload.join(changeset::CHANGESET_DIR_NAME))?;
        }
        let files = collect_dir_files(&payload)?;
        let total: u64 = files.iter().map(|f| f.size).sum();
        let entry = OutboxEntry {
            task_id: task_id.to_string(),
            source_node: source_node.to_string(),
            state: "pending".into(),
            created_at: chrono::Local::now().to_rfc3339(),
            attempts: 0,
            total_bytes: total,
            last_error: None,
            next_retry_at: None,
        };
        self.write_entry(&entry)?;
        tracing::info!(
            task_id = %task_id,
            source_node = %source_node,
            files = files.len(),
            total = total,
            with_changeset = changeset_dir.is_some(),
            "[Transfer] 执行记录入发件箱"
        );
        self.kick.notify_one();
        Ok(())
    }

    /// 兜底拉取（master → worker 的 transfer_pull 落地处）：全设备目录
    /// 找该任务执行记录，找到即入队 + 踢循环。**单一扫描不变量**
    /// （BUG-20261225-018）：定位扫描的目录由 [`Self::enqueue_from_src`]
    /// 直用，不对同一设备目录二次枚举——枚举不可信与构建失败统一诚实答
    /// assembling（瞬态观望，master 不记缺失——装配未完、枚举不可信、
    /// 入队构建失败三臂，见 [`crate::transfer::TransferPullReply`]）。
    /// 返回 wire 状态（queued / assembling / no_archive / dead / over_limit）。
    pub fn request_pull(&self, task_id: &str) -> &'static str {
        if task_id.is_empty() {
            return "no_archive";
        }
        // 停车条目诚实报——dead/over_limit 不会被推送
        // 循环拾取，回 "queued" 会让 master sweep 每轮空拉（master 对
        // "queued" 无停车闸，只有非 queued 才落 no_archive_seen 停拉）。
        // 手动重放（翻回 pending）后档案到达收件箱，由收件箱重灌腿恢复
        // （该腿不依赖 seen）——语义闭环。
        if let Some(state) = self.parked_state(task_id) {
            return state;
        }
        // （T-MRG-1 吞变更集）：档案管线装配未完（基线
        // sidecar + `.assembling-*` 标记在场，见
        // `exec_workspace::finish_task_exec`）时不得兜底重推——此刻入队
        // 只会送出无变更集的执行记录，发件箱幂等闸随后吞掉带变更集的正
        // 常入队，master 空集宽容把 worker 的实际改动静默合并为「无变
        // 更」。诚实答 assembling 让 master 观望，等正常完成腿交付完整
        // 载荷（执行记录 + 变更集同载荷原子落地）。
        let sanitized = crate::transfer::sanitize_transfer_id(task_id);
        let exec_dir = self.exec_root.join(&sanitized);
        if exec_dir
            .join(crate::exec_workspace::BASELINE_SIDECAR_NAME)
            .exists()
            && crate::exec_workspace::assembling_marker_path(&self.exec_root, task_id).exists()
        {
            return "assembling";
        }
        // BUG-20261121-061：多轮执行可能跨设备目录并存（重派 / 中继链），
        // 必须取字典序最新轮（与 find_task_dir 同一不变量）而非 read_dir
        // 平台序首匹配——首匹配在 NTFS 上由设备名字典序决定，选中旧轮入队
        // 后条目幂等 + master 对已归档任务停拉，新轮永久不可达（粘滞）。
        // logs 根缺席 = 无档（Ok(None) 同语义）；枚举不可信（BUG-20261223-045）
        // = 诚实答 assembling 瞬态观望——残缺清单 ≠ 无档，答 no_archive 会让
        // master 落 no_archive_seen 停拉、把粘滞固化；也不得新造未知态词
        // （落入 master 缺省停拉臂同伤害）。
        let (dev_name, dir) = match self.find_latest_task_dir_across_devices(task_id) {
            Ok(Some(v)) => v,
            Ok(None) => return "no_archive",
            Err(e) => {
                tracing::warn!(
                    task_id = %task_id,
                    error = %e,
                    "[Transfer] master 兜底拉取：执行记录枚举不可信——诚实答 \
                     assembling（master 观望，下轮 sweep 重拉）"
                );
                return "assembling";
            }
        };
        // BUG-20261225-018：首扫目录直用（enqueue_from_src），不再对同一
        // 设备目录二次枚举——045 的不可信 Err 原有第二个触点（enqueue →
        // find_task_dir），被外层 `Err(_) => "no_archive"` 吞成 no_archive
        // 定性 → master 落 no_archive_seen 停拉 → 粘滞固化（restart 才清），
        // 违反 transfer.rs wire 合同（枚举/装配不可信必须答 assembling）。
        // 二次枚举消除后该竞态窗口结构性不存在；入队构建失败（建目录/
        // 拷贝/收集/写条目——Windows AV 瞬态句柄类同源）诚实答 assembling
        // 观望，绝不做 no_archive 定性。
        match self.enqueue_from_src(task_id, &dev_name, &dir, None) {
            Ok(()) => {
                tracing::info!(
                    task_id = %task_id,
                    device = %dev_name,
                    "[Transfer] master 兜底拉取：已入队重推"
                );
                "queued"
            }
            Err(e) => {
                tracing::warn!(
                    task_id = %task_id,
                    device = %dev_name,
                    error = %e,
                    "[Transfer] master 兜底拉取：入队构建失败——诚实答 \
                     assembling（master 观望，下轮 sweep 重拉）"
                );
                "assembling"
            }
        }
    }

    /// 条目停车态探针：dead/over_limit → Some(态词)；
    /// 无条目 / 在途态（pending/pushing）→ None。entry.json 缺失或损坏 =
    /// None（走原路径——不因坏条目误报停车，enqueue 会诚实报错或入队）。
    fn parked_state(&self, task_id: &str) -> Option<&'static str> {
        let raw = std::fs::read_to_string(self.entry_dir(task_id).join("entry.json")).ok()?;
        let entry: OutboxEntry = serde_json::from_str(&raw).ok()?;
        match entry.state.as_str() {
            "dead" => Some("dead"),
            "over_limit" => Some("over_limit"),
            _ => None,
        }
    }

    // -- 启动清扫（崩溃兜底）------------------------------------------------

    /// worker 重启后调用一次：① `pushing`（推送中途死掉）重置回 `pending`
    /// 续推；② `over_limit` 护栏已调大则重新武装；③ 补入队「有执行残留但
    /// 无发件箱记录」的 cluster_logs 任务目录（崩溃窗口兜底——终态钩子没来
    /// 及执行的）。完成后踢一次循环。
    pub fn sweep_startup(&self) {
        let mut rearmed = 0usize;
        let mut enqueued = 0usize;
        // ①/② 条目重武装。
        for (mut entry, dir) in self.list_entries() {
            let limit = (self.max_bytes)();
            let rearm = match entry.state.as_str() {
                "pushing" => {
                    entry.last_error = Some("worker 重启中断续推".into());
                    true
                }
                "over_limit" if limit == 0 || entry.total_bytes <= limit => {
                    entry.last_error = Some("护栏调大重新武装".into());
                    true
                }
                _ => false,
            };
            if rearm {
                entry.state = "pending".into();
                if self.write_entry_at(&dir, &entry).is_ok() {
                    rearmed += 1;
                }
            }
        }
        // ③ 补入队 cluster_logs 残留。同任务多轮可能跨设备并存（重派 /
        // 中继链）——按 task_id 分组取目录名字典序最新轮入队（与
        // `find_task_dir` 同一不变量；BUG-20261121-061：旧形态 read_dir
        // 首匹配入队，平台序决定推旧轮还是新轮，且 entry.json 幂等闸会把
        // 错选固化）。年龄闸作用在最新轮上语义不变：最新轮超龄 = 更旧的
        // 轮更超龄。BUG-20261223-045：残留扫描枚举不可信（打开失败非
        // NotFound / 中途 Err）= 放弃整轮补入队（宁漏勿错——残缺清单可能
        // 漏掉真正的最新轮，错选旧轮入队即 061 粘滞固化；下轮重启重扫，
        // master request_pull 点名救取不受影响）。
        let newest = match collect_residual_newest(&self.logs_root) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "[Transfer] 启动清扫残留扫描枚举不可信——本轮放弃补入队 \
                     （宁漏勿错：错选旧轮入队会被条目幂等闸固化；下轮重扫）"
                );
                std::collections::HashMap::new()
            }
        };
        for (task_id, (dev_name, dir_name)) in newest {
            // F-NEW-3（四轮审计）：年龄闸——只补「新近」
            // 目录（崩溃窗口兜底本来意图）；更早的历史不自动重推，
            // 否则每次重启全量重放保留期内所有已送达任务（master
            // ingest 搬走落地实体后 dedup 放行）。超龄仍可由 master
            // `request_pull` 点名救取。
            if residual_dir_older_than(
                &dir_name,
                chrono::Local::now(),
                RESIDUAL_BACKFILL_MAX_AGE_SECS,
            ) {
                continue;
            }
            if self.entry_dir(&task_id).join("entry.json").exists() {
                continue;
            }
            match self.enqueue(&task_id, &dev_name) {
                Ok(()) => enqueued += 1,
                Err(e) => tracing::warn!(
                    task_id = %task_id,
                    device = %dev_name,
                    "[Transfer] 启动清扫补入队失败: {e}"
                ),
            }
        }
        if rearmed + enqueued > 0 {
            tracing::info!(
                rearmed,
                enqueued,
                "[Transfer] 发件箱启动清扫：中断续推 + 残留补入队"
            );
        }
        self.kick.notify_one();
    }

    // -- 推送循环 -----------------------------------------------------------

    /// 起后台推送循环（kick 即时 / 15s 兜底节拍；进程生命周期常驻）。
    ///
    /// BUG-20261114-019：停机臂（cancelled 第一臂，heartbeat r9 / devices
    /// BUG-20261114-015 家族纪律）——terminal 停机链（gateway runtime 收尾）
    /// 经 [`Self::stop_push_loop`] 取消，循环在 select 点即刻退出，不再于
    /// 停机排空窗内注册新 timer / 跑推送副作用。动态 start/stop 周期
    ///（tray/Dashboard）不消费本令牌。
    pub fn spawn_push_loop(self: &Arc<Self>) -> tokio::task::JoinHandle<()> {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = this.stop_token.cancelled() => break,
                    _ = this.kick.notified() => {}
                    _ = tokio::time::sleep(Duration::from_secs(PUSH_TICK_SECS)) => {}
                }
                this.process_once().await;
            }
        })
    }

    /// 终态停机：取消推送循环（BUG-20261114-019）。幂等（token cancel
    /// 幂等）；仅 gateway terminal 收尾链消费，动态 cluster start/stop
    /// 周期不得调用（循环是进程生命周期常驻，杀掉后无人重新 spawn）。
    pub fn stop_push_loop(&self) {
        self.stop_token.cancel();
    }

    /// 一轮推送：**有界并发 + 滑动窗口**处理全部 `pending` 条目（2026-11-14
    /// 审查发现 #4 队头阻塞根修；同日 e2e 回归改「滑动窗口收割」——首版
    /// 批量形态每 tick 吞吐被 cap 封顶（单目标 2 条/15s），单 master 大积压
    /// 场景队尾条目 6.5 分钟才推完，T-XFER 全套超窗口必败）。语义：
    /// - 并发两闸不变：全局 `push_concurrency`（默认 8）/ 单目标
    ///   `per_target_push_concurrency`（默认 2）= **同时在途上限**；
    /// - 滑动窗口：JoinSet 收割一条即按 created_at FIFO 补采一条 spawn，
    ///   cap 持续满载流动直至本轮候选（pending 且不在退避窗）扫完——
    ///   吞吐按并发上限流动，不再按 tick 批量节流；顺带消除 tick 级
    ///   队头（一条慢推送不再拖住整批收割）；
    /// - 被单目标闸住的条目**保留**在候选表（回填队首原序），该目标额度
    ///   释放即补采——不是丢弃等下 tick；
    /// - worker 在本调用内收割完毕才返回（跨 tick 无重叠，`pushing`
    ///   状态加重放只认 dead 态的前置就是防双推的完整守卫，无需额外互斥）。
    ///
    /// pub 供单测直接驱动（不起循环）。
    pub async fn process_once(self: &Arc<Self>) {
        let global_cap = self
            .push_concurrency
            .load(std::sync::atomic::Ordering::Relaxed)
            .max(1);
        let per_target_cap = self
            .per_target_push_concurrency
            .load(std::sync::atomic::Ordering::Relaxed)
            .max(1);
        let mut per_target_used: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        let mut set: tokio::task::JoinSet<String> = tokio::task::JoinSet::new();
        // 全量候选按 created_at FIFO 一次列出；被单目标闸住的条目回填队首
        // 原序保留，收割释放额度即重扫补采（每轮重扫 = O(候选) 的内存/
        // 时间解析与健康表读，纯内存开销，积压几百条量级可忽略）。
        let mut candidates: std::collections::VecDeque<(OutboxEntry, PathBuf)> =
            self.list_entries().into();
        loop {
            // 补位：在途 < 全局闸且候选表有可推条目 → spawn。
            while set.len() < global_cap {
                match self.next_pushable(&mut candidates, &mut per_target_used, per_target_cap) {
                    Some((entry, dir)) => {
                        let this = Arc::clone(self);
                        let target = entry.source_node.clone();
                        set.spawn(async move {
                            this.push_entry_worker(entry, dir).await;
                            target // 收割时释放单目标额度（cap = 同时在途上限）
                        });
                    }
                    None => break, // 本轮无可推条目（被闸的保留在候选表）
                }
            }
            if set.is_empty() {
                break;
            }
            // 收割一条 → 释放该目标额度 → 回顶补位（cap 持续满载流动）。
            match set.join_next().await {
                Some(Ok(target)) => {
                    if let Some(used) = per_target_used.get_mut(&target) {
                        *used = used.saturating_sub(1);
                    }
                }
                Some(Err(e)) => {
                    // worker panic：条目停留盘上 `pushing`（重启 sweep 重置
                    // 续推，与旧形态一致）；单目标额度本 tick 内不释放。
                    tracing::error!("[Transfer] 推送 worker 异常退出（JoinSet）: {e}");
                }
                None => break,
            }
        }
    }

    /// 候选表队首取下一条可推送条目（死信转 dead / 退避窗跳过 / 离线安静
    /// 跳过——三类跳过出队不再回来，单次调用内一次判定与旧形态一致）。
    /// 单目标闸满的条目**回填队首原序保留**（等该目标额度释放补采）；
    /// 全局闸由调用方以 set.len() 判定。命中即置 `pushing` 落盘并返回；
    /// 候选表无可推条目返回 None。
    fn next_pushable(
        self: &Arc<Self>,
        candidates: &mut std::collections::VecDeque<(OutboxEntry, PathBuf)>,
        per_target_used: &mut std::collections::HashMap<String, usize>,
        per_target_cap: usize,
    ) -> Option<(OutboxEntry, PathBuf)> {
        let mut gated_back: Vec<(OutboxEntry, PathBuf)> = Vec::new();
        let mut result = None;
        while let Some((mut entry, dir)) = candidates.pop_front() {
            if entry.state != "pending" {
                continue;
            }
            // 死信双闸（age 7 天 / attempts 1000，先到先死）——诚实转
            // dead 停车态，不再推送。死信可见（Dashboard）+ 可手动重放，不是
            // 静默丢弃；在推送尝试前判定，存量卡死条目下一 tick 即归位。
            if entry.attempts >= DEAD_LETTER_MAX_ATTEMPTS || self.dead_letter_age_due(&entry) {
                entry.state = "dead".into();
                entry.next_retry_at = None;
                let _ = self.write_entry_at(&dir, &entry);
                tracing::warn!(
                    task_id = %entry.task_id,
                    attempts = entry.attempts,
                    age_secs = entry_age_secs(&entry).unwrap_or(-1),
                    "[Transfer] 条目转死信停车（age 7 天 / attempts 1000 死信闸；Dashboard 可见，可手动重放）"
                );
                continue;
            }
            // 退避窗口内跳过（不计数、不打日志；出队不再回来）。
            if let Some(next) = entry.next_retry_at.as_deref() {
                match chrono::DateTime::parse_from_rfc3339(next) {
                    Ok(next) if chrono::Local::now() < next => continue,
                    _ => {}
                }
            }
            // 健康联动——对端离线 → 安静跳过（不计数、不打日志、不推进
            // 退避窗口），回 Online 后下一 tick（≤15s）自然恢复推送，省必败
            // RPC 调用与刷屏日志。出队不再回来（下 tick 重列）。
            let online = match self
                .online_check
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_ref()
            {
                Some(check) => check(&entry.source_node),
                None => true,
            };
            if !online {
                continue;
            }
            // 单目标闸（同时在途上限）：满 → 回填保留（等额度释放补采），
            // 继续扫其他目标。
            let used = per_target_used
                .entry(entry.source_node.clone())
                .or_default();
            if *used >= per_target_cap {
                gated_back.push((entry, dir));
                continue;
            }
            *used += 1;
            entry.state = "pushing".into();
            if self.write_entry_at(&dir, &entry).is_err() {
                continue;
            }
            result = Some((entry, dir));
            break;
        }
        // 被闸条目回填队首原序（保持 created_at FIFO）。
        for item in gated_back.into_iter().rev() {
            candidates.push_front(item);
        }
        result
    }

    /// 单条目推送 worker（process_once spawn；条目已在盘上置 `pushing`）。
    /// 结果分支与旧串行版逐字同语义：Delivered/NothingToSend 双删、
    /// Overlimit 先落盘后出卡、Err 退避记账留 pending。
    async fn push_entry_worker(self: Arc<Self>, mut entry: OutboxEntry, dir: PathBuf) {
        match self.attempt_push(&entry).await {
            Ok(PushOutcome::Delivered) | Ok(PushOutcome::NothingToSend) => {
                // 双删：master 已落盘（或 dedup 已有）→ 删本地。
                // BUG-20261114-013：阻塞退避不进 async——worker 同样跑在
                // 共享 executor 上，remove_dir_all_resilient 最坏
                // ~4.4s thread::sleep；Windows AV/索引器瞬时持句柄恰是
                // 该 helper 设计针对的常态场景，删刚写完的 outbox 目录
                // 命中率高。同 crate LOW-5 家族（task_result_store /
                // continuation_store / pair）同款 spawn_blocking 形态。
                let _ = tokio::task::spawn_blocking(move || {
                    crate::fsutil::remove_dir_all_resilient(&dir)
                })
                .await;
                tracing::info!(
                    task_id = %entry.task_id,
                    "[Transfer] 执行记录回传完成，本地发件箱清空"
                );
            }
            Ok(PushOutcome::Overlimit { total_bytes, limit }) => {
                entry.state = "over_limit".into();
                entry.last_error = Some(format!("载荷 {total_bytes} 字节超护栏 {limit}"));
                // 先落盘后通知（顺序倒转，T-XFER-5 误报根修）：master 出卡
                // 出现时 B 本地 over_limit 必已就位；落盘失败不再静默吞错
                // （此时盘上停留 pushing，重启 recovery 会重置重推）。
                if let Err(e) = self.write_entry_at(&dir, &entry) {
                    tracing::error!(
                        task_id = %entry.task_id,
                        "[Transfer] over_limit 状态落盘失败: {e}"
                    );
                }
                // 通知 master 出卡（best effort——master 不在场时本地
                // over_limit 标记仍保真）。
                let note = TransferOverlimit {
                    task_id: entry.task_id.clone(),
                    source_node: self.self_node_id.clone(),
                    total_bytes,
                    limit,
                    kind: TRANSFER_KIND_EXECUTION_RECORDS.into(),
                };
                let _ = self
                    .transport
                    .call(
                        &entry.source_node,
                        ACTION_TRANSFER_OVERLIMIT,
                        serde_json::to_value(&note).unwrap_or_default(),
                        Duration::from_secs(30),
                    )
                    .await;
                tracing::warn!(
                    task_id = %entry.task_id,
                    "[Transfer] 载荷超护栏：诚实标记 over_limit（不截断不丢弃）"
                );
            }
            Err(e) => {
                // 留 pending 重试；attempts 记账 + 退避调度（15s
                // 起步指数爬升、10 分钟封顶）+ 日志降频（裁决⑪）。
                entry.state = "pending".into();
                entry.attempts = entry.attempts.saturating_add(1);
                entry.last_error = Some(e.clone());
                let backoff = push_backoff_secs(entry.attempts);
                entry.next_retry_at = Some(
                    (chrono::Local::now() + chrono::Duration::seconds(backoff as i64)).to_rfc3339(),
                );
                let _ = self.write_entry_at(&dir, &entry);
                if entry.attempts <= PUSH_WARN_QUIET_AFTER
                    || entry.attempts.is_multiple_of(PUSH_WARN_EVERY)
                {
                    tracing::warn!(
                        task_id = %entry.task_id,
                        attempt = entry.attempts,
                        next_retry_in_secs = backoff,
                        "[Transfer] 推送失败（保留重试）: {e}"
                    );
                }
            }
        }
    }

    /// 死信 age 闸——created_at 距今 ≥ 7 天。created_at 解析失败按
    /// 未到期处理（条目仍受 attempts 闸兜底）。
    fn dead_letter_age_due(&self, entry: &OutboxEntry) -> bool {
        entry_age_secs(entry).is_some_and(|age| age >= DEAD_LETTER_AGE_SECS)
    }

    /// 推送单个条目：护栏（+ overlimit 通知）→ [`push_transfer_dir`]
    /// 全序列（begin dedup/have → 逐块 → end）。
    async fn attempt_push(&self, entry: &OutboxEntry) -> Result<PushOutcome, String> {
        let payload = self.entry_dir(&entry.task_id).join("payload");
        let limit = (self.max_bytes)();
        match push_transfer_dir(
            self.transport.as_ref(),
            &entry.source_node,
            &entry.task_id,
            TRANSFER_KIND_EXECUTION_RECORDS,
            &self.self_node_id,
            &payload,
            limit,
        )
        .await?
        {
            PushDirOutcome::Delivered => Ok(PushOutcome::Delivered),
            PushDirOutcome::NothingToSend => Ok(PushOutcome::NothingToSend),
            PushDirOutcome::Overlimit {
                total_bytes: total, ..
            } => {
                // worker 侧护栏：携带实测值返回，通知 master 的动作上移到
                // process_once（先落盘 over_limit 后出卡，关闭「卡已出现而
                // 本地状态未就位」的时序窗）。
                Ok(PushOutcome::Overlimit {
                    total_bytes: total,
                    limit,
                })
            }
        }
    }

    // -- 磁盘布局辅助 -------------------------------------------------------

    fn entry_dir(&self, task_id: &str) -> PathBuf {
        self.outbox_root.join(sanitize_transfer_id(task_id))
    }

    fn list_entries(&self) -> Vec<(OutboxEntry, PathBuf)> {
        let mut out = Vec::new();
        let Ok(dirs) = std::fs::read_dir(&self.outbox_root) else {
            return out;
        };
        for d in dirs.flatten() {
            if !d.path().is_dir() {
                continue;
            }
            match std::fs::read_to_string(d.path().join("entry.json"))
                .map_err(|e| e.to_string())
                .and_then(|raw| {
                    serde_json::from_str::<OutboxEntry>(&raw).map_err(|e| e.to_string())
                }) {
                Ok(entry) => out.push((entry, d.path())),
                Err(e) => tracing::warn!(
                    dir = %d.path().display(),
                    "[Transfer] 发件箱条目损坏（跳过）: {e}"
                ),
            }
        }
        out.sort_by(|a, b| created_at_order(&a.0.created_at, &b.0.created_at));
        out
    }

    fn write_entry(&self, entry: &OutboxEntry) -> Result<(), String> {
        self.write_entry_at(&self.entry_dir(&entry.task_id), entry)
    }

    /// entry.json 原子写（读侧以在场为完整标记；起委托
    /// 唯一临时名权威 helper——固定 `.entry.json.tmp` 并发互踩）。
    fn write_entry_at(&self, dir: &Path, entry: &OutboxEntry) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("建目录失败: {e}"))?;
        let json = serde_json::to_string_pretty(entry).map_err(|e| e.to_string())?;
        nemesis_utils::file::write_file_atomic(
            &dir.join("entry.json").to_string_lossy(),
            json.as_bytes(),
            0o644,
        )
        .map_err(|e| format!("entry 落盘失败: {e}"))
    }

    /// 定位 `cluster_logs/{source_node}/…_{task_id}` 执行记录目录（多轮
    /// 执行取字典序最大 = 最新）。
    ///
    /// BUG-20261223-045：枚举不可信（打开失败非 NotFound / 中途 Err）=
    /// `Err` 上抛拒绝选轮——旧形态 open 失败静默 None、`.flatten()` 吞中途
    /// Err 截断清单照常选轮；截断清单可能漏掉真正的最新轮（BUG-20261121-061
    /// 旧轮粘滞同款伤害面）。
    fn find_task_dir(&self, source_node: &str, task_id: &str) -> Result<Option<PathBuf>, String> {
        let device = self.logs_root.join(sanitize_transfer_id(source_node));
        let tasks = match std::fs::read_dir(&device) {
            Ok(t) => t,
            // 设备目录缺席 = 无执行记录（合法无档），非枚举不可信。
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(format!(
                    "设备目录枚举失败（{}）：{e}——清单不可信，拒绝选轮",
                    device.display()
                ));
            }
        };
        find_task_dir_in(tasks, task_id)
    }

    /// 跨设备定位该任务执行记录目录，取**字典序最新轮**，返回
    /// (设备名, 目录)（logs 根缺席 / 无命中 = Ok(None)；枚举不可信 =
    /// `Err`，BUG-20261223-045）。
    ///
    /// 多轮执行（同 worker 同 task_id 重派 / 中继链各留一轮）可能跨设备
    /// 目录并存（BUG-20261121-061）：选择必须与 [`Self::find_task_dir`]
    /// 同一不变量——「多轮执行取字典序最大 = 最新」（ts 前缀定宽，字典序
    /// = 时间序）——而非 read_dir 平台序首匹配。首匹配在 NTFS 上由设备名
    /// 字典序决定；选中旧轮入队后条目幂等 + master 对已归档任务停拉，
    /// 新轮**永久不可达**（粘滞，不只「推了旧轮」一轮的伤害）。枚举不可信
    /// 时同样拒绝选轮：截断清单可能漏掉真正的最新轮，照常选轮 = 同款
    /// 粘滞伤害面。
    ///
    /// 按**目录名**（非全路径）比较：全路径比较会被设备名前缀支配——
    /// 设备名字典序 ≠ 轮次新旧（设备 `zeta` 的旧轮全路径 > 设备 `alpha`
    /// 的新轮全路径）。设备内多轮由 [`Self::find_task_dir`] 在 enqueue
    /// 时二次收口，两处不变量一致。
    ///
    /// 含 `_unknown` 设备：request_pull 点名救取是 `_unknown` 残留唯一
    /// 可救路径（sweep ③ 主动跳过它——无主记录不可寻址，注释在档）；
    /// 本 helper 只改选择策略，不改资格集。
    fn find_latest_task_dir_across_devices(
        &self,
        task_id: &str,
    ) -> Result<Option<(String, PathBuf)>, String> {
        let devices = match std::fs::read_dir(&self.logs_root) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(format!(
                    "logs 根枚举失败（{}）：{e}——清单不可信，拒绝选轮",
                    self.logs_root.display()
                ));
            }
        };
        find_latest_task_dir_in(devices, task_id)
    }
}

/// 设备内选轮注入核（BUG-20261223-045）：真目录 wrapper 拆条目流——std
/// ReadDir 两平台均无真 OS 确定性中途失败触发形态，回归锁经故障拼接注入。
/// 每条目 Err = Err 上抛拒绝选轮（截断清单可能漏最新轮——旧轮粘滞伤害面）。
fn find_task_dir_in(
    tasks: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    task_id: &str,
) -> Result<Option<PathBuf>, String> {
    let mut best: Option<PathBuf> = None;
    for t in tasks {
        let t =
            t.map_err(|e| format!("设备目录枚举中断：{e}——清单不可信，拒绝选轮（防旧轮粘滞）"))?;
        if !t.path().is_dir() {
            continue;
        }
        let name = t.file_name().to_string_lossy().to_string();
        if task_dir_matches(&name, task_id) {
            let take_newer = match &best {
                Some(b) => b.to_string_lossy() < t.path().to_string_lossy(),
                None => true,
            };
            if take_newer {
                best = Some(t.path());
            }
        }
    }
    Ok(best)
}

/// 跨设备选轮注入核：设备级条目流注入（设备内清单枚举不可信臂与
/// [`find_task_dir_in`] 同源同策略——设备经其二次收口）。设备目录打开
/// NotFound = 清扫/搬走中途消失的竞态，该设备无候选不否决全局；其余
/// 打开失败与逐条目 Err = 清单不可信，Err 上抛拒绝选轮。
fn find_latest_task_dir_in(
    devices: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    task_id: &str,
) -> Result<Option<(String, PathBuf)>, String> {
    let mut best: Option<(String, String, PathBuf)> = None; // (设备名, 目录名, 目录)
    for dev in devices {
        let dev = dev.map_err(|e| format!("logs 根枚举中断：{e}——清单不可信，拒绝选轮"))?;
        if !dev.path().is_dir() {
            continue;
        }
        let dev_name = dev.file_name().to_string_lossy().to_string();
        let tasks = match std::fs::read_dir(dev.path()) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(format!(
                    "设备目录枚举失败（{}）：{e}——清单不可信，拒绝选轮",
                    dev.path().display()
                ));
            }
        };
        if let Some(dir) = find_task_dir_in(tasks, task_id)? {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let take_newer = match &best {
                Some((_, b, _)) => *b < name,
                None => true,
            };
            if take_newer {
                best = Some((dev_name, name, dir));
            }
        }
    }
    Ok(best.map(|(dev, _, dir)| (dev, dir)))
}

/// 启动清扫 ③ 的残留扫描（task_id → (设备名, 最新轮目录名)）。任何枚举
/// 不可信（打开失败非 NotFound / 中途 Err）= `Err` 上抛——调用方放弃整轮
/// 补入队（BUG-20261223-045 宁漏勿错：错选旧轮入队会被条目幂等闸固化，
/// BUG-20261121-061 粘滞面；下轮重启重扫，master request_pull 点名救取
/// 不受影响）。logs 根缺席 = Ok(空)（无事可补）。
fn collect_residual_newest(
    logs_root: &Path,
) -> Result<std::collections::HashMap<String, (String, String)>, String> {
    let devices = match std::fs::read_dir(logs_root) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(std::collections::HashMap::new());
        }
        Err(e) => {
            return Err(format!(
                "logs 根枚举失败（{}）：{e}——清单不可信",
                logs_root.display()
            ));
        }
    };
    collect_residual_newest_in(devices)
}

/// 上者的设备级条目流注入核（BUG-20261223-045：std ReadDir 两平台均无真
/// OS 确定性中途失败触发形态，回归锁经故障拼接注入）。`_unknown` 设备
/// 跳过（无主记录不可寻址，反向兜底拉取仍可救——语义与原 inline 臂一致）；
/// 设备目录打开 NotFound = 清扫/搬走竞态，跳过该设备；其余打开失败与
/// 逐条目 Err = 清单不可信，Err 上抛。
fn collect_residual_newest_in(
    devices: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
) -> Result<std::collections::HashMap<String, (String, String)>, String> {
    let mut newest: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    for dev in devices {
        let dev = dev.map_err(|e| format!("logs 根枚举中断：{e}——清单不可信"))?;
        let dev_name = dev.file_name().to_string_lossy().to_string();
        if !dev.path().is_dir() {
            continue;
        }
        if dev_name == "_unknown" {
            // 无主记录（source 未知）不可寻址——补入队只会永久重试
            // 失败。诚实跳过（反向兜底拉取仍可救：master 知道
            // task_id 时主动来拉）。
            continue;
        }
        let tasks = match std::fs::read_dir(dev.path()) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(format!(
                    "设备目录枚举失败（{}）：{e}——清单不可信",
                    dev.path().display()
                ));
            }
        };
        for t in tasks {
            let t = t.map_err(|e| format!("设备目录枚举中断：{e}——清单不可信"))?;
            if !t.path().is_dir() {
                continue;
            }
            let name = t.file_name().to_string_lossy().to_string();
            let Some(task_id) = derive_task_id_from_dir(&name) else {
                continue;
            };
            newest
                .entry(task_id)
                .and_modify(|(d, n)| {
                    if *n < name {
                        *d = dev_name.clone();
                        *n = name.clone();
                    }
                })
                .or_insert((dev_name.clone(), name));
        }
    }
    Ok(newest)
}

// ---------------------------------------------------------------------------
// 通用分块目录推送（outbox 执行记录与 / 基线推送的统一定义）
// ---------------------------------------------------------------------------

/// `dir` 全量分块推给 `peer`：begin（dedup/have 续传/对端 over_limit 拒收）
/// → 逐文件逐块（内存上界 = chunk_size）→ end。`max_bytes`（0=不限）本地
/// 预检。对端 error 帧 / 传输失败 = Err（调用方按自身语义重试或停车）。
pub async fn push_transfer_dir(
    transport: &dyn TransferTransport,
    peer: &str,
    task_id: &str,
    kind: &str,
    source_node: &str,
    dir: &Path,
    max_bytes: u64,
) -> Result<PushDirOutcome, String> {
    let files = collect_dir_files(dir)?;
    if files.is_empty() {
        return Ok(PushDirOutcome::NothingToSend);
    }
    let total: u64 = files.iter().map(|f| f.size).sum();
    if max_bytes > 0 && total > max_bytes {
        return Ok(PushDirOutcome::Overlimit {
            total_bytes: total,
            limit: max_bytes,
        });
    }
    let hash = content_hash(&files);
    let chunk = chunk_bytes();
    // 确定性 transfer_id：同内容同块大小跨重启同 id（续传依据）；
    // 块大小变更 = 新 id = 全新 staging（防旧块跨界拼接腐坏）。
    let transfer_id = format!(
        "{}-{}-{}",
        sanitize_transfer_id(task_id),
        &hash[..hash.len().min(12)],
        chunk
    );
    let begin = TransferBegin {
        transfer_id: transfer_id.clone(),
        task_id: task_id.to_string(),
        kind: kind.to_string(),
        source_node: source_node.to_string(),
        total_bytes: total,
        chunk_size: chunk,
        chunk_count: chunk_count(&files, chunk),
        content_hash: hash,
        files: files.clone(),
    };
    let reply_val = transport
        .call(
            peer,
            ACTION_TRANSFER_BEGIN,
            serde_json::to_value(&begin).map_err(|e| e.to_string())?,
            Duration::from_secs(60),
        )
        .await?;
    let reply: TransferBeginReply =
        serde_json::from_value(reply_val).map_err(|e| format!("begin 回复解析失败: {e}"))?;
    match reply.status.as_str() {
        "dedup" => return Ok(PushDirOutcome::Delivered), // 对端已有同档
        "over_limit" => {
            return Ok(PushDirOutcome::Overlimit {
                total_bytes: total,
                limit: 0, // 对端未回传护栏值——只标记事实
            });
        }
        "ok" => {}
        other => return Err(format!("begin 异常状态 {other}: {:?}", reply.error)),
    }
    // 逐文件开句柄、逐块 seek 读（内存上界 = chunk_size，不整包进内存）。
    // have 里的块跳过（断点续传）。
    let plan = plan_chunks(&begin.files, begin.chunk_size);
    let chunk_timeout = Duration::from_secs(120);
    let end_timeout = Duration::from_secs(600); // 对端组装大档需要时间
    for (file_idx, file) in begin.files.iter().enumerate() {
        let seqs: Vec<usize> = (0..plan.len()).filter(|&s| plan[s].0 == file_idx).collect();
        if seqs.iter().all(|s| reply.have.contains(s)) {
            continue;
        }
        let path = dir.join(&file.path);
        let mut handle =
            std::fs::File::open(&path).map_err(|e| format!("打开 {}: {e}", file.path))?;
        use std::io::{Read, Seek, SeekFrom};
        for &seq in &seqs {
            if reply.have.contains(&seq) {
                continue;
            }
            let (_, off, len) = plan[seq];
            let mut buf = vec![0u8; len];
            handle
                .seek(SeekFrom::Start(off))
                .map_err(|e| format!("seek {}: {e}", file.path))?;
            handle
                .read_exact(&mut buf)
                .map_err(|e| format!("读 {}: {e}", file.path))?;
            let req = TransferChunk {
                transfer_id: transfer_id.clone(),
                seq,
                total: plan.len(),
                data_b64: b64_encode(&buf),
                sha256: sha256_hex(&buf),
            };
            transport
                .call(
                    peer,
                    ACTION_TRANSFER_CHUNK,
                    serde_json::to_value(&req).map_err(|e| e.to_string())?,
                    chunk_timeout,
                )
                .await?;
            // UAT 钩子（见 chunk_delay_ms）：非零时逐块停顿，拉长推送窗口。
            let delay = chunk_delay_ms();
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
    }
    let end_val = transport
        .call(
            peer,
            ACTION_TRANSFER_END,
            json!({ "transfer_id": transfer_id }),
            end_timeout,
        )
        .await?;
    let end: TransferEndReply =
        serde_json::from_value(end_val).map_err(|e| format!("end 回复解析失败: {e}"))?;
    if end.status != "ok" {
        return Err(format!("end 未确认: {:?}", end.error));
    }
    Ok(PushDirOutcome::Delivered)
}

// ---------------------------------------------------------------------------
// 纯函数辅助
// ---------------------------------------------------------------------------

/// 任务目录名是否属于该任务（后缀 `_` + 原样 / 安全化两种形态都认——
/// RequestLogger 与本 crate 的 sanitize 实现不同源，真实 task id（uuid）
/// 下两者同为恒等）。
pub(crate) fn task_dir_matches(dir_name: &str, task_id: &str) -> bool {
    let s = sanitize_transfer_id(task_id);
    dir_name.ends_with(&format!("_{task_id}")) || dir_name.ends_with(&format!("_{s}"))
}

/// 目录名 → task_id（剥 24 字符 ts 前缀；形态不符 = None，宁缺毋错键）。
fn derive_task_id_from_dir(dir_name: &str) -> Option<String> {
    let b = dir_name.as_bytes();
    if dir_name.len() > TASK_DIR_TS_PREFIX && b[TASK_DIR_TS_PREFIX - 1] == b'_' {
        Some(dir_name[TASK_DIR_TS_PREFIX..].to_string())
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// 传输 handler 工厂（节点侧接收入口——master 收 begin/chunk/end/overlimit，
// worker 收 pull；全员同注册，按角色自然分流）
// ---------------------------------------------------------------------------

/// 在 Cluster 上注册分块传输通道的全部 5 个 handler。要求 cluster 已运行
/// （与 register_task_recovery_handlers 同款约束，失败由调用方诚实记 warn）。
pub fn register_transfer_handlers(
    cluster: &crate::cluster::Cluster,
    sink: Arc<crate::transfer::TransferSink>,
    outbox: Option<Arc<TransferOutbox>>,
) -> Result<(), String> {
    let sink_begin = sink.clone();
    cluster.register_rpc_handler(
        crate::transfer::ACTION_TRANSFER_BEGIN,
        Box::new(move |payload| {
            let req: TransferBegin = serde_json::from_value(payload)
                .map_err(|e| format!("transfer_begin 载荷解析失败: {e}"))?;
            let reply = sink_begin.begin(&req);
            serde_json::to_value(&reply).map_err(|e| e.to_string())
        }),
    )?;
    let sink_chunk = sink.clone();
    cluster.register_rpc_handler(
        crate::transfer::ACTION_TRANSFER_CHUNK,
        Box::new(move |payload| {
            let req: TransferChunk = serde_json::from_value(payload)
                .map_err(|e| format!("transfer_chunk 载荷解析失败: {e}"))?;
            sink_chunk.chunk(&req)?;
            Ok(json!({ "status": "ok" }))
        }),
    )?;
    let sink_end = sink.clone();
    cluster.register_rpc_handler(
        crate::transfer::ACTION_TRANSFER_END,
        Box::new(move |payload| {
            let transfer_id = payload
                .get("transfer_id")
                .and_then(|v| v.as_str())
                .ok_or("transfer_end 缺 transfer_id")?;
            let reply = sink_end.end(transfer_id)?;
            serde_json::to_value(&reply).map_err(|e| e.to_string())
        }),
    )?;
    // transfer_overlimit（worker 本地护栏拦下时的通知；master 出卡走
    // TransferSink::set_on_overlimit 接线的回调）。
    let sink_ol = sink;
    cluster.register_rpc_handler(
        crate::transfer::ACTION_TRANSFER_OVERLIMIT,
        Box::new(move |payload| {
            let req: TransferOverlimit = serde_json::from_value(payload)
                .map_err(|e| format!("transfer_overlimit 载荷解析失败: {e}"))?;
            sink_ol.note_overlimit(&req);
            Ok(json!({ "status": "noted" }))
        }),
    )?;
    // transfer_pull（master 兜底拉取；worker 侧落地为入队重推）。
    if let Some(ob) = outbox {
        cluster.register_rpc_handler(
            crate::transfer::ACTION_TRANSFER_PULL,
            Box::new(move |payload| {
                let task_id = payload
                    .get("task_id")
                    .and_then(|v| v.as_str())
                    .ok_or("transfer_pull 缺 task_id")?;
                let status = ob.request_pull(task_id);
                Ok(json!({ "status": status }))
            }),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;

// 覆盖率补充批次：死信列举/重放失败面 / request_pull·sweep 失败形态 /
// 死信 age 闸 / 空载荷即删 / list_entries·find_task_dir 磁盘形态 /
// push_transfer_dir begin 三态 + 部分续传 + end 未确认。
#[cfg(test)]
mod cov_tests;
