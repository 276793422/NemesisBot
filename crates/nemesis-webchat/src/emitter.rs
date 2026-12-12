//! 快照流稳定窗 + 标记守卫（纯函数，测试对象）。
//!
//! 职责：把「每 poll 一次的全量快照」变成「可安全拼接的增量流」。两条
//! 纪律：
//! 1. **稳定窗**（[`Emitter`]）：一段文本只有在快照序列里存续
//!    ≥ `stable_ms` 才投递——markdown 渲染器的瞬时中间形态（未闭合标记
//!    闪现、布局抖动）活不过窗口，不进流；窗口里最新一条「已存续超窗」
//!    的快照即锚点，锚点之后的前缀延长皆可投。
//! 2. **改写对账**（[`Emitter::tick`] / [`Emitter::finish`]）：快照不再
//!    以已投递前缀为前缀（站点渲染改写了已输出内容）→ 分歧持续
//!    ≥ `stable_ms`（闪烁守卫）才认账：自公共前缀处发 [`REWRITE_NOTE`]
//!    续接。收尾 [`Emitter::finish`] 以最终快照为唯一真相（无视守卫）。
//!
//! [`marker_safe_len`] 是第二道守卫：扣住「渲染后会变形」的原生 markdown
//! 标记（未闭合围栏/行内代码/双字强调/数学、行首块级标记、裸链接形态、
//! 尾随空白），宁扣勿漏——误扣只损失延迟（finish 兜底放行），漏扣则污
//! 染已投递前缀、触发本可避免的改写注记。
//!
//! 已知边界（刻意不设防，见 PLAN §十一）：单 `*`/`_` 斜体不扣（误判率
//! 高、代价是永久延迟）；HTML 标签形态不扣；快照为 `innerText` 渲染后
//! 文本，链接 URL 不回传（增量流只有可见文本）。

use std::collections::VecDeque;

use crate::openai::REWRITE_NOTE;

/// 单次投递决策。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tick {
    /// 无新内容可投。
    None,
    /// 追加增量（covered 前缀延长，拼接安全）。
    Append(String),
    /// 改写续接：REWRITE_NOTE + 自公共前缀起的全部新文本。
    Rewrite(String),
}

/// 快照流稳定窗。`tick` 消费一次快照（now_ms = 单调毫秒）；`finish` 收
/// 尾对账（最终快照为唯一真相）。
pub struct Emitter {
    stable_ms: u64,
    /// 已投递内容（快照文本的已发布前缀）。
    covered: String,
    /// 稳定窗：`(入窗时刻, 快照全文)`，头部最老；保锚点纪律见 `tick`。
    window: VecDeque<(u64, String)>,
    rewritten: bool,
    /// 改写分歧起始时刻（闪烁守卫）；无分歧 = None。
    diverge_since: Option<u64>,
}

impl Emitter {
    /// `stable_ms = 0` = 不过窗（收到即投，marker 守卫与改写对账仍生效）。
    pub fn new(stable_ms: u64) -> Self {
        Self {
            stable_ms,
            covered: String::new(),
            window: VecDeque::new(),
            rewritten: false,
            diverge_since: None,
        }
    }

    /// 流式期间是否发生过改写续接（REWRITE_NOTE 已内嵌在增量流里；终局
    /// 文本不含注记——观测面用）。
    pub fn rewritten(&self) -> bool {
        self.rewritten
    }

