//! Agent-related types.

use serde::{Deserialize, Serialize};

/// Unique session key for agent conversations.
#[derive(Debug, Clone, Serialize, Deserialize, Hash, PartialEq, Eq)]
pub struct SessionKey(pub String);

impl SessionKey {
    pub fn new(channel: &str, chat_id: &str) -> Self {
        Self(format!("{}:{}", channel, chat_id))
    }
}

/// Agent configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConfig {
    pub max_iterations: u32,
    pub max_context_tokens: usize,
    pub system_prompt: Option<String>,
    pub temperature: f64,
    pub top_p: f64,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_iterations: 60,
            max_context_tokens: 128000,
            system_prompt: None,
            temperature: 0.7,
            top_p: 1.0,
        }
    }
}

/// Agent session state.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSession {
    pub session_key: SessionKey,
    pub channel: String,
    pub chat_id: String,
    pub messages: Vec<AgentMessage>,
    pub created_at: String,
    pub updated_at: String,
}

/// Agent message in a conversation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentMessage {
    pub role: MessageRole,
    pub content: String,
    pub tool_calls: Option<Vec<ToolCall>>,
    pub tool_call_id: Option<String>,
}

/// Message role in a conversation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum MessageRole {
    System,
    User,
    Assistant,
    Tool,
}

/// Tool call from the assistant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// Tool result from tool execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool_call_id: String,
    pub content: String,
    pub is_error: bool,
}

