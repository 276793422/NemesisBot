use super::*;

fn make_turn(role: &str, content: impl Into<String>) -> ConversationTurn {
    ConversationTurn {
        role: role.to_string(),
        content: content.into(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: "2026-04-29T12:00:00Z".to_string(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }
}

#[test]
fn add_and_get_context() {
    let mut memory = ConversationMemory::with_defaults();
    memory.add(make_turn("system", "You are helpful."));
    memory.add(make_turn("user", "Hello"));
    memory.add(make_turn("assistant", "Hi!"));

    assert_eq!(memory.len(), 3);
    let ctx = memory.get_context();
    assert_eq!(ctx[0].role, "system");
    assert_eq!(ctx[1].role, "user");
    assert_eq!(ctx[2].role, "assistant");
}

#[test]
fn summarize_removes_old_turns() {
    let config = MemoryConfig {
        max_tokens: 100,
        keep_tokens: 50,
    };

    // Build turns manually without going through add() so we control
    // exactly when summarization fires.
    let mut memory = ConversationMemory::new(config);

    // Add a system prompt.
    memory.add(make_turn("system", "You are helpful.")); // 17 chars → 6 tokens

    // Add many turns directly to the internal vector, bypassing auto-truncation.
    // Each "a".repeat(200) + " N" is 202 chars → 80 tokens. Several turns will push us well over 100.
    for i in 0..6 {
        memory
            .turns
            .push(make_turn("user", "a".repeat(200) + &format!(" {}", i)));
        memory
            .turns
            .push(make_turn("assistant", "b".repeat(200) + &format!(" {}", i)));
    }

    // Before summarization: we should have 13 turns (1 system + 12 user/assistant).
    assert_eq!(memory.len(), 13);

    // Trigger summarization.
    let removed = memory.summarize();
    assert!(
        removed > 0,
        "Expected some turns to be removed, but removed={}",
        removed
    );
    // System prompt should still be there.
    assert_eq!(memory.get_context()[0].role, "system");
    // Some turns should have been removed.
    assert!(
        memory.len() < 13,
        "Expected fewer turns after summarization, got {}",
        memory.len()
    );
}

#[test]
fn search_finds_matching_turns() {
    let mut memory = ConversationMemory::with_defaults();
    memory.add(make_turn("user", "Tell me about Rust programming"));
    memory.add(make_turn("assistant", "Rust is a systems language"));
    memory.add(make_turn("user", "What about Python?"));
    memory.add(make_turn("assistant", "Python is a scripting language"));

    let results = memory.search("rust");
    // Case-insensitive search matches "Rust" in both turns.
    assert_eq!(results.len(), 2);
    assert!(results[0].content.contains("Rust"));
    assert!(results[1].content.contains("Rust"));
}

#[test]
fn search_is_case_insensitive() {
    let mut memory = ConversationMemory::with_defaults();
    memory.add(make_turn("user", "Hello WORLD"));

    let results = memory.search("world");
    assert_eq!(results.len(), 1);

    let results = memory.search("HELLO");
    assert_eq!(results.len(), 1);
}

#[test]
fn search_no_match_returns_empty() {
    let mut memory = ConversationMemory::with_defaults();
    memory.add(make_turn("user", "Hello world"));

    let results = memory.search("xyz");
    assert!(results.is_empty());
}

#[test]
fn search_empty_memory_returns_empty() {
    let memory = ConversationMemory::with_defaults();
    let results = memory.search("anything");
    assert!(results.is_empty());
}

#[test]
fn estimated_tokens_calculation() {
    let mut memory = ConversationMemory::with_defaults();
    memory.add(make_turn("system", "Hello"));
    memory.add(make_turn("user", "World"));

    let tokens = memory.estimated_tokens();
    // "Hello" = 5 chars, ceil(5/4) = 2; "World" = 5 chars, ceil(5/4) = 2;
    // total = 4（前旧公式 5*2/5 恰好同值，换算注释以现行公式为准）。
    assert_eq!(tokens, 4);
}

#[test]
fn summarize_on_empty_memory() {
    let mut memory = ConversationMemory::with_defaults();
    let removed = memory.summarize();
    assert_eq!(removed, 0);
}

#[test]
fn summarize_keeps_system_prompt() {
    let config = MemoryConfig {
        max_tokens: 100,
        keep_tokens: 20,
    };
    let mut memory = ConversationMemory::new(config);
    memory.add(make_turn("system", "You are helpful."));
    for i in 0..10 {
        memory.turns.push(make_turn(
            "user",
            format!("Long message {} with padding content to exceed limits", i),
        ));
    }

    let removed = memory.summarize();
    assert!(removed > 0);
    assert_eq!(memory.get_context()[0].role, "system");
}

#[test]
fn check_truncation_auto_triggers() {
    let config = MemoryConfig {
        max_tokens: 10,
        keep_tokens: 5,
    };
    let mut memory = ConversationMemory::new(config);
    memory.add(make_turn("system", "System"));
    // Add turns that exceed max_tokens
    memory.add(make_turn("user", "a".repeat(50))); // 50 chars = 20 tokens
    memory.add(make_turn("user", "b".repeat(50)));

    // After add, check_truncation should have fired and reduced the size
    // The system prompt should survive
    let ctx = memory.get_context();
    assert!(ctx.iter().any(|t| t.role == "system"));
}

#[test]
fn memory_config_default() {
    let config = MemoryConfig::default();
    assert_eq!(config.max_tokens, 32000);
    assert_eq!(config.keep_tokens, 16000);
}

#[test]
fn memory_config_serialization() {
    let config = MemoryConfig {
        max_tokens: 100,
        keep_tokens: 50,
    };
    let json = serde_json::to_string(&config).unwrap();
    let parsed: MemoryConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.max_tokens, 100);
    assert_eq!(parsed.keep_tokens, 50);
}

// --- MemoryStore tests ---

#[test]
fn memory_store_new_creates_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("ws");
    let store = MemoryStore::new(workspace.to_str().unwrap());

    assert!(workspace.join("memory").exists());
    assert_eq!(store.memory_dir(), workspace.join("memory"));
    assert_eq!(store.memory_file(), workspace.join("memory/MEMORY.md"));
}

