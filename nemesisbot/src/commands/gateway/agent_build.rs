// ---------------------------------------------------------------------------
// PB-4 Agent 构建（计划）：Step 9b 安全插件 + Step 9d 观察者 +
// LspManager/事件通道/后台进程注册表 + SharedResources + build_agent_loop +
// workflow 工具桥/agent runner/usage store 注入（计划口径原 4418–4623）整体
// 迁入 `init_agent`。原文自 run() 逐字迁入，仅三处机械改写：fn 体包裹、
// ctx/web/cluster 依赖项影子重绑、末尾 AgentWiring 构造。
//
// 签名取 `(&GatewayCtx, &WebWiring, &ClusterWiring)`：全引用——cluster 结构
// 体须完整存活到 （init_post_agent 按值消费 refs 四元组 take + worker
// inbox take，结构体 Clone 不成立），本块对 trio 取.clone()（Arc 家族，
// 廉价）、refs/web_server 取共享借用（body 仅 as_ref 读 + event_hub 读）。
// 相应 run() 侧演进（头注记）：trio 影子删除（SharedResources 在
// 本函数内取自 cluster 字段克隆）；cluster_adapter_refs / bridge_cluster_
// slot / board_worker_inbox / board_estop_parked / board_selfcheck_registry
// 影子转.clone()（部分移动后结构体不可整体再借——本函数借读全结构体）；
// web_server 移动推迟到本调用之后，其余 web 影子转 clone（同因）。
//
// AgentWiring 字段 = 实测逃逸本块的完整集合（五项）：shared_resources /
// agent_loop（PB-5–PB-7 重度消费）、agent_event_rx（PB-6 set_agent_event_rx）、
// security_plugin（PB-6 审批装配 + Step 22 scanner 停机，两处均
// cfg(security) 门内）、initial_tool_count（PB-5 能力注入日志 + Step 15
// 启动信息）。observer_manager 实测消费不出块（仅 SharedResources 引用）
// 留内。security_plugin 字段随 build_security_plugin 的 cfg 双形态
// （security 真身 / 无 security 空桩 Option<>）双臂声明。
// ---------------------------------------------------------------------------

use std::sync::Arc;

use anyhow::Result;
use tracing::info;

#[cfg(feature = "workflow")]
use super::GatewayAgentRunner;
use super::{ClusterWiring, GatewayCtx, WebWiring};
use crate::common;

/// PB-4 产物 struct。
pub(crate) struct AgentWiring {
    pub shared_resources: Arc<crate::agent_factory::SharedResources>,
    pub agent_loop: Arc<nemesis_agent::r#loop::AgentLoop>,
    pub agent_event_rx: tokio::sync::broadcast::Receiver<nemesis_types::agent::AgentEvent>,
    #[cfg(feature = "security")]
    pub security_plugin: Option<Arc<nemesis_security::pipeline::SecurityPlugin>>,
    #[cfg(not(feature = "security"))]
    #[allow(dead_code)]
    pub security_plugin: Option<()>,
    /// 插件安装审批晚绑槽（run_runtime 审批块 bind 真身）。
    #[cfg(feature = "plugins-wasm")]
    pub plugin_gate: Option<Arc<crate::plugins::plugin_bridge::LateInstallApprover>>,
    #[cfg(not(feature = "plugins-wasm"))]
    #[allow(dead_code)]
    pub plugin_gate: Option<()>,
    pub initial_tool_count: usize,
}

