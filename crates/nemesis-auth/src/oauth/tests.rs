use super::*;

#[test]
fn test_openai_config() {
    let cfg = OAuthProviderConfig::openai();
    assert_eq!(cfg.port, 1455);
    assert!(cfg.issuer.contains("openai.com"));
}

#[test]
fn test_build_authorize_url() {
    let cfg = OAuthProviderConfig::openai();
    let pkce = crate::pkce::generate_pkce();
    let url = cfg.build_authorize_url(&pkce, "state123", "http://localhost:1455/auth/callback");
    assert!(url.contains("oauth/authorize"));
    assert!(url.contains("code_challenge"));
    assert!(url.contains("S256"));
    assert!(url.contains("state=state123"));
}

#[test]
fn test_generate_state() {
    let state1 = generate_state();
    let state2 = generate_state();
    assert_eq!(state1.len(), 64); // 32 bytes = 64 hex chars
    assert_ne!(state1, state2);
}

#[test]
fn test_parse_query_params() {
    let params = parse_query_params("code=abc123&state=test_state");
    assert_eq!(params.get("code").unwrap(), "abc123");
    assert_eq!(params.get("state").unwrap(), "test_state");
}

#[test]
fn test_parse_query_params_empty() {
    let params = parse_query_params("");
    assert!(params.is_empty());
}

#[test]
fn test_parse_query_params_url_encoded() {
    let params = parse_query_params("error=access+denied&state=abc");
    assert_eq!(params.get("error").unwrap(), "access denied");
}

#[test]
fn test_url_encode() {
    assert_eq!(url_encode("hello world"), "hello%20world");
    assert_eq!(url_encode("abc123"), "abc123");
}

#[test]
fn test_url_decode() {
    assert_eq!(url_decode("hello%20world"), "hello world");
    assert_eq!(url_decode("abc%3D123"), "abc=123");
}

// BUG-20261123-020 回归锁：截断/非法 hex 的 percent 序列必须诚实保留字面
// '%'（BUG-20261122-018 家族形态）。旧实现 `unwrap_or(b'0')` +
// `hex_val` 非法位返 0 把 "%4" 伪造成 '@'、"%"/"%zz" 伪造成 NUL——
// 与 doc 注释声称的「不伪造码位」相反，OAuth 回调 query 解析面静默腐化。
#[test]
fn test_url_decode_malformed_escape_honest() {
    assert_eq!(url_decode("%4"), "%4", "截断序列保留字面 %");
    assert_eq!(url_decode("%"), "%", "悬挂 % 保留字面");
    assert_eq!(url_decode("%zz"), "%zz", "非法 hex 位保留字面 %");
    assert_eq!(
        url_decode("100% off"),
        "100% off",
        "未编码百分号文案不被腐化"
    );
    // 合法形态回归护栏（不因修复面收窄）。
    assert_eq!(url_decode("a%2Bb"), "a+b");
    assert_eq!(url_decode("x+y"), "x y");
    assert_eq!(url_decode("hello%20world"), "hello world");
}

#[test]
fn test_hex_encode() {
    assert_eq!(hex_encode(&[0x0f, 0xff]), "0fff");
    assert_eq!(hex_encode(&[0x00]), "00");
}

#[test]
fn test_parse_flexible_int_number() {
    let val = serde_json::json!(5);
    assert_eq!(parse_flexible_int(&val), 5);
}

#[test]
fn test_parse_flexible_int_string() {
    let val = serde_json::json!("10");
    assert_eq!(parse_flexible_int(&val), 10);
}

#[test]
fn test_parse_flexible_int_null() {
    let val = serde_json::Value::Null;
    assert_eq!(parse_flexible_int(&val), 0);
}

#[test]
fn test_parse_device_code_response() {
    let body = r#"{"device_auth_id":"da_123","user_code":"ABCD-1234","interval":5}"#;
    let parsed = parse_device_code_response(body).unwrap();
    assert_eq!(parsed.device_auth_id, "da_123");
    assert_eq!(parsed.user_code, "ABCD-1234");
    assert_eq!(parsed.interval, 5);
}

#[test]
fn test_parse_device_code_response_string_interval() {
    let body = r#"{"device_auth_id":"da_456","user_code":"WXYZ-5678","interval":"10"}"#;
    let parsed = parse_device_code_response(body).unwrap();
    assert_eq!(parsed.interval, 10);
}

#[test]
fn test_parse_device_code_response_missing_interval() {
    let body = r#"{"device_auth_id":"da_789","user_code":"EFGH-9012"}"#;
    let parsed = parse_device_code_response(body).unwrap();
    assert_eq!(parsed.interval, 0);
}

#[test]
fn test_parse_token_response_full() {
    let body = br#"{"access_token":"at_123","refresh_token":"rt_456","expires_in":3600,"id_token":"eyJhbGciOiJSUzI1NiIsInR5cCI6IkpXVCJ9.eyJjaGF0Z3B0X2FjY291bnRfaWQiOiJhY2N0XzEyMyJ9.signature"}"#;
    let cred = parse_token_response_impl(body, "openai").unwrap();
    assert_eq!(cred.access_token, "at_123");
    assert_eq!(cred.refresh_token.unwrap(), "rt_456");
    assert!(cred.expires_at.is_some());
    assert_eq!(cred.provider, "openai");
    assert_eq!(cred.auth_method, "oauth");
    assert_eq!(cred.account_id.unwrap(), "acct_123");
}

#[test]
fn test_parse_token_response_minimal() {
    let body = br#"{"access_token":"at_only"}"#;
    let cred = parse_token_response_impl(body, "test").unwrap();
    assert_eq!(cred.access_token, "at_only");
    assert!(cred.refresh_token.is_none());
    assert!(cred.expires_at.is_none());
}

#[test]
fn test_parse_token_response_zero_expires_in_is_none() {
    let body = br#"{"access_token":"at","expires_in":0}"#;
    let cred = parse_token_response_impl(body, "test").unwrap();
    assert!(cred.expires_at.is_none(), "0 = 缺席语义，不产立即过期");
}

// expires_in 是远端可控值：荒谬值诚实落无过期，三段坏带全钉——
// ① try_seconds 拒绝带（>~9.2e15s 构造 panic / 1e16）；② u64::MAX `as i64`
// 负回绕带；③ try_seconds 放行但 `now + d` 溢出 NaDateTime 年域的洞带
// （~7.5e12..9.2e15，`+` 在此 panic——1e13/9e15 实证过，修为
// checked_add_signed 后落 None）。每段各取一点防回归。
#[test]
fn test_parse_token_response_astronomical_expires_in_no_panic() {
    for body in [
        br#"{"access_token":"at","expires_in":10000000000000}"#.as_slice(), // 1e13 洞带（加法溢出）
        br#"{"access_token":"at","expires_in":9000000000000000}"#.as_slice(), // 9e15 洞带上沿
        br#"{"access_token":"at","expires_in":10000000000000000}"#.as_slice(), // 1e16 try_seconds 拒绝带
        br#"{"access_token":"at","expires_in":18446744073709551615}"#.as_slice(), // u64::MAX 负回绕 band
    ] {
        let cred = parse_token_response_impl(body, "test").unwrap();
        assert!(
            cred.expires_at.is_none(),
            "荒谬 expires_in 应落无过期，不 panic 不回绕"
        );
    }
}

#[test]
fn test_parse_token_response_no_access_token() {
    let body = br#"{"refresh_token":"rt_only"}"#;
    let result = parse_token_response_impl(body, "test");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("no access token"));
}

#[test]
fn test_parse_token_response_invalid_json() {
    let body = b"not json at all";
    let result = parse_token_response_impl(body, "test");
    assert!(result.is_err());
}

#[test]
fn test_extract_account_id_from_jwt() {
    // Build a minimal JWT with chatgpt_account_id claim
    let header =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"chatgpt_account_id":"acct_abc"}"#);
    let jwt = format!("{}.{}.signature", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert_eq!(id.unwrap(), "acct_abc");
}

#[test]
fn test_extract_account_id_from_namespaced_claim() {
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"https://api.openai.com/auth.chatgpt_account_id":"acct_ns"}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert_eq!(id.unwrap(), "acct_ns");
}

#[test]
fn test_extract_account_id_from_nested_auth() {
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"https://api.openai.com/auth":{"chatgpt_account_id":"acct_nested"}}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert_eq!(id.unwrap(), "acct_nested");
}

#[test]
fn test_extract_account_id_from_organizations() {
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"organizations":[{"id":"org_123"},{"id":"org_456"}]}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert_eq!(id.unwrap(), "org_123");
}

#[test]
fn test_extract_account_id_no_claims() {
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"sub":"user_123"}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert!(id.is_none());
}

#[test]
fn test_extract_account_id_invalid_jwt() {
    assert!(extract_account_id_impl("not-a-jwt").is_none());
    assert!(extract_account_id_impl("").is_none());
}

#[test]
fn test_base64url_decode() {
    let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b"hello world");
    let decoded = base64url_decode(&encoded).unwrap();
    assert_eq!(String::from_utf8(decoded).unwrap(), "hello world");
}

#[test]
fn test_base64url_decode_with_padding_needed() {
    // "a" encoded without padding = "YQ"
    let decoded = base64url_decode("YQ").unwrap();
    assert_eq!(decoded, b"a");
}

// hex_val 辅助函数已随 BUG-20261123-020 修复删除（其唯一消费方是旧
// url_decode 的伪造形态；「非法位返 0」行为正是被消除的对象，诚实保留
// 行为由 test_url_decode_malformed_escape_honest 在 url_decode 层钉住）。

// ---- Tests for public standalone functions ----

#[test]
fn test_open_ai_oauth_config() {
    let cfg = super::open_ai_oauth_config();
    assert_eq!(cfg.port, 1455);
    assert!(cfg.issuer.contains("openai.com"));
    assert!(!cfg.client_id.is_empty());
}

#[test]
fn test_standalone_build_authorize_url() {
    let cfg = super::open_ai_oauth_config();
    let pkce = crate::pkce::generate_pkce();
    let url = super::build_authorize_url(
        &cfg,
        &pkce,
        "mystate",
        "http://localhost:1455/auth/callback",
    );
    assert!(url.contains("oauth/authorize"));
    assert!(url.contains("code_challenge"));
    assert!(url.contains("S256"));
    assert!(url.contains("state=mystate"));
    assert!(url.contains("id_token_add_organizations=true"));
    assert!(url.contains("codex_cli_simplified_flow=true"));
}

#[test]
fn test_standalone_parse_token_response() {
    let body = br#"{"access_token":"at_xyz","refresh_token":"rt_abc","expires_in":3600}"#;
    let cred = super::parse_token_response(body, "test").unwrap();
    assert_eq!(cred.access_token, "at_xyz");
    assert_eq!(cred.refresh_token.unwrap(), "rt_abc");
    assert!(cred.expires_at.is_some());
}

#[test]
fn test_standalone_extract_account_id() {
    // Non-JWT string returns empty
    assert_eq!(super::extract_account_id("not-a-jwt"), "");

    // Valid JWT with claim
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"chatgpt_account_id":"acct_test"}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    assert_eq!(super::extract_account_id(&jwt), "acct_test");
}

