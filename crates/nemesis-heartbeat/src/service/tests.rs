use super::*;

#[tokio::test]
async fn test_heartbeat_disabled() {
    let svc = HeartbeatService::new(HeartbeatConfig {
        enabled: false,
        ..Default::default()
    });
    assert!(svc.start().await.is_ok());
    assert!(!svc.is_running());
}

#[test]
fn test_should_skip_no_file() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    assert!(!svc.should_skip());
}

#[test]
fn test_should_skip_with_nonexistent_file() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    svc.set_skip_file("/nonexistent/path/BOOTSTRAP.md".to_string());
    assert!(!svc.should_skip());
}

#[test]
fn test_status() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let status = svc.status();
    assert_eq!(status["beat_count"], serde_json::json!(0));
}

// 回归锁：Default 的 interval 必须与 new(0,..) 契约口径
// （缺省 30 分钟）等值。旧 Default 是 30 秒——同文件三处「缺省间隔」
// 语义（new 契约 / serde 缺省 / default_interval_minutes 字段）之外的
// 第四处分裂，任何..Default::default() 采纳者拿到 60× 频率的 LLM 锤。
#[test]
fn test_default_interval_matches_new_zero_contract() {
    let default_cfg = HeartbeatConfig::default();
    let contract_cfg = HeartbeatConfig::new(0, true, "ws".to_string());
    assert_eq!(default_cfg.interval, contract_cfg.interval);
    assert_eq!(default_cfg.interval, Duration::from_secs(30 * 60));
}

#[tokio::test]
async fn test_start_stop() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();

    // Create a valid HEARTBEAT.md so the heartbeat tick actually executes.
    std::fs::write(tmp.path().join("HEARTBEAT.md"), "# Tasks\n\n- Test task").unwrap();

    let called = Arc::new(AtomicU64::new(0));
    let called_clone = called.clone();

    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_millis(100),
        enabled: true,
        workspace: Some(workspace),
        min_interval_minutes: 5,
        default_interval_minutes: 30,
    });
    svc.set_handler(Box::new(move |_prompt, _channel, _chat_id| {
        called_clone.fetch_add(1, Ordering::SeqCst);
        None
    }));

    svc.start().await.unwrap();
    assert!(svc.is_running());

    // First heartbeat fires after 1 second (matching Go's time.AfterFunc(1s)).
    tokio::time::sleep(Duration::from_millis(1500)).await;

    svc.stop();
    assert!(!svc.is_running());
    // Handler should have been called at least once (first heartbeat).
    assert!(called.load(Ordering::SeqCst) >= 1);
}

#[test]
fn test_handler() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let called = Arc::new(AtomicU64::new(0));
    let called_clone = called.clone();
    svc.set_handler(Box::new(move |_prompt, _channel, _chat_id| {
        called_clone.fetch_add(1, Ordering::SeqCst);
        None
    }));
    // Handler is set, will be called on tick
    assert_eq!(called.load(Ordering::SeqCst), 0);
}

// 回归锁：handler 执行墙钟超过 interval（错过多拍）后
// 必须恰好补一拍（Delay 语义：从当前时刻重排），不得按默认 Burst 逐拍
// 补发——本循环的 tick 消费者是完整 agent loop（LLM+工具轮次），逐拍
// 补发 = 连环心跳执行（LLM 成本放大 + HEARTBEAT.md 任务重复副作用）。
// paused time 确定性验证：跳过 2.5 个周期后 Delay 恰好 1 次补拍，Burst
// 会补 2 次。
#[tokio::test(start_paused = true)]
async fn test_bug301_missed_tick_not_burst_after_long_gap() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("HEARTBEAT.md"), "# Tasks\n\n- Test task").unwrap();

    let called = Arc::new(AtomicU64::new(0));
    let called_clone = called.clone();
    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_secs(100),
        enabled: true,
        workspace: Some(workspace),
        min_interval_minutes: 5,
        default_interval_minutes: 30,
    });
    svc.set_handler(Box::new(move |_prompt, _channel, _chat_id| {
        called_clone.fetch_add(1, Ordering::SeqCst);
        None
    }));
    svc.start().await.unwrap();

    // 先让出：spawn 任务的首次 poll 必须先完成（注册 1s 首拍 timer）——
    // 相对计时器若在时钟推进后才注册会整体错位（sleep 从推进后的时刻起算）。
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;

    // 首拍：1s sleep 到期 → handler 第 1 次（Go AfterFunc(1s) 节奏）。
    tokio::time::advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert_eq!(called.load(Ordering::SeqCst), 1);

    // 一次跳过 2.5 个周期（模拟 handler 长执行错过 ticker 多拍）。
    // ticker 自 t=101s 起每 100s 一拍；t=251s 时 101s/201s 两拍已错过。
    tokio::time::advance(Duration::from_secs(250)).await;
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert_eq!(
        called.load(Ordering::SeqCst),
        2,
        "missed-tick 补拍必须恰好 1 次（Delay）；默认 Burst 会补 2 次——\
         tick 消费者是完整 agent loop，逐拍补发 = 连环心跳"
    );

    // 重排后的下一拍按完整 interval 到来（Delay：t=251+100=351s）。
    tokio::time::advance(Duration::from_secs(100)).await;
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert_eq!(called.load(Ordering::SeqCst), 3);

    svc.stop();
}

// --- Tests for new methods ---

#[test]
fn test_is_heartbeat_file_empty_all_comments() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let data = b"# Title\n## Subtitle\n\n# Another comment\n";
    assert!(svc.is_heartbeat_file_empty(data));
}

#[test]
fn test_is_heartbeat_file_empty_with_content() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let data = b"# Title\nSome actual content here\n";
    assert!(!svc.is_heartbeat_file_empty(data));
}

#[test]
fn test_is_heartbeat_file_empty_blank_only() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let data = b"\n\n  \n\t\n";
    assert!(svc.is_heartbeat_file_empty(data));
}

#[test]
fn test_is_heartbeat_file_empty_truly_empty() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let data = b"";
    assert!(svc.is_heartbeat_file_empty(data));
}

