//! Compaction archiving (B3) tests: archive/inverted index/spill dedup/read-back
//! conventions + force adoption-point end-to-end (tool-result originals archived, summary
//! carries pointer section, model-echo sections stripped so exactly one copy remains).

use super::*;
use crate::r#loop::{LlmMessage, LlmProvider, LlmResponse};
use crate::types::{ChatOptions, ToolCallInfo, ToolDefinition};

fn temp_root(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("nb-carchive-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn tool_turn(
    call_id: &str,
    tool_name: Option<&str>,
    content: &str,
) -> crate::types::ConversationTurn {
    crate::types::ConversationTurn {
        role: "tool".to_string(),
        content: content.to_string(),
        tool_calls: Vec::new(),
        tool_call_id: Some(call_id.to_string()),
        timestamp: chrono::Local::now().to_rfc3339(),
        reasoning_content: None,
        tool_name: tool_name.map(String::from),
        tool_result_projection: None,
        image_refs: Vec::new(),
    }
}

fn plain_turn(role: &str, content: &str) -> crate::types::ConversationTurn {
    crate::types::ConversationTurn {
        role: role.to_string(),
        content: content.to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: chrono::Local::now().to_rfc3339(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }
}

fn txt_files(dir: &Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "txt"))
        .collect()
}

fn refs(seg: &[crate::types::ConversationTurn]) -> Vec<&crate::types::ConversationTurn> {
    seg.iter().collect()
}

/// 工具结果原文整体落盘 + 索引行齐备 + 回查节带目录与计数。
#[test]
fn segment_tool_originals_land_whole_with_index() {
    let root = temp_root("whole");
    let original = "TOTAL 4\nrow1 a=1\nrow2 b=2\nsecond line stays";
    let segment = vec![
        plain_turn("user", "do it"),
        tool_turn("tc_1", Some("exec"), original),
    ];
    let outcome = super::archive_segment(&root, "sess-A", "20270101_000000000", &refs(&segment), 1);
    assert_eq!(outcome.entries, 1);
    let dir = root.join("sess-A");
    let files = txt_files(&dir);
    assert_eq!(files.len(), 1, "exactly one archive file");
    let written = std::fs::read_to_string(&files[0]).unwrap();
    assert_eq!(written, original, "archive keeps the ORIGINAL whole");
    let index = std::fs::read_to_string(dir.join("index.md")).unwrap();
    assert!(
        index.contains(&files[0].display().to_string()),
        "index line carries the file path: {index}"
    );
    assert!(
        index.contains("exec @turn2"),
        "index carries tool+turn: {index}"
    );
    assert!(
        index.contains("TOTAL 4"),
        "index carries first-line digest: {index}"
    );
    let section = super::render_archive_section(&outcome).expect("section present");
    assert!(
        section.starts_with(crate::prompt::COMPACTION_ARCHIVE_HEADING),
        "section opens with the contract heading: {section}"
    );
    assert!(
        section.contains(&dir.display().to_string()),
        "section carries the archive dir: {section}"
    );
    assert!(
        section.contains("1 条"),
        "section carries entry count: {section}"
    );
}

/// 非工具轮与空工具结果跳过；entries=0 时回查节缺席（不带兑现不了的指针）。
#[test]
fn non_tool_and_empty_turns_skipped_no_section() {
    let root = temp_root("skip");
    let segment = vec![
        plain_turn("user", "hello"),
        plain_turn("assistant", "hi"),
        tool_turn("tc_1", Some("exec"), ""),
    ];
    let outcome = super::archive_segment(&root, "sess-B", "20270101_000000000", &refs(&segment), 0);
    assert_eq!(outcome.entries, 0);
    assert!(super::render_archive_section(&outcome).is_none());
    assert!(
        !root.join("sess-B").exists(),
        "no dir created for empty round"
    );
}

