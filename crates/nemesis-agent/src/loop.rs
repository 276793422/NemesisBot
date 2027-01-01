//! Agent loop: core execution engine that drives LLM + tool interactions.
//!
//! The loop processes messages through these stages:
//!
//! 1. Build context from conversation history
//! 2. Call the LLM provider
//! 3. If the response contains tool calls, execute them and append results
//! 4. Repeat until a plain text response is produced or `max_turns` is reached
//!
//! # Bus-integrated mode
//!
//! The `AgentLoop` can be used in two ways:
//!
//! - **Standalone mode**: Direct calls via `run()`, `process_direct()`, etc.
//! - **Bus-integrated mode**: Continuous consumption from a message bus via
//!   `run_bus_arc()`.
//!
//! In bus-integrated mode, the loop connects to an `mpsc` inbound/outbound
//! channel pair and handles the full Go `AgentLoop` lifecycle including
//! system message routing, history requests, cluster continuation, slash
//! commands, session busy management, summarization, and startup info.
// ===========================================================================
// 物理拆分：
// 单文件 loop.rs 拆为 17 个子模块 + 本根文件（struct AgentLoop/散项/测试挂载/re-export）。
// 语义零变化：子模块经 `use super:*` 取根 re-export，根经 glob re-export 保持
// `crate::r#loop::X` 既有路径逐字节不变；字段零改动（struct 留根，impl 分居后代模块）。
// ===========================================================================
//
// 锁纪律（§原则 5）：本模块（含全部子模块）显式固化「guard 不跨
// await」为编译器检查——lock()/read()/write() 的 guard 持有时跨.await 即告警。
#![warn(clippy::await_holding_lock)]

pub(crate) mod prelude {
    //! 子模块共享导入面（兼容垫片；-c 可选溶解为各文件显式导入）。
    #![allow(unused_imports)]
    pub(crate) use std::collections::HashMap;
    pub(crate) use std::sync::Arc;
    pub(crate) use std::sync::atomic::{AtomicBool, Ordering};

    pub(crate) use async_trait::async_trait;
    pub(crate) use serde::{Deserialize, Serialize};
    pub(crate) use tracing::{debug, error, info, warn};

    pub(crate) use crate::checks_capture;
    pub(crate) use crate::context::RequestContext;
    pub(crate) use crate::hooks::HookToolCall;
    pub(crate) use crate::instance::AgentInstance;
    pub(crate) use crate::registry::AgentRegistry;
    pub(crate) use crate::session::{SessionStore, estimate_tokens_for_turns_projected};
    pub(crate) use crate::types::{AgentConfig, AgentEvent, ToolCallInfo, ToolCallResult};
    pub(crate) use nemesis_routing::{
        AgentDef, RouteConfig, RouteInput as RoutingRouteInput, RouteResolver,
    };
}
pub(crate) use prelude::*;

mod admission;
#[allow(unused_imports)]
pub use admission::*;
#[allow(unused_imports)]
pub(crate) use admission::*;
mod bus;
#[allow(unused_imports)]
pub use bus::*;
#[allow(unused_imports)]
pub(crate) use bus::*;
mod branch_summary;
#[allow(unused_imports)]
pub use branch_summary::*;
#[allow(unused_imports)]
pub(crate) use branch_summary::*;
mod bypass_llm;
#[allow(unused_imports)]
pub use bypass_llm::*;
#[allow(unused_imports)]
pub(crate) use bypass_llm::*;
// （cache-warmer）：idle 会话 prompt cache 保活（TTL×90% 触发 1-token
// 重放 + 价目表经济闸；默认关零副作用，语义见 cache_warmer.rs 模块注释）。
mod cache_warmer;
#[allow(unused_imports)]
pub use cache_warmer::*;
#[allow(unused_imports)]
pub(crate) use cache_warmer::*;
mod commands;
#[allow(unused_imports)]
pub use commands::*;
#[allow(unused_imports)]
pub(crate) use commands::*;
mod compact;
#[allow(unused_imports)]
pub use compact::*;
#[allow(unused_imports)]
pub(crate) use compact::*;
mod config_watch;
#[allow(unused_imports)]
pub use config_watch::*;
#[allow(unused_imports)]
pub(crate) use config_watch::*;
mod config_gen;
#[allow(unused_imports)]
pub use config_gen::*;
#[allow(unused_imports)]
pub(crate) use config_gen::*;
mod client_spawn;
#[allow(unused_imports)]
pub use client_spawn::*;
#[allow(unused_imports)]
pub(crate) use client_spawn::*;
mod fs_watch;
#[allow(unused_imports)]
pub use fs_watch::*;
#[allow(unused_imports)]
pub(crate) use fs_watch::*;
/// （无人值守）：撞顶翻倍阶梯——空输出 `length` 烧穿时
/// max_tokens 翻倍重发（32K 地板 / config 封顶）+ per-model 学习缓存。
/// pub(crate)：+续行续写再撞顶复用同一阶梯公式与
/// ESCALATION_FLOOR 地板（统一定义，不抄数字）。
pub(crate) mod length_escalation;
mod llm_types;
#[allow(unused_imports)]
pub use llm_types::*;
#[allow(unused_imports)]
pub(crate) use llm_types::*;
mod maintenance;
#[allow(unused_imports)]
pub use maintenance::*;
#[allow(unused_imports)]
pub(crate) use maintenance::*;
mod messages;
#[allow(unused_imports)]
pub use messages::*;
#[allow(unused_imports)]
pub(crate) use messages::*;
mod observer;
#[allow(unused_imports)]
pub use observer::*;
#[allow(unused_imports)]
pub(crate) use observer::*;
// 循环流程策略 trait 层（WASM 样板工程）：CompactPolicy /
// FinalJudgePolicy / ValidationPolicy 三策略 + TitleCallback 单点回调；
// 哨兵 Builtin 默认实现，行为零变化（见 policy.rs 模块文档）。
pub mod policy;

// 预算暂停前收尾编译探针（触发闸/探针执行/
// 诚实注记）。
mod pre_pause_probe;
#[allow(unused_imports)]
pub(crate) use pre_pause_probe::*;
mod provider_stream;
#[allow(unused_imports)]
pub use provider_stream::*;
#[allow(unused_imports)]
pub(crate) use provider_stream::*;
mod rate_limit;
#[allow(unused_imports)]
pub use rate_limit::*;
#[allow(unused_imports)]
pub(crate) use rate_limit::*;
mod recovery;
#[allow(unused_imports)]
pub use recovery::*;
#[allow(unused_imports)]
pub(crate) use recovery::*;
// 会话错误记录框架（v1 纯追加旁路，2026-11-25）：episode 四元组 JSONL
// 记录面。pub：装配点（bot 层 gateway/run/acp）init 需要跨 crate 可见。
mod rewind;
pub mod session_error_recorder;
#[allow(unused_imports)]
pub use rewind::*;
#[allow(unused_imports)]
pub(crate) use rewind::*;
mod run_loop;
#[allow(unused_imports)]
pub use run_loop::*;
#[allow(unused_imports)]
pub(crate) use run_loop::*;
mod tool_batch;
#[allow(unused_imports)]
pub use tool_batch::*;
#[allow(unused_imports)]
pub(crate) use tool_batch::*;
mod tool_defs;
#[allow(unused_imports)]
pub use tool_defs::*;
#[allow(unused_imports)]
pub(crate) use tool_defs::*;
mod tool_dispatch;
#[allow(unused_imports)]
pub use tool_dispatch::*;
#[allow(unused_imports)]
pub(crate) use tool_dispatch::*;
// b（三期）：mandate 执行面守卫 loop 侧接线（槽/轮顶检；
// 纯类型+marker 在顶层 crate::mandate_guard）。
mod mandate_guard;
#[allow(unused_imports)]
pub(crate) use mandate_guard::*;
// （集群无人值守硬化）：会话 token 预算闸 loop 侧接线（顶检器官/
// 记账/观测；纯类型+账本在顶层 crate::token_budget）。
mod token_budget;
#[allow(unused_imports)]
pub(crate) use token_budget::*;
mod tools_trait;
#[allow(unused_imports)]
pub use tools_trait::*;
#[allow(unused_imports)]
pub(crate) use tools_trait::*;
mod turn;
#[allow(unused_imports)]
pub use turn::*;
#[allow(unused_imports)]
pub(crate) use turn::*;
// （2026-11-19） 全局用量配额顶检器官（usage.budget；run_loop
// 骨架 mandate 块之后挂；纯裁决 budget_breach 与接线同文件）。
mod usage_budget_guard;
#[allow(unused_imports)]
pub(crate) use usage_budget_guard::*;
mod wiring;
#[allow(unused_imports)]
pub use wiring::*;
#[allow(unused_imports)]
pub(crate) use wiring::*;
mod work_timeline;
#[allow(unused_imports)]
pub use work_timeline::*;
#[allow(unused_imports)]
pub(crate) use work_timeline::*;

// ---------------------------------------------------------------------------
// AgentLoop -- core execution engine
// ---------------------------------------------------------------------------

/// 钩子三槽收拢（HooksState）：// 三代钩子管理器原
/// AgentLoop 三字段逐字迁入，锁类型不变；访问经 `self.hooks.<field>`。
/// setter（`add_tool_hook`/`add_llm_hook`/`add_lifecycle_hook`）留在
/// `AgentLoop` 上一行委托，外部 API 零变化。
pub(crate) struct HooksState {
    /// user tool hooks — pre runs after the fixed security gate,
    /// post runs after execute and before Forge. RwLock so hooks can be
    /// registered from `&self` post-construction (hooks.json wiring).
    /// See `crate::hooks` module doc for the full 布点图.
    pub(crate) tool_hooks: parking_lot::RwLock<crate::hooks::ToolHookManager>,
    /// LLM-call-level hooks — pre may append reminder messages
    /// (visible in request_log), post may allow/replace/retry/block the
    /// response. See `crate::hooks` module doc（LLM 调用级布点）.
    pub(crate) llm_hooks: parking_lot::RwLock<crate::hooks::LlmHookManager>,
    /// prompt/turn lifecycle hooks — on_user_prompt runs in
    /// `run_with_trace` BEFORE the message enters history (blocked prompts
    /// are never seen by the model), on_turn_end runs after the final
    /// answer is accepted, before the turn ends. Primary consumer: the
    /// hooks.json dialect bridge (`crate::cc_hooks`).
    pub(crate) lifecycle_hooks: parking_lot::RwLock<crate::hooks::LifecycleHookManager>,
}

/// 内存四槽收拢（MemoryState）：executor（store/forget 审批门
/// 载体）/ inject manager（只读检索自动注入）/ inject cfg / tool_vec_cache
/// （语义折叠嵌入缓存）原字段逐字迁入，cfg 门与锁类型不变；访问经
/// `self.memory.<field>`。setter（`set_memory_executor`/`set_memory_inject`
/// ×2/`set_memory_approval_gate`）留在 `AgentLoop` 上签名不变，体一行委托。
pub(crate) struct MemoryState {
    /// Memory tool executor reference, so the gateway can attach an approval
    /// gate post-construction (memory_store/forget require interactive approval).
    #[cfg(feature = "memory")]
    pub(crate) memory_executor:
        parking_lot::RwLock<Option<Arc<nemesis_memory::memory_tools::MemoryToolExecutor>>>,
    #[cfg(not(feature = "memory"))]
    #[allow(dead_code)] // placeholder when memory feature is off
    pub(crate) memory_executor: parking_lot::RwLock<Option<()>>,
    /// .1 (sixth batch): memory manager for the AUTO-INJECT channel —
    /// read-only retrieval (top-K vector search over the current user
    /// message) feeding the `# Memory Context` snapshot section. Deliberately
    /// SEPARATE from `memory_executor`: that one gates store/forget behind
    /// interactive approval; auto-inject is pure retrieval and must not trip
    /// the approval gate. `None` (default) disables injection entirely.
    #[cfg(feature = "memory")]
    pub(crate) memory_inject_manager:
        parking_lot::RwLock<Option<Arc<nemesis_memory::manager::MemoryManager>>>,
    #[cfg(not(feature = "memory"))]
    #[allow(dead_code)] // placeholder when memory feature is off
    pub(crate) memory_inject_manager: parking_lot::RwLock<Option<()>>,
    /// .1: auto_inject flag + top_k loaded from config.enhanced_memory.json
    /// by the factory (`set_memory_inject`). Tuple so both values travel
    /// together on the one setter. Default (false, 3) = feature off.
    pub(crate) memory_inject_cfg: parking_lot::RwLock<(bool, usize)>,
    /// v3 批次 4（①）：注入通道的会话域解析器——`session_key → 生效
    /// manager`（Some=该会话私有域/项目域；None=回落固定臂
    /// `memory_inject_manager`）。与 memory 工具的
    /// `with_session_domain_resolver` 同源同语义（解析单一真相源 =
    /// `session_home::resolve_session_memory_domain`，装配侧闭包注入）。
    /// None（缺省）= 全部会话走固定臂（装配未升级前的行为零变化）。
    /// prefetch 侧不缓存（域 manager 缓存在装配闭包/executor
    /// domain_cache 侧做，loop 槽保持纯路由）。
    #[cfg(feature = "memory")]
    pub(crate) memory_inject_domain_resolver: parking_lot::RwLock<
        Option<
            Arc<dyn Fn(&str) -> Option<Arc<nemesis_memory::manager::MemoryManager>> + Send + Sync>,
        >,
    >,
    #[cfg(not(feature = "memory"))]
    #[allow(dead_code)] // placeholder when memory feature is off
    pub(crate) memory_inject_domain_resolver: parking_lot::RwLock<Option<()>>,
    /// per-tool description embedding cache (tool name →
    /// (description bytes, vector)) for semantic doc folding. Entries
    /// re-embed only when a tool's description text changes, so after the
    /// first round folding adds no embed calls beyond the query itself.
    /// Read only on the memory-feature path (the embed backend lives in
    /// nemesis-memory); `allow(dead_code)` keeps the no-default-features
    /// build warning-clean.
    #[cfg_attr(not(feature = "memory"), allow(dead_code))]
    pub(crate) tool_vec_cache:
        parking_lot::RwLock<std::collections::HashMap<String, (String, Vec<f32>)>>,
}