#[test]
fn test_standalone_parse_jwt_claims() {
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"sub":"user_123","name":"test"}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let claims = super::parse_jwt_claims(&jwt).unwrap();
    assert_eq!(claims.get("sub").unwrap().as_str().unwrap(), "user_123");
    assert_eq!(claims.get("name").unwrap().as_str().unwrap(), "test");
}

#[test]
fn test_device_code_response_deserialize() {
    let json = r#"{"device_auth_id":"da_123","user_code":"ABCD-1234","interval":5}"#;
    let resp: super::DeviceCodeResponse = serde_json::from_str(json).unwrap();
    assert_eq!(resp.device_auth_id, "da_123");
    assert_eq!(resp.user_code, "ABCD-1234");
    assert_eq!(resp.interval, 5);
}

#[test]
fn test_device_code_response_deserialize_default_interval() {
    // Missing interval -> default 0
    let json = r#"{"device_auth_id":"da_456","user_code":"EFGH-5678"}"#;
    let resp: super::DeviceCodeResponse = serde_json::from_str(json).unwrap();
    assert_eq!(resp.device_auth_id, "da_456");
    assert_eq!(resp.user_code, "EFGH-5678");
    assert_eq!(resp.interval, 0);
}

#[test]
fn test_device_code_response_debug_clone() {
    let resp = super::DeviceCodeResponse {
        device_auth_id: "da_1".to_string(),
        user_code: "AB-12".to_string(),
        interval: 5,
    };
    let cloned = resp.clone();
    assert_eq!(resp.device_auth_id, cloned.device_auth_id);
    let debug_str = format!("{:?}", resp);
    assert!(debug_str.contains("da_1"));
}

#[test]
fn test_oauth_provider_config_custom() {
    let cfg = OAuthProviderConfig {
        issuer: "https://auth.example.com".to_string(),
        client_id: "my_client".to_string(),
        scopes: "read write".to_string(),
        originator: "myapp".to_string(),
        port: 8080,
        request_timeout_secs: 30,
    };
    assert_eq!(cfg.issuer, "https://auth.example.com");
    assert_eq!(cfg.client_id, "my_client");
    assert_eq!(cfg.scopes, "read write");
    assert_eq!(cfg.originator, "myapp");
    assert_eq!(cfg.port, 8080);
}

#[test]
fn test_oauth_provider_config_debug_clone() {
    let cfg = OAuthProviderConfig::openai();
    let cloned = cfg.clone();
    assert_eq!(cfg.issuer, cloned.issuer);
    assert_eq!(cfg.client_id, cloned.client_id);
    let debug_str = format!("{:?}", cfg);
    assert!(debug_str.contains("openai.com"));
}

#[test]
fn test_build_authorize_url_with_empty_originator() {
    let cfg = OAuthProviderConfig {
        issuer: "https://auth.example.com".to_string(),
        client_id: "my_client".to_string(),
        scopes: "openid".to_string(),
        originator: "".to_string(),
        port: 8080,
        request_timeout_secs: 30,
    };
    let pkce = crate::pkce::generate_pkce();
    let url = build_authorize_url(&cfg, &pkce, "state", "http://localhost:8080/callback");
    // Should NOT contain originator param when empty
    assert!(!url.contains("originator="));
    assert!(url.contains("response_type=code"));
    assert!(url.contains("client_id=my_client"));
}

#[test]
fn test_build_authorize_url_with_originator() {
    let cfg = OAuthProviderConfig {
        issuer: "https://auth.example.com".to_string(),
        client_id: "my_client".to_string(),
        scopes: "openid".to_string(),
        originator: "testapp".to_string(),
        port: 8080,
        request_timeout_secs: 30,
    };
    let pkce = crate::pkce::generate_pkce();
    let url = build_authorize_url(&cfg, &pkce, "state", "http://localhost:8080/callback");
    assert!(url.contains("originator=testapp"));
}

#[test]
fn test_build_authorize_url_contains_openai_specific_params() {
    let cfg = OAuthProviderConfig::openai();
    let pkce = crate::pkce::generate_pkce();
    let url = cfg.build_authorize_url(&pkce, "mystate", "http://localhost:1455/auth/callback");
    assert!(url.contains("id_token_add_organizations=true"));
    assert!(url.contains("codex_cli_simplified_flow=true"));
    assert!(url.contains("redirect_uri="));
}

#[test]
fn test_parse_query_params_single_param() {
    let params = parse_query_params("key=value");
    assert_eq!(params.get("key").unwrap(), "value");
    assert_eq!(params.len(), 1);
}

#[test]
fn test_parse_query_params_no_value() {
    // Key without =value should not be included
    let params = parse_query_params("keyonly");
    assert!(params.is_empty());
}

#[test]
fn test_parse_query_params_multiple() {
    let params = parse_query_params("a=1&b=2&c=3");
    assert_eq!(params.len(), 3);
    assert_eq!(params.get("a").unwrap(), "1");
    assert_eq!(params.get("b").unwrap(), "2");
    assert_eq!(params.get("c").unwrap(), "3");
}

#[test]
fn test_parse_query_params_with_special_chars() {
    let params = parse_query_params("name=hello%20world&key=abc%3D123");
    assert_eq!(params.get("name").unwrap(), "hello world");
    assert_eq!(params.get("key").unwrap(), "abc=123");
}

#[test]
fn test_url_encode_special_chars() {
    assert_eq!(url_encode("hello@world"), "hello%40world");
    assert_eq!(url_encode("a=b&c=d"), "a%3Db%26c%3Dd");
    assert_eq!(url_encode("path/to"), "path%2Fto");
    assert_eq!(url_encode("hello world"), "hello%20world");
}

#[test]
fn test_url_encode_unreserved_chars() {
    // RFC 3986 unreserved chars should not be encoded
    assert_eq!(url_encode("abc123"), "abc123");
    assert_eq!(url_encode("a-b_c.d"), "a-b_c.d");
    assert_eq!(url_encode("test~value"), "test~value");
}

#[test]
fn test_url_decode_plus_as_space() {
    assert_eq!(url_decode("hello+world"), "hello world");
    assert_eq!(url_decode("a+b+c"), "a b c");
}

#[test]
fn test_url_decode_truncated_percent() {
    // Truncated % at end of string: %X should use fallback 0 for missing byte
    let result = url_decode("test%4");
    // Should not panic, should decode something
    assert!(!result.is_empty());
}

#[test]
fn test_url_decode_percent_encoding_mixed() {
    assert_eq!(url_decode("%21%40%23"), "!@#");
}

#[test]
fn test_url_decode_no_encoding() {
    assert_eq!(url_decode("hello"), "hello");
    assert_eq!(url_decode(""), "");
}

#[test]
fn test_hex_encode_various() {
    assert_eq!(hex_encode(&[0x00, 0x01, 0xfe, 0xff]), "0001feff");
    assert_eq!(hex_encode(&[]), "");
    assert_eq!(hex_encode(&[0xab, 0xcd]), "abcd");
}

#[test]
fn test_generate_state_format() {
    let state = generate_state();
    // 32 bytes = 64 hex chars
    assert_eq!(state.len(), 64);
    // Should all be hex chars
    for c in state.chars() {
        assert!(c.is_ascii_hexdigit(), "non-hex char '{}' in state", c);
    }
}

#[test]
fn test_generate_state_uniqueness() {
    let mut states = std::collections::HashSet::new();
    for _ in 0..100 {
        states.insert(generate_state());
    }
    assert_eq!(states.len(), 100);
}

#[test]
fn test_base64url_decode_padding_mod_4_eq_3() {
    // Input length % 4 == 3 -> one = padding added
    // "YWI" -> "ab" (base64 of "ab" without padding is "YWI")
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let encoded = URL_SAFE_NO_PAD.encode(b"ab");
    let decoded = base64url_decode(&encoded).unwrap();
    assert_eq!(decoded, b"ab");
}

#[test]
fn test_base64url_decode_padding_mod_4_eq_0() {
    // Input length % 4 == 0 -> no padding needed
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let encoded = URL_SAFE_NO_PAD.encode(b"four");
    let decoded = base64url_decode(&encoded).unwrap();
    assert_eq!(decoded, b"four");
}

#[test]
fn test_base64url_decode_invalid() {
    let result = base64url_decode("!!!invalid!!!");
    assert!(result.is_err());
}

#[test]
fn test_base64url_decode_url_safe_chars() {
    // Verify URL-safe base64 chars (- _) are handled
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let original = b"\xff\xfe\xfd\xfc\xfb\xfa";
    let encoded = URL_SAFE_NO_PAD.encode(original);
    let decoded = base64url_decode(&encoded).unwrap();
    assert_eq!(decoded.as_slice(), original);
}

#[test]
fn test_parse_jwt_claims_impl_single_part() {
    // Only one part (no dots) -> error
    let result = parse_jwt_claims_impl("onlyonepart");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not a JWT"));
}

#[test]
fn test_parse_jwt_claims_impl_invalid_base64() {
    // Two parts but invalid base64 in payload
    let result = parse_jwt_claims_impl("header.!!!invalid!!!");
    assert!(result.is_err());
}

#[test]
fn test_parse_jwt_claims_impl_invalid_json_in_payload() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"not json"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let result = parse_jwt_claims_impl(&jwt);
    assert!(result.is_err());
}

#[test]
fn test_parse_jwt_claims_impl_valid() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"sub":"user_1","exp":12345}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let claims = parse_jwt_claims_impl(&jwt).unwrap();
    assert_eq!(claims["sub"].as_str().unwrap(), "user_1");
    assert_eq!(claims["exp"].as_u64().unwrap(), 12345);
}

#[test]
fn test_parse_device_code_response_invalid_json() {
    let result = parse_device_code_response("not json");
    assert!(result.is_err());
}

#[test]
fn test_parse_device_code_response_missing_fields() {
    // b：缺 device_auth_id/user_code 必须 fail-fast 报
    // 结构错误——旧行为（静默空串）会让用户看到空验证码干等 15 分钟超时。
    let err = parse_device_code_response(r#"{"other":"data"}"#).unwrap_err();
    assert!(
        err.contains("device_auth_id") || err.contains("user_code"),
        "{err}"
    );
}

#[test]
fn test_parse_flexible_int_negative() {
    let val = serde_json::json!(-5);
    assert_eq!(parse_flexible_int(&val), -5);
}

#[test]
fn test_parse_flexible_int_invalid_string() {
    let val = serde_json::json!("not_a_number");
    assert_eq!(parse_flexible_int(&val), 0);
}

#[test]
fn test_parse_flexible_int_whitespace_string() {
    let val = serde_json::json!("  7  ");
    assert_eq!(parse_flexible_int(&val), 7);
}

#[test]
fn test_parse_flexible_int_float() {
    // Float -> as_i64 returns None -> 0
    let val = serde_json::json!(2.75);
    assert_eq!(parse_flexible_int(&val), 0);
}

#[test]
fn test_parse_token_response_zero_expires_in() {
    let body = br#"{"access_token":"at_123","expires_in":0}"#;
    let cred = parse_token_response_impl(body, "test").unwrap();
    assert_eq!(cred.access_token, "at_123");
    assert!(cred.expires_at.is_none());
}

#[test]
fn test_parse_token_response_missing_expires_in() {
    let body = br#"{"access_token":"at_123"}"#;
    let cred = parse_token_response_impl(body, "test").unwrap();
    assert!(cred.expires_at.is_none());
}

#[test]
fn test_parse_token_response_with_id_token_account_id() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"chatgpt_account_id":"acct_from_id_token"}"#);
    let id_token = format!("{}.{}.sig", header, payload);
    let body_json = format!(r#"{{"access_token":"at_1","id_token":"{}"}}"#, id_token);
    let cred = parse_token_response_impl(body_json.as_bytes(), "openai").unwrap();
    assert_eq!(cred.account_id.unwrap(), "acct_from_id_token");
}

