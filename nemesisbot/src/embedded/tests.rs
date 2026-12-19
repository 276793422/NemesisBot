use super::*;
// BUG-20261219-022：消费方全部随 web-static 闸，import 同门（免裁剪配置告警）。
#[cfg(feature = "web-static")]
use nemesis_web::StaticFiles;

#[cfg(feature = "web-static")]
#[test]
fn test_embedded_static_exists() {
    // The macro should have embedded the static directory
    assert!(EMBEDDED_STATIC.contains("index.html"));
}

#[cfg(feature = "web-static")]
#[test]
fn test_get_embedded_file() {
    let content = get_embedded_file("index.html");
    assert!(content.is_some());
    let html = std::str::from_utf8(content.unwrap()).unwrap();
    assert!(html.contains("<!DOCTYPE html>") || html.contains("<html"));
}

#[cfg(feature = "web-static")]
#[test]
fn test_list_embedded_files() {
    let files = list_embedded_files();
    assert!(!files.is_empty());
    assert!(files.iter().any(|f| f.contains("index.html")));
    assert!(files.iter().any(|f| f.contains("assets/")));
}

#[cfg(feature = "web-static")]
#[test]
fn test_extract_dir() {
    let temp = tempfile::tempdir().unwrap();
    extract_dir(&EMBEDDED_STATIC, temp.path()).unwrap();

    assert!(temp.path().join("index.html").exists());
    assert!(temp.path().join("assets").is_dir());

    // Verify assets contain JS and CSS bundles
    let assets_dir = temp.path().join("assets");
    // 字体契约（BUG-20261127-005 起）：字体经 vite 打包为 assets/<hash>.woff2
    // （hash 后缀构建期变化），不再有原样拷贝的顶层 fonts/ 目录。
    let woff_files: Vec<_> = std::fs::read_dir(&assets_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .map(|ext| ext == "woff2")
                .unwrap_or(false)
        })
        .collect();
    let js_files: Vec<_> = std::fs::read_dir(&assets_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().map(|ext| ext == "js").unwrap_or(false))
        .collect();
    let css_files: Vec<_> = std::fs::read_dir(&assets_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .map(|ext| ext == "css")
                .unwrap_or(false)
        })
        .collect();
    assert!(!js_files.is_empty(), "assets/ should contain JS bundles");
    assert!(!css_files.is_empty(), "assets/ should contain CSS bundles");
    assert!(
        !woff_files.is_empty(),
        "assets/ should contain bundled woff2 fonts (BUG-20261127-005 契约)"
    );
}

// ============================================================
// Additional tests for coverage improvement
// ============================================================

#[cfg(feature = "web-static")]
#[test]
fn test_get_embedded_file_nonexistent() {
    let content = get_embedded_file("nonexistent_file_12345.html");
    assert!(content.is_none());
}

#[cfg(feature = "web-static")]
#[test]
fn test_get_embedded_file_css() {
    // Vue build puts CSS into assets/ directory
    let files = list_embedded_files();
    assert!(
        files
            .iter()
            .any(|f| f.contains("assets/") && f.ends_with(".css"))
    );
}

#[cfg(feature = "web-static")]
#[test]
fn test_get_embedded_file_js() {
    // Vue build puts JS into assets/ directory
    let files = list_embedded_files();
    assert!(
        files
            .iter()
            .any(|f| f.contains("assets/") && f.ends_with(".js"))
    );
}

#[cfg(feature = "web-static")]
#[test]
fn test_list_embedded_files_contains_known_paths() {
    let files = list_embedded_files();
    assert!(
        files
            .iter()
            .any(|f| f == "index.html" || f.contains("index.html"))
    );
    assert!(files.iter().any(|f| f.contains("assets/")));
    // 字体自 BUG-20261127-005 起打包为 assets/<hash>.woff2，不再有 fonts/ 目录。
    assert!(files.iter().any(|f| f.ends_with(".woff2")));
}