/// 安全/应急六槽收拢（SecurityState）：security_plugin（cfg 门）、
/// checkpoint_store（编辑安全网快照）、estop（全局急停）、approval/question
/// responder（响应端）、question_asker（发起端）原字段逐字迁入，
/// 锁类型不变；访问经 `self.security.<field>`。setter
/// （`set_security_plugin`/`set_estop`/`set_checkpoint_store`/
/// `set_approval_responder`/`set_question_responder`/`set_question_asker`）
/// 留在 `AgentLoop` 上签名不变，体一行委托。
pub(crate) struct SecurityState {
    /// Security plugin for pre-execution tool safety checks.
    /// Mirrors Go's SecurityPlugin registered via PluginManager.
    #[cfg(feature = "security")]
    pub(crate) security_plugin: Option<Arc<nemesis_security::pipeline::SecurityPlugin>>,
    #[cfg(not(feature = "security"))]
    #[allow(dead_code)]
    pub(crate) security_plugin: Option<()>,
    /// Checkpoint store for the edit safety net. When attached, every writer
    /// tool call snapshots the file's pre-edit content before execution, so a
    /// rewind can restore it. RwLock so it can be attached from `&self` (the
    /// gateway sets it after construction).
    pub(crate) checkpoint_store:
        parking_lot::RwLock<Option<Arc<crate::checkpoint::CheckpointStore>>>,
    /// 全局急停状态（kill switch）。触发后，循环在每轮顶部 break、并在工具
    /// 分发前拒绝调用。`None`（standalone/测试）时永不阻塞 = 零行为变化。
    /// 以 `Option<Arc<...>>` 形态持有，工厂每次重建 loop 时从
    /// `SharedResources.estop` 重新绑定到**同一个** Arc——所以急停状态在
    /// agent 重启后自动保持。
    pub(crate) estop: parking_lot::RwLock<Option<Arc<crate::estop::EstopState>>>,
    /// (devtool-upgrade)：审批响应端（`ApprovalResponder`）。
    /// gateway 装配 WebApprovalManager 后挂在这里，WSAPI `approval.respond` /
    /// `approval.pending` 经 AppState 的 agent_loop 槽触达（不经 security 依赖）。
    /// 未装配 = `None`，approval handler 诚实报「未装配」。
    pub(crate) approval_responder:
        parking_lot::RwLock<Option<Arc<dyn nemesis_types::agent::ApprovalResponder>>>,
    /// (devtool-upgrade)：结构化提问响应端（`QuestionResponder`）。
    /// gateway 装配 WebQuestionBroker 后挂在这里，WSAPI `question.respond` /
    /// `question.pending` 经 AppState 的 agent_loop 槽触达（同审批先例）。
    /// 未装配 = `None`，question handler 诚实报「未装配」。
    pub(crate) question_responder:
        parking_lot::RwLock<Option<Arc<dyn nemesis_types::agent::QuestionResponder>>>,
    /// (devtool-upgrade)：doom-loop 终级卡的提问发起端
    /// （`QuestionAsker`）——gateway 注入与 responder 同源的
    /// WebQuestionBroker Arc 的另一半 trait。循环干预阶梯
    /// 的 escalation 终级经此发**无超时严重卡**问用户（批准续跑/停止）。
    /// 未装配 = `None` = 审批通路缺失，escalation 直接停轮（fail-closed）。
    pub(crate) question_asker:
        parking_lot::RwLock<Option<Arc<dyn nemesis_types::agent::QuestionAsker>>>,
    /// （2026-12-10 doom 卡接入技术总监前置裁决计划 批1）：doom 终级卡
    /// 前置总监裁决 hook。gateway 在 A端主 loop 装配闭包（session_key →
    /// board 任务锚 → 总监两轮裁决，进程内直调）；项目 loop / 集群 loop /
    /// headless 不装配（射程边界——它们没有卡）。未装配 = `check_escalation`
    /// 直达终级卡 = 现状零回归。
    pub(crate) doom_director_hook:
        parking_lot::RwLock<Option<Arc<dyn crate::turn_guard::DoomDirectorHook>>>,
    /// （凭据 vault）：凭据索要卡 broker——Auth 失败经此向
    /// 用户发卡要凭据（值不 transit agent 事件：respond 侧先落 vault 再送
    /// 裁决，等待侧只拿 `CredentialOutcome`）。gateway 装配
    /// WebCredentialBroker 后挂在这里（approval/question responder 同族）。
    /// 未装配 = `None`，Auth 臂走原「停止重试」终局零回归。
    pub(crate) credential_broker:
        parking_lot::RwLock<Option<Arc<dyn nemesis_types::agent::CredentialBroker>>>,
    /// 凭据发卡防滥用占位表（同 `(session_key, alias)`
    /// TTL 窗内至多一张卡）。纯内存态随 loop 重建清零；与 broker 同族，
    /// dispatch 注入失败臂与 TakeoverToolBridge 回退态共用（wrapper 持
    /// 自有实例，语义等价）。
    pub(crate) credential_card_guard: Arc<crate::r#loop::credential_injection::CredentialCardGuard>,
    /// 免打扰运行时态（Part 2，security feature）：gateway
    /// 注入与 auditor / web security handler 同一 Arc（editor_access
    /// 同款双注入）。（循环干预阶梯起 `check_escalation`
    /// 不再读它——终级卡不可自动批；auditor 侧直批块走 nemesis-security
    /// 内部同 Arc。本槽保留=注入面不破坏，仅测试消费。）
    #[cfg(feature = "security")]
    pub(crate) approval_auto:
        parking_lot::RwLock<Option<Arc<nemesis_security::approval_auto::ApprovalAutoApproveState>>>,
    /// 凭据免打扰运行时态（2026-11-23 ABCD 批 A，security feature）：
    /// gateway 注入与 web vault handler 同一 Arc（approval_auto 同款双注入）。
    /// dispatch 凭据闸 v1 卡臂读它判定 auto（∨ auditor 全局免打扰）+
    /// 统计打点（counters/records 环）。未装配 = None = 卡路径照旧。
    #[cfg(feature = "security")]
    pub(crate) credential_auto: parking_lot::RwLock<
        Option<Arc<nemesis_security::credential_auto::CredentialAutoApproveState>>,
    >,
}

impl SecurityState {
    /// 顶检 engaged 判定（原 organ 1 顶检 + 预计算门 + 批内检查三处
    /// 内联写法收敛于此）。未接线（None）= false = 永不阻塞。
    pub(crate) fn is_engaged(&self) -> bool {
        self.estop
            .read()
            .as_ref()
            .map(|e| e.is_engaged())
            .unwrap_or(false)
    }

    /// 订阅急停状态（原 recovery 首呼与 hook 重呼两处内联收敛于此）。
    /// 返回 owned Receiver（不借用 guard）——拿完即可放锁，等待臂跨
    /// await 不持锁（锁纪律）。
    pub(crate) fn subscribe(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        self.estop.read().as_ref().map(|e| e.subscribe())
    }
}

/// 用户画像 scope（双 scope 拆分 2026-11-25，注入侧投影）：本 loop 注入
/// 哪份画像。nemesis-agent 本地镜像（nemesis-forge 是 optional dep——无
/// forge 构建下字段仍需存在，消费点在 `#[cfg(feature = "forge")]` 臂内
/// 映射到 forge 同名枚举；镜像两值一一对应，无第三态）。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ProfileScope {
    /// 对话会话画像（`config/user_profile.json`；主/集群/headless 默认）。
    #[default]
    Dialogue,
    /// 项目会话画像（`config/user_profile_project.json`；项目 loop 装配
    /// 时注入，存储根仍是主 workspace——画像资产不落项目目录）。
    Project,
}

pub struct AgentLoop {
    // --- Standalone fields (always present) ---
    /// LLM provider for generating responses.
    /// Wrapped in `RwLock<Arc<...>>` for runtime provider swapping (model switch).
    /// Spawned tasks clone the Arc (cheap), so in-flight requests finish with the
    /// old provider while new requests use the updated one.
    provider: parking_lot::RwLock<Arc<dyn LlmProvider>>,
    /// Active model name, kept in sync with the provider above.
    /// Separated from `config.model` so runtime swaps don't need `&mut self`.
    active_model: parking_lot::RwLock<String>,
    /// 降级注记表（fallback 用户面标注第三跳，按会话键隔离——
    /// BUG-20261120-013）：[`AgentLoop::chat_call_escalating`] 每次成功
    /// 调用后从 provider 取件按 session_key 覆盖（last-call wins，
    /// None=清除该会话条目）；`finish_message` 终局回复按本会话键取件
    /// 消费（receipt/err 不消费——排队回执/slash 确认/错误文案不背
    /// 标注）。旧形态是 loop 级单槽 `Option<String>`：V5 统一泵跨会话
    /// 并发是结构不变量（并发模式只管同会话忙处置），两会话 turn 重叠
    /// 在默认配置即成立，A 会话落槽的注记会被 B 会话先到的终局偷走、
    /// A 自己的披露丢失——旧注释「默认 reject/queue 形态恒串行」的
    /// 接受前提与泵结构不符，改按会话键隔离根修（各写各键，取件只
    /// 认本键）。
    response_degradation: parking_lot::Mutex<HashMap<String, String>>,
    /// Tool registry: name -> tool implementation.
    /// Each tool is wrapped in `Arc` so the map can be cloned and shared
    /// with spawned tasks without requiring `Box` clone support.
    /// Wrapped in `RwLock` for interior mutability — MCP hot-reload needs
    /// to register new tools from `&self` methods (inside the run loop).
    tools: parking_lot::RwLock<HashMap<String, Arc<dyn Tool>>>,
    /// Agent configuration.
    config: AgentConfig,

