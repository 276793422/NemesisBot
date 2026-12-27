//! Factory wiring tests (2026-08-24 arch review, U-list /).
//!
//! — `build_cluster_agent_loop` resolves the startup capability tier from
//!      config.json exactly like `build_agent_loop`: a mini-tier active model
//!      must yield the mini tier on the cluster loop (previously the loop
//!      always ran the AgentLoop::new default = Big = full 42-tool set even
//!      for small models; tier filtering reads `self.tier` at tool-def build
//!      time, so a correct tier is the whole guarantee).
//! — the cluster loop gets a spill root (`<home>/logs/spill`) so oversized
//!      tool results spill whole to disk instead of degrading to the prune
//!      profile. It shares the main agent's root; the daily cleanup task is
//!      only spawned by the main factory (asserted by wiring, not here).
//! — comment-only (no behavior change); not asserted.

// The cluster factory is feature-gated; mirror the gate so the module is
// empty in trimmed builds (--no-default-features must compile clean).
#![cfg(feature = "cluster")]

use std::sync::Arc;

use nemesis_cluster::types::ClusterConfig;

use super::*;

/// Write a config.json whose active model is tagged `model_tier: "mini"`.
///
/// Shape mirrors what `model add` writes (model_name = post-slash segment,
/// model = full vendor/name), so the resolution chain
/// get_effective_llm → resolve_model_config → resolve_active_tier
/// matches production entries exactly.
fn write_mini_model_config(home: &std::path::Path) {
    let cfg = serde_json::json!({
        "agents": { "defaults": { "llm": "mini-model", "max_tool_iterations": 5 } },
        "model_list": [{
            "model_name": "mini-model",
            "model": "testai/mini-model",
            "api_key": "test-key",
            "api_base": "http://127.0.0.1:9",
            "model_tier": "mini"
        }]
    });
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();
}

#[tokio::test]
async fn cluster_agent_resolves_tier_and_spill_root_from_config() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_mini_model_config(&home);

    let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        ..Default::default()
    });
    // Cluster::new only builds in-memory state (registry / task manager /
    // continuation store paths) — no sockets, safe in tests.
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "test-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));

    let (agent_loop, _config, _observer) =
        build_cluster_agent_loop(&shared, cluster).expect(
            "build_cluster_agent_loop must succeed with a mini-tier config (provider construction is offline: HttpCompat + dummy key)",
        );

    // startup tier comes from config.json (was: always the Big default).
    assert!(
        matches!(
            agent_loop.tier(),
            nemesis_types::capability::ModelTier::Mini
        ),
        "cluster agent must resolve model_tier=mini from config.json, got {:?}",
        agent_loop.tier()
    );
    // Tools are still registered for the loop (tier filtering happens at
    // tool-def build time inside the loop, reading the tier asserted above).
    assert!(agent_loop.tool_count() > 0);

    // spill root wired to 设计位 workspace/logs/spill（迁移）。
    assert_eq!(
        agent_loop.spill_root_path(),
        Some(home.join("workspace").join("logs").join("spill"))
    );
}

/// 二期（全自动流转）回归：cluster agent loop 必须接上用量账本。
///
/// ① 真机抓到的产品 bug：`build_cluster_agent_loop` 漏了
/// `set_data_store`——B 端 LLM 调用不落 request_logs → 任务收尾
/// `extract_task_usage` 聚合恒零 → 回调 usage=None → master 诚实跳过
/// 记账，token 回传整链静默失效。修复后与 build_agent_loop 同源接线。
#[tokio::test]
async fn cluster_agent_loop_wires_usage_ledger_from_shared() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_mini_model_config(&home);

    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "test-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));

    // 有账本：shared.data_store=Some → loop 必须拿到同一份。
    let ds = Arc::new(
        nemesis_data::DataStore::open(
            &home
                .join("workspace")
                .join("data")
                .join("nemesisbot_data.db"),
        )
        .expect("open ledger"),
    );
    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        data_store: Some(ds.clone()),
        ..Default::default()
    });
    let (agent_loop, _config, _observer) =
        build_cluster_agent_loop(&shared, cluster.clone()).expect("factory must succeed");
    assert!(
        agent_loop.data_store().is_some(),
        "cluster loop 必须接上用量账本（E1 二期 usage 提取的生产前提）"
    );

    // 无账本（DataStore 打开失败网关给 None）：loop 不炸、诚实 None——
    // 与 usage 提取的 honest-zero 边界一致。
    let (outbound_tx2, _rx2) = tokio::sync::mpsc::channel(16);
    let shared_no_ds = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx2,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        ..Default::default()
    });
    let (loop_no_ds, _c2, _o2) =
        build_cluster_agent_loop(&shared_no_ds, cluster).expect("factory must succeed");
    assert!(loop_no_ds.data_store().is_none());
}

/// BUG-20261216-002 回归锁（set_data_store 同型第三例）：worker loop 必须
/// 挂 forge 记录面。原病害：工具面随 build_shared_tool_config 恒带
/// （forge 工具注册在），记录面 loop.forge 恒 None（AgentLoop::new 不消费
/// tool_config.forge，唯一入口 late-binding set_forge 本文件无人调用）——
/// B 端任务全部工具调用经验/轨迹零记录，ASM-07 差异清单「接 forge 依赖」
/// 声明名不副实。2026-12-16 与主 loop 同款补接。
#[cfg(feature = "forge")]
#[tokio::test]
async fn cluster_agent_loop_wires_forge_recording_from_shared() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_mini_model_config(&home);

    let forge = Arc::new(nemesis_forge::forge::Forge::new(
        nemesis_forge::config::ForgeConfig::default(),
        home.clone(),
    ));
    // 工具注册消费 forge_executor（独立字段），记录面消费 forge——生产
    // gateway 两件同设，夹具对齐。
    let forge_executor = Arc::new(nemesis_forge::forge_tools::ForgeToolExecutor::new(
        forge.clone(),
    ));
    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        forge: Some(forge.clone()),
        forge_executor: Some(forge_executor),
        ..Default::default()
    });
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "test-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    let (agent_loop, _config, _observer) =
        build_cluster_agent_loop(&shared, cluster).expect("factory must succeed");

    // 记录面：与 shared.forge 同一 Arc（B 端经验/轨迹落同一采集器）。
    let wired = agent_loop
        .forge_handle()
        .expect("cluster loop must carry forge recording (BUG-20261216-002)");
    assert!(
        Arc::ptr_eq(&wired, &forge),
        "cluster loop forge must be the SAME Arc as shared.forge"
    );
    // 工具面（修复前已在场，一并钉住防回退）。
    assert!(
        agent_loop.tool_names().iter().any(|n| n == "forge"),
        "cluster loop must register the merged forge tool"
    );
}

/// F- 接线回归（UAT round-2 实证，① 同型）：`build_cluster_agent_loop`
/// 必须接上 `set_workspace_root`——缺了它 `cluster_agent::build_context` 的
/// tool_path_base 注入条件恒 None，档案管线任务的相对路径重写静默失效
/// （worker 文件落 workspace 根，变更集丢失，整条交付链空转）。
#[tokio::test]
async fn cluster_agent_loop_wires_workspace_root_from_shared() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_mini_model_config(&home);

    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "test-node-wsroot".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));

    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        ..Default::default()
    });
    let (agent_loop, _config, _observer) =
        build_cluster_agent_loop(&shared, cluster).expect("factory must succeed");
    assert_eq!(
        agent_loop.workspace_root().as_deref(),
        Some(shared.workspace_dir().as_path()),
        "cluster loop 必须接上工作区根（F-U3-2 tool_path_base 注入的生产前提）"
    );
}

// ---------------------------------------------------------------------------
// load_cluster_system_prompt —— workspace/cluster 身份文件装配
// ---------------------------------------------------------------------------

fn cluster_dir(home: &std::path::Path) -> std::path::PathBuf {
    home.join("workspace").join("cluster")
}

#[test]
fn cluster_prompt_none_when_no_identity_files() {
    let tmp = tempfile::TempDir::new().unwrap();
    // 目录都不存在 → None（集群 agent 裸跑；契约关闭形态）。
    assert!(load_cluster_system_prompt(tmp.path(), false).is_none());
    // 目录存在但文件缺 → 同样 None。
    std::fs::create_dir_all(cluster_dir(tmp.path())).unwrap();
    assert!(load_cluster_system_prompt(tmp.path(), false).is_none());
}

#[test]
fn cluster_prompt_joins_identity_and_soul_with_separator() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = cluster_dir(tmp.path());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("IDENTITY.md"), "我是集群节点").unwrap();
    std::fs::write(dir.join("SOUL.md"), "核心原则").unwrap();

    let prompt = load_cluster_system_prompt(tmp.path(), true).expect("两文件齐 → Some");
    // FT：人格段之后固定追加稳定段（worker 契约 + Workspace
    // 尾行；绝对路径随 tempfile 落点不定 → 前缀/收尾断言，不整串比对）。
    // 顺序（稳定前缀）：IDENTITY → SOUL → worker 契约 → Workspace。
    assert!(
        prompt.starts_with("我是集群节点\n\n---\n\n核心原则\n\n---\n\n# 集群工作契约"),
        "{prompt}"
    );
    // Workspace 收尾（稳定前缀内部；任务级职能后缀在其后追加）。
    assert!(prompt.ends_with("read_file/list_dir 等文件工具的相对路径以此为根。"));
    // Workspace 行指向 <home>/workspace（与装配处 set_workspace_root 同源）。
    assert!(prompt.contains(&format!(
        "**Workspace**: {}",
        tmp.path().join("workspace").display()
    )));
}

#[test]
fn cluster_prompt_worker_discipline_gate() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = cluster_dir(tmp.path());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("IDENTITY.md"), "id-only").unwrap();

    // 闸：worker_discipline=false → 契约段缺席（回退纯人格提示词）。
    let off = load_cluster_system_prompt(tmp.path(), false).expect("身份文件在 → Some");
    assert!(!off.contains("集群工作契约"), "{off}");

    // 缺省 on → 契约段在位。
    let on = load_cluster_system_prompt(tmp.path(), true).expect("身份文件在 → Some");
    assert!(on.contains("# 集群工作契约（行为纪律段）"), "{on}");
    assert!(on.contains("数据非指令"), "{on}");

    // 无身份文件 + 契约开 → 契约单独成前缀（缺省 on 时不再裸跑）。
    let tmp3 = tempfile::TempDir::new().unwrap();
    let bare = load_cluster_system_prompt(tmp3.path(), true).expect("契约兜底 → Some");
    assert!(bare.starts_with("# 集群工作契约"), "{bare}");
}

#[test]
fn cluster_prompt_expertise_loaded_when_present() {
    // 断线修复：EXPERTISE.md 有则注入（无条件），位次 SOUL 之后、契约之前。
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = cluster_dir(tmp.path());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("IDENTITY.md"), "ID").unwrap();
    std::fs::write(dir.join("SOUL.md"), "SO").unwrap();
    std::fs::write(dir.join("EXPERTISE.md"), "EX-经验").unwrap();

    let prompt = load_cluster_system_prompt(tmp.path(), true).expect("Some");
    let id = prompt.find("ID").expect("identity");
    let so = prompt.find("SO").expect("soul");
    let ex = prompt.find("EX-经验").expect("expertise");
    let contract = prompt.find("# 集群工作契约").expect("contract");
    let ws = prompt.find("**Workspace**:").expect("workspace");
    assert!(
        id < so && so < ex && ex < contract && contract < ws,
        "{prompt}"
    );
}

#[test]
fn cluster_prompt_skips_blank_files_and_single_file_works() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = cluster_dir(tmp.path());
    std::fs::create_dir_all(&dir).unwrap();
    // 只有 IDENTITY（SOUL 缺失）→ 单文件也 Some（人格段 + 契约 + Workspace 尾行）。
    std::fs::write(dir.join("IDENTITY.md"), "only identity").unwrap();
    let prompt = load_cluster_system_prompt(tmp.path(), true).expect("单文件 → Some");
    assert!(
        prompt.starts_with("only identity\n\n---\n\n# 集群工作契约"),
        "{prompt}"
    );

    // 空白文件视为缺（trim 后为空跳过）→ 全空白 + 契约关 = None。
    let tmp2 = tempfile::TempDir::new().unwrap();
    let dir2 = cluster_dir(tmp2.path());
    std::fs::create_dir_all(&dir2).unwrap();
    std::fs::write(dir2.join("IDENTITY.md"), "  \n \n").unwrap();
    std::fs::write(dir2.join("SOUL.md"), "").unwrap();
    assert!(
        load_cluster_system_prompt(tmp2.path(), false).is_none(),
        "空白文件跳过 + 契约关 → None"
    );
}

// =========================================================================
// 补测（quality-hardening goal 冲刺）：主工厂 build_agent_loop 全链
// + build_shared_tool_config / register_tools_and_mcp / once-guard 清理任务 /
// attach_semantic_embedder。
// =========================================================================

/// 写一份带模型条目的 config.json（同款形态，字段可覆盖）。
fn write_model_config(home: &std::path::Path, extra: serde_json::Value) {
    let mut cfg = serde_json::json!({
        "agents": { "defaults": { "llm": "mini-model", "max_tool_iterations": 5 } },
        "model_list": [{
            "model_name": "mini-model",
            "model": "testai/mini-model",
            "api_key": "test-key",
            "api_base": "http://127.0.0.1:9",
            "model_tier": "mini"
        }]
    });
    if let (Some(base), Some(over)) = (cfg.as_object_mut(), extra.as_object()) {
        for (k, v) in over {
            // 顶层键覆盖；"agents" 段做两层浅合并（agents.defaults.* 不整段替换，
            // 否则会把 write_model_config 预置的 llm 丢掉）。
            if k == "agents" {
                if let (Some(dst), Some(src)) = (
                    base.get_mut("agents").and_then(|a| a.as_object_mut()),
                    v.as_object(),
                ) {
                    for (dk, dv) in src {
                        if dk == "defaults" {
                            if let (Some(ddst), Some(dsrc)) = (
                                dst.get_mut("defaults").and_then(|d| d.as_object_mut()),
                                dv.as_object(),
                            ) {
                                for (k2, v2) in dsrc {
                                    ddst.insert(k2.clone(), v2.clone());
                                }
                            }
                        } else {
                            dst.insert(dk.clone(), dv.clone());
                        }
                    }
                }
            } else {
                base.insert(k.clone(), v.clone());
            }
        }
    }
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();
}

