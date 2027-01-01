//! 【游离域标记 2026-12-11】审批/提问域已归目录 approval/（批0 2026-12-11）：web_approval/channel_approval/
//! approval_preview/question_broker 已入域门，仍未回归底层 crate（无归属）。未来要修复、独立、继续整合。
//!
//! （devtool-upgrade）：Dashboard 审批管理器。
//!
//! 实现 `nemesis_security::auditor::ApprovalManager`（auditor → manager 方向：
//! auditor 命中 `require_approval` 时同步调用 `request_approval_sync` 阻塞等
//! 用户裁决），内部把请求广播为 `AgentEvent::ApprovalRequested`（web pump 转
//! SSE `approval-requested`），并实现 `nemesis_types::agent::ApprovalResponder`
//! （WSAPI → manager 方向：`approval.respond` / `approval.pending` 把用户裁决
//! 送回等待中的调用）。
//!
//! 与已停用的 `ApprovalPopupAdapter`（desktop 原生弹窗子进程）同构替换：审批
//! 统一走 dashboard 审批卡——plugin-ui WebView 窗口承载的就是 dashboard 前端，
//! 桌面场景天然兼容。等待侧与 PopupAdapter 一样是 sync trait 方法内阻塞：
//! tokio 上下文用 `block_in_place` 让出 worker，同步上下文（CLI/测试）直接
//! recv——两者都不新建 tokio runtime。
//!
//! 恢复方法（如需回到原生弹窗形态）：gateway.rs 审批装配块里换回
//! `ApprovalPopupAdapter::new(process_manager)` 即可（结构体保留未删）。

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

use nemesis_types::agent::{AgentEvent, ApprovalResponder};

/// 安全事件流（批一）：审批拒绝/超时告警（fire-and-forget）。
/// 本模块整体 `#[cfg(feature = "security")]` 门控，`nemesis_security` 恒在。
fn alert_denial(
    kind: nemesis_security::AlertKind,
    operation: &str,
    session_key: &str,
    summary: String,
) {
    nemesis_security::alert::emit(
        kind,
        nemesis_security::AlertLevel::High,
        session_key,
        operation,
        summary,
    );
}

/// 用户行为学习采集（2026-11-24 批 C ④）：审批**强信号**落盘
/// （`<ws>/forge/userprofile/signals.jsonl`）——卡片创建到裁决的墙钟 +
/// 操作类别 + 裁决方向。**只加观测行，审批语义一个字不改**；挖掘器
/// （nemesis-forge userprofile::mining::approval_strong_candidates）据此
/// 出「秒批/迟疑」读法。workspace 推导 = rules_path 两级父目录
/// （`<ws>/config/approval_rules.json`）；rules_path 未配置 = 不落
/// （诚实降级——signals 是旁路面，缺了只丢学习素材）。失败静默
/// （append_signal 侧同纪律）。
/// `profile_home`（复查 2026-11-25）：append_signal 总闸
/// （config `user_profile.enabled`）的闸面路径——None = fail-closed 不落。
/// `duration_ms`（复查 2026-11-25 批 F1）：live respond 路径取内存
/// Instant 墙钟恒有值；stale 补裁路径从台账 RFC3339 created_at 补算，
/// 解析失败/负差 = None → 序列化为 null（挖掘侧 `as_u64` 失败即诚实
/// 跳过该行时长，裁决方向照常消费）。
#[cfg(feature = "forge")]
fn record_approval_signal(
    rules_path: Option<&std::path::PathBuf>,
    profile_home: Option<&std::path::PathBuf>,
    entry_operation: &str,
    entry_risk_level: &str,
    entry_approved: bool,
    entry_session_key: &str,
    duration_ms: Option<u64>,
) {
    let Some(rules) = rules_path else {
        return;
    };
    let Some(workspace) = rules.parent().and_then(|p| p.parent()) else {
        return;
    };
    let home_s = profile_home.map(|h| h.to_string_lossy());
    nemesis_forge::userprofile::collection::append_signal(
        workspace,
        home_s.as_deref(),
        &serde_json::json!({
            "ts_ms": chrono::Utc::now().timestamp_millis(),
            "kind": "approval",
            "operation": entry_operation,
            "risk_level": entry_risk_level,
            "approved": entry_approved,
            "duration_ms": duration_ms,
            "session_key": entry_session_key,
        }),
    );
}

