//! Tests for `crate::cc_hooks` (— seventh batch, hooks.json 方言层).
//!
//! Acceptance mapping (goal §二 / 原验收):
//! - **现有方言 hook 脚本在我方会话真实触发** → 脚本级测试全部走**真子进程**
//!   （Windows `cmd /C` / 其他 `sh -c`，与桥的执行协议完全一致）：
//!   `pre_tool_use_exit_2_blocks_with_stderr`（lint-on-edit 形态：读
//!   tool_input、stderr 拦停）、`loop_integration_*` 三条（经 AgentLoop 真
//!   run/handle_tool_call 路径）。
//! - **退出码拦停语义正确** → 2=拦（stderr 作 reason）、0=放行、JSON
//!   decision=block=拦、超时/其他=非阻断放行，逐条钉住。
//! - 方言别名：matcher 对方言名（Edit/Bash/...）与原始名都命中；
//!   stdin payload 带 `tool_input.file_path`（真 `jq.tool_input.file_path`
//!   脚本的依赖）。

use std::sync::Arc;

use async_trait::async_trait;

use super::{
    CcHookBridge, ScriptOutcome, build_event_payload, cc_tool_alias,
    migrate_legacy_home_hooks_config, parse_cc_hooks, pre_tool_use_payload, warn_invalid_matchers,
};
use crate::context::RequestContext;
use crate::hooks::{HookPrompt, HookToolCall, HookTurnEnd, LifecycleHook, ToolHook};
use crate::instance::AgentInstance;
use crate::r#loop::{AgentLoop, LlmMessage, LlmProvider, LlmResponse, Tool};
use crate::types::{AgentConfig, ChatOptions, ToolCallInfo};

// ---------------------------------------------------------------------------
// 平台脚本助手（hooks.json 里写的 command 字符串；桥自己负责 cmd/sh 包裹）
// ---------------------------------------------------------------------------

/// stderr 输出 msg 并 exit 2（阻断形态）。
fn block_cmd(msg: &str) -> String {
    if cfg!(windows) {
        format!("echo {msg} 1>&2 & exit 2")
    } else {
        format!("echo \"{msg}\" >&2; exit 2")
    }
}

/// exit 0（放行）。
fn allow_cmd() -> &'static str {
    "exit 0"
}

/// stdout 打 JSON decision=block（JSON 阻断形态）。
fn json_block_cmd(reason: &str) -> String {
    if cfg!(windows) {
        // cmd 的 echo 原样打印引号与花括号。
        format!("echo {{\"decision\":\"block\",\"reason\":\"{reason}\"}}")
    } else {
        format!("echo '{{\"decision\":\"block\",\"reason\":\"{reason}\"}}'")
    }
}

/// 追加一行到 marker 文件（SessionStart/UserPromptSubmit 触发计数用）。
/// BUG-20261223-023：命令串只嵌文件名（相对 cwd）——hook 脚本 cwd =
/// project_dir（run_hook_script current_dir），marker 落 project_dir 与断言
/// 路径同位；绝对路径内嵌在带空格 TEMP 下被 cmd 重定向撕裂（目标截到首个
/// 空格、余段并入 echo 输出，实证 stray 文件），引号形态被 MSVC 转义 +
/// cmd /C 二次解析撕毁（实证探针 syntax error），零路径是唯一稳形态。
fn append_cmd(path: &std::path::Path, tag: &str) -> String {
    let name = path
        .file_name()
        .expect("marker file name")
        .to_string_lossy();
    if cfg!(windows) {
        format!("echo {tag}>>{name}")
    } else {
        format!("echo {tag} >> {name}")
    }
}

/// 阻塞 ~3s（超时测试用，配 timeout 1s）。
fn slow_cmd() -> String {
    if cfg!(windows) {
        "ping -n 4 127.0.0.1 >nul".to_string()
    } else {
        "sleep 3".to_string()
    }
}

/// flag 文件存在则 exit 0，否则 stderr+exit 2（Stop 两段式：先拒停后放行）。
/// BUG-20261223-023：只嵌文件名（相对 cwd = project_dir，flag 与其同位）——
/// 绝对路径内嵌在带空格 TEMP 下被 cmd 撕裂（`if exist` 条件截到首 token，
/// 实证误判存在后把路径余段当命令执行：`'space' is not recognized`）。
fn stop_two_phase_cmd(flag: &std::path::Path) -> String {
    let f = flag.file_name().expect("flag file name").to_string_lossy();
    if cfg!(windows) {
        format!("if exist {f} (exit 0) else (echo more work to do 1>&2 & exit 2)")
    } else {
        format!("[ -f {f} ] && exit 0 || {{ echo \"more work to do\" >&2; exit 2; }}")
    }
}

fn marker_lines(path: &std::path::Path) -> usize {
    std::fs::read_to_string(path)
        .map(|t| t.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}

fn tempdir() -> std::path::PathBuf {
    tempfile::tempdir().expect("tempdir").keep() // 测试进程内自管生命周期；keep 免得还回句柄
}

fn hook_json(events: &str) -> String {
    format!("{{\"hooks\":{{{events}}}}}")
}

/// 程序化构造单事件 hooks 文档（json! 负责转义——命令串里的引号/反斜杠
/// 直接拼 JSON 字符串必炸）。
fn hooks_doc(event: &str, matcher: Option<&str>, command: &str, timeout: Option<u64>) -> String {
    let mut hook = serde_json::json!({ "command": command });
    if let Some(t) = timeout {
        hook["timeout"] = serde_json::json!(t);
    }
    let mut group = serde_json::json!({ "hooks": [hook] });
    if let Some(m) = matcher {
        group["matcher"] = serde_json::json!(m);
    }
    let mut events = serde_json::Map::new();
    events.insert(event.to_string(), serde_json::Value::Array(vec![group]));
    serde_json::json!({ "hooks": events }).to_string()
}

fn edit_call(args: &str) -> HookToolCall {
    HookToolCall {
        name: "edit".to_string(),
        arguments: args.to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        session_key: "session1".to_string(),
        dispatch_started: None,
        call_id: None,
    }
}

// ---------------------------------------------------------------------------
// 解析 / matcher / payload（纯函数）
// ---------------------------------------------------------------------------

#[test]
fn parse_full_cc_format() {
    let json = hook_json(
        "\"PreToolUse\":[{\"matcher\":\"Edit|Write\",\"hooks\":[{\"type\":\"command\",\"command\":\"lint.py\"}]}],\
         \"PostToolUse\":[{\"hooks\":[{\"command\":\"log.sh\"}]}],\
         \"SessionStart\":[{\"hooks\":[{\"command\":\"hi.sh\",\"timeout\":5}]}],\
         \"UserPromptSubmit\":[{\"hooks\":[{\"command\":\"p.sh\"}]}],\
         \"Stop\":[{\"hooks\":[{\"command\":\"s.sh\"}]}]",
    );
    let ev = parse_cc_hooks(&json).expect("parse");
    assert_eq!(ev.total_scripts(), 5);
    // 事件字段 PascalCase 反序列化正确（分组数）。
    assert_eq!(ev.pre_tool_use.len(), 1);
    assert_eq!(ev.stop.len(), 1);
}

#[test]
fn parse_bare_top_level_and_rejects_unknown_type() {
    // 裸顶层（无 "hooks" 外层）也要收——外层花括号还是得有（JSON 根必须是
    // 对象）。
    let ev =
        parse_cc_hooks("{\"PreToolUse\":[{\"hooks\":[{\"command\":\"a\"}]}]}").expect("bare parse");
    assert_eq!(ev.total_scripts(), 1);
    // 空 / 无已知事件 = 空配置。
    assert!(parse_cc_hooks("{}").expect("empty").is_empty());
    // 未知 type = loud Err（统一存储重构：不再静默过滤——写错 type 的条目
    // 消失得无声无息是旧实现的结构性缺陷；坏条目必须挡在加载/写盘前）。
    let err = parse_cc_hooks(&hook_json(
        "\"PreToolUse\":[{\"hooks\":[{\"type\":\"http\",\"command\":\"x\"}]}]",
    ))
    .expect_err("unknown type must be rejected");
    assert!(err.contains("http"), "err={err}");
}

#[test]
fn parse_rejects_garbage() {
    assert!(parse_cc_hooks("not json").is_err());
    // 数字顶层等非对象形态。
    assert!(parse_cc_hooks("42").is_err());
}

/// BUG-20261120-029 回归锁：CcEvents 全字段 default，`[]` 曾从 serde
/// visit_seq 零元素臂溜过 = 全空 hooks 静默生效（还 Ok），违背模块
/// 「手写坏配置 loud 拒绝」纪律。形状闸必须在反序列化前拦下。
#[test]
fn parse_rejects_array_payload_loud() {
    let err = parse_cc_hooks("[]").expect_err("array payload must be rejected");
    assert!(err.contains("must be a JSON object"), "err={err}");
    assert!(err.contains("array"), "err={err}");
    // 外层 `{"hooks": []}` 同洞（事件体取内层数组）。
    let err = parse_cc_hooks(r#"{"hooks": []}"#).expect_err("nested array must be rejected");
    assert!(err.contains("array"), "err={err}");
    // null 同样 loud 拒（此前经 visit_* 类型不符误打误撞报错，闸后语义统一）。
    assert!(parse_cc_hooks("null").is_err());
}

// ---------------------------------------------------------------------------
// 会话圈定（scope.sessions，2026-11-16 HOOK 会话维度批次一）
// ---------------------------------------------------------------------------

/// 程序化构造带 scope 的单事件 hooks 文档。
fn hooks_doc_scoped(event: &str, sessions: &[&str], command: &str) -> String {
    let doc = serde_json::json!({
        "hooks": { event: [ {
            "scope": { "sessions": sessions },
            "hooks": [ { "type": "command", "command": command } ]
        } ] }
    });
    doc.to_string()
}

/// 从单组文档解析出 PreToolUse 的第一个分组（矩阵测试走 serde 路径，
/// 归一化随解析生效）。
fn pre_group_from_doc(group: serde_json::Value) -> super::CcHookGroup {
    let doc = serde_json::json!({ "hooks": { "PreToolUse": [ group ] } });
    let mut events = parse_cc_hooks(&doc.to_string()).expect("parses");
    events.pre_tool_use.remove(0)
}

fn call_in_session(session_key: &str) -> HookToolCall {
    HookToolCall {
        name: "edit".to_string(),
        arguments: "{}".to_string(),
        channel: "web".to_string(),
        chat_id: "c1".to_string(),
        session_key: session_key.to_string(),
        dispatch_started: None,
        call_id: None,
    }
}

#[test]
fn scope_sessions_parse_trims_and_rejects_empty() {
    // 正例：条目去空白归一。
    let events = parse_cc_hooks(
        r#"{"hooks":{"PreToolUse":[{"matcher":"Edit","scope":{"sessions":[" s1 ","s2"]},"hooks":[{"type":"command","command":"exit 0"}]}]}}"#,
    )
    .expect("parses");
    let g = &events.pre_tool_use[0];
    let scope = g.scope.as_ref().expect("scope present");
    assert_eq!(scope.sessions, vec!["s1".to_string(), "s2".to_string()]);

    // 负例：去空白后空条目 = loud 拒绝（永不命中的静默配置错误不收）。
    assert!(
        parse_cc_hooks(r#"{"hooks":{"PreToolUse":[{"scope":{"sessions":["  "]},"hooks":[]}]}}"#)
            .is_err(),
        "空白条目必须被拒绝"
    );
}

#[test]
fn matches_session_filter_matrix() {
    // 未圈定 = 全命中（含空 session 输入）。
    let no_scope = pre_group_from_doc(serde_json::json!({ "hooks": [] }));
    assert!(no_scope.matches_session("agent:main:session:s1"));
    assert!(no_scope.matches_session(""));
    assert!(no_scope.matches_session("telegram:x:y"));

    // 圈了但列表为空 = 全命中（缺省兼容语义与 None 一致）。
    let empty_list =
        pre_group_from_doc(serde_json::json!({ "scope": { "sessions": [] }, "hooks": [] }));
    assert!(empty_list.matches_session("agent:main:session:s1"));
    assert!(empty_list.matches_session(""));

    // 圈定 s1：裸 sid 与完整键双候选任一即中。
    let scoped =
        pre_group_from_doc(serde_json::json!({ "scope": { "sessions": ["s1"] }, "hooks": [] }));
    assert!(scoped.matches_session("s1"), "裸 sid 命中");
    assert!(
        scoped.matches_session("agent:main:session:s1"),
        "完整 session_key 命中（剥前缀候选）"
    );
    assert!(!scoped.matches_session("s2"), "其他 sid 不命中");
    assert!(
        !scoped.matches_session("telegram:chat:1"),
        "非 web 形状整串比较不命中"
    );
    assert!(!scoped.matches_session(""), "空串永不命中圈定组");
}

#[tokio::test]
async fn session_scoped_pre_tool_use_zero_spawn_for_other_sessions() {
    // 圈定 s-a（裸 sid 落盘）的 PreToolUse 写 marker；非命中会话零 spawn
    // （marker 不增 = 没有子进程，比「脚本自查 exit 0」更强的断言）。
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("workspace");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    let marker = proj.join("scoped_fired.txt");
    std::fs::write(
        cfg.join("hooks.json"),
        hooks_doc_scoped("PreToolUse", &["s-a"], &append_cmd(&marker, "hit")),
    )
    .unwrap();
    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());

    // s-a 完整键输入：剥前缀候选命中（真子进程跑一次）。
    let _ = bridge
        .pre_tool_use(&call_in_session("agent:main:session:s-a"))
        .await;
    assert_eq!(marker_lines(&marker), 1, "圈定会话应触发一次");

    // 其他 web 会话：零 spawn。
    let _ = bridge
        .pre_tool_use(&call_in_session("agent:main:session:s-b"))
        .await;
    assert_eq!(marker_lines(&marker), 1, "非圈定会话不得触发");

    // 非 web 形状 session_key：零 spawn。
    let _ = bridge
        .pre_tool_use(&call_in_session("telegram:chat:9"))
        .await;
    assert_eq!(marker_lines(&marker), 1, "非 web 形状不得触发");

    // 裸 sid 输入（非 web 通道理论上不会，双候选语义仍钉住）。
    let _ = bridge.pre_tool_use(&call_in_session("s-a")).await;
    assert_eq!(marker_lines(&marker), 2, "裸 sid 命中圈定组");

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&proj);
}

#[tokio::test]
async fn hot_reload_preserves_session_scope() {
    // v1（圈定 s-a，写 v1）→ 热更换装 v2（同圈定，写 v2）→ 圈定在换装后
    // 保留：s-b 依旧零 spawn，s-a 落 v2。
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("workspace");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    let marker = proj.join("hr_fired.txt");
    let hooks_path = cfg.join("hooks.json");
    std::fs::write(
        &hooks_path,
        hooks_doc_scoped("PreToolUse", &["s-a"], &append_cmd(&marker, "v1")),
    )
    .unwrap();
    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());
    let _ = bridge
        .pre_tool_use(&call_in_session("agent:main:session:s-a"))
        .await;
    assert_eq!(marker_lines(&marker), 1, "v1 触发一次");

    // 内容变化 → 热更换装。
    std::fs::write(
        &hooks_path,
        hooks_doc_scoped("PreToolUse", &["s-a"], &append_cmd(&marker, "v2")),
    )
    .unwrap();
    // 换装后的圈定仍生效：s-b 零 spawn。
    let _ = bridge
        .pre_tool_use(&call_in_session("agent:main:session:s-b"))
        .await;
    assert_eq!(marker_lines(&marker), 1, "热更后非圈定会话仍零 spawn");
    // s-a 走新命令 v2。
    let _ = bridge
        .pre_tool_use(&call_in_session("agent:main:session:s-a"))
        .await;
    assert_eq!(marker_lines(&marker), 2, "热更后圈定会话走新命令");

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&proj);
}

