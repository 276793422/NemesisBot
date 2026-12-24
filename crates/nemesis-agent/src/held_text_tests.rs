//! `held_text` 纯函数面测试：两类合成的顺序、无续跑逐字节不变、段感知
//! 投影（首段 / 逐段前缀定位）。
//!
//! 底座不变量：**无持有且无前缀时所有合成返回原文本逐字节一致**——本文件
//! 对多种形态的文本逐一钉死（含模型正文自带水平线 / 分隔符字面量的形态）。

use super::*;

/// 契约锚：分隔符字面量（markdown 渲染为水平线）。集群 worker / 看板等
/// 按值对齐的消费方依赖它——改字面量必须有意识地同步，此断言就是那次
/// 「有意识」。
const SEP_LITERAL: &str = "\n\n---\n\n";

#[test]
fn sep_literal_is_pinned() {
    assert_eq!(HELD_SEGMENT_SEP, SEP_LITERAL);
}

#[test]
fn clarifiers_are_single_line_parenthesized_and_distinct() {
    for c in [
        CANCEL_HELD_CLARIFIER,
        ESTOP_HELD_CLARIFIER,
        NOTICE_HELD_CLARIFIER,
    ] {
        assert!(c.starts_with('（') && c.ends_with('）'), "clarifier={c}");
        // 单行：澄清行与通知文案之间只有一个换行，通知 + 澄清行恒在首段。
        assert!(!c.contains('\n'), "澄清行必须单行：{c}");
        assert!(!c.contains(HELD_SEGMENT_SEP), "澄清行不得含分隔符：{c}");
    }
    // 取消 / 急停 / 其余三类通知各自专用，互不相同（人读得出是哪种中断）。
    assert_ne!(CANCEL_HELD_CLARIFIER, ESTOP_HELD_CLARIFIER);
    assert_ne!(CANCEL_HELD_CLARIFIER, NOTICE_HELD_CLARIFIER);
    assert_ne!(ESTOP_HELD_CLARIFIER, NOTICE_HELD_CLARIFIER);
}

#[test]
fn compose_reply_identity_when_nothing_held() {
    for content in [
        "",
        "plain answer",
        "多行\n正文\n",
        "正文含单个换行的水平线\n---\n不是分隔",
        "正文自带分隔形态\n\n---\n\n尾段（模型自己的水平线）",
        "  \n ",
        "（模型多次未给出有效答复，已停止重试。请重试或换一种问法。）",
    ] {
        assert_eq!(
            compose_reply(&[], "", content),
            content,
            "content={content:?}"
        );
    }
}

#[test]
fn compose_reply_skips_empty_held_segments() {
    let held = vec![String::new(), "正文".to_string(), String::new()];
    assert_eq!(
        compose_reply(&held, "", "尾"),
        format!("正文{SEP_LITERAL}尾")
    );
    // 全空段 = 无持有。
    let held = vec![String::new(), String::new()];
    assert_eq!(compose_reply(&held, "", "尾"), "尾");
}

#[test]
fn compose_reply_keeps_chronological_order() {
    let held: Vec<String> = ["A", "B", "C"].iter().map(|s| s.to_string()).collect();
    assert_eq!(
        compose_reply(&held, "", "D"),
        "A\n\n---\n\nB\n\n---\n\nC\n\n---\n\nD"
    );
}

#[test]
fn compose_reply_empty_content_returns_held_only() {
    let held = vec!["A".to_string(), "B".to_string()];
    assert_eq!(compose_reply(&held, "", ""), format!("A{SEP_LITERAL}B"));
    assert_eq!(compose_reply(&[], "", ""), "");
}

#[test]
fn compose_reply_seamless_prefix_joins_without_separator() {
    // 截断前半截 + 续写后半截 = 同一段话，直接拼接。
    assert_eq!(compose_reply(&[], "前半", "后半"), "前半后半");
    // 有持有段：前缀仍是尾段的开头，不单独成段。
    let held = vec!["搁置段".to_string()];
    assert_eq!(
        compose_reply(&held, "前半", "后半"),
        format!("搁置段{SEP_LITERAL}前半后半")
    );
    // 仅前缀（content 空）。
    assert_eq!(compose_reply(&[], "前半", ""), "前半");
}

