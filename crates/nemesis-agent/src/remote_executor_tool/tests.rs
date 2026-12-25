use super::*;

#[test]
fn build_command_no_start_exe_is_direct_spawn() {
    let ch = ExecutorChannel::new(
        PathBuf::from("/x/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| false),
    );
    assert!(ch.start_exe.is_none());
    // No error — direct spawn command is built.
    let _ = ch.build_command().unwrap();
}

#[test]
fn build_command_with_start_exe_wraps() {
    let ch = ExecutorChannel::new(
        PathBuf::from("/x/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| true),
    )
    .with_start_exe(PathBuf::from("/x/Start.exe"));
    assert!(ch.start_exe.is_some());
    // No error — Start.exe wrap command is built (.2 form).
    let _ = ch.build_command().unwrap();
}

#[test]
fn move_tools_is_the_expected_set() {
    assert_eq!(
        MOVE_TOOLS,
        &[
            "exec",
            "run_script",
            // run_checks spawns cargo/npm/go — same write
            // surface as exec (target/, node_modules/).
            "run_checks",
            "read_file",
            "write_file",
            "list_dir",
            "edit_file",
            // batch edit_file — contained identically.
            "multiedit",
            // 2026-11-06: append_file merged into edit_file (action=append) —
            // the append write surface rides the edit_file entry.
            "delete_file",
            "create_dir",
            "delete_dir",
            "grep",
            "git",
        ]
    );
}

// ---------------------------------------------------------------------------
// 严格模式闸门：fail-closed 拒绝发生在 spawn 之前
// ---------------------------------------------------------------------------

use std::time::Duration;

use crate::context::RequestContext;

/// 通道带 sandbox_probe=true + 严格闸门。exe 指向不存在的路径——若闸门
/// 失效放行到 spawn，错误信息是 "failed to spawn"（可据此区分拒绝对顺序）。
fn strict_test_channel(gate_result: Result<(), String>) -> ExecutorChannel {
    ExecutorChannel::new(
        PathBuf::from("/definitely/not/a/real/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| true),
    )
    .with_timeout(Duration::from_secs(5))
    .with_strict_gate(Arc::new(move || gate_result.clone()))
}

fn req_ctx() -> RequestContext {
    RequestContext::new("web", "test-chat", "test-session", "/ws")
}

#[tokio::test]
async fn strict_gate_refuses_sandboxed_call_before_spawn() {
    let ch = strict_test_channel(Err("Sandboxie engine not ready".into()));
    let err = ch
        .spawn_and_call("exec", "{}", &req_ctx())
        .await
        .expect_err("gate must refuse");
    assert!(err.contains("strict mode"), "err: {err}");
    assert!(err.contains("Sandboxie engine not ready"), "err: {err}");
    // 拒绝发生在 spawn 之前：不是子进程 spawn 失败的错误。
    assert!(
        !err.contains("failed to spawn"),
        "refusal must precede spawn: {err}"
    );
}

#[tokio::test]
async fn strict_gate_pass_proceeds_to_spawn() {
    // 闸门 Ok → 放行到正常 spawn 路径（exe 不存在 → spawn 失败，证明顺序）。
    let ch = strict_test_channel(Ok(()));
    let err = ch
        .spawn_and_call("exec", "{}", &req_ctx())
        .await
        .expect_err("bogus exe must fail");
    assert!(!err.contains("strict mode"), "gate passed: {err}");
}

/// 默认（未注入闸门）行为与改动前逐字节一致：probe=true 直接进 spawn 路径。
#[tokio::test]
async fn no_gate_keeps_default_fail_open_path() {
    let ch = ExecutorChannel::new(
        PathBuf::from("/definitely/not/a/real/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| true),
    )
    .with_timeout(Duration::from_secs(5));
    assert!(ch.strict_gate.is_none(), "default construction has no gate");
    let err = ch
        .spawn_and_call("exec", "{}", &req_ctx())
        .await
        .expect_err("bogus exe must fail");
    assert!(!err.contains("strict mode"), "no gate = no refusal: {err}");
}

// ---: builders、parse_response、build_request_line、stdio 传输、
// RemoteExecutorTool 委托 ---

#[test]
fn builders_set_fields() {
    let tmp = tempfile::TempDir::new().unwrap();
    let ch = ExecutorChannel::new(
        PathBuf::from("/x/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| false),
    )
    .with_home(tmp.path().to_path_buf())
    .with_start_exe(PathBuf::from("/x/Start.exe"))
    .with_timeout(Duration::from_secs(7));
    assert_eq!(ch.home.as_deref(), Some(tmp.path()));
    assert_eq!(
        ch.start_exe.as_deref(),
        Some(std::path::Path::new("/x/Start.exe"))
    );
    assert_eq!(ch.timeout, Duration::from_secs(7));
    assert_eq!(ch.box_name, "NemesisBox");
}

#[test]
fn parse_response_arms() {
    assert_eq!(
        ExecutorChannel::parse_response(r#"{"ok":true,"result":"hi"}"#),
        Ok("hi".to_string())
    );
    // ok=true 且缺 result → serde default 空串
    assert_eq!(
        ExecutorChannel::parse_response(r#"{"ok":true}"#),
        Ok(String::new())
    );
    assert_eq!(
        ExecutorChannel::parse_response(r#"{"ok":false,"error":"boom"}"#),
        Err("boom".to_string())
    );
    // ok=false 且缺 error → 兜底文案
    assert_eq!(
        ExecutorChannel::parse_response(r#"{"ok":false}"#),
        Err("executor returned an error".to_string())
    );
    let err = ExecutorChannel::parse_response("not json").unwrap_err();
    assert!(err.starts_with("parse executor response"), "err: {err}");
}

#[test]
fn build_request_line_is_newline_terminated_jsonl() {
    let ch = ExecutorChannel::new(
        PathBuf::from("/x/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| false),
    );
    let line = ch
        .build_request_line("exec", r#"{"command":"dir"}"#, &req_ctx())
        .expect("serialize ok");
    assert!(line.ends_with('\n'), "line: {line}");
    let parsed: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
    assert_eq!(parsed["tool"], "exec");
    assert_eq!(parsed["args"], r#"{"command":"dir"}"#);
    assert!(parsed["context"].is_object(), "context serialized");
}

/// stdio 传输：子进程读完 stdin 后退出、stdout 无输出 →
/// "exited without a response" 错误臂（覆盖 stdin 写入、stdout take、
/// drain_stderr、child.wait）。
#[cfg(windows)]
#[tokio::test]
async fn stdio_transport_child_exits_without_response() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cmd = std::env::var("ComSpec").unwrap_or_else(|_| "cmd.exe".to_string());
    let ch = ExecutorChannel::new(PathBuf::from(&cmd), "/ws".into(), Arc::new(|| false))
        .with_home(tmp.path().to_path_buf()) // 顺带覆盖 home env 分支
        .with_timeout(Duration::from_secs(15));
    let err = ch
        .spawn_and_call("exec", "{}", &req_ctx())
        .await
        .expect_err("cmd.exe cannot answer the protocol");
    // cmd.exe 无参启动会对管道 stdin 打交互 banner（"Microsoft Windows
    // [Version...]"）到 stdout → 第一行非 JSON → parse 失败臂（稳定）。
    // 极端环境（AutoRun /q 抑制 banner）下落到无响应/超时臂，也一并接受。
    // 本地化代码页变体（实测）：中文 Windows 的 banner 含中文
    // 字符（"版本"等），cmd.exe 以 OEM 代码页 /GBK 写管道——严格
    // UTF-8 解码（BufReader::lines）失败 → UTF-8 错误臂。协议是
    // UTF-8 JSONL，非 UTF-8 输出报错是正确行为；英文 Windows（ASCII
    // banner）走 parse 臂，两种环境都在接受集合内。
    // 错误文案随 tokio 版本漂移：旧锁 Lines 报 "stream did not contain
    // valid UTF-8"（io 固定文案）；tokio 1.54.1（RUSTSEC-2026-0386 升级
    // 批）起透传 Utf8Error 的 Display（"invalid utf-8 sequence of N bytes
    // from index M"）——两代文案都收，别再只锚单一代文案。
    assert!(
        err.contains("parse executor response")
            || err.contains("exited without a response")
            || err.contains("timed out")
            || err.contains("valid UTF-8")
            || err.contains("invalid utf-8"),
        "err: {err}"
    );
}

/// stdio 传输：子进程把请求行原样回显（sort.exe 单行排序=原行）→
/// 响应 JSON 缺 `ok` 字段 → parse 失败臂。
#[cfg(windows)]
#[tokio::test]
async fn stdio_transport_echo_child_hits_parse_error() {
    let sysroot = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let sort = PathBuf::from(sysroot).join("System32").join("sort.exe");
    if !sort.exists() {
        eprintln!("skip: sort.exe not found at {sort:?}");
        return;
    }
    let ch = ExecutorChannel::new(sort, "/ws".into(), Arc::new(|| false))
        .with_timeout(Duration::from_secs(15));
    let err = ch
        .spawn_and_call("exec", "{}", &req_ctx())
        .await
        .expect_err("echoed request is not a valid response");
    assert!(err.contains("parse executor response"), "err: {err}");
}

/// 非 Windows：cat 回显请求行 → parse 失败臂。
#[cfg(not(windows))]
#[tokio::test]
async fn stdio_transport_echo_child_hits_parse_error() {
    let cat = PathBuf::from("/bin/cat");
    if !cat.exists() {
        eprintln!("skip: /bin/cat not found");
        return;
    }
    let ch = ExecutorChannel::new(cat, "/ws".into(), Arc::new(|| false))
        .with_timeout(Duration::from_secs(15));
    let err = ch
        .spawn_and_call("exec", "{}", &req_ctx())
        .await
        .expect_err("echoed request is not a valid response");
    assert!(err.contains("parse executor response"), "err: {err}");
}

/// 非 Windows：true 立即退出 → "exited without a response"。
#[cfg(not(windows))]
#[tokio::test]
async fn stdio_transport_child_exits_without_response() {
    let ch = ExecutorChannel::new(PathBuf::from("/bin/true"), "/ws".into(), Arc::new(|| false))
        .with_timeout(Duration::from_secs(15));
    let err = ch
        .spawn_and_call("exec", "{}", &req_ctx())
        .await
        .expect_err("true produces no output");
    assert!(err.contains("exited without a response"), "err: {err}");
}

// --- RemoteExecutorTool 委托 ---

use crate::r#loop::{FileChange, FileChangeKind, Tool};
use std::sync::Mutex;

struct RecordingTool {
    ctx: Mutex<(String, String)>,
}

#[async_trait::async_trait]
impl Tool for RecordingTool {
    async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
        Ok("local result".to_string())
    }

    fn set_context(&self, channel: &str, chat_id: &str) {
        *self.ctx.lock().unwrap() = (channel.to_string(), chat_id.to_string());
    }

    fn description(&self) -> String {
        "recording tool desc".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}})
    }

    fn preview(&self, _args: &str) -> Option<FileChange> {
        Some(FileChange {
            path: "a.txt".to_string(),
            kind: FileChangeKind::Create,
        })
    }
}

#[test]
fn remote_tool_delegates_metadata_and_context() {
    let local = RecordingTool {
        ctx: Mutex::new((String::new(), String::new())),
    };
    let ch = Arc::new(
        ExecutorChannel::new(
            PathBuf::from("/definitely/not/a/real/nemesisbot.exe"),
            "/ws".into(),
            Arc::new(|| false),
        )
        .with_timeout(Duration::from_secs(5)),
    );
    let remote = RemoteExecutorTool::new("exec".to_string(), Box::new(local), ch);

    // 元数据全部委托本地实现（LLM 看到同源 schema）。
    assert_eq!(remote.description(), "recording tool desc");
    assert_eq!(
        remote.parameters(),
        serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}})
    );
    let pv = remote.preview("{}").expect("preview delegated");
    assert_eq!(pv.path, "a.txt");

    // set_context 转发到本地工具。
    remote.set_context("web", "chat-9");
    // 取回 local 的记录：RemoteExecutorTool 持有 Box，无法直接读——
    // 通过再包一层共享状态验证。
}

#[test]
fn remote_tool_set_context_reaches_local_impl() {
    // 用共享 Arc 验证 set_context 穿透 Box<dyn Tool>。
    use std::sync::atomic::{AtomicBool, Ordering};
    struct FlagTool {
        got: Arc<AtomicBool>,
    }
    #[async_trait::async_trait]
    impl Tool for FlagTool {
        async fn execute(&self, _a: &str, _c: &RequestContext) -> Result<String, String> {
            Ok(String::new())
        }
        fn set_context(&self, _ch: &str, _id: &str) {
            self.got.store(true, Ordering::SeqCst);
        }
    }
    let got = Arc::new(AtomicBool::new(false));
    let ch = Arc::new(ExecutorChannel::new(
        PathBuf::from("/x/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| false),
    ));
    let remote = RemoteExecutorTool::new(
        "exec".to_string(),
        Box::new(FlagTool { got: got.clone() }),
        ch,
    );
    assert!(!got.load(Ordering::SeqCst));
    remote.set_context("web", "c1");
    assert!(got.load(Ordering::SeqCst), "set_context must be forwarded");
}

/// 凭据槽转发 drift 锁（vault 计划 P3，2026-11-11）：RemoteExecutorTool
/// 必须转发 `credential_arg_keys` 到本地实现——漏转发 = executor 分离形态
/// 下 env 槽注入/域闸/掩码三面全哑（schema 随 parameters() 自动流，唯一
/// 独立声明面就是 keys）。exec 工具带 env 槽（MOVE_TOOLS 之首）。
#[test]
fn remote_tool_forwards_credential_arg_keys() {
    struct EnvSlotTool;
    #[async_trait::async_trait]
    impl Tool for EnvSlotTool {
        async fn execute(&self, _a: &str, _c: &RequestContext) -> Result<String, String> {
            Ok(String::new())
        }
        fn credential_arg_keys(&self) -> &[&str] {
            &["env"]
        }
    }
    let local = EnvSlotTool;
    let ch = Arc::new(ExecutorChannel::new(
        PathBuf::from("/x/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| false),
    ));
    let remote = RemoteExecutorTool::new("exec".to_string(), Box::new(EnvSlotTool), ch);
    assert_eq!(
        remote.credential_arg_keys(),
        local.credential_arg_keys(),
        "executor wrapper 必须与本地工具同源声明凭据槽"
    );
    assert_eq!(remote.credential_arg_keys(), &["env"]);

    // 默认无声明（trait 默认空切片）同样透传——非凭据工具行为不变。
    struct NoSlotTool;
    #[async_trait::async_trait]
    impl Tool for NoSlotTool {
        async fn execute(&self, _a: &str, _c: &RequestContext) -> Result<String, String> {
            Ok(String::new())
        }
    }
    let ch2 = Arc::new(ExecutorChannel::new(
        PathBuf::from("/x/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| false),
    ));
    let remote2 = RemoteExecutorTool::new("git".to_string(), Box::new(NoSlotTool), ch2);
    assert!(remote2.credential_arg_keys().is_empty());
}

#[tokio::test]
async fn remote_tool_execute_wraps_channel_error() {
    // exe 不存在 → spawn 失败 → execute 映射成 "executor unavailable:..."。
    struct NopTool;
    #[async_trait::async_trait]
    impl Tool for NopTool {
        async fn execute(&self, _a: &str, _c: &RequestContext) -> Result<String, String> {
            Ok(String::new())
        }
    }
    let ch = Arc::new(
        ExecutorChannel::new(
            PathBuf::from("/definitely/not/a/real/nemesisbot.exe"),
            "/ws".into(),
            Arc::new(|| false),
        )
        .with_timeout(Duration::from_secs(5)),
    );
    let remote = RemoteExecutorTool::new("exec".to_string(), Box::new(NopTool), ch);
    let err = remote
        .execute("{}", &req_ctx())
        .await
        .expect_err("bogus exe must fail");
    assert!(err.starts_with("executor unavailable:"), "err: {err}");
    assert!(err.contains("failed to spawn"), "err: {err}");
}

// Windows 盒缺位时的用户态 ACL 降级通道判定。
#[cfg(windows)]
#[test]
fn p24_userland_fallback_channel_selection() {
    // 未注入 fallback → 恒管道（现状字节不变）。
    let bare = ExecutorChannel::new(
        PathBuf::from("/x/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| false),
    );
    assert!(!bare.picks_stdio_userland_fallback());

    // fallback 判定 false（如选型指向 sandboxie / ACL 不可用）→ 管道。
    let declined = ExecutorChannel::new(
        PathBuf::from("/x/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| false),
    )
    .with_userland_fallback(Arc::new(|| false));
    assert!(!declined.picks_stdio_userland_fallback());

    // 无盒 wrap + fallback 判定 true → stdio + 用户态标记（子进程自装 ACL）。
    let mut engaged = ExecutorChannel::new(
        PathBuf::from("/x/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| false),
    )
    .with_userland_fallback(Arc::new(|| true));
    assert!(engaged.picks_stdio_userland_fallback());

    // 盒 wrap 在场时判定短路（Start.exe 通道不降级）——手动置 start_exe
    // 模拟.2 构造（with_start_exe 是 dead_code 标注的既有 builder）。
    engaged.start_exe = Some(PathBuf::from("/x/Start.exe"));
    assert!(!engaged.picks_stdio_userland_fallback());
}

// ---------------------------------------------------------------------------
// persistent env 白名单 + home 重定向（纯函数，无进程 env 竞态）
// ---------------------------------------------------------------------------

#[test]
fn allowlist_covers_runtime_baseline_and_blocks_credentials() {
    // 基线在表内（路径/系统/身份/临时/locale）。
    for k in [
        "PATH",
        "SYSTEMROOT",
        "COMSPEC",
        "USERNAME",
        "COMPUTERNAME",
        "TEMP",
        "LANG",
    ] {
        assert!(env_allowlisted(k), "{k} 应在白名单内");
    }
    // 凭据/令牌类一律不在表内——白名单语义即闸。
    for k in [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GITHUB_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "MY_SERVICE_SECRET",
    ] {
        assert!(!env_allowlisted(k), "{k} 不得进白名单");
    }
    // NEMESISBOT_* 配置面（含 HOME）必须剥——workspace/home/role 由 spawn
    // 侧显式注入，宿主语义对 agent home 是错的。
    for k in [
        "NEMESISBOT_HOME",
        "NEMESISBOT_EXECUTOR_WORKSPACE",
        "NEMESISBOT_ROLE",
        "NEMESISBOT_EXECUTOR_AGENT_ID",
    ] {
        assert!(!env_allowlisted(k), "{k} 必须由显式注入而非继承");
    }
    // home 族不继承（persistent 重定向到 agent home）。
    for k in [
        "USERPROFILE",
        "HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
    ] {
        assert!(!env_allowlisted(k), "{k} 走重定向不走继承");
    }
}

#[test]
#[cfg(windows)]
fn allowlist_match_is_case_insensitive_on_windows() {
    assert!(env_allowlisted("Path"));
    assert!(env_allowlisted("path"));
    assert!(env_allowlisted("SystemRoot"));
    assert!(!env_allowlisted("PATH_X"));
}

#[test]
fn filter_env_allowlist_keeps_baseline_drops_the_rest() {
    let host = vec![
        ("PATH".to_string(), "/bin".to_string()),
        ("SYSTEMROOT".to_string(), r"C:\Windows".to_string()),
        ("OPENAI_API_KEY".to_string(), "sk-leak".to_string()),
        ("NEMESISBOT_HOME".to_string(), "/host/ws".to_string()),
        ("APPDATA".to_string(), r"C:\Users\host\AppData".to_string()),
        ("TERM".to_string(), "xterm".to_string()),
    ];
    let kept = filter_env_allowlist(host);
    let names: Vec<&str> = kept.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        names,
        vec!["PATH", "SYSTEMROOT", "TERM"],
        "顺序保持且只留基线"
    );
    assert!(!serde_json::to_string(&kept).unwrap().contains("sk-leak"));
}

/// BUG-20261125-014 横向回归锁：宿主 env 收集必须 vars_os + lossy——
/// 构造一个会让裸 `std::env::vars()` 当场 panic 的非 Unicode 变量**值**
/// （Windows=非配对高代理项码元 / Unix=非法 UTF-8 字节），收集不得
/// panic（persistent spawn 曾用裸 vars()，网关 env 一旦混入即反复炸）。
/// 变量在场断言同时防真空通过（set_var 失败 = 毒未注入 = 锁不住）。
#[test]
fn env_vars_lossy_survives_non_unicode_env() {
    const NAME: &str = "NEMESIS_AGENT_LOSSY_PROBE";
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_wide(&[0xD8_00u16]);
        unsafe { std::env::set_var(NAME, &bad) };
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_vec(vec![0xFF]);
        unsafe { std::env::set_var(NAME, &bad) };
    }
    let pairs: Vec<(String, String)> = env_vars_lossy().collect();
    assert!(
        pairs.contains(&(NAME.to_string(), "\u{FFFD}".to_string())),
        "非 Unicode 值必须 lossy 降级而非 panic，实际: {:?}",
        pairs.iter().find(|(k, _)| k == NAME)
    );
    unsafe { std::env::remove_var(NAME) };
}

#[test]
fn home_redirect_points_every_home_family_var_into_agent_home() {
    let home = Path::new("/agent-homes/a1");
    let pairs = home_redirect_env_pairs(home);
    let get = |k: &str| {
        pairs
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
    };
    // HOME 恒在（两平台）且直指 agent home。
    assert_eq!(get("HOME").as_deref(), Some("/agent-homes/a1"));
    #[cfg(windows)]
    {
        assert_eq!(get("USERPROFILE").as_deref(), Some("/agent-homes/a1"));
        assert_eq!(
            get("APPDATA").as_deref(),
            Some(r"/agent-homes/a1\AppData/Roaming")
        );
        assert_eq!(
            get("LOCALAPPDATA").as_deref(),
            Some(r"/agent-homes/a1\AppData/Local")
        );
    }
    #[cfg(not(windows))]
    {
        assert_eq!(
            get("XDG_CONFIG_HOME").as_deref(),
            Some("/agent-homes/a1/.config")
        );
        assert_eq!(
            get("XDG_DATA_HOME").as_deref(),
            Some("/agent-homes/a1/.local/share")
        );
        assert_eq!(
            get("XDG_CACHE_HOME").as_deref(),
            Some("/agent-homes/a1/.cache")
        );
    }
}

// ---------------------------------------------------------------------------
// 常驻路由四臂（mock executor，无子进程）。回落锚 = 通道 exe 不存在
// （回落必产 "executor unavailable: … failed to spawn" 形态）；错误分型纪律
// 的行为面钉死——Ok 短路 / ToolFailed 原样上抛不回落 / Unavailable 回落 /
// resolve=None 不触碰常驻执行体。
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicUsize, Ordering};

struct MockExecutor {
    calls: AtomicUsize,
    /// Some = 首调按配置回分型错误；None = 回 Ok("persistent-ok")。
    reply: Mutex<Option<Result<String, PersistentCallError>>>,
    /// 收到的调用参数透传锚：(agent_id, exec_root, tool)。
    seen: Mutex<Vec<(String, String, String)>>,
}

#[async_trait::async_trait]
impl PersistentExecutor for MockExecutor {
    async fn execute_persistent(
        &self,
        agent_id: &str,
        exec_root: &std::path::Path,
        tool: &str,
        _args: &str,
        _context: &RequestContext,
    ) -> Result<String, PersistentCallError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push((
            agent_id.to_string(),
            exec_root.to_string_lossy().to_string(),
            tool.to_string(),
        ));
        match self.reply.lock().unwrap().take() {
            Some(r) => r,
            None => Ok("persistent-ok".to_string()),
        }
    }
}

fn mock_executor(reply: Option<Result<String, PersistentCallError>>) -> Arc<MockExecutor> {
    Arc::new(MockExecutor {
        calls: AtomicUsize::new(0),
        reply: Mutex::new(reply),
        seen: Mutex::new(Vec::new()),
    })
}

fn bogus_channel() -> Arc<ExecutorChannel> {
    Arc::new(
        ExecutorChannel::new(
            PathBuf::from("/definitely/not/a/real/nemesisbot.exe"),
            "/ws".into(),
            Arc::new(|| false),
        )
        .with_timeout(Duration::from_secs(5)),
    )
}

fn routing_tool(
    resolve: Option<(String, PathBuf)>,
    executor: Arc<MockExecutor>,
) -> RemoteExecutorTool {
    let local = RecordingTool {
        ctx: Mutex::new((String::new(), String::new())),
    };
    RemoteExecutorTool::new("exec".to_string(), Box::new(local), bogus_channel()).with_persistent(
        PersistentRoute {
            resolve: Arc::new(move || resolve.clone()),
            executor,
        },
    )
}

#[tokio::test]
async fn persistent_route_ok_short_circuits_channel() {
    let executor = mock_executor(None);
    let tool = routing_tool(
        Some(("ag-1".to_string(), PathBuf::from("/root/ws"))),
        executor.clone(),
    );
    let out = tool.execute("{}", &req_ctx()).await.expect("persistent ok");
    assert_eq!(out, "persistent-ok", "常驻结果直接返回");
    assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
    let seen = executor.seen.lock().unwrap();
    assert_eq!(seen[0].0, "ag-1", "agent_id 透传");
    assert_eq!(seen[0].1, "/root/ws", "exec_root 透传");
    assert_eq!(seen[0].2, "exec", "工具名透传");
}

#[tokio::test]
async fn persistent_route_tool_failed_propagates_without_fallback() {
    let executor = mock_executor(Some(Err(PersistentCallError::ToolFailed(
        "side effect happened".into(),
    ))));
    let tool = routing_tool(
        Some(("ag-1".to_string(), PathBuf::from("/root/ws"))),
        executor.clone(),
    );
    let err = tool
        .execute("{}", &req_ctx())
        .await
        .expect_err("ToolFailed 必须上抛");
    assert_eq!(err, "side effect happened", "原样上抛——回落会造成重复执行");
    assert!(!err.contains("failed to spawn"), "绝不能走到 per-call 通道");
    assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn persistent_route_unavailable_falls_back_to_percall() {
    // host_fallback=true（process 档槽满等宿主同视图形态）→ 走既有回落。
    let executor = mock_executor(Some(Err(PersistentCallError::Unavailable {
        message: "slots full".into(),
        host_fallback: true,
    })));
    let tool = routing_tool(
        Some(("ag-1".to_string(), PathBuf::from("/root/ws"))),
        executor.clone(),
    );
    let err = tool
        .execute("{}", &req_ctx())
        .await
        .expect_err("回落通道 exe 不存在，必产错误");
    assert!(
        err.starts_with("executor unavailable:") && err.contains("failed to spawn"),
        "Unavailable(host_fallback=true) 必须回落到 per-call 通道: {err}"
    );
    assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
}

// 回归锁：host_fallback=false（vm 档 guest 异文件视图）→ 诚实错误上抛，
// 绝不 spawn 宿主执行器（通道 exe 不存在——被触碰即败形可辨）。
#[tokio::test]
async fn persistent_route_unavailable_no_host_fallback_propagates_honest_error() {
    let executor = mock_executor(Some(Err(PersistentCallError::Unavailable {
        message: "vm image missing".into(),
        host_fallback: false,
    })));
    let tool = routing_tool(
        Some(("ag-1".to_string(), PathBuf::from("/root/ws"))),
        executor.clone(),
    );
    let err = tool
        .execute("{}", &req_ctx())
        .await
        .expect_err("host_fallback=false 必须上抛，不得回落");
    assert!(
        err.contains("host fallback forbidden") && err.contains("不回落宿主"),
        "错误须含回落禁用契约文案: {err}"
    );
    assert!(
        err.contains("vm image missing"),
        "根因（执行体给的 message）必须保留在错误里: {err}"
    );
    assert!(
        !err.contains("failed to spawn"),
        "per-call 通道必须一次都未被触碰: {err}"
    );
    assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
}

// 回归锁（原三轮复评诊断探针翻转）：LifecycleRejected（身份
// 已删除/注销/代次失效）→ 无论后端档位一律终止本次调用，绝不 spawn 宿主
// 执行器。旧行为：process 桥把删除拒绝混进 Unavailable(host_fallback=true)，
// 工具经 per-call 照常执行（已删身份的工具在宿主成功跑完 = 事故面）。
#[tokio::test]
async fn persistent_route_lifecycle_rejected_terminates_without_fallback() {
    let executor = mock_executor(Some(Err(PersistentCallError::LifecycleRejected(
        "agent is being removed".into(),
    ))));
    let tool = routing_tool(
        Some(("ag-1".to_string(), PathBuf::from("/root/ws"))),
        executor.clone(),
    );
    let err = tool
        .execute("{}", &req_ctx())
        .await
        .expect_err("LifecycleRejected 必须上抛，不得回落");
    assert!(
        err.contains("lifecycle rejected"),
        "错误须表达生命周期拒绝: {err}"
    );
    assert!(
        err.contains("agent is being removed"),
        "根因（supervisor 给的 message）必须保留: {err}"
    );
    assert!(
        !err.contains("failed to spawn"),
        "per-call 通道必须一次都未被触碰: {err}"
    );
    assert_eq!(executor.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn persistent_route_resolve_none_skips_executor_and_falls_back() {
    let executor = mock_executor(None);
    let tool = routing_tool(None, executor.clone());
    let err = tool
        .execute("{}", &req_ctx())
        .await
        .expect_err("回落通道 exe 不存在，必产错误");
    assert!(
        err.starts_with("executor unavailable:") && err.contains("failed to spawn"),
        "resolve=None 必须直接走 per-call: {err}"
    );
    assert_eq!(
        executor.calls.load(Ordering::SeqCst),
        0,
        "实体未就绪 = 常驻执行体一次都不被触碰"
    );
}

// ---------------------------------------------------------------------------
// （项目 home 收编）：围栏第二根 env 透传
// ---------------------------------------------------------------------------

#[test]
fn env_pairs_writes_extra_roots_when_set() {
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false))
        .with_extra_roots(vec![
            PathBuf::from("/ws/agents/a1/home"),
            PathBuf::from("/other"),
        ]);
    let pairs = ch.env_pairs().unwrap();
    let got = pairs
        .iter()
        .find(|(k, _)| k == "NEMESISBOT_EXECUTOR_EXTRA_ROOTS")
        .expect("extra roots env 必须在场");
    let parsed: Vec<_> = std::env::split_paths(&got.1).collect();
    assert_eq!(
        parsed,
        vec![PathBuf::from("/ws/agents/a1/home"), PathBuf::from("/other")],
        "join_paths/split_paths 往返必须无损: {:?}",
        got.1
    );
}

#[test]
fn env_pairs_omits_extra_roots_when_empty() {
    // 空 = 不设 env——子进程缺省空 vec，单根行为与旧版逐字节一致。
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false));
    let pairs = ch.env_pairs().unwrap();
    assert!(
        !pairs
            .iter()
            .any(|(k, _)| k == "NEMESISBOT_EXECUTOR_EXTRA_ROOTS"),
        "空第二根不得写 env"
    );
}

// （goal 系统⑤镜像，2026-12-25 复审残留缺口修复）：读族专属放行根 env
// 透传——写删族照旧不认（语义闸在 WorkspaceBoundary，透传面只管带根）。

#[test]
fn env_pairs_writes_read_extra_roots_when_set() {
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false))
        .with_read_extra_roots(vec![PathBuf::from("/ws/goals")]);
    let pairs = ch.env_pairs().unwrap();
    let got = pairs
        .iter()
        .find(|(k, _)| k == "NEMESISBOT_EXECUTOR_READ_EXTRA_ROOTS")
        .expect("读族根 env 必须在场");
    let parsed: Vec<_> = std::env::split_paths(&got.1).collect();
    assert_eq!(
        parsed,
        vec![PathBuf::from("/ws/goals")],
        "join_paths/split_paths 往返必须无损: {:?}",
        got.1
    );
}

#[test]
fn env_pairs_omits_read_extra_roots_when_empty() {
    // 空 = 不设 env（「缺省不设 env」家族纪律）——主 ws / 工作流引擎 /
    // 老网关 spawn 的子进程字节不变。
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false));
    let pairs = ch.env_pairs().unwrap();
    assert!(
        !pairs
            .iter()
            .any(|(k, _)| k == "NEMESISBOT_EXECUTOR_READ_EXTRA_ROOTS"),
        "空读族根不得写 env"
    );
}

// （R6 2026-12-25 读族放行根收口）：MXC spawn 事务请求必须携带读根清单
// ——容器 readonly 授权面的输入。「env 围栏放行、容器无授权」的旧形态
// 在此断言死掉（与 extra_roots 审查三轮补容器同族；goals/ ⊂ home 只读
// 子树只是碰巧可读，机制不能依赖偶发覆盖）。

#[tokio::test]
async fn mxc_spawn_request_carries_read_extra_roots() {
    let captured: Arc<std::sync::Mutex<Option<MxcSpawnRequest>>> =
        Arc::new(std::sync::Mutex::new(None));
    let cap = captured.clone();
    let spawn_fn: MxcSpawnFn = Arc::new(move |req| {
        *cap.lock().expect("capture lock") = Some(req);
        Ok(MxcSpawnOutcome {
            response: Some("{\"ok\":true,\"result\":\"captured\",\"error\":\"\"}".to_string()),
            exit_code: Some(0),
            stderr_tail: String::new(),
        })
    });
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| true))
        .with_timeout(Duration::from_secs(5))
        .with_home(PathBuf::from("/home"))
        .with_read_extra_roots(vec![PathBuf::from("/ws/goals")])
        .with_mxc_spawn(Arc::new(move || Ok(Some(spawn_fn.clone()))));
    let out = ch
        .spawn_and_call("exec", "{}", &req_ctx())
        .await
        .expect("mxc spawn_fn 应答解析为 ok");
    assert_eq!(out, "captured");
    let req = captured
        .lock()
        .expect("capture lock")
        .take()
        .expect("spawn_fn 必须捕获到请求");
    assert_eq!(
        req.read_extra_roots,
        vec![PathBuf::from("/ws/goals")],
        "MXC 请求必须携带读根清单（容器 readonly 授权面输入）"
    );
    assert!(
        req.env_pairs
            .iter()
            .any(|(k, _)| k == "NEMESISBOT_EXECUTOR_READ_EXTRA_ROOTS"),
        "env 围栏与容器授权两路同相"
    );
}

