//! Memory handler — status/documents/vector operations + enhanced memory management.
//!
//! Commands: status, documents, document.get, document.save,
//!           env.check, env.setup, config.get, config.set,
//!           stats, entries.list, entries.search, entries.store,
//!           entries.get, entries.delete, entries.update,
//!           entries.quarantine_list, entries.quarantine_release,
//!           model.install

use crate::handlers::{
    get_opt_bool_loud, get_opt_f64_loud, get_opt_str_loud, get_opt_u64_loud, read_workspace_file,
    require_home, require_workspace, resolve_path, write_workspace_file,
};
// team.list 的 scope 提取是 get_opt_str 唯一消费点（team.* 随 board 进出）。
#[cfg(feature = "board")]
use crate::handlers::get_opt_str;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

// 隔离章键（批三）：与 nemesis_memory::quarantine::META_QUARANTINE
// 同源字面量——JSONL 直读臂在 memory feature 关闭时也要能识别既有章
// （章随 metadata 持久化，读面不依赖 manager 在场）。
#[cfg(feature = "memory")]
use nemesis_memory::quarantine::META_QUARANTINE;
#[cfg(not(feature = "memory"))]
const META_QUARANTINE: &str = "quarantine";

pub struct MemoryHandler;

/// team_memory 命令的 store 取用（team_memory 表在 master board.db，
/// 由 gateway 装配注入；board 服务缺席时诚实报错）。board 关 = 随 nemesis-board
/// 整体退出编译，team.* 四臂走未编译诚实分支。
#[cfg(feature = "board")]
fn require_team_memory_store(
    ctx: &RequestContext,
) -> Result<std::sync::Arc<nemesis_board::BoardStore>, String> {
    ctx.state
        .board
        .as_ref()
        .map(|svc| svc.store().clone())
        .ok_or_else(|| "board service not available".to_string())
}

#[async_trait::async_trait]
impl ModuleHandler for MemoryHandler {
    fn module_name(&self) -> &str {
        "memory"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "status",
            "documents",
            "document.get",
            "document.save",
            "env.check",
            "env.setup",
            "config.get",
            "config.set",
            "stats",
            "entries.list",
            "entries.search",
            "entries.store",
            "entries.get",
            "entries.delete",
            "entries.update",
            "entries.quarantine_list",
            "entries.quarantine_release",
            "model.install",
            "vector.status",
            "vector.search",
            "team.list",
            "team.search",
            "team.remove",
            "team.set_deprecated",
        ]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let workspace = require_workspace(ctx)?;
        let home = require_home(ctx)?;
        let config_dir = nemesis_path::workspace_config_dir(Path::new(workspace));

