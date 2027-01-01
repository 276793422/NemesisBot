//! acp.rs 测试 —— 纯函数映射层 + duplex 全流程协议测试（假驱动，无 LLM）。
//!
//! transport 泛化（serve 收 AsyncRead/AsyncWrite）+ SessionFactory 注入
//! 让协议层不需要真实 agent 装配即可全流程验证：握手 / -32700 / -32601 /
//! 事件流顺序 / 取消 / permission 往返。AcpApprovalManager 的阻塞桥用
//! multi_thread flavor（block_in_place 在 current_thread runtime 会 panic）。
//!
//! 生产装配用例（RealSessionFactory / LoopDriver）持 GLOBAL_STATE_LOCK 跨
//! await（credentials 全局路径 / vault 解析器 / path manager 单例）——
//! 同 nemesisbot/src/tests.rs 顶部先例，tests 域统一豁免该 lint。
#![allow(clippy::await_holding_lock)]

use super::*;
use tokio::io::{AsyncBufReadExt, BufReader, Lines};

// ---------------------------------------------------------------------------
// 纯函数映射
// ---------------------------------------------------------------------------

#[test]
fn tool_kind_mapping_conservative() {
    assert_eq!(map_tool_kind("exec"), "execute");
    assert_eq!(map_tool_kind("exec_async"), "execute");
    assert_eq!(map_tool_kind("read_file"), "read");
    assert_eq!(map_tool_kind("grep"), "read");
    assert_eq!(map_tool_kind("write_file"), "edit");
    assert_eq!(map_tool_kind("edit_file"), "edit");
    assert_eq!(map_tool_kind("web_fetch"), "fetch");
    assert_eq!(map_tool_kind("todowrite"), "think");
    // 认不出的一律 other（客户端按 other 渲染，不会错）。
    assert_eq!(map_tool_kind("mcp_some_unknown_tool"), "other");
    assert_eq!(map_tool_kind(""), "other");
}

// （BUG-20261227-068）OperationType 名形态：审批卡路径（PermissionGate::
// request）的 tool 实参是 auditor 的 operation 名，不是工具名——映射表
// 必须两族都认，否则审批卡 kind 恒 other。
#[test]
fn tool_kind_mapping_operation_names() {
    // execute 族（process_* + system_shutdown/reboot）。
    assert_eq!(map_tool_kind("process_exec"), "execute");
    assert_eq!(map_tool_kind("process_spawn"), "execute");
    assert_eq!(map_tool_kind("process_kill"), "execute");
    assert_eq!(map_tool_kind("system_shutdown"), "execute");
    assert_eq!(map_tool_kind("system_reboot"), "execute");
    // edit 族（写/删/改系统态）。
    assert_eq!(map_tool_kind("file_write"), "edit");
    assert_eq!(map_tool_kind("file_delete"), "edit");
    assert_eq!(map_tool_kind("dir_delete"), "edit");
    assert_eq!(map_tool_kind("registry_write"), "edit");
    assert_eq!(map_tool_kind("system_config"), "edit");
    // read 族。
    assert_eq!(map_tool_kind("file_read"), "read");
    assert_eq!(map_tool_kind("dir_read"), "read");
    assert_eq!(map_tool_kind("registry_read"), "read");
    // fetch 族（网络）。
    assert_eq!(map_tool_kind("network_request"), "fetch");
    assert_eq!(map_tool_kind("network_download"), "fetch");
    assert_eq!(map_tool_kind("network_upload"), "fetch");
    // 真正认不出的 operation 仍 other（哨兵串在此层保持 other，
    // kind 语义化由 gate 按 target 回落承担）。
    assert_eq!(map_tool_kind("guardian_review"), "other");
    assert_eq!(map_tool_kind("policy_escalation"), "other");
    assert_eq!(map_tool_kind("limit_review"), "other");
}

// （BUG-20261227-068 wire 面）审批卡 kind 必须语义化：operation 名直映
// （process_exec→execute）；哨兵 operation（guardian_review 等，映射
// 落 other）按 target（该路径下 = 真实工具名）回落；target 也不可映射
// 时诚实 other。
#[tokio::test(flavor = "multi_thread")]
async fn permission_card_kind_semantic_via_operation_and_target_fallback() {
    let (tx, mut rx) = mpsc::channel::<Value>(16);
    let pending = Arc::new(PendingPermissions::new());
    let gate = Arc::new(PermissionGate::new(
        "s68".to_string(),
        tx,
        Arc::clone(&pending),
    ));

    let ask = |gate: Arc<PermissionGate>, op: &'static str, target: &'static str| {
        let p = Arc::clone(&gate.pending);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert!(p.resolve(
                &format!("perm-{}", p.next_id.load(Ordering::Relaxed) - 1),
                Some(&json!({
                    "outcome": {"outcome": "selected", "optionId": "allow_once"}
                }))
            ));
        });
        // 取当前在飞 id：mint 后计数已 +1，在飞条目 = 计数-1。
        async move {
            gate.request(op, target, "HIGH", "why", Duration::from_secs(5))
                .await
        }
    };

    // 臂1：ABAC ask 路径形态——operation=process_exec，target=命令文本。
    // kind 直映 operation 名 = execute（旧代码此处恒 other）。
    let out = ask(Arc::clone(&gate), "process_exec", "shutdown /a").await;
    assert_eq!(out, PermissionOutcome::Allowed, "臂1 allow 语义锚定");
    let f1 = rx.recv().await.expect("臂1 卡帧");
    assert_eq!(
        f1["params"]["toolCall"]["kind"], "execute",
        "operation 名 process_exec 必须 → execute（BUG-20261227-068）"
    );
    assert_eq!(f1["params"]["toolCall"]["title"], "process_exec");
    assert_eq!(f1["params"]["toolCall"]["rawInput"], "shutdown /a");

    // 臂2：guardian 路径形态——operation=guardian_review（哨兵，直映
    // other），target=真实工具名 exec → 按 target 回落 execute。
    let out = ask(Arc::clone(&gate), "guardian_review", "exec").await;
    assert_eq!(out, PermissionOutcome::Allowed);
    let f2 = rx.recv().await.expect("臂2 卡帧");
    assert_eq!(
        f2["params"]["toolCall"]["kind"], "execute",
        "哨兵 operation + 工具名 target 必须 target 回落 → execute（BUG-20261227-068）"
    );

    // 臂3：哨兵 + target 也不可映射（target=路径文本）→ 诚实 other。
    let out = ask(Arc::clone(&gate), "policy_escalation", "C:/x/y.txt").await;
    assert_eq!(out, PermissionOutcome::Allowed);
    let f3 = rx.recv().await.expect("臂3 卡帧");
    assert_eq!(
        f3["params"]["toolCall"]["kind"], "other",
        "target 不可映射时不得猜 kind，保持 other"
    );
}

// （BUG-20261218-001）会话资产区根接线谓词：必须 = bot home workspace
// （home 派生公式），绝不随会话 cwd（用户真实工作树）走——ACP 的
// workspace_root = cwd，未注入时五族消费（uploads 预取/记忆域/hydrate
// 回退/图片）会把 agents/<id>/home 资产树写进用户项目目录（2026-11-16
// 裁决红线）。cwd ≠ home 形态下两者必须分叉，且结果与 cwd 无关。
#[test]
fn acp_session_home_root_is_home_derived_never_cwd() {
    let home = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let root = acp_session_home_root(home.path());
    assert_eq!(
        root,
        home.path().join("workspace"),
        "资产区根必须 = <home>/workspace（bot 域）"
    );
    assert_ne!(
        root,
        cwd.path().join("workspace"),
        "资产区根不得随会话 cwd（用户真实工作树）走"
    );
    assert!(
        !root.starts_with(cwd.path()),
        "资产区根与编辑器 cwd 彻底无关: {root:?}"
    );
}

#[test]
fn content_blocks_text_join_and_resource_link_degrade() {
    let blocks = vec![
        json!({"type": "text", "text": "看看这个文件"}),
        json!({"type": "resource_link", "uri": "file:///tmp/a.rs", "title": "a.rs"}),
        json!({"type": "text", "text": "再看看"}),
    ];
    let t = content_blocks_to_text(&blocks).unwrap();
    assert_eq!(
        t,
        "看看这个文件\n[引用资源] file:///tmp/a.rs (a.rs)\n再看看"
    );

    // 无 title 用 name；都无就只给 uri。
    let t2 = content_blocks_to_text(&[json!({"type": "resource_link", "uri": "file:///b.txt"})])
        .unwrap();
    assert_eq!(t2, "[引用资源] file:///b.txt");
}

#[test]
fn content_blocks_reject_unadvertised_and_malformed() {
    // image/audio/resource 未宣告（promptCapabilities 全 false）→ 客户端违约。
    for ty in ["image", "audio", "resource"] {
        let err = content_blocks_to_text(&[json!({"type": ty})]).unwrap_err();
        assert!(err.contains(ty), "err should name the block type: {err}");
    }
    assert!(content_blocks_to_text(&[json!({"text": "no type"})]).is_err());
    assert_eq!(content_blocks_to_text(&[]).unwrap_err(), "empty prompt");
}

#[test]
fn validate_cwd_rules() {
    let err = validate_cwd("relative/path").unwrap_err();
    assert!(err.contains("absolute"), "got: {err}");
    let missing = std::env::temp_dir().join("acp-nonexistent-check-tmp");
    let _ = std::fs::remove_dir_all(&missing);
    assert!(validate_cwd(missing.to_str().unwrap()).is_err());
    let dir = tempfile::tempdir().unwrap();
    validate_cwd(dir.path().to_str().unwrap()).unwrap();
}

#[test]
fn stop_reason_and_final_text_mapping() {
    assert_eq!(TurnOutcome::Completed("m".into()).stop_reason(), "end_turn");
    assert_eq!(TurnOutcome::Failed("e".into()).stop_reason(), "refusal");
    assert_eq!(TurnOutcome::Cancelled.stop_reason(), "cancelled");
    assert_eq!(TurnOutcome::Completed("m".into()).final_text(), Some("m"));
    assert_eq!(TurnOutcome::Failed("e".into()).final_text(), Some("e"));
    assert_eq!(TurnOutcome::Cancelled.final_text(), None);
}

#[test]
fn tool_update_payloads_shape() {
    let s = tool_started_update("call-1", "exec", "ls -la");
    assert_eq!(s["sessionUpdate"], "tool_call");
    assert_eq!(s["toolCallId"], "call-1");
    assert_eq!(s["title"], "exec");
    assert_eq!(s["kind"], "execute");
    assert_eq!(s["status"], "in_progress");
    assert_eq!(s["rawInput"], "ls -la");

    let f = tool_finished_update("call-1", true, "ok output");
    assert_eq!(f["sessionUpdate"], "tool_call_update");
    assert_eq!(f["status"], "completed");
    assert_eq!(f["rawOutput"], "ok output");
    let f2 = tool_finished_update("call-2", false, "Tool error: x");
    assert_eq!(f2["status"], "failed");
}

#[test]
fn permission_outcome_parsing() {
    let sel_allow = json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}});
    assert_eq!(
        parse_permission_outcome(&sel_allow),
        Some(PermissionOutcome::Allowed)
    );
    // lenient：客户端硬回 always 变体也按语义收下
    let sel_always = json!({"outcome": {"outcome": "selected", "optionId": "allow_always"}});
    assert_eq!(
        parse_permission_outcome(&sel_always),
        Some(PermissionOutcome::Allowed)
    );
    let sel_reject = json!({"outcome": {"outcome": "selected", "optionId": "reject_once"}});
    assert_eq!(
        parse_permission_outcome(&sel_reject),
        Some(PermissionOutcome::Denied)
    );
    let cancelled = json!({"outcome": {"outcome": "cancelled"}});
    assert_eq!(
        parse_permission_outcome(&cancelled),
        Some(PermissionOutcome::Denied)
    );
    // 不可解析 → None（调用方语义：失败关闭按拒绝）。
    assert_eq!(parse_permission_outcome(&json!({"garbage": 1})), None);
    assert_eq!(
        parse_permission_outcome(&json!({"outcome": {"outcome": "selected", "optionId": "???"}})),
        None
    );
}

// ---------------------------------------------------------------------------
// duplex 协议全流程（假驱动）
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum FakeAction {
    Emit(Value),
    /// gate.request(...) 等裁决，outcome 记入共享 perm_log。
    Perm(&'static str),
    WaitCancel,
    Finish(TurnOutcome),
}

#[derive(Clone)]
struct FakeDriver {
    actions: Vec<FakeAction>,
    gate: Arc<PermissionGate>,
    perm_log: Arc<Mutex<Vec<PermissionOutcome>>>,
}

impl PromptDriver for FakeDriver {
    fn prompt<'a>(
        &'a self,
        _text: String,
        sink: UpdateSink,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = TurnOutcome> + Send + 'a>> {
        Box::pin(async move {
            for a in &self.actions {
                match a {
                    FakeAction::Emit(v) => {
                        sink.send(v.clone()).await.expect("update sink closed");
                    }
                    FakeAction::Perm(tool) => {
                        let o = self
                            .gate
                            .request(
                                tool,
                                "target-x",
                                "HIGH",
                                "test reason",
                                Duration::from_secs(5),
                            )
                            .await;
                        self.perm_log.lock().unwrap().push(o);
                    }
                    FakeAction::WaitCancel => cancel.cancelled().await,
                    FakeAction::Finish(o) => return o.clone(),
                }
            }
            TurnOutcome::Completed("fake done".to_string())
        })
    }
}

#[derive(Clone)]
struct FakeFactory {
    script: Vec<FakeAction>,
    created: Arc<Mutex<Vec<(String, Arc<PermissionGate>)>>>,
    perm_log: Arc<Mutex<Vec<PermissionOutcome>>>,
}

impl SessionFactory for FakeFactory {
    fn create<'a>(
        &'a self,
        _cwd: PathBuf,
        session_id: String,
        gate: Arc<PermissionGate>,
    ) -> Pin<Box<dyn Future<Output = Result<Box<dyn PromptDriver>, String>> + Send + 'a>> {
        Box::pin(async move {
            self.created
                .lock()
                .unwrap()
                .push((session_id.clone(), Arc::clone(&gate)));
            Ok(Box::new(FakeDriver {
                actions: self.script.clone(),
                gate,
                perm_log: Arc::clone(&self.perm_log),
            }) as Box<dyn PromptDriver>)
        })
    }
}

struct TestClient {
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
}

impl TestClient {
    fn new(stream: tokio::io::DuplexStream) -> Self {
        // tokio::io:split 返回 (ReadHalf, WriteHalf)。
        let (read, write) = tokio::io::split(stream);
        Self {
            write,
            lines: BufReader::new(read).lines(),
        }
    }

    async fn send(&mut self, v: &Value) {
        let mut line = serde_json::to_string(v).unwrap();
        line.push('\n');
        self.write.write_all(line.as_bytes()).await.unwrap();
        self.write.flush().await.unwrap();
    }

