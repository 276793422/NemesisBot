//! Message-ID 面（QQ/163 等公共邮箱反垃圾评分项）：生成 / 写头 / 提取三函数
//! 的契约——单一真相源（build_smtp_message 内部生成 + extract_message_id
//! 回执提取）保证「回执 id == 载荷头 id」，二次调用值不同 = 回执造假。

use base64::Engine;
use nemesis_mail_protocol::{
    build_smtp_message, decode_body_cte, decode_rfc2047, encode_body_mime, encode_rfc2047_subject,
    extract_email_address, extract_message_id, generate_message_id, parse_email_body,
    parse_email_headers, prepare_smtp_payload,
};

#[test]
fn test_build_smtp_message_writes_message_id_header() {
    let msg = build_smtp_message("bot@example.com", "user@x.com", "Hi", "body");
    // 头区单行、Date 之后 MIME-Version 之前（顺序稳定即提取前缀匹配成立）
    assert!(
        msg.contains("\r\nMessage-ID: <"),
        "missing Message-ID header, got: {msg:?}"
    );
    // 行以 > 收尾（RFC 5322 id-quoted 形态）
    let line = msg
        .split("\r\n")
        .find(|l| l.starts_with("Message-ID: "))
        .expect("Message-ID line");
    assert!(line.ends_with('>'), "id must be <...>, got: {line:?}");
}

#[test]
fn test_extract_message_id_roundtrip_matches_payload() {
    let msg = build_smtp_message("bot@example.com", "user@x.com", "Hi", "body");
    let mid = extract_message_id(&msg);
    assert!(mid.starts_with('<') && mid.ends_with('>'), "got: {mid:?}");
    // 回执一致性契约：提取值 == 载荷头里的值（同一条消息，不是重新生成）
    let line_mid = msg
        .split("\r\n")
        .find_map(|l| l.strip_prefix("Message-ID: "))
        .expect("header present")
        .trim();
    assert_eq!(mid, line_mid);
}

#[test]
fn test_extract_message_id_missing_header_is_empty() {
    assert_eq!(extract_message_id("From: a@x\r\n\r\nbody"), "");
    assert_eq!(extract_message_id(""), "");
}

#[test]
fn test_generate_message_id_domain_and_shape() {
    let mid = generate_message_id("bot@example.com");
    assert!(
        mid.starts_with('<') && mid.ends_with("@example.com>"),
        "got: {mid}"
    );
    // <millis.nanos@domain> 两段数字
    let inner = mid.trim_start_matches('<').trim_end_matches('>');
    let (left, domain) = inner.split_once('@').expect("domain part");
    assert_eq!(domain, "example.com");
    assert!(
        left.split('.')
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    );
    // 无 @ 的 from → 兜底域
    let mid2 = generate_message_id("opaque-sender");
    assert!(mid2.ends_with("@mailbot.local>"), "got: {mid2}");
}

#[test]
fn test_generate_message_id_unique_per_call() {
    let a = generate_message_id("a@x.com");
    let b = generate_message_id("a@x.com");
    assert_ne!(a, b, "two calls must not collide (millis.nanos)");
}

// ---- BUG-20261120-039 回归锁：域名净化（显示名形态 + CR/LF 注入面） ----

#[test]
fn test_generate_message_id_display_name_form() {
    // 显示名形态：域名取尖括号内地址，不得产出 "com>" 畸形域
    let mid = generate_message_id("John Doe <john@example.com>");
    assert!(mid.ends_with("@example.com>"), "got: {mid}");
    assert_eq!(
        mid.matches('>').count(),
        1,
        "single closing bracket, got: {mid}"
    );
}

