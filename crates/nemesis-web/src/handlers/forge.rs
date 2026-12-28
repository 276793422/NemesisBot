//! Forge handler — full self-learning dashboard API.
//!
//! Commands: status, stats, config.save, reflect,
//!           experiences.stats, reflections.list, reflections.latest,
//!           cycles.list, registry.list, registry.update

use crate::handlers::{list_workspace_dir, require_home, require_workspace};
use crate::ws_router::{ModuleHandler, RequestContext};
use std::path::{Path, PathBuf};

/// A 线行为回归执行器槽（bot 注入；PROJECTS_BRIDGE 同款静态槽模式）。
/// 未注入 = `forge.test` 诚实报「未装配」。
static FORGE_TEST_RUNNER: parking_lot::RwLock<
    Option<std::sync::Arc<dyn nemesis_forge::skill_tests::SkillTestRunner>>,
> = parking_lot::RwLock::new(None);

/// gateway 装配点注入执行器。
pub fn set_forge_test_runner(
    runner: std::sync::Arc<dyn nemesis_forge::skill_tests::SkillTestRunner>,
) {
    *FORGE_TEST_RUNNER.write() = Some(runner);
}

/// 无状态 handler（`_priv` 占位）；derive Copy 是为了 spawn_blocking
/// 闭包能按值带走实例（BUG-20261208-057：IO 命令臂整体移出 async worker）。
#[derive(Clone, Copy)]
pub struct ForgeHandler {
    _priv: (),
}

impl Default for ForgeHandler {
    fn default() -> Self {
        Self::new()
    }
}

impl ForgeHandler {
    pub fn new() -> Self {
        Self { _priv: () }
    }
}

#[async_trait::async_trait]
impl ModuleHandler for ForgeHandler {
    fn module_name(&self) -> &str {
        "forge"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "status",
            "stats",
            "config.save",
            "reflect",
            "experiences.stats",
            "reflections.list",
            "reflections.latest",
            "cycles.list",
            "registry.list",
            "registry.update",
            "learning.toggle",
            "artifacts",
            "test",
            "replay_list",
            "replay_confirm",
            "replay_extract",
            "config.get",
            "config.set",
            "insights.list",
            "insights.update",
            "learn.run",
        ]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let home = require_home(ctx)?;
        let workspace = require_workspace(ctx)?;
        // BUG-20261208-057：以下 IO 命令臂经 spawn_blocking 移出 async worker
        // （forge 目录 jsonl/registry/反思报告读写、经验统计全量读盘、K1 测试
        // runner 进程级同步等待；join 失败映射命令名错误面）。async forge
        // 实例臂（learn.run）不包。
        match cmd {
            "status" => {
                let home = home.to_string();
                let ws = workspace.to_string();
                let ctx2 = ctx.clone();
                let this = *self;
                tokio::task::spawn_blocking(move || this.status(&home, &ws, &ctx2))
                    .await
                    .map_err(|e| format!("forge.status task join failed: {e}"))?
            }
            "stats" => {
                let home = home.to_string();
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.stats(&home, &ws))
                    .await
                    .map_err(|e| format!("forge.stats task join failed: {e}"))?
            }
            "config.save" => {
                let data = data.ok_or("missing data")?;
                let home = home.to_string();
                let ctx2 = ctx.clone();
                let this = *self;
                tokio::task::spawn_blocking(move || this.config_save(&home, &data, &ctx2))
                    .await
                    .map_err(|e| format!("forge.config.save task join failed: {e}"))?
            }
            // S8：评审/反思走 aux 账本——data_store 穿线（None = 不落账）。
            // A5：学习闭环状态权威源 = Forge 运行时旗标（热切后 config
            // 快照会说谎）；实例缺席 = None，reflect 内回落 config 值。
            "reflect" => {
                // BUG-20261128-016：reflect = judge LLM 裸调
                // （resolve_judge_caller 现场造 provider 直连），急停期间
                // 冻结（同文件 learn.run 同款纪律）。
                if ctx.state.estop.as_ref().is_some_and(|e| e.is_engaged()) {
                    return Err("反思（reflect）被拒绝：急停（estop）冻结中".into());
                }
                let learning_flag = ctx
                    .state
                    .forge
                    .as_ref()
                    .map(|forge| forge.is_learning_enabled());
                self.reflect(home, workspace, learning_flag, ctx.state.data_store.clone())
                    .await
            }
            "test" => {
                // BUG-20261128-016：forge test 走 K1 runner（独立装配自带
                // 新鲜 estop，gateway 急停传导不到它）——闸必须在 WSAPI
                // 入口挡住，不能指望 runner 内部。
                if ctx.state.estop.as_ref().is_some_and(|e| e.is_engaged()) {
                    return Err("技能行为测试（forge.test）被拒绝：急停（estop）冻结中".into());
                }
                let data = data.ok_or("missing data")?;
                let home = home.to_string();
                let ws = workspace.to_string();
                let data_store = ctx.state.data_store.clone();
                // BUG-20261208-057：K1 runner 进程级同步等待移出 async worker。
                tokio::task::spawn_blocking(move || forge_test_cmd(&home, &ws, &data, data_store))
                    .await
                    .map_err(|e| format!("forge.test task join failed: {e}"))?
            }
            // 学习对话手动触发（自学习铺路批次三）。显式用户动作即用户意
            // 志：不受 learn.enabled 总闸约束（该闸只管 cycle 自动周期）。
            // caller 链 = resolve_learn_caller（learn.model → small_model →
            // 主模型），优先复用运行时 Forge 实例的注入槽（agent_factory
            // 装配 ChainLearnCaller——每次调用现场解析，模型热切即时生效）；
            // 实例缺席（headless/测试）本地组装最小对话面。
            "learn.run" => {
                if ctx.state.estop.as_ref().is_some_and(|e| e.is_engaged()) {
                    return Err("学习对话被拒绝：急停（estop）冻结中".into());
                }
                let outcome = match ctx.state.forge.as_ref() {
                    Some(forge) => forge.run_learn_dialogue("manual").await?,
                    None => {
                        let forge_cfg = load_forge_config(workspace);
                        let forge =
                            nemesis_forge::forge::Forge::new(forge_cfg, PathBuf::from(workspace));
                        let caller =
                            resolve_learn_caller(home, workspace, ctx.state.data_store.as_ref())?
                                .ok_or("无可用模型（回落链全臂失败），学习对话无法进行")?;
                        forge.set_learn_caller(caller);
                        forge.run_learn_dialogue("manual").await?
                    }
                };
                Ok(Some(serde_json::json!({
                    "triggered": true,
                    "phases_completed": outcome.phases_completed,
                    "empty_reason": outcome.empty_reason,
                    "insights": outcome.insights,
                    "skills": outcome.skills,
                    "retired": outcome.retired,
                    "activated": outcome.activated,
                    "dropped": outcome.dropped,
                    "proposals_total": outcome.proposals_total,
                    "truncated": outcome.truncated,
                })))
            }

