//! `nemesisbot run` — headless 单任务执行（devtool-upgrade）。
//!
//! 一条命令、一个任务、跑完即退——无端口、
//! 无 gateway、无 web/通道/集群装配。与 `nemesisbot agent --message` 的
//! 本质差异：`run` 走 **agent_factory 的完整装配**（SharedResources +
//! `build_agent_loop`），因此安全 8 层 + guardian + tier 过滤 + spill +
//! turn_guard + estop（经跟随器镜像 gateway 急停）与 gateway **同源生效**
//! ——headless 是编码 agent 的第二入口，不是安全旁路。任务执行走
//! `AgentLoop::run_detached_events`（与 spawn 子代理同一条 `run_with_trace`
//! 链路，全治理），会话跑完即弃不落盘。
//!
//! - 任务来源：位置参数，或 `-` / 缺省 = 从 stdin 读（管道友好）。
//! - `--workspace DIR`：工作区覆盖（config.json 仍从 home 解析）。
//! - `--mode plan|build`：双模式，plan 只读 + plans/ 写放行。
//! - `--model ALIAS`：本次运行覆盖模型（须在 model_list 内）。
//! - `--format json`： NDJSON 事件流（schema 见
//!   `k2-ndjson-event-stream-schema`）——
//!   tool_start/tool_end 实时逐行输出，turn/final/error 任务结束后按序输出；
//!   stdout 只承载 NDJSON 行，日志/告警一律 stderr。
//! - `--thinking`：思考链开关（默认关， opt-in）。开启后轮级
//!   reasoning（AgentEvent::RoundText 的 reasoning 字段，全模型捕获）
//!   随执行输出：json 模式新增 `thinking` NDJSON type；text 模式逐行打
//!   `[thinking] ` 前缀行到 stderr（stdout 仍只承载最终回复/NDJSON）。
//! - 退出码：0 = agent 正常完成；1 = 装配失败或 agent 报错（stderr）。
//!   文本模式 stdout 只承载最终回复；json 模式只承载 NDJSON 行——管道可安全截取。

use std::path::PathBuf;
use std::sync::Arc;

use crate::common;

// ---------------------------------------------------------------------------
// 纯函数核心（测试对象）：参数校验 + 事件折叠
// ---------------------------------------------------------------------------

/// 任务来源：位置参数原文，或 stdin（`-` / 缺省）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskSource {
    /// 命令行位置参数给出的任务原文。
    Arg(String),
    /// 从 stdin 读取任务原文（管道/重定向）。
    Stdin,
}

/// 输出格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    /// 人类可读：stdout 只输出最终回复。
    Text,
    /// NDJSON 事件流：tool_start/tool_end 实时、turn/final/error 收尾
    /// （schema 固定，供脚本消费；见 docs/INFO 契约文档）。
    Json,
}

/// 校验后的运行配置（`validate` 的产物）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedRun {
    pub task: TaskSource,
    pub workspace: Option<PathBuf>,
    pub mode: nemesis_agent::types::AgentMode,
    pub format: OutputFormat,
    /// 0 = 用配置默认（透传 `DetachedOpts.max_turns` 语义）。
    pub max_turns: u32,
    pub model: Option<String>,
    /// 思考链开关（`--thinking`，默认关）：开 = json 模式多 thinking 行 /
    /// text 模式 stderr `[thinking]` 前缀行。
    pub thinking: bool,
}

