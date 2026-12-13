//! history_search unit tests (sixth batch) — PURE helpers only.
//!
//! The STATEFUL family (reindex/search against real session logs: the
//! fts_chinese / english / ghost-purge / idempotent / incremental tests)
//! moved to `tests/history_search_fts.rs`, a DEDICATED integration binary.
//! Reason: `default_path_manager()` is a process-global OnceLock — in this
//! lib test binary ~1400 sibling tests bake the home to the shared
//! `~/.nemesisbot` before any test here could redirect it, which is exactly
//! the cross-binary sharing that made the fts family flaky. The dedicated
//! binary sets `NEMESISBOT_HOME` to a per-process tempdir before the
//! singleton's first resolution. Do not move them back (see that file's
//! header). What remains here touches no global state.

use super::*;

#[test]
fn test_cjk_bigrams() {
    // Pure CJK run → overlapping bigrams (trailing space trimmed).
    assert_eq!(cjk_bigrams("部署文档"), "部署 署文 文档");
    // Single CJK char passes through as itself.
    assert_eq!(cjk_bigrams("好"), "好");
    // Latin words stay whole; CJK bigrammed separately.
    assert_eq!(cjk_bigrams("deploy 部署 now"), "deploy 部署 now");
    // Mixed CJK/Latin boundaries split runs.
    assert_eq!(cjk_bigrams("中文abc"), "中文 abc");
    // BUG-20261214-003：单字 CJK 邻 latin 也必须分词（此前粘成单 token
    // 「在linux」「v3版」，查「在」「版」恒零命中）。
    assert_eq!(cjk_bigrams("在Linux"), "在 Linux");
    assert_eq!(cjk_bigrams("v3版 发布"), "v3 版 发布");
    // 索引列形态：unigram + bigram（run 中间字符需独立 token 才能被单字
    // 查询等值命中；查询侧仍只用紧 bigram 形态，cjk_bigrams 上面的 pin）。
    assert_eq!(cjk_index_text("部署文档"), "部 署 文 档 部署 署文 文档");
    assert_eq!(cjk_index_text("在Linux"), "在 Linux");
    assert_eq!(cjk_index_text("好"), "好");
    // Punctuation separates words (dropped, not indexed).
    assert_eq!(cjk_bigrams("hello, 世界!"), "hello 世界");
    // Empty stays empty.
    assert_eq!(cjk_bigrams(""), "");
}

#[test]
fn test_render_hits_shapes() {
    let hits = vec![HistoryHit {
        session_key: "web_chat1".into(),
        seq: 3,
        role: "user".into(),
        timestamp: "2026-08-23T00:00:00+08:00".into(),
        snippet: "…matched text…".into(),
    }];
    let s = render_hits(&hits);
    assert!(s.contains("1 条匹配"));
    assert!(s.contains("web_chat1"));
    assert!(s.contains("matched text"));
    assert_eq!(render_hits(&[]), "没有找到匹配的历史消息。");
}

#[test]
fn test_search_empty_query() {
    assert!(search("   ", 10).is_empty());
    assert!(search("", 10).is_empty());
}