    // --- Bus-integrated fields (optional) ---
    /// Outbound message sender for bus mode.
    outbound_tx: Option<tokio::sync::mpsc::Sender<nemesis_types::channel::OutboundMessage>>,
    /// Agent registry for multi-agent routing.
    registry: Option<Arc<AgentRegistry>>,
    /// State manager for recording last channel/chat ID (persistent on disk).
    state_manager: Option<Arc<nemesis_state::workspace_state::WorkspaceStateManager>>,
    /// Session store for persistent history.
    session_store: Option<Arc<SessionStore>>,
    /// （聊天切会话竞态）：环尾 seq 查询回调（nemesis-web 的
    /// `chat_event_log::latest_seq` 经 gateway 装配注入——crate 方向
    /// agent←web 不可直调，走依赖注入，同 session_store 模式）。
    /// `handle_history_request` 在读取历史**之后**采样，随响应下发
    /// `last_seq`；`None`（standalone / 未注入）→ 响应不带 last_seq，
    /// 前端走尾部同文兜底。
    chat_seq_lookup: parking_lot::RwLock<Option<std::sync::Arc<dyn Fn(&str) -> u64 + Send + Sync>>>,
    /// Running flag for the bus consumption loop.
    running: AtomicBool,
    /// 停机令牌：`stop()` 时 cancel。LLM 瞬态/限流重试环（recovery.rs
    /// `retry_transient`/`retry_rate_limited`）的退避 sleep 与本令牌
    /// select——停机后重试环立即退出，不再把 1s/2s/4s 退避与限流梯子等待
    /// 的 timer 注册拖进 runtime 停机窗口（TimerEntry 首次 poll 撞停机 =
    /// "A Tokio 1.x context was found, but it is being shutdown" panic；
    /// gateway boot 测试停机后 30ms 仍见 "LLM transient error,
    /// retrying"）。独立于 `running` 的原因：
    /// process_direct 直调路径（moderator/guardian/headless run/ACP）从不
    /// 置 running=true，拿 running 当闸会误杀这些路径的重试；本令牌只在
    /// 显式 stop() 时置位，零误报。
    stop_token: tokio_util::sync::CancellationToken,
    /// Per-session busy state with queue length tracking.
    session_busy: parking_lot::Mutex<HashMap<String, SessionBusyState>>,
    /// BUG ①：单会话限流重试实时快照（写侧重试环、读侧
    /// `retry_status`/WSAPI `agent.retry_status`）。turn 收尾即清；abort
    /// 残留由读侧过期兜底（[`RETRY_STATUS_STALE_SECS`]）。
    rate_limit_status: parking_lot::Mutex<HashMap<String, RateLimitStatus>>,
    /// Session busy check: mode-aware.
    /// Concurrent request handling mode.
    concurrent_mode: ConcurrentMode,
    /// Re-injection sender into the agent's own inbound mpsc (round-5 review
    /// fix). The queue-drain path uses it to hand the queued head back to the
    /// normal `run_bus_*` consumer instead of recursing inline — so the reply
    /// gets the SAME post-processing as any other message (rpc correlation
    /// prefix, sent_in_round check+clear, error→"Error processing message"
    /// conversion + capture flush, meta.model). Deliberately NOT the bus
    /// broadcast: re-publishing on the bus would re-match workflow
    /// message-triggers (double firing). `None` in standalone mode (no drain
    /// consumer exists) and until the adapter wires it.
    reinject_tx: parking_lot::RwLock<
        Option<tokio::sync::mpsc::Sender<nemesis_types::channel::InboundMessage>>,
    >,
    /// Configured queue size for queue mode. Stored for config/logging parity
    /// but NOT read: busy-queueing lives in `crate::inbox` (capacity-bounded
    /// FIFO per session), not in the session_busy map (see
    /// `try_start_session`'s comment for why the old counter path was
    /// removed). Remove this field (+ the `new_bus` param + call sites) if
    /// queue mode is permanently retired.
    #[allow(dead_code)]
    queue_size: usize,
    /// 件4：纪律闭环共享态。None = 未启用
    /// （`agents.discipline.enabled=false`，灰度默认关）——闸/证伪钩子
    /// 不注册、`/discipline` 提示未启用。字段本体在根（工厂构造后经
    /// `set_discipline` 注入，admission gate 与钩子各自借出 Arc）。
    pub(crate) discipline:
        parking_lot::RwLock<Option<std::sync::Arc<crate::discipline::DisciplineState>>>,
    /// （扩展计划）：工具收据签名密钥——每实例随机（OsRng），不进
    /// LLM 上下文不落盘。`apply_tool_guards` 对每个真实执行的 registry
    /// 结果生成执行证明入 TurnGuard 收据环。
    receipt_key: crate::tool_receipts::ReceiptKey,
    /// Maximum concurrent cluster continuation tasks.
    /// 0 = inline execution in the main loop (no spawn, serialized).
    /// >0 = spawn with semaphore-controlled concurrency.
    max_continuation_permits: usize,
    /// Semaphore for limiting concurrent continuation spawns.
    /// `None` when `max_continuation_permits == 0` (inline mode).
    continuation_semaphore: Option<Arc<tokio::sync::Semaphore>>,
    /// D (多会话并行清账) D-4：loop 级并发 turn 上限（安全阀）。
    /// `None`（`max_concurrent_turns == 0`，构造缺省）不设限——独立/测试
    /// 路径行为不变；>0 时每个 spawned turn 任务在任务体内先取许可再执行
    /// （泵不被阻塞，超限任务在信号量上 FIFO 排队：诚实等待，不丢失不
    /// 拒绝）。abort 时许可随 future 丢弃释放，无泄漏；许可不嵌套
    /// （turn 内的重注入回泵，不直接 spawn），无死锁面。
    turn_permits: Option<Arc<tokio::sync::Semaphore>>,
    max_concurrent_turns: usize,
    /// Tracks which sessions are currently being summarized.
    /// 摘除由 [`crate::r#loop::compact::SummarizingSlotGuard`] RAII Drop
    /// 承担（BUG-20261113-170）：成功/失败/panic 各出口一致，不滞留。
    summarizing: Arc<parking_lot::Mutex<HashMap<String, bool>>>,
    /// ⑩ Per-session compaction state for graded tiers (soft notice) and
    /// failure backoff. See `maybe_update_summary`.
    compact_state: Arc<parking_lot::Mutex<HashMap<String, CompactState>>>,
    /// 压缩进行中登记（2026-11-09 刷新恢复方案 A）：compaction_start 徽标帧
    /// 瞬态不落盘，刷新/断连后前端经 chat.context_status 查询本表恢复
    /// 徽标 + 计时 + 流光。键 = session_key；真相源 = 后端（网关重启 =
    /// 表空 = 诚实：压缩进程确实没了）。登记/摘除与徽标帧发射点同位，
    /// 摘除走 guard Drop（panic 安全）。见 compact.rs `CompactionInFlight`。
    compaction_in_flight: Arc<parking_lot::Mutex<HashMap<String, CompactionInFlight>>>,
    /// Channel manager reference (for channel listing commands).
    channel_manager_channels: parking_lot::Mutex<Vec<String>>,
    /// Tracks whether a message tool already sent a response this round.
    /// Mirrors Go's MessageTool.HasSentInRound() / alreadySent check.
    sent_in_round: SentInRoundTracker,
    /// Route resolver for multi-agent message routing.
    /// Mirrors Go's al.registry (RouteResolver). When set, process_inbound_message
    /// uses the full 7-level priority cascade instead of the default-agent fallback.
    route_resolver: Option<RouteResolver>,
    /// Identity links（canonical_name -> 平台 ID 列表）——每次组装 RouteInput
    /// 随身携带（接线：config `session.identity_links` 此前
    /// 只声名未读取，route_message 恒传空表，跨平台身份归并永不生效）。
    identity_links: HashMap<String, Vec<String>>,
    /// Optional observer event callback (mirrors Go's observerMgr).
    /// Called at conversation_start, conversation_end, llm_request, llm_response, tool_call.
    observer_callback: Option<Arc<dyn Fn(&str, &serde_json::Value) + Send + Sync>>,
    /// Continuation manager for cluster RPC async callbacks.
    continuation_manager: Option<Arc<crate::loop_continuation::ContinuationManager>>,
    /// Cluster reference for cross-node communication.
    /// Stored as `Arc<dyn Any + Send + Sync>` to avoid a circular dependency
    /// on the `nemesis-cluster` crate. The caller can downcast to the concrete
    /// cluster type. Mirrors Go's `AgentLoop.cluster`.
    cluster: Option<Arc<dyn std::any::Any + Send + Sync>>,
    /// Observer manager for event emission.
    /// Mirrors Go's `AgentLoop.observerMgr`.
    observer_manager: Option<Arc<nemesis_observer::Manager>>,
    /// 安全/应急六槽（收拢 [`SecurityState`]；字段语义见该类型）。
    security: SecurityState,
    /// MCP Manager for dynamic tool discovery and hot-reload.
    mcp_manager: Option<std::sync::Mutex<nemesis_mcp::manager::McpManager>>,
    /// MCP 热重载同步钩子（BUG-20261217-019 第二腿）：gateway 在
    /// workflow 工具桥接后注册——AgentLoop 注册表之外的第二个工具 Arc
    /// 持有者（workflow 注册表 startup 全量 Arc::clone）对 MCP 移除/
    /// 重注册永远失聪，purge 后孤儿 client 子进程被其钉死。热重载
    /// 对账（移除 + 新增/替换重挂）经本钩子通知下游同步。None = 无下游
    /// 持有者（单测/裸装配）零行为。
    mcp_sync_hook: parking_lot::Mutex<
        Option<
            std::sync::Arc<
                dyn Fn(Vec<String>, Vec<(String, std::sync::Arc<dyn Tool>)>) + Send + Sync,
            >,
        >,
    >,
    /// per-agent 浏览器 profile（工厂经 setter 注入，
    /// `enable_mcp_reload` 转交给 McpManager——server 配置 opt-in
    /// `browser_profile: true` 的浏览器类 spawn 时拿 `--user-data-dir`）。
    /// None = env 回落语义（主/项目 loop 恒 None 零变化）。
    browser_profile: Option<String>,
    /// Snapshot of registered MCP tools (name + description + parameters).
    /// **运营面投影**：connectors Dashboard / connector_tools 镜像行消费
    /// （`mcp_tool_snapshot()` accessor）。模型侧 mcp_list 不再读快照——
    /// 走 dispatch 拦截 + registry 真值可见性过滤渲染
    /// （BUG-20261118-095：生产装配从未把本快照接进 SharedToolConfig 槽 →
    /// McpListTool 恒空 Arc 死工具；接通形态下快照无 hidden/tier 过滤会
    /// 泄漏隐藏工具面）。
    mcp_tool_snapshot: Arc<parking_lot::RwLock<Vec<tools_trait::McpToolSnapshotEntry>>>,
    /// Optional data store for recording LLM usage statistics.
    data_store: Option<Arc<nemesis_data::DataStore>>,
    /// Forge instance for experience collection during tool execution.
    #[cfg(feature = "forge")]
    forge: Option<Arc<nemesis_forge::forge::Forge>>,
    #[cfg(not(feature = "forge"))]
    #[allow(dead_code)] // placeholder when forge feature is off
    forge: Option<()>,
    /// Per-session cancellation tokens. When a user requests cancellation,
    /// the token for the corresponding session is cancelled, causing the
    /// LLM loop to break at the next check point.
    cancel_tokens: dashmap::DashMap<String, tokio_util::sync::CancellationToken>,
    /// b（三期）：mandate 执行面守卫槽（cluster_agent per-task
    /// set/take；work queue 串行使 loop 级槽安全，与 cancel token 的
    /// per-session DashMap 不同——mandate 授权书绑定单个任务而非会话族）。
    /// None = 无守卫 = 旧行为直通。
    mandate_guard: parking_lot::RwLock<Option<std::sync::Arc<crate::mandate_guard::MandateGuard>>>,
    /// Monotonic turn counter for checkpoints (one per inbound message). Global
    /// across sessions in this MVP — adequate for single-session deployments;
    /// multi-session isolation is a documented follow-up.
    turn_counter: std::sync::atomic::AtomicUsize,
    /// （加固）：在途
    /// turn 计数（turn 任务体开始 +1 / 结束 -1，含 spawn 与 inline
    /// continuation 两臂）——优雅停机 drain 的有界等待 gauge。与 checkpoint
    /// 用 [`Self::turn_counter`]（单调计数，非在途 gauge）语义正交。
    in_flight_turns: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// 会话运行态快照（资源看板 execution 类目数据源，2026-11-17）：
    /// session_key → 在途轮次条目（开始时刻 + 当前工具）。turn 任务体
    /// 入口插入 / Drop 移除；工具 dispatch 前后更新当前工具名。纯内存态。
    work_timeline: crate::r#loop::work_timeline::WorkTimelineMap,
    /// 停机 drain 闸——置位后泵拒绝新 turn（外部通道诚实回执，内部
    /// 通道静默丢），在途 turn 照常收尾。estop（冻结 agent 活动）与之正交。
    draining: std::sync::atomic::AtomicBool,
    /// （devtool-upgrade）：本 turn 声明式文件工具的变更流水，按
    /// session_key 分桶。dispatch 瀑布（`preview_all` 处）顺带收集（独立于
    /// checkpoint 是否挂载）；`run_agent_loop_internal` 在 assistant 最终
    /// 回复落盘时 drain+去重，写进 chat_log jsonl 行的 `file_changes` 字段
    /// （消息↔文件变更映射；会话级 diff 查看器的数据源）。Arc 外壳：
    /// dispatch 瀑布闭包是 `Fn`（'static），须经 Arc 捕获共享。清理时点 =
    /// drain（写后即清）+ turn 开始兜底清（上轮异常短路未走到落盘也不残留
    /// 到本轮）；steer 注入不重入 `run_agent_loop_internal`，正在跑的 turn
    /// 缓冲不受影响。
    turn_file_changes: Arc<parking_lot::Mutex<HashMap<String, Vec<FileChange>>>>,
    /// 本 turn 的交付物流水（`present_files` 工具
    /// 登记），按 session_key 分桶。与 [`Self::turn_file_changes`] 同一缓冲
    /// 模式：assistant 最终回复落盘时 drain+去重，写进 chat_log jsonl 行的
    /// `deliverables` 字段（前端交付物卡片；「该看什么」产物指引，区别于
    /// file_changes 的「改了什么」变更映射）。清理时点同 file_changes。
    turn_deliverables:
        Arc<parking_lot::Mutex<HashMap<String, Vec<crate::chat_log::PresentedFile>>>>,
    /// （devtool-upgrade）：消息级回退的 undo 栈，按 session_key
    /// 分栈（会话间互不干扰，栈内严格 LIFO）。`rewind_to_message` 压栈，
    /// `redo_rewind` 弹栈反向。内存态（重启即失——redo 只对本次进程内的
    /// undo 有效，诚实边界）；每栈上限 [`REWIND_UNDO_STACK_CAP`]，超限丢
    /// 最旧。
    rewind_undo_stacks:
        parking_lot::Mutex<HashMap<String, std::collections::VecDeque<RewindUndoEntry>>>,
    /// （BUG-20261202-022）子目录指令懒发现的**会话级**去重：已认领的
    /// canonical 目录集，按 session_key 分桶（None 兼容路径落 "" 键，与
    /// skills_digest_state / open_files 先例同形）。此前挂 AgentInstance——
    /// 而 `get_or_create_instance` 每次消息都 mint 新实例（历史从
    /// SessionStore 重建，无实例缓存），claims 跨轮即失，「同一子目录的
    /// 指令至多注入一次」的会话级契约失效（后续每轮重读同目录 = 整段重
    /// 注入 + 合并消息字节反复漂移）。挂 loop 级后跨轮持久（进程生命周期
    /// 内存态，与 rewind_undo_stacks 同款诚实边界），跨会话互不串扰。
    instruction_claims:
        parking_lot::Mutex<HashMap<String, std::collections::HashSet<std::path::PathBuf>>>,
    /// （BUG-20261202-022）已发现待注入的指令条目 (path, content)，按
    /// session_key 分桶。build_messages 每轮 drain 本会话桶一次性注入
    /// （drain 后桶删除 ⇒ 合并消息字节回稳）。
    pending_instructions: parking_lot::Mutex<HashMap<String, Vec<(std::path::PathBuf, String)>>>,
    /// 回退中、尚未压入 undo 栈的 tree 在途保护集（hex → 持有者
    /// 计数）。forward_tree 采集于 truncate 之前、压栈在 jsonl 提交
    /// 之后——这个窗口里它既不在索引（本会话 turn ≥ 锚的条目待截）也不在
    /// 栈里，重建式 gc 的保留集看不到它 = 当孤儿对象清掉，redo 的文件前
    /// 向恢复必炸「tree 查找失败」。经 [`Self::undo_stack_tree_refs`] 并
    /// 入 gc extras；注册/注销由 rewind 模块的 RAII guard 管理（早退路径
    /// drop 兜底，不残留陈旧 hex——残留 = gc 永久清不掉对应对象，反向泄
    /// 漏）。**引用计数而非集合**（BUG-20261112-122）：GcInflightGuard 与
    /// RedoInflightGuard 可对同一 tree 重叠持有（多会话 undo 条目捕获同一
    /// undo_disk_tree 后并发 redo 双双 pop），集合语义下先 drop 者会摘走
    /// 另一方仍需要的保护——计数到 0 才真正注销。
    gc_inflight_trees: parking_lot::Mutex<std::collections::HashMap<String, usize>>,
    /// // 钩子三槽（收拢 [`HooksState`]；字段语义见该类型）。
    hooks: HooksState,
    /// 内存四槽（收拢 [`MemoryState`]；字段语义见该类型）。
    memory: MemoryState,
    /// Capability tier (small-model-tool-robustness plan, a). Resolved at
    /// construction from the active model's `model_tier` config (see
    /// [`nemesis_types::capability`]). Drives tool-set size,
    /// validation-retry budget, and format-repair gating.
    /// `RwLock` so it can be re-resolved if the active model switches at runtime.
    tier: parking_lot::RwLock<nemesis_types::capability::ModelTier>,
    /// （devtool-upgrade）：plan/build 工作模式。Build=默认全量；
    /// Plan=只读白名单供给（build_tool_defs 第三过滤层）+ 分发端写类拦截
    /// （`handle_tool_call_at_depth` 入口，防 MCP/未知写工具与陈旧 defs
    /// 漏网）+ plans/ 写放行。运行时态不持久化（重启回 Build）；
    /// `/plan` `/build` 与 WSAPI `chat.set_mode` 双入口改同一份状态。
    /// Arc 化——同一槽与 present_plan 工具共享
    /// （PlanPresentHandle.mode，批准臂直接翻转），本侧读写经 Deref 零变化。
    mode: Arc<parking_lot::RwLock<crate::types::AgentMode>>,
    /// present_plan 审批结论槽（与工具共享 PlanPresentHandle；批次尾
    /// `remove` 按 session_key 消费——Rejected/Timeout 结构化终止本轮）。
    /// None = 工具未注册（headless 形态），消费点恒 None 零开销。
    plan_present: parking_lot::RwLock<Option<Arc<crate::loop_tools::PlanPresentHandle>>>,
    /// 事件广播发送端——模式切换后发布 `ModeChanged`（前端徽标
    /// 实时刷新；chat_id 缺省空 = 只进 SSE EventHub，不路由具体会话）。
    /// `None`（standalone / 未注入）→ 发布静默跳过（观察者通道空转是常态）。
    agent_event_tx: parking_lot::RwLock<
        Option<tokio::sync::broadcast::Sender<nemesis_types::agent::AgentEvent>>,
    >,
    /// 会话执行统计 sink——loop 内部计数（LLM 重试/
    /// 校验失败回灌/压缩成功）经 [`crate::session_stats::SessionStatsSink`]
    /// 上抛宿主聚合器（nemesisbot `session_stats` 装配注入）。`None`
    /// （standalone / 未注入）= 不统计，调用点零开销。
    session_stats:
        parking_lot::RwLock<Option<std::sync::Arc<dyn crate::session_stats::SessionStatsSink>>>,
    /// Work 时间线累加器（ChatPanel 长任务时间线改造）：turn
    /// 级「叙述+工具」按真实时序收拢，落盘随行（turn.rs 最终回复行）+
    /// `chat.work_current` 活查询。Arc 与 ToolEventHook 共享同一实例
    /// （factory 经 [`Self::work_recorder`] 取 clone 注入 hook）。按会话
    /// 键分桶（BUG-20261106-039：spawn/评审/续行与父 turn 并发共用本
    /// loop）；无桶 = 喂入静默忽略，未装配路径零开销。
    work_recorder: crate::work_timeline::WorkRecorder,
    /// wip 侧车（批二 A，2026-11-22）：turn 内执行现场逐事件落盘 + 重启
    /// 打断后下一轮一次性注入「中断现场恢复」。Arc 与 ToolEventHook 共享
    /// 同一实例（factory 经 [`Self::wip_journal`] 取 clone 注入 hook）；
    /// 注册点=turn 起点（`run_agent_loop_internal`），detached 子代理/
    /// 集群 worker 不注册 = 零写由构造保证。
    wip_journal: crate::wip_journal::WipJournal,
    /// 会话级强度 override（2026-11-09）：session_key → reasoning_effort
    /// （off/low/medium/high）。`chat.set_effort` 写入，仅内存态（重启清空
    /// 回落 config 模型级值）；取值点 run_loop chat_opts 组装处，优先级
    /// 会话 override > config 模型级。杂务通道（aux_chat_options 强制 off）
    /// 独立路径不受影响。
    effort_overrides: parking_lot::RwLock<HashMap<String, String>>,
    /// Path to config.json — the single source of truth for per-model
    /// `model_tier`. `None` in standalone mode (no config.json to watch). Set
    /// by `agent_factory`; used by `refresh_active_tier` / `check_config_reload`
    /// so dashboard-added models and CLI `model set-tier` are picked up live,
    /// with no stale snapshot.
    config_path: parking_lot::RwLock<Option<std::path::PathBuf>>,
    /// 会话独立配置 overlay 路径（项目会话独立配置分层装载批 3；`None` =
    /// 单文件旧行为——主 loop / 记录 loop / executor 子进程不绑定）。项目
    /// loop 装配点经 [`Self::set_config_overlay_path`] 绑定（先 overlay 后
    /// config_path 或反序两序都安全——两序都触发 force 重发布，合并视图
    /// 从当前两个路径现算）。文件缺席 = 合法态（惰性物化），与单文件行为
    /// 同语义；盘上变化走既有内容闸双锚（主档 raw + overlay_raw）。
    config_overlay_path: parking_lot::RwLock<Option<std::path::PathBuf>>,
    /// per-loop 附加隐藏表——自建 agent
    /// tool_policy（deny/hidden/allow 折算）的 loop 级供给闸输入。与 config
    /// `agents.hidden_tools` 在 [`Self::current_hidden_tools`] 单点合并，
    /// 供给闸（build_tool_defs）与 dispatch 闸天然双闸对齐；通配语义同
    /// `tool_name_matches_hidden`。空 = 零影响（主 loop / 项目 loop 不触碰）。
    extra_hidden_tools: parking_lot::RwLock<Vec<String>>,
    /// （connector 独占接管）：独占隐藏表供给器——闭包由装配方
    /// （nemesisbot agent_factory）注入，每次调用现扫连接器注册表（磁盘真相）
    /// 及 MCP 工具快照，返回当下应从工具面隐藏的**完整工具名清单**（独占
    /// server 前缀命中，扣除 sidecar 豁免；封禁语义照隐）。与
    /// `extra_hidden_tools`（全量替换槽）分槽的原因：①写者冲突—— 每次
    /// 全量替换，共用会互相清空；②语义分野——extra 是**绝对闸**（任何出处
    /// 都拒），独占是**出处感知闸**（`connector-binding` 通道的治理回灌放行，
    /// 见 tool_dispatch），消费点必须能区分两表。供给器缺省（项目 loop /
    /// 独立装配）= 空表 = 独占闸不生效。
    exclusive_hidden_provider:
        parking_lot::RwLock<Option<std::sync::Arc<dyn Fn() -> Vec<String> + Send + Sync>>>,
    /// （二轮复评）：per-loop tool_policy allow 白名单。非空 =
    /// 白名单语义——不在名单的工具不供给（build_tool_defs）且 dispatch 拒绝
    /// （双闸同源现读本槽）。取代旧「注册面 ∖ allow 折算进隐藏表」：折算只
    /// 吃注册期快照，MCP 热加载的新工具漏拦；槽值每回合现读，动态新工具
    /// 天然落闸。精确名匹配，不扩通配语法。空 = 零影响。
    tool_policy_allow: parking_lot::RwLock<Vec<String>>,
    /// 循环流程策略槽（WASM 样板工程，`policy` 模块承载设计定义）：
    /// 三策略 + 标题回调。三策略恒持实现——默认零逻辑哨兵（裁决
    /// `Builtin` → 宿主原逻辑路径），WASM 桥（PolicyBridge）激活
    /// 组件时整槽替换，桥故障回退 = 换回哨兵；全量替换语义镜像
    /// [`Self::set_extra_hidden_tools`]。标题槽例外为 `Option`——内置
    /// 路径依赖宿主 small_model 资源（形态对照，见 policy.rs）。
    compact_policy: parking_lot::RwLock<std::sync::Arc<dyn policy::CompactPolicy>>,
    final_judge_policy: parking_lot::RwLock<std::sync::Arc<dyn policy::FinalJudgePolicy>>,
    validation_policy: parking_lot::RwLock<std::sync::Arc<dyn policy::ValidationPolicy>>,
    title_callback: parking_lot::RwLock<Option<std::sync::Arc<dyn policy::TitleCallback>>>,
    /// （审计链源序闸，roadmap risk 3 回归修复 2026-11-28）：并行批
    /// batch_id → 1-permit FIFO 闸。批内各调用的安全段（limits/管线
    /// /guardian/凭据闸——审计链落账所在）经此闸按模型源序串行通过，
    /// 审计链事件顺序恢复 = 模型源序；真实执行（慢速并发段）在闸外。
    /// 注册/摘除在 [`precompute_parallel_batch`]，消费在 dispatch
    /// impl（`batch_gate_slot`）。非并行批（batch_id=None）不触表。
    batch_pipeline_gates: parking_lot::Mutex<
        std::collections::HashMap<String, std::sync::Arc<tokio::sync::Semaphore>>,
    >,
    /// typed checks 块捕获槽表：会话键 → 记录
    /// 槽。集群 worker 任务 run 前后 begin/take（`checks_capture` 模块文档
    /// 以此为语义依据）；并发任务按 session_key 精确归属互不串账。空表 =
    /// 零影响（主 loop / 项目 loop 不触碰；查表 miss 仅一次读锁 + 名单比对）。
    checks_capture: checks_capture::ChecksCaptureMap,
    /// 记录级 tier 钉死（自建 agent 档位契约）。`Some` = tier 以
    /// 记录为准——[`Self::refresh_active_tier`] 短路（config 重解析/换模型
    /// 不覆盖记录档位）；`None` = config 驱动（主/项目 loop 语义不变）。
    tier_override: parking_lot::RwLock<Option<nemesis_types::capability::ModelTier>>,
    /// prompt-pack pro：提示词体系选择。启动装配型——工厂按
    /// `agents.prompt_system` 注入；Pro 时工具描述走
    /// [`crate::prompt::tool_description`] 档位表（按 tier 取档），Classic
    /// 恒回落注册表原文（字节不变）。缺省 Classic。
    prompt_system: parking_lot::RwLock<crate::prompt::PromptSystem>,
    /// （devtool-upgrade）：分层价目表（workspace/data）。三级
    /// context_window 解析链的第级——config 未显式配置 `context_window`
    /// 时按价目表 `max_input_tokens` 猜。`None`（未注入/打开失败）→ 直接落到
    /// fallback（[`FALLBACK_CONTEXT_WINDOW`]）。
    pricing_store: parking_lot::RwLock<Option<std::sync::Arc<nemesis_data::PricingStore>>>,
    /// （devtool-upgrade）：共享 LspManager 单例（与 LspTool 同一
    /// 实例，见 SharedResources.lsp_manager）。编辑后诊断回灌（修复
    /// 闭环）用它同步文档 + 等诊断。`None`（未注入 / standalone）→ 反馈
    /// 静默跳过。Set via `set_lsp_manager` by the agent factory.
    #[cfg(feature = "lsp")]
    lsp_manager: parking_lot::RwLock<Option<Arc<nemesis_lsp::LspManager>>>,
    /// 会话级诊断采集登记（跨文件聚合 + stale 过滤
    /// 状态面）。语义与生命周期见 `config_watch::DiagnosticsTouchRegistry`
    /// ——仅声明/初始化挂靠于此（结构体字段），逻辑全在 config_watch.rs
    /// （计划 §冲突面登记：诊断域改动不进 loop.rs 主体）。
    #[cfg(feature = "lsp")]
    diagnostics_touched: parking_lot::Mutex<config_watch::DiagnosticsTouchRegistry>,
    /// 自定义 slash 命令表路径（`config.commands.json`；主 agent 专用，集群
    /// agent 不接——命令不该跨节点复制，同 hooks 挂账决策）。
    /// 自定义命令表热重载器（HotReloader 统一收编，原
    /// path/mtime/cache 三字段手写 mtime 模式收编为一行声明）。
    commands_hot:
        parking_lot::RwLock<Option<nemesis_config::HotReloader<nemesis_config::CommandsConfig>>>,
    /// hooks 方言桥：PreCompact/PostCompact 触发用。
    /// SessionEnd 经 SessionEndHookManager（factory 清理点直接调桥）。
    cc_bridge: parking_lot::RwLock<Option<std::sync::Arc<crate::cc_hooks::CcHookBridge>>>,
    /// root directory for tool-result spill files
    /// (`<home>/logs/spill`). `None` disables spilling (results fall back to
    /// the prune tier). Set via `set_spill_root` by the agent factory.
    spill_root: parking_lot::RwLock<Option<std::path::PathBuf>>,
    /// root directory for compaction archive files (B3: expected
    /// `<workspace>/logs/compaction`). `None` disables archiving (summary
    /// adoption keeps its pre-B3 shape). Set via `set_compaction_archive_root`
    /// by the agent factory.
    compaction_archive_root: parking_lot::RwLock<Option<std::path::PathBuf>>,
    /// (.2): skills loader for the catalog digest. `None` disables the
    /// digest injection entirely. Set via `set_skills_loader`.
    skills_loader: parking_lot::RwLock<Option<Arc<nemesis_skills::loader::SkillsLoader>>>,
    /// (.2): digest emission handle. Round-5: stateless under
    /// merged-snapshot semantics (sections re-render from disk every build;
    /// the old per-session hash map gated nothing and was removed — see
    /// skills_digest.rs module doc).
    skills_digest_state: std::sync::Arc<crate::skills_digest::DigestState>,
    /// （2026-12-13 稳定上下文前置与缓存命中优化）skills 目录启动快照：
    /// 技能目录**会话级**基线快照（每会话首次 build 落基线——BUG-20261217-010：
    /// 旧形态 loop 级 OnceLock 在主 loop 多会话共享（L6++ 对话组）时，后开会话
    /// 被先开会话的基线污染——其首轮即见「运行期更新」节且注记谎称「本会话
    /// 中途装卸过技能」。键 = session_key（缺席落 "" 键，与
    /// [`crate::skills_digest::DigestState`] 的 seen map 同款键形态与无上界
    /// 取舍）。前置稳定块中的 skills 目录节与该会话基线逐字节相等 → 该节
    /// 零字节（system#1 已有等价信息，去重）；不同 → 渲染「运行期更新」节
    /// （装卸技能可见）。基线对每会话恒定 = 更新检测始终对比该会话启动时刻。
    skills_startup_digest: parking_lot::RwLock<std::collections::HashMap<String, String>>,
    /// 自学习铺路批次一（2026-11-24）：active 洞察注入段渲染闭包。
    /// 闭包形态而非类型依赖——forge 是本 crate 的**可选** feature，
    /// 直接依赖 nemesis-forge 类型会破坏裁剪；装配点（bot agent_factory，
    /// feature=forge 时）把台账渲染闭包注入进来。`None` = 不注入（段
    /// 缺席零字节）。每 build 调用一次，从盘重渲（merged snapshot 字节
    /// 稳定语义与 skills digest 同款）。Set via
    /// `set_insights_section_source`.
    insights_section_source:
        parking_lot::RwLock<Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>>,
    /// 知识库重定向（天工系统 v1）：TIANGONG 存在性声明注入段渲染闭包。
    /// 闭包缺席（headless 未装配 / 测试 / 项目 loop / 集群 worker——v1
    /// 覆盖面 main + selfbuilt）= 段缺席零字节；开关关（fail-closed）=
    /// 闭包内返回 None 同样零字节。每 build 调用一次，经 KnowledgeHandle
    /// mtime 缓存从盘读——knowledge.set 写盘后下一轮即生效。Set via
    /// `set_knowledge_section_source`.
    knowledge_section_source:
        parking_lot::RwLock<Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>>,
    /// 本机开发环境工具链资源库注入闭包（`config.dev_env.json`，mtime 热缓存）。
    /// 闭包缺席或开关关或无就绪项 = 段缺席零字节；VM Guest 档（`exec_env_resolver`
    /// 非空）自动跳过防误导模型；属本机用户可信配置，不受 `InstructionTrust::Isolated` 过滤。
    /// Set via `set_dev_env_section_source`.
    dev_env_section_source:
        parking_lot::RwLock<Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>>,
    /// 知识库句柄（2026-12-07 发现②最小修）：指令链水合与触碰失效的
    /// redirect 依据（镜像优先读三件套）。与 knowledge_section_source 同
    /// 面注入——v1 覆盖 main + selfbuilt + 项目 loop（集群 worker 无知识
    /// 库面不接线）；`None` = 旧形态（本地直读）逐字节一致。Set via
    /// `set_knowledge_handle`.
    knowledge_handle: parking_lot::RwLock<Option<Arc<crate::knowledge::KnowledgeHandle>>>,
    /// per-session message inbox for Queue/Steer modes. Unused in
    /// Reject mode (kept anyway — trivial cost, simplifies mode switching).
    inbox: crate::inbox::SharedInbox,
    /// abort handles of the Queue/Steer pump's spawned turn
    /// tasks. The pump itself is aborted by the adapter on stop; without
    /// tracking, those spawned turns would be orphaned and keep publishing
    /// replies after the "stop()". `stop` aborts them (mirrors the serial
    /// pump where aborting the one task killed the in-flight turn). Reject
    /// mode never spawns — stays empty.
    turn_task_handles: parking_lot::Mutex<Vec<tokio::task::AbortHandle>>,
    /// workspace root for the AGENTS.md/CLAUDE.md instruction
    /// chain. `None` disables the instructions section of the merged
    /// context digest.
    workspace_root: parking_lot::RwLock<Option<std::path::PathBuf>>,
    /// 项目附加放行目录清单（2026-12-08 单一真相源）：装配期仅由项目 loop
    /// 从 `AgentLoopSpec::extra_dirs`（用户注册表 `projects.json` 的
    /// `extra_dirs`）注入；主/集群/headless/自建记录 loop 保持空 Vec。与
    /// `WorkspaceBoundary::extra_roots` 刻意分离——后者混入 Bot 域内部放行根
    /// （`agent_home`、`<ws>/agents`、知识库重定向根），不得作为用户附加目录
    /// 暴露给模型。每轮 `# Environment` 快照与越界拒绝纠偏同读本字段。
    workspace_extra_dirs: parking_lot::RwLock<Vec<std::path::PathBuf>>,
    /// vault 域绑定 sidecar 权威路径（`<主workspace>/config/config.vault.json`；
    /// 路径分裂修复 2026-11-11：此前 dispatch 闸从 config.json 同目录
    /// 推导——与 CLI `vault bind` 写入侧（workspace config 目录）路径分裂，
    /// 绑定生产永不生效）。装配点显式注入（agent_factory 主/集群/项目三
    /// builder 同源主 workspace——项目 loop 的 workspace_root 是项目目录，
    /// 不可作推导根）。`None` = dispatch 闸回落 config.json 同目录（测试/
    /// 裸装配旁路形态；生产恒注入）。
    vault_domain_config_path: parking_lot::RwLock<Option<std::path::PathBuf>>,
    /// 会话资产区根（`agents/<id>/home` 树所在 workspace）。`None` = 回落
    /// workspace_root（主/集群/headless loop 的 workspace_root 就是资产区
    /// 根，行为不变）；项目 loop 构造时注入主 workspace——项目 loop 的
    /// workspace_root 是项目目录（用户真实工作树），资产区树不得落进去
    /// （2026-11-16 污染修复；vault_domain_config_path 同族先例：项目 loop
    /// 不可从 workspace_root 推导的根一律显式注入）。
    session_home_root: parking_lot::RwLock<Option<std::path::PathBuf>>,
    /// 用户画像存储根（`<主workspace>/config/user_profile.json` 所在
    /// workspace）。`None` = 回落 workspace_root（主/集群/headless loop 的
    /// workspace_root 就是画像根，行为不变）；项目 loop 构造时注入主
    /// workspace——项目 loop 的 workspace_root 是项目目录（用户真实工作
    /// 树），画像资产在主 workspace（vault_domain_config_path/
    /// session_home_root 同族先例：项目 loop 不可从 workspace_root 推导的
    /// 根一律显式注入；2026-11-24 项目会话画像注入缺口修复）。
    profile_root: parking_lot::RwLock<Option<std::path::PathBuf>>,
    /// 用户画像 scope（双 scope 拆分 2026-11-25）：本 loop 注入**哪份**
    /// 画像——Dialogue = `config/user_profile.json`（对话会话，默认），
    /// Project = `config/user_profile_project.json`（项目会话）。两份文件
    /// 独立水线/独立采集（nemesis-forge 拆分纪律）；注入侧按 loop 归属
    /// 选择，项目 loop 装配时 `set_profile_scope(Project)`（主 workspace
    /// 根 + 项目 scope = 读项目画像文件），主/集群/headless 默认 Dialogue
    /// 行为不变。scope 在装配期钉死、运行期不切（无热切需求——会话归属
    /// loop 归属是静态事实），mtime 缓存键含 scope 兜底防未来热切串值。
    profile_scope: parking_lot::RwLock<ProfileScope>,
    /// VM 档执行环境注记 resolver（审计收口）。`Some` 时每轮
    /// build_messages 调用一次，非空返回值作为一行追加进 # Environment
    /// 快照（bot 侧安装：档位 per-call 现读，vm 档返回 guest 路径语义行，
    /// process 档返回空串 = 字节不变）。`None`（headless/测试/未装配）=
    /// 零行为差异。nemesis-agent 不识 VM 概念，注记内容由宿主侧决定。
    exec_env_resolver:
        parking_lot::RwLock<Option<std::sync::Arc<dyn Fn() -> String + Send + Sync>>>,
    /// 工作区指令信任档（见
    /// [`crate::workspace_instructions::InstructionTrust`]）。缺省 Trusted
    /// ——主/集群 loop 不经显式注入即为主循环行为；项目 loop 装配时按注册
    /// 表条目 × 全局策略注入。运行中经 `projects.trust` WSAPI 热更新。
    instruction_trust: parking_lot::RwLock<crate::workspace_instructions::InstructionTrust>,
    /// (devtool-upgrade): fs-watcher keep-alive handle. `None` =
    /// not started / disabled / failed (warn-once). Callbacks hold a
    /// Weak<AgentLoop> (handle lives INSIDE the loop — Arc would cycle).
    fs_watcher: parking_lot::RwLock<Option<crate::fs_watcher::WatcherHandle>>,
    /// externally-changed workspace files observed since the last
    /// build_messages drain (capped; one-shot — drained on next build).
    external_changes: parking_lot::Mutex<Vec<String>>,
    /// agent-authored writes (write_file/edit_file) for the self-write
    /// window — watcher events for these paths within
    /// [`crate::fs_watcher::SELF_WRITE_WINDOW`] are dropped (the agent knows
    /// what it just wrote). Normalized workspace-relative lowercase.
    // pub(crate) so sibling test modules (fs_watcher/tests.rs) can age
    // entries past the self-write window without sleeping.
    pub(crate) recent_self_writes:
        parking_lot::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    /// Full-review: context-snapshot message role ("user" default;
    /// "system" restores the pre shape for strict chat templates that
    /// reject adjacent user/user pairs).
    snapshot_role: parking_lot::RwLock<String>,
    /// codemode（默认开 + 热生效联动）：装配期构造并 set_loop
    /// 的 code_run 工具实例。enabled 开关切的是注册表成员资格（本实例的
    /// register/remove，见 config_watch::sync_codemode_registration），不是
    /// 重建——timeout/memory 是构造期值，改键需 loop 重建生效。feature
    /// 关/Android 时字段整体缺席。
    #[cfg(all(feature = "codemode", not(target_os = "android")))]
    code_run_tool: parking_lot::RwLock<Option<std::sync::Arc<crate::code_run::CodeRunTool>>>,
    /// (refinement): whether interactive approval (desktop popup
    /// adapter wired to the auditor by the gateway) is reachable. Rendered
    /// into the merged context snapshot's `# Runtime Policy` section. The
    /// guardian line reads the security plugin's live judge; the tier line
    /// reads the live capability tier — all three are state (no clocks), so
    /// the section renders deterministically: same state ⇒ same bytes.
    interactive_approval: parking_lot::RwLock<bool>,
    /// （devtool-upgrade）：当前轮客户端上报的「当前打开文件」路径
    /// （WSAPI `chat.send` data.open_files → metadata["open_files"] → bus 全链
    /// 路透传，解析走 nemesis-types::channel:open_files_from_metadata 单点）。
    /// Ephemeral per-turn：`process_admitted` 进轮前 set、出轮后 clear。
    /// 按 session_key 分桶（BUG-20261125-068，BUG-20261120-013 同族根修）：
    /// V5 统一泵「跨会话并发、同会话保序」是结构不变量，loop 级单槽会让
    /// A 会话 set 的路径被 B 会话覆写（A 的请求注入 B 的文件——跨会话串
    /// 漏）、B set 后 A 出轮整槽 clear（B 的上下文丢失）——与
    /// response_degradation 旧形态完全同族。各写各键，build 只取本键。
    /// build_messages 渲染进 merged digest section（空 = 无 section，字节
    /// 稳定）；digest 内容随既有 InjectionRecord 台账落账 → 字节级回放免费
    /// 一致。只存路径不读内容（annotation 语义）。
    pending_open_files: parking_lot::Mutex<HashMap<String, Vec<String>>>,
    /// 对话生成：当前轮 workflow_edit 注入目标（WSAPI
    /// `chat.send` data.workflow_edit → metadata["workflow_edit"]，解析走
    /// nemesis-types::channel:workflow_edit_from_metadata 单点）。与
    /// pending_open_files 同款 per-turn ephemeral + 按 session_key 分桶
    /// 生命周期（BUG-20261125-068：并发窗口单槽互覆/误清）。Some 才进表
    /// （None = remove 本键）；build_messages 渲染能力表/当前定义 section。
    /// 引擎引用只服务「已注册工作流」的当前定义读取；no-workflow 编译下
    /// 整个字段消失。
    pending_workflow_edit:
        parking_lot::Mutex<HashMap<String, nemesis_types::channel::WorkflowEditTarget>>,
    /// 建设：惰性 schema 供给的 per-session
    /// 解锁账（tools_schema_get 取回成功的工具名，按解锁顺序 append、只增
    /// 不减、去重）。schema_unlock_section 渲染累积注记的落点——
    /// append-only 保证字节前缀稳定（prompt cache 只失效尾部）。进程内存
    /// 态：重启即清，模型重取即回（诚实边界，不持久化）。有界（
    /// BUG-20261212-041）：超 compact::SESSION_STATE_MAX_ENTRIES（512）
    /// 时按 anchor LRU 逐出最旧会话——本账是活会话拿到完整 schema 的唯一
    /// 供给面（工具定义折叠会话无关），不用整体 clear 打掉全部活会话。
    tool_schema_unlocks:
        parking_lot::RwLock<std::collections::HashMap<String, tool_defs::SchemaUnlocks>>,
    /// 对话生成：工作流引擎引用（渲染 workflow_edit 命名会话的当前定义块 +
    /// agent_factory 装配；None = 引擎未装配，命名会话诚实注明）。
    #[cfg(feature = "workflow")]
    workflow_engine:
        parking_lot::RwLock<Option<std::sync::Arc<nemesis_workflow::engine::WorkflowEngine>>>,
    /// 配置世代快照：当前已发布代（None = standalone /
    /// 绑定后从未发布成功）。读者经 `config_generation()` 持 Arc 引用（代内
    /// 恒一致）；发布点唯一三处（绑定强制 / round start mtime 闸 / 模型切换
    /// 对账），读者绝不发布——「执行开始钉代（嵌套不跨代）」由发布点分布
    /// 保证。裸 mtime 锚 `config_mtime` 已退役并入代对象（mtime 与内容同源
    /// 携带）。机制与刻意偏差见 `loop/config_gen.rs` 模块文档。
    config_gen: parking_lot::RwLock<Option<std::sync::Arc<config_gen::ConfigGeneration>>>,
    /// 用户画像注入段缓存（B 线动态注入）：`(profile_mtime_ns,
    /// 渲染段)`。build_messages 每轮按 `<workspace>/config/user_profile.json`
    /// mtime 门控重读——sweep 学习 / veto / disable 即时生效，文件未变时
    /// 走缓存（零磁盘 IO、字节稳定）。mtime 读取失败（文件不存在）缓存
    /// `None`。config 侧 `user_profile.enabled` 开关每次门控未命中时现读
    /// （config.json mtime 已有独立检测，开关热生效路径经它兜底）。
    /// forge 裁剪：读写点全在 forge 门控块内，字段随门（否则关 forge
    /// 组合下「field never read」假警告）。
    #[cfg(feature = "forge")]
    user_profile_cache: parking_lot::RwLock<((Option<u128>, Option<u128>, ProfileScope), String)>,
    /// （cache-warmer）：会话 → 最近一次成功 LLM 请求的字节级快照（warm
    /// 重放候选）。仅 `agents.cache_warmer.enabled=true` 时被写入（默认关 =
    /// 永空）；逻辑全在 cache_warmer.rs（计划 §冲突面登记：warmer 域改动
    /// 不进 loop.rs 主体）。
    warm_candidates: parking_lot::Mutex<HashMap<String, cache_warmer::WarmCandidate>>,
    /// (devtool-upgrade)：小模型专职杂务通道（`agents.small_model`）。
    /// 手动 compact（`/compact`）的摘要调用优先走它（省 token——摘要不需
    /// 要旗舰档智力）；未配置 = `None`，诚实回退主模型。自动压缩（质量敏感）
    /// 刻意不消费本字段，维持主模型。工厂在 loop 构造后从 config 解析装配；
    /// （2026-11-20 C2 热生效语义）注入 resolver 后由
    /// `check_config_reload` 新代发布时热换（见 `sync_small_model_slot`）。
    small_model: parking_lot::RwLock<Option<SmallModelSlot>>,
    /// （2026-11-20 C2 热生效）：小模型槽热换 resolver——bot 层装配期注入
    ///（捕获 workspace，provider 构造细节不过 crate 边界）。每次 config 新代
    /// 发布时由 `sync_small_model_slot` 调用：传 typed Config + 键原文，
    /// 返回新槽或 None（解析失败）。`None` 槽字段 = 未注入（headless/
    /// 项目 loop 装配可选择性注入；不注入 = 装配期形态冻结，旧语义）。
    small_model_resolver: parking_lot::RwLock<
        Option<
            std::sync::Arc<
                dyn Fn(&nemesis_config::Config, &str) -> Option<(Arc<dyn LlmProvider>, String)>
                    + Send
                    + Sync,
            >,
        >,
    >,
    /// spawn 共享槽的 loop 侧镜像（角色目录与分档供给）：与
    /// SpawnTool 持有同一 `Arc<OnceLock<SpawnFn>>`（factory 组装后
    /// `set_spawn_slot` 注入），供 `client_spawn`（WSAPI `chat.spawn`）绕过
    /// 工具表直接驱动同一 detached 通道。`None` = standalone/未注入 →
    /// client_spawn 诚实拒绝。
    spawn_slot: parking_lot::RwLock<
        Option<std::sync::Arc<std::sync::OnceLock<crate::loop_tools::SpawnFn>>>,
    >,
    /// 子代理可见性：本 loop 的宿主形态标识（`main` /
    /// `project:{pid}` / `agent:{id}`）。集群 delegate 任务入册
    /// （`save_async_continuation` → `subagent_registry`）时抄给注册表
    /// `loop_origin` 字段——详情/列表视图按它区分「哪个宿主委派的跨节点
    /// 任务」。factory 组装后 `set_loop_origin` 注入；缺省 `main`（主 loop
    /// 形态与其 spawn 闭包硬编码一致，standalone 测试形态同值）。
    loop_origin: parking_lot::RwLock<String>,
    /// 语音 realtime：语音对话模式提示词注入开关。gateway 侧把
    /// `chat.realtime.voice_prompt` 热态经 `set_voice_prompt` 接线（仿 estop
    /// late-binding 模式）；`build_messages` 每轮读取，`true` 且 tier≠mini 才
    /// 渲染 section（关 = 无 section = prompt 字节不变，cache 不动）。
    /// `None`（standalone / 未装配）= 永不注入。
    voice_prompt: parking_lot::RwLock<Option<Arc<std::sync::atomic::AtomicBool>>>,
    /// 写后钩子的路径解析基点——与工具表同一
    /// `Arc<WorkspaceBoundary>` 实例（factory 注入）。写后钩子（format-on-
    /// save、诊断回灌）此前从**原始 args** 抠 path：模型给相对路径而 cwd
    /// 与工作区根不一致时，钩子摸到的是 cwd 下的同名文件（误格式化/误诊
    /// 断）——两套依据。钩子处用 [`crate::loop_tools::resolve_tool_path`]
    /// + 本字段重算 = 执行器与钩子同一落点。
    ///
    /// `None` = 无界形态（resolve 按原样透传）。
    workspace_boundary: parking_lot::RwLock<Option<Arc<crate::loop_tools::WorkspaceBoundary>>>,
    /// （项目 home 收编）：plan 模式产物根。`Some(dir)` =
    /// 项目会话放行 `<agent_home>/plans`（项目目录/plans 是高危
    /// 禁写，计划产物只落 Bot 域 home）；`None` = 回落
    /// `workspace_root/plans`（主会话旧行为，逐字节不变）。
    plan_products_root: parking_lot::RwLock<Option<std::path::PathBuf>>,
    /// （集群无人值守硬化）：per-session token 预算账本（累计 + soft
    /// 一次性闩）。类型与 seed 防双计语义见 [`crate::token_budget`]；接线
    /// 全在 loop/token_budget.rs（计划 §冲突面登记：预算域改动不进
    /// loop.rs 主体）。
    token_budget: crate::token_budget::SessionTokenBudgetLedger,
    /// （无人值守）：per-model 翻倍阶梯学习缓存——撞顶后
    /// 记录该模型实际需要的 max_tokens，后续轮次/后续 turn 直接从 floor
    /// 起步不再烧撞顶轮。config.json mtime 变化清空（用户显式改配置 =
    /// 重置学习）。语义与接线见 loop/length_escalation.rs。
    escalated_floors: parking_lot::Mutex<HashMap<String, u64>>,
    /// （重评估）：工具调用三态 WAL。`None`（standalone /
    /// 未装配 / `agents.turn_wal=false`）= 不落盘；gateway 装配期经
    /// `set_turn_wal` 注入（仿 estop late-binding 模式），dispatch 三态
    /// 写入 + 启动恢复扫描消费。
    turn_wal: parking_lot::RwLock<Option<Arc<crate::turn_wal::TurnWal>>>,
}

