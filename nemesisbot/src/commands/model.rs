//! Model command - manage LLM models.

use crate::common;
use anyhow::Result;
use chrono::TimeZone;
use std::path::Path;

#[derive(clap::Subcommand)]
pub enum ModelAction {
    /// Add a new model configuration
    Add {
        /// Model name in vendor/model format (e.g., zhipu/glm-4.7).
        /// Optional when --provider is given: the default model of the preset
        /// family is used automatically.
        #[arg(long)]
        model: Option<String>,
        /// Built-in provider family (preset table, e.g. zhipu / groq /
        /// deepseek / ollama). Auto-fills api_base / protocol / default model;
        /// explicit --model/--base/--protocol flags take precedence.
        #[arg(long)]
        provider: Option<String>,
        /// API key for the model
        #[arg(long)]
        key: Option<String>,
        /// Custom base URL
        #[arg(long)]
        base: Option<String>,
        /// Proxy URL for the model
        #[arg(long)]
        proxy: Option<String>,
        /// Authentication method (e.g., "oauth", "token")
        #[arg(long)]
        auth: Option<String>,
        /// Explicit wire protocol (LLM protocol selector): anthropic | openai | responses.
        /// Omit = auto-infer from the provider/ prefix (legacy behavior).
        /// "claude" is accepted as an alias of "anthropic".
        #[arg(long)]
        protocol: Option<String>,
        /// Declared model role: conversation | utility | classifier.
        /// Omit = conversation. utility/classifier entries are chat-shaped but
        /// rejected from the default conversation slot (--default / WSAPI
        /// models.set_default / gateway assembly).
        #[arg(long)]
        role: Option<String>,
        /// Per-model streaming switch: yes | no（别名 true/false）。
        /// Omit = auto（codex lane 流式、anthropic/openai 兼容 lane 非流式）。
        #[arg(long)]
        stream: Option<String>,
        /// Per-model vision pin: yes | no（别名 true/false）。钉死图像输入
        /// 能力；Omit = 走解析链（探针 > 名字关键词 > 默认放行）。
        #[arg(long)]
        vision: Option<String>,
        /// 敏感级路由声明（#28）：public | internal | sensitive。声明该模型
        /// 允许处理的最高数据敏感级；Omit/empty/auto = 不声明（不设限）。
        /// 消费点：security.data_routing 开启时的入站路由闸。
        #[arg(long)]
        data_class: Option<String>,
        /// 数据驻留区域申报（#27，自由文本如 cn/eu/local）。residency 闸
        /// 开启时未申报 = 目的地未知 = 违规；Omit = 不申报。
        #[arg(long)]
        region: Option<String>,
        /// 供应商合规档案：备案号（国标批 4 透明记录键，evidence pack 导出）。
        #[arg(long)]
        vendor_filing: Option<String>,
        /// 供应商合规档案：协议声明（透明记录键）。
        #[arg(long)]
        vendor_agreement: Option<String>,
        /// 供应商合规档案：数据来源声明（透明记录键）。
        #[arg(long)]
        vendor_data_source: Option<String>,
        /// Set as default model
        #[arg(long, default_value_t = false)]
        default: bool,
    },
    /// List configured models
    List {
        /// Show verbose output with all details
        #[arg(short, long, default_value_t = false)]
        verbose: bool,
    },
    /// Remove a model configuration
    Remove {
        /// Model name to remove
        name: String,
        /// Skip confirmation prompt
        #[arg(short, long)]
        force: bool,
    },
    /// Show default model
    Default,
    /// Set the capability tier for a model (auto/mini/normal/big).
    /// mini/normal/big 采信；auto = 默认 big 档（2026-11-28 检测退役）。
    SetTier {
        /// Model name (alias or vendor/model)
        name: String,
        /// One of: auto, mini, normal, big
        tier: String,
    },
    /// Set the parameter size for a model (e.g. 30B, 70B, 120B).
    /// Display metadata only (2026-11-28 tier detection retired; downgrade via set-tier).
    SetSize {
        name: String,
        /// Size with optional B suffix, e.g. "30B", "9b", "120"
        size: String,
    },
    /// Set the real model name (for opaque aliases like "astron-code-latest").
    /// Display metadata only (2026-11-28 tier detection retired).
    SetRealName {
        name: String,
        /// Real model name, e.g. "Qwen3-30B-A3B"
        real_name: String,
    },
    /// per-model 流式开关（stream 键）：yes/no（别名 true/false）
    /// 强制流式/非流式请求形态；auto 或空串清除回 lane 默认（codex=流式，
    /// anthropic/openai 兼容=非流式）。构造期消费：默认模型需重新设默认
    /// 或重启生效。
    SetStream {
        name: String,
        /// One of: auto | yes | no（别名 true/false）
        stream: String,
    },
    /// per-model vision 钉死键（BUG-20261201-139 入口补齐）：yes/no（别名
    /// true/false）钉死图像输入能力；auto 或空串清除回解析链（探针 > 名字
    /// 关键词 > 默认放行）。每轮 config mtime 重读——下一轮即生效，无需重启。
    SetVision {
        name: String,
        /// One of: auto | yes | no（别名 true/false）
        vision: String,
    },
    /// 敏感级路由声明（BUG-20261210-015 入口补齐）：public | internal |
    /// sensitive。声明该模型允许处理的最高数据敏感级（security.data_routing
    /// 开启时入站路由闸比对请求敏感级）；auto 或空串清除回不设限。
    SetDataClass {
        name: String,
        /// One of: auto | public | internal | sensitive
        class: String,
    },
    /// 数据驻留区域申报（BUG-20261210-015 入口补齐，自由文本如 cn/eu/
    /// local）。residency 闸开启时未申报 = 目的地未知 = 违规；空串清除申报。
    SetRegion {
        name: String,
        /// 自由文本区域名（如 cn / eu / local），空串清除
        region: String,
    },
    /// per-model 绝对压缩点（compact_context_tokens）：设 N =
    /// 上下文到 N token 即压缩（不乘比例，解决「1M 模型但 200K 压一次」）；
    /// auto / 0 / 空串清除回默认链（窗口×75%）。超过真实窗口时运行期钳到
    /// 窗口（一次性 warn）。每轮压缩检查前重读配置——下一轮即生效。
    SetCompactContext {
        name: String,
        /// token 数，或 auto / 0 清除
        tokens: String,
    },
    /// (half): set the reasoning-effort tier for a model.
    /// "off" clears it (send nothing); the tier is translated into each
    /// provider's wire format (see EFFORT_TIERS).
    SetEffort {
        name: String,
        /// One of: off | minimal | low | medium | high | xhigh | max
        effort: String,
    },
    /// Run a capability probe — sends 8 short tasks (7 tool-use + 1 vision
    /// probe) to the model and writes the detected tier (and vision probe
    /// result) to config. Costs ~8 LLM calls. Explicit only.
    Probe { name: String },
    /// (sixth batch): fetch the models.dev catalog (context windows /
    /// max output tokens per model) and cache it at
    /// `<home>/workspace/data/models_catalog.json`. `model add` auto-fills
    /// from the cache.
    CatalogUpdate,
    /// 价目表管理（在线更新：LiteLLM 主源 + 自定义条目 + 离线导入）。
    /// 查表优先级：自定义 > 下载 > 内置（内置 36 模型表离线兜底）。
    Prices {
        #[command(subcommand)]
        action: PricesAction,
    },
}

#[derive(clap::Subcommand)]
pub enum PricesAction {
    /// 显示分层价目表概况（各层条数 + 下载元数据 + 自定义条目明细）。
    List,
    /// 在线拉取最新价目表并整体替换下载层（LiteLLM 主源，ETag 增量；
    /// 失败保留旧表 + 退码非 0）。
    Update {
        /// 镜像地址覆盖（缺省 = LiteLLM 官方 raw 地址）。
        #[arg(long)]
        url: Option<String>,
    },
    /// 从本地文件导入 LiteLLM 原始 JSON（离线环境兜底：外网机器下载后拷入）。
    Import {
        /// LiteLLM model_prices_and_context_window.json 文件路径。
        file: String,
    },
    /// 新增/更新自定义价目条目（最高查表优先级，按模型名幂等）。
    Add {
        /// 模型名（与 `model add` 一致，如 zhipu/glm-4.7；裸名亦可）。
        model: String,
        /// 输入价（USD / 百万 token）。
        #[arg(long)]
        input: f64,
        /// 输出价（USD / 百万 token）。
        #[arg(long)]
        output: f64,
        /// 缓存读价（USD / 百万 token）。
        #[arg(long, default_value_t = 0.0)]
        cache_read: f64,
        /// 缓存写价（USD / 百万 token）。
        #[arg(long, default_value_t = 0.0)]
        cache_creation: f64,
        /// 显示名（可选，缺省用模型名）。
        #[arg(long)]
        display: Option<String>,
        /// Prompt-length 阶梯价（可重复）：`<min_prompt_tokens>:<input>:<output>`
        /// （USD / 百万 token；input_tokens ≥ min 时该档生效，多条命中取
        /// 阈值最大档；缓存价继承基础价——需精细控制走 Dashboard 属性编辑器）。
        #[arg(long = "price-tier")]
        price_tiers: Vec<String>,
    },
    /// 删除自定义条目（只影响自定义层；下载/内置层不动）。
    Remove {
        /// 自定义条目模型名（`prices add` 时的 model）。
        model: String,
    },
}

/// 守卫①生效键（+）：新 entry 显式键优先，重复 add 回退
/// 旧条目——与 model_list 合并的 `or_insert`（旧键只填缺）语义一致。只看
/// 新 entry 会漏「旧条目是 images-openai/utility，重复 `--default` 仍把
/// 它指到主对话槽」的旁路（两守卫同款洞，合并生效值一并封死）。
fn effective_entry_key(
    entry: &serde_json::Value,
    existing: Option<&serde_json::Value>,
    key: &str,
) -> String {
    entry
        .get(key)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| {
            existing
                .and_then(|e| e.get(key))
                .and_then(|v| v.as_str())
                .map(str::to_string)
        })
        .unwrap_or_default()
}

