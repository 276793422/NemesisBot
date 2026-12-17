//! （devtool-upgrade）：Dashboard 结构化提问 broker。
//!
//! agent 的 `question` 工具（nemesis-agent loop_tools）发起结构化提问时
//! 阻塞在这里：广播 `AgentEvent::QuestionAsked`（web pump 转 SSE
//! `question-asked`，前端 QuestionCard 渲染选项卡/表单卡），并实现
//! [`nemesis_types::agent::QuestionResponder`]（WSAPI → broker 方向：
//! `question.respond` / `question.pending` 把用户作答送回等待中的 `ask`）。
//!
//! 与 [`crate::approval::web_approval::WebApprovalManager`] 同构（pending map +
//! mpsc oneshot + broadcast 事件）：等待侧是 sync trait 方法内阻塞——tokio
//! 上下文（工具经 spawn_blocking 进来的阻塞线程）直接 `recv_timeout`，
//! 不新建 runtime。超时不是错误：广播 `QuestionResolved{timeout}` 并返回
//! `QuestionOutcome::Timeout`，工具侧回灌「按最佳判断继续」。超时带
//! [`QUESTION_TIMEOUT_GRACE_SECS`] 竞速宽限窗（同族三 broker 同款纪律）：
//! deadline 已过的瞬间 respond 可能仍在途，立即定案会把已接受的作答随
//! 通道关闭静默丢弃——宽限窗内条目留在册仍可作答，到点无作答才定案。
//!
//! （提问两形态）：同一 pending 通道承载两种作答形态
//! （[`Answer`] 枚举）——选项形态（`respond`）/ 表单形态（`respond_form`）。
//! 两形态互斥：选项卡收表单作答（或反之）诚实报错（请求留在 pending）。
//!
//! 载荷校验（respond 侧）：空选择 / 非候选选项 / 单选多项（选项形态）；
//! 未知键 / 必填空值 / select 非候选（表单形态）→ 诚实报错，请求留在
//! pending——用户修正后可重试（校验失败不摘卡不惊动等待方）。

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::mpsc;
use std::time::Duration;

use nemesis_types::agent::{AgentEvent, QuestionField, QuestionOutcome, QuestionRequest};

/// 超时竞速宽限窗（秒）。deadline 已过但 respond 可能仍在途（线程调度延迟
/// 下「recv_timeout 判超时 → 本线程恢复运行」窗口可达数百毫秒）——三个同族
/// broker（web_approval / channel_approval / credential_broker）都有
/// 「超时→宽限收在途裁决」臂，本类曾是唯一漏网（BUG-20261118-088）。宽限
/// 窗内条目留在册（仍可作答 = 仲裁态），到点无作答才定案 Timeout。
const QUESTION_TIMEOUT_GRACE_SECS: u64 = 2;

/// 用户作答载荷（两形态统一通道；ask 侧 match 还原成 QuestionOutcome）。
enum Answer {
    /// 选项形态：选中项原文（单选恰一项）。
    Selection(Vec<String>),
    /// 表单形态：键=字段 key，值=文本或选中项原文（可选空值已剔除）。
    Form(BTreeMap<String, String>),
    /// 循环干预阶梯：[`Self::cancel_pending_all`]（estop
    /// watcher）的强制了结形态——不是超时也不是用户作答。
    Cancelled,
}

/// 一条等待作答的提问：元数据（`question.pending` 列表用）+ 作答回传通道
/// （`question.respond`/`respond_form` 取出后 send）。
struct PendingEntry {
    question: String,
    options: Vec<String>,
    multi: bool,
    /// 表单字段；空 = 选项形态，非空 = 表单形态（两形态互斥）。
    fields: Vec<QuestionField>,
    timeout_secs: u64,
    chat_id: String,
    session_key: String,
    created_at: std::time::Instant,
    tx: mpsc::Sender<Answer>,
}

pub struct WebQuestionBroker {
    agent_event_tx: Option<tokio::sync::broadcast::Sender<AgentEvent>>,
    pending: Mutex<HashMap<String, PendingEntry>>,
}

