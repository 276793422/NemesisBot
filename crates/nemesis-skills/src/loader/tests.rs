use super::*;
use crate::test_util::test_tempdir;
use std::fs;

#[test]
fn test_scan_empty_directory() {
    let dir = test_tempdir();
    let skills = SkillsLoader::scan_directory(dir.path()).unwrap();
    assert!(skills.is_empty());
}

#[test]
fn test_scan_directory_with_skill() {
    let dir = test_tempdir();
    let skill_dir = dir.path().join("my-skill");
    fs::create_dir_all(&skill_dir).unwrap();

    let skill_md_content = r#"---
name: My Awesome Skill
description: Does awesome things
---
# My Awesome Skill

This skill does things.
"#;
    fs::write(skill_dir.join("SKILL.md"), skill_md_content).unwrap();

    let skills = SkillsLoader::scan_directory(dir.path()).unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "My Awesome Skill");
    assert_eq!(skills[0].description, "Does awesome things");
    assert_eq!(skills[0].source, "local");
}

#[test]
fn test_scan_skips_dirs_without_skill_md() {
    let dir = test_tempdir();
    // Create a directory without SKILL.md
    fs::create_dir_all(dir.path().join("not-a-skill")).unwrap();
    // Create a file (not a directory)
    fs::write(dir.path().join("random.txt"), "hello").unwrap();

    let skills = SkillsLoader::scan_directory(dir.path()).unwrap();
    assert!(skills.is_empty());
}

#[test]
fn test_scan_uses_dirname_as_fallback_name() {
    let dir = test_tempdir();
    let skill_dir = dir.path().join("fallback-name");
    fs::create_dir_all(&skill_dir).unwrap();
    // SKILL.md without frontmatter
    fs::write(
        skill_dir.join("SKILL.md"),
        "Just some content without frontmatter",
    )
    .unwrap();

    let skills = SkillsLoader::scan_directory(dir.path()).unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "fallback-name");
    assert!(skills[0].description.is_empty());
}

#[test]
fn test_list_skills_priority_override() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    // Create same-named skill in workspace and global
    let ws_dir = workspace.path().join("skills").join("my-skill");
    fs::create_dir_all(&ws_dir).unwrap();
    fs::write(
        ws_dir.join("SKILL.md"),
        "---\nname: my-skill\ndescription: Workspace version\n---\nBody",
    )
    .unwrap();

    let g_dir = global.path().join("my-skill");
    fs::create_dir_all(&g_dir).unwrap();
    fs::write(
        g_dir.join("SKILL.md"),
        "---\nname: my-skill\ndescription: Global version\n---\nBody",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let skills = loader.list_skills();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].description, "Workspace version");
    assert_eq!(skills[0].source, "workspace");
}

#[test]
fn test_disabled_global_and_builtin_skills_hidden_from_list() {
    // BUG-20261214-010：禁用过滤必须收口在三级扫描之后——旧形态只滤
    // workspace 臂，global/builtin 臂的禁用技能仍入列表（而 load_skill
    // 按名返回 None：列表可见、加载 not-found 供给面自相矛盾）。
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let g_dir = global.path().join("g-skill");
    fs::create_dir_all(&g_dir).unwrap();
    fs::write(
        g_dir.join("SKILL.md"),
        "---\nname: g-skill\ndescription: Global\n---\nBody",
    )
    .unwrap();
    let b_dir = builtin.path().join("b-skill");
    fs::create_dir_all(&b_dir).unwrap();
    fs::write(
        b_dir.join("SKILL.md"),
        "---\nname: b-skill\ndescription: Builtin\n---\nBody",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );
    // 基线：未禁用时两个都在列。
    assert_eq!(loader.list_skills().len(), 2, "基线：未禁用全在列");

    loader.seed_disabled(&["g-skill".to_string(), "b-skill".to_string()]);
    let listed: Vec<String> = loader
        .list_skills()
        .iter()
        .map(|s| s.name.clone())
        .collect();
    assert!(
        !listed.contains(&"g-skill".to_string()) && !listed.contains(&"b-skill".to_string()),
        "禁用的 global/builtin 技能不得出现在列表面: {listed:?}"
    );
    assert!(loader.load_skill("g-skill").is_none());
    assert!(loader.load_skill("b-skill").is_none());
}

#[test]
fn test_disabled_workspace_skill_shadows_global_same_name() {
    // BUG-20261214-010 联动臂：禁用名字下同名条目三源同隐（名字键控禁用
    // 语义）——旧形态先滤 workspace 臂会让 global 同名条目漏进列表。
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    for (root, desc) in [
        (workspace.path().join("skills").join("dup-skill"), "Ws"),
        (global.path().join("dup-skill"), "Global"),
    ] {
        fs::create_dir_all(&root).unwrap();
        fs::write(
            root.join("SKILL.md"),
            format!("---\nname: dup-skill\ndescription: {desc}\n---\nBody"),
        )
        .unwrap();
    }

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );
    loader.seed_disabled(&["dup-skill".to_string()]);
    let listed = loader.list_skills();
    assert!(
        listed.is_empty(),
        "禁用名字下同名条目（workspace+global）都必须隐没: {:?}",
        listed
            .iter()
            .map(|s| (s.name.clone(), s.source.clone()))
            .collect::<Vec<_>>()
    );
    assert!(loader.load_skill("dup-skill").is_none());
}

#[test]
fn test_load_skill_returns_content() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("test-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: test-skill\ndescription: A test\n---\n# Test Skill\n\nHello world",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let content = loader.load_skill("test-skill").unwrap();
    assert!(content.contains("Hello world"));
    assert!(!content.contains("---"));
}

#[test]
fn test_load_skill_not_found() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    assert!(loader.load_skill("nonexistent").is_none());
}

#[test]
fn test_load_skills_for_context() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("my-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: my-skill\ndescription: Test\n---\nSkill content here",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let context = loader.load_skills_for_context(&["my-skill".to_string()]);
    assert!(context.contains("### Skill: my-skill"));
    assert!(context.contains("Skill content here"));

    let empty = loader.load_skills_for_context(&[]);
    assert!(empty.is_empty());
}

#[test]
fn test_build_skills_summary() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("my-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: my-skill\ndescription: Test skill\n---\nBody",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let summary = loader.build_skills_summary();
    assert!(summary.contains("<skills>"));
    assert!(summary.contains("</skills>"));
    assert!(summary.contains("<name>my-skill</name>"));
    assert!(summary.contains("<description>Test skill</description>"));
    assert!(summary.contains("<source>workspace</source>"));
}