/// 从台账 payload 提取 session_key（缺省空串——无来源上下文的卡）。
fn payload_session_key_of(entry: &nemesis_types::approval_journal::ApprovalJournalEntry) -> String {
    entry
        .payload
        .get("session_key")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// stale 补裁的墙钟补算（复查 2026-11-25 批 F1）：台账条目 created_at 是
/// RFC3339 字符串（重启后内存 Instant 已失），解析取 `now − ts`；解析
/// 失败或负差（时钟回拨，钳 0 会伪装「秒批」污染挖掘读法）→ None。
#[cfg(feature = "forge")]
fn stale_duration_ms(created_at: &str) -> Option<u64> {
    let ts = chrono::DateTime::parse_from_rfc3339(created_at)
        .ok()?
        .timestamp_millis();
    let now = chrono::Utc::now().timestamp_millis();
    now.checked_sub(ts).and_then(|d| u64::try_from(d).ok())
}

/// 一条等待裁决的审批请求：元数据（`approval.pending` 列表用）+ 裁决回传
/// 通道（`approval.respond` 取出后 send；mpsc 在 async handler 侧 send 无需
/// runtime）。通道载荷是 `ApprovalVerdict`（拒绝可携带用户备注）。
struct PendingEntry {
    operation: String,
    target: String,
    /// 「总是允许」对应的规则 pattern（exec 类= 归约前缀），随事件
    /// 与 pending 列表下发，前端按钮回显确认串。
    pattern: String,
    risk_level: String,
    reason: String,
    timeout_secs: u64,
    chat_id: String,
    session_key: String,
    /// 授权卡自解释三字段（感知层；`approval_card_fields` 派生）。
    why: String,
    impact: String,
    reject_note: String,
    /// 审批卡预览（unified diff / 命令现场）；None = 不适用——卡片
    /// 无预览区。入册时生成一次的冻结快照（现盘后续变化不反映）。
    preview: Option<String>,
    /// 渲染提示："diff" | "text"（`approval_preview::build_preview` 出槽）。
    preview_format: Option<String>,
    /// 并行批审批聚合（第三层）：本卡所属并行批的批号
    /// （`batch-{uuid}`）。空串 = 串行路径单卡（不进聚合，前端按单卡渲染）。
    batch_id: String,
    created_at: std::time::Instant,
    tx: mpsc::Sender<nemesis_security::auditor::ApprovalVerdict>,
}

/// 授权卡自解释三字段派生（统一定义；channel_approval 的 IM 文本卡同源
/// 消费）。why 优先用触发原因原文（preexec 扫描/connector 强审批声明的
/// 理由已自解释），缺失回落风险级固定文案；impact 按 op_type 推导操作
/// 会碰什么；reject_note 固定口径（拒绝=零效果，agent 继续对话）。
pub fn approval_card_fields(
    operation: &str,
    target: &str,
    risk_level: &str,
    reason: &str,
) -> (String, String, String) {
    let why = if reason.trim().is_empty() {
        match risk_level.to_ascii_uppercase().as_str() {
            "CRITICAL" => "CRITICAL 级操作按安全策略必须人工确认".to_string(),
            "HIGH" => "HIGH 级操作按安全策略需要人工确认".to_string(),
            _ => "该操作按安全策略需要人工确认".to_string(),
        }
    } else {
        reason.to_string()
    };
    let impact = match operation {
        "process_exec" | "process_spawn" => format!("将在本机执行命令/进程：{target}"),
        "file_write" | "file_edit" | "file_append" | "dir_create" => {
            format!("将写入/修改文件系统：{target}")
        }
        "file_delete" | "dir_delete" => format!("将删除文件系统内容：{target}"),
        "network_request" | "network_download" | "network_upload" => {
            format!("将发起网络访问：{target}")
        }
        "registry_write" => format!("将修改注册表：{target}"),
        "system_install" | "system_shutdown" | "system_reboot" | "system_config" => {
            format!("将变更系统状态：{target}")
        }
        _ => {
            if target.is_empty() {
                "操作目标见操作类型".to_string()
            } else {
                format!("操作目标：{target}")
            }
        }
    };
    let reject_note =
        "拒绝后本动作不执行、不产生任何效果；agent 会收到拒绝通知并继续对话。".to_string();
    (why, impact, reject_note)
}

pub struct WebApprovalManager {
    agent_event_tx: Option<tokio::sync::broadcast::Sender<AgentEvent>>,
    pending: Mutex<HashMap<String, PendingEntry>>,
    /// 「总是允许」规则表路径（`<workspace>/config/approval_rules.json`）。
    /// None = 未配置（respond always 诚实报错，不静默吞）。
    rules_path: Option<std::path::PathBuf>,
    /// home 根（复查 2026-11-25：append_signal 总闸
    /// config `user_profile.enabled` 的闸面路径）。None = 信号闸面不可得
    /// （append_signal 侧 fail-closed 不落）。
    profile_home: Option<std::path::PathBuf>,
    /// 审批台账（tasks.db approvals 表）。OnceLock 晚绑：manager 先于
    /// tasks.db 装配（与 LateWebSkillsGate 同款时序），runtime.rs 装配块
    /// `set_journal()` 注入；未注入 = 台账关闭（审批照常工作，仅丢重启
    /// 补裁能力——诚实降级，非静默：装配失败有 loud error）。
    journal:
        std::sync::OnceLock<std::sync::Arc<dyn nemesis_types::approval_journal::ApprovalJournal>>,
    /// 审批续执行：stale 卡裁决回灌注入器。OnceLock 晚绑
    /// （镜像 set_journal 时序——manager 先于 gateway 装配块存在），由
    /// run_runtime 审批块注入持有 bus 的闭包：按 session_key 发一条系统
    /// 入站消息（主 loop 直消费；项目会话经 ProjectLoopManager 归属转发，
    /// 同一 bus 入口两种归宿都命中）。返回 bool = 是否实际送达（gateway
    /// 侧做会话在位检查——chat_log 已删 = false，退化纯记账）。未注入 =
    /// 纯记账（headless / 独立测试），行为与续执行功能落地前一致。
    continuation: std::sync::OnceLock<std::sync::Arc<dyn Fn(&str, &str) -> bool + Send + Sync>>,
}

impl WebApprovalManager {
    pub fn new(
        agent_event_tx: Option<tokio::sync::broadcast::Sender<AgentEvent>>,
        rules_path: Option<std::path::PathBuf>,
        profile_home: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            agent_event_tx,
            pending: Mutex::new(HashMap::new()),
            rules_path,
            profile_home,
            journal: std::sync::OnceLock::new(),
            continuation: std::sync::OnceLock::new(),
        }
    }

    /// 注入审批台账（tasks.db）。幂等失败 = 重复注入，静默忽略（首个胜出）。
    pub fn set_journal(
        &self,
        journal: std::sync::Arc<dyn nemesis_types::approval_journal::ApprovalJournal>,
    ) {
        let _ = self.journal.set(journal);
    }

    fn journal(
        &self,
    ) -> Option<&std::sync::Arc<dyn nemesis_types::approval_journal::ApprovalJournal>> {
        self.journal.get()
    }

    /// 审批续执行：注入 stale 裁决回灌闭包（gateway 装配块；签名与语义见
    /// 结构体字段注记）。幂等失败 = 重复注入，静默忽略（首个胜出）。
    pub fn set_continuation_injector(
        &self,
        injector: std::sync::Arc<dyn Fn(&str, &str) -> bool + Send + Sync>,
    ) {
        let _ = self.continuation.set(injector);
    }

    /// 「总是允许」规则落盘。pattern 由归约生成（统一定义
    /// `approval_rules::pattern_for`，与 auditor 匹配侧同源）；层级安全门
    /// 与写入语义单一收口在 `approval_rules::persist_auto_allow_rule`
    /// （免打扰集群来源持久化同款）：`Ok(Some(pattern))` = 已落盘，
    /// `Ok(None)` = 层级门不过（CRITICAL 仅 process_exec 豁免 + 安装类
    /// 永不入规则），`Err` = pattern 推导失败或写盘失败（空 pattern =
    /// run_script 无 target 提取，这类操作保持每次人工）。
    /// `scope`：`Some(session_key)` = 任务内规则（「🧷 本任务内
    /// 允许」；仅该会话命中，会话删除/集群任务终态即摘）；None = 全局。
    fn save_always_rule(
        &self,
        operation: &str,
        target: &str,
        risk_level: &str,
        scope: Option<&str>,
    ) -> Result<Option<String>, String> {
        use nemesis_security::approval_rules as rules;
        // 总是允许死信收敛（2026-11-23 ABCD 批 D）：`credential_use` 是
        // dispatch 凭据闸的合成 op 串，RequireApproval 规则臂**无消费者**
        // ——持久化 = 死信（用户点「记住」却每轮照弹的根因之一）。凭据
        // 卡的免卡面走 `security.approvals.credential_auto_approve` 开关
        // （vault.credential_set），这里诚实跳过：当次批准语义不变，仅
        // 不落规则（respond 侧照常返回成功）。
        if operation == "credential_use" {
            return Ok(None);
        }
        let Some(path) = self.rules_path.as_ref() else {
            return Err("approval rules not configured (no workspace)".to_string());
        };
        rules::persist_auto_allow_rule(path, operation, target, risk_level, scope)
    }

    /// 广播审批请求事件（无订阅者/通道关闭都是良性——审批等待不依赖广播）。
    fn broadcast_requested(&self, entry: &PendingEntry, request_id: &str) {
        if let Some(tx) = self.agent_event_tx.as_ref() {
            let event = AgentEvent::ApprovalRequested {
                session_key: entry.session_key.clone(),
                chat_id: entry.chat_id.clone(),
                request_id: request_id.to_string(),
                operation: entry.operation.clone(),
                target: entry.target.clone(),
                risk_level: entry.risk_level.clone(),
                reason: entry.reason.clone(),
                timeout_secs: entry.timeout_secs,
                pattern: entry.pattern.clone(),
                why: Some(entry.why.clone()),
                impact: Some(entry.impact.clone()),
                reject_note: Some(entry.reject_note.clone()),
                preview: entry.preview.clone(),
                preview_format: entry.preview_format.clone(),
                // 并行批聚合（第三层）：非空批号才下发（None = 单卡）。
                batch_id: (!entry.batch_id.is_empty()).then(|| entry.batch_id.clone()),
            };
            let _ = tx.send(event);
        }
    }

    /// 广播裁决事件（`approval-resolved`）——所有前端窗口（桌面
    /// WebView + 外部浏览器）据此摘除本地审批卡，竞速败方不再挂到倒计时
    /// 结束；`decision` ∈ approved/denied/timeout。
    fn broadcast_resolved(&self, request_id: &str, decision: &str) {
        if let Some(tx) = self.agent_event_tx.as_ref() {
            let _ = tx.send(AgentEvent::ApprovalResolved {
                request_id: request_id.to_string(),
                decision: decision.to_string(),
            });
        }
    }

    fn entry_json(request_id: &str, entry: &PendingEntry) -> serde_json::Value {
        let mut v = serde_json::json!({
            "request_id": request_id,
            "operation": entry.operation,
            "target": entry.target,
            "risk_level": entry.risk_level,
            "reason": entry.reason,
            "timeout_secs": entry.timeout_secs,
            "pattern": entry.pattern,
            "chat_id": entry.chat_id,
            "session_key": entry.session_key,
            "why": entry.why,
            "impact": entry.impact,
            "reject_note": entry.reject_note,
            "age_secs": entry.created_at.elapsed().as_secs(),
        });
        // 预览字段仅在在场时出现（skip_serializing_if 同款语义——旧
        // 前端/无预览形态零破坏）。
        if let Some(p) = entry.preview.as_deref() {
            v["preview"] = serde_json::Value::String(p.to_string());
        }
        if let Some(f) = entry.preview_format.as_deref() {
            v["preview_format"] = serde_json::Value::String(f.to_string());
        }
        // 并行批聚合（第三层）：非空批号才下发（旧前端无感）。
        if !entry.batch_id.is_empty() {
            v["batch_id"] = serde_json::Value::String(entry.batch_id.clone());
        }
        v
    }

    /// 构造台账条目（pending/decision 共用同一定位字段）。
    fn journal_entry(
        request_id: &str,
        operation: &str,
        target: &str,
        risk_level: &str,
        reason: &str,
        pattern: &str,
        chat_id: &str,
        session_key: &str,
        batch_id: &str,
    ) -> nemesis_types::approval_journal::ApprovalJournalEntry {
        nemesis_types::approval_journal::ApprovalJournalEntry {
            id: request_id.to_string(),
            broker: "web".to_string(),
            short_id: None,
            operation: operation.to_string(),
            target: target.to_string(),
            risk_level: risk_level.to_string(),
            reason: reason.to_string(),
            payload: serde_json::json!({
                "pattern": pattern,
                "chat_id": chat_id,
                "session_key": session_key,
                "batch_id": batch_id,
            }),
            status: nemesis_types::approval_journal::status::PENDING.to_string(),
            created_at: chrono::Local::now().to_rfc3339(),
            decided_at: None,
            decision_note: None,
            decided_by: None,
        }
    }

    /// pending 记账（尽力而为——台账失败 loud error 留痕，不阻断审批
    /// 主链路；审批可用性不绑 tasks.db 可用性）。
    fn journal_record_pending(
        &self,
        entry: &nemesis_types::approval_journal::ApprovalJournalEntry,
    ) {
        if let Some(j) = self.journal()
            && let Err(e) = j.record_pending(entry)
        {
            tracing::error!(
                "[WebApproval] approval journal record_pending failed for {}: {e}",
                entry.id
            );
        }
    }

    /// 重启补裁（respond 的 map-miss 兜底）+ 审批续执行（
    /// 批准+拒绝都回灌）：台账记一笔裁决，前端卡片得以摘除；随后按台账
    /// payload 里的 session_key 把裁决消息回灌原会话（批准臂提示可重新发起、
    /// 拒绝臂拒绝通知）。原操作进程已死、**不自动重放**——副作用重放正是
    /// 两相账刚封死的坑，续行决策权交给 agent/用户，机制只负责送达裁决。
    /// 幂等：台账已裁决（超时/先到 respond）= Err already decided；回灌在
    /// 记账生效（Ok(true)）之后才发生，竞速败方零回灌。
    fn respond_stale(&self, request_id: &str, approved: bool) -> Result<bool, String> {
        let Some(j) = self.journal() else {
            return Err(format!("unknown approval request: {request_id}"));
        };
        // 先取条目后落账：record_decision 生效即移出 pending，之后取不到了
        // （find_pending 只看 pending 行）。取不到 = 旧条目（payload 无
        // session_key 的历史形态）→ 回灌自然退化。
        let entry = j.find_pending(request_id);
        // broker 闸：非 web broker 的 pending 条目是**活**审批（IM 卡在等
        // 回复 / ACP 卡在等编辑器授权），不是重启遗留——本侧裁决 = 抢裁
        // （原通道回执落空、审计记了 web 的裁决而实际结局由原通道超时/回执
        // 决定）。诚实拒绝，引导用户去原渠道裁决。
        if let Some(e) = &entry
            && e.broker != "web"
        {
            return Err(format!(
                "approval {request_id} belongs to broker '{}' (still pending there); \
                 adjudicate it in its own channel, not the dashboard",
                e.broker
            ));
        }
        let decision = if approved {
            nemesis_types::approval_journal::ApprovalDecision::Approved
        } else {
            nemesis_types::approval_journal::ApprovalDecision::Denied
        };
        match j.record_decision(request_id, decision, None, "web-user-stale") {
            Ok(true) => {
                tracing::warn!(
                    "[WebApproval] stale respond for {request_id}: gateway restarted since this \
                     approval was raised; decision recorded for audit, original operation is gone"
                );
                if let Some(e) = entry {
                    // stale 拒绝也是真实用户裁决，照常告警。
                    if !approved {
                        alert_denial(
                            nemesis_security::AlertKind::ApprovalDenied,
                            &e.operation,
                            &payload_session_key_of(&e),
                            format!(
                                "stale respond denied: {} {} (gateway restarted since raised)",
                                e.operation, e.target
                            ),
                        );
                    }
                    // 复查 2026-11-25 批 F1：stale 裁决同为真实用户审批
                    // 信号（拒绝是强负反馈、批准是强正反馈），落
                    // signals.jsonl——时长从台账 created_at 补算，解析失败
                    // = null（挖掘侧诚实跳过）。
                    #[cfg(feature = "forge")]
                    record_approval_signal(
                        self.rules_path.as_ref(),
                        self.profile_home.as_ref(),
                        &e.operation,
                        &e.risk_level,
                        approved,
                        &payload_session_key_of(&e),
                        stale_duration_ms(&e.created_at),
                    );
                    self.notify_stale_decision(request_id, &e, approved);
                }
                self.broadcast_resolved(request_id, if approved { "approved" } else { "denied" });
                Ok(approved)
            }
            // 条件更新打空（0 行）≠ 一定是已裁决：从未存在的编号（respond
            // 打错 id）同样影响 0 行。对后者报 already decided 是虚假断言
            // （引导用户误信编号真实存在过，且与 journal 缺席臂的
            // unknown approval request 语义分叉）——用 entry() 探测区分
            // （BUG-20261201-149）。record_decision 走到 Ok(false) 说明
            // UPDATE 本身执行成功（DB 无故障），紧接的 entry() 读取可靠。
            Ok(false) => {
                if j.entry(request_id).is_ok() {
                    Err(format!("approval already decided: {request_id}"))
                } else {
                    Err(format!("unknown approval request: {request_id}"))
                }
            }
            Err(e) => Err(format!("approval journal respond failed: {e}")),
        }
    }

    /// 审批续执行回灌（stale 裁决记账生效后调用）：session_key 在且注入器
    /// 在 → 组消息投回原会话（agent 收到后自行决定是否重新发起）；任一缺
    /// 失/送达失败 → 诚实留 warn，退化为纯记账（不造假投递）。
    fn notify_stale_decision(
        &self,
        request_id: &str,
        entry: &nemesis_types::approval_journal::ApprovalJournalEntry,
        approved: bool,
    ) {
        let Some(session_key) = entry
            .payload
            .get("session_key")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        else {
            tracing::info!(
                "[WebApproval] stale decision for {request_id}: no session_key in journal \
                 payload; audit-only (legacy entry)"
            );
            return;
        };
        let summary = format!("{} {}", entry.operation, entry.target);
        let content = if approved {
            format!(
                "系统通知：一条审批卡（重启前签发）已被批准：{summary}。原执行现场已随网关重启\
                 终止，不可自动重放副作用；如仍需执行该操作，请重新发起。"
            )
        } else {
            format!(
                "系统通知：一条审批卡（重启前签发）已被拒绝：{summary}。原执行现场已随网关重启\
                 终止，该操作不会执行。"
            )
        };
        let injector = self.continuation.get();
        let delivered = injector.map(|f| f(session_key, &content)).unwrap_or(false);
        if delivered {
            tracing::info!(
                "[WebApproval] stale decision for {request_id} delivered back to session \
                 {session_key} ({})",
                if approved { "approved" } else { "denied" }
            );
        } else {
            tracing::warn!(
                "[WebApproval] stale decision for {request_id}: session {session_key} not \
                 deliverable (injector missing or session gone); audit-only"
            );
        }
    }

    /// 孤儿卡清理公共主体。摘出匹配的未决卡，逐条：台账记 Orphaned
    /// （幂等条件更新，先到先得——respond/超时抢先的卡自然落空）→ tx 送
    /// **拒绝**裁决（清理绝不产生批准效果，等待方立即醒来不再空等超时）→
    /// 广播 resolved（decision="orphaned"，前端按 request_id 摘卡）。
    /// 返回实际关闭数。
    fn resolve_orphans_matching<F>(&self, reason: &str, keep: F) -> usize
    where
        F: Fn(&PendingEntry) -> bool,
    {
        // 先摘后清（drain 语义）：被本函数摘出的卡不可能再被 respond 命中；
        // respond 先摘走的卡不在集合内，两侧互斥（同锁）。
        let orphans: Vec<(String, PendingEntry)> = {
            let mut map = match self.pending.lock() {
                Ok(m) => m,
                Err(e) => {
                    tracing::error!("[WebApproval] resolve_orphans: pending map poisoned: {e}");
                    return 0;
                }
            };
            let ids: Vec<String> = map
                .iter()
                .filter(|(_, e)| keep(e))
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| map.remove(&id).map(|e| (id, e)))
                .collect()
        };
        let mut closed = 0usize;
        for (id, entry) in orphans {
            // 台账记账：Orphaned。Ok(false) = respond/超时抢先完成裁决——
            // 跳过 send 与广播（不假广播），卡已由抢先方摘除。
            let decided = self.journal().map(|j| {
                j.record_decision(
                    &id,
                    nemesis_types::approval_journal::ApprovalDecision::Orphaned,
                    Some(reason),
                    "system-orphan-cleanup",
                )
            });
            match decided {
                Some(Ok(false)) => {
                    tracing::info!(
                        "[WebApproval] orphan cleanup for {id}: already decided elsewhere; \
                         skipping"
                    );
                    continue;
                }
                Some(Err(e)) => {
                    // 审计缺失 loud 留痕，不阻断清理（与台账既有立场一致：
                    // 审批可用性不绑 tasks.db）。
                    tracing::error!(
                        "[WebApproval] orphan cleanup journal record failed for {id}: {e}"
                    );
                }
                _ => {}
            }
            // 拒绝裁决送等待方（block_in_place 中的工具调用链）——真实终局
            // 原因随 note 送达，模型得到「系统已终止」而非「用户拒绝/超时」。
            // BUG-20261221-022：denied_system 标记系统来源——审计链不再把
            // 清理叙述成「user rejected」。
            let _ = entry
                .tx
                .send(nemesis_security::auditor::ApprovalVerdict::denied_system(
                    format!("审批卡已被系统清理（{reason}），操作未执行"),
                ));

            self.broadcast_resolved(&id, "orphaned");
            tracing::warn!(
                "[WebApproval] orphan card closed: {id} ({} {}) reason={reason}",
                entry.operation,
                entry.target
            );
            closed += 1;
        }
        closed
    }
}