impl WebQuestionBroker {
    pub fn new(agent_event_tx: Option<tokio::sync::broadcast::Sender<AgentEvent>>) -> Self {
        Self {
            agent_event_tx,
            pending: Mutex::new(HashMap::new()),
        }
    }

    /// 循环干预阶梯：急停挂钩——把全部 pending 提问以
    /// [`Answer::Cancelled`] 强制了结（等待方醒来 → 消费方按「停止」语义
    /// 处理；`broadcast_resolved("cancelled")` 让前端摘卡）。无超时终级卡
    /// 停在等答态会跨 estop 存续——estop watcher（gateway 装配处 spawn）
    /// 触发时调本方法，停车的 loop 醒来 → 下一次 dispatch 被 estop 冻结
    /// 拒绝 → 本轮诚实收尾。返回了结条数（0 = 无 pending，良性）。
    pub fn cancel_pending_all(&self, reason: &str) -> usize {
        let entries: Vec<(String, PendingEntry)> = match self.pending.lock() {
            Ok(mut map) => map.drain().collect(),
            Err(_) => return 0,
        };
        let n = entries.len();
        for (id, entry) in entries {
            let _ = entry.tx.send(Answer::Cancelled);
            self.broadcast_resolved(&id, "cancelled");
        }
        if n > 0 {
            tracing::warn!(
                "[WebQuestion] cancelled {} pending question(s): {}",
                n,
                reason
            );
        }
        n
    }

    /// 广播提问事件（无订阅者/通道关闭都是良性——提问等待不依赖广播）。
    fn broadcast_asked(&self, question_id: &str, entry: &PendingEntry) {
        if let Some(tx) = self.agent_event_tx.as_ref() {
            let _ = tx.send(AgentEvent::QuestionAsked {
                session_key: entry.session_key.clone(),
                chat_id: entry.chat_id.clone(),
                question_id: question_id.to_string(),
                question: entry.question.clone(),
                options: entry.options.clone(),
                multi: entry.multi,
                fields: entry.fields.clone(),
                timeout_secs: entry.timeout_secs,
            });
        }
    }

    /// 广播了结事件——所有前端窗口据此摘除本地提问卡。
    fn broadcast_resolved(&self, question_id: &str, decision: &str) {
        if let Some(tx) = self.agent_event_tx.as_ref() {
            let _ = tx.send(AgentEvent::QuestionResolved {
                question_id: question_id.to_string(),
                decision: decision.to_string(),
            });
        }
    }

    fn entry_json(question_id: &str, entry: &PendingEntry) -> serde_json::Value {
        serde_json::json!({
            "question_id": question_id,
            "question": entry.question,
            "options": entry.options,
            "multi": entry.multi,
            "fields": entry.fields,
            "timeout_secs": entry.timeout_secs,
            "chat_id": entry.chat_id,
            "session_key": entry.session_key,
            "age_secs": entry.created_at.elapsed().as_secs(),
        })
    }

