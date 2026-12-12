//! webchat gateway 装配桥（webchat feature，M1.5 进程内通道批）。
//!
//! 三件事（tiangong_gateway 同构）：
//! 1. **引擎构造**（[`arm`]）：gateway 进程内单例 `Arc<Engine>`——
//!    `<home>/webchat/config.toml` + 适配器装载后 `Engine::new`。浏览器
//!    **懒 spawn**（首个 turn/probe 才起，gateway 启动零窗口）；登录态
//!    走专用 profile（`<home>/browser/webchat/`），与接管框架互不干扰。
//! 2. **lane hook 注入**：`set_webchat_lane_hook` 把构造闭包交给
//!    nemesis-providers 工厂（依赖倒挂闭合点——providers crate 不知道
//!    webchat/browser 的存在）。`protocol = "webchat"` 的 model_list
//!    条目从此在进程内解析执行，无 HTTP wire。引擎/适配器装载失败 =
//!    hook 不设 + WARN——webchat 条目运行期诚实报错（lane_hook 缺席
//!    文案），gateway 其余功能零影响。
//! 3. **WSAPI 面适配器**（[`WebChatSurfaceAdapter`]）：引擎 →
//!    `nemesis_web::handlers::webchat::WebChatSurface` 窄 trait 槽的桥
//!    （引擎类型住本 bin crate，web crate 无法命名——JSON 进出）。
//!    enabled 投影每次**现读磁盘**（D4：`config.toml` 是启用状态单一
//!    真相源；引擎构造期快照只服务 turn 参数，不投影开关态）。
//!
//! headless 入口（run/acp，D9）不调用 [`arm`]——lane hook 缺席 =
//! webchat 条目诚实报错，独立网关子命令（`webchat <site>`）不受影响。

use crate::webchat_provider::WebChatProvider;
use nemesis_providers::lane_hook::set_webchat_lane_hook;
use nemesis_webchat::adapter::load_adapters;
use nemesis_webchat::config::SiteConfig;
use nemesis_webchat::config::WebChatConfig;
use nemesis_webchat::engine::{Engine, LoginState};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// gateway 装配入口（post_agent.rs 调用，gateway 生命周期一次）。
/// 装配失败（配置/适配器装载 Err）= loud Err 由 caller WARN——hook 不设，
/// webchat 条目运行期诚实报错，gateway 存活。
pub fn arm(home: &Path) -> Result<(), String> {
    let config_path = home.join("webchat").join("config.toml");
    let cfg = WebChatConfig::load_or_default(&config_path)?;
    let adapters = load_adapters(&home.join("webchat").join("adapters"))?;
    let engine = Arc::new(Engine::new(home, cfg, adapters));

    // lane hook：工厂对 `protocol = "webchat"` 条目的构造回调。闭包只捕
    // 引擎 Arc——构造永远 Ok（错误在 chat 期按 FailoverError 语义诚实
    // 上抛，非构造期字符串）。
    let hook_engine = engine.clone();
    set_webchat_lane_hook(Some(Arc::new(
        move |fcfg: &nemesis_providers::factory::FactoryConfig| {
            let provider: Arc<dyn nemesis_providers::router::LLMProvider> = Arc::new(
                WebChatProvider::new(hook_engine.clone(), fcfg.llm_ref.clone()),
            );
            Ok(provider)
        },
    )));

    // WSAPI 面注入（webchat.* 三命令的后端）。
    let installed =
        nemesis_web::handlers::webchat::install_webchat_surface(Arc::new(WebChatSurfaceAdapter {
            engine,
            config_path,
        }));
    let _ = installed; // 首者胜语义（重复装配 WARN 在 install 内）
    Ok(())
}

/// WSAPI 面适配器：引擎 → web crate 窄 trait 槽（JSON 进出）。
struct WebChatSurfaceAdapter {
    engine: Arc<Engine>,
    config_path: PathBuf,
}

impl WebChatSurfaceAdapter {
    /// 磁盘现读 config（D4 单一真相源——enable/disable 立即反映在投影）。
    fn fresh_cfg(&self) -> Result<WebChatConfig, String> {
        WebChatConfig::load_or_default(&self.config_path)
    }

    /// 登录态 → JSON 投影（词表 = 前端消费契约）。
    fn login_json(st: &LoginState) -> serde_json::Value {
        match st {
            LoginState::Ready => serde_json::json!({ "login": "ready" }),
            LoginState::NeedLogin { hint } => {
                serde_json::json!({ "login": "need_login", "login_hint": hint })
            }
            LoginState::Unknown(reason) => {
                serde_json::json!({ "login": "unknown", "login_hint": reason })
            }
        }
    }

