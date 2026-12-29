//! `config.dev_env.json` 模型、原子读写、有效视图合并与 Agent 段落渲染单测。

use super::*;
use std::collections::HashSet;

fn fake_exists(valid: &[&str]) -> impl Fn(&str) -> bool {
    let set: HashSet<String> = valid.iter().map(|s| s.to_string()).collect();
    move |p: &str| set.contains(p)
}

#[test]
fn builtin_catalog_filters_by_platform() {
    let win = builtin_catalog_for_platform("windows");
    let lin = builtin_catalog_for_platform("linux");
    let mac = builtin_catalog_for_platform("macos");

    assert!(win.iter().any(|s| s.id == "msvc"));
    assert!(win.iter().any(|s| s.id == "windbg"));
    assert!(!win.iter().any(|s| s.id == "xcode_clt"));
    assert!(!win.iter().any(|s| s.id == "gcc"));

    assert!(!lin.iter().any(|s| s.id == "msvc"));
    assert!(!lin.iter().any(|s| s.id == "windbg"));
    assert!(lin.iter().any(|s| s.id == "gcc"));
    assert!(lin.iter().any(|s| s.id == "rust"));

    assert!(mac.iter().any(|s| s.id == "xcode_clt"));
    assert!(mac.iter().any(|s| s.id == "gcc"));
    assert!(!mac.iter().any(|s| s.id == "msvc"));
}

#[test]
fn load_missing_and_corrupt_returns_default_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("config.dev_env.json");
    let cfg = load_dev_env_config(&missing);
    assert_eq!(cfg, DevEnvConfig::default());
    assert!(cfg.inject_enabled);

    std::fs::write(&missing, "{ not valid json").unwrap();
    let cfg2 = load_dev_env_config(&missing);
    assert_eq!(cfg2, DevEnvConfig::default());
}

#[test]
fn save_and_load_roundtrip_and_validation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config").join("config.dev_env.json");

    let mut cfg = DevEnvConfig::default();
    cfg.overrides.insert(
        "mingw".to_string(),
        BuiltinToolOverride {
            path: Some(r"D:\msys64\ucrt64\bin\gcc.exe".to_string()),
            note: Some("Windows MinGW 首选".to_string()),
            ..Default::default()
        },
    );
    cfg.custom.push(CustomToolEntry {
        id: "keil-mdk".to_string(),
        name: "Keil MDK".to_string(),
        category: DevEnvCategory::Compilers,
        path: r"C:\Keil_v5\UV4\UV4.exe".to_string(),
        init_script: None,
        version: Some("5.39".to_string()),
        note: Some("STM32 固件".to_string()),
        enabled: true,
        auto_fixed_note: None,
    });

    save_dev_env_config(&path, &cfg).expect("save valid");
    let loaded = load_dev_env_config(&path);
    assert_eq!(loaded, cfg);

    // 冲突 ID（内置 id）拒绝
    let mut bad = cfg.clone();
    bad.custom.push(CustomToolEntry {
        id: "rust".to_string(),
        name: "dup".to_string(),
        category: DevEnvCategory::Other,
        path: "/tmp/x".to_string(),
        init_script: None,
        version: None,
        note: None,
        enabled: true,
        auto_fixed_note: None,
    });
    assert!(save_dev_env_config(&path, &bad).is_err());

    // 重复自定义 ID 拒绝
    let mut bad2 = cfg.clone();
    bad2.custom.push(cfg.custom[0].clone());
    assert!(save_dev_env_config(&path, &bad2).is_err());
}

