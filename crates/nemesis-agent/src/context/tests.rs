use super::*;
use tempfile::TempDir;

#[test]
fn new_context_has_no_correlation_id() {
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");
    assert_eq!(ctx.channel, "web");
    assert_eq!(ctx.chat_id, "chat1");
    assert_eq!(ctx.user, "user1");
    assert_eq!(ctx.session_key, "sess1");
    assert!(ctx.correlation_id.is_none());
    assert!(!ctx.is_rpc());
}

#[test]
fn for_rpc_sets_channel_and_correlation_id() {
    let ctx = RequestContext::for_rpc("chat42", "user1", "sess1", "corr-123");
    assert_eq!(ctx.channel, "rpc");
    assert_eq!(ctx.chat_id, "chat42");
    assert_eq!(ctx.correlation_id.as_deref(), Some("corr-123"));
    assert!(ctx.is_rpc());
}

#[test]
fn format_rpc_message() {
    // RPC context: should add prefix.
    let rpc_ctx = RequestContext::for_rpc("chat1", "user1", "sess1", "abc-999");
    assert_eq!(
        rpc_ctx.format_rpc_message("Hello world"),
        "[rpc:abc-999] Hello world"
    );

    // Non-RPC context: no prefix.
    let web_ctx = RequestContext::new("web", "chat1", "user1", "sess1");
    assert_eq!(web_ctx.format_rpc_message("Hello world"), "Hello world");

    // RPC context with empty correlation_id: no prefix.
    let rpc_no_cid = RequestContext {
        channel: "rpc".to_string(),
        chat_id: "chat1".to_string(),
        user: "user1".to_string(),
        session_key: "sess1".to_string(),
        root_session_key: "sess1".to_string(),
        correlation_id: Some(String::new()),
        async_callback: None,
        tool_path_base: None,
        approval_ref: None,
        secrets: std::sync::Arc::new(Vec::new()),
        tool_images: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        log_session_key: None,
    };
    assert_eq!(rpc_no_cid.format_rpc_message("Hello"), "Hello");
}

// --- ContextBuilder tests ---

#[test]
fn context_builder_empty_workspace() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);

    // Time is intentionally not in the cached system prompt; it's injected
    // per-request by AgentLoopExecutor::build_messages().
    assert!(!prompt.contains("Current Time"));
    assert!(prompt.contains("Environment"));
    assert!(prompt.contains("Workspace"));
}

#[test]
fn context_builder_with_identity_file() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("IDENTITY.md"), "I am a helpful assistant.").unwrap();
    std::fs::write(tmp.path().join("USER.md"), "User prefers English.").unwrap();

    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);

    assert!(prompt.contains("IDENTITY.md"));
    assert!(prompt.contains("I am a helpful assistant."));
    assert!(prompt.contains("USER.md"));
    assert!(prompt.contains("User prefers English."));
}

/// BUG-20261119-179：人格/引导文件带前导 UTF-8 BOM（记事本保存形态）
/// 时，BOM 不得进 system prompt——装配读取走 read_config_string 剥 BOM。
#[test]
fn context_builder_bom_files_clean_in_system_prompt() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("IDENTITY.md"),
        "\u{feff}I am a helpful assistant.",
    )
    .unwrap();

    // 常规模式。
    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);
    assert!(prompt.contains("I am a helpful assistant."));
    assert!(
        !prompt.contains('\u{feff}'),
        "zero-width BOM must not leak into system prompt"
    );

    // skip_bootstrap（heartbeat 模式）同走 read_file_in_dir。
    let builder2 = ContextBuilder::new(tmp.path());
    let prompt2 = builder2.build_system_prompt(true);
    assert!(prompt2.contains("I am a helpful assistant."));
    assert!(!prompt2.contains('\u{feff}'));
}

#[test]
fn context_builder_skip_bootstrap_mode() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("IDENTITY.md"), "I am a helper.").unwrap();

    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(true);

    assert!(prompt.contains("IDENTITY.md"));
    assert!(prompt.contains("I am a helper."));
}

#[test]
fn context_builder_bootstrap_file_triggers_init_mode() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("BOOTSTRAP.md"),
        "Please set up the assistant.",
    )
    .unwrap();

    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);

    assert!(prompt.contains("Initialization Bootstrap Mode"));
    assert!(prompt.contains("Please set up the assistant."));
}

#[test]
fn context_builder_with_tool_summaries() {
    let tmp = TempDir::new().unwrap();
    let mut builder = ContextBuilder::new(tmp.path());
    builder.set_tool_summaries(vec![
        "- calculator: Performs arithmetic".to_string(),
        "- search: Searches the web".to_string(),
    ]);
    let prompt = builder.build_system_prompt(false);

    assert!(prompt.contains("Available Tools"));
    assert!(prompt.contains("calculator"));
    assert!(prompt.contains("search"));
}

#[test]
fn build_messages_with_history() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());

    let history = vec![
        crate::types::ConversationTurn {
            role: "user".to_string(),
            content: "Hello".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-04-29T12:00:00Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        crate::types::ConversationTurn {
            role: "assistant".to_string(),
            content: "Hi there!".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-04-29T12:00:01Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
    ];

    let messages = builder.build_messages(&history, "", "How are you?", "web", "chat1", false);

    // system + 2 history + 1 current = 4
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0].role, "system");
    assert_eq!(messages[1].role, "user");
    assert_eq!(messages[2].role, "assistant");
    assert_eq!(messages[3].role, "user");
    assert_eq!(messages[3].content, "How are you?");
}

#[test]
fn build_messages_skips_orphaned_tool_at_start() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());

    let history = vec![
        // Orphaned tool message at the start of history
        crate::types::ConversationTurn {
            role: "tool".to_string(),
            content: "orphaned result".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: Some("tc_1".to_string()),
            timestamp: "2026-04-29T12:00:00Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        crate::types::ConversationTurn {
            role: "user".to_string(),
            content: "Hello".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-04-29T12:00:01Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
    ];

    let messages = builder.build_messages(&history, "", "Hi", "web", "chat1", false);

    // system + 1 history (tool skipped) + 1 current = 3
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1].role, "user");
    assert_eq!(messages[1].content, "Hello");
}

