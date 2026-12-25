//! pet_worker 纯函数面测试（dll 候选序定位 / 角色判定）。
//!
//! dlopen/ABI 握手/启动链不在此测——需要真 dll 与 UI 线程，归工序 1 活体
//! 验收（env 起 nemesisbot pet 形态，窗口在屏 + 通道连接）。

use super::resolve_ui_dll;

// ---------- resolve_ui_dll（候选序纯函数） ----------

#[test]
fn test_env_override_wins_when_file_exists() {
    let dir = tempfile::tempdir().unwrap();
    let dll = dir.path().join("custom_pet.dll");
    std::fs::write(&dll, b"dll").unwrap();
    let got = resolve_ui_dll(Some(dll.to_string_lossy().into_owned()), None).unwrap();
    assert_eq!(got, dll);
}

#[test]
fn test_env_override_missing_file_is_loud_error() {
    // 显式覆盖指向不存在的文件 = 配置错误，loud 报错不静默回落候选序
    let err = resolve_ui_dll(Some("Z:\\no-such\\pet.dll".into()), None).unwrap_err();
    assert!(err.to_string().contains("NEMESIS_DESKTOPPET_UI_DLL"));
}

#[test]
fn test_blank_env_override_is_ignored() {
    // 空白覆盖 = 没设：与 None 走完全相同的候选序（结果一致——无论候选序
    // 终点是开发路径命中还是耗尽报错，两形态机器上都成立）
    let with_blank = resolve_ui_dll(
        Some("   ".into()),
        Some(std::path::Path::new("Z:\\no-such")),
    );
    let with_none = resolve_ui_dll(None, Some(std::path::Path::new("Z:\\no-such")));
    // anyhow::Error 无 PartialEq——用 Debug 形态等价断言（Ok(PathBuf)/Err 文本逐字节一致）
    assert_eq!(format!("{with_blank:?}"), format!("{with_none:?}"));
}

#[test]
fn test_exe_side_plugins_dir_hit() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = dir.path().join("plugins");
    std::fs::create_dir(&plugins).unwrap();
    let dll = plugins.join("plugin_desktoppet.dll");
    std::fs::write(&dll, b"dll").unwrap();
    let got = resolve_ui_dll(None, Some(dir.path())).unwrap();
    assert_eq!(got, dll);
}

#[test]
fn test_dev_path_fallback_hit() {
    // 开发路径：仓内嵌套 workspace 产物（本测试机已构建——单 dll 融合后
    // 嵌套 target 常备）。缺席（CI 无产物）= 报候选序耗尽，不假红。
    let got = resolve_ui_dll(None, Some(std::path::Path::new("Z:\\no-such-exe-dir")));
    match got {
        Ok(path) => assert!(path.ends_with("plugin_desktoppet.dll") && path.is_file()),
        Err(e) => assert!(e.to_string().contains("候选序")),
    }
}

#[test]
fn test_dev_path_prefers_debug_over_release() {
    // debug 与 release 产物同在 → debug 优先（与 desktop-pet.exe 时代定位序一致）。
    // 仅当两产物都在场时断言优先序，否则诚实跳过。
    let manifest = env!("CARGO_MANIFEST_DIR");
    let base = std::path::Path::new(manifest)
        .join("..")
        .join("plugins")
        .join("plugin-desktoppet")
        .join("target");
    let dbg = base.join("debug").join("plugin_desktoppet.dll");
    let rel = base.join("release").join("plugin_desktoppet.dll");
    if dbg.is_file() && rel.is_file() {
        let got = resolve_ui_dll(None, Some(std::path::Path::new("Z:\\no-such-exe-dir"))).unwrap();
        assert_eq!(got, dbg);
    }
}

// ---------- is_pet_managed（托管标记；env 全局态——串行） ----------

#[test]
fn test_pet_managed_flag_parsing() {
    // env 全局态无并行安全解法（std::env 不提供 scoped 变量）——单测试串行
    // 读三种形态；不写 env（避免污染同进程其他测试）。
    // 本测试进程没有壳注入的托管标记（cargo test 直启）→ 应判 false。
    assert!(!super::is_pet_managed());
    // 常量与壳侧 wire 契约同名同值（注释锚点对齐的机器断言）
    assert_eq!(super::PET_MANAGED_ENV, "NEMESISBOT_PET_MANAGED");
}

// ---------- ABI 版本（宿主常量 ↔ dll 真相源） ----------

#[test]
fn host_abi_version_matches_dll_truth_source() {
    // 握手是运行期精确匹配：两侧常量手滑漂移要到「唤出桌宠」才被咬住
    // （桌宠起不来）。此断言读 dll 侧源码常量（单一真相源 =
    // plugins/plugin-desktoppet/pet/src/ffi.rs）对齐宿主常量，把漂移提到
    // 测试期可见。
    let ffi = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("plugins")
        .join("plugin-desktoppet")
        .join("pet")
        .join("src")
        .join("ffi.rs");
    let text = std::fs::read_to_string(&ffi)
        .unwrap_or_else(|e| panic!("读 dll ABI 真相源失败 {}: {e}", ffi.display()));
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("pub const PET_ABI_VERSION:"))
        .expect("pet ffi.rs 缺 PET_ABI_VERSION 常量");
    let value = line
        .rsplit('=')
        .next()
        .and_then(|s| s.trim().trim_end_matches(';').trim().parse::<u32>().ok())
        .unwrap_or_else(|| panic!("PET_ABI_VERSION 常量形态变了：{line}"));
    assert_eq!(
        value,
        super::HOST_PET_ABI_VERSION,
        "宿主 HOST_PET_ABI_VERSION 与 dll PET_ABI_VERSION 漂移（握手期桌宠拒启）"
    );
}
