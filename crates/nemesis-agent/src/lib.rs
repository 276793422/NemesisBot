//! NemesisBot - Agent Engine
//!
//! Core agent loop, instance management, conversation memory, and request context.
//!
//! # Architecture
//!
//! The agent engine processes messages through a multi-step loop:
//!
//! 1. Receive an inbound message
//! 2. Build conversation context from history
//! 3. Call the LLM provider
//! 4. If the response contains tool calls, execute them and feed results back
//! 5. Repeat until the LLM returns a plain text response or max turns is reached
//!
//! # Key Types
//!
//! - [`AgentInstance`] manages conversation history and agent state for a session
//! - [`AgentLoop`] is the core execution loop that drives LLM + tool interactions
//! - [`ConversationMemory`] manages context window sizing and message summarization
//! - [`RequestContext`] carries per-request metadata (channel, session, correlation ID)

pub mod args_validator;
pub mod background_registry;
/// spawn park 注册表（2026-11-19 会话流过程语言整改）：后台子代理
/// 完成投递信箱——主 turn park 在 spawn 工具调用上等真实完成，不再
/// 伪造 Done 收口（详见模块头）。
pub mod bg_park;
pub mod capture_sink;
pub mod cc_hooks;
pub mod chat_log;
/// 会话回收站：sessions.delete 默认移入 `logs/trash/sessions/`
/// 三件套改名副本 + trash.json 清单；恢复/彻底删除/TTL 清扫读侧在
/// nemesis-web sessions handler + nemesisbot sweeper。
pub mod chat_trash;
pub mod checkpoint;
/// typed checks 块捕获：检查类工具（exec /
/// run_checks）真实执行后的管线侧确定性记账——交付证据 `$.delivery.checks`
/// 的捕获源，见模块头诚实边界。
pub mod checks_capture;
/// 压缩工件化（B51 治本 · B3）：压缩采纳时把被覆盖段工具结果原文
/// 存档 + 追加式索引，摘要只带「目录指针 + 回查约定」节——压缩从
/// 「丢失」改「搬家」，模型可 read_file/grep 回读原文。
pub mod compaction_archive;
// Canvas widget：```canvas 块检出 + JS 语法预检（终答判定处消费）。
pub mod canvas;
/// （codemode）：`code_run` QuickJS 脚本工具——脚本内
/// tool() 过完整 dispatch 瀑布；编译闸 `codemode` feature + 运行闸
/// `agents.codemode.enabled`（默认开，Tools 页可关，开关热生效）+
/// min_tier big 双闸。**非 Android
/// only**：rquickjs-sys 无 android bindings（依赖声明在 target 门控表，
/// 与本 cfg 同收口——android 上 codemode feature 在但无依赖，模块缺席）。
#[cfg(all(feature = "codemode", not(target_os = "android")))]
pub mod code_run;
pub mod context;
/// 委派持续操控：delegate 四工具 + 协议 adapter（claude
/// stream-json / codex app-server）。运行闸 `agents.delegate.enabled`（默认
/// 关）+ CLI 在场探测；复用后台注册表复用件；estop 联动。
pub mod delegate_registry;
/// 本机开发环境工具链盘点与 Agent 注入运行时（探测器 + 启动锚点自检 +
/// mtime 热缓存 Handle）。schema 与渲染单一真相源在 `nemesis_config::dev_env`。
pub mod dev_env;
pub mod discipline;
pub mod estop;
pub mod event_ledger;
/// （执行体面）：同步 exec 族子进程树守卫 +
/// 会话级注册表——Windows Job Object / Unix 进程组，estop/超时/drop
/// 收整棵后代树；会话级 sweep（`kill_session_trees`）供 estop 联动。
/// 只收同步 exec 族（exec / run_script / run_checks 注入内核），
/// background_start 不碰。
pub mod exec_tree;
pub mod executor_pipe;
pub mod executor_transport;
pub mod formatter;
pub mod fs_watcher;
/// 目标证据捕获注册表（提案式评估闸 P2，2027-01-01 改造计划 §2.3）：
/// hook 在 dispatch 出侧捕获全量工具调用证据（中截压缩），评估引擎按
/// 会话键读窥 + 结论时清。捕获恒开（键过滤 + 双层字节预算）。
pub mod goal_material;
/// guardian（LLM 安全法官）语义二审决策表单一权威定义——
/// dispatch 内联块与 LSP rename 合成写闸同源消费（此前只活在 dispatch，
/// 合成闸缺席且文档声称继承）。
#[cfg(feature = "security")]
pub mod guardian_gate;
/// 续跑搁置正文的合成规则（2026-12-24 系统续跑吞结论修复）：持有段 /
/// 截断前缀 / 系统通知的纯函数合成 + 段感知切分（集群 worker 终态改判
/// 同源消费）。
pub mod held_text;
pub mod history;
// 会话全文检索（FTS5）——随 history-search feature（rusqlite）进出。
#[cfg(feature = "history-search")]
pub mod history_search;
pub mod hooks;
pub mod image_attach;
pub mod image_downscale;
pub mod image_path_detector;
pub mod inbox;
pub mod instance;
pub mod interrupt_replay;
/// 知识库重定向运行时面（天工系统 v1）：存在性声明 + 路径重定向
/// + KnowledgeHandle（mtime 缓存热生效）。schema 在 nemesis-config::knowledge。
pub mod knowledge;
pub mod r#loop;
pub mod loop_continuation;
pub mod loop_executor;
pub mod loop_tools;
/// b（三期）：任务 mandate 执行面守卫——marker + 纯裁决
/// （loop 侧接线在 `r#loop::mandate_guard`）。
pub mod mandate_guard;
pub mod mcp_bridge;
/// B68/B63：MCP elicitation → Dashboard 问题卡桥（form schema 映射 +
/// QuestionAsker 槽晚读；工厂按问题面判定装配）。
pub mod mcp_elicitation;
pub mod memory;
pub mod message_preprocess;
pub mod probe;
pub mod prompt;
pub mod prune;
pub mod registry;
pub mod remote_executor_tool;
pub mod replay;
pub mod request_logger;
pub mod request_logger_observer;
pub mod resource_providers;
#[cfg(test)]
mod resource_providers_tests;
pub mod ringbuffer;
pub mod session;
pub mod session_fork;
/// 会话资产区（session home）解析 —— `agents/<id>/home` per-session 绑定
/// 的单一解析点（分配 / fork 复制 / 消费方解析全走这里）。
pub mod session_home;
/// 会话执行统计 sink——loop 内部计数（重试/校验失败/
/// 压缩成功）上抛宿主聚合器的 trait 面。
pub mod session_stats;
pub mod skills_digest;
pub mod spill;
/// 子代理任务注册表（子代理可见性）：三形态统一台账 + 落盘 + 取消面。
pub mod subagent_registry;
pub mod todo_closeout;
/// （集群无人值守硬化）：会话 token 预算闸——marker 文案统一定义 +
/// per-session 累计账本（loop 侧接线在 `r#loop::token_budget`）。
pub mod token_budget;
pub mod tool_adapter;
pub mod tool_doc_folding;
pub mod tool_event_hook;
/// （扩展计划）：工具收据——防幻觉执行证明（HMAC-SHA256）。
pub mod tool_receipts;
pub mod turn_guard;
/// （重评估）：工具调用三态 WAL（崩溃恢复续轮）。
pub mod turn_wal;
pub mod types;
/// wip 侧车（批二 A，2026-11-22）：turn 内执行现场逐事件落盘
/// `logs/wip/<session_key>.jsonl`，重启打断后下一轮一次性注入「中断现场
/// 恢复」节；正常收尾折叠。范围=主 loop 注册会话（detached/集群 worker
/// 由构造保证零写）。
pub mod wip_journal;
/// Work 时间线（ChatPanel 长任务时间线改造）：turn 级「叙述+工具」累加器，
/// 落盘随行 + `chat.work_current` 活查询。
pub mod work_timeline;
pub mod workspace_instructions;
/// ：workspace 级写租约（文件锁 + 持有者 sidecar；写类工具包装）。
pub mod workspace_lease;

