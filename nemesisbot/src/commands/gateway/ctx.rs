// ---------------------------------------------------------------------------
// GatewayCtx（计划）：跨相位状态收编容器 + `GatewayCtx::assemble`。
//
// PB-0 bootstrap + PB-1 单例预装配（计划口径原 1561–2459 行，
// Steps 1–9b）整体迁入 assemble；run() 前段收缩为一次 assemble 调用 + 影子
// 重绑。`--relay` 纯中继早退（Step 5b）在 assemble 内部处理——返回 None 时
// run() 直接 Ok 退出；run_relay 语义不变；channel_guard 仍护住 run() 全部
// 早退路径（留在 run() 骨架首部）。
//
// 字段清单 = PB-0/PB-1 产物中被下游相位（PB-2..PB-9）消费的完整集合：
// 基础清单中本区间产物 + 十二变量表中产于本区间的条目
// （resolution / chat_secret_store / bridge_outbound_handle）。表外机械
// 必需项（agent_outbound_tx / model_name / llm_provider / mcp_enabled /
// skills_* / board_quota / config_path——SharedResources 字面量与 PB-8
// judge、PB-6 svc_mgr 的直接消费点）按收编规则补入，实施报告如实
// 记录。行号注记均为计划口径（拆解前 6,735 行版）。
// ---------------------------------------------------------------------------

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use tracing::{info, warn};

// 消费方对称门控（裁剪验证补）：三消费点分别在 workflow（工作流扫描
// 循环）/ board（看板备份扫描循环）/ ziwei（紫微循环）三门内——三门全
// 关的裁剪态此导入失活告警。
#[cfg(any(feature = "workflow", feature = "board", feature = "ziwei"))]
use crate::commands::gateway::shutdown::{terminal_cancel_token, terminal_loop_tick};
use crate::common;

#[cfg(feature = "board")]
use super::fire_board_autopilot;
#[cfg(feature = "workflow")]
use super::migrate_legacy_workflow_dir;
use super::run_relay;

/// （扩展计划）：出站单消息 DLP 脱敏——agent outbound → bus 桥内
/// 逐消息调用（agent 产出的唯一漏斗，channels manager 不重复过滤）。
/// 槽空（init_agent 装配前，此窗口不可能有出站流量）= 直通；
/// `Some(None)`（安全关闭）或无 DLP 引擎 = 直通；
/// **改写闸（BUG-20261110-046 邻域复查补齐）**：仅当存在 enforcing 档
/// 命中（effective_action = block/redact，即 High/Medium 置信，或
/// low_confidence_action 显式配置为 block/redact）才授权改写；纯观测档
///（Low/log，IP/邮箱/电话）直通不改写——出站打码是脱敏不是内容审查，
/// 观测档命中改写会把正常回复里的地址/联系方式打成 [REDACTED]。
/// 与 `nemesis-agent/src/loop/output_rescan.rs` 出侧语义同源（出侧改写
/// 必须由明确配置授权，不比入参侧更激进）。
/// 命中 enforcing 档 → 内容替换为脱敏文本 + 审计链留痕（operation=
/// `dlp_outbound_redact`，reason=命中摘要，不落原始内容）。
#[cfg(feature = "security")]
fn apply_outbound_dlp(
    slot: &std::sync::OnceLock<Option<Arc<nemesis_security::pipeline::SecurityPlugin>>>,
    msg: &mut nemesis_types::channel::OutboundMessage,
) {
    let Some(Some(plugin)) = slot.get() else {
        return;
    };
    let Some(dlp) = plugin.dlp_engine() else {
        return;
    };
    let result = dlp.scan_text(&msg.content);
    if !result.has_matches {
        return;
    }
    if !result
        .matches
        .iter()
        .any(|m| m.effective_action == "block" || m.effective_action == "redact")
    {
        tracing::debug!(
            count = result.matches.len(),
            "[Gateway] outbound DLP matches are observe-only, message passed through"
        );
        return;
    }
    let redacted = dlp.redact_content(&msg.content);
    if redacted == msg.content {
        return;
    }
    if let Some(chain) = plugin.audit_chain() {
        chain.append_observed(
            "dlp_outbound_redact",
            "",
            "agent",
            "gateway_outbound_bridge",
            &format!("{}/{}", msg.channel, msg.chat_id),
            "redacted",
            &result.summary,
        );
    }
    info!(
        "[Gateway] outbound DLP redacted ({} -> {} bytes) for {}/{}",
        msg.content.len(),
        redacted.len(),
        msg.channel,
        msg.chat_id
    );
    msg.content = redacted;
}

/// 跨相位状态容器。字段名与原 run() 局部名逐字一致——下游以影子
/// 重绑（owned clone）沿用原名，所有权拓扑与原单绑定等价。晚绑定槽按
/// 原则 6 只收编不改模式；feature 门字段沿用原局部声明门，逐字段保留。
pub(crate) struct GatewayCtx {
    // --- 身份与配置---
    pub home: PathBuf,
    pub config_path: PathBuf,
    pub config_store: Arc<nemesis_config::ConfigStore>,
    /// 启动快照（一次性读；live 消费者走 config_store.handle()）。
    pub cfg: nemesis_config::Config,
    /// ProviderResolution 整体跨相位（原 1700 → PB-5 set_model_info/streaming、
    ///
    pub resolution: nemesis_config::ProviderResolution,
    /// `resolution.model_name` 快照（SharedResources/web model_info 消费）。
    pub model_name: String,
    // --- 消息主干---
    pub bus: Arc<nemesis_bus::MessageBus>,
    pub cron_service: Arc<std::sync::Mutex<nemesis_cron::service::CronService>>,
    pub conv_router: nemesis_web::SharedConvRouter,
    /// estop 单例（集群装配前创建，四方共享同一 Arc）。
    pub estop: Arc<nemesis_agent::estop::EstopState>,
    /// 进程终态令牌测试注入口（BUG-20261115-046）：Some = post_agent
    /// 常驻循环（board watcher）改挂此局部令牌。背景：run_runtime 全链
    /// 测试经生产停机路径（Step 24 cancel_terminal_tasks）不可逆 cancel
    /// 进程全局令牌——并行测试进程里全局令牌随时可能已毒化，断言常驻
    /// 循环活性的测试挂全局令牌会 born-dead（watcher 首 poll 拍完基线
    /// 即被前置 is_cancelled 短路收线，SSE 永不发布）。生产恒 None
    /// （= 全局 terminal_cancel_token()，语义不变）。
    pub terminal_cancel_override: Option<tokio_util::sync::CancellationToken>,
    // QUIC 中继（quic-relay）自 QUIC 插件化起无 ctx 字段：
    // 运行面在 plugin_roaming C-ABI 插件，句柄住 loader 静态槽
    //（[`crate::plugins::roaming_plugin_loader::plugin_handle`]，进程级单例）——
    // init_cluster 闸拉起、post_agent 注入 web 面、runtime teardown 停机。
    pub data_store: Option<Arc<nemesis_data::DataStore>>,
    /// Step 8 出站桥的 agent 端 mpsc 发送半（PB-4 装入 SharedResources）。
    pub agent_outbound_tx: tokio::sync::mpsc::Sender<nemesis_types::channel::OutboundMessage>,
    /// Step 8 出站桥任务句柄（PB-9 teardown.abort()）。JoinHandle
    /// 非 Clone，run() 侧以引用重绑。
    pub bridge_outbound_handle: tokio::task::JoinHandle<()>,
    pub mcp_enabled: bool,
    // --- PB-1 建栈子系统单例（feature 门逐字沿用原局部声明）---
    pub skills_loader_arc: Option<Arc<nemesis_skills::loader::SkillsLoader>>,
    pub skills_registry_arc: Option<Arc<nemesis_skills::registry::RegistryManager>>,
    #[cfg(feature = "board")]
    pub board_store: Option<Arc<nemesis_board::BoardStore>>,
    #[cfg(feature = "memory")]
    pub memory_manager_for_web: Option<Arc<nemesis_memory::manager::MemoryManager>>,
    #[cfg(feature = "forge")]
    pub forge_for_web: Option<Arc<nemesis_forge::forge::Forge>>,
    #[cfg(feature = "forge")]
    pub forge_executor_for_tools: Option<Arc<nemesis_forge::forge_tools::ForgeToolExecutor>>,
    #[cfg(feature = "workflow")]
    pub workflow_engine: Arc<nemesis_workflow::engine::WorkflowEngine>,
    /// 与 workflow 引擎共享的工具注册表（PB-4 AgentToolAdapter 桥接填装）。
    #[cfg(feature = "workflow")]
    pub workflow_tool_registry: Arc<nemesis_tools::registry::ToolRegistry>,
    /// 原 1772 → set_chat_secret_store@5317（PB-5）。
    #[cfg(feature = "workflow")]
    pub chat_secret_store: Arc<nemesis_workflow::chat_secrets::ChatSecretStore>,
    // --- 晚绑定槽（原则 6：模式不变，集中收编）---
    /// 当前主 AgentLoop 动态解析槽。写者唯一 = AgentLoopServiceAdapter
    /// （start 写 Some / stop 写 None）；读者 = board 评审链（moderator）、
    /// board_issue 工具、workflow agent 节点、workflow 工具执行体、web
    /// 模型切换。agent stop→start 重建后全部读者解析到最新 loop
    /// （BUG-20261108-012：此前 OnceLock 静态绑定初始 loop，重启后打死旧
    /// 实例——旧 persona 缓存 + 孤儿 loop 泄漏）。门控放宽到 workflow：
    /// workflow agent 节点/工具执行体也读此槽（无 board 时同样需要）。
    pub board_moderator_loop:
        Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    #[cfg(all(feature = "board", feature = "cluster"))]
    pub autopilot_cluster_slot: Arc<std::sync::OnceLock<Arc<nemesis_cluster::cluster::Cluster>>>,
    /// Swarm 本节点对外 web 基址槽（PB-7 落槽、PB-5 资产签名读）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    pub board_asset_url_slot: nemesis_board::AdvertisedUrl,
    /// Swarm master 侧讨论额度台账（PB-2 讨论桥 + PB-5 board service）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    pub board_quota: Arc<nemesis_board::quota::QuotaLedger>,
    /// （扩展计划）：出站 DLP 脱敏闸槽——Step 9 出站桥先于 Step 9b
    /// security_plugin 装配创建，init_agent 装配后回填。桥内逐消息查槽：
    /// 槽空 = 直通（装配前不可能有出站流量——agent loop 尚未创建）；
    /// `Some(None)` = 安全关闭直通；`Some(Some(plugin))` = 有 DLP 引擎才
    /// 逐消息脱敏（单一漏斗原则：channels manager 不重复过滤）。
    #[cfg(feature = "security")]
    pub outbound_dlp_slot:
        Arc<std::sync::OnceLock<Option<Arc<nemesis_security::pipeline::SecurityPlugin>>>>,
    /// 默认跟随 wrapper 快照（PB-8 guardian judge 消费）。workflow 引擎走
    /// `build` 内同名局部绑定，不经本字段。批 0 编译裁剪：唯一读者在
    /// security 门后（runtime guardian lane 克隆），字段随读者同门，
    /// workflow-only 构建下字段缺席（构造点同门对齐）。
    #[cfg(feature = "security")]
    pub llm_provider: Arc<dyn nemesis_providers::router::LLMProvider>,
}

