// (devtool-upgrade)：plan/build 双模式测试。
//
// 覆盖面（对应实施计划验收）：
// ① AgentMode 解析/序列化（parse 大小写宽容 / 未知 None / 默认 Build）；
// ② 供给闸——Build 全量；Plan 只读白名单 ∪ mcp_* ∪ spawn；
// ③ tier × mode 正交——Mini ∩ Plan 双过滤同时生效（交集语义）；
// ④ dispatch 闸——Plan 下写类调用被拦并回灌引导文案；Build 切回后放行；
// ⑤ plans/ 唯一写放行——相对/绝对路径命中；越界与 `..` 逃逸拒绝；
//    无 workspace_root 一律拦截（诚实从严）；
// ⑥ slash 切换——gate_inbound /plan /build 短路回执 + 模式翻转 +
//    ModeChanged 事件发布（含事件访问器）；
// ⑦ Runtime Policy 快照带 mode 行（软提醒与硬闸互补）。
//
// 自带迷你 Mock（兄弟模块私有类型不共享）。

use super::*;

/// 恒定回复的迷你 provider（同 f8 形状）。
struct PlanMockProvider;

#[async_trait]
impl LlmProvider for PlanMockProvider {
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

/// 迷你测试工具（执行成功返回固定文本——放行/拦截凭返回值即可区分）。
struct EchoTool;

#[async_trait]
impl Tool for EchoTool {
    async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
        Ok("echo_ok".to_string())
    }
}

fn f1_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec!["read_file".to_string(), "write_file".to_string()],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn f1_loop() -> AgentLoop {
    AgentLoop::new(Box::new(PlanMockProvider), f1_config())
}

fn def_names(defs: &[crate::types::ToolDefinition]) -> Vec<String> {
    defs.iter().map(|d| d.function.name.clone()).collect()
}

fn inbound_msg(content: &str) -> nemesis_types::channel::InboundMessage {
    nemesis_types::channel::InboundMessage::user_ingress(
        "web".to_string(),
        "f1user".to_string(),
        "f1chat".to_string(),
        content.to_string(),
    )
}

// ---------------------------------------------------------------------------
// ① AgentMode 解析 / 序列化
// ---------------------------------------------------------------------------

#[test]
fn agent_mode_parse_and_as_str() {
    use crate::types::AgentMode;
    // 默认 Build。
    assert_eq!(AgentMode::default(), AgentMode::Build);
    // 线上形态往返。
    assert_eq!(AgentMode::Build.as_str(), "build");
    assert_eq!(AgentMode::Plan.as_str(), "plan");
    // 大小写 + 空白宽容。
    assert_eq!(AgentMode::parse("plan"), Some(AgentMode::Plan));
    assert_eq!(AgentMode::parse("  BUILD "), Some(AgentMode::Build));
    // 未知值 None（调用方回灌错误，不静默落回默认）。
    assert_eq!(AgentMode::parse("auto"), None);
    assert_eq!(AgentMode::parse(""), None);
}

#[test]
fn builtin_slash_commands_include_plan_build() {
    // 防回归：rewrite_custom_command 按 BUILTIN 跳过内置名——若被自定义
    // 命令表遮蔽，gate 的 /plan /build 臂永远轮不到（rewrite 先行改写）。
    assert!(AgentLoop::BUILTIN_SLASH_COMMANDS.contains(&"plan"));
    assert!(AgentLoop::BUILTIN_SLASH_COMMANDS.contains(&"build"));
}

// ---------------------------------------------------------------------------
// ② 供给闸：Plan 只读白名单 ∪ mcp_* ∪ spawn
// ---------------------------------------------------------------------------

#[tokio::test]
async fn plan_mode_supply_whitelist() {
    let mut al = f1_loop();
    // 白名单只读工具 + 写类 + MCP 前缀 + spawn + 非白名单普通工具。
    for name in [
        "read_file",
        "grep",
        "exec",
        "write_file",
        "mcp_srv_tool",
        "spawn",
        "custom_extra",
    ] {
        al.register_tool(name.to_string(), Box::new(EchoTool));
    }

    // Build 默认：全量供给。
    assert_eq!(al.mode(), crate::types::AgentMode::Build);
    let names = def_names(&al.build_tool_defs());
    for expected in [
        "read_file",
        "grep",
        "exec",
        "write_file",
        "mcp_srv_tool",
        "spawn",
        "custom_extra",
    ] {
        assert!(
            names.contains(&expected.to_string()),
            "Build 全量供给须含 {expected}，实际 {names:?}"
        );
    }

    // Plan：白名单 + mcp_* + spawn 幸存，其余消失。
    al.set_mode_with_event(
        crate::types::AgentMode::Plan,
        "agent:main:session:s",
        "web:s",
    );
    let names = def_names(&al.build_tool_defs());
    assert!(
        names.contains(&"read_file".to_string()) && names.contains(&"grep".to_string()),
        "白名单只读工具必须幸存，实际 {names:?}"
    );
    assert!(
        names.contains(&"mcp_srv_tool".to_string()) && names.contains(&"spawn".to_string()),
        "mcp_ 前缀与 spawn 必须豁免，实际 {names:?}"
    );
    assert!(
        !names.contains(&"exec".to_string()) && !names.contains(&"write_file".to_string()),
        "写类工具必须从供给剔除，实际 {names:?}"
    );
    assert!(
        !names.contains(&"custom_extra".to_string()),
        "非白名单工具必须从供给剔除，实际 {names:?}"
    );
}

