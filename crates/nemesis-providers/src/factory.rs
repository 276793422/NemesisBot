//! Provider factory (create provider from config).

use crate::anthropic::{AnthropicConfig, AnthropicProvider};
use crate::claude_cli::{ClaudeCliConfig, ClaudeCliProvider};
use crate::codex::{CodexConfig, CodexProvider};
use crate::codex_cli::{CodexCliConfig, CodexCliProvider};
use crate::github_copilot::{GitHubCopilotConfig, GitHubCopilotProvider};
use crate::http_provider::{HttpProvider, HttpProviderConfig};
use crate::model_ref::{normalize_provider, parse_model_ref};
use crate::router::LLMProvider;
use std::collections::HashMap;
use std::sync::Arc;

/// Provider type identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderType {
    HttpCompat,
    Anthropic,
    Codex,
    ClaudeCli,
    CodexCli,
    GitHubCopilot,
    /// webchat 进程内 lane（M1.5）：无 HTTP wire，构造经 lane hook 短路
    /// 进宿主进程的浏览器引擎（lane_hook.rs）。仅 gateway 进程可用。
    WebChat,
}

impl ProviderType {
    /// 该 wire 协议能否随请求承载图片字节（HTTP 型 lane 全部能——
    /// `image_url` part 是各家 HTTP API 通行形态；CLI 型三 lane 不能——
    /// 模型在用户本机 CLI 子进程里跑，图片没有上行通路）。webchat 同理
    /// 不能：网页输入框只接受文本，图片 part 拍平层诚实注记忽略。
    ///
    /// 穷举 match：新增 lane 变体时编译器强制回答此问——漏答 = 编译
    /// 失败，不靠人记。消费点 = nemesis-agent vision 解析的通道折入
    /// （`current_vision_override`）。
    pub fn carries_images(&self) -> bool {
        match self {
            ProviderType::HttpCompat | ProviderType::Anthropic | ProviderType::Codex => true,
            ProviderType::ClaudeCli
            | ProviderType::CodexCli
            | ProviderType::GitHubCopilot
            | ProviderType::WebChat => false,
        }
    }
}

/// Resolved provider selection from config.
/// SEC-002（BUG-20261111-068 家族 providers 侧补漏）：api_key 脱敏。
#[derive(Clone)]
pub struct ProviderSelection {
    pub provider_type: ProviderType,
    pub api_key: String,
    pub api_base: String,
    pub model: String,
    pub workspace: String,
    pub connect_mode: String,
    pub account_id: String,
    /// Per-model 请求超时秒数（P3A 超时对齐）。0 = lane 默认（600s）。
    pub timeout_secs: u64,
}

crate::debug_redact::impl_redacted_debug!(ProviderSelection {
    plain {
        provider_type,
        api_base,
        model,
        workspace,
        connect_mode,
        account_id,
        timeout_secs,
    }
    secret {
        api_key,
    }
});

