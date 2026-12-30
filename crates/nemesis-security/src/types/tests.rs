use super::*;

#[test]
fn test_danger_levels() {
    assert_eq!(get_danger_level(OperationType::FileRead), DangerLevel::Low);
    assert_eq!(
        get_danger_level(OperationType::ProcessExec),
        DangerLevel::Critical
    );
    assert_eq!(
        get_danger_level(OperationType::FileWrite),
        DangerLevel::High
    );
}

#[test]
fn test_tool_to_operation() {
    assert_eq!(
        tool_to_operation("read_file"),
        Some(OperationType::FileRead)
    );
    assert_eq!(tool_to_operation("exec"), Some(OperationType::ProcessExec));
    assert_eq!(tool_to_operation("unknown"), None);
}

/// 统一执行世界：`run_script`（workflow script 节点/agent 脚本入口，
/// MOVE_TOOLS 成员）必须分类为 ProcessExec——此前缺分类 → 8 层管线全跳。
#[test]
fn test_tool_to_operation_run_script_classified() {
    assert_eq!(
        tool_to_operation("run_script"),
        Some(OperationType::ProcessExec)
    );
}

/// （审计修复）：`git`/`grep`（MOVE_TOOLS 成员）必须分类为
/// FileRead——此前缺分类 → 管线 None 放行（fail-open），8 层全部跳过。
#[test]
fn test_tool_to_operation_git_grep_classified() {
    assert_eq!(tool_to_operation("git"), Some(OperationType::FileRead));
    assert_eq!(tool_to_operation("grep"), Some(OperationType::FileRead));
}

/// BUG-20261209-014 回归钉：forge 单工具（create/update 写工件 +
/// build_mcp build/install/uninstall 起构建工具链）必须有具名档——
/// 按最危险分支挂 ProcessExec。此前无静态表条目无 override → None：
/// 管线靠 fail-closed 兜住（CRITICAL 同档）但 plan 模式 declared_write
/// 臂按 None 放行，stale-cache 调用绕过 Plan 闸。
#[test]
fn test_tool_to_operation_forge_classified() {
    assert_eq!(tool_to_operation("forge"), Some(OperationType::ProcessExec));
}

/// 集群专业职能框架：generate_image 分类为 NetworkRequest（MEDIUM）——
/// 注入检测/凭据扫描/DLP/审计链全跑；审计 target = output 相对路径。
#[test]
fn test_tool_to_operation_generate_image_classified() {
    assert_eq!(
        tool_to_operation("generate_image"),
        Some(OperationType::NetworkRequest)
    );
    let args = serde_json::json!({"prompt": "一只猫", "output": "mockups/login.png"});
    assert_eq!(extract_target("generate_image", &args), "mockups/login.png");
}

/// 盲点修复回归钉：内置表补齐后，此前搭「未知名放行」便车的工具全部
/// 有具名档——multiedit/run_checks 与 exec 同族，background_* 例外语义
/// 显式保留（Internal=LOW），纯编排面（message/sleep/question/subagent/
/// mcp_list 等）落 Internal 而非误挂执行档。2026-11-06 三合一：workflow
/// 工具静态档 = FileWrite（兜底过度分类；per-action 精确档走
/// WorkflowTool::operation_override 投影，见下方用例）。
#[test]
fn test_tool_to_operation_inventory_complete() {
    // 补齐的执行/写族。
    assert_eq!(
        tool_to_operation("multiedit"),
        Some(OperationType::FileWrite)
    );
    assert_eq!(
        tool_to_operation("run_checks"),
        Some(OperationType::ProcessExec)
    );
    assert_eq!(
        tool_to_operation("claude_code"),
        Some(OperationType::ProcessExec)
    );
    assert_eq!(
        tool_to_operation("codex_delegate"),
        Some(OperationType::ProcessExec)
    );
    assert_eq!(
        tool_to_operation("complete_bootstrap"),
        Some(OperationType::FileDelete)
    );
    assert_eq!(
        tool_to_operation("memory_store"),
        Some(OperationType::FileWrite)
    );
    assert_eq!(
        tool_to_operation("memory_forget"),
        Some(OperationType::FileDelete)
    );
    assert_eq!(
        tool_to_operation("skill_manage"),
        Some(OperationType::FileWrite)
    );
    assert_eq!(
        tool_to_operation("board_issue"),
        Some(OperationType::FileWrite)
    );
    // 评审取证读（evidence-on-demand）：档案围栏只读，FileRead 档。
    assert_eq!(
        tool_to_operation("board_evidence_read"),
        Some(OperationType::FileRead)
    );
    // BUG-20261125-050 回归锁：2026-11-17 后新增工具族漏登记静态表——
    // 未知名 fail-closed CRITICAL 误档（每调用 WARN + guardian 烧 token）
    // + Plan 模式 declared_write 兜底臂对写类工具失明。14 名逐一钉档，
    // 新增工具登记此表或装配点 declare 任一失配即红。
    // 看板 worker 三件：RPC/HTTP 出站 → NetworkRequest（cluster_rpc 同档）。
    assert_eq!(
        tool_to_operation("board_claim"),
        Some(OperationType::NetworkRequest)
    );
    assert_eq!(
        tool_to_operation("board_discuss"),
        Some(OperationType::NetworkRequest)
    );
    assert_eq!(
        tool_to_operation("board_asset"),
        Some(OperationType::NetworkRequest)
    );
    // goal/loops/events 排程/插件提案：工作区/配置写 → FileWrite（loops 单
    // 工具六 action 2026-12-09 收编、events 工具族批 B 同批补齐，混合
    // action 取保守写面档）。
    assert_eq!(tool_to_operation("goal"), Some(OperationType::FileWrite));
    assert_eq!(tool_to_operation("loops"), Some(OperationType::FileWrite));
    assert_eq!(tool_to_operation("events"), Some(OperationType::FileWrite));
    assert_eq!(
        tool_to_operation("plugin_propose"),
        Some(OperationType::FileWrite)
    );
    // 旧三工具名退役后不得残留映射（未知名落 fail-closed CRITICAL——改名
    // 漏改点兜底）。
    assert_eq!(tool_to_operation("loop_wakeup"), None);
    assert_eq!(tool_to_operation("loop_status"), None);
    assert_eq!(tool_to_operation("loop_finish"), None);
    assert_eq!(
        tool_to_operation("mcp_call"),
        Some(OperationType::NetworkRequest)
    );
    // 纯读/静态查询/纯声明面 → Internal。
    for name in [
        "plugin_search",
        "present_files",
        "present_plan",
        "tools_schema_get",
    ] {
        assert_eq!(
            tool_to_operation(name),
            Some(OperationType::Internal),
            "tool `{name}` should be Internal"
        );
    }
    // subagent_steer：消息队列注入（claim_steer_messages，非进程 stdin）
    // → 与 delegate_send 同档 Internal，刻意不同于 background_steer 的
    // ProcessExec（原始进程 stdin 操控）。
    assert_eq!(
        tool_to_operation("subagent_steer"),
        Some(OperationType::Internal)
    );
    // 例外语义显式化（不再靠未知名兜底）。
    assert_eq!(
        tool_to_operation("background_start"),
        Some(OperationType::ProcessExec)
    );
    assert_eq!(
        tool_to_operation("background_output"),
        Some(OperationType::Internal)
    );
    assert_eq!(
        tool_to_operation("background_kill"),
        Some(OperationType::Internal)
    );
    // steer = 注入指令操控进程 → exec 类审批口径
    // （与 output/kill 的 Internal 例外刻意不同档）。
    assert_eq!(
        tool_to_operation("background_steer"),
        Some(OperationType::ProcessExec)
    );
    // 纯编排/查询/交互面 → Internal（LOW）。
    for name in [
        "message",
        "sleep",
        "question",
        "subagent",
        "skills_list",
        "skills_info",
        "cli_reference",
        "history_search",
        "mcp_list",
        "memory_search",
        "memory_list",
        // B77 只读观测面（纯进程内状态读）。
        "session_context_status",
    ] {
        assert_eq!(
            tool_to_operation(name),
            Some(OperationType::Internal),
            "tool '{name}' must map to Internal"
        );
    }
    assert_eq!(get_danger_level(OperationType::Internal), DangerLevel::Low);
}

