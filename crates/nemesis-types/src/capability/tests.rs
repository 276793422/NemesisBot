use super::*;

#[test]
fn size_buckets() {
    assert_eq!(tier_from_size_b(8), ModelTier::Mini);
    assert_eq!(tier_from_size_b(30), ModelTier::Mini);
    assert_eq!(tier_from_size_b(35), ModelTier::Mini);
    assert_eq!(tier_from_size_b(70), ModelTier::Normal);
    assert_eq!(tier_from_size_b(120), ModelTier::Normal);
    assert_eq!(tier_from_size_b(200), ModelTier::Big);
    assert_eq!(tier_from_size_b(405), ModelTier::Big);
}

#[test]
fn parse_markers() {
    assert_eq!(parse_size_marker("qwen3-30b-a3b"), Some(30));
    assert_eq!(parse_size_marker("Llama-3-8B"), Some(8));
    assert_eq!(parse_size_marker("Qwen2.5-72B"), Some(72));
    assert_eq!(parse_size_marker("gpt-4"), None);
    assert_eq!(parse_size_marker("deepseek-v4-flash"), None);
    assert_eq!(parse_size_marker("1.5b"), Some(1));
}

#[test]
fn detect_explicit_size_wins() {
    let h = TierHint {
        full_model: Some("vendor/anything".into()),
        real_name: None,
        size_b: Some(70),
    };
    assert_eq!(detect_tier(&h), ModelTier::Normal);
}

#[test]
fn detect_name_marker() {
    let h = TierHint {
        full_model: Some("qwen/qwen3-30b-a3b".into()),
        real_name: None,
        size_b: None,
    };
    assert_eq!(detect_tier(&h), ModelTier::Mini);
}

#[test]
fn detect_real_name_marker_overrides_opaque_alias() {
    // astron-code-latest is opaque, but the user gave a real_name.
    let h = TierHint {
        full_model: Some("vendor/astron-code-latest".into()),
        real_name: Some("Qwen3-30B".into()),
        size_b: None,
    };
    assert_eq!(detect_tier(&h), ModelTier::Mini);
}

#[test]
fn detect_keyword_big() {
    let h = TierHint {
        full_model: Some("anthropic/claude-sonnet-4".into()),
        real_name: None,
        size_b: None,
    };
    assert_eq!(detect_tier(&h), ModelTier::Big);
}

#[test]
fn detect_unknown_defaults_big() {
    // Opaque alias, no real_name, no size → safest default is Big (full).
    let h = TierHint {
        full_model: Some("vendor/astron-code-latest".into()),
        real_name: None,
        size_b: None,
    };
    assert_eq!(detect_tier(&h), ModelTier::Big);
}

// BUG-20261113-131 回归锁：Qwen 云端 API 档位名（qwen*-max/plus/turbo/long，
// DashScope/百炼 API 专属 tier 词，无尺寸标记）修复前不含任何 big marker、
// 命中 small 裸前缀 "qwen-"/"qwen2.5-"/"qwen3-" → 旗舰被砍到 Mini（13 工具
// + 重试预算 3）；dashscope preset 的 default_model 就是 qwen-max，一键接入
// 首选路径自产自相矛盾。开源权重名带尺寸标记走 parse_size_marker 路径，
// 行为不受影响。
#[test]
fn detect_qwen_cloud_api_tier_names_not_mini() {
    let tier_of = |full_model: &str| {
        detect_tier(&TierHint {
            full_model: Some(full_model.into()),
            real_name: None,
            size_b: None,
        })
    };
    for name in [
        "qwen-max",
        "dashscope/qwen-max",
        "qwen-max-latest",
        "qwen-plus",
        "qwen-turbo",
        "qwen-long",
        "qwen2.5-max",
        "qwen3-max",
        "qwen3-max-preview",
        "qwen-vl-max",
        "qwen-vl-plus",
        "qwen3-coder-plus",
        "qwen-omni-turbo",
        "DashScope/Qwen-Max", // 大小写漂移同族
    ] {
        assert_eq!(tier_of(name), ModelTier::Big, "{name} 须判 Big");
    }
    // 开源权重名（尺寸标记路径）行为不变。
    assert_eq!(tier_of("qwen/qwen3-30b-a3b"), ModelTier::Mini);
    assert_eq!(tier_of("qwen2.5-7b-instruct"), ModelTier::Mini);
    assert_eq!(tier_of("qwen2.5-72b-instruct"), ModelTier::Normal);
}

// BUG-20261123-010 回归锁：已知小杯 API 档位词族（qwen 旗舰词修复
// BUG-20261113-131 的**反向**同族缺口）——zhipu glm-4-flash/-air/-lite、
// doubao-lite、ernie-lite/-tiny/-speed、hunyuan-lite、spark-lite/-tiny 均
// 不含尺寸标记、不命中任何关键词 → 修复前落到末尾默认 Big = 已知小模型
// （~9-32B）拿全量工具面 + 重试预算 2，恰是 tier 分级要防的反面。前缀
// 守卫限定厂商；旗舰词（glm-4-plus/doubao-pro/spark-max）不在词族、保持
// 默认 Big 宁大勿小；gemini-2.0-flash 被先行 big marker "gemini-2" 救回
// 不受小杯表影响。
#[test]
fn detect_known_small_api_tier_names_not_big() {
    let tier_of = |full_model: &str| {
        detect_tier(&TierHint {
            full_model: Some(full_model.into()),
            real_name: None,
            size_b: None,
        })
    };
    // 确定小杯：必须判 Mini。
    for name in [
        "glm-4-flash",
        "glm-4-flashx",
        "glm-4.5-flash",
        "glm-4v-flash",
        "glm-4-air",
        "glm-4-airx",
        "glm-4-lite",
        "zhipu/glm-4-flash",
        "doubao-lite-4k",
        "doubao-lite-32k",
        "ernie-lite-8k",
        "ernie-tiny-8k",
        "ernie-speed-128k",
        "hunyuan-lite",
        "spark-lite",
        "spark-tiny",
        "GLM-4-Flash", // 大小写漂移同族
    ] {
        assert_eq!(tier_of(name), ModelTier::Mini, "{name} 须判 Mini");
    }
    // 旗舰词不在小杯词族：保持默认 Big（宁大勿小）。
    for name in [
        "glm-4-plus",
        "glm-4.6",
        "doubao-pro-32k",
        "ernie-4.0-8k",
        "hunyuan-standard",
        "spark-max",
        // 第二点（qwen 裸前缀删除）：无尺寸 API 裸名全是旗舰/多模态——
        // 修复前命中 small 裸前缀 "qwen3-"/"qwen-" 被砍 Mini（BUG-20261113-131
        // 档位词修复的漏网另一半），删除后落默认 Big。
        "qwen3-coder", // 480B A3B 旗舰裸名
        "qwen3-omni",
        "qwen3-next",
        "qwen-vl",
        "qwen2.5-omni",
    ] {
        assert_eq!(tier_of(name), ModelTier::Big, "{name} 须保持 Big");
    }
    // 中杯被先行 big marker 救回（小杯表不截胡）。
    assert_eq!(tier_of("gemini-2.0-flash"), ModelTier::Big);
    // 尺寸标记路径优先，行为不变（open 权重名带尺寸）。
    assert_eq!(tier_of("glm-4-9b"), ModelTier::Mini);
    assert_eq!(tier_of("spark-1.5-max-32b"), ModelTier::Mini);
}

#[test]
fn resolve_passes_through_explicit() {
    assert_eq!(ModelTier::Mini.resolve(), ModelTier::Mini);
    assert_eq!(ModelTier::Big.resolve(), ModelTier::Big);
    assert_eq!(ModelTier::Normal.resolve(), ModelTier::Normal);
}

#[test]
fn resolve_auto_maps_to_big() {
    // 2026-11-28 检测退役：Auto 直落 Big（名字 hint 不再参与——旧形态
    // qwen3-30b 会被误判 Mini，demo glm-5.3-flash 同型事故）。
    assert_eq!(ModelTier::Auto.resolve(), ModelTier::Big);
}

#[test]
fn serde_roundtrip() {
    let s = serde_json::to_string(&ModelTier::Mini).unwrap();
    assert_eq!(s, "\"mini\"");
    let back: ModelTier = serde_json::from_str("\"normal\"").unwrap();
    assert_eq!(back, ModelTier::Normal);
    let auto: ModelTier = serde_json::from_str("\"auto\"").unwrap();
    assert_eq!(auto, ModelTier::Auto);
}

