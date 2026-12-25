//! 项目附加放行目录（extra_dirs）对 LLM 可见性测试（2026-12-08）：
//!
//! - ① `# Environment` 快照注入：纯函数矩阵 + `build_messages` 端到端（含
//!   system prompt 零变动、非项目/无附加目录逐字节不变、内部 `extra_roots`
//!   绝不泄漏）；
//! - ② 越界拒绝纠偏：纯函数矩阵（含 fs 族与 exec 族双锚点均附清单
//!   （2026-12-24 拍板统一）、非越界错误不动、无 `extra_dirs` 逐字节不变）
//!   以及 `handle_tool_call` 端到端（真实 `ReadFileTool` 与模拟 executor
//!   远程错误直通、exec cwd 拒绝、内部根不泄漏）。

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::*;
use crate::loop_tools::{OUTSIDE_WORKSPACE_DENIAL_MARKER, ReadFileTool, WorkspaceBoundary};

struct DummyProvider;

#[async_trait]
impl LlmProvider for DummyProvider {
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

fn base_config() -> AgentConfig {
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

fn make_loop() -> AgentLoop {
    AgentLoop::new(Box::new(DummyProvider), base_config())
}

/// 模拟返回固定错误串的工具（覆盖远程 executor 子进程直通 / ExecTool 拒绝）。
struct FixedErrorTool {
    error_msg: String,
}

#[async_trait]
impl Tool for FixedErrorTool {
    fn description(&self) -> String {
        "fixed error stub".to_string()
    }
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": { "path": { "type": "string" } }
        })
    }
    async fn execute(&self, _args: &str, _ctx: &RequestContext) -> Result<String, String> {
        Err(self.error_msg.clone())
    }
}

fn find_env_snapshot(msgs: &[LlmMessage]) -> &str {
    msgs.iter()
        .find_map(|m| {
            let text = m.content.as_str();
            if text.contains("# Current Time / Environment snapshot") {
                Some(text)
            } else {
                None
            }
        })
        .expect("build_messages must emit # Current Time / Environment snapshot")
}

/// 前置稳定块（messages[1]，role=system，含 # Environment 节）。
fn stable_front_block(msgs: &[LlmMessage]) -> &str {
    msgs.iter()
        .skip(1)
        .find(|m| m.role == "system" && m.content.contains("# Environment"))
        .map(|m| m.content.as_str())
        .expect("stable front block must exist")
}

// ---------------------------------------------------------------------------
// ① # Environment 快照注入
// ---------------------------------------------------------------------------

#[test]
fn format_extra_dirs_snapshot_empty_and_non_empty() {
    assert_eq!(format_extra_dirs_snapshot(&[]), "");
    assert_eq!(format_extra_dirs_snapshot(&[PathBuf::new()]), "");

    let rendered = format_extra_dirs_snapshot(&[
        PathBuf::from("D:/assets/lib"),
        PathBuf::new(),
        PathBuf::from("E:/shared/docs"),
    ]);
    assert!(rendered.starts_with("\nextra_dirs ("), "got: {rendered}");
    assert!(
        rendered.contains("文件与执行工具均可直接用完整绝对路径访问"),
        "must scope wording to file+exec tools: {rendered}"
    );
    let idx1 = rendered
        .find("\n  - D:/assets/lib")
        .expect("first extra dir missing");
    let idx2 = rendered
        .find("\n  - E:/shared/docs")
        .expect("second extra dir missing");
    assert!(idx1 < idx2, "ordering must match configured order");
}