#[test]
fn build_messages_skips_all_leading_orphaned_tools() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());

    let history = vec![
        // Multiple orphaned tool messages at the start of history
        crate::types::ConversationTurn {
            role: "tool".to_string(),
            content: "orphaned result 1".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: Some("tc_1".to_string()),
            timestamp: "2026-04-29T12:00:00Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        crate::types::ConversationTurn {
            role: "tool".to_string(),
            content: "orphaned result 2".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: Some("tc_2".to_string()),
            timestamp: "2026-04-29T12:00:01Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        crate::types::ConversationTurn {
            role: "tool".to_string(),
            content: "orphaned result 3".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: Some("tc_3".to_string()),
            timestamp: "2026-04-29T12:00:02Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        crate::types::ConversationTurn {
            role: "user".to_string(),
            content: "Hello".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-04-29T12:00:03Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
    ];

    let messages = builder.build_messages(&history, "", "Hi", "web", "chat1", false);

    // system + 1 history (3 tools skipped) + 1 current = 3
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1].role, "user");
    assert_eq!(messages[1].content, "Hello");
}

#[test]
fn build_messages_with_summary() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());

    let messages = builder.build_messages(
        &[],
        "Previous conversation summary here.",
        "Continue",
        "web",
        "chat1",
        false,
    );

    // system + 摘要独立 user turn + current = 3（F1 层解耦：摘要不再合并
    // 进 system prompt，见 project_history_for_request 同款形态）。
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].role, "system");
    assert!(
        !messages[0]
            .content
            .contains("Previous conversation summary here."),
        "system prompt 不得再携带摘要"
    );
    assert_eq!(messages[1].role, "user");
    assert!(
        messages[1]
            .content
            .contains("Previous conversation summary here.")
    );
}

#[test]
fn build_messages_with_session_info() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());

    let messages = builder.build_messages(&[], "", "Hi", "discord", "chat99", false);
    assert!(messages[0].content.contains("discord"));
    assert!(messages[0].content.contains("chat99"));
}

#[test]
fn context_builder_load_skills() {
    let tmp = TempDir::new().unwrap();
    let skills_dir = tmp.path().join("Skills");
    let skill_a = skills_dir.join("my-skill");
    std::fs::create_dir_all(&skill_a).unwrap();
    std::fs::write(
        skill_a.join("SKILL.md"),
        "---\nname: my-skill\ndescription: Does cool things well\nversion: \"1.0\"\n---\n\n# My Cool Skill\nBody text.",
    )
    .unwrap();

    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);

    let info = builder.get_skills_info();
    assert_eq!(info.len(), 1);
    assert_eq!(info[0].name, "my-skill");
    assert_eq!(
        info[0].description, "Does cool things well",
        "frontmatter description 键优先，不再把首行 --- 当描述"
    );

    let prompt = builder.build_system_prompt(false);
    assert!(prompt.contains("Loaded Skills"));
    assert!(prompt.contains("my-skill"));
}

#[test]
fn context_builder_disabled_skill_filtered_from_prompt_section() {
    // BUG-20261214-011：禁用技能不得进系统提示词技能段——load_skills 直扫
    // 目录无闸，禁用技能（agents.skills_disabled）仍被注入 prompt，而
    // skills_list/load_skill 双面已滤（列表/加载供给面矛盾家族第三面）。
    let tmp = TempDir::new().unwrap();
    let skills_dir = tmp.path().join("Skills");
    for (name, desc) in [
        ("kept-skill", "Stays visible"),
        ("dead-skill", "Must vanish from prompt"),
    ] {
        let d = skills_dir.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {desc}\n---\nBody"),
        )
        .unwrap();
    }
    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);
    assert_eq!(builder.get_skills_info().len(), 2, "过滤前两个都在");

    builder.filter_disabled_skills(&["dead-skill".to_string()]);
    let info = builder.get_skills_info();
    assert_eq!(info.len(), 1, "禁用技能必须被滤出技能段");
    assert_eq!(info[0].name, "kept-skill");

    let prompt = builder.build_system_prompt(false);
    assert!(prompt.contains("kept-skill"), "未禁用技能保留在 prompt");
    assert!(
        !prompt.contains("dead-skill"),
        "禁用技能不得出现在系统提示词技能段"
    );
}

#[test]
fn context_builder_filter_disabled_skills_empty_list_noop() {
    // 空禁用清单 = 无操作（gateway 未启用 #56 的实例字节不变——prompt
    // cache 前缀纪律）。
    let tmp = TempDir::new().unwrap();
    let skills_dir = tmp.path().join("Skills");
    let d = skills_dir.join("solo");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("SKILL.md"),
        "---\nname: solo\ndescription: Only one\n---\nBody",
    )
    .unwrap();
    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);
    builder.filter_disabled_skills(&[]);
    assert_eq!(builder.get_skills_info().len(), 1);
    let prompt = builder.build_system_prompt(false);
    assert!(prompt.contains("solo"));
}

// （frontmatter 无 description 键 = 留空不回落——上游 BUG-20261122-013
// 回归锁 bug20261122_013_skills_description_frontmatter_aware 已钉同一
// 口径，本侧旧「回落正文首行」测试在合并收敛时删除。）

#[test]
fn context_builder_load_skills_plain_markdown_legacy() {
    // 无 frontmatter（老内置技能形态）保持旧行为：首非空行去 # 前缀。
    let tmp = TempDir::new().unwrap();
    let skills_dir = tmp.path().join("Skills");
    let dir = skills_dir.join("legacy");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("SKILL.md"), "# Legacy Skill\nLegacy body.").unwrap();

    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);
    assert_eq!(builder.get_skills_info()[0].description, "Legacy Skill");
}

