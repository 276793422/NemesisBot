//! 网络不可达等待环测试（B66，2026-12-27）。
//!
//! 覆盖：探测梯子（纯函数）；断网形态进等待环并恢复（进度帧文案）；
//! 次数耗尽 / 预算耗尽结构化终局；connection refused 与流中断形态留
//! transient 环；限流优先；`agents.defaults.network_wait_retries` 禁环
//! （0 = 2026-12-27 前行为）；配置覆盖生效。等待 sleep 经 tokio
//! `start_paused` 自动推进（零真实等待；预算同源 tokio 时钟）。

use super::*;

fn test_config() -> AgentConfig {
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

/// 不可达 N 次后成功的 provider（记录调用次数；限流环测试同款形态）。
struct UnreachableThenSuccess {
    calls: std::sync::atomic::AtomicUsize,
    fail_times: usize,
    err_text: String,
}

#[async_trait]
impl LlmProvider for UnreachableThenSuccess {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n < self.fail_times {
            Err(self.err_text.clone())
        } else {
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "Recovered!".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }
}

const NET_UNREACHABLE: &str = "connect error (model test-model): os error 10051";

// -- 纯函数：探测梯子 ------------------------------------------------------

#[test]
fn network_wait_ladder_follows_10_step_design() {
    // 10s→20s→40s→60s→90s→120s→150s→180s→240s→300s（总跨度 1210s，
    // 与默认预算 1800s 匹配）。
    let want = [10u64, 20, 40, 60, 90, 120, 150, 180, 240, 300];
    for (i, w) in want.iter().enumerate() {
        assert_eq!(network_wait_ladder_secs(i as u32 + 1), *w);
    }
    assert_eq!(network_wait_ladder_secs(11), 300, "超出阶梯取末档");
}

// -- 环行为 ----------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn unreachable_recovers_with_probe_progress() {
    let provider = UnreachableThenSuccess {
        calls: std::sync::atomic::AtomicUsize::new(0),
        fail_times: 2,
        err_text: NET_UNREACHABLE.to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    // 网络恢复后自动续跑：Done 正常。
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m == "Recovered!")),
        "断网等待环必须恢复: {events:?}"
    );

    // 「显式进度」：两次失败 → 恰好两条探测进度帧（文案标「网络等待」，
    // 梯子前两档 10s/20s）。
    let mut progresses = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        if msg.content.contains("网络等待") {
            progresses.push(msg.content);
        }
    }
    assert_eq!(progresses.len(), 2, "探测进度帧: {progresses:?}");
    assert!(progresses[0].contains("第 1/10 次探测"));
    assert!(progresses[0].contains("等待 10 秒"));
    assert!(progresses[1].contains("第 2/10 次探测"));
    assert!(progresses[1].contains("等待 20 秒"));
}

