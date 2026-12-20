//! 说话气泡：ab_glyph 光栅化文字 → CPU 合成气泡贴图（预乘 alpha）→ gfx 上传为纹理。
//!
//! 排版与字形放置（2026-12-21 重做，修复活体实录缺陷）：
//! - 字形横向放置带 left side bearing：位图第 0 列对应 `px_bounds.min.x` 而非
//!   画笔原点——旧实现忽略 bearing，`i` 被前一字形压住"消失"、CJK 字距偏紧；
//! - 1/4 像素子像素定位（缓存键含子像素桶），消除整像素落点的 ±0.5px 抖动；
//! - 词感知换行（拉丁/字母串整词挪行，超行硬断）+ 中文禁则（收尾标点不落
//!   行首、开引号不落行尾）+ 显式 `\n` 换行 + 行尾空格吞掉；
//! - 不可见字符（变体选择符 VS16/ZWJ/软连字符/肤色修饰符等）零宽跳过，
//!   不落 .notdef 豆腐块；
//! - 回退链按字符类别分流：SMP emoji（U+1F000+）优先 seguiemj（单色线稿，
//!   放大 1.3 倍），其余符号优先 seguisym——seguisym 对 emoji 码位是填充剪影，
//!   排前面会把 🍊 渲染成一团黑块（活体实录）；
//! - 行数超上限截断并补 "…"（调用方给 max_h，呈现层不再自截省略号）；
//! - 整张贴图按 dpi 缩放合成（HiDPI 下文字不再被 GPU 放大拉糊）。

use ab_glyph::{Font, FontVec, Point, ScaleFont};
use std::collections::HashMap;

/// 基准逻辑字号（合成时按 dpi 缩放到纹理像素）
const BASE_SIZE: f32 = 19.0;
/// 行距系数（YaHei 自然行高约 1.32em，取略松值给放大后的 emoji 留行间）
const LINE_H_FACTOR: f32 = 1.42;
/// 水平内边距（逻辑 px）
const PAD_H: f32 = 14.0;
/// 垂直内边距（逻辑 px）
const PAD_V: f32 = 8.0;
/// 尾巴高度（逻辑 px）
const TAIL: f32 = 12.0;
/// SMP emoji 相对正文字号的放大系数（线稿字体小字号不可读）
const EMOJI_SCALE: f32 = 1.3;

/// 回退字体：符号（✓ ✗ ☺ ♥ ⚠ 等，覆盖广）
const FONT_SYM: &str = "C:\\Windows\\Fonts\\seguisym.ttf";
/// 回退字体：emoji（SMP 码位单色线稿；COLR 彩色层 ab_glyph 不支持）
const FONT_EMOJI: &str = "C:\\Windows\\Fonts\\seguiemj.ttf";

/// 预览 n 行所需的气泡高度（逻辑 px）：行高×n + 上下内边距 + 尾巴。
/// app 侧窗口"气泡上带"高度由本函数计算——排版几何的单一真相源。
pub fn band_room(lines: usize) -> f32 {
    lines as f32 * BASE_SIZE * LINE_H_FACTOR + 2.0 * PAD_V + TAIL
}

/// 零宽/不可见字符：软连字符、方向标记、ZWJ、变性选择符（VS1-VS16）、
/// 组合键帽（1⃣ 的 U+20E3）、BOM、肤色修饰符、标签字符。跳过不画不计宽——
/// 否则落 .notdef 出豆腐块（❤️ 的 U+FE0F 实录形态）。
fn ignorable(c: char) -> bool {
    let u = c as u32;
    matches!(
        u,
        0x00AD
            | 0x200B..=0x200F
            | 0x2060..=0x2064
            | 0x20E3
            | 0xFE00..=0xFE0F
            | 0xFEFF
            | 0x1F3FB..=0x1F3FF
            | 0xE0020..=0xE007F
    )
}

/// 禁则：不可出现在行首的字符（收尾标点/闭括号类）
const KINSOKU_HEAD: &str = "，。、；：？！…‥·ー）】〉》」〟！？.,;:!?)]}%°″′‰";

/// 禁则：不可出现在行尾的字符（开括号/开引号类）
const KINSOKU_TAIL: &str = "（【〈《「『([{";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Key {
    /// 0=主字体 1=sym 2=emoji
    font: u8,
    c: char,
    /// 1/4 像素子像素桶（0..4）
    dx: u8,
    dy: u8,
}

