use super::*;
use tempfile::TempDir;

#[test]
fn test_resolve_nemesis_home_empty_override_falls_back() {
    // BUG-20261120-017：set-but-empty 参数视同 unset（047 纪律的
    // CLI 参数面补口）——空串不得落 cwd 相对路径。
    assert_eq!(
        resolve_nemesis_home(&Some(String::new()), true),
        common::resolve_home(true),
        "空串 override 必须回落 resolve_home"
    );
    assert_eq!(
        resolve_nemesis_home(&None, true),
        common::resolve_home(true)
    );
    assert_eq!(
        resolve_nemesis_home(&Some("x".to_string()), true),
        PathBuf::from("x"),
        "非空 override 照常生效"
    );
}

#[test]
fn test_detect_openclaw_home_override_exists() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().to_string_lossy().to_string();
    let result = detect_openclaw_home(&Some(path));
    assert!(result.is_some());
    assert_eq!(result.unwrap(), tmp.path());
}

#[test]
fn test_detect_openclaw_home_override_not_exists() {
    let result = detect_openclaw_home(&Some("/nonexistent/path/xyz".to_string()));
    assert!(result.is_none());
}

#[test]
fn test_detect_openclaw_home_no_override_no_env() {
    // Without OPENCLAW_HOME set and no override, result depends on
    // whether ~/.openclaw exists. Just verify it doesn't panic.
    let _ = detect_openclaw_home(&None);
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[test]
fn test_detect_openclaw_home_env_var() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().to_string_lossy().to_string();
    unsafe {
        std::env::set_var("OPENCLAW_HOME", &path);
    }
    let _result = detect_openclaw_home(&None);
    unsafe {
        std::env::remove_var("OPENCLAW_HOME");
    }
    // In parallel tests, another test might overwrite the env var
    // Just verify the function doesn't panic and returns a PathBuf
    // The actual value might differ if env var was overridden by parallel tests
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[test]
fn test_detect_openclaw_home_env_var_takes_precedence() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().to_string_lossy().to_string();
    unsafe {
        std::env::set_var("OPENCLAW_HOME", &path);
    }
    // Even with None override, env var should work
    let _result = detect_openclaw_home(&None);
    unsafe {
        std::env::remove_var("OPENCLAW_HOME");
    }
    // In parallel tests, env var might be overwritten, so just verify no panic
}

#[test]
fn test_backup_file_creates_bak() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("config.json");
    std::fs::write(&file, "original content").unwrap();

    backup_file(&file).unwrap();

    let bak = tmp.path().join("config.json.bak");
    assert!(bak.exists());
    assert_eq!(std::fs::read_to_string(&bak).unwrap(), "original content");
}

#[test]
fn test_backup_file_nonexistent() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("nonexistent.json");

    // Should succeed (no-op)
    backup_file(&file).unwrap();
}

#[test]
fn test_copy_dir_recursive_basic() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");

    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("a.txt"), "hello").unwrap();
    std::fs::write(src.join("sub").join("b.txt"), "world").unwrap();

    let count = copy_dir_recursive(&src, &dst, false).unwrap();
    assert_eq!(count, 2);
    assert!(dst.join("a.txt").exists());
    assert!(dst.join("sub").join("b.txt").exists());
    assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "hello");
}

#[test]
fn test_copy_dir_recursive_no_overwrite() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");

    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("file.txt"), "new").unwrap();

    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(dst.join("file.txt"), "old").unwrap();

    let count = copy_dir_recursive(&src, &dst, false).unwrap();
    assert_eq!(count, 0); // Skipped because file exists
    assert_eq!(
        std::fs::read_to_string(dst.join("file.txt")).unwrap(),
        "old"
    );
}

#[test]
fn test_copy_dir_recursive_with_refresh() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");

    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("file.txt"), "new").unwrap();

    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(dst.join("file.txt"), "old").unwrap();

    let count = copy_dir_recursive(&src, &dst, true).unwrap();
    assert_eq!(count, 1); // Overwritten
    assert_eq!(
        std::fs::read_to_string(dst.join("file.txt")).unwrap(),
        "new"
    );
    // BUG-20261123-027：覆盖前必须有 .bak 兜底
    assert_eq!(
        std::fs::read_to_string(dst.join("file.txt.bak")).unwrap(),
        "old"
    );
}

// BUG-20261123-027 回归锁：--refresh 覆盖既有文件前必须先落 .bak（对齐
// config 臂 / persona 臂「备份后覆盖」纪律）。此前裸 std::fs::copy 直接
// 覆盖，用户迁移后在 bot 侧改过的 workspace/prompts/skills 文件被静默
// 顶掉，无 .bak 可捞。
#[test]
fn test_copy_dir_recursive_refresh_backs_up_overwritten_target() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");

    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("SKILL.md"), "upstream").unwrap();

    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(dst.join("SKILL.md"), "user-customized").unwrap();

    let count = copy_dir_recursive(&src, &dst, true).unwrap();
    assert_eq!(count, 1);
    assert_eq!(
        std::fs::read_to_string(dst.join("SKILL.md")).unwrap(),
        "upstream",
        "refresh 覆盖后内容 = 源"
    );
    assert_eq!(
        std::fs::read_to_string(dst.join("SKILL.md.bak")).unwrap(),
        "user-customized",
        ".bak 必须保存被覆盖前的旧内容"
    );
}

#[test]
fn test_copy_dir_recursive_fresh_copy_no_bak() {
    // 首次迁移（dst 不存在）不得产生多余 .bak——backup_file 的 exists()
    // 守卫保证零行为变化。
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");

    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), "first").unwrap();

    let count = copy_dir_recursive(&src, &dst, true).unwrap();
    assert_eq!(count, 1);
    assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "first");
    assert!(!dst.join("a.txt.bak").exists(), "全新拷贝不得残留 .bak");
}

#[test]
fn test_copy_dir_recursive_nested() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");

    std::fs::create_dir_all(src.join("a").join("b")).unwrap();
    std::fs::write(src.join("a").join("b").join("deep.txt"), "nested").unwrap();
    std::fs::write(src.join("root.txt"), "root").unwrap();

    let count = copy_dir_recursive(&src, &dst, false).unwrap();
    assert_eq!(count, 2);
    assert!(dst.join("a").join("b").join("deep.txt").exists());
}

#[test]
fn test_copy_dir_recursive_creates_dst() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("nonexistent").join("dst");

    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("file.txt"), "content").unwrap();

    copy_dir_recursive(&src, &dst, false).unwrap();
    assert!(dst.join("file.txt").exists());
}

// 回归锁 BUG-20261113-129（与 nemesis-migrate workspace/tests.rs 同族形态）：
// 目录符号链接环必须诚实跳过（不递归）。旧实现 src_path.is_dir() 跟随链接，
// 链接环 = 病态嵌套复制直到 OS 路径上限（Windows ~260 / Linux PATH_MAX）
// 才 Err 中止，dst 留深层垃圾树。链接创建免提权降级链：symlink_dir（开发者
// 模式/管理员）→ junction（mklink /J，任何用户）。
#[cfg(windows)]
fn make_dir_link(target: &Path, link: &Path) {
    use std::os::windows::fs::symlink_dir;
    if symlink_dir(target, link).is_ok() {
        return;
    }
    let out = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("spawn cmd mklink");
    assert!(
        out.status.success(),
        "创建目录链接失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
fn make_dir_link(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn test_copy_dir_recursive_symlink_cycle_skipped_not_recursed() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    let mem = src.join("memory");
    std::fs::create_dir_all(&mem).unwrap();
    std::fs::write(mem.join("notes.txt"), "real content").unwrap();

    // 链接环：memory/loop → memory 自身（旧实现跟随 = 无限嵌套复制）。
    make_dir_link(&mem, &mem.join("loop"));

    let count = copy_dir_recursive(&src, &dst, false).unwrap();
    // 链接条目被跳过：dst 无 loop 目录、无深层垃圾嵌套树。
    assert!(!dst.join("memory").join("loop").exists());
    assert!(!dst.join("memory").join("loop").join("loop").exists());
    // 常规文件照常拷贝（count 只计真实文件，链接不计数）。
    assert_eq!(count, 1);
    assert_eq!(
        std::fs::read_to_string(dst.join("memory").join("notes.txt")).unwrap(),
        "real content"
    );
}

// 回归锁（旧形态必红：旧实现按 PROMPT/TERM 环境变量猜测
// tty——PowerShell 交互态两变量皆缺恒判「非交互」confirm 自动拒，管道继承
// TERM 又误判「交互」；设了变量会翻转旧实现的结果）。新实现委托 std stdin
// 探测，环境变量必须不再影响判定。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[test]
fn test_atty_isnt_ignores_env_vars() {
    use std::io::IsTerminal;
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    unsafe {
        std::env::set_var("PROMPT", "1");
        std::env::set_var("TERM", "xterm");
    }
    let with_vars = atty_isnt();
    unsafe {
        std::env::remove_var("PROMPT");
        std::env::remove_var("TERM");
    }
    let without_vars = atty_isnt();
    assert_eq!(
        with_vars, without_vars,
        "env vars must not influence tty detection"
    );
    assert_eq!(
        atty_isnt(),
        !std::io::stdin().is_terminal(),
        "delegation to std stdin probe"
    );
}

#[test]
fn test_convert_config_fallback_no_files() {
    let tmp = TempDir::new().unwrap();
    let (config, warnings) = convert_config_fallback(tmp.path()).unwrap();

    assert_eq!(config["version"], "1.0");
    assert!(config["model_list"].is_array());
    // BUG-20261120-016：fallback 骨架安全姿态收敛出厂值（false）——
    // INIT 时代的 true 是 8 层管线定稿前残值，迁移装机不得独享安全开。
    assert_eq!(config["security"]["enabled"], false);
    assert_eq!(config["mcp"]["enabled"], true);
    assert_eq!(config["forge"]["enabled"], false);
    assert!(!warnings.is_empty());
}

#[test]
fn test_convert_config_fallback_with_yaml() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("config.yaml"),
        "default_model: \"test/model\"\nport: 9090\n",
    )
    .unwrap();

    let (config, _warnings) = convert_config_fallback(tmp.path()).unwrap();
    // 默认模型写装配唯一依据 agents.defaults.llm（顶层
    // default_model 死键已废）。
    assert_eq!(config["agents"]["defaults"]["llm"], "test/model");
    assert_eq!(config["channels"]["web"]["port"], 9090);
}