        match cmd {
            // Document memory (original) ---
            "status" => self.status(workspace, home, ctx),
            "documents" => self.documents(workspace),
            "document.get" => {
                let data = data.ok_or("missing data")?;
                let path = crate::handlers::get_str(&data, "path")?;
                self.document_get(workspace, &path)
            }
            "document.save" => {
                let data = data.ok_or("missing data")?;
                let path = crate::handlers::get_str(&data, "path")?;
                let content = crate::handlers::get_str(&data, "content")?;
                self.document_save(workspace, &path, &content)
            }

            // Enhanced memory: environment ---
            "env.check" => self.env_check(&config_dir, home),
            "env.setup" => self.env_setup(&config_dir, home, ctx).await,

            // Enhanced memory: configuration ---
            "config.get" => self.config_get(&config_dir, home),
            "config.set" => {
                let data = data.ok_or("missing data")?;
                self.config_set(&config_dir, home, &data, ctx)
            }

            // Enhanced memory: statistics & entries ---
            "stats" => self.stats(&config_dir, workspace),
            // 分页：缺省 offset=0 / limit=100（旧调用方零改动兼容）。
            "entries.list" => {
                let offset = data
                    .as_ref()
                    .and_then(|d| d.get("offset"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as usize;
                let limit = data
                    .as_ref()
                    .and_then(|d| d.get("limit"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(100) as usize;
                // BUG-20261208-057：无界 jsonl 全读移出 async worker 线程。
                let v = tokio::task::spawn_blocking({
                    let ws = workspace.to_string();
                    move || Self::entries_list(&ws, offset, limit)
                })
                .await
                .map_err(|e| format!("memory.entries_list task join failed: {e}"))??;
                Ok(v)
            }
            "entries.search" => {
                let data = data.ok_or("missing data")?;
                let query = crate::handlers::get_str(&data, "query")?;
                let limit = data.get("limit").and_then(|v| v.as_u64()).unwrap_or(10) as usize;
                self.entries_search(workspace, &query, limit, ctx).await
            }
            "entries.store" => {
                let data = data.ok_or("missing data")?;
                let content = crate::handlers::get_str(&data, "content")?;
                self.entries_store(workspace, &content, ctx).await
            }
            // 条目管理（自动记忆注入 TAB）：编辑必须取全量内容（list 截断
            // 200 字符），删除/更新配合前端的行内管理操作。
            "entries.get" => {
                let data = data.ok_or("missing data")?;
                let id = crate::handlers::get_str(&data, "id")?;
                self.entries_get(workspace, &id, ctx).await
            }
            "entries.delete" => {
                let data = data.ok_or("missing data")?;
                let id = crate::handlers::get_str(&data, "id")?;
                self.entries_delete(workspace, &id, ctx).await
            }
            "entries.update" => {
                let data = data.ok_or("missing data")?;
                let id = crate::handlers::get_str(&data, "id")?;
                let content = crate::handlers::get_str(&data, "content")?;
                self.entries_update(workspace, &id, &content, ctx).await
            }
            // 隔离管理面（批三）：清单（全内容 + 章）+ 人工放行
            // （摘章 → 召回恢复；episodic 臂归 memory_tools 工具面）。
            "entries.quarantine_list" => self.entries_quarantine_list(workspace, ctx).await,
            "entries.quarantine_release" => {
                let data = data.ok_or("missing data")?;
                let id = crate::handlers::get_str(&data, "id")?;
                self.entries_quarantine_release(&id, ctx).await
            }

            // Enhanced memory: model management ---
            "model.install" => {
                let data = data.ok_or("missing data")?;
                let tier = crate::handlers::get_str(&data, "tier")?;
                self.model_install(&config_dir, &tier, ctx).await
            }

            // Swarm.5：团队经验（team_memory 表，master board.db）---
            // board 关 = team_memory 存储随 nemesis-board 退出编译，四臂诚实报未编译。
            "team.list" => {
                #[cfg(feature = "board")]
                {
                    let store = require_team_memory_store(ctx)?;
                    let scope = data.as_ref().and_then(|d| get_opt_str(d, "scope"));
                    let include_deprecated = data
                        .as_ref()
                        .and_then(|d| d.get("include_deprecated"))
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let entries = store.list_team_memory(scope.as_deref(), include_deprecated)?;
                    Ok(Some(
                        serde_json::json!({ "entries": entries, "total": entries.len() }),
                    ))
                }
                #[cfg(not(feature = "board"))]
                {
                    Err("team_memory 未编译进本构建（board 关）".to_string())
                }
            }
            "team.search" => {
                #[cfg(feature = "board")]
                {
                    let store = require_team_memory_store(ctx)?;
                    let data = data.ok_or("missing data")?;
                    let query = crate::handlers::get_str(&data, "query")?;
                    let entries = store.search_team_memory(&query)?;
                    Ok(Some(
                        serde_json::json!({ "entries": entries, "total": entries.len() }),
                    ))
                }
                #[cfg(not(feature = "board"))]
                {
                    Err("team_memory 未编译进本构建（board 关）".to_string())
                }
            }
            "team.remove" => {
                #[cfg(feature = "board")]
                {
                    let store = require_team_memory_store(ctx)?;
                    let data = data.ok_or("missing data")?;
                    let id = data
                        .get("id")
                        .and_then(|v| v.as_i64())
                        .ok_or("missing field: id")?;
                    store.remove_team_memory(id)?;
                    Ok(Some(serde_json::json!({ "removed": true, "id": id })))
                }
                #[cfg(not(feature = "board"))]
                {
                    Err("team_memory 未编译进本构建（board 关）".to_string())
                }
            }
            "team.set_deprecated" => {
                #[cfg(feature = "board")]
                {
                    let store = require_team_memory_store(ctx)?;
                    let data = data.ok_or("missing data")?;
                    let id = data
                        .get("id")
                        .and_then(|v| v.as_i64())
                        .ok_or("missing field: id")?;
                    let deprecated = data
                        .get("deprecated")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true);
                    store.set_team_memory_deprecated(id, deprecated)?;
                    Ok(Some(
                        serde_json::json!({ "updated": true, "id": id, "deprecated": deprecated }),
                    ))
                }
                #[cfg(not(feature = "board"))]
                {
                    Err("team_memory 未编译进本构建（board 关）".to_string())
                }
            }

            // Legacy (kept for compatibility) ---
            "vector.status" => self.vector_status(workspace),
            "vector.search" => {
                let data = data.ok_or("missing data")?;
                let query = crate::handlers::get_str(&data, "query")?;
                self.entries_search(workspace, &query, 10, ctx).await
            }

            _ => Err(format!("unknown command: memory.{}", cmd)),
        }
    }
}

// Helper functions

/// Auto-detect plugin library path next to the current executable.
fn detect_plugin_path() -> Option<String> {
    nemesis_utils::find_plugin_library("plugin_onnx").map(|p| p.to_string_lossy().to_string())
}

/// Vector-store JSONL path — the MemoryManager's own persistence file.
///
/// MUST stay in lockstep with the gateway's manager construction
/// (`gateway.rs`: `memory_data_dir = <workspace>/memory_vector`, store
/// persists at `data_dir/vector/vector_store.jsonl`). The pre-fix handler
/// read/wrote `<workspace>/memory/vector/` instead — a parallel tree no
/// reader ever loaded, so Dashboard-stored entries were invisible to the
/// agent's memory_search and the auto-inject prefetch.
fn vector_store_jsonl_path(workspace: &str) -> PathBuf {
    PathBuf::from(workspace)
        .join("memory_vector")
        .join("vector")
        .join("vector_store.jsonl")
}

/// One-time migration: entries stored through the pre-fix Dashboard wrote to
/// `<workspace>/memory/vector/vector_store.jsonl`. Copy them to the manager's
/// load path (only when the target doesn't exist yet) so the path fix doesn't
/// orphan them — without this the fixed entries.list would show an empty list
/// for data the user can still see under the old tree.
fn migrate_legacy_vector_store(workspace: &str) {
    let legacy = PathBuf::from(workspace)
        .join("memory")
        .join("vector")
        .join("vector_store.jsonl");
    let target = vector_store_jsonl_path(workspace);
    if !legacy.is_file() || target.exists() {
        return;
    }
    let Some(parent) = target.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    match std::fs::copy(&legacy, &target) {
        Ok(_) => tracing::info!(
            "[Memory] migrated legacy vector store {} -> {}",
            legacy.display(),
            target.display()
        ),
        Err(e) => tracing::warn!("[Memory] legacy vector store migration failed: {}", e),
    }
}

/// 态势视图隔离区在押数（2026-12-05）。读路径单一真相源 =
/// `entries_quarantine_list` 同款双臂镜像（manager 在场且 vector 启用走
/// manager；否则 JSONL 摘章扫描——臂条件与 entries_store 同源，vector 关
/// 时 manager store 读空会假「为空」）。读失败 = None（security 侧投影
/// available:false 诚实降级，不猜 0）。唯一消费方 = security handler
/// `overview` 态势段——定义随消费方挂 security 闸（批 0 四组合矩阵实捕：
/// security-off 组合下 dead_code）。
#[cfg(feature = "security")]
pub(crate) async fn quarantine_count(
    workspace: &str,
    ctx: &crate::ws_router::RequestContext,
) -> Option<u64> {
    #[cfg(feature = "memory")]
    if let Some(mgr) = ctx.state.memory_manager.as_ref()
        && mgr.is_vector_enabled()
    {
        return mgr.list_quarantined().await.ok().map(|v| v.len() as u64);
    }
    let jsonl_path = vector_store_jsonl_path(workspace);
    // 逐行解码（BUG-20261222-006）：撕裂尾劈中多字节字符只损失该行，
    // 不整文件读失败静默 None（与 nemesis-memory VectorStore 同文件的
    // fallback 直读臂）。
    let Ok(raw) = std::fs::read(&jsonl_path) else {
        return None;
    };
    let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
    Some(
        lines
            .iter()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            // 章位键字面量与 META_QUARANTINE 同源（该 const cfg(memory) 门控，
            // 本函数两 feature 形态共用 fallback 臂）。
            .filter(|e| {
                e.get("metadata")
                    .and_then(|m| m.get("quarantine"))
                    .is_some()
            })
            .count() as u64,
    )
}

/// Read the `memory.enabled` field from the main config.json.
fn read_main_switch(home: &str) -> bool {
    let cfg_path = PathBuf::from(home).join("config.json");
    if !cfg_path.exists() {
        return false;
    }
    nemesis_utils::fsutil::read_config_string(&cfg_path)
        .ok()
        .and_then(|c| serde_json::from_str::<serde_json::Value>(&c).ok())
        .and_then(|v| {
            v.get("memory")
                .and_then(|m| m.get("enabled"))
                .and_then(|e| e.as_bool())
        })
        .unwrap_or(false)
}

/// Write the `memory.enabled` field in the main config.json.
/// 锁内包装：独立调用方（setup 臂）直接用本函数；已持写锁的调用方
/// （config_set）改调 [`set_main_switch_inner`]（Mutex 非重入，勿嵌套）。
fn set_main_switch(home: &str, enabled: bool) -> Result<(), String> {
    let _cfg_serial = nemesis_config::config_write_lock();
    set_main_switch_inner(home, enabled)
}

/// RMW 本体（load→改 memory.enabled→原子写回）。调用方必须持有
/// [`nemesis_config::config_write_lock`]。
fn set_main_switch_inner(home: &str, enabled: bool) -> Result<(), String> {
    let cfg_path = PathBuf::from(home).join("config.json");
    if !cfg_path.exists() {
        return Err(format!("config.json not found at {}", cfg_path.display()));
    }
    let content = nemesis_utils::fsutil::read_config_string(&cfg_path)
        .map_err(|e| format!("failed to read config: {}", e))?;
    let mut cfg: serde_json::Value =
        serde_json::from_str(&content).map_err(|e| format!("failed to parse config: {}", e))?;
    // BUG-20261228-089：顶层/段非对象此前静默跳过 insert、原样写回并返回
    // Ok（config.set main_enabled 假成功）。null = 空占位升格（044 口径）；
    // 其余非对象形状 loud 拒且不落盘。
    if cfg.is_null() {
        cfg = serde_json::json!({});
    }
    let obj = cfg
        .as_object_mut()
        .ok_or("config.json 顶层不是对象（写拒绝，文件未动）")?;
    let mem = obj
        .entry("memory".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if mem.is_null() {
        *mem = serde_json::json!({});
    }
    let mem = mem
        .as_object_mut()
        .ok_or("config.json 的 memory 段必须是对象（写拒绝，文件未动）")?;
    mem.insert("enabled".to_string(), serde_json::Value::Bool(enabled));
    let updated = serde_json::to_string_pretty(&cfg)
        .map_err(|e| format!("failed to serialize config: {}", e))?;
    // 统一原子写入（config.json 含 API key）。
    nemesis_utils::write_file_atomic(&cfg_path.to_string_lossy(), updated.as_bytes(), 0o600)
        .map_err(|e| format!("failed to write config: {}", e))?;
    Ok(())
}

/// Per-model install lock to prevent concurrent downloads.
fn install_locks() -> &'static std::sync::Mutex<HashSet<String>> {
    static INSTANCE: OnceLock<std::sync::Mutex<HashSet<String>>> = OnceLock::new();
    INSTANCE.get_or_init(|| std::sync::Mutex::new(HashSet::new()))
}

/// Global Mutex for JSONL append writes.
fn jsonl_write_lock() -> &'static std::sync::Mutex<()> {
    static INSTANCE: OnceLock<std::sync::Mutex<()>> = OnceLock::new();
    INSTANCE.get_or_init(|| std::sync::Mutex::new(()))
}

// Document memory (original commands)

/// 项2 P2：召回质量闸状态段（`memory.status` 消费）。
/// - manager 缺席（config memory.enabled=false）→ `available:false`；
/// - manager 在场 + gate 装配 → `available:true, enabled:true, stats:{...}`；
/// - manager 在场 + gate 未装配（默认关/诚实跳过）→ `available:true, enabled:false`
///   （闸统计只在 gateway 进程内存中，重启归零——诚实边界）。
fn recall_gate_status(ctx: &RequestContext) -> serde_json::Value {
    #[cfg(feature = "memory")]
    {
        match ctx.state.memory_manager.as_ref() {
            None => serde_json::json!({ "available": false }),
            Some(mgr) => {
                let stats = mgr.recall_gate_stats();
                serde_json::json!({
                    "available": true,
                    "enabled": stats.is_some(),
                    "stats": stats,
                })
            }
        }
    }
    #[cfg(not(feature = "memory"))]
    {
        let _ = ctx;
        serde_json::json!({ "available": false })
    }
}

impl MemoryHandler {
    fn status(
        &self,
        workspace: &str,
        home: &str,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let memory_dir = PathBuf::from(workspace).join("memory");
        let doc_count = if memory_dir.exists() {
            count_files_recursive(&memory_dir)
        } else {
            0
        };

        let em_config_path =
            nemesis_path::resolve_enhanced_memory_config_path_in_workspace(Path::new(workspace));
        let vector_enabled = if em_config_path.exists() {
            nemesis_memory::vector::embedding_config::load_embedding_config(
                &PathBuf::from(workspace).join("config"),
            )
            .enabled
        } else {
            false
        };

        let main_enabled = read_main_switch(home);

        // 项2 P2：召回质量闸统计（manager 装配的 gate 缺席 = enabled:false；
        // manager 本身缺席（memory.enabled=false）= available:false）。
        let recall_gate = recall_gate_status(ctx);

        Ok(Some(serde_json::json!({
            "document_memory": {
                "enabled": true,
                "document_count": doc_count,
                "directory_exists": memory_dir.exists(),
            },
            "vector_memory": {
                "enabled": vector_enabled,
                "main_enabled": main_enabled,
            },
            "recall_gate": recall_gate,
        })))
    }