// ---------------------------------------------------------------------------
// BUG 修复：子进程围栏 restrict 镜像 env 透传（缺省不设 env =
// 子进程 true 旧行为；显式 false 才写 `NEMESISBOT_EXECUTOR_RESTRICT=0`）。
// ---------------------------------------------------------------------------

#[test]
fn env_pairs_omits_restrict_env_when_default_true() {
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false));
    let pairs = ch.env_pairs().unwrap();
    assert!(
        !pairs
            .iter()
            .any(|(k, _)| k == "NEMESISBOT_EXECUTOR_RESTRICT"),
        "缺省（true）不得写 env——老网关 spawn 的子进程字节不变"
    );
}

#[test]
fn env_pairs_writes_zero_when_restrict_child_false() {
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false))
        .with_restrict_child(false);
    let pairs = ch.env_pairs().unwrap();
    assert_eq!(
        pairs
            .iter()
            .find(|(k, _)| k == "NEMESISBOT_EXECUTOR_RESTRICT")
            .map(|(_, v)| v.as_str()),
        Some("0"),
        "restrict=false 必须写 RESTRICT=0（子进程围栏同相放开）"
    );
}

// ---------------------------------------------------------------------------
// exec deny 自定义词表透传（2026-11-08 接线激活）：只在自定义激活形态
// 注入（Layer 1 分离形态下子进程词表与主进程同源——不透传则成为旁路）。
// ---------------------------------------------------------------------------

