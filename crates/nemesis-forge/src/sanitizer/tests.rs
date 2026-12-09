use super::*;
use nemesis_types::forge::Experience;

#[test]
fn test_sanitize_api_key() {
    let sanitizer = Sanitizer::new();
    let input = r#"config: api_key="sk-abc123def456ghi789jkl012mno345""#;
    let result = sanitizer.sanitize(input);
    assert!(result.contains("[REDACTED]"));
    assert!(!result.contains("sk-abc123"));
}

#[test]
fn test_sanitize_private_ip() {
    // Private IPs should NOT be redacted — they are preserved by clean_public_ips.
    // Only public IPs get replaced with [IP].
    let sanitizer = Sanitizer::new();
    let input = "Server running on 192.168.1.100 and 10.0.0.1";
    let result = sanitizer.sanitize(input);
    assert!(result.contains("192.168.1.100"));
    assert!(result.contains("10.0.0.1"));
}

#[test]
fn test_sanitize_experience() {
    let sanitizer = Sanitizer::new();
    let mut exp = Experience {
        id: "exp-1".into(),
        tool_name: "file_read".into(),
        input_summary: "Read C:\\Users\\secret\\data.txt".into(),
        output_summary: "Connected to 192.168.1.50".into(),
        success: true,
        duration_ms: 100,
        timestamp: "2026-04-29T00:00:00Z".into(),
        session_key: "sess-abc".into(),
    };
    sanitizer.sanitize_experience(&mut exp);
    assert!(exp.input_summary.contains("[REDACTED]"));
    // Private IP should be preserved (not [REDACTED])
    assert!(exp.output_summary.contains("192.168.1.50"));
}

#[test]
fn test_detect_sensitive() {
    let sanitizer = Sanitizer::new();
    // Private IPs are no longer detected as sensitive by patterns
    assert_eq!(sanitizer.detect_sensitive("server at 10.0.0.1"), None);
    // But API keys are still detected
    assert_eq!(
        sanitizer.detect_sensitive("api_key=sk-1234567890abcdefghijklmnop"),
        Some("api_key")
    );
    assert_eq!(sanitizer.detect_sensitive("hello world"), None);
}

// --- Path sanitization tests ---

#[test]
fn test_clean_paths_workspace() {
    let sanitizer = Sanitizer::with_workspace("C:\\Projects\\mybot");
    let result = sanitizer.clean_paths("Reading C:\\Projects\\mybot\\config.json");
    assert!(result.contains("[WORKSPACE]"));
    assert!(!result.contains("C:\\Projects\\mybot"));
}

#[test]
fn test_clean_paths_home_unix() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.clean_paths("File at /home/alice/secret.txt was read");
    assert!(result.contains("~/"));
    assert!(!result.contains("/home/alice/"));
}

#[test]
fn test_clean_paths_general_windows() {
    let sanitizer = Sanitizer::new();
    // Without a home dir set, general C:\ paths still get cleaned
    let result = sanitizer.clean_paths("Path is C:\\Windows\\System32");
    assert!(result.contains("/Windows"));
}

// --- Public IP tests ---

#[test]
fn test_clean_public_ips_replaces_public() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.clean_public_ips("Connected to 8.8.8.8 for DNS");
    assert!(result.contains("[IP]"));
    assert!(!result.contains("8.8.8.8"));
}

#[test]
fn test_clean_public_ips_preserves_private() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.clean_public_ips("Local 192.168.1.1 and 10.0.0.1");
    assert!(result.contains("192.168.1.1"));
    assert!(result.contains("10.0.0.1"));
    assert!(!result.contains("[IP]"));
}

#[test]
fn test_clean_public_ips_preserves_loopback() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.clean_public_ips("Server at 127.0.0.1");
    assert!(result.contains("127.0.0.1"));
    assert!(!result.contains("[IP]"));
}

#[test]
fn test_clean_public_ips_preserves_class_b() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.clean_public_ips("Gateway 172.16.0.1");
    assert!(result.contains("172.16.0.1"));
    assert!(!result.contains("[IP]"));
}

#[test]
fn test_clean_public_ips_replaces_non_private_172() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.clean_public_ips("Host at 172.32.0.1");
    assert!(result.contains("[IP]"));
    assert!(!result.contains("172.32.0.1"));
}

// --- is_private_ip unit tests ---