    /// 锁守卫借用下校验表单作答并规约为最终回灌 map：键必须命中字段
    /// 定义；必填 trim 后非空；select 值 ∈ 该字段候选；text trim；
    /// 可选空值字段剔除。返回规约后的 map（不摘卡——摘卡在取出段）。
    fn validate_form_values(
        fields: &[QuestionField],
        values: &BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>, String> {
        let mut out = BTreeMap::new();
        for (k, v) in values {
            let field = fields
                .iter()
                .find(|f| &f.key == k)
                .ok_or_else(|| format!("unknown field: '{}'", k))?;
            let trimmed = v.trim();
            if trimmed.is_empty() {
                if field.required {
                    return Err(format!("field '{}' is required", field.key));
                }
                continue; // 可选空值字段剔除
            }
            if field.field_type == "select" && !field.options.iter().any(|o| o == trimmed) {
                return Err(format!(
                    "'{}' is not one of the offered options for field '{}'",
                    trimmed, field.key
                ));
            }
            out.insert(field.key.clone(), trimmed.to_string());
        }
        // 缺席的必填字段同样拒绝（前端只提交已填项也要带空串占位）。
        for f in fields {
            if f.required && !out.contains_key(&f.key) {
                return Err(format!("field '{}' is required", f.key));
            }
        }
        Ok(out)
    }
}

impl nemesis_types::agent::QuestionAsker for WebQuestionBroker {
    fn ask(&self, request: QuestionRequest) -> Result<QuestionOutcome, String> {
        // 免打扰（Part 2）：开关开 = 提问卡不广播不进
        // pending，直接超时语义返回——工具侧回灌「按最佳判断继续」，无人
        // 值守下 agent 全自主推进。
        // **bypass_auto_approve 绕过**（循环干预阶梯）：终级卡
        // （doom-loop escalation 停车问询）必须绕过本分支——任何自动化开关
        // 都压不掉它（烟雾报警器必须响，用户裁决第 5 点）。
        // security 关闭 = 审批体系整体缺席（approval_auto_state 在
        // handlers::security 模块内，随 feature 消失）→ 不可能有自动兜底，
        // 恒发卡。feature matrix 漏 gate 编译红 。
        #[cfg(feature = "security")]
        if !request.bypass_auto_approve
            && nemesis_web::handlers::security::approval_auto_state().is_some_and(|s| s.enabled())
        {
            tracing::info!(
                "[WebQuestion] auto-approve on: question {} skipped (timeout semantics)",
                request.question_id
            );
            return Ok(QuestionOutcome::Timeout);
        }
        let (tx, rx) = mpsc::channel::<Answer>();
        let entry = PendingEntry {
            question: request.question.clone(),
            options: request.options.clone(),
            multi: request.multi,
            fields: request.fields.clone(),
            timeout_secs: request.timeout_secs,
            chat_id: request.chat_id.clone(),
            session_key: request.session_key.clone(),
            created_at: std::time::Instant::now(),
            tx,
        };
        // **先入册、后广播**（channel_approval 同款先广播后挂表时，
        // 消费方收到事件立即 respond 查表落空报 unknown——高负载并行下
        // 请求线程被调度延迟卡在广播与入册之间，web_approval 同根因案例
        // 假红）。broadcast send 是同步非阻塞操作，持锁发送无死锁面。
        {
            let mut map = self
                .pending
                .lock()
                .map_err(|e| format!("pending map poisoned: {}", e))?;
            map.insert(request.question_id.clone(), entry);
            if let Some(registered) = map.get(request.question_id.as_str()) {
                self.broadcast_asked(&request.question_id, registered);
            }
        }

        // 阻塞等作答。工具侧已经 spawn_blocking（不占 worker），这里直接
        // recv；block_in_place 分支保留给直接在 async 上下文调用 ask 的
        // 形态（与审批同构）。
        // **timeout_secs == 0 = 永不超时**（循环干预阶梯终级卡专用语义，
        // ）：`rx.recv()` 无限等（**不是** `recv_timeout(0)`——那
        // 是立即返回）。唯一的了结路径 = 用户作答 / respond_stale 类重启
        // 补裁（本题无——提问 pending 纯内存、无重启 sweep，不存在自动
        // 拒绝面，`timeout_secs==0` 条目天然「永不自动拒绝」）/ estop 经
        // `cancel_pending_all` 强制了结（Cancelled）。
        let wait = || {
            if request.timeout_secs == 0 {
                rx.recv()
                    .map_err(|_| std::sync::mpsc::RecvTimeoutError::Disconnected)
            } else {
                rx.recv_timeout(Duration::from_secs(request.timeout_secs))
            }
        };
        let result = if tokio::runtime::Handle::try_current().is_ok() {
            tokio::task::block_in_place(wait)
        } else {
            wait()
        };

        // 超时竞速宽限（BUG-20261118-088）：deadline 已过 ≠ 没有人在途——
        // 「recv_timeout 判超时 → 本线程恢复运行」窗口内，respond 可能已完成
        // 校验+摘卡+send（或正卡在校验与摘卡之间）。立即定案会把已接受的
        // 作答随 rx drop 静默丢弃：respond 侧已广播 "answered" 且返回
        // Ok(true)，模型却拿到 Timeout 按「无人作答」继续——用户以为答案
        // 已送达，实际丢失。宽限窗内条目留在册（respond 照常
        // validate+remove+send，仍可作答 = 仲裁态，等价审批族的台账仲裁），
        // 到点无作答才合并回 Timeout 定案。timeout_secs==0 无限等路径无
        // deadline，天然不进本臂；宽限窗内 estop/cancel 会话级取消照常生效
        // （drain 条目 → Cancelled 送达 → 本臂收真实结局，比旧代码把竞态
        // 窗口的急停误报成 Timeout 更准）。
        let result = match result {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                match rx.recv_timeout(Duration::from_secs(QUESTION_TIMEOUT_GRACE_SECS)) {
                    Ok(answer) => Ok(answer),
                    // 宽限耗尽 = 定案（Disconnected 理论不可达——条目仍在
                    // 册 sender 存活；并入同臂无害）。
                    Err(_) => Err(std::sync::mpsc::RecvTimeoutError::Timeout),
                }
            }
            other => other,
        };