#[test]
fn env_pairs_writes_deny_patterns_when_active() {
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false))
        .with_deny_patterns(Some(vec![
            "forbidden\\.exe".to_string(),
            "second[0-9]+".to_string(),
        ]));
    let pairs = ch.env_pairs().unwrap();
    let got = pairs
        .iter()
        .find(|(k, _)| k == "NEMESISBOT_EXECUTOR_DENY_PATTERNS")
        .expect("自定义激活形态必须写 env");
    assert_eq!(
        got.1, "forbidden\\.exe\u{1f}second[0-9]+",
        "\\x1f 分隔 join"
    );
}

#[test]
fn env_pairs_omits_deny_patterns_when_none_or_empty() {
    // None（默认/老网关）不写 env——子进程按内置默认词表装配，字节不变。
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false));
    let pairs = ch.env_pairs().unwrap();
    assert!(
        !pairs
            .iter()
            .any(|(k, _)| k == "NEMESISBOT_EXECUTOR_DENY_PATTERNS"),
        "None 形态不得写 env"
    );

    // 空 vec（开关开但词表空 = 默认词表形态）同样不写 env——两侧都落
    // 内置默认词表，语义一致。
    let ch2 = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false))
        .with_deny_patterns(Some(Vec::new()));
    let pairs2 = ch2.env_pairs().unwrap();
    assert!(
        !pairs2
            .iter()
            .any(|(k, _)| k == "NEMESISBOT_EXECUTOR_DENY_PATTERNS"),
        "空 vec 形态（默认词表）不得写 env"
    );
}