impl nemesis_security::auditor::ApprovalManager for WebApprovalManager {
    fn is_running(&self) -> bool {
        true
    }

    fn request_approval_sync(
        &self,
        request_id: &str,
        operation: &str,
        target: &str,
        risk_level: &str,
        reason: &str,
        timeout_secs: u64,
    ) -> Result<nemesis_security::auditor::ApprovalVerdict, String> {
        self.request_routed(
            request_id,
            operation,
            target,
            risk_level,
            reason,
            timeout_secs,
            "",
            "",
            &serde_json::Value::Null,
            // 串行路径（无 ctx）：无批上下文，单卡。
            "",
        )
    }

    fn request_approval_sync_ctx(
        &self,
        request_id: &str,
        operation: &str,
        target: &str,
        risk_level: &str,
        reason: &str,
        timeout_secs: u64,
        ctx: &nemesis_security::auditor::ApprovalContext,
    ) -> Result<nemesis_security::auditor::ApprovalVerdict, String> {
        // 审批续执行路由面：ctx 带的 chat_id / session_key
        // （loop dispatch 构造 ApprovalContext 时从 RequestContext 穿线）
        // 落进 PendingEntry 与台账 payload——重启补裁 respond_stale 据此
        // 把裁决消息回灌原会话。空值 = 无来源上下文（cron 直发等），补裁
        // 自然退化纯记账。：ctx.tool_args 随行——挂起点 diff 预览的
        // 数据源（Null = 无 args，预览不产）。
        self.request_routed(
            request_id,
            operation,
            target,
            risk_level,
            reason,
            timeout_secs,
            &ctx.chat_id,
            &ctx.session_key,
            &ctx.tool_args,
            // 并行批审批聚合（第三层）：pipeline 从
            // invocation metadata 提取的批号原样透传——非空 = 前端按批聚卡。
            &ctx.batch_id,
        )
    }
}