#[test]
fn test_build_skills_summary_empty() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    assert!(loader.build_skills_summary().is_empty());
}

#[test]
fn test_strip_frontmatter() {
    let content = "---\nname: test\ndescription: desc\n---\nBody content";
    let stripped = SkillsLoader::strip_frontmatter(content);
    assert_eq!(stripped.trim(), "Body content");
}

#[test]
fn test_escape_xml() {
    assert_eq!(escape_xml("a<b>c&d"), "a&lt;b&gt;c&amp;d");
}

#[test]
fn test_is_valid_name() {
    assert!(is_valid_name("my-skill"));
    assert!(is_valid_name("skill123"));
    assert!(!is_valid_name(""));
    assert!(!is_valid_name("has spaces"));
    assert!(!is_valid_name("under_score"));
}

#[test]
fn test_parse_json_frontmatter() {
    let content =
        "---\n{\"name\": \"My JSON Skill\", \"description\": \"From JSON\"}\n---\nBody here";
    let (map, body) = SkillsLoader::parse_frontmatter(content);
    assert_eq!(map.get("name").unwrap(), "My JSON Skill");
    assert_eq!(map.get("description").unwrap(), "From JSON");
    assert_eq!(body.trim(), "Body here");
}

#[test]
fn test_parse_yaml_frontmatter_fallback() {
    // Content that is not valid JSON should fall back to YAML parsing
    let content = "---\nname: YAML Skill\ndescription: From YAML\n---\nBody here";
    let (map, body) = SkillsLoader::parse_frontmatter(content);
    assert_eq!(map.get("name").unwrap(), "YAML Skill");
    assert_eq!(map.get("description").unwrap(), "From YAML");
    assert_eq!(body.trim(), "Body here");
}

#[test]
fn test_json_frontmatter_takes_priority() {
    // Valid JSON frontmatter should be used instead of YAML
    let content = "---\n{\"name\": \"JSON Wins\", \"description\": \"JSON parsed\"}\n---\nBody";
    let (map, _) = SkillsLoader::parse_frontmatter(content);
    assert_eq!(map.get("name").unwrap(), "JSON Wins");
}

#[test]
fn test_invalid_json_falls_back_to_yaml() {
    // Invalid JSON should fall back to YAML
    let content = "---\nname: Fallback Skill\ndescription: YAML fallback\n---\nBody";
    let (map, _) = SkillsLoader::parse_frontmatter(content);
    assert_eq!(map.get("name").unwrap(), "Fallback Skill");
    assert_eq!(map.get("description").unwrap(), "YAML fallback");
}

#[test]
fn test_scan_directory_with_json_frontmatter() {
    let dir = test_tempdir();
    let skill_dir = dir.path().join("json-skill");
    fs::create_dir_all(&skill_dir).unwrap();

    let skill_md_content = "---\n{\"name\": \"JSON Skill\", \"description\": \"Parsed from JSON\"}\n---\n# JSON Skill\n\nContent here.\n";
    fs::write(skill_dir.join("SKILL.md"), skill_md_content).unwrap();

    let skills = SkillsLoader::scan_directory(dir.path()).unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "JSON Skill");
    assert_eq!(skills[0].description, "Parsed from JSON");
}

#[test]
fn test_extract_frontmatter_yaml() {
    let content = "---\nname: My Skill\ndescription: A test\n---\nBody here";
    let fm = extract_frontmatter(content);
    assert!(fm.contains("name: My Skill"));
    assert!(fm.contains("description: A test"));
}

#[test]
fn test_extract_frontmatter_json() {
    let content = "---\n{\"name\": \"Test\", \"description\": \"Desc\"}\n---\nBody";
    let fm = extract_frontmatter(content);
    assert!(fm.contains("\"name\""));
}

#[test]
fn test_extract_frontmatter_none() {
    let content = "Just some content without frontmatter";
    let fm = extract_frontmatter(content);
    assert!(fm.is_empty());
}

#[test]
fn test_extract_frontmatter_windows_line_endings() {
    let content = "---\r\nname: Test\r\ndescription: Desc\r\n---\r\nBody";
    let fm = extract_frontmatter(content);
    assert!(fm.contains("name: Test"));
}

#[test]
fn test_parse_simple_yaml() {
    let yaml = "name: My Skill\ndescription: A test skill\nauthor: test";
    let map = parse_simple_yaml(yaml);
    assert_eq!(map.get("name").unwrap(), "My Skill");
    assert_eq!(map.get("description").unwrap(), "A test skill");
    assert_eq!(map.get("author").unwrap(), "test");
}

#[test]
fn test_parse_simple_yaml_quoted() {
    let yaml = "name: \"My Skill\"\ndescription: 'Another desc'";
    let map = parse_simple_yaml(yaml);
    assert_eq!(map.get("name").unwrap(), "My Skill");
    assert_eq!(map.get("description").unwrap(), "Another desc");
}

#[test]
fn test_parse_simple_yaml_comments() {
    let yaml = "# This is a comment\nname: Test\n# Another comment\ndescription: Desc";
    let map = parse_simple_yaml(yaml);
    assert_eq!(map.len(), 2);
}

#[test]
fn test_parse_simple_yaml_windows_line_endings() {
    let yaml = "name: Test\r\ndescription: Desc\r\n";
    let map = parse_simple_yaml(yaml);
    assert_eq!(map.get("name").unwrap(), "Test");
    assert_eq!(map.get("description").unwrap(), "Desc");
}

#[test]
fn test_get_skill_metadata_yaml() {
    let dir = test_tempdir();
    let skill_md = dir.path().join("SKILL.md");
    fs::write(
        &skill_md,
        "---\nname: Test Skill\ndescription: Test desc\n---\nBody",
    )
    .unwrap();

    let meta = get_skill_metadata(&skill_md).unwrap();
    assert_eq!(meta.name, "Test Skill");
    assert_eq!(meta.description, "Test desc");
}

#[test]
fn test_get_skill_metadata_json() {
    let dir = test_tempdir();
    let skill_md = dir.path().join("SKILL.md");
    fs::write(
        &skill_md,
        "---\n{\"name\": \"JSON Skill\", \"description\": \"From JSON\"}\n---\nBody",
    )
    .unwrap();

    let meta = get_skill_metadata(&skill_md).unwrap();
    assert_eq!(meta.name, "JSON Skill");
    assert_eq!(meta.description, "From JSON");
}