impl GatewayCtx {
    /// Steps 1–9b：home/config/logger/relay 早退/state file 占位/LLM 解析
    /// （PB-0）+ workflow 引擎/bus/出站泵/cron/board/estop/槽位/forge/skills/
    /// memory/DataStore（PB-1）。原文自 run() 前段逐字迁入，仅两处机
    /// 械改写：relay 早退改 `?` + `Ok(None)`（结果等价）；末尾以字段简写构
    /// 造本结构体。
    pub(crate) async fn assemble(
        local: bool,
        relay: bool,
        quic_relay: bool,
        extra_args: &[String],
    ) -> Result<Option<GatewayCtx>> {
        // Step 1: Resolve home directory
        let home = common::resolve_home(local);

        // Step 2: Check configuration file exists
        let config_path = common::config_path(&home);
        if !config_path.exists() {
            // 双击直启 goal：config 缺失不再硬退——auto-init
            // （Seed 种子语义：一切 only-if-absent，用户已有的 workspace/人格/
            // 子系统配置绝不被 clobber）后继续启动。显式 `nemesisbot gateway`
            // 同样走此路径：onboard CLI 保留（老用户 re-onboard 覆盖语义），
            // 但不再是新用户的强制前置步骤。
            println!(
                "[Gateway] Configuration file not found at {} — auto-initializing (seed mode)...",
                config_path.display()
            );
            if let Err(e) = crate::commands::onboard::onboard_default(
                &home,
                local,
                crate::commands::onboard::OnboardMode::Seed,
            ) {
                eprintln!("Error: auto-init failed: {}", e);
                eprintln!("  Run 'nemesisbot onboard default' to initialize manually.");
                std::process::exit(1);
            }
        }

        // Step 3: Check home directory exists
        if !home.exists() {
            eprintln!(
                "Error: Configuration directory not found: {}",
                home.display()
            );
            eprintln!("  Run 'nemesisbot onboard default' to create configuration.");
            std::process::exit(1);
        }

        // Step 3-2（SAN-01）：旧「只替换 `:`」文件名映射的嵌套 session 目录
        // 平化（B 端复合键 `{node}/{chat}` 旧写 `<logs>/{node}/{chat}.jsonl`，
        // 白名单消毒后写平面 `{node}_{chat}.jsonl`）。幂等 + best-effort；
        // 必须先于任何会话读写执行（放 Step 3 后、agent/web 装配前）。
        nemesis_agent::chat_log::migrate_nested_session_logs();

        // Step 4: Load configuration into the runtime cache (single source of
        // truth). `cfg` is a startup snapshot for one-time reads below; live
        // consumers (executor.sandbox, …) read `config_store.handle()` so toggles
        // flip without a gateway restart.
        let config_store = std::sync::Arc::new(
            nemesis_config::ConfigStore::load(&config_path)
                .map_err(|e| anyhow::anyhow!("Error loading config: {}", e))?,
        );
        // Install the process-wide singleton so WSAPI handlers (sandbox/config/
        // channels…) reach the same live config without AppState wiring. A
        // dashboard write through the store is visible to every consumer —
        // including the executor's sandbox probe — on the next read, no restart.
        nemesis_config::set_global(config_store.clone());
        let cfg = config_store.handle().read().clone();

        // Step 4b: Ensure the Sandboxie engine is ready (Route A) — driver and
        // service are judged SEPARATELY, so this never triggers the per-run
        // driver-install UAC. Steady-state (both resident) is a reuse no-op; only
        // the lightweight "start service if stopped" path may run.
        #[cfg(feature = "sandbox")]
        {
            let sandbox_enabled = cfg.executor.as_ref().is_some_and(|ec| ec.sandbox);
            crate::commands::sandbox::ensure_sandbox_ready(&home, sandbox_enabled);
        }

        // Step 5: Initialize logger from config
        // args_os+lossy：非 UTF-8 参数 panic 面（common::collect_args_lossy 同源）。
        let mut args: Vec<String> = common::collect_args_lossy().into_iter().skip(2).collect();
        args.extend(extra_args.iter().cloned());
        let _log_flags = common::init_logger_from_config(&config_path, &args);

        // Step 3a（自 Step 3 原位后移，BUG-20261215-012 横扫同族）：Ensure exe
        // directory is in PATH so LLM shell tools can find nemesisbot。PATH 对
        // LLM shell 工具的生效窗口是 agent loop 运行期（远晚于此），前移到
        // logger init 之前只会让成功臂 info! 蒸发。
        if common::ensure_exe_in_path() {
            info!("[Gateway] Added exe directory to PATH for LLM shell access");
        }

        // [capture] Initialize the diagnostic capture sink — failure-triggered
        // only (zero happy-path overhead). Reads `debug.capture.enabled`
        // (defaults to true when unset). Evidence lands in
        // `{session_home}/capture/{ts}_{signal}/`（typed 会话 v3 收敛；未定形
        // 会话回落 `{workspace}/logs/capture/{sanitize(session_key)}/`）only
        // when a failure signal fires (LLM retry exhausted / context overflow /
        // session overwrite / agent error funnel). Diagnostic only — does not
        // change any control flow or business logic.
        // 位置纪律：必须在 `init_logger_from_config` **之后**——gateway 在此
        // 之前无 subscriber，armed info!（及 session_error 记录器 init 故障
        // warn）会静默蒸发（BUG-20261215-012，同文件两处先例同纪律）。
        {
            let capture_enabled = cfg.debug.as_ref().is_none_or(|d| d.capture.enabled);
            nemesis_agent::capture_sink::CaptureSink::init(home.join("workspace"), capture_enabled);
            // 会话错误记录（v1 纯追加旁路）：episode 四元组（事件/sid/
            // 请求/应答）落 logs/session_errors/。session_error.recording
            // 缺省 true；记录器任何故障 fail-open（warn 放行），与
            // capture_sink 同纪律。
            let se_enabled = cfg
                .session_error
                .as_ref()
                .map(|s| s.recording)
                .unwrap_or(true);
            nemesis_agent::r#loop::session_error_recorder::init(home.join("workspace"), se_enabled);
            if capture_enabled {
                info!("[Gateway] Diagnostic capture armed (failure-triggered → logs/capture/)");
            }
        }

        // #2 安全分级：装配期档位态势（非法值 WARN / 生效形态 INFO /
        // charter 未登记 WARN——standard+）。一次性，不阻塞启动。
        // 位置纪律（BUG-20261215-012 横扫同族）：自 gateway.rs pre-assemble
        // 块迁入——subscriber 在上方 init_logger_from_config 才安装，原位
        // 三臂 tracing 事件全部蒸发（档位态势 INFO 是无条件行，装配日志
        // 里整行缺席即实锤）。
        super::log_security_level_posture(&home);

        // Step 5a-前置：人格归档存量回迁（BUG-20261126 配套，幂等）。
        // 位置纪律：必须在 `init_logger_from_config` **之后**（首版放
        // gateway.rs run() 预装配块，早于 subscriber 安装，回迁日志蒸发
        // ——e2e S5 抓出后挪此处）且早于一切会话 meta 扫描消费方
        // （owner index / start_all 在 assemble 之后的装配步）。
        {
            let ws = common::workspace_path(&home);
            match nemesis_web::handlers::persona::repair_project_sessions(&ws.to_string_lossy()) {
                Ok(n) if n > 0 => tracing::info!(
                    "[Gateway] persona archive repair: {} project session file(s) restored to workspace root",
                    n
                ),
                Ok(_) => {}
                Err(e) => tracing::warn!("[Gateway] persona archive repair failed: {}", e),
            }
        }

        // Step 5a：独立代理配置 env 段注入（代理设置三项改造批B）。
        // 位置纪律：必须在 `init_logger_from_config` **之后**（注入日志要被
        // subscriber 捕获——首版放在 gateway.rs run() 顶部，早于 logger 初始化，
        // tracing 事件蒸发成静默注入，e2e 抓出后挪此处）且先于一切 reqwest
        // client 构造（Step 7 起；hyper-util from_env 在 client 构建期快照
        // env）。`config.proxy.json` 缺失 = 静默跳过不落盘；损坏 = WARN 按
        // 未配置走。CLI 型 lane 的子进程（读小写）与本进程（读大写）双对覆盖。
        match nemesis_config::proxy_file::load(&common::workspace_path(&home).join("config")) {
            Ok(Some(c)) => {
                // BUG-20261114-064：scheme 不受 reqwest/hyper-util 支持的
                // 值（如历史 socks://——reqwest 只认 http/https/socks4/
                // socks4a/socks5/socks5h）在本进程会被 hyper-util
                // parse_env_uri 静默忽略（客户端静默直连零诊断）——注入前
                // WARN 照告。值仍照常注入（env_vars_to_apply 单一真相源
                // 不动）：CLI 子进程（curl 等）可能支持该 scheme，env 注入
                // 语义 = 原样转发。WARN 只报 key 不落 value（代理 URL 可带
                // userinfo 凭据，SEC-002 口径）。no_proxy 是豁免列表非代理
                // 值，不检查。
                for (key, value) in [
                    ("HTTP_PROXY", &c.env.http_proxy),
                    ("HTTPS_PROXY", &c.env.https_proxy),
                    ("ALL_PROXY", &c.env.all_proxy),
                ] {
                    let v = value.trim();
                    if !v.is_empty() && !nemesis_config::proxy_file::scheme_supported(v) {
                        tracing::warn!(
                            "[Gateway] 环境变量代理 {key} scheme 不受 reqwest 支持（BUG-20261114-064），本进程客户端将静默直连；值仍注入子进程环境。scheme 支持面：{}",
                            nemesis_config::proxy_file::PROXY_PREFIXES.join(" ")
                        );
                    }
                }
                for (key, value) in nemesis_config::proxy_file::env_vars_to_apply(&c.env) {
                    // SEC-002（BUG-20261115-005）：代理 URL 可携带 userinfo
                    // 凭据（http://user:pass@host:port），日志只落 key + 脱敏
                    // 占位——与 EnvProxyConfig Debug 脱敏同口径
                    //（BUG-20261114-063）；no_proxy 是豁免主机列表非凭据
                    //（063 Debug 原样输出同判），值照落。
                    if key.eq_ignore_ascii_case("no_proxy") {
                        tracing::info!("[Gateway] 环境变量代理已注入：{key}={value}");
                    } else {
                        tracing::info!("[Gateway] 环境变量代理已注入：{key}=<redacted>");
                    }
                    // set_var 在 Rust 2024 为 unsafe（并发读写下 UB 面）；
                    // 此处是启动装配窗口（先例 common.rs PATH 注入），注入
                    // 先于一切并发 client 构建。
                    unsafe { std::env::set_var(key, value) };
                }
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("[Gateway] {e}；环境变量代理按未配置处理"),
        }

        // Step 5b（goal：反向桥与多设备汇聚，一期）：`--relay` 纯中继
        // 模式早退——只起 web server（状态页 `/relay` + `/bridge` 接入 +
        // `/d/<node_id>/` 转发），不起本地 agent/board/集群/discovery，状态页
        // 即全部 UI。bridge.server.token 空 → 拒绝启动（fail-closed）。
        if relay {
            run_relay(&home, &cfg).await?;
            return Ok(None);
        }

        // Step 5b-2（QUIC 中继统一入口，与 `quic relay` 分类
        // 管理入口并存）：`--quic-relay` 早退——只跑自建 iroh 中继（与
        // `quic relay` 同源同一 `run_relay_server`），不装配 agent/board/
        // 集群/discovery。读 config.quic.json relay 段（解耦后
        // 真相源）；token 空 = 拒绝启动（fail-closed，与 `--relay` 同款纪律）。
        if quic_relay {
            run_quic_relay(&home).await?;
            return Ok(None);
        }

        // Step 6: Write gateway state file (PID only; web_port updated after bind)
        let pid = std::process::id();
        {
            let state_dir =
                nemesis_path::resolve_state_dir_in_workspace(&common::workspace_path(&home));
            if let Err(e) = std::fs::create_dir_all(&state_dir) {
                warn!("[Gateway] Failed to create state dir: {}", e);
            }
            let state_path = state_dir.join("gateway.json");
            let state_json = serde_json::json!({
                "pid": pid,
                "web_host": "",
                "web_port": 0,
            });
            // BUG-20261119-180：gateway.json 是 estop/estop_follower/dashboard/
            // selfupdate/cron/run 六消费方的跨进程发现链真相源，裸写撕裂 =
            // gateway 在跑被当不在（急停投递持久失效到下次重启）。改走原子写。
            if let Err(e) = nemesis_utils::write_file_atomic(
                &state_path.to_string_lossy(),
                state_json.to_string().as_bytes(),
                0o644,
            ) {
                warn!("[Gateway] Failed to write gateway state: {}", e);
            } else {
                info!(
                    "[Gateway] Gateway state written: {} (PID: {})",
                    state_path.display(),
                    pid
                );
            }
        }

        // Step 7: Resolve the default LLM model and create provider
        // 双击直启 goal：resolve/create 失败不再硬退——warn + 降级
        //（NullProvider，对话诚实报「未配置模型」），Dashboard 配好并设默认后
        // set_default 热切恢复。一次性 CLI 入口保持严格失败（见 agent_factory 注）。
        let llm_ref = nemesis_config::get_effective_llm(Some(&cfg));
        let resolution = match nemesis_config::resolve_model_config(&cfg, &llm_ref) {
            Ok(r) => r,
            Err(e) => {
                warn!(
                    "[Gateway] Failed to resolve model '{}': {} — 无 LLM 降级启动（NullProvider）",
                    llm_ref, e
                );
                nemesis_config::ProviderResolution {
                    model_name: llm_ref.clone(),
                    ..Default::default()
                }
            }
        };

        // Build the LLM provider once. The same Arc<dyn LLMProvider> is reused by
        // the workflow engine (milestone 1a-, so workflow `llm` nodes route to
        // the same model) and the security guardian judge. The main agent loop
        // builds its own provider, so this is only needed when workflow or security
        // is enabled.
        #[cfg(any(feature = "workflow", feature = "security"))]
        let factory_cfg = nemesis_providers::factory::FactoryConfig {
            proxy: resolution.proxy.clone(),
            stream_mode: resolution.stream_mode.clone(),
            cache_breakpoints: resolution.cache_breakpoints,
            extra_body: resolution.extra_body.clone(),
            llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
            api_key: resolution.api_key.clone(),
            api_base: resolution.api_base.clone(),
            workspace: home.join("workspace").to_string_lossy().to_string(),
            connect_mode: resolution.connect_mode.clone(),
            protocol: resolution.protocol.clone(),
            timeout_secs: resolution.timeout_secs,
            account_id: String::new(),
            headers: std::collections::HashMap::new(),
        };
        #[cfg(any(feature = "workflow", feature = "security"))]
        let (raw_llm_provider, provider_assembly_warn): (
            Arc<dyn nemesis_providers::router::LLMProvider>,
            Option<String>,
        ) = nemesis_providers::factory::create_provider_or_null(&factory_cfg);
        // 默认跟随 wrapper（方案A）：workflow 引擎与 guardian judge
        // 持有的这份快照不再烘焙——热切默认模型后经槽委派自动跟随，引擎无
        // set_provider 也能换模型（捕获名判定语义见 default_slot 模块 doc）。
        #[cfg(any(feature = "workflow", feature = "security"))]
        let llm_provider: Arc<dyn nemesis_providers::router::LLMProvider> =
            nemesis_providers::default_slot::default_following(
                raw_llm_provider,
                &resolution.model_name,
                &factory_cfg.llm_ref,
            );
        #[cfg(any(feature = "workflow", feature = "security"))]
        if let Some(ref e) = provider_assembly_warn {
            warn!(
                "[Gateway] Provider create failed: {} — workflow/security lane 走 NullProvider 降级",
                e
            );
        } else {
            info!("[Gateway] Provider config validated for {}", llm_ref);
        }

        let model_name = resolution.model_name.clone();

        // --- Workflow Engine (milestone 1a-) ---
        // Build an integrated engine that wires RealLLMNodeExecutor (so llm nodes
        // invoke the same provider as the agent) and RealToolNodeExecutor (so tool
        // nodes can dispatch to any later-registered tools). All workflow files
        // live under {home}/workspace/workflow/ with four subdirs:
        //   definitions/ - YAML workflow definitions (loaded at startup)
        //   templates/ - starter templates for the CLI workflow command
        //   checkpoints/ - resume snapshots for in-flight recovery
        //   executions/ - JSONL execution logs
        // Migrate any pre-refactor data from {home}/workflow/ first.
        #[cfg(feature = "workflow")]
        let workflow_engine: std::sync::Arc<nemesis_workflow::engine::WorkflowEngine>;
        #[cfg(feature = "workflow")]
        let chat_secret_store: std::sync::Arc<
            nemesis_workflow::chat_secrets::ChatSecretStore,
        >;
        // Tool registry shared with the workflow engine. Declared in the outer
        // scope (not inside the workflow-init block below) so we can populate it
        // *after* the agent loop is built — the agent's tools must be bridged in
        // via `AgentToolAdapter` (the two `Tool` traits are incompatible, so the
        // workflow registry cannot share the agent's map directly).
        #[cfg(feature = "workflow")]
        let workflow_tool_registry: std::sync::Arc<nemesis_tools::registry::ToolRegistry>;
        #[cfg(feature = "workflow")]
        {
            let workflow_root = home.join("workspace").join("workflow");
            let workflow_executions_dir = workflow_root.join("executions");
            let workflow_checkpoints_dir = workflow_root.join("checkpoints");
            let workflow_defs_dir = workflow_root.join("definitions");
            for d in [
                &workflow_executions_dir,
                &workflow_checkpoints_dir,
                &workflow_defs_dir,
            ] {
                if let Err(e) = std::fs::create_dir_all(d) {
                    warn!(
                        "[Gateway] Failed to create workflow subdir {}: {}",
                        d.display(),
                        e
                    );
                }
            }
            migrate_legacy_workflow_dir(&home, &workflow_executions_dir, &workflow_checkpoints_dir);

            // 横扫五轮（2026-11-06）：workflow 执行记录与 checkpoint 按龄清扫。
            // executions/*.jsonl（一执行一文件）与 checkpoints/{exec}/（terminal
            // 旗标快照 + 每层 hook 快照）此前只写不删——persistence 的
            // cleanup/delete 与 checkpoint store 的 delete API 均零生产调用。
            // 只清终态执行（Completed/Failed/Cancelled 且 ended_at/saved_at 超
            // 龄）；Pending/Running/Waiting 永不删——human_review 可挂起任意
            // 久，纯 mtime 闸会误删合法挂起执行。TTL 7 天对齐 session_logs /
            // rpc_cache 口径；每日一拍（首拍 = 启动即扫）。
            const WORKFLOW_SWEEP_TTL: std::time::Duration =
                std::time::Duration::from_secs(7 * 24 * 3600);
            let sweep_exec_dir = workflow_executions_dir.clone();
            let sweep_cp_root = workflow_root.clone();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(86_400));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                    // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                    if !terminal_loop_tick(terminal_cancel_token(), ticker.tick()).await {
                        break;
                    }
                    // BUG-20261207-003：两 sweep 内部走 fsutil 韧性删除
                    // （thread::sleep 退避），spawn_blocking offload 不堵 worker。
                    let exec_dir = sweep_exec_dir.clone();
                    let cp_root = sweep_cp_root.clone();
                    let swept = tokio::task::spawn_blocking(move || {
                        let exec_removed =
                            nemesis_workflow::persistence::sweep_stale_execution_files(
                                &exec_dir,
                                WORKFLOW_SWEEP_TTL,
                            );
                        let cp_removed =
                            nemesis_workflow::checkpoint::file_store::sweep_stale_checkpoint_dirs(
                                &cp_root,
                                WORKFLOW_SWEEP_TTL,
                            );
                        (exec_removed, cp_removed)
                    })
                    .await;
                    let (exec_removed, cp_removed) = match swept {
                        Ok(v) => v,
                        Err(e) => {
                            warn!("[Gateway] Workflow sweep join failed: {}", e);
                            (0, 0)
                        }
                    };
                    if exec_removed + cp_removed > 0 {
                        info!(
                            "[Gateway] Workflow sweep removed {} stale execution files and {} \
                             stale checkpoint dirs (TTL 7d, terminal executions only)",
                            exec_removed, cp_removed
                        );
                    }
                }
            });

            workflow_tool_registry = Arc::new(nemesis_tools::registry::ToolRegistry::new());
            let engine = nemesis_workflow::engine::WorkflowEngine::new_integrated_with_dirs(
                llm_provider.clone(),
                workflow_tool_registry.clone(),
                Some(workflow_executions_dir.clone()),
                Some(workflow_checkpoints_dir.clone()),
            );

            // Load all workflow definitions from {home}/workspace/workflow/definitions/.
            engine.set_workflow_defs_dir(workflow_defs_dir.clone());

            // 墙钟保险丝（A 批批 4）：`workflow.wall_clock_budget_secs`
            // （缺省 3600，0=关）——超时执行由引擎看门狗 fire cancel token，
            // 调度器按取消路径收口落 Failed + 原因注记（诚实可见，非静默杀）。
            engine.set_wall_clock_budget_secs(
                cfg.workflow
                    .clone()
                    .unwrap_or_default()
                    .wall_clock_budget_secs,
            );

            // 统一执行世界：workflow script 节点（无 registry 的装配路径）、
            // per-node `sandbox: false` 的受守卫直跑、引擎控制面写盘（persist/
            // delete 根外拒绝）都经同一个 ExecutionWorld。executor 分离开（默认）
            // → 无 world（行为不变）；开 → 与 agent 工具层同一条开关链
            // （executor.enabled / executor.sandbox，live probe）。
            // 注意：gateway 的 script 节点主路径仍走注册表车道（AgentToolAdapter
            // 桥接的 agent 工具 —— 已是 RemoteExecutorTool 包装，Layer 1/2 生效）；
            // world 提供的是 CLI 侧同能力 + 引擎 IO 守卫 + spawn 车道。
            #[cfg(feature = "sandbox")]
            {
                let workspace_dir = home.join("workspace");
                let spawn_roots = vec![workspace_dir.clone()];
                // 知识库句柄（天工系统 v1；2026-11-26 UAT 横扫围栏透传 +
                // 2026-11-27 第三轮横扫子进程重定向接线）：world 通道子进程
                // 围栏双根 + 重定向 env 都由装配函数从句柄单源派生（开关
                // 两侧围栏同根语义 + 子进程四文件工具重定向真实发生）。
                // handle 现构造读一次配置（mtime 缓存；gateway 启动期一次）。
                let kh = std::sync::Arc::new(nemesis_agent::knowledge::KnowledgeHandle::new(
                    nemesis_path::resolve_workspace_knowledge_config_path_in_workspace(
                        &workspace_dir,
                    ),
                ));
                match crate::exec_world::build_workflow_world(
                    &home,
                    &workspace_dir,
                    vec![
                        workflow_defs_dir.clone(),
                        workflow_checkpoints_dir.clone(),
                        workflow_executions_dir.clone(),
                    ],
                    spawn_roots,
                    Vec::new(),
                    config_store.handle(),
                    Some(&kh),
                ) {
                    Ok(Some(world)) => {
                        engine.set_execution_world(world);
                    }
                    Ok(None) => {
                        info!(
                            "[Gateway] executor separation off — workflow engine runs without an \
                             execution world (script nodes via tool registry, engine IO unguarded; \
                             pre-U10 behaviour)"
                        );
                    }
                    Err(e) => {
                        warn!(
                            "[Gateway] execution world build failed (engine continues without it): {}",
                            e
                        );
                    }
                }
            }

            match engine.load_workflows_from_dir(&workflow_defs_dir) {
                Ok(n) => {
                    info!(
                        "[Gateway] Workflow engine loaded {} definition(s) from {}",
                        n,
                        workflow_defs_dir.display()
                    );
                }
                Err(e) => {
                    warn!(
                        "[Gateway] Workflow engine load failed: {} (dir={})",
                        e,
                        workflow_defs_dir.display()
                    );
                }
            }

            // Spawn cron-triggered workflows (milestone 1a-).
            let _workflow_cron_handles = engine.spawn_cron_triggers();
            let cron_wf_count = _workflow_cron_handles.len();
            if cron_wf_count > 0 {
                info!(
                    "[Gateway] Workflow cron triggers registered: {}",
                    cron_wf_count
                );
            }

            // Restore any in-flight executions paused at human_review nodes or
            // interrupted by a previous crash (milestone 1b step 7). The checkpoint
            // store lives under {home}/workspace/workflow/checkpoints/.
            match engine.restore_incomplete_executions().await {
                Ok(n) if n > 0 => {
                    info!(
                        "[Gateway] Workflow engine restored {} in-flight execution(s) from checkpoints",
                        n
                    );
                }
                Ok(_) => {}
                Err(e) => {
                    warn!(
                        "[Gateway] Workflow checkpoint restore failed: {} (continuing with fresh state)",
                        e
                    );
                }
            }
            workflow_engine = engine;

            // Per-workflow chat password store for the standalone workflow-chat page.
            // Loaded from {home}/workspace/workflow/chat_secrets.json — created on
            // first set_password call. Lives outside the workflow engine because
            // secrets shouldn't ride along with workflow YAML (which is shareable).
            let chat_secrets_path = workflow_root.join("chat_secrets.json");
            chat_secret_store = Arc::new(nemesis_workflow::chat_secrets::ChatSecretStore::open(
                chat_secrets_path,
            ));
        }

        // Step 8: Create MessageBus
        let bus = Arc::new(nemesis_bus::MessageBus::new());
        info!("[Gateway] Message bus created");

        // Step 9: Create AgentLoop with mpsc channels (bridge to broadcast bus)
        // The AgentLoop uses mpsc channels, while the bus uses broadcast.
        // We bridge: bus inbound (broadcast) → mpsc inbound → AgentLoop
        //            AgentLoop → mpsc outbound → bus outbound (broadcast)
        //
        // Capacity is 1024 (up from 256) to reduce message loss under load.
        // The inbound bridge is created inside AgentLoopServiceAdapter::start().
        let (agent_outbound_tx, mut agent_outbound_rx) =
            tokio::sync::mpsc::channel::<nemesis_types::channel::OutboundMessage>(1024);

        // （扩展计划）：出站 DLP 闸槽本体。init_agent（Step 9b 之后）
        // 回填装配好的 security_plugin（含 None=安全关闭）；桥闭包 clone 引用。
        #[cfg(feature = "security")]
        let outbound_dlp_slot = std::sync::Arc::new(std::sync::OnceLock::<
            Option<Arc<nemesis_security::pipeline::SecurityPlugin>>,
        >::new());

        // Bridge: agent outbound mpsc → bus outbound broadcast
        let bus_out = bus.clone();
        // （扩展计划）：出站 DLP 脱敏闸（槽由 init_agent 回填；
        // feature 裁剪 = 直通）。agent 产出的唯一漏斗——publish 前脱敏 +
        // 审计链留痕（operation=dlp_outbound_redact，reason=DLP 命中摘要，
        // 不落原始内容）。判定逻辑抽为 apply_outbound_dlp（可单测）。
        #[cfg(feature = "security")]
        let dlp_gate_slot = outbound_dlp_slot.clone();
        let bridge_outbound_handle = tokio::spawn(async move {
            while let Some(msg) = agent_outbound_rx.recv().await {
                #[cfg_attr(not(feature = "security"), allow(unused_mut))]
                let mut msg = msg;
                #[cfg(feature = "security")]
                apply_outbound_dlp(&dlp_gate_slot, &mut msg);
                bus_out.publish_outbound(msg);
            }
        });

        // The AgentLoop is now created by the factory function (agent_factory.rs).
        // provider, system prompt, AgentConfig, AgentLoop::new_bus, session store,
        // state manager, SharedToolConfig, tool registration, MCP, cluster_rpc,
        // continuation manager — all handled inside build_agent_loop().
        // agent_outbound_tx will be stored in SharedResources later.

        // agent_outbound_tx is moved into SharedResources below.
        // For now, keep it as a local variable.
        // State manager injection into agent_loop is now handled by the factory function.

        // Register all tools (mirrors Go's bot_service.go initComponents):
        //   default tools + web + cluster + spawn + memory + skills + hardware + exec + cron
        let cron_store_path = common::cron_store_path(&home);
        let cron_service = std::sync::Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(&cron_store_path.to_string_lossy()),
        ));

        // Swarm：本节点对外 web 基址槽（bind 后 set；起可由
        // 自愈任务随集群注册表知识更新——多重网卡选对 NIC、DHCP 换 IP 自动
        // 跟随。dispatch 签发资产 bundle 时经 store 的 AssetSignContext 读取；
        // 未 set = 基址未解析，签发诚实跳过）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        let board_asset_url_slot: nemesis_board::AdvertisedUrl =
            nemesis_board::AdvertisedUrl::default();

        // Managed-agent board store — open (or create) {workspace}/board/board.db.
        // Injected into the web server below; failure logs a warning and leaves the
        // board unavailable (board.* WSAPI commands return "board service not
        // available") instead of blocking gateway startup.
        #[cfg(feature = "board")]
        let board_store = {
            let board_db = home.join("workspace").join("board").join("board.db");
            match nemesis_board::BoardStore::open(&board_db, "NB") {
                Ok(store) => {
                    // Swarm: 默认频道（#dev/#qa/#general/#team）幂等种子——首启建，
                    // 已有则 no-op。
                    if let Err(e) = store.ensure_default_channels() {
                        warn!("[Gateway] Board default channels seed failed: {}", e);
                    }
                    info!("[Gateway] Board store opened at {}", board_db.display());
                    Some(std::sync::Arc::new(store))
                }
                Err(e) => {
                    warn!(
                        "[Gateway] Board store open failed: {} (board.* disabled)",
                        e
                    );
                    None
                }
            }
        };

        // Swarm: board 维护循环 —— 启动即清扫一次频道消息 + 备份一次
        // board.db，之后每 24h 重复。频道消息按 `board.discussion.retention_days`
        // 清扫（0=永久）；备份经 VACUUM INTO 快照到 workspace/backups/
        // （`board.backup.keep`=0 关闭备份）。
        #[cfg(feature = "board")]
        {
            let maint_cfg = cfg.board.clone().unwrap_or_default();
            let store_for_maint = board_store.clone();
            let workspace_dir = home.join("workspace");
            let db_path_for_maint = workspace_dir.join("board").join("board.db");
            let backups_dir = nemesis_path::resolve_board_backups_dir_in_workspace(&workspace_dir);
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(86_400));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                    // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                    if !terminal_loop_tick(terminal_cancel_token(), ticker.tick()).await {
                        break;
                    }
                    let Some(store) = store_for_maint.as_ref() else {
                        continue;
                    };
                    let retention = maint_cfg.discussion.retention_days;
                    // BUG-20261207-001：清扫+备份段 spawn_blocking offload——
                    // backup_database 内含 remove_file_retry/resilient 睡眠
                    // 退避（备份目标先删 + keep 裁剪），tokio 任务直跑堵
                    // worker；Join 失败按本轮跳过（下拍重来）。
                    let store2 = std::sync::Arc::clone(store);
                    let db_for_backup = db_path_for_maint.clone();
                    let backups_for_prune = backups_dir.clone();
                    let keep = maint_cfg.backup.keep as usize;
                    let (sweep_res, backup_res) = match tokio::task::spawn_blocking(move || {
                        let sweep = store2.sweep_channel_messages(retention);
                        let backup = nemesis_board::backup::backup_database(
                            &db_for_backup,
                            &backups_for_prune,
                            keep,
                        );
                        (sweep, backup)
                    })
                    .await
                    {
                        Ok(pair) => pair,
                        Err(e) => {
                            warn!(
                                "[Gateway] Board maintenance task join failed (skip this tick): {e}"
                            );
                            continue;
                        }
                    };
                    match sweep_res {
                        Ok(0) => {}
                        Ok(n) => info!(
                            "[Gateway] Board channel sweep removed {} messages (retention={}d)",
                            n, retention
                        ),
                        Err(e) => warn!("[Gateway] Board channel sweep failed: {}", e),
                    }
                    match backup_res {
                        Ok(Some(p)) => info!("[Gateway] Board backup written: {}", p.display()),
                        Ok(None) => {}
                        Err(e) => warn!("[Gateway] Board backup failed: {}", e),
                    }
                }
            });
            info!(
                "[Gateway] Board maintenance loop armed (retention={}d, backup keep={})",
                maint_cfg.discussion.retention_days, maint_cfg.backup.keep
            );
        }

        // Swarm: master 侧讨论额度台账（进程内存态，重启清零=诚实边界）。
        // 配置三闸来自 board.discussion（0=该闸关闭）；经 live 句柄每次判定
        // 现读——config.json 热改额度即时生效（与 tier/hidden_tools 同语义）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        let board_quota: std::sync::Arc<nemesis_board::quota::QuotaLedger> = {
            let config_handle = config_store.handle();
            std::sync::Arc::new(nemesis_board::quota::QuotaLedger::with_provider(
                move || {
                    let guard = config_handle.read();
                    let disc = guard.board.clone().unwrap_or_default().discussion;
                    nemesis_board::quota::QuotaConfig {
                        max_agent_turns_per_thread: disc.max_agent_turns_per_thread,
                        hourly_budget_per_node: disc.hourly_budget_per_node,
                        rate_limit_per_min: disc.rate_limit_per_min,
                    }
                },
            ))
        };

        // Swarm/Workflow 共用：当前主 AgentLoop 动态解析槽（写者唯一 =
        // AgentLoopServiceAdapter；读者见 struct 字段注释）。nb_bus 注册早于
        // agent_loop 构建；adapter.start() 时填 Some、stop() 时写 None。
        let board_moderator_loop: std::sync::Arc<
            parking_lot::RwLock<Option<std::sync::Arc<nemesis_agent::r#loop::AgentLoop>>>,
        > = std::sync::Arc::new(parking_lot::RwLock::new(None));

        // Opt 2: conversation→WS router, shared between the cron fire handler
        // (lookup, here) and process_messages (bind, in the web server). Built
        // early so the cron closure can capture a clone before set_on_job; the
        // original Arc is later moved into the web server via set_conv_router.
        let conv_router: nemesis_web::SharedConvRouter =
            std::sync::Arc::new(nemesis_web::ConvRouter::new());

        // / estop 保险丝：句柄在集群装配前创建——peer_chat_callback 里的
        // board 评审依赖集与下方 SharedResources 共享同一 Arc（跨 agent 重启存活）。
        // F-：创建点从集群装配段上移到 cron 装配前——autopilot
        // cron 闭包也捕获同一 Arc（急停中定时触发诚实跳过）。
        let estop = std::sync::Arc::new(nemesis_agent::estop::EstopState::new());
        info!("[Gateway] Global e-stop (kill switch) initialized (released)");

        // BUG-20261124-025：workflow 启动闸（estop 冻结面收口）。七个启动
        // 消费面（message/event 驱动循环、automations 泵、WSAPI×4、
        // workflow_chat、引擎内 cron）与 human_review 恢复面全部经引擎
        // create_execution / resume_execution_node 单点裁决；在途执行由
        // estop watcher 的 cancel_all_running 收口（workflow_secure_executor
        // 侧），两层互补。空槽缺省 = CLI/测试引擎零影响（CLI 短命进程
        // estop 不可达、墙钟预算独立生效的既有边界不变）。
        #[cfg(feature = "workflow")]
        {
            let estop_for_gate = estop.clone();
            workflow_engine.set_start_gate(std::sync::Arc::new(move || {
                if estop_for_gate.is_engaged() {
                    Some(
                        "⛔ 已急停 (E-STOP) — workflow 启动/恢复已冻结。发送 `nemesisbot estop --release` 恢复。"
                            .to_string(),
                    )
                } else {
                    None
                }
            }));
        }

        // 紫微系统会话管理器（总控）：feature + config 双闸开
        // → 装配 SessionManager 全局槽 + estop 卸载钩子 + estop 上升沿订阅
        // （触发即全会话卸载序列，逐行审计日志）。闸关 = 不装配（WSAPI/CLI
        // 诚实报「未启用/未装配」，payload 零落盘）。
        #[cfg(feature = "ziwei")]
        {
            let zcfg = cfg.ziwei.clone().unwrap_or_default();
            if zcfg.enabled {
                let manager = Arc::new(nemesis_ziwei::session::SessionManager::new(
                    &home.join("workspace"),
                    zcfg.payload_dir.clone(),
                    zcfg.max_sessions,
                ));
                // BUG-20261218-011：配置期快照保留接 config（0 = 按 runs 侧
                // 同款下限钳 1 天）——此前 setup 硬编码 7 天，
                // ziwei.snapshots_ttl_days 全链零消费（声明 30 天不生效）。
                nemesis_ziwei::setup::global()
                    .set_snapshot_ttl_secs(u64::from(zcfg.snapshots_ttl_days.max(1)) * 86_400);
                // .3：报警事件汇 → bus 出站（【紫微系统】前缀；web 通道推
                // Dashboard，其余在线通道同源可）。出站在 gateway 侧——
                // nemesis-ziwei 不依赖 bus（窄门面纪律）。
                let bus_for_zw = bus.clone();
                manager.set_event_sink(Arc::new(
                    move |ev: nemesis_ziwei::scheduler::ZiweiEvent| {
                        let nemesis_ziwei::scheduler::ZiweiEvent::Alert {
                            profile_name,
                            tool,
                            expr,
                            snapshot,
                            ..
                        } = &ev;
                        let line = format!(
                            "【紫微系统】⚠ 报警（{profile_name}/{tool}）：条件 {expr} 命中，快照 {snapshot}"
                        );
                        warn!("[Gateway][ziwei] {line}");
                        bus_for_zw.publish_outbound(nemesis_types::channel::OutboundMessage::new(
                            "web", "web:broadcast", &line,
                        ));
                    },
                ));
                // .4：capture 清扫（interval 首 tick 即时触发 = 启动扫一遍
                // + 每 10 分钟周期；TTL 取 config ziwei.runs_ttl_days）。
                let cap = manager.capture();
                let zw_ttl =
                    std::time::Duration::from_secs(u64::from(zcfg.runs_ttl_days.max(1)) * 86400);
                tokio::spawn(async move {
                    let mut tick = tokio::time::interval(std::time::Duration::from_secs(600));
                    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                        // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                        if !terminal_loop_tick(terminal_cancel_token(), tick.tick()).await {
                            break;
                        }
                        let report =
                            cap.sweep(zw_ttl, nemesis_ziwei::capture::MAX_BYTES_PER_PROFILE);
                        if report.expired_profiles > 0 || report.size_truncated > 0 {
                            info!("[Gateway][ziwei] capture sweep: {report:?}");
                        }
                    }
                });
                nemesis_ziwei::session::set_global(manager);
                nemesis_ziwei::session::register_estop_hook();
                // .2 refresh 钩子（依赖方向：nemesis-web 不依赖 nemesisbot
                // ——钩子闭包桥回本 crate；loop 槽由工厂每次重建时更新）。
                #[cfg(feature = "ziwei")]
                {
                    nemesis_web::handlers::ziwei::set_refresh_hook(Arc::new(|ws| {
                        crate::ziwei_tools::refresh_current(ws)
                    }));
                    // .2 失效/降级/找回事件钩子（ziwei 静态槽 → web 全局
                    // EventHub 广播；Dashboard 横幅数据源）。
                    nemesis_ziwei::verify::set_event_hook(Arc::new(|event: &str, data| {
                        nemesis_web::chat_event_log::publish_global_event(event, data.clone());
                    }));
                    // .6 LLM hook（同步签名 LlmFn）：专用线程 + current_thread
                    // runtime 桥到 default_slot provider 裸调用（board_review
                    // vision 同款；不经 agent loop）。gateway 运行时形态多样，
                    // 不赌 block_in_place。
                    nemesis_ziwei::package::set_llm_hook(Arc::new(|prompt: &str| {
                        let (tx, rx) = std::sync::mpsc::channel();
                        let prompt = prompt.to_string();
                        std::thread::Builder::new()
                            .name("ziwei-llm-hook".into())
                            .spawn(move || {
                                let res = tokio::runtime::Builder::new_current_thread()
                                    .enable_all()
                                    .build()
                                    .map_err(|e| format!("LLM hook runtime 建立失败：{e}"))
                                    .and_then(|rt| rt.block_on(ziwei_llm_suggest(prompt)));
                                let _ = tx.send(res);
                            })
                            .map_err(|e| format!("LLM hook 线程启动失败：{e}"))?;
                        rx.recv().map_err(|_| "LLM hook 线程提前退出".to_string())?
                    }));
                }
                let mut estop_rx = estop.subscribe();
                tokio::spawn(async move {
                    let mut prev = *estop_rx.borrow_and_update();
                    loop {
                        if estop_rx.changed().await.is_err() {
                            break;
                        }
                        let now = *estop_rx.borrow_and_update();
                        if now && !prev {
                            for line in nemesis_ziwei::estop_hook::run_estop_unload() {
                                warn!("[Gateway][ziwei] estop 卸载: {line}");
                            }
                        }
                        prev = now;
                    }
                });
                info!("[Gateway] Ziwei session manager assembled (config ziwei.enabled=true)");
            }
        }

        // board autopilot 的集群槽位。on_job 闭包在 cluster 创建之前
        // 装配（cron 服务先于 cluster 就绪），用 OnceLock 让闭包在 cluster 建
        // 好后取用；未启用集群时保持 None（target 为空的 autopilot 规则仍可
        // 纯本地建单）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        let autopilot_cluster_slot: Arc<
            std::sync::OnceLock<Arc<nemesis_cluster::cluster::Cluster>>,
        > = Arc::new(std::sync::OnceLock::new());

        // 记忆 dreaming 的 memory manager 槽位。on_job 闭包在 memory
        // manager 创建之前装配（同 autopilot_cluster_slot 的 OnceLock 模式），
        // manager 建成后 set；memory.enabled=false 时保持 None（触发时诚实
        // 跳过）。
        #[cfg(feature = "memory")]
        let dreaming_memory_slot: Arc<
            std::sync::OnceLock<Arc<nemesis_memory::manager::MemoryManager>>,
        > = Arc::new(std::sync::OnceLock::new());

        // Wire CronService — set_on_job handler + start.
        // Mirrors Go's bot_service.go:392-399, 571-579.
        {
            let bus_for_cron = bus.clone();
            let router_for_cron = conv_router.clone();
            // autopilot 分支捕获（board store + moderator 槽 + home）。
            #[cfg(feature = "board")]
            let store_for_ap = board_store.clone();
            // 全自动流转：auto_plan 的 moderator 槽（board_moderator_loop 在
            // 本闭包装配前创建、agent_loop 建成后 set——同 OnceLock 模式）。
            #[cfg(feature = "board")]
            let mod_slot_for_ap = board_moderator_loop.clone();
            #[cfg(feature = "board")]
            let home_for_ap = home.clone();
            // F-：急停中 autopilot 定时触发诚实跳过（与手动 autopilot.run
            // 同一面；释放后下个周期自然恢复）。
            #[cfg(feature = "board")]
            let estop_for_ap = estop.clone();
            // 记忆 dreaming 分支捕获（槽位 + home + 急停；同 board-ap 模式）。
            #[cfg(feature = "memory")]
            let slot_for_dream = dreaming_memory_slot.clone();
            #[cfg(feature = "memory")]
            let home_for_dream = home.clone();
            #[cfg(feature = "memory")]
            let estop_for_dream = estop.clone();
            // （加固）：触发期暂停句柄 + home（父会话存在性
            // 检查）。句柄必须在 set_on_job 前取出（本语句的外层互斥守卫到
            // 语句结束才释放）；handler 执行期可能与 web「立即运行」并发
            // （起 detached 形态：handler 在独立线程跑，
            // 快照段已释放外层锁——句柄绕开外层互斥的原则不变）。
            let pause_handle_for_cron = cron_service.lock().unwrap().job_pause_handle();
            let home_for_cron = home.clone();
            cron_service
                .lock()
                .unwrap()
                .set_on_job(move |job: &nemesis_cron::service::CronJob| {
                    // board autopilot job（名 `board-ap:{id}`）→ 模板建单
                    // +（可选）派发，不走消息总线。必须放在 message 判空前——
                    // autopilot job 的 message 恒为空，否则落 "No message to
                    // deliver"。
                    // 分派与孤儿清理同口径——按
                    // `board-ap:{i64}` 全形态判定（autopilot_id_from_job_name），
                    // 不再按裸前缀劫持存量撞名用户作业（非整数形态的到点
                    // 落回普通消息投递）。
                    #[cfg(feature = "board")]
                    if nemesis_web::handlers::board::autopilot_id_from_job_name(&job.name)
                        .is_some()
                    {
                        // F-：急停中定时触发跳过（记入 job run 历史，诚实
                        // 可见；非 Err——到点跳过与 disabled 规则同语义）。
                        if estop_for_ap.is_engaged() {
                            return Ok(
                                "⛔ 急停（E-STOP）生效中，autopilot 跳过本次触发（释放后自动恢复）"
                                    .to_string(),
                            );
                        }
                        // auto_plan 上下文在触发时现构（moderator 槽引用 +
                        // home；hub 传 None——闭包装配早于 web server，SSE
                        // 诚实降级）。④-g 单臂统一：集群不再直配本闭包——
                        // 派发走 fire_board_autopilot 内部 owning_backend_
                        // for_remote，发链走 post_agent S3 装配闭包（从
                        // autopilot_cluster_slot 现场取值，late-fill 生效）。
                        let ap_ctx = nemesis_web::handlers::board::AutoPlanContext {
                            moderator_slot: mod_slot_for_ap.clone(),
                            home: home_for_ap.clone(),
                            hub: None,
                        };
                        return fire_board_autopilot(
                            &job.name,
                            store_for_ap.as_ref(),
                            Some(&ap_ctx),
                        );
                    }
                    // 记忆 dreaming sweep job（名 `memory-dreaming:sweep`）→
                    // 全量条目 6 信号打分 + LLM 决策 + 宿主产出，不走消息总线。
                    // 必须放在 message 判空前——dreaming job 的 message 恒为空
                    //（同 board-ap 的拦截次序）。
                    // dreaming 作业名是精确单值（保留命名
                    // 空间内只有 sweep 一个合法作业），按精确名分派——存量
                    // 撞名（memory-dreaming:x）不再被劫持进 sweep。
                    #[cfg(feature = "memory")]
                    if job.name == super::dreaming_job::DREAMING_JOB_NAME {
                        // 急停中定时触发诚实跳过（与 autopilot 同语义；释放后
                        // 下个周期自然恢复）。
                        if estop_for_dream.is_engaged() {
                            return Ok(
                                "⛔ 急停（E-STOP）生效中，记忆 dreaming 跳过本次触发（释放后自动恢复）"
                                    .to_string(),
                            );
                        }
                        let Some(mgr) = slot_for_dream.get() else {
                            return Ok("记忆 dreaming 跳过：memory manager 未就绪（memory.enabled=false？）"
                                .to_string());
                        };
                        return super::dreaming_job::fire_dreaming_sweep(
                            mgr.clone(),
                            home_for_dream.clone(),
                        );
                    }
                    if !job.payload.message.is_empty() {
                        let channel = job
                            .payload
                            .channel
                            .clone()
                            .unwrap_or_else(|| "web".to_string());
                        // target the named conversation so the exchange is
                        // persisted into its history (loop.rs adopts `agent:`-prefixed
                        // session_key verbatim). Opt 2: if a live WS tab is bound for
                        // this conversation, set chat_id = web:<ws_id> so the reply
                        // also live-pushes; otherwise chat_id falls back to `to`
                        // (delivery may fail-soft, but history is still saved).
                        let session_key = job.payload.session_key.clone().unwrap_or_default();
                        // （加固）：指向
                        // 会话的 job 触发期只读检查父会话是否仍在——已删除则自动
                        // pause（enabled=false，不删 job 可手动恢复）并放行 Err，
                        // 不发布 InboundMessage（否则消息会经 SessionStore:
                        // get_or_create 的空会话兜底静默重建会话——「僵尸复活」）。
                        // 存在性 = 磁盘三臂任一（平面 store json / 平面 chat
                        // jsonl / 锚 meta——树会话记录面在 typed 树内，平面
                        // 双臂 miss，唯锚 meta 恒平面位；见
                        // cron_parent_session_exists）。
                        if !session_key.is_empty()
                            && !cron_parent_session_exists(&home_for_cron, &session_key)
                        {
                            let paused = pause_handle_for_cron.pause_job(&job.id);
                            let msg = format!(
                                "[定时任务] 已自动暂停：\"{}\"——目标会话 {session_key} 已删除，\
                                 继续触发会静默重建空会话（{}）。重建会话后可在任务管理中重新启用；\
                                 不再需要请直接删除本任务。",
                                job.name,
                                if paused {
                                    "已置为停用"
                                } else {
                                    "任务不存在或已是停用态"
                                },
                            );
                            warn!("[Cron] {msg}");
                            // 系统通知（Dashboard 可见；对齐紫微报警的 bus 出站先例）。
                            // chat_id 必须 "web:broadcast"（web 通道只认
                            // web:<session-id>/web:broadcast 两种形态——此前裸
                            // "cron" 在 WebChannel::send 的格式闸被丢弃，通知
                            // 从未真正到达 Dashboard，真实场景 C 抓出）。
                            bus_for_cron.publish_outbound(
                                nemesis_types::channel::OutboundMessage::new(
                                    "web", "web:broadcast", &msg,
                                ),
                            );
                            // Err（非 Ok）：触发循环把 last_status=error + 原因落
                            // run history、账本 settle failed——「本次未投递」属实。
                            return Err(msg);
                        }
                        let chat_id = cron_fire_chat_id(
                            &channel,
                            &session_key,
                            router_for_cron.target(&session_key),
                            job.payload.to.as_deref(),
                        );
                        // 指令注入（Instruction(CronTick)，msg_class 单轨
                        // 2026-11-21）：cron tick 是开真轮的系统指令——busy
                        // 静默排队零回执、同 job 合闸（闸门政策臂读本消息
                        // class + cron_job_id 章）；构造器烤死 class +
                        // instruction_kind 章（旧 `cron:{id}` sender 形态
                        // 退役，job id 单点走 cron_job_id 章）。
                        let inbound =
                            nemesis_types::channel::InboundMessage::instruction(
                                nemesis_types::channel::InstructionKind::CronTick,
                                channel,
                                &chat_id,
                                &session_key,
                                job.payload.message.clone(),
                            )
                            .with_metadata("cron_job_id", &job.id)
                            .with_metadata("cron_job_name", &job.name)
                            // per-fire tool-round budget — the agent
                            // loop reads this and caps the continuation turn's
                            // tool iterations at this value (graceful stop via
                            // the grace-round path; job survives).
                            .with_metadata_opt(
                                "cron_max_rounds",
                                job.payload.max_rounds.map(|mr| mr.to_string()),
                            );
                        // BUG-20261214-021：注入消费接受度——总线拒绝 =
                        // 本次未投递，Err 进 run history（cron_inject_tick
                        // 单点，假成功掩盖丢拍根修）。
                        cron_inject_tick(&bus_for_cron, inbound)?;
                        Ok(format!("Cron job '{}' triggered", job.name))
                    } else {
                        Ok("No message to deliver".to_string())
                    }
                });
            info!(
                "[Gateway] Cron service handler wired (publishes to bus; Opt2 conv_router attached)"
            );
        }

        // Create Forge executor (always create instance for runtime toggle support).
        // + + + + all wired here.
        #[cfg(feature = "forge")]
        let forge_enabled = cfg.forge.as_ref().map(|f| f.enabled).unwrap_or(false);
        #[cfg(feature = "forge")]
        let forge_for_web: Option<std::sync::Arc<nemesis_forge::forge::Forge>>;
        #[cfg(feature = "forge")]
        let forge_executor_for_tools: Option<
            std::sync::Arc<nemesis_forge::forge_tools::ForgeToolExecutor>,
        >;
        #[cfg(feature = "forge")]
        {
            // Load forge config from file, fall back to defaults if missing.
            // 委托 nemesis-path 唯一拼接点（与 web forge handler / CLI 同源）。
            let forge_config_path = nemesis_path::resolve_forge_config_path_in_workspace(
                &common::workspace_path(&home),
            );
            let mut forge_config = if forge_config_path.exists() {
                nemesis_forge::config::load_forge_config(&forge_config_path)
            } else {
                nemesis_forge::config::ForgeConfig::default()
            };
            // F- truth-source fix: the master switch is config.json's `forge.enabled`
            // (-> `forge_enabled`, which gates the background tasks). Mirror it into
            // forge_config so `Forge::is_enabled()` (the per-tool-call recording
            // gate) reflects the real runtime state. config.forge.json is often
            // absent (default enabled=false) — without this, recording would be
            // silently blocked even when forge is on.
            forge_config.enabled = forge_enabled;
            let forge_workspace = home.join("workspace");
            let forge_dir = forge_workspace.join("forge");
            let mut forge = nemesis_forge::forge::Forge::new(forge_config.clone(), forge_workspace)
                // 总闸热读源（2026-11-20 C3 热生效语义）：is_enabled()（recording
                // 闸 + 后台循环看闸）mtime 检测现读 config.json 的 forge.enabled
                // ——改键即刻生效，无需重启。上面 forge_config.enabled mirror
                // 退化为热读失败时的快照兜底。
                .with_master_switch_path(common::config_path(&home));

            // Initialize Reflector (statistical analysis + report writing).
            forge.init_reflector(nemesis_forge::reflector::Reflector::with_reflections_dir(
                forge_dir.join("reflections"),
            ));
            info!("[Gateway] Forge reflector initialized");

            // ONE shared registry for the closed loop (pipeline + monitor +
            // learning engine). Previously each got its own empty Registry (default
            // relative index_path), so deploy/monitor/feedback operated on disjoint
            // stores. (F-) Dedicated path so it persists + reloads; separate from
            // Forge's manual-create registry.json to avoid a two-instance collision.
            // 文件名走 crate 常量（BUG 批次 2026-11-14）：蒸馏/闭环两侧的跨库
            // 互查防线按同一常量拼路径，字面量分叉会让防线指向空文件。
            let forge_shared_registry = std::sync::Arc::new(
                nemesis_forge::registry::Registry::new(nemesis_forge::types::RegistryConfig {
                    index_path: forge_dir
                        .join(nemesis_forge::LEARNING_REGISTRY_FILE)
                        .to_string_lossy()
                        .to_string(),
                }),
            );
            // F-: reload prior learned artifacts so they survive restart.
            // (BUG-20261114-026) 加载失败 loud——learning_registry.json 损坏
            // 静默吞掉 = 按空注册表继续，既有 artifacts 不可见，下次保存
            // 覆盖盘上残留零痕迹（与 AuthStore::new 同族纪律）。
            if let Err(e) = forge_shared_registry.load().await {
                tracing::warn!(
                    error = %e,
                    "[forge] learning_registry.json 加载失败，按空注册表继续（既有 artifacts 不可见，下次保存会覆盖残留）"
                );
            }

            // Initialize Pipeline (3-stage validation). Built as Arc + sharing the
            // closed-loop registry so it can be injected into the LearningEngine (F-).
            let forge_pipeline = std::sync::Arc::new(nemesis_forge::pipeline::Pipeline::new(
                forge_config.clone(),
                forge_shared_registry.clone(),
            ));
            forge.init_pipeline(forge_pipeline.clone());
            info!("[Gateway] Forge pipeline initialized");

            // Initialize trace collection (TraceStore; JSONL on disk is the
            // single truth source the learning engine's trace arm reads).
            {
                let trace_store =
                    nemesis_forge::trace_store::TraceStore::new(forge_dir.join("traces"));
                forge.init_trace(trace_store);
                info!("[Gateway] Forge trace collection initialized");
            }

            // Initialize learning engine (closed-loop). Shares the same
            // registry as pipeline + monitor (F-); init_learning injects the
            // pipeline + monitor into the engine so the loop runs (F-).
            let cycle_store = nemesis_forge::cycle_store::CycleStore::new(&forge_dir);
            let learning_engine = nemesis_forge::learning_engine::LearningEngine::with_forge_dir(
                forge_config.clone(),
                forge_dir.clone(),
                forge_shared_registry.clone(),
                cycle_store,
            );
            let cycle_store_for_init = nemesis_forge::cycle_store::CycleStore::new(&forge_dir);
            let forge_monitor =
                std::sync::Arc::new(nemesis_forge::monitor::DeploymentMonitor::new(
                    forge_config.clone(),
                    forge_shared_registry.clone(),
                ));
            forge.init_learning(learning_engine, forge_monitor, cycle_store_for_init);
            info!(
                "[Gateway] Forge learning engine initialized (Phase 6; pipeline+monitor injected)"
            );

            // Set bridge → init syncer.
            forge.set_bridge(std::sync::Arc::new(nemesis_forge::bridge::NoOpBridge::new(
                "local".to_string(),
            )));
            forge.init_syncer();
            info!("[Gateway] Forge syncer initialized");

            // Set LLM provider — now handled by the factory function (agent_factory.rs).

            let forge = std::sync::Arc::new(forge);

            // F-: reload Forge's manual-create registry so prior artifacts survive restart.
            // (BUG-20261114-026) 加载失败 loud（同族纪律，见上方 learning_registry 臂）。
            if let Err(e) = forge.registry().load().await {
                tracing::warn!(
                    error = %e,
                    "[forge] registry.json 加载失败，按空注册表继续（既有 artifacts 不可见，下次保存会覆盖残留）"
                );
            }
            // 复查：原 skill_creator 注入已随死接线删除——
            // `set_skill_creator` 有注入无读取（write-only）。生产技能创建
            // 走 run_cycle → execute_create_skill（pipeline 臂直写
            // forge/skills + registry）；agent 工具面 forge_create →
            // Forge::create_skill。pipeline+monitor 仍在 init_learning 注入。

            // LearningEngine dependency injection is now handled by the factory function.

            let executor = std::sync::Arc::new(nemesis_forge::forge_tools::ForgeToolExecutor::new(
                forge.clone(),
            ));
            info!("[Gateway] Forge executor created (8 tools will be registered)");

            // Forge injection into agent_loop is now handled by the factory function.

            // 恒启动后台循环（2026-11-20 C3 热生效语义）：循环内部每 cycle
            // 前看 is_enabled() 总闸（热读 config）——关 = 跳过 cycle，改
            // forge.enabled 即刻生效（无需重启）。interval=0 的循环仍不
            // spawn（0=关惯例不变）；forge_enabled=false 时循环空转待命
            // （每秒一次 flag/elapsed 检查，成本可忽略）。
            let forge_for_start = forge.clone();
            tokio::spawn(async move {
                forge_for_start.start().await;
            });
            info!(
                "[Gateway] Forge background loops started (master switch hot-read, enabled={forge_enabled})"
            );

            // Store for web server injection.
            forge_for_web = Some(forge);
            forge_executor_for_tools = Some(executor);
        }

        let mcp_enabled = cfg.mcp.as_ref().map(|m| m.enabled).unwrap_or(false);

        #[cfg(feature = "memory")]
        let mut memory_manager_for_web: Option<
            std::sync::Arc<nemesis_memory::manager::MemoryManager>,
        > = None;

        // BUG-20261230-011：skills.enabled 总闸接线（此前幻影键零消费点，
        // Dashboard「启用技能系统」是坏闸）。false = 技能族不装配，
        // 四个 skills 工具诚实缺席。
        let skills_enabled = nemesis_config::resolve_skills_enabled(&cfg);

        let skills_loader_arc: Option<std::sync::Arc<nemesis_skills::loader::SkillsLoader>> =
            if skills_enabled {
                let workspace_str = home.join("workspace").to_string_lossy().to_string();
                let global_skills_str = home
                    .join("workspace")
                    .join("skills")
                    .to_string_lossy()
                    .to_string();
                let loader = nemesis_skills::loader::SkillsLoader::new(
                    &workspace_str,
                    &global_skills_str,
                    "",
                );
                // #56 处置联动：config 预置禁用清单播种（security.response.disable_skill
                // 动作的持久真相源 agents.skills_disabled——重启后 loader 重建时恢复禁用态）。
                loader.seed_disabled(&cfg.agents.skills_disabled);
                info!(
                    "[Gateway] Skills loader created (workspace={}, global_skills={})",
                    workspace_str, global_skills_str
                );
                Some(std::sync::Arc::new(loader))
            } else {
                info!(
                    "[Gateway] Skills subsystem disabled (config.json: skills.enabled = false) — skills tools not registered"
                );
                None
            };

        let skills_registry_arc: Option<std::sync::Arc<nemesis_skills::registry::RegistryManager>> =
            if skills_enabled {
                // 委托 nemesis-path 唯一拼接点。
                let skills_config_path = nemesis_path::resolve_skills_config_path_in_workspace(
                    &common::workspace_path(&home),
                );
                if skills_config_path.exists() {
                    match nemesis_utils::fsutil::read_config_string(&skills_config_path) {
                        Ok(content) => {
                            match serde_json::from_str::<nemesis_skills::types::RegistryConfig>(
                                &content,
                            ) {
                                Ok(reg_config) => {
                                    // BUG-20261230-012：config.skills.json 顶层
                                    // enabled 总闸（此前只写不读——Dashboard 技能页
                                    // 拨杆写本键、运行时解析静默丢弃）。false =
                                    // registry 不装配（find_skills/install_skill 缺席）；
                                    // loader 不受此键（主 config skills.enabled 管）。
                                    if !reg_config.enabled {
                                        info!(
                                            "[Gateway] Skills registry disabled (config.skills.json: enabled = false) — find_skills/install_skill not registered"
                                        );
                                        None
                                    } else {
                                        let rm =
                                            nemesis_skills::registry::RegistryManager::from_config(
                                                reg_config,
                                            );
                                        info!(
                                            "[Gateway] Skills registry loaded from {}",
                                            skills_config_path.display()
                                        );
                                        Some(std::sync::Arc::new(rm))
                                    }
                                }
                                Err(e) => {
                                    warn!(
                                        "[Gateway] Failed to parse skills config: {} — skills search/install disabled",
                                        e
                                    );
                                    None
                                }
                            }
                        }
                        Err(e) => {
                            warn!(
                                "[Gateway] Failed to read skills config: {} — skills search/install disabled",
                                e
                            );
                            None
                        }
                    }
                } else {
                    info!(
                        "[Gateway] No skills config found at {} — skills search/install disabled",
                        skills_config_path.display()
                    );
                    None
                }
            } else {
                None
            };

        // Create MemoryManager (still needed for web server injection).
        // Memory tool executor creation is now handled by the factory function.
        #[cfg(feature = "memory")]
        {
            // 原生插件闸：plugin_onnx（ONNX 嵌入推理 DLL，强化记忆的本地嵌入
            // 后端）。停用/签名拦 = 诚实日志 + 不构建 manager（装配期一次性
            // 消费，开关改动重启 gateway 生效）。Allow.path 允许丢弃：
            // MemoryManager::detect_plugin_path 与闸共用 find_plugin_library
            // 单一查找，闸验对象与装载对象恒同文件（native_plugins 模块
            // 文档两档契约的第二档）。
            let onnx_gate = crate::plugins::native_plugins::gate_load(
                &nemesis_path::workspace_config_dir(&common::workspace_path(&home)),
                nemesis_config::plugins_native::NativePluginId::PluginOnnx,
            );
            let onnx_allowed = matches!(
                onnx_gate,
                crate::plugins::native_plugins::GateOutcome::Allow { .. }
            );
            match onnx_gate {
                crate::plugins::native_plugins::GateOutcome::Allow { .. } => {}
                crate::plugins::native_plugins::GateOutcome::DisabledBySwitch => info!(
                    "[Gateway] plugin_onnx 已停用（本地插件库开关）——强化记忆不装配（重启后生效）"
                ),
                crate::plugins::native_plugins::GateOutcome::BlockedBySignature(d) => {
                    warn!("[Gateway] plugin_onnx 未通过签名策略（{d}）——强化记忆不装配")
                }
                // 纯轨缺省态——混合轨闸结构性不产出；穷尽性守卫臂。
                crate::plugins::native_plugins::GateOutcome::DefaultOff => {}
            }
            let memory_enabled = cfg.memory.as_ref().map(|m| m.enabled).unwrap_or(false);
            if onnx_allowed && memory_enabled {
                let memory_data_dir = home.join("workspace").join("memory_vector");
                let config_dir = home.join("workspace").join("config");
                // R2590（异步上下文阻塞调用面）：with_config_dir 在首次启用
                // 且模型文件缺失时同步下载 embedding 模型（reqwest::blocking，
                // 单文件总超时 600s / 帽 2GB）——此前直接在 async 装配路径
                // 调用，tokio worker 线程被阻塞整个下载窗口且无进度提示。
                // 移入 spawn_blocking：下载在阻塞线程池跑，assemble 所在
                // worker 照常调度；JoinError = 初始化 panic，按原语义上抛
                // 终止装配。
                let mgr = tokio::task::spawn_blocking({
                    let memory_data_dir = memory_data_dir.clone();
                    let config_dir = config_dir.clone();
                    move || {
                        nemesis_memory::manager::MemoryManager::with_config_dir(
                            &memory_data_dir,
                            &config_dir,
                        )
                    }
                })
                .await
                .map_err(|e| anyhow::anyhow!("memory manager init panicked: {e}"))?;
                let mgr = std::sync::Arc::new(mgr);
                // #47 记忆投毒隔离：写入前双信号扫描（注入检测 + eval 规则），
                // 可疑记忆入库隔离留取证（W2 批三）。
                #[cfg(all(feature = "memory", feature = "security"))]
                crate::memory::memory_content_gate::install_content_gate(
                    &mgr,
                    &common::workspace_path(&home),
                );
                info!(
                    "[Gateway] Memory manager created (data_dir={})",
                    memory_data_dir.display()
                );
                // dreaming cron 闭包的槽位在这里补齐（闭包装配早于本处）。
                let _ = dreaming_memory_slot.set(mgr.clone());
                memory_manager_for_web = Some(mgr);
            } else {
                info!("[Gateway] Enhanced memory disabled (config.json: memory.enabled = false)");
            }
        }

        // Web search config: compute for reference, but tool registration is handled by factory.
        {
            let web = &cfg.tools.web;
            let any_enabled = web.brave.enabled || web.duckduckgo.enabled || web.perplexity.enabled;
            if any_enabled {
                info!(
                    "[Gateway] Web search enabled (brave={}, duckduckgo={}, perplexity={})",
                    web.brave.enabled, web.duckduckgo.enabled, web.perplexity.enabled
                );
            } else {
                info!(
                    "[Gateway] Web search disabled (no provider enabled in config.json: tools.web)"
                );
            }
        }

        // SharedToolConfig construction, tool registration, and MCP reload are now handled
        // by the factory function (agent_factory.rs build_agent_loop()).

        if !mcp_enabled {
            info!("[Gateway] MCP disabled in config.json (mcp.enabled = false), skipping");
        }
        info!(
            "[Gateway] Agent loop tools configured (default + memory + skills + hardware + exec + cron{})",
            if mcp_enabled { " + MCP" } else { "" }
        );

        // Step 9b: Create DataStore for usage statistics（二期：前移到集群回调
        // 装配点之前——peer_chat_callback 闭包要捕获它，把 worker 回传的 usage
        // 记入 master 用量账本）
        let data_store = {
            let data_dir = nemesis_path::workspace_data_dir(&home);
            let db_path = data_dir.join("nemesisbot_data.db");
            match nemesis_data::DataStore::open(&db_path) {
                Ok(store) => {
                    info!("[Gateway] DataStore opened at {}", db_path.display());
                    Some(Arc::new(store))
                }
                Err(e) => {
                    warn!("[Gateway] Failed to open DataStore: {e}, usage statistics disabled");
                    None
                }
            }
        };

        // 旧位置首读迁移（迁移面随 cluster feature 门控——
        // `ensure_quic_config` 在 nemesis-cluster，关裁剪形态无消费方
        // （quic CLI/relay/status 同闸缺席），不做迁移是诚实语义）：客户端
        // 消费面 Cluster::setup_roaming 读 config.quic.json client 段——
        // 迁移缺失会让老配置用户（cluster.json roaming 段三键）被静默回落
        // n0 公共中继（quic.json 缺席 → resolved_quic 全默认，
        // 自建中继 + SharedToken 配对全丢）。ensure_quic_config 幂等（quic.json
        // 已在 = no-op）；只拷贝不删除。
        #[cfg(feature = "cluster")]
        if nemesis_cluster::roaming::quic_config::ensure_quic_config(
            &common::cluster_config_path(&home),
            &common::quic_config_path(&home),
        ) {
            info!("[Gateway] config.quic.json created（旧位置 QUIC 键已迁移，原键保留不删）");
        }

        // plugin_roaming 装载（QUIC 插件化）：**文件在场即加载**（计划
        // 「插件在场开关 | 文件在场即加载」，对齐 vm-display）——功能
        // 闸不前置：relay.enabled / roaming.enabled 在各自消费点判（start
        // 处 token fail-closed 等），插件缺席/装载失败 = 服务端面诚实降级
        // （CLI 动态隐藏 + WSAPI not loaded）。init 配置 = config.quic.json
        // relay 段 **raw 直传**（loader 纪律：不走 typed 往返，插件侧宽容
        // 解析同源）。幂等：已装载直接 Loaded。名册开关闸在 loader 内
        // （config.plugin.native.json，与 vm/onnx/ui 同款义务）。
        {
            let quic_path = common::quic_config_path(&home);
            let init_json = crate::plugins::roaming_plugin_loader::relay_init_json(&quic_path);
            let native_config_dir =
                nemesis_path::workspace_config_dir(&common::workspace_path(&home));
            match crate::plugins::roaming_plugin_loader::load_roaming_plugin(
                &home.join("workspace"),
                &init_json,
                &native_config_dir,
            ) {
                crate::plugins::roaming_plugin_loader::RoamingLoadOutcome::Absent => {}
                crate::plugins::roaming_plugin_loader::RoamingLoadOutcome::Loaded => {
                    info!("[Gateway] plugin_roaming loaded（中继/名册运行面走插件）");
                }
                crate::plugins::roaming_plugin_loader::RoamingLoadOutcome::DisabledBySwitch => {
                    info!(
                        "[Gateway] plugin_roaming 已停用（本地插件库开关）——中继/名册不装配（重启后生效）"
                    );
                }
                crate::plugins::roaming_plugin_loader::RoamingLoadOutcome::Rejected(reason) => {
                    warn!("[Gateway] plugin_roaming 拒载（服务端面诚实降级）: {reason}");
                }
            }
        }

        // plugin_mail 装载（邮件基础设施）：**总闸前置**——`config.mail.json`
        // enabled 缺省 false，装了 DLL 也不自动起（显式开启形态；与 roaming
        // 的「文件在场即加载」刻意不同：邮件面带对外监听 + 认证语义，默认
        // 静默）。总闸开 → 名册开关闸（loader 内）→ 签名 → init（password_ref
        // 宿主解析注入）→ server_start（按 smtp/pop3 各自 enabled 起面）。
        // 缺席/拒载 = 服务端面诚实降级（warn 留痕，不炸装配）。
        if crate::plugins::mail_plugin_loader::mail_enabled(&home) {
            let native_config_dir =
                nemesis_path::workspace_config_dir(&common::workspace_path(&home));
            match crate::plugins::mail_plugin_loader::load_mail_plugin(&home, &native_config_dir) {
                crate::plugins::mail_plugin_loader::MailLoadOutcome::Absent => {
                    warn!("[Gateway] mail 总闸开启但 plugin_mail 缺席（服务端面诚实降级）");
                }
                crate::plugins::mail_plugin_loader::MailLoadOutcome::Loaded => {
                    match crate::plugins::mail_plugin_loader::mail_server_start().await {
                        Ok(v) => info!("[Gateway] plugin_mail server_start: {v}"),
                        Err(e) => warn!("[Gateway] plugin_mail server_start 失败（诚实降级）: {e}"),
                    }
                }
                crate::plugins::mail_plugin_loader::MailLoadOutcome::DisabledBySwitch => {
                    info!(
                        "[Gateway] plugin_mail 已停用（本地插件库开关）——邮件面不装配（重启后生效）"
                    );
                }
                crate::plugins::mail_plugin_loader::MailLoadOutcome::Rejected(reason) => {
                    warn!("[Gateway] plugin_mail 拒载（服务端面诚实降级）: {reason}");
                }
            }
        }

        // 纯轨装载循环（P0.7 基建通用化）：任意 `plugin_<name>` 库文件
        // （Windows `.dll` / Unix `libplugin_<name>.so`）+ 一行
        // 开关 = 插件——非混合名册 DLL 逐一过纯轨闸（三态开关 + 签名锚定
        // 缺省：键缺席只认编译期根 Valid，其余诚实缺省不装）。注册名 =
        // 开关键 = 文件身份词干（平台归一）；工具前缀 = 插件自报
        // `np_plugin_name`（装载核一致性闸）。运行期三件事（审计 sink / 独立事件通道 / estop 桥）、
        // 工具面注册、UI 服务面、plugins.native WSAPI 全部由通用
        // list_loaded()/list_ui_plugins() 消费点接管——纯轨无需专属臂。
        // **开关改动无热生效**（重启后生效）。
        {
            let native_config_dir =
                nemesis_path::workspace_config_dir(&common::workspace_path(&home));
            let pure_exe_dir = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                .unwrap_or_default();
            let outcomes = crate::native_plugin_loader::load_pure_track(
                &native_config_dir,
                &common::workspace_path(&home),
                "{}",
                &pure_exe_dir,
            );
            for (name, outcome) in &outcomes {
                match outcome {
                    crate::native_plugin_loader::NativeLoadOutcome::Loaded(reg) => {
                        info!("[Gateway] 纯轨插件 {name} loaded（通用契约插件，注册名 {reg}）");
                    }
                    crate::native_plugin_loader::NativeLoadOutcome::Rejected(reason) => {
                        warn!("[Gateway] 纯轨插件 {name} 拒载（诚实降级）: {reason}");
                    }
                    crate::native_plugin_loader::NativeLoadOutcome::DisabledBySwitch => {
                        info!("[Gateway] 纯轨插件 {name} 已停用（本地插件库开关）——重启后生效");
                    }
                    crate::native_plugin_loader::NativeLoadOutcome::DefaultOff => {
                        // 闸内已 info 留痕（纪律性缺省，非故障）——装配点不重复。
                    }
                    // 纯轨扫描恒带具体路径，Absent 不可达；匹配穷尽需要。
                    crate::native_plugin_loader::NativeLoadOutcome::Absent => {}
                }
            }
        }

        // 通用原生插件状态面（P0.7 Batch 3）：`plugins.native.status` 单命
        // 令数据源——装载器注册表快照 + `np_status`（FFI 自守 spawn_blocking
        // 纪律在 loader 内）。**恒注入，无 feature 闸**（通用面）；取代
        // P0.5 时代的插件专属状态探针（同款注入反转，参数化插件名——纯轨
        // 与混合轨插件同待遇，按名查询，调用期读注册表不预判装载态）。
        {
            let status_probe: nemesis_web::handlers::plugins_native::NativeStatusFn =
                std::sync::Arc::new(|plugin: String| {
                    std::boxed::Box::pin(async move {
                        let Some(entry) = crate::native_plugin_loader::loaded(&plugin) else {
                            return Err(format!(
                                "{plugin} 未装载（DLL 缺席 / 开关停用 / 装载失败——见 gateway 启动日志）"
                            ));
                        };
                        let mut v = serde_json::json!({
                            "name": entry.name,
                            "prefix": entry.prefix,
                            "abi_version": entry.abi_version,
                            "path": entry.path.display().to_string(),
                            "tools": entry
                                .tools
                                .iter()
                                .map(|t| format!("{}_{}", entry.prefix, t.name))
                                .collect::<Vec<_>>(),
                        });
                        match crate::native_plugin_loader::call_status(&plugin).await {
                            Some(Ok(raw)) => {
                                v["plugin_status"] =
                                    serde_json::from_str(&raw).unwrap_or(serde_json::json!(raw));
                            }
                            Some(Err(e)) => {
                                v["status_error"] = serde_json::json!(e);
                            }
                            None => {}
                        }
                        Ok(v)
                    })
                });
            nemesis_web::handlers::plugins_native::set_native_status(status_probe);
            info!("[Gateway] 原生插件状态面已注入（plugins.native.status）");
        }

        // 插件 UI 通用服务面（P0.6）：清单/资源双 provider 注入（**无条件
        // 通用面**，不 gate 任何 feature——装载器注册表是唯一数据源，带 UI
        // 面的插件在册即服务，零在册 = plugins.ui.list 诚实报空 + 资源端点
        // 404）。闭包侧投影 UiPluginSummary/UiResourceBody（nemesis-web 不
        // 依赖 nemesisbot——plugins.native.status 同款注入反转）。
        {
            let manifest_provider: nemesis_web::plugins_ui::ManifestProvider =
                std::sync::Arc::new(|| {
                    crate::native_plugin_loader::list_ui_plugins()
                        .iter()
                        .filter_map(|e| {
                            let ui = e.ui.as_ref()?;
                            Some(nemesis_web::plugins_ui::UiPluginSummary {
                                plugin: e.name.clone(),
                                title: ui.manifest.title.clone(),
                                nav_label: ui.manifest.nav_label.clone(),
                                version: ui.manifest.version.clone(),
                                sections: ui
                                    .manifest
                                    .sections
                                    .iter()
                                    .map(|s| nemesis_web::plugins_ui::UiSectionSummary {
                                        id: s.id.clone(),
                                        label: s.label.clone(),
                                        icon: s.icon.clone(),
                                        group: s.group.clone(),
                                        badge: s.badge.clone(),
                                        entry: s.entry,
                                    })
                                    .collect(),
                            })
                        })
                        .collect()
                });
            let resource_provider: nemesis_web::plugins_ui::ResourceProvider =
                std::sync::Arc::new(|plugin: &str, name: &str| {
                    // 先转 owned 再进 async 块——HRTB 闭包返回借用 future 的
                    // 生命周期推断在此形态下必挂（loud），owned 化一了百了。
                    let plugin = plugin.to_string();
                    let name = name.to_string();
                    std::boxed::Box::pin(async move {
                        match crate::native_plugin_loader::call_ui_resource(&plugin, &name).await {
                            Some(Ok(r)) => Some(Ok(nemesis_web::plugins_ui::UiResourceBody {
                                mime: r.mime,
                                bytes: r.bytes,
                            })),
                            Some(Err(e)) => Some(Err(e)),
                            None => None,
                        }
                    })
                });
            nemesis_web::plugins_ui::set_ui_providers(manifest_provider, resource_provider);
            let ui_count = crate::native_plugin_loader::list_ui_plugins().len();
            info!("[Gateway] 插件 UI 服务面装配（通用面）：{ui_count} 个带 UI 面插件在册");
        }

        Ok(Some(GatewayCtx {
            // 身份与配置
            home,
            config_path,
            config_store,
            cfg,
            resolution,
            model_name,
            // 测试注入口：生产恒 None（全局终态令牌，语义不变）。
            terminal_cancel_override: None,
            // 消息主干
            bus,
            cron_service,
            conv_router,
            estop,
            data_store,
            agent_outbound_tx,
            bridge_outbound_handle,
            mcp_enabled,
            // PB-1 建栈单例
            skills_loader_arc,
            skills_registry_arc,
            #[cfg(feature = "board")]
            board_store,
            #[cfg(feature = "memory")]
            memory_manager_for_web,
            #[cfg(feature = "forge")]
            forge_for_web,
            #[cfg(feature = "forge")]
            forge_executor_for_tools,
            #[cfg(feature = "workflow")]
            workflow_engine,
            #[cfg(feature = "workflow")]
            workflow_tool_registry,
            #[cfg(feature = "workflow")]
            chat_secret_store,
            // 晚绑定槽
            #[cfg(feature = "security")]
            outbound_dlp_slot,
            board_moderator_loop,
            #[cfg(all(feature = "board", feature = "cluster"))]
            autopilot_cluster_slot,
            #[cfg(all(feature = "board", feature = "cluster"))]
            board_asset_url_slot,
            #[cfg(all(feature = "board", feature = "cluster"))]
            board_quota,
            // 批 0 编译裁剪：字段随唯一读者（runtime guardian lane）security 门。
            #[cfg(feature = "security")]
            llm_provider,
        }))
    }
}

