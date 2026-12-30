//! 项目 loop 工厂测试（2026-09-08）。
//!
//! 覆盖：构建成功 + 两 loop 共有工具 schema 字节一致（prompt cache 契约）+
//! cluster_rpc 剥离 + checkpoint 影子库两形态（.git 项目 / 纯目录）零污染 +
//! 目录缺失诚实拒绝。
//!
//! 独立夹具（不复用 tests.rs 的 write_mini_model_config——那边的模块顶有
//! `#![cfg(feature = "cluster")]`，跨模块引用会把本模块也锁到 cluster 门上）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{SharedResources, build_agent_loop, build_project_agent_loop, project_checkpoint_dir};
use crate::projects::registry::ProjectEntry;
use nemesis_agent::checkpoint::CheckpointBackend;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

/// 唯一临时目录（Windows SystemTime tick 粒度粗——键加 AtomicU64 序号 +
/// pid，绝不只靠时钟；见 memory test-isolation-debt 第 4 例）。
///
/// 名字长度刻意收窄（BUG-20261231-005）：libgit2 2.0（git2 0.22）把
/// repo 目录路径预算收到 MAX_PATH − ("objects/pack/pack-.pack.lock" +
/// SHA-256 hex 64) = 168 字符（1.9 时代 SHA-1 40 位时为 192）。旧名
/// nanos 19 位 + 长前缀让 recspec 用例批量（seq 到两位数）压线 169 > 168
/// → init_shadow 诚实回落 JSON → backend 断言红；单跑 seq 一位数 168
/// 压线绿，CI 短用户名更短恒绿——只有本地批量红。millis 13 位 + 短前缀
/// 把最深路径收到 ~153，余量 15 字符。唯一性三层保障：pid 单机唯一 +
/// seq 进程内原子递增 + millis 防跨轮 pid 复用撞残留。
fn unique_home(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "nb_pf_{tag}_{}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        seq
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// mini 档模型 config（provider 离线构造安全：create_provider 只建 client
/// 结构，不发网络请求）。
fn write_mini_model_config(home: &Path) {
    let cfg = serde_json::json!({
        "agents": { "defaults": { "llm": "mini-model", "max_tool_iterations": 5 } },
        "model_list": [ {
            "model_name": "mini-model",
            "model": "testai/mini-model",
            "api_key": "test-key",
            "api_base": "http://127.0.0.1:9",
            "model_tier": "mini"
        } ]
    });
    std::fs::write(
        home.join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
}

fn entry_for(id: &str, dir: &Path) -> ProjectEntry {
    ProjectEntry {
        id: id.to_string(),
        name: "测试项目".to_string(),
        path: dir.to_path_buf(),
        created_at: "2026-09-08T00:00:00Z".to_string(),
        instructions_trusted: true,
        extra_dirs: Vec::new(),
        missing_since: None,
    }
}

/// SharedResources：离线默认件套 + cluster_rpc 配置（逼主 loop 注册
/// cluster_rpc，验证项目 loop 的剥离面）。
fn shared_for(home: &Path) -> Arc<SharedResources> {
    Arc::new(shared_resources_for(home))
}

/// 非 Arc 形态（供测试按需覆盖单字段后自行包装，如 forge 注入回归锁）。
fn shared_resources_for(home: &Path) -> SharedResources {
    SharedResources {
        home: home.to_path_buf(),
        cluster_rpc_config: Some(nemesis_agent::loop_tools::ClusterRpcConfig::default()),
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
        ..Default::default()
    }
}

fn dir_names(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .collect()
}

// ---------------------------------------------------------------------------
// 工厂构建 + schema 字节一致
// ---------------------------------------------------------------------------

#[tokio::test]
async fn project_factory_builds_loop_with_byte_identical_shared_schemas() {
    let home = unique_home("build");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let shared = shared_for(&home);

    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let session_store = main_loop
        .session_store()
        .cloned()
        .expect("main loop carries session store");
    let project_loop = build_project_agent_loop(
        &shared,
        &entry_for("p_factory01", &project_dir),
        session_store,
    )
    .expect("project loop builds");

    // 共享主 SessionStore：项目 loop 持有的 Arc 与主 loop 同一实例。
    let project_store = project_loop
        .session_store()
        .cloned()
        .expect("project loop carries session store");
    assert!(
        Arc::ptr_eq(
            &project_store,
            main_loop.session_store().expect("main store")
        ),
        "project loop must share the MAIN session store Arc"
    );

    // prompt cache 契约：项目 loop 的每个工具都必须存在于主 loop 且
    // parameters() 输出完全一致（serde_json::Value 相等 = schema 语义逐
    // 字节一致）。
    let project_tools = project_loop.tool_names();
    assert!(
        project_tools.len() > 10,
        "project loop should register the shared tool set, got {project_tools:?}"
    );
    for name in &project_tools {
        let p = project_loop.tool_parameters(name).expect("project schema");
        let m = main_loop
            .tool_parameters(name)
            .unwrap_or_else(|| panic!("tool '{name}' in project loop but not in main loop"));
        assert_eq!(p, m, "schema drift for tool '{name}'");
    }

    // 剥离面：cluster_rpc 只在主 loop（fixture 配了 cluster_rpc_config）。
    assert!(
        main_loop.tool_names().iter().any(|n| n == "cluster_rpc"),
        "fixture main loop should carry cluster_rpc"
    );
    assert!(
        !project_tools.iter().any(|n| n == "cluster_rpc"),
        "project loop must NOT register cluster_rpc (R1)"
    );

    // 核心交集抽样（schema 一致性已由上方全量循环覆盖，这里钉在场性）。
    for core in ["exec", "read_file", "write_file", "edit_file"] {
        assert!(
            project_tools.iter().any(|n| n == core),
            "core tool '{core}' missing from project loop"
        );
    }

    // 急停同源：项目 loop 绑的是 shared.estop 同一 Arc（estop 冻结两 loop）。
    // （绑定行为由 set_estop(shared.estop) 保证；Arc 同源性在 / 的
    // 行为级测试观察。）
}

/// BUG-20261216-002 回归锁：项目 loop 必须挂 forge 记录面 + forge 工具。
///
/// 原病害：2026-09-08 剥离清单把 forge 捆进「skills/forge 不挂项目 loop」，
/// 且 AgentLoop::new 恒 forge:None（记录面唯一入口是 late-binding
/// set_forge，spec 路径无人调用）→ 项目会话/自建 agent 的全部工具调用
/// 经验/轨迹零记录，自学习永远收不到料（设备实锤：开关打开后 129 个
/// 全是项目会话的任务，experiences.jsonl 从未创建）。2026-12-16 与主
/// loop 对齐：工具（forge_executor）+ 记录（set_forge）双开。
#[cfg(feature = "forge")]
#[tokio::test]
async fn project_loop_carries_forge_recording_and_tool() {
    let home = unique_home("forge");
    // big 档夹具（空白名单=不过滤）：mini 档 tier 白名单会把 forge 工具
    // 连同主 loop 一起滤掉，工具面断言会失去区分度。
    std::fs::write(
        home.join("config.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "agents": { "defaults": { "llm": "mini-model", "max_tool_iterations": 5 } },
            "model_list": [ {
                "model_name": "mini-model",
                "model": "testai/mini-model",
                "api_key": "test-key",
                "api_base": "http://127.0.0.1:9",
                "model_tier": "big"
            } ]
        }))
        .unwrap(),
    )
    .unwrap();
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();

    let forge = Arc::new(nemesis_forge::forge::Forge::new(
        nemesis_forge::config::ForgeConfig::default(),
        home.clone(),
    ));
    // 工具注册消费 forge_executor（独立字段），记录面消费 forge——生产
    // gateway 两件同设，夹具对齐。
    let forge_executor = Arc::new(nemesis_forge::forge_tools::ForgeToolExecutor::new(
        forge.clone(),
    ));
    let shared = Arc::new(SharedResources {
        forge: Some(forge.clone()),
        forge_executor: Some(forge_executor),
        ..shared_resources_for(&home)
    });

    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let project_loop = build_project_agent_loop(
        &shared,
        &entry_for("p_forge00001", &project_dir),
        main_loop.session_store().cloned().unwrap(),
    )
    .expect("project loop builds");

    // 记录面：与 shared.forge 同一 Arc（经验/轨迹落同一采集器）。
    let wired = project_loop
        .forge_handle()
        .expect("project loop must carry forge recording (BUG-20261216-002)");
    assert!(
        Arc::ptr_eq(&wired, &forge),
        "project loop forge must be the SAME Arc as shared.forge"
    );
    // 工具面：合并 forge 工具在场（与主 loop 对齐）。
    assert!(
        project_loop.tool_names().iter().any(|n| n == "forge"),
        "project loop must register the merged forge tool (Plan B alignment)"
    );
}

// ---------------------------------------------------------------------------
// checkpoint 影子库两形态（git 形态断言随 checkpoint-git feature 进出；
// 关 = backend() 恒 Json，影子库断言不成立）
// ---------------------------------------------------------------------------