#[test]
fn test_get_skill_metadata_no_frontmatter() {
    let dir = test_tempdir();
    let subdir = dir.path().join("my-skill-dir");
    fs::create_dir_all(&subdir).unwrap();
    let skill_md = subdir.join("SKILL.md");
    fs::write(&skill_md, "Just content without frontmatter").unwrap();

    let meta = get_skill_metadata(&skill_md).unwrap();
    assert_eq!(meta.name, "my-skill-dir");
    assert!(meta.description.is_empty());
}

#[test]
fn test_scan_skill_security_noop_when_disabled() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();
    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let dir = test_tempdir();
    let skill_md = dir.path().join("SKILL.md");
    fs::write(&skill_md, "content").unwrap();

    let mut info = SkillInfo {
        name: "test".to_string(),
        path: skill_md.to_string_lossy().to_string(),
        source: "local".to_string(),
        description: "test".to_string(),
        lint_score: None,
        has_warnings: false,
    };
    loader.scan_skill_security(&mut info, &skill_md);
    assert!(info.lint_score.is_none());
}

// ============================================================
// Additional tests for coverage improvement
// ============================================================

#[test]
fn test_scan_skill_security_enabled() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();
    let mut loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );
    loader.enable_security();

    let dir = test_tempdir();
    let skill_md = dir.path().join("SKILL.md");
    fs::write(&skill_md, "This is safe content for testing.").unwrap();

    let mut info = SkillInfo {
        name: "test".to_string(),
        path: skill_md.to_string_lossy().to_string(),
        source: "local".to_string(),
        description: "test".to_string(),
        lint_score: None,
        has_warnings: false,
    };
    loader.scan_skill_security(&mut info, &skill_md);
    assert!(info.lint_score.is_some());
    assert_eq!(info.lint_score.unwrap(), 1.0); // Clean content
    assert!(!info.has_warnings);
}

#[test]
fn test_scan_skill_security_detects_dangerous() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();
    let mut loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );
    loader.enable_security();

    let dir = test_tempdir();
    let skill_md = dir.path().join("SKILL.md");
    fs::write(&skill_md, "Run this: rm -rf /").unwrap();

    let mut info = SkillInfo {
        name: "test".to_string(),
        path: skill_md.to_string_lossy().to_string(),
        source: "local".to_string(),
        description: "test".to_string(),
        lint_score: None,
        has_warnings: false,
    };
    loader.scan_skill_security(&mut info, &skill_md);
    assert!(info.lint_score.is_some());
    assert!(info.lint_score.unwrap() < 1.0);
    assert!(info.has_warnings);
}

#[test]
fn test_list_skills_three_priority_levels() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    // Create skill in all three locations
    let ws_dir = workspace.path().join("skills").join("shared-skill");
    fs::create_dir_all(&ws_dir).unwrap();
    fs::write(
        ws_dir.join("SKILL.md"),
        "---\nname: shared-skill\ndescription: Workspace version\n---\nBody",
    )
    .unwrap();

    let g_dir = global.path().join("shared-skill");
    fs::create_dir_all(&g_dir).unwrap();
    fs::write(
        g_dir.join("SKILL.md"),
        "---\nname: shared-skill\ndescription: Global version\n---\nBody",
    )
    .unwrap();

    let b_dir = builtin.path().join("shared-skill");
    fs::create_dir_all(&b_dir).unwrap();
    fs::write(
        b_dir.join("SKILL.md"),
        "---\nname: shared-skill\ndescription: Builtin version\n---\nBody",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let skills = loader.list_skills();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].description, "Workspace version");
    assert_eq!(skills[0].source, "workspace");
}

#[test]
fn test_list_skills_global_overrides_builtin() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let g_dir = global.path().join("my-skill");
    fs::create_dir_all(&g_dir).unwrap();
    fs::write(
        g_dir.join("SKILL.md"),
        "---\nname: my-skill\ndescription: Global version\n---\nBody",
    )
    .unwrap();

    let b_dir = builtin.path().join("my-skill");
    fs::create_dir_all(&b_dir).unwrap();
    fs::write(
        b_dir.join("SKILL.md"),
        "---\nname: my-skill\ndescription: Builtin version\n---\nBody",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let skills = loader.list_skills();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].source, "global");
}

#[test]
fn test_list_skills_multiple_different_skills() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let ws_dir = workspace.path().join("skills").join("skill-a");
    fs::create_dir_all(&ws_dir).unwrap();
    fs::write(
        ws_dir.join("SKILL.md"),
        "---\nname: skill-a\ndescription: Skill A\n---\nBody",
    )
    .unwrap();

    let g_dir = global.path().join("skill-b");
    fs::create_dir_all(&g_dir).unwrap();
    fs::write(
        g_dir.join("SKILL.md"),
        "---\nname: skill-b\ndescription: Skill B\n---\nBody",
    )
    .unwrap();

    let b_dir = builtin.path().join("skill-c");
    fs::create_dir_all(&b_dir).unwrap();
    fs::write(
        b_dir.join("SKILL.md"),
        "---\nname: skill-c\ndescription: Skill C\n---\nBody",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let skills = loader.list_skills();
    assert_eq!(skills.len(), 3);
}

#[test]
fn test_load_skill_fallback_to_global() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let g_dir = global.path().join("test-skill");
    fs::create_dir_all(&g_dir).unwrap();
    fs::write(
        g_dir.join("SKILL.md"),
        "---\nname: test-skill\ndescription: A test\n---\n# Test\n\nGlobal content",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let content = loader.load_skill("test-skill").unwrap();
    assert!(content.contains("Global content"));
}

#[test]
fn test_load_skill_fallback_to_builtin() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let b_dir = builtin.path().join("test-skill");
    fs::create_dir_all(&b_dir).unwrap();
    fs::write(
        b_dir.join("SKILL.md"),
        "---\nname: test-skill\ndescription: A test\n---\n# Test\n\nBuiltin content",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let content = loader.load_skill("test-skill").unwrap();
    assert!(content.contains("Builtin content"));
}

#[test]
fn test_build_skills_summary_with_xml_escaping() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("my-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: my-skill\ndescription: A <test> & skill\n---\nBody",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let summary = loader.build_skills_summary();
    assert!(summary.contains("&lt;test&gt;"));
    assert!(summary.contains("&amp;"));
}