/// Step 9b/9d + SharedResources + AgentLoop 构建（计划）。
pub(crate) async fn init_agent(
    ctx: &GatewayCtx,
    web: &WebWiring,
    cluster: &ClusterWiring,
) -> Result<AgentWiring> {
    // ctx 影子重绑（同款）：门控取各名字在本函数内的实际消费门。
    let home = ctx.home.clone();
    let cfg = ctx.cfg.clone();
    let bus = ctx.bus.clone();
    let agent_outbound_tx = ctx.agent_outbound_tx.clone();
    let cron_service = ctx.cron_service.clone();
    let estop = ctx.estop.clone();
    let data_store = ctx.data_store.clone();
    let config_store = ctx.config_store.clone();
    let mcp_enabled = ctx.mcp_enabled;
    let skills_loader_arc = ctx.skills_loader_arc.clone();
    let skills_registry_arc = ctx.skills_registry_arc.clone();
    #[cfg(feature = "forge")]
    let forge_for_web = ctx.forge_for_web.clone();
    #[cfg(feature = "forge")]
    let forge_executor_for_tools = ctx.forge_executor_for_tools.clone();
    #[cfg(feature = "memory")]
    let memory_manager_for_web = ctx.memory_manager_for_web.clone();
    #[cfg(feature = "workflow")]
    let workflow_engine = ctx.workflow_engine.clone();
    #[cfg(feature = "workflow")]
    let workflow_tool_registry = ctx.workflow_tool_registry.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_store = ctx.board_store.clone();
    #[cfg(any(feature = "board", feature = "cluster", feature = "workflow"))]
    let board_moderator_loop = ctx.board_moderator_loop.clone();
    // web wiring 影子：event_hub 读借用（门=唯一消费点 board_event_hub）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    let web_server = &web.web_server;
    let enabled_channels = web.enabled_channels.clone();
    // cluster wiring 影子：trio 克隆（参数按引用，Arc 家族廉价）——原文
    // 以移动填 SharedResources，拓扑等价（原体此后无 trio 消费）；refs
    // 借读（body 仅 as_ref 取 Arc 副本填 board_cluster）。
    let cluster_rpc_call_fn = cluster.cluster_rpc_call_fn.clone();
    let cluster_rpc_config = cluster.cluster_rpc_config.clone();
    let cluster_peers_fn = cluster.cluster_peers_fn.clone();
    let cluster_auto_target_fn = cluster.cluster_auto_target_fn.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let cluster_adapter_refs = &cluster.cluster_adapter_refs;

    // Step 9b: Create and inject SecurityPlugin if enabled.
    // Mirrors Go's SecurityPlugin registered via PluginManager in instance.go.
    // Keep a reference to the auditor so we can wire up the approval manager later.
    // （devtool-upgrade）：装配逻辑原样迁往 `crate::security::security_setup`
    // （layer 开关 + DLP + 规则 + 审计日志 + scanner 链）——headless `run`
    // 与 gateway 共用同一构造，安全 9 层在无端口形态不降级。
    // 主闸裁决已内聚（off 档批 2026-12-02）：build_security_plugin 内部
    // 读 raw config.json 走 resolve_security_enabled_raw——level=off 恒关。
    let security_plugin = crate::security::security_setup::build_security_plugin(&home).await;

    // （扩展计划）：回填出站 DLP 闸槽——Step 9 出站桥创建早于本块，
    // 桥内逐消息查槽；装配前槽空 = 直通（此窗口不可能有出站流量）。
    #[cfg(feature = "security")]
    let _ = ctx.outbound_dlp_slot.set(security_plugin.clone());

    // Step 9d: Setup Observer Manager for conversation lifecycle events.
    // Mirrors Go's bot_service.go: observerMgr creation + RequestLogger registration.
    let observer_manager: Option<Arc<nemesis_observer::Manager>> = {
        let observer_mgr = Arc::new(nemesis_observer::Manager::new());

        // Register RequestLogger as Observer (if logging.llm.enabled)
        // （ASM-05：配置→LoggingConfig 映射 + 注册收敛到 agent_factory 单一
        // 真相源，与 CLI `nemesisbot agent` 共用）。
        if crate::agent_factory::register_request_logger_observer(&observer_mgr, &cfg, &home) {
            info!("[Gateway] RequestLoggerObserver registered (logging.llm.enabled = true)");
        }

        // Check if any observers were registered.
        let mgr_check = observer_mgr.clone();
        let has_observers = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(async { mgr_check.has_observers().await })
        });
        if has_observers {
            info!("[Gateway] Observer manager initialized (injection handled by factory)");
            Some(observer_mgr)
        } else {
            None
        }
    };

    // Note: DataStore injection into agent_loop is now handled by the factory function.

    // Note: Forge injection into agent_loop is now handled at creation time above.

    // （WASM 插件框架）：插件栈装配。config `plugins.wasm.enabled=false`
    // = None 整面子系统缺席（SharedResources 槽空、工具不注册、WSAPI/CLI
    // 诚实报「未启用」）。审批 gate 先建（installer 持有），run_runtime 审批
    // 块 bind 真身 WebApprovalManager（晚绑槽模式，skills gate 同款）；
    // 启动装载走 installer.load_all（无审批/无扫描——安装期已裁决）。
    #[cfg(feature = "plugins-wasm")]
    let (plugin_manager, plugin_gate, plugin_installer) = {
        let gate = Arc::new(crate::plugins::plugin_bridge::LateInstallApprover::new(300));
        match crate::plugins::plugin_bridge::build_plugin_stack(
            &home,
            security_plugin.as_ref(),
            gate.clone(),
        ) {
            Some((manager, installer)) => {
                let loaded = installer.load_all().await;
                if loaded > 0 {
                    info!("[WasmPlugin] {} plugin(s) loaded at startup", loaded);
                }
                // 整槽注入 web 管理面（plugins.wasm.* 命令的 install /
                // uninstall / enable 均消费同一 installer——审批/扫描/验签
                // 统一定义，handler 零旁路）。Arc 先于 move 建立：同一
                // Arc 克隆进 SharedResources.plugin_installer（项6 agent
                // 自举工具与 web 管理面共用一个漏斗真相源）。
                let installer = Arc::new(installer);
                nemesis_web::handlers::plugins_wasm::set_installer(installer.clone());
                (Some(manager), Some(gate), Some(installer))
            }
            None => (None, None, None),
        }
    };
    #[cfg(not(feature = "plugins-wasm"))]
    let (plugin_manager, plugin_gate, plugin_installer): (Option<()>, Option<()>, Option<()>) =
        (None, None, None);

    // 原生插件状态 probe 注入（与 plugins_wasm::set_installer 同批）：签名
    // 验签执行体在 nemesisbot（nemesis-verify + 编译期锚），web handler 只
    // 收 JSON——插件页「本地插件库」的签名徽标/未知库清单单一来源。
    {
        let probe_config_dir =
            nemesis_path::workspace_config_dir(&crate::common::workspace_path(&home));
        let probe_exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_default();
        nemesis_web::handlers::plugins::set_native_status_probe(Arc::new(move || {
            crate::plugins::native_plugins::native_payload_json(&probe_config_dir, &probe_exe_dir)
        }));
    }

    // Build SharedResources and use the factory to create the AgentLoop.
    // （estop 句柄已在集群装配块前创建——board 评审依赖集共用同一 Arc。）
    // ONE LspManager for the whole gateway — the LspTool
    // registers with it (via SharedToolConfig.lsp_manager), the web server
    // holds the same Arc, and Step-24 teardown calls shutdown_all() so
    // language-server child processes don't outlive the gateway.
    // lsp feature 关：manager 构造与 auto_install 自举不编译，SharedToolConfig
    // 的 lsp_manager 槽位同步 cfg 消失。
    #[cfg(feature = "lsp")]
    let lsp_manager = std::sync::Arc::new(nemesis_lsp::LspManager::new(
        cfg.agents
            .lsp_tool
            .timeout_secs
            .map(std::time::Duration::from_secs),
        cfg.agents
            .lsp_tool
            .idle_secs
            .map(std::time::Duration::from_secs),
    ));
    // 批次 4（LSP 多根单会话化）：主 workspace 根进 folder 注册表——每
    // 语言单会话的 rootUri/cwd 取注册集首根。项目目录与项目 extra_dirs 由
    // 项目 loop 装配点（agent_factory spec builder）追加注册（LspManager
    // 是全 gateway 同一 Arc，项目会话与本 loop 共享服务器进程）。
    // 补发缺口修复（2026-12-25）：新增根对**全部活会话**补发
    // didChangeWorkspaceFolders——网关启动形态此处无活会话（空转），热重
    // 建/运行期再装配形态有活会话时兜住（此前纯注册表操作，会话已活时
    // 新增根永远不送达，根敏感服务器按未知根降级作答）。
    #[cfg(feature = "lsp")]
    {
        let added = lsp_manager.register_folders(&[common::workspace_path(&home)]);
        lsp_manager.notify_folders_added(&added).await;
    }
    // （devtool-upgrade）：agents.lsp_tool.auto_install=true → 网关
    // 启动期静默自举缺失的语言服务器（官方安装通道白名单目录，非交互命令
    // 串行后台执行，结果进日志）。信任级=用户显式配置的 standing consent
    // （同 formatter / LSP spawn——基础设施装配不走 8 层管线；dashboard
    // 一键安装按钮那条路才走）。装完需重启 Agent 重新探测注册。
    #[cfg(feature = "lsp")]
    if cfg.agents.lsp_tool.auto_install {
        tokio::spawn(nemesis_lsp::install::auto_install_missing(
            std::time::Duration::from_secs(600),
        ));
    }
    // 本机开发环境工具链启动锚点自检（后台异步，不阻塞 gateway 启动，无 feature 门控）：
    // - 首次启动（无配置/无快照）→ 自动全量扫描建立基线；
    // - 已有配置 → 仅检查锚点存在性，有效项零子进程不动；失效项定向重探修正并留痕。
    {
        let dev_env_cfg_path =
            nemesis_path::resolve_dev_env_config_path_in_workspace(&common::workspace_path(&home));
        tokio::spawn(async move {
            match nemesis_agent::dev_env::verify_and_repair_on_startup(&dev_env_cfg_path).await {
                Ok(report) => {
                    if report.initial_full_scan {
                        tracing::info!(
                            path = %dev_env_cfg_path.display(),
                            "[DevEnv] initial host toolchain scan completed"
                        );
                    } else if report.saved {
                        tracing::info!(
                            reprobed = ?report.reprobed_builtins,
                            fixed_overrides = ?report.auto_fixed_overrides,
                            fixed_custom = ?report.auto_fixed_custom,
                            still_invalid_overrides = ?report.still_invalid_overrides,
                            still_invalid_custom = ?report.still_invalid_custom,
                            "[DevEnv] startup anchor verification updated stale toolchain entries"
                        );
                    } else if !report.still_invalid_overrides.is_empty()
                        || !report.still_invalid_custom.is_empty()
                    {
                        tracing::warn!(
                            still_invalid_overrides = ?report.still_invalid_overrides,
                            still_invalid_custom = ?report.still_invalid_custom,
                            "[DevEnv] some user-configured tool paths no longer exist on disk"
                        );
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "[DevEnv] startup verification failed");
                }
            }
        });
    }
    // ONE tool-event broadcast channel for the gateway —
    // sender side goes into SharedResources (each AgentLoop gets a
    // ToolEventHook), receiving side goes to the web server (pump routes
    // events to Dashboard WS push + EventHub).
    let (agent_event_tx, agent_event_rx) =
        tokio::sync::broadcast::channel::<nemesis_types::agent::AgentEvent>(256);
    // gateway-level background-process registry singleton —
    // construction is process-free (children spawn lazily via
    // background_start); Drop raises kill flags so no spawned job outlives
    // the gateway. 输出落盘 tee（2026-11-22）：每任务输出双写
    // logs/background/bg_{millis}_{job_id}.log（append-only 完整镜像，
    // gateway 死后文件仍在——内存 256KB 环窗之外的早期输出从文件兜）。
    // 完成唤醒已摘除（2026-11-22 拍板：完成推送定性流程 bug）——后台任务
    // 退出不再回灌任何入站消息；要终态就 background_output(wait_secs) 或轮询。
    let background_registry = std::sync::Arc::new(
        nemesis_agent::BackgroundProcessRegistry::new()
            .with_log_dir(
                common::workspace_path(&home)
                    .join("logs")
                    .join("background"),
            )
            // detach 跨重启存活（2026-12-31）：persist 记录文件
            // logs/background/registry.json + config 总闸
            // tools.background_detach（默认关）。开闸时启动期收养上次
            // gateway 留下的 detach 任务（探活+指纹双检）。
            .with_detach(
                common::workspace_path(&home)
                    .join("logs")
                    .join("background")
                    .join("registry.json"),
                cfg.tools.background_detach,
            ),
    );
    if cfg.tools.background_detach {
        let adopted = background_registry.adopt_persisted().await;
        if adopted > 0 {
            info!(
                adopted,
                "[Gateway] adopted detached background jobs from previous run"
            );
        }
    }
    // BUG-20261205-004：estop 联动——急停 = 全部 B4 后台任务收杀（对齐
    // PTY/delegate/exec_tree/vm_display 先例；watcher 首任务 start 时
    // lazy spawn，release 不动作）。
    background_registry.attach_estop(std::sync::Arc::clone(&estop));
    // 常驻执行体监督器单例（进程无关构造，execute 按需 spawn 子进程）。
    // exe/布局解析与 exec_world 通道装配同源（current_exe + common 路径单一
    // 真相源）；watchdog 是 manager 级任务，init_agent 一次性启动（死槽清理
    // + idle 自动睡眠，持弱引用——SharedResources 释放后自行退出）。
    // persistent.enabled=false 时零子进程（execute 诚实 Unavailable → per-call
    // 回落），构造无代价。
    let agent_runtime = {
        let exe_path = std::env::current_exe()
            .map_err(|e| anyhow::anyhow!("resolve current_exe for persistent supervisor: {e}"))?;
        let sup = Arc::new(crate::agents::runtime::AgentRuntimeSupervisor::new(
            exe_path,
            home.clone(),
            common::workspace_path(&home),
            common::config_path(&home),
        ));
        let _watchdog = sup.start_watchdog();
        info!("[Gateway] persistent executor supervisor ready (watchdog started)");
        sup
    };
    // 浏览器接管框架（2026-11-15）：BrowserManager 单例（host_browser 工具
    // 与 browser.* WSAPI 同源；跨 agent 重启存活）。prefs_getter 每次 spawn
    // 现读 config.json `browser` 段（Dashboard 设置页改完即生效）；sink 接
    // EventHub（编排操作路 → SSE 日志子页签；AI 动作路走 tool_event）。
    #[cfg(feature = "browser")]
    let browser_manager = {
        // 直接取字段借用（web_init.rs 字段恒存在）——不走 `web_server`
        // 影子（那扇门 = board_event_hub 消费点的 board+cluster 窄门，
        // browser-only 裁剪构建下影子缺席；2026-11-15 复审 E0425 根修）。
        let event_hub = web.web_server.event_hub().clone();
        let config_path = common::config_path(&home);
        Arc::new(nemesis_browser::BrowserManager::new(
            home.clone(),
            Box::new(move || {
                // config.json 是真相源；读失败 = 全默认（auto/系统保底）。
                load_browser_prefs(&config_path)
            }),
            Some(Arc::new(move |ev: &serde_json::Value| {
                event_hub.publish("browser_event", ev.clone());
            })),
        ))
    };
    let shared_resources = crate::agent_factory::SharedResources {
        home: home.clone(),
        // gateway 固定 canonical 布局（显式写出，不依赖 fallback）。
        workspace: home.join("workspace"),
        // bot 资产锚定根（BUG-20261226-027）：gateway workspace 本就是
        // bot home，跟随 workspace 即同值（fallback 语义，显式写出对齐
        // 上行风格）。
        asset_workspace: home.join("workspace"),
        // events 工具 webhook 回执 URL 基座（display host 已解析可达形态；
        // 端口被占走查时回执注记指向启动横幅实际监听）。
        web_base_url: Some(format!("http://{}:{}", web.web_display_host, web.web_port)),
        // 入口形态（gap ⑤）：gateway = 交互常驻（缺省，渲染字节不变）。
        entrance: nemesis_agent::prompt::Entrance::Interactive,
        bus: bus.clone(),
        agent_outbound_tx,
        #[cfg(feature = "forge")]
        forge: forge_for_web.clone(),
        #[cfg(not(feature = "forge"))]
        forge: None,
        #[cfg(feature = "forge")]
        forge_executor: forge_executor_for_tools.clone(),
        #[cfg(not(feature = "forge"))]
        forge_executor: None,
        cron_service: cron_service.clone(),
        security_plugin: security_plugin.clone(),
        observer_manager: observer_manager.clone(),
        data_store: data_store.clone(),
        skills_loader: skills_loader_arc.clone(),
        skills_registry: skills_registry_arc.clone(),
        #[cfg(feature = "memory")]
        memory_manager: memory_manager_for_web.clone(),
        #[cfg(not(feature = "memory"))]
        memory_manager: None,
        enabled_channels: enabled_channels.clone(),
        #[cfg(feature = "workflow")]
        workflow_engine: Some(workflow_engine.clone()),
        #[cfg(not(feature = "workflow"))]
        workflow_engine: None,
        cluster_rpc_call_fn,
        cluster_rpc_config,
        cluster_peers_fn,
        cluster_auto_target_fn,
        cluster_rpc_enabled: parking_lot::RwLock::new(None::<Arc<std::sync::atomic::AtomicBool>>),
        mcp_config_path: common::mcp_config_path(&home),
        mcp_enabled,
        estop,
        // 常驻执行体监督器槽（None = headless run/acp 等无 supervisor
        // 形态；gateway 恒 Some）。工厂据此挂 RemoteExecutorTool 常驻路由。
        agent_runtime: Some(agent_runtime),
        config_store: config_store.clone(),
        #[cfg(feature = "lsp")]
        lsp_manager,
        agent_event_tx: Some(agent_event_tx.clone()),
        // 会话执行统计：聚合器订阅同一 broadcast（observe 侧消费
        // ToolStarted/ToolFinished/ApprovalRequested/ApprovalResolved 四事件），
        // Arc 同时挂在 SharedResources 供 web_server 读侧（sessions.stats）取用。
        session_stats: Some(crate::session::session_stats::spawn_session_stats(
            &agent_event_tx,
        )),
        background_registry,
        // 专家子代理资源层（2026-11-13）：workspace/experts/ 目录即注册表
        //（scan-on-read 单一真相源）。spawn 工具名册面 + spawn 闭包执行面
        // 同一 store 注入；目录缺席 = 空名册常态（雇用后生效，无重启门槛）。
        experts: {
            let experts_store = Arc::new(
                crate::board::experts_store::ExpertsStore::new(&home.join("workspace"))
                    // 专家模式策略现读源（agents.experts fresh-read）。
                    .with_config_path(home.join("config.json")),
            );
            // 管理面 WSAPI 桥（experts.*）静态槽注入——plugins_wasm
            // INSTALLER 槽同款先例；gateway 生命周期单发（OnceLock 首胜）。
            // 桥随 board feature 进出（experts_bridge.rs 文件级 #![cfg] 同源）。
            #[cfg(feature = "board")]
            nemesis_web::handlers::experts::set_experts_bridge(experts_store.clone());
            Some(experts_store)
        },
        plugin_manager,
        // agent 自举插件（项6）：同一 installer Arc + 审批门 Arc
        //（8f 注册块消费；任一缺席 = plugin_search/plugin_propose 不注册）。
        plugin_installer,
        plugin_install_gate: plugin_gate.clone(),
        // 浏览器接管框架（2026-11-15）：BrowserManager 单例（host_browser
        // 工具注册闸 + browser.* WSAPI 同源；headless/测试 = None 诚实缺省）。
        #[cfg(feature = "browser")]
        browser_manager: Some(browser_manager.clone()),
        #[cfg(not(feature = "browser"))]
        browser_manager: None,
        // 全自动流转 /：board_issue 工具依赖（注册点在 build_agent_loop
        // 主 agent；store=None 时工具不注册）。moderator 槽 = gateway 级
        // 动态解析槽（AgentLoopServiceAdapter start 填 Some / stop 写
        // None）——工具调用时读槽即得，agent 重启后自动跟随。
        #[cfg(all(feature = "board", feature = "cluster"))]
        board_store: board_store.clone(),
        #[cfg(all(feature = "board", feature = "cluster"))]
        board_cluster: cluster_adapter_refs.as_ref().map(|(c, _, _, _)| c.clone()),
        #[cfg(all(feature = "board", feature = "cluster"))]
        board_moderator_slot: board_moderator_loop.clone(),
        #[cfg(all(feature = "board", feature = "cluster"))]
        board_home: home.clone(),
        #[cfg(all(feature = "board", feature = "cluster"))]
        board_event_hub: Some(web_server.event_hub().clone()),
        // goal 证据捕获注册表（提案式评估闸 P2）：gateway 建一次单例，
        // 主 loop / 项目 loop 的 ToolEventHook 捕获 + goals_engine 读窥
        // 共用同一 Arc；None（非 goals 构建）= 零捕获。
        #[cfg(feature = "goals")]
        goal_material: Some(std::sync::Arc::new(
            nemesis_agent::goal_material::GoalMaterialRegistry::new(),
        )),
        #[cfg(not(feature = "goals"))]
        goal_material: None,
        #[cfg(feature = "security")]
        approval_slot: std::sync::Arc::new(parking_lot::RwLock::new(
            None::<Arc<dyn nemesis_security::auditor::ApprovalManager>>,
        )),
        #[cfg(not(feature = "security"))]
        approval_slot: (),
        // question 工具 broker 槽（先建空槽，装配块晚填
        // WebQuestionBroker；重启重建的 AgentLoop 共享同一槽 Arc）。
        question_slot: std::sync::Arc::new(parking_lot::RwLock::new(
            None::<Arc<dyn nemesis_types::agent::QuestionAsker>>,
        )),
        // /：install_skill 工具审批门槽（先建空
        // 槽，gateway.rs 建门后填 LateWebSkillsGate；同一 Arc 晚填可）。
        skills_install_gate_slot: Default::default(),
    };

    let shared_resources = Arc::new(shared_resources);

    // 插件 estop 联动 watcher——**先于 build_agent_loop** spawn：
    // 订阅（watch）先于装载期任何 estop 置位窗口（原位置在 loop 建成后，
    // 留一条启动窗口理论缝隙；前移无条件关窗——先订阅后读初值的时序
    // 纪律见 spawn_estop_watcher 内注释。复查 #9）。manager 级
    // 一次性任务，不随 agent 重启泄；观察者事件泵仍在 loop 建成后挂。
    #[cfg(feature = "plugins-wasm")]
    if let Some(ref pm) = shared_resources.plugin_manager {
        crate::plugins::plugin_bridge::spawn_estop_watcher(pm, &shared_resources.estop);
    }

    // 通用原生插件（C-ABI，Native Plugin ABI `np_` 契约）装配——P0 通用
    // 基建轮，注册表空 = 纯 no-op（零影响）；插件装载一律经纯轨装载循环
    // （P0.7 基建通用化），此处接管运行期三件事：
    // ① 宿主 LLM 面接线（vtable v3 llm_complete 真实调用器 + 并发守卫 +
    //    estop 闸 + usage 记账键 plugin:<名>/llm）——进程级一次；
    // ② per-plugin 通道独立两槽（裁决 b）：独立审计 sink（安全审计链在场时
    //    直连）+ 独立 EventHub（/api/plugins/{name}/events/stream，互不共用）；
    // ③ estop 联动桥：每已装载插件一条 np_emergency_stop 通知线（先订阅
    //    后读初值，与上方 WASM watcher 同时序纪律；estop=通知即移交责任，
    //    宿主不做 kill 兜底）。
    // 测试串行闸（2026-12-04 全量套件实录）：install 覆盖 llm vtable 全局
    // 槽（invoker/estop 闸）——cargo test 单进程多线程下，任何驱动 gateway
    // 装配的测试（cov_tests assemble 等）不持锁并行跑会把夹具 e2e 已接线
    // 的槽覆盖成自己的 config（gpt-fake@127.0.0.1:9 实录），e2e 真调用打错
    // 门。闸放变异点本尊（而非逐测试补锁）：同 crate 内一切装配驱动测试
    // 自动与 LLM 槽测试互斥；紧块无 await，无跨 await 持锁面。生产构建
    // cfg(test) 不编译，零影响。
    #[cfg(test)]
    {
        let _llm_slot_serial = crate::native_llm_bridge::LLM_SLOT_TEST_LOCK.lock();
        crate::native_llm_bridge::install(
            &home,
            &common::workspace_path(&home),
            shared_resources.estop.clone(),
            shared_resources.data_store.clone(),
        );
        // v4 secret_get 宿主面（vault 背书）同点接线——同为进程级全局槽，
        // 同吃 LLM_SLOT_TEST_LOCK（后装覆盖先装的互踩面同形）。
        // security 门随 vault_runtime 模块（security-off 构建 = 解析器
        // 不装，`vault:` 引用按模块文档诚实报「解析器未安装」）。
        #[cfg(feature = "security")]
        crate::security::vault_runtime::install_native_plugin_secret_get(&home);
    }
    #[cfg(not(test))]
    {
        crate::native_llm_bridge::install(
            &home,
            &common::workspace_path(&home),
            shared_resources.estop.clone(),
            shared_resources.data_store.clone(),
        );
        #[cfg(feature = "security")]
        crate::security::vault_runtime::install_native_plugin_secret_get(&home);
    }
    for plugin in crate::native_plugin_loader::list_loaded() {
        #[cfg(feature = "security")]
        if let Some(sec) = security_plugin.as_ref() {
            crate::native_plugin_loader::register_audit_sink(
                &plugin.name,
                crate::native_plugin_loader::make_security_chain_audit_sink(
                    &plugin.name,
                    sec.clone(),
                ),
            );
        }
        if let Err(e) = crate::native_plugin_loader::connect_plugin_event_hub(&plugin.name) {
            tracing::warn!(
                "[Gateway] 原生插件 {} 独立事件通道注册失败（非致命）: {e}",
                plugin.name
            );
        }
        crate::native_plugin_loader::spawn_estop_bridge(
            &plugin.handle,
            &plugin.name,
            &shared_resources.estop,
        );
    }

    // 原生插件事件文件桥（通用面）：任何已装载插件数据目录写 events.jsonl
    // 即被桥接（2s 轮询 tail → 独立 EventHub + tracing WARN/INFO）。
    crate::native_plugin_event_bridge::spawn(common::workspace_path(&home));

    // （凭据 vault）：凭据索要卡 broker——**先于
    // build_agent_loop** 装全局槽（工厂构造 loop 时读 current() 挂入；
    // init_agent 重跑幂等覆盖）。WSAPI credential.respond 走同一 Arc；
    // 模块随 security feature。
    #[cfg(feature = "security")]
    {
        let broker = Arc::new(
            crate::security::credential_broker::WebCredentialBroker::new(
                common::workspace_path(&home),
                shared_resources.agent_event_tx.clone(),
            ),
        );
        crate::security::credential_broker::install(broker.clone());
        nemesis_web::handlers::credential::set_broker(broker);
        info!("[Gateway] Credential broker wired (auth credential card, B4)");
    }

    let agent_loop = crate::agent_factory::build_agent_loop(&shared_resources)
        .map_err(|e| anyhow::anyhow!("Failed to build agent loop: {}", e))?;
    let initial_tool_count = agent_loop.tool_count();
    info!(
        "[Gateway] AgentLoop built via factory ({} tools)",
        initial_tool_count
    );

    // 观察者事件泵——init_agent 一次性 spawn（manager 级任务，不随
    // agent 重启泄；invoker 挂接在 build_agent_loop 每次重建时）。estop
    // watcher 已在 loop 建成前挂（订阅先于装载，见上方）。泵退出 = 广播
    // sender 全部 drop（gateway 收尾 SharedResources 释放）→ recv() Closed；
    // estop 冻结由 estop watcher（set_enabled → enqueue no-op）承担，泵不接
    // estop——release 后泵还活着，观察面无缝恢复（插件体系复查
    // 此前泵从未接线，观察者插件在生产 gateway 收不到任何事件）。
    #[cfg(feature = "plugins-wasm")]
    if let Some(ref pm) = shared_resources.plugin_manager
        && let Some(ref tx) = shared_resources.agent_event_tx
    {
        nemesis_plugins_wasm::observer::spawn_pump(pm.clone(), tx.subscribe());
    }

    // Bridge the agent's tools into the workflow engine's tool registry so the
    // workflow `tool` node can invoke them. The registry was created empty
    // during workflow init above; here we wrap each agent tool in an
    // `AgentToolAdapter` (the two `Tool` traits are incompatible) and register
    // it. Each adapted tool runs the same 8-layer security pipeline as the
    // agent path (Layers 1-8, audit chain included) — including the ABAC
    // approval arm: on RequireApproval the shared approval manager pops the
    // interactive card and blocks until a verdict or timeout auto-deny. The
    // dispatch-layer gates (estop / args_validator / hidden_tools / tier /
    // plan-mode write gate) and the guardian judge are NOT on this path —
    // they live in the agent loop's tool dispatch and are restored via the
    // secure-executor closure (docs/PLAN workflow 安全闸补齐计划).
    #[cfg(feature = "workflow")]
    {
        let tools_guard = agent_loop.tools();
        let mut bridged = 0usize;
        for (name, tool) in tools_guard.iter() {
            #[cfg(feature = "security")]
            let adapted = nemesis_agent::tool_adapter::AgentToolAdapter::new(
                name.clone(),
                Arc::clone(tool),
                security_plugin.clone(),
            );
            #[cfg(not(feature = "security"))]
            let adapted =
                nemesis_agent::tool_adapter::AgentToolAdapter::new(name.clone(), Arc::clone(tool));
            workflow_tool_registry.register(adapted);
            bridged += 1;
        }
        info!(
            "[Gateway] Bridged {} agent tools into the workflow tool registry",
            bridged
        );
    }

    // BUG-20261217-019 第二腿：MCP 热重载同步钩子——上方 startup 桥是
    // workflow 注册表的快照（对每个工具 Arc::clone 的全量持有），对
    // AgentLoop 侧热重载对账（移除/替换重挂）永远失聪：purge 后 workflow
    // 车道幽灵工具照旧可调，孤儿 MCP client 子进程被桥 Arc 钉死不退。
    // removed → unregister；added → 同款 AgentToolAdapter 包装重挂
    // （DashMap 同名覆盖 = 替换语义）。启动挂载在钩子注册之前，不经钩子。
    #[cfg(feature = "workflow")]
    {
        let wf_registry = Arc::clone(&workflow_tool_registry);
        #[cfg(feature = "security")]
        let wf_security = security_plugin.clone();
        agent_loop.set_mcp_sync_hook(Arc::new(move |removed, added| {
            for name in &removed {
                wf_registry.unregister(name);
            }
            for (name, tool) in added {
                #[cfg(feature = "security")]
                let adapted = nemesis_agent::tool_adapter::AgentToolAdapter::new(
                    name.clone(),
                    tool,
                    wf_security.clone(),
                );
                #[cfg(not(feature = "security"))]
                let adapted =
                    nemesis_agent::tool_adapter::AgentToolAdapter::new(name.clone(), tool);
                wf_registry.register(adapted);
            }
        }));
        info!(
            "[Gateway] MCP reload sync hook registered (workflow registry follows purge/re-mount)"
        );
    }

    // workflow `tool` 节点安全执行通道（A 批五闸补齐）：把 AgentLoop 的
    // dispatch 瀑布（estop/hidden/tier/plan 写闸/安全 8 层+审批/guardian/
    // args_validator，闸序单一真相源零重实现）接到 tool 节点——替换引擎
    // 构造期装的裸注册表直连 executor。归因（wf_instance/wf_node_id/
    // wf_name/wf_trigger/wf_depth）与审批回源（chat_id/sender_id/
    // session_key）随行；上方桥接注册表仍供 script 节点注册表车道使用
    // （AgentToolAdapter → RemoteExecutorTool 隔离执行链不变）。
    #[cfg(feature = "workflow")]
    {
        workflow_engine.set_tool_executor(Arc::new(
            nemesis_workflow::nodes::RealToolNodeExecutor::new_with_secure_executor(
                workflow_tool_registry.clone(),
                Arc::new(
                    crate::flow::workflow_secure_executor::WorkflowSecureExecutor::new(
                        board_moderator_loop.clone(),
                    ),
                ),
            ),
        ));
        info!(
            "[Gateway] Workflow tool nodes wired to the agent dispatch waterfall (secure executor)"
        );
    }

    // Wire up `agent` workflow nodes (milestone 1b-). Each workflow run
    // that hits an `agent` node will route through this runner, which
    // namespaces session keys under `workflow:{agent_id}` so workflow
    // sessions don't collide with human user sessions.
    #[cfg(feature = "workflow")]
    {
        workflow_engine.register_agent_runner(Arc::new(GatewayAgentRunner::new(
            board_moderator_loop.clone(),
        )));
        info!("[Gateway] Workflow agent runner registered");

        // Wire DataStore into workflow engine so llm/question_classifier/parameter_extractor
        // node executors record a RequestLog per LLM call. Agent nodes are already
        // tracked via the agent_loop's own data_store wiring.
        if let Some(ref ds) = data_store {
            workflow_engine.set_usage_store(ds.clone());
            info!("[Gateway] Workflow usage store wired");
        }

        // automations 工具事件触发泵——注册表加载进进程
        // 缓存（WSAPI automations.set/remove 同进程热刷新），泵订阅 agent
        // 事件广播，ToolStarted 匹配 pattern → 冷却闸 → fire-and-forget
        // start_async 起跑 workflow（防自我循环：workflow:* 会话事件跳过）。
        // manager 级一次性任务，不随 agent 重启泄；加载失败 warn 不炸启动
        // （坏注册表不该绑架 gateway）。
        {
            let ws_root = common::workspace_path(&home);
            match nemesis_web::handlers::automations::load_and_cache(&ws_root) {
                Ok(n) => info!("[Gateway] automations: {n} trigger(s) loaded"),
                Err(e) => {
                    tracing::warn!("[Gateway] automations registry load failed: {e}")
                }
            }
            if let Some(ref tx) = shared_resources.agent_event_tx {
                nemesis_web::handlers::automations::spawn_event_pump(
                    tx.subscribe(),
                    workflow_engine.clone(),
                );
                info!("[Gateway] automations event pump started");
            }
        }
    }

    Ok(AgentWiring {
        shared_resources,
        agent_loop,
        agent_event_rx,
        security_plugin,
        plugin_gate,
        initial_tool_count,
    })
}