#[test]
fn test_is_heartbeat_file_empty_bom_comments_only() {
    // UTF-8 BOM（EF BB BF，旧版 Notepad/部分编辑器保存常态）
    // 不在 char:is_whitespace 内，trim 不剥——BOM 开头的注释-only 文件第一行
    // 是 "\u{feff}#..." 不以 '#' 开头，误判为有实质内容 → 生产 tick
    // （execute_heartbeat_tick → build_prompt_from_workspace）每拍空跑完整
    // agent loop（LLM 成本 + 注释清空这一文档化停心跳方式失效）。
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let mut data = b"\xEF\xBB\xBF".to_vec(); // UTF-8 BOM
    data.extend_from_slice(b"# Title\n\n## All tasks paused\n");
    assert!(svc.is_heartbeat_file_empty(&data));
}

#[test]
fn test_is_heartbeat_file_empty_static_bom_comments_only() {
    // 生产路径静态版（spawn tick 消费）同缺陷同修，直调钉死。
    let mut data = b"\xEF\xBB\xBF".to_vec();
    data.extend_from_slice(b"# comment only\n");
    assert!(super::is_heartbeat_file_empty_static(&data));
    // BOM + 实质内容仍判非空（修复不得放宽判定）。
    let mut data2 = b"\xEF\xBB\xBF".to_vec();
    data2.extend_from_slice(b"# Title\nreal task\n");
    assert!(!super::is_heartbeat_file_empty_static(&data2));
}

#[test]
fn test_parse_last_channel_valid() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let (platform, user_id) = svc.parse_last_channel("telegram:123456");
    assert_eq!(platform, "telegram");
    assert_eq!(user_id, "123456");
}

#[test]
fn test_parse_last_channel_empty() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let (p, u) = svc.parse_last_channel("");
    assert!(p.is_empty());
    assert!(u.is_empty());
}

#[test]
fn test_parse_last_channel_no_colon() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let (p, u) = svc.parse_last_channel("invalidformat");
    assert!(p.is_empty());
    assert!(u.is_empty());
}

#[test]
fn test_parse_last_channel_internal() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let (p, u) = svc.parse_last_channel("system:123");
    assert!(p.is_empty());
    assert!(u.is_empty());
}

#[test]
fn test_parse_last_channel_rpc() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let (p, u) = svc.parse_last_channel("rpc:abc");
    assert!(p.is_empty());
    assert!(u.is_empty());
}

#[test]
fn test_create_default_heartbeat_template() {
    let dir = tempfile::tempdir().unwrap();
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    svc.create_default_heartbeat_template();

    let path = dir.path().join("HEARTBEAT.md");
    assert!(path.exists());

    let content = std::fs::read_to_string(&path).unwrap();
    // 兜底模板单一真相源 = nemesisbot/workspace/HEARTBEAT.md：纯中文注释
    // 形态（缺失=关语义——用户没写任务就是没任务，模板不喂示例任务）。
    // 断言三件：中文标题在场 + 纯注释（is_heartbeat_file_empty 判真，
    // 心跳 API 调用被闸）+ 与工作空间模板字节一致。
    assert!(content.contains("# HEARTBEAT.md"));
    assert!(content.contains("保持此文件为空"));
    assert!(
        svc.is_heartbeat_file_empty(content.as_bytes()),
        "兜底模板必须纯注释：缺失=关，不得驱动心跳执行虚构任务"
    );
    assert_eq!(
        content,
        include_str!("../../../../nemesisbot/workspace/HEARTBEAT.md"),
        "兜底模板与工作空间模板单一真相源字节一致"
    );
}

/// BUG-20261115-006 回归锁：文件已在场时 create_default_heartbeat_template
/// 绝不覆写用户内容。产码触发面是 build_prompt 的 `Err(_)` 臂——瞬时读错误
/// （Windows AV/索引器共享冲突）会误入该臂，无守卫时用户任务被默认模板
/// 整体覆盖。守卫与 static 变体同款。
#[test]
fn test_create_default_template_never_overwrites_existing_content() {
    let dir = tempfile::tempdir().unwrap();
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let path = dir.path().join("HEARTBEAT.md");
    let user_content = "# My Tasks\n\n- 每天早上查看邮件\n- Review PR #42\n";
    std::fs::write(&path, user_content).unwrap();

    svc.create_default_heartbeat_template();

    let content = std::fs::read_to_string(&path).unwrap();
    assert_eq!(
        content, user_content,
        "既有 HEARTBEAT.md 用户内容必须原样保留，不得被默认模板覆盖"
    );
}

/// BUG-20270102-004 回归锁：HEARTBEAT.md 超帽（>1 MiB）时生产 tick 读路径
/// （build_prompt_from_workspace）封顶——prompt 有界、带诚实截断标记、
/// 头部任务行保留、仍判非空照常驱动心跳（截尾语义 = 保头 + 文末标记，
/// 与整读族 read_text_capped 契约一致）。修复前裸 fs::read 全文进内存
/// 且全文进 prompt（内存 + 上下文双耗尽面，BUG-20261229-007 家族判据：
/// 工作区文件 + LLM 可写 + 每拍注入）。
#[test]
fn oversized_heartbeat_md_prompt_is_capped_with_marker() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_string_lossy().to_string();
    // 头部真任务 + 超帽正文。
    let mut body = String::from("# Tasks\n\n- Review inbox\n\n");
    body.push_str(&"x".repeat(1024 * 1024 + 4096));
    std::fs::write(dir.path().join("HEARTBEAT.md"), &body).unwrap();

    let prompt = build_prompt_from_workspace(&Some(ws));
    assert!(prompt.contains("# Heartbeat Check"), "prompt 头必须在场");
    assert!(
        prompt.contains("- Review inbox"),
        "头部任务行必须保留（截尾保头）"
    );
    assert!(
        prompt.contains("[content truncated: exceeded"),
        "诚实截断标记必须在位"
    );
    assert!(
        prompt.len() < body.len(),
        "prompt 必须有界（{} < {}）",
        prompt.len(),
        body.len()
    );
}

/// BUG-20270102-004 帽内透传：正常大小 HEARTBEAT.md 内容逐字节进 prompt，
/// 不误伤（截断逻辑不触碰帽内文件）。
#[test]
fn normal_size_heartbeat_md_prompt_is_uncapped_passthrough() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_string_lossy().to_string();
    std::fs::write(
        dir.path().join("HEARTBEAT.md"),
        "# Tasks\n\n- 每天早上查看邮件\n",
    )
    .unwrap();

    let prompt = build_prompt_from_workspace(&Some(ws));
    assert!(prompt.contains("- 每天早上查看邮件"));
    assert!(!prompt.contains("truncated"), "帽内文件不得出现截断标记");
}