#[test]
fn retry_budget_per_tier() {
    assert_eq!(ModelTier::Mini.validation_retry_budget(), 3);
    assert_eq!(ModelTier::Normal.validation_retry_budget(), 2);
    // P2C：Big 1→2——并行工具批首个坏调用即烧光
    // budget=1，模型没机会看到回灌错误自纠；2 给一次下轮自纠机会。
    assert_eq!(ModelTier::Big.validation_retry_budget(), 2);
}

#[test]
fn resolve_active_tier_from_config() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model": "qwen/qwen3-30b-a3b", "model_name": "qwen3-30b-a3b"},
            {"model": "anthropic/claude-sonnet-4", "model_name": "claude-sonnet-4",
             "model_tier": "big"}
        ]
    });
    // 检测退役（2026-11-28）：auto/缺席统一直落 Big——qwen3-30b-a3b 在
    // 旧检测下会被名字关键词误判 Mini（demo glm-5.3-flash 同型事故实证）。
    assert_eq!(resolve_active_tier(&cfg, "qwen3-30b-a3b"), ModelTier::Big);
    // Explicit tier, passes through.
    assert_eq!(resolve_active_tier(&cfg, "claude-sonnet-4"), ModelTier::Big);
    // Unknown alias → Big (safest default).
    assert_eq!(resolve_active_tier(&cfg, "nonexistent"), ModelTier::Big);
}

/// 2026-11-28 默认 big 拍板回归锁：glm-5.3-flash 型条目（`model_tier`
/// 缺席或显式 `"auto"`）必须直落 Big——demo 实证旧 auto 检测把该名字
/// 关键词误判 Mini，惰性供给折叠 schema 后纯文字解锁失效、三轮
/// validation 停轮（不可恢复方向）。显式 mini/normal/big 不受影响。
#[test]
fn resolve_active_tier_auto_and_absent_default_to_big() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model": "zhipu/glm-5.3-flash", "model_name": "glm-5.3-flash"},
            {"model": "zhipu/glm-5.3-flash-2", "model_name": "glm-5.3-flash-2",
             "model_tier": "auto"},
            {"model": "m/x", "model_name": "explicit-mini", "model_tier": "mini"}
        ]
    });
    assert_eq!(
        resolve_active_tier(&cfg, "glm-5.3-flash"),
        ModelTier::Big,
        "字段缺席 = Big（旧检测误判 Mini 的实证形态）"
    );
    assert_eq!(
        resolve_active_tier(&cfg, "glm-5.3-flash-2"),
        ModelTier::Big,
        "显式 \"auto\" = Big"
    );
    // 显式值照旧采信（用户最大）。
    assert_eq!(resolve_active_tier(&cfg, "explicit-mini"), ModelTier::Mini);
}

/// BUG-20261114-055 回归锁（历史行为锚）：`model_size_b` 任何取值——缺席
/// 惯例 0、u32/u64 越域回绕值、域内正常值——都不得把档位拉离 Big。
/// 2026-11-28 检测退役后解析路径不再消费 `model_size_b`（resolver 层越域
/// filter 已随 TierHint 构造一并退役），四臂恒 Big 即本锁的新形态。
#[test]
fn resolve_active_tier_model_size_b_never_pulls_tier_off_big() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "zero", "model": "x/zero", "model_size_b": 0},
            {"model_name": "wrap", "model": "x/wrap",
             "model_size_b": 4294967296u64},
            {"model_name": "huge", "model": "x/huge",
             "model_size_b": 18446744073709551615u64},
            {"model_name": "valid", "model": "x/valid", "model_size_b": 30}
        ]
    });
    assert_eq!(
        resolve_active_tier(&cfg, "zero"),
        ModelTier::Big,
        "0 = 未设（缺席惯例），不钉 Mini"
    );
    assert_eq!(
        resolve_active_tier(&cfg, "wrap"),
        ModelTier::Big,
        "u32::MAX+1 回绕值不吞（历史 as u32 → 0 → Mini 形态）"
    );
    assert_eq!(
        resolve_active_tier(&cfg, "huge"),
        ModelTier::Big,
        "u64::MAX 同口径"
    );
    assert_eq!(
        resolve_active_tier(&cfg, "valid"),
        ModelTier::Big,
        "域内正常值（30）也不再驱动档位（检测退役）"
    );
}

/// BUG-20261201-125 回归锁：`model_tier` 读取端容忍——手改 config 的
/// 非 canonical 形态（大写 / 首尾空白 / 大写+空白混合）是用户显式意图，
/// 不得静默丢档落 Big（同族先例 BUG-20261113-151 effort 读取端容忍；
/// 写入侧 CLI/WSAPI 恒 canonical fail-loud，读取端是手改 config 唯一
/// 归一层）。真非法值（归一后仍不识别）与非字符串类型照旧落 Big。
#[test]
fn resolve_active_tier_b125_read_side_tolerates_non_canonical_tier() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model": "m/upper", "model_name": "upper", "model_tier": "Mini"},
            {"model": "m/padded", "model_name": "padded", "model_tier": "  MINI  "},
            {"model": "m/mixed", "model_name": "mixed", "model_tier": "Normal"},
            {"model": "m/garbage", "model_name": "garbage", "model_tier": "foo"},
            {"model": "m/nonstr", "model_name": "nonstr", "model_tier": 42}
        ]
    });
    assert_eq!(
        resolve_active_tier(&cfg, "upper"),
        ModelTier::Mini,
        "大写 \"Mini\" 是显式意图，不得静默落 Big"
    );
    assert_eq!(
        resolve_active_tier(&cfg, "padded"),
        ModelTier::Mini,
        "首尾空白 + 大写混合形态同样采信"
    );
    assert_eq!(
        resolve_active_tier(&cfg, "mixed"),
        ModelTier::Normal,
        "大写 \"Normal\" 采信"
    );
    assert_eq!(
        resolve_active_tier(&cfg, "garbage"),
        ModelTier::Big,
        "归一后仍非法（\"foo\"）照旧落 Big（检测退役口径不变）"
    );
    assert_eq!(
        resolve_active_tier(&cfg, "nonstr"),
        ModelTier::Big,
        "非字符串类型同走非法臂落 Big"
    );
}

#[test]
fn resolve_max_output_tokens_from_config() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model": "qwen/qwen3-30b-a3b", "model_name": "qwen3-30b-a3b"},
            {"model": "anthropic/claude-sonnet-4", "model_name": "claude-sonnet-4",
             "max_output_tokens": 16384}
        ]
    });
    // Declared cap returned verbatim.
    assert_eq!(
        resolve_max_output_tokens(&cfg, "claude-sonnet-4"),
        Some(16384)
    );
    // Match by full `model` id also works.
    assert_eq!(
        resolve_max_output_tokens(&cfg, "anthropic/claude-sonnet-4"),
        Some(16384)
    );
    // Field absent on the entry → None (caller falls back to the default).
    assert_eq!(resolve_max_output_tokens(&cfg, "qwen3-30b-a3b"), None);
    // Unknown alias → None.
    assert_eq!(resolve_max_output_tokens(&cfg, "nonexistent"), None);
    // No model_list at all → None.
    assert_eq!(
        resolve_max_output_tokens(&serde_json::json!({}), "deepseek-v4-flash"),
        None
    );
}

/// `max_output_tokens` 为 0 / 负数时必须按缺席处理（None）。
/// resolver 家族惯例（context_window / compact_context_tokens /
/// agents.defaults.max_tokens / max_output_ceiling 全带 `.filter(|v| *v > 0)`）
/// 唯独本函数漏 filter——Some(0) 经 run_loop `unwrap_or(DEFAULT)` 直达请求体
/// `max_tokens: 0`（provider 400 要求 ≥1，agent 全瘫）；openai_compat bare lane
/// 更把负数原样透传（Option<i64> 直传）。修复后 0/负 = 未声明，回落默认。
#[test]
fn resolve_max_output_tokens_rejects_non_positive() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model": "m/zero", "max_output_tokens": 0},
            {"model": "m/neg", "max_output_tokens": -5}
        ]
    });
    assert_eq!(resolve_max_output_tokens(&cfg, "m/zero"), None);
    assert_eq!(resolve_max_output_tokens(&cfg, "m/neg"), None);
}