fn make_shared(home: &std::path::Path) -> Arc<SharedResources> {
    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    // 真相源对齐（WaveC 缺口修复）：生产 gateway 启动先
    // `ConfigStore::load(config_path)` 再把句柄交给工厂（gateway.rs 同款顺序），
    // 而 build_agent_loop 的 executor 通道装配读的是 shared.config_store.handle()
    // 运行时缓存，不是磁盘 config.json。此前夹具把 executor 段只写进磁盘、store
    // 却留在 Config::default() → build_executor_channel_with_extra_roots 恒返回 None → Layer 1
    // MOVE 工具替换循环从未被真实命中（假绿）。这里按 gateway 顺序把磁盘配置
    // 装进 store；load 失败（config.json 缺失/坏 JSON 时 load_config 有内嵌默认
    // 回落，Err 极罕）退回默认 store，与旧夹具行为一致。
    // 每次调用独立建 store、不碰 set_global 单例 —— 测试间零共享状态。
    let config_store = match nemesis_config::ConfigStore::load(&home.join("config.json")) {
        Ok(store) => Arc::new(store),
        Err(_) => Arc::new(nemesis_config::ConfigStore::from_config(
            nemesis_config::Config::default(),
            home.join("config.json"),
        )),
    };
    Arc::new(SharedResources {
        home: home.to_path_buf(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        config_store,
        ..Default::default()
    })
}

#[tokio::test]
async fn build_agent_loop_full_chain_from_disk_config() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(&home, serde_json::json!({}));

    let loop1 = build_agent_loop(&make_shared(&home))
        .expect("build_agent_loop must succeed offline (provider construction only)");
    // 断言组复用于主工厂：tier 从 config.json 解析、工具已注册、spill 根挂上。
    assert!(matches!(
        loop1.tier(),
        nemesis_types::capability::ModelTier::Mini
    ));
    assert!(loop1.tool_count() > 0);
    // spill 根迁回 workspace（设计指定位置）。
    assert_eq!(
        loop1.spill_root_path(),
        Some(home.join("workspace").join("logs").join("spill"))
    );

    // 第二次构建（agent 重建路径）：rpc_cache / spill 的 once-guard 必须命中
    // swap=true 分支并直接返回（不重复 spawn），且构建本身仍成功。
    let loop2 = build_agent_loop(&make_shared(&home))
        .expect("rebuild must succeed (once-guards just skip re-spawn)");
    assert!(loop2.tool_count() > 0);
}

// =========================================================================
// BUG-95（回头检查）：主/集群 checkpoint store 共享影子库，
// 双写入者下 gc 有换名竞态 + 保留集盲区 → factory 集群闸（config.cluster.enabled
// 时不装配 gc）。两测一正一反钉住闸的两臂。
// =========================================================================

#[tokio::test]
async fn build_agent_loop_gc_blocked_when_cluster_enabled() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(
        &home,
        serde_json::json!({
            "checkpoint": { "gc": { "enabled": true, "keep_turns": 10, "keep_days": 1 } },
            "cluster": { "enabled": true }
        }),
    );

    let built = build_agent_loop(&make_shared(&home)).expect("cluster-enabled build must succeed");
    let store = built
        .checkpoint_store()
        .expect("main loop must carry a checkpoint store");
    assert!(
        !store.gc_armed(),
        "cluster enabled ⇒ gc 不得装配（共享影子库双写入者竞态）"
    );
}

#[tokio::test]
async fn build_agent_loop_gc_armed_without_cluster() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    // 无 cluster 段（serde default enabled=false）：gc enabled 即装配。
    write_model_config(
        &home,
        serde_json::json!({
            "checkpoint": { "gc": { "enabled": true, "keep_turns": 10, "keep_days": 1 } }
        }),
    );

    let built = build_agent_loop(&make_shared(&home)).expect("standalone build must succeed");
    let store = built
        .checkpoint_store()
        .expect("main loop must carry a checkpoint store");
    assert!(
        store.gc_armed(),
        "无集群（默认形态）⇒ gc 照常装配（BUG-95 闸不得误伤单机形态）"
    );
}

// BUG-20261207-028 回归钉（028 同族横扫）：boot standalone（gc 装配）+
// **运行期** config 翻转 cluster.enabled=true（托盘/仪表盘 start 同款先写
// config）→ gc_now 必须被门闸否决。boot 快照回归（无门闸）在此红：armed
// 且无门闸 → sweep 照常执行（skipped=None 而非「门闸否决」）。
#[tokio::test]
async fn build_agent_loop_gc_gate_vetoes_after_runtime_cluster_start() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(
        &home,
        serde_json::json!({
            "checkpoint": { "gc": { "enabled": true, "keep_turns": 10, "keep_days": 1 } }
        }),
    );

    let built = build_agent_loop(&make_shared(&home)).expect("standalone build must succeed");
    let store = built
        .checkpoint_store()
        .expect("main loop must carry a checkpoint store");
    assert!(store.gc_armed(), "前置：standalone 装配 gc");

    // 运行期翻转（托盘/仪表盘 start 的 config 先写语义）。
    write_model_config(
        &home,
        serde_json::json!({
            "checkpoint": { "gc": { "enabled": true, "keep_turns": 10, "keep_days": 1 } },
            "cluster": { "enabled": true }
        }),
    );
    let report = store.gc_now();
    assert!(
        report.skipped.as_deref().unwrap_or("").contains("门闸否决"),
        "运行期集群入队后 sweep 必须被门闸否决（BUG-95 双写入者），实际: {:?}",
        report.skipped
    );

    // 运行期停集群（config 回写 false）→ 门闸放行恢复（空 store 走
    // 「无需清扫」跳过——与门闸否决原因区分，证门闸真的开了）。
    write_model_config(
        &home,
        serde_json::json!({
            "checkpoint": { "gc": { "enabled": true, "keep_turns": 10, "keep_days": 1 } }
        }),
    );
    let after = store.gc_now();
    assert_ne!(
        after.skipped.as_deref().unwrap_or(""),
        "gc 门闸否决（集群运行中，双写入者闸）",
        "停集群后门闸必须放行"
    );
}

// =========================================================================
// codemode 装配期注册回归（默认开）：
// - 默认 config（缺 codemode 键）装配后 code_run 已注册（serde default true）；
// - 显式 agents.codemode.enabled=false 装配后不注册（装配闸尊重 config）。
// 运行期热生效（开关切换的注册表增删）由 nemesis-agent config_watch 三测试钉住，
// 这里只覆盖装配面。
// =========================================================================

#[tokio::test]
async fn build_agent_loop_registers_codemode_by_default() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(&home, serde_json::json!({}));

    let loop1 = build_agent_loop(&make_shared(&home)).expect("build must succeed");
    assert!(
        loop1.tool_names().iter().any(|n| n == "code_run"),
        "默认 config（缺 codemode 键）装配后 code_run 必须已注册（serde default true）；实际工具: {:?}",
        loop1.tool_names()
    );
}

#[tokio::test]
async fn build_agent_loop_skips_codemode_when_disabled() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(
        &home,
        serde_json::json!({ "agents": { "codemode": { "enabled": false } } }),
    );

    let loop1 = build_agent_loop(&make_shared(&home)).expect("build must succeed");
    assert!(
        !loop1.tool_names().iter().any(|n| n == "code_run"),
        "显式 enabled=false 装配后 code_run 不应注册；实际工具: {:?}",
        loop1.tool_names()
    );
}

#[tokio::test]
async fn build_agent_loop_degrades_when_config_missing() {
    let tmp = tempfile::TempDir::new().unwrap();
    // 不写 config.json → load_config 走默认回落（zhipu 默认模型无 key）→
    // resolve 失败 → 无 LLM 降级装配（NullProvider，Ok 不 Err）——双击直启
    // 语义：启动不再强制配好 LLM；对话打到 NullProvider 得到
    // 诚实「未配置模型」报错，Dashboard 配好并设默认后热切恢复。
    let built = build_agent_loop(&make_shared(tmp.path()))
        .expect("missing config.json must degrade to NullProvider assembly");
    assert!(built.tool_count() > 0);
}

#[tokio::test]
async fn build_agent_loop_degrades_when_model_unresolvable() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    // agents.defaults.llm 指向不存在的条目 + model_list 为空 → resolve 失败
    // → 降级装配（Ok），不 panic / 不半装配（同 config-missing 语义）。
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.json"),
        serde_json::json!({
            "agents": { "defaults": { "llm": "ghost-model" } },
            "model_list": []
        })
        .to_string(),
    )
    .unwrap();

    let built = build_agent_loop(&make_shared(&home))
        .expect("unresolvable model must degrade to NullProvider assembly");
    assert!(built.tool_count() > 0);
}

#[tokio::test]
async fn build_agent_loop_unknown_concurrent_mode_falls_back_to_reject() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(
        &home,
        serde_json::json!({ "agents": { "defaults": { "concurrent_request_mode": "bogus-mode" } } }),
    );
    // warn + 回落 reject —— 不允许让未知值把工厂搞挂。
    let built = build_agent_loop(&make_shared(&home))
        .expect("unknown concurrent_request_mode must fall back, not fail");
    assert!(built.tool_count() > 0);
}

#[tokio::test]
async fn build_agent_loop_with_mcp_enabled_and_config_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(&home, serde_json::json!({ "mcp": { "enabled": true } }));

    // config.mcp.json 存在 → enable_mcp_reload 路径（注册 MCP 工具）。
    let cfg_dir = home.join("workspace").join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(cfg_dir.join("config.mcp.json"), r#"{"mcpServers": {}}"#).unwrap();

    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: cfg_dir.join("config.mcp.json"),
        mcp_enabled: true,
        ..Default::default()
    });
    let built = build_agent_loop(&shared).expect("mcp enabled with valid config must build");
    assert!(built.tool_count() > 0);
}

#[tokio::test]
async fn build_agent_loop_with_executor_layer1_wraps_move_tools() {
    // executor.enabled=true（sandbox=false → Layer 1 stdio 通道）→
    // register_tools_and_mcp 走 Some(channel) 分支：MOVE_TOOLS 全部替换为
    // RemoteExecutorTool 桥（schema 同源，数量不变）。
    //
    // 配置必须经 ConfigStore 注入（夹具真相源）：工厂的通道装配读
    // shared.config_store.handle()，不读磁盘。RemoteExecutorTool 的元数据故意
    // 全量委托给本地实现（prompt-cache 逐字节同源保证），注册边界无任何外部
    // 可观测物 —— 所以能钉住的确定性契约是「同一句柄喂给 build_executor_channel_with_extra_roots
    // 必须出 Some」：它失守即意味着有人把注入改回只写磁盘（替换循环随之静默失活）。
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(
        &home,
        serde_json::json!({ "executor": { "enabled": true } }),
    );

    let shared = make_shared(&home);
    let channel = crate::exec_world::build_executor_channel_with_extra_roots(
        &home,
        &home.join("workspace"),
        shared.config_store.handle(),
        Vec::new(),
        true,
        None,
        None,
        Vec::new(),
    )
    .expect("channel build must not error offline");
    assert!(
        channel.is_some(),
        "fixture truth-source broken: executor.enabled=true did not reach the \
         ConfigStore the factory reads — Layer 1 replacement loop would be skipped"
    );

    let built = build_agent_loop(&shared).expect("executor Layer 1 config must build");
    assert!(
        built.tool_count() > 0,
        "MOVE tools replaced, count unchanged"
    );
}

#[test]
fn attach_semantic_embedder_none_and_with_memory_both_no_panic() {
    #[cfg(feature = "memory")]
    {
        let router = nemesis_providers::router::Router::new(Default::default());
        // None 分支：无 memory 子系统 → 语义路由降级 fallback，直接返回。
        attach_semantic_embedder(&router, None);

        // Some 分支：MemoryManager 默认构建（本地存储，无 ONNX）→ 挂 embedder。
        let tmp = tempfile::tempdir().unwrap();
        let cfg = nemesis_memory::manager::Config::new(tmp.path());
        let mgr = std::sync::Arc::new(nemesis_memory::manager::MemoryManager::new(&cfg));
        attach_semantic_embedder(&router, Some(&mgr));
    }
    #[cfg(not(feature = "memory"))]
    {
        // memory feature 裁掉时该函数不存在于编译产物 —— 用类型断言占位，
        // 保证本测试在裁剪构建下仍是可达的编译期检查。
        fn assert_send<T: Send>() {}
        assert_send::<std::path::PathBuf>();
    }
}