        // 无论结果如何都清 pending（超时/断开后迟到的 respond 诚实报 unknown）。
        if let Ok(mut map) = self.pending.lock() {
            map.remove(&request.question_id);
        }

        match result {
            Ok(Answer::Selection(selected)) => {
                tracing::info!(
                    "[WebQuestion] question {} answered ({} item(s))",
                    request.question_id,
                    selected.len()
                );
                // 已了结广播由 respond 侧负责（统一定义，同审批先例——
                // 这里再广播一次会发出重复 resolved 事件）。
                Ok(QuestionOutcome::Answered(selected))
            }
            Ok(Answer::Form(values)) => {
                tracing::info!(
                    "[WebQuestion] question {} answered (form, {} field(s))",
                    request.question_id,
                    values.len()
                );
                Ok(QuestionOutcome::AnsweredForm(values))
            }
            Ok(Answer::Cancelled) => {
                // 已了结广播（"cancelled"）由 cancel_pending_all 负责。
                tracing::warn!(
                    "[WebQuestion] question {} cancelled (emergency stop)",
                    request.question_id
                );
                Ok(QuestionOutcome::Cancelled)
            }
            Err(_) => {
                tracing::warn!(
                    "[WebQuestion] question {} timed out after {}s — model proceeds on best judgment",
                    request.question_id,
                    request.timeout_secs
                );
                self.broadcast_resolved(&request.question_id, "timeout");
                Ok(QuestionOutcome::Timeout)
            }
        }
    }

    fn cancel_session_questions(&self, session_key: &str, reason: &str) -> usize {
        // 项目 loop 停止挂点（BUG-20261218-008）：项目 loop 的 responder
        // 槽恒空，清理面经共享槽（QuestionAsker 形态）触达。实现体同
        // QuestionResponder 侧（cancel_session_questions_impl 单一实现）。
        Self::cancel_session_questions_impl(self, session_key, reason)
    }
}

impl nemesis_types::agent::QuestionResponder for WebQuestionBroker {
    fn respond(&self, question_id: &str, selected: Vec<String>) -> Result<bool, String> {
        // 先校验后取出：校验失败时请求留在 pending，用户修正后可重试。
        {
            let map = self
                .pending
                .lock()
                .map_err(|e| format!("pending map poisoned: {}", e))?;
            let entry = map
                .get(question_id)
                .ok_or_else(|| format!("unknown question: {}", question_id))?;
            if !entry.fields.is_empty() {
                return Err(
                    "this question expects form values (use question.respond with values)"
                        .to_string(),
                );
            }
            if selected.is_empty() {
                return Err("selection is empty".to_string());
            }
            if !entry.multi && selected.len() > 1 {
                return Err("this question allows a single choice only".to_string());
            }
            for s in &selected {
                if !entry.options.contains(s) {
                    return Err(format!("'{}' is not one of the offered options", s));
                }
            }
        }
        let entry = {
            let mut map = self
                .pending
                .lock()
                .map_err(|e| format!("pending map poisoned: {}", e))?;
            map.remove(question_id)
                .ok_or_else(|| format!("unknown question: {}", question_id))?
        };
        // 先到先得：remove 已把请求移出 pending，第二个 respond 天然 unknown。
        entry
            .tx
            .send(Answer::Selection(selected))
            .map_err(|_| "question waiter already gone".to_string())?;
        self.broadcast_resolved(question_id, "answered");
        Ok(true)
    }