#[test]
fn resolve_agents_default_max_tokens_and_const() {
    // 主轮回退链第二级（条目 max_output_tokens > 本键 >
    // DEFAULT_MAX_TOKENS）。
    let cfg = serde_json::json!({"agents": {"defaults": {"max_tokens": 32768}}});
    assert_eq!(resolve_agents_default_max_tokens(&cfg), Some(32768));
    // 缺席 → None。
    assert_eq!(
        resolve_agents_default_max_tokens(&serde_json::json!({})),
        None
    );
    assert_eq!(
        resolve_agents_default_max_tokens(&serde_json::json!({"agents": {"defaults": {}}})),
        None
    );
    // 0 / 负数 = 未声明（None），由调用方继续回退。
    assert_eq!(
        resolve_agents_default_max_tokens(
            &serde_json::json!({"agents": {"defaults": {"max_tokens": 0}}})
        ),
        None
    );
    assert_eq!(
        resolve_agents_default_max_tokens(
            &serde_json::json!({"agents": {"defaults": {"max_tokens": -5}}})
        ),
        None
    );
    // 最终回退常量：8192 → 64K（max-tokens-8192截断撞顶复发）。
    assert_eq!(DEFAULT_MAX_TOKENS, 65_536);
}

#[test]
fn resolve_display_model_basic() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model": "qwen/qwen3-30b-a3b", "model_name": "qwen3-30b-a3b"},
            {"model": "anthropic/claude-sonnet-4", "model_name": "claude-sonnet-4"}
        ]
    });
    // Match by model_name → returns the `model` (provider/name) field.
    assert_eq!(
        resolve_display_model(&cfg, "qwen3-30b-a3b"),
        "qwen/qwen3-30b-a3b"
    );
    assert_eq!(
        resolve_display_model(&cfg, "claude-sonnet-4"),
        "anthropic/claude-sonnet-4"
    );
    // Match by full `model` id also works.
    assert_eq!(
        resolve_display_model(&cfg, "qwen/qwen3-30b-a3b"),
        "qwen/qwen3-30b-a3b"
    );
    // Unknown alias → falls back to the alias itself.
    assert_eq!(resolve_display_model(&cfg, "nonexistent"), "nonexistent");
    // No model_list at all → fallback.
    assert_eq!(
        resolve_display_model(&serde_json::json!({}), "deepseek-v4-flash"),
        "deepseek-v4-flash"
    );
}

#[test]
fn display_lowercase() {
    assert_eq!(ModelTier::Mini.to_string(), "mini");
    assert_eq!(ModelTier::Auto.to_string(), "auto");
}

// (sixth batch): per-model context_window resolution.
#[test]
fn resolve_context_window_per_model() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "opus", "model": "anthropic/claude-opus-4.7-fast",
             "context_window": 1000000},
            {"model_name": "small", "model": "x/small", "context_window": 0},
            {"model_name": "plain", "model": "x/plain"}
        ]
    });
    assert_eq!(
        resolve_context_window(&cfg, "opus"),
        Some(1000000),
        "match by alias"
    );
    assert_eq!(
        resolve_context_window(&cfg, "anthropic/claude-opus-4.7-fast"),
        Some(1000000),
        "match by full id"
    );
    assert_eq!(
        resolve_context_window(&cfg, "small"),
        None,
        "zero window filtered out"
    );
    assert_eq!(resolve_context_window(&cfg, "plain"), None, "field absent");
    assert_eq!(
        resolve_context_window(&serde_json::json!({}), "anything"),
        None,
        "no model_list"
    );
}

// 压缩点一等公民化：per-model 绝对压缩点键。
#[test]
fn resolve_compact_context_tokens_per_model() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "big", "model": "x/big", "compact_context_tokens": 200000},
            {"model_name": "zero", "model": "x/zero", "compact_context_tokens": 0},
            {"model_name": "plain", "model": "x/plain"}
        ]
    });
    assert_eq!(
        resolve_compact_context_tokens(&cfg, "big"),
        Some(200000),
        "match by alias"
    );
    assert_eq!(
        resolve_compact_context_tokens(&cfg, "x/big"),
        Some(200000),
        "match by full id"
    );
    assert_eq!(
        resolve_compact_context_tokens(&cfg, "zero"),
        None,
        "zero filtered out (= unset)"
    );
    assert_eq!(
        resolve_compact_context_tokens(&cfg, "plain"),
        None,
        "field absent = 75% chain fallback"
    );
    assert_eq!(
        resolve_compact_context_tokens(&serde_json::json!({}), "anything"),
        None,
        "no model_list"
    );
}

// 真浏览器 E2E 实证回归锁：活 gateway 的 active_model 是剥前缀
// 裸名（`resolve_from_model_config` 切 '/' 取尾段；CLI `model add --default`
// 写 agents.defaults.llm 同为裸名），自定义别名条目（model_name ≠ 裸名）
// 在纯精确匹配下全族失联——context_window=131072 被无视、压缩点落价目表。
// find_model_entry 的 bare-suffix 回落修复；此处钉核心语义。
#[test]
fn find_model_entry_bare_suffix_fallback() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "glm-test", "model": "zhipu/glm-4.7", "context_window": 131072}
        ]
    });
    // 裸名（活 gateway active_model 形态）经 bare-suffix 命中——修复前 None。
    let entry = find_model_entry(&cfg, "glm-4.7").expect("bare suffix must resolve");
    assert_eq!(
        entry.get("context_window").and_then(|v| v.as_i64()),
        Some(131072)
    );
    // 精确 name / full 优先级不变。
    assert!(find_model_entry(&cfg, "glm-test").is_some());
    assert!(find_model_entry(&cfg, "zhipu/glm-4.7").is_some());
    assert!(find_model_entry(&cfg, "unrelated").is_none(), "no match");
    // active 带 vendor 前缀时末段参与 bare-suffix（`openai/gpt-4o` ↔
    // `azure/gpt-4o` 形态）。
    let cfg2 = serde_json::json!({
        "model_list": [
            {"model_name": "aliased", "model": "azure/gpt-4o", "max_output_tokens": 8192}
        ]
    });
    assert!(find_model_entry(&cfg2, "openai/gpt-4o").is_some());
}

#[test]
fn find_model_entry_exact_beats_bare_suffix() {
    // 精确匹配跨数组序压过 bare-suffix：bare 候选在前、精确候选在后，
    // 仍必须返回精确条目（find(exact) 先于 or_else(find(bare))）。
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "other", "model": "z/glm-4.7", "context_window": 1},
            {"model_name": "glm-4.7", "model": "zhipu/glm-4.7", "context_window": 131072}
        ]
    });
    let entry = find_model_entry(&cfg, "glm-4.7").expect("exact name must win");
    assert_eq!(
        entry.get("context_window").and_then(|v| v.as_i64()),
        Some(131072),
        "exact entry wins over earlier bare-suffix candidate"
    );
}

// BUG-20261119-192 回归锁：find_model_entry 的 CI 兜底层（BUG-20261117-077
// 修复 nemesis-config 查找族四站点时漏扫本函数——CI 变体别名解析面命中而
// tier/vision/timeout 等九键全 miss，显式 per-model 配置静默失效）。
#[test]
fn find_model_entry_case_variant_hits_entry() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "zhipu/glm-4.7", "model": "zhipu/glm-4.7",
             "model_tier": "mini", "max_output_tokens": 30000}
        ]
    });
    // 变体 model_name 命中（CI 层）。
    let entry =
        find_model_entry(&cfg, "Zhipu/GLM-4.7").expect("CI variant of model_name must resolve");
    assert_eq!(
        entry.get("max_output_tokens").and_then(|v| v.as_i64()),
        Some(30000),
        "per-model key reachable via case variant"
    );
    // 变体 model 字段命中（自定义别名 + 变体全名查询形态）。
    let cfg2 = serde_json::json!({
        "model_list": [
            {"model_name": "aliased", "model": "vendor/Qwen3-30B", "context_window": 65536}
        ]
    });
    assert!(
        find_model_entry(&cfg2, "vendor/qwen3-30b").is_some(),
        "CI variant of model field"
    );
    // bare-suffix CI：裸变体尾段命中带前缀条目。
    let cfg3 = serde_json::json!({
        "model_list": [
            {"model_name": "aliased", "model": "zhipu/glm-4.7", "compact_context_tokens": 50000}
        ]
    });
    assert!(
        find_model_entry(&cfg3, "GLM-4.7").is_some(),
        "bare-suffix CI variant"
    );
    // 行为面：变体别名下显式 tier 采信（修复前 miss → Big，用户显式 mini
    // 被无视、小模型被喂全量工具）。
    assert_eq!(
        resolve_active_tier(&cfg, "Zhipu/GLM-4.7"),
        ModelTier::Mini,
        "explicit model_tier honored via case variant"
    );
}