/// spill 去重：带 recorded locator 的轮不重写字节，索引行指向既有 spill 文件。
#[test]
fn spill_projected_turn_dedups_to_locator() {
    let root = temp_root("spill-dedup");
    let spill_path = "C:\\ws\\logs\\spill\\sess\\20260101_1_tc9.txt";
    let mut turn = tool_turn("tc_9", Some("web_fetch"), "ORIGINAL-LONG-BODY");
    turn.tool_result_projection = Some(format!(
        "预览\n[输出过大（99999 字符）{}{spill_path}。可用 read_file 工具分段读取。]\n（工具：web_fetch）",
        crate::spill::SPILL_LOCATOR_MARK
    ));
    let segment = vec![plain_turn("user", "q"), turn];
    let outcome = super::archive_segment(&root, "sess-C", "20270101_000000000", &refs(&segment), 1);
    assert_eq!(outcome.entries, 1, "locator pointer counts as an entry");
    let dir = root.join("sess-C");
    assert_eq!(
        txt_files(&dir).len(),
        0,
        "no bytes rewritten for spilled results"
    );
    let index = std::fs::read_to_string(dir.join("index.md")).unwrap();
    assert!(
        index.contains(spill_path),
        "index points at the existing spill file: {index}"
    );
}

/// 索引跨轮追加：两轮存档同会话，index.md 两段条目共存、文件头只一份。
#[test]
fn index_appends_across_rounds() {
    let root = temp_root("append");
    let seg1 = vec![tool_turn("tc_1", Some("exec"), "ROUND1-OUT")];
    let seg2 = vec![tool_turn("tc_2", Some("grep"), "ROUND2-OUT")];
    let o1 = super::archive_segment(&root, "sess-D", "20270101_000001000", &refs(&seg1), 3);
    let o2 = super::archive_segment(&root, "sess-D", "20270101_000002000", &refs(&seg2), 7);
    assert_eq!(o1.entries, 1);
    assert_eq!(o2.entries, 1);
    let index = std::fs::read_to_string(root.join("sess-D").join("index.md")).unwrap();
    assert_eq!(
        index.matches("ROUND1-OUT").count() + index.matches("ROUND2-OUT").count(),
        2,
        "both rounds indexed: {index}"
    );
    assert_eq!(
        index.matches("# 压缩档案索引").count(),
        1,
        "header written once"
    );
}

/// 存档全败降级：root 落在既有文件路径上（create_dir_all 必败）→
/// entries=0 → 回查节缺席——存档从不阻塞压缩采纳。
#[test]
fn write_failure_degrades_to_no_section() {
    let base = temp_root("fail");
    std::fs::create_dir_all(&base).unwrap();
    let root = base.join("not-a-dir");
    std::fs::write(&root, "blocked").unwrap();
    let segment = vec![tool_turn("tc_1", Some("exec"), "SOMETHING")];
    let outcome = super::archive_segment(&root, "sess-E", "20270101_000000000", &refs(&segment), 0);
    assert_eq!(outcome.entries, 0);
    assert!(super::render_archive_section(&outcome).is_none());
}

// ---------------------------------------------------------------------------
// force 采纳点端到端：存档落地 + 摘要带节 + 模型回显剥到只剩一份。
// ---------------------------------------------------------------------------

/// 恒定回复 provider（摘要回复文本即可——schema 解析失败回退自由文本采纳）。
struct ArchiveSummaryProvider {
    reply: String,
}