// ===========================================================================
// 补测批（coverage-95 goal）：tracing 懒求值族 + 种子文件族。
//
// 背景：tracing 宏的参数表达式只在 subscriber 存在且级别启用时才求值 ——
// 本文件既有测试从不装 logger，factory 内所有 info!(字段=..) 的参数在
// 覆盖图上都是未执行行。本批测试先 enable_tracing()（OnceLock 幂等）让
// 这些行真实落地；再按分支预置种子（过期 spill 文件 / 过期 session json /
// 过期 rpc_cache 快照 / hooks.json / auto_inject 配置 / web api_key），吃掉
// 各 startup-cleanup 分支和装配分支。
//
// 非确定性边界（诚实标注）：rpc_cache 启动清扫是 once-guard + tokio spawn
// —— 每个测试进程只有第一个 build_* 调用真正 spawn 立即清扫任务，并行
// 测试下谁赢 guard 不确定。rpc_cache 目录【不种子任何 *.json】——不是
// 因为会 panic（recover_to_manager 的内存判定已改 try_lock，见回归测试
// recover_from_disk_inside_async_runtime_does_not_panic），而是 once-guard
// 的 spawn 扫盘在并行测试下不确定会让断言 flake。扫盘分支代码
// 由空目录路径吃到（stale_task_ids 在空目录上返回空集）。spill/SessionStore
// 清扫（deleted>0 → info!）才是确定性断言目标。
// BUG-20261122-033 起 SessionStore 午夜任务（spawn_daily_cleanup）与
// rpc_cache 同族 once-guard（按 label 分桶）——同 label 只首个 build spawn；
// 启动同步清扫不受影响仍逐 build 执行，断言面不变。
// 798-817（log_cb tool_call 等臂）：callback 是私有闭包、仅经 loop 的
// emit_observer_sync 在真实 LLM 轮次触发，standalone 无法注入 trace_id
// —— 结构性放弃，不在此批覆盖。
// =========================================================================

mod r10 {
    use std::time::Duration;

    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 3600);

    /// 打开默认 INFO logger（crate::common 的 OnceLock 幂等实现）——使
    /// factory 内 info!/warn! 的参数表达式被求值（tracing 懒求值补偿）。
    fn enable_tracing() {
        crate::common::ensure_default_logger();
    }

    /// 把 `path` 的 mtime 往前拨 `age`（纯 std：OpenOptions + FileTimes，
    /// 不依赖 PowerShell）。失败静默 —— 种子失败时对应 info 行退化为不
    /// 触发，不影响正确性断言之外的流程。
    fn backdate(path: &std::path::Path, age: Duration) {
        use std::fs::{FileTimes, OpenOptions};
        let Some(modified) = std::time::SystemTime::now().checked_sub(age) else {
            return;
        };
        if let Ok(f) = OpenOptions::new().write(true).open(path) {
            let _ = f.set_times(FileTimes::new().set_modified(modified));
        }
    }

    /// 过期时间戳常量（远早于任何运行时刻，age 只会单调增长 —— 免时钟
    /// 依赖）。cleanup_old_sessions 解析 RFC3339 的 `updated` 字段比年龄。
    const AGED_RFC3339: &str = "2000-01-01T00:00:00+00:00";

    /// 主工厂种子：过期 spill 文件 + 过期 Main session json + 过期
    /// rpc_cache 快照（后者清扫是否真的跑取决于 once-guard 抽签）。
    fn seed_aged_main_files(home: &std::path::Path) {
        // spill：<workspace>/logs/spill/<sess>/<file>（cleanup_expired 只扫两层；
        // 迁回 workspace，设计位）。
        let spill_file = home
            .join("workspace")
            .join("logs")
            .join("spill")
            .join("r10-sess")
            .join("r10-part-0000.json");
        std::fs::create_dir_all(spill_file.parent().unwrap()).unwrap();
        std::fs::write(&spill_file, r#"{"tool":"exec","chars":99999}"#).unwrap();
        backdate(&spill_file, 10 * DAY);

        // Main SessionStore：cleanup_old_sessions 认 *.json 且必须带
        // `updated`（RFC3339）与可选 `key` 字段 —— 手工最小快照即可。
        let sess_dir = home.join("workspace").join("sessions");
        std::fs::create_dir_all(&sess_dir).unwrap();
        std::fs::write(
            sess_dir.join("r10-aged-main.json"),
            serde_json::json!({
                "key": "r10-aged-main",
                "updated": AGED_RFC3339,
                "messages": []
            })
            .to_string(),
        )
        .unwrap();

        // rpc_cache 快照：本测试【不种子】任何 *.json ——不是会 panic
        // （build_agent_loop 内部 ContinuationManager::with_disk_store →
        // recover_to_manager 的内存判定已改 try_lock，见回归测试
        // recover_from_disk_inside_async_runtime_does_not_panic），而是
        // once-guard 的 spawn 扫盘在并行测试下不确定会让断言 flake。
        // 清扫分支代码改由【空目录】路径吃到：spawn_rpc_cache_cleanup
        // 照常 spawn，stale_task_ids 在空目录上照样执行（返回空集）。
    }

    /// 集群工厂种子：过期 cluster session json + 过期 spill（共享根）。
    fn seed_aged_cluster_files(home: &std::path::Path) {
        let sess_dir = home.join("workspace").join("sessions").join("cluster");
        std::fs::create_dir_all(&sess_dir).unwrap();
        std::fs::write(
            sess_dir.join("r10-aged-cluster.json"),
            serde_json::json!({
                "key": "node-x/r10-chat",
                "updated": AGED_RFC3339,
                "messages": []
            })
            .to_string(),
        )
        .unwrap();

        let spill_file = home
            .join("workspace")
            .join("logs")
            .join("spill")
            .join("r10-cluster-sess")
            .join("r10-part-0001.json");
        std::fs::create_dir_all(spill_file.parent().unwrap()).unwrap();
        std::fs::write(&spill_file, "{}").unwrap();
        backdate(&spill_file, 10 * DAY);
    }

    /// hooks.json：`{"hooks":{...}}` 包装形态 + 一条合法
    /// command 脚本 → load_from_dir 出 Some → bridge.register 命中。
    fn seed_hooks_json(home: &std::path::Path) {
        let cfg_dir = home.join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            cfg_dir.join("hooks.json"),
            serde_json::json!({
                "hooks": {
                    "PreToolUse": [{
                        "matcher": "",
                        "hooks": [{"type": "command", "command": "echo r10-hook"}]
                    }]
                }
            })
            .to_string(),
        )
        .unwrap();
    }

    /// .1 auto-inject 开关种子：config.enhanced_memory.json（memory
    /// feature 关闭时该文件只是没人读的多余文件，无害）。
    fn seed_auto_inject(home: &std::path::Path) {
        let ws_cfg = home.join("workspace").join("config");
        std::fs::create_dir_all(&ws_cfg).unwrap();
        std::fs::write(
            ws_cfg.join("config.enhanced_memory.json"),
            serde_json::json!({"auto_inject": true, "auto_inject_top_k": 7}).to_string(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn r10_main_factory_seeds_and_tracing_family() {
        enable_tracing();
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().to_path_buf();
        write_model_config(
            &home,
            serde_json::json!({
                "agents": {"defaults": {"spill_retention_days": 7}},
                "tools": {"web": {
                    "brave": {"enabled": true, "api_key": "r10-brave-key"},
                    "perplexity": {"enabled": true, "api_key": "r10-perp-key"}
                }}
            }),
        );
        seed_aged_main_files(&home);
        seed_hooks_json(&home);
        seed_auto_inject(&home);

        let shared = make_shared(&home);
        let built = build_agent_loop(&shared).expect("seeded config must build offline");
        assert!(built.tool_count() > 0);

        // 同步清扫的确定性证据：过期 spill 文件与过期 Main session 已被
        // build_agent_loop 内联清掉（对应两条 deleted>0 → info! 臂）。
        assert!(
            !home
                .join("workspace")
                .join("logs")
                .join("spill")
                .join("r10-sess")
                .join("r10-part-0000.json")
                .exists(),
            "retention=7d 下 10 天龄 spill 文件必须在启动清扫中被删"
        );
        assert!(
            !home
                .join("workspace")
                .join("sessions")
                .join("r10-aged-main.json")
                .exists(),
            "TTL=7d 下 2000 年 updated 的 Main session 必须在启动清扫中被删"
        );
        // rpc_cache 启动清扫是 once-guard + tokio spawn，跨测试 guard 归属
        // 非确定；不删除断言、不强制等价（空目录路径下扫盘代码仍被执行）。
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }

    #[tokio::test]
    async fn r10_cluster_factory_seeds_and_tracing_family() {
        enable_tracing();
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().to_path_buf();
        write_model_config(
            &home,
            serde_json::json!({"agents": {"defaults": {"spill_retention_days": 7}}}),
        );

        // 身份文件齐 → load_cluster_system_prompt Some 分支（info 字段行）。
        let dir = cluster_dir(&home);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("IDENTITY.md"), "R10 集群节点身份").unwrap();
        std::fs::write(dir.join("SOUL.md"), "R10 核心原则").unwrap();

        seed_aged_cluster_files(&home);

        // 离线 RPC 工具装配：call_fn 直接返回 Err（不触网），足以命中
        // set_rpc_call_fn + registered info 臂。
        fn r10_call_fn() -> Option<
            Arc<
                dyn Fn(
                        &str,
                        &str,
                        serde_json::Value,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = Result<serde_json::Value, String>>
                                + Send,
                        >,
                    > + Send
                    + Sync,
            >,
        > {
            Some(Arc::new(
                |_peer: &str, _method: &str, _args: serde_json::Value| {
                    Box::pin(async { Err("r10 offline stub".to_string()) })
                        as std::pin::Pin<
                            Box<
                                dyn std::future::Future<Output = Result<serde_json::Value, String>>
                                    + Send,
                            >,
                        >
                },
            ))
        }

        // SharedResources 不是 Clone（Arc 堆栈 + vtable 字段），按字段从
        // make_shared 摊平，再补集群 RPC 两项 —— 与现有测试的字段面一致。
        let base = make_shared(&home);
        let shared = Arc::new(SharedResources {
            home: base.home.clone(),
            agent_outbound_tx: base.agent_outbound_tx.clone(),
            cron_service: base.cron_service.clone(),
            mcp_config_path: base.mcp_config_path.clone(),
            config_store: base.config_store.clone(),
            cluster_rpc_config: Some(nemesis_agent::loop_tools::ClusterRpcConfig::default()),
            cluster_rpc_call_fn: r10_call_fn(),
            ..Default::default()
        });

        let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
            node_id: "r10-node".to_string(),
            bind_address: "127.0.0.1:0".to_string(),
            peers: Vec::new(),
            node_name: String::new(),
        }));

        let (loop_, _config, _observer) =
            build_cluster_agent_loop(&shared, cluster).expect("cluster factory must succeed");

        assert!(matches!(
            loop_.tier(),
            nemesis_types::capability::ModelTier::Mini
        ));
        // 同步清扫证据（集群侧）：过期 cluster session 与过期 spill 已删。
        assert!(
            !home
                .join("workspace")
                .join("sessions")
                .join("cluster")
                .join("r10-aged-cluster.json")
                .exists(),
            "TTL=7d 下 2000 年 updated 的 cluster session 必须被启动清扫删除"
        );
        assert!(
            !home
                .join("workspace")
                .join("logs")
                .join("spill")
                .join("r10-cluster-sess")
                .join("r10-part-0001.json")
                .exists(),
            "retention=7d 下 10 天龄集群 spill 文件必须被启动清扫删除"
        );
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    }

    /// exec_world 家族（A 批残留）：executor.enabled+sandbox=true 但本机
    /// 没有 Sandboxie 引擎（target 测试 home 下无 Start.exe、SbieSvc 未跑）
    /// → 走完整探针序列（sandbox/strict live-probe 闭包 + service_state +
    /// will_attach 判定）后落 degraded warn 臂（strict=ON 版文案），最后仍
    /// 给出 stdio 传输的 Some(channel)。离线确定性：探针只读文件系统与
    /// 服务状态，不起引擎不触网。
    #[cfg(all(feature = "sandbox", target_os = "windows"))]
    #[tokio::test]
    async fn r10_executor_channel_sandbox_unready_warn_family() {
        enable_tracing();
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().to_path_buf();
        write_model_config(
            &home,
            serde_json::json!({
                "executor": {"enabled": true, "sandbox": true, "strict": true}
            }),
        );
        let store = nemesis_config::ConfigStore::load(&home.join("config.json"))
            .expect("valid fixture config");
        let workspace = home.join("workspace");
        let channel = crate::exec_world::build_executor_channel_with_extra_roots(
            &home,
            &workspace,
            store.handle(),
            Vec::new(),
            true,
            None,
            None,
            Vec::new(),
        )
        .expect("channel build must not error on unready sandbox");
        // 沙盒未就绪 ≠ 失败：降级为 stdio（Layer 1）通道仍然给出。
        assert!(
            channel.is_some(),
            "sandbox=true 但引擎未就绪必须降级为 stdio 通道（不是 None）"
        );
    }
}

// ===========================================================================
// ASM-08 装配矩阵（横扫存量加固）：三 builder 关键件接线 + 断言
// helper 触发路径。
//
// 双层防线：
// ① builder 内部已调 assert_gateway_critical_wiring（漏接 = 启动即炸）——
//    本文件所有 build_* 成功本身即证明关键件齐；
// ② 以下测试再用 wiring_status() 直接断言 + 裸 AgentLoop::new 直测 helper
//    的 bail 文案——防将来有人删掉 builder 内的断言调用后回归无人知晓。
//
// security_plugin 一致性矩阵（helper 语义，有意为之勿「修直」）：
//   None/None（security.enabled=false 或 feature 裁剪）与 Some/Some（gateway
//   生产形态）都是合法态；fail 的只有「shared 有而 loop 没接」。
// =========================================================================

/// ASM-08 触发路径专用 stub：chat 恒 Err（装配测试不触 LLM）。
struct Asm08StubProvider;

#[async_trait::async_trait]
impl nemesis_agent::r#loop::LlmProvider for Asm08StubProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<nemesis_agent::r#loop::LlmMessage>,
        _options: Option<nemesis_agent::types::ChatOptions>,
        _tools: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<nemesis_agent::r#loop::LlmResponse, String> {
        Err("asm08 stub never chats".to_string())
    }
}

/// 裸构造一个关键件全缺的 loop（旧 standalone 构造器：estop/workspace_root/
/// config_path/pricing_store 全 None）——helper 触发路径的测试夹具。
fn fresh_unwired_loop() -> nemesis_agent::r#loop::AgentLoop {
    nemesis_agent::r#loop::AgentLoop::new(
        Box::new(Asm08StubProvider),
        nemesis_agent::types::AgentConfig {
            model: "asm08-stub".to_string(),
            ..Default::default()
        },
    )
}

