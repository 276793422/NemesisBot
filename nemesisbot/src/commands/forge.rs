//! Forge command - manage self-learning module.
//!
//! Mirrors Go command/forge.go with full lifecycle:
//! Status, Enable, Disable, Reflect, List, Evaluate, Export, Learning.

use crate::common;
use anyhow::Result;
use std::sync::Arc;

#[derive(clap::Subcommand)]
pub enum ForgeAction {
    /// Show forge status
    Status,
    /// Enable forge module
    Enable,
    /// Disable forge module
    Disable,
    /// Trigger manual reflection
    Reflect,
    /// List forge artifacts
    List {
        /// Artifact kind filter: all | skill | script | mcp（大小写不敏感）
        #[arg(long, default_value = "all")]
        r#type: String,
    },
    /// Evaluate a forge artifact
    Evaluate {
        /// Artifact ID
        id: String,
    },
    /// Export forge artifacts
    Export {
        /// Artifact ID to export (omit for all active artifacts)
        id: Option<String>,
        #[arg(long)]
        output: Option<String>,
        /// Export all artifacts (现实现与默认范围一致，CLI 兼容保留)
        #[arg(long)]
        all: bool,
    },
    /// Learning management
    Learning {
        #[command(subcommand)]
        action: Option<LearningAction>,
    },
    /// 学习对话（自学习铺路批次三：扫描→组包→四阶段对话→沉淀）
    Learn {
        #[command(subcommand)]
        action: LearnAction,
    },
    /// Run behavior regression tests for a skill (A 线回归网)
    Test {
        /// Skill name (directory under workspace/skills)
        name: String,
        /// Run a single test case (omit = all)
        #[arg(long)]
        test: Option<String>,
    },
    /// Extract failures from turn WAL into replay cases (C 线)
    ReplayExtract,
    /// List replay cases (pending / confirmed)
    ReplayList,
    /// Confirm pending replay cases into the regression set
    ReplayConfirm {
        /// Case name (omit = all pending)
        name: Option<String>,
    },
    /// Replay confirmed failure cases (重跑断言零错误)
    ReplayRun,
    /// Generate a micro-optimization candidate for a skill (D 线)
    Optimize {
        /// Skill name (directory under workspace/skills)
        name: String,
        /// Operator: reorder_constraints | add_example | clarify_constraints | inject_failure_case
        #[arg(long)]
        op: String,
        /// Parameter text (add_example / inject_failure_case)
        #[arg(long)]
        param: Option<String>,
    },
    /// Insight ledger management (自学习铺路批次一)
    Insights {
        #[command(subcommand)]
        action: InsightsAction,
    },
}

#[derive(clap::Subcommand)]
pub enum LearningAction {
    /// Show learning status
    Status,
    /// Enable learning loop
    Enable,
    /// Disable learning loop
    Disable,
    /// Show learning history
    History {
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
}

#[derive(clap::Subcommand)]
pub enum LearnAction {
    /// 手动触发一次学习对话（不受 learn.enabled 总闸约束——显式用户动
    /// 作即用户意志；该闸只管 cycle 自动周期）
    Run,
}

#[derive(clap::Subcommand)]
pub enum InsightsAction {
    /// List insight ledger entries
    List {
        /// Status filter: all | candidate | active | retired（大小写不敏感）
        #[arg(long, default_value = "all")]
        status: String,
    },
    /// Promote candidate → active（人工权威面）
    Promote {
        /// Entry ID (ins-...)
        id: String,
    },
    /// Veto entry → retired(vetoed)（同指纹再提案永久压制）
    Veto {
        /// Entry ID (ins-...)
        id: String,
    },
}

// ---------------------------------------------------------------------------
// Forge config helpers
// ---------------------------------------------------------------------------

// ── 死代码恢复区（用户指令：代码不得随便删，注释保留待讨论）
// ────────────────────────────────────────────────────────────────────────
// CFG-04 曾删以下三个 CLI-local helper（写死 `<forge>/forge.json` 且键名
// 与 runtime schema 不匹配，gateway 从不读取，属假姿态；现役实现 = 下方
// `runtime_forge_config_path` + `nemesis_forge::config` typed 读写）。注释
// 恢复保留；是否真删/或改造接线，待用户裁决。
//
// /// Default forge.json configuration.
// fn default_forge_config() -> serde_json::Value {
//     serde_json::json!({
//         "collect_interval_sec": 300,
//         "reflect_interval_sec": 3600,
//         "min_experiences": 5,
//         "llm_semantic_analysis": true,
//         "default_artifact_status": "draft",
//         "trace_collection": true,
//         "learning_enabled": false,
//         "learning": {
//             "min_pattern_frequency": 3,
//             "high_confidence_threshold": 0.8,
//             "max_auto_creates": 3,
//             "max_refine_rounds": 3,
//             "min_outcome_samples": 5,
//             "monitor_window_days": 7,
//             "degrade_threshold": -0.2,
//             "degrade_cooldown_days": 7,
//             "llm_budget_tokens": 8000
//         }
//     })
// }
//
// /// Load forge config from forge.json.
// fn load_forge_config(forge_dir: &std::path:Path) -> serde_json::Value {
//     let config_path = forge_dir.join("forge.json");
//     if config_path.exists()
//         && let Ok(data) = std::fs:read_to_string(&config_path)
//         && let Ok(cfg) = serde_json::from_str:<serde_json::Value>(&data)
//     {
//         return cfg;
//     }
//     default_forge_config()
// }
//
// /// Save forge config to forge.json.
// fn save_forge_config(forge_dir: &std::path:Path, cfg: &serde_json::Value) -> Result<> {
//     let _ = std::fs:create_dir_all(forge_dir);
//     let config_path = forge_dir.join("forge.json");
//     std::fs::write(
//         &config_path,
//         serde_json::to_string_pretty(cfg).unwrap_or_default(),
//     )?;
//     Ok()
// }
// ── 死代码恢复区结束 ────────────────────────────────────────────────────

/// Runtime forge config path（CFG-04：与 gateway / Dashboard 同一真相源
/// `<workspace>/config/config.forge.json`、typed `ForgeConfig`。原 CLI 写死
/// `<forge>/forge.json` 且键名与 runtime schema 不匹配，gateway 从不读取，
/// 属假姿态）。
fn runtime_forge_config_path(forge_dir: &std::path::Path) -> std::path::PathBuf {
    let workspace = forge_dir.parent().unwrap_or(forge_dir);
    nemesis_path::resolve_forge_config_path_in_workspace(workspace)
}

/// Load forge registry from registry.json.
///
/// peek 类防御读：缺失 = 空注册表；读/解析失败 = WARN 留痕后按空注册表
/// 继续（BUG-20261114-026 同族纪律，与 web handler `read_registry_artifacts`
/// 对齐）——损坏时按空注册表继续，status/list/evaluate 三个消费方
/// 会把损坏误判为「无制品」，WARN 是唯一痕迹。
fn load_registry(forge_dir: &std::path::Path) -> Vec<serde_json::Value> {
    let registry_path = forge_dir.join(nemesis_forge::MANUAL_REGISTRY_FILE);
    if !registry_path.exists() {
        return Vec::new();
    }
    let data = match std::fs::read_to_string(&registry_path) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(
                path = %registry_path.display(),
                error = %e,
                "[forge] registry.json 读取失败，按空注册表继续（status/list/evaluate 显示归零）"
            );
            return Vec::new();
        }
    };
    match serde_json::from_str::<Vec<serde_json::Value>>(&data) {
        Ok(arr) => arr,
        Err(e) => {
            tracing::warn!(
                path = %registry_path.display(),
                error = %e,
                "[forge] registry.json 解析失败（文件损坏），按空注册表继续（status/list/evaluate 显示归零）"
            );
            Vec::new()
        }
    }
}