    async fn recv(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line())
            .await
            .expect("timeout waiting for frame")
            .expect("server side closed unexpectedly")
            .expect("read line failed");
        serde_json::from_str(&line).expect("frame not JSON")
    }

    /// 宽预算版 recv：LLM 恢复环重试含退避（秒级），prompt 结局帧会晚于
    /// 默认 5s 到达（LoopDriver 生产装配用例用）。
    // 唯一调用方在下方 Windows 形态测试里——Linux 下不加门会死代码告警，
    // 撞 clippy -D warnings 门禁。
    #[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
    async fn recv_within(&mut self, budget: Duration) -> Value {
        let line = tokio::time::timeout(budget, self.lines.next_line())
            .await
            .expect("timeout waiting for frame")
            .expect("server side closed unexpectedly")
            .expect("read line failed");
        serde_json::from_str(&line).expect("frame not JSON")
    }
}

fn init_request(id: u64) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": "initialize",
           "params": {"protocolVersion": 1, "clientCapabilities": {}}})
}

/// 起一个 duplex server（假工厂），返回客户端 + 共享记录。
async fn start_server(
    script: Vec<FakeAction>,
) -> (
    TestClient,
    Arc<Mutex<Vec<(String, Arc<PermissionGate>)>>>,
    Arc<Mutex<Vec<PermissionOutcome>>>,
) {
    let (client_side, server_side) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server_side);
    let created = Arc::new(Mutex::new(Vec::new()));
    let perm_log = Arc::new(Mutex::new(Vec::new()));
    let factory = Arc::new(FakeFactory {
        script,
        created: Arc::clone(&created),
        perm_log: Arc::clone(&perm_log),
    });
    tokio::spawn(serve_full(
        sr,
        sw,
        factory,
        "test-1.0".to_string(),
        MAX_FRAME_BYTES,
        None,
    ));
    (TestClient::new(client_side), created, perm_log)
}

/// 起一个指定入站帧上限的 duplex server（假工厂；cap 测试专用）。
async fn start_server_with_cap(script: Vec<FakeAction>, frame_cap: usize) -> TestClient {
    let (client_side, server_side) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server_side);
    let factory = Arc::new(FakeFactory {
        script,
        created: Arc::new(Mutex::new(Vec::new())),
        perm_log: Arc::new(Mutex::new(Vec::new())),
    });
    tokio::spawn(serve_full(
        sr,
        sw,
        factory,
        "test-1.0".to_string(),
        frame_cap,
        None,
    ));
    TestClient::new(client_side)
}

#[tokio::test]
async fn parse_error_yields_minus_32700() {
    let (mut c, _, _) = start_server(vec![]).await;
    c.write.write_all(b"this is not json\n").await.unwrap();
    c.write.flush().await.unwrap();
    let frame = c.recv().await;
    assert_eq!(frame["error"]["code"], -32700);
}

/// 回归锁：入站帧无长度上限（失控客户端发一条无换行
/// 超大「行」→ `lines()`/`next_line()` 无限物化直到 OOM）。契约：超限帧
/// 在 cap 处截断 → 不可解析 → 回 -32700（id 未知 → null）→ **服务继续**
/// （后续合法帧正常响应），不终止连接。
#[tokio::test]
async fn oversized_frame_is_rejected_and_server_survives() {
    // cap=256：pad 帧 ~330B 超限；后续合法 init_request ~110B 必须放行
    //（同一 cap 下两者都要成立，「服务存活」才有意义）。
    let mut c = start_server_with_cap(vec![], 256).await;
    // >64 字节的合法 initialize 帧——若无 cap 会正常响应 id=1。
    let padded = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":1,"clientCapabilities":{{"pad":"{}"}}}}}}"#,
        "x".repeat(200)
    );
    assert!(padded.len() > 256);
    c.write.write_all(padded.as_bytes()).await.unwrap();
    c.write.write_all(b"\n").await.unwrap();
    c.write.flush().await.unwrap();
    let frame = c.recv().await;
    assert_eq!(
        frame["error"]["code"], -32700,
        "超限帧必须回 parse error（id 未知 → null）"
    );
    // 服务存活：超限帧之后合法 initialize 正常响应。
    c.send(&init_request(2)).await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 2, "超限帧后服务必须存活并继续响应");
    assert!(frame.get("error").is_none(), "合法 initialize 不应报错");
}

/// BUG-20261126-110 回归：超大无换行行的渐进累积不得 O(n²) 全量重扫。
/// 旧实现每 8KB chunk 到达后从 pending[0] 重扫全量——cap=4MB 载荷 ≈1.1GB
/// 字节扫描（debug 数秒级）；生产 cap=64MB ≈275GB（实测 debug 构建烧 704
/// CPU 秒不回帧，读循环单线程队头阻塞，扫描期间所有帧无法处理）。
/// 修复 = 扫描 cursor 只查新增区段（每字节至多扫一次）。
/// 预算 2s：修复后毫秒级；旧实现 debug 必超时（红证实测）。
/// 注意不能用小 cap（如 256）测本缺陷：单 chunk 即触发 cap 结算，
/// pending 永不长大——大帽 + 多 chunk 累积才进入二次方区。
#[tokio::test]
async fn oversized_multichunk_no_newline_settles_promptly() {
    let cap = 4 * 1024 * 1024;
    let mut c = start_server_with_cap(vec![], cap).await;
    let scenario = async {
        // 渐进写 cap+100 字节无换行载荷（模拟失控客户端），尾字节换行。
        let mut remaining: usize = cap + 100;
        let chunk = vec![b'x'; 64 * 1024];
        while remaining > 0 {
            let n = remaining.min(chunk.len());
            c.write.write_all(&chunk[..n]).await.unwrap();
            remaining -= n;
        }
        c.write.write_all(b"\n").await.unwrap();
        c.write.flush().await.unwrap();
        // 第一帧必须是超限 -32700（id null）。
        let line = c
            .lines
            .next_line()
            .await
            .expect("连接被服务端关闭")
            .expect("read 失败");
        let frame: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(frame["error"]["code"], -32700, "超限帧必须回 parse error");
        assert!(frame["id"].is_null(), "id 未知 → null");
    };
    tokio::time::timeout(Duration::from_secs(2), scenario)
        .await
        .expect("2s 未回帧 = O(n²) 全量重扫复现（BUG-20261126-110）");
    // 服务存活：超限帧之后合法 initialize 正常响应。
    c.send(&init_request(2)).await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 2, "超限帧后服务必须存活并继续响应");
    assert!(frame.get("error").is_none());
}

#[tokio::test]
async fn unknown_method_request_yields_minus_32601_and_notification_stays_silent() {
    let (mut c, _, _) = start_server(vec![]).await;
    c.send(&json!({"jsonrpc": "2.0", "id": 7, "method": "foo/bar", "params": {}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 7);
    assert_eq!(frame["error"]["code"], -32601);
    assert!(
        frame["error"]["message"]
            .as_str()
            .unwrap()
            .contains("foo/bar")
    );

    // 未知通知必须静默（无 id 不回包）：紧随 initialize，下一帧必须是
    // initialize 的响应——若通知被回包会插队到它前面。
    c.send(&json!({"jsonrpc": "2.0", "method": "whatever/xxx", "params": {}}))
        .await;
    c.send(&init_request(1)).await;
    let frame = c.recv().await;
    assert_eq!(
        frame["id"], 1,
        "unknown notification must not produce a frame"
    );
    assert!(frame.get("result").is_some());
}

#[tokio::test]
async fn initialize_handshake_shape() {
    let (mut c, _, _) = start_server(vec![]).await;
    c.send(&init_request(1)).await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 1);
    let r = &frame["result"];
    assert_eq!(r["protocolVersion"], PROTOCOL_VERSION);
    assert_eq!(r["agentInfo"]["name"], "nemesisbot");
    // B67：历史可续接——loadSession 翻 true + 生命周期四能力宣告。
    assert_eq!(r["agentCapabilities"]["loadSession"], true);
    assert_eq!(
        r["agentCapabilities"]["sessionCapabilities"]["resume"],
        json!({})
    );
    assert_eq!(
        r["agentCapabilities"]["sessionCapabilities"]["close"],
        json!({})
    );
    assert_eq!(
        r["agentCapabilities"]["sessionCapabilities"]["list"],
        json!({})
    );
    assert_eq!(r["agentCapabilities"]["promptCapabilities"]["image"], false);
    assert_eq!(r["agentCapabilities"]["mcpCapabilities"]["http"], false);
    assert_eq!(r["authMethods"], json!([]));
}

#[tokio::test]
async fn initialize_negotiates_out_of_range_protocol_version() {
    // BUG-20261124-015：越域 protocolVersion（> u16::MAX）按「未报版本」
    // 处理，协商结果恒为 PROTOCOL_VERSION——裸 `as u16` 截断会让截断值
    // 恰好撞成受支持版本、误判「匹配」（越域输入不得静默变形）。
    let (mut c, _, _) = start_server(vec![]).await;
    c.send(&json!({"jsonrpc": "2.0", "id": 7, "method": "initialize",
           "params": {"protocolVersion": 4_294_967_296u64, "clientCapabilities": {}}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 7);
    assert_eq!(
        frame["result"]["protocolVersion"], PROTOCOL_VERSION,
        "越域版本走协商回退臂，恒回受支持版本"
    );
}

#[tokio::test]
async fn session_new_rejects_bad_cwd() {
    let (mut c, _, _) = start_server(vec![]).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;

    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/new",
                   "params": {"cwd": "relative/path"}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 1);
    assert_eq!(frame["error"]["code"], -32602);

    let missing = std::env::temp_dir().join("acp-nonexistent-session-new");
    let _ = std::fs::remove_dir_all(&missing);
    c.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
                   "params": {"cwd": missing.to_string_lossy()}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 2);
    assert_eq!(frame["error"]["code"], -32602);
}

/// 全流程：initialize → session/new（真 tempdir cwd）→ prompt 事件流 →
/// end_turn。事件顺序钉死：tool_call update → 最终 chunk → 响应。
#[tokio::test]
async fn full_turn_streams_updates_then_end_turn() {
    let script = vec![
        FakeAction::Emit(tool_started_update("call-1", "exec", "ls -la")),
        FakeAction::Finish(TurnOutcome::Completed("done text".to_string())),
    ];
    let (mut c, created, _) = start_server(script).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;

    let dir = tempfile::tempdir().unwrap();
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/new",
                   "params": {"cwd": dir.path().to_string_lossy()}}))
        .await;
    let frame = c.recv().await;
    let sid = frame["result"]["sessionId"].as_str().unwrap().to_string();
    assert!(!sid.is_empty());
    // 工厂收到了 cwd + gate（装配 seam 打通）。显式块作用域收掉 guard
    // （clippy await_holding_lock 不认手动 drop）。
    {
        let created = created.lock().unwrap();
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].0, sid);
    }

    c.send(
        &json!({"jsonrpc": "2.0", "id": 2, "method": "session/prompt",
                   "params": {"sessionId": sid, "prompt": [
                       {"type": "text", "text": "跑个命令"}]}}),
    )
    .await;
    // 帧 1：工具 update（sessionId 盖章）。
    let frame = c.recv().await;
    assert_eq!(frame["method"], "session/update");
    assert_eq!(frame["params"]["sessionId"], sid.as_str());
    assert_eq!(frame["params"]["update"]["sessionUpdate"], "tool_call");
    assert_eq!(frame["params"]["update"]["toolCallId"], "call-1");
    assert_eq!(frame["params"]["update"]["status"], "in_progress");
    // 帧 2：最终文本 chunk。
    let frame = c.recv().await;
    assert_eq!(
        frame["params"]["update"]["sessionUpdate"],
        "agent_message_chunk"
    );
    assert_eq!(frame["params"]["update"]["content"]["text"], "done text");
    // 帧 3：响应。
    let frame = c.recv().await;
    assert_eq!(frame["id"], 2);
    assert_eq!(frame["result"]["stopReason"], "end_turn");
}