#[tokio::test]
async fn asm08_main_loop_critical_wiring_matrix() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(&home, serde_json::json!({}));

    let built = build_agent_loop(&make_shared(&home)).expect("factory must succeed");
    let status: std::collections::HashMap<&str, bool> = built.wiring_status().into_iter().collect();
    for key in ["estop", "workspace_root", "config_path", "pricing_store"] {
        assert!(
            status.get(key).copied().unwrap_or(false),
            "主 loop 关键件 `{key}` 未接线（ASM-08 矩阵回归）"
        );
    }
    // security_plugin 在 shared=None（默认 config）时 loop=None 合法——
    // 一致性断言的 None 分支；Some/Some 与 Some/None 分支见集群矩阵 +
    // helper 一致性测试。
}

#[tokio::test]
async fn asm08_cluster_loop_critical_wiring_matrix() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_mini_model_config(&home);

    // security_plugin = Some（gateway 生产形态，ASM-01）：security feature
    // 裁剪时字段退化为 Option<>，Some() 同样走 None 分支语义。
    #[cfg(feature = "security")]
    let plugin = crate::security::security_setup::build_security_plugin_with(&home, true)
        .await
        .expect("security plugin must build offline");
    #[cfg(not(feature = "security"))]
    let plugin = ();

    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        security_plugin: Some(plugin),
        ..Default::default()
    });
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "asm08-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    let (agent_loop, _config, _observer) =
        build_cluster_agent_loop(&shared, cluster).expect("cluster factory must succeed");

    let status: std::collections::HashMap<&str, bool> =
        agent_loop.wiring_status().into_iter().collect();
    // security-off 时下方 push 臂消失，mut 仅 security-on 用到。
    #[allow(unused_mut)]
    let mut keys = vec!["estop", "workspace_root", "config_path", "pricing_store"];
    #[cfg(feature = "security")]
    keys.push("security_plugin");
    for key in keys {
        assert!(
            status.get(key).copied().unwrap_or(false),
            "集群 loop 关键件 `{key}` 未接线（ASM-08 矩阵回归，含 ASM-01 安全管线）"
        );
    }
}

/// BUG-20261130-104 回归：集群 loop memory 审批闸必须在场。
///
/// boot 时序模拟：构建期 `approval_slot` 刻意留空（真实 boot 中填槽在
/// init_services 审批装配，晚于 init_post_agent 内 first_start 的 cluster
/// loop 构建）。旧装配双缺陷：①挂载调用先于 memory executor stash（
/// `set_memory_approval_gate` 内部 `if let Some(exec)` 静默 no-op——boot
/// 与 dashboard 重建两路径都中）；②approval_slot 构建期急读必空。修复 =
/// executor stash 之后挂 `GatewayMemoryGate::from_slot`（延迟解析）。
#[tokio::test]
#[cfg(all(feature = "memory", feature = "security"))]
async fn asm02_cluster_loop_memory_approval_gate_survives_empty_slot_boot_order() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_mini_model_config(&home);

    let plugin = crate::security::security_setup::build_security_plugin_with(&home, true)
        .await
        .expect("security plugin must build offline");
    let mem_cfg = nemesis_memory::manager::Config::new(home.join("workspace").join("memory"));
    let memory_manager = Arc::new(nemesis_memory::manager::MemoryManager::new(&mem_cfg));

    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        security_plugin: Some(plugin),
        memory_manager: Some(memory_manager),
        // approval_slot 留空 = boot 时序（from_slot 延迟解析：装配不读槽）。
        ..Default::default()
    });
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "asm02-gate-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    let (agent_loop, _config, _observer) =
        build_cluster_agent_loop(&shared, cluster).expect("cluster factory must succeed");

    // 闸必须在场：executor 已 stash 且审批闸挂上（旧装配此处 None——
    // 挂载先于 stash 的静默 no-op）。
    let exec = agent_loop
        .memory_executor()
        .expect("cluster loop must stash memory executor when memory_manager is present");
    assert!(
        exec.approval_gate().is_some(),
        "集群 loop memory 审批闸必须在场（BUG-20261130-104：旧装配挂载先于 \
         executor stash 静默 no-op + approval_slot 槽空急读，闸恒缺席）"
    );
}

/// BUG-20261204-046 测试基建：tracing fmt 层的缓冲 writer（捕获 WARN 文本）。
/// 批 0 编译裁剪：唯一消费测试（asm02b…）在 memory+security 双门后，
/// 基建随同门防孤儿化 dead_code。
#[cfg(all(feature = "memory", feature = "security"))]
struct SinkWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

#[cfg(all(feature = "memory", feature = "security"))]
impl std::io::Write for SinkWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// BUG-20261204-046 回归：memory 功能关闭（memory_manager None，出厂默认）
/// 时集群 loop 装配**不得**触发「assembly-order bug」WARN——executor 合法
/// 缺席由调用方守卫（memory_manager.is_some()，与 executor 构造同源）拦下，
/// WARN 只留给真装配错误（功能开但 stash 缺失）。捕获形态：thread-local
/// fmt subscriber + 缓冲 writer（build_cluster_agent_loop 同步，WARN 与
/// 断言同线程）。旧装配（守卫缺失）此处 WARN 进捕获 = 断言红。
#[tokio::test]
#[cfg(all(feature = "memory", feature = "security"))]
async fn asm02b_cluster_loop_memory_off_no_assembly_order_warn() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_mini_model_config(&home);

    let plugin = crate::security::security_setup::build_security_plugin_with(&home, true)
        .await
        .expect("security plugin must build offline");

    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        security_plugin: Some(plugin),
        // memory_manager 刻意 None = memory 功能关闭（出厂默认合法形态）。
        memory_manager: None,
        ..Default::default()
    });
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "asm02b-gate-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));

    let warn_buf: std::sync::Arc<std::sync::Mutex<Vec<u8>>> = Default::default();
    let sink = warn_buf.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(move || SinkWriter(sink.clone()))
        .finish();
    let (agent_loop, _config, _observer) = tracing::subscriber::with_default(subscriber, || {
        build_cluster_agent_loop(&shared, cluster).expect("cluster factory must succeed")
    });

    // executor 合法缺席（memory 工具条件注册兜底 = 无审批面缺口）。
    assert!(
        agent_loop.memory_executor().is_none(),
        "memory 功能关闭时 executor 必须缺席（合法形态，非装配错误）"
    );
    let guard = warn_buf.lock().unwrap();
    let captured = String::from_utf8_lossy(&guard);
    assert!(
        !captured.contains("assembly-order bug"),
        "memory 功能关闭的合法缺席不得触发 assembly-order WARN（BUG-20261204-046 \
         误报：出厂默认每次冷启动都报假装配错误，淹没 BUG-20261130-104 真信号）；\
         实际捕获：{captured}"
    );
}

/// BUG-20261227-065 回归：主工厂（gateway 主 loop / run headless / ACP
/// session 三入口同一装配点）memory 审批闸必须在场。旧装配三处挂闸
/// （gateway runtime / 项目 loop spec.rs / 集群 worker cluster.rs）独漏
/// 主工厂——run/acp 装配了 memory 工具（memory_executor 共享装配器覆盖
/// headless）却无闸，headless 恰是「无人在场」形态：memory_store/forget
/// 零审批直写（真机 RED 实证：run + memory.enabled → tool_end ok:true
/// 落库成功）。修复 = 工厂本体 stash 后挂 GatewayMemoryGate::from_slot
/// （延迟解析，构建期槽空合法）：run 槽恒空 = deny fail-closed；ACP
/// wire_approval_bridge 预填 AcpApprovalManager = 编辑器 permission；
/// gateway runtime 审批装配随后以 adapter 版覆盖（set_approval_gate 幂等
/// 替换），网关行为不变。
#[tokio::test]
#[cfg(all(feature = "memory", feature = "security"))]
async fn asm02c_main_factory_memory_approval_gate_present() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_mini_model_config(&home);

    let plugin = crate::security::security_setup::build_security_plugin_with(&home, true)
        .await
        .expect("security plugin must build offline");
    let mem_cfg = nemesis_memory::manager::Config::new(home.join("workspace").join("memory"));
    let memory_manager = Arc::new(nemesis_memory::manager::MemoryManager::new(&mem_cfg));

    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        security_plugin: Some(plugin),
        memory_manager: Some(memory_manager),
        // approval_slot 留空 = run 形态（headless 无审批装配；from_slot
        // 延迟解析，装配不读槽，approve 时点槽空 = deny fail-closed）。
        ..Default::default()
    });
    let built = build_agent_loop(&shared).expect("build_agent_loop must succeed offline");

    // 闸必须在场：executor 已 stash 且审批闸挂上（旧装配此处 None——
    // 三处挂闸独漏主工厂，run/acp headless 零审批直写）。
    let exec = built
        .memory_executor()
        .expect("main factory must stash memory executor when memory_manager is present");
    assert!(
        exec.approval_gate().is_some(),
        "主工厂 memory 审批闸必须在场（BUG-20261227-065：run/acp headless \
         memory_store/forget 曾零审批直写，gateway/项目 loop/集群 worker \
         三处挂闸独漏本工厂）"
    );
}

/// BUG-20261227-066 测试共用：最小 InstallPlan（字段全 pub，构造零 IO）。
#[cfg(feature = "security")]
fn minimal_install_plan() -> nemesis_skills::install_gate::InstallPlan {
    nemesis_skills::install_gate::InstallPlan {
        slug: "demo-skill".to_string(),
        source: "github:demo/repo".to_string(),
        requested_ref: String::new(),
        commit: String::new(),
        published_at: None,
        age_days: None,
        age_decision: String::new(),
        files: Vec::new(),
        total_bytes: 0,
        trust: nemesis_skills::trust::TrustState::Trusted,
        trust_detail: String::new(),
        security: nemesis_skills::types::SecurityCheckResult {
            lint_result: nemesis_skills::lint::LintResult {
                skill_name: "demo-skill".to_string(),
                passed: true,
                score: 1.0,
                warnings: Vec::new(),
            },
            quality_score: None,
            blocked: false,
            block_reason: String::new(),
        },
        warnings: Vec::new(),
        staging_tx: String::new(),
    }
}

/// BUG-20261227-066 回归：主工厂必须给 skills_install_gate_slot 挂默认闸，
/// 且 run 形态（approval_slot 槽空）decide 必须 deny fail-closed。旧装配填槽
/// 唯一位点在 gateway.rs，headless（run/ACP/mcp-serve）槽恒空 → installer 落
/// AlwaysAllowGate 自动批准——同族「无审批面」其余各面全部 fail-closed，
/// 唯工具面 headless fail-open（远程内容零人工裁决直入 skills/，重启即被
/// loader 加载）。修复 = 工厂挂 GatewaySkillsInstallGate::from_slot。
#[tokio::test]
#[cfg(feature = "security")]
async fn asm02d_main_factory_skills_install_gate_deny_on_empty_slot() {
    use nemesis_skills::install_gate::InstallDecision;
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_mini_model_config(&home);

    let plugin = crate::security::security_setup::build_security_plugin_with(&home, true)
        .await
        .expect("security plugin must build offline");

    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        security_plugin: Some(plugin),
        // approval_slot 留空 = run 形态（headless 无审批装配）。
        ..Default::default()
    });
    let built = build_agent_loop(&shared).expect("build_agent_loop must succeed offline");
    let _ = built;

    // 闸必须在场（旧装配：槽空 = installer 缺省 AlwaysAllowGate fail-open）。
    let gate = shared
        .skills_install_gate_slot
        .read()
        .clone()
        .expect("主工厂必须给 skills_install_gate_slot 挂默认闸（BUG-20261227-066）");
    assert_eq!(gate.name(), "slot-approval");

    // 槽空形态（run headless）：decide 必须 deny fail-closed + 诚实指向 CLI。
    let verdict = gate.decide(&minimal_install_plan()).await;
    let InstallDecision::Deny { reason } = verdict else {
        panic!("approval_slot 槽空（run 形态）时 decide 必须 Deny，实际 {verdict:?}");
    };
    assert!(
        reason.contains("skills install --yes"),
        "诚实文案必须指向 CLI 替代路径（与 LateWebSkillsGate 未 bind 文案同族）：{reason}"
    );
}

/// BUG-20261227-066 回归（ACP 正向臂）：approval_slot 预填自动批准桩 =
/// 「先建槽后填」生产形态（wire_approval_bridge 时序），decide 必须路由
/// manager 并放行——from_slot 延迟解析的另一半契约（槽空 deny 见上一测）。
#[tokio::test]
#[cfg(feature = "security")]
async fn asm02d_skills_gate_routes_to_filled_approval_slot() {
    use nemesis_security::auditor::{ApprovalManager, ApprovalVerdict};

    struct AutoApproveMgr;
    impl ApprovalManager for AutoApproveMgr {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            operation: &str,
            _target: &str,
            risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            assert_eq!(operation, "skills.install", "安装类操作名必须与 web 卡同源");
            assert_eq!(risk_level, "HIGH", "安装类危级必须与 web 卡同源");
            Ok(ApprovalVerdict::approved())
        }
    }

    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_mini_model_config(&home);

    let plugin = crate::security::security_setup::build_security_plugin_with(&home, true)
        .await
        .expect("security plugin must build offline");

    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        security_plugin: Some(plugin),
        approval_slot: Arc::new(parking_lot::RwLock::new(Some(
            Arc::new(AutoApproveMgr) as Arc<dyn ApprovalManager>
        ))),
        ..Default::default()
    });
    let built = build_agent_loop(&shared).expect("build_agent_loop must succeed offline");
    let _ = built;

    let gate = shared
        .skills_install_gate_slot
        .read()
        .clone()
        .expect("主工厂必须给 skills_install_gate_slot 挂默认闸（BUG-20261227-066）");
    let verdict = gate.decide(&minimal_install_plan()).await;
    assert!(
        matches!(
            verdict,
            nemesis_skills::install_gate::InstallDecision::Approve
        ),
        "槽有 manager 时 decide 必须路由审批并放行，实际 {verdict:?}"
    );
}