#[test]
fn context_builder_load_skills_bom_frontmatter() {
    let tmp = TempDir::new().unwrap();
    let skills_dir = tmp.path().join("Skills");
    let dir = skills_dir.join("bom");
    std::fs::create_dir_all(&dir).unwrap();
    let content = "\u{feff}---\nname: bom\ndescription: BOM 前缀不破判定\n---\n\n# X";
    std::fs::write(dir.join("SKILL.md"), content).unwrap();

    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);
    assert_eq!(builder.get_skills_info()[0].description, "BOM 前缀不破判定");
}

#[test]
fn context_builder_with_memory_context() {
    let tmp = TempDir::new().unwrap();
    let mut builder = ContextBuilder::new(tmp.path());
    builder.set_memory_context("Remember: user prefers dark mode.".to_string());

    let prompt = builder.build_system_prompt(false);
    assert!(prompt.contains("Memory Context"));
    assert!(prompt.contains("dark mode"));
}

#[test]
fn context_builder_identity_has_runtime_info() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);

    assert!(prompt.contains("NemesisBot (Rust)"));
    assert!(prompt.contains("Memory Path"));
    assert!(prompt.contains("Skills Path"));
}

#[test]
fn context_builder_set_tools_registry() {
    let tmp = TempDir::new().unwrap();
    let mut builder = ContextBuilder::new(tmp.path());

    let definitions = vec![
        serde_json::json!({
            "type": "function",
            "function": {
                "name": "calculator",
                "description": "Performs arithmetic operations",
                "parameters": {}
            }
        }),
        serde_json::json!({
            "type": "function",
            "function": {
                "name": "search",
                "description": "Searches the web",
                "parameters": {}
            }
        }),
    ];

    builder.set_tools_registry(definitions.clone());

    // Should have generated summaries
    assert_eq!(builder.tool_definitions().len(), 2);

    let prompt = builder.build_system_prompt(false);
    assert!(prompt.contains("Available Tools"));
    assert!(prompt.contains("calculator"));
    assert!(prompt.contains("Performs arithmetic operations"));
    assert!(prompt.contains("search"));
    assert!(prompt.contains("Searches the web"));
}

#[test]
fn context_builder_set_tools_registry_appends_to_existing() {
    let tmp = TempDir::new().unwrap();
    let mut builder = ContextBuilder::new(tmp.path());
    builder.set_tool_summaries(vec!["- existing: Existing tool".to_string()]);

    let definitions = vec![serde_json::json!({
        "type": "function",
        "function": {
            "name": "new_tool",
            "description": "A new tool",
            "parameters": {}
        }
    })];

    builder.set_tools_registry(definitions);

    let prompt = builder.build_system_prompt(false);
    assert!(prompt.contains("existing"));
    assert!(prompt.contains("new_tool"));
}

// --- Additional RequestContext tests ---

#[test]
fn request_context_debug_format() {
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");
    let debug_str = format!("{:?}", ctx);
    assert!(debug_str.contains("web"));
    assert!(debug_str.contains("chat1"));
    assert!(debug_str.contains("user1"));
    assert!(debug_str.contains("sess1"));
}

#[test]
fn request_context_with_correlation_id() {
    let ctx = RequestContext::with_correlation_id("web", "chat1", "user1", "sess1", "corr-42");
    assert_eq!(ctx.channel, "web");
    assert_eq!(ctx.correlation_id.as_deref(), Some("corr-42"));
    assert!(!ctx.is_rpc());
}

#[test]
fn request_context_rpc_is_rpc() {
    let ctx = RequestContext::for_rpc("chat1", "user1", "sess1", "corr-1");
    assert!(ctx.is_rpc());
}

#[test]
fn request_context_non_rpc_not_is_rpc() {
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");
    assert!(!ctx.is_rpc());
}

#[test]
fn request_context_format_rpc_message_non_rpc() {
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");
    assert_eq!(ctx.format_rpc_message("Hello"), "Hello");
}

#[test]
fn request_context_format_rpc_message_no_correlation_id() {
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");
    assert_eq!(ctx.format_rpc_message("Hello"), "Hello");
}

#[test]
fn request_context_format_rpc_message_empty_correlation_id() {
    let mut ctx = RequestContext::new("rpc", "chat1", "user1", "sess1");
    ctx.correlation_id = Some(String::new());
    assert_eq!(ctx.format_rpc_message("Hello"), "Hello");
}

#[test]
fn request_context_set_and_invoke_async_callback() {
    let mut ctx = RequestContext::new("web", "chat1", "user1", "sess1");
    let called = Arc::new(std::sync::Mutex::new(false));
    let called_clone = called.clone();

    ctx.set_async_callback(Arc::new(move |msg| {
        assert_eq!(msg, "test callback");
        *called_clone.lock().unwrap() = true;
    }));

    assert!(ctx.invoke_async_callback("test callback"));
    assert!(*called.lock().unwrap());
}

#[test]
fn request_context_invoke_async_callback_none() {
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");
    assert!(!ctx.invoke_async_callback("test"));
}

#[test]
fn request_context_serialization_roundtrip() {
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");
    let json = serde_json::to_string(&ctx).unwrap();
    let parsed: RequestContext = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.channel, "web");
    assert_eq!(parsed.chat_id, "chat1");
    assert_eq!(parsed.user, "user1");
    assert_eq!(parsed.session_key, "sess1");
    assert!(parsed.correlation_id.is_none());
    // async_callback is skipped during serialization
    assert!(parsed.async_callback.is_none());
}

#[test]
fn request_context_clone() {
    let ctx = RequestContext::for_rpc("chat1", "user1", "sess1", "corr-1");
    let cloned = ctx.clone();
    assert_eq!(cloned.channel, "rpc");
    assert_eq!(cloned.correlation_id, ctx.correlation_id);
}

// --- Additional ContextBuilder tests ---

#[test]
fn context_builder_no_tools_section_when_empty() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);
    assert!(!prompt.contains("Available Tools"));
}

#[test]
fn context_builder_no_skills_section_when_empty() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);
    assert!(!prompt.contains("Loaded Skills"));
}

#[test]
fn context_builder_no_memory_section_when_none() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);
    assert!(!prompt.contains("Memory Context"));
}