#[test]
fn memory_store_read_write_long_term() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());

    assert!(store.read_long_term().is_empty());

    store.write_long_term("# My Memory\nSome notes.").unwrap();
    let content = store.read_long_term();
    assert!(content.contains("My Memory"));
    assert!(content.contains("Some notes."));
}

/// BUG-20261125-079 回归锁：非 NotFound 读错误必须诚实降级——不 panic、
/// 返回空串（行为兼容），且与「文件不存在=没记忆」语义可区分（WARN 留痕
/// 在日志层，此处断言降级面）。把 memory/ 目录位置替换成普通文件：
/// 其下所有读路径（MEMORY.md / 今日笔记）的父级都是文件，读错误为非
/// NotFound 形态（Windows=路径无效 / Unix=NotADirectory），跨平台稳定
/// 命中 WARN 分支。
#[test]
fn memory_store_read_graceful_on_non_notfound_error() {
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    // memory 位置 = 普通文件（MemoryStore::new 不建目录时才不会覆盖；
    // 若 new 会 mkdir 则改为先 new 后替换）。
    let store = MemoryStore::new(ws.to_str().unwrap());
    let mem_dir = store.memory_dir().to_path_buf();
    // new() 可能已把 memory/ 建成目录——删掉后重建为文件。
    if mem_dir.is_dir() {
        std::fs::remove_dir(&mem_dir).unwrap();
    } else if mem_dir.is_file() {
        std::fs::remove_file(&mem_dir).unwrap();
    }
    std::fs::write(&mem_dir, b"not a directory").unwrap();

    let long_term = store.read_long_term();
    assert_eq!(
        long_term, "",
        "非 NotFound 读错误必须按空串诚实降级，不 panic"
    );
    let today = store.read_today();
    assert_eq!(today, "", "同族降级面");
}

#[test]
fn memory_store_overwrite_long_term() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());

    store.write_long_term("First").unwrap();
    store.write_long_term("Second").unwrap();
    assert_eq!(store.read_long_term(), "Second");
}