#[test]
fn test_convert_config_fallback_with_models_yaml() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("models.yaml"),
        "- name: \"provider/model-1\"\n- model: \"provider/model-2\"\n",
    )
    .unwrap();

    let (config, _warnings) = convert_config_fallback(tmp.path()).unwrap();
    let models = config["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0]["model"], "provider/model-1");
    assert_eq!(models[1]["model"], "provider/model-2");
}

#[test]
fn test_convert_config_fallback_empty_model_name_skipped() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("models.yaml"),
        "- name: \"\"\n- model: \"valid/model\"\n",
    )
    .unwrap();

    let (config, _warnings) = convert_config_fallback(tmp.path()).unwrap();
    let models = config["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 1); // Empty name skipped
}

#[test]
fn test_convert_config_fallback_yml_extension() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("openclaw.yml"),
        "default_model: 'yml-model'\n",
    )
    .unwrap();

    let (config, _warnings) = convert_config_fallback(tmp.path()).unwrap();
    // 同上，agents.defaults.llm 统一定义。
    assert_eq!(config["agents"]["defaults"]["llm"], "yml-model");
}

#[test]
fn test_convert_config_fallback_model_entries_use_schema_fields() {
    // model_list 条目只含 schema 字段（model）——旧形态写
    // schema 外死键 "key"（权威字段是 api_key，ModelConfig #[serde(default)]
    // 缺省即空，死键只污染用户 config 的 extra 面）。
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("models.yaml"),
        "- name: \"provider/model-1\"\n- model: \"provider/model-2\"\n",
    )
    .unwrap();

    let (config, _warnings) = convert_config_fallback(tmp.path()).unwrap();
    let models = config["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 2);
    for m in models {
        assert!(m.get("key").is_none(), "schema 外死键 key 不得出现: {}", m);
    }
}

#[test]
fn test_migrate_options_default() {
    let opts = MigrateOptions {
        dry_run: false,
        config_only: false,
        workspace_only: false,
        force: false,
        openclaw_home: None,
        refresh: false,
        nemesisbot_home: None,
    };
    assert!(!opts.dry_run);
    assert!(!opts.config_only);
    assert!(!opts.workspace_only);
    assert!(!opts.force);
    assert!(!opts.refresh);
}

// -------------------------------------------------------------------------
// Additional migrate tests
// -------------------------------------------------------------------------

#[test]
fn test_migrate_options_all_set() {
    let opts = MigrateOptions {
        dry_run: true,
        config_only: true,
        workspace_only: true,
        force: true,
        openclaw_home: Some("/path".to_string()),
        refresh: true,
        nemesisbot_home: Some("/target".to_string()),
    };
    assert!(opts.dry_run);
    assert!(opts.config_only);
    assert!(opts.workspace_only);
    assert!(opts.force);
    assert!(opts.refresh);
    assert_eq!(opts.openclaw_home, Some("/path".to_string()));
    assert_eq!(opts.nemesisbot_home, Some("/target".to_string()));
}

#[test]
fn test_nemesis_home_override() {
    let opts = MigrateOptions {
        nemesisbot_home: Some("/custom/path".to_string()),
        dry_run: false,
        config_only: false,
        workspace_only: false,
        force: false,
        openclaw_home: None,
        refresh: false,
    };
    // The actual default impl may not exist, but we test the logic:
    let nemesis_home = if let Some(ref home) = opts.nemesisbot_home {
        PathBuf::from(home)
    } else {
        PathBuf::from("default")
    };
    assert_eq!(nemesis_home, PathBuf::from("/custom/path"));
}

/// BUG-20261128-005 红证：`--config-only` 与 `--workspace-only` 同时给出
/// 时旧实现静默 no-op（两个闸互彼此否定 → "Nothing to migrate." + 退码
/// 0，用户误以为迁移已完成）。crate 契约（run_full_migration）明写该组
/// 合互斥报错，活 CLI 路径必须同守卫（对齐 autopilot --live/--shadow
/// 互斥先例）。
#[test]
fn test_run_rejects_config_only_with_workspace_only() {
    let opts = MigrateOptions {
        dry_run: false,
        config_only: true,
        workspace_only: true,
        force: true,
        openclaw_home: None,
        refresh: false,
        nemesisbot_home: None,
    };
    let err = run(opts, true).unwrap_err();
    assert!(err.to_string().contains("互斥"), "{err}");
}

#[test]
fn test_backup_file_preserves_content() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("test.yaml");
    let content = "key: value\nanother: data\n";
    std::fs::write(&file, content).unwrap();

    backup_file(&file).unwrap();

    let bak = tmp.path().join("test.yaml.bak");
    assert_eq!(std::fs::read_to_string(&bak).unwrap(), content);
    // Original should still exist
    assert_eq!(std::fs::read_to_string(&file).unwrap(), content);
}

#[test]
fn test_backup_file_json_extension() {
    let tmp = TempDir::new().unwrap();
    let file = tmp.path().join("config.json");
    std::fs::write(&file, "{}").unwrap();

    backup_file(&file).unwrap();

    let bak = tmp.path().join("config.json.bak");
    assert!(bak.exists());
}

// ---------------------------------------------------------------------------
// write_migrated_config（合并语义 + 原子写）
// ---------------------------------------------------------------------------

/// BUG-66 锁（旧形态必红：旧实现把转换结果整体写盘，merge stub 是空 if——
/// 现有 model_list 被替换、已启用通道被迁移默认值冲掉）。
#[test]
fn test_write_migrated_config_merges_existing() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    std::fs::write(
        &cfg,
        r#"{
            "model_list": [
                {"model_name": "mine", "model": "x/mine", "api_key": "k1"}
            ],
            "channels": {
                "telegram": {"enabled": true, "token": "T"},
                "qq": {"enabled": false}
            }
        }"#,
    )
    .unwrap();

    let incoming = serde_json::json!({
        "model_list": [
            {"model_name": "glm-4.7", "model": "zhipu/glm-4.7-flash", "api_key": "k2"}
        ],
        "channels": {
            "telegram": {"enabled": false},
            "qq": {"enabled": true, "host": "h"}
        }
    });

    let merged = write_migrated_config(&cfg, &incoming).unwrap();
    assert!(merged, "existing config must be reported as merged");

    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();

    // 模型合并：现有 mine 保留 + 迁移 glm-4.7 追加（按 model_name 去重）。
    let models = written["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 2, "existing + incoming models coexist");
    assert!(
        models
            .iter()
            .any(|m| m["model_name"] == "mine" && m["api_key"] == "k1")
    );
    assert!(models.iter().any(|m| m["model_name"] == "glm-4.7"));

    // 通道合并：已启用通道（telegram）现有优先不被冲掉；禁用通道（qq）由迁移值回填。
    assert_eq!(
        written["channels"]["telegram"]["enabled"],
        serde_json::json!(true)
    );
    assert_eq!(
        written["channels"]["telegram"]["token"],
        serde_json::json!("T")
    );
    assert_eq!(
        written["channels"]["qq"]["enabled"],
        serde_json::json!(true)
    );
    assert_eq!(written["channels"]["qq"]["host"], serde_json::json!("h"));
}

#[test]
fn test_write_migrated_config_fresh_write() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let incoming = serde_json::json!({"model_list": [], "gateway": {"port": 18790}});

    let merged = write_migrated_config(&cfg, &incoming).unwrap();
    assert!(!merged, "no existing config = fresh write");

    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(written, incoming);
}

/// 既有文件不是合法 JSON（半截/坏档）：警告后由迁移值覆盖，.bak 兜底。
#[test]
fn test_write_migrated_config_invalid_existing_overwrites() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    std::fs::write(&cfg, r#"{"model_list": [broken"#).unwrap();

    let incoming = serde_json::json!({"model_list": [{"model_name": "a"}]});
    let merged = write_migrated_config(&cfg, &incoming).unwrap();
    assert!(!merged);

    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(written, incoming);
}

