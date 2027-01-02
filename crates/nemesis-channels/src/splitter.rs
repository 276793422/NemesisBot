//! B73 通用出站分段器：manager 派发环在投递前按通道限长把超长内容
//! 切成多段顺序发送（首段失败即停，失败段+余段按序入续投箱）。
//!
//! 设计要点（PLAN `2026-12-30_r14缺口批次执行计划.md` B73 节）：
//! - 限长单位三族 [`SplitUnit`]：chars（Unicode 字符数）/ utf16（UTF-16
//!   code unit 数，JS 系平台限长口径）/ bytes（UTF-8 字节数）。
//! - 切分优先级：段落边界（空行）→ 单换行 → 硬切；按字符累计预算，
//!   永不拆 surrogate pair / 多字节序列（逐 char 推进天然保证）。
//! - 默认表只收高置信条目（[`default_split_limit`]）：slack 40000 chars
//!   （官方 api.slack.com chat.postMessage 一手查证 2026-12-30）；whatsapp
//!   4096 chars（PLAN 拍板高置信）；wecom 2048 bytes（PLAN 拍板高置信）。
//!   mattermost 官方限值本轮查证未落地（docs 站 SPA 化 + 仓库重组，
//!   MaxPostSize 未在源文档命中）→ 按纪律**不进默认表**，只留覆盖配置
//!   （`channels.split_limits.mattermost = {max:4096, unit:"chars"}` 是
//!   记忆值供参考，非本轮一手查证）。
//! - 自带分段的 6 通道（bluesky/discord/irc/line/mastodon/telegram）与
//!   rpc（correlation 前缀单段语义）在 manager 侧结构性豁免（
//!   [`split_exempt`]），覆盖配置对它们无效——不二次分段、不拆 RPC 响应。
//! - 消息级豁免（manager 层裁决，`split_for_dispatch`）：携带
//!   `meta.task_id` 的交付义务消息不参与分段（BUG-20270102-006——义务
//!   按 task_id 单行记账，分段破坏义务原子性）。
//! - email 不参与分段（不进默认表；用户强行覆盖表配置 email 时照切，
//!   显式意志——邮件客户端自行换行渲染，本表不替用户设默认）。
//!
//! 空段/纯空白段防护沿用 BUG-20261121-044 教训并加严：分隔符位于预算
//! 头（前导空行）不产空段；切点左侧纯空白（`" \n\n..."` 前导空格撞
//! 贪心换行切点）不产纯空白段——落硬切保推进。极端输入（全分隔符内容）
//! 回落单段原样不蒸发。

/// 限长计量单位三族（单一真相源 = 本枚举 + [`SplitUnit::parse`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitUnit {
    /// Unicode 字符数（`chars().count()` 口径）。
    Chars,
    /// UTF-16 code unit 数（JS `length` 口径；astral 字符计 2）。
    Utf16,
    /// UTF-8 字节数。
    Bytes,
}

impl SplitUnit {
    /// 解析配置字符串（大小写不敏感）；未识别值返回 None（接线点
    /// 响亮跳过该条目，不静默纠偏）。
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "chars" => Some(Self::Chars),
            "utf16" => Some(Self::Utf16),
            "bytes" => Some(Self::Bytes),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Chars => "chars",
            Self::Utf16 => "utf16",
            Self::Bytes => "bytes",
        }
    }

    /// 单位下的内容计量长度（crate 内可见：测试面同口径断言用）。
    pub(crate) fn measured_len(self, s: &str) -> usize {
        match self {
            Self::Chars => s.chars().count(),
            Self::Utf16 => s.chars().map(char::len_utf16).sum(),
            Self::Bytes => s.len(),
        }
    }

    /// 单位下的单字符宽度。
    fn char_width(self, c: char) -> usize {
        match self {
            Self::Chars => 1,
            Self::Utf16 => c.len_utf16(),
            Self::Bytes => c.len_utf8(),
        }
    }
}

/// 单通道出站限长（manager 侧形态；config 侧是 `SplitLimitConfig`
/// 字符串单位，gateway 装配点转换）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitLimit {
    pub max: usize,
    pub unit: SplitUnit,
}