/// Factory configuration for resolving providers.
/// SEC-002（BUG-20261111-068 家族 providers 侧补漏）：api_key / proxy
/// （可带 userinfo 凭据）/ headers map 脱敏。
#[derive(Clone, Default)]
pub struct FactoryConfig {
    /// The LLM reference string (e.g. "anthropic/claude-sonnet", "claude-cli/claude-code").
    pub llm_ref: String,
    /// API key override.
    pub api_key: String,
    /// API base URL override.
    pub api_base: String,
    /// Workspace path for CLI providers.
    pub workspace: String,
    /// Connect mode for GitHub Copilot.
    pub connect_mode: String,
    /// Account ID for Codex providers.
    pub account_id: String,
    /// 显式协议类型（模型条目 protocol 字段，LLM 协议选择器）：非空时钉死
    /// wire 协议，优先于 llm_ref 前缀推断（显式 > 推断）。canonical 值：
    /// `anthropic`（别名 `claude`）/ `openai`（chat/completions）/ `responses`
    /// （OpenAI Responses API）。空 = 按前缀推断（现状行为）。未知值 loud 报错。
    pub protocol: String,
    /// Additional headers for HTTP provider.
    pub headers: HashMap<String, String>,
    /// Per-model 单请求超时秒数（P3A 超时对齐）：来自模型条目
    /// extra `timeout_secs`（provider_resolver 提取）。0 = 未设置，落 lane
    /// 默认 600s——此前 anthropic/codex/http-compat 各自写死 120s，与
    /// openai 兼容 lane 的 600s 口径分裂（评审 LLM 连续精确 120s 超时根因）。
    pub timeout_secs: u64,
    /// Per-model 出站代理 URL（代理接线修复）：来自模型条目
    /// `proxy` 字段（provider_resolver 透传），支持 http/socks5（reqwest
    /// `Proxy::all`）。空 = 不代理。此前 FactoryConfig 无此字段、HttpCompat
    /// lane 硬编码 `proxy: None`——模型管理页填的代理是「配置可见但执行
    /// 失效」的死配置（factory 整合期回归）。CLI 型 lane（claude-cli/
    /// codex-cli 子进程）不消费此字段：经进程环境变量 HTTPS_PROXY 代理。
    pub proxy: String,
    /// per-model 流式开关（stream 键）：来自模型条目 `stream`
    /// 字段（provider_resolver 透传）。值集：空（auto）/ "yes" / "no"。
    /// auto = codex lane 流式（墙钟根因修复形态）、anthropic/openai 兼容
    /// lane 维持非流式；yes = 强制内部流式（聚合 chat_stream，chat() 对外
    /// 签名不变）；no = 逃生门强制非流式。语义对齐 protocol：构造期消费，
    /// 改条目需重新设默认或重启。CLI 型 lane 不消费此字段。
    pub stream_mode: String,
    /// per-model 缓存断点显式化：来自模型条目
    /// `cache_breakpoints` 字段（provider_resolver 透传）。仅 anthropic
    /// lane 消费（system 尾 + tools 尾注入 ephemeral 断点）；其他 lane
    /// 忽略 + 构造期一次 WARN。语义对齐 protocol：构造期消费。
    pub cache_breakpoints: bool,
    /// per-model 请求体逃生舱（2026-11-09 extra_body 键，U1 强度翻译配套）：
    /// 来自模型条目 `extra_body` 字段（provider_resolver 透传）。仅
    /// HttpCompat lane 消费（构造请求体末段浅合并，显式键 > effort 自动
    /// 翻译）；其他 lane 忽略 + 构造期一次 WARN。缺省 Null = 零合并。
    pub extra_body: serde_json::Value,
}

crate::debug_redact::impl_redacted_debug!(FactoryConfig {
    plain {
        llm_ref,
        api_base,
        workspace,
        connect_mode,
        account_id,
        protocol,
        timeout_secs,
        stream_mode,
        cache_breakpoints,
        extra_body,
    }
    secret {
        api_key,
        proxy,
    }
    secret_map {
        headers,
    }
});

/// 全 lane 统一的单请求默认超时（超时阶梯最内层；外层链见 CLAUDE.md）。
/// `pub`：nemesis-agent recovery 外层包裹超时缺省跟随本值 + 余量
///（`config_watch::current_provider_call_timeout_secs`）——外层必须大于
/// 内层，lane 默认上调时外层自动跟进，不再各自维护魔数。
pub const DEFAULT_TIMEOUT_SECS: u64 = 600;

/// 0（未设置）落 lane 默认，>0 透传用户显式配置。
fn effective_timeout(configured: u64) -> u64 {
    if configured > 0 {
        configured
    } else {
        DEFAULT_TIMEOUT_SECS
    }
}