    fn documents(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let memory_dir = PathBuf::from(workspace).join("memory");
        if !memory_dir.exists() {
            return Ok(Some(serde_json::json!({ "documents": [] })));
        }

        let mut docs = Vec::new();
        collect_files(workspace, "memory", &mut docs)?;
        Ok(Some(serde_json::json!({ "documents": docs })))
    }

    fn document_get(
        &self,
        workspace: &str,
        path: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let content = read_workspace_file(workspace, path)?;
        Ok(Some(serde_json::json!({
            "path": path,
            "content": content,
        })))
    }

    fn document_save(
        &self,
        workspace: &str,
        path: &str,
        content: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        write_workspace_file(workspace, path, content)?;
        Ok(Some(serde_json::json!({ "saved": true, "path": path })))
    }

    fn vector_status(&self, workspace: &str) -> Result<Option<serde_json::Value>, String> {
        let config_dir = nemesis_path::workspace_config_dir(Path::new(workspace));
        let emb_cfg = nemesis_memory::vector::embedding_config::load_embedding_config(&config_dir);
        Ok(Some(serde_json::json!({ "enabled": emb_cfg.enabled })))
    }
}

// Enhanced memory: environment

impl MemoryHandler {
    fn env_check(
        &self,
        config_dir: &Path,
        home: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let plugin = detect_plugin_path();
        let main_switch = read_main_switch(home);

        // Load unified embedding config (contains enabled + models)
        let emb_cfg = nemesis_memory::vector::embedding_config::load_embedding_config(config_dir);
        let sub_switch = emb_cfg.enabled;
        let active_tier = emb_cfg.active.clone();
        let emb_data_dir = nemesis_memory::vector::embedding_config::embedding_data_dir(config_dir);

        let mut models = serde_json::Map::new();
        for tier in &["large", "medium", "small"] {
            if let Some(mc) = emb_cfg.models.get(tier) {
                let model_dir = emb_data_dir.join(&mc.name);
                let model_file = model_dir.join("model.onnx");
                let tokenizer_file = model_dir.join("tokenizer.json");

                // Also check local_model_path if set
                let model_ready = if !mc.local_model_path.is_empty()
                    && std::path::Path::new(&mc.local_model_path).exists()
                {
                    true
                } else {
                    model_file.exists()
                };
                let tokenizer_ready = if !mc.local_tokenizer_path.is_empty()
                    && std::path::Path::new(&mc.local_tokenizer_path).exists()
                {
                    true
                } else {
                    tokenizer_file.exists()
                };

                models.insert(
                    tier.to_string(),
                    serde_json::json!({
                        "name": mc.name,
                        "dimension": mc.dimension,
                        "model_ready": model_ready,
                        "tokenizer_ready": tokenizer_ready,
                        "model_size": mc.model_size,
                    }),
                );
            }
        }

        // Overall status
        let active_model_ready = emb_cfg
            .models
            .get(&active_tier)
            .map(|mc| {
                if !mc.local_model_path.is_empty()
                    && std::path::Path::new(&mc.local_model_path).exists()
                {
                    true
                } else {
                    emb_data_dir.join(&mc.name).join("model.onnx").exists()
                }
            })
            .unwrap_or(false);

        let overall = if !main_switch {
            "disabled"
        } else if !sub_switch || plugin.is_none() || !active_model_ready {
            "degraded"
        } else {
            "ready"
        };

        Ok(Some(serde_json::json!({
            "plugin": {
                "found": plugin.is_some(),
                "path": plugin.unwrap_or_default(),
            },
            "main_switch": main_switch,
            "sub_switch": sub_switch,
            "active_tier": active_tier,
            "models": models,
            "overall": overall,
        })))
    }

    async fn env_setup(
        &self,
        config_dir: &Path,
        home: &str,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let hub = ctx.state.event_hub.clone();
        let config_dir_clone = config_dir.to_path_buf();
        let home_owned = home.to_string();

        // 单飞闸（横扫十期）：一键安装是全量流程（下载模型 + 写配置），
        // 并发双跑互踩下载产物与配置。专用键与 install_model 的 per-tier
        // 键共用同一把锁但互不冲突。
        {
            let mut locks = install_locks().lock().unwrap();
            if locks.contains("env_setup") {
                return Err("一键安装正在进行中，请等待完成".to_string());
            }
            locks.insert("env_setup".to_string());
        }

        let result = tokio::task::spawn_blocking(move || {
            // 1. Check plugin
            let _plugin_path = detect_plugin_path().ok_or_else(|| {
                hub.publish(
                    "memory-setup",
                    serde_json::json!({
                        "status": "error", "message": "Plugin not found"
                    }),
                );
                let filename = nemesis_utils::plugin_library_filename("plugin_onnx");
                format!("Plugin not found at {{exe_dir}}/plugins/{}", filename)
            })?;

            hub.publish(
                "memory-setup",
                serde_json::json!({
                    "status": "starting", "message": "正在准备模型文件..."
                }),
            );

            // 2. Download model files
            // BUG-20261218-007：严格读取——读不到现状就不许以 default 为底继续 RMW。
            let mut emb_cfg =
                nemesis_memory::vector::embedding_config::load_embedding_config_strict(
                    &config_dir_clone,
                )?;
            let (_model_dir, _dim) =
                nemesis_memory::vector::embedding_config::download_model_files(
                    &mut emb_cfg,
                    &config_dir_clone,
                )
                .map_err(|e| {
                    hub.publish(
                        "memory-setup",
                        serde_json::json!({
                            "status": "error", "message": format!("模型下载失败: {}", e)
                        }),
                    );
                    e
                })?;
            nemesis_memory::vector::embedding_config::save_embedding_config_checked(
                &emb_cfg,
                &config_dir_clone,
            )
            .map_err(|e| format!("embedding 配置写回失败: {e}"))?;

            // 3. Write enabled=true to unified config（写锁罩住 RMW 三连；
            // guard 不跨 await——模型下载已在上方完成，剩纯文件 IO）
            {
                let _cfg_serial = nemesis_config::config_write_lock();
                let mut emb_cfg =
                    nemesis_memory::vector::embedding_config::load_embedding_config_strict(
                        &config_dir_clone,
                    )?;
                emb_cfg.enabled = true;
                nemesis_memory::vector::embedding_config::save_embedding_config_checked(
                    &emb_cfg,
                    &config_dir_clone,
                )?;
            }

            hub.publish(
                "memory-setup",
                serde_json::json!({
                    "status": "complete", "message": "一键安装完成"
                }),
            );

            Ok::<(), String>(())
        })
        .await;

        // 先释放闸再处理 JoinError（panic 路径早退会把闸永久卡死）。
        {
            let mut locks = install_locks().lock().unwrap();
            locks.remove("env_setup");
        }
        let result = result.map_err(|e| format!("setup task panicked: {}", e))?;

        result?;

        // 4. Set main switch
        set_main_switch(&home_owned, true)?;

        Ok(Some(serde_json::json!({ "success": true })))
    }
}

// Enhanced memory: configuration

impl MemoryHandler {
    fn config_get(
        &self,
        config_dir: &Path,
        home: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let main_enabled = read_main_switch(home);

        // Load unified config (contains enabled + models + active tier)
        let emb_cfg = nemesis_memory::vector::embedding_config::load_embedding_config(config_dir);
        let sub_enabled = emb_cfg.enabled;
        let active_tier = emb_cfg.active.clone();

        // Read raw config file content
        // BUG-20261218-006：缺席回落空串（首装态），读取失败上抛——该原文
        // 是编辑器底稿，config.set 的 embedding_config_content 臂整文件替换，
        // 以空串为底保存会抹掉真实增强记忆配置（读不到现状就不许改）。
        let emb_path = config_dir.join("config.enhanced_memory.json");
        let embedding_config_content = if emb_path.exists() {
            nemesis_utils::fsutil::read_config_string(&emb_path)
                .map_err(|e| format!("config.enhanced_memory.json 读取失败: {e}"))?
        } else {
            String::new()
        };

        Ok(Some(serde_json::json!({
            "main_enabled": main_enabled,
            "sub_enabled": sub_enabled,
            "active_tier": active_tier,
            // BUG-20261209-015：此前硬编码 0.7/10——UI 滑杆加载的值永远
            // 是默认值，保存又被 config.set 丢弃。现读真实持久化值
            // （EmbeddingConfig serde default 与旧硬编码一致，存量配置
            // 文件零迁移）。
            "similarity_threshold": emb_cfg.similarity_threshold,
            "max_results": emb_cfg.max_results,
            // (UI entry gap): auto-inject flags for the
            // "自动记忆注入" card. Read by agent_factory at AgentLoop build
            // time — changes take effect after the Agent restarts.
            "auto_inject": emb_cfg.auto_inject,
            "auto_inject_top_k": emb_cfg.auto_inject_top_k,
            "embedding_config_content": embedding_config_content,
        })))
    }

