// 机械拆分：本文件内容由 lib.rs 原样搬入（纯代码搬家，行为零变更）。

use super::*;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ModelConfig {
    #[serde(default)]
    pub model_name: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub api_base: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub proxy: String,
    #[serde(default)]
    pub auth_method: String,
    #[serde(default)]
    pub connect_mode: String,
    /// 显式协议类型（LLM 协议选择器）：`anthropic`（别名
    /// `claude`，/v1/messages + x-api-key）/ `openai`（chat/completions +
    /// Bearer）/ `responses`（OpenAI Responses API）。空串 = 不指定，按
    /// provider/ 前缀与模型名关键词自动推断（现状行为，老条目零迁移）。
    /// 显式值优先于推断（显式 > 推断）；未知值在 factory 解析时 loud 拒绝。
    /// 只决定 wire 格式与 auth header——api_base 默认推断、价目表归属、
    /// 显示名仍由 provider 前缀管辖。
    #[serde(default)]
    pub protocol: String,
    /// 声明式模型角色：`conversation`（缺省/空，agent loop
    /// 主通道合法形态）/ `utility`（杂务通道，agents.small_model 消费：/compact
    /// 摘要 + 会话标题生成）/ `classifier`（分类/路由/打标）。后两者是对话
    /// 形态条目（probe/messages 可收发），但**不该坐默认对话模型槽**——三个
    /// default 槽写入点（CLI `--default`、唯一模型自动坐槽、WSAPI
    /// `models.set_default`）与 factory 装配点按 `is_conversation_role` 拒绝/
    /// 降级。值集统一定义 `nemesis_types::capability::normalize_model_role`。
    /// 空串不序列化（`skip_serializing_if`）——老条目 typed 保存字节零变化
    /// （零迁移完整语义；protocol 先例是无条件序列化，role 以空为常态故收紧）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    #[serde(default)]
    pub workspace: String,
    /// (half): reasoning-effort tier for this model ("off" | "low" |
    /// "medium" | "high"). Empty (the default) = send nothing and let the
    /// provider default apply. Written by `nemesisbot model set-effort`.
    #[serde(default)]
    pub reasoning_effort: String,
    /// Passthrough for untyped per-model keys（raw-Value 层约定：`model_tier` /
    /// `vision` / `vision_probe` / `max_output_tokens` 及未来键）。**没有这个
    /// flatten 时，任何 typed `save_config` 都会静默丢掉这些键**（dashboard
    /// models/config/channels/forge handler、save_live、credentials 迁移全走
    /// typed 保存）—— 二次回归根修。空表序列化时跳过（输出与
    /// 既有形态字节一致）。
    /// （四轮盲审）：BTreeMap——flatten map 的键序决定
    /// `save_config` 落盘字节；HashMap 每进程随机种子 → 同一份 config
    /// 两次保存字节不同（无谓 diff / mtime reload 抖动），BTreeMap 键序
    /// 确定，round-trip 字节稳定。
    #[serde(
        flatten,
        default,
        skip_serializing_if = "std::collections::BTreeMap::is_empty"
    )]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
}

// SEC-002（审查）：手写 Debug 替代 derive——api_key 一律脱敏。
// 模型列表常被 Debug/日志整段打印（agent_factory、dashboard handler 等），
// derive 会把 key 带进日志与故障报告。extra flatten map 不含结构化 secret
// 字段（per-model 键为 tier/vision/timeout 等开关），照常输出。
impl std::fmt::Debug for ModelConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelConfig")
            .field("model_name", &self.model_name)
            .field("model", &self.model)
            .field("api_base", &self.api_base)
            .field(
                "api_key",
                &if self.api_key.is_empty() {
                    "<empty>"
                } else {
                    "<redacted>"
                },
            )
            // SEC-002 同族（BUG-20261111-068）：proxy URL 可携带
            // userinfo 凭据（http://user:pass@host:port——reqwest
            // Proxy::all 直接消费），与 api_key 同脱敏面。
            .field("proxy", &debug_secret_value(&self.proxy))
            .field("auth_method", &self.auth_method)
            .field("connect_mode", &self.connect_mode)
            .field("protocol", &self.protocol)
            .field("workspace", &self.workspace)
            .field("reasoning_effort", &self.reasoning_effort)
            .field("extra", &self.extra)
            .finish()
    }
}