#[test]
fn test_generate_message_id_strips_crlf_header_injection() {
    // 纵深防御：from 混入 CR/LF 不得进 Message-ID（头断行注入面——
    // 对齐 build_smtp_message 对 From/To/Subject 的 header_safe 同族）。
    // 攻击串注入段不得含 '@'（含 '@' 时 rsplit_once 取到注入段的 '@'，
    // CRLF 落入被丢弃的 local part——旧代码也安全，测试失去区分度）。
    let mid = generate_message_id("user@qq.com\r\nX-Inject: pwned");
    assert!(!mid.contains('\r') && !mid.contains('\n'), "got: {mid:?}");
    // 端到端：build_smtp_message 头区每行都是已知字段前缀（注入的
    // "X-Inject: pwned" 断行头会同时打破行数与前缀断言）
    let msg = build_smtp_message("user@qq.com\r\nX-Inject: pwned", "to@x.com", "s", "b");
    let header_zone = msg.split("\r\n\r\n").next().unwrap_or("");
    let header_lines: Vec<&str> = header_zone.split("\r\n").collect();
    assert_eq!(header_lines.len(), 7, "header lines: {header_lines:?}");
    let known = [
        "From: ",
        "To: ",
        "Subject: ",
        "Date: ",
        "Message-ID: ",
        "MIME-Version: ",
        "Content-Type: ",
    ];
    for l in &header_lines {
        assert!(
            known.iter().any(|p| l.starts_with(p)),
            "unexpected header line: {l:?}"
        );
    }
}

// ---- BUG-20261120-040 回归锁：信封终结符只剥末行 ----

#[test]
fn test_parse_email_body_keeps_paren_line_in_content() {
    // 正文含 ")" 独立行：只剥末行信封终结符，正文行保留
    let responses = vec![
        "* 1 FETCH (BODY[TEXT] {6}".to_string(),
        ")".to_string(),
        "text".to_string(),
        ")".to_string(),
    ];
    let body = parse_email_body(&responses, "");
    assert_eq!(body, ")\ntext");
}

#[test]
fn test_parse_email_body_no_trailing_paren_envelope() {
    // 无信封 ")"（服务器省略形态）：末行是正文则不剥
    let responses = vec!["* 1 FETCH (BODY[TEXT] {3}".to_string(), "abc".to_string()];
    let body = parse_email_body(&responses, "");
    assert_eq!(body, "abc");
}

// ---- BUG-20261202-018 回归锁：正文行 `* …FETCH…` 不被当骨架行吞 ----

#[test]
fn test_parse_email_body_keeps_star_fetch_lookalike_content_lines() {
    // 正文（literal 内容区）以 `* ` 开头且含 FETCH 词（星号 bullet /
    // 技术文档）：非 RFC 3501 untagged FETCH 语法（`* <纯数字> FETCH`）
    // → 保留。旧词面 contains("FETCH") 会静默吞掉这三行。
    let responses = vec![
        "* 1 FETCH (BODY[TEXT] {42}".to_string(),
        "* FETCH API 状态轮询".to_string(),
        "* 5 points for FETCH style".to_string(),
        "* 星号普通行".to_string(),
    ];
    let body = parse_email_body(&responses, "");
    assert_eq!(
        body,
        "* FETCH API 状态轮询\n* 5 points for FETCH style\n* 星号普通行"
    );
}

#[test]
fn test_parse_email_body_still_strips_real_fetch_skeleton() {
    // 真骨架行（`* <纯数字> FETCH …`）照剥——语法锚定收紧不破既有契约
    let responses = vec![
        "* 1 FETCH (UID 5 BODY[TEXT] {3}".to_string(),
        "abc".to_string(),
        ")".to_string(),
    ];
    let body = parse_email_body(&responses, "");
    assert_eq!(body, "abc");
}

// ---- BUG-20261123-034 回归锁：DATA 载荷点填充覆盖首行行首点 ----

#[test]
fn test_prepare_smtp_payload_stuffs_first_line_leading_dot() {
    // 首行恰为单独 "."：不被填充时服务端当 DATA 终止符、余下字节当命令
    let out = prepare_smtp_payload(".\r\nQUIT\r\n");
    assert!(
        out.starts_with(".."),
        "first line must be stuffed, got: {out:?}"
    );
    // 首行以点开头的非终止形态同样补一个前导点
    let out = prepare_smtp_payload(".hidden\r\nbody");
    assert!(out.starts_with("..hidden"), "got: {out:?}");
}