impl WebApprovalManager {
    /// `request_approval_sync` / `_ctx` 的公共主体（路由参数化）：
    /// chat_id / session_key 为空 = 无来源上下文（旧形态，行为与续执行
    /// 落地前一致）；batch_id 为空 = 串行路径单卡（不进前端聚合）。
    fn request_routed(
        &self,
        request_id: &str,
        operation: &str,
        target: &str,
        risk_level: &str,
        reason: &str,
        timeout_secs: u64,
        chat_id: &str,
        session_key: &str,
        tool_args: &serde_json::Value,
        batch_id: &str,
    ) -> Result<nemesis_security::auditor::ApprovalVerdict, String> {
        let (tx, rx) = mpsc::channel::<nemesis_security::auditor::ApprovalVerdict>();
        let (why, impact, reject_note) =
            approval_card_fields(operation, target, risk_level, reason);
        let pattern = nemesis_security::approval_rules::pattern_for(operation, target);
        // 挂起点生成 diff 预览（args 只在这里可见；生成失败/不适用 =
        // None，卡片无预览区——预览是尽力而为的展示增强，不是审批闸的
        // 组成部分，失败绝不阻断审批主链路）。BUG-20261106-033：args 的
        // path 是相对 workspace 解析的（工具执行面语义），预览读侧必须同
        // 坐标系——workspace 从 rules_path（<ws>/config/approval_rules.json）
        // 两级 parent 推导；未配置 rules_path = None 退旧行为。
        let preview_workspace = self
            .rules_path
            .as_ref()
            .and_then(|p| p.parent())
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf());
        let (preview, preview_format) = match crate::approval::approval_preview::build_preview(
            preview_workspace.as_deref(),
            operation,
            target,
            tool_args,
        ) {
            Some((text, fmt)) => (Some(text), Some(fmt.to_string())),
            None => (None, None),
        };
        let entry = PendingEntry {
            operation: operation.to_string(),
            target: target.to_string(),
            pattern: pattern.clone(),
            risk_level: risk_level.to_string(),
            reason: reason.to_string(),
            timeout_secs,
            chat_id: chat_id.to_string(),
            session_key: session_key.to_string(),
            why,
            impact,
            reject_note,
            preview,
            preview_format,
            batch_id: batch_id.to_string(),
            created_at: std::time::Instant::now(),
            tx,
        };
        // （三方复评）：**先 durable pending、后内存入册+广播**
        // （不变量升级：内存可见 ⇒ DB pending 已在）。旧序（先广播后落库）
        // 有幽灵 pending 竞态：respond 可在 INSERT 前完成裁决 →
        // record_decision 撞空库表 → 请求线程随后补插 pending 无裁决 →
        // 重启复活已处理卡片。DB 失败维持「loud error 不阻断」立场（审批
        // 可用性不绑 tasks.db；此失败窗口重启后可能复活旧卡，respond_stale
        // 兜底可裁决摘卡）。
        {
            let journal_entry = Self::journal_entry(
                request_id,
                operation,
                target,
                risk_level,
                reason,
                &pattern,
                chat_id,
                session_key,
                batch_id,
            );
            self.journal_record_pending(&journal_entry);
        }
        // **先入册、后广播**（不变量：广播 ApprovalRequested ⇒ pending 已
        // 可裁决）。反序时消费方收到事件立即 respond 会查表落空报
        // unknown——高负载并行下请求线程被调度延迟卡在广播与入册之间
        // （ET Linux resolved_broadcast_fires_on_respond_and_timeout
        // 假红），前端秒点同病。channel_approval 同款教训。
        // broadcast send 是同步非阻塞操作，持锁发送无死锁面。
        {
            let mut map = self
                .pending
                .lock()
                .map_err(|e| format!("pending map poisoned: {}", e))?;
            map.insert(request_id.to_string(), entry);
            if let Some(registered) = map.get(request_id) {
                self.broadcast_requested(registered, request_id);
            }
        }