    /// 消费一次快照。
    pub fn tick(&mut self, now_ms: u64, text: &str) -> Tick {
        // 改写检测：快照不再以已投递前缀为前缀。闪烁守卫——分歧要持续
        // ≥ stable_ms 才认账（渲染抖动常是一瞬的中间形态，回到前缀即
        // 撤销分歧）。
        if !text.starts_with(self.covered.as_str()) {
            let since = *self.diverge_since.get_or_insert(now_ms);
            if now_ms.saturating_sub(since) < self.stable_ms {
                return Tick::None;
            }
            let lcp = common_prefix_len(&self.covered, text);
            let delta = format!("{REWRITE_NOTE}{}", &text[lcp..]);
            self.covered.clear();
            self.covered.push_str(text);
            self.window.clear();
            self.rewritten = true;
            self.diverge_since = None;
            return Tick::Rewrite(delta);
        }
        self.diverge_since = None;

        // 稳定窗：只在快照变化时入窗；从头部逐出「次老条目也已存续超窗」
        // 的条目——保住「最新一条存续 ≥ stable_ms 的锚点」恒在窗口（若把
        // 唯一剩余条目也逐出，锚点丢失，稳定区无从计算）。
        if self.window.back().map(|(_, t)| t != text).unwrap_or(true) {
            self.window.push_back((now_ms, text.to_string()));
        }
        while self.window.len() > 1 && now_ms.saturating_sub(self.window[1].0) >= self.stable_ms {
            self.window.pop_front();
        }
        // 稳定区：锚点（窗口头部）本身存续超窗 → 稳定区 = 全部「已存续
        // 超窗」条目（时间有序，构成窗口前缀）长度的最小值——新入窗尚未
        // 存续够久的条目不约束（其增量还没到期）；尚无锚点 → 无可稳定区
        //（只保留已投递量）。
        let stable_pos = if now_ms
            .saturating_sub(self.window.front().map(|(at, _)| *at).unwrap_or(now_ms))
            >= self.stable_ms
        {
            self.window
                .iter()
                .take_while(|(at, _)| now_ms.saturating_sub(*at) >= self.stable_ms)
                .map(|(_, t)| t.len())
                .min()
                .unwrap_or(self.covered.len())
        } else {
            self.covered.len()
        };
        // marker 守卫扣住渲染后会变形的形态；已投递量是下界（不回退）。
        // 再钳到当前文本的字符边界——启动未覆盖期窗口条目与当前文本可能
        // 非前缀关系（回显期闪烁），min 长度可能落在多字节字符中间。
        let mut limit = stable_pos
            .min(marker_safe_len(text))
            .max(self.covered.len());
        while limit > self.covered.len() && !text.is_char_boundary(limit) {
            limit -= 1;
        }
        let out = if limit > self.covered.len() {
            Tick::Append(text[self.covered.len()..limit].to_string())
        } else {
            Tick::None
        };
        // covered 推进到 limit（clear+push：truncate 只能缩短不能增长，
        // 用它推进已投递前缀会让 covered 永不前进、每个 poll 重发全文）。
        self.covered.clear();
        self.covered.push_str(&text[..limit]);
        out
    }

    /// 收尾对账（Done / 墙钟停车时调用）：最终快照为唯一真相——无视稳定
    /// 窗与 marker 守卫。改写不设闪烁守卫（终局没有「等一等」的余地）；
    /// 收缩为已投递前缀子串时只回缩 covered、不投递（无新内容可续）。
    pub fn finish(&mut self, text: &str) -> Tick {
        if text.starts_with(self.covered.as_str()) {
            let delta = text[self.covered.len()..].to_string();
            self.covered.clear();
            self.covered.push_str(text);
            return if delta.is_empty() {
                Tick::None
            } else {
                Tick::Append(delta)
            };
        }
        let lcp = common_prefix_len(&self.covered, text);
        if text.len() <= lcp {
            // 收缩为已投递内容的子串：真实站点几乎不发生；不投改写注记
            //（没有「续接」的内容），covered 回缩即可。
            self.covered.clear();
            self.covered.push_str(text);
            return Tick::None;
        }
        self.covered.clear();
        self.covered.push_str(text);
        self.rewritten = true;
        Tick::Rewrite(format!("{REWRITE_NOTE}{}", &text[lcp..]))
    }
}

