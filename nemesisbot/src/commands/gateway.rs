//! Gateway command - start the NemesisBot gateway server.
//!
//! Mirrors Go CmdGateway:
//! 1. Check config file exists
//! 2. Check home directory exists
//! 3. Load configuration
//! 4. Initialize logger from config
//! 5. Write PID file
//! 6. Create MessageBus
//! 7. Create LLM Provider via factory
//! 8. Create AgentLoop with bus integration
//! 9. Create WebServer with bus
//! 10. Create HealthServer
//! 11. Create HeartbeatService
//! 12. Start all services
//! 13. Print gateway banner
//! 14. Wait for shutdown signal
//! 15. Graceful shutdown

use anyhow::Result;

// 仅测试消费的再导出（Phase A 先例）：姊妹 tests.rs 经 `use super:*` 取用，
// 后 run() 骨架不再直接用 Arc。批 0 编译裁剪：唯一消费面（SecurityPlugin
// 构造族测试）在 security 门后。
#[cfg(all(test, feature = "security"))]
use std::sync::Arc;

// （devtool-upgrade）：apply_security_layer_switches /
// load_security_rules / load_scanner_full_config 与 Step 9b 装配块整体迁往
// `crate::security::security_setup`（统一定义，headless `run` 共用）。

// ---------------------------------------------------------------------------
// Phase A 顶层装配件拆解（gateway god-object 计划）：按职责迁入
// gateway/ 子模块；此处 cfg 门与原定义一致的 `pub(crate) use` 再导出保持
// `gateway:` 消费面不变——run() 主体与姊妹测试的 `use super:*` 按原名
// 解析，外部两处引用（main.rs run / agent_factory GatewayMemoryGate）不动。
// 仅 use/可见性调整：跨模块消费项 pub(crate) 化（结构体字面量构造的字段
// 随之），仅测试消费的再导出挂 cfg(test)。
//
// Phase B run() 相位化（计划）：起 Steps 1–9b 收敛为
// GatewayCtx::assemble（gateway/ctx.rs），下游相位按 PR 逐个提取为独立 fn
// + 产物 struct；run() 终态为编排骨架（<600 行），Step 编号注释保留。
// ---------------------------------------------------------------------------

mod agent_build;
mod autopilot;
mod bridges;
mod cluster_init;
mod cluster_support;
mod ctx;
mod display;
#[cfg(feature = "memory")]
mod dreaming_job;
mod migrate;
// resolve_inject_chat_id（注入面出站键单一真相源）被 goals 引擎跨模块
// 消费——pub(crate)。
pub(crate) mod post_agent;
mod relay;
mod runtime;
mod services;
// 终态令牌/等待点 helper 被五常驻循环（logs_sweeper / session_group_
// sweeper / notify / board_bus / profile_service）跨模块消费——pub(crate)。
pub(crate) mod shutdown;
mod web_init;
// 终态令牌等待点 helper 回归锁（BUG-20261115-023）。
#[cfg(test)]
mod shutdown_tests;

pub(crate) use self::agent_build::{AgentWiring, init_agent};
#[cfg(feature = "board")]
pub(crate) use self::autopilot::fire_board_autopilot;
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) use self::autopilot::sweep_dispatch_timeouts;
#[cfg(all(test, feature = "desktop", feature = "security"))]
pub(crate) use self::bridges::ApprovalPopupAdapter;
#[cfg(all(feature = "cluster", feature = "forge"))]
pub(crate) use self::bridges::ClusterForgeBridgeAdapter;
#[cfg(feature = "workflow")]
pub(crate) use self::bridges::GatewayAgentRunner;
#[cfg(feature = "security")]
pub(crate) use self::bridges::GatewayLlmJudge;
#[cfg(all(feature = "memory", feature = "security"))]
pub(crate) use self::bridges::GatewayMemoryGate;
#[cfg(feature = "security")]
pub(crate) use self::bridges::GatewaySkillsInstallGate;
// W5 #50 批 2（2026-12-06）类目化：出侧语义审查器装配单一归宿
//（attach_output_reviewer，五入口工厂同源调用）；GatewayOutputReviewer
// 结构体不再跨模块构造（只在 bridges 内），re-export 摘除。
#[cfg(all(feature = "security", feature = "compliance"))]
pub(crate) use self::bridges::attach_output_reviewer;
#[cfg(all(test, feature = "desktop", feature = "security"))]
pub(crate) use self::bridges::plugin_ui_library_exists;
#[cfg(feature = "cluster")]
pub(crate) use self::bridges::{BusToClusterAdapter, ClusterResultPersisterAdapter};
pub(crate) use self::cluster_init::{ClusterWiring, init_cluster};
#[cfg(any(feature = "cluster", test))]
pub(crate) use self::cluster_support::parse_host_port;
#[cfg(all(feature = "cluster", not(feature = "security")))]
pub(crate) use self::cluster_support::record_branch_delivery;
#[cfg(all(feature = "cluster", feature = "security"))]
pub(crate) use self::cluster_support::record_branch_delivery_audited;
#[cfg(feature = "cluster")]
pub(crate) use self::cluster_support::record_cluster_usage;
pub(crate) use self::ctx::GatewayCtx;
#[cfg(all(test, feature = "board", feature = "cluster"))]
pub(crate) use self::display::select_advertised_lan_ip;
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) use self::display::{advertise_host_for, select_lan_ip_for_advertisement};
pub(crate) use self::display::{
    health_bind_and_display_hosts, print_agent_startup_info, print_gateway_banner,
    web_bind_and_display_hosts,
};
#[cfg(all(feature = "desktop", not(target_os = "android")))]
pub(crate) use self::display::{open_browser, open_plugin_window};
#[cfg(feature = "workflow")]
pub(crate) use self::migrate::migrate_legacy_workflow_dir;
pub(crate) use self::post_agent::init_post_agent;
pub(crate) use self::relay::run_relay;
pub(crate) use self::runtime::{RuntimeHandoff, run_runtime};
pub(crate) use self::services::{ClusterHandoff, init_services};
#[cfg(test)]
pub(crate) use self::shutdown::SHUTDOWN_REQUESTED;
#[cfg(test)]
pub(crate) use self::shutdown::is_shutdown_requested;
#[cfg(not(target_os = "android"))]
pub(crate) use self::shutdown::trigger_global_shutdown;
pub(crate) use self::web_init::{WebWiring, init_web};
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) use nemesis_web::handlers::board::write_back_board_dispatch;

