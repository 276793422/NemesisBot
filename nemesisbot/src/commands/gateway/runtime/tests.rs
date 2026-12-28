//! 启动缺 key 主动提问资格判定（`startup_missing_key_no_key`）单测。
//!
//! 背景（2026-12-11 实测误报）：webchat 条目 api_key 空是正确形态
//! （引擎驱动真实网页用浏览器登录态，免 key），旧判定只看「api_key
//! 是否为空」→ 用户一启用 webchat 就被发「未配置 API key」卡。

use super::startup_missing_key_no_key;
use nemesis_config::ProviderResolution;

fn res(protocol: &str, api_key: &str) -> ProviderResolution {
    ProviderResolution {
        protocol: protocol.to_string(),
        api_key: api_key.to_string(),
        ..Default::default()
    }
}

#[test]
fn webchat_entry_with_empty_key_is_exempt() {
    // webchat 免 key 族：api_key 空 = 正确形态，不发卡。
    assert!(!startup_missing_key_no_key(Some(&res("webchat", ""))));
}

#[test]
fn api_protocols_with_empty_key_still_ask() {
    // 普通 API 协议空 key 照发卡（本判定原语义不变）。
    assert!(startup_missing_key_no_key(Some(&res("", ""))));
    assert!(startup_missing_key_no_key(Some(&res("anthropic", ""))));
    assert!(startup_missing_key_no_key(Some(&res("openai", ""))));
}

#[test]
fn filled_key_never_asks() {
    // 有 key 永不发卡（任何协议）。
    assert!(!startup_missing_key_no_key(Some(&res("webchat", "k"))));
    assert!(!startup_missing_key_no_key(Some(&res("anthropic", "k"))));
}

#[test]
fn unresolved_ref_never_asks() {
    // 条目不在场（解析 Err → None）不发卡——该形态由启动 loud warn +
    // Dashboard banner 覆盖，不属本卡射程。
    assert!(!startup_missing_key_no_key(None));
}

#[test]
fn unknown_protocol_value_not_exempt() {
    // 非法协议值不豁免（normalize 失败 → 按需 key 处理，宁可发卡）。
    assert!(startup_missing_key_no_key(Some(&res("nonsense", ""))));
}

// ── BUG-20261228-089：托盘集群自启持久化内核的形状闸 ──
//
// config.json `cluster.enabled` 与 config.cluster.json `enabled` 是集群
// 成员资格的「活值镜像」（boot 装配 cluster_init.rs 两闸同源、checkpoint
// gc 每轮现读）。typed save 对缺段工作区落盘即 `"cluster": null`——内核
// 对 null 必须升格落键，对其余非对象形状 loud 拒且不落盘。
#[cfg(feature = "cluster")]
mod b089_tray_persist {
    use super::super::persist_enabled_flag;
    use serde_json::{Value, json};
    use tempfile::TempDir;

    fn seeded(content: &str) -> (TempDir, std::path::PathBuf) {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("cfg.json");
        std::fs::write(&path, content).unwrap();
        (tmp, path)
    }