#[tokio::test]
async fn failed_turn_maps_refusal_with_error_text() {
    let script = vec![FakeAction::Finish(TurnOutcome::Failed("boom".to_string()))];
    let (mut c, _, _) = start_server(script).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    let dir = tempfile::tempdir().unwrap();
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/new",
                   "params": {"cwd": dir.path().to_string_lossy()}}))
        .await;
    let sid = c.recv().await["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    c.send(
        &json!({"jsonrpc": "2.0", "id": 2, "method": "session/prompt",
                   "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "x"}]}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["params"]["update"]["content"]["text"], "boom");
    let frame = c.recv().await;
    assert_eq!(frame["result"]["stopReason"], "refusal");
}

#[tokio::test]
async fn cancel_mid_turn_returns_cancelled() {
    let script = vec![
        FakeAction::Emit(tool_started_update("call-1", "exec", "sleep")),
        FakeAction::WaitCancel,
        // 真驱动语义（LoopDriver）：取消后在飞轮尽快返回 Cancelled（不
        // 把半截产物当完成文本）。
        FakeAction::Finish(TurnOutcome::Cancelled),
    ];
    let (mut c, _, _) = start_server(script).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    let dir = tempfile::tempdir().unwrap();
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/new",
                   "params": {"cwd": dir.path().to_string_lossy()}}))
        .await;
    let sid = c.recv().await["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    c.send(
        &json!({"jsonrpc": "2.0", "id": 2, "method": "session/prompt",
                   "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "x"}]}}),
    )
    .await;
    // 先收到在飞 update，再发 cancel（通知，无 id）。
    let frame = c.recv().await;
    assert_eq!(frame["method"], "session/update");
    c.send(&json!({"jsonrpc": "2.0", "method": "session/cancel",
                   "params": {"sessionId": sid}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 2);
    assert_eq!(frame["result"]["stopReason"], "cancelled");
}

#[tokio::test]
async fn permission_roundtrip_allow_once() {
    let script = vec![
        FakeAction::Perm("exec"),
        FakeAction::Finish(TurnOutcome::Completed("ok".to_string())),
    ];
    let (mut c, _, perm_log) = start_server(script).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    let dir = tempfile::tempdir().unwrap();
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/new",
                   "params": {"cwd": dir.path().to_string_lossy()}}))
        .await;
    let sid = c.recv().await["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    c.send(
        &json!({"jsonrpc": "2.0", "id": 2, "method": "session/prompt",
                   "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "x"}]}}),
    )
    .await;
    // 收到 permission 请求（REQUEST：有 id + options）。
    let frame = c.recv().await;
    assert_eq!(frame["method"], "session/request_permission");
    let perm_id = frame["id"].as_str().unwrap().to_string();
    assert!(perm_id.starts_with("perm-"), "got: {perm_id}");
    assert_eq!(frame["params"]["sessionId"], sid.as_str());
    assert_eq!(frame["params"]["toolCall"]["title"], "exec");
    let options = frame["params"]["options"].as_array().unwrap();
    assert_eq!(
        options.len(),
        2,
        "v1 只供 allow_once/reject_once（无 always 规则表背书）"
    );
    // 回 allow_once → 驱动继续 → end_turn。
    c.send(&json!({"jsonrpc": "2.0", "id": perm_id,
                   "result": {"outcome": {"outcome": "selected", "optionId": "allow_once"}}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(frame["params"]["update"]["content"]["text"], "ok");
    let frame = c.recv().await;
    assert_eq!(frame["result"]["stopReason"], "end_turn");
    assert_eq!(*perm_log.lock().unwrap(), vec![PermissionOutcome::Allowed]);
}

#[tokio::test]
async fn prompt_to_unknown_session_errors() {
    let (mut c, _, _) = start_server(vec![]).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    c.send(
        &json!({"jsonrpc": "2.0", "id": 9, "method": "session/prompt",
                   "params": {"sessionId": "nope", "prompt": [{"type": "text", "text": "x"}]}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 9);
    assert_eq!(frame["error"]["code"], -32602);
    assert!(frame["error"]["message"].as_str().unwrap().contains("nope"));
}

// ---------------------------------------------------------------------------
// AcpApprovalManager（ACP 桥；multi_thread：block_in_place 依赖）
// ---------------------------------------------------------------------------

/// 内存审批台账假件（BUG-20261210-006 回归锁：台账决策面口径断言）。
/// 按 [`nemesis_types::approval_journal::ApprovalJournal`] 语义契约实现：
/// 条件更新只在未裁决行上生效（先到先得）。
#[cfg(feature = "security")]
use nemesis_types::approval_journal::ApprovalJournal;

#[cfg(feature = "security")]
struct MemJournal {
    entries: std::sync::Mutex<Vec<nemesis_types::approval_journal::ApprovalJournalEntry>>,
}

#[cfg(feature = "security")]
impl nemesis_types::approval_journal::ApprovalJournal for MemJournal {
    fn record_pending(
        &self,
        entry: &nemesis_types::approval_journal::ApprovalJournalEntry,
    ) -> Result<(), String> {
        self.entries.lock().unwrap().push(entry.clone());
        Ok(())
    }

    fn record_decision(
        &self,
        id: &str,
        decision: nemesis_types::approval_journal::ApprovalDecision,
        note: Option<&str>,
        decided_by: &str,
    ) -> Result<bool, String> {
        let now = chrono::Local::now().to_rfc3339();
        for e in self.entries.lock().unwrap().iter_mut() {
            if e.id == id && e.decided_at.is_none() {
                e.status = decision.as_str().to_string();
                e.decided_at = Some(now);
                e.decision_note = note.map(|s| s.to_string());
                e.decided_by = Some(decided_by.to_string());
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn entry(
        &self,
        id: &str,
    ) -> Result<nemesis_types::approval_journal::ApprovalJournalEntry, String> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .find(|e| e.id == id)
            .cloned()
            .ok_or_else(|| format!("no entry: {id}"))
    }

    fn pending_entries(&self) -> Vec<nemesis_types::approval_journal::ApprovalJournalEntry> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.decided_at.is_none())
            .cloned()
            .collect()
    }

    fn find_pending(
        &self,
        id_or_short: &str,
    ) -> Option<nemesis_types::approval_journal::ApprovalJournalEntry> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .find(|e| e.id == id_or_short && e.decided_at.is_none())
            .cloned()
    }
}

#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread")]
async fn approval_manager_maps_verdicts_and_fails_closed() {
    use nemesis_security::auditor::ApprovalManager;

    let (tx, _rx) = mpsc::channel::<Value>(16);
    let pending = Arc::new(PendingPermissions::new());
    let gate = Arc::new(PermissionGate::new(
        "s1".to_string(),
        tx,
        Arc::clone(&pending),
    ));
    let journal = Arc::new(MemJournal {
        entries: std::sync::Mutex::new(Vec::new()),
    });
    let mgr = AcpApprovalManager {
        gate,
        journal: Some(Arc::clone(&journal)
            as std::sync::Arc<
                dyn nemesis_types::approval_journal::ApprovalJournal,
            >),
    };

    // 批准路径：后台 100ms 后回 allow_once。
    let p2 = Arc::clone(&pending);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(p2.resolve(
            "perm-0",
            Some(&json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}}))
        ));
    });
    let v = mgr
        .request_approval_sync("r1", "exec", "t", "HIGH", "why", 5)
        .unwrap();
    assert!(v.approved);
    assert!(v.note.is_none());
    // 台账面（BUG-20261210-006）：批准 → approved。
    let e1 = journal.entry("r1").unwrap();
    assert_eq!(e1.status, "approved");
    assert_eq!(e1.decided_by.as_deref(), Some("acp-editor"));

    // 超时路径：无人 resolve → 失败关闭（denied + note）。
    // BUG-20261210-004 回归锁：超时 note 必须归因「未获用户裁决」，
    // 不得写「user rejected」伪造用户动作（web/channel 桥 timed out 同族）。
    let v2 = mgr
        .request_approval_sync("r2", "exec", "t", "HIGH", "why", 1)
        .unwrap();
    assert!(!v2.approved);
    let note2 = v2.note.as_deref().unwrap_or_default();
    assert!(
        note2.contains("fail-closed") && note2.contains("no user decision"),
        "超时 note 必须归因未获用户裁决（BUG-20261210-004），实际: {note2}"
    );
    assert!(
        !note2.contains("user rejected"),
        "超时 note 不得伪造用户拒绝（BUG-20261210-004）"
    );
    // BUG-20261221-022：FailClosed 是系统裁决——verdict.system 标记来源，
    // auditor 侧据此按系统语义落链（不再被拼成「user rejected: …」）。
    assert!(
        v2.system,
        "FailClosed verdict 必须标记 system 来源（BUG-20261221-022）"
    );
    // 台账面（BUG-20261210-006）：FailClosed 归 Expired + note 归因 +
    // decided_by "timeout"——对齐 web/channel 超时臂口径（此前 Denied+None
    // 与 journal 头注释钦定口径分叉）。
    let e2 = journal.entry("r2").unwrap();
    assert_eq!(e2.status, "expired", "FailClosed 台账必须归 Expired");
    let jn2 = e2.decision_note.as_deref().unwrap_or_default();
    assert!(
        jn2.contains("fail-closed") && jn2.contains("无决策"),
        "台账 note 必须保留真实归因，实际: {jn2}"
    );
    assert_eq!(e2.decided_by.as_deref(), Some("timeout"));

    // 显式拒绝路径：编辑器回 reject_once → Denied + 用户拒绝话术保留。
    // （v1→perm-0、v2 超时消耗 perm-1、v3→perm-2——同实例全局计数。）
    let p3 = Arc::clone(&pending);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(p3.resolve(
            "perm-2",
            Some(&json!({"outcome": {"outcome": "selected", "optionId": "reject_once"}}))
        ));
    });
    let v3 = mgr
        .request_approval_sync("r3", "exec", "t", "HIGH", "why", 5)
        .unwrap();
    assert!(!v3.approved);
    // BUG-20261221-022：显式拒绝 = 用户裁决（system=false），「user
    // rejected」语义由 auditor 侧统一注入——note 不再自述话术（此前经
    // 主臂拼接会产生双重前缀「user rejected: user rejected via editor
    // (ACP)」）。来源区分由 system 标志承载：v3 用户裁决 vs v2 系统裁决。
    assert_eq!(
        v3.note.as_deref(),
        None,
        "显式拒绝 note 清空（user rejected 语义由 auditor 来源分流注入）"
    );
    assert!(
        !v3.system,
        "显式拒绝必须是用户裁决（system=false，与 v2 系统裁决区分）"
    );
    // 台账面（BUG-20261210-006）：显式拒绝 → denied（真实用户裁决）。
    let e3 = journal.entry("r3").unwrap();
    assert_eq!(e3.status, "denied");
    assert_eq!(e3.decided_by.as_deref(), Some("acp-editor"));
}

/// BUG-20261201-161 回归锁：ACP 审批桥必须**双写**——auditor 自身的
/// approval_manager 槽是 ABAC ask 判词的唯一读取点（gateway runtime
/// 同款），只写 shared.approval_slot 时 auditor 槽恒 None → ask 规则
/// fail-closed 立拒（实机实录：delete:*→ask 全部 30ms 内 denied，
/// `session/request_permission` 永不发出，编辑器审批面整体失效）。
/// 本锁走真实链路：production 规则装载器灌入 delete:*→ask →
/// `wire_approval_bridge` → `request_permission_tracked` 必须发出
/// permission 请求帧（auditor 槽已接桥）→ 编辑器裁决 allow_once 回灌 →
/// 放行 + 请求 id 回传。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread")]
async fn approval_bridge_wires_auditor_slot_and_routes_ask_end_to_end() {
    use nemesis_security::auditor::OperationRequest;
    use nemesis_security::types::{DangerLevel, OperationType};

    // ① 生产同源：SecurityPlugin + 规则装载器灌入 delete:*→ask。
    let plugin = Arc::new(nemesis_security::pipeline::SecurityPlugin::new(
        nemesis_security::pipeline::SecurityPluginConfig::default(),
    ));
    let dir = tempfile::TempDir::new().unwrap();
    let cfg_path = dir.path().join("config.security.json");
    std::fs::write(
        &cfg_path,
        r#"{"default_action":"allow","file_rules":{"delete":[{"pattern":"*","action":"ask"}]}}"#,
    )
    .unwrap();
    crate::security::security_setup::load_security_rules(&plugin, &cfg_path);

    // ② 桥接线（修复单点）。
    let mut shared = crate::agent_factory::SharedResources::default();
    shared.security_plugin = Some(Arc::clone(&plugin));
    let pending = Arc::new(PendingPermissions::new());
    let (tx, mut rx) = mpsc::channel::<Value>(16);
    let gate = Arc::new(PermissionGate::new(
        "sess-t".to_string(),
        tx,
        Arc::clone(&pending),
    ));
    wire_approval_bridge(&shared, &gate, None);

    // pin 1：auditor 槽必须已被接线（本 BUG 的直接缺陷面）。
    assert!(
        plugin.auditor().get_approval_manager().is_some(),
        "wire_approval_bridge 必须同时写 auditor 的 approval_manager 槽"
    );

    // pin 2：ask 判词全链路——delete 命中 * → ask → 桥发 permission
    // 请求帧 → 编辑器回 allow_once → 放行且请求 id 回传。
    let req = OperationRequest {
        id: "req-t".to_string(),
        op_type: OperationType::FileDelete,
        danger_level: DangerLevel::High,
        source: "acp".to_string(),
        target: "C:\\tmp\\probe.txt".to_string(),
        ..Default::default()
    };
    let aud = plugin.auditor();
    let handle = tokio::spawn(async move { aud.request_permission_tracked(&req, None) });
    let frame = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("5s 内必须收到 permission 请求帧（未接线时 auditor 立拒，此帧永不出现）")
        .expect("outbound 通道开启");
    assert_eq!(frame["method"], "session/request_permission");
    let rpc_id = frame["id"].as_str().expect("string rpc id").to_string();
    assert_eq!(frame["params"]["toolCall"]["toolCallId"], rpc_id.as_str());
    assert!(pending.resolve(
        &rpc_id,
        Some(&json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}}))
    ));
    let (allowed, reason, decided_req) = handle.await.unwrap();
    assert!(allowed, "allow_once 裁决必须放行，reason={reason:?}");
    assert_eq!(decided_req.as_deref(), Some("req-t"));
}

#[tokio::test]
async fn gate_denies_when_outbound_closed() {
    let (tx, rx) = mpsc::channel::<Value>(16);
    drop(rx); // 客户端断开
    let pending = Arc::new(PendingPermissions::new());
    let gate = PermissionGate::new("s1".to_string(), tx, Arc::clone(&pending));
    let o = gate
        .request("exec", "t", "HIGH", "why", Duration::from_secs(1))
        .await;
    // BUG-20261210-004：断连 = 未获用户决定 → FailClosed（非 Denied——
    // 审计归因不得伪造「user rejected」）。
    assert_eq!(o, PermissionOutcome::FailClosed);
    // 同族：register 先于 send，发送失败早退臂也必须自清条目。
    assert!(
        pending.inner.lock().unwrap().is_empty(),
        "发送失败臂同样不得滞留登记表（M13）"
    );
}

#[tokio::test]
async fn pending_resolve_unknown_id_is_honest_false() {
    let pending = PendingPermissions::new();
    assert!(!pending.resolve(
        "ghost",
        Some(&json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}}))
    ));
    // 迟到 resolve（已消费）同样 false。register 只返回接收端（发送端
    // 存在登记表里）；弃掉接收端 → send 失败 → false。
    let rx = pending.register("p-1");
    drop(rx);
    assert!(!pending.resolve(
        "p-1",
        Some(&json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}}))
    ));
}

/// gate 超时臂自清——登记表不再持有超时
/// 条目（此前滞留泄漏），迟到 resolve 诚实 false。
#[tokio::test]
async fn gate_timeout_removes_own_pending_entry() {
    let (tx, mut rx) = mpsc::channel::<Value>(16);
    let pending = Arc::new(PendingPermissions::new());
    let gate = PermissionGate::new("s1".to_string(), tx, Arc::clone(&pending));
    // 无人应答 → 短超时失败关闭（BUG-20261210-004：FailClosed 非
    // Denied——超时不是用户拒绝）。
    let o = gate
        .request("exec", "t", "HIGH", "why", Duration::from_millis(50))
        .await;
    assert_eq!(o, PermissionOutcome::FailClosed);
    assert!(
        pending.inner.lock().unwrap().is_empty(),
        "超时条目必须被失败臂自清（M13）"
    );
    // 请求帧确实发出（超时前 outbound 已投递）。
    assert!(rx.try_recv().is_ok());
    // 编辑器侧迟到回帧 = 无人等待，诚实丢弃。
    assert!(!pending.resolve("perm-0", None));
}

/// 回归锁：两个 session 的 gate 共享 server 级登记表，
/// rpc_id 必须全局唯一。旧实现 per-gate 计数——两个 session 的首个审批
/// 都铸 "perm-0"，后者 register 顶掉前者 oneshot sender（前者未经裁决即
/// Denied），其失败清理臂 resolve(perm-0, None) 再误摘后者的条目把后者
/// 也杀掉；用户对 A 卡的裁决还可能路由进 B 的在飞请求（审批语义被打破）。
#[tokio::test]
async fn concurrent_session_gates_do_not_collide_on_pending_registry() {
    let (tx, mut rx) = mpsc::channel::<Value>(16);
    let pending = Arc::new(PendingPermissions::new());
    let gate_a = PermissionGate::new("s-a".to_string(), tx.clone(), Arc::clone(&pending));
    let gate_b = PermissionGate::new("s-b".to_string(), tx, Arc::clone(&pending));

    let fa = tokio::spawn(async move {
        gate_a
            .request("exec", "a", "HIGH", "why", Duration::from_secs(10))
            .await
    });
    let fb = tokio::spawn(async move {
        gate_b
            .request("write_file", "b", "HIGH", "why", Duration::from_secs(10))
            .await
    });

    // 读满两帧 = 两个 gate 都已 register——此刻两帧 id 必须互异。
    let mut frames: Vec<(String, bool)> = Vec::new();
    for _ in 0..2 {
        let frame = rx.recv().await.expect("request frame");
        let id = frame["id"].as_str().expect("rpc id 是字符串").to_string();
        let is_write = frame["params"]["toolCall"]["title"].as_str() == Some("write_file");
        frames.push((id, is_write));
    }
    assert_ne!(
        frames[0].0, frames[1].0,
        "两个 session 的并发审批 rpc_id 撞车——共享登记表互相覆盖"
    );

    // 各回各的裁决（a 拒、b 准）：路由必须按 id 精确命中在飞请求。
    for (id, is_write) in &frames {
        let option = if *is_write {
            "allow_once"
        } else {
            "reject_once"
        };
        assert!(
            pending.resolve(
                id,
                Some(&json!({"outcome": {"outcome": "selected", "optionId": option}})),
            ),
            "裁决必须命中在飞请求（id={id}）"
        );
    }
    assert_eq!(
        fa.await.unwrap(),
        PermissionOutcome::Denied,
        "exec 卡：reject_once 路由回 A"
    );
    assert_eq!(
        fb.await.unwrap(),
        PermissionOutcome::Allowed,
        "write 卡：allow_once 路由回 B（旧实现被 A 的清理臂误杀成 Denied）"
    );
}

