//! Emitter 稳定窗 + 标记守卫测试（独立文件；生产文件只留
//! `#[cfg(test)] mod tests;`）。

use crate::emitter::{Emitter, Tick, marker_safe_len};
use crate::openai::REWRITE_NOTE;

// ---------------------------------------------------------------------
// 稳定窗
// ---------------------------------------------------------------------

#[test]
fn stable_window_gates_delivery_until_anchor_survives() {
    let mut e = Emitter::new(1000);
    // 首个快照无锚点（未存续超窗）→ 不投。
    assert_eq!(e.tick(0, "abc"), Tick::None);
    assert_eq!(e.tick(400, "abc"), Tick::None);
    // 存续满 1000ms → 锚点生效，全量投出。
    assert_eq!(e.tick(1000, "abc"), Tick::Append("abc".into()));
    // 新增量刚出现（0ms 存续）→ 不投。
    assert_eq!(e.tick(1400, "abcd"), Tick::None);
    // 增量也存续满窗 → 投出（锚点推进）。
    assert_eq!(e.tick(2400, "abcd"), Tick::Append("d".into()));
}

#[test]
fn zero_stable_ms_emits_immediately() {
    let mut e = Emitter::new(0);
    assert_eq!(e.tick(0, "abc"), Tick::Append("abc".into()));
    assert_eq!(e.tick(1, "abcd"), Tick::Append("d".into()));
}

#[test]
fn append_only_concatenation_reconstructs_text() {
    let mut e = Emitter::new(1000);
    let mut acc = String::new();
    // 语义：锚点前缀之外的新增量自身也要存续满窗才投（锚点只证明
    // 「此前已见过的文本」稳定，延长段未经存续验证）。每个延长段在
    // 出现满 1000ms 后的下一次 tick 投出。
    for (t, text, tick) in [
        (0u64, "abc", Tick::None),
        (1000, "abc", Tick::Append("abc".into())),
        (2000, "abcd", Tick::None),
        (3000, "abcd", Tick::Append("d".into())),
        (4000, "abcdef", Tick::None),
        (5000, "abcdef", Tick::Append("ef".into())),
    ] {
        assert_eq!(e.tick(t, text), tick, "t={t}");
        if let Tick::Append(d) = tick {
            acc.push_str(&d);
        }
    }
    assert_eq!(acc, "abcdef", "增量拼接 == 最终全文");
}

// ---------------------------------------------------------------------
// 标记守卫（marker_safe_len 直测）
// ---------------------------------------------------------------------

#[test]
fn unclosed_fence_holds_from_line_start() {
    assert_eq!(marker_safe_len("abc\n```rs\ncode"), 4);
    // ~~~ 同族。
    assert_eq!(marker_safe_len("x\n~~~py\n1"), 2);
}

#[test]
fn closed_fence_is_skipped_as_opaque() {
    // 围栏已闭合：整段越过，之后的内容正常放行（其中标记字符不误扣）。
    assert_eq!(marker_safe_len("```rs\ncode\n```\ntail"), 19);
    // 围栏内容里的 `**` 不误判（整段不透明跳过）。
    assert_eq!(marker_safe_len("```\n**bold** in code\n```\nafter"), 30);
}

#[test]
fn inline_backtick_run_semantics() {
    // 未闭合 → 扣在起始反引号处。
    assert_eq!(marker_safe_len("see `code"), 4);
    // 已闭合（同长 run）→ 越过。
    assert_eq!(marker_safe_len("see `code` ok"), 13);
    // 长 run 不闭合短 run（CommonMark 语义）。
    assert_eq!(marker_safe_len("a `x`` y"), 2);
}

#[test]
fn double_char_emphasis_holds_until_close() {
    assert_eq!(marker_safe_len("a **b"), 2);
    assert_eq!(marker_safe_len("a **b** c"), 9);
    assert_eq!(marker_safe_len("a ~~x~~ y"), 9);
    assert_eq!(marker_safe_len("a __u__ b"), 9);
    // 单字符不设防（斜体误判率高，刻意边界）。
    assert_eq!(marker_safe_len("x * y"), 5);
}