#[cfg(feature = "checkpoint-git")]
#[tokio::test]
async fn project_checkpoint_shadow_repo_stays_out_of_project_dir() {
    // ── 形态一：项目带.git 目录（git 影子库后端）──
    let home = unique_home("cp_git");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    std::fs::create_dir_all(project_dir.join(".git")).unwrap();
    std::fs::write(project_dir.join("f.txt"), "hello").unwrap();
    let shared = shared_for(&home);
    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let loop_arc = build_project_agent_loop(
        &shared,
        &entry_for("p_cpgit0001", &project_dir),
        main_loop.session_store().cloned().unwrap(),
    )
    .expect("project loop builds");

    let store = loop_arc.checkpoint_store().expect("checkpoint store wired");
    assert_eq!(
        store.backend(),
        CheckpointBackend::Git,
        "project with .git dir must select the git shadow backend"
    );
    // 影子库在构造期即初始化于主 workspace（绝不落用户项目目录）。
    let cp_dir = project_checkpoint_dir(&shared.workspace_dir(), "p_cpgit0001");
    let shadow = cp_dir.join("repo.git");
    assert!(
        shadow.is_dir(),
        "shadow repo must land under main workspace: {}",
        shadow.display()
    );
    // begin 落 turn 记录（同一 cp_dir——dir 挂载正确的直接证据）。
    store.begin(1, "turn one");
    let cp_entries = dir_names(&cp_dir);
    assert!(
        cp_entries.iter().any(|n| n.ends_with(".json")),
        "turn record must persist under main workspace cp_dir, got {cp_entries:?}"
    );
    // 用户项目目录零污染：只有自放的.git + f.txt。
    let mut remaining = dir_names(&project_dir);
    remaining.sort();
    assert_eq!(
        remaining,
        vec![".git", "f.txt"],
        "project dir must stay untouched"
    );

    // ── 形态二：纯目录（无.git）→ JSON 快照回落，同样零污染 ──
    let home2 = unique_home("cp_json");
    write_mini_model_config(&home2);
    let project_dir2 = home2.join("proj2");
    std::fs::create_dir_all(&project_dir2).unwrap();
    std::fs::write(project_dir2.join("a.md"), "content").unwrap();
    let shared2 = shared_for(&home2);
    let main2 = build_agent_loop(&shared2).expect("main loop builds");
    let loop2 = build_project_agent_loop(
        &shared2,
        &entry_for("p_cpjson001", &project_dir2),
        main2.session_store().cloned().unwrap(),
    )
    .expect("project loop builds");
    let store2 = loop2.checkpoint_store().expect("checkpoint store wired");
    assert_eq!(
        store2.backend(),
        CheckpointBackend::Json,
        "project without .git must fall back to JSON snapshots"
    );
    store2.begin(1, "turn one");
    // 纯目录项目零污染（JSON 记录按落盘纪律在首个真实文件变更时写入，
    // dir 挂载路径与形态一共用同一 persist 代码路径——上面已证）。
    assert_eq!(
        dir_names(&project_dir2),
        vec!["a.md"],
        "pure-dir project must stay untouched"
    );
}

// ---------------------------------------------------------------------------
// 目录缺失诚实拒绝
// ---------------------------------------------------------------------------

