//! 跨主机重定向终止策略回归（S27 全量兜底扫确认缺口补位）。
//!
//! 本插件 registry_client 内联复刻了主仓单一真相源
//! `nemesis_utils::http_redirect::no_cross_host_redirect_policy`（独立
//! workspace 零主仓依赖纪律）。本测试集与真相源测试
//! `crates/nemesis-utils/src/http_redirect/tests.rs` **逐用例同口径**——
//! 两边任何一边改语义，这边红即为漂移信号（内联复刻的防漂移锚）。
//!
//! 背景语义：`sync_once` 两请求均带 `bearer_auth(token)`（rendezvous
//! 长期凭据），reqwest 默认策略跨主机重定向只剥标准四头——对端 302 会把
//! token 带到第三方主机；本策略同源跟随 / 跨源终停 / origin 缺席
//! fail-closed。

use crate::registry_client::{MAX_REDIRECT_HOPS, redirect_follow_decision, redirect_origin_key};

#[test]
fn same_origin_follows() {
    assert!(redirect_follow_decision(
        Some("https://registry.example.com:443"),
        Some("https://registry.example.com:443"),
        0
    ));
    // 路径变化不影响 origin 判定（origin 键只含 scheme/host/port）。
    assert!(redirect_follow_decision(
        Some("https://registry.example.com:443"),
        Some("https://registry.example.com:443"),
        3
    ));
}

#[test]
fn cross_origin_stops() {
    // 跨主机。
    assert!(!redirect_follow_decision(
        Some("https://registry.example.com:443"),
        Some("https://evil.example.net:443"),
        0
    ));
    // 同主机降级明文（https → http）——凭据下行面，拦。
    assert!(!redirect_follow_decision(
        Some("https://registry.example.com:443"),
        Some("http://registry.example.com:80"),
        0
    ));
    // 同主机不同端口——不同服务不同凭据接收面，拦。
    assert!(!redirect_follow_decision(
        Some("https://registry.example.com:443"),
        Some("https://registry.example.com:8443"),
        0
    ));
}

#[test]
fn missing_origin_fails_closed() {
    assert!(!redirect_follow_decision(
        None,
        Some("https://a.com:443"),
        0
    ));
    assert!(!redirect_follow_decision(
        Some("https://a.com:443"),
        None,
        0
    ));
    assert!(!redirect_follow_decision(None, None, 0));
}

#[test]
fn hop_cap_matches_reqwest_default() {
    // 与 reqwest 默认 Policy::limited(10) 同语义（真相源 BUG-20261119-191
    // 钉死的口径照搬）：hops = attempt.previous().len()，第 N 次判定 = N
    // （含初始 URL）。reqwest limited 判定是 `len() > max` → 第 10 跳
    // （hops=10）放行，第 11 次判定（hops=11）终停。
    assert!(redirect_follow_decision(
        Some("https://a.com:443"),
        Some("https://a.com:443"),
        MAX_REDIRECT_HOPS - 1
    ));
    assert!(redirect_follow_decision(
        Some("https://a.com:443"),
        Some("https://a.com:443"),
        MAX_REDIRECT_HOPS
    ));
    assert!(!redirect_follow_decision(
        Some("https://a.com:443"),
        Some("https://a.com:443"),
        MAX_REDIRECT_HOPS + 1
    ));
}

#[test]
fn origin_key_covers_default_ports() {
    let u = reqwest::Url::parse("https://registry.example.com").unwrap();
    assert_eq!(
        redirect_origin_key(&u).as_deref(),
        Some("https://registry.example.com:443")
    );
    let u = reqwest::Url::parse("http://registry.example.com:8080/x").unwrap();
    assert_eq!(
        redirect_origin_key(&u).as_deref(),
        Some("http://registry.example.com:8080")
    );
    // 无 host（如 mailto:x@y.z）→ None → fail-closed。
    let u = reqwest::Url::parse("mailto:x@y.z").unwrap();
    assert_eq!(redirect_origin_key(&u), None);
}
