//! Tests for `PluginsHandler`（插件状态总览，2026-08-29）。
//! 直连 workspace 方法 + **dispatch 级**（handle_cmd 裸名——commands.list
//! 事故match 臂命令名错误只有 dispatch 层能抓住）。

use super::*;

fn ws(dir: &tempfile::TempDir) -> String {
    dir.path().to_string_lossy().to_string()
}

fn make_ctx(dir: &tempfile::TempDir) -> RequestContext {
    use crate::api_handlers::AppState;
    use crate::events::EventHub;
    use crate::session::SessionManager;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Instant;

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
        model_name: Arc::new(parking_lot::Mutex::new(String::new())),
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
        session_id: "test-session".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

#[test]
fn plugins_list_reports_full_native_catalog_without_error() {
    let dir = tempfile::tempdir().unwrap();
    let r = PluginsHandler::new().plugins_list(&ws(&dir)).unwrap();

    let arr = r["plugins"].as_array().unwrap();
    // 目录 = nemesis-config NativePluginId::ALL 八成员（宿主器官名册；
    // 2026-12-05 P0.7 基建通用化起名册冻结——新 C-ABI 插件走纯轨目录
    // 扫描自动发现，pure_plugins 分节承载。历史补登记：plugin_vm 此前 VM
    // 显示通道被误列「未识别的库」的花名册缺口根修；plugin_roaming 同款
    // 缺口第二例；plugin_resources 第三例 2026-11-12；plugin_mail 第四例
    // 2026-11-18）。
    let ids: Vec<&str> = arr.iter().filter_map(|p| p["id"].as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "plugin_onnx",
            "plugin_ui",
            "eval_monitor_dll",
            "plugin_wasm",
            "plugin_vm",
            "plugin_roaming",
            "plugin_resources",
            "plugin_mail"
        ]
    );

    // 测试进程 exe 旁没有 plugins/ → found:false 是合法状态（不报错）。
    for p in arr {
        assert_eq!(p["found"], false, "test env has no plugins dir: {p}");
        // 开关缺省 = 启用（向后兼容语义）；生效语义标记在位。
        assert_eq!(p["enabled"], true, "{p}");
        assert_eq!(p["immediate_effect"], p["id"] == "eval_monitor_dll", "{p}");
        // probe 未注入 = dormant 诚实降级。
        assert_eq!(p["signature"]["mode"], "dormant", "{p}");
    }
    // 未知库清单字段在位（测试环境无 plugins/ 目录 = 空表）。
    assert_eq!(r["unrecognized_libraries"], serde_json::json!([]));

    // 纯轨面（P0.7）：probe 未注入 = 空表诚实降级（与签名 dormant 同语义）。
    assert_eq!(r["pure_plugins"]["loaded"], serde_json::json!([]), "{r}");
    assert_eq!(r["pure_plugins"]["unloaded"], serde_json::json!([]), "{r}");

    // feature 状态数组已迁出（system.features / About 页构建形态 tab 消费）——
    // 这里钉「不再返回」，防止旧字段悄悄回潮。
    assert!(
        r.get("features").is_none(),
        "plugins.list 不再携带 features（迁至 system.features）：{r}"
    );
}

