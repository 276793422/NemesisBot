//! tool_dispatch.rs 安全管线后续层覆盖（Wave6B）：limits 超限审批直通车
//! 三分支（批准放行 / 用户拒绝 / 无通道 fail-closed）+ guardian 语义二审
//! 的升级与故障姿态矩阵（flagged×审分支 / judge Err × failure_policy
//! allow·ask·deny）。judge allow / mode-off / flagged 无通道三臂已由
//! loop/tests.rs 的 guardian e2e 钉死，本文件不重复。
//!
//! fixture 自带（兄弟测试模块不能互相 import）。安全层涉及
//! `tokio::task::block_in_place`，一律 `multi_thread` flavor。

#![cfg(feature = "security")]

use super::*;
use crate::test_support::capture_logs;

// ---------------------------------------------------------------------------
// 迷你 fixture
// ---------------------------------------------------------------------------

struct SecCovProvider;

#[async_trait]
impl LlmProvider for SecCovProvider {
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

/// 固定 Ok 文本的工具。
struct OkTool(&'static str);

#[async_trait]
impl Tool for OkTool {
    async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
        Ok(self.0.to_string())
    }
}

/// 声明限额类别的工具（类别由构造注入——静态共享计数需隔离类别名）。
struct LimitedTool(&'static str);

#[async_trait]
impl Tool for LimitedTool {
    async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
        Ok("limited_ok".to_string())
    }
    fn limit_categories(&self) -> &[&str] {
        std::slice::from_ref(&self.0)
    }
}

fn sec_call(name: &str, args: &str) -> ToolCallInfo {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    ToolCallInfo {
        id: format!("seccov-{n}"),
        name: name.to_string(),
        arguments: args.to_string(),
    }
}

fn sec_ctx() -> RequestContext {
    RequestContext::new("web", "chat-1", "covuser", "agent:main:session:seccov")
}

fn sec_loop() -> AgentLoop {
    AgentLoop::new(
        Box::new(SecCovProvider),
        AgentConfig {
            model: "test-model".to_string(),
            system_prompt: None,
            system_prompt_split: None,
            max_turns: 5,
            tools: vec![],
            models: std::collections::HashMap::new(),

            tool_fence_profession: None,
        },
    )
}

/// 全关规则层 + default allow 的插件（guardian/limits 是唯一活动闸）。
#[cfg(feature = "security")]
fn sec_plugin() -> Arc<nemesis_security::pipeline::SecurityPlugin> {
    Arc::new(nemesis_security::pipeline::SecurityPlugin::new(
        nemesis_security::pipeline::SecurityPluginConfig {
            enabled: true,
            command_guard_enabled: false,
            injection_enabled: false,
            credential_enabled: false,
            dlp_enabled: false,
            ssrf_enabled: false,
            default_action: "allow".to_string(),
            ..Default::default()
        },
    ))
}

// ---------------------------------------------------------------------------
// limits 超限审批直通车
// ---------------------------------------------------------------------------

#[cfg(feature = "security")]
mod limits_cov {
    use super::*;

    /// limits 静态规则/计数表跨测试共享——整组串行 + 每测后清场。
    /// tokio Mutex：guard 需要跨 handle_tool_call 的 await 持有（clippy
    /// await_holding_lock 只认 std 版）。
    static LIMITS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    fn set_rule(category: &str, max: u32) {
        let mut m = std::collections::BTreeMap::new();
        m.insert(
            category.to_string(),
            super::super::limits::LimitRule {
                max,
                window_secs: 60,
            },
        );
        super::super::limits::set_rules(m);
    }

    /// 超限 → 审批批准 → 计数 + 放行执行（Ok(approved) 臂）。
    #[cfg(feature = "security")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn limit_overrun_approved_by_user_executes() {
        let _logs = capture_logs();
        let _guard = LIMITS_LOCK.lock().await;
        let category: &'static str = "cov_lim_approved";
        set_rule(category, 1);

        let plugin = sec_plugin();
        plugin
            .auditor()
            .set_approval_manager(Arc::new(super::FakeApprovalManager::approved()));
        let mut agent_loop = sec_loop();
        agent_loop.set_security_plugin(plugin);
        agent_loop.register_tool("cov_limited_a".to_string(), Box::new(LimitedTool(category)));
        let ctx = sec_ctx();

