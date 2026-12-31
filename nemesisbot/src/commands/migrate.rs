//! Migrate command - migrate from OpenClaw format to NemesisBot.
//!
//! Uses nemesis_migrate crate for config conversion and workspace migration.

use crate::common;
use anyhow::Result;
use std::path::{Path, PathBuf};

#[derive(clap::Parser)]
pub struct MigrateOptions {
    /// Show what would be migrated without making changes
    #[arg(long)]
    pub dry_run: bool,

    /// Only migrate configuration files
    #[arg(long)]
    pub config_only: bool,

    /// Only migrate workspace files (prompts, skills, etc.)
    #[arg(long)]
    pub workspace_only: bool,

    /// Skip confirmation prompt
    #[arg(long)]
    pub force: bool,

    /// Path to OpenClaw home directory (default: auto-detect)
    #[arg(long)]
    pub openclaw_home: Option<String>,

    /// Re-sync workspace files even if target exists
    #[arg(long)]
    pub refresh: bool,

    /// Override NemesisBot home directory
    #[arg(long)]
    pub nemesisbot_home: Option<String>,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Detect the OpenClaw installation directory.
fn detect_openclaw_home(override_path: &Option<String>) -> Option<PathBuf> {
    if let Some(path) = override_path {
        let p = PathBuf::from(path);
        if p.exists() {
            return Some(p);
        }
        return None;
    }

    // Check OPENCLAW_HOME env var first
    if let Ok(home) = std::env::var("OPENCLAW_HOME") {
        let p = PathBuf::from(&home);
        if p.exists() {
            return Some(p);
        }
    }

    // Check ~/.openclaw
    if let Some(home) = dirs::home_dir() {
        let openclaw = home.join(".openclaw");
        if openclaw.exists() {
            return Some(openclaw);
        }
    }

    None
}

/// Backup a file by copying to.bak
fn backup_file(path: &Path) -> Result<()> {
    if path.exists() {
        let bak = path.with_extension(
            path.extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string()
                + ".bak",
        );
        std::fs::copy(path, &bak)?;
    }
    Ok(())
}

/// src 与 dst 内容相同（幂等短路判定，BUG-20261205-039）。
/// 读侧任一失败按「不同」处理——保守走备份+覆盖原路径。
fn files_identical(src: &Path, dst: &Path) -> bool {
    if !dst.exists() {
        return false;
    }
    match (std::fs::read(src), std::fs::read(dst)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// persona 三件套源定位。
///
/// OpenClaw 的真实布局把人格文件写在 **workspace 根**（上游 agent-create.ts
/// 用 `workspaceRoot.write(DEFAULT_IDENTITY_FILENAME)`）；旧实现读 home 根，
/// 真实布局下永远读不到，迁移后 bot 仍用 onboard 模板占位人格。现约定：
/// 源 = workspace 根优先、home 根回落（兼容旧版/手工放置布局）。
fn resolve_persona_src(openclaw_home: &Path, name: &str) -> Option<PathBuf> {
    let in_ws = openclaw_home.join("workspace").join(name);
    if in_ws.exists() {
        return Some(in_ws);
    }
    let at_root = openclaw_home.join(name);
    at_root.exists().then_some(at_root)
}

/// Write the converted config to `cfg_path`.
///
/// 既有 config 不再被整体覆盖——先读现有配置，经
/// `nemesis_migrate::merge_config` 按「现有优先」合并（模型按 model_name
/// 去重保留现有、已启用通道不动、禁用通道由迁移值回填），再落盘合并
/// 结果。旧形态把转换结果直接写盘，用户迁移前配好的模型/密钥/通道全部
/// 丢失（只剩.bak 可手工捞回）——「Try merge」注释是空 stub。
/// 落盘统一走 `write_file_atomic`（唯一临时名 + rename），
/// 半路崩溃不再留半截 config.json。
/// 返回 `Ok(true)` = 与既有配置合并过；`Ok(false)` = 全新写入（或既有文件
/// 不是合法 JSON，警告后由迁移值覆盖，.bak 由函数内备份兜底）。
/// 覆盖前备份 + BUG-20261231-017 幂等短路（重跑同源迁移时既有内容与合并
/// 产物字节相同 → 跳过备份+写盘，保住首跑的「迁移前原始备份」）都在
/// 函数内完成——短路判定必须先于备份，职责不可再拆回调用方。
fn write_migrated_config(cfg_path: &Path, incoming: &serde_json::Value) -> Result<bool> {
    let mut merged = incoming.clone();
    let mut merged_with_existing = false;
    let mut existing_content: Option<String> = None;
    if cfg_path.exists() {
        let content = nemesis_utils::fsutil::read_config_string(cfg_path).map_err(|e| {
            anyhow::anyhow!("reading existing config {}: {}", cfg_path.display(), e)
        })?;
        match serde_json::from_str::<serde_json::Value>(&content) {
            // BUG-20261123-038 同族：合法 JSON 但顶层非对象（手改坏
            // `[...]`/`"..."`/标量）不进合并——预填 `existing["model_list"] =
            // ...` 的 is_none() 守卫对非对象恒真会 IndexMut panic，且即便
            // 不炸，merge 后的非对象形态也会把迁移模型整体静默丢掉（违反
            // 「模型跟着迁移走」承诺）。与「不是合法 JSON」同命运：警告 +
            // 迁移值覆盖（.bak 由函数内备份兜底）。
            Ok(mut existing) if existing.is_object() => {
                // merge_config 契约是「只并入既有结构，不补建
                // 缺失键」（crate 覆盖测试钉死）。最小化既有配置（无 model_list
                // 键/键为 null）会让全部迁移模型静默丢失——迁移承诺是「模型跟着
                // 迁移走」，这层是调用方策略：合并前把 incoming 的模型预填进
                // 缺失的 model_list。channels 刻意不预填：给无 channels 段的
                // config 强插 enabled:true 的 web 通道 = 替用户开 8080 端口。
                let models_missing = existing
                    .get("model_list")
                    .map(|v| v.is_null())
                    .unwrap_or(true);
                if models_missing
                    && let Some(models) = merged.get("model_list").and_then(|v| v.as_array())
                    && !models.is_empty()
                {
                    existing["model_list"] = merged["model_list"].clone();
                }
                nemesis_migrate::merge_config(&mut existing, &merged);
                // BUG-20261213-046：合并后 existing llm 查无条目而 incoming
                // llm 可解析时采信 incoming——细节见 docs/BUG_FIX。
                repair_merged_llm(&mut existing, &merged);
                merged = existing;
                merged_with_existing = true;
            }
            Ok(_) => {
                println!(
                    "  Warning: existing config is not a JSON object, overwritten (backup kept)"
                );
            }
            Err(_) => {
                println!("  Warning: existing config is not valid JSON, overwritten (backup kept)");
            }
        }
        existing_content = Some(content);
    }
    let json = serde_json::to_string_pretty(&merged)
        .map_err(|e| anyhow::anyhow!("serializing migrated config: {e}"))?;
    // BUG-20261231-017 幂等短路：重跑同一迁移（源未变）时既有内容与本次合并
    // 产物字节相同 → 跳过 backup+write。旧形态 backup_file 无条件把「上一跑
    // 产物」顶成 .bak，首跑留下的「迁移前原始备份」永久丢失（persona 臂 /
    // copy_dir_recursive 的 BUG-20261205-039 同族漏网）。非对象/非法 JSON
    // 路径与该短路互斥（pretty JSON 不可能字节等于非对象/非法文本），
    // 照常走下方备份+覆盖。短路判定必须先于备份——否则 .bak 在写盘前
    // 就被顶掉。
    if existing_content.as_deref() == Some(json.as_str()) {
        println!(
            "  Config already up to date (rerun with unchanged source); existing backup preserved"
        );
        return Ok(merged_with_existing);
    }
    // BUG-20261123-027 纪律：覆盖既有 config 前先备份（原 Step 6 调用方语义
    // 挪入——备份必须能被 017 短路拦住，职责随短路一并归位）。
    if cfg_path.exists() {
        backup_file(cfg_path)?;
    }
    // BUG-20261228-092：迁移合并产物含 api_key，0600 对齐 canonical 写点纪律。
    nemesis_utils::file::write_file_atomic(&cfg_path.to_string_lossy(), json.as_bytes(), 0o600)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(merged_with_existing)
}

/// BUG-20261213-046：合并臂 llm 解析修复——existing llm 合并后查无条目
/// 而 incoming llm 可解析时采信 incoming（细节见 docs/BUG_FIX）。
fn repair_merged_llm(existing: &mut serde_json::Value, incoming: &serde_json::Value) {
    let existing_llm = existing
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if existing_llm.is_empty() {
        return;
    }
    let incoming_llm = incoming
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("llm"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if incoming_llm.is_empty() || incoming_llm == existing_llm {
        return;
    }
    // 判定口径 = 装配解析器 find_model_by_name 四层查表（单一真相源，
    // 不在迁移层复刻查表逻辑）；typed 构造失败（畸形既有 config）保守跳过。
    let Ok(typed) = serde_json::from_value::<nemesis_config::Config>(existing.clone()) else {
        return;
    };
    let existing_unresolved =
        nemesis_config::provider_resolver::find_model_by_name(&typed, &existing_llm).is_err();
    let incoming_resolved =
        nemesis_config::provider_resolver::find_model_by_name(&typed, &incoming_llm).is_ok();
    if !(existing_unresolved && incoming_resolved) {
        return;
    }
    if let Some(defaults) = existing
        .get_mut("agents")
        .and_then(|a| a.get_mut("defaults"))
        .and_then(|d| d.as_object_mut())
    {
        defaults.insert(
            "llm".to_string(),
            serde_json::Value::String(incoming_llm.clone()),
        );
        println!(
            "  Adopting migrated default model {} (existing default \"{}\" does not resolve to any model entry)",
            incoming_llm, existing_llm
        );
    }
}

/// Copy a directory tree from src to dst.
/// If refresh is false, skip files that already exist in dst.
fn copy_dir_recursive(src: &Path, dst: &Path, refresh: bool) -> Result<u32> {
    let mut count = 0u32;
    if !dst.exists() {
        std::fs::create_dir_all(dst)?;
    }

    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());

        // Directory symlink cycle guard (same origin as nemesis-migrate
        // workspace.rs plan_dir_copy): DirEntry::file_type does not follow
        // symlinks; recursing via is_dir() (follow) on a directory link loop
        // = pathological nested copying until the OS path limit, then Err
        // aborts the migration leaving a garbage tree in dst. Skip dir links
        // entirely; plain symlinked files still copy by content below.
        let ft = entry.file_type()?;
        if ft.is_symlink() && src_path.is_dir() {
            continue;
        }

        if src_path.is_dir() {
            count += copy_dir_recursive(&src_path, &dst_path, refresh)?;
        } else {
            // Skip if target exists and not refreshing
            if !refresh && dst_path.exists() {
                continue;
            }
            // BUG-20261205-039：refresh 覆盖前内容已相同则跳过——重跑同一
            // 迁移不再把 .bak 顶成上一跑写入的内容（同 backup_file 注释）。
            if files_identical(&src_path, &dst_path) {
                continue;
            }
            // BUG-20261123-027：refresh 覆盖前先备份——对齐本命令 config 臂 /
            // persona 臂的「备份后覆盖」纪律（persona 臂注释明写「对齐 config
            // 臂纪律」）。此前裸 std::fs::copy 直接覆盖：用户迁移后在 bot 侧
            // 改过的 workspace/prompts/skills 文件被 --refresh 静默顶掉，无
            // .bak 可捞。backup_file 内含 exists() 守卫，首次迁移（dst 不存
            // 在）零行为变化。
            backup_file(&dst_path)?;
            std::fs::copy(&src_path, &dst_path)?;
            count += 1;
        }
    }

    Ok(count)
}

/// Prompt the user for confirmation. Returns true if confirmed.
fn confirm(prompt: &str) -> bool {
    use std::io::{self, Write};
    print!("{} (y/N): ", prompt);
    io::stdout().flush().ok();

    let mut input = String::new();
    // If stdin is not a tty (piped), default to no unless --force.
    if atty_isnt() {
        println!("n (non-interactive)");
        return false;
    }

    io::stdin().read_line(&mut input).ok();
    let answer = input.trim().to_lowercase();
    answer == "y" || answer == "yes"
}

/// Check if stdin is not a terminal (non-interactive mode).
///
/// 旧实现用 `PROMPT`/`TERM` 环境变量猜测 tty——PowerShell
/// 交互态两个变量都没有（PROMPT 是 CMD 的环境变量/PS 里是函数，TERM 通常
/// 不设），恒判「非交互」→ confirm 自动拒，交互用户被迫 --force；而管道
/// 运行若继承了父 shell 的 TERM 又被误判「交互」。改用 std 的 stdin 真探测。
fn atty_isnt() -> bool {
    use std::io::IsTerminal;
    !std::io::stdin().is_terminal()
}

/// 迁移目标根解析。
///
/// set-but-empty 视同 unset（BUG-20261117-047 统一纪律的 CLI 参数面补口：
/// 047 横扫只裁了 `env::var` 位点）——`--nemesisbot-home ""`（shell 展开
/// 空变量的常态产物）此前落 `PathBuf::from("")` = config.json/workspace
/// 写进 cwd 相对路径，静默无告警（BUG-20261120-017）。源侧
/// `--openclaw-home ""` 走 detect_openclaw_home 的存在性检查 = 诚实
/// not found，无需同款守卫。
fn resolve_nemesis_home(home: &Option<String>, local: bool) -> PathBuf {
    match home.as_deref() {
        Some(h) if !h.is_empty() => PathBuf::from(h),
        _ => common::resolve_home(local),
    }
}

// ---------------------------------------------------------------------------
// Config conversion using nemesis_migrate crate
// ---------------------------------------------------------------------------

/// Convert OpenClaw config to NemesisBot config using the crate's conversion.
fn convert_config_with_crate(openclaw_home: &Path) -> Result<(serde_json::Value, Vec<String>)> {
    // Try to find and load config using crate functions
    match nemesis_migrate::find_openclaw_config(openclaw_home) {
        Ok(config_path) => {
            let path = Path::new(&config_path);
            match nemesis_migrate::load_openclaw_config(path) {
                Ok(data) => {
                    let (config, warnings) = nemesis_migrate::convert_config(&data);
                    Ok((config, warnings))
                }
                Err(e) => {
                    // Fall back to manual conversion
                    eprintln!("Warning: crate load failed ({}), using fallback.", e);
                    convert_config_fallback(openclaw_home)
                }
            }
        }
        Err(_) => {
            // No config file found, try manual YAML extraction
            convert_config_fallback(openclaw_home)
        }
    }
}

/// Fallback config conversion when crate can't find the config.
fn convert_config_fallback(openclaw_home: &Path) -> Result<(serde_json::Value, Vec<String>)> {
    let mut warnings = Vec::new();

    let mut config = serde_json::json!({
        "version": "1.0",
        // 默认模型写 agents.defaults.llm（装配唯一依据，
        // 与 crate 主路径 convert_config 同源）——旧版写顶层 default_model
        // 死键，装配层（get_effective_llm）不读，迁移后模型配置断裂。
        "agents": {"defaults": {"llm": "zhipu/glm-4.7-flash"}},
        "model_list": [],
        "channels": {
            "web": {"enabled": true, "host": "127.0.0.1", "port": 8080},
            "websocket": {"enabled": false},
        },
        "security": {"enabled": false},
        // mcp 与出厂模板（true）同值；security 收敛出厂姿态 false——
        // INIT 时代的 true 是 8 层管线定稿前残值（BUG-20261120-016），
        // 迁移装机不得独享「安全开」，否则与 onboard 全新安装分叉。
        "mcp": {"enabled": true},
        "forge": {"enabled": false},
    });

    // Try YAML-based extraction for common fields
    for config_name in &["config.yaml", "config.yml", "openclaw.yaml", "openclaw.yml"] {
        let yaml_path = openclaw_home.join(config_name);
        if yaml_path.exists() {
            if let Ok(content) = std::fs::read_to_string(&yaml_path) {
                for line in content.lines() {
                    let trimmed = line.trim();
                    if let Some(model) = trimmed.strip_prefix("default_model:") {
                        let model = model.trim().trim_matches('"').trim_matches('\'');
                        if !model.is_empty() {
                            config["agents"]["defaults"]["llm"] =
                                serde_json::Value::String(model.to_string());
                        }
                    }
                    if let Some(port_str) = trimmed.strip_prefix("port:")
                        && let Ok(port) = port_str.trim().parse::<u64>()
                        && let Some(web) = config.pointer_mut("/channels/web")
                        && let Some(obj) = web.as_object_mut()
                    {
                        obj.insert("port".to_string(), serde_json::Value::Number(port.into()));
                    }
                }
            }
            break;
        }
    }

    // Extract models from models.yaml
    let models_yaml = openclaw_home.join("models.yaml");
    if models_yaml.exists()
        && let Ok(models_content) = std::fs::read_to_string(&models_yaml)
    {
        let mut model_list = Vec::new();
        for line in models_content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("- name:") || trimmed.starts_with("- model:") {
                let model_name = trimmed
                    .strip_prefix("- name:")
                    .or_else(|| trimmed.strip_prefix("- model:"))
                    .unwrap_or("")
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'');
                if !model_name.is_empty() {
                    // 条目字段对齐 ModelConfig schema——旧
                    // "key" 是 schema 外死键（权威字段 api_key，serde default
                    // 缺省即空），死键只污染用户 config 的 extra 面。
                    model_list.push(serde_json::json!({ "model": model_name }));
                }
            }
        }
        if !model_list.is_empty()
            && let Some(obj) = config.as_object_mut()
        {
            obj.insert(
                "model_list".to_string(),
                serde_json::Value::Array(model_list),
            );
        }
    }