/// 校验/归一 CLI 参数（纯函数）。`Err` = 用户可读错误（含 remedy）。
#[allow(clippy::too_many_arguments)]
pub fn validate(
    task: Option<String>,
    workspace: Option<PathBuf>,
    mode: Option<&str>,
    format: Option<&str>,
    max_turns: Option<u32>,
    model: Option<String>,
    thinking: bool,
) -> Result<ValidatedRun, String> {
    // `-` 与缺省同义 = stdin。
    let task = match task {
        Some(t) if t == "-" => TaskSource::Stdin,
        Some(t) => TaskSource::Arg(t),
        None => TaskSource::Stdin,
    };
    let mode = match mode {
        None => nemesis_agent::types::AgentMode::Build,
        Some(s) => nemesis_agent::types::AgentMode::parse(s)
            .ok_or_else(|| format!("Unknown mode '{s}'. Must be 'plan' or 'build'."))?,
    };
    let format = match format {
        None => OutputFormat::Text,
        Some("text") => OutputFormat::Text,
        Some("json") => OutputFormat::Json,
        Some(other) => {
            return Err(format!(
                "Unknown format '{other}'. Must be 'text' or 'json'."
            ));
        }
    };
    Ok(ValidatedRun {
        task,
        workspace,
        mode,
        format,
        max_turns: max_turns.unwrap_or(0),
        model,
        thinking,
    })
}

/// 文本模式的事件折叠（纯函数）：`(final_output, error)`。
/// Done 优先于 Error（与 `run_detached` 同序）；两者皆无 = 无输出。
pub fn fold_text(events: &[nemesis_agent::types::AgentEvent]) -> (Option<String>, Option<String>) {
    let mut done: Option<String> = None;
    let mut error: Option<String> = None;
    for e in events {
        match e {
            nemesis_agent::types::AgentEvent::Done(m) => done = Some(m.clone()),
            nemesis_agent::types::AgentEvent::Error(e) => error = Some(e.clone()),
            _ => {}
        }
    }
    (done, error)
}

// ---------------------------------------------------------------------------
// NDJSON 序列化（纯函数，schema 固定进 docs/INFO 契约文档）
// ---------------------------------------------------------------------------

/// 实时事件 → NDJSON 行。只输出 schema 内的 `tool_start` / `tool_end`；
/// `TodoUpdated` / `ModeChanged` 不在 v1 契约内，返回 `None` 跳过
/// （不向脚本发送未知 type——消费方按固定 type 解析）。
///
/// `thinking`（`--thinking` 开关）：开启时 `RoundText` 携带非空 reasoning
/// → 额外输出 `{"type":"thinking","text":…}` 行（思考链 opt-in）；
/// 关闭 = 行为与现状逐字节一致（RoundText 全部落 `_` 跳过）。
pub fn serialize_live_event(
    ev: &nemesis_types::agent::AgentEvent,
    thinking: bool,
) -> Option<String> {
    let line = match ev {
        nemesis_types::agent::AgentEvent::ToolStarted {
            call_id,
            tool,
            args_preview,
            ..
        } => serde_json::json!({
            "type": "tool_start",
            "call_id": call_id,
            "tool": tool,
            "args_preview": args_preview,
        }),
        nemesis_types::agent::AgentEvent::ToolFinished {
            call_id,
            tool,
            duration_ms,
            ok,
            result_preview,
            ..
        } => serde_json::json!({
            "type": "tool_end",
            "call_id": call_id,
            "tool": tool,
            "duration_ms": duration_ms,
            "ok": ok,
            "result_preview": result_preview,
        }),
        nemesis_types::agent::AgentEvent::RoundText { reasoning, .. }
            if thinking && !reasoning.trim().is_empty() =>
        {
            serde_json::json!({
                "type": "thinking",
                "text": reasoning,
            })
        }
        // v1 契约外：不输出未知 type（诚实边界记录在 schema 文档）。
        _ => return None,
    };
    Some(line.to_string())
}

