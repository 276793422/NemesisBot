use super::*;

#[test]
fn test_format_rpc_response() {
    let result = format_rpc_response("abc123", "hello world");
    assert_eq!(result, "[rpc:abc123] hello world");
}

#[test]
fn test_extract_rpc_correlation_id() {
    let (id, content) = extract_rpc_correlation_id("[rpc:abc123] hello world").unwrap();
    assert_eq!(id, "abc123");
    assert_eq!(content, "hello world");
}

#[test]
fn test_extract_rpc_correlation_id_no_prefix() {
    assert!(extract_rpc_correlation_id("no prefix").is_none());
}

#[test]
fn test_new_id_unique() {
    let id1 = new_id();
    let id2 = new_id();
    assert_ne!(id1, id2);
}

#[test]
fn test_truncate_short() {
    assert_eq!(truncate("hello", 10), "hello");
}

#[test]
fn test_truncate_long() {
    assert_eq!(truncate("hello world", 8), "hello...");
}

#[test]
fn test_truncate_exactly_max_len() {
    assert_eq!(truncate("hello", 5), "hello");
}

#[test]
fn test_truncate_max_len_zero() {
    assert_eq!(truncate("hello", 0), "...");
}

#[test]
fn test_truncate_max_len_one() {
    assert_eq!(truncate("hello", 1), "...");
}

#[test]
fn test_truncate_max_len_four() {
    assert_eq!(truncate("hello", 4), "h...");
}

// --- UTF-8 safety tests ---

#[test]
fn test_truncate_chinese_at_boundary() {
    // "你好世界ABCD" = 4×3 (CJK) + 4×1 (ASCII) = 16 bytes
    // truncate to 10: budget = 10-3 = 7 bytes
    // "你好" = 6 bytes fits, "世" = 3 bytes → 6+3=9 > 7, stops at "你好"
    let s = "你好世界ABCD";
    let result = truncate(s, 10);
    assert!(result.starts_with("你好"), "got: {}", result);
    assert!(result.ends_with("..."), "got: {}", result);
    assert!(result.is_char_boundary(result.len()));
}

#[test]
fn test_truncate_exact_char_boundary() {
    // "你好" = 6 bytes, truncate to 6 → no truncation
    assert_eq!(truncate("你好", 6), "你好");
}

#[test]
fn test_truncate_single_multibyte_char() {
    // "你好" = 6 bytes, truncate to 5 → cannot fit any char in budget=2
    assert_eq!(truncate("你好", 5), "...");
}

#[test]
fn test_truncate_emoji() {
    // "Hello 🌍 World" — 🌍 is 4 bytes
    let s = "Hello 🌍 World";
    let result = truncate(s, 10);
    // "Hello " = 6 bytes, budget = 10-3 = 7, "Hello " fits, "🌍" needs 4 more = 10 > 7
    assert!(result.starts_with("Hello "), "got: {}", result);
    assert!(result.ends_with("..."), "got: {}", result);
}

#[test]
fn test_correlation_id() {
    let id = correlation_id("rpc", "chat123");
    assert_eq!(id, "rpc:chat123");
}

#[test]
fn test_correlation_id_empty_parts() {
    let id = correlation_id("", "");
    assert_eq!(id, ":");
}

#[test]
fn test_correlation_id_with_colons() {
    let id = correlation_id("rpc", "host:8080:sess1");
    assert_eq!(id, "rpc:host:8080:sess1");
}

// --- extract_rpc_correlation_id edge cases ---

#[test]
fn test_extract_rpc_correlation_id_empty_after_bracket() {
    // Content is "[rpc:abc123]" with nothing after ] — rest should be empty
    // "[rpc:abc123]" has len=12, ']' at index 11, get(12..) => Some("")
    let (id, rest) = extract_rpc_correlation_id("[rpc:abc123]").unwrap();
    assert_eq!(id, "abc123");
    assert_eq!(rest, "");
}