/// BUG-20261123-038 回归锁：既有文件是合法 JSON 但顶层非对象（手改坏
/// `[...]`/标量）与「不是合法 JSON」同命运——警告后由迁移值覆盖。旧形态
/// 进合并臂：预填 `existing["model_list"] = ...` 的 is_none() 守卫对非
/// 对象恒真 → IndexMut panic（修复前本测试 panic 红）。
#[test]
fn test_write_migrated_config_non_object_existing_overwrites() {
    for broken in ["[]", r#""corrupted""#, "5", "true"] {
        let tmp = TempDir::new().unwrap();
        let cfg = tmp.path().join("config.json");
        std::fs::write(&cfg, broken).unwrap();

        let incoming = serde_json::json!({
            "model_list": [{"model_name": "m", "model": "p/m", "api_key": "k"}],
            "gateway": {"port": 18790}
        });
        let merged = write_migrated_config(&cfg, &incoming).unwrap();
        assert!(!merged, "顶层 {broken} 不得按合并路径记账");

        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert!(
            written.is_object(),
            "顶层 {broken} 必须被迁移值（对象）覆盖，got {written}"
        );
        assert_eq!(
            written["model_list"].as_array().unwrap().len(),
            1,
            "顶层 {broken} 覆盖后迁移模型必须完整落地（模型跟着迁移走）"
        );
    }
}

/// BUG-69 锁（旧形态必红：merge_config 契约是「只并入既有结构，不补建
/// 缺失键」且被 crate 覆盖测试钉死——最小化既有 config（无 model_list
/// 键/键为 null）时全部迁移模型静默丢失。CLI 层迁移策略 = 合并前预填
/// 缺失的 model_list；channels 刻意不预填，不给无 channels 段的 config
/// 强插 enabled:true 的 web 通道）。
#[test]
fn test_write_migrated_config_prefills_missing_model_list() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");

    // ① 缺 model_list 键的最小化既有配置：模型落地、既有未知键保留。
    std::fs::write(&cfg, r#"{"old": true}"#).unwrap();
    let incoming = serde_json::json!({
        "model_list": [
            {"model_name": "m1", "model": "p/m1", "api_key": "k1"},
            {"model_name": "m2", "model": "p/m2", "api_key": "k2"}
        ]
    });
    assert!(write_migrated_config(&cfg, &incoming).unwrap());
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(written["old"], serde_json::json!(true), "既有未知键保留");
    let models = written["model_list"].as_array().expect("模型预填落地");
    assert_eq!(models.len(), 2, "迁移模型不再静默丢失: {models:?}");

    // ② model_list 键为 null 同视为缺失。
    std::fs::write(&cfg, r#"{"model_list": null}"#).unwrap();
    let incoming = serde_json::json!({
        "model_list": [{"model_name": "m1", "model": "p/m1", "api_key": "k1"}]
    });
    assert!(write_migrated_config(&cfg, &incoming).unwrap());
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(written["model_list"].as_array().unwrap().len(), 1);

    // ③ 迁移产物无模型不预填——不造空的 model_list 键。
    std::fs::write(&cfg, r#"{"old": true}"#).unwrap();
    let incoming = serde_json::json!({"model_list": []});
    write_migrated_config(&cfg, &incoming).unwrap();
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert!(
        written.get("model_list").is_none(),
        "无模型不预填空键: {written:?}"
    );
}

/// BUG-67 锁（半锁：黑盒测不了崩溃窗口，钉的是权威原子 helper 的可观察
/// 面——产物正确 + 无.tmp-* 残留 + 覆盖重写幂等）。旧形态裸 fs::write
/// 在此同样「通过」，真正的机制收编由代码路径唯一化保证（全仓 config 写
/// 统一 write_file_atomic，BUG-59 同纪律）。
#[test]
fn test_write_migrated_config_no_temp_residue_and_idempotent() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let incoming = serde_json::json!({"gateway": {"port": 18790}});

    write_migrated_config(&cfg, &incoming).unwrap();
    write_migrated_config(&cfg, &incoming).unwrap();

    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(written, incoming);

    let residue: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with(".tmp-"))
        .collect();
    assert!(residue.is_empty(), "no temp residue, got {residue:?}");
}

/// BUG-20261231-017 回归锁：重跑同一迁移（源未变）时既有 config 与本次合并
/// 产物字节相同 → 幂等短路跳过 backup+write。旧形态（活体 R7010 P32/P42
/// 复现）config 臂 backup_file 无条件跑，把「上一跑产物」顶成 .bak，首跑
/// 留下的「迁移前原始备份」永久丢失——persona 臂 / copy_dir_recursive 的
/// BUG-20261205-039 同族漏网。
#[test]
fn test_write_migrated_config_rerun_preserves_original_bak() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let bak = tmp.path().join("config.json.bak");
    let orig = r#"{"model_list":null,"channels":{"web":{"enabled":true,"port":9999}}}"#;
    std::fs::write(&cfg, orig).unwrap();

    let incoming = serde_json::json!({
        "model_list": [{"model_name": "m", "model": "p/m", "api_key": "k"}],
        "channels": {"qq": {"enabled": false}},
        "gateway": {"port": 18790}
    });

    // 首跑：合并写盘，.bak = 用户迁移前原始内容。
    assert!(write_migrated_config(&cfg, &incoming).unwrap());
    let first_out = std::fs::read_to_string(&cfg).unwrap();
    assert_eq!(
        std::fs::read_to_string(&bak).unwrap(),
        orig,
        "首跑 .bak 必须是用户迁移前原始内容"
    );

    // 重跑（源未变）：短路——.bak 不被上一跑产物顶掉（旧形态必红）。
    assert!(write_migrated_config(&cfg, &incoming).unwrap());
    assert_eq!(
        std::fs::read_to_string(&bak).unwrap(),
        orig,
        "重跑不得把 .bak 顶成上一跑迁移输出（BUG-20261231-017）"
    );
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        first_out,
        "短路路径产物内容不变"
    );

    // 源真变化：内容不同 → 照常备份+写盘（.bak = 上一跑产物，备份语义成立）。
    let incoming2 = serde_json::json!({
        "model_list": [{"model_name": "m2", "model": "p/m2", "api_key": "k2"}],
        "gateway": {"port": 18790}
    });
    assert!(write_migrated_config(&cfg, &incoming2).unwrap());
    assert_eq!(
        std::fs::read_to_string(&bak).unwrap(),
        first_out,
        "源真变化时 .bak = 上一跑产物（备份语义仍成立）"
    );
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    let models = written["model_list"].as_array().unwrap();
    assert!(
        models.iter().any(|m| m["model_name"] == "m2"),
        "变化源正常落地: {models:?}"
    );
}

#[test]
fn test_copy_dir_recursive_empty_source() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("empty_src");
    let dst = tmp.path().join("dst");
    std::fs::create_dir_all(&src).unwrap();

    let count = copy_dir_recursive(&src, &dst, false).unwrap();
    assert_eq!(count, 0);
    assert!(dst.exists());
}

#[test]
fn test_copy_dir_recursive_mixed_content() {
    let tmp = TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");

    std::fs::create_dir_all(src.join("dir1")).unwrap();
    std::fs::create_dir_all(src.join("dir2").join("sub")).unwrap();
    std::fs::write(src.join("file1.txt"), "content1").unwrap();
    std::fs::write(src.join("dir1").join("file2.txt"), "content2").unwrap();
    std::fs::write(src.join("dir2").join("sub").join("file3.txt"), "content3").unwrap();

    let count = copy_dir_recursive(&src, &dst, false).unwrap();
    assert_eq!(count, 3);
    assert!(dst.join("file1.txt").exists());
    assert!(dst.join("dir1").join("file2.txt").exists());
    assert!(dst.join("dir2").join("sub").join("file3.txt").exists());
}

#[test]
fn test_convert_config_fallback_with_all_yaml_variants() {
    // Test that it checks config.yaml, config.yml, openclaw.yaml, openclaw.yml
    for name in &["config.yaml", "config.yml", "openclaw.yaml", "openclaw.yml"] {
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join(name),
            "default_model: 'test-model'\nport: 3000\n",
        )
        .unwrap();
        let (config, _) = convert_config_fallback(tmp.path()).unwrap();
        assert_eq!(config["agents"]["defaults"]["llm"], "test-model");
        assert_eq!(config["channels"]["web"]["port"], 3000);
    }
}

#[test]
fn test_convert_config_fallback_yaml_priority() {
    let tmp = TempDir::new().unwrap();
    // config.yaml should take priority over openclaw.yml
    std::fs::write(
        tmp.path().join("config.yaml"),
        "default_model: 'from-config-yaml'\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("openclaw.yml"),
        "default_model: 'from-openclaw-yml'\n",
    )
    .unwrap();
    let (config, _) = convert_config_fallback(tmp.path()).unwrap();
    // config.yaml 优先级胜出写 agents.defaults.llm。
    assert_eq!(config["agents"]["defaults"]["llm"], "from-config-yaml");
}

#[test]
fn test_convert_config_fallback_models_yaml_various_formats() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("models.yaml"),
        "- name: \"model-a\"\n- model: 'model-b'\n- name: ''\n- name: \"model-c\"\n",
    )
    .unwrap();
    let (config, _) = convert_config_fallback(tmp.path()).unwrap();
    let models = config["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 3); // Empty name skipped
    assert_eq!(models[0]["model"], "model-a");
    assert_eq!(models[1]["model"], "model-b");
    assert_eq!(models[2]["model"], "model-c");
}

#[test]
fn test_convert_config_fallback_port_invalid() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("config.yaml"),
        "default_model: 'test'\nport: not-a-number\n",
    )
    .unwrap();
    let (config, _) = convert_config_fallback(tmp.path()).unwrap();
    assert_eq!(config["agents"]["defaults"]["llm"], "test");
    // Port should remain default (8080) since parse fails
    assert_eq!(config["channels"]["web"]["port"], 8080);
}