#[test]
fn memory_store_append_today() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());

    // First append creates the file with header.
    store.append_today("First note.").unwrap();
    let content = store.read_today();
    assert!(content.contains("First note."));

    // Second append appends to existing.
    store.append_today("Second note.").unwrap();
    let content = store.read_today();
    assert!(content.contains("First note."));
    assert!(content.contains("Second note."));
}

/// BUG-20261122-046 回归锁（判别腿）：RMW 读腿只允许 NotFound 降级为空
/// （建头语义）；目录占位等非 NotFound 读失败必须诚实上抛——空默认会
/// 误走建头分支 → write_file_atomic 整文件替换 = 当日笔记静默清空。
#[test]
fn append_today_read_leg_discriminates_not_found_from_other_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());

    // 文件不存在 → Ok("")（合法首写建头）。
    let missing = store.memory_dir.join("209912/20991231.md");
    assert_eq!(
        MemoryStore::read_daily_note_leg(&missing).unwrap(),
        "",
        "文件不存在必须落到建头语义（空默认）"
    );

    // 目录占位（读取必失败且非 NotFound）→ Err 诚实上抛，不得空默认。
    let occupied = store.memory_dir.join("209912/20991230.md");
    std::fs::create_dir_all(&occupied).unwrap();
    let err = MemoryStore::read_daily_note_leg(&occupied).unwrap_err();
    assert_ne!(
        err.kind(),
        std::io::ErrorKind::NotFound,
        "目录占位读失败不得误判 NotFound: {err}"
    );
}

/// BUG-20261122-046 回归锁（用户可见契约）：读失败窗口内 append 失败
/// 绝不破坏既有当日笔记。Windows 形态：share_mode(0) 独占句柄模拟
/// AV/索引器瞬时锁（read_to_string 报共享冲突，非 NotFound）。
#[cfg(windows)]
#[test]
fn append_today_read_failure_never_wipes_existing_notes() {
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());
    store.append_today("first note\n").unwrap();

    // 独占句柄（不共享任何访问）→ 并发 read_to_string 报共享冲突。
    let path = store.today_file();
    let guard = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .expect("打开独占句柄");

    // 读腿失败 → append_today 诚实 Err（不得吞错继续走建头覆写）。
    let err = store.append_today("second note\n").unwrap_err();
    assert_ne!(
        err.kind(),
        std::io::ErrorKind::NotFound,
        "共享冲突不得误判 NotFound: {err}"
    );
    drop(guard);

    // 既有笔记完好，失败 append 不得落盘。
    let body = std::fs::read_to_string(&path).unwrap();
    assert!(body.contains("first note"), "既有笔记不得丢失: {body}");
    assert!(
        !body.contains("second note"),
        "失败 append 不得落盘: {body}"
    );
}

#[test]
fn memory_store_read_today_empty_when_no_file() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());
    assert!(store.read_today().is_empty());
}

#[test]
fn memory_store_get_recent_daily_notes() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());

    // Write today's note.
    store.append_today("Today's entry.").unwrap();

    let notes = store.get_recent_daily_notes(3);
    assert!(notes.contains("Today's entry."));
}

#[test]
fn memory_store_get_recent_daily_notes_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());
    let notes = store.get_recent_daily_notes(7);
    assert!(notes.is_empty());
}

#[test]
fn memory_store_get_memory_context_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());
    assert!(store.get_memory_context().is_empty());
}

#[test]
fn memory_store_get_memory_context_with_long_term() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());
    store.write_long_term("Important fact.").unwrap();

    let ctx = store.get_memory_context();
    assert!(ctx.contains("# Memory"));
    assert!(ctx.contains("Long-term Memory"));
    assert!(ctx.contains("Important fact."));
}

#[test]
fn memory_store_get_memory_context_with_notes() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());
    store.append_today("Daily update.").unwrap();

    let ctx = store.get_memory_context();
    assert!(ctx.contains("# Memory"));
    assert!(ctx.contains("Recent Daily Notes"));
    assert!(ctx.contains("Daily update."));
}