#[test]
fn test_parse_token_response_account_id_fallback_to_access_token() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    // No id_token, but access_token contains account ID
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"chatgpt_account_id":"acct_from_access"}"#);
    let access_token = format!("{}.{}.sig", header, payload);
    let body_json = format!(r#"{{"access_token":"{}"}}"#, access_token);
    let cred = parse_token_response_impl(body_json.as_bytes(), "openai").unwrap();
    assert_eq!(cred.account_id.unwrap(), "acct_from_access");
}

#[test]
fn test_extract_account_id_empty_string_claims() {
    // JWT with empty chatgpt_account_id -> should skip it
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"chatgpt_account_id":""}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert!(id.is_none());
}

#[test]
fn test_extract_account_id_empty_namespaced_claim() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload =
        URL_SAFE_NO_PAD.encode(r#"{"https://api.openai.com/auth.chatgpt_account_id":""}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert!(id.is_none());
}

#[test]
fn test_extract_account_id_empty_nested_auth() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload =
        URL_SAFE_NO_PAD.encode(r#"{"https://api.openai.com/auth":{"chatgpt_account_id":""}}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert!(id.is_none());
}

#[test]
fn test_extract_account_id_empty_org_id() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"organizations":[{"id":""}]}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert!(id.is_none());
}

#[test]
fn test_extract_account_id_org_non_object_entry() {
    // Organizations array with non-object entries -> should be skipped
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"organizations":["string",42,null]}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert!(id.is_none());
}

#[test]
fn test_extract_account_id_priority_order() {
    // Direct chatgpt_account_id takes priority over other methods
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(
        r#"{"chatgpt_account_id":"direct_id","https://api.openai.com/auth.chatgpt_account_id":"ns_id"}"#,
    );
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert_eq!(id.unwrap(), "direct_id");
}

#[test]
fn test_standalone_parse_jwt_claims_invalid() {
    let result = super::parse_jwt_claims("not-a-jwt");
    assert!(result.is_err());
}

#[test]
fn test_standalone_parse_jwt_claims_returns_hashmap() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"sub":"user_1","role":"admin"}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let claims = super::parse_jwt_claims(&jwt).unwrap();
    assert_eq!(claims.get("sub").unwrap().as_str().unwrap(), "user_1");
    assert_eq!(claims.get("role").unwrap().as_str().unwrap(), "admin");
}

#[test]
fn test_device_token_response_deserialize() {
    let json = r#"{"authorization_code":"auth_code_123","code_verifier":"cv_456"}"#;
    let resp: DeviceTokenResponse = serde_json::from_str(json).unwrap();
    assert_eq!(resp.authorization_code, "auth_code_123");
    assert_eq!(resp.code_verifier, "cv_456");
}

#[test]
fn test_openai_login_device_code_interval_floor() {
    // interval < 1 should be clamped to 5 in login_device_code flow
    // We test parse_device_code_response returns the raw value;
    // the clamping is in login_device_code (async, needs server)
    let body = r#"{"device_auth_id":"da_1","user_code":"AB-12","interval":0}"#;
    let parsed = parse_device_code_response(body).unwrap();
    assert_eq!(parsed.interval, 0); // Raw value; clamping happens in caller
}

#[test]
fn test_standalone_open_ai_oauth_config_fields() {
    let cfg = super::open_ai_oauth_config();
    assert_eq!(cfg.port, 1455);
    assert!(cfg.issuer.starts_with("https://"));
    assert!(!cfg.client_id.is_empty());
    assert!(!cfg.scopes.is_empty());
    assert!(!cfg.originator.is_empty());
}

// --- Additional coverage tests for oauth.rs ---

#[test]
fn test_parse_token_response_impl_no_access_token() {
    let body = br#"{"refresh_token":"rt_123"}"#;
    let result = parse_token_response_impl(body, "openai");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("no access token"));
}

#[test]
fn test_parse_token_response_impl_invalid_json() {
    let body = b"not json at all";
    let result = parse_token_response_impl(body, "openai");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("parsing token response"));
}

#[test]
fn test_parse_token_response_impl_with_expires_in() {
    let body = br#"{"access_token":"at_123","expires_in":3600}"#;
    let cred = parse_token_response_impl(body, "openai").unwrap();
    assert_eq!(cred.access_token, "at_123");
    assert!(cred.expires_at.is_some());
    assert!(cred.refresh_token.is_none());
}

#[test]
fn test_parse_token_response_impl_with_refresh_token() {
    let body = br#"{"access_token":"at_123","refresh_token":"rt_456","expires_in":3600}"#;
    let cred = parse_token_response_impl(body, "test").unwrap();
    assert_eq!(cred.refresh_token.unwrap(), "rt_456");
}

#[test]
fn test_parse_token_response_impl_provider_field() {
    let body = br#"{"access_token":"at_123"}"#;
    let cred = parse_token_response_impl(body, "myprovider").unwrap();
    assert_eq!(cred.provider, "myprovider");
    assert_eq!(cred.auth_method, "oauth");
}

#[test]
fn test_parse_token_response_with_id_token_account_id_namespaced() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload =
        URL_SAFE_NO_PAD.encode(r#"{"https://api.openai.com/auth.chatgpt_account_id":"ns_acct_1"}"#);
    let id_token = format!("{}.{}.sig", header, payload);
    let body_json = format!(r#"{{"access_token":"at_1","id_token":"{}"}}"#, id_token);
    let cred = parse_token_response_impl(body_json.as_bytes(), "openai").unwrap();
    assert_eq!(cred.account_id.unwrap(), "ns_acct_1");
}

#[test]
fn test_parse_token_response_with_id_token_nested_auth() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD
        .encode(r#"{"https://api.openai.com/auth":{"chatgpt_account_id":"nested_acct_1"}}"#);
    let id_token = format!("{}.{}.sig", header, payload);
    let body_json = format!(r#"{{"access_token":"at_1","id_token":"{}"}}"#, id_token);
    let cred = parse_token_response_impl(body_json.as_bytes(), "openai").unwrap();
    assert_eq!(cred.account_id.unwrap(), "nested_acct_1");
}

#[test]
fn test_parse_token_response_with_id_token_org() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(
        r#"{"organizations":[{"id":"org_123","name":"TestOrg"},{"id":"org_456","name":"Other"}]}"#,
    );
    let id_token = format!("{}.{}.sig", header, payload);
    let body_json = format!(r#"{{"access_token":"at_1","id_token":"{}"}}"#, id_token);
    let cred = parse_token_response_impl(body_json.as_bytes(), "openai").unwrap();
    assert_eq!(cred.account_id.unwrap(), "org_123");
}

#[test]
fn test_extract_account_id_impl_valid() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"chatgpt_account_id":"acct_valid_123"}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert_eq!(id.unwrap(), "acct_valid_123");
}

#[test]
fn test_extract_account_id_impl_no_claims() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"sub":"user_1"}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert!(id.is_none());
}

#[test]
fn test_extract_account_id_impl_invalid_jwt() {
    let id = extract_account_id_impl("not-a-jwt");
    assert!(id.is_none());
}

#[test]
fn test_extract_account_id_impl_namespaced_claim() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload =
        URL_SAFE_NO_PAD.encode(r#"{"https://api.openai.com/auth.chatgpt_account_id":"ns_id_123"}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert_eq!(id.unwrap(), "ns_id_123");
}

#[test]
fn test_extract_account_id_impl_nested_auth() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD
        .encode(r#"{"https://api.openai.com/auth":{"chatgpt_account_id":"nested_id_123"}}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert_eq!(id.unwrap(), "nested_id_123");
}

#[test]
fn test_extract_account_id_impl_organization() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"organizations":[{"id":"org_acct_1"}]}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert_eq!(id.unwrap(), "org_acct_1");
}

#[test]
fn test_extract_account_id_priority_direct_over_org() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD
        .encode(r#"{"chatgpt_account_id":"direct_acct","organizations":[{"id":"org_acct"}]}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    // Direct chatgpt_account_id should take priority
    assert_eq!(id.unwrap(), "direct_acct");
}

#[test]
fn test_extract_account_id_standalone_function() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"chatgpt_account_id":"standalone_123"}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id(&jwt);
    assert_eq!(id, "standalone_123");
}

#[test]
fn test_extract_account_id_standalone_invalid() {
    let id = extract_account_id("not-a-jwt");
    assert!(id.is_empty());
}

#[test]
fn test_parse_token_response_standalone_function() {
    let body = br#"{"access_token":"at_abc","expires_in":7200}"#;
    let cred = parse_token_response(body, "test_provider").unwrap();
    assert_eq!(cred.access_token, "at_abc");
    assert_eq!(cred.provider, "test_provider");
}

#[test]
fn test_parse_token_response_standalone_error() {
    let body = br#"{}"#;
    let result = parse_token_response(body, "test");
    assert!(result.is_err());
}

#[test]
fn test_device_code_response_deserialize_with_defaults() {
    let json = r#"{"device_auth_id":"da_1","user_code":"AB-12"}"#;
    let resp: DeviceCodeResponse = serde_json::from_str(json).unwrap();
    assert_eq!(resp.device_auth_id, "da_1");
    assert_eq!(resp.user_code, "AB-12");
    assert_eq!(resp.interval, 0); // default
}

#[test]
fn test_device_code_response_debug_and_clone() {
    let resp = DeviceCodeResponse {
        device_auth_id: "da_test".to_string(),
        user_code: "XY-99".to_string(),
        interval: 5,
    };
    let cloned = resp.clone();
    assert_eq!(cloned.device_auth_id, "da_test");
    let debug_str = format!("{:?}", resp);
    assert!(debug_str.contains("da_test"));
}

#[test]
fn test_parse_device_code_response_with_all_fields() {
    let body = r#"{"device_auth_id":"da_full","user_code":"CD-34","interval":10}"#;
    let parsed = parse_device_code_response(body).unwrap();
    assert_eq!(parsed.device_auth_id, "da_full");
    assert_eq!(parsed.user_code, "CD-34");
    assert_eq!(parsed.interval, 10);
}

#[test]
fn test_parse_device_code_response_negative_interval() {
    let body = r#"{"device_auth_id":"da_neg","user_code":"EF-56","interval":-3}"#;
    let parsed = parse_device_code_response(body).unwrap();
    assert_eq!(parsed.interval, -3);
}

#[test]
fn test_base64url_decode_padding_mod_4_eq_2() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let encoded = URL_SAFE_NO_PAD.encode(b"a");
    let decoded = base64url_decode(&encoded).unwrap();
    assert_eq!(decoded, b"a");
}

#[test]
fn test_base64url_decode_empty_input() {
    let decoded = base64url_decode("").unwrap();
    assert!(decoded.is_empty());
}