#[test]
fn math_markers_and_currency() {
    assert_eq!(marker_safe_len("a $$x"), 2, "$$ 未闭合扣");
    assert_eq!(marker_safe_len("a $$x$$ b"), 9, "$$ 闭合越过");
    assert_eq!(marker_safe_len("a $x$ b"), 7, "单 $ 行内数学闭合");
    assert_eq!(marker_safe_len("$5 is five"), 10, "币值 $数字 不扣");
    assert_eq!(marker_safe_len("a $x b"), 2, "$x 无闭合 = 未闭合数学 → 扣");
    assert_eq!(marker_safe_len("a $ x"), 5, "$ 后空白不视为数学开");
}

#[test]
fn link_and_image_forms_hold_at_opener() {
    assert_eq!(marker_safe_len("see [doc"), 4, "未闭合 [ 扣在开括号");
    // 完整裸链接渲染后 URL 消失（innerText 不回传 URL）→ 恒扣，finish 兜底。
    assert_eq!(marker_safe_len("see [doc](http://u)"), 4);
    // 图片（含前置 !）扣在 ! 处。
    assert_eq!(marker_safe_len("![alt"), 0);
    // ] 后跟 [ = 引用/脚注形态 → 扣。
    assert_eq!(marker_safe_len("a [x][y] b"), 2);
    // 已是纯文本形态（] 后无 ( [）→ 越过不扣。
    assert_eq!(marker_safe_len("a [x] b"), 7);
}

#[test]
fn line_start_block_markers_hold() {
    assert_eq!(marker_safe_len("# Title"), 0);
    assert_eq!(marker_safe_len("###### h6"), 0);
    assert_eq!(marker_safe_len("- item"), 0);
    assert_eq!(marker_safe_len("* item"), 0);
    assert_eq!(marker_safe_len("+ item"), 0);
    assert_eq!(marker_safe_len("> quote"), 0);
    assert_eq!(marker_safe_len("| a | b |"), 0);
    assert_eq!(marker_safe_len("---"), 0);
    assert_eq!(marker_safe_len("***"), 0);
    assert_eq!(marker_safe_len("___"), 0);
    assert_eq!(marker_safe_len("==="), 0, "setext 下划线行");
    assert_eq!(marker_safe_len("1. item"), 0);
    assert_eq!(marker_safe_len("42) item"), 0);
}

#[test]
fn lookalike_text_not_held() {
    // 中线连字符 / 单星号非行首 → 不扣。
    assert_eq!(marker_safe_len("a - b"), 5);
    assert_eq!(marker_safe_len("a * b"), 5);
    // 行首小数（数字后跟 . 但非空白）→ 有序列表误判不成立。
    assert_eq!(marker_safe_len("3.14 is pi"), 10);
    // 7+ 位数字不构成有序列表标记。
    assert_eq!(marker_safe_len("1234567890 x"), 12);
    // 转义字符跳过。
    assert_eq!(marker_safe_len("\\*not bold"), 10);
    // 纯文本全放行。
    assert_eq!(marker_safe_len("hello world"), 11);
    assert_eq!(marker_safe_len(""), 0);
}

#[test]
fn trailing_whitespace_holds() {
    assert_eq!(marker_safe_len("hello  "), 5, "尾随空白扣（硬换行前奏）");
    assert_eq!(marker_safe_len("hello\t"), 5);
    assert_eq!(marker_safe_len("hello\n"), 6, "换行符本身稳定不扣");
}

// ---------------------------------------------------------------------
// Emitter × marker 守卫联动
// ---------------------------------------------------------------------

#[test]
fn emitter_respects_marker_hold_then_finish_flushes() {
    let mut e = Emitter::new(0);
    // 稳定区到 10，但未闭合围栏扣在行首 6 → 只投 "count:\n"。
    assert_eq!(e.tick(0, "count:\n```"), Tick::Append("count:\n".into()));
    // 围栏仍未闭合 → 无新增。
    assert_eq!(e.tick(1, "count:\n```x"), Tick::None);
    // finish 无视守卫：最终快照为唯一真相，余量全放行。
    assert_eq!(
        e.finish("count:\n```x\nend"),
        Tick::Append("```x\nend".into())
    );
}

#[test]
fn trailing_whitespace_gated_in_stream() {
    let mut e = Emitter::new(0);
    assert_eq!(e.tick(0, "hello  "), Tick::Append("hello".into()));
    assert_eq!(e.finish("hello  "), Tick::Append("  ".into()));
}

// ---------------------------------------------------------------------
// 改写对账（闪烁守卫）
// ---------------------------------------------------------------------