#[test]
fn test_build_prompt_no_workspace() {
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: None,
        ..Default::default()
    });
    let prompt = svc.build_prompt();
    assert!(prompt.is_empty());
}

#[test]
fn test_build_prompt_missing_file_creates_template() {
    let dir = tempfile::tempdir().unwrap();
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let prompt = svc.build_prompt();
    assert!(prompt.is_empty()); // Returns empty because file didn't exist

    // But default template should have been created
    let path = dir.path().join("HEARTBEAT.md");
    assert!(path.exists());
}

#[test]
fn test_build_prompt_with_content() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "- Check email\n- Review calendar\n").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let prompt = svc.build_prompt();
    assert!(prompt.contains("Heartbeat Check"));
    assert!(prompt.contains("Check email"));
    assert!(prompt.contains("Current time:"));
}

#[test]
fn test_build_prompt_comments_only() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "# Just a comment\n## Another comment\n").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let prompt = svc.build_prompt();
    assert!(prompt.is_empty()); // Only comments = empty prompt
}

#[test]
fn test_config_minimum_interval() {
    let config = HeartbeatConfig::new(2, true, "/tmp/test".to_string());
    assert_eq!(config.interval.as_secs(), 5 * 60); // Clamped to 5 minutes
}

#[test]
fn test_config_zero_uses_default() {
    let config = HeartbeatConfig::new(0, true, "/tmp/test".to_string());
    assert_eq!(config.interval.as_secs(), 30 * 60);
}

#[test]
fn test_config_normal_value() {
    let config = HeartbeatConfig::new(15, true, "/tmp/test".to_string());
    assert_eq!(config.interval.as_secs(), 15 * 60);
}

struct MockBus {
    sent: Arc<Mutex<Vec<(String, String, String)>>>,
}
impl MockBus {
    fn new() -> (Self, Arc<Mutex<Vec<(String, String, String)>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let sent_clone = sent.clone();
        (Self { sent }, sent_clone)
    }
}
impl MessageBus for MockBus {
    fn publish_outbound(&self, channel: String, chat_id: String, content: String) {
        self.sent.lock().push((channel, chat_id, content));
    }
}

struct MockState {
    last_channel: String,
}
impl StateManager for MockState {
    fn get_last_channel(&self) -> String {
        self.last_channel.clone()
    }
}

#[test]
fn test_send_response_with_bus_and_channel() {
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some("/tmp".to_string()),
        ..Default::default()
    });

    let (mock_bus, sent) = MockBus::new();
    svc.set_bus(Arc::new(mock_bus));
    svc.set_state_manager(Arc::new(MockState {
        last_channel: "telegram:123456".to_string(),
    }));

    svc.send_response("Hello from heartbeat!");

    let sent_lock = sent.lock();
    assert_eq!(sent_lock.len(), 1);
    assert_eq!(sent_lock[0].0, "telegram");
    assert_eq!(sent_lock[0].1, "123456");
    assert_eq!(sent_lock[0].2, "Hello from heartbeat!");
}

#[test]
fn test_send_response_no_bus() {
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some("/tmp".to_string()),
        ..Default::default()
    });
    // Should not panic
    svc.send_response("test");
}

#[test]
fn test_send_response_internal_channel() {
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some("/tmp".to_string()),
        ..Default::default()
    });

    let (mock_bus, sent) = MockBus::new();
    svc.set_bus(Arc::new(mock_bus));
    svc.set_state_manager(Arc::new(MockState {
        last_channel: "system:123".to_string(),
    }));

    svc.send_response("Hello");

    assert!(sent.lock().is_empty()); // Internal channel should be skipped
}

// ============================================================
// Additional heartbeat tests for missing coverage
// ============================================================

#[test]
fn test_config_default_values() {
    let config = HeartbeatConfig::default();
    assert!(config.enabled);
    // 缺省间隔与 new(0) 契约同口径（30 分钟），旧 30 秒
    // 是分裂第四处。专锁见 test_default_interval_matches_new_zero_contract。
    assert_eq!(config.interval, Duration::from_secs(30 * 60));
    assert!(config.workspace.is_none());
    assert_eq!(config.min_interval_minutes, 5);
    assert_eq!(config.default_interval_minutes, 30);
}

#[test]
fn test_config_new_disabled() {
    let config = HeartbeatConfig::new(10, false, "/tmp/ws".to_string());
    assert!(!config.enabled);
    assert_eq!(config.workspace, Some("/tmp/ws".to_string()));
}

// 回归锁（旧形态必红：gateway services.rs 本地手搓映射为
// 0→300s、<5 分钟直通无钳制）：间隔解析收编 `HeartbeatConfig::new` 单一
// 真相源后，契约口径在此钉死——0=缺省 30 分钟、<5 分钟钳到 5 分钟下限
// （每次 tick 是一整轮 agent LLM 调用，下限防配置写小把 LLM 打穿）。
#[test]
fn test_config_new_clamps_interval() {
    // 0 → 缺省 30 分钟（非 300s）。
    assert_eq!(
        HeartbeatConfig::new(0, true, "/tmp".to_string()).interval,
        Duration::from_secs(30 * 60)
    );
    // 1–4 分钟 → 钳到 5 分钟下限（非直通）。
    assert_eq!(
        HeartbeatConfig::new(1, true, "/tmp".to_string()).interval,
        Duration::from_secs(5 * 60)
    );
    assert_eq!(
        HeartbeatConfig::new(3, true, "/tmp".to_string()).interval,
        Duration::from_secs(5 * 60)
    );
    // ≥5 分钟原样。
    assert_eq!(
        HeartbeatConfig::new(7, true, "/tmp".to_string()).interval,
        Duration::from_secs(7 * 60)
    );
}