        // 第 1 次：限内直接放行（并计数到 max）。
        let out = agent_loop
            .handle_tool_call(&sec_call("cov_limited_a", "{}"), &ctx)
            .await;
        assert_eq!(out, "limited_ok", "限内首调必须直通: {out}");

        // 第 2 次：超限 → 审批批准 → 放行执行。
        let out = agent_loop
            .handle_tool_call(&sec_call("cov_limited_a", "{}"), &ctx)
            .await;
        assert_eq!(out, "limited_ok", "批准后必须放行执行: {out}");

        super::super::limits::clear_all();
    }

    /// 超限 → 用户拒绝（带备注）→ 结构化拒绝回灌（Ok(rejected) 臂）。
    #[cfg(feature = "security")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn limit_overrun_rejected_by_user_denies() {
        let _logs = capture_logs();
        let _guard = LIMITS_LOCK.lock().await;
        let category: &'static str = "cov_lim_rejected";
        set_rule(category, 1);

        let plugin = sec_plugin();
        plugin
            .auditor()
            .set_approval_manager(Arc::new(super::FakeApprovalManager::rejected()));
        let mut agent_loop = sec_loop();
        agent_loop.set_security_plugin(plugin);
        agent_loop.register_tool("cov_limited_b".to_string(), Box::new(LimitedTool(category)));
        let ctx = sec_ctx();

        let _ = agent_loop
            .handle_tool_call(&sec_call("cov_limited_b", "{}"), &ctx)
            .await;
        let out = agent_loop
            .handle_tool_call(&sec_call("cov_limited_b", "{}"), &ctx)
            .await;
        assert!(
            out.contains("RATE LIMIT — USER REJECTED"),
            "拒绝必须回灌结构化限流文案: {out}"
        );
        assert!(out.contains("covw6 note"), "用户备注必须带上: {out}");
        assert!(out.contains("Do NOT retry"), "必须明示不要原样重试: {out}");

        super::super::limits::clear_all();
    }

    /// （BUG-20270101-013 回归锁）超限 → **系统裁决**（denied_system）→
    /// 头部按系统语义回灌 + note 标签「系统归因」（不得标注「用户备注」
    /// 或叙述「用户拒绝」——超时是无人值守卡片的常态结局，不是用户决定）。
    #[cfg(feature = "security")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn limit_overrun_system_denied_reports_system_semantics() {
        let _logs = capture_logs();
        let _guard = LIMITS_LOCK.lock().await;
        let category: &'static str = "cov_lim_sysdeny";
        set_rule(category, 1);

        let plugin = sec_plugin();
        plugin
            .auditor()
            .set_approval_manager(Arc::new(super::FakeApprovalManager::system_denied()));
        let mut agent_loop = sec_loop();
        agent_loop.set_security_plugin(plugin);
        agent_loop.register_tool("cov_limited_d".to_string(), Box::new(LimitedTool(category)));
        let ctx = sec_ctx();

        let _ = agent_loop
            .handle_tool_call(&sec_call("cov_limited_d", "{}"), &ctx)
            .await;
        let out = agent_loop
            .handle_tool_call(&sec_call("cov_limited_d", "{}"), &ctx)
            .await;
        assert!(
            out.contains("RATE LIMIT — AUTO-DENIED BY SYSTEM"),
            "系统裁决必须按系统语义回灌: {out}"
        );
        assert!(
            out.contains("系统归因: 审批超时自动拒绝"),
            "系统注记必须带「系统归因」标签: {out}"
        );
        assert!(
            !out.contains("用户拒绝")
                && !out.contains("USER REJECTED")
                && !out.contains("用户备注"),
            "系统裁决不得叙述成用户拒绝: {out}"
        );

        super::super::limits::clear_all();
    }

    /// 超限 → 无审批通道 → fail-closed 拒绝（Err 臂）。
    #[cfg(feature = "security")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn limit_overrun_without_channel_fails_closed() {
        let _logs = capture_logs();
        let _guard = LIMITS_LOCK.lock().await;
        let category: &'static str = "cov_lim_nochan";
        set_rule(category, 1);

        // 插件在、审计器在、但没挂审批管理器 → request_limit_approval Err。
        let plugin = sec_plugin();
        let mut agent_loop = sec_loop();
        agent_loop.set_security_plugin(plugin);
        agent_loop.register_tool("cov_limited_c".to_string(), Box::new(LimitedTool(category)));
        let ctx = sec_ctx();

        let _ = agent_loop
            .handle_tool_call(&sec_call("cov_limited_c", "{}"), &ctx)
            .await;
        let out = agent_loop
            .handle_tool_call(&sec_call("cov_limited_c", "{}"), &ctx)
            .await;
        assert!(
            out.contains("RATE LIMIT — NO APPROVAL CHANNEL"),
            "无通道必须 fail-closed: {out}"
        );

        super::super::limits::clear_all();
    }
}

