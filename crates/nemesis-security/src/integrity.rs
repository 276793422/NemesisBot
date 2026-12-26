//! Integrity Audit Chain - Layer 8
//! Merkle-based SHA256 audit chain with JSONL persistence, segment rotation,
//! export/load, and sign field support.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// 支持的最高 hash 公式版本。fail-closed 守卫只此一处：`compute_event_hash`
/// 未知版本返回空串 + `verify_chain` fast-path 分支（BUG-20261120-002 把
/// 版本闸收进单点后，Dashboard 诊断 wrapper 直接委托、不再重复实现版本
/// 闸——双闸漂移会重演 #31 v2 假阳性事故：#31 加 v2 时 web 侧 wrapper 恒
/// cap >1，v2 事件在 Dashboard 链诊断恒算空 hash 报假 mismatch）。新增
/// 版本必须同时改本常量与 `compute_event_hash` 的对应 `>=` 臂。
pub const MAX_SUPPORTED_HASH_VERSION: u8 = 3;

/// #59 静态加密组件名（信封 `kid` 字段 / `security.storage_encryption.
/// components` 值域；`nemesis_utils::storage_enc` 的 encrypt/decrypt 都
/// 以此寻 DEK——`vault:storage/audit_chain` 别名条目）。
pub(crate) const STORAGE_ENC_COMPONENT: &str = "audit_chain";

/// Audit event for the integrity chain.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub id: String,
    pub timestamp: String,
    pub operation: String,
    pub tool_name: String,
    pub user: String,
    pub source: String,
    pub target: String,
    pub decision: String,
    pub reason: String,
    pub hash: String,
    pub prev_hash: String,
    /// Optional Ed25519 signature of the event hash.
    #[serde(default)]
    pub sign: Option<String>,
    /// Hash formula version. 0 = legacy（prev/timestamp/operation/tool/user/
    /// target/decision 七字段裸拼接）；1 = v1（追加 source + reason——审计
    /// 叙述与来源进防篡改覆盖）；2 = v2（v1 字段 + instance_id 进覆盖，
    /// #31 单机实例身份；BUG-20261120-002 起全字段 u64 LE 长度前缀，消字段
    /// 边界歧义）；3 = v3（v2 字段 + security_level 进覆盖，#2 W2 审计
    /// 携带级别）。serde default 让旧链照常加载与验证（BUG-20261102-305：
    /// 旧公式不含 reason，篡改「为何放行/拒绝」的取证叙述不破坏链验证）。
    #[serde(default)]
    pub hash_version: u8,
    /// 产出本事件的 bot 实例身份（workspace/identity.json 持久 UUID，
    /// W1 #31）。None = 实例身份未注入（hash 走 v1，字节不变零扰动）；
    /// Some = hash_version 2（v1 字段 + instance_id 进覆盖）。
    #[serde(default)]
    pub instance_id: Option<String>,
    /// 事件发生时的安全档位（#2 审计携带级别，W2 2026-11-20）。None =
    /// 档位未注入（hash 走 v2 及以下公式，字节不变零扰动）；Some =
    /// hash_version 3（v2 字段 + security_level 进覆盖）——审计叙述
    /// 「这条放行/拒绝发生在什么安全姿态下」，事后取证可按档位分层。
    #[serde(default)]
    pub security_level: Option<String>,
}

/// Audit chain configuration.
#[derive(Debug, Clone)]
pub struct AuditChainConfig {
    pub enabled: bool,
    pub storage_path: PathBuf,
    pub max_file_size: u64,
    pub verify_on_load: bool,
    /// Max events per segment before rotation.
    pub max_events_per_segment: u64,
    /// Optional signing key for event signatures.
    pub signing_key: Option<String>,
}

impl Default for AuditChainConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            storage_path: PathBuf::from("audit_chain.jsonl"),
            max_file_size: 50 * 1024 * 1024,
            verify_on_load: false,
            max_events_per_segment: 100_000,
            signing_key: None,
        }
    }
}

/// Returns a reasonable default configuration.
///
/// Equivalent to Go's `DefaultAuditChainConfig()`.
pub fn default_audit_chain_config() -> AuditChainConfig {
    AuditChainConfig::default()
}

/// 外置锚文件结构（单行 JSON，BUG-6）。`head_hash` 是唯一对账键——
/// total/segments 仅供取证叙述（链与锚按事件数对不齐而头一致时不算
/// 异常：历史链可能有不可解析行，头一致 = 链就在锚记录的位置）。
#[derive(Debug, Serialize, Deserialize)]
struct ChainAnchor {
    head_hash: String,
    total_events: u64,
    segment_count: u64,
    updated_at: String,
}

/// Merkle audit chain with segment rotation and export.
///
/// Thread-safe: all mutable state is protected by locks or atomic counters.
pub struct AuditChain {
    config: AuditChainConfig,
    last_hash: parking_lot::Mutex<String>,
    event_count: std::sync::atomic::AtomicU64,
    segment_count: std::sync::atomic::AtomicU64,
    total_events: std::sync::atomic::AtomicU64,
    /// Whether the chain has been closed.
    closed: std::sync::atomic::AtomicBool,
    /// append 全程串行锁（横扫九期补网）：链不变量是
    /// 「行 i.prev == 行 i-1.hash」——last_hash 的读与写原是两次独立取锁，
    /// 中间算 hash 的窗口无锁，并发 append 各读到同一 prev ⇒ 链分叉
    /// （verify 的 prev_hash != 前一行 hash 必 FAIL）。本锁罩「读 prev →
    /// 算 hash → 写 last → 落盘 → rotation」全程。
    append_lock: parking_lot::Mutex<()>,
    /// #31 单机实例身份（W1）：Some = 新事件走 hash v2（v1 字段 +
    /// instance_id 进覆盖）；None = v1 字节不变（默认，零扰动）。装配点
    /// 注入（[`AuditChain::set_instance_id`]，gateway build_security_plugin）。
    instance_id: parking_lot::Mutex<Option<String>>,
    /// #2 审计携带级别（W2）：Some = 新事件走 hash v3（v2 字段 +
    /// security_level 进覆盖）；None = v2 及以下字节不变（默认）。装配点
    /// 注入（[`AuditChain::set_security_level`]，build_security_plugin）。
    security_level: parking_lot::Mutex<Option<String>>,
    /// 链头外置锚路径（BUG-6 2026-11-25 远程 home 取证）：Some = 每次
    /// 链尾推进后把 head_hash/事件数写到该文件（与链目录**不同故障域**，
    /// 装配点给 config/ 下的路径），load_segments 回载时对账——链被整链
    /// 清除/截断后锚仍在 → 可检测「审计链被清」痕迹。None = 锚面关闭
    /// （默认，既有构造点零扰动——builder 注入形态同 set_instance_id，
    /// 避免 AuditChainConfig 字面量 59 处 Construction 站点churn）。
    anchor_path: parking_lot::Mutex<Option<PathBuf>>,
}

impl AuditChain {
    /// 创世 prev_hash（首事件无前驱）。完整链的首事件 prev 恒为全零——
    /// 「导出/导入集首事件 prev 非全零」= 集合缺头（主链段缺失），缺头
    /// 链 verify 恒绿（首事件免 prev 检查），必须在出入口显式拒绝
    /// （BUG-20261224-001）。
    const GENESIS_PREV_HASH: &'static str =
        "0000000000000000000000000000000000000000000000000000000000000000";

    pub fn new(config: AuditChainConfig) -> Self {
        let last_hash = parking_lot::Mutex::new(Self::GENESIS_PREV_HASH.to_string());
        Self {
            config,
            last_hash,
            event_count: std::sync::atomic::AtomicU64::new(0),
            segment_count: std::sync::atomic::AtomicU64::new(1),
            total_events: std::sync::atomic::AtomicU64::new(0),
            closed: std::sync::atomic::AtomicBool::new(false),
            append_lock: parking_lot::Mutex::new(()),
            instance_id: parking_lot::Mutex::new(None),
            security_level: parking_lot::Mutex::new(None),
            anchor_path: parking_lot::Mutex::new(None),
        }
    }

    /// #31：实例身份注入（builder 形态，装配点调用；None = 保持 v1）。
    /// Interior Mutex——注入后所有后续 append 的新事件带身份（hash v2）。
    pub fn set_instance_id(&self, instance_id: Option<String>) {
        *self.instance_id.lock() = instance_id;
    }

    /// #2：安全档位注入（builder 形态，装配点调用；None = 不盖章，v2
    /// 及以下公式）。Interior Mutex——注入后所有后续 append 的新事件带
    /// 档位（hash v3）。值应是规范小写（`SecurityLevel::as_str`）。
    pub fn set_security_level(&self, security_level: Option<String>) {
        *self.security_level.lock() = security_level;
    }