// 回归锁（BUG-20261114-057）：config heartbeat.interval 是 i64 直通 as u64
// （仅 .max(0) 下限钳制，无上界）——修复前巨值分钟 ×60 在 debug panic
// （gateway 启动 Step 12 假死）/ release 回绕垃圾心跳节奏。修复 = 上限钳
// 30 天（MAX_INTERVAL_MINUTES，与 5 分钟下限构成对称钳契约）。
#[test]
fn test_config_new_clamps_interval_upper_bound() {
    const MAX: Duration = Duration::from_secs(30 * 24 * 60 * 60); // 43200 分钟 → 秒
    // 全量程巨值：钳到 30 天，不炸不回绕。
    assert_eq!(
        HeartbeatConfig::new(u64::MAX, true, "/tmp".to_string()).interval,
        MAX
    );
    // 越上限的普通巨值（此前会溢出的形态）同钳。
    assert_eq!(
        HeartbeatConfig::new(u64::MAX / 60 + 1, true, "/tmp".to_string()).interval,
        MAX
    );
    // 恰在上限：原样换算。
    assert_eq!(
        HeartbeatConfig::new(30 * 24 * 60, true, "/tmp".to_string()).interval,
        MAX
    );
    // 上限之下不受影响。
    assert_eq!(
        HeartbeatConfig::new(30 * 24 * 60 - 1, true, "/tmp".to_string()).interval,
        Duration::from_secs((30 * 24 * 60 - 1) * 60)
    );
}

// 回归锁（BUG-20261114-057 二阶面）：tick 循环
// `interval_at(tokio::time::Instant::now() + interval, interval)` 的算术
// 位点——裸 saturating 到 u64::MAX 秒在此 panic（std time.rs「overflow
// when adding duration to instant」，tokio-rt-worker 线程死 = 心跳永久
// 停摆）。钳 30 天后 Instant 算术恒安全（实测 gateway 巨值间隔启动红证
// 转绿）。
#[tokio::test]
async fn test_config_interval_is_instant_add_safe() {
    let cfg = HeartbeatConfig::new(u64::MAX, true, "/tmp".to_string());
    // 修复前此行 panic——与 service.rs run 循环同一算术形态。
    let deadline = tokio::time::Instant::now() + cfg.interval;
    assert!(deadline > tokio::time::Instant::now());
}

// 回归锁：on_beat 回调在有效 tick（通过 skip 检查、内部
// beat 计数自增处）触发；旧形态该回调面不存在，/ready beat_count 恒 0。
#[tokio::test]
async fn test_on_beat_callback_fires_on_tick() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("HEARTBEAT.md"), "# Tasks\n\n- Test task").unwrap();

    let on_beat_hits = Arc::new(AtomicU64::new(0));
    let hits_clone = on_beat_hits.clone();

    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_millis(100),
        enabled: true,
        workspace: Some(workspace),
        min_interval_minutes: 5,
        default_interval_minutes: 30,
    });
    svc.set_handler(Box::new(|_p, _c, _ch| None));
    svc.set_on_beat(Arc::new(move || {
        hits_clone.fetch_add(1, Ordering::SeqCst);
    }));

    svc.start().await.unwrap();
    // 首拍 1s 后触发（同 test_start_stop 的时序窗）。
    tokio::time::sleep(Duration::from_millis(1500)).await;
    svc.stop();
    // 排空：abort 只在 await 点生效，可能在飞的同步 tick 体（自增计数→
    // 回调，两步同步相连）先跑完再断言，避免读侧撕裂。
    tokio::time::sleep(Duration::from_millis(200)).await;

    let hits = on_beat_hits.load(Ordering::SeqCst);
    assert!(hits >= 1, "on_beat must fire on the first tick");
    // 回调与内部计数同点：两者严格相等。
    assert_eq!(
        hits,
        svc.beat_count(),
        "on_beat fires must match internal beat count"
    );
}

#[test]
fn test_heartbeat_result_fields() {
    let result = HeartbeatResult {
        is_error: false,
        is_async: false,
        silent: true,
        for_user: String::new(),
        for_llm: "OK".to_string(),
    };
    assert!(!result.is_error);
    assert!(!result.is_async);
    assert!(result.silent);
    assert!(result.for_user.is_empty());
    assert_eq!(result.for_llm, "OK");
}

#[test]
fn test_heartbeat_result_debug() {
    let result = HeartbeatResult {
        is_error: true,
        is_async: false,
        silent: false,
        for_user: "err".to_string(),
        for_llm: "error msg".to_string(),
    };
    let debug = format!("{:?}", result);
    assert!(debug.contains("is_error"));
    assert!(debug.contains("error msg"));
}

#[test]
fn test_should_skip_with_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let skip_path = dir.path().join("BOOTSTRAP.md");
    std::fs::write(&skip_path, "bootstrap active").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig::default());
    svc.set_skip_file(skip_path.to_string_lossy().to_string());
    assert!(svc.should_skip());
}

#[test]
fn test_execute_heartbeat_disabled() {
    let svc = HeartbeatService::new(HeartbeatConfig {
        enabled: false,
        ..Default::default()
    });
    // Should not panic and should return immediately
    svc.execute_heartbeat();
}

#[test]
fn test_execute_heartbeat_no_workspace() {
    let svc = HeartbeatService::new(HeartbeatConfig {
        enabled: true,
        workspace: None,
        ..Default::default()
    });
    svc.execute_heartbeat();
    // Should return early (no prompt built)
}

#[test]
fn test_execute_heartbeat_no_handler() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "- Check email\n").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        enabled: true,
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });
    // No handler set - should log error and return
    svc.execute_heartbeat();
}

#[test]
fn test_execute_heartbeat_handler_returns_none() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "- Task\n").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        enabled: true,
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });
    svc.set_handler(Box::new(|_prompt, _channel, _chat_id| None));
    svc.execute_heartbeat();
}

#[test]
fn test_execute_heartbeat_handler_returns_error() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "- Task\n").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        enabled: true,
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });
    svc.set_handler(Box::new(|_p, _c, _ch| {
        Some(HeartbeatResult {
            is_error: true,
            is_async: false,
            silent: false,
            for_user: String::new(),
            for_llm: "something failed".to_string(),
        })
    }));
    svc.execute_heartbeat();
}

#[test]
fn test_execute_heartbeat_handler_returns_silent() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "- Task\n").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        enabled: true,
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });
    svc.set_handler(Box::new(|_p, _c, _ch| {
        Some(HeartbeatResult {
            is_error: false,
            is_async: false,
            silent: true,
            for_user: String::new(),
            for_llm: "HEARTBEAT_OK".to_string(),
        })
    }));
    svc.execute_heartbeat();
}

#[test]
fn test_execute_heartbeat_handler_returns_async() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "- Task\n").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        enabled: true,
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });
    svc.set_handler(Box::new(|_p, _c, _ch| {
        Some(HeartbeatResult {
            is_error: false,
            is_async: true,
            silent: false,
            for_user: String::new(),
            for_llm: "spawned task-1".to_string(),
        })
    }));
    svc.execute_heartbeat();
}