#[test]
fn test_extract_rpc_correlation_id_empty_id() {
    // ID between [rpc: and ] is empty
    let (id, rest) = extract_rpc_correlation_id("[rpc:] hello").unwrap();
    assert_eq!(id, "");
    assert_eq!(rest, "hello");
}

#[test]
fn test_extract_rpc_correlation_id_with_spaces() {
    let (id, rest) = extract_rpc_correlation_id("[rpc:abc123]   hello world").unwrap();
    assert_eq!(id, "abc123");
    assert_eq!(rest, "hello world"); // trim_start removes leading spaces
}

#[test]
fn test_extract_rpc_correlation_id_nested_brackets() {
    // First ']' after "[rpc:" is found
    let (id, rest) = extract_rpc_correlation_id("[rpc:abc]123] content").unwrap();
    assert_eq!(id, "abc");
    assert_eq!(rest, "123] content");
}

#[test]
fn test_extract_rpc_correlation_id_no_closing_bracket() {
    // "[rpc:abc123" has no ']' => find returns None
    assert!(extract_rpc_correlation_id("[rpc:abc123").is_none());
}

#[test]
fn test_extract_rpc_correlation_id_bracket_at_end_is_same_as_empty_after() {
    // This is the same as test_extract_rpc_correlation_id_empty_after_bracket,
    // just confirming the behavior with explicit assertion
    let result = extract_rpc_correlation_id("[rpc:abc123]");
    assert!(result.is_some());
}

#[test]
fn test_extract_rpc_correlation_id_prefix_not_rpc() {
    // Starts with [ but not [rpc:
    assert!(extract_rpc_correlation_id("[other:abc] content").is_none());
}

#[test]
fn test_extract_rpc_correlation_id_empty_string() {
    assert!(extract_rpc_correlation_id("").is_none());
}

#[test]
fn test_extract_rpc_correlation_id_partial_prefix() {
    assert!(extract_rpc_correlation_id("[rpc").is_none());
    assert!(extract_rpc_correlation_id("[rp").is_none());
}

// --- truncate edge cases ---

#[test]
fn test_truncate_max_len_two() {
    // budget = 2-3 = 0 → "..."
    assert_eq!(truncate("hello", 2), "...");
}

#[test]
fn test_truncate_max_len_three() {
    // budget = 3-3 = 0 → "..."
    assert_eq!(truncate("hello", 3), "...");
}

#[test]
fn test_truncate_empty_string() {
    assert_eq!(truncate("", 0), "");
    assert_eq!(truncate("", 10), "");
}

#[test]
fn test_truncate_unicode_fits() {
    let s = "héllo";
    assert_eq!(truncate(s, 10), "héllo");
}

#[test]
fn test_truncate_long_string() {
    let s = "a".repeat(1000);
    let result = truncate(&s, 50);
    assert_eq!(result.len(), 50); // 47 chars + "..." = 50
    assert!(result.ends_with("..."));
}

// --- new_id ---

#[test]
fn test_new_id_format() {
    let id = new_id();
    // UUID v4 format: xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx
    assert_eq!(id.len(), 36);
    assert_eq!(id.chars().filter(|&c| c == '-').count(), 4);
    // Version nibble should be 4
    let parts: Vec<&str> = id.split('-').collect();
    assert_eq!(parts.len(), 5);
    assert!(parts[2].starts_with('4')); // version 4
}

#[test]
fn test_new_id_multiple_unique() {
    let ids: Vec<String> = (0..100).map(|_| new_id()).collect();
    let unique: std::collections::HashSet<String> = ids.iter().cloned().collect();
    assert_eq!(unique.len(), 100); // All unique
}

// --- now_timestamp ---

#[test]
fn test_now_timestamp_format() {
    let ts = now_timestamp();
    // RFC 3339 format should contain 'T' and either 'Z' or '+' for timezone
    assert!(ts.contains('T'));
    // Should be parseable by chrono
    let parsed = chrono::DateTime::parse_from_rfc3339(&ts);
    assert!(parsed.is_ok());
}