            // 失败重放（C 线）：提取/待审列表/确认入库（执行面归 CLI）。
            "replay_list" => {
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || forge_replay_list(&ws))
                    .await
                    .map_err(|e| format!("forge.replay_list task join failed: {e}"))?
            }
            "replay_confirm" => {
                let name = data
                    .as_ref()
                    .and_then(|d| d.get("name"))
                    .and_then(|v| v.as_str())
                    .map(String::from);
                let ws = workspace.to_string();
                // BUG-20261208-057：重放入库（读 WAL + 写待审区）移出 async worker。
                let n = tokio::task::spawn_blocking(move || {
                    nemesis_forge::replay::confirm(Path::new(&ws), name.as_deref())
                })
                .await
                .map_err(|e| format!("forge.replay_confirm task join failed: {e}"))??;
                Ok(Some(serde_json::json!({ "confirmed": n })))
            }
            "replay_extract" => {
                let ws = workspace.to_string();
                // BUG-20261208-057：WAL 全量扫描移出 async worker。
                let out =
                    tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
                        let recs = nemesis_forge::replay::extract_failures(Path::new(&ws))?;
                        let cases: Vec<_> = recs
                            .iter()
                            .map(nemesis_forge::replay::to_test_case)
                            .collect();
                        let auto = load_forge_config(&ws).replay_auto_ingest;
                        let (dest, total) =
                            nemesis_forge::replay::ingest(Path::new(&ws), &cases, auto)?;
                        Ok(serde_json::json!({
                            "extracted": cases.len(),
                            "dest": dest,
                            "total": total,
                        }))
                    })
                    .await
                    .map_err(|e| format!("forge.replay_extract task join failed: {e}"))??;
                Ok(Some(out))
            }

            // Experiences
            "experiences.stats" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.experiences_stats(&ws))
                    .await
                    .map_err(|e| format!("forge.experiences.stats task join failed: {e}"))?
            }

            // 洞察台账治理面（自学习铺路批次一，2026-11-24）。store 是
            // 路径视图按调用现构造（RMW 由 forge 侧模块级全局写锁串行）。
            "insights.list" => {
                let ws = workspace.to_string();
                let status_raw: Option<String> = data
                    .as_ref()
                    .and_then(|d| d.get("status"))
                    .and_then(|v| v.as_str())
                    .map(String::from);
                // BUG-20261208-057：台账全量读盘移出 async worker。
                let out =
                    tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
                        let store = nemesis_forge::insights::InsightStore::new(Path::new(&ws));
                        let filter = match status_raw.as_deref() {
                            Some(s) => nemesis_forge::insights::parse_status(s)?,
                            None => None,
                        };
                        let entries = store.list(filter)?;
                        // 实效统计随行（自学习铺路批次四）：纠正率 delta 前后窗
                        // 对照最近一次 refresh_stats 落盘值；从未刷新 = null。
                        Ok(serde_json::json!({ "entries": entries, "stats": store.stats() }))
                    })
                    .await
                    .map_err(|e| format!("forge.insights.list task join failed: {e}"))??;
                Ok(Some(out))
            }
            "insights.update" => {
                let data = data.ok_or("missing data")?;
                let ws = workspace.to_string();
                // BUG-20261208-057：台账 RMW 写移出 async worker。
                let out = tokio::task::spawn_blocking(move || -> Result<serde_json::Value, String> {
                    let id = data
                        .get("id")
                        .and_then(|v| v.as_str())
                        .ok_or("missing id")?;
                    let action = data
                        .get("action")
                        .and_then(|v| v.as_str())
                        .ok_or("missing action")?;
                    let store = nemesis_forge::insights::InsightStore::new(Path::new(&ws));
                    let entry = match action {
                        // 人工权威三动作：晋升 / 否决 / 退役（原因缺省 superseded）。
                        "promote" => store.promote(id)?,
                        "veto" => store.veto(id)?,
                        "retire" => {
                            let reason = data
                                .get("reason")
                                .and_then(|v| v.as_str())
                                .unwrap_or("superseded");
                            let r = nemesis_forge::insights::parse_retire_reason(reason)?;
                            store.retire(id, r)?
                        }
                        other => {
                            return Err(format!(
                                "未知 insights.update action `{other}`（支持 promote|veto|retire）"
                            ));
                        }
                    };
                    Ok(serde_json::json!({ "entry": entry }))
                })
                .await
                .map_err(|e| format!("forge.insights.update task join failed: {e}"))??;
                Ok(Some(out))
            }

            // Reflections
            "reflections.list" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.reflections_list(&ws))
                    .await
                    .map_err(|e| format!("forge.reflections.list task join failed: {e}"))?
            }
            "reflections.latest" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.reflections_latest(&ws))
                    .await
                    .map_err(|e| format!("forge.reflections.latest task join failed: {e}"))?
            }

            // Learning cycles
            "cycles.list" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.cycles_list(&ws))
                    .await
                    .map_err(|e| format!("forge.cycles.list task join failed: {e}"))?
            }

            // Registry (artifacts)
            "registry.list" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.registry_list(&ws))
                    .await
                    .map_err(|e| format!("forge.registry.list task join failed: {e}"))?
            }
            "registry.update" => {
                let data = data.ok_or("missing data")?;
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.registry_update(&ws, &data))
                    .await
                    .map_err(|e| format!("forge.registry.update task join failed: {e}"))?
            }

            // Learning
            "learning.toggle" => {
                let data = data.ok_or("missing data")?;
                let home = home.to_string();
                let ws = workspace.to_string();
                let ctx2 = ctx.clone();
                let this = *self;
                tokio::task::spawn_blocking(move || this.learning_toggle(&home, &ws, &data, &ctx2))
                    .await
                    .map_err(|e| format!("forge.learning.toggle task join failed: {e}"))?
            }

            // 高级配置写面（2026-11-08 配置页补全批次 2）：ForgeView 高级
            // 折叠 8 键的读写（config.forge.json side-file；config.set_field
            // 只写主 config.json 不覆盖 side-file）。路径白名单见
            // [`FORGE_CONFIG_SET_PATHS`]——整档替换不提供（side-file 有 60+
            // 键，逐键白名单防整档误写）。
            "config.get" => {
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || forge_advanced_config_get(&ws))
                    .await
                    .map_err(|e| format!("forge.config.get task join failed: {e}"))?
            }
            "config.set" => {
                let data = data.ok_or("missing data")?;
                let ws = workspace.to_string();
                tokio::task::spawn_blocking(move || forge_advanced_config_set(&ws, &data))
                    .await
                    .map_err(|e| format!("forge.config.set task join failed: {e}"))?
            }

            // Artifacts (legacy, kept for compat)
            "artifacts" => {
                let ws = workspace.to_string();
                let this = *self;
                tokio::task::spawn_blocking(move || this.artifacts(&ws))
                    .await
                    .map_err(|e| format!("forge.artifacts task join failed: {e}"))?
            }

            _ => Err(format!("unknown command: forge.{}", cmd)),
        }
    }
}

/// config.forge.json `enabled` 键同步内核（纯函数；set_enabled side-file
/// best-effort 臂共用）。BUG-20261228-091：null 升格（044 口径），标量
/// loud 拒——此前静默跳过返回 Ok（形状怪异不在「读/解析失败跳过」豁免
/// 语义内，同步假成功）。
pub(super) fn sync_enabled_into_json_value(
    fc: &mut serde_json::Value,
    enabled: bool,
) -> Result<(), String> {
    if fc.is_null() {
        *fc = serde_json::json!({});
    }
    let obj = fc
        .as_object_mut()
        .ok_or("config.forge.json 顶层不是 JSON 对象（写拒绝，文件未动）")?;
    obj.insert("enabled".to_string(), serde_json::Value::Bool(enabled));
    Ok(())
}

fn forge_dir(workspace: &str) -> PathBuf {
    PathBuf::from(workspace).join("forge")
}

// Core commands

impl ForgeHandler {
    fn status(
        &self,
        home: &str,
        workspace: &str,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let config = super::config::load_config(home)?;
        let enabled = config.forge.as_ref().map(|f| f.enabled).unwrap_or(false);

        // Check actual runtime state from Forge instance.
        let is_running = ctx
            .state
            .forge
            .as_ref()
            .map(|f| f.is_running())
            .unwrap_or(false);
        let started_at = ctx.state.forge.as_ref().and_then(|f| f.started_at());

        // Load forge config for intervals
        let forge_config_path =
            nemesis_path::resolve_forge_config_path_in_workspace(Path::new(workspace));
        let forge_config = if forge_config_path.exists() {
            nemesis_forge::config::load_forge_config(&forge_config_path)
        } else {
            nemesis_forge::config::ForgeConfig::default()
        };

        let fd = forge_dir(workspace);
        let forge_dir_exists = fd.exists();

        // Count experiences
        let exp_file = fd.join("experiences").join("experiences.jsonl");
        let experience_count = count_jsonl_lines(&exp_file);

        // Count reflection reports
        let reflections_dir = fd.join("reflections");
        let reflection_count = count_files_with_ext(&reflections_dir, "md");

        // Count registry artifacts
        let registry_file = fd.join(nemesis_forge::MANUAL_REGISTRY_FILE);
        let artifact_count = if registry_file.exists() {
            read_registry_artifacts(&registry_file).len()
        } else {
            0
        };

        // Count learning cycles
        let learning_dir = fd.join("learning");
        let cycle_count = count_jsonl_in_subdirs(&learning_dir);

        Ok(Some(serde_json::json!({
            "enabled": enabled,
            "running": is_running,
            "started_at": started_at,
            "reflection_interval_secs": forge_config.reflection.interval_secs,
            "cleanup_interval_secs": forge_config.storage.cleanup_interval_secs,
            "learning_enabled": ctx.state.forge.as_ref().map(|f| f.is_learning_enabled()).unwrap_or(false),
            "forge_dir_exists": forge_dir_exists,
            "experience_count": experience_count,
            "reflection_count": reflection_count,
            "artifact_count": artifact_count,
            "cycle_count": cycle_count,
        })))
    }