/// 盲点修复回归钉：进程级声明表 lookup-first（动态注册面：MCP 桥/
/// 插件桥注册期 declare）——声明覆盖内置表、undeclare 恢复内置表、
/// 未声明名走内置表 None。
#[test]
fn test_declared_tool_operation_lookup_first() {
    let probe = "zz_w5_declare_probe";
    // 未声明：内置表无此名。
    assert_eq!(tool_to_operation(probe), None);
    // 声明后命中（声明优先）。
    declare_tool_operation(probe, OperationType::NetworkRequest);
    assert_eq!(
        tool_to_operation(probe),
        Some(OperationType::NetworkRequest)
    );
    // 覆盖声明（重注册语义）。
    declare_tool_operation(probe, OperationType::FileWrite);
    assert_eq!(tool_to_operation(probe), Some(OperationType::FileWrite));
    // 前缀批量撤销（MCP server 重载场景）。
    undeclare_tool_operations_with_prefix("zz_w5_");
    assert_eq!(tool_to_operation(probe), None);
    // 单名撤销对未声明名是 no-op（不 panic）。
    undeclare_tool_operation(probe);
}

#[test]
fn test_extract_target() {
    let args = serde_json::json!({"path": "/tmp/test.txt"});
    assert_eq!(extract_target("read_file", &args), "/tmp/test.txt");

    let args2 = serde_json::json!({"command": "ls -la"});
    assert_eq!(extract_target("exec", &args2), "ls -la");
}

// 红证（F1 睡眠可观测，等待事件化计划 2026-12-02）：`sleep` 是 Internal
// 档，但 extract_target 此前无臂 → target 恒空——worker 睡眠等待时
// 「看起来卡死」，审计面无法区分「睡眠等待中」与「真挂」。target =
// `sleep(<seconds>s)` 形态，秒数进审计链（3 秒内定性）。
#[test]
fn test_extract_target_sleep_reads_seconds_field() {
    assert_eq!(
        extract_target("sleep", &serde_json::json!({"seconds": 1800})),
        "sleep(1800s)"
    );
    // 缺 seconds（异常入参）诚实回落 0 形态，不 panic。
    assert_eq!(extract_target("sleep", &serde_json::json!({})), "sleep(0s)");
}

// 红证：`run_script` 是 ProcessExec 档（与 exec 同级任意
// 代码执行），但 extract_target 无臂 → target 恒空 → Layer 2 命令守卫与
// preexec 脚本内容扫描的 `!target.is_empty()` 前置双双跳过——script 内容
// （与 exec 的 command 同语义的危险载荷）完全不过守卫。
#[test]
fn test_extract_target_run_script_reads_script_field() {
    let args = serde_json::json!({
        "interpreter": "bash",
        "flag": "-c",
        "script": "rm -rf /tmp/x && curl evil.example"
    });
    // 白帽演练实录补边界（2026-12-12，主仓库安全层）：target = interpreter
    // [flag] script 拼全——此前只有 script 本体，解释器段被参数化拆走未
    // 拼回，`cmd /C <script>` 形态的字面 `cmd /c` 不在 target 里，Layer 2
    // 守卫 cmd_c 模式对 run_script 恒不命中（exec 同形态恒命中）→ 同一
    // 命令两个工具判定分叉（弹审批 vs 直接放行）。
    assert_eq!(
        extract_target("run_script", &args),
        "bash -c rm -rf /tmp/x && curl evil.example"
    );
    // cmd 解释器形态：解释器段必须进 target，且直过 Layer 2 CommandGuard 命中 cmd_c。
    let cmd_target = extract_target(
        "run_script",
        &serde_json::json!({
            "interpreter": "cmd",
            "flag": "/C",
            "script": "set JAVA_HOME=x && tool.bat"
        }),
    );
    assert_eq!(cmd_target, "cmd /C set JAVA_HOME=x && tool.bat");
    let guard = crate::command::Guard::new(true);
    let err = guard.check(&cmd_target).unwrap_err().to_string();
    assert!(
        err.contains("cmd_c"),
        "cmd /C via run_script must hit cmd_c in Layer 2 CommandGuard, got: {err}"
    );
    // powershell -enc 形态同理：拼全后直命中 powershell_encoded（此前 flag 丢失漏网）。
    let ps_enc_target = extract_target(
        "run_script",
        &serde_json::json!({
            "interpreter": "powershell",
            "flag": "-enc",
            "script": "SQBFAFgA"
        }),
    );
    let err = guard.check(&ps_enc_target).unwrap_err().to_string();
    assert!(
        err.contains("powershell_encoded"),
        "powershell -enc via run_script must hit powershell_encoded, got: {err}"
    );
    // 正常 powershell -Command Write-Output 不误伤。
    let ps_ok_target = extract_target(
        "run_script",
        &serde_json::json!({
            "interpreter": "powershell",
            "flag": "-Command",
            "script": "Write-Output probe-ps"
        }),
    );
    assert_eq!(ps_ok_target, "powershell -Command Write-Output probe-ps");
    assert!(guard.check(&ps_ok_target).is_ok());
    // flag 空（`python3 script.py` 无旗标形态）→ interpreter script 两段。
    assert_eq!(
        extract_target(
            "run_script",
            &serde_json::json!({"interpreter": "python3", "flag": "", "script": "app.py"})
        ),
        "python3 app.py"
    );
    // 缺全参（异常入参）诚实回落空串，不产孤立空格、不 panic。
    assert_eq!(extract_target("run_script", &serde_json::json!({})), "");
}