/// 自带分段逻辑的通道注册名（manager 层不再二次分段——双层分段会让
/// 段落边界被通道内再切一次，段序与段数都不可预测）。
const SELF_SPLITTING_CHANNELS: &[&str] =
    &["bluesky", "discord", "irc", "line", "mastodon", "telegram"];

/// 测试面只读出口（真相源常量本身 crate 内私有——豁免语义唯一裁决点
/// 是 [`split_exempt`]，外部不应直读名单）。
#[cfg(test)]
pub(crate) fn self_splitting_channels_for_test() -> &'static [&'static str] {
    SELF_SPLITTING_CHANNELS
}

/// 该通道是否豁免 manager 层分段：自带分段的 6 通道 + rpc（RPC 响应
/// content 以 `[rpc:<correlation_id>]` 前缀做请求-响应匹配，拆段后
/// 第 2 段起丢失前缀 = 响应永久无法路由，结构性排除）。
pub fn split_exempt(channel_name: &str) -> bool {
    SELF_SPLITTING_CHANNELS.contains(&channel_name) || channel_name == "rpc"
}

/// 内置默认限长表（只收高置信条目；键 = 通道注册名）。
///
/// - slack：40000 chars（官方 chat.postMessage 文档 2026-12-30 一手查证，
///   「超过即截断」——分段保全文）。
/// - whatsapp：4096 chars（PLAN 拍板高置信条目）。
/// - wecom：2048 bytes（PLAN 拍板高置信条目）。
/// - mattermost：官方限值查证未落地（见模块头）→ 不进表。
/// - email：不分段（设计语义，见模块头）→ 不进表。
pub fn default_split_limit(channel_name: &str) -> Option<SplitLimit> {
    match channel_name {
        "whatsapp" => Some(SplitLimit {
            max: 4096,
            unit: SplitUnit::Chars,
        }),
        "slack" => Some(SplitLimit {
            max: 40_000,
            unit: SplitUnit::Chars,
        }),
        "wecom" => Some(SplitLimit {
            max: 2048,
            unit: SplitUnit::Bytes,
        }),
        _ => None,
    }
}