#[test]
fn find_model_entry_exact_wins_over_ci_variant_entries() {
    // 精确层先行保住区分能力：两个仅大小写不同的条目（合法配置形态），
    // 精确查询各归各条；纯变体查询进 CI 层按数组序取首个命中（确定性）。
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "zhipu/glm-4.7", "max_output_tokens": 100},
            {"model_name": "Zhipu/GLM-4.7", "max_output_tokens": 200}
        ]
    });
    assert_eq!(
        find_model_entry(&cfg, "zhipu/glm-4.7")
            .and_then(|m| m.get("max_output_tokens").and_then(|v| v.as_i64())),
        Some(100),
        "exact query hits exact entry"
    );
    assert_eq!(
        find_model_entry(&cfg, "Zhipu/GLM-4.7")
            .and_then(|m| m.get("max_output_tokens").and_then(|v| v.as_i64())),
        Some(200),
        "exact query hits exact entry (other case)"
    );
    // 混合变体（精确层全 miss）→ CI 层数组序先到先得。
    assert_eq!(
        find_model_entry(&cfg, "ZHIPU/GLM-4.7")
            .and_then(|m| m.get("max_output_tokens").and_then(|v| v.as_i64())),
        Some(100),
        "mixed variant falls to CI layer in array order"
    );
    // 无关名字不制造假命中。
    assert!(find_model_entry(&cfg, "unrelated").is_none(), "no match");
}

#[test]
fn resolve_context_window_bare_name_reaches_custom_alias_entry() {
    // 活 gateway 场景端到端：alias=裸名 "glm-4.7" 必须读到自定义别名条目的
    // context_window（修复前落价目表/兜底——context_window 与压缩点同源同族）。
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "glm-test", "model": "zhipu/glm-4.7", "context_window": 131072}
        ]
    });
    assert_eq!(
        resolve_context_window(&cfg, "glm-4.7"),
        Some(131072),
        "context_window reachable via bare name"
    );
    assert_eq!(
        resolve_compact_context_tokens(&cfg, "glm-4.7"),
        None,
        "unset compact key stays None (= 75% chain)"
    );
}

// BUG-20261119-210 回归锁：层内顺序 name-first-across-entries（与
// nemesis-config 装配族四站点恒等）。交叉别名形态：条目 0 的 model 字段
// 与条目 1 的 model_name 交叉——装配族（resolve_model_config）按 name 层
// 先扫全部条目命中条目 1；本函数旧实现（条目优先，name/model 任一命中
// 即返回该条目）命中条目 0 → per-model 九键族与装配面读不同条目，
// 显式 per-model 配置静默错位（tier/vision/timeout 走条目 0、provider
// 构造走条目 1）。
#[test]
fn find_model_entry_name_layer_precedes_model_layer_across_entries() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "fast-alias", "model": "glm-4.7", "max_output_tokens": 111},
            {"model_name": "glm-4.7", "model": "zhipu/glm-4.7", "max_output_tokens": 222}
        ]
    });
    // 精确层：name 字段全数组先行——条目 1 的 model_name 命中压过条目 0 的
    // model 字段交叉命中（旧条目优先实现会返回条目 0 = 111）。
    assert_eq!(
        find_model_entry(&cfg, "glm-4.7")
            .and_then(|m| m.get("max_output_tokens").and_then(|v| v.as_i64())),
        Some(222),
        "model_name layer spans all entries before model field layer (config family parity)"
    );

    // CI 层同序：精确层全 miss 时，CI name 先于 CI model（旧实现条目 0 的
    // model 字段 CI 命中会返回条目 0 = 333）。
    let cfg_ci = serde_json::json!({
        "model_list": [
            {"model_name": "other-alias", "model": "zhipu/GLM-4.7", "max_output_tokens": 333},
            {"model_name": "Zhipu/glm-4.7", "model": "vendor/other", "max_output_tokens": 444}
        ]
    });
    assert_eq!(
        find_model_entry(&cfg_ci, "ZHIPU/GLM-4.7")
            .and_then(|m| m.get("max_output_tokens").and_then(|v| v.as_i64())),
        Some(444),
        "CI name layer also spans all entries before CI model layer"
    );
}

#[test]
fn resolve_compact_context_tokens_bare_name_reaches_custom_alias_entry() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "glm-test", "model": "zhipu/glm-4.7", "compact_context_tokens": 50000}
        ]
    });
    assert_eq!(
        resolve_compact_context_tokens(&cfg, "glm-4.7"),
        Some(50000),
        "user compact point reachable via bare name"
    );
}

// Sixth-batch sweep: delegation tools are Normal-tier and above.
#[test]
fn tier_lists_delegation_tools() {
    let normal = tier_allowed_tools(ModelTier::Normal);
    assert!(normal.contains(&"claude_code"), "claude_code in Normal");
    assert!(
        normal.contains(&"codex_delegate"),
        "codex_delegate in Normal"
    );
    let mini = tier_allowed_tools(ModelTier::Mini);
    assert!(!mini.contains(&"claude_code"), "Mini excluded by design");
    assert!(!mini.contains(&"codex_delegate"), "Mini excluded by design");
}

// background-process trio is Normal-tier and above.
#[test]
fn tier_lists_background_tools() {
    let normal = tier_allowed_tools(ModelTier::Normal);
    assert!(
        normal.contains(&"background_start"),
        "background_start in Normal"
    );
    assert!(
        normal.contains(&"background_output"),
        "background_output in Normal"
    );
    assert!(
        normal.contains(&"background_kill"),
        "background_kill in Normal"
    );
    // steer 动词随家族同档 Normal+。
    assert!(
        normal.contains(&"background_steer"),
        "background_steer in Normal"
    );
    let mini = tier_allowed_tools(ModelTier::Mini);
    assert!(
        !mini.contains(&"background_start"),
        "Mini excluded by design (job_id bookkeeping burns turns)"
    );
    assert!(
        !mini.contains(&"background_steer"),
        "Mini excluded by design (steer needs job_id bookkeeping too)"
    );
    // Big/Auto see everything (empty slice = no filtering).
    assert!(tier_allowed_tools(ModelTier::Big).is_empty());
}

// B77 剩余上下文只读观测面：Normal+ 供给（Mini 不给——纯观测工具小模型
// 轮次价值低；big 全量天然含）。
#[test]
fn session_context_status_tier_availability() {
    let normal = tier_allowed_tools(ModelTier::Normal);
    assert!(
        normal.contains(&"session_context_status"),
        "session_context_status in Normal"
    );
    let mini = tier_allowed_tools(ModelTier::Mini);
    assert!(
        !mini.contains(&"session_context_status"),
        "Mini excluded by design (pure observation, low turn value for small models)"
    );
    // Big/Auto see everything (empty slice = no filtering).
    assert!(tier_allowed_tools(ModelTier::Big).is_empty());
}

// [SEALED 2026-11-08] exec_async 已封存（registry 注册点同步封存）——
// 白名单面必须与注册面一致消失，防止「白名单还在、注册缺席」的静默断供
// 或「注册复活、白名单缺席」的半态恢复。
#[test]
fn tier_lists_do_not_contain_sealed_exec_async() {
    assert!(
        !tier_allowed_tools(ModelTier::Mini).contains(&"exec_async"),
        "exec_async is sealed (2026-11-08) — must NOT be in Mini whitelist"
    );
    assert!(
        !tier_allowed_tools(ModelTier::Normal).contains(&"exec_async"),
        "exec_async is sealed (2026-11-08) — must NOT be in Normal whitelist"
    );
}

// Phase 5 图像工具层：read_image 是 Normal+（Mini 不给——小模型视觉质量
// 不可控、附图 token 成本高；big 全量天然含）。screen_capture /
// desktop_automation 刻意**不入**任何白名单（高敏感操作面最小暴露——仅
// big/Auto 全量可见），双断言钉住防将来误加。
#[test]
fn tier_lists_read_image_and_screen_family() {
    let normal = tier_allowed_tools(ModelTier::Normal);
    assert!(normal.contains(&"read_image"), "read_image in Normal");
    let mini = tier_allowed_tools(ModelTier::Mini);
    assert!(!mini.contains(&"read_image"), "Mini excluded by design");
    for tier in [ModelTier::Mini, ModelTier::Normal] {
        let list = tier_allowed_tools(tier);
        assert!(
            !list.contains(&"screen_capture"),
            "screen_capture must stay out of {tier:?} whitelist (big-only by design)"
        );
        assert!(
            !list.contains(&"desktop_automation"),
            "desktop_automation must stay out of {tier:?} whitelist (big-only by design)"
        );
    }
}