impl ModelConfig {
    pub fn validate(&self) -> Result<()> {
        if self.model_name.is_empty() {
            return Err(ConfigError::Validation("model_name is required".into()));
        }
        if self.model.is_empty() {
            return Err(ConfigError::Validation("model is required".into()));
        }
        Ok(())
    }

    /// Parse the model string to extract protocol and model identifier.
    /// Format: [protocol/]model-identifier (e.g., "openai/gpt-4o")
    pub fn parse_model(&self) -> (&str, &str) {
        if let Some(slash_pos) = self.model.find('/') {
            (&self.model[..slash_pos], &self.model[slash_pos + 1..])
        } else {
            ("openai", &self.model)
        }
    }
}

// ============================================================================
// Gateway, Tools, etc.
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GatewayConfig {
    #[serde(default = "default_gateway_host")]
    pub host: String,
    #[serde(default = "default_gateway_port")]
    pub port: i64,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        Self {
            host: default_gateway_host(),
            port: default_gateway_port(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolsConfig {
    #[serde(default)]
    pub web: WebToolsConfig,
    #[serde(default)]
    pub exec: ExecConfig,
    #[serde(default)]
    pub hardware: HardwareToolsConfig,
    /// 集群专业职能框架：图像生成（`generate_image` 工具）。
    #[serde(default)]
    pub image_gen: ImageGenConfig,
    /// message 工具（中途回复投递，`tools.message` 段）。
    #[serde(default)]
    pub message: MessageToolsConfig,
    /// background_start detach 开关（`tools.background_detach`，2026-12-31
    /// 跨重启存活）：true = 模型可起「gateway 重启后仍存活、下次启动被
    /// 收养」的后台任务。默认 false（保守——常驻进程面默认不给模型）。
    /// 关闸时模型请求 detach 诚实拒绝（工具不静默降级）。
    #[serde(default)]
    pub background_detach: bool,
}

/// message 工具配置（`tools.message` 段，2026-12-07）。工具语义 =
/// 模型在回合中途向用户当前会话投递即时消息（Dashboard Work 时间线段 +
/// IM 消息 + jsonl 注记行），终局为空时自动收作终局回复。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MessageToolsConfig {
    /// 注册总闸。默认 false（与 i2c/spi 同款纪律，用户拍板 2026-12-07）：
    /// 默认部署工具不注册（模型不可见，接线点按名识别自然不命中）；
    /// 需要中途回复能力的部署显式加
    /// `"tools": { "message": { "enabled": true } }` 开启。
    #[serde(default)]
    pub enabled: bool,
}

/// 图像生成配置（`tools.image_gen` 段）。模型解析：`model` 显式别名
/// 优先；缺省取 model_list 中**唯一** protocol=images-openai 条目（缺失/
/// 歧义在注册期诚实报错，工具不注册）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImageGenConfig {
    /// 图像模型别名（model_list 条目的 model_name）。None = 唯一 images-openai
    /// 条目自动解析。
    #[serde(default)]
    pub model: Option<String>,
    /// 单次图像生成墙钟超时（秒）。0/缺省 = 120。
    #[serde(default)]
    pub timeout_secs: u64,
}

impl ImageGenConfig {
    /// 生效超时（0/缺省 → 120s）。
    pub fn effective_timeout_secs(&self) -> u64 {
        if self.timeout_secs == 0 {
            120
        } else {
            self.timeout_secs
        }
    }
}

/// GPIO 白名单：I2C 地址访问策略（`tools.hardware` 段）。
/// 空段列表 = 内置默认（可自由寻址空间 0x08-0x77）；deny 优先于 allow。
/// 2026-11-06：新增 `enabled` 总闸（默认 false）——i2c/spi 工具显式开才
/// 注册，桌面/服务器部署不再为硬件长尾付出工具面存在感。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HardwareToolsConfig {
    /// 硬件总线工具（i2c/spi）注册总闸。默认 false（用户拍板 2026-11-06
    /// 默认关）；IoT/嵌入式场景在 `tools.hardware.enabled = true` 显式开。
    #[serde(default)]
    pub enabled: bool,
    /// 允许的 7 位地址段 `[[lo, hi],...]`（闭区间）；空 = 内置默认 0x08-0x77。
    #[serde(default)]
    pub i2c_allow_ranges: Vec<(u8, u8)>,
    /// 拒绝的地址段（在 allow 之上再排除，用于屏蔽已知有风险的设备地址）。
    #[serde(default)]
    pub i2c_deny_ranges: Vec<(u8, u8)>,
}

