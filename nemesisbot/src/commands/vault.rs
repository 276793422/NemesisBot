//! `nemesisbot vault` —— 凭据 vault CLI（安全升级）。
//!
//! 与 `nemesisbot credentials`（模型 API key 的 yaml 引用存储）和
//! `nemesisbot auth`（OAuth 凭据存储）语义不同：vault 是**通用加密秘密存储**
//! （`workspace/config/vault.enc`，AES-256-GCM + DPAPI/Argon2id）。
//!
//! 铁律：`list` 永不显示值；secret/口令经隐藏输入，不进 shell history。

use crate::common;
use anyhow::{Context, Result};
use clap::Subcommand;
use nemesis_security::vault::{VaultMode, VaultStore};
use zeroize::Zeroizing;

#[derive(Subcommand)]
pub enum VaultAction {
    /// 写入（或轮换）一个别名。secret 经隐藏输入，不回显。
    Set {
        /// 别名（如 `openai-main`、`telegram-main`）。
        alias: String,
        /// 可选域标注（如 `openai`、`telegram`）。
        #[arg(long)]
        domain: Option<String>,
        /// 可选描述。
        #[arg(long)]
        description: Option<String>,
        /// 覆盖已有别名前要求确认（防误轮换）。
        #[arg(long)]
        force: bool,
        /// 从 stdin 读一行 secret（脚本/自动化；交互模式默认隐藏输入）。
        #[arg(long)]
        stdin: bool,
    },
    /// 列出全部别名与元数据（**永不显示值**）。
    List,
    /// 删除一个别名（需确认）。
    Remove { alias: String },
    /// 迁移模型 API key 到 vault：config.json 明文 key 与
    /// credentials.yaml 条目 → vault 别名，配置回写 `vault:<alias>`。
    /// 幂等——已迁移的条目跳过；同值复用别名，异值加后缀不覆盖。
    Migrate,
    /// 绑定别名域白名单（②）：允许 alias 在 tool 的 slot 槽位免卡使用
    /// （dispatch 凭据闸 v2：域内直过/出域审计拒绝）。写
    /// `<workspace>/config/config.vault.json`（明文策略面，不触 vault.enc）。
    /// 幂等——完全相同的 (tool, slot) 重复绑定不追加。
    Bind {
        /// 别名（绑定先于凭据写入合法，不校验 vault.enc 存在性）。
        alias: String,
        /// 工具名（如 `web_fetch`；精确匹配）。
        #[arg(long)]
        tool: String,
        /// 槽位字段路径（顶层键 `headers` 或叶 `headers.Authorization`；
        /// 顶槽绑定覆盖该槽全部叶子）。
        #[arg(long)]
        slot: String,
    },
    /// 解除绑定（②）。`--tool` 缺省 = 删该别名全部绑定；
    /// `--slot` 缺省 = 删该工具下全部槽位绑定。
    Unbind {
        alias: String,
        #[arg(long)]
        tool: Option<String>,
        #[arg(long)]
        slot: Option<String>,
    },
    /// 列出全部域绑定（明文策略面，②）。
    Bindings,
}

/// 读取 vault 模式对应口令：argon2 模式取 `NEMESISBOT_VAULT_PASSPHRASE`
/// 环境变量，缺失则隐藏输入；dpapi 模式无需口令。口令以 [`Zeroizing`]
/// 返回（drop 即 volatile 覆写；env 块内的原件软件不可擦——诚实边界）。
fn passphrase_for_mode(mode: VaultMode) -> Result<Option<Zeroizing<String>>> {
    match mode {
        VaultMode::Dpapi => Ok(None),
        VaultMode::Argon2id => match std::env::var("NEMESISBOT_VAULT_PASSPHRASE") {
            Ok(p) if !p.is_empty() => Ok(Some(Zeroizing::new(p))),
            _ => {
                let pw = rpassword::prompt_password("vault 口令: ")?;
                Ok(Some(reject_empty_passphrase(pw)?))
            }
        },
    }
}