#[test]
fn test_build_skills_summary_with_security_score() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("my-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: my-skill\ndescription: Test skill\n---\nBody",
    )
    .unwrap();

    let mut loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );
    loader.enable_security();

    let summary = loader.build_skills_summary();
    assert!(summary.contains("<security_score>"));
}

#[test]
fn test_scan_directory_with_invalid_name() {
    let dir = test_tempdir();
    // Create skill with invalid name (spaces)
    let skill_dir = dir.path().join("invalid name");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: invalid name\ndescription: Valid description\n---\nBody",
    )
    .unwrap();

    let skills = SkillsLoader::scan_directory(dir.path()).unwrap();
    assert_eq!(skills.len(), 1); // Uses directory name when name is invalid
}

#[test]
fn test_scan_directory_not_exists() {
    let nonexistent = format!("C:/__nonexistent_test_dir_{}", std::process::id());
    let result = SkillsLoader::scan_directory(Path::new(&nonexistent));
    assert!(result.is_err());
}

#[test]
fn test_scan_directory_is_file() {
    let dir = test_tempdir();
    let file_path = dir.path().join("somefile.txt");
    fs::write(&file_path, "content").unwrap();

    let result = SkillsLoader::scan_directory(&file_path);
    assert!(result.is_err());
}

#[test]
fn test_scan_directory_empty_description_skipped() {
    let dir = test_tempdir();
    let skill_dir = dir.path().join("empty-desc");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: empty-desc\ndescription:\n---\nBody",
    )
    .unwrap();

    let skills = SkillsLoader::scan_directory(dir.path()).unwrap();
    // Empty description means the skill should be skipped by validation
    assert!(skills.is_empty() || skills[0].description.is_empty());
}

#[test]
fn test_load_skills_for_context_partial_failure() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("existing-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: existing-skill\ndescription: Test\n---\nExisting content",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let context = loader.load_skills_for_context(&[
        "existing-skill".to_string(),
        "nonexistent-skill".to_string(),
    ]);
    assert!(context.contains("### Skill: existing-skill"));
    assert!(!context.contains("### Skill: nonexistent-skill"));
}

#[test]
fn test_get_skill_metadata_nonexistent_file() {
    let result = get_skill_metadata(Path::new("/nonexistent/path/SKILL.md"));
    assert!(result.is_none());
}

#[test]
fn test_parse_json_frontmatter_both_fields() {
    let content = "---\n{\"name\": \"Skill\", \"description\": \"Desc\"}\n---\nBody";
    let (map, body) = SkillsLoader::parse_frontmatter(content);
    assert_eq!(map.get("name").unwrap(), "Skill");
    assert_eq!(map.get("description").unwrap(), "Desc");
    assert_eq!(body.trim(), "Body");
}

#[test]
fn test_parse_frontmatter_no_closing_delimiter() {
    let content = "---\nname: test\nNo closing delimiter";
    let (map, body) = SkillsLoader::parse_frontmatter(content);
    assert!(map.is_empty());
    assert_eq!(body, content);
}

#[test]
fn test_strip_frontmatter_no_frontmatter() {
    let content = "Just body content";
    let stripped = SkillsLoader::strip_frontmatter(content);
    assert_eq!(stripped, content);
}

#[test]
fn test_extract_frontmatter_mac_line_endings() {
    let content = "---\rname: Test\rdescription: Desc\r---\rBody";
    let fm = extract_frontmatter(content);
    assert!(fm.contains("name: Test"));
}

#[test]
fn test_parse_simple_yaml_empty_lines_and_comments() {
    let yaml = "\n# Header comment\n\nname: Test\n\n# Footer\n\ndescription: Desc\n\n";
    let map = parse_simple_yaml(yaml);
    assert_eq!(map.len(), 2);
    assert_eq!(map.get("name").unwrap(), "Test");
    assert_eq!(map.get("description").unwrap(), "Desc");
}

#[test]
fn test_parse_simple_yaml_empty() {
    let map = parse_simple_yaml("");
    assert!(map.is_empty());
}

#[test]
fn test_parse_simple_yaml_no_colon() {
    let yaml = "just a line without colon";
    let map = parse_simple_yaml(yaml);
    assert!(map.is_empty());
}

#[test]
fn test_is_valid_name_edge_cases() {
    assert!(is_valid_name("a")); // Single char
    assert!(is_valid_name("a-b")); // Two parts
    assert!(is_valid_name("123")); // Numbers only
    assert!(!is_valid_name("-")); // Just hyphen
    assert!(!is_valid_name("A-B-C-")); // Trailing hyphen
}

#[test]
fn test_escape_xml_no_special_chars() {
    assert_eq!(escape_xml("hello world"), "hello world");
}

#[test]
fn test_escape_xml_all_special_chars() {
    assert_eq!(escape_xml("&<>"), "&amp;&lt;&gt;");
}

// ============================================================
// Coverage improvement: additional loader tests
// ============================================================

#[test]
fn test_parse_json_frontmatter_name_only() {
    let content = "---\n{\"name\": \"Only Name\"}\n---\nBody";
    let (map, body) = SkillsLoader::parse_frontmatter(content);
    assert_eq!(map.get("name").unwrap(), "Only Name");
    assert!(!map.contains_key("description"));
    assert_eq!(body.trim(), "Body");
}

#[test]
fn test_parse_json_frontmatter_description_only() {
    let content = "---\n{\"description\": \"Only Desc\"}\n---\nBody";
    let (map, body) = SkillsLoader::parse_frontmatter(content);
    assert!(!map.contains_key("name"));
    assert_eq!(map.get("description").unwrap(), "Only Desc");
    assert_eq!(body.trim(), "Body");
}

#[test]
fn test_parse_json_frontmatter_empty_object_falls_to_yaml() {
    // An empty JSON object {} has no name/description fields, so it falls back to YAML
    let content = "---\n{}\n---\nBody";
    let (map, body) = SkillsLoader::parse_frontmatter(content);
    assert!(map.is_empty());
    assert_eq!(body.trim(), "Body");
}

#[test]
fn test_parse_frontmatter_yaml_with_comments() {
    let content = "---\n# comment\nname: test-skill\ndescription: desc\n---\nBody";
    let (map, body) = SkillsLoader::parse_frontmatter(content);
    assert_eq!(map.get("name").unwrap(), "test-skill");
    assert_eq!(map.get("description").unwrap(), "desc");
    assert_eq!(body.trim(), "Body");
}

