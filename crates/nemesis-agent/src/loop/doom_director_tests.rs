//! （2026-12-10 doom 卡接入技术总监前置裁决计划 批1）：doom 终级卡前置
//! 总监裁决 hook 的消费面钉子。五个方向：
//! ① Remedy 臂——指令入 pending + 签名重臂（不清零）+ 两轮计数 + 续跑
//!    （无终局事件）；error_tail / sig 现场传递；
//! ② 重臂窗口数值——L3 起点 18 → 硬停 24 恰 6 次；两轮预算烧完后第 3 次
//!    escalation 直达卡（hook 共被调 2 次）；
//! ③ Exhausted / Unavailable——落终级卡（fail-closed），预算不消耗；
//! ④ 回合闸——卡亮过后 hook 旁路（防乒乓）；
//! ⑤ 无 hook 现状零回归（fail-closed 停车，rounds 不动）+ 卡经 asker
//!    批准后照旧清签名续跑（hook 穷尽 → 卡 → 批准链路整合钉）。
//!
//! mock 与 approval_auto_tests 同构（模块私有不可共享）。

use super::*;
use async_trait::async_trait;

// ---------- 本地 mock ----------

struct MockLlmProvider;

#[async_trait]
impl LlmProvider for MockLlmProvider {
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

/// 驱动 TurnGuard 到硬停阈值（同签名连败 ≥ ALTERNATING_LOOP_HARD_STOP）。
fn escalating_guard() -> crate::turn_guard::TurnGuard {
    let mut g = crate::turn_guard::TurnGuard::new();
    for _ in 0..crate::turn_guard::ALTERNATING_LOOP_HARD_STOP {
        g.record_tool_outcome("exec", Some("Error: boom"));
    }
    assert!(
        g.escalating_signature().is_some(),
        "setup: guard must be at hard-stop"
    );
    g
}

/// 计调 hook：按预设脚本逐次返回 verdict（脚本烧完回落 Unavailable），
/// 并记录每次调用的 `(sig, count, error_tail, round)` 供断言读现场传递。
struct ScriptedHook {
    script: Vec<crate::turn_guard::DoomDirectorVerdict>,
    calls: std::sync::Mutex<Vec<(String, u32, Option<String>, u32)>>,
}

impl ScriptedHook {
    fn new(script: Vec<crate::turn_guard::DoomDirectorVerdict>) -> Arc<Self> {
        Arc::new(Self {
            script,
            calls: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

#[async_trait]
impl crate::turn_guard::DoomDirectorHook for ScriptedHook {
    async fn adjudicate(
        &self,
        sig: &str,
        count: u32,
        error_tail: Option<&str>,
        round: u32,
        _context: &RequestContext,
    ) -> crate::turn_guard::DoomDirectorVerdict {
        self.calls.lock().unwrap().push((
            sig.to_string(),
            count,
            error_tail.map(str::to_string),
            round,
        ));
        let idx = self.calls.lock().unwrap().len() - 1;
        self.script
            .get(idx)
            .cloned()
            .unwrap_or(crate::turn_guard::DoomDirectorVerdict::Unavailable)
    }
}

/// 恒批准的提问端（终级卡 → 批准续跑链路的整合钉用）。
struct ApprovingAsker;

impl nemesis_types::agent::QuestionAsker for ApprovingAsker {
    fn ask(
        &self,
        _request: nemesis_types::agent::QuestionRequest,
    ) -> Result<nemesis_types::agent::QuestionOutcome, String> {
        Ok(nemesis_types::agent::QuestionOutcome::Answered(vec![
            "批准续跑".to_string(),
        ]))
    }
}

// ---------- ① Remedy 臂 ----------

#[tokio::test]
async fn remedy_rearms_signature_and_continues() {
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider), test_config());
    let hook = ScriptedHook::new(vec![crate::turn_guard::DoomDirectorVerdict::Remedy {
        directive: "读错误日志找根因，不要重复同一命令".to_string(),
    }]);
    agent_loop.set_doom_director_hook(hook.clone());

    let ctx = RequestContext::new("cluster", "chat1", "user1", "session1");
    let mut guard = escalating_guard();
    let mut doom = crate::turn_guard::DoomEscalationState::default();
    let verdict = agent_loop
        .check_escalation(&mut guard, &ctx, &mut doom)
        .await;

    assert!(verdict.is_none(), "Remedy = 续跑（无终局事件）");
    assert_eq!(doom.rounds, 1, "Remedy 计数 +1");
    assert!(
        doom.directive_pending.is_some(),
        "指令入 pending 槽（下轮消息构建注入）"
    );
    assert!(!doom.card_shown, "Remedy 不亮卡");
    // 重臂 = 不清零：escalating_signature（≥24 才 Some）此刻为 None。
    assert!(
        guard.escalating_signature().is_none(),
        "重臂 18 后不再处于硬停态"
    );
    // 现场传递：sig 形态 + count + error_tail（末次失败摘录）+ round。
    let calls = hook.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    let (sig, count, tail, round) = &calls[0];
    assert!(
        sig.starts_with("exec\x00"),
        "sig = (tool, 错误首行) 键形态，tool 段 = exec"
    );
    assert_eq!(*count, crate::turn_guard::ALTERNATING_LOOP_HARD_STOP);
    assert_eq!(tail.as_deref(), Some("Error: boom"), "error_tail 现场传递");
    assert_eq!(*round, 0, "首轮裁决 round = 0（桥接侧指纹记忆锚）");
}

#[test]
fn rearm_window_is_exactly_six_attempts() {
    // 重臂窗口数值钉：18（L3 起点）→ 24（硬停）恰 6 次失败——
    // 每轮总监指令值 6 次尝试（计划 3.3 预算边界的实现面）。
    let mut guard = crate::turn_guard::TurnGuard::new();
    for _ in 0..crate::turn_guard::ALTERNATING_LOOP_HARD_STOP {
        guard.record_tool_outcome("exec", Some("Error: boom"));
    }
    let (sig, _) = guard.escalating_signature().expect("setup at hard-stop");
    guard.rearm_signature(&sig, crate::turn_guard::DOOM_REARM_TARGET);
    assert!(guard.escalating_signature().is_none(), "重臂后脱离硬停");
    // 5 次：仍在窗口内（19..=23 < 24）。
    for _ in 0..5 {
        guard.record_tool_outcome("exec", Some("Error: boom"));
        assert!(guard.escalating_signature().is_none(), "窗口内不触发");
    }
    // 第 6 次：撞回硬停 → 再次 escalation（第 2 轮 hook / 终级卡）。
    guard.record_tool_outcome("exec", Some("Error: boom"));
    assert!(
        guard.escalating_signature().is_some(),
        "18 + 6 = 24：窗口恰 6 次失败"
    );
}

// ---------- ② 两轮预算 ----------

#[tokio::test]
async fn two_remedy_rounds_then_card_bypasses_hook() {
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider), test_config());
    // 脚本两轮 Remedy，之后仍回 Remedy——预算闸（而非脚本烧完）才是
    // 第 3 次直达卡的原因；hook 调用数钉死为 2。
    let hook = ScriptedHook::new(vec![
        crate::turn_guard::DoomDirectorVerdict::Remedy {
            directive: "第 1 轮指令".to_string(),
        },
        crate::turn_guard::DoomDirectorVerdict::Remedy {
            directive: "第 2 轮指令".to_string(),
        },
        crate::turn_guard::DoomDirectorVerdict::Remedy {
            directive: "不该被消费的第 3 轮".to_string(),
        },
    ]);
    agent_loop.set_doom_director_hook(hook.clone());

