//! [`upgrade_origin_allowed`] / [`bootstrap_driveby_allowed`] 判定回归
//! （BUG-20261130-093）。

use super::{bootstrap_driveby_allowed, upgrade_origin_allowed};

#[test]
fn absent_origin_allows() {
    // 非浏览器客户端（SDK/CLI/tungstenite 测试客户端）恒放行。
    assert!(upgrade_origin_allowed(None, Some("127.0.0.1:49000")));
    assert!(upgrade_origin_allowed(None, None));
    assert!(upgrade_origin_allowed(Some(""), Some("127.0.0.1:49000")));
    assert!(upgrade_origin_allowed(Some("   "), Some("127.0.0.1:49000")));
}

#[test]
fn malformed_origin_rejects() {
    // 无 :// 非法 Origin / 空 authority：诚实拒绝。
    assert!(!upgrade_origin_allowed(
        Some("evil.example"),
        Some("127.0.0.1:49000")
    ));
    assert!(!upgrade_origin_allowed(
        Some("http://"),
        Some("127.0.0.1:49000")
    ));
}

#[test]
fn origin_without_host_header_rejects() {
    // 有 Origin 无 Host：fail-closed。
    assert!(!upgrade_origin_allowed(
        Some("http://127.0.0.1:49000"),
        None
    ));
}

#[test]
fn exact_authority_match_allows() {
    assert!(upgrade_origin_allowed(
        Some("http://127.0.0.1:49000"),
        Some("127.0.0.1:49000")
    ));
    assert!(upgrade_origin_allowed(
        Some("https://my.host.example"),
        Some("my.host.example")
    ));
    // host 大小写不敏感。
    assert!(upgrade_origin_allowed(
        Some("http://LOCALHOST:49000"),
        Some("localhost:49000")
    ));
}

#[test]
fn cross_origin_rejects() {
    assert!(!upgrade_origin_allowed(
        Some("http://evil.example"),
        Some("127.0.0.1:49000")
    ));
    // 前缀近邻不命中（localhost.evil.com ≠ localhost）。
    assert!(!upgrade_origin_allowed(
        Some("http://localhost.evil.com:49000"),
        Some("127.0.0.1:49000")
    ));
    // 非别名回环邻址：0.0.0.2 不在别名集，拒绝。
    assert!(!upgrade_origin_allowed(
        Some("http://127.0.0.2:49000"),
        Some("127.0.0.1:49000")
    ));
    // 同 host 不同端口：拒绝。
    assert!(!upgrade_origin_allowed(
        Some("http://localhost:1234"),
        Some("localhost:49000")
    ));
    // 同回环拼写不同端口：拒绝。
    assert!(!upgrade_origin_allowed(
        Some("http://localhost:1234"),
        Some("127.0.0.1:49000")
    ));
}

#[test]
fn loopback_alias_equivalence_allows() {
    // 同一监听的不同拼法（端口相等）。
    assert!(upgrade_origin_allowed(
        Some("http://localhost:49000"),
        Some("127.0.0.1:49000")
    ));
    assert!(upgrade_origin_allowed(
        Some("http://127.0.0.1:49000"),
        Some("localhost:49000")
    ));
    assert!(upgrade_origin_allowed(
        Some("http://[::1]:49000"),
        Some("127.0.0.1:49000")
    ));
    assert!(upgrade_origin_allowed(
        Some("http://localhost:49001"),
        Some("[::1]:49001")
    ));
}

#[test]
fn driveby_gate_policy() {
    // 引导态（空 token）：闸开——跨源拒、同源放、无 Origin 放。
    assert!(!bootstrap_driveby_allowed(
        "",
        Some("http://evil.example"),
        Some("127.0.0.1:49000")
    ));
    assert!(bootstrap_driveby_allowed(
        "",
        Some("http://127.0.0.1:49000"),
        Some("127.0.0.1:49000")
    ));
    assert!(bootstrap_driveby_allowed("", None, Some("127.0.0.1:49000")));
    // 引导态（已知常量）：同款。
    assert!(!bootstrap_driveby_allowed(
        "276793422",
        Some("http://evil.example"),
        Some("127.0.0.1:49000")
    ));
    // 正式凭据态：闸关——恒放行（token 即访问控制，代理拓扑兼容）。
    assert!(bootstrap_driveby_allowed(
        "my-secret",
        Some("http://evil.example"),
        Some("127.0.0.1:49000")
    ));
    assert!(bootstrap_driveby_allowed(
        "vault:web_token",
        Some("http://evil.example"),
        None
    ));
}