    fn stats(&self, home: &str, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let config = super::config::load_config(home)?;
        let forge_enabled = config.forge.as_ref().map(|f| f.enabled).unwrap_or(false);

        // Load full forge config from config dir if available
        let forge_config_path =
            nemesis_path::resolve_forge_config_path_in_workspace(Path::new(workspace));
        let forge_config = if forge_config_path.exists() {
            nemesis_forge::config::load_forge_config(&forge_config_path)
        } else {
            nemesis_forge::config::ForgeConfig::default()
        };

        let fd = forge_dir(workspace);

        // Experience stats
        let exp_file = fd.join("experiences").join("experiences.jsonl");
        let experience_count = count_jsonl_lines(&exp_file);
        let experience_stats = compute_experience_stats(&exp_file);

        // Reflection stats
        let reflections_dir = fd.join("reflections");
        let reflection_count = count_files_with_ext(&reflections_dir, "md");
        let latest_report = match find_latest_file(&reflections_dir, "md") {
            Ok(v) => v,
            Err(e) => {
                // BUG-20261227-077：status 总览面 WARN 留痕 + 降级
                // （read_registry_artifacts 同族纪律，BUG-20261114-026）
                // ——不再静默伪装成「无报告」。
                tracing::warn!(
                    dir = %reflections_dir.display(),
                    error = %e,
                    "[forge] reflections 目录扫描失败，latest 按无报告展示"
                );
                None
            }
        };

        // Registry stats
        let registry_file = fd.join(nemesis_forge::MANUAL_REGISTRY_FILE);
        let artifacts = read_registry_artifacts(&registry_file);
        let active_count = artifacts
            .iter()
            .filter(|a| a.get("status").and_then(|s| s.as_str()) == Some("Active"))
            .count();
        let observing_count = artifacts
            .iter()
            .filter(|a| a.get("status").and_then(|s| s.as_str()) == Some("Observing"))
            .count();

        // Learning cycle stats
        let learning_dir = fd.join("learning");
        let cycles = match read_learning_cycles(&learning_dir) {
            Ok(c) => c,
            Err(e) => {
                // BUG-20261227-077：status 总览面 WARN 留痕 + 降级
                // （read_registry_artifacts 同族纪律，BUG-20261114-026）。
                tracing::warn!(
                    dir = %learning_dir.display(),
                    error = %e,
                    "[forge] learning 目录扫描失败，cycles 按空展示"
                );
                Vec::new()
            }
        };
        let last_cycle = cycles.last().cloned();

        Ok(Some(serde_json::json!({
            "enabled": forge_enabled,
            "config": {
                "learning_enabled": forge_config.learning.enabled,
                "reflection_interval_secs": forge_config.reflection.interval_secs,
                "cleanup_interval_secs": forge_config.storage.cleanup_interval_secs,
                "max_experience_age_days": forge_config.storage.max_experience_age_days,
                "min_pattern_frequency": forge_config.learning.min_pattern_frequency,
                "learn_enabled": forge_config.learn.enabled,
                "learn_budget_tokens": forge_config.learn.budget_tokens,
            },
            "experiences": {
                "total": experience_count,
                "success": experience_stats.success_count,
                "failure": experience_stats.failure_count,
                "avg_duration_ms": experience_stats.avg_duration_ms,
                "tools": experience_stats.tool_counts,
            },
            "reflections": {
                "total": reflection_count,
                "latest": latest_report,
            },
            "artifacts": {
                "total": artifacts.len(),
                "active": active_count,
                "observing": observing_count,
            },
            "cycles": {
                "total": cycles.len(),
                "last": last_cycle,
            },
        })))
    }
}

// Experiences

impl ForgeHandler {
    fn experiences_stats(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let fd = forge_dir(workspace);
        let exp_file = fd.join("experiences").join("experiences.jsonl");

        if !exp_file.exists() {
            return Ok(Some(serde_json::json!({
                "total": 0,
                "success": 0,
                "failure": 0,
                "avg_duration_ms": 0.0,
                "tools": {},
                "recent": [],
            })));
        }

        let stats = compute_experience_stats(&exp_file);
        let recent = read_recent_experiences(&exp_file, 50);

        Ok(Some(serde_json::json!({
            "total": stats.total_count,
            "success": stats.success_count,
            "failure": stats.failure_count,
            "avg_duration_ms": stats.avg_duration_ms,
            "tools": stats.tool_counts,
            "recent": recent,
        })))
    }
}

// Reflections

impl ForgeHandler {
    fn reflections_list(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let reflections_dir = forge_dir(workspace).join("reflections");
        if !reflections_dir.exists() {
            return Ok(Some(serde_json::json!({ "reports": [] })));
        }

        let mut reports = Vec::new();
        let entries = std::fs::read_dir(&reflections_dir)
            .map_err(|e| format!("failed to read reflections dir: {}", e))?;

        // BUG-20261227-077：条目错误 loud（发现面合同——条目中途 Err
        // 折叠成跳过 = 反思报告从清单无声消失）。
        for entry in entries {
            let entry = entry.map_err(|e| format!("read reflections entry: {}", e))?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if path.extension().map(|e| e == "md").unwrap_or(false) {
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let size = path.metadata().map(|m| m.len()).unwrap_or(0);
                let modified = path
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .map(|t| {
                        let dt: chrono::DateTime<chrono::Local> = t.into();
                        dt.to_rfc3339()
                    })
                    .unwrap_or_default();

                // Extract date from filename: reflection_YYYY-MM-DD_HHMMSS.md
                let date = name.get(11..21).unwrap_or("").to_string();

                reports.push(serde_json::json!({
                    "name": name,
                    "date": date,
                    "size": size,
                    "modified": modified,
                }));
            }
        }

        // Sort by modified date descending
        reports.sort_by(|a, b| {
            b.get("modified")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .cmp(a.get("modified").and_then(|v| v.as_str()).unwrap_or(""))
        });

        Ok(Some(serde_json::json!({ "reports": reports })))
    }

    fn reflections_latest(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let reflections_dir = forge_dir(workspace).join("reflections");
        if !reflections_dir.exists() {
            return Ok(Some(serde_json::json!({ "found": false, "content": "" })));
        }

        // BUG-20261227-077：目录扫描读失败 loud 上抛（同名命令面）。
        let latest = find_latest_file_path(&reflections_dir, "md")
            .map_err(|e| format!("failed to scan reflections dir: {}", e))?;
        match latest {
            Some(path) => {
                let content = std::fs::read_to_string(&path)
                    .map_err(|e| format!("failed to read report: {}", e))?;
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                Ok(Some(serde_json::json!({
                    "found": true,
                    "name": name,
                    "content": content,
                })))
            }
            None => Ok(Some(serde_json::json!({ "found": false, "content": "" }))),
        }
    }
}

// Learning Cycles

impl ForgeHandler {
    fn cycles_list(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let learning_dir = forge_dir(workspace).join("learning");
        let cycles = read_learning_cycles(&learning_dir)?;

        let cycle_jsons: Vec<serde_json::Value> = cycles.into_iter().rev().take(100).collect();

        Ok(Some(serde_json::json!({ "cycles": cycle_jsons })))
    }
}

// Registry (Artifacts)

impl ForgeHandler {
    fn registry_list(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let registry_file = forge_dir(workspace).join(nemesis_forge::MANUAL_REGISTRY_FILE);
        let artifacts = read_registry_artifacts(&registry_file);

        // Also scan forge/skills/ directory for skill files
        let skills_dir = forge_dir(workspace).join("skills");
        let mut skill_files = Vec::new();
        // BUG-20261227-077：目录打开/条目错误 loud（发现面合同——技能
        // 目录读失败伪装成空 = 技能从注册表面无声消失）。目录不存在
        // （forge 尚未产出 skills/）= 合法空集，保持不变。
        if skills_dir.exists() {
            let entries = std::fs::read_dir(&skills_dir)
                .map_err(|e| format!("failed to read forge skills dir: {}", e))?;
            for entry in entries {
                let entry = entry.map_err(|e| format!("read forge skills entry: {}", e))?;
                let path = entry.path();
                if path.is_dir() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    let skill_md = path.join("SKILL.md");
                    let has_skill = skill_md.exists();
                    skill_files.push(serde_json::json!({
                        "name": name,
                        "has_skill_md": has_skill,
                        "type": "directory",
                    }));
                }
            }
        }

        // BUG-20261110-057：read_dir 顺序是平台实现细节（NTFS 字典序 vs
        // ext4 哈希序），skill_directories 直回前端且前端无客户端排序——
        // ForgeView 渲染顺序与 BehaviorTestPanel 默认选中（skills[0]）跨
        // 平台不稳定。显式排序钉死（skills.rs list 同族口径）。
        skill_files.sort_by(|a, b| {
            a["name"]
                .as_str()
                .unwrap_or("")
                .cmp(b["name"].as_str().unwrap_or(""))
        });

