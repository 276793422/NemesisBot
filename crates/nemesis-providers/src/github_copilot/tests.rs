use super::*;

#[test]
fn test_messages_to_prompt() {
    let provider = GitHubCopilotProvider::new(GitHubCopilotConfig::default());
    let messages = vec![
        Message {
            role: "user".to_string(),
            content: "Hello".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        },
        Message {
            role: "assistant".to_string(),
            content: "Hi there".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        },
    ];
    let prompt = provider.messages_to_prompt(&messages);
    let parsed: Vec<serde_json::Value> = serde_json::from_str(&prompt).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0]["role"], "user");
    assert_eq!(parsed[1]["role"], "assistant");
}

#[test]
fn test_config_default() {
    let config = GitHubCopilotConfig::default();
    assert_eq!(config.connect_mode, "grpc");
    assert_eq!(config.default_model, DEFAULT_COPILOT_MODEL);
    // BUG-20261120-014：lane 默认 120 → 600（P3A 全 lane 统一）。
    assert_eq!(config.timeout_secs, 600);
}

#[test]
fn test_default_model_constant() {
    assert_eq!(DEFAULT_COPILOT_MODEL, "gpt-4.1");
}

// -- Additional tests --

#[test]
fn test_github_copilot_config_serialization_roundtrip() {
    let config = GitHubCopilotConfig {
        uri: "https://copilot.example.com".into(),
        connect_mode: "http".into(),
        default_model: "gpt-4".into(),
        timeout_secs: 60,
    };
    let json = serde_json::to_string(&config).unwrap();
    let back: GitHubCopilotConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(back.uri, "https://copilot.example.com");
    assert_eq!(back.connect_mode, "http");
    assert_eq!(back.default_model, "gpt-4");
    assert_eq!(back.timeout_secs, 60);
}

#[test]
fn test_github_copilot_config_deserialization_defaults() {
    let json = r#"{}"#;
    let config: GitHubCopilotConfig = serde_json::from_str(json).unwrap();
    assert!(config.uri.is_empty());
    assert!(config.connect_mode.is_empty());
    assert!(config.default_model.is_empty());
    // BUG-20261120-014：serde default 同步对齐 600（P3A 全 lane 统一）。
    assert_eq!(config.timeout_secs, 600);
}

#[test]
fn test_github_copilot_config_deserialization_with_timeout() {
    let json = r#"{"timeout_secs": 30}"#;
    let config: GitHubCopilotConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.timeout_secs, 30);
}

#[test]
fn test_messages_to_prompt_single_message() {
    let provider = GitHubCopilotProvider::new(GitHubCopilotConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: "Hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: std::collections::HashMap::new(),
    }];
    let prompt = provider.messages_to_prompt(&messages);
    let parsed: Vec<serde_json::Value> = serde_json::from_str(&prompt).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0]["role"], "user");
    assert_eq!(parsed[0]["content"], "Hello");
}

#[test]
fn test_messages_to_prompt_empty() {
    let provider = GitHubCopilotProvider::new(GitHubCopilotConfig::default());
    let messages: Vec<Message> = vec![];
    let prompt = provider.messages_to_prompt(&messages);
    let parsed: Vec<serde_json::Value> = serde_json::from_str(&prompt).unwrap();
    assert!(parsed.is_empty());
}

#[test]
fn test_provider_name_and_default_model() {
    let provider = GitHubCopilotProvider::new(GitHubCopilotConfig::default());
    assert_eq!(provider.name(), "github-copilot");
    assert_eq!(provider.default_model(), DEFAULT_COPILOT_MODEL);
}

#[test]
fn test_config_default_values() {
    let config = GitHubCopilotConfig::default();
    assert!(config.uri.is_empty());
    assert_eq!(config.connect_mode, "grpc");
    assert_eq!(config.default_model, DEFAULT_COPILOT_MODEL);
    // BUG-20261120-014：lane 默认 120 → 600（P3A 全 lane 统一）。
    assert_eq!(config.timeout_secs, 600);
}