#[cfg(test)]
mod tests;

/// 补测批：gateway 活动场景组（live 双节点/心跳/审批/工作流，见模块头注释）。
/// 整文件 Windows 形态（11/11 live 场景走 Windows CLI 进程边界），随测试一并门控。
/// `pub(crate)` 仅为姊妹模块 scenario_tests 复用互斥闸与启动夹具。
#[cfg(all(test, windows))]
pub(crate) mod r9_live_tests;

/// 场景级真机 E2E（多会话并行清账批）：起真 gateway 子进程 +
/// 可控延时 mock LLM，经持久 WS 连接逐条复现四联 BUG 的原始场景并断言修复
/// 生效（跨会话并行 / 同会话排队不丢 / Reject 忙弹回留痕 / 绑定注册表全
/// 生命周期）。同样 Windows 进程边界形态，与组同门控。
#[cfg(all(test, windows))]
mod scenario_tests;

/// 插件 UI 面板 + flow 剧本全链真机 E2E（样板工程批）：
/// 手搓 mock connector 服务 + CLI 装配漏斗 + ui.registry 锚点 + 六步剧本（双人工闸 +
/// publish 诚实缺口）+ guest 血肉面，经 plugins.ui.invoke 全串透传宿主 flow
/// 引擎逐段断言。零 LLM 链（模型指死端口），Windows 进程边界形态，与组
/// 同门控同互斥闸。
#[cfg(all(test, windows))]
mod flow_live_tests;

// -------------------------------------------------------------------------
// 旧模板值一次性迁移（用户报告「长任务 20 轮突然暂停」）
// -------------------------------------------------------------------------

/// INIT 模板（继承自 OpenClaw 迁移）在 `agents.defaults` 写死
/// `max_tool_iterations: 20`；onboard 复制模板且**不覆盖已有文件**——老实例
/// 永远带着 20，长任务 20 轮即暂停（模板后来改 0 不限、typed serde default
/// 100，都只帮到新实例/缺键实例，部署态无人为其升级）。此处做一次性文件
/// 迁移：**精确匹配旧缺省值指纹**（非用户自选值）→ 改写 0（不限，对齐
/// 现行模板意图）+ WARN 留痕；其他任何值（用户自选）不碰。
///
/// 指纹集 `{20, 100}`（BUG-20261125-045 横向排查扩项）：
/// - `20` = 早期 onboard 模板值（模板历史 `git log -S` 考证：20 → 0，
///   从未有 100）；
/// - `100` = 旧 OpenClaw 迁移骨架（nemesis-migrate convert_config）遗留——
///   typed serde default 100 时代不落盘，模板也从未是 100，config.json 里
///   显式 100 的唯一生产来源就是修复前的迁移骨架（BUG 形态产物，非用户
///   自选）。迁移器立论「部署态无人为其升级」对它同样成立。
///
/// 为什么改**文件**而非 typed 内存：AgentLoop 的轮顶预算每轮新鲜读 raw
/// config.json（热读，config_watch::current_max_tool_iterations），
/// 只改内存会立刻被热读盖回；落盘后热读/typed 双面一致（config.json 唯一
/// 真相源纪律）。失败（只读盘等）= 按原值运行 + WARN，不阻塞启动。
pub(crate) fn migrate_legacy_max_tool_iterations(config_file: &std::path::Path) {
    let Ok(content) = nemesis_utils::fsutil::read_config_string(config_file) else {
        return; // 无 config（onboard 前只跑 embedded 默认）——无事可迁
    };
    let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&content) else {
        return; // 解析失败交给 load_config 的错误路径，不在这里抢
    };
    let current = v
        .get("agents")
        .and_then(|a| a.get("defaults"))
        .and_then(|d| d.get("max_tool_iterations"))
        .and_then(|x| x.as_i64());
    if !matches!(current, Some(20) | Some(100)) {
        return;
    }
    v["agents"]["defaults"]["max_tool_iterations"] = serde_json::json!(0);
    let write = serde_json::to_string_pretty(&v)
        .map_err(|e| e.to_string())
        // 主 config.json 改写走统一原子写入——迁移虽一次性，但截断
        // 的主 config 是集群禁用级杀伤面（BUG-251 同源），不走裸 fs::write。
        .and_then(|s| {
            nemesis_utils::write_file_atomic(&config_file.to_string_lossy(), s.as_bytes(), 0o600)
        });
    match write {
        // eprintln 形态（BUG-20261215-012 横扫同族）：本迁移必须先于
        // GatewayCtx::assemble 读配置执行（见调用点注记），而 subscriber
        // 在 assemble 内部 init_logger_from_config 才安装——tracing::warn!
        // 在此窗口静默蒸发（同文件 webchat arm「WARN 同款 eprintln 形态」
        // 同纪律）。
        Ok(()) => eprintln!(
            "[gateway] WARN: [Config] 已迁移旧缺省值 agents.defaults.max_tool_iterations: {} → 0（不限）。\
             20=早期 onboard 模板遗留（长任务 20 轮即暂停，2026-10-19 用户报告）；\
             100=旧 OpenClaw 迁移骨架遗留（BUG-20261125-045）。\
             如确需限轮请手动改回。",
            current.unwrap_or_default()
        ),
        Err(e) => eprintln!(
            "[gateway] WARN: [Config] 旧缺省值迁移写盘失败（忽略，按原值 {} 运行）: {e}",
            current.unwrap_or_default()
        ),
    }
}