#[tokio::test(start_paused = true)]
async fn unreachable_exhausted_yields_structured_terminal_error() {
    // 默认 10 次探测（fresh-read 无 config_path = 默认口径）：1 首捕 + 10
    // 探测 = 11 次调用；终局文案结构化标注，不再裸抛。
    let provider = UnreachableThenSuccess {
        calls: std::sync::atomic::AtomicUsize::new(0),
        fail_times: usize::MAX,
        err_text: NET_UNREACHABLE.to_string(),
    };
    let agent_loop = AgentLoop::new(Box::new(provider), test_config());
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    let errs: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Error(m) => Some(m.clone()),
            _ => None,
        })
        .collect();
    assert!(
        errs.iter().any(|m| m.contains("网络不可达，已探测 10 次")),
        "终局错误必须结构化标注: {errs:?}"
    );
    assert!(
        errs.iter().any(|m| m.contains("os error 10051")),
        "终局错误保留原始原因: {errs:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn budget_exhausted_yields_structured_terminal_error() {
    // 预算 15s：首探等待钳 10s（<15），二探等待钳 5s（20s 超限截剩余），
    // 三轮循环顶 elapsed=15s ≥ 预算 → 耗尽终局（已探测 2 次）。
    let dir = tempfile::tempdir().unwrap();
    let cfg = serde_json::json!({
        "agents": {"defaults": {"network_wait_budget_secs": 15}}
    });
    let path = dir.path().join("config.json");
    std::fs::write(&path, serde_json::to_string(&cfg).unwrap()).unwrap();

    let provider = UnreachableThenSuccess {
        calls: std::sync::atomic::AtomicUsize::new(0),
        fail_times: usize::MAX,
        err_text: NET_UNREACHABLE.to_string(),
    };
    let agent_loop = AgentLoop::new(Box::new(provider), test_config());
    agent_loop.set_config_path(path);
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    let errs: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Error(m) => Some(m.clone()),
            _ => None,
        })
        .collect();
    assert!(
        errs.iter()
            .any(|m| m.contains("等待网络恢复超过 15 秒预算（已探测 2 次）")),
        "预算耗尽终局文案: {errs:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn connection_refused_stays_in_transient_loop() {
    // connection refused（os error 10061）不在 unreachable 形态表
    // （刻意排除——门已关上，等待无意义）→ 留 transient 快速环，
    // 不得出现「网络等待」探测帧。
    let provider = UnreachableThenSuccess {
        calls: std::sync::atomic::AtomicUsize::new(0),
        fail_times: usize::MAX,
        err_text: "connect error (model test-model): os error 10061".to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Error(_))),
        "refused 形态走 transient 快速耗尽终局: {events:?}"
    );
    let mut progresses = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        progresses.push(msg.content);
    }
    assert!(
        progresses.iter().all(|m| !m.contains("网络等待")),
        "refused 不得进网络等待环: {progresses:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn connect_timeout_form_enters_network_wait_loop() {
    // BUG-20261231-004：黑洞连接超时实机形态——transport_error 的
    // is_connect 臂盖章 "connect timeout"（reqwest 超时错误不带 os error
    // 文案）。修复前该形态进不了形态表，落 transient 快速环 3×21s 终局
    // 裸报错。用完整 FailoverError Display 形态（含 "unknown error from
    // provider" 前缀）钉住真实链路字符串。
    let provider = UnreachableThenSuccess {
        calls: std::sync::atomic::AtomicUsize::new(0),
        fail_times: usize::MAX,
        err_text: "unknown error from provider http-compat/testnet: connect error (model testnet): connect timeout: operation timed out".to_string(),
    };
    let agent_loop = AgentLoop::new(Box::new(provider), test_config());
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    let errs: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Error(m) => Some(m.clone()),
            _ => None,
        })
        .collect();
    assert!(
        errs.iter().any(|m| m.contains("网络不可达，已探测 10 次")),
        "connect timeout 形态必须进网络等待环: {errs:?}"
    );
    assert!(
        errs.iter().any(|m| m.contains("connect timeout")),
        "终局错误保留原始原因: {errs:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn plain_read_timeout_stays_in_transient_loop() {
    // 边界守护：读阶段超时（Timeout 变体 Display，无 "connect timeout"
    // 标记）不进网络等待环——响应读挂起不是断网，维持 transient 快速环
    // 语义（BUG-20261231-004 分诊的另一侧）。
    let provider = UnreachableThenSuccess {
        calls: std::sync::atomic::AtomicUsize::new(0),
        fail_times: usize::MAX,
        err_text: "timeout calling provider http-compat/testnet".to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Error(_))),
        "读超时形态走 transient 快速耗尽终局: {events:?}"
    );
    let mut progresses = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        progresses.push(msg.content);
    }
    assert!(
        progresses.iter().all(|m| !m.contains("网络等待")),
        "读超时不得进网络等待环: {progresses:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn stream_interrupted_with_unreachable_stays_in_transient_loop() {
    // 流中断（头行前缀锚）+ 断网根因复合形态：留 transient 环
    // （partial 拼接续写语义不被等待环抢走——一次只改一个变量）。
    let provider = UnreachableThenSuccess {
        calls: std::sync::atomic::AtomicUsize::new(0),
        fail_times: usize::MAX,
        err_text: "stream interrupted from provider test-model: os error 10051".to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Error(_))),
        "流中断复合形态走 transient 耗尽终局: {events:?}"
    );
    let mut progresses = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        progresses.push(msg.content);
    }
    assert!(
        progresses.iter().all(|m| !m.contains("网络等待")),
        "流中断不得进网络等待环: {progresses:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn rate_limit_keyword_takes_priority_over_unreachable() {
    // 限流文案 + 不可达词同现 → 限流环优先（429 是上游明确信号，
    // 退避梯子对症；Retry-After 语义只在限流环）。
    let provider = UnreachableThenSuccess {
        calls: std::sync::atomic::AtomicUsize::new(0),
        fail_times: usize::MAX,
        err_text: "429 rate limited by provider, retry os error 10051".to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Error(_))),
        "限流环耗尽终局: {events:?}"
    );
    let mut progresses = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        progresses.push(msg.content);
    }
    assert!(
        progresses.iter().any(|m| m.contains("上游限流")),
        "限流环进度帧必须出现: {progresses:?}"
    );
    assert!(
        progresses.iter().all(|m| !m.contains("网络等待")),
        "限流优先——不得进网络等待环: {progresses:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn zero_retries_disables_loop_falls_back_to_transient() {
    // `network_wait_retries=0` = 禁环 → 不可达形态落回 transient 快速环
    // （2026-12-27 之前的行为）。
    let dir = tempfile::tempdir().unwrap();
    let cfg = serde_json::json!({
        "agents": {"defaults": {"network_wait_retries": 0}}
    });
    let path = dir.path().join("config.json");
    std::fs::write(&path, serde_json::to_string(&cfg).unwrap()).unwrap();

    let provider = UnreachableThenSuccess {
        calls: std::sync::atomic::AtomicUsize::new(0),
        fail_times: usize::MAX,
        err_text: NET_UNREACHABLE.to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    agent_loop.set_config_path(path);
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events.iter().any(|e| matches!(e, AgentEvent::Error(_))),
        "禁环后走 transient 快速耗尽终局: {events:?}"
    );
    let mut progresses = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        progresses.push(msg.content);
    }
    assert!(
        progresses.iter().all(|m| !m.contains("网络等待")),
        "禁环后不得出现网络等待帧: {progresses:?}"
    );
}