#[test]
fn rewrite_requires_divergence_persistence() {
    let mut e = Emitter::new(500);
    assert_eq!(e.tick(0, "hello"), Tick::None);
    assert_eq!(e.tick(600, "hello"), Tick::Append("hello".into()));
    assert_eq!(e.tick(700, "hello world"), Tick::None);
    // 瞬时分歧（闪烁开始）→ 不认账。
    assert_eq!(e.tick(800, "HELLO world"), Tick::None);
    // 回到已投递前缀（闪烁消退）→ 撤销分歧，无改写。
    assert_eq!(e.tick(900, "hello world"), Tick::None);
    // 分歧重新出现并持续满窗 → 才认账改写。
    assert_eq!(e.tick(1400, "HELLO world"), Tick::None);
    assert_eq!(
        e.tick(1900, "HELLO world"),
        Tick::Rewrite(format!("{REWRITE_NOTE}HELLO world"))
    );
    assert!(e.rewritten());
    // 改写后 covered == 当前文本 → finish 无新增。
    assert_eq!(e.finish("HELLO world"), Tick::None);
}

#[test]
fn finish_rewrites_without_flicker_guard() {
    let mut e = Emitter::new(0);
    assert_eq!(e.tick(0, "hello"), Tick::Append("hello".into()));
    // finish 无视守卫，最终快照为唯一真相。
    assert_eq!(
        e.finish("HELLO world"),
        Tick::Rewrite(format!("{REWRITE_NOTE}HELLO world"))
    );
    assert!(e.rewritten());
}

#[test]
fn fresh_emitter_not_marked_rewritten() {
    let mut e = Emitter::new(0);
    let _ = e.tick(0, "abc");
    let _ = e.finish("abcd");
    assert!(!e.rewritten());
}

// ---------------------------------------------------------------------
// finish 收尾对账
// ---------------------------------------------------------------------

#[test]
fn finish_flushes_remainder() {
    let mut e = Emitter::new(0);
    assert_eq!(e.tick(0, "see "), Tick::Append("see".into()), "尾随空白扣");
    // 无视稳定窗与守卫（裸链接恒扣的兜底路径）。
    assert_eq!(e.finish("see [doc](u)"), Tick::Append(" [doc](u)".into()));
}

#[test]
fn finish_same_text_is_noop() {
    let mut e = Emitter::new(0);
    let _ = e.tick(0, "abc");
    assert_eq!(e.finish("abc"), Tick::None);
}

#[test]
fn finish_shrink_to_prefix_retracts_quietly() {
    let mut e = Emitter::new(0);
    let _ = e.tick(0, "hello world");
    // 收缩为已投递内容的子串：不投改写注记（没有续接内容），covered 回缩。
    assert_eq!(e.finish("hello"), Tick::None);
    // 回缩后再次 finish 原文 → 正常补齐。
    assert_eq!(e.finish("hello world"), Tick::Append(" world".into()));
}

// ---------------------------------------------------------------------
// 字符边界安全
// ---------------------------------------------------------------------

#[test]
fn multibyte_slicing_stays_on_boundaries() {
    let mut e = Emitter::new(0);
    assert_eq!(e.tick(0, "你"), Tick::Append("你".into()));
    assert_eq!(e.tick(1, "你好"), Tick::Append("好".into()));
}

#[test]
fn startup_flicker_clamps_to_char_boundary() {
    // 启动未覆盖期：窗口条目与当前文本非前缀关系（ab → a你），稳定区长
    // 度可能落在多字节字符中间 → 钳到边界，只投 "a"。
    let mut e = Emitter::new(1000);
    assert_eq!(e.tick(0, "ab"), Tick::None);
    assert_eq!(e.tick(1100, "a你"), Tick::Append("a".into()));
    // 锚点推进后补齐剩余。
    assert_eq!(e.tick(2200, "a你"), Tick::Append("你".into()));
}

#[test]
fn common_prefix_len_snaps_to_boundary() {
    use crate::emitter::common_prefix_len;
    assert_eq!(common_prefix_len("abc", "abcd"), 3);
    assert_eq!(common_prefix_len("你好", "你好x"), 6);
    // 字节级部分匹配（多字节字符内部差异）→ 回退到字符边界。
    assert_eq!(common_prefix_len("你", "佻"), 0);
    assert_eq!(common_prefix_len("é", "ê"), 0);
    assert_eq!(common_prefix_len("", "abc"), 0);
}