/// Agent 内部事件（devtool-upgrade）：工具生命周期事件的跨 crate 传输形态。
///
/// 由 `nemesis-agent` 的 ToolEventHook 在工具调度前后发布（tokio broadcast），
/// `nemesis-web` 订阅后路由到 Dashboard WS push + EventHub（SSE 备用）。
/// 预览字段一律截断（args 200 字符 / result 1KB），防止大输出撑爆前端。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data")]
pub enum AgentEvent {
    /// 工具开始执行（安全闸通过、around 链进入前）。
    ToolStarted {
        session_key: String,
        chat_id: String,
        call_id: String,
        tool: String,
        /// 工具 args 的 JSON 序列化预览（≤200 字符）。
        args_preview: String,
    },
    /// 工具执行结束（含失败）。
    ToolFinished {
        session_key: String,
        chat_id: String,
        call_id: String,
        tool: String,
        duration_ms: u64,
        /// ok 判定沿用 Forge 启发式：非 "Tool error:" 开头且不含 "SECURITY BLOCKED"。
        ok: bool,
        /// 工具结果预览（≤1KB）。
        result_preview: String,
    },
    /// Todo 更新事件（预留 → 落地：todowrite 写入成功后发布，
    /// 载荷是全量清单——前端收到即可渲染，无需二次拉取）。
    TodoUpdated {
        session_key: String,
        chat_id: String,
        /// 全量替换后的 todo 清单。
        todos: Vec<TodoItem>,
    },
    /// plan/build 模式切换事件（devtool-upgrade）。`mode` 取
    /// `AgentMode::as_str`（`"plan"` / `"build"`）。切换入口（/plan /build
    /// slash、WSAPI `chat.set_mode`）在翻转后发布；前端据此刷新徽标。
    ModeChanged {
        session_key: String,
        chat_id: String,
        mode: String,
    },
    /// 中间轮正文：LLM 循环里带工具调用的中间轮，其正文
    /// （模型的过程叙述，如「先查看配置文件再修改」）此前只进 history——
    /// web 前端只见工具卡与最终回复，过程叙述完全不可见。发布后经 web pump
    /// 默认路径走 tool_event 通道（注入 session_id + record_tool 入环），
    /// 前端执行中展开显示、最终回复落地时折叠挂载；入环后切页/重连的
    /// sync 回放自动恢复。
    RoundText {
        session_key: String,
        chat_id: String,
        /// 该轮正文（完整不截断——与最终回复同地位的用户可读文本）。
        content: String,
        /// 该轮思考链（Provider 层归一后的 reasoning_content；旧序列化
        /// /旧环帧缺省为空——serde default 兼容，kind 不变，空则不序列化）。
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reasoning: String,
    },
    /// 审批请求事件（devtool-upgrade）。安全 auditor 命中
    /// require_approval 时由 WebApprovalManager 发布；web pump 转 SSE
    /// `approval-requested` 全局广播，前端 ApprovalCard 渲染审批卡。
    /// `request_id` 是 auditor 生成的请求 ID（WSAPI `approval.respond`
    /// 用它路由回等待中的 `request_approval_sync` 调用）。
    ApprovalRequested {
        session_key: String,
        chat_id: String,
        request_id: String,
        /// 操作类型（`req.op_type`，如 `process_exec`）。
        operation: String,
        /// 操作目标（路径/命令等）。
        target: String,
        /// 风险级别字符串（`LOW`/`MEDIUM`/`HIGH`/`CRITICAL`）。
        risk_level: String,
        /// 触发审批的规则原因。
        reason: String,
        /// auditor 侧等待窗口（秒）——前端倒计时与之对齐，超时自动 deny。
        timeout_secs: u64,
        /// 「总是允许」将写入的规则 pattern（exec 类= 归约前缀，
        /// 其余=完整 target；前端按钮回显确认串）。空串=不适用（如空
        /// target / run_script 无 target 提取）。
        pattern: String,
        /// 行动代理授权卡自解释三字段（感知层）：
        /// why=为什么要人工确认（force/connector 声明原文）；impact=影响
        /// 面（操作会碰什么）；reject_note=拒绝后果。展示层程序化派生
        /// （web_approval::approval_card_fields 统一定义），serde default
        /// 兼容旧事件流。
        #[serde(default)]
        why: Option<String>,
        #[serde(default)]
        impact: Option<String>,
        #[serde(default)]
        reject_note: Option<String>,
        /// 审批卡 diff 预览：将要发生的变化（unified diff
        /// 或命令现场文本），挂起点生成（args 只在那里可）。None = 不适用
        /// （args 缺失/非白名单形态/读盘失败且无新内容）——卡片无预览区，
        /// 旧事件流零破坏。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview: Option<String>,
        /// 渲染提示：`"diff"` = 按 unified diff 行首字符染色；`"text"` =
        /// 等宽纯文本。随 preview 缺省。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_format: Option<String>,
        /// 并行批审批聚合（第三层）：同一并行工具批内
        /// N 个 ask 共享的批号（`batch-{uuid}`，`tool_defs` 批调度生成）。
        /// Some = 前端按批聚卡（一张卡列 N 项 + 全部允许/全部拒绝，
        /// WSAPI `approval.respond_batch` 一次裁决全批）；None = 串行路径
        /// 单卡（行为不变）。serde default + skip 兼容旧事件流；空批号
        /// （limits/凭据等无批上下文的卡）同样落 None 不进聚合。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        batch_id: Option<String>,
    },
    /// 审批已裁决事件（devtool-upgrade）。任一前端 respond 成功
    /// 或服务端超时自动 deny 后由 WebApprovalManager 发布；web pump 转 SSE
    /// `approval-resolved` 全局广播——所有窗口（桌面 WebView + 外部浏览器）
    /// 据此摘除本地审批卡，竞速败方不再挂到倒计时结束。
    ApprovalResolved {
        /// 与 [`AgentEvent::ApprovalRequested`] 的 request_id 对应。
        request_id: String,
        /// 裁决结果：`approved`（有人批准）/ `denied`（有人拒绝）/
        /// `timeout`（服务端超时自动拒绝）。
        decision: String,
    },
    /// 结构化提问事件（devtool-upgrade）。agent 的 `question`
    /// 工具发起提问时由 WebQuestionBroker 发布；web pump 转 SSE
    /// `question-asked` 全局广播，前端 QuestionCard 渲染选项卡（单选
    /// radio / 多选 checkbox / 单选超 6 项下拉收纳）或表单（`fields`
    /// 非空 = 表单形态，多字段一次收集）。`question_id` 由工具侧生成
    /// （进程内自增），WSAPI `question.respond` 用它路由回等待中的
    /// `ask` 调用。
    QuestionAsked {
        session_key: String,
        chat_id: String,
        question_id: String,
        /// 提问正文（工具 args 的 `question` 字段）。
        question: String,
        /// 候选选项（工具 args 的 `options`，≥2 项；表单形态为空）。
        options: Vec<String>,
        /// `true` = 用户可多选（checkbox）；`false` = 单选（radio/下拉）。
        multi: bool,
        /// 表单字段；空 = 选项形态。前端按字段渲染
        /// text 输入框 / select 下拉，作答经 `respond` 的 `values` 送回。
        fields: Vec<QuestionField>,
        /// 等待窗口（秒）——前端倒计时与之对齐，超时工具侧收到
        /// Timeout 结局并按最佳判断继续。
        timeout_secs: u64,
    },
    /// 提问已了结事件（devtool-upgrade）。任一前端 respond
    /// 成功或等待超时后由 WebQuestionBroker 发布；web pump 转 SSE
    /// `question-resolved` 全局广播——所有窗口据此摘除本地提问卡
    /// （与 approval-resolved 同语义）。
    QuestionResolved {
        /// 与 [`AgentEvent::QuestionAsked`] 的 question_id 对应。
        question_id: String,
        /// 了结方式：`answered`（有人作答）/ `timeout`（超时无人答）。
        decision: String,
    },
    /// 会话物化事件（SB）。某会话的 jsonl **首行落盘**后发布
    /// （正常轮 user 行 / 集群续行 / workflow_chat 三条物化路径）；web pump
    /// 转 SSE `session.created` + WS push，前端据此 force 刷新会话列表
    /// （修「隐式会话不进侧栏，须手动刷新」）。data.session_id 为裸 sid。
    SessionCreated {
        /// 会话键推导出的裸 session id（`agent:main:session:{sid}` 剥前缀；
        /// 其他命名空间取 sanitize 后形态）。
        session_id: String,
        /// 完整会话键（web 层判别命名空间用）。
        session_key: String,
    },
    /// 客户端委派回执落会话事件（委派 UX）。`client_spawn` 在
    /// 委派回复（或失败注记）持久化进父会话 chat_log **之后**发布；web
    /// pump 转 WS push `subagent_reply` 定向父会话房间，前端据此
    /// resyncFromLog 把落盘行刷进视图——委派弹窗 fire-and-forget 化的
    /// 完成信号（弹窗发出即关，回复以 chat_log 为权威源，本事件只带摘要
    /// 不重复载荷）。session_key 为父会话键；chat_id 为发起连接级房间
    /// id（投递路由锚）。
    SubagentReplyLanded {
        /// 父会话完整键。
        session_key: String,
        /// 发起连接级房间 id（`web:{连接id}`，SessionManager send_queue
        /// 的键——事件泵剥前缀查房间表投递；会话级 id 查不到房间 = 帧静默
        /// 丢弃）。
        chat_id: String,
        /// 子代理注册表条目 id（`subagent:{uuid}`，抽屉深链用）。
        subagent_id: String,
        /// 终态：`done` / `failed`。
        status: String,
        /// 回复/失败摘录（≤500 字符，toast 展示用；全文在 chat_log）。
        summary: String,
    },
    /// Canvas widget 打开事件。agent 终答里检出**全部合法**的
    /// ```canvas fenced 块后逐块发布（同一回复多块时 `index` 递增）；web
    /// pump 转 SSE `canvas.open`（内层 data 展平 + session_id 注入），
    /// 前端 CanvasPanel 以 iframe `sandbox="allow-scripts"` + 严格 CSP 的
    /// srcdoc 渲染（v1 完全无网络）。`html` 载荷完整不截断；语法预检不过
    /// 的块不发布（错误回灌模型自纠，见 nemesis-agent canvas 模块）。
    CanvasOpen {
        session_key: String,
        chat_id: String,
        /// canvas 块内容原文（HTML 文档或片段，前端经 iframe srcdoc 注入）。
        html: String,
        /// 同一回复内的块序号（0 起）——前端按 (session_id, index) 幂等 upsert。
        index: usize,
    },
    /// （2026-10-13 机会项） 交付物登记事件。`present_files` 工具登记的
    /// 交付物随 assistant 行落盘（chat_log 权威源）后发布；web pump 转 SSE
    /// `deliverables` + WS push `deliverables`（不入 chat_event_log 环——
    /// 历史映射是权威恢复源，环内重放只会重复），前端缓冲挂到即将落地的
    /// assistant 回复卡。agent_event_tx 未装配（CLI / B 端 worker）不发布。
    DeliverablesRegistered {
        session_key: String,
        chat_id: String,
        /// 本 turn 的交付物清单（已按 path 去重；title/note 取最后登记）。
        files: Vec<PresentedFile>,
    },
    /// （2026-10-13 内部专项 T3） provider 流式输出事件。主 turn 的 LLM
    /// 调用经流式 lane（provider 支持 `chat_stream` 且 `agents.provider_
    /// stream_events` 开启）时按增量发布；web pump 转 SSE `provider_stream_
    /// event` + WS push——**易逝事件**（EventHub `publish_ephemeral`：不盖
    /// seq、不入补拉环——断线重放半截流无意义且会冲刷 1000 帧环）。载荷
    /// **零内容体**原则上不成立（本事件即内容流），但出站前照常过出站凭据
    /// 复扫；`phase`：`start`（首增量前）/ `delta`（增量合并窗）/ `end`
    /// （调用收尾）/ `error`（调用失败，`text`=诊断）。
    ProviderStream {
        session_key: String,
        chat_id: String,
        /// 事件序号（单次 LLM 调用流内 0 起单调；重试产生新流时从新流
        /// 起点重开——前端以 `start` 帧重置本地缓冲）。
        seq: u64,
        phase: String,
        /// 增量文本（合并窗聚合）或 end/error 阶段的诊断文本。
        text: String,
        /// 发起调用的模型别名。
        model: String,
        /// 自流开始的墙钟（毫秒）——end/error 阶段携带。
        elapsed_ms: Option<u64>,
    },
    /// 凭据索要卡事件（2026-10-18 凭据 vault §7）：工具槽位 / 模型
    /// API key 缺凭据时由 WebCredentialBroker 发布；web pump 转 SSE
    /// `credential-requested` 全局广播，前端凭据卡渲染（key_name + reason
    /// 与倒计时）。**全局卡**：无会话字段（凭据是进程级资产，同
    /// ApprovalResolved 的全局语义）。`request_id` 由 broker 生成，WSAPI
    /// `credential.respond` 用它路由回等待中的 `request_credential` 调用。
    /// **凭据值绝不进事件**——载荷只有元数据，值只走用户→WSAPI→broker
    /// 落 vault 的单向链，broker 内存零驻留。
    CredentialRequested {
        request_id: String,
        /// 凭据所属服务描述（如 `connector/<id>` 或 `model:<alias>`）。
        service: String,
        /// vault 别名（bare，无 `vault:` 前缀）——卡片说明的写入目标。
        key_name: String,
        /// 为什么需要（401 原文摘要 / 槽位缺失原因）。
        reason: String,
        /// 等待窗口（秒）——前端倒计时与之对齐，超时自动放弃（调用方
        /// 走原错误路径，不是错误）。
        timeout_secs: u64,
    },
    /// 凭据已了结事件。respond 落 vault 成功、用户拒绝或超时后由
    /// broker 发布；web pump 转 SSE `credential-resolved`——所有窗口据此
    /// 摘除本地凭据卡（与 approval-resolved 同语义）。
    CredentialResolved {
        /// 与 [`AgentEvent::CredentialRequested`] 的 request_id 对应。
        request_id: String,
        /// 了结方式：`stored`（已落 vault，调用方原地重解析续行）/
        /// `denied`（用户拒绝）/ `timeout`（超时无人提交）。
        decision: String,
    },
    /// exec 执行中输出流事件（2026-11-08 子进程实时输出与完成唤醒）：
    /// `exec` 工具的 stdout/stderr 排水任务旁挂节流 tee（300ms 窗）发布；
    /// web pump 走**默认 tool_event 通用路径**（session_id 注入 + 落环 +
    /// WS push + SSE），前端把 `tail` 挂到本会话最后一个 running 的 exec
    /// 行实时渲染——执行中可见中间输出（行业对照 openclaw/gemini-cli/codex
    /// 三家同形态）。`call_id` 置空：工具层拿不到 dispatch 的 call_id
    /// （ToolEventHook 层私有），前端按「会话内最后一个 running exec」
    /// 归属；并行执行时归最新启动行（v1 简化）。`tail` 是**替换式**尾窗
    /// （最近 ≤2048 字符，非增量 append）；`total_bytes` 是进程累计产出
    /// 字节数（节流窗之间被丢弃的中间字节不补发，全文以工具返回值为权威）。
    ToolOutput {
        session_key: String,
        chat_id: String,
        /// 恒空串（见上注——dispatch call_id 工具层不可见）。
        call_id: String,
        tool: String,
        /// 替换式输出尾窗（lossy utf8，≤2048 字符）。
        tail: String,
        /// 进程累计产出字节数（单调）。
        total_bytes: u64,
    },
    /// 专家无匹配自动降级事件（2026-11-13 专家总开关与降级）。spawn 点名
    /// 专家不存在/停用且降级策略激活 + notify 开时发布；web pump 转 SSE
    /// `expert-degraded` 全局广播，前端 toast 提示。`reason` 是原始
    /// resolve 错误文本（unknown/disabled 文案区分在 ExpertsStore 侧），
    /// 截断 ≤300 字符。
    ExpertDegraded {
        session_key: String,
        chat_id: String,
        /// 模型点名的专家名（原样，未归一）。
        requested: String,
        /// 降级原因（resolve 错误原文）。
        reason: String,
    },
    /// 系统注入行落盘事件（2026-11-19）：`sender_id=="system"` 的注入
    /// 消息（hook 提示词注入 / cron tick / 后台唤醒）chat_log user 行
    /// 落盘后发布——web pump 转 `chat.receive` 帧（role=user +
    /// system_notice + seq 入环），前端实时渲染系统通知条（修「注入
    /// 通知重开面板才可见」）。真人消息不发（WS chat.send 入站臂已有
    /// 环行回声，双发会重复显示）。
    SystemNotice {
        session_key: String,
        chat_id: String,
        /// 注入行原文（与 chat_log 落盘行同 content——@未展开的原始文本）。
        content: String,
        /// 通知类别（`system_notice_of` 推导值；前端历史行 system_notice
        /// 键同源）。
        kind: String,
        /// cron 行的任务 id（非 cron 注入 = None）。前端据此渲染
        /// 「定时任务」标签与 ⏰ 图标（历史行 cron_job_id 同源）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cron_job_id: Option<String>,
    },
    /// （2026-12-04） LLM 请求发起只读观测事件（WASM observer 通道）。
    ///
    /// 主 loop 每次向 LLM 发起逻辑请求前（`run_loop.rs` 首呼与 `recovery.rs`
    /// post-hook 重呼）与集群续行每迭代（`loop_continuation.rs`，
    /// BUG-20261208-068 穿线补全）经 `agent_event_tx` 广播。严守「零内容体」
    /// 纪律：仅携带结构化元数据（会话键/模型名/消息条数/工具个数/1-based
    /// 轮次），不含任何消息正文、prompt、工具 schema 或凭据。
    ///
    /// **已知限制（BUG-20261208-068 臂 B，诚实收窄）**：压缩 aux 调用
    /// （`loop/compact.rs` standalone summarizer）**不广播**本事件——该路径
    /// 只发 legacy `ObserverEvent::LlmRequest`。原「与
    /// `ObserverEvent::LlmRequest` 1:1 对齐」声称由此收窄为「turn 路径 +
    /// 续行路径对齐」，压缩维护调用是否属插件关注面待真实需求再评估。
    ///
    /// 消费面：仅 `nemesis-plugins-wasm::observer` 投影为 `type: "llm_request"`
    /// 投给 WASM 观察者插件；web 事件泵显式 `continue` 忽略（不入
    /// `chat_event_log` 环、不推 WS/SSE，不污染前端会话流）。
    LlmRequestStarted {
        session_key: String,
        chat_id: String,
        /// 本次实际请求的模型别名（`effective_model`，含 detached 覆盖）。
        model: String,
        /// 发送给 LLM 的消息条数。
        message_count: usize,
        /// 本次附带的工具定义个数。
        tool_count: usize,
        /// 本 turn 内 1-based 轮次（与 `ObserverEvent::LlmRequest.round` 同源）。
        round: u32,
    },
    /// 会话忙/闲翻转（2026-12-10 会话列表实时状态显示）：turn 准入
    /// （`try_acquire_session` 成功置 busy=true）发 `busy: true`，回合
    /// 收尾释放（`release_session` 无排队摘除条目）发 `busy: false`——
    /// 发布点只在状态转移函数内部，所有准入路径（web/IM/集群回调/
    /// 后台任务）与 panic-Drop 释放自动覆盖，无遗漏面。
    ///
    /// 消费面：web pump 专臂转 SSE `session_busy`（全局广播）+ WS push
    /// 定向房间；**不入 `chat_event_log` 环**（瞬态态不入回放，防旧环帧
    /// 重放出过期状态——重连基线走 `sessions.status` 快照重播种）。
    /// `chat_id` 在转移函数处不可得恒空串（路由靠 `session_key` 注入
    /// `dashboard_session_id`）；`agent_event_tx` 未装配（CLI / B 端
    /// worker）= 不发布，no-op。
    SessionBusyChanged {
        session_key: String,
        chat_id: String,
        /// true = turn 准入（会话进入执行中）；false = 回合收尾释放。
        busy: bool,
    },
}

