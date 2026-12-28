//! Channels handler — list/get/update/test channel configurations.

use crate::handlers::{mask_sensitive_fields, require_home};
use crate::ws_router::{ModuleHandler, RequestContext};

pub struct ChannelsHandler {
    _priv: (),
}

impl Default for ChannelsHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl ChannelsHandler {
    pub fn new() -> Self {
        Self { _priv: () }
    }
}

#[async_trait::async_trait]
impl ModuleHandler for ChannelsHandler {
    fn module_name(&self) -> &str {
        "channels"
    }

    fn commands(&self) -> &'static [&'static str] {
        &["list", "get", "update", "test", "set_enabled"]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let home = require_home(ctx)?;
        match cmd {
            "list" => self.list(home),
            "get" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                self.get(home, &name)
            }
            "update" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                self.update(home, &name, &data)
            }
            "set_enabled" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                let enabled = data
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .ok_or("missing bool field: enabled")?;
                self.set_enabled(home, &name, enabled)
            }
            "test" => {
                let data = data.ok_or("missing data")?;
                let name = crate::handlers::get_str(&data, "name")?;
                self.test(&name)
            }
            _ => Err(format!("unknown command: channels.{}", cmd)),
        }
    }
}

impl ChannelsHandler {
    /// channels.* 命名空间下的非通道辅助段：随 ChannelsConfig typed 序列化
    /// 出现在 channels 段对象里，但不是通道——不进 channels.list 清单，
    /// 也不接受 set_enabled 通道一键开关（BUG-20261228-090：outbox 泄漏成
    /// 伪通道行，前端把它渲染成带开关的云端通道，翻动的是 B60 续投箱总闸；
    /// outbox 的管理面在 ClusterSettings 死信面板）。新增非通道段时必须
    /// 加入此表。
    const NON_CHANNEL_SECTIONS: &'static [&'static str] = &["outbox"];

    fn list(&self, home: &str) -> Result<Option<serde_json::Value>, String> {
        let config = super::config::load_config(home)?;
        let json = serde_json::to_value(&config.channels)
            .map_err(|e| format!("failed to serialize channels: {}", e))?;
        // Return the channels object with enabled status summary
        let empty_map = serde_json::Map::new();
        let channels_map = json.as_object().unwrap_or(&empty_map);
        let summary: Vec<serde_json::Value> = channels_map
            .iter()
            .filter(|(name, _)| !Self::NON_CHANNEL_SECTIONS.contains(&name.as_str()))
            .map(|(name, value)| {
                let enabled = value
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                serde_json::json!({
                    "name": name,
                    "enabled": enabled,
                })
            })
            .collect();
        Ok(Some(serde_json::json!({ "channels": summary })))
    }

    fn get(&self, home: &str, name: &str) -> Result<Option<serde_json::Value>, String> {
        let config = super::config::load_config(home)?;
        let json = serde_json::to_value(&config.channels)
            .map_err(|e| format!("failed to serialize channels: {}", e))?;
        let channel = json
            .get(name)
            .ok_or_else(|| format!("channel '{}' not found", name))?
            .clone();
        // Mask sensitive fields
        let masked = mask_sensitive_fields(channel);
        Ok(Some(serde_json::json!({ "name": name, "config": masked })))
    }

    fn update(
        &self,
        home: &str,
        name: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let mut channel_config = data.get("config").ok_or("missing config field")?.clone();
        // 形状闸：单通道配置 `[]` 会在外层 object 的字段级 visit_seq 臂
        // 变成「全默认」合法值——该通道配置静默重置（BUG-20261120-027）。
        crate::handlers::require_object(&channel_config, "channel config")?;
        // 锁在 update_config 内——掩码还原 + 命中校验 + 回写全程串行，
        // 不可能出现并发丢更新。
        super::config::update_config(home, |config| {
            // Serialize channels to a mutable JSON object, update the channel, then re-parse
            let mut channels_json = serde_json::to_value(&config.channels)
                .map_err(|e| format!("failed to serialize channels: {}", e))?;
            if channels_json.get(name).is_none() {
                return Err(format!("channel '{}' not found", name));
            }
            // get 响应是脱敏形态：UI 回存时掩码值还原为存量原值，绝不落盘掩码。
            let existing = channels_json
                .get(name)
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            crate::handlers::restore_masked_named_fields(&mut channel_config, &existing)?;
            channels_json[name] = channel_config;
            config.channels = serde_json::from_value(channels_json)
                .map_err(|e| format!("failed to parse updated channels: {}", e))?;
            Ok(())
        })?;
        Ok(Some(serde_json::json!({ "updated": true, "name": name })))
    }

    fn set_enabled(
        &self,
        home: &str,
        name: &str,
        enabled: bool,
    ) -> Result<Option<serde_json::Value>, String> {
        // 非通道辅助段不接受通道一键开关（BUG-20261228-090）：清单里看不到
        // 的段，直接 WSAPI 调用也不能绕道——loud 拒且零写盘。
        if Self::NON_CHANNEL_SECTIONS.contains(&name) {
            return Err(format!(
                "'{}' 不是通道（channels.{0} 是内部策略段，不走通道一键开关；如需调整请直接编辑 config.json）",
                name
            ));
        }
        // 通道一键开关（2026-12-25 桌宠批）：typed 定位 channels 段子项
        // `enabled` 键写盘。与 update 同走 update_config 锁内「serialize
        // → 校验在册 → 回写 → re-parse」串行模式，只动 enabled 键不触碰
        // 其余字段（无整档 JSON 上行，无掩码还原面）。
        // 生效语义：通道实例在 gateway 装配期构造（web_init init_channels），
        // 写盘后重启网关生效——响应带 apply:"restart"，前端如实标注。
        super::config::update_config(home, |config| {
            let mut channels_json = serde_json::to_value(&config.channels)
                .map_err(|e| format!("failed to serialize channels: {}", e))?;
            let entry = channels_json
                .get_mut(name)
                .ok_or_else(|| format!("channel '{}' not found", name))?;
            if !entry.is_object() {
                return Err(format!("channel '{}' config is not an object", name));
            }
            entry["enabled"] = serde_json::Value::Bool(enabled);
            config.channels = serde_json::from_value(channels_json)
                .map_err(|e| format!("failed to parse updated channels: {}", e))?;
            Ok(())
        })?;
        Ok(Some(serde_json::json!({
            "updated": true,
            "name": name,
            "enabled": enabled,
            "apply": "restart",
            "note": "重启网关后生效",
        })))
    }

    fn test(&self, name: &str) -> Result<Option<serde_json::Value>, String> {
        Ok(Some(serde_json::json!({
            "name": name,
            "status": "not_implemented",
            "message": "Channel test not yet supported"
        })))
    }
}

// (, quality-hardening goal 冲刺 web): error arms
// (missing config file / update payload validation) + sensitive-field
// masking recursion（mask_sensitive_fields 已上移 handlers/mod.rs 共享，
// 凭据回显脱敏批次）.
#[cfg(test)]
mod s10b_tests;