        // 阻塞等裁决。tokio 上下文（agent loop 工具调度链）用 block_in_place
        // 让出当前 worker——否则多会话并发审批可能占满 worker 池，WSAPI 无法
        // 处理 respond 导致死锁；同步上下文（CLI / 单测）直接 recv。
        let wait = || rx.recv_timeout(Duration::from_secs(timeout_secs));
        let result = if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(wait)
        } else {
            wait()
        };

        match result {
            Ok(verdict) => {
                // 清 pending（幂等：live 路径 respond 已摘除）。
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(request_id);
                }
                tracing::info!(
                    "[WebApproval] request {} {}: {}",
                    request_id,
                    operation,
                    if verdict.approved {
                        "approved"
                    } else {
                        "denied"
                    }
                );
                Ok(verdict)
            }
            Err(_) => {
                tracing::warn!(
                    "[WebApproval] request {} ({}) timed out after {}s — denying",
                    request_id,
                    operation,
                    timeout_secs
                );
                // 超时也是一次裁决——**先记台账**（幂等条件更新），再按
                // 记账结果决定后续（Ok(false) = respond 抢先完成裁决，不能
                // 顺着超时路径广播「timeout」——那是假广播）。
                let expired_record = self.journal().map(|j| {
                    j.record_decision(
                        request_id,
                        nemesis_types::approval_journal::ApprovalDecision::Expired,
                        Some("审批超时自动拒绝"),
                        "timeout",
                    )
                });
                // 出册放在 Expired 记账**之后**（BUG-20261127-025）：旧序
                // 「先出册后记账」在 [出册→记账] 间隙放进迟到的 respond——
                // map.remove 落 None → 误走 stale 补裁路径 → 台账竞速赢了就
                // 触发「网关已重启」虚假叙事（decided_by=web-user-stale、
                // warn 谎称 restart、向会话注入虚假系统消息）。先落 Expired
                // 后，窗口内到达的 respond 走 live 路径（条目在场）与超时臂
                // 竞速台账先到先得；Expired 落账后才到的 respond 在 stale
                // 路径 find_pending 落空，诚实「已处理过」——两种到达都无
                // 虚假叙事。（estop/orphan 清理路径的 drain→journal 窗口
                // 同族残留，封死需持 pending 锁跨台账 IO，与「锁外执行——
                // 台账写不阻塞其他回执」的刻意设计冲突——已知边界不修，
                // 见 BUG_FIX 文档。）
                if let Ok(mut map) = self.pending.lock() {
                    map.remove(request_id);
                }
                match expired_record {
                    Some(Ok(false)) => {
                        // respond 赢了裁决竞争（先到先得）。它此刻大概率已
                        // tx.send（记账后微秒级）——短暂宽限收一次在途裁决，
                        // 返回真实结果；respond 已广播 resolved 摘卡，这里
                        // **不广播 timeout**。宽限耗尽/通道关闭 = respond 侧
                        // 异常中断：诚实返回拒绝且不补假广播（下次 pending
                        // 轮询按台账态摘卡）。
                        tracing::info!(
                            "[WebApproval] request {request_id}: respond won the decision race; recovering in-flight verdict"
                        );
                        match rx.recv_timeout(Duration::from_secs(2)) {
                            Ok(verdict) => Ok(verdict),
                            Err(_) => {
                                tracing::warn!(
                                    "[WebApproval] request {request_id}: raced decision not recoverable from channel; returning denial without timeout broadcast"
                                );
                                // BUG-20261221-022：竞速裁决丢失走系统语义。
                                Ok(nemesis_security::auditor::ApprovalVerdict::denied_system(
                                    "审批已被并发裁决",
                                ))
                            }
                        }
                    }
                    other => {
                        if let Some(Err(e)) = other {
                            tracing::error!(
                                "[WebApproval] approval journal timeout record failed for {request_id}: {e}"
                            );
                        }
                        // 超时真裁决（respond 赢竞速走上一臂，不重复告警）。
                        alert_denial(
                            nemesis_security::AlertKind::ApprovalTimeout,
                            operation,
                            session_key,
                            format!(
                                "approval timed out after {timeout_secs}s: {operation} {target}"
                            ),
                        );
                        // None = 无 journal（审批可用性不绑 tasks.db，同
                        // journal_record_pending 立场）；Ok(true) = 正常超时
                        // 裁决。两者都广播 timeout。
                        // 超时自动拒绝也是一次裁决——广播出去让所有前端摘卡。
                        self.broadcast_resolved(request_id, "timeout");
                        // BUG-20261221-022：denied_system——超时自动拒绝是系
                        // 统裁决，审计链不再叙述成「user rejected」。
                        Ok(nemesis_security::auditor::ApprovalVerdict::denied_system(
                            // 4.1（交付审查）：超时拒绝带注记，与用户
                            // 显式拒绝区分——上游消费 verdict.note 的面（技能/插件
                            // 安装卡的拒绝原因）不再把超时误报成「用户拒绝了」。
                            "审批超时自动拒绝",
                        ))
                    }
                }
            }
        }
    }
}