#[test]
fn test_resolve_reasoning_effort_tiers() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "a", "model": "x/a", "reasoning_effort": "high"},
            {"model_name": "b", "model": "x/b", "reasoning_effort": "off"},
            {"model_name": "c", "model": "x/c"},
            {"model_name": "d", "model": "x/d", "reasoning_effort": "weird"}
        ]
    });
    assert_eq!(resolve_reasoning_effort(&cfg, "a").as_deref(), Some("high"));
    // "off" → None (send nothing).
    assert_eq!(resolve_reasoning_effort(&cfg, "b"), None);
    // Missing field → None.
    assert_eq!(resolve_reasoning_effort(&cfg, "c"), None);
    // Unknown tier → None (no garbage on the wire).
    assert_eq!(resolve_reasoning_effort(&cfg, "d"), None);
}

#[test]
fn effort_truth_source_contract_and_extended_tiers() {
    // 值域单一真相源（2026-11-09 扩档 7 档）：off 居首、无重复；
    // valid_effort 大小写不敏感 + trim；新档（minimal/xhigh/max）resolve
    // 原样透传；resolve 与 valid_effort 同一容忍语义（BUG-20261113-151：
    // trim + 大小写归一——保存入口只 lowercase 不 trim，手改 config 无
    // 归一层，合法变体不能在读端被当垃圾静默丢档）。
    assert_eq!(EFFORT_TIERS.len(), 7);
    assert_eq!(EFFORT_TIERS.first(), Some(&"off"));
    let mut dedup = EFFORT_TIERS.to_vec();
    dedup.sort_unstable();
    dedup.dedup();
    assert_eq!(dedup.len(), 7, "EFFORT_TIERS must not contain duplicates");
    for t in EFFORT_TIERS {
        assert!(valid_effort(t), "{t}");
        assert!(valid_effort(&t.to_ascii_uppercase()), "case: {t}");
    }
    assert!(valid_effort("  High "));
    assert!(!valid_effort(""));
    assert!(!valid_effort("none"));
    assert!(!valid_effort("zzz-not-a-tier"));

    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "m1", "model": "x/m", "reasoning_effort": "minimal"},
            {"model_name": "m2", "model": "x/m", "reasoning_effort": "xhigh"},
            {"model_name": "m3", "model": "x/m", "reasoning_effort": "max"},
            {"model_name": "m4", "model": "x/m", "reasoning_effort": "MAX"}
        ]
    });
    assert_eq!(
        resolve_reasoning_effort(&cfg, "m1").as_deref(),
        Some("minimal")
    );
    assert_eq!(
        resolve_reasoning_effort(&cfg, "m2").as_deref(),
        Some("xhigh")
    );
    assert_eq!(resolve_reasoning_effort(&cfg, "m3").as_deref(), Some("max"));
    // 大写变体与 canonical 等价（valid_effort 认可 → resolve 不丢档）。
    assert_eq!(resolve_reasoning_effort(&cfg, "m4").as_deref(), Some("max"));
}

/// BUG-20261113-151：resolve_reasoning_effort 读侧容忍语义回归——
/// 写侧 lowercase-未-trim 存储值（" high "）与手改 config 大写变体
/// （"High"）不再被当 garbage 静默丢档；unknown 值仍 None（垃圾不上
/// wire）；"off"/空白变体仍 None。
#[test]
fn test_bug151_resolve_reasoning_effort_normalizes_case_and_trim() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "upper", "model": "x/m", "reasoning_effort": "High"},
            {"model_name": "padded", "model": "x/m", "reasoning_effort": "  high  "},
            {"model_name": "padded_upper", "model": "x/m", "reasoning_effort": " XHIGH "},
            {"model_name": "off_plain", "model": "x/m", "reasoning_effort": "off"},
            {"model_name": "off_padded", "model": "x/m", "reasoning_effort": " OFF "},
            {"model_name": "off_upper", "model": "x/m", "reasoning_effort": "OFF"},
            {"model_name": "empty", "model": "x/m", "reasoning_effort": ""},
            {"model_name": "whitespace", "model": "x/m", "reasoning_effort": "   "},
            {"model_name": "unknown", "model": "x/m", "reasoning_effort": "turbo"},
            {"model_name": "absent", "model": "x/m"}
        ]
    });
    // 合法变体归一到 canonical 小写。
    assert_eq!(
        resolve_reasoning_effort(&cfg, "upper").as_deref(),
        Some("high")
    );
    assert_eq!(
        resolve_reasoning_effort(&cfg, "padded").as_deref(),
        Some("high")
    );
    assert_eq!(
        resolve_reasoning_effort(&cfg, "padded_upper").as_deref(),
        Some("xhigh")
    );
    // off / 空白 / 未知 / 缺席 → None（不发键）。
    assert_eq!(resolve_reasoning_effort(&cfg, "off_plain"), None);
    assert_eq!(resolve_reasoning_effort(&cfg, "off_padded"), None);
    assert_eq!(resolve_reasoning_effort(&cfg, "off_upper"), None);
    assert_eq!(resolve_reasoning_effort(&cfg, "empty"), None);
    assert_eq!(resolve_reasoning_effort(&cfg, "whitespace"), None);
    assert_eq!(resolve_reasoning_effort(&cfg, "unknown"), None);
    assert_eq!(resolve_reasoning_effort(&cfg, "absent"), None);
}

// ============================================================================
// （多模态 goal）：vision 能力解析（解析序 User > Probe > Name > Default）
// ============================================================================

#[test]
fn vision_name_detection_boundaries() {
    // 组合规则：qwen/kimi 系 -VL 变体（归一化去点/连字符）。
    assert!(detect_vision_from_name("qwen2.5-vl"));
    assert!(detect_vision_from_name("Qwen2.5-VL-72B"));
    assert!(detect_vision_from_name("qwen/qwen2.5-vl-72b-instruct"));
    assert!(detect_vision_from_name("kimi-vl-a3b"));
    // 单标记家族。
    assert!(detect_vision_from_name("gpt-4o"));
    assert!(detect_vision_from_name("gpt-4.1"));
    assert!(detect_vision_from_name("o1-mini"));
    assert!(detect_vision_from_name("gemini-2.5-flash"));
    assert!(detect_vision_from_name("claude-sonnet-4"));
    assert!(detect_vision_from_name("llava-1.5"));
    assert!(detect_vision_from_name("InternVL2-8B"));
    assert!(detect_vision_from_name("glm-4.1v-thinking"));
    assert!(detect_vision_from_name("my-model-vision-addon"));
    // 纯文本模型不命中（false → 调用方落到名字/默认层）。
    assert!(!detect_vision_from_name("qwen2.5-72b"));
    assert!(!detect_vision_from_name("kimi-k2-instruct"));
    assert!(!detect_vision_from_name("deepseek-v4-flash"));
    assert!(!detect_vision_from_name("astron-code-latest"));
}

#[test]
fn vision_resolution_user_pin_wins() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "pinned-yes", "model": "x/pinned-yes", "vision": "yes"},
            {"model_name": "pinned-no", "model": "x/pinned-no", "vision": "no"},
            // 用户钉 no 压过名字命中 + 探针实测。
            {"model_name": "qwen2.5-vl", "model": "x/qwen2.5-vl",
             "vision": "no", "vision_probe": true},
            // 用户钉 yes 压过探针 false。
            {"model_name": "plain", "model": "x/plain",
             "vision": "yes", "vision_probe": false}
        ]
    });
    assert_eq!(
        resolve_active_vision(&cfg, "pinned-yes"),
        VisionResolution {
            supported: true,
            source: VisionSource::User
        }
    );
    assert_eq!(
        resolve_active_vision(&cfg, "pinned-no"),
        VisionResolution {
            supported: false,
            source: VisionSource::User
        }
    );
    assert_eq!(
        resolve_active_vision(&cfg, "qwen2.5-vl"),
        VisionResolution {
            supported: false,
            source: VisionSource::User
        },
        "用户钉死压过探针与名字"
    );
    assert_eq!(
        resolve_active_vision(&cfg, "plain"),
        VisionResolution {
            supported: true,
            source: VisionSource::User
        }
    );
}

// （四轮盲审）：钉死值宽容解析——大写 / JSON 布尔 / true/false
// 变体都算用户钉死，不再静默忽略落回名字识别（用户明确表达了意图）。
#[test]
fn vision_resolution_user_pin_tolerant_forms() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "upper-no", "model": "x/u", "vision": "NO"},
            {"model_name": "mixed-yes", "model": "x/m", "vision": "Yes"},
            {"model_name": "bool-true", "model": "x/bt", "vision": true},
            {"model_name": "bool-false", "model": "x/bf", "vision": false},
            {"model_name": "str-true", "model": "x/st", "vision": "true"},
            {"model_name": "padded-no", "model": "x/pn", "vision": " no "}
        ]
    });
    let no = VisionResolution {
        supported: false,
        source: VisionSource::User,
    };
    let yes = VisionResolution {
        supported: true,
        source: VisionSource::User,
    };
    assert_eq!(resolve_active_vision(&cfg, "upper-no"), no, "大写 NO");
    assert_eq!(
        resolve_active_vision(&cfg, "mixed-yes"),
        yes,
        "混合大小写 Yes"
    );
    assert_eq!(
        resolve_active_vision(&cfg, "bool-true"),
        yes,
        "JSON 布尔 true"
    );
    assert_eq!(
        resolve_active_vision(&cfg, "bool-false"),
        no,
        "JSON 布尔 false"
    );
    assert_eq!(resolve_active_vision(&cfg, "str-true"), yes, "字符串 true");
    assert_eq!(resolve_active_vision(&cfg, "padded-no"), no, "首尾空白 no");
}