// ---------------------------------------------------------------------------
// guardian 语义二审：升级与故障姿态矩阵
// ---------------------------------------------------------------------------

#[cfg(feature = "security")]
enum ApproveBehavior {
    Approve,
    Reject,
    Fail,
    /// （交叉态回归锁）：批准前先阻塞指定毫秒——
    /// 模拟人工裁决延迟（真实 WebApprovalManager 最长 300s，这里用短
    /// sleep 保持测试时长可控）。同步阻塞对齐真实 asker 的同步语义。
    SlowApproveMs(u64),
    /// （BUG-20270101-013 回归锁）：系统裁决（denied_system——超时/清理
    /// 的常态化结果）不得被消费臂叙述成「用户拒绝」。
    SystemDeny,
}

/// 审批管理器假件（is_running=true，裁决按构造而定）。
#[cfg(feature = "security")]
struct FakeApprovalManager(ApproveBehavior);

#[cfg(feature = "security")]
impl FakeApprovalManager {
    fn approved() -> Self {
        Self(ApproveBehavior::Approve)
    }
    fn rejected() -> Self {
        Self(ApproveBehavior::Reject)
    }
    fn system_denied() -> Self {
        Self(ApproveBehavior::SystemDeny)
    }
}

#[cfg(feature = "security")]
impl nemesis_security::auditor::ApprovalManager for FakeApprovalManager {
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
    ) -> Result<nemesis_security::auditor::ApprovalVerdict, String> {
        match self.0 {
            ApproveBehavior::Approve => Ok(nemesis_security::auditor::ApprovalVerdict::approved()),
            ApproveBehavior::Reject => Ok(nemesis_security::auditor::ApprovalVerdict {
                approved: false,
                note: Some("covw6 note".to_string()),
                system: false,
            }),
            ApproveBehavior::Fail => Err("covw6: no approval channel".to_string()),
            // 慢审批：同步阻塞 ms 毫秒后批准（对齐真实 asker 的同步语义，
            // dispatch_started 在审批等待之前取得 → duration 必含等待段）。
            ApproveBehavior::SlowApproveMs(ms) => {
                std::thread::sleep(std::time::Duration::from_millis(ms));
                Ok(nemesis_security::auditor::ApprovalVerdict::approved())
            }
            ApproveBehavior::SystemDeny => Ok(
                nemesis_security::auditor::ApprovalVerdict::denied_system("审批超时自动拒绝"),
            ),
        }
    }
}

#[cfg(feature = "security")]
enum JudgeBehavior {
    Flag,
    Fail,
}

/// 固定裁决的 guardian judge 假件。
#[cfg(feature = "security")]
struct FakeJudge(JudgeBehavior);

#[cfg(feature = "security")]
#[async_trait]
impl nemesis_security::guardian::LlmJudge for FakeJudge {
    async fn judge(
        &self,
        _req: &nemesis_security::guardian::JudgeRequest,
    ) -> Result<nemesis_security::guardian::JudgeVerdict, String> {
        match self.0 {
            JudgeBehavior::Flag => Ok(nemesis_security::guardian::JudgeVerdict {
                intent: "wipes the disk".to_string(),
                matches_rules: true,
                risk_level: "critical".to_string(),
                recommendation: "deny".to_string(),
                rationale: "covw6: destructive without authorization".to_string(),
            }),
            JudgeBehavior::Fail => Err("covw6: judge exploded".to_string()),
        }
    }
}

/// 装配：critical 模式 + judge + 可选审批管理器 + failure policy。
#[cfg(feature = "security")]
fn guardian_setup(
    agent_loop: &mut AgentLoop,
    judge: JudgeBehavior,
    manager: Option<FakeApprovalManager>,
    failure_policy: &str,
) {
    let plugin = sec_plugin();
    plugin.set_guardian_mode("critical");
    plugin.set_guardian_failure_policy(failure_policy);
    plugin.set_judge(Arc::new(FakeJudge(judge)));
    if let Some(mgr) = manager {
        plugin.auditor().set_approval_manager(Arc::new(mgr));
    }
    agent_loop.set_security_plugin(plugin);
}