/// `--type` 过滤与注册表 kind 值的大小写不敏感匹配。
///
/// registry.json 是 Artifact 的 serde 序列化产物，kind 键值域
/// `Skill`/`Script`/`Mcp`（PascalCase）；CLI 参数惯例是小写
/// （`forge list --type skill`），故比对（含 `all` 短路）统一大小写
/// 不敏感——`--type ALL` 与 `--type all` 语义一致。
fn kind_matches_filter(kind: Option<&str>, filter: &str) -> bool {
    if filter.eq_ignore_ascii_case("all") {
        return true;
    }
    kind.map(|k| k.eq_ignore_ascii_case(filter))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Command implementations
// ---------------------------------------------------------------------------

fn cmd_status(
    _home: &std::path::Path,
    cfg_path: &std::path::Path,
    forge_dir: &std::path::Path,
) -> Result<()> {
    println!("Forge Self-Learning Module");
    println!("==========================");

    // Check if forge is enabled in main config
    // BUG-20261206-085：经 resolver 取生效值（env 钉住 > 文件键）——裸读
    // raw 看不到 env 显式设置，显示与 gateway 运行态矛盾。
    let cfg = if cfg_path.exists() {
        let data = nemesis_utils::fsutil::read_config_string(cfg_path)?;
        Some(serde_json::from_str::<serde_json::Value>(&data)?)
    } else {
        None
    };
    let enabled = nemesis_config::resolve_forge_enabled_raw(cfg.as_ref());
    println!("  Enabled: {}", enabled);

    // Show forge config details（CFG-04：runtime 真相源 typed ForgeConfig，
    // 缺文件时 load 回默认值——展示值与 gateway 实际消费值同源）
    let forge_config_path = runtime_forge_config_path(forge_dir);
    let forge_cfg = nemesis_forge::config::load_forge_config(&forge_config_path);
    println!(
        "  Reflection interval: {}s",
        forge_cfg.reflection.interval_secs
    );
    println!(
        "  Min experiences: {}",
        forge_cfg.reflection.min_experiences
    );
    println!("  LLM semantic analysis: {}", forge_cfg.reflection.use_llm);
    println!(
        "  Default artifact status: {}",
        forge_cfg.artifacts.default_status
    );
    println!("  Trace collection: {}", forge_cfg.trace.enabled);

    // Learning status
    println!("  Learning enabled: {}", forge_cfg.learning.enabled);

    // Show directory status (7 dirs)
    println!();
    println!("  Directories:");
    for d in &[
        "experiences",
        "reflections",
        "skills",
        "scripts",
        "mcp",
        "traces",
        "learning",
    ] {
        let path = forge_dir.join(d);
        let exists = path.exists();
        let count = if exists {
            std::fs::read_dir(&path).map(|r| r.count()).unwrap_or(0)
        } else {
            0
        };
        println!("    {}: [{}] ({})", d, common::status_icon(exists), count);
    }

    // Show prompts dir
    let prompts_dir = forge_dir.join("prompts");
    println!(
        "    prompts: [{}]",
        common::status_icon(prompts_dir.exists())
    );

    // Show forge config file path（CFG-04：runtime 真相源路径）
    println!();
    if forge_config_path.exists() {
        println!("  Config: {}", forge_config_path.display());
    } else {
        println!("  Config: not created (using defaults)");
    }

    // Registry stats
    let registry = load_registry(forge_dir);
    println!("  Registry: {} artifact(s)", registry.len());
    if !registry.is_empty() {
        // Group by type
        let mut type_counts: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        let mut status_counts: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::new();
        for artifact in &registry {
            // Artifact serde 序列化键 = kind（值 Skill/Script/Mcp），非 Go 时代的 type
            let t = artifact
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            let s = artifact
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            *type_counts.entry(t).or_insert(0) += 1;
            *status_counts.entry(s).or_insert(0) += 1;
        }
        print!("    Types:");
        for (t, c) in &type_counts {
            print!(" {}={}", t, c);
        }
        println!();
        print!("    Status:");
        for (s, c) in &status_counts {
            print!(" {}={}", s, c);
        }
        println!();
    }

    Ok(())
}

/// 主 config.json 改写统一走原子写入。旧形态是裸 `fs::write` +
/// `to_string_pretty(&cfg).unwrap_or_default()`——序列化失败会被翻译成
/// 「写空串清空整个 config」，半截写则是截断 config（集群禁用级杀伤面，
/// BUG-251 同源）。Value 序列化实际不会失败，但失败路径不该是清空。
fn write_config_atomic(cfg_path: &std::path::Path, cfg: &serde_json::Value) -> Result<()> {
    let s = serde_json::to_string_pretty(cfg)?;
    nemesis_utils::write_file_atomic(&cfg_path.to_string_lossy(), s.as_bytes(), 0o600)
        .map_err(anyhow::Error::msg)
}

/// 总闸同步进 config.forge.json 的 `enabled` 键（BUG-20261205-021；WSAPI
/// forge.config_save 同契约：在则只翻 enabled，缺席则 default + 当前值建档）。
fn sync_forge_side_file_enabled(forge_dir: &std::path::Path, enabled: bool) -> Result<()> {
    let forge_config_path = runtime_forge_config_path(forge_dir);
    if forge_config_path.exists() {
        let data = nemesis_utils::fsutil::read_config_string(&forge_config_path)?;
        let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
        // 已在目标值 = 幂等不重写。
        if cfg.get("enabled").and_then(|v| v.as_bool()) == Some(enabled) {
            return Ok(());
        }
        // BUG-20261228-091：null 升格（044 口径），标量 loud 拒且不落盘
        // （此前静默跳过 mutate 原样写回返回 Ok=假成功）。
        if cfg.is_null() {
            cfg = serde_json::json!({});
        }
        let obj = cfg.as_object_mut().ok_or_else(|| {
            anyhow::anyhow!("config.forge.json 顶层不是 JSON 对象（写拒绝，文件未动）")
        })?;
        obj.insert("enabled".to_string(), serde_json::Value::Bool(enabled));
        let s = serde_json::to_string_pretty(&cfg)?;
        nemesis_utils::write_file_atomic(&forge_config_path.to_string_lossy(), s.as_bytes(), 0o600)
            .map_err(anyhow::Error::msg)?;
    } else {
        let mut default_config = nemesis_forge::config::ForgeConfig::default();
        default_config.enabled = enabled;
        nemesis_forge::config::save_forge_config(&forge_config_path, &default_config)?;
    }
    Ok(())
}

/// 主 config.json `forge.enabled` 写入内核（`cmd_enable` / `cmd_disable`
/// 共用；文件缺席 = 不写，保持旧行为）。BUG-20261228-089：顶层/段非对象
/// 此前静默跳过主写并照常打印 enabled/disabled（总闸假成功）。null = 空
/// 占位升格（044 口径）；其余非对象形状 loud 拒且不落盘。
fn set_main_config_forge_enabled(cfg_path: &std::path::Path, enabled: bool) -> Result<()> {
    if !cfg_path.exists() {
        return Ok(());
    }
    let data = nemesis_utils::fsutil::read_config_string(cfg_path)?;
    let mut cfg: serde_json::Value = serde_json::from_str(&data)?;
    if cfg.is_null() {
        cfg = serde_json::json!({});
    }
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("config.json 顶层不是 JSON 对象（写拒绝，文件未动）"))?;
    let slot = obj
        .entry("forge".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if slot.is_null() {
        *slot = serde_json::json!({});
    }
    let forge_obj = slot.as_object_mut().ok_or_else(|| {
        anyhow::anyhow!("config.json 的 forge 段不是 JSON 对象（写拒绝，文件未动）")
    })?;
    forge_obj.insert("enabled".to_string(), serde_json::Value::Bool(enabled));
    write_config_atomic(cfg_path, &cfg)
}

fn cmd_enable(cfg_path: &std::path::Path, forge_dir: &std::path::Path) -> Result<()> {
    // 主 config.json 总闸先行：形状不合法即拒（尚未建档/翻 side-file，
    // 零半截状态）。
    set_main_config_forge_enabled(cfg_path, true)?;

    // Create 7 forge directories + prompts
    for d in &[
        "experiences",
        "reflections",
        "skills",
        "scripts",
        "mcp",
        "traces",
        "learning",
    ] {
        let _ = std::fs::create_dir_all(forge_dir.join(d));
    }
    let _ = std::fs::create_dir_all(forge_dir.join("prompts"));

    // BUG-20261205-021：side-file 总闸同步单一入口。
    let forge_config_path = runtime_forge_config_path(forge_dir);
    sync_forge_side_file_enabled(forge_dir, true)?;

    // Create empty registry.json if not exists
    // BUG-20261221-025：种子落盘走原子写——半截 registry.json 被 !exists
    // 守卫永久钉死（此后永不重播种），Forge 直接带伤运行。
    let registry_path = forge_dir.join(nemesis_forge::MANUAL_REGISTRY_FILE);
    if !registry_path.exists() {
        nemesis_utils::write_file_atomic(&registry_path.to_string_lossy(), b"[]", 0o600)
            .map_err(anyhow::Error::msg)?;
    }

    println!("Forge module enabled.");
    println!("  Created 7 workspace directories + prompts");
    println!("  Configuration: {}", forge_config_path.display());
    println!("  Restart gateway to apply.");
    Ok(())
}

fn cmd_disable(cfg_path: &std::path::Path, forge_dir: &std::path::Path) -> Result<()> {
    set_main_config_forge_enabled(cfg_path, false)?;
    // BUG-20261205-021：side-file 总闸同步（缺席时建 default+false 档）。
    sync_forge_side_file_enabled(forge_dir, false)?;
    println!("Forge module disabled. Restart gateway to apply.");
    Ok(())
}

/// forge 总闸前置裁决（`cmd_reflect` / `cmd_learn_run` 同款闸）：config.json
/// 可读 → 生效值（env 钉住 > 文件键，BUG-20261206-085——闸与 gateway 运行态
/// 的 `Forge::is_enabled` 同源）；文件缺席/读失败 → 旧形态不设闸，仅 env
/// 显式钉关时拦（env 是部署意志，不依赖文件可读）。
fn master_switch_allows(cfg_path: &std::path::Path) -> bool {
    let cfg = cfg_path
        .exists()
        .then(|| nemesis_utils::fsutil::read_config_string(cfg_path).ok())
        .flatten()
        .and_then(|d| serde_json::from_str::<serde_json::Value>(&d).ok());
    match cfg {
        Some(ref c) => nemesis_config::resolve_forge_enabled_raw(Some(c)),
        None => nemesis_config::env_forge_enabled().unwrap_or(true),
    }
}

fn cmd_reflect(
    home: &std::path::Path,
    cfg_path: &std::path::Path,
    forge_dir: &std::path::Path,
) -> Result<()> {
    // Check if forge is enabled in main config
    if !master_switch_allows(cfg_path) {
        println!("Forge module is not enabled. Run 'nemesisbot forge enable' first.");
        return Ok(());
    }

    println!("Triggering manual reflection...");

    // Check forge directory exists
    if !forge_dir.exists() {
        // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
        anyhow::bail!("Forge workspace not initialized. Run 'nemesisbot forge enable' first.");
    }

    // Check if experiences exist
    let exp_dir = forge_dir.join("experiences");
    let exp_count = if exp_dir.exists() {
        std::fs::read_dir(&exp_dir).map(|r| r.count()).unwrap_or(0)
    } else {
        0
    };

    if exp_count == 0 {
        println!("  No experiences collected yet.");
        println!("  Experiences are collected during gateway operation.");
        println!("  Start the gateway and interact with the bot to generate experiences.");
        return Ok(());
    }

    println!("  Found {} experience file(s) to reflect on.", exp_count);
    println!();

    // Create a real Forge instance（forge 配置读 workspace/config/config.forge.json，
    // 与 WSAPI load_forge_config 同源）。
    let workspace = forge_dir.parent().unwrap_or(forge_dir).to_path_buf();
    let forge_cfg = nemesis_forge::config::load_forge_config(
        &workspace.join("config").join("config.forge.json"),
    );
    let use_llm = forge_cfg.reflection.use_llm;
    let exp_limit = forge_cfg.collection.max_experiences.max(1);
    let mut forge = nemesis_forge::forge::Forge::new(forge_cfg, workspace.clone());
    // F- 同款：注册表先从盘回载再消费——Registry::new 是空内存注册表，
    // 不回载则 find_by_name 去重失效、add 会往 registry.json 追加同 id
    // 重复条目（CLI 每次新起进程必踩；gateway 路径 ctx.rs 启动即 load）。
    // (BUG-20261114-026) 加载失败 loud——load 缺失=Ok，Err 只会来自真损坏；
    // 静默吞掉 = 按空注册表继续，去重失效 + 反思空列表双盲，零痕迹。
    // （web 手动反思 handler 同族纪律先例。）
    if let Err(e) = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(forge.registry().load())
    }) {
        tracing::warn!(
            error = %e,
            "[forge] CLI 反思前 registry.json 加载失败，按空注册表继续（既有 artifacts 不可见，去重失效）"
        );
    }

    // Initialize a real Reflector with the reflections directory
    let reflect_dir = forge_dir.join("reflections");
    let reflector = nemesis_forge::reflector::Reflector::with_reflections_dir(reflect_dir.clone());
    // LLM 语义分析接线（重放通道）：ChainJudgeCaller 每次调用
    // 现场解析杂务链（judge_model → small_model → 主模型），CLI 无网关也能
    // 跑反思——此前 CLI 路径只出统计报表，LLM 洞察只在网关 6h 循环里发生。
    if use_llm {
        reflector.set_provider(Arc::new(
            crate::forge::forge_test_runner::ChainJudgeCaller::new(
                home.to_path_buf(),
                workspace.clone(),
            ),
        ));
    }
    forge.init_reflector(reflector);

    // Read RAW experiences from the experience store（改读
    // 原始经验并保留输入/输出摘要——聚合路径把摘要清空，LLM 蒸馏拿到的
    // 只是频次骨架，程序性知识无从谈起；时序摘要本身就是蒸馏的原材料）。
    let store = nemesis_forge::experience_store::ExperienceStore::from_forge_dir(forge_dir);
    let experiences = match tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(store.read_recent(exp_limit))
    }) {
        Ok(exps) if !exps.is_empty() => exps,
        Ok(_) => {
            println!("  No experiences loaded. Nothing to reflect on.");
            return Ok(());
        }
        Err(e) => {
            println!("  Failed to read experiences: {}", e);
            return Ok(());
        }
    };

    println!("  Loaded {} raw experience(s).", experiences.len());

    // Run the real reflector（Stages 1-4 统计 + use_llm 时 LLM 语义分析）
    // A1（缺陷整改批次 2026-11-14）：CLI 反思同样喂 TraceStore 真轨迹
    //（与网关 run_reflection_cycle 同源）——读失败 = 诚实降级空轨迹，
    // 报告无 Trace 段，不阻塞反思。
    let report = tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            let traces = match nemesis_forge::trace_store::TraceStore::new(forge_dir.join("traces"))
                .read_all()
                .await
            {
                Ok(events) => nemesis_forge::monitor::build_conversation_traces(&events),
                Err(e) => {
                    tracing::warn!(error = %e, "[Forge] Failed to read traces for CLI reflection");
                    Vec::new()
                }
            };
            // A4：period 标签与网关反思循环同源（单一真相源
            // compute_reflection_period）——CLI 反思报告的 Period 行
            // 反映实际数据窗口，不再硬编码 "today"。
            let period =
                nemesis_forge::reflector::Reflector::compute_reflection_period(&experiences);
            let mut report = if use_llm {
                forge
                    .reflector()
                    .expect("reflector initialized above")
                    .reflect_with_llm(
                        &experiences,
                        &traces,
                        // 与网关反思循环同源（BUG 批次 2026-11-15）：带全量
                        // artifacts = 手动库 ∪ 学习闭环库按 id 去重，LLM 看到
                        // 已部署技能不重复提名（注册表已从盘回载）。
                        &forge.merged_artifacts_for_reflection(),
                        None,
                        &period,
                        "all",
                        Some(nemesis_forge::reflector_llm::AUX_FORGE_MAX_TOKENS),
                        // 批 D：空切片 = CLI 反思不消费 lesson 队列/veto 注记
                        //（消费面唯一 = 网关周期反思循环，与 Dashboard 手动
                        // 反思同一纪律）。
                        &[],
                        &[],
                    )
                    .await
            } else {
                forge
                    .reflector()
                    .expect("reflector initialized above")
                    .reflect(&experiences, &traces, None, &period, "all", &[], &[])
            };
            // 学习闭环状态入报告（与网关同源；CLI 侧用运行时原子旗标
            // ——runtime enable/disable 热切后 config 值会说谎）。
            report.learning_enabled = Some(forge.is_learning_enabled());
            report
        })
    });

    // Write the reflection report to disk
    let reflector_ref = forge.reflector().expect("reflector initialized above");
    match reflector_ref.write_report(&report) {
        Ok(path) => {
            println!("  Reflection report saved: {}", path.display());
        }
        Err(e) => {
            println!("  Warning: Failed to write report file: {}", e);
        }
    }

    // Output real results
    println!();
    println!("  Reflection Results:");
    println!("    Date: {}", report.date);
    println!("    Period: {}", report.period);
    // A5：学习闭环开关状态入 stdout 摘要（与报告文件同源注入；CLI
    // 用户的第一眼——关着的学习开关不可见是「51 天零工件」审计教训）。
    if let Some(enabled) = report.learning_enabled {
        println!(
            "    Learning loop: {}",
            if enabled { "enabled" } else { "disabled" }
        );
    }
    println!("    Total records: {}", report.stats.total_records);
    println!("    Unique patterns: {}", report.stats.unique_patterns);
    println!(
        "    Avg success rate: {:.1}%",
        report.stats.avg_success_rate * 100.0
    );

    if !report.stats.top_patterns.is_empty() {
        println!();
        println!("    Top patterns:");
        for p in report.stats.top_patterns.iter().take(5) {
            println!(
                "      {} - {} uses, {:.0}% success",
                p.tool_name,
                p.count,
                p.success_rate * 100.0
            );
        }
    }

    if !report.stats.low_success.is_empty() {
        println!();
        println!("    Low success patterns:");
        for p in &report.stats.low_success {
            println!(
                "      {} - {:.0}% success over {} calls",
                p.tool_name,
                p.success_rate * 100.0,
                p.count
            );
        }
    }

    if let Some(ref trace_stats) = report.trace_stats {
        println!();
        println!("    Trace analysis:");
        println!("      Total traces: {}", trace_stats.total_traces);
        if trace_stats.traces_with_rounds < trace_stats.total_traces {
            println!(
                "      Traces with rounds: {}/{}",
                trace_stats.traces_with_rounds, trace_stats.total_traces
            );
        }
        if trace_stats.traces_with_rounds > 0 {
            println!("      Avg rounds: {:.1}", trace_stats.avg_rounds);
            println!(
                "      Avg tool calls per round: {:.2}",
                trace_stats.avg_tool_calls_per_round
            );
        } else {
            println!("      Round data insufficient (no llm_turn events)");
        }
        println!("      Avg duration: {}ms", trace_stats.avg_duration_ms);
    }

    Ok(())
}

