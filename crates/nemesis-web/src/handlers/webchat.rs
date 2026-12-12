//! webchat 通道管理面 handler（`webchat` feature，M1.5 进程内通道批）——
//! `webchat.status / enable / disable` 三命令（D6/D7/D5）。
//!
//! 引擎本体（`nemesis_webchat::Engine`）住 nemesisbot bin crate（依赖
//! nemesis-browser）——本 crate 无法命名该类型，故走**窄 trait 槽**：
//! 这里只定义 `WebChatSurface`（异步方法、JSON 进出），gateway 侧装配
//! 适配器经 `install_webchat_surface` 注入模块级 OnceLock（tiangong
//! 同款纪律——AppState 字面量测试遍布全库，加字段是断点级改动）。槽空
//! （headless / feature 裁剪构建 / 引擎装配失败）= 三命令全部诚实报错。
//!
//! 职责分工（enable/disable 全链）：
//! - **surface 侧**（nemesisbot 适配器）：`<home>/webchat/config.toml`
//!   enabled 写盘（D4 单一真相源）+ 登录探针（D7 免费快照）。
//! - **handler 侧**（本文件）：config.json `model_list` 条目幂等
//!   upsert/删除（raw RMW——model_list 变更的现行纪律，typed 视图
//!   DISABLED 注记同源）+ `agents.defaults.llm` 默认槽写入 + 运行时
//!   热切（`models.set_default` / `apply_runtime_swap` 同源复用）。
//!
//! 前端语义（D5 用户拍板）：enable 缺省 `set_default=true`——「登录好
//! 即默认」；disable 摘条目 + 默认回落（§3.4：其余模型原序第一个，
//! 无其余 = 置空 + `default_cleared` 注记）。

use crate::handlers::models::ModelsHandler;
use crate::handlers::require_home;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::sync::{Arc, OnceLock};

/// 窄 trait 槽：webchat 引擎的 WSAPI 投影面。nemesisbot 侧适配器实现
/// （`webchat_gateway::WebChatSurfaceAdapter`），本 crate 只见 JSON。
#[async_trait::async_trait]
pub trait WebChatSurface: Send + Sync {
    /// 站点清单 + 登录态投影。`probe=true` 才实探登录（免费快照求值，
    /// 但首次会 spawn 浏览器开站点 tab——「按启用就开窗登录」）；false
    /// 只报静态面（enabled 站点 login="unknown"，未启用 = "disabled"，
    /// 不起浏览器）。
    async fn status(&self, probe: bool) -> Result<serde_json::Value, String>;
    /// 启用站点（D4 写盘 + D7 登录探针开窗）。返回
    /// `{model_ids, default_model_id, login, login_hint}`——`model_ids`
    /// 是 handler 侧 model_list upsert 的输入（单一来源：适配器投影），
    /// `default_model_id` 是 set_default 目标（config 缺省变体条目）。
    async fn enable_site(&self, site: &str) -> Result<serde_json::Value, String>;
    /// 停用站点（D4 写盘）。返回 `{model_ids}`——handler 侧删除输入
    /// （该站点全部条目，含裸形态）。
    async fn disable_site(&self, site: &str) -> Result<serde_json::Value, String>;
}

static WEBCHAT_SURFACE: OnceLock<Arc<dyn WebChatSurface>> = OnceLock::new();

/// gateway 装配期注入（幂等：重复注入首者胜——引擎是进程级单例）。
pub fn install_webchat_surface(surface: Arc<dyn WebChatSurface>) -> bool {
    match WEBCHAT_SURFACE.set(surface) {
        Ok(()) => true,
        Err(_) => {
            tracing::warn!("[Webchat] surface 槽重复注入（首者胜）——引擎应只装配一次");
            false
        }
    }
}

fn webchat_surface() -> Result<Arc<dyn WebChatSurface>, String> {
    WEBCHAT_SURFACE
        .get()
        .cloned()
        .ok_or_else(|| "webchat 引擎未装配（gateway 未注入或 webchat feature 关闭）".to_string())
}

/// `agents.defaults.llm` 当前值（raw 直读——默认槽真相源）。
fn current_default_llm(home: &str) -> Result<String, String> {
    let cfg = crate::handlers::config::read_raw_config(home)?;
    Ok(cfg
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string())
}