/// CRITICAL 工具调用（规则层全关，唯一闸 = guardian/limits）。
#[cfg(feature = "security")]
fn critical_call() -> ToolCallInfo {
    sec_call("shell", r#"{"command":"rm -rf /"}"#)
}

/// judge flag → 审批**批准** → info + 放行执行（升级批准臂）。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guardian_flagged_user_approved_executes() {
    let _logs = capture_logs();
    let mut agent_loop = sec_loop();
    guardian_setup(
        &mut agent_loop,
        JudgeBehavior::Flag,
        Some(FakeApprovalManager::approved()),
        "",
    );
    agent_loop.register_tool("shell".to_string(), Box::new(OkTool("executed_ok")));
    let out = agent_loop
        .handle_tool_call(&critical_call(), &sec_ctx())
        .await;
    assert_eq!(out, "executed_ok", "用户批准后必须放行执行（不拦）: {out}");
}

/// （交叉态回归锁）：审批等待必须计入 ToolFinished
/// duration——dispatch 入口先取 `dispatch_started`，guardian 升级到人工审批
/// 阻塞 N ms 后才执行工具体；ToolEventHook 发出的 ToolFinished.duration_ms
/// 由 dispatch_started 起算，因此必须 ≥ 审批等待时长（此前 UI 显示 0ms 的
/// 根因即打点缺失）。慢审批假件同步 sleep 对齐真实 asker 语义；Instant 单调
/// 时钟，duration ≥ sleep 由构造保证，不 flaky。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn approval_wait_included_in_tool_finished_duration() {
    let _logs = capture_logs();
    const APPROVAL_WAIT_MS: u64 = 200;
    let mut agent_loop = sec_loop();
    guardian_setup(
        &mut agent_loop,
        JudgeBehavior::Flag,
        Some(FakeApprovalManager(ApproveBehavior::SlowApproveMs(
            APPROVAL_WAIT_MS,
        ))),
        "",
    );
    agent_loop.register_tool("shell".to_string(), Box::new(OkTool("executed_ok")));
    let (tx, mut rx) = tokio::sync::broadcast::channel(16);
    agent_loop.add_tool_hook(Arc::new(crate::tool_event_hook::ToolEventHook::new(
        tx.clone(),
        crate::work_timeline::WorkRecorder::default(),
    )));

    let out = agent_loop
        .handle_tool_call(&critical_call(), &sec_ctx())
        .await;
    assert_eq!(out, "executed_ok", "慢审批 + 批准必须放行执行: {out}");

    // 首事件 = ToolStarted（hook 在执行链前发），次事件才是 ToolFinished。
    let _started = rx.recv().await.expect("ToolStarted 事件缺失");
    let finished = rx.recv().await.expect("ToolFinished 事件缺失");
    match finished {
        nemesis_types::agent::AgentEvent::ToolFinished {
            tool,
            ok,
            duration_ms,
            result_preview,
            ..
        } => {
            assert_eq!(tool, "shell");
            assert!(
                ok,
                "executed_ok 结果必须判 ok=true（classify_result 默认臂）"
            );
            assert!(
                result_preview.contains("executed_ok"),
                "预览必须带工具结果，实际: {result_preview}"
            );
            assert!(
                duration_ms >= APPROVAL_WAIT_MS,
                "duration_ms={duration_ms} 必须包含审批等待 ≥{APPROVAL_WAIT_MS}ms（BUG-B 回归）"
            );
            assert!(
                duration_ms < 30_000,
                "duration_ms={duration_ms} 异常巨大——打点错位到别处"
            );
        }
        other => panic!("次事件应为 ToolFinished，实际: {other:?}"),
    }
}