#[test]
fn merge_priority_override_invalid_and_multi_instance_selection() {
    let mut cfg = DevEnvConfig::default();
    let mut scan_items = BTreeMap::new();
    scan_items.insert(
        "msvc".to_string(),
        DetectedTool {
            found: true,
            path: Some(r"C:\VS\2022".to_string()),
            version: Some("17.14".to_string()),
            instances: vec![
                DetectedInstance {
                    instance_id: "vs2022".to_string(),
                    label: "Visual Studio 2022 Enterprise".to_string(),
                    version: Some("17.14".to_string()),
                    install_path: r"C:\VS\2022".to_string(),
                    init_script: Some(r"C:\VS\2022\vcvars64.bat".to_string()),
                    anchor_path: Some(r"C:\VS\2022\vcvars64.bat".to_string()),
                    has_cpp_tools: true,
                    workloads: vec!["VC.Tools".to_string()],
                },
                DetectedInstance {
                    instance_id: "vs2019".to_string(),
                    label: "Visual Studio 2019 Pro".to_string(),
                    version: Some("16.11".to_string()),
                    install_path: r"C:\VS\2019".to_string(),
                    init_script: Some(r"C:\VS\2019\vcvars64.bat".to_string()),
                    anchor_path: Some(r"C:\VS\2019\vcvars64.bat".to_string()),
                    has_cpp_tools: true,
                    workloads: vec![],
                },
            ],
            ..Default::default()
        },
    );
    scan_items.insert(
        "rust".to_string(),
        DetectedTool {
            found: true,
            path: Some(r"C:\cargo\rustc.exe".to_string()),
            version: Some("1.85.0".to_string()),
            in_path: true,
            ..Default::default()
        },
    );
    cfg.last_scan = Some(ScanSnapshot {
        scanned_at: "2026-12-13T10:00:00Z".to_string(),
        platform: "windows".to_string(),
        items: scan_items,
    });

    // 用户指定首选 VS 2019 + 手填一个不存在的 mingw 路径（应标失效且不进 Agent 注入）
    cfg.overrides.insert(
        "msvc".to_string(),
        BuiltinToolOverride {
            preferred_instance: Some("vs2019".to_string()),
            note: Some("老项目用 2019".to_string()),
            ..Default::default()
        },
    );
    cfg.overrides.insert(
        "mingw".to_string(),
        BuiltinToolOverride {
            path: Some(r"Z:\deleted\gcc.exe".to_string()),
            ..Default::default()
        },
    );
    cfg.custom.push(CustomToolEntry {
        id: "keil".to_string(),
        name: "Keil MDK".to_string(),
        category: DevEnvCategory::Compilers,
        path: r"C:\Keil\UV4.exe".to_string(),
        init_script: None,
        version: Some("5.39".to_string()),
        note: None,
        enabled: true,
        auto_fixed_note: None,
    });

    let exists = fake_exists(&[
        r"C:\VS\2019\vcvars64.bat",
        r"C:\cargo\rustc.exe",
        r"C:\Keil\UV4.exe",
    ]);
    let view = resolve_effective_view_with_exists(&cfg, "windows", &exists);

    let msvc = view.items.iter().find(|i| i.id == "msvc").unwrap();
    assert_eq!(msvc.selected_instance.as_deref(), Some("vs2019"));
    assert_eq!(msvc.path.as_deref(), Some(r"C:\VS\2019"));
    assert_eq!(
        msvc.init_script.as_deref(),
        Some(r"C:\VS\2019\vcvars64.bat")
    );
    assert!(msvc.is_agent_ready());

    let mingw = view.items.iter().find(|i| i.id == "mingw").unwrap();
    assert_eq!(mingw.source, EffectiveSource::User);
    assert!(!mingw.path_valid);
    assert!(!mingw.is_agent_ready());
    assert_eq!(view.invalid_count, 1);

    let rendered = view.rendered_preview.as_deref().expect("rendered");
    assert!(rendered.contains("Visual Studio / MSVC"));
    assert!(rendered.contains(r#"call "C:\VS\2019\vcvars64.bat""#));
    assert!(rendered.contains("老项目用 2019"));
    assert!(rendered.contains("[自定义] Keil MDK"));
    assert!(
        !rendered.contains(r"Z:\deleted\gcc.exe"),
        "失效路径绝不得进入 Agent 注入"
    );

    // 两次渲染逐字节一致（prompt cache 稳定性）
    let rendered2 = render_dev_env_section_with_exists(&cfg, "windows", &exists);
    assert_eq!(view.rendered_preview, rendered2);

    // 总开关关 → None
    let mut disabled = cfg.clone();
    disabled.inject_enabled = false;
    assert!(render_dev_env_section_with_exists(&disabled, "windows", &exists).is_none());
}

#[test]
fn render_respects_max_chars_cap_and_prioritizes_custom() {
    let mut cfg = DevEnvConfig::default();
    let mut valid_paths: Vec<String> = Vec::new();
    for i in 0..80 {
        let p = format!("/opt/tools/very_long_tool_directory_name_{i:02}/bin/tool_{i:02}");
        valid_paths.push(p.clone());
        cfg.custom.push(CustomToolEntry {
            id: format!("tool_{i:02}"),
            name: format!("Custom Toolchain Number {i:02}"),
            category: DevEnvCategory::Other,
            path: p,
            init_script: None,
            version: Some("1.0.0".to_string()),
            note: Some("备注内容用于测试超长截断边界行为".to_string()),
            enabled: true,
            auto_fixed_note: None,
        });
    }
    let set: HashSet<String> = valid_paths.into_iter().collect();
    let rendered = render_dev_env_section_with_exists(&cfg, "linux", |p| set.contains(p))
        .expect("should render truncated section");
    assert!(
        rendered.chars().count() <= DEV_ENV_RENDER_MAX_CHARS,
        "char len {} exceeded cap {}",
        rendered.chars().count(),
        DEV_ENV_RENDER_MAX_CHARS
    );
    assert!(rendered.contains("已省略"));
}

/// BUG-20261213-043：文件锁毒化必须自愈——持锁 panic（1 个真实失败）不得
/// 放大成 dev_env 全功能「poisoned」拒服务（main.rs GLOBAL_STATE_LOCK
/// poison-aware 同约定）。锁只做串行化不承载不变量；save 本身原子
/// （临时文件 rename），毒化标记对后续获取方无语义。
#[test]
fn file_lock_recovers_after_holder_panics() {
    // 同线程 catch_unwind 内持锁 panic → 锁毒化。
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = dev_env_file_lock().lock();
        panic!("simulate holder panic while holding dev_env file lock");
    }));
    // 毒化后：保存必须照常成功（拒锁 = 全功能拒服务）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.dev_env.json");
    save_dev_env_config(&path, &DevEnvConfig::default()).expect("poisoned lock must recover");
    // 写穿毒化窗口后可正常读回（文件真实落盘且非空）。
    let raw = std::fs::read_to_string(&path).expect("config written");
    assert!(raw.contains("\"version\""), "round-trip json: {raw}");
}