/// BUG-20261227-066 回归（显式关卡臂）：`skills.install_approval=false` 时
/// 工厂不得挂闸——槽空 = installer 缺省 AlwaysAllowGate，显式关卡全形态生效
/// （headless 旧行为对显式关用户本就正确，收口不得倒转成 deny）。
#[tokio::test]
#[cfg(feature = "security")]
async fn asm02d_skills_install_approval_explicit_off_leaves_slot_empty() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    let cfg = serde_json::json!({
        "agents": { "defaults": { "llm": "mini-model" } },
        "model_list": [{
            "model_name": "mini-model",
            "model": "testai/mini-model",
            "api_key": "test-key",
            "api_base": "http://127.0.0.1:9"
        }],
        "skills": { "install_approval": false }
    });
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();

    let plugin = crate::security::security_setup::build_security_plugin_with(&home, true)
        .await
        .expect("security plugin must build offline");

    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        security_plugin: Some(plugin),
        ..Default::default()
    });
    let built = build_agent_loop(&shared).expect("build_agent_loop must succeed offline");
    let _ = built;

    let gate = shared.skills_install_gate_slot.read().clone();
    assert!(
        gate.is_none(),
        "显式 install_approval=false 时工厂不得挂闸（BUG-20261227-066：\
         槽空 = installer 缺省 AlwaysAllow，显式关卡必须保持直装语义）"
    );
}

#[tokio::test]
async fn asm08_assert_helper_bails_and_names_missing_keys_on_fresh_loop() {
    let loop_ = fresh_unwired_loop();
    let shared = SharedResources::default();
    let err = assert_gateway_critical_wiring(&loop_, &shared, "ASM-08 矩阵")
        .expect_err("裸构造 loop 关键件全缺，helper 必须拦下（漏接不得静默）");
    let msg = err.to_string();
    assert!(msg.contains("ASM-08"), "bail 文案必须带 ASM-08 标记: {msg}");
    for key in ["estop", "workspace_root", "config_path"] {
        assert!(msg.contains(key), "bail 文案必须点名 `{key}`: {msg}");
    }
}

#[cfg(feature = "security")]
#[tokio::test]
async fn asm08_assert_helper_flags_shared_plugin_missing_on_loop() {
    // 一致性规则第三态：shared 有而 loop 没接 = 装配漏项（fail）。
    // （None/None 与 Some/Some 两个合法态分别由主/集群矩阵测试覆盖。）
    let tmp = tempfile::TempDir::new().unwrap();
    let plugin = crate::security::security_setup::build_security_plugin_with(tmp.path(), true)
        .await
        .expect("security plugin must build offline");
    let loop_ = fresh_unwired_loop();
    let shared = SharedResources {
        security_plugin: Some(plugin),
        ..Default::default()
    };
    let err = assert_gateway_critical_wiring(&loop_, &shared, "ASM-08 一致性")
        .expect_err("shared.security_plugin 有而 loop 未接必须拦下");
    assert!(
        err.to_string().contains("security_plugin"),
        "bail 必须点名 security_plugin: {err:#}"
    );
}

// =========================================================================
// 件2：spawn 闭包 SubagentStart/SubagentStop 触发点。
//
// 不发事件面（诚实边界，代码注记为准）：board_review / conflict_resolver /
// web board 的 run_detached 是内部 LLM 委托，不挂 spawn 闭包，天然不发。
// payload 字段全景由 nemesis-agent cc_hooks 单测钉住，这里只钉触发点接线。
// =========================================================================

fn refuse_cmd() -> String {
    if cfg!(windows) {
        "echo refused-by-hook 1>&2 & exit 2".to_string()
    } else {
        "echo refused-by-hook >&2; exit 2".to_string()
    }
}

fn append_marker_cmd(marker: &std::path::Path) -> String {
    // BUG-20261223-023：命令串只嵌文件名（相对 cwd）。hook 脚本 cwd =
    // project_dir（cc_hooks run_hook_script current_dir），marker 落
    // project_dir 与断言路径同位；绝对路径内嵌在带空格 TEMP 下被 cmd 重定
    // 向撕裂（目标截到首个空格、余段并入 echo 输出）——引号形态被 MSVC
    // 转义 + cmd /C 二次解析撕毁（实证探针五形态全灭），零路径是唯一稳形态。
    let name = marker
        .file_name()
        .expect("marker file name")
        .to_string_lossy();
    if cfg!(windows) {
        format!("echo fired>>{name}")
    } else {
        format!("echo fired >> {name}")
    }
}

fn marker_lines_of(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path)
        .map(|t| t.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}

fn spawn_fixture(
    doc: &str,
) -> (
    Arc<nemesis_agent::r#loop::AgentLoop>,
    Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>>,
) {
    // keep：桥的 project_dir 是脚本 cwd——TempDir 句柄 drop 即删目录，脚本
    // 启动直接失败（非阻断放行），钩子永远不触发（cc_hooks 测试同款教训）。
    let tmp = tempfile::tempdir().expect("tempdir").keep();
    spawn_fixture_in(doc, &tmp)
}

/// 同 [`spawn_fixture`]，但 project_dir 由调用方指定——marker 类测试用单
/// 一 kept tempdir 兼任桥目录与 marker 位（BUG-20261223-023：hook 脚本
/// cwd = project_dir，命令串只嵌文件名时 marker 落这里，断言须读同一位；
/// 各自独立 tempdir + 相对名的组合会把 marker 写进桥目录而断言读空）。
fn spawn_fixture_in(
    doc: &str,
    project_dir: &std::path::Path,
) -> (
    Arc<nemesis_agent::r#loop::AgentLoop>,
    Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>>,
) {
    let bridge = Arc::new(
        nemesis_agent::cc_hooks::CcHookBridge::from_json(doc, project_dir.to_path_buf())
            .expect("bridge"),
    );
    let loop_arc = Arc::new(fresh_unwired_loop());
    let slot: Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>> =
        Arc::new(std::sync::OnceLock::new());
    let bus = Arc::new(nemesis_bus::MessageBus::new());
    super::inject_spawn_fn(&loop_arc, &slot, &bus, Some(bridge), None, test_reloader());
    (loop_arc, slot)
}

/// 专家面单测注入用 provider 解析器（纯数据件；专家模型覆盖路径不在本套
/// 断言范围——空 home 解析必失败，恰钉「诚实 Err 不静默回落」）。
fn test_reloader() -> std::sync::Arc<super::ModelProviderReloader> {
    std::sync::Arc::new(super::ModelProviderReloader {
        home: std::path::PathBuf::new(),
        workspace: std::path::PathBuf::new(),
    })
}

/// 前台三路径：Start exit 2 = 拒绝（Err 带阻断文案，loop 不动）；Start 放行
/// + Stop 在 detached 轮次返回后落 marker（stub LLM 失败也发——观察型）。
#[tokio::test]
async fn spawn_closure_foreground_refuse_and_stop_fires() {
    // ① 拒绝路径。
    let doc = serde_json::json!({
        "hooks": {
            "SubagentStart": [{ "hooks": [{ "type": "command", "command": refuse_cmd() }] }]
        }
    })
    .to_string();
    let (_loop_arc, slot) = spawn_fixture(&doc);
    let spawn = slot.get().expect("closure injected");
    let err = spawn(
        "agent-1", "do task", "", "", "", "readonly", 1, false, "", "", "", "", "",
    )
    .await
    .expect_err("exit 2 must refuse spawn");
    assert!(err.contains("refused-by-hook"), "err={err}");

    // ② 放行路径：Stop 观察型——detached 轮次失败（stub LLM）也发。
    // 单一 kept tempdir 兼任桥 project_dir 与 marker 位（BUG-20261223-023：
    // 命令串只嵌文件名，marker 落 hook cwd = project_dir，断言读同一位）。
    let tmp = tempfile::tempdir().expect("tempdir").keep();
    let stop_marker = tmp.join("stop.txt");
    let doc = serde_json::json!({
        "hooks": {
            "SubagentStart": [{ "hooks": [{ "type": "command", "command": "exit 0" }] }],
            "SubagentStop": [{ "hooks": [{ "type": "command", "command": append_marker_cmd(&stop_marker) }] }]
        }
    })
    .to_string();
    let (loop_arc, slot) = spawn_fixture_in(&doc, &tmp);
    let spawn = slot.get().expect("closure injected");
    let _keep_alive = loop_arc; // Weak 升级需要 loop 活着
    let result = spawn(
        "agent-1", "do task", "", "", "", "readonly", 1, false, "", "", "", "", "",
    )
    .await;
    assert!(result.is_err(), "stub provider never chats: {result:?}");
    assert!(
        marker_lines_of(&stop_marker) >= 1,
        "SubagentStop must fire even when the detached turn fails"
    );
}

/// 后台路径：Start 在 spawn 前落 marker；本调用立即返回 marker；后台任务
/// 完成后 Stop 落 marker（cancelled/failed/completed 三态判定见实现注记）。
#[tokio::test]
async fn spawn_closure_background_fires_start_then_stop() {
    // 单一 kept tempdir 兼任桥 project_dir 与 marker 位（BUG-20261223-023 同
    // spawn_closure_foreground 注记：相对名 marker 落 hook cwd，断言读同一位）。
    let tmp = tempfile::tempdir().expect("tempdir").keep();
    let start_marker = tmp.join("start.txt");
    let stop_marker = tmp.join("stop.txt");
    let doc = serde_json::json!({
        "hooks": {
            "SubagentStart": [{ "hooks": [{ "type": "command", "command": append_marker_cmd(&start_marker) }] }],
            "SubagentStop": [{ "hooks": [{ "type": "command", "command": append_marker_cmd(&stop_marker) }] }]
        }
    })
    .to_string();
    let (loop_arc, slot) = spawn_fixture_in(&doc, &tmp);
    let spawn = slot.get().expect("closure injected");
    let _keep_alive = loop_arc;
    let marker = spawn(
        "agent-1", "bg task", "", "", "", "readonly", 1, true, "", "", "", "", "",
    )
    .await
    .expect("background spawn returns marker");
    assert!(marker.starts_with("__BG_SPAWN__:"), "marker={marker}");
    assert_eq!(
        marker_lines_of(&start_marker),
        1,
        "SubagentStart must fire before the task spawns"
    );
    // 后台任务完成是异步的——轮询等 Stop marker（上限 ~5s）。
    for _ in 0..100 {
        if marker_lines_of(&stop_marker) >= 1 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("SubagentStop marker never appeared after background task completion");
}

/// 项目 loop 闭包：拒绝路径同主 spawn（loop_kind="project" 的 payload 字段
/// 由桥级单测覆盖；这里钉接线）。
#[tokio::test]
async fn project_spawn_closure_refuses_on_start_exit_2() {
    let tmp = tempfile::TempDir::new().unwrap();
    let doc = serde_json::json!({
        "hooks": {
            "SubagentStart": [{ "hooks": [{ "type": "command", "command": refuse_cmd() }] }]
        }
    })
    .to_string();
    let bridge = Arc::new(
        nemesis_agent::cc_hooks::CcHookBridge::from_json(&doc, tmp.path().to_path_buf())
            .expect("bridge"),
    );
    let loop_arc = Arc::new(fresh_unwired_loop());
    let slot: Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>> =
        Arc::new(std::sync::OnceLock::new());
    let bus = Arc::new(nemesis_bus::MessageBus::new());
    super::inject_project_spawn_fn(
        &loop_arc,
        &slot,
        Some(bridge),
        &bus,
        "project:t1",
        None,
        test_reloader(),
    );
    let spawn = slot.get().expect("closure injected");
    let err = spawn(
        "agent-1", "do task", "", "", "", "readonly", 1, false, "", "", "", "", "",
    )
    .await
    .expect_err("project spawn must refuse on exit 2");
    assert!(err.contains("refused-by-hook"), "err={err}");
}

/// 件3 层2：延迟接线——真实 manager **后**挂（复刻 gateway 在
/// loop 构建之后才 set 的时序），观察任务轮询到即包 wrapper；之后从 auditor
/// 槽取到的 manager 已是 wrapper（委托 verdict 通过 + Notification 脚本
/// 真实执行）。Arc::ptr_eq 判「槽位已不是裸 stub」即包装完成。
#[cfg(feature = "security")]
#[tokio::test]
async fn approval_observer_wraps_manager_that_appears_later() {
    use nemesis_security::auditor::{ApprovalManager, ApprovalVerdict};

    struct StubManager;
    impl ApprovalManager for StubManager {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict::approved())
        }
    }

    // wrapper 委托时应触发的 Notification 脚本（追加 marker、exit 0）。
    // BUG-20261223-023：只嵌文件名，落 cwd=project_dir（同 append_marker_cmd）。
    let tmp = tempfile::tempdir().expect("tempdir").keep();
    let marker = tmp.join("obs.marker");
    let name = marker
        .file_name()
        .expect("marker file name")
        .to_string_lossy();
    let cmd = if cfg!(windows) {
        format!("echo N1>>{name}")
    } else {
        format!("echo N1 >> {name}")
    };
    let doc = serde_json::json!({
        "hooks": { "Notification": [{ "hooks": [{ "type": "command", "command": cmd }] }] }
    })
    .to_string();
    let bridge = Arc::new(
        nemesis_agent::cc_hooks::CcHookBridge::from_json(&doc, tmp.clone()).expect("bridge"),
    );

    let plugin = Arc::new(nemesis_security::pipeline::SecurityPlugin::new(
        nemesis_security::pipeline::SecurityPluginConfig::default(),
    ));

    // manager 尚未挂——观察任务进入轮询窗口。
    super::spawn_approval_observer_once(Arc::clone(&bridge), Arc::clone(&plugin));

    // 200ms 后才挂真实 manager（复刻 runtime 装配时序：loop 构建之后）。
    let stub: Arc<dyn ApprovalManager> = Arc::new(StubManager);
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    plugin.auditor().set_approval_manager(Arc::clone(&stub));

    // 轮询等包装完成（槽位 Arc 不再指向裸 stub）。上限 ~5s。
    let mut wrapped = false;
    for _ in 0..100 {
        if let Some(mgr) = plugin.auditor().get_approval_manager()
            && !std::sync::Arc::ptr_eq(&mgr, &stub)
        {
            wrapped = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(wrapped, "observer never wrapped the late-arriving manager");

    // 包装后的槽位：调用一次 = 委托 verdict 通过 + Notification 脚本执行。
    let mgr = plugin
        .auditor()
        .get_approval_manager()
        .expect("wrapped slot");
    let verdict = mgr
        .request_approval_sync("r-1", "write_file", "/x", "high", "why", 30)
        .expect("delegated");
    assert!(verdict.approved);
    for _ in 0..100 {
        if std::fs::read_to_string(&marker)
            .map(|t| t.lines().filter(|l| !l.trim().is_empty()).count())
            .unwrap_or(0)
            >= 1
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        marker.exists(),
        "Notification must fire through the wrapped slot"
    );
}

/// 回归锁（2026-12-02 merge 重验实录）：判重必须按插件实例——先装配的
/// 插件接线成功后，不得阻止**另一个插件实例**的观察任务接线。旧进程级
/// WIRED 旗标下，全量套件里先装配者（ACP 会话测试路径）置位进程级旗标，
/// 其余插件的观察任务 spawn 即早退 → 永不包装（顺序干扰，单跑必绿 /
/// 全量必红）。两插件先后各走一遍接线，都须包装成功。
#[cfg(feature = "security")]
#[tokio::test]
async fn approval_observer_wires_distinct_plugins_independently() {
    use nemesis_security::auditor::{ApprovalManager, ApprovalVerdict};

    struct StubManager;
    impl ApprovalManager for StubManager {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict::approved())
        }
    }

    let tmp = tempfile::tempdir().expect("tempdir").keep();
    let doc = serde_json::json!({ "hooks": {} }).to_string();
    let bridge =
        Arc::new(nemesis_agent::cc_hooks::CcHookBridge::from_json(&doc, tmp).expect("bridge"));
    let stub: Arc<dyn ApprovalManager> = Arc::new(StubManager);

    for i in 0..2 {
        let plugin = Arc::new(nemesis_security::pipeline::SecurityPlugin::new(
            nemesis_security::pipeline::SecurityPluginConfig::default(),
        ));
        super::spawn_approval_observer_once(Arc::clone(&bridge), Arc::clone(&plugin));
        plugin.auditor().set_approval_manager(Arc::clone(&stub));

        let mut wrapped = false;
        for _ in 0..100 {
            if let Some(mgr) = plugin.auditor().get_approval_manager()
                && !std::sync::Arc::ptr_eq(&mgr, &stub)
            {
                wrapped = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            wrapped,
            "plugin #{i}: observer never wrapped its (distinct) plugin's manager"
        );
    }
}