    /// 链头外置锚路径注入（builder 形态，装配点调用——必须在
    /// [`Self::load_segments`] **之前**，回载对账才生效；None = 锚面关闭）。
    /// 锚的父目录在注入时一次性创建（复核 2026-11-26：此前每次 append 在
    /// append_lock 内重跑 create_dir_all——热路径双倍 fs syscall；装配期
    /// 一次建好，写失败路径 warn 诚实兜底；运行中父目录被外力删除由
    /// append 的 NotFound 自愈臂兜底，2026-12-06）。语义见字段注释与
    /// [`Self::reconcile_anchor`]。
    pub fn set_anchor_path(&self, path: Option<PathBuf>) {
        if let Some(p) = &path
            && let Some(parent) = p.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            tracing::warn!(
                target: "nemesis_security::integrity",
                path = %parent.display(),
                error = %e,
                "[AuditChain] 外置锚目录预创建失败（后续锚写入将诚实告警）: {e}"
            );
        }
        *self.anchor_path.lock() = path;
    }

    /// Append an event to the audit chain.
    ///
    /// Returns an error if the chain has been closed, or if the event could
    /// not be persisted to disk (in which case the in-memory chain tail is
    /// NOT advanced — memory stays consistent with disk).
    pub fn append(
        &self,
        operation: &str,
        tool_name: &str,
        user: &str,
        source: &str,
        target: &str,
        decision: &str,
        reason: &str,
    ) -> Result<AuditEvent, String> {
        self.append_with_sign(
            operation, tool_name, user, source, target, decision, reason, None,
        )
    }

    /// Append an event with an optional signature.
    ///
    /// Returns an error if the chain has been closed, or if the event could
    /// not be persisted to disk (in which case the in-memory chain tail is
    /// NOT advanced — memory stays consistent with disk).
    pub fn append_with_sign(
        &self,
        operation: &str,
        tool_name: &str,
        user: &str,
        source: &str,
        target: &str,
        decision: &str,
        reason: &str,
        sign: Option<String>,
    ) -> Result<AuditEvent, String> {
        if self.is_closed() {
            return Err("audit chain is closed".to_string());
        }
        // 全程临界区（横扫九期）：prev 读取与 last 写入之间不得插入第二个
        // append，否则链分叉（结构体注释）。
        let _chain = self.append_lock.lock();

        // 跨进程互斥 + 锁内盘上状态对齐（BUG-20261206-081）：append_lock 只
        // 串行本进程——gateway 与 headless run/ACP 并存（有意支持的部署形态，
        // gateway.rs 锁注释明文）时两个进程各自 load_segments 到同一链尾，各
        // 以同一 prev 落盘 ⇒ 第二个写者事件 prev ≠ 盘上前一行，verify 恒红
        // （实机复现：双进程同窗交错后 4 行链第 3 行 prev 断链；交错是中间
        // 损坏，heal 只管尾，无自愈路径）——第 8 层防篡改能力被支持形态打穿。
        // 文件锁跨进程串行 + align_memory_with_disk_locked 把内存链尾/段游标
        // 采纳为盘上真实尾后续链。锚写（write_anchor_locked）随之入锁——
        // 此前双进程 truncate 写锚互覆（最后写者赢）一并根治。
        with_chain_file_lock(&self.config.storage_path, |dir_healed| {
            self.align_memory_with_disk_locked(dir_healed)?;
            self.append_locked(
                operation, tool_name, user, source, target, decision, reason, sign,
            )
        })
    }

    /// append 主体（BUG-20261206-081 调用约定）：必须在 append_lock（进程内
    /// 串行）+ 跨进程文件锁内调用，且 [`Self::align_memory_with_disk_locked`]
    /// 已先行对齐（盘上尾 = 内存尾，prev 才可信）。自 append_with_sign 原样
    /// 迁入（heal → prev → hash → 盘先行 → 计数 → rotate → 锚），行为零变更。
    #[allow(clippy::too_many_arguments)]
    fn append_locked(
        &self,
        operation: &str,
        tool_name: &str,
        user: &str,
        source: &str,
        target: &str,
        decision: &str,
        reason: &str,
        sign: Option<String>,
    ) -> Result<AuditEvent, String> {
        // 撕裂尾防护（BUG-20261114-005，BUG-20261113-168 event_ledger 同族）：
        // 上一笔 writeln 撕裂（磁盘满中途落盘/进程死）留下的半行残迹若不
        // 处理，本笔追加会拼接其后成不可解析行——新事件内存链尾已推进但盘上
        // 不可解析 ⇒ 解析视图从下一事件起永久断链（verify 恒红无修复路径）。
        // 必须在 prev_hash 读取**之前**执行（Restored 分支把恢复事件采纳为
        // 链尾，本笔事件要链到它而不是到恢复前的旧链尾）；append_lock 内
        // 调用（串行保证）。
        let storage_path = self.get_current_segment_path();
        match heal_segment_tail(&storage_path)? {
            TailHeal::Restored(ev) => {
                // 残迹是丢换行的完整事件（content 与 "\n" 两段写之间断裂）
                // ——换行已补，事件已在盘上；把它采纳为本进程链尾（本进程
                // 撕裂时 writeln 返回 Err 未推进内存）。prev 不对齐 = 异常
                // 态（并发/外部写入），fail-closed 诚实拒绝。
                let mut lh = self.last_hash.lock();
                if ev.prev_hash != *lh {
                    return Err(format!(
                        "audit chain healed-tail event prev_hash mismatch (expected {}, got {})",
                        *lh, ev.prev_hash
                    ));
                }
                *lh = ev.hash.clone();
                drop(lh); // BUG-20261126-109：guard 必须先释放——下方
                // write_anchor_locked 经 current_hash() 再取 last_hash，
                // parking_lot 不可重入，持 guard 调用 = 同线程永久死锁
                // （append_lock 被死锁线程持有 → 审计管线整体冻结）。
                self.event_count
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.total_events
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // 链尾推进点（恢复事件采纳）→ 外置锚同步（BUG-6）。
                self.write_anchor_locked();
            }
            TailHeal::Truncated { dropped } => {
                tracing::warn!(
                    target: "nemesis_security::integrity",
                    dropped,
                    segment = %storage_path.display(),
                    "[AuditChain] 撕裂尾自愈：截掉撕裂残迹字节（append-only 不变量下自身故障只可能在尾部）"
                );
            }
            TailHeal::Clean => {}
        }

        let timestamp = chrono::Local::now().to_rfc3339();
        let id = uuid::Uuid::new_v4().to_string();
        let prev_hash = self.last_hash.lock().clone();

        // #31（W1，2026-11-19）：实例身份 Some → hash v2（v1 字段 +
        // instance_id 进覆盖）；None → v1 字节不变（既有部署零扰动）。
        // #2（W2，2026-11-20）：安全档位 Some → hash v3（v2 字段 +
        // security_level 进覆盖）——审计事件盖「发生时的安全姿态」。
        // hash 计算走 compute_event_hash 单一真相源（append 与 verify
        // 同源——公式变更只改一处，防 append/verify 漂移）。
        let instance_id = self.instance_id.lock().clone();
        let security_level = self.security_level.lock().clone();
        let mut event = AuditEvent {
            id,
            timestamp,
            operation: operation.to_string(),
            tool_name: tool_name.to_string(),
            user: user.to_string(),
            source: source.to_string(),
            target: target.to_string(),
            decision: decision.to_string(),
            reason: reason.to_string(),
            hash: String::new(),
            prev_hash: prev_hash.clone(),
            sign,
            // v2 起（BUG-20261120-002，合并批口径）：全字段 u64 LE 长度
            // 前缀——旧公式裸拼接（"exec"+"x" 与 "execx"+"" 同哈希），盘上
            // 改字段切分可不破坏链验证地篡改事件语义；长度前缀使字段边界
            // 唯一。instance_id/security_level 同走前缀（v2/v3 尾部字段间
            // 同样无切分歧义）。见 compute_event_hash。
            hash_version: if security_level.is_some() {
                3
            } else if instance_id.is_some() {
                2
            } else {
                1
            },
            instance_id,
            security_level,
        };
        // 公式单一真相源（BUG-20261102-305 双拼漂移的结构性根治；合并批
        // 版本闸同收进 compute_event_hash 单点——双闸漂移会重演 305/31
        // 假阳性事故）：哈希只在 compute_event_hash 一处计算，append 内
        // 不再手拼字段序。
        let hash = Self::compute_event_hash(&event);
        event.hash = hash.clone();

        // 盘先行（横扫角度 A）：磁盘是审计链的权威定义——只有
        // 行真正落盘才推进内存链状态（last_hash/计数器）并返回 Ok。旧的
        // 「先推进内存、落盘 let _ = 吞错、恒返回 Ok」在磁盘写失败时内存与
        // 盘脱节：verify 按盘上行链式校验从此必 FAIL，事发时刻零可见。
        let json = serde_json::to_string(&event)
            .map_err(|e| format!("audit event serialize failed: {e}"))?;
        // #59 静态加密：信封包在整行外侧（hash 公式零改动——哈希在
        // compute_event_hash 已对明文字段算完）。闸关/DEK 缺席 = 原样
        // 明文落盘（storage_enc 降级纪律）。
        let line = nemesis_utils::storage_enc::encrypt_line(STORAGE_ENC_COMPONENT, &json);
        // NotFound 自愈臂（vault create_retrying 同族环境灾害，2026-12-06
        // 本机四连复现定性）：装配期一次建好的 storage 父目录会被**外力**
        // 删掉（AV 扫描 / 临时区保留清理 / 并行测试会话清扫 .tmp*——vault
        // 侧 CI 实录 2026-11-06/09/11/25 四次，本机 security-only 套件
        // `integrity::tests` 连红复现，tempdir 金丝鸟窗口内被删实证外因）。
        // NotFound 族（os error 3 = 父目录消失 / os error 2 = 段文件被删）
        // → 重建父目录后重试**一次**：只失败臂触碰 fs（2026-11-26 摘热路径
        // create_dir_all 的零税前提保持），盘先行纪律不变（内存链尾只在
        // 真正落盘后推进）。重试仍失败 = 真实故障，照常上抛不吞。
        let persist_line = || -> std::io::Result<()> {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&storage_path)
                .and_then(|mut f| {
                    use std::io::Write;
                    writeln!(f, "{line}")
                })
        };
        let mut persisted = persist_line();
        if let Err(first) = persisted.as_ref()
            && first.kind() == std::io::ErrorKind::NotFound
        {
            // Windows 删除挂起幻影窗口（CLAUDE.md diff 自检速查既有条目）：
            // RemoveDirectory 已受理但名字尚在删挂起态时 CreateDirectory
            // 必败——单发重建+重试可能仍撞窗口（2026-12-06 套件实录一次
            // 穿透），vault create_retrying 同款 3 发退避。退避只在失败
            // 臂触碰 fs + 睡眠（append_lock 内，毫秒级，灾后恢复语义）。
            for _ in 0..3 {
                if let Some(parent) = storage_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                persisted = persist_line();
                match persisted.as_ref() {
                    Ok(()) => break,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        }
        if let Err(e) = persisted {
            tracing::error!(
                target: "nemesis_security::integrity",
                segment = %storage_path.display(),
                error = %e,
                "[AuditChain] 审计事件落盘失败：本事件未入链（内存链尾未推进，下个事件重用同一 prev_hash）"
            );
            return Err(format!("audit chain persist failed: {e}"));
        }

        *self.last_hash.lock() = hash;
        let count = self
            .event_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.total_events
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        // Check if rotation is needed
        if count >= self.config.max_events_per_segment {
            self.rotate_segment();
        }

        // 链尾推进点（新事件落盘）→ 外置锚同步（BUG-6）。锁内（与链尾
        // 一对一）；rotation 后调用 = 锚记录的 segment_count 是最新段号。
        self.write_anchor_locked();

        Ok(event)
    }

    /// append + 失败可观测（单点：漏斗 [`crate::pipeline`]/直连位点共用）。
    ///
    /// `append` 的 Err 契约是「事件未落盘，内存链尾不前进」——磁盘写失败
    /// 分支内部虽有 error!，但 tracing 日志轮转即失（本模块 degraded 登记
    /// 表文档明文「tracing 日志不算留痕」），且 closed/heal 失败分支无任何
    /// 日志。审计链是安全第 8 层台账，静默丢账 = 审计面开洞运维不可见。
    /// 失败路径在此统一：tracing warn + 降级登记表 `audit_chain` kind
    /// （gateway 水泵 → SSE system-alert + `/ready` 降级面，与 chat_log /
    /// turn_wal 同族基建）。成功路径零额外开销。
    /// 返回 `None` = 追加失败（已可观测）；`Some` = 已落盘事件。
    pub(crate) fn append_or_observe(
        &self,
        operation: &str,
        tool_name: &str,
        user: &str,
        source: &str,
        target: &str,
        decision: &str,
        reason: &str,
        sign: Option<String>,
    ) -> Option<AuditEvent> {
        match self.append_with_sign(
            operation, tool_name, user, source, target, decision, reason, sign,
        ) {
            Ok(ev) => Some(ev),
            Err(e) => {
                tracing::warn!(
                    target: "nemesis_security::integrity",
                    operation = %operation,
                    target = %target,
                    error = %e,
                    "[AuditChain] 审计事件未落盘（已降级登记 audit_chain）"
                );
                nemesis_utils::degraded::report(
                    "audit_chain",
                    format!("operation={operation} target={target}: {e}"),
                );
                None
            }
        }
    }

    /// [`Self::append_or_observe`] 的 bool 面——调用方丢弃事件本体、只
    /// 需「是否已落盘」语义的直连位点用（`let _ = chain.append(..)` 直吞
    /// 形态的替代写法，防回归：bool 无 must_use 丢弃告警，观测在链侧完成）。
    pub fn append_observed(
        &self,
        operation: &str,
        tool_name: &str,
        user: &str,
        source: &str,
        target: &str,
        decision: &str,
        reason: &str,
    ) -> bool {
        self.append_or_observe(
            operation, tool_name, user, source, target, decision, reason, None,
        )
        .is_some()
    }

    /// Get the current chain hash.
    pub fn current_hash(&self) -> String {
        self.last_hash.lock().clone()
    }

    /// Get event count for current segment.
    pub fn event_count(&self) -> u64 {
        self.event_count.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Get total event count across all segments.
    pub fn total_event_count(&self) -> u64 {
        self.total_events.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Get current segment number.
    pub fn segment_count(&self) -> u64 {
        self.segment_count.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Rotate to a new segment.
    fn rotate_segment(&self) {
        self.event_count
            .store(0, std::sync::atomic::Ordering::SeqCst);
        self.segment_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Get the path for the current segment file.
    fn get_current_segment_path(&self) -> PathBuf {
        let seg = self.segment_count.load(std::sync::atomic::Ordering::SeqCst);
        if seg == 1 {
            self.config.storage_path.clone()
        } else {
            let ext = self
                .config
                .storage_path
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            let stem = self
                .config
                .storage_path
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "audit_chain".to_string());
            self.config
                .storage_path
                .parent()
                .map(|p| p.join(format!("{}_seg{:04}{}", stem, seg, ext)))
                .unwrap_or_else(|| PathBuf::from(format!("{}_seg{:04}{}", stem, seg, ext)))
        }
    }

    /// 把当前链尾写进外置锚（BUG-6）。调用点都在链尾推进之后（append
    /// 两个推进点 + 回载对账重建基线），append_lock 内（串行——锚与链尾
    /// 一对一，乱序写会让锚记录到未来/过去的尾）。写失败只 warn 不回传
    /// Err：事件本体已落盘（盘先行在先），锚只是检测面，滞后由下个事件
    /// 重写自然修复；回载对账对「锚滞后」的诚实表述见 reconcile。
    fn write_anchor_locked(&self) {
        let Some(anchor_path) = self.anchor_path.lock().clone() else {
            return;
        };
        let anchor = ChainAnchor {
            head_hash: self.current_hash(),
            total_events: self.total_event_count(),
            segment_count: self.segment_count(),
            updated_at: chrono::Local::now().to_rfc3339(),
        };
        let json = match serde_json::to_string(&anchor) {
            Ok(j) => j,
            Err(e) => {
                tracing::warn!(
                    target: "nemesis_security::integrity",
                    error = %e,
                    "[AuditChain] 外置锚序列化失败（链本体已落盘，检测面滞后）: {e}"
                );
                return;
            }
        };
        if let Err(e) = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&anchor_path)
            .and_then(|mut f| {
                use std::io::Write;
                writeln!(f, "{json}")
            })
        {
            tracing::warn!(
                target: "nemesis_security::integrity",
                path = %anchor_path.display(),
                error = %e,
                "[AuditChain] 外置锚写入失败（链本体已落盘，检测面滞后；下个事件重写）: {e}"
            );
        }
    }

    /// 回载对账（BUG-6 检测面）：load_segments 尾部调用——盘上链尾 vs
    /// 外置锚记录，区分四种形态：
    /// - 无锚 + 空链：首启，落 genesis 锚（静默）；
    /// - 无锚 + 有链：首次启用（升级部署）或锚被删——按当前链尾重建
    ///   基线 + WARN 一次（升级路径经装配点迁移后首启落到此臂，非异常）；
    /// - 锚文件在场但解析失败：**撕裂锚**（半截写入）——原文换名另存
    ///   `.corrupt.<millis>`（证据不覆盖），WARN + 按当前链尾重建基线；
    /// - 有锚 + 盘上链尾 ≠ 锚头：**链被整链清除/截断/篡改**（或上会话
    ///   锚写入失败滞后）。锚文件**原样保留**（证据不覆盖），CRITICAL
    ///   告警 + error 日志；后续 append 会把锚重新对齐（自愈），但本
    ///   次启动的异常已留痕（告警 + 日志 + 锚保留的旧值）。
    ///
    /// 一致：静默。本方法只在 anchor_path 注入后生效（None = no-op）。
    fn reconcile_anchor(&self, restored_total: u64) {
        let Some(anchor_path) = self.anchor_path.lock().clone() else {
            return;
        };
        let raw = std::fs::read_to_string(&anchor_path).ok();
        let stored = raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<ChainAnchor>(s).ok());
        let disk_head = self.current_hash();
        match stored {
            None => {
                match raw {
                    // 文件在场但解析失败 = 半截写入（撕裂锚）——本身是
                    // 存储故障证据（复核 2026-11-26）：原文换名保留一份
                    // （证据不覆盖；保留失败则如实说明），再按当前链尾
                    // 重建基线。此前与「锚缺失」混为一谈，WARN 文案失真
                    // （撕裂不是首次启用也不是被删）。
                    Some(_) => {
                        let ms = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or(0);
                        let mut name = anchor_path
                            .file_name()
                            .map(|n| n.to_os_string())
                            .unwrap_or_default();
                        name.push(format!(".corrupt.{ms}"));
                        let backup = anchor_path.with_file_name(name);
                        let preserved = std::fs::rename(&anchor_path, &backup).is_ok();
                        tracing::warn!(
                            target: "nemesis_security::integrity",
                            path = %anchor_path.display(),
                            total = restored_total,
                            head = %disk_head,
                            "[AuditChain] 外置锚文件损坏（疑似半截写入）：原文{}，按当前链尾重建基线",
                            if preserved {
                                format!("已另存 {}", backup.display())
                            } else {
                                "保留失败（已随重建覆盖）".to_string()
                            }
                        );
                        self.write_anchor_locked();
                    }
                    // 无锚 + 空链：首启，落 genesis 锚（静默）。
                    None if restored_total == 0 => {
                        self.write_anchor_locked();
                    }
                    // 无锚 + 有链：首次启用（升级部署）或锚被删。
                    None => {
                        tracing::warn!(
                            target: "nemesis_security::integrity",
                            path = %anchor_path.display(),
                            total = restored_total,
                            head = %disk_head,
                            "[AuditChain] 外置锚缺失（首次启用或锚文件被删）：已按当前链尾重建基线"
                        );
                        self.write_anchor_locked();
                    }
                }
            }
            Some(anchor) => {
                if restored_total == 0 && anchor.total_events > 0 {
                    let head_short = short_hash(&anchor.head_hash, 16);
                    let msg = format!(
                        "审计链目录为空，但外置锚记录链尾 {head_short}…（共 {} 事件）——审计链可能被整链清除/破坏（锚文件原样保留于 {}）",
                        anchor.total_events,
                        anchor_path.display()
                    );
                    tracing::error!(
                        target: "nemesis_security::integrity",
                        path = %anchor_path.display(),
                        anchor_head = %anchor.head_hash,
                        anchor_total = anchor.total_events,
                        "[AuditChain] {msg}"
                    );
                    crate::alert::emit(
                        crate::alert::AlertKind::ChainVerifyFailed,
                        crate::alert::AlertLevel::Critical,
                        "",
                        "audit_chain",
                        msg,
                    );
                } else if anchor.head_hash != disk_head {
                    let msg = format!(
                        "外置锚记录链尾 {}…（{} 事件）与盘上链尾 {}…（{} 事件）不一致——链可能被截断/篡改，或上会话锚写入失败滞后",
                        short_hash(&anchor.head_hash, 16),
                        anchor.total_events,
                        short_hash(&disk_head, 16),
                        restored_total
                    );
                    tracing::warn!(
                        target: "nemesis_security::integrity",
                        path = %anchor_path.display(),
                        anchor_head = %anchor.head_hash,
                        anchor_total = anchor.total_events,
                        disk_head = %disk_head,
                        disk_total = restored_total,
                        "[AuditChain] {msg}"
                    );
                    crate::alert::emit(
                        crate::alert::AlertKind::ChainVerifyFailed,
                        crate::alert::AlertLevel::Critical,
                        "",
                        "audit_chain",
                        msg,
                    );
                }
            }
        }
    }

    /// Canonical per-event hash computation（统一定义：append 与 verify
    /// 及 Dashboard 诊断同源）。按事件自带 `hash_version` 选公式：
    /// - 0 = legacy（prev/timestamp/operation/tool/user/target/decision
    ///   七字段裸拼接——存量链）；
    /// - 1 = v1（追加 source + reason——审计叙述与来源进防篡改覆盖）；
    /// - 2 = v2（BUG-20261120-002）：全字段 u64 LE **长度前缀**——旧公式
    ///   裸拼接存在字段边界歧义（`operation="exec"+tool_name="x"` 与
    ///   `operation="execx"+tool_name=""` 产生同一字节流同一哈希），持有
    ///   盘上写权限的攻击者可把内容在字段间重切分而哈希不变、链验证照过
    ///   （事件语义被篡改却检不出）。长度前缀使字段边界唯一，歧义消除。
    ///   v2 追加 instance_id（#31 单机实例身份进防篡改覆盖），v3 再追加
    ///   security_level（#2 W2 审计携带级别）——两者同走长度前缀（尾部
    ///   字段间同样无切分歧义）。id/sign 不进哈希（覆盖面与 v1 等同，
    ///   只加强度不加字段）。
    /// - 未知版本：返回空串（fail-closed 单点）——空串与任何存 hash 不等
    ///   → verify_chain / 消费方诊断自然报 mismatch（版本守卫不再散布在
    ///   各消费方重复实现，BUG-20261120-002）。上限见
    ///   [`MAX_SUPPORTED_HASH_VERSION`]。
    pub fn compute_event_hash(event: &AuditEvent) -> String {
        if event.hash_version > MAX_SUPPORTED_HASH_VERSION {
            return String::new();
        }
        let prefixed = event.hash_version >= 2;
        let mut hasher = Sha256::new();
        let feed = |h: &mut Sha256, s: &str| {
            if prefixed {
                h.update((s.len() as u64).to_le_bytes());
            }
            h.update(s.as_bytes());
        };
        feed(&mut hasher, &event.prev_hash);
        feed(&mut hasher, &event.timestamp);
        feed(&mut hasher, &event.operation);
        feed(&mut hasher, &event.tool_name);
        feed(&mut hasher, &event.user);
        feed(&mut hasher, &event.target);
        feed(&mut hasher, &event.decision);
        if event.hash_version >= 1 {
            feed(&mut hasher, &event.source);
            feed(&mut hasher, &event.reason);
        }
        if event.hash_version >= 2 {
            // instance_id/security_level 同走长度前缀（feed 闭包）——裸字节
            // 尾部会让 v3 的两字段间保留切分歧义（instance_id="a"+level="bc"
            // 与 "ab"+"c" 同哈希），与本公式消除歧义的立意矛盾。
            feed(&mut hasher, event.instance_id.as_deref().unwrap_or(""));
        }
        if event.hash_version >= 3 {
            feed(&mut hasher, event.security_level.as_deref().unwrap_or(""));
        }
        format!("{:x}", hasher.finalize())
    }

    /// Verify chain integrity from a list of events.
    pub fn verify_chain(events: &[AuditEvent]) -> bool {
        for (i, event) in events.iter().enumerate() {
            if i > 0 && event.prev_hash != events[i - 1].hash {
                return false;
            }
            // 未知 hash_version：compute_event_hash 返回空串（fail-closed
            // 单点）→ 下方 computed != event.hash 必 false；显式分支保留
            // 以 fast-path 亮明语义（宁可报断链也不静默按旧公式放行新版
            // 本事件）。上限 = [`MAX_SUPPORTED_HASH_VERSION`]（3 = v3
            // security_level，#2 W2 审计携带级别）。
            if event.hash_version > MAX_SUPPORTED_HASH_VERSION {
                return false;
            }
            let computed = Self::compute_event_hash(event);
            if computed != event.hash {
                return false;
            }
        }
        true
    }

    /// Export the entire chain to a JSON file.
    ///
    /// BUG-20261224-001：主链/段读取失败与段枚举失败 = `Err` 放弃导出。
    /// 链是哈希链接的前缀闭合结构：丢尾段的残链与丢头的段集都**自证绿**
    /// （首事件免 prev 检查），残缺导出物会在外部验证面前谎报完整——
    /// 宁可不出导出，不出缺段且自证绿的假完整导出。段内坏行跳过维持
    /// R2501 判词（中段缺口 = 断链可被 verify 检出，另一通路可检测）。
    pub fn export_chain(&self, output_path: &Path) -> Result<(), String> {
        let mut all_events: Vec<AuditEvent> = Vec::new();

        // 主链 + 轮转段全集（单一真相源 = [`Self::collect_segment_files`]，
        // 枚举失败 = Err 放弃）。
        let files = self
            .collect_segment_files()
            .map_err(|e| format!("审计链段枚举失败：{e}——导出放弃（BUG-20261224-001）"))?;
        for path in &files {
            let content = std::fs::read_to_string(path)
                .map_err(|e| format!("审计链读取失败（{}）：{e}——导出放弃", path.display()))?;
            // #59 静态加密：解密后再解析（导出物是明文 JSON——外部可
            // 验证形态，导出即脱密是导出语义的一部分）。
            let content = nemesis_utils::storage_enc::decrypt_content(&content);
            for line in content.lines() {
                if let Ok(event) = serde_json::from_str::<AuditEvent>(line) {
                    all_events.push(event);
                }
            }
        }

        let json = serde_json::to_string_pretty(&all_events).map_err(|e| e.to_string())?;
        // 缺头闸：完整链首事件 prev 恒为创世零值；非零 = 集合缺头（主链
        // 段缺失/被删）——缺头链 verify 恒绿，会谎报完整，拒绝导出。
        if let Some(first) = all_events.first()
            && first.prev_hash != Self::GENESIS_PREV_HASH
        {
            return Err(format!(
                "导出物缺头（首事件 prev_hash={}… 非创世零值——主链段缺失或被删）——拒绝产出自证绿的残链导出（BUG-20261224-001）",
                short_hash(&first.prev_hash, 12)
            ));
        }
        std::fs::write(output_path, json).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 从导出 JSON 恢复链——**仅允许导入到空链**（恢复语义；BUG-20261226-048）。
    ///
    /// 旧 doc 称「replaces current chain」但实现是 append + fetch_add：
    /// 非空链上导入会把创世头链粘接到现存链尾（接缝 prev 断裂、计数
    /// 膨胀、同集合重试重复翻倍——创世闸对重试导入不设防）。现守卫
    /// 锚盘上真相（`scan_disk_segments`）：目标链非空 = Err 拒绝；扫描
    /// 失败 = Err（未知链态宁拒不误采）。
    pub fn load_chain(&self, input_path: &Path) -> Result<u64, String> {
        let content = std::fs::read_to_string(input_path).map_err(|e| e.to_string())?;
        let events: Vec<AuditEvent> = serde_json::from_str(&content).map_err(|e| e.to_string())?;

        // 缺头闸（同 export_chain）：导入集首事件 prev 非创世零值 = 集合
        // 缺头——verify_chain 对缺头链恒绿（首事件免 prev 检查），必须在
        // 链校验前显式拒绝（BUG-20261224-001）。
        if let Some(first) = events.first()
            && first.prev_hash != Self::GENESIS_PREV_HASH
        {
            return Err(
                "导入集缺头（首事件 prev_hash 非创世零值——主链段缺失或被删）——拒绝导入自证绿的残链（BUG-20261224-001）"
                    .to_string(),
            );
        }

        if !Self::verify_chain(&events) {
            return Err("chain verification failed".to_string());
        }

        // 非空链拒绝导入（BUG-20261226-048）：锚盘上真相而非内存计数——
        // 裸实例（内存 total=0）指向已有盘链时同样要拦。
        let files = self.collect_segment_files().map_err(|e| {
            format!("审计链段枚举失败：{e}——导入目标链态未知，拒绝导入（BUG-20261226-048）")
        })?;
        let disk = self
            .scan_disk_segments(&files)
            .map_err(|e| format!("{e}——导入目标链态未知，拒绝导入（BUG-20261226-048）"))?;
        if disk.total > 0 {
            return Err(format!(
                "导入目标链非空（盘上已有 {} 事件）——导入仅支持恢复到空链（追加会把创世头链粘接到现存链尾）；请先清链或改用空工作区（BUG-20261226-048）",
                disk.total
            ));
        }

        // Update last hash
        if let Some(last) = events.last() {
            *self.last_hash.lock() = last.hash.clone();
        }

        // 恢复语义：计数/链尾/段游标置为导入集状态（不再 fetch_add 累加
        // ——累加与「仅空链可导入」矛盾，且外部清盘残留的内存计数会
        // 膨胀；BUG-20261226-048）。导入集回写主文件（段 1 时代路径）。
        let count = events.len() as u64;
        self.total_events
            .store(count, std::sync::atomic::Ordering::SeqCst);
        self.segment_count
            .store(1, std::sync::atomic::Ordering::SeqCst);
        self.event_count
            .store(count, std::sync::atomic::Ordering::SeqCst);

        // Write events to storage
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.config.storage_path)
            .map_err(|e| e.to_string())?;
        use std::io::Write;
        for event in &events {
            let json = serde_json::to_string(event).map_err(|e| e.to_string())?;
            // #59 静态加密：回写进在链存储走同款信封（与 append 单点
            // 同源——导出文件本身仍是明文 JSON，导入侧 serde 直读不变）。
            let line = nemesis_utils::storage_enc::encrypt_line(STORAGE_ENC_COMPONENT, &json);
            writeln!(f, "{line}").map_err(|e| e.to_string())?;
        }

        Ok(count)
    }

    /// Load existing segments from disk on startup.
    ///
    /// Reads the main segment file and all rotated segment files,
    /// updates the last hash and counters.
    pub fn load_segments(&self) -> Result<u64, String> {
        // 跨进程文件锁（BUG-20261206-081）：回载读到的链尾/段游标须是另一
        // 进程未在写的稳定视图；回载窗口期的外部推进由 append 侧锁内对齐
        // 兜底（align_memory_with_disk_locked）。
        with_chain_file_lock(&self.config.storage_path, |_| {
            // BUG-20261224-001：枚举/段读失败 = Err 上抛（回载放弃）——
            // 截断清单/空段误计会让内存链尾/计数静默落到假状态。生产装配
            // 点（pipeline.rs SecurityPlugin::new）失败 warn 继续降级，
            // 首次 append 的对齐扫描会重扫采纳盘上真值。
            let files = self
                .collect_segment_files()
                .map_err(|e| format!("审计链段枚举失败：{e}——回载放弃（BUG-20261224-001）"))?;
            for path in &files {
                // 撕裂尾防护（BUG-20261114-005）：断电/崩溃可撕裂任意历史段
                // （写 syscall 完成不保证落盘完成）——解析前先自愈每段尾部，
                // 恢复的事件随下方解析循环自然入账。
                if let Err(e) = heal_segment_tail(path) {
                    tracing::warn!(
                        target: "nemesis_security::integrity",
                        segment = %path.display(),
                        error = %e,
                        "[AuditChain] 段撕裂尾自愈失败（按原样解析）: {e}"
                    );
                }
            }

            // 段游标恢复（BUG-20261120-001）：发生过段轮转的链重启后，若
            // segment_count 不回载，append 会回写主文件（seg1 时代路径）——
            // 新事件物理位置落在链中段文件的**前面**，盘上物理序与链序永久
            // 错位，verify 从此恒红且无自愈路径。回载语义：当前段 = 已见的
            // 最高段号文件（rotate 后新段立即在写），event_count = 该段行数
            //（不回载则轮转计数每次重启清零，主文件/当前段可能无限增长）。
            // 主文件 = 段 1。只有主文件（未轮转）→ seg=1、count=主文件行数
            //（顺带修「重启后轮转永不触发」变体）。扫描语义单一真相源
            // [`Self::scan_disk_segments`]（与 append 侧跨进程对齐共用）。
            let state = self.scan_disk_segments(&files)?;

            if state.total > 0 {
                *self.last_hash.lock() = state.last_hash;
                self.total_events
                    .store(state.total, std::sync::atomic::Ordering::SeqCst);
                self.segment_count
                    .store(state.max_seg.max(1), std::sync::atomic::Ordering::SeqCst);
                self.event_count
                    .store(state.last_seg_lines, std::sync::atomic::Ordering::SeqCst);
            }

            // 外置锚对账（BUG-6 检测面）：空链 + 有账锚 = 整链被清可检测；
            // 链尾 ≠ 锚头 = 截断/篡改或锚滞后可检测。见 reconcile_anchor。
            self.reconcile_anchor(state.total);

            Ok(state.total)
        })
    }

    /// Get a specific event by index from the chain file.
    ///
    /// Index is 0-based. Returns `Ok(None)` if index is out of range.
    /// BUG-20261224-001：枚举/段读失败 = `Err`（不混同 None——段不可读
    /// 时按索引序数会错位到别的事件，None 会把「在链」谎报成「不存在」）。
    pub fn get_event(&self, index: usize) -> Result<Option<AuditEvent>, String> {
        let mut count: usize = 0;
        let files = self
            .collect_segment_files()
            .map_err(|e| format!("审计链段枚举失败：{e}（BUG-20261224-001）"))?;

        for path in files {
            let content = std::fs::read_to_string(&path)
                .map_err(|e| format!("审计链段读取失败（{}）：{e}", path.display()))?;
            // #59 静态加密：同 load_segments——解密后再解析。
            let content = nemesis_utils::storage_enc::decrypt_content(&content);
            for line in content.lines() {
                if let Ok(event) = serde_json::from_str::<AuditEvent>(line) {
                    if count == index {
                        return Ok(Some(event));
                    }
                    count += 1;
                }
            }
        }
        Ok(None)
    }

    /// Verify a range of events in the chain.
    ///
    /// Checks hash continuity between events[from] to events[to].
    pub fn verify_range(&self, from: usize, to: usize) -> Result<bool, String> {
        let events = self.read_events_range(from, to + 1)?;
        if events.len() < 2 {
            return Ok(true);
        }
        Ok(Self::verify_chain(&events))
    }

    /// Get the number of total stored events (alias for total_event_count).
    pub fn size(&self) -> u64 {
        self.total_event_count()
    }

    /// Close the chain, flushing pending writes and preventing further appends.
    ///
    /// Equivalent to Go's `AuditChain.Close()`. After calling this method,
    /// subsequent `append()` calls will return an error (or be silently ignored
    /// depending on the chain's error handling mode).
    pub fn close(&self) -> Result<(), String> {
        let was_closed = self.closed.swap(true, std::sync::atomic::Ordering::SeqCst);
        if was_closed {
            return Ok(());
        }
        tracing::info!(
            total_events = self.total_event_count(),
            "[Security] Audit chain closed"
        );
        Ok(())
    }

    /// Check if the chain has been closed.
    pub fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }

    // ---- Private helpers ----

    /// Collect all segment files in order.
    ///
    /// BUG-20261224-001：枚举诚实化——父目录打开失败（非 NotFound）/
    /// 条目中途 Err = `Err` 上抛，不返回截断清单。截断清单丢整段文件：
    /// 丢尾段 = 前缀链 verify 恒绿（假绿），丢中段 = 计数/游标错位、
    /// 当前段不可读时慢路径会误采陈旧链尾续链。
    fn collect_segment_files(&self) -> std::io::Result<Vec<PathBuf>> {
        let mut files: Vec<PathBuf> = Vec::new();
        if self.config.storage_path.exists() {
            files.push(self.config.storage_path.clone());
        }
        let parent = self.config.storage_path.parent().unwrap_or(Path::new("."));
        let stem = self
            .config
            .storage_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "audit_chain".to_string());

        let entries = match std::fs::read_dir(parent) {
            Ok(e) => e,
            // 段目录不存在 = 合法无段（全新链）。
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(files),
            Err(e) => return Err(e),
        };
        files.extend(segment_files_in(entries, &stem)?);
        Ok(files)
    }

    /// Read a range of events from disk.
    ///
    /// BUG-20261224-001：枚举/段读失败 = `Err` 上抛——范围读取静默缺段
    /// 会把 verify 变成对错误事件子集的裁决。
    fn read_events_range(&self, from: usize, to: usize) -> Result<Vec<AuditEvent>, String> {
        let files = self
            .collect_segment_files()
            .map_err(|e| format!("审计链段枚举失败：{e}（BUG-20261224-001）"))?;
        let mut events = Vec::new();

        for path in files {
            if events.len() >= to {
                break;
            }
            let content = std::fs::read_to_string(&path)
                .map_err(|e| format!("审计链段读取失败（{}）：{e}", path.display()))?;
            // #59 静态加密：同 load_segments——解密后再解析。
            let content = nemesis_utils::storage_enc::decrypt_content(&content);
            for line in content.lines() {
                if let Ok(event) = serde_json::from_str::<AuditEvent>(line) {
                    events.push(event);
                    if events.len() >= to {
                        break;
                    }
                }
            }
        }

        if from >= events.len() {
            return Ok(Vec::new());
        }
        Ok(events[from..to.min(events.len())].to_vec())
    }

    /// 段文件 → 段号：主文件 = 1，`{stem}_segNNNN` = NNNN，其余 = 0。
    /// [`Self::scan_disk_segments`] 与 [`Self::align_memory_with_disk_locked`]
    /// 共用的判别单点（与 [`AuditChain::get_current_segment_path`] 构造对称）。
    fn segment_no_of(&self, path: &Path, stem: &str) -> u64 {
        if path == self.config.storage_path {
            1
        } else {
            path.file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| segment_no_from_name(n, stem))
                .unwrap_or(0)
        }
    }

    /// 扫描盘上全部段文件（不 heal——调用方按场景决定 heal 时机），返回
    /// 链状态投影：total/last_hash/max_seg/last_seg_lines。单一真相源：
    /// [`Self::load_segments`]（启动回载）与
    /// [`Self::align_memory_with_disk_locked`]（跨进程对齐）共用——两处
    /// 各自手写扫描循环会漂移（BUG-20261102-305 同族教训）。
    ///
    /// BUG-20261224-001：段文件读取失败 = `Err` 上抛（不按 0 行计入）。
    /// 吞掉会把「读不出」计成「空段」：当前段不可读时 last_hash 落在前
    /// 一段尾（陈旧链尾），对齐侧误采续链 / load 侧静默短链。
    fn scan_disk_segments(&self, files: &[PathBuf]) -> Result<DiskChainState, String> {
        let mut total: u64 = 0;
        let mut last_hash = Self::GENESIS_PREV_HASH.to_string();
        let mut max_seg: u64 = 0;
        let mut last_seg_lines: u64 = 0;
        let stem = self
            .config
            .storage_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "audit_chain".to_string());

        for path in files {
            let seg_no = self.segment_no_of(path, &stem);
            let content = std::fs::read_to_string(path).map_err(|e| {
                format!(
                    "审计链段读取失败（{}）：{e}——链状态扫描不可信（BUG-20261224-001）",
                    path.display()
                )
            })?;
            // #59 静态加密：信封行先解密再解析（明文行零拷贝放行，
            // 新旧行平滑共存）。DEK 不可用时信封行原样放行 → 解析
            // 失败跳行 → 计数失配/verify 红（诚实可见，不假绿）。
            // 本函数是扫描语义单一真相源（load 与 append 侧对齐共用），
            // 解密在此单点覆盖两条消费路径。
            let content = nemesis_utils::storage_enc::decrypt_content(&content);
            let mut lines_this_seg: u64 = 0;
            for line in content.lines() {
                if let Ok(event) = serde_json::from_str::<AuditEvent>(line) {
                    total += 1;
                    lines_this_seg += 1;
                    last_hash = event.hash.clone();
                }
            }
            if seg_no >= max_seg && seg_no >= 1 {
                if seg_no > max_seg {
                    max_seg = seg_no;
                    last_seg_lines = lines_this_seg;
                } else {
                    last_seg_lines += lines_this_seg;
                }
            }
        }

        Ok(DiskChainState {
            total,
            last_hash,
            max_seg,
            last_seg_lines,
        })
    }

    /// 跨进程对齐：锁内把内存链状态对齐到盘上真实状态（BUG-20261206-081）。
    ///
    /// 调用约定：必须在跨进程文件锁内调用（append_lock 只串行本进程——
    /// 另一进程可能在我们的上次 append 之后推进过链：追加到当前段 / 轮转
    /// 出新段 / 整链清空）。不对齐就以内存尾作 prev 落盘 ⇒ 新行 prev ≠
    /// 盘上前一行，verify 恒红且无自愈路径（交错是中间损坏，heal 只管尾）。
    ///
    /// - 快路径（热路径常态）：盘上最高段 == 内存段 且 段尾 hash == 内存尾
    ///   → 已对齐（read_dir + 一次 8KB 尾读 + heal 尾字节检查）；
    /// - 分歧（外部推进）：heal 后全量扫描，采纳盘上链尾/段游标/计数器 +
    ///   warn——「另一进程推进链尾」是合法并存形态（CLI+gateway 有意并存），
    ///   采纳续链而非拒绝。内存段游标领先盘上一位（本进程刚轮转、盘上新段
    ///   文件尚未落盘）也走此臂——游标采纳回盘上真值，与 load_segments
    ///   语义一致（空段号从未物化，无害）；
    /// - fail-closed：盘上事件数落后于内存（整链被清 / 段被截）→ Err 拒绝
    ///   追加——append-only 台账对「盘比内存少」没有安全的续链方向（把
    ///   内存尾写到短链上 = 悬挂 prev），由 append_or_observe 降级登记
    ///   可观测。
    fn align_memory_with_disk_locked(&self, dir_healed: bool) -> Result<(), String> {
        let mem_total = self.total_event_count();
        let mem_seg = self.segment_count().max(1);
        let mem_count = self.event_count();
        let mem_tail = self.current_hash();
        // BUG-20261224-001：枚举失败 = 拒绝续链（诚实诊断）——枚举不可信
        // 时无法核实盘上链状态，静默用残缺 files 清单对比会把「读不了目录」
        // 误诊成「整链被清」触发 fail-closed。
        let files = self.collect_segment_files().map_err(|e| {
            format!("段枚举失败：{e}——无法核实盘上链状态，拒绝续链（宁拒不误采，BUG-20261224-001）")
        })?;

        if files.is_empty() {
            if mem_total == 0 {
                return Ok(()); // 全新链（首启或他进程尚未落盘），无事可做。
            }
            if dir_healed {
                // 目录曾被外力删除并已由锁自愈重建（2026-12-06 双线收敛
                // 语义）：整链随目录一起消失 = 环境灾害（AV 扫描/临时区
                // 清理）——自愈续链放行：内存链尾保留（新事件 prev 指向
                // 被销毁事件的 hash，盘上断链缺口 = 防篡改证据，全量校验
                // 必显形），审计记录不因灾后人未到而中断。链文件被单独
                // 删除（目录完好）不走此臂 = 篡改嫌疑 fail-closed 拒追加
                // （原 081 语义）。
                return Ok(());
            }
            return Err(format!(
                "audit chain files missing on disk while memory holds {mem_total} events — chain likely cleared externally; refusing to append (fail-closed)"
            ));
        }

        let stem = self
            .config
            .storage_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "audit_chain".to_string());
        let max_seg = files
            .iter()
            .map(|p| self.segment_no_of(p, &stem))
            .max()
            .unwrap_or(0);

        if max_seg == mem_seg {
            // 快路径：当前段尾 == 内存尾 → 已对齐，不做全量扫描。
            let cur = self.get_current_segment_path();
            if let Err(e) = heal_segment_tail(&cur) {
                tracing::warn!(
                    target: "nemesis_security::integrity",
                    segment = %cur.display(),
                    error = %e,
                    "[AuditChain] 对齐阶段撕裂尾自愈失败（交由分歧慢路径兜底）: {e}"
                );
            }
            if read_last_event_hash(&cur).as_deref() == Some(mem_tail.as_str()) {
                return Ok(());
            }
        }

        // 轮转边界（本进程或已采纳游标的对齐刚轮转、新段文件尚未物化）：
        // 盘上最高段 = 内存段 - 1 且当前段计数 0 = 没人往新段写过——游标
        // 正确，本 append 创建新段文件。不识别会把游标「回滚」到旧段（本
        // 进程自己的轮转被对齐撤销，新事件回写满段，rotate 永不物化——
        // test_rotation_restart_resumes_current_segment 首轮就红）。
        if mem_seg == max_seg + 1 && mem_count == 0 {
            return Ok(());
        }

        // 分歧（外部追加到当前段 / 外部轮转 / 游标领先盘上）：heal 全部段后
        // 全量扫描采纳（计数可信）。扫描语义与 load_segments 同源
        // （scan_disk_segments）。段读失败 = Err 拒绝（误采陈旧链尾续链
        // = 把断链写上盘，BUG-20261224-001）。
        for path in &files {
            if let Err(e) = heal_segment_tail(path) {
                tracing::warn!(
                    target: "nemesis_security::integrity",
                    segment = %path.display(),
                    error = %e,
                    "[AuditChain] 对齐阶段段撕裂尾自愈失败（按原样解析）: {e}"
                );
            }
        }
        let state = self.scan_disk_segments(&files)?;
        if state.total < mem_total {
            return Err(format!(
                "disk events ({}) behind memory ({mem_total}) — chain truncated/cleared externally; refusing to append (fail-closed)",
                state.total
            ));
        }
        if state.total == mem_total
            && state.last_hash == mem_tail
            && state.max_seg.max(1) == mem_seg
        {
            // 状态实际一致（快路径 heal/read 瞬时失败落慢路径）：无事可做，
            // 不发「外部推进」告警（误导）。
            return Ok(());
        }
        tracing::warn!(
            target: "nemesis_security::integrity",
            mem_tail = %mem_tail,
            disk_tail = %state.last_hash,
            mem_seg,
            disk_seg = state.max_seg.max(1),
            mem_total,
            disk_total = state.total,
            "[AuditChain] 跨进程对齐：另一进程已推进审计链——采纳盘上链尾/段游标/计数续链（CLI+gateway 并存为有意支持的部署形态）"
        );
        *self.last_hash.lock() = state.last_hash;
        self.total_events
            .store(state.total, std::sync::atomic::Ordering::SeqCst);
        self.segment_count
            .store(state.max_seg.max(1), std::sync::atomic::Ordering::SeqCst);
        self.event_count
            .store(state.last_seg_lines, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// 段号解析（BUG-20261120-001 段游标回载的支撑 helper）
// ---------------------------------------------------------------------------

/// `_seg` 族段路径收集（条目流注入核；`stem` = 主链词干，返回按字典序
/// 排序）。逐条目 Err = `Err` 上抛——std ReadDir 无确定性中途失败触发
/// 形态，故障注入单测覆盖（BUG-20261224-001）。
fn segment_files_in(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
    stem: &str,
) -> std::io::Result<Vec<PathBuf>> {
    let mut seg_files: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| {
            std::io::Error::other(format!(
                "审计链段枚举中断：{e}——清单不可信（BUG-20261224-001）"
            ))
        })?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(stem) && name.contains("_seg") {
            seg_files.push(entry.path());
        }
    }
    seg_files.sort();
    Ok(seg_files)
}