#[test]
fn test_is_private_ip() {
    assert!(is_private_ip("127.0.0.1"));
    assert!(is_private_ip("10.0.0.1"));
    assert!(is_private_ip("10.255.255.255"));
    assert!(is_private_ip("192.168.0.1"));
    assert!(is_private_ip("192.168.1.100"));
    assert!(is_private_ip("172.16.0.1"));
    assert!(is_private_ip("172.31.255.255"));
    assert!(!is_private_ip("8.8.8.8"));
    assert!(!is_private_ip("1.1.1.1"));
    assert!(!is_private_ip("172.15.0.1"));
    assert!(!is_private_ip("172.32.0.1"));
    assert!(!is_private_ip("192.169.0.1"));
}

#[test]
fn test_sanitize_default_creates_sanitizer() {
    let sanitizer = Sanitizer::default();
    let result = sanitizer.sanitize("hello world");
    assert_eq!(result, "hello world");
}

#[test]
fn test_sanitize_aws_key() {
    let sanitizer = Sanitizer::new();
    let input = "Access key: AKIANCDC6VFQTFGRMBKW";
    let result = sanitizer.sanitize(input);
    assert!(result.contains("[REDACTED]"));
    assert!(!result.contains("AKIANCDC6VFQTFGRMBKW"));
}

#[test]
fn test_sanitize_hex_secret() {
    let sanitizer = Sanitizer::new();
    let input = "Hash: a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4";
    let result = sanitizer.sanitize(input);
    assert!(result.contains("[REDACTED]"));
}

#[test]
fn test_sanitize_email() {
    let sanitizer = Sanitizer::new();
    let input = "Contact: admin@example.com for help";
    let result = sanitizer.sanitize(input);
    assert!(result.contains("[REDACTED]"));
    assert!(!result.contains("admin@example.com"));
}

#[test]
fn test_sanitize_bearer_token() {
    let sanitizer = Sanitizer::new();
    let input = r#"token: "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9abcdefghij""#;
    let result = sanitizer.sanitize(input);
    assert!(result.contains("[REDACTED]"));
}

