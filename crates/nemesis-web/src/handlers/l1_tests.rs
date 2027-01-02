//! （devtool-upgrade）— WSAPI 命令注册表测试。
//!
//! 三件事：
//! 1. 结构不变量——注册模块清单（含 feature 门控模块，按 cfg 计入下限；
//!    security 门控带 scanner/editor/vault 三个附加模块）
//!    清单非空、模块内无重复、锚点命令在位；
//! 2. `system.commands` dispatch 链路（OnceLock 快照 → handler → JSON）；
//! 3. 文档生成——`wsapi-commands`（docs/ 是子模块，测试直接改写
//!    INFO/wsapi-commands.md 的工作树副本）；安全子集 dispatch 冒烟（只挑无参只读命令；
//!    依赖 agent loop 的命令断言其诚实报错路径）。
//! 4. 名单闸——CLAUDE.md 的 nemesis-web 全 feature 名单必须覆盖 Cargo.toml
//!    全部 feature（BUG-20261205-023）。
//!
//! ⚠️ 安全子集选择纪律：只 dispatch **无副作用**命令。history_reindex /
//! spill_cleanup / shop.refresh / estop.trigger 这类会动真实状态的一律不测。

use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext, WsRouter};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

// Harness（AppState 全量字面量——与 m5_session_usage_tests 同款双臂）

