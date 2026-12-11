//! 启动缺 key 主动提问资格判定（`startup_missing_key_no_key`）单测。
//!
//! 背景（2026-12-11 实测误报）：webchat 条目 api_key 空是正确形态
//! （引擎驱动真实网页用浏览器登录态，免 key），旧判定只看「api_key
//! 是否为空」→ 用户一启用 webchat 就被发「未配置 API key」卡。

use super::startup_missing_key_no_key;
use nemesis_config::ProviderResolution;

fn res(protocol: &str, api_key: &str) -> ProviderResolution {
    ProviderResolution {
        protocol: protocol.to_string(),
        api_key: api_key.to_string(),
        ..Default::default()
    }
}

#[test]
fn webchat_entry_with_empty_key_is_exempt() {
    // webchat 免 key 族：api_key 空 = 正确形态，不发卡。
    assert!(!startup_missing_key_no_key(Some(&res("webchat", ""))));
}

#[test]
fn api_protocols_with_empty_key_still_ask() {
    // 普通 API 协议空 key 照发卡（本判定原语义不变）。
    assert!(startup_missing_key_no_key(Some(&res("", ""))));
    assert!(startup_missing_key_no_key(Some(&res("anthropic", ""))));
    assert!(startup_missing_key_no_key(Some(&res("openai", ""))));
}

#[test]
fn filled_key_never_asks() {
    // 有 key 永不发卡（任何协议）。
    assert!(!startup_missing_key_no_key(Some(&res("webchat", "k"))));
    assert!(!startup_missing_key_no_key(Some(&res("anthropic", "k"))));
}

#[test]
fn unresolved_ref_never_asks() {
    // 条目不在场（解析 Err → None）不发卡——该形态由启动 loud warn +
    // Dashboard banner 覆盖，不属本卡射程。
    assert!(!startup_missing_key_no_key(None));
}

#[test]
fn unknown_protocol_value_not_exempt() {
    // 非法协议值不豁免（normalize 失败 → 按需 key 处理，宁可发卡）。
    assert!(startup_missing_key_no_key(Some(&res("nonsense", ""))));
}