// BUG-20261123-019 回归锁：RFC 6750 标准形态 `Authorization: Bearer <jwt>`——
// 旧正则要求 keyword 与值之间必有 [:=]，空格分隔的 Bearer 头整体不匹配
// （既有 bearer 测试要么走 token: 键值对、要么 token 是纯 hex 被
// RE_HEX_SECRET 误绿救场；JWT 非 hex 无人救）。Forge 经验跨集群共享前
// 这是最常见的 HTTP 凭据形态，漏洗 = 泄漏面。
#[test]
fn test_sanitize_bearer_header_form() {
    let sanitizer = Sanitizer::new();
    // 标准 Authorization 头（JWT = base64url 含 - _ .，非纯 hex）
    let input = r#"header "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.AbC-dEf_123""#;
    let result = sanitizer.sanitize(input);
    assert!(
        result.contains("[REDACTED]"),
        "Bearer 头形态必须被清洗: {result}"
    );
    assert!(
        !result.contains("eyJhbGciOiJIUzI1NiJ9"),
        "JWT 原文不得残留: {result}"
    );
    // 小写 bearer + 空格分隔（无 [:=]；含大写与 g-n 字母，hex 模式救不了）
    let result2 = sanitizer.sanitize("response: bearer ZZZZ-aaaa-9999-8888-7777-6666-5555");
    assert!(
        result2.contains("[REDACTED]"),
        "小写 bearer 空格形态必须被清洗: {result2}"
    );
    // 键值对旧形态不受影响（回归护栏）
    let result3 = sanitizer.sanitize(r#"token: "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9abcdefghij""#);
    assert!(result3.contains("[REDACTED]"));
}

// BUG-20261209-033 回归锁：JSON 引号形态 `"api_key": "sk-…"` 必须命中——
// tool args 摘要的原生形态是原始 JSON，keyword 与值之间隔着 JSON 引号，
// 旧正则 keyword 后必须紧跟 [:=]，该形态整体漏匹配。
#[test]
fn test_sanitize_json_quoted_key_value_form() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.sanitize(r#"{"api_key": "sk-abcdefghijklmnopqrstuvwxyz012345"}"#);
    assert!(
        result.contains("[REDACTED]"),
        "JSON quoted key-value form must be redacted: {result}"
    );
    assert!(
        !result.contains("sk-abcdefghijklmnopqrstuvwxyz"),
        "secret leaked: {result}"
    );
    // 单引号（Python dict 形态）同族命中
    let result2 = sanitizer.sanitize("{'token': 'abcdefghij0123456789ABCDE'}");
    assert!(
        result2.contains("[REDACTED]"),
        "single-quoted form must be redacted: {result2}"
    );
}

#[test]
fn test_sanitize_localhost() {
    // Localhost is no longer a pattern (matching Go behavior).
    // It's a private/loopback IP and should be preserved.
    let sanitizer = Sanitizer::new();
    let input = "Connect to localhost:8080 or 127.0.0.1:3000";
    let result = sanitizer.sanitize(input);
    assert!(result.contains("localhost"));
    assert!(result.contains("127.0.0.1"));
}

#[test]
fn test_sanitize_no_sensitive_data() {
    let sanitizer = Sanitizer::new();
    let input = "This is a normal message with no sensitive data.";
    let result = sanitizer.sanitize(input);
    assert_eq!(result, "This is a normal message with no sensitive data.");
}

#[test]
fn test_is_private_ip_invalid() {
    assert!(!is_private_ip(""));
    assert!(!is_private_ip("not.an.ip"));
    assert!(!is_private_ip("1.2.3"));
    assert!(!is_private_ip("256.0.0.1"));
}

#[test]
fn test_clean_paths_workspace_forward_slash() {
    let sanitizer = Sanitizer::with_workspace("/home/user/workspace");
    let result = sanitizer.clean_paths("File at /home/user/workspace/config.json");
    assert!(result.contains("[WORKSPACE]"));
}

#[test]
fn test_clean_paths_workspace_backslash() {
    let sanitizer = Sanitizer::with_workspace("C:\\Users\\test\\ws");
    let result = sanitizer.clean_paths("Reading C:\\Users\\test\\ws\\data.txt");
    assert!(result.contains("[WORKSPACE]"));
}

#[test]
fn test_detect_sensitive_various() {
    let sanitizer = Sanitizer::new();
    assert!(
        sanitizer
            .detect_sensitive("api_key=sk-1234567890abcdefghijklmnop")
            .is_some()
    );
    assert!(sanitizer.detect_sensitive("user@email.com").is_some());
    assert!(sanitizer.detect_sensitive("hello world").is_none());
}

#[test]
fn test_sanitize_experience_full() {
    let sanitizer = Sanitizer::new();
    let mut exp = Experience {
        id: "exp-test".into(),
        tool_name: "tool".into(),
        input_summary: "api_key=sk-1234567890abcdefghijklmnop".into(),
        output_summary: "result".into(),
        success: true,
        duration_ms: 50,
        timestamp: "2026-01-01T00:00:00Z".into(),
        session_key: "session-abc".into(),
    };
    sanitizer.sanitize_experience(&mut exp);
    assert!(exp.input_summary.contains("[REDACTED]"));
    // tool_name and other fields should remain unchanged
    assert_eq!(exp.tool_name, "tool");
}

#[test]
fn test_clean_public_ips_multiple() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.clean_public_ips("IPs: 8.8.8.8, 1.1.1.1, 192.168.1.1, 10.0.0.1");
    assert!(result.contains("[IP]"));
    assert!(result.contains("192.168.1.1"));
    assert!(result.contains("10.0.0.1"));
    assert!(!result.contains("8.8.8.8"));
    assert!(!result.contains("1.1.1.1"));
}

// --- Additional sanitizer tests ---

#[test]
fn test_sanitize_openai_key_various_formats() {
    let sanitizer = Sanitizer::new();
    // Format that matches the API key regex: api_key=<long value>
    let result1 = sanitizer.sanitize("api_key: sk-proj-abcdef1234567890abcdefghij");
    assert!(result1.contains("[REDACTED]"));
    // Token format with colon
    let result2 = sanitizer.sanitize("token: abcdefghijklmnopqrstuvwx1234567890yz");
    assert!(result2.contains("[REDACTED]"));
}

#[test]
fn test_sanitize_github_token() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.sanitize("token: ghp_1234567890abcdefghijklmnopqrstuv");
    assert!(result.contains("[REDACTED]"));
}

#[test]
fn test_sanitize_generic_api_key_patterns() {
    let sanitizer = Sanitizer::new();
    // api_key= format
    let result1 = sanitizer.sanitize("api_key=ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789");
    assert!(result1.contains("[REDACTED]"));
    // Bearer format
    let result2 = sanitizer.sanitize("Bearer abcdef1234567890abcdef1234567890");
    assert!(result2.contains("[REDACTED]"));
}

#[test]
fn test_sanitize_multiple_secrets_in_one_string() {
    let sanitizer = Sanitizer::new();
    let input = "api_key=sk-1234567890abcdefghijklmnop and email=user@domain.com";
    let result = sanitizer.sanitize(input);
    assert!(result.contains("[REDACTED]"));
    assert!(!result.contains("sk-1234567890"));
    assert!(!result.contains("user@domain.com"));
}