/// model_list 现有条目的 `model_name` 集合（raw 直读）。
fn model_list_names(home: &str) -> Result<std::collections::HashSet<String>, String> {
    let cfg = crate::handlers::config::read_raw_config(home)?;
    Ok(cfg
        .get("model_list")
        .and_then(|v| v.as_array())
        .map(|l| {
            l.iter()
                .filter_map(|m| {
                    m.get("model_name")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                })
                .collect()
        })
        .unwrap_or_default())
}

/// model_list 条目幂等 upsert（webchat 形态）：`model_name` 命中即跳过；
/// 否则按 models.add 同款全字段空值形态落盘（protocol="webchat"、
/// api_base/api_key 空——进程内 lane 无 HTTP wire）。返回新增条目数。
fn upsert_webchat_entries(list: &mut Vec<serde_json::Value>, model_ids: &[String]) -> usize {
    let mut added = 0usize;
    for id in model_ids {
        if list
            .iter()
            .any(|m| m.get("model_name").and_then(|v| v.as_str()) == Some(id.as_str()))
        {
            continue;
        }
        list.push(serde_json::json!({
            "model_name": id,
            "model": id,
            "api_base": "",
            "api_key": "",
            "proxy": "",
            "auth_method": "",
            "connect_mode": "",
            "workspace": "",
            "reasoning_effort": "",
            "protocol": "webchat",
            // CLI `model add` parity：tag auto（tier 检测链后续可 probe）。
            "model_tier": "auto",
        }));
        added += 1;
    }
    added
}

/// 删除某站点全部 model_list 条目（按 `model_name ∈ ids`）。返回
/// （被删条目的对外引用身份清单, 剩余条目首个引用身份）。
fn remove_webchat_entries(
    list: &mut Vec<serde_json::Value>,
    ids: &[String],
) -> (Vec<String>, Option<String>) {
    let mut removed = Vec::new();
    list.retain(|m| {
        let name = m.get("model_name").and_then(|v| v.as_str()).unwrap_or("");
        if ids.iter().any(|i| i == name) {
            removed.push(super::models::entry_ref_identity(m));
            false
        } else {
            true
        }
    });
    let first_remaining = list.first().map(super::models::entry_ref_identity);
    (removed, first_remaining)
}

pub struct WebchatHandler;

#[async_trait::async_trait]
impl ModuleHandler for WebchatHandler {
    fn module_name(&self) -> &str {
        "webchat"
    }

