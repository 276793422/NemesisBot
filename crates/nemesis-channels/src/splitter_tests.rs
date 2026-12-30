//! B73 分段器单测（PLAN 验收：三族边界 / 段落优先 / 硬切 / 顺序）。

use crate::splitter::{
    SplitLimit, SplitUnit, default_split_limit, self_splitting_channels_for_test, split_exempt,
    split_message,
};

fn chars(n: usize) -> SplitLimit {
    SplitLimit {
        max: n,
        unit: SplitUnit::Chars,
    }
}

fn bytes(n: usize) -> SplitLimit {
    SplitLimit {
        max: n,
        unit: SplitUnit::Bytes,
    }
}

fn utf16(n: usize) -> SplitLimit {
    SplitLimit {
        max: n,
        unit: SplitUnit::Utf16,
    }
}

/// 通用不变量：段非空且非纯空白（强制成段臂除外）、每段计量 ≤ 限长
/// （强制成段臂除外）、段序拼接是原文的子序列（内容不丢不乱）。
fn assert_invariants(content: &str, limit: &SplitLimit, segs: &[String]) {
    assert!(!segs.is_empty(), "产出段不得为空表：{content:?}");
    let it = content.char_indices().collect::<Vec<_>>();
    let mut cursor = 0usize;
    for seg in segs {
        assert!(
            !seg.trim().is_empty(),
            "产出段不得为空/纯空白：segs={segs:?}"
        );
        assert!(
            limit.unit.measured_len(seg) <= limit.max,
            "段超限：unit={:?} max={} seg_measured={}",
            limit.unit,
            limit.max,
            limit.unit.measured_len(seg)
        );
        // 子序列：每段首字符在原文剩余部分中按序出现。
        let first = seg.chars().next().expect("non-empty seg");
        let pos = it[cursor..]
            .iter()
            .position(|(_, c)| *c == first)
            .map(|p| p + cursor)
            .unwrap_or_else(|| panic!("段首字符不在原文剩余部分：segs={segs:?}"));
        cursor = pos + 1;
    }
}

#[test]
fn b73_short_or_empty_content_single_segment() {
    assert_eq!(split_message("hello", &chars(100)), vec!["hello"]);
    assert_eq!(split_message("", &chars(10)), vec![""]);
    // 恰好等于限长 = 单段（不切）。
    assert_eq!(split_message("12345", &chars(5)), vec!["12345"]);
}

#[test]
fn b73_chars_paragraph_boundary_takes_priority() {
    // 预算内同时有段落边界（后段）与单换行——贪心取最后一位的空行。
    let content = "AAAA\nBBBB\n\nCCCC\nDDDD"; // 20 chars
    let segs = split_message(content, &chars(12));
    assert_eq!(segs, vec!["AAAA\nBBBB", "CCCC\nDDDD"]);
    assert_invariants(content, &chars(12), &segs);
}

#[test]
fn b73_single_newline_fallback_when_no_blank_line() {
    let content = "AAAA\nBBBB\nCCCC\nDDDD"; // 19 chars
    let segs = split_message(content, &chars(12));
    assert_eq!(segs, vec!["AAAA\nBBBB", "CCCC\nDDDD"]);
    assert_invariants(content, &chars(12), &segs);
}

#[test]
fn b73_hard_cut_without_separators() {
    let content = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let segs = split_message(content, &chars(10));
    assert_eq!(segs, vec!["ABCDEFGHIJ", "KLMNOPQRST", "UVWXYZ"]);
    assert_invariants(content, &chars(10), &segs);
}

#[test]
fn b73_bytes_budget_never_splits_multibyte() {
    // 你好你好你好(18B) \n(1B) 世界世界(12B) = 31B；max=10B。
    let content = "你好你好你好\n世界世界";
    let segs = split_message(content, &bytes(10));
    // 轮 1：你好你=9B（第 4 个汉字 +3 = 12 超限）→ 硬切；轮 2：好你好\n
    // =10B 恰满预算，切在 \n（左侧「好你好」有实义）；轮 3：世界世界
    // 12B>10B → 硬切 世界世 + 余 界。
    assert_eq!(segs, vec!["你好你", "好你好", "世界世", "界"]);
    for seg in &segs {
        assert!(seg.len() <= 10, "bytes 段超限：{seg:?}");
    }
    assert_invariants(content, &bytes(10), &segs);
}