impl ApprovalResponder for WebApprovalManager {
    fn respond(
        &self,
        request_id: &str,
        approved: bool,
        always: bool,
        task_scope: bool,
        note: Option<String>,
    ) -> Result<bool, String> {
        let entry = {
            let mut map = self
                .pending
                .lock()
                .map_err(|e| format!("pending map poisoned: {}", e))?;
            match map.remove(request_id) {
                Some(entry) => entry,
                // 重启补裁：pending 表里还有、内存 map 已丢（gateway
                // 重启窗口内的卡片）→ 台账裁决落账（幂等条件更新先到先得），
                // 原操作进程已死不继续执行——记账性质，卡片可以摘了。
                None => return self.respond_stale(request_id, approved),
            }
        };
        // 先到先得：remove 已把请求移出 pending，第二个 respond 天然 unknown。
        // 拒绝备注只在 denied 时携带（空串/纯空白视同无备注）。
        let note = note.filter(|n| !n.trim().is_empty());
        let verdict = if approved {
            nemesis_security::auditor::ApprovalVerdict::approved()
        } else {
            // BUG-20261221-022：用户显式拒绝——note 只承载用户备注，
            // 「user rejected」语义由 auditor 侧统一注入（来源分流）。
            match note.clone() {
                Some(n) => nemesis_security::auditor::ApprovalVerdict::denied_with_note(n),
                None => nemesis_security::auditor::ApprovalVerdict::denied(),
            }
        };
        // （三方复评）：**裁决状态转移以台账条件更新为准——先
        // 记账、后通知**。前置修复（先 durable pending 后入册广播）保证
        // 此刻 pending 行必已在，Ok(false) 只可能来自超时分支抢先。
        // - Ok(true)：本 respond 是先到者 → 送裁决；
        // - Ok(false)：已有人抢先 → 不送不广播（先到者已广播摘卡），诚实
        //   回 already decided；
        // - Err：台账写失败 → 裁决照常送达（审批可用性不绑 tasks.db，审计
        //   缺失 loud 留痕——语义与台账设计一致但顺序正确）。
        let decision = if approved {
            nemesis_types::approval_journal::ApprovalDecision::Approved
        } else {
            nemesis_types::approval_journal::ApprovalDecision::Denied
        };
        let decided = match self
            .journal()
            .map(|j| j.record_decision(request_id, decision, note.as_deref(), "web-user"))
        {
            None => true,
            Some(Ok(won)) => won,
            Some(Err(e)) => {
                tracing::error!(
                    "[WebApproval] approval journal decision record failed for {request_id}: {e} \
                     (verdict still delivered — availability not bound to tasks.db)"
                );
                true
            }
        };
        if !decided {
            tracing::warn!(
                "[WebApproval] respond for {request_id}: approval already decided (timeout \
                 raced); verdict not delivered"
            );
            return Err(format!("approval already decided: {request_id}"));
        }
        // 用户拒绝 = High 告警（批准不告警——审批卡本身已是可见面）。
        if !approved {
            alert_denial(
                nemesis_security::AlertKind::ApprovalDenied,
                &entry.operation,
                &entry.session_key,
                format!(
                    "approval denied by user: {} {}",
                    entry.operation, entry.target
                ),
            );
        }
        if entry.tx.send(verdict).is_err() {
            // 等待方已退出（requester 线程提前收场）：台账已持裁决，审计面
            // 可恢复——如实报错，不假装送达。
            tracing::warn!(
                "[WebApproval] respond for {request_id}: decision recorded but waiter channel \
                 is gone; audit holds the decision"
            );
            return Err("approval waiter already gone".to_string());
        }
        // 裁决已送达 → 广播 resolved，竞速败方窗口摘卡。在 always 规则
        // 写盘之前发（写失败不影响「卡已处理」事实）。
        self.broadcast_resolved(request_id, if approved { "approved" } else { "denied" });
        // 批 C ④：审批强信号观测行（决策墙钟 + 类别）——学习侧旁路，
        // 审批语义零改动。
        #[cfg(feature = "forge")]
        record_approval_signal(
            self.rules_path.as_ref(),
            self.profile_home.as_ref(),
            &entry.operation,
            &entry.risk_level,
            approved,
            &entry.session_key,
            Some(entry.created_at.elapsed().as_millis() as u64),
        );

        // 批准 + 总是允许 → 写规则。裁决已送达不回滚；层级安全门
        // （CRITICAL 仅 process_exec 豁免 + 安装类永不入规则）不过则忽略
        // always 并 warn；规则写失败诚实回 Err（前端 toast 提示，本次批准
        // 仍生效）。task_scope=true（#40「🧷 本任务内允许」）→ 写任务内
        // 规则（scope 服务端从 entry.session_key 派生，客户端只送旗标）；
        // 双旗标同设 task_scope 胜（更窄作用域=更安全方向）；session_key
        // 为空的条目降级全局（无会话可挂，诚实降级非静默）。
        if approved && always {
            let scope = if task_scope {
                Some(entry.session_key.as_str()).filter(|s| !s.is_empty())
            } else {
                None
            };
            match self.save_always_rule(&entry.operation, &entry.target, &entry.risk_level, scope) {
                Ok(Some(pattern)) => {
                    tracing::info!(
                        "[WebApproval] always-allow rule saved: {} {}{}",
                        entry.operation,
                        pattern,
                        scope
                            .map(|s| format!(" task_scope={s}"))
                            .unwrap_or_default()
                    );
                }
                Ok(None) => {
                    tracing::warn!(
                        "[WebApproval] always-allow ignored for {} (risk {}): CRITICAL ops and code installs stay manual",
                        entry.operation,
                        entry.risk_level
                    );
                }
                Err(e) => return Err(e),
            }
        }
        Ok(approved)
    }