/// text 模式 + `--thinking` 的思考链行（纯函数）：`RoundText` 携带非空
/// reasoning → 每行加 `[thinking] ` 前缀输出到 stderr（人读 + 可 grep，
/// 多行 reasoning 逐行前缀保持行级可过滤）；关闭或 reasoning 空 = `None`。
pub fn thinking_stderr_line(ev: &nemesis_types::agent::AgentEvent) -> Option<String> {
    if let nemesis_types::agent::AgentEvent::RoundText { reasoning, .. } = ev
        && !reasoning.trim().is_empty()
    {
        return Some(
            reasoning
                .lines()
                .map(|l| format!("[thinking] {l}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    None
}

/// 终结事件集 → NDJSON 行序列（纯函数）。`Message` = 中间轮次文本
/// （`turn`），`Done` = `final`，`Error` = `error`；工具流量跳过
/// （已在执行期实时输出）。这些行在任务**结束后**统一输出——实时性
/// 边界诚实记录在 schema 文档（live 的只有工具生命周期）。
pub fn serialize_terminal_events(events: &[nemesis_agent::types::AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| {
            let line = match e {
                nemesis_agent::types::AgentEvent::Message(m) => {
                    serde_json::json!({ "type": "turn", "text": m })
                }
                nemesis_agent::types::AgentEvent::Done(m) => {
                    serde_json::json!({ "type": "final", "text": m })
                }
                nemesis_agent::types::AgentEvent::Error(e) => {
                    serde_json::json!({ "type": "error", "message": e })
                }
                _ => return None,
            };
            Some(line.to_string())
        })
        .collect()
}

// ---------------------------------------------------------------------------
// 急停接线（补齐）
// ---------------------------------------------------------------------------

/// headless 进程的急停态绑定：进程级共享 EstopState + 跨进程跟随器一次性
/// spawn（幂等）。此前 `..Default::default()` 给本进程一个**孤立**的新建
/// EstopState——loop 的急停闸全部在位却永远无人触发，gateway 全局急停对
/// headless 不可达（与修复的 mcp-serve/acp 同一缺陷类，本入口
/// 被遗漏）。绑定 `shared_estop()` 后，gateway 急停经 `/api/internal`
/// 镜像进来；无 gateway（gateway.json 缺失 / web_port=0）时 discover=None
/// 纯 no-op，headless 行为零变化。
///
/// 独立成函数是回归闸：装配字面量若不再调用它（改回孤立态），clippy
/// dead_code + `bind_estop_*` 测试双闸同红。
fn bind_estop(home: &std::path::Path) -> Arc<nemesis_agent::estop::EstopState> {
    let estop = crate::estop_follower::shared_estop();
    crate::estop_follower::ensure_spawned(home.to_path_buf());
    estop
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

/// Run the headless task. Setup failures and agent errors both bubble as
/// `Err`（dispatch 臂统一 eprintln + exit 1）；正常完成 = 打印最终回复 +
/// `Ok()`（exit 0）。
#[allow(clippy::too_many_arguments)]
pub async fn run(
    home: &std::path::Path,
    task: Option<String>,
    workspace: Option<PathBuf>,
    mode: Option<String>,
    format: Option<String>,
    max_turns: Option<u32>,
    model: Option<String>,
    thinking: bool,
) -> anyhow::Result<()> {
    let v = validate(
        task,
        workspace,
        mode.as_deref(),
        format.as_deref(),
        max_turns,
        model,
        thinking,
    )
    .map_err(anyhow::Error::msg)?;

    // 任务原文：参数或 stdin（空 stdin = 诚实报错，不空跑）。
    let task_text = match &v.task {
        TaskSource::Arg(t) => t.clone(),
        TaskSource::Stdin => {
            use std::io::Read;
            let mut buf = String::new();
            std::io::stdin()
                .read_to_string(&mut buf)
                .map_err(|e| anyhow::anyhow!("failed to read task from stdin: {}", e))?;
            let t = buf.trim().to_string();
            if t.is_empty() {
                anyhow::bail!("empty task: pass a prompt argument or pipe a task via stdin");
            }
            t
        }
    };

    // 1. 配置必须存在（headless 不隐式 onboard）。
    let config_path = common::config_path(home);
    if !config_path.exists() {
        anyhow::bail!(
            "Configuration not found: {}.\nRun 'nemesisbot onboard default' first.",
            config_path.display()
        );
    }
    let cfg = nemesis_config::load_config(&config_path)
        .map_err(|e| anyhow::anyhow!("failed to load config: {}", e))?;
    // 模型 API key 走 credentials.yaml（与 gateway 同一解析路径）。
    nemesis_config::credentials::set_global_credentials_path(
        nemesis_config::credentials::credentials_path_for_home(home),
    );
    // vault：`vault:<alias>` 解析器同点注入。
    #[cfg(feature = "security")]
    crate::security::vault_runtime::install(home);

    // D-3（复核）：会话日志平化迁移（SAN-01）——headless 入口
    // 与 gateway 同源执行。写 session_logs 的路径不止 gateway（loop 持久化/
    // 续行回复都落盘），旧嵌套目录里的历史在任何入口都该可见。幂等 +
    // best-effort，成本近零。
    nemesis_agent::chat_log::migrate_nested_session_logs();

    // 2. 工作区：显式 --workspace 优先；缺省 canonical 布局。不存在则创建
    //    （一次性 mkdir，安全且符合「指向新目录跑任务」的直觉）。
    let workspace_dir = match &v.workspace {
        Some(w) => {
            std::fs::create_dir_all(w)
                .map_err(|e| anyhow::anyhow!("cannot create workspace {}: {}", w.display(), e))?;
            w.clone()
        }
        None => common::workspace_path(home),
    };

    // 会话错误记录（v1 纯追加旁路，与 gateway/acp 同源装配）。
    let se_enabled = cfg
        .session_error
        .as_ref()
        .map(|s| s.recording)
        .unwrap_or(true);
    nemesis_agent::r#loop::session_error_recorder::init(workspace_dir.clone(), se_enabled);

    // 3. SecurityPlugin——与 gateway 完全同一构造（提取的统一定义）。
    // 主闸裁决已内聚（off 档批）：内部读 raw config.json。
    let security_plugin = crate::security::security_setup::build_security_plugin(home).await;

    // 3.5 事件通道（broadcast——Some 时工厂给 AgentLoop 装 ToolEventHook）：
    //     json 模式消费 tool_start/tool_end 实时流；`--thinking` 消费
    //     RoundText 的轮级 reasoning。两者都不需要时保持形态 None =
    //     零 hook 开销。
    let (agent_event_tx, event_rx) = if v.format == OutputFormat::Json || v.thinking {
        let (tx, rx) = tokio::sync::broadcast::channel(256);
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };

    // 4. SharedResources + 完整工厂装配（安全/tier/spill/turn_guard 同源）。
    let config_store = Arc::new(nemesis_config::ConfigStore::from_config(
        cfg.clone(),
        config_path,
    ));
    // 急停态：进程级共享 + 跟随器镜像 gateway（与 acp/mcp-serve 同源
    // ——headless 同样不是急停旁路；Default 的孤立新建态 = 急停闸
    // 在位却无人可达）。BUG-20261205-004：同一 Arc 下穿 B4 后台注册表
    // ——headless 的后台任务同样吃急停收杀。
    let estop = bind_estop(home);
    // BUG-20261205-004：estop 联动——急停 = 全部 B4 后台任务收杀。attach
    // 在 literal 前完成（literal 会 move 走 Arc）；headless 退出路径既有
    // kill_all 收尾，本行补齐「急停中途」面；watcher 首任务 start 时
    // lazy spawn，release 不动作。
    let estop_for_registry = std::sync::Arc::clone(&estop);
    // BUG-20261215-001：headless 记忆面与 gateway 同源接线（config
    // memory.enabled + plugin_onnx 闸双闸）——此前字面量漏该字段 = 恒 None，
    // headless 成为配置意图旁路（同函数 estop/experts 注释明言「headless
    // 不是旁路」纪律；闸未放行的环境诚实缺席并留决策日志）。
    let memory_manager = crate::agent_factory::maybe_memory_manager(home, &cfg).await?;
    // BUG-20261216-022：headless skills 面与 gateway 同源接线（loader 恒建 +
    // registry 按 config.skills.json 装配）——此前字面量漏两字段 = 恒 None，
    // skills_list/skills_info/find_skills/install_skill 四工具在 headless 全部
    // 缺席（同函数 memory 注释同款「headless 不是旁路」纪律的漏网面）。
    let (skills_loader, skills_registry) = crate::agent_factory::maybe_skills_family(home, &cfg);
    let shared = Arc::new(crate::agent_factory::SharedResources {
        home: home.to_path_buf(),
        workspace: workspace_dir.clone(),
        // bot 资产锚定根（BUG-20261226-027）：headless --workspace 是用户
        // 显意志（BUG-20261212-108 同一口径），资产跟随 workspace 同值。
        asset_workspace: workspace_dir.clone(),
        config_store,
        security_plugin,
        mcp_enabled: cfg.mcp.as_ref().map(|m| m.enabled).unwrap_or(false),
        mcp_config_path: common::mcp_config_path(home),
        agent_event_tx,
        // 入口形态（gap ⑤）：headless 单任务——无交互界面、跑完即退的
        // 语境说明随身份基座注入（pro 体系；classic 忽略）。
        entrance: nemesis_agent::prompt::Entrance::Headless,
        estop,
        // 专家子代理资源层（2026-11-13）：与 gateway 同型装配——headless
        // 不是专家旁路（批次④闭环测试补齐）。workspace/experts/ 目录即
        // 注册表，目录缺席 = 空名册常态。
        experts: Some(Arc::new(
            crate::board::experts_store::ExpertsStore::new(&workspace_dir)
                // 专家模式策略现读源（agents.experts fresh-read）。
                .with_config_path(crate::common::config_path(home)),
        )),
        memory_manager,
        // BUG-20261216-022：skills 面（loader + registry）接线，同上纪律。
        skills_loader,
        skills_registry,
        ..Default::default()
    });
    shared.background_registry.attach_estop(estop_for_registry);
    // 本机开发环境工具链启动锚点自检（与 gateway 同源策略，同步 await——run
    // 跑完即退，gateway 那种 spawn 后台在这里没机会完成）：
    // - 配置缺失 → 首扫落盘（一次性成本，后续 run 走轻量锚点校验）；
    // - 已有配置 → 锚点存在性校验，有效项零子进程不动，失效项定向重探修正。
    // 失败诚实 warn 不阻塞任务（注入面缺席 = 零字节段，与 gateway 同语义）。
    {
        let dev_env_cfg_path = nemesis_path::resolve_dev_env_config_path_in_workspace(
            &std::path::PathBuf::from(&workspace_dir),
        );
        match nemesis_agent::dev_env::verify_and_repair_on_startup(&dev_env_cfg_path).await {
            Ok(report) => {
                if report.initial_full_scan {
                    tracing::info!("[DevEnv] headless run: initial host toolchain scan completed");
                } else {
                    tracing::debug!(
                        reprobed = ?report.reprobed_builtins,
                        fixed_overrides = ?report.auto_fixed_overrides,
                        fixed_custom = ?report.auto_fixed_custom,
                        "[DevEnv] headless run: anchor verify settled"
                    );
                }
            }
            Err(e) => tracing::warn!("[DevEnv] headless run: startup verify failed: {e}"),
        }
    }
    let agent_loop = crate::agent_factory::build_agent_loop(&shared)
        .map_err(|e| anyhow::anyhow!("failed to build agent loop: {}", e))?;

    // 5. --model 覆盖：build_agent_loop 从 config 解析了默认模型；这里换上
    //    指定模型（与 agent_factory 同一个 resolve→factory→adapter 链），
    //    set_provider_and_model 内部顺带刷新 tier。
    if let Some(model_ref) = &v.model {
        let resolution = nemesis_config::resolve_model_config(&cfg, model_ref).map_err(|e| {
            anyhow::anyhow!(
                "model '{}': {} (add it first: nemesisbot model add --model <provider/model> --key KEY)",
                model_ref,
                e
            )
        })?;
        let factory_cfg = nemesis_providers::factory::FactoryConfig {
            proxy: resolution.proxy.clone(),
            stream_mode: resolution.stream_mode.clone(),
            cache_breakpoints: resolution.cache_breakpoints,
            extra_body: resolution.extra_body.clone(),
            llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
            api_key: resolution.api_key.clone(),
            api_base: resolution.api_base.clone(),
            workspace: workspace_dir.to_string_lossy().to_string(),
            connect_mode: resolution.connect_mode,
            protocol: resolution.protocol.clone(),
            timeout_secs: resolution.timeout_secs,
            account_id: String::new(),
            headers: std::collections::HashMap::new(),
        };
        let provider: Arc<dyn nemesis_providers::router::LLMProvider> =
            nemesis_providers::factory::create_provider(&factory_cfg)
                .map_err(|e| anyhow::anyhow!("failed to create provider: {}", e))?;
        // BUG-20261216-023：--model 覆盖与启动装配/热切同源——被选模型的
        // `fallback_to` 链同点包装。此前裸 provider 直接换装，把启动装配
        // 刚建好的链整个顶掉（实机实证：链装好 chain_length=2，--model
        // 换装后主级失败零轮转直落终局错误）。
        let provider = crate::agent_factory::wrap_fallback_chain(
            &cfg,
            &resolution.model_name,
            &workspace_dir,
            provider,
        );
        let adapter = nemesis_web::ProviderAdapter::new(provider, resolution.model_name.clone());
        agent_loop.set_provider_and_model(Arc::new(adapter), resolution.model_name.clone());
    }

    // 6. --mode：plan/build 双模式（事件发空 session —— headless 无 web
    //    订阅者，广播静默空转）。
    agent_loop.set_mode_with_event(v.mode, "", "");

    // 7. 跑任务（depth 0 = 顶层；全治理链路同 spawn 子代理）。
    //     json / `--thinking` 模式：run_detached_events 放进独立任务，主任务
    //     边执行边从 broadcast 消费实时事件逐行输出（json = NDJSON stdout；
    //     text+thinking = `[thinking]` 行 stderr）；执行完成后排干残余、再按
    //     序输出终结行——broadcast send 同步入缓冲 + 任务完成先行发生于
    //     排干，顺序有保证（实时行不会落在终结行之后）。
    //
    //     match 包进 async block：块内 `?` 短路到块边界而非函数——任何错误
    //     路径都要先过下面的 kill_all 收尾再返回（BUG-20261130-092）。
    let result = async {
        match v.format {
            OutputFormat::Text => {
                if v.thinking {
                    let rx = event_rx.expect("thinking 模式必有事件接收端");
                    let events = run_detached_streaming(
                        Arc::clone(&agent_loop),
                        &task_text,
                        v.max_turns,
                        rx,
                        &|ev| {
                            if let Some(line) = thinking_stderr_line(ev) {
                                eprintln!("{}", line);
                            }
                        },
                    )
                    .await?;
                    fold_and_finish(&events)
                } else {
                    let events = agent_loop
                        .run_detached_events(
                            &task_text,
                            nemesis_agent::r#loop::DetachedOpts {
                                depth: 0,
                                max_turns: v.max_turns,
                                ..Default::default()
                            },
                        )
                        .await;
                    fold_and_finish(&events)
                }
            }
            OutputFormat::Json => {
                let rx = event_rx.expect("json 模式必有事件接收端");
                let thinking = v.thinking;
                let events = run_detached_streaming(
                    Arc::clone(&agent_loop),
                    &task_text,
                    v.max_turns,
                    rx,
                    &move |ev| {
                        if let Some(line) = serialize_live_event(ev, thinking) {
                            println!("{}", line);
                        }
                    },
                )
                .await?;
                for line in serialize_terminal_events(&events) {
                    println!("{}", line);
                }
                // 退出码语义与文本模式同源折叠除——但不再裸打印 final 文本
                // （它已作为 {"type":"final"} 行输出，stdout 只承载 NDJSON）。
                match fold_text(&events) {
                    (Some(_), _) => Ok(()),
                    (None, Some(e)) => Err(anyhow::anyhow!("agent error: {}", e)),
                    (None, None) => Err(anyhow::anyhow!("agent produced no output")),
                }
            }
        }
    }
    .await;

    // BUG-20261130-092 收尾接线：main.rs 错误臂 process::exit(1) 跳过
    // runtime shutdown_timeout → 在飞 background_start 子进程的
    // kill_on_drop 兜底失效 → 孤儿进程（ghost-socket 族：持端口不退）。
    // 返回前确定性收割全部在飞后台任务（空表零开销直通）；成功路径同样
    // 收尾——一次性 run 本就不该带着在飞子进程退出。注记走 stderr：
    // text 模式 stdout 只承载最终回复、json 模式 stdout 纯 NDJSON。
    let reaped = shared.background_registry.kill_all().await;
    if reaped > 0 {
        eprintln!("[run] killed {} background job(s) before exit", reaped);
    }
    result
}

/// 共享的「边执行边消费实时事件」驱动器（json 与 text+thinking 两分支
/// 同构部分，提取）：执行任务放进独立任务，主任务从 broadcast
/// 实时消费（每事件交 `emit` 决定映射与去向），执行完成后排干残余、返回
/// 全量事件集（终结行/折叠由调用方输出）。
///
/// 类型注记：broadcast 通道承载 `nemesis_types::agent::AgentEvent`（实时
/// 遥测枚举：ToolStarted/ToolFinished/RoundText/…），`run_detached_events`
/// 返回 `nemesis_agent::types::AgentEvent`（loop 内部枚举：Message/…/
/// Done/Error）——两个同名不同形的类型，别混。
async fn run_detached_streaming(
    agent_loop: Arc<nemesis_agent::r#loop::AgentLoop>,
    task_text: &str,
    max_turns: u32,
    mut rx: tokio::sync::broadcast::Receiver<nemesis_types::agent::AgentEvent>,
    emit: &dyn Fn(&nemesis_types::agent::AgentEvent),
) -> anyhow::Result<Vec<nemesis_agent::types::AgentEvent>> {
    let task_loop = Arc::clone(&agent_loop);
    let task_text = task_text.to_string();
    let mut handle = tokio::spawn(async move {
        task_loop
            .run_detached_events(
                &task_text,
                nemesis_agent::r#loop::DetachedOpts {
                    depth: 0,
                    max_turns,
                    ..Default::default()
                },
            )
            .await
    });
    // 实时消费事件，直到执行任务完成。注意：select 的 handle 分支会
    // **消费** JoinHandle 的完成态输出——之后再 await 就是「JoinHandle
    // polled after completion」panic（实测抓到过），所以完成态结果必须在
    // 分支里接住，不存在第二次 poll。
    let mut finished: Option<
        Result<Vec<nemesis_agent::types::AgentEvent>, tokio::task::JoinError>,
    > = None;
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(ev) => emit(&ev),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    // 消费太慢丢帧：诚实注记走 stderr（stdout 只承载 NDJSON 行）。
                    eprintln!("ndjson: {} live events dropped (consumer too slow)", n);
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },
            res = &mut handle => {
                finished = Some(res);
                break;
            }
        }
    }
    let events = match finished {
        Some(res) => res.map_err(|e| anyhow::anyhow!("agent task join error: {}", e))?,
        // Closed 先退出（理论上不可能：senders 活到本函数结束）——
        // handle 未被 poll 至完成，这里首 poll 合法。
        None => handle
            .await
            .map_err(|e| anyhow::anyhow!("agent task join error: {}", e))?,
    };
    // 排干执行完成前已入缓冲的残余事件（send 先于任务完成，必已入缓冲）。
    // drain_residual 穿透 Lagged：环形缓冲被覆盖时游标已推进到最旧
    // 存活事件，尾部（配对的 tool_end 等）仍可读，不得提前终止。
    for ev in crate::session::event_drain::drain_residual(&mut rx) {
        emit(&ev);
    }
    Ok(events)
}

/// 折叠终结事件并落退出码语义（仅文本模式）：Done→stdout+Ok；仅
/// Error→Err；两者皆无→诚实报错。
fn fold_and_finish(events: &[nemesis_agent::types::AgentEvent]) -> anyhow::Result<()> {
    match fold_text(events) {
        (Some(m), _) => {
            println!("{}", m);
            Ok(())
        }
        (None, Some(e)) => Err(anyhow::anyhow!("agent error: {}", e)),
        (None, None) => Err(anyhow::anyhow!("agent produced no output")),
    }
}

#[cfg(test)]
mod tests;