    fn read(path: &std::path::Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    fn bytes(path: &std::path::Path) -> Vec<u8> {
        std::fs::read(path).unwrap()
    }

    #[test]
    fn null_section_upgrades_both_directions_and_keeps_siblings() {
        // start 向（补建臂）落 true → stop 向（不补建臂）落 false。
        let (_tmp, path) = seeded(r#"{"agents": {"max_turns": 3}, "cluster": null}"#);
        persist_enabled_flag(&path, Some("cluster"), true, true).unwrap();
        assert_eq!(
            read(&path),
            json!({"agents": {"max_turns": 3}, "cluster": {"enabled": true}})
        );
        persist_enabled_flag(&path, Some("cluster"), false, false).unwrap();
        let raw = read(&path);
        assert_eq!(raw["cluster"]["enabled"], json!(false));
        assert_eq!(raw["agents"]["max_turns"], json!(3));
    }

    #[test]
    fn non_object_section_loud_rejects_and_leaves_file_intact() {
        for bad in [
            r#"{"cluster": false}"#,
            r#"{"cluster": "on"}"#,
            r#"{"cluster": []}"#,
            r#"{"cluster": 1}"#,
        ] {
            let (_tmp, path) = seeded(bad);
            let before = bytes(&path);
            let err = persist_enabled_flag(&path, Some("cluster"), true, true)
                .expect_err("非对象段必须 Err 而非静默跳过");
            assert!(err.contains("cluster"), "err={err}");
            assert!(err.contains("section"), "err={err}");
            assert!(err.contains("write refused, file intact"), "err={err}");
            assert_eq!(bytes(&path), before, "拒绝即文件未动：{bad}");
            let err = persist_enabled_flag(&path, Some("cluster"), false, false)
                .expect_err("stop 向同样拒");
            assert!(err.contains("cluster"), "err={err}");
            assert_eq!(bytes(&path), before, "拒绝即文件未动：{bad}");
        }
    }

    #[test]
    fn null_top_level_upgrades_in_both_forms() {
        // 文件体为 `null`（顶层空占位）：段形态与顶层键形态都升格。
        let (_tmp, path) = seeded("null");
        persist_enabled_flag(&path, Some("cluster"), true, true).unwrap();
        assert_eq!(read(&path), json!({"cluster": {"enabled": true}}));

        let (_tmp, path) = seeded("null");
        persist_enabled_flag(&path, None, false, true).unwrap();
        assert_eq!(read(&path), json!({"enabled": true}));
    }

    #[test]
    fn non_object_top_level_loud_rejects_in_both_forms() {
        for bad in ["[1]", "\"x\"", "false", "3"] {
            let (_tmp, path) = seeded(bad);
            let before = bytes(&path);
            let err = persist_enabled_flag(&path, Some("cluster"), true, true)
                .expect_err("顶层非对象必须 Err 而非静默跳过");
            assert!(err.contains("top-level"), "err={err}");
            assert!(err.contains("write refused, file intact"), "err={err}");
            assert_eq!(bytes(&path), before, "拒绝即文件未动：{bad}");
            let err = persist_enabled_flag(&path, None, false, true).expect_err("顶层键形态同样拒");
            assert!(err.contains("top-level"), "err={err}");
            assert_eq!(bytes(&path), before, "拒绝即文件未动：{bad}");
        }
    }

    #[test]
    fn top_level_flag_flips_and_keeps_token_and_peers() {
        // config.cluster.json 形态：顶层 `enabled` 翻转，token 等兄弟键原样
        // 保留（REL-002：含 token 文件不得丢键）。
        let (_tmp, path) =
            seeded(r#"{"enabled": false, "token": "secret-token", "port": 3567, "name": "n"}"#);
        persist_enabled_flag(&path, None, false, true).unwrap();
        let raw = read(&path);
        assert_eq!(raw["enabled"], json!(true));
        assert_eq!(raw["token"], json!("secret-token"));
        assert_eq!(raw["port"], json!(3567));
        persist_enabled_flag(&path, None, false, false).unwrap();
        let raw = read(&path);
        assert_eq!(raw["enabled"], json!(false));
        assert_eq!(raw["token"], json!("secret-token"));
    }

    #[test]
    fn absent_file_is_noop_and_not_created() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("absent.json");
        persist_enabled_flag(&path, Some("cluster"), true, true).unwrap();
        persist_enabled_flag(&path, None, false, true).unwrap();
        assert!(!path.exists(), "文件缺席 = 该层未初始化，不代建");
    }

    #[test]
    fn absent_section_created_only_when_asked() {
        // start 向补建；stop 向不补建（文件字节不动）。
        let (_tmp, path) = seeded("{}");
        persist_enabled_flag(&path, Some("cluster"), true, true).unwrap();
        assert_eq!(read(&path), json!({"cluster": {"enabled": true}}));

        let (_tmp, path) = seeded("{}");
        persist_enabled_flag(&path, Some("cluster"), false, false).unwrap();
        assert_eq!(read(&path), json!({}));
    }

    #[test]
    fn existing_section_fields_survive_the_flip() {
        let (_tmp, path) =
            seeded(r#"{"cluster": {"enabled": false, "port": 49001, "name": "node-a"}}"#);
        persist_enabled_flag(&path, Some("cluster"), true, true).unwrap();
        assert_eq!(
            read(&path),
            json!({"cluster": {"enabled": true, "port": 49001, "name": "node-a"}})
        );
    }

    #[test]
    fn parse_failure_is_loud_and_leaves_file_intact() {
        let (_tmp, path) = seeded("{ not json");
        let before = bytes(&path);
        let err = persist_enabled_flag(&path, Some("cluster"), true, true)
            .expect_err("解析失败必须 Err 而非静默跳过");
        assert!(err.contains("parse failed"), "err={err}");
        assert!(err.contains("file intact"), "err={err}");
        assert_eq!(bytes(&path), before);
    }

    #[test]
    fn typed_save_output_with_null_cluster_section_is_upgraded() {
        // 真实生产者：typed load+save 对缺段工作区落盘即 `"cluster": null`。
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("config.json");
        std::fs::write(&path, r#"{"agents": {"max_turns": 3}}"#).unwrap();
        let mut cfg = nemesis_config::load_config(&path).unwrap();
        assert!(cfg.cluster.is_none(), "前置：存量工作区无 cluster 段");
        nemesis_config::save_config(&path, &mut cfg).unwrap();
        assert!(
            read(&path).get("cluster").is_some_and(|c| c.is_null()),
            "前置：typed save 对缺段配置写出 cluster:null（实际: {}）",
            read(&path)["cluster"]
        );

        // 托盘 start：null 升格落键；typed 读侧（boot 两闸同源判定）由
        // 「未启用」翻为「已启用」。
        persist_enabled_flag(&path, Some("cluster"), true, true).unwrap();
        assert_eq!(read(&path)["cluster"]["enabled"], json!(true));
        assert!(
            nemesis_config::load_config(&path)
                .unwrap()
                .cluster
                .as_ref()
                .is_some_and(|c| c.enabled),
            "typed 读侧须看到 cluster.enabled=true"
        );
    }
}