        Ok(Some(serde_json::json!({
            "artifacts": artifacts,
            "skill_directories": skill_files,
        })))
    }

    fn registry_update(
        &self,
        workspace: &str,
        data: &serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let id = data
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or("missing 'id' field")?;
        let status = data
            .get("status")
            .and_then(|v| v.as_str())
            .ok_or("missing 'status' field")?;
        // 状态值必须能反序列化为 ArtifactStatus（统一定义校验）：
        // 此前任意字符串直写 registry.json，而 Registry::load 用
        // Vec<Artifact> 严格反序列化——一个毒值让整个注册表加载必炸
        // 且无自愈（web 统计静默归零、CLI 反思去重失效会追加重复条目）。
        if serde_json::from_value::<nemesis_types::forge::ArtifactStatus>(
            serde_json::Value::String(status.to_string()),
        )
        .is_err()
        {
            return Err(format!(
                "invalid status '{}': allowed values are Draft/Active/Observing/Degraded/Negative/Archived",
                status
            ));
        }

        // registry.json 是 load→改→写 RMW（并发 registry_update 后写覆盖先写
        // 丢状态翻转），与 config 同族文件共用写串行锁。
        // 锁在 update_json_file 内；顶层是数组，Value 事务天然兼容。
        let registry_file = forge_dir(workspace).join(nemesis_forge::MANUAL_REGISTRY_FILE);
        super::config::update_json_file(&registry_file, |v| {
            if !registry_file.exists() {
                return Err("registry not found".to_string());
            }
            let artifacts: Vec<serde_json::Value> = serde_json::from_value(std::mem::take(v))
                .map_err(|e| format!("failed to parse registry: {}", e))?;
            let mut artifacts = artifacts;

            let mut found = false;
            for artifact in &mut artifacts {
                if artifact.get("id").and_then(|v| v.as_str()) == Some(id) {
                    if let Some(obj) = artifact.as_object_mut() {
                        obj.insert(
                            "status".to_string(),
                            serde_json::Value::String(status.to_string()),
                        );
                        obj.insert(
                            "updated_at".to_string(),
                            serde_json::Value::String(chrono::Local::now().to_rfc3339()),
                        );
                    }
                    found = true;
                    break;
                }
            }

            if !found {
                return Err(format!("artifact '{}' not found", id));
            }

            *v = serde_json::Value::Array(artifacts);
            Ok(())
        })?;

        Ok(Some(
            serde_json::json!({ "updated": true, "id": id, "status": status }),
        ))
    }
}

// Legacy commands

impl ForgeHandler {
    fn artifacts(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let fd = forge_dir(workspace);
        if !fd.exists() {
            return Ok(Some(serde_json::json!({ "artifacts": [] })));
        }

        let mut artifacts = Vec::new();
        let entries = list_workspace_dir(workspace, "forge")?;
        for name in entries {
            let entry_path = fd.join(&name);
            if entry_path.is_dir() {
                artifacts.push(serde_json::json!({
                    "name": name,
                    "type": "directory",
                }));
            } else {
                let size = entry_path.metadata().map(|m| m.len()).unwrap_or(0);
                artifacts.push(serde_json::json!({
                    "name": name,
                    "type": "file",
                    "size": size,
                }));
            }
        }

        Ok(Some(serde_json::json!({ "artifacts": artifacts })))
    }

    async fn reflect(
        &self,
        home: &str,
        workspace: &str,
        learning_flag: Option<bool>,
        data_store: Option<std::sync::Arc<nemesis_data::DataStore>>,
    ) -> Result<Option<serde_json::Value>, String> {
        let fd = forge_dir(workspace);
        let exp_file = fd.join("experiences").join("experiences.jsonl");

        if !exp_file.exists() {
            return Ok(Some(serde_json::json!({
                "triggered": false,
                "message": "没有经验数据可供反思，请先使用 Bot 一段时间积累经验",
            })));
        }

        // Read experiences
        // BUG-20261208-057：经验台账全量读盘移出 async worker。
        let experiences: Vec<nemesis_forge::types::CollectedExperience> =
            tokio::task::spawn_blocking(move || -> Result<Vec<_>, String> {
                let content = std::fs::read_to_string(&exp_file)
                    .map_err(|e| format!("failed to read experiences: {}", e))?;
                Ok(content
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .filter_map(|l| serde_json::from_str(l).ok())
                    .collect())
            })
            .await
            .map_err(|e| format!("forge.reflect task join failed: {e}"))??;

        if experiences.is_empty() {
            return Ok(Some(serde_json::json!({
                "triggered": false,
                "message": "经验数据为空，无法执行反思",
            })));
        }

        // Create reflector and run analysis
        let reflections_dir = fd.join("reflections");
        let reflector = nemesis_forge::reflector::Reflector::with_reflections_dir(reflections_dir);

        // use_llm 消费（缺陷 21）：契约「use_llm = 是否用
        // LLM 做语义分析，gateway 与 CLI 同语义」的第三入口——此前本命令
        // 无条件纯统计反思，Dashboard 手动反思在默认配置（use_llm=true）下
        // 永远拿不到 LLM 洞察，静默缺失。接线与 CLI `forge reflect` 同源：
        // 杂务链（resolve_judge_caller 统一定义：judge_model → small_model
        // → 主模型）挂 reflector，带全量 artifacts（LLM 看到已部署技能不重复
        // 提名，注册表先从盘回载）+ 统一杂务预算；use_llm=false 或无可用模型
        // = 统计反思，响应 `llm_insights` 字段诚实标注（LLM 调用失败也落
        // false，不假报）。
        let forge_cfg = load_forge_config(workspace);
        let caller = if forge_cfg.reflection.use_llm {
            resolve_judge_caller(home, workspace, data_store.as_ref())?
        } else {
            None
        };
        if let Some(caller) = caller {
            reflector.set_provider(caller);
        }
        let llm_requested = forge_cfg.reflection.use_llm;

        let registry =
            nemesis_forge::registry::Registry::new(nemesis_forge::types::RegistryConfig {
                index_path: fd
                    .join(nemesis_forge::MANUAL_REGISTRY_FILE)
                    .to_string_lossy()
                    .to_string(),
            });
        // (BUG-20261114-026) 加载失败 loud——静默吞掉 = registry.json 损坏时
        // 按空注册表继续，既有 artifacts 不可见，下次保存覆盖盘上残留零痕迹
        //（与 AuthStore::new / WorkspaceStateManager 同族纪律）。
        if let Err(e) = registry.load().await {
            tracing::warn!(
                error = %e,
                "[forge] 手动反思前 registry.json 加载失败，按空注册表继续（既有 artifacts 不可见）"
            );
        }
        // 反思输入并集（BUG 批次 2026-11-15）：手动库 ∪ 学习闭环库按 id
        // 去重——上方意图注释的「全量 artifacts」至此成立，LLM 不再对闭环
        // 引擎（learning_registry.json）已创建的技能重复提名。本 handler 无
        // Forge 实例，跨库读走 peek_sync（缺失=空、损坏=WARN 留痕不阻塞），
        // 合并语义与 Forge::merged_artifacts_for_reflection 同源（单一真相
        // 源 merge_artifacts_by_id）。
        let learning_registry = nemesis_forge::registry::Registry::peek_sync(
            &fd.join(nemesis_forge::LEARNING_REGISTRY_FILE),
        );
        let artifacts = nemesis_forge::forge::merge_artifacts_by_id(
            registry.list(None, None),
            learning_registry.list(None, None),
        );

        // A1（缺陷整改批次 2026-11-14）：手动反思同样喂 TraceStore 真轨迹
        //（与 run_reflection_cycle 同源）——Dashboard 手动反思报告的
        // Trace Analysis 段不再拿 experiences 冒充或缺席。读失败 = 诚实
        // 降级为空轨迹（报告无 Trace 段），不阻塞反思。
        let traces = match nemesis_forge::trace_store::TraceStore::new(fd.join("traces"))
            .read_all()
            .await
        {
            Ok(events) => nemesis_forge::monitor::build_conversation_traces(&events),
            Err(e) => {
                tracing::warn!(error = %e, "[Forge] Failed to read traces for manual reflection");
                Vec::new()
            }
        };

        // A4（缺陷整改批次 2026-11-14）：period 标签与 run_reflection_cycle
        // 同源（单一真相源 compute_reflection_period）——手动反思报告的
        // Period 行反映实际数据窗口，不再硬编码 "today"。
        let period = nemesis_forge::reflector::Reflector::compute_reflection_period(&experiences);

        let report = if llm_requested {
            reflector
                .reflect_with_llm(
                    &experiences,
                    &traces,
                    &artifacts,
                    None,
                    &period,
                    "all",
                    Some(nemesis_forge::reflector_llm::AUX_FORGE_MAX_TOKENS),
                    // 批 D：空切片 = 手动反思不消费 lesson 队列/veto 注记
                    //（消费面唯一 = 网关周期反思循环，避免 UI 点一下就
                    // 把队列消费掉；报告无「用户会话教训」节 = 本通道
                    // 未消费，诚实形态）。
                    &[],
                    &[],
                )
                .await
        } else {
            reflector.reflect(&experiences, &traces, None, &period, "all", &[], &[])
        };
        let mut report = report;
        // 学习闭环状态入报告（与 run_reflection_cycle 同源）。权威源 =
        // 运行时旗标（A5：热切后 config 快照会说谎）；Forge 实例缺席
        //（子系统未装配）回落 config 值。
        report.learning_enabled = Some(learning_flag.unwrap_or(forge_cfg.learning.enabled));
        let llm_insights = report.llm_insights.is_some();

        // Write report to disk
        match reflector.write_report(&report) {
            Ok(path) => {
                tracing::info!(path = %path.display(), "[Forge] Manual reflection report written");
                let mut message = format!(
                    "反思完成，发现 {} 条洞察，{} 条建议",
                    report.stats.total_records,
                    report.stats.top_patterns.len() + report.stats.low_success.len(),
                );
                if llm_requested && !llm_insights {
                    message.push_str("（LLM 语义分析未产出：无可用模型或调用失败）");
                }
                Ok(Some(serde_json::json!({
                    "triggered": true,
                    "message": message,
                    "llm_insights": llm_insights,
                    "insights_count": report.stats.top_patterns.len() + report.stats.low_success.len(),
                    "total_records": report.stats.total_records,
                    "unique_patterns": report.stats.unique_patterns,
                    "avg_success_rate": report.stats.avg_success_rate,
                })))
            }
            Err(e) => {
                // Still return results even if file write fails
                Ok(Some(serde_json::json!({
                    "triggered": true,
                    "message": format!("反思分析完成（报告写入失败: {}）", e),
                    "llm_insights": llm_insights,
                    "insights_count": report.stats.top_patterns.len() + report.stats.low_success.len(),
                    "total_records": report.stats.total_records,
                })))
            }
        }
    }

