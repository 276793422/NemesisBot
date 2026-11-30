//! [`is_bootstrap_web_credential`] 引导集判定回归。

use super::is_bootstrap_web_credential;

#[test]
fn empty_is_bootstrap() {
    assert!(is_bootstrap_web_credential(""));
}

#[test]
fn known_constant_is_bootstrap() {
    assert!(is_bootstrap_web_credential(super::BOOTSTRAP_WEB_TOKEN));
    assert!(is_bootstrap_web_credential("276793422"));
}

#[test]
fn whitespace_only_is_bootstrap() {
    assert!(is_bootstrap_web_credential("   "));
    assert!(is_bootstrap_web_credential(" 276793422 "));
}

#[test]
fn real_custom_value_is_not_bootstrap() {
    assert!(!is_bootstrap_web_credential("my-secret-token"));
    assert!(!is_bootstrap_web_credential("0"));
    assert!(!is_bootstrap_web_credential("vault:web_token"));
    assert!(!is_bootstrap_web_credential("env:NEMESIS_TOKEN"));
    assert!(!is_bootstrap_web_credential("yaml:web.auth_token"));
}