/// #2 安全分级（W2，2026-11-20）：装配期档位态势日志。三件事：
/// ① `security.level` 非法值响亮 WARN（`resolve_security_level_checked`
///    的 Some(raw) 臂——「以为 strict 实际 basic」的静默降级风险必须响）；
/// ② posture INFO 一行：档位 + 各档位联动键的生效形态（哪些来自档位
///    缺省、哪些被显式键覆盖）——strict 升级用户排查「为什么执行体隔离
///    没开」（模板/typed save 写下的显式 false 覆盖档位缺省）的直接答案；
/// ③ charter 未登记 WARN（standard+ 且登记缺口：文件缺席 / 损坏 /
///    purpose 未填写，判定见 `charter::registration_gap`——登记是建议面
///    不是闸门，只提醒不拦截）。
///
/// 读失败 = 按缺省档位 Basic 报告（与装配行为一致），不阻塞启动。
pub(crate) fn log_security_level_posture(home: &std::path::Path) {
    let raw = nemesis_utils::fsutil::read_config_string(crate::common::config_path(home))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    let (level, invalid) = nemesis_config::resolve_security_level_checked(raw.as_ref());
    if let Some(bad) = invalid {
        tracing::warn!(
            "[Security] security.level='{bad}' 不是合法档位（basic/standard/strict/off），按 basic 运行。\
             请修正 config.json（大小写不敏感）。"
        );
    }
    // 生效形态投影：显式键（键在场）标注 explicit，键缺席标注 tier-default。
    let key_bool = |path: &[&str]| -> Option<bool> {
        let mut cur = raw.as_ref();
        for step in path {
            cur = cur.and_then(|v| v.get(*step));
        }
        cur.and_then(|b| b.as_bool())
    };
    let rl_explicit = key_bool(&["security", "rate_limit", "enabled"]);
    let budget_sec = raw
        .as_ref()
        .and_then(|v| v.get("usage"))
        .and_then(|u| u.get("budget"));
    let daily_explicit = budget_sec
        .and_then(|b| b.get("daily_token_limit"))
        .is_some();
    let monthly_explicit = budget_sec
        .and_then(|b| b.get("monthly_token_limit"))
        .is_some();
    let budget_explicit = daily_explicit || monthly_explicit;
    let exec_explicit = key_bool(&["executor", "enabled"]);
    let rl_enabled = nemesis_config::resolve_rate_limit(raw.as_ref()).enabled;
    let budget = nemesis_config::resolve_usage_budget(raw.as_ref());
    let exec_enabled = nemesis_config::resolve_executor_enabled(raw.as_ref());
    let rl_src = if rl_explicit.is_none() {
        "tier-default"
    } else {
        "explicit"
    };
    let budget_src = if budget_explicit {
        "explicit"
    } else {
        "tier-default"
    };
    let exec_src = if exec_explicit.is_none() {
        "tier-default"
    } else {
        "explicit"
    };
    tracing::info!(
        security_level = ?level,
        rate_limit = rl_enabled,
        rate_limit_source = rl_src,
        daily_token_limit = budget.daily_token_limit,
        monthly_token_limit = budget.monthly_token_limit,
        budget_source = budget_src,
        executor_enabled = exec_enabled,
        executor_source = exec_src,
        default_chat_mode = level.default_chat_mode(),
        "[Security] 档位态势（#2 安全分级）：*_source 字段标注各联动键生效来源\
         （tier-default=按档位缺省，explicit=显式配置覆盖档位）"
    );
    if level.charter_required() {
        // BUG-20261219-016：缺口判定归 charter 模块（onboard 恒播种空种子，
        // 旧「文件缺席」谓词让走过 onboard 的未登记用户永不触发）。
        let workspace = crate::common::workspace_path(home);
        if let Some(gap) =
            nemesis_web::handlers::charter::registration_gap(&workspace.to_string_lossy())
        {
            // BUG-20261219-015：Dashboard 无 charter 编辑面（W1 报告已知边界），指路改 WSAPI/文件。
            tracing::warn!(
                "[Security] {:?} 档要求用途登记（agent_charter）但 {gap}：\
                 建议完成用途/场景/边界声明（WSAPI charter.set 或直接编辑该文件）。\
                 登记是建议面，不拦截启动。",
                level
            );
        }
    }
}