#[test]
fn memory_store_get_memory_context_both() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());
    store.write_long_term("Long term.").unwrap();
    store.append_today("Today's note.").unwrap();

    let ctx = store.get_memory_context();
    assert!(ctx.contains("Long-term Memory"));
    assert!(ctx.contains("Long term."));
    assert!(ctx.contains("Recent Daily Notes"));
    assert!(ctx.contains("Today's note."));
    assert!(ctx.contains("---"));
}

#[test]
fn memory_store_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("test_ws");
    let store = MemoryStore::new(workspace.to_str().unwrap());

    assert!(store.memory_dir().ends_with("memory"));
    assert!(store.memory_file().ends_with("memory/MEMORY.md"));
}

/// Token-walk summarization: with a small keep_tokens budget, summarize()
/// drops the oldest non-system turns and keeps the recent tail. Covers the
/// `removed > 0` branch (drain/truncate/extend) of the walk.
#[test]
fn summarize_walk_drops_old_turns_keeps_tail() {
    let cfg = MemoryConfig {
        max_tokens: 32000,
        keep_tokens: 50, // ~200 chars of tail
    };
    let mut memory = ConversationMemory::new(cfg);
    memory.add(make_turn("system", "sys"));
    memory.add(make_turn("user", "x".repeat(200)));
    memory.add(make_turn("assistant", "y".repeat(200)));
    memory.add(make_turn("user", "z".repeat(200)));
    memory.add(make_turn("assistant", "w".repeat(200)));
    memory.add(make_turn("user", "tail"));

    let before = memory.len();
    let removed = memory.summarize();
    assert!(removed > 0, "should remove at least one turn");
    assert_eq!(memory.len(), before - removed);
    // First turn stays (system preserved), last turn stays.
    assert_eq!(memory.get_context()[0].role, "system");
    assert_eq!(memory.get_context().last().unwrap().content, "tail");
}

/// Nothing to remove when the tail alone fills the keep budget → summarize()
/// == 0 and nothing is truncated. (Note: production only calls summarize()
/// via check_truncation when total > max_tokens, so the walk always exceeds
/// keep_tokens mid-conversation there; the direct-call noop arm is "the last
/// turn alone >= keep_tokens", pinned here with a small config.)
#[test]
fn summarize_noop_when_under_budget() {
    let cfg = crate::memory::MemoryConfig {
        max_tokens: 100,
        keep_tokens: 10,
    };
    let mut memory = crate::memory::ConversationMemory::new(cfg);
    memory.add(make_turn("system", "sys"));
    memory.add(make_turn("user", "x".repeat(100)));
    assert_eq!(memory.summarize(), 0);
    assert_eq!(memory.len(), 2);
}

/// MemoryStore long-term + daily note IO roundtrips (missing-file defaults,
/// write/read, append-with-header).
#[test]
fn memory_store_long_term_and_daily_notes() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().join("ws2").to_str().unwrap());

    // Missing files → empty defaults, not errors.
    assert_eq!(store.read_long_term(), "");
    assert_eq!(store.read_today(), "");

    // Long-term write + read.
    store.write_long_term("remember this").unwrap();
    assert_eq!(store.read_long_term(), "remember this");

    // Today's note: first append adds the date header, second appends after.
    store.append_today("first entry").unwrap();
    store.append_today("second entry").unwrap();
    let today = store.read_today();
    assert!(today.contains("# "), "date header present");
    assert!(today.contains("first entry"));
    assert!(today.contains("second entry"));

    // Recent daily notes include today's file.
    let recent = store.get_recent_daily_notes(3);
    assert!(recent.contains("first entry"));
}

/// Keyword search is case-insensitive substring match over turns.
#[test]
fn search_case_insensitive() {
    let mut memory = ConversationMemory::with_defaults();
    memory.add(make_turn("user", "Tell me about Rust"));
    memory.add(make_turn("assistant", "Rust is a systems language"));
    memory.add(make_turn("user", "unrelated"));
    let hits = memory.search("rust");
    assert_eq!(hits.len(), 2);
}

// ---------------------------------------------------------------------------
// wave5 补充：长期记忆写读回环（read/write_long_term，208-222）+ 今日笔记
// 创建与追加两形态（append_today，235-258）+ MemoryConfig::default 值。
// ---------------------------------------------------------------------------