#[cfg(test)]
mod history_tests;

#[cfg(test)]
/// （集群无人值守硬化）：token 预算账本（seed 防双计/增量/隔离/软闩/
/// 容量上限/文案 marker）测试（独立测试文件）。
mod token_budget_tests;

#[cfg(test)]
/// ：租约互斥/宽限/死进程释放/开关旁路测试（独立测试文件）。
mod workspace_lease_tests;

// 测试共享 helper（thread-local tracing
// subscriber），声明式挂载指向独立文件，无内联测试。
#[cfg(test)]
mod test_support;

// 测试专用：进程级 home 重定向（chat_log 单例寻址防泄漏真实 home），
// 由 chat_log::singleton() 在测试构建下首访触发，详见模块文档。
#[cfg(test)]
mod test_home;

#[cfg(test)]
/// ：SEC-002 Debug 脱敏（BUG-20261228-100，BUG-20261207-034 挂账追单）
/// 观察链五结构 api_key 不落 Debug 面回归断言（独立测试文件）。
mod debug_redact_tests;

pub use background_registry::BackgroundProcessRegistry;
pub use background_registry::JobOrigin;
pub use capture_sink::{CaptureSink, SessionWriteCapture, ToolCapture};
pub use context::RequestContext;
pub use estop::EstopState;
pub use image_attach::LlmImage;
pub use instance::AgentInstance;
pub use knowledge::{
    INSTRUCTION_FILE_NAMES, KnowledgeHandle, KnowledgeRedirectFlavor, TIANGONG_FILE_NAME,
    is_instruction_file_name, knowledge_decl_section, maybe_redirect_path,
    redirect_instruction_path,
};
pub use loop_continuation::{
    ContinuationData, ContinuationManager, ContinuationSnapshot, ContinuationStore,
    ContinuationToolResult, handle_cluster_continuation,
};
pub use loop_executor::{Observer, ObserverEvent, ObserverUsageInfo, ToolResult};
pub use loop_tools::ClusterRpcChannelConfig;
pub use loop_tools::ClusterRpcConfig;
pub use loop_tools::ClusterRpcTool;
pub use loop_tools::SharedToolConfig;
pub use loop_tools::WorkspaceBoundary;
pub use loop_tools::register_default_tools;
pub use loop_tools::register_extended_tools;
pub use loop_tools::register_shared_tools;
pub use loop_tools::setup_cluster_rpc_channel;
pub use memory::ConversationMemory;
pub use registry::AgentRegistry;
pub use remote_executor_tool::{
    CredentialIssuer, DaclSpawnFn, DaclSpawnHook, DaclSpawnOutcome, DaclSpawnRequest,
    ExecutorChannel, MOVE_TOOLS, MxcSpawnFn, MxcSpawnHook, MxcSpawnOutcome, MxcSpawnRequest,
    PersistentCallError, PersistentExecutor, PersistentRoute, RemoteExecutorTool, StrictGate,
    UserlandFallback,
};
pub use request_logger::RequestLogger;
pub use request_logger_observer::RequestLoggerObserver;
pub use ringbuffer::RingBuffer;
pub use session::{Session, SessionManager, SessionStore, StoredMessage, StoredSession};
pub use session::{
    estimate_tokens, estimate_tokens_for_turns, force_compress_turns, is_internal_channel,
};
pub use session_stats::{SessionStatsReader, SessionStatsSink, StatCounter};
pub use todo_closeout::TodoCloseoutHook;
pub use types::*;
pub use workspace_lease::{LEASE_WRITE_TOOLS, LeaseGuardTool, WorkspaceLease};
