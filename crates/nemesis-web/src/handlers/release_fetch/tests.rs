use super::redacted_reqwest_error;

// BUG-20261202-037：reqwest 错误 Display 原样嵌请求 URL——query 串凭据
// （`?key=`/`?token=`）随之落 tracing 日志与 WSAPI 回显；userinfo 经实
// 证 reqwest 0.12.28 三条错误路径（connect/TLS/send）均已剥除，helper
// 的 userinfo 脱敏分支为版本行为差异的防御层。
//
// 测试形态（环境边界）：helper 直测拿真实 reqwest 错误对象（回环 1 端口
// 连接拒绝）——10061 错误的 Display 同样嵌完整请求 URL+query，脱敏断言
// 有效。fetch_response/read_capped 真实链路红证在本机不可行（本机测试
// 进程内 reqwest 连 127.0.0.1 任意端口一律 10061 被拒——裸 TcpStream 同
// 地址可通，no_proxy/multi_thread flavor 均排除，环境特异非代码问题）；
// 位点接线由三处 map_err 同构调用 + 提交 diff 保证。

/// 真实 reqwest 错误钉测（回环 1 端口连接拒绝：确定性失败，零外网依赖）。
/// query 凭据必须被脱为 `?<redacted>`，凭据原值不得进错误串。
#[tokio::test]
async fn reqwest_error_string_redacts_query_credentials() {
    let err = reqwest::get("https://127.0.0.1:1/pkg.zip?key=secret-token-123")
        .await
        .expect_err("回环 1 端口必须连接失败");
    let msg = redacted_reqwest_error(err);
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

/// userinfo 形态（版本行为差异防御层）：即使 reqwest 某版本不再剥
/// userinfo，helper 也必须脱掉（真值脱敏走真相源 `***@` 形态）。
#[tokio::test]
async fn reqwest_error_string_redacts_userinfo_credentials() {
    let err = reqwest::get("https://user:hunter2@127.0.0.1:1/pkg.zip")
        .await
        .expect_err("回环 1 端口必须连接失败");
    let msg = redacted_reqwest_error(err);
    assert!(!msg.contains("hunter2"), "口令不得进错误串：{msg}");
    assert!(!msg.contains("user@"), "userinfo 原值不得进错误串：{msg}");
}

/// 无 userinfo/query 的普通 URL：原样保留排障价值。
#[tokio::test]
async fn reqwest_error_string_keeps_plain_url() {
    let err = reqwest::get("https://127.0.0.1:1/pkg.zip")
        .await
        .expect_err("回环 1 端口必须连接失败");
    let msg = redacted_reqwest_error(err);
    assert!(
        msg.contains("https://127.0.0.1:1/pkg.zip"),
        "无凭据的 URL 必须原样保留供排障：{msg}"
    );
}
