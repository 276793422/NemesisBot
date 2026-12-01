//! `nemesisbot session` — 会话分支 CLI。
//!
//! `session fork` 把一个会话在选定轮次边界处分支成新会话（真分支，非
//! 回滚）：原会话不动，新会话拿到到该轮为止的完整上下文。**2026-08-25
//! 修复：轮次语义以 chat_log jsonl 为唯一依据**（UI 渲染、弹窗
//! 计数、分叉切口三者同源）——分叉时 jsonl 前缀**逐行原样复制**，新会话
//! 的 SessionStore 用同一批行经共享映射重建（与自愈重建同构；store 只是
//! 可重建缓存，会被压缩折叠/被 7 天 TTL 删除，绝不能定义"第 N 轮"）。
//! 双方 boundary 事件照记。`session list` 列出可分支的会话（轮数按
//! jsonl 计），`session show` 展示一个会话的轮次边界表（选 `--at` 的
//! 辅助）。
//!
//! 网关可同时保持运行：fork 由本 CLI 进程直接落盘，运行中的网关靠
//! SessionStore 的「内存未命中→磁盘回退」（新增）在下一条消息时
//! 载入新会话，不会用空会话覆盖 fork 文件。

use crate::common;
use anyhow::{Result, bail};
use clap::Subcommand;
use nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX;
use nemesis_agent::session::SessionStore;
use nemesis_agent::session_fork::{fork_session, row_user_turn_count};
use std::io::IsTerminal;
use std::path::Path;

#[derive(Subcommand)]
pub enum SessionAction {
    /// List sessions in this home (key / turns / messages / updated).
    List,
    /// Show one session's turn-boundary table (helper for choosing --at).
    Show {
        /// Session key, e.g. agent:main:session:legacy
        session_key: String,
    },
    /// Fork a session at a turn boundary into a NEW session key.
    ///
    /// The source session is never modified (true branch, not a rollback).
    /// Without --at the whole history is copied; in a terminal, omitting
    /// --at opens an interactive turn picker.
    Fork {
        /// Source session key, e.g. agent:main:session:legacy
        session_key: String,
        /// Fork at this 1-based COMPLETE user turn (keeps turns 1..N;
        /// default: all turns).
        #[arg(long)]
        at: Option<usize>,
        /// Requested new session key (default: {source}__fork; suffixed
        /// _2/_3/... when taken).
        #[arg(long)]
        new_key: Option<String>,
        /// 分叉缘由（写入新会话 sidecar meta 的 fork_reason，
        /// 谱系视图展示用；缺省不写）。
        #[arg(long)]
        reason: Option<String>,
    },
    /// 孤儿 home 树对账（v3 批次 5 / 新③；手动两段式，非启动自动清扫）。
    ///
    /// 列出 `agents/{类型}/{id}/home` 八根之下没有任何 live meta 指向的
    /// 孤儿树；锚漂移 / 形态异常条目只列不删（人工裁决）。`--delete`
    /// 必须搭配 `--yes`（先列单看清再显式确认，无交互提示）。
    HomesAudit {
        /// 删除全部「可删除孤儿」（必须与 --yes 同用）。
        #[arg(long)]
        delete: bool,
        /// 删除确认（--delete 缺它 = loud 拒绝）。
        #[arg(long)]
        yes: bool,
    },
}