/// prompt 口令非空验收：运行时解锁面
/// （`vault_runtime::open_unlocked`）把空 `NEMESISBOT_VAULT_PASSPHRASE`
/// 视作未设置——prompt 直接回车创建的空口令 vault 会在 gateway/run 等全部
/// 运行时消费面永久锁死（只有 CLI 手动 unlock 可开）。仅空白（非空）口令
/// 放行：运行时 filter 只滤真空串，两侧语义对称。
fn reject_empty_passphrase(pw: String) -> Result<Zeroizing<String>> {
    if pw.is_empty() {
        anyhow::bail!(
            "口令不能为空：运行时把空 NEMESISBOT_VAULT_PASSPHRASE 视作未设置，\
             空口令 vault 将在 gateway/run 等消费面永久锁死"
        );
    }
    Ok(Zeroizing::new(pw))
}

/// 打开（必要时创建）vault，argon2 模式完成解锁。
fn open_or_create(vault_path: &std::path::Path) -> Result<VaultStore> {
    let store = if vault_path.exists() {
        let mut s = VaultStore::open(vault_path)
            .with_context(|| format!("打开 vault 失败: {}", vault_path.display()))?;
        if !s.is_unlocked() {
            let pw = passphrase_for_mode(s.mode())?;
            if let Some(pw) = pw {
                s.unlock(pw.as_str())
                    .context("vault 解锁失败（口令错误？）")?;
            }
        }
        s
    } else {
        let mode = VaultStore::default_mode();
        let pw = passphrase_for_mode(mode)?;
        VaultStore::create(vault_path, mode, pw.as_ref().map(|p| p.as_str()))
            .with_context(|| format!("创建 vault 失败: {}", vault_path.display()))?
    };
    Ok(store)
}