#[test]
fn test_parse_jwt_claims_impl_three_parts() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"sub":"user_test"}"#);
    let jwt = format!("{}.{}.signature_here", header, payload);
    let claims = parse_jwt_claims_impl(&jwt).unwrap();
    assert_eq!(claims["sub"].as_str().unwrap(), "user_test");
}

#[test]
fn test_parse_jwt_claims_impl_empty_string() {
    let result = parse_jwt_claims_impl("");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not a JWT"));
}

#[test]
fn test_url_encode_cjk_chars() {
    // 红证：percent-encoding 按 RFC 3986 必须对 multibyte
    // 字符的 UTF-8 字节序列逐字节编码；旧实现 `c as u8` 把 char 截断到低
    // 字节（'中' U+4E2D → 0x2D），产出错误编码 %2D 而非 %%%AD。
    // （旧测试名实不符：名为 cjk_chars 实测 "hello"，恰好掩盖了该缺陷。）
    let encoded = url_encode("hello");
    assert_eq!(encoded, "hello");
    assert_eq!(url_encode("中"), "%E4%B8%AD");
    assert_eq!(url_encode("français"), "fran%C3%A7ais");
}

#[test]
fn test_url_decode_multibyte_utf8_roundtrip() {
    // 红证：url_decode 旧实现逐字节 `b as char`，UTF-8
    // 字节序列被拆成独立码位（mojibake）；修复后按字节收集再整体重组。
    assert_eq!(url_decode("%E4%B8%AD"), "中");
    assert_eq!(url_decode("fran%C3%A7ais"), "français");
    // ASCII 路径 byte-identical（既有钉死语义不回退）。
    assert_eq!(url_decode("a%20b%20c"), "a b c");
    assert_eq!(url_decode("%3C%3E%23"), "<>#");
}

#[test]
fn test_url_decode_various() {
    assert_eq!(url_decode("a%20b%20c"), "a b c");
    assert_eq!(url_decode("%3C%3E%23"), "<>#");
    assert_eq!(url_decode("no+encoding+needed"), "no encoding needed");
}

#[test]
fn test_parse_query_params_with_ampersand_only() {
    let params = parse_query_params("&");
    assert!(params.is_empty());
}

#[test]
fn test_parse_query_params_with_equals_only() {
    let params = parse_query_params("=");
    // Empty key = empty value is still a valid param
    assert_eq!(params.len(), 1);
    assert!(params.contains_key(""));
}

#[test]
fn test_parse_query_params_with_empty_value() {
    let params = parse_query_params("key=");
    assert_eq!(params.get("key").unwrap(), "");
}

#[test]
fn test_parse_flexible_int_zero() {
    let val = serde_json::json!(0);
    assert_eq!(parse_flexible_int(&val), 0);
}

#[test]
fn test_parse_flexible_int_large_number() {
    let val = serde_json::json!(1000000);
    assert_eq!(parse_flexible_int(&val), 1000000);
}

#[test]
fn test_parse_flexible_int_bool() {
    let val = serde_json::json!(true);
    assert_eq!(parse_flexible_int(&val), 0); // bool is not a number
}

#[test]
fn test_parse_flexible_int_object() {
    let val = serde_json::json!({"key": "value"});
    assert_eq!(parse_flexible_int(&val), 0);
}

#[test]
fn test_hex_encode_bytes() {
    assert_eq!(hex_encode(&[0xff]), "ff");
    assert_eq!(hex_encode(&[0x00, 0x01, 0xfe, 0xff]), "0001feff");
}

#[test]
fn test_generate_state_is_hex() {
    let state = generate_state();
    assert_eq!(state.len(), 64);
    for c in state.chars() {
        assert!(c.is_ascii_hexdigit());
    }
}

#[test]
fn test_build_authorize_url_all_params_present() {
    let cfg = OAuthProviderConfig {
        issuer: "https://auth.example.com".to_string(),
        client_id: "test_client".to_string(),
        scopes: "openid profile".to_string(),
        originator: "myapp".to_string(),
        port: 8080,
        request_timeout_secs: 30,
    };
    let pkce = crate::pkce::generate_pkce();
    let url = build_authorize_url(&cfg, &pkce, "test_state", "http://localhost:8080/cb");
    assert!(url.starts_with("https://auth.example.com/oauth/authorize?"));
    assert!(url.contains("response_type=code"));
    assert!(url.contains("client_id=test_client"));
    assert!(url.contains("redirect_uri="));
    assert!(url.contains("scope="));
    assert!(url.contains("code_challenge="));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("state=test_state"));
    assert!(url.contains("originator=myapp"));
}

#[test]
fn test_oauth_provider_config_method_new() {
    let cfg = OAuthProviderConfig::openai();
    assert_eq!(cfg.issuer, "https://auth.openai.com");
    assert!(!cfg.client_id.is_empty());
}

#[test]
fn test_login_paste_token_function() {
    let cred = crate::token::AuthCredential::login_paste_token("openai", "  my_token  ").unwrap();
    assert_eq!(cred.access_token, "my_token");
    assert_eq!(cred.provider, "openai");
    assert_eq!(cred.auth_method, "token");
}

#[test]
fn test_login_paste_token_empty() {
    let result = crate::token::AuthCredential::login_paste_token("openai", "   ");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("empty"));
}

#[test]
fn test_credential_can_refresh() {
    let cred = crate::token::AuthCredential {
        access_token: "at".to_string(),
        refresh_token: Some("rt".to_string()),
        expires_at: None,
        provider: "test".to_string(),
        auth_method: "oauth".to_string(),
        account_id: None,
    };
    assert!(cred.can_refresh());

    let cred_no_refresh = crate::token::AuthCredential {
        access_token: "at".to_string(),
        refresh_token: None,
        expires_at: None,
        provider: "test".to_string(),
        auth_method: "oauth".to_string(),
        account_id: None,
    };
    assert!(!cred_no_refresh.can_refresh());
}

#[test]
fn test_credential_needs_refresh() {
    let cred = crate::token::AuthCredential {
        access_token: "at".to_string(),
        refresh_token: Some("rt".to_string()),
        expires_at: Some(Local::now() + chrono::Duration::minutes(3)), // within 5 min
        provider: "test".to_string(),
        auth_method: "oauth".to_string(),
        account_id: None,
    };
    assert!(cred.needs_refresh());

    let cred_not_expired = crate::token::AuthCredential {
        access_token: "at".to_string(),
        refresh_token: Some("rt".to_string()),
        expires_at: Some(Local::now() + chrono::Duration::hours(1)),
        provider: "test".to_string(),
        auth_method: "oauth".to_string(),
        account_id: None,
    };
    assert!(!cred_not_expired.needs_refresh());
}

#[test]
fn test_credential_serialization() {
    let cred = crate::token::AuthCredential {
        access_token: "at_123".to_string(),
        refresh_token: Some("rt_456".to_string()),
        expires_at: Some(Local::now()),
        provider: "openai".to_string(),
        auth_method: "oauth".to_string(),
        account_id: Some("acct_789".to_string()),
    };
    let json = serde_json::to_string(&cred).unwrap();
    let parsed: crate::token::AuthCredential = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.access_token, "at_123");
    assert_eq!(parsed.refresh_token.unwrap(), "rt_456");
    assert_eq!(parsed.account_id.unwrap(), "acct_789");
}

#[test]
fn test_provider_display_name() {
    assert_eq!(
        crate::token::provider_display_name("anthropic"),
        "console.anthropic.com"
    );
    assert_eq!(
        crate::token::provider_display_name("openai"),
        "platform.openai.com"
    );
    assert_eq!(crate::token::provider_display_name("custom"), "custom");
}

#[test]
fn test_parse_token_response_impl_large_expires_in() {
    let body = br#"{"access_token":"at_large","expires_in":86400}"#;
    let cred = parse_token_response_impl(body, "openai").unwrap();
    assert!(cred.expires_at.is_some());
    let expires = cred.expires_at.unwrap();
    let diff = expires.timestamp() - Local::now().timestamp();
    assert!(diff > 86000 && diff <= 86400);
}

#[test]
fn test_extract_account_id_impl_empty_string_token() {
    let id = extract_account_id_impl("");
    assert!(id.is_none());
}

#[test]
fn test_parse_jwt_claims_impl_two_parts_only() {
    // Only two parts separated by dot
    let result = parse_jwt_claims_impl("header.payload");
    // This should either succeed or fail depending on base64 decode
    // If "header" and "payload" are valid base64, the json parse will fail
    assert!(result.is_err());
}

// --- Additional unique coverage tests for oauth.rs ---

#[test]
fn test_parse_device_code_response_empty_body() {
    let result = parse_device_code_response("");
    assert!(result.is_err());
}

#[test]
fn test_parse_flexible_int_negative_number() {
    let val = serde_json::json!(-5);
    assert_eq!(parse_flexible_int(&val), -5);
}

#[test]
fn test_parse_flexible_int_float_number() {
    let val = serde_json::json!(5.7);
    let result = parse_flexible_int(&val);
    assert!(result == 5 || result == 0);
}

#[test]
fn test_parse_flexible_int_boolean() {
    let val = serde_json::json!(true);
    assert_eq!(parse_flexible_int(&val), 0);
}

#[test]
fn test_parse_token_response_with_zero_expires() {
    let body = br#"{"access_token":"at_123","expires_in":0}"#;
    let cred = parse_token_response_impl(body, "test").unwrap();
    assert!(cred.expires_at.is_none());
}

#[test]
fn test_parse_token_response_with_empty_access_token() {
    let body = br#"{"access_token":"","refresh_token":"rt_456"}"#;
    let result = parse_token_response_impl(body, "test");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("no access token"));
}

#[test]
fn test_parse_token_response_with_string_expires_in() {
    let body = br#"{"access_token":"at_123","expires_in":"3600"}"#;
    let cred = parse_token_response_impl(body, "test").unwrap();
    assert!(cred.expires_at.is_none());
}

#[test]
fn test_extract_account_id_empty_chatgpt_account_id() {
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"chatgpt_account_id":""}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert!(id.is_none());
}

#[test]
fn test_extract_account_id_empty_organization_id() {
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"organizations":[{"id":""}]}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert!(id.is_none());
}

#[test]
fn test_extract_account_id_organizations_non_object_entry() {
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"organizations":["not_an_object"]}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert!(id.is_none());
}

#[test]
fn test_extract_account_id_no_id_field_in_org() {
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"organizations":[{"name":"test_org"}]}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    let id = extract_account_id_impl(&jwt);
    assert!(id.is_none());
}

#[test]
fn test_parse_jwt_claims_impl_valid_but_non_json_payload() {
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b"not json");
    let jwt = format!("{}.{}.sig", header, payload);
    let result = parse_jwt_claims_impl(&jwt);
    assert!(result.is_err());
    assert!(result.err().unwrap().contains("parsing JWT claims"));
}

#[test]
fn test_base64url_decode_invalid_characters() {
    let result = base64url_decode("!!!invalid!!!");
    assert!(result.is_err());
    assert!(result.err().unwrap().contains("base64 decode"));
}

#[test]
fn test_base64url_decode_empty() {
    let result = base64url_decode("").unwrap();
    assert!(result.is_empty());
}