/// `--quic-relay` 早退执行体（Step 5b-2）。调进 `quic relay` 分类管理入口的
/// 同一实现（统一定义，两入口行为必然一致）；插件缺席 = 诚实报错（旗标
/// 恒编译——：解析面 cfg 门控随 cluster feature，关 = 诚实
/// 报「未编译」，与 quic CLI 同源形态）。
async fn run_quic_relay(home: &std::path::Path) -> Result<()> {
    #[cfg(not(feature = "cluster"))]
    {
        let _ = home;
        anyhow::bail!(
            "cluster feature 未编译：QUIC 中继配置解析面在 nemesis-cluster（\
minimal-IoT 等裁剪形态缺席）——如需 --quic-relay 请启用 cluster feature 重新编译"
        );
    }

    #[cfg(feature = "cluster")]
    {
        crate::commands::quic::run_relay_server(home)
            .await
            .map_err(anyhow::Error::msg)
    }
}

/// .6 LLM 建议标注底座：default_slot provider 裸调用（board_review
/// vision 先例；不经 agent loop/工具管线——输入是本仓打包的静态分析
/// 函数表，输出只做建议解析，不落库）。仅在 ziwei feature 下编译。
#[cfg(feature = "ziwei")]
async fn ziwei_llm_suggest(prompt: String) -> Result<String, String> {
    use nemesis_providers::types::{ChatOptions, Message, MessageContent};
    let (provider, model, _llm_ref) = nemesis_providers::default_slot::current()
        .ok_or("default_slot 无活跃模型（先在 Dashboard/CLI 配置默认模型）")?;
    let messages = [
        Message {
            role: "system".to_string(),
            content: MessageContent::Text(
                "你是逆向分析助手。根据函数表（调用关系/导入/字符串引用）为函数建议\
                 语义名与用途说明，严格按要求的行格式输出。"
                    .to_string(),
            ),
            ..Default::default()
        },
        Message {
            role: "user".to_string(),
            content: MessageContent::Text(prompt),
            ..Default::default()
        },
    ];
    let resp = provider
        .chat(&messages, &[], &model, &ChatOptions::default())
        .await
        .map_err(|e| format!("LLM 调用失败：{e}"))?;
    Ok(resp.content)
}