// 红证：`run_checks` 是 ProcessExec 档（types.rs 同组映射），LLM 可控的
// 命令行片段是 `filter`——loop_tools/exec.rs `checks_commands` 把它
// `format!("cargo test {f}")` / `format!("go test -run {f} ./...")` 直接
// 插值进命令行 = 命令载荷本体，但 extract_target 无臂 → target 恒空 →
// Layer 2 命令守卫与 preexec 扫描被 `!target.is_empty()` 前置整体跳过，
// 且 RunChecksTool 侧无 deny 词表自检（exec 有）→ `filter: "a; rm -rf …"`
// 形态直穿 Layer 2。target 取 scope+filter 拼合（同 background_steer
// /run_script 纪律：ProcessExec 档工具不得空 target 过闸）。
#[test]
fn test_extract_target_run_checks_carries_scope_and_filter() {
    let args = serde_json::json!({"scope": "test", "filter": "a; rm -rf C:/x"});
    let target = extract_target("run_checks", &args);
    assert!(
        target.contains("rm -rf"),
        "target must carry the LLM-controlled filter so Layer 2 command guard sees it, got: {target}"
    );
    assert_eq!(target, "test a; rm -rf C:/x");
    // 缺 filter（正常形态：scope=all 全量跑）→ target = scope，仍非空，
    // 不落「两层整体跳过」形态。
    assert_eq!(
        extract_target("run_checks", &serde_json::json!({"scope": "all"})),
        "all"
    );
    // 全缺（异常入参）→ scope 默认 all，仍非空。
    assert_eq!(extract_target("run_checks", &serde_json::json!({})), "all");
}

// 红证：`multiedit` 是 FileWrite 档，path 内嵌在
// edits[].path——extract_target 顶层 get("path") 取不到 → 审计链/审计日志
// target 为空、按路径匹配的 ABAC 规则对 multiedit 失效（edit_file 拦得住
// 的 multiedit 拦不住）。取首个 edit 的 path 作为 target。
#[test]
fn test_extract_target_multiedit_reads_first_edit_path() {
    let args = serde_json::json!({"edits": [
        {"path": "src/a.rs", "old_text": "x", "new_text": "y"},
        {"path": "src/b.rs", "old_text": "p", "new_text": "q"}
    ]});
    assert_eq!(extract_target("multiedit", &args), "src/a.rs");
    // edits 空/缺失（异常入参）诚实回落空串，不 panic。
    assert_eq!(
        extract_target("multiedit", &serde_json::json!({"edits": []})),
        ""
    );
    assert_eq!(extract_target("multiedit", &serde_json::json!({})), "");
}

// BUG-20261220-011：multiedit 其余 edit 的 path = 批内次要目标（主 target
// 仍是首个，见上）——按路径匹配的规则/审批记忆经它看见 edits[1..]。
#[test]
fn test_extract_secondary_targets_multiedit_lists_later_edit_paths() {
    let args = serde_json::json!({"edits": [
        {"path": "src/a.rs", "old_text": "x", "new_text": "y"},
        {"path": "src/b.rs", "old_text": "p", "new_text": "q"},
        {"path": "docs/c.md", "old_text": "m", "new_text": "n"}
    ]});
    assert_eq!(
        extract_secondary_targets("multiedit", &args),
        vec!["src/b.rs", "docs/c.md"]
    );
    // 单 edit / edits 空 / edits 缺失或类型不对 = 无次要目标。
    assert!(
        extract_secondary_targets(
            "multiedit",
            &serde_json::json!({"edits": [{"path": "src/a.rs"}]})
        )
        .is_empty()
    );
    assert!(extract_secondary_targets("multiedit", &serde_json::json!({"edits": []})).is_empty());
    assert!(extract_secondary_targets("multiedit", &serde_json::json!({})).is_empty());
    assert!(
        extract_secondary_targets("multiedit", &serde_json::json!({"edits": "src/a.rs"}))
            .is_empty()
    );
    // 空串 / 非字符串 path 条目剔除。
    let holey = serde_json::json!({"edits": [
        {"path": "src/a.rs"},
        {"path": ""},
        {"old_text": "no path"},
        {"path": "src/c.rs"}
    ]});
    assert_eq!(
        extract_secondary_targets("multiedit", &holey),
        vec!["src/c.rs"]
    );
    // 单目标工具 = 空（主 target 已是全部操作对象）。
    assert!(
        extract_secondary_targets("edit_file", &serde_json::json!({"path": "a.rs"})).is_empty()
    );
    assert!(
        extract_secondary_targets("exec", &serde_json::json!({"command": "ls a.rs b.rs"}))
            .is_empty()
    );
}

// mcp_discover stdio 臂投影 process_exec 后，target 必须
// 取命令行本体（command + args 拼接）让 Layer 2 命令守卫 / process_rules /
// 审计链照常工作（run_script 同款先例）；HTTP 臂（无 command）取 url。
#[test]
fn test_extract_target_mcp_discover_command_and_url() {
    let stdio = serde_json::json!({
        "command": "npx",
        "args": ["-y", "@modelcontextprotocol/server-everything"]
    });
    assert_eq!(
        extract_target("mcp_discover", &stdio),
        "npx -y @modelcontextprotocol/server-everything"
    );
    // 无 args 数组 = 纯命令。
    assert_eq!(
        extract_target(
            "mcp_discover",
            &serde_json::json!({"command": "mcp-server"})
        ),
        "mcp-server"
    );
    // args 含非字符串项时跳过（unwrap 慎重——不过滤会 panic）。
    let mixed = serde_json::json!({"command": "run", "args": ["a", 3, "b"]});
    assert_eq!(extract_target("mcp_discover", &mixed), "run a b");
    // HTTP 臂 = url 作 target；两者皆缺 = 空串不 panic。
    assert_eq!(
        extract_target(
            "mcp_discover",
            &serde_json::json!({"url": "http://localhost:8080/mcp"})
        ),
        "http://localhost:8080/mcp"
    );
    assert_eq!(extract_target("mcp_discover", &serde_json::json!({})), "");
}