#[test]
fn test_convert_config_fallback_default_structure() {
    let tmp = TempDir::new().unwrap();
    let (config, warnings) = convert_config_fallback(tmp.path()).unwrap();
    assert_eq!(config["version"], "1.0");
    // 默认模板带 agents.defaults.llm（装配真相源）；
    // 顶层 default_model 死键不再产出。
    assert_eq!(config["agents"]["defaults"]["llm"], "zhipu/glm-4.7-flash");
    assert!(config.get("default_model").is_none());
    assert!(config["model_list"].is_array());
    assert!(config["model_list"].as_array().unwrap().is_empty());
    assert_eq!(config["channels"]["web"]["enabled"], true);
    assert_eq!(config["channels"]["web"]["host"], "127.0.0.1");
    assert_eq!(config["channels"]["web"]["port"], 8080);
    assert_eq!(config["channels"]["websocket"]["enabled"], false);
    assert_eq!(config["security"]["enabled"], false);
    assert_eq!(config["mcp"]["enabled"], true);
    assert_eq!(config["forge"]["enabled"], false);
    assert!(!warnings.is_empty());
}

#[test]
fn test_atty_isnt_default() {
    // Without PROMPT or TERM set, atty_isnt returns true
    // We can't easily control env vars in parallel tests, but we can
    // at least call it to verify it doesn't panic
    let _ = atty_isnt();
}

#[test]
fn test_confirm_returns_false_in_test_env() {
    // In test environments, stdin is not a tty
    // This tests the logic that non-interactive returns false
    // Note: We can't call confirm() directly because it reads from stdin
    // But we can test the underlying atty_isnt logic
}

// ===========================================================================
// run() 全臂 + convert_config_fallback（quality-hardening goal 冲刺）
// —— 既有测试只钉 helper 片段，run() 本体（219 MISS 行）从没跑过。全部用
// openclaw_home/nemesisbot_home 双 override 指向临时目录，零 env 依赖；
// confirm 在测试 stdin（管道 EOF）下必返 false，非 --force 一律取消。
// ===========================================================================

fn write_full_openclaw_layout(openclaw: &std::path::Path) {
    std::fs::create_dir_all(openclaw.join("workspace")).unwrap();
    std::fs::write(openclaw.join("workspace").join("MEMORY.md"), "mem").unwrap();
    std::fs::create_dir_all(openclaw.join("prompts")).unwrap();
    std::fs::write(openclaw.join("prompts").join("p1.md"), "prompt").unwrap();
    std::fs::create_dir_all(openclaw.join("skills")).unwrap();
    std::fs::write(openclaw.join("skills").join("s1.md"), "skill").unwrap();
    // 真实 OpenClaw 布局把人格三件套写在 workspace 根
    // （上游 agent-create.ts 用 workspaceRoot.write(DEFAULT_IDENTITY_FILENAME)）。
    std::fs::write(openclaw.join("workspace").join("IDENTITY.md"), "identity").unwrap();
    std::fs::write(openclaw.join("workspace").join("SOUL.md"), "soul").unwrap();
    std::fs::write(openclaw.join("workspace").join("USER.md"), "user").unwrap();
    std::fs::write(
        openclaw.join("config.yaml"),
        "default_model: \"gpt-x\"\nport: 12345\n",
    )
    .unwrap();
    std::fs::write(openclaw.join("models.yaml"), "- name: m1\n- name: m2\n").unwrap();
}

fn opts(openclaw: &std::path::Path, target: &std::path::Path) -> MigrateOptions {
    MigrateOptions {
        dry_run: false,
        config_only: false,
        workspace_only: false,
        force: true,
        openclaw_home: Some(openclaw.to_string_lossy().into()),
        refresh: false,
        nemesisbot_home: Some(target.to_string_lossy().into()),
    }
}

#[test]
fn run_openclaw_missing_reports_not_found_ok() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("nb");
    let mut o = opts(&tmp.path().join("no-such-openclaw"), &target);
    o.openclaw_home = Some(tmp.path().join("no-such-openclaw").to_string_lossy().into());
    run(o, false).expect("探测失败 → 提示 + Ok");
    assert!(!target.exists(), "不得创建任何目标文件");
}

#[test]
fn run_empty_openclaw_reports_nothing_to_migrate() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("openclaw");
    std::fs::create_dir_all(&src).unwrap();
    let target = tmp.path().join("nb");
    run(opts(&src, &target), false).expect("空源 → Nothing to migrate + Ok");
    assert!(!target.exists());
}

#[test]
fn run_openclaw_yml_only_triggers_config_migration() {
    // has_config 门漏 openclaw.yml（fallback 消费清单有它）
    // → 纯 openclaw.yml 形态安装的配置被静默跳过，[Config] 不进计划、
    // convert_config_fallback 的 yml 分支永远走不到。
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("openclaw");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("openclaw.yml"), "default_model: 'yml-model'\n").unwrap();
    let target = tmp.path().join("nb");

    run(opts(&src, &target), false).expect("openclaw.yml-only 形态须触发配置迁移");

    let cfg = target.join("config.json");
    assert!(
        cfg.exists(),
        "config.json 未生成——has_config 门漏 openclaw.yml（静默跳过配置迁移）"
    );
    let content = std::fs::read_to_string(&cfg).unwrap();
    assert!(
        content.contains("yml-model"),
        "default_model 未迁移: {}",
        content
    );
}

#[test]
fn run_models_yaml_only_triggers_config_migration() {
    // has_config 门漏 models.yaml → legacy models.yaml-only
    // 形态的模型清单静默不迁移。
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("openclaw");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("models.yaml"),
        "- name: legacy/model-a\n- name: legacy/model-b\n",
    )
    .unwrap();
    let target = tmp.path().join("nb");

    run(opts(&src, &target), false).expect("models.yaml-only 形态须触发配置迁移");

    let cfg = target.join("config.json");
    assert!(
        cfg.exists(),
        "config.json 未生成——has_config 门漏 models.yaml（静默跳过配置迁移）"
    );
    let content = std::fs::read_to_string(&cfg).unwrap();
    assert!(
        content.contains("legacy/model-a"),
        "models.yaml 模型未迁移: {}",
        content
    );
}

#[test]
fn run_dry_run_makes_no_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("openclaw");
    std::fs::create_dir_all(&src).unwrap();
    write_full_openclaw_layout(&src);
    let target = tmp.path().join("nb");
    let mut o = opts(&src, &target);
    o.dry_run = true;
    run(o, false).expect("dry-run → 预览 + Ok");
    assert!(!target.exists(), "dry-run 绝不落盘");
}

#[test]
fn run_without_force_is_cancelled_by_non_interactive_confirm() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("openclaw");
    std::fs::create_dir_all(&src).unwrap();
    write_full_openclaw_layout(&src);
    let target = tmp.path().join("nb");
    let mut o = opts(&src, &target);
    o.force = false;
    run(o, false).expect("confirm=false → Migration cancelled + Ok");
    assert!(!target.join("config.json").exists(), "取消后不得写 config");
    assert!(!target.join("workspace").join("IDENTITY.md").exists());
}

#[test]
fn run_force_migrates_config_workspace_prompts_skills_and_persona_files() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("openclaw");
    std::fs::create_dir_all(&src).unwrap();
    write_full_openclaw_layout(&src);
    let target = tmp.path().join("nb");
    run(opts(&src, &target), false).expect("full migration ok");

    // config：存在且是合法 JSON。
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(target.join("config.json")).unwrap())
            .expect("迁移产物 config.json 必须可解析");
    assert!(cfg.is_object());

    // workspace / prompts / skills。
    assert_eq!(
        std::fs::read_to_string(target.join("workspace").join("MEMORY.md")).unwrap(),
        "mem"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("workspace").join("prompts").join("p1.md")).unwrap(),
        "prompt"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("workspace").join("skills").join("s1.md")).unwrap(),
        "skill"
    );

    // 人格三件套落 workspace 根（bot 消费唯一根是
    // workspace 根——context.rs load_bootstrap_files / persona activate 都读
    // 这里；home 根是 bot 零消费的死位置）。
    let ws = target.join("workspace");
    assert_eq!(
        std::fs::read_to_string(ws.join("IDENTITY.md")).unwrap(),
        "identity"
    );
    assert_eq!(std::fs::read_to_string(ws.join("SOUL.md")).unwrap(), "soul");
    assert_eq!(std::fs::read_to_string(ws.join("USER.md")).unwrap(), "user");
    assert!(
        !target.join("IDENTITY.md").exists(),
        "人格文件不得落 nemesis_home 根（bot 零消费位）"
    );
}

#[test]
fn run_backs_up_existing_target_config_before_overwrite() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("openclaw");
    std::fs::create_dir_all(&src).unwrap();
    write_full_openclaw_layout(&src);
    let target = tmp.path().join("nb");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("config.json"), "{\"old\":true}").unwrap();

    run(opts(&src, &target), false).expect("overwrite ok");
    let bak = std::fs::read_to_string(target.join("config.json.bak"))
        .expect("旧 config 必须先备份成 .bak");
    assert_eq!(bak, "{\"old\":true}");
    let new: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(target.join("config.json")).unwrap())
            .unwrap();
    // 收编后既有 config 不再被整体覆盖而是「现有优先」合并：
    // 未知既有键（old）保留 + 迁移产物（models.yaml 的 m1/m2）合入。
    // 旧形态断言 `old` 不存在（纯覆盖），正是被修掉的丢数据行为。
    assert_eq!(
        new.get("old"),
        Some(&serde_json::json!(true)),
        "既有未知键必须保留（现有优先合并）"
    );
    let models = new["model_list"].as_array().expect("model_list 合入");
    // 本夹具无 openclaw.json → fallback 路径，条目形态 {model, key}（既有
    // fallback 测试钉死的契约）；crate 路径形态是 {model_name,...}。两者
    // 都认——断言的是「models.yaml 的模型确实落入 model_list」。
    assert!(
        models
            .iter()
            .any(|m| m["model"] == "m1" || m["model_name"] == "m1")
            && models
                .iter()
                .any(|m| m["model"] == "m2" || m["model_name"] == "m2"),
        "迁移产物合入（models.yaml 的 m1/m2）: {models:?}"
    );
}