// ---------------------------------------------------------------------------
// ③ tier × mode 正交：Mini ∩ Plan 交集
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tier_and_mode_filters_stack() {
    let mut al = f1_loop();
    for name in ["read_file", "grep", "exec", "write_file", "lsp", "mcp_x"] {
        al.register_tool(name.to_string(), Box::new(EchoTool));
    }
    al.set_tier(nemesis_types::capability::ModelTier::Mini);
    al.set_mode_with_event(
        crate::types::AgentMode::Plan,
        "agent:main:session:s",
        "web:s",
    );

    let names = def_names(&al.build_tool_defs());
    // read_file/grep：mini 允许 ∩ plan 白名单 → 幸存。
    for expected in ["read_file", "grep"] {
        assert!(
            names.contains(&expected.to_string()),
            "交集工具 {expected} 必须幸存，实际 {names:?}"
        );
    }
    // exec/write_file：mini 允许但 plan 白名单外 → 被模式层剔除。
    assert!(
        !names.contains(&"exec".to_string()) && !names.contains(&"write_file".to_string()),
        "plan 供给层必须剔除写类，实际 {names:?}"
    );
    // lsp：plan 白名单内但 mini 不允许 → 被 tier 层剔除。
    assert!(
        !names.contains(&"lsp".to_string()),
        "mini tier 层必须剔除白名单外的 lsp，实际 {names:?}"
    );
    // mcp_x：plan 豁免但 mini 不允许 → 被 tier 层剔除（豁免不越过 tier）。
    assert!(
        !names.contains(&"mcp_x".to_string()),
        "mcp_ 豁免不得越过 tier 过滤，实际 {names:?}"
    );
}

// ---------------------------------------------------------------------------
// ④ dispatch 闸：Plan 下写类被拦，Build 切回放行
// ---------------------------------------------------------------------------

#[tokio::test]
async fn dispatch_gate_blocks_write_in_plan_and_releases_in_build() {
    let mut al = f1_loop();
    al.register_tool("write_file".to_string(), Box::new(EchoTool));
    let ctx = RequestContext::new("web", "f1chat", "f1user", "agent:main:session:f1");
    let tc = ToolCallInfo {
        id: "call_1".to_string(),
        name: "write_file".to_string(),
        arguments: r#"{"path": "src/main.rs", "content": "x"}"#.to_string(),
    };

    // Build：正常执行。
    let out = al.handle_tool_call(&tc, &ctx).await;
    assert_eq!(out, "echo_ok", "Build 模式写类必须执行，实际: {out}");

    // Plan：拦截 + 引导文案（含切回指引）。
    al.set_mode_with_event(
        crate::types::AgentMode::Plan,
        "agent:main:session:f1",
        "web:f1",
    );
    let out = al.handle_tool_call(&tc, &ctx).await;
    assert!(
        out.contains("Plan mode") && out.contains("/build"),
        "Plan 模式必须拦写类并回灌引导，实际: {out}"
    );

    // 切回 Build：同一调用立即放行（模式是运行时态，无需重启）。
    al.set_mode_with_event(
        crate::types::AgentMode::Build,
        "agent:main:session:f1",
        "web:f1",
    );
    let out = al.handle_tool_call(&tc, &ctx).await;
    assert_eq!(out, "echo_ok", "切回 Build 后写类必须恢复，实际: {out}");
}

// ---------------------------------------------------------------------------
// ⑤ plans/ 唯一写放行
// ---------------------------------------------------------------------------