#[test]
fn long_term_write_read_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());
    assert_eq!(store.read_long_term(), "", "初始为空");
    store.write_long_term("长期记忆 v1").unwrap();
    assert_eq!(store.read_long_term(), "长期记忆 v1");
}

#[test]
fn append_today_creates_then_appends() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());
    assert_eq!(store.read_today(), "", "当日笔记初始为空");
    store.append_today("第一条").unwrap();
    let first = store.read_today();
    assert!(first.contains("第一条"), "{first}");
    store.append_today("第二条").unwrap();
    let both = store.read_today();
    assert!(
        both.contains("第一条") && both.contains("第二条"),
        "追加必须保留既有内容: {both}"
    );
}

#[test]
fn memory_config_default_values() {
    let c = MemoryConfig::default();
    assert_eq!(c.max_tokens, 32000);
    assert_eq!(c.keep_tokens, 16000);
}

/// BUG-20261114-022 回归锁：memory.rs 生产代码禁止直写 `fs::write`——
/// MEMORY.md/每日笔记是 RMW 活状态，撕裂写 = 记忆正文截断丢失；统一走
/// `write_file_atomic`（唯一临时名 + sync_all 先于 rename + 失败清理）。
/// 剥除全部空白后匹配，rustfmt 排版变化不影响判定。
#[test]
fn memory_writes_route_through_atomic_helper() {
    let src: String = include_str!("../memory.rs")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(
        !src.contains("fs::write("),
        "memory.rs 生产代码出现直写 fs::write（BUG-20261114-022 回归）：\
         MEMORY.md/每日笔记必须走 write_file_atomic 原子落盘"
    );
    assert!(
        src.contains("nemesis_utils::write_file_atomic("),
        "memory.rs 必须经 write_file_atomic 落盘（关键状态写入唯一权威 helper）"
    );
}

// --- BUG-20261229-007：memory 注入面整读族封顶 + RMW 读腿不封顶 ---

#[test]
fn oversized_memory_md_context_is_capped_with_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());
    let big = format!("# Long-term\n\n{}\n", "x".repeat(1024 * 1024 + 4096));
    fs::write(
        &{
            let mut p = tmp.path().to_path_buf();
            p.push("memory");
            p.push("MEMORY.md");
            p
        },
        &big,
    )
    .unwrap();
    let ctx = store.get_memory_context();
    assert!(
        ctx.len() < big.len(),
        "memory context must be capped, got {}",
        ctx.len()
    );
    assert!(
        ctx.contains("[content truncated: exceeded"),
        "honest truncation marker must be present"
    );
    assert!(ctx.contains("# Long-term"), "head must be preserved");
    // 读侧直读同样有界（不炸不丢头）。
    let lt = store.read_long_term();
    assert!(lt.len() < big.len());
    assert!(lt.contains("[content truncated: exceeded"));
}

#[test]
fn append_today_rmw_leg_is_never_capped() {
    // RMW 读腿刻意不帽（BUG-20261229-007）：超大当日笔记 + append 必须
    // 全量保真——截尾读+拼接回写 = 笔记尾部静默销毁，比无帽读更糟。
    let tmp = tempfile::tempdir().unwrap();
    let store = MemoryStore::new(tmp.path().to_str().unwrap());
    let huge_body = "y".repeat(1024 * 1024 + 8192);
    store.append_today(&huge_body).unwrap();
    // 再 append 一段小内容：RMW 读腿读回全量（无帽），写回后不丢尾部。
    store.append_today("\n\nsecond line").unwrap();
    let note = store.read_today();
    // 注入面有帽 → read_today 截尾，但盘上文件必须全量（直读盘验证）。
    let disk = fs::read_to_string({
        let mut p = tmp.path().to_path_buf();
        p.push("memory");
        let now = chrono::Local::now().format("%Y%m");
        p.push(now.to_string());
        p.push(format!("{}.md", chrono::Local::now().format("%Y%m%d")));
        p
    })
    .unwrap();
    assert!(
        disk.contains(&huge_body),
        "RMW leg must not truncate existing content (disk {} bytes)",
        disk.len()
    );
    assert!(disk.contains("second line"));
    let _ = note;
}