    fn config_set(
        &self,
        config_dir: &Path,
        home: &str,
        data: &serde_json::Value,
        ctx: &crate::ws_router::RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        // re-review: every switch key below validates loudly
        // (present-but-mistyped → Err, absent/null → unchanged) instead of
        // silently ignoring wrong types — sandbox `set_config` convention.
        // 写串行锁：本臂对 config.json（set_main_switch_inner）与
        // config.enhanced_memory.json（下方多组 load→改→save）都是 RMW，
        // 锁罩全臂防并发写臂丢更新（同类横扫）。
        let _cfg_serial = nemesis_config::config_write_lock();
        // Main switch
        if let Some(enabled) = get_opt_bool_loud(data, "main_enabled")? {
            set_main_switch_inner(home, enabled)?;
            if !enabled && let Some(mgr) = ctx.state.memory_manager.as_ref() {
                mgr.set_vector_enabled(false);
            }
        }

        // Sub switch (write via unified config + runtime control)
        if let Some(enabled) = get_opt_bool_loud(data, "sub_enabled")? {
            if enabled {
                // Check model files before enabling
                let emb_cfg =
                    nemesis_memory::vector::embedding_config::load_embedding_config_strict(
                        config_dir,
                    )?;
                let emb_data_dir =
                    nemesis_memory::vector::embedding_config::embedding_data_dir(config_dir);
                let model_ready = emb_cfg
                    .models
                    .get(&emb_cfg.active)
                    .map(|mc| {
                        if !mc.local_model_path.is_empty()
                            && std::path::Path::new(&mc.local_model_path).exists()
                        {
                            true
                        } else {
                            emb_data_dir.join(&mc.name).join("model.onnx").exists()
                        }
                    })
                    .unwrap_or(false);
                if !model_ready {
                    return Err("当前激活的模型尚未下载，请先安装模型后再启用强化记忆".to_string());
                }
            }
            let mut emb_cfg =
                nemesis_memory::vector::embedding_config::load_embedding_config_strict(config_dir)?;
            emb_cfg.enabled = enabled;
            nemesis_memory::vector::embedding_config::save_embedding_config_checked(
                &emb_cfg, config_dir,
            )?;
            // Runtime control
            if let Some(mgr) = ctx.state.memory_manager.as_ref() {
                if enabled {
                    if let Err(e) = mgr.init_vector_store_from_config(config_dir) {
                        // Init failed → rollback config
                        // BUG-20261218-007：回滚臂同样严格化——读/写失败并入主错误。
                        let mut emb_cfg =
                            nemesis_memory::vector::embedding_config::load_embedding_config_strict(
                                config_dir,
                            )
                            .map_err(|re| {
                                format!("向量存储初始化失败: {e}；回滚读取也失败: {re}")
                            })?;
                        emb_cfg.enabled = false;
                        nemesis_memory::vector::embedding_config::save_embedding_config_checked(
                            &emb_cfg, config_dir,
                        )
                        .map_err(|re| format!("向量存储初始化失败: {e}；回滚写入也失败: {re}"))?;
                        return Err(format!("向量存储初始化失败: {}", e));
                    }
                } else {
                    mgr.set_vector_enabled(false);
                }
            }
        }

        // Active tier
        if let Some(tier) = get_opt_str_loud(data, "active_tier")? {
            let mut emb_cfg =
                nemesis_memory::vector::embedding_config::load_embedding_config_strict(config_dir)?;
            emb_cfg.active = tier.to_string();
            nemesis_memory::vector::embedding_config::save_embedding_config_checked(
                &emb_cfg, config_dir,
            )?;
        }

        // (UI entry gap): auto-inject flags. Persisted into
        // config.enhanced_memory.json (same EmbeddingConfig the factory
        // reads). NOT runtime-hot: agent_factory reads them once at
        // AgentLoop build time (set_memory_inject), so the UI card tells the
        // user to restart the Agent (agent.stop → agent.start) after saving.
        if let Some(v) = get_opt_bool_loud(data, "auto_inject")? {
            let mut emb_cfg =
                nemesis_memory::vector::embedding_config::load_embedding_config_strict(config_dir)?;
            emb_cfg.auto_inject = v;
            nemesis_memory::vector::embedding_config::save_embedding_config_checked(
                &emb_cfg, config_dir,
            )?;
        }
        if let Some(v) = get_opt_u64_loud(data, "auto_inject_top_k")? {
            // Range check (1..=10): values outside would either disable the
            // feature (0) or blow the prompt budget (huge). Wrong types are
            // already rejected by get_opt_u64_loud above.
            if !(1..=10).contains(&v) {
                return Err(format!("auto_inject_top_k 必须在 1-10 之间（收到 {}）", v));
            }
            let mut emb_cfg =
                nemesis_memory::vector::embedding_config::load_embedding_config_strict(config_dir)?;
            emb_cfg.auto_inject_top_k = v as usize;
            nemesis_memory::vector::embedding_config::save_embedding_config_checked(
                &emb_cfg, config_dir,
            )?;
        }

        // BUG-20261209-015：similarity_threshold / max_results 持久化臂。
        // 此前 Dashboard 滑杆保存的这两个键被整臂静默丢弃（config.set 不
        // 读、config.get 回硬编码、StoreConfig 构造硬编码——三段死管线）。
        // 写入路径 loud 校验（在场但越界/错型拒绝，缺席不动）；生效时机
        // 与 active_tier 同族：下一次向量库 init（网关重启/子记忆开关）
        // 时经 StoreConfig 构造消费。UI 滑杆域 [0.1,1.0]×[1,50]，后端
        // 校验域 [0,1]×[1,50]（比 UI 宽容：CLI/直调面不比 UI 窄）。
        if let Some(v) = get_opt_f64_loud(data, "similarity_threshold")? {
            if !(0.0..=1.0).contains(&v) {
                return Err(format!("similarity_threshold 必须在 0-1 之间（收到 {v}）"));
            }
            let mut emb_cfg =
                nemesis_memory::vector::embedding_config::load_embedding_config_strict(config_dir)?;
            emb_cfg.similarity_threshold = v;
            nemesis_memory::vector::embedding_config::save_embedding_config_checked(
                &emb_cfg, config_dir,
            )?;
        }
        if let Some(v) = get_opt_u64_loud(data, "max_results")? {
            if !(1..=50).contains(&v) {
                return Err(format!("max_results 必须在 1-50 之间（收到 {v}）"));
            }
            let mut emb_cfg =
                nemesis_memory::vector::embedding_config::load_embedding_config_strict(config_dir)?;
            emb_cfg.max_results = v as usize;
            nemesis_memory::vector::embedding_config::save_embedding_config_checked(
                &emb_cfg, config_dir,
            )?;
        }

        // Embedding config content (full overwrite of config.enhanced_memory.json)
        if let Some(content) = get_opt_str_loud(data, "embedding_config_content")? {
            let emb_path = config_dir.join("config.enhanced_memory.json");
            // Typed 解析预检（BUG-20261115-037）：非法内容若落盘，loader 侧
            // from_str::<EmbeddingConfig> 失败会**静默回落 default**——编辑器
            // 存进一份坏 JSON = 配置无声丢失。loud 拒绝让坏内容停在编辑器；
            // 与 loader 同型同源（字段 serde default，仅拒类型失配字段）。
            // BUG-20261122-007：`[]`（或标量）对全 default struct 是
            // 「typed 解析成功但语义全默认」（visit_seq 零元素臂）——原预检
            // 放行落盘「保存成功」，加载期才被 loader 侧形状闸（BUG-20261122-003）
            // error! 臂拒收，保存/加载口径分裂。object 形状闸前置对齐。
            let emb_value: serde_json::Value = serde_json::from_str(&content).map_err(|e| {
                format!("embedding 配置解析失败（拒绝写入，防加载期静默回落默认值）: {e}")
            })?;
            if let Err(e) = nemesis_utils::json_shape::ensure_object(&emb_value, "embedding config")
            {
                return Err(format!(
                    "embedding 配置形状非法（拒绝写入，防加载期全默认静默）: {e}"
                ));
            }
            serde_json::from_value::<nemesis_memory::vector::embedding_config::EmbeddingConfig>(
                emb_value,
            )
            .map_err(|e| {
                format!("embedding 配置解析失败（拒绝写入，防加载期静默回落默认值）: {e}")
            })?;
            // 原子写家族（BUG-20261115-037）：裸 std::fs::write 直写终路径，
            // 写一半（进程被杀/磁盘满）残留半截 JSON → load 回落 default →
            // 下一次无关的 RMW 保存把默认配置固化覆写。同文件 typed 臂
            // save_embedding_config 已走 write_file_atomic（其注释即本失败链），
            // 本臂是漏网——同形补齐。
            nemesis_utils::write_file_atomic(
                &emb_path.to_string_lossy(),
                content.as_bytes(),
                0o644,
            )
            .map_err(|e| format!("write embedding config error: {}", e))?;
        }

        Ok(Some(serde_json::json!({ "updated": true })))
    }
}

// Enhanced memory: statistics & entries

impl MemoryHandler {
    pub(crate) fn stats(
        &self,
        config_dir: &Path,
        workspace: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        let memory_dir = PathBuf::from(workspace).join("memory");

        // Vector/episodic/graph live under the MemoryManager's data_dir
        // (`<workspace>/memory_vector/`, see gateway.rs) — NOT under
        // `<workspace>/memory/`. Pre-fix stats counted the wrong tree, so
        // real agent-written episodic/graph data showed as 0.
        migrate_legacy_vector_store(workspace);
        let mgr_dir = PathBuf::from(workspace).join("memory_vector");

        // Vector entries: count lines in vector_store.jsonl
        let vector_jsonl = mgr_dir.join("vector").join("vector_store.jsonl");
        let vector_entries = count_jsonl_lines(&vector_jsonl);

        // Episodic: count files under episodic/
        let episodic_dir = mgr_dir.join("episodic");
        let (episodic_sessions, episodic_episodes) = count_episodic(&episodic_dir);

        // Graph: count lines in entities.jsonl and triples.jsonl
        let graph_dir = mgr_dir.join("graph");
        let graph_entities = count_jsonl_lines(&graph_dir.join("entities.jsonl"));
        let graph_triples = count_jsonl_lines(&graph_dir.join("triples.jsonl"));

        // Memory entries: total files in memory/
        let memory_entries = if memory_dir.exists() {
            count_files_recursive(&memory_dir)
        } else {
            0
        };

        // Active tier and dimension from embedding config
        let emb_cfg = nemesis_memory::vector::embedding_config::load_embedding_config(config_dir);
        let active_tier = emb_cfg.active.clone();
        let vector_dimension = emb_cfg
            .models
            .get(&active_tier)
            .map(|mc| mc.dimension)
            .unwrap_or(0);

        Ok(Some(serde_json::json!({
            "memory_entries": memory_entries,
            "episodic_sessions": episodic_sessions,
            "episodic_episodes": episodic_episodes,
            "graph_entities": graph_entities,
            "graph_triples": graph_triples,
            "vector_entries": vector_entries,
            "vector_dimension": vector_dimension,
            "active_tier": active_tier,
        })))
    }