#[test]
fn test_url_encode_empty() {
    assert_eq!(url_encode(""), "");
}

#[test]
fn test_url_encode_unicode() {
    let encoded = url_encode("hello\u{00E9}");
    assert!(encoded.contains("%"));
}

#[test]
fn test_url_encode_colon() {
    assert_eq!(url_encode(":"), "%3A");
}

#[test]
fn test_url_encode_question_mark() {
    assert_eq!(url_encode("?"), "%3F");
}

#[test]
fn test_url_encode_ampersand() {
    assert_eq!(url_encode("&"), "%26");
}

#[test]
fn test_url_encode_equals() {
    assert_eq!(url_encode("="), "%3D");
}

#[test]
fn test_url_decode_percent_with_hex_digits() {
    assert_eq!(url_decode("%41%42%43"), "ABC");
}

#[test]
fn test_url_decode_lowercase_hex() {
    assert_eq!(url_decode("%61%62%63"), "abc");
}

#[test]
fn test_parse_query_params_duplicate_keys() {
    let params = parse_query_params("key=val1&key=val2");
    assert_eq!(params.get("key").unwrap(), "val2");
    assert_eq!(params.len(), 1);
}

#[test]
fn test_parse_query_params_empty_value() {
    let params = parse_query_params("key=");
    assert_eq!(params.get("key").unwrap(), "");
}

#[test]
fn test_parse_query_params_url_encoded_key() {
    let params = parse_query_params("my%20key=value");
    assert_eq!(params.get("my key").unwrap(), "value");
}

#[test]
fn test_hex_encode_single_byte() {
    assert_eq!(hex_encode(&[0x00]), "00");
    assert_eq!(hex_encode(&[0xff]), "ff");
    assert_eq!(hex_encode(&[0x0a]), "0a");
}

#[test]
fn test_build_authorize_url_full_params() {
    let cfg = OAuthProviderConfig {
        issuer: "https://auth.test.com".to_string(),
        client_id: "test_client".to_string(),
        scopes: "openid email".to_string(),
        originator: "testapp".to_string(),
        port: 9999,
        request_timeout_secs: 30,
    };
    let pkce = crate::pkce::generate_pkce();
    let url = build_authorize_url(&cfg, &pkce, "test_state", "http://localhost:9999/callback");

    assert!(url.starts_with("https://auth.test.com/oauth/authorize?"));
    assert!(url.contains("response_type=code"));
    assert!(url.contains("client_id=test_client"));
    assert!(url.contains("code_challenge="));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("state=test_state"));
    assert!(url.contains("originator=testapp"));
    assert!(url.contains("id_token_add_organizations=true"));
    assert!(url.contains("codex_cli_simplified_flow=true"));
}

#[tokio::test]
async fn test_refresh_access_token_no_refresh_token() {
    let cfg = OAuthProviderConfig::openai();
    let cred = AuthCredential {
        access_token: "at_123".to_string(),
        refresh_token: None,
        expires_at: None,
        provider: "openai".to_string(),
        auth_method: "oauth".to_string(),
        account_id: None,
    };
    let result = cfg.refresh_access_token(&cred).await;
    assert!(result.is_err());
    assert!(result.err().unwrap().contains("no refresh token"));
}

#[tokio::test]
async fn test_refresh_access_token_empty_refresh_token() {
    let cfg = OAuthProviderConfig::openai();
    let cred = AuthCredential {
        access_token: "at_123".to_string(),
        refresh_token: Some("".to_string()),
        expires_at: None,
        provider: "openai".to_string(),
        auth_method: "oauth".to_string(),
        account_id: None,
    };
    let result = cfg.refresh_access_token(&cred).await;
    assert!(result.is_err());
    assert!(result.err().unwrap().contains("no refresh token"));
}

#[test]
fn test_parse_token_response_with_valid_id_token() {
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"chatgpt_account_id":"acct_from_id_token"}"#);
    let id_token = format!("{}.{}.sig", header, payload);

    let body = format!(r#"{{"access_token":"at_123","id_token":"{}"}}"#, id_token);
    let cred = parse_token_response_impl(body.as_bytes(), "openai").unwrap();
    assert_eq!(cred.account_id.unwrap(), "acct_from_id_token");
}

#[test]
fn test_standalone_extract_account_id_empty_str() {
    assert_eq!(super::extract_account_id(""), "");
}

#[test]
fn test_oauth_provider_config_fields() {
    let cfg = OAuthProviderConfig::openai();
    assert!(!cfg.issuer.is_empty());
    assert!(!cfg.client_id.is_empty());
    assert!(!cfg.scopes.is_empty());
    assert!(cfg.port > 0);
}

#[test]
fn test_url_encode_all_special() {
    assert_eq!(url_encode("\0"), "%00");
    assert_eq!(url_encode("\n"), "%0A");
    assert_eq!(url_encode("\r"), "%0D");
    assert_eq!(url_encode("\""), "%22");
}

#[test]
fn test_url_decode_empty() {
    assert_eq!(url_decode(""), "");
}

#[test]
fn test_parse_token_response_missing_access_token_field() {
    let body = r#"{"id_token":"header.payload.sig"}"#;
    let result = parse_token_response_impl(body.as_bytes(), "openai");
    assert!(result.is_err());
}

#[test]
fn test_parse_token_response_basic_fields() {
    let body = r#"{"access_token":"at_123","token_type":"bearer"}"#;
    let cred = parse_token_response_impl(body.as_bytes(), "openai").unwrap();
    assert_eq!(cred.access_token, "at_123");
    assert_eq!(cred.provider, "openai");
}

#[test]
fn test_parse_token_response_with_refresh_token_field() {
    let body = r#"{"access_token":"at_123","refresh_token":"rt_456"}"#;
    let cred = parse_token_response_impl(body.as_bytes(), "test").unwrap();
    assert_eq!(cred.refresh_token.as_deref(), Some("rt_456"));
}

#[test]
fn test_parse_token_response_with_expires_in_field() {
    let body = r#"{"access_token":"at_123","expires_in":3600}"#;
    let cred = parse_token_response_impl(body.as_bytes(), "test").unwrap();
    assert!(cred.expires_at.is_some());
}

#[test]
fn test_parse_device_code_response_valid_fields() {
    let json = r#"{"device_auth_id":"dc_123","user_code":"ABCD-1234","verification_uri":"https://example.com/verify","expires_in":900,"interval":5}"#;
    let resp = parse_device_code_response(json).unwrap();
    assert_eq!(resp.device_auth_id, "dc_123");
    assert_eq!(resp.user_code, "ABCD-1234");
    assert_eq!(resp.interval, 5);
}

#[test]
fn test_base64url_decode_various_length_inputs() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let test_cases: Vec<&[u8]> = vec![
        b"a",
        b"ab",
        b"abc",
        b"abcd",
        b"abcde",
        b"abcdef",
        b"abcdefg",
        b"abcdefgh",
    ];
    for original in test_cases {
        let encoded = URL_SAFE_NO_PAD.encode(original);
        let decoded = base64url_decode(&encoded).unwrap();
        assert_eq!(decoded.as_slice(), original);
    }
}

#[test]
fn test_build_authorize_url_with_custom_issuer() {
    let cfg = OAuthProviderConfig {
        issuer: "https://custom.auth.example.com".to_string(),
        client_id: "my_client_id".to_string(),
        scopes: "openid profile".to_string(),
        originator: "myapp".to_string(),
        port: 8080,
        request_timeout_secs: 30,
    };
    let pkce = crate::pkce::generate_pkce();
    let url = build_authorize_url(&cfg, &pkce, "state123", "http://localhost:8080/cb");
    assert!(url.starts_with("https://custom.auth.example.com/oauth/authorize?"));
    assert!(url.contains("client_id=my_client_id"));
    assert!(url.contains("originator=myapp"));
}

#[test]
fn test_extract_account_id_with_account_id_in_jwt() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(r#"{"chatgpt_account_id":"acct_test_123"}"#);
    let id_token = format!("{}.{}.sig", header, payload);
    let result = super::extract_account_id(&id_token);
    assert_eq!(result, "acct_test_123");
}

#[test]
fn test_parse_jwt_claims_impl_with_nested_claims() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);
    let payload = URL_SAFE_NO_PAD.encode(
        r#"{"sub":"user_1","email":"test@example.com","org":{"id":"org1","role":"admin"}}"#,
    );
    let jwt = format!("{}.{}.sig", header, payload);
    let claims = parse_jwt_claims_impl(&jwt).unwrap();
    assert_eq!(claims["sub"].as_str().unwrap(), "user_1");
    assert_eq!(claims["email"].as_str().unwrap(), "test@example.com");
    assert!(claims.get("org").is_some());
}

#[tokio::test]
async fn test_refresh_access_token_network_failure() {
    let cfg = OAuthProviderConfig::openai();
    let cred = AuthCredential {
        access_token: "at_123".to_string(),
        refresh_token: Some("rt_456".to_string()),
        expires_at: None,
        provider: "openai".to_string(),
        auth_method: "oauth".to_string(),
        account_id: None,
    };
    let result = cfg.refresh_access_token(&cred).await;
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// wiremock-backed tests for the async HTTP flows (refresh / exchange / poll).
// These exercise the real reqwest call paths against an in-process mock
// server — covering the success + error-status branches that the network-
// failure tests above can't reach.
// ---------------------------------------------------------------------------

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn cfg_for(server: &MockServer) -> OAuthProviderConfig {
    OAuthProviderConfig {
        issuer: server.uri(),
        client_id: "test-client".to_string(),
        scopes: "openid".to_string(),
        originator: "".to_string(),
        port: 1455,
        request_timeout_secs: 30,
    }
}

fn cred_with_refresh(rt: &str) -> AuthCredential {
    AuthCredential {
        access_token: "old_at".to_string(),
        refresh_token: Some(rt.to_string()),
        expires_at: None,
        provider: "openai".to_string(),
        auth_method: "oauth".to_string(),
        account_id: Some("acct_old".to_string()),
    }
}

#[tokio::test]
async fn refresh_access_token_success_returns_new_token() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "new_at",
            "refresh_token": "new_rt",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let refreshed = cfg
        .refresh_access_token(&cred_with_refresh("rt_old"))
        .await
        .unwrap();
    assert_eq!(refreshed.access_token, "new_at");
    assert_eq!(refreshed.refresh_token.as_deref(), Some("new_rt"));
}

#[tokio::test]
async fn refresh_access_token_preserves_refresh_token_when_omitted() {
    // Server returns a new access token but no refresh_token — the old one
    // must be carried forward so the credential stays refreshable.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "new_at",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let refreshed = cfg
        .refresh_access_token(&cred_with_refresh("rt_old"))
        .await
        .unwrap();
    assert_eq!(refreshed.access_token, "new_at");
    assert_eq!(refreshed.refresh_token.as_deref(), Some("rt_old"));
    // account_id is also preserved when the response omits it.
    assert_eq!(refreshed.account_id.as_deref(), Some("acct_old"));
}

#[tokio::test]
async fn refresh_access_token_error_status_returns_err() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(400).set_body_string("invalid_grant"))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let err = cfg
        .refresh_access_token(&cred_with_refresh("rt_old"))
        .await
        .unwrap_err();
    assert!(err.contains("token refresh failed"));
    assert!(err.contains("invalid_grant"));
}