    fn respond_form(
        &self,
        question_id: &str,
        values: &BTreeMap<String, String>,
    ) -> Result<bool, String> {
        // 先校验后取出（同 respond：校验失败请求留在 pending）；校验同时
        // 规约作答（trim / 可选空值剔除）——**下游拿规约后的 map**，不是
        // 原始载荷（工具回灌与审计所见一致）。
        let normalized = {
            let map = self
                .pending
                .lock()
                .map_err(|e| format!("pending map poisoned: {}", e))?;
            let entry = map
                .get(question_id)
                .ok_or_else(|| format!("unknown question: {}", question_id))?;
            if entry.fields.is_empty() {
                return Err(
                    "this question expects a selection (use question.respond with selected)"
                        .to_string(),
                );
            }
            Self::validate_form_values(&entry.fields, values)?
        };
        let entry = {
            let mut map = self
                .pending
                .lock()
                .map_err(|e| format!("pending map poisoned: {}", e))?;
            map.remove(question_id)
                .ok_or_else(|| format!("unknown question: {}", question_id))?
        };
        // 先到先得：remove 已把请求移出 pending，第二个 respond 天然 unknown。
        entry
            .tx
            .send(Answer::Form(normalized))
            .map_err(|_| "question waiter already gone".to_string())?;
        self.broadcast_resolved(question_id, "answered");
        Ok(true)
    }

    fn pending(&self) -> Vec<serde_json::Value> {
        match self.pending.lock() {
            Ok(map) => map.iter().map(|(id, e)| Self::entry_json(id, e)).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn cancel_session_questions(&self, session_key: &str, reason: &str) -> usize {
        // 会话级取消（Phase 5 A3）：只了结 session_key 匹配的条目，
        // 其余会话 pending 原样保留（与 cancel_pending_all 的全局 drain
        // 互补）。真实实现在 inherent 方法（trait 方法体内借用与
        // MutexGuard 生命周期纠缠，拆出去拿干净作用域）。
        Self::cancel_session_questions_impl(self, session_key, reason)
    }

    fn cancel_pending_all(&self, reason: &str) -> usize {
        // 主 loop 停止挂点（BUG-20261218-008）：estop watcher 直调固有
        // 同名方法，本 trait 覆写供 adapter stop 经 responder 槽调用。
        // self 调用按方法解析固有优先于 trait，委派固有实现无递归。
        self.cancel_pending_all(reason)
    }
}

impl WebQuestionBroker {
    /// `cancel_session_questions` 的实现体：摘除 session_key 匹配的全部
    /// pending 条目（逐条 .send(Cancelled) + broadcast resolved 让前端
    /// 摘卡），锁外投递（与 cancel_pending_all 同纪律）。返回了结条数。
    fn cancel_session_questions_impl(&self, session_key: &str, reason: &str) -> usize {
        let mut entries: Vec<(String, PendingEntry)> = Vec::new();
        match self.pending.lock() {
            Ok(mut map) => {
                let keys: Vec<String> = map
                    .iter()
                    .filter(|(_, e)| e.session_key == session_key)
                    .map(|(id, _)| id.clone())
                    .collect();
                for id in keys {
                    if let Some(e) = map.remove(&id) {
                        entries.push((id, e));
                    }
                }
            }
            Err(_) => return 0,
        }
        let n = entries.len();
        for (id, entry) in entries {
            let _ = entry.tx.send(Answer::Cancelled);
            self.broadcast_resolved(&id, "cancelled");
        }
        if n > 0 {
            tracing::warn!(
                "[WebQuestion] cancelled {} pending question(s) for session {}: {}",
                n,
                session_key,
                reason
            );
        }
        n
    }
}

#[cfg(test)]
mod tests;