#[test]
fn test_execute_heartbeat_sends_for_user() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "- Task\n").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        enabled: true,
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let (mock_bus, sent) = MockBus::new();
    svc.set_bus(Arc::new(mock_bus));
    svc.set_state_manager(Arc::new(MockState {
        last_channel: "web:user123".to_string(),
    }));
    svc.set_handler(Box::new(|_p, _c, _ch| {
        Some(HeartbeatResult {
            is_error: false,
            is_async: false,
            silent: false,
            for_user: "Hello user!".to_string(),
            for_llm: "processed".to_string(),
        })
    }));

    svc.execute_heartbeat();
    assert_eq!(sent.lock().len(), 1);
    assert_eq!(sent.lock()[0].2, "Hello user!");
}

#[test]
fn test_execute_heartbeat_sends_for_llm_when_no_for_user() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "- Task\n").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        enabled: true,
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let (mock_bus, sent) = MockBus::new();
    svc.set_bus(Arc::new(mock_bus));
    svc.set_state_manager(Arc::new(MockState {
        last_channel: "discord:789".to_string(),
    }));
    svc.set_handler(Box::new(|_p, _c, _ch| {
        Some(HeartbeatResult {
            is_error: false,
            is_async: false,
            silent: false,
            for_user: String::new(),
            for_llm: "LLM response content".to_string(),
        })
    }));

    svc.execute_heartbeat();
    assert_eq!(sent.lock().len(), 1);
    assert_eq!(sent.lock()[0].2, "LLM response content");
}

#[test]
fn test_parse_last_channel_cluster() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let (p, u) = svc.parse_last_channel("cluster:node-1");
    assert!(p.is_empty());
    assert!(u.is_empty());
}

#[test]
fn test_parse_last_channel_internal_keyword() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let (p, u) = svc.parse_last_channel("internal:test");
    assert!(p.is_empty());
    assert!(u.is_empty());
}

#[test]
fn test_parse_last_channel_empty_parts() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let (p, u) = svc.parse_last_channel(":");
    assert!(p.is_empty());
    assert!(u.is_empty());
}

#[test]
fn test_parse_last_channel_missing_user() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let (p, u) = svc.parse_last_channel("telegram:");
    assert!(p.is_empty());
    assert!(u.is_empty());
}

#[test]
fn test_beat_count_starts_at_zero() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    assert_eq!(svc.beat_count(), 0);
}

#[test]
fn test_last_beat_is_recent() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let now = Local::now();
    let diff = (now - svc.last_beat()).num_seconds().abs();
    assert!(diff < 5, "last_beat should be close to now");
}

#[test]
fn test_is_running_initially_false() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    assert!(!svc.is_running());
}

#[test]
fn test_status_contains_expected_keys() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let status = svc.status();
    assert!(status.contains_key("running"));
    assert!(status.contains_key("enabled"));
    assert!(status.contains_key("beat_count"));
    assert!(status.contains_key("last_beat"));
    assert!(status.contains_key("interval_secs"));
}

#[tokio::test]
async fn test_start_twice_no_error() {
    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_secs(60),
        enabled: true,
        workspace: None,
        min_interval_minutes: 5,
        default_interval_minutes: 30,
    });
    svc.start().await.unwrap();
    let result = svc.start().await;
    assert!(result.is_ok()); // Second start should be no-op
    svc.stop();
}

#[test]
fn test_create_default_template_no_workspace() {
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: None,
        ..Default::default()
    });
    // Should not panic
    svc.create_default_heartbeat_template();
}

#[test]
fn test_is_heartbeat_file_empty_mixed_content() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let data = b"# Header\n\nSome real content\n# Footer\n";
    assert!(!svc.is_heartbeat_file_empty(data));
}

#[test]
fn test_is_heartbeat_file_empty_whitespace_lines() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let data = b"  \n  \n# Only comments and whitespace\n  ";
    assert!(svc.is_heartbeat_file_empty(data));
}

#[test]
fn test_send_response_no_state_manager() {
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some("/tmp".to_string()),
        ..Default::default()
    });
    let (mock_bus, _sent) = MockBus::new();
    svc.set_bus(Arc::new(mock_bus));
    // No state manager - should not panic
    svc.send_response("test");
}

#[test]
fn test_send_response_empty_channel() {
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some("/tmp".to_string()),
        ..Default::default()
    });
    let (mock_bus, sent) = MockBus::new();
    svc.set_bus(Arc::new(mock_bus));
    svc.set_state_manager(Arc::new(MockState {
        last_channel: String::new(),
    }));
    svc.send_response("test");
    assert!(sent.lock().is_empty());
}

#[test]
fn test_heartbeat_logging_creates_file() {
    let dir = tempfile::tempdir().unwrap();
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    // Call log_info which should create the log file
    svc.set_handler(Box::new(|_p, _c, _ch| None));
    svc.execute_heartbeat();

    // Check that logs directory exists
    let logs_dir = dir.path().join("logs");
    assert!(logs_dir.exists());
}

// ============================================================
// Additional tests for error handling and edge cases
// ============================================================

#[test]
fn test_build_prompt_empty_content() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let prompt = svc.build_prompt();
    assert!(prompt.is_empty()); // Empty content = empty prompt
}

#[test]
fn test_send_response_invalid_channel_format() {
    let dir = tempfile::tempdir().unwrap();
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let (mock_bus, sent) = MockBus::new();
    svc.set_bus(Arc::new(mock_bus));
    svc.set_state_manager(Arc::new(MockState {
        last_channel: "invalid-format-without-colon".to_string(),
    }));

    svc.send_response("test");
    assert!(sent.lock().is_empty()); // Invalid format should not send
}

#[test]
fn test_send_response_channel_empty_platform() {
    let dir = tempfile::tempdir().unwrap();
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let (mock_bus, sent) = MockBus::new();
    svc.set_bus(Arc::new(mock_bus));
    svc.set_state_manager(Arc::new(MockState {
        last_channel: ":user123".to_string(),
    }));

    svc.send_response("test");
    assert!(sent.lock().is_empty()); // Empty platform should not send
}

#[test]
fn test_send_response_channel_empty_user_id() {
    let dir = tempfile::tempdir().unwrap();
    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let (mock_bus, sent) = MockBus::new();
    svc.set_bus(Arc::new(mock_bus));
    svc.set_state_manager(Arc::new(MockState {
        last_channel: "telegram:".to_string(),
    }));

    svc.send_response("test");
    assert!(sent.lock().is_empty()); // Empty user_id should not send
}