/// 补测（quality-hardening goal）：MATCH 表达式构造的直接断言。
/// 此前只经 FTS 集成测试间接走到（命中≠表达式形状正确），这里钉住三件事：
/// 短语臂 / CJK bigram 臂的形状、拉丁词不进 bigram 臂、FTS5 语法注入转义。
#[test]
fn test_match_expr_shapes_and_injection_escape() {
    // 纯英文 → 只有短语臂（无 bigram 臂）
    assert_eq!(match_expr("brown fox"), r#"content : "brown fox""#);
    // 中文 → 短语臂 + bigram 臂（cjk_bigrams 展开后逐个 OR）
    assert_eq!(
        match_expr("部署"),
        r#"content : "部署" OR content_bigram : "部署""#
    );
    assert_eq!(
        match_expr("部署文档"),
        r#"content : "部署文档" OR content_bigram : "部署" OR content_bigram : "署文" OR content_bigram : "文档""#
    );
    // 混合：拉丁词被过滤出 bigram 臂（短语臂已覆盖），CJK bigram 保留
    assert_eq!(
        match_expr("deploy 部署 now"),
        r#"content : "deploy 部署 now" OR content_bigram : "部署""#
    );
    // FTS5 注入转义：查询里的双引号翻倍，破坏短语定界
    assert_eq!(
        match_expr("he said \"hi\""),
        "content : \"he said \"\"hi\"\"\""
    );
}

// ---: 纯 helper 补测 —— CJK ext-B 字符、snippet_around 椭圆臂与
// 字符边界回路。有状态族（reindex/search_linear）按本文件头约定留在
// tests/history_search_fts.rs 专属集成二进制，不回迁。 ---

#[test]
fn cjk_bigrams_covers_extension_b_plane() {
    // U+20000..=U+2A6DF（CJK ext B）也算 CJK：单字 1-gram、双字 bigram。
    assert_eq!(cjk_bigrams("𠀀"), "𠀀");
    assert_eq!(cjk_bigrams("𠀀𠀁"), "𠀀𠀁");
    // 与拉丁词相邻时分属两段（BUG-20261214-003：单字 flush 此前不带尾随
    // 空格，「x𠀀y」粘成「x 𠀀y」单 token，查「𠀀」恒失配）。
    assert_eq!(cjk_bigrams("x𠀀y"), "x 𠀀 y");
}

#[test]
fn snippet_around_ellipsis_and_boundary_arms() {
    // 内容远长于窗口：needle 居中 → 前后都加 "…"，且切窗不 panic。
    let pad = "前".repeat(40);
    let tail = "后".repeat(40);
    let content = format!("{pad}needle{tail}");
    let s = snippet_around(&content, "needle", 40);
    assert!(s.starts_with('…'), "leading ellipsis: {s}");
    assert!(s.ends_with('…'), "trailing ellipsis: {s}");
    assert!(s.contains("needle"));
    // start = pos - 40/3 落在多字节字符中间 → floor_char_boundary 回路。
    assert!(s.chars().all(|c| !c.is_ascii_control()));

    // needle 靠开头：start=0 无前缀省略号，只有尾部 "…"。
    let head = format!("needle{}", tail);
    let s2 = snippet_around(&head, "needle", 32);
    assert!(!s2.starts_with('…'), "no leading ellipsis at pos 0: {s2}");
    assert!(s2.ends_with('…'));

    // 查询词不存在 → pos=0，同样无前缀省略号。
    let s3 = snippet_around("完全无关的短内容", "absent", 32);
    assert!(!s3.starts_with('…'), "miss query → pos 0: {s3}");

    // 空内容安全。
    assert_eq!(snippet_around("", "x", 32), "");
}

#[test]
fn snippet_around_lowercase_expanding_char_offset_mapping() {
    // to_lowercase 变长字符（İ U+0130：2B→3B）之后的命中偏移必须映射回
    // 原文偏移——此前直接把 lower 的偏移当 content 偏移用，窗口错切掉
    // 命中词首字符（"İ abc" 查 "abc"：lower 偏移 4 = content 的 'b'）。
    let content = "İ abc";
    let s = snippet_around(content, "abc", 32);
    assert!(
        s.contains("abc"),
        "expanding case: snippet must contain the hit word: {s}"
    );
    assert!(
        s.starts_with("İ"),
        "expanding case: window must not clip into the word: {s}"
    );

    // 收缩变体（ẞ U+1E9E：3B→2B）同理：命中点在收缩字符之后。
    let content2 = "Aẞ B";
    let s2 = snippet_around(content2, "b", 32);
    assert!(s2.contains('B'), "shrinking case: {s2}");

    // 变长字符在命中点之后不构成错位（命中在前面）。
    let content3 = "abc İ";
    let s3 = snippet_around(content3, "abc", 32);
    assert!(s3.starts_with("abc"), "hit before expanding char: {s3}");
}

#[test]
fn lower_offset_to_source_alignment() {
    // 直接钉住映射函数：命中段首/段中/越界三臂。
    let content = "İ abc";
    let lower = content.to_lowercase(); // "i̇ abc"：İ 展开 2B→3B
    assert_eq!(lower.len(), content.len() + 1);
    // lower 里 "abc" 起点 = 4 → 原文 'a' 起点 = 3。
    assert_eq!(lower_offset_to_source(content, 4), 3);
    // pos=0 → 首字符起点。
    assert_eq!(lower_offset_to_source(content, 0), 0);
    // pos 落在展开段中间（1..3）→ 归位到源字符（İ）起点 0。
    assert_eq!(lower_offset_to_source(content, 1), 0);
    assert_eq!(lower_offset_to_source(content, 2), 0);
    // 越界 → content.len()。
    assert_eq!(lower_offset_to_source(content, 999), content.len());
}

#[test]
fn char_boundary_helpers_floor_and_ceil() {
    // 直接钉住边界回路：中文字符 3 字节，切在中间必须被 floor/ceil 归位。
    let s = "中文边界检查";
    // floor：从中间字节往回退到边界（"中"=0..3，"文"=3..6 …）
    assert_eq!(floor_char_boundary(s, 1), 0);
    assert_eq!(floor_char_boundary(s, 4), 3);
    assert_eq!(floor_char_boundary(s, 100), s.len());
    // ceil：从中间字节前进到边界。
    assert_eq!(ceil_char_boundary(s, 1), 3);
    assert_eq!(ceil_char_boundary(s, 4), 6);
    assert_eq!(ceil_char_boundary(s, 100), s.len());
}

// ===========================================================================
// 降级路径确定性迭代序：search_linear 的 limit 截断让命中
// 子集依赖 read_dir 平台序（NTFS 字典序 vs ext4 哈希序）。收集/排序拆成
// 纯函数在此钉死：过滤 jsonl + mtime 降序 + 文件名升序 tiebreak。
// （状态族经 search() 走真索引的测试在 tests/history_search_fts.rs——
// 目录占位强降级会毒化进程级 IndexState，不可用。）
// ===========================================================================

#[test]
fn test_order_session_files_latest_first() {
    let mk = |t: u64, name: &str| {
        (
            std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(t),
            std::path::PathBuf::from(name),
        )
    };
    let mut files = vec![
        mk(100, "a_old.jsonl"),
        mk(300, "c_new.jsonl"),
        mk(200, "b_mid.jsonl"),
    ];
    order_session_files_latest_first(&mut files);
    let names: Vec<&str> = files.iter().map(|(_, p)| p.to_str().unwrap()).collect();
    assert_eq!(names, vec!["c_new.jsonl", "b_mid.jsonl", "a_old.jsonl"]);

    // mtime 并列 → 文件名升序 tiebreak（确定性不被并列破坏）。
    let mut tied = vec![mk(100, "z.jsonl"), mk(100, "a.jsonl"), mk(100, "m.jsonl")];
    order_session_files_latest_first(&mut tied);
    let names: Vec<&str> = tied.iter().map(|(_, p)| p.to_str().unwrap()).collect();
    assert_eq!(names, vec!["a.jsonl", "m.jsonl", "z.jsonl"]);

    // 幂等：已序输入再排不翻。
    order_session_files_latest_first(&mut files);
    let names: Vec<&str> = files.iter().map(|(_, p)| p.to_str().unwrap()).collect();
    assert_eq!(names, vec!["c_new.jsonl", "b_mid.jsonl", "a_old.jsonl"]);
}

#[test]
fn test_jsonl_files_latest_first_filters_non_jsonl() {
    let tmp = tempfile::tempdir().expect("tempdir");
    std::fs::write(tmp.path().join("a.jsonl"), "{}").unwrap();
    std::fs::write(tmp.path().join("b.txt"), "x").unwrap();
    std::fs::write(tmp.path().join("history_index.db"), "x").unwrap();
    std::fs::create_dir(tmp.path().join("subdir.jsonl")).unwrap();
    let rd = std::fs::read_dir(tmp.path()).unwrap();
    let mut got = jsonl_files_latest_first(rd);
    got.sort();
    let names: Vec<String> = got
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(names, vec!["a.jsonl"], "目录与 .txt/.db 不进清单");
}

// ===========================================================================
// 复查（2026-11-26）恢复阶梯分类面：BUSY/LOCKED 竞争瞬态 ≠ 库损坏——
// 前者分流到「让位退避、不碰文件」（POSIX 上删除活库会孤儿化对端句柄），
// 后者才进删除重建。头嗅探 = 侧车清理臂 vs 全量重建臂的决策闸。
// ===========================================================================

/// open 错误分类纯函数：BUSY/LOCKED 互认，其余错误形态（NotADB 库损坏 /
/// 非 SqliteFailure 变体）都不是竞争。
#[test]
fn test_open_err_busy_classification() {
    use rusqlite::ffi;
    // SQLITE_BUSY=5 / SQLITE_LOCKED=6 / SQLITE_NOTADB=26（基础码，扩展码同值）。
    let busy = rusqlite::Error::SqliteFailure(
        ffi::Error {
            code: ffi::ErrorCode::DatabaseBusy,
            extended_code: 5,
        },
        Some("database is locked".into()),
    );
    assert!(open_err_is_busy(&busy));
    let locked = rusqlite::Error::SqliteFailure(
        ffi::Error {
            code: ffi::ErrorCode::DatabaseLocked,
            extended_code: 6,
        },
        Some("table is locked".into()),
    );
    assert!(open_err_is_busy(&locked));
    let notadb = rusqlite::Error::SqliteFailure(
        ffi::Error {
            code: ffi::ErrorCode::NotADatabase,
            extended_code: 26,
        },
        Some("file is not a database".into()),
    );
    assert!(!open_err_is_busy(&notadb), "库损坏不是竞争，必须进恢复阶梯");
    assert!(!open_err_is_busy(&rusqlite::Error::InvalidQuery));
}

/// 头嗅探决策闸：合法 SQLite 头 / 垃圾字节 / 空文件 / 缺文件 / 差一字节。
#[test]
fn test_looks_like_sqlite_db() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let p = tmp.path().join("x.db");
    assert!(!looks_like_sqlite_db(&p), "缺文件 = 非法头");
    std::fs::write(&p, b"NOT_A_SQLITE_HEADER_AT_ALL____").unwrap();
    assert!(!looks_like_sqlite_db(&p), "垃圾字节 = 非法头");
    std::fs::write(&p, b"").unwrap();
    assert!(!looks_like_sqlite_db(&p), "空文件 = 非法头");
    std::fs::write(&p, b"SQLite format 3\x00rest-of-header").unwrap();
    assert!(looks_like_sqlite_db(&p), "合法头");
    std::fs::write(&p, b"SQLite format 3\x01").unwrap();
    assert!(!looks_like_sqlite_db(&p), "差一字节不算合法头");
}
