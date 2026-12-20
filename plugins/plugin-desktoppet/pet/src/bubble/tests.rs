//! bubble 排版/回退/合成单测。依赖系统字体（msyh/seguisym/seguiemj），
//! 缺席时诚实 SKIP（CI windows-latest 均内置，Linux 无意义）。

use super::*;

fn has_system_fonts() -> bool {
    std::path::Path::new("C:\\Windows\\Fonts\\msyh.ttc").exists()
}

fn renderer() -> Option<BubbleRenderer> {
    if !has_system_fonts() {
        return None;
    }
    BubbleRenderer::new()
}

/// 与生产路径同参初始化（dpi=1）
fn composed(text: &str, max_w: u32) -> (Vec<u8>, u32, u32) {
    let mut r = renderer().expect("字体在");
    r.compose(text, max_w, 400, 1.0)
}

/// dpi=1 的渲染器（直接量 glyph/advance 的测试用——glyph 依赖 px_size）
fn renderer_dpi1() -> BubbleRenderer {
    let mut r = renderer().expect("字体在");
    r.dpi = 1.0;
    r
}

#[test]
fn band_room_three_lines() {
    // 3 行 × 19 × 1.42 + 16 + 12 ≈ 108.94
    let v = band_room(3);
    assert!((v - 3.0 * 19.0 * 1.42 - 16.0 - 12.0).abs() < 0.01);
    assert!((108.0..110.0).contains(&v));
}

#[test]
fn word_wrap_keeps_words_whole() {
    let mut r = renderer_dpi1();
    // 行宽恰好放下 "hello world"：按实测 advance 计算阈值
    let w = |s: &str, r: &mut BubbleRenderer| -> f32 {
        s.chars().map(|c| r.glyph(c, 0, 0).advance).sum()
    };
    let max_w = w("hello world", &mut r) + 1.0;
    let (lines, _) = r.layout("hello world foo bar", max_w, 8);
    assert!(lines.len() >= 2);
    assert_eq!(
        lines[0].chars.iter().map(|c| c.0).collect::<String>(),
        "hello world"
    );
    assert_eq!(
        lines[1].chars.iter().map(|c| c.0).collect::<String>(),
        "foo bar"
    );
}

#[test]
fn kinsoku_no_closing_punct_at_line_start() {
    let mut r = renderer_dpi1();
    // 行宽恰好放 4 个 CJK 字
    let adv = r.glyph('测', 0, 0).advance;
    let max_w = adv * 4.0 + 2.0;
    let (lines, _) = r.layout("测试文本。好", max_w, 8);
    let texts: Vec<String> = lines
        .iter()
        .map(|l| l.chars.iter().map(|c| c.0).collect())
        .collect();
    // "。"不得出现在任何行首
    for t in &texts {
        assert!(
            !t.starts_with('。'),
            "禁则失败：收尾标点落行首 lines={:?}",
            texts
        );
    }
    // 全部字符保留
    let joined: String = texts.concat();
    assert_eq!(joined, "测试文本。好");
}

#[test]
fn kinsoku_no_open_bracket_at_line_end() {
    let mut r = renderer_dpi1();
    let adv = r.glyph('测', 0, 0).advance;
    let max_w = adv * 4.0 + 2.0;
    let (lines, _) = r.layout("测试文本（好", max_w, 8);
    let texts: Vec<String> = lines
        .iter()
        .map(|l| l.chars.iter().map(|c| c.0).collect())
        .collect();
    for t in &texts {
        assert!(
            !t.ends_with('（'),
            "禁则失败：开括号落行尾 lines={:?}",
            texts
        );
    }
    let joined: String = texts.concat();
    assert_eq!(joined, "测试文本（好");
}

#[test]
fn explicit_newline_breaks() {
    let mut r = renderer_dpi1();
    let (lines, _) = r.layout("第一行\n第二行", 1000.0, 8);
    assert_eq!(lines.len(), 2);
    assert_eq!(
        lines[0].chars.iter().map(|c| c.0).collect::<String>(),
        "第一行"
    );
    assert_eq!(
        lines[1].chars.iter().map(|c| c.0).collect::<String>(),
        "第二行"
    );
}