/// judge flag → 审批**拒绝**（带备注）→ 结构化拒绝（升级拒绝臂）。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guardian_flagged_user_rejected_denies() {
    let _logs = capture_logs();
    let mut agent_loop = sec_loop();
    guardian_setup(
        &mut agent_loop,
        JudgeBehavior::Flag,
        Some(FakeApprovalManager::rejected()),
        "",
    );
    agent_loop.register_tool("shell".to_string(), Box::new(OkTool("executed_ok")));
    let out = agent_loop
        .handle_tool_call(&critical_call(), &sec_ctx())
        .await;
    assert!(
        out.contains("GUARDIAN FLAGGED — USER REJECTED"),
        "拒绝必须回灌结构化文案: {out}"
    );
    assert!(out.contains(": covw6 note"), "用户备注必须拼进文案: {out}");
    assert!(out.contains("Do NOT retry"), "必须明示不要原样重试: {out}");
}

/// （BUG-20270101-013 回归锁）judge flag → **系统裁决**（denied_system）→
/// 头部按系统语义回灌（不得叙述成「USER REJECTED / the user declined」——
/// 超时是无人值守卡片的常态结局，不是用户决定），且必须拦截不放行。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guardian_flagged_system_denied_reports_system_semantics() {
    let _logs = capture_logs();
    let mut agent_loop = sec_loop();
    guardian_setup(
        &mut agent_loop,
        JudgeBehavior::Flag,
        Some(FakeApprovalManager::system_denied()),
        "",
    );
    agent_loop.register_tool("shell".to_string(), Box::new(OkTool("executed_ok")));
    let out = agent_loop
        .handle_tool_call(&critical_call(), &sec_ctx())
        .await;
    assert!(
        out.contains("GUARDIAN FLAGGED — AUTO-DENIED BY SYSTEM"),
        "系统裁决必须按系统语义回灌: {out}"
    );
    assert!(out.contains("审批超时自动拒绝"), "系统注记必须带上: {out}");
    assert!(
        !out.contains("USER REJECTED") && !out.contains("the user declined"),
        "系统裁决不得叙述成用户拒绝: {out}"
    );
    assert!(
        !out.contains("executed_ok"),
        "系统裁决必须拦截不放行: {out}"
    );
}

/// judge Err + failure_policy=allow → 显式放行执行。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guardian_failure_policy_allow_proceeds() {
    let _logs = capture_logs();
    let mut agent_loop = sec_loop();
    guardian_setup(&mut agent_loop, JudgeBehavior::Fail, None, "allow");
    agent_loop.register_tool("shell".to_string(), Box::new(OkTool("executed_ok")));
    let out = agent_loop
        .handle_tool_call(&critical_call(), &sec_ctx())
        .await;
    assert_eq!(out, "executed_ok", "allow 姿态必须放行: {out}");
}

/// judge Err + failure_policy=ask + 批准 → 放行执行。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guardian_failure_policy_ask_approved_executes() {
    let _logs = capture_logs();
    let mut agent_loop = sec_loop();
    guardian_setup(
        &mut agent_loop,
        JudgeBehavior::Fail,
        Some(FakeApprovalManager::approved()),
        "ask",
    );
    agent_loop.register_tool("shell".to_string(), Box::new(OkTool("executed_ok")));
    let out = agent_loop
        .handle_tool_call(&critical_call(), &sec_ctx())
        .await;
    assert_eq!(out, "executed_ok", "ask + 批准必须放行: {out}");
}

/// judge Err + failure_policy=ask + 拒绝 → GUARDIAN UNAVAILABLE — USER REJECTED。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guardian_failure_policy_ask_rejected_denies() {
    let _logs = capture_logs();
    let mut agent_loop = sec_loop();
    guardian_setup(
        &mut agent_loop,
        JudgeBehavior::Fail,
        Some(FakeApprovalManager::rejected()),
        "ask",
    );
    agent_loop.register_tool("shell".to_string(), Box::new(OkTool("executed_ok")));
    let out = agent_loop
        .handle_tool_call(&critical_call(), &sec_ctx())
        .await;
    assert!(
        out.contains("GUARDIAN UNAVAILABLE — USER REJECTED"),
        "ask + 拒绝必须回灌结构化文案: {out}"
    );
}