#[tokio::test]
async fn project_factory_rejects_missing_project_dir() {
    let home = unique_home("reject");
    write_mini_model_config(&home);
    let shared = shared_for(&home);
    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let gone = home.join("does_not_exist");
    let err = match build_project_agent_loop(
        &shared,
        &entry_for("p_gone0001", &gone),
        main_loop.session_store().cloned().unwrap(),
    ) {
        Ok(_) => panic!("missing project dir must be an honest error"),
        Err(e) => e,
    };
    assert!(
        err.to_string().contains("执行根目录不存在"),
        "error should name the missing dir, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// ASM-08 装配矩阵（横扫存量加固）：项目 loop 关键件接线
// ---------------------------------------------------------------------------

#[tokio::test]
async fn project_loop_critical_wiring_matrix() {
    let home = unique_home("asm08");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let shared = shared_for(&home);

    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let project_loop = build_project_agent_loop(
        &shared,
        &entry_for("p_asm080001", &project_dir),
        main_loop.session_store().cloned().unwrap(),
    )
    .expect("project loop builds");

    // builder 内部已跑 assert_gateway_critical_wiring（漏接 = 启动即炸）；
    // 这里再直接断言 wiring_status，防断言调用本身被将来误删后无人知晓。
    let status: std::collections::HashMap<&str, bool> =
        project_loop.wiring_status().into_iter().collect();
    for key in ["estop", "workspace_root", "config_path", "pricing_store"] {
        assert!(
            status.get(key).copied().unwrap_or(false),
            "项目 loop 关键件 `{key}` 未接线（ASM-08 矩阵回归）"
        );
    }
    // workspace_root 必须指向项目目录（不是主 workspace）——围栏根。
    assert_eq!(
        project_loop.workspace_root().as_deref(),
        Some(project_dir.as_path()),
        "项目 loop 的围栏根必须是项目目录"
    );
}

// ===========================================================================
// Coverage 追加：项目工厂装配旋钮臂——discipline 总开关 /
// small_model 通道（可解析 + 不可解析）/ 无 LLM 降级（ghost 模型 →
// NullProvider）/ 价目表打开失败降级。
// ===========================================================================

/// mini 档模型 config + 顶层/agents 段扩展（两层浅合并，同 tests.rs 手法）。
fn write_mini_model_config_extra(home: &Path, extra: serde_json::Value) {
    let mut cfg = serde_json::json!({
        "agents": { "defaults": { "llm": "mini-model", "max_tool_iterations": 5 } },
        "model_list": [ {
            "model_name": "mini-model",
            "model": "testai/mini-model",
            "api_key": "test-key",
            "api_base": "http://127.0.0.1:9",
            "model_tier": "mini"
        } ]
    });
    if let (Some(base), Some(over)) = (cfg.as_object_mut(), extra.as_object()) {
        for (k, v) in over {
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
    std::fs::write(
        home.join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
}

/// 项目工厂旋钮矩阵：discipline 开 + small_model 可解析 + event_tx 在场 →
/// 装配臂全命中，构建照常成功。
#[tokio::test]
async fn project_factory_wires_discipline_small_model_and_event_observers() {
    let home = unique_home("knobs");
    write_mini_model_config_extra(
        &home,
        serde_json::json!({
            "agents": {
                "defaults": { "spill_retention_days": 3, "restrict_to_workspace": true },
                "discipline": { "enabled": true },
                "small_model": "mini-model"
            }
        }),
    );
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let shared = shared_for(&home);

    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let session_store = main_loop
        .session_store()
        .cloned()
        .expect("main loop carries session store");

    let project_loop = build_project_agent_loop(
        &shared,
        &entry_for("p_knobs01", &project_dir),
        session_store,
    )
    .expect("project loop builds with knobs on");
    assert!(project_loop.tool_count() > 0);
    assert!(matches!(
        project_loop.tier(),
        nemesis_types::capability::ModelTier::Mini
    ));
}

/// 项目工厂无 LLM 降级：llm 指向不存在条目 → resolve 失败 → NullProvider
/// 装配（Ok 不 Err，双击直启语义）。
#[tokio::test]
async fn project_factory_degrades_to_null_provider_on_unresolvable_model() {
    let home = unique_home("ghost");
    std::fs::write(
        home.join("config.json"),
        serde_json::json!({
            "agents": { "defaults": { "llm": "ghost-model" } },
            "model_list": []
        })
        .to_string(),
    )
    .unwrap();
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let shared = shared_for(&home);

    let main_loop = build_agent_loop(&shared).expect("main loop builds (degraded too)");
    let session_store = main_loop.session_store().cloned().unwrap();
    let project_loop = build_project_agent_loop(
        &shared,
        &entry_for("p_ghost01", &project_dir),
        session_store,
    )
    .expect("unresolvable model must degrade to NullProvider assembly, not fail");
    assert!(project_loop.tool_count() > 0);
}

/// small_model 指向不存在条目 → warn + 跳过（不阻断构建）。
#[tokio::test]
async fn project_factory_small_model_unresolvable_degrades_quietly() {
    let home = unique_home("smallghost");
    write_mini_model_config_extra(
        &home,
        serde_json::json!({ "agents": { "small_model": "ghost-small" } }),
    );
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let shared = shared_for(&home);

    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let session_store = main_loop.session_store().cloned().unwrap();
    let project_loop =
        build_project_agent_loop(&shared, &entry_for("p_sg0001", &project_dir), session_store)
            .expect("unresolvable small model must not block project build");
    assert!(project_loop.tool_count() > 0);
}

/// 价目表打开失败（workspace/data 是文件）→ warn 降级，构建照常。
#[tokio::test]
async fn project_factory_pricing_store_open_failure_degrades() {
    let home = unique_home("pricing");
    write_mini_model_config(&home);
    std::fs::create_dir_all(home.join("workspace")).unwrap();
    std::fs::write(home.join("workspace").join("data"), b"not a dir").unwrap();
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let shared = shared_for(&home);

    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let session_store = main_loop.session_store().cloned().unwrap();
    let project_loop =
        build_project_agent_loop(&shared, &entry_for("p_price1", &project_dir), session_store)
            .expect("pricing store open failure must degrade, not abort build");
    assert!(project_loop.tool_count() > 0);
}

// ---------------------------------------------------------------------------
// 项目 loop 指令信任档装配解析——注册表条目 × 全局策略。
// ---------------------------------------------------------------------------

/// 受信条目（缺省）= Trusted（主循环行为）；未受信 + 策略 "" = Annotate；
/// 未受信 + 策略 isolated = Isolated。
#[tokio::test]
async fn project_factory_resolves_instruction_trust_from_entry_and_policy() {
    let home = unique_home("n7trust");
    write_mini_model_config_extra(
        &home,
        serde_json::json!({"projects": {"instruction_trust": "isolated"}}),
    );
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let shared = shared_for(&home);
    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let session_store = main_loop.session_store().cloned().unwrap();

    // 受信条目：全局策略 isolated 不降级它（逐项目显式信任优先）。
    let trusted_loop = build_project_agent_loop(
        &shared,
        &entry_for("p_n7trust001", &project_dir),
        session_store.clone(),
    )
    .expect("trusted loop builds");
    assert_eq!(
        trusted_loop.instruction_trust(),
        nemesis_agent::workspace_instructions::InstructionTrust::Trusted
    );

    // 未受信 + isolated 策略 → Isolated。
    let mut untrusted = entry_for("p_n7trust002", &project_dir);
    untrusted.instructions_trusted = false;
    let isolated_loop = build_project_agent_loop(&shared, &untrusted, session_store.clone())
        .expect("isolated loop builds");
    assert_eq!(
        isolated_loop.instruction_trust(),
        nemesis_agent::workspace_instructions::InstructionTrust::Isolated
    );

    // 未受信 + 策略缺省（""）→ Annotate。
    write_mini_model_config(&home);
    let annotate_loop =
        build_project_agent_loop(&shared, &untrusted, session_store).expect("annotate loop builds");
    assert_eq!(
        annotate_loop.instruction_trust(),
        nemesis_agent::workspace_instructions::InstructionTrust::Annotate
    );
}

// ---------------------------------------------------------------------------
// AgentLoopSpec 记录路径（agents 表记录 → 统一工厂）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn record_spec_builds_loop_and_checkpoints_keyed_by_agent_id() {
    let home = unique_home("recspec");
    write_mini_model_config(&home);
    let shared = shared_for(&home);
    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let session_store = main_loop.session_store().cloned().unwrap();

    // 自建记录：exec_root 带.git（backend() 懒探测固定 Git 后端——键挂载
    // 的直接证据移到下方首访后断言；JSON 后端惰性落盘无观察面差异）。
    let exec_root = home.join("agents").join("rec01").join("home");
    std::fs::create_dir_all(exec_root.join(".git")).unwrap();
    let mut record = nemesis_taskstore::AgentRecord::new_provisioning(
        "0123456789abcdef0123456789abcdef",
        "self-agent",
        "selfbuilt",
    );
    record.exec_root = exec_root.to_string_lossy().to_string();
    let spec = super::AgentLoopSpec::from_record(&record);
    assert_eq!(
        spec.checkpoint_key, record.agent_id,
        "自建形态 checkpoint 键=agent_id"
    );

    let built = super::build_agent_loop_from_spec(&shared, &spec, session_store)
        .expect("record loop builds");
    assert!(built.tool_count() > 0);
    // checkpoint 影子库键=agent_id：后端**懒探测**（2026-11-30）——装配后
    // 影子库不得预建；backend() 首访触发探测 + init 影子库于主 workspace
    // 的 project_checkpoints/<agent_id>/（键挂载的直接证据）。
    let cp_dir = project_checkpoint_dir(&shared.workspace_dir(), &record.agent_id);
    let shadow = cp_dir.join("repo.git");
    assert!(
        !shadow.exists(),
        "装配后影子库不得急切预建（懒探测形态）: {}",
        shadow.display()
    );
    // BUG-20261219-022：git 影子库后端随 checkpoint-git——关 = JSON 兜底后端，无 repo.git。
    #[cfg(feature = "checkpoint-git")]
    {
        assert_eq!(
            built
                .checkpoint_store()
                .expect("checkpoint store wired")
                .backend(),
            CheckpointBackend::Git
        );
        assert!(
            shadow.is_dir(),
            "checkpoint 影子库应按 agent_id 建键: {}",
            shadow.display()
        );
    }
    #[cfg(not(feature = "checkpoint-git"))]
    assert_eq!(
        built
            .checkpoint_store()
            .expect("checkpoint store wired")
            .backend(),
        CheckpointBackend::Json,
        "checkpoint-git 关 = JSON 兜底后端"
    );
}

#[test]
fn record_spec_project_mirror_keeps_project_id_checkpoint_key() {
    // 项目镜像记录（kind=project 带 project_id）→ checkpoint 键=project_id
    // （存量影子库连续性；from_record 的键选择规则钉死）。
    let mut record = nemesis_taskstore::AgentRecord::new_provisioning(
        "ffffffffffffffffffffffffffffffff",
        "mirrored",
        "project",
    );
    record.project_id = Some("p_legacy0001".to_string());
    record.exec_root = "/tmp/whatever".to_string();
    let spec = super::AgentLoopSpec::from_record(&record);
    assert_eq!(spec.checkpoint_key, "p_legacy0001");
    assert_eq!(spec.exec_root, PathBuf::from("/tmp/whatever"));
    assert_eq!(spec.display_name, "mirrored");
    assert!(spec.instructions_trusted, "记录形态默认 verbatim");
}

// ---------------------------------------------------------------------------
// （三方复评）：from_record 的记录→spec 映射
// （tier / tool_policy 折算 / persona_refs）
// ---------------------------------------------------------------------------

#[test]
fn record_spec_maps_tier_tool_policy_persona() {
    let mut record = nemesis_taskstore::AgentRecord::new_provisioning(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "worker",
        "selfbuilt",
    );
    record.tier = "mini".to_string();
    record.tool_policy = serde_json::json!({
        "deny": ["exec", " exec ", ""],
        "hidden": ["registry_write"],
        "allow": ["read_file", "grep"]
    });
    record.persona_refs = serde_json::json!({ "dir": "C:/personas/dev" });
    let spec = super::AgentLoopSpec::from_record(&record);
    // tier 原样透传（工厂侧 parse：非法 loud warn 回落 config 驱动）。
    assert_eq!(spec.tier, "mini");
    // 折算：hidden = hidden ∪ deny（trim + 去重 + 丢弃空白项）；allow 原样。
    assert_eq!(
        spec.tool_policy_hidden,
        vec!["registry_write", "exec"],
        "deny∪hidden 折算（trim 去重）"
    );
    assert_eq!(spec.tool_policy_allow, vec!["read_file", "grep"]);
    // persona_refs.dir → persona_dir。
    assert_eq!(
        spec.persona_dir,
        Some(PathBuf::from("C:/personas/dev")),
        "persona_refs.dir 映射"
    );
}

#[test]
fn record_spec_defaults_when_policy_and_persona_absent() {
    // 全缺省记录（老记录形态）：tier 空、无 policy、Null persona → spec
    // 零值（工厂侧："" = config 驱动 / 空表 = 不隐藏 / None = 锚 exec_root）。
    let mut record = nemesis_taskstore::AgentRecord::new_provisioning(
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "plain",
        "selfbuilt",
    );
    record.exec_root = "/tmp/plain".to_string();
    let spec = super::AgentLoopSpec::from_record(&record);
    assert_eq!(spec.tier, "");
    assert!(spec.tool_policy_hidden.is_empty());
    assert!(spec.tool_policy_allow.is_empty());
    assert_eq!(spec.persona_dir, None);
    // 记录映射不携带浏览器 profile（workspace 根不在记录视野内——
    // selfbuilt 由 AgentLoopManager 按 agent home 赋值）。
    assert_eq!(spec.browser_profile, None);
}

#[test]
fn tool_policy_fold_and_persona_dir_edge_shapes() {
    // 非 JSON 对象 / 非字符串条目 / 空对象——诚实折空。
    let (hidden, allow) = super::tool_policy_fold(&serde_json::Value::Null);
    assert!(hidden.is_empty() && allow.is_empty());
    let (hidden, allow) = super::tool_policy_fold(&serde_json::json!({ "deny": [1, true, null] }));
    assert!(hidden.is_empty() && allow.is_empty());
    // persona_refs 边缘形态：Null / 缺 dir / 空 dir / 非字符串 → None。
    for refs in [
        serde_json::Value::Null,
        serde_json::json!({}),
        serde_json::json!({ "dir": "  " }),
        serde_json::json!({ "dir": 42 }),
    ] {
        assert_eq!(
            super::persona_dir_from_refs(&refs),
            None,
            "refs {refs} 应折 None"
        );
    }
}

/// 工厂级消费：记录 tier 钉死 + tool_policy 折算在**构建产物**上生效
/// ——config 说 big（条目无 model_tier → 默认 big），记录钉 mini 必须赢；
/// deny 折算进 extra_hidden 后供给闸真实收窄。
#[tokio::test]
async fn record_spec_build_consumes_tier_pin_and_tool_policy() {
    use nemesis_types::capability::ModelTier;

    let home = unique_home("recg1");
    // config 档位缺省（big，空白名单直通）：与记录钉死形成对照。
    let cfg = serde_json::json!({
        "agents": { "defaults": { "llm": "big-model", "max_tool_iterations": 5 } },
        "model_list": [ {
            "model_name": "big-model",
            "model": "testai/big-model",
            "api_key": "test-key",
            "api_base": "http://127.0.0.1:9"
        } ]
    });
    std::fs::write(
        home.join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    let shared = Arc::new(SharedResources {
        home: home.clone(),
        workspace: home.join("workspace"),
        cron_service: Arc::new(std::sync::Mutex::new(
            nemesis_cron::service::CronService::new(""),
        )),
        mcp_config_path: home.join("nonexistent-mcp.json"),
        ..Default::default()
    });
    std::fs::create_dir_all(home.join("workspace")).unwrap();
    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let session_store = main_loop.session_store().cloned().unwrap();

    let exec_root = home.join("agents").join("g1w").join("home");
    std::fs::create_dir_all(&exec_root).unwrap();
    let mut record = nemesis_taskstore::AgentRecord::new_provisioning(
        "cccccccccccccccccccccccccccccccc",
        "pinned-worker",
        "selfbuilt",
    );
    record.exec_root = exec_root.to_string_lossy().to_string();
    record.tier = "mini".to_string();
    // allow 白名单随 deny 一并挂记录——build 后断言直挂 loop 槽
    // （不再折算注册面）。
    record.tool_policy = serde_json::json!({ "deny": ["grep"], "allow": ["read_file", "exec"] });
    // 从记录映射后手动补 browser_profile（生产由 AgentLoopManager 赋值
    // ——这里直填，验证 spec→loop 构建消费链路）。
    let profile_dir = exec_root.join("browser-profile");
    let spec = {
        let mut s = super::AgentLoopSpec::from_record(&record);
        s.browser_profile = Some(profile_dir.clone());
        s
    };
    let built = super::build_agent_loop_from_spec(&shared, &spec, session_store)
        .expect("record loop builds");

    // deny→extra_hidden：合并隐藏表快照含 grep（供给闸对合并表的收窄在
    // nemesis-agent g1_agent_slots_tests 钉死——两段链条拼合完整证据）。
    let hidden = built.effective_hidden_tools();
    assert!(
        hidden.contains(&"grep".to_string()),
        "deny 折算必须进合并隐藏表，实际 {hidden:?}"
    );
    // allow 白名单**直挂 loop 槽**（旧折算取缔）——槽值原样、且注册面
    // 不再被「∖ allow」折叠（折进 hidden 的话 web_fetch 这类非 allow 工具
    // 就会出现在隐藏表里）。
    assert_eq!(
        built.tool_policy_allow(),
        vec!["read_file".to_string(), "exec".to_string()],
        "allow 必须直挂槽值（原样，不折算）"
    );
    assert!(
        !hidden.contains(&"web_fetch".to_string()),
        "非 allow 工具不得因 allow 白名单折进隐藏表（F4 取缔注册面∖allow 折算），实际 {hidden:?}"
    );
    // 记录钉死压过 config 档位（big）。
    assert_eq!(
        built.tier(),
        ModelTier::Mini,
        "记录 tier 钉死必须在构建产物生效"
    );
    // 供给闸语义对照：grep 仍在注册表（隐藏≠摘除——收窄发生在闸上，
    // 闸行为由 nemesis-agent g1_agent_slots_tests 钉死）。
    let names = built.tool_names();
    assert!(
        names.iter().any(|n| n == "grep"),
        "grep 应仍在注册表（隐藏≠摘除），实际 {names:?}"
    );
    // spec.browser_profile 必须消费进构建产物（MCP 装配注入链的起点）。
    assert_eq!(
        built.browser_profile(),
        Some(profile_dir.to_string_lossy().as_ref()),
        "spec.browser_profile 必须贯通到 loop"
    );
}

// ---------------------------------------------------------------------------
// 治理补全：connector 治理面全覆盖——项目 loop 与主 loop
// 同源接线（b 回归锁：独占接管曾只接主 loop，项目会话成旁路）
// ---------------------------------------------------------------------------

/// 主 loop 与项目 loop 都注册 connector_find/connector_invoke，且独占隐藏表
/// 供给器在位（dispatch 行为面观察：写 MCP 快照 + 落独占清单 → web 通道
/// 直调被独占闸拦）。治理资产恒锚主 workspace——项目 loop 的独占闭包扫的
/// 也是主 workspace 注册表（`shared.workspace_dir()`）。
#[cfg(all(feature = "security", feature = "connectors"))]
#[tokio::test]
async fn connector_governance_wired_into_main_and_project_loops() {
    let home = unique_home("gov");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let shared = shared_for(&home);

    // 落独占清单（主 workspace 连接器注册表）——两个 loop 共用同一份。
    let conn_dir = shared
        .workspace_dir()
        .join("connectors")
        .join("gov-smoke-excl");
    std::fs::create_dir_all(&conn_dir).unwrap();
    std::fs::write(
        conn_dir.join("connector.toml"),
        "[connector]\n\
         id = \"gov-smoke-excl\"\n\
         name = \"gov\"\n\
         version = \"0.1.0\"\n\
         kind = \"local\"\n\
         enabled = true\n\
         exclusive_mcp = \"stub\"\n",
    )
    .unwrap();

    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    assert_governance_wired(&main_loop).await;

    let project = entry_for("gov-proj", &project_dir);
    let session_store = main_loop.session_store().cloned().unwrap();
    let project_loop =
        build_project_agent_loop(&shared, &project, session_store).expect("project loop builds");
    assert_governance_wired(&project_loop).await;

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&conn_dir);
}

/// 单 loop 治理面断言：两工具在注册表 + 独占供给器在位（写快照 → 直调被
/// 独占闸拦；表外工具不拦 = 对照）。
#[cfg(all(feature = "security", feature = "connectors"))]
async fn assert_governance_wired(agent_loop: &Arc<nemesis_agent::r#loop::AgentLoop>) {
    let names = agent_loop.tool_names();
    for expected in ["connector_find", "connector_invoke"] {
        assert!(
            names.iter().any(|n| n == expected),
            "{expected} 必须在注册表（治理面全覆盖），实际 {names:?}"
        );
    }
    // 模拟 server 已注册：快照直写（refresh_mcp_snapshot 的产物形态）。
    *agent_loop.mcp_tool_snapshot().write() = vec![nemesis_agent::r#loop::McpToolSnapshotEntry {
        name: "mcp_stub__read".to_string(),
        description: String::new(),
        parameters: serde_json::json!({"type": "object"}),
        read_only_hint: None,
        destructive_hint: None,
    }];
    let ctx = nemesis_agent::context::RequestContext::new("web", "chat1", "session1", "sess1");
    let tc = nemesis_agent::types::ToolCallInfo {
        id: "call_1".to_string(),
        name: "mcp_stub__read".to_string(),
        arguments: "{}".to_string(),
    };
    let out = agent_loop.handle_tool_call(&tc, &ctx).await;
    assert!(
        out.contains("exclusively managed"),
        "独占供给器必须在位（未注册工具名按快照独占拦截），实际: {out}"
    );
}

// ---------------------------------------------------------------------------
// 目标系统放开项目会话（2026-12-10）：goal 工具主 loop + 项目 loop 同装
//（此前项目 loop 不注册，项目会话「没有 goal 工具」诚实报错——用户裁决
// 为缺陷）。治理资产恒锚主 workspace：项目 loop 的 goal 注册表/goal.md/
// evals 都落主 workspace（shared.workspace_dir()），与主 loop 同一份单一
// 真相源。cluster worker loop 仍不装（远端任务会话无 goals 语义）。
// ---------------------------------------------------------------------------

/// 主 loop 与项目 loop 都注册 goal 工具（注册表面断言；tier 可见性走
/// 既有白名单语义——goal 不进 tier_allowed_tools，仅 big 全量档供给，
/// 两 loop 一致，此处不重复断言）。
#[cfg(feature = "goals")]
#[tokio::test]
async fn goal_tool_wired_into_main_and_project_loops() {
    let home = unique_home("goals");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let shared = shared_for(&home);

    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    assert!(
        main_loop.tool_names().iter().any(|n| n == "goal"),
        "主 loop 必须注册 goal 工具，实际 {:?}",
        main_loop.tool_names()
    );

    let project = entry_for("goals-proj", &project_dir);
    let session_store = main_loop.session_store().cloned().unwrap();
    let project_loop =
        build_project_agent_loop(&shared, &project, session_store).expect("project loop builds");
    assert!(
        project_loop.tool_names().iter().any(|n| n == "goal"),
        "项目 loop 必须注册 goal 工具（2026-12-10 放开项目会话），实际 {:?}",
        project_loop.tool_names()
    );
}

// ---------------------------------------------------------------------------
// /（项目 home 收编 → 惰性物化 2026-11-30）：装配零落盘 + 数据面路由
// ---------------------------------------------------------------------------

/// spec.agent_home 在场：**惰性物化**——loop 装配零落盘（三件资产柜
/// plans/checkpoints/memory 各自由首次真实资产写入落盘：「项目有会话
/// 之后才有资产」）；plan 产物根钉 home/plans + checkpoint 影子库随迁
/// home/checkpoints（后端懒探测：首次访问才 init 影子库）。绕开全局
/// agents 管理器直接覆写 spec 字段——from_project 查询走进程级
/// MANAGER_SLOT，测试进程内 install 会与「未装配诚实报错」类测试互踩
/// （槽无卸载 API）；查询臂本身是 8 行 find_map，由 gateway boot seed
/// 时序保证（先 sync 后建 loop）+ 编译期覆盖。
#[tokio::test]
async fn agent_home_spec_lazy_materialization_and_data_routing() {
    let home = unique_home("b2home");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    std::fs::create_dir_all(project_dir.join(".git")).unwrap();
    std::fs::write(project_dir.join("f.txt"), "hello").unwrap();
    // 专用 agent home 子目录（不与 bot home 重合——证明路径确实按给定
    // 根派生，而非回落 workspace/其他锚点）。
    let agent_home = home.join("agent_home_nb");

    let shared = shared_for(&home);
    let main_loop = build_agent_loop(&shared).expect("main loop builds");

    let mut spec = super::AgentLoopSpec::from_project(&entry_for("p_b2home001", &project_dir));
    spec.agent_home = Some(agent_home.clone());
    let loop_arc = super::build_agent_loop_from_spec(
        &shared,
        &spec,
        main_loop.session_store().cloned().unwrap(),
    )
    .expect("project loop builds with agent home");

    // 惰性断言：装配完成 = home 树零落盘（注册是身份登记不是资产配给）。
    assert!(
        !agent_home.exists(),
        "loop 装配不得预建 agent home: {}",
        agent_home.display()
    );
    // plan 产物根钉 home/plans（项目目录 plans/ 不再是产物根——
    // ⑥：计划产物绝不能落团队可见的项目目录）。路由在装配期成立，
    // 目录本身等首次 plan 写入。
    assert_eq!(
        loop_arc.plan_products_dir().as_deref(),
        Some(agent_home.join("plans").as_path()),
        "plan 产物根必须落 agent home/plans"
    );

    // checkpoint 影子库随迁 agent home/checkpoints（懒探测：backend()
    // 首访即触发 .git 探测 + init 影子库——这是本测试里 home 树第一次
    // 落盘的点）。
    #[cfg(feature = "checkpoint-git")]
    {
        let store = loop_arc.checkpoint_store().expect("checkpoint store wired");
        assert_eq!(
            store.backend(),
            CheckpointBackend::Git,
            "带 .git 的项目在 home 形态下仍选 git 影子库后端"
        );
        let shadow = agent_home.join("checkpoints").join("repo.git");
        assert!(
            shadow.is_dir(),
            "影子库必须落 agent home: {}",
            shadow.display()
        );
        // turn 记录落同一 cp_dir（dir 挂载正确的直接证据）。
        store.begin(1, "turn one");
        let entries = dir_names(&agent_home.join("checkpoints"));
        assert!(
            entries.iter().any(|n| n.ends_with(".json")),
            "turn 记录必须落 agent home/checkpoints: {entries:?}"
        );
        // 主 workspace 旧位置零污染（语义：旧项目 rewind 回档失效不
        // 迁移，但新位置必须真正接管）。
        assert!(
            !project_checkpoint_dir(&shared.workspace_dir(), "p_b2home001").exists(),
            "主 workspace 旧 project_checkpoints 位置必须零污染"
        );
        // plans/memory 柜未被 checkpoint 探测连带物化（各自独立懒落盘）。
        assert!(
            !agent_home.join("plans").exists() && !agent_home.join("memory").exists(),
            "plans/memory 柜等首次真实资产写入，不得连带预建"
        );
    }

    // 项目目录零污染（人类域交付物不受 Bot 域数据面侵蚀）。
    let mut remaining = dir_names(&project_dir);
    remaining.sort();
    assert_eq!(
        remaining,
        vec![".git", "f.txt"],
        "project dir must stay untouched"
    );

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home);
}

/// D 批围栏多根：`from_project` 把注册表 extra_dirs 原样透传进 spec
/// （canonical 字符串 → PathBuf，顺序保持）；`from_record` 恒空（记录
/// 形态无多根契约）。boundary / executor 两处消费在 build 内联
/// （spec.rs 两处 extend）——围栏语义由 nemesis-agent
/// workspace_boundary_tests 的 extra_roots 矩阵 + remote_executor_tool
/// tests 的 env_pairs 两则钉死；这里钉数据流源头，防注册表 → spec 断链
/// （断链 = extra_dirs 全静默失效且无任何报错）。
#[test]
fn spec_from_project_carries_extra_dirs_and_record_form_is_empty() {
    let dir = unique_home("b2extra");
    let project_dir = dir.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();

    let mut entry = entry_for("p_b2extra01", &project_dir);
    entry.extra_dirs = vec![
        "D:/assets/lib".to_string(),
        "C:/shared cache/docs".to_string(),
    ];
    let spec = super::AgentLoopSpec::from_project(&entry);
    assert_eq!(
        spec.extra_dirs,
        vec![
            std::path::PathBuf::from("D:/assets/lib"),
            std::path::PathBuf::from("C:/shared cache/docs"),
        ],
        "注册表 extra_dirs 必须原样进 spec（顺序保持，不做二次加工）"
    );

    // 记录形态：无多根（注册表 extra_dirs 是项目形态专属契约）。
    let mut record = nemesis_taskstore::AgentRecord::new_provisioning(
        "cccccccccccccccccccccccccccccccc",
        "plain",
        "selfbuilt",
    );
    record.exec_root = project_dir.to_string_lossy().to_string();
    let spec = super::AgentLoopSpec::from_record(&record);
    assert!(
        spec.extra_dirs.is_empty(),
        "记录形态必须无多根（零迁移契约）"
    );

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&dir);
}

/// 项目附加目录可见性工厂接线锁（2026-12-08）：
/// `build_project_agent_loop` 必须把注册表 `entry.extra_dirs` 注入
/// `AgentLoop::workspace_extra_dirs`（且不混入 `agent_home` / `<ws>/agents`
/// 等内部放行根）；无附加目录项目与主 loop 均保持空 Vec。
/// BUG-20261209-035：须 tokio::test——build_* 路径含 spawn_daily_spill_cleanup
/// 的 tokio::spawn（shared.rs），同步 #[test] 无 runtime 上下文必炸
/// （「there is no reactor running」；nextest 一测一进程，once-guard 救不了）。
#[tokio::test]
async fn build_project_agent_loop_injects_only_user_extra_dirs_into_loop() {
    let home = unique_home("extra_vis");
    write_mini_model_config(&home);
    let project_dir = home.join("proj_a");
    let extra_dir = home.join("shared_assets");
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::create_dir_all(&extra_dir).unwrap();

    let shared = shared_for(&home);
    let session_store = Arc::new(nemesis_agent::session::SessionStore::new_in_memory());

    // 1. 带 extra_dirs 的项目 loop → loop 侧精确拿到同一列表。
    let mut entry_with = entry_for("p_extra_vis1", &project_dir);
    entry_with.extra_dirs = vec![extra_dir.to_string_lossy().to_string()];
    let loop_with = build_project_agent_loop(&shared, &entry_with, Arc::clone(&session_store))
        .expect("project loop with extra_dirs builds");
    assert_eq!(
        loop_with.workspace_extra_dirs(),
        vec![extra_dir.clone()],
        "项目 loop 必须精确注入用户 extra_dirs，不得混入内部 Bot 域放行根"
    );

    // 2. 无 extra_dirs 的项目 loop → 空 Vec（与基线逐字节一致）。
    let entry_plain = entry_for("p_extra_vis2", &project_dir);
    let loop_plain = build_project_agent_loop(&shared, &entry_plain, session_store)
        .expect("plain project loop builds");
    assert!(
        loop_plain.workspace_extra_dirs().is_empty(),
        "无附加目录项目 loop 不得写入任何 workspace_extra_dirs"
    );

    // 3. 主 loop → 空 Vec。
    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    assert!(
        main_loop.workspace_extra_dirs().is_empty(),
        "主 loop 不得设置 workspace_extra_dirs"
    );

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home);
}