#[test]
fn build_messages_injects_extra_dirs_in_stable_env_without_touching_system_prompt() {
    let ws = tempfile::tempdir().unwrap();
    let extra_a = tempfile::tempdir().unwrap();
    let extra_b = tempfile::tempdir().unwrap();

    let al = make_loop();
    al.set_workspace_root(ws.path().to_path_buf());
    al.set_workspace_extra_dirs(vec![
        extra_a.path().to_path_buf(),
        PathBuf::new(), // 防御性过滤空路径
        extra_b.path().to_path_buf(),
    ]);
    assert_eq!(al.workspace_extra_dirs().len(), 2);

    let inst = AgentInstance::new(base_config());
    inst.add_user_message("帮我看下附加目录里的文件");
    let msgs = al.build_messages(&inst);

    // System prompt 不得被改动（保护 prompt cache 断点）。
    assert_eq!(msgs[0].role, "system");
    assert!(
        !msgs[0].content.contains("extra_dirs"),
        "system prompt must not include extra_dirs: {}",
        msgs[0].content
    );

    // extra_dirs 前置进稳定块 # Environment 节（2026-12-13 三层拆分）。
    let stable = stable_front_block(&msgs);
    let env_pos = stable
        .find("# Environment")
        .expect("Environment section missing");
    let extra_pos = stable
        .find("\nextra_dirs (")
        .expect("extra_dirs section missing");
    assert!(
        extra_pos > env_pos,
        "extra_dirs must follow Environment header: {stable}"
    );
    assert!(
        stable.contains(&format!("\n  - {}", extra_a.path().display())),
        "missing extra_a: {stable}"
    );
    assert!(
        stable.contains(&format!("\n  - {}", extra_b.path().display())),
        "missing extra_b: {stable}"
    );
    // workspace 路径行已去重（2026-12-13：system#1 ## Workspace 承载）。
    assert!(
        !stable.contains(&format!("\nworkspace: {}", ws.path().display())),
        "workspace line deduped out of the stable block: {stable}"
    );
    // 动态快照（digest）不再携带 extra_dirs。
    let digest = find_env_snapshot(&msgs);
    assert!(!digest.contains("extra_dirs"), "digest: {digest}");
}

#[test]
fn build_messages_omits_extra_dirs_when_empty_and_never_leaks_boundary_internal_roots() {
    let ws = tempfile::tempdir().unwrap();
    let internal_home = tempfile::tempdir().unwrap();

    let al = make_loop();
    al.set_workspace_root(ws.path().to_path_buf());
    // 只在 WorkspaceBoundary 塞内部 Bot 域根，不设 workspace_extra_dirs。
    al.set_workspace_boundary(Arc::new(WorkspaceBoundary {
        root: ws.path().to_path_buf(),
        restrict: true,
        extra_roots: vec![internal_home.path().to_path_buf()],
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: Vec::new(),
    }));

    let inst = AgentInstance::new(base_config());
    inst.add_user_message("hello");
    let msgs = al.build_messages(&inst);
    let snap = find_env_snapshot(&msgs);
    assert!(
        !snap.contains("extra_dirs"),
        "empty user extra_dirs must not emit extra_dirs section: {snap}"
    );
    assert!(
        !snap.contains(&internal_home.path().display().to_string()),
        "internal boundary extra_roots must never leak into snapshot: {snap}"
    );
}

// ---------------------------------------------------------------------------
// ② 越界拒绝纠偏（纯函数矩阵）
// ---------------------------------------------------------------------------