// SEC-002 Debug 脱敏宏（BUG-20261111-068 定义；BUG-20261114-063 起
// 向 sections 兄弟模块开放——tools.web 搜索段 api_key 复用同一脱敏形态）。
use super::channels::impl_redacted_debug;

// 容器层 derive(Debug) 安全（BUG-20261114-063）：无凭据专字段，Debug
// 递归进 brave/perplexity 走下方脱敏 impl。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WebToolsConfig {
    #[serde(default)]
    pub brave: BraveConfig,
    #[serde(default)]
    pub duckduckgo: DuckDuckGoConfig,
    #[serde(default)]
    pub perplexity: PerplexityConfig,
}

// SEC-002 Debug 脱敏（BUG-20261114-063）：api_key = 搜索服务明文密钥，
// derive(Debug) 会把明文带进 Config 顶层 derive(Debug) 递归面。
#[derive(Clone, Serialize, Deserialize)]
pub struct BraveConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_max_results")]
    pub max_results: i64,
}

impl Default for BraveConfig {
    /// 手写收敛（同批）：`max_results` 字段级缺省 5，
    /// derive 给 0——enabled 缺省关使分歧平时不可达，用户开启后保存的
    /// 0 会被 agent_factory `.max(1)` 钳成 1 条结果（模板语义 5）。
    fn default() -> Self {
        Self {
            enabled: false,
            api_key: String::new(),
            max_results: default_max_results(),
        }
    }
}

impl_redacted_debug!(BraveConfig {
    plain { enabled, max_results }
    secret { api_key }
});

// 注意：DuckDuckGoConfig 刻意**不**收敛双路径（排除项）——
// 键缺席（Default false）与出厂模板的显式 `{enabled: false}` 一致；键在场但
// enabled 缺席（字段级 true）表示用户主动配置该段=想启用。两路各服务各自
// 人群，任何收敛方向都会翻转其中一路的产品默认行为。
// （BUG-20261121-003）enabled 双路径刻意保留，max_results **不属**双路径
// 范畴——derive(Default) 给 0 曾与字段级缺省 5（extra_serde_default_
// max_results_for_duckduckgo）分裂：段缺席（`#[serde(default)]` 段级缺省走
// Default::default()）或 Dashboard 启用后 round-trip 落盘 0，被
// agent_factory `.max(1)` 钳成 1 条结果（模板/hardcoded fallback/字段级
// 语义全仓一致 = 5）。手写 Default 收敛对齐 BraveConfig/PerplexityConfig
// 同批先例。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuckDuckGoConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_max_results")]
    pub max_results: i64,
}

impl Default for DuckDuckGoConfig {
    /// 手写收敛 max_results = 5（同批 BraveConfig/PerplexityConfig 先例，
    /// BUG-20261121-003）；enabled 保持 false（双路径刻意不收敛，上方注记）。
    fn default() -> Self {
        Self {
            enabled: false,
            max_results: default_max_results(),
        }
    }
}

// SEC-002 Debug 脱敏（BUG-20261114-063）：同 BraveConfig。
#[derive(Clone, Serialize, Deserialize)]
pub struct PerplexityConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub api_key: String,
    #[serde(default = "default_max_results")]
    pub max_results: i64,
}

impl Default for PerplexityConfig {
    /// 手写收敛（同批，BraveConfig 同理）。
    fn default() -> Self {
        Self {
            enabled: false,
            api_key: String::new(),
            max_results: default_max_results(),
        }
    }
}