/// 诊断展示用哈希截断，按**字符**安全截断（BUG-20261225-006）。链文件/
/// 锚文件是可篡改面（审计链威胁模型），哈希字段内容不受信任且无格式
/// 校验——字节切片 `[..n]` 在多字节 UTF-8 中段会 panic（char boundary），
/// 诚实拒绝路径自身崩溃。调用点：导出缺头闸（prev_hash）、锚对账两臂
/// （anchor.head_hash / disk_head）。
fn short_hash(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// 从段文件名解析段号：`{stem}_seg{NNNN}{ext}` → NNNN
/// （`audit_chain_seg0002.jsonl` → 2）。与
/// [`AuditChain::get_current_segment_path`] 的构造对称（前导数字取尽，
/// 后缀 ext 剥离）。None = 非段名形态。
fn segment_no_from_name(name: &str, stem: &str) -> Option<u64> {
    let rest = name.strip_prefix(stem)?.strip_prefix("_seg")?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    digits.parse::<u64>().ok()
}

// ---------------------------------------------------------------------------
// 跨进程 append 互斥（BUG-20261206-081）：文件锁 + 锁内盘上状态对齐
// ---------------------------------------------------------------------------

/// 盘上链状态投影（[`AuditChain::scan_disk_segments`] 返回值）。
#[derive(Debug, Clone)]
struct DiskChainState {
    /// 全部段可解析事件总数。
    total: u64,
    /// 最后一个可解析事件的 hash（空链 = genesis 全零）。
    last_hash: String,
    /// 已见最高段号（主文件 = 1；0 = 无段文件）。
    max_seg: u64,
    /// 最高段文件内的可解析行数（轮转计数回载值）。
    last_seg_lines: u64,
}

/// 跨进程互斥锁文件路径：与链主文件同目录 `{stem}.lock`。命名不含 `_seg`
/// ⇒ 与段文件过滤（`contains("_seg")`）天然不相干，不会被回载/导出误收。
fn chain_lock_path(storage_path: &Path) -> PathBuf {
    let stem = storage_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "audit_chain".to_string());
    storage_path
        .parent()
        .map(|p| p.join(format!("{stem}.lock")))
        .unwrap_or_else(|| PathBuf::from(format!("{stem}.lock")))
}