/// Resolve a provider selection from factory config.
pub fn resolve_provider_selection(cfg: &FactoryConfig) -> Result<ProviderSelection, String> {
    // 裸模型名（无 "provider/" 前缀，含 provider 解析为空的 "/name" 形态）没有
    // 可信 provider 归属：默认 openai 会把它们误路由到 Codex Responses API
    // （POST {base}/responses + 模型重映射 gpt-5.2，第三方 OpenAI 兼容端点全灭）。
    // 默认落 HttpCompat（chat/completions 是 OpenAI 兼容通用语）；显式
    // "openai/x" 前缀不受影响，仍走 Codex。生产实证：dashboard
    // 裸名 glm-5.3-flash → "auth failure for provider codex/gpt-5.2: status 401"。
    let model_ref = parse_model_ref(&cfg.llm_ref, "http-compat")
        .ok_or_else(|| "empty LLM reference".to_string())?;

    let provider_name = normalize_provider(&model_ref.provider);

    let mut sel = ProviderSelection {
        provider_type: ProviderType::HttpCompat,
        api_key: cfg.api_key.clone(),
        api_base: cfg.api_base.clone(),
        model: model_ref.model.clone(),
        workspace: if cfg.workspace.is_empty() {
            ".".to_string()
        } else {
            cfg.workspace.clone()
        },
        connect_mode: cfg.connect_mode.clone(),
        account_id: cfg.account_id.clone(),
        timeout_secs: cfg.timeout_secs,
    };

    // Handle special providers first（CLI 型是本地进程不是 wire 协议，
    // 不受显式 protocol 影响）
    match provider_name.as_str() {
        "claude-cli" | "claude-code" | "claudecode" | "claudecodec" => {
            sel.provider_type = ProviderType::ClaudeCli;
            return Ok(sel);
        }
        "codex-cli" | "codex-code" => {
            sel.provider_type = ProviderType::CodexCli;
            return Ok(sel);
        }
        "github_copilot" | "copilot" => {
            sel.provider_type = ProviderType::GitHubCopilot;
            return Ok(sel);
        }
        _ => {}
    }

    // 显式协议覆盖（LLM 协议选择器，既定语义）：openai =
    // chat/completions（业界通行），responses = OpenAI Responses API
    // （内部 CodexProvider），anthropic = Claude 消息协议。与旧前缀语义的
    // 分歧是刻意的：显式选择就该是用户读到的含义；旧前缀路径（protocol
    // 为空）行为不变。provider 前缀继续管 api_base 默认推断/价目表/显示。
    if !cfg.protocol.is_empty() {
        // 值集归一走统一定义 nemesis_types::capability:normalize_model_protocol。
        let protocol = nemesis_types::capability::normalize_model_protocol(&cfg.protocol)?;
        match protocol.as_str() {
            "anthropic" => {
                sel.provider_type = ProviderType::Anthropic;
                if sel.api_base.is_empty() {
                    sel.api_base = "https://api.anthropic.com".to_string();
                }
            }
            "openai" => {
                sel.provider_type = ProviderType::HttpCompat;
                if sel.api_base.is_empty() {
                    sel.api_base = "https://api.openai.com/v1".to_string();
                }
            }
            "responses" => {
                sel.provider_type = ProviderType::Codex;
                if sel.api_base.is_empty() {
                    sel.api_base = "https://chatgpt.com/backend-api/codex".to_string();
                }
            }
            // 图像协议不是对话协议（集群专业职能框架）：chat Provider
            // 形状完全不符（无流式无工具调用），构造路径 loud 拒绝——深度
            // 防误配（唯一消费点 = generate_image 工具，直连 images 模块）。
            "images-openai" => {
                return Err("protocol 'images-openai' 是图像生成协议，不能作为对话模型\
                     （generate_image 工具经 tools.image_gen 配置消费，不占用 \
                     agent 默认模型槽）"
                    .to_string());
            }
            // webchat：进程内 lane（M1.5）。api_base 无意义（无 HTTP wire），
            // 不做默认推断；构造分发在 create_provider 咽喉点走 lane hook。
            "webchat" => {
                sel.provider_type = ProviderType::WebChat;
            }
            _ => unreachable!("normalize_model_protocol only returns the canonical set"),
        }
        return Ok(sel);
    }

    // Handle standard providers
    match provider_name.as_str() {
        "anthropic" => {
            sel.provider_type = ProviderType::Anthropic;
            if sel.api_base.is_empty() {
                sel.api_base = "https://api.anthropic.com".to_string();
            }
        }
        "openai" => {
            sel.provider_type = ProviderType::Codex;
            if sel.api_base.is_empty() {
                sel.api_base = "https://chatgpt.com/backend-api/codex".to_string();
            }
        }
        _ => {
            sel.provider_type = ProviderType::HttpCompat;
            if sel.api_key.is_empty() {
                // model_ref.model 已是 provider 前缀化串，别再拼一遍
                // provider_name（曾产出 zhipu/zhipu/glm-4.7-flash 双前缀，
                // 集群事故报文用户亲）。
                return Err(format!(
                    "no API key configured for provider: {} (model: {})\n\
                     Use: nemesisbot model add --model {} --key <YOUR_KEY> --default",
                    provider_name, model_ref.model, model_ref.model
                ));
            }
        }
    }

    Ok(sel)
}