    /// 站点模型 id / 缺省变体投影（list_sites 单站点行）。
    fn site_projection(&self, site: &str) -> Result<(Vec<String>, String), String> {
        let brief = self
            .engine
            .list_sites()
            .into_iter()
            .find(|s| s.id == site)
            .ok_or_else(|| {
                format!(
                    "未知站点 {site:?}——可用站点: {:?}",
                    self.engine.adapter_ids()
                )
            })?;
        Ok((brief.model_ids, brief.default_variant))
    }
}

#[async_trait::async_trait]
impl nemesis_web::handlers::webchat::WebChatSurface for WebChatSurfaceAdapter {
    async fn status(&self, probe: bool) -> Result<serde_json::Value, String> {
        let disk = self.fresh_cfg()?;
        let mut sites = serde_json::to_value(self.engine.list_sites())
            .map_err(|e| format!("站点投影序列化失败: {e}"))?;
        if let Some(arr) = sites.as_array_mut() {
            for s in arr {
                let id = s
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                // enabled 以磁盘现值为准（引擎快照可能滞后）。
                let enabled = disk.site_enabled(&id);
                s["enabled"] = serde_json::json!(enabled);
                if !enabled {
                    s["login"] = serde_json::json!("disabled");
                    s["login_hint"] = serde_json::Value::Null;
                } else if probe {
                    let st = self.engine.probe_login(&id).await;
                    let merged = Self::login_json(&st);
                    s["login"] = merged["login"].clone();
                    s["login_hint"] = merged.get("login_hint").cloned().unwrap_or_default();
                } else {
                    s["login"] = serde_json::json!("unknown");
                    s["login_hint"] = serde_json::Value::Null;
                }
            }
        }
        Ok(serde_json::json!({ "gateway_mode": true, "sites": sites }))
    }

    async fn enable_site(&self, site: &str) -> Result<serde_json::Value, String> {
        // 适配器在册校验（报错文案 = 发现机制）。
        let (model_ids, default_variant) = self.site_projection(site)?;
        // D4 写盘：load → 改 → save（保留 server/browser/turn 等其余段）。
        let mut cfg = self.fresh_cfg()?;
        let prev_variant = cfg
            .sites
            .get(site)
            .map(|s| s.default_variant.clone())
            .unwrap_or_default();
        cfg.sites.insert(
            site.to_string(),
            SiteConfig {
                enabled: true,
                default_variant: prev_variant,
            },
        );
        cfg.save(&self.config_path)?;
        // D7 登录探针（免费快照）。开窗语义显式在此（2026-12-11 探针只
        // 读化：probe_login 不再 spawn——「按下即开窗登录」收编到 enable
        // 路径的 open_site）。open_site 失败（浏览器缺席等）不失败整个
        // enable——配置已写盘，登录态投影内嵌人工动作提示。probe_login
        // 绝不向上抛错（Unknown 臂内嵌原因）。
        let login = match self.engine.open_site(site).await {
            Ok(()) => self.engine.probe_login(site).await,
            Err(e) => LoginState::Unknown(format!("{e}")),
        };
        let mut out = Self::login_json(&login);
        out["model_ids"] = serde_json::json!(model_ids);
        out["default_variant"] = serde_json::json!(default_variant);
        // set_default 目标 = 缺省变体条目（handler 侧模型名形态）。
        out["default_model_id"] = serde_json::json!(if default_variant.is_empty() {
            format!("webchat/{site}")
        } else {
            format!("webchat/{site}-{default_variant}")
        });
        Ok(out)
    }

    async fn disable_site(&self, site: &str) -> Result<serde_json::Value, String> {
        // 在册校验（与 enable 同判——未知站点disable 也点名）。
        let (model_ids, _) = self.site_projection(site)?;
        // D4 写盘（site 键缺席 = 插入禁用记录——幂等可重入）。
        let mut cfg = self.fresh_cfg()?;
        let prev_variant = cfg
            .sites
            .get(site)
            .map(|s| s.default_variant.clone())
            .unwrap_or_default();
        cfg.sites.insert(
            site.to_string(),
            SiteConfig {
                enabled: false,
                default_variant: prev_variant,
            },
        );
        cfg.save(&self.config_path)?;
        Ok(serde_json::json!({ "model_ids": model_ids }))
    }
}
