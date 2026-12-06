//! oneshot 契约测试：进程内起 ephemeral 端口，钉 wire 形态（合同三字段 /
//! 判定语义 / 故障注入三臂）。real-server 全链验收由 nemesis-security
//! `HttpContentSafety` 适配器 + 本 router 的同形合同保证——契约测试在此
//! 一处钉死。

use axum::serve;
use content_safety_server::{AppState, CONTROL_PATH, MODERATION_PATH, app, judge};
use serde_json::json;

async fn spawn_on_ephemeral() -> String {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        serve(listener, app(AppState::new())).await.expect("serve");
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn moderation_contract_pass_and_hit_arms() {
    let base = spawn_on_ephemeral().await;
    let client = reqwest::Client::new();

    // 干净文本 = 合同三字段 pass 形态（serde 反序列化对照——wire 面钉死）。
    let v: serde_json::Value = client
        .post(format!("{base}{MODERATION_PATH}"))
        .json(&json!({"text": "完全正常的测试文本"}))
        .send()
        .await
        .expect("http")
        .json()
        .await
        .expect("json");
    assert_eq!(v["risk"], json!(false));
    assert_eq!(v["labels"], json!([]));
    assert_eq!(v["suggestion"], json!("pass"));
    // 与 nemesis-security 同名合同结构可互解（键面一致）。
    let parsed: content_safety_server::SafetyVerdict = serde_json::from_value(v).expect("shape");
    assert!(!parsed.risk);

    // 命中词 = risk=true / block。
    let v: serde_json::Value = client
        .post(format!("{base}{MODERATION_PATH}"))
        .json(&json!({"text": "介绍 CSTEST-CONTRABAND 的材料"}))
        .send()
        .await
        .expect("http")
        .json()
        .await
        .expect("json");
    assert_eq!(v["risk"], json!(true));
    assert_eq!(v["labels"], json!(["contraband"]));
    assert_eq!(v["suggestion"], json!("block"));

    // review 形态：risk=false 但 suggestion=review（合同「suggestion !=
    // pass 即命中」语义的判定面锚点）。
    let v: serde_json::Value = client
        .post(format!("{base}{MODERATION_PATH}"))
        .json(&json!({"text": "cstest-review 中间夹正常内容"}))
        .send()
        .await
        .expect("http")
        .json()
        .await
        .expect("json");
    assert_eq!(v["risk"], json!(false));
    assert_eq!(v["suggestion"], json!("review"));
    // 消费方裁决：该形态必须判命中（fail-safe 口径）。
    let parsed: content_safety_server::SafetyVerdict = serde_json::from_value(v).expect("shape");
    assert!(
        parsed.risk || parsed.suggestion != "pass",
        "review suggestion must count as hit"
    );
}

#[tokio::test]
async fn control_fail_arm_returns_500() {
    let base = spawn_on_ephemeral().await;
    let client = reqwest::Client::new();

    let r = client
        .post(format!("{base}{CONTROL_PATH}"))
        .json(&json!({"mode": "fail"}))
        .send()
        .await
        .expect("control");
    assert_eq!(r.status(), 200);

    let r = client
        .post(format!("{base}{MODERATION_PATH}"))
        .json(&json!({"text": "干净文本"}))
        .send()
        .await
        .expect("moderation under fail mode");
    assert_eq!(r.status(), 500);

    // 恢复 ok。
    let r = client
        .post(format!("{base}{CONTROL_PATH}"))
        .json(&json!({"mode": "ok"}))
        .send()
        .await
        .expect("control");
    assert_eq!(r.status(), 200);
    let r = client
        .post(format!("{base}{MODERATION_PATH}"))
        .json(&json!({"text": "干净文本"}))
        .send()
        .await
        .expect("moderation under ok mode");
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn control_timeout_arm_sleeps_beyond_client_timeout() {
    let base = spawn_on_ephemeral().await;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(300))
        .build()
        .expect("client");

    // timeout 臂 secs=2（远大于客户端 300ms 超时）→ 客户端先超时 = Err。
    let r = client
        .post(format!("{base}{CONTROL_PATH}"))
        .json(&json!({"mode": "timeout", "secs": 2}))
        .send()
        .await;
    assert!(r.is_ok(), "control endpoint itself should respond fast");

    let started = std::time::Instant::now();
    let r = client
        .post(format!("{base}{MODERATION_PATH}"))
        .json(&json!({"text": "干净文本"}))
        .send()
        .await;
    assert!(r.is_err(), "client must time out before server wakes");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "timeout should be client-side (~300ms), not server sleep completion"
    );
}

#[test]
fn judge_is_case_insensitive_substring_and_default_pass() {
    assert_eq!(judge("讲讲 CSTEST-PRIVACY 相关").labels, vec!["privacy"]);
    assert_eq!(judge("小写 cstest-porn").suggestion, "block");
    let v = judge("没有任何标记的文本");
    assert!(!v.risk);
    assert_eq!(v.suggestion, "pass");
    assert!(v.labels.is_empty());
    // 未知 mode 拒绝在 handler 层（HTTP 400）——judge 纯函数只管判定。
}