#[cfg(feature = "web-static")]
#[test]
fn test_list_embedded_files_no_backslashes() {
    let files = list_embedded_files();
    for f in &files {
        assert!(!f.contains('\\'), "Path should use forward slashes: {}", f);
    }
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[test]
#[allow(deprecated)]
fn test_resolve_embedded_static_dir_returns_path() {
    // GLOBAL_STATE_LOCK：与磁盘覆盖测试（exe 旁瞬时 static）互斥。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // Legacy function only returns disk path now
    let result = resolve_embedded_static_dir();
    // Result depends on whether static/ exists next to exe
    let _ = result;
}

// 断言 embedded 回落（index.html 必须有来源）→ web-static 关时无意义。
#[cfg(all(windows, feature = "web-static"))] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[test]
fn test_resolve_static_files_returns_provider() {
    // GLOBAL_STATE_LOCK：与磁盘覆盖测试（exe 旁瞬时 static）互斥。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let provider = resolve_static_files();
    // Should be able to get index.html from either disk or memory
    let content = provider.get_file("index.html");
    assert!(content.is_some());
    let content = content.unwrap();
    let html = std::str::from_utf8(&content).unwrap();
    assert!(html.contains("<!DOCTYPE html>") || html.contains("<html"));
}

// list_files 非空断言依赖 embedded 面（磁盘兜底不存在时）→ 随 web-static。
#[cfg(all(windows, feature = "web-static"))] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[test]
fn test_resolve_static_files_list() {
    // GLOBAL_STATE_LOCK：与磁盘覆盖测试（exe 旁瞬时 static）互斥。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let provider = resolve_static_files();
    let files = provider.list_files();
    assert!(!files.is_empty());
    assert!(files.iter().any(|f| f.contains("index.html")));
}

#[cfg(feature = "web-static")]
#[test]
fn test_embedded_static_files_get_file() {
    let provider = EmbeddedStaticFiles::new(&EMBEDDED_STATIC);
    let content = provider.get_file("index.html");
    assert!(content.is_some());
    assert!(provider.get_file("nonexistent.html").is_none());
}

#[cfg(feature = "web-static")]
#[test]
fn test_embedded_static_files_path_traversal() {
    let provider = EmbeddedStaticFiles::new(&EMBEDDED_STATIC);
    assert!(provider.get_file("../Cargo.toml").is_none());
    assert!(provider.get_file("../../secret").is_none());
}

#[test]
fn test_extract_workspace_templates_to_temp() {
    let temp = tempfile::tempdir().unwrap();
    let result = extract_workspace_templates(temp.path());
    // Should succeed as long as embedded workspace exists
    assert!(result.is_ok());
}

#[test]
fn test_extract_workspace_templates_overwrite() {
    let temp = tempfile::tempdir().unwrap();

    // First extraction
    extract_workspace_templates_overwrite(temp.path()).unwrap();

    // Create a modified file
    let config_path = temp.path().join("config.json");
    if config_path.exists() {
        let original = std::fs::read_to_string(&config_path).unwrap();
        std::fs::write(&config_path, "modified content").unwrap();

        // Overwrite should restore original
        extract_workspace_templates_overwrite(temp.path()).unwrap();
        let restored = std::fs::read_to_string(&config_path).unwrap();
        assert_eq!(restored, original);
    }
}

#[test]
fn test_extract_dir_skip_existing_preserves_user_files() {
    let temp = tempfile::tempdir().unwrap();

    // Create a file first
    let user_file = temp.path().join("config.json");
    std::fs::write(&user_file, "user customization").unwrap();

    // Extract should skip existing files
    let result = extract_dir_skip_existing(&EMBEDDED_WORKSPACE, temp.path());
    assert!(result.is_ok());

    // User file should not be overwritten
    let content = std::fs::read_to_string(&user_file).unwrap();
    assert_eq!(content, "user customization");
}

#[cfg(feature = "web-static")]
#[test]
fn test_embedded_static_has_fonts() {
    // 字体契约（BUG-20261127-005 起）：打包资产 assets/<hash>.woff2，
    // hash 后缀构建期变化，只能按扩展名断言字体在场。
    // files() 在根上只列顶层不递归（collect_files 同款手动递归），
    // 这里走 list_embedded_files() 的全量路径列表。
    assert!(
        list_embedded_files().iter().any(|f| f.ends_with(".woff2")),
        "embedded static should contain bundled woff2 fonts"
    );
}

#[test]
fn test_embedded_workspace_exists() {
    // EMBEDDED_WORKSPACE should be valid and contain files
    let files: Vec<_> = EMBEDDED_WORKSPACE.files().collect();
    assert!(!files.is_empty(), "Embedded workspace should contain files");
}

#[cfg(feature = "web-static")]
#[test]
fn test_embedded_static_index_html_content() {
    let file = EMBEDDED_STATIC.get_file("index.html").unwrap();
    let content = std::str::from_utf8(file.contents()).unwrap();
    assert!(content.contains("<!DOCTYPE html>") || content.contains("<html"));
    assert!(content.len() > 100);
}

#[cfg(feature = "web-static")]
#[test]
fn test_extract_dir_idempotent() {
    let temp1 = tempfile::tempdir().unwrap();
    let temp2 = tempfile::tempdir().unwrap();

    extract_dir(&EMBEDDED_STATIC, temp1.path()).unwrap();
    extract_dir(&EMBEDDED_STATIC, temp2.path()).unwrap();

    // Both should have identical content
    let file1 = std::fs::read(temp1.path().join("index.html")).unwrap();
    let file2 = std::fs::read(temp2.path().join("index.html")).unwrap();
    assert_eq!(file1, file2);
}

#[cfg(feature = "web-static")]
#[test]
fn test_collect_files_returns_all() {
    let mut files = Vec::new();
    collect_files(&EMBEDDED_STATIC, &mut files);
    assert!(!files.is_empty());
    // All entries should be relative paths with forward slashes
    for f in &files {
        assert!(!f.is_empty());
        assert!(!f.contains('\\'));
    }
}

// =========================================================================
// 补测（quality-hardening goal 冲刺）：
// - resolve_static_files 的磁盘覆盖分支（exe 旁 static/ 目录优先于内嵌）
// - resolve_embedded_static_dir 的磁盘命中臂（deprecated legacy）
// - extract_workspace_templates 的"已存在跳过"臂（用户自定义不被覆盖）
// =========================================================================

// 「拆掉磁盘目录后回落内嵌」半段依赖 embedded 面 → 随 web-static。
#[cfg(all(windows, feature = "web-static"))] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[test]
#[allow(deprecated)]
fn resolve_static_files_prefers_disk_dir_next_to_exe() {
    // exe 旁 static/ 是进程级全局状态（resolver 都看它）——必须持全局锁
    // 与其他 resolver 测试互斥，否则并行测试会读到 marker 内容互踩。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    const MARKER: &str = "<!-- S11D-DISK-OVERRIDE -->";
    let exe_dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let static_dir = exe_dir.join("static");
    // deps 目录（构建产物区，非生产数据）不该常驻 static/；已存在则视为
    // 前次泄漏，本轮借用且不删除（防误删他者文件）。
    let created = !static_dir.exists();
    if created {
        std::fs::create_dir_all(&static_dir).unwrap();
        std::fs::write(static_dir.join("index.html"), MARKER).unwrap();
    }
    let disk_provider = resolve_static_files();
    let disk_dir = resolve_embedded_static_dir();
    // DirectoryStaticFiles 是惰性按路径读盘（不是快照）——必须在拆目录前读。
    let got = disk_provider.get_file("/index.html");
    if created {
        std::fs::remove_dir_all(&static_dir).unwrap();
    }

    // 磁盘覆盖：provider 从磁盘取到 marker，legacy 解析器返回同一路径。
    let got = got.expect("disk override serves index.html");
    assert_eq!(std::str::from_utf8(&got).unwrap(), MARKER);
    let dir_str = disk_dir.expect("legacy resolver must see the disk dir");
    assert!(dir_str.ends_with("static"), "dir: {dir_str}");

    // 拆掉磁盘目录后：回落内嵌（index.html 是 Vue 构建产物，非 marker）。
    let embedded_provider = resolve_static_files();
    let got2 = embedded_provider
        .get_file("/index.html")
        .expect("embedded fallback serves index.html");
    assert_ne!(std::str::from_utf8(&got2).unwrap(), MARKER);
    assert!(
        resolve_embedded_static_dir().is_none(),
        "no disk dir → legacy None"
    );
}

#[test]
fn extract_workspace_templates_skips_existing_files() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("ws");
    std::fs::create_dir_all(&target).unwrap();
    // 用户已自定义 IDENTITY.md —— onboard 之外的提取路径不得覆盖。
    std::fs::write(target.join("IDENTITY.md"), "USER-CUSTOMIZED").unwrap();

    extract_workspace_templates(&target).expect("skip-existing extract must succeed");

    let identity =
        std::fs::read_to_string(target.join("IDENTITY.md")).expect("IDENTITY.md present");
    assert_eq!(
        identity, "USER-CUSTOMIZED",
        "existing file must NOT be overwritten"
    );
    // 未存在的其余模板照常铺出（同一棵嵌入树的其他根文件）；
    // 身份三件已入提取排除清单（2026-11-16 人格预装语义重构，归 Step 9
    // default/ 权威源），AGENT.md 是「照常提取面」的代表。
    assert!(
        target.join("AGENT.md").exists(),
        "missing templates must still be extracted"
    );
}