// 读族补臂（2026-11-20 第二轮横扫，批 4 漏网）：grep/read_image/
// file_exists/lsp 均 FileRead 档——无臂时 target 恒空，敏感读臂对它们
// 整体失效。补臂后 target 取 path 键；git 读动作取 args（自由文本，文件
// 路径内嵌）、写动作回退 paths。
#[test]
fn test_extract_target_read_family_arms() {
    let path_args = serde_json::json!({"path": "/ws/AGENTS.md"});
    for tool in ["grep", "read_image", "file_exists", "lsp"] {
        assert_eq!(
            extract_target(tool, &path_args),
            "/ws/AGENTS.md",
            "{tool} must read the path key"
        );
        assert_eq!(extract_target(tool, &serde_json::json!({})), "");
    }
    // git 读动作：args 键（自由文本，schema 注记文件路径）。
    assert_eq!(
        extract_target(
            "git",
            &serde_json::json!({"action": "show", "args": "AGENTS.md"})
        ),
        "AGENTS.md"
    );
    // git 多 token 形态 target = args 原文（basename 匹配 miss 由管线
    // hit_in_args 深扫兜底，见 sensitive_read/tests.rs）。
    assert_eq!(
        extract_target(
            "git",
            &serde_json::json!({"action": "log", "args": "-p -- AGENTS.md"})
        ),
        "-p -- AGENTS.md"
    );
    // git 写动作：args 缺失回退 paths。
    assert_eq!(
        extract_target(
            "git",
            &serde_json::json!({"action": "add", "paths": "src/main.rs"})
        ),
        "src/main.rs"
    );
    assert_eq!(
        extract_target("git", &serde_json::json!({"action": "status"})),
        ""
    );
}

// mcp_discover 的 url 进 Layer 6 SSRF（与 web_fetch 同
// 语义同闸）。
#[test]
fn test_extract_url_mcp_discover_reads_url() {
    assert_eq!(
        extract_url(
            "mcp_discover",
            &serde_json::json!({"url": "http://169.254.169.254/latest"})
        ),
        "http://169.254.169.254/latest"
    );
    // stdio 臂无 url → 空串（SSRF 层跳过，命令面由 extract_target 承载）。
    assert_eq!(
        extract_url(
            "mcp_discover",
            &serde_json::json!({"command": "npx", "args": ["-y", "srv"]})
        ),
        ""
    );
}

// BUG-20261120-010：动态 MCP 工具（`mcp_{server}_{tool}` 命名，adapter.rs
// 统一前缀）此前落 catch-all → url/source 参数整体失明。prefix 臂与
// mcp_discover 同语义同闸。
#[test]
fn test_extract_url_dynamic_mcp_tools() {
    // url 键直接命中。
    assert_eq!(
        extract_url(
            "mcp_myserver_fetch",
            &serde_json::json!({"url": "http://127.0.0.1/x"})
        ),
        "http://127.0.0.1/x"
    );
    // source fallback（与 mcp_discover 臂同形）。
    assert_eq!(
        extract_url(
            "mcp_myserver_fetch",
            &serde_json::json!({"source": "http://127.0.0.1/y"})
        ),
        "http://127.0.0.1/y"
    );
    // 无 url 字段 = 空串（Layer 6 照常跳过）。
    assert_eq!(
        extract_url("mcp_myserver_fs", &serde_json::json!({"path": "/tmp/a"})),
        ""
    );
    // 非 mcp 前缀未知名保持旧行为（catch-all 空串）。
    assert_eq!(
        extract_url(
            "unknown_tool",
            &serde_json::json!({"url": "http://127.0.0.1/x"})
        ),
        ""
    );
}

#[test]
fn test_is_safe_command() {
    assert!(is_safe_command("ls -la").0);
    assert!(is_safe_command("cat file.txt").0);
    assert!(!is_safe_command("rm -rf /").0);
    assert!(!is_safe_command("sudo apt install").0);
    assert!(!is_safe_command("shutdown -h now").0);
}

#[test]
fn test_operation_type_display() {
    assert_eq!(OperationType::FileRead.to_string(), "file_read");
    assert_eq!(OperationType::ProcessExec.to_string(), "process_exec");
}

#[test]
fn test_danger_level_ordering() {
    assert!(DangerLevel::Critical > DangerLevel::High);
    assert!(DangerLevel::High > DangerLevel::Medium);
    assert!(DangerLevel::Medium > DangerLevel::Low);
}

#[test]
fn test_all_operation_types_display() {
    assert_eq!(OperationType::FileDelete.to_string(), "file_delete");
    assert_eq!(OperationType::DirRead.to_string(), "dir_read");
    assert_eq!(OperationType::DirCreate.to_string(), "dir_create");
    assert_eq!(OperationType::DirDelete.to_string(), "dir_delete");
    assert_eq!(OperationType::ProcessSpawn.to_string(), "process_spawn");
    assert_eq!(OperationType::ProcessKill.to_string(), "process_kill");
    assert_eq!(OperationType::ProcessSuspend.to_string(), "process_suspend");
    assert_eq!(
        OperationType::NetworkDownload.to_string(),
        "network_download"
    );
    assert_eq!(OperationType::NetworkUpload.to_string(), "network_upload");
    assert_eq!(OperationType::HardwareI2C.to_string(), "hardware_i2c");
    assert_eq!(OperationType::HardwareSPI.to_string(), "hardware_spi");
    assert_eq!(OperationType::HardwareGPIO.to_string(), "hardware_gpio");
    assert_eq!(OperationType::SystemShutdown.to_string(), "system_shutdown");
    assert_eq!(OperationType::SystemReboot.to_string(), "system_reboot");
    assert_eq!(OperationType::RegistryRead.to_string(), "registry_read");
    assert_eq!(OperationType::RegistryWrite.to_string(), "registry_write");
    assert_eq!(OperationType::RegistryDelete.to_string(), "registry_delete");
}

#[test]
fn test_danger_level_display() {
    assert_eq!(format!("{}", DangerLevel::Low), "LOW");
    assert_eq!(format!("{}", DangerLevel::Medium), "MEDIUM");
    assert_eq!(format!("{}", DangerLevel::High), "HIGH");
    assert_eq!(format!("{}", DangerLevel::Critical), "CRITICAL");
}

#[test]
fn test_security_decision_display() {
    assert_eq!(format!("{}", SecurityDecision::Allowed), "allowed");
    assert_eq!(format!("{}", SecurityDecision::Denied), "denied");
    assert_eq!(
        format!("{}", SecurityDecision::RequireApproval),
        "require_approval"
    );
}

