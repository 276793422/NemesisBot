//! + （2026-10-18）compact 域测试。
//!
//! -混合触发信号——provider 实报（完整输入 = prompt +
//!   cache_creation + cache_read，`usage_full_input` 统一定义）参与触发
//!   比较（取大者早触发，安全侧）；无 usage 的 lane 回落纯估算（不多触发）；
//! -无进展守卫——摘要采用前用同轴估算比较压缩前后（基线 = 旧摘要 +
//!   尾巴，不含 provider 实报的 system+tools 开销——2026-10-19 根修），省幅
//!   不足 5% 弃用（徽标限频单发可见；2026-12-23 减法手术：不再计数置闩
//!   暂停自动压缩——模型能响应只是质量不行，同 tail 再触发仍发起）；成功
//!   采用照常。
//! -失败退避——LLM Err（含内层重试两连败）→ 600s 有界退避静默跳过；
//!   成功采用 / 呼吸臂（信号回落）/ force 成功清退避；Skip 判定不置退避
//!   （2026-12-23 减法手术，替代旧 stuck 永闩 + 救援 + 熔断三件套）。
//! -玩具窗口退役——三次加固后摘要请求按自身 wire 估算分带（规则 R），窗口
//!   100 连最小摘要请求（指令骨架 ≈ 200 tok）都装不下恒落降级带；机制类
//!   用例统一可行窗口（`test_support::SUMMARY_WINDOW`）+ 钉住触发点 75
//!   （`test_support::PINNED_TRIGGER`），触发/边界/尾巴算术逐位一致。
//!
//! 独立测试文件（生产文件只保留声明行，仓库纪律）；provider/turn 辅助自建
//! （与 ws2_compact_tests 同理——那份的辅助是模块私有）。

use super::test_support::{PINNED_TRIGGER, SUMMARY_WINDOW};
use super::*;
use async_trait::async_trait;
use std::sync::atomic::{AtomicUsize, Ordering};

// ---------------------------------------------------------------------------
// 本地辅助
// ---------------------------------------------------------------------------

fn test_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec!["calculator".to_string()],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn turn(role: &str, content: &str) -> crate::types::ConversationTurn {
    crate::types::ConversationTurn {
        role: role.to_string(),
        content: content.to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: String::new(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }
}

/// 工具往返对：assistant(tool_calls=[id]) + tool(id)。投影后的
/// repair_tool_message_pairs 会丢弃孤儿 tool（无匹配 assistant 调用），
/// 尾段工具测试必须成对构造。
fn tool_pair(id: &str, answer: &str, result: &str) -> Vec<crate::types::ConversationTurn> {
    let mut a = turn("assistant", answer);
    a.tool_calls = vec![crate::types::ToolCallInfo {
        id: id.to_string(),
        name: "exec".to_string(),
        arguments: "{}".to_string(),
    }];
    let mut t = turn("tool", result);
    t.tool_call_id = Some(id.to_string());
    t.tool_name = Some("exec".to_string());
    vec![a, t]
}

/// 计数 + 队列回复的 mock provider：队列按序消费；耗尽 → Err fallback。
/// 计数器是 `Arc` 共享的（agent_loop 把 provider 装箱成 trait object 后
/// 具体类型被抹掉——断言「失败退避窗内 provider 不再被调」走共享计数器）。
struct QueueProvider {
    replies: std::sync::Mutex<std::collections::VecDeque<Result<String, String>>>,
    calls: Arc<AtomicUsize>,
}

impl QueueProvider {
    fn boxed(replies: Vec<Result<String, String>>) -> (Box<dyn LlmProvider>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            Box::new(Self {
                replies: std::sync::Mutex::new(replies.into()),
                calls: Arc::clone(&calls),
            }),
            calls,
        )
    }
}

#[async_trait]
impl LlmProvider for QueueProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err("queue exhausted".to_string()))?;
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: reply,
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// 落盘 keep_recent_tokens 配置（尾巴按 token 预算定界），返回路径（调用方删）。
fn keep_tokens_config(tag: &str, keep: usize) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nemesis_test_compact_signal_{tag}_{}.json",
        std::process::id()
    ));
    // 条目带 context_window + compact_context_tokens=PINNED_TRIGGER——窗口
    // 已知才不禁自动压缩；触发点钉 75（机制类用例需可行窗口 SUMMARY_WINDOW，
    // 玩具窗口 100 恒落降级带，见文件头）。
    std::fs::write(
        &path,
        serde_json::json!({
            "agents": {"defaults": {"compact_keep_recent_tokens": keep}},
            "model_list": [{"model_name": "test-model", "context_window": SUMMARY_WINDOW, "compact_context_tokens": PINNED_TRIGGER}]
        })
        .to_string(),
    )
    .unwrap();
    path
}

/// keep + per-model `summarizer_prefix_reuse: true` 配置（F3 grounding
/// 全前缀重摘形态用——false/缺省走 bare 单调用形态）。窗口可指定：全量
/// 路径「先估后发」（2026-12-23 减法手术）下只有覆盖段估算 ≤ 窗口才发
/// 全量单请求——玩具窗口 100 装不下多轮前缀，测「真走到全量」的用例要
/// 按前缀体积配窗口。
fn prefix_reuse_window_config(tag: &str, keep: usize, window: usize) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nemesis_test_compact_prefix_reuse_{tag}_{}.json",
        std::process::id()
    ));
    std::fs::write(
        &path,
        serde_json::json!({
            "agents": {"defaults": {"compact_keep_recent_tokens": keep}},
            "model_list": [{"model_name": "test-model", "context_window": window, "summarizer_prefix_reuse": true}]
        })
        .to_string(),
    )
    .unwrap();
    path
}

/// pinned 变体：可行窗口 + per-model `compact_context_tokens` 钉住触发点
/// （2026-12-23 三次加固配套——机制类用例不再依赖窗口比例推导触发点）。
fn prefix_reuse_pinned_config(
    tag: &str,
    keep: usize,
    window: usize,
    trigger: i64,
) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nemesis_test_compact_prefix_pinned_{tag}_{}.json",
        std::process::id()
    ));
    std::fs::write(
        &path,
        serde_json::json!({
            "agents": {"defaults": {"compact_keep_recent_tokens": keep}},
            "model_list": [{"model_name": "test-model", "context_window": window, "summarizer_prefix_reuse": true, "compact_context_tokens": trigger}]
        })
        .to_string(),
    )
    .unwrap();
    path
}

/// keep + F4 链级 deadline（`compact_chain_timeout_secs`）配置。
fn chain_timeout_config(tag: &str, keep: usize, secs: i64) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nemesis_test_compact_chain_to_{tag}_{}.json",
        std::process::id()
    ));
    std::fs::write(
        &path,
        serde_json::json!({
            "agents": {"defaults": {"compact_keep_recent_tokens": keep, "compact_chain_timeout_secs": secs}},
            "model_list": [{"model_name": "test-model", "context_window": SUMMARY_WINDOW, "compact_context_tokens": PINNED_TRIGGER}]
        })
        .to_string(),
    )
    .unwrap();
    path
}

/// 压缩点一等公民化：keep + per-model `compact_context_tokens`
/// 二合一配置（active_model = config.model = "test-model"，条目按别名命中）。
/// 条目同时带 context_window=100（窗口已知；compact>0 时停用闸本就不
/// 触发，带上是为钳制臂与旧语义逐位一致）。
fn compact_point_config(tag: &str, keep: usize, compact: i64) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nemesis_test_compact_point_{tag}_{}.json",
        std::process::id()
    ));
    std::fs::write(
        &path,
        serde_json::json!({
            "agents": {"defaults": {"compact_keep_recent_tokens": keep}},
            "model_list": [{"model_name": "test-model", "context_window": 100, "compact_context_tokens": compact}]
        })
        .to_string(),
    )
    .unwrap();
    path
}

/// 标准低估算历史：system(4 tok) + 7 × user/assistant(各 "x".repeat(40) =
/// 10 tok) → tail 估算 74 < threshold 75（配套 config 钉住）——纯估算不触发。
/// （2026-11-09 实报锚定 B1：估算公式 chars×2/5 → len/4，载荷长度按新公式
/// 换算保持原 token 值，下游触发/边界算术逐位不变。）
fn low_estimate_history() -> AgentInstance {
    let mut instance = AgentInstance::new(test_config());
    // trigger=75 来自配套 config 的 compact_context_tokens 钉住（非窗口比例）。
    instance.set_context_window(SUMMARY_WINDOW);
    instance.set_history(vec![
        turn("system", "system prompt!"),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
    ]);
    instance
}

// ---------------------------------------------------------------------------
// 混合触发信号
// ---------------------------------------------------------------------------

