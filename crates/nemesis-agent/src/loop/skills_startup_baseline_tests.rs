//! 技能目录会话级基线回归（BUG-20261217-010）。
//!
//! 旧形态 `skills_startup_digest` 是 loop 级 `OnceLock<String>`——主 loop
//! 多会话共享（L6++ 对话组沿用主 loop）时，后开会话被先开会话落下的基线
//! 污染：其**首轮**即见「运行期更新」节，且注记谎称「与本会话启动时的
//! 快照不同（中途装卸过技能）」——该会话从未装卸。会话级 map（键 =
//! session_key，缺席落 "" 键，与 `DigestState.seen` 同款）后每会话基线
//! 各自成立。

use super::*;

struct NoopProvider;

#[async_trait::async_trait]
impl LlmProvider for NoopProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            content: "ok".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            finish_reason: None,
            escalated_to: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

fn sample_cfg() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("Static system prompt.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec![],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn sample_instance() -> AgentInstance {
    let inst = AgentInstance::new(sample_cfg());
    inst.add_user_message("看看有哪些技能");
    inst
}

/// 装一个已安装技能（workspace/skills/<name>/SKILL.md）+ loader（目录现查，
/// 写文件即被下次 build 读到）。
fn loop_with_skill(root: &std::path::Path, skill_name: &str) -> AgentLoop {
    let skill_dir = root.join("skills").join(skill_name);
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        format!("---\nname: {skill_name}\ndescription: d\n---\nbody\n"),
    )
    .unwrap();
    let al = AgentLoop::new(Box::new(NoopProvider), sample_cfg());
    al.set_skills_loader(std::sync::Arc::new(
        nemesis_skills::loader::SkillsLoader::new(
            root.to_str().unwrap(),
            root.join("global").to_str().unwrap(),
            root.join("builtin").to_str().unwrap(),
        ),
    ));
    al
}

fn write_skill(root: &std::path::Path, skill_name: &str) {
    let skill_dir = root.join("skills").join(skill_name);
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        format!("---\nname: {skill_name}\ndescription: d\n---\nbody\n"),
    )
    .unwrap();
}

fn find_stable(msgs: &[LlmMessage]) -> &str {
    msgs.iter()
        .skip(1)
        .find(|m| m.role == "system" && m.content.contains("# Environment"))
        .map(|m| m.content.as_str())
        .expect("stable front block must exist")
}

#[test]
fn skills_startup_baseline_is_per_session_not_per_loop() {
    let dir = tempfile::tempdir().unwrap();
    let al = loop_with_skill(dir.path(), "alpha");

    // 会话 A 首轮：基线落 [alpha] → 无「运行期更新」节。
    let (msgs_a1, ann_a1) =
        al.build_messages_with_memory_annotated_for(&sample_instance(), None, Some("sess-a"), None);
    assert!(ann_a1.stable_index.is_some(), "稳定块在场");
    assert!(
        !find_stable(&msgs_a1).contains("运行期更新"),
        "A 首轮=基线，零更新节"
    );

    // 装新技能 beta（目录现查）。
    write_skill(dir.path(), "beta");

    // 会话 B 首轮（修复点）：B 基线落 [alpha, beta] → **零更新节**。旧
    // loop 级基线下 B 首轮即见「运行期更新」节并谎称「中途装卸过」。
    let (msgs_b1, _) =
        al.build_messages_with_memory_annotated_for(&sample_instance(), None, Some("sess-b"), None);
    assert!(
        !find_stable(&msgs_b1).contains("运行期更新"),
        "B 首轮=自身基线，零更新节（跨会话不污染）：{}",
        find_stable(&msgs_b1)
    );

    // 会话 A 次轮：目录相对 A 基线变了 → 更新节在场且含 beta（装卸可见
    // 性不丢）。
    let (msgs_a2, _) =
        al.build_messages_with_memory_annotated_for(&sample_instance(), None, Some("sess-a"), None);
    let stable_a2 = find_stable(&msgs_a2);
    assert!(
        stable_a2.contains("运行期更新") && stable_a2.contains("beta"),
        "A 次轮装卸可见：{stable_a2}"
    );

    // 无 key（"" 键）路径独立基线：首轮零更新节（与 change_reminder 的
    // None→"" 键先例同形，不与具名会话互串）。
    let (msgs_n1, _) =
        al.build_messages_with_memory_annotated_for(&sample_instance(), None, None, None);
    assert!(
        !find_stable(&msgs_n1).contains("运行期更新"),
        "无 key 首轮=自身基线"
    );
}