// -- 配置读取（config_watch 直读）------------------------------------------

#[test]
fn network_wait_config_override_takes_effect() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = serde_json::json!({
        "agents": {"defaults": {
            "network_wait_retries": 3,
            "network_wait_budget_secs": 60
        }}
    });
    let path = dir.path().join("config.json");
    std::fs::write(&path, serde_json::to_string(&cfg).unwrap()).unwrap();

    struct NoopProvider;
    #[async_trait]
    impl LlmProvider for NoopProvider {
        async fn chat(
            &self,
            _model: &str,
            _messages: Vec<LlmMessage>,
            _options: Option<crate::types::ChatOptions>,
            _tools: Vec<crate::types::ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            Err("not used".to_string())
        }
    }
    let agent_loop = AgentLoop::new(Box::new(NoopProvider), test_config());
    // 缺 config_path = 默认口径。
    assert_eq!(
        agent_loop.current_network_wait_retries(),
        crate::r#loop::rate_limit::DEFAULT_NETWORK_WAIT_RETRIES
    );
    assert_eq!(
        agent_loop.current_network_wait_budget_secs(),
        crate::r#loop::rate_limit::DEFAULT_NETWORK_WAIT_BUDGET_SECS
    );
    // 绑定 config 后世代快照读覆盖值。
    agent_loop.set_config_path(path);
    assert_eq!(agent_loop.current_network_wait_retries(), 3);
    assert_eq!(agent_loop.current_network_wait_budget_secs(), 60);
}