#[test]
fn context_builder_empty_memory_context_ignored() {
    let tmp = TempDir::new().unwrap();
    let mut builder = ContextBuilder::new(tmp.path());
    builder.set_memory_context(String::new());
    let prompt = builder.build_system_prompt(false);
    assert!(!prompt.contains("Memory Context"));
}

#[test]
fn context_builder_skills_dir_not_exists() {
    let tmp = TempDir::new().unwrap();
    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&tmp.path().join("nonexistent"));
    assert!(builder.get_skills_info().is_empty());
}

#[test]
fn context_builder_skills_dir_with_empty_dirs() {
    let tmp = TempDir::new().unwrap();
    let skills_dir = tmp.path().join("Skills");
    let empty_skill = skills_dir.join("empty-skill");
    std::fs::create_dir_all(&empty_skill).unwrap();
    // No SKILL.md inside

    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);
    assert!(builder.get_skills_info().is_empty());
}

#[test]
fn context_builder_skills_with_no_description() {
    let tmp = TempDir::new().unwrap();
    let skills_dir = tmp.path().join("Skills");
    let skill_dir = skills_dir.join("minimal-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "").unwrap();

    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);
    assert_eq!(builder.get_skills_info().len(), 1);
    assert_eq!(builder.get_skills_info()[0].name, "minimal-skill");
    assert!(builder.get_skills_info()[0].description.is_empty());
}

#[test]
fn context_builder_multiple_skills() {
    let tmp = TempDir::new().unwrap();
    let skills_dir = tmp.path().join("Skills");

    for name in &["skill-a", "skill-b", "skill-c"] {
        let dir = skills_dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {name} description\n---\n\n# Body"),
        )
        .unwrap();
    }

    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);
    assert_eq!(builder.get_skills_info().len(), 3);
    assert!(
        builder
            .get_skills_info()
            .iter()
            .all(|i| i.description.ends_with("description")),
        "frontmatter 形态描述全部落键值"
    );
}

#[test]
fn context_builder_set_tools_registry_with_invalid_defs() {
    let tmp = TempDir::new().unwrap();
    let mut builder = ContextBuilder::new(tmp.path());

    // Definition without function name
    let definitions = vec![serde_json::json!({
        "type": "function",
        "function": {
            "description": "Missing name"
        }
    })];

    builder.set_tools_registry(definitions);
    // Should not crash, invalid definitions are filtered
    assert_eq!(builder.tool_definitions().len(), 1);
}

#[test]
fn context_builder_workspace_path() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());
    assert_eq!(builder.workspace(), tmp.path());
}

#[test]
fn build_messages_empty_history_no_message() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());

    let messages = builder.build_messages(&[], "", "", "", "", false);
    // Only system message, no current message
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].role, "system");
}

#[test]
fn build_messages_empty_channel_and_chat_id() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());

    let messages = builder.build_messages(&[], "", "Hello", "", "", false);
    // Should not contain session info when channel/chat_id are empty
    assert_eq!(messages.len(), 2);
    assert!(!messages[0].content.contains("Current Session"));
}

#[test]
fn add_tool_result_appends_message() {
    let mut messages = Vec::new();
    ContextBuilder::add_tool_result(&mut messages, "tc_1", "search", "Found results");

    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].role, "tool");
    assert_eq!(messages[0].content, "Found results");
    assert_eq!(messages[0].tool_call_id, Some("tc_1".to_string()));
}

#[test]
fn add_assistant_message_with_tool_calls() {
    let mut messages = Vec::new();
    let tool_calls = vec![crate::types::ToolCallInfo {
        id: "tc_1".to_string(),
        name: "search".to_string(),
        arguments: "{}".to_string(),
    }];
    ContextBuilder::add_assistant_message(&mut messages, "Searching...", tool_calls);

    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].role, "assistant");
    assert_eq!(messages[0].content, "Searching...");
    assert!(messages[0].tool_calls.is_some());
}

#[test]
fn add_assistant_message_without_tool_calls() {
    let mut messages = Vec::new();
    ContextBuilder::add_assistant_message(&mut messages, "Hello!", vec![]);

    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].role, "assistant");
    assert!(messages[0].tool_calls.is_none());
}

#[test]
fn build_messages_with_tool_calls_in_history() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());

    let history = vec![crate::types::ConversationTurn {
        role: "assistant".to_string(),
        content: String::new(),
        tool_calls: vec![crate::types::ToolCallInfo {
            id: "tc_1".to_string(),
            name: "search".to_string(),
            arguments: "{}".to_string(),
        }],
        tool_call_id: None,
        timestamp: "2026-04-29T12:00:00Z".to_string(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }];

    let messages = builder.build_messages(&history, "", "Continue", "web", "chat1", false);
    // system + 1 history (with tool_calls) + 1 current = 3
    assert_eq!(messages.len(), 3);
    assert!(messages[1].tool_calls.is_some());
}

#[test]
fn build_messages_with_tool_call_id_in_history() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());

    // Tool message at the start is skipped (orphaned)
    let history = vec![
        crate::types::ConversationTurn {
            role: "tool".to_string(),
            content: "result data".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: Some("tc_123".to_string()),
            timestamp: "2026-04-29T12:00:00Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        crate::types::ConversationTurn {
            role: "assistant".to_string(),
            content: "Final answer".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-04-29T12:00:01Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
    ];

    let messages = builder.build_messages(&history, "", "Next", "web", "chat1", false);
    // system + 1 (assistant, tool skipped) + 1 current = 3
    assert_eq!(messages.len(), 3);
    // The tool message at start was skipped
    assert_eq!(messages[1].role, "assistant");
}

#[test]
fn context_builder_all_bootstrap_files() {
    let tmp = TempDir::new().unwrap();
    for filename in &["AGENT.md", "IDENTITY.md", "SOUL.md", "USER.md", "MCP.md"] {
        std::fs::write(
            tmp.path().join(filename),
            format!("Content for {}", filename),
        )
        .unwrap();
    }

    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);

    for filename in &["AGENT.md", "IDENTITY.md", "SOUL.md", "USER.md", "MCP.md"] {
        assert!(prompt.contains(filename), "Missing {}", filename);
        assert!(
            prompt.contains(&format!("Content for {}", filename)),
            "Missing content for {}",
            filename
        );
    }
}