#[tokio::test]
async fn compact_hooks_carry_session_and_respect_scope() {
    // PreCompact 圈定 s-x：非命中会话零 spawn；命中会话 spawn 且 payload
    // 的 session_id 带真值（旧占位 "system" 的诚实化）。
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("workspace");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    let capture = proj.join("compact_payload.txt");
    // BUG-20261223-023：只嵌文件名，落 cwd=project_dir=proj（同 append_cmd）。
    let capture_name = capture
        .file_name()
        .expect("capture file name")
        .to_string_lossy();
    let capture_cmd = if cfg!(windows) {
        format!("findstr \"session_id\" >>{capture_name}")
    } else {
        format!("grep session_id >> {capture_name}")
    };
    std::fs::write(
        cfg.join("hooks.json"),
        hooks_doc_scoped("PreCompact", &["s-x"], &capture_cmd),
    )
    .unwrap();
    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());

    // 非命中会话：零 spawn，无捕获文件。
    bridge
        .run_compact_hooks("auto", "pre", "agent:main:session:s-y")
        .await;
    assert!(!capture.exists(), "非圈定会话的 compact 不得触发钩子");

    // 命中会话：spawn + payload session_id = 真实 session_key。
    bridge
        .run_compact_hooks("auto", "pre", "agent:main:session:s-x")
        .await;
    let text = std::fs::read_to_string(&capture).expect("payload captured");
    assert!(
        text.contains("\"session_id\":\"agent:main:session:s-x\""),
        "compact payload 必须携带真实 session_id\n--- captured ---\n{text}"
    );

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&proj);
}

#[test]
fn invalid_matcher_regex_warned_at_load_and_degrade_kept() {
    // BUG-20261117-054：无效 matcher 正则必须在加载期被逐条统计+warn
    //（模块头「诚实边界」承诺的 warn 提示——此前从未落地，坏 matcher
    // 全链零诊断、hook 静默永不触发）。解析不拒绝（退化语义不变），
    // 运行期 matches() 仍按字面量子串匹配兜底。
    let json = hook_json(
        "\"PreToolUse\":[{\"matcher\":\"Edit|Write\",\"hooks\":[{\"command\":\"exit 0\"}]},\
         {\"matcher\":\"Edit|[\",\"hooks\":[{\"command\":\"exit 0\"}]}]",
    );
    let ev = parse_cc_hooks(&json).expect("invalid matcher 不拒绝解析");
    // 12 组全量清点：恰一条无效（"Edit|[" 未闭合字符类）。
    assert_eq!(warn_invalid_matchers(&ev), 1);
    // 合法 matcher 组不受影响。
    assert!(ev.pre_tool_use[0].matches("Edit"));
    assert!(ev.pre_tool_use[0].matches("Write"));
    assert!(!ev.pre_tool_use[0].matches("Bash"));
    // 无效正则组：退化语义仍在——按字面子串匹配（"Edit|[" 只命中包含
    // 该字面的名字，不会当正则解释出 Edit 分支）。
    assert!(ev.pre_tool_use[1].matches("Edit|["));
    assert!(!ev.pre_tool_use[1].matches("Edit"));
    // 空 matcher = 无正则编译对象，不计无效。
    let bare =
        parse_cc_hooks("{\"PreToolUse\":[{\"hooks\":[{\"command\":\"a\"}]}]}").expect("bare");
    assert_eq!(warn_invalid_matchers(&bare), 0);
}

#[test]
fn matcher_hits_cc_alias_and_raw_name() {
    let mk = |pattern: &str| super::CcHookGroup {
        matcher: Some(pattern.to_string()),
        scope: None,
        hooks: vec![],
    };
    // 方言名 matcher 命中我们的原始工具名（经别名）。
    assert!(mk("Edit").matches("edit"));
    assert!(mk("^Edit$").matches("edit"));
    assert!(mk("Bash").matches("exec"));
    // 原始名 matcher 也直接命中。
    assert!(mk("edit").matches("edit"));
    assert!(mk("mytool").matches("mytool"));
    // 不命中。
    assert!(!mk("Write").matches("edit"));
    // 无 matcher = 全命中。
    let all = super::CcHookGroup {
        matcher: None,
        scope: None,
        hooks: vec![],
    };
    assert!(all.matches("anything"));
    // 无效正则（"edit(" 括号不闭）退化为字面子串匹配：命中原名含该子串的
    // 自定义工具；不含则不命中。
    assert!(mk("edit(").matches("edit(v2)"));
    assert!(!mk("edit(").matches("edit"));
}

#[test]
fn alias_table_shape() {
    assert_eq!(cc_tool_alias("exec"), Some("Bash"));
    assert_eq!(cc_tool_alias("exec_async"), Some("Bash"));
    assert_eq!(cc_tool_alias("edit"), Some("Edit"));
    assert_eq!(cc_tool_alias("edit_file"), Some("Edit"));
    assert_eq!(cc_tool_alias("multiedit"), Some("MultiEdit"));
    assert_eq!(cc_tool_alias("write_file"), Some("Write"));
    assert_eq!(cc_tool_alias("read_file"), Some("Read"));
    assert_eq!(cc_tool_alias("grep"), Some("Grep"));
    assert_eq!(cc_tool_alias("spawn"), Some("Task"));
    assert_eq!(cc_tool_alias("web_fetch"), Some("WebFetch"));
    assert_eq!(cc_tool_alias("weather"), None);
}

#[test]
fn pre_tool_use_payload_has_cc_dialect_fields() {
    // 真 lint-on-edit 脚本依赖 tool_input.file_path + tool_name=Edit。
    let tmp = tempdir();
    let p = pre_tool_use_payload(
        &edit_call(r#"{"path":"src/main.rs","old_string":"a","new_string":"b"}"#),
        &tmp,
    );
    let v: serde_json::Value = serde_json::from_str(&p).unwrap();
    assert_eq!(v["hook_event_name"], "PreToolUse");
    assert_eq!(v["tool_name"], "Edit");
    assert_eq!(v["tool_input"]["file_path"], "src/main.rs");
    // 原字段保留。
    assert_eq!(v["tool_input"]["old_string"], "a");
    assert!(v["session_id"].is_string());
    assert_eq!(v["transcript_path"], "");
}

#[test]
fn build_event_payload_common_fields() {
    let tmp = tempdir();
    let p = build_event_payload(
        "Stop",
        "sess-1",
        &tmp,
        serde_json::json!({"stop_hook_active": true}),
    );
    let v: serde_json::Value = serde_json::from_str(&p).unwrap();
    assert_eq!(v["session_id"], "sess-1");
    assert_eq!(v["hook_event_name"], "Stop");
    assert_eq!(v["stop_hook_active"], true);
    assert_eq!(v["cwd"], tmp.to_string_lossy().to_string());
}

#[test]
fn script_outcome_exit_semantics_pure() {
    let ok = ScriptOutcome {
        code: Some(0),
        stdout: String::new(),
        stderr: String::new(),
        timed_out: false,
    };
    assert!(!ok.is_blocking_exit());
    assert!(ok.json_block_reason().is_none());

    let blocked = ScriptOutcome {
        code: Some(2),
        stdout: String::new(),
        stderr: "lint failed".into(),
        timed_out: false,
    };
    assert!(blocked.is_blocking_exit());
    assert_eq!(blocked.block_text(), "lint failed");

    // exit 0 + JSON decision。
    let json_block = ScriptOutcome {
        code: Some(0),
        stdout: "{\"decision\":\"block\",\"reason\":\"bad\"}".into(),
        stderr: String::new(),
        timed_out: false,
    };
    assert_eq!(json_block.json_block_reason().as_deref(), Some("bad"));
    // stderr 空时回落 stdout。
    assert_eq!(
        json_block.block_text(),
        "{\"decision\":\"block\",\"reason\":\"bad\"}"
    );

    // 超时 / 其他退出码 = 非阻断。
    let to = ScriptOutcome {
        code: None,
        stdout: String::new(),
        stderr: "hook timed out".into(),
        timed_out: true,
    };
    assert!(!to.is_blocking_exit());
}

// ---------------------------------------------------------------------------
// 桥 + 真子进程（方言脚本执行协议）
// ---------------------------------------------------------------------------

fn bridge_with(json: &str, project_dir: &std::path::Path) -> CcHookBridge {
    CcHookBridge::from_json(json, project_dir.to_path_buf()).expect("bridge")
}

#[tokio::test]
async fn pre_tool_use_exit_2_blocks_with_stderr() {
    let tmp = tempdir();
    let b = bridge_with(
        &hooks_doc(
            "PreToolUse",
            Some("Edit"),
            &block_cmd("lint failed: trailing whitespace"),
            None,
        ),
        &tmp,
    );
    let d = b.pre_tool_use(&edit_call("{}")).await;
    match d {
        crate::hooks::HookDecision::Block { reason } => {
            assert!(reason.contains("lint failed"), "reason={reason}");
        }
        other => panic!("expected Block, got {other:?}"),
    }
}

#[tokio::test]
async fn pre_tool_use_exit_0_allows() {
    let tmp = tempdir();
    let b = bridge_with(
        &hooks_doc("PreToolUse", Some("Edit"), allow_cmd(), None),
        &tmp,
    );
    assert_eq!(
        b.pre_tool_use(&edit_call("{}")).await,
        crate::hooks::HookDecision::Allow
    );
}

#[tokio::test]
async fn pre_tool_use_json_decision_blocks() {
    let tmp = tempdir();
    let b = bridge_with(
        &hooks_doc("PreToolUse", None, &json_block_cmd("lint fail"), None),
        &tmp,
    );
    match b.pre_tool_use(&edit_call("{}")).await {
        crate::hooks::HookDecision::Block { reason } => {
            assert!(reason.contains("lint fail"), "reason={reason}");
        }
        other => panic!("expected Block, got {other:?}"),
    }
}

#[tokio::test]
async fn pre_tool_use_timeout_is_non_blocking() {
    let tmp = tempdir();
    let b = bridge_with(&hooks_doc("PreToolUse", None, &slow_cmd(), Some(1)), &tmp);
    // 超时（1s）→ 非阻断 → 放行。
    assert_eq!(
        b.pre_tool_use(&edit_call("{}")).await,
        crate::hooks::HookDecision::Allow
    );
}

#[tokio::test]
async fn pre_tool_use_non_matching_tool_skips_script() {
    let tmp = tempdir();
    // matcher 只挂 Write；edit 不命中 → 脚本不该跑（block 脚本存在也放行）。
    let b = bridge_with(
        &hooks_doc(
            "PreToolUse",
            Some("Write"),
            &block_cmd("must not fire"),
            None,
        ),
        &tmp,
    );
    assert_eq!(
        b.pre_tool_use(&edit_call("{}")).await,
        crate::hooks::HookDecision::Allow
    );
}

#[tokio::test]
async fn post_tool_use_exit_2_appends_note() {
    let tmp = tempdir();
    let b = bridge_with(
        &hooks_doc(
            "PostToolUse",
            Some("Edit"),
            &block_cmd("post-hint: run fmt"),
            None,
        ),
        &tmp,
    );
    match b.post_tool_use(&edit_call("{}"), "ok").await {
        crate::hooks::PostHookAction::Replace(r) => {
            assert!(r.starts_with("ok"), "original kept: {r}");
            assert!(r.contains("[hook]"), "note tagged: {r}");
            assert!(r.contains("post-hint"), "note body: {r}");
        }
        other => panic!("expected Replace, got {other:?}"),
    }
}

#[tokio::test]
async fn user_prompt_block_and_session_start_fires_once() {
    let tmp = tempdir();
    let start_marker = tmp.join("start.txt");
    let prompt_marker = tmp.join("prompt.txt");
    // 双事件文档（json! 转义路径反斜杠）。
    let doc = serde_json::json!({
        "hooks": {
            "SessionStart": [{ "hooks": [{ "command": append_cmd(&start_marker, "started") }] }],
            "UserPromptSubmit": [{ "hooks": [{ "command": block_cmd("no off-topic prompts") }] }],
        }
    });
    let _ = prompt_marker; // 计数对照位（本测试未挂 prompt 计数脚本）
    let b = bridge_with(&doc.to_string(), &tmp);
    let mk_prompt = || HookPrompt {
        session_key: "sess-1".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        prompt: "hello".to_string(),
    };
    // 第一条 prompt：SessionStart（写 marker）+ UserPromptSubmit（拦）。
    match b.on_user_prompt(&mk_prompt()).await {
        crate::hooks::PromptDecision::Block { reason } => {
            assert!(reason.contains("off-topic"), "reason={reason}");
        }
        other => panic!("expected Block, got {other:?}"),
    }
    // 第二条：SessionStart 不再跑（marker 仍 1 行）。
    assert!(matches!(
        b.on_user_prompt(&mk_prompt()).await,
        crate::hooks::PromptDecision::Block { .. }
    ));
    assert_eq!(marker_lines(&start_marker), 1, "SessionStart fires once");
    assert_eq!(
        marker_lines(&prompt_marker),
        0,
        "no prompt marker configured"
    );
}

#[tokio::test]
async fn stop_block_continue_then_flag_allows_and_resets() {
    let tmp = tempdir();
    let flag = tmp.join("flag.txt");
    let b = bridge_with(
        &hooks_doc("Stop", None, &stop_two_phase_cmd(&flag), None),
        &tmp,
    );
    let mk_end = |active: bool| HookTurnEnd {
        session_key: "sess-1".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        final_content: "done".to_string(),
        stop_hook_active: active,
    };
    // 第一次：无 flag → 拒停（feedback 带 stderr 文案）。
    match b.on_turn_end(&mk_end(false)).await {
        crate::hooks::TurnEndDecision::Continue { feedback } => {
            assert!(feedback.contains("more work"), "feedback={feedback}");
        }
        other => panic!("expected Continue, got {other:?}"),
    }
    assert!(
        b.stop_hook_active_for("sess-1"),
        "second stop sees active=true"
    );
    // 落 flag → 下次放行 + 计数复位。
    std::fs::write(&flag, b"x").unwrap();
    assert_eq!(
        b.on_turn_end(&mk_end(true)).await,
        crate::hooks::TurnEndDecision::Stop
    );
    assert!(!b.stop_hook_active_for("sess-1"), "reset on accepted stop");
}

// ---------------------------------------------------------------------------
// AgentLoop 集成（我方会话真路径）
// ---------------------------------------------------------------------------

/// 记录型 provider（同 hooks/tests.rs 的共享态句柄模式）。
#[derive(Clone)]
struct Recorder(Arc<RecorderState>);

struct RecorderState {
    calls: std::sync::Mutex<Vec<Vec<LlmMessage>>>,
    script: std::sync::Mutex<Vec<LlmResponse>>,
}

struct RecordingProvider {
    state: Arc<RecorderState>,
}

fn recording_provider(script: Vec<LlmResponse>) -> (Box<RecordingProvider>, Recorder) {
    let state = Arc::new(RecorderState {
        calls: std::sync::Mutex::new(Vec::new()),
        script: std::sync::Mutex::new(script),
    });
    (
        Box::new(RecordingProvider {
            state: state.clone(),
        }),
        Recorder(state),
    )
}

impl Recorder {
    fn calls(&self) -> std::sync::MutexGuard<'_, Vec<Vec<LlmMessage>>> {
        self.0.calls.lock().unwrap()
    }
}