/// 公共前缀字节长（字节比较后回退到字符边界——切片安全）。
pub(crate) fn common_prefix_len(a: &str, b: &str) -> usize {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let n = x.len().min(y.len());
    let mut i = 0;
    while i < n && x[i] == y[i] {
        i += 1;
    }
    while i > 0 && !a.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// 标记守卫：返回快照文本中「可安全投递」的字节上限（此后扣住）。
///
/// 规则集（宁扣勿漏；误扣只损失延迟，finish 兜底放行）：
/// - **围栏代码块**：行首（缩进 ≤3）``` / ~~~ run ≥3——闭合围栏行出现前
///   整块扣住；已闭合的围栏整段跳过（内容视为不透明，其中出现的标记字
///   符一律无视）。
/// - **行内代码**：反引号 run——找不到同长闭合 run 则扣在起始处。
/// - **双字强调/删除线**：`**` / `~~` / `__`——无闭合扣在起始处；单
///   `*`/`_`/`~` 不设防（误判率高，见模块注释）。
/// - **数学**：`$$`…`$$`（同长 run 闭合）；单个 `$` 仅当后继非空白非数
///   字才视为行内数学开（`$5` 是币值不是公式），无闭合扣。
/// - **链接/图片**：`[`（前有 `!` 含图片）——无闭合 `]`、或 `]` 后紧跟
///   `(` / `[`（裸链接/引用/脚注形态，渲染后变形）→ 扣在开括号处；
///   `]` 后跟其它 = 已是纯文本形态，越过继续。
/// - **行首块级标记**（缩进 ≤3）：标题 `#{1,6}`+空白/EOL、引用 `>`、
///   列表 `-`/`*`/`+`+空白/EOL、有序列表 `\d{1,9}[.)]`+空白/EOL、表格
///   `|`、分隔线/下划线行（仅 `-`/`*`/`_`/`=` 同字符 ≥2 的行）——渲染
///   后标记消失或变形，扣到整行形态落定。
/// - **尾部空白**：快照末尾的空格/制表符可能是待渲染的硬换行前奏，扣
///   （换行符本身稳定，不扣）。
///
/// 扣点全部落在 ASCII 字节处（标记字符均 ASCII）→ 切片恒字符边界安全。
pub fn marker_safe_len(text: &str) -> usize {
    let b = text.as_bytes();
    let solid_end = text.trim_end_matches([' ', '\t']).len();
    scan_hold(b).min(solid_end)
}

/// 扫描返回首个「标记未落定」的扣点（无扣点 = 全长）。
fn scan_hold(b: &[u8]) -> usize {
    let n = b.len();
    let mut i = 0usize;
    while i < n {
        // 行首（文本起点或换行后）：围栏与块级标记检查。
        if i == 0 || b[i - 1] == b'\n' {
            let ind = leading_spaces(b, i);
            if ind <= 3 {
                let j = i + ind;
                if matches!(b.get(j), Some(b'`') | Some(b'~')) {
                    let ch = b[j];
                    let run = run_len(b, j, ch);
                    if run >= 3 {
                        match closing_fence(b, j + run, ch, run) {
                            Some(after) => {
                                i = after;
                                continue;
                            }
                            None => return i,
                        }
                    }
                }
                if is_block_marker_line(b, j) {
                    return i;
                }
            }
        }
        match b[i] {
            b'\\' => i += 2, // 转义：被转义字符不做标记判定
            b'`' => {
                let run = run_len(b, i, b'`');
                match find_run_exact(b, i + run, b'`', run) {
                    Some(p) => i = p + run,
                    None => return i,
                }
            }
            b'*' | b'_' | b'~' => {
                let run = run_len(b, i, b[i]);
                if run >= 2 {
                    match find_run_min(b, i + 2, b[i], 2) {
                        Some(p) => i = p + 2,
                        None => return i,
                    }
                } else {
                    i += run; // 单字符不设防
                }
            }
            b'$' => {
                let run = run_len(b, i, b'$');
                if run >= 2 {
                    match find_run_min(b, i + 2, b'$', 2) {
                        Some(p) => i = p + 2,
                        None => return i,
                    }
                } else {
                    let next_ok = b
                        .get(i + 1)
                        .map(|c| !c.is_ascii_whitespace() && !c.is_ascii_digit())
                        .unwrap_or(false);
                    if next_ok {
                        match find_run_min(b, i + 1, b'$', 1) {
                            Some(p) => i = p + 1,
                            None => return i,
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'[' => {
                let opener = if i > 0 && b[i - 1] == b'!' { i - 1 } else { i };
                match find_byte(b, i + 1, b']') {
                    None => return opener,
                    Some(p) => match b.get(p + 1) {
                        Some(b'(') | Some(b'[') => return opener,
                        _ => i = p + 1,
                    },
                }
            }
            _ => i += 1,
        }
    }
    n
}

/// 行首块级标记判定（`j` = 行首跳过缩进后的位置）。
fn is_block_marker_line(b: &[u8], j: usize) -> bool {
    let line_end = b.iter().position(|&c| c == b'\n').unwrap_or(b.len());
    let _ = line_end;
    match b.get(j) {
        None => false, // 空行/行尾
        Some(b'#') => {
            let run = run_len(b, j, b'#');
            run <= 6 && blank_at(b, j + run)
        }
        Some(b'>') => true,
        Some(c @ (b'-' | b'*' | b'+')) => {
            let run = run_len(b, j, *c);
            if blank_at(b, j + 1) {
                return true; // 单字符 + 空白/EOL = 列表
            }
            run >= 2 && only_char_line(b, j, *c)
        }
        Some(b'=') => only_char_line(b, j, b'='), // setext 下划线行
        Some(b'|') => true,                       // 表格行
        Some(c) if c.is_ascii_digit() => {
            // 有序列表：1-9 位数字 + `.`/`)` + 空白/EOL。
            let mut p = j;
            while p < b.len() && p - j < 9 && b[p].is_ascii_digit() {
                p += 1;
            }
            matches!(b.get(p), Some(b'.') | Some(b')')) && blank_at(b, p + 1)
        }
        Some(_) => false,
    }
}

/// 分隔线行判定：`j` 起到行尾仅 `c` 与空白，且 `c` 至少一个。
fn only_char_line(b: &[u8], j: usize, c: u8) -> bool {
    let end = b[j..]
        .iter()
        .position(|&x| x == b'\n')
        .map(|p| j + p)
        .unwrap_or(b.len());
    let mut seen = false;
    for &x in &b[j..end] {
        if x == c {
            seen = true;
        } else if x != b' ' && x != b'\t' {
            return false;
        }
    }
    seen
}

fn blank_at(b: &[u8], p: usize) -> bool {
    match b.get(p) {
        None => true, // EOL
        Some(c) => *c == b' ' || *c == b'\t',
    }
}

fn leading_spaces(b: &[u8], from: usize) -> usize {
    b[from..].iter().take_while(|&&c| c == b' ').count()
}

fn run_len(b: &[u8], from: usize, ch: u8) -> usize {
    b[from..].iter().take_while(|&&c| c == ch).count()
}

fn find_byte(b: &[u8], from: usize, needle: u8) -> Option<usize> {
    b[from..]
        .iter()
        .position(|&c| c == needle)
        .map(|p| from + p)
}

/// 从 `from` 起找首个长度 ≥ `min` 的 `ch` run 起始位置。
fn find_run_min(b: &[u8], from: usize, ch: u8, min: usize) -> Option<usize> {
    let mut p = from;
    while p < b.len() {
        if b[p] == ch {
            let run = run_len(b, p, ch);
            if run >= min {
                return Some(p);
            }
            p += run;
        } else {
            p += 1;
        }
    }
    None
}

/// 从 `from` 起找首个长度恰为 `exact` 的 `ch` run 起始位置（行内代码闭
/// 合的 CommonMark 语义：长 run 不闭合短 run）。
fn find_run_exact(b: &[u8], from: usize, ch: u8, exact: usize) -> Option<usize> {
    let mut p = from;
    while p < b.len() {
        if b[p] == ch {
            let run = run_len(b, p, ch);
            if run == exact {
                return Some(p);
            }
            p += run;
        } else {
            p += 1;
        }
    }
    None
}

/// 围栏闭合扫描：`from` = 开围栏 run 之后；开围栏行其余内容只允许空白，
/// 闭合围栏行 = 缩进 ≤3 + 同字符同长 run + 行内仅空白。返回闭合行换行
/// 之后的位置；未闭合 = None（调用方扣在开围栏行首）。
fn closing_fence(b: &[u8], from: usize, ch: u8, open_len: usize) -> Option<usize> {
    let mut p = match find_byte(b, from, b'\n') {
        Some(p) => p + 1,
        None => return None, // 行没结束就断了 = 未闭合
    };
    while p < b.len() {
        let ind = leading_spaces(b, p);
        if ind <= 3 {
            let j = p + ind;
            if b.get(j) == Some(&ch) && run_len(b, j, ch) >= open_len {
                let after_run = j + run_len(b, j, ch);
                let line_ok = b[after_run..]
                    .iter()
                    .take_while(|&&c| c != b'\n')
                    .all(|&c| c == b' ' || c == b'\t');
                if line_ok {
                    return match find_byte(b, after_run, b'\n') {
                        Some(nl) => Some(nl + 1),
                        None => Some(b.len()),
                    };
                }
            }
        }
        p = match find_byte(b, p, b'\n') {
            Some(nl) => nl + 1,
            None => return None,
        };
    }
    None
}

#[cfg(test)]
mod tests;