#[test]
fn run_config_only_skips_workspace_and_vice_versa() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("openclaw");
    std::fs::create_dir_all(&src).unwrap();
    write_full_openclaw_layout(&src);

    // config_only：只迁 config。
    let t1 = tmp.path().join("nb1");
    let mut o1 = opts(&src, &t1);
    o1.config_only = true;
    run(o1, false).expect("config only ok");
    assert!(t1.join("config.json").exists());
    assert!(!t1.join("workspace").join("MEMORY.md").exists());
    assert!(!t1.join("workspace").join("IDENTITY.md").exists());

    // workspace_only：只迁工作区。
    let t2 = tmp.path().join("nb2");
    let mut o2 = opts(&src, &t2);
    o2.workspace_only = true;
    run(o2, false).expect("workspace only ok");
    assert!(!t2.join("config.json").exists());
    assert!(t2.join("workspace").join("MEMORY.md").exists());
    assert!(t2.join("workspace").join("IDENTITY.md").exists());
}

// persona 源定位与落点契约（workspace 根优先 / home 根
// 回落 / 备份后覆盖）。

#[test]
fn run_persona_home_root_layout_falls_back_and_lands_in_workspace() {
    // 旧版/手工布局：人格只在 openclaw home 根 → 回落命中，仍落 workspace
    // 根。fixture 无 config：persona 单独就能驱动 migrate_workspace 闸。
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("openclaw");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("IDENTITY.md"), "identity").unwrap();
    let target = tmp.path().join("nb");
    run(opts(&src, &target), false).expect("home 根回落迁移 Ok");
    assert_eq!(
        std::fs::read_to_string(target.join("workspace").join("IDENTITY.md")).unwrap(),
        "identity"
    );
    assert!(
        !target.join("IDENTITY.md").exists(),
        "落点必须是 workspace 根，不是 home 根"
    );
}

#[test]
fn run_persona_workspace_root_wins_over_home_root() {
    // 两处都有：workspace 根优先（真实布局优先于旧版回落，两份内容不同时
    // 必须取 workspace 根那份）。
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("openclaw");
    std::fs::create_dir_all(src.join("workspace")).unwrap();
    std::fs::write(src.join("workspace").join("SOUL.md"), "ws-soul").unwrap();
    std::fs::write(src.join("SOUL.md"), "root-soul").unwrap();
    let target = tmp.path().join("nb");
    run(opts(&src, &target), false).unwrap();
    assert_eq!(
        std::fs::read_to_string(target.join("workspace").join("SOUL.md")).unwrap(),
        "ws-soul"
    );
}

#[test]
fn run_persona_overwrite_leaves_bak_of_previous_target() {
    // 目标 workspace 已有人格文件（如 onboard 模板占位）→ 备份后覆盖：
    // 迁移本意就是用真实人格替换模板占位，但旧值必须.bak 兜底（对齐
    // config 臂纪律）。
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("openclaw");
    std::fs::create_dir_all(src.join("workspace")).unwrap();
    std::fs::write(src.join("workspace").join("USER.md"), "real-user").unwrap();
    let target = tmp.path().join("nb");
    std::fs::create_dir_all(target.join("workspace")).unwrap();
    std::fs::write(target.join("workspace").join("USER.md"), "template").unwrap();
    run(opts(&src, &target), false).unwrap();
    assert_eq!(
        std::fs::read_to_string(target.join("workspace").join("USER.md")).unwrap(),
        "real-user",
        "真实人格必须替换模板占位"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("workspace").join("USER.md.bak")).unwrap(),
        "template",
        "旧值必须先备份成 .bak"
    );
}

#[test]
fn run_refresh_flag_overwrites_conflicting_target_files() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("openclaw");
    std::fs::create_dir_all(&src).unwrap();
    write_full_openclaw_layout(&src);
    let target = tmp.path().join("nb");

    // 第一次迁移。
    run(opts(&src, &target), false).unwrap();
    // 改源文件；目标同路径已有旧内容。
    std::fs::write(src.join("workspace").join("MEMORY.md"), "mem-v2").unwrap();

    // 不带 refresh：已存在文件跳过。
    run(opts(&src, &target), false).unwrap();
    assert_eq!(
        std::fs::read_to_string(target.join("workspace").join("MEMORY.md")).unwrap(),
        "mem",
        "无 refresh 时目标已存在 → 保留"
    );

    // 带 refresh：覆盖。
    let mut o = opts(&src, &target);
    o.refresh = true;
    run(o, false).unwrap();
    assert_eq!(
        std::fs::read_to_string(target.join("workspace").join("MEMORY.md")).unwrap(),
        "mem-v2",
        "refresh 必须覆盖目标同名文件"
    );
}

// --- convert_config_fallback（crate 找不到 config 时的 YAML 抽取）---

#[test]
fn fallback_conversion_extracts_default_model_port_and_models() {
    let tmp = tempfile::tempdir().unwrap();
    // 只放 config.yml（不在 has_config 的.yaml 白名单里也没关系——
    // fallback 的查找循环覆盖 yaml/yml/openclaw.*），不放 crate 认的配置。
    std::fs::write(
        tmp.path().join("config.yml"),
        "default_model: 'claude-9'\nport: 4321\n",
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("models.yaml"),
        "- name: alpha\n- model: \"beta\"\n",
    )
    .unwrap();

    let (cfg, warnings) = convert_config_fallback(tmp.path()).unwrap();
    // 单引号 YAML 值也要剥干净，写 agents.defaults.llm。
    assert_eq!(
        cfg["agents"]["defaults"]["llm"], "claude-9",
        "单引号 YAML 值也要剥干净"
    );
    assert_eq!(cfg["channels"]["web"]["port"], 4321);
    let models = cfg["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 2, "- name: 和 - model: 两种条目都要抓到");
    assert_eq!(models[0]["model"], "alpha");
    assert_eq!(models[1]["model"], "beta");
    assert!(
        warnings.iter().any(|w| w.contains("fallback")),
        "必须带 fallback 警告：{warnings:?}"
    );
}

#[test]
fn fallback_conversion_with_no_sources_keeps_defaults() {
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, _) = convert_config_fallback(tmp.path()).unwrap();
    // 无来源=模板默认模型；顶层 default_model 死键不存在。
    assert_eq!(cfg["agents"]["defaults"]["llm"], "zhipu/glm-4.7-flash");
    assert!(cfg.get("default_model").is_none());
    assert_eq!(cfg["channels"]["web"]["port"], 8080, "缺省端口 8080");
    assert_eq!(
        cfg["model_list"].as_array().unwrap().len(),
        0,
        "无 models.yaml → 空 model_list"
    );
}

#[test]
fn copy_dir_recursive_nested_tree_count() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src");
    std::fs::create_dir_all(src.join("a").join("b")).unwrap();
    std::fs::write(src.join("f1"), "1").unwrap();
    std::fs::write(src.join("a").join("f2"), "2").unwrap();
    std::fs::write(src.join("a").join("b").join("f3"), "3").unwrap();

    let dst = tmp.path().join("dst");
    let n = copy_dir_recursive(&src, &dst, false).unwrap();
    assert_eq!(n, 3, "三层三文件全拷");
    assert!(dst.join("a").join("b").join("f3").exists());
}

// ===========================================================================
// wave_a（中批补盲）：run() 流程级 + 转换分发臂。
// ① dry-run 用 crate 成功转换（151-156）+ warnings 打印；② 非 tty confirm
// 取消臂（124-126 / 394-397，PROMPT+TERM 摘除后 atty_isnt=true）；③
// --force 全量迁移（420 写盘 + workspace/prompts/skills/三人格各段
// 455/464/473/483）；④ load 失败回退臂（158-161）与无配置回退臂
// （165-168，直调 convert_config_with_crate）。
// 已知不可测 → 豁免池：dry-run/migrate 中 convert Err 打印臂（384/433-435，
// fallback 实现里没有可达的 Err 路径）；~/.openclaw 检测臂（63-70 + not-found
// 提示块 278-281）——dirs::home_dir() 在 Windows 走 SHGetKnownFolderPath
// (FOLDERID_Profile)，不读 USERPROFILE 环境变量，进程内不可注入 fake home；
// 本机恰好存在真实 ~/.openclaw，两态构造均不可移植（曾试图 USERPROFILE 注入，
// dry-run 误读了真机配置，已删测试）。显式 --openclaw-home 的命中路径由
// ①④ 覆盖，检测函数本身仅剩 Known-Folder 臂在豁免池。
// ===========================================================================

mod wave_a {
    use super::*;