#[tokio::test]
async fn plans_dir_exception_scoping() {
    let dir = tempfile::tempdir().unwrap();
    let mut al = f1_loop();
    al.register_tool("write_file".to_string(), Box::new(EchoTool));
    al.register_tool("edit_file".to_string(), Box::new(EchoTool));
    al.register_tool("grep".to_string(), Box::new(EchoTool));
    al.set_mode_with_event(
        crate::types::AgentMode::Plan,
        "agent:main:session:f1",
        "web:f1",
    );
    al.set_workspace_root(dir.path().to_path_buf());

    // 会话键每测试唯一 legacy（D21：通用裸键在进程级共享 singleton 里可能
    // 已被同进程其他测试定形——带锚键 plan_products_dir_for 命中树内
    // home/plans，workspace/plans 例外臂不再放行 = 假红；legacy 键不分配
    // 永不带锚 → 走确定性 fallback workspace/plans，正是本测钉的例外臂）。
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let key = format!("agent:exc{nanos}:session:legacy");

    // 相对路径命中 plans/ 前缀 → 放行（唯一例外）。
    let tc_plans = ToolCallInfo {
        id: "c1".to_string(),
        name: "write_file".to_string(),
        arguments: r#"{"path": "plans/todo.md"}"#.to_string(),
    };
    let out = al
        .handle_tool_call(&tc_plans, &RequestContext::new("web", "c", "u", &key))
        .await;
    assert_eq!(out, "echo_ok", "plans/ 内 write_file 必须放行，实际: {out}");

    // 绝对路径命中 → 放行。
    let abs = dir.path().join("plans").join("abs.md");
    let tc_abs = ToolCallInfo {
        id: "c2".to_string(),
        name: "write_file".to_string(),
        arguments: format!(r#"{{"path": {}}}"#, serde_json::to_string(&abs).unwrap()),
    };
    let out = al
        .handle_tool_call(&tc_abs, &RequestContext::new("web", "c", "u", &key))
        .await;
    assert_eq!(out, "echo_ok", "绝对路径 plans/ 内必须放行，实际: {out}");

    // 工作区内但 plans/ 外 → 拒。
    let tc_outside = ToolCallInfo {
        id: "c3".to_string(),
        name: "write_file".to_string(),
        arguments: r#"{"path": "src/main.rs"}"#.to_string(),
    };
    let out = al
        .handle_tool_call(&tc_outside, &RequestContext::new("web", "c", "u", &key))
        .await;
    assert!(out.contains("Plan mode"), "plans/ 外必须拒，实际: {out}");

    // `..` 逃逸（plans/../secret.txt 解析到根下）→ 拒。
    let tc_escape = ToolCallInfo {
        id: "c4".to_string(),
        name: "write_file".to_string(),
        arguments: r#"{"path": "plans/../secret.txt"}"#.to_string(),
    };
    let out = al
        .handle_tool_call(&tc_escape, &RequestContext::new("web", "c", "u", &key))
        .await;
    assert!(out.contains("Plan mode"), "plans/ 逃逸必须拒，实际: {out}");

    // 例外只认 write_file：其余写类即使落在 plans/ 也拒。
    let tc_edit = ToolCallInfo {
        id: "c5".to_string(),
        name: "edit_file".to_string(),
        arguments: r#"{"path": "plans/todo.md"}"#.to_string(),
    };
    let out = al
        .handle_tool_call(&tc_edit, &RequestContext::new("web", "c", "u", "s"))
        .await;
    assert!(
        out.contains("Plan mode"),
        "edit_file 无 plans/ 例外，实际: {out}"
    );

    // 只读工具不受模式闸影响（白名单供给 + dispatch 放行）。
    let tc_grep = ToolCallInfo {
        id: "c6".to_string(),
        name: "grep".to_string(),
        arguments: r#"{"pattern": "x"}"#.to_string(),
    };
    let out = al
        .handle_tool_call(&tc_grep, &RequestContext::new("web", "c", "u", "s"))
        .await;
    assert_eq!(out, "echo_ok", "Plan 模式只读工具必须放行，实际: {out}");
}

#[test]
fn plan_mode_write_allowed_unit_cases() {
    let dir = tempfile::tempdir().unwrap();
    let al = f1_loop();

    // 无 workspace_root（standalone）→ 一律拦截（诚实从严）。
    assert!(!al.plan_mode_write_allowed("write_file", r#"{"path": "plans/a.md"}"#, "sess"));

    al.set_workspace_root(dir.path().to_path_buf());
    // 坏 JSON / 缺 path / 非字符串 → 拒。
    assert!(!al.plan_mode_write_allowed("write_file", "not json", "sess"));
    assert!(!al.plan_mode_write_allowed("write_file", r#"{"content": "x"}"#, "sess"));
    assert!(!al.plan_mode_write_allowed("write_file", r#"{"path": 42}"#, "sess"));
    // 例外只认 write_file。
    assert!(!al.plan_mode_write_allowed("grep", r#"{"path": "plans/a.md"}"#, "sess"));
    // 命中。
    assert!(al.plan_mode_write_allowed("write_file", r#"{"path": "plans/a.md"}"#, "sess"));
}

// ---------------------------------------------------------------------------
// （项目 home 收编）：项目形态 plan 产物根迁移
// ---------------------------------------------------------------------------

#[test]
fn plan_products_root_overrides_plans_dir_for_project_sessions() {
    // 项目会话语义：产物根 = <agent_home>/plans；项目目录内的
    // plans（含相对路径解析落点）一律不放行——高危禁写。
    let project_dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let al = f1_loop();
    al.set_workspace_root(project_dir.path().to_path_buf());
    al.set_plan_products_root(home.path().join("plans"));

    // home/plans 绝对路径 → 放行。
    assert!(al.plan_mode_write_allowed(
        "write_file",
        &format!(
            r#"{{"path": {}}}"#,
            serde_json::to_string(&home.path().join("plans").join("p.md")).unwrap()
        ),
        "sess",
    ));
    // home/plans 深层新文件 → 放行（最长存在祖先）。
    assert!(al.plan_mode_write_allowed(
        "write_file",
        &format!(
            r#"{{"path": {}}}"#,
            serde_json::to_string(&home.path().join("plans").join("a/b/p.md")).unwrap()
        ),
        "sess",
    ));
    // home 根内但 plans 外 → 拒（例外只认产物目录子树）。
    assert!(!al.plan_mode_write_allowed(
        "write_file",
        &format!(
            r#"{{"path": {}}}"#,
            serde_json::to_string(&home.path().join("notes.md")).unwrap()
        ),
        "sess",
    ));
    // 项目目录 plans/ 绝对路径 → 拒（旧放行点被收紧）。
    assert!(!al.plan_mode_write_allowed(
        "write_file",
        &format!(
            r#"{{"path": {}}}"#,
            serde_json::to_string(&project_dir.path().join("plans").join("p.md")).unwrap()
        ),
        "sess",
    ));
    // 相对路径 plans/x.md（解析仍 join workspace_root=项目目录）→ 拒；
    // 模型必须写绝对路径。
    assert!(!al.plan_mode_write_allowed("write_file", r#"{"path": "plans/x.md"}"#, "sess"));
    // `..` 逃逸（home/plans/../evil 落 home 根）→ 拒。
    assert!(!al.plan_mode_write_allowed(
        "write_file",
        &format!(
            r#"{{"path": {}}}"#,
            serde_json::to_string(&home.path().join("plans").join("..").join("evil.md")).unwrap()
        ),
        "sess",
    ));
}

#[test]
fn plan_products_dir_falls_back_to_workspace_plans_without_override() {
    // 主会话回归钉：不注入 plan_products_root → 回落 workspace_root/plans
    // （旧行为逐字节一致）。
    let dir = tempfile::tempdir().unwrap();
    let al = f1_loop();
    al.set_workspace_root(dir.path().to_path_buf());
    assert_eq!(
        al.plan_products_dir().unwrap(),
        dir.path().join("plans"),
        "无 override 回落 workspace/plans"
    );
    assert!(al.plan_mode_write_allowed("write_file", r#"{"path": "plans/a.md"}"#, "sess"));
}

#[tokio::test]
async fn plan_rejection_message_names_actual_products_dir() {
    // 拒绝文案动态携带实际放行目录绝对路径——模型据此自纠（项目形态 =
    // home/plans，主形态 = workspace/plans）。
    let project_dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut al = f1_loop();
    al.register_tool("exec".to_string(), Box::new(EchoTool));
    al.set_workspace_root(project_dir.path().to_path_buf());
    al.set_plan_products_root(home.path().join("plans"));
    al.set_mode_with_event(
        crate::types::AgentMode::Plan,
        "agent:main:session:f1",
        "web:f1",
    );

    let tc = ToolCallInfo {
        id: "c1".to_string(),
        name: "exec".to_string(),
        arguments: r#"{"command": "ls"}"#.to_string(),
    };
    let key = unique_legacy_key("rej");
    let out = al
        .handle_tool_call(&tc, &RequestContext::new("web", "c", "u", &key))
        .await;
    let expected = home.path().join("plans").to_string_lossy().to_string();
    assert!(
        out.contains("Plan mode") && out.contains(&expected),
        "拒绝文案必须带实际放行目录绝对路径，实际: {out}"
    );
}

// legacy 键支撑：override 臂要求 plan_products_dir_for 走 fallback
// （resolve_session_home None）——legacy 不分配档永不带锚，唯一化防同进程
// 其他测试的 singleton 残留干扰。
fn unique_legacy_key(tag: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("agent:{tag}{nanos}:session:legacy")
}

// ---------------------------------------------------------------------------
// ⑥ slash 切换 + ModeChanged 事件
// ---------------------------------------------------------------------------

#[tokio::test]
async fn slash_plan_build_flip_and_publish_event() {
    let al = f1_loop();
    let (tx, mut rx) = tokio::sync::broadcast::channel(16);
    al.set_agent_event_tx(Some(tx));

    // /plan：Immediate 回执 + 模式翻转 + 事件。
    match al.gate_inbound(&inbound_msg("/plan")) {
        GateOutcome::Immediate {
            agent_id, response, ..
        } => {
            assert!(
                !agent_id.is_empty(),
                "agent_id 由 route_message 现取，不该为空: {agent_id:?}"
            );
            assert!(
                response.contains("Plan") && response.contains("/build"),
                "回执须含模式名与切回指引，实际: {response}"
            );
        }
        other => panic!("/plan 必须短路 Immediate，实际 {other:?}"),
    }
    assert_eq!(al.mode(), crate::types::AgentMode::Plan);
    let ev = rx.try_recv().expect("ModeChanged 必须发布");
    match &ev {
        nemesis_types::agent::AgentEvent::ModeChanged {
            session_key,
            chat_id,
            mode,
        } => {
            assert_eq!(chat_id, "f1chat");
            assert_eq!(mode, "plan");
            assert!(!session_key.is_empty(), "session_key 由 route_message 现取");
        }
        other => panic!("必须是 ModeChanged，实际 {other:?}"),
    }
    assert_eq!(ev.kind(), "ModeChanged");
    assert_eq!(ev.chat_id(), "f1chat");

    // /build：切回 + 第二个事件。
    match al.gate_inbound(&inbound_msg("/build")) {
        GateOutcome::Immediate { response, .. } => {
            assert!(
                response.contains("Build"),
                "回执须确认 Build，实际: {response}"
            );
        }
        other => panic!("/build 必须短路 Immediate，实际 {other:?}"),
    }
    assert_eq!(al.mode(), crate::types::AgentMode::Build);
    let ev = rx.try_recv().expect("第二个 ModeChanged");
    assert_eq!(ev.chat_id(), "f1chat");

    // 大小写敏感：/Plan 不匹配切换臂（精确匹配），也不匹配任何内置命令
    // （fallback None）→ 落正常消息准入，模式不翻转、ModeChanged 不发布。
    // （2026-12-10 会话列表实时状态显示：准入走 try_acquire_session 会发
    // SessionBusyChanged——忙/闲翻转事件面，不属于模式切换事件面。）
    assert!(matches!(
        al.gate_inbound(&inbound_msg("/Plan")),
        GateOutcome::Admitted(_)
    ));
    assert_eq!(al.mode(), crate::types::AgentMode::Build);
    match rx
        .try_recv()
        .expect("准入发布 SessionBusyChanged（忙/闲事件面）")
    {
        nemesis_types::agent::AgentEvent::SessionBusyChanged {
            session_key, busy, ..
        } => {
            assert!(busy);
            assert!(!session_key.is_empty());
        }
        other => panic!("除忙/闲翻转外不得有其他事件，实际 {}", other.kind()),
    }
    // 模式未翻转 → 无 ModeChanged。
    assert!(rx.try_recv().is_err(), "/Plan 不得发布 ModeChanged");
}

// ---------------------------------------------------------------------------
// ⑦ Runtime Policy 快照带 mode 行
// ---------------------------------------------------------------------------

#[tokio::test]
async fn runtime_policy_snapshot_carries_mode_line() {
    let al = f1_loop();
    let instance = AgentInstance::new(f1_config());
    instance.set_history(vec![
        crate::types::ConversationTurn {
            role: "system".to_string(),
            content: "sys".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "t".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        crate::types::ConversationTurn {
            role: "user".to_string(),
            content: "hello".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "t".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
    ]);

    // Build 默认：mode: build。
    let (msgs, _) = al.build_messages_with_memory_annotated(&instance, None, None);
    let joined = msgs.iter().map(|m| m.content.as_str()).collect::<String>();
    assert!(
        joined.contains("mode: build"),
        "策略快照须带 mode: build，实际: {joined}"
    );

    // Plan：mode 行换成 plan + 英文硬提醒（模型当轮可读）。
    al.set_mode_with_event(crate::types::AgentMode::Plan, "s", "c");
    let (msgs, _) = al.build_messages_with_memory_annotated(&instance, None, None);
    let joined = msgs.iter().map(|m| m.content.as_str()).collect::<String>();
    assert!(
        joined.contains("mode: plan（PLAN mode: do not modify files"),
        "策略快照须带 plan 软提醒，实际: {joined}"
    );
}

// ---------------------------------------------------------------------------
// （devtool-upgrade）：lsp 的 rename op 是 plan 模式写类
// ---------------------------------------------------------------------------

/// lsp 不在 PLAN_MODE_WRITE_TOOLS（整表拦会误伤只读 op）——rename 靠
/// args 探测特判。畸形 args 从严当写拦：plan 模式误拒成本（模型重试）
/// 远小于误放行（文件被改）。
#[test]
fn c7_is_lsp_write_call_detects_rename_op() {
    // rename → 写类。
    assert!(AgentLoop::is_lsp_write_call(
        "lsp",
        r#"{"op":"rename","path":"/x/a.rs","line":1,"character":2,"new_name":"y"}"#
    ));
    // 其余 lsp op（含 code_action 列表）只读，不拦。
    for op in [
        "definition",
        "references",
        "implementation",
        "hover",
        "code_action",
    ] {
        let args = format!(r#"{{"op":"{op}","path":"/x/a.rs","line":0,"character":0}}"#);
        assert!(
            !AgentLoop::is_lsp_write_call("lsp", &args),
            "{op} 是只读 op，plan 模式必须放行"
        );
    }
    // 非 lsp 工具与本判定无关（写类拦截走 PLAN_MODE_WRITE_TOOLS 表）。
    assert!(!AgentLoop::is_lsp_write_call(
        "write_file",
        r#"{"op":"rename"}"#
    ));
    // args 畸形 / 缺 op → 从严当写拦。
    assert!(AgentLoop::is_lsp_write_call("lsp", "{not json"));
    assert!(AgentLoop::is_lsp_write_call("lsp", r#"{"path":"/x/a.rs"}"#));
}

// ---------------------------------------------------------------------------
// 供给闸与分发闸契约对齐（cron / todowrite）
// ---------------------------------------------------------------------------

/// PLAN_MODE_TOOLS 供给的工具不得被分发闸 100% 拒。此前 cron（静态表归
/// ProcessExec，调度=延迟副作用）与 todowrite（静态表归 FileWrite，但目标
/// 是工具内部钉死的 sessions/todo_*.json）都被供给却在分发闸必拒——模型
/// 在 plan 模式选中即吃拒绝回灌白烧轮次。修后契约：cron 不再供给；todowrite
/// 仍供给且 dispatch 放行（declared_write 臂豁免，对齐 no-security 构建）。
#[test]
fn plan_mode_supply_matches_dispatch_gate() {
    let mut al = f1_loop();
    al.register_tool("cron".to_string(), Box::new(EchoTool));
    al.register_tool("todowrite".to_string(), Box::new(EchoTool));
    al.set_mode_with_event(
        crate::types::AgentMode::Plan,
        "agent:main:session:s",
        "web:s",
    );

    let names = def_names(&al.build_tool_defs());
    assert!(
        !names.iter().any(|n| n == "cron"),
        "cron 是延迟副作用（分发闸必拒），plan 模式不得供给，实际供给: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "todowrite"),
        "todowrite 是计划草稿（内部钉死路径），plan 模式必须供给，实际供给: {names:?}"
    );
}

/// 分发闸行为面：plan 模式下 todowrite 调用不落「Plan mode」拒绝文案、
/// 照常执行；同会话写类（write_file）仍被拦——豁免不外溢。
#[tokio::test]
async fn plan_mode_todowrite_dispatches_while_write_still_blocked() {
    let mut al = f1_loop();
    al.register_tool("todowrite".to_string(), Box::new(EchoTool));
    al.register_tool("write_file".to_string(), Box::new(EchoTool));
    al.set_mode_with_event(
        crate::types::AgentMode::Plan,
        "agent:main:session:f1",
        "web:f1",
    );
    let ctx = RequestContext::new("web", "f1chat", "f1user", "agent:main:session:f1");

    let tc_todo = ToolCallInfo {
        id: "call_tw".to_string(),
        name: "todowrite".to_string(),
        arguments: r#"{"todos": [{"id": "1", "content": "调研", "status": "pending"}]}"#
            .to_string(),
    };
    let out = al.handle_tool_call(&tc_todo, &ctx).await;
    assert_eq!(
        out, "echo_ok",
        "Plan 模式下 todowrite（计划草稿）必须放行，实际: {out}"
    );

    // 正对照：同会话 write_file 依旧被拦（豁免只限 todowrite 自身）。
    let tc_write = ToolCallInfo {
        id: "call_wf".to_string(),
        name: "write_file".to_string(),
        arguments: r#"{"path": "src/main.rs", "content": "x"}"#.to_string(),
    };
    let out = al.handle_tool_call(&tc_write, &ctx).await;
    assert!(
        out.contains("Plan mode") && out.contains("/build"),
        "Plan 模式下 write_file 必须仍被拦，实际: {out}"
    );
}

/// 分发闸行为面（BUG-20261129-001 回归锁）：plan 模式下 spawn 调用不被
/// declared_write 臂（静态表 ProcessSpawn）100% 拒——供给闸保留 spawn
/// （R13 契约：供给的工具不得被分发闸必拒），子代理写拦截由本闸深度无关
/// 承载。正对照：同一 loop、depth=1（子代理视角）的 write_file 仍被拦
/// ——「委托子代理不能成为旁路」语义不因 spawn 豁免外溢。
#[tokio::test]
async fn plan_mode_spawn_dispatches_and_subagent_writes_still_blocked() {
    let mut al = f1_loop();
    al.register_tool("spawn".to_string(), Box::new(EchoTool));
    al.register_tool("write_file".to_string(), Box::new(EchoTool));
    al.set_mode_with_event(
        crate::types::AgentMode::Plan,
        "agent:main:session:f1",
        "web:f1",
    );
    let ctx = RequestContext::new("web", "f1chat", "f1user", "agent:main:session:f1");

    let tc_spawn = ToolCallInfo {
        id: "call_spawn".to_string(),
        name: "spawn".to_string(),
        arguments: r#"{"task": "只读调研：grep 一下登录相关代码"}"#.to_string(),
    };
    let out = al.handle_tool_call(&tc_spawn, &ctx).await;
    assert_eq!(
        out, "echo_ok",
        "Plan 模式下 spawn（只读委派设计）必须放行，实际: {out}"
    );

    // 正对照：depth=1（子代理视角）的写类调用依旧被拦——豁免只限 spawn
    // 本体，子代理的写不走旁路（mode 是 loop 级，dispatch 深度无关）。
    let tc_write = ToolCallInfo {
        id: "call_wf_d1".to_string(),
        name: "write_file".to_string(),
        arguments: r#"{"path": "src/main.rs", "content": "x"}"#.to_string(),
    };
    let out = al.handle_tool_call_at_depth(&tc_write, &ctx, 1).await;
    assert!(
        out.contains("Plan mode") && out.contains("/build"),
        "Plan 模式下子代理（depth=1）write_file 必须仍被拦，实际: {out}"
    );
}

/// 分发闸行为面（BUG-20261204-002 回归锁）：plan 模式下落盘效果面的
/// 网络类工具必须被拦——install_skill（静态档 NetworkDownload，旧写类
/// 集漏网）、generate_image / board_asset（静态档 NetworkRequest 但效果
/// 面落盘 workspace/images/ 与资产下载，旧名单无条目）。三者在 plan
/// 模式均不供给，拦的只是 stale-cache / 幻觉调用路径，供给↔分发契约
/// 不受影响。
#[tokio::test]
async fn plan_mode_blocks_disk_effect_network_class_tools() {
    let mut al = f1_loop();
    al.register_tool("install_skill".to_string(), Box::new(EchoTool));
    al.register_tool("generate_image".to_string(), Box::new(EchoTool));
    al.register_tool("board_asset".to_string(), Box::new(EchoTool));
    al.set_mode_with_event(
        crate::types::AgentMode::Plan,
        "agent:main:session:f1",
        "web:f1",
    );
    let ctx = RequestContext::new("web", "f1chat", "f1user", "agent:main:session:f1");

    let cases = [
        ("call_is", "install_skill", r#"{"slug": "weather"}"#),
        ("call_gi", "generate_image", r#"{"prompt": "a cat"}"#),
        (
            "call_ba",
            "board_asset",
            r#"{"action": "fetch", "id": "1"}"#,
        ),
    ];
    for (id, name, args) in cases {
        let tc = ToolCallInfo {
            id: id.to_string(),
            name: name.to_string(),
            arguments: args.to_string(),
        };
        let out = al.handle_tool_call(&tc, &ctx).await;
        assert!(
            out.contains("Plan mode") && out.contains("/build"),
            "Plan 模式下 {name}（落盘效果面）必须被拦，实际: {out}"
        );
    }
}

/// BUG-20261204-003 回归锁（第三臂 op_override 写类 slug 表的 file_write
/// 命中）：投影为 file_write 的动态工具在 plan 模式必须被拦。真实宿主
/// browser screenshot 的修复面经此臂生效——投影校正（screenshot →
/// file_write）由 nemesis-browser `action_op_slug` 测试与 nemesisbot
/// `host_browser_tool` 投影测试两端钉死；真工具本体住在 nemesisbot
/// crate，此处用最小 stub 钉闸臂语义（dispatch 嗅探 → 拦截回灌）。
#[cfg(feature = "security")]
#[tokio::test]
async fn plan_mode_blocks_tools_projecting_file_write_override() {
    struct ShotTool;

    #[async_trait]
    impl Tool for ShotTool {
        async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
            Ok("shot_saved".to_string())
        }

        fn operation_override(&self, _args: &str) -> Option<OperationOverride> {
            Some(OperationOverride {
                op_type: "file_write".to_string(),
                force_approval: None,
                receipt_ctx: None,
            })
        }
    }

    let mut al = f1_loop();
    al.register_tool("fake_shot".to_string(), Box::new(ShotTool));
    al.set_mode_with_event(
        crate::types::AgentMode::Plan,
        "agent:main:session:f1",
        "web:f1",
    );
    let ctx = RequestContext::new("web", "f1chat", "f1user", "agent:main:session:f1");

    let tc = ToolCallInfo {
        id: "call_fs".to_string(),
        name: "fake_shot".to_string(),
        arguments: r#"{}"#.to_string(),
    };
    let out = al.handle_tool_call(&tc, &ctx).await;
    assert!(
        out.contains("Plan mode") && out.contains("/build"),
        "Plan 模式下投影 file_write 的工具必须被拦，实际: {out}"
    );
    assert!(
        !out.contains("shot_saved"),
        "被拦工具不得真实执行，实际: {out}"
    );
}

/// 分发闸行为面（BUG-20261209-014 回归锁）：第三臂写类判定反转后，
/// 非读类操作档的活工具在 plan 模式必须被拦——枚举法时代漏臂的活工具：
/// i2c/spi（HardwareI2C/HardwareSPI 档，hardware enabled 部署的
/// stale-cache 调用此前静默过闸直写硬件总线）、ziwei_bridge（Ziwei 档）、
/// forge（旧无静态表条目 → None 放行；同批补表 ProcessExec）。四者全部
/// 走静态表档位端到端钉闸臂方向；同族声明档漏臂（selfupdate_apply →
/// SystemInstall 注册期声明）经同一 `Some(_) => true` 臂生效，闸臂消费
/// 的 Option 档位不区分声明/静态来源，此处不再重复进程级声明状态。
/// 正对照：NetworkRequest 档的未供给工具（cluster_rpc）维持放行——
/// 反转只收写面，不没收 plan 契约内的联网面。五者在 plan 模式均不供给
/// （ziwei/forge 另受 feature+config 双闸），拦的只是 stale-cache 调用。
#[tokio::test]
async fn plan_mode_blocks_non_read_operation_class_tools() {
    let mut al = f1_loop();
    for name in ["i2c", "spi", "ziwei_bridge", "forge"] {
        al.register_tool(name.to_string(), Box::new(EchoTool));
    }
    al.register_tool("cluster_rpc".to_string(), Box::new(EchoTool));
    al.set_mode_with_event(
        crate::types::AgentMode::Plan,
        "agent:main:session:f1",
        "web:f1",
    );
    let ctx = RequestContext::new("web", "f1chat", "f1user", "agent:main:session:f1");

    let blocked = [
        ("call_i2c", "i2c", r#"{"action": "read", "addr": "0x40"}"#),
        ("call_spi", "spi", r#"{"action": "transfer", "data": [1]}"#),
        ("call_zw", "ziwei_bridge", r#"{"op": "attach"}"#),
        (
            "call_fg",
            "forge",
            r#"{"action": "build_mcp", "mode": "install"}"#,
        ),
    ];
    for (id, name, args) in blocked {
        let tc = ToolCallInfo {
            id: id.to_string(),
            name: name.to_string(),
            arguments: args.to_string(),
        };
        let out = al.handle_tool_call(&tc, &ctx).await;
        assert!(
            out.contains("Plan mode") && out.contains("/build"),
            "Plan 模式下 {name}（非读类操作档）必须被拦，实际: {out}"
        );
        assert!(
            !out.contains("echo_ok"),
            "被拦工具 {name} 不得真实执行，实际: {out}"
        );
    }

    // 正对照：NetworkRequest 档（plan 契约内允许联网）未供给工具放行。
    let tc = ToolCallInfo {
        id: "call_cr".to_string(),
        name: "cluster_rpc".to_string(),
        arguments: r#"{"action": "status"}"#.to_string(),
    };
    let out = al.handle_tool_call(&tc, &ctx).await;
    assert!(
        out.contains("echo_ok") && !out.contains("Plan mode"),
        "Plan 模式下 NetworkRequest 档工具（cluster_rpc）必须放行，实际: {out}"
    );
}