#[derive(Clone)]
struct CachedGlyph {
    w: u32,
    h: u32,
    /// coverage 0..1
    pixels: Vec<f32>,
    /// 位图第 0 列相对画笔原点的偏移（floor(px_bounds.min.x)，可负）
    left: i32,
    /// 位图第 0 行相对基线的偏移（floor(px_bounds.min.y)，主体为负）
    top: i32,
    advance: f32,
}

struct Line {
    /// (字符, 行内 x 偏移)
    chars: Vec<(char, f32)>,
    width: f32,
}

#[derive(Clone, Copy, PartialEq)]
enum Cls {
    /// 换行
    Brk,
    Space,
    /// 拉丁/字母词（整词挪行）
    Word,
    /// 其余（CJK 逐字 + 禁则）
    Other,
}

fn class_of(c: char) -> Cls {
    match c {
        '\n' | '\r' => Cls::Brk,
        ' ' | '\t' => Cls::Space,
        // 拉丁/希腊/西里尔等窄字母 + ASCII 数字成词；CJK（≥0x2E80）逐字排版
        c if c.is_alphabetic() && (c as u32) < 0x2E80 => Cls::Word,
        c if c.is_ascii_digit() => Cls::Word,
        _ => Cls::Other,
    }
}

pub struct BubbleRenderer {
    font: FontVec,
    /// 回退字体 [sym, emoji]：None = 尚未触发加载；Some = 已尝试（元素可空）
    fallbacks: Option<[Option<FontVec>; 2]>,
    /// 合成 dpi（变化时清缓存）
    dpi: f32,
    cache: HashMap<Key, CachedGlyph>,
}

impl BubbleRenderer {
    /// 从系统字体加载（微软雅黑优先）
    pub fn new() -> Option<Self> {
        let candidates = [
            "C:\\Windows\\Fonts\\msyh.ttc",
            "C:\\Windows\\Fonts\\msyh.ttf",
            "C:\\Windows\\Fonts\\simhei.ttf",
            "C:\\Windows\\Fonts\\simsun.ttc",
        ];
        for path in candidates {
            if let Some(font) = Self::load_font(path) {
                return Some(Self {
                    font,
                    fallbacks: None,
                    dpi: 0.0,
                    cache: HashMap::new(),
                });
            }
        }
        None
    }