#[tokio::test]
async fn native_set_enabled_persists_and_list_reflects() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let h = PluginsHandler::new();

    // 关掉 plugin_ui。
    let out = h
        .handle_cmd(
            "native_set_enabled",
            Some(serde_json::json!({ "id": "plugin_ui", "enabled": false })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["enabled"], serde_json::json!(false));
    assert_eq!(out["immediate_effect"], serde_json::json!(false));

    // 清单反映开关（其他条目仍缺省启用）。
    let r = h.handle_cmd("list", None, &ctx).await.unwrap().unwrap();
    for p in r["plugins"].as_array().unwrap() {
        let expected = p["id"] != "plugin_ui";
        assert_eq!(p["enabled"], expected, "{p}");
    }

    // 未知 id → loud；缺字段 → loud。
    let err = h
        .handle_cmd(
            "native_set_enabled",
            Some(serde_json::json!({ "id": "nope", "enabled": true })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("未知原生插件 id"), "{err}");
    let err = h
        .handle_cmd("native_set_enabled", Some(serde_json::json!({})), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("id"), "{err}");
}

#[test]
fn pure_faces_from_probe_joins_trust_bits_and_degrades_empty() {
    // probe 有 pure 面：loaded 条目 join 运行期信任位；unloaded 原样透传；
    // probe 缺席 / 缺 pure 键 = 空表。
    // 信任位 join 经依赖注入直测（BUG-20261218-019）：生产包装读进程
    // 全局信任位，测试里 set→assert→reset 的窗口撞上并行测试读同一键 =
    // 偶发红（CI Linux shard 两次实录）——注入独立谓词，零全局态、
    // 并行安全。
    const KEY: &str = "plugin_trust_probe_face";
    let probe = serde_json::json!({
        "pure": {
            "loaded": [
                {"id": KEY, "prefix": "trust_probe", "tools": ["t1"],
                 "signature": {"mode": "warn", "state": "Abnormal", "detail": "x", "valid": false}},
                {"id": "plugin_signed_ok", "prefix": "signed_ok", "tools": [],
                 "signature": {"mode": "warn", "state": "Valid", "detail": "d", "valid": true}},
            ],
            "unloaded": [
                {"id": "plugin_other", "filename": "plugin_other.dll", "switch_state": "absent"}
            ],
        }
    });
    let (loaded, unloaded) = pure_faces_from_probe(&Some(probe));
    assert_eq!(loaded.len(), 2, "{loaded:?}");
    assert_eq!(loaded[0]["trusted"], false, "未信任 = false");
    assert_eq!(loaded[1]["trusted"], false);
    assert_eq!(
        unloaded[0]["filename"], "plugin_other.dll",
        "unloaded 原样透传"
    );

    let (loaded, _) = pure_faces_with(
        &Some(serde_json::json!({
            "pure": {"loaded": [{"id": KEY}, {"id": "plugin_signed_ok"}]}
        })),
        |id| id == KEY,
    );
    assert_eq!(loaded[0]["trusted"], true, "信任位 join（注入谓词命中）");
    assert_eq!(loaded[1]["trusted"], false, "谓词只命中注入键");

    // 降级面：probe None / 无 pure 键 → 空表。
    let (loaded, unloaded) = pure_faces_from_probe(&None);
    assert!(loaded.is_empty() && unloaded.is_empty());
    let (loaded, unloaded) = pure_faces_from_probe(&Some(serde_json::json!({})));
    assert!(loaded.is_empty() && unloaded.is_empty());
}

#[tokio::test]
async fn native_set_enabled_accepts_pure_keys_and_rejects_bad_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let h = PluginsHandler::new();

    // 纯轨键写：persist 进开关文件（字符串键；恒重启生效）。
    let out = h
        .handle_cmd(
            "native_set_enabled",
            Some(serde_json::json!({ "id": "plugin_purefixture", "enabled": true })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["immediate_effect"], serde_json::json!(false));
    assert!(
        out["note"]
            .as_str()
            .is_some_and(|s| s.contains("重启 gateway 后生效")),
        "{out}"
    );
    let config_dir = nemesis_path::workspace_config_dir(dir.path());
    assert_eq!(
        nemesis_config::plugins_native::load_enabled_opt(&config_dir, "plugin_purefixture"),
        Some(true),
        "字符串键落盘"
    );

    // 非法形态 loud：空裸名 / 大写裸名 / 非 plugin_ 前缀 / 含空格。
    for bad in ["plugin_", "plugin_Bad", "nope", "plugin_has space"] {
        let err = h
            .handle_cmd(
                "native_set_enabled",
                Some(serde_json::json!({ "id": bad, "enabled": true })),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(
            err.contains("未知原生插件 id") || err.contains("非法纯轨插件键"),
            "{bad}: {err}"
        );
    }
}

#[test]
fn plugins_list_onnx_detail_reflects_model_readiness() {
    let dir = tempfile::tempdir().unwrap();
    // 播种 embedding 配置（enabled + medium 档模型就绪）。
    let config_dir = dir.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.enhanced_memory.json"),
        serde_json::json!({
            "enabled": true,
            "active": "medium",
            "models": {
                "medium": {
                    "name": "all-MiniLM-L6-v2",
                    "dimension": 384,
                    "model_url": "https://example.invalid/model.onnx",
                    "tokenizer_url": "https://example.invalid/tokenizer.json",
                    "local_model_path": "",
                    "local_tokenizer_path": ""
                }
            },
            "auto_inject": false,
            "auto_inject_top_k": 3
        })
        .to_string(),
    )
    .unwrap();
    // 造一个假模型文件让 model_ready 为真。
    let model_dir = dir
        .path()
        .join("tools/memory/data/embedding/all-MiniLM-L6-v2");
    std::fs::create_dir_all(&model_dir).unwrap();
    std::fs::write(model_dir.join("model.onnx"), b"fake").unwrap();

    #[cfg(feature = "memory")]
    {
        let r = PluginsHandler::new().plugins_list(&ws(&dir)).unwrap();
        let onnx = &r["plugins"][0];
        assert_eq!(onnx["detail"]["enhanced_memory_enabled"], true);
        assert_eq!(onnx["detail"]["active_tier"], "medium");
        assert_eq!(onnx["detail"]["model_ready"], true);
    }
    #[cfg(not(feature = "memory"))]
    {
        let _ = ws(&dir);
    }
}

#[tokio::test]
async fn dispatch_list_via_bare_cmd_name() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let h = PluginsHandler::new();

    // 裸名 "list"（不是 "plugins.list"）——commands.list 事故的 dispatch 级钉。
    let r = h.handle_cmd("list", None, &ctx).await.unwrap().unwrap();
    assert!(
        r["plugins"].as_array().unwrap().len()
            == nemesis_config::plugins_native::NativePluginId::ALL.len()
    );

    // 未知子命令 → loud 错误。
    let err = h.handle_cmd("bogus", None, &ctx).await.unwrap_err();
    assert!(err.contains("unknown command: plugins.bogus"), "{err}");
}