    fn config_save(
        &self,
        home: &str,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let enabled = data
            .get("enabled")
            .and_then(|v| v.as_bool())
            .ok_or("missing or invalid 'enabled' field")?;

        // config.json 锁在 update_config 内；闭包返回 was_enabled 供运行时启停用。
        let was_enabled = super::config::update_config(home, |config| {
            let forge = config.forge.get_or_insert_with(Default::default);
            let was = forge.enabled;
            forge.enabled = enabled;
            Ok(was)
        })?;

        // Sync enabled to config.forge.json as well.
        // 顺序第二个事务（非嵌套——update_* 持同一把非重入锁，嵌套即死锁）：
        // config.json 事务已落盘释放，这里再开 config.forge.json 事务。
        let workspace = require_workspace(ctx)?;
        let forge_config_path =
            nemesis_path::resolve_forge_config_path_in_workspace(Path::new(workspace));
        if forge_config_path.exists() {
            // Best-effort 同步（存量语义：读/解析失败跳过，不阻断主流程）；
            // 形状不合法 = WARN 留痕不静默（BUG-20261228-091）。
            if let Err(e) = super::config::update_json_file(&forge_config_path, |fc| {
                sync_enabled_into_json_value(fc, enabled)
            }) {
                tracing::warn!("[Forge] config.forge.json enabled 同步跳过（best-effort）: {e}");
            }
        } else {
            // Auto-create from defaults with the current enabled value.
            if let Some(parent) = forge_config_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let mut default_config = nemesis_forge::config::ForgeConfig::default();
            default_config.enabled = enabled;
            if let Ok(json) = serde_json::to_string_pretty(&default_config) {
                // 原子写入。
                let _ = nemesis_utils::write_file_atomic(
                    &forge_config_path.to_string_lossy(),
                    json.as_bytes(),
                    0o600,
                );
            }
        }

        // Runtime start/stop: toggle Forge background tasks without restart.
        if enabled && !was_enabled {
            if let Some(ref forge) = ctx.state.forge
                && !forge.is_running()
            {
                // start() requires Arc<Self>, so clone the Arc.
                let forge_arc = forge.clone();
                // Spawn start in background — it's async and takes Arc<Self>.
                tokio::spawn(async move {
                    forge_arc.start().await;
                });
                tracing::info!("[Forge] Runtime start triggered via dashboard");
            }
        } else if !enabled
            && was_enabled
            && let Some(ref forge) = ctx.state.forge
            && forge.is_running()
        {
            // stop() is async — spawn it.
            let forge_arc = forge.clone();
            tokio::spawn(async move {
                forge_arc.stop().await;
            });
            tracing::info!("[Forge] Runtime stop triggered via dashboard");
        }

        Ok(Some(
            serde_json::json!({ "saved": true, "enabled": enabled }),
        ))
    }

    fn learning_toggle(
        &self,
        _home: &str,
        workspace: &str,
        data: &serde_json::Value,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let enabled = data
            .get("enabled")
            .and_then(|v| v.as_bool())
            .ok_or("missing 'enabled' field")?;

        // Ensure config.forge.json exists — auto-create from defaults if missing.
        // 纯创建（非 RMW），锁外执行；随后的 update_json_file 事务罩真正的
        // 读→改→写（与 config_save 等写臂互斥，同族配置写串行锁）。
        let forge_config_path =
            nemesis_path::resolve_forge_config_path_in_workspace(Path::new(workspace));
        if !forge_config_path.exists() {
            if let Some(parent) = forge_config_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let default_config = nemesis_forge::config::ForgeConfig::default();
            let json = serde_json::to_string_pretty(&default_config)
                .map_err(|e| format!("failed to serialize default forge config: {}", e))?;
            // 原子写入。
            nemesis_utils::write_file_atomic(
                &forge_config_path.to_string_lossy(),
                json.as_bytes(),
                0o600,
            )
            .map_err(|e| format!("failed to write config.forge.json: {}", e))?;
        }

        // Update the file on disk（锁在 update_json_file 内，原子落盘）。
        // BUG-20261228-086：形状闸前置（BUG-20261123-038 / BUG-20261228-084
        // 同族范式；BUG-20261228-087 更正原误挂 20261221-038）——顶层/learning 段非对象非 null 一律 loud 拒绝（闭包
        // Err = 整事务不落盘、运行时旗标不翻转），null 升格保留
        // （BUG-20261202-044 口径）。旧「非对象静默跳过 + saved:true」
        // 假成功臂已废。
        super::config::update_json_file(&forge_config_path, |forge_config| {
            if forge_config.is_null() {
                *forge_config = serde_json::json!({});
            }
            let obj = forge_config.as_object_mut().ok_or_else(|| {
                "config.forge.json 顶层必须是 JSON 对象（写拒绝，文件未动）".to_string()
            })?;
            if !obj.contains_key("learning") {
                obj.insert(
                    "learning".to_string(),
                    serde_json::json!({ "enabled": enabled }),
                );
            } else {
                let learning = obj.get_mut("learning").expect("contains_key checked");
                if learning.is_null() {
                    *learning = serde_json::json!({ "enabled": enabled });
                } else if let Some(learning_obj) = learning.as_object_mut() {
                    learning_obj.insert("enabled".to_string(), serde_json::Value::Bool(enabled));
                } else {
                    return Err(
                        "config.forge.json 的 learning 段必须是对象（写拒绝，文件未动）"
                            .to_string(),
                    );
                }
            }
            Ok(())
        })?;

        // Update runtime flag on Forge instance.
        if let Some(ref forge) = ctx.state.forge {
            forge.set_learning_enabled(enabled);
        }

        tracing::info!(enabled, "[Forge] Learning toggle via dashboard");

        Ok(Some(
            serde_json::json!({ "saved": true, "learning_enabled": enabled }),
        ))
    }
}

// Helpers

struct ExperienceStatsResult {
    total_count: usize,
    success_count: usize,
    failure_count: usize,
    avg_duration_ms: f64,
    tool_counts: serde_json::Value,
}

fn compute_experience_stats(path: &PathBuf) -> ExperienceStatsResult {
    if !path.exists() {
        return ExperienceStatsResult {
            total_count: 0,
            success_count: 0,
            failure_count: 0,
            avg_duration_ms: 0.0,
            tool_counts: serde_json::json!({}),
        };
    }

    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => {
            return ExperienceStatsResult {
                total_count: 0,
                success_count: 0,
                failure_count: 0,
                avg_duration_ms: 0.0,
                tool_counts: serde_json::json!({}),
            };
        }
    };

    let mut total = 0usize;
    let mut success = 0usize;
    let mut total_duration = 0u64;
    let mut tool_map: std::collections::HashMap<String, (usize, usize, u64)> =
        std::collections::HashMap::new();

    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(exp) = serde_json::from_str::<serde_json::Value>(line) {
            // Navigate into experience.experience structure
            let inner = exp.get("experience").unwrap_or(&exp);
            let tool_name = inner
                .get("tool_name")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_string();
            let is_success = inner
                .get("success")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let duration = inner
                .get("duration_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0);

            total += 1;
            if is_success {
                success += 1;
            }
            total_duration += duration;

            let entry = tool_map.entry(tool_name).or_insert((0, 0, 0));
            entry.0 += 1;
            if is_success {
                entry.1 += 1;
            }
            entry.2 += duration;
        }
    }

    let failure = total - success;
    let avg_duration = if total > 0 {
        total_duration as f64 / total as f64
    } else {
        0.0
    };

    let tool_counts: serde_json::Map<String, serde_json::Value> = tool_map
        .into_iter()
        .map(|(name, (count, succ, dur))| {
            (
                name,
                serde_json::json!({
                    "count": count,
                    "success": succ,
                    "failure": count - succ,
                    "success_rate": if count > 0 { succ as f64 / count as f64 } else { 0.0 },
                    "avg_duration_ms": if count > 0 { dur as f64 / count as f64 } else { 0.0 },
                }),
            )
        })
        .collect();

    ExperienceStatsResult {
        total_count: total,
        success_count: success,
        failure_count: failure,
        avg_duration_ms: avg_duration,
        tool_counts: serde_json::Value::Object(tool_counts),
    }
}