/// 记忆选域闸（姊妹函数 [`super::memory_manager_for_data_dir`]）：
/// 总开关关（shared.memory_manager None）→ 项目域不旁路恒 None（
/// 「旧数据不管」语义：增强内存不开就谁都没有）；开关开 → manager 在位
/// （构造走 with_config_dir，data_dir 由调用方传 home 派生目录——目录
/// 锚定无公开观测面，由循环测试的物化断言 + 代码字面 join 双保险）。
#[cfg(feature = "memory")]
#[test]
fn memory_data_dir_gate_disabled_is_none_enabled_is_some() {
    let home = unique_home("b2mem");
    // 总开关关：项目域不旁路。
    let shared_off = shared_for(&home);
    assert!(
        super::memory_manager_for_data_dir(&shared_off, &home.join("memory").join("memory_vector"))
            .is_none(),
        "增强内存总开关关 → 项目域必须不旁路（恒 None）"
    );
    // 总开关开：项目域 manager 在位。
    // home 必须显式给 temp（BUG-20261125-075）：`..Default::default()` 的
    // home/workspace 都是空 PathBuf，memory_manager_for_data_dir 内部
    // with_config_dir 的 config_dir = workspace_dir().join("config") 会退化成
    // 纯相对 `workspace/config`——load_embedding_config 的缺省臂 create-if-
    // missing 当场写盘，CWD=包根（cargo test 语义）= 源码树模板目录被运行时
    // 产物污染。空 home 不会先炸（PathBuf 空 join 不 panic），污染完全静默。
    // v3 批次 4（⑤ 前置闸）：主域向量必须在场才允许建域——单测无插件环境，
    // set_vector_enabled(true) 模拟「主 manager 向量在场」态（闸只读这个
    // 运行时旗标；缺席=闸拒 None）。
    let main_mgr = Arc::new(nemesis_memory::manager::MemoryManager::new(
        &nemesis_memory::manager::Config::new(home.join("memory").join("memory_vector")),
    ));
    main_mgr.set_vector_enabled(true);
    let shared_on = Arc::new(SharedResources {
        home: home.to_path_buf(),
        memory_manager: Some(main_mgr),
        ..Default::default()
    });
    assert!(
        super::memory_manager_for_data_dir(&shared_on, &home.join("memory").join("memory_vector"))
            .is_some(),
        "增强内存总开关开+向量在场 → 项目域 manager 必须在位"
    );
    // 前置闸另一臂：主 manager 在位但向量未启用（插件缺席/被释放）→ 域
    // 构造诚实拒绝（None → 调用方回落固定臂，绝不构造注定 init 失败的
    // 域实例——绕开 plugin PERMANENTLY_FREED 边缘约束）。
    let shared_vec_off = Arc::new(SharedResources {
        home: home.to_path_buf(),
        memory_manager: Some(Arc::new(nemesis_memory::manager::MemoryManager::new(
            &nemesis_memory::manager::Config::new(home.join("memory").join("memory_vector")),
        ))),
        ..Default::default()
    });
    assert!(
        super::memory_manager_for_data_dir(
            &shared_vec_off,
            &home.join("memory").join("memory_vector")
        )
        .is_none(),
        "主域向量不在场 → 域构造必须诚实拒绝（None）"
    );
    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home);
}