#[async_trait::async_trait]
impl LlmProvider for ArchiveSummaryProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<ChatOptions>,
        _tools: Vec<ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: self.reply.clone(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

fn archive_test_config() -> crate::types::AgentConfig {
    crate::types::AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec!["calculator".to_string()],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

/// 覆盖段含完整工具往返的最小 history：system、u1、a(tc)、tool、u2、
/// a2、u3 共 7 轮。raw_c = 7-2 = 5，tool_safe_boundary 不拆对（a2 无
/// 悬空调用）→ covers 推进到 5，工具结果（@turn3）落在被覆盖段 [0..5]。
fn seeded_instance() -> crate::instance::AgentInstance {
    let instance = crate::instance::AgentInstance::new(archive_test_config());
    instance.add_user_message("run the check");
    instance.add_assistant_message(
        "",
        vec![ToolCallInfo {
            id: "tc_1".to_string(),
            name: "exec".to_string(),
            arguments: r#"{"cmd":"make test"}"#.to_string(),
        }],
        None,
    );
    instance.add_tool_result("tc_1", "PASS 12\nFAIL 0\nflaky:none");
    instance.add_user_message("what next?");
    instance.add_assistant_message("looks green", Vec::new(), None);
    instance.add_user_message("ok continue");
    instance
}

#[tokio::test]
async fn force_adoption_archives_segment_and_summary_carries_section() {
    let root = temp_root("force-e2e");
    let agent_loop = crate::r#loop::AgentLoop::new(
        Box::new(ArchiveSummaryProvider {
            reply: "压缩摘要正文".to_string(),
        }),
        archive_test_config(),
    );
    agent_loop.set_compaction_archive_root(root.clone());
    let instance = seeded_instance();
    agent_loop.force_compression(&instance, "sess-e2e").await;

    let cache = instance.get_summary_cache().expect("summary adopted");
    assert_eq!(
        cache.covers_up_to, 5,
        "boundary covers through the tool pair"
    );
    assert!(
        cache
            .text
            .contains(crate::prompt::COMPACTION_ARCHIVE_HEADING),
        "summary carries the archive section: {}",
        cache.text
    );
    let dir = root.join("sess-e2e");
    let files = txt_files(&dir);
    assert_eq!(files.len(), 1, "tool result archived once");
    let written = std::fs::read_to_string(&files[0]).unwrap();
    assert_eq!(
        written, "PASS 12\nFAIL 0\nflaky:none",
        "archived bytes are the ORIGINAL"
    );
    let index = std::fs::read_to_string(dir.join("index.md")).unwrap();
    assert!(
        index.contains(&files[0].display().to_string()),
        "index references the archived file: {index}"
    );
    assert!(
        index.contains("tool @turn3"),
        "index carries tool+turn: {index}"
    );
}

/// 模型回显旧档案节（照抄上一版摘要里的指针）→ finalize 剥离 → 采纳点
/// 追加新节 → 摘要里该节标题恰好一份（BUG-20261223-034 同型防重）。
#[tokio::test]
async fn model_echoed_archive_section_stripped_to_single_fresh_copy() {
    let root = temp_root("echo-strip");
    let echoed = format!(
        "压缩摘要正文\n\n{}\n\nC:\\old\\指针（模型照抄的旧节）",
        crate::prompt::COMPACTION_ARCHIVE_HEADING
    );
    let agent_loop = crate::r#loop::AgentLoop::new(
        Box::new(ArchiveSummaryProvider { reply: echoed }),
        archive_test_config(),
    );
    agent_loop.set_compaction_archive_root(root.clone());
    let instance = seeded_instance();
    agent_loop.force_compression(&instance, "sess-echo").await;

    let cache = instance.get_summary_cache().expect("summary adopted");
    assert_eq!(
        cache
            .text
            .matches(crate::prompt::COMPACTION_ARCHIVE_HEADING)
            .count(),
        1,
        "echo stripped, exactly one fresh section: {}",
        cache.text
    );
    assert!(
        cache.text.contains("sess-echo"),
        "the surviving section points at THIS round's archive: {}",
        cache.text
    );
}

/// archive root 未注入（裸装配/测试形态）→ 不存档、不出节，摘要原样
/// 采纳——B3 之前行为逐字节保持。
#[tokio::test]
async fn no_archive_root_keeps_pre_b3_summary_shape() {
    let agent_loop = crate::r#loop::AgentLoop::new(
        Box::new(ArchiveSummaryProvider {
            reply: "纯摘要".to_string(),
        }),
        archive_test_config(),
    );
    let instance = seeded_instance();
    agent_loop.force_compression(&instance, "sess-bare").await;
    let cache = instance.get_summary_cache().expect("summary adopted");
    assert_eq!(
        cache
            .text
            .matches(crate::prompt::COMPACTION_ARCHIVE_HEADING)
            .count(),
        0,
        "no section without a configured root"
    );
}