#[test]
fn test_now_timestamp_monotonic() {
    let t1 = now_timestamp();
    let t2 = now_timestamp();
    // t2 should be >= t1 (both are UTC)
    assert!(t2 >= t1);
}

// --- format_rpc_response ---

#[test]
fn test_format_rpc_response_empty_content() {
    assert_eq!(format_rpc_response("id1", ""), "[rpc:id1] ");
}

#[test]
fn test_format_rpc_response_empty_id() {
    assert_eq!(format_rpc_response("", "hello"), "[rpc:] hello");
}

#[test]
fn test_format_rpc_response_roundtrip() {
    let id = "test-correlation-123";
    let content = "This is the response content";
    let formatted = format_rpc_response(id, content);
    let (extracted_id, extracted_content) = extract_rpc_correlation_id(&formatted).unwrap();
    assert_eq!(extracted_id, id);
    assert_eq!(extracted_content, content);
}

// --- floor_char_boundary ---

#[test]
fn test_floor_char_boundary_ascii() {
    assert_eq!(floor_char_boundary("hello", 3), 3);
    assert_eq!(floor_char_boundary("hello", 5), 5);
    assert_eq!(floor_char_boundary("hello", 10), 5);
}

#[test]
fn test_floor_char_boundary_multibyte() {
    // "你好世界" = 12 bytes (3 bytes each)
    let s = "你好世界";
    assert_eq!(floor_char_boundary(s, 5), 3); // 5 -> 3 (first char boundary)
    assert_eq!(floor_char_boundary(s, 4), 3); // 4 -> 3
    assert_eq!(floor_char_boundary(s, 6), 6); // exact boundary
    assert_eq!(floor_char_boundary(s, 0), 0);
}

#[test]
fn test_floor_char_boundary_empty() {
    assert_eq!(floor_char_boundary("", 0), 0);
    assert_eq!(floor_char_boundary("", 5), 0);
}

// --- ceil_char_boundary ---

#[test]
fn test_ceil_char_boundary_ascii() {
    assert_eq!(ceil_char_boundary("hello", 2), 2);
    assert_eq!(ceil_char_boundary("hello", 5), 5);
    assert_eq!(ceil_char_boundary("hello", 0), 0);
}

#[test]
fn test_ceil_char_boundary_multibyte() {
    // "你好世界" = 12 bytes
    let s = "你好世界";
    assert_eq!(ceil_char_boundary(s, 4), 6); // 4 -> 6 (next char boundary)
    assert_eq!(ceil_char_boundary(s, 5), 6); // 5 -> 6
    assert_eq!(ceil_char_boundary(s, 6), 6); // exact boundary
    assert_eq!(ceil_char_boundary(s, 0), 0);
}

#[test]
fn test_ceil_char_boundary_empty() {
    assert_eq!(ceil_char_boundary("", 0), 0);
}

// cosine_similarity_f32 — 4b layer-1 gap fill (had production callers in
// nemesis-memory vector store + providers router but zero direct tests).
#[test]
fn test_cosine_similarity_identical_direction() {
    let a = [1.0f32, 2.0, 3.0];
    let b = [2.0f32, 4.0, 6.0]; // same direction, different magnitude
    let s = cosine_similarity_f32(&a, &b);
    assert!((s - 1.0).abs() < 1e-9, "same-direction vectors: {s}");
}

#[test]
fn test_cosine_similarity_orthogonal_and_opposite() {
    let s = cosine_similarity_f32(&[1.0f32, 0.0], &[0.0f32, 1.0]);
    assert!(s.abs() < 1e-9, "orthogonal: {s}");
    let s = cosine_similarity_f32(&[1.0f32, 0.0], &[-1.0f32, 0.0]);
    assert!((s + 1.0).abs() < 1e-9, "opposite: {s}");
}