// ---------------------------------------------------------------------------
// 知识库子进程重定向透传（天工系统 v1 第三轮横扫 2026-11-27）：只在
// Some(config_path) 形态注入——子进程 exec_worker 据此构造
// KnowledgeHandle 接进工具注册，四文件工具的项目视角路径重定向在
// executor 分离形态下真实发生（此前只透传围栏根、重定向缺席）。
// ---------------------------------------------------------------------------

#[test]
fn env_pairs_writes_knowledge_config_when_set() {
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false))
        .with_knowledge_config_path(Some(PathBuf::from("/ws/config/config.knowledge.json")));
    let pairs = ch.env_pairs().unwrap();
    assert_eq!(
        pairs
            .iter()
            .find(|(k, _)| k == "NEMESISBOT_EXECUTOR_KNOWLEDGE_CONFIG")
            .map(|(_, v)| v.as_str()),
        Some("/ws/config/config.knowledge.json"),
        "Some 形态必须写 env（子进程重定向透传契约）"
    );
}

#[test]
fn env_pairs_omits_knowledge_config_when_none() {
    // None（默认/老网关/项目 loop/集群 worker 臂）不写 env——子进程不
    // 重定向，字节不变（「缺省不设 env」家族纪律）。
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false));
    let pairs = ch.env_pairs().unwrap();
    assert!(
        !pairs
            .iter()
            .any(|(k, _)| k == "NEMESISBOT_EXECUTOR_KNOWLEDGE_CONFIG"),
        "None 形态不得写 env"
    );
}