/// （凭据 vault）：provider 重建装配合同。Auth 凭据索要卡撤除后
/// （BUG-20261123-012），唯一消费方 = 专家/项目 spawn 闭包的 provider
/// 预热（`reload_provider`）；`credential_request_fields` 随卡撤除删去。
pub trait ProviderReloader: Send + Sync {
    /// 重建 provider 并返回（provider, 规范模型名）对。`patch_alias` Some =
    /// 先把该条目 api_key 原子改写为 `vault:<alias>`（raw JSON patch，不经
    /// typed round-trip——typed save 抹 untyped per-model 键的先例）再重读
    /// 装配；None = 直接重读装配。失败 = Err（诚实报错）。规范模型名 =
    /// resolve 剥离 provider 前缀后的 wire 名（与主装配 `resolution.model_name`
    /// 同源）——调用方直接消费返回的名字，不得把入参别名原样当模型名上行
    /// wire（带厂商前缀的别名会被对端拒识，BUG-20261130-003 实录）。
    fn reload_provider(
        &self,
        model: &str,
        patch_alias: Option<&str>,
    ) -> Result<(Arc<dyn LlmProvider>, String), String>;
}

impl AgentLoop {
    /// Create a new agent loop with the given provider and configuration (standalone mode).
    pub fn new(provider: Box<dyn LlmProvider>, config: AgentConfig) -> Self {
        let model = config.model.clone();
        info!("[AgentLoop] Created in standalone mode, model={}", model);
        Self {
            provider: parking_lot::RwLock::new(Arc::from(provider)),
            active_model: parking_lot::RwLock::new(config.model.clone()),
            response_degradation: parking_lot::Mutex::new(HashMap::new()),
            tools: parking_lot::RwLock::new(HashMap::new()),
            config,
            outbound_tx: None,
            registry: None,
            state_manager: None,
            session_store: None,
            chat_seq_lookup: parking_lot::RwLock::new(None),
            running: AtomicBool::new(false),
            stop_token: tokio_util::sync::CancellationToken::new(),
            session_busy: parking_lot::Mutex::new(HashMap::new()),
            rate_limit_status: parking_lot::Mutex::new(HashMap::new()),
            concurrent_mode: ConcurrentMode::Reject,
            reinject_tx: parking_lot::RwLock::new(None),
            queue_size: crate::inbox::DEFAULT_QUEUE_SIZE,
            discipline: parking_lot::RwLock::new(None),
            receipt_key: crate::tool_receipts::ReceiptKey::generate(),
            max_continuation_permits: 0,
            continuation_semaphore: None,
            turn_permits: None,
            max_concurrent_turns: 0,
            summarizing: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            compact_state: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            compaction_in_flight: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            channel_manager_channels: parking_lot::Mutex::new(Vec::new()),
            sent_in_round: SentInRoundTracker::new(),
            route_resolver: None,
            identity_links: HashMap::new(),
            observer_callback: None,
            continuation_manager: None,
            cluster: None,
            observer_manager: None,
            security: SecurityState {
                #[cfg(feature = "security")]
                security_plugin: None,
                #[cfg(not(feature = "security"))]
                security_plugin: None,
                checkpoint_store: parking_lot::RwLock::new(None),
                estop: parking_lot::RwLock::new(None),
                approval_responder: parking_lot::RwLock::new(None),
                question_responder: parking_lot::RwLock::new(None),
                question_asker: parking_lot::RwLock::new(None),
                doom_director_hook: parking_lot::RwLock::new(None),
                credential_broker: parking_lot::RwLock::new(None),
                credential_card_guard: Arc::new(
                    crate::r#loop::credential_injection::CredentialCardGuard::new(),
                ),
                #[cfg(feature = "security")]
                approval_auto: parking_lot::RwLock::new(None),
                #[cfg(feature = "security")]
                credential_auto: parking_lot::RwLock::new(None),
            },
            mcp_manager: None,
            mcp_sync_hook: parking_lot::Mutex::new(None),
            browser_profile: None,
            mcp_tool_snapshot: Arc::new(parking_lot::RwLock::new(Vec::new())),
            data_store: None,
            forge: None,
            cancel_tokens: dashmap::DashMap::new(),
            mandate_guard: parking_lot::RwLock::new(None),
            turn_counter: std::sync::atomic::AtomicUsize::new(0),
            in_flight_turns: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            work_timeline: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            draining: std::sync::atomic::AtomicBool::new(false),
            turn_file_changes: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            turn_deliverables: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            rewind_undo_stacks: parking_lot::Mutex::new(HashMap::new()),
            instruction_claims: parking_lot::Mutex::new(HashMap::new()),
            pending_instructions: parking_lot::Mutex::new(HashMap::new()),
            gc_inflight_trees: parking_lot::Mutex::new(std::collections::HashMap::new()),
            hooks: HooksState {
                tool_hooks: parking_lot::RwLock::new(crate::hooks::ToolHookManager::new()),
                llm_hooks: parking_lot::RwLock::new(crate::hooks::LlmHookManager::new()),
                lifecycle_hooks: parking_lot::RwLock::new(crate::hooks::LifecycleHookManager::new()),
            },
            memory: MemoryState {
                memory_executor: parking_lot::RwLock::new(None),
                #[cfg(feature = "memory")]
                memory_inject_manager: parking_lot::RwLock::new(None),
                #[cfg(not(feature = "memory"))]
                memory_inject_manager: parking_lot::RwLock::new(None),
                memory_inject_cfg: parking_lot::RwLock::new((false, 3)),
                memory_inject_domain_resolver: parking_lot::RwLock::new(None),
                #[cfg_attr(not(feature = "memory"), allow(dead_code))]
                tool_vec_cache: parking_lot::RwLock::new(std::collections::HashMap::new()),
            },
            tier: parking_lot::RwLock::new(nemesis_types::capability::ModelTier::Big),
            mode: std::sync::Arc::new(parking_lot::RwLock::new(crate::types::AgentMode::Build)),
            agent_event_tx: parking_lot::RwLock::new(None),
            session_stats: parking_lot::RwLock::new(None),
            work_recorder: crate::work_timeline::WorkRecorder::default(),
            wip_journal: crate::wip_journal::WipJournal::default(),
            effort_overrides: parking_lot::RwLock::new(HashMap::new()),
            config_path: parking_lot::RwLock::new(None),
            config_overlay_path: parking_lot::RwLock::new(None),
            extra_hidden_tools: parking_lot::RwLock::new(Vec::new()),
            exclusive_hidden_provider: parking_lot::RwLock::new(None),
            tool_policy_allow: parking_lot::RwLock::new(Vec::new()),
            compact_policy: parking_lot::RwLock::new(std::sync::Arc::new(
                policy::BuiltinCompactPolicy,
            )),
            final_judge_policy: parking_lot::RwLock::new(std::sync::Arc::new(
                policy::BuiltinFinalJudgePolicy,
            )),
            validation_policy: parking_lot::RwLock::new(std::sync::Arc::new(
                policy::BuiltinValidationPolicy,
            )),
            title_callback: parking_lot::RwLock::new(None),
            checks_capture: parking_lot::RwLock::new(HashMap::new()),
            batch_pipeline_gates: parking_lot::Mutex::new(std::collections::HashMap::new()),
            tier_override: parking_lot::RwLock::new(None),
            prompt_system: parking_lot::RwLock::new(crate::prompt::PromptSystem::Classic),
            pricing_store: parking_lot::RwLock::new(None),
            #[cfg(feature = "lsp")]
            lsp_manager: parking_lot::RwLock::new(None),
            #[cfg(feature = "lsp")]
            diagnostics_touched: parking_lot::Mutex::new(
                config_watch::DiagnosticsTouchRegistry::default(),
            ),
            commands_hot: parking_lot::RwLock::new(None),
            cc_bridge: parking_lot::RwLock::new(None),
            spill_root: parking_lot::RwLock::new(None),
            compaction_archive_root: parking_lot::RwLock::new(None),
            plan_present: parking_lot::RwLock::new(None),
            skills_loader: parking_lot::RwLock::new(None),
            skills_digest_state: std::sync::Arc::new(crate::skills_digest::DigestState::new()),
            skills_startup_digest: parking_lot::RwLock::new(std::collections::HashMap::new()),
            insights_section_source: parking_lot::RwLock::new(None),
            knowledge_section_source: parking_lot::RwLock::new(None),
            dev_env_section_source: parking_lot::RwLock::new(None),
            knowledge_handle: parking_lot::RwLock::new(None),
            inbox: std::sync::Arc::new(crate::inbox::Inbox::new(crate::inbox::DEFAULT_QUEUE_SIZE)),
            turn_task_handles: parking_lot::Mutex::new(Vec::new()),
            workspace_root: parking_lot::RwLock::new(None),
            workspace_extra_dirs: parking_lot::RwLock::new(Vec::new()),
            vault_domain_config_path: parking_lot::RwLock::new(None),
            session_home_root: parking_lot::RwLock::new(None),
            profile_root: parking_lot::RwLock::new(None),
            profile_scope: parking_lot::RwLock::new(ProfileScope::default()),
            exec_env_resolver: parking_lot::RwLock::new(None),
            instruction_trust: parking_lot::RwLock::new(
                crate::workspace_instructions::InstructionTrust::Trusted,
            ),
            fs_watcher: parking_lot::RwLock::new(None),
            external_changes: parking_lot::Mutex::new(Vec::new()),
            recent_self_writes: parking_lot::Mutex::new(std::collections::HashMap::new()),
            snapshot_role: parking_lot::RwLock::new("user".to_string()),
            #[cfg(all(feature = "codemode", not(target_os = "android")))]
            code_run_tool: parking_lot::RwLock::new(None),
            interactive_approval: parking_lot::RwLock::new(false),
            pending_open_files: parking_lot::Mutex::new(HashMap::new()),
            pending_workflow_edit: parking_lot::Mutex::new(HashMap::new()),
            tool_schema_unlocks: parking_lot::RwLock::new(std::collections::HashMap::new()),
            #[cfg(feature = "workflow")]
            workflow_engine: parking_lot::RwLock::new(None),
            config_gen: parking_lot::RwLock::new(None),
            #[cfg(feature = "forge")]
            user_profile_cache: parking_lot::RwLock::new((
                (None, None, ProfileScope::default()),
                String::new(),
            )),
            warm_candidates: parking_lot::Mutex::new(HashMap::new()),
            small_model: parking_lot::RwLock::new(None),
            small_model_resolver: parking_lot::RwLock::new(None),
            spawn_slot: parking_lot::RwLock::new(None),
            loop_origin: parking_lot::RwLock::new("main".to_string()),
            voice_prompt: parking_lot::RwLock::new(None),
            workspace_boundary: parking_lot::RwLock::new(None),
            plan_products_root: parking_lot::RwLock::new(None),
            token_budget: crate::token_budget::SessionTokenBudgetLedger::default(),
            escalated_floors: parking_lot::Mutex::new(HashMap::new()),
            turn_wal: parking_lot::RwLock::new(None),
        }
    }
    /// 语音对话提示词开关 late-binding（gateway 装配；仿 estop 模式）。
    /// 传 `Arc<AtomicBool>` 共享热态——`chat_config_set` 改内存热态，这里
    /// 无需重绑即被下一轮 build_messages 读到。
    pub fn set_voice_prompt(&self, flag: Arc<std::sync::atomic::AtomicBool>) {
        *self.voice_prompt.write() = Some(flag);
    }