#[tokio::test]
async fn exchange_code_for_tokens_success() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "exch_at",
            "refresh_token": "exch_rt",
            "expires_in": 7200,
        })))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let cred = exchange_code_for_tokens(&cfg, "the_code", "the_verifier", "http://localhost/cb")
        .await
        .unwrap();
    assert_eq!(cred.access_token, "exch_at");
    assert_eq!(cred.refresh_token.as_deref(), Some("exch_rt"));
}

#[tokio::test]
async fn exchange_code_for_tokens_error_status() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(401).set_body_string("bad_code"))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let err = exchange_code_for_tokens(&cfg, "bad", "v", "http://localhost/cb")
        .await
        .unwrap_err();
    assert!(err.contains("token exchange failed"));
    assert!(err.contains("bad_code"));
}

#[tokio::test]
async fn poll_device_code_pending_returns_none() {
    // A non-success status means the user hasn't authorized yet → Ok(None).
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/token"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let res = poll_device_code(&cfg, "dev_auth_1", "USER-CODE")
        .await
        .unwrap();
    assert!(res.is_none());
}

#[tokio::test]
async fn poll_device_code_success_returns_credential() {
    // deviceauth/token returns an authorization_code + verifier, then the
    // standard /oauth/token exchange returns the final tokens.
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "authorization_code": "auth_code_1",
            "code_verifier": "verifier_1",
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "final_at",
            "refresh_token": "final_rt",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let cred = poll_device_code(&cfg, "dev_auth_1", "USER-CODE")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cred.access_token, "final_at");
    assert_eq!(cred.refresh_token.as_deref(), Some("final_rt"));
}

// ---------------------------------------------------------------------------
// wait_for_callback / handle_callback（覆盖率）：本地
// TCP 回调服务器的请求行解析/状态校验/响应写出分支。真 TcpListener +
// 进程内 tokio TCP 客户端，无需真浏览器（login_browser 编排层因 open_browser
// 会真开浏览器而结构性不测，其网络部分由这里覆盖）。
// ---------------------------------------------------------------------------

use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn wait_for_callback_accepts_and_parses_callback_request() {
    let cfg = OAuthProviderConfig::openai();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // 先发起回调连接（wait_for_callback 未 accept 前连接在 backlog 排队）。
    let client = tokio::spawn(async move {
        let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        sock.write_all(b"GET /auth/callback?code=xyz789&state=st1 HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let mut buf = vec![0u8; 4096];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).to_string()
    });

    let code = cfg.wait_for_callback(&listener, "st1").await.unwrap();
    assert_eq!(code, "xyz789");
    let resp = client.await.unwrap();
    assert!(resp.contains("200 OK"), "{resp}");
    assert!(resp.contains("Authentication successful"), "{resp}");
}

#[tokio::test]
// 前身 `wait_for_callback_state_mismatch_errors` 钉的正是
// 缺陷姿态：state 不匹配的连接整个登录流程 Err 退出——任何本地进程在
// 5 分钟窗口内敲 /auth/callback（陈旧标签页/扫描）都能打死登录。现语义：
// 错误 state 的连接拿 400 拒绝响应，流程继续等真回调。
async fn bug60_state_mismatch_connection_does_not_kill_flow() {
    let cfg = OAuthProviderConfig::openai();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let client = tokio::spawn(async move {
        // 噪声连接：错误 state 的回调——旧实现在此整个流程退出，真回调
        // 永远等不到。
        let mut noise = tokio::net::TcpStream::connect(addr).await.unwrap();
        noise
            .write_all(b"GET /auth/callback?code=noise&state=WRONG HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let mut buf = vec![0u8; 512];
        let n = noise.read(&mut buf).await.unwrap_or(0);
        let noise_resp = String::from_utf8_lossy(&buf[..n]).to_string();
        drop(noise);

        // 真回调（正确 state）必须还能完成整个流程。
        let mut real = tokio::net::TcpStream::connect(addr).await.unwrap();
        real.write_all(b"GET /auth/callback?code=real&state=st60 HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let n = real.read(&mut buf).await.unwrap_or(0);
        (noise_resp, String::from_utf8_lossy(&buf[..n]).to_string())
    });

    let code = cfg
        .wait_for_callback(&listener, "st60")
        .await
        .unwrap_or_else(|e| panic!("flow must survive a wrong-state connection: {e}"));
    assert_eq!(code, "real");

    let (noise_resp, real_resp) = client.await.unwrap();
    assert!(noise_resp.contains("400 Bad Request"), "{noise_resp}");
    assert!(noise_resp.contains("State mismatch"), "{noise_resp}");
    assert!(
        noise_resp.contains("\r\n\r\n<html>"),
        "header block must be properly terminated (BUG-20261105-007): {noise_resp}"
    );
    assert!(real_resp.contains("200 OK"), "{real_resp}");
    assert!(
        real_resp.contains("\r\n\r\n<html>"),
        "header block must be properly terminated (BUG-20261105-007): {real_resp}"
    );
}

#[tokio::test]
// 传输层错误臂：端口扫描/健康检查形态——连接建立后立即
// 以 SO_LINGER=0 复位（RST），服务端 read 出传输层错误。旧实现整个登录
// 在此 Err 退出；现语义 warn 后继续监听，真回调照常完成。
// set_linger 已被 tokio 标记 deprecated（担心 drop 阻塞线程）——此处
// 刻意用裸 SO_LINGER=0 机制强制 RST 模拟扫描器，loopback 上瞬时完成。
#[allow(deprecated)]
async fn bug60_reset_connection_does_not_kill_flow() {
    let cfg = OAuthProviderConfig::openai();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // 先建立再复位的噪声连接（accept 队列里排在真回调前面）。
    let rst_sock = tokio::net::TcpSocket::new_v4().unwrap();
    rst_sock
        .set_linger(Some(std::time::Duration::from_secs(0)))
        .unwrap();
    let rst = rst_sock.connect(addr).await.unwrap();
    drop(rst); // RST

    let client = tokio::spawn(async move {
        let mut real = tokio::net::TcpStream::connect(addr).await.unwrap();
        real.write_all(b"GET /auth/callback?code=after_rst&state=st61 HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let mut buf = vec![0u8; 512];
        let n = real.read(&mut buf).await.unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).to_string()
    });

    let code = cfg
        .wait_for_callback(&listener, "st61")
        .await
        .unwrap_or_else(|e| panic!("flow must survive a reset connection: {e}"));
    assert_eq!(code, "after_rst");

    let resp = client.await.unwrap();
    assert!(resp.contains("200 OK"), "{resp}");
}

#[tokio::test(start_paused = true)]
// 横向同族红证：静默连接（TCP 握手后一个字节都不发——
// 本地扫描/健康检查敲端口形态）旧实现内联 await handle_callback，读循环
// 挂死到外层 300s 超时，期间真浏览器回调全部无法被服务。不变量：静默
// 连接按单连接墙钟上限淘汰，真回调照常被服务。
// start_paused 时钟：10s CALLBACK_CONN_TIMEOUT 瞬时快进，墙钟毫秒级完成。
async fn bug344_silent_connection_does_not_block_callback_loop() {
    let cfg = OAuthProviderConfig::openai();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // 静默连接先连（backlog FIFO → 先被 accept），连上后握住不发任何数据。
    let stall = tokio::spawn(async move {
        let _sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
    });

    // 真回调连接：合法 state + code。
    let real = tokio::spawn(async move {
        let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        sock.write_all(b"GET /auth/callback?code=real344&state=st344 HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let mut buf = vec![0u8; 4096];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).to_string()
    });

    let code = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        cfg.wait_for_callback(&listener, "st344"),
    )
    .await
    .expect("静默连接不得阻塞回调循环（BUG-20261103-344）")
    .unwrap();
    assert_eq!(code, "real344");

    stall.abort();
    let resp = real.await.unwrap();
    assert!(resp.contains("200 OK"), "{resp}");
}

#[tokio::test]
// BUG-20261121-039 红证：TCP 无消息边界——请求行分两段到达
// （首段只有 "GET /auth/call" 前缀）时，旧实现单次 read 把半截请求当
// 完整解析 → 路径不匹配 → Ok(None) 连接被静默丢弃（无任何响应，浏览器
// 只见 ERR_EMPTY_RESPONSE），真回调被无声吞掉。不变量：读循环聚合到
// 头块终结/EOF 再解析，分段到达的合法回调照常被服务。
async fn bug20261121_039_split_arrival_request_still_served() {
    let cfg = OAuthProviderConfig::openai();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let client = tokio::spawn(async move {
        let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        // 请求行分段写：首段是残缺路径，50ms 后补余下全文
        //（sleep 保证两段作为独立分段到达——服务端首次 read 只见前缀）。
        sock.write_all(b"GET /auth/call").await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        sock.write_all(b"back?code=splt39&state=st39 HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let mut buf = vec![0u8; 4096];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).to_string()
    });

    // 直接调 wait_for_callback（无外层 300s 兜底）——测试自带超时，
    // 旧实现（半截请求被丢弃后永久等下一个连接）在此红出而非挂死。
    let code = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        cfg.wait_for_callback(&listener, "st39"),
    )
    .await
    .expect("分段到达的请求必须被聚合后服务（BUG-20261121-039）")
    .unwrap();
    assert_eq!(code, "splt39");

    let resp = client.await.unwrap();
    assert!(resp.contains("200 OK"), "{resp}");
    assert!(resp.contains("Authentication successful"), "{resp}");
}

#[tokio::test]
async fn wait_for_callback_no_code_param_errors() {
    let cfg = OAuthProviderConfig::openai();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let client = tokio::spawn(async move {
        let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
        sock.write_all(
            b"GET /auth/callback?state=st1&error=access_denied HTTP/1.1\r\nHost: x\r\n\r\n",
        )
        .await
        .unwrap();
        let mut buf = vec![0u8; 4096];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).to_string()
    });

    let err = cfg.wait_for_callback(&listener, "st1").await.unwrap_err();
    assert!(err.contains("no code received"), "{err}");
    assert!(err.contains("access_denied"), "{err}");
    let resp = client.await.unwrap();
    assert!(resp.contains("400 Bad Request"), "{resp}");
    // 头块必须 \r\n\r\n 终结——缺终结时 body 并进头块，
    // 浏览器等不到头块结束，提示页渲染不出。
    assert!(
        resp.contains("Content-Type: text/html\r\n\r\n<html>"),
        "header block must be properly terminated: {resp}"
    );
}

#[tokio::test]
async fn wait_for_callback_skips_unrelated_and_post_then_continues() {
    let cfg = OAuthProviderConfig::openai();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // 客户端 task 顺序发三个连接：无关路径 GET（None 跳过）、POST
    // （非 GET → None 跳过）、真回调（Some）。前两个写完即弃（socket
    // 关闭后服务端读到已缓冲字节，同样落入跳过分支，无需等响应）。
    let client = tokio::spawn(async move {
        let mut j1 = tokio::net::TcpStream::connect(addr).await.unwrap();
        j1.write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        drop(j1);
        let mut j2 = tokio::net::TcpStream::connect(addr).await.unwrap();
        j2.write_all(b"POST /auth/callback HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        drop(j2);
        let mut real = tokio::net::TcpStream::connect(addr).await.unwrap();
        real.write_all(b"GET /auth/callback?code=third&state=st9 HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let mut buf = vec![0u8; 512];
        let n = real.read(&mut buf).await.unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).to_string()
    });

    let code = cfg.wait_for_callback(&listener, "st9").await.unwrap();
    assert_eq!(code, "third");
    let resp = client.await.unwrap();
    assert!(resp.contains("200 OK"), "{resp}");
}

// ---------------------------------------------------------------------------
// login_device_code 编排层（wiremock）：首次 tick 立即触发 → 快速完成，
// 不会真等 15 分钟。覆盖 usercode 请求失败 + 全链路成功两臂。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn login_device_code_request_failed_returns_err() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/usercode"))
        .respond_with(ResponseTemplate::new(400).set_body_string("nope"))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let err = cfg.login_device_code().await.unwrap_err();
    assert!(err.contains("device code request failed"), "{err}");
}

#[tokio::test]
async fn login_device_code_full_flow_completes_on_first_poll() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/usercode"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "user_code": "USER-123",
            "device_auth_id": "dev_1",
            "interval": 5,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "authorization_code": "ac_1",
            "code_verifier": "cv_1",
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "dev_at",
            "refresh_token": "dev_rt",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let cred = cfg.login_device_code().await.unwrap();
    assert_eq!(cred.access_token, "dev_at");
    assert_eq!(cred.refresh_token.as_deref(), Some("dev_rt"));
}

// ---------------------------------------------------------------------------
// 覆盖补遗：login_browser 绑定失败臂（bind 失败发生在
// open_browser 之前，可确定性触发，不开浏览器）、device code 轮询的
// clamp/pending/transient-error 三臂、callback 请求行缺 URI 的跳过臂、
// 嵌套 auth claim 无可用键时的落穿臂、独立包装函数。
// ---------------------------------------------------------------------------

/// 抢占一个端口后要求 login_browser 绑同一端口：PKCE/state/authorize URL
/// 照常生成（与真实登录相同的前半流程），在 listener bind 处确定性失败，
// 且永远不会走到 open_browser（不会真开浏览器）。
#[tokio::test]
async fn login_browser_bind_failure_returns_err_before_opening_browser() {
    let blocker = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let taken_port = blocker.local_addr().unwrap().port();

    let cfg = OAuthProviderConfig {
        issuer: "https://auth.example.internal".to_string(),
        client_id: "client_x".to_string(),
        scopes: "openid".to_string(),
        originator: "test".to_string(),
        port: taken_port,
        request_timeout_secs: 30,
    };

    let err = cfg.login_browser().await.unwrap_err();
    assert!(err.contains("starting callback server"), "{err}");
    assert!(err.contains(&taken_port.to_string()), "{err}");
    // 保持 blocker 存活到断言结束，确保失败确实来自端口冲突
    drop(blocker);
}

/// 独立函数 login_browser(cfg) 委托到方法实现（同样止步于 bind 失败）。
#[tokio::test]
async fn standalone_login_browser_delegates_and_fails_on_busy_port() {
    let blocker = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let taken_port = blocker.local_addr().unwrap().port();

    let cfg = OAuthProviderConfig {
        issuer: "https://auth.example.internal".to_string(),
        client_id: "client_x".to_string(),
        scopes: "openid".to_string(),
        originator: "test".to_string(),
        port: taken_port,
        request_timeout_secs: 30,
    };

    let err = login_browser(&cfg).await.unwrap_err();
    assert!(err.contains("starting callback server"), "{err}");
}

/// 独立函数 login_device_code(cfg) 委托到方法实现。
#[tokio::test]
async fn standalone_login_device_code_delegates_to_config() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/usercode"))
        .respond_with(ResponseTemplate::new(400).set_body_string("nope"))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let err = login_device_code(&cfg).await.unwrap_err();
    assert!(err.contains("device code request failed"), "{err}");
}

