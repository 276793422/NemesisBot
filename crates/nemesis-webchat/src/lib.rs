//! 网页聊天驱动 Provider（webchat 网关，2026-12-11 计划）。
//!
//! `nemesisbot webchat` 拉起本地 OpenAI 兼容网关，内部用真浏览器
//! （nemesis-browser CDP 会话）驱动网页聊天站，把「网页聊天」伪装成
//! `/v1/chat/completions` 端点。主 bot 一行 `model add --protocol openai
//! --base http://127.0.0.1:<port>` 接入——nemesis-providers 零改动，
//! 流式/超时/failover/estop 全走既有 openai lane 语义。
//!
//! 分层（真相源，已归档 `docs/REPORT/2026-12-11_webchat网页聊天驱动网关计划.md`；
//! BUG-20261221-031）：
//! - [`error`]：统一错误类型 + OpenAI 风格错误体投影（400/403/502/503/
//!   504/500；403 = 人工动作面终态，见模块文档）。
//! - [`config`]：`<home>/webchat/config.toml`（server/browser/turn/queue/sites）。
//! - [`adapter`]：适配器声明（TOML schema + 校验 + 内置 DeepSeek）。
//!   声明式选择器是主力；站点改版改配置不重编译。变体可路由性 =
//!   有切换钮（toggle）或声明 default。
//! - [`flatten`]：`messages[]` → 单条 prompt 拍平（纯函数）。API 无状态
//!   语义 = 每请求新开网页会话。
//! - [`openai`]：请求/响应/SSE chunk 类型与合成（裸载荷，帧封装归 gateway）。
//! - [`stream`]：完成判定状态机 + 页面统一探针 JS（新鲜度 mark 戳 + 回显
//!   过滤；纯函数）。
//! - [`emitter`]：快照流稳定窗 + 标记守卫 + 改写对账（纯函数）——全量
//!   快照到可拼接增量流的全部裁剪纪律。
//! - [`engine`]：站点运行时——浏览器会话生命周期 + per-site tab + turn
//!   管线（就绪等待/变体切换/注入校验/发送生效确认/完成等待/取消）。
//! - [`gateway`]：axum 路由（/v1/models、/v1/chat/completions、/healthz）
//!   + 全局串行 worker + 有界队列 + 绝对 deadline + SSE 帧投影。
//!
//! v1 诚实边界：
//! - 网页站无原生 tool calling/usage——响应不带 usage、不支持工具调用；
//!   webchat 模型建议 tier=mini/normal 做杂务。
//! - 全局串行（一 tab 一在飞，站点间也串行）——网页站对同账号并发敏感。
//! - 流式 = poll 全文快照（poll_interval_ms 粒度）经稳定窗投递；
//!   MutationObserver 推送是 M3 打磨项（首字延迟非语义差异，快照单一
//!   真相更简单）。
//! - 快照是渲染后 `innerText`：链接 URL 不回传（增量流只有可见文本，
//!   裸链接形态在流中恒扣、finish 兜底）；代码块整块扣到闭合；单
//!   `*`/`_` 斜体不设防（emitter 模块文档有完整边界清单）。
//! - reasoner 变体未校准 toggle（M2 实机校准后即生效）；首字窗对慢站点
//!   可能偏紧（ready_timeout_ms / first_token_ms 可调）。
//! - 登录态 = 专用 profile 人工过一次（`--headless` 不存在于 v1：
//!   nemesis-browser 是可视窗口形态，挑战处理正需要人在场）。

pub mod adapter;
pub mod config;
pub mod emitter;
pub mod engine;
pub mod error;
pub mod flatten;
pub mod gateway;
pub mod openai;
pub mod stream;

pub use adapter::AdapterSpec;
pub use config::WebChatConfig;
pub use engine::Engine;
pub use error::WebChatError;

/// 网关入口（nemesisbot `webchat <site>` 子命令调用；M1.5 D10 站点必填
/// ——caller 已校验站点在册）。加载配置 + 适配器，按 `site` 过滤装配面
/// （/v1/models 只暴露该站点），起浏览器会话（懒——首个 turn 才 spawn，
/// 启动快）+ axum 服务。阻塞至停机。
pub async fn run(
    home: &std::path::Path,
    site: String,
    bind_override: Option<String>,
) -> Result<(), String> {
    let config = WebChatConfig::load_or_default(&home.join("webchat").join("config.toml"))?;
    let config = match bind_override {
        Some(b) => WebChatConfig {
            server: config::ServerConfig {
                bind: b,
                ..config.server
            },
            ..config
        },
        None => config,
    };
    let adapters: Vec<AdapterSpec> =
        adapter::load_adapters(&home.join("webchat").join("adapters"))?
            .into_iter()
            .filter(|a| a.site.id == site)
            .collect();
    if adapters.is_empty() {
        return Err(format!(
            "站点 {site:?} 适配器装配为空（内置/盘上 TOML 检查）"
        ));
    }
    gateway::serve(home.to_path_buf(), config, adapters).await
}