    let ctx = RequestContext::new("cluster", "chat1", "user1", "session1");
    let mut guard = escalating_guard();
    let mut doom = crate::turn_guard::DoomEscalationState::default();

    // 第 1 轮：Remedy → 续跑。
    let v1 = agent_loop
        .check_escalation(&mut guard, &ctx, &mut doom)
        .await;
    assert!(v1.is_none() && doom.rounds == 1);
    assert_eq!(hook.calls.lock().unwrap()[0].3, 0, "第 1 次咨询 round=0");
    // 烧第 1 轮窗口（18→24 恰 6 次）→ 第 2 轮：Remedy → 续跑。
    for _ in
        0..(crate::turn_guard::ALTERNATING_LOOP_HARD_STOP - crate::turn_guard::DOOM_REARM_TARGET)
    {
        guard.record_tool_outcome("exec", Some("Error: boom"));
    }
    let v2 = agent_loop
        .check_escalation(&mut guard, &ctx, &mut doom)
        .await;
    assert!(v2.is_none() && doom.rounds == 2, "第 2 轮 Remedy 照常续跑");
    assert_eq!(hook.calls.lock().unwrap()[1].3, 1, "第 2 次咨询 round=1");
    // 烧第 2 轮窗口 → 第 3 次 escalation：预算烧尽 → 直达卡（无 asker
    // = fail-closed 停车），hook 不再被咨询。
    for _ in
        0..(crate::turn_guard::ALTERNATING_LOOP_HARD_STOP - crate::turn_guard::DOOM_REARM_TARGET)
    {
        guard.record_tool_outcome("exec", Some("Error: boom"));
    }
    let v3 = agent_loop
        .check_escalation(&mut guard, &ctx, &mut doom)
        .await;
    assert!(
        matches!(v3, Some(AgentEvent::Done(_))),
        "两轮烧完 = 穷尽落终级卡（fail-closed 停车）"
    );
    assert_eq!(
        hook.call_count(),
        2,
        "预算闸：第 3 次 escalation 不再咨询 hook"
    );
    assert_eq!(doom.rounds, 2, "rounds 停在两轮（穷尽落卡不消耗预算）");
    assert!(doom.card_shown, "终级卡亮过 = 回合闸置位");
}

// ---------- ③ Exhausted / Unavailable ----------

#[tokio::test]
async fn exhausted_verdict_goes_straight_to_card() {
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider), test_config());
    agent_loop.set_doom_director_hook(ScriptedHook::new(vec![
        crate::turn_guard::DoomDirectorVerdict::Exhausted,
    ]));

    let ctx = RequestContext::new("cluster", "chat1", "user1", "session1");
    let mut guard = escalating_guard();
    let mut doom = crate::turn_guard::DoomEscalationState::default();
    let verdict = agent_loop
        .check_escalation(&mut guard, &ctx, &mut doom)
        .await;
    assert!(
        matches!(verdict, Some(AgentEvent::Done(_))),
        "总监判不可行 = 穷尽落终级卡（无 asker fail-closed 停车）"
    );
    assert_eq!(doom.rounds, 0, "Exhausted 不消耗两轮预算");
    assert!(doom.directive_pending.is_none(), "穷尽不注入指令");
    assert!(
        guard.escalating_signature().is_some(),
        "落卡停车 = 签名保留"
    );
    assert!(doom.card_shown);
}