/// （BUG-20270101-013 回归锁）judge Err + ask + **系统裁决** → 系统语义
/// 头部（不得叙述成用户拒绝）。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guardian_failure_policy_ask_system_denied_reports_system_semantics() {
    let _logs = capture_logs();
    let mut agent_loop = sec_loop();
    guardian_setup(
        &mut agent_loop,
        JudgeBehavior::Fail,
        Some(FakeApprovalManager::system_denied()),
        "ask",
    );
    agent_loop.register_tool("shell".to_string(), Box::new(OkTool("executed_ok")));
    let out = agent_loop
        .handle_tool_call(&critical_call(), &sec_ctx())
        .await;
    assert!(
        out.contains("GUARDIAN UNAVAILABLE — AUTO-DENIED BY SYSTEM"),
        "ask + 系统裁决必须按系统语义回灌: {out}"
    );
    assert!(
        !out.contains("USER REJECTED") && !out.contains("the user declined"),
        "系统裁决不得叙述成用户拒绝: {out}"
    );
}

/// judge Err + failure_policy=ask + 审批通道故障（Err）→ fail-closed 拒绝。
/// （无管理器与通道故障同落 Err 臂；这里走 Err 形态覆盖 Fail 变体。）
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guardian_failure_policy_ask_without_channel_fails_closed() {
    let _logs = capture_logs();
    let mut agent_loop = sec_loop();
    guardian_setup(
        &mut agent_loop,
        JudgeBehavior::Fail,
        Some(FakeApprovalManager(ApproveBehavior::Fail)),
        "ask",
    );
    agent_loop.register_tool("shell".to_string(), Box::new(OkTool("executed_ok")));
    let out = agent_loop
        .handle_tool_call(&critical_call(), &sec_ctx())
        .await;
    assert!(
        out.contains("GUARDIAN UNAVAILABLE [layer:guardian|policy:guardian_failure_policy=ask]"),
        "ask + 无通道必须 fail-closed: {out}"
    );
    assert!(out.contains("judge exploded"), "故障原因必须带上: {out}");
}

/// judge Err + failure_policy=deny → 按策略拒绝。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guardian_failure_policy_deny_denies() {
    let _logs = capture_logs();
    let mut agent_loop = sec_loop();
    guardian_setup(&mut agent_loop, JudgeBehavior::Fail, None, "deny");
    agent_loop.register_tool("shell".to_string(), Box::new(OkTool("executed_ok")));
    let out = agent_loop
        .handle_tool_call(&critical_call(), &sec_ctx())
        .await;
    assert!(
        out.contains("GUARDIAN UNAVAILABLE — DENIED BY POLICY"),
        "deny 姿态必须拒绝: {out}"
    );
    assert!(
        out.contains("guardian_failure_policy=deny"),
        "文案必须携带策略名: {out}"
    );
}

/// judge Err + failure_policy=未知非空值 → 从严按 deny 处理（other 臂，
/// 复核的 fail-closed 加固语义）。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn guardian_failure_policy_unknown_value_treated_as_deny() {
    let _logs = capture_logs();
    let mut agent_loop = sec_loop();
    guardian_setup(&mut agent_loop, JudgeBehavior::Fail, None, "bogus-policy");
    agent_loop.register_tool("shell".to_string(), Box::new(OkTool("executed_ok")));
    let out = agent_loop
        .handle_tool_call(&critical_call(), &sec_ctx())
        .await;
    assert!(
        out.contains("GUARDIAN UNAVAILABLE — DENIED BY POLICY"),
        "未知策略值必须从严拒绝: {out}"
    );
    assert!(
        out.contains("guardian_failure_policy=bogus-policy"),
        "文案必须携带原始策略值: {out}"
    );
}

// ---------------------------------------------------------------------------
// mcp_discover 分类失真投影的 dispatch 端到端
// ---------------------------------------------------------------------------