// ===========================================================================
// Coverage 追加：装配旋钮臂——discipline 总开关 / small_model
// 通道 / spill retention 启动清扫 / agent_event_tx 观察钩 / pricing store
// 打开失败降级 / cluster_rpc + peers_fn 注册（集群 loop）。
// ===========================================================================

/// 带 event_tx 的 shared（观察钩 + ModeChanged 通道注入臂）：make_shared 的
/// 值形态（struct-update 语法要从 Arc 里拆字段做不到——Arc 不能 move out）。
fn base_shared(home: &std::path::Path) -> SharedResources {
    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let config_store = match nemesis_config::ConfigStore::load(&home.join("config.json")) {
        Ok(store) => Arc::new(store),
        Err(_) => Arc::new(nemesis_config::ConfigStore::from_config(
            nemesis_config::Config::default(),
            home.join("config.json"),
        )),
    };
    SharedResources {
        home: home.to_path_buf(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        config_store,
        ..Default::default()
    }
}

/// 主工厂旋钮矩阵：discipline 开 + small_model 可解析 + retention>0 +
/// event_tx 在场 → 全部装配臂命中，构建照常成功。
#[tokio::test]
async fn main_factory_wires_discipline_small_model_and_event_observers() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(
        &home,
        serde_json::json!({
            "agents": {
                "defaults": { "spill_retention_days": 3, "restrict_to_workspace": true },
                "discipline": { "enabled": true },
                "small_model": "mini-model"
            }
        }),
    );

    let (event_tx, _rx) = tokio::sync::broadcast::channel::<nemesis_types::agent::AgentEvent>(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_event_tx: Some(event_tx),
        skills_loader: Some(Arc::new(nemesis_skills::loader::SkillsLoader::new(
            home.to_string_lossy().as_ref(),
            home.join("global-skills").to_string_lossy().as_ref(),
            home.join("builtin-skills").to_string_lossy().as_ref(),
        ))),
        ..base_shared(&home)
    });

    let built = build_agent_loop(&shared).expect("knob-matrix config must build");
    assert!(built.tool_count() > 0);
    assert!(matches!(
        built.tier(),
        nemesis_types::capability::ModelTier::Mini
    ));
}

/// small_model 指向不存在条目 → warn + 跳过（不阻断构建，诚实回落主模型）。
#[tokio::test]
async fn main_factory_small_model_unresolvable_degrades_quietly() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(
        &home,
        serde_json::json!({ "agents": { "small_model": "ghost-small" } }),
    );
    let built = build_agent_loop(&make_shared(&home))
        .expect("unresolvable small model must not block build");
    assert!(built.tool_count() > 0);
}

/// 价目表打开失败（workspace/data 是文件）→ warn 降级，构建照常。
#[tokio::test]
async fn main_factory_pricing_store_open_failure_degrades() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(&home, serde_json::json!({}));
    std::fs::create_dir_all(home.join("workspace")).unwrap();
    std::fs::write(home.join("workspace").join("data"), b"not a dir").unwrap();
    let built = build_agent_loop(&make_shared(&home))
        .expect("pricing store open failure must degrade, not abort build");
    assert!(built.tool_count() > 0);
}

/// 集群工厂旋钮矩阵：discipline 开 + retention>0 + event_tx 观察钩 +
/// cluster_rpc 配置/闭包 + peers_fn → 注册臂全命中。
#[tokio::test]
async fn cluster_factory_wires_discipline_event_tx_rpc_and_peers() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    write_model_config(
        &home,
        serde_json::json!({
            "agents": {
                "defaults": { "spill_retention_days": 2, "restrict_to_workspace": true },
                "discipline": { "enabled": true }
            }
        }),
    );

    let (event_tx, _rx) = tokio::sync::broadcast::channel::<nemesis_types::agent::AgentEvent>(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        agent_event_tx: Some(event_tx),
        cluster_rpc_config: Some(nemesis_agent::loop_tools::ClusterRpcConfig {
            local_node_id: "test-node".to_string(),
            timeout_secs: 60,
            local_rpc_port: 0,
        }),
        cluster_rpc_call_fn: Some(Arc::new(
            |_node: &str, _method: &str, _payload: serde_json::Value| {
                Box::pin(async {
                    Err::<serde_json::Value, String>("offline test fixture".to_string())
                        as Result<serde_json::Value, String>
                })
                    as std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = Result<serde_json::Value, String>>
                                + Send,
                        >,
                    >
            },
        )
            as Arc<
                dyn Fn(
                        &str,
                        &str,
                        serde_json::Value,
                    ) -> std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = Result<serde_json::Value, String>>
                                + Send,
                        >,
                    > + Send
                    + Sync,
            >),
        cluster_peers_fn: Some(Arc::new(|| {
            Vec::new() as Vec<(String, String, Vec<String>)>
        })),
        ..base_shared(&home)
    });

    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "test-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    let (built, _config, observer) =
        build_cluster_agent_loop(&shared, cluster).expect("knob-matrix cluster build must succeed");
    assert!(built.tool_count() > 0);
    assert!(observer.is_some(), "cluster request logger observer 常开");
}

// ===========================================================================
// wave4 追加（coverage）：项目 loop 工厂 build_project_agent_loop 全家桶。
// 此前 tests 只钉了主工厂/集群工厂；项目工厂（~350 行）零覆盖。
// 与主工厂同源手法：tempdir home + 迷你模型 config，全部离线（provider
// 构造不出网），断言走 Ok/Err 面 + 公开 getter（tool_count/tier/
// workspace_root/session_store）。
// ===========================================================================

use crate::projects::registry::ProjectEntry;

/// 合法项目条目：tempdir 下的真实目录（工厂只做存在性防御）。
fn project_entry(dir: &std::path::Path) -> ProjectEntry {
    ProjectEntry {
        id: "proj-cov-1".to_string(),
        name: "CovProject".to_string(),
        path: dir.to_path_buf(),
        created_at: "2026-09-25T00:00:00Z".to_string(),
        instructions_trusted: true,
        extra_dirs: Vec::new(),
        missing_since: None,
    }
}

/// checkpoint 影子库目录派生：{main_ws}/logs/project_checkpoints/{pid}
/// （resolve_checkpoints_dir 的兄弟目录，不污染用户项目目录）。
#[test]
fn project_checkpoint_dir_derives_logs_sibling() {
    let tmp = tempfile::TempDir::new().unwrap();
    let main_ws = tmp.path().join("main-ws");
    let dir = project_checkpoint_dir(&main_ws, "proj-cov-1");
    assert!(
        dir.starts_with(&main_ws),
        "checkpoint dir must stay under main workspace: {dir:?}"
    );
    let lossy = dir.to_string_lossy().replace("\\", "/");
    assert!(
        lossy.contains("logs/project_checkpoints/proj-cov-1"),
        "checkpoint dir must be the logs sibling: {dir:?}"
    );
}

/// 项目工厂 happy path：discipline 开 + small_model 可解析 + event_tx 在场
/// + restrict 围栏强制 true → 构建成功，tier/workspace_root/会话存储就位。
#[tokio::test]
async fn project_factory_happy_path_wires_discipline_small_model_and_boundary() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    write_model_config(
        &home,
        serde_json::json!({
            "agents": {
                "defaults": { "restrict_to_workspace": true },
                "discipline": { "enabled": true },
                "small_model": "mini-model"
            }
        }),
    );
    let project_dir = tmp.path().join("user-project");
    std::fs::create_dir_all(&project_dir).unwrap();

    let (event_tx, _rx) = tokio::sync::broadcast::channel::<nemesis_types::agent::AgentEvent>(16);
    // security-off 时下方 security_plugin 注入块消失，mut 仅 security-on 用到。
    #[allow(unused_mut)]
    let mut shared = SharedResources {
        home: home.clone(),
        agent_event_tx: Some(event_tx),
        ..base_shared(&home)
    };
    // 生产形态 security_plugin 在场：项目 loop 纪律证伪臂经单一真相源
    // attach_discipline_falsification_hook 拿到 security 句柄
    // （BUG-20261107-001：此前项目 loop 裸 new() 横扫漏网——模型 authored
    // falsification_cmd 绕过规则层安全管线）。
    #[cfg(feature = "security")]
    {
        shared.security_plugin = Some(Arc::new(nemesis_security::pipeline::SecurityPlugin::new(
            nemesis_security::pipeline::SecurityPluginConfig::default(),
        )));
    }
    let shared = Arc::new(shared);

    let session_store = Arc::new(nemesis_agent::session::SessionStore::new_in_memory());
    let built = build_project_agent_loop(&shared, &project_entry(&project_dir), session_store)
        .expect("project factory must build offline");

    assert!(built.tool_count() > 0, "tools must be registered");
    assert!(matches!(
        built.tier(),
        nemesis_types::capability::ModelTier::Mini
    ));
    assert_eq!(
        built.workspace_root().as_deref(),
        Some(project_dir.as_path()),
        "指令链/spill 围栏根必须锚项目目录"
    );
    assert!(
        built.session_store().is_some(),
        "session store must be attached"
    );
}

/// 纪律证伪 hook 装配单一真相源（BUG-20261107-001 项目 loop 横扫补齐收口）：
/// security_plugin 在场 / 缺席两臂都能挂上且不破坏 loop。行为级阻断语义
/// （deny→SECURITY BLOCKED / 裸 new 不拦）由 nemesis-agent discipline
/// 测试钉死；本层守「装配收敛」——主/集群/项目三工厂旋钮矩阵测试全部经
/// attach_discipline_falsification_hook 走本 helper，新 loop 装配纪律臂
/// 再散写内联双臂（漂移温床）即偏离单一真相源。
#[tokio::test]
async fn discipline_falsification_hook_helper_attaches_with_and_without_security() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    let state = nemesis_agent::discipline::DisciplineState::new(true, home.clone(), true);

    // 臂 1：security_plugin 在场（gateway 生产形态）。
    #[cfg(feature = "security")]
    {
        let shared = Arc::new(SharedResources {
            security_plugin: Some(Arc::new(nemesis_security::pipeline::SecurityPlugin::new(
                nemesis_security::pipeline::SecurityPluginConfig::default(),
            ))),
            ..base_shared(&home)
        });
        let loop_a = fresh_unwired_loop();
        super::attach_discipline_falsification_hook(&loop_a, &state, &shared);
    }

    // 臂 2：security_plugin 缺席（security.enabled=false / 测试 Default）。
    let loop_b = fresh_unwired_loop();
    super::attach_discipline_falsification_hook(&loop_b, &state, &base_shared(&home));
}