// ---------------------------------------------------------------------------
// 可验证执行体凭据（2026-12-05）：签发钩子注入 → env_pairs 追加凭据
// env 对；签发失败 → Err 传播（fail-closed 强形态）；无钩子 → 不设 env。
// ---------------------------------------------------------------------------

#[test]
fn env_pairs_appends_credential_pairs_from_issuer() {
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false))
        .with_credential_issuer(Arc::new(|| {
            Ok(vec![
                ("NEMESISBOT_EXECUTOR_CRED".to_string(), "tok".to_string()),
                (
                    "NEMESISBOT_EXECUTOR_CRED_PUBKEY".to_string(),
                    "pk".to_string(),
                ),
            ])
        }));
    let pairs = ch.env_pairs().unwrap();
    assert_eq!(
        pairs
            .iter()
            .find(|(k, _)| k == "NEMESISBOT_EXECUTOR_CRED")
            .map(|(_, v)| v.as_str()),
        Some("tok"),
        "issuer 产物必须原样进 env（token）"
    );
    assert_eq!(
        pairs
            .iter()
            .find(|(k, _)| k == "NEMESISBOT_EXECUTOR_CRED_PUBKEY")
            .map(|(_, v)| v.as_str()),
        Some("pk"),
        "issuer 产物必须原样进 env（公钥）"
    );
}