#[tokio::test]
async fn test_start_stop_with_active_heartbeat() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();

    // Create HEARTBEAT.md with actual content
    std::fs::write(
        tmp.path().join("HEARTBEAT.md"),
        "# Tasks\n\n- Check email\n- Review calendar",
    )
    .unwrap();

    let heartbeat_executed = Arc::new(AtomicU64::new(0));
    let heartbeat_clone = heartbeat_executed.clone();

    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_millis(100),
        enabled: true,
        workspace: Some(workspace),
        min_interval_minutes: 5,
        default_interval_minutes: 30,
    });

    svc.set_handler(Box::new(move |_prompt, _channel, _chat_id| {
        heartbeat_clone.fetch_add(1, Ordering::SeqCst);
        Some(HeartbeatResult {
            is_error: false,
            is_async: false,
            silent: true,
            for_user: String::new(),
            for_llm: "HEARTBEAT_OK".to_string(),
        })
    }));

    svc.start().await.unwrap();
    assert!(svc.is_running());

    // Wait for first heartbeat (1 second delay) + a few ticks
    tokio::time::sleep(Duration::from_millis(1500)).await;

    svc.stop();
    assert!(!svc.is_running());

    // Should have executed at least once
    assert!(heartbeat_executed.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn test_start_with_skip_file_active() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();
    let skip_path = tmp.path().join("BOOTSTRAP.md");

    // Create skip file
    std::fs::write(&skip_path, "bootstrap mode active").unwrap();

    // Create HEARTBEAT.md
    std::fs::write(tmp.path().join("HEARTBEAT.md"), "# Tasks\n\n- Check email").unwrap();

    let heartbeat_executed = Arc::new(AtomicU64::new(0));
    let heartbeat_clone = heartbeat_executed.clone();

    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_millis(100),
        enabled: true,
        workspace: Some(workspace),
        min_interval_minutes: 5,
        default_interval_minutes: 30,
    });

    svc.set_skip_file(skip_path.to_string_lossy().to_string());
    svc.set_handler(Box::new(move |_prompt, _channel, _chat_id| {
        heartbeat_clone.fetch_add(1, Ordering::SeqCst);
        None
    }));

    svc.start().await.unwrap();

    // Wait for potential heartbeats
    tokio::time::sleep(Duration::from_millis(500)).await;

    svc.stop();

    // Should NOT have executed because skip file exists
    assert_eq!(heartbeat_executed.load(Ordering::SeqCst), 0);
}

#[test]
fn test_parse_last_channel_multiple_colons() {
    let svc = HeartbeatService::new(HeartbeatConfig::default());
    let (platform, user_id) = svc.parse_last_channel("telegram:user:extra");
    // Should parse first colon only
    assert_eq!(platform, "telegram");
    assert_eq!(user_id, "user:extra");
}

#[test]
fn test_execute_heartbeat_empty_prompt() {
    let dir = tempfile::tempdir().unwrap();
    // Create HEARTBEAT.md with only comments (empty for heartbeat purposes)
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "# Just comments\n## More comments\n").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        enabled: true,
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let handler_called = Arc::new(AtomicBool::new(false));
    let handler_clone = handler_called.clone();

    svc.set_handler(Box::new(move |_prompt, _channel, _chat_id| {
        handler_clone.store(true, Ordering::SeqCst);
        None
    }));

    svc.execute_heartbeat();

    // Handler should NOT be called because prompt is empty
    assert!(!handler_called.load(Ordering::SeqCst));
}

#[test]
fn test_execute_heartbeat_with_message_bus_and_state() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "- Task 1\n- Task 2\n").unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        enabled: true,
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let (mock_bus, sent) = MockBus::new();
    svc.set_bus(Arc::new(mock_bus));
    svc.set_state_manager(Arc::new(MockState {
        last_channel: "feishu:user789".to_string(),
    }));

    svc.set_handler(Box::new(|_p, _c, _ch| {
        Some(HeartbeatResult {
            is_error: false,
            is_async: false,
            silent: false,
            for_user: "Tasks completed successfully".to_string(),
            for_llm: "All tasks done".to_string(),
        })
    }));

    svc.execute_heartbeat();

    assert_eq!(sent.lock().len(), 1);
    assert_eq!(sent.lock()[0].0, "feishu");
    assert_eq!(sent.lock()[0].1, "user789");
    assert_eq!(sent.lock()[0].2, "Tasks completed successfully");
}

#[tokio::test]
async fn test_full_heartbeat_flow_with_static_functions() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();

    // Create a valid HEARTBEAT.md with actual tasks
    let heartbeat_path = tmp.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "- Check system status\n- Review logs\n").unwrap();

    let heartbeat_count = Arc::new(AtomicU64::new(0));
    let heartbeat_clone = heartbeat_count.clone();

    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_millis(100),
        enabled: true,
        workspace: Some(workspace.clone()),
        min_interval_minutes: 5,
        default_interval_minutes: 30,
    });

    let (mock_bus, sent) = MockBus::new();
    svc.set_bus(Arc::new(mock_bus));
    svc.set_state_manager(Arc::new(MockState {
        last_channel: "telegram:testuser".to_string(),
    }));

    svc.set_handler(Box::new(move |_prompt, _channel, _chat_id| {
        heartbeat_clone.fetch_add(1, Ordering::SeqCst);
        Some(HeartbeatResult {
            is_error: false,
            is_async: false,
            silent: false,
            for_user: "Heartbeat check completed".to_string(),
            for_llm: "All systems operational".to_string(),
        })
    }));

    // Start the heartbeat service
    svc.start().await.unwrap();

    // Wait for first heartbeat (1 second initial delay) + a few ticks
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // Stop the service
    svc.stop();

    // Verify heartbeats were executed
    assert!(heartbeat_count.load(Ordering::SeqCst) >= 1);

    // Verify messages were sent
    let sent_lock = sent.lock();
    assert!(!sent_lock.is_empty());
    assert_eq!(sent_lock[0].0, "telegram");
    assert_eq!(sent_lock[0].1, "testuser");
    assert_eq!(sent_lock[0].2, "Heartbeat check completed");
}