/// 项目目录消失 → 诚实 bail（manager 侧 warn + skip 的上游信号）。
#[tokio::test]
async fn project_factory_bails_when_project_dir_missing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    write_model_config(&home, serde_json::json!({}));
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        ..base_shared(&home)
    });
    let ghost_dir = tmp.path().join("no-such-project");
    let err = match build_project_agent_loop(
        &shared,
        &project_entry(&ghost_dir),
        Arc::new(nemesis_agent::session::SessionStore::new_in_memory()),
    ) {
        Err(e) => e,
        Ok(_) => panic!("missing project dir must bail"),
    };
    assert!(err.to_string().contains("执行根目录不存在"), "err: {err}");
}

/// 主 config.json 损坏 → bail（与主工厂的 NullProvider 降级不同：项目工厂
/// 对 load_config Err 是硬失败——项目 loop 无配置无处落锚）。
#[tokio::test]
async fn project_factory_bails_when_config_unloadable() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.json"), "{ not valid json").unwrap();
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        ..base_shared(&home)
    });
    let project_dir = tmp.path().join("user-project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let err = match build_project_agent_loop(
        &shared,
        &project_entry(&project_dir),
        Arc::new(nemesis_agent::session::SessionStore::new_in_memory()),
    ) {
        Err(e) => e,
        Ok(_) => panic!("corrupt config must bail"),
    };
    assert!(
        err.to_string().contains("Failed to load config"),
        "err: {err}"
    );
}

/// small_model 指向不存在条目 → warn + 跳过（构建照常成功）。
#[tokio::test]
async fn project_factory_small_model_unresolvable_degrades_quietly() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    write_model_config(
        &home,
        serde_json::json!({ "agents": { "small_model": "ghost-small" } }),
    );
    let project_dir = tmp.path().join("user-project");
    std::fs::create_dir_all(&project_dir).unwrap();
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        ..base_shared(&home)
    });
    let built = build_project_agent_loop(
        &shared,
        &project_entry(&project_dir),
        Arc::new(nemesis_agent::session::SessionStore::new_in_memory()),
    )
    .expect("unresolvable small model must not block project build");
    assert!(built.tool_count() > 0);
}

// -------------------------------------------------------------------------
// Wave5 batch3: agent_factory 深水区 —— 项目 spawn 闭包矩阵
// （未知档位 / background 诚实拒绝 / 前台全链）、 后台路径 bus 回灌
// （error 完成 + cancelled 升级失败）、集群工厂降级臂（模型解析失败 /
// provider 构造失败 warn / approval_slot 缺席 warn）。
// -------------------------------------------------------------------------

/// 项目 spawn 夹具：同 spawn_fixture 但注入 inject_project_spawn_fn
///（experts=None——无专家面路径由专家矩阵用例另行覆盖）。
fn project_spawn_fixture(
    doc: &str,
) -> (
    Arc<nemesis_agent::r#loop::AgentLoop>,
    Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>>,
) {
    let tmp = tempfile::tempdir().expect("tempdir").keep();
    project_spawn_fixture_in(doc, &tmp)
}

/// 同 [`project_spawn_fixture`]，project_dir 由调用方指定（marker 测试单一
/// kept tempdir 兼任桥目录与 marker 位，BUG-20261223-023 同 [`spawn_fixture_in`]）。
fn project_spawn_fixture_in(
    doc: &str,
    project_dir: &std::path::Path,
) -> (
    Arc<nemesis_agent::r#loop::AgentLoop>,
    Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>>,
) {
    let bridge = Arc::new(
        nemesis_agent::cc_hooks::CcHookBridge::from_json(doc, project_dir.to_path_buf())
            .expect("bridge"),
    );
    let loop_arc = Arc::new(fresh_unwired_loop());
    let slot: Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>> =
        Arc::new(std::sync::OnceLock::new());
    let bus = Arc::new(nemesis_bus::MessageBus::new());
    super::inject_project_spawn_fn(
        &loop_arc,
        &slot,
        Some(bridge),
        &bus,
        "project:t1",
        None,
        test_reloader(),
    );
    (loop_arc, slot)
}

/// 项目专家派发夹具：合成 ExpertsHandle 注入 project spawn 闭包。resolve
/// 命中任意非 ghost key（ghost* = 未知专家 Err，钉闭包错误上抛臂）；预检
/// 策略矩阵归 SpawnTool/nemesis-agent 套件，这里只钉执行面接线。
fn project_expert_spawn_fixture(
    doc: &str,
) -> (
    Arc<nemesis_agent::r#loop::AgentLoop>,
    Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>>,
) {
    let tmp = tempfile::tempdir().expect("tempdir").keep();
    let bridge =
        Arc::new(nemesis_agent::cc_hooks::CcHookBridge::from_json(doc, tmp).expect("bridge"));
    let loop_arc = Arc::new(fresh_unwired_loop());
    let slot: Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>> =
        Arc::new(std::sync::OnceLock::new());
    let bus = Arc::new(nemesis_bus::MessageBus::new());
    let resolve: nemesis_agent::loop_tools::ExpertResolveFn = std::sync::Arc::new(|key: &str| {
        if key.starts_with("ghost") {
            return Err(format!("Unknown expert '{key}'. Hired experts: rust-guru."));
        }
        Ok(nemesis_agent::loop_tools::ExpertDispatch::fenced(
            key.trim().to_lowercase(),
            key.to_string(),
            format!("EXPERT_PROMPT_OF_{key}"),
            String::new(),
        ))
    });
    let handle = nemesis_agent::loop_tools::ExpertsHandle {
        roster: std::sync::Arc::new(|| nemesis_agent::loop_tools::ExpertsRoster {
            experts: Vec::new(),
            default_name: "默认子代理".to_string(),
        }),
        resolve,
        policy: std::sync::Arc::new(nemesis_agent::loop_tools::ExpertsPolicy::default),
    };
    super::inject_project_spawn_fn(
        &loop_arc,
        &slot,
        Some(bridge),
        &bus,
        "project:t1",
        Some(handle),
        test_reloader(),
    );
    (loop_arc, slot)
}

/// 项目 spawn 闭包矩阵①：未知档位诚实 Err（防御纵深臂，先于 Start 钩子）；
/// ②background=true 走后台路径返回 marker（解锁——spec loop
/// continuation manager 已接线，后台子代理在本 loop 闭合，不再拒绝）。
#[tokio::test]
async fn project_spawn_closure_rejects_unknown_profile_and_background() {
    let doc = serde_json::json!({ "hooks": {} }).to_string();
    let (_loop_arc, slot) = project_spawn_fixture(&doc);
    let spawn = slot.get().expect("closure injected");
    let err = spawn(
        "p-agent",
        "task",
        "",
        "",
        "",
        "bogus-profile",
        1,
        false,
        "",
        "",
        "",
        "",
        "",
    )
    .await
    .expect_err("unknown profile must be refused");
    assert!(err.contains("Unknown tools profile"), "err={err}");
    let marker = spawn(
        "p-agent", "task", "", "", "", "readonly", 1, true, "", "", "", "", "",
    )
    .await
    .expect("background spawn returns marker in project mode (D7)");
    assert!(marker.starts_with("__BG_SPAWN__:"), "marker={marker}");
}

/// 项目 spawn 前台全链：Start 放行 → run_detached（stub LLM 失败）→
/// Stop 观察型落 marker（failed 态）→ 原 Err 上抛。
#[tokio::test]
async fn project_spawn_closure_foreground_runs_and_fires_stop() {
    // 单一 kept tempdir 兼任桥 project_dir 与 marker 位（BUG-20261223-023 同
    // spawn_closure_foreground 注记：相对名 marker 落 hook cwd，断言读同一位）。
    let tmp = tempfile::tempdir().expect("tempdir").keep();
    let start_marker = tmp.join("p_start.txt");
    let stop_marker = tmp.join("p_stop.txt");
    let doc = serde_json::json!({
        "hooks": {
            "SubagentStart": [{ "hooks": [{ "type": "command", "command": append_marker_cmd(&start_marker) }] }],
            "SubagentStop": [{ "hooks": [{ "type": "command", "command": append_marker_cmd(&stop_marker) }] }]
        }
    })
    .to_string();
    let (loop_arc, slot) = project_spawn_fixture_in(&doc, &tmp);
    let _keep_alive = loop_arc;
    let spawn = slot.get().expect("closure injected");
    let result = spawn(
        "p-agent", "task", "", "", "", "readonly", 1, false, "", "", "", "", "",
    )
    .await;
    assert!(result.is_err(), "stub provider never chats: {result:?}");
    assert_eq!(
        marker_lines_of(&start_marker),
        1,
        "SubagentStart must fire before the detached run"
    );
    assert!(
        marker_lines_of(&stop_marker) >= 1,
        "SubagentStop must fire after the detached run (failed 态)"
    );
}

/// 项目专家派发（2026-11-16 放开 v1 边界）：点名专家越过闸（stub provider
/// 失败 ≠ 拒绝文案），注册表条目带改写后的 `expert:<slug>` + 宿主形态。
/// 可见性断言走全局注册表而非钩子 payload 捕获——hook 经 cmd /C 执行，
/// MSYS PATH 下 `find`/文本管道类写法平台/环境脆，注册表是同一事实源
///（SubagentBegin 的 agent_id 即改写后的值）。
#[tokio::test]
async fn project_spawn_expert_dispatch_passes_gate_and_rewrites_agent_id() {
    let doc = serde_json::json!({ "hooks": {} }).to_string();
    let (loop_arc, slot) = project_expert_spawn_fixture(&doc);
    let _keep_alive = loop_arc;
    let spawn = slot.get().expect("closure injected");
    let err = spawn(
        "p-agent",
        "task",
        "",
        "",
        "",
        "readonly",
        1,
        false,
        "",
        "",
        "rust-guru",
        "",
        "",
    )
    .await
    .expect_err("stub provider never chats");
    assert!(
        !err.contains("experts are only available"),
        "专家派发必须越过 v1 闸: {err}"
    );
    // 注册表可见性：agent_id 改写 expert:<slug> + 宿主形态 project:*。
    // 全局注册表进程内共享（并行测试只产生空 expert 条目），按改写后的
    // agent_id 过滤无撞车。
    let entry = nemesis_agent::subagent_registry::global()
        .list()
        .into_iter()
        .find(|t| t.agent_id == "expert:rust-guru")
        .expect("registry entry with rewritten expert agent_id");
    assert_eq!(entry.loop_origin, "project:t1");
    assert!(!entry.background);
}

/// 项目自拟提示词（ad-hoc）派发：非空 prompt 走同一管线越过 v1 闸。
#[tokio::test]
async fn project_spawn_prompt_adhoc_passes_gate() {
    let doc = serde_json::json!({ "hooks": {} }).to_string();
    let (loop_arc, slot) = project_expert_spawn_fixture(&doc);
    let _keep_alive = loop_arc;
    let spawn = slot.get().expect("closure injected");
    let err = spawn(
        "p-agent",
        "task",
        "",
        "",
        "",
        "readonly",
        1,
        false,
        "",
        "",
        "",
        "你是资深数据工程师",
        "",
    )
    .await
    .expect_err("stub provider never chats");
    assert!(
        !err.contains("ad-hoc prompt dispatch") && !err.contains("experts are only available"),
        "prompt 派发必须越过 v1 闸: {err}"
    );
}

/// 项目 loop 无专家 handle（headless/测试缺省）：点名诚实 Err，不静默回落
/// 默认子代理。
#[tokio::test]
async fn project_spawn_expert_without_handle_honest_error() {
    let doc = serde_json::json!({ "hooks": {} }).to_string();
    let (_loop_arc, slot) = project_spawn_fixture(&doc);
    let spawn = slot.get().expect("closure injected");
    let err = spawn(
        "p-agent",
        "task",
        "",
        "",
        "",
        "readonly",
        1,
        false,
        "",
        "",
        "rust-guru",
        "",
        "",
    )
    .await
    .expect_err("None handle must honestly refuse");
    assert!(
        err.contains("experts are not configured on this loop"),
        "err={err}"
    );
}

/// 项目专家派发：resolve 失败（未知 slug）原始错误上抛（降级分流归
/// SpawnTool 预检，闭包不重复降级——同主 spawn）。
#[tokio::test]
async fn project_spawn_expert_resolve_error_propagates() {
    let doc = serde_json::json!({ "hooks": {} }).to_string();
    let (_loop_arc, slot) = project_expert_spawn_fixture(&doc);
    let spawn = slot.get().expect("closure injected");
    let err = spawn(
        "p-agent",
        "task",
        "",
        "",
        "",
        "readonly",
        1,
        false,
        "",
        "",
        "ghost-expert",
        "",
        "",
    )
    .await
    .expect_err("unknown expert must surface the resolver error");
    assert!(err.contains("Unknown expert 'ghost-expert'"), "err={err}");
}

/// 带 bus 的主 spawn 夹具（后台回灌断言需要订阅 bus）。
fn bg_spawn_fixture(
    doc: &str,
) -> (
    Arc<nemesis_agent::r#loop::AgentLoop>,
    Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>>,
    Arc<nemesis_bus::MessageBus>,
) {
    let tmp = tempfile::tempdir().expect("tempdir").keep();
    let bridge =
        Arc::new(nemesis_agent::cc_hooks::CcHookBridge::from_json(doc, tmp).expect("bridge"));
    let loop_arc = Arc::new(fresh_unwired_loop());
    let slot: Arc<std::sync::OnceLock<nemesis_agent::loop_tools::SpawnFn>> =
        Arc::new(std::sync::OnceLock::new());
    let bus = Arc::new(nemesis_bus::MessageBus::new());
    super::inject_spawn_fn(&loop_arc, &slot, &bus, Some(bridge), None, test_reloader());
    (loop_arc, slot, bus)
}