fn cmd_list(forge_dir: &std::path::Path, r#type: &str) -> Result<()> {
    println!("  Forge Artifacts");
    println!("  ===============");

    let registry = load_registry(forge_dir);

    if !registry.is_empty() {
        // Use registry for formatted output (matches Go behavior)
        let filtered: Vec<_> = registry
            .iter()
            .filter(|a| kind_matches_filter(a.get("kind").and_then(|v| v.as_str()), r#type))
            .collect();

        if filtered.is_empty() {
            println!("  (no artifacts matching type '{}')", r#type);
        } else {
            for artifact in &filtered {
                let id = artifact.get("id").and_then(|v| v.as_str()).unwrap_or("?");
                let t = artifact.get("kind").and_then(|v| v.as_str()).unwrap_or("?");
                let name = artifact.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                let version = artifact
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("-");
                let status = artifact
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("?");
                println!("  ID: {}", id);
                println!("    Type: {}", t);
                println!("    Name: {}", name);
                println!("    Version: {}", version);
                println!("    Status: {}", status);
            }
            println!();
            println!("  Total: {} artifact(s)", filtered.len());
        }
    } else {
        // Fallback: scan directories for files
        // CLI 参数取 kind 值（skill/script/mcp，大小写不敏感）；落盘目录名
        // 是复数形态（skills/scripts/mcp），映射后扫描，未知值原样透传诚实
        // 显示「directory not found」
        // （lowered 与 dirs_to_check 同作用域——借用存活期对齐）
        let lowered = r#type.to_ascii_lowercase();
        let dirs_to_check: Vec<&str> = if r#type == "all" {
            vec!["skills", "scripts", "mcp"]
        } else {
            vec![match lowered.as_str() {
                "skill" | "skills" => "skills",
                "script" | "scripts" => "scripts",
                "mcp" => "mcp",
                other => other,
            }]
        };
        for d in &dirs_to_check {
            let path = forge_dir.join(d);
            println!("  {}:", d);
            if path.exists() {
                // read_dir 纪律同款（plugin trust-list 先例）：目录枚举序是
                // 平台实现细节（NTFS 字典序 vs ext4 哈希序），列表展示显式
                // 排序跨平台稳定。
                let mut entries: Vec<_> =
                    std::fs::read_dir(&path)?.filter_map(|e| e.ok()).collect();
                entries.sort_by_key(|e| e.file_name());
                if entries.is_empty() {
                    println!("    (none)");
                } else {
                    for entry in entries {
                        println!("    - {}", entry.file_name().to_string_lossy());
                    }
                }
            } else {
                println!("    (directory not found)");
            }
        }
    }
    Ok(())
}

fn cmd_evaluate(forge_dir: &std::path::Path, id: &str) -> Result<()> {
    println!("Evaluating artifact: {}", id);

    let registry = load_registry(forge_dir);
    let artifact = registry
        .iter()
        .find(|a| a.get("id").and_then(|v| v.as_str()) == Some(id));

    if let Some(artifact) = artifact {
        println!(
            "  Name: {}",
            artifact.get("name").and_then(|v| v.as_str()).unwrap_or("?")
        );
        println!(
            "  Type: {}",
            artifact.get("kind").and_then(|v| v.as_str()).unwrap_or("?")
        );
        println!(
            "  Version: {}",
            artifact
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("?")
        );
        println!(
            "  Status: {}",
            artifact
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("?")
        );

        // Artifact 真实字段 = success_rate（0.0~1.0 聚合成功率）；旧代码读
        // `score`——字段不存在，该行此前永不显示
        if let Some(rate) = artifact.get("success_rate").and_then(|v| v.as_f64()) {
            println!("  Success rate: {:.1}%", rate * 100.0);
        }
        if let Some(usage) = artifact.get("usage_count").and_then(|v| v.as_u64()) {
            println!("  Usage count: {}", usage);
        }
        println!();
        println!("  Note: Full evaluation requires running gateway with LLM access.");
    } else {
        println!("  Artifact '{}' not found in registry.", id);
    }
    Ok(())
}

fn cmd_export(
    forge_dir: &std::path::Path,
    output: Option<&str>,
    // CLI 兼容保留：当前 Exporter::export_all 无按激活状态过滤的能力，
    // --all 与默认范围一致；待 exporter 支持后在这里接线。
    _export_all: bool,
    artifact_id: Option<&str>,
) -> Result<()> {
    if !forge_dir.exists() {
        println!("  Forge workspace not initialized. Run 'nemesisbot forge enable' first.");
        return Ok(());
    }

    let workspace = forge_dir.parent().unwrap_or(forge_dir).to_path_buf();

    // Determine target directory: workspace/forge/exports/ (matching Go)
    let target_dir = match output {
        Some(path) if std::path::Path::new(path).is_absolute() => std::path::PathBuf::from(path),
        _ => forge_dir.join("exports"),
    };

    // Create a registry with the forge dir's registry.json and load from disk
    let registry = std::sync::Arc::new(nemesis_forge::registry::Registry::new(
        nemesis_forge::types::RegistryConfig {
            index_path: forge_dir
                .join(nemesis_forge::MANUAL_REGISTRY_FILE)
                .to_string_lossy()
                .to_string(),
        },
    ));

    // Load registry from disk (async)
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(registry.load()))
        .map_err(|e| anyhow::anyhow!("Failed to load registry: {}", e))?;

    // Check if registry has any artifacts
    let all_artifacts = registry.list(None, None);
    if all_artifacts.is_empty() {
        println!("  No artifacts in registry. Nothing to export.");
        return Ok(());
    }

    // Create a real Exporter with the registry
    let export_config =
        nemesis_forge::exporter::ExportConfig::with_registry(&workspace, registry.clone());
    let exporter = nemesis_forge::exporter::Exporter::new(export_config);

    if let Some(id) = artifact_id {
        // Export a specific artifact
        println!("Exporting artifact: {}", id);

        let artifact = match registry.get(id) {
            Some(a) => a,
            None => {
                println!("  Artifact '{}' not found in registry.", id);
                return Ok(());
            }
        };

        let export_dir = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current()
                .block_on(exporter.export_artifact(&artifact, &target_dir))
        })
        .map_err(|e| anyhow::anyhow!("Export failed: {}", e))?;

        println!("  Artifact exported to: {}", export_dir.display());
    } else {
        // Export all artifacts（注意：当前 Exporter::export_all 无 scope 参数，
        // --all 与默认范围一致 —— 文案如实反映，不得虚构二者差异）
        println!("Exporting artifacts...");

        let count = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(exporter.export_all(&target_dir))
        })
        .map_err(|e| anyhow::anyhow!("Export failed: {}", e))?;

        if count == 0 {
            println!("  No artifacts to export.");
        } else {
            println!(
                "  Exported {} artifact(s) to: {}",
                count,
                target_dir.display()
            );
        }
    }

    Ok(())
}