/// 项目 loop todo + bot 产物锚定主 workspace（2026-11-17 污染修复回归锁，
/// v3 批次 1④ 语义更新）：todo 是 bot 域会话态数据——todowrite 真链路
/// 必须落 chat_log 单例 workspace（生产 = 主 workspace；新会话定形 →
/// 树内 `<home>/todo.json`，存量/未定形 → 平面 `sessions/`，两臂都在主
/// ws 内），用户项目工作树不得长出 bot 的 `sessions/`（删侧回收站/删除
/// 链/sweeper 全按主 ws 寻址，写侧锚项目目录 = 孤儿 + 污染）。断言与写
/// 侧同真相源（chat_log v3 分派层 session_todo_write_path）——本测试键
/// 为全新 chat 会话（零平面资产）→ 走定形树内臂。
///
/// Windows 形态（进程单例重定向）：nemesisbot 测试进程里 nemesis-agent 是
/// 依赖（cfg(test)=false），chat_log singleton 直通真实 `~/.nemesisbot`——
/// 不重定向就会把假会话定形进真实工作区（污染实录：v3 断言改法首版把
/// `agents/chat/{uuid}/home/` + 定形 meta 泄漏进 ~/.nemesisbot，已清理）。
/// 按 history/session 同款约定：GLOBAL_STATE_LOCK 串行 + singleton_test_
/// home() 永久重定向到共享测试沙箱（生产语义中单例 workspace = 主
/// workspace，测试进程 = 共享沙箱投影）。
#[cfg(windows)] // Windows-form test (进程单例重定向 helper；Linux nightly excluded)
#[tokio::test]
async fn project_loop_todowrite_anchors_main_workspace_sessions() {
    let home = unique_home("todo-anchor");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let shared = shared_for(&home);

    // 单例重定向（共享沙箱）：持进程全局锁完成首访重定向，锁不跨 await。
    {
        let _g = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _sandbox = crate::tests::singleton_test_home();
    }

    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let session_store = main_loop.session_store().cloned().unwrap();
    let project_loop = build_project_agent_loop(
        &shared,
        &entry_for("p_todo0001", &project_dir),
        session_store,
    )
    .expect("project loop builds");

    let tool = project_loop
        .tools()
        .get("todowrite")
        .cloned()
        .expect("项目 loop 注册 todowrite");
    let session_key = "agent:web:session:todo_anchor_e2e";
    let args = serde_json::json!({
        "todos": [{ "content": "t1", "status": "pending" }]
    })
    .to_string();
    let ctx = nemesis_agent::RequestContext::new("web", "web:t1", "user", session_key);
    tool.execute(&args, &ctx).await.expect("todowrite executes");

    // 与写侧同真相源寻址（chat_log v3 分派层：新会话定形 → 树内 home，
    // 锚定 chat_log 单例 workspace；存量 → 平面公式 nemesis-path 单点）。
    // 根取自单例本身（生产中单例 workspace = 主 workspace 的测试投影），
    // 两臂产物都必须锚定主 workspace、绝不逸出到项目目录。
    let main_ws = nemesis_path::default_path_manager().workspace();
    let main_todo = nemesis_agent::chat_log::session_todo_write_path(&main_ws, session_key);
    assert!(
        main_todo.is_file(),
        "todo 必须按写侧真相源落主 workspace: {:?}",
        main_todo
    );
    assert!(
        main_todo.starts_with(&main_ws),
        "todo 路径必须锚定主 workspace（不得逸出到项目目录）: {:?}",
        main_todo
    );
    assert!(
        !project_dir.join("sessions").exists(),
        "用户项目目录不得长出 bot 的 sessions/（2026-11-17 污染修复回归锁）"
    );
    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home);
}