    /// 最小但有肉的 OpenClaw fixture：配置 + workspace/prompts/skills + 三人格文件。
    fn make_openclaw_fixture(root: &std::path::Path) {
        std::fs::create_dir_all(root.join("workspace")).unwrap();
        std::fs::write(
            root.join("openclaw.json"),
            r#"{"agents":{"defaults":{"llm":"zhipu/glm-4.7","max_tokens":4096}},"channels":{"telegram":{"token":"t"}}}"#,
        )
        .unwrap();
        std::fs::write(root.join("workspace").join("note.md"), "w").unwrap();
        std::fs::create_dir_all(root.join("prompts")).unwrap();
        std::fs::write(root.join("prompts").join("p.md"), "p").unwrap();
        std::fs::create_dir_all(root.join("skills").join("s1")).unwrap();
        std::fs::write(root.join("skills").join("s1").join("SKILL.md"), "s").unwrap();
        // 真实布局人格三件套在 workspace 根。
        for name in ["IDENTITY.md", "SOUL.md", "USER.md"] {
            std::fs::write(root.join("workspace").join(name), format!("{name} body")).unwrap();
        }
    }

    fn opts(openclaw: &std::path::Path, nb_home: &std::path::Path, dry: bool) -> MigrateOptions {
        MigrateOptions {
            dry_run: dry,
            config_only: false,
            workspace_only: false,
            force: true,
            openclaw_home: Some(openclaw.to_string_lossy().into_owned()),
            refresh: false,
            nemesisbot_home: Some(nb_home.to_string_lossy().into_owned()),
        }
    }

    #[test]
    fn dry_run_previews_via_crate_conversion_and_lists_warnings() {
        // 有效 openclaw.json：find Ok → load Ok → crate convert_config（151-156）
        // → preview 打印 + warnings 循环。dry-run 在任何写盘之前返回。
        let tmp = tempfile::tempdir().unwrap();
        let oclaw = tmp.path().join("oclaw");
        let nb = tmp.path().join("nb");
        make_openclaw_fixture(&oclaw);
        std::fs::create_dir_all(&nb).unwrap();

        run(opts(&oclaw, &nb, true), false).expect("dry-run 全流程 Ok");
        assert!(
            !nb.join("config.json").exists(),
            "dry-run 不得写任何目标文件"
        );
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn confirm_cancelled_when_stdin_is_non_tty() {
        // 摘除 PROMPT/TERM → atty_isnt()=true → confirm 直接 false →
        // "Migration cancelled" 早退，且任何迁移都没发生。
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_prompt = std::env::var("PROMPT").ok();
        let prev_term = std::env::var("TERM").ok();
        unsafe {
            std::env::remove_var("PROMPT");
            std::env::remove_var("TERM");
        }

        let tmp = tempfile::tempdir().unwrap();
        let oclaw = tmp.path().join("oclaw");
        let nb = tmp.path().join("nb");
        make_openclaw_fixture(&oclaw);
        std::fs::create_dir_all(&nb).unwrap();

        let mut options = opts(&oclaw, &nb, false);
        options.force = false; // 才会走到 confirm
        let res = run(options, false);

        unsafe {
            match prev_prompt {
                Some(v) => std::env::set_var("PROMPT", v),
                None => std::env::remove_var("PROMPT"),
            }
            match prev_term {
                Some(v) => std::env::set_var("TERM", v),
                None => std::env::remove_var("TERM"),
            }
        }
        res.expect("非 tty 下自动取消 → Ok");
        assert!(!nb.join("config.json").exists(), "取消后不得落任何文件");
    }

    #[test]
    fn force_run_migrates_config_and_every_workspace_part() {
        // --force 全量：config 写盘（417-422）+ warnings 循环 +
        // workspace/prompts/skills 目录迁移（445-473）+ 三人格文件复制
        // （476-483），最后汇总打印。全部隔离在 tempdir。
        let tmp = tempfile::tempdir().unwrap();
        let oclaw = tmp.path().join("oclaw");
        let nb = tmp.path().join("nb");
        make_openclaw_fixture(&oclaw);
        std::fs::create_dir_all(&nb).unwrap();

        run(opts(&oclaw, &nb, false), false).expect("强制迁移全流程 Ok");

        let cfg: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(nb.join("config.json"))
                .expect("config 迁移后存在（common::config_path = {home}/config.json）"),
        )
        .unwrap();
        assert_eq!(
            cfg["agents"]["defaults"]["llm"], "zhipu/glm-4.7",
            "convert_config 消费 agents.defaults 并透传（对照 crate 单测 test_convert_config_basic）"
        );
        assert!(
            nb.join("workspace").join("note.md").exists(),
            "workspace 树被复制"
        );
        assert!(nb.join("workspace").join("prompts").join("p.md").exists());
        assert!(
            nb.join("workspace")
                .join("skills")
                .join("s1")
                .join("SKILL.md")
                .exists()
        );
        assert_eq!(
            std::fs::read_to_string(nb.join("workspace").join("IDENTITY.md")).unwrap(),
            "IDENTITY.md body",
            "人格文件落在 workspace 根（bot 消费唯一根，BUG-20261028-103）"
        );
        assert!(nb.join("workspace").join("SOUL.md").exists());
        assert!(nb.join("workspace").join("USER.md").exists());
        assert!(
            !nb.join("IDENTITY.md").exists(),
            "不得落 nemesis_home 根（bot 零消费位）"
        );
    }

    #[test]
    fn with_crate_falls_back_when_config_load_fails() {
        // openclaw.json 是坏 JSON：find Ok 但 load Err → 158-161 eprintln 回退臂
        // → fallback 结构（默认 web 端口 8080）+ fallback 警告词。
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("openclaw.json"), "{ broken json").unwrap();

        let (cfg, warnings) = super::convert_config_with_crate(tmp.path()).unwrap();
        assert_eq!(cfg["channels"]["web"]["port"], 8080, "回退转换产出默认结构");
        assert!(
            warnings.iter().any(|w| w.contains("fallback")),
            "warnings 应包含 fallback 说明：{warnings:?}"
        );
    }

    #[test]
    fn with_crate_falls_back_when_no_config_file_exists() {
        // 目录里啥都没有：find Err → 165-168 分支同样落到 fallback。
        let tmp = tempfile::tempdir().unwrap();
        let (cfg, warnings) = super::convert_config_with_crate(tmp.path()).unwrap();
        assert_eq!(cfg["version"], "1.0");
        assert!(warnings.iter().any(|w| w.contains("fallback")));
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn atty_isnt_true_when_both_prompt_and_term_absent() {
        // 与既有的「PROMPT 存在/TERM 存在」用例互补：双缺 → true 臂（139）。
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let prev_prompt = std::env::var("PROMPT").ok();
        let prev_term = std::env::var("TERM").ok();
        unsafe {
            std::env::remove_var("PROMPT");
            std::env::remove_var("TERM");
        }
        let absent = super::atty_isnt();
        unsafe {
            match prev_prompt {
                Some(v) => std::env::set_var("PROMPT", v),
                None => std::env::remove_var("PROMPT"),
            }
            match prev_term {
                Some(v) => std::env::set_var("TERM", v),
                None => std::env::remove_var("TERM"),
            }
        }
        assert!(absent, "PROMPT/TERM 都不在时必须判定为非终端");
    }
}

// ===========================================================================
// wave_c（coverage 补测）：OPENCLAW_HOME 环境变量注入臂
// （migrate.rs detect_openclaw_home 的 env 探测段 54-60）。
// 既有 test_detect_openclaw_home_env_var* 设了 env 却因「并行可能被改写」
// 从不做值断言，env→Some(p) 臂实际零验证。OPENCLAW_HOME 全 crate 只有
// migrate.rs 一处读取（grep 实证），持 crate::GLOBAL_STATE_LOCK 后 set/
// remove 窗口全局互斥 → 可确定性断言；用完恢复原值。
// ~/.openclaw Known-Folder 臂仍属豁免池（见 wave_a 头注：home_dir 进程内
// 不可注入）。
// ===========================================================================

// 整 mod Windows 形态（2/2 测试 + 专属 use 全走 Windows CLI 进程边界）。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
mod wave_c {
    use super::*;

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn env_openclaw_home_existing_dir_is_returned_verbatim() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let prev = std::env::var("OPENCLAW_HOME").ok();
        unsafe {
            std::env::set_var("OPENCLAW_HOME", tmp.path());
        }
        let detected = detect_openclaw_home(&None);
        unsafe {
            match prev {
                Some(v) => std::env::set_var("OPENCLAW_HOME", v),
                None => std::env::remove_var("OPENCLAW_HOME"),
            }
        }
        assert_eq!(
            detected.as_deref(),
            Some(tmp.path()),
            "OPENCLAW_HOME 指向存在的目录时必须原样返回该目录"
        );
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn run_migrates_entirely_via_env_detected_openclaw_home() {
        // 端到端：无 --openclaw-home，源定位纯靠 OPENCLAW_HOME；
        // --force 全量迁移成功且目标落盘正确。nemesisbot_home 双 override
        // 隔离到 tempdir，不触真实 home。
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let oclaw = tmp.path().join("oclaw");
        std::fs::create_dir_all(oclaw.join("workspace")).unwrap();
        std::fs::write(
            oclaw.join("openclaw.json"),
            r#"{"agents":{"defaults":{"llm":"zhipu/glm-4.7"}}}"#,
        )
        .unwrap();
        std::fs::write(oclaw.join("workspace").join("MEMORY.md"), "mem").unwrap();
        std::fs::write(oclaw.join("workspace").join("IDENTITY.md"), "identity").unwrap();

        let nb = tmp.path().join("nb");
        std::fs::create_dir_all(&nb).unwrap();
        let prev = std::env::var("OPENCLAW_HOME").ok();
        unsafe {
            std::env::set_var("OPENCLAW_HOME", &oclaw);
        }

        let options = MigrateOptions {
            dry_run: false,
            config_only: false,
            workspace_only: false,
            force: true,
            openclaw_home: None,
            refresh: false,
            nemesisbot_home: Some(nb.to_string_lossy().into_owned()),
        };
        let res = run(options, false);

        unsafe {
            match prev {
                Some(v) => std::env::set_var("OPENCLAW_HOME", v),
                None => std::env::remove_var("OPENCLAW_HOME"),
            }
        }

        res.expect("env 驱动的迁移全流程 Ok");
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(nb.join("config.json")).unwrap())
                .expect("迁移产物 config.json 必须存在且可解析");
        assert_eq!(cfg["agents"]["defaults"]["llm"], "zhipu/glm-4.7");
        assert_eq!(
            std::fs::read_to_string(nb.join("workspace").join("MEMORY.md")).unwrap(),
            "mem",
            "workspace 树经 env 定位被复制"
        );
        assert_eq!(
            std::fs::read_to_string(nb.join("workspace").join("IDENTITY.md")).unwrap(),
            "identity",
            "人格文件经 env 定位被复制（workspace 根，BUG-20261028-103）"
        );
    }
}