fn cmd_learning_status(forge_dir: &std::path::Path) -> Result<()> {
    println!("Learning Loop Status");
    println!("====================");

    // CFG-04：typed ForgeConfig（learning/learn 段必有），明细始终展示。
    let forge_cfg = nemesis_forge::config::load_forge_config(&runtime_forge_config_path(forge_dir));
    println!("  Enabled: {}", forge_cfg.learning.enabled);

    println!();
    println!("  Configuration:");
    println!(
        "    Min Pattern Frequency: {}",
        forge_cfg.learning.min_pattern_frequency
    );
    println!(
        "    Min Outcome Samples: {}",
        forge_cfg.learning.min_outcome_samples
    );
    println!(
        "    Monitor Window (days): {}",
        forge_cfg.learning.monitor_window_days
    );
    println!(
        "    Degrade Threshold: {}",
        forge_cfg.learning.degrade_threshold
    );
    println!(
        "    Degrade Cooldown (days): {}",
        forge_cfg.learning.degradation_cooldown_days
    );

    // 学习对话（自学习铺路批次三：学什么/学成什么形态归对话引擎）。
    println!();
    println!(
        "  Learn Dialogue: {}（budget {} tokens/call）",
        if forge_cfg.learn.enabled {
            "enabled"
        } else {
            "disabled"
        },
        forge_cfg.learn.budget_tokens
    );

    println!();
    println!("  Trace Collection: {}", forge_cfg.trace.enabled);

    Ok(())
}