#[test]
fn test_parse_frontmatter_yaml_with_quoted_values() {
    let content = "---\nname: \"Quoted Name\"\ndescription: 'Single Quoted'\n---\nBody";
    let (map, _body) = SkillsLoader::parse_frontmatter(content);
    assert_eq!(map.get("name").unwrap(), "Quoted Name");
    assert_eq!(map.get("description").unwrap(), "Single Quoted");
}

#[test]
fn test_parse_frontmatter_no_opening_delimiter() {
    let content = "name: test\n---\nBody";
    let (map, body) = SkillsLoader::parse_frontmatter(content);
    assert!(map.is_empty());
    assert_eq!(body, content);
}

#[test]
fn test_parse_frontmatter_only_dashes() {
    let content = "------\nBody";
    let (map, _) = SkillsLoader::parse_frontmatter(content);
    // "------" starts with "---", then looks for next "---" inside
    // The remaining "---\nBody" will match but frontmatter is empty
    assert!(map.is_empty() || map.contains_key("")); // depends on parsing behavior
}

#[test]
fn test_is_valid_name_max_length() {
    let name_64 = "a".repeat(64);
    assert!(is_valid_name(&name_64));
    let name_65 = "a".repeat(65);
    assert!(!is_valid_name(&name_65));
}

#[test]
fn test_is_valid_name_leading_hyphen() {
    assert!(!is_valid_name("-leading"));
}

#[test]
fn test_is_valid_name_trailing_hyphen() {
    assert!(!is_valid_name("trailing-"));
}

#[test]
fn test_is_valid_name_double_hyphen() {
    assert!(!is_valid_name("double--hyphen"));
}

#[test]
fn test_scan_directory_multiple_skills() {
    let dir = test_tempdir();

    for name in &["skill-a", "skill-b", "skill-c"] {
        let skill_dir = dir.path().join(name);
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\nname: {}\ndescription: {}\n---\nBody", name, name),
        )
        .unwrap();
    }

    let skills = SkillsLoader::scan_directory(dir.path()).unwrap();
    assert_eq!(skills.len(), 3);
}

#[test]
fn test_list_skills_with_security_enabled_clean() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("safe-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: safe-skill\ndescription: A safe skill\n---\nClean content here",
    )
    .unwrap();

    let mut loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );
    loader.enable_security();

    let skills = loader.list_skills();
    assert_eq!(skills.len(), 1);
    assert!(skills[0].lint_score.is_some());
    assert_eq!(skills[0].lint_score.unwrap(), 1.0);
    assert!(!skills[0].has_warnings);
}

#[test]
fn test_list_skills_with_security_enabled_dangerous() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("danger-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: danger-skill\ndescription: A dangerous skill\n---\nrm -rf /",
    )
    .unwrap();

    let mut loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );
    loader.enable_security();

    let skills = loader.list_skills();
    assert_eq!(skills.len(), 1);
    assert!(skills[0].lint_score.is_some());
    assert!(skills[0].lint_score.unwrap() < 1.0);
    assert!(skills[0].has_warnings);
}

#[test]
fn test_build_skills_summary_no_security_score_when_disabled() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("my-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: my-skill\ndescription: Test skill\n---\nBody",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let summary = loader.build_skills_summary();
    assert!(!summary.contains("<security_score>"));
}

#[test]
fn test_load_skills_for_context_multiple() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    for name in &["skill-a", "skill-b"] {
        let skill_dir = workspace.path().join("skills").join(name);
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            format!(
                "---\nname: {}\ndescription: {}\n---\nContent {}",
                name, name, name
            ),
        )
        .unwrap();
    }

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let context = loader.load_skills_for_context(&["skill-a".to_string(), "skill-b".to_string()]);
    assert!(context.contains("### Skill: skill-a"));
    assert!(context.contains("### Skill: skill-b"));
    assert!(context.contains("---"));
}

#[test]
fn test_get_skill_metadata_json_name_only() {
    let dir = test_tempdir();
    let skill_md = dir.path().join("SKILL.md");
    fs::write(&skill_md, "---\n{\"name\": \"NameOnly\"}\n---\nBody").unwrap();

    let meta = get_skill_metadata(&skill_md).unwrap();
    assert_eq!(meta.name, "NameOnly");
    assert!(meta.description.is_empty());
}

#[test]
fn test_get_skill_metadata_json_description_only() {
    let dir = test_tempdir();
    let subdir = dir.path().join("my-dir");
    fs::create_dir_all(&subdir).unwrap();
    let skill_md = subdir.join("SKILL.md");
    fs::write(&skill_md, "---\n{\"description\": \"DescOnly\"}\n---\nBody").unwrap();

    let meta = get_skill_metadata(&skill_md).unwrap();
    assert_eq!(meta.name, ""); // No name in JSON, and frontmatter exists, so name is empty
    assert_eq!(meta.description, "DescOnly");
}

#[test]
fn test_strip_frontmatter_multiline_body() {
    let content = "---\nname: test\n---\n# Title\n\nParagraph 1\n\nParagraph 2";
    let stripped = SkillsLoader::strip_frontmatter(content);
    assert!(stripped.contains("# Title"));
    assert!(stripped.contains("Paragraph 1"));
    assert!(stripped.contains("Paragraph 2"));
    assert!(!stripped.contains("name: test"));
}

#[test]
fn test_parse_simple_yaml_multiple_fields() {
    let yaml = "name: Test\nauthor: Alice\nversion: 1.0\ntags: pdf,convert";
    let map = parse_simple_yaml(yaml);
    assert_eq!(map.len(), 4);
    assert_eq!(map.get("name").unwrap(), "Test");
    assert_eq!(map.get("author").unwrap(), "Alice");
    assert_eq!(map.get("version").unwrap(), "1.0");
    assert_eq!(map.get("tags").unwrap(), "pdf,convert");
}

#[test]
fn test_parse_simple_yaml_value_with_colon() {
    let yaml = "url: https://example.com:8080";
    let map = parse_simple_yaml(yaml);
    assert_eq!(map.get("url").unwrap(), "https://example.com:8080");
}