    /// 装配写后钩子的路径解析边界（factory 在
    /// loop 构造后注入，与工具表同一 `Arc` 实例——同源）。
    pub fn set_workspace_boundary(&self, boundary: Arc<crate::loop_tools::WorkspaceBoundary>) {
        *self.workspace_boundary.write() = Some(boundary);
    }

    /// （项目 home 收编）：装配侧注入 plan 模式产物根
    /// （项目 loop = `<agent_home>/plans`；主/集群/headless 不注入 = 回落
    /// workspace_root/plans 旧行为）。`plan_mode_write_allowed` 与拒绝
    /// 文案、/plan 切换回执同读本槽——同源。
    pub fn set_plan_products_root(&self, root: std::path::PathBuf) {
        *self.plan_products_root.write() = Some(root);
    }

    /// 测试观察口（生产路径只写不读快照——dispatch 处局部克隆）。
    #[cfg(test)]
    pub(crate) fn hook_boundary_for_test(
        &self,
    ) -> Option<Arc<crate::loop_tools::WorkspaceBoundary>> {
        self.workspace_boundary.read().clone()
    }

    /// turn WAL late-binding（gateway 装配；仿 estop 模式）。装配后
    /// dispatch 三态写入生效；启动恢复扫描见 run_bus_impl 的恢复循环。
    pub fn set_turn_wal(&self, wal: Arc<crate::turn_wal::TurnWal>) {
        *self.turn_wal.write() = Some(wal);
    }