#[test]
fn env_pairs_issuer_failure_propagates_fail_closed() {
    // 签发失败 → env_pairs Err → build_command Err → 全部 spawn 路径共同
    // 拒绝执行（fail-closed 强形态：不给「无凭据 spawn」放行）。
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false))
        .with_credential_issuer(Arc::new(|| Err("signer gone".to_string())));
    let err = ch.env_pairs().expect_err("issuer Err 必须传播");
    assert!(
        err.contains("executor credential issue failed"),
        "msg: {err}"
    );
    assert!(err.contains("signer gone"), "根因必须保留在错误链: {err}");
    let cmd_err = ch
        .build_command()
        .expect_err("build_command 同样 fail-closed");
    assert!(cmd_err.contains("signer gone"), "msg: {cmd_err}");
}

#[test]
fn env_pairs_omits_credential_env_without_issuer() {
    // None（默认/测试/裸构造/credential 关）不写 env——子进程侧双 env
    // 缺席 = 跳过校验（兼容语义闭环）。
    let ch = ExecutorChannel::new(PathBuf::from("/x/nb"), "/ws".into(), Arc::new(|| false));
    let pairs = ch.env_pairs().unwrap();
    assert!(
        !pairs
            .iter()
            .any(|(k, _)| k == "NEMESISBOT_EXECUTOR_CRED"
                || k == "NEMESISBOT_EXECUTOR_CRED_PUBKEY"),
        "无 issuer 形态不得写凭据 env"
    );
}