// ---------------------------------------------------------------------------
// Coverage 追加：版本协商失配 / mcpServers 忽略 / 工厂失败 /
// prompt 缺参与空块 / cancel 静默 / 空行跳过 / EOF 收尾 / 生产装配
// （RealSessionFactory + LoopDriver）。
// ---------------------------------------------------------------------------

/// permission 响应载荷再兜一层：outcome 存在但不是对象 / 内层 outcome 缺失
/// （`_ => None` 兜底臂——调用方语义：不可解析 = 失败关闭按拒绝）。
#[test]
fn permission_outcome_non_object_and_missing_inner_are_none() {
    assert_eq!(parse_permission_outcome(&json!({"outcome": 42})), None);
    assert_eq!(parse_permission_outcome(&json!({"outcome": {}})), None);
}

/// 版本协商：client 报不支持的版本 → 回我们最新（PROTOCOL_VERSION），
/// 客户端不支持则自行断开（spec 语义）。
#[tokio::test]
async fn initialize_version_mismatch_negotiates_server_latest() {
    let (mut c, _, _) = start_server(vec![]).await;
    c.send(&json!({"jsonrpc": "2.0", "id": 3, "method": "initialize",
                   "params": {"protocolVersion": 99}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 3);
    assert_eq!(
        frame["result"]["protocolVersion"], PROTOCOL_VERSION,
        "client 99 ≠ ours → negotiated 回我们最新"
    );
}

/// initialize 作通知（无 id）发送：静默不回包（643-645 else 臂）——
/// 下一帧必须是后续请求的响应，若通知被回包会插队。
#[tokio::test]
async fn initialize_notification_without_id_is_silent() {
    let (mut c, _, _) = start_server(vec![]).await;
    c.send(&json!({"jsonrpc": "2.0", "method": "initialize",
                   "params": {"protocolVersion": 1}}))
        .await;
    c.send(&init_request(5)).await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 5, "initialize 通知不得产生任何帧");
}

/// session/new 带 mcpServers：v1 诚实边界——忽略 + stderr warn，
/// session 照常创建（不因参数不支持而失败）。
#[tokio::test]
async fn session_new_ignores_mcp_servers_with_warning() {
    let (mut c, created, _) = start_server(vec![]).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    let dir = tempfile::tempdir().unwrap();
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/new",
                   "params": {"cwd": dir.path().to_string_lossy(),
                              "mcpServers": [{"command": "a"}, {"command": "b"}]}}))
        .await;
    let frame = c.recv().await;
    let sid = frame["result"]["sessionId"].as_str().unwrap().to_string();
    assert!(!sid.is_empty());
    assert_eq!(created.lock().unwrap().len(), 1, "session 照常装配");
}

/// 恒败工厂：session 装配失败 → -32603（internal error），错误文本透传。
struct ErrFactory;

impl SessionFactory for ErrFactory {
    fn create<'a>(
        &'a self,
        _cwd: PathBuf,
        _session_id: String,
        _gate: Arc<PermissionGate>,
    ) -> Pin<Box<dyn Future<Output = Result<Box<dyn PromptDriver>, String>> + Send + 'a>> {
        Box::pin(async { Err("boom".to_string()) })
    }
}

/// 自定义工厂版 start_server（ErrFactory / RealSessionFactory 用）。
async fn start_with_factory(factory: Arc<dyn SessionFactory>) -> TestClient {
    let (client_side, server_side) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server_side);
    tokio::spawn(serve_full(
        sr,
        sw,
        factory,
        "test-1.0".to_string(),
        MAX_FRAME_BYTES,
        None,
    ));
    TestClient::new(client_side)
}

#[tokio::test]
async fn session_new_factory_failure_maps_to_minus_32603() {
    let mut c = start_with_factory(Arc::new(ErrFactory)).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    let dir = tempfile::tempdir().unwrap();
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/new",
                   "params": {"cwd": dir.path().to_string_lossy()}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(frame["error"]["code"], -32603);
    assert!(
        frame["error"]["message"].as_str().unwrap().contains("boom"),
        "工厂错误文本必须透传: {}",
        frame["error"]["message"]
    );
}

/// prompt 缺 sessionId → -32602 "missing sessionId"（531-534 else 臂）。
#[tokio::test]
async fn prompt_without_session_id_is_minus_32602() {
    let (mut c, _, _) = start_server(vec![]).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    c.send(
        &json!({"jsonrpc": "2.0", "id": 4, "method": "session/prompt",
                   "params": {"prompt": [{"type": "text", "text": "x"}]}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["error"]["code"], -32602);
    assert!(
        frame["error"]["message"]
            .as_str()
            .unwrap()
            .contains("missing sessionId")
    );
}

/// prompt 空块数组：session 有效但内容为空 → -32602 "empty prompt"
/// （content_blocks_to_text Err 臂 → 553-556 透传）。
#[tokio::test]
async fn prompt_with_empty_blocks_is_minus_32602() {
    let (mut c, _, _) = start_server(vec![]).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    let dir = tempfile::tempdir().unwrap();
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/new",
                   "params": {"cwd": dir.path().to_string_lossy()}}))
        .await;
    let sid = c.recv().await["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    c.send(
        &json!({"jsonrpc": "2.0", "id": 2, "method": "session/prompt",
                   "params": {"sessionId": sid, "prompt": []}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["error"]["code"], -32602);
    assert_eq!(frame["error"]["message"], "empty prompt");
}

/// session/cancel 缺 sessionId / 未知会话：双双静默（606-618 早退臂）——
/// 下一帧必须是后续请求的响应。
#[tokio::test]
async fn cancel_without_or_unknown_session_is_silent() {
    let (mut c, _, _) = start_server(vec![]).await;
    c.send(&json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {}}))
        .await;
    c.send(&json!({"jsonrpc": "2.0", "method": "session/cancel",
                   "params": {"sessionId": "ghost"}}))
        .await;
    c.send(&init_request(6)).await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 6, "cancel 缺参/未知会话都必须静默");
}

/// 空白行跳过（687-689）：不回 -32700、不断流，后续帧照常处理。
#[tokio::test]
async fn blank_lines_are_skipped() {
    let (mut c, _, _) = start_server(vec![]).await;
    c.write.write_all(b"\n   \n\t\n").await.unwrap();
    c.write.flush().await.unwrap();
    c.send(&init_request(8)).await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 8, "空行必须跳过（不得回 -32700 或断流）");
}

/// EOF 收尾（697-699 + 711-738）：客户端断开 → 读循环 EOF → serve 排干
/// 出站缓冲、writer task 退出 → 返回 Ok（协议层干净关闭，无错误上抛）。
#[tokio::test]
async fn eof_ends_server_cleanly_after_draining_output() {
    let (client_side, server_side) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server_side);
    let factory = Arc::new(FakeFactory {
        script: vec![],
        created: Arc::new(Mutex::new(Vec::new())),
        perm_log: Arc::new(Mutex::new(Vec::new())),
    });
    let handle = tokio::spawn(serve_full(
        sr,
        sw,
        factory,
        "test-1.0".to_string(),
        MAX_FRAME_BYTES,
        None,
    ));
    let mut c = TestClient::new(client_side);
    c.send(&init_request(1)).await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 1);
    // 客户端整体 drop → duplex 关闭 → serve 应自然收尾。
    drop(c);
    let r = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("serve must end after EOF")
        .expect("serve task panicked");
    assert!(r.is_ok(), "serve must return Ok on clean EOF: {r:?}");
}

/// hook 事件 → update 载荷映射（830-846）：ToolStarted/ToolFinished
/// 映射为 tool_call / tool_call_update，其余变体（ModeChanged 等未宣告
/// 形态）诚实跳过返回 None。
#[test]
fn map_hook_event_maps_tool_events_and_skips_rest() {
    let started = nemesis_types::agent::AgentEvent::ToolStarted {
        session_key: "acp:s1".into(),
        chat_id: "c1".into(),
        call_id: "call-9".into(),
        tool: "grep".into(),
        args_preview: "{}".into(),
    };
    let u = map_hook_event(&started).expect("ToolStarted 必须映射");
    assert_eq!(u["sessionUpdate"], "tool_call");
    assert_eq!(u["toolCallId"], "call-9");
    assert_eq!(u["kind"], "read", "grep → read");

    let finished = nemesis_types::agent::AgentEvent::ToolFinished {
        session_key: "acp:s1".into(),
        chat_id: "c1".into(),
        call_id: "call-9".into(),
        tool: "grep".into(),
        duration_ms: 12,
        ok: false,
        result_preview: "Tool error: x".into(),
    };
    let u2 = map_hook_event(&finished).expect("ToolFinished 必须映射");
    assert_eq!(u2["sessionUpdate"], "tool_call_update");
    assert_eq!(u2["status"], "failed");

    // 未宣告形态：TodoUpdated/ModeChanged/RoundText v1 不透。
    assert!(
        map_hook_event(&nemesis_types::agent::AgentEvent::ModeChanged {
            session_key: "s".into(),
            chat_id: "c".into(),
            mode: "plan".into(),
        })
        .is_none()
    );
}

/// 审批桥 is_running：gate 恒在线（编辑器即审批面）。
#[cfg(feature = "security")]
#[test]
fn approval_manager_is_running_reports_true() {
    use nemesis_security::auditor::ApprovalManager;
    let (tx, _rx) = mpsc::channel::<Value>(4);
    let gate = Arc::new(PermissionGate::new(
        "s1".to_string(),
        tx,
        Arc::new(PendingPermissions::new()),
    ));
    let mgr = AcpApprovalManager {
        gate,
        journal: None,
    };
    assert!(mgr.is_running());
}

/// RealSessionFactory：配置缺席 → fail loud（headless 不隐式 onboard，
/// 与 run.rs 同纪律）。纯路径检查，不触进程全局，无需锁。
#[tokio::test]
async fn real_factory_without_config_fails_loud() {
    let tmp = tempfile::TempDir::new().unwrap();
    let factory = RealSessionFactory {
        home: tmp.path().join("nohome"),
        memory_manager: None, // BUG-20261215-001：纯路径检查不触记忆装配
    };
    let (tx, _rx) = mpsc::channel::<Value>(4);
    let gate = Arc::new(PermissionGate::new(
        "s0".to_string(),
        tx,
        Arc::new(PendingPermissions::new()),
    ));
    let err = match factory
        .create(tmp.path().to_path_buf(), "sid".into(), gate)
        .await
    {
        Err(e) => e,
        Ok(_) => panic!("配置缺席必须 Err（headless 不隐式 onboard）"),
    };
    assert!(err.contains("Configuration not found"), "got: {err}");
    assert!(err.contains("onboard"), "报错必须带补救指引: {err}");
}

/// 生产装配全流程（同源）：config.json 在（同 agent_factory::tests 先例，
/// api_base 指向 127.0.0.1:9 连接拒绝、离线装配不发请求）→ session/new
/// 装配成功 → prompt 打到不可达 LLM → Error 结局映射 stopReason=refusal
/// （失败诚实呈现）。进程全局注入（credentials 路径 / vault 解析器 /
/// NEMESISBOT_HOME）→ 持 GLOBAL_STATE_LOCK 串行 + EnvHomeGuard 隔离。
#[cfg(windows)] // Windows-form test (EnvHomeGuard + process globals; Linux nightly excluded)
#[tokio::test]
async fn real_factory_assembles_session_and_unreachable_llm_maps_to_refusal() {
    let _lock = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    std::fs::create_dir_all(&home).unwrap();
    let cfg = serde_json::json!({
        "agents": { "defaults": { "llm": "acp-model" } },
        "model_list": [{
            "model_name": "acp-model",
            "model": "testai/acp-model",
            "api_key": "test-key",
            "api_base": "http://127.0.0.1:9",
            "model_tier": "mini"
        }]
    });
    std::fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    let _env = crate::tests::EnvHomeGuard::point_at(&home);

    let factory = Arc::new(RealSessionFactory {
        home: home.clone(),
        memory_manager: None,
    });
    let mut c = start_with_factory(factory).await;
    c.send(&init_request(0)).await;
    // BUG-20261214-037：早期帧（init/session/new 响应）背后是真实工厂装配
    //（CPU 密集）——CI 10 shard 并行下可超默认 5s 预算（本测试三连红签名
    // Elapsed 全落 recv() 默认预算），改宽预算；快时无代价（上限语义）。
    let _ = c.recv_within(Duration::from_secs(60)).await;
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/new",
                   "params": {"cwd": tmp.path().to_string_lossy()}}))
        .await;
    let frame = c.recv_within(Duration::from_secs(60)).await;
    let sid = frame["result"]["sessionId"]
        .as_str()
        .expect("K1 装配必须离线成功（provider 构造不发请求）")
        .to_string();

    // prompt → LLM 不可达（127.0.0.1:9 连接拒绝）→ loop 侧恢复环重试耗尽
    // （含退避，实测 ~15s）→ Error 事件 → refusal + 错误文本收尾 chunk。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 2, "method": "session/prompt",
                   "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "hi"}]}}),
    )
    .await;
    let frame = loop {
        let f = c.recv_within(Duration::from_secs(115)).await;
        if f.get("id").is_some() {
            break f; // prompt 响应（此前可能有收尾 chunk 通知）
        }
        // update 通知：错误结局的收尾 chunk 必须先于响应到达。
        assert_eq!(f["method"], "session/update");
        assert_eq!(
            f["params"]["update"]["sessionUpdate"], "agent_message_chunk",
            "失败结局的收尾文本: {f}"
        );
    };
    assert_eq!(frame["id"], 2);
    assert_eq!(
        frame["result"]["stopReason"], "refusal",
        "LLM 失败必须诚实映射 refusal"
    );
}
// ---------------------------------------------------------------------------
// BUG-20261117-060 回归锁（模式副本）
// ---------------------------------------------------------------------------

