//! #2 三档基线（W2，2026-11-20）：档位 → 默认对话模式的效果面测试。
//!
//! 装配链路 `build_agent_loop` → `apply_default_chat_mode`：
//! `security.level = "strict"` → loop 以 plan 模式起步（写类工具闸先
//! 收紧，`/build` 或 `chat.set_mode` 放开）；basic（缺席 = 出厂形态）与
//! standard → build（升级零行为突变）。独立夹具（不复用 tests.rs 的
//! cluster 门夹具——本模块无 feature 门，默认构建必跑）。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{SharedResources, build_agent_loop};
use nemesis_agent::AgentMode;

// ---------------------------------------------------------------------------
// 夹具（projects_factory_tests 同款：唯一临时目录 + 离线安全模型条目）
// ---------------------------------------------------------------------------

fn unique_home(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "nb_seclvl_factory_{tag}_{}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        seq
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_config(home: &Path, level: Option<&str>) {
    let mut sec = serde_json::json!({});
    if let Some(l) = level {
        sec["level"] = serde_json::json!(l);
    }
    let cfg = serde_json::json!({
        "security": sec,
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

fn shared_for(home: &Path) -> Arc<SharedResources> {
    Arc::new(SharedResources {
        home: home.to_path_buf(),
        ..Default::default()
    })
}

// ---------------------------------------------------------------------------
// 效果面：档位 → loop 起步模式
// ---------------------------------------------------------------------------

#[tokio::test]
async fn strict_level_starts_loop_in_plan_mode() {
    let home = unique_home("strict");
    write_config(&home, Some("strict"));
    let loop_ = build_agent_loop(&shared_for(&home)).expect("loop builds");
    assert_eq!(
        loop_.mode(),
        AgentMode::Plan,
        "strict 档必须以 plan 模式起步（写类工具闸先收紧）"
    );
}

#[tokio::test]
async fn basic_and_standard_levels_start_loop_in_build_mode() {
    // basic = 出厂缺省（键缺席同语义）。
    let home = unique_home("absent");
    write_config(&home, None);
    let loop_ = build_agent_loop(&shared_for(&home)).expect("loop builds");
    assert_eq!(
        loop_.mode(),
        AgentMode::Build,
        "security.level 缺席（= basic）必须保持 build 起步（升级零行为突变）"
    );

    let home2 = unique_home("basic");
    write_config(&home2, Some("basic"));
    let loop2 = build_agent_loop(&shared_for(&home2)).expect("loop builds");
    assert_eq!(loop2.mode(), AgentMode::Build);

    let home3 = unique_home("standard");
    write_config(&home3, Some("standard"));
    let loop3 = build_agent_loop(&shared_for(&home3)).expect("loop builds");
    assert_eq!(
        loop3.mode(),
        AgentMode::Build,
        "standard 档不收紧对话模式（plan 是 strict 专属）"
    );
}

#[tokio::test]
async fn invalid_level_falls_back_to_build_mode() {
    // 非法档位 typed 读回落 Basic → build 起步；装配 WARN 在 gateway 侧
    // （resolve_security_level_checked），这里锁 loop 侧行为不炸不猜。
    let home = unique_home("invalid");
    write_config(&home, Some("paranoid"));
    let loop_ = build_agent_loop(&shared_for(&home)).expect("loop builds");
    assert_eq!(loop_.mode(), AgentMode::Build);
}

// ---------------------------------------------------------------------------
// off 档（2026-12-02 安全档位批）：loop 构造期裁决效果面
// ---------------------------------------------------------------------------

/// 任意 security 段 JSON 的配置写入（off 档测试用——含显式 enabled 组合）。
#[cfg(feature = "security")]
fn write_config_with_security(home: &Path, sec: serde_json::Value) {
    let cfg = serde_json::json!({
        "security": sec,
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

/// 造一个真插件 Arc（与 gateway 同构造；off 档测试的 shared 侧供体）。
#[cfg(feature = "security")]
async fn plugin_from_basic_home(tag: &str) -> Arc<nemesis_security::pipeline::SecurityPlugin> {
    let home = unique_home(tag);
    write_config(&home, None);
    crate::security::security_setup::build_security_plugin(&home)
        .await
        .expect("basic home must assemble security plugin")
}

#[cfg(feature = "security")]
mod off_level_loop_gate {
    use super::*;

    /// 进程级裁决矩阵（build_security_plugin 内聚解析效果面）：
    /// off → None / off + 显式 enabled=true → **仍 None**（enabled 键不参与
    /// 裁决——typed 物化地雷例外规则）/ 显式 enabled=false → None（现状
    /// 回归）/ 缺席（basic）→ Some（零漂移硬验收线）。
    #[tokio::test]
    async fn off_level_process_gate_matrix() {
        let home = unique_home("off_gate");
        write_config(&home, Some("off"));
        assert!(
            crate::security::security_setup::build_security_plugin(&home)
                .await
                .is_none(),
            "level=off → 插件不装配（主闸恒关）"
        );

        let home2 = unique_home("off_gate_explicit_true");
        write_config_with_security(
            &home2,
            serde_json::json!({ "level": "off", "enabled": true }),
        );
        assert!(
            crate::security::security_setup::build_security_plugin(&home2)
                .await
                .is_none(),
            "off + 显式 enabled=true 仍关（enabled 不参与裁决——例外规则效果面）"
        );

        let home3 = unique_home("off_gate_explicit_false");
        write_config_with_security(&home3, serde_json::json!({ "enabled": false }));
        assert!(
            crate::security::security_setup::build_security_plugin(&home3)
                .await
                .is_none(),
            "显式 enabled=false → None（现状回归）"
        );

        let home4 = unique_home("off_gate_basic_absent");
        write_config(&home4, None);
        assert!(
            crate::security::security_setup::build_security_plugin(&home4)
                .await
                .is_some(),
            "缺席（basic 出厂形态）→ 插件照常装配（零漂移硬验收线）"
        );
    }

    fn wiring_map(
        loop_: &nemesis_agent::r#loop::AgentLoop,
    ) -> std::collections::HashMap<&'static str, bool> {
        loop_.wiring_status().into_iter().collect()
    }

    /// loop 构造期裁决：off → loop 不挂安全管线（即使 SharedResources 里
    /// 插件 Arc 在场——切档重启 Agent 语义的效果面；插件 Arc 留在 shared
    /// 供切回复用）。ASM-08 装配自检对此形态必须豁免（build 能过 = 断言
    /// off-aware 的回归锁）。
    #[tokio::test]
    async fn off_level_loop_skips_plugin_even_when_shared_has_one() {
        let plugin = plugin_from_basic_home("off_loop_plugin_src").await;
        let off_home = unique_home("off_loop");
        write_config(&off_home, Some("off"));
        let shared = Arc::new(SharedResources {
            home: off_home.clone(),
            security_plugin: Some(plugin),
            ..Default::default()
        });
        let loop_ =
            build_agent_loop(&shared).expect("off 档 loop 构建必须成功（ASM-08 豁免 off 形态）");
        assert!(
            !wiring_map(&loop_)["security_plugin"],
            "off → loop 不挂安全管线（shared Arc 在场也不挂）"
        );
    }

    /// off + 显式 enabled=true：loop 同样不挂（例外规则在 loop 级同效——
    /// 防用户「我明明开了 enabled」困惑的负向锁）。
    #[tokio::test]
    async fn off_with_explicit_enabled_true_loop_still_skips() {
        let plugin = plugin_from_basic_home("off_explicit_loop_src").await;
        let off_home = unique_home("off_explicit_loop");
        write_config_with_security(
            &off_home,
            serde_json::json!({ "level": "off", "enabled": true }),
        );
        let shared = Arc::new(SharedResources {
            home: off_home.clone(),
            security_plugin: Some(plugin),
            ..Default::default()
        });
        let loop_ = build_agent_loop(&shared).expect("loop builds");
        assert!(
            !wiring_map(&loop_)["security_plugin"],
            "off + 显式 enabled=true → loop 仍不挂（enabled 不参与裁决）"
        );
    }

    /// 零漂移线：缺席（basic）+ shared 插件在场 → loop 照挂（裁决只动
    /// off 臂，非 off 档装配路径字节不变）。
    #[tokio::test]
    async fn basic_absent_loop_attaches_plugin_when_shared_has_one() {
        let plugin = plugin_from_basic_home("basic_loop_plugin_src").await;
        let home = unique_home("basic_loop");
        write_config(&home, None);
        let shared = Arc::new(SharedResources {
            home: home.clone(),
            security_plugin: Some(plugin),
            ..Default::default()
        });
        let loop_ = build_agent_loop(&shared).expect("loop builds");
        assert!(
            wiring_map(&loop_)["security_plugin"],
            "非 off 档 + shared 插件 → loop 照挂（零漂移）"
        );
    }
}

/// 围栏/SSRF 宿主效果面（build_shared_tool_config 单点裁决）：off 缺席 →
/// WorkspaceBoundary.restrict=false；off + 显式 true → true（显式键永远
/// 优先——围栏没有主闸那条例外）；basic 缺席 → true（零漂移）；off +
/// shared 插件在场 → SSRF 宿主槽 None（宿主随管线关）。
#[cfg(feature = "security")]
#[tokio::test]
async fn off_level_tool_config_boundary_and_ssrf_host() {
    use super::build_shared_tool_config;

    // off 缺席 → 围栏放开
    let off_home = unique_home("off_boundary");
    write_config(&off_home, Some("off"));
    let cfg = nemesis_config::load_config(&off_home.join("config.json")).expect("config parses");
    let (tc, _, _, _) = build_shared_tool_config(&shared_for(&off_home), &cfg, "mini-model", None);
    let boundary = tc.workspace_boundary.expect("boundary present");
    assert!(!boundary.restrict, "off 缺席 → 围栏缺省放开（档位联动）");
    assert!(
        tc.security.is_none(),
        "off + shared 插件缺席 → SSRF 宿主 None（基线形态）"
    );

    // off + 显式 restrict=true → 显式键照读
    let off_home2 = unique_home("off_boundary_explicit");
    write_config_with_security(&off_home2, serde_json::json!({ "level": "off" }));
    // 追加显式围栏键（write_config_with_security 不带 agents.defaults 围栏）
    let mut raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(off_home2.join("config.json")).unwrap())
            .unwrap();
    raw["agents"]["defaults"]["restrict_to_workspace"] = serde_json::json!(true);
    std::fs::write(
        off_home2.join("config.json"),
        serde_json::to_string_pretty(&raw).unwrap(),
    )
    .unwrap();
    let cfg2 = nemesis_config::load_config(&off_home2.join("config.json")).expect("config parses");
    let (tc2, _, _, _) =
        build_shared_tool_config(&shared_for(&off_home2), &cfg2, "mini-model", None);
    assert!(
        tc2.workspace_boundary.expect("boundary present").restrict,
        "off + 显式 restrict=true = true（显式键永远优先——围栏无主闸例外）"
    );

    // off + shared 插件在场 → SSRF 宿主随管线关
    let plugin = plugin_from_basic_home("off_boundary_plugin_src").await;
    let off_home3 = unique_home("off_boundary_with_plugin");
    write_config(&off_home3, Some("off"));
    let shared3 = Arc::new(SharedResources {
        home: off_home3.clone(),
        security_plugin: Some(plugin),
        ..Default::default()
    });
    let cfg3 = nemesis_config::load_config(&off_home3.join("config.json")).expect("config parses");
    let (tc3, _, _, _) = build_shared_tool_config(&shared3, &cfg3, "mini-model", None);
    assert!(
        tc3.security.is_none(),
        "off + shared 插件在场 → SSRF 宿主槽仍 None（宿主随管线关）"
    );

    // basic 缺席 + shared 插件在场 → 宿主照挂 + 围栏 true（零漂移）
    let plugin2 = plugin_from_basic_home("basic_boundary_plugin_src").await;
    let home4 = unique_home("basic_boundary");
    write_config(&home4, None);
    let shared4 = Arc::new(SharedResources {
        home: home4.clone(),
        security_plugin: Some(plugin2),
        ..Default::default()
    });
    let cfg4 = nemesis_config::load_config(&home4.join("config.json")).expect("config parses");
    let (tc4, _, _, _) = build_shared_tool_config(&shared4, &cfg4, "mini-model", None);
    assert!(
        tc4.security.is_some(),
        "basic 缺席 + shared 插件 → SSRF 宿主照挂（零漂移）"
    );
    assert!(
        tc4.workspace_boundary.expect("boundary present").restrict,
        "basic 缺席 → 围栏 true（零漂移）"
    );
}