#[test]
fn enrich_outside_workspace_denial_matrix() {
    let ws = Path::new("C:/works/proj");
    let extras = vec![PathBuf::from("D:/assets/lib"), PathBuf::from("E:/shared")];

    // 1. 无 extra_dirs → 原样 Borrowed，逐字节不变。
    let raw = format!("access denied: path 'Z:/x' {OUTSIDE_WORKSPACE_DENIAL_MARKER}");
    let unchanged = enrich_outside_workspace_denial(&raw, Some(ws), &[]);
    assert!(matches!(unchanged, Cow::Borrowed(_)));
    assert_eq!(unchanged.as_ref(), raw);

    // 2. 命中标记 + 有 extra_dirs → 追加主工作区与附加目录。
    let enriched = enrich_outside_workspace_denial(&raw, Some(ws), &extras);
    assert!(matches!(enriched, Cow::Owned(_)));
    assert!(enriched.starts_with(&raw));
    assert!(enriched.contains("Allowed roots for file and exec tools"));
    assert!(enriched.contains("C:/works/proj (workspace)"));
    assert!(enriched.contains("D:/assets/lib (extra_dir)"));
    assert!(enriched.contains("E:/shared (extra_dir)"));

    // 3. ExecTool cwd 拒绝（exec 族锚 "is outside workspace"，无 "the"）
    //    → 同样命中附清单（2026-12-24 拍板统一）。
    let exec_err = "Access denied: path 'D:/assets/lib' is outside workspace（工作区外执行受限）";
    let exec_out = enrich_outside_workspace_denial(exec_err, Some(ws), &extras);
    assert!(matches!(exec_out, Cow::Owned(_)));
    assert!(exec_out.starts_with(exec_err));
    assert!(exec_out.contains("Allowed roots for file and exec tools"));
    assert!(exec_out.contains("D:/assets/lib (extra_dir)"));

    // 4. 其他工具错误 → 不误伤。
    let other_err = "Failed to read file: No such file or directory";
    let other_out = enrich_outside_workspace_denial(other_err, Some(ws), &extras);
    assert!(matches!(other_out, Cow::Borrowed(_)));
    assert_eq!(other_out.as_ref(), other_err);

    // 5. workspace_root=None 但有 extra_dirs → 仍安全列出 extra_dirs。
    let no_root = enrich_outside_workspace_denial(&raw, None, &extras);
    assert!(!no_root.contains("(workspace)"));
    assert!(no_root.contains("D:/assets/lib (extra_dir)"));
}

// ---------------------------------------------------------------------------
// ② 越界拒绝纠偏（handle_tool_call 端到端）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn handle_tool_call_enriches_read_file_denial_and_excludes_internal_roots() {
    let ws = tempfile::tempdir().unwrap();
    let user_extra = tempfile::tempdir().unwrap();
    let internal_home = tempfile::tempdir().unwrap();
    let forbidden = tempfile::tempdir().unwrap();

    let extra_file = user_extra.path().join("spec.txt");
    std::fs::write(&extra_file, "hello from extra").unwrap();
    let forbidden_file = forbidden.path().join("secret.txt");
    std::fs::write(&forbidden_file, "outside").unwrap();

    let boundary = Arc::new(WorkspaceBoundary {
        root: ws.path().to_path_buf(),
        restrict: true,
        extra_roots: vec![
            user_extra.path().to_path_buf(),
            internal_home.path().to_path_buf(),
        ],
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: Vec::new(),
    });

    let mut al = make_loop();
    al.set_workspace_root(ws.path().to_path_buf());
    al.set_workspace_extra_dirs(vec![user_extra.path().to_path_buf()]);
    al.set_workspace_boundary(Arc::clone(&boundary));
    al.register_tool(
        "read_file".to_string(),
        Box::new(ReadFileTool::with_boundary(boundary)),
    );

    let ctx = RequestContext::new("web", "chat-1", "user-1", "web:chat-1");

    // 1. 合法访问 user_extra 内文件 → 直接成功。
    let ok_call = ToolCallInfo {
        id: "c1".to_string(),
        name: "read_file".to_string(),
        arguments: serde_json::json!({ "path": extra_file.to_string_lossy() }).to_string(),
    };
    let ok_out = al.handle_tool_call(&ok_call, &ctx).await;
    assert!(ok_out.contains("hello from extra"), "got: {ok_out}");

    // 2. 越界访问 forbidden 目录 → 错误附带主工作区 + user_extra，不泄漏 internal_home。
    let deny_call = ToolCallInfo {
        id: "c2".to_string(),
        name: "read_file".to_string(),
        arguments: serde_json::json!({ "path": forbidden_file.to_string_lossy() }).to_string(),
    };
    let deny_out = al.handle_tool_call(&deny_call, &ctx).await;
    assert!(
        deny_out.contains(OUTSIDE_WORKSPACE_DENIAL_MARKER),
        "must preserve base denial: {deny_out}"
    );
    assert!(
        deny_out.contains("Allowed roots for file and exec tools"),
        "must append allowed roots guidance: {deny_out}"
    );
    assert!(
        deny_out.contains(&format!("{} (workspace)", ws.path().display())),
        "must list workspace root: {deny_out}"
    );
    assert!(
        deny_out.contains(&format!("{} (extra_dir)", user_extra.path().display())),
        "must list user extra_dir: {deny_out}"
    );
    assert!(
        !deny_out.contains(&internal_home.path().display().to_string()),
        "must NEVER leak internal boundary extra_roots: {deny_out}"
    );
}