#[test]
fn test_sanitize_preserves_structure() {
    let sanitizer = Sanitizer::new();
    let input = "Config: api_key=sk-1234567890abcdefghijklmnop, host=example.com";
    let result = sanitizer.sanitize(input);
    // Should still have config structure
    assert!(result.contains("Config:"));
    assert!(result.contains("host=example.com"));
}

#[test]
fn test_sanitize_empty_string() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.sanitize("");
    assert!(result.is_empty());
}

#[test]
fn test_sanitize_no_false_positives_short_strings() {
    let sanitizer = Sanitizer::new();
    let input = "The quick brown fox jumps over the lazy dog.";
    let result = sanitizer.sanitize(input);
    assert_eq!(result, input);
}

#[test]
fn test_is_private_ip_private_ranges() {
    assert!(is_private_ip("10.0.0.1"));
    assert!(is_private_ip("10.255.255.255"));
    assert!(is_private_ip("172.16.0.1"));
    assert!(is_private_ip("172.31.255.255"));
    assert!(is_private_ip("192.168.0.1"));
    assert!(is_private_ip("192.168.255.255"));
    assert!(is_private_ip("127.0.0.1"));
    assert!(is_private_ip("127.255.255.255"));
}

#[test]
fn test_is_private_ip_public_addresses() {
    assert!(!is_private_ip("8.8.8.8"));
    assert!(!is_private_ip("1.1.1.1"));
    assert!(!is_private_ip("203.0.113.1"));
    assert!(!is_private_ip("172.15.0.1")); // Just below 172.16 range
    assert!(!is_private_ip("172.32.0.1")); // Just above 172.31 range
}

#[test]
fn test_clean_paths_no_workspace() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.clean_paths("Reading /etc/config.json");
    // Without workspace, should return as-is (no workspace replacement)
    assert_eq!(result, "Reading /etc/config.json");
}

#[test]
fn test_clean_paths_multiple_workspace_refs() {
    let sanitizer = Sanitizer::with_workspace("/home/user/ws");
    let result = sanitizer
        .clean_paths("Read /home/user/ws/a.txt and /home/user/ws/b.txt and /home/user/ws/c.txt");
    assert!(result.contains("[WORKSPACE]"));
    assert!(!result.contains("/home/user/ws/"));
}

#[test]
fn test_clean_public_ips_no_public_ips() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.clean_public_ips("Only private: 192.168.1.1, 10.0.0.1, 127.0.0.1");
    assert_eq!(result, "Only private: 192.168.1.1, 10.0.0.1, 127.0.0.1");
}

#[test]
fn test_clean_public_ips_empty_string() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.clean_public_ips("");
    assert!(result.is_empty());
}

#[test]
fn test_detect_sensitive_none_for_plain_text() {
    let sanitizer = Sanitizer::new();
    assert!(
        sanitizer
            .detect_sensitive("just some normal text")
            .is_none()
    );
    assert!(sanitizer.detect_sensitive("").is_none());
    assert!(sanitizer.detect_sensitive("12345").is_none());
}

#[test]
fn test_detect_sensitive_api_key_patterns() {
    let sanitizer = Sanitizer::new();
    assert!(
        sanitizer
            .detect_sensitive("api_key=ABCDEFGHIJKLMNOPQRSTUVWXYZ012345")
            .is_some()
    );
    // Use "secret=" which matches the regex pattern (secret\s*[:=])
    assert!(
        sanitizer
            .detect_sensitive("secret=abc123def456ghi789jkl012mno345pqr678")
            .is_some()
    );
}

#[test]
fn test_detect_sensitive_email_patterns() {
    let sanitizer = Sanitizer::new();
    assert!(sanitizer.detect_sensitive("test@example.com").is_some());
    assert!(sanitizer.detect_sensitive("user.name@domain.org").is_some());
}

#[test]
fn test_sanitize_experience_preserves_non_sensitive_fields() {
    let sanitizer = Sanitizer::new();
    let mut exp = Experience {
        id: "exp-clean".into(),
        tool_name: "file_read".into(),
        input_summary: "clean input".into(),
        output_summary: "clean output".into(),
        success: true,
        duration_ms: 100,
        timestamp: "2026-01-01T00:00:00Z".into(),
        session_key: "session-123".into(),
    };
    sanitizer.sanitize_experience(&mut exp);
    assert_eq!(exp.id, "exp-clean");
    assert_eq!(exp.tool_name, "file_read");
    assert_eq!(exp.input_summary, "clean input");
    assert_eq!(exp.output_summary, "clean output");
    assert!(exp.success);
    assert_eq!(exp.duration_ms, 100);
}