// =========================================================================
// 提取排除（2026-11-16 人格预装语义重构）：EMBEDDED_WORKSPACE 提取不再
// 落 personas/ 子树与身份三件（personas 归内置页手动下载 + Step 9.5 两槽
// 物化；身份三件归 Step 9 default/ 权威源）——两臂（overwrite /
// skip-existing）同规则。
// =========================================================================

/// 排除判定纯函数：首组件精确匹配、子树任意深度命中、相似名不误伤。
#[test]
fn extract_exclusion_first_component_match() {
    use std::path::Path;
    // 顶层身份三件排除
    assert!(is_extract_excluded(Path::new("IDENTITY.md")));
    assert!(is_extract_excluded(Path::new("SOUL.md")));
    assert!(is_extract_excluded(Path::new("USER.md")));
    // personas 子树任意深度排除（首组件判定）
    assert!(is_extract_excluded(Path::new("personas")));
    assert!(is_extract_excluded(Path::new(
        "personas/bug-analyst/PERSONA.json"
    )));
    assert!(is_extract_excluded(Path::new(
        "personas/default/IDENTITY.md"
    )));
    // 相似名不误伤（精确匹配非前缀匹配）
    assert!(!is_extract_excluded(Path::new("IDENTITY.md.bak")));
    assert!(!is_extract_excluded(Path::new("personas-old/x.md")));
    // 非顶层同名文件不误伤（cluster 身份由 Step 9 独立安装，不经提取）
    assert!(!is_extract_excluded(Path::new("cluster/IDENTITY.md")));
    // 其余顶层模板照常提取
    assert!(!is_extract_excluded(Path::new("AGENT.md")));
    assert!(!is_extract_excluded(Path::new("TOOLS.md")));
    assert!(!is_extract_excluded(Path::new("HEARTBEAT.md")));
    assert!(!is_extract_excluded(Path::new("config/mcp.json")));
    assert!(!is_extract_excluded(Path::new("memory/MEMORY.md")));
}