#[tokio::test]
async fn test_heartbeat_task_execution_with_skip_file_dynamic() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();
    let skip_path = tmp.path().join("BOOTSTRAP.md");

    // Create a valid HEARTBEAT.md
    let heartbeat_path = tmp.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "- Task 1\n- Task 2\n").unwrap();

    let heartbeat_count = Arc::new(AtomicU64::new(0));
    let heartbeat_clone = heartbeat_count.clone();

    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_millis(100),
        enabled: true,
        workspace: Some(workspace),
        min_interval_minutes: 5,
        default_interval_minutes: 30,
    });

    let (mock_bus, _sent) = MockBus::new();
    svc.set_bus(Arc::new(mock_bus));
    svc.set_state_manager(Arc::new(MockState {
        last_channel: "web:user1".to_string(),
    }));

    svc.set_handler(Box::new(move |_prompt, _channel, _chat_id| {
        heartbeat_clone.fetch_add(1, Ordering::SeqCst);
        Some(HeartbeatResult {
            is_error: false,
            is_async: false,
            silent: true,
            for_user: String::new(),
            for_llm: "HEARTBEAT_OK".to_string(),
        })
    }));

    // Set skip file path
    svc.set_skip_file(skip_path.to_string_lossy().to_string());

    // Start the heartbeat service
    svc.start().await.unwrap();

    // Wait for first heartbeat (1 second initial delay)
    tokio::time::sleep(Duration::from_millis(1200)).await;

    // Initially no skip file, so heartbeats should execute
    assert!(heartbeat_count.load(Ordering::SeqCst) >= 1);

    // Now create the skip file
    std::fs::write(&skip_path, "bootstrap mode").unwrap();

    // Wait for more potential heartbeats (should be skipped)
    tokio::time::sleep(Duration::from_millis(300)).await;

    let _count_with_skip = heartbeat_count.load(Ordering::SeqCst);

    // Stop the service
    svc.stop();

    // The count should not have increased after skip file was created
    // (because skip file causes continue in the loop)
}

#[tokio::test]
async fn test_heartbeat_multiple_intervals_and_stop() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();

    // Create a valid HEARTBEAT.md
    let heartbeat_path = tmp.path().join("HEARTBEAT.md");
    std::fs::write(&heartbeat_path, "- Check memory\n- Check CPU\n").unwrap();

    let heartbeat_count = Arc::new(AtomicU64::new(0));
    let heartbeat_count_for_handler = heartbeat_count.clone();

    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_millis(100),
        enabled: true,
        workspace: Some(workspace),
        min_interval_minutes: 5,
        default_interval_minutes: 30,
    });

    svc.set_handler(Box::new(move |_prompt, _channel, _chat_id| {
        heartbeat_count_for_handler.fetch_add(1, Ordering::SeqCst);
        Some(HeartbeatResult {
            is_error: false,
            is_async: false,
            silent: true,
            for_user: String::new(),
            for_llm: "OK".to_string(),
        })
    }));

    // Start the heartbeat service
    svc.start().await.unwrap();
    assert!(svc.is_running());

    // Wait for first heartbeat + several intervals
    tokio::time::sleep(Duration::from_millis(1500)).await;

    // Verify multiple heartbeats occurred
    let count_before_stop = heartbeat_count.load(Ordering::SeqCst);
    assert!(
        count_before_stop >= 2,
        "Should have executed at least 2 heartbeats"
    );

    // Stop the service
    svc.stop();
    assert!(!svc.is_running());

    // Wait a bit more
    tokio::time::sleep(Duration::from_millis(300)).await;

    // Count should not have increased after stop
    let count_after_stop = heartbeat_count.load(Ordering::SeqCst);
    assert_eq!(
        count_before_stop, count_after_stop,
        "Count should not increase after stop"
    );
}

#[test]
fn test_build_prompt_with_unicode_content() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    std::fs::write(
        &heartbeat_path,
        "- 检查系统状态\n- 查看日志\n- 检查磁盘空间\n",
    )
    .unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let prompt = svc.build_prompt();
    assert!(prompt.contains("检查系统状态"));
    assert!(prompt.contains("查看日志"));
    assert!(prompt.contains("检查磁盘空间"));
    assert!(prompt.contains("Heartbeat Check"));
}

#[test]
fn test_build_prompt_with_multiline_content() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");
    let content = "- Check database connections\n  - Verify primary DB\n  - Verify replica DB\n- Check API endpoints\n  - /api/v1/status\n  - /api/v1/health\n";
    std::fs::write(&heartbeat_path, content).unwrap();

    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    let prompt = svc.build_prompt();
    assert!(prompt.contains("Check database connections"));
    assert!(prompt.contains("Verify primary DB"));
    assert!(prompt.contains("Check API endpoints"));
    assert!(prompt.contains("/api/v1/status"));
}

#[test]
fn test_build_prompt_creates_file_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");

    // Ensure file doesn't exist
    assert!(!heartbeat_path.exists());

    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    // First call should create the template and return empty
    let prompt1 = svc.build_prompt();
    assert!(prompt1.is_empty());

    // File should now exist
    assert!(heartbeat_path.exists());

    // Second call re-reads the created file：兜底模板纯中文注释（缺失=关）
    // → 空判闸命中，不驱动 LLM。
    let prompt2 = svc.build_prompt();
    assert!(
        prompt2.is_empty(),
        "兜底模板必须纯注释：缺失=关，心跳不得执行模板虚构任务"
    );
}

#[test]
fn test_create_default_template_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let heartbeat_path = dir.path().join("HEARTBEAT.md");

    let svc = HeartbeatService::new(HeartbeatConfig {
        workspace: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    });

    // First call creates the file
    svc.create_default_heartbeat_template();
    assert!(heartbeat_path.exists());

    // Read the content
    let content1 = std::fs::read_to_string(&heartbeat_path).unwrap();

    // Second call should not overwrite (file exists check)
    svc.create_default_heartbeat_template();

    // Content should be unchanged
    let content2 = std::fs::read_to_string(&heartbeat_path).unwrap();
    assert_eq!(content1, content2);
}

#[tokio::test]
async fn test_heartbeat_service_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();

    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_secs(60),
        enabled: true,
        workspace: Some(workspace),
        min_interval_minutes: 5,
        default_interval_minutes: 30,
    });

    // Initially not running
    assert!(!svc.is_running());
    assert_eq!(svc.beat_count(), 0);

    // Start the service
    svc.start().await.unwrap();
    assert!(svc.is_running());

    // Stop immediately
    svc.stop();
    assert!(!svc.is_running());

    // Can start again after stop
    svc.start().await.unwrap();
    assert!(svc.is_running());

    svc.stop();
}