#[test]
fn test_cosine_similarity_degenerate_inputs() {
    // Length mismatch, empty, and zero vectors all defined as 0.0 (f64).
    assert_eq!(cosine_similarity_f32(&[1.0f32], &[1.0f32, 2.0]), 0.0);
    assert_eq!(cosine_similarity_f32(&[], &[]), 0.0);
    assert_eq!(cosine_similarity_f32(&[0.0f32, 0.0], &[1.0f32, 2.0]), 0.0);
}

#[test]
fn test_cosine_similarity_f64_accumulation() {
    // Known non-trivial value: [1,0,1] vs [1,1,0] => 1/ (sqrt2 * sqrt2) = 0.5
    let s = cosine_similarity_f32(&[1.0f32, 0.0, 1.0], &[1.0f32, 1.0, 0.0]);
    assert!((s - 0.5).abs() < 1e-9, "45-degree vectors: {s}");
}

// --- split_message（出站通道长消息拆分共用件）---

#[test]
fn test_split_message_short_content_single_chunk() {
    assert_eq!(split_message("hi", 10), vec!["hi"]);
    // 恰好等于预算：不拆。
    assert_eq!(split_message("0123456789", 10), vec!["0123456789"]);
}

#[test]
fn test_split_message_zero_budget_is_noop() {
    // 非法预算不拆（防 max_chars==0 误用产生无限循环）。
    assert_eq!(split_message("hello", 0), vec!["hello"]);
}

#[test]
fn test_split_message_empty_content() {
    assert_eq!(split_message("", 5), vec![""]);
}

#[test]
fn test_split_message_prefers_newline_break() {
    // 13 chars、预算 10：窗口内最后一个 \n 在 byte index 6，切点吃掉 \n。
    let chunks = split_message("aaaaaa\nbbbbbb", 10);
    assert_eq!(chunks, vec!["aaaaaa\n", "bbbbbb"]);
}

#[test]
fn test_split_message_falls_back_to_space_break() {
    let chunks = split_message("aaaaaa bbbbbb", 10);
    assert_eq!(chunks, vec!["aaaaaa ", "bbbbbb"]);
}

#[test]
fn test_split_message_hard_cut_when_no_separator() {
    let s = "x".repeat(35);
    let chunks = split_message(&s, 10);
    let lens: Vec<usize> = chunks.iter().map(|c| c.chars().count()).collect();
    assert_eq!(lens, vec![10, 10, 10, 5]);
    assert_eq!(chunks.concat(), s);
}

#[test]
fn test_split_message_char_budget_not_bytes_cjk() {
    // 25 个 CJK 字符（75 字节）：预算按 char 计而非字节 → [10,10,5]。
    let s = "你".repeat(25);
    let chunks = split_message(&s, 10);
    let lens: Vec<usize> = chunks.iter().map(|c| c.chars().count()).collect();
    assert_eq!(lens, vec![10, 10, 5]);
    assert_eq!(chunks.concat(), s);
}

#[test]
fn test_split_message_multibyte_boundary_safe() {
    // 🌍 4 字节：切点永不落字符中间（落在中间会 panic，测试即失败）。
    let s = "🌍".repeat(7);
    let chunks = split_message(&s, 3);
    let lens: Vec<usize> = chunks.iter().map(|c| c.chars().count()).collect();
    assert_eq!(lens, vec![3, 3, 1]);
    assert_eq!(chunks.concat(), s);
}

#[test]
fn test_split_message_leading_separator_no_empty_first_chunk() {
    // 首字符就是 \n：rfind 命中 index 0 被 filter 掉——不得产出空首块
    // （空首块 + 原样 rest = 死循环）。
    let s = format!("\n{}", "a".repeat(15));
    let chunks = split_message(&s, 10);
    assert!(chunks.iter().all(|c| !c.is_empty()));
    assert_eq!(chunks.concat(), s);
}