    /// 不持实例状态——关联函数形态，供 spawn_blocking 闭包直接调用
    /// （BUG-20261208-057：无界 jsonl 全读移出 async worker）。
    fn entries_list(
        workspace: &str,
        offset: usize,
        limit: usize,
    ) -> Result<Option<serde_json::Value>, String> {
        migrate_legacy_vector_store(workspace);
        let jsonl_path = vector_store_jsonl_path(workspace);
        if !jsonl_path.exists() {
            return Ok(Some(serde_json::json!({ "entries": [], "total": 0 })));
        }

        // 逐行解码（BUG-20261222-006）：撕裂尾只损失自身，不整文件 Err。
        let raw = std::fs::read(&jsonl_path)
            .map_err(|e| format!("failed to read vector store: {}", e))?;
        let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);

        let mut entries = Vec::new();
        for line in &lines {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) {
                entries.push(truncate_entry_content(entry));
            }
        }

        let total = entries.len();
        // Return most recent first (last in file), then page.
        entries.reverse();
        let page: Vec<serde_json::Value> = entries.into_iter().skip(offset).take(limit).collect();

        Ok(Some(
            serde_json::json!({ "entries": page, "total": total, "offset": offset }),
        ))
    }

    async fn entries_search(
        &self,
        workspace: &str,
        query: &str,
        limit: usize,
        ctx: &crate::ws_router::RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        // Live MemoryManager with vector store active → semantic search
        // through the same index the agent's memory_search / auto-inject
        // prefetch use (single truth source). Falls back to the keyword
        // substring scan over the persisted JSONL below when no manager
        // exists (memory.enabled=false) or the vector store is off.
        #[cfg(feature = "memory")]
        if let Some(mgr) = ctx.state.memory_manager.as_ref()
            && mgr.is_vector_enabled()
        {
            let result = mgr
                .search(query, None, limit)
                .await
                .map_err(|e| format!("search error: {}", e))?;
            let results: Vec<serde_json::Value> = result
                .entries
                .iter()
                .map(|se| {
                    truncate_entry_content(serde_json::json!({
                        "id": se.entry.id,
                        "type": se.entry.typ.to_string(),
                        "content": se.entry.content,
                        "metadata": se.entry.metadata,
                        "tags": se.entry.tags,
                        "score": se.score,
                        "created_at": se.entry.created_at.to_rfc3339(),
                        "updated_at": se.entry.updated_at.to_rfc3339(),
                    }))
                })
                .collect();
            let total = results.len();
            return Ok(Some(serde_json::json!({
                "query": query, "results": results, "total": total, "search_type": "semantic"
            })));
        }

        migrate_legacy_vector_store(workspace);
        let jsonl_path = vector_store_jsonl_path(workspace);
        if !jsonl_path.exists() {
            return Ok(Some(serde_json::json!({
                "query": query, "results": [], "total": 0, "search_type": "keyword"
            })));
        }

        // BUG-20261208-057：无界 jsonl 全读 + 逐行 parse 是重同步 IO/CPU，
        // 移出 async worker 线程。
        let query_lower = query.to_lowercase();
        let mut results: Vec<serde_json::Value> = tokio::task::spawn_blocking({
            let p = jsonl_path.clone();
            move || -> Result<Vec<serde_json::Value>, String> {
                // 逐行解码（BUG-20261222-006）：撕裂尾只损失自身。
                let raw =
                    std::fs::read(&p).map_err(|e| format!("failed to read vector store: {}", e))?;
                let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
                let mut results: Vec<serde_json::Value> = Vec::new();

                for line in &lines {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    if let Ok(entry) = serde_json::from_str::<serde_json::Value>(line) {
                        // 隔离章过滤：JSONL 直读臂与 manager 臂同口径（召回面
                        // 不见隔离条目；章随 metadata 持久化）。
                        if entry
                            .get("metadata")
                            .and_then(|m| m.get(META_QUARANTINE))
                            .is_some()
                        {
                            continue;
                        }
                        let text = entry
                            .get("content")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_lowercase();

                        if text.contains(&query_lower) {
                            results.push(truncate_entry_content(entry));
                        }
                    }
                }
                Ok(results)
            }
        })
        .await
        .map_err(|e| format!("memory.entries_search task join failed: {e}"))??;

        let total = results.len();
        results.truncate(limit);

        Ok(Some(serde_json::json!({
            "query": query, "results": results, "total": total, "search_type": "keyword"
        })))
    }

    async fn entries_store(
        &self,
        workspace: &str,
        content: &str,
        ctx: &crate::ws_router::RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        // Live MemoryManager with vector store active → single truth source:
        // store_entry embeds the content, adds it to the in-memory index
        // (immediately visible to the agent's memory_search AND the auto-inject
        // prefetch) and persists via the adapter at the manager's own JSONL.
        // Pre-fix this command raw-appended to <workspace>/memory/vector/ —
        // a path no reader ever loaded.
        // 隔离批：走 store_entry_checked——命中照常入库（隔离态），
        // 命中章投影给前端做诚实回执。
        #[cfg(feature = "memory")]
        if let Some(mgr) = ctx.state.memory_manager.as_ref()
            && mgr.is_vector_enabled()
        {
            let entry = nemesis_memory::types::Entry::new(
                nemesis_memory::types::MemoryType::LongTerm,
                content.to_string(),
            );
            let (id, hit) = mgr
                .store_entry_checked(entry)
                .await
                .map_err(|e| format!("store entry error: {}", e))?;
            let quarantine = hit.as_ref().map(|r| {
                serde_json::json!({
                    "reason": r.reason, "matched": r.matched,
                    "at": r.at, "source": r.source,
                })
            });
            return Ok(Some(serde_json::json!({
                "id": id, "stored": true,
                "quarantined": hit.is_some(),
                "quarantine": quarantine,
            })));
        }
        // Manager present but vector off → fall through to the raw
        // append: the in-memory general store (LocalStore) is not
        // persisted, so the JSONL at the load path is the only durable
        // copy — it is re-embedded when the sub-switch re-initializes
        // the vector store.

        migrate_legacy_vector_store(workspace);
        let jsonl_path = vector_store_jsonl_path(workspace);

        // Ensure directory exists
        if let Some(parent) = jsonl_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("failed to create dir: {}", e))?;
        }

        let id = uuid::Uuid::new_v4().to_string();
        let now = chrono::Local::now().to_rfc3339();

        // 隔离批（fallback 臂同源）：manager 在场（vector 关）也过内容闸
        // ——命中照常落 JSONL 但盖章（章随 metadata 持久化，召回面识别）。
        let mut metadata = serde_json::Map::new();
        let mut quarantined = false;
        #[cfg(feature = "memory")]
        if let Some(mgr) = ctx.state.memory_manager.as_ref()
            && let Some(record) = mgr.scan_content_public(content, "wsapi")
        {
            metadata.insert(
                META_QUARANTINE.to_string(),
                serde_json::Value::String(record.encode()),
            );
            quarantined = true;
        }

        let entry = serde_json::json!({
            "id": id,
            "type": "long_term",
            "content": content,
            "metadata": metadata,
            "tags": [],
            "score": 0.0,
            "created_at": now,
            "updated_at": now,
        });

        let mut line =
            serde_json::to_string(&entry).map_err(|e| format!("serialize error: {}", e))?;
        line.push('\n');

        // BUG-20261208-057：落盘 append 移出 async worker（写锁一并移入
        // 阻塞线程，guard 不再占用 async 上下文）。
        tokio::task::spawn_blocking({
            let p = jsonl_path.clone();
            move || -> Result<(), String> {
                // Lock to prevent concurrent appends
                let _guard = jsonl_write_lock().lock().unwrap();
                // 撕裂尾修复（BUG-20261222-006）：append 前补齐无换行尾巴
                // 不粘连；句柄 read+append 并申请（append 句柄 Windows 无读权限）。
                let mut file = std::fs::OpenOptions::new()
                    .read(true)
                    .create(true)
                    .append(true)
                    .open(&p)
                    .map_err(|e| format!("failed to open file: {}", e))?;
                let _ = nemesis_utils::file::repair_torn_tail(&mut file);
                file.write_all(line.as_bytes())
                    .map_err(|e| format!("failed to write: {}", e))?;
                Ok(())
            }
        })
        .await
        .map_err(|e| format!("memory.entries_store task join failed: {e}"))??;

        Ok(Some(serde_json::json!({
            "id": id, "stored": true, "quarantined": quarantined,
        })))
    }

    /// Fetch ONE entry with FULL content (`entries.list` truncates content to
    /// 200 chars for display — editing must work on the true bytes).
    /// Manager online → `mgr.get`; otherwise read the JSONL directly (same
    /// durability reasoning as `entries_store`'s fallback path).
    async fn entries_get(
        &self,
        workspace: &str,
        id: &str,
        ctx: &crate::ws_router::RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        #[cfg(feature = "memory")]
        if let Some(mgr) = ctx.state.memory_manager.as_ref()
            && mgr.is_vector_enabled()
        {
            let entry = mgr
                .get(id)
                .await
                .map_err(|e| format!("get entry error: {}", e))?;
            let json = entry
                .map(|e| serde_json::to_value(&e))
                .transpose()
                .map_err(|e| format!("serialize entry error: {}", e))?;
            return Ok(Some(serde_json::json!({ "entry": json })));
        }

        migrate_legacy_vector_store(workspace);
        let jsonl_path = vector_store_jsonl_path(workspace);
        if !jsonl_path.exists() {
            return Ok(Some(serde_json::json!({ "entry": null })));
        }
        // BUG-20261208-057：无界 jsonl 全读 + parse 移出 async worker 线程。
        let hit = tokio::task::spawn_blocking({
            let p = jsonl_path.clone();
            let id = id.to_string();
            move || -> Result<Option<serde_json::Value>, String> {
                // 逐行解码（BUG-20261222-006）：撕裂尾只损失自身。
                let raw =
                    std::fs::read(&p).map_err(|e| format!("failed to read vector store: {}", e))?;
                let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
                for line in &lines {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(entry) = serde_json::from_str::<serde_json::Value>(trimmed)
                        && entry.get("id").and_then(|v| v.as_str()) == Some(id.as_str())
                    {
                        return Ok(Some(entry));
                    }
                }
                Ok(None)
            }
        })
        .await
        .map_err(|e| format!("memory.entries_get task join failed: {e}"))??;
        Ok(Some(serde_json::json!({ "entry": hit })))
    }

    /// Delete one entry by id. Manager online with vector enabled → route
    /// through the manager (in-memory index + persistence, immediately
    /// invisible to memory_search AND the auto-inject prefetch); otherwise
    /// line-level rewrite of the JSONL (tmp + rename, same as the raw-append
    /// fallback's durability level).
    async fn entries_delete(
        &self,
        workspace: &str,
        id: &str,
        ctx: &crate::ws_router::RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        #[cfg(feature = "memory")]
        if let Some(mgr) = ctx.state.memory_manager.as_ref()
            && mgr.is_vector_enabled()
        {
            let deleted = mgr
                .delete(id)
                .await
                .map_err(|e| format!("delete entry error: {}", e))?;
            return Ok(Some(serde_json::json!({ "id": id, "deleted": deleted })));
        }

        migrate_legacy_vector_store(workspace);
        let jsonl_path = vector_store_jsonl_path(workspace);
        if !jsonl_path.exists() {
            return Ok(Some(serde_json::json!({ "id": id, "deleted": false })));
        }
        // BUG-20261208-057：无界 jsonl 全读 + 行级重写是重同步 IO/CPU，
        // 移出 async worker 线程。
        let removed = tokio::task::spawn_blocking({
            let p = jsonl_path.clone();
            let id = id.to_string();
            move || -> Result<bool, String> {
                // 逐行解码（BUG-20261222-006）：撕裂尾读失败不再静默 0 删；
                // 解析失败行随 kept 原样保留（删除只作用于解析出的目标行）。
                let raw =
                    std::fs::read(&p).map_err(|e| format!("failed to read vector store: {}", e))?;
                let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
                let mut removed = false;
                let mut kept = String::new();
                for line in &lines {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let is_target = serde_json::from_str::<serde_json::Value>(trimmed)
                        .ok()
                        .and_then(|e| e.get("id").and_then(|v| v.as_str()).map(|s| s == id))
                        .unwrap_or(false);
                    if is_target {
                        removed = true;
                        continue;
                    }
                    kept.push_str(trimmed);
                    kept.push('\n');
                }
                if removed {
                    let _guard = jsonl_write_lock().lock().unwrap();
                    // 原子重写——委托统一 helper（BUG-20261118-152 横向同族：固定
                    // `jsonl.tmp` 临时名在跨进程并发写者（多实例部署）下互踩可把
                    // 半截 JSONL 提交成正式向量库文件。nemesis-memory crate 同族
                    // persist 已在 BUG-20261025-59 收编，本 handler 副本漏网）。
                    nemesis_utils::write_file_atomic(&p.to_string_lossy(), kept.as_bytes(), 0o644)
                        .map_err(|e| format!("failed to rewrite {}: {e}", p.display()))?;
                }
                Ok(removed)
            }
        })
        .await
        .map_err(|e| format!("memory.entries_delete task join failed: {e}"))??;
        Ok(Some(serde_json::json!({ "id": id, "deleted": removed })))
    }

    /// Update an entry's content = delete + re-store (the stored vector must
    /// be regenerated from the new content, so this REQUIRES the embedding
    /// pipeline). Editing the offline JSONL would write a stale vector that
    /// silently poisons semantic search — loud error instead.
    async fn entries_update(
        &self,
        workspace: &str,
        id: &str,
        content: &str,
        ctx: &crate::ws_router::RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        #[cfg(feature = "memory")]
        if let Some(mgr) = ctx.state.memory_manager.as_ref()
            && mgr.is_vector_enabled()
        {
            let deleted = mgr
                .delete(id)
                .await
                .map_err(|e| format!("update entry error: {}", e))?;
            if !deleted {
                return Err(format!("entry not found: {}", id));
            }
            let entry = nemesis_memory::types::Entry::new(
                nemesis_memory::types::MemoryType::LongTerm,
                content.to_string(),
            );
            // 隔离批：编辑 = 内容变更 → 重新过内容闸（store_entry_checked
            // 语义同 entries_store；命中照常入库隔离态 + 章投影）。
            let (new_id, hit) = mgr
                .store_entry_checked(entry)
                .await
                .map_err(|e| format!("store entry error: {}", e))?;
            let quarantine = hit.as_ref().map(|r| {
                serde_json::json!({
                    "reason": r.reason, "matched": r.matched,
                    "at": r.at, "source": r.source,
                })
            });
            return Ok(Some(serde_json::json!({
                "id": new_id, "updated": true,
                "quarantined": hit.is_some(),
                "quarantine": quarantine,
            })));
        }
        let _ = workspace;
        Err("强化记忆未启用，无法编辑条目（需要重新生成向量）；可删除后重新添加".to_string())
    }

    /// 隔离清单（管理面）：manager 在场走 `list_quarantined`（keyword +
    /// vector 合并视图，全内容不截断章）；manager 缺席回落 JSONL 直扫
    /// （quarantine 章键过滤——章随 metadata 持久化，读面不依赖 manager）。
    async fn entries_quarantine_list(
        &self,
        workspace: &str,
        ctx: &crate::ws_router::RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        // 臂条件与 entries_store 同源镜像：manager 在场且 vector 启用才走
        // manager 臂——vector 关时 store 落 JSONL（回嵌延迟），list/release
        // 若仍走 manager 臂会读到空 store 假「隔离区为空」（e2e 实录）。
        #[cfg(feature = "memory")]
        if let Some(mgr) = ctx.state.memory_manager.as_ref()
            && mgr.is_vector_enabled()
        {
            let entries = mgr
                .list_quarantined()
                .await
                .map_err(|e| format!("quarantine list error: {}", e))?;
            let items: Vec<serde_json::Value> = entries
                .iter()
                .map(|e| {
                    truncate_entry_content(serde_json::json!({
                        "id": e.id,
                        "type": e.typ.to_string(),
                        "content": e.content,
                        "metadata": e.metadata,
                        "tags": e.tags,
                        "created_at": e.created_at.to_rfc3339(),
                        "updated_at": e.updated_at.to_rfc3339(),
                    }))
                })
                .collect();
            let total = items.len();
            return Ok(Some(
                serde_json::json!({ "entries": items, "total": total }),
            ));
        }

        migrate_legacy_vector_store(workspace);
        let jsonl_path = vector_store_jsonl_path(workspace);
        if !jsonl_path.exists() {
            return Ok(Some(serde_json::json!({ "entries": [], "total": 0 })));
        }
        // BUG-20261208-057：无界 jsonl 全读 + parse 移出 async worker 线程。
        let items: Vec<serde_json::Value> = tokio::task::spawn_blocking({
            let p = jsonl_path.clone();
            move || -> Result<Vec<serde_json::Value>, String> {
                // 逐行解码（BUG-20261222-006）：撕裂尾只损失自身。
                let raw =
                    std::fs::read(&p).map_err(|e| format!("failed to read vector store: {}", e))?;
                let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
                let mut items: Vec<serde_json::Value> = Vec::new();
                for line in &lines {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    if let Ok(entry) = serde_json::from_str::<serde_json::Value>(line)
                        && entry
                            .get("metadata")
                            .and_then(|m| m.get(META_QUARANTINE))
                            .is_some()
                    {
                        items.push(truncate_entry_content(entry));
                    }
                }
                Ok(items)
            }
        })
        .await
        .map_err(|e| format!("memory.entries_quarantine_list task join failed: {e}"))??;
        let total = items.len();
        Ok(Some(
            serde_json::json!({ "entries": items, "total": total }),
        ))
    }

    /// 人工放行：摘章（manager 在场走 `release_quarantined` 双存储同步；
    /// manager 缺席 = JSONL 行级改写摘章）。未隔离/不存在 = 诚实错误。
    async fn entries_quarantine_release(
        &self,
        id: &str,
        ctx: &crate::ws_router::RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        // 臂条件与 entries_store 同源镜像（见 entries_quarantine_list 注记）。
        #[cfg(feature = "memory")]
        if let Some(mgr) = ctx.state.memory_manager.as_ref()
            && mgr.is_vector_enabled()
        {
            let record = mgr
                .release_quarantined(id)
                .await
                .map_err(|e| format!("quarantine release error: {}", e))?;
            return Ok(Some(serde_json::json!({
                "id": id,
                "released": record.is_some(),
                "quarantine": record,
            })));
        }

        // manager 缺席：JSONL 行级改写（与 entries_delete 同款原子重写纪律）。
        let workspace = require_workspace(ctx)?;
        migrate_legacy_vector_store(workspace);
        let jsonl_path = vector_store_jsonl_path(workspace);
        if !jsonl_path.exists() {
            return Ok(Some(serde_json::json!({ "id": id, "released": false })));
        }
        // BUG-20261208-057：无界 jsonl 全读 + 行级摘章重写移出 async worker。
        let released = tokio::task::spawn_blocking({
            let p = jsonl_path.clone();
            let id = id.to_string();
            move || -> Result<bool, String> {
                // 逐行解码（BUG-20261222-006）：撕裂尾读失败不再静默 0 放行；
                // 解析失败行随 kept 原样保留（改写只作用于解析出的目标行）。
                let raw =
                    std::fs::read(&p).map_err(|e| format!("failed to read vector store: {}", e))?;
                let (lines, _invalid) = nemesis_utils::file::decode_jsonl_lines(&raw);
                let mut released = false;
                let mut kept = String::new();
                for line in &lines {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let mut parsed = serde_json::from_str::<serde_json::Value>(trimmed).ok();
                    let is_target = parsed
                        .as_ref()
                        .and_then(|e| e.get("id").and_then(|v| v.as_str()).map(|s| s == id))
                        .unwrap_or(false);
                    if is_target
                        && let Some(entry) = parsed.as_mut()
                        && let Some(metadata) =
                            entry.get_mut("metadata").and_then(|m| m.as_object_mut())
                        && metadata.remove(META_QUARANTINE).is_some()
                    {
                        released = true;
                        kept.push_str(
                            &serde_json::to_string(entry)
                                .map_err(|e| format!("serialize error: {e}"))?,
                        );
                        kept.push('\n');
                        continue;
                    }
                    kept.push_str(trimmed);
                    kept.push('\n');
                }
                if released {
                    let _guard = jsonl_write_lock().lock().unwrap();
                    nemesis_utils::write_file_atomic(&p.to_string_lossy(), kept.as_bytes(), 0o644)
                        .map_err(|e| format!("failed to rewrite {}: {e}", p.display()))?;
                }
                Ok(released)
            }
        })
        .await
        .map_err(|e| format!("memory.entries_quarantine_release task join failed: {e}"))??;
        Ok(Some(serde_json::json!({ "id": id, "released": released })))
    }
}