pub async fn run(action: SessionAction, local: bool) -> Result<()> {
    let home = common::resolve_home(local);

    // The fork copies BOTH the SessionStore file (explicit home below) and
    // the chat_log jsonl (via the process-global path manager). Refuse to
    // half-fork into two different homes — in the deployed layout both
    // resolve to the exe-adjacent home, but a mismatched cwd/NEMESISBOT_HOME
    // combo could split them; fail loudly instead.
    let pm_home = nemesis_path::default_path_manager().home_dir();
    if pm_home != home {
        bail!(
            "home 不一致：SessionStore 将写入 {}，但 chat_log 路径解析到 {}。\n\
             请在与目标 home 一致的环境下运行（对应目录执行 / 设 NEMESISBOT_HOME）。",
            home.display(),
            pm_home.display()
        );
    }

    let store = SessionStore::new_with_storage(common::sessions_dir(&home));

    match action {
        SessionAction::List => list_sessions(&home),
        SessionAction::Show { session_key } => show_turns(&session_key),
        SessionAction::HomesAudit { delete, yes } => {
            crate::commands::session_homes_audit::run_audit(&home, delete, yes)
        }
        SessionAction::Fork {
            session_key,
            at,
            new_key,
            reason,
        } => {
            let at = match at {
                Some(n) => Some(n),
                None => interactive_pick(&session_key)?,
            };
            let info = fork_session(&store, &session_key, new_key, at)
                .map_err(|e| anyhow::anyhow!("{}", e))?;
            // /：分叉缘由落盘（空白不写——write_session_fork_reason
            // 内部 trim+空跳过）。
            if let Some(r) = reason.as_deref() {
                nemesis_agent::chat_log::write_session_fork_reason(&info.new_key, r);
            }
            // 分支摘要与 WSAPI fork 对齐——同一生成通道
            // （遗弃 ≥3 轮 × small_model 槽位 × 六节 schema）。CLI 进程
            // 无 AgentLoop，槽位直接从 config 解析（与 agent_factory 装配
            // 同一原语：resolve_model_config + create_provider +
            // ProviderAdapter）；同步执行（进程即跑即退，无后台可 spawn），
            // 失败/未配置诚实注记，不阻塞分叉本体。
            let summary_line = generate_branch_summary_cli(&home, &info).await;
            println!("✅ 会话分支完成：");
            println!("  源会话   : {}（未改动）", info.source_key);
            println!("  新会话   : {}", info.new_key);
            println!(
                "  边界     : 第 {} 轮（保留前 {} 行 / 源会话共 {} 行）",
                info.at_turn,
                info.kept_messages,
                info.kept_messages + info.dropped_messages
            );
            println!("  {}", summary_line);
            println!(
                "  聊天记录 : 逐行原样复制 {} 行（时间戳等原字段保真）",
                info.chat_log_lines
            );
            if let Some(ws_id) = info.new_key.strip_prefix(WEB_SESSION_KEY_PREFIX) {
                println!(
                    "  打开方式 : WebSocket 消息 metadata.session_id={}（Dashboard/Chat 直接可用）",
                    ws_id
                );
            }
            println!("  home     : {}", home.display());
            Ok(())
        }
    }
}

/// `session list` 排序单一真相源：updated 倒序；**同 updated 平局按 key
/// 升序 tie-break**（BUG-20261201-113：updated 格式化到分钟精度，平局
/// 常态（批量 fork/导入会话），无 tie-break 时稳定排序落 read_dir 平台序
/// ——NTFS 字典序 vs ext4 哈希序，跨平台/目录变动后输出漂移，违反
/// BUG-20261114-050「user-visible listings must be deterministic」成文
/// 约定）。抽函数供测试直测排序契约。
fn sort_session_rows(rows: &mut [(String, usize, usize, String, String)]) {
    rows.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.0.cmp(&b.0)));
}