#[test]
fn b73_utf16_budget_never_splits_surrogate_pair() {
    // 😀 = 2 UTF-16 units（astral）；max=5 → 每段 2 emoji（4 units）。
    let content = "😀😀😀😀😀😀";
    let segs = split_message(content, &utf16(5));
    assert_eq!(segs, vec!["😀😀", "😀😀", "😀😀"]);
    for seg in &segs {
        let units: usize = seg.chars().map(char::len_utf16).sum();
        assert!(units <= 5, "utf16 段超限：{seg:?}");
    }
    assert_invariants(content, &utf16(5), &segs);
}

#[test]
fn b73_overwide_char_forced_advance_terminates() {
    // 单 emoji（2 units）宽于整个预算（max=1）→ 强制成段推进，不死循环。
    let content = "😀a😀";
    let segs = split_message(content, &utf16(1));
    assert_eq!(segs, vec!["😀", "a", "😀"]);
}

#[test]
fn b73_leading_blank_line_produces_no_empty_segment() {
    // BUG-20261121-044 同款防护：前导空行不产空段/纯空白段。
    let content = "\n\npara1\n\npara2";
    let segs = split_message(content, &chars(10));
    assert_eq!(segs, vec!["\n\npara1", "para2"]);
    assert_invariants(content, &chars(10), &segs);
}

#[test]
fn b73_leading_whitespace_never_yields_whitespace_only_segment() {
    // 切点左侧纯空白（前导空格撞贪心空行/换行切点）→ 落硬切整段推进，
    // 不产纯空白段。
    let content = "  \n\nAAAA\nBBBB";
    let segs = split_message(content, &chars(8));
    assert_invariants(content, &chars(8), &segs);
    // 段落臂因左侧纯空白落空 → 首段是预算内原始前缀（内容忠实）。
    assert_eq!(segs[0], "  \n\nAAAA");
}

#[test]
fn b73_crlf_paragraph_boundary() {
    let content = "AAAA\r\n\r\nBBBB\r\n\r\nCCCC";
    let segs = split_message(content, &chars(14));
    assert_eq!(segs, vec!["AAAA", "BBBB\r\n\r\nCCCC"]);
    assert_invariants(content, &chars(14), &segs);
}

#[test]
fn b73_crlf_newline_consumes_carriage_return() {
    let content = "AAAA\r\nBBBB\r\nCCCC\r\nDDDD";
    let segs = split_message(content, &chars(15));
    assert_eq!(segs, vec!["AAAA\r\nBBBB", "CCCC\r\nDDDD"]);
    assert_invariants(content, &chars(15), &segs);
}

#[test]
fn b73_separator_at_budget_edge_terminates_cleanly() {
    // 空行切点恰在预算末位：切完 remaining 恰为余段。
    let content = "AAAA\nBBBB\n\nCC"; // 13 chars, max=12
    let segs = split_message(content, &chars(12));
    assert_eq!(segs, vec!["AAAA\nBBBB", "CC"]);
}

#[test]
fn b73_default_table_entries() {
    // 高置信默认表：slack 一手查证 40000 chars；whatsapp/wecom PLAN 拍板。
    let wa = default_split_limit("whatsapp").expect("whatsapp in table");
    assert_eq!(wa.max, 4096);
    assert_eq!(wa.unit, SplitUnit::Chars);
    let sl = default_split_limit("slack").expect("slack in table");
    assert_eq!(sl.max, 40_000);
    assert_eq!(sl.unit, SplitUnit::Chars);
    let wc = default_split_limit("wecom").expect("wecom in table");
    assert_eq!(wc.max, 2048);
    assert_eq!(wc.unit, SplitUnit::Bytes);

    // 查证未落地 / 设计排除：不进默认表。
    assert_eq!(
        default_split_limit("mattermost"),
        None,
        "mattermost 官方限值未查证落地，不进默认表"
    );
    assert_eq!(default_split_limit("email"), None, "email 不分段");
    // 自带分段通道不进默认表。
    for name in ["bluesky", "discord", "irc", "line", "mastodon", "telegram"] {
        assert_eq!(
            default_split_limit(name),
            None,
            "{name} 自带分段，不进默认表"
        );
    }
    assert_eq!(default_split_limit("web"), None);
    assert_eq!(default_split_limit("no-such-channel"), None);
}

#[test]
fn b73_split_exempt_channels() {
    // 自带分段 6 通道 + rpc 结构性豁免；web/自定义通道不豁免。
    for name in self_splitting_channels_for_test() {
        assert!(split_exempt(name), "{name} 应豁免");
    }
    assert!(split_exempt("rpc"));
    assert!(!split_exempt("web"));
    assert!(!split_exempt("whatsapp"));
    assert!(!split_exempt("wecom"));
    assert!(!split_exempt("slack"));
}