/// 知识库项目臂装配（知识库项目会话支持 2026-12-01）：spec.agent_home
/// 在场 → 项目镜像 home 域 config.knowledge.json 接进项目 loop——声明
/// 注入消费面（build_messages 出现「# 天工」段，TIANGONG 在 code_root=
/// 项目目录根层在场）；镜像记录缺位降级（agent_home=None，from_project
/// 查全局 manager 落空形态）= 功能不存在（零字节，与引入前一致）。
/// 围栏双根 / 四工具重定向从同一句柄单源派生（knowledge_fence_tests +
/// nemesis-agent knowledge tests 钉），此处不重复。
#[tokio::test]
async fn project_loop_knowledge_handle_wired_via_agent_home() {
    let home = unique_home("kbproj");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    // TIANGONG 在 code_root（项目目录）根层在场 → 声明段命中。
    std::fs::write(project_dir.join("TIANGONG.md"), "# TIANGONG\nkb proj").unwrap();

    let shared = shared_for(&home);
    let main_loop = build_agent_loop(&shared).expect("main loop builds");

    // 镜像 home 配置（enabled + 配对）。save 内 validate：绝对路径 +
    // 无重叠（code_root=项目目录，info_root=同层兄弟目录）。
    let mirror_home =
        nemesis_path::resolve_agent_home_in_workspace(&shared.workspace_dir(), "kbmirror01");
    let kb_path = nemesis_path::knowledge_config_path_in_agent_home(&mirror_home);
    let code_root = project_dir.to_string_lossy().replace('\\', "/");
    let info_root = format!("{}/kb-info", home.to_string_lossy().replace('\\', "/"));
    nemesis_config::knowledge::save_knowledge_config(
        &kb_path,
        &nemesis_config::knowledge::KnowledgeConfig {
            enabled: true,
            pairs: vec![nemesis_config::knowledge::KnowledgePair {
                code_root,
                info_root,
                tiangong_load: nemesis_config::knowledge::TIANGONG_LOAD_POINTER.to_string(),
            }],
            tiangong: None,
        },
    )
    .expect("save mirror knowledge config");

    let mut spec = super::AgentLoopSpec::from_project(&entry_for("p_kbproj001", &project_dir));
    spec.agent_home = Some(mirror_home.clone());
    let loop_arc = super::build_agent_loop_from_spec(
        &shared,
        &spec,
        main_loop.session_store().cloned().unwrap(),
    )
    .expect("project loop builds with agent home");

    // 声明注入消费面：build_messages 出现「# 天工」段（句柄接线直接
    // 证据——该段只经 knowledge_section_source 闭包可达）。instance 带
    // system prompt（提示词纪律前置条件，knowledge_decl_trust_tests 同款）。
    let inst = nemesis_agent::AgentInstance::new(nemesis_agent::types::AgentConfig {
        model: "m".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 1,
        tools: vec![],
        ..Default::default()
    });
    inst.add_user_message("hi");
    let msgs = loop_arc.build_messages(&inst);
    // BUG-20261214-033（f67169301 前缀拆分随迁）：TIANGONG 声明节已迁入
    // 前置稳定块——独立 system 消息（messages[1]，恒在，不包
    // system-reminder 帧）；动态 digest 消息只剩可变节。断言随迁为
    // 「任意消息含 # 天工」（原「reminder 帧内含」契约占位已失效）。
    assert!(
        msgs.iter().any(|m| m.content.contains("# 天工")),
        "项目 loop 声明段必须注入: {:?}",
        msgs.iter()
            .map(|m| (m.role.as_str(), &m.content[..m.content.len().min(160)]))
            .collect::<Vec<_>>()
    );

    // 降级形态：agent_home 缺席（镜像记录缺位）= 声明段缺席零字节。
    let spec = super::AgentLoopSpec::from_project(&entry_for("p_kbproj002", &project_dir));
    assert!(
        spec.agent_home.is_none(),
        "测试环境无本测项目镜像记录，from_project 必然降级 None"
    );
    let loop_arc = super::build_agent_loop_from_spec(
        &shared,
        &spec,
        main_loop.session_store().cloned().unwrap(),
    )
    .expect("degraded project loop builds");
    let msgs = loop_arc.build_messages(&inst);
    assert!(
        !msgs.iter().any(|m| m.content.contains("# 天工")),
        "镜像记录缺位降级 = 功能不存在"
    );

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home);
}