/// H1（devtool-upgrade 阶段 2）：单条 todo（todowrite 全量提交语义）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub content: String,
    pub status: TodoStatus,
}

/// Todo 状态（serde 小写蛇形：`pending` / `in_progress` / `completed`，
/// 与 todowrite 工具 schema 的 enum 一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

/// （2026-10-13 机会项） `present_files` 工具登记的**交付物**——agent
/// 认为本 turn 的用户应该去看的产物文件（报告/图/导出物）。单一真相源在
/// nemesis-types（`AgentEvent::DeliverablesRegistered` 载荷 + nemesis-agent
/// chat_log 的 `deliverables` 字段共用，两处 serde 形态天然一致）；路径
/// 引用不落字节（与 images 同语义）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PresentedFile {
    /// 交付物路径（工具侧相对 workspace 根登记，存在性已验）。
    pub path: String,
    /// 展示标题（缺省 = 文件名）。
    #[serde(default)]
    pub title: String,
    /// 一句话说明（缺省 = 空串，前端隐藏）。
    #[serde(default)]
    pub note: String,
}

impl AgentEvent {
    /// 该事件关联的 chat_id（web pump 按 `web:` 前缀路由到 session）。
    pub fn chat_id(&self) -> &str {
        match self {
            AgentEvent::ToolStarted { chat_id, .. }
            | AgentEvent::ToolFinished { chat_id, .. }
            | AgentEvent::TodoUpdated { chat_id, .. }
            | AgentEvent::ModeChanged { chat_id, .. }
            | AgentEvent::RoundText { chat_id, .. }
            | AgentEvent::ApprovalRequested { chat_id, .. }
            // 提问有会话上下文（工具从 RequestContext 取），随事件透传。
            | AgentEvent::QuestionAsked { chat_id, .. } => chat_id,
            // canvas 事件带发起会话的 chat_id。
            // provider 流事件同样绑定发起会话。
            AgentEvent::CanvasOpen { chat_id, .. }
            | AgentEvent::ProviderStream { chat_id, .. } => chat_id,
            // 交付物登记绑定发起会话。
            AgentEvent::DeliverablesRegistered { chat_id, .. } => chat_id,
            // 审批不属单一会话（auditor 无 session 上下文，同 ApprovalRequested）。
            // 提问了结事件同理只带 id（全局广播）。
            AgentEvent::ApprovalResolved { .. }
            | AgentEvent::QuestionResolved { .. }
            // 凭据卡是进程级全局卡（同审批了结的全局广播语义）。
            | AgentEvent::CredentialRequested { .. }
            | AgentEvent::CredentialResolved { .. }
            // 会话物化事件带裸 id 但无 chat 目标（全局广播语义）。
            | AgentEvent::SessionCreated { .. } => "",
            // 委派回执绑定父会话（pump 专用臂定向推房间，不经默认路径）。
            AgentEvent::SubagentReplyLanded { chat_id, .. } => chat_id,
            // exec 执行中输出流绑定发起会话（走默认 tool_event 通用路径）。
            AgentEvent::ToolOutput { chat_id, .. } => chat_id,
            // 专家降级事件绑定发起会话（spawn 所在会话）。
            AgentEvent::ExpertDegraded { chat_id, .. } => chat_id,
            // 系统注入行绑定注入会话（web pump 转 receive 帧定向房间）。
            AgentEvent::SystemNotice { chat_id, .. } => chat_id,
            // LLM 请求发起只读观测事件绑定发起会话。
            AgentEvent::LlmRequestStarted { chat_id, .. } => chat_id,
            // 忙/闲翻转在状态转移函数处发（转移函数只持 session_key），
            // chat_id 恒空串；路由靠 session_key 注入 dashboard 身份。
            AgentEvent::SessionBusyChanged { chat_id, .. } => chat_id,
        }
    }

