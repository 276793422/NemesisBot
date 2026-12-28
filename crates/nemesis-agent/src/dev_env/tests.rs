//! `dev_env` 探测解析器、启动锚点自检 4 分支策略与 `DevEnvHandle` 热缓存单测。

use super::probe::{decode_console_bytes, is_windows_apps_python_stub, parse_version_key};
// BUG-20261214-022：parse_vswhere_json 唯一消费方（vswhere 夹具测试）随域
// 门控 cfg(windows)——linux 面不 import（否则 unused import clippy 红）。
#[cfg(windows)]
use super::probe::parse_vswhere_json;
use super::{DevEnvHandle, verify_and_repair_with_hooks};
use nemesis_config::dev_env::{
    BuiltinToolOverride, CustomToolEntry, DetectedTool, DevEnvCategory, DevEnvConfig, ScanSnapshot,
    builtin_catalog_for_platform, load_dev_env_config, save_dev_env_config,
};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn windows_apps_python_stub_is_filtered() {
    assert!(is_windows_apps_python_stub(Path::new(
        r"C:\Users\admin\AppData\Local\Microsoft\WindowsApps\python.exe"
    )));
    assert!(is_windows_apps_python_stub(Path::new(
        r"C:\Users\admin\AppData\Local\Microsoft\WindowsApps\python3.exe"
    )));
    assert!(!is_windows_apps_python_stub(Path::new(
        r"C:\Python312\python.exe"
    )));
}

#[test]
fn decode_console_bytes_handles_utf8_and_utf16le() {
    assert_eq!(decode_console_bytes(b"hello world"), "hello world");
    // UTF-16LE with BOM ("Ubuntu")
    let mut bytes = vec![0xFF, 0xFE];
    for ch in "Ubuntu".encode_utf16() {
        bytes.extend_from_slice(&ch.to_le_bytes());
    }
    assert_eq!(decode_console_bytes(&bytes), "Ubuntu");
}

#[test]
fn parse_version_key_orders_semver_numerically() {
    assert!(parse_version_key("10.0.26100.0") > parse_version_key("10.0.19041.0"));
    assert!(parse_version_key("17.14.2") > parse_version_key("17.9.8"));
}

// BUG-20261214-022：夹具用 Windows 反斜杠相对路径（r"VC\Auxiliary\Build"）
// 构造探测目录——linux 上 join 出字面反斜杠名、永不嵌套，parse 探针恒落空
// → linux CI 恒红（coverage + compliance 两腿首捕）。vswhere/vcvars 本就是
// Windows 域（生产解析器只在 windows 语境消费），本测试随域门控。
#[cfg(windows)]
#[test]
fn parse_vswhere_json_extracts_instances_and_sorts() {
    let dir = tempfile::tempdir().unwrap();
    let vs2019 = dir.path().join("vs2019");
    let vs2022 = dir.path().join("vs2022");
    std::fs::create_dir_all(vs2022.join(r"VC\Auxiliary\Build")).unwrap();
    std::fs::write(
        vs2022.join(r"VC\Auxiliary\Build\vcvars64.bat"),
        b"@echo off",
    )
    .unwrap();
    std::fs::create_dir_all(vs2022.join(r"VC\Tools\MSVC\14.44.35207\bin\Hostx64\x64")).unwrap();
    std::fs::write(
        vs2022.join(r"VC\Tools\MSVC\14.44.35207\bin\Hostx64\x64\cl.exe"),
        b"stub",
    )
    .unwrap();
    std::fs::create_dir_all(vs2019.join(r"Common7\Tools")).unwrap();
    std::fs::write(vs2019.join(r"Common7\Tools\VsDevCmd.bat"), b"@echo off").unwrap();

    let raw = serde_json::json!([
        {
            "instanceId": "id-2019",
            "displayName": "Visual Studio 2019",
            "installationPath": vs2019.to_string_lossy(),
            "installationVersion": "16.11.40"
        },
        {
            "instanceId": "id-2022",
            "displayName": "Visual Studio 2022 Enterprise",
            "installationPath": vs2022.to_string_lossy(),
            "installationVersion": "17.14.10"
        }
    ])
    .to_string();

    let parsed = parse_vswhere_json(&raw);
    assert_eq!(parsed.len(), 2);
    // 含 C++ 工具集且版本更新的 VS 2022 排第一
    assert_eq!(parsed[0].instance_id, "id-2022");
    assert!(parsed[0].has_cpp_tools);
    assert!(
        parsed[0]
            .init_script
            .as_deref()
            .unwrap()
            .ends_with("vcvars64.bat")
    );
    assert_eq!(parsed[1].instance_id, "id-2019");
    assert!(!parsed[1].has_cpp_tools);
}