#[test]
fn test_sanitize_experience_cleans_output_summary() {
    let sanitizer = Sanitizer::new();
    let mut exp = Experience {
        id: "exp-dirty".into(),
        tool_name: "exec".into(),
        input_summary: "clean input".into(),
        output_summary: "result: api_key=sk-1234567890abcdefghijklmnop".into(),
        success: true,
        duration_ms: 50,
        timestamp: "2026-01-01T00:00:00Z".into(),
        session_key: "session-456".into(),
    };
    sanitizer.sanitize_experience(&mut exp);
    assert!(exp.output_summary.contains("[REDACTED]"));
    assert!(!exp.output_summary.contains("sk-1234567890"));
}

#[test]
fn test_sanitize_combined_workspace_and_secrets() {
    let sanitizer = Sanitizer::with_workspace("/home/user/project");
    let input = "api_key=sk-1234567890abcdefghijklmnop at /home/user/project/config.json";
    let result = sanitizer.sanitize(input);
    assert!(result.contains("[REDACTED]"));
    // workspace cleaning is separate from sanitize, which only does secrets
}

#[test]
fn test_sanitize_aws_key_variant() {
    let sanitizer = Sanitizer::new();
    let result = sanitizer.sanitize("key: AKIA1234567890ABCDEF");
    assert!(result.contains("[REDACTED]"));
}

#[test]
fn test_sanitize_experience_both_fields_dirty() {
    let sanitizer = Sanitizer::new();
    let mut exp = Experience {
        id: "exp-both".into(),
        tool_name: "network".into(),
        input_summary: "url with admin@secret.com".into(),
        output_summary: "response has api_key=sk-1234567890abcdefghijklmnopqrst".into(),
        success: false,
        duration_ms: 999,
        timestamp: "2026-03-15T12:00:00Z".into(),
        session_key: "sess-dirty".into(),
    };
    sanitizer.sanitize_experience(&mut exp);
    assert!(exp.input_summary.contains("[REDACTED]"));
    assert!(exp.output_summary.contains("[REDACTED]"));
    assert!(!exp.success);
    assert_eq!(exp.duration_ms, 999);
}

#[test]
fn test_clean_paths_home_separator_variants() {
    // The home-dir redaction handles the swapped-separator spellings of the
    // detected home directory (forward-slash and backslash variants).
    let sanitizer = Sanitizer::new();
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
        .filter(|h| !h.is_empty());

    if let Some(home) = home {
        let normalized = home.replace('\\', "/");
        let backslash = home.replace('/', "\\");
        let content = format!("a:{}:x b:{}:y", normalized, backslash);
        let cleaned = sanitizer.clean_paths(&content);
        assert!(
            !cleaned.contains(&normalized),
            "normalized home variant should be redacted, got: {}",
            cleaned
        );
        assert!(
            !cleaned.contains(&backslash),
            "backslash home variant should be redacted, got: {}",
            cleaned
        );
        assert!(cleaned.contains("[HOME]"));
    }
    // If no home dir is detected the call must still complete without panic.
}

// --- coverage additions (quality-hardening goal 冲刺) ---

#[test]
fn test_s8_clean_paths_without_workspace_config() {
    // Sanitizer::new() leaves workspace_dir as None → the `if let Some(ref ws)`
    // fall-through region in clean_paths must execute.
    let s = Sanitizer::new();
    let out = s.clean_paths("no workspace markers in this text");
    assert_eq!(out, "no workspace markers in this text");
}

#[test]
fn test_s8_is_private_ip_172_boundaries() {
    // 172.16-31.x.x is the private class-B range; the 172 branch with a
    // parseable but out-of-range second octet must fall through to false.
    assert!(!is_private_ip("172.15.0.1"));
    assert!(!is_private_ip("172.32.0.1"));
    assert!(is_private_ip("172.16.0.1"));
    assert!(is_private_ip("172.31.255.255"));
}

#[test]
fn test_s8_is_private_ip_172_non_numeric_octet() {
    // Second octet not a number → the `if let Ok(second)` fall-through
    // region (parse failure) must be taken and return false.
    assert!(!is_private_ip("172.x.0.1"));
    assert!(!is_private_ip("172..0.1"));
}