    warnings.push("Used fallback config conversion (no OpenClaw config file found)".to_string());
    Ok((config, warnings))
}

// ---------------------------------------------------------------------------
// Main command
// ---------------------------------------------------------------------------

pub fn run(options: MigrateOptions, local: bool) -> Result<()> {
    // 范围互斥守卫（BUG-20261128-005）：两个 flag 同时给出时，下方两个
    // 线性否定闸互彼此否定 → 双面全空 → "Nothing to migrate." + 成功退码
    // 0，用户误以为迁移已完成。crate 契约（run_full_migration）明写该组
    // 合互斥报错，活 CLI 路径同守卫（对齐 autopilot --live/--shadow 先例）。
    if options.config_only && options.workspace_only {
        anyhow::bail!("--config-only 与 --workspace-only 互斥，一次只能选一个迁移范围");
    }

    let nemesis_home = resolve_nemesis_home(&options.nemesisbot_home, local);

    // Step 1: Detect OpenClaw installation.
    let openclaw_home = match detect_openclaw_home(&options.openclaw_home) {
        Some(p) => p,
        None => {
            println!("OpenClaw installation not found.");
            if let Some(ref path) = options.openclaw_home {
                println!("  Checked: {}", path);
            } else {
                if let Some(home) = dirs::home_dir() {
                    println!("  Checked: {}", home.join(".openclaw").display());
                }
                println!("  Checked: $OPENCLAW_HOME environment variable");
            }
            println!();
            println!("Specify a path with: nemesisbot migrate --openclaw-home <path>");
            return Ok(());
        }
    };

    println!("OpenClaw Migration");
    println!("==================");
    println!("  Source: {}", openclaw_home.display());
    println!("  Target: {}", nemesis_home.display());
    println!();

    // Step 2: Build migration plan.
    let workspace_src = openclaw_home.join("workspace");
    let prompts_src = openclaw_home.join("prompts");
    let skills_src = openclaw_home.join("skills");
    // persona 三件套源定位（workspace 根优先/home 根回落）；
    // 落点同样改 workspace 根——bot 读人格的唯一根是 workspace 根
    // （context.rs load_bootstrap_files → read_workspace_file =
    // workspace.join(filename)；persona activate 同根），旧落点 nemesis_home
    // 根是 bot 零消费的死位置。
    let persona_sources: Vec<(&str, PathBuf)> = [
        ("Identity", "IDENTITY.md"),
        ("Soul", "SOUL.md"),
        ("User", "USER.md"),
    ]
    .iter()
    .filter_map(|(label, name)| resolve_persona_src(&openclaw_home, name).map(|src| (*label, src)))
    .collect();

    // 门清单与 fallback 消费清单同源——convert_config_fallback
    // 消费 config.yaml/config.yml/openclaw.yaml/openclaw.yml + models.yaml，
    // 旧门清单漏 openclaw.yml 与 models.yaml，纯该形态安装的配置被静默跳过
    // （[Config] 不进计划、fallback 对应分支永远走不到）。
    let has_config = nemesis_migrate::find_openclaw_config(&openclaw_home).is_ok()
        || [
            "config.yaml",
            "config.yml",
            "openclaw.yaml",
            "openclaw.yml",
            "models.yaml",
        ]
        .iter()
        .any(|name| openclaw_home.join(name).exists());

    let migrate_config = !options.workspace_only && has_config;
    let migrate_workspace = !options.config_only
        && (workspace_src.exists()
            || prompts_src.exists()
            || skills_src.exists()
            || !persona_sources.is_empty());

    // Step 3: Show migration plan.
    println!("Migration plan:");
    if migrate_config {
        println!(
            "  [Config] {} -> {}",
            openclaw_home.display(),
            common::config_path(&nemesis_home).display()
        );
    }
    if workspace_src.exists() && !options.config_only {
        println!(
            "  [Workspace] {} -> {}",
            workspace_src.display(),
            common::workspace_path(&nemesis_home).display()
        );
    }
    if prompts_src.exists() && !options.config_only {
        println!(
            "  [Prompts] {} -> {}",
            prompts_src.display(),
            nemesis_home.join("workspace").join("prompts").display()
        );
    }
    if skills_src.exists() && !options.config_only {
        println!(
            "  [Skills] {} -> {}",
            skills_src.display(),
            nemesis_home.join("workspace").join("skills").display()
        );
    }
    for (label, src) in &persona_sources {
        if !options.config_only {
            println!(
                "  [{}] {} -> {}",
                label,
                src.display(),
                common::workspace_path(&nemesis_home)
                    .join(src.file_name().unwrap())
                    .display()
            );
        }
    }

    if !migrate_config && !migrate_workspace {
        println!("  Nothing to migrate.");
        return Ok(());
    }

    println!();

    // Step 4: Dry run mode.
    if options.dry_run {
        // Use crate for dry-run if possible
        if migrate_config {
            match convert_config_with_crate(&openclaw_home) {
                Ok((config, warnings)) => {
                    println!("Config preview:");
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&config).unwrap_or_default()
                    );
                    for w in &warnings {
                        println!("  Warning: {}", w);
                    }
                }
                Err(e) => println!("  Config conversion error: {}", e),
            }
        }
        println!();
        println!("Dry run complete. No changes were made.");
        return Ok(());
    }

    // Step 5: Confirmation.
    if !options.force && !confirm("Proceed with migration?") {
        println!("Migration cancelled.");
        return Ok(());
    }

    // Step 6: Perform migration.
    let mut migrated_files: u32 = 0;
    let mut migrated_dirs: u32 = 0;

    // Migrate config.
    if migrate_config {
        let cfg_path = common::config_path(&nemesis_home);
        let config_dir = cfg_path.parent().unwrap();
        let _ = std::fs::create_dir_all(config_dir);

        match convert_config_with_crate(&openclaw_home) {
            Ok((new_config, warnings)) => {
                match write_migrated_config(&cfg_path, &new_config) {
                    Ok(true) => {
                        migrated_files += 1;
                        println!(
                            "  Migrated config -> {} (merged with existing, existing takes priority)",
                            cfg_path.display()
                        );
                    }
                    Ok(false) => {
                        migrated_files += 1;
                        println!("  Migrated config -> {}", cfg_path.display());
                    }
                    Err(e) => {
                        println!("  Error writing config: {e}");
                    }
                }
                for w in &warnings {
                    println!("  Warning: {}", w);
                }
            }
            Err(e) => {
                println!("  Error converting config: {}", e);
            }
        }
    }

    // Migrate workspace files.
    if !options.config_only {
        let ws_dst = common::workspace_path(&nemesis_home);
        let _ = std::fs::create_dir_all(&ws_dst);

        // Individual files (IDENTITY.md, SOUL.md, USER.md)——落 workspace 根
        // 。备份后覆盖（对齐 config 臂纪律）：迁移本意
        // 就是用真实人格替换 onboard 模板占位，无 refresh 闸不是遗漏而是
        // 刻意——加闸会让重跑迁移永远保留占位模板；旧值由.bak 兜底。
        // 必须先于下方 workspace 递归复制（BUG-20261205-037）：OpenClaw 真实
        // 布局 persona 就在 workspace 根，复制先跑会把 persona 文件先带进
        // 目标，persona 臂再跑就成了「对自己刚复制的内容自备份自覆盖」——
        // 首次迁移凭空出现 .bak 冗余文件、计数虚高；先写 persona 后，
        // refresh=false 的递归复制按已存在跳过，各臂只写一次。
        for (_label, src) in &persona_sources {
            let dst = ws_dst.join(src.file_name().unwrap());
            // 幂等短路（BUG-20261205-039）：重跑同一迁移（源未变）时
            // dst 已是同内容，跳过 backup+copy——否则 .bak 被「上一跑写入
            // 的内容」顶掉，用户迁移前的原始备份丢失。
            if files_identical(src, &dst) {
                continue;
            }
            backup_file(&dst)?;
            std::fs::copy(src, &dst)?;
            migrated_files += 1;
            println!("  Migrated {} -> {}", src.display(), dst.display());
        }

        // Workspace directory.
        if workspace_src.exists() {
            let count = copy_dir_recursive(&workspace_src, &ws_dst, options.refresh)?;
            migrated_files += count;
            migrated_dirs += 1;
            println!(
                "  Migrated workspace ({} files{}) -> {}",
                count,
                if options.refresh { ", refreshed" } else { "" },
                ws_dst.display()
            );
        }

        // Prompts directory.
        if prompts_src.exists() {
            let dst = ws_dst.join("prompts");
            let count = copy_dir_recursive(&prompts_src, &dst, options.refresh)?;
            migrated_files += count;
            migrated_dirs += 1;
            println!("  Migrated prompts ({} files) -> {}", count, dst.display());
        }

        // Skills directory.
        if skills_src.exists() {
            let dst = ws_dst.join("skills");
            let count = copy_dir_recursive(&skills_src, &dst, options.refresh)?;
            migrated_files += count;
            migrated_dirs += 1;
            println!("  Migrated skills ({} files) -> {}", count, dst.display());
        }
    }

    // Step 7: Print summary.
    println!();
    println!("Migration complete.");
    println!("  Files migrated: {}", migrated_files);
    if migrated_dirs > 0 {
        println!("  Directories migrated: {}", migrated_dirs);
    }
    println!();
    println!("Next steps:");
    println!("  1. Review configuration: nemesisbot log config");
    println!(
        "  2. Set your model key: nemesisbot model add --model <vendor/model> --key <key> --default"
    );
    println!("  3. Start the gateway: nemesisbot gateway");

    Ok(())
}

#[cfg(test)]
mod tests;