impl_redacted_debug!(PerplexityConfig {
    plain { enabled, max_results }
    secret { api_key }
});

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecConfig {
    /// 危险闸总开关（2026-12-09 用户拍板）：false = 整表关闭（内置 42 条
    /// 与 custom 替换表一律不参与生效表），供无人值守作战等场景撤掉
    /// 词表闸；`deny_extra` **不受此开关管辖**——用户显式追加的条目仍然
    /// 生效（关闭总闸 ≠ 作废用户意志）。缺省 true = 既有行为字节不变
    /// （2026-11-20「不设整表总开关」裁决被本键取代）。
    #[serde(default = "default_true")]
    pub deny_enabled: bool,
    #[serde(default)]
    pub enable_deny_patterns: bool,
    #[serde(default)]
    pub custom_deny_patterns: Vec<String>,
    /// deny 词表逐条关闭名单（2026-11-20 危险闸页面）：内置词条 `name`
    /// 列表，命中判定时跳过。增量覆盖语义——只关点名的条目，其余防线
    /// 保留（替代「手抄整表」的产品形态；旧 `custom_deny_patterns` 整表
    /// 替换键保留为高级出口，UI 不暴露）。未知 name 消费点忽略（版本
    /// 漂移容忍）。
    #[serde(default)]
    pub deny_disabled: Vec<String>,
    /// 追加自定义 deny 正则（2026-11-20 危险闸页面）：与内置词表**叠加**
    /// 生效（name 形如 `extra:N`，不可伪装内置名）。编译失败逐条丢弃
    /// + warn，不清空不回落——内置未关条目防线仍在。
    #[serde(default)]
    pub deny_extra: Vec<String>,
    /// exec 同步阻塞超时上限（秒）。0/缺省 = 600（旧行为字节不变）；
    /// 配正数时生效且下限保护（<30 视作 30，防止部署侧配出必然超时）。
    /// 上限高度 = estop 残留窗口（estop 只拒新 dispatch 不打断在飞
    /// exec，超时收尸是唯一在飞终止原语），属部署主权参数——LLM 侧
    /// `timeout` 参数语义不变（缺省 30，超过上限被 clamp）。
    #[serde(default)]
    pub max_timeout_secs: u64,
    /// 段内未建模键保真（ModelConfig.extra / PluginsHostConfig.extra 同款
    /// round-trip 机制）：没有这个 flatten 时，任何 typed 保存经手
    /// `tools.exec` 段（危险闸 `exec_deny_set` 等 update_config 闭包）都会
    /// 把手编实验键 / 未来版本新增键静默抹掉。BTreeMap 键序确定
    /// （HashMap 每进程随机种子 → 同一份 config 两次保存字节不同，无谓
    /// diff / mtime reload 抖动）；空表序列化跳过（输出与既有形态字节
    /// 一致）。
    #[serde(
        flatten,
        default,
        skip_serializing_if = "std::collections::BTreeMap::is_empty"
    )]
    pub extra: std::collections::BTreeMap<String, serde_json::Value>,
}

/// 手写 Default（不用 derive）：`deny_enabled` 的程序化默认必须与 serde
/// 缺席键默认一致（**true**）——derive bool 会落 false，任何
/// `ExecConfig::default()` 形态（测试 helper、ToolsConfig 默认装配）都会
/// 静默变成「闸关着」，与反序列化语义分裂（plugin_bootstrap
/// self_bootstrap 同类陷阱）。
impl Default for ExecConfig {
    fn default() -> Self {
        Self {
            deny_enabled: true,
            enable_deny_patterns: false,
            custom_deny_patterns: Vec::new(),
            deny_disabled: Vec::new(),
            deny_extra: Vec::new(),
            max_timeout_secs: 0,
            extra: std::collections::BTreeMap::new(),
        }
    }
}

impl ExecConfig {
    /// 生效上限（0/缺省 → 600；<30 → 30 下限保护）。
    pub fn effective_max_timeout_secs(&self) -> u64 {
        if self.max_timeout_secs == 0 {
            600
        } else {
            self.max_timeout_secs.max(30)
        }
    }
}