pub async fn run(action: VaultAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);
    let vault_path = nemesis_path::resolve_vault_path_in_workspace(&common::workspace_path(&home));

    match action {
        VaultAction::Set {
            alias,
            domain,
            description,
            force,
            stdin: read_stdin,
        } => {
            let mut store = open_or_create(&vault_path)?;
            let existed = store.aliases().iter().any(|a| a == &alias);
            if existed && !force {
                let confirm = prompt_confirm(&format!(
                    "别名「{alias}」已存在，覆盖（轮换）？值不可回显，操作不可撤销"
                ))?;
                if !confirm {
                    println!("已取消。");
                    return Ok(());
                }
            }
            // secret 入口包 Zeroizing（drop 即擦；--stdin 行缓冲 String 原
            // 件同样入包装——secret 现写现加密，活窗口只有 set 调用期）。
            let secret = if read_stdin {
                use std::io::BufRead as _;
                let mut line = String::new();
                std::io::stdin().lock().read_line(&mut line)?;
                while line.ends_with('\n') || line.ends_with('\r') {
                    line.pop();
                }
                Zeroizing::new(line)
            } else {
                Zeroizing::new(rpassword::prompt_password(format!(
                    "输入 {alias} 的 secret: "
                ))?)
            };
            if secret.is_empty() {
                anyhow::bail!("secret 为空，已取消");
            }
            // BUG-20261214-002：轮换省略 --domain/--description 时保留原元数据
            // （此前 unwrap_or_default() 把省略当空串覆盖，静默抹掉
            // domain/description）；显式传值（含空串清除）仍按传入写。
            let existing = store.list().into_iter().find(|l| l.alias == alias);
            let domain = domain.or_else(|| existing.as_ref().map(|l| l.meta.domain.clone()));
            let description =
                description.or_else(|| existing.as_ref().map(|l| l.meta.description.clone()));
            store
                .set(
                    &alias,
                    secret.as_str(),
                    &domain.unwrap_or_default(),
                    &description.unwrap_or_default(),
                )
                .context("写入 vault 失败")?;
            store.save().context("保存 vault 失败")?;
            if existed {
                println!("已轮换别名「{alias}」（created_at 保留，rotated_at 更新）。");
            } else {
                println!("已写入别名「{alias}」。配置中引用写作 vault:{alias}");
            }
        }
        VaultAction::List => {
            // List 永不见值：元数据明文可读、未解锁也能列（vault.rs 设计要点）。
            // 此前走 open_or_create 强制解锁——忘口令的用户连别名清单都列不出
            // 。缺失 vault 保留创建语义
            // （run_arms::list_on_missing_vault_creates_it_and_reports_empty）。
            let store = if vault_path.exists() {
                VaultStore::open(&vault_path)
                    .with_context(|| format!("打开 vault 失败: {}", vault_path.display()))?
            } else {
                let mode = VaultStore::default_mode();
                let pw = passphrase_for_mode(mode)?;
                VaultStore::create(&vault_path, mode, pw.as_ref().map(|p| p.as_str()))
                    .with_context(|| format!("创建 vault 失败: {}", vault_path.display()))?
            };
            let listings = store.list();
            if listings.is_empty() {
                println!("vault 为空（{}）。", vault_path.display());
                return Ok(());
            }
            println!(
                "{:<28} {:<14} {:<24} {:<24} DESCRIPTION",
                "ALIAS", "DOMAIN", "CREATED", "ROTATED"
            );
            for l in &listings {
                println!(
                    "{:<28} {:<14} {:<24} {:<24} {}",
                    l.alias,
                    if l.meta.domain.is_empty() {
                        "-"
                    } else {
                        &l.meta.domain
                    },
                    &l.meta.created_at,
                    l.meta.rotated_at.as_deref().unwrap_or("-"),
                    if l.meta.description.is_empty() {
                        "-"
                    } else {
                        &l.meta.description
                    },
                );
            }
            println!();
            println!(
                "共 {} 条。值永不显示；配置引用写作 vault:<alias>",
                listings.len()
            );
        }
        VaultAction::Remove { alias } => {
            let mut store = open_or_create(&vault_path)?;
            if !store.aliases().iter().any(|a| a == &alias) {
                anyhow::bail!("别名不存在: {alias}");
            }
            let confirm = prompt_confirm(&format!("确认删除别名「{alias}」？"))?;
            if !confirm {
                println!("已取消。");
                return Ok(());
            }
            store.remove(&alias)?;
            store.save()?;
            println!("已删除「{alias}」。注意：引用该别名的配置会开始报解析错误。");
        }
        VaultAction::Migrate => {
            let mut store = open_or_create(&vault_path)?;
            let config_path = home.join("config.json");
            let cred_path = nemesis_config::credentials::credentials_path_for_home(&home);
            let report = migrate_model_keys(&config_path, &cred_path, &mut store)?;

            println!(
                "模型 API key 迁移到加密 vault（{}，{}）",
                vault_path.display(),
                store.mode()
            );
            println!("  config.json : {}", config_path.display());
            if !report.yaml_aliases_removed.is_empty() {
                println!(
                    "  credentials : {}（已迁移条目将移除）",
                    cred_path.display()
                );
            }
            if report.is_noop() {
                println!();
                println!("没有需要迁移的 key（缺失或全部已是 env:/yaml:/vault: 引用/空值）。");
                return Ok(());
            }
            println!();
            if !report.migrated.is_empty() {
                println!("迁移 {} 个：", report.migrated.len());
                for (name, alias, src) in &report.migrated {
                    println!("  [{src}] {name} -> vault:{alias}");
                }
            }
            if report.reused > 0 {
                println!("复用已有同值别名：{} 个", report.reused);
            }
            for (want, used) in &report.conflicts {
                println!("警告：别名「{want}」已存在且值不同，改用「{used}」（原值未覆盖）");
            }
            // 残留清扫单独上报（BUG-20261130-081）：config 已指 vault: 但
            // creds 留同名明文的现场，清扫臂会真实改写 credentials.yaml——
            // 迁移清单为空时这条是唯一交代「文件被动过」的输出。
            if report.migrated.is_empty() && !report.yaml_aliases_removed.is_empty() {
                println!(
                    "残留清扫 {} 个：已从 credentials.yaml 移除上次迁移残留的明文别名（{}）",
                    report.yaml_aliases_removed.len(),
                    report.yaml_aliases_removed.join(", ")
                );
            }
            if !report.yaml_broken.is_empty() {
                for (name, alias) in &report.yaml_broken {
                    println!(
                        "警告：{name} 引用 yaml:{alias}，但 credentials.yaml 中无此条目——未迁移，请检查"
                    );
                }
            }
            if report.skipped_env > 0 || report.already_vault > 0 {
                println!(
                    "跳过：{} 个 env: 引用（非明文落盘，保持原样）、{} 个已是 vault:",
                    report.skipped_env, report.already_vault
                );
            }
            println!();
            println!("迁移期兼容说明：明文 key 在迁移前继续工作；每次解析进程会提示一次。");
        }
        VaultAction::Bind { alias, tool, slot } => {
            let path = vault_domain_config_path(&home)?;
            let mut cfg = load_or_init_domain_config(&path)?;
            let entries = cfg.bindings.entry(alias.clone()).or_default();
            let binding = nemesis_config::DomainBinding {
                tool: tool.clone(),
                slot: slot.clone(),
            };
            if entries.contains(&binding) {
                println!(
                    "绑定已存在（幂等）：{alias} -> {}:{}（{}）",
                    tool,
                    slot,
                    path.display()
                );
                return Ok(());
            }
            entries.push(binding);
            let count = entries.len();
            save_domain_config(&path, &cfg)?;
            println!(
                "已绑定：{alias} -> {tool}:{slot}（{} 条绑定，{}）",
                count,
                path.display()
            );
            println!("域内使用免卡直过；出域使用将在 dispatch 凭据闸被审计拒绝。");
        }
        VaultAction::Unbind { alias, tool, slot } => {
            if slot.is_some() && tool.is_none() {
                anyhow::bail!(
                    "--slot 需要与 --tool 同给（槽位是工具作用域的）；只删别名全部绑定请省略两个参数"
                );
            }
            let path = vault_domain_config_path(&home)?;
            let mut cfg = load_or_init_domain_config(&path)?;
            let Some(entries) = cfg.bindings.get_mut(&alias) else {
                anyhow::bail!("别名「{alias}」没有域绑定");
            };
            let before = entries.len();
            entries.retain(|b| match (&tool, &slot) {
                (Some(t), Some(s)) => !(b.tool == *t && b.slot == *s),
                (Some(t), None) => b.tool != *t,
                _ => false,
            });
            let removed = before - entries.len();
            if entries.is_empty() {
                cfg.bindings.remove(&alias);
            }
            if removed == 0 {
                anyhow::bail!("没有匹配的绑定可删除（alias={alias} tool={tool:?} slot={slot:?}）");
            }
            save_domain_config(&path, &cfg)?;
            println!("已解除 {} 条绑定（{}）。", removed, path.display());
        }
        VaultAction::Bindings => {
            let path = vault_domain_config_path(&home)?;
            let cfg = load_or_init_domain_config(&path)?;
            if cfg.bindings.is_empty() {
                println!("无域绑定（{}）。", path.display());
                println!("绑定写作：nemesisbot vault bind <alias> --tool <T> --slot <S>");
                return Ok(());
            }
            println!("ALIAS                       BINDINGS（{}）", path.display());
            for (alias, entries) in &cfg.bindings {
                let joined = entries
                    .iter()
                    .map(|b| format!("{}:{}", b.tool, b.slot))
                    .collect::<Vec<_>>()
                    .join(", ");
                println!("{:<28} {}", alias, joined);
            }
            println!();
            println!(
                "共 {} 个别名。域内免卡直过；出域审计拒绝。",
                cfg.bindings.len()
            );
        }
    }
    Ok(())
}