    fn commands(&self) -> &'static [&'static str] {
        &["status", "enable", "disable"]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let surface = webchat_surface()?;
        match cmd {
            "status" => {
                let probe = data
                    .as_ref()
                    .and_then(|d| d.get("probe"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let mut out = surface.status(probe).await?;
                // is_default_model / in_model_list 后处理（handler 侧知识：
                // 默认槽真相源 = agents.defaults.llm；接入面真相源 =
                // model_list 条目）。后者是前端动作面的派生基——M1 默认
                // config 预置 deepseek enabled=true（独立网关首跑友好），
                // 全新安装下 config.toml「已启用」但 model_list 无条目，
                // 卡片必须显示「启用」而非「停用/设为默认」，否则设为默认
                // 会指向不存在的条目。
                let default_llm = current_default_llm(require_home(ctx)?)?;
                let names = model_list_names(require_home(ctx)?)?;
                if let Some(sites) = out.get_mut("sites").and_then(|v| v.as_array_mut()) {
                    for s in sites {
                        let ids: Vec<&str> = s
                            .get("model_ids")
                            .and_then(|v| v.as_array())
                            .map(|a| a.iter().filter_map(|i| i.as_str()).collect::<Vec<&str>>())
                            .unwrap_or_default();
                        let is_default = ids.iter().any(|x| *x == default_llm);
                        let in_list = ids.iter().any(|x| names.contains(*x));
                        s["is_default_model"] = serde_json::json!(is_default);
                        s["in_model_list"] = serde_json::json!(in_list);
                    }
                }
                Ok(Some(out))
            }
            "enable" => {
                let data = data.ok_or("missing request data")?;
                let site = crate::handlers::get_str(&data, "site")?;
                let set_default = data
                    .get("set_default")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true); // D5：登录好即默认（缺省 true）
                let r = surface.enable_site(&site).await?;
                let model_ids: Vec<String> = r
                    .get("model_ids")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                if model_ids.is_empty() {
                    return Err(format!("站点 {site} 无可路由模型（适配器校准检查）"));
                }
                let default_model_id = r
                    .get("default_model_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                // 幂等 upsert（raw RMW——model_list 变更现行纪律）。
                let mut upserted = 0usize;
                super::config::update_raw_config(require_home(ctx)?, |cfg| {
                    let list = cfg
                        .get_mut("model_list")
                        .and_then(|v| v.as_array_mut())
                        .ok_or("config.json has no model_list")?;
                    upserted = upsert_webchat_entries(list, &model_ids);
                    Ok(())
                })?;
                tracing::info!(
                    "[Web/WSAPI] webchat enable: session={} site={site} set_default={set_default} upserted={upserted}",
                    ctx.session_id
                );
                // set_default：走 models.set_default 同源全链（默认槽写盘 +
                // 运行时热切 + 项目 loop 通知）。幂等——已是默认则热切无害。
                let mut default_set = false;
                if set_default
                    && !default_model_id.is_empty()
                    && current_default_llm(require_home(ctx)?)? != default_model_id
                {
                    ModelsHandler::new()
                        .handle_cmd(
                            "set_default",
                            Some(serde_json::json!({ "name": default_model_id })),
                            ctx,
                        )
                        .await?;
                    default_set = true;
                }
                Ok(Some(serde_json::json!({
                    "enabled": true,
                    "site": site,
                    "model_ids": model_ids,
                    "default_model_id": default_model_id,
                    "default_set": default_set,
                    "login": r.get("login").cloned().unwrap_or(serde_json::json!("unknown")),
                    "login_hint": r.get("login_hint").cloned().unwrap_or(serde_json::Value::Null),
                })))
            }
            "disable" => {
                let data = data.ok_or("missing request data")?;
                let site = crate::handlers::get_str(&data, "site")?;
                let r = surface.disable_site(&site).await?;
                let model_ids: Vec<String> = r
                    .get("model_ids")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                // 摘条目 + 默认回落判定（同一 RMW 事务内摘除；回落写入在
                // 事务外走 set_default 同源——config_write_lock 非重入，
                // 不嵌套）。
                let (removed_refs, first_remaining) =
                    super::config::update_raw_config(require_home(ctx)?, |cfg| {
                        let list = cfg
                            .get_mut("model_list")
                            .and_then(|v| v.as_array_mut())
                            .ok_or("config.json has no model_list")?;
                        Ok(remove_webchat_entries(list, &model_ids))
                    })?;
                let default_llm = current_default_llm(require_home(ctx)?)?;
                let default_was_removed =
                    !default_llm.is_empty() && removed_refs.contains(&default_llm);
                tracing::info!(
                    "[Web/WSAPI] webchat disable: session={} site={site} removed={} default_was_removed={default_was_removed}",
                    ctx.session_id,
                    removed_refs.len()
                );
                // §3.4 回落：其余模型原序第一个（走 set_default 同源全链 =
                // 写盘 + 热切 + 项目 loop 通知）；一条都没有 = 置空 +
                // default_cleared 注记（无模型可热切，留空即诚实态）。
                let mut default_cleared = false;
                if default_was_removed {
                    match &first_remaining {
                        Some(next) => {
                            ModelsHandler::new()
                                .handle_cmd(
                                    "set_default",
                                    Some(serde_json::json!({ "name": next })),
                                    ctx,
                                )
                                .await?;
                        }
                        None => {
                            super::config::update_raw_config(require_home(ctx)?, |cfg| {
                                let obj = cfg
                                    .as_object_mut()
                                    .ok_or("config.json root is not an object")?;
                                let agents =
                                    obj.entry("agents").or_insert_with(|| serde_json::json!({}));
                                let defaults = agents
                                    .as_object_mut()
                                    .ok_or("config.json agents is not an object")?
                                    .entry("defaults")
                                    .or_insert_with(|| serde_json::json!({}));
                                defaults
                                    .as_object_mut()
                                    .ok_or("config.json agents.defaults is not an object")?
                                    .insert("llm".to_string(), serde_json::json!(""));
                                Ok(())
                            })?;
                            default_cleared = true;
                        }
                    }
                }
                Ok(Some(serde_json::json!({
                    "enabled": false,
                    "site": site,
                    "removed_models": removed_refs.len(),
                    "default_was_removed": default_was_removed,
                    "default_cleared": default_cleared,
                })))
            }
            _ => Err(format!("unknown command: webchat.{}", cmd)),
        }
    }
}

#[cfg(test)]
mod tests;
