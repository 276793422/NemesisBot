//! 每插件独立事件通道注册表（「一插件一通道一命名空间」硬标准）。
//!
//! 每个注册的插件拥有独立 [`EventHub`] 实例——独立单调 seq 序列、独立
//! 1000 帧断线补拉环形缓冲、独立 broadcast 通道、独立订阅者计数与停机
//! 取消令牌——**永不与主 `WebServer.event_hub` 或其他插件共用**。
//!
//! 通用 SSE 端点在 `server.rs` 统一挂载：
//! `GET /api/plugins/{plugin}/events/stream`
//! - 走主鉴权中间件（不进豁免白名单，与 `/api/events/stream` 同信任边界）；
//! - 进 gateway 流并发闸（[`crate::rate_limit`] 同款保护）；
//! - 未注册的 `{plugin}` 返回 `404 Not Found`（诚实降级，绝不回落主
//!   `EventHub`）；
//! - `WebServer` 关服时调 [`signal_shutdown_all`]，通知所有已注册插件的
//!   SSE 连接优雅排空。

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use crate::events::EventHub;

static PLUGIN_HUBS: OnceLock<parking_lot::RwLock<BTreeMap<String, Arc<EventHub>>>> =
    OnceLock::new();

fn hubs() -> &'static parking_lot::RwLock<BTreeMap<String, Arc<EventHub>>> {
    PLUGIN_HUBS.get_or_init(|| parking_lot::RwLock::new(BTreeMap::new()))
}

/// 校验插件通道名（与 `nemesis_plugin::validate_bare_name` 同词表：
/// 非空、≤64 字符、仅小写 ASCII 字母/数字/`_`/`-`——安全入 URL 路径段，
/// 拒路径穿越/斜杠/空格/大写漂移）。
pub fn validate_channel_name(plugin: &str) -> Result<(), String> {
    if plugin.is_empty() {
        return Err("插件事件通道名不能为空".to_string());
    }
    if plugin.len() > 64 {
        return Err(format!("插件事件通道名超长（{} > 64）", plugin.len()));
    }
    if !plugin
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(format!(
            "插件事件通道名非法 {plugin:?}（仅允许 [a-z0-9_-]+）"
        ));
    }
    Ok(())
}

/// 注册并返回该插件专属的 [`EventHub`] 实例（幂等：同名已注册则返回同一
/// `Arc<EventHub>`，不覆盖现有订阅者；非法名称返回 `Err`）。
pub fn register_plugin_event_hub(plugin: &str) -> Result<Arc<EventHub>, String> {
    validate_channel_name(plugin)?;
    let mut map = hubs().write();
    if let Some(existing) = map.get(plugin) {
        return Ok(Arc::clone(existing));
    }
    let hub = Arc::new(EventHub::new());
    map.insert(plugin.to_string(), Arc::clone(&hub));
    tracing::info!(
        target: "native_plugin",
        plugin,
        endpoint = %format!("/api/plugins/{plugin}/events/stream"),
        "[PluginChannels] 已注册插件独立 EventHub"
    );
    Ok(hub)
}

/// 查指定插件专属 [`EventHub`]（未注册 = `None`）。
pub fn get_plugin_event_hub(plugin: &str) -> Option<Arc<EventHub>> {
    hubs().read().get(plugin).cloned()
}

/// 列出全部已注册的插件事件通道名（字典序）。
pub fn list_plugin_event_hubs() -> Vec<String> {
    hubs().read().keys().cloned().collect()
}

/// 注销指定插件的事件通道（先触发该 hub 停机唤醒残留 SSE 流再摘表）。
/// 生产插件常驻进程生命周期一般不调用；供测试隔离清理与未来卸载路径用。
pub fn unregister_plugin_event_hub(plugin: &str) -> bool {
    if let Some(hub) = hubs().write().remove(plugin) {
        hub.signal_shutdown();
        true
    } else {
        false
    }
}

/// 通知全部已注册插件的 `EventHub` 停机（`WebServer` 关服对称收口）。
pub fn signal_shutdown_all() {
    let all: Vec<Arc<EventHub>> = hubs().read().values().cloned().collect();
    for hub in all {
        hub.signal_shutdown();
    }
}

#[cfg(test)]
#[path = "plugin_channels_tests.rs"]
mod tests;