/// select! 循环里 broadcast recv 臂的 Closed 处理必须**禁用该臂**（标志 +
/// 前置条件）而非留空臂：Closed 态下 recv() 恒即时返回 Err(Closed)，空臂
/// 让外层 loop 每次迭代立即空转烧 CPU 直到 run 收尾（生产位点是
/// `LoopDriver::prompt` 的事件泵，需完整 agent 装配不可直驱，此处同形副本
/// 钉机制）。两个反例也一并钉死：
/// - handler 体里 `pending().await` 挂起 = select 进入 handler 后只 poll
///   handler，handle 分支饿死成永久死锁（首轮修复实测：本测试 60s 不返）；
/// - 空臂 = passes 计数在 handle 未完成窗口内是十万次级爆炸。
#[tokio::test]
async fn select_closed_recv_arm_must_park_not_hot_spin() {
    let (tx, mut rx) = tokio::sync::broadcast::channel::<u32>(4);
    drop(tx); // session 被拆：sender 全消失 → 排干缓冲后 recv 恒 Err(Closed)
    let handle = tokio::spawn(async {
        // 模拟 run_with_trace 仍在跑（50ms 窗口足够区分：禁臂形态 2 轮 vs
        // 空臂形态十万轮级空转）。
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        42u32
    });
    tokio::pin!(handle);
    let mut rx_closed = false;
    let mut passes = 0usize;
    let result = loop {
        passes += 1;
        tokio::select! {
            biased;
            res = &mut handle => break res,
            ev = rx.recv(), if !rx_closed => match ev {
                Ok(_) => {}
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    // 与生产 LoopDriver::prompt 的 Closed 臂同款：置标志禁臂。
                    rx_closed = true;
                }
            },
        }
    };
    let result = result.expect("handle join ok");
    assert_eq!(result, 42, "Closed 后仍须等 run 收尾（handle 结果不丢）");
    assert_eq!(
        passes, 2,
        "首轮 Closed 置标志、次轮起只剩 handle 臂等收尾——固定 2 轮；         空臂形态此处是空转计数爆炸（断言必炸）"
    );
}

// ---------------------------------------------------------------------------
// 会话表有界化（BUG-20261117-072）：LRU 逐出 + cwd 存根透明重装
// ---------------------------------------------------------------------------

/// 会话新建 helper：session/new 往返取回 sessionId（inline 处理，响应
/// 顺序确定；调用方须无在飞 prompt 响应帧干扰）。
async fn new_session(c: &mut TestClient, cwd: &std::path::Path, id: u64) -> String {
    c.send(&json!({"jsonrpc": "2.0", "id": id, "method": "session/new",
                   "params": {"cwd": cwd.to_string_lossy()}}))
        .await;
    let frame = c.recv().await;
    frame["result"]["sessionId"].as_str().unwrap().to_string()
}

/// 接收直到指定 id 的响应帧（跳过 notification），不发送任何请求。
async fn recv_response(c: &mut TestClient, id: u64) -> Value {
    loop {
        let frame = c.recv().await;
        if frame["method"].is_null() {
            assert_eq!(frame["id"], id, "响应 id 错位: {frame}");
            return frame;
        }
    }
}

/// 短 prompt 往返 helper：发送 + 接收（跳过 notification）。
async fn prompt_ok(c: &mut TestClient, sid: &str, id: u64) -> Value {
    c.send(
        &json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt",
                   "params": {"sessionId": sid, "prompt": [
                       {"type": "text", "text": "hi"}]}}),
    )
    .await;
    recv_response(c, id).await
}

/// created 记录中指定 sid 的装配次数（重装断言用）。
fn create_count(created: &Mutex<Vec<(String, Arc<PermissionGate>)>>, sid: &str) -> usize {
    created
        .lock()
        .unwrap()
        .iter()
        .filter(|(s, _)| s == sid)
        .count()
}

#[tokio::test]
async fn session_overflow_evicts_lru_and_rebuilds_on_prompt() {
    let script = vec![FakeAction::Finish(TurnOutcome::Completed("ok".to_string()))];
    let (mut c, created, _) = start_server(script).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    let dir = tempfile::tempdir().unwrap();

    let sid_a = new_session(&mut c, dir.path(), 1).await;
    let sid_b = new_session(&mut c, dir.path(), 2).await;
    // B 先用一次（prompt 盖 last_used）→ A 成为 LRU 最旧。
    prompt_ok(&mut c, &sid_b, 10).await;
    // 填满到 cap（MAX_ACP_SESSIONS）：A + B + 30 = 32。
    for i in 0..MAX_ACP_SESSIONS - 2 {
        new_session(&mut c, dir.path(), 100 + i as u64).await;
    }
    // 第 33 个：触发逐出——victim = A（B 用过、30 个中间者更晚入册）。
    let _sid_c = new_session(&mut c, dir.path(), 200).await;
    assert_eq!(create_count(&created, &sid_a), 1, "逐出本身不重跑工厂");
    // B 未被逐（LRU 顺序正确）：仍活着，不重装。
    prompt_ok(&mut c, &sid_b, 11).await;
    assert_eq!(create_count(&created, &sid_b), 1, "存活会话不应重装");
    // 被逐的 A 再 prompt：透明重装（工厂第二次装配同 sid）+ 正常完成。
    // 重装入册后的回捞逐出会拿走一个中间者（B 刚盖章、A 被排除——
    // 均不受伤）。
    let frame = prompt_ok(&mut c, &sid_a, 12).await;
    assert_eq!(frame["result"]["stopReason"], "end_turn");
    assert_eq!(create_count(&created, &sid_a), 2, "被逐会话应透明重装");
    // A 重装后的连带逐出不伤 B：仍活着，不重装。
    prompt_ok(&mut c, &sid_b, 13).await;
    assert_eq!(create_count(&created, &sid_b), 1, "存活会话不应重装");
}

/// 首个会话用挂起脚本、其余用即完成脚本的工厂（在飞避让测试专用：
/// 0 号会话停飞、其余/重装走完成脚本；两个内层 FakeFactory 共享同一
/// created 记录，装配计数聚合可断言）。
struct FirstParksRestFinishFactory {
    park: FakeFactory,
    done: FakeFactory,
    n: AtomicU64,
}

impl SessionFactory for FirstParksRestFinishFactory {
    fn create<'a>(
        &'a self,
        cwd: PathBuf,
        session_id: String,
        gate: Arc<PermissionGate>,
    ) -> Pin<Box<dyn Future<Output = Result<Box<dyn PromptDriver>, String>> + Send + 'a>> {
        Box::pin(async move {
            let idx = self.n.fetch_add(1, Ordering::SeqCst);
            let ff = if idx == 0 { &self.park } else { &self.done };
            ff.create(cwd, session_id, gate).await
        })
    }
}

#[tokio::test]
async fn eviction_skips_in_flight_turn() {
    // 挂起脚本先 Emit（update 到客端 = turn_lock 已被持有）再等 cancel，
    // 收尾显式 Finish(Cancelled)（真驱动语义：取消返回 Cancelled，无
    // 收尾 chunk）；完成脚本 Emit 后立即 Completed。
    let created = Arc::new(Mutex::new(Vec::new()));
    let perm_log = Arc::new(Mutex::new(Vec::new()));
    let park_script = vec![
        FakeAction::Emit(tool_started_update("t1", "exec", "sleep")),
        FakeAction::WaitCancel,
        FakeAction::Finish(TurnOutcome::Cancelled),
    ];
    let done_script = vec![
        FakeAction::Emit(tool_started_update("t1", "exec", "work")),
        FakeAction::Finish(TurnOutcome::Completed("ok".to_string())),
    ];
    let factory = Arc::new(FirstParksRestFinishFactory {
        park: FakeFactory {
            script: park_script,
            created: Arc::clone(&created),
            perm_log: Arc::clone(&perm_log),
        },
        done: FakeFactory {
            script: done_script,
            created: Arc::clone(&created),
            perm_log,
        },
        n: AtomicU64::new(0),
    });
    let mut c = start_with_factory(factory).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    let dir = tempfile::tempdir().unwrap();

    let sid_a = new_session(&mut c, dir.path(), 1).await;
    let sid_b = new_session(&mut c, dir.path(), 2).await;
    c.send(
        &json!({"jsonrpc": "2.0", "id": 10, "method": "session/prompt",
                   "params": {"sessionId": sid_a, "prompt": [
                       {"type": "text", "text": "park me"}]}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["method"], "session/update", "首帧应为 A 的 update");
    // 填满到 cap 再溢出一个：A 在飞不可逐 → victim 顺延到 B（最旧空闲）。
    for i in 0..MAX_ACP_SESSIONS - 2 {
        new_session(&mut c, dir.path(), 100 + i as u64).await;
    }
    new_session(&mut c, dir.path(), 200).await;
    // B 被逐：prompt B → 透明重装（update 到达 = 重装已完成、新轮已起）
    // → 收尾 chunk + end_turn。重装后的回捞逐出拿走一个中间者（A 在飞
    // 避让、B 被排除），无断言受伤。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 11, "method": "session/prompt",
                   "params": {"sessionId": sid_b, "prompt": [
                       {"type": "text", "text": "hi"}]}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["method"], "session/update", "B 重装轮 update 缺失");
    let frame = recv_response(&mut c, 11).await;
    assert_eq!(frame["result"]["stopReason"], "end_turn");
    assert_eq!(create_count(&created, &sid_b), 2, "B 应被逐出并重装");
    // A 未被逐：cancel 收尾（挂起脚本显式 Cancelled，无收尾 chunk）。
    c.send(&json!({"jsonrpc": "2.0", "method": "session/cancel",
                   "params": {"sessionId": sid_a}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 10, "A 的取消响应 id 错位: {frame}");
    assert_eq!(frame["result"]["stopReason"], "cancelled");
    // A 再 prompt：存活命中（不重装）——update 到达即解析已定，随后
    // cancel 收尾防泄漏。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 12, "method": "session/prompt",
                   "params": {"sessionId": sid_a, "prompt": [
                       {"type": "text", "text": "park again"}]}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["method"], "session/update", "A 存活轮 update 缺失");
    assert_eq!(create_count(&created, &sid_a), 1, "在飞会话不应被逐出");
    c.send(&json!({"jsonrpc": "2.0", "method": "session/cancel",
                   "params": {"sessionId": sid_a}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 12, "A 二次取消响应 id 错位: {frame}");
}

/// 二次装配失败工厂：同 sid 第二次 create 报错（重装失败路径专用）。
struct RebuildFailFactory {
    inner: FakeFactory,
    seen: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl SessionFactory for RebuildFailFactory {
    fn create<'a>(
        &'a self,
        cwd: PathBuf,
        session_id: String,
        gate: Arc<PermissionGate>,
    ) -> Pin<Box<dyn Future<Output = Result<Box<dyn PromptDriver>, String>> + Send + 'a>> {
        Box::pin(async move {
            if !self.seen.lock().unwrap().insert(session_id.clone()) {
                return Err("rebuild boom".to_string());
            }
            self.inner.create(cwd, session_id, gate).await
        })
    }
}

#[tokio::test]
async fn evicted_session_rebuild_failure_maps_32603_vs_unknown_32602() {
    let dir = tempfile::tempdir().unwrap();
    let factory = Arc::new(RebuildFailFactory {
        inner: FakeFactory {
            script: vec![FakeAction::Finish(TurnOutcome::Completed("ok".to_string()))],
            created: Arc::new(Mutex::new(Vec::new())),
            perm_log: Arc::new(Mutex::new(Vec::new())),
        },
        seen: std::sync::Mutex::new(std::collections::HashSet::new()),
    });
    let mut c = start_with_factory(factory).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;

    let sid = new_session(&mut c, dir.path(), 1).await;
    // 填满并溢出一个：sid（最早入册、从未使用）被逐。
    for i in 0..MAX_ACP_SESSIONS - 1 {
        new_session(&mut c, dir.path(), 100 + i as u64).await;
    }
    new_session(&mut c, dir.path(), 200).await;
    // 被逐 sid 再 prompt：重装失败 → -32603（区别于真未知）。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 10, "method": "session/prompt",
                   "params": {"sessionId": sid, "prompt": [
                       {"type": "text", "text": "hi"}]}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["error"]["code"], -32603, "frame: {frame}");
    assert!(
        frame["error"]["message"]
            .as_str()
            .unwrap()
            .contains("session rebuild failed")
    );
    // 真未知 sid（无存根）维持 -32602 原语义——两态可区分。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 11, "method": "session/prompt",
                   "params": {"sessionId": "never-existed", "prompt": [
                       {"type": "text", "text": "hi"}]}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["error"]["code"], -32602, "frame: {frame}");
}

/// BUG-20261208-069：已返回会话在进入 turn 前不可被并发 evict 逐出（重装+命中双路径，含释放后可逐红证对照）。
#[tokio::test]
async fn returned_session_is_not_evictable_before_prompt_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel::<Value>(16);
    let pending = Arc::new(PendingPermissions::new());
    let core = AcpServerCore {
        sessions: Mutex::new(HashMap::new()),
        session_stubs: Mutex::new(HashMap::new()),
        outbound: tx,
        pending: Arc::clone(&pending),
        factory: Arc::new(FakeFactory {
            script: vec![FakeAction::Finish(TurnOutcome::Completed("ok".into()))],
            created: Arc::new(Mutex::new(Vec::new())),
            perm_log: Arc::new(Mutex::new(Vec::new())),
        }),
        registry_path: None,
        registry_io: Mutex::new(()),
        version: "test".to_string(),
    };

    // 31 个在飞会话占满至 cap-1；S 只留存根。
    let mut held: Vec<tokio::sync::OwnedMutexGuard<()>> = Vec::new();
    {
        let mut sessions = core.sessions.lock().unwrap();
        for i in 0..MAX_ACP_SESSIONS - 1 {
            let gate = Arc::new(PermissionGate::new(
                format!("busy-{i}"),
                core.outbound.clone(),
                Arc::clone(&pending),
            ));
            let s = Arc::new(AcpSession {
                driver: Box::new(FakeDriver {
                    actions: vec![FakeAction::Finish(TurnOutcome::Completed("ok".into()))],
                    gate,
                    perm_log: Arc::new(Mutex::new(Vec::new())),
                }),
                cancel: Mutex::new(None),
                turn_lock: Arc::new(tokio::sync::Mutex::new(())),
            });
            held.push(
                Arc::clone(&s.turn_lock)
                    .try_lock_owned()
                    .expect("新锁必空闲"),
            );
            sessions.insert(format!("busy-{i}"), s);
        }
    }
    core.session_stubs.lock().unwrap().insert(
        "S".to_string(),
        SessionStub {
            cwd: dir.path().to_path_buf(),
            last_used: Instant::now(),
        },
    );

    // 1. 重装路径：返回值即持 guard，并发 evict 不得逐出 S。
    let (_s, guard) = core
        .get_or_rebuild_session("S")
        .await
        .expect("存根在，重装必成功");
    core.evict_idle_session(None);
    assert!(
        core.sessions.lock().unwrap().contains_key("S"),
        "重装路径已返回会话不得被并发逐出"
    );

    // 2. 命中路径：释放上一轮 guard 后再解析已入册的 S，同样不可逐。
    drop(guard);
    let (_s2, guard2) = core
        .get_or_rebuild_session("S")
        .await
        .expect("在册会话命中必成功");
    core.evict_idle_session(None);
    assert!(
        core.sessions.lock().unwrap().contains_key("S"),
        "命中路径已返回会话不得被并发逐出"
    );

    // 3. 红证对照：释放 guard 后空闲会话 S 必须可被逐出。
    drop(guard2);
    core.evict_idle_session(None);
    assert!(
        !core.sessions.lock().unwrap().contains_key("S"),
        "释放 guard 后空闲会话必须可被逐出"
    );
    drop(held);
}