#[tokio::test]
async fn handle_tool_call_leaves_denial_unchanged_without_user_extra_dirs_and_for_exec_cwd() {
    let ws = tempfile::tempdir().unwrap();
    let user_extra = tempfile::tempdir().unwrap();
    let internal_home = tempfile::tempdir().unwrap();
    let forbidden = tempfile::tempdir().unwrap();
    let forbidden_file = forbidden.path().join("x.txt");
    std::fs::write(&forbidden_file, "x").unwrap();

    // Case A：只有内部 extra_roots、无用户 workspace_extra_dirs → 越界拒绝逐字节不变。
    let boundary = Arc::new(WorkspaceBoundary {
        root: ws.path().to_path_buf(),
        restrict: true,
        extra_roots: vec![internal_home.path().to_path_buf()],
        editor_gate: None,
        goals_guard: None,
        protect_log_tree: false,
        protect_config_tree: false,
        protect_overlay_config: None,
        read_extra_roots: Vec::new(),
    });
    let mut al_plain = make_loop();
    al_plain.set_workspace_root(ws.path().to_path_buf());
    al_plain.register_tool(
        "read_file".to_string(),
        Box::new(ReadFileTool::with_boundary(boundary)),
    );

    let ctx = RequestContext::new("web", "chat-2", "user-1", "web:chat-2");
    let call_a = ToolCallInfo {
        id: "ca".to_string(),
        name: "read_file".to_string(),
        arguments: serde_json::json!({ "path": forbidden_file.to_string_lossy() }).to_string(),
    };
    let out_a = al_plain.handle_tool_call(&call_a, &ctx).await;
    assert!(
        out_a.contains(OUTSIDE_WORKSPACE_DENIAL_MARKER),
        "got: {out_a}"
    );
    assert!(
        !out_a.contains("Allowed roots"),
        "without user extra_dirs, denial must stay byte-identical: {out_a}"
    );

    // Case B：远程 executor 直通同名越界错误 → 同源纠偏；exec cwd 拒绝 →
    // exec 族锚命中，同样附加清单（2026-12-24 拍板统一）。
    let mut al_proj = make_loop();
    al_proj.set_workspace_root(ws.path().to_path_buf());
    al_proj.set_workspace_extra_dirs(vec![user_extra.path().to_path_buf()]);
    al_proj.register_tool(
        "remote_read_stub".to_string(),
        Box::new(FixedErrorTool {
            error_msg: format!(
                "access denied: path 'Z:/nope.rs' {OUTSIDE_WORKSPACE_DENIAL_MARKER}"
            ),
        }),
    );
    al_proj.register_tool(
        "exec_cwd_stub".to_string(),
        Box::new(FixedErrorTool {
            error_msg: "Access denied: path 'D:/extra' is outside workspace（工作区外执行受限）"
                .to_string(),
        }),
    );

    let remote_call = ToolCallInfo {
        id: "cb1".to_string(),
        name: "remote_read_stub".to_string(),
        arguments: r#"{"path":"Z:/nope.rs"}"#.to_string(),
    };
    let remote_out = al_proj.handle_tool_call(&remote_call, &ctx).await;
    assert!(
        remote_out.contains(&format!("{} (extra_dir)", user_extra.path().display())),
        "remote executor pass-through denial must also be enriched: {remote_out}"
    );

    let exec_call = ToolCallInfo {
        id: "cb2".to_string(),
        name: "exec_cwd_stub".to_string(),
        arguments: r#"{"path":"D:/extra"}"#.to_string(),
    };
    let exec_out = al_proj.handle_tool_call(&exec_call, &ctx).await;
    assert!(
        exec_out.contains("Allowed roots for file and exec tools")
            && exec_out.contains(&format!("{} (extra_dir)", user_extra.path().display())),
        "exec cwd denial must advertise allowed roots: {exec_out}"
    );
}