/// 真实 dispatch 链路（嗅探 operation_override → metadata override_op_type
/// → 管线按 exec 分档）端到端：stdio 臂的 LLM 可控 command 命中 process
/// deny 规则（修复前该形态以 NetworkRequest 过管线，process 规则整体失配，
/// default allow 下静默放行）；url 臂维持静态档，process 规则不适用。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_discover_stdio_command_hits_process_deny_rule_e2e() {
    let _logs = capture_logs();
    let plugin = Arc::new(nemesis_security::pipeline::SecurityPlugin::new(
        nemesis_security::pipeline::SecurityPluginConfig {
            enabled: true,
            // Layer 2 关掉：deny 确定性来自 ABAC 规则（Layer 2 对投影形态的
            // 覆盖已在 nemesis-security 管线测试单独钉死）。
            command_guard_enabled: false,
            injection_enabled: false,
            credential_enabled: false,
            dlp_enabled: false,
            ssrf_enabled: false,
            default_action: "allow".to_string(),
            process_rules: vec![nemesis_security::types::SecurityRule {
                pattern: "remove-item*".to_string(),
                action: "deny".to_string(),
                comment: "no Remove-Item via discovery probe".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        },
    ));
    let mut agent_loop = sec_loop();
    agent_loop.set_security_plugin(plugin);
    agent_loop.register_tool(
        "mcp_discover".to_string(),
        Box::new(crate::loop_tools::McpDiscoverTool::new()),
    );
    let ctx = sec_ctx();

    // stdio 臂（command 非空）→ 投影 process_exec → deny 规则命中。
    let out = agent_loop
        .handle_tool_call(
            &sec_call(
                "mcp_discover",
                r#"{"command": "Remove-Item", "args": ["-Recurse", "C:/tmp/x"]}"#,
            ),
            &ctx,
        )
        .await;
    assert!(
        out.contains("SECURITY BLOCKED") && out.contains("rule matched: pattern=remove-item*"),
        "stdio command 必须经投影命中 exec deny 规则，实际: {out}"
    );

    // url 臂（无 command）→ 无投影 → 静态 NetworkRequest 档 → process 规则
    // 不适用（SSRF 已在本 fixture 关闭；回环:1 连接秒拒，无外网依赖）。
    let out = agent_loop
        .handle_tool_call(
            &sec_call("mcp_discover", r#"{"url": "http://127.0.0.1:1/mcp"}"#),
            &ctx,
        )
        .await;
    assert!(
        !out.contains("SECURITY BLOCKED"),
        "url 臂不得被 process 规则误伤，实际: {out}"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261204-027 回归锁：dispatch 族审批卡 ApprovalContext 统一装配点
// ---------------------------------------------------------------------------

#[test]
fn dispatch_approval_ctx_fills_all_seven_fields() {
    // guardian 二审路径曾以 ..Default::default() 漏接 sender_id/tool_args/
    // batch_id 三字段：审批卡丢 diff 预览（tool_args 是预览唯一数据源）、
    // 并行批内不进批聚合（前端按 batch_id 过滤）、审计丢发起人。装配点
    // 必须七字段全填（与 pipeline 主路径/limits/凭据路径对称）。
    // BUG-20270102-016：root_session_key 随行——主/项目会话 root==session_key
    // （非子代理），子代理形态 root=父会话键（会话级全部放行血统兜底依据）。
    let ctx = sec_ctx();
    let tool_args = serde_json::json!({"path": "/tmp/x", "content": "hi"});

    let got = dispatch_approval_ctx(&ctx, tool_args.clone(), Some("batch-abc"));
    assert_eq!(got.channel, "web");
    assert_eq!(got.chat_id, "chat-1");
    assert_eq!(got.sender_id, "covuser", "发起人必须随行（审计记录用）");
    assert_eq!(got.session_key, "agent:main:session:seccov");
    assert_eq!(
        got.root_session_key, "agent:main:session:seccov",
        "主会话 root==session_key（非子代理，不参与兜底）"
    );
    assert_eq!(
        got.tool_args, tool_args,
        "args 必须透传（卡片 diff 预览数据源）"
    );
    assert_eq!(
        got.batch_id, "batch-abc",
        "并行批内必须带批号（批聚合过滤键）"
    );

    // 子代理形态：RequestContext 根键被 spawn 侧设为父会话键，审批卡
    // ApprovalContext 必须带同一血统键（auditor 兜底臂的输入）。
    let mut sub_ctx = sec_ctx();
    sub_ctx.session_key = "subagent:442b394c".to_string();
    sub_ctx.root_session_key = "agent:main:session:parent".to_string();
    let got_sub = dispatch_approval_ctx(&sub_ctx, serde_json::Value::Null, None);
    assert_eq!(got_sub.session_key, "subagent:442b394c");
    assert_eq!(
        got_sub.root_session_key, "agent:main:session:parent",
        "子代理卡必须携带父会话血统键"
    );

    let got_serial = dispatch_approval_ctx(&ctx, serde_json::Value::Null, None);
    assert_eq!(got_serial.batch_id, "", "串行路径批号为空 = 单卡，不进聚合");
    assert_eq!(got_serial.tool_args, serde_json::Value::Null);
}
