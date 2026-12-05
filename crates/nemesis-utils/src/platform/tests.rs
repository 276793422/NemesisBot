use super::*;

#[test]
fn test_plugin_library_filename() {
    let name = plugin_library_filename("plugin_ui");
    if cfg!(target_os = "windows") {
        assert_eq!(name, "plugin_ui.dll");
    } else if cfg!(target_os = "macos") {
        assert_eq!(name, "libplugin_ui.dylib");
    } else {
        assert_eq!(name, "libplugin_ui.so");
    }
}

#[test]
fn test_plugin_library_label() {
    let label = plugin_library_label();
    if cfg!(target_os = "windows") {
        assert_eq!(label, "DLL");
    } else if cfg!(target_os = "macos") {
        assert_eq!(label, "dylib");
    } else {
        assert_eq!(label, "shared library");
    }
}

#[test]
fn test_find_plugin_library_returns_none_for_nonexistent() {
    assert!(find_plugin_library("nonexistent_plugin_xyz").is_none());
}

#[test]
fn test_find_plugin_library_in_returns_none_for_nonexistent() {
    let dir = std::env::current_dir().unwrap();
    assert!(find_plugin_library_in(&dir, "nonexistent_plugin_xyz").is_none());
}

#[test]
fn test_find_plugin_library_in_finds_primary_variant() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = dir.path().join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    let lib = plugins.join(plugin_library_filename("plugin_ui"));
    std::fs::write(&lib, b"").unwrap();

    let found = find_plugin_library_in(dir.path(), "plugin_ui").unwrap();
    assert_eq!(found, lib);
}

#[test]
fn test_find_plugin_library_in_falls_back_to_hyphenated_variant() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = dir.path().join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();
    // 主名（下划线变体）不存在，只有连字符变体
    let lib = plugins.join(plugin_library_filename("plugin-ui"));
    std::fs::write(&lib, b"").unwrap();

    let found = find_plugin_library_in(dir.path(), "plugin_ui").unwrap();
    assert_eq!(found, lib);
}

/// `plugin_library_stem` 是 `plugin_library_filename` 的逆映射：本平台产物
/// 文件名还原出原基名（往返）。基名含大小写/连字符/下划线/`lib` 起首都
/// 逐字节还原（Unix 上 `lib` 起首的基名产物为 `liblib…`，只剥一层）。
#[test]
fn test_plugin_library_stem_roundtrip_on_current_platform() {
    for base in ["plugin_ui", "plugin_mail", "plugin_ok-name_1", "Plugin_X"] {
        let file = plugin_library_filename(base);
        assert_eq!(plugin_library_stem(&file), base, "file={file}");
    }
    if cfg!(unix) {
        assert_eq!(
            plugin_library_stem(&plugin_library_filename("libfoo")),
            "libfoo"
        );
    }
}

/// Unix 分支：剥 `lib` 前缀（`.so` / `.dylib` 同规则）；无前缀的原样返回
/// （手改名的 `plugin_x.so` 仍是身份 `plugin_x`）。
#[test]
fn test_plugin_library_stem_on_unix_strips_lib_prefix() {
    assert_eq!(plugin_library_stem_on("libplugin_x.so", true), "plugin_x");
    assert_eq!(
        plugin_library_stem_on("libplugin_x.dylib", true),
        "plugin_x"
    );
    assert_eq!(
        plugin_library_stem_on("libplugin_ok-name_1.so", true),
        "plugin_ok-name_1"
    );
    assert_eq!(plugin_library_stem_on("plugin_x.so", true), "plugin_x");
    // 只剥一层：基名本身 `lib` 起首（产物 liblibfoo.so）。
    assert_eq!(plugin_library_stem_on("liblibfoo.so", true), "libfoo");
    // 纯 `lib` 词干剥成空串（调用方按非法身份处理）。
    assert_eq!(plugin_library_stem_on("lib.so", true), "");
}

/// Windows 分支：无前缀约定（与 `plugin_library_filename` 不加前缀对称），
/// 词干原样返回——`libplugin_x.dll` 在 Windows 上的身份就是 `libplugin_x`，
/// 不被当成 `plugin_x`（否则同一文件跨平台身份漂移）。
#[test]
fn test_plugin_library_stem_on_windows_keeps_stem_verbatim() {
    assert_eq!(plugin_library_stem_on("plugin_x.dll", false), "plugin_x");
    assert_eq!(
        plugin_library_stem_on("libplugin_x.dll", false),
        "libplugin_x"
    );
    assert_eq!(plugin_library_stem_on("plugin_x.so", false), "plugin_x");
    // 大小写不归一（比对宽容度归调用方）。
    assert_eq!(plugin_library_stem_on("Plugin_X.dll", false), "Plugin_X");
    // 无扩展名：整串即词干。
    assert_eq!(plugin_library_stem_on("plugin_x", false), "plugin_x");
}

/// base_name 不含下划线时 hyphenated == base_name，跳过 fallback 分支
/// 直接返回 None（覆盖 `hyphenated != base_name` 为 false 的路径）。
#[test]
fn test_find_plugin_library_in_no_underscore_skips_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let plugins = dir.path().join("plugins");
    std::fs::create_dir_all(&plugins).unwrap();

    assert!(find_plugin_library_in(dir.path(), "pluginxy").is_none());
}