/// 在跨进程文件锁内执行 `f`（BUG-20261206-081）。fd-lock 阻塞式排他写锁：
/// Windows = `LockFileEx` 按句柄互斥、Unix = `flock` 按 open-file-description
/// 互斥——同进程不同句柄（测试双实例）与跨进程（gateway + headless run）
/// 均真实互斥；进程崩溃 OS 回收句柄自动释放，无陈锁。锁文件按次打开
/// （append 热路径一次 open + 一次 LockFileEx，无长持句柄）。
fn with_chain_file_lock<T>(
    storage_path: &Path,
    f: impl FnOnce(bool) -> Result<T, String>,
) -> Result<T, String> {
    use fd_lock::RwLock;
    let lock_path = chain_lock_path(storage_path);
    // NotFound 自愈（2026-12-06 双线收敛）：外力删除**整个链目录**（AV 扫描/
    // 临时区清理，vault 四实录同款现场）时锁 open 先于 persist 失败——自愈
    // 必须覆盖锁获取，否则 append_body 内的重建臂不可达。命中 NotFound 重建
    // 父目录后重试（三发退避，Windows 删除挂起幻影窗口，与 persist 臂同
    // 款），并把「目录曾被重建」旗标传给调用方：append 侧对齐闸据此分路
    // （旗标 = 自愈续链放行；无旗标 = 081 fail-closed 原语义——链文件被
    // 单独删除而目录完好视同篡改嫌疑，拒追加让异常显形）。两条路盘上证据
    // 都保留：自愈子链 prev 指向被销毁事件的 hash，全量校验必见缺口。
    // NotADirectory/权限等不可自愈形态诚实 Err
    // （test_append_persist_failure_does_not_advance_chain 的文件占位注入
    // 依赖该区分）。
    let open_lock = || {
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
    };
    let mut file = open_lock();
    let mut dir_healed = false;
    if let Err(first) = file.as_ref()
        && first.kind() == std::io::ErrorKind::NotFound
    {
        for _ in 0..3 {
            if let Some(parent) = lock_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            file = open_lock();
            match file.as_ref() {
                Ok(_) => {
                    dir_healed = true;
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    }
    let file = file.map_err(|e| format!("audit chain lock open failed ({lock_path:?}): {e}"))?;
    let mut lock = RwLock::new(file);
    // guard 借用 lock 本体——两者必须同 scope 存活（workspace_lease 同纪律），
    // guard Drop = 锁释放。
    let _guard = lock
        .write()
        .map_err(|e| format!("audit chain lock acquire failed ({lock_path:?}): {e}"))?;
    f(dir_healed)
}

/// 读段文件最后一行完整事件的 hash（BUG-20261206-081 对齐快路径）。
/// None = 文件不存在 / 为空 / 尾行不可解析（撕裂——调用方先 heal）。
/// O(8KB) 尾部扫描（非 O(文件)——append 热路径）；尾行超 8KB（超长
/// target 字段）时截到行中解析失败 → None → 调用方落全量扫描慢路径，
/// 结果仍正确。#59 静态加密：信封行先解密再解析（BUG-20261227-051）——
/// 此前漏解密，加密档本函数恒 None，对齐快路径恒 miss，每次 append 退化
/// 全量扫描慢路径（审计热路径 O(链) IO）；明文行 decrypt_line 零拷贝
/// 放行，与 heal/scan/load 读面同一纪律。
fn read_last_event_hash(path: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let size = std::fs::metadata(path).ok()?.len();
    if size == 0 {
        return None;
    }
    let mut f = std::fs::File::open(path).ok()?;
    const CHUNK: u64 = 8192;
    let start = size.saturating_sub(CHUNK);
    f.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = vec![0u8; (size - start) as usize];
    f.read_exact(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    let line = text.lines().last()?;
    let event = serde_json::from_str::<AuditEvent>(
        nemesis_utils::storage_enc::decrypt_line(line.trim_end_matches('\r')).trim(),
    )
    .ok()?;
    Some(event.hash)
}

/// 合规测试面（doc-hidden，生产零消费）：链尾 hash 快读直通——加密链
/// 对齐快路径的回归锁探针（BUG-20261227-051）。读侧解密语义藏在私有
/// helper 里且行为与慢路径等价（黑盒不可分辨），回归锁须白盒直读；
/// 进程隔离由独立测试二进制承担（storage_enc_chain_effects 家族纪律）。
#[cfg(feature = "compliance")]
#[doc(hidden)]
pub fn probe_chain_tail_hash(path: &Path) -> Option<String> {
    read_last_event_hash(path)
}

// ---------------------------------------------------------------------------
// 撕裂尾自愈（BUG-20261114-005，BUG-20261113-168 event_ledger 同族移植）
// ---------------------------------------------------------------------------

/// `heal_segment_tail` 的结果。
#[derive(Debug)]
enum TailHeal {
    /// 尾字节 = '\n'，无残迹。
    Clean,
    /// 残迹整体恰是完整 AuditEvent（writeln 的 content 与 "\n" 两段写之间
    /// 断裂，只丢换行）——已补写换行恢复，事件零丢失。调用方决定是否采纳
    /// 进内存链尾（append 采纳；load_segments 交解析循环）。
    Restored(Box<AuditEvent>),
    /// 残迹不可解析（半行/拼行）——已截到最后 '\n'，丢弃 `dropped` 字节。
    Truncated { dropped: u64 },
}

/// 段文件撕裂尾自愈。serde_json 转义控制字符 ⇒ 事件行内无裸 `\n`，因此
/// **尾字节 ≠ '\n' ⇔ 存在撕裂残迹**（O(残迹) 向后扫描，非 O(文件)——段
/// 可达 MB 级且 append 在热路径）。语义对齐 event_ledger `read_chain_tail_healed`
/// （append-only 不变量下自身故障只可能发生在尾部；最后 '\n' 之前的中间
/// 损坏不在本防护范围——verify 对其保持红，本函数只触碰尾区字节不吞证据）。
fn heal_segment_tail(path: &Path) -> Result<TailHeal, String> {
    use std::io::{Read, Seek, SeekFrom};
    let size = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(_) => return Ok(TailHeal::Clean), // 段不存在 = 从未追加
    };
    if size == 0 {
        return Ok(TailHeal::Clean);
    }
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|e| format!("heal open: {e}"))?;
    f.seek(SeekFrom::End(-1))
        .map_err(|e| format!("heal seek: {e}"))?;
    let mut last = [0u8; 1];
    f.read_exact(&mut last)
        .map_err(|e| format!("heal read: {e}"))?;
    if last[0] == b'\n' {
        return Ok(TailHeal::Clean);
    }
    // 向后分块找最后 '\n'（残迹 = 单事件撕裂，8KB 步进远超所需）。
    const CHUNK: u64 = 8192;
    let mut scan_end = size;
    let mut residue_start = 0u64;
    while scan_end > 0 {
        let start = scan_end.saturating_sub(CHUNK);
        let len = (scan_end - start) as usize;
        f.seek(SeekFrom::Start(start))
            .map_err(|e| format!("heal seek: {e}"))?;
        let mut buf = vec![0u8; len];
        f.read_exact(&mut buf)
            .map_err(|e| format!("heal read: {e}"))?;
        if let Some(i) = buf.iter().rposition(|&b| b == b'\n') {
            residue_start = start + i as u64 + 1;
            break;
        }
        scan_end = start;
    }
    let residue_len = (size - residue_start) as usize;
    f.seek(SeekFrom::Start(residue_start))
        .map_err(|e| format!("heal seek: {e}"))?;
    let mut residue = vec![0u8; residue_len];
    f.read_exact(&mut residue)
        .map_err(|e| format!("heal read: {e}"))?;
    // ① 残迹整体是完整事件 → 补换行恢复（证据零丢失）。#59 静态加密：
    // 信封行先解密再解析——DEK 可用则撕裂事件照常恢复；DEK 不可用 =
    // 解析失败落 ② 截断（诚实丢弃，不可解密的事件无法自愈）。
    if let Ok(s) = std::str::from_utf8(&residue) {
        let plain = nemesis_utils::storage_enc::decrypt_line(s.trim_end_matches('\r'));
        if let Ok(event) = serde_json::from_str::<AuditEvent>(plain.trim()) {
            let mut af = std::fs::OpenOptions::new()
                .append(true)
                .open(path)
                .map_err(|e| format!("heal open: {e}"))?;
            use std::io::Write as _;
            af.write_all(b"\n")
                .map_err(|e| format!("heal newline: {e}"))?;
            let _ = af.sync_all();
            tracing::warn!(
                target: "nemesis_security::integrity",
                segment = %path.display(),
                "[AuditChain] 撕裂尾自愈：尾区为丢换行的完整事件，已补换行恢复"
            );
            return Ok(TailHeal::Restored(Box::new(event)));
        }
    }
    // ② 截到最后 '\n'（残迹随截丢弃，丢弃量可观测）。
    let af = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|e| format!("heal open: {e}"))?;
    af.set_len(residue_start)
        .map_err(|e| format!("heal truncate: {e}"))?;
    let _ = af.sync_all();
    Ok(TailHeal::Truncated {
        dropped: residue_len as u64,
    })
}

#[cfg(test)]
mod anchor_tests;
#[cfg(test)]
mod append_lock_tests;
#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