/// checkpoint 扩展根装配（统一围栏批次 3 根集合规则回归锁，2026-12-24）：
/// checkpoint 扩展根 = **用户工作根**（注册表 extra_dirs ∪ 知识库配对双
/// 根），绝不混入 Bot 域内部放行根（agent_home / `<ws>/agents/`）。装配
/// 正向派生（`shared::checkpoint_extra_roots`，不从 boundary.extra_roots
/// 派生）是降级形态（agent_home 缺席、store 落主 ws
/// `logs/project_checkpoints/`）的唯一防线——store 级注册闸的自指规则在
/// 该形态挡不住 `<ws>/agents/`（不含 store 目录），本测试是那一路的回归
/// 锁（旧装配 = boundary 全量注入，必红）。
#[tokio::test]
async fn project_loop_checkpoint_extra_roots_only_user_roots() {
    let home = unique_home("ckpt_xr");
    write_mini_model_config(&home);
    let project_dir = home.join("proj_a");
    let extra_dir = home.join("shared_assets");
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::create_dir_all(&extra_dir).unwrap();
    let shared = shared_for(&home);
    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let session_store = main_loop.session_store().cloned().unwrap();

    // 1. 降级形态 + extra_dirs：精确 = 用户根。
    let mut entry_with = entry_for("p_ckpt_xr01", &project_dir);
    entry_with.extra_dirs = vec![extra_dir.to_string_lossy().to_string()];
    let loop_with = build_project_agent_loop(&shared, &entry_with, Arc::clone(&session_store))
        .expect("project loop with extra_dirs builds");
    let roots = loop_with
        .checkpoint_store()
        .expect("项目 loop 带 checkpoint store")
        .extra_roots();
    assert_eq!(
        roots,
        vec![extra_dir.clone()],
        "checkpoint 扩展根必须精确 = 用户 extra_dirs: {roots:?}"
    );

    // 2. 无 extra_dirs → 空（Bot 域根一个不进）。
    let loop_plain = build_project_agent_loop(
        &shared,
        &entry_for("p_ckpt_xr02", &project_dir),
        session_store,
    )
    .expect("plain project loop builds");
    let roots = loop_plain
        .checkpoint_store()
        .expect("项目 loop 带 checkpoint store")
        .extra_roots();
    assert!(
        roots.is_empty(),
        "无附加目录项目 loop 扩展根恒空: {roots:?}"
    );

    // 3. 主 loop（知识库配置缺席 = 关）→ 空。
    let main_roots = main_loop
        .checkpoint_store()
        .expect("主 loop 带 checkpoint store")
        .extra_roots();
    assert!(
        main_roots.is_empty(),
        "主 loop（知识库关）扩展根恒空，不得含 `<ws>/agents/` 等内部根: {main_roots:?}"
    );
    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home);
}

/// checkpoint 扩展根装配（常规形态：agent_home 在场 + 知识库启用）：
/// extra_dirs ∪ 知识库双根，其中 code_root（= 项目目录 = checkpoint 主根）
/// 被注册闸「主根内」规则丢弃、agent_home / `<ws>/agents/` 两道防线都挡
/// （常规形态 store 落 `agent_home/checkpoints/`）；知识库关 → 只剩用户根。
#[tokio::test]
async fn project_loop_checkpoint_extra_roots_user_roots_plus_knowledge_pair() {
    let home = unique_home("ckpt_kb");
    write_mini_model_config(&home);
    let project_dir = home.join("proj");
    let extra_dir = home.join("shared_assets");
    let kb_info = home.join("kb-info");
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::create_dir_all(&extra_dir).unwrap();
    std::fs::create_dir_all(&kb_info).unwrap();
    let shared = shared_for(&home);
    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let session_store = main_loop.session_store().cloned().unwrap();

    let mirror_home =
        nemesis_path::resolve_agent_home_in_workspace(&shared.workspace_dir(), "kbckpt01");
    let kb_path = nemesis_path::knowledge_config_path_in_agent_home(&mirror_home);
    let code_root = project_dir.to_string_lossy().replace('\\', "/");
    let info_root = format!("{}/kb-info", home.to_string_lossy().replace('\\', "/"));
    let save = |enabled: bool| {
        nemesis_config::knowledge::save_knowledge_config(
            &kb_path,
            &nemesis_config::knowledge::KnowledgeConfig {
                enabled,
                pairs: vec![nemesis_config::knowledge::KnowledgePair {
                    code_root: code_root.clone(),
                    info_root: info_root.clone(),
                    tiangong_load: nemesis_config::knowledge::TIANGONG_LOAD_POINTER.to_string(),
                }],
                tiangong: None,
            },
        )
        .expect("save mirror knowledge config");
    };

    // 1. 知识库启用：= 用户根 ∪ 知识库双根 − 主根内（code_root 丢弃）。
    save(true);
    let mut spec = super::AgentLoopSpec::from_project(&entry_for("p_ckpt_kb01", &project_dir));
    spec.agent_home = Some(mirror_home.clone());
    spec.extra_dirs = vec![extra_dir.clone()];
    let loop_arc = super::build_agent_loop_from_spec(&shared, &spec, Arc::clone(&session_store))
        .expect("project loop builds with agent home");
    let roots = loop_arc
        .checkpoint_store()
        .expect("项目 loop 带 checkpoint store")
        .extra_roots();
    assert_eq!(
        roots,
        vec![extra_dir.clone(), kb_info.clone()],
        "扩展根 = extra_dirs ∪ 知识库 info_root（code_root=主根 丢弃、Bot 域根不进）: {roots:?}"
    );

    // 2. 知识库关 → 只剩用户根。
    save(false);
    let mut spec = super::AgentLoopSpec::from_project(&entry_for("p_ckpt_kb02", &project_dir));
    spec.agent_home = Some(mirror_home.clone());
    spec.extra_dirs = vec![extra_dir.clone()];
    let loop_arc = super::build_agent_loop_from_spec(&shared, &spec, session_store)
        .expect("project loop builds with agent home");
    let roots = loop_arc
        .checkpoint_store()
        .expect("项目 loop 带 checkpoint store")
        .extra_roots();
    assert_eq!(
        roots,
        vec![extra_dir.clone()],
        "知识库关 = 零知识库根: {roots:?}"
    );

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home);
}

/// 主 loop checkpoint 扩展根随知识库配置（装配正向派生回归锁）：关/缺席 =
/// 空；开 = 知识库配对双根（排序去重）；祖先形态（code_root 是主工作区的
/// 父目录——保存面校验不查与主工作区重叠，手改/侧路配置可绕过）被 store
/// 级注册闸「自指」规则剔除（主影子库/索引都在该根之下）。
#[tokio::test]
async fn main_loop_checkpoint_extra_roots_follow_knowledge_config() {
    let home = unique_home("ckpt_main");
    write_mini_model_config(&home);
    let shared = shared_for(&home);
    let ws = shared.workspace_dir();
    let kb_path = nemesis_path::resolve_workspace_knowledge_config_path_in_workspace(&ws);

    // 1. 配置缺席 = 关 → 空。
    let loop_off = build_agent_loop(&shared).expect("main loop builds");
    let roots = loop_off
        .checkpoint_store()
        .expect("主 loop 带 checkpoint store")
        .extra_roots();
    assert!(roots.is_empty(), "知识库缺席 = 空: {roots:?}");

    // 2. 开（双根都在主工作区外）→ 配对双根，排序去重。
    let kb_code = home.join("kb_code");
    let kb_info = home.join("kb-info2");
    std::fs::create_dir_all(&kb_code).unwrap();
    std::fs::create_dir_all(&kb_info).unwrap();
    let fwd = |p: &Path| p.to_string_lossy().replace('\\', "/");
    nemesis_config::knowledge::save_knowledge_config(
        &kb_path,
        &nemesis_config::knowledge::KnowledgeConfig {
            enabled: true,
            pairs: vec![nemesis_config::knowledge::KnowledgePair {
                code_root: fwd(&kb_code),
                info_root: fwd(&kb_info),
                tiangong_load: nemesis_config::knowledge::TIANGONG_LOAD_POINTER.to_string(),
            }],
            tiangong: None,
        },
    )
    .expect("save workspace knowledge config");
    let loop_on = build_agent_loop(&shared).expect("main loop builds");
    let roots = loop_on
        .checkpoint_store()
        .expect("主 loop 带 checkpoint store")
        .extra_roots();
    let mut expected = vec![kb_code.clone(), kb_info.clone()];
    expected.sort();
    expected.dedup();
    assert_eq!(
        roots, expected,
        "主 loop 扩展根 = 知识库配对双根: {roots:?}"
    );

    // 3. 祖先形态（code_root = home，含主工作区与 checkpoint 存储自身）：
    //    注册闸「自指」剔除 code_root，只剩界外 info_root（读盘面 fail-
    //    closed 不跑 operational 校验——store 级规则是兜底防线）。
    let kb_info3 = unique_home("ckpt_main_kb3").join("kb-info3");
    std::fs::create_dir_all(&kb_info3).unwrap();
    nemesis_config::knowledge::save_knowledge_config(
        &kb_path,
        &nemesis_config::knowledge::KnowledgeConfig {
            enabled: true,
            pairs: vec![nemesis_config::knowledge::KnowledgePair {
                code_root: fwd(&home),
                info_root: fwd(&kb_info3),
                tiangong_load: nemesis_config::knowledge::TIANGONG_LOAD_POINTER.to_string(),
            }],
            tiangong: None,
        },
    )
    .expect("save ancestor-form knowledge config");
    let loop_anc = build_agent_loop(&shared).expect("main loop builds");
    let roots = loop_anc
        .checkpoint_store()
        .expect("主 loop 带 checkpoint store")
        .extra_roots();
    assert_eq!(
        roots,
        vec![kb_info3.clone()],
        "祖先形态 code_root 含 store 自身 → 注册闸剔除，只留界外 info_root: {roots:?}"
    );

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home);
}