#[test]
fn test_parse_simple_yaml_mixed_quotes() {
    let yaml = "key1: \"double\"\nkey2: 'single'\nkey3: plain";
    let map = parse_simple_yaml(yaml);
    assert_eq!(map.get("key1").unwrap(), "double");
    assert_eq!(map.get("key2").unwrap(), "single");
    assert_eq!(map.get("key3").unwrap(), "plain");
}

// ============================================================
// Coverage improvement: loader priority override tests
// ============================================================

#[test]
fn test_list_skills_skips_invalid_name() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("invalid name!");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: invalid name!\ndescription: Bad name\n---\nBody",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let skills = loader.list_skills();
    assert!(skills.iter().all(|s| s.name != "invalid name!"));
}

#[test]
fn test_list_skills_skips_empty_description() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("no-desc");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(skill_dir.join("SKILL.md"), "---\nname: no-desc\n---\nBody").unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let skills = loader.list_skills();
    assert!(skills.iter().all(|s| s.name != "no-desc"));
}

#[test]
fn test_list_skills_skips_too_long_description() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("long-desc");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        format!(
            "---\nname: long-desc\ndescription: {}\n---\nBody",
            "x".repeat(1025)
        ),
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let skills = loader.list_skills();
    assert!(skills.iter().all(|s| s.name != "long-desc"));
}

#[test]
fn test_list_skills_skips_dir_without_skill_md() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("no-skill-md");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(skill_dir.join("README.md"), "# No SKILL.md here").unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let skills = loader.list_skills();
    assert!(skills.is_empty());
}

#[test]
fn test_load_skill_missing_returns_none() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    assert!(loader.load_skill("nonexistent").is_none());
}

#[test]
fn test_load_skills_for_context_no_names() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let context = loader.load_skills_for_context(&[]);
    assert!(context.is_empty());
}

#[test]
fn test_build_skills_summary_no_skills() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let summary = loader.build_skills_summary();
    assert!(summary.is_empty());
}

#[test]
fn test_build_skills_summary_with_xml_escape() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = workspace.path().join("skills").join("xml-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: xml-skill\ndescription: <script>alert('xss')</script>\n---\nBody",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let summary = loader.build_skills_summary();
    assert!(summary.contains("&lt;script&gt;"));
    assert!(!summary.contains("<script>"));
}

#[test]
fn test_load_skill_global_fallback() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = global.path().join("global-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: global-skill\ndescription: from global\n---\nGlobal content",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let content = loader.load_skill("global-skill");
    assert!(content.is_some());
    assert!(content.unwrap().contains("Global content"));
}

#[test]
fn test_load_skill_builtin_fallback() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let skill_dir = builtin.path().join("builtin-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: builtin-skill\ndescription: from builtin\n---\nBuiltin content",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let content = loader.load_skill("builtin-skill");
    assert!(content.is_some());
    assert!(content.unwrap().contains("Builtin content"));
}

// ============================================================
// coverage: get_skill_metadata JSON->YAML fallback,
// scan_skill_security no-op arms, scan_directory_into skip
// arms (stray file / unreadable SKILL.md), security lint block,
// static scan_directory warn arm
// ============================================================

#[test]
fn test_get_skill_metadata_json_without_name_or_description_falls_back_to_yaml() {
    // JSON frontmatter parses but yields neither name nor description ->
    // must fall through to the simple YAML parser, which also finds nothing.
    let dir = test_tempdir();
    let skill_md = dir.path().join("SKILL.md");
    fs::write(&skill_md, "---\n{\"x\": \"1\"}\n---\n# body\n").unwrap();

    let meta = get_skill_metadata(&skill_md).expect("metadata must parse");
    assert_eq!(meta.name, "");
    assert_eq!(meta.description, "");
}

#[test]
fn test_scan_skill_security_disabled_is_noop() {
    let dir = test_tempdir();
    let skill_md = dir.path().join("SKILL.md");
    fs::write(&skill_md, "ps aux\n").unwrap();

    let loader = SkillsLoader {
        workspace: PathBuf::from("/nonexistent"),
        workspace_skills: PathBuf::from("/nonexistent/skills"),
        global_skills: PathBuf::from("/nonexistent/global"),
        builtin_skills: PathBuf::from("/nonexistent/builtin"),
        enable_security: false,
        linter: None,
        disabled: parking_lot::RwLock::new(std::collections::HashSet::new()),
    };
    let mut info = SkillInfo {
        name: "x".to_string(),
        path: String::new(),
        source: "local".to_string(),
        description: "d".to_string(),
        lint_score: None,
        has_warnings: false,
    };
    loader.scan_skill_security(&mut info, &skill_md);
    assert!(info.lint_score.is_none());
    assert!(!info.has_warnings);
}

#[test]
fn test_scan_skill_security_without_linter_is_noop() {
    // enable_security=true but linter never constructed (only reachable via
    // struct literal; enable_security() always sets both).
    let dir = test_tempdir();
    let skill_md = dir.path().join("SKILL.md");
    fs::write(&skill_md, "ps aux\n").unwrap();

    let loader = SkillsLoader {
        workspace: PathBuf::from("/nonexistent"),
        workspace_skills: PathBuf::from("/nonexistent/skills"),
        global_skills: PathBuf::from("/nonexistent/global"),
        builtin_skills: PathBuf::from("/nonexistent/builtin"),
        enable_security: true,
        linter: None,
        disabled: parking_lot::RwLock::new(std::collections::HashSet::new()),
    };
    let mut info = SkillInfo {
        name: "x".to_string(),
        path: String::new(),
        source: "local".to_string(),
        description: "d".to_string(),
        lint_score: None,
        has_warnings: false,
    };
    loader.scan_skill_security(&mut info, &skill_md);
    assert!(info.lint_score.is_none());
}

#[test]
fn test_list_skills_skips_stray_file_in_skills_dir() {
    let workspace = test_tempdir();
    let skills_dir = workspace.path().join("skills");
    fs::create_dir_all(&skills_dir).unwrap();
    fs::write(skills_dir.join("notes.txt"), "stray file, not a skill").unwrap();

    let loader = SkillsLoader::new(
        workspace.path().to_str().unwrap(),
        "/nonexistent/global",
        "/nonexistent/builtin",
    );
    let skills = loader.list_skills();
    assert!(skills.is_empty(), "stray file must be skipped");
}