pub async fn run(action: ModelAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);
    let cfg_path = common::config_path(&home);

    match action {
        ModelAction::Add {
            model,
            provider,
            key,
            base,
            proxy,
            auth,
            protocol,
            role,
            stream,
            vision,
            data_class,
            region,
            vendor_filing,
            vendor_agreement,
            vendor_data_source,
            default,
        } => {
            if !cfg_path.exists() {
                anyhow::bail!("Configuration not found. Run 'nemesisbot onboard default' first.");
            }

            // --provider 家族预设——查内置表自动补
            // api_base / protocol / 默认型号；显式 --model / --base /
            // --protocol 恒优先。未知家族 loud 报错并列出全部可用家族。
            let preset = match provider.as_deref() {
                Some(name) => {
                    Some(nemesis_config::find_provider_preset(name).ok_or_else(|| {
                        anyhow::anyhow!(
                            "Unknown provider family '{}'. Available families:\n  {}",
                            name,
                            nemesis_config::provider_preset_ids().join(", ")
                        )
                    })?)
                }
                None => None,
            };
            let model = match (&model, preset) {
                (Some(m), _) => m.clone(),
                (None, Some(p)) => {
                    if p.default_model.is_empty() {
                        anyhow::bail!(
                            "Provider family '{}' has no built-in default model. \
                             Pass --model explicitly (vendor/model format).",
                            p.id
                        );
                    }
                    let auto = format!("{}/{}", p.id, p.default_model);
                    println!(
                        "  Provider preset '{}': model auto-filled as {}",
                        p.id, auto
                    );
                    auto
                }
                (None, None) => anyhow::bail!(
                    "Either --model or --provider is required.\n\
                     Example: nemesisbot model add --model zhipu/glm-4.7 --key KEY\n\
                     Or:      nemesisbot model add --provider zhipu --key KEY\n\
                     Families: {}",
                    nemesis_config::provider_preset_ids().join(", ")
                ),
            };

            let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
            let mut cfg: serde_json::Value = serde_json::from_str(&data)?;

            // Validate model identifier format: must be vendor/model，段级拒
            // `.`/`..`/`\`/控制字符（旧 `contains('/')` 闸
            // 放行 `../../etc/passwd`——vendor 段 `..` 是穿越形态）。单一真相
            // 源 helper 与 WSAPI models.add 同源。
            nemesis_utils::sanitize::validate_model_identifier(&model)
                .map_err(anyhow::Error::msg)?;

            // Parse vendor and model name
            let parts: Vec<&str> = model.splitn(2, '/').collect();
            let model_name_alias = match parts.len() {
                2 => parts[1].to_string(),
                _ => model.clone(),
            };

            // F-I（四轮盲审）：add 前先查重——重复 add 是「更新」语义，
            // 走下方 or_insert_with 合并；若这里无条件写 model_tier="auto"，
            // 新条目已带该键 → 合并填不进旧值 → 用户 set-tier / probe 写入的
            // tier 被静默重置为 auto（auto→big 默认，小模型会被发全量工具）。
            let already_exists = cfg
                .get("model_list")
                .and_then(|v| v.as_array())
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|m| m.get("model").and_then(|v| v.as_str()) == Some(model.as_str()))
                });

            // Build model entry
            let mut entry = serde_json::json!({
                "model_name": model_name_alias,
                "model": model.clone(),
            });
            if let Some(k) = &key {
                entry["api_key"] = serde_json::Value::String(k.clone());
            }
            if let Some(b) = &base {
                // BUG-20261210-017：--base 写入闸（update_field api_base 臂
                // 同源）——非 http(s):// 端点写入期 loud 拒绝，不再拖到首轮
                // LLM 调用晚失败；空串 = 未设语义不落键（显式 flag 不触发
                // 家族预设回退）。
                let b = b.trim();
                nemesis_config::proxy_file::validate_model_api_base_write(b)
                    .map_err(anyhow::Error::msg)?;
                if !b.is_empty() {
                    entry["api_base"] = serde_json::Value::String(b.to_string());
                }
            } else if let Some(p) = preset {
                // 未给 --base：家族预设端点自动补上（显式 flag 恒优先）。
                entry["api_base"] = serde_json::Value::String(p.api_base.to_string());
            }
            if let Some(p) = &proxy {
                // BUG-20261210-017：--proxy 写入闸（update_field proxy 臂同
                // 源）——socks:// 等不支持 scheme 写入期 loud 拒绝，不等
                // provider 构造期 warn 回落直连制造「以为走了代理」假象。
                let p = p.trim();
                nemesis_config::proxy_file::validate_model_proxy_write(p)
                    .map_err(anyhow::Error::msg)?;
                if !p.is_empty() {
                    entry["proxy"] = serde_json::Value::String(p.to_string());
                }
            }
            if let Some(a) = &auth {
                entry["auth_method"] = serde_json::Value::String(a.clone());
            }
            // LLM 协议选择器：显式协议写盘；校验/归一走单一
            // 真相源（claude→anthropic），未知值 loud 报错退出。
            if let Some(p) = &protocol {
                let normalized = nemesis_types::capability::normalize_model_protocol(p)
                    .map_err(anyhow::Error::msg)?;
                entry["protocol"] = serde_json::Value::String(normalized);
            } else if let Some(p) = preset {
                // 表内协议均为归一值（完整性测试钉住），直接写盘即可。
                entry["protocol"] = serde_json::Value::String(p.protocol.to_string());
            }
            // per-model 流式开关（stream 键）：归一走单一真相源
            // normalize_stream_value（与配置解析同源），非法值 loud 报错
            // （CLI 显式 flag 不做静默忽略——与配置层「未知值落 auto」的分
            // 工是刻意的：flag 是用户当次意志，错了就该说）。
            if let Some(s) = &stream {
                let normalized = nemesis_config::normalize_stream_value(&serde_json::json!(s))
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "Invalid --stream value '{}'. Use yes | no (aliases: true | false).",
                            s
                        )
                    })?;
                entry["stream"] = serde_json::Value::String(normalized);
            }
            // vision 钉死键（BUG-20261201-139 入口补齐）：归一走单一真相源
            // normalize_vision_pin_write（与 web update_field / CLI set-vision /
            // 读取侧 parse_vision_pin 同源），非法值 loud 报错；不传 flag 不写键
            // = 走解析链（探针 > 名字 > 默认放行）。每轮 config 重读，下一轮生效。
            if let Some(v) = &vision {
                let pin =
                    nemesis_types::capability::normalize_vision_pin_write(&serde_json::json!(v))
                        .map_err(|e| anyhow::anyhow!("Invalid --vision value '{}'. {}", v, e))?;
                if let Some(p) = pin {
                    entry["vision"] = serde_json::Value::String(p);
                }
                // Ok(None)（auto/空串显式传入）与缺省同形：不写键走解析链。
            }
            // 敏感级路由声明（BUG-20261210-015 入口补齐）：归一走单一真相源
            // normalize_data_class_write（与 CLI set-data-class / web
            // update_field / 读取侧 parse_data_class_field 同源值集）。消费面
            // （chat_guard_scan 路由闸）随合规增强包编译裁剪——vendor 三键
            // 同款闸：compliance 关时显式 flag loud 拒绝（机制随包裁剪，flag
            // 是当次意志，不接受静默忽略——静默收键 = 以为设了闸其实放行）；
            // 空串/auto 归一为清除与缺省同形不写键，两态构建均无害放行。
            #[cfg(not(feature = "compliance"))]
            {
                if data_class.is_some() || region.is_some() {
                    anyhow::bail!(
                        "--data-class/--region require a compliance-feature build (security-compliance)"
                    );
                }
            }
            #[cfg(feature = "compliance")]
            {
                if let Some(dc) = &data_class {
                    let normalized = nemesis_types::capability::normalize_data_class_write(
                        &serde_json::json!(dc),
                    )
                    .map_err(|e| anyhow::anyhow!("Invalid --data-class value '{}'. {}", dc, e))?;
                    if let Some(c) = normalized {
                        entry["data_class"] = serde_json::Value::String(c);
                    }
                }
                // 数据驻留区域申报（BUG-20261210-015 入口补齐）：自由文本
                // trim 落盘；空串不写键 = 不申报（residency 闸开启时按违规
                // 处置）。
                if let Some(rg) = &region {
                    let normalized = nemesis_types::capability::normalize_region_write(
                        &serde_json::json!(rg),
                    )
                    .map_err(|e| anyhow::anyhow!("Invalid --region value '{}'. {}", rg, e))?;
                    if let Some(r) = normalized {
                        entry["region"] = serde_json::Value::String(r);
                    }
                }
            }
            // 供应商合规档案三键（国标批 4）：CLI 记录入口。compliance 开：
            // 非空 trim 落盘（raw extra flatten 通道，typed round-trip 不丢
            // ——vision/stream 同族）；空串/缺省 = 不写键（键缺席 = 未备案
            // 语义，evidence 投影按覆盖度如实报告）。compliance 关：显式
            // flag loud 拒绝（机制随包裁剪——flag 是当次意志，不接受静默
            // 忽略）。纯记录键——无运行期消费。
            #[cfg(not(feature = "compliance"))]
            {
                if vendor_filing.is_some()
                    || vendor_agreement.is_some()
                    || vendor_data_source.is_some()
                {
                    anyhow::bail!(
                        "--vendor-filing/--vendor-agreement/--vendor-data-source require a compliance-feature build (security-compliance)"
                    );
                }
            }
            #[cfg(feature = "compliance")]
            {
                for (key, val) in [
                    ("vendor_filing", &vendor_filing),
                    ("vendor_agreement", &vendor_agreement),
                    ("vendor_data_source", &vendor_data_source),
                ] {
                    if let Some(v) = val {
                        let v = v.trim();
                        if !v.is_empty() {
                            entry[key] = serde_json::Value::String(v.to_string());
                        }
                    }
                }
            }
            // 集群专业职能框架：图像协议条目唯一消费点 = generate_image 工具
            // （经 tools.image_gen / 唯一 images-openai 条目解析），不能坐上
            // agent 默认对话模型槽。--default 显式请求 = loud 拒绝（守卫①）；
            // 仅一条模型时的自动默认（守卫①b）也跳过图像条目，诚实打印说明。
            // 守卫判定用**合并生效值**——重复 add 不带
            // --protocol/--role 时新 entry 缺键、旧条目经下方 merge 回填，
            // 只看新 entry 会漏掉「旧条目是 images-openai/utility 仍被
            // --default 指到主对话槽」的旁路（两守卫同款洞，一并修）。
            let existing_entry = cfg
                .get("model_list")
                .and_then(|v| v.as_array())
                .and_then(|arr| {
                    arr.iter()
                        .find(|m| m.get("model").and_then(|v| v.as_str()) == Some(model.as_str()))
                })
                .cloned();
            // 守卫①c（merge 面，2026-11-15）：重复 add 不带 --default 也会
            // merge 覆写旧条目——若旧条目正是当前默认，新协议/role 使其
            // 原地变成守卫①禁止的形态（图像协议 / utility·classifier），
            // agents.defaults.llm 仍指向它 → 重启装配守卫④ NullProvider
            // 降级（ensure_conversation_role 文档断言「手改 config 是唯一
            // 路径」被这条产品路径打破）。显式 --default 与原地转换两个面
            // 共用同一组资格检查。默认引用判定：agents.defaults.llm 存
            // alias（add 写）或 model_name（set_default/rename 同步写），
            // 命中旧条目任一键即视为当前默认。
            // BUG-20261206-085：默认引用经 resolver 取生效值（env 钉住 > 文件键）。
            let current_default_llm = nemesis_config::resolve_default_llm_ref(Some(&cfg));
            let replaces_current_default = existing_entry
                .as_ref()
                .map(|old| {
                    if current_default_llm.is_empty() {
                        return false;
                    }
                    let name = old.get("model_name").and_then(|v| v.as_str()).unwrap_or("");
                    let old_model = old.get("model").and_then(|v| v.as_str()).unwrap_or("");
                    let alias = old_model.split('/').next_back().unwrap_or(old_model);
                    current_default_llm == name
                        || current_default_llm == old_model
                        || current_default_llm == alias
                })
                .unwrap_or(false);
            // 生效键 = 新 entry 显式键优先，重复 add 时回退旧条目（与下方
            // merge 的 or_insert 语义一致）。
            let entry_protocol = effective_entry_key(&entry, existing_entry.as_ref(), "protocol");
            let is_image_entry = nemesis_types::capability::is_image_protocol(&entry_protocol);
            if (default || replaces_current_default) && is_image_entry {
                anyhow::bail!(
                    "protocol 'images-openai' 是图像生成协议，不能坐上默认对话模型槽\
                     （仅供 generate_image 工具消费）；{}",
                    if default {
                        "请去掉 --default 重新添加"
                    } else {
                        "该条目是当前默认模型，请先把默认切到其他条目再改协议"
                    }
                );
            }
            // 声明式模型角色：显式 --role 写盘；校验/归一走
            // 统一定义，未知值 loud 报错退出。utility/classifier 是对话形态
            // 条目（probe 照常），但不是默认对话模型槽的合法形态——守卫①
            // 同款 loud 拒绝（agents.small_model 才是这类条目的消费点）。
            if let Some(r) = &role {
                let normalized = nemesis_types::capability::normalize_model_role(r)
                    .map_err(anyhow::Error::msg)?;
                entry["role"] = serde_json::Value::String(normalized);
            }
            let entry_role = effective_entry_key(&entry, existing_entry.as_ref(), "role");
            if (default || replaces_current_default)
                && !nemesis_types::capability::is_conversation_role(&entry_role)
            {
                anyhow::bail!(
                    "role '{}' 不是默认对话模型槽的合法形态（只有 conversation 可以）；{}\
                     （杂务消费走 agents.small_model 指向该条目）",
                    entry_role,
                    if default {
                        "请去掉 --default 重新添加"
                    } else {
                        "该条目是当前默认模型，请先把默认切到其他条目再改 role"
                    }
                );
            }

            // a (small-model-tool-robustness): tag with the default tier.
            // 2026-11-28 检测退役：auto 在运行时统一直落 big（名字/
            // real_name/model_size_b 不再参与解析）；小模型显式降档走
            // `model set-tier`。
            // F-I：只对**新增**条目写 auto——重复 add 由下方合并保留旧 tier。
            if !already_exists {
                entry["model_tier"] = serde_json::Value::String("auto".to_string());
            }

            // (sixth batch): auto-fill context_window / max_output_tokens
            // from the models.dev catalog cache when the model is a catalog
            // hit and the user didn't set them otherwise (there is no CLI
            // flag for these today — catalog is the only writer besides a
            // manual config edit). Falls back silently when no/empty cache:
            // `model catalog update` populates it.
            {
                let cfg_dir = cfg_path
                    .parent()
                    .map(|p| p.to_path_buf())
                    .unwrap_or_default();
                if let Ok(Some(cat)) = catalog::load_cache(&cfg_dir)
                    && let Some(hit) = catalog::lookup(&cat, &model)
                {
                    entry["context_window"] = serde_json::Value::Number(hit.context_window.into());
                    if let Some(mot) = hit.max_output_tokens {
                        entry["max_output_tokens"] = serde_json::Value::Number(mot.into());
                    }
                    println!(
                        "  Catalog hit (models.dev): context_window={}, max_output_tokens={}",
                        hit.context_window,
                        hit.max_output_tokens
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| "(not declared)".to_string())
                    );
                }
            }

            // Add to model list
            // BUG-20261228-091：顶层 null 升格（044 口径）；标量 loud 拒
            // （此前静默跳过整个 mutate 块并照常打印 Model added=假成功）。
            // BUG-20261228-095：单次原子写——此前 model_list 与 agents.defaults
            // 两次独立落盘（+auto-default 第三次），形状拒/失败留半写状态。
            if cfg.is_null() {
                cfg = serde_json::json!({});
            }
            {
                let obj = cfg.as_object_mut().ok_or_else(|| {
                    anyhow::anyhow!("config.json 顶层不是 JSON 对象（写拒绝，文件未动）")
                })?;
                match obj.get_mut("model_list") {
                    Some(models) if models.is_array() => {
                        let arr = models.as_array_mut().expect("is_array checked above");
                        // Check for duplicate and warn
                        let existing = arr
                            .iter()
                            .find(|m| m.get("model").and_then(|v| v.as_str()) == Some(&model));
                        if let Some(existing) = existing {
                            let existing_name = existing
                                .get("model_name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("?");
                            println!(
                                "  Warning: Model '{}' already exists (alias: {}), updating...",
                                model, existing_name
                            );
                        }
                        // Remove existing entry with same model name
                        // （二次回归 model-1：替换时保留旧条目的未类型化
                        // 键——model_tier / vision / vision_probe / max_output_tokens
                        // 等是 probe / set-tier / catalog 写进来的资产，重复 add
                        // 不该静默清掉；新条目显式设置的键以新值为准。
                        // F-I：model_tier 现在只对新增条目写入
                        // （见上方 already_exists 门），重复 add 走这里回填旧值。）
                        if let Some(old) = existing
                            && let (Some(new_obj), Some(old_obj)) =
                                (entry.as_object_mut(), old.as_object())
                        {
                            for (k, v) in old_obj {
                                new_obj.entry(k.clone()).or_insert_with(|| v.clone());
                            }
                            // BUG-20261221-042：model_name 是本命令唯一显式覆盖
                            // 的旧键（新 entry 恒写尾段别名），or_insert 回填不到
                            // → 重加丢旧别名，指向它的引用全部悬空；CLI 无
                            // rename 入口，旧别名回填保引用不断。
                            if let Some(old_alias) = old_obj.get("model_name") {
                                new_obj.insert("model_name".to_string(), old_alias.clone());
                            }
                        }
                        arr.retain(|m| m.get("model").and_then(|v| v.as_str()) != Some(&model));
                        arr.push(entry);
                    }
                    Some(models) => {
                        // BUG-20261228-095：model_list 段 null 升格；其余非数组
                        // 形态 loud 拒（此前静默丢弃整个条目并照常报成功）。
                        if models.is_null() {
                            *models = serde_json::json!([entry]);
                        } else {
                            anyhow::bail!(
                                "config.json 的 model_list 段不是数组（写拒绝，文件未动）"
                            );
                        }
                    }
                    None => {
                        obj.insert("model_list".to_string(), serde_json::json!([entry]));
                    }
                }

                // Set as default if requested（与模型条目同一次落盘）。
                // Set agents.defaults.llm so get_effective_llm picks it up.
                // Only set the alias (part after '/') as the default model,
                // matching Go's behavior. Go does NOT set a top-level default_model field.
                let alias = model.split('/').next_back().unwrap_or(&model).to_string();
                if default {
                    set_raw_default_llm(obj, &alias)?;
                }
            }

            // Auto-default 判定（在已变更的 cfg 上、落盘前算，决策与写入
            // 同一次落盘）：if this is the only model and no default is set,
            // automatically make it the default (matches user expectation).
            let mut auto_default: Option<String> = None;
            let mut auto_default_note: Option<String> = None;
            if !default {
                let model_count = cfg
                    .get("model_list")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                let current_default = nemesis_config::resolve_default_llm_ref(Some(&cfg));
                if model_count == 1 && current_default.is_empty() {
                    if is_image_entry {
                        // 守卫①b：图像协议条目不自动坐默认对话模型槽（唯一消费点
                        // = generate_image 工具），诚实打印而非悄悄写 agents.defaults.llm。
                        auto_default_note = Some(
                            "  Note: 'images-openai' 协议条目不自动设为默认对话模型（仅供 generate_image 工具消费）"
                                .to_string(),
                        );
                    } else if !nemesis_types::capability::is_conversation_role(&entry_role) {
                        // 守卫①b：utility/classifier 条目同样不自动坐槽。
                        auto_default_note = Some(format!(
                            "  Note: role '{}' 条目不自动设为默认对话模型（杂务消费走 agents.small_model）",
                            entry_role
                        ));
                    } else {
                        auto_default =
                            Some(model.split('/').next_back().unwrap_or(&model).to_string());
                    }
                }
            }
            if let Some(alias) = &auto_default {
                let obj = cfg.as_object_mut().ok_or_else(|| {
                    anyhow::anyhow!("config.json 顶层不是 JSON 对象（写拒绝，文件未动）")
                })?;
                set_raw_default_llm(obj, alias)?;
            }

            // 统一原子写入（模型条目 + 默认槽一次落盘）。
            write_config_atomic(&cfg_path, &cfg)?;

            println!("Model added: {}", model);
            // 档位提示（2026-11-28 检测退役）：auto/缺席统一直落 big，
            // 不再按名字猜测——小模型显式降档。
            println!(
                "  → 能力档位：big（默认档，全量工具）。小模型请显式降档：nemesisbot model set-tier {} mini|normal",
                model_name_alias
            );
            if default {
                println!("Set as default model.");
                // BUG-20261228-085：主模型无热换机制（每轮 config 重读族不含
                // default），运行中 gateway 需重启或重新设默认才应用——消费
                // 时机提示对齐 `agent set`（agent.rs）与 `model set-stream` 同款。
                println!("Restart agent/gateway to apply changes.");
            } else if let Some(note) = auto_default_note {
                println!("{note}");
            } else if let Some(alias) = auto_default {
                println!(
                    "Auto-set as default model (only model configured): {}",
                    alias
                );
                // BUG-20261228-085：同 `--default` 显式臂——运行中
                // gateway 不热换主模型，补消费时机提示。
                println!("Restart agent/gateway to apply changes.");
            }

            // 保存时轻校验（WSAPI models.add 同源，probe_model_entry
            // SaveCheck 深度：HTTP lane 5s ping / CLI 型 lane 诚实 skip）。
            // 校验失败不拒存——条目已落盘，结果一行三态如实打印。
            {
                let probe_home = cfg_path
                    .parent()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                match nemesis_web::handlers::models::probe_model_entry(
                    &probe_home,
                    &model_name_alias,
                    nemesis_web::handlers::models::ProbeDepth::SaveCheck,
                )
                .await
                {
                    Ok(v) => {
                        let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("other");
                        let lane = v.get("lane").and_then(|s| s.as_str()).unwrap_or("?");
                        match status {
                            "ok" => {
                                let latency =
                                    v.get("latency_ms").and_then(|s| s.as_u64()).unwrap_or(0);
                                println!("  验证：连通（{lane}，{latency}ms）");
                            }
                            "skipped" => {
                                let detail = v.get("detail").and_then(|s| s.as_str()).unwrap_or("");
                                println!("  验证：跳过（{detail}）");
                            }
                            "unsupported" => {
                                println!("  验证：图像生成条目，不做对话验证");
                            }
                            other => {
                                let kind =
                                    v.get("kind").and_then(|s| s.as_str()).unwrap_or("other");
                                let detail = v.get("detail").and_then(|s| s.as_str()).unwrap_or("");
                                println!("  验证：失败（{other}/{kind}，{lane}）——{detail}");
                                println!(
                                    "    条目已保存；请检查 key / 端点配置\
                                    （Dashboard 模型管理页可一键复测）"
                                );
                            }
                        }
                    }
                    Err(e) => println!("  验证：未执行（{e}）"),
                }
                // effort 探针（probe 二期）：保存面自动触发（WSAPI add
                // 同源闸 agents.probe_effort_on_save，默认开）。7 请求 +
                // 对照判别，结果一行两态打印（ok=接受/拒绝档位清单；
                // skip/fail=诚实原因）。
                if nemesis_web::handlers::models::probe_effort_on_save_enabled(&probe_home) {
                    match nemesis_web::handlers::models::probe_effort_entry(
                        &probe_home,
                        &model_name_alias,
                    )
                    .await
                    {
                        Ok(v) => {
                            let status = v.get("status").and_then(|s| s.as_str()).unwrap_or("?");
                            if status == "ok" {
                                let ctrl = v
                                    .pointer("/probe/control")
                                    .and_then(|s| s.as_str())
                                    .unwrap_or("?");
                                let acc: Vec<&str> = v
                                    .pointer("/probe/accepted")
                                    .and_then(|s| s.as_array())
                                    .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
                                    .unwrap_or_default();
                                let rejected = v
                                    .pointer("/probe/rejected")
                                    .and_then(|s| s.as_object())
                                    .map(|m| m.len())
                                    .unwrap_or(0);
                                // C · 探测后自动修正：receipt 带 auto_fix =
                                // 配置档位已被自动改写（零手动），显式打印。
                                let fixed = v
                                    .pointer("/auto_fix/from")
                                    .and_then(|s| s.as_str())
                                    .zip(v.pointer("/auto_fix/to").and_then(|s| s.as_str()))
                                    .map(|(f, t)| format!("；已自动修正 {f}→{t}"))
                                    .unwrap_or_default();
                                println!(
                                    "  强度探针：接受 {acc:?}，拒绝 {rejected} 档（对照={ctrl}）{fixed}\
                                    ——Dashboard 模型页强度下拉即见 ✓/✗ 标记"
                                );
                            } else {
                                let detail = v.get("detail").and_then(|s| s.as_str()).unwrap_or("");
                                println!("  强度探针：{status}（{detail}）");
                            }
                        }
                        Err(e) => println!("  强度探针：未执行（{e}）"),
                    }
                }
            }
        }
        ModelAction::List { verbose } => {
            println!("Configured Models");
            println!("==================");
            if !cfg_path.exists() {
                println!("  No configuration found. Run 'nemesisbot onboard default' first.");
                return Ok(());
            }
            let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
            let cfg: serde_json::Value = serde_json::from_str(&data)?;

            // 默认模型唯一依据 agents.defaults.llm（get_effective_llm 同源）。
            // 旧版这里回退读顶层 default_model 键——该键
            // 装配层从不消费（写侧 CLI/dashboard/migrate/模板零来源），手写
            // 会被显示误导（Default: X 而实际跑 fallback 模型）。显示不谎报。
            // BUG-20261206-085：默认引用经 resolver 取生效值（env 钉住 > 文件键）。
            let default_model = nemesis_config::resolve_default_llm_ref(Some(&cfg));
            let default_model = if default_model.is_empty() {
                "(none)"
            } else {
                default_model.as_str()
            };

            println!("  Default: {}", default_model);
            println!();
            // (devtool-upgrade)：生效 context_window + 来源标记
            // （config 显式 > 价目表 catalog > fallback-128k）。价目表打开
            // 失败 → None，catalog 级静默跳过（fallback 链兜底）。
            let pricing =
                nemesis_data::PricingStore::open(&nemesis_path::workspace_data_dir(&home)).ok();

            if let Some(models) = cfg.get("model_list").and_then(|v| v.as_array()) {
                if models.is_empty() {
                    println!("  No models configured.");
                    println!(
                        "  Add one with: nemesisbot model add --model <vendor/model> --key <key>"
                    );
                } else {
                    for m in models {
                        let model = m.get("model").and_then(|v| v.as_str()).unwrap_or("?");
                        let model_name = m.get("model_name").and_then(|v| v.as_str()).unwrap_or("");
                        let has_key = m
                            .get("api_key")
                            .and_then(|v| v.as_str())
                            .map(|k| !k.is_empty())
                            .unwrap_or(false);
                        let base = m.get("api_base").and_then(|v| v.as_str());
                        let proxy = m.get("proxy").and_then(|v| v.as_str());
                        let auth_method = m.get("auth_method").and_then(|v| v.as_str());
                        // Match by model_name (alias) or full model identifier
                        let is_default = model == default_model || model_name == default_model;

                        // effective context window + source for THIS alias.
                        let alias_for_window = if model_name.is_empty() {
                            model
                        } else {
                            model_name
                        };
                        let (window, source) = nemesis_agent::r#loop::resolve_context_window_tiered(
                            Some(&cfg),
                            alias_for_window,
                            pricing.as_ref(),
                        );
                        let window_display = window.map(|w| w.to_string()).unwrap_or_else(|| {
                            nemesis_agent::r#loop::FALLBACK_CONTEXT_WINDOW.to_string()
                        });

                        println!("  {} {}", if is_default { "*" } else { " " }, model);
                        println!("    Context window: {} ({})", window_display, source);
                        println!(
                            "    API key: {}",
                            if has_key { "configured" } else { "not set" }
                        );
                        if let Some(b) = base {
                            println!("    Base URL: {}", b);
                        }
                        if verbose {
                            // 有效压缩点 + 来源（compact_context_tokens；
                            // 未设 = 窗口×75% 默认链，被钳时 clamped_from 带原值）。
                            let trig = nemesis_agent::r#loop::resolve_compact_trigger(
                                Some(&cfg),
                                alias_for_window,
                                pricing.as_ref(),
                                (
                                    nemesis_agent::r#loop::FALLBACK_CONTEXT_WINDOW,
                                    "fallback-128k",
                                ),
                            );
                            match trig.clamped_from {
                                Some(orig) => println!(
                                    "    Compact trigger: {} tokens (user-set {} clamped to window {}, source: {})",
                                    trig.trigger, orig, trig.window, trig.source
                                ),
                                None => println!(
                                    "    Compact trigger: {} tokens (window {}, source: {})",
                                    trig.trigger, trig.window, trig.source
                                ),
                            }
                            // Show masked key as dots
                            if let Some(k) = m.get("api_key").and_then(|v| v.as_str()) {
                                if !k.is_empty() {
                                    println!("    API Key: {}", "\u{2022}".repeat(8));
                                } else {
                                    println!("    API Key: (not set)");
                                }
                            }
                            if let Some(b) = base {
                                println!("    API Base: {}", b);
                            }
                            if let Some(p) = proxy
                                && !p.is_empty()
                            {
                                println!("    Proxy: {}", p);
                            }
                            if let Some(a) = auth_method
                                && !a.is_empty()
                            {
                                println!("    Auth Method: {}", a);
                            }
                        }
                    }
                }
            } else {
                println!("  No models configured.");
            }
        }
        ModelAction::Remove { name, force } => {
            if !cfg_path.exists() {
                anyhow::bail!("Configuration not found.");
            }
            let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
            let mut cfg: serde_json::Value = serde_json::from_str(&data)?;

            // Check if this model is the current default via agents.defaults.llm
            // BUG-20261206-085：默认引用经 resolver 取生效值（env 钉住 > 文件键）。
            let default_model = nemesis_config::resolve_default_llm_ref(Some(&cfg));

            // 顶层 default_model 兼容读取已删——装配层
            // （get_effective_llm）不读该键，防误删判定与装配同源，不再让
            // 手写死键莫名拒绝删除。

            let model_list = cfg
                .get("model_list")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            let is_default = name == default_model
                || model_list.iter().any(|m| {
                    let full_model = m.get("model").and_then(|v| v.as_str()).unwrap_or("");
                    let alias = m.get("model_name").and_then(|v| v.as_str()).unwrap_or("");
                    entry_ref_matches(full_model, alias, &name)
                        && (full_model == default_model || alias == default_model)
                });

            if is_default {
                // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功（自动化契约：靠退出码判断成败）。
                anyhow::bail!(
                    "Cannot remove model '{}' - it is the current default. {}",
                    name,
                    // BUG-20261206-085：env 钉住的默认引用不随文件键切换——改指环境变量。
                    if nemesis_config::env_default_llm_ref().is_some() {
                        "The default is pinned by env NEMESISBOT_AGENTS_DEFAULTS_LLM: update that environment variable instead"
                    } else {
                        "Change the default first: nemesisbot agent set llm <other-model>"
                    }
                );
            }

            // Confirmation prompt
            if !force {
                use std::io::{self, Write};
                print!("Remove model '{}'? (y/N): ", name);
                io::stdout().flush().ok();
                let mut response = String::new();
                io::stdin().read_line(&mut response).ok();
                if response.trim().to_lowercase() != "y" {
                    println!("Aborted.");
                    return Ok(());
                }
            }

            let mut found = false;
            if let Some(obj) = cfg.as_object_mut()
                && let Some(models) = obj.get_mut("model_list")
                && let Some(arr) = models.as_array_mut()
            {
                arr.retain(|m| {
                    let model = m.get("model").and_then(|v| v.as_str()).unwrap_or("");
                    let alias = m.get("model_name").and_then(|v| v.as_str()).unwrap_or("");
                    if entry_ref_matches(model, alias, &name) {
                        found = true;
                        false
                    } else {
                        true
                    }
                });
            }

            if found {
                // 统一原子写入。
                write_config_atomic(&cfg_path, &cfg)?;
                println!("Model removed: {}", name);
            } else {
                anyhow::bail!("Model not found: {}", name);
            }
        }
        ModelAction::Default => {
            if !cfg_path.exists() {
                println!("No configuration found.");
                return Ok(());
            }
            let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
            let cfg: serde_json::Value = serde_json::from_str(&data)?;
            // 默认模型唯一依据 agents.defaults.llm（与
            // 装配 get_effective_llm 同源）；顶层 default_model 兼容回退已删
            // （装配层不读，显示不谎报）。
            // BUG-20261206-085：默认引用经 resolver 取生效值（env 钉住 > 文件键）。
            let default_model = nemesis_config::resolve_default_llm_ref(Some(&cfg));
            if default_model.is_empty() {
                println!("No default model configured.");
            } else {
                println!("Default model: {}", default_model);
            }
        }
        ModelAction::SetTier { name, tier } => {
            if name.trim().is_empty() {
                anyhow::bail!("模型名不能为空");
            }
            if !cfg_path.exists() {
                anyhow::bail!("Configuration not found. Run 'nemesisbot onboard default' first.");
            }
            let parsed: nemesis_types::capability::ModelTier =
                serde_json::from_value(serde_json::Value::String(tier.clone())).map_err(|_| {
                    anyhow::anyhow!(
                        "Invalid tier '{}'. Use one of: auto | mini | normal | big",
                        tier
                    )
                })?;
            let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
            let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
            let updated = update_model_entry(&mut cfg, &name, |e| {
                e["model_tier"] = serde_json::Value::String(parsed.to_string());
            });
            if updated {
                // 统一原子写入。
                write_config_atomic(&cfg_path, &cfg)?;
                println!("✓ {} → model_tier={}", name, parsed);
                // tier 热生效：AgentLoop 每轮 LLM 前 check_config_reload()（mtime
                // 检测）自动重解析，切档无需重启（旧文案"需重启"是错的，二次回归
                // model-2 修正；与 set-effort 文案同语义）。
                println!("  (生效于下次 LLM 调用前的 config 重读)");
                // tier 决定「档位工具集」，`agents.hidden_tools` 决定「彻底
                // 隐藏」——两者叠加。若切档后仍看不到某工具，检查是否被隐藏。
                println!(
                    "  提示：工具供给 = tier 档位 ∩ 未隐藏（agents.hidden_tools 可通配隐藏，如 \"mcp_*\"）；详见 TOOLS.md"
                );
            } else {
                anyhow::bail!("Model not found: {}", name);
            }
        }
        ModelAction::SetEffort { name, effort } => {
            if !cfg_path.exists() {
                anyhow::bail!("Configuration not found. Run 'nemesisbot onboard default' first.");
            }
            let e = effort.trim().to_lowercase(); // trim 落盘 canonical（BUG-20261113-151，与读侧容忍语义对齐）
            if !nemesis_types::capability::valid_effort(&e) {
                anyhow::bail!(
                    "Invalid effort '{}'. Use one of: {}",
                    effort,
                    nemesis_types::capability::EFFORT_TIERS.join(" | ")
                );
            }
            let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
            let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
            // "off" clears the field (absent = send nothing); a tier writes it.
            let value = if e == "off" {
                serde_json::Value::String(String::new())
            } else {
                serde_json::Value::String(e.clone())
            };
            let updated = update_model_entry(&mut cfg, &name, |en| {
                en["reasoning_effort"] = value.clone();
            });
            if updated {
                // 统一原子写入。
                write_config_atomic(&cfg_path, &cfg)?;
                if e == "off" {
                    println!("✓ {} → reasoning_effort cleared", name);
                } else {
                    println!("✓ {} → reasoning_effort={}", name, e);
                }
                println!("  (生效于下次 LLM 调用前的 config 重读)");
            } else {
                anyhow::bail!("Model not found: {}", name);
            }
        }
        ModelAction::SetSize { name, size } => {
            if name.trim().is_empty() {
                anyhow::bail!("模型名不能为空");
            }
            if !cfg_path.exists() {
                anyhow::bail!("Configuration not found.");
            }
            // Accept "30B", "30b", or "30" — normalize to whole billions.
            let size_b = nemesis_types::capability::parse_size_marker(&size)
                .or_else(|| size.trim().parse::<u32>().ok())
                .ok_or_else(|| {
                    anyhow::anyhow!("Invalid size '{}'. Examples: 30B, 9b, 70, 120B", size)
                })?;
            // BUG-20261114-055：0 非法（与 Dashboard 同字段写入面
            // models.rs attribute 编辑器 "must be > 0" 同规则）。清除档位
            // 语义走显式 `model set-tier`，不借 0。
            if size_b == 0 {
                anyhow::bail!("Invalid size '0': model_size_b must be > 0.");
            }
            let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
            let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
            let updated = update_model_entry(&mut cfg, &name, |e| {
                e["model_size_b"] = serde_json::Value::Number(size_b.into());
            });
            if updated {
                // 统一原子写入。
                write_config_atomic(&cfg_path, &cfg)?;
                println!(
                    "✓ {} → model_size_b={}（展示元数据；2026-11-28 检测退役后档位解析不再使用参数量，降档用 model set-tier）",
                    name, size_b
                );
            } else {
                anyhow::bail!("Model not found: {}", name);
            }
        }
        ModelAction::SetRealName { name, real_name } => {
            if name.trim().is_empty() {
                anyhow::bail!("模型名不能为空");
            }
            if !cfg_path.exists() {
                anyhow::bail!("Configuration not found.");
            }
            let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
            let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
            let updated = update_model_entry(&mut cfg, &name, |e| {
                e["real_name"] = serde_json::Value::String(real_name.clone());
            });
            if updated {
                // 统一原子写入。
                write_config_atomic(&cfg_path, &cfg)?;
                println!(
                    "✓ {} → real_name=\"{}\"（展示元数据；2026-11-28 检测退役后档位解析不再使用名字检测，降档用 model set-tier）",
                    name, real_name
                );
            } else {
                anyhow::bail!("Model not found: {}", name);
            }
        }
        ModelAction::SetStream { name, stream } => {
            if name.trim().is_empty() {
                anyhow::bail!("模型名不能为空");
            }
            if !cfg_path.exists() {
                anyhow::bail!("Configuration not found.");
            }
            // 归一走统一定义 normalize_stream_value（与 model add --stream /
            // web update_field / 配置解析同源）：auto/空串清除（写空串 =
            // 跟随 lane 默认），yes/no（别名 true/false）归一写盘，未知值
            // loud 拒绝——flag 是用户当次意志，不静默纠偏。
            let normalized = if stream.is_empty() || stream.eq_ignore_ascii_case("auto") {
                String::new()
            } else {
                nemesis_config::normalize_stream_value(&serde_json::json!(stream)).ok_or_else(
                    || {
                        anyhow::anyhow!(
                            "Invalid stream value '{}'. Use yes | no (aliases: true | false), or auto to reset.",
                            stream
                        )
                    },
                )?
            };
            let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
            let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
            let updated = update_model_entry(&mut cfg, &name, |e| {
                e["stream"] = serde_json::Value::String(normalized.clone());
            });
            if updated {
                // 统一原子写入。
                write_config_atomic(&cfg_path, &cfg)?;
                let shown = if normalized.is_empty() {
                    "auto".to_string()
                } else {
                    normalized
                };
                println!(
                    "✓ {} → stream={} (构造期消费：默认模型需重新设默认或重启生效)",
                    name, shown
                );
            } else {
                anyhow::bail!("Model not found: {}", name);
            }
        }
        ModelAction::SetVision { name, vision } => {
            if name.trim().is_empty() {
                anyhow::bail!("模型名不能为空");
            }
            if !cfg_path.exists() {
                anyhow::bail!("Configuration not found.");
            }
            // 归一走统一定义 normalize_vision_pin_write（与 model add --vision /
            // web update_field / 读取侧 parse_vision_pin 同源值集）：auto/空串
            // 清除（移键落盘——与 update_field Null 哨兵口径一致），yes/no
            // （别名 true/false）归一规范形写盘，未知值 loud 拒绝——flag 是
            // 用户当次意志，不静默纠偏。每轮 config mtime 重读，下一轮生效。
            let pin =
                nemesis_types::capability::normalize_vision_pin_write(&serde_json::json!(vision))
                    .map_err(|e| anyhow::anyhow!("Invalid vision value '{}'. {}", vision, e))?;
            let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
            let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
            let updated = update_model_entry(&mut cfg, &name, |e| {
                match pin.clone() {
                    Some(p) => e["vision"] = serde_json::Value::String(p),
                    None => {
                        // 清除 = 移键（写 Null 会留 `"key": null` 字节垃圾）。
                        if let Some(obj) = e.as_object_mut() {
                            obj.remove("vision");
                        }
                    }
                }
            });
            if updated {
                // 统一原子写入。
                write_config_atomic(&cfg_path, &cfg)?;
                let shown = pin.unwrap_or_else(|| "auto(清除)".to_string());
                println!(
                    "✓ {} → vision={} (每轮 config 重读，下一轮生效)",
                    name, shown
                );
            } else {
                anyhow::bail!("Model not found: {}", name);
            }
        }
        ModelAction::SetDataClass { name, class } => {
            // 合规增强包闸（BUG-20261210-015）：消费面（chat_guard_scan 路由
            // 闸）随 security-compliance 编译裁剪——裁剪态 loud 拒绝子命令
            // （机制随包裁剪，静默收键 = 以为设了闸其实放行）。
            #[cfg(not(feature = "compliance"))]
            {
                anyhow::bail!(
                    "敏感级路由声明（data_class）属合规增强包：模型 {} (值 {}) 未能设置——当前构建未编译 security-compliance feature，子命令不可用",
                    name,
                    class
                );
            }
            #[cfg(feature = "compliance")]
            {
                if name.trim().is_empty() {
                    anyhow::bail!("模型名不能为空");
                }
                if !cfg_path.exists() {
                    anyhow::bail!("Configuration not found.");
                }
                // 归一走统一定义 normalize_data_class_write（与 model add
                // --data-class / web update_field / 读取侧 parse_data_class_field
                // 同源值集）：auto/空串清除（移键落盘——键缺席 = 不设限），三值
                // 归一 canonical 小写写盘，未知值 loud 拒绝——flag 是用户当次
                // 意志，不静默纠偏（读取侧宽容落 None 是既有数据容忍，不接受
                // 新写入）。每轮 config mtime 重读，下一轮生效。
                let normalized = nemesis_types::capability::normalize_data_class_write(
                    &serde_json::json!(class),
                )
                .map_err(|e| anyhow::anyhow!("Invalid data_class value '{}'. {}", class, e))?;
                let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
                let updated = update_model_entry(&mut cfg, &name, |e| {
                    match normalized.clone() {
                        Some(c) => e["data_class"] = serde_json::Value::String(c),
                        None => {
                            // 清除 = 移键（写 Null 会留 `"key": null` 字节垃圾）。
                            if let Some(obj) = e.as_object_mut() {
                                obj.remove("data_class");
                            }
                        }
                    }
                });
                if updated {
                    // 统一原子写入。
                    write_config_atomic(&cfg_path, &cfg)?;
                    let shown = normalized.unwrap_or_else(|| "auto(清除)".to_string());
                    println!(
                        "✓ {} → data_class={} (每轮 config 重读，下一轮生效)",
                        name, shown
                    );
                } else {
                    anyhow::bail!("Model not found: {}", name);
                }
            }
        }
        ModelAction::SetRegion { name, region } => {
            // 合规增强包闸（BUG-20261210-015）：消费面（chat_guard_scan
            // residency 闸）随 security-compliance 编译裁剪——裁剪态 loud
            // 拒绝子命令（机制随包裁剪，静默收键 = 以为申报了其实未申报）。
            #[cfg(not(feature = "compliance"))]
            {
                anyhow::bail!(
                    "数据驻留区域申报（region）属合规增强包：模型 {} (值 {}) 未能申报——当前构建未编译 security-compliance feature，子命令不可用",
                    name,
                    region
                );
            }
            #[cfg(feature = "compliance")]
            {
                if name.trim().is_empty() {
                    anyhow::bail!("模型名不能为空");
                }
                if !cfg_path.exists() {
                    anyhow::bail!("Configuration not found.");
                }
                // 归一走统一定义 normalize_region_write（与 model add --region /
                // web update_field 同源）：自由文本 trim 落盘，空串清除（移键
                // 落盘）。无值集约束——允许集比对在 residency 闸内大小写不敏感。
                // 每轮 config mtime 重读，下一轮生效。
                let normalized =
                    nemesis_types::capability::normalize_region_write(&serde_json::json!(region))
                        .map_err(|e| anyhow::anyhow!("Invalid region value '{}'. {}", region, e))?;
                let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
                let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
                let updated = update_model_entry(&mut cfg, &name, |e| {
                    match normalized.clone() {
                        Some(r) => e["region"] = serde_json::Value::String(r),
                        None => {
                            // 清除 = 移键（写 Null 会留 `"key": null` 字节垃圾）。
                            if let Some(obj) = e.as_object_mut() {
                                obj.remove("region");
                            }
                        }
                    }
                });
                if updated {
                    // 统一原子写入。
                    write_config_atomic(&cfg_path, &cfg)?;
                    let shown = normalized.unwrap_or_else(|| "(清除)".to_string());
                    println!(
                        "✓ {} → region={} (每轮 config 重读，下一轮生效)",
                        name, shown
                    );
                } else {
                    anyhow::bail!("Model not found: {}", name);
                }
            }
        }
        ModelAction::SetCompactContext { name, tokens } => {
            if name.trim().is_empty() {
                anyhow::bail!("模型名不能为空");
            }
            if !cfg_path.exists() {
                anyhow::bail!("Configuration not found.");
            }
            // 数字 = 到点即压（不乘比例）；auto / 0 / 空串 = 清除（移键落盘，
            // 回窗口×75% 默认链）。非法值 loud 拒绝——flag 是用户当次意志，
            // 不静默纠偏。生效走每轮压缩检查前的 config fresh-read，下一轮
            // 即生效（无需重启）。
            let trimmed = tokens.trim();
            let value: u64 = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
                0
            } else {
                trimmed.parse::<u64>().map_err(|_| {
                    anyhow::anyhow!(
                        "Invalid compact_context_tokens '{}'. Use a positive token count, or auto | 0 to clear.",
                        tokens
                    )
                })?
            };
            let cleared = value == 0;
            let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
            let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
            let updated = update_model_entry(&mut cfg, &name, |e| {
                if cleared {
                    // 清除 = 移键（写 Null 会留 `"key": null` 字节垃圾；
                    // resolver 对缺席本就按 None 处理）。
                    if let Some(obj) = e.as_object_mut() {
                        obj.remove("compact_context_tokens");
                    }
                } else {
                    e["compact_context_tokens"] = serde_json::Value::Number(value.into());
                }
            });
            if updated {
                // 统一原子写入。
                write_config_atomic(&cfg_path, &cfg)?;
                if cleared {
                    println!(
                        "✓ {} → compact_context_tokens=auto（清除，回默认链：窗口 × 75%）",
                        name
                    );
                } else {
                    // 展示解析后的有效压缩点（含钳制结果）——超窗口时这里
                    // 直观看到被钳到窗口，而不是等运行期 warn。
                    let pricing =
                        nemesis_data::PricingStore::open(&nemesis_path::workspace_data_dir(&home))
                            .ok();
                    let trig = nemesis_agent::r#loop::resolve_compact_trigger(
                        Some(&cfg),
                        &name,
                        pricing.as_ref(),
                        (
                            nemesis_agent::r#loop::FALLBACK_CONTEXT_WINDOW,
                            "fallback-128k",
                        ),
                    );
                    println!(
                        "✓ {} → compact_context_tokens={}（到点即压，不乘比例；下一轮生效）",
                        name, value
                    );
                    if let Some(orig) = trig.clamped_from {
                        println!(
                            "  ⚠ 设定 {} 超过真实上下文窗口 {}（来源: {}），已钳到窗口；如需更大窗口请设 context_window",
                            orig, trig.window, trig.source
                        );
                    }
                    println!(
                        "  有效压缩点: {} tokens（窗口 {}, 来源: {}）",
                        trig.trigger, trig.window, trig.source
                    );
                }
            } else {
                anyhow::bail!("Model not found: {}", name);
            }
        }
        ModelAction::Probe { name } => {
            if !cfg_path.exists() {
                anyhow::bail!("Configuration not found. Run 'nemesisbot onboard default' first.");
            }
            // 集群专业职能框架守卫③：探针走对话/工具调用链路，图像协议
            // 条目没有这些形状——诚实拒绝，不烧 8 次注定失败的 LLM 调用。
            {
                let cfg: serde_json::Value =
                    serde_json::from_str(&nemesis_utils::fsutil::read_config_string(&cfg_path)?)
                        .unwrap_or(serde_json::Value::Null);
                let proto = cfg
                    .get("model_list")
                    .and_then(|v| v.as_array())
                    .and_then(|arr| {
                        arr.iter().find(|m| {
                            m.get("model_name").and_then(|v| v.as_str()) == Some(name.as_str())
                        })
                    })
                    .and_then(|m| m.get("protocol"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if nemesis_types::capability::is_image_protocol(proto) {
                    anyhow::bail!(
                        "'{name}' 是 images-openai 图像协议条目，不支持能力探针\
                         （无对话/工具调用形状；仅供 generate_image 工具消费）"
                    );
                }
            }
            println!(
                "正在对 '{}' 运行能力探针（8 个任务：7 工具 + 1 视觉，约 8 次 LLM 调用，请稍候）...",
                name
            );
            let report = tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(run_probe(&home, &name))
            })?;
            // run_probe 返回 (report, wrote, effort)：wrote = tier/vision
            // 写回是否真正落盘（报告必须如实反映，不再无条件
            // 宣称"已写入 config.json"）；effort = 档位探测回执（probe
            // 二期，skip/fail 也如实展示）。
            println!(
                "{}",
                format_probe_report(&name, &report.0, report.1, report.2.as_ref())
            );
            // 生效 context_window + 来源标记——fallback 命中自然引导
            // 用户显式配置（catalog 未收录的小众模型手动钉死）。
            let probe_cfg = nemesis_utils::fsutil::read_config_string(&cfg_path)
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
            let probe_pricing =
                nemesis_data::PricingStore::open(&nemesis_path::workspace_data_dir(&home)).ok();
            let (window, source) = nemesis_agent::r#loop::resolve_context_window_tiered(
                probe_cfg.as_ref(),
                &name,
                probe_pricing.as_ref(),
            );
            match window {
                Some(w) => println!("生效上下文窗口: {}（来源: {}）", w, source),
                None => println!(
                    "生效上下文窗口: {}（来源: fallback-128k；小众本地模型建议 config.json 显式配置 context_window）",
                    nemesis_agent::r#loop::FALLBACK_CONTEXT_WINDOW
                ),
            }
        }
        ModelAction::CatalogUpdate => {
            if !cfg_path.exists() {
                anyhow::bail!("Configuration not found. Run 'nemesisbot onboard default' first.");
            }
            println!(
                "正在拉取 models.dev 模型目录（{}，失败自动走 jsDelivr 镜像）...",
                catalog::API_URL
            );
            let cfg_dir = cfg_path
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_default();
            match catalog::fetch_http().await {
                Ok(entries) => {
                    let n = entries.len();
                    catalog::save_cache(&cfg_dir, entries).map_err(|e| {
                        anyhow::anyhow!(
                            "目录写入失败（{}）：{e}",
                            nemesis_path::models_catalog_cache_path(&cfg_dir).display()
                        )
                    })?;
                    println!(
                        "目录已更新：{} 个模型 → {}",
                        n,
                        nemesis_path::models_catalog_cache_path(&cfg_dir).display()
                    );
                    println!(
                        "之后 `model add` 命中的模型会自动填充 context_window / max_output_tokens。"
                    );
                }
                Err(e) => {
                    // Offline/intranet semantics: keep the existing cache,
                    // report loudly, exit non-zero (CLI contract).
                    let cached = catalog::load_cache(&cfg_dir).ok().flatten();
                    match cached {
                        Some(cat) => {
                            println!(
                                "拉取失败（{e}），保留现有缓存：{} 个模型（fetched_at={}）",
                                cat.entries.len(),
                                cat.fetched_at
                            );
                        }
                        None => {
                            anyhow::bail!(
                                "拉取失败且无本地缓存：{e}\n\
                                 内网部署请在外网机器上运行 `model catalog update` 后拷贝 {} 过来。",
                                nemesis_path::models_catalog_cache_path(&cfg_dir).display()
                            );
                        }
                    }
                }
            }
        }
        ModelAction::Prices { action } => {
            run_prices(action, &home).await?;
        }
    }
    Ok(())
}