/// `session list`：读 sessions 目录（元数据：key / updated / 摘要标签），
/// 轮数与行数按各会话的 chat_log jsonl 统计（jsonl 是
/// 轮次语义的权威定义——store 被压缩/TTL 删过之后其条数不代表可分支内
/// 容）。jsonl 缺失（纯 store 残留）显示 0/0。按 updated 倒序。
fn list_sessions(home: &Path) -> Result<()> {
    let dir = common::sessions_dir(home);
    let mut rows: Vec<(String, usize, usize, String, String)> = Vec::new();
    if dir.is_dir() {
        for entry in std::fs::read_dir(&dir)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(data) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Ok(s) = serde_json::from_str::<nemesis_agent::session::StoredSession>(&data) else {
                continue;
            };
            let summary_tag = if s.summary.is_empty() {
                String::new()
            } else {
                format!("（摘要 {}字）", s.summary.chars().count())
            };
            let (log_rows, _, _, _) =
                nemesis_agent::chat_log::read_chat_log(&s.key, usize::MAX, None);
            rows.push((
                s.key.clone(),
                row_user_turn_count(&log_rows),
                log_rows.len(),
                s.updated.format("%Y-%m-%d %H:%M").to_string(),
                summary_tag,
            ));
        }
    }
    if rows.is_empty() {
        println!("（{} 下没有会话文件）", dir.display());
        return Ok(());
    }
    sort_session_rows(&mut rows);
    println!(
        "{:<44} {:>6} {:>9}  {:<16} ",
        "SESSION KEY", "TURNS", "ROWS", "UPDATED"
    );
    for (key, turns, msgs, updated, tag) in &rows {
        println!(
            "{:<44} {:>6} {:>9}  {:<16} {}",
            key, turns, msgs, updated, tag
        );
    }
    println!(
        "\n（TURNS/ROWS 按 chat_log 统计；home: {}）",
        home.display()
    );
    Ok(())
}

/// CLI 形态的分支摘要生成（与 WSAPI fork 的 通道
/// 对齐）——解析 small_model 槽位 → `prepare_branch_summary_with` → 同一
/// 生成通道 run + 写新会话 meta。返回面向用户的输出行（各闸门的诚实注
/// 记，含跳过原因）。绝不 panic、绝不阻塞分叉本体（任何失败都折算成注
/// 记文案）。
///
/// 根修：必须 async + 直接 await——生产入口在 tokio
/// runtime 上下文内（main 的 multi_thread runtime → async_main →
/// run_command 同步调用本命令），旧实现自建嵌套 current_thread runtime
/// 再 `block_on`，tokio `enter_runtime` 检测到嵌套直接 panic「Cannot
/// start a runtime from within a runtime」，且 panic 点在 fork 落盘之后
/// （fork 成功但零输出、退码 101，用户重试即双 fork）。直接 await 与
/// WSAPI fork 的 async 通道同构，任何调用方运行时形态（multi_thread /
/// current_thread / 无运行时的纯测试）都合法。
async fn generate_branch_summary_cli(
    home: &Path,
    info: &nemesis_agent::session_fork::ForkInfo,
) -> String {
    use nemesis_agent::r#loop::{BRANCH_SUMMARY_MIN_TURNS, prepare_branch_summary_with};

    if info.dropped_user_turns < BRANCH_SUMMARY_MIN_TURNS {
        return format!(
            "分支摘要 : 遗弃 {} 轮（< {BRANCH_SUMMARY_MIN_TURNS}，无需生成）",
            info.dropped_user_turns
        );
    }
    let cfg_path = crate::common::config_path(home);
    let Ok(cfg) = nemesis_config::load_config(&cfg_path) else {
        return "分支摘要 : 跳过（config 加载失败）".to_string();
    };
    let Some(small_ref) = cfg
        .agents
        .small_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return format!(
            "分支摘要 : 跳过（agents.small_model 未配置；遗弃 {} 轮）",
            info.dropped_user_turns
        );
    };
    let Ok(resolution) = nemesis_config::resolve_model_config(&cfg, small_ref) else {
        return format!("分支摘要 : 跳过（small_model '{small_ref}' 解析失败）");
    };
    let factory_cfg = nemesis_providers::factory::FactoryConfig {
        proxy: resolution.proxy.clone(),
        stream_mode: resolution.stream_mode.clone(),
        cache_breakpoints: resolution.cache_breakpoints,
        extra_body: resolution.extra_body.clone(),
        llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
        api_key: resolution.api_key.clone(),
        api_base: resolution.api_base.clone(),
        // workspace = <home>/workspace（BUG-20261125-018：CLI 型 lane 子进程
        // cwd 消费该字段，与 gateway 冷启动 agent_factory 口径对齐——裸 home
        // 会让 claude-cli/codex-cli 落在 .nemesisbot 根而非工作区）。
        workspace: home.join("workspace").to_string_lossy().to_string(),
        connect_mode: resolution.connect_mode.clone(),
        protocol: resolution.protocol.clone(),
        timeout_secs: resolution.timeout_secs,
        account_id: String::new(),
        headers: std::collections::HashMap::new(),
    };
    let Ok(provider) = nemesis_providers::factory::create_provider(&factory_cfg) else {
        return format!("分支摘要 : 跳过（small_model '{small_ref}' provider 构造失败）");
    };
    let adapter = nemesis_web::ProviderAdapter::new(provider, resolution.model_name.clone());
    let Some(prepared) = prepare_branch_summary_with(
        std::sync::Arc::new(adapter),
        resolution.model_name.clone(),
        &info.new_key,
        &info.dropped_rows,
        info.dropped_user_turns,
    ) else {
        return "分支摘要 : 跳过（遗弃内容为空）".to_string();
    };
    // 执行段：直接 await（与 WSAPI 形态同一 async 通道；WSAPI 走
    // spawn_write 后台落盘，这里前台等待完成再报告结果）。
    match prepared.run().await {
        Some(summary) => {
            let chars = summary.chars().count();
            nemesis_agent::chat_log::write_session_branch_summary(&info.new_key, &summary);
            format!("分支摘要 : 已生成写入新会话（{chars} 字）")
        }
        None => "分支摘要 : 生成失败/为空（诚实跳过，不影响分叉本体）".to_string(),
    }
}