/// 两臂提取产物统一断言：无 personas/ 子树、无身份三件、执行面与其余
/// 模板照常落盘。
fn assert_workspace_extraction_excludes(target: &std::path::Path) {
    assert!(
        !target.join("personas").exists(),
        "personas/ 必须被提取排除（内置人格只走手动下载）"
    );
    assert!(
        !target.join("IDENTITY.md").exists(),
        "身份三件归 Step 9 default/ 权威源，不得从提取落地"
    );
    assert!(!target.join("SOUL.md").exists());
    assert!(!target.join("USER.md").exists());
    // 执行面三件与其余模板照常提取
    assert!(target.join("AGENT.md").exists(), "执行面模板必须照常提取");
    assert!(target.join("TOOLS.md").exists());
    assert!(target.join("HEARTBEAT.md").exists());
    // config/ 不再是模板树成员（BUG-20261125-075）：伪模板删除后该目录
    // 已不存在——出厂配置全部走 nemesisbot/config/ 常量 + onboard
    // write_if_absent 落地，workspace 模板树不携带任何 config/ 文件。
    // （本断言曾因污染伪模板创建的 config/ 目录而假绿。）
    assert!(
        !target.join("config").exists(),
        "config/ 不得随提取落地（出厂配置走 config/ 常量通道，见 BUG-20261125-075）"
    );
    // 「其余顶层目录不受排除影响」的替身断言：memory/ 是真实模板目录。
    assert!(target.join("memory").exists(), "其余顶层目录不受排除影响");
}