fn baseline_linux_cfg(existing_rust: &str, existing_cmake: &str) -> DevEnvConfig {
    let mut items = BTreeMap::new();
    for spec in builtin_catalog_for_platform("linux") {
        let tool = if spec.id == "rust" {
            DetectedTool {
                found: true,
                path: Some(existing_rust.to_string()),
                anchor_path: Some(existing_rust.to_string()),
                version: Some("rustc 1.85.0".to_string()),
                in_path: true,
                ..Default::default()
            }
        } else if spec.id == "cmake" {
            DetectedTool {
                found: true,
                path: Some(existing_cmake.to_string()),
                anchor_path: Some(existing_cmake.to_string()),
                version: Some("cmake 3.30".to_string()),
                in_path: true,
                ..Default::default()
            }
        } else {
            DetectedTool::missing()
        };
        items.insert(spec.id.to_string(), tool);
    }
    DevEnvConfig {
        last_scan: Some(ScanSnapshot {
            scanned_at: "2026-12-13T00:00:00Z".to_string(),
            platform: "linux".to_string(),
            items,
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn startup_verify_first_run_does_full_scan() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.dev_env.json");
    let full_calls = Arc::new(AtomicUsize::new(0));
    let full_calls_c = Arc::clone(&full_calls);

    let report = verify_and_repair_with_hooks(
        &cfg_path,
        "linux",
        |_| true,
        |_| async { DetectedTool::missing() },
        move || {
            full_calls_c.fetch_add(1, Ordering::SeqCst);
            async {
                let mut m = BTreeMap::new();
                m.insert(
                    "rust".to_string(),
                    DetectedTool {
                        found: true,
                        path: Some("/usr/bin/rustc".to_string()),
                        ..Default::default()
                    },
                );
                m
            }
        },
        |_| None,
    )
    .await
    .unwrap();

    assert!(report.initial_full_scan);
    assert!(report.saved);
    assert_eq!(full_calls.load(Ordering::SeqCst), 1);
    assert!(cfg_path.exists());
}

#[tokio::test]
async fn startup_verify_all_valid_anchors_does_zero_probes_and_no_write() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.dev_env.json");
    let cfg = baseline_linux_cfg("/usr/bin/rustc", "/usr/bin/cmake");
    save_dev_env_config(&cfg_path, &cfg).unwrap();

    let probe_calls = Arc::new(AtomicUsize::new(0));
    let probe_calls_c = Arc::clone(&probe_calls);
    let valid: HashSet<String> = ["/usr/bin/rustc", "/usr/bin/cmake"]
        .into_iter()
        .map(String::from)
        .collect();

    let report = verify_and_repair_with_hooks(
        &cfg_path,
        "linux",
        move |p| valid.contains(p),
        move |_| {
            probe_calls_c.fetch_add(1, Ordering::SeqCst);
            async { DetectedTool::missing() }
        },
        || async { BTreeMap::new() },
        |_| None,
    )
    .await
    .unwrap();

    assert!(!report.initial_full_scan);
    assert!(!report.saved);
    assert!(report.reprobed_builtins.is_empty());
    assert_eq!(probe_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn startup_verify_repairs_broken_builtin_override_and_custom_independently() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.dev_env.json");
    let mut cfg = baseline_linux_cfg("/old/rustc", "/usr/bin/cmake");

    // 1. 内置覆盖（go）：用户填的路径被删 → 重探命中 /new/go → 清除失效 override.path + 留痕
    cfg.overrides.insert(
        "go".to_string(),
        BuiltinToolOverride {
            path: Some("/deleted/go".to_string()),
            note: Some("保留用户备注".to_string()),
            ..Default::default()
        },
    );
    // 2. 内置覆盖（ninja）：用户填的路径被删 → 重探仍找不到 → 保留原记录不删（进 still_invalid_overrides）
    cfg.overrides.insert(
        "ninja".to_string(),
        BuiltinToolOverride {
            path: Some("/deleted/ninja".to_string()),
            ..Default::default()
        },
    );
    // 3. 自定义工具 A：被删但 which 命中新路径 → 自动更新 + 留痕
    cfg.custom.push(CustomToolEntry {
        id: "my-tool-a".to_string(),
        name: "My Tool A".to_string(),
        category: DevEnvCategory::Other,
        path: "/deleted/bin/toola".to_string(),
        init_script: None,
        version: None,
        note: None,
        enabled: true,
        auto_fixed_note: None,
    });
    // 4. 自定义工具 B：被删且 which 找不到 → 保留原记录不删（进 still_invalid_custom）
    cfg.custom.push(CustomToolEntry {
        id: "my-tool-b".to_string(),
        name: "My Tool B".to_string(),
        category: DevEnvCategory::Other,
        path: "/deleted/bin/toolb".to_string(),
        init_script: None,
        version: None,
        note: None,
        enabled: true,
        auto_fixed_note: None,
    });
    save_dev_env_config(&cfg_path, &cfg).unwrap();

    // /old/rustc 也失效了，/usr/bin/cmake 仍有效（不应被重探）
    let valid: HashSet<String> = [
        "/usr/bin/cmake",
        "/new/rustc",
        "/new/go",
        "/rescued/bin/toola",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    let report = verify_and_repair_with_hooks(
        &cfg_path,
        "linux",
        move |p| valid.contains(p),
        |id| async move {
            match id.as_str() {
                "rust" => DetectedTool {
                    found: true,
                    path: Some("/new/rustc".to_string()),
                    anchor_path: Some("/new/rustc".to_string()),
                    version: Some("rustc 1.86.0".to_string()),
                    in_path: true,
                    ..Default::default()
                },
                "go" => DetectedTool {
                    found: true,
                    path: Some("/new/go".to_string()),
                    anchor_path: Some("/new/go".to_string()),
                    version: Some("go1.24".to_string()),
                    in_path: true,
                    ..Default::default()
                },
                _ => DetectedTool::missing(),
            }
        },
        || async { BTreeMap::new() },
        |old| {
            if old.ends_with("toola") {
                Some("/rescued/bin/toola".to_string())
            } else {
                None
            }
        },
    )
    .await
    .unwrap();

    assert!(report.saved);
    // cmake 锚点有效，未触发重探；rust / go / ninja 失效触发定向重探
    assert!(!report.reprobed_builtins.contains(&"cmake".to_string()));
    assert!(report.reprobed_builtins.contains(&"rust".to_string()));
    assert!(report.reprobed_builtins.contains(&"go".to_string()));
    assert!(report.reprobed_builtins.contains(&"ninja".to_string()));
    assert_eq!(report.auto_fixed_overrides, vec!["go".to_string()]);
    assert_eq!(report.still_invalid_overrides, vec!["ninja".to_string()]);
    assert_eq!(report.auto_fixed_custom, vec!["my-tool-a".to_string()]);
    assert_eq!(report.still_invalid_custom, vec!["my-tool-b".to_string()]);

    let after = load_dev_env_config(&cfg_path);
    // go 覆盖路径被清空改由自动探测接管，但用户备注完好保留且有留痕
    let go_ov = after.overrides.get("go").unwrap();
    assert!(go_ov.path.is_none());
    assert_eq!(go_ov.note.as_deref(), Some("保留用户备注"));
    assert!(go_ov.auto_fixed_note.is_some());

    // ninja 覆盖未被静默删除
    assert_eq!(
        after.overrides.get("ninja").unwrap().path.as_deref(),
        Some("/deleted/ninja")
    );

    // custom A 被自动修正，custom B 原样保留
    let custom_a = after.custom.iter().find(|c| c.id == "my-tool-a").unwrap();
    assert_eq!(custom_a.path, "/rescued/bin/toola");
    assert!(custom_a.auto_fixed_note.is_some());
    let custom_b = after.custom.iter().find(|c| c.id == "my-tool-b").unwrap();
    assert_eq!(custom_b.path, "/deleted/bin/toolb");
}

/// 内容比对热生效：改写后下一轮 load 立即感知（不赌 mtime——sleep 赌粒度
/// 形态撤除，BUG-20261104-359 族纪律；同刻改写见 same_tick 回归钉）。
#[test]
fn dev_env_handle_hot_reloads_on_content_change() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.dev_env.json");
    let fake_bin = dir.path().join("mytool.exe");
    std::fs::write(&fake_bin, b"bin").unwrap();

    let handle = Arc::new(DevEnvHandle::new(cfg_path.clone()));
    assert!(handle.render_section().is_none());

    let mut cfg = DevEnvConfig::default();
    cfg.custom.push(CustomToolEntry {
        id: "my-tool".to_string(),
        name: "My Tool".to_string(),
        category: DevEnvCategory::Compilers,
        path: fake_bin.to_string_lossy().into_owned(),
        init_script: None,
        version: Some("1.0".to_string()),
        note: Some("热生效验证".to_string()),
        enabled: true,
        auto_fixed_note: None,
    });
    save_dev_env_config(&cfg_path, &cfg).unwrap();

    let section = handle.render_section().expect("should hot reload");
    assert!(section.contains("My Tool"));
    assert!(section.contains("热生效验证"));
}

/// BUG-20261229-003 回归钉（BUG-20261104-359 族）：同刻改写（mtime 钉回
/// 旧值）也必须重读——内容比对不赌钟。旧 mtime 等值缓存在此永久返回旧配置。
#[test]
fn dev_env_handle_same_tick_rewrite_reloads() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.dev_env.json");
    let fake_bin = dir.path().join("mytool.exe");
    std::fs::write(&fake_bin, b"bin").unwrap();

    let handle = DevEnvHandle::new(cfg_path.clone());
    let mut cfg = DevEnvConfig::default();
    cfg.custom.push(CustomToolEntry {
        id: "my-tool".to_string(),
        name: "My Tool".to_string(),
        category: DevEnvCategory::Compilers,
        path: fake_bin.to_string_lossy().into_owned(),
        init_script: None,
        version: None,
        note: None,
        enabled: true,
        auto_fixed_note: None,
    });
    save_dev_env_config(&cfg_path, &cfg).unwrap();
    assert!(handle.load().custom.len() == 1);
    let old_mtime = std::fs::metadata(&cfg_path).unwrap().modified().unwrap();

    // 同刻改写：清空 custom，mtime 钉回旧值 → load 必须读到新配置。
    cfg.custom.clear();
    save_dev_env_config(&cfg_path, &cfg).unwrap();
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(&cfg_path)
        .unwrap();
    f.set_times(std::fs::FileTimes::new().set_modified(old_mtime))
        .unwrap();
    assert_eq!(
        std::fs::metadata(&cfg_path).unwrap().modified().unwrap(),
        old_mtime,
        "前置：mtime 已钉回旧值"
    );
    assert!(
        handle.load().custom.is_empty(),
        "同刻改写也必须重读（内容比对不赌钟）"
    );
}