/// 垃圾钉死值（空串/乱写）不钉死 → 落回名字识别（qwen-vl 命中支持）。
#[test]
fn vision_resolution_garbage_pin_falls_through_to_name() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "qwen2.5-vl", "model": "x/q", "vision": "maybe"},
            {"model_name": "plain", "model": "x/p", "vision": ""}
        ]
    });
    assert_eq!(
        resolve_active_vision(&cfg, "qwen2.5-vl"),
        VisionResolution {
            supported: true,
            source: VisionSource::Name
        },
        "垃圾钉死值落回名字识别"
    );
    assert_eq!(
        resolve_active_vision(&cfg, "plain"),
        VisionResolution {
            supported: true,
            source: VisionSource::DefaultAllow
        },
        "空串钉死值落回默认放行"
    );
}

#[test]
fn vision_resolution_probe_overrides_name() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "gpt-4o", "model": "x/gpt-4o", "vision_probe": false},
            {"model_name": "plain", "model": "x/plain", "vision_probe": true}
        ]
    });
    // 探针实测 false 压过名字命中。
    assert_eq!(
        resolve_active_vision(&cfg, "gpt-4o"),
        VisionResolution {
            supported: false,
            source: VisionSource::Probe
        }
    );
    // 探针实测 true（名字认不出时也放行，来源标记为 probe）。
    assert_eq!(
        resolve_active_vision(&cfg, "plain"),
        VisionResolution {
            supported: true,
            source: VisionSource::Probe
        }
    );
}

#[test]
fn vision_resolution_name_and_default() {
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "qwen2.5-vl", "model": "vendor/qwen2.5-vl-72b"},
            // opaque 别名 + real_name 参与名字识别。
            {"model_name": "astron-code-latest", "model": "vendor/astron-code-latest",
             "real_name": "Qwen2.5-VL-72B"},
            {"model_name": "plain", "model": "x/plain"}
        ]
    });
    // 名字命中。
    assert_eq!(
        resolve_active_vision(&cfg, "qwen2.5-vl"),
        VisionResolution {
            supported: true,
            source: VisionSource::Name
        }
    );
    // real_name 命中（opaque 别名场景）。
    assert_eq!(
        resolve_active_vision(&cfg, "astron-code-latest"),
        VisionResolution {
            supported: true,
            source: VisionSource::Name
        }
    );
    // 认不出 → 默认放行（不是拒绝）。
    assert_eq!(resolve_active_vision(&cfg, "plain"), vision_default_allow());
    // 条目缺失 / 无 model_list → 默认放行。
    assert_eq!(
        resolve_active_vision(&cfg, "nonexistent"),
        vision_default_allow()
    );
    assert_eq!(
        resolve_active_vision(&serde_json::json!({}), "anything"),
        vision_default_allow()
    );
}

#[test]
fn protocol_normalization_canonical_set() {
    assert_eq!(normalize_model_protocol("anthropic").unwrap(), "anthropic");
    assert_eq!(
        normalize_model_protocol("claude").unwrap(),
        "anthropic",
        "claude 是用户侧别名"
    );
    assert_eq!(normalize_model_protocol("openai").unwrap(), "openai");
    assert_eq!(
        normalize_model_protocol("chat-completions").unwrap(),
        "openai",
        "chat-completions 是 openai 的显式别名"
    );
    assert_eq!(normalize_model_protocol("responses").unwrap(), "responses");
}

#[test]
fn protocol_normalization_empty_and_trim() {
    assert_eq!(
        normalize_model_protocol("").unwrap(),
        "",
        "空 = 清除（自动推断）"
    );
    assert_eq!(
        normalize_model_protocol("  ").unwrap(),
        "",
        "纯空白等价清除"
    );
    assert_eq!(
        normalize_model_protocol("  Claude \n").unwrap(),
        "anthropic",
        "trim + 大小写不敏感"
    );
}

#[test]
fn protocol_normalization_unknown_loud() {
    let err = normalize_model_protocol("grpc").unwrap_err();
    assert!(err.contains("grpc"));
    assert!(err.contains("anthropic | openai | responses"));
}

/// 集群专业职能框架：images-openai 进归一值集（不在 factory 的对话
/// Provider 集内——构造路径 loud 拒绝），is_image_protocol 单一谓词。
#[test]
fn protocol_images_openai_and_predicate() {
    assert_eq!(
        normalize_model_protocol("images-openai").unwrap(),
        "images-openai"
    );
    assert_eq!(
        normalize_model_protocol(" Images-OpenAI ").unwrap(),
        "images-openai",
        "trim + 大小写不敏感"
    );
    assert!(is_image_protocol("images-openai"));
    assert!(is_image_protocol(" IMAGES-OPENAI "));
    assert!(!is_image_protocol(""));
    assert!(!is_image_protocol("openai"));
    assert!(!is_image_protocol("anthropic"));
    assert!(!is_image_protocol("responses"));
}

/// `agents.defaults.max_tool_iterations` 解析——三态（在值/键缺席/
/// 0=不限透传）。
#[test]
fn resolve_max_tool_iterations_tri_state() {
    let with_key: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"max_tool_iterations": 42}}
    });
    assert_eq!(resolve_max_tool_iterations(&with_key), Some(42));

    let zero: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"max_tool_iterations": 0}}
    });
    assert_eq!(resolve_max_tool_iterations(&zero), Some(0), "0=不限照透传");

    let no_key: serde_json::Value = serde_json::json!({"model_list": []});
    assert_eq!(resolve_max_tool_iterations(&no_key), None);

    let no_section: serde_json::Value = serde_json::json!({});
    assert_eq!(resolve_max_tool_iterations(&no_section), None);

    // 负值照透传——消费侧（run_loop organ 1）<=0 统一映射不限。
    let negative: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"max_tool_iterations": -1}}
    });
    assert_eq!(resolve_max_tool_iterations(&negative), Some(-1));
}

/// BUG-20261117-085：>u32::MAX 越域值按「未设」（None）回落启动值——
/// 消费侧 `n as u32` 裸截断会把 2^32 变 0 = 「不限」（用户设上限反而
/// 无限轮次的语义反转）。边界值 u32::MAX 本身必须照常透传。
#[test]
fn resolve_max_tool_iterations_rejects_above_u32_max() {
    // 恰好 2^32：旧代码裸截断成 0 → 消费侧判不限，语义反转。
    let overflow: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"max_tool_iterations": 4_294_967_296i64}}
    });
    assert_eq!(
        resolve_max_tool_iterations(&overflow),
        None,
        ">u32::MAX 必须按未设回落启动值，不得截断"
    );

    // 更大的越域值同样拒绝（截断落点任意小 → 提前停轮）。
    let far_overflow: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"max_tool_iterations": 9_000_000_000i64}}
    });
    assert_eq!(resolve_max_tool_iterations(&far_overflow), None);

    // 边界内最大合法值照常透传。
    let at_max: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"max_tool_iterations": 4_294_967_295i64}}
    });
    assert_eq!(
        resolve_max_tool_iterations(&at_max),
        Some(4_294_967_295),
        "u32::MAX 边界值必须透传"
    );
}