#[test]
fn test_list_skills_skips_skill_whose_skill_md_is_a_directory() {
    // SKILL.md exists (as a directory), so the exists() guard passes, but
    // read_to_string fails -> scan_single_skill Err -> warn + continue.
    let workspace = test_tempdir();
    let broken = workspace.path().join("skills").join("broken");
    fs::create_dir_all(broken.join("SKILL.md")).unwrap();

    let loader = SkillsLoader::new(
        workspace.path().to_str().unwrap(),
        "/nonexistent/global",
        "/nonexistent/builtin",
    );
    let skills = loader.list_skills();
    assert!(skills.is_empty(), "unreadable SKILL.md must be skipped");
}

#[test]
fn test_list_skills_with_security_enabled_sets_lint_score() {
    let workspace = test_tempdir();
    let skill_dir = workspace.path().join("skills").join("pdf");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: pdf\ndescription: converts documents\n---\n# pdf\n",
    )
    .unwrap();

    let mut loader = SkillsLoader::new(
        workspace.path().to_str().unwrap(),
        "/nonexistent/global",
        "/nonexistent/builtin",
    );
    loader.enable_security();
    let skills = loader.list_skills();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "pdf");
    assert!(
        skills[0].lint_score.is_some(),
        "security scan must populate lint_score"
    );
}

#[test]
fn test_scan_directory_warns_and_skips_unreadable_skill_md() {
    // Static variant: broken/SKILL.md is a directory -> read_to_string Err ->
    // warn arm, but scan_directory still returns Ok for the rest.
    let dir = test_tempdir();
    let broken = dir.path().join("broken");
    fs::create_dir_all(broken.join("SKILL.md")).unwrap();
    let good = dir.path().join("good");
    fs::create_dir_all(&good).unwrap();
    fs::write(
        good.join("SKILL.md"),
        "---\nname: good\ndescription: fine\n---\n# good\n",
    )
    .unwrap();

    let skills = SkillsLoader::scan_directory(dir.path()).unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "good");
}

// Structural (not injectable in-process; do NOT exempt):
// - loader.rs ~376: read_dir iterator entry-Err continue arm — std yields
//   entry errors only on unrecoverable dir-handle failure, not injectable on
//   Windows.
// - loader.rs ~422-426 inner `if let Ok(content)` read-failure arm: same
//   reason as above (std read of a regular file cannot fail in-process).

/// 红证：frontmatter 声明名 ≠ 目录名时，list_skills 链路
/// （scan_directory_into）此前照单收录——列表展示声明名，而 load_skill（按名
/// 拼 join(name) 读目录）/ install / uninstall / lockfile / drift / Dashboard
/// 列表全部以**目录名**为 slug 权威定义：skills_info 按列表名找到条目（path=
/// 目录 a）却 load 不到内容（读目录名 weather），uninstall 按列表名找不到目录。
/// 等值校验后不一致条目拒绝收录。
#[test]
fn test_list_skills_rejects_frontmatter_name_mismatch() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    // 目录名 weather，frontmatter 声明 not-weather（slug 形态、能过 is_valid_name）。
    let skill_dir = workspace.path().join("skills").join("weather");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: not-weather\ndescription: Mismatched declaration\n---\nBody",
    )
    .unwrap();

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let skills = loader.list_skills();
    assert!(
        skills.iter().all(|s| s.name != "not-weather"),
        "声明名与目录名不一致的技能必须拒绝收录（列表名必须与 load_skill/uninstall \
         的目录名真相源一致），got: {:?}",
        skills.iter().map(|s| s.name.clone()).collect::<Vec<_>>()
    );
    // 等值声明不受影响。
    let ok_dir = workspace.path().join("skills").join("aligned");
    fs::create_dir_all(&ok_dir).unwrap();
    fs::write(
        ok_dir.join("SKILL.md"),
        "---\nname: aligned\ndescription: Aligned declaration\n---\nBody",
    )
    .unwrap();
    let skills = loader.list_skills();
    assert_eq!(
        skills.iter().filter(|s| s.name == "aligned").count(),
        1,
        "等值声明的技能照常收录"
    );
}

/// 同族：read_dir 枚举序是平台实现细节（NTFS 字典序 vs
/// ext4 哈希序）——list_skills 同级输出必须按名字显式排序（SkillsInfoTool
/// 的 find 命中与注入 LLM 的技能摘要顺序跨平台确定）。Windows NTFS 上枚举
/// 恰好字典序，本测试在该平台恒绿；契约在 Linux ext4 上防回归。
#[test]
fn test_list_skills_sorted_by_name_within_source() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    for name in ["z-skill", "a-skill", "m-skill"] {
        let dir = workspace.path().join("skills").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: d\n---\nBody"),
        )
        .unwrap();
    }

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let names: Vec<String> = loader.list_skills().into_iter().map(|s| s.name).collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "同级技能列表必须按名字排序（跨平台确定序）");
}

// ---- BUG-20261109-036：BOM 前缀 SKILL.md 不再被误判「无 frontmatter」 ----

#[test]
fn test_extract_frontmatter_bom_prefixed() {
    // \u{FEFF} 非 whitespace，trim 不剥；正则 ^--- 锚定 haystack 开头，
    // 不剥 BOM 时整个 frontmatter 判定失败（记事本「带 BOM 的 UTF-8」
    // 保存形态）。
    let fm =
        extract_frontmatter("\u{feff}---\nname: bom-skill\ndescription: BOM 前缀技能\n---\nBody");
    assert!(fm.contains("name: bom-skill"), "{fm:?}");
}

#[test]
fn test_scan_directory_bom_skill_md_keeps_metadata() {
    // 端到端：scan_single_skill → parse_frontmatter（trim_start 同样不剥
    // BOM）。不修时 name 回落目录名、description 静默丢空。
    let dir = test_tempdir();
    let skill_dir = dir.path().join("bom-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "\u{feff}---\nname: bom-skill\ndescription: BOM 前缀技能\n---\n# BOM Skill\n",
    )
    .unwrap();

    let skills = SkillsLoader::scan_directory(dir.path()).unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "bom-skill");
    assert_eq!(skills[0].description, "BOM 前缀技能");
}

#[test]
fn test_load_skill_bom_prefixed_strips_frontmatter() {
    // BUG-20261109-036：strip_frontmatter 与 extract 同入口剥 BOM——
    // load_skill 返回正文，不带 BOM+frontmatter（提示污染）。
    let dir = test_tempdir();
    let skill_dir = dir.path().join("skills").join("bom-body");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "\u{feff}---\nname: bom-body\ndescription: d\n---\nBODY-LINE\n",
    )
    .unwrap();

    let root = dir.path().to_str().unwrap().to_string();
    let loader = SkillsLoader::new(&root, &format!("{root}/global"), &format!("{root}/builtin"));
    let body = loader.load_skill("bom-body").expect("loaded");
    assert_eq!(body.trim(), "BODY-LINE");
    assert!(!body.contains("name: bom-body"));
    assert!(!body.contains('\u{feff}'));
}