    /// 该事件关联的 agent session_key（如 `agent:main:session:{sid}`）。
    /// 末段即发起任务的 web 会话 id（`handle_chat_send` 把前端 session_id
    /// 放 metadata，loop 派生 session_key）——web pump 据此把会话 id 注入
    /// WS push 帧，前端按当前会话精确过滤（2026-09-20 BUG-A）。
    /// 审批/提问了结等全局事件无会话上下文，返回 `None`。
    pub fn session_key(&self) -> Option<&str> {
        match self {
            AgentEvent::ToolStarted { session_key, .. }
            | AgentEvent::ToolFinished { session_key, .. }
            | AgentEvent::TodoUpdated { session_key, .. }
            | AgentEvent::ModeChanged { session_key, .. }
            | AgentEvent::RoundText { session_key, .. }
            | AgentEvent::ApprovalRequested { session_key, .. }
            | AgentEvent::QuestionAsked { session_key, .. }
            | AgentEvent::SessionCreated { session_key, .. }
            | AgentEvent::CanvasOpen { session_key, .. }
            | AgentEvent::ProviderStream { session_key, .. }
            | AgentEvent::DeliverablesRegistered { session_key, .. }
            // 委派回执绑父会话。
            | AgentEvent::SubagentReplyLanded { session_key, .. } => Some(session_key),
            AgentEvent::ApprovalResolved { .. } | AgentEvent::QuestionResolved { .. } => None,
            // 凭据卡是进程级全局卡，无会话上下文。
            AgentEvent::CredentialRequested { .. } | AgentEvent::CredentialResolved { .. } => None,
            // exec 执行中输出流绑发起会话。
            AgentEvent::ToolOutput { session_key, .. } => Some(session_key),
            // 专家降级事件绑发起会话。
            AgentEvent::ExpertDegraded { session_key, .. } => Some(session_key),
            // 系统注入行绑注入会话。
            AgentEvent::SystemNotice { session_key, .. } => Some(session_key),
            // LLM 请求发起只读观测事件绑发起会话。
            AgentEvent::LlmRequestStarted { session_key, .. } => Some(session_key),
            // 忙/闲翻转绑转移中的会话。
            AgentEvent::SessionBusyChanged { session_key, .. } => Some(session_key),
        }
    }

