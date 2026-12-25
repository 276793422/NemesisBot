//! NemesisBot Web Module
//!
//! Web server with WebSocket support, SSE event hub, session management,
//! three-level dispatch protocol, and REST API handlers.
//!
//! # Module structure
//!
//! - `server` — WebServer, route registration, SSE stream, health check, message processing
//! - `api_handlers` — REST API endpoints (status, logs, scanner, config)
//! - `cors` — CORS middleware configuration
//! - `events` — SSE EventHub
//! - `history` — Chat history types
//! - `protocol` — Three-level dispatch protocol (type -> module -> cmd)
//! - `session` — Session management with DashMap
//! - `websocket_handler` — WebSocket connection handling, send queue, message dispatch

pub mod api_handlers;
pub mod api_usage;
pub mod chat_dedup;
pub mod chat_event_log;
pub mod conv_router;
pub mod cors;
pub mod events;
pub mod handlers;
pub mod history;
pub mod history_filter;
pub mod internal;
pub mod llm_bridge;
// 入站 OpenAI 兼容端点（POST /v1/chat/completions）。
pub mod openai_compat;
// 每插件独立事件通道注册表（一插件一通道一命名空间硬标准）。
pub mod plugin_channels;
// 插件 UI 通用服务面（P0.6）：票据/作用域凭据注册表 + `plugins.ui.*` WSAPI
// + 资源/兑换 HTTP 端点（通用面，不 gate 任何 feature）。
pub mod plugins_ui;
#[cfg(test)]
mod plugins_ui_tests;
pub mod pricing_sync;
// 会话资源盘点——web 侧 provider（usage / session_allow；计划 2026-11-17 B1）。
pub mod resource_providers; // LLM 代理请求用量记账（裸转发 lane + /api/chat/stream 的落账出口；
// 代理请求用量记账）。
pub mod protocol;
// 网关流控（安全图谱批）：/api/* 令牌桶 QPS + SSE 流端点并发闸。
pub mod rate_limit;
// LLM 代理调用方 key 鉴权面（per-caller key 匹配 + mtime 缓存热生效；
// LLM代理调用方key管理）。
pub(crate) mod proxy_keys;
pub(crate) mod proxy_usage;
#[cfg(feature = "terminal")]
pub mod pty;
#[cfg(feature = "vm-display")]
pub mod vm_display;
// （集群无人值守硬化）：跨节点批复桥 master 侧（注册表 +
// 看板评论回源）。cluster 门（nemesis-cluster optional）。
pub mod relay;
#[cfg(feature = "cluster")]
pub mod remote_approval;
pub mod sdk_embed;
pub mod server;
pub mod session;
pub mod session_bindings;
// 版本自切换通道（selfupdate feature 门控 apply 编排；journal/check/boot
// 收口不门控——任何构建都要能清残留现场）。
pub mod selfupdate;
pub mod share;
// 服务透明度公开页（国标 6.2 批 3；compliance 门控——公开端点
// /api/transparency + WSAPI transparency.get/set，部署方 opt-in）。
#[cfg(feature = "skins")]
pub mod skins;
pub mod sse_chat;
#[cfg(feature = "compliance")]
pub mod transparency;
// 语音 realtime 热态 + TTS 接力注册（无条件编译；真实现挂 voice feature）。
pub mod voice_relay;
// WS 升级 drive-by 闸（BUG-20261130-093）：引导凭据态 Origin 校验，
// 三条升级面共用。
pub mod websocket_handler;
#[cfg(feature = "workflow")]
pub mod workflow_chat;
#[cfg(feature = "workflow")]
pub mod workflow_chat_reply_observer;
pub mod ws_gate;
pub mod ws_router;

// WS 首帧认证——axum 升级面包装（S26 凭据迁出 URL）；协议核心单一真相源
// 在 nemesis_utils::ws_first_auth（测试随核心住 utils）。
pub mod ws_auth;

// WS 消费方注册表——连接级 role 分发（统一通道反连基建 2026-12-25）。
pub mod ws_consumer;

// 消费方会话枢纽——role 连接的单连接 reqId 配对/事件上行内核（B1 2026-12-25）。
pub mod ws_hub;