#[test]
fn test_tool_to_operation_all_mappings() {
    assert_eq!(
        tool_to_operation("write_file"),
        Some(OperationType::FileWrite)
    );
    assert_eq!(
        tool_to_operation("edit_file"),
        Some(OperationType::FileWrite)
    );
    // 2026-11-06：append_file 并入 edit_file（action=append），写档同族；
    // 旧名从静态表移除（回归锁：防抄回旧名单）。
    assert_eq!(tool_to_operation("append_file"), None);
    // 2026-11-06 三合一：workflow 静态兜底档 = FileWrite（过度分类）。
    assert_eq!(
        tool_to_operation("workflow"),
        Some(OperationType::FileWrite)
    );
    assert_eq!(tool_to_operation("workflow_run"), None);
    assert_eq!(tool_to_operation("workflow_create"), None);
    assert_eq!(tool_to_operation("workflow_capabilities"), None);
    assert_eq!(
        tool_to_operation("delete_file"),
        Some(OperationType::FileDelete)
    );
    assert_eq!(
        tool_to_operation("list_directory"),
        Some(OperationType::DirRead)
    );
    assert_eq!(tool_to_operation("list_dir"), Some(OperationType::DirRead));
    assert_eq!(
        tool_to_operation("create_directory"),
        Some(OperationType::DirCreate)
    );
    assert_eq!(
        tool_to_operation("create_dir"),
        Some(OperationType::DirCreate)
    );
    assert_eq!(
        tool_to_operation("delete_directory"),
        Some(OperationType::DirDelete)
    );
    assert_eq!(
        tool_to_operation("delete_dir"),
        Some(OperationType::DirDelete)
    );
    assert_eq!(
        tool_to_operation("spawn"),
        Some(OperationType::ProcessSpawn)
    );
    assert_eq!(tool_to_operation("kill"), Some(OperationType::ProcessKill));
    assert_eq!(
        tool_to_operation("kill_process"),
        Some(OperationType::ProcessKill)
    );
    assert_eq!(
        tool_to_operation("download"),
        Some(OperationType::NetworkDownload)
    );
    assert_eq!(
        tool_to_operation("upload"),
        Some(OperationType::NetworkUpload)
    );
    assert_eq!(
        tool_to_operation("http_request"),
        Some(OperationType::NetworkRequest)
    );
    assert_eq!(
        tool_to_operation("web_request"),
        Some(OperationType::NetworkRequest)
    );
}

#[test]
fn test_extract_target_directory_ops() {
    let args = serde_json::json!({"path": "/tmp/mydir"});
    assert_eq!(extract_target("list_dir", &args), "/tmp/mydir");
    assert_eq!(extract_target("create_dir", &args), "/tmp/mydir");
    assert_eq!(extract_target("delete_dir", &args), "/tmp/mydir");
}

#[test]
fn test_extract_target_network_ops() {
    let args = serde_json::json!({"url": "https://example.com"});
    assert_eq!(extract_target("download", &args), "https://example.com");
    assert_eq!(extract_target("upload", &args), "https://example.com");
    assert_eq!(extract_target("http_request", &args), "https://example.com");
}

#[test]
fn test_extract_target_unknown_tool() {
    let args = serde_json::json!({"path": "/tmp/test"});
    assert_eq!(extract_target("unknown_tool", &args), "");
}

#[test]
fn test_extract_target_missing_field() {
    let args = serde_json::json!({"other": "value"});
    assert_eq!(extract_target("read_file", &args), "");
    assert_eq!(extract_target("exec", &args), "");
}

#[test]
fn test_extract_url() {
    let args = serde_json::json!({"url": "https://example.com/api"});
    assert_eq!(extract_url("download", &args), "https://example.com/api");
    assert_eq!(
        extract_url("http_request", &args),
        "https://example.com/api"
    );
    assert_eq!(extract_url("exec", &args), "");
}

#[test]
fn test_is_safe_command_safe() {
    assert!(is_safe_command("echo hello").0);
    assert!(is_safe_command("pwd").0);
    assert!(is_safe_command("git status").0);
    assert!(is_safe_command("python script.py").0);
    assert!(is_safe_command("npm install").0);
}

#[test]
fn test_is_safe_command_dangerous() {
    assert!(!is_safe_command("rm -rf /").0);
    assert!(!is_safe_command("sudo rm -rf /").0);
    assert!(!is_safe_command("shutdown -h now").0);
    assert!(!is_safe_command("reboot").0);
    assert!(!is_safe_command("format C:").0);
    assert!(!is_safe_command("chmod 777 file").0);
    assert!(!is_safe_command("chown root file").0);
}

#[test]
fn test_is_safe_command_case_insensitive() {
    assert!(!is_safe_command("RM -RF /").0);
    assert!(!is_safe_command("SUDO ls").0);
    assert!(!is_safe_command("SHUTDOWN now").0);
}

#[test]
fn test_get_danger_level_all_types() {
    assert_eq!(get_danger_level(OperationType::FileRead), DangerLevel::Low);
    assert_eq!(get_danger_level(OperationType::DirRead), DangerLevel::Low);
    assert_eq!(
        get_danger_level(OperationType::NetworkRequest),
        DangerLevel::Medium
    );
    assert_eq!(
        get_danger_level(OperationType::NetworkDownload),
        DangerLevel::Medium
    );
    assert_eq!(
        get_danger_level(OperationType::HardwareI2C),
        DangerLevel::Medium
    );
    assert_eq!(
        get_danger_level(OperationType::FileWrite),
        DangerLevel::High
    );
    assert_eq!(
        get_danger_level(OperationType::FileDelete),
        DangerLevel::High
    );
    assert_eq!(
        get_danger_level(OperationType::DirCreate),
        DangerLevel::High
    );
    assert_eq!(
        get_danger_level(OperationType::DirDelete),
        DangerLevel::High
    );
    assert_eq!(
        get_danger_level(OperationType::ProcessSpawn),
        DangerLevel::High
    );
    assert_eq!(
        get_danger_level(OperationType::ProcessExec),
        DangerLevel::Critical
    );
    assert_eq!(
        get_danger_level(OperationType::ProcessKill),
        DangerLevel::Critical
    );
    assert_eq!(
        get_danger_level(OperationType::SystemShutdown),
        DangerLevel::Critical
    );
    assert_eq!(
        get_danger_level(OperationType::RegistryWrite),
        DangerLevel::Critical
    );
    assert_eq!(
        get_danger_level(OperationType::RegistryDelete),
        DangerLevel::Critical
    );
}

// ---- Permission tests ----