    /// 事件 kind 标签（日志/路由用）。
    pub fn kind(&self) -> &'static str {
        match self {
            AgentEvent::ToolStarted { .. } => "ToolStarted",
            AgentEvent::ToolFinished { .. } => "ToolFinished",
            AgentEvent::TodoUpdated { .. } => "TodoUpdated",
            AgentEvent::ModeChanged { .. } => "ModeChanged",
            AgentEvent::RoundText { .. } => "RoundText",
            AgentEvent::ApprovalRequested { .. } => "ApprovalRequested",
            AgentEvent::ApprovalResolved { .. } => "ApprovalResolved",
            AgentEvent::QuestionAsked { .. } => "QuestionAsked",
            AgentEvent::QuestionResolved { .. } => "QuestionResolved",
            AgentEvent::SessionCreated { .. } => "SessionCreated",
            AgentEvent::SubagentReplyLanded { .. } => "SubagentReplyLanded",
            AgentEvent::CanvasOpen { .. } => "CanvasOpen",
            AgentEvent::ProviderStream { .. } => "ProviderStream",
            AgentEvent::DeliverablesRegistered { .. } => "DeliverablesRegistered",
            AgentEvent::CredentialRequested { .. } => "CredentialRequested",
            AgentEvent::CredentialResolved { .. } => "CredentialResolved",
            AgentEvent::ToolOutput { .. } => "ToolOutput",
            AgentEvent::ExpertDegraded { .. } => "ExpertDegraded",
            AgentEvent::SystemNotice { .. } => "SystemNotice",
            AgentEvent::LlmRequestStarted { .. } => "LlmRequestStarted",
            AgentEvent::SessionBusyChanged { .. } => "SessionBusyChanged",
        }
    }
}