/// `forge learn run`——手动触发一次学习对话（自学习铺路批次三）。显式用
/// 户动作即用户意志：不受 learn.enabled 总闸约束（该闸只管 cycle 自动周
/// 期）。caller = ChainLearnCaller 每阶段现场解析回落链（CLI 无网关也能
/// 跑）；estop 槽 CLI 进程不持（estop 是 gateway 运行态，CLI 侧恒 false，
/// 与 cmd_test/reflect 同边界）。
async fn cmd_learn_run(home: &std::path::Path, forge_dir: &std::path::Path) -> Result<()> {
    // forge 总闸检查（与 cmd_reflect 同款）。
    let cfg_path = crate::common::config_path(home);
    if !master_switch_allows(&cfg_path) {
        println!("Forge module is not enabled. Run 'nemesisbot forge enable' first.");
        return Ok(());
    }
    if !forge_dir.exists() {
        // BUG-20261205-059：自称 Error 却 Ok(())=退码假成功。
        anyhow::bail!("Forge workspace not initialized. Run 'nemesisbot forge enable' first.");
    }

    let workspace = forge_dir.parent().unwrap_or(forge_dir).to_path_buf();
    let forge_cfg = nemesis_forge::config::load_forge_config(
        &workspace.join("config").join("config.forge.json"),
    );
    let forge = nemesis_forge::forge::Forge::new(forge_cfg, workspace.clone());
    forge.set_learn_caller(Arc::new(
        crate::forge::forge_test_runner::ChainLearnCaller::new(
            home.to_path_buf(),
            workspace.clone(),
        ),
    ));
    forge.set_learn_estop_check(Arc::new(|| false));

    println!("▶ 触发学习对话（扫描 → 证据包 → 四阶段对话）...");
    match forge.run_learn_dialogue("manual").await {
        Ok(outcome) => {
            match outcome.empty_reason.as_deref() {
                Some(reason) => {
                    println!("○ 没有值得学的：{reason}");
                }
                None => {
                    println!("✓ 对话完成（{}/4 阶段）", outcome.phases_completed);
                    if !outcome.insights.is_empty() {
                        println!("  洞察沉淀（candidate 态，复现或人工 promote 转 active）：");
                        for i in &outcome.insights {
                            println!("    - [{}] {}", i.id, i.statement);
                        }
                    }
                    if !outcome.skills.is_empty() {
                        println!(
                            "  skill 草稿（批次三随留痕交付，不落 workspace；批次四装前 tests 闸）："
                        );
                        for s in &outcome.skills {
                            println!(
                                "    - {}（tests 段：{}）",
                                s.slug,
                                if s.has_tests {
                                    "合法"
                                } else {
                                    "缺失/非法"
                                }
                            );
                        }
                    }
                    if !outcome.retired.is_empty() {
                        println!("  supersede 退役：{}", outcome.retired.join(", "));
                    }
                }
            }
            if !outcome.dropped.is_empty() {
                println!("  诚实丢弃（{} 条）：", outcome.dropped.len());
                for d in &outcome.dropped {
                    println!("    - {d}");
                }
            }
            if outcome.truncated {
                println!("  ⚠ 证据包超预算截断（truncated=true）");
            }
            // 留痕目录（trace = <forge>/learn/<ts>_manual/）。
            let learn_root = forge_dir.join("learn");
            if learn_root.exists()
                && let Ok(entries) = std::fs::read_dir(&learn_root)
            {
                let mut dirs: Vec<_> = entries
                    .filter_map(std::result::Result::ok)
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                dirs.sort();
                if let Some(latest) = dirs.last() {
                    println!("  留痕：{}", latest.display());
                }
            }
        }
        Err(e) => {
            println!("✗ 学习对话失败：{e}");
        }
    }
    Ok(())
}