/// Run the gateway command.
pub async fn run(local: bool, relay: bool, quic_relay: bool, extra_args: &[String]) -> Result<()> {
    // macOS: acquire the tray-handoff channel guard first, so that ANY return
    // path from this function (early `?` errors, normal completion) closes the
    // channel and unblocks the main thread waiting for the tray. See
    // nemesis_desktop::main_thread_handoff. (process::exit paths terminate the
    // whole process, so they need no special handling here.)
    #[cfg(target_os = "macos")]
    let _tray_channel_guard = nemesis_desktop::main_thread_handoff::channel_guard();

    // BUG-20261203-003：受控重启旧进程退场等待必须先于工作区锁，防新进程撞旧进程活锁拒启。
    nemesis_web::selfupdate::wait_old_process_before_lock();

    // 同工作区单实例闸（BUG-20261126-123）：web bind 失败端口走查让第二个
    // gateway 进程对同一工作区静默双开（双 autopilot cron 同 tick 双建单 /
    // 双通道轮询同一外部 token / estop 分裂）。锁 = `<workspace>/.gateway.lock`
    // （create_new + 持有者 pid + 句柄存活到进程退出，陈锁按 pid 判活强抢，
    // 见 gateway_lock 模块头）。headless run/acp 与各 CLI 不取锁（CLI+gateway
    // 同工作区是受支持并发）；--relay / --quic-relay 纯中继不占工作区状态，
    // 同样不取。守卫生命期 = run() 全程；process::exit 路径由 OS 收回句柄 +
    // 下次 pid 判活兜底。取锁先于 selfupdate 收口与一切工作区写入。
    let _gateway_instance_lock = if relay || quic_relay {
        None
    } else {
        let home = crate::common::resolve_home(local);
        Some(
            crate::gateway_lock::acquire_workspace_lock(&crate::common::workspace_path(&home))
                .map_err(anyhow::Error::msg)?,
        )
    };

    // selfupdate：启动收口先于任何端口 bind——journal 未竟事务处置：
    // restarting 相位 commit 命中 = 上次切换成功收口；miss / staging 相位 =
    // .old 归位回滚。**不带 selfupdate feature 的构建也执行**：journal 清理
    // 是纯 fs 语义（ungated），feature 裁剪版也要能擦净上个全量版本留下的
    // staging 现场。启动身份（version + 短 commit + workspace）注入 WSAPI
    // 槽供 selfupdate.check/status 消费（空 commit = dev 构建，check 诚实
    // 报「当前版本未知」）。
    {
        let home = crate::common::resolve_home(local);
        // 旧模板值一次性迁移（见 fn 文档）——必须先于 GatewayCtx::assemble
        // 读配置：AgentLoop 的轮顶预算每轮新鲜读 raw config.json，
        // 迁移落盘后热读与 typed 装配双面一致。
        migrate_legacy_max_tool_iterations(&crate::common::config_path(&home));
        // #2 安全分级态势日志已迁 `GatewayCtx::assemble`（logger init 后，
        // BUG-20261215-012 横扫同族：subscriber 在 assemble 内部才安装，
        // 非法档位 WARN / posture INFO / charter WARN 三臂全在此窗口蒸发）。
        let ws_dir = crate::common::workspace_path(&home);
        // 子代理可见性：注册表落盘路径早期注入（幂等；
        // 必须先于 global() 首次物化——首个 spawn 闭包运行远晚于此）。
        nemesis_agent::subagent_registry::init(
            ws_dir
                .join("logs")
                .join("subagent_tasks")
                .join("tasks.json"),
        );
        // 独立代理配置 env 段注入（批B）已迁 `GatewayCtx::assemble`
        // Step 5a（ctx.rs）：必须晚于 logger 初始化（否则 tracing 事件蒸发）
        // 且早于一切 reqwest client 构造——两约束只在 assemble 内部同时成立。
        let recovery = nemesis_web::selfupdate::recover_on_boot(
            &ws_dir,
            crate::common::VERSION_INFO.git_commit,
        );
        // eprintln 形态（BUG-20261215-012 横扫同族）：本块含 subagent_registry
        // init 等「必须先于 assemble」约束项，不能整体后移进 subscriber 安装
        // 之后的窗口——tracing 事件在此静默蒸发，改用 webchat arm 同款
        // eprintln（同文件「WARN 同款 eprintln 形态」纪律）。
        if recovery.action != "none" {
            eprintln!(
                "[gateway] INFO: [Gateway] selfupdate boot recovery: {} ({})",
                recovery.action, recovery.detail
            );
        }
        // BUG-20261214-008：自更新收口回写 ARP DisplayVersion（原地 rename
        // dance 不动注册表——控制面板版本号停在装机时）。三重闸（卸载副本
        // 缺席 / ARP 键缺席 / 命中）在 sysint 侧；失败 warn 不阻塞启动。
        if recovery.action == "update_success" {
            let arp_res = std::env::current_exe().ok().and_then(|exe| {
                exe.parent().map(|dir| {
                    nemesis_sysint::sync_arp_version(dir, crate::common::VERSION_INFO.version)
                })
            });
            match arp_res {
                // eprintln 形态（BUG-20261215-012 横扫同族，见上块注记）。
                Some(Ok(true)) => eprintln!(
                    "[gateway] INFO: [Gateway] selfupdate: ARP DisplayVersion 已回写至 {}",
                    crate::common::VERSION_INFO.version
                ),
                Some(Ok(false)) => {}
                Some(Err(e)) => eprintln!(
                    "[gateway] WARN: [Gateway] selfupdate: ARP 版本回写失败（不阻塞）: {e:#}"
                ),
                None => {}
            }
        }
        nemesis_web::handlers::selfupdate::set_boot_identity(
            crate::common::VERSION_INFO.version,
            crate::common::VERSION_INFO.git_commit,
            &ws_dir,
        );
    }

    // webchat 进程内通道装配（M1.5 D3；2026-12-11 顺序根修）：arm 必须
    // 先于一切 provider 装配点——GatewayCtx::assemble 的 workflow/security
    // lane、init_agent 的主 provider、init_post_agent 的 SSE/persona lane
    // 都在本点之后创建 webchat 条目的 provider。此前 arm 落在
    // init_post_agent 尾部（agent 装配之后）→ 默认 webchat 模型启动即绑
    // NullProvider，每轮诚实报「未配置模型…启动时装配失败原因: webchat
    // 通道仅在 gateway 进程可用」。arm 本身零副作用（只读 config.toml 与
    // 适配器清单；浏览器懒 spawn）；纯中继模式无 chat 面，跳过。
    #[cfg(feature = "webchat")]
    if !relay && !quic_relay {
        // 本点早于 logger 初始化（tracing 事件会蒸发）——与上方陈旧锁
        // WARN 同款 eprintln 形态；ctx:488 的「Provider config validated」
        // 是装配面吃到的下游旁证。
        match crate::webchat::gateway::arm(&crate::common::resolve_home(local)) {
            Ok(()) => eprintln!("[gateway] webchat lane armed (pre-assembly)"),
            Err(e) => eprintln!("[gateway] WARN: webchat lane 未装配: {e}"),
        }
    }

    // Phase （计划）：Steps 1–9b（PB-0 bootstrap + PB-1 单例预装配）
    // 收敛为 GatewayCtx::assemble（gateway/ctx.rs）。`--relay` / `--quic-relay`
    // 纯中继早退在 assemble 内部处理（None → 直接 Ok 返回；run_relay /
    // run_relay_server 语义不变）；channel_guard（上方）仍护住 run() 全部
    // 早退路径。
    let Some(ctx) = GatewayCtx::assemble(local, relay, quic_relay, extra_args).await? else {
        return Ok(());
    };
    // plugin_resources 装载（附加资源 C-ABI 载体，首例 persona-catalog 快照）。
    // 缺席 = 静默（人格超市纯在线现状行为）；名册开关关 = DisabledBySwitch
    // （用户意志，纯在线）；在场拒载/ABI 不匹配 = 装载器内部已留痕
    // （WARN/ERROR），消费方按缺席诚实降级。幂等；此处晚于 logger 初始化
    // （装载留痕可见）。结果四变体均为可继续态，不 goto fail。
    crate::plugins::resources_plugin_loader::load_resources_plugin(
        &nemesis_path::workspace_config_dir(&crate::common::workspace_path(&ctx.home)),
    );
    // ctx 影子说明：– 各相位 fn 均自行从 ctx 克隆/借取所需字段（建
    // ctx 时的 16 无门影子已随相位迁移逐 PR 删除，收尾后根部不再持有
    // 任何 ctx 影子）；root 仅保留 wiring 产物局部名供下游调用传参。

    // Phase （计划）：PB-2 集群初始化（Step 9a）提取为 init_cluster
    //（gateway/cluster_init.rs）——参数表自 12 个上游变量缩到 ctx 单参；
    // 产物 ClusterWiring 只携带实测逃逸项（计划表列 cluster/task_list/
    // work_queue/persister 随 cluster_adapter_refs 四元组传递、node_id/
    // node_name 消费不出块，见该模块头注记）。 discovery Handle 捕获、
    // sweep 顺序、 占位→真身两段注册随块原样内聚。
    let cluster_wiring = init_cluster(&ctx).await?;
    // Phase （计划）：PB-3 Web/Channel 装配提取为 init_web
    //（gateway/web_init.rs）——依赖 ctx 三件（home/cfg/bus）+ cluster wiring
    // 二件（均在 cfg(cluster) 门内消费）。产物 WebWiring 七项供 PB-4–PB-7
    // 消费；channel_manager 以 Arc 随产物携出（BUG-20261119-194：
    // start_all 推迟到 init_services Step 14c——agent 订阅之后）。
    let web_wiring = init_web(&ctx, &cluster_wiring).await?;
    // wiring 影子重绑：web_server 移动推迟到 init_agent 之后（其以
    // &WebWiring 借读整体），其余 clone 保结构完整（起不再借 web）。
    // enabled_channels 不留影子：唯一消费者 PB-4 已迁入 init_agent（其内
    // 自行 clone），RuntimeHandoff 再 clone 移交 run_runtime（Step 21 横幅
    // 计数消费，BUG-20261114-049 起为横幅唯一取数源）。
    let web_bind_host = web_wiring.web_bind_host.clone();
    let web_display_host = web_wiring.web_display_host.clone();
    let web_port = web_wiring.web_port;
    let bridge_client_launch = web_wiring.bridge_client_launch.clone();

    // wiring 影子重绑：bridge_cluster_slot 原局部名沿用（PB-7 桥身份快照
    // 消费）；其余五件（should_start/worker inbox/estop 停车场/selfcheck
    // 表/refs 四元组）消费全在 init_post_agent 内，影子已 delete，
    // 结构体按值传入。
    #[cfg(feature = "cluster")]
    let bridge_cluster_slot = cluster_wiring.bridge_cluster_slot.clone();
    // BUG-20261229-018：健康面绑定翻译信号——cluster_wiring 按值移入
    // init_post_agent 前先取值，双臂消费在 init_services 调用点。
    #[cfg(feature = "cluster")]
    let cluster_should_start = cluster_wiring.cluster_should_start;

    // Phase （计划）：PB-4 Agent 构建（Step 9b/9d + LSP/事件通道/
    // 后台注册表 + SharedResources + AgentLoop + workflow 桥）提取为
    // init_agent（gateway/agent_build.rs）——全引用签名（&ctx/&web/&cluster：
    // wiring 结构体须完整存活到按值消费），产物 AgentWiring 五项。
    let agent_wiring = init_agent(&ctx, &web_wiring, &cluster_wiring).await?;
    // AgentWiring 影子重绑：Arc 家族 clone 保结构体完整（按值传入，
    // 部分移动后不可整体消费），克隆共享同一对象语义不变；security_plugin
    // 下游仅两处 cfg(security) 消费（审批装配 + scanner 停机），随门收放；
    // agent_event_rx 影子删除（唯一消费 set_agent_event_rx 在
    // init_post_agent 内）；initial_tool_count Copy 直读。
    let shared_resources = agent_wiring.shared_resources.clone();
    let agent_loop = agent_wiring.agent_loop.clone();
    let initial_tool_count = agent_wiring.initial_tool_count;
    #[cfg(feature = "security")]
    let security_plugin = agent_wiring.security_plugin.clone();
    // 插件安装审批晚绑槽（run_runtime 审批块 bind 真身）。
    #[cfg(feature = "plugins-wasm")]
    let plugin_gate = agent_wiring.plugin_gate.clone();
    // 渠道下载的 SSRF 闸回填（skins 与 wasm-devkit 下载共用
    // handlers::release_fetch 单一管线）：init_web 早于本点，故走静态槽——
    // Guard Clone 共享 inner，闸配置热更新对下载路径同效。None（security
    // 关/ssrf 层关）= 下载直通闸。cfg 覆盖两个消费方任一在场的构建。
    #[cfg(all(feature = "security", any(feature = "skins", feature = "plugins-wasm")))]
    nemesis_web::handlers::release_fetch::set_ssrf_guard(
        security_plugin
            .as_ref()
            .and_then(|p| p.ssrf_guard().cloned()),
    );
    // workflow http 节点 SSRF 闸（同族接线）：url 支持
    // {{var}} 运行时注入 + 此前默认自动跟随重定向，威胁面与 web_fetch 同级。
    // Guard Clone 共享 inner，闸配置热更新对节点执行同效；None（workflow 开
    // + security 关 / ssrf 层关）= 无闸直通，重定向纪律仍生效。
    #[cfg(all(feature = "security", feature = "workflow"))]
    nemesis_workflow::nodes::set_http_ssrf_guard(
        security_plugin
            .as_ref()
            .and_then(|p| p.ssrf_guard().cloned()),
    );
    // web_server &mut 绑定恢复——推迟到本点：init_agent 以 &WebWiring 借读
    // 整体（board_event_hub），部分移动后不可再整体借用。
    let mut web_server = web_wiring.web_server;

    // 技能装前审批门注入。security 门内装配——无 security
    // feature 的构建无审批面，AppState 槽保持 None（= AlwaysAllow 语义）。
    // `skills.install_approval`（默认 true）= false 时跳过注入（用户显式关
    // 卡）。真身 WebApprovalManager 尚未存在（run_runtime 审批块才建），这里
    // 放 OnceLock 晚绑槽（LateWebSkillsGate），槽 Arc 经 RuntimeHandoff 交给
    // run_runtime 审批块 bind。
    #[cfg(feature = "security")]
    let skills_install_gate = if ctx.cfg.skills.as_ref().is_none_or(|s| s.install_approval) {
        let gate = std::sync::Arc::new(crate::approval::web_approval::LateWebSkillsGate::new(300));
        web_server.set_skills_install_gate(gate.clone());
        // 同一门填进 SharedResources 共享槽——agent 的
        // `install_skill` 工具经此走审批（旧形态工具面绕过全漏斗，
        // 是 web/CLI 之外的唯一旁路）。槽 Arc 早于 loop 构建，晚填可见。
        *shared_resources.skills_install_gate_slot.write() = Some(gate.clone());
        Some(gate)
    } else {
        tracing::info!(
            "[Gateway] skills install approval disabled (skills.install_approval=false)"
        );
        None
    };

    // Phase （计划）：PB-5 Agent→Web 注入族（Swarm 主持人桥/能力
    // 注入/ClusterServiceAdapter 构建/AgentLoopServiceAdapter/项目常驻 loop/
    // set_* 注入链/board 服务/cluster 服务）提取为 init_post_agent
    //（gateway/post_agent.rs）——ctx 引用 + &mut web_server + web_bind_host/
    // web_port 按值 + AgentWiring/ClusterWiring 按值消费（agent_event_rx
    // move、refs 四元组/worker inbox take 均原地耗尽）；产物 PostAgentWiring
    // 四项（agent_adapter/projects_manager 无门 + cluster_adapter/
    // cluster_arc_ref @cluster）。该 cluster_adapter None 前向声明随其
    // 构建段迁入。
    let post_wiring = init_post_agent(
        &ctx,
        &mut web_server,
        web_bind_host.clone(),
        web_port,
        agent_wiring,
        cluster_wiring,
    )
    .await?;
    // PostAgentWiring 影子重绑：门随下游消费面（cluster 二件下游均在
    // cfg(cluster) 门内消费；cluster_adapter 根部无 take——Step 24 take 已
    // 随迁入 run_runtime，按值移交 RuntimeHandoff）。
    let agent_adapter = post_wiring.agent_adapter;
    let projects_manager = post_wiring.projects_manager;
    #[cfg(feature = "cluster")]
    let cluster_adapter = post_wiring.cluster_adapter;
    #[cfg(feature = "cluster")]
    let cluster_arc_ref = post_wiring.cluster_arc_ref;

    // （BUG-20261223-032）snooze/A3 sweeper 装配块：位于 init_post_agent
    // 之后、init_services（Step 14c 起 channels）之前——此刻三臂 bridge
    // 已装、loop 已活（reinject 通道有界缓冲，空载必成功），而通道/web/
    // cron 三个 Instruction 流量源全部未启动。块尾一次性 A3 孤儿 hydrate
    // 严格先于一切 admission 突变：原位在 run_runtime Step 18 cron arm
    // 之后 1200 行 + sweeper 首个工作拍 spawn+10s，窗口内 enqueue 镜像
    // 全量覆写 / notice stash 写空删除会吞掉未 hydrate 的崩溃残留行，
    // 破坏「不丢为优先不变量」。
    // （2026-10-18 snooze） 暂停会话到期唤醒 sweeper（每 10s 扫 meta
    // sidecar；到期摘标记 + 注入恢复 system 行 + 事件广播）。
    // （2026-11-03 snooze 排队） 装配重放 hook——摘标记后把 `.pending`
    // sidecar 里的暂停期消息逐条注入该会话归属 loop。三臂解析与 web
    // resolve_session_loop 同序（agents → projects → 主槽；直接取 bridge
    // getter 免造 RequestContext）。注入走 loop 私有入站通道
    // （inject_inbound）而非 bus.publish_inbound——bus 广播会 re-match
    // workflow message-triggers（drain 重注入同纪律）。主槽臂每次调用
    // agent_adapter.current() 现取——agent 重启后解析到最新 loop（捕获
    // 一次性 Arc 会把重放注射进已关闭的旧通道，自愈链断裂）。
    {
        let agent_adapter_for_replay = std::sync::Arc::clone(&agent_adapter);
        nemesis_web::handlers::sessions::set_snooze_replay_hook(Some(std::sync::Arc::new(
            move |session_key: &str| -> usize {
                let loop_arc: Option<std::sync::Arc<nemesis_agent::r#loop::AgentLoop>> =
                    if let Some(agent_id) =
                        nemesis_web::handlers::agents::agent_owner_of(session_key)
                    {
                        nemesis_web::handlers::agents::agents_bridge()
                            .and_then(|b| b.loop_for_agent(&agent_id).ok())
                    } else {
                        match nemesis_web::handlers::projects::projects_bridge() {
                            Some(b) => match b.owner_of(session_key) {
                                Ok(Some(pid)) => b.loop_for_session(&pid),
                                Ok(None) => agent_adapter_for_replay.current(),
                                // BUG-20261224-002：归属读不出 ≠ 无绑定——
                                // 0 = 本轮不投，sweeper 写回侧车下轮重试
                                //（不静默投主 loop = 工作区边界错位）。
                                Err(e) => {
                                    tracing::warn!(
                                        "[sessions] snooze 重放归属暂不可判，本轮跳过：{e}"
                                    );
                                    return 0;
                                }
                            },
                            None => agent_adapter_for_replay.current(),
                        }
                    };
                let Some(loop_arc) = loop_arc else {
                    return 0; // 停机窗口：pending 落盘保留，sweeper 下轮重试
                };
                let msgs = nemesis_agent::chat_log::take_session_pending(session_key);
                // BUG-20261127-030：前缀投递统一走 inject_in_prefix_order
                //（遇败即断）——写回余量 msgs[delivered..] 与 A3 两臂同源
                // 同语义（原 inline 循环 break 语义等价，收编单一真相源）。
                let delivered =
                    nemesis_web::handlers::sessions::inject_in_prefix_order(&msgs, |m| {
                        loop_arc.inject_inbound(m.clone())
                    });
                if delivered < msgs.len() {
                    // 通道满/关闭（停机窗口）：余量写回 pending（不丢
                    // 失），已投数返回——sweeper 下轮重试。
                    for back in &msgs[delivered..] {
                        if let Err(e) =
                            nemesis_agent::chat_log::append_session_pending(session_key, back)
                        {
                            tracing::warn!("[sessions] snooze 重放余量写回失败（诚实降级）: {e}");
                        }
                    }
                }
                delivered
            },
        )));
        nemesis_web::handlers::sessions::spawn_snooze_sweeper(
            crate::commands::gateway::shutdown::terminal_cancel_token().clone(),
        );
        tracing::info!("[Gateway] snooze sweeper started (10s interval, replay hook armed)");

        // A3（msg_class 单轨 §10-8，2026-11-21 拍板）：指令队列/通告 stash
        // 滞留补投 hook—— sweeper take-first 后把 hydrate 出的消息经同款
        // 三臂解析注入归属 loop；失败余量由 sweeper 写回侧车（本 hook 只
        // 报 delivered 数，不碰盘——take/写回都在 sweeper 侧，职责单点）。
        // inject_inbound 同上：bus 广播会 re-match workflow triggers，不走。
        let agent_adapter_for_a3 = std::sync::Arc::clone(&agent_adapter);
        nemesis_web::handlers::sessions::set_persisted_replay_hook(Some(std::sync::Arc::new(
            move |session_key: &str, msgs: Vec<nemesis_types::channel::InboundMessage>| -> usize {
                let loop_arc: Option<std::sync::Arc<nemesis_agent::r#loop::AgentLoop>> =
                    if let Some(agent_id) =
                        nemesis_web::handlers::agents::agent_owner_of(session_key)
                    {
                        nemesis_web::handlers::agents::agents_bridge()
                            .and_then(|b| b.loop_for_agent(&agent_id).ok())
                    } else {
                        match nemesis_web::handlers::projects::projects_bridge() {
                            Some(b) => match b.owner_of(session_key) {
                                Ok(Some(pid)) => b.loop_for_session(&pid),
                                Ok(None) => agent_adapter_for_a3.current(),
                                // BUG-20261224-002：归属读不出 ≠ 无绑定——
                                // 0 = 本轮不投，sweeper 写回侧车下轮重试。
                                Err(e) => {
                                    tracing::warn!("[sessions] A3 补投归属暂不可判，本轮跳过：{e}");
                                    return 0;
                                }
                            },
                            None => agent_adapter_for_a3.current(),
                        }
                    };
                let Some(loop_arc) = loop_arc else {
                    return 0; // 停机窗口：sweeper 写回侧车，下轮重试
                };
                // BUG-20261127-030：filter-continue 返回「成功条数」非前缀
                // 长度——部分失败窗口（首条撞满、并发消费腾位后续成功）会
                // 丢首条 + 重复后续（sweeper 按前缀切片写回余量）。统一走
                // 前缀投递内核（遇败即断，余量下轮重试）。
                nemesis_web::handlers::sessions::inject_in_prefix_order(&msgs, |m| {
                    loop_arc.inject_inbound(m.clone())
                })
            },
        )));
        tracing::info!("[Gateway] A3 persisted replay hook armed (iqueue + notices hydrate)");

        // BUG-20261202-032：A3 活阴影探针——持有区握有镜像对应活条目
        // （Instruction 排队行/通告 stash 非空）的会话，侧车是活写穿镜像
        // 非孤儿，sweeper 必须跳过 take（否则 busy 闸重持有 → 每 10s
        // sweep 指数级复制）。三臂 loop 解析与 replay hook 同源；loop
        // 缺席 = false（孤儿臂照常 hydrate）。
        let agent_adapter_for_probe = std::sync::Arc::clone(&agent_adapter);
        nemesis_web::handlers::sessions::set_persisted_hold_probe(Some(std::sync::Arc::new(
            move |session_key: &str| -> bool {
                let loop_arc: Option<std::sync::Arc<nemesis_agent::r#loop::AgentLoop>> =
                    if let Some(agent_id) =
                        nemesis_web::handlers::agents::agent_owner_of(session_key)
                    {
                        nemesis_web::handlers::agents::agents_bridge()
                            .and_then(|b| b.loop_for_agent(&agent_id).ok())
                    } else {
                        match nemesis_web::handlers::projects::projects_bridge() {
                            Some(b) => match b.owner_of(session_key) {
                                Ok(Some(pid)) => b.loop_for_session(&pid),
                                Ok(None) => agent_adapter_for_probe.current(),
                                // BUG-20261224-002：归属读不出 ≠ 无绑定——
                                // false = 孤儿臂照常 hydrate（与 loop 缺席
                                // 同向；持有态误判会造成 sweep 指数复制，
                                // 宁可漏判不可误跳）。
                                Err(e) => {
                                    tracing::warn!(
                                        "[sessions] A3 hold 探针归属暂不可判，按孤儿臂处理：{e}"
                                    );
                                    return false;
                                }
                            },
                            None => agent_adapter_for_probe.current(),
                        }
                    };
                loop_arc.is_some_and(|l| l.inbox_holds_persisted(session_key))
            },
        )));

        // BUG-20261223-032：A3 重启 hydrate 抢跑——此刻零流量源（通道
        // 未起/web 未 bind/cron 未 arm），孤儿侧车行先于任何 admission
        // 突变被收走注入；sweeper +10s 首拍退居稳态兜底。
        nemesis_web::handlers::sessions::drain_orphan_a3_once();
        tracing::info!("[Gateway] A3 startup hydrate swept (pre channels/cron)");
    }

    // Phase （计划）：PB-6 服务族（Step 11–17：HealthServer 构建/
    // HeartbeatService 装配/设备监控/ServiceManager+基础服务/board autopilot
    // 启动同步/cron 装配与调度器/Agent 启动信息/WebServer 启动+real_port
    // 等待+资产基址落槽与 30s 自愈/网关状态落盘/反向桥客户端 spawn）提取为
    // init_services（gateway/services.rs）——web_server 按可变值（Step 16
    // set_internal_cmd_tx 需 &mut，Step 17 spawn 移入 web 任务，run() 此后
    // 仅持 web_handle 句柄）+ web_bind_host/web_port/bridge_client_launch/
    // initial_tool_count 按值（下游零消费）+ cluster_starts（健康面绑定
    // 翻译信号，BUG-20261229-018）+ agent_adapter/web_display_host
    // 克隆（Step 18/19/24 仍消费原对象；agent_loop 非本块消费不入参）
    // + channel_manager 克隆（BUG-20261119-194：Step 14c 延迟 start_all）
    // + cluster 三件经 ClusterHandoff（无门结构体+@cluster
    // 门控字段——调用点不支持逐参 cfg 属性，ClusterWiring 同款先例）；
    // 产物 ServicesWiring 五项（health_server @health，其余无门）——
    // internal_cmd_rx（web 内部命令接收端，Step 19 泵消费）实测逃逸本块
    // 随产物携出；dispatch_handle 注释死码不进产物。
    #[cfg(feature = "cluster")]
    let cluster_handoff = ClusterHandoff {
        bridge_cluster_slot: bridge_cluster_slot.clone(),
        cluster_adapter: cluster_adapter.clone(),
        cluster_arc_ref: cluster_arc_ref.clone(),
    };
    #[cfg(not(feature = "cluster"))]
    let cluster_handoff = ClusterHandoff {};
    // 健康面绑定翻译信号（BUG-20261229-018）：集群启动形态=bind_all
    // 臂，其余（含 @not(cluster) 构建）= 单机回环臂，与 init_web 的
    // web_cluster_starts 同源同款双臂。
    #[cfg(feature = "cluster")]
    let cluster_starts = cluster_should_start;
    #[cfg(not(feature = "cluster"))]
    let cluster_starts = false;
    let services_wiring = init_services(
        &ctx,
        web_server,
        web_bind_host,
        web_display_host.clone(),
        web_port,
        bridge_client_launch,
        agent_adapter.clone(),
        // BUG-20261119-194：通道管理器句柄——start_all 在 Step 14c
        // （agent 订阅之后）执行，不再于 init_web 内即时启动。
        web_wiring.channel_manager.clone(),
        initial_tool_count,
        cluster_starts,
        cluster_handoff,
    )
    .await?;
    // ServicesWiring 影子重绑：门随下游消费面（health_server 唯一消费
    // set_ready 在 @health 门内；internal_cmd_rx 被 Step 19 泵 move）。
    #[cfg(feature = "health")]
    let health_server = services_wiring.health_server;
    let health_display_host = services_wiring.health_display_host;
    let svc_mgr = services_wiring.svc_mgr;
    let web_handle = services_wiring.web_handle;
    let web_session_manager = services_wiring.web_session_manager;
    let real_port = services_wiring.real_port;
    let internal_cmd_rx = services_wiring.internal_cmd_rx;

    // Phase （计划）：PB-8/PB-9 运行期与关停（Step 18–24：cron arm/
    // bot 服务/展示 URL/横幅/审批接线/question broker/内部命令泵/sweeper/
    // Ctrl+C/托盘/wait_for_shutdown/统一善后 teardown）提取为 run_runtime
    //（gateway/runtime.rs）——终相无产物，运行期对象全部按值移入
    //（agent_loop/agent_adapter/projects_manager/shared_resources/
    // web_display_host/real_port/svc_mgr/web_handle/internal_cmd_rx 无门）；
    // 门控三件经 RuntimeHandoff（字段双臂声明——AgentWiring.security_plugin
    // 同款，@not 臂空桩保全组合可构造）；ctx 侧五件克隆 + bridge_outbound_
    // handle 引用（仅 Step 24 abort）。run() 自此为编排骨架（相位
    // 调用 + 影子重绑，Step 编号注释随各相位体保留）。
    #[cfg(feature = "security")]
    let security_slot = security_plugin;
    #[cfg(not(feature = "security"))]
    let security_slot = None;
    // 技能装前审批门槽移交（注入本体见上方 `set_skills_install_gate`）。
    #[cfg(feature = "security")]
    let skills_gate_slot = skills_install_gate;
    #[cfg(not(feature = "security"))]
    let skills_gate_slot = ();
    // 插件安装审批门槽移交（gate 创建于 init_agent，installer 持有）。
    #[cfg(feature = "plugins-wasm")]
    let plugin_gate_slot = plugin_gate;
    #[cfg(not(feature = "plugins-wasm"))]
    let plugin_gate_slot = ();
    #[cfg(feature = "health")]
    let health_slot = health_server;
    #[cfg(not(feature = "health"))]
    let health_slot = ();
    #[cfg(feature = "cluster")]
    let cluster_slot = cluster_adapter;
    #[cfg(not(feature = "cluster"))]
    let cluster_slot = ();
    let runtime_handoff = RuntimeHandoff {
        security_plugin: security_slot,
        health_server: health_slot,
        // 健康面展示地址（BUG-20261229-018）：banner 行取数源。
        health_display_host,
        cluster_adapter: cluster_slot,
        skills_install_gate: skills_gate_slot,
        plugin_install_gate: plugin_gate_slot,
        enabled_channels: web_wiring.enabled_channels.clone(),
        web_session_manager: Some(web_session_manager),
    };
    run_runtime(
        &ctx,
        agent_loop,
        agent_adapter,
        projects_manager,
        shared_resources,
        web_display_host,
        real_port,
        svc_mgr,
        web_handle,
        internal_cmd_rx,
        runtime_handoff,
    )
    .await?;
    Ok(())
}