/// 解析 `--price-tier <min>:<input>:<output>` 重复参数。解析失败
/// 响亮报错（带条目序号与原文），空列表 = 无阶梯（None）。
fn parse_price_tiers(specs: &[String]) -> Result<Option<Vec<nemesis_data::PriceTier>>> {
    if specs.is_empty() {
        return Ok(None);
    }
    let mut tiers = Vec::with_capacity(specs.len());
    for (i, spec) in specs.iter().enumerate() {
        let parts: Vec<&str> = spec.split(':').map(str::trim).collect();
        if parts.len() != 3 {
            anyhow::bail!(
                "第 {} 条阶梯价格式错误（{spec:?}）：应为 <min_prompt_tokens>:<input>:<output>",
                i + 1
            );
        }
        let min_prompt_tokens: i64 = parts[0].parse().map_err(|_| {
            anyhow::anyhow!(
                "第 {} 条阶梯价阈值非法（{}）：须为非负整数",
                i + 1,
                parts[0]
            )
        })?;
        if min_prompt_tokens < 0 {
            anyhow::bail!("第 {} 条阶梯价阈值不能为负（{}）", i + 1, parts[0]);
        }
        let input_cost_per_million: f64 = parts[1]
            .parse()
            .map_err(|_| anyhow::anyhow!("第 {} 条阶梯输入价非法（{}）", i + 1, parts[1]))?;
        let output_cost_per_million: f64 = parts[2]
            .parse()
            .map_err(|_| anyhow::anyhow!("第 {} 条阶梯输出价非法（{}）", i + 1, parts[2]))?;
        if !(input_cost_per_million.is_finite() && output_cost_per_million.is_finite()) {
            anyhow::bail!("第 {} 条阶梯价须为有限数值", i + 1);
        }
        // 负价 loud 拒（BUG-20261115-020）：负价无合法计费语义（成本是
        // 可观测性数据，不存在返佣结算），落账即错账（usage 面板负美元、
        // 月度账偏移）。与下方基础价负值校验同口径；计价层另有防御钳兜
        // 非 CLI 写路径（下载/手改文件）。
        if input_cost_per_million < 0.0 || output_cost_per_million < 0.0 {
            anyhow::bail!("第 {} 条阶梯价不能为负", i + 1);
        }
        tiers.push(nemesis_data::PriceTier {
            min_prompt_tokens,
            input_cost_per_million: Some(input_cost_per_million),
            output_cost_per_million: Some(output_cost_per_million),
            cache_read_cost_per_million: None,
            cache_creation_cost_per_million: None,
        });
    }
    Ok(Some(tiers))
}