fn read_recent_experiences(path: &PathBuf, limit: usize) -> Vec<serde_json::Value> {
    if !path.exists() {
        return Vec::new();
    }

    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };

    let lines: Vec<&str> = content.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = if lines.len() > limit {
        lines.len() - limit
    } else {
        0
    };

    lines[start..].iter().filter_map(|l| {
        let parsed: serde_json::Value = serde_json::from_str(l).ok()?;
        let inner = parsed.get("experience").unwrap_or(&parsed);
        Some(serde_json::json!({
            "id": inner.get("id").and_then(|v| v.as_str()).unwrap_or(""),
            "tool_name": inner.get("tool_name").and_then(|v| v.as_str()).unwrap_or("unknown"),
            "success": inner.get("success").and_then(|v| v.as_bool()).unwrap_or(false),
            "duration_ms": inner.get("duration_ms").and_then(|v| v.as_u64()).unwrap_or(0),
            "input_summary": inner.get("input_summary").and_then(|v| v.as_str()).unwrap_or(""),
            "output_summary": inner.get("output_summary").and_then(|v| v.as_str()).unwrap_or(""),
            "timestamp": inner.get("timestamp").and_then(|v| v.as_str()).unwrap_or(""),
            "session_key": inner.get("session_key").and_then(|v| v.as_str()).unwrap_or(""),
        }))
    }).collect()
}

fn count_jsonl_lines(path: &PathBuf) -> usize {
    if !path.exists() {
        return 0;
    }
    std::fs::read_to_string(path)
        .map(|c| c.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}

fn count_files_with_ext(dir: &PathBuf, ext: &str) -> usize {
    if !dir.exists() {
        return 0;
    }
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().extension().map(|e| e == ext).unwrap_or(false))
                .count()
        })
        .unwrap_or(0)
}

fn count_jsonl_in_subdirs(dir: &PathBuf) -> usize {
    if !dir.exists() {
        return 0;
    }
    let mut count = 0;
    if let Ok(month_entries) = std::fs::read_dir(dir) {
        for month_entry in month_entries.flatten() {
            if !month_entry.path().is_dir() {
                continue;
            }
            if let Ok(file_entries) = std::fs::read_dir(month_entry.path()) {
                for file_entry in file_entries.flatten() {
                    let name = file_entry.file_name().to_string_lossy().to_string();
                    if name.ends_with(".jsonl") {
                        let content =
                            std::fs::read_to_string(file_entry.path()).unwrap_or_default();
                        count += content.lines().filter(|l| !l.trim().is_empty()).count();
                    }
                }
            }
        }
    }
    count
}

fn find_latest_file(dir: &PathBuf, ext: &str) -> std::io::Result<Option<serde_json::Value>> {
    // BUG-20261227-077：目录/条目读错误不再折叠为 None（「无文件」谎言）。
    let Some(path) = find_latest_file_path(dir, ext)? else {
        return Ok(None);
    };
    let name = match path.file_name().and_then(|n| n.to_str()) {
        Some(n) => n.to_string(),
        None => return Ok(None),
    };
    let Ok(meta) = path.metadata() else {
        return Ok(None);
    };
    let Ok(modified) = meta.modified() else {
        return Ok(None);
    };
    let dt: chrono::DateTime<chrono::Local> = modified.into();
    Ok(Some(serde_json::json!({
        "name": name,
        "modified": dt.to_rfc3339(),
    })))
}

/// BUG-20261227-077：目录/条目读错误不再折叠为 None（=「无文件」谎言）。
/// 返回 io::Result：NotFound（含目录缺席）→ Ok(None)（合法空集）；其余
/// 打开/条目错误 → Err。单文件 stat 失败仍跳过（per-file stat 瞬态 ≠
/// 目录 IO 失败）。
fn find_latest_file_path(dir: &PathBuf, ext: &str) -> std::io::Result<Option<PathBuf>> {
    let read = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut latest: Option<(PathBuf, std::time::SystemTime)> = None;
    for entry in read {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().map(|e| e == ext).unwrap_or(false)
            && let Ok(meta) = path.metadata()
            && let Ok(modified) = meta.modified()
            && latest.as_ref().is_none_or(|(_, t)| modified > *t)
        {
            latest = Some((path, modified));
        }
    }
    Ok(latest.map(|(p, _)| p))
}

fn read_registry_artifacts(path: &PathBuf) -> Vec<serde_json::Value> {
    if !path.exists() {
        return Vec::new();
    }
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) => {
            // peek 类防御读：WARN 留痕 + 空（BUG-20261114-026 同族纪律）——
            // 静默归零会让 Dashboard status/stats/registry.list 把损坏误显为「无制品」
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "[forge] registry.json 读取失败，统计按空注册表展示"
            );
            return Vec::new();
        }
    };
    match serde_json::from_str::<Vec<serde_json::Value>>(&content) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "[forge] registry.json 解析失败（文件损坏），统计按空注册表展示"
            );
            Vec::new()
        }
    }
}