#[tokio::test]
async fn dispatch_set_metrics_enabled_flips_and_roundtrips() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let h = PluginsHandler::new();

    // 关。
    let out = h
        .handle_cmd(
            "set_metrics_enabled",
            Some(serde_json::json!({ "enabled": false })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["enabled"], serde_json::json!(false));

    // 开。
    let out = h
        .handle_cmd(
            "set_metrics_enabled",
            Some(serde_json::json!({ "enabled": true })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["enabled"], serde_json::json!(true));

    // 缺 enabled 字段 → loud。
    let err = h
        .handle_cmd("set_metrics_enabled", Some(serde_json::json!({})), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("enabled"), "{err}");
}

// ---------------------------------------------------------------------------
// BUG-20261124-001 行为级：devkit 解包条目名统一词法闸（ADS 冒号/保留设备
// 名拒绝）。extract_zip_root_stripped 是 plugins-wasm 门控函数——测试同门控。
// ---------------------------------------------------------------------------

#[cfg(feature = "plugins-wasm")]
mod bug20261124_001_tests {
    // 不 glob 导入 super——函数按 `super::` 显式路径引用（clippy unused）。

    fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let cursor = std::io::Cursor::new(Vec::new());
        let mut w = zip::ZipWriter::new(cursor);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            w.start_file(*name, opts).unwrap();
            std::io::Write::write_all(&mut w, data).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn devkit_extract_rejects_ads_colon_entry() {
        // `dir/file.txt:ads` 形态（rustc 实证：写「成功」落进备用数据流，
        // 主流不可见）——统一词法闸必须整包拒绝。
        let bytes = zip_bytes(&[("devkit/dir/file.txt:ads", b"PAYLOAD")]);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out");
        let err = super::extract_zip_root_stripped(&bytes, &dest).unwrap_err();
        assert!(err.contains("路径不合法"), "{err}");
        assert!(
            !dest.join("dir").exists(),
            "冒号条目必须整体拒绝，不得部分落盘"
        );
    }

    #[test]
    fn devkit_extract_rejects_reserved_device_entry() {
        // `NUL` 写「成功」不产生文件（静默缺件）——保留名必须前置拒绝。
        // BUG-20261218-017：主干带尾随空格的 `NUL `（Win32 先剥尾随）同拒。
        for name in ["devkit/NUL", "devkit/NUL ", "devkit/nul .txt"] {
            let bytes = zip_bytes(&[(name, b"x")]);
            let dir = tempfile::tempdir().unwrap();
            let dest = dir.path().join("out");
            let err = super::extract_zip_root_stripped(&bytes, &dest).unwrap_err();
            assert!(err.contains("路径不合法"), "{name:?}: {err}");
        }
    }

    #[test]
    fn devkit_extract_normal_entries_still_land() {
        // 阳性对照：普通条目照常剥根目录落盘（闸不误伤合法包）。
        let bytes = zip_bytes(&[
            ("wasm-plugin-devkit/README.md", b"readme"),
            ("wasm-plugin-devkit/src/lib.rs", b"lib code"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out");
        let n = super::extract_zip_root_stripped(&bytes, &dest).unwrap();
        assert_eq!(n, 2);
        assert_eq!(std::fs::read(dest.join("README.md")).unwrap(), b"readme");
        assert_eq!(
            std::fs::read(dest.join("src").join("lib.rs")).unwrap(),
            b"lib code"
        );
    }
}