#[test]
fn test_split_message_every_chunk_within_budget() {
    // 混合文本（CJK + ASCII + 换行 + 空格）多轮拆分，逐块断言预算。
    let s = "第一段内容\nsecond section here\n第三段 continues\n".repeat(20);
    let chunks = split_message(&s, 30);
    assert!(chunks.len() > 1);
    for c in &chunks {
        assert!(c.chars().count() <= 30, "chunk len {}", c.chars().count());
    }
}

// --- split_message_utf16（Telegram / LINE 的 UTF-16 code unit 口径）---

fn utf16_units(s: &str) -> usize {
    s.chars().map(char::len_utf16).sum()
}

#[test]
fn test_split_message_utf16_astral_every_chunk_within_budget() {
    // BUG-20261113-166 回归锁：3000 个 🍎（标量 3000、UTF-16 units 6000）。
    // 标量口径下 3000 ≤ 3500 会原样单块返回——6000 units 越过 Telegram
    // 4096 硬限被整条拒收；UTF-16 口径必须拆块且逐块 ≤ 预算。
    let s = "🍎".repeat(3000);
    // 病灶钉死：标量 helper 对该内容不拆（单块 6000 units > 4096）。
    let scalar_chunks = split_message(&s, 3500);
    assert_eq!(scalar_chunks.len(), 1);
    assert_eq!(utf16_units(&scalar_chunks[0]), 6000);
    // 修复口径：拆成 2 块，逐块 ≤ 3500 units，无丢字。
    let chunks = split_message_utf16(&s, 3500);
    assert_eq!(chunks.len(), 2);
    for c in &chunks {
        assert!(utf16_units(c) <= 3500, "chunk units {}", utf16_units(c));
    }
    assert_eq!(chunks.concat(), s);
}

#[test]
fn test_split_message_utf16_cjk_bmp_counts_one_unit() {
    // BMP 常用 CJK 一字一 unit：3000 字 = 3000 units ≤ 3500，不拆。
    // （LINE 文档「部分汉字多单位计」指的是 CJK 扩展 B+ 等 astral 字。）
    let s = "你".repeat(3000);
    assert_eq!(utf16_len(&s), 3000);
    assert_eq!(split_message_utf16(&s, 3500), vec![s]);
}

#[test]
fn test_split_message_utf16_prefers_newline_break() {
    // 6 emoji(12) + \n(1) + abcdef(6) = 19 units，预算 14：\n 在窗口内
    // （emoji×6+\n+a = 14 units 恰好装下），最后 \n 优先切。
    let s = "🍎🍎🍎🍎🍎🍎\nabcdef";
    assert_eq!(utf16_len(s), 19);
    let chunks = split_message_utf16(s, 14);
    assert_eq!(chunks, vec!["🍎🍎🍎🍎🍎🍎\n", "abcdef"]);
}

#[test]
fn test_split_message_utf16_zero_budget_is_noop() {
    assert_eq!(split_message_utf16("hello", 0), vec!["hello"]);
}

#[test]
fn test_split_message_utf16_exact_budget_single_chunk() {
    // 恰好等于预算：不拆。
    let s = "🍎".repeat(1500); // 3000 units
    assert_eq!(utf16_len(&s), 3000);
    assert_eq!(split_message_utf16(&s, 3000), vec![s]);
}

#[test]
fn test_split_message_utf16_budget_smaller_than_one_char_terminates() {
    // 预算 1 连单个 emoji（2 units）都装不下：整字符让行保证前进，
    // 不得死循环/panic；无丢字。
    let s = "🍎🌍你好";
    let chunks = split_message_utf16(s, 1);
    assert_eq!(chunks.concat(), s);
    assert!(chunks.iter().all(|c| !c.is_empty()));
}