/// （加固）：cron 父会话只读存在性
/// 检查（纯磁盘，不物化会话）。任一臂在场即存在：
/// - 臂1 `workspace/sessions/{safe}.json`——LLM 上下文存储（turn 边界落盘）；
/// - 臂2 `workspace/session_logs/{safe}.jsonl`——存量平面 chat 历史（消息级
///   追加），与 `chat_log` 写入方同源的 `resolve_session_logs_dir_in_workspace`；
/// - 臂3 `workspace/session_logs/{safe}.meta.json`——锚 meta（v3 批次 6 双根
///   聚合，D20）：树会话的记录面全在 typed 树内（平面双臂双 miss），唯锚
///   meta 恒平面位（C16）。meta 在场 = 会话未被删除——软删把 meta 搬进
///   回收站条目（整树臂最后摘锚，平面臂四件套同搬），硬删 `delete_chat_log`
///   连 meta 一并删除（双根级联）；`clear` 刻意留 meta（会话仍活，只是
///   上下文清空——cron 照常触发，空上下文续跑由会话语义兜住）。meta 单独
///   在场（create 后未言）同样算存在：本闸只防「已删会话被 cron 触发后经
///   get_or_create 空会话兜底静默复活」。树内成员定位依赖锚（id/类型段都
///   在 meta），meta 缺席即无法定位树——三臂即完备覆盖，无需枚举树。
///
/// 与 `SessionStore::get_or_create` 自愈链的磁盘臂同序；内存臂刻意不查——
/// 本处没有 store 句柄，且陈旧实例的内存映射会把已删会话误判为存在（假
/// 阳性恰好复活僵尸）。文件名消毒与写入方同源（`sanitize_path_segment`）。
pub(crate) fn cron_parent_session_exists(home: &std::path::Path, session_key: &str) -> bool {
    let safe = nemesis_utils::sanitize::sanitize_path_segment(session_key);
    if crate::common::sessions_dir(home)
        .join(format!("{safe}.json"))
        .exists()
    {
        return true;
    }
    let logs_dir = nemesis_path::resolve_session_logs_dir_in_workspace(&home.join("workspace"));
    if logs_dir.join(format!("{safe}.jsonl")).exists() {
        return true;
    }
    logs_dir.join(format!("{safe}.meta.json")).exists()
}