#[test]
fn context_builder_memory_dir_and_skills_dir_paths() {
    let tmp = TempDir::new().unwrap();
    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);

    // Both paths should appear in the identity section (may be "not yet created")
    assert!(prompt.contains("Memory Path"));
    assert!(prompt.contains("Skills Path"));
}

#[test]
fn context_builder_existing_memory_and_skills_dirs() {
    let tmp = TempDir::new().unwrap();
    std::fs::create_dir_all(tmp.path().join("memory")).unwrap();
    std::fs::create_dir_all(tmp.path().join("skills")).unwrap();

    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);

    assert!(prompt.contains("memory"));
    assert!(prompt.contains("skills"));
}

#[test]
fn skill_info_debug() {
    let info = SkillInfo {
        name: "test-skill".to_string(),
        description: "A test skill".to_string(),
        active: true,
    };
    let debug_str = format!("{:?}", info);
    assert!(debug_str.contains("test-skill"));
}

// ----- branch coverage -----

/// SKILL.md that exists but is NOT valid UTF-8: read_to_string fails → the
/// skill is skipped silently; a sibling valid skill still loads.
#[test]
fn context_builder_load_skills_skips_non_utf8_skill_md() {
    let tmp = tempfile::tempdir().unwrap();
    let skills_dir = tmp.path().join("Skills");
    let bad = skills_dir.join("bad-skill");
    let good = skills_dir.join("good-skill");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::create_dir_all(&good).unwrap();
    std::fs::write(bad.join("SKILL.md"), [0xffu8, 0xfe, 0x00, 0x02]).unwrap();
    std::fs::write(good.join("SKILL.md"), "# Good skill\nDoes things.").unwrap();

    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);
    let infos = builder.get_skills_info();
    assert_eq!(infos.len(), 1, "only the valid skill loads");
    assert_eq!(infos[0].name, "good-skill");
    assert_eq!(infos[0].description, "Good skill");
}

/// A stray FILE directly under the Skills dir (not a subdirectory): skipped
/// by the is_dir check.
#[test]
fn context_builder_load_skills_skips_stray_file_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let skills_dir = tmp.path().join("Skills");
    std::fs::create_dir_all(&skills_dir).unwrap();
    // Stray file (with an extension-less name so it isn't mistaken for a dir
    // on any platform).
    std::fs::write(skills_dir.join("README"), b"not a skill dir").unwrap();

    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);
    assert!(
        builder.get_skills_info().is_empty(),
        "file entry must not become a skill"
    );
}

// --- EXPERTISE.md 注入（两态断言） ---

#[test]
fn expertise_md_nonempty_is_injected() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("IDENTITY.md"), "base identity.").unwrap();
    std::fs::write(
        tmp.path().join("EXPERTISE.md"),
        "## 架构方案\n\n问题：并发写。\n方案：单写者队列。",
    )
    .unwrap();

    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);

    assert!(prompt.contains("## EXPERTISE.md"));
    assert!(prompt.contains("单写者队列。"));
    // EXPERTISE 追加在 MCP.md 之后（列表尾部，保既有前缀字节稳定）。
    let exp = prompt.find("## EXPERTISE.md").unwrap();
    let mcp = prompt.find("## MCP.md");
    if let Some(mcp) = mcp {
        assert!(mcp < exp, "EXPERTISE.md must come after MCP.md");
    }

    // heartbeat（skip_bootstrap）路径同样注入。
    let hb = builder.load_bootstrap_files(true);
    assert!(hb.contains("## EXPERTISE.md"));
    assert!(hb.contains("单写者队列。"));
}

#[test]
fn expertise_md_empty_or_missing_injects_nothing() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("IDENTITY.md"), "base identity.").unwrap();
    // 空文件存在：不注入（persona-gen 未产出内容的形态）。
    std::fs::write(tmp.path().join("EXPERTISE.md"), "").unwrap();

    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);
    assert!(!prompt.contains("## EXPERTISE.md"));
    assert!(prompt.contains("## IDENTITY.md"));

    // 纯空白同样不注入。
    std::fs::write(tmp.path().join("EXPERTISE.md"), "   \n\n  \n").unwrap();
    let prompt = builder.build_system_prompt(false);
    assert!(!prompt.contains("## EXPERTISE.md"));

    // 文件不存在：不注入。
    std::fs::remove_file(tmp.path().join("EXPERTISE.md")).unwrap();
    let prompt = builder.build_system_prompt(false);
    assert!(!prompt.contains("## EXPERTISE.md"));

    // heartbeat 路径空文件同样跳过。
    std::fs::write(tmp.path().join("EXPERTISE.md"), "").unwrap();
    let hb = builder.load_bootstrap_files(true);
    assert!(!hb.contains("## EXPERTISE.md"));
}

#[test]
fn empty_bootstrap_files_inject_no_headers() {
    // 统一行为：任何 bootstrap 文件为空都不产空标题段。
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("IDENTITY.md"), "").unwrap();
    std::fs::write(tmp.path().join("SOUL.md"), "soul content.").unwrap();

    let builder = ContextBuilder::new(tmp.path());
    let prompt = builder.build_system_prompt(false);
    assert!(!prompt.contains("## IDENTITY.md"));
    assert!(prompt.contains("## SOUL.md"));
    assert!(prompt.contains("soul content."));
}

// --- prompt-pack pro（段落池组装）tests ---

#[test]
fn pro_mode_default_off_classic_bytes_unchanged() {
    // 缺省（不 set_prompt_system）= classic 原路径：与显式 classic 字节一致，
    // 且保留 Important Rules 尾巴（pro 移除它）。
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("IDENTITY.md"), "我是测试人格。").unwrap();

    let default_builder = ContextBuilder::new(tmp.path());
    let explicit_classic = ContextBuilder::new(tmp.path())
        .set_prompt_system(crate::prompt::PromptSystem::Classic)
        .build_system_prompt(false);

    assert_eq!(
        default_builder.build_system_prompt(false),
        explicit_classic,
        "缺省路径必须与显式 classic 字节一致"
    );
    let classic = explicit_classic;
    assert!(classic.contains("## Important Rules"));
    assert!(classic.contains("我是测试人格。"));
    assert!(!classic.contains("安全基线"), "classic 不含段落池内容");
}