/// （无人值守）：`agents.defaults.max_output_ceiling` 翻倍
/// 阶梯封顶解析——值生效 / 0 与负数与非数字回落默认 / 缺席回落默认。
/// 惯例与 `max_tool_iterations` 0=不限相反：封顶没有不限形态。
#[test]
fn resolve_max_output_ceiling_defaulting() {
    let with_key: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"max_output_ceiling": 524288}}
    });
    assert_eq!(resolve_max_output_ceiling(&with_key), 524_288);

    let zero: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"max_output_ceiling": 0}}
    });
    assert_eq!(
        resolve_max_output_ceiling(&zero),
        MAX_OUTPUT_CEILING_DEFAULT,
        "0 不表示不限——封顶失守 = 成本无界，回落默认"
    );

    let negative: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"max_output_ceiling": -1}}
    });
    assert_eq!(
        resolve_max_output_ceiling(&negative),
        MAX_OUTPUT_CEILING_DEFAULT
    );

    let non_number: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"max_output_ceiling": "unlimited"}}
    });
    assert_eq!(
        resolve_max_output_ceiling(&non_number),
        MAX_OUTPUT_CEILING_DEFAULT
    );

    let no_key: serde_json::Value = serde_json::json!({"model_list": []});
    assert_eq!(
        resolve_max_output_ceiling(&no_key),
        MAX_OUTPUT_CEILING_DEFAULT
    );

    let no_section: serde_json::Value = serde_json::json!({});
    assert_eq!(
        resolve_max_output_ceiling(&no_section),
        MAX_OUTPUT_CEILING_DEFAULT
    );

    assert_eq!(MAX_OUTPUT_CEILING_DEFAULT, 262_144);
}

/// `agents.defaults.pre_pause_probe` 解析——
/// 缺席 = 默认开 + 默认墙钟（默认开）；只有显式 `enabled: false`
/// 关闭；timeout 0 / 负数 / 非数字 / 段缺席全部回落默认。
#[test]
fn resolve_pre_pause_probe_defaulting() {
    let dflt = PrePauseProbeSettings {
        enabled: true,
        timeout_secs: PRE_PAUSE_PROBE_DEFAULT_TIMEOUT_SECS,
    };

    // 全缺席（最常见形态）= 默认开。
    let empty: serde_json::Value = serde_json::json!({});
    assert_eq!(resolve_pre_pause_probe(&empty), dflt);

    // 空对象也 = 默认开（enabled 缺席不是关）。
    let bare: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"pre_pause_probe": {}}}
    });
    assert_eq!(resolve_pre_pause_probe(&bare), dflt);

    // 显式关闭。
    let off: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"pre_pause_probe": {"enabled": false}}}
    });
    assert_eq!(
        resolve_pre_pause_probe(&off),
        PrePauseProbeSettings {
            enabled: false,
            timeout_secs: PRE_PAUSE_PROBE_DEFAULT_TIMEOUT_SECS
        }
    );

    // timeout 覆盖生效。
    let custom: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"pre_pause_probe": {"enabled": true, "timeout_secs": 600}}}
    });
    assert_eq!(
        resolve_pre_pause_probe(&custom),
        PrePauseProbeSettings {
            enabled: true,
            timeout_secs: 600
        }
    );

    // timeout 0 / 负数 / 非数字 → 回落默认（探针必须中止有界，没有不限形态）。
    for bad in [0, -5] {
        let v: serde_json::Value = serde_json::json!({
            "agents": {"defaults": {"pre_pause_probe": {"timeout_secs": bad}}}
        });
        assert_eq!(
            resolve_pre_pause_probe(&v),
            dflt,
            "timeout={bad} 须回落默认"
        );
    }
    let non_number: serde_json::Value = serde_json::json!({
        "agents": {"defaults": {"pre_pause_probe": {"timeout_secs": "none"}}}
    });
    assert_eq!(resolve_pre_pause_probe(&non_number), dflt);
}

/// 模型角色声明——canonical 值集 + 对话谓词。
/// 守卫语义：三个 default 槽写入点 + factory 装配点消费 is_conversation_role。
#[test]
fn model_role_normalize_and_conversation_predicate() {
    // 空与显式 conversation 都归 canonical "conversation"（缺省形态）。
    assert_eq!(normalize_model_role("").unwrap(), "conversation");
    assert_eq!(
        normalize_model_role("conversation").unwrap(),
        "conversation"
    );
    assert_eq!(
        normalize_model_role(" Conversation ").unwrap(),
        "conversation"
    );
    assert_eq!(normalize_model_role("utility").unwrap(), "utility");
    assert_eq!(normalize_model_role(" classifier ").unwrap(), "classifier");
    // 未知值 loud 拒绝（错别字不静默当 conversation）。
    let err = normalize_model_role("batch").unwrap_err();
    assert!(
        err.contains("unknown model role 'batch'")
            && err.contains("conversation | utility | classifier"),
        "错误信息带值集: {err}"
    );
    // 谓词：只有 conversation（含空缺省）坐主对话槽。
    assert!(is_conversation_role(""));
    assert!(is_conversation_role("conversation"));
    assert!(is_conversation_role(" CONVERSATION "));
    assert!(!is_conversation_role("utility"));
    assert!(!is_conversation_role("classifier"));
    assert!(!is_conversation_role("nonsense"));
}

// （BUG-20261201-139）：写入侧归一 normalize_vision_pin_write——与读取侧
// parse_vision_pin 同源值集；auto/空串/null = 清除；垃圾值 loud 拒绝。
#[test]
fn normalize_vision_pin_write_value_set() {
    // 钉死值（规范形落盘）。
    assert_eq!(
        normalize_vision_pin_write(&serde_json::json!("yes")),
        Ok(Some("yes".to_string()))
    );
    assert_eq!(
        normalize_vision_pin_write(&serde_json::json!("NO")),
        Ok(Some("no".to_string()))
    );
    assert_eq!(
        normalize_vision_pin_write(&serde_json::json!(" true ")),
        Ok(Some("yes".to_string()))
    );
    assert_eq!(
        normalize_vision_pin_write(&serde_json::json!(false)),
        Ok(Some("no".to_string()))
    );
    // 清除语义。
    assert_eq!(
        normalize_vision_pin_write(&serde_json::json!("auto")),
        Ok(None)
    );
    assert_eq!(normalize_vision_pin_write(&serde_json::json!("")), Ok(None));
    assert_eq!(
        normalize_vision_pin_write(&serde_json::json!(null)),
        Ok(None)
    );
    // 垃圾值 loud 拒绝（写入面显式意图，不静默纠偏）。
    assert!(normalize_vision_pin_write(&serde_json::json!("maybe")).is_err());
    assert!(normalize_vision_pin_write(&serde_json::json!(42)).is_err());
    assert!(normalize_vision_pin_write(&serde_json::json!([true])).is_err());
}

// （BUG-20261201-139）：写入-读取闭环——归一落盘值必被 resolve_active_vision
// 以 User 钉死采信（同一 truth 源两向一致）。
#[test]
fn normalize_vision_pin_write_roundtrip_through_resolver() {
    for (raw, pin, supported) in [
        (serde_json::json!("yes"), "yes", true),
        (serde_json::json!("NO"), "no", false),
        (serde_json::json!("true"), "yes", true),
        (serde_json::json!(false), "no", false),
    ] {
        let normalized = normalize_vision_pin_write(&serde_json::json!(raw))
            .unwrap_or_else(|e| panic!("raw {raw} should normalize: {e}"));
        assert_eq!(normalized, Some(pin.to_string()));
        let cfg = serde_json::json!({
            "model_list": [{"model_name": "m", "model": "x/m", "vision": pin}]
        });
        assert_eq!(
            resolve_active_vision(&cfg, "m"),
            VisionResolution {
                supported,
                source: VisionSource::User
            },
            "落盘值 {pin} 应被读取链 User 采信"
        );
    }
}

// ---------------------------------------------------------------------------
// 敏感级路由：请求敏感级 × data_class 判定矩阵
// ---------------------------------------------------------------------------

#[test]
fn data_class_ord_and_required_mapping() {
    use super::{DataClass, RequestSensitivity, required_data_class};
    // 声明序：Public < Internal < Sensitive（判定靠 Ord）。
    assert!(DataClass::Public < DataClass::Internal);
    assert!(DataClass::Internal < DataClass::Sensitive);
    assert_eq!(
        required_data_class(RequestSensitivity::Low),
        DataClass::Public
    );
    assert_eq!(
        required_data_class(RequestSensitivity::Medium),
        DataClass::Internal
    );
    assert_eq!(
        required_data_class(RequestSensitivity::High),
        DataClass::Sensitive
    );
    assert_eq!(RequestSensitivity::Low.as_str(), "low");
    assert_eq!(DataClass::Sensitive.as_str(), "sensitive");
}