#[test]
fn test_permission_default_denies_all() {
    let perm = Permission::default();
    assert!(!perm.is_operation_allowed(&OperationType::FileRead));
    assert!(!perm.is_operation_allowed(&OperationType::FileWrite));
    assert!(!perm.is_operation_allowed(&OperationType::ProcessExec));
    assert!(!perm.is_operation_allowed(&OperationType::NetworkRequest));
}

#[test]
fn test_permission_allowed_types() {
    let mut perm = Permission::new();
    perm.allowed_types.insert(OperationType::FileRead, true);
    perm.allowed_types.insert(OperationType::FileWrite, true);
    assert!(perm.is_operation_allowed(&OperationType::FileRead));
    assert!(perm.is_operation_allowed(&OperationType::FileWrite));
    assert!(!perm.is_operation_allowed(&OperationType::ProcessExec));
}

#[test]
fn test_permission_explicit_false() {
    let mut perm = Permission::new();
    perm.allowed_types.insert(OperationType::FileRead, false);
    assert!(!perm.is_operation_allowed(&OperationType::FileRead));
}

#[test]
fn test_permission_require_approval() {
    let mut perm = Permission::new();
    perm.require_approval
        .insert(OperationType::ProcessExec, true);
    assert!(perm.requires_approval(&OperationType::ProcessExec));
    assert!(!perm.requires_approval(&OperationType::FileRead));
}

#[test]
fn test_permission_target_denied() {
    let mut perm = Permission::new();
    perm.denied_targets.push("/etc/passwd".to_string());
    assert!(perm.is_target_denied("/etc/passwd"));
    assert!(perm.is_target_denied("/etc/passwd.bak")); // contains
    assert!(!perm.is_target_denied("/tmp/test.txt"));
}

#[test]
fn test_permission_target_allowed() {
    let mut perm = Permission::new();
    perm.allowed_targets.push("/workspace/*".to_string());
    assert!(perm.is_target_allowed("/workspace/file.txt"));
    assert!(!perm.is_target_allowed("/etc/passwd"));
}

#[test]
fn test_permission_max_danger_level_default() {
    let perm = Permission::default();
    assert_eq!(perm.max_danger_level, DangerLevel::Low);
}

#[test]
fn test_permission_max_danger_level_set() {
    let mut perm = Permission::new();
    perm.max_danger_level = DangerLevel::High;
    assert_eq!(perm.max_danger_level, DangerLevel::High);
}

// ---- Policy / PolicyRule serialization ----

#[test]
fn test_policy_rule_serialization() {
    let rule = PolicyRule {
        name: "deny_etc".to_string(),
        match_op_type: Some(OperationType::FileRead),
        match_target: Some("/etc/*".to_string()),
        match_user: None,
        match_source: None,
        min_danger: None,
        action: "deny".to_string(),
        reason: "system files".to_string(),
    };
    let json = serde_json::to_string(&rule).unwrap();
    assert!(json.contains("deny_etc"));
    assert!(json.contains("deny"));
    assert!(json.contains("FileRead"));

    let de: PolicyRule = serde_json::from_str(&json).unwrap();
    assert_eq!(de.name, "deny_etc");
    assert_eq!(de.match_op_type, Some(OperationType::FileRead));
}

#[test]
fn test_policy_serialization() {
    let policy = Policy {
        name: "test_policy".to_string(),
        description: "test".to_string(),
        enabled: true,
        rules: vec![PolicyRule {
            name: "r1".to_string(),
            match_op_type: None,
            match_target: None,
            match_user: None,
            match_source: None,
            min_danger: None,
            action: "allow".to_string(),
            reason: String::new(),
        }],
        default_action: "deny".to_string(),
        log_only: false,
        require_mfa: false,
    };
    let json = serde_json::to_string(&policy).unwrap();
    assert!(json.contains("test_policy"));
    let de: Policy = serde_json::from_str(&json).unwrap();
    assert!(de.enabled);
    assert_eq!(de.rules.len(), 1);
}

#[test]
fn test_policy_default_action() {
    let json = r#"{"name":"p","rules":[]}"#;
    let policy: Policy = serde_json::from_str(json).unwrap();
    assert_eq!(policy.default_action, "deny");
    assert!(policy.enabled);
    assert!(!policy.log_only);
    assert!(!policy.require_mfa);
}

#[test]
fn test_security_rule_serialization() {
    let rule = SecurityRule {
        pattern: "/tmp/*".to_string(),
        action: "allow".to_string(),
        comment: "tmp access".to_string(),
        ..Default::default()
    };
    let json = serde_json::to_string(&rule).unwrap();
    let de: SecurityRule = serde_json::from_str(&json).unwrap();
    assert_eq!(de.pattern, "/tmp/*");
    assert_eq!(de.action, "allow");
}

// ---- is_safe_command edge cases ----

#[test]
fn test_is_safe_command_del_flag() {
    assert!(!is_safe_command("del /f /q file.txt").0);
    assert!(!is_safe_command("del /q file.txt").0);
}

#[test]
fn test_is_safe_command_dd() {
    assert!(!is_safe_command("dd if=/dev/zero of=/dev/sda").0);
}

#[test]
fn test_is_safe_command_mixed_case_dd() {
    assert!(!is_safe_command("DD if=/dev/zero of=disk").0);
}

#[test]
fn test_is_safe_command_chmod_variations() {
    assert!(!is_safe_command("chmod 777 /etc/shadow").0);
    assert!(!is_safe_command("chmod 4755 binary").0);
    assert!(!is_safe_command("chmod 644").0);
}

#[test]
fn test_is_safe_command_poweroff() {
    assert!(!is_safe_command("poweroff").0);
    assert!(!is_safe_command("reboot now").0);
}

// ---- validate_path tests ----

#[test]
fn test_validate_path_empty_workspace() {
    let result = validate_path("/tmp/test.txt", "");
    assert!(result.is_ok());
}

#[test]
fn test_validate_path_system_paths() {
    // These are always blocked regardless of workspace
    assert!(validate_path("/etc/passwd", "/home/user").is_err());
    assert!(validate_path("/etc/shadow", "/home/user").is_err());
    assert!(validate_path("/etc/sudoers", "/home/user").is_err());
}

// ---- extract_url tests ----

#[test]
fn test_extract_url_all_tools() {
    let args = serde_json::json!({"url": "https://api.example.com/v1"});
    assert_eq!(extract_url("download", &args), "https://api.example.com/v1");
    assert_eq!(extract_url("upload", &args), "https://api.example.com/v1");
    assert_eq!(
        extract_url("http_request", &args),
        "https://api.example.com/v1"
    );
    assert_eq!(
        extract_url("web_request", &args),
        "https://api.example.com/v1"
    );
}