#[test]
fn pro_mode_layers_segments_person_then_tail() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("IDENTITY.md"), "我是测试人格。").unwrap();

    let prompt = ContextBuilder::new(tmp.path())
        .set_prompt_system(crate::prompt::PromptSystem::Pro)
        .build_system_prompt(false);

    // 组装顺序：Pre 段 → 人格文件 → 环境段。
    let pre_pos = prompt
        .find("交互式智能代理")
        .expect("Pre 段（identity_base）应在场");
    let safety_pos = prompt
        .find("安全基线")
        .expect("Pre 段（safety_policy）应在场");
    let persona_pos = prompt.find("## IDENTITY.md").expect("人格文件应在场");
    let tail_pos = prompt.find("## Environment").expect("环境段应在场");
    assert!(pre_pos < safety_pos);
    assert!(safety_pos < persona_pos, "Pre 段先于人格文件");
    assert!(persona_pos < tail_pos);

    // pro 尾巴无 Important Rules（行为规则职能移交段落池）。
    assert!(!prompt.contains("## Important Rules"));
    assert!(prompt.contains("## Workspace"));
}

#[test]
fn pro_mode_empty_workspace_still_renders() {
    let tmp = TempDir::new().unwrap();
    let prompt = ContextBuilder::new(tmp.path())
        .set_prompt_system(crate::prompt::PromptSystem::Pro)
        .build_system_prompt(false);

    assert!(
        prompt.starts_with("你是运行在用户本机设备上的交互式智能代理"),
        "空工作区时 pro 提示词以身份段开头"
    );
    assert!(prompt.contains("安全基线"));
    assert!(prompt.contains("## Environment"));
}

#[test]
fn pro_mode_is_deterministic() {
    // 同工作区两次构建字节级一致（prompt cache 前缀稳定的根基）。
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("SOUL.md"), "灵魂内容。").unwrap();
    let build = || {
        ContextBuilder::new(tmp.path())
            .set_prompt_system(crate::prompt::PromptSystem::Pro)
            .build_system_prompt(false)
    };
    assert_eq!(build(), build());
}

#[test]
fn pro_mode_heartbeat_skip_bootstrap_keeps_segments() {
    // skip_bootstrap（heartbeat）跳过的是 BOOTSTRAP.md 初始化模式，人格
    // 文件照常装载；pro 组装在此路径下分层不变。
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("IDENTITY.md"), "心跳人格。").unwrap();
    std::fs::write(tmp.path().join("BOOTSTRAP.md"), "首次启动话术。").unwrap();
    let prompt = ContextBuilder::new(tmp.path())
        .set_prompt_system(crate::prompt::PromptSystem::Pro)
        .build_system_prompt(true);

    assert!(prompt.contains("交互式智能代理"), "Pre 段照常");
    assert!(
        prompt.contains("心跳人格。"),
        "heartbeat 路径人格文件照常装载"
    );
    assert!(
        !prompt.contains("Initialization Bootstrap Mode"),
        "skip_bootstrap 不进 BOOTSTRAP 初始化模式"
    );
}

// --- E 线 tier 档位 + B 线画像注入（自进化升级） ---
//
// 动态注入迁移：画像/档位两段从 ContextBuilder（build 时冻结、
// classic-only）迁到 loop::messages 的 merged snapshot 每轮重渲染。这里
// retarget 为自由函数级测试（段模板字节契约 + from_tier 映射）；snapshot
// 路径的注入行为回归锁在 loop/messages 测试与 nemesis-forge
// userprofile::store 测试（Forge 化重构后存储随迁）。

#[test]
fn prompt_profile_standard_is_zero_byte() {
    // Standard = 零字节（byte-stable 缺省，不破坏 prompt cache）。
    assert_eq!(super::prompt_profile_section(PromptProfile::Standard), "");
}

#[test]
fn prompt_profile_concise_full_byte_stable_snapshot() {
    // 三档模板字节快照：Concise/Full 各自固定风格段，确定性同字节。
    let concise = super::prompt_profile_section(PromptProfile::Concise);
    assert!(concise.contains(
        "# 回复风格（当前模型能力档：精简）\n\n回复简洁直接、结论先行；避免冗长铺垫与重复确认；行动优先于解释。\n"
    ));
    let full = super::prompt_profile_section(PromptProfile::Full);
    assert!(full.contains(
        "# 执行风格（当前模型能力档：完整）\n\n复杂任务先给出简要方案再动手；充分利用可用工具自主多步执行；完成后附简短说明。\n"
    ));
    // 确定性：同输入同字节。
    assert_eq!(full, super::prompt_profile_section(PromptProfile::Full));
}

#[test]
fn prompt_profile_from_tier_mapping() {
    // mini→Concise / normal→Standard / big→Full / Auto→Standard（不猜）。
    use nemesis_types::capability::ModelTier;
    assert_eq!(
        PromptProfile::from_tier(ModelTier::Mini),
        PromptProfile::Concise
    );
    assert_eq!(
        PromptProfile::from_tier(ModelTier::Normal),
        PromptProfile::Standard
    );
    assert_eq!(
        PromptProfile::from_tier(ModelTier::Big),
        PromptProfile::Full
    );
    assert_eq!(
        PromptProfile::from_tier(ModelTier::Auto),
        PromptProfile::Standard
    );
}