    /// 读当前 WAL（dispatch 写入点用）；`None` = 关闭 / 未装配，零落盘。
    pub(crate) fn turn_wal(&self) -> Option<Arc<crate::turn_wal::TurnWal>> {
        self.turn_wal.read().clone()
    }

    /// `present_plan` 计划审批 late-binding（gateway 装配；仿
    /// set_turn_wal 模式）。装配后 plan 模式下模型可调 `present_plan` 把计划
    /// 交给用户审批；批准=翻转 build 模式 + 广播 ModeChanged，驳回/超时=
    /// 本轮结构性终止（tool_batch 消费 verdict）。
    pub fn set_plan_present_handle(&self, handle: Arc<crate::loop_tools::PlanPresentHandle>) {
        *self.plan_present.write() = Some(handle);
    }

    /// 中间轮输出发布（[`nemesis_types::agent::AgentEvent::RoundText`]）。
    /// web pump 的默认路径即覆盖全部投递（注入 session_id + record_tool 入环 +
    /// tool_event 通道 WS push），本方法只负责发；agent_event_tx 未装配
    /// （CLI / B 端 worker）为 no-op。
    ///
    /// 扩为叙述 + 思考链双输入（`("", reasoning)` 形态
    /// 供终答轮思考链发射）——皆空才跳过，thinking-only 轮照发（UI 折叠展示）。
    fn emit_round_output(
        &self,
        session_key: &str,
        chat_id: &str,
        content: &str,
        reasoning: Option<&str>,
    ) {
        let reasoning = reasoning.unwrap_or("");
        // 皆空不发：纯工具轮 / 无思考直答无可观察输出。
        if content.trim().is_empty() && reasoning.trim().is_empty() {
            return;
        }
        // Work 时间线喂入：与事件发射同点同源——先喂累加器
        // （落盘为准，与 tx 在场与否无关），再发实时事件（观察面）。
        self.work_recorder
            .push_round_output(session_key, content, reasoning);
        // wip 侧车：中间叙述文本逐事件落盘（registry 未注册 = 静默忽略；
        // 截断口径 = TEXT_PREVIEW_CAP 单一真相源，正文场景比工具预览宽）。
        self.wip_journal.append(
            session_key,
            crate::wip_journal::WipEvent::Text {
                ts: crate::wip_journal::WipEvent::now_ms(),
                text: crate::tool_event_hook::truncate_chars(
                    content,
                    crate::wip_journal::TEXT_PREVIEW_CAP,
                ),
            },
        );
        if let Some(tx) = self.agent_event_tx.read().as_ref() {
            // 无订阅者（CLI / 无人在线）= 观察者通道空转，静默忽略。
            let _ = tx.send(nemesis_types::agent::AgentEvent::RoundText {
                session_key: session_key.to_string(),
                chat_id: chat_id.to_string(),
                content: content.to_string(),
                reasoning: reasoning.to_string(),
            });
        }
    }

    /// Work 时间线累加器共享句柄（factory 注入 ToolEventHook 用）。
    pub fn work_recorder(&self) -> crate::work_timeline::WorkRecorder {
        self.work_recorder.clone()
    }

    /// wip 侧车共享句柄（factory 注入 ToolEventHook 用；work_recorder
    /// 同款共享形态）。
    pub fn wip_journal(&self) -> crate::wip_journal::WipJournal {
        self.wip_journal.clone()
    }

    /// hooks 方言桥句柄（资源看板 hooks_global 类目数据源，2026-11-17
    /// 会话资源盘点）。未装配（standalone 简测 / 双配置文件均缺）= None，
    /// provider 侧诚实 Unavailable。
    pub fn cc_hook_bridge(&self) -> Option<std::sync::Arc<crate::cc_hooks::CcHookBridge>> {
        self.cc_bridge.read().clone()
    }

    /// BUG-20261118-090：ToolEventHook 预览净化器（factory 注入用）——与
    /// dispatch 尾部出侧复扫（`output_rescan::rescan_tool_output`）同源
    /// 同一 SecurityPlugin 实例，让 `ToolFinished.result_preview` / work
    /// 时间线预览不落复扫前原文（模型上下文已脱敏而观测面/落盘面拿原文
    /// 的口径分裂）。只净化预览副本，不触碰 dispatch 权威复扫语义。
    /// 安全 feature 裁掉或插件未装配 = `None`（预览原样，退回旧形态）。
    #[cfg(feature = "security")]
    pub fn output_preview_sanitizer(
        &self,
    ) -> Option<std::sync::Arc<dyn Fn(&str, &str, &str) -> String + Send + Sync>> {
        let plugin = self.security.security_plugin.clone()?;
        // BUG-20261210-018：session 随净化走——hook 预览臂的复扫命中也按
        // 会话进告警冷却键，不再全局塌缩。
        Some(std::sync::Arc::new(
            move |tool: &str, session_key: &str, result: &str| -> String {
                output_rescan::rescan_tool_output(
                    Some(plugin.as_ref()),
                    tool,
                    session_key,
                    result.to_string(),
                )
            },
        ))
    }

    #[cfg(not(feature = "security"))]
    pub fn output_preview_sanitizer(
        &self,
    ) -> Option<std::sync::Arc<dyn Fn(&str, &str, &str) -> String + Send + Sync>> {
        None
    }

    /// 急停中断面的 ToolFinished 补发。被 estop
    /// select 臂 drop 的执行链（含 ToolEventHook）发不出终态——按 hook 同一
    /// 发射点（Work 累加器 + broadcast）补发 interrupted 记录：同 call_id
    /// （hook 侧 ToolStarted 已带）、真实墙钟（dispatch 入口起算，含审批
    /// 等待）、ok=false。work 累加器找不到对应 started 轮 = 忽略（estop 在
    /// 首次 poll 前翻真的微秒窗口，无卡片可悬空）。
    fn emit_tool_interrupted(
        &self,
        session_key: &str,
        chat_id: &str,
        call_id: &str,
        tool: &str,
        started: std::time::Instant,
        preview: &str,
    ) {
        let duration_ms = started.elapsed().as_millis() as u64;
        let preview = crate::tool_event_hook::truncate_chars(
            preview,
            crate::tool_event_hook::RESULT_PREVIEW_CAP,
        );
        self.work_recorder
            .tool_finished(session_key, call_id, false, duration_ms, &preview);
        // wip 侧车：中断事实落盘（ok=false；hook 被急停 select 臂 drop
        // 发不出 ToolEnd，这里按同一口径补写——现场含失败/中断标记）。
        self.wip_journal.append(
            session_key,
            crate::wip_journal::WipEvent::ToolEnd {
                ts: crate::wip_journal::WipEvent::now_ms(),
                call_id: call_id.to_string(),
                ok: false,
                dur_ms: duration_ms,
                result: preview.clone(),
            },
        );
        if let Some(tx) = self.agent_event_tx.read().as_ref() {
            // 无订阅者（CLI / 无人在线）= 观察者通道空转，静默忽略。
            let _ = tx.send(nemesis_types::agent::AgentEvent::ToolFinished {
                session_key: session_key.to_string(),
                chat_id: chat_id.to_string(),
                call_id: call_id.to_string(),
                tool: tool.to_string(),
                duration_ms,
                ok: false,
                result_preview: preview,
            });
        }
    }

    /// 执行中 turn 的时间线快照（WSAPI `chat.work_current`）：
    /// 只读、不扰动累加。会话不匹配 / 无进行中 turn / 尚无任何中间轮 =
    /// `None`（前端回落环回放）。落盘形态（finish）见 turn.rs 最终回复行。
    pub fn current_work_timeline(&self, session_key: &str) -> Option<serde_json::Value> {
        self.work_recorder.snapshot_json(session_key)
    }

    /// SB：会话物化事件——`session_key` 的 jsonl 首行落盘后
    /// 发布 SessionCreated（web pump → SSE `session.created` + WS push），
    /// 前端 force 刷新会话列表（修「首条消息隐式创建的会话不进侧栏，须
    /// 手动刷新」）。调用点必须在 append **前**取 exists、append 后发布；
    /// agent_event_tx 未装配（B 端 worker 等）为 no-op。
    fn emit_session_created(&self, session_key: &str) {
        if let Some(ref tx) = *self.agent_event_tx.read() {
            let session_id = session_key
                .rsplit(':')
                .next()
                .unwrap_or(session_key)
                .to_string();
            let _ = tx.send(nemesis_types::agent::AgentEvent::SessionCreated {
                session_id,
                session_key: session_key.to_string(),
            });
        }
    }