#[test]
fn data_class_admits_matrix() {
    use super::{DataClass, RequestSensitivity, data_class_admits};
    // 未声明 = 不设限恒放行（旧行为字节兼容）。
    for level in [
        RequestSensitivity::Low,
        RequestSensitivity::Medium,
        RequestSensitivity::High,
    ] {
        assert!(data_class_admits(None, level), "未声明应恒放行 {level:?}");
    }
    // public 只收 Low。
    assert!(data_class_admits(
        Some(DataClass::Public),
        RequestSensitivity::Low
    ));
    assert!(!data_class_admits(
        Some(DataClass::Public),
        RequestSensitivity::Medium
    ));
    assert!(!data_class_admits(
        Some(DataClass::Public),
        RequestSensitivity::High
    ));
    // internal 收 Low/Medium。
    assert!(data_class_admits(
        Some(DataClass::Internal),
        RequestSensitivity::Low
    ));
    assert!(data_class_admits(
        Some(DataClass::Internal),
        RequestSensitivity::Medium
    ));
    assert!(!data_class_admits(
        Some(DataClass::Internal),
        RequestSensitivity::High
    ));
    // sensitive 全收。
    assert!(data_class_admits(
        Some(DataClass::Sensitive),
        RequestSensitivity::High
    ));
}

#[test]
fn resolve_model_data_class_matrix() {
    use super::resolve_model_data_class;
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "cloud", "model": "cloud/x", "data_class": "public"},
            {"model_name": "edge", "model": "edge/y", "data_class": " Sensitive "},
            {"model_name": "internal-m", "model": "z/internal", "data_class": "INTERNAL"},
            {"model_name": "plain", "model": "plain/z"},
            {"model_name": "bad", "model": "bad/w", "data_class": "top-secret"},
            {"model_name": "num", "model": "num/v", "data_class": 3}
        ]
    });
    assert_eq!(
        resolve_model_data_class(&cfg, "cloud"),
        Some(super::DataClass::Public)
    );
    // 读取端宽容：trim + 大小写折叠（resolve_active_tier 同纪律）。
    assert_eq!(
        resolve_model_data_class(&cfg, "edge"),
        Some(super::DataClass::Sensitive)
    );
    assert_eq!(
        resolve_model_data_class(&cfg, "internal-m"),
        Some(super::DataClass::Internal)
    );
    // 缺席/未知值/非字符串 = None（不设限）。
    assert_eq!(resolve_model_data_class(&cfg, "plain"), None);
    assert_eq!(resolve_model_data_class(&cfg, "bad"), None);
    assert_eq!(resolve_model_data_class(&cfg, "num"), None);
    assert_eq!(resolve_model_data_class(&cfg, "absent"), None);
}

#[test]
fn resolve_model_region_matrix() {
    use super::resolve_model_region;
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "cn", "model": "a/cn", "region": "cn"},
            {"model_name": "spaced", "model": "b/x", "region": "  Local  "},
            {"model_name": "empty", "model": "c/y", "region": ""},
            {"model_name": "num", "model": "d/z", "region": 3},
            {"model_name": "unset", "model": "e/w"}
        ]
    });
    // 申报值 trim 后原样返回（大小写比对在闸内做，这里不折叠）。
    assert_eq!(resolve_model_region(&cfg, "cn"), Some("cn".to_string()));
    assert_eq!(
        resolve_model_region(&cfg, "spaced"),
        Some("Local".to_string())
    );
    // 空串 = 未申报；非字符串/缺席 = 未申报。
    assert_eq!(resolve_model_region(&cfg, "empty"), None);
    assert_eq!(resolve_model_region(&cfg, "num"), None);
    assert_eq!(resolve_model_region(&cfg, "unset"), None);
    assert_eq!(resolve_model_region(&cfg, "absent"), None);
}

#[test]
fn eligible_models_for_sensitivity_lists_qualifying_entries() {
    use super::{RequestSensitivity, eligible_models_for_sensitivity};
    let cfg = serde_json::json!({
        "model_list": [
            {"model_name": "pub-m", "model": "a/pub", "data_class": "public"},
            {"model_name": "int-m", "model": "b/int", "data_class": "internal"},
            {"model_name": "sen-m", "model": "c/sen", "data_class": "sensitive"},
            {"model_name": "unset-m", "model": "d/unset"}
        ]
    });
    assert_eq!(
        eligible_models_for_sensitivity(&cfg, RequestSensitivity::Low),
        vec!["a/pub", "b/int", "c/sen", "d/unset"]
    );
    assert_eq!(
        eligible_models_for_sensitivity(&cfg, RequestSensitivity::Medium),
        vec!["b/int", "c/sen", "d/unset"]
    );
    assert_eq!(
        eligible_models_for_sensitivity(&cfg, RequestSensitivity::High),
        vec!["c/sen", "d/unset"]
    );
    // 无 model_list = 空清单。
    assert!(
        eligible_models_for_sensitivity(&serde_json::json!({}), RequestSensitivity::High)
            .is_empty()
    );
}

// （BUG-20261210-015）：写入侧归一 normalize_data_class_write——与读取侧
// parse_data_class_field 同源值集；auto/空串/null = 清除；垃圾值 loud 拒绝
// （写入面显式意图；读取侧宽容落 None 是存量数据容忍，两侧行为不同向是
// 刻意的）。
#[test]
fn normalize_data_class_write_value_set() {
    use super::normalize_data_class_write;
    // 三值归一 canonical 小写（trim + 大小写折叠）。
    assert_eq!(
        normalize_data_class_write(&serde_json::json!("public")),
        Ok(Some("public".to_string()))
    );
    assert_eq!(
        normalize_data_class_write(&serde_json::json!("INTERNAL")),
        Ok(Some("internal".to_string()))
    );
    assert_eq!(
        normalize_data_class_write(&serde_json::json!(" Sensitive ")),
        Ok(Some("sensitive".to_string()))
    );
    // 清除语义。
    assert_eq!(
        normalize_data_class_write(&serde_json::json!("auto")),
        Ok(None)
    );
    assert_eq!(normalize_data_class_write(&serde_json::json!("")), Ok(None));
    assert_eq!(
        normalize_data_class_write(&serde_json::json!(null)),
        Ok(None)
    );
    // 垃圾值 loud 拒绝（写入面显式意图，不静默纠偏——否则 typo 把「设闸」
    // 钉成「放行」）。
    assert!(normalize_data_class_write(&serde_json::json!("top-secret")).is_err());
    assert!(normalize_data_class_write(&serde_json::json!(42)).is_err());
    assert!(normalize_data_class_write(&serde_json::json!(["sensitive"])).is_err());
}

// （BUG-20261210-015）：写入-读取闭环——归一落盘值必被路由闸读链采信
// （resolve_model_data_class + data_class_admits 同一 truth 源两向一致）。
#[test]
fn normalize_data_class_write_roundtrip_through_gate() {
    use super::{
        RequestSensitivity, data_class_admits, normalize_data_class_write, resolve_model_data_class,
    };
    for (raw, canonical, admits_high) in [
        (serde_json::json!("public"), "public", false),
        (serde_json::json!("INTERNAL"), "internal", false),
        (serde_json::json!(" Sensitive "), "sensitive", true),
    ] {
        let normalized = normalize_data_class_write(&serde_json::json!(raw))
            .unwrap_or_else(|e| panic!("raw {raw} should normalize: {e}"));
        assert_eq!(normalized, Some(canonical.to_string()));
        let cfg = serde_json::json!({
            "model_list": [{"model_name": "m", "model": "x/m", "data_class": canonical}]
        });
        let class = resolve_model_data_class(&cfg, "m");
        assert_eq!(
            data_class_admits(class, RequestSensitivity::High),
            admits_high,
            "落盘值 {canonical} 的路由闸判定应与声明一致"
        );
    }
}

// （BUG-20261210-015）：region 写入侧归一——自由文本 trim、空串/null 清除、
// 非字符串 loud 拒绝；落盘值与 resolve_model_region 读链两向一致。
#[test]
fn normalize_region_write_value_set() {
    use super::{normalize_region_write, resolve_model_region};
    assert_eq!(
        normalize_region_write(&serde_json::json!("cn")),
        Ok(Some("cn".to_string()))
    );
    assert_eq!(
        normalize_region_write(&serde_json::json!("  Local  ")),
        Ok(Some("Local".to_string()))
    );
    // 空串/null = 清除（移键）。
    assert_eq!(normalize_region_write(&serde_json::json!("")), Ok(None));
    assert_eq!(normalize_region_write(&serde_json::json!(null)), Ok(None));
    assert_eq!(normalize_region_write(&serde_json::json!("   ")), Ok(None));
    // 非字符串 loud 拒绝。
    assert!(normalize_region_write(&serde_json::json!(42)).is_err());
    assert!(normalize_region_write(&serde_json::json!(["cn"])).is_err());
    // 写入-读取闭环：归一落盘值原样被读链采信。
    let cfg = serde_json::json!({
        "model_list": [{"model_name": "m", "model": "x/m", "region": "Local"}]
    });
    assert_eq!(resolve_model_region(&cfg, "m"), Some("Local".to_string()));
}