#[tokio::test]
async fn unavailable_verdict_goes_straight_to_card() {
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider), test_config());
    agent_loop.set_doom_director_hook(ScriptedHook::new(vec![
        crate::turn_guard::DoomDirectorVerdict::Unavailable,
    ]));

    let ctx = RequestContext::new("cluster", "chat1", "user1", "session1");
    let mut guard = escalating_guard();
    let mut doom = crate::turn_guard::DoomEscalationState::default();
    let verdict = agent_loop
        .check_escalation(&mut guard, &ctx, &mut doom)
        .await;
    assert!(
        matches!(verdict, Some(AgentEvent::Done(_))),
        "总监不可用（锚解析失败/caller 缺席）= 落终级卡，fail-closed"
    );
    assert_eq!(doom.rounds, 0, "Unavailable 不消耗两轮预算");
    assert!(doom.card_shown);
}

// ---------- ④ 回合闸 ----------

#[tokio::test]
async fn card_shown_gate_bypasses_hook() {
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider), test_config());
    let hook = ScriptedHook::new(vec![crate::turn_guard::DoomDirectorVerdict::Remedy {
        directive: "卡亮过就不该来问".to_string(),
    }]);
    agent_loop.set_doom_director_hook(hook.clone());

    let ctx = RequestContext::new("cluster", "chat1", "user1", "session1");
    let mut guard = escalating_guard();
    // 预置回合闸（上一段已弹过卡、人批过续跑的同 turn 场景）。
    let mut doom = crate::turn_guard::DoomEscalationState {
        card_shown: true,
        ..Default::default()
    };
    let verdict = agent_loop
        .check_escalation(&mut guard, &ctx, &mut doom)
        .await;
    assert!(
        matches!(verdict, Some(AgentEvent::Done(_))),
        "卡亮过后后续 doom 直达卡（防总监↔卡乒乓）"
    );
    assert_eq!(hook.call_count(), 0, "回合闸置位 = hook 完全旁路");
}

// ---------- ⑤ 现状零回归 + 卡批准链路整合 ----------

#[tokio::test]
async fn no_hook_unchanged_shape_and_rounds_untouched() {
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider), test_config());
    let ctx = RequestContext::new("cluster", "chat1", "user1", "session1");
    let mut guard = escalating_guard();
    let mut doom = crate::turn_guard::DoomEscalationState::default();
    let verdict = agent_loop
        .check_escalation(&mut guard, &ctx, &mut doom)
        .await;
    assert!(
        matches!(verdict, Some(AgentEvent::Done(_))),
        "无 hook = 现状 fail-closed 停车（回归钉）"
    );
    assert_eq!(doom.rounds, 0);
    assert!(doom.card_shown, "卡路径置回合闸（含 fail-closed 尝试）");
}

#[tokio::test]
async fn exhausted_then_card_approved_by_asker_continues() {
    // 整合钉：hook 穷尽 → 终级卡 → asker 批准 → 清签名续跑——
    // 前置臂不改变终级卡既有批准语义（烟雾报警器语义收窄为
    // 「总监穷尽才吵人」，响过之后批准照旧）。
    let agent_loop = AgentLoop::new(Box::new(MockLlmProvider), test_config());
    agent_loop.set_doom_director_hook(ScriptedHook::new(vec![
        crate::turn_guard::DoomDirectorVerdict::Exhausted,
    ]));
    agent_loop.set_question_asker(Arc::new(ApprovingAsker));

    let ctx = RequestContext::new("cluster", "chat1", "user1", "session1");
    let mut guard = escalating_guard();
    let mut doom = crate::turn_guard::DoomEscalationState::default();
    let verdict = agent_loop
        .check_escalation(&mut guard, &ctx, &mut doom)
        .await;
    assert!(verdict.is_none(), "批准续跑 = 无终局事件");
    assert!(
        guard.escalating_signature().is_none(),
        "批准 = 清签名（同签名从零重新计数）"
    );
    assert!(doom.card_shown);
}