/// cron 触发消息的 chat_id 决策（单一真相源，供 on_job handler 与回归锁
/// 共用）。Opt2 实时推送只对 web 通道成立——`ConvRouter::target` 恒返回
/// `web:<ws_conn_id>` 形态（conv_router.rs 模块文档：web 通道按
/// `chat_id = web:<ws_conn_id>` 严格路由），非 web 通道（telegram/discord/
/// …）拿到这个值必然投递失败：channel/chat_id 形态错配，本应送达 `to`
/// 目标的消息丢失（通道侧 fail-soft，用户零回执）。此前本决策内联在
/// on_job 闭包里且无通道闸——payload.channel 显式非 web 且该会话恰好有
/// live tab 绑定（Dashboard 开着对应会话）时触发。session_key 本身照旧
/// 随 InboundMessage 下发（历史持久化与会话归属，与投递通道无关）。
pub(crate) fn cron_fire_chat_id(
    channel: &str,
    session_key: &str,
    router_target: Option<String>,
    to: Option<&str>,
) -> String {
    let fallback = to.unwrap_or_default().to_string();
    // 通道闸（BUG-20261119-197）：Opt2 的 router_target 是 web 专属语义
    // （`web:<ws_conn_id>`），非 web 通道必须恒走 `to`——否则 channel=
    // telegram + chat_id=web:xxx 形态错配，投递必败（fail-soft 零回执）。
    let resolved = if channel == "web" && !session_key.is_empty() {
        router_target.unwrap_or(fallback)
    } else {
        fallback
    };
    // BUG-20261217-020：默认形态任务（无 session_key / 无 to / 无绑定
    // 标签页）全空 resolution 此前产出空 chat_id——WebChannel 格式闸硬
    // ERROR（每火刷屏）且回复彻底丢失（不投递、不落会话历史）。兜底
    // `web:broadcast`：Dashboard 在场即可见，对齐同文件「自动暂停通知」
    // 的既有先例（chat_id 必须 web:<session-id>/web:broadcast 两形态）。
    // 显式 to / router 命中不受扰；非 web 通道维持原样（各通道自有
    // 格式闸，空 to 的处置是通道语义不是 cron 的）。
    if resolved.is_empty() && channel == "web" {
        "web:broadcast".to_string()
    } else {
        resolved
    }
}