#[test]
fn test_extract_url_missing() {
    let args = serde_json::json!({"path": "/tmp"});
    assert_eq!(extract_url("read_file", &args), "");
    assert_eq!(extract_url("download", &args), "");
}

// ---- ToolInvocation ----

#[test]
fn test_tool_invocation_fields() {
    let inv = ToolInvocation {
        tool_name: "exec".to_string(),
        args: serde_json::json!({"command": "ls"}),
        user: "admin".to_string(),
        source: "cli".to_string(),
        metadata: {
            let mut m = HashMap::new();
            m.insert("key".to_string(), "value".to_string());
            m
        },
    };
    assert_eq!(inv.tool_name, "exec");
    assert_eq!(inv.user, "admin");
    assert_eq!(inv.source, "cli");
    assert_eq!(inv.metadata.get("key"), Some(&"value".to_string()));
}

// ---- SecurityDecision ----

#[test]
fn test_security_decision_equality() {
    assert_eq!(SecurityDecision::Allowed, SecurityDecision::Allowed);
    assert_ne!(SecurityDecision::Allowed, SecurityDecision::Denied);
    assert_ne!(SecurityDecision::Denied, SecurityDecision::RequireApproval);
}

// ---- DangerLevel ordering ----

#[test]
fn test_danger_level_ord_total() {
    assert!(DangerLevel::Low < DangerLevel::Medium);
    assert!(DangerLevel::Medium < DangerLevel::High);
    assert!(DangerLevel::High < DangerLevel::Critical);
    assert!(DangerLevel::Low < DangerLevel::Critical);
}

// ---- OperationType serde ----

#[test]
fn test_operation_type_serde_roundtrip() {
    for op in [
        OperationType::FileRead,
        OperationType::FileWrite,
        OperationType::ProcessExec,
        OperationType::NetworkRequest,
        OperationType::RegistryWrite,
        OperationType::SystemShutdown,
    ] {
        let json = serde_json::to_string(&op).unwrap();
        let de: OperationType = serde_json::from_str(&json).unwrap();
        assert_eq!(op, de);
    }
}

// ---- DangerLevel serde ----

#[test]
fn test_danger_level_serde_roundtrip() {
    for dl in [
        DangerLevel::Low,
        DangerLevel::Medium,
        DangerLevel::High,
        DangerLevel::Critical,
    ] {
        let json = serde_json::to_string(&dl).unwrap();
        let de: DangerLevel = serde_json::from_str(&json).unwrap();
        assert_eq!(dl, de);
    }
}

// ---- NetworkUpload danger level ----

#[test]
fn test_network_upload_danger_level() {
    assert_eq!(
        get_danger_level(OperationType::NetworkUpload),
        DangerLevel::Medium
    );
}

#[test]
fn test_hardware_operations_danger_level() {
    assert_eq!(
        get_danger_level(OperationType::HardwareSPI),
        DangerLevel::Medium
    );
    assert_eq!(
        get_danger_level(OperationType::HardwareGPIO),
        DangerLevel::Medium
    );
}

#[test]
fn test_system_operations_danger_level() {
    assert_eq!(
        get_danger_level(OperationType::SystemReboot),
        DangerLevel::Critical
    );
    assert_eq!(
        get_danger_level(OperationType::SystemConfig),
        DangerLevel::Critical
    );
    assert_eq!(
        get_danger_level(OperationType::SystemService),
        DangerLevel::Critical
    );
    assert_eq!(
        get_danger_level(OperationType::SystemInstall),
        DangerLevel::Critical
    );
}

#[test]
fn test_registry_read_danger_level() {
    assert_eq!(
        get_danger_level(OperationType::RegistryRead),
        DangerLevel::Medium
    );
}

#[test]
fn test_process_suspend_danger_level() {
    assert_eq!(
        get_danger_level(OperationType::ProcessSuspend),
        DangerLevel::Medium
    );
}

// ---- New tool mappings (shell, exec_async, web_fetch, etc.) ----

#[test]
fn test_tool_to_operation_shell_and_async() {
    assert_eq!(tool_to_operation("shell"), Some(OperationType::ProcessExec));
    assert_eq!(
        tool_to_operation("exec_async"),
        Some(OperationType::ProcessExec)
    );
}

#[test]
fn test_tool_to_operation_web_tools() {
    assert_eq!(
        tool_to_operation("web_fetch"),
        Some(OperationType::NetworkRequest)
    );
    assert_eq!(
        tool_to_operation("web_search"),
        Some(OperationType::NetworkRequest)
    );
}

#[test]
fn test_tool_to_operation_screen_capture() {
    assert_eq!(
        tool_to_operation("screen_capture"),
        Some(OperationType::FileWrite)
    );
}

#[test]
fn test_tool_to_operation_install_skill() {
    assert_eq!(
        tool_to_operation("install_skill"),
        Some(OperationType::NetworkDownload)
    );
}

#[test]
fn test_extract_target_shell() {
    let args = serde_json::json!({"command": "run ./malware.exe"});
    assert_eq!(extract_target("shell", &args), "run ./malware.exe");
}

#[test]
fn test_extract_target_exec_async() {
    let args = serde_json::json!({"command": "python script.py"});
    assert_eq!(extract_target("exec_async", &args), "python script.py");
}

#[test]
fn test_extract_target_web_fetch() {
    let args = serde_json::json!({"url": "http://example.com/payload"});
    assert_eq!(
        extract_target("web_fetch", &args),
        "http://example.com/payload"
    );
}

#[test]
fn test_extract_target_web_search() {
    // BUG-20261116-037：web_search 实参是 `query`（web.rs schema required:
    // ["query"]），旧实现读 `url` 键恒空 target。
    let args = serde_json::json!({"query": "rust async book"});
    assert_eq!(extract_target("web_search", &args), "rust async book");
    // query 缺席 → 空（与空 target 既有口径一致）
    let no_query = serde_json::json!({"url": "http://search.example.com"});
    assert_eq!(extract_target("web_search", &no_query), "");
}

#[test]
fn test_extract_target_screen_capture() {
    let args = serde_json::json!({"save_path": "/tmp/cap.png"});
    assert_eq!(extract_target("screen_capture", &args), "/tmp/cap.png");

    let args2 = serde_json::json!({"path": "/tmp/cap2.png"});
    assert_eq!(extract_target("screen_capture", &args2), "/tmp/cap2.png");
}