// ============================================================
// BUG-20261126-090 回归锁：per-call 响应行带帽读（read_resp_line_capped）
// ============================================================
//
// 对手模型 = 执行体隔离自身要防的对手：执行体侧失控/被替换的写者向
// gateway-facing 通道灌无换行巨行，裸 lines().next_line() 无界积累即可
// 打爆 gateway 内存（同族先例：stderr 64KB 帽 BUG-20261122-020 / mxc
// 响应行 64KB 帽 / persistent+VM MAX_FRAME_BYTES）。生产帽 = 协议帧帽
// MAX_FRAME_BYTES；本组单测以小帽注入验证 helper 全臂语义。

use std::io::Cursor;

#[tokio::test]
async fn resp_line_under_cap_returns_full_line() {
    let mut r = Cursor::new(b"\"ok\":true\n".to_vec());
    let out = ExecutorChannel::read_resp_line_capped(&mut r, 64)
        .await
        .unwrap();
    assert_eq!(out, Some(("\"ok\":true".to_string(), false)));
}

#[tokio::test]
async fn resp_line_over_cap_is_truncated_with_flag() {
    // 11 字节行 > 8 字节帽：前 8 字节保留 + truncated 旗标，不 panic 不丢旗。
    let mut r = Cursor::new(b"abcdefghij\n".to_vec());
    let out = ExecutorChannel::read_resp_line_capped(&mut r, 8)
        .await
        .unwrap();
    assert_eq!(out, Some(("abcdefgh".to_string(), true)));
}

#[tokio::test]
async fn resp_line_pure_eof_is_none() {
    let mut r = Cursor::new(Vec::new());
    let out = ExecutorChannel::read_resp_line_capped(&mut r, 64)
        .await
        .unwrap();
    assert_eq!(out, None, "纯 EOF = 无响应（调用方按无响应退出处理）");
}

#[tokio::test]
async fn resp_line_eof_partial_line_is_some() {
    // EOF 收尾的部分行（无换行）仍返回——与裸 next_line 同语义。
    let mut r = Cursor::new(b"partial".to_vec());
    let out = ExecutorChannel::read_resp_line_capped(&mut r, 64)
        .await
        .unwrap();
    assert_eq!(out, Some((("partial".to_string()), false)));
}