fn cmd_learning_enable(forge_dir: &std::path::Path) -> Result<()> {
    println!("Enabling learning loop...");

    // CFG-04：typed read-modify-write，与 gateway 同一真相源。
    let config_path = runtime_forge_config_path(forge_dir);
    let mut cfg = nemesis_forge::config::load_forge_config(&config_path);
    cfg.learning.enabled = true;
    // Auto-enable trace collection when learning is enabled
    cfg.trace.enabled = true;

    // Ensure learning directory exists
    let _ = std::fs::create_dir_all(forge_dir.join("learning"));
    let _ = std::fs::create_dir_all(forge_dir.join("traces"));

    nemesis_forge::config::save_forge_config(&config_path, &cfg)?;
    println!("Learning loop enabled.");
    println!("  Trace collection: auto-enabled");
    println!(
        "  Learning directory: {}",
        forge_dir.join("learning").display()
    );
    println!("  Restart gateway to apply.");
    Ok(())
}

fn cmd_learning_disable(forge_dir: &std::path::Path) -> Result<()> {
    println!("Disabling learning loop...");

    let config_path = runtime_forge_config_path(forge_dir);
    let mut cfg = nemesis_forge::config::load_forge_config(&config_path);
    cfg.learning.enabled = false;

    nemesis_forge::config::save_forge_config(&config_path, &cfg)?;
    println!("Learning loop disabled.");
    Ok(())
}

/// 学习周期读取（真相源 CycleStore 月目录 JSONL；按 started_at 升序——
/// read_dir 顺序是平台实现细节）。独立成函数供测试断言排序/计数，
/// 旧实现读的 learning/learning_cycles.jsonl 无生产写入方（幻影路径）。
///
/// BUG-20261118-167：started_at 是带本地 offset 的 RFC3339 字符串
/// （cycle_store 写入），跨 DST 切换 / 系统时区变更后同批数据混存不同
/// offset 形态——裸字符串字典序按钟面数字排与真实时刻序不一致
/// （"09:00+09:00"=00:00Z 早于 "08:30+08:00"=00:30Z，字面序却排其后），
/// CLI learning history 列表乱序。改用 forge 的单一真相源
/// `rfc3339_order`（解析后按 UTC 时刻比较；同族先例
/// BUG-20261118-140 cycle_store::load_latest_cycle）。
fn learning_history_cycles(
    forge_dir: &std::path::Path,
) -> Result<Vec<nemesis_types::forge::LearningCycle>> {
    let mut cycles =
        block_on_async(nemesis_forge::cycle_store::CycleStore::new(forge_dir).read_all())
            .map_err(anyhow::Error::msg)?;
    cycles.sort_by(|a, b| nemesis_forge::pattern::rfc3339_order(&a.started_at, &b.started_at));
    Ok(cycles)
}

fn cmd_learning_history(forge_dir: &std::path::Path, limit: usize) -> Result<()> {
    println!("Learning History (last {} cycles)", limit);
    println!("==================================");

    let cycles = learning_history_cycles(forge_dir)?;
    if cycles.is_empty() {
        println!("  No learning history found.");
        return Ok(());
    }
    let total = cycles.len();
    for cycle in cycles.iter().rev().take(limit) {
        println!(
            "  [{}] {} patterns={} actions={} status={:?}",
            cycle.started_at, cycle.id, cycle.patterns_found, cycle.actions_taken, cycle.status
        );
    }
    println!();
    println!("  Total cycles: {total}");
    Ok(())
}

// ---------------------------------------------------------------------------
// Main dispatch
// ---------------------------------------------------------------------------