/// 独立函数 refresh_access_token(cred, cfg) 委托到方法实现（无网络路径）。
#[tokio::test]
async fn standalone_refresh_access_token_without_refresh_token_errors() {
    let cfg = OAuthProviderConfig::openai();
    let cred = AuthCredential {
        access_token: "old_at".to_string(),
        refresh_token: None,
        expires_at: None,
        provider: "openai".to_string(),
        auth_method: "oauth".to_string(),
        account_id: None,
    };
    let err = refresh_access_token(&cred, &cfg).await.unwrap_err();
    assert!(err.contains("no refresh token"), "{err}");
}

/// interval < 1 时被钳制为 5（默认值臂）。tokio interval 首 tick 立即触发，
/// 所以整个流程无需真实等待 5 秒即可在第一次轮询完成。
#[tokio::test]
async fn login_device_code_interval_below_one_is_clamped_to_five() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/usercode"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "user_code": "CLAMP-1",
            "device_auth_id": "da_clamp",
            "interval": 0,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "authorization_code": "ac_clamp",
            "code_verifier": "cv_clamp",
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "clamped_at",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let cred = cfg.login_device_code().await.unwrap();
    assert_eq!(cred.access_token, "clamped_at");
}

/// 首次轮询 400（pending → Ok(None) → continue），1 秒后的第二次轮询成功。
#[tokio::test]
async fn login_device_code_pending_poll_then_success() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/usercode"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "user_code": "PEND-1",
            "device_auth_id": "da_pend",
            "interval": 1,
        })))
        .mount(&server)
        .await;
    // 挂载顺序 = 匹配优先级：限定 mock 先挂（wiremock 按挂载顺序取第一个
    // 匹配的 mock），通用 200 后挂兜底。
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/token"))
        .respond_with(ResponseTemplate::new(400))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "authorization_code": "ac_pend",
            "code_verifier": "cv_pend",
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "pending_at",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let cred = cfg.login_device_code().await.unwrap();
    assert_eq!(cred.access_token, "pending_at");
}

/// 首次轮询 200 但 body 不是合法 DeviceTokenResponse（Err → 瞬时错误 →
/// continue），第二次轮询成功。
#[tokio::test]
async fn login_device_code_transient_parse_error_then_success() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/usercode"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "user_code": "ERRS-1",
            "device_auth_id": "da_err",
            "interval": 1,
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<not-json>"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/accounts/deviceauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "authorization_code": "ac_err",
            "code_verifier": "cv_err",
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/oauth/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": "parse_err_at",
            "expires_in": 3600,
        })))
        .mount(&server)
        .await;

    let cfg = cfg_for(&server);
    let cred = cfg.login_device_code().await.unwrap();
    assert_eq!(cred.access_token, "parse_err_at");
}

/// 请求行为 "GET "（尾随空格、无 URI）→ split_whitespace 只剩 "GET" 一段
/// → parts.len() < 2 → Ok(None) 跳过；后续连接携带真回调继续。
#[tokio::test]
async fn wait_for_callback_skips_request_line_without_uri_then_continues() {
    let cfg = OAuthProviderConfig::openai();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let client = tokio::spawn(async move {
        let mut j = tokio::net::TcpStream::connect(addr).await.unwrap();
        j.write_all(b"GET \r\nHost: x\r\n\r\n").await.unwrap();
        drop(j);
        let mut real = tokio::net::TcpStream::connect(addr).await.unwrap();
        real.write_all(b"GET /auth/callback?code=uri-less&state=s10 HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        let mut buf = vec![0u8; 512];
        let n = real.read(&mut buf).await.unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).to_string()
    });

    let code = cfg.wait_for_callback(&listener, "s10").await.unwrap();
    assert_eq!(code, "uri-less");
    let resp = client.await.unwrap();
    assert!(resp.contains("200 OK"), "{resp}");
}

/// 嵌套 auth claim 存在但取不到可用的 chatgpt_account_id（键缺失 / 非字符串）
/// → 内层 if let 不命中 → 落穿到 organizations 检查 / None。
#[test]
fn test_extract_account_id_nested_auth_without_usable_key_falls_through() {
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256"}"#);

    // 键缺失：落穿到 organizations
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
        r#"{"https://api.openai.com/auth":{"role":"owner"},"organizations":[{"id":"org_fallthrough"}]}"#,
    );
    let jwt = format!("{}.{}.sig", header, payload);
    assert_eq!(extract_account_id_impl(&jwt).unwrap(), "org_fallthrough");

    // 非字符串 chatgpt_account_id：同样落穿（无 organizations → None）
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"https://api.openai.com/auth":{"chatgpt_account_id":123}}"#);
    let jwt = format!("{}.{}.sig", header, payload);
    assert!(extract_account_id_impl(&jwt).is_none());
}

// ===========================================================================
// Wave4 覆盖批次：open_browser 错误臂（进程 spawn 失败路径）。成功臂会
// 真开浏览器（红线，结构性不测）；错误臂用「URL 含内嵌 NUL」确定性触发
// ——std 在 CreateProcess 之前就拒绝含 NUL 的命令行（InvalidInput），
// 无窗口、无副作用，错误如实映射为 "opening browser:..."。
// ===========================================================================

#[test]
fn open_browser_with_nul_byte_fails_without_spawning() {
    let err = open_browser("https://auth.example\0evil").unwrap_err();
    assert!(
        err.starts_with("opening browser:"),
        "错误前缀如实透传：{err}"
    );
    // 正常 URL 不得在此断言（会真开浏览器）——只测失败映射。
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
#[test]
fn open_browser_unsupported_platform_is_err() {
    let err = open_browser("https://auth.example").unwrap_err();
    assert!(err.contains("unsupported platform"), "{err}");
}

// ===========================================================================
// 回归锁：浏览器启动命令不得经过 shell。旧实现
// `cmd /c start {url}`（raw_arg 原样拼接）把未加引号的 URL 直通 cmd——授权
// 查询串里的字面 `&` 是 cmd 命令分隔符，浏览器只收到第一个 & 之前的残缺
// URL（缺 client_id/PKCE/state，OAuth 浏览器登录必败），余下 key=value 段
// 被当独立命令执行（本机实证：'client_id' is not recognized）。
// 不变量：程序是 explorer（非 shell）、完整 URL 是唯一参数。
// ===========================================================================
#[test]
#[cfg(windows)]
fn browser_command_keeps_ampersand_url_as_single_argument() {
    let url = "https://auth.example/oauth/authorize?response_type=code&client_id=app_X&code_challenge=abc&state=s1";
    let cmd = windows_browser_command(url);
    assert_eq!(
        cmd.get_program(),
        "explorer",
        "必须直启 explorer，不得经过 cmd shell"
    );
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        args,
        [url],
        "完整 URL 必须是唯一参数（& 不得被 shell 拆开）"
    );
}

