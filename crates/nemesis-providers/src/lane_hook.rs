//! webchat 进程内 lane hook（M1.5）。
//!
//! `protocol = "webchat"` 的模型条目不走 HTTP wire：provider 构造在工厂
//! 咽喉点短路到本 hook，由宿主进程（gateway 装配期）注入的闭包构造进程内
//! 浏览器引擎 provider。静态槽单点（plugins_wasm `set_tool_sync_hook`
//! 先例）：crate 层不知道 nemesis-webchat/nemesis-browser 的存在，依赖
//! 倒挂由宿主侧闭包闭合。
//!
//! hook 未装配的进程（headless run/acp、集群 worker、测试）= loud 诚实
//! 报错——webchat 引擎需要浏览器与 home 上下文，静默降级只会把失败拖到
//! 首个 turn 深处。

use crate::factory::FactoryConfig;
use crate::router::LLMProvider;
use std::sync::{Arc, RwLock};

/// 宿主注入的 webchat lane 构造闭包：入参工厂配置（含 llm_ref/model），
/// 出参 provider 实例。失败 = 400 族错误文本（模型名不识别等）。
pub type WebChatLaneHook =
    Arc<dyn Fn(&FactoryConfig) -> Result<Arc<dyn LLMProvider>, String> + Send + Sync>;

static WEBCHAT_LANE_HOOK: RwLock<Option<WebChatLaneHook>> = RwLock::new(None);

/// 装配期一次性设置；传 `None` 摘除（测试守卫恢复用）。
pub fn set_webchat_lane_hook(hook: Option<WebChatLaneHook>) {
    let mut slot = WEBCHAT_LANE_HOOK.write().expect("webchat lane hook 槽锁");
    *slot = hook;
}

/// 工厂 `ProviderType::WebChat` 臂的唯一构造入口。
pub(crate) fn construct_webchat_provider(
    cfg: &FactoryConfig,
) -> Result<Arc<dyn LLMProvider>, String> {
    let hook = WEBCHAT_LANE_HOOK
        .read()
        .expect("webchat lane hook 槽锁")
        .clone();
    match hook {
        Some(h) => h(cfg),
        None => Err(
            "webchat 通道仅在 gateway 进程可用（当前入口未装配浏览器引擎）——\
             请在 gateway 模式使用，或对第三方客户端改用独立网关 `nemesisbot webchat <site>`"
                .to_string(),
        ),
    }
}

#[cfg(test)]
mod tests;