#[test]
fn test_prepare_smtp_payload_stuffs_leading_dot_after_crlf_normalization() {
    // 裸 LF 形态的首行点：先归一成 CRLF 再判首字节——两条路径都要命中
    let out = prepare_smtp_payload(".\nbody");
    assert!(out.starts_with(".."), "got: {out:?}");
    let out = prepare_smtp_payload(".body");
    assert!(out.starts_with("..body"), "got: {out:?}");
}

#[test]
fn test_prepare_smtp_payload_stuffs_subsequent_dot_lines() {
    // 既有契约（BUG-20261112-111③）：后续行行首点填充不回退
    let out = prepare_smtp_payload("From: a@b\r\n\r\nline1\r\n.dot\r\n");
    assert!(out.contains("\r\n..dot\r\n"), "got: {out:?}");
    assert!(
        out.starts_with("From: a@b"),
        "header first line untouched, got: {out:?}"
    );
}

#[test]
fn test_prepare_smtp_payload_normal_eol_normalization_unchanged() {
    // 既有归一契约：裸 LF/CR → CRLF
    let out = prepare_smtp_payload("a\nb\rc\r\n.d");
    assert_eq!(out, "a\r\nb\r\nc\r\n..d");
}

// ---- BUG-20261129-036 回归锁：RFC 5322 §3.4 CFWS 注释形态地址提取 ----
// 裸地址形态合法允许 CFWS 注释（"addr (Name)" 是 sendmail 弹回/部分 MUA
// 的实发形态）——注释残留即污染 chat_id（allow-list 误拦）与 RCPT TO
// envelope（501 → 回信投递失败）。

#[test]
fn test_extract_email_address_strips_trailing_comment() {
    assert_eq!(
        extract_email_address("john@example.com (John Doe)"),
        "john@example.com"
    );
}

#[test]
fn test_extract_email_address_strips_leading_comment() {
    assert_eq!(
        extract_email_address("(Mail Delivery Subsystem) postmaster@example.com"),
        "postmaster@example.com"
    );
}

#[test]
fn test_extract_email_address_strips_nested_comment() {
    assert_eq!(
        extract_email_address("user@example.com (outer (inner) again)"),
        "user@example.com"
    );
}