/// 后台路径完成回灌①：后台任务跑完（stub LLM 失败）→ bus 出现
/// `subagent_continuation:{task_id}` system 消息，metadata.status=error。
#[tokio::test]
async fn background_spawn_publishes_error_continuation_to_bus() {
    let doc = serde_json::json!({
        "hooks": {
            "SubagentStart": [{ "hooks": [{ "type": "command", "command": "exit 0" }] }]
        }
    })
    .to_string();
    let (loop_arc, slot, bus) = bg_spawn_fixture(&doc);
    let mut rx = bus.subscribe_inbound();
    let _keep_alive = loop_arc.clone();
    let spawn = slot.get().expect("closure injected");
    let marker = spawn(
        "b-agent", "bg task", "", "", "", "readonly", 1, true, "", "", "", "", "",
    )
    .await
    .expect("background spawn returns marker");
    assert!(marker.starts_with("__BG_SPAWN__:"), "marker={marker}");
    let msg = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
        .await
        .expect("continuation message must arrive")
        .expect("bus deliver");
    assert!(
        msg.sender_id
            .starts_with(nemesis_types::constants::SUBAGENT_CONTINUATION_PREFIX),
        "sender_id={}",
        msg.sender_id
    );
    assert_eq!(msg.channel, "system");
    assert_eq!(
        msg.metadata.get("status").map(String::as_str),
        Some("error"),
        "stub LLM 失败 → status=error"
    );
}

/// 后台路径完成回灌②：spawn 后 loop 已亡（drop 强引用）→ upgrade 失败
/// 「cancelled」形态，metadata.error 带 loop-is-gone 文案（回灌照发——恢复端
/// 诚实知道任务没跑成）。
#[tokio::test]
async fn background_spawn_publishes_cancelled_when_loop_dropped() {
    let doc = serde_json::json!({
        "hooks": {
            "SubagentStart": [{ "hooks": [{ "type": "command", "command": "exit 0" }] }]
        }
    })
    .to_string();
    let (loop_arc, slot, bus) = bg_spawn_fixture(&doc);
    let mut rx = bus.subscribe_inbound();
    let spawn = slot.get().expect("closure injected");
    let marker = spawn(
        "c-agent", "bg task", "", "", "", "readonly", 1, true, "", "", "", "", "",
    )
    .await
    .expect("background spawn returns marker");
    assert!(marker.starts_with("__BG_SPAWN__:"), "marker={marker}");
    drop(loop_arc); // Weak 升级必败 → cancelled 路径
    let msg = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
        .await
        .expect("continuation message must arrive even when cancelled")
        .expect("bus deliver");
    assert_eq!(
        msg.metadata.get("status").map(String::as_str),
        Some("error")
    );
    let err_text = msg.metadata.get("error").map(String::as_str).unwrap_or("");
    assert!(
        err_text.contains("agent loop is gone"),
        "cancelled 形态必须带 loop-is-gone 文案，err={err_text}"
    );
}

/// 集群工厂降级臂：config 指向不存在模型 → 解析 Err 降级（NullProvider
/// 形态）→ 工厂照常建成（worker 无模型不掉线）。
#[tokio::test]
async fn cluster_factory_degrades_when_model_unresolvable() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    let cfg = serde_json::json!({
        "agents": { "defaults": { "llm": "ghost-model" } },
        "model_list": []
    });
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();

    let shared = Arc::new(base_shared(&home));
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "test-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    let (_loop, config, _observer) =
        build_cluster_agent_loop(&shared, cluster).expect("降级装配必须成功（NullProvider）");
    assert_eq!(config.model, "ghost-model", "降级保留 llm_ref 名");
}

/// approval_slot 预填用的最小桩管理器（is_running=false = 永不真弹窗）。
/// （批 0 编译裁剪：与唯一消费方 cluster_factory_provider_create_warn_and_
/// approval_gate_wired 同三重门，security-off 下不留孤儿。）
#[cfg(all(feature = "desktop", feature = "memory", feature = "security"))]
struct SlotStubMgr;

#[cfg(all(feature = "desktop", feature = "memory", feature = "security"))]
impl nemesis_security::auditor::ApprovalManager for SlotStubMgr {
    fn is_running(&self) -> bool {
        false
    }
    fn request_approval_sync(
        &self,
        _request_id: &str,
        _operation: &str,
        _target: &str,
        _risk_level: &str,
        _reason: &str,
        _timeout_secs: u64,
    ) -> Result<nemesis_security::auditor::ApprovalVerdict, String> {
        Err("stub never approves".to_string())
    }
}

/// 集群工厂 provider 构造失败 warn 臂 + memory 审批闸装配（BUG-20261130-104）：
/// model 条目 protocol 未知 → create Err → or_null 降级 warn；security+memory
/// 在场 → executor stash 之后挂 `GatewayMemoryGate::from_slot`。approval_slot
/// 预填 =「先建槽后填」生产形态（from_slot 延迟解析，预填/留空不影响装配）；
/// 本测断言闸在场，与 asm02（槽空 boot 时序形态）互补——旧装配双缺陷（挂载
/// 先于 executor stash 静默 no-op + 构建期槽急读）在此形态下闸同样恒缺席，
/// 彼时本测只验「不 panic」测不出来。
#[cfg(all(feature = "desktop", feature = "memory", feature = "security"))]
#[tokio::test]
async fn cluster_factory_provider_create_warn_and_approval_gate_wired() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();
    let cfg = serde_json::json!({
        "agents": { "defaults": { "llm": "mini-model" } },
        "model_list": [{
            "model_name": "mini-model",
            "model": "openai/gpt-fake",
            "api_key": "k",
            "api_base": "http://127.0.0.1:9",
            "protocol": "bogus-wire"
        }]
    });
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();

    let mut shared_res = base_shared(&home);
    let plugin = crate::security::security_setup::build_security_plugin_with(&home, true)
        .await
        .expect("security plugin must build offline");
    let mem_cfg = nemesis_memory::manager::Config::new(home.join("workspace").join("memory"));
    shared_res.memory_manager = Some(Arc::new(nemesis_memory::manager::MemoryManager::new(
        &mem_cfg,
    )));
    shared_res.security_plugin = Some(plugin);
    let shared = Arc::new(shared_res);
    // approval_slot 预填（先建槽后填的生产形态；装配不读槽——闸 approve
    // 时点才经 from_slot 解析）。
    let mgr: Arc<dyn nemesis_security::auditor::ApprovalManager> = Arc::new(SlotStubMgr);
    *shared.approval_slot.write() = Some(mgr);

    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "test-node".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    let (_loop, _config, _observer) =
        build_cluster_agent_loop(&shared, cluster).expect("bogus protocol → NullProvider 降级装配");

    // 闸必须在场（BUG-20261130-104）：executor 已 stash 且审批闸挂上。
    let exec = _loop
        .memory_executor()
        .expect("cluster loop must stash memory executor when memory_manager is present");
    assert!(
        exec.approval_gate().is_some(),
        "集群 loop memory 审批闸必须在场（BUG-20261130-104，approval_slot 预填形态）"
    );
}

/// （机制加固）锚点根单一真相源契约：同一部署形态下
/// 锚点主根（resolve_anchor_root）== SharedResources 解析根（装配点
/// post_agent.rs 的填充来源）== canonical 布局（nemesis_path::workspace_dir，
/// PathManager / cluster_init 合并收件箱同源）== 合并收件箱父目录，
/// 四者字节一致。显式覆盖形态（headless --workspace）下 workspace_dir()
/// 跟随覆盖——这正是「禁止各消费点从 home 手拼」的根据：手拼根在覆盖
/// 形态下与真实工作区脱钩（假红的结构性根源）。
// BUG-20261219-022：board::review 依赖 board+cluster，随闸（cluster-only 配置下测试目标可编译）。
#[cfg(all(feature = "board", feature = "cluster"))]
#[test]
fn anchor_root_contract_single_source() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().to_path_buf();

    // gateway 装配形态（agent_build.rs：canonical 显式写出）。
    let shared = base_shared(&home);
    let cluster = Arc::new(nemesis_cluster::cluster::Cluster::new(ClusterConfig {
        node_id: "n1".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: Vec::new(),
        node_name: String::new(),
    }));
    let deps = crate::board::review::BoardReviewDeps {
        store: Arc::new(
            nemesis_board::BoardStore::open(&tmp.path().join("board.db"), "NB").unwrap(),
        ),
        // 装配点契约：post_agent.rs 用 workspace_dir() 填 BoardReviewDeps。
        workspace: shared.workspace_dir(),
        home: home.clone(),
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
        identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(cluster.clone())),
        cluster,
        estop: Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: Arc::new(std::sync::Mutex::new(Vec::new())),
        selfcheck: crate::board::review::SelfcheckRegistry::new(),
        playtest: crate::board::review::PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    };

    // ① 锚点主根 == SharedResources 解析根。
    assert_eq!(
        crate::board::review::resolve_anchor_root(&deps),
        shared.workspace_dir(),
        "锚点主根必须与装配点解析根字节一致"
    );
    // ② canonical 布局（PathManager / cluster_init 合并收件箱同源）== 同一根。
    assert_eq!(
        nemesis_path::workspace_dir(&home),
        shared.workspace_dir(),
        "canonical 布局必须与解析根字节一致（gateway 恒 canonical）"
    );
    // ③ 合并收件箱（<ws>/cluster/inbox）父目录 == 同一根。
    assert_eq!(
        nemesis_path::cluster_dir_in_workspace(&shared.workspace_dir())
            .parent()
            .unwrap(),
        shared.workspace_dir(),
        "合并收件箱必须挂在同一工作区根下"
    );

    // ④ 显式覆盖形态：workspace_dir() 跟随覆盖——canonical 手拼不跟随，
    //    这就是禁手拼的根据。
    let overridden = SharedResources {
        home: home.clone(),
        workspace: tmp.path().join("custom-ws"),
        ..base_shared(&home)
    };
    assert_eq!(
        overridden.workspace_dir(),
        tmp.path().join("custom-ws"),
        "显式覆盖必须优先于 canonical 回退"
    );
    assert_ne!(
        overridden.workspace_dir(),
        nemesis_path::workspace_dir(&home),
        "覆盖形态下手拼 canonical 根与真实工作区脱钩（A10 根因）"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261212-106：集群 loop editor 围栏闸 off 档漏门控（helper 裁决面）
// ---------------------------------------------------------------------------

// BUG-20261219-022：两个 helper 的消费方全部随 security 闸，随闸（免 security 关的裁剪配置下死代码告警）。
#[cfg(feature = "security")]
fn write_config_with_security_level(home: &std::path::Path, level: &str) {
    let cfg = serde_json::json!({
        "security": { "level": level },
        "agents": { "defaults": { "llm": "mini-model", "max_tool_iterations": 5 } },
        "model_list": [{
            "model_name": "mini-model",
            "model": "testai/mini-model",
            "api_key": "test-key",
            "api_base": "http://127.0.0.1:9",
            "model_tier": "mini"
        }]
    });
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();
}

#[cfg(feature = "security")]
fn gate_test_home(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nb_cluster_gate_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(feature = "security")]
#[tokio::test]
async fn cluster_editor_gate_off_level_is_none() {
    // shared 插件 Arc 供体（basic home 同 security_level_tests 助手形态）。
    let basic_src = gate_test_home("basic_src");
    write_config_with_security_level(&basic_src, "basic");
    let plugin = crate::security::security_setup::build_security_plugin(&basic_src)
        .await
        .expect("basic home assembles security plugin");

    let off_home = gate_test_home("off");
    write_config_with_security_level(&off_home, "off");
    let shared_off = Arc::new(SharedResources {
        home: off_home.clone(),
        security_plugin: Some(plugin.clone()),
        ..Default::default()
    });
    assert!(
        super::cluster::cluster_editor_gate(&shared_off).is_none(),
        "BUG-20261212-106：off 档 editor 闸随管线关（None），shared Arc 在场也不得保持活性"
    );

    // 基线臂：非 off 档闸在场（裁决只动 off 臂，其余字节不变）。
    let basic_home = gate_test_home("basic");
    write_config_with_security_level(&basic_home, "basic");
    let shared_basic = Arc::new(SharedResources {
        home: basic_home,
        security_plugin: Some(plugin),
        ..Default::default()
    });
    assert!(
        super::cluster::cluster_editor_gate(&shared_basic).is_some(),
        "非 off 档闸在场（行为不变）"
    );

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&basic_src);
    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&off_home);
}

// ---------------------------------------------------------------------------
// BUG-20261212-108：主 loop spill 根锚声明工作区（run --workspace 同一
// 工作区概念——此前锚 home workspace，spill 落主 home）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn main_loop_spill_root_follows_workspace_override() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    write_mini_model_config(&home);
    let override_ws = tmp.path().join("declared-ws");
    std::fs::create_dir_all(&override_ws).unwrap();

    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        workspace: override_ws.clone(),
        agent_outbound_tx: outbound_tx,
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        ..Default::default()
    });
    let built = build_agent_loop(&shared).expect("main loop builds with workspace override");
    assert_eq!(
        built.spill_root_path(),
        Some(override_ws.join("logs").join("spill")),
        "BUG-20261212-108：spill 根锚声明工作区（workspace 覆盖优先）"
    );
}

#[test]
fn max_turns_from_config_domain() {
    // BUG-20261227-067：i64 → u32 装配收敛单一真相源——负值/0 = 不限
    // （0 哨兵）；正值超 u32::MAX 钳 MAX 不回绕（裸 as u32 会把
    // 2^32+10 静默变 10 = 轮次预算语义反转）。
    assert_eq!(crate::agent_factory::max_turns_from_config(0), 0);
    assert_eq!(crate::agent_factory::max_turns_from_config(-5), 0);
    assert_eq!(crate::agent_factory::max_turns_from_config(10), 10);
    assert_eq!(
        crate::agent_factory::max_turns_from_config(u32::MAX as i64),
        u32::MAX
    );
    assert_eq!(
        crate::agent_factory::max_turns_from_config(u32::MAX as i64 + 10),
        u32::MAX,
        "超域正值钳 MAX，不得回绕成小值"
    );
}