/// provider 实报 ≥ threshold 而字符估算 < threshold → 实报把触发拉起来
/// （取大者早触发，安全侧——估算偏小的风险形态）。
#[tokio::test]
async fn provider_signal_pulls_trigger_above_estimate() {
    let (provider, _calls) = QueueProvider::boxed(vec![Ok("SUMMARY".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("pull", 10);
    agent_loop.set_config_path(cfg_path.clone());
    let instance = low_estimate_history(); // 估算 74 < 75

    // 实报 90（上一轮请求整请求输入，锚点 at_len=8=当前历史长度=锚后零
    // 增量）≥ 75 → 触发。
    agent_loop.note_compaction_provider_signal("s", 90, 8);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    let cache = instance
        .get_summary_cache()
        .expect("实报拉起触发，摘要应被采用");
    // keep=10 只装最后一条（10 tok），covers = len-1 = 7。
    assert_eq!(cache.covers_up_to, 7);
    assert_eq!(cache.text, "SUMMARY");
    let _ = std::fs::remove_file(&cfg_path);
}

/// 无 usage lane（信号 None）回落纯估算：估算 < threshold 不触发、provider
/// 不被调（诚实回落——不因缺 usage 而凭空多压缩）。
#[tokio::test]
async fn no_provider_signal_falls_back_to_estimate() {
    let (provider, calls) = QueueProvider::boxed(vec![]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("fallback", 10);
    agent_loop.set_config_path(cfg_path.clone());
    let instance = low_estimate_history();

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    assert!(
        instance.get_summary_cache().is_none(),
        "估算 74 < 75 不触发"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "provider 不被调");
    let _ = std::fs::remove_file(&cfg_path);
}

/// note 记账：写入 per-session 状态（同口径的值由调用方聚合，此处钉
/// 存取往返与 None 起点；B2 起 tokens 与 at_len 成对写入）。
#[test]
fn note_signal_roundtrip() {
    let agent_loop = AgentLoop::new(QueueProvider::boxed(vec![]).0, test_config());
    let before = {
        let states = agent_loop.compact_state.lock();
        states
            .get("sess")
            .map(|s| (s.last_provider_prompt_tokens, s.last_provider_prompt_at_len))
    };
    assert_eq!(before, None, "起点 None = 纯估算");

    agent_loop.note_compaction_provider_signal("sess", 1234, 7);
    let after = {
        let states = agent_loop.compact_state.lock();
        states
            .get("sess")
            .map(|s| (s.last_provider_prompt_tokens, s.last_provider_prompt_at_len))
    };
    assert_eq!(after, Some((Some(1234), Some(7))));
}

/// 零实报不写锚（2026-11-09 V3 真模型实测 glm@cc-switch 中继：流式 lane
/// input 解析为 0 时若照写，锚点=0 → used 塌缩成纯增量估算——54 vs 真实
/// 2.3 万）。note(0) 保持 None，与「无 usage lane 不调」同语义。
#[test]
fn zero_provider_signal_does_not_write_anchor() {
    let agent_loop = AgentLoop::new(QueueProvider::boxed(vec![]).0, test_config());
    agent_loop.note_compaction_provider_signal("s", 0, 8);
    let st = {
        let states = agent_loop.compact_state.lock();
        states
            .get("s")
            .map(|s| (s.last_provider_prompt_tokens, s.last_provider_prompt_at_len))
    };
    assert_eq!(st, None, "零实报不算实报：不写锚，保持 None 纯估算回落");
}

/// 修复⑤（E2E 抓到）：auto 压缩成功采用后，provider 实报信号
/// 必须作废（置 None）。实报描述的是**压缩前**整请求（含已被折叠进摘要的
/// 前缀），对新状态失真——session_context_status 的
/// `used = max(估算, 实报)` 与混合触发都会拿 stale 值把 used 顶回压缩前
/// 水平（实测 covers=6/est=181 而徽标 pct=100）。None = 纯估算回落（
/// note_compaction_provider_signal 既有语义），下一条消息的真实请求实报
/// 重新注入。
#[tokio::test]
async fn auto_adoption_clears_stale_provider_signal() {
    let (provider, _calls) = QueueProvider::boxed(vec![Ok("SUMMARY".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("signalclear", 10);
    agent_loop.set_config_path(cfg_path.clone());
    let instance = low_estimate_history(); // 估算 74 < 75

    agent_loop.note_compaction_provider_signal("s", 90, 8); // 实报 90 ≥ 75 → 触发
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    let cache = instance
        .get_summary_cache()
        .expect("实报拉起触发，摘要应被采用");
    assert_eq!(cache.covers_up_to, 7);
    let stale = {
        let states = agent_loop.compact_state.lock();
        states
            .get("s")
            .map(|s| (s.last_provider_prompt_tokens, s.last_provider_prompt_at_len))
    };
    assert_eq!(
        stale,
        Some((None, None)),
        "压缩成功采用后 provider 锚点必须成对作废（stale 实报会把 used 顶回压缩前水平）"
    );
    let _ = std::fs::remove_file(&cfg_path);
}

/// 修复⑤ force 臂：手动 /compact（force_compression）成功采用后同样作废
/// stale 实报信号（force 与 auto 的成功点必须同语义）。
#[tokio::test]
async fn force_adoption_clears_stale_provider_signal() {
    let (provider, _calls) = QueueProvider::boxed(vec![Ok("FORCE SUMMARY".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );

    let instance = AgentInstance::new(test_config());
    for i in 0..10 {
        instance.add_user_message(&format!("msg_{i}")); // system + 10 = 11
    }
    agent_loop.note_compaction_provider_signal("s", 99999, 11); // system + 10 条 = 11

    agent_loop.force_compression(&instance, "s").await;

    let cache = instance.get_summary_cache().expect("force 摘要应被采用");
    assert_eq!(cache.text, "FORCE SUMMARY");
    let stale = {
        let states = agent_loop.compact_state.lock();
        states
            .get("s")
            .map(|s| (s.last_provider_prompt_tokens, s.last_provider_prompt_at_len))
    };
    assert_eq!(
        stale,
        Some((None, None)),
        "force 压缩成功采用后 provider 锚点必须成对作废"
    );
}

// ---------------------------------------------------------------------------
// 实报锚定：锚点 + 增量信号（compact_signal_components 单一真相源）
// ---------------------------------------------------------------------------

/// 锚点 + 增量精确断言：note(tokens=90, at_len=8) 锚点新鲜 → signal = 实报
/// 原值；追加 2 轮（各 10 tok）→ signal = 90 + 20 = 110——旧尾部已被实报
/// 按 provider 真值包含（不重复计数），切片恰好只含锚后新增轮次；max 单向
/// 偏早口径废除后，误差每轮被新实报清零（双向收敛）。
#[test]
fn anchored_signal_is_anchor_plus_increment() {
    let agent_loop = AgentLoop::new(QueueProvider::boxed(vec![]).0, test_config());
    let instance = low_estimate_history(); // 8 turns，tail est 74
    agent_loop.note_compaction_provider_signal("s", 90, 8);

    {
        let states = agent_loop.compact_state.lock();
        let (signal, anchor, delta) =
            compact_signal_components(states.get("s"), &instance.get_history(), 74);
        assert_eq!(
            (signal, anchor, delta),
            (90, Some(90), 0),
            "锚点新鲜（at_len==len）= 实报原值，零增量"
        );
    }

    let mut hist = instance.get_history();
    hist.push(turn("user", &"x".repeat(40))); // +10 tok
    hist.push(turn("assistant", &"x".repeat(40))); // +10 tok
    instance.set_history(hist);

    let states = agent_loop.compact_state.lock();
    let (signal, anchor, delta) =
        compact_signal_components(states.get("s"), &instance.get_history(), 94);
    assert_eq!(
        (signal, anchor, delta),
        (110, Some(90), 20),
        "signal = 实报 90 + 锚后增量 20（旧尾部不重复计数）"
    );
}

/// 切片钳位：at_len > history.len()（trim 裁剪/外部缩短形态）不 panic，
/// 切片钳到 len → delta 0，signal = 实报原值（保守不低估）。
#[test]
fn anchored_signal_clamps_stale_at_len() {
    let agent_loop = AgentLoop::new(QueueProvider::boxed(vec![]).0, test_config());
    let instance = low_estimate_history(); // 8 turns < at_len=100
    agent_loop.note_compaction_provider_signal("s", 500, 100);

    let states = agent_loop.compact_state.lock();
    let (signal, anchor, delta) =
        compact_signal_components(states.get("s"), &instance.get_history(), 74);
    assert_eq!(
        (signal, anchor, delta),
        (500, Some(500), 0),
        "at_len > len 钳位到 len：零增量、实报原值、不 panic"
    );
}

/// legacy 混合态 (Some(tokens), None)（热升级在途/老测试直写字段形态）：
/// 保守 max(tail, tokens) 不倒退——双向都要验。
#[test]
fn legacy_mixed_state_keeps_conservative_max() {
    let agent_loop = AgentLoop::new(QueueProvider::boxed(vec![]).0, test_config());
    let instance = low_estimate_history(); // 8 turns，tail est 74
    {
        let mut states = agent_loop.compact_state.lock();
        let st = states.entry("s".to_string()).or_default();
        st.last_provider_prompt_tokens = Some(50);
        st.last_provider_prompt_at_len = None;
    }

    let states = agent_loop.compact_state.lock();
    // tail 74 > tokens 50 → signal = 74（tail 主导）。
    let (signal, anchor, delta) =
        compact_signal_components(states.get("s"), &instance.get_history(), 74);
    assert_eq!((signal, anchor, delta), (74, Some(50), 0));
    // tail 30 < tokens 50 → signal = 50（实报主导，保守不低估）。
    let (signal, anchor, delta) =
        compact_signal_components(states.get("s"), &instance.get_history(), 30);
    assert_eq!((signal, anchor, delta), (50, Some(50), 0));
}

/// 无锚回落：无 compact_state 条目的新键（fork 出的新会话键天然无锚，
/// 不继承父会话实报）→ 纯 tail 估算；无 usage lane（tokens=None）同路径。
#[test]
fn absent_anchor_falls_back_to_pure_estimate() {
    let agent_loop = AgentLoop::new(QueueProvider::boxed(vec![]).0, test_config());
    let instance = low_estimate_history(); // 8 turns，tail est 74
    let states = agent_loop.compact_state.lock();

    // fork 新键：条目不存在。
    let (signal, anchor, delta) =
        compact_signal_components(states.get("fork-new"), &instance.get_history(), 74);
    assert_eq!((signal, anchor, delta), (74, None, 0));

    // tokens=None（无 usage lane）同回落。
    let mut states = states;
    let st = states.entry("no-usage".to_string()).or_default();
    st.last_provider_prompt_tokens = None;
    st.last_provider_prompt_at_len = Some(8);
    let (signal, anchor, delta) =
        compact_signal_components(states.get("no-usage"), &instance.get_history(), 74);
    assert_eq!((signal, anchor, delta), (74, None, 0));
}

/// 作废单点：invalidate_provider_anchor 双字段同置 None——auto/force 采纳
/// 臂已有专属测试（上方），此测试钉 helper 本体（clear_session /
/// rewind_from_cut 两个维护时点共用同一点）。
#[test]
fn invalidate_provider_anchor_clears_both_fields() {
    let agent_loop = AgentLoop::new(QueueProvider::boxed(vec![]).0, test_config());
    agent_loop.note_compaction_provider_signal("s", 90, 8);
    let before = {
        let states = agent_loop.compact_state.lock();
        states
            .get("s")
            .map(|s| (s.last_provider_prompt_tokens, s.last_provider_prompt_at_len))
    };
    assert_eq!(before, Some((Some(90), Some(8))));

    agent_loop.invalidate_provider_anchor("s");
    let after = {
        let states = agent_loop.compact_state.lock();
        states
            .get("s")
            .map(|s| (s.last_provider_prompt_tokens, s.last_provider_prompt_at_len))
    };
    assert_eq!(after, Some((None, None)), "作废必须成对清空两字段");

    // 作废后信号回落纯估算（下轮实报重注入前的诚实态）。
    let instance = low_estimate_history();
    let states = agent_loop.compact_state.lock();
    let (signal, anchor, _) =
        compact_signal_components(states.get("s"), &instance.get_history(), 74);
    assert_eq!((signal, anchor), (74, None));
}

/// 观测面（session_context_status）：锚点分量 + 三态上报 + B4 构成分解。
/// standalone 无 store → 实例按 `AgentInstance::new` 重建（种一条 system
/// turn，len=1，26 字符 = 7 tok），used 仍走锚点实报（纯估算只会给 7——
/// 锚点把 provider 真值带进观测面）；at_len 与重建后历史长度不等 = stale；
/// at_len==1 == 重建后长度 = fresh；无锚键 = absent。
#[test]
fn context_status_exposes_anchor_components_and_state() {
    let agent_loop = AgentLoop::new(QueueProvider::boxed(vec![]).0, test_config());

    // stale：有锚，at_len=500 != 重建后 len=1（钳位 → 零增量，实报原值）。
    agent_loop.note_compaction_provider_signal("s", 109_209, 500);
    let v = agent_loop.session_context_status("s");
    assert_eq!(v["used_tokens"], 109_209, "used = 锚点实报（非空历史估算）");
    assert_eq!(v["anchor_tokens"], 109_209);
    assert_eq!(v["delta_tokens"], 0);
    assert_eq!(v["anchor_state"], "stale");
    assert_eq!(v["provider_reported_tokens"], 109_209, "兼容字段保值");

    // （B4.5 构成分解 7 段化，设计定稿 §7.2：七段合计 == 已用）锚点在 =
    // 比例投影：est 分量（system 7 / tools 2 / mcp 2〔两者都零注册 → 各自
    // 空组序列化 "[]" 同基线〕/ skill 0〔loader 未注入〕/ memory 0
    // 〔workspace 未设，画像段空〕/ summary 0 / history 0——重建实例整条
    // 历史就是种子 system turn）只定配比，绝对值按 used 实报切分；history
    // 段兜尾舍入残差（本场景 est 历史为 0，段值 = 整除零头 1 ≠ 0，合计恒等）。
    let bd = &v["breakdown"];
    let est_sum = 7 + 2 + 2; // est_system + est_tools + est_mcp（skill/memory/summary/history 均 0）
    let expect_sys = 109_209 * 7 / est_sum;
    let expect_tls = 109_209 * 2 / est_sum;
    assert_eq!(bd["system"], expect_sys);
    assert_eq!(
        bd["tools"], expect_tls,
        "零注册工具 → builtin 组序列化 \"[]\" = 基线 1 + 结构字符补收 1 = 2 tok（按比例投影）"
    );
    assert_eq!(
        bd["mcp"], expect_tls,
        "mcp 组同为零注册 → 同 \"[]\" 基线 2 tok → 投影相等（配比相同的诚实产物）"
    );
    assert_eq!(bd["skill"], 0);
    assert_eq!(bd["memory"], 0);
    assert_eq!(bd["summary"], 0);
    assert_eq!(
        bd["history"].as_u64().unwrap(),
        109_209 - expect_sys - 2 * expect_tls,
        "history 段兜尾 = used − system − tools − mcp（合计恒 == used）"
    );
    let sum = [
        "system", "tools", "mcp", "skill", "memory", "summary", "history",
    ]
    .iter()
    .map(|k| bd[k].as_u64().unwrap())
    .sum::<u64>();
    assert_eq!(
        sum,
        v["used_tokens"].as_u64().unwrap(),
        "构成合计与 used 严格一致（锚点态）"
    );
    assert_eq!(
        bd["free"].as_u64().unwrap(),
        v["window"].as_u64().unwrap() - v["used_tokens"].as_u64().unwrap(),
        "free = window − used"
    );

    // fresh：at_len=1 == 重建后长度（system turn 在场）→ 零增量、实报原值。
    agent_loop.note_compaction_provider_signal("fresh", 42, 1);
    let v = agent_loop.session_context_status("fresh");
    assert_eq!(v["used_tokens"], 42);
    assert_eq!(v["anchor_tokens"], 42);
    assert_eq!(v["delta_tokens"], 0);
    assert_eq!(v["anchor_state"], "fresh");

    // absent：无锚键 → 纯估算（重建实例 = system turn 7 tok）。
    let v = agent_loop.session_context_status("other");
    assert_eq!(v["anchor_state"], "absent");
    assert_eq!(v["used_tokens"], 7);
    assert_eq!(v["anchor_tokens"], serde_json::Value::Null);
    // absent 构成：history 段 = 估算 − system 段 = 0（整条历史就是种子
    // system turn）。
    let bd = &v["breakdown"];
    assert_eq!(bd["system"], 7);
    assert_eq!(bd["history"], 0, "absent：used 全部落在 system 段");
    // absent 展示口径（2026-11-09）：pct/free 按「全段合计」（含工具 defs）
    // 推——标签与构成条一致、条加总恒等窗口；used_tokens 保持信号口径
    // （纯历史估算，上面已断言 == 7）。
    let abs_sum = 7 + 2 + 2; // est_system + est_tools + est_mcp（其余段 0）
    assert_eq!(
        bd["free"].as_u64().unwrap(),
        v["window"].as_u64().unwrap() - abs_sum,
        "absent：free = window − 全段合计（与构成条一致）"
    );
    assert_eq!(
        v["pct"].as_u64().unwrap(),
        (abs_sum * 100).div_ceil(v["window"].as_u64().unwrap()),
        "absent：pct = ceil(全段合计/window)——有占用不显示 0%"
    );
}

// ---------------------------------------------------------------------------
// 无进展守卫
// ---------------------------------------------------------------------------

/// 估算单独超阈值（无实报）→ 触发；摘要与尾巴同尺寸 → 守卫弃用。弃用
/// 不暂停（2026-12-23 减法手术：no_progress 计数 / stuck 闩退役——模型能
/// 响应只是质量不行，徽标限频单发可见即可）；同 tail 再次触发仍真实发起。
#[tokio::test]
async fn b2_no_progress_discard_no_pause() {
    // 触发形态：context_window=100（threshold 75），system(4) + 8 × 10 tok
    // = 84 ≥ 75；keep=10 → covers 8，新尾巴 1 条。
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW);
    instance.set_history(vec![
        turn("system", "system prompt!"),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
    ]);
    // 无进展摘要：300 字符（估算 75 tok）+ 尾巴 10 = projected 85 ≥ 基线
    // 84 → saved 0 < 4 → 弃用。
    let (provider, calls) = QueueProvider::boxed(vec![Ok("x".repeat(300)), Ok("x".repeat(300))]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("b2nopause", 10);
    agent_loop.set_config_path(cfg_path.clone());

    // 第 1 轮：触发 → 摘要无进展 → 弃用（covers 不进、cache None）。
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert!(instance.get_summary_cache().is_none(), "无进展摘要被弃用");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "第 1 次真实发起");

    // 第 2 轮：同 tail 再触发 → 仍真实发起（弃用不暂停、无闩）→ 再弃用。
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "弃用不暂停：同 tail 再触发仍发起摘要调用"
    );
    assert!(instance.get_summary_cache().is_none());
    let _ = std::fs::remove_file(&cfg_path);
}

/// 正常压缩不受守卫影响：弃用 1 次后换小摘要 → 采用；守卫阈值 5% 不会
/// 被真实有效压缩误伤（signal 84 → projected 14，saved 83%）。
#[tokio::test]
async fn b2_effective_summary_adopted_after_discard() {
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW);
    instance.set_history(vec![
        turn("system", "system prompt!"),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
    ]);
    // 第 1 个回复无进展（弃用），第 2 个有效小摘要（采用）。
    let (provider, _calls) =
        QueueProvider::boxed(vec![Ok("x".repeat(300)), Ok("SUMMARY".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("b2adopt", 10);
    agent_loop.set_config_path(cfg_path.clone());

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert!(instance.get_summary_cache().is_none(), "第 1 轮弃用");

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    let cache = instance
        .get_summary_cache()
        .expect("有效摘要（省幅 83% ≥ 5%）被采用");
    // F2（钳制删除）：raw=8（预算只装 a8）直接采纳，尾段以 assistant
    // 开头合法（wire 首条非 system = 摘要 user turn）。
    assert_eq!(cache.covers_up_to, 8);
    assert_eq!(cache.text, "SUMMARY");
    let _ = std::fs::remove_file(&cfg_path);
}

/// 回归锁（复查根修）：provider 实报含 system+tools 常量开销时，
/// 基线不得跟着抬高——否则零进展摘要的 saved 被开销污染成「有效」，
/// 守卫被架空（开销 ≥ 5%×signal 时恒过闸）。基线必须用同轴估算
/// （旧摘要 + 尾巴），provider 信号只参与触发判定。
#[tokio::test]
async fn b2_baseline_is_estimate_axis_not_inflated_provider_signal() {
    // 触发形态同 b2_no_progress_discard_no_pause：threshold 75，tail 84；
    // 预注 provider 信号 2000 模拟大 system+tools 开销。
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW);
    instance.set_history(vec![
        turn("system", "system prompt!"),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
    ]);
    let (provider, calls) = QueueProvider::boxed(vec![
        Ok("x".repeat(300)),       // 无进展摘要：est 120
        Ok("SUMMARY".to_string()), // 有效摘要：est 2
    ]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("b2axis", 10);
    agent_loop.set_config_path(cfg_path.clone());
    // 锚点 at_len=9（system + 8 轮，锚后零增量）——实报 2000 纯作触发用，
    // 守卫只认同轴估算（本测试的断言对象）。
    agent_loop.note_compaction_provider_signal("s", 2000, 9);

    // 第 1 轮：projected = 75(摘要) + 10(尾巴) = 85；基线 est_before =
    // est("") + 84 = 84 → saved 0 < 4 → 必须弃用。旧实现 signal=2000 →
    // saved 1870 ≥ 100 → 误采纳（本测试在旧实现下红）。
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert!(
        instance.get_summary_cache().is_none(),
        "开销抬高的 provider 信号不得让零进展摘要过闸"
    );

    // 第 2 轮：projected = 2 + 10 = 12 → saved 72 ≥ 4 → 采用（反向：provider
    // 信号在场也不得误弃有效摘要）。
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    let cache = instance.get_summary_cache().expect("有效摘要不被误弃");
    // F2（钳制删除）：raw=8 直接采纳（尾首 assistant 合法）。
    assert_eq!(cache.covers_up_to, 8);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let _ = std::fs::remove_file(&cfg_path);
}

// ---------------------------------------------------------------------------
// 压缩点一等公民化：用户压缩点触发 + 钳制一次性告知
// ---------------------------------------------------------------------------

/// 用户压缩点 < 默认 75% 点：到点即压（不乘比例）——估算 74 在默认
/// threshold 75 之下、用户点 50 之上，只有压缩点形态触发。
#[tokio::test]
async fn user_compact_point_triggers_below_default_ratio() {
    let (provider, _calls) = QueueProvider::boxed(vec![Ok("SUMMARY".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = compact_point_config("usertrig", 10, 50);
    agent_loop.set_config_path(cfg_path.clone());
    let instance = low_estimate_history(); // 估算 74；默认链 75 不触发

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    let cache = instance
        .get_summary_cache()
        .expect("用户压缩点 50 到点即压");
    assert_eq!(cache.covers_up_to, 7);
    let _ = std::fs::remove_file(&cfg_path);
}

/// 未到用户压缩点：不触发、provider 不被调（到点即压的「未到点」半边）。
#[tokio::test]
async fn user_compact_point_not_reached_no_trigger() {
    let (provider, calls) = QueueProvider::boxed(vec![]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = compact_point_config("usermiss", 10, 200);
    agent_loop.set_config_path(cfg_path.clone());
    let instance = low_estimate_history(); // 估算 74 < 200

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    assert!(instance.get_summary_cache().is_none(), "74 < 200 未到点");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "provider 不被调");
    let _ = std::fs::remove_file(&cfg_path);
}

/// 超窗口钳制 + 一次性告知：压缩点 500 > 实例窗口 100 → 钳到 100；
/// 进入状态块即置 clamped_noticed（不等软位/触发位），不重复。
#[tokio::test]
async fn clamp_notice_fires_once_even_below_soft() {
    let (provider, calls) = QueueProvider::boxed(vec![]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = compact_point_config("clamp", 10, 500);
    agent_loop.set_config_path(cfg_path.clone());
    let instance = low_estimate_history(); // 窗口 100 → 钳 100；估算 74 < 100

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert!(
        instance.get_summary_cache().is_none(),
        "74 < 钳后点 100 不触发"
    );
    let noticed = agent_loop
        .compact_state
        .lock()
        .get("s")
        .map(|s| s.clamped_noticed);
    assert_eq!(noticed, Some(true), "首轮即一次性告知");

    // 状态仍在（一次性闸保持），无 panic、无重复触发副作用。
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    let still = agent_loop
        .compact_state
        .lock()
        .get("s")
        .map(|s| s.clamped_noticed);
    assert_eq!(still, Some(true));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let _ = std::fs::remove_file(&cfg_path);
}

// ---------------------------------------------------------------------------
// 空转前缀闸（小窗口实测根修）：system turn 占据前缀时
// `new_c > c` 是假前进——空转是 Skip 判定不烧失败轴（旧代码曾按失败记账，
// 两轮置闩暂停自动压缩，该闩已退役）。
// ---------------------------------------------------------------------------

/// 纯函数：前缀只剩 system（边界停在 1）→ false（无事可做）。
#[test]
fn gate_blocks_system_only_prefix() {
    let history = vec![
        turn("system", "sys prompt"),
        turn("user", "hi"),
        turn("assistant", "yo"),
    ];
    assert!(
        !summarize_advance_worthwhile(&history, 0, 1, 100),
        "new_c=1 前缀=[system]，无可摘要内容 → 不值得发起调用"
    );
}

/// 纯函数：新增段含有效 user/assistant 轮 → true（真实前进）。
#[test]
fn gate_passes_when_new_segment_has_valid_turn() {
    let history = vec![
        turn("system", "sys prompt"),
        turn("user", "hi"),
        turn("assistant", "yo"),
    ];
    assert!(summarize_advance_worthwhile(&history, 0, 2, 100));
    assert!(summarize_advance_worthwhile(&history, 0, 3, 100));
    // c≥1（system 已覆盖）时新增段含有效轮同样 true。
    assert!(summarize_advance_worthwhile(&history, 1, 3, 100));
}

/// 纯函数：新增段只有超限轮 → false（summarize 内部也会全跳过，闸门先行
/// 免去失败记账）。window=100 → 单消息上限 50 tok（208 字符，len/4 口径）。
#[test]
fn gate_blocks_oversized_only_segment() {
    let huge = "y".repeat(208); // 估算 52 tok > 50
    let history = vec![
        turn("system", "sys"),
        turn("user", &huge),
        turn("assistant", "yo"),
    ];
    assert!(!summarize_advance_worthwhile(&history, 0, 2, 100));
    // 超限与有效混合：存在任一有效轮即 true。
    let history2 = vec![
        turn("system", "sys"),
        turn("user", &huge),
        turn("user", "ok"),
        turn("assistant", "yo"),
    ];
    assert!(summarize_advance_worthwhile(&history2, 0, 4, 100));
}

/// 回归锁：边界倒退不 panic。`new_c > c` 是内置触发
/// 闸，但策略槽 `Compact`（WASM 组件强制压缩意志）绕过它——rewind 截断 /
/// config 热改 keep_recent_tokens 后 new_c < c 可达，切片曾直接 panic 炸
/// turn。修复 = end <= start 短路返回 false。
#[test]
fn gate_no_panic_on_boundary_regression() {
    let history = vec![
        turn("system", "sys prompt"),
        turn("user", "hi"),
        turn("assistant", "yo"),
    ];
    // rewind 形态：covers_up_to 钳到缩短后的 history.len()=3，策略槽强推
    // 的新边界 < c。旧代码此处 `history[3..2]` panic。
    assert!(!summarize_advance_worthwhile(&history, 3, 2, 100));
    // config 热改形态：keep 预算变大 → 新边界回退到 c 之前。
    assert!(!summarize_advance_worthwhile(&history, 2, 1, 100));
    // 零前进（end == start）：空切片同语义 false，显式短路。
    assert!(!summarize_advance_worthwhile(&history, 1, 1, 100));
}

/// 行为回归（死亡螺旋逆向）：巨大 system + 小尾巴预算 → 首次触发被闸门
/// 拦截（provider 零调用、失败轴零残留），历史长过尾巴预算后闸门自然放开
/// → 摘要正常发生（covers 推进）。旧代码在就烧掉 stuck 闩。
#[tokio::test]
async fn noop_prefix_gate_blocks_then_opens_as_history_grows() {
    let (provider, calls) = QueueProvider::boxed(vec![Ok("SUMMARY".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    // keep=30：尾巴装得下 system 之后的前两轮（各 10 tok），装不下
    // system（100 tok）→ 边界停在 1（前缀只有 system）。
    let cfg_path = keep_tokens_config("noop", 30);
    agent_loop.set_config_path(cfg_path.clone());

    // 巨大 system（估算 100 tok = 400 字符）+ 1 组问答。tail 120 ≥
    // threshold 75 → 触发。
    let huge_system = "S".repeat(400);
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW);
    instance.set_history(vec![
        turn("system", &huge_system),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
    ]);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "空转前缀：不发起摘要调用（旧代码此处瞬时失败一次）"
    );
    assert!(
        instance.get_summary_cache().is_none(),
        "无事可摘要，covers 不推进"
    );
    let backoff = agent_loop
        .compact_state
        .lock()
        .get("s")
        .unwrap()
        .backoff_until;
    assert!(backoff.is_none(), "空转是 Skip 判定，不置失败退避");

    // 历史长过尾巴预算（3 组问答）→ 闸门放开，摘要发生。F2（钳制删除）
    // 后边界到 4（保留 [a4, u5, a6] 30 tok），折叠区 [system, u1, a2, u3]
    // 含问答——尾段以 assistant 开头合法（wire 首条非 system = 摘要
    // user turn）。
    instance.set_history(vec![
        turn("system", &huge_system),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
    ]);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "边界前进到含问答的有效轮后闸门放开，摘要调用发生"
    );
    let cache = instance.get_summary_cache().expect("有效前进 → 摘要被采用");
    assert_eq!(cache.covers_up_to, 4);
    assert!(
        agent_loop
            .compact_state
            .lock()
            .get("s")
            .unwrap()
            .backoff_until
            .is_none(),
        "全程零失败记账"
    );
    let _ = std::fs::remove_file(&cfg_path);
}

// ---------------------------------------------------------------------------
// （2026-11-08 七轮调研落地批次③） 任务边界压缩——轮末触发点提前
// ---------------------------------------------------------------------------

/// 配置助手：keep + `agents.defaults.compact_boundary` 开关二合一
/// （`boundary=None` = 键不写 = 缺省 off；条目带 context_window +
/// compact_context_tokens=PINNED_TRIGGER → trigger=75、soft=50）。
fn boundary_config(tag: &str, keep: usize, boundary: Option<bool>) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nemesis_test_compact_boundary_{tag}_{}.json",
        std::process::id()
    ));
    let mut defaults = serde_json::json!({ "compact_keep_recent_tokens": keep });
    if let Some(b) = boundary {
        defaults["compact_boundary"] = serde_json::json!(b);
    }
    std::fs::write(
        &path,
        serde_json::json!({
            "agents": {"defaults": defaults},
            "model_list": [{"model_name": "test-model", "context_window": SUMMARY_WINDOW, "compact_context_tokens": PINNED_TRIGGER}]
        })
        .to_string(),
    )
    .unwrap();
    path
}

/// 软位夹具：system(3 tok) + 5 × user/assistant(各 10 tok) → tail 估算
/// 53 ∈ [soft=50, trigger=75)——边界压缩开启必触发、关闭（现状）必不触发的
/// 窗口区间。（token 口径 = B1 新公式 ASCII 快路 ceil(len/4)：
/// "sys prompt"=3、"x"×40=10。）
fn soft_band_history() -> AgentInstance {
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW); // trigger = 75, soft = 50
    instance.set_history(vec![
        turn("system", "sys prompt"),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
    ]);
    instance
}

/// 纯函数三臂：off → 触发点与压缩点重合（现状逐位一致）；on → soft 位；
/// soft 的既有定义（trigger ×2/3）不因本批漂移。
#[test]
fn b17_turn_end_effective_trigger_pure_arms() {
    assert_eq!(
        turn_end_effective_trigger(false, 75),
        75,
        "off = 行为与现状一致（触发点=压缩点）"
    );
    assert_eq!(
        turn_end_effective_trigger(true, 75),
        50,
        "on = soft 位（trigger ×2/3）"
    );
    assert_eq!(
        turn_end_effective_trigger(true, 90),
        90 * 2 / 3,
        "soft 定义沿用 trigger ×2/3"
    );
}

/// 开关 on + 信号达 soft 位 → 轮末触发（摘要被采用）。
#[tokio::test]
async fn b17_boundary_on_compacts_at_soft_band() {
    let (provider, calls) = QueueProvider::boxed(vec![Ok("SUMMARY".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = boundary_config("on", 10, Some(true));
    agent_loop.set_config_path(cfg_path.clone());
    let instance = soft_band_history(); // 估算 54 ∈ [50, 75)

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "54 ≥ soft 50 → 摘要调用发生（触发点提前生效）"
    );
    let cache = instance
        .get_summary_cache()
        .expect("软位触发，摘要应被采用");
    // keep=10 只装最后一条（10 tok），covers = len-1 = 5。
    assert_eq!(cache.covers_up_to, 5);
    assert_eq!(cache.text, "SUMMARY");
    let _ = std::fs::remove_file(&cfg_path);
}

/// 开关 off（缺省）+ 同一信号 → 不触发、provider 不被调（行为与现状
/// 逐位一致：53 < trigger 75）。
#[tokio::test]
async fn b17_boundary_off_keeps_legacy_threshold() {
    let (provider, calls) = QueueProvider::boxed(vec![]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = boundary_config("off", 10, None);
    agent_loop.set_config_path(cfg_path.clone());
    let instance = soft_band_history();

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    assert!(
        instance.get_summary_cache().is_none(),
        "53 < 75 不触发（缺省 off 与现状一致）"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "provider 不被调");
    let _ = std::fs::remove_file(&cfg_path);
}

/// 开关 on 但信号低于 soft 位 → 不触发（提前到 soft 不等于逢轮必压；
/// 33 < 50）。
#[tokio::test]
async fn b17_below_soft_no_trigger_even_boundary_on() {
    let (provider, calls) = QueueProvider::boxed(vec![]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = boundary_config("below", 10, Some(true));
    agent_loop.set_config_path(cfg_path.clone());
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW);
    instance.set_history(vec![
        turn("system", "sys prompt"),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
    ]); // 估算 33 < soft 50

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    assert!(instance.get_summary_cache().is_none(), "低于 soft 不触发");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "provider 不被调");
    let _ = std::fs::remove_file(&cfg_path);
}

// ---------------------------------------------------------------------------
// 轮顶压力闸（2026-11-27 turn 中途自动压缩）：at_turn_end=false 轴分离
// ---------------------------------------------------------------------------

/// 开启 + 轮顶调用点 + 信号落 [soft, trigger) 区间 → 不触发：
/// 中途压缩恒用标准触发位，不参与轮末 soft 提前（B17 用户不会在 50%
/// 窗口被频繁中间压缩）。同一历史 + at_turn_end=true 即触发
/// （b17_boundary_on_compacts_at_soft_band 已钉）。
#[tokio::test]
async fn round_top_ignores_b17_soft_band() {
    let (provider, calls) = QueueProvider::boxed(vec![]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = boundary_config("roundtop_soft", 10, Some(true));
    agent_loop.set_config_path(cfg_path.clone());
    let instance = soft_band_history(); // 估算 54 ∈ [50, 75) soft 区间

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", false)
        .await;

    assert!(
        instance.get_summary_cache().is_none(),
        "54 < 标准触发位 75：轮顶不跟 B17 soft 位，不触发"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0, "provider 不被调");
    let _ = std::fs::remove_file(&cfg_path);
}

/// 开启 + 轮顶调用点 + 信号达标准触发位 → 照常触发：轴分离只收窄
/// 触发窗口（soft 之下不压），不吞标准触发位之上的正常中途压缩。
#[tokio::test]
async fn round_top_uses_standard_trigger_even_boundary_on() {
    let (provider, calls) = QueueProvider::boxed(vec![Ok("SUMMARY".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = boundary_config("roundtop_over", 10, Some(true));
    agent_loop.set_config_path(cfg_path.clone());
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW); // trigger = 75
    instance.set_history(vec![
        turn("system", "sys prompt"),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
    ]); // 估算 3 + 8×10 = 83 ≥ 75

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", false)
        .await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "83 ≥ 标准触发位 75 → 中途压缩照常发生"
    );
    let cache = instance.get_summary_cache().expect("标准触发位之上应压缩");
    // keep=10 只装最后一条（10 tok），raw 边界 = len-1 = 8；F2（钳制删除）
    // 后 8 直接采纳——旧「中途轴 user 边界」（user-first 钳制）已随层解耦
    // 删除：当前交换折进摘要合法（wire 首条非 system = 摘要 user turn）。
    assert_eq!(cache.covers_up_to, 8);
    assert_eq!(cache.text, "SUMMARY");
    let _ = std::fs::remove_file(&cfg_path);
}

/// 中途轴 no-op · live 400 回归钉（2026-11-27 glm-5.3-flash 实测抓捕）：
/// turn-1 中途历史 [sys, user, assistant(tool_use), tool, tool]——可折叠区
/// 唯一的 user 轮超限（9000 字符 ≈ 2250 tok > max_msg_tokens = 窗口/2 =
/// 2048，超限由夹具体积构造；旧玩具窗口 100 的「75>50」判超限依赖已随
/// 可行窗口退役）→ worthwhile 闸 false → 诚实 no-op（provider 零调用、
/// cache 不动），绝不制造 assistant 开头的下一请求（anthropic 端点 400
/// [1214] messages 参数非法）。F2 解耦后折叠边界可落任意几何，no-op 由
/// 空转前缀闸 + worthwhile 闸把守。
#[tokio::test]
async fn mid_turn_oversized_only_fold_region_skips_summarizer() {
    let (provider, calls) = QueueProvider::boxed(vec![]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = boundary_config("midturn_skip", 10, None);
    agent_loop.set_config_path(cfg_path.clone());
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW); // trigger = 75, max_msg = 2048
    instance.set_history(vec![
        turn("system", "sys prompt"),
        turn("user", &"x".repeat(9000)), // 2250 tok > max_msg_tokens → 无可摘要轮
        turn("assistant", &"x".repeat(40)),
        turn("tool", &"x".repeat(40)),
        turn("tool", &"x".repeat(40)),
    ]); // 尾部远超 75：触发条件满足，但可折叠区无合格轮

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", false)
        .await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "可折叠区唯一 user 轮超限 → worthwhile=false，诚实 no-op 不打摘要器"
    );
    assert!(
        instance.get_summary_cache().is_none(),
        "covers 不推进：不制造 assistant 开头的下一请求"
    );
    let _ = std::fs::remove_file(&cfg_path);
}

/// 中途轴折叠 · F2（user-first 钳制删除）后正常形态：折叠边界只对
/// 「省多少」负责，可越过最后一条 user——u3 折进摘要，尾段仅剩
/// assistant 起头的 a3。投影后首条非 system 消息 = 摘要独立 user turn
/// （F1 层解耦），wire 恒合法，无需数据层迁就。
#[tokio::test]
async fn mid_turn_boundary_folds_through_last_exchange() {
    let (provider, calls) = QueueProvider::boxed(vec![Ok("SUMMARY".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = boundary_config("midturn_fold", 10, None);
    agent_loop.set_config_path(cfg_path.clone());
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW); // trigger = 75
    instance.set_history(vec![
        turn("system", "sys prompt"),
        turn("user", &"x".repeat(60)),      // u1
        turn("assistant", &"x".repeat(60)), // a1
        turn("user", &"x".repeat(60)),      // u2
        turn("assistant", &"x".repeat(60)), // a2
        turn("user", &"x".repeat(60)),      // u3（当前 turn 的任务消息）
        turn("assistant", &"x".repeat(60)), // a3（进行中的回复）
    ]); // 每条 60 字 ≈ 15 tok：估算 3 + 6×15 = 93 ≥ 75 → 触发

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", false)
        .await;

    assert_eq!(calls.load(Ordering::SeqCst), 1, "超阈值 → 中途压缩发生");
    let cache = instance.get_summary_cache().expect("应折叠老交换");
    assert_eq!(
        cache.covers_up_to, 6,
        "折叠越过最后一条 user（idx 5）：u3 折进摘要，尾段仅 assistant 起头的 a3（F1 后合法 wire）"
    );
    let projected = crate::r#loop::compact::project_history_for_request(
        &instance.get_history(),
        Some((&cache.text, cache.covers_up_to)),
    );
    assert_eq!(
        projected
            .iter()
            .find(|t| t.role != "system")
            .map(|t| t.role.as_str()),
        Some("user"),
        "投影后首条非 system 消息必须是 user（摘要独立 turn 保证——尾段 assistant 开头不再 400）"
    );
    let _ = std::fs::remove_file(&cfg_path);
}

/// force 应急链 · F2（user-first 钳制删除）：折叠边界 = token_budget +
/// tool_safe，assistant 起头尾段合法。raw_c=7（tail 8 > SMALL_K_FORCE，
/// history[7]=tool → tool_safe 回退到 6）→ covers=6，尾段 = [a3(idx6),
/// tool, tool]。重试请求以摘要独立 user turn 开头，恒合法。
#[tokio::test]
async fn force_follows_tool_safe_boundary() {
    let (provider, _calls) = QueueProvider::boxed(vec![Ok("FSUM".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    instance.set_history(vec![
        turn("system", "sys prompt"),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("tool", &"x".repeat(40)),
        turn("tool", &"x".repeat(40)),
    ]); // len=9，tail 8 > SMALL_K_FORCE(2) → raw_c = 7；history[7]=tool → tool_safe 回退到 6

    let advanced = agent_loop
        .force_compression_opts(&instance, false, "s")
        .await;
    assert!(advanced, "有可推进内容 → 已发起摘要");
    let cache = instance.get_summary_cache().expect("force 应推进 covers");
    assert_eq!(
        cache.covers_up_to, 6,
        "tool_safe 回退到 6 即最终边界（钳制已删，F2）——尾段 [a3, tool, tool] assistant 起头合法"
    );
}

/// force 空尾豁免：当前尾部 ≤ SMALL_K_FORCE(2)（单交换极小历史）→
/// raw = history.len() ≥ len → 不钳——尾部为空 → 请求 = system+摘要
/// （+后续新 user），wire 合法。应急链 tail→0 最后一搏依赖此豁免：
/// 单交换历史若被钳（covers 卡在 last user 前的 system）则折叠区空、
/// 永无进展，上下文错误环死锁。
#[tokio::test]
async fn force_full_fold_exempt_from_user_clamp() {
    let (provider, _calls) = QueueProvider::boxed(vec![Ok("FSUM0".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    // len=2：current_tail_len=2 ≤ SMALL_K_FORCE → raw = 2 = len → 豁免臂。
    let instance = AgentInstance::new(test_config());
    instance.set_history(vec![turn("system", "sys prompt"), turn("user", "Hello")]);

    let advanced = agent_loop
        .force_compression_opts(&instance, false, "s")
        .await;
    assert!(
        advanced,
        "全折叠覆盖 [system, user]，含可摘要内容 → 发起摘要"
    );
    assert_eq!(
        instance
            .get_summary_cache()
            .expect("空尾豁免 → 全折叠被采用")
            .covers_up_to,
        2,
        "raw=history.len() → 空尾豁免 → covers 推到全部历史（尾部为空 = wire 合法）"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261119-175 敌意实报不 panic
// ---------------------------------------------------------------------------

/// 敌意端点 u64 大量级实报（`usage_full_input` 钳负饱和后的形状）——
/// soft 提示 signal*100、观测面 used*100/比例投影/
/// 展示乘法全部走通不 panic。第二轮前重新锚定（首轮压缩采纳已作废锚点、
/// 信号回落纯估算），退避/呼吸臂位点同样不 panic（巨值比较恒饱和）。
#[tokio::test]
async fn hostile_provider_signal_no_panic() {
    let (provider, _calls) =
        QueueProvider::boxed(vec![Ok("SUMMARY".to_string()), Ok("SUMMARY".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("hostile175", 10);
    agent_loop.set_config_path(cfg_path.clone());
    let instance = low_estimate_history();

    agent_loop.note_compaction_provider_signal("s", u64::MAX / 2, 8);
    // 锚点在 = 观测面 used 巨值——pct_trigger / 比例投影 / 展示乘法全走。
    let _status = agent_loop.session_context_status("s");
    // 第一轮：soft 提示行（signal*100）+ 触发压缩 + provider 实报记账巨值。
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert!(instance.get_summary_cache().is_some(), "巨值实报应触发压缩");
    // 第二轮：重新锚定后的触发/退避/呼吸臂位点（首轮已记账巨值信号）。
    agent_loop.note_compaction_provider_signal("s", u64::MAX / 2, 8);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    let _ = std::fs::remove_file(&cfg_path);
}

// ---------------------------------------------------------------------------
// 2026-11-23 三 BUG 批 1：误记账根修（2026-12-23 减法手术后仍有效的语义）
// ---------------------------------------------------------------------------

/// ① 误记账回归锁（16:05 事故形态）：连续三轮**全部成功采用**的压缩
/// 全部真实执行（calls==3）。旧代码：每轮 tick 在压缩运行前按上一轮基线
/// 记账——成功臂不清失败轴 → 旧基线被带到下一轮 tick → 「摘要成功」被误
/// 记账成 ineffective → 第三轮 tick failures=2 置闩 → provider 只被调 2 次。
/// 减法手术后失败轴只剩 backoff_until（成功臂清退避）——闩死形态结构性
/// 不可能，本测试保住「三轮全跑」的原始语义。
#[tokio::test]
async fn success_adoption_clears_failure_axis_no_latch_on_successive_successes() {
    let (provider, calls) = QueueProvider::boxed(vec![
        Ok("SUMMARY".to_string()),
        Ok("SUMMARY".to_string()),
        Ok("SUMMARY".to_string()),
    ]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("misaccount", 10);
    agent_loop.set_config_path(cfg_path.clone());
    let instance = low_estimate_history(); // 8 turns；window 100 → threshold 75

    // 轮 1：note(90, 8) → 触发 → tick（last=0 → ineffective false）→
    // last=90 → 摘要成功采用 covers=7 → 成功臂清退避。
    agent_loop.note_compaction_provider_signal("s", 90, 8);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(instance.get_summary_cache().unwrap().covers_up_to, 7);

    // 轮 2：历史增长 2 轮（边界可前进）→ 重新锚定 → 触发 → tick 不再把
    // 上轮成功误记账（修复点）→ 摘要再成功。F2 钳制删除：raw=9（assistant）
    // 不回退，covers=9，尾段仅 [a9]（assistant 起头，F1 后合法）。
    let mut hist = instance.get_history();
    hist.push(turn("user", &"x".repeat(40)));
    hist.push(turn("assistant", &"x".repeat(40)));
    instance.set_history(hist);
    agent_loop.note_compaction_provider_signal("s", 90, 10);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(instance.get_summary_cache().unwrap().covers_up_to, 9);

    // 轮 3：同构再一轮——旧代码此处 tick failures=2 置闩、provider 不被调。
    let mut hist = instance.get_history();
    hist.push(turn("user", &"x".repeat(40)));
    hist.push(turn("assistant", &"x".repeat(40)));
    instance.set_history(hist);
    agent_loop.note_compaction_provider_signal("s", 90, 12);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        3,
        "连续三轮成功压缩全部真实执行（旧代码第三轮被误记账闩死，calls==2）"
    );
    assert!(
        agent_loop
            .compact_state
            .lock()
            .get("s")
            .unwrap()
            .backoff_until
            .is_none(),
        "全成功序列失败退避不得置位"
    );
    let _ = std::fs::remove_file(&cfg_path);
}

/// ③ 失败退避：LLM Err（with_one_retry 两连败）→ 600s 有界退避置位 →
/// 退避窗内 auto 触发静默跳过（provider 不被调）→ 手动 /compact（force）
/// 成功清退避 → 自动压缩恢复（下一条 auto 触发真实跑）。失败注记承诺的
/// 「约 10 分钟后自动重试，手动 /compact 可立即重试」由此闭环
/// （2026-12-23 减法手术：退避替代旧 stuck 闩 + force 清闩四件套）。
#[tokio::test]
async fn failure_sets_backoff_and_skips_next_attempt_then_clears() {
    let (provider, calls) = QueueProvider::boxed(vec![
        Err("upstream 500".to_string()), // with_one_retry 第 1 发
        Err("upstream 500".to_string()), // 第 2 发 → 失败臂置 backoff_until
        Ok("SUMMARY".to_string()),       // force 摘要（采用，清退避）
        Ok("SUMMARY".to_string()),       // 恢复后的 auto 摘要
    ]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("backoffclear", 10);
    agent_loop.set_config_path(cfg_path.clone());
    // 9 turns（system + 8），tail 估算 80 ≥ 75 触发；无实报纯估算。
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW);
    instance.set_history(vec![
        turn("system", "system prompt!"),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
    ]);

    // 失败一轮 → backoff_until 置位（600s 内）。
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert!(instance.get_summary_cache().is_none(), "失败无摘要产出");
    let backoff = agent_loop
        .compact_state
        .lock()
        .get("s")
        .unwrap()
        .backoff_until;
    assert!(backoff.is_some(), "LLM Err 置失败退避");
    assert_eq!(calls.load(Ordering::SeqCst), 2, "with_one_retry 两连败");

    // 退避窗内再触发 → 静默跳过，provider 不被调。
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "退避期内不再烧摘要 LLM 调用（有界自释放，非永闩）"
    );

    // force 成功 → 清退避。
    agent_loop.force_compression(&instance, "s").await;
    assert_eq!(instance.get_summary_cache().unwrap().text, "SUMMARY");
    assert!(
        agent_loop
            .compact_state
            .lock()
            .get("s")
            .unwrap()
            .backoff_until
            .is_none(),
        "force 成功清失败退避"
    );

    // 自动压缩恢复：追加一组问答（user-first 钳制下 covers 已钉——旧历史
    // 无可推进，需新交换才能前进边界）→ 重新锚定触发 → 摘要真实发起。
    {
        let mut hist = instance.get_history();
        hist.push(turn("user", &"x".repeat(40)));
        hist.push(turn("assistant", &"x".repeat(40)));
        instance.set_history(hist);
    }
    agent_loop.note_compaction_provider_signal("s", 90, 11);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        4,
        "退避清后 auto 路径恢复发起摘要调用（2 失败 + 1 force + 1 auto）"
    );
    let _ = std::fs::remove_file(&cfg_path);
}

// ---------------------------------------------------------------------------
// 层解耦修复（BUG-20261211-023 / F1-F5）
// ---------------------------------------------------------------------------

/// F1 投影层解耦 · 事故几何：covers 越过最后一条 user、尾段 = 无 user 的
/// 长工具尾。投影后 out[0] = system 逐字节原样（不含摘要）、out[1] =
/// 摘要独立 user turn、尾段逐字节保留——wire 的第一条非 system 消息结构性
/// 恒为 user，与尾段几何无关。无 system 变体：摘要 turn 打头（out[0] =
/// user），无合成 system。
#[test]
fn f1_projection_user_first_with_userless_tool_tail() {
    // 尾段 = 连续两组工具往返（无 user——事故几何）；成对构造否则 repair
    // 会把孤儿 tool 丢掉（Pass 1），无法检验「无 user 尾」本身。
    let mut history = vec![
        turn("system", "SYS-PROMPT"),
        turn("user", "u1"),
        turn("assistant", "a1"),
        turn("user", "u2"),
    ];
    history.extend(tool_pair("c1", "a2", "t1"));
    history.extend(tool_pair("c2", "a3", "t2"));
    let projected =
        crate::r#loop::compact::project_history_for_request(&history, Some(("OLDSUM", 4)));
    assert_eq!(projected[0].role, "system");
    assert_eq!(
        projected[0].content, "SYS-PROMPT",
        "system 逐字节原样（不再合并摘要）"
    );
    assert!(
        !projected[0].content.contains("Summary"),
        "system prompt 不含摘要标记"
    );
    assert_eq!(projected[1].role, "user");
    assert!(
        projected[1]
            .content
            .starts_with("## Summary of Previous Conversation"),
        "摘要 = 紧跟 system 的独立 user turn"
    );
    assert!(projected[1].content.contains("OLDSUM"));
    // covers=4 → 尾段 = [a2, tool c1, a3, tool c2]（无 user——事故几何）
    // 逐字节保留、工具对完好（assistant 调用与 tool 结果都在场）。
    let tail = &projected[2..];
    assert_eq!(tail.len(), 4);
    assert_eq!(tail[0].role, "assistant");
    assert_eq!(tail[0].content, "a2");
    assert_eq!(tail[1].role, "tool");
    assert_eq!(tail[1].content, "t1");
    assert_eq!(tail[2].content, "a3");
    assert_eq!(tail[3].content, "t2");

    // 无 system 变体：摘要 turn 打头，无合成 system。
    let no_sys = vec![turn("user", "u1"), turn("assistant", "a1")];
    let projected2 =
        crate::r#loop::compact::project_history_for_request(&no_sys, Some(("NOSUM", 1)));
    assert_eq!(projected2[0].role, "user");
    assert!(
        projected2[0]
            .content
            .starts_with("## Summary of Previous Conversation")
    );
    assert!(projected2[0].content.contains("NOSUM"));
    assert_eq!(projected2[1].role, "assistant");
    assert_eq!(projected2[1].content, "a1");
}

/// 计数 + 队列回复 + 捕获请求 wire 的 mock provider（F3 增量链 wire 断言用）。
struct CaptureProvider {
    replies: std::sync::Mutex<std::collections::VecDeque<Result<String, String>>>,
    calls: Arc<AtomicUsize>,
    requests: Arc<std::sync::Mutex<Vec<Vec<LlmMessage>>>>,
}

impl CaptureProvider {
    fn boxed(
        replies: Vec<Result<String, String>>,
    ) -> (
        Box<dyn LlmProvider>,
        Arc<AtomicUsize>,
        Arc<std::sync::Mutex<Vec<Vec<LlmMessage>>>>,
    ) {
        let calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        (
            Box::new(Self {
                replies: std::sync::Mutex::new(replies.into()),
                calls: Arc::clone(&calls),
                requests: Arc::clone(&requests),
            }),
            calls,
            requests,
        )
    }
}

#[async_trait]
impl LlmProvider for CaptureProvider {
    async fn chat(
        &self,
        _model: &str,
        messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(messages);
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err("queue exhausted".to_string()))?;
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: reply,
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// F3 单调用增量链：existing 非空 + 非 grounding + 切片 ≤10 条有效 → 1 次
/// UPDATE 调用。wire = 单 user 消息（切片正文数据化 + 指令内嵌旧摘要），
/// **不含切片外内容**（不再全前缀重摘）；采纳 covers 前进。
#[tokio::test]
async fn f3_incremental_single_call_embeds_old_summary_not_full_prefix() {
    // 已覆盖段 45 字符（≈11 tok）：x*35 + 标记；新增段 41 字符（≈10 tok）。
    let covered = |m: &str| turn("user", &format!("{}{m}", "x".repeat(35)));
    let new_turn = |m: &str, role: &str| turn(role, &format!("{}{m}", "x".repeat(36)));
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW); // threshold = 75
    instance.set_history(vec![
        turn("system", "system prompt!"),
        covered("COVERED-U1"),
        turn("assistant", &"x".repeat(40)),
        covered("COVERED-U2"),
        turn("assistant", &"x".repeat(40)),
        covered("COVERED-U3"),
        turn("assistant", &"x".repeat(40)),
        covered("COVERED-U4"),
        turn("assistant", &"x".repeat(40)),
    ]); // est ≈ 3 + 8×11 = 91 ≥ 75 → 轮 1 触发（existing 空 = 全前缀首次折叠）

    let (provider, calls, requests) =
        CaptureProvider::boxed(vec![Ok("OLD-SUM".to_string()), Ok("NEW-SUM".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("f3single", 10);
    agent_loop.set_config_path(cfg_path.clone());

    // 轮 1：existing 空 → 全前缀 bare 单调用，covers=8。
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(instance.get_summary_cache().unwrap().covers_up_to, 8);

    // 轮 2：新增 8 轮（tail ≈ 80 ≥ 75 触发；keep=10 → 边界推进到 16）。
    let mut hist = instance.get_history();
    for i in 1..=4 {
        hist.push(new_turn(&format!("NEWU{i}"), "user"));
        hist.push(new_turn(&format!("NEWA{i}"), "assistant"));
    }
    instance.set_history(hist);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "增量链单调用（非 3 调用全前缀重摘）"
    );
    let cache = instance.get_summary_cache().expect("增量摘要被采纳");
    assert_eq!(cache.covers_up_to, 16, "covers 越过全部新增轮");
    assert_eq!(cache.text, "NEW-SUM");

    // wire 断言：第 2 次调用 = 单 user 消息，含切片正文 + 旧摘要指令，
    // 不含切片外内容。
    let wire = &requests.lock().unwrap()[1];
    assert_eq!(wire.len(), 1, "增量 wire = 单 user 消息（裸串接形态）");
    assert_eq!(wire[0].role, "user");
    let content = &wire[0].content;
    assert!(content.contains("上一版摘要"), "UPDATE 指令携带旧摘要");
    assert!(content.contains("OLD-SUM"), "旧摘要内嵌指令（非前置拼接）");
    assert!(
        content.contains("NEWU1") && content.contains("NEWU4"),
        "切片正文在场"
    );
    assert!(!content.contains("NEWA4"), "逐字尾部（NEWA4）不进折叠切片");
    assert!(
        !content.contains("COVERED-U1") && !content.contains("COVERED-U4"),
        "不含切片外内容——不再全前缀重摘"
    );

    // grounding 计数：增量采纳 +1。
    let sg = agent_loop
        .compact_state
        .lock()
        .get("s")
        .unwrap()
        .since_grounding;
    assert_eq!(sg, 1, "增量采纳 +1（未达校准点继续增量）");
    let _ = std::fs::remove_file(&cfg_path);
}

/// F3 增量链预算分段：新增切片 → 单段单发 UPDATE（旧「>10 条对半分
/// 2 段顺序链」已被 ①预算分段取代——对半链 tail 恒死整链丢弃、切片
/// 单调增长是 G1 事故根因）；切片 token 量远小于段预算时全切片消费。
#[tokio::test]
async fn f3_incremental_budget_packed_single_call() {
    let new_turn = |m: &str, role: &str| turn(role, &format!("{}{m}", "x".repeat(36)));
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW);
    instance.set_history(vec![
        turn("system", "system prompt!"),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
        turn("user", &"x".repeat(40)),
        turn("assistant", &"x".repeat(40)),
    ]);

    let (provider, calls, requests) = CaptureProvider::boxed(vec![
        Ok("OLD-SUM".to_string()),
        Ok("PACKED-FINAL".to_string()),
    ]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("f3chain", 10);
    agent_loop.set_config_path(cfg_path.clone());

    // 轮 1：首次折叠（covers=8）。
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(instance.get_summary_cache().unwrap().covers_up_to, 8);

    // 轮 2：新增 12 轮（切片 valid 12 > 10 → 两段链）。
    let mut hist = instance.get_history();
    for i in 1..=6 {
        hist.push(new_turn(&format!("NU{i}"), "user"));
        hist.push(new_turn(&format!("NA{i}"), "assistant"));
    }
    instance.set_history(hist);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "轮 1 全前缀 batch 1 次 + 轮 2 增量单段 1 次（旧对半链 3 次）"
    );
    let cache = instance.get_summary_cache().expect("增量摘要被采纳");
    assert_eq!(cache.covers_up_to, 20);
    assert_eq!(cache.text, "PACKED-FINAL", "单段终值 = 唯一响应");

    let reqs = requests.lock().unwrap();
    let wire = &reqs[1][0].content;
    assert!(
        wire.contains("NU1") && wire.contains("NU6"),
        "切片 token 量（~10 tok × 12）远小于段预算 → 单段含全切片"
    );
    assert!(wire.contains("OLD-SUM"), "UPDATE 指令携带旧摘要");
    let _ = std::fs::remove_file(&cfg_path);
}

/// F3 grounding 节奏：since_grounding 达 COMPACT_GROUNDING_EVERY_ADOPTIONS →
/// 强制全前缀校准（全量单请求，wire 含最早覆盖轮），采纳后计数归零；
/// 随后增量采纳 1 调用 +1。（原 multipart 3 调用形态已退役。）
///
/// 触发点钉 180（2026-12-23 三次加固配套，per-model compact_context_tokens
/// ——旧窗口 240 的 75% 比例位，tail 触发算术不变）；窗口取可行域
/// SUMMARY_WINDOW：全量路径「先估后发」下覆盖段估算含 system + 指令骨架
/// （≈ 450 tok），玩具窗口会被判「按估算超窗」直接落降级臂（见下方
/// `f3_grounding_infeasible_degrades_to_incremental_counts_forward`）。
/// 本用例钉的是「可行域内 grounding = 全前缀单请求 + 归零」这条正路：
/// 覆盖段 4 轮 + 新增 17 轮 + 指令 ≤ SUMMARY_WINDOW。
#[tokio::test]
async fn f3_grounding_cadence_full_prefix_then_reset() {
    let new_turn = |m: &str, role: &str| turn(role, &format!("{}{m}", "x".repeat(36)));
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW); // trigger = 180（compact_context_tokens 钉住）
    // system + 4 已覆盖轮 + 18 新增轮；预置摘要 covers=4。
    let mut history = vec![turn("system", "system prompt!")];
    for i in 1..=2 {
        history.push(turn("user", &format!("{}COVERED-U{i}", "x".repeat(30))));
        history.push(turn("assistant", &"x".repeat(40)));
    }
    instance.set_history(history);
    instance.set_summary_cache(Some(crate::instance::SummaryCache {
        covers_up_to: 4,
        text: "OLD-SUM".to_string(),
    }));

    let (provider, calls, requests) =
        CaptureProvider::boxed(vec![Ok("GROUNDED".to_string()), Ok("INC".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = prefix_reuse_pinned_config("f3ground", 10, SUMMARY_WINDOW, 180);
    agent_loop.set_config_path(cfg_path.clone());
    // 预置校准点：since_grounding = 8。
    {
        let mut states = agent_loop.compact_state.lock();
        let st = states.entry("s".to_string()).or_default();
        st.since_grounding = COMPACT_GROUNDING_EVERY_ADOPTIONS;
    }

    // 轮 1：18 条新增（tail 180 ≥ 180 触发；keep=10 → 尾巴留最后 1 条）→
    // grounding 全前缀单请求（覆盖段 + 新增 + 指令骨架 ≈ 450 tok ≤
    // SUMMARY_WINDOW，可行域内）。
    let mut hist = instance.get_history();
    for i in 1..=9 {
        hist.push(new_turn(&format!("GU{i}"), "user"));
        hist.push(new_turn(&format!("GA{i}"), "assistant"));
    }
    instance.set_history(hist);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "grounding 校准 = 全量单请求（无分批/merge/级联）"
    );
    let cache = instance.get_summary_cache().unwrap();
    assert_eq!(cache.covers_up_to, 22);
    assert_eq!(cache.text, "GROUNDED");
    // 全前缀 wire：结构化 batch（system + 覆盖段 + 指令），含最早覆盖轮
    // （与增量切片的本质区别）。
    {
        let reqs = requests.lock().unwrap();
        assert!(
            reqs[0].len() > 1,
            "全量单请求 = 结构化多消息 wire（非增量 bare 单条）"
        );
        let w1 = reqs[0]
            .iter()
            .map(|m| m.content.as_str())
            .collect::<String>();
        assert!(
            w1.contains("COVERED-U1"),
            "grounding 重摘全前缀（含最早覆盖轮）"
        );
    }
    let sg = agent_loop
        .compact_state
        .lock()
        .get("s")
        .unwrap()
        .since_grounding;
    assert_eq!(sg, 0, "grounding 采纳后归零");

    // 轮 2：再 18 条（tail 180 ≥ 180 触发）→ 增量单调用，计数 +1。
    let mut hist = instance.get_history();
    for i in 1..=9 {
        hist.push(new_turn(&format!("HU{i}"), "user"));
        hist.push(new_turn(&format!("HA{i}"), "assistant"));
    }
    instance.set_history(hist);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 2, "增量 = 单调用（累计 1+1）");
    assert_eq!(instance.get_summary_cache().unwrap().covers_up_to, 40);
    assert_eq!(instance.get_summary_cache().unwrap().text, "INC");
    let sg = agent_loop
        .compact_state
        .lock()
        .get("s")
        .unwrap()
        .since_grounding;
    assert_eq!(sg, 1, "增量采纳 +1");
    let _ = std::fs::remove_file(&cfg_path);
}

/// F3 grounding 轮全前缀**按估算不可行**（覆盖段估算 > 2×窗口，级联也装
/// 不下）→ 不是失败：零全量/级联请求，直接降级为增量折叠（只摘新增段，
/// wire = bare 单条），covers 正常前进，`since_grounding` 按增量臂 +1
/// （未校准成不归零——下次触发仍先试 grounding；可行域外的长会话每次
/// 都这样降级 = 尽力而为，2026-12-23 减法手术）。
///
/// 旧形态在这里发全前缀单请求 → 上游超限 → 级联 → 仍超限 → Err → 失败
/// 退避 → 计数不动 → 每次触发重走同一条必败路径 = 永久失败（6000 闸
/// 事故同构的下一个必现死法）。
#[tokio::test]
async fn f3_grounding_infeasible_degrades_to_incremental_counts_forward() {
    let new_turn = |m: &str, role: &str| turn(role, &format!("{}{m}", "x".repeat(36)));
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(350); // grounding 前缀估算须 > 2×窗口（降级带夹具）
    // system + 8 已覆盖轮（user 651 字符 ≈ 162 tok / assistant 120 字符 ≈ 30
    // tok——user 须 ≤ max_msg_tokens = 窗口/2 = 175，否则被超大轮守卫剔出
    // est_batch、前缀估算掉进 ≤ 2×窗口带先发级联）；预置摘要 covers=9
    // （整个已覆盖段，共 9 条消息）。
    let mut history = vec![turn("system", "system prompt!")];
    for i in 1..=4 {
        history.push(turn("user", &format!("{}COVERED-U{i}", "x".repeat(640))));
        history.push(turn("assistant", &"x".repeat(120)));
    }
    instance.set_history(history);
    instance.set_summary_cache(Some(crate::instance::SummaryCache {
        covers_up_to: 9,
        text: "OLD-SUM".to_string(),
    }));

    let (provider, calls, requests) = CaptureProvider::boxed(vec![
        Ok("DEGRADED".to_string()),
        Ok("DEGRADED-2".to_string()),
    ]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = prefix_reuse_pinned_config("f3degrade", 10, 350, PINNED_TRIGGER);
    agent_loop.set_config_path(cfg_path.clone());
    {
        let mut states = agent_loop.compact_state.lock();
        let st = states.entry("s".to_string()).or_default();
        st.since_grounding = COMPACT_GROUNDING_EVERY_ADOPTIONS;
    }

    // 轮 1：12 条新增（各 ≈9 tok；tail 10 tok 预算只留最后一条逐字尾巴）→
    // grounding 轮：前缀估算（指令骨架 + system + 已覆盖 4×(162+30) + 新增
    // 11×9）≈ 1.2K > 2×窗口 700 → 零全量/级联请求，直接降级增量（只摘
    // GU1..GU6 共 11 条新增段；最后一条 GA6 = 逐字尾巴）。若把已覆盖段缩小
    // 到 (窗口, 2×窗口] 带，走的是级联（2 发、归零）——那是另一条分支。
    let mut hist = instance.get_history();
    for i in 1..=6 {
        hist.push(new_turn(&format!("GU{i}"), "user"));
        hist.push(new_turn(&format!("GA{i}"), "assistant"));
    }
    instance.set_history(hist);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "grounding 降级 = 增量单调用（全量/级联一次都不发）"
    );
    let cache = instance.get_summary_cache().expect("降级增量被采纳");
    assert_eq!(
        cache.covers_up_to, 20,
        "covers 正常前进（不是失败停摆）：9 + 12 新增 − 1 逐字尾巴"
    );
    assert_eq!(cache.text, "DEGRADED");
    {
        let reqs = requests.lock().unwrap();
        assert_eq!(
            reqs[0].len(),
            1,
            "降级 wire = bare 单条 user（非全前缀 batch）"
        );
        let wire = &reqs[0][0].content;
        assert!(
            wire.contains("GU1") && wire.contains("GA5") && wire.contains("GU6"),
            "只摘新增段"
        );
        assert!(wire.contains("OLD-SUM"), "UPDATE 指令携带旧摘要");
        assert!(
            !wire.contains("COVERED-U1") && !wire.contains("GA6"),
            "已覆盖段与逐字尾巴都不进请求"
        );
    }
    let sg = agent_loop
        .compact_state
        .lock()
        .get("s")
        .unwrap()
        .since_grounding;
    assert_eq!(sg, 9, "降级轮按增量臂 +1（未校准成，不归零）");
    assert!(
        agent_loop
            .compact_state
            .lock()
            .get("s")
            .unwrap()
            .backoff_until
            .is_none(),
        "降级不是失败：不置失败退避"
    );

    // 轮 2：再 8 条（tail 10 tok 预算仍只留最后一条）→ 仍是 grounding 轮
    // （计数 9 ≥ 8）→ 前缀估算 ≈ 1.4K > 2×窗口 700，同样降级增量；covers
    // 继续
    // 前进、计数继续 +1——旧形态这里每次触发都失败（永久压不下来）。
    let mut hist = instance.get_history();
    for i in 1..=4 {
        hist.push(new_turn(&format!("HU{i}"), "user"));
        hist.push(new_turn(&format!("HA{i}"), "assistant"));
    }
    instance.set_history(hist);
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(calls.load(Ordering::SeqCst), 2, "轮 2 同样单调用");
    let cache = instance.get_summary_cache().expect("轮 2 增量被采纳");
    assert_eq!(
        cache.covers_up_to, 28,
        "covers 持续前进：20 + 8 新增 − 1 逐字尾巴"
    );
    assert_eq!(cache.text, "DEGRADED-2");
    {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs[1].len(), 1, "轮 2 wire 同为 bare 单条");
        let wire = &reqs[1][0].content;
        assert!(
            wire.contains("HU1") && wire.contains("HU4"),
            "只摘轮 2 新增段（含上一轮遗留的逐字尾巴 GA6）"
        );
        assert!(wire.contains("GA6"), "上一轮的逐字尾巴本轮并入摘要");
        assert!(wire.contains("DEGRADED"), "旧摘要 = 轮 1 产物");
        assert!(!wire.contains("HA4"), "本轮最后一条 = 逐字尾巴，不进请求");
        assert!(!wire.contains("GU1"), "更早的段不进请求");
    }
    let sg = agent_loop
        .compact_state
        .lock()
        .get("s")
        .unwrap()
        .since_grounding;
    assert_eq!(sg, 10, "连续降级轮持续 +1");
    let _ = std::fs::remove_file(&cfg_path);
}

// ---------------------------------------------------------------------------
// 硬窗口长会话 e2e（2026-12-23 减法手术 · grounding 漏洞回归锁）：mock
// provider 真实执行窗口（请求估算 > 窗口即回超限类错误，与上游同形态），
// 验证「每一级请求体积都有构造上界」在 loop 层成立——不为注定超限的
// 请求付费、压缩链每一轮都活着。
// ---------------------------------------------------------------------------

/// 硬窗口 mock provider：请求估算 > 窗口 → 返回**超限类**错误（命中
/// is_context_overflow 词表——走同一条降级判定），否则按序回队列。被拒
/// 请求单独计数（「零被拒」的可断言面）。
struct HardWindowProvider {
    window: usize,
    replies: std::sync::Mutex<std::collections::VecDeque<Result<String, String>>>,
    calls: Arc<AtomicUsize>,
    rejections: Arc<AtomicUsize>,
    requests: Arc<std::sync::Mutex<Vec<Vec<LlmMessage>>>>,
}

/// 请求体积是否装得下窗口（硬窗口闸）：各消息 content 估算之和 + 每条
/// 框架开销 4 tok。
fn request_fits_window(messages: &[LlmMessage], window: usize) -> bool {
    let est = messages.iter().fold(0usize, |acc, m| {
        acc.saturating_add(crate::session::estimate_tokens(&m.content))
            .saturating_add(4)
    });
    est <= window
}

impl HardWindowProvider {
    #[allow(clippy::type_complexity)]
    fn boxed(
        window: usize,
        replies: Vec<Result<String, String>>,
    ) -> (
        Box<dyn LlmProvider>,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
        Arc<std::sync::Mutex<Vec<Vec<LlmMessage>>>>,
    ) {
        let calls = Arc::new(AtomicUsize::new(0));
        let rejections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        (
            Box::new(Self {
                window,
                replies: std::sync::Mutex::new(replies.into()),
                calls: Arc::clone(&calls),
                rejections: Arc::clone(&rejections),
                requests: Arc::clone(&requests),
            }),
            calls,
            rejections,
            requests,
        )
    }
}

#[async_trait]
impl LlmProvider for HardWindowProvider {
    async fn chat(
        &self,
        _model: &str,
        messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(messages.clone());
        if !request_fits_window(&messages, self.window) {
            self.rejections.fetch_add(1, Ordering::SeqCst);
            let est = messages.iter().fold(0usize, |acc, m| {
                acc.saturating_add(crate::session::estimate_tokens(&m.content))
                    .saturating_add(4)
            });
            return Err(format!(
                "prompt is too long: {est} tokens > {} maximum",
                self.window
            ));
        }
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err("queue exhausted".to_string()))?;
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: reply,
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

/// 巨轮（硬窗口用例载荷）：`"word " × 2400` ≈ 3002 tok/轮，user/assistant
/// 交替。
fn big_turn(i: usize) -> crate::types::ConversationTurn {
    let role = if i.is_multiple_of(2) {
        "user"
    } else {
        "assistant"
    };
    turn(role, &format!("HEAD{i} {}", "word ".repeat(2400)))
}

/// 硬窗口下首次折叠覆盖段 > 2×窗口（25 轮 ≈ 75K，窗口 32K）：零全量/
/// 级联请求，裁到预算 bare 重发**一发**即被上游接受并采纳——旧形态这里
/// 全量被拒 ×2 → 级联两半各被拒 ×2 → Err → 失败退避，会话永远压不下来
/// （会话恢复丢了摘要缓存 / 切到小窗口模型后的活性兜底）。
#[tokio::test]
async fn hard_window_first_fold_beyond_feasible_clips_and_adopts() {
    const W: usize = 32_000;
    // 闸自检：硬窗口是真的在拦（1 条巨轮装得下、12 条装不下）——否则下方
    // 「零被拒」断言是空话。
    let probe = |n: usize| {
        vec![LlmMessage {
            role: "user".to_string(),
            content: "word ".repeat(2400 * n),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        }]
    };
    assert!(request_fits_window(&probe(1), W));
    assert!(!request_fits_window(&probe(12), W));

    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(W);
    let mut history = vec![turn("system", "system prompt!")];
    history.extend((0..25).map(big_turn));
    instance.set_history(history);

    let (provider, calls, rejections, requests) =
        HardWindowProvider::boxed(W, vec![Ok("S-CLIPPED".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = prefix_reuse_window_config("hardclip", 4_000, W);
    agent_loop.set_config_path(cfg_path.clone());

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "覆盖段 ≈ 72K > 2×窗口：全量/级联一次都不发，裁到预算 1 发"
    );
    assert_eq!(
        rejections.load(Ordering::SeqCst),
        0,
        "零被拒——不为注定超限的请求付费"
    );
    let cache = instance
        .get_summary_cache()
        .expect("裁到预算产物被采纳（会话压下来了）");
    assert_eq!(cache.covers_up_to, 25, "全量语义消费整个前缀");
    assert_eq!(cache.text, "S-CLIPPED");
    {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs[0].len(), 1, "裁到预算 = bare 单条 user");
        assert!(
            request_fits_window(&reqs[0], W),
            "裁后请求体积有界（原文 25 轮 ≈ 300K 字符）"
        );
        let wire = &reqs[0][0].content;
        assert!(wire.contains("中间已截断"), "截断注记进请求");
        assert!(
            wire.contains("HEAD0") && wire.contains("HEAD23"),
            "覆盖段首尾两端的轮都还在请求里（只裁内容不丢轮）"
        );
        assert!(!wire.contains("HEAD24 "), "逐字尾巴（HEAD24）不进请求");
        assert!(
            wire.chars().count() < 40_000,
            "裁后 wire 远小于原文：{}",
            wire.chars().count()
        );
    }
    {
        let states = agent_loop.compact_state.lock();
        let st = states.get("s").unwrap();
        assert_eq!(st.since_grounding, 0, "裁到预算全量按全前缀重摘计");
        assert!(st.backoff_until.is_none(), "成功轮不置失败退避");
    }
    let _ = std::fs::remove_file(&cfg_path);
}

/// 硬窗口长会话跨 grounding 节点（窗口 32K，触发点 24K；巨轮 ≈ 3002
/// tok/轮，每轮新增 9 条 + 尾巴 1 条 ≈ 30K ≥ 触发点）：压缩链**每一轮
/// 都活着**——每轮调用数精确、零被拒请求、covers 每轮前进、失败退避
/// 恒不置位。
///
/// - 轮 1（首次折叠，12 轮）：覆盖段 ≈ 33K ∈ (窗口, 2×窗口] → 跳过单
///   请求直接级联 2 发（两半各 ≈ 15-18K，装得下）。
/// - 轮 2-9：增量折叠各 1 发（≈ 27K + 指令 ≤ 窗口）。
/// - 轮 10-12：`since_grounding` 达 8 起**每轮都是 grounding 轮**（降级
///   不归零）——全前缀 ≈ 290K-370K 远超可行域 → 零全量/级联请求，降级
///   增量各 1 发。
///
/// 旧形态（先估后发/降级梯之前）的轮 10：全前缀单请求被拒 ×2 → 级联
/// 前半（≈145K）被拒 ×2 → Err → 失败退避；轮 11-12 退避窗内静默跳过，
/// 600s 后重走同一条必败路径——会话永久压不下来（6000 闸事故同构）。
#[tokio::test]
async fn hard_window_long_session_compaction_stays_alive_across_grounding() {
    const W: usize = 32_000;
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(W); // trigger = 24_000
    let mut history = vec![turn("system", "system prompt!")];
    history.extend((0..12).map(big_turn));
    instance.set_history(history);

    let replies: Vec<Result<String, String>> = (0..13).map(|n| Ok(format!("SUM-R{n}"))).collect();
    let (provider, calls, rejections, requests) = HardWindowProvider::boxed(W, replies);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = prefix_reuse_window_config("hardlong", 4_000, W);
    agent_loop.set_config_path(cfg_path.clone());
    let since_grounding = |agent_loop: &AgentLoop| {
        agent_loop
            .compact_state
            .lock()
            .get("s")
            .unwrap()
            .since_grounding
    };

    // 轮 1：首次折叠 → 直接级联 2 发（前半 fresh + 后半带前半摘要）。
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "覆盖段 ∈ (窗口, 2×窗口]：跳过单请求直接级联恰好 2 发"
    );
    assert_eq!(rejections.load(Ordering::SeqCst), 0, "两半都装得下");
    assert_eq!(instance.get_summary_cache().unwrap().covers_up_to, 12);
    assert_eq!(since_grounding(&agent_loop), 0, "级联全量 = 全前缀重摘");

    // 轮 2-12：每轮新增 9 条巨轮。
    let mut next = 12usize;
    for round in 2..=12 {
        let mut hist = instance.get_history();
        for _ in 0..9 {
            hist.push(big_turn(next));
            next += 1;
        }
        instance.set_history(hist);
        let before = calls.load(Ordering::SeqCst);
        agent_loop
            .maybe_update_summary(&instance, "s", "web", "c", true)
            .await;

        assert_eq!(
            calls.load(Ordering::SeqCst),
            before + 1,
            "轮 {round}：恰好 1 发（增量 / grounding 降级增量）"
        );
        assert_eq!(
            rejections.load(Ordering::SeqCst),
            0,
            "轮 {round}：零被拒请求"
        );
        let cache = instance
            .get_summary_cache()
            .unwrap_or_else(|| panic!("轮 {round}：摘要被采纳（压缩链活着，covers 前进）"));
        assert_eq!(
            cache.covers_up_to,
            12 + 9 * (round - 1),
            "轮 {round} covers"
        );
        assert!(
            agent_loop
                .compact_state
                .lock()
                .get("s")
                .unwrap()
                .backoff_until
                .is_none(),
            "轮 {round}：失败退避不得置位"
        );
        if round == 9 {
            assert_eq!(since_grounding(&agent_loop), 8, "增量采纳逐轮 +1");
        }
    }
    assert_eq!(calls.load(Ordering::SeqCst), 13, "2 + 11 轮 × 1 发");
    assert_eq!(rejections.load(Ordering::SeqCst), 0, "全程零被拒");
    assert_eq!(
        since_grounding(&agent_loop),
        11,
        "轮 10-12 是 grounding 轮但都降级为增量：8 → 9 → 10 → 11（不归零）"
    );

    let reqs = requests.lock().unwrap();
    assert_eq!(reqs.len(), 13);
    for (i, req) in reqs.iter().enumerate() {
        assert!(
            request_fits_window(req, W),
            "第 {i} 发请求装得下窗口（每一级请求体积都有构造上界）"
        );
    }
    // 轮 10（第 11 发，index 10）：grounding 轮降级 = 增量 bare 单条——只含
    // 新增段 9 轮（HEAD83..HEAD91：上一轮遗留的逐字尾巴 + 本轮前 8 条），
    // 不是全前缀 batch；本轮最后一条（HEAD92）仍是逐字尾巴，不进请求。
    assert_eq!(reqs[10].len(), 1, "grounding 降级 wire = bare 单条 user");
    let w10 = &reqs[10][0].content;
    assert!(
        w10.contains("HEAD83") && w10.contains("HEAD91"),
        "只摘本轮新增段"
    );
    assert!(w10.contains("SUM-R9"), "旧摘要 = 轮 9 产物");
    assert!(!w10.contains("HEAD0 "), "全前缀不进请求");
    assert!(!w10.contains("HEAD92 "), "逐字尾巴不进请求");
    drop(reqs);
    let _ = std::fs::remove_file(&cfg_path);
}

/// F4 链级 deadline 退役锁（2026-12-18 全量优先改造）：链级包裹整体删除，
/// `compact_chain_timeout_secs` 键保留仅为止（typed save round-trip 兼容）
/// 但**零消费**——慢调用由 per-call 超时（AUX_SUMMARY_TIMEOUT=300s）守护，
/// 不再出现「链 deadline 先死、内层超时形同虚设」的层序倒挂。显式配置
/// 1s 也无包裹：慢摘要照常完整跑完并采纳，失败轴零入账。
#[tokio::test]
async fn f4_chain_deadline_retired_slow_call_completes() {
    struct SlowProvider {
        delay_ms: u64,
        calls: Arc<AtomicUsize>,
    }
    #[async_trait]
    impl LlmProvider for SlowProvider {
        async fn chat(
            &self,
            _model: &str,
            _messages: Vec<LlmMessage>,
            _options: Option<crate::types::ChatOptions>,
            _tools: Vec<crate::types::ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "SLOW-SUM".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }
    let mk_history = |instance: &AgentInstance| {
        let mut h = vec![turn("system", "system prompt!")];
        for _ in 0..4 {
            h.push(turn("user", &"x".repeat(40)));
            h.push(turn("assistant", &"x".repeat(40)));
        }
        instance.set_history(h);
    };

    let calls1 = Arc::new(AtomicUsize::new(0));
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(SlowProvider {
            delay_ms: 1500,
            calls: Arc::clone(&calls1),
        }),
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_to = chain_timeout_config("f4retired", 10, 1); // 显式 1s 也无包裹
    agent_loop.set_config_path(cfg_to.clone());
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW);
    mk_history(&instance);

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    assert_eq!(calls1.load(Ordering::SeqCst), 1, "单调用完成（无链级重试）");
    let cache = instance
        .get_summary_cache()
        .expect("无链级包裹：慢摘要照常采用");
    assert_eq!(cache.text, "SLOW-SUM");
    assert!(
        agent_loop
            .compact_state
            .lock()
            .get("s")
            .unwrap()
            .backoff_until
            .is_none(),
        "成功轮不置失败退避"
    );
    let _ = std::fs::remove_file(&cfg_to);
}

/// 事故几何 e2e（验收锚）：covers 后为无 user 的长工具尾 + 压力过线 →
/// covers 越过最后一条 user 真实前进（不再被钳回 covers+1 自旋）；链
/// 单调用（非 3 调用同窗口重摘）。
#[tokio::test]
async fn incident_geometry_userless_tool_tail_advances_and_single_call() {
    let mut history = vec![turn("system", "system prompt!")];
    for _ in 0..2 {
        history.push(turn("user", &"x".repeat(40)));
        history.push(turn("assistant", &"x".repeat(40)));
    }
    for i in 0..7 {
        history.push(turn("tool", &format!("{}TOOL{i}", "x".repeat(32))));
    }
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW); // threshold = 75
    instance.set_history(history); // est ≈ 3 + 4×10 + 7×9 = 106 ≥ 75

    let (provider, calls, _requests) = CaptureProvider::boxed(vec![Ok("INCIDENT-SUM".to_string())]);
    let (outbound_tx, _) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("incident", 10);
    agent_loop.set_config_path(cfg_path.clone());

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "单调用（事故形态是每轮 3 调用同窗口重摘）"
    );
    let cache = instance
        .get_summary_cache()
        .expect("无 user 工具尾下 covers 真实前进（死区消失）");
    assert_eq!(
        cache.covers_up_to, 4,
        "covers=4 > 最后一条 user（idx 3）——旧钳制钉回 3 的自旋死区已消除"
    );
    assert_eq!(cache.text, "INCIDENT-SUM");
    let _ = std::fs::remove_file(&cfg_path);
}

/// F5 折叠增量短路（相对门槛）：折叠切片 est（50）连无进展守卫的 5% 门槛
/// （(1000+100)×5% = 55）都够不到 → 零 LLM 调用、covers 不动、不计失败、
/// 「增量太小」注记单发（第二轮同几何不再发）。
#[tokio::test]
async fn f5_no_increment_short_circuit_zero_calls_one_shot_note() {
    let mut instance = AgentInstance::new(test_config());
    instance.set_context_window(SUMMARY_WINDOW);
    instance.set_history(vec![
        turn("system", "system prompt!"),
        // idx1：恰好 50 tok（= window/2 上限内，过 worthwhile 闸）。
        turn("user", &"x".repeat(200)),
        // idx2：50 tok——boundary keep=10 时最后一条无条件保留 → new_c=2，
        // tail = 100 ≥ 75 触发，fold slice = [1..2) = 50 tok。
        turn("assistant", &"x".repeat(200)),
    ]);
    instance.set_summary_cache(Some(crate::instance::SummaryCache {
        covers_up_to: 1,
        // est 1000 → floor = (1000 + 100)×5% = 55 > fold_increment 50。
        text: "S".repeat(4000),
    }));

    let (provider, calls, _requests) = CaptureProvider::boxed(vec![]);
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(32);
    let agent_loop = AgentLoop::new_bus(
        provider,
        test_config(),
        outbound_tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let cfg_path = keep_tokens_config("f5skip", 10);
    agent_loop.set_config_path(cfg_path.clone());

    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;
    agent_loop
        .maybe_update_summary(&instance, "s", "web", "c", true)
        .await;

    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "守卫弃用判决前移到闸门口——LLM 链一次不烧"
    );
    let cache = instance.get_summary_cache().expect("setup 种入的缓存仍在");
    assert_eq!(cache.covers_up_to, 1, "covers 不动（短路不推进折叠边界）");
    assert!(
        agent_loop
            .compact_state
            .lock()
            .get("s")
            .unwrap()
            .backoff_until
            .is_none(),
        "短路不计失败（Skip 判定不置退避）"
    );
    let mut notes = Vec::new();
    while let Ok(msg) = outbound_rx.try_recv() {
        notes.push(msg.content);
    }
    assert_eq!(
        notes
            .iter()
            .filter(|n| n.contains("[自动摘要跳过]"))
            .count(),
        1,
        "注记单发：第一轮发、第二轮同几何不再发（实际 {notes:?}）"
    );
    let _ = std::fs::remove_file(&cfg_path);
}