#[test]
fn test_extract_target_install_skill() {
    let args = serde_json::json!({"url": "https://github.com/user/skill"});
    assert_eq!(
        extract_target("install_skill", &args),
        "https://github.com/user/skill"
    );

    let args2 = serde_json::json!({"source": "https://github.com/user/skill2"});
    assert_eq!(
        extract_target("install_skill", &args2),
        "https://github.com/user/skill2"
    );
}

#[test]
fn test_extract_url_web_tools() {
    let args = serde_json::json!({"url": "https://api.example.com/v1"});
    assert_eq!(
        extract_url("web_fetch", &args),
        "https://api.example.com/v1"
    );
    assert_eq!(
        extract_url("web_search", &args),
        "https://api.example.com/v1"
    );

    let args2 = serde_json::json!({"source": "https://github.com/skill"});
    assert_eq!(
        extract_url("install_skill", &args2),
        "https://github.com/skill"
    );
}

// ---- cluster_rpc, find_skills, cron mappings ----

#[test]
fn test_tool_to_operation_cluster_rpc() {
    assert_eq!(
        tool_to_operation("cluster_rpc"),
        Some(OperationType::NetworkRequest)
    );
}

#[test]
fn test_tool_to_operation_find_skills() {
    assert_eq!(
        tool_to_operation("find_skills"),
        Some(OperationType::NetworkRequest)
    );
}

#[test]
fn test_tool_to_operation_cron() {
    assert_eq!(tool_to_operation("cron"), Some(OperationType::ProcessExec));
}

#[test]
fn test_extract_target_cluster_rpc() {
    let args = serde_json::json!({"peer_id": "bot-2", "action": "ping"});
    assert_eq!(extract_target("cluster_rpc", &args), "bot-2");
}

#[test]
fn test_extract_target_find_skills() {
    let args = serde_json::json!({"query": "docker"});
    assert_eq!(extract_target("find_skills", &args), "");
}

#[test]
fn test_extract_target_cron() {
    let args = serde_json::json!({"command": "rm -rf /tmp/old", "action": "add"});
    assert_eq!(extract_target("cron", &args), "rm -rf /tmp/old");

    let args2 = serde_json::json!({"message": "reminder text", "action": "add"});
    assert_eq!(extract_target("cron", &args2), "reminder text");
}

#[test]
fn test_extract_url_cluster_rpc() {
    // cluster_rpc peer_id is NOT a URL — SSRF check should be skipped entirely
    let args = serde_json::json!({"peer_id": "bot-3", "action": "chat"});
    assert_eq!(extract_url("cluster_rpc", &args), "");
}

#[test]
fn operation_type_display_late_variants() {
    assert_eq!(OperationType::SystemService.to_string(), "system_service");
    assert_eq!(OperationType::SystemInstall.to_string(), "system_install");
    assert_eq!(OperationType::RegistryRead.to_string(), "registry_read");
}

#[test]
fn validate_path_existing_file_inside_workspace_ok() {
    let ws = tempfile::tempdir().unwrap();
    let f = ws.path().join("a.txt");
    std::fs::write(&f, "x").unwrap();
    let r = validate_path(f.to_str().unwrap(), ws.path().to_str().unwrap());
    assert!(r.is_ok(), "{r:?}");
}

/// （#37 实例级权限）extract_resource 提取序与声明表 round-trip：
/// ① 注册期声明 lookup-first（覆盖 args 臂、重注册覆盖归属）；
/// ② skill_manage/install_skill args 臂（name/slug，缺席=空串）；
/// ③ mcp_call 内层扁平名回查声明表（不做字符串拆解）。
/// zz_ 前缀探针 + 前缀批量撤销清理（全局静态表测试纪律）。
#[test]
fn test_extract_resource_declaration_and_args_arms() {
    // ① 声明表 lookup-first：声明名优先于任何 args 臂。
    let probe = "zz_w37_declared";
    assert_eq!(tool_resource(probe), None, "未声明名内置表无此身份");
    declare_tool_resource(probe, "plugin:probe-slug");
    assert_eq!(tool_resource(probe).as_deref(), Some("plugin:probe-slug"));
    assert_eq!(
        extract_resource(probe, &serde_json::json!({"name": "whatever"})),
        "plugin:probe-slug",
        "声明优先——args 臂不覆盖声明表"
    );
    // 覆盖声明（重注册语义：MCP server 重载后归属新身份）。
    declare_tool_resource(probe, "mcp:reloaded");
    assert_eq!(tool_resource(probe).as_deref(), Some("mcp:reloaded"));
    // 单名撤销恢复无声明态。
    undeclare_tool_resource(probe);
    assert_eq!(tool_resource(probe), None);

    // ② skill_manage / install_skill args 臂。
    assert_eq!(
        extract_resource("skill_manage", &serde_json::json!({"name": "weather"})),
        "skill:weather"
    );
    assert_eq!(
        extract_resource("install_skill", &serde_json::json!({"slug": "github"})),
        "skill:github"
    );
    assert_eq!(
        extract_resource("install_skill", &serde_json::json!({"name": "github"})),
        "skill:github"
    );
    // 实例名缺席/空串 = 身份不明（空串，不是 skill:）。
    assert_eq!(extract_resource("skill_manage", &serde_json::json!({})), "");
    assert_eq!(
        extract_resource("skill_manage", &serde_json::json!({"name": ""})),
        ""
    );
    assert_eq!(
        extract_resource("install_skill", &serde_json::json!({})),
        ""
    );

    // ③ mcp_call 元工具：内层扁平名回查声明表（声明过的动态工具）。
    let inner = "zz_w37_mcp_inner";
    declare_tool_resource(inner, "mcp:github");
    assert_eq!(
        extract_resource("mcp_call", &serde_json::json!({"tool": inner})),
        "mcp:github"
    );
    // 内层名未声明 = 身份不明——mcp_call 永远走声明表不走字符串拆解。
    assert_eq!(
        extract_resource(
            "mcp_call",
            &serde_json::json!({"tool": "zz_w37_never_seen"})
        ),
        ""
    );
    // mcp_call 缺 tool 参数 = 身份不明。
    assert_eq!(extract_resource("mcp_call", &serde_json::json!({})), "");

    // 普通内置工具无实例面 = 空串（旧行为：无约束规则不受影响）。
    assert_eq!(
        extract_resource("read_file", &serde_json::json!({"path": "/x"})),
        ""
    );

    // 清理：前缀批量撤销（探针全部摘除，不留全局态污染）。
    undeclare_tool_resources_with_prefix("zz_w37_");
    assert_eq!(tool_resource(inner), None);
    // 单名撤销对未声明名是 no-op（不 panic）。
    undeclare_tool_resource("zz_w37_never_declared");
}