#[test]
fn test_status_method_returns_all_fields() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();

    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_secs(120),
        enabled: true,
        workspace: Some(workspace),
        min_interval_minutes: 10,
        default_interval_minutes: 60,
    });

    let status = svc.status();

    // Check all expected fields exist
    assert!(status.contains_key("running"));
    assert!(status.contains_key("enabled"));
    assert!(status.contains_key("beat_count"));
    assert!(status.contains_key("last_beat"));
    assert!(status.contains_key("interval_secs"));

    // Check values
    assert_eq!(status["enabled"], serde_json::json!(true));
    assert_eq!(status["beat_count"], serde_json::json!(0));
    assert_eq!(status["interval_secs"], serde_json::json!(120));
}

#[tokio::test]
async fn test_concurrent_start_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();

    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_secs(60),
        enabled: true,
        workspace: Some(workspace),
        min_interval_minutes: 5,
        default_interval_minutes: 30,
    });

    // Start multiple times concurrently
    let handle1 = svc.start();
    let handle2 = svc.start();
    let handle3 = svc.start();

    // All should complete successfully
    assert!(handle1.await.is_ok());
    assert!(handle2.await.is_ok());
    assert!(handle3.await.is_ok());

    assert!(svc.is_running());

    svc.stop();
}

// 回归锁：心跳排除集合与 nemesis-types 的内部通道集合是
// 刻意不同的两个语义（防止未来被「统一」到统一定义）。
#[test]
fn r46_heartbeat_excluded_channels_intentionally_differs_from_internal_channels() {
    // 集合本体不同。
    assert_ne!(
        HEARTBEAT_RESULT_EXCLUDED_CHANNELS,
        nemesis_types::INTERNAL_CHANNELS
    );
    // cli 是用户面通道：权威内部集合含 cli，心跳结果允许回 CLI。
    assert!(nemesis_types::INTERNAL_CHANNELS.contains(&"cli"));
    assert!(!HEARTBEAT_RESULT_EXCLUDED_CHANNELS.contains(&"cli"));
    // rpc/cluster 是合法出站目标：心跳排除它们，但不属于权威内部集合。
    for ch in ["rpc", "cluster", "internal"] {
        assert!(HEARTBEAT_RESULT_EXCLUDED_CHANNELS.contains(&ch));
        assert!(!nemesis_types::is_internal_channel(ch));
    }
}

// 红证回归锁：handler panic 曾沿调用栈杀死常驻 tick
// 任务——心跳服务静默永久停摆（running 残留 true，handle 无人 await，
// panic 无任何日志面）。修复 = catch_unwind 隔离（对齐 observer
// emit_sync 纪律）：panic 记 error、本拍跳过、循环继续。
#[tokio::test]
async fn handler_panic_does_not_kill_tick_loop() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("HEARTBEAT.md"), "# Tasks\n\n- Test task").unwrap();

    let calls = Arc::new(AtomicU64::new(0));
    let calls_clone = calls.clone();
    let first = Arc::new(AtomicBool::new(true));
    let first_clone = first.clone();

    let svc = HeartbeatService::new(HeartbeatConfig {
        interval: Duration::from_millis(100),
        enabled: true,
        workspace: Some(workspace),
        ..Default::default()
    });
    svc.set_handler(Box::new(move |_p, _c, _cid| {
        if first_clone.swap(false, Ordering::SeqCst) {
            panic!("simulated handler panic on first tick");
        }
        calls_clone.fetch_add(1, Ordering::SeqCst);
        None
    }));

    svc.start().await.unwrap();
    // 首拍（1s）panic；其后 100ms interval 多拍应继续执行。
    tokio::time::sleep(Duration::from_millis(2000)).await;
    svc.stop();
    assert!(
        calls.load(Ordering::SeqCst) >= 1,
        "tick loop died after handler panic — later ticks never ran (post-panic calls = {})",
        calls.load(Ordering::SeqCst)
    );
}

// BUG-20261207-009 回归锁：handler 配置在位但返回 None（合法 skip，生产
// gateway handler 在 LLM 空回复时返回 None）→ tick 记 nil-result INFO，
// 不再折叠进 not-configured ERROR（旧形态假配置缺失污染观测面）。
#[test]
fn tick_handler_none_result_logs_nil_not_unconfigured() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("HEARTBEAT.md"), "# Tasks\n\n- Test task").unwrap();

    let handler: Option<SharedHeartbeatHandler> =
        Some(Arc::new(|_p: String, _c: String, _ch: String| None));
    let skip_file = Arc::new(Mutex::new(None::<String>));
    let last_beat = Arc::new(Mutex::new(Local::now()));
    let beat_count = Arc::new(AtomicU64::new(0));

    execute_heartbeat_tick(
        &handler,
        &Some(workspace),
        &None,
        &None,
        &skip_file,
        &last_beat,
        &beat_count,
        &None,
    );

    let log_path = nemesis_path::logs_dir_in_workspace(tmp.path()).join("heartbeat.log");
    let log = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        log.contains("nil result"),
        "nil-result tick must log the nil-result line, got: {}",
        log
    );
    assert!(
        !log.contains("not configured"),
        "configured handler returning None must not be reported as not-configured, got: {}",
        log
    );
}

// BUG-20261207-009 对照臂：handler 真未配置 → not-configured ERROR 语义
// 保留（拆分后两态各有其文案）。
#[test]
fn tick_handler_missing_logs_not_configured() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();
    std::fs::write(tmp.path().join("HEARTBEAT.md"), "# Tasks\n\n- Test task").unwrap();

    let handler: Option<SharedHeartbeatHandler> = None;
    let skip_file = Arc::new(Mutex::new(None::<String>));
    let last_beat = Arc::new(Mutex::new(Local::now()));
    let beat_count = Arc::new(AtomicU64::new(0));

    execute_heartbeat_tick(
        &handler,
        &Some(workspace),
        &None,
        &None,
        &skip_file,
        &last_beat,
        &beat_count,
        &None,
    );

    let log_path = nemesis_path::logs_dir_in_workspace(tmp.path()).join("heartbeat.log");
    let log = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        log.contains("not configured"),
        "missing handler must still log not-configured, got: {}",
        log
    );
}