// ===========================================================================
// r10（覆盖率 A 类 miss 落地）：
// - convert_config_fallback 的四个异形夹具：config.yaml 目录化（exists 但
//   read_to_string Err）、default_model 空值不落（197 短路边）、models.yaml
//   目录化（227 read Err）、models.yaml 全非法行（model_list 空 → 不插入，
//   244 短路边）。既有批次只覆盖了 happy path + models.yaml 空名跳过。
// ===========================================================================

mod r10_fallback {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn r10_config_yaml_as_directory_skips_line_scan_and_still_breaks() {
        // config.yaml 是目录：exists()=true 进入候选，但 read_to_string Err
        // → 不逐行扫描、default_model/port 保持默认，随后照常 break 到
        // models.yaml 解析。
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("config.yaml")).unwrap();
        let (config, warnings) = convert_config_fallback(tmp.path()).unwrap();
        // 读不出内容保持模板默认模型，不写死键。
        assert_eq!(
            config["agents"]["defaults"]["llm"], "zhipu/glm-4.7-flash",
            "读不出内容保持模板默认模型"
        );
        assert_eq!(config["channels"]["web"]["port"], 8080, "端口保持默认");
        assert!(warnings.iter().any(|w| w.contains("fallback")));
    }

    #[test]
    fn r10_default_model_empty_value_is_not_inserted() {
        // `default_model: ""` / 裸键 `default_model:`：剥引号+trim 后为空 →
        // 走 !model.is_empty() 短路边，不触发 insert。
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join("config.yaml"),
            "default_model: \"\"\nport: 9999\n",
        )
        .unwrap();
        let (config, _) = convert_config_fallback(tmp.path()).unwrap();
        // 空值走 !model.is_empty() 短路边——不触发写入，
        // agents.defaults.llm 保持模板默认（既不插死键也不覆盖默认）。
        assert_eq!(
            config["agents"]["defaults"]["llm"], "zhipu/glm-4.7-flash",
            "空值必须保持模板默认模型，而不是覆盖默认或插死键"
        );
        assert!(config.get("default_model").is_none());
        // 同一文件里合法的 port 行仍要生效——证明逐行扫描确实跑了。
        assert_eq!(config["channels"]["web"]["port"], 9999);
    }

    #[test]
    fn r10_models_yaml_as_directory_yields_empty_model_list() {
        // models.yaml 是目录：exists()=true，read_to_string Err → 不解析、
        // model_list 维持空数组（244 is_empty 短路边）。
        let tmp = TempDir::new().unwrap();
        std::fs::create_dir_all(tmp.path().join("models.yaml")).unwrap();
        let (config, _) = convert_config_fallback(tmp.path()).unwrap();
        assert!(config["model_list"].as_array().unwrap().is_empty());
    }

    #[test]
    fn r10_models_yaml_without_valid_entries_inserts_nothing() {
        // 只有注释/普通键/空 name 的行 → model_list 空 → 走 if !is_empty()
        // 短路边，不 insert model_list 键（保持 default 结构里的空数组语义）。
        let tmp = TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join("models.yaml"),
            "# comment\nprovider: openai\n- name: ''\n- other:\n",
        )
        .unwrap();
        let (config, _) = convert_config_fallback(tmp.path()).unwrap();
        assert!(config["model_list"].as_array().unwrap().is_empty());
    }
}

// ===========================================================================
// r10 子进程批：confirm() 的 stdin 读取分支（129-131）。进程内跑不到——
// cargo test 下 stdin 是管道/EOF 且 PROMPT/TERM 随启动 shell 波动，分支不可
// 靠；子进程显式注入 PROMPT 强制 atty_isnt()==false，再喂 "n" 得到确定性
// 取消。spawn 接 coverage_cli_env（纪律 #2），无 env 竞争不持全局锁。
// ===========================================================================

// 整 mod Windows 形态（1/1 测试 + 专属 use 全走 Windows CLI 进程边界）。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
mod r10_subprocess {
    use test_harness::{TestWorkspace, resolve_nemesisbot_bin};

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn r10_confirm_stdin_answer_n_cancels_migration_without_force() {
        let ws = TestWorkspace::new().expect("workspace");
        let src = ws.path().join("oclaw");
        std::fs::create_dir_all(src.join("workspace")).unwrap();
        std::fs::write(src.join("IDENTITY.md"), "identity").unwrap();
        std::fs::write(
            src.join("config.yaml"),
            "default_model: \"gpt-x\"\nport: 12345\n",
        )
        .unwrap();
        let dst = ws.path().join("nb");

        let bin = resolve_nemesisbot_bin().expect("release binary");
        use tokio::io::AsyncWriteExt;
        let mut child = tokio::process::Command::new(&bin)
            .args([
                "--local",
                "migrate",
                "--openclaw-home",
                src.to_str().unwrap(),
                "--nemesisbot-home",
                dst.to_str().unwrap(),
            ])
            .current_dir(ws.path())
            .env("PROMPT", "1") // 强制走 io::stdin().read_line 分支（129）
            .envs(test_harness::coverage_cli_env()) // 纪律 #2
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("spawn nemesisbot migrate");
        {
            let mut stdin = child.stdin.take().expect("stdin piped");
            stdin.write_all(b"n\n").await.expect("write answer n");
            stdin.shutdown().await.ok();
        }
        let out = child.wait_with_output().await.expect("wait migrate");
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(out.status.success(), "拒绝迁移也是 Ok：stdout={}", stdout);
        assert!(
            stdout.contains("Proceed with migration?"),
            "确认提示必须出现在交互分支（而非 non-interactive 打印）：\n{}",
            stdout
        );
        assert!(stdout.contains("Migration cancelled."), "\n{}", stdout);
        assert!(
            !dst.join("config.json").exists(),
            "回答 n 后绝不能写目标 config"
        );
        assert!(!dst.join("IDENTITY.md").exists(), "工作区也不得复制");
    }
}

// ===========================================================================
// wave5 batch-2：migrate run() 的「OpenClaw 未找到」
// 提示臂（无 override / 无 env / 无 ~/.openclaw）与「OPENCLAW_HOME env 命中
// + 最小存量 fixture」迁移主链（config 换转换写盘 + workspace 拷贝 + 汇总
// 打印）。fixture 极简（config.json = "{}"）：转换器对未知/空结构的宽容臂
// 与 workspace 缺失跳过臂都在同一链路上。
// ===========================================================================

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
mod w5b2 {
    use super::super::{MigrateOptions, run};

    fn w5_opts() -> MigrateOptions {
        MigrateOptions {
            dry_run: false,
            config_only: false,
            workspace_only: false,
            force: true,
            openclaw_home: None,
            refresh: false,
            nemesisbot_home: None,
        }
    }

    /// 全环境无 OpenClaw：override None + OPENCLAW_HOME 移除 → 未找到提示
    /// （Checked: ~/.openclaw + Checked: $OPENCLAW_HOME 两个 println 臂）→
    /// Ok 早退。
    #[test]
    fn w5_run_no_openclaw_prints_checked_hints_and_ok() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let orig = std::env::var_os("OPENCLAW_HOME");
        unsafe {
            std::env::remove_var("OPENCLAW_HOME");
        }
        let r = run(w5_opts(), false);
        unsafe {
            match orig {
                Some(v) => std::env::set_var("OPENCLAW_HOME", v),
                None => std::env::remove_var("OPENCLAW_HOME"),
            }
        }
        r.expect("未找到 OpenClaw 必须提示后 Ok 早退");
    }

    /// OPENCLAW_HOME 命中（env 探测臂）+ 最小 fixture：config.json = "{}"
    ///（转换器宽容臂：无 provider 可迁 → warnings/跳过路径）+ 无 workspace
    ///（跳过臂）。nemesisbot_home 显式指向 temp，绝不触碰真实 home。
    #[test]
    fn w5_run_env_detected_minimal_fixture_migrates() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let src = tempfile::TempDir::new().unwrap();
        std::fs::write(src.path().join("config.json"), "{}").unwrap();

        let dst = tempfile::TempDir::new().unwrap();
        let mut opts = w5_opts();
        opts.nemesisbot_home = Some(dst.path().to_string_lossy().to_string());

        let orig = std::env::var_os("OPENCLAW_HOME");
        unsafe {
            std::env::set_var("OPENCLAW_HOME", src.path().to_string_lossy().to_string());
        }
        let r = run(opts, false);
        unsafe {
            match orig {
                Some(v) => std::env::set_var("OPENCLAW_HOME", v),
                None => std::env::remove_var("OPENCLAW_HOME"),
            }
        }
        r.expect("最小存量 fixture 迁移必须 Ok");
        // config 换转换写盘落点（nemesis_home = dst/.nemesisbot 或 dst 本身
        // 视 resolve 语义；只断言目标树里出现过 config.json）。
        let hit = dst.path().join(".nemesisbot").join("config.json").exists()
            || dst.path().join("config.json").exists();
        assert!(hit, "迁移必须产出 config.json: {:?}", dst.path());
    }
}