/// BUG-20261208-069：同 sid 等 turn_lock 期间原会话被逐出时，等待者不得返回孤儿 Arc，须重试重装。
#[tokio::test]
async fn waiter_rebuilds_when_session_evicted_before_turn_lock_acquired() {
    let dir = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel::<Value>(16);
    let pending = Arc::new(PendingPermissions::new());
    let created = Arc::new(Mutex::new(Vec::new()));
    let core = Arc::new(AcpServerCore {
        sessions: Mutex::new(HashMap::new()),
        session_stubs: Mutex::new(HashMap::new()),
        outbound: tx,
        pending: Arc::clone(&pending),
        factory: Arc::new(FakeFactory {
            script: vec![FakeAction::Finish(TurnOutcome::Completed("ok".into()))],
            created: Arc::clone(&created),
            perm_log: Arc::new(Mutex::new(Vec::new())),
        }),
        registry_path: None,
        registry_io: Mutex::new(()),
        version: "test".to_string(),
    });

    let gate = Arc::new(PermissionGate::new(
        "S".to_string(),
        core.outbound.clone(),
        Arc::clone(&pending),
    ));
    let old = Arc::new(AcpSession {
        driver: Box::new(FakeDriver {
            actions: vec![FakeAction::Finish(TurnOutcome::Completed("ok".into()))],
            gate,
            perm_log: Arc::new(Mutex::new(Vec::new())),
        }),
        cancel: Mutex::new(None),
        turn_lock: Arc::new(tokio::sync::Mutex::new(())),
    });
    let first_guard = Arc::clone(&old.turn_lock)
        .try_lock_owned()
        .expect("新锁必空闲");
    core.sessions
        .lock()
        .unwrap()
        .insert("S".to_string(), Arc::clone(&old));
    core.session_stubs.lock().unwrap().insert(
        "S".to_string(),
        SessionStub {
            cwd: dir.path().to_path_buf(),
            last_used: Instant::now(),
        },
    );

    // 第二个 prompt 命中 old 但撞上 first_guard，挂起等锁。
    let core_bg = Arc::clone(&core);
    let handle = tokio::spawn(async move { core_bg.get_or_rebuild_session("S").await });
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }

    // 模拟原会话在等待窗内被逐出后再释锁。
    core.sessions.lock().unwrap().remove("S");
    drop(first_guard);

    let (returned, _guard2) = handle.await.unwrap().expect("存根仍在，重试透明重装必成功");
    assert!(
        !Arc::ptr_eq(&old, &returned),
        "等待者不得返回已被逐出的孤儿 Arc"
    );
    assert!(
        core.sessions
            .lock()
            .unwrap()
            .get("S")
            .is_some_and(|cur| Arc::ptr_eq(cur, &returned)),
        "重装后的会话必须在册且与返回 Arc 同源"
    );
    assert_eq!(created.lock().unwrap().len(), 1, "应恰好触发一次透明重装");
}

#[tokio::test]
async fn soft_cap_when_all_turns_in_flight_admits_new_session() {
    // 挂起脚本收尾显式 Finish(Cancelled)——取消轮只有响应帧、无收尾
    // chunk（裸 WaitCancel fall-through 到 Completed 会混入无 id 帧，
    // 干扰排干断言）。
    let script = vec![
        FakeAction::Emit(tool_started_update("t1", "exec", "sleep")),
        FakeAction::WaitCancel,
        FakeAction::Finish(TurnOutcome::Cancelled),
    ];
    let (mut c, created, _) = start_server(script).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    let dir = tempfile::tempdir().unwrap();

    let mut sids = Vec::new();
    for i in 0..MAX_ACP_SESSIONS {
        sids.push(new_session(&mut c, dir.path(), i as u64).await);
    }
    // 全部 cap 个 prompt 挂起（各自先发一条 update——update 到客端即
    // cancel 令牌已登记，随后 cancel 必命中）。
    for (i, sid) in sids.iter().enumerate() {
        c.send(
            &json!({"jsonrpc": "2.0", "id": 1000 + i, "method": "session/prompt",
                       "params": {"sessionId": sid, "prompt": [
                           {"type": "text", "text": "park"}]}}),
        )
        .await;
    }
    for _ in 0..sids.len() {
        let frame = c.recv().await;
        assert_eq!(frame["method"], "session/update", "frame: {frame}");
    }
    // 第 cap+1 个 session/new：全忙 → 软上限放行（不逐出不拒绝）。
    let sid_extra = new_session(&mut c, dir.path(), 9999).await;
    sids.push(sid_extra);
    // 排干：逐个 cancel（响应完成顺序并发不定 → 按 id 集合断言）。
    for sid in sids.iter().take(MAX_ACP_SESSIONS) {
        c.send(&json!({"jsonrpc": "2.0", "method": "session/cancel",
                       "params": {"sessionId": sid}}))
            .await;
    }
    let mut drained = std::collections::HashSet::new();
    for _ in 0..MAX_ACP_SESSIONS {
        let frame = c.recv().await;
        let id = frame["id"].as_u64().expect("响应 id 缺失") as usize;
        assert!(
            (1000..1000 + MAX_ACP_SESSIONS).contains(&id),
            "越界响应 id: {frame}"
        );
        assert_eq!(frame["result"]["stopReason"], "cancelled", "frame: {frame}");
        drained.insert(id);
    }
    assert_eq!(
        drained.len(),
        MAX_ACP_SESSIONS,
        "响应 id 应恰好覆盖全部 prompt"
    );
    // 软上限路径未逐出任何会话：工厂装配次数 = cap 原装 + 1 新会话。
    {
        let created = created.lock().unwrap();
        assert_eq!(
            created.len(),
            MAX_ACP_SESSIONS + 1,
            "软上限不应逐出任何会话"
        );
    }
    // 追加会话照常可用（脚本共享 → 走挂起形态：update 后 cancel 收尾）。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 5000, "method": "session/prompt",
                   "params": {"sessionId": sids[MAX_ACP_SESSIONS], "prompt": [
                       {"type": "text", "text": "hi"}]}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["method"], "session/update", "追加会话轮 update 缺失");
    c.send(&json!({"jsonrpc": "2.0", "method": "session/cancel",
                   "params": {"sessionId": sids[MAX_ACP_SESSIONS]}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 5000, "追加会话响应 id 错位: {frame}");
}

// ---------------------------------------------------------------------------
// B67 会话生命周期（load/resume/close/list）+ 持久基座
// ---------------------------------------------------------------------------

/// 起 registry 接线的 duplex server（假工厂）。registry 路径由调用方给
/// （tempdir，调用方持至函数尾防提前清理）。
async fn start_server_with_registry(
    script: Vec<FakeAction>,
    registry_path: PathBuf,
) -> (
    TestClient,
    Arc<Mutex<Vec<(String, Arc<PermissionGate>)>>>,
    Arc<Mutex<Vec<PermissionOutcome>>>,
) {
    let (client_side, server_side) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server_side);
    let created = Arc::new(Mutex::new(Vec::new()));
    let perm_log = Arc::new(Mutex::new(Vec::new()));
    let factory = Arc::new(FakeFactory {
        script,
        created: Arc::clone(&created),
        perm_log: Arc::clone(&perm_log),
    });
    tokio::spawn(serve_with_registry(
        sr,
        sw,
        factory,
        "test-1.0".to_string(),
        registry_path,
    ));
    (TestClient::new(client_side), created, perm_log)
}

/// 注册表 seed 条目（测试用捷径：直写文件，绕过 server）。
fn seed_registry(path: &std::path::Path, entries: &[(&str, &std::path::Path)]) {
    let list: Vec<RegistryEntry> = entries
        .iter()
        .map(|(sid, cwd)| RegistryEntry {
            session_id: (*sid).to_string(),
            cwd: cwd.to_path_buf(),
            updated_at: String::new(),
        })
        .collect();
    registry_write(path, &list).unwrap();
}

/// 未知会话 load = -32002（spec：session not found）。
#[tokio::test]
async fn session_load_unknown_session_is_minus_32002() {
    let (mut c, _, _) = start_server(vec![]).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    let cwd = tempfile::tempdir().unwrap();
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/load",
                   "params": {"sessionId": "ghost", "cwd": cwd.path().to_string_lossy()}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 1);
    assert_eq!(frame["error"]["code"], -32002);
    assert!(
        frame["error"]["message"]
            .as_str()
            .unwrap()
            .contains("ghost")
    );
}

/// load 全链（registry seed → 装配重建 → chat_log 逐行重放 → 空对象
/// 响应）：重放 update 严格先于响应（outbound FIFO），user→user_message_chunk
/// / assistant→agent_message_chunk 顺序钉死；cwd 缺省由注册表条目补齐。
/// chat_log 走真 home（goals_engine_tests 先例）：固定会话键幂等预清 +
/// 测毕清理。
#[tokio::test]
async fn session_load_replays_history_then_empty_result() {
    let registry_dir = tempfile::tempdir().unwrap();
    let reg = registry_dir.path().join("acp_sessions.json");
    let cwd = tempfile::tempdir().unwrap();
    let sid = "b67-load-fixed";
    let sk = session_chat_key(sid);
    nemesis_agent::chat_log::delete_chat_log(&sk); // 幂等预清
    nemesis_agent::chat_log::append_chat_log(&sk, "user", "u1");
    nemesis_agent::chat_log::append_chat_log(&sk, "assistant", "a1");
    seed_registry(&reg, &[(sid, cwd.path())]);

    let (mut c, created, _) = start_server_with_registry(vec![], reg.clone()).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    // cwd 不带——由注册表条目补齐（resolve_load_cwd 臂 2）。
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/load",
                   "params": {"sessionId": sid}}))
        .await;
    let u = c.recv().await;
    assert_eq!(u["method"], "session/update", "重放帧缺失: {u}");
    assert_eq!(u["params"]["sessionId"], sid);
    assert_eq!(u["params"]["update"]["sessionUpdate"], "user_message_chunk");
    assert_eq!(u["params"]["update"]["content"]["text"], "u1");
    let a = c.recv().await;
    assert_eq!(a["method"], "session/update");
    assert_eq!(
        a["params"]["update"]["sessionUpdate"],
        "agent_message_chunk"
    );
    assert_eq!(a["params"]["update"]["content"]["text"], "a1");
    let done = c.recv().await;
    assert_eq!(done["id"], 1);
    assert_eq!(done["result"], json!({}), "load 完成回空对象");
    // 重建装配恰发生一次（工厂调用；会话此前不在内存）。
    assert_eq!(created.lock().unwrap().len(), 1, "load 必须触发装配重建");
    nemesis_agent::chat_log::delete_chat_log(&sk);
}

/// resume：同装配重建，**不重放**——响应前不得夹任何 session/update
/// （spec MUST NOT）。
#[tokio::test]
async fn session_resume_rebuilds_without_replay() {
    let registry_dir = tempfile::tempdir().unwrap();
    let reg = registry_dir.path().join("acp_sessions.json");
    let cwd = tempfile::tempdir().unwrap();
    let sid = "b67-resume-fixed";
    let sk = session_chat_key(sid);
    nemesis_agent::chat_log::delete_chat_log(&sk);
    nemesis_agent::chat_log::append_chat_log(&sk, "user", "u1");
    nemesis_agent::chat_log::append_chat_log(&sk, "assistant", "a1");
    seed_registry(&reg, &[(sid, cwd.path())]);

    let (mut c, _, _) = start_server_with_registry(vec![], reg.clone()).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    c.send(
        &json!({"jsonrpc": "2.0", "id": 1, "method": "session/resume",
                   "params": {"sessionId": sid, "cwd": cwd.path().to_string_lossy()}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 1, "resume 不得重放任何 update（首帧即响应）");
    assert_eq!(frame["result"], json!({}));
    nemesis_agent::chat_log::delete_chat_log(&sk);
}

/// close 幂等（未知会话同样 {}）+ 摘除三表（内存/存根/注册表）——摘除后
/// load 变 -32002，list 不再含该条目。
#[tokio::test]
async fn session_close_idempotent_and_removes_everywhere() {
    let registry_dir = tempfile::tempdir().unwrap();
    let reg = registry_dir.path().join("acp_sessions.json");
    let cwd = tempfile::tempdir().unwrap();
    let sid = "b67-close-fixed";
    seed_registry(&reg, &[(sid, cwd.path())]);

    let (mut c, _, _) = start_server_with_registry(vec![], reg.clone()).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;

    // ① close 未知会话 = 幂等空对象。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 1, "method": "session/close",
                   "params": {"sessionId": "never-existed"}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 1);
    assert_eq!(frame["result"], json!({}), "close 未知会话必须幂等回空对象");

    // ② close 已知会话（registry seed）→ 回空对象。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 2, "method": "session/close",
                   "params": {"sessionId": sid}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 2);
    assert_eq!(frame["result"], json!({}));

    // ③ 摘除后 load = -32002（注册表条目已移除）。
    c.send(&json!({"jsonrpc": "2.0", "id": 3, "method": "session/load",
                   "params": {"sessionId": sid, "cwd": cwd.path().to_string_lossy()}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(
        frame["error"]["code"], -32002,
        "close 后 load 必须报未知会话"
    );

    // ④ list 不再含该条目。
    c.send(&json!({"jsonrpc": "2.0", "id": 4, "method": "session/list", "params": {}}))
        .await;
    let frame = c.recv().await;
    let sessions = frame["result"]["sessions"].as_array().unwrap();
    assert!(
        !sessions.iter().any(|s| s["sessionId"] == sid),
        "close 后 list 不得残留条目: {sessions:?}"
    );

    // ⑤ 再 close 同一会话：幂等依旧。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 5, "method": "session/close",
                   "params": {"sessionId": sid}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 5);
    assert_eq!(frame["result"], json!({}));
}

/// close 取消在飞 turn：prompt 飞行中（Emit 已出 = token 已注册）发
/// close → 在飞轮收 cancel → 响应 stopReason=cancelled。
#[tokio::test]
async fn session_close_cancels_inflight_turn() {
    let script = vec![
        FakeAction::Emit(tool_started_update("call-1", "exec", "sleep")),
        FakeAction::WaitCancel,
        FakeAction::Finish(TurnOutcome::Cancelled),
    ];
    let (mut c, _, _) = start_server(script).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    let dir = tempfile::tempdir().unwrap();
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/new",
                   "params": {"cwd": dir.path().to_string_lossy()}}))
        .await;
    let sid = c.recv().await["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    c.send(
        &json!({"jsonrpc": "2.0", "id": 2, "method": "session/prompt",
                   "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "x"}]}}),
    )
    .await;
    // Emit 帧到达 = token 已注册（注册先于驱动执行）。
    let frame = c.recv().await;
    assert_eq!(frame["method"], "session/update");

    // close（不是 session/cancel）：同样必须掐断在飞轮。close 任务与
    // prompt 任务并发——close 的响应不等待在飞轮收尾（spec 只要求取消
    // 在飞工作 + 释放资源，取消异步生效），两帧顺序不钉死、按收序校验
    // 内容（close 先到是常态路径）。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 3, "method": "session/close",
                   "params": {"sessionId": sid}}),
    )
    .await;
    let mut got_close_result = false;
    let mut got_cancelled_turn = false;
    for _ in 0..2 {
        let frame = c.recv().await;
        if frame["id"] == 3 && frame["result"] == json!({}) {
            got_close_result = true;
        } else if frame["id"] == 2 && frame["result"]["stopReason"] == "cancelled" {
            got_cancelled_turn = true;
        } else {
            panic!("close/prompt 之外的帧: {frame}");
        }
    }
    assert!(
        got_close_result && got_cancelled_turn,
        "close 响应 + 在飞轮 cancelled 结局都必须到达（close={got_close_result} cancelled={got_cancelled_turn}）"
    );
}