/// 审批响应端 trait（devtool-upgrade 阶段 5）。
///
/// 与 `nemesis_security::auditor::ApprovalManager`（auditor → manager 方向，
/// 同步阻塞等结果）互补：本 trait 是 WSAPI → manager 方向——dashboard 审批卡
/// 经 `approval.respond` / `approval.pending` 把用户裁决送回等待中的
/// `request_approval_sync` 调用。放在 nemesis-types 让 nemesis-web 无需依赖
/// nemesis-security 即可触达（AppState 走 agent_loop 槽）。
pub trait ApprovalResponder: Send + Sync {
    /// 对一次审批请求送出裁决。返回 `Ok(true/false)`=该裁决生效（先到先得）；
    /// `Err`=请求不存在（已超时清理、已裁决过、或 manager 未装配）。
    /// `always`=批准并记住（F3：写入「总是允许」规则表，同 pattern 之后
    /// 自动放行；仅 approved=true 且层级安全门放行时生效，否则忽略）。
    /// `task_scope`（任务粒度回收）=`always` 的作用域变体：规则只对
    /// 本会话生效（scope 由服务端从 pending 条目 session_key 派生，客户端
    /// 只送旗标——无信任面）；与 `always` 同设时 task_scope 胜（更窄作用域
    /// = 更安全方向）。仅 approved=true 且层级安全门放行时生效。session_key
    /// 为空的条目降级为全局规则（无会话可挂）。
    /// `note`=拒绝备注（F6：approved=false 时随裁决送达，auditor 拼进拒绝
    /// 消息回灌给模型——「User rejected ...: {note}」；approved=true 时忽略）。
    fn respond(
        &self,
        request_id: &str,
        approved: bool,
        always: bool,
        task_scope: bool,
        note: Option<String>,
    ) -> Result<bool, String>;

    /// 当前等待裁决的审批请求元数据列表（前端刷新/恢复用）。
    fn pending(&self) -> Vec<serde_json::Value>;

    /// （2026-11-01） 终局清理：关闭**全部**未决卡（estop 触发 / agent
    /// loop 停止）。每张卡效果恒等于拒绝（清理绝不产生批准）+ 审计留痕。
    /// 返回关闭数。默认空实现 = 既有实现（IM 卡 / 测试 stub）零改动。
    fn resolve_orphans(&self, _reason: &str) -> usize {
        0
    }

    /// 终局清理（定向版）：只关闭指定会话的未决卡（会话 clear）。
    /// session_key 为空的卡不命中（空键卡只在全量清理时关闭）。
    fn resolve_orphans_for_session(&self, _session_key: &str, _reason: &str) -> usize {
        0
    }

    /// 并行批审批聚合（BUG-A 第三层，2026-11-05）：对批号下**全部**未决卡
    /// 送同一裁决（Dashboard 聚合卡「全部允许 / 全部拒绝」）。返回
    /// `Ok({responded, skipped, responded_ids})` 摘要（responded=裁决生效数；
    /// skipped=竞速败方——respond/超时已先裁决，记账让位不计入；
    /// responded_ids=裁决生效卡的 request_id 清单，供装饰器逐卡上行摘
    /// master 同步卡）；`Err`=批号下没有未决卡、批号为空、或 manager 不
    /// 支持批量裁决（默认实现，IM 卡 / 测试 stub 零改动）。`always`/
    /// `task_scope`/`note` 语义同 [`Self::respond`]（逐卡生效；不可记忆项
    /// warn 不 fail；task_scope 按各卡自己的 session_key 逐卡派生作用域）。
    fn respond_batch(
        &self,
        _batch_id: &str,
        _approved: bool,
        _always: bool,
        _task_scope: bool,
        _note: Option<String>,
    ) -> Result<serde_json::Value, String> {
        Err("batch respond not supported".to_string())
    }
}