// ---------------------------------------------------------------------------
// browser prefs 读取（BUG-20261116-044）
// ---------------------------------------------------------------------------

/// 从 config.json 文本解析 `browser` 段进 prefs（段缺席/解析失败 = 默认值
/// 原样保留）。纯函数，`load_browser_prefs` 的解析半边。
#[cfg(feature = "browser")]
fn parse_browser_prefs(text: &str) -> nemesis_browser::BrowserPrefs {
    let mut prefs = nemesis_browser::BrowserPrefs::default();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(text)
        && let Some(seg) = v.get("browser")
    {
        if let Some(k) = seg.get("kind").and_then(|k| k.as_str()) {
            prefs.kind = k.to_string();
        }
        if let Some(e) = seg.get("executable").and_then(|e| e.as_str()) {
            prefs.executable = e.to_string();
        }
    }
    prefs
}

/// 读 config.json 并解析 browser 段（读失败/解析失败/段缺席 = 全默认）。
///
/// 读盘必须走 `fsutil::read_config_string` 剥 BOM——记事本保存的
/// config.json 裸读会 parse 失败 → 用户 browser 配置被静默忽略
/// （BUG-20261116-044；与 cache_warmer/config_watch/user_profile 等
/// 全部 config.json 读取点同源纪律）。
#[cfg(feature = "browser")]
fn load_browser_prefs(config_path: &std::path::Path) -> nemesis_browser::BrowserPrefs {
    nemesis_utils::fsutil::read_config_string(config_path)
        .map(|text| parse_browser_prefs(&text))
        .unwrap_or_default()
}

#[cfg(all(test, feature = "browser"))]
mod tests;