#[test]
fn compose_notice_identity_when_nothing_held() {
    for notice in [
        "已取消",
        "⛔ 已急停 (E-STOP) — 示例",
        "",
        "多行\n通知",
        "  ",
    ] {
        assert_eq!(compose_notice(notice, NOTICE_HELD_CLARIFIER, ""), notice);
    }
}

#[test]
fn compose_notice_puts_notice_and_clarifier_first() {
    let out = compose_notice("通知", "澄清", "持有正文");
    assert_eq!(out, format!("通知\n澄清{SEP_LITERAL}持有正文"));
    // 首段 = 通知 + 换行 + 澄清行（机器可读的类别行 / 标记留在首段）。
    assert_eq!(first_segment(&out), "通知\n澄清");
}

#[test]
fn first_segment_without_sep_is_whole_text() {
    for text in [
        "",
        "已取消",
        "a\n---\nb（单换行水平线不是分隔）",
        "a\n\n---\nb（水平线后只有一个换行也不是分隔）",
    ] {
        assert_eq!(first_segment(text), text);
    }
}

#[test]
fn first_segment_splits_on_sep() {
    assert_eq!(first_segment("A\n\n---\n\nB\n\n---\n\nC"), "A");
    assert_eq!(first_segment("\n\n---\n\nB"), "");
}

#[test]
fn tail_from_segment_starting_with_equivalent_to_starts_with_without_sep() {
    for text in [
        "失败类别：exec_failed",
        "  失败类别：validation_budget",
        "",
        "普通回复",
    ] {
        let expected = text.trim_start().starts_with("失败类别：").then_some(text);
        let got = tail_from_last_segment_starting_with(text, "失败类别：");
        assert_eq!(got, expected, "text={text:?}");
    }
}

#[test]
fn tail_from_segment_starting_with_hits_tail_segment() {
    let text = format!(
        "失败类别：exec_failed（前一轮）{SEP_LITERAL}  失败类别：validation_budget（最终）"
    );
    assert_eq!(
        tail_from_last_segment_starting_with(&text, "失败类别："),
        Some("  失败类别：validation_budget（最终）")
    );
    // 只认段首：段中间出现的前缀不算。
    let text = format!("普通回复里提到 失败类别： 这个词{SEP_LITERAL}尾段");
    assert_eq!(
        tail_from_last_segment_starting_with(&text, "失败类别："),
        None
    );
}

#[test]
fn tail_from_segment_starting_with_keeps_tail_segment_internal_hrules() {
    // 尾段里模型自己写的水平线（两旁不足两个换行）：不是段界，后缀到串尾。
    let text = format!("持有正文{SEP_LITERAL}失败类别：exec_failed\n\n原因：\n---\n细节行");
    assert_eq!(
        tail_from_last_segment_starting_with(&text, "失败类别："),
        Some("失败类别：exec_failed\n\n原因：\n---\n细节行")
    );
}

#[test]
fn tail_from_segment_starting_with_returns_whole_text_when_only_head_hits() {
    // 无合成（或持有段不是自报）而正文自身含分隔形态：返回整串，与旧判定同口径。
    let text = "失败类别：exec_failed\n\n---\n\n补充说明";
    assert_eq!(
        tail_from_last_segment_starting_with(text, "失败类别："),
        Some(text)
    );
}

#[test]
fn tail_from_segment_starting_with_takes_last_hit_including_multi_line_prefix_gap() {
    // 两个自报段：取最后一段（最终裁决）；返回值含其后全部内容。
    let text = format!("失败类别：A{SEP_LITERAL}中间普通段{SEP_LITERAL}\n失败类别：B");
    assert_eq!(
        tail_from_last_segment_starting_with(&text, "失败类别："),
        Some("\n失败类别：B")
    );
}
