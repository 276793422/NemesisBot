//! BUG-20261228-106 回归锁：导航 scheme 白名单闸矩阵。

use super::validate_browser_navigate_url;

#[test]
fn allows_http_https_and_about_blank() {
    validate_browser_navigate_url("https://a.com/page").unwrap();
    validate_browser_navigate_url("http://127.0.0.1:8080/x?y=1#z").unwrap();
    // scheme 大小写不敏感（WHATWG：scheme 归一小写）。
    validate_browser_navigate_url("HTTP://A.COM").unwrap();
    validate_browser_navigate_url("HtTpS://x.test/path").unwrap();
    validate_browser_navigate_url("about:blank").unwrap();
    validate_browser_navigate_url("ABOUT:BLANK").unwrap();
    // 首尾空白容忍（WHATWG 剥前导/尾随空格）。
    validate_browser_navigate_url("  https://a.com  ").unwrap();
}

#[test]
fn rejects_local_and_privileged_schemes() {
    // file:// 是本 BUG 的攻击形态：浏览器进程读任意本地文件 + extract_text
    // 回流 = 工作区围栏旁路。
    validate_browser_navigate_url("file:///C:/Users/x/secret.txt").unwrap_err();
    validate_browser_navigate_url("file:/etc/passwd").unwrap_err();
    validate_browser_navigate_url("FILE:///etc/hosts").unwrap_err();
    // javascript: 在页面 origin 内执行任意脚本（动页面凭据态）。
    validate_browser_navigate_url("javascript:alert(1)").unwrap_err();
    // 浏览器内部页面 / 其他协议。
    validate_browser_navigate_url("chrome://settings").unwrap_err();
    validate_browser_navigate_url("edge://version").unwrap_err();
    validate_browser_navigate_url("ftp://x/y").unwrap_err();
    validate_browser_navigate_url("data:text/html,<h1>x</h1>").unwrap_err();
    validate_browser_navigate_url("about:config").unwrap_err();
    validate_browser_navigate_url("blob:https://a.com/uuid").unwrap_err();
}

#[test]
fn rejects_malformed_and_lookalike_forms() {
    // 无 scheme / 协议相对 / 非 // 形态。
    validate_browser_navigate_url("").unwrap_err();
    validate_browser_navigate_url("   ").unwrap_err();
    validate_browser_navigate_url("//example.com").unwrap_err();
    validate_browser_navigate_url("http:example.com").unwrap_err();
    validate_browser_navigate_url("https:example.com").unwrap_err();
    // 前缀必须从 0 开始（"xhttp://" 不是 http scheme）。
    validate_browser_navigate_url("xhttp://a.com").unwrap_err();
    // 同形异码（Cyrillic ѕ）不得绕过前缀比对。
    validate_browser_navigate_url("http\u{0455}://a.com").unwrap_err();
    // 前缀中间断开（控制字符）不得绕过。
    validate_browser_navigate_url("ht\ttp://a.com").unwrap_err();
}