/// （提问两形态） 表单字段定义（question 工具 form 形态的单个字段）。
/// 序列化形态对齐工具 schema（`type` 键）与前端渲染需求。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionField {
    /// 回答键名（object 回灌的 key；一次提问内唯一，非空）。
    pub key: String,
    /// 展示标签（非空）。
    pub label: String,
    /// 字段类型：`"text"` = 单行文本输入；`"select"` = 从 `options` 单选。
    /// 值域在工具侧解析时白名单校验（其他值诚实拒绝）。
    #[serde(rename = "type")]
    pub field_type: String,
    /// `true` = 必填（作答校验非空）；缺省 false。
    #[serde(default)]
    pub required: bool,
    /// `select` 字段的候选（2-6 项非空）；`text` 字段为空向量。
    #[serde(default)]
    pub options: Vec<String>,
}

/// （devtool-upgrade 阶段 5） 单次结构化提问请求（question 工具 →
/// broker 方向的载荷）。`question_id` 由工具侧生成（进程内自增，如 `q-1`）。
#[derive(Debug, Clone)]
pub struct QuestionRequest {
    pub question_id: String,
    /// 提问正文（须自含——模型不再补话）。
    pub question: String,
    /// 候选选项（≥2 项；B8 表单形态为空）。
    pub options: Vec<String>,
    /// `true` = 用户可多选；`false` = 单选。
    pub multi: bool,
    /// 表单字段；**空 = 选项形态**（legacy 单/多选），非空 = 表单形态
    /// （此时 `options`/`multi` 不参与语义）。
    pub fields: Vec<QuestionField>,
    /// 提问所属会话（事件透传给前端）。
    pub chat_id: String,
    pub session_key: String,
    /// 等待窗口（秒）；超时返回 [`QuestionOutcome::Timeout`]。
    /// **0 = 永不超时**（循环干预阶梯终级卡专用语义，2026-10-24）：broker
    /// 无限等作答，重启/超时补裁永不自动拒绝；普通提问恒传正常窗口。
    pub timeout_secs: u64,
    /// 循环干预阶梯终级卡（2026-10-24）：`true` = 绕过 broker 的 §2 免打扰
    /// 直批分支——任何自动化开关都压不掉终级卡（烟雾报警器必须响）。普通
    /// 提问恒 `false`（走既有免打扰语义）。
    pub bypass_auto_approve: bool,
}

/// 提问结局。`Answered` 携带用户选中项（单选恰一项，均为工具给过的
/// 选项原文）；`AnsweredForm`携带表单作答（键=字段 key，值=文本或
/// 选中项原文；可选空值字段已剔除）；`Timeout` = 窗口内无人作答（工具侧
/// 回灌「按最佳判断继续」，不是错误）；`Cancelled`（循环干预阶梯，
/// 2026-10-24）= 急停触发时 broker 对全部 pending 提问的强制了结
/// （`cancel_pending_all`）——不是超时也不是用户作答，消费方按「停止」
/// 语义处理（终级卡停车 / question 工具告知模型急停不要再继续）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionOutcome {
    Answered(Vec<String>),
    AnsweredForm(std::collections::BTreeMap<String, String>),
    Timeout,
    Cancelled,
}

/// 结构化提问发起端 trait（question 工具 → broker 方向）。
///
/// 与 [`ApprovalResponder`]（WSAPI → manager 方向）互补，实现方
/// （nemesisbot 的 `WebQuestionBroker`）同时实现两者。同步阻塞语义
/// （等用户作答）：调用方（工具）经 `spawn_blocking` 调用，tokio 上下文内
/// broker 自身用 `block_in_place` 让出 worker。放在 nemesis-types 让
/// nemesis-agent 无需依赖 nemesisbot/nemesis-web。
pub trait QuestionAsker: Send + Sync {
    /// 发起提问并阻塞等答复。`Ok` = 窗口内有结局（作答或超时）；
    /// `Err` = broker 内部故障（pending 锁中毒等）。
    fn ask(&self, request: QuestionRequest) -> Result<QuestionOutcome, String>;

    /// 会话级终局清理（BUG-20261218-008）：关闭指定会话的全部未决提问
    /// 卡（项目 loop 停止挂点——项目 loop 的 responder 槽恒空，清理面
    /// 经本 trait（共享槽存储形态）触达）。每张卡效果恒等于取消（清理
    /// 绝不产生作答）+ resolved 广播留痕。返回了结条数。默认 no-op
    /// （返回 0）——既有实现（测试 stub）零改动。
    fn cancel_session_questions(&self, _session_key: &str, _reason: &str) -> usize {
        0
    }
}

/// 结构化提问响应端 trait（WSAPI → broker 方向）。放在 nemesis-types
/// 让 nemesis-web 经 agent_loop 槽触达（同 [`ApprovalResponder`] 先例）。
pub trait QuestionResponder: Send + Sync {
    /// 送出用户作答（选项形态）。`Ok(true)` = 送达（先到先得）；`Err` =
    /// 请求不存在（已超时清理/已作答/broker 未装配）或载荷非法（空选择/
    /// 非候选选项/单选多项——校验失败时请求留在 pending，用户可修正重试）。
    /// 对表单形态的请求诚实报错（表单须走 [`QuestionResponder::respond_form`]）。
    fn respond(&self, question_id: &str, selected: Vec<String>) -> Result<bool, String>;