/// BUG-20261227-077：月目录/日文件条目错误 loud（学习循环清单合同——
/// 读失败伪装空 = 学习循环从 Dashboard 无声消失）。目录缺席 = 合法空集；
/// 单文件内容读失败仍跳过（既有 TOCTOU 容忍面）；行 JSON 解析失败仍跳过
/// （载荷损坏 ≠ IO 失败）。
fn read_learning_cycles(dir: &PathBuf) -> Result<Vec<serde_json::Value>, String> {
    let read = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => {
            return Err(format!(
                "read learning dir {}: {}（只有目录不存在才容忍为空）",
                dir.display(),
                e
            ));
        }
    };
    let mut results = Vec::new();
    // 月目录按名排序：read_dir 顺序是平台实现细节（NTFS 字典序
    // vs ext4 哈希序），无序基上「取尾/倒序截尾」=任意子集。升序迭代
    // 保持本函数「旧→新」返回契约（消费方 `cycles.last()` 取最新、
    // `.rev().take(100)` 取最新 100）。
    let mut months: Vec<_> = read
        .map(|e| e.map_err(|e| format!("read learning entry in {}: {}", dir.display(), e)))
        .collect::<Result<Vec<_>, String>>()?;
    months.sort_by_key(|e| e.file_name());
    for month_entry in months {
        if !month_entry.path().is_dir() {
            continue;
        }
        let month_path = month_entry.path();
        let file_read = std::fs::read_dir(&month_path)
            .map_err(|e| format!("read learning month {}: {}", month_path.display(), e))?;
        // 同批日文件同样升序（老日→新日）。
        let mut files: Vec<_> = file_read
            .map(|e| {
                e.map_err(|e| {
                    format!(
                        "read learning file entry in {}: {}",
                        month_path.display(),
                        e
                    )
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        files.sort_by_key(|e| e.file_name());
        for file_entry in files {
            let name = file_entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(".jsonl") {
                continue;
            }
            let content = match std::fs::read_to_string(file_entry.path()) {
                Ok(c) => c,
                Err(_) => continue,
            };
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                    results.push(v);
                }
            }
        }
    }
    Ok(results)
}

// (, quality-hardening goal 冲刺 web): narrow arms not
// reached by forge_extra_tests.rs — offline only.
#[cfg(test)]
mod s10b_tests;

// AGT 覆盖率批次：config.save 运行时 start/stop 联动（真
// Forge + is_running 翻转）、learning.toggle 运行时旗标 + 非 object 配置
// 跳过臂、experiences 统计的空行/非法行/全非法三态、深目录读取器的目录型
// 文件兜底与 learning/reflections 深路径。豁免（live 全局 store 命中臂）
// 见 agt_tests 文件头注。
#[cfg(test)]
mod agt_tests;

/// `forge.test`：对 workspace/skills/<name> 执行 frontmatter tests 段。
/// judge 层走杂务模型回落链（resolve_judge_caller）。S8：data_store 穿线
/// 供 aux 账本归因（None = 不落账）。
fn forge_test_cmd(
    home: &str,
    workspace: &str,
    data: &serde_json::Value,
    data_store: Option<std::sync::Arc<nemesis_data::DataStore>>,
) -> Result<Option<serde_json::Value>, String> {
    use nemesis_forge::skill_tests as st;

    let name = data
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or("missing 'name'")?;
    // name 围栏（引入，起走 forge crate 统一定义）：单段目录名，
    // 拒 `../x` 穿越读面与 `C:evil` 盘符相对形态（is_absolute()==false 但
    // join 整段换基座）。合法技能目录名是 kebab/单段（slugify 产物）。
    nemesis_forge::forge::valid_skill_dir_name(name)?;
    let filter = data.get("test").and_then(|v| v.as_str());

    let runner = FORGE_TEST_RUNNER.read().clone();
    let Some(runner) = runner else {
        return Err("forge test runner not wired (gateway 未注入执行器)".into());
    };

    let skill_md = Path::new(workspace)
        .join("skills")
        .join(name)
        .join("SKILL.md");
    if !skill_md.exists() {
        return Err(format!("skill not found: {}", skill_md.display()));
    }
    let content = std::fs::read_to_string(&skill_md).map_err(|e| e.to_string())?;

    let Some(spec) = st::parse_skill_tests(&content)? else {
        return Ok(Some(serde_json::json!({
            "skipped": true,
            "reason": "no behavior tests declared",
        })));
    };
    let cases: Vec<_> = spec
        .tests
        .iter()
        .filter(|c| filter.is_none() || Some(c.name.as_str()) == filter)
        .collect();
    if cases.is_empty() {
        return Err(format!("no test matching filter '{filter:?}'"));
    }

    // judge caller：回落链解析（judge_model → small_model → 主模型）。
    let caller = resolve_judge_caller(home, workspace, data_store.as_ref())?;
    // 执行层缺省阈值（forge.test.judge_threshold，用例未显式声明时生效）。
    let forge_cfg = nemesis_forge::config::load_forge_config(
        &Path::new(workspace)
            .join("config")
            .join("config.forge.json"),
    );
    let default_threshold = forge_cfg.test.judge_threshold;

    // 同步包装（handler 是 async 上下文——block_in_place 桥接）。
    let fut = async {
        let mut results = Vec::new();
        let mut passed = 0u32;
        let mut failed = 0u32;
        for case in &cases {
            let transcript = runner.run_case(&content, case).await?;
            let r =
                st::evaluate_case_full(case, &transcript, caller.clone(), default_threshold).await;
            if r.passed {
                passed += 1;
            } else {
                failed += 1;
            }
            results.push(serde_json::to_value(&r).unwrap_or_default());
        }
        Ok::<_, String>((results, passed, failed))
    };
    let (results, passed, failed) = match tokio::runtime::Handle::try_current() {
        Ok(h) => tokio::task::block_in_place(|| h.block_on(fut))?,
        Err(_) => {
            let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
            rt.block_on(fut)?
        }
    };

    Ok(Some(serde_json::json!({
        "skill": name,
        "passed": passed,
        "failed": failed,
        "gate": failed == 0,
        "results": results,
    })))
}

/// forge 配置加载（workspace/config/config.forge.json；缺失 = 全缺省）。
pub fn load_forge_config(workspace: &str) -> nemesis_forge::config::ForgeConfig {
    nemesis_forge::config::load_forge_config(
        &Path::new(workspace)
            .join("config")
            .join("config.forge.json"),
    )
}

/// `forge.config.set` 允许的 dot-path 白名单（7 键，2026-11-08 配置页补全
/// 批次 2 用户拍板 B-5 裁剪：只铺这些键，其余 27+ 管线调优键不导出；
/// 2026-11-24 自学习铺路批次三：`artifacts.auto_skill` 随线 B 蒸馏退役
/// 移出白名单）。值域检查在 [`forge_advanced_config_set`] 内逐路径做。
const FORGE_CONFIG_SET_PATHS: &[&str] = &[
    "replay_auto_ingest",
    "test.judge_model",
    "test.judge_threshold",
    "optimize.budget_tokens",
    "reflection.use_llm",
    "validation.auto_validate",
    "collection.max_experiences",
];

/// defaults ⊕ raw 深合并（raw 优先；raw 独有键原样保留，不抹）。side-file
/// 可能是旧版 onboard 模板或手写最小集（如缺 test/optimize 整段）——投影
/// 补齐缺键让消费方拿到的对象总是全形，对齐 ForgeConfig 反序列化「缺段
/// 用 default」语义（load_forge_config）；UI 显示值 = 生效值。
fn deep_merge_over_defaults(
    defaults: &serde_json::Value,
    raw: &serde_json::Value,
) -> serde_json::Value {
    match (defaults, raw) {
        (serde_json::Value::Object(d), serde_json::Value::Object(r)) => {
            let mut out = d.clone();
            for (k, rv) in r {
                let merged = match out.get(k) {
                    Some(dv) => deep_merge_over_defaults(dv, rv),
                    None => rv.clone(),
                };
                out.insert(k.clone(), merged);
            }
            serde_json::Value::Object(out)
        }
        (_, r) => r.clone(),
    }
}

/// `forge.config.get`：defaults ⊕ raw 深合并投影（缺失文件 = 缺省档）。
/// 不做 typed round-trip——raw 的手改未知键在深合并中原样保留不被抹掉。
fn forge_advanced_config_get(workspace: &str) -> Result<Option<serde_json::Value>, String> {
    let path = nemesis_path::resolve_forge_config_path_in_workspace(Path::new(workspace));
    let defaults = serde_json::to_value(nemesis_forge::config::ForgeConfig::default())
        .map_err(|e| format!("failed to serialize default forge config: {}", e))?;
    if !path.exists() {
        return Ok(Some(
            serde_json::json!({ "config": defaults, "defaults": true }),
        ));
    }
    let s = nemesis_utils::fsutil::read_config_string(&path)
        .map_err(|e| format!("read {}: {e}", path.display()))?;
    let raw: serde_json::Value =
        serde_json::from_str(&s).map_err(|e| format!("parse {}: {e}", path.display()))?;
    let merged = deep_merge_over_defaults(&defaults, &raw);
    Ok(Some(
        serde_json::json!({ "config": merged, "defaults": false }),
    ))
}

/// 白名单单键值域检查（类型 + 语义界）。返回规整后的值（judge_model 空
/// 串规整为 null = 清除显式别名，回落 small_model → 主模型链）。
fn validate_forge_config_value(
    path: &str,
    value: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let bad = |expect: &str| format!("config path `{path}` expects {expect}");
    match path {
        "replay_auto_ingest" | "reflection.use_llm" | "validation.auto_validate" => {
            if !value.is_boolean() {
                return Err(bad("a boolean"));
            }
            Ok(value.clone())
        }
        "test.judge_model" => {
            // 字符串别名或 null（清除）；空串规整为 null（前端清空输入框
            // 语义 = 回落自动链，不留空别名）。
            if value.is_null() {
                return Ok(serde_json::Value::Null);
            }
            let s = value
                .as_str()
                .ok_or_else(|| bad("a model alias string or null"))?;
            let s = s.trim();
            if s.is_empty() {
                return Ok(serde_json::Value::Null);
            }
            Ok(serde_json::Value::String(s.to_string()))
        }
        "test.judge_threshold" => {
            let f = value.as_f64().ok_or_else(|| bad("a number in [0, 1]"))?;
            if !(0.0..=1.0).contains(&f) || !f.is_finite() {
                return Err(bad("a number in [0, 1]"));
            }
            Ok(serde_json::json!(f))
        }
        "optimize.budget_tokens" | "collection.max_experiences" => {
            let n = value
                .as_u64()
                .ok_or_else(|| bad("a non-negative integer"))?;
            if n == 0 {
                return Err(format!("config path `{path}` must be > 0"));
            }
            Ok(serde_json::json!(n))
        }
        _ => Err(format!(
            "unknown forge config path: {path} (allowed: {})",
            FORGE_CONFIG_SET_PATHS.join(", ")
        )),
    }
}

/// 在原始 JSON 对象上按 dot-path 设值（中间缺失段自动建 object）。
/// 白名单外路径进不来（调用方先过 [`validate_forge_config_value`]）。
fn set_forge_json_path(
    root: &mut serde_json::Value,
    path: &str,
    value: serde_json::Value,
) -> Result<(), String> {
    let parts: Vec<&str> = path.split('.').collect();
    let mut current = root;
    for (i, part) in parts.iter().enumerate() {
        if !current.is_object() {
            return Err(format!(
                "forge config path `{path}`: parent node is not an object"
            ));
        }
        if i == parts.len() - 1 {
            current[part] = value;
            return Ok(());
        }
        if !current[part].is_object() {
            current[part] = serde_json::json!({});
        }
        current = &mut current[part];
    }
    Ok(())
}

/// `forge.config.set`：白名单逐键值域检查 → side-file RMW（同族写串行锁
/// 在 update_json_file 内；缺失自动从缺省档落盘，learning.toggle 同款）。
/// 请求形态 `{values: {<path>: <value>, ...}}`；任一键非法 = 整批拒绝
/// （不落半批），Err 带具体路径。
fn forge_advanced_config_set(
    workspace: &str,
    data: &serde_json::Value,
) -> Result<Option<serde_json::Value>, String> {
    let values = data
        .get("values")
        .and_then(|v| v.as_object())
        .ok_or("missing or invalid 'values' object")?;
    if values.is_empty() {
        return Err("empty 'values' object".to_string());
    }
    let mut validated: Vec<(String, serde_json::Value)> = Vec::with_capacity(values.len());
    for (path, value) in values {
        if !FORGE_CONFIG_SET_PATHS.contains(&path.as_str()) {
            return Err(format!(
                "unknown forge config path: {path} (allowed: {})",
                FORGE_CONFIG_SET_PATHS.join(", ")
            ));
        }
        validated.push((path.clone(), validate_forge_config_value(path, value)?));
    }

    let forge_config_path =
        nemesis_path::resolve_forge_config_path_in_workspace(Path::new(workspace));
    super::config::update_json_file(&forge_config_path, |root| {
        for (path, value) in &validated {
            set_forge_json_path(root, path, value.clone())?;
        }
        Ok(())
    })?;
    tracing::info!(
        paths = %validated.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>().join(","),
        "[Forge] advanced config updated via dashboard"
    );
    Ok(Some(
        serde_json::json!({ "saved": true, "updated": validated.len() }),
    ))
}

/// `forge.replay_list`：失败重放待审区 + 已入库回归集全量。
fn forge_replay_list(workspace: &str) -> Result<Option<serde_json::Value>, String> {
    let (pending, confirmed) = nemesis_forge::replay::list_full(Path::new(workspace))?;
    let to_json = |cases: Vec<nemesis_forge::skill_tests::TestCase>| {
        cases
            .iter()
            .map(|c| {
                serde_json::json!({
                    "name": c.name,
                    "turns": c.turns.iter().map(|t| t.user.clone()).collect::<Vec<_>>(),
                    "expect": serde_json::to_value(&c.expect).unwrap_or_default(),
                })
            })
            .collect::<Vec<_>>()
    };
    Ok(Some(serde_json::json!({
        "pending": to_json(pending),
        "confirmed": to_json(confirmed),
    })))
}

/// judge / B 线反思共用的杂务模型回落链（v3.1 计划 §四/§五：small_model →
/// 主模型）。臂序：
///
/// 1. `forge.test.judge_model` 显式别名（非 "small_model"）= 钉死该模型；
/// 2. `agents.small_model` 通道；
/// 3. 当前默认模型。
///
/// 任一臂解析/构造失败 = warn 留痕自动降下一臂，绝不因缺配置失败；
/// 全部失败 = `Ok(None)`（调用方诚实跳过 / fail-closed）。
pub fn resolve_judge_caller(
    home: &str,
    workspace: &str,
    data_store: Option<&std::sync::Arc<nemesis_data::DataStore>>,
) -> Result<Option<std::sync::Arc<dyn nemesis_forge::reflector_llm::LLMCaller>>, String> {
    let cfg = crate::handlers::config::load_config(home)?;
    let forge_cfg = load_forge_config(workspace);

    let mut arms: Vec<String> = Vec::new();
    if let Some(a) = forge_cfg
        .test
        .judge_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "small_model")
    {
        arms.push(a.to_string());
    }
    if let Some(s) = cfg
        .agents
        .small_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        arms.push(s.to_string());
    }
    arms.push(String::new()); // 臂 3：默认模型（resolve 语义见下）

    resolve_caller_from_arms(&cfg, &arms, workspace, data_store, "judge")
}