/// Create a provider from factory config.
pub fn create_provider(cfg: &FactoryConfig) -> Result<Arc<dyn LLMProvider>, String> {
    let sel = resolve_provider_selection(cfg)?;

    // BUG-20261122-038 构造期请求头防线；语义勘误 BUG-20261123-013：
    // reqwest .header() 对含换行/控制字符的值**不是 panic**（builder poison，
    // send() 立即报 "builder error"，vendored 源码核实+探针钉死）——真病象
    // 是错误不点名哪个字段：粘贴 key 带尾随换行时首个 LLM 请求全挂且看不出
    // 原因。在唯一生产装配点 trim+拒绝，把排障上提为构造期点名报错。消费
    // 凭据的进程内 lane（Anthropic/Codex/HttpCompat）覆盖；CLI 型 lane 不
    // 消费该字段（factory.rs 文档）、Copilot config 也不消费 api_key
    // （copilot_config 无此字段）——不误拒。
    let mut sel = sel;
    if matches!(
        sel.provider_type,
        ProviderType::Anthropic | ProviderType::Codex | ProviderType::HttpCompat
    ) {
        sel.api_key = nemesis_utils::header_guard::header_safe_credential("api_key", &sel.api_key)
            .map_err(|e| format!("model {} 拒绝装配：{e}", sel.model))?;
    }
    if !sel.account_id.is_empty()
        && let Err(e) =
            nemesis_utils::header_guard::header_safe_credential("account_id", &sel.account_id)
    {
        // account_id 是可选头：非法 → 置空（header 省略）+ WARN 降级，
        // 不拒装配（与 api_key 的凭据地位不同）。
        tracing::warn!("[Factory] {e}；Chatgpt-Account-Id 头已省略");
        sel.account_id.clear();
    }

    // cache_breakpoints 仅 anthropic lane 消费；其他 lane 显式开启 =
    // 配置对该 lane 无效，进程内一次 WARN（Once 锁——provider 构造虽是
    // 低频事件，仍不逐次刷屏），行为照旧不失败。
    static CACHE_BP_WARN: std::sync::Once = std::sync::Once::new();
    if cfg.cache_breakpoints && !matches!(sel.provider_type, ProviderType::Anthropic) {
        CACHE_BP_WARN.call_once(|| {
            tracing::warn!(
                lane = ?sel.provider_type,
                "模型条目 cache_breakpoints 仅 anthropic 协议 lane 生效，当前 lane 忽略该开关"
            );
        });
    }

    // extra_body 仅 HttpCompat lane 消费（强度翻译逃生舱）；其他 lane
    // 显式配置 = 配置对该 lane 无效，同款进程内一次 WARN，行为照旧。
    static EXTRA_BODY_WARN: std::sync::Once = std::sync::Once::new();
    if !cfg.extra_body.is_null() && !matches!(sel.provider_type, ProviderType::HttpCompat) {
        EXTRA_BODY_WARN.call_once(|| {
            tracing::warn!(
                lane = ?sel.provider_type,
                "模型条目 extra_body 仅 openai 兼容 lane 生效，当前 lane 忽略该配置"
            );
        });
    }

    let provider: Arc<dyn LLMProvider> = match sel.provider_type {
        ProviderType::Anthropic => {
            let anthropic_cfg = AnthropicConfig {
                api_key: sel.api_key,
                base_url: sel.api_base,
                default_model: sel.model,
                timeout_secs: effective_timeout(sel.timeout_secs),
                proxy: opt_proxy(cfg),
                stream_mode: cfg.stream_mode.clone(),
                cache_breakpoints: cfg.cache_breakpoints,
            };
            Arc::new(AnthropicProvider::new(anthropic_cfg))
        }
        ProviderType::Codex => {
            let codex_cfg = CodexConfig {
                api_key: sel.api_key,
                account_id: sel.account_id,
                default_model: sel.model,
                base_url: sel.api_base,
                timeout_secs: effective_timeout(sel.timeout_secs),
                proxy: opt_proxy(cfg),
                stream_mode: cfg.stream_mode.clone(),
                ..Default::default()
            };
            Arc::new(CodexProvider::new(codex_cfg))
        }
        ProviderType::ClaudeCli => {
            let cli_cfg = ClaudeCliConfig {
                workspace: sel.workspace,
                ..Default::default()
            };
            Arc::new(ClaudeCliProvider::new(cli_cfg))
        }
        ProviderType::CodexCli => {
            let cli_cfg = CodexCliConfig {
                workspace: sel.workspace,
                ..Default::default()
            };
            Arc::new(CodexCliProvider::new(cli_cfg))
        }
        ProviderType::GitHubCopilot => Arc::new(GitHubCopilotProvider::new(copilot_config(&sel))),
        ProviderType::HttpCompat => {
            let http_cfg = HttpProviderConfig {
                name: "http-compat".to_string(),
                base_url: sel.api_base,
                api_key: sel.api_key,
                default_model: sel.model,
                timeout_secs: effective_timeout(sel.timeout_secs),
                // BUG-20261122-038：自定义头对构造期拦截（非法名/值原样透传
                // 会在首请求报不点名的 builder error）；非法对丢弃 + WARN
                //（值不落日志）。
                headers: nemesis_utils::header_guard::filter_valid_header_pairs(
                    "http-compat",
                    &cfg.headers,
                ),
                proxy: opt_proxy(cfg),
                preserve_prefix: false,
                stream_mode: cfg.stream_mode.clone(),
                extra_body: cfg.extra_body.clone(),
            };
            Arc::new(HttpProvider::new(http_cfg))
        }
        // webchat 进程内 lane（M1.5）：本 crate 不知道 nemesis-webchat/
        // nemesis-browser 的存在——构造经宿主（gateway 装配期）注入的
        // lane hook 短路（lane_hook.rs 依赖倒挂）。hook 缺席 = loud 诚实
        // 报错（headless 入口未装配浏览器引擎），不静默降级。
        ProviderType::WebChat => crate::lane_hook::construct_webchat_provider(cfg)?,
    };

    Ok(provider)
}