    /// （提问两形态） 送出用户表单作答（`values` 键=字段 key，值=文本
    /// 或选中项原文）。校验语义同 [`QuestionResponder::respond`]：`Ok(true)`
    /// = 送达；`Err` = 请求不存在 / 载荷非法（未知键/必填空值/select 非候
    /// 选——校验失败时请求留在 pending，用户可修正重试）。对选项形态的
    /// 请求诚实报错（选项须走 [`QuestionResponder::respond`]）。
    fn respond_form(
        &self,
        question_id: &str,
        values: &std::collections::BTreeMap<String, String>,
    ) -> Result<bool, String>;

    /// 当前等待作答的提问元数据列表（前端刷新/恢复用）。
    fn pending(&self) -> Vec<serde_json::Value>;

    /// 会话级取消（Phase 5 A3，2026-11-15）：`agent.cancel`（dashboard
    /// 停止按钮）对**指定会话**全部 pending 提问的强制了结——与
    /// `cancel_pending_all`（estop 全局 watcher，终止全部会话）互补，
    /// 只了结 `session_key` 匹配的条目（.send(Cancelled) +
    /// broadcast resolved，前端卡片摘除），其余会话提问不受影响。
    /// 返回了结条数。默认 no-op（返回 0）——既有实现零破坏，broker
    /// 缺席/不关心会话粒度的实现等价旧行为。
    fn cancel_session_questions(&self, _session_key: &str, _reason: &str) -> usize {
        0
    }

    /// 终局清理（全局，BUG-20261218-008）：关闭**全部**未决提问卡（agent
    /// loop 停止挂点；estop 全量冻结走实现体固有 drain 同语义）。每张卡
    /// 效果恒等于取消（清理绝不产生作答）+ resolved 广播留痕。返回关闭
    /// 数。默认 no-op（返回 0）——既有实现（测试 stub）零改动。
    fn cancel_pending_all(&self, _reason: &str) -> usize {
        0
    }
}

/// （2026-10-18 凭据 vault §7） 单次凭据索要请求（触发点 → broker 方向
/// 的载荷）。触发点 = recovery Auth 臂（模型 API key 401/403）与 connector
/// 工具必需凭据槽位缺失；`key_name` 是 vault 别名（bare，无 `vault:`
/// 前缀）。
#[derive(Debug, Clone)]
pub struct CredentialRequest {
    /// broker 生成的请求标识（`cred-<hex8>`）。
    pub request_id: String,
    /// 凭据所属服务描述（`model:<alias>` / `connector/<id>`，卡片展示）。
    pub service: String,
    /// vault 别名（bare）——respond 侧按它落库。
    pub key_name: String,
    /// 为什么需要（错误摘要，卡片展示）。
    pub reason: String,
    /// 等待窗口（秒）；超时返回 [`CredentialOutcome::Denied`]（语义等价：
    /// 调用方走原错误路径）。
    pub timeout_secs: u64,
}

/// 凭据索要结局。**通道只传裁决不传值**——`Stored` 表示用户已提交且
/// broker 已把值落 vault（调用方原地重解析即续行）；值从不经本通道。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialOutcome {
    /// 已落 vault（调用方重解析）。
    Stored,
    /// 用户拒绝或超时（调用方走原错误路径）。
    Denied,
}

/// 凭据索要发起端 trait（触发点 → broker 方向）。
///
/// 与 [`CredentialResponder`]（WSAPI → broker 方向）互补，实现方
/// （nemesisbot 的 `WebCredentialBroker`）同时实现两者。同步阻塞语义
/// （等用户提交）：调用方经 `spawn_blocking` 调用（tokio 上下文内 broker
/// 自身用 `block_in_place` 让出 worker，同 QuestionAsker 契约）。放在
/// nemesis-types 让 nemesis-agent 无需依赖 nemesisbot/nemesis-web。
pub trait CredentialBroker: Send + Sync {
    /// 发起索要并阻塞等结局。`Ok` = 窗口内有结局（落库/拒绝/超时）；
    /// `Err` = broker 内部故障（pending 锁中毒等）。
    fn request_credential(&self, request: &CredentialRequest) -> Result<CredentialOutcome, String>;
}

/// 凭据索要响应端 trait（WSAPI → broker 方向）。
///
/// respond 侧职责：**先落 vault 再送裁决**——值经本 trait 进入 broker 后
/// 立即写 vault（force 语义=卡片提交即显式轮换意图），成功才回 `Stored`；
/// 落库失败回 `Err`（请求留在 pending，用户可修正重试）。凭据值不落日志/
/// 错误/审计（vault 纪律，只记 alias）。
pub trait CredentialResponder: Send + Sync {
    /// 提交凭据值。`Ok(json)` = 已落 vault 且裁决送达（json 带
    /// `stored`/`key_name` 回执）；`Err` = 请求不存在（已超时清理/已裁决/
    /// broker 未装配）或落库失败（请求留在 pending，可修正重试）。
    fn respond(&self, request_id: &str, value: &str) -> Result<serde_json::Value, String>;

    /// 当前等待提交的凭据请求元数据列表（前端刷新/恢复用；**无值字段**）。
    fn pending(&self) -> Vec<serde_json::Value>;
}

#[cfg(test)]
mod tests;
