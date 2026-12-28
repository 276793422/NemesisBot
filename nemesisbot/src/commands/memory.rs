//! Memory command - manage enhanced memory system.
//!
//! Subcommands: enable, disable, status.
//!
//! The main switch lives in `config.json: memory.enabled`.
//! The sub-switch lives in `config.enhanced_memory.json: enabled`.
//!
//! Plugin is always auto-detected at `{exe_dir}/plugins/` (platform-specific filename).

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::common;

// ---------------------------------------------------------------------------
// Clap subcommands
// ---------------------------------------------------------------------------

#[derive(clap::Subcommand)]
pub enum MemoryAction {
    /// Enable enhanced memory (requires plugin library in plugins/)
    Enable,
    /// Disable enhanced memory
    Disable,
    /// Show memory system status
    Status,
}

// ---------------------------------------------------------------------------
// Command dispatch
// ---------------------------------------------------------------------------

pub async fn run(action: MemoryAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);

    match action {
        MemoryAction::Enable => cmd_enable(&home).await,
        MemoryAction::Disable => cmd_disable(&home),
        MemoryAction::Status => cmd_status(&home),
    }
}

// ---------------------------------------------------------------------------
// Enable
// ---------------------------------------------------------------------------

async fn cmd_enable(home: &Path) -> Result<()> {
    let cfg_path = common::config_path(home);
    let em_cfg_path = common::enhanced_memory_config_path(home);
    let config_dir = em_cfg_path.parent().unwrap_or(home);

    // Ensure config directories exist
    if let Some(parent) = em_cfg_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating config dir {}", parent.display()))?;
    }

    // --- Step 1: Verify plugin library exists ---
    let plugin_path = detect_plugin_path().ok_or_else(|| {
        let label = nemesis_utils::plugin_library_label();
        let filename = nemesis_utils::plugin_library_filename("plugin_onnx");
        anyhow::anyhow!(
            "Plugin {} not found. Enhanced memory requires {}.\n\
             Expected location: {{exe_dir}}/plugins/{}",
            label,
            filename,
            filename
        )
    })?;
    println!("Plugin found: {}", plugin_path);

    // --- Step 2: Verify model files are installed ---
    let emb_cfg = nemesis_memory::vector::embedding_config::load_embedding_config(config_dir);
    let (_, dim) =
        nemesis_memory::vector::embedding_config::resolve_model_files(&emb_cfg, config_dir)
            .map_err(|e| anyhow::anyhow!("{}. 请先运行 nemesisbot memory install 下载模型", e))?;
    println!("Model files ready (dim={})", dim);

    // --- Step 3: Write config.enhanced_memory.json with enabled=true ---
    // BUG-20261218-007：严格读取 + Result 保存——写失败不再谎报成功。
    let mut emb_cfg =
        nemesis_memory::vector::embedding_config::load_embedding_config_strict(config_dir)
            .map_err(anyhow::Error::msg)?;
    emb_cfg.enabled = true;
    nemesis_memory::vector::embedding_config::save_embedding_config_checked(&emb_cfg, config_dir)
        .map_err(anyhow::Error::msg)?;
    println!("Enhanced memory config saved");

    // --- Step 4: Set config.json memory.enabled = true ---
    set_main_switch(&cfg_path, true)?;

    // --- Summary ---
    println!();
    println!("Enhanced memory ENABLED");
    println!("  Main switch:     config.json → memory.enabled = true");
    println!(
        "  Sub-switch:      {} → enabled = true",
        em_cfg_path.display()
    );
    println!("  Plugin:          {}", plugin_path);
    println!("  Dimension:       {}", dim);
    println!();
    println!("Restart the gateway to apply changes: nemesisbot gateway");

    Ok(())
}

// ---------------------------------------------------------------------------
// Disable
// ---------------------------------------------------------------------------

