//! A.3a 来源归因（compliance 增强包）测试——只在 feature=compliance 下
//! 编译（web.rs `#[cfg(all(test, feature = "compliance"))]` 守卫）。
//!
//! 覆盖：归因头形态（三段齐备 + RFC3339 可解析 + 空行收尾）/ domain 提取
//! （端口剥离、userinfo 分离、大小写归一、IP 字面量保留）/ 成功包装
//! （头在前 + 原文逐字节保留）/ lossy UTF-8 语义保持。

use super::*;

// 归因头形态：url/domain/fetched_at 三段齐备 + 以空行收尾与正文分隔；
// fetched_at 必须是可解析 RFC3339（含 T 分隔与时区偏移）。
#[test]
fn attribution_header_shape() {
    let h = attribution_header("https://example.com/doc?a=1");
    assert!(
        h.starts_with(
            "[来源归因] url=https://example.com/doc?a=1 | domain=example.com | fetched_at="
        ),
        "头形态不符: {h}"
    );
    assert!(h.ends_with("\n\n"), "头必须以空行收尾（与正文分隔）: {h}");
    let ts = h
        .split("fetched_at=")
        .nth(1)
        .expect("fetched_at 段存在")
        .trim_end();
    assert!(ts.contains('T'), "RFC3339 必须含 T 分隔: {ts}");
    assert!(
        chrono::DateTime::parse_from_rfc3339(ts).is_ok(),
        "fetched_at 必须是可解析 RFC3339: {ts}"
    );
}

// domain 提取：端口剥离、userinfo 解析期分离、大小写归一（WHATWG）、
// IP 字面量原样保留（domain 语义=host，不解析归属）。
#[test]
fn attribution_header_domain_extraction() {
    let h = attribution_header("https://EXAMPLE.com:8443/x");
    assert!(h.contains("domain=example.com"), "端口剥离+小写归一: {h}");
    let h = attribution_header("https://user@example.com/doc");
    assert!(h.contains("domain=example.com"), "userinfo 分离: {h}");
    assert!(
        h.contains("url=https://user@example.com/doc"),
        "url 段保留完整规范形态: {h}"
    );
    let h = attribution_header("http://8.8.8.8/dns-query");
    assert!(h.contains("domain=8.8.8.8"), "IP 字面量原样保留: {h}");
}

// 成功包装：归因头在前 + 原文逐字节保留在后 + 头/正文之间无额外改动。
#[test]
fn success_result_prepends_attribution_and_preserves_content() {
    let body = "原始正文内容\n第二行 <html>body</html>";
    let r = success_result("https://example.com/doc", body.as_bytes());
    assert!(!r.is_error);
    let out = r.for_llm.as_str();
    assert!(out.starts_with("[来源归因] "), "必须以归因头开头: {out}");
    assert!(out.ends_with(body), "原文必须逐字节保留在尾部: {out}");
    let (header, rest) = out.split_once("\n\n").expect("头/正文空行分隔");
    assert!(
        header.starts_with("[来源归因] "),
        "分隔前只有头一行: {header}"
    );
    assert_eq!(rest, body, "头之后即原文（无额外改动）");
}

// 非 UTF-8 序列照旧 U+FFFD 诚实降级——归因头不改变既有 lossy 语义。
#[test]
fn success_result_preserves_lossy_utf8_semantics() {
    let r = success_result("https://example.com/b", &[0xFF, b'o', b'k']);
    let out = r.for_llm.as_str();
    let body_start = out.split_once("\n\n").expect("分隔").1;
    assert_eq!(body_start, "\u{FFFD}ok", "lossy 语义保持: {out:?}");
}