// Enhanced memory: model management

impl MemoryHandler {
    async fn model_install(
        &self,
        config_dir: &Path,
        tier: &str,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        // Validate tier
        if !["large", "medium", "small"].contains(&tier) {
            return Err(format!(
                "unknown tier: '{}'. Must be large, medium, or small.",
                tier
            ));
        }

        // Acquire per-tier install lock
        {
            let mut locks = install_locks().lock().unwrap();
            if locks.contains(tier) {
                return Err(format!("{}模型正在安装中，请稍候", tier));
            }
            locks.insert(tier.to_string());
        }

        let hub = ctx.state.event_hub.clone();
        let config_dir_clone = config_dir.to_path_buf();
        let tier_owned = tier.to_string();

        let result = tokio::task::spawn_blocking(move || {
            hub.publish(
                "memory-setup",
                serde_json::json!({
                    "status": "starting",
                    "message": format!("正在下载{}模型...", tier_owned)
                }),
            );

            let mut emb_cfg =
                nemesis_memory::vector::embedding_config::load_embedding_config_strict(
                    &config_dir_clone,
                )?;

            // Temporarily set active to the requested tier
            let original_active = emb_cfg.active.clone();
            emb_cfg.active = tier_owned.clone();

            match nemesis_memory::vector::embedding_config::download_model_files(
                &mut emb_cfg,
                &config_dir_clone,
            ) {
                Ok((_model_dir, dim)) => {
                    // Restore original active and save
                    emb_cfg.active = original_active;
                    nemesis_memory::vector::embedding_config::save_embedding_config_checked(
                        &emb_cfg,
                        &config_dir_clone,
                    )
                    .map_err(|e| format!("embedding 配置写回失败: {e}"))?;

                    hub.publish(
                        "memory-setup",
                        serde_json::json!({
                            "status": "complete",
                            "message": format!("{}模型安装完成 (dim={})", tier_owned, dim)
                        }),
                    );

                    Ok(serde_json::json!({ "success": true, "tier": tier_owned, "dimension": dim }))
                }
                Err(e) => {
                    // Restore and save even on failure
                    emb_cfg.active = original_active;
                    // BUG-20261218-007：失败路径恢复臂——写失败只丢 active 恢复，
                    // warn 不吞主错误（主错误已上抛）。
                    if let Err(re) =
                        nemesis_memory::vector::embedding_config::save_embedding_config_checked(
                            &emb_cfg,
                            &config_dir_clone,
                        )
                    {
                        tracing::warn!("[memory] model.install 失败路径回写也失败: {re}");
                    }

                    hub.publish(
                        "memory-setup",
                        serde_json::json!({
                            "status": "error",
                            "message": format!("{}模型安装失败: {}", tier_owned, e)
                        }),
                    );
                    Err(format!("model install failed: {}", e))
                }
            }
        })
        .await;

        // Release lock——先释放再处理 JoinError（panic 路径 `?` 早退会把
        // per-tier 闸永久卡死，横扫十期）。
        {
            let mut locks = install_locks().lock().unwrap();
            locks.remove(tier);
        }

        let result = result.map_err(|e| format!("install task panicked: {}", e))?;

        result.map(Some)
    }
}