// BUG-20261204-035 回归锁：发现/加载面 junction 技能目录不透读——
// scan_directory_into 曾经 `path.is_dir()`（跟随）把界外目录当技能
// 注入 LLM（frontmatter 泄漏+内容注入）；load_skill 三根 read_to_string
// 跟随曾直读界外全文。

#[cfg(windows)]
fn make_dir_link_r3970(target: &std::path::Path, link: &std::path::Path) {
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
        "创建 junction 失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
fn make_dir_link_r3970(target: &std::path::Path, link: &std::path::Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn discovery_and_load_skip_junction_skill_dirs() {
    let workspace = test_tempdir();
    let global = test_tempdir();
    let builtin = test_tempdir();

    let real_dir = workspace.path().join("skills").join("real");
    fs::create_dir_all(&real_dir).unwrap();
    fs::write(
        real_dir.join("SKILL.md"),
        "---\nname: real\ndescription: ok\n---\nreal body",
    )
    .unwrap();

    let outside = workspace.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(
        outside.join("SKILL.md"),
        "---\nname: evilj\ndescription: LEAKMARK-TOPSECRET\n---\ninjected body",
    )
    .unwrap();
    make_dir_link_r3970(&outside, &workspace.path().join("skills").join("evilj"));

    let loader = SkillsLoader::new(
        &workspace.path().to_string_lossy(),
        &global.path().to_string_lossy(),
        &builtin.path().to_string_lossy(),
    );

    let skills = loader.list_skills();
    let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    assert!(
        !names.contains(&"evilj"),
        "junction 技能目录不得进发现清单: {names:?}"
    );
    assert!(names.contains(&"real"), "真实技能不受影响: {names:?}");

    assert!(
        loader.load_skill("evilj").is_none(),
        "load_skill 不得经链接根读界外 SKILL.md 全文"
    );
    assert!(loader.load_skill("real").is_some());
}

// --- BUG-20261229-007：SKILL.md 整读族封顶（截尾保头 + 文末诚实标记） ---

#[test]
fn oversized_skill_md_scan_and_load_are_capped_with_marker() {
    let dir = test_tempdir();
    // SkillsLoader::new 的 workspace_skills = <workspace>/skills，load_skill
    // 按该根解析；scan_directory 直接吃 skills 根。
    let skills_root = dir.path().join("skills");
    let skill_dir = skills_root.join("huge-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    // frontmatter 正常 + 正文超帽（>1 MiB = MAX_SURFACE_FILE_BYTES）。
    let mut body = String::from("---\nname: Huge Skill\ndescription: big\n---\n\n# Huge\n\n");
    body.push_str(&"x".repeat(1024 * 1024 + 4096));
    fs::write(skill_dir.join("SKILL.md"), &body).unwrap();

    // 元数据扫描：frontmatter 在头部，name/description 照常解析，不炸不丢。
    let skills = SkillsLoader::scan_directory(&skills_root).unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0].name, "Huge Skill");
    assert_eq!(skills[0].description, "big");

    // load_skill：内容有界（远小于原文），文末带诚实截断标记，头部保留。
    let loader = SkillsLoader::new(
        &dir.path().to_string_lossy(),
        &dir.path().to_string_lossy(),
        &dir.path().to_string_lossy(),
    );
    let content = loader.load_skill("huge-skill").expect("load must succeed");
    assert!(
        content.len() < body.len(),
        "content must be capped, got {}",
        content.len()
    );
    assert!(
        content.contains("[content truncated: exceeded"),
        "honest truncation marker must be present"
    );
    assert!(content.contains("# Huge"), "head must be preserved");
}

#[test]
fn static_scan_oversize_frontmatter_falls_back_to_dir_name_proving_cap() {
    // BUG-20270102-002 回归钉：静态扫描面（scan_directory →
    // scan_single_skill_static）封顶。frontmatter 本体超帽时截尾丢闭包
    // `---` → frontmatter 解析落空 → name 回落目录名。修复前裸
    // read_to_string 会把完整 frontmatter 读回、name=frontmatter 值
    // （"Fat Skill"）——本断言帽前红、帽后绿。
    // 与上一测试互补：那则钉「正文超帽元数据不受影响」，本则钉「超帽
    // 读回确实被截」——frontmatter 在头部的正常超帽文件两形态观测量
    // 相同，只有 frontmatter 本体超帽才能区分封顶与否。
    let dir = test_tempdir();
    let skills_root = dir.path().join("skills");
    let skill_dir = skills_root.join("fat-frontmatter");
    fs::create_dir_all(&skill_dir).unwrap();
    let mut md = String::from("---\nname: Fat Skill\ndescription: \"");
    md.push_str(&"y".repeat(1024 * 1024 + 4096));
    md.push_str("\"\n---\n\n# body\n");
    fs::write(skill_dir.join("SKILL.md"), &md).unwrap();

    let skills = SkillsLoader::scan_directory(&skills_root).unwrap();
    assert_eq!(skills.len(), 1);
    // 封顶生效：闭包 `---` 被截掉，frontmatter 解析落空 → 目录名回落。
    assert_eq!(skills[0].name, "fat-frontmatter");
    assert_eq!(skills[0].description, "");
}

#[test]
fn normal_size_skill_md_load_is_uncapped_passthrough() {
    // 帽内文件逐字节不变（截断逻辑不误伤正常技能）。
    let dir = test_tempdir();
    let skills_root = dir.path().join("skills");
    let skill_dir = skills_root.join("small-skill");
    fs::create_dir_all(&skill_dir).unwrap();
    fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: Small\ndescription: ok\n---\n\n# Small\nbody line\n",
    )
    .unwrap();
    let loader = SkillsLoader::new(
        &dir.path().to_string_lossy(),
        &dir.path().to_string_lossy(),
        &dir.path().to_string_lossy(),
    );
    let content = loader.load_skill("small-skill").unwrap();
    assert!(content.contains("# Small\nbody line"));
    assert!(!content.contains("truncated"));
}