/// `model prices` 子命令实现。CLI 直开 DataStore（与
/// gateway 同一路径真相源 `workspace_data_dir`），计价/价目管理复用
/// nemesis-data + nemesis-web 的同步实现，不重复造轮子。
async fn run_prices(action: PricesAction, home: &Path) -> Result<()> {
    let db_path = nemesis_path::workspace_data_dir(home).join("nemesisbot_data.db");
    let ds = nemesis_data::DataStore::open(&db_path)
        .map_err(|e| anyhow::anyhow!("DataStore 打开失败（{}）：{e}", db_path.display()))?;
    let pricing = ds.pricing();

    match action {
        PricesAction::List => {
            let custom = pricing.list_custom();
            let downloaded = pricing.list_downloaded();
            let meta = pricing.meta();
            println!("价目表分层概况（查表优先级：自定义 > 下载 > 内置）：");
            println!("  自定义层: {} 条（最高优先）", custom.len());
            let fmt_ts = |t: Option<i64>| -> String {
                t.map(|v| {
                    chrono::Local
                        .timestamp_opt(v, 0)
                        .single()
                        .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
                        .unwrap_or_else(|| v.to_string())
                })
                .unwrap_or_else(|| "从未".to_string())
            };
            match &downloaded {
                Some(dl) => match meta.last_attempt_ok {
                    // 失败留痕把 source_url/fetched_at 覆写为「尝试目标/时间」
                    //（record_failed_fetch 留痕纪律），provenance 标签会假冒
                    // 表格来源——失败态换诚实标签（BUG-20261227-070）。
                    Some(false) => println!(
                        "  下载层:   {} 条（上次拉取尝试失败 @ {}：{}，表格未变；etag={}）",
                        dl.len(),
                        fmt_ts(meta.fetched_at),
                        meta.source_url.as_deref().unwrap_or("-"),
                        meta.etag.as_deref().unwrap_or("-"),
                    ),
                    _ => println!(
                        "  下载层:   {} 条（fetched_at={}，source={}，etag={}）",
                        dl.len(),
                        fmt_ts(meta.fetched_at),
                        meta.source_url.as_deref().unwrap_or("-"),
                        meta.etag.as_deref().unwrap_or("-"),
                    ),
                },
                None => println!(
                    "  下载层:   未下载（`model prices update` 在线拉取，或 `import` 离线导入）"
                ),
            }
            println!(
                "  内置层:   {} 条（离线兜底，{}）",
                nemesis_data::all_pricing().len(),
                nemesis_data::embedded_source()
            );
            if !custom.is_empty() {
                println!("自定义条目：");
                for p in &custom {
                    let tiers = match &p.price_tiers {
                        Some(t) if !t.is_empty() => {
                            let mut parts = Vec::new();
                            for t in t {
                                parts.push(format!(
                                    "≥{}:in={:.4} out={:.4}",
                                    t.min_prompt_tokens,
                                    t.input_cost_per_million.unwrap_or(p.input_cost_per_million),
                                    t.output_cost_per_million
                                        .unwrap_or(p.output_cost_per_million)
                                ));
                            }
                            format!("  阶梯：{}", parts.join(" | "))
                        }
                        _ => String::new(),
                    };
                    println!(
                        "  {:<32} in={:.4} out={:.4} cache_read={:.4} cache_creation={:.4} $/Mtok{}",
                        p.model_id,
                        p.input_cost_per_million,
                        p.output_cost_per_million,
                        p.cache_read_cost_per_million,
                        p.cache_creation_cost_per_million,
                        tiers
                    );
                }
            }
        }
        PricesAction::Update { url } => {
            let shown = match &url {
                Some(u) => u.clone(),
                None => format!("镜像链：{}", nemesis_data::PRICE_MIRROR_URLS.join(" → ")),
            };
            println!("正在拉取价目表（{shown}）...");
            match nemesis_web::pricing_sync::fetch_and_replace(pricing, url.as_deref()).await {
                Ok(r) if r.updated => {
                    println!(
                        "价目表已更新：{} 个模型 → {}",
                        r.entry_count,
                        db_path.parent().unwrap_or(Path::new(".")).display()
                    );
                }
                Ok(r) => println!(
                    "表已是最新（304 NotModified，{} 条，etag={}）",
                    r.entry_count,
                    r.etag.as_deref().unwrap_or("-")
                ),
                Err(e) => anyhow::bail!("{e}"),
            }
        }
        PricesAction::Import { file } => {
            let raw = std::fs::read_to_string(&file)
                .map_err(|e| anyhow::anyhow!("读取 {} 失败：{e}", file))?;
            let entries = nemesis_data::parse_litellm_json(&raw)
                .map_err(|e| anyhow::anyhow!("解析失败：{e}"))?;
            // 条目数闸（BUG-20261118-157）：与下载路径同源——传错文件
            // （1~99 条合法条目）不再静默替换下载层。
            let n = nemesis_data::validate_downloaded_entries(&entries)
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            pricing
                .replace_downloaded(
                    entries,
                    nemesis_data::PricingMeta {
                        etag: None,
                        fetched_at: Some(chrono::Local::now().timestamp()),
                        source_url: Some(format!("manual-import:{}", file)),
                        entry_count: n,
                        last_attempt_ok: Some(true), // BUG-20261227-070
                    },
                )
                .map_err(|e| anyhow::anyhow!("落盘失败：{e}"))?;
            println!("导入完成：{n} 个模型 → 下载层（内置层继续兜底）");
        }
        PricesAction::Add {
            model,
            input,
            output,
            cache_read,
            cache_creation,
            display,
            price_tiers,
        } => {
            let name = model.trim().to_string();
            if name.is_empty() {
                anyhow::bail!("模型名不能为空");
            }
            // 基础价四字段有限性 + 非负校验——clap f64 解析接受
            // "NaN"/"inf"/负数字面量，无校验时坏值直接落自定义层污染计价输出
            // （与下方 parse_price_tiers 的 is_finite 校验同函数族，此处对齐）。
            // 负价无合法计费语义（BUG-20261115-020）：落账即错账（usage
            // 面板负美元、月度账偏移），loud 拒绝而非静默钳——显式输入的
            // 意志错误必须响亮（stream CLI 非法值先例）。
            let finite = input.is_finite()
                && output.is_finite()
                && cache_read.is_finite()
                && cache_creation.is_finite();
            let non_negative =
                input >= 0.0 && output >= 0.0 && cache_read >= 0.0 && cache_creation >= 0.0;
            if !finite {
                anyhow::bail!("价格须为有限数值（拒绝 NaN/±inf）");
            }
            if !non_negative {
                anyhow::bail!("价格不能为负（计费域无负单价语义）");
            }
            let tiers = parse_price_tiers(&price_tiers)?;
            let tier_note = if tiers.is_some() {
                "（含阶梯价）"
            } else {
                ""
            };
            pricing
                .upsert_custom(nemesis_data::ModelPricing {
                    model_id: name.clone(),
                    display_name: display.unwrap_or_else(|| name.clone()),
                    input_cost_per_million: input,
                    output_cost_per_million: output,
                    cache_read_cost_per_million: cache_read,
                    cache_creation_cost_per_million: cache_creation,
                    max_input_tokens: None,
                    max_output_tokens: None,
                    aliases: Vec::new(),
                    price_tiers: tiers,
                })
                .map_err(|e| anyhow::anyhow!("写入自定义条目失败：{e}"))?;
            println!(
                "自定义条目已保存：{name}（in={input} out={output} $/Mtok，最高查表优先级）{tier_note}"
            );
        }
        PricesAction::Remove { model } => {
            let removed = pricing
                .remove_custom(&model)
                .map_err(|e| anyhow::anyhow!("删除失败：{e}"))?;
            if removed {
                println!("已删除自定义条目：{model}");
            } else {
                anyhow::bail!("自定义条目不存在：{model}（`model prices list` 查看）");
            }
        }
    }
    Ok(())
}