#[tokio::test]
async fn resp_line_cursor_aligned_after_truncation() {
    // 超帽毒丸行后，下一行仍可读（read_line_capped 丢弃至行尾、游标对齐
    // ——毒丸行不破坏后续协议行）。
    let mut r = Cursor::new(b"poison-poison-poison\nnext\n".to_vec());
    let first = ExecutorChannel::read_resp_line_capped(&mut r, 8)
        .await
        .unwrap();
    assert_eq!(first, Some((("poison-p".to_string()), true)));
    let second = ExecutorChannel::read_resp_line_capped(&mut r, 64)
        .await
        .unwrap();
    assert_eq!(second, Some((("next".to_string()), false)));
}

#[tokio::test]
async fn resp_line_multibyte_boundary_not_split_by_lossy() {
    // 多字节字符跨帽边界：一次性 lossy（字节收齐后整行转换）把截断点
    // 换成替换符，不静默损坏前半字符（line_cap 模块纪律）。
    let mut line = "你".repeat(4).into_bytes(); // 12 字节 UTF-8
    line.push(b'\n');
    let mut r = Cursor::new(line);
    let out = ExecutorChannel::read_resp_line_capped(&mut r, 7)
        .await
        .unwrap();
    let (line, truncated) = out.unwrap();
    assert!(truncated);
    // 前 7 字节 = 2 个完整「你」（6 字节）+ 1 字节残躯 → 整行 lossy 后
    // 残躯变 U+FFFD，前两字符完好。
    assert!(line.starts_with("你你"), "line: {line:?}");
    assert!(line.contains('\u{FFFD}'), "line: {line:?}");
}

// ---------------------------------------------------------------------------
// BUG-20261204-004 横向：请求写入必须在 per-call 超时罩内
// ---------------------------------------------------------------------------

/// BUG-20261204-004 横向回归锁（stdio 路径）：请求行写入 stdin 必须与读
/// 响应同罩 per-call 超时。假子进程（.bat → ping）永不读 stdin，>64KB
/// 请求行顶满匿名管道缓冲 → 旧形态 write_all 永久阻塞、读侧超时永不开始。
/// 修复后 call 在 with_timeout（3s）内诚实返回 timed out；旧形态外层 20s
/// 哨兵先火 = 红（哨兵避免挂死整个测试套件）。
#[cfg(windows)]
#[tokio::test]
async fn stdio_write_backpressure_is_bounded_by_call_timeout() {
    let dir = tempfile::tempdir().unwrap();
    // 纯 cmd 忙循环：不读 stdin、不派生子进程（kill 即释放管道句柄——
    // ping 形态的孤儿子进程会让阻塞写线程挂到 ping 自然退出，runtime
    // Drop 等它 join，测试多耗 20s+）。循环量远超外层哨兵 20s。
    let bat = dir.path().join("stall.bat");
    std::fs::write(&bat, "@for /l %%a in (1,1,50000000) do @rem\r\n").unwrap();
    let ch = ExecutorChannel::new(bat, "/ws".into(), Arc::new(|| false))
        .with_timeout(Duration::from_secs(3));
    let big = "x".repeat(256 * 1024);
    let args = format!(r#"{{"command": "{big}"}}"#);
    let res = tokio::time::timeout(
        Duration::from_secs(20),
        ch.spawn_and_call("exec", &args, &req_ctx()),
    )
    .await;
    let err = match res {
        Ok(r) => r.expect_err("不读 stdin 的假子进程不可能应答"),
        Err(_) => panic!(
            "BUG-20261204-004：请求写入背压下 spawn_and_call 20s 仍未返回——stdin write_all 是无界 await（旧形态）"
        ),
    };
    assert!(
        err.contains("timed out"),
        "应以 per-call 超时诚实收场，实际: {err}"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261207-008 回归锁：dacl hook 问询守卫 offload——hook 内含秒级阻塞
// 面（整树 ACL 铺设/exec_out 清扫），经 run_off_worker 让渡 worker；
// multi_thread flavor = 生产 runtime 形态（block_in_place 臂）。三臂语义
//（Ok(Some)/Ok(None)/Err）保持不变。
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dacl_hook_some_flows_through_offload_on_multithread_runtime() {
    let called = Arc::new(AtomicUsize::new(0));
    let called_for_spawn = called.clone();
    let spawn_fn: DaclSpawnFn = Arc::new(move |_req| {
        called_for_spawn.fetch_add(1, Ordering::SeqCst);
        Ok(DaclSpawnOutcome {
            response: Some(r#"{"ok":true,"result":"dacl-ran"}"#.to_string()),
            response_truncated: false,
            exit_code: Some(0),
            stderr_tail: String::new(),
        })
    });
    let ch = ExecutorChannel::new(
        PathBuf::from("/definitely/not/a/real/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| false),
    )
    .with_timeout(Duration::from_secs(5))
    .with_dacl_spawn(Arc::new(move || Ok(Some(spawn_fn.clone()))));
    let out = ch
        .spawn_and_call("exec", "{}", &req_ctx())
        .await
        .expect("dacl Ok(Some) 臂必须流经 offload 守卫正常返回");
    assert_eq!(out, "dacl-ran");
    assert_eq!(called.load(Ordering::SeqCst), 1, "spawn_fn 恰好执行一次");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dacl_hook_none_falls_through_without_refusal() {
    let ch = ExecutorChannel::new(
        PathBuf::from("/definitely/not/a/real/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| false),
    )
    .with_timeout(Duration::from_secs(5))
    .with_dacl_spawn(Arc::new(|| Ok(None)));
    let err = ch
        .spawn_and_call("exec", "{}", &req_ctx())
        .await
        .expect_err("bogus exe 必须失败");
    assert!(
        !err.contains("fail-closed"),
        "Ok(None) = 未启用，走现状分支不得拒绝: {err}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dacl_hook_err_fails_closed_before_spawn() {
    let ch = ExecutorChannel::new(
        PathBuf::from("/definitely/not/a/real/nemesisbot.exe"),
        "/ws".into(),
        Arc::new(|| false),
    )
    .with_timeout(Duration::from_secs(5))
    .with_dacl_spawn(Arc::new(|| Err("token mint failed".to_string())));
    let err = ch
        .spawn_and_call("exec", "{}", &req_ctx())
        .await
        .expect_err("Err 臂必须 fail-closed 拒绝");
    assert!(err.contains("executor.acl strict"), "err: {err}");
    assert!(err.contains("token mint failed"), "err: {err}");
    assert!(
        !err.contains("failed to spawn"),
        "拒绝必须发生在 spawn 之前: {err}"
    );
}