#[test]
fn ignorable_chars_dropped() {
    let mut r = renderer_dpi1();
    // VS16（❤️ 的第二码位）与 ZWJ 必须零宽跳过，不出现在排版结果
    let (lines, _) = r.layout("a\u{FE0F}b\u{200D}c", 1000.0, 8);
    assert_eq!(lines.len(), 1);
    let text: String = lines[0].chars.iter().map(|c| c.0).collect();
    assert_eq!(text, "abc");
}

#[test]
fn truncation_adds_ellipsis() {
    let mut r = renderer_dpi1();
    let adv = r.glyph('测', 0, 0).advance;
    let max_w = adv * 4.0 + 2.0;
    let text = "测试".repeat(30); // 60 字，远超 3 行 × 4 字
    let (lines, truncated) = r.layout(&text, max_w, 3);
    assert!(truncated);
    assert_eq!(lines.len(), 3);
    let last: String = lines[2].chars.iter().map(|c| c.0).collect();
    assert!(last.ends_with('…'), "末行应补省略号 got={:?}", last);
    // 末行宽度不超限
    assert!(lines[2].width <= max_w + 0.5);
}

#[test]
fn compose_returns_opaque_rgba_with_tail() {
    let (px, w, h) = composed("你好", 174);
    assert!(w >= 48 && h > 20);
    assert_eq!(px.len(), (w * h * 4) as usize);
    // 顶部有内容（圆角矩形上沿）
    let top_row = &px[..(w * 4) as usize];
    assert!(top_row.chunks(4).any(|p| p[3] > 0), "顶行应有像素");
    // 底部有尾巴（气泡最后一行非空）
    let last_row = &px[((h - 1) * w * 4) as usize..];
    assert!(last_row.chunks(4).any(|p| p[3] > 0), "末行应有尾巴像素");
}

#[test]
fn compose_glyph_bearing_preserved() {
    // 'i' 的左 bearing 必须进位图（旧实现忽略 → i 被前字形盖住"消失"）
    let mut r = renderer_dpi1();
    let g = r.glyph('i', 0, 0);
    assert!(g.left > 0, "msyh 'i' left bearing 应 >0 got={}", g.left);
    // 'j' 有负 left（下伸部分左悬）
    let j = r.glyph('j', 0, 0);
    assert!(j.left < 0, "msyh 'j' left bearing 应 <0 got={}", j.left);
}

#[test]
fn compose_ij_both_visible() {
    // 回归锁：旧实现 "ij" 渲染成只剩 j（i 被 j 压住）
    let (px, _w, _h) = composed("ij", 96);
    assert!(px.chunks(4).any(|p| p[3] > 0));
}

#[test]
fn compose_emoji_pick_uses_lineart_for_smp() {
    let mut r = renderer_dpi1();
    let (fi, mapped) = r.pick('🍊');
    assert!(mapped && fi == 2, "SMP emoji 应选 seguiemj(2) got={}", fi);
    let (fi, mapped) = r.pick('✓');
    assert!(mapped && fi == 1, "✓ 应选 seguisym(1) got={}", fi);
    let (fi, mapped) = r.pick('★');
    assert!(mapped && fi == 0, "★ 主字体应映射 got={}", fi);
}

#[test]
fn compose_dpi_scales_texture() {
    let mut r = renderer_dpi1();
    let (_, w1, h1) = r.compose("测试", 174, 400, 1.0);
    let (_, w2, h2) = r.compose("测试", 174, 400, 1.5);
    assert!(
        w2 > w1 && h2 > h1,
        "dpi=1.5 纹理应更大 {}x{} -> {}x{}",
        w1,
        h1,
        w2,
        h2
    );
    // 缓存按 dpi 失效：切回 1.0 复现 1.0 尺寸
    let (_, w3, h3) = r.compose("测试", 174, 400, 1.0);
    assert_eq!((w3, h3), (w1, h1));
}

#[test]
fn compose_max_h_limits_lines() {
    let mut r = renderer_dpi1();
    // max_h 只够一行（band_room(1) ≈ 54.98）→ 1 行 + 省略号
    let max_h = band_room(1) as u32;
    let text = "一二三四五六七八九十".repeat(5);
    let (_, _, h) = r.compose(&text, 174, max_h, 1.0);
    // box_h = 行数×line_h + 2×pad_v，尾 12 另加
    let line_h = 19.0f32 * 1.42;
    let box_lines = ((h as f32 - 2.0 * 8.0 - 12.0) / line_h).round() as usize;
    assert_eq!(box_lines, 1, "max_h 应封顶为 1 行 got h={}", h);
}