#[test]
fn b73_unit_parse() {
    assert_eq!(SplitUnit::parse("chars"), Some(SplitUnit::Chars));
    assert_eq!(SplitUnit::parse("UTF16"), Some(SplitUnit::Utf16));
    assert_eq!(SplitUnit::parse("Bytes"), Some(SplitUnit::Bytes));
    assert_eq!(SplitUnit::parse("chars "), None, "不静默纠偏：带空白=未知");
    assert_eq!(SplitUnit::parse(""), None);
    assert_eq!(SplitUnit::parse("char"), None);
    assert_eq!(SplitUnit::Chars.as_str(), "chars");
    assert_eq!(SplitUnit::Utf16.as_str(), "utf16");
    assert_eq!(SplitUnit::Bytes.as_str(), "bytes");
}

#[test]
fn b73_trailing_whitespace_remainder_never_yields_segment() {
    // 复查修复回归：分隔符消费后的尾部空白余量不成段——此前走「剩余
    // ≤max」快路径直推，"abcd\n\n" max=4 会漏出纯空白尾段。
    let content = "abcd\n\n";
    let segs = split_message(content, &chars(4));
    assert_eq!(segs, vec!["abcd"]);
    assert_invariants(content, &chars(4), &segs);
}

#[test]
fn b73_all_separator_content_falls_back_to_single_segment() {
    // 复查修复回归：全分隔符病理输入每轮只消费不成段 → out 空 → 回落
    // 单段原样（文档声明的「不蒸发」此前实际不成立：③ 臂直推空白段，
    // 兜底分支不可达）。回落段允许纯空白/超限（保底语义），不进通用
    // 不变量。
    let content = "\n\n\n\n\n\n\n\n";
    let segs = split_message(content, &chars(4));
    assert_eq!(segs, vec![content]);
}

#[test]
fn b73_mid_content_whitespace_run_consumed_not_emitted() {
    // 中部超预算空白长跑：空白窗只消费不成段，两侧实义内容各自成段；
    // 窗首换行残留（循环顶部剥除）不带入段。
    let content = "ab\n\n\ncd";
    let segs = split_message(content, &chars(2));
    assert_eq!(segs, vec!["ab", "cd"]);
    assert_invariants(content, &chars(2), &segs);
    // ① 臂贪心取预算内**最后一位**空行：3 连换行的最后一对恰落预算末位
    // → 前段 "x\n"（多出的换行留在前段段尾，内容忠实——只有切点处的
    // 分隔符被消费，不回溯剥段尾）；余段 "\ncd" 的窗首残留走快路径，由
    // 循环顶部剥除（复查的复查：剥除只加在硬切臂时，此形态照样带出
    // "\ncd" 段）。
    let content = "x\n\n\ncd";
    let segs = split_message(content, &chars(4));
    assert_eq!(segs, vec!["x\n", "cd"]);
    assert_invariants(content, &chars(4), &segs);
    // CRLF 残留同剥。
    let content = "x\r\n\r\n\rcd";
    let segs = split_message(content, &chars(5));
    assert_eq!(segs, vec!["x", "cd"]);
}

/// 确定性伪随机性质测试（固定种子 xorshift，无外部依赖、可复现）：对
/// 混入 \n / \r / 空格 / 制表 / NBSP / 多字节 / astral 的随机内容 × 三种
/// 计量单位 × 小预算，逐例锁定 [`split_message`] 文档声明的全部不变量。
/// 空白/分隔符病理形态靠手写用例枚举不全（复查连抓三处），改由性质
/// 测试整体兜底。
#[test]
fn b73_property_invariants_hold_on_random_inputs() {
    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next_u64() % n
        }
    }

    let alphabet: [char; 11] = [
        '\n', '\r', ' ', '\t', 'a', 'b', 'Z', '0', '你', '😀', '\u{00a0}',
    ];
    let units = [SplitUnit::Chars, SplitUnit::Utf16, SplitUnit::Bytes];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for case in 0..3000 {
        let len = rng.below(24) as usize;
        let content: String = (0..len)
            .map(|_| alphabet[rng.below(alphabet.len() as u64) as usize])
            .collect();
        let unit = units[rng.below(units.len() as u64) as usize];
        let max = 1 + rng.below(6) as usize;
        let limit = SplitLimit { max, unit };
        let segs = split_message(&content, &limit);
        let ctx = format!("case={case} unit={unit:?} max={max} content={content:?} segs={segs:?}");
        assert!(!segs.is_empty(), "产出段不得为空表：{ctx}");

        if content.trim().is_empty() {
            assert_eq!(segs, vec![content.clone()], "全空白内容回落单段原样：{ctx}");
            continue;
        }

        // 实义（非空白）字符原样保序：分隔符 / 超预算空白长跑可丢，
        // 实义内容不丢不乱。
        let text_of = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<Vec<_>>();
        let joined = segs.concat();
        assert_eq!(
            text_of(&joined),
            text_of(&content),
            "实义字符保序不丢：{ctx}"
        );

        // 单字符宽于整个预算时强制成段臂放行（限长失真换终止性）。
        let mut buf = [0u8; 4];
        let has_overwide = content
            .chars()
            .any(|c| unit.measured_len(c.encode_utf8(&mut buf)) > max);
        for (i, seg) in segs.iter().enumerate() {
            assert!(!seg.trim().is_empty(), "产出段非空且非纯空白：{ctx}");
            if !has_overwide {
                assert!(unit.measured_len(seg) <= max, "段超限：{ctx}");
            }
            if i > 0 {
                let first = seg.chars().next().expect("non-empty seg");
                assert!(
                    first != '\n' && first != '\r',
                    "非首段不得以换行残留开头：{ctx}"
                );
            }
        }
    }
}