    /// 交付物登记事件发布
    /// ([`nemesis_types::agent::AgentEvent::DeliverablesRegistered`])。交付物
    /// 随 assistant 行落盘（chat_log 权威源）后调用；web pump 转 SSE
    /// `deliverables` + WS push，前端缓冲挂到即将落地的 assistant 回复卡。
    /// agent_event_tx 未装配（CLI / B 端 worker）为 no-op；空清单不发布。
    fn emit_deliverables_registered(
        &self,
        session_key: &str,
        chat_id: &str,
        files: &[crate::chat_log::PresentedFile],
    ) {
        if files.is_empty() {
            return;
        }
        if let Some(tx) = self.agent_event_tx.read().as_ref() {
            // 无订阅者（CLI / 无人在线）= 观察者通道空转，静默忽略。
            let _ = tx.send(nemesis_types::agent::AgentEvent::DeliverablesRegistered {
                session_key: session_key.to_string(),
                chat_id: chat_id.to_string(),
                files: files.to_vec(),
            });
        }
    }
    /// canvas 打开事件发布（[`nemesis_types::agent::AgentEvent::CanvasOpen`]）。
    /// 终答里检出**全部合法**的 ```canvas 块后逐块发布；web pump 转 SSE
    /// `canvas.open`（内层 data 展平 + session_id 注入），前端 CanvasPanel
    /// 渲染。`html` 载荷完整不截断（面板需要全量文档）；agent_event_tx 未
    /// 装配（CLI / B 端 worker）为 no-op——canvas 块以普通代码块留在正文。
    fn emit_canvas_open(&self, session_key: &str, chat_id: &str, html: &str, index: usize) {
        if let Some(tx) = self.agent_event_tx.read().as_ref() {
            // 无订阅者（CLI / 无人在线）= 观察者通道空转，静默忽略。
            let _ = tx.send(nemesis_types::agent::AgentEvent::CanvasOpen {
                session_key: session_key.to_string(),
                chat_id: chat_id.to_string(),
                html: html.to_string(),
                index,
            });
        }
    }
    /// SB：user 行落盘的标准前置——返回落盘前 jsonl 是否已存在（调用方在
    /// append 后据 false 发布 SessionCreated）。
    fn session_log_exists_before_append(session_key: &str) -> bool {
        crate::chat_log::chat_log_exists(session_key)
    }

    /// Process an inbound message through routing and slash command handling (standalone).
    ///
    /// Returns (agent_id, response_content, handled).
    pub fn process_message(
        &self,
        content: &str,
        context: &RequestContext,
    ) -> (String, String, bool) {
        // Check for cluster continuation prefix.
        if context.channel == "system"
            && content.starts_with(nemesis_types::constants::CLUSTER_CONTINUATION_PREFIX)
        {
            debug!(
                "[AgentLoop] Cluster continuation message intercepted: {}",
                content
            );
            return (String::new(), String::new(), true);
        }

        // Check for slash commands.
        if let Some(response) = self.handle_command(content) {
            return (String::new(), response, true);
        }

        (String::new(), String::new(), false)
    }

    /// Returns a reference to the tool registry.
    pub fn tools(&self) -> parking_lot::RwLockReadGuard<'_, HashMap<String, Arc<dyn Tool>>> {
        self.tools.read()
    }

    /// Returns a reference to the agent config.
    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    /// Mark that a message was sent for the given session in the current round.
    /// Used by tools like MessageTool to prevent double-sending. Mirrors Go's
    /// MessageTool.sentInRound.
    ///
    /// BUG-20261126-100 诚实注记：生产零调用者（全仓仅测试触达）——
    /// MessageTool 的 send 回调自 INIT 起零生产接线，本标记从不被置位，
    /// [`Self::has_sent_in_round`] / finish_message 的 already_sent 检查
    /// 因此恒假（假死机制，非活去重）。设计保留：不接线（Go 镜像前瞻
    /// 占位，BUG-20261126-100 裁决 b），机制留待真实需求再评估。
    pub fn mark_sent_in_round(&self, session_key: &str) {
        self.sent_in_round.mark_sent(session_key);
    }

    /// Check if a message was already sent in the current round for a session.
    ///
    /// 生产恒 false（见 [`Self::mark_sent_in_round`] 注记）——无生产
    /// 标记者，检查形同虚设。
    pub fn has_sent_in_round(&self, session_key: &str) -> bool {
        self.sent_in_round.has_sent_in_round(session_key)
    }
}

// ---------------------------------------------------------------------------
// Standalone summarization helpers (usable from spawned tasks)
// ---------------------------------------------------------------------------

// （BUG-20261218-001 机制锁）会话资产区根三层裁决链测试：
// 注入 > workspace_root > path 单例兜底。
#[cfg(test)]
mod session_home_root_tests;

#[cfg(test)]
mod inbox_tests;
// 自定义 slash 命令改写：rewrite_custom_command 决策表测试。
#[cfg(test)]
mod commands_tests;
// 自学习铺路批次一（2026-11-24）：active 洞察注入段测试
// （闭包注入/缺席零字节/字节稳定）。
#[cfg(test)]
mod insights_tests;
// （cache-warmer）：TTL 解析 / 90% 触发 / 经济闸 / 快照淘汰 / 热关退出测试。
#[cfg(test)]
mod cache_warmer_tests;
// (devtool-upgrade)：三级 context_window 解析链测试。
#[cfg(test)]
mod context_window_tests;
// 写后钩子路径解析边界（相对路径锚工作区根 / 越界
// 跳过 / 注入回路同 Arc）。
#[cfg(test)]
mod m5_hook_boundary_tests;
// vault（计划）：凭据别名最后一刻注入机制。
// pub：接管 wrapper（bot 层）需在 execute 入口自调注入——
// dispatch 层读槽位与 execute 之间的翻位竞态要求「注入+路径决策」同点原子。
pub mod credential_injection;
// （2026-11-08 批次④） 会话作用域凭据占位符（`{{vault:<alias>}}`
// 模板展开 + 结果掩码）——question 凭据形态收取的会话内凭据的使用侧。
pub mod session_secrets;
// vault（计划）：声明式量化风险限制（滑动窗口 + 超限升级）。
pub mod limits;
// vault：注入机制测试（纯函数 + loop 级四表面防泄漏）。pub(crate) 仅因
// VAULT_SLOT_LOCK 是全 crate 触全局 vault resolver 槽测试的统一互斥锁
// （BUG-20261110-049），delegate_registry/tests 也要引用。
#[cfg(test)]
pub(crate) mod credential_injection_tests;
// 会话凭据占位符测试（展开/作用域闸/掩码纯函数 + 收取侧掩码占位）。
#[cfg(test)]
mod session_secrets_tests;
// 误拦修复（2026-11-10）管线级回归：Layer 4/5 模板豁免 → 展开 →
// 结果掩码跨层协同（需 security feature）。
#[cfg(all(test, feature = "security"))]
mod session_secrets_pipeline_tests;
// ②（三期）：dispatch 凭据闸 v2——别名域绑定 loop 级测试
// （出域拒绝零执行 / 域内直过 / 顶槽盖叶 / 精确叶收窄 / 无绑定 v1 零回归 /
// 配置缺席与损坏 fail-secure）。
#[cfg(test)]
mod credential_domain_tests;
// 凭据免打扰 auto 臂（2026-11-23 ABCD 批 A）：开关开/全局免打扰开/
// 双关三臂矩阵（免卡直放 + 统计打点 + 出卡计数为零证明卡路径未触达）。
#[cfg(all(test, feature = "security"))]
mod credential_gate_auto_tests;
// （2026-11-19 安全图谱批） 内容隔离——外部来源工具结果
// <untrusted_content> 包裹 + 快照边界声明（纯字符串面，零安全依赖，
// security feature 关闭时包裹照常可用）。pub = 治理面消费窄导出
// （connector 回执提取剥壳 strip_untrusted_wrap；包裹与剥壳必须同源
// 单一真相源，壳格式变两处一起变）。
pub mod chat_guard;
// （同批） 聊天面扫描（入站 log-only / 出站 redact 复用
// rescan_pair 同源双扫描器）+ 工具结果间接注入注记（安全 crate 扫描器，
// security 门控）。
// compliance 双闸（批 0 编译裁剪）：出入站闸族 = 合规增强包射程
// （#26/#27/#28/#45 扫描核 + #50 semantic_review + #17 内容安全出站
// 漏斗），载体 SecurityPlugin 归 security——两 feature 同开才编译。
#[cfg(all(feature = "security", feature = "compliance"))]
mod chat_guard_scan;
// ②：主线工具输出凭据/DLP 复扫（脱敏式；
// 8 层管线只看入参，出侧此前零检查）。
#[cfg(feature = "security")]
mod output_rescan;
// ②：复扫测试（凭据/DLP 双路 + 组合 + 观测档不改写）。
#[cfg(all(test, feature = "security"))]
mod output_rescan_tests;
// 包裹/逃逸防护/声明测试（纯字符串面）。
#[cfg(test)]
mod chat_guard_tests;
// 效果面测试（真扫描器真秘密：脱敏必发生）。
#[cfg(all(test, feature = "security", feature = "compliance"))]
mod chat_guard_scan_tests;
// 出侧语义审查 agent 侧漏斗效果面测试（mock reviewer + 审计链
// 零内容纪律 + 故障姿态双臂）。
#[cfg(all(test, feature = "security", feature = "compliance"))]
mod output_review_gate_tests;
// 内容安全出站审查 agent 侧漏斗效果面测试（mock fetcher +
// hash-only 台账纪律 + 故障姿态双臂）。
#[cfg(all(test, feature = "security", feature = "compliance"))]
mod content_safety_gate_tests;
// 全局用量配额纯裁决测试（budget_breach 四维矩阵 + 窗口起点）。
#[cfg(test)]
mod usage_budget_guard_tests;
// （内部专项）：续行回灌路径复扫测试（cluster/子代理两条
// 路 × inline/spawned 两臂 + 无插件明文直通）。
#[cfg(all(test, feature = "security"))]
mod l5_continuation_rescan_tests;
// （内部专项）：压缩失败诚实报错回归锁（context 重试环
// 有界耗尽 → 响亮 Err + history 落账 + covers 不推进；第 1 轮恢复臂）。
#[cfg(test)]
mod l2_compaction_fail_tests;
// （内部专项）：turn WAL 循环级测试（dispatch 三态落盘 /
// 开关关闭零落盘 / 总线级断头续轮）。WAL 文件级生命周期归 turn_wal/tests.rs。
#[cfg(test)]
mod turn_wal_loop_tests;
// 独立测试文件挂载（声明式，无内联测试）。
#[cfg(test)]
mod s9_tests;
// B70（MCP 工具目录变更刷新）：真子进程 reconcile 实机测试
// （Go mcp-test-server + 动态工具文件 + notify_list_changed 全链）。
#[cfg(test)]
mod mcp_refresh_tests;
// （wip 侧车 2026-11-22）：loop 级咬合测试——真实 turn 路径「注册 →
// hook 追加 → 折叠」生命周期、中断现场注入进 LLM 请求、折叠后不幽灵
// 注入、错误收尾同样折叠。Journal 纯函数面归 wip_journal/tests.rs。
#[cfg(test)]
mod wip_turn_tests;
// （插话专轮 2026-11-21）：claim 原子性 / 排空 / 预算豁免 / 续跑 / 首轮
// 不置位行为测试（请求录制白盒 + 帧序黑盒）。
#[cfg(test)]
mod steer_phase_tests;
// 预算暂停前编译探针测试（纯函数 + loop 级咬合锁）。
#[cfg(test)]
mod pre_pause_probe_tests;
// (devtool-upgrade)：subagent 后台化 + 完成回灌测试。
#[cfg(test)]
mod g4_background_spawn_tests;
// （子代理可见性）：集群 delegate 并入注册表咬合测试
//（begin = save_async_continuation / finish = dispatch_continuation）。
#[cfg(test)]
mod delegate_registry_tests;
// (devtool-upgrade)：手动会话维护（/compact /clear）测试。
#[cfg(test)]
mod e6_maintenance_tests;
// (devtool-upgrade)：编辑后诊断回灌测试（fake LSP server）。
// pub(crate)：FAKE_ENV_LOCK 被 loop_tools::lsp_tool::cov_tests 的 RA 端到端
// 用例共用（进程 PATH 是全局态，跨模块必须共一把 env 锁）。
#[cfg(all(test, feature = "lsp"))]
pub(crate) mod diagnostics_feedback_tests;
// /：诊断回灌触发臂扩展 + 跨文件聚合 + stale 过滤测试。
#[cfg(all(test, feature = "lsp"))]
mod diagnostics_session_tests;
// (devtool-upgrade)：SpawnTool 生产化 + run_detached 测试。
#[cfg(test)]
mod spawn_detached_tests;
// （续行回主路 2026-11-12）：交接函数契约哨兵（LLM 请求带工具定义 /
// 工具执行走 dispatch 瀑布 / 出站 meta 保真 / estop 交接前冻结 / busy
// 两臂 / final_persisted 幂等重投递 / 落库保真 / 失败任务错误文本）。
#[cfg(test)]
mod continuation_handoff_tests;
// (devtool-upgrade)：hidden_tools 双闸（供给过滤 + dispatch 拦截）测试。
#[cfg(test)]
mod f8_hidden_tools_tests;
// per-loop 附加闸槽（extra_hidden 合并 +
// tier_override 钉死 vs config 驱动）测试。
#[cfg(test)]
mod g1_agent_slots_tests;

// 循环流程策略槽（WASM 样板工程）：哨兵默认 / 槽替换 / 裁决映射 /
// 标题回调 Option 语义测试。
#[cfg(test)]
mod policy_slots_tests;
// （profession-capability-evolution）：职能工具围栏双闸测试。
#[cfg(test)]
mod tool_fence_tests;
// WASM 插件 min-tier 双闸（插件体系复查 #2：秩刻度 + 供给绕白名单
// 按秩过滤 + dispatch 拦截）测试。
#[cfg(test)]
mod min_tier_tests;
// 工具缺失归因：内置 tier 白名单 dispatch 闸（单一真相源
// `tier_supplies_tool` 两臂共用）+ Unknown tool 轻归因测试。
#[cfg(test)]
mod b18_tier_gate_tests;
// 角色目录与分档供给：`agents.roles.hidden` fresh-read /
// visible_roles 单一裁决 / spawn role dispatch 闸 / fork inherit_context
// dispatch 改写测试。
#[cfg(test)]
mod role_catalog_tests;
// (devtool-upgrade)：会话级 context 占用快照测试。
#[cfg(test)]
mod m5_context_status_tests;
// 提示词内容可视化（2026-11-13）：session_prompt_segment 七段全文分解
// 测试（同源口径锁 + 各段形态）。
#[cfg(test)]
mod prompt_segment_tests;
// (devtool-upgrade)：子目录指令懒注入（发现 + 会话去重 + 一次性注入）测试。
#[cfg(test)]
mod i3_lazy_instructions_tests;
// (devtool-upgrade)：plan/build 双模式（供给过滤 + dispatch 闸 +
// plans/ 写放行 + slash 切换 + ModeChanged 事件）测试。
#[cfg(test)]
mod f1_plan_mode_tests;
// 工作区指令信任档（isolated 整段跳过 / annotate
// 横幅 / trusted verbatim + 运行中热更新）测试。
#[cfg(test)]
mod n7_instruction_trust_tests;
// 知识库声明段信任档三分闸（知识库项目臂 D1，2026-12-01：
// isolated 跳过 / annotate 横幅 / trusted verbatim + 热更新）测试。
#[cfg(test)]
mod knowledge_decl_trust_tests;
// 本机开发环境工具链上下文注入（热更新 / Isolated 不误滤 / VM 档跳过）测试。
#[cfg(test)]
mod dev_env_inject_tests;
// 技能目录会话级基线回归（BUG-20261217-010：loop 级 OnceLock 跨会话
// 污染 → 后开会话首轮见假「运行期更新」节）测试。
#[cfg(test)]
mod skills_startup_baseline_tests;
// 合并 system-reminder 帧级闭合标签逃逸（大小写折叠，
// BUG-20261123-006）测试。
#[cfg(test)]
mod frame_escape_tests;
// present_plan 计划审批（批准翻 build + 驳回/
// 超时结构性停轮 + ModeChanged 广播 + 供给双闸）循环级测试。
#[cfg(test)]
mod present_plan_loop_tests;
// (devtool-upgrade)：MCP 客户端补齐 agent 侧测试（前缀前向推导
// 回归锁 + 同名冲突改名）。
#[cfg(test)]
mod mcp_reload_tests;
// (devtool-upgrade)：`agents.small_model` 小模型杂务通道测试
// （摘要路由小模型 / 主模型零调用 / 自动压缩路径不受影响）。
#[cfg(test)]
mod n2_small_model_tests;
// prompt-pack pro：`prompt_system` 双体系闸门测试（Classic 字节不变 /
// Pro 分档取值 / 表外回落 / 运行时切回）。
#[cfg(test)]
mod prompt_system_tests;
// (devtool-upgrade)：消息↔文件变更映射的 agent 侧测试
// （dispatch 瀑布收集独立于 checkpoint 挂载 / drain 即清 + 去重）。
#[cfg(test)]
mod d3_tests;

