//! 网关配置：`<home>/webchat/config.toml`。
//!
//! 文件缺失 = 全默认（端口 15750、deepseek 启用）——首跑友好；解析失败 =
//! loud 报错退出（fail-closed：静默回默认会让「我以为改了」的配置悄悄
//! 不生效，比启动失败更糟）。

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// 缺省绑定地址（15750：避开 15721 cc-switch / 49000 web / 37xxx harness /
/// 18xxx e2e 测试带）。
pub const DEFAULT_BIND: &str = "127.0.0.1:15750";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    pub bind: String,
    /// 可选 bearer token；空 = 仅 loopback 无鉴权。
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct BrowserConfig {
    /// "auto" | "edge" | "chrome" | "brave" | "vivaldi" | "chromium" | "custom"
    pub kind: String,
    /// kind=custom 时必填的自定义可执行文件路径。
    pub executable: String,
}

/// 单 turn 行为参数（全局缺省；适配器/变体可覆盖 quiet_ms）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TurnConfig {
    /// 完成判定：全文快照静默窗口（毫秒）。深思考变体建议调大。
    pub quiet_ms: u64,
    /// 单 turn 墙钟硬顶（毫秒）；到顶诚实报错并带已生成文本（interrupted）。
    pub max_turn_ms: u64,
    /// 完成轮询间隔（毫秒）。
    pub poll_interval_ms: u64,
    /// 发送后等待首字出现的窗口（毫秒）；超窗 = 发送失败（诚实报错）。
    pub first_token_ms: u64,
    /// 流式稳定窗（毫秒）：快照文本存续超窗才投递增量（emitter 锚点纪
    /// 律）；0 = 不过窗（收到即投，marker 守卫仍生效）。
    pub stable_ms: u64,
    /// 发送前页面就绪等待上限（毫秒）：输入框不在场/挑战未过 → 超窗
    /// 403（人工动作面）。
    pub ready_timeout_ms: u64,
}

impl Default for TurnConfig {
    fn default() -> Self {
        Self {
            quiet_ms: 2000,
            max_turn_ms: 300_000,
            poll_interval_ms: 400,
            first_token_ms: 30_000,
            stable_ms: 1000,
            ready_timeout_ms: 30_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct QueueConfig {
    /// 全局队列容量；满 → 503 背压。
    pub cap: usize,
}

impl QueueConfig {
    pub fn effective_cap(&self) -> usize {
        if self.cap == 0 { 4 } else { self.cap }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SiteConfig {
    pub enabled: bool,
    /// 缺省模型变体（适配器未声明变体时忽略）。
    pub default_variant: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebChatConfig {
    pub server: ServerConfig,
    pub browser: BrowserConfig,
    pub turn: TurnConfig,
    pub queue: QueueConfig,
    /// site id（适配器 [site] id）→ 站点开关与缺省变体。
    pub sites: BTreeMap<String, SiteConfig>,
}

impl Default for WebChatConfig {
    fn default() -> Self {
        Self {
            server: ServerConfig {
                bind: DEFAULT_BIND.to_string(),
                token: String::new(),
            },
            browser: BrowserConfig::default(),
            turn: TurnConfig::default(),
            queue: QueueConfig::default(),
            sites: BTreeMap::from([(
                "deepseek".to_string(),
                SiteConfig {
                    enabled: true,
                    default_variant: "chat".to_string(),
                },
            )]),
        }
    }
}

impl WebChatConfig {
    /// 加载配置；文件缺失 = 全默认，解析失败 = loud Err。
    pub fn load_or_default(path: &Path) -> Result<Self, String> {
        let raw = match std::fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!(
                    "[webchat] 配置文件 {} 不存在，使用全默认（bind {DEFAULT_BIND}）",
                    path.display()
                );
                return Ok(Self::default());
            }
            Err(e) => return Err(format!("读配置 {}: {e}", path.display())),
        };
        toml::from_str(&raw).map_err(|e| format!("解析配置 {}: {e}", path.display()))
    }

    /// 保存（M1.5 enable/disable 写回：站点 enabled 状态持久化的唯一
    /// 写点）。父目录缺席自动创建（首启无 `webchat/` 目录的工作区）。
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("建配置目录 {}: {e}", parent.display()))?;
        }
        let raw = toml::to_string_pretty(self)
            .map_err(|e| format!("序列化配置 {}: {e}", path.display()))?;
        std::fs::write(path, raw).map_err(|e| format!("写配置 {}: {e}", path.display()))
    }

    /// 某站点是否启用（适配器在册 + config enabled 双闸）。
    pub fn site_enabled(&self, site_id: &str) -> bool {
        self.sites.get(site_id).map(|s| s.enabled).unwrap_or(false)
    }

    /// 站点缺省变体（config > 适配器首变体）。
    pub fn default_variant(&self, site_id: &str, fallback: &str) -> String {
        self.sites
            .get(site_id)
            .map(|s| s.default_variant.clone())
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| fallback.to_string())
    }
}

#[cfg(test)]
mod tests;