#[test]
fn b73_overwide_whitespace_char_consumed_not_emitted() {
    // 复查修复回归：强制臂对空白字符只消费不成段。NBSP（2B）宽于
    // bytes(1) 预算 → 强制臂此前直推纯空白段。
    let segs = split_message("\u{00a0}a", &bytes(1));
    assert_eq!(segs, vec!["a"]);
    // 纯空白超限输入 → 全程只消费 → 回落单段原样不蒸发。
    let content = "\u{00a0}\u{00a0}";
    let segs = split_message(content, &bytes(1));
    assert_eq!(segs, vec![content]);
}

#[test]
fn b73_bench_long_reply_shape() {
    // agent-bench channel_split 场景的同一份回复形态（TestAIServer
    // testai-long-1.0：HEAD 头锚 + 30×（空行 + PART 标记 + 900 填充）+ 空行
    // + TAIL 尾锚，27419 chars）× 同一份 bench 配置（web 通道 20000 chars）。
    // bench 断言的「≥2 段 / 每段 ≤限长 / HEAD 首帧 / TAIL 末帧 / 30 个 PART
    // 标记各一次且按序」在分段器侧的前提在此钉死。
    let head = "B73SPLIT_HEAD\n";
    let tail = "\n\nB73SPLIT_TAIL";
    let bare = |i: usize| format!("B73PART-{i:02}:{}", "x".repeat(900));
    let part = |i: usize| format!("\n\n{}", bare(i));
    let content = format!("{head}{}{tail}", (0..30).map(part).collect::<String>());
    assert_eq!(content.chars().count(), 27_419);

    let segs = split_message(&content, &chars(20_000));

    // ① 臂贪心取预算内最后一个空行 = PART-21 前那位（PART-22 前的空行落在
    // 20000 之外）→ 首段 HEAD + PART 00..=20（19187 chars）；余段 8230 chars
    // 走快路径成段。
    assert_eq!(
        segs.len(),
        2,
        "段数应恰为 2，各段字符数 {:?}",
        segs.iter().map(|s| s.chars().count()).collect::<Vec<_>>()
    );
    assert_eq!(
        segs[0],
        format!("{head}{}", (0..21).map(part).collect::<String>())
    );
    assert_eq!(segs[0].chars().count(), 19_187);
    assert_eq!(
        segs[1],
        format!(
            "{}{tail}",
            (21..30)
                .map(|i| if i == 21 { bare(i) } else { part(i) })
                .collect::<String>()
        )
    );
    assert_eq!(segs[1].chars().count(), 8_230);
    assert_invariants(&content, &chars(20_000), &segs);

    // bench 同款标记断言：HEAD 在首段、TAIL 在末段、30 个 PART 标记各出现
    // 一次且按序（切点空行被分段器消费，concat 相等断言不成立）。
    assert!(segs[0].contains("B73SPLIT_HEAD"));
    assert!(segs[1].contains("B73SPLIT_TAIL"));
    let flat = segs.concat();
    let mut cursor = 0usize;
    for i in 0..30 {
        let marker = format!("B73PART-{i:02}");
        let hits: Vec<usize> = segs.iter().map(|s| s.matches(&marker).count()).collect();
        assert_eq!(
            hits.iter().sum::<usize>(),
            1,
            "{marker} 应恰出现一次：{hits:?}"
        );
        let at = flat[cursor..]
            .find(&marker)
            .unwrap_or_else(|| panic!("{marker} 不在段序游标之后"));
        cursor += at + marker.len();
    }
}