pub use conv_router::ConvRouter;
pub use conv_router::SharedConvRouter;
pub use cors::CORSConfig;
pub use cors::CORSManager;
pub use events::EventHub;
#[cfg(feature = "forge")]
pub use llm_bridge::ForgeProviderBridge;
pub use llm_bridge::ProviderAdapter;
pub use protocol::ProtocolMessage;
pub use server::DirectoryStaticFiles;
pub use server::StaticFiles;
pub use server::WebServer;
pub use server::WebServerConfig;
pub use session::SessionManager;
pub use websocket_handler::IncomingMessage;
pub use ws_router::ModuleHandler;
pub use ws_router::RequestContext;
pub use ws_router::WsRouter;

// Previously-written extra coverage modules for the top-level handlers were
// never `mod`-declared, so they did not compile or run.
#[cfg(all(test, feature = "workflow"))]
mod api_usage_extra_tests;
// proxy_usage 单测（AppState 构造依赖 workflow 的 ChatSecretStore，闸同
// api_usage_extra_tests）。
#[cfg(all(test, feature = "forge"))]
mod llm_bridge_extra_tests;
#[cfg(all(test, feature = "workflow"))]
mod proxy_usage_extra_tests;
// proxy_usage 尾帧宽限接收助手单测（BUG-20261208-051）——纯 channel/时钟，
// 无 AppState，不受 feature 闸。
#[cfg(test)]
mod proxy_usage_tail_tests;
// proxy_keys 单测（AppState 构造依赖 workflow 的 ChatSecretStore，闸同
// proxy_usage_extra_tests）。
#[cfg(all(test, feature = "workflow"))]
mod proxy_keys_extra_tests;
// 入站过滤链 history 过滤器（BUG 项目会话历史加载修复）。
#[cfg(test)]
mod history_filter_tests;

// 会话资源盘点 web 侧 provider 单测（usage 全态 + session_allow 三态；
// session_allow 用例随 security feature 进出——provider 本体同门）。
#[cfg(test)]
mod resource_providers_tests;

// chat.send 写入侧幂等键——LRU 容量 / LRU
// touch / sidecar 持久化往返 / 损坏 sidecar 降级 / 纯图 seq=0 形态。
#[cfg(test)]
mod chat_dedup_tests;

// Home 单例测试竞态锁（test_home.rs 头注）：重定向 home 的测试与经单例
// 读写 chat_log 的测试全 crate 串行化。
#[cfg(test)]
mod test_home;

// 锚 env 统一写锁（NEMESIS_ROOT_ANCHOR 进程级）：skins 与 selfupdate 锚
// 测试共用（BUG-20261129-017 起）。原住 skins::tests 闸内——selfupdate-only
// 裁剪配置借不到锁编译红，上移 crate 根随任一消费方 feature 进面
//（BUG-20261219-023）。
#[cfg(all(test, any(feature = "skins", feature = "selfupdate")))]
pub(crate) static ANCHOR_ENV_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

#[cfg(test)]
mod sse_chat_extra_tests;
#[cfg(all(test, feature = "workflow"))]
mod workflow_chat_extra_tests;

// (, quality-hardening goal 冲刺 web): workflow_chat
// history unknown-index / happy-read arms + send unknown-index arm.
#[cfg(all(test, feature = "workflow"))]
mod workflow_chat_s10b_tests;

// (, quality-hardening goal 冲刺 web): ProviderAdapter
// tool_calls/options/tools mapping arms + provider-Err arm (llm_bridge.rs
// itself is compiled unconditionally, so no feature gate needed).
#[cfg(test)]
mod llm_bridge_s10b_tests;

// wire 语义闸（根修）：chat_streamed 尊重 stream_preferred
// 裁决 + 三条真实 lane 判据钉死。
#[cfg(test)]
mod llm_bridge_stream_gate_tests;

// （2026-11-09） 思考增量消费面：fragment chunk 契约——片段进回调、
// 终态全文只进聚合不重复进回调。
#[cfg(test)]
mod llm_bridge_reasoning_tests;