// File system utilities

/// Recursively collect files under a directory.
fn collect_files(
    workspace: &str,
    base_relative: &str,
    output: &mut Vec<serde_json::Value>,
) -> Result<(), String> {
    let dir = resolve_path(workspace, base_relative)?;
    if !dir.exists() {
        return Ok(());
    }
    let read_dir = std::fs::read_dir(&dir).map_err(|e| format!("failed to read dir: {}", e))?;
    // read_dir 顺序是平台实现细节（NTFS 字典序 vs ext4
    // 哈希序）——文件浏览器列表直回前端，逐层显式排序钉死遍历序（DFS +
    // 层内字典序 = 输出全局确定）。
    let mut entries: Vec<_> = read_dir
        .collect::<Result<_, _>>()
        .map_err(|e: std::io::Error| format!("failed to read entry: {}", e))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        let relative = if base_relative.is_empty() {
            name.clone()
        } else {
            format!("{}/{}", base_relative, name)
        };
        if path.is_dir() {
            // 链接条目不跟进（BUG-20261110-059 同族）：Path::is_dir() 跟随
            // 链接，工作区内链接环下无限递归栈溢出。
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            collect_files(workspace, &relative, output)?;
        } else {
            let size = path.metadata().map(|m| m.len()).unwrap_or(0);
            output.push(serde_json::json!({
                "path": relative,
                "size": size,
                "type": "file",
            }));
        }
    }
    Ok(())
}