/// 可卡住的装配工厂（close 竞态专用）：对 `park_sid` 指定的会话，
/// `create` 记完账后发 entered 信号并停到 release 放行（模拟完整 K1
/// 装配的秒级窗口）；其余会话照 FakeFactory 即返。
struct ParkingFactory {
    inner: FakeFactory,
    park_sid: Mutex<Option<String>>,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl ParkingFactory {
    fn new(script: Vec<FakeAction>, park_sid: Option<String>) -> Self {
        Self {
            inner: FakeFactory {
                script,
                created: Arc::new(Mutex::new(Vec::new())),
                perm_log: Arc::new(Mutex::new(Vec::new())),
            },
            park_sid: Mutex::new(park_sid),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        }
    }

    /// 等到工厂进入停住会话的装配（5s 未进入 = 用例失败）。
    async fn wait_entered(&self) {
        tokio::time::timeout(Duration::from_secs(5), self.entered.notified())
            .await
            .expect("装配应已进入（停住）");
    }

    /// 放行停住的装配。
    fn release(&self) {
        self.release.notify_one();
    }
}

impl SessionFactory for ParkingFactory {
    fn create<'a>(
        &'a self,
        cwd: PathBuf,
        session_id: String,
        gate: Arc<PermissionGate>,
    ) -> Pin<Box<dyn Future<Output = Result<Box<dyn PromptDriver>, String>> + Send + 'a>> {
        Box::pin(async move {
            let park = self
                .park_sid
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|s| s == session_id);
            let driver = self.inner.create(cwd, session_id, gate).await?;
            if park {
                self.entered.notify_one();
                self.release.notified().await;
            }
            Ok(driver)
        })
    }
}

/// registry 接线 + 自定义工厂版 start_server（close 竞态用例专用）。
async fn start_server_with_factory_and_registry(
    factory: Arc<dyn SessionFactory>,
    registry_path: PathBuf,
) -> TestClient {
    let (client_side, server_side) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server_side);
    tokio::spawn(serve_with_registry(
        sr,
        sw,
        factory,
        "test-1.0".to_string(),
        registry_path,
    ));
    TestClient::new(client_side)
}

/// close 与在飞重建竞态（load 臂；复查修复回归锁）：装配停在 K1 窗口时
/// close 先回 `{}`；放行后重建结果被**丢弃**——load 回 -32002 session not
/// found（与 close 之后到达的 load 同款响应），会话不复活：prompt =
/// unknown、不触发第二次装配、list / 注册表文件无残留。
/// 修复前：close 只摘到空表，装配完成后照常入册——已关闭会话复活成
/// live（无存根无注册表条目的孤儿）并可继续被 prompt。
#[tokio::test]
async fn session_close_during_rebuild_discards_rebuilt_session() {
    let registry_dir = tempfile::tempdir().unwrap();
    let reg = registry_dir.path().join("acp_sessions.json");
    let cwd = tempfile::tempdir().unwrap();
    let sid = "b67-race-load";
    seed_registry(&reg, &[(sid, cwd.path())]);

    let factory = Arc::new(ParkingFactory::new(vec![], Some(sid.to_string())));
    let mut c = start_server_with_factory_and_registry(factory.clone(), reg.clone()).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;

    // load：装配进入并停住。
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/load",
                   "params": {"sessionId": sid}}))
        .await;
    factory.wait_entered().await;

    // 装配在飞时 close：立即回空对象（不被在飞装配阻塞）。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 2, "method": "session/close",
                   "params": {"sessionId": sid}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 2, "装配在飞时 close 须先行返回: {frame}");
    assert_eq!(frame["result"], json!({}));

    // 放行装配：重建结果丢弃，load 回 session not found（其前不得夹任何
    // 重放帧——重放根本没发生）。
    factory.release();
    let frame = c.recv().await;
    assert_eq!(frame["id"], 1, "close 之后不得出现重放帧: {frame}");
    assert_eq!(
        frame["error"]["code"], -32002,
        "close 先行 → load = session not found: {frame}"
    );
    assert!(frame["error"]["message"].as_str().unwrap().contains(sid));

    // 会话未复活：prompt = unknown session，且不触发第二次装配。
    let frame = prompt_ok(&mut c, sid, 3).await;
    assert_eq!(
        frame["error"]["code"], -32602,
        "已关闭会话不得被 prompt 复活: {frame}"
    );
    assert_eq!(
        create_count(&factory.inner.created, sid),
        1,
        "被丢弃的重建不得重跑"
    );

    // list 与注册表文件均无残留。
    c.send(&json!({"jsonrpc": "2.0", "id": 4, "method": "session/list", "params": {}}))
        .await;
    let frame = c.recv().await;
    let sessions = frame["result"]["sessions"].as_array().unwrap();
    assert!(
        sessions.is_empty(),
        "close 后 list 不得残留条目: {sessions:?}"
    );
    assert!(
        registry_read(&reg).is_empty(),
        "close 后注册表文件不得残留条目"
    );
}

/// close 与在飞重建竞态（prompt 臂）：被 LRU 逐出的会话再 prompt 触发
/// 透明重装，装配停在窗口时 close 先回 `{}`；放行后该轮**不得开跑**
/// （驱动零 update），prompt 回 unknown sessionId，会话不复活。
#[tokio::test]
async fn session_close_during_transparent_rebuild_aborts_pending_prompt() {
    let registry_dir = tempfile::tempdir().unwrap();
    let reg = registry_dir.path().join("acp_sessions.json");
    let factory = Arc::new(ParkingFactory::new(
        vec![
            FakeAction::Emit(json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "SHOULD-NOT-RUN"},
            })),
            FakeAction::Finish(TurnOutcome::Completed("late".to_string())),
        ],
        None,
    ));
    let mut c = start_server_with_factory_and_registry(factory.clone(), reg.clone()).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    let dir = tempfile::tempdir().unwrap();

    // A 入册后被填满到 cap 逐出（cwd 存根保留 = 透明重装的依据）。
    let sid = new_session(&mut c, dir.path(), 1).await;
    for i in 0..MAX_ACP_SESSIONS {
        new_session(&mut c, dir.path(), 100 + i as u64).await;
    }
    *factory.park_sid.lock().unwrap() = Some(sid.clone());

    // prompt：透明重装进入并停住。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 10, "method": "session/prompt",
                   "params": {"sessionId": sid, "prompt": [{"type": "text", "text": "x"}]}}),
    )
    .await;
    factory.wait_entered().await;

    // 装配在飞时 close。
    c.send(
        &json!({"jsonrpc": "2.0", "id": 11, "method": "session/close",
                   "params": {"sessionId": sid}}),
    )
    .await;
    let frame = c.recv().await;
    assert_eq!(frame["id"], 11, "装配在飞时 close 须先行返回: {frame}");
    assert_eq!(frame["result"], json!({}));

    // 放行：该轮不开跑——驱动零 update，prompt 回 unknown sessionId。
    factory.release();
    let frame = c.recv().await;
    assert_eq!(
        frame["id"], 10,
        "被 close 的重装轮不得产出任何 update: {frame}"
    );
    assert_eq!(
        frame["error"]["code"], -32602,
        "close 先行 → 该轮 prompt = unknown sessionId: {frame}"
    );

    // 会话未复活：再 prompt 仍 unknown，重建不重跑；list 不含 A。
    let frame = prompt_ok(&mut c, &sid, 12).await;
    assert_eq!(
        frame["error"]["code"], -32602,
        "已关闭会话不得复活: {frame}"
    );
    assert_eq!(
        create_count(&factory.inner.created, &sid),
        2,
        "被丢弃的重建不得重跑"
    );
    c.send(&json!({"jsonrpc": "2.0", "id": 13, "method": "session/list", "params": {}}))
        .await;
    let frame = c.recv().await;
    let sessions = frame["result"]["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), MAX_ACP_SESSIONS, "其余会话不受影响");
    assert!(
        !sessions.iter().any(|s| s["sessionId"] == sid),
        "close 后 list 不得残留条目: {sessions:?}"
    );
}

// ---------------------------------------------------------------------------
// close 竞态防线原语（白盒回归锁；端到端竞态见上方两条 duplex 用例）
// ---------------------------------------------------------------------------

/// 白盒用 server core：出站接收端即弃（本组用例不出帧），注册表按参数接线。
fn core_for_test(registry_path: Option<PathBuf>) -> AcpServerCore {
    let (out_tx, _out_rx) = mpsc::channel::<Value>(8);
    AcpServerCore {
        sessions: Mutex::new(HashMap::new()),
        session_stubs: Mutex::new(HashMap::new()),
        outbound: out_tx,
        pending: Arc::new(PendingPermissions::new()),
        factory: Arc::new(FakeFactory {
            script: vec![],
            created: Arc::new(Mutex::new(Vec::new())),
            perm_log: Arc::new(Mutex::new(Vec::new())),
        }),
        version: "test-1.0".to_string(),
        registry_path,
        registry_io: Mutex::new(()),
    }
}

/// 白盒用会话（假驱动）。
fn session_for_test() -> Arc<AcpSession> {
    let (out_tx, _out_rx) = mpsc::channel::<Value>(8);
    Arc::new(AcpSession {
        driver: Box::new(FakeDriver {
            actions: vec![],
            gate: Arc::new(PermissionGate::new(
                "whitebox".to_string(),
                out_tx,
                Arc::new(PendingPermissions::new()),
            )),
            perm_log: Arc::new(Mutex::new(Vec::new())),
        }),
        cancel: Mutex::new(None),
        turn_lock: Arc::new(tokio::sync::Mutex::new(())),
    })
}

fn seed_stub(core: &AcpServerCore, sid: &str, cwd: PathBuf) {
    core.session_stubs.lock().unwrap().insert(
        sid.to_string(),
        SessionStub {
            cwd,
            last_used: Instant::now(),
        },
    );
}

fn stub_cwd(core: &AcpServerCore, sid: &str) -> Option<PathBuf> {
    core.session_stubs
        .lock()
        .unwrap()
        .get(sid)
        .map(|s| s.cwd.clone())
}

fn registered_ids(reg: &std::path::Path) -> Vec<String> {
    registry_read(reg)
        .into_iter()
        .map(|e| e.session_id)
        .collect()
}

/// 防线① 补种前置门：全新补种只在注册表条目在册时成立；条目已不在
/// （lookup 与补种之间被 close）= 拒绝并回滚，不留下「有存根无注册表」
/// 的半开态（存根在 = 透明重装的依据，留下即已关闭会话可被再次拉起）。
/// 既有存根（LRU 逐出后的会话）只更新 cwd，不受此门约束。
#[test]
fn seed_stub_requires_registry_entry_for_fresh_seed() {
    let dir = tempfile::tempdir().unwrap();
    let cwd_a = dir.path().join("a");
    let cwd_b = dir.path().join("b");

    // 注册表未接线：既有存根照常更新；无存根 = 无从证明开放 → 拒绝并回滚。
    let core = core_for_test(None);
    seed_stub(&core, "evicted", cwd_a.clone());
    assert_eq!(core.seed_stub_if_open("evicted", cwd_b.clone()), Ok(()));
    assert_eq!(stub_cwd(&core, "evicted"), Some(cwd_b.clone()));
    assert_eq!(core.seed_stub_if_open("unknown", cwd_a.clone()), Err(()));
    assert!(stub_cwd(&core, "unknown").is_none(), "被拒绝的补种须回滚");

    // 注册表接线：条目在册（进程重启后的 load）→ 补种成立；不在册 → 拒绝。
    let reg = dir.path().join("acp_sessions.json");
    seed_registry(&reg, &[("registered", cwd_a.as_path())]);
    let core = core_for_test(Some(reg));
    assert_eq!(core.seed_stub_if_open("registered", cwd_b.clone()), Ok(()));
    assert_eq!(stub_cwd(&core, "registered"), Some(cwd_b.clone()));
    assert_eq!(core.seed_stub_if_open("closed", cwd_a.clone()), Err(()));
    assert!(stub_cwd(&core, "closed").is_none());
    // 条目不在册但存根在（session/new 的注册表写失败）→ 仍可重装。
    seed_stub(&core, "unregistered", cwd_a.clone());
    assert_eq!(
        core.seed_stub_if_open("unregistered", cwd_b.clone()),
        Ok(())
    );
    assert_eq!(stub_cwd(&core, "unregistered"), Some(cwd_b.clone()));
}

/// 防线③ 注册表盖章的开放复核：存根已摘（装配返回与盖章之间被 close）
/// = 不盖章、不写回——否则把 close 刚摘掉的条目复活。
#[test]
fn registry_touch_refuses_when_session_closed() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("ws");
    let reg = dir.path().join("acp_sessions.json");
    seed_registry(&reg, &[("other", dir.path())]);
    let core = core_for_test(Some(reg.clone()));

    // 会话已关闭（无存根）：拒绝且注册表不变。
    assert!(!core.registry_touch("closed", cwd.clone()));
    assert_eq!(
        registered_ids(&reg),
        ["other"],
        "关闭的会话不得被盖章写回注册表"
    );

    // 开放（存根在册）：盖章落盘，updatedAt 非空。
    seed_stub(&core, "open", cwd.clone());
    assert!(core.registry_touch("open", cwd.clone()));
    let entries = registry_read(&reg);
    let open = entries
        .iter()
        .find(|e| e.session_id == "open")
        .expect("盖章应落盘");
    assert_eq!(open.cwd, cwd);
    assert!(!open.updated_at.is_empty());

    // 注册表未接线：无盘可写，恒视为成功（不阻断 load/resume）。
    assert!(core_for_test(None).registry_touch("x", cwd));
}