/// ② 绑定配置路径：`<workspace>/config/config.vault.json`
/// （`workspace_config_dir` 单一定义；dispatch 闸经装配点
/// `set_vault_domain_config_path` 消费同一点——L26 路径分裂修复
/// 2026-11-11，此前闸读 config.json 同目录、绑定生产永不生效）。
/// `pub(crate)`：agent_factory 公式对齐锁测试消费（闸读=CLI 写同文件
/// 的回归锁，不许两侧公式再分叉）。
pub(crate) fn vault_domain_config_path(home: &std::path::Path) -> Result<std::path::PathBuf> {
    let ws = common::workspace_path(home);
    Ok(nemesis_path::workspace_config_dir(&ws).join(nemesis_config::VAULT_DOMAIN_CONFIG_FILE))
}

/// 读绑定配置（不存在 = 空配置）；损坏 loud 拒改（不静默重置——用户手编
/// 内容不许被 CLI 覆盖吞掉）。
fn load_or_init_domain_config(path: &std::path::Path) -> Result<nemesis_config::VaultDomainConfig> {
    match nemesis_config::VaultDomainConfig::load_at(path) {
        Ok(Some(c)) => Ok(c),
        Ok(None) => Ok(Default::default()),
        Err(e) => anyhow::bail!("{e}——请修正或删除该文件后再操作（CLI 不做静默重置）"),
    }
}