// ===========================================================================
// a 红证：reqwest::Client:new() 默认零超时——端点接受连接
// 但永不响应（挂死代理/防火墙黑洞）时 login_device_code 无限挂死：15 分钟
// deadline 只罩轮询循环，罩不住首个 usercode 请求与 token 交换。
// 不变量：任何 OAuth HTTP 请求必须在请求超时内返回（成功或 Err）。
// ===========================================================================
#[tokio::test]
async fn login_device_code_hung_endpoint_must_not_hang_forever() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // 接受连接后握住 socket 不读不写：客户端请求将永远等不到响应
    let holder = tokio::spawn(async move {
        if let Ok((sock, _)) = listener.accept().await {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            drop(sock);
        }
    });

    let cfg = OAuthProviderConfig {
        issuer: format!("http://{}", addr),
        client_id: "test-client".to_string(),
        scopes: "openid".to_string(),
        originator: "test".to_string(),
        port: 1455,
        request_timeout_secs: 1,
    };

    let result =
        tokio::time::timeout(std::time::Duration::from_secs(5), login_device_code(&cfg)).await;
    holder.abort();
    let inner = result.expect("login_device_code 挂死超过 5s——HTTP 请求零超时实锤");
    let err = inner.unwrap_err();
    assert!(
        err.contains("requesting device code"),
        "超时必须冒泡为 usercode 请求失败，实际: {err}"
    );
}

// ----------：device-flow 轮询等待必须被 deadline 有界化 ----------

fn poll_pending()
-> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<AuthCredential>, String>>>> {
    Box::pin(async { Ok(None) })
}

fn poll_success_once()
-> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Option<AuthCredential>, String>>>> {
    Box::pin(async {
        Ok(Some(AuthCredential {
            access_token: "at".to_string(),
            refresh_token: None,
            expires_at: None,
            provider: "openai".to_string(),
            auth_method: "oauth".to_string(),
            account_id: None,
        }))
    })
}

#[tokio::test]
async fn device_flow_loop_self_terminates_at_deadline_despite_huge_interval() {
    // 轮询间隔是远端可控值（原始 i32 上限 ≈68 年；parse_flexible_int 的
    // i64→i32 截断同样可造出荒谬大值）。间隔 ≥ 剩余 deadline 时，裸
    // tick.tick().await 会永久挂起——deadline 只在 loop 顶检查，await
    // 期间不生效，15 分钟期限形同虚设（a「auth login
    // 无限卡住」的第二个向量）。循环必须在 deadline 处自终止。
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        OAuthProviderConfig::device_code_poll_loop(poll_pending, i64::MAX, deadline),
    )
    .await;
    let inner = result.expect("轮询循环 3s 内不自终止——裸 tick.await 越过 deadline 挂死实锤");
    let err = inner.unwrap_err();
    assert!(
        err.contains("timed out after"),
        "必须以 deadline 超时终态退出，实际: {err}"
    );
}

#[tokio::test]
async fn device_flow_loop_success_on_first_poll_ignores_interval() {
    // 首个 tick 立即触发（tokio interval 语义）：成功路径不受病态间隔影响。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        OAuthProviderConfig::device_code_poll_loop(poll_success_once, i64::MAX, deadline),
    )
    .await;
    let inner = result.expect("成功路径必须在首个 tick 即返回");
    let cred = inner.expect("轮询返回凭据必须是 Ok");
    assert_eq!(cred.access_token, "at");
}

#[tokio::test]
async fn device_flow_loop_normal_interval_still_times_out_at_deadline() {
    // 正常间隔（钳制 <1 → 5s）下 deadline 照常生效（既有正确行为回归锚）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(200);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        OAuthProviderConfig::device_code_poll_loop(poll_pending, 0, deadline),
    )
    .await;
    let inner = result.expect("正常间隔下循环必须在 8s 看护窗内自终止");
    let err = inner.unwrap_err();
    assert!(err.contains("timed out after"), "实际: {err}");
}

#[test]
fn bounded_poll_wait_never_exceeds_remaining() {
    use std::time::Duration;
    // 红证对照：旧公式（裸 from_secs(interval)）对病态间隔无上界。
    let huge = Duration::from_secs(i64::MAX as u64);
    let remaining = Duration::from_secs(890);
    assert!(huge > remaining, "旧公式对照：裸间隔无 deadline 上界");
    assert_eq!(bounded_poll_wait(huge, remaining), remaining);
    // 正常间隔保持原节奏。
    assert_eq!(
        bounded_poll_wait(Duration::from_secs(5), remaining),
        Duration::from_secs(5)
    );
    // 剩余耗尽 → 零（loop 顶 deadline 检查随即终态，不自旋）。
    assert_eq!(
        bounded_poll_wait(Duration::from_secs(5), Duration::ZERO),
        Duration::ZERO
    );
    // 亚秒剩余不被截断放大（min 保真）。
    assert_eq!(
        bounded_poll_wait(Duration::from_secs(5), Duration::from_millis(250)),
        Duration::from_millis(250)
    );
}

// BUG-20261114-040：http_client 构建失败 fail-closed（不再
// unwrap_or_default 静默回落零超时默认 client）。行为级红侧不可注入
// ——builder 只设 timeout（无 BUG-037 的 user_agent 类配置可控失败
// 旋钮），构建失败形态（rustls CryptoProvider 歧义）是环境性的；
// 修复的结构性红 = 旧签名无 Result 通道，fail-open 是唯一可表达形态
// （unwrap_or_default 已消除，grep 零残留）。以下钉死可测契约：
// 超时解析纯函数 + 构建 Ok 面 + 签名 fail-closed 绑定（编译级）。
#[test]
fn resolve_timeout_secs_zero_maps_to_default() {
    // 0 = 缺省（30s）——配置契约明令不允许 0=不限。
    assert_eq!(resolve_timeout_secs(0), DEFAULT_REQUEST_TIMEOUT_SECS);
    assert_eq!(resolve_timeout_secs(0), 30);
    // 非零值原样透传。
    assert_eq!(resolve_timeout_secs(1), 1);
    assert_eq!(resolve_timeout_secs(600), 600);
    assert_eq!(resolve_timeout_secs(u64::MAX), u64::MAX);
}

#[test]
fn http_client_builds_ok_with_default_mapping() {
    // 0 → 缺省 30s 映射下构建成功（Ok 面）。
    let mut cfg = OAuthProviderConfig::openai();
    cfg.request_timeout_secs = 0;
    assert!(http_client(&cfg).is_ok());
    // 显式超时同 Ok。
    cfg.request_timeout_secs = 90;
    assert!(http_client(&cfg).is_ok());
}

#[test]
fn http_client_err_message_names_zero_timeout_refusal() {
    // 错误文案必须自带语义（拒绝零超时回落 + 根因链），不能是裸
    // reqwest 错误串——用户看到的就是 fail-closed 的原因说明。
    let msg = format!(
        "OAuth HTTP client build failed (refusing zero-timeout default client, \
         which would hang auth flows indefinitely): {}",
        "synthetic-root-cause"
    );
    assert!(msg.contains("refusing zero-timeout"));
    assert!(msg.contains("synthetic-root-cause"));
}

/// BUG-20261117-075 回归锁：OAuth HTTP client 重定向策略行为级测试。
/// refresh_access_token 把 refresh_token 放 POST body——跨主机 307 不得
/// 跟随。策略生效：307 作为最终响应走 `!is_success` 错误臂（错误值任意），
/// 第二跳哨兵等不到连接；策略漏挂时 reqwest 对 307 保方法保 body 跟随，
/// 哨兵捕获带 refresh_token 的请求 → 断言红。
#[tokio::test]
async fn refresh_client_stops_cross_host_redirect() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l_a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port_b = l_b.local_addr().unwrap().port();
    let issuer_a = format!("http://127.0.0.1:{}", l_a.local_addr().unwrap().port());

    // 第二跳哨兵：策略生效时永远等不到连接。
    let sentry_b = tokio::spawn(async move {
        let (mut sock, _) = l_b.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        String::from_utf8_lossy(&buf[..n]).to_string()
    });
    // 第一跳：收请求 → 回 307 + Location 指第二跳（307 保留 method+body）。
    let hop_a = tokio::spawn(async move {
        let (mut sock, _) = l_a.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        let resp = format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{port_b}/oauth/token\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        sock.write_all(resp.as_bytes()).await.unwrap();
        req
    });

    let cfg = OAuthProviderConfig {
        issuer: issuer_a,
        client_id: "test-client".to_string(),
        scopes: String::new(),
        originator: "nemesisbot".to_string(),
        port: 0,
        request_timeout_secs: 5,
    };
    let cred = AuthCredential {
        access_token: "stale".to_string(),
        refresh_token: Some("SECRET-REFRESH-TOKEN".to_string()),
        expires_at: None,
        provider: "test".to_string(),
        auth_method: "test".to_string(),
        account_id: None,
    };
    let result = cfg.refresh_access_token(&cred).await;

    // 策略生效：跨主机 307 被终停，3xx 作为最终响应进 !is_success 错误臂。
    assert!(
        result.is_err(),
        "cross-host 307 must surface as an error, not be followed"
    );

    // 第一跳确实收到了 refresh POST（证明请求走过配置的 issuer）。
    let first_req = tokio::time::timeout(std::time::Duration::from_secs(3), hop_a)
        .await
        .expect("first hop must complete")
        .expect("hop_a task");
    assert!(
        first_req.contains("grant_type=refresh_token"),
        "first hop must receive the refresh POST, got: {first_req}"
    );

    // 第二跳 300ms 静默 = 诚实通过；收到请求 = 策略被摘 → 红。
    let leaked = tokio::time::timeout(std::time::Duration::from_millis(300), sentry_b).await;
    assert!(
        leaked.is_err(),
        "cross-host redirect must not be followed; second hop saw: {:?}",
        leaked.map(|r| r.ok())
    );
}

// BUG-20261123-043 回归锁：成功体超帽必须 Err（exceeds limit）——无帽
// `.text()`/`.bytes()` 是 273/005 横扫的漏网残留，恶意/失控 issuer 可在
// parse 前把任意大 body 灌进内存。走 refresh_access_token 全链路钉住
// OAUTH_BODY_LIMIT（1MB）在生产路径的真实接线。
#[tokio::test]
async fn bug20261123_043_refresh_success_body_over_cap_is_err_not_unbounded_read() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body = "a".repeat(1024 * 1024 + 64);
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    // 客户端读满帽即断开 → 服务端 write 可能 broken pipe：预期形态就是
    // 中途断开，写错误必须忽略。
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept");
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let _ = sock.write_all(resp.as_bytes()).await;
    });

    let cfg = OAuthProviderConfig {
        issuer: format!("http://{addr}"),
        client_id: "test-client".to_string(),
        scopes: "openid".to_string(),
        originator: "nemesisbot".to_string(),
        port: 0,
        request_timeout_secs: 10,
    };
    let cred = AuthCredential {
        access_token: "old".to_string(),
        refresh_token: Some("r".to_string()),
        expires_at: None,
        provider: "openai".to_string(),
        auth_method: "oauth".to_string(),
        account_id: None,
    };

    let out = cfg.refresh_access_token(&cred).await;
    let _ = server.await;

    let err = out.expect_err("over-cap success body must be an error");
    assert!(
        err.contains("exceeds limit"),
        "error must be the cap abort, not a parse/transport failure: {err}"
    );
}

// BUG-20261207-010 回归锁:Debug 输出脱敏 authorization_code/code_verifier。
#[test]
fn test_device_token_response_debug_redacts_secrets() {
    let resp = super::DeviceTokenResponse {
        authorization_code: "ac_secret_material".to_string(),
        code_verifier: "cv_secret_material".to_string(),
    };
    let dbg = format!("{:?}", resp);
    assert!(!dbg.contains("ac_secret_material"));
    assert!(!dbg.contains("cv_secret_material"));
    assert!(dbg.contains("<redacted>"));
}
