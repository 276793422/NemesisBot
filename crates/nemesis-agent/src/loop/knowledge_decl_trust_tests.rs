//! 知识库声明段信任档三分闸测试（知识库项目臂 D1，2026-12-01）。
//!
//! TIANGONG 存在性声明段（`knowledge_section_source` 闭包产物）是项目域
//! 外部内容——messages.rs 消费面与指令链/惰性发现同款三分闸：trusted =
//! verbatim（主对话/selfbuilt 恒 Trusted = 行为零变化）；annotate = 前置
//! 同款不可信横幅；isolated = 整段跳过。热更新语义（projects.trust 运行
//! 中 set 下一轮即生效、无残留）同款钉死。
//!
//! 形状同既有约定：恒定回复的迷你 provider（不真正跑 loop，只构造
//! AgentLoop）；声明闭包返回固定串（信任档闸是本测试对象，渲染内容归
//! knowledge_decl_section 自己的测试管）。

use super::*;

/// 恒定回复的迷你 provider（同 n7_instruction_trust_tests 形状）。
struct KdMockProvider;

#[async_trait]
impl LlmProvider for KdMockProvider {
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

/// 声明段固定产物（同 knowledge_decl_section pointer 形态首行）。
const KD_DECL: &str = "# 天工\n本项目存在天工引导文件 TIANGONG.md。";

fn kd_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec![],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn kd_loop() -> AgentLoop {
    let al = AgentLoop::new(Box::new(KdMockProvider), kd_config());
    al.set_knowledge_section_source(std::sync::Arc::new(|| Some(KD_DECL.to_string())));
    al
}

fn kd_instance() -> AgentInstance {
    let inst = AgentInstance::new(kd_config());
    inst.add_user_message("hi");
    inst
}

fn merged_of(msgs: &[LlmMessage]) -> &str {
    msgs.iter()
        .find(|m| m.content.contains("system-reminder"))
        .map(|m| m.content.as_str())
        .expect("merged context message must exist")
}

/// 前置稳定块（2026-12-13 三层拆分：TIANGONG 声明节迁入 messages[1]）。
fn stable_block_of(msgs: &[LlmMessage]) -> &str {
    msgs.iter()
        .skip(1)
        .find(|m| m.role == "system" && m.content.contains("# Environment"))
        .map(|m| m.content.as_str())
        .expect("stable front block must exist")
}

/// 缺省 = Trusted：声明段 verbatim 注入（前置稳定块），无横幅
/// （主对话/selfbuilt 行为零变化）。
#[test]
fn default_trust_injects_decl_verbatim() {
    let al = kd_loop();
    assert_eq!(
        al.instruction_trust(),
        crate::workspace_instructions::InstructionTrust::Trusted,
        "缺省档 = trusted"
    );
    let msgs = al.build_messages(&kd_instance());
    let stable = stable_block_of(&msgs);
    assert!(stable.contains("# 天工"));
    assert!(!stable.contains("Untrusted Workspace Instructions"));
    // 声明段不再进 digest 帧（已前置）。
    assert!(!merged_of(&msgs).contains("# 天工"));
}

/// annotate：同款横幅前置 + 段照常注入（横幅在段标题之前，稳定块内）。
#[test]
fn annotate_prepends_banner_and_keeps_decl() {
    let al = kd_loop();
    al.set_instruction_trust(crate::workspace_instructions::InstructionTrust::Annotate);
    let msgs = al.build_messages(&kd_instance());
    let stable = stable_block_of(&msgs);
    assert!(stable.contains("# 天工"));
    let banner = stable.find("Untrusted Workspace Instructions").unwrap();
    let decl = stable.find("# 天工").unwrap();
    assert!(banner < decl, "横幅必须前置于声明段");
}

/// isolated：声明段整段跳过（内容不进上下文）。
#[test]
fn isolated_skips_decl_section() {
    let al = kd_loop();
    al.set_instruction_trust(crate::workspace_instructions::InstructionTrust::Isolated);
    let msgs = al.build_messages(&kd_instance());
    let stable = stable_block_of(&msgs);
    assert!(!stable.contains("# 天工"), "isolated 下声明段整段缺席");
    assert!(!stable.contains("天工引导文件"));
    // digest 快照段恒在——isolated 只裁声明面。（2026-12-14 F1：时间节
    // 拆出恒尾消息，digest 恒在节特征改挂 Runtime Mode。）
    assert!(merged_of(&msgs).contains("# Runtime Mode"));
}

/// 热更新：trusted 构建后切 isolated，下一轮即生效、无残留；切回恢复
///（稳定块随 trust 档逐 build 重渲染）。
#[test]
fn hot_apply_takes_effect_next_build() {
    let al = kd_loop();
    let inst = kd_instance();
    assert!(stable_block_of(&al.build_messages(&inst)).contains("# 天工"));

    al.set_instruction_trust(crate::workspace_instructions::InstructionTrust::Isolated);
    assert!(
        !stable_block_of(&al.build_messages(&inst)).contains("# 天工"),
        "切档下一轮即生效"
    );

    al.set_instruction_trust(crate::workspace_instructions::InstructionTrust::Trusted);
    assert!(stable_block_of(&al.build_messages(&inst)).contains("# 天工"));
}