fn cmd_disable(home: &Path) -> Result<()> {
    let cfg_path = common::config_path(home);
    let em_cfg_path = common::enhanced_memory_config_path(home);

    if !cfg_path.exists() {
        bail!("Config file not found: {}", cfg_path.display());
    }

    set_main_switch(&cfg_path, false)?;

    // Also set sub-switch to false via unified config
    let config_dir = em_cfg_path.parent().unwrap_or(home);
    // BUG-20261218-007：严格读取 + Result 保存——写失败不再谎报成功。
    let mut emb_cfg =
        nemesis_memory::vector::embedding_config::load_embedding_config_strict(config_dir)
            .map_err(anyhow::Error::msg)?;
    emb_cfg.enabled = false;
    nemesis_memory::vector::embedding_config::save_embedding_config_checked(&emb_cfg, config_dir)
        .map_err(anyhow::Error::msg)?;

    println!("Enhanced memory DISABLED");
    println!("  config.json → memory.enabled = false");
    println!();
    println!("Restart the gateway to apply changes: nemesisbot gateway");

    Ok(())
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

fn cmd_status(home: &Path) -> Result<()> {
    let cfg_path = common::config_path(home);
    let em_cfg_path = common::enhanced_memory_config_path(home);

    // 1. Main switch
    let main_enabled = read_main_switch(&cfg_path);

    println!("Enhanced Memory Status");
    println!("─────────────────────────────────────");
    println!(
        "  Main switch:    {} ({})",
        if main_enabled { "ENABLED" } else { "DISABLED" },
        cfg_path.display()
    );

    // 2. Sub-switch
    let sub_enabled = if em_cfg_path.exists() {
        match nemesis_utils::fsutil::read_config_string(&em_cfg_path) {
            Ok(content) => match serde_json::from_str::<Value>(&content) {
                Ok(cfg) => {
                    let enabled = cfg
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    println!(
                        "  Sub-switch:     {} ({})",
                        if enabled { "ENABLED" } else { "DISABLED" },
                        em_cfg_path.display()
                    );
                    enabled
                }
                Err(e) => {
                    println!("  Sub-switch:     PARSE ERROR ({})", e);
                    false
                }
            },
            Err(e) => {
                println!("  Sub-switch:     READ ERROR ({})", e);
                false
            }
        }
    } else {
        println!(
            "  Sub-switch:     NOT CONFIGURED ({})",
            em_cfg_path.display()
        );
        false
    };

    // 3. Check plugin DLL
    let plugin_path = detect_plugin_path();
    match &plugin_path {
        Some(p) => println!("  Plugin DLL:     {} [OK]", p),
        None => println!("  Plugin DLL:     NOT FOUND [MISSING]"),
    }

    // 4. Check model files
    let config_dir = em_cfg_path.parent().unwrap_or(home);
    let emb_data_dir = nemesis_memory::vector::embedding_config::embedding_data_dir(config_dir);
    let has_model = emb_data_dir.exists() && has_onnx_files(&emb_data_dir);
    println!(
        "  Model files:    {} [{}]",
        emb_data_dir.display(),
        common::status_icon(has_model)
    );

    // 4b. 召回质量闸配置面（项2 P2）。CLI 是独立进程——闸统计（召回/保留/
    // 丢弃率）只活在运行中 gateway 的内存里，此处只回读配置形态；活体计数
    // 走 Dashboard Memory 页（memory.status WSAPI）。
    let gate = read_recall_gate_config(&cfg_path);
    match gate {
        Some(g) if g.enabled => {
            let model = if g.model.is_empty() {
                "agents.small_model 回落链".to_string()
            } else {
                g.model.clone()
            };
            println!(
                "  Recall gate:    ENABLED (model={model}, min_candidates={})",
                g.min_candidates
            );
        }
        Some(_) => println!("  Recall gate:    DISABLED (memory.recall_gate.enabled = false)"),
        None => println!("  Recall gate:    NOT CONFIGURED (memory.recall_gate 缺席 = 关)"),
    }

    // 5. Overall status
    println!("─────────────────────────────────────");
    if main_enabled && sub_enabled && plugin_path.is_some() && has_model {
        println!("  Overall:        READY (semantic search active)");
    } else if main_enabled {
        println!("  Overall:        DEGRADED (keyword search only)");
        if !sub_enabled {
            println!("                   Reason: sub-switch disabled (previous init failure?)");
        }
        if plugin_path.is_none() {
            println!("                   Reason: plugin DLL not found");
        }
        if !has_model {
            println!("                   Reason: model files not downloaded");
        }
    } else {
        println!("  Overall:        DISABLED (memory.enabled = false in config.json)");
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Read the `memory.enabled` field from the main config.json.
fn read_main_switch(cfg_path: &Path) -> bool {
    if !cfg_path.exists() {
        return false;
    }
    nemesis_utils::fsutil::read_config_string(cfg_path)
        .ok()
        .and_then(|content| serde_json::from_str::<Value>(&content).ok())
        .and_then(|v| {
            v.get("memory")
                .and_then(|m| m.get("enabled"))
                .and_then(|e| e.as_bool())
        })
        .unwrap_or(false)
}

/// `memory.recall_gate` 配置回读（CLI status 配置面；项2 P2）。
fn read_recall_gate_config(cfg_path: &Path) -> Option<nemesis_config::RecallGateConfig> {
    if !cfg_path.exists() {
        return None;
    }
    nemesis_utils::fsutil::read_config_string(cfg_path)
        .ok()
        .and_then(|content| serde_json::from_str::<Value>(&content).ok())
        .and_then(|v| v.get("memory").and_then(|m| m.get("recall_gate")).cloned())
        .and_then(|g| serde_json::from_value::<nemesis_config::RecallGateConfig>(g).ok())
}

/// Set the `memory.enabled` field in the main config.json.
fn set_main_switch(cfg_path: &Path, enabled: bool) -> Result<()> {
    if !cfg_path.exists() {
        bail!("Config file not found: {}", cfg_path.display());
    }

    let content = nemesis_utils::fsutil::read_config_string(cfg_path)
        .with_context(|| format!("reading {}", cfg_path.display()))?;

    let mut cfg: Value = serde_json::from_str(&content)
        .with_context(|| format!("parsing {}", cfg_path.display()))?;

    // BUG-20261228-089：顶层/段非对象此前静默跳过 insert、原样写回并返回
    // Ok（`memory enable|disable` 假成功）。null = 空占位升格（044 口径）；
    // 其余非对象形状 loud 拒且不落盘。
    if cfg.is_null() {
        cfg = serde_json::json!({});
    }
    let obj = cfg
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("config.json 顶层不是 JSON 对象（写拒绝，文件未动）"))?;
    let mem = obj
        .entry("memory".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if mem.is_null() {
        *mem = serde_json::json!({});
    }
    let mem = mem.as_object_mut().ok_or_else(|| {
        anyhow::anyhow!("config.json 的 memory 段不是 JSON 对象（写拒绝，文件未动）")
    })?;
    mem.insert("enabled".to_string(), Value::Bool(enabled));

    let updated = serde_json::to_string_pretty(&cfg).context("serializing config")?;
    // 统一原子写入。
    nemesis_utils::write_file_atomic(&cfg_path.to_string_lossy(), updated.as_bytes(), 0o600)
        .map_err(anyhow::Error::msg)
        .with_context(|| format!("writing {}", cfg_path.display()))?;

    Ok(())
}

/// Auto-detect plugin library next to the current executable.
fn detect_plugin_path() -> Option<String> {
    nemesis_utils::find_plugin_library("plugin_onnx").map(|p| p.to_string_lossy().to_string())
}

/// Check if any.onnx files exist under the given directory (recursively).
fn has_onnx_files(dir: &Path) -> bool {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if has_onnx_files(&path) {
                    return true;
                }
            } else if path.extension().is_some_and(|e| e == "onnx") {
                return true;
            }
        }
    }
    false
}

// (孤儿测试修复（测试基建）, quality-hardening goal 冲刺) cmd_* 签名重构（去掉 Paths
// 参数、改用 common:*_path）时 `#[cfg(test)] mod tests;` 声明被一并删除，
// memory/tests.rs 沦为孤儿文件（LH=0 / 全文件 MISS）。本行恢复声明；测试
// 侧同步改为新签名。
#[cfg(test)]
mod tests;
