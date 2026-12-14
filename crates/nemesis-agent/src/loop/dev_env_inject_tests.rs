//! 本机开发环境工具链注入（`dev_env_section_source`）循环级单测：
//! - 注入到前置稳定 system 块（2026-12-13 三层拆分；不污染静态 system prompt 前缀）
//! - `InstructionTrust::Isolated` 下仍保留（本机用户可信配置，非外部仓库指令）
//! - VM 档（`exec_env_resolver` 非空）自动跳过宿主机工具链段
//! - 热更新（动态闭包下次 `build_messages` 立即生效）
//! - 闭包返回 `None` 时零字节污染

use super::*;
use std::sync::atomic::{AtomicBool, Ordering};

struct DevEnvMockProvider;

#[async_trait]
impl LlmProvider for DevEnvMockProvider {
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

const DEV_ENV_SAMPLE: &str = "# Local Dev Environment (本机开发工具链)\n- Visual Studio / MSVC: C:\\VS\\2022 | 激活: call \"C:\\VS\\2022\\vcvars64.bat\"";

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
    inst.add_user_message("编译这个 C++ 项目");
    inst
}

fn stable_of(msgs: &[LlmMessage]) -> &str {
    msgs.iter()
        .skip(1)
        .find(|m| m.role == "system" && m.content.contains("# Environment"))
        .map(|m| m.content.as_str())
        .expect("stable front block must exist")
}

#[test]
fn dev_env_injects_into_stable_front_block_not_static_system_prompt() {
    let al = AgentLoop::new(Box::new(DevEnvMockProvider), sample_cfg());
    al.set_dev_env_section_source(std::sync::Arc::new(|| Some(DEV_ENV_SAMPLE.to_string())));

    let msgs = al.build_messages(&sample_instance());
    // 静态 system prompt 保持不变（不破坏 prompt cache 前缀）
    assert_eq!(msgs[0].content, "Static system prompt.");
    let stable = stable_of(&msgs);
    assert!(stable.contains("# Local Dev Environment"));
    assert!(stable.contains("vcvars64.bat"));
    // 动态快照（user-role digest）不再携带 dev_env（前置后归稳定块）。
    let digest = msgs
        .iter()
        .find(|m| m.role == "user" && m.content.contains("system-reminder"))
        .expect("digest snapshot must exist");
    assert!(!digest.content.contains("# Local Dev Environment"));
}

#[test]
fn dev_env_survives_isolated_instruction_trust() {
    let al = AgentLoop::new(Box::new(DevEnvMockProvider), sample_cfg());
    al.set_instruction_trust(crate::workspace_instructions::InstructionTrust::Isolated);
    al.set_dev_env_section_source(std::sync::Arc::new(|| Some(DEV_ENV_SAMPLE.to_string())));

    let msgs = al.build_messages(&sample_instance());
    let stable = stable_of(&msgs);
    assert!(
        stable.contains("# Local Dev Environment"),
        "本机工具链是用户可信配置，Isolated 仓库信任档不得将其误滤"
    );
}

#[test]
fn dev_env_skipped_in_vm_guest_mode() {
    let al = AgentLoop::new(Box::new(DevEnvMockProvider), sample_cfg());
    al.set_dev_env_section_source(std::sync::Arc::new(|| Some(DEV_ENV_SAMPLE.to_string())));
    al.set_exec_env_resolver(std::sync::Arc::new(|| {
        "# Execution Environment: Linux VM Guest".to_string()
    }));

    let msgs = al.build_messages(&sample_instance());
    let stable = stable_of(&msgs);
    assert!(
        !stable.contains("# Local Dev Environment"),
        "VM Guest 档必须跳过宿主机工具链段，避免误导模型调用宿主机路径"
    );
}

#[test]
fn dev_env_hot_toggles_between_turns() {
    let enabled = std::sync::Arc::new(AtomicBool::new(true));
    let flag = std::sync::Arc::clone(&enabled);
    let al = AgentLoop::new(Box::new(DevEnvMockProvider), sample_cfg());
    al.set_dev_env_section_source(std::sync::Arc::new(move || {
        flag.load(Ordering::SeqCst)
            .then(|| DEV_ENV_SAMPLE.to_string())
    }));

    let msgs1 = al.build_messages(&sample_instance());
    assert!(stable_of(&msgs1).contains("# Local Dev Environment"));

    enabled.store(false, Ordering::SeqCst);
    let msgs2 = al.build_messages(&sample_instance());
    assert!(!stable_of(&msgs2).contains("# Local Dev Environment"));
}