/// 学习对话的杂务模型回落链（自学习铺路批次三；judge 链同构新臂）。
/// 臂序：`forge.learn.model` 显式别名 → `agents.small_model` → 主模型。
/// 降级纪律与 [`resolve_judge_caller`] 相同：warn 留痕逐臂回落，全败 =
/// `Ok(None)`。
pub fn resolve_learn_caller(
    home: &str,
    workspace: &str,
    data_store: Option<&std::sync::Arc<nemesis_data::DataStore>>,
) -> Result<Option<std::sync::Arc<dyn nemesis_forge::reflector_llm::LLMCaller>>, String> {
    let cfg = crate::handlers::config::load_config(home)?;
    let forge_cfg = load_forge_config(workspace);

    let mut arms: Vec<String> = Vec::new();
    if let Some(a) = forge_cfg
        .learn
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "small_model")
    {
        arms.push(a.to_string());
    }
    if let Some(s) = cfg
        .agents
        .small_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        arms.push(s.to_string());
    }
    arms.push(String::new()); // 臂 3：默认模型（resolve 语义见下）

    resolve_caller_from_arms(&cfg, &arms, workspace, data_store, "learn")
}

/// 学习对话回落链 caller（nemesisbot 侧 `ChainLearnCaller` 的 web 侧同构
/// 形态）：每阶段现场解析 [`resolve_learn_caller`]（learn.model →
/// small_model → 主模型）。存在动机：`models.set_default` 热切会经
/// `Forge::set_provider` 级联用主模型 bridge 覆盖启动时注入的
/// ChainLearnCaller——此类型给热切路径一个同语义的重装点，保证热切后
/// 对话仍走完整回落链而非钉死主模型。
pub struct LearnChainCaller {
    home: String,
    workspace: String,
    data_store: Option<std::sync::Arc<nemesis_data::DataStore>>,
}

impl LearnChainCaller {
    pub fn new(home: String, workspace: String) -> Self {
        Self {
            home,
            workspace,
            data_store: None,
        }
    }

    /// aux 账本归因（与启动装配同源；None = 不落账）。
    pub fn with_data_store(mut self, ds: Option<std::sync::Arc<nemesis_data::DataStore>>) -> Self {
        self.data_store = ds;
        self
    }
}

#[async_trait::async_trait]
impl nemesis_forge::reflector_llm::LLMCaller for LearnChainCaller {
    async fn chat(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        max_tokens: Option<i64>,
    ) -> Result<String, String> {
        let caller = resolve_learn_caller(&self.home, &self.workspace, self.data_store.as_ref())?
            .ok_or_else(|| {
            "learn caller chain resolved to none (all arms failed)".to_string()
        })?;
        caller.chat(system_prompt, user_prompt, max_tokens).await
    }
}

/// 回落链臂循环单一真相源（judge/learn 两链共用）：逐臂构造，失败 warn
/// 降下一臂，全败 `Ok(None)`。
fn resolve_caller_from_arms(
    cfg: &nemesis_config::Config,
    arms: &[String],
    workspace: &str,
    data_store: Option<&std::sync::Arc<nemesis_data::DataStore>>,
    tag: &str,
) -> Result<Option<std::sync::Arc<dyn nemesis_forge::reflector_llm::LLMCaller>>, String> {
    for arm in arms {
        match build_caller_for_ref(cfg, arm, workspace, data_store) {
            Ok(Some(caller)) => return Ok(Some(caller)),
            Ok(None) => {
                // 解析失败降下一臂——warn 留痕（臂名空串 = 默认模型）。
                let shown = if arm.is_empty() { "default" } else { arm };
                tracing::warn!("[Forge] {tag} caller arm '{shown}' unresolved; falling back");
            }
            Err(e) => {
                tracing::warn!("[Forge] {tag} caller arm '{arm}' failed: {e}; falling back");
            }
        }
    }
    Ok(None)
}

/// 按模型引用构造 LLMCaller（空串 = 当前默认模型）。解析/构造失败 = `Err`
///（带点名错误；逐臂回落语义由 [`resolve_caller_from_arms`] 消费）。S8：data_store
/// 经 [`crate::ForgeProviderBridge::with_data_store`] 挂 aux 账本（None = 不落账）。
fn build_caller_for_ref(
    cfg: &nemesis_config::Config,
    model_ref: &str,
    workspace: &str,
    data_store: Option<&std::sync::Arc<nemesis_data::DataStore>>,
) -> Result<Option<std::sync::Arc<dyn nemesis_forge::reflector_llm::LLMCaller>>, String> {
    let llm_ref = if model_ref.is_empty() {
        nemesis_config::get_effective_llm(Some(cfg))
    } else {
        model_ref.to_string()
    };
    let resolution = nemesis_config::resolve_model_config(cfg, &llm_ref).map_err(|e| {
        tracing::warn!("[Forge] caller resolve '{llm_ref}' failed: {e}");
        e.to_string()
    })?;
    let factory_cfg = nemesis_providers::factory::FactoryConfig {
        proxy: resolution.proxy.clone(),
        stream_mode: resolution.stream_mode.clone(),
        cache_breakpoints: resolution.cache_breakpoints,
        extra_body: resolution.extra_body.clone(),
        llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
        api_key: resolution.api_key.clone(),
        api_base: resolution.api_base.clone(),
        workspace: workspace.to_string(),
        connect_mode: resolution.connect_mode,
        protocol: resolution.protocol.clone(),
        timeout_secs: resolution.timeout_secs,
        account_id: String::new(),
        headers: std::collections::HashMap::new(),
    };
    let provider = nemesis_providers::factory::create_provider(&factory_cfg).map_err(|e| {
        tracing::warn!("[Forge] caller create '{llm_ref}' failed: {e}");
        e.to_string()
    })?;
    Ok(Some(std::sync::Arc::new(
        crate::ForgeProviderBridge::new(provider, resolution.model_name.clone())
            .with_data_store(data_store.cloned()),
    )))
}

// BUG-20261128-016：急停（estop）冻结门测试（reflect / test 两烧 token lane）。
#[cfg(test)]
mod forge_estop_tests;