/// 空串 → None（不代理）；非空透传。供三个 HTTP lane 共用。
fn opt_proxy(cfg: &FactoryConfig) -> Option<String> {
    if cfg.proxy.is_empty() {
        None
    } else {
        Some(cfg.proxy.clone())
    }
}

/// Copilot lane 装配（提取纯函数供透传链测试，decide_output 同款可测性
/// 先例）。BUG-20261120-014：此前 `..Default::default()` 落 serde 默认
/// 120s 且工厂不透传 `sel.timeout_secs`——per-model 超时是「配置可见但
/// 执行失效」的死配置，lane 默认 120s 也违反 P3A「全 lane 统一默认
/// 600s」超时阶梯（外层 `config_watch` 按同一 per-model 值 +30s 余量跟随，
/// 内层修正后阶梯序不破）。修复 = 与其余三分支同源：`effective_timeout`
/// （0=未设置落 600，>0 透传显式值）。
fn copilot_config(sel: &ProviderSelection) -> GitHubCopilotConfig {
    GitHubCopilotConfig {
        uri: sel.api_base.clone(),
        connect_mode: sel.connect_mode.clone(),
        default_model: sel.model.clone(),
        timeout_secs: effective_timeout(sel.timeout_secs),
    }
}

/// 启动装配专用：构造失败 → NullProvider（网关无 LLM 降级启动，双击直启
/// goal）。返回 (provider, 装配告警)：告警由调用方打日志——
/// factory 层不打日志（保持纯函数）。一次性 CLI 入口（run/probe/连通性
/// 测试）继续用 [`create_provider`]：它们就该 loud 失败。
pub fn create_provider_or_null(cfg: &FactoryConfig) -> (Arc<dyn LLMProvider>, Option<String>) {
    match create_provider(cfg) {
        Ok(p) => (p, None),
        Err(e) => (crate::null_provider::null_provider(e.clone()), Some(e)),
    }
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