#[async_trait]
impl LlmProvider for RecordingProvider {
    async fn chat(
        &self,
        _model: &str,
        messages: Vec<LlmMessage>,
        _options: Option<ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.state.calls.lock().unwrap().push(messages);
        let mut script = self.state.script.lock().unwrap();
        Ok(if script.is_empty() {
            scripted_resp("script-exhausted")
        } else {
            script.remove(0)
        })
    }
}

fn scripted_resp(content: &str) -> LlmResponse {
    LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: content.to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }
}

struct MarkerTool;

#[async_trait]
impl Tool for MarkerTool {
    async fn execute(&self, _args: &str, _ctx: &RequestContext) -> Result<String, String> {
        Ok("tool-ok".to_string())
    }
}

fn test_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec!["marker".to_string()],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn test_context() -> RequestContext {
    RequestContext::new("web", "chat1", "user1", "session1")
}

fn first_done(events: &[crate::types::AgentEvent]) -> String {
    events
        .iter()
        .find_map(|e| match e {
            crate::types::AgentEvent::Done(msg) => Some(msg.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// 验收（原文「现有 hook 脚本在我方会话真实触发」）：**真·方言形态**
/// lint-on-edit 脚本——磁盘上的 python 脚本文件 + hooks.json 按路径引用 +
/// 脚本自己读 stdin JSON、取 `tool_input.file_path`（依赖我们的别名增补）、
/// 对受保护文件 exit 2 + stderr。放行文件 exit 0。与现有生态脚本同形，
/// 不是合成 echo 单行。python 缺席的环境跳过（早退 + 输出说明）。
#[tokio::test]
async fn loop_integration_real_lint_script_blocks_protected_file() {
    let py = if cfg!(windows) { "python" } else { "python3" };
    if std::process::Command::new(py)
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipping: {py} not available on this machine");
        return;
    }
    let tmp = tempdir();
    // 真 lint 脚本：读 stdin JSON（方言协议），lint 规则 = bad.rs 受保护。
    let script = tmp.join("cc_lint.py");
    std::fs::write(
        &script,
        r#"import json, sys
d = json.load(sys.stdin)
fp = d.get("tool_input", {}).get("file_path", "")
if fp.endswith("bad.rs"):
    print("lint error: bad.rs is protected (edit denied)", file=sys.stderr)
    sys.exit(2)
sys.exit(0)
"#,
    )
    .unwrap();
    // BUG-20261223-023：脚本路径只嵌文件名——hook 脚本 cwd = project_dir
    // （= tmp，脚本落点同位）；绝对路径在带空格 TEMP 下被 cmd 按空格撕成
    // 两个 argv（interpreter 拿到断头路径）。
    let cmd = format!("{py} cc_lint.py");
    let bridge = Arc::new(
        CcHookBridge::from_json(
            &hooks_doc("PreToolUse", Some("Edit"), &cmd, Some(30)),
            tmp.clone(),
        )
        .expect("bridge"),
    );
    let mut lp = AgentLoop::new(Box::new(NoopProvider2), test_config());
    lp.register_tool("edit".to_string(), Box::new(MarkerTool));
    bridge.register(&lp);

    let call = |file: &str| ToolCallInfo {
        id: format!("call-{file}"),
        name: "edit".to_string(),
        arguments: format!(r#"{{"path":"{file}"}}"#),
    };
    // 放行文件：脚本 exit 0 → 工具真执行，返回工具本体结果。
    let ok = lp
        .handle_tool_call(&call("src/good.rs"), &test_context())
        .await;
    assert_eq!(ok, "tool-ok", "allowed edit must run the tool body");
    // 受保护文件：脚本 exit 2 + stderr → 拦停，工具不执行。
    let blocked = lp
        .handle_tool_call(&call("src/bad.rs"), &test_context())
        .await;
    assert!(blocked.contains("⛔ HOOK BLOCKED"), "blocked={blocked}");
    assert!(blocked.contains("bad.rs is protected"), "blocked={blocked}");
}

/// 验收主路径：方言格式 PreToolUse 脚本经 AgentLoop 真 dispatch 拦下工具。
#[tokio::test]
async fn loop_integration_pre_tool_use_blocks_dispatch() {
    let tmp = tempdir();
    let bridge = Arc::new(
        CcHookBridge::from_json(
            &hooks_doc(
                "PreToolUse",
                Some("Edit"),
                &block_cmd("lint failed: fix it"),
                None,
            ),
            tmp.clone(),
        )
        .expect("bridge"),
    );
    let mut lp = AgentLoop::new(Box::new(NoopProvider2), test_config());
    lp.register_tool("edit".to_string(), Box::new(MarkerTool));
    bridge.register(&lp);

    let result = lp
        .handle_tool_call(
            &ToolCallInfo {
                id: "c1".to_string(),
                name: "edit".to_string(),
                arguments: r#"{"path":"a.rs"}"#.to_string(),
            },
            &test_context(),
        )
        .await;
    assert!(result.contains("⛔ HOOK BLOCKED"), "result={result}");
    assert!(result.contains("lint failed"), "result={result}");
}

/// UserPromptSubmit exit 2 → prompt 被拦，LLM 从未被调。
#[tokio::test]
async fn loop_integration_prompt_block_aborts_before_llm() {
    let tmp = tempdir();
    let bridge = Arc::new(
        CcHookBridge::from_json(
            &hooks_doc(
                "UserPromptSubmit",
                None,
                &block_cmd("prompt denied by policy"),
                None,
            ),
            tmp,
        )
        .expect("bridge"),
    );
    let (provider, recorder) = recording_provider(vec![scripted_resp("never")]);
    let lp = AgentLoop::new(provider, test_config());
    bridge.register(&lp);

    let instance = AgentInstance::new(test_config());
    let events = lp.run(&instance, "do something bad", &test_context()).await;

    let done = first_done(&events);
    assert!(done.contains("⛔ HOOK BLOCKED"), "done={done}");
    assert!(done.contains("prompt denied"), "done={done}");
    assert!(recorder.calls().is_empty(), "LLM must not be called");
    // 拦下的 prompt 不进 history（方言语义：模型永远看不到）。
    let hist = instance.get_history();
    assert!(
        hist.iter().all(|m| !m.content.contains("do something bad")),
        "blocked prompt must not enter history"
    );
}

/// Stop exit 2 → 拒停：feedback 进 user 消息、模型再答一轮；**缺省预算
/// （键缺席 = 2 = 修复前硬编码常量行为，2026-11-23 二次拍板：兼容老版本）**
/// 耗尽后 fail-open 停在最后一个响应上。本测试不绑 config——它同时就是
/// 「缺省 = 旧版行为零漂移」的回归锁。
#[tokio::test]
async fn loop_integration_stop_block_forces_extra_rounds() {
    let tmp = tempdir();
    let bridge = Arc::new(
        CcHookBridge::from_json(
            &hooks_doc("Stop", None, &block_cmd("more work to do"), None),
            tmp,
        )
        .expect("bridge"),
    );
    // r1 → Stop 拒停 → r2 → Stop 拒停 → r3 → Stop 拒停但缺省预算（2）耗尽 →
    // fail-open 停在 r3。共 1 + 2 次 LLM 调用。
    // 终答形态（2026-12-24 续跑吞结论修复）：被拒停的 r1 / r2 是已验收
    // 正文——入列待终局统一合成，Done = `r1 SEP r2 SEP r3`（修复前只剩
    // r3：前两轮结论滞留模型历史、对人的面全缺）。SEP =
    // `held_text::HELD_SEGMENT_SEP`。
    let (provider, recorder) = recording_provider(vec![
        scripted_resp("r1"),
        scripted_resp("r2"),
        scripted_resp("r3"),
    ]);
    let lp = AgentLoop::new(provider, test_config());
    bridge.register(&lp);

    let instance = AgentInstance::new(test_config());
    let events = lp.run(&instance, "work", &test_context()).await;

    let sep = crate::held_text::HELD_SEGMENT_SEP;
    assert_eq!(
        first_done(&events),
        format!("r1{sep}r2{sep}r3"),
        "fail-open stops on last response; held rounds are delivered ahead of it"
    );
    let calls = recorder.calls();
    assert_eq!(
        calls.len(),
        3,
        "initial + budget-forced rounds (default cap=2 = legacy const), no more"
    );
    let second = &calls[1];
    assert!(
        second
            .iter()
            .any(|m| m.role == "user" && m.content.contains("more work to do")),
        "hook feedback must reach the model as a user message"
    );
}

/// **显式 `0` = 不限**（2026-11-23 拍板二次修订：opt-in 新特性，缺省仍是
/// 旧常量 2——见 forces_extra_rounds 回归锁）：Stop 钩子连续拒停多少次都
/// 续轮——此处拒停 3 次后放行，4 次调用全部发生（缺省帽 2 会在第 3 次
/// 拒停时 fail-open，3 次调用即收尾）。
#[tokio::test]
async fn loop_integration_stop_block_unlimited_opt_in() {
    // 无上限必须显式配置（`agents.turn_end_continues: 0` opt-in 哨兵）。
    // 世代快照读：绑定即发布，本次 run 全程见 cap=0=不限。
    let tmp = tempdir();
    let cfg_path = tmp.join("config.json");
    std::fs::write(&cfg_path, br#"{"agents": {"turn_end_continues": 0}}"#).expect("write cfg");
    struct BlockNTimes {
        n: std::sync::atomic::AtomicU32,
    }
    #[async_trait::async_trait]
    impl LifecycleHook for BlockNTimes {
        fn name(&self) -> String {
            "block-n-times".to_string()
        }
        async fn on_turn_end(&self, _e: &HookTurnEnd) -> crate::hooks::TurnEndDecision {
            let k = self.n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if k < 3 {
                crate::hooks::TurnEndDecision::Continue {
                    feedback: format!("keep going #{}", k + 1),
                }
            } else {
                crate::hooks::TurnEndDecision::Stop
            }
        }
    }

    // r1 拒停 → r2 拒停 → r3 拒停 → r4 放行（帽已过 3 次，Stop 生效）。
    // 终答形态（2026-12-24 续跑吞结论修复）：拒停三轮的已验收正文随 r4
    // 一并投递——Done = `r1 SEP r2 SEP r3 SEP r4`。
    let (provider, recorder) = recording_provider(vec![
        scripted_resp("r1"),
        scripted_resp("r2"),
        scripted_resp("r3"),
        scripted_resp("r4"),
    ]);
    let mut cfg = test_config();
    cfg.max_turns = 20; // 迭代闸兜底别抢在本测试语义前触发
    let lp = AgentLoop::new(provider, cfg);
    lp.set_config_path(cfg_path);
    lp.add_lifecycle_hook(Arc::new(BlockNTimes {
        n: std::sync::atomic::AtomicU32::new(0),
    }));

    let instance = AgentInstance::new(test_config());
    let events = lp.run(&instance, "work", &test_context()).await;

    let sep = crate::held_text::HELD_SEGMENT_SEP;
    assert_eq!(
        first_done(&events),
        format!("r1{sep}r2{sep}r3{sep}r4"),
        "opt-in unlimited honors every stop block until the hook allows; \
         held rounds are delivered ahead of the final one"
    );
    assert_eq!(
        recorder.calls().len(),
        4,
        "1 initial + 3 unlimited continues (default cap=2 would fail-open at 3 calls)"
    );
}

/// 永续循环 e2e（真 bus 链路）：Stop 提示词型钩子 → turn 完整收尾后注入
/// 提示词开新轮（inbox 排队 → drain 重注入 → 正常闸门）→ 新轮结束钩点再
/// 触发 → provider 在第 2 次调用时改写 hooks.json（模型「自删钩子」
/// 的自然刹车形态）→ 热更摘除 → 第 3 轮不再注入，循环收敛。
/// 断言：LLM 恰 2 次调用、第 2 次入参含注入的提示词原文。
///
/// 注意：reinject_tx 与泵入站是同一 mpsc，其存活让通道永不关闭——泵不靠
/// close 收口，测尾只 stop() 不 await runner（s9 同款纪律）。
#[tokio::test]
async fn loop_integration_prompt_hook_loops_until_hook_removed() {
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("ws");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();

    // 会话侧：s-looptest 的 Stop prompt 钩子（永续提示词；统一存储形态 =
    // hooks.json 的工具专属圈定组）。
    let seed_doc = serde_json::json!({
        "hooks": { "Stop": [ {
            "scope": { "sessions": ["s-looptest"] },
            "hooks": [ { "type": "prompt", "prompt": "继续检查代码是否正确，确认是否有问题" } ]
        } ] }
    });
    std::fs::write(cfg.join("hooks.json"), seed_doc.to_string()).expect("seed hooks.json");

    /// call 1 → "r1"；call ≥ 2 → 清空 hooks.json（模型自删钩子）→
    /// 返回对应轮次回复。记录每次 LLM 入参（共享句柄供测试断言）。
    struct SelfRemovingProvider {
        calls: std::sync::Arc<std::sync::Mutex<Vec<Vec<LlmMessage>>>>,
        config_dir: std::path::PathBuf,
    }
    #[async_trait]
    impl LlmProvider for SelfRemovingProvider {
        async fn chat(
            &self,
            _model: &str,
            messages: Vec<LlmMessage>,
            _options: Option<crate::types::ChatOptions>,
            _tools: Vec<crate::types::ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            let n = {
                let mut c = self.calls.lock().unwrap();
                c.push(messages);
                c.len()
            };
            if n >= 2 {
                // 模型「自删钩子」：hooks.json 清空 → 下轮 turn-end 热更摘除
                // 注入面（生产形态 = 删工具专属圈定组，测试等价简化为清表）。
                std::fs::write(self.config_dir.join(super::HOOKS_FILE), r#"{"hooks":{}}"#)
                    .expect("clear hooks.json");
            }
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: format!("r{n}"),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }
    let calls: std::sync::Arc<std::sync::Mutex<Vec<Vec<LlmMessage>>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider = SelfRemovingProvider {
        calls: calls.clone(),
        config_dir: cfg.clone(),
    };

    let bridge = CcHookBridge::load_from_dir(&cfg, proj);
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(8);
    let agent_loop = std::sync::Arc::new(AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        out_tx,
        crate::r#loop::ConcurrentMode::Queue,
        8,
        0,
    ));
    bridge.register(&agent_loop);
    // 重注入 = 泵入站通道本身（生产同形）。
    agent_loop.set_reinject_tx(in_tx.clone());
    tokio::spawn({
        let al = agent_loop.clone();
        async move {
            AgentLoop::run_bus_arc(al, in_rx).await;
        }
    });

    // 一条用户消息进闸 → turn 1（r1）→ 注入回灌 → turn 2（r2）→ 自删 → 收敛。
    let msg = nemesis_types::channel::InboundMessage::user_ingress(
        "web".to_string(),
        "user1".to_string(),
        "chat1".to_string(),
        "开始工作".to_string(),
    )
    .with_session_key("agent:main:session:s-looptest".to_string());
    in_tx.send(msg).await.unwrap();

    let mut got: Vec<String> = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        while let Ok(o) = out_rx.try_recv() {
            got.push(o.content);
        }
        if got.iter().any(|c| c.contains("r2")) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "injected round never completed: got={got:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // 收敛窗：钩子已删，第 3 轮不得出现（calls 停在 2）。
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let calls_snapshot = calls.lock().unwrap().clone();
    assert_eq!(
        calls_snapshot.len(),
        2,
        "hook removed → loop stops, no round 3"
    );
    assert!(
        calls_snapshot[0]
            .iter()
            .all(|m| !m.content.contains("继续检查代码")),
        "round 1 must be the original user message only"
    );
    assert!(
        calls_snapshot[1]
            .iter()
            .any(|m| m.role == "user" && m.content.contains("继续检查代码是否正确")),
        "injected prompt must reach the model as a user message"
    );

    // 泵停在 recv()（in_tx 克隆 = reinject_tx 使通道永不关闭）——stop() 后
    // 不 await runner（tokio::test 运行时销毁即回收挂起任务，s9 同款纪律）。
    agent_loop.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 刹车两态（PLAN 批次 2 承诺）：cancel 打断 / estop 冻结都走非 Accept 路径
// （recovery.rs select 打断臂 drop chat future → judge_final_answer 不执行
// → Stop 钩子不触发 → pending_prompt_inject 恒 None → 无注入，循环停）。
// ---------------------------------------------------------------------------

/// LLM 首呼挂起在长 sleep 上的 provider：call 1 睡 30s（模拟长 LLM 调用）；
/// call ≥ 2 立即返回 "r{n}"（刹车失效时才会出现，断言用 calls 长度抓）。
/// sleep 形态无需栅栏：future 被 cancel/estop 打断臂 drop 时 sleep 自取消；
/// 若刹车失效，测试的 10s 终局断言先于 30s sleep 到期失败（不会真等）。
struct BrakePromptProvider {
    calls: std::sync::Arc<std::sync::Mutex<Vec<Vec<LlmMessage>>>>,
}

#[async_trait]
impl LlmProvider for BrakePromptProvider {
    async fn chat(
        &self,
        _model: &str,
        messages: Vec<LlmMessage>,
        _options: Option<ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        let n = {
            let mut c = self.calls.lock().unwrap();
            c.push(messages);
            c.len()
        };
        if n == 1 {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: format!("r{n}"),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// 刹车态共用夹具：seed 永续提示词钩子（刹车失效时 turn 正常收尾就会注入
/// 开新轮）→ 装桥 → 泵链路起跑 → 送一条消息 → 等 LLM 首呼在飞。
/// 返回 (agent_loop, in_tx, out_rx, calls)。
#[allow(clippy::type_complexity)]
async fn brake_fixture(
    dir: &std::path::Path,
    sid: &str,
    estop: Option<Arc<crate::estop::EstopState>>,
) -> (
    Arc<AgentLoop>,
    tokio::sync::mpsc::Sender<nemesis_types::channel::InboundMessage>,
    tokio::sync::mpsc::Receiver<nemesis_types::channel::OutboundMessage>,
    std::sync::Arc<std::sync::Mutex<Vec<Vec<LlmMessage>>>>,
) {
    let cfg = dir.join("config");
    let proj = dir.join("ws");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();

    let seed_doc = serde_json::json!({
        "hooks": { "Stop": [ {
            "scope": { "sessions": [sid] },
            "hooks": [ { "type": "prompt", "prompt": "继续检查代码是否正确，确认是否有问题" } ]
        } ] }
    });
    std::fs::write(cfg.join("hooks.json"), seed_doc.to_string()).expect("seed hooks.json");

    let calls: std::sync::Arc<std::sync::Mutex<Vec<Vec<LlmMessage>>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let provider = BrakePromptProvider {
        calls: calls.clone(),
    };

    let bridge = CcHookBridge::load_from_dir(&cfg, proj);
    let (out_tx, out_rx) = tokio::sync::mpsc::channel(16);
    let (in_tx, in_rx) = tokio::sync::mpsc::channel(8);
    let agent_loop = Arc::new(AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        out_tx,
        crate::r#loop::ConcurrentMode::Queue,
        8,
        0,
    ));
    bridge.register(&agent_loop);
    agent_loop.set_reinject_tx(in_tx.clone());
    if let Some(estop) = estop {
        // 先接线后起泵：recovery select 的 estop 臂要 subscribe() 到已接线
        // 状态（None 时该臂永不 resolve）。
        agent_loop.set_estop(estop);
    }
    tokio::spawn({
        let al = agent_loop.clone();
        async move {
            AgentLoop::run_bus_arc(al, in_rx).await;
        }
    });

    let msg = nemesis_types::channel::InboundMessage::user_ingress(
        "web".to_string(),
        "user1".to_string(),
        "chat1".to_string(),
        "开始工作".to_string(),
    )
    .with_session_key(format!("agent:main:session:{sid}"));
    in_tx.send(msg).await.unwrap();

    // 等 LLM 首呼在飞。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while calls.lock().unwrap().is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "first LLM call never started"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    (agent_loop, in_tx, out_rx, calls)
}

/// 刹车一：cancel 打断 turn → 非 Accept 路径 → Stop 钩子不触发 → 不注入
/// 开新轮。首呼在飞时 cancel_session 命中在飞令牌 → recovery select 打断臂
/// drop chat future → 终局「已取消」；此后恰 1 次调用（循环停）。
#[tokio::test]
async fn loop_integration_cancel_breaks_turn_prompt_hook_not_injected() {
    let dir = tempdir();
    let (agent_loop, _in_tx, mut out_rx, calls) = brake_fixture(&dir, "s-brake", None).await;

    // cancel 打断（返回 true = 首呼在飞、令牌在册命中）。
    assert!(
        agent_loop.cancel_session("agent:main:session:s-brake"),
        "首呼在飞时应命中会话取消令牌"
    );
    // 打断唤醒 select（cancel 臂是唯一就绪分支——挂起的 chat future 不可能
    // 先就绪）；让泵跑完终局再进断言。
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    // 终局事件 = 「已取消」（CANCEL_DONE_MSG 单一真相源），不是 r1。
    let mut done_seen = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !done_seen {
        while let Ok(o) = out_rx.try_recv() {
            if o.content.contains("已取消") {
                done_seen = true;
            }
        }
        if done_seen {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "cancel Done event never arrived"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // 收敛窗：非 Accept 路径 → Stop 钩子不触发 → 无注入 → 恰 1 次调用。
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let calls_snapshot = calls.lock().unwrap().clone();
    assert_eq!(
        calls_snapshot.len(),
        1,
        "cancel 必须打断 turn 且不注入开新轮（循环停）"
    );
    assert!(
        !calls_snapshot[0]
            .iter()
            .any(|m| m.content.contains("继续检查代码")),
        "取消打断后注入提示词不得到达模型"
    );

    // 泵收口纪律：stop() 后不 await runner（见永续循环 e2e 注记）。
    agent_loop.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

/// 刹车二：estop 冻结 → LLM 调用被 select 打断臂中断 → 非 Accept 路径 →
/// Stop 钩子不触发 → 不注入开新轮；冻结期间追加消息也不烧 LLM 轮
///（estop 早期闸兜底——「注入即使发出也过不去」的那道门）。
#[tokio::test]
async fn loop_integration_estop_freezes_turn_prompt_hook_not_injected() {
    let dir = tempdir();
    let estop = Arc::new(crate::estop::EstopState::new());
    let (agent_loop, in_tx, mut out_rx, calls) =
        brake_fixture(&dir, "s-brake2", Some(estop.clone())).await;

    // 急停打断（首呼在飞时触发）。
    estop.trigger();
    assert!(estop.is_engaged());
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }

    // 终局事件 = 急停文案（ESTOP_DONE_MSG），不是 r1。
    let mut done_seen = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !done_seen {
        while let Ok(o) = out_rx.try_recv() {
            if o.content.contains("急停") {
                done_seen = true;
            }
        }
        if done_seen {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "estop Done event never arrived"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // 冻结期间追加消息：不开新 LLM 轮（pump 链 estop 闸兜底；注入即使
    // 发出也过不去同款门）。
    let msg2 = nemesis_types::channel::InboundMessage::user_ingress(
        "web".to_string(),
        "user1".to_string(),
        "chat1".to_string(),
        "冻结期间的追加消息".to_string(),
    )
    .with_session_key("agent:main:session:s-brake2".to_string());
    in_tx.send(msg2).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    // 排干追加消息可能产生的急停回执，防 16 槽出站通道积压。
    while out_rx.try_recv().is_ok() {}

    let calls_snapshot = calls.lock().unwrap().clone();
    assert_eq!(
        calls_snapshot.len(),
        1,
        "estop 冻结：不注入开新轮，追加消息也不烧 LLM 轮"
    );
    assert!(
        !calls_snapshot[0]
            .iter()
            .any(|m| m.content.contains("继续检查代码")),
        "急停打断后注入提示词不得到达模型"
    );
    assert!(estop.is_engaged(), "冻结态不得被泵自动解除");

    agent_loop.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

// handle_tool_call 集成需要一个 provider（AgentLoop 构造要求），但不会被调。
struct NoopProvider2;

#[async_trait]
impl LlmProvider for NoopProvider2 {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Err("NoopProvider2 must not be called".to_string())
    }
}

// ---------------------------------------------------------------------------
// 分支补漏（enrich 边角 / payload 合并 / 纯函数回落 / load_from_dir /
// trait name / payload_json_event）
// ---------------------------------------------------------------------------

/// enrich_tool_input：非对象 args（数组/垃圾串）→ 空对象；无 path 类键的
/// args → 不造 file_path。
#[test]
fn enrich_tool_input_non_object_and_pathless() {
    let cwd = std::path::Path::new("/w");

    let p1 = pre_tool_use_payload(&edit_call("[1,2,3]"), cwd);
    let v1: serde_json::Value = serde_json::from_str(&p1).unwrap();
    assert!(v1["tool_input"].is_object(), "non-object becomes object");
    assert_eq!(v1["tool_input"].as_object().unwrap().len(), 0);

    let p2 = pre_tool_use_payload(&edit_call("not json at all"), cwd);
    let v2: serde_json::Value = serde_json::from_str(&p2).unwrap();
    assert!(v2["tool_input"].is_object());

    let p3 = pre_tool_use_payload(&edit_call("{\"query\":\"x\"}"), cwd);
    let v3: serde_json::Value = serde_json::from_str(&p3).unwrap();
    assert_eq!(v3["tool_input"]["query"].as_str(), Some("x"));
    assert!(
        v3["tool_input"].get("file_path").is_none(),
        "no path/file keys -> no file_path alias"
    );

    // 原字段保留 + 别名补齐：path 存在时 file_path 指向同一值。
    let p4 = pre_tool_use_payload(&edit_call("{\"path\":\"a.txt\"}"), cwd);
    let v4: serde_json::Value = serde_json::from_str(&p4).unwrap();
    assert_eq!(v4["tool_input"]["path"].as_str(), Some("a.txt"));
    assert_eq!(v4["tool_input"]["file_path"].as_str(), Some("a.txt"));
    // edit 的方言别名。
    assert_eq!(v4["tool_name"].as_str(), Some("Edit"));
}

/// build_event_payload：对象 extra 合入公共字段；非对象 extra 忽略。
#[test]
fn build_event_payload_merges_object_extra() {
    let cwd = std::path::Path::new("/proj");
    let p = build_event_payload(
        "Stop",
        "sk1",
        cwd,
        serde_json::json!({"stop_hook_active": true}),
    );
    let v: serde_json::Value = serde_json::from_str(&p).unwrap();
    assert_eq!(v["session_id"].as_str(), Some("sk1"));
    assert_eq!(v["hook_event_name"].as_str(), Some("Stop"));
    assert_eq!(v["stop_hook_active"].as_bool(), Some(true));

    // 非 object extra（数字）：if-let 不命中，只剩公共字段。
    let p2 = build_event_payload("Stop", "sk1", cwd, serde_json::json!(42));
    let v2: serde_json::Value = serde_json::from_str(&p2).unwrap();
    assert_eq!(v2["session_id"].as_str(), Some("sk1"));
    assert_eq!(v2.as_object().unwrap().len(), 4, "common fields only");
}

/// json_block_reason 的回落支：decision!=block → None；stdout 非法 JSON →
/// None；decision=block 无 reason → 占位文案；非 0 退出码 → None。
#[test]
fn json_block_reason_non_block_and_fallbacks() {
    let mk = |code: Option<i32>, stdout: &str| ScriptOutcome {
        code,
        stdout: stdout.to_string(),
        stderr: String::new(),
        timed_out: false,
    };
    assert!(
        mk(Some(0), "{\"decision\":\"approve\"}")
            .json_block_reason()
            .is_none()
    );
    assert!(mk(Some(0), "not json").json_block_reason().is_none());
    assert_eq!(
        mk(Some(0), "{\"decision\":\"block\"}")
            .json_block_reason()
            .as_deref(),
        Some("blocked by hook (no reason given)")
    );
    assert!(
        mk(Some(1), "{\"decision\":\"block\"}")
            .json_block_reason()
            .is_none()
    );
}

/// block_text：stderr 空 → stdout；两者皆空 → 占位。
#[test]
fn block_text_fallback_to_stdout_then_placeholder() {
    let stdout_only = ScriptOutcome {
        code: Some(2),
        stdout: "take the stdout".into(),
        stderr: String::new(),
        timed_out: false,
    };
    assert_eq!(stdout_only.block_text(), "take the stdout");

    let silent = ScriptOutcome {
        code: Some(2),
        stdout: String::new(),
        stderr: String::new(),
        timed_out: false,
    };
    assert_eq!(silent.block_text(), "blocked by hook (no output)");

    let whitespace = ScriptOutcome {
        code: Some(2),
        stdout: "   ".into(),
        stderr: "  ".into(),
        timed_out: false,
    };
    assert_eq!(whitespace.block_text(), "blocked by hook (no output)");
}

/// load_from_dir 四形态（2026-11-20 即刻生效语义——**恒建桥**）：缺文件
/// = 待命桥（空快照）；空 events = 空快照桥；有效 = 装载；解析失败 =
/// 待命桥（fail-open，坏文记账）。
#[test]
fn load_from_dir_branches() {
    let cfg = tempdir();
    let proj = tempdir();

    // (a) config 目录无 hooks.json → 待命桥（空快照 + 热更闸在场）。
    let a = CcHookBridge::load_from_dir(&cfg, proj.clone());
    assert_eq!(a.current_events().total_scripts(), 0, "缺文件 = 空快照");
    assert!(a.hooks_path.is_some(), "热更闸在场（hooks_path 记账）");
    assert!(
        a.seen_raw.lock().unwrap().is_none(),
        "缺文件 seen_raw=None（文件首次落盘即被内容比对捡到）"
    );

    // (b) 有文件但零脚本 → 空快照桥（info，非 None）。
    std::fs::write(cfg.join("hooks.json"), "{\"hooks\":{}}").unwrap();
    let b0 = CcHookBridge::load_from_dir(&cfg, proj.clone());
    assert_eq!(b0.current_events().total_scripts(), 0);

    // (c) 有效文档 → 装载 1 脚本。
    std::fs::write(
        cfg.join("hooks.json"),
        hooks_doc("PreToolUse", Some("Edit"), "exit 0", None),
    )
    .unwrap();
    let b = CcHookBridge::load_from_dir(&cfg, proj.clone());
    assert_eq!(
        b.events.read().unwrap().script_counts(),
        [
            ("PreToolUse", 1),
            ("PostToolUse", 0),
            ("PostToolUseFailure", 0),
            ("SessionStart", 0),
            ("UserPromptSubmit", 0),
            ("Stop", 0),
            ("SessionEnd", 0),
            ("PreCompact", 0),
            ("PostCompact", 0),
            ("SubagentStart", 0),
            ("SubagentStop", 0),
            ("Notification", 0),
        ]
    );

    // (d) 垃圾 JSON → 待命桥（fail-open：空快照 + 坏文记账）。
    std::fs::write(cfg.join("hooks.json"), "{not json").unwrap();
    let d = CcHookBridge::load_from_dir(&cfg, proj.clone());
    assert_eq!(d.current_events().total_scripts(), 0, "坏文件 = 空快照");
    assert!(
        d.seen_raw.lock().unwrap().is_some(),
        "坏文记账（同版只 warn 一次）"
    );

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&proj);
}

/// payload_json_event：合法 payload 抠事件名；垃圾串给空。
#[test]
fn payload_json_event_extracts_and_tolerates_garbage() {
    let p = build_event_payload(
        "PostToolUse",
        "sk",
        std::path::Path::new("/p"),
        serde_json::json!({"tool_name": "Write"}),
    );
    assert_eq!(super::payload_json_event(&p), "PostToolUse");
    assert_eq!(super::payload_json_event("garbage"), "");
    assert_eq!(super::payload_json_event("{}"), "");
}

/// 两个 trait 的 name() 都报 "cc-hooks"。
#[test]
fn bridge_trait_names() {
    let tmp = tempdir();
    let b = bridge_with(&hooks_doc("Stop", None, "exit 0", None), &tmp);
    assert_eq!(ToolHook::name(&b), "cc-hooks");
    assert_eq!(LifecycleHook::name(&b), "cc-hooks");
    let _ = std::fs::remove_dir_all(&tmp);
}

/// stop_hook_active_for 访问器：未见过 → false；计数 >0 → true。
#[test]
fn stop_hook_active_for_accessor() {
    let tmp = tempdir();
    let b = bridge_with(&hooks_doc("Stop", None, "exit 0", None), &tmp);
    assert!(!b.stop_hook_active_for("never-seen"));
    b.stop_blocks.lock().unwrap().insert("k".to_string(), 2);
    assert!(b.stop_hook_active_for("k"));
    b.stop_blocks.lock().unwrap().insert("zero".to_string(), 0);
    assert!(!b.stop_hook_active_for("zero"));
    let _ = std::fs::remove_dir_all(&tmp);
}

// ---------------------------------------------------------------------------
// 三段化扩展事件：PostToolUseFailure / SessionEnd / PreCompact /
// PostCompact —— 真子进程执行 + 观察型语义（exit 2/其他都不阻断）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn session_end_hook_runs_script_and_is_observational() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config");
    let proj = dir.path().join("workspace");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    // 脚本：写 marker 到 workspace（cwd）——观察型（exit 0）。
    let script = "echo fired > session_end_marker.txt";
    std::fs::write(
        cfg.join("hooks.json"),
        hooks_doc("SessionEnd", None, script, None),
    )
    .unwrap();
    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());

    bridge.on_session_end("sess-1", "expired").await;

    let marker = proj.join("session_end_marker.txt");
    assert!(
        marker.exists(),
        "SessionEnd 脚本应已执行: {}",
        marker.display()
    );
    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&proj);
}

#[tokio::test]
async fn pre_compact_and_post_compact_hooks_both_fire() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config");
    let proj = dir.path().join("workspace");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    let pre_marker = proj.join("pre_compact_fired.txt");
    let post_marker = proj.join("post_compact_fired.txt");
    // 两个事件各一条脚本（exit 2 也应不阻断压缩——观察型语义验证）。
    std::fs::write(
        cfg.join("hooks.json"),
        serde_json::json!({
            "hooks": {
                "PreCompact": [{ "hooks": [
                    { "type": "command", "command": "echo pre > pre_compact_fired.txt" }
                ]}],
                "PostCompact": [{ "hooks": [
                    { "type": "command", "command": "echo post > post_compact_fired.txt" }
                ]}]
            }
        })
        .to_string(),
    )
    .unwrap();
    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());

    bridge
        .run_compact_hooks("auto", "pre", "agent:main:session:s1")
        .await;
    assert!(pre_marker.exists(), "PreCompact 脚本应已执行");
    // exit 2 的 PreCompact 不阻断（继续 post 也能触发）。
    let bridge2 = CcHookBridge::load_from_dir(&cfg, proj.clone());
    bridge2
        .run_compact_hooks("auto", "post", "agent:main:session:s1")
        .await;
    assert!(post_marker.exists(), "PostCompact 脚本应已执行");
    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&proj);
}

#[tokio::test]
async fn post_tool_use_failure_hook_runs_script() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config");
    let proj = dir.path().join("workspace");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    let script = "echo failure-marker > failure_marker.txt";
    std::fs::write(
        cfg.join("hooks.json"),
        hooks_doc("PostToolUseFailure", None, script, None),
    )
    .unwrap();
    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());

    let call = HookToolCall {
        name: "read_file".into(),
        arguments: "{}".into(),
        channel: "web".into(),
        chat_id: "c1".into(),
        session_key: "agent:main:session:s9".into(),
        dispatch_started: None,
        call_id: None,
    };
    // 走 ToolHook::post_tool_use_failure（生产 Err 分支的入口）。
    use crate::hooks::ToolHook as _;
    let _ = bridge.post_tool_use_failure(&call, "boom").await;

    let marker = proj.join("failure_marker.txt");
    assert!(marker.exists(), "PostToolUseFailure 脚本应已执行");
    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&proj);
}

#[test]
fn migrate_legacy_home_hooks_config_copies_once() {
    // legacy <home>/config/hooks.json 存在且新位缺失 → copy-once（legacy 保留）。
    let dir = tempfile::tempdir().unwrap();
    let home_cfg = dir.path().join("home").join("config");
    let ws_cfg = dir.path().join("workspace").join("config");
    std::fs::create_dir_all(&home_cfg).unwrap();
    let legacy = home_cfg.join("hooks.json");
    std::fs::write(&legacy, r#"{ "hooks": { "Stop": [] } }"#).unwrap();

    let target = ws_cfg.join("hooks.json");
    assert!(!target.exists());
    migrate_legacy_home_hooks_config(&home_cfg, &ws_cfg);
    assert!(
        target.exists(),
        "copy-once: legacy content lands at new location"
    );
    assert!(legacy.exists(), "copy-once: legacy file KEPT as backup");

    // 幂等：重复迁移不动已存在的新位。
    std::fs::write(&legacy, r#"{ "hooks": { "Stop": [] }, "x": 1 }"#).unwrap();
    migrate_legacy_home_hooks_config(&home_cfg, &ws_cfg);
    let content = std::fs::read_to_string(&target).unwrap();
    assert!(!content.contains("\"x\""), "existing target must win");
}

#[test]
fn migrate_is_noop_without_legacy_or_with_existing_target() {
    let dir = tempfile::tempdir().unwrap();
    let home_cfg = dir.path().join("home").join("config");
    let ws_cfg = dir.path().join("workspace").join("config");

    // 无 legacy → no-op（不创建空文件）。
    migrate_legacy_home_hooks_config(&home_cfg, &ws_cfg);
    assert!(!ws_cfg.join("hooks.json").exists());

    // legacy 存在但新位已存在 → 新位获胜，legacy 保留。
    std::fs::create_dir_all(&home_cfg).unwrap();
    std::fs::write(home_cfg.join("hooks.json"), r#"{ "old": true }"#).unwrap();
    std::fs::create_dir_all(&ws_cfg).unwrap();
    std::fs::write(ws_cfg.join("hooks.json"), r#"{ "new": true }"#).unwrap();
    migrate_legacy_home_hooks_config(&home_cfg, &ws_cfg);
    let content = std::fs::read_to_string(ws_cfg.join("hooks.json")).unwrap();
    assert!(
        content.contains("new"),
        "existing target must win: {content}"
    );
}

// ---------------------------------------------------------------------------
// 热更五态（hooks）：盘上桥分发入口惰性内容检查
// （mtime 等值判定收编为内容比对——测试不再 sleep 强推
// mtime 赌粒度，同刻改写由钉 mtime 回归测试确定性覆盖）
// ---------------------------------------------------------------------------

/// 覆写 hooks.json（内容比对不赌时钟，无需 sleep 强推 mtime）。
fn rewrite_hooks(cfg: &std::path::Path, doc: &str) {
    std::fs::write(cfg.join("hooks.json"), doc).unwrap();
}

fn block_reason(d: crate::hooks::HookDecision) -> String {
    match d {
        crate::hooks::HookDecision::Block { reason } => reason,
        other => panic!("expected Block, got {other:?}"),
    }
}

/// 五态走查（真子进程）：无变化不重载 / 变化换装生效 / 坏文件保旧 /
/// 清空生效为空 / 文件消失同清空。版本号（v1/v2/v3）用阻断文案区分。
#[tokio::test]
async fn hot_reload_five_states() {
    let cfg = tempdir();
    let proj = tempdir();
    rewrite_hooks(
        &cfg,
        &hooks_doc("PreToolUse", Some("Edit"), &block_cmd("v1"), None),
    );
    let b = CcHookBridge::load_from_dir(&cfg, proj.clone());
    let seen = || b.seen_raw.lock().unwrap().clone();
    let file_text = || std::fs::read_to_string(cfg.join("hooks.json")).ok();

    // ① 无变化不重载：文件未动，seen_raw 与盘上文本一致（检查直通），
    //    行为持续 = 旧配置顶住。
    assert_eq!(seen(), file_text());
    assert!(block_reason(b.pre_tool_use(&edit_call("{}")).await).contains("v1"));
    assert_eq!(seen(), file_text());

    // ② 变化换装生效：改文件 → 新脚本顶替旧脚本，seen_raw 跟进。
    rewrite_hooks(
        &cfg,
        &hooks_doc("PreToolUse", Some("Edit"), &block_cmd("v2"), None),
    );
    assert!(block_reason(b.pre_tool_use(&edit_call("{}")).await).contains("v2"));
    assert_eq!(seen(), file_text());

    // ③ 坏文件保旧：解析失败 → 维持上一版有效配置（fail-open 不炸会话）；
    //    seen_raw 照记——同版坏文件只 warn 一次。
    rewrite_hooks(&cfg, "{not json");
    assert!(block_reason(b.pre_tool_use(&edit_call("{}")).await).contains("v2"));
    assert_eq!(seen(), file_text());
    // 改好（内容再变）→ 恢复重载。
    rewrite_hooks(
        &cfg,
        &hooks_doc("PreToolUse", Some("Edit"), &block_cmd("v3"), None),
    );
    assert!(block_reason(b.pre_tool_use(&edit_call("{}")).await).contains("v3"));

    // ④ 清空生效为空：合法零脚本文档 = 换装为空 = 事实注销（用户清空就是
    //    想停用；与启动态空文件不注册同语义）。
    rewrite_hooks(&cfg, "{\"hooks\":{}}");
    assert_eq!(
        b.pre_tool_use(&edit_call("{}")).await,
        crate::hooks::HookDecision::Allow
    );

    // ⑤ 文件消失同清空：路径没了 = 注销。
    std::fs::remove_file(cfg.join("hooks.json")).unwrap();
    assert_eq!(
        b.pre_tool_use(&edit_call("{}")).await,
        crate::hooks::HookDecision::Allow
    );

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&proj);
}

/// 回归钉：同刻改写（mtime 不变）必须换装。写 v1 装桥 →
/// 写 v2 → 把 mtime 钉回 v1 的旧值（复现 Windows 毫秒级粒度同 tick 形态）
/// → 分发入口必须读到 v2。旧 mtime 闸在此必漏检。
#[tokio::test]
async fn hot_reload_same_tick_content_change_reloads() {
    let cfg = tempdir();
    let proj = tempdir();
    let path = cfg.join("hooks.json");
    rewrite_hooks(
        &cfg,
        &hooks_doc("PreToolUse", Some("Edit"), &block_cmd("v1"), None),
    );
    let old_mtime = {
        let f = std::fs::File::open(&path).unwrap();
        f.metadata().unwrap().modified().unwrap()
    };

    let b = CcHookBridge::load_from_dir(&cfg, proj.clone());
    assert!(
        block_reason(b.pre_tool_use(&edit_call("{}")).await).contains("v1"),
        "sanity: v1 active"
    );

    // 同刻改写：内容换 v2，mtime 钉回旧值（FileTimes 写式打开改时间戳，
    // 内容不动——旧实现 mtime 等值闸在此直接跳过 = 漏检）。
    rewrite_hooks(
        &cfg,
        &hooks_doc("PreToolUse", Some("Edit"), &block_cmd("v2"), None),
    );
    {
        let f = std::fs::File::options().write(true).open(&path).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(old_mtime))
            .unwrap();
    }
    let pinned = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(pinned, old_mtime, "mtime 已钉回旧值（前置成立）");

    assert!(
        block_reason(b.pre_tool_use(&edit_call("{}")).await).contains("v2"),
        "同刻改写（mtime 不变）也必须换装——内容比对不赌钟"
    );

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&proj);
}

/// 纯内存桥（from_json）：无盘上路径，热更关闭——机制断言。
#[test]
fn in_memory_bridge_has_no_hot_reload() {
    let tmp = tempdir();
    let b = bridge_with(
        &hooks_doc("PreToolUse", Some("Edit"), &block_cmd("mem"), None),
        &tmp,
    );
    assert!(b.hooks_path.is_none());
    assert!(b.seen_raw.lock().unwrap().is_none());
}

/// 伴生态跨热更保留：SessionStart 判重与 Stop 阻断计数不因换装清零。
#[tokio::test]
async fn hot_reload_preserves_companion_state() {
    let cfg = tempdir();
    let proj = tempdir();
    let marker = proj.join("ss-marker.txt");
    let doc = |stop_reason: &str| {
        serde_json::json!({
            "hooks": {
                "SessionStart": [{ "hooks": [{ "command": append_cmd(&marker, "ss") }] }],
                "Stop": [{ "hooks": [{ "command": block_cmd(stop_reason) }] }]
            }
        })
        .to_string()
    };
    rewrite_hooks(&cfg, &doc("keep working"));
    let b = CcHookBridge::load_from_dir(&cfg, proj.clone());

    let mk_prompt = || HookPrompt {
        session_key: "sess-hot".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        prompt: "hello".to_string(),
    };
    let mk_end = || HookTurnEnd {
        session_key: "sess-hot".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        final_content: "done".to_string(),
        stop_hook_active: false,
    };
    // 首条 prompt：SessionStart 落 marker 1 行；Stop 脚本拒停一次（计数 1）。
    assert!(matches!(
        b.on_user_prompt(&mk_prompt()).await,
        crate::hooks::PromptDecision::Allow
    ));
    assert_eq!(marker_lines(&marker), 1);
    assert!(matches!(
        b.on_turn_end(&mk_end()).await,
        crate::hooks::TurnEndDecision::Continue { .. }
    ));
    assert!(b.stop_hook_active_for("sess-hot"));

    // 换装（文案变，两事件脚本保留）→ 判重仍在（SessionStart 不重跑）、
    // Stop 计数不清零。
    rewrite_hooks(&cfg, &doc("still working"));
    assert!(matches!(
        b.on_user_prompt(&mk_prompt()).await,
        crate::hooks::PromptDecision::Allow
    ));
    assert_eq!(marker_lines(&marker), 1, "SessionStart 判重必须跨热更保留");
    assert!(
        b.stop_hook_active_for("sess-hot"),
        "Stop 计数必须跨热更保留"
    );

    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&proj);
}

// ---------------------------------------------------------------------------
// SubagentStart/Stop
// ---------------------------------------------------------------------------

fn subagent_info() -> super::SubagentInfo {
    super::SubagentInfo {
        agent_id: "main-agent".to_string(),
        task: "fix the bug in parser".to_string(),
        depth: 2,
        background: false,
        tools_profile: "readonly".to_string(),
        loop_kind: "main",
        // 空串 = 无会话身份（payload session_id 为空，只被未圈定组命中）。
        session_key: String::new(),
    }
}

/// Start payload 字段全景：方言公共字段 + 件2 六字段。
#[test]
fn subagent_start_payload_fields() {
    let tmp = tempdir();
    let p = subagent_info().start_payload(&tmp);
    let v: serde_json::Value = serde_json::from_str(&p).unwrap();
    assert_eq!(v["hook_event_name"], "SubagentStart");
    assert_eq!(v["agent_id"], "main-agent");
    assert_eq!(v["task"], "fix the bug in parser");
    assert_eq!(v["depth"], 2);
    assert_eq!(v["background"], false);
    assert_eq!(v["tools_profile"], "readonly");
    assert_eq!(v["loop"], "main");
    // detached 轮次无 session——诚实空串（transcript_path 同款）。
    assert_eq!(v["session_id"], "");
}

/// Stop payload：outcome 必带；error 仅失败时 Some；task 截断到 200 字符。
#[test]
fn subagent_stop_payload_outcome_error_and_truncation() {
    let tmp = tempdir();
    let mut info = subagent_info();
    info.background = true;
    let p = info.stop_payload(&tmp, "failed", Some("boom"));
    let v: serde_json::Value = serde_json::from_str(&p).unwrap();
    assert_eq!(v["hook_event_name"], "SubagentStop");
    assert_eq!(v["outcome"], "failed");
    assert_eq!(v["error"], "boom");
    assert_eq!(v["background"], true);

    // 无 error → 字段缺位（null）而非空串。
    let p = info.stop_payload(&tmp, "completed", None);
    let v: serde_json::Value = serde_json::from_str(&p).unwrap();
    assert!(v["error"].is_null());

    // 超长 task 截断（中文按字符截，不切 UTF-8 字节）。
    let mut long = subagent_info();
    long.task = "汉".repeat(300);
    let p = long.start_payload(&tmp);
    let v: serde_json::Value = serde_json::from_str(&p).unwrap();
    let task = v["task"].as_str().unwrap();
    assert_eq!(task.chars().count(), super::SUBAGENT_TASK_TRUNCATE);
}

/// Start 阻断三态：exit 2 → Err（stderr 作拒绝原因）；JSON block → Err；
/// exit 0 → Ok。
#[tokio::test]
async fn subagent_start_exit_2_refuses_spawn() {
    let tmp = tempdir();
    let b = bridge_with(
        &hooks_doc(
            "SubagentStart",
            None,
            &block_cmd("no subagents today"),
            None,
        ),
        &tmp,
    );
    let err = b
        .dispatch_subagent_start(&subagent_info())
        .await
        .expect_err("must refuse");
    assert!(err.contains("no subagents today"), "err={err}");
}

#[tokio::test]
async fn subagent_start_json_block_refuses_and_exit_0_allows() {
    let tmp = tempdir();
    let b = bridge_with(
        &hooks_doc(
            "SubagentStart",
            None,
            &json_block_cmd("denied by policy"),
            None,
        ),
        &tmp,
    );
    let err = b
        .dispatch_subagent_start(&subagent_info())
        .await
        .expect_err("must refuse");
    assert!(err.contains("denied by policy"), "err={err}");

    let b2 = bridge_with(&hooks_doc("SubagentStart", None, allow_cmd(), None), &tmp);
    b2.dispatch_subagent_start(&subagent_info())
        .await
        .expect("exit 0 allows");
}

/// Stop 观察型：exit 2 / JSON block 都不报错（响亮 warn，任务已跑完）。
#[tokio::test]
async fn subagent_stop_is_observe_only() {
    let tmp = tempdir();
    let b = bridge_with(
        &hooks_doc("SubagentStop", None, &block_cmd("too late to matter"), None),
        &tmp,
    );
    b.dispatch_subagent_stop(&subagent_info(), "completed", None)
        .await;
    // 走到这里 = 无 panic / 无 Err 通道——观察型语义成立。
}

/// 空配置直通：无 SubagentStart 钩子时零脚本执行（桥不空跑）。
#[tokio::test]
async fn subagent_events_noop_without_hooks() {
    let tmp = tempdir();
    let b = bridge_with(
        &hooks_doc("PreToolUse", Some("Edit"), allow_cmd(), None),
        &tmp,
    );
    b.dispatch_subagent_start(&subagent_info())
        .await
        .expect("no subagent hooks = passthrough");
    b.dispatch_subagent_stop(&subagent_info(), "completed", None)
        .await;
}

// ---------------------------------------------------------------------------
// 件3：Notification（审批/提问观察事件）+ 两个观察包装器
// ---------------------------------------------------------------------------

/// 载荷合成（纯函数）：kind/layer 打头、extra 并入、方言公共字段齐全。
#[test]
fn notification_payload_kind_layer_and_extra() {
    let tmp = tempdir();
    let p = super::notification_payload(
        "sk-1",
        &tmp,
        "question",
        "loop",
        serde_json::json!({
            "question_id": "q-1",
            "question": "继续吗？",
            "options": ["是", "否"],
            "multi": false,
            "chat_id": "web:1",
        }),
    );
    let v: serde_json::Value = serde_json::from_str(&p).unwrap();
    assert_eq!(v["hook_event_name"], "Notification");
    assert_eq!(v["kind"], "question");
    assert_eq!(v["layer"], "loop");
    assert_eq!(v["question_id"], "q-1");
    assert_eq!(v["question"], "继续吗？");
    assert_eq!(v["options"], serde_json::json!(["是", "否"]));
    assert_eq!(v["multi"], false);
    assert_eq!(v["chat_id"], "web:1");
    assert_eq!(v["session_id"], "sk-1");
}

/// 追加 marker 并 exit 2（纯观察型验证：脚本跑了、退出码被吞、无 Err 通道）。
/// BUG-20261223-023：只嵌文件名落 cwd=project_dir（同 append_cmd 注记）。
fn notify_observe_cmd(path: &std::path::Path, tag: &str) -> String {
    let name = path
        .file_name()
        .expect("marker file name")
        .to_string_lossy();
    if cfg!(windows) {
        format!("echo {tag}>>{name} & exit 2")
    } else {
        format!("echo {tag} >> {name}; exit 2")
    }
}

/// Notification 观察型：exit 2 只 debug 记录——分发正常返回，脚本确实跑过。
#[tokio::test]
async fn notification_is_observe_only() {
    let tmp = tempdir();
    let marker = tmp.join("notify.marker");
    let b = bridge_with(
        &hooks_doc(
            "Notification",
            None,
            &notify_observe_cmd(&marker, "N1"),
            None,
        ),
        &tmp,
    );
    b.dispatch_notification("sk", "question", "loop", serde_json::json!({}))
        .await;
    assert_eq!(marker_lines(&marker), 1, "exit 2 不得吞掉脚本执行本身");
}

/// 空配置直通：无 Notification 钩子时零脚本执行。
#[tokio::test]
async fn notification_noop_without_hooks() {
    let tmp = tempdir();
    let b = bridge_with(
        &hooks_doc("PreToolUse", Some("Edit"), allow_cmd(), None),
        &tmp,
    );
    b.dispatch_notification("sk", "security_ask", "auditor", serde_json::json!({}))
        .await;
}

/// 轮询等 fire-and-forget 的 spawn 落盘（spawn_notification 是后台任务）。
async fn wait_marker(path: &std::path::Path, want: usize) {
    for _ in 0..200 {
        if marker_lines(path) >= want {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("marker never reached {want}: {}", marker_lines(path));
}

/// 层1 装饰器：ask 前发 Notification（kind=question, layer=loop），然后
/// 无条件委托——outcome 原样透传。
#[tokio::test]
async fn observing_question_asks_notifies_then_delegates() {
    use nemesis_types::agent::{QuestionAsker, QuestionOutcome, QuestionRequest};

    struct RecordingAsker(std::sync::Mutex<Vec<String>>);
    impl nemesis_types::agent::QuestionAsker for RecordingAsker {
        fn ask(&self, request: QuestionRequest) -> Result<QuestionOutcome, String> {
            self.0.lock().unwrap().push(request.question_id);
            Ok(QuestionOutcome::Answered(vec!["a".to_string()]))
        }
    }

    let tmp = tempdir();
    let marker = tmp.join("notify.marker");
    let b = bridge_with(
        &hooks_doc("Notification", None, &append_cmd(&marker, "N1"), None),
        &tmp,
    );
    let asker = super::ObservingQuestionAsker::new(
        Arc::new(RecordingAsker(std::sync::Mutex::new(Vec::new()))),
        Arc::new(b),
    );
    let outcome = asker
        .ask(QuestionRequest {
            question_id: "q-1".to_string(),
            question: "继续吗？".to_string(),
            options: vec!["是".to_string(), "否".to_string()],
            multi: false,
            fields: Vec::new(),
            chat_id: "web:1".to_string(),
            session_key: "sk-1".to_string(),
            timeout_secs: 30,
            bypass_auto_approve: false,
        })
        .expect("delegated");
    assert_eq!(outcome, QuestionOutcome::Answered(vec!["a".to_string()]));
    wait_marker(&marker, 1).await;
}

/// 层2 装饰器（security feature）：审批前发 Notification（kind=security_ask,
/// layer=auditor），两个请求方法都先通知后原样委托。
#[cfg(feature = "security")]
#[tokio::test]
async fn observing_approval_manager_notifies_then_delegates() {
    use nemesis_security::auditor::{ApprovalContext, ApprovalManager, ApprovalVerdict};

    struct RecordingManager(std::sync::Mutex<Vec<&'static str>>);
    impl ApprovalManager for RecordingManager {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            self.0.lock().unwrap().push("sync");
            Ok(ApprovalVerdict::approved())
        }
        fn request_approval_sync_ctx(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
            _ctx: &ApprovalContext,
        ) -> Result<ApprovalVerdict, String> {
            self.0.lock().unwrap().push("ctx");
            Ok(ApprovalVerdict::approved())
        }
    }

    let tmp = tempdir();
    let marker = tmp.join("notify.marker");
    let b = bridge_with(
        &hooks_doc("Notification", None, &append_cmd(&marker, "N1"), None),
        &tmp,
    );
    let rec = Arc::new(RecordingManager(std::sync::Mutex::new(Vec::new())));
    let mgr = super::ObservingApprovalManager::new(rec.clone(), Arc::new(b));
    let verdict = mgr
        .request_approval_sync("r-1", "write_file", "/etc/passwd", "high", "edit", 30)
        .expect("delegated");
    assert!(verdict.approved);
    wait_marker(&marker, 1).await;

    let verdict = mgr
        .request_approval_sync_ctx(
            "r-2",
            "write_file",
            "/etc/passwd",
            "high",
            "edit",
            30,
            &ApprovalContext {
                channel: "web".to_string(),
                chat_id: "1".to_string(),
                sender_id: "u".to_string(),
                session_key: String::new(),
                root_session_key: String::new(),
                tool_args: serde_json::Value::Null,
                batch_id: String::new(),
            },
        )
        .expect("delegated");
    assert!(verdict.approved);
    wait_marker(&marker, 2).await;
    assert_eq!(
        rec.0.lock().unwrap().as_slice(),
        ["sync", "ctx"],
        "两方法都真实委托到 inner"
    );
}

/// BUG-20270101-004 回归锁：审批 Notification 携带 `ApprovalContext` 的会话
/// 身份。旧实现两个请求方法都硬编码空串——`_ctx` 变体拿到了 ctx.session_key
/// 却丢弃：会话圈定的 Notification 钩子（`hooks` 工具建的唯一形态）对审批
/// 事件永不触发（同一钩子对 question 通知正常触发），全局钩子 payload 的
/// session_id 恒空。run_group 按组序逐个 await → 排在后面的未圈定组落盘
/// 即前面圈定组「已裁决」的时序锚（负断言不靠睡眠）。
#[cfg(feature = "security")]
#[tokio::test]
async fn observing_approval_manager_carries_ctx_session_for_scoped_hooks() {
    use nemesis_security::auditor::{ApprovalContext, ApprovalManager, ApprovalVerdict};

    // inner 不实现 ctx 变体（走 trait 默认委托）——观察器必须调 inner 的
    // ctx 变体，默认委托链照常工作。
    struct ApproveAll;
    impl ApprovalManager for ApproveAll {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict::approved())
        }
    }

    fn ctx_with(session_key: &str) -> ApprovalContext {
        ApprovalContext {
            channel: "web".to_string(),
            chat_id: "1".to_string(),
            sender_id: "u".to_string(),
            session_key: session_key.to_string(),
            root_session_key: String::new(),
            tool_args: serde_json::Value::Null,
            batch_id: String::new(),
        }
    }

    let sid = "s-approval";
    let full_key = format!("{}{sid}", super::WEB_SESSION_KEY_PREFIX);
    let tmp = tempdir();
    let mine = tmp.join("mine.marker");
    let theirs = tmp.join("theirs.marker");
    let raw = tmp.join("raw.txt");
    let raw_name = raw.file_name().expect("raw name").to_string_lossy();
    // 未圈定组：把 stdin 载荷的 session_id 行追加落盘（payload 身份断言；
    // 追加形态——行数 = 分发次数，负断言的时序锚）。
    let capture = if cfg!(windows) {
        format!("findstr session_id>>{raw_name}")
    } else {
        format!("grep session_id >> {raw_name}")
    };
    let doc = serde_json::json!({
        "hooks": {
            "Notification": [
                { "scope": { "sessions": [sid] },
                  "hooks": [ { "type": "command", "command": append_cmd(&mine, "M") } ] },
                { "scope": { "sessions": ["s-other"] },
                  "hooks": [ { "type": "command", "command": append_cmd(&theirs, "T") } ] },
                { "hooks": [ { "type": "command", "command": capture } ] },
            ]
        }
    })
    .to_string();
    let b = bridge_with(&doc, &tmp);
    let mgr = super::ObservingApprovalManager::new(Arc::new(ApproveAll), Arc::new(b));

    // (1) 生产形态：完整会话键随 ctx 进来 → 本会话圈定组命中 + payload 带身份。
    let v = mgr
        .request_approval_sync_ctx(
            "r-1",
            "write_file",
            "/x",
            "high",
            "why",
            30,
            &ctx_with(&full_key),
        )
        .expect("delegated");
    assert!(v.approved);
    wait_marker(&mine, 1).await;
    // 未圈定组排在两个圈定组之后：它落盘 = 本次分发前两组已裁决并执行完。
    wait_marker(&raw, 1).await;
    assert_eq!(
        marker_lines(&theirs),
        0,
        "圈定到别的会话的钩子不得被本会话审批触发"
    );
    let text = std::fs::read_to_string(&raw).expect("raw capture");
    assert!(
        text.contains(&format!("\"session_id\":\"{full_key}\"")),
        "payload session_id must carry the approval session: {text}"
    );

    // (2) 裸 sid 形态的会话身份同样命中（matches_session 双串语义）。
    mgr.request_approval_sync_ctx("r-2", "write_file", "/x", "high", "why", 30, &ctx_with(sid))
        .expect("delegated");
    wait_marker(&mine, 2).await;
    wait_marker(&raw, 2).await;

    // (3) 无会话上下文（非 ctx 变体）：只命中未圈定组，圈定组不触发。
    mgr.request_approval_sync("r-3", "write_file", "/x", "high", "why", 30)
        .expect("delegated");
    wait_marker(&raw, 3).await;
    assert_eq!(marker_lines(&mine), 2, "无会话上下文的审批不得命中圈定组");
}

// ---------------------------------------------------------------------------
// / 313 / 314 回归锁（cc_hooks 审计）
// ---------------------------------------------------------------------------

/// stdin 写入必须在超时保护内。旧实现在 timeout 包裹的
/// wait 之前 inline `write_all`——payload 超 pipe buffer（PostToolUse 的
/// tool_response 可达数 MB）且脚本不读 stdin 不退出时，write_all 永久阻塞，
/// timeout 永远不生效 → agent loop 挂死。回归形态：大 payload + 长跑脚本
/// + 1s timeout，必须按时 kill（timed_out）而不是等脚本自然退出。
#[tokio::test]
async fn run_hook_script_stdin_write_is_under_timeout() {
    let dir = tempdir();
    let big_payload = format!("{{\"blob\":\"{}\"}}", "x".repeat(1 << 26)); // 1MiB
    let start = std::time::Instant::now();
    let out = super::run_hook_script(&slow_cmd(), 1, &big_payload, &dir).await;
    let elapsed = start.elapsed();
    assert!(
        out.timed_out,
        "1s timeout must fire; got code={:?} elapsed={elapsed:?}",
        out.code
    );
    assert!(
        elapsed < std::time::Duration::from_millis(2500),
        "kill must happen at ~timeout, not after script exits naturally: {elapsed:?}"
    );
}

/// alias 表必须覆盖方言生态脚本引用的高频工具——
/// multiedit→MultiEdit / spawn→Task / web_fetch→WebFetch。缺别名时
/// 方言 matcher（如 lint 拦截脚本的 "MultiEdit|Edit"）对这些工具静默
/// 不命中 = PreToolUse 审计面静默失效。
#[test]
fn alias_table_covers_dialect_write_subagent_web_tools() {
    assert_eq!(cc_tool_alias("multiedit"), Some("MultiEdit"));
    assert_eq!(cc_tool_alias("spawn"), Some("Task"));
    assert_eq!(cc_tool_alias("web_fetch"), Some("WebFetch"));
    // matcher 集成：方言名命中原始名。
    let mk = |pattern: &str| super::CcHookGroup {
        matcher: Some(pattern.to_string()),
        scope: None,
        hooks: vec![],
    };
    assert!(mk("MultiEdit").matches("multiedit"));
    assert!(mk("Task").matches("spawn"));
    assert!(mk("WebFetch").matches("web_fetch"));
}

/// 未知 type 必须在全部 12 个事件组都 loud 拒绝——统一存储后 parse 是唯一
/// 入口（Dashboard hooks.set 拒写 / 桥侧保旧 / RMW API 全走它），任何一组
/// 漏校验 = 该组坏条目静默进执行面（旧实现只遍历 8 组的教训平移到新契约）。
/// 逐事件单组文档各 parse 一次（单文档多组会在首个 Err 处短路，覆盖不到
/// 其余组）。
#[test]
fn parse_rejects_unknown_type_across_all_events() {
    for (event, _) in super::CcEvents::default().groups() {
        let doc = hook_json(&format!(
            "\"{event}\":[{{\"hooks\":[{{\"type\":\"http\",\"command\":\"echo should-not-run\"}}]}}]"
        ));
        let err = parse_cc_hooks(&doc)
            .err()
            .unwrap_or_else(|| panic!("unknown type must be rejected for event {event}"));
        assert!(err.contains("http"), "event={event} err={err}");
    }
}

/// 条目二型校验（防御手编坏 hooks.json）：双空拒 / 双非空混合拒 /
/// prompt 型非 Stop 拒；command 型任意事件、prompt 型 Stop、空 type 内容
/// 回填照常通过。
#[test]
fn parse_validates_hook_entry_shapes() {
    let doc = |hook: serde_json::Value, event: &str| {
        serde_json::json!({ "hooks": { event: [ { "hooks": [hook] } ] } }).to_string()
    };

    // 双空 = 没有执行体。
    let err = parse_cc_hooks(&doc(serde_json::json!({"type":"command"}), "Stop"))
        .err()
        .unwrap();
    assert!(err.contains("non-empty command"), "err={err}");

    // 双非空混合（显式 type=command 带 prompt）= 语义未定，loud 拒绝。
    let err = parse_cc_hooks(&doc(
        serde_json::json!({"type":"command","command":"echo hi","prompt":"继续检查"}),
        "Stop",
    ))
    .err()
    .unwrap();
    assert!(err.contains("must not carry prompt"), "err={err}");

    // 空 type 双非空 = 无法回填，同罪。
    let err = parse_cc_hooks(&doc(
        serde_json::json!({"command":"a","prompt":"b"}),
        "Stop",
    ))
    .err()
    .unwrap();
    assert!(err.contains("exactly one"), "err={err}");

    // prompt 型非 Stop = 没有注入时机。
    let err = parse_cc_hooks(&doc(
        serde_json::json!({"type":"prompt","prompt":"x"}),
        "PreToolUse",
    ))
    .err()
    .unwrap();
    assert!(err.contains("only valid on"), "err={err}");

    // 合法形态：空 type 回填 command（任意事件）+ prompt 型 Stop。
    assert!(
        parse_cc_hooks(&doc(serde_json::json!({"command":"echo ok"}), "PreToolUse")).is_ok(),
        "空 type 按内容回填 command"
    );
    assert!(
        parse_cc_hooks(&doc(
            serde_json::json!({"type":"prompt","prompt":"继续检查"}),
            "Stop"
        ))
        .is_ok(),
        "prompt 型 Stop 合法"
    );
}

// ---------------------------------------------------------------------------
// 会话圈定组（统一存储）+ 冷启动矩阵 + 合并 e2e + purge（2026-11-16 批次三，
// 2026-11-19 统一存储重构：hooks.session.json 退役，会话钩子住 hooks.json
// 的 scope 圈定组）
// ---------------------------------------------------------------------------

/// 预置 hooks.json 的工具专属圈定组（统一存储形态：scope == [sid]）。
fn seed_scoped_hook(cfg: &std::path::Path, sid: &str, event: &str, command: &str) {
    std::fs::write(
        cfg.join("hooks.json"),
        hooks_doc_scoped(event, &[sid], command),
    )
    .expect("seed hooks.json");
}

/// 快照里命中给定会话的 Stop 条目数（统一存储后 current_events 无会话参，
/// 圈定过滤在 matches_session——测试侧按同一路径分账）。
fn stop_hits_for(events: &super::CcEvents, session_key: &str) -> usize {
    events
        .stop
        .iter()
        .filter(|g| g.matches_session(session_key))
        .map(|g| g.hooks.len())
        .sum()
}

/// 冷启动矩阵（2026-11-20 即刻生效语义——**恒建桥**）：
/// - 缺文件 → 待命桥（空快照 + 热更闸在场）
/// - 只有会话圈定组且有内容 → 装载（会话钩子有桥）
/// - 坏文件 → 待命桥（fail-open：空快照 + 坏文记账）
/// - 空脚本 → 空快照桥
#[test]
fn load_from_dir_cold_start_matrix() {
    // ① 缺文件 → 待命桥（空快照；即刻生效语义，旧 None 语义退役）。
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("ws");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    let cold = CcHookBridge::load_from_dir(&cfg, proj.clone());
    assert_eq!(
        cold.current_events().total_scripts(),
        0,
        "缺文件 = 空快照待命桥"
    );
    assert!(cold.hooks_path.is_some(), "热更闸在场");

    // ② 只有会话圈定组 → 装载。
    seed_scoped_hook(&cfg, "s-only", "Stop", "echo session-only");
    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());
    // 圈定组在快照里按 matches_session 过滤可见。
    assert_eq!(
        stop_hits_for(&bridge.current_events(), "agent:main:session:s-only"),
        1,
        "会话圈定 Stop 钩子在快照中命中本会话"
    );
    assert_eq!(
        stop_hits_for(&bridge.current_events(), "agent:main:session:other"),
        0
    );

    // ③ 坏文件 → 待命桥（fail-open：空快照 + 坏文记账）。
    std::fs::write(cfg.join("hooks.json"), "{broken").unwrap();
    let bad = CcHookBridge::load_from_dir(&cfg, proj.clone());
    assert_eq!(
        bad.current_events().total_scripts(),
        0,
        "坏文件 = 空快照（fail-open）"
    );
    assert!(bad.seen_raw.lock().unwrap().is_some(), "坏文记账");

    // ④ 空脚本 → 空快照桥。
    std::fs::write(cfg.join("hooks.json"), r#"{"hooks":{}}"#).unwrap();
    let empty = CcHookBridge::load_from_dir(&cfg, proj);
    assert_eq!(empty.current_events().total_scripts(), 0, "空脚本 = 空快照");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 即刻生效回归锁（2026-11-20 冷启动修复）：gateway 启动时 hooks.json 缺失
/// → `load_from_dir` 建待命桥（旧语义 = None 无热更载体，落盘要等「重启
/// 建桥」）→ 不重启、不重建，落盘 Stop prompt 钩子（Dashboard `hooks.set`
/// / agent `hooks` 工具同一条写盘路径）→ 分发入口 `current_events` 即刻
/// 捡到。坏文件启动 → 修好 → 同链激活（fail-open 待命不吞后续修复）。
/// 失效方向（文件清空/删除）由
/// cov_tests::current_events_hot_reload_three_branches ③ 钉死。
#[test]
fn cold_start_bridge_picks_up_first_save_immediately() {
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("ws");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();

    // 冷启动：无 hooks.json → 待命桥（旧语义在此返回 None = 无热更载体）。
    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());
    assert_eq!(bridge.current_events().total_scripts(), 0);

    // 首次设置（会话圈定 Stop prompt 钩子——用户场景形态）落盘。
    std::fs::write(
        cfg.join("hooks.json"),
        serde_json::json!({
            "hooks": {
                "Stop": [{
                    "hooks": [{"type": "prompt", "prompt": "继续检查代码是否正确"}],
                    "scope": {"sessions": ["s-cold"]}
                }]
            }
        })
        .to_string(),
    )
    .unwrap();

    // 同一桥（不重启不重建）分发入口即刻生效。
    let events = bridge.current_events();
    assert_eq!(
        stop_hits_for(&events, "agent:main:session:s-cold"),
        1,
        "冷启动待命桥对首次落盘即刻生效（无重启中间态）"
    );
    assert_eq!(stop_hits_for(&events, "agent:main:session:other"), 0);

    // 坏文件启动 → 修好 → 同链激活。
    std::fs::write(cfg.join("hooks.json"), "{broken").unwrap();
    let bad_bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());
    assert_eq!(
        bad_bridge.current_events().total_scripts(),
        0,
        "坏文件 = 空快照待命"
    );
    std::fs::write(
        cfg.join("hooks.json"),
        serde_json::json!({
            "hooks": {"Stop": [{"hooks": [{"type": "prompt", "prompt": "自查"}]}]}
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(
        bad_bridge.current_events().total_scripts(),
        1,
        "坏文件待命桥在文件修好后即刻激活"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// 合并 e2e（真子进程）：hooks.json 全局组 + 会话圈定组同触发——圈定会话
/// 两脚本都跑，其他会话只跑全局；工具 RMW 写盘路径（add_session_hook，
/// 统一存储的生产写入）→ 桥内容比对热更捡到。
#[tokio::test]
async fn merged_global_and_session_hooks_fire_per_session() {
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("ws");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();

    // 单文件两形态并存：全局组（无 scope）记 global；s-1 圈定组记 scoped。
    let global_cmd = append_cmd(&proj.join("global.txt"), "global");
    let scoped_cmd = append_cmd(&proj.join("scoped.txt"), "scoped");
    let doc = serde_json::json!({
        "hooks": {
            "PreToolUse": [
                {"hooks": [{"type": "command", "command": global_cmd}]},
                {
                    "scope": {"sessions": ["s-1"]},
                    "hooks": [{"type": "command", "command": scoped_cmd}]
                }
            ]
        }
    });
    std::fs::write(cfg.join("hooks.json"), doc.to_string()).unwrap();

    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());

    // s-1 会话：全局 + 会话圈定组都触发。
    use crate::hooks::ToolHook as _;
    let _ = bridge
        .pre_tool_use(&call_in_session("agent:main:session:s-1"))
        .await;
    let global = proj.join("global.txt");
    let scoped = proj.join("scoped.txt");
    assert!(global.exists(), "全局钩子对任意会话触发");
    assert!(scoped.exists(), "会话圈定组对圈定会话触发");

    // 其他会话：只触发全局（删 marker 重跑对照）。
    std::fs::remove_file(&scoped).unwrap();
    let _ = bridge
        .pre_tool_use(&call_in_session("agent:main:session:s-2"))
        .await;
    assert!(global.exists());
    assert!(
        !scoped.exists(),
        "圈定组对非圈定会话不得触发（session 维度圈定的核心语义）"
    );

    // 热更：工具 RMW 写盘路径（add_session_hook）→ 桥内容比对捡到。
    let id = super::add_session_hook(
        &cfg,
        "s-2",
        "PreToolUse",
        "",
        &append_cmd(&scoped, "hot"),
        "",
        Some(60),
    )
    .expect("add session hook");
    assert_eq!(id, "h1", "工具专属组 id 从 h1 起算");
    let _ = bridge
        .pre_tool_use(&call_in_session("agent:main:session:s-2"))
        .await;
    assert!(
        scoped.exists(),
        "工具落盘后桥热更捡到（即时生效，无需重启）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 会话圈定的 SubagentStart 真触发：scope 钉 sid 的组在子代理
/// session_key 匹配时命中、不匹配时不命中（批次三 SubagentInfo.session_key
/// 接线的回归锁——此前硬编码空串，圈定组永不触发）。
#[tokio::test]
async fn scoped_subagent_start_fires_only_for_matching_session() {
    use super::SubagentInfo;
    let dir = tempdir();
    let proj = dir.join("ws");
    std::fs::create_dir_all(&proj).unwrap();
    let marker = proj.join("sub_start.txt");
    let doc = hooks_doc_scoped(
        "SubagentStart",
        &["s-target"],
        &append_cmd(&marker, "start"),
    );
    let b = CcHookBridge::from_json(&doc, proj.clone()).expect("bridge");

    let mk_info = |session_key: &str| SubagentInfo {
        agent_id: "sub-1".to_string(),
        task: "t".to_string(),
        depth: 1,
        background: false,
        tools_profile: "readonly".to_string(),
        loop_kind: "main",
        session_key: session_key.to_string(),
    };

    // 匹配会话（web 整键 → 剥前缀命中 scope.sessions=["s-target"]）。
    let _ = b
        .dispatch_subagent_start(&mk_info("agent:main:session:s-target"))
        .await;
    assert!(
        marker.exists(),
        "圈定 SubagentStart 钩子对匹配会话的真子代理触发"
    );

    // 不匹配会话：marker 计数不增。
    let before = marker_lines(&marker);
    let _ = b
        .dispatch_subagent_start(&mk_info("agent:main:session:s-other"))
        .await;
    assert_eq!(marker_lines(&marker), before, "非圈定会话不触发");

    // 空会话身份（旧形态子代理）：只被未圈定组命中——圈定组不触发。
    let _ = b.dispatch_subagent_start(&mk_info("")).await;
    assert_eq!(marker_lines(&marker), before);
    let _ = std::fs::remove_dir_all(&dir);
}

/// on_session_end 先分发（圈定 SessionEnd 钩子死前响最后一次）后 purge
///（hooks.json 摘除该会话圈定组 + 内存态同步；其他会话保留）。
#[tokio::test]
async fn session_end_fires_scoped_hook_then_purges_storage() {
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("ws");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();

    // 单文件三组：SessionEnd 圈定 s-gone（死前响）+ Stop 圈定 s-gone +
    // Stop 圈定 s-keep（对照）。
    let end_cmd = append_cmd(&proj.join("end.txt"), "end");
    let doc = serde_json::json!({
        "hooks": {
            "SessionEnd": [
                {
                    "scope": {"sessions": ["s-gone"]},
                    "hooks": [{"type": "command", "command": end_cmd}]
                }
            ],
            "Stop": [
                {
                    "scope": {"sessions": ["s-gone"]},
                    "hooks": [{"type": "command", "command": "echo gone-hook"}]
                },
                {
                    "scope": {"sessions": ["s-keep"]},
                    "hooks": [{"type": "command", "command": "echo keep-hook"}]
                }
            ]
        }
    });
    std::fs::write(cfg.join("hooks.json"), doc.to_string()).unwrap();
    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());

    // purge 前快照可见（matches_session 过滤分账）。
    assert_eq!(
        stop_hits_for(&bridge.current_events(), "agent:main:session:s-gone"),
        1
    );

    bridge
        .on_session_end("agent:main:session:s-gone", "deleted")
        .await;

    // ① SessionEnd 圈定钩子死前触发。
    assert!(
        proj.join("end.txt").exists(),
        "SessionEnd 钩子在 purge 前响最后一次"
    );

    // ② 内存态同步：purge 后快照不再含 s-gone（无需等热更重解析）。
    assert_eq!(
        stop_hits_for(&bridge.current_events(), "agent:main:session:s-gone"),
        0,
        "purge 后内存快照即时摘除"
    );
    assert_eq!(
        stop_hits_for(&bridge.current_events(), "agent:main:session:s-keep"),
        1,
        "其他会话的圈定组保留"
    );

    // ③ 磁盘上确实无 s-gone（热更重解析也回不来）；s-keep 仍在。
    let text = std::fs::read_to_string(cfg.join("hooks.json")).unwrap();
    assert!(!text.contains("s-gone"));
    assert!(text.contains("s-keep"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261117-061 回归锁：hook 超时 0 视作缺省（同 oauth.rs 契约
/// 「不允许 0=不限」）——Some(0) 原样透传会被 run_hook_script 的
/// max(1) 钳成 1s 必超时（hook 静默全废）。
#[test]
fn test_resolve_hook_timeout_zero_falls_back_to_default() {
    assert_eq!(super::resolve_hook_timeout(None), 60);
    assert_eq!(super::resolve_hook_timeout(Some(0)), 60);
    assert_eq!(super::resolve_hook_timeout(Some(5)), 5);
    assert_eq!(super::resolve_hook_timeout(Some(3600)), 3600);
}

// ---------------------------------------------------------------------------
// 提示词型钩子（type=prompt 条目，LLM 执行体；统一存储后就是 Stop 事件里
// 的 prompt 型 hook——方言校验矩阵见 parse_validates_hook_entry_shapes）
// ---------------------------------------------------------------------------

/// 桥级 e2e：hooks.json 圈定 Stop 组混排（1 command + 2 prompt）→
/// load_from_dir → on_turn_end：shell 先跑（marker 计数），prompt 按存储序
/// 拼接 Inject；无钩子会话照常 Stop。
#[tokio::test]
async fn bridge_turn_end_injects_seeded_prompt_hook() {
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("ws");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();

    let marker = proj.join("turn_end.txt");
    let doc = serde_json::json!({
        "hooks": {
            "Stop": [
                {
                    "scope": {"sessions": ["s-loop"]},
                    "hooks": [
                        {"type": "command", "command": append_cmd(&marker, "shell")},
                        {"type": "prompt", "prompt": "继续检查代码"},
                        {"type": "prompt", "prompt": "确认没有问题"}
                    ]
                }
            ]
        }
    });
    std::fs::write(cfg.join("hooks.json"), doc.to_string()).unwrap();

    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());
    let mk_end = |key: &str| HookTurnEnd {
        session_key: key.to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        final_content: "done".to_string(),
        stop_hook_active: false,
    };
    // WEB 前缀剥 sid（桥 lookup 双形态之一）。
    match bridge
        .on_turn_end(&mk_end("agent:main:session:s-loop"))
        .await
    {
        crate::hooks::TurnEndDecision::Inject { prompt } => {
            assert_eq!(prompt, "继续检查代码\n\n确认没有问题", "按存储序拼接");
        }
        other => panic!("expected Inject, got {other:?}"),
    }
    // 同一 on_turn_end 里 shell 先行：混排组的 command 条目真跑了（一次）。
    assert_eq!(
        marker_lines(&marker),
        1,
        "混排组内 command 条目先于注入执行"
    );

    // 无钩子会话照常 Stop。
    assert_eq!(
        bridge
            .on_turn_end(&mk_end("agent:main:session:s-other"))
            .await,
        crate::hooks::TurnEndDecision::Stop
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 优先级：shell Stop 钩子拦截（exit 2 → Continue）压过 prompt 注入
///——shell 全放行后才查 prompt 条目（同一 hooks.json 内两型并存）。
#[tokio::test]
async fn shell_continue_takes_precedence_over_prompt_inject() {
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("ws");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();

    // 同一 hooks.json：全局组永远 exit 2 的 Stop shell 钩子（桥自己负责
    // cmd/sh 包裹）+ s-mix 圈定 prompt 组。
    #[cfg(windows)]
    let cmd = "cmd /c exit 2".to_string();
    #[cfg(not(windows))]
    let cmd = "exit 2".to_string();
    let doc = serde_json::json!({
        "hooks": {
            "Stop": [
                {"hooks": [{"type": "command", "command": cmd}]},
                {
                    "scope": {"sessions": ["s-mix"]},
                    "hooks": [{"type": "prompt", "prompt": "不该被注入"}]
                }
            ]
        }
    });
    std::fs::write(cfg.join("hooks.json"), doc.to_string()).unwrap();

    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());
    let end = HookTurnEnd {
        session_key: "agent:main:session:s-mix".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        final_content: "done".to_string(),
        stop_hook_active: false,
    };
    match bridge.on_turn_end(&end).await {
        crate::hooks::TurnEndDecision::Continue { .. } => {
            // shell 拦截优先（Continue 进 agents.turn_end_continues 预算），
            // prompt 注入被压住。
        }
        other => panic!("shell exit 2 must Continue before prompt check, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// purge_session_hooks 同步摘 prompt 注入面（会话死后注入即时消失；统一
/// 存储下内存态同步反映盘上摘除结果）。
#[tokio::test]
async fn purge_removes_prompt_hooks_from_bridge_memory() {
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("ws");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();

    let doc = serde_json::json!({
        "hooks": {
            "Stop": [
                {
                    "scope": {"sessions": ["s-doomed"]},
                    "hooks": [{"type": "prompt", "prompt": "永远循环"}]
                }
            ]
        }
    });
    std::fs::write(cfg.join("hooks.json"), doc.to_string()).unwrap();

    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());
    let end = HookTurnEnd {
        session_key: "agent:main:session:s-doomed".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        final_content: "done".to_string(),
        stop_hook_active: false,
    };
    assert!(matches!(
        bridge.on_turn_end(&end).await,
        crate::hooks::TurnEndDecision::Inject { .. }
    ));

    // purge 后内存注入面即时摘除（不等热更）。
    bridge.purge_session_hooks("agent:main:session:s-doomed");
    assert_eq!(
        bridge.on_turn_end(&end).await,
        crate::hooks::TurnEndDecision::Stop,
        "purge 后 prompt 注入面消失"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261128-010 回归锁：`purge_session_hooks` 必须持 [`HOOKS_FILE_LOCK`]
/// 才调 `remove_session_scopes_locked`（`_locked` 契约 = 调用方已持锁）。
/// 锁被占用时 purge 必须阻塞等待，不得绕过锁直接 RMW——否则与 Dashboard
/// hooks.set / agent `hooks` 工具并发时，purge 的陈旧读-写覆盖刚写入的
/// 钩子（丢失更新）。占锁窗口内其他测试无法抢到全局锁，断言确定性成立。
#[test]
fn purge_session_hooks_waits_for_hooks_file_lock() {
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("ws");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(
        cfg.join("hooks.json"),
        serde_json::json!({
            "hooks": {
                "Stop": [
                    {
                        "scope": {"sessions": ["s-gone"]},
                        "hooks": [{"type": "command", "command": "echo gone"}]
                    }
                ]
            }
        })
        .to_string(),
    )
    .unwrap();
    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());

    // 占住 HOOKS_FILE_LOCK（模拟并发 RMW 进行中）。
    let guard = super::lock_hooks_file();

    // 后台线程跑 purge：修复后阻塞在锁上（done 不置位）；修复前绕锁写盘。
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_t = done.clone();
    let h = std::thread::spawn(move || {
        bridge.purge_session_hooks("agent:main:session:s-gone");
        done_t.store(true, std::sync::atomic::Ordering::SeqCst);
    });

    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(
        !done.load(std::sync::atomic::Ordering::SeqCst),
        "HOOKS_FILE_LOCK 被占用时 purge 不得绕过锁完成写盘（_locked 契约）"
    );
    let text = std::fs::read_to_string(cfg.join("hooks.json")).unwrap();
    assert!(
        text.contains("s-gone"),
        "锁占用期间 hooks.json 不得被 purge 改写"
    );

    drop(guard);
    h.join().unwrap();
    let text = std::fs::read_to_string(cfg.join("hooks.json")).unwrap();
    assert!(!text.contains("s-gone"), "锁释放后 purge 应完成摘除");
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261204-005 回归锁：purge 的死者集合须双形态——完整 session_key 圈定
/// 条目在会话终结时同批摘除。分发层（matches_session）对完整键条目按
/// `s == session_key` 命中（活会话有效），purge 单形态（只放裸 sid）会让完整键
/// 条目拖过 SessionEnd 存活到下次启动对账。
#[tokio::test]
async fn purge_removes_full_key_scoped_hooks() {
    let dir = tempdir();
    let cfg = dir.join("config");
    let proj = dir.join("ws");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&proj).unwrap();

    let doc = serde_json::json!({
        "hooks": {
            "Stop": [
                {
                    "scope": {"sessions": ["agent:main:session:s-doomed"]},
                    "hooks": [{"type": "prompt", "prompt": "永远循环"}]
                }
            ]
        }
    });
    std::fs::write(cfg.join("hooks.json"), doc.to_string()).unwrap();

    let bridge = CcHookBridge::load_from_dir(&cfg, proj.clone());
    let end = HookTurnEnd {
        session_key: "agent:main:session:s-doomed".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        final_content: "done".to_string(),
        stop_hook_active: false,
    };
    // 前提：分发层双形态命中——完整键圈定条目对活会话有效。
    assert!(matches!(
        bridge.on_turn_end(&end).await,
        crate::hooks::TurnEndDecision::Inject { .. }
    ));

    bridge.purge_session_hooks("agent:main:session:s-doomed");
    assert_eq!(
        bridge.on_turn_end(&end).await,
        crate::hooks::TurnEndDecision::Stop,
        "purge 后完整键圈定条目也须摘除（BUG-20261204-005）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// BUG-20261205-055 回归锁：手放 h<usize::MAX> 工具专属组 → add_session_hook
// 诚实 Err（旧形态 max+1 debug panic / release 回绕 h0 撞 id，按 id 删钩子误删）。
#[test]
fn add_session_hook_overflow_id_errs() {
    let dir = tempdir();
    let cfg = dir.join("config");
    std::fs::create_dir_all(&cfg).unwrap();
    let doc = serde_json::json!({
        "hooks": {
            "PreToolUse": [
                {
                    "scope": {"sessions": ["s-9"]},
                    "hooks": [{
                        "type": "command",
                        "command": "echo x",
                        "id": format!("h{}", usize::MAX),
                    }]
                }
            ]
        }
    });
    std::fs::write(cfg.join("hooks.json"), doc.to_string()).unwrap();
    let err = super::add_session_hook(&cfg, "s-9", "PreToolUse", "", "echo y", "", None)
        .expect_err("耗尽必须诚实 Err");
    assert!(err.contains("耗尽"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261213-020：hook 超时必须**树杀**——`cmd /C` shim 只被
/// kill_on_drop 收走，孙进程（hook 脚本本体）会孤儿化继续跑。夹具：命令
/// 拉 powershell（命令行带唯一标记）长睡，超时后按标记查 CIM——孙进程
/// 必须已不在。
#[cfg(windows)]
#[tokio::test]
async fn hook_timeout_kills_process_tree() {
    let marker = format!(
        "nb-hook-tree-{:x}-{:x}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let command = format!("powershell -NoProfile -Command \"'{marker}'; Start-Sleep -Seconds 90\"");
    let outcome =
        crate::cc_hooks::run_hook_script(&command, 3, "{}", std::path::Path::new(".")).await;
    assert!(outcome.timed_out, "outcome: {:?}", outcome);
    // 先清场再断言（红跑也不留孤儿）。
    let leftovers = pids_with_marker(&marker).await;
    for pid in &leftovers {
        let _ = tokio::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .creation_flags(0x0800_0000)
            .status()
            .await;
    }
    assert!(
        leftovers.is_empty(),
        "hook 超时后孙进程必须已被树杀，残留 PID: {leftovers:?}"
    );
}

/// 命令行含 `marker` 的存活进程 PID（检测器自身排除——它的命令行也含标记）。
#[cfg(windows)]
async fn pids_with_marker(marker: &str) -> Vec<u32> {
    let script = format!(
        "Get-CimInstance Win32_Process -Filter \"CommandLine LIKE '%{marker}%'\" | ForEach-Object {{ $_.ProcessId }}"
    );
    let child = tokio::process::Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .creation_flags(0x0800_0000)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn detector");
    let self_pid = child.id();
    let out = child.wait_with_output().await.expect("detector output");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse::<u32>().ok())
        .filter(|p| Some(*p) != self_pid)
        .collect()
}
