//! token_estimate 用例（BUG-20261229-008 下沉回归锁）。

use crate::token_estimate::estimate_tokens;

// ASCII 基准：4 chars/token（ceil），无密集补收的纯 prose。
#[test]
fn ascii_div4_baseline() {
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("abcde"), 2); // ceil(5/4)
    assert_eq!(estimate_tokens("hello world this is fine"), 6); // 23 字符 → ceil=6
}

// 常见 CJK 1.0 token/字（桶权重 4/4）——forge optimize 预算闸量纲根修的
// 锚定断言：N 字中文 ≈ N token（旧手搓 ×2 假设 0.5 token/字，松 2 倍）。
#[test]
fn common_cjk_is_one_token_per_char() {
    assert_eq!(estimate_tokens("中文字符测试"), 6); // 6 字 × weight4 / 4 = 6
    assert_eq!(estimate_tokens("你好世界"), 4);
    // 混排：CJK 按字计（2×4）+ ASCII 按 4 分之 1（3）→ weighted 11 → ceil 3。
    assert_eq!(estimate_tokens("中文abc"), 3);
}

// 罕见区保守加权（扩展 B 区 weight 16/4 = 4 token/字）。
#[test]
fn rare_cjk_supplement_weighted_conservatively() {
    // 0x20000（CJK 扩展 B）单字 → weight 16 → 16/4 = 4 token。
    let s = "\u{20000}";
    assert_eq!(estimate_tokens(s), 4);
}

// JSON 结构符补收：4 个结构符基线 4/4=1 → 实分词 4 token → 补收 3。
#[test]
fn json_structural_chars_get_dense_extra() {
    assert_eq!(estimate_tokens("{}[]"), 4);
}

// 长编码串补收：32 个字母 ceil(32/4)=8 基线 → 分段仍 8 → 无补收差额；
// 换成 32 字符 base64ish 混合（含 +/= 单字符独立成 token）才见差额。
#[test]
fn long_ascii_run_without_dense_extra() {
    let pure_letters = "a".repeat(32);
    assert_eq!(estimate_tokens(&pure_letters), 8); // 基线即分段值，无差额
}

// digit 短组补收：8 位纯数字 ceil(8/3)=3 vs 基线 2 → +1。
#[test]
fn digit_run_gets_extra() {
    assert_eq!(estimate_tokens("12345678"), 3);
}