/// `session show`：轮次边界表 — 每个完整 user 轮一行（轮号 / 边界含义 /
/// 首条消息预览）。按 chat_log jsonl 行统计（与 fork 切口同源）。
fn show_turns(session_key: &str) -> Result<()> {
    let (rows, _, _, _) = nemesis_agent::chat_log::read_chat_log(session_key, usize::MAX, None);
    if rows.is_empty() {
        bail!(
            "会话 {:?} 不存在或聊天记录（jsonl）为空（用 session list 查看可用 key）",
            session_key
        );
    }
    let turns = row_user_turn_count(&rows);
    if turns == 0 {
        bail!("会话 {:?} 没有完整 user 轮次，无可分支内容", session_key);
    }
    println!(
        "会话 {} 共 {} 轮 / {} 行聊天记录：",
        session_key,
        turns,
        rows.len()
    );
    let mut turn = 0usize;
    let mut preview: Option<&str> = None;
    let mut acc = 0usize;
    for v in &rows {
        let role = v.get("role").and_then(|r| r.as_str()).unwrap_or("");
        if role == "user" {
            if let Some(p) = preview.take() {
                println!(
                    "  --at {:<3} 保留前 {} 轮（{} 行）  首条: {}",
                    turn, turn, acc, p
                );
                acc = 0;
            }
            turn += 1;
            preview = v.get("content").and_then(|c| c.as_str());
        }
        acc += 1;
    }
    if let Some(p) = preview {
        println!(
            "  --at {:<3} 保留前 {} 轮（{} 行）  首条: {}",
            turn, turn, acc, p
        );
    }
    println!("  （--at {} = 全量分支；省略 --at 默认全量）", turns);
    Ok(())
}

/// 交互选边界：仅在 TTY 下询问；非 TTY（脚本/管道）默认全量。
fn interactive_pick(session_key: &str) -> Result<Option<usize>> {
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    show_turns(session_key)?;
    print!("\n要分支到第几轮？（回车 = 全量分支）> ");
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    match line.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(Some(n)),
        _ => bail!("无效轮次 {:?}（需要 >= 1 的整数，或回车全量）", line),
    }
}

#[cfg(test)]
mod tests;
