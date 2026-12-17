//! （BUG-20261218-001 机制锁）会话资产区根三层裁决链回归：
//! 显式注入 > workspace_root > path 单例兜底。
//!
//! 2026-11-16 污染修复确立「`agents/<id>/home` 资产树不得落用户真实工作
//! 树」，项目 loop 靠装配面显式注入主 workspace 压制 workspace_root；
//! BUG-20261218-001 把同一注入补到 ACP 会话装配（其 workspace_root =
//! 编辑器 cwd = 用户真实工作树，同判词）。装配面接线在 nemesisbot 侧
//! （acp.rs `acp_session_home_root` 单行注入，谓词由该 crate 测试钉），
//! 本文件钉注入压制语义本体——装配折回时这里的「注入必须压过
//! workspace_root」臂保住裁决语义，装配面缺口由接线审查 + 谓词测试合围。

use super::*;
use tempfile::TempDir;

struct RootNoopProvider;

#[async_trait]
impl LlmProvider for RootNoopProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "ok".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

fn root_test_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: None,
        system_prompt_split: None,
        max_turns: 5,
        tools: vec![],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn bare_loop() -> AgentLoop {
    AgentLoop::new(Box::new(RootNoopProvider), root_test_config())
}

/// 核心臂（BUG-20261218-001 / 2026-11-16 裁决语义）：显式注入压过
/// workspace_root——workspace_root 是用户真实工作树（ACP 编辑器 cwd /
/// 项目 loop 项目目录）时，注入 bot home 后资产区根必须 = 注入值，
/// 与用户工作树彻底无关。
#[test]
fn injected_session_home_root_overrides_workspace_root() {
    let user_tree = TempDir::new().unwrap();
    let bot_home = TempDir::new().unwrap();
    let lp = bare_loop();
    // ACP / 项目 loop 形态模拟：二层兜底指向用户真实工作树。
    lp.set_workspace_root(user_tree.path().to_path_buf());
    // 装配面注入（acp.rs / spec.rs 项目臂）。
    lp.set_session_home_root(bot_home.path().join("workspace"));
    let root = lp.session_homes_root();
    assert_eq!(
        root,
        bot_home.path().join("workspace"),
        "注入必须压过 workspace_root（资产区不落用户工作树）"
    );
    assert!(
        !root.starts_with(user_tree.path()),
        "资产区根与用户真实工作树彻底无关: {root:?}"
    );
}

/// 未注入形态（主/集群/run 装配的既有契约）：回落 workspace_root——
/// 该臂是三层链的第二层，也是「未注入 = 回落」文档语义的钉子。
#[test]
fn no_injection_falls_back_to_workspace_root() {
    let ws = TempDir::new().unwrap();
    let lp = bare_loop();
    lp.set_workspace_root(ws.path().to_path_buf());
    assert_eq!(
        lp.session_homes_root(),
        ws.path(),
        "未注入 = 回落 workspace_root（主/集群/run 既有行为）"
    );
}

/// 双缺省（裸装配/测试）兜底臂：path 单例 workspace。
#[test]
fn no_roots_fall_back_to_default_path_manager() {
    let lp = bare_loop();
    assert_eq!(
        lp.session_homes_root(),
        nemesis_path::default_path_manager().workspace(),
        "双缺省 = path 单例兜底（与 uploads 既有兜底链同形）"
    );
}