fn save_domain_config(
    path: &std::path::Path,
    cfg: &nemesis_config::VaultDomainConfig,
) -> Result<()> {
    let out = serde_json::to_string_pretty(cfg).context("序列化绑定配置失败")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("创建目录失败: {}", dir.display()))?;
    }
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), out.as_bytes(), 0o600)
        .map_err(|e| anyhow::anyhow!("写绑定配置失败（{}）: {e}", path.display()))
}

/// （计划）：模型 key 迁移——CLI 壳。
///
/// 迁移核心已下沉 `nemesis_security::vault::migrate_model_keys_to_vault`
/// （raw Value 统一定义，与 WSAPI `models.migrate_keys` 共用）；
/// 本壳只负责定位文件、装配 creds、按顺序不变量落盘：
///
/// 持久化顺序不变量：**vault 落盘先于 config 回写**——迁移的本质是
/// 「明文 key 换 `vault:<alias>`」，若先剥离明文再落 vault，「config 回写
/// 成功 → vault 落盘失败/进程中断」窗口内盘上就是断链态（配置指
/// `vault:<alias>` 但 vault 文件没有该别名，明文已离盘）。与
/// credential_broker 的「先落 vault 再送裁决」、chat_secrets 的
/// persist-then-swap 是同一条纪律。
fn migrate_model_keys(
    config_path: &std::path::Path,
    cred_path: &std::path::Path,
    store: &mut VaultStore,
) -> anyhow::Result<nemesis_security::vault::VaultMigrateReport> {
    if !config_path.exists() {
        return Ok(Default::default());
    }
    // Raw JSON round-trip（非 typed）：未类型化 extras（tier/protocol/stream/
    // …）按字节保真，迁移只动 api_key 一个字段——与 nemesis-web
    // update_raw_config 同语义。
    let raw = nemesis_utils::fsutil::read_config_string(config_path)
        .map_err(|e| anyhow::anyhow!("读取 config.json 失败: {e}"))?;
    let mut config: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| anyhow::anyhow!("解析 config.json 失败: {e}"))?;
    let mut creds = if cred_path.exists() {
        Some(nemesis_config::credentials::load_credentials_file(
            cred_path,
        )?)
    } else {
        None
    };

    let report =
        nemesis_security::vault::migrate_model_keys_to_vault(&mut config, store, creds.as_mut())
            .map_err(|e| anyhow::anyhow!("vault 写入失败: {e}"))?;

    if report.config_changed() {
        // 先落 vault 再回写配置（顺序不变量见函数头注）——vault 落盘失败
        // 时明文 key 还在 config/yaml 原地，重跑迁移即可，零损失。
        store.save().map_err(|e| {
            anyhow::anyhow!("保存 vault 失败（明文 key 未离盘，修复后重跑即可）: {e}")
        })?;
        let out = serde_json::to_string_pretty(&config)
            .map_err(|e| anyhow::anyhow!("序列化 config.json 失败: {e}"))?;
        nemesis_utils::write_file_atomic(&config_path.to_string_lossy(), out.as_bytes(), 0o600)
            .map_err(|e| anyhow::anyhow!("写回 config.json 失败: {e}"))?;
    }
    if report.creds_changed {
        nemesis_config::credentials::save_credentials_file(
            cred_path,
            creds.as_ref().expect("creds_changed 蕴含 creds 在场"),
        )?;
    }
    Ok(report)
}

/// y/N 确认（stdin，回显无妨——确认类答案非秘密）。
fn prompt_confirm(prompt: &str) -> Result<bool> {
    use std::io::Write as _;
    print!("{prompt} [y/N]: ");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim(), "y" | "Y" | "yes" | "Yes"))
}

#[cfg(test)]
mod tests;