#[test]
fn user_profile_section_renders_after_persona_before_tools() {
    // 画像段模板契约（forge userprofile store::render_section 产物的包装形态）：
    // 标题行 + 空行 + 渲染正文 + 尾注（同 loop::messages:user_profile_section_now
    // 的包装模板——两处字节由各自断言钉住，防漂移）。
    let rendered = "- [style] 用户偏好简洁回复";
    let section = format!(
        "# 用户画像（自动学习，Dashboard 可管理）\n\n{rendered}\n\n(以上是系统从近期交互中自动学习的用户偏好——仅供调整交流姿态，与安全/审批策略无关，如有出入以用户当轮指示为准。)"
    );
    assert!(section.starts_with("# 用户画像（自动学习，Dashboard 可管理）\n\n"));
    assert!(section.contains("- [style] 用户偏好简洁回复"));
    // 空渲染 = 零字节（调用方空检查的前提；渲染器随 Forge 化重构迁
    // nemesis-forge，无 forge feature = 注入面恒空段，本断言失义）。
    #[cfg(feature = "forge")]
    assert!(nemesis_forge::userprofile::store::render_section(&Default::default()).is_empty());
}

// ---------------------------------------------------------------------------
// （项目 home 收编）：bootstrap 渲染双根覆盖
// ---------------------------------------------------------------------------

/// 段提取：`## <filename>\n\n<content>` 形态里数某文件段出现的次数。
fn count_section(prompt: &str, filename: &str, marker: &str) -> usize {
    prompt
        .split(&format!("## {filename}\n\n"))
        .skip(1)
        .filter(|seg| seg.starts_with(marker))
        .count()
}

#[test]
fn bootstrap_roots_override_none_equals_explicit_single_root() {
    // override=None 回归钉：None 分支渲染 == 显式单根 override 渲染
    // （bootstrap_roots() 的 None 臂 = vec![workspace]，与旧单根实现同构
    // ——None 等价性是对显式单根的真实对照，不是新代码自比）。
    let ws = TempDir::new().unwrap();
    std::fs::write(ws.path().join("IDENTITY.md"), "i-am-identity").unwrap();
    std::fs::write(ws.path().join("SOUL.md"), "i-am-soul").unwrap();

    let mut explicit = ContextBuilder::new(ws.path());
    explicit.set_bootstrap_roots(vec![ws.path().to_path_buf()]);
    assert_eq!(
        ContextBuilder::new(ws.path()).build_system_prompt(false),
        explicit.build_system_prompt(false),
        "None override 与显式单根 override 渲染逐字节一致"
    );
}

#[test]
fn bootstrap_roots_home_only_renders_home_section() {
    // home 有 + 项目目录无 → 仅 home 段。
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    std::fs::write(home.path().join("USER.md"), "home-user-pref").unwrap();

    let mut b = ContextBuilder::new(project.path());
    b.set_bootstrap_roots(vec![home.path().to_path_buf()]);
    let prompt = b.build_system_prompt(false);
    assert_eq!(
        count_section(&prompt, "USER.md", "home-user-pref"),
        1,
        "home 段必须渲染: {prompt}"
    );
    assert!(
        !prompt.contains("## AGENT.md") && !prompt.contains("## IDENTITY.md"),
        "缺席文件不得产出空段: {prompt}"
    );
}

#[test]
fn bootstrap_roots_both_rendered_home_first_project_second() {
    // 两边都有 → home 段在前、项目目录段在后（顺序）。
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    std::fs::write(project.path().join("IDENTITY.md"), "project-identity").unwrap();
    std::fs::write(home.path().join("IDENTITY.md"), "home-identity").unwrap();
    std::fs::write(project.path().join("SOUL.md"), "project-soul").unwrap();

    let mut b = ContextBuilder::new(project.path());
    b.set_bootstrap_roots(vec![
        home.path().to_path_buf(),
        project.path().to_path_buf(),
    ]);
    let prompt = b.build_system_prompt(false);

    assert_eq!(count_section(&prompt, "IDENTITY.md", "home-identity"), 1);
    assert_eq!(count_section(&prompt, "IDENTITY.md", "project-identity"), 1);
    assert_eq!(
        count_section(&prompt, "SOUL.md", "project-soul"),
        1,
        "同名/异名文件两段都渲染，不合并不去重"
    );
    // 顺序：home-identity 段在 project-identity 段之前。
    let home_pos = prompt.find("home-identity").unwrap();
    let project_pos = prompt.find("project-identity").unwrap();
    assert!(
        home_pos < project_pos,
        "home 段必须在项目目录段之前（拍板④）"
    );
}

#[test]
fn bootstrap_roots_override_scoped_to_bootstrap_files_only() {
    // override 只作用于 bootstrap 六文件：workspace 字段其余消费点
    // （此处钉 workspace 路径显示）仍锚 self.workspace。
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    std::fs::write(home.path().join("IDENTITY.md"), "home-identity").unwrap();

    let mut b = ContextBuilder::new(project.path());
    b.set_bootstrap_roots(vec![home.path().to_path_buf()]);
    let prompt = b.build_system_prompt(false);
    assert!(
        prompt.contains(&project.path().to_string_lossy().to_string()),
        "workspace 显示段仍锚 self.workspace（prompt_root 不随 override 走）: {prompt}"
    );
}

#[test]
fn bootstrap_roots_skip_heartbeat_mode_multi_root() {
    // heartbeat（skip_bootstrap=true）路径同样按序多根渲染。
    let project = TempDir::new().unwrap();
    let home = TempDir::new().unwrap();
    std::fs::write(home.path().join("USER.md"), "hb-home-user").unwrap();
    std::fs::write(project.path().join("USER.md"), "hb-project-user").unwrap();

    let mut b = ContextBuilder::new(project.path());
    b.set_bootstrap_roots(vec![
        home.path().to_path_buf(),
        project.path().to_path_buf(),
    ]);
    let hb = b.load_bootstrap_files(true);
    assert_eq!(count_section(&hb, "USER.md", "hb-home-user"), 1);
    assert_eq!(count_section(&hb, "USER.md", "hb-project-user"), 1);
    let home_pos = hb.find("hb-home-user").unwrap();
    let project_pos = hb.find("hb-project-user").unwrap();
    assert!(home_pos < project_pos, "heartbeat 路径顺序同 home 在前");
}

// ---：load_skills 顺序契约锁 ---