#[test]
fn test_extract_email_address_quoted_local_part_with_parens_untouched() {
    // 引号 local part 内的括号不是注释——不剥
    assert_eq!(
        extract_email_address(r#""a(b)"@example.com"#),
        r#""a(b)"@example.com"#
    );
}

#[test]
fn test_generate_message_id_comment_form_domain_clean() {
    // 消息 id 域名同源受益：注释尾巴不得进 Message-ID 域段
    let mid = generate_message_id("user@example.com (John)");
    assert!(mid.ends_with("@example.com>"), "got: {mid}");
}

// ---- BUG-20261129-037 回归锁：RFC 5322 §2.2.3 折叠头 unfolding ----
// 头值跨行（续行 WSP 起头）时旧行解析把值截断为首行：折叠 From → 提取
// 无 '@' → 空串 → 发布闸丢弃且 \Seen 已标（永久丢信）；折叠 Subject 截断。

#[test]
fn test_parse_email_headers_unfolds_folded_from() {
    let responses = vec![
        "* 1 FETCH (BODY[HEADER] {78}".to_string(),
        "From: John Doe".to_string(),
        " <john@example.com>".to_string(),
        "Subject: hi".to_string(),
        "Message-ID: <m3@example.com>".to_string(),
        ")".to_string(),
    ];
    let (from, subject, message_id, _) = parse_email_headers(&responses);
    assert_eq!(from, "John Doe <john@example.com>", "got: {from:?}");
    assert_eq!(subject, "hi");
    assert_eq!(message_id, "m3@example.com");
    // 端到端：提取地址干净（发布/回信路径可用）
    assert_eq!(extract_email_address(&from), "john@example.com");
}

#[test]
fn test_parse_email_headers_unfolds_folded_subject() {
    // tab 起头续行（RFC 5322 折行允许 SP/TW WSP）合并回 Subject 值
    let responses = vec![
        "* 1 FETCH (BODY[HEADER] {90}".to_string(),
        "From: a@x.com".to_string(),
        "Subject: meeting".to_string(),
        "\ttomorrow at noon".to_string(),
        ")".to_string(),
    ];
    let (_, subject, _, _) = parse_email_headers(&responses);
    assert_eq!(subject, "meeting tomorrow at noon", "got: {subject:?}");
}

// ==================== 骨架行锚定精确性（literal 误判修复） ====================

#[test]
fn test_parse_email_headers_braced_header_lines_not_literal() {
    // 头值含花括号对（RFC 5321 local-part 合法含 `{}`、Subject 常见 `{id}`
    // 形态）不得误判为 IMAP literal 骨架行——宽松 contains('{') 判定会把
    // 该行跳过丢弃 + in_literal 永久置位：From 丢失 = chat_id 提取失败 →
    // 发布闸丢弃且 STORE \Seen 已先行 = 静默永久丢信。
    let responses = vec![
        "* 1 FETCH (UID 1 BODY[HEADER] {96}".to_string(),
        "From: admin{1}@example.com".to_string(),
        "Subject: [issue {42}] done".to_string(),
        "Message-ID: <m7@example.com>".to_string(),
        ")".to_string(),
    ];
    let (from, subject, message_id, _) = parse_email_headers(&responses);
    assert_eq!(from, "admin{1}@example.com", "got: {from:?}");
    assert_eq!(subject, "[issue {42}] done", "got: {subject:?}");
    assert_eq!(message_id, "m7@example.com");
    // 端到端：提取地址干净（发布/回信路径可用）
    assert_eq!(extract_email_address(&from), "admin{1}@example.com");
}

#[test]
fn test_parse_email_headers_trailing_literal_still_anchored() {
    // 修复不得破坏骨架行锚定：行尾 {N} 纯数字仍置 in_literal，后续头行
    // 进 header_data 可提取（KeepExisting 路径语义保真）。
    let responses = vec![
        "* 1 FETCH (UID 1 BODY[HEADER] {52}".to_string(),
        "From: alice@example.com".to_string(),
        "Subject: {just} plain".to_string(),
        ")".to_string(),
    ];
    let (from, subject, _, _) = parse_email_headers(&responses);
    assert_eq!(from, "alice@example.com", "got: {from:?}");
    assert_eq!(subject, "{just} plain", "got: {subject:?}");
}

#[test]
fn test_trailing_literal_size_shapes() {
    use nemesis_mail_protocol::trailing_literal_size;
    assert_eq!(
        trailing_literal_size("* 1 FETCH (BODY[TEXT] {10}"),
        Some(10)
    );
    assert_eq!(trailing_literal_size("x {0}"), Some(0));
    assert_eq!(trailing_literal_size("* 1 FETCH (BODY[] {}"), None);
    assert_eq!(
        trailing_literal_size("* 1 FETCH (BODY[] {99999999999}"),
        None,
        "11 位超 usize 解析安全上限"
    );
    assert_eq!(trailing_literal_size("* 1 FETCH (BODY[] {12a}"), None);
    assert_eq!(trailing_literal_size("{10} tail"), None);
    assert_eq!(trailing_literal_size("plain line"), None);
    // 修复面：行中花括号对 / 非数字花括号组 = 非 literal（头行不丢）
    assert_eq!(trailing_literal_size("Subject: [issue {42}] done"), None);
    assert_eq!(trailing_literal_size("From: admin{1}@example.com"), None);
    assert_eq!(trailing_literal_size("Subject: {urgent} server down"), None);
}

#[test]
fn test_parse_email_headers_header_shape_line_with_trailing_digits_kept() {
    // BUG-20261204-019：头字段形态行行尾恰为 {纯数字}（模板/编号类主题
    // 实务形态 `Subject: 月报{2026}`）不得被 literal 锚定吞掉——literal
    // 声明行在协议位置恒为响应骨架（`* N FETCH …` / tagged 行），不以
    // RFC 5322 头字段形态起头；头形态行豁免后照常进头解析。修复前该行
    // 被跳过 = Subject 槽静默空（BUG-20261202-018「静默吞」同族残余，
    // 违反其「宁可误保不误吞」哲学）。
    let responses = vec![
        "* 1 FETCH (UID 1 BODY[HEADER] {88}".to_string(),
        "From: alice@example.com".to_string(),
        "Subject: 月报{2026}".to_string(),
        "Message-ID: <m9@example.com>".to_string(),
        ")".to_string(),
    ];
    let (from, subject, message_id, _) = parse_email_headers(&responses);
    assert_eq!(from, "alice@example.com", "got: {from:?}");
    assert_eq!(subject, "月报{2026}", "got: {subject:?}");
    assert_eq!(message_id, "m9@example.com", "got: {message_id:?}");
}

#[test]
fn test_parse_email_headers_skeleton_literal_still_skipped_with_colon_free_shape() {
    // 019 豁免不得反向破坏锚定：非头形态（无冒号）+ 行尾 {N} 照跳。
    let responses = vec![
        "* 1 FETCH (UID 1 BODY[HEADER] {52}".to_string(),
        "From: alice@example.com".to_string(),
        "Subject: {just} plain".to_string(),
        ")".to_string(),
    ];
    let (from, subject, _, _) = parse_email_headers(&responses);
    assert_eq!(from, "alice@example.com", "got: {from:?}");
    assert_eq!(subject, "{just} plain", "got: {subject:?}");
}

#[test]
fn test_encode_subject_long_ascii_becomes_encoded_words_roundtrip() {
    // BUG-20261208-053：超长 ASCII 主题（外部来信经回信复用可任意长）走
    // encoded-word 切块——头行总长不破 RFC 5322 §2.1.1 998 硬限；解码端
    // 对称还原原文（B-decode UTF-8 对 ASCII 内容恒等）。
    let original = "lorem ipsum dolor ".repeat(60); // 1080 字符 > 900 阈值
    let encoded = encode_rfc2047_subject(&original);
    assert!(
        encoded.starts_with("=?UTF-8?B?"),
        "long ascii subject must be encoded, got prefix: {:?}",
        &encoded[..encoded.len().min(30)]
    );
    for line in encoded.split("\r\n") {
        assert!(
            line.len() <= 998,
            "folded line len {} breaks RFC 5322 hard limit",
            line.len()
        );
    }
    assert_eq!(
        decode_rfc2047(&encoded),
        original,
        "roundtrip must restore original"
    );
}

#[test]
fn test_encode_subject_ascii_within_threshold_unchanged() {
    // 阈值内 ASCII 原样（零漂移既有基线）。
    let short = "plain ascii subject ".repeat(45); // 900 字符 == 阈值
    assert_eq!(encode_rfc2047_subject(&short), short);
    let tiny = "hello";
    assert_eq!(encode_rfc2047_subject(tiny), tiny);
}

#[test]
fn test_encode_body_mime_folds_long_ascii_lines() {
    // BUG-20261208-053：ASCII 正文超长行折叠（RFC 5321 文本行 1000 字节
    // 硬限）——折点在空白处（词完整），折后每行 ≤ 预算。
    let long_line = "alpha beta gamma delta ".repeat(120); // 2760 字符单行
    let (cte, out) = encode_body_mime(&long_line);
    assert!(cte.is_empty(), "ascii body keeps no CTE header");
    for line in out.split('\n') {
        assert!(
            line.len() <= 900,
            "folded body line len {} breaks budget",
            line.len()
        );
    }
    // 词完整：折行不劈词（每行首尾词完整——去折点空格后词序列不变）。
    let joined = out.replace('\n', " ");
    let normalized: Vec<&str> = joined.split_whitespace().collect();
    let original_words: Vec<&str> = long_line.split_whitespace().collect();
    assert_eq!(
        normalized, original_words,
        "word sequence must survive folding"
    );
}

#[test]
fn test_encode_body_mime_normal_ascii_unchanged() {
    // 全行 ≤ 预算的 ASCII 正文零字节漂移（含尾随换行与行尾 CR 原样）。
    let body = "line one\r\nline two\nline three\n";
    let (cte, out) = encode_body_mime(body);
    assert!(cte.is_empty());
    assert_eq!(out, body);
}

#[test]
fn test_parse_email_body_cte_with_cfws_comment_still_decodes() {
    // BUG-20261208-054：CTE 值携 CFWS 注释（RFC 2045 合法形态，unfold 合并
    // 折行后残留）——按机制 token 归一后比较，解码臂不再识别失效。
    let body_lines = vec!["aGVsbG8gYm90".to_string()]; // "hello bot"
    let out = parse_email_body(&body_lines, "base64 (generated by mua)");
    assert_eq!(
        out, "hello bot",
        "cfws-commented cte must still decode, got: {out:?}"
    );
}

// ---------------------------------------------------------------------------
// decode_body_cte（读侧出口 CTE 解码单一真相源——IMAP 路径与 plugin-mail
// store 读出口共用；base64 臂提炼自 parse_email_body）
// ---------------------------------------------------------------------------

#[test]
fn test_decode_body_cte_base64_chinese_decodes() {
    let encoded = base64::engine::general_purpose::STANDARD.encode("你好世界");
    let out = decode_body_cte(&encoded, "base64");
    assert_eq!(out, "你好世界", "base64 中文正文应解码回原文，got: {out:?}");
}

#[test]
fn test_decode_body_cte_base64_folded_whitespace_normalized() {
    // 76 字符折行 + CRLF（出站 encode_body_mime 形态）——剥空白后解码归一。
    let long = "测".repeat(50); // 150 字节 → base64 200 字符必折行
    let encoded = base64::engine::general_purpose::STANDARD.encode(&long);
    let folded: String = encoded
        .as_bytes()
        .chunks(76)
        .map(|c| format!("{}\r\n", String::from_utf8(c.to_vec()).unwrap()))
        .collect();
    let out = decode_body_cte(&folded, "BASE64"); // CTE 大小写不敏感
    assert_eq!(out, long, "折行 base64 应剥空白解码，got: {out:?}");
}

#[test]
fn test_decode_body_cte_other_cte_passthrough() {
    // 7bit / quoted-printable / 缺头空串 → 原样（qp 不做半吊子解码）。
    assert_eq!(decode_body_cte("raw text", "7bit"), "raw text");
    assert_eq!(
        decode_body_cte("raw=20text", "quoted-printable"),
        "raw=20text"
    );
    assert_eq!(decode_body_cte("raw text", ""), "raw text");
}

#[test]
fn test_decode_body_cte_corrupt_base64_honest_note() {
    let out = decode_body_cte("!!!not-base64!!!", "base64");
    assert!(
        out.starts_with("[邮件正文 base64 解码失败"),
        "损坏 base64 应诚实注记，got: {out:?}"
    );
    assert!(
        out.contains("!!!not-base64!!!"),
        "注记须附原文，got: {out:?}"
    );
}

#[test]
fn test_decode_body_cte_cfws_comment_token_still_decodes() {
    // CTE 值携 CFWS 注释（BUG-20261208-054 语义在提炼后的纯函数上保持）。
    let encoded = base64::engine::general_purpose::STANDARD.encode("hi");
    let out = decode_body_cte(&encoded, "base64 (by mua)");
    assert_eq!(
        out, "hi",
        "CFWS 注释形态 CTE 应按机制 token 解码，got: {out:?}"
    );
}