/// Count files recursively in a directory.
fn count_files_recursive(dir: &std::path::Path) -> usize {
    let mut count = 0;
    if let Ok(read_dir) = std::fs::read_dir(dir) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            // 链接条目不跟进（BUG-20261110-059 同族）：Path::is_dir() 跟随
            // 链接，工作区内链接环下无限递归栈溢出。
            if entry.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                continue;
            }
            if path.is_dir() {
                count += count_files_recursive(&path);
            } else {
                count += 1;
            }
        }
    }
    count
}

/// Count non-empty lines in a JSONL file.
fn count_jsonl_lines(path: &std::path::Path) -> usize {
    if !path.exists() {
        return 0;
    }
    // 逐行解码（BUG-20261222-006）：撕裂尾文件计数不再静默 0。
    std::fs::read(path)
        .map(|raw| nemesis_utils::file::decode_jsonl_lines(&raw).0.len())
        .unwrap_or(0)
}

/// Truncate the content field of an entry to 200 chars for listing.
fn truncate_entry_content(mut entry: serde_json::Value) -> serde_json::Value {
    let content = entry
        .get("content")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    if let Some(c) = content
        && c.len() > 200
    {
        // Truncate at the nearest char boundary ≤ 200 bytes. Slicing at a
        // fixed byte index lands inside multibyte UTF-8 chars (e.g. Chinese
        // in memory content) and panics.
        let mut end = 200;
        while !c.is_char_boundary(end) {
            end -= 1;
        }
        entry.as_object_mut().map(|o| {
            o.insert(
                "content".to_string(),
                serde_json::Value::String(format!("{}...", &c[..end])),
            )
        });
    }
    entry
}

/// Count episodic sessions and episodes.
fn count_episodic(dir: &std::path::Path) -> (usize, usize) {
    if !dir.exists() {
        return (0, 0);
    }
    let mut sessions = 0;
    let mut episodes = 0;
    if let Ok(read_dir) = std::fs::read_dir(dir) {
        for entry in read_dir.flatten() {
            let path = entry.path();
            if path.is_dir() {
                sessions += 1;
                if let Ok(files) = std::fs::read_dir(&path) {
                    for f in files.flatten() {
                        if f.path().is_file() {
                            episodes += 1;
                        }
                    }
                }
            } else if path.is_file() {
                // Flat file in episodic dir also counts as an episode
                episodes += 1;
                sessions += 1;
            }
        }
    }
    (sessions, episodes)
}

#[cfg(all(test, feature = "memory"))]
mod tests;

// (, quality-hardening goal 冲刺 web): manager-dependent
// arms + offline model-install success + helper edge cases.
#[cfg(all(test, feature = "memory"))]
mod s10b_tests;

// AGT 覆盖率批次：team_memory 命令组（board 注入）、
// legacy 向量库一次性迁移拷贝、entries.get/delete 的 store 缺失与空行臂、
// test-fixture 嵌入注入的语义 search/get/delete 全链。结构性豁免见
// agt_tests 文件头注。board 关 = team_memory 组随 nemesis-board 退出编译，
// 整个测试文件（硬依赖 BoardService 槽）一起退出。
#[cfg(all(test, feature = "memory", feature = "board"))]
mod agt_tests;