// BUG-20261229-005：存在性探针三态 sticky 回归锁——Ok/NotFound 落定真值，
// 其他 Err（瞬时 IO 噪声）回落上一已知结果，`# Local Dev Environment` 稳定
// 块字节不随瞬时失败翻动。

#[test]
fn sticky_path_exists_ok_and_notfound_lay_down_truth() {
    let mut cache = std::collections::HashMap::new();
    assert!(sticky_path_exists_with("P-OK", Ok(true), &mut cache));
    assert!(cache["P-OK"]);
    assert!(!sticky_path_exists_with(
        "P-MISSING",
        Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
        &mut cache
    ));
    assert!(!cache["P-MISSING"]);
}

#[test]
fn sticky_path_exists_transient_falls_back_to_last_known() {
    let mut cache = std::collections::HashMap::new();
    cache.insert("P-WAS-TRUE".to_string(), true);
    assert!(
        sticky_path_exists_with(
            "P-WAS-TRUE",
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            &mut cache
        ),
        "瞬时失败必须回落 true（变异红灯锚点）"
    );
    cache.insert("P-WAS-FALSE".to_string(), false);
    assert!(
        !sticky_path_exists_with(
            "P-WAS-FALSE",
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            &mut cache
        ),
        "回落 false 同理：瞬时失败不得假放行"
    );
}

#[test]
fn sticky_path_exists_transient_without_history_is_false() {
    let mut cache = std::collections::HashMap::new();
    assert!(
        !sticky_path_exists_with(
            "P-NEW",
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            &mut cache
        ),
        "无历史瞬时失败 = false（保持旧行为，不假放行）"
    );
}

#[test]
fn save_failure_keeps_target_and_leaves_no_tmp_residue() {
    // BUG-20261229-009 回归钉：失败臂不得动目标本体（旧自制实现
    // remove_file(path)+二试兜底双败=配置消失）、临时文件零残留。
    let dir = tempfile::tempdir().unwrap();
    // 目标路径本身是目录 → helper 的 rename(tmp→target) 必败（两平台：
    // Windows Access Denied / Unix EISDIR/ENOTDIR）。
    let target = dir.path().join("config.dev_env.json");
    std::fs::create_dir_all(&target).unwrap();

    let err = save_dev_env_config(&target, &DevEnvConfig::default())
        .expect_err("save onto a directory path must fail");
    assert!(
        err.contains("原子写入配置失败"),
        "失败必须诚实带路径上下文: {err}"
    );

    // 目标本体原样保留（目录仍在，未被顶替/删除）。
    assert!(target.is_dir(), "失败后目标本体必须原样保留");

    // 无 .tmp-* 残留（helper 失败清理臂）。
    let residue: Vec<std::path::PathBuf> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .map(|e| e.path())
        .collect();
    assert!(residue.is_empty(), "失败后不得残留临时文件: {residue:?}");
}