    fn load_font(path: &str) -> Option<FontVec> {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| FontVec::try_from_vec_and_index(bytes, 0).ok())
    }

    /// 字体是否映射了该字符（未映射 = 0 号字形）
    fn mapped(font: &FontVec, c: char) -> bool {
        font.glyph_id(c).0 != 0
    }

    fn ensure_fallbacks(&mut self) {
        if self.fallbacks.is_none() {
            self.fallbacks = Some([Self::load_font(FONT_SYM), Self::load_font(FONT_EMOJI)]);
        }
    }

    /// 该字符用哪支字体：0=主 1=sym 2=emoji。主字体未映射时按类别分流：
    /// SMP emoji 优先线稿 emoji 字体（seguisym 对这些码位是填充剪影），
    /// 其余符号优先 seguisym。全链无映射 → (0,false) 保持 .notdef。
    fn pick(&mut self, c: char) -> (u8, bool) {
        if Self::mapped(&self.font, c) {
            return (0, true);
        }
        self.ensure_fallbacks();
        let order: [u8; 2] = if (c as u32) >= 0x1F000 {
            [2, 1]
        } else {
            [1, 2]
        };
        for fi in order {
            let slot = (fi - 1) as usize;
            if let Some(f) = self.fallbacks.as_ref().unwrap()[slot].as_ref() {
                if Self::mapped(f, c) {
                    return (fi, true);
                }
            }
        }
        (0, false)
    }

    fn px_size(&self) -> f32 {
        BASE_SIZE * self.dpi
    }

    fn glyph(&mut self, c: char, dx: u8, dy: u8) -> CachedGlyph {
        if self.cache.len() > 4096 {
            self.cache.clear(); // 长驻进程兜底（正常量级远达不到）
        }
        let (fi, _) = self.pick(c);
        let key = Key {
            font: fi,
            c,
            dx,
            dy,
        };
        if let Some(g) = self.cache.get(&key) {
            return g.clone();
        }
        let px = self.px_size();
        let font: &FontVec = match fi {
            1 => self.fallbacks.as_ref().unwrap()[0]
                .as_ref()
                .unwrap_or(&self.font),
            2 => self.fallbacks.as_ref().unwrap()[1]
                .as_ref()
                .unwrap_or(&self.font),
            _ => &self.font,
        };
        let g = Self::rasterize(font, c, dx, dy, px);
        self.cache.insert(key, g.clone());
        g
    }

    /// 单字形光栅化：轮廓 → coverage 位图 + 度量（含子像素偏移与 bearing）
    fn rasterize(font: &FontVec, c: char, dx: u8, dy: u8, px: f32) -> CachedGlyph {
        let id = font.glyph_id(c);
        // SMP emoji 放大（线稿小字号不可读）；advance 同步放大，不与正文重叠
        let size = if (c as u32) >= 0x1F000 {
            px * EMOJI_SCALE
        } else {
            px
        };
        let advance = font.as_scaled(size).h_advance(id);
        let sub = Point {
            x: dx as f32 / 4.0,
            y: dy as f32 / 4.0,
        };
        match font.outline_glyph(id.with_scale_and_position(size, sub)) {
            Some(outline) => {
                let b = outline.px_bounds();
                let x0 = b.min.x.floor();
                let y0 = b.min.y.floor();
                let w = (b.max.x.ceil() - x0).max(1.0) as u32;
                let h = (b.max.y.ceil() - y0).max(1.0) as u32;
                let mut pixels = vec![0f32; (w * h) as usize];
                // draw 的像素网格原点 = floor(px_bounds.min)（(x,y) 覆盖
                // [x0+x, x0+x+1)）——偏移记进 left/top，绘制时换算回绝对坐标
                outline.draw(|x, y, a| {
                    if x < w && y < h {
                        pixels[(y * w + x) as usize] = a;
                    }
                });
                CachedGlyph {
                    w,
                    h,
                    pixels,
                    left: x0 as i32,
                    top: y0 as i32,
                    advance,
                }
            }
            None => CachedGlyph {
                w: 0,
                h: 0,
                pixels: Vec::new(),
                left: 0,
                top: 0,
                advance,
            },
        }
    }

    /// 画笔量化：f32 → (1/4 px 桶内偏移, 桶基线)。子像素定位消抖动。
    fn quant(v: f32) -> (u8, i32) {
        let q = (v * 4.0).round() as i64;
        let r = q.rem_euclid(4) as u8;
        let base = ((q - q.rem_euclid(4)) as f32 / 4.0) as i32;
        (r, base)
    }

    fn advance_of(&mut self, c: char) -> f32 {
        self.glyph(c, 0, 0).advance
    }

    /// 结束当前行：吞行尾空格，开新行
    fn finish_line(lines: &mut Vec<Line>, r: &mut BubbleRenderer) {
        let last = lines.last_mut().expect("layout 至少一行");
        while matches!(last.chars.last(), Some((c, _)) if *c == ' ') {
            let (_, _) = last.chars.pop().expect("非空才进循环");
            last.width -= r.advance_of(' ');
        }
        lines.push(Line {
            chars: Vec::new(),
            width: 0.0,
        });
    }

    /// 排版：词感知换行 + 中文禁则 + 行数上限截断。返回 (行, 是否截断)。
    fn layout(&mut self, text: &str, max_text_w: f32, max_lines: usize) -> (Vec<Line>, bool) {
        let mut lines: Vec<Line> = vec![Line {
            chars: Vec::new(),
            width: 0.0,
        }];
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if ignorable(c) {
                i += 1;
                continue;
            }
            match class_of(c) {
                Cls::Brk => {
                    // \r\n 算一个换行
                    i += 1;
                    if c == '\r' && i < chars.len() && chars[i] == '\n' {
                        i += 1;
                    }
                    Self::finish_line(&mut lines, self);
                }
                Cls::Space => {
                    let adv = self.advance_of(' ');
                    let last = lines.last_mut().expect("layout 至少一行");
                    if !last.chars.is_empty() && last.width + adv > max_text_w {
                        // 行尾放不下的空格 = 换行点，直接吞掉
                        Self::finish_line(&mut lines, self);
                    } else {
                        last.chars.push((' ', last.width));
                        last.width += adv;
                    }
                    i += 1;
                }
                Cls::Word => {
                    // 量整个词
                    let mut j = i;
                    let mut run_w = 0.0f32;
                    while j < chars.len() && !ignorable(chars[j]) && class_of(chars[j]) == Cls::Word
                    {
                        run_w += self.advance_of(chars[j]);
                        j += 1;
                    }
                    if run_w > max_text_w {
                        // 超长词：逐字符硬断
                        while i < j {
                            self.push_other(chars[i], &mut lines, max_text_w);
                            i += 1;
                        }
                    } else {
                        let cur_full = lines.last().map(|l| !l.chars.is_empty()).unwrap_or(false);
                        if cur_full
                            && lines
                                .last()
                                .map(|l| l.width + run_w > max_text_w)
                                .unwrap_or(false)
                        {
                            Self::finish_line(&mut lines, self);
                        }
                        let last = lines.last_mut().expect("layout 至少一行");
                        for &wc in &chars[i..j] {
                            let adv = self.advance_of(wc);
                            last.chars.push((wc, last.width));
                            last.width += adv;
                        }
                        i = j;
                    }
                }
                Cls::Other => {
                    self.push_other(c, &mut lines, max_text_w);
                    i += 1;
                }
            }
        }
        Self::finish_line(&mut lines, self);
        // 收掉末尾残留的空行
        while lines.len() > 1 && lines.last().map(|l| l.chars.is_empty()).unwrap_or(false) {
            lines.pop();
        }
        // 行数超上限：截断 + 末行补 "…"（放不下先挤出空间；行尾已是 … 不重复）
        let mut truncated = false;
        if lines.len() > max_lines {
            lines.truncate(max_lines);
            truncated = true;
            let ell = self.advance_of('…');
            let last = lines.last_mut().expect("max_lines >= 1");
            while !last.chars.is_empty() && last.width + ell > max_text_w {
                let (c, _) = last.chars.pop().expect("非空才进循环");
                last.width -= self.advance_of(c);
            }
            if !matches!(last.chars.last(), Some(('…', _))) {
                last.chars.push(('…', last.width));
                last.width += ell;
            }
        }
        (lines, truncated)
    }

    /// 逐字符放置（CJK/标点/超长词硬断共用）：含禁则回挪
    fn push_other(&mut self, c: char, lines: &mut Vec<Line>, max_text_w: f32) {
        let adv = self.advance_of(c);
        let cur_full = lines.last().map(|l| !l.chars.is_empty()).unwrap_or(false);
        let cur_w = lines.last().map(|l| l.width).unwrap_or(0.0);
        if !cur_full || cur_w + adv <= max_text_w {
            let last = lines.last_mut().expect("layout 至少一行");
            last.chars.push((c, last.width));
            last.width += adv;
            return;
        }
        // 需要换行。禁则回挪：收尾标点不落行首（连同上一字符挪下去）；
        // 开引号不落行尾（把开引号挪下去，本字符跟随）。
        let mut carry: Vec<char> = Vec::new();
        let last = lines.last_mut().expect("layout 至少一行");
        if KINSOKU_HEAD.contains(c) {
            if let Some((pc, _)) = last.chars.pop() {
                carry.push(pc);
            }
        }
        while let Some((pc, _)) = last.chars.last().copied() {
            if KINSOKU_TAIL.contains(pc) && last.chars.len() > 1 {
                last.chars.pop();
                carry.push(pc);
            } else {
                break;
            }
        }
        for &pc in carry.iter().rev() {
            last.width -= self.advance_of(pc);
        }
        Self::finish_line(lines, self);
        let last = lines.last_mut().expect("layout 至少一行");
        let mut x = 0.0f32;
        for pc in carry.iter().rev() {
            let pw = self.advance_of(*pc);
            last.chars.push((*pc, x));
            x += pw;
        }
        last.chars.push((c, x));
        last.width = x + adv;
    }

    /// 合成气泡贴图（RGBA，预乘 alpha）。`max_w`/`max_h` 为逻辑 px，
    /// `dpi` 为目标缩放（纹理像素 = 逻辑 × dpi）。返回 (pixels, w, h)。
    pub fn compose(&mut self, text: &str, max_w: u32, max_h: u32, dpi: f32) -> (Vec<u8>, u32, u32) {
        if (self.dpi - dpi).abs() > 1e-6 {
            self.dpi = dpi;
            self.cache.clear();
        }
        let px = self.px_size();
        let pad_h = PAD_H * dpi;
        let pad_v = PAD_V * dpi;
        let tail = TAIL * dpi;
        let line_h = px * LINE_H_FACTOR;
        let max_text_w = (max_w as f32 * dpi - 2.0 * pad_h).max(px * 2.0);
        // round 而非 floor：调用方预算 = lines*line_h + 2*pad_v + tail 的精确贴合，
        // floor 会被 u32 截断的零头（108.94→108 → 2.965 行）砍掉一整行
        let max_lines =
            ((((max_h as f32 * dpi - 2.0 * pad_v - tail) / line_h).round()) as usize).max(1);

        let (lines, _truncated) = self.layout(text, max_text_w, max_lines);
        let text_w = lines.iter().map(|l| l.width).fold(0.0f32, f32::max);
        let w = ((text_w + 2.0 * pad_h).ceil() as u32).max((48.0 * dpi) as u32);
        let box_h = (lines.len() as f32 * line_h + 2.0 * pad_v).ceil() as u32;
        let h = box_h + tail.ceil() as u32;

        let mut img = vec![0u8; (w * h * 4) as usize];
        let r = 9.0 * dpi;

        // 圆角矩形 + 边框（标准 rounded-box SDF：inside_dist < 0 在内部）
        let half_w = w as f32 / 2.0;
        let half_h = box_h as f32 / 2.0;
        for y in 0..box_h {
            for x in 0..w {
                let fx = x as f32 + 0.5;
                let fy = y as f32 + 0.5;
                let qx = (fx - half_w).abs() - (half_w - r);
                let qy = (fy - half_h).abs() - (half_h - r);
                let outside = qx.max(0.0).hypot(qy.max(0.0));
                let inside_dist = outside.max(qx.min(qy)) - r;
                if inside_dist >= 0.0 {
                    continue; // 气泡外
                }
                let border = inside_dist > -1.6 * dpi;
                let (cr, cg, cb, ca): (f32, f32, f32, f32) = if border {
                    (0.45, 0.52, 0.62, 0.95)
                } else {
                    (0.985, 0.985, 1.0, 0.96)
                };
                let idx = ((y * w + x) * 4) as usize;
                img[idx] = (cr * 255.0) as u8;
                img[idx + 1] = (cg * 255.0) as u8;
                img[idx + 2] = (cb * 255.0) as u8;
                img[idx + 3] = (ca * 255.0) as u8;
            }
        }

        // 尾巴（指向头顶的三角形）
        let tail_x0 = w as f32 * 0.5 - 9.0 * dpi;
        let tail_x1 = w as f32 * 0.5 + 9.0 * dpi;
        for y in box_h..h {
            let k = (y - box_h) as f32 / tail;
            let x0 = tail_x0 + (9.0 * dpi - 2.0 * dpi) * k;
            let x1 = tail_x1 - 2.0 * dpi * k;
            for x in (x0 as u32)..(x1.ceil() as u32).min(w).max(x0 as u32) {
                let idx = ((y * w + x) * 4) as usize;
                img[idx] = 250;
                img[idx + 1] = 250;
                img[idx + 2] = 252;
                img[idx + 3] = 240;
            }
        }

        // 文字（深色，直接覆盖在气泡上）。行内水平居中（旧实现固定左 7px 偏左）。
        let ink = [0.14f32, 0.15, 0.19];
        let ascent = self.font.as_scaled(px).ascent();
        for (li, line) in lines.iter().enumerate() {
            let (dy, base_i) = Self::quant(pad_v + ascent + li as f32 * line_h);
            let x_center = pad_h + (text_w - line.width) * 0.5;
            for (c, x_off) in &line.chars {
                let (dx, pen_i) = Self::quant(x_center + x_off);
                let g = self.glyph(*c, dx, dy);
                if g.pixels.is_empty() {
                    continue;
                }
                let gx0 = pen_i + g.left;
                let gy0 = base_i + g.top;
                for py in 0..g.h {
                    for pxi in 0..g.w {
                        let a = g.pixels[(py * g.w + pxi) as usize];
                        if a <= 0.004 {
                            continue;
                        }
                        let ix = gx0 + pxi as i32;
                        let iy = gy0 + py as i32;
                        if ix < 0 || iy < 0 || ix >= w as i32 || iy >= box_h as i32 {
                            continue;
                        }
                        let idx = ((iy as u32 * w + ix as u32) * 4) as usize;
                        // 文字盖在背景上（背景不透明）
                        for k in 0..3 {
                            let bg = img[idx + k] as f32 / 255.0;
                            img[idx + k] = ((ink[k] * a + bg * (1.0 - a)) * 255.0) as u8;
                        }
                    }
                }
            }
        }

        // 预乘 alpha
        for px in img.chunks_exact_mut(4) {
            let a = px[3] as f32 / 255.0;
            px[0] = (px[0] as f32 * a) as u8;
            px[1] = (px[1] as f32 * a) as u8;
            px[2] = (px[2] as f32 * a) as u8;
        }
        (img, w, h)
    }
}

#[cfg(test)]
mod tests;