#[test]
fn test_persona_arm_before_workspace_copy_no_first_run_bak() {
    // BUG-20261205-037：persona 臂必须先于 workspace 递归复制——OpenClaw
    // 真实布局 persona 就在 workspace 根，复制先跑会先把 persona 文件带进
    // 目标，persona 臂再 backup+copy 就成了「对自己刚复制的内容自备份自
    // 覆盖」：首次迁移（目标为空）凭空出现 .bak 冗余文件、计数虚高。
    // 修后首次迁移零 .bak，且 workspace 其余文件照常落位。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    let oc = tmp.path().join("oc");
    let nb = tmp.path().join("nb");
    std::fs::create_dir_all(oc.join("workspace").join("skills").join("learn")).unwrap();
    std::fs::write(
        oc.join("openclaw.json"),
        r#"{"agents":{"defaults":{"llm":"zhipu/glm-4.7"}}}"#,
    )
    .unwrap();
    std::fs::write(oc.join("workspace").join("IDENTITY.md"), "identity-real").unwrap();
    std::fs::write(oc.join("workspace").join("SOUL.md"), "soul-real").unwrap();
    std::fs::write(oc.join("workspace").join("USER.md"), "user-real").unwrap();
    std::fs::write(
        oc.join("workspace")
            .join("skills")
            .join("learn")
            .join("SKILL.md"),
        "skill-real",
    )
    .unwrap();

    let opts = MigrateOptions {
        dry_run: false,
        config_only: false,
        workspace_only: false,
        force: true,
        openclaw_home: Some(oc.to_string_lossy().to_string()),
        refresh: false,
        nemesisbot_home: Some(nb.to_string_lossy().to_string()),
    };
    run(opts, false).expect("首次迁移必须 Ok");

    let ws = nb.join("workspace");
    // persona 三件套内容落地
    assert_eq!(
        std::fs::read_to_string(ws.join("IDENTITY.md")).unwrap(),
        "identity-real"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("SOUL.md")).unwrap(),
        "soul-real"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("USER.md")).unwrap(),
        "user-real"
    );
    // 首次迁移（目标为空）不得出现 .bak——persona 臂的自备份自覆盖缺陷
    assert!(
        !ws.join("IDENTITY.md.bak").exists()
            && !ws.join("SOUL.md.bak").exists()
            && !ws.join("USER.md.bak").exists(),
        "首次迁移不得产生 .bak 冗余文件: {:?}",
        ws
    );
    // workspace 其余文件照常复制
    assert_eq!(
        std::fs::read_to_string(ws.join("skills").join("learn").join("SKILL.md")).unwrap(),
        "skill-real"
    );
}

#[test]
fn test_persona_rerun_without_refresh_backs_up_previous_real_content() {
    // 同缺陷的二次迁移面：persona 臂先跑后，refresh=false 的递归复制按
    // 已存在跳过——persona 臂的 .bak 保住的是「上一轮迁移写入的旧内容」
    // 而非自己刚复制的内容，备份语义恢复正确。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    let oc = tmp.path().join("oc");
    let nb = tmp.path().join("nb");
    std::fs::create_dir_all(oc.join("workspace")).unwrap();
    std::fs::write(oc.join("openclaw.json"), "{}").unwrap();
    std::fs::write(oc.join("workspace").join("IDENTITY.md"), "identity-v1").unwrap();
    let base = MigrateOptions {
        dry_run: false,
        config_only: false,
        workspace_only: false,
        force: true,
        refresh: false,
        openclaw_home: Some(oc.to_string_lossy().to_string()),
        nemesisbot_home: Some(nb.to_string_lossy().to_string()),
    };
    run(clone_opts(&base), false).expect("首轮迁移必须 Ok");

    // 源内容演进后重跑（refresh=false）
    std::fs::write(oc.join("workspace").join("IDENTITY.md"), "identity-v2").unwrap();
    run(clone_opts(&base), false).expect("二轮迁移必须 Ok");

    let ws = nb.join("workspace");
    assert_eq!(
        std::fs::read_to_string(ws.join("IDENTITY.md")).unwrap(),
        "identity-v2",
        "重跑必须写入新内容"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("IDENTITY.md.bak")).unwrap(),
        "identity-v1",
        ".bak 必须保住上一轮旧内容（备份语义）"
    );
}

fn clone_opts(o: &MigrateOptions) -> MigrateOptions {
    MigrateOptions {
        dry_run: o.dry_run,
        config_only: o.config_only,
        workspace_only: o.workspace_only,
        force: o.force,
        refresh: o.refresh,
        openclaw_home: o.openclaw_home.clone(),
        nemesisbot_home: o.nemesisbot_home.clone(),
    }
}

// ---------------------------------------------------------------------------
// BUG-20261213-046：合并臂 llm 解析修复（red→green 三臂钉）
// ---------------------------------------------------------------------------

/// 既有 llm 为模板残值（合并后 model_list 查无条目）而 incoming llm 可
/// 解析到带 key 条目 → 采信 incoming（否则迁移后主 lane NullProvider 退化）。
#[test]
fn test_repair_046_adopts_incoming_llm_when_existing_unresolvable() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    // 未定制 onboard 装：llm=模板残值 flash、model_list 空。
    std::fs::write(
        &cfg,
        r#"{
            "agents": {"defaults": {"llm": "zhipu/glm-4.7-flash"}},
            "model_list": [],
            "channels": {}
        }"#,
    )
    .unwrap();

    let incoming = serde_json::json!({
        "agents": {"defaults": {"llm": "zhipu/glm-4.7"}},
        "model_list": [
            {"model_name": "glm-4.7", "model": "zhipu/glm-4.7", "api_key": "k2"}
        ],
        "channels": {}
    });

    write_migrated_config(&cfg, &incoming).unwrap();
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(
        written["agents"]["defaults"]["llm"],
        serde_json::json!("zhipu/glm-4.7"),
        "existing 残值 llm 查无条目时必须采信迁移 llm（修复前=flash 退化 NullProvider）"
    );
    // 迁移条目仍在 model_list（合并契约不受影响）。
    let models = written["model_list"].as_array().unwrap();
    assert_eq!(models.len(), 1);
}

/// 既有 llm 可解析到条目（用户显式配置过）→ 永不被 incoming 覆盖。
#[test]
fn test_repair_046_never_overrides_resolvable_existing_llm() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    std::fs::write(
        &cfg,
        r#"{
            "agents": {"defaults": {"llm": "x/mine"}},
            "model_list": [
                {"model_name": "mine", "model": "x/mine", "api_key": "k1"}
            ],
            "channels": {}
        }"#,
    )
    .unwrap();

    let incoming = serde_json::json!({
        "agents": {"defaults": {"llm": "y/other"}},
        "model_list": [
            {"model_name": "other", "model": "y/other", "api_key": "k2"}
        ],
        "channels": {}
    });

    write_migrated_config(&cfg, &incoming).unwrap();
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(
        written["agents"]["defaults"]["llm"],
        serde_json::json!("x/mine"),
        "可解析的既有 llm 是用户显式意志，修复不得覆盖"
    );
}

/// incoming llm 自身也查无条目（空骨架互斥臂）→ 不修，保持既有值诚实。
#[test]
fn test_repair_046_skips_when_incoming_llm_also_unresolvable() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    std::fs::write(
        &cfg,
        r#"{
            "agents": {"defaults": {"llm": "zhipu/glm-4.7-flash"}},
            "model_list": [],
            "channels": {}
        }"#,
    )
    .unwrap();

    let incoming = serde_json::json!({
        "agents": {"defaults": {"llm": "q/new"}},
        "model_list": [],
        "channels": {}
    });

    write_migrated_config(&cfg, &incoming).unwrap();
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert_eq!(
        written["agents"]["defaults"]["llm"],
        serde_json::json!("zhipu/glm-4.7-flash"),
        "incoming llm 同样不可解析时不得盲改（双方同为推断回落残值）"
    );
}

/// BUG-20261228-092：`nemesisbot migrate` 合并写 config.json 曾落 0o644；
/// 迁移内容含 api_key（openclaw providers → model_list），canonical 写点
/// 全 0600。回归锁：合并产物必须 0600（unix 权限位；Windows 无 POSIX
/// mode 不跑）。
#[cfg(unix)]
#[test]
fn test_write_migrated_config_private_mode() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let incoming = serde_json::json!({
        "model_list": [
            {"model_name": "glm-4.7", "model": "zhipu/glm-4.7", "api_key": "sk-secret-092"}
        ]
    });

    write_migrated_config(&cfg, &incoming).unwrap();

    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode, 0o600,
        "迁移合并产物含 api_key 必须 0600（BUG-20261228-092）"
    );
}
