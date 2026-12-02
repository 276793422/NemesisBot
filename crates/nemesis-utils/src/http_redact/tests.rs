use super::reqwest_error_for_log;

// BUG-20261202-037：reqwest 错误串嵌 URL——query 凭据脱敏真相源钉测。
// 真实 reqwest 错误对象（回环 1 端口连接拒绝：确定性失败，零外网依赖；
// 10061 错误的 Display 同样嵌完整请求 URL+query，脱敏断言有效）。

#[tokio::test]
async fn error_for_log_redacts_query_credentials() {
    let err = reqwest::get("https://127.0.0.1:1/pkg.zip?key=secret-token-123")
        .await
        .expect_err("回环 1 端口必须连接失败");
    let msg = reqwest_error_for_log(&err);
    assert!(
        !msg.contains("secret-token-123"),
        "query 凭据不得进错误串：{msg}"
    );
    assert!(msg.contains("?<redacted>"), "必须补脱敏 query 形态：{msg}");
    assert!(
        msg.contains("https://127.0.0.1:1/pkg.zip"),
        "主机与路径保留排障价值：{msg}"
    );
}

#[tokio::test]
async fn error_for_log_redacts_userinfo_credentials() {
    // userinfo 形态（版本行为差异防御层）：reqwest 0.12.28 三路错误已剥
    // userinfo，此处断言「原值不出现」——即使某版本回退不剥，真相源也拦。
    let err = reqwest::get("https://user:hunter2@127.0.0.1:1/pkg.zip")
        .await
        .expect_err("回环 1 端口必须连接失败");
    let msg = reqwest_error_for_log(&err);
    assert!(!msg.contains("hunter2"), "口令不得进错误串：{msg}");
    assert!(!msg.contains("user@"), "userinfo 原值不得进错误串：{msg}");
}

#[tokio::test]
async fn error_for_log_keeps_plain_url() {
    let err = reqwest::get("https://127.0.0.1:1/pkg.zip")
        .await
        .expect_err("回环 1 端口必须连接失败");
    let msg = reqwest_error_for_log(&err);
    assert!(
        msg.contains("https://127.0.0.1:1/pkg.zip"),
        "无凭据的 URL 必须原样保留供排障：{msg}"
    );
}