// 交付物登记——dispatch 入桶 / drain 即清去重 /
// DeliverablesRegistered 事件广播（字段+访问器）/ 空清单与未接线 no-op。
#[cfg(test)]
mod deliverables_tests;
// (devtool-upgrade)：消息级回退/重做编排测试
// （turn 对齐截断 + 文件恢复 + redo 回填 + 陈旧性守卫）。
#[cfg(test)]
mod e3_tests;
// (devtool-upgrade)：会话级 diff 查看器测试（git/JSON 双形态
// 基线对比 + 未挂载/未知路径诚实报错）。stage_two_turns 内含 git init
// 分支 → 随 checkpoint-git 进出。
#[cfg(all(test, feature = "checkpoint-git"))]
mod m3_tests;
// (devtool-upgrade)：会话标题自动生成测试（清洗规则 / 端到端
// spawn 落盘 / 无小模型与手动改名跳过）。
#[cfg(test)]
mod e7_tests;
// (devtool-upgrade)：打开文件上下文测试（digest section 渲染
// 有/无两形态字节稳定 + per-turn set/clear 生命周期 + 解析纯函数联测）。
#[cfg(test)]
mod i5_open_files_tests;
// (devtool-upgrade)：IM 编码入口测试（派发语法解析 + 自足续行
// 快照构造的合法消息序列 + B 端变更摘要渲染封顶/溢出注记）。
#[cfg(test)]
mod k4_user_dispatch_tests;
// 429 限流重试环测试（阶梯 + Retry-After 取
// max + 显式进度 + 终局诚实 + 与 context/transient 环互斥）。
#[cfg(test)]
mod chat_log_timing_tests;
#[cfg(test)]
mod rate_limit_retry_tests;
// B66（2026-12-27）网络不可达等待环回归：断网形态进环恢复（探测进度帧/
// 快照）/ 次数与预算耗尽结构化终局 / refused 与流中断形态留 transient /
// 限流优先 / retries=0 禁环落回现行为 / 配置覆盖生效。
#[cfg(test)]
mod network_wait_tests;
// BUG-3（2026-11-25 远程 home 取证）transient 环「显式进度」回归：
// 真等待形态进度帧/快照/退避梯子可见、立即拒绝形态零噪声、全出口清快照。
#[cfg(test)]
mod transient_retry_tests;
// （扩展计划）：错误分类器分派测试（Auth/Billing 零重试终局 +
// "invalid api key" 不误入压缩环回归 + 词表盲区配额/deadline 文案进对应环）。
#[cfg(test)]
mod recovery_classifier_tests;
// 会话级封禁用户面提示回归锁（2026-11-24 用户事故批）：Forbidden 臂的
// forbidden_user_hint 按 is_session_scoped_block 分流——封会话（码族/
// 实测短语命中）给「请新建会话」可行动出路；普通 403 文案逐字节不变。
#[cfg(test)]
mod recovery_session_block_tests;
// 会话错误记录框架单测（v1）：直接构造实例绕 OnceLock 毒化（与
// session/tests.rs 的 CaptureSink 纪律同款）。
#[cfg(test)]
mod session_error_recorder_tests;
// 停机感知回归锁（tokio 停机 panic 根修）：retry_transient/
// retry_rate_limited 重试 sleep 被 stop() 唤醒 + 循环顶停机闸
// （process_direct 直调任务不在 turn_task_handles，abort 覆盖不到，停机
// 令牌是唯一出口）。
#[cfg(test)]
mod recovery_stop_tests;
// BUG-20261107-026 回归锁：恢复环 cancel/estop 中断面——环顶闸
// （engaged → 零调用）/ 退避与限流 sleep 可打断 / 在途重呼调用可打断
// （Err(Done) 终局 + 快照清理 + 不再发新调用）。
#[cfg(test)]
mod recovery_estop_tests;
// 恢复环 tool_defs 供给闸回归锁：三恢复环重试请求的
// 工具面必须与主链路 effective_tool_defs 同源（hidden/tier 等供给闸在
// 恢复重试上同样生效）。
#[cfg(test)]
mod recovery_supply_gate_tests;
// BUG-20261212-060 回归锁：fallback 链主级上下文溢出后，context 压缩环
// 重呼必须留在主级（请求级错误不得把主级打入冷却）。
#[cfg(test)]
mod recovery_fallback_chain_tests;
// effort 400 恢复面回归锁（拍板 2026-11-09 A/B）：retry_effort_stripped
// 剥键回落单发语义（成功 = Ok(Some)+stale 落盘 / 失败 = Ok(None) 单发
// / 急停环顶闸零调用）+ effort_probe_accepted_at 读核（None vs 空数组判别）。
#[cfg(test)]
mod recovery_effort_tests;
// 中间轮正文事件（RoundText）发布语义测试（带叙述的
// 中间轮逐条发布 + 观察者通道与 chat 事件 Vec 隔离 + 空正文轮不发）。
#[cfg(test)]
mod round_text_tests;
// canvas 终答检出/回灌自纠/预算放行轮级测试。
#[cfg(test)]
mod canvas_turn_tests;
// 免打扰（Part 2）：wiring 注入/判定回环 +
// check_escalation 自动批准臂（清签名继续 / 关闭态停轮 / 配置闸 AND 极性）。
#[cfg(all(test, feature = "security"))]
mod approval_auto_tests;
// （2026-12-10 doom 卡接入技术总监前置裁决计划 批1）：doom 终级卡前置
// 总监裁决 hook 消费面（三分支 / 重臂窗口 6 次 / 两轮预算 / 回合闸 /
// 无 hook 零回归 + 卡批准链路整合钉）。
#[cfg(test)]
mod doom_director_tests;
// characterization + golden transcript harness（基线在 loop/testdata/golden）。
#[cfg(test)]
mod characterization_tests;
// messages.rs 覆盖率补充（shell 注入失败面 / note_read 早退 /
// .1 prefetch 门槛链 / workflow_edit section 三形态）。
#[cfg(test)]
mod messages_cov_tests;
// maintenance.rs 覆盖率补充（handle_maintenance 错误臂 / user 直派发
// 无集群同步错误路径）。
#[cfg(test)]
mod maintenance_cov_tests;
// tool_dispatch.rs 覆盖率补充（lsp 写特判 / plan 写放行 / 工作副本路径
// 重写决策表 / dispatch 终态三臂）。
#[cfg(test)]
mod tool_dispatch_cov_tests;
// bus.rs 覆盖率补充（统一泵 gate 分臂 / spawn_turn_task 维护·派发路径 /
// finish_message sent_in_round 跳过 / 续行无管理器存活）。
#[cfg(test)]
mod bus_cov_tests;
// （加固）：优雅停机 drain 测试（在途 gauge / drain 闸 /
// 有界等待）。
#[cfg(test)]
mod w6_drain_tests;
// （加固）：MCP 惰性供给测试（供给闸 / dispatch 解包 /
// mcp_list schema 查询面）。
#[cfg(test)]
mod w7_lazy_supply_tests;
// 建设：惰性 schema 供给测试（档位裁决矩阵 /
// 折叠保真 / 解锁账与注记渲染 / dispatch 拦截臂 / 校验回灌指引）。
#[cfg(test)]
mod l10_lazy_schema_tests;
// tools_trait.rs 覆盖率补充（enable_mcp_reload 两臂 / check_mcp_reload
// 热重载 / record_tool_validation_stats 落账）。
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tools_trait_cov_tests;
// MCP 回图落盘根决策回归（BUG-20261217-035）：显式产物根（统一注册面传
// 主 workspace）优先 → 边界根回落 → 双缺席 None。项目 loop 边界根 = 用户
// 项目目录，sink 只认边界根 = 回图污染真实工作树且 temp/ 无清扫覆盖。
#[cfg(test)]
mod tools_trait_mcp_root_tests;
// llm_types.rs 覆盖率补充（observer 图片 base64 发射源脱敏 / 零超时直通 /
// estop 翻转唤醒）。
#[cfg(test)]
mod llm_types_cov_tests;
// 翻倍阶梯（length_escalation）行为测试：烧穿判定/阶梯跳变/封顶收口/
// 学习缓存。
#[cfg(test)]
mod length_escalation_tests;
// config_watch 值域防护测试：per-model max_output_tokens 解析的 u32 值域
// 外坏值按缺席处理（不回绕/不截断）。
#[cfg(test)]
mod config_gen_tests;
#[cfg(test)]
mod config_watch_tests;
// （vision 闸 lane 感知）文案分叉测试：判否注记与图片工具前置拒绝按
// 判定来源分叉（模型级逐字节回归锁 / Lane 点名通道）。
#[cfg(test)]
mod vision_lane_tests;
// 流中断拼接续写测试：extract 纯函数四态 /
// 拼接行为 / 开关回退 / tc 不可续 / 重复中断覆盖 / 常量互锚。
#[cfg(test)]
mod recovery_concat_tests;
// tool_dispatch.rs 安全管线后续层覆盖（limits 审批直通车三分支 /
// guardian 升级与故障姿态矩阵）。
#[cfg(test)]
mod tool_dispatch_sec_cov_tests;
// 工具使用率落账（usage-ranked tool index）：dispatch 包装层单点记账
// ——真实执行入账 / 拒绝短路 / 执行失败照常入账 / 无账本静默跳过。
#[cfg(test)]
mod tool_dispatch_usage_tests;
// workflow 工具节点 dispatch 入口五闸回归锁（A 批，非 security 面）：
// estop / plan 写闸 / hidden_tools / 插件 min-tier / args_validator
// 经 handle_tool_call_with_attrib 全部生效（PLAN 回归锁 2-6）。
#[cfg(test)]
mod workflow_gate_tests;
// workflow 工具节点 dispatch 入口安全面回归锁（A 批，PLAN 回归锁 7/8/9）：
// 审批卡路由回触发会话（管线 + guardian 双通路 ApprovalContext 捕获）+
// guardian deny 节点失败。
#[cfg(all(test, feature = "security"))]
mod workflow_attrib_gate_tests;
// B 批待办 2 确定性并发回归锁（barrier/channel 驱动零 sleep）：Queue 模式
// 旧 turn 失败收尾不破坏已排队新 turn（场景②）+ 取消与审批卡 drain 联动
// （场景③：单元层 drain 参数 + security 集成层全链「阻塞审批→取消→拒绝
// →工具不执行→迟到批准落空」）。场景①由 cancel_during_tool_execution_
// breaks_turn 钉住。
#[cfg(test)]
mod cancel_linkage_tests;
// provider 流式输出 lane 覆盖：sink 合并窗/相位序列、
// 空流零帧、error 截断终态、包装器合成增量与真实流两臂。
#[cfg(test)]
mod provider_stream_tests;
// S16（2026-11-06 B29/B30 设计 §3）流中断终局 estimated 账本行：头行解析
// 纯函数（防伪造）/ providers estimated_output_tokens 跨锚互证 / 终局行
// 三态（estimated / usage_missing / 零行）落账断言。
#[cfg(test)]
mod stream_ledger_tests;

// S8（2026-11-06 B29/B30 设计 §4）aux 杂务账本归因：title/summary/branch_
// summary 三族落账行断言（usage 在场=真实 token 计价 / 缺失=estimated 注
// 记零计价）+ 失败路径零行 + 重试成功恰一行。
#[cfg(test)]
mod aux_ledger_tests;

// rewind 冲突预检（外部修改拒绝 + force 强
// 过 + redo 往返）编排测试。用例全部 git 形态（stage_sealed_two_turns
// git init）→ 随 checkpoint-git 进出。
#[cfg(all(test, feature = "checkpoint-git"))]
mod p20_tests;

// （R840）：rewind/redo 守卫面回归锁——空闲期外部新文件保护（H-1）/
// redo 前向恢复整体失败零推进（M-1）/ 双形态声明冲突预检归一（M-2）/
// 守卫 2 会话收窄（M-3）/ session_file_diff 越界闸（L-2）/ 去重键注入
// 纯函数（L-3）。git 形态用例随 checkpoint-git 进出。
#[cfg(all(test, feature = "checkpoint-git"))]
mod rewind_guard_tests;

// （+）：rewind 谱系落盘（last_rewind）+ 分支摘要生成
// （small_model 通道 / 无小模型诚实跳过 / build_messages 注入）编排测试。
#[cfg(test)]
mod ws9_lineage_tests;

// 画像注入缓存键含 config.json mtime（enabled 翻转
// 只动 config 不动画像文件，单键时代 disable 进程生命周期内不生效）。
// 画像子系统随 forge feature 裁掉（Forge 化重构后存储在 nemesis-forge），
// 无 forge = 注入面恒空段，本回归锁失义。
#[cfg(all(test, feature = "forge"))]
mod r36_profile_cache_tests;

// bypass_llm.rs 覆盖率补充（aux 杂务三层治理）：重试原语 +
// 重试版护栏（空输出触发重试 / 两次全败诚实上抛 / 超时包住全部尝试）+
// aux options 显式禁思考标记。
#[cfg(test)]
mod bypass_llm_tests;

// + （connector 边界梳理）：总开关双闸 + 独占接管闸。
// fresh-read 语义（config.json 现值为权威，翻转无需重启）与出处感知
// （connector-binding 回灌放行）的行为钉子。
#[cfg(test)]
mod b4_b2_gate_tests;

// turn 末持久化 stale-cache-wipe 回归锁（压缩成果被抹根修）：
// cache=None 臂不得清空 store 中并发压缩刚写入的摘要（15:01 自动压缩
// 16ms 竞态被抹 + 17:05 手动压缩同机制被抹的设备实证）；Some 臂照常写回。
#[cfg(test)]
mod turn_end_summary_wipe_tests;

// 量测：tool defs 字节量测埋点（口径
// 一致性 / hidden_tools 闸联动 / 序列化口径钉子——建设惰性 schema
// 前后对比基线的口径稳定性回归锁）。
#[cfg(test)]
mod tool_defs_metrics_tests;

// 并行批接统一 WorkPool 后的行为钉子
// （批级预检全批拒绝零执行 / 累计字节口径 / 正常批源序不变）。
#[cfg(test)]
mod l19_parallel_batch_tests;

// （snooze 排队）：gate_inbound 暂停闸行为钉子
// （用户排队回执 / cron 静默 Coalesced / 超限成对拒收 / slash 穿透 /
// 未暂停准入）+ inject_inbound 重注入入口接线契约。
#[cfg(test)]
mod l22_snooze_gate_tests;

// 快照复活封堵（2026-11-24）死会话臂 bus 面测试：
// 非空键快照 + jsonl 缺失/空（保存后删除/清空——CLI 直删、重启恢复窗口）
// → 续行诚实拒绝（provider 零调用 + 注记出站含结果文本 + 快照回收）；
// 存活回归（jsonl 有行 = 生产不变量）→ 正常续行。
#[cfg(test)]
mod continuation_drop_gate_tests;

// BUG-20261124-001 根修回归锁：set_checkpoint_store 的 turn 计数器自举
// （fetch_max(max_turn+1)）——重启后新世代 mint 不与盘上存量条目撞号。
// git 形态（存量条目落盘需要 tree）。
#[cfg(all(test, feature = "checkpoint-git"))]
mod bug24_tests;

// hook 回灌轮计时锚续传（2026-11-24）：acquire 带锚 / 未来锚防御 /
// None 旧行为 / spawn_turn_task 带锚端到端 + Drop 清理。
#[cfg(test)]
mod work_timeline_tests;

// 项目附加放行目录（extra_dirs）对 LLM 可见性回归锁（2026-12-08）：
// ① # Environment 快照注入（空清单逐字节不变 / 不碰 system prompt / 不泄漏内部根）；
// ② 越界拒绝纠偏（文件与远程执行体同源 / 不误伤 exec cwd 拒绝）。
#[cfg(test)]
mod extra_dirs_visibility_tests;