/// BUG-20261206-079 回归：围栏档位联动——off 档（restrict 键缺席）时
/// 主/项目 loop 的 discipline 证伪 exec 围栏联动放开（restrict_exec=false，
/// 与主 loop WorkspaceBoundary 同语义）；显式 true 照读（显式键永远优先，
/// 围栏无主闸例外）。此前集群/项目 loop 读 typed 字段（缺席恒 true），
/// off 档不联动，三 loop 语义分叉。
#[tokio::test]
async fn off_level_discipline_restrict_follows_tier_resolver() {
    // off + 键缺席 → 放开（联动）
    let home = unique_home("off_disc");
    write_mini_model_config_extra(
        &home,
        serde_json::json!({
            "security": { "level": "off" },
            "agents": {
                "defaults": { "spill_retention_days": 3 },
                "discipline": { "enabled": true }
            }
        }),
    );
    let project_dir = home.join("proj");
    std::fs::create_dir_all(&project_dir).unwrap();
    let shared = shared_for(&home);

    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let main_disc = main_loop
        .discipline_state()
        .expect("discipline wired on main loop");
    assert!(
        !main_disc.restrict_exec(),
        "off 档缺席 → 主 loop discipline 证伪围栏联动放开"
    );

    let project_loop = build_project_agent_loop(
        &shared,
        &entry_for("p_offdisc01", &project_dir),
        main_loop.session_store().cloned().unwrap(),
    )
    .expect("project loop builds");
    let proj_disc = project_loop
        .discipline_state()
        .expect("discipline wired on project loop");
    assert!(
        !proj_disc.restrict_exec(),
        "off 档缺席 → 项目 loop discipline 证伪围栏联动放开"
    );

    // off + 显式 restrict=true → 显式键照读（显式键永远优先）
    let home2 = unique_home("off_disc_explicit");
    write_mini_model_config_extra(
        &home2,
        serde_json::json!({
            "security": { "level": "off" },
            "agents": {
                "defaults": { "spill_retention_days": 3, "restrict_to_workspace": true },
                "discipline": { "enabled": true }
            }
        }),
    );
    let shared2 = shared_for(&home2);
    let main_loop2 = build_agent_loop(&shared2).expect("main loop builds (explicit)");
    assert!(
        main_loop2
            .discipline_state()
            .expect("discipline wired (explicit)")
            .restrict_exec(),
        "off + 显式 restrict=true → 显式键照读（围栏不随档位放开）"
    );

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home);
    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home2);
}

// ---------------------------------------------------------------------------
// BUG-20261212-105：记录 loop provider 跟随统一默认槽（模型热切漏臂修复）
// ---------------------------------------------------------------------------

/// 记录收到的 model 名并回显 sentinel:{model} 的哑 provider（槽哨兵）。
struct SlotSentinelProvider;

#[async_trait::async_trait]
impl nemesis_providers::router::LLMProvider for SlotSentinelProvider {
    async fn chat(
        &self,
        _messages: &[nemesis_providers::types::Message],
        _tools: &[nemesis_providers::types::ToolDefinition],
        model: &str,
        _options: &nemesis_providers::types::ChatOptions,
    ) -> Result<nemesis_providers::types::LLMResponse, nemesis_providers::failover::FailoverError>
    {
        Ok(nemesis_providers::types::LLMResponse {
            content: format!("sentinel:{model}"),
            tool_calls: vec![],
            finish_reason: "stop".to_string(),
            usage: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
            raw_request_body: None,
            raw_response_body: None,
        })
    }

    fn default_model(&self) -> &str {
        "sentinel-m"
    }

    fn name(&self) -> &str {
        "slot-sentinel"
    }
}

#[tokio::test]
async fn record_loop_provider_follows_default_slot_swap() {
    let home = unique_home("slotfollow");
    write_mini_model_config(&home);
    let shared = shared_for(&home);
    let main_loop = build_agent_loop(&shared).expect("main loop builds");
    let session_store = main_loop.session_store().cloned().unwrap();

    let exec_root = home.join("agents").join("recslot").join("home");
    std::fs::create_dir_all(&exec_root).unwrap();
    let mut record = nemesis_taskstore::AgentRecord::new_provisioning(
        "aaaaf111aaaaaaaaaaaaaaaaaaaaaaa1",
        "slot-agent",
        "selfbuilt",
    );
    record.exec_root = exec_root.to_string_lossy().to_string();
    let spec = super::AgentLoopSpec::from_record(&record);
    let record_loop = super::build_agent_loop_from_spec(&shared, &spec, session_store)
        .expect("record loop builds");

    // 对照臂：项目 loop 钉扎具体 provider（reload_providers 热换通路承载
    // ——不得被 default_following 包装劫持）。
    let proj_dir = home.join("projslot");
    std::fs::create_dir_all(proj_dir.join(".git")).unwrap();
    let entry = entry_for("p_slotctrl001", &proj_dir);
    let proj_spec = super::AgentLoopSpec::from_project(&entry);
    let proj_loop = super::build_agent_loop_from_spec(
        &shared,
        &proj_spec,
        main_loop.session_store().cloned().unwrap(),
    )
    .expect("project loop builds");

    let record_model = record_loop.active_model();

    // 槽未动：捕获 provider 指向 127.0.0.1:9 → record 臂 chat 必 Err。
    assert!(
        record_loop
            .provider_arc()
            .chat(&record_model, Vec::new(), None, Vec::new())
            .await
            .is_err(),
        "前置：捕获 provider 离线，record 臂 chat 必失败"
    );

    // set_default 热切（统一默认槽 swap）→ record 臂经 wrapper 立即委派
    // 哨兵；项目臂不受槽影响（仍打捕获 provider，恒 Err）。
    nemesis_providers::default_slot::swap(
        Arc::new(SlotSentinelProvider),
        "sentinel-m",
        "test/sentinel-m",
    );
    let reply = record_loop
        .provider_arc()
        .chat(&record_model, Vec::new(), None, Vec::new())
        .await
        .expect("BUG-20261212-105：record loop 应跟随默认槽（wrapper 委派哨兵）");
    assert!(
        reply.content.starts_with("sentinel:"),
        "record 臂应回哨兵响应, got: {}",
        reply.content
    );
    assert!(
        proj_loop
            .provider_arc()
            .chat(&proj_loop.active_model(), Vec::new(), None, Vec::new())
            .await
            .is_err(),
        "对照：项目臂钉扎具体 provider，不被槽劫持"
    );

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home);
}

/// 批次 4（LSP 多根单会话化）装配面精确断言：项目 loop 装配必须把
/// [项目目录, 注册表 extra_dirs] 注册进 LSP folder 注册表（顺序精确、
/// 不混入其他根）；重复装配（同根多项目 / 无 extra_dirs）幂等去重，
/// 注册集不变。
#[cfg(feature = "lsp")]
#[tokio::test]
async fn project_loop_registers_lsp_folders_project_plus_extra_dirs() {
    let home = unique_home("lsp_folders");
    write_mini_model_config(&home);
    let project_dir = home.join("proj_a");
    let extra_dir = home.join("shared_assets");
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::create_dir_all(&extra_dir).unwrap();

    let shared = shared_for(&home);
    let session_store = Arc::new(nemesis_agent::session::SessionStore::new_in_memory());

    let mut entry = entry_for("p_lspfold1", &project_dir);
    entry.extra_dirs = vec![extra_dir.to_string_lossy().to_string()];
    let _loop_a = build_project_agent_loop(&shared, &entry, Arc::clone(&session_store))
        .expect("project loop builds");
    assert_eq!(
        shared.lsp_manager.registered_folders(),
        vec![project_dir.clone(), extra_dir.clone()],
        "LSP folder 注册集必须精确 = [项目目录, extra_dirs]（顺序保持）"
    );

    // 二次装配（同根无 extra_dirs 项目）→ 注册集幂等去重，不变。
    let entry_plain = entry_for("p_lspfold2", &project_dir);
    let _loop_b = build_project_agent_loop(&shared, &entry_plain, session_store)
        .expect("plain project loop builds");
    assert_eq!(
        shared.lsp_manager.registered_folders(),
        vec![project_dir.clone(), extra_dir.clone()],
        "重复装配必须幂等去重，注册集不变"
    );

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home);
}

/// F8 回归锁（2026-12-25 提交前复审）：项目围栏放行根单一真相源
/// [`project_fence_base_roots`]——gateway 侧 boundary 与 executor 子进程
/// 围栏两侧同源消费，根清单与顺序精确钉死（旧 executor 侧手拼漏
/// `<ws>/agents/` 的装配必红）。纯函数零 IO，无需 loop 装配。
#[test]
fn project_fence_base_roots_single_source_order() {
    let home = unique_home("fence_roots");
    let agent_home = home
        .join("agents")
        .join("project")
        .join("p_fence")
        .join("home");
    let extra = home.join("shared_assets");
    let roots = super::project_fence_base_roots(
        Some(agent_home.as_path()),
        &home,
        std::slice::from_ref(&extra),
    );
    assert_eq!(
        roots,
        vec![
            agent_home,
            nemesis_path::resolve_agents_root_in_workspace(&home),
            extra,
        ],
        "围栏基根必须精确 = [agent_home, <ws>/agents/, extra_dirs]（顺序保持）"
    );

    // agent_home 缺席形态（记录/降级）：只少第一根；extra_dirs 空不产空段。
    let roots = super::project_fence_base_roots(None, &home, &[]);
    assert_eq!(
        roots,
        vec![nemesis_path::resolve_agents_root_in_workspace(&home)],
        "agent_home 缺席 = [agents 树]: {roots:?}"
    );

    let _ = nemesis_utils::fsutil::remove_dir_all_retry(&home);
}