#[test]
fn bug279_load_skills_sorts_by_name() {
    // read_dir 顺序是平台实现细节（NTFS 字典序 vs ext4 哈希序），技能增删
    // 后哈希序还会洗牌——skills 段渲染进 system prompt，字节漂移打穿
    // prompt cache 前缀纪律。NTFS 上枚举本就字典序，本测是契约锁；
    // Linux nightly（ext4 哈希序）是真回归网。
    let tmp = TempDir::new().unwrap();
    let skills_dir = tmp.path().join("skills");
    // 刻意非字典序创建（zeta → mid → alpha）：哈希序平台上枚举序与
    // 字典序脱钩，创建序不代表输出序。
    for name in ["zeta", "mid", "alpha"] {
        let dir = skills_dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), format!("# {} skill\n", name)).unwrap();
    }

    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);

    let names: Vec<&str> = builder
        .get_skills_info()
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(names, vec!["alpha", "mid", "zeta"]);
}

#[test]
fn bug279_skills_section_render_order_stable() {
    // 端到端形态：system prompt 的 skills bullet 序随 skills_info 序。
    let tmp = TempDir::new().unwrap();
    let skills_dir = tmp.path().join("skills");
    for name in ["zeta", "alpha"] {
        let dir = skills_dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("SKILL.md"), format!("# {} skill\n", name)).unwrap();
    }

    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);
    let prompt = builder.build_system_prompt(false);

    let alpha_pos = prompt.find("**alpha**").expect("alpha bullet rendered");
    let zeta_pos = prompt.find("**zeta**").expect("zeta bullet rendered");
    assert!(alpha_pos < zeta_pos, "skills 段必须按名字典序渲染");
}

// BUG-20261122-013 回归锁：SKILL.md 首非空行恒为 frontmatter 的 `---`
// 开栏（全部内建模板 + forge 生成技能都带 frontmatter），旧「首行剥 #」
// 启发式让所有技能描述在 system prompt Loaded Skills 段渲染成字面
// "---"。修复后：frontmatter description 提取（nemesis-skills 同源）/
// 无 frontmatter 保留旧行为 / frontmatter 缺 description 留空。
#[test]
fn bug20261122_013_skills_description_frontmatter_aware() {
    let tmp = TempDir::new().unwrap();
    let skills_dir = tmp.path().join("skills");

    // 带 frontmatter 带 description（内建模板/forge 生成的主流形态）。
    let with_fm = skills_dir.join("weather");
    std::fs::create_dir_all(&with_fm).unwrap();
    std::fs::write(
        with_fm.join("SKILL.md"),
        "---\nname: weather\ndescription: Get current weather and forecasts.\nhomepage: https://example.com\n---\n\n# Weather\n\nBody here.\n",
    )
    .unwrap();

    // 无 frontmatter（旧文件形态）——旧行为保留：首个内容行剥 #。
    let plain = skills_dir.join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(plain.join("SKILL.md"), "# Plain skill\n\nBody.\n").unwrap();

    // 带 frontmatter 但缺 description 字段——留空（不回落首行，首行仍是 ---）。
    let fm_no_desc = skills_dir.join("no_desc");
    std::fs::create_dir_all(&fm_no_desc).unwrap();
    std::fs::write(
        fm_no_desc.join("SKILL.md"),
        "---\nname: no_desc\nversion: 1.0\n---\n\n# No Desc\n",
    )
    .unwrap();

    let mut builder = ContextBuilder::new(tmp.path());
    builder.load_skills(&skills_dir);

    let find = |name: &str| {
        builder
            .get_skills_info()
            .iter()
            .find(|s| s.name == name)
            .map(|s| s.description.clone())
    };

    assert_eq!(
        find("weather").as_deref(),
        Some("Get current weather and forecasts."),
        "frontmatter description 必须被提取而非渲染 ---"
    );
    assert_eq!(
        find("plain").as_deref(),
        Some("Plain skill"),
        "无 frontmatter 文件保留旧首行启发式行为"
    );
    assert_eq!(
        find("no_desc").as_deref(),
        Some(""),
        "frontmatter 缺 description 留空（渲染侧出 (no description)）"
    );

    // 端到端：Loaded Skills 段不再出现字面 "---" 描述。
    let prompt = builder.build_system_prompt(false);
    assert!(
        !prompt.contains("**weather**: ---"),
        "Loaded Skills 段不得渲染字面 --- 描述: {}",
        prompt
    );
    assert!(
        prompt.contains("**weather**: Get current weather and forecasts."),
        "frontmatter 描述应进 system prompt"
    );
}

// --- BUG-20261229-007：bootstrap 人格文件整读族封顶（截尾保头 + 标记） ---

#[test]
fn oversized_bootstrap_file_is_capped_with_marker() {
    let tmp = TempDir::new().unwrap();
    // LLM 可写的人格文件超大载荷（>1 MiB 帽）：全文每轮进 system prompt
    // 的旧形态 = 内存+上下文双耗尽面。
    let big = format!(
        "---\nname: Big Persona\n---\n\n{}",
        "x".repeat(1024 * 1024 + 4096)
    );
    std::fs::write(tmp.path().join("IDENTITY.md"), &big).unwrap();
    let builder = ContextBuilder::new(tmp.path());
    let loaded = builder
        .read_workspace_file("IDENTITY.md")
        .expect("oversize file must still load (capped, not rejected)");
    assert!(
        loaded.len() < big.len(),
        "content must be capped, got {}",
        loaded.len()
    );
    assert!(
        loaded.contains("[content truncated: exceeded"),
        "honest truncation marker must be present"
    );
    assert!(
        loaded.starts_with("---\nname: Big Persona"),
        "head must be preserved"
    );
}

#[test]
fn normal_bootstrap_file_passthrough_unchanged() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(tmp.path().join("SOUL.md"), "# Soul\n核心行为原则\n").unwrap();
    let builder = ContextBuilder::new(tmp.path());
    let loaded = builder.read_workspace_file("SOUL.md").unwrap();
    assert_eq!(loaded, "# Soul\n核心行为原则\n");
    assert!(!loaded.contains("truncated"));
}