/// cron tick 指令注入（BUG-20261214-021）：消费 `publish_inbound` 接受度。
/// 总线拒绝（零订阅者——agent 重启窗口/停机）= 本次未投递，返回 Err 进
/// run history（handler 既有契约：Err → last_status=error + 原因落账——
/// 「本次未投递」属实；旧形态 fire-and-forget 把丢注入记成 Ok 成功，
/// 假成功掩盖丢拍）。
pub(crate) fn cron_inject_tick(
    bus: &nemesis_bus::MessageBus,
    inbound: nemesis_types::channel::InboundMessage,
) -> Result<(), String> {
    if bus.publish_inbound(inbound) {
        Ok(())
    } else {
        Err("注入被总线拒绝（无活跃入站订阅者——agent 停机/重启窗口），本次未投递".to_string())
    }
}

/// （扩展计划）：出站 DLP 脱敏闸单测（apply_outbound_dlp 判定逻辑 +
/// 装配前后槽语义）。security feature 门内——与被测函数同门。
#[cfg(all(test, feature = "security"))]
mod dlp_gate_tests;

/// （加固）：cron 父会话存在性检查单测（纯函数三臂 +
/// 消毒对齐）。独立测试文件（仓库纪律：生产文件只留声明行）。
#[cfg(test)]
mod w3_session_gate_tests;

/// （BUG-20261119-197）：cron chat_id 决策单测（Opt2 通道闸）。
#[cfg(test)]
mod w4_cron_chat_id_tests;

/// （BUG-20261214-021）：cron tick 注入接受度单测（总线拒绝 = Err 未投递）。
#[cfg(test)]
mod w5_cron_inject_tick_tests;

/// （BUG-20261215-012）：[capture] 块位置纪律钉（logger init 后 armed info! 才可见）。
#[cfg(test)]
mod w6_capture_logger_order_tests;