fn make_ctx(dir: &tempfile::TempDir, with_config: bool) -> RequestContext {
    if with_config {
        let config = nemesis_config::Config::default();
        std::fs::write(
            dir.path().join("config.json"),
            serde_json::to_string_pretty(&config).unwrap(),
        )
        .unwrap();
    }
    let ws = dir.path().to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.clone()),
        home: Some(ws.clone()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("m".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: None,
        memory_manager: None,
        forge: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster: None,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        #[cfg(feature = "workflow")]
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: Arc::new(()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    });
    RequestContext {
        session_id: "s".to_string(),
        chat_id: "c".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

/// 独立 router 跑 register_all → 快照（同时把进程级 OnceLock 发布出来，
/// 供 `system.commands` dispatch 测试用——内容幂等，先写胜出无害）。
fn build_registry() -> Vec<(String, Vec<&'static str>)> {
    let mut router = WsRouter::new();
    super::register_all(&mut router);
    router.commands_registry()
}

fn cmds_of<'a>(reg: &'a [(String, Vec<&'static str>)], module: &str) -> &'a [&'static str] {
    reg.iter()
        .find(|(m, _)| m == module)
        .map(|(_, c)| c.as_slice())
        .unwrap_or(&[])
}

/// 无 feature 闸的 33 个模块（register_all 的无条件注册段；
/// 含 projects，含 canvas，含 roles——角色目录
/// WSAPI 含 selfupdate——版本自切换通道；
/// 含 quic——QUIC 中继 WSAPI（与集群解耦，零 Cluster 类型依赖）；
/// 含 proxy——独立代理配置 config.proxy.json 读写面，
/// 含 subagents 与 background——后台进程实时输出。board
/// 随 `board` feature 门控——nemesis-board 转 optional，SQLite
/// 随它进出；connectors/paperbroker 随 `connectors` feature
/// 门控——nemesis-security（被 connectors 无条件依赖）随之进出；
/// assets/charter 2026-11-19 W1 批新增）。
const UNCONDITIONAL_MODULES: &[&str] = &[
    "system",
    "estop",
    "approval",
    "question",
    "chat",
    "config",
    "models",
    "channels",
    "identity",
    "tools",
    "skills",
    "mcp",
    "tasks",
    "coding",
    "hooks",
    "commands",
    "fs",
    "plugins",
    "logs",
    "agent",
    "persona",
    "sessions",
    "projects",
    "canvas",
    "roles",
    "selfupdate",
    "quic",
    "proxy",
    // 无条件注册但漏列（既有漂移，随本清单补齐）。
    "subagents",
    // 后台进程实时输出：background.list/output/kill/steer。
    "background",
    // 会话资源盘点聚合命令：session.resources（2026-11-17）。
    "session",
    // 资产盘点：assets.inventory/bom（W1 #11+#6–10 AI-BOM，2026-11-19）。
    "assets",
    // 用途登记：charter.get/set（W1 #1，2026-11-19）。
    "charter",
    // 知识库重定向（天工系统 v1）：knowledge.get/set（2026-11-26）。
    "knowledge",
    // 插件 UI 通用服务面（P0.6 漏列，随本清单补齐）。
    "plugins.ui",
    // 原生插件 UI 直调数据面（P0.7）：plugins.native.call/status/trust。
    "plugins.native",
];

// 结构不变量

#[test]
fn registry_all_modules_nonempty_no_dupes() {
    let reg = build_registry();
    // 33 个无条件模块必须全在；13 个 feature 门控模块按 cfg 计入下限。
    // （cfg! 的 feature 参数必须是字面量，无法循环展开——逐个列出。）
    let gated_on = [
        cfg!(feature = "cluster"),
        cfg!(feature = "voice"),
        cfg!(feature = "workflow"),
        cfg!(feature = "memory"),
        cfg!(feature = "security"), // 同时带 scanner，两个模块
        cfg!(feature = "sandbox"),
        cfg!(feature = "vm"), // 桌面级 VM 管理面
        cfg!(feature = "forge"),
        cfg!(feature = "skins"),
        cfg!(feature = "board"),      // nemesis-board 转 optional
        cfg!(feature = "connectors"), // 同时带 paperbroker，两个模块
        cfg!(feature = "ziwei"),      // 进下限清单（紫微管理面 feature 门控，此前漏列）
        cfg!(feature = "browser"),    // 浏览器接管管理面（2026-11-15 browser.* 八命令）
        cfg!(feature = "tiangong"),   // 天工知识库生成面（2026-12-03 计划 B2 六命令）
        cfg!(feature = "compliance"), // 投诉举报通道 feedback.* + 透明度 transparency.*（国标 6.4/6.2 批 3，2026-12-06）
    ];
    let expected_floor = UNCONDITIONAL_MODULES.len()
        + gated_on.iter().filter(|b| **b).count()
        // security 门控附加三模块:scanner + editor(Full Access 放行开关,
        // ) + vault(凭据 vault 管理面,)——security 模块
        // 本体已由 gated_on 的 security 项计入。
        + if cfg!(feature = "security") { 3 } else { 0 };
    assert!(
        reg.len() >= expected_floor,
        "registry modules {} < floor {expected_floor}: {:?}",
        reg.len(),
        reg.iter().map(|(m, _)| m).collect::<Vec<_>>()
    );
    for (module, cmds) in &reg {
        assert!(
            !cmds.is_empty(),
            "module {module} has empty commands() list"
        );
        let mut seen = std::collections::HashSet::new();
        for c in cmds {
            assert!(seen.insert(*c), "module {module} duplicates command {c}");
        }
    }
    for m in UNCONDITIONAL_MODULES {
        assert!(
            reg.iter().any(|(name, _)| name == m),
            "unconditional module {m} missing from registry"
        );
    }
}

#[test]
fn registry_anchor_commands_present() {
    let reg = build_registry();
    assert!(cmds_of(&reg, "system").contains(&"commands"));
    assert!(cmds_of(&reg, "system").contains(&"version"));
    // /：租约状态探针（无副作用命令，安全子集 dispatch 冒烟覆盖）。
    assert!(cmds_of(&reg, "system").contains(&"lease_status"));
    assert!(cmds_of(&reg, "estop").contains(&"trigger"));
    // canvas 关闭回执锚点。
    assert!(cmds_of(&reg, "canvas").contains(&"close"));
    assert!(cmds_of(&reg, "sessions").contains(&"rewind_to_message"));
    assert!(cmds_of(&reg, "sessions").contains(&"redo"));
    // 会话回收站：列表/恢复/单条清除/清空四命令锚点。
    assert!(cmds_of(&reg, "sessions").contains(&"trash_list"));
    assert!(cmds_of(&reg, "sessions").contains(&"trash_restore"));
    assert!(cmds_of(&reg, "sessions").contains(&"trash_purge"));
    assert!(cmds_of(&reg, "sessions").contains(&"trash_purge_all"));
    // 历史消息选择器（2027-01-02）：会话消息分页读 + 会话内检索两命令
    // 锚点。`history_search` 不设 feature 闸——history-search 关的构建
    // 照常注册、命令诚实报「未编译进本构建」（清单与行为面一致，不漂移）。
    assert!(cmds_of(&reg, "sessions").contains(&"messages"));
    assert!(cmds_of(&reg, "sessions").contains(&"history_search"));
    assert!(cmds_of(&reg, "logs").contains(&"history_search"));
    assert!(cmds_of(&reg, "projects").contains(&"create"));
    // 角色目录：roles.list + chat.spawn 锚点。
    assert!(cmds_of(&reg, "roles").contains(&"list"));
    assert!(cmds_of(&reg, "chat").contains(&"spawn"));
    // feature 门控模块锚点
    if cfg!(feature = "workflow") {
        let w = cmds_of(&reg, "workflow");
        // 19（对话生成前）+ capabilities/draft_list/draft_get/draft_apply/draft_discard
        assert_eq!(w.len(), 24);
        assert!(w.contains(&"set_chat_password"));
        // 对话生成：能力表 + 草稿面板五命令锚点
        assert!(w.contains(&"capabilities"));
        assert!(w.contains(&"draft_list"));
        assert!(w.contains(&"draft_get"));
        assert!(w.contains(&"draft_apply"));
        assert!(w.contains(&"draft_discard"));
    }
    if cfg!(feature = "voice") {
        // 本地模型框架：model_catalog + set_model 两命令入列。
        assert_eq!(cmds_of(&reg, "voice").len(), 41);
        assert!(cmds_of(&reg, "voice").contains(&"model_catalog"));
        assert!(cmds_of(&reg, "voice").contains(&"set_model"));
    }
    if cfg!(feature = "cluster") {
        assert!(cmds_of(&reg, "cluster").contains(&"node.update_identity"));
    }
    // QUIC 中继独立 WSAPI（与集群解耦）：quic.relay.* +
    // quic.registry.members 恒注册（零 Cluster 类型依赖），锚点在这里红。
    assert!(cmds_of(&reg, "quic").contains(&"relay.status"));
    assert!(cmds_of(&reg, "quic").contains(&"relay.config"));
    assert!(cmds_of(&reg, "quic").contains(&"registry.members"));
    // 独立代理配置：proxy.get/save 恒注册，锚点在这里红。
    assert!(cmds_of(&reg, "proxy").contains(&"get"));
    assert!(cmds_of(&reg, "proxy").contains(&"save"));
    // 知识库重定向（天工系统 v1）：knowledge.get/set 恒注册，锚点在这里红。
    assert!(cmds_of(&reg, "knowledge").contains(&"get"));
    assert!(cmds_of(&reg, "knowledge").contains(&"set"));
    // （机制加固）：评审重触发入口（模块内无条件注册，钩子
    // 未安装时诚实报错）。模块本体起随 board feature 门控。
    if cfg!(feature = "board") {
        assert!(cmds_of(&reg, "board").contains(&"review.retrigger"));
    }
    if cfg!(feature = "security") {
        assert!(cmds_of(&reg, "security").contains(&"config.get"));
        // off 档批（2026-12-02）：档位选择器 + 配置备份两命令对。
        assert!(cmds_of(&reg, "security").contains(&"level.get"));
        assert!(cmds_of(&reg, "security").contains(&"level.set"));
        assert!(cmds_of(&reg, "config").contains(&"export"));
        assert!(cmds_of(&reg, "config").contains(&"import"));
        // Full Access 编辑器放行开关。
        assert!(cmds_of(&reg, "editor").contains(&"get"));
        assert!(cmds_of(&reg, "editor").contains(&"set"));
        // 凭据 vault 管理面锚点。
        assert!(cmds_of(&reg, "vault").contains(&"list"));
        assert!(cmds_of(&reg, "vault").contains(&"set"));
        // 解锁测试命令。
        assert!(cmds_of(&reg, "vault").contains(&"unlock"));
    }
    // scanner 从 security 拆分（细粒度化）：handler 模块在
    // handlers/mod.rs 随 `scanner` feature 单独门控（security 只含本体+
    // editor+vault），锚点闸必须与 cfg 对齐——security-on/scanner-off 构建
    // 下模块缺席，挂在 security 闸里恒红（全量跑批）。
    if cfg!(feature = "scanner") {
        assert!(cmds_of(&reg, "scanner").contains(&"config.get"));
    }
    if cfg!(feature = "sandbox") {
        assert!(cmds_of(&reg, "sandbox").contains(&"commit"));
    }
    if cfg!(feature = "forge") {
        assert!(cmds_of(&reg, "forge").contains(&"reflect"));
    }
    if cfg!(feature = "memory") {
        assert!(cmds_of(&reg, "memory").contains(&"entries.search"));
    }
    // WASM 插件（插件体系复查 #12）：plugins 模块的 wasm.* 命令
    // 锚点——命令面随 feature 编译，清单漂移在这里红。
    if cfg!(feature = "plugins-wasm") {
        let p = cmds_of(&reg, "plugins");
        for anchor in [
            "wasm.list",
            "wasm.install",
            "wasm.enable",
            "wasm.disable",
            "wasm.uninstall",
            "wasm.config.get",
            "wasm.config.set",
            "wasm.logs",
            // 面板 LLM 总闸（决策 C）。
            "wasm.panel_llm.get",
            "wasm.panel_llm.set",
            "wasm.devkit_download",
            // 面板通道（面板扩展批）。
            "ui.registry",
            "ui.invoke",
        ] {
            assert!(
                p.contains(&anchor),
                "plugins module missing wasm anchor command {anchor}"
            );
        }
    }
    // 自配速 durable loop（项5）：loops 模块七命令锚点。
    if cfg!(feature = "loop") {
        for anchor in [
            "list", "get", "create", "update", "pause", "resume", "remove",
        ] {
            assert!(
                cmds_of(&reg, "loops").contains(&anchor),
                "loops module missing anchor command {anchor}"
            );
        }
    }
    // 目标（goals）管理面：八命令锚点。
    if cfg!(feature = "goals") {
        for anchor in [
            "list", "get", "create", "update", "enable", "disable", "delete", "evals",
        ] {
            assert!(
                cmds_of(&reg, "goals").contains(&anchor),
                "goals module missing anchor command {anchor}"
            );
        }
    }
    // 原生插件 UI 直调数据面（P0.7）：call/status/trust 三命令锚点。
    for anchor in ["call", "status", "trust"] {
        assert!(
            cmds_of(&reg, "plugins.native").contains(&anchor),
            "plugins.native module missing anchor command {anchor}"
        );
    }
    // 插件 UI 通用服务面（P0.6）：whoami 锚点（漏列补齐后的在位证据）。
    assert!(cmds_of(&reg, "plugins.ui").contains(&"whoami"));
}

// system.commands dispatch 链路

#[tokio::test]
async fn system_commands_returns_registry_via_dispatch() {
    let reg = build_registry();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir, false);
    let out = super::system::SystemHandler
        .handle_cmd("commands", None, &ctx)
        .await
        .expect("system.commands should succeed");
    let out = out.expect("system.commands returns payload");
    let modules = out["modules"].as_array().expect("modules array");
    assert_eq!(modules.len(), reg.len());
    let total_cmds = out["total_cmds"].as_u64().unwrap() as usize;
    let expected_total: usize = reg.iter().map(|(_, c)| c.len()).sum();
    assert_eq!(total_cmds, expected_total);
    // 注册表经 dispatch 可见 = OnceLock 发布链路通。
    assert!(
        total_cmds > 100,
        "suspiciously small registry: {total_cmds}"
    );
}

// 文档生成（wsapi-commands）

/// 刷新 wsapi-commands.md 的带全闸 feature 命令（SKIP 提示与生成物头部同源）。
const DOCS_GEN_CMD: &str = "cargo test -p nemesis-web --features \"compliance,board,connectors,cluster,\
workflow,memory,security,scanner,forge,voice,voice-capture,sandbox,skins,plugins-wasm,lsp,\
vm,ziwei,events,loop,goals,mail,browser,tiangong,webchat\" docs_generation";

#[test]
fn docs_generation_writes_wsapi_commands_md() {
    let reg = build_registry();
    // 生成前置闸（插件体系复查教训）：feature 不全的构建里
    // registry 缺 feature 门控模块，无条件重写会把完整文档冲成残表（真实
    // 发生：只带 plugins-wasm 跑本测试，37 模块被冲成 26）。缺任一已知
    // 门控模块（或 plugins 行缺 wasm 命令）= 诚实 SKIP 并注明，不写盘。
    // 门控模块（或 plugins 行缺 wasm 命令，或 coding 行缺 lsp 命令）= 诚实
    // SKIP 并注明，不写盘。board/connectors/paperbroker 起 feature
    // 门控（board/connectors 整包进出），coding 行的 lsp_* 随 `lsp` feature
    // 进出——三者缺一都会静默冲掉命令行（真实发生：只带 12 feature 不带 lsp
    // 跑，coding 3 命令被冲成 1）。ziwei 进闸（
    // 真实发生：不带 ziwei 重跑，紫微 23 命令整模块冲没且旧闸放行不 SKIP）。
    // security 模块在「带 security 不带 compliance」下仍非空但 W1-W6 增强
    // 段静默缩掉——代表命令 prompt_eval.list 核查兜住（批 0 编译裁剪）。
    const GATED_DOC_MODULES: &[&str] = &[
        "cluster",
        "outbox",
        "voice",
        "workflow",
        "memory",
        "security",
        "scanner",
        "sandbox",
        "vm",
        "forge",
        "skins",
        "board",
        "connectors",
        "paperbroker",
        "ziwei",
        "events",
        "loops",
        "goals",
        "mail",
        "browser",  // 浏览器接管管理面（不带 browser 重跑会把 browser.* 八命令整模块冲没）
        "profile", // 用户习惯画像（Forge 化重构后随 forge gate；不带会把 profile.* 九命令整模块冲没）
        "tiangong", // 天工知识库生成面（2026-12-03 计划 B2；不带会把 tiangong.* 六命令整模块冲没）
        "webchat", // web 通道管理面（M1.5 进程内通道批；不带会把 webchat.* 三命令整模块冲没）
        "feedback", // 投诉举报通道（国标 6.4 批 3；不带 compliance 会把 feedback.* 六命令整模块冲没）
        "transparency", // 服务透明度管理面（国标 6.2 批 3；不带 compliance 会把 transparency.* 两命令整模块冲没）
    ];
    let missing_module = GATED_DOC_MODULES
        .iter()
        .find(|m| cmds_of(&reg, m).is_empty());
    let lsp_missing = !cmds_of(&reg, "coding").contains(&"lsp_status");
    let wasm_missing = !cmds_of(&reg, "plugins").contains(&"wasm.list");
    let loops_missing = !cmds_of(&reg, "loops").contains(&"create");
    let goals_missing = !cmds_of(&reg, "goals").contains(&"create");
    // 合规增强包（批 0 编译裁剪）：security 模块在带 security 不带
    // compliance 时仍非空（8 层基础命令段在），W1-W6 增强段却会静默
    // 缩掉——is_empty 闸拦不住，需代表命令核查（与 lsp/wasm/loops/goals 同型）。
    let compliance_missing = !cmds_of(&reg, "security").contains(&"prompt_eval.list");
    // 注：quic.relay.*（与集群解耦）挂在 quic 模块下且**恒注册**
    //（无 feature 闸，handler 内诚实降级）——命令表面不随 feature 进出，
    // 文档无被冲风险，不设前置闸（与上面 feature 门控行的区别是刻意的）。
    if let Some(missing) = missing_module
        .copied()
        .or(lsp_missing.then_some("coding(lsp_status)"))
        .or(wasm_missing.then_some("plugins(wasm.*)"))
        .or(loops_missing.then_some("loops(create)"))
        .or(goals_missing.then_some("goals(create)"))
        .or(compliance_missing.then_some("security(prompt_eval.list，合规增强段)"))
    {
        eprintln!(
            "SKIP docs_generation: 编译缺 feature 门控模块 `{missing}`——重写会把 \
             docs/INFO/wsapi-commands.md 冲成残表。带全 feature 重跑：{DOCS_GEN_CMD}"
        );
        return;
    }
    let total: usize = reg.iter().map(|(_, c)| c.len()).sum();
    let mut md = String::new();
    md.push_str("# WSAPI 命令注册表（自动生成）\n\n");
    md.push_str(&format!(
        "> 由 `crates/nemesis-web/src/handlers/l1_tests.rs::\
docs_generation_writes_wsapi_commands_md` 从 `ModuleHandler::commands()` \
静态清单生成——**勿手改**。改任何 handler 的命令臂后**带全 feature** 重跑 \
`{DOCS_GEN_CMD}` 刷新本文件\
（feature 不全时本测试诚实 SKIP 不写盘，防止把完整文档冲成残表）。\n\n"
    ));
    md.push_str(&format!("共 {} 个模块 / {} 条命令。\n\n", reg.len(), total));
    md.push_str("| module | commands | count |\n|---|---|---|\n");
    for (module, cmds) in &reg {
        md.push_str(&format!(
            "| {} | {} | {} |\n",
            module,
            cmds.join(", "),
            cmds.len()
        ));
    }
    let docs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/INFO");
    std::fs::create_dir_all(&docs).unwrap();
    let path = docs.join("wsapi-commands.md");
    std::fs::write(&path, &md).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    // 52ca8615 给 system 加了 open_home_dir 命令臂，本断言未同步 → ET Linux
    // 全量假红；行内容必须与 system.rs::commands() 静态清单逐字一致。
    assert!(
        written.contains(
            "| system | version, status, commands, lease_status, features, open_home_dir |"
        )
    );
    assert!(written.contains(&format!("{} 条命令", total)));
}

/// Cargo.toml `[features]` 段的 feature 名（`default` 除外）。
fn cargo_feature_names(cargo_toml: &str) -> Vec<String> {
    let mut in_features = false;
    let mut names = Vec::new();
    for line in cargo_toml.lines() {
        if line.starts_with('[') {
            in_features = line.trim() == "[features]";
            continue;
        }
        let Some((key, _)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let is_name = !key.is_empty()
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if in_features && is_name && key != "default" {
            names.push(key.to_string());
        }
    }
    names
}

/// `<prefix>"…"` 引号内的逗号名单（文本中每次出现取一帧）。
fn quoted_rosters<'a>(text: &'a str, prefix: &str) -> Vec<&'a str> {
    text.match_indices(prefix)
        .filter_map(|(i, _)| {
            let rest = &text[i + prefix.len()..];
            rest.find('"').map(|end| &rest[..end])
        })
        .collect()
}

fn roster_names(roster: &str) -> std::collections::BTreeSet<&str> {
    roster
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .collect()
}

// BUG-20261205-023：名单滞后会让 feature 门控测试与文档生成闸静默缺席。
#[test]
fn claude_md_nemesis_web_roster_covers_all_cargo_features() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let features =
        cargo_feature_names(&std::fs::read_to_string(manifest_dir.join("Cargo.toml")).unwrap());
    assert!(!features.is_empty(), "Cargo.toml [features] 解析为空");
    let cmd_prefix = "cargo test -p nemesis-web --features \"";
    let unknown = |roster: &str| -> Vec<String> {
        roster_names(roster)
            .into_iter()
            .filter(|n| !features.iter().any(|f| f.as_str() == *n))
            .map(str::to_string)
            .collect()
    };
    // 生成器自带命令：名单只许出现真实 feature（拼错 = 命令必败）。
    let gen_roster = quoted_rosters(DOCS_GEN_CMD, cmd_prefix).pop().unwrap();
    let bad = unknown(gen_roster);
    assert!(
        bad.is_empty(),
        "DOCS_GEN_CMD 名单含非 Cargo feature: {bad:?}"
    );
    // CLAUDE.md 缺席的环境（独立 crate 检出）无指引名单可核。
    let Ok(claude_md) = std::fs::read_to_string(manifest_dir.join("../../CLAUDE.md")) else {
        return;
    };
    // 指引名单：每份只许真实 feature，且至少一份覆盖全部 feature。
    let rosters = quoted_rosters(&claude_md, cmd_prefix);
    assert!(
        !rosters.is_empty(),
        "CLAUDE.md 无 `{cmd_prefix}…\"` 名单句（指引改写请同步本测试锚点）"
    );
    for roster in &rosters {
        let bad = unknown(roster);
        assert!(bad.is_empty(), "CLAUDE.md 名单含非 Cargo feature: {bad:?}");
    }
    assert!(
        rosters.iter().any(|r| features
            .iter()
            .all(|f| roster_names(r).contains(f.as_str()))),
        "CLAUDE.md 无一份 nemesis-web 名单覆盖全部 feature——补全「运行测试」节的全 feature \
         名单（Cargo.toml 现共 {} 个: {}）",
        features.len(),
        features.join(",")
    );
}

// 安全子集 dispatch 冒烟

#[tokio::test]
async fn dispatch_safe_readonly_subset_ok() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir, true); // 写入最小 config.json → load_config 可解析

    // (module, handler) 只读无参命令，全部必须 Ok。
    macro_rules! ok_cmd {
        ($handler:expr, $cmd:expr) => {
            $handler
                .handle_cmd($cmd, None, &ctx)
                .await
                .unwrap_or_else(|e| panic!("{} must succeed, got: {}", $cmd, e))
                .expect("expected payload");
        };
    }
    ok_cmd!(super::system::SystemHandler, "version");
    ok_cmd!(super::system::SystemHandler, "status");
    ok_cmd!(super::system::SystemHandler, "commands");
    // /：租约探针（make_ctx 的 workspace=临时目录 → supported=true，
    // 无持有者 → held=false）。
    ok_cmd!(super::system::SystemHandler, "lease_status");
    ok_cmd!(super::estop::EstopHandler, "status");
    ok_cmd!(super::channels::ChannelsHandler::new(), "list");
    ok_cmd!(super::models::ModelsHandler::new(), "list");
    ok_cmd!(super::config::ConfigHandler::new(), "get");
}