/// prompt 侧在飞 token 登记：live 复核与写入同临界区——会话已被 close
/// 摘除（或同 sid 已换成别的会话对象）= 不登记，调用方据此放弃本轮。
#[test]
fn turn_token_registration_requires_session_still_live() {
    let core = core_for_test(None);
    let session = session_for_test();
    core.sessions
        .lock()
        .unwrap()
        .insert("s".to_string(), Arc::clone(&session));

    let token = CancellationToken::new();
    assert!(core.register_turn_token("s", &session, &token));
    let written = session.cancel.lock().unwrap().is_some();
    assert!(written, "开放会话应登记 token");

    // close 摘除后：同一会话对象不再 live，不得登记。
    assert!(
        core.close_session_atomically("s").is_some(),
        "在飞 token 应被 close 取走"
    );
    let late = CancellationToken::new();
    assert!(!core.register_turn_token("s", &session, &late));
    let written = session.cancel.lock().unwrap().is_some();
    assert!(!written, "被拒的登记不得写入 token");

    // 同 sid 换成别的会话对象（并发重建的胜者）：旧对象同样不登记。
    let winner = session_for_test();
    core.sessions
        .lock()
        .unwrap()
        .insert("s".to_string(), Arc::clone(&winner));
    assert!(!core.register_turn_token("s", &session, &late));
    let written = session.cancel.lock().unwrap().is_some();
    assert!(!written);
    assert!(core.register_turn_token("s", &winner, &late));
}

/// close 原子临界区：注册表条目 / live 会话 / cwd 存根同临界区摘除 +
/// 取走在飞 token；重复 close 幂等。
#[test]
fn close_removes_all_three_tables_and_takes_in_flight_token() {
    let dir = tempfile::tempdir().unwrap();
    let reg = dir.path().join("acp_sessions.json");
    seed_registry(&reg, &[("a", dir.path()), ("b", dir.path())]);
    let core = core_for_test(Some(reg.clone()));
    let a = session_for_test();
    let b = session_for_test();
    for (sid, s) in [("a", &a), ("b", &b)] {
        core.sessions
            .lock()
            .unwrap()
            .insert(sid.to_string(), Arc::clone(s));
        seed_stub(&core, sid, dir.path().to_path_buf());
    }
    let token = CancellationToken::new();
    *a.cancel.lock().unwrap() = Some(token.clone());

    let taken = core
        .close_session_atomically("a")
        .expect("在飞 token 应被取走");
    assert!(!taken.is_cancelled(), "取消由调用方在锁外触发");
    let (has_a, has_b) = {
        let sessions = core.sessions.lock().unwrap();
        (sessions.contains_key("a"), sessions.contains_key("b"))
    };
    assert!(!has_a, "live 会话应摘除");
    assert!(has_b, "其余会话不受影响");
    assert!(stub_cwd(&core, "a").is_none(), "cwd 存根应摘除");
    assert!(stub_cwd(&core, "b").is_some());
    assert_eq!(registered_ids(&reg), ["b"], "注册表条目应摘除");
    let leftover = a.cancel.lock().unwrap().is_some();
    assert!(!leftover, "在飞 token 已被取走");
    // 重复 close 幂等（无在飞 token → None）。
    assert!(core.close_session_atomically("a").is_none());
}

/// list：注册表发现 + cwd 过滤（spec：无匹配回空数组，不报错）。
#[tokio::test]
async fn session_list_discovers_and_filters_by_cwd() {
    let registry_dir = tempfile::tempdir().unwrap();
    let reg = registry_dir.path().join("acp_sessions.json");
    let cwd_a = tempfile::tempdir().unwrap();
    let cwd_b = tempfile::tempdir().unwrap();
    seed_registry(&reg, &[("b67-a", cwd_a.path()), ("b67-b", cwd_b.path())]);

    let (mut c, _, _) = start_server_with_registry(vec![], reg.clone()).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;

    // 无过滤：两条全回。
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/list", "params": {}}))
        .await;
    let frame = c.recv().await;
    let sessions = frame["result"]["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2, "无过滤必须回全部注册表条目");
    let ids: Vec<&str> = sessions
        .iter()
        .map(|s| s["sessionId"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"b67-a") && ids.contains(&"b67-b"));

    // cwd 过滤：只回 cwd_a 那条。
    c.send(&json!({"jsonrpc": "2.0", "id": 2, "method": "session/list",
                   "params": {"cwd": cwd_a.path().to_string_lossy()}}))
        .await;
    let frame = c.recv().await;
    let sessions = frame["result"]["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1, "cwd 过滤必须收敛到单条: {sessions:?}");
    assert_eq!(sessions[0]["sessionId"], "b67-a");

    // 无匹配 cwd：空数组（spec MUST）。
    let other = tempfile::tempdir().unwrap();
    c.send(&json!({"jsonrpc": "2.0", "id": 3, "method": "session/list",
                   "params": {"cwd": other.path().to_string_lossy()}}))
        .await;
    let frame = c.recv().await;
    assert_eq!(
        frame["result"]["sessions"],
        json!([]),
        "无匹配必须回空数组不报错"
    );
}

/// session/new 落注册表（upsert 接线）：new 后注册表文件含该条目 +
/// updatedAt 盖章（后续 list 的「最后活跃」读数）。
#[tokio::test]
async fn session_new_upserts_registry_entry() {
    let registry_dir = tempfile::tempdir().unwrap();
    let reg = registry_dir.path().join("acp_sessions.json");
    let dir = tempfile::tempdir().unwrap();
    let (mut c, _, _) = start_server_with_registry(vec![], reg.clone()).await;
    c.send(&init_request(0)).await;
    let _ = c.recv().await;
    c.send(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/new",
                   "params": {"cwd": dir.path().to_string_lossy()}}))
        .await;
    let sid = c.recv().await["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();

    let entries = registry_read(&reg);
    assert_eq!(entries.len(), 1, "session/new 必须登记注册表");
    assert_eq!(entries[0].session_id, sid);
    assert_eq!(entries[0].cwd, dir.path().to_path_buf());
    assert!(!entries[0].updated_at.is_empty(), "new 必须盖 updatedAt");
}

/// LoopDriver 轮边界落盘（B67 持久基座的 +2 行不变量）：真 LoopDriver
/// 需要真实装配，此处直接钉持久函数形态——user 行进轮前落盘、assistant
/// 行收尾落盘、取消轮落「（本轮已取消）」标记行。装配面由
/// session_load_replays_history_then_empty_result 端到端覆盖。
#[test]
fn chat_key_and_replay_row_shapes() {
    // 会话键前缀（chat_log 持久命名空间）。
    assert_eq!(session_chat_key("abc"), "acp:abc");
    // role → 重放载荷映射；其余角色（steer/system 等）过滤为 None。
    assert_eq!(
        history_row_update("user", "hello"),
        Some(json!({
            "sessionUpdate": "user_message_chunk",
            "content": {"type": "text", "text": "hello"},
        }))
    );
    assert_eq!(
        history_row_update("assistant", "reply"),
        Some(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "reply"},
        }))
    );
    assert_eq!(history_row_update("system", "x"), None);
    assert_eq!(history_row_update("steer", "x"), None);
    // 注册表缺文件/坏内容 = 空表（诚实缺省不炸）。
    let tmp = tempfile::tempdir().unwrap();
    assert!(registry_read(&tmp.path().join("missing.json")).is_empty());
    let bad = tmp.path().join("bad.json");
    std::fs::write(&bad, "not json at all {{{").unwrap();
    assert!(registry_read(&bad).is_empty());
    // 收尾 assistant 行文案单一真相源：Done > Error > 状态标记。取消与
    // 终局同瞬的竞态落实际终局文本（复查修复：此前三条件闸使取消+终局
    // 同瞬整轮不落行，user 行悬空破坏 +2 行不变量）。
    assert_eq!(
        LoopDriver::assistant_row_text(true, Some(&"final".to_string()), None),
        "final",
        "取消+Done 同瞬：落实际终局文本"
    );
    assert_eq!(
        LoopDriver::assistant_row_text(true, None, Some(&"boom".to_string())),
        "boom",
        "取消+Error 同瞬：落实际错误文本"
    );
    assert_eq!(
        LoopDriver::assistant_row_text(true, None, None),
        "（本轮已取消）"
    );
    assert_eq!(
        LoopDriver::assistant_row_text(false, None, None),
        "agent produced no output"
    );
}

/// 注册表写 = 原子覆盖写（复查修复回归锁：此前裸 `std::fs::write` 非
/// 原子，进程被杀撞上写窗即落半截 JSON → 被「坏内容 = 空表」读回 →
/// 下次回写把全空落盘 = 全部条目丢失）。父目录不存在自动创建；目录内
/// 恒只有目标文件（无临时文件残留）；覆盖写读回即最新全量内容。
#[test]
fn registry_write_is_atomic_replace_without_temp_litter() {
    let tmp = tempfile::tempdir().unwrap();
    let reg = tmp.path().join("nested").join("acp_sessions.json");
    seed_registry(&reg, &[("a", tmp.path())]);
    seed_registry(&reg, &[("b", tmp.path()), ("c", tmp.path())]);
    let entries = registry_read(&reg);
    let ids: Vec<&str> = entries.iter().map(|e| e.session_id.as_str()).collect();
    assert_eq!(ids, ["b", "c"], "覆盖写读回应为最新全量内容");
    // 有序消费 read_dir（NTFS 字典序 vs ext4 哈希序是平台实现细节）。
    let mut entries: Vec<String> = std::fs::read_dir(reg.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, ["acp_sessions.json"], "原子写不得残留临时文件");
}

// ---------------------------------------------------------------------------
// A1 修复：上下文持久化往返（persist_loop_context / restore_loop_context）
// ---------------------------------------------------------------------------

/// A1 修复回归锁背景：run_with_trace 绕过 finalize_turn_shared（store 写回
/// 只在那里面），修复前 ACP 链路 store 恒空、水合只装 history 不恢复
/// summary——压缩投影在 LRU 重装/进程重启后丢失，模型上下文回退全量
/// 原始轮（压缩白做）。
fn ctx_turn(role: &str, content: &str) -> nemesis_agent::types::ConversationTurn {
    nemesis_agent::types::ConversationTurn {
        role: role.to_string(),
        content: content.to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: chrono::Local::now().to_rfc3339(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }
}

#[test]
fn context_persist_restore_roundtrip_recovers_history_and_summary() {
    let store = nemesis_agent::session::SessionStore::new_in_memory();
    let key = "acp:ctx-roundtrip";
    let a =
        nemesis_agent::instance::AgentInstance::new(nemesis_agent::types::AgentConfig::default());
    a.set_history(vec![
        ctx_turn("user", "u1"),
        ctx_turn("assistant", "a1"),
        ctx_turn("user", "u2"),
    ]);
    a.set_summary_cache(Some(nemesis_agent::instance::SummaryCache {
        covers_up_to: 2,
        text: "SUMMARY-1".to_string(),
    }));

    persist_loop_context(&store, &a, key);

    let b =
        nemesis_agent::instance::AgentInstance::new(nemesis_agent::types::AgentConfig::default());
    restore_loop_context(&store, &b, key);
    let history = b.get_history();
    assert_eq!(history.len(), 3, "history 应全量恢复");
    assert_eq!(history[0].content, "u1");
    assert_eq!(history[2].role, "user");
    let cache = b.get_summary_cache();
    assert!(
        cache.is_some(),
        "summary cache 必须随水合恢复（修复前恒 None = 压缩投影丢失）"
    );
    let cache = cache.unwrap();
    assert_eq!(cache.covers_up_to, 2, "covers_up_to 应原样恢复");
    assert_eq!(cache.text, "SUMMARY-1");
}

#[test]
fn context_restore_without_summary_leaves_cache_none() {
    let store = nemesis_agent::session::SessionStore::new_in_memory();
    let key = "acp:ctx-nosum";
    let a =
        nemesis_agent::instance::AgentInstance::new(nemesis_agent::types::AgentConfig::default());
    a.set_history(vec![ctx_turn("user", "u1"), ctx_turn("assistant", "a1")]);
    persist_loop_context(&store, &a, key);

    let b =
        nemesis_agent::instance::AgentInstance::new(nemesis_agent::types::AgentConfig::default());
    restore_loop_context(&store, &b, key);
    assert_eq!(b.get_history().len(), 2, "history 照常恢复");
    assert!(
        b.get_summary_cache().is_none(),
        "无摘要时 cache 必须保持 None（不得伪造空摘要投影）"
    );
}

#[test]
fn context_restore_maps_missing_covers_like_gateway() {
    // legacy/self-heal 产物：store 有 history + summary 但 covers 字段缺失
    // → gateway 同款映射（前置 system 轮数.max(1)）。无 system 轮时 = 1。
    let store = nemesis_agent::session::SessionStore::new_in_memory();
    let key = "acp:ctx-legacy";
    store.get_or_create(key);
    store.set_history(
        key,
        vec![
            nemesis_agent::session::StoredMessage::from(&ctx_turn("user", "u1")),
            nemesis_agent::session::StoredMessage::from(&ctx_turn("assistant", "a1")),
            nemesis_agent::session::StoredMessage::from(&ctx_turn("user", "u2")),
        ],
    );
    store.set_summary(key, "LEGACY-SUMMARY");
    // 刻意不写 summary_covers_up_to（模拟 legacy 文件）。

    let b =
        nemesis_agent::instance::AgentInstance::new(nemesis_agent::types::AgentConfig::default());
    restore_loop_context(&store, &b, key);
    let cache = b
        .get_summary_cache()
        .expect("legacy summary 也必须恢复（浮动注入形态）");
    assert_eq!(cache.text, "LEGACY-SUMMARY");
    assert_eq!(
        cache.covers_up_to, 1,
        "无 system 轮的 legacy covers 映射 = system 前缀数.max(1) = 1"
    );
}

#[test]
fn context_persist_empty_instance_is_clean_noop() {
    let store = nemesis_agent::session::SessionStore::new_in_memory();
    let key = "acp:ctx-empty";
    let a =
        nemesis_agent::instance::AgentInstance::new(nemesis_agent::types::AgentConfig::default());
    persist_loop_context(&store, &a, key);
    let b =
        nemesis_agent::instance::AgentInstance::new(nemesis_agent::types::AgentConfig::default());
    restore_loop_context(&store, &b, key);
    assert!(
        b.get_history().is_empty(),
        "空 instance 往返不得凭空造出历史"
    );
    assert!(b.get_summary_cache().is_none());
}

#[test]
fn context_restore_empty_store_leaves_instance_untouched() {
    let store = nemesis_agent::session::SessionStore::new_in_memory();
    let key = "acp:ctx-fresh";
    let b =
        nemesis_agent::instance::AgentInstance::new(nemesis_agent::types::AgentConfig::default());
    b.set_history(vec![ctx_turn("user", "seed")]);
    restore_loop_context(&store, &b, key);
    assert_eq!(
        b.get_history().len(),
        1,
        "store 空时不得清掉调用方已有历史（fresh session 常态）"
    );
    assert!(b.get_summary_cache().is_none());
}