    fn pending(&self) -> Vec<serde_json::Value> {
        let mut out = match self.pending.lock() {
            Ok(map) => map
                .iter()
                .map(|(id, e)| Self::entry_json(id, e))
                .collect::<Vec<_>>(),
            Err(_) => Vec::new(),
        };
        // 台账里仍 pending、内存已丢（重启前遗留）→ 作为 stale 卡片
        // 一并下发（前端可裁决，respond 走重启补裁记账路径；stale: true
        // 供前端注记「原操作已失效」）。字段对齐 entry_json 形态。
        // 只取 broker=="web" 的条目：web/channel/acp 三个 manager 共写
        // 同一个 tasks.db pending 表，别的 broker 在场（IM 卡在等回复、
        // ACP 卡在等编辑器授权）≠ 本侧重启遗留——下发给 Dashboard 会
        // 诱导用户在 web 抢裁活通道的审批（respond_stale 抢先记账，
        // 原通道回执落空、审计与实际结局分叉）。
        if let Some(j) = self.journal() {
            let live_ids: std::collections::HashSet<String> = match self.pending.lock() {
                Ok(map) => map.keys().cloned().collect(),
                Err(_) => std::collections::HashSet::new(),
            };
            for e in j
                .pending_entries()
                .into_iter()
                .filter(|e| e.broker == "web")
            {
                if live_ids.contains(&e.id) {
                    continue;
                }
                let payload_pattern = e
                    .payload
                    .get("pattern")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let payload_session_key = e
                    .payload
                    .get("session_key")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                // 并行批聚合（第三层）：stale 卡同样按批下发（payload
                // 缺键的历史形态 = 无批上下文，落 None 单卡）。
                let payload_batch_id = e
                    .payload
                    .get("batch_id")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let mut stale_card = serde_json::json!({
                    "request_id": e.id,
                    "operation": e.operation,
                    "target": e.target,
                    "risk_level": e.risk_level,
                    "reason": e.reason,
                    "timeout_secs": serde_json::Value::Null,
                    "pattern": payload_pattern,
                    "chat_id": serde_json::Value::Null,
                    "session_key": payload_session_key,
                    "why": e.reason,
                    "impact": e.target,
                    "reject_note": "重启前的审批请求：原操作已随进程终止，裁决仅记账留痕。",
                    "age_secs": serde_json::Value::Null,
                    "stale": true,
                });
                if let Some(b) = payload_batch_id {
                    stale_card["batch_id"] = serde_json::Value::String(b);
                }
                out.push(stale_card);
            }
        }
        out
    }

    fn resolve_orphans(&self, reason: &str) -> usize {
        self.resolve_orphans_matching(reason, |_| true)
    }

    fn resolve_orphans_for_session(&self, session_key: &str, reason: &str) -> usize {
        // session_key 为空的卡不命中定向清理（空键卡只在全量清理时关闭——
        // cron 直发等无会话上下文的卡不随某个会话清空被误伤）。
        self.resolve_orphans_matching(reason, |e| {
            !e.session_key.is_empty() && e.session_key == session_key
        })
    }

    /// 并行批审批聚合（第三层）：一次裁决同一并行批内的
    /// 全部未决卡（前端「全部允许/全部拒绝」按钮）。语义：
    /// - **先摘后裁**（drain，同 resolve_orphans_matching）：同一把锁下摘出
    ///   全部同批卡；respond 先摘走的卡不在集合内（同锁互斥，竞速败方落空）。
    /// - 逐卡同款：台账条件更新先到先得——Ok(false) = respond/超时抢先
    ///   裁决过 → 不送不广播，计入 skipped（不假广播）。
    /// - always 规则：批量「全部总是允许」逐卡落规则；层级门不过（CRITICAL
    ///   仅 process_exec 豁免 + 安装类）= warn 忽略；写失败 = warn 收集不
    ///   fail（批量语义下单卡规则失败不阻断整批裁决，与单卡 respond 的
    ///   Err 返回刻意分叉——整批裁决已送达的事实优先）。
    /// - 返回 `{"responded": n, "skipped": m, "always_failed": [target…],
    ///   "responded_ids": [id…]}`（responded_ids = 裁决生效卡，供装饰器
    ///   逐卡上行摘 master 同步卡）。
    fn respond_batch(
        &self,
        batch_id: &str,
        approved: bool,
        always: bool,
        task_scope: bool,
        note: Option<String>,
    ) -> Result<serde_json::Value, String> {
        if batch_id.is_empty() {
            return Err("empty batch id".to_string());
        }
        let members: Vec<(String, PendingEntry)> = {
            let mut map = self
                .pending
                .lock()
                .map_err(|e| format!("pending map poisoned: {}", e))?;
            let ids: Vec<String> = map
                .iter()
                .filter(|(_, e)| e.batch_id == batch_id)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| map.remove(&id).map(|e| (id, e)))
                .collect()
        };
        if members.is_empty() {
            return Err(format!("no pending approvals in batch: {batch_id}"));
        }
        // 同口径：拒绝备注只在 denied 时携带（空串/纯空白视同无备注）。
        let note = note.filter(|n| !n.trim().is_empty());
        let decision = if approved {
            nemesis_types::approval_journal::ApprovalDecision::Approved
        } else {
            nemesis_types::approval_journal::ApprovalDecision::Denied
        };
        let mut responded = 0usize;
        let mut skipped = 0usize;
        let mut always_failed: Vec<String> = Vec::new();
        // 裁决生效的 request_id 清单（装饰器 RemoteNotifyResponder 据此逐卡
        // 上行 ask_closed 摘 master 同步卡；单体 respond 语义的批量版）。
        let mut responded_ids: Vec<String> = Vec::new();
        for (id, entry) in members {
            // 先台账条件更新（幂等先到先得），后送裁决。Err = 台账写失败
            // → 裁决照常送达（审批可用性不绑 tasks.db，审计缺失 loud 留痕）。
            let decided = match self
                .journal()
                .map(|j| j.record_decision(&id, decision, note.as_deref(), "web-user"))
            {
                None => true,
                Some(Ok(won)) => won,
                Some(Err(e)) => {
                    tracing::error!(
                        "[WebApproval] batch respond journal record failed for {id}: {e} \
                         (verdict still delivered — availability not bound to tasks.db)"
                    );
                    true
                }
            };
            if !decided {
                // respond/超时抢先完成裁决——跳过 send 与广播（先到者已广播
                // 摘卡，本侧不假广播）。
                skipped += 1;
                continue;
            }
            // 批量拒绝逐卡告警。
            if !approved {
                alert_denial(
                    nemesis_security::AlertKind::ApprovalDenied,
                    &entry.operation,
                    &entry.session_key,
                    format!("batch denial: {} {}", entry.operation, entry.target),
                );
            }
            // 逐卡构造同值 verdict（ApprovalVerdict 非 Copy）。
            // BUG-20261221-022：同单体 respond——用户裁决，note 只承载
            // 用户备注，「user rejected」语义由 auditor 侧统一注入。
            let card_verdict = if approved {
                nemesis_security::auditor::ApprovalVerdict::approved()
            } else {
                match note.clone() {
                    Some(n) => nemesis_security::auditor::ApprovalVerdict::denied_with_note(n),
                    None => nemesis_security::auditor::ApprovalVerdict::denied(),
                }
            };
            if entry.tx.send(card_verdict).is_err() {
                // 等待方已退出：台账已持裁决，审计面可恢复——如实 warn。
                tracing::warn!(
                    "[WebApproval] batch respond for {id}: decision recorded but waiter channel \
                     is gone; audit holds the decision"
                );
            }
            self.broadcast_resolved(&id, if approved { "approved" } else { "denied" });
            // 批 C ④：逐卡审批强信号观测行（同单体 respond）。
            #[cfg(feature = "forge")]
            record_approval_signal(
                self.rules_path.as_ref(),
                self.profile_home.as_ref(),
                &entry.operation,
                &entry.risk_level,
                approved,
                &entry.session_key,
                Some(entry.created_at.elapsed().as_millis() as u64),
            );
            responded += 1;
            responded_ids.push(id.clone());
            if approved && always {
                // 批内逐卡各带自己的 session_key——task_scope 按卡派生
                // 作用域（同批不同会话的卡各写各的 scope，不串台）。
                let scope = if task_scope {
                    Some(entry.session_key.as_str()).filter(|s| !s.is_empty())
                } else {
                    None
                };
                match self.save_always_rule(
                    &entry.operation,
                    &entry.target,
                    &entry.risk_level,
                    scope,
                ) {
                    Ok(Some(pattern)) => tracing::info!(
                        "[WebApproval] always-allow rule saved (batch): {} {}{}",
                        entry.operation,
                        pattern,
                        scope
                            .map(|s| format!(" task_scope={s}"))
                            .unwrap_or_default()
                    ),
                    Ok(None) => tracing::warn!(
                        "[WebApproval] always-allow ignored (batch) for {} (risk {}): CRITICAL ops \
                         and code installs stay manual",
                        entry.operation,
                        entry.risk_level
                    ),
                    Err(e) => {
                        tracing::warn!(
                            "[WebApproval] always-allow rule save failed (batch) for {} {}: {e}",
                            entry.operation,
                            entry.target
                        );
                        always_failed.push(entry.target);
                    }
                }
            }
        }
        Ok(serde_json::json!({
            "responded": responded,
            "skipped": skipped,
            "always_failed": always_failed,
            "responded_ids": responded_ids,
        }))
    }
}