use std::collections::HashMap;

// ===========================================================================
// 补测：chat() HTTP 矩阵（wiremock，uri 可配）
// ===========================================================================

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn gh_messages() -> Vec<Message> {
    vec![Message {
        role: "user".to_string(),
        content: "hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }]
}

#[tokio::test]
async fn test_w4c_gh_chat_success_via_configured_uri() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/copilot/chat"))
        .respond_with(ResponseTemplate::new(200).set_body_string("copilot says hi"))
        .mount(&server)
        .await;

    let provider = GitHubCopilotProvider::new(GitHubCopilotConfig {
        uri: server.uri(),
        connect_mode: String::new(),
        default_model: "ghp-m".to_string(),
        timeout_secs: 10,
    });
    let resp = provider
        .chat(&gh_messages(), &[], "ignored", &ChatOptions::default())
        .await
        .unwrap();
    assert_eq!(resp.content, "copilot says hi");
    assert_eq!(resp.finish_reason, "stop");
}

#[tokio::test]
async fn test_w4c_gh_chat_error_status_maps_failover() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/copilot/chat"))
        .respond_with(ResponseTemplate::new(503).set_body_string("overloaded"))
        .mount(&server)
        .await;

    let provider = GitHubCopilotProvider::new(GitHubCopilotConfig {
        uri: server.uri(),
        connect_mode: String::new(),
        default_model: "ghp-m".to_string(),
        timeout_secs: 10,
    });
    let err = provider
        .chat(&gh_messages(), &[], "m", &ChatOptions::default())
        .await
        .unwrap_err();
    assert!(matches!(err, FailoverError::Overloaded { .. }));
}

#[test]
fn test_w4c_gh_messages_to_prompt_serializes_roles() {
    let provider = GitHubCopilotProvider::new(GitHubCopilotConfig::default());
    let p = provider.messages_to_prompt(&gh_messages());
    let v: serde_json::Value = serde_json::from_str(&p).unwrap();
    assert_eq!(v[0]["role"], "user");
    assert_eq!(v[0]["content"], "hello");
}

// NB-123 同族收口（2026-12-02 批 A）：本 lane 只有 client 级 .timeout()，
// chunk() 读循环上游静默停流时永久挂死——读侧墙钟到线必须产 Timeout。
#[tokio::test]
async fn test_github_copilot_body_stall_hits_wall_clock_deadline() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // 先读掉请求头（\r\n\r\n 为止）再写响应——规范 HTTP 时序。
        let mut req = vec![0u8; 8192];
        let _ = sock.read(&mut req).await;
        sock.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
        )
        .await
        .unwrap();
        let first = b"{\"content\": \"par";
        sock.write_all(format!("{:x}\r\n", first.len()).as_bytes())
            .await
            .unwrap();
        sock.write_all(first).await.unwrap();
        sock.write_all(b"\r\n").await.unwrap();
        let _ = sock.flush().await;
        tokio::time::sleep(std::time::Duration::from_secs(120)).await;
    });

    let provider = GitHubCopilotProvider::new(GitHubCopilotConfig {
        uri: format!("http://{addr}"),
        connect_mode: String::new(),
        default_model: "copilot-model".to_string(),
        timeout_secs: 2,
    });
    let messages = vec![Message::text("user", "hi")];
    let wait = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let result = tokio::time::timeout_at(
        wait,
        provider.chat(&messages, &[], "m", &ChatOptions::default()),
    )
    .await
    .unwrap_or_else(|_| panic!("挂死流既未完成也未报错（15s 墙钟失效）"));
    match result.unwrap_err() {
        FailoverError::Timeout { provider, model } => {
            assert_eq!(provider, "github-copilot");
            assert_eq!(model, "copilot-model");
        }
        other => panic!("预期 Timeout，得到 {other:?}"),
    }
}