pub fn run(action: ForgeAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);
    let cfg_path = common::config_path(&home);
    let forge_dir = common::workspace_path(&home).join("forge");

    match action {
        ForgeAction::Status => cmd_status(&home, &cfg_path, &forge_dir)?,
        ForgeAction::Enable => cmd_enable(&cfg_path, &forge_dir)?,
        ForgeAction::Disable => cmd_disable(&cfg_path, &forge_dir)?,
        ForgeAction::Reflect => cmd_reflect(&home, &cfg_path, &forge_dir)?,
        ForgeAction::List { r#type } => cmd_list(&forge_dir, &r#type)?,
        ForgeAction::Evaluate { id } => cmd_evaluate(&forge_dir, &id)?,
        ForgeAction::Export { id, output, all } => {
            let effective_output = output
                .or_else(|| id.clone())
                .unwrap_or_else(|| "forge_export.json".to_string());
            cmd_export(&forge_dir, Some(&effective_output), all, id.as_deref())?
        }
        ForgeAction::ReplayExtract => {
            let workspace = common::workspace_path(&home);
            let recs =
                nemesis_forge::replay::extract_failures(&workspace).map_err(anyhow::Error::msg)?;
            let cases: Vec<_> = recs
                .iter()
                .map(nemesis_forge::replay::to_test_case)
                .collect();
            let auto = forge_replay_auto_ingest(&home);
            let (dest, total) = nemesis_forge::replay::ingest(&workspace, &cases, auto)
                .map_err(anyhow::Error::msg)?;
            println!(
                "▶ 提取 {} 条失败记录 → {}（当前共 {} 条）",
                cases.len(),
                dest,
                total
            );
        }
        ForgeAction::ReplayList => {
            let workspace = common::workspace_path(&home);
            let (pending, confirmed) =
                nemesis_forge::replay::list(&workspace).map_err(anyhow::Error::msg)?;
            println!("pending ({}):", pending.len());
            for n in &pending {
                println!("  - {n}");
            }
            println!("confirmed ({}):", confirmed.len());
            for n in &confirmed {
                println!("  - {n}");
            }
        }
        ForgeAction::ReplayConfirm { name } => {
            let workspace = common::workspace_path(&home);
            let n = nemesis_forge::replay::confirm(&workspace, name.as_deref())
                .map_err(anyhow::Error::msg)?;
            println!("✓ confirmed {n} case(s)");
        }
        ForgeAction::ReplayRun => {
            let home_path = home.clone();
            let workspace = common::workspace_path(&home);
            let results = block_on_async(crate::forge::forge_test_runner::run_replay_all(
                &home_path, &workspace,
            ))
            .map_err(anyhow::Error::msg)?;
            let mut failed = 0usize;
            for (name, ok, failures) in &results {
                if *ok {
                    println!("  ✓ {name}");
                } else {
                    failed += 1;
                    println!("  ✗ {name}: {}", failures.join("; "));
                }
            }
            println!("结果: {}/{} passed", results.len() - failed, results.len());
            if failed > 0 {
                anyhow::bail!("replay regression failed: {failed} case(s)");
            }
        }
        ForgeAction::Optimize { name, op, param } => {
            // name 围栏：`forge test` 同款穿越/盘符面，统一定义。
            nemesis_forge::forge::valid_skill_dir_name(&name).map_err(anyhow::Error::msg)?;
            let workspace = common::workspace_path(&home);
            let skill_md = workspace.join("skills").join(&name).join("SKILL.md");
            let content = std::fs::read_to_string(&skill_md)
                .map_err(|e| anyhow::anyhow!("read {}: {e}", skill_md.display()))?;
            let operator = nemesis_forge::optimize::Operator::parse(&op)
                .ok_or_else(|| anyhow::anyhow!("unknown operator '{op}'"))?;
            // D 线 token 预算（forge.optimize.budget_tokens，缺省 2000）。
            let budget = forge_optimize_budget(&home);
            let candidate =
                nemesis_forge::optimize::apply(operator, &content, param.as_deref(), budget)
                    .map_err(anyhow::Error::msg)?;
            // 闸：候选必须过行为回归（带 tests 时；judge 层走回落链——与
            // pipeline 部署闸同语义：声明了就评，无 caller = fail-closed）。
            block_on_async(async {
                // 进程内装配 pipeline 过闸：复用 agent loop 链的执行器。
                use nemesis_forge::skill_tests::SkillTestRunner as _;
                let runner = crate::forge::forge_test_runner::BotSkillTestRunner::new(home.clone());
                let spec = nemesis_forge::skill_tests::parse_skill_tests(&candidate.content)
                    .map_err(anyhow::Error::msg)?;
                if let Some(spec) = spec {
                    // S8：CLI 进程不持 gateway data_store → None = judge
                    // 调用不落 aux 账本（对齐 branch_summary CLI 边界）。
                    let caller = nemesis_web::handlers::forge::resolve_judge_caller(
                        &home.to_string_lossy(),
                        &workspace.to_string_lossy(),
                        None,
                    )
                    .map_err(anyhow::Error::msg)?;
                    let threshold = forge_judge_threshold(&home);
                    for case in &spec.tests {
                        let transcript = runner
                            .run_case(&candidate.content, case)
                            .await
                            .map_err(anyhow::Error::msg)?;
                        let r = nemesis_forge::skill_tests::evaluate_case_full(
                            case,
                            &transcript,
                            caller.clone(),
                            threshold,
                        )
                        .await;
                        if !r.passed {
                            anyhow::bail!(
                                "candidate failed behavior tests: {}",
                                r.failures.join("; ")
                            );
                        }
                    }
                }
                Ok::<(), anyhow::Error>(())
            })?;
            let out_dir = common::workspace_path(&home).join("forge").join("optimize");
            std::fs::create_dir_all(&out_dir)?;
            let out = out_dir.join(format!("{name}-{}.md", op));
            std::fs::write(&out, &candidate.content)?;
            println!("✓ 候选已生成（回归闸通过）: {}", out.display());
            println!("  摘要: {}", candidate.summary);
            println!("  应用：人工确认后以候选内容覆盖 skill 的 SKILL.md");
        }
        ForgeAction::Test { name, test } => {
            block_on_async(cmd_test(&home, &name, test.as_deref()))?
        }
        ForgeAction::Learning { action } => match action {
            None => cmd_learning_status(&forge_dir)?,
            Some(LearningAction::Status) => cmd_learning_status(&forge_dir)?,
            Some(LearningAction::Enable) => cmd_learning_enable(&forge_dir)?,
            Some(LearningAction::Disable) => cmd_learning_disable(&forge_dir)?,
            Some(LearningAction::History { limit }) => cmd_learning_history(&forge_dir, limit)?,
        },
        ForgeAction::Learn { action } => match action {
            LearnAction::Run => block_on_async(cmd_learn_run(&home, &forge_dir))?,
        },
        ForgeAction::Insights { action } => cmd_insights(&home, action)?,
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Insights ledger（自学习铺路批次一，2026-11-24）
// ---------------------------------------------------------------------------

/// `forge insights`——洞察台账治理面（list/promote/veto）。store 是路径
/// 视图按调用现构造（RMW 由 forge 侧模块级全局写锁串行，与注入闭包/
/// WSAPI 的实例互不冲突）。
fn cmd_insights(home: &std::path::Path, action: InsightsAction) -> Result<()> {
    let workspace = common::workspace_path(home);
    let store = nemesis_forge::insights::InsightStore::new(&workspace);
    match action {
        InsightsAction::List { status } => {
            let filter =
                nemesis_forge::insights::parse_status(&status).map_err(anyhow::Error::msg)?;
            let entries = store.list(filter).map_err(anyhow::Error::msg)?;
            println!(
                "▶ 洞察台账（{} 条；过滤 {}）：{}",
                entries.len(),
                status,
                store.path().display()
            );
            for e in &entries {
                println!(
                    "  {}  [{:>8}]  src={:<8}  occ={:<2}  conf={:.2}  [{}] {}  {{{}}}",
                    e.id,
                    format!("{:?}", e.status).to_lowercase(),
                    format!("{:?}", e.source).to_lowercase(),
                    e.occurrences,
                    e.confidence,
                    e.category,
                    e.statement,
                    // 场景（洞察页与场景拆分 2026-11-24）：对话 / 项目:<id>
                    e.scope
                        .as_deref()
                        .map(|s| format!("项目:{s}"))
                        .unwrap_or_else(|| "对话".into())
                );
                if let Some(reason) = e.retire_reason {
                    println!("    ↳ 退役原因：{reason:?}");
                }
            }
            if entries.is_empty() {
                println!("  （空）");
            }
            // 实效统计随行（自学习铺路批次四）：纠正率 delta 前后窗对照
            // 最近一次 refresh_stats 落盘值；从未刷新 = 诚实提示。
            if filter.is_none() {
                if let Some(s) = store.stats() {
                    println!("▶ 实效统计（生成于 {}）", s.generated_at);
                    println!(
                        "  候选 {} 行（已消化 {}）｜条目 candidate={} active={} retired={}",
                        s.candidates_total,
                        s.candidates_consumed,
                        s.entries_candidate,
                        s.entries_active,
                        s.entries_retired
                    );
                    if !s.activation_pivot.is_empty() {
                        let delta = match s.rate_delta() {
                            Some(d) => format!("{d:+.2}"),
                            None => "窗口过短不可比".into(),
                        };
                        println!(
                            "  纠正率对照（切分点 {}）：前窗 {:.2} 条/天 × {:.1} 天  vs  后窗 {:.2} 条/天 × {:.1} 天（delta {}）",
                            s.activation_pivot,
                            s.correction_rate_before,
                            s.window_days_before,
                            s.correction_rate_after,
                            s.window_days_after,
                            delta
                        );
                    } else {
                        println!("  尚无激活条目——无窗口对照数据");
                    }
                } else {
                    println!("  （实效统计尚未生成——跑一次 forge learn run 后刷新）");
                }
            }
        }
        InsightsAction::Promote { id } => {
            let e = store.promote(&id).map_err(anyhow::Error::msg)?;
            println!("✔ {} → active（每轮常驻注入）", e.id);
        }
        InsightsAction::Veto { id } => {
            let e = store.veto(&id).map_err(anyhow::Error::msg)?;
            println!("✔ {} → retired(vetoed)（同指纹再提案不再复活）", e.id);
        }
    }
    Ok(())
}

/// 在 main 的 `#[tokio::main]` 运行时内安全驱动 async 段：已有运行时 =
/// block_in_place 桥接（不允许从运行时线程再起 Runtime）；无运行时（测试
/// / 裸线程）= 现场建一个。三处（forge test / replay-run / optimize 闸）
/// 同款——直接 `Runtime::new().block_on` 会在 tokio 上下文 panic
/// （"Cannot start a runtime from within a runtime"，IT 实证 exit=101）。
fn block_on_async<F: std::future::Future>(fut: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => tokio::task::block_in_place(|| handle.block_on(fut)),
        Err(_) => {
            // 无 tokio 上下文（裸线程）：现场建运行时。创建失败 = 进程级
            // 环境崩溃，expect 合理。
            let rt = tokio::runtime::Runtime::new().expect("create tokio runtime");
            rt.block_on(fut)
        }
    }
}

#[cfg(test)]
mod tests;

// ---------------------------------------------------------------------------
// A 线行为回归（forge test）
// ---------------------------------------------------------------------------

/// `forge test <name>`：对 workspace/skills/<name> 执行 frontmatter `tests`
/// 段声明的行为用例（无 tests 段 = 诚实提示跳过）。judge 层走杂务模型
/// 回落链（judge_model → agents.small_model → 主模型，实现单一真相源在
/// nemesis-web handlers::forge）。
async fn cmd_test(home: &std::path::Path, name: &str, test_filter: Option<&str>) -> Result<()> {
    use nemesis_forge::skill_tests as st;

    // name 围栏：与 web forge_test_cmd 同一单一权威定义——`../x`
    // 穿越读面 + `C:evil` 盘符相对形态（join 整段换基座）。
    nemesis_forge::forge::valid_skill_dir_name(name).map_err(anyhow::Error::msg)?;

    let workspace = common::workspace_path(home);
    let skill_md = workspace.join("skills").join(name).join("SKILL.md");
    if !skill_md.exists() {
        anyhow::bail!("skill not found: {}", skill_md.display());
    }
    let content = std::fs::read_to_string(&skill_md)?;

    let Some(spec) = st::parse_skill_tests(&content).map_err(anyhow::Error::msg)? else {
        println!("○ skill '{name}' has no behavior tests (nothing to run)");
        return Ok(());
    };

    let cases: Vec<_> = spec
        .tests
        .iter()
        .filter(|c| test_filter.is_none() || Some(c.name.as_str()) == test_filter)
        .collect();
    if cases.is_empty() {
        anyhow::bail!("no test matching filter '{:?}'", test_filter);
    }

    // judge caller：回落链解析（web 侧单一真相源实现）。S8：CLI 进程不持
    // gateway data_store → None = judge 调用不落 aux 账本（CLI 边界）。
    let caller = nemesis_web::handlers::forge::resolve_judge_caller(
        &home.to_string_lossy(),
        &workspace.to_string_lossy(),
        None,
    )
    .map_err(anyhow::Error::msg)?;
    // 执行层缺省阈值（forge.test.judge_threshold，用例未显式声明时生效）。
    let default_threshold =
        nemesis_web::handlers::forge::load_forge_config(&workspace.to_string_lossy())
            .test
            .judge_threshold;

    let runner: std::sync::Arc<dyn st::SkillTestRunner> = std::sync::Arc::new(
        crate::forge::forge_test_runner::BotSkillTestRunner::new(home.to_path_buf()),
    );

    println!("▶ forge test: {name} ({} case(s))", cases.len());
    let mut passed = 0usize;
    let mut failed = 0usize;
    for case in &cases {
        print!("  ○ {} ... ", case.name);
        let transcript = runner
            .run_case(&content, case)
            .await
            .map_err(anyhow::Error::msg)?;
        let result =
            st::evaluate_case_full(case, &transcript, caller.clone(), default_threshold).await;
        if result.passed {
            passed += 1;
            println!("✓ pass");
        } else {
            failed += 1;
            println!("✗ FAIL");
            for f in &result.failures {
                println!("      - {f}");
            }
        }
        if let Some(j) = &result.judge {
            println!(
                "      judge: {:.2}/{} ({})",
                j.score, j.threshold, j.summary
            );
        }
    }

    println!();
    println!(
        "结果: {}/{} passed{}",
        passed,
        passed + failed,
        if failed > 0 {
            " — 部署闸不通过"
        } else {
            ""
        }
    );
    if failed > 0 {
        anyhow::bail!("behavior regression failed: {failed} case(s)");
    }
    Ok(())
}

/// 失败重放入库开关（config.forge.json ForgeConfig.replay_auto_ingest）。
/// 统一走 forge crate loader（缺文件/解析失败 = 缺省 + warn，与 WSAPI 同源）。
fn forge_replay_auto_ingest(home: &std::path::Path) -> bool {
    forge_config_of(home).replay_auto_ingest
}

/// D 线改写 token 预算（config.forge.json ForgeConfig.optimize.budget_tokens，
/// 缺省 2000）。
fn forge_optimize_budget(home: &std::path::Path) -> u32 {
    forge_config_of(home).optimize.budget_tokens
}

/// judge 缺省分阈值（config.forge.json ForgeConfig.test.judge_threshold，
/// 缺省 0.7）。
fn forge_judge_threshold(home: &std::path::Path) -> f64 {
    forge_config_of(home).test.judge_threshold
}

/// workspace 的 ForgeConfig（workspace/config/config.forge.json；loader 缺
/// 文件/解析失败 = 全缺省）。
fn forge_config_of(home: &std::path::Path) -> nemesis_forge::config::ForgeConfig {
    nemesis_forge::config::load_forge_config(
        &common::workspace_path(home)
            .join("config")
            .join("config.forge.json"),
    )
}