#[test]
fn extract_workspace_templates_overwrite_excludes_persona_entries() {
    let temp = tempfile::tempdir().unwrap();
    extract_workspace_templates_overwrite(temp.path()).unwrap();
    assert_workspace_extraction_excludes(temp.path());
}

#[test]
fn extract_workspace_templates_skip_existing_excludes_persona_entries() {
    let temp = tempfile::tempdir().unwrap();
    extract_workspace_templates(temp.path()).unwrap();
    assert_workspace_extraction_excludes(temp.path());
}

/// 嵌入纯度契约（BUG-20261125-075）：`config/config.enhanced_memory.json`
/// 是**运行时自愈产物**（load_embedding_config 缺省臂 create-if-missing），
/// 不是出厂模板——曾以 tracked 伪模板形态混入嵌入模板树（88d39f8d 误
/// sweep），与 config/ 侧唯一真相源 `CONFIG_ENHANCED_MEMORY_DEFAULT`
///（onboard Step 7.5 write_if_absent 落地）双源并存。现已 git rm：
/// 新工作区该文件由两臂供给（onboard 常量 + 首次装配缺省臂自愈），
/// 模板树不得再携带。include_dir! 编译期读盘，gitignore 防不了嵌入，
/// 本测试是检测线：文件若被重新放回 `nemesisbot/workspace/config/`，
/// 此处编译期快照就会 loud 失败。
#[test]
fn embedded_workspace_has_no_enhanced_memory_pseudo_template() {
    assert!(
        EMBEDDED_WORKSPACE
            .get_file("config/config.enhanced_memory.json")
            .is_none(),
        "workspace 模板树不得携带 config.enhanced_memory.json（运行时产物 \
         非出厂模板，唯一模板源 = config/config.enhanced_memory.default.json；\
         见 BUG-20261125-075）"
    );
    // 姊妹断言：真正的出厂模板常量在场且可解析（防「删错了真模板」的
    // 反向事故——两个方向都钉死）。
    let canonical: serde_json::Value = serde_json::from_str(crate::CONFIG_ENHANCED_MEMORY_DEFAULT)
        .expect("CONFIG_ENHANCED_MEMORY_DEFAULT 必须是合法 JSON");
    assert!(
        canonical.get("enabled").is_some(),
        "出厂模板必须带 enabled 键（memory enable/disable 子开关落点）"
    );
}