// ---------------------------------------------------------------------------
// 技能装前审批门（gateway 中央接线）
// ---------------------------------------------------------------------------

/// 装配顺序适配器：`nemesis_skills::InstallGate` ← `WebApprovalManager`。
///
/// WebServer 的 AppState 在 init_services即构建，而审批真身
/// `WebApprovalManager` 在 run_runtime（审批接线块）才存在——用
/// `OnceLock` 晚绑：gateway.rs 主流程把本类型注入 `web_server`（AppState
/// 快照捕获），run_runtime 审批块 `bind()` 真身。技能安装卡与 auditor
/// 审批共用**同一 manager 实例**，`approval.respond`（responder 槽）才能
/// 命中。未 bind 前收到安装请求 = fail-closed（启动窗口亚秒级，诚实拒绝）。
pub struct LateWebSkillsGate {
    inner: std::sync::OnceLock<std::sync::Arc<WebApprovalManager>>,
    timeout_secs: u64,
}

impl LateWebSkillsGate {
    /// `timeout_secs`：卡片等待用户裁决的时长（超时自动拒绝）。
    pub fn new(timeout_secs: u64) -> Self {
        Self {
            inner: std::sync::OnceLock::new(),
            timeout_secs,
        }
    }

    /// run_runtime 审批接线块调用：绑定审批真身（幂等失败 = 重复 bind，
    /// 静默忽略——首个真身胜出）。
    pub fn bind(&self, manager: std::sync::Arc<WebApprovalManager>) {
        let _ = self.inner.set(manager);
    }
}

#[async_trait::async_trait]
impl nemesis_skills::install_gate::InstallGate for LateWebSkillsGate {
    async fn decide(
        &self,
        plan: &nemesis_skills::install_gate::InstallPlan,
    ) -> nemesis_skills::install_gate::InstallDecision {
        use nemesis_skills::install_gate::InstallDecision;

        let Some(manager) = self.inner.get() else {
            // BUG-20261214-019 同族文案整改（对齐 LateInstallApprover 3.1）：
            // 未 bind 是本进程内的恒定状态（security.enabled=false 或非
            // gateway 运行态），不是瞬时故障——「请稍后重试」误导（线上
            // security.level=off 用户自更新排查同窗发现）；诚实指出替代
            // 路径（CLI 安装，磁盘形态重启后生效）。
            return InstallDecision::Deny {
                reason: "技能安装审批门未装配（security.enabled=false 或非 gateway 运行态）：\
                         运行期安装不可用；可改用 CLI `nemesisbot skills install --yes`\
                        （磁盘形态，重启后生效）"
                    .to_string(),
            };
        };

        // 安装类操作不走「总是允许」规则（复查 #12 横向同源：
        // 与 WASM 插件安装同判——source 目录记忆 ≠ 载荷记忆，同一路径明天
        // 可以装不同内容的技能包；每次安装保持人工裁决。历史遗留的
        // skills.install 规则成为死信；规则写入侧由 rule_permitted_for 的
        // is_install_op 子句拒绝新增）。

        // request_approval_sync 是阻塞等待（内部 block_in_place / 直接
        // recv）；decide 本身已在 async 上下文，再套一层 spawn_blocking
        // 避免占用当前 worker（block_in_place 非多线程 runtime 会 panic，
        // WSAPI 装配的 runtime 形态不可假设）。
        let manager = manager.clone();
        let timeout_secs = self.timeout_secs;
        let plan = plan.clone();
        let wait = tokio::task::spawn_blocking(move || {
            use nemesis_security::auditor::ApprovalManager as _;
            let request_id = format!("skills-install-{}", uuid::Uuid::new_v4());
            manager.request_approval_sync(
                &request_id,
                "skills.install",
                &plan.source,
                "HIGH",
                &plan.summary(),
                timeout_secs,
            )
        })
        .await;

        match wait {
            Ok(Ok(verdict)) if verdict.approved => InstallDecision::Approve,
            Ok(Ok(verdict)) => InstallDecision::Deny {
                // BUG-20270101-013：空注记系统裁决按系统语义兜底，不伪造「用户拒绝」。
                reason: verdict
                    .note
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| {
                        if verdict.system {
                            "安装审批卡由系统裁决（超时/清理），非用户显式拒绝".to_string()
                        } else {
                            "用户拒绝了安装".to_string()
                        }
                    }),
            },
            Ok(Err(e)) => InstallDecision::Deny {
                reason: format!("审批请求失败: {e}"),
            },
            Err(e) => InstallDecision::Deny {
                reason: format!("审批任务失败: {e}"),
            },
        }
    }

    fn name(&self) -> &str {
        "web-approval"
    }
}

#[cfg(test)]
mod tests;