/// Find a model entry in `model_list` by alias / full id / `vendor/<name>` suffix
/// and apply a mutation. Returns true if the entry was found and updated.
/// Test-visible delegate for `update_model_entry` (same crate, tests module).
#[cfg(test)]
pub(crate) fn update_model_entry_for_test<F>(cfg: &mut serde_json::Value, name: &str, f: F) -> bool
where
    F: FnOnce(&mut serde_json::Value),
{
    update_model_entry(cfg, name, f)
}

/// model CLI raw RMW 写 config.json 的单一原子入口。
/// 序列化失败必须报错退出，不得 unwrap_or_default() 静默写空文件
///（二次回归 model-4，两处写入点同修）；落盘走
/// `write_file_atomic`（唯一临时名 + sync_all + 失败清理）。
fn write_config_atomic(cfg_path: &Path, cfg: &serde_json::Value) -> anyhow::Result<()> {
    let body = serde_json::to_string_pretty(cfg)
        .map_err(|e| anyhow::anyhow!("序列化 config 失败: {e}"))?;
    nemesis_utils::write_file_atomic(&cfg_path.to_string_lossy(), body.as_bytes(), 0o600)
        .map_err(anyhow::Error::msg)
}

/// 裸 JSON 写 agents.defaults.llm（model add 默认槽唯一写点）。
/// BUG-20261228-095：agents/defaults 段 null 升格，非对象 loud 拒——
/// 此前 if-let 链在非对象形状下静默跳过 default 写并照常报成功。
fn set_raw_default_llm(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    alias: &str,
) -> anyhow::Result<()> {
    let agents = obj
        .entry("agents".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if agents.is_null() {
        *agents = serde_json::json!({});
    }
    let agents_obj = agents.as_object_mut().ok_or_else(|| {
        anyhow::anyhow!("config.json 的 agents 段不是 JSON 对象（写拒绝，文件未动）")
    })?;
    let defaults = agents_obj
        .entry("defaults".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if defaults.is_null() {
        *defaults = serde_json::json!({});
    }
    let defaults_obj = defaults.as_object_mut().ok_or_else(|| {
        anyhow::anyhow!("config.json 的 agents.defaults 段不是 JSON 对象（写拒绝，文件未动）")
    })?;
    defaults_obj.insert(
        "llm".to_string(),
        serde_json::Value::String(alias.to_string()),
    );
    Ok(())
}

/// 条目引用匹配谓词（model CLI 单一真相源）：`update_model_entry`
///（set-tier/set-effort/set-size/set-real-name/set-stream/set-compact-context）
/// 与 `Remove` 的 retain 共用。层序：精确 model（模型串）→ 精确 model_name
///（显示别名）→ 尾段软匹配（`vendor/<name>` 形态；name 含 `/` 时退化为
/// model 后缀命中）。与 WSAPI models.* 的 entry_index_by_ref / resolver
/// 匹配层序同语义（首条优先由调用方迭代序保证）。
/// 2026-11-27 模型串回退匹配批：Remove 此前缺别名层——`model remove <别名>`
///（`model list` 展示的主身份）恒报 Model not found，与 WSAPI models.* 只认
/// 别名的缺陷同族镜像。
fn entry_ref_matches(full: &str, alias: &str, name: &str) -> bool {
    full == name || alias == name || full.ends_with(&format!("/{name}"))
}

fn update_model_entry<F>(cfg: &mut serde_json::Value, name: &str, f: F) -> bool
where
    F: FnOnce(&mut serde_json::Value),
{
    let arr = match cfg.get_mut("model_list").and_then(|v| v.as_array_mut()) {
        Some(a) => a,
        None => return false,
    };
    for m in arr.iter_mut() {
        // BUG-20261122-028：非对象条目（手改坏 config.json）不参与匹配——
        // `.get()` 对标量恒 None 使 full/alias 双空串，name 为空串时误配
        // 回调，回调内 `e["key"] = ...` IndexMut 在 String/Array 上 panic
        // （"cannot access key in JSON scalar"）。非对象条目本就不可能
        // 携带合法模型名，跳过是语义正确的顺带加固。
        if !m.is_object() {
            continue;
        }
        let full = m.get("model").and_then(|v| v.as_str()).unwrap_or("");
        let alias = m.get("model_name").and_then(|v| v.as_str()).unwrap_or("");
        if entry_ref_matches(full, alias, name) {
            f(m);
            return true;
        }
    }
    false
}

/// Build a provider for the target model and run the capability probe. Writes
/// the detected tier to config. Must run inside a tokio multi-thread runtime
/// (caller wraps with `block_in_place` + `Handle::block_on`).
async fn run_probe(
    home: &std::path::Path,
    name: &str,
) -> anyhow::Result<(
    nemesis_agent::probe::ProbeReport,
    bool,
    Option<serde_json::Value>,
)> {
    use std::collections::HashMap;
    use std::sync::Arc;

    let cfg_path = common::config_path(home);
    let cfg = nemesis_config::load_config(&cfg_path)
        .map_err(|e| anyhow::anyhow!("Failed to load config: {}", e))?;
    let llm_ref = if name.is_empty() {
        nemesis_config::get_effective_llm(Some(&cfg))
    } else {
        name.to_string()
    };
    let resolution = nemesis_config::resolve_model_config(&cfg, &llm_ref)
        .map_err(|e| anyhow::anyhow!("Failed to resolve model '{}': {}", llm_ref, e))?;
    let model_name = resolution.model_name.clone();
    let factory_cfg = nemesis_providers::factory::FactoryConfig {
        proxy: resolution.proxy.clone(),
        stream_mode: resolution.stream_mode.clone(),
        cache_breakpoints: resolution.cache_breakpoints,
        extra_body: resolution.extra_body.clone(),
        llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
        api_key: resolution.api_key.clone(),
        api_base: resolution.api_base.clone(),
        workspace: home.join("workspace").to_string_lossy().to_string(),
        connect_mode: resolution.connect_mode,
        protocol: resolution.protocol.clone(),
        timeout_secs: resolution.timeout_secs,
        account_id: String::new(),
        headers: HashMap::new(),
    };
    let provider = nemesis_providers::factory::create_provider(&factory_cfg)
        .map_err(|e| anyhow::anyhow!("Failed to create provider: {}", e))?;
    let provider_arc: Arc<dyn nemesis_providers::router::LLMProvider> = provider;
    let adapter = nemesis_web::ProviderAdapter::new(provider_arc, model_name.clone());

    let report = nemesis_agent::probe::run(&adapter, &model_name)
        .await
        .map_err(|e| anyhow::anyhow!("Probe failed: {}", e))?;

    // Persist the detected tier.
    let data = nemesis_utils::fsutil::read_config_string(&cfg_path)?;
    let mut cfg_val: serde_json::Value = serde_json::from_str(&data)?;
    // 写回查找目标 = 实际被探测的 llm_ref，不是原始 name。
    // `probe ""`（探默认模型）时 name 为空串，update_model_entry 的
    // full/alias/suffix 三匹配对空串永不命中 → 8 次 LLM 调用的探针结果
    // 静默丢失且报告谎称已写入。用 llm_ref（name 非空时与 name 相同，
    // 行为不变；name 为空时为生效默认模型别名，命中真实条目）。
    let wrote = update_model_entry(&mut cfg_val, &llm_ref, |e| {
        e["model_tier"] = serde_json::Value::String(report.tier.to_string());
        // （多模态）：视觉探针结果——`Some(_)` 才写（None = 传输类
        // 未定，不给模型钉"不支持"；auto 解析序继续走名字关键词/默认放行）。
        if let Some(vp) = report.vision_probe {
            e["vision_probe"] = serde_json::Value::Bool(vp);
        }
    });
    if wrote {
        // 统一原子写入。
        write_config_atomic(&cfg_path, &cfg_val)?;
    }
    // effort 探针（probe 二期，2026-11-09）：能力探针收尾后同跑 7 请求
    // 档位探测（同 WSAPI `models.probe_effort` 单一真相源），结果写盘
    // effort_probe。回执原样上抛给报告格式化（skip/fail 也如实展示——
    // 非 HttpCompat lane 诚实不可测是结论不是错误）。
    let effort_receipt =
        nemesis_web::handlers::models::probe_effort_entry(&home.to_string_lossy(), &model_name)
            .await
            .ok();
    Ok((report, wrote, effort_receipt))
}

fn format_probe_report(
    name: &str,
    r: &nemesis_agent::probe::ProbeReport,
    wrote: bool,
    effort: Option<&serde_json::Value>,
) -> String {
    let mut s = format!("能力探针报告: {}\n", name);
    s.push_str(&format!(
        "  format={:.2}  selection={:.2}  schema={:.2}\n",
        r.format_score, r.selection_score, r.schema_score
    ));
    s.push_str("  每个工具得分:\n");
    for (tool, sc) in &r.per_task {
        s.push_str(&format!(
            "    {:<14} format={:.0} selection={:.0} schema={:.0}\n",
            tool, sc.format, sc.selection, sc.schema
        ));
    }
    // 写回结果如实呈现——写失败（config 中找不到条目）
    // 不得谎称"已写入 config.json"。
    if wrote {
        s.push_str(&format!("  → tier={} (已写入 config.json)", r.tier));
    } else {
        s.push_str(&format!(
            "  → tier={} (⚠ 未写入：config.json 中未找到条目「{name}」，探针结果未持久化)",
            r.tier
        ));
    }
    // （多模态）：第 8 题视觉探针结果。
    match r.vision_probe {
        Some(true) => s.push_str(
            "\n  vision=支持（第 8 题带图请求成功，已写 vision_probe=true）",
        ),
        Some(false) => s.push_str(
            "\n  vision=不支持（模型拒绝带图请求，已写 vision_probe=false）",
        ),
        None => s.push_str(
            "\n  vision=未定（传输类失败，未写 vision_probe；可在 config.json 用 \"vision\": \"yes\"/\"no\" 手动钉）",
        ),
    }
    // effort 探针（probe 二期）结果段。
    if let Some(e) = effort {
        let status = e.get("status").and_then(|v| v.as_str()).unwrap_or("?");
        if status == "ok" {
            s.push_str("\n  effort 探针=已写盘 effort_probe");
            if let Some(ctrl) = e.pointer("/probe/control").and_then(|v| v.as_str()) {
                s.push_str(&format!("（对照={ctrl}）"));
            }
            if let Some(acc) = e.pointer("/probe/accepted").and_then(|v| v.as_array()) {
                let acc_s: Vec<&str> = acc.iter().filter_map(|v| v.as_str()).collect();
                s.push_str(&format!("：接受 {:?}，", acc_s));
            }
            if let Some(rej) = e.pointer("/probe/rejected").and_then(|v| v.as_object()) {
                let mut keys: Vec<&String> = rej.keys().collect();
                keys.sort();
                s.push_str(&format!(
                    "拒绝 {keys:?}（Dashboard 模型页强度下拉即见 ✓/✗ 标记）",
                ));
            }
            // C · 探测后自动修正：receipt 带 auto_fix = 配置档位已被自动改写。
            if let (Some(f), Some(t)) = (
                e.pointer("/auto_fix/from").and_then(|v| v.as_str()),
                e.pointer("/auto_fix/to").and_then(|v| v.as_str()),
            ) {
                s.push_str(&format!("；已自动修正 {f}→{t}（就近取可接受档）"));
            }
        } else {
            let detail = e.get("detail").and_then(|v| v.as_str()).unwrap_or("");
            s.push_str(&format!("\n  effort 探针={status}（{detail}）"));
        }
    }
    s
}

/// (sixth batch): models.dev catalog fetch / cache / lookup.
pub mod catalog;

#[cfg(test)]
mod tests;