#[test]
fn test_split_message_utf16_mixed_content_every_chunk_within_budget() {
    // 混合文本（emoji + CJK + ASCII + 换行 + 空格）多轮拆分：
    // 逐块 units ≤ 预算、逐块 char boundary 安全、无丢字。
    let s = "🍎段落一\nsecond 段 🌍 here\n第三段 continues 🍎\n".repeat(20);
    let chunks = split_message_utf16(&s, 60);
    assert!(chunks.len() > 1);
    for c in &chunks {
        assert!(utf16_units(c) <= 60, "chunk units {}", utf16_units(c));
    }
    assert_eq!(chunks.concat(), s);
}

// BUG-20261116-015：守卫此前只挡零范数——非有限元素（NaN/inf，模型输出
// 嵌入无 finite 校验可达）使范数非有限穿透余弦 → 分数 NaN → 下游排序
// `partial_cmp().unwrap_or(Equal)` 违反全序（Rust ≥1.81 driftsort 可
// panic）。解析域自守有限性（dreaming.rs 同族先例 doctrine）：非有限
// 范数 = 不可比较，与零向量同待遇 0.0。
#[test]
fn test_cosine_similarity_non_finite_elements_yield_zero() {
    // NaN 元素 → norm_a = NaN，旧码 `NaN == 0.0` 为 false 穿透 → 返回 NaN。
    assert_eq!(cosine_similarity_f32(&[f32::NAN, 1.0], &[1.0, 1.0]), 0.0);
    assert_eq!(cosine_similarity_f32(&[1.0, 1.0], &[1.0, f32::NAN]), 0.0);
    // inf 元素 → norm = inf → dot/(inf).sqrt() = inf/inf = NaN（旧码穿透）。
    assert_eq!(cosine_similarity_f32(&[f32::INFINITY], &[1.0]), 0.0);
    assert_eq!(cosine_similarity_f32(&[1.0], &[f32::INFINITY]), 0.0);
    // 双 inf 同形。
    assert_eq!(
        cosine_similarity_f32(&[f32::INFINITY], &[f32::INFINITY]),
        0.0
    );
    // 有限大值（f64 累加不溢出）行为不变：正常相似度。
    let s = cosine_similarity_f32(&[1e30f32], &[1e30f32]);
    assert!((s - 1.0).abs() < 1e-9, "有限大值相似度不受守卫影响: {s}");
}

// ---------------------------------------------------------------------------
// BUG-20261205-005：审批回执语法单一权威（home-crate 决策表锚）。
// 消费方：nemesis-web remote_approval（watcher/relay 裁决）+ nemesis-agent
// loop 入站闸（吞回执防对话）。id 形态只约束「非空、无空白」——生产短
// 编号 = request_id 前 8+ 字符（limit-/creduse- 等前缀带连字符），禁止
// 字符集/长度假设复活。
// ---------------------------------------------------------------------------

#[test]
fn test_parse_approval_reply_decision_table() {
    assert_eq!(
        parse_approval_reply("/approve deadbeef"),
        Some((true, "deadbeef"))
    );
    assert_eq!(
        parse_approval_reply("  /deny 1a2b3c  "),
        Some((false, "1a2b3c"))
    );
    // 带连字符生产短编号形态（旧闸侧字符集假设的回归锚）。
    assert_eq!(
        parse_approval_reply("/approve limit-5f"),
        Some((true, "limit-5f"))
    );
    assert_eq!(
        parse_approval_reply("/approve limit-550e8400-e29b-41d4-a716-446655440000"),
        Some((true, "limit-550e8400-e29b-41d4-a716-446655440000")),
        "全量 request_id 回执同样合法（watcher 负责短编号指引）"
    );
    // 拒绝面：非前缀 / 裸命令 / 空 id / id 含空白。
    assert_eq!(parse_approval_reply("普通消息"), None);
    assert_eq!(parse_approval_reply("/approve"), None);
    assert_eq!(
        parse_approval_reply("/approved deadbeef"),
        None,
        "前缀须完整词"
    );
    assert_eq!(parse_approval_reply("/approve    "), None);
    assert_eq!(parse_approval_reply("/approve x y"), None);
}