/// 按限长把内容切成段。`content` 短于等于限长（或为空）= 单段原样。
///
/// 切分优先级：段落边界（空行 `\n\n` / CRLF 空行 `\r\n\r\n`，贪心取
/// 预算内最后一位）→ 单换行（CRLF 一并吃掉 `\r`）→ 硬切；①② 切点处
/// 分隔符被消费（① 贪心取预算内最后一位空行——换行长跑 ≥3 连时多出的
/// 换行留在**前段段尾**，内容忠实，不回溯剥）。产出段非空且非纯空白：
/// 切点左侧纯空白不成段（落后续臂）；尾部空白余量、全空白的预算窗、
/// 强制空白字同样只消费不成段。
/// 切分开始后每窗窗首的换行分隔残留（各臂消费分隔符后窗首恰落
/// `\r`/`\n` 上）剥除后重规划——分隔符不带入任何一段；首窗不剥（内容
/// 起头的前导空行是内容前缀，随首段保留），空格/制表不剥（缩进是
/// 内容）。单个字符超限（如 utf16 max=1 撞 emoji）按字符强制成段——
/// 限长失真换不死循环；极端输入（全分隔符内容）每轮只消费不成段 →
/// out 空 → 回落单段原样不蒸发。
pub fn split_message(content: &str, limit: &SplitLimit) -> Vec<String> {
    if content.is_empty() || limit.unit.measured_len(content) <= limit.max {
        return vec![content.to_string()];
    }

    let mut out: Vec<String> = Vec::new();
    let mut remaining = content;
    let mut cut_started = false;
    while !remaining.is_empty() {
        // 窗首换行分隔残留剥除（切分开始后的每个窗口）：各臂消费分隔
        // 符后窗首恰落在 \r/\n 上——①② 实义闸（切点左侧须有内容）对此
        // 形态放行，不剥则残留随快路径/硬切窗带入段首（复查测试抓出
        // "ab\n\n\ncd" max=2 第三窗 "\nc"；"x\n\n\ncd" max=4 经 ① 臂切分
        // 后余段 "\ncd" 走快路径同病）。剥掉重规划——分隔符不带入任何
        // 一段。首窗不剥：内容起头的前导空行是内容前缀，随首段原样
        // 保留（leading_blank_line 用例）；空格/制表不剥（缩进是内容，
        // leading_whitespace 用例）。全分隔符内容剥尽即出循环 → out
        // 空 → 单段回落。
        if cut_started {
            let bytes = remaining.as_bytes();
            let mut i = 0usize;
            while i < bytes.len() && (bytes[i] == b'\n' || bytes[i] == b'\r') {
                i += 1;
            }
            if i > 0 {
                remaining = &remaining[i..];
                if remaining.is_empty() {
                    break;
                }
            }
        }
        cut_started = true;
        if limit.unit.measured_len(remaining) <= limit.max {
            // 尾部空白余量（前面臂消费分隔符后剩下的空白尾）不成段，丢弃
            // ——同「产出段非空且非纯空白」不变量（复查修复：此前直推，
            // "abcd\n\n" max=4 会漏出纯空白尾段）。
            if !remaining.trim().is_empty() {
                out.push(remaining.to_string());
            }
            break;
        }

        // 预算内最大字符前缀（逐 char 推进，终点必为 char boundary，
        // bytes 单位也按 len_utf8 累计——不借 floor_char_boundary 也不会
        // 拆多字节）。
        let mut budget = 0usize;
        let mut byte_end = 0usize;
        for c in remaining.chars() {
            let w = limit.unit.char_width(c);
            if budget + w > limit.max {
                break;
            }
            budget += w;
            byte_end += c.len_utf8();
        }
        if byte_end == 0 {
            // 单字符宽于整个预算：强制成段推进一格（限长失真换终止性）；
            // 强制段是空白字符时同样不成段只消费（不变量同上）。
            let c = remaining.chars().next().expect("non-empty str");
            if !c.is_whitespace() {
                out.push(c.to_string());
            }
            remaining = &remaining[c.len_utf8()..];
            continue;
        }

        let head = &remaining[..byte_end];

        // ① 段落边界（空行）：预算内最后一位；切点左侧须有实义内容
        // （前导空行不产空段/纯空白段，直接落后续臂）。
        let para = [
            head.rfind("\n\n").map(|i| (i, 2usize)),
            head.rfind("\r\n\r\n").map(|i| (i, 4usize)),
        ]
        .into_iter()
        .flatten()
        .max_by_key(|(i, _)| *i);
        if let Some((idx, sep)) = para
            && idx > 0
            && !head[..idx].trim().is_empty()
        {
            out.push(head[..idx].to_string());
            remaining = &remaining[idx + sep..];
            continue;
        }

        // ② 单换行（CRLF 一并吃掉 \r）；同 ① 的实义内容闸。
        if let Some(nl) = head.rfind('\n') {
            let mut cut = nl;
            let mut skip = 1usize;
            if cut > 0 && head.as_bytes()[cut - 1] == b'\r' {
                cut -= 1;
                skip = 2usize;
            }
            if cut > 0 && !head[..cut].trim().is_empty() {
                out.push(head[..cut].to_string());
                remaining = &remaining[cut + skip..];
                continue;
            }
        }

        // ③ 硬切（含 ①② 全部落空的推进路径——剩余内容无实义切点，按
        // 预算原样成段）。预算窗内全是空白 = 空格/制表长跑（换行残留已
        // 在循环顶部剥除，此处是缩进/空白符病理输入）：消费不成段，
        // 终止性由推进保证；全部消费完而 out 仍空 → 回落单段原样。
        if head.trim().is_empty() {
            remaining = &remaining[byte_end..];
            continue;
        }
        out.push(head.to_string());
        remaining = &remaining[byte_end..];
    }

    if out.is_empty() {
        // 全分隔符输入（每轮 ①② 落空、③ 段全为空白）→ 单段原样保底
        // （内容不蒸发；纯空白消息是否该发由通道层既有语义管）。
        return vec![content.to_string()];
    }
    out
}