// 打开主目录：注册面 + 诚实报错分支。**不得**把 open_home_dir
// 加进上面 ok_cmd! 清单——make_ctx 的 home=Some(临时目录)，直调会真 spawn
// explorer 弹窗（弹窗纪律，同 projects agt_tests 豁免先例）。
#[tokio::test]
async fn system_open_home_dir_registration_and_honest_error() {
    // ① 注册面：命令清单含 open_home_dir。
    assert!(
        super::system::SystemHandler
            .commands()
            .contains(&"open_home_dir")
    );

    // ② home=None 的会话上下文 → Err 诚实报错，绝不 spawn（None 分支在
    // spawn 之前短路，直调安全）。
    let dir = tempfile::tempdir().unwrap();
    let mut ctx = make_ctx(&dir, false);
    ctx.home = None;
    let err = super::system::SystemHandler
        .handle_cmd("open_home_dir", None, &ctx)
        .await
        .expect_err("home=None must fail honestly");
    assert!(err.contains("主目录未知"), "unexpected error: {err}");
}

#[tokio::test]
async fn dispatch_dependent_commands_report_honest_errors() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir, false); // 无 agent loop / responder 槽

    // 这些命令依赖 agent loop 装配——headless fixture 下必须**诚实报错**
    //（而不是 Ok 假成功或 panic）。断言的是报错路径本身。
    for (handler, cmd) in [
        (
            &super::approval::ApprovalHandler as &dyn ModuleHandler,
            "pending",
        ),
        (
            &super::question::QuestionHandler as &dyn ModuleHandler,
            "pending",
        ),
        (&super::tools::ToolsHandler as &dyn ModuleHandler, "list"),
    ] {
        let err = handler
            .handle_cmd(cmd, None, &ctx)
            .await
            .expect_err("expected honest error without agent loop");
        assert!(
            err.contains("agent loop not running") || err.contains("agent not running"),
            "{cmd} error should name the missing dependency, got: {err}"
        );
    }
}
