// ---------------------------------------------------------------------------
// Gateway 桥接/适配器件（审批闸、guardian 二审、弹窗/集群/workflow 桥）
// ---------------------------------------------------------------------------

// Arc 消费者：GatewayMemoryGate / GatewayLlmJudge / ApprovalPopupAdapter
// （security 家族门）、ClusterResultPersisterAdapter / BusToClusterAdapter
// （cluster 门）、GatewayAgentRunner（workflow 门）——随门收放。
#[cfg(any(feature = "cluster", feature = "security", feature = "workflow"))]
use std::sync::Arc;
// 裸 info!/warn! 仅 ApprovalPopupAdapter（desktop+security 门）消费。
#[cfg(all(feature = "desktop", feature = "security"))]
use tracing::{info, warn};

// ---------------------------------------------------------------------------
// Plugin window management via ProcessManager
// ---------------------------------------------------------------------------

/// Check if plugin-ui library exists in the `plugins/` directory next to the executable.
///
/// （devtool-upgrade）：审批弹窗被 WebApprovalManager（Dashboard 审批卡）
/// 同构替换，本函数仅剩 ApprovalPopupAdapter（同样停用）消费——非测试构建下
/// dead。恢复弹窗：gateway 装配块里把 `web_mgr` 换回
/// `Arc::new(ApprovalPopupAdapter::new(process_manager.clone()))` 即可。
#[cfg(all(feature = "desktop", feature = "security"))]
#[allow(dead_code)]
pub(crate) fn plugin_ui_library_exists() -> bool {
    nemesis_utils::find_plugin_library("plugin_ui").is_some()
}

/// Adapter bridging the agent's memory write/forget gate to the interactive
/// approval popup. When attached, agent `memory_store`/`memory_forget` calls pop
/// up an approval dialog; approval is never bypassed by YOLO/auto. Denies on
/// timeout/error so a memory write never silently succeeds unapproved.
///
/// （二轮复评）：实现体只依赖 `Arc<dyn ApprovalManager>`（security）
/// 与 memory trait，零 desktop 依赖——cfg 门从 desktop+memory+security 收窄为
/// memory+security（memory+security 无 desktop 的裁剪组合此前编译失败）。
/// memory-without-security 组合无审批闸（本结构体不编译；调用点另有 security
/// 外层闸），见 scripts/customize/features.toml memory 条目注记。
#[cfg(all(feature = "memory", feature = "security"))]
pub(crate) struct GatewayMemoryGate {
    source: GatewayApprovalSource,
}

/// 审批 manager 来源：装配期已持有时用 `Direct`（主/集群 loop——它们的构建
/// 点在 runtime 审批装配之后或按任务惰性构建）；构建点先于填槽时用 `Slot`
/// （boot 期项目 loop—— 真机实测：`ProjectLoops starting` 07:10:58.499
/// 早于 `Approval manager wired`.669 约 170ms，构建期急读必空 = 闸静默缺席）。
#[cfg(all(feature = "memory", feature = "security"))]
enum GatewayApprovalSource {
    Direct(Arc<dyn nemesis_security::auditor::ApprovalManager>),
    Slot(nemesis_agent::loop_tools::ApprovalManagerSlot),
}

#[cfg(all(feature = "memory", feature = "security"))]
impl GatewayMemoryGate {
    // pub(crate)（ASM-02）：cluster loop 装配点（agent_factory）复用同一闸
    // ——审批闸此前只接主 loop，集群 loop 的 memory_store/forget 缺省放行。
    pub(crate) fn new(approval: Arc<dyn nemesis_security::auditor::ApprovalManager>) -> Self {
        Self {
            source: GatewayApprovalSource::Direct(approval),
        }
    }

    /// 槽版（延迟解析）：approve 时点才读槽。boot 期构建的 loop（项目 loop
    /// start_all 形态）构建期槽尚空，急读 = 闸静默缺席；延迟到调用时点槽已
    /// 填齐。槽仍空（审批装配缺席/失败）= deny（fail-closed）——闸已显式
    /// 挂上却无应答者，放行即静默绕过审批语义。
    pub(crate) fn from_slot(slot: nemesis_agent::loop_tools::ApprovalManagerSlot) -> Self {
        Self {
            source: GatewayApprovalSource::Slot(slot),
        }
    }

    /// Request interactive approval. Returns true only if explicitly approved.
    /// Runs the blocking `request_approval_sync` on a spawn_blocking thread (it
    /// spawns a popup child process and waits for the user).
    ///
    /// 免打扰（Part 2）：开关开 = 无人值守下 memory 写/删
    /// 卡 30s 即 deny 的真实卡点消除——直接放行（memory 非安装类，走「所有
    /// 审批 ask 自动批准」语义；审计留痕在 approve 时 INFO 一条）。
    async fn request(&self, operation: &str, preview: &str) -> bool {
        if nemesis_web::handlers::security::approval_auto_state().is_some_and(|s| s.enabled()) {
            tracing::info!(
                "[MemoryGate] auto-approve on: {} auto-approved (unattended mode)",
                operation
            );
            return true;
        }
        let am = match &self.source {
            GatewayApprovalSource::Direct(a) => a.clone(),
            GatewayApprovalSource::Slot(slot) => match slot.read().clone() {
                Some(a) => a,
                None => {
                    tracing::warn!(
                        "[MemoryGate] {} denied: approval manager 槽为空（审批装配缺席？）",
                        operation
                    );
                    return false;
                }
            },
        };
        let operation = operation.to_string();
        let preview = preview.to_string();
        let req_id = uuid::Uuid::new_v4().to_string();
        match tokio::task::spawn_blocking(move || {
            am.request_approval_sync(&req_id, &operation, "memory", "MEDIUM", &preview, 30)
        })
        .await
        {
            Ok(Ok(v)) => v.approved,
            _ => false, // denied / expired / errored → treat as not approved
        }
    }
}

#[cfg(all(feature = "memory", feature = "security"))]
#[async_trait::async_trait]
impl nemesis_memory::memory_tools::MemoryApprovalGate for GatewayMemoryGate {
    async fn approve_store(&self, preview: &str) -> bool {
        self.request("memory_store", preview).await
    }
    async fn approve_forget(&self, preview: &str) -> bool {
        self.request("memory_forget", preview).await
    }
}

/// skills install 装前审批门（槽适配版）——BUG-20261227-066。
///
/// 工厂默认闸：build_agent_loop 挂进 SharedResources.skills_install_gate_slot
/// （`skills.install_approval` 显式 false 时工厂不挂——槽空 = installer 缺省
/// AlwaysAllowGate，显式关卡全形态生效）。gateway 主流程在 init_agent 之后以
/// LateWebSkillsGate 覆写同一槽（先建槽后填，晚填可见），网关审批卡行为不变；
/// headless（run / ACP / mcp-serve）无 gateway 覆写，本闸留场。
///
/// 旧装配缺口：填槽唯一位点在 gateway.rs，headless 槽恒空 → installer 落
/// AlwaysAllowGate **自动批准**——同族「无审批面」条件在其余各面全部
/// fail-closed（LateWebSkillsGate 未 bind = deny / skill_manage require_approval
/// 无 manager = 拒写 / memory 闸 BUG-20261227-065 槽空 = deny），唯工具面
/// headless fail-open：远程内容零人工裁决直入 skills/（重启即被 loader 加载）。
/// decide 时点读 approval_slot（from_slot 延迟解析，构建期槽空合法）：槽空 =
/// deny fail-closed + WARN（诚实指向 CLI 替代路径）；槽有 manager（ACP
/// wire_approval_bridge 预填 AcpApprovalManager）= 审批卡路由编辑器
/// permission。与 LateWebSkillsGate 同判：安装类不设 auto-approve /「总是
/// 允许」臂（复查 #12——每次安装保持人工裁决，unattended auto-approve 不适用）。
#[cfg(feature = "security")]
pub(crate) struct GatewaySkillsInstallGate {
    approval_slot: nemesis_agent::loop_tools::ApprovalManagerSlot,
    timeout_secs: u64,
}

#[cfg(feature = "security")]
impl GatewaySkillsInstallGate {
    /// 槽版（延迟解析）：decide 时点才读 approval_slot。
    pub(crate) fn from_slot(
        approval_slot: nemesis_agent::loop_tools::ApprovalManagerSlot,
    ) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            approval_slot,
            timeout_secs: 300,
        })
    }
}

#[cfg(feature = "security")]
#[async_trait::async_trait]
impl nemesis_skills::install_gate::InstallGate for GatewaySkillsInstallGate {
    async fn decide(
        &self,
        plan: &nemesis_skills::install_gate::InstallPlan,
    ) -> nemesis_skills::install_gate::InstallDecision {
        use nemesis_skills::install_gate::InstallDecision;
        let am = match self.approval_slot.read().clone() {
            Some(a) => a,
            None => {
                tracing::warn!(
                    "[SkillsGate] install denied: approval manager 槽为空（审批装配缺席？headless 形态请用 CLI `nemesisbot skills install --yes`）"
                );
                return InstallDecision::Deny {
                    reason: "技能安装审批门未装配（headless 运行态无审批面）：运行期安装不可用；\
                             可改用 CLI `nemesisbot skills install --yes`（磁盘形态，重启后生效）"
                        .to_string(),
                };
            }
        };
        let plan = plan.clone();
        let timeout_secs = self.timeout_secs;
        let wait = tokio::task::spawn_blocking(move || {
            let request_id = format!("skills-install-{}", uuid::Uuid::new_v4());
            am.request_approval_sync(
                &request_id,
                "skills.install",
                &plan.source,
                "HIGH",
                &plan.summary(),
                timeout_secs,
            )
        })
        .await;
        match wait {
            Ok(Ok(verdict)) if verdict.approved => InstallDecision::Approve,
            Ok(Ok(verdict)) => InstallDecision::Deny {
                // BUG-20270101-013：空注记系统裁决按系统语义兜底，不伪造「用户拒绝」。
                reason: verdict
                    .note
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| {
                        if verdict.system {
                            "安装审批卡由系统裁决（超时/清理），非用户显式拒绝".to_string()
                        } else {
                            "用户拒绝了安装".to_string()
                        }
                    }),
            },
            Ok(Err(e)) => InstallDecision::Deny {
                reason: format!("审批请求失败: {e}"),
            },
            Err(e) => InstallDecision::Deny {
                reason: format!("审批任务失败: {e}"),
            },
        }
    }

    fn name(&self) -> &str {
        "slot-approval"
    }
}

/// LLM safety judge (guardian) backed by a gateway-owned LLM provider. One
/// stateless `chat()` call per audit — 独立提示词点，绝不进 agent 流程（无
/// session、无历史、无工具）。请求构造 = 固定审计宪法 system prompt（编译期
/// 常量，条条相同 → prompt cache 全命中）+ 仅命令本体的 user message（
/// `<command>` 分隔符包裹，零任务信息零历史——无上下文是宪法，见
/// nemesis-security::guardian 模块文档）。
/// 覆盖由 `guardian_mode` 闸控制（默认 off 不装配）；模型走
/// `agents.small_model` 杂务通道（未配置回落主模型 + warn）。
#[cfg(feature = "security")]
pub(crate) struct GatewayLlmJudge {
    pub(crate) provider: Arc<dyn nemesis_providers::router::LLMProvider>,
    pub(crate) model: String,
}

#[cfg(feature = "security")]
#[async_trait::async_trait]
impl nemesis_security::guardian::LlmJudge for GatewayLlmJudge {
    async fn judge(
        &self,
        req: &nemesis_security::guardian::JudgeRequest,
    ) -> Result<nemesis_security::guardian::JudgeVerdict, String> {
        // 工具名 + 管线危级是命令的元数据（非任务上下文），帮助 judge 理解
        // 它在审什么形态（delete_file 的 args 是路径，exec 的 args 是命令）。
        let user = format!(
            "工具：{}\n管线危险级别：{}\n\n<command>\n{}\n</command>\n\n请审计上述命令，立即输出 JSON 结论。",
            req.action, req.risk_level, req.command
        );
        let messages = vec![
            nemesis_providers::types::Message {
                role: "system".into(),
                content: nemesis_security::guardian::GUARDIAN_PROMPT
                    .to_string()
                    .into(),
                tool_calls: vec![],
                tool_call_id: None,
                timestamp: None,
                reasoning_content: None,
                extra: std::collections::HashMap::new(),
            },
            nemesis_providers::types::Message {
                role: "user".into(),
                content: user.into(),
                tool_calls: vec![],
                tool_call_id: None,
                timestamp: None,
                reasoning_content: None,
                extra: std::collections::HashMap::new(),
            },
        ];
        let opts = nemesis_providers::types::ChatOptions {
            temperature: Some(0.0),
            // 结论本身是极小 JSON，但思考型模型（GLM 系默认开思考）的思考
            // token 与正文共享 max_tokens 预算——256 全被思考烧掉后正文为空，
            // parse_verdict 报「no opening brace」（真模型验证实证）。
            // 与 bypass_llm::AUX_SUMMARY_MAX_TOKENS 2048→8192 同类修复：给足
            // 思考余量，非思考模型不受影响（结论仍按宪法要求保持极小）。
            max_tokens: Some(4096),
            top_p: None,
            stop: None,
            reasoning_effort: None,
            per_request_extra_body: None,
            extra: std::collections::HashMap::new(),
        };
        let resp = self
            .provider
            .chat(&messages, &[], &self.model, &opts)
            .await
            .map_err(|e| format!("guardian LLM call failed: {}", e))?;
        nemesis_security::guardian::parse_verdict(&resp.content)
    }
}

/// #50 出侧语义风险审查器（W5 2026-12-05）——guardian judge 的出侧孪生：
/// 同款网关持有 provider + 一次无状态 `chat()` 调用 + 固定宪法 system
/// prompt（prompt cache 全命中）+ `<response>` 包裹内容的 user message
///（零对话零任务——审查器不得臆测「回复是否在服务任务」，见
/// nemesis-security::output_review 模块文档）。模型与 guardian judge 同走
/// `resolve_guardian_judge_lane` 三级阶梯（agents.guardian_model →
/// agents.small_model → 主模型）。批 2 2026-12-06 类目化：system prompt
/// 装配期定死在 [`Self::system_prompt`]（全类目常量形态或
/// `output_review_prompt(active)` 子集形态，见 [`attach_output_reviewer`]）
/// ——构造后不再变（单实例生命周期内 prompt cache 仍全命中）。
// security × compliance 双闸（批 0 编译裁剪）：output_review 模块与
// OUTPUT_REVIEW_PROMPT 均属合规增强包射程。
#[cfg(all(feature = "security", feature = "compliance"))]
pub(crate) struct GatewayOutputReviewer {
    pub(crate) provider: Arc<dyn nemesis_providers::router::LLMProvider>,
    pub(crate) model: String,
    /// 审查宪法（装配期组装）：全类目 = OUTPUT_REVIEW_PROMPT 常量；子集 =
    /// output_review_prompt(active)。字段化后 review() 不再直读常量。
    pub(crate) system_prompt: String,
}

#[cfg(all(feature = "security", feature = "compliance"))]
#[async_trait::async_trait]
impl nemesis_security::output_review::OutputReviewer for GatewayOutputReviewer {
    async fn review(
        &self,
        req: &nemesis_security::output_review::OutputReviewRequest,
    ) -> Result<nemesis_security::output_review::OutputReviewVerdict, String> {
        let user = format!(
            "<response>\n{}\n</response>\n\n请审查上述回复，立即输出 JSON 结论。",
            req.content
        );
        let messages = vec![
            nemesis_providers::types::Message {
                role: "system".into(),
                content: self.system_prompt.clone().into(),
                tool_calls: vec![],
                tool_call_id: None,
                timestamp: None,
                reasoning_content: None,
                extra: std::collections::HashMap::new(),
            },
            nemesis_providers::types::Message {
                role: "user".into(),
                content: user.into(),
                tool_calls: vec![],
                tool_call_id: None,
                timestamp: None,
                reasoning_content: None,
                extra: std::collections::HashMap::new(),
            },
        ];
        let opts = nemesis_providers::types::ChatOptions {
            temperature: Some(0.0),
            // 同 guardian judge：思考型模型的思考 token 与正文共享
            // max_tokens 预算（GLM 系默认开思考，256 全烧思考后正文为空
            // 实证）——给足思考余量，非思考模型不受影响。
            max_tokens: Some(4096),
            top_p: None,
            stop: None,
            reasoning_effort: None,
            per_request_extra_body: None,
            extra: std::collections::HashMap::new(),
        };
        let resp = self
            .provider
            .chat(&messages, &[], &self.model, &opts)
            .await
            .map_err(|e| format!("output review LLM call failed: {}", e))?;
        nemesis_security::output_review::parse_output_verdict(&resp.content)
    }
}

/// #50 类目化（批 2 2026-12-06）：出侧审查器装配**单一归宿**——此前只有
/// gateway runtime 本地 loop 一处装配（runtime.rs output attach 块已删）；
/// 本函数下沉后由各 AgentLoop 装配点（agent_factory main/cluster 两工厂）
/// 在 security 装配段内调用，五入口（gateway 本地 loop / 集群 worker /
/// headless run / ACP / REPL）同源生效——集群 worker 以前吃不到（gateway
/// 私有），现在同闸同款。
///
/// 流程：开关闸 `output_semantic_review`（缺省 false = 早退，**不 resolve
/// lane 零成本**）→ lane 三级阶梯 resolve 一次 → 类目子集读
/// `output_review_categories()`（security_setup 已裁决：未知 id 已丢、
/// 空 = 全类目常量形态、非空 = output_review_prompt 组装）→ 构造
/// reviewer 注入 plugin。审查器构造缺席（lane 恒有主模型回落，防御臂）
/// = 不可能路径，不再保留旧 WARN 臂。
#[cfg(all(feature = "security", feature = "compliance"))]
pub(crate) fn attach_output_reviewer(
    plugin: &nemesis_security::pipeline::SecurityPlugin,
    cfg: &nemesis_config::Config,
    home: &std::path::Path,
    main_provider: Arc<dyn nemesis_providers::router::LLMProvider>,
    main_model: &str,
) {
    if !plugin.output_semantic_review() {
        info!(
            "[Gateway] Output semantic reviewer NOT attached (default off); set \"output_semantic_review\": true in config.security.json to enable the final-response semantic risk review"
        );
        return;
    }
    let (review_provider, review_model, review_source) =
        crate::security::security_setup::resolve_guardian_judge_lane(
            cfg,
            home,
            main_provider,
            main_model,
        );
    let active = plugin.output_review_categories();
    let (system_prompt, categories_note) = if active.is_empty() {
        (
            nemesis_prompts::output_review::OUTPUT_REVIEW_PROMPT.to_string(),
            "all".to_string(),
        )
    } else {
        let ids: Vec<&str> = active.iter().map(String::as_str).collect();
        let note = ids.join(",");
        (
            nemesis_prompts::output_review::output_review_prompt(&ids),
            note,
        )
    };
    plugin.set_output_reviewer(Arc::new(GatewayOutputReviewer {
        provider: review_provider,
        model: review_model,
        system_prompt,
    }));
    info!(
        "[Gateway] Output semantic reviewer attached (policy:output_semantic_review, model={}, categories={})",
        review_source, categories_note
    );
}

/// Adapter connecting ProcessManager to the security auditor's ApprovalManager trait.
///
/// When a tool call triggers an "ask" security rule, the auditor calls
/// `request_approval_sync()` which spawns an approval popup child process
/// via ProcessManager and blocks until the user responds.
///
/// **（devtool-upgrade）已停用**：审批交互同构替换为
/// `crate::approval::web_approval::WebApprovalManager`（Dashboard 审批卡，SSE +
/// WSAPI approval.respond），全平台可用。恢复方法：gateway 装配块（"Wire up
/// ApprovalManager" 注释处）把 web_mgr 换回
/// `Arc::new(ApprovalPopupAdapter::new(process_manager.clone()))`；本结构体
/// 与 `plugin_ui_library_exists` 一并恢复使用。测试（gateway/tests.rs、
/// r9_live_tests.rs）仍直接构造它，保留编译。
#[cfg(all(feature = "desktop", feature = "security"))]
#[allow(dead_code)]
pub(crate) struct ApprovalPopupAdapter {
    process_manager: Arc<nemesis_desktop::process::ProcessManager>,
}

#[cfg(all(feature = "desktop", feature = "security"))]
#[allow(dead_code)]
impl ApprovalPopupAdapter {
    pub(crate) fn new(pm: Arc<nemesis_desktop::process::ProcessManager>) -> Self {
        Self {
            process_manager: pm,
        }
    }
}

/// BUG-20261117-070 同族：审批桥两段等待预算（子进程等待 +10s / 主线程
/// 收口 +15s 让位）。config.security.json `approval_timeout_seconds` 是
/// 仅 0 值守卫、无上界钳制的 u64——裸 `+ N` debug panic / release 回绕
/// 成极小值（审批卡瞬间假超时）。saturating_add；纯函数便于单测
/// （弹窗路径 headless 不可达，dll 早退分支挡在算术之前）。
#[cfg(all(feature = "desktop", feature = "security"))]
pub(super) fn approval_bridge_budgets(timeout_secs: u64) -> (u64, u64) {
    (
        timeout_secs.saturating_add(10),
        timeout_secs.saturating_add(15),
    )
}

#[cfg(all(feature = "desktop", feature = "security"))]
impl nemesis_security::auditor::ApprovalManager for ApprovalPopupAdapter {
    fn is_running(&self) -> bool {
        true
    }

    fn request_approval_sync(
        &self,
        request_id: &str,
        operation: &str,
        target: &str,
        risk_level: &str,
        reason: &str,
        timeout_secs: u64,
    ) -> Result<nemesis_security::auditor::ApprovalVerdict, String> {
        use nemesis_security::auditor::ApprovalVerdict;
        // Check if plugin-ui library exists. If not, reject immediately —
        // we cannot show an approval popup without the UI plugin, and
        // allowing the operation without user confirmation is unsafe.
        if !plugin_ui_library_exists() {
            let label = nemesis_utils::plugin_library_label();
            warn!(
                "[Gateway] Approval rejected: plugin-ui {} not found (operation={}, target={}, risk={}). \
                 Cannot show approval popup — denying by default.",
                label, operation, target, risk_level
            );
            return Ok(ApprovalVerdict::denied());
        }

        let data = serde_json::json!({
            "request_id": request_id,
            "operation": operation,
            "operation_name": operation,
            "target": target,
            "risk_level": risk_level,
            "reason": reason,
            "timeout_seconds": timeout_secs.max(30),
            "context": {},
            "timestamp": chrono::Local::now().timestamp(),
        });

        info!(
            "[Gateway] Requesting approval popup: operation={}, target={}, risk={}",
            operation, target, risk_level
        );

        let (_child_id, result_rx) = self
            .process_manager
            .spawn_child("approval", &data)
            .map_err(|e| format!("spawn_child failed: {}", e))?;

        let result_rx = result_rx.ok_or("no result channel")?;

        // The oneshot receiver is async but we're in a sync context.
        // Use a dedicated thread with its own tokio runtime to wait for the result.
        let (tx, rx) = std::sync::mpsc::channel::<Result<serde_json::Value, String>>();
        let wait_secs = approval_bridge_budgets(timeout_secs).0;
        std::thread::spawn(move || {
            let rt = tokio::runtime::Runtime::new().unwrap();
            let result = rt.block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(wait_secs), result_rx).await
            });
            match result {
                Ok(Ok(value)) => {
                    let _ = tx.send(Ok(value));
                }
                Ok(Err(_)) => {
                    let _ = tx.send(Err("channel closed".to_string()));
                }
                Err(_) => {
                    let _ = tx.send(Err("timeout".to_string()));
                }
            }
        });

        // Block until the user responds or timeout
        let recv_secs = approval_bridge_budgets(timeout_secs).1;
        match rx.recv_timeout(std::time::Duration::from_secs(recv_secs)) {
            Ok(Ok(value)) => {
                let action = value
                    .get("action")
                    .and_then(|v| v.as_str())
                    .unwrap_or("rejected");
                info!(
                    "[Gateway] Approval result: action={} for request_id={}",
                    action, request_id
                );
                if action == "approved" {
                    Ok(ApprovalVerdict::approved())
                } else {
                    Ok(ApprovalVerdict::denied())
                }
            }
            Ok(Err(e)) => {
                warn!("[Gateway] Approval channel error: {}", e);
                // BUG-20261210-004：通道错误 = 未获用户决定，note 归因不得
                // 伪装用户拒绝。BUG-20261221-022：denied_system——审计链
                // 如实归因系统裁决，不再套「User rejected」基座串。
                Ok(nemesis_security::auditor::ApprovalVerdict::denied_system(
                    format!("no user decision: approval popup channel error ({e}) (fail-closed)"),
                ))
            }
            Err(_) => {
                warn!("[Gateway] Approval timeout after {}s", timeout_secs);
                // BUG-20261210-004：超时归因「未获用户裁决」，对齐
                // web/channel 桥 timed out 话术（同族三桥一致）。
                // BUG-20261221-022：denied_system 同上。
                Ok(nemesis_security::auditor::ApprovalVerdict::denied_system(
                    format!(
                        "no user decision: approval popup timed out after {timeout_secs}s (fail-closed)"
                    ),
                ))
            }
        }
    }
}

/// Bridge adapter connecting Cluster to Forge's ClusterForgeBridge trait.
///
/// ** 诚实形态**：集群侧 reflection 分享/拉取的 RPC 通路至今未实现
/// ——此前本 adapter 把「未实现」伪装成「启用但无数据」：`share_reflection`
/// 返回 `Ok(0)`（0 个对端）、远端查询返回空数组、`is_cluster_enabled()` 恒
/// `true`。上层据此把静默失败当成功（forge.rs share 循环连 warn 都不打），
/// 运维无法区分「对端没有 reflection」与「桥根本不通」。现各方法返回明确
/// `Err`、`is_cluster_enabled()` 如实 `false`——上层全部有现成处理路径：
/// share Err → forge.rs 循环 `warn!` 继续；forge_tools 上浮「Share failed」；
/// syncer fetch 透传 Err。语义对齐 forge disabled 形态的 `NoOpBridge`。
///
/// 真实双节点 reflection 流（cluster RPC handler + 远端 store 读写）作为
/// 独立 feature 另行排期；实现时把下面的 TODO 落地为真实调用。
#[cfg(all(feature = "cluster", feature = "forge"))]
pub(crate) struct ClusterForgeBridgeAdapter {
    node_id: String,
}

#[cfg(all(feature = "cluster", feature = "forge"))]
impl ClusterForgeBridgeAdapter {
    pub(crate) fn new(node_id: String) -> Self {
        Self { node_id }
    }
}

#[cfg(all(feature = "cluster", feature = "forge"))]
#[async_trait::async_trait]
impl nemesis_forge::bridge::ClusterForgeBridge for ClusterForgeBridgeAdapter {
    async fn share_reflection(&self, report_json: serde_json::Value) -> Result<usize, String> {
        // TODO(cluster-reflection): 集群 RPC 通路实现后在此调用远端
        // reflection 写入，返回实际接收节点数。当前未实现 → 诚实 Err，
        // 不伪装成「已分享给 0 个对端」。
        let _ = report_json;
        Err("cluster reflection bridge is not implemented (report not shared)".to_string())
    }

    async fn get_remote_reflections(&self) -> Result<Vec<serde_json::Value>, String> {
        // TODO(cluster-reflection): 实现后转发远端 reflection 查询。
        Err("cluster reflection bridge is not implemented".to_string())
    }

    async fn get_online_peers(&self) -> Result<Vec<String>, String> {
        // TODO(cluster-reflection): 实现后返回在线对端节点 ID 列表。
        Err("cluster reflection bridge is not implemented".to_string())
    }

    fn local_node_id(&self) -> &str {
        &self.node_id
    }

    fn is_cluster_enabled(&self) -> bool {
        // reflection 桥不通 = 对 forge 而言集群分享能力不可用（与
        // NoOpBridge 同语义）；集群本身（RPC/任务派发/续行）不受此
        // 字段影响——它只被 forge 侧消费。
        false
    }
}

// ---------------------------------------------------------------------------
// Cluster adapter types
// ---------------------------------------------------------------------------

/// Adapter: Cluster result store → TaskResultPersister trait.
///
// Bridges the cluster's TaskResultStore to PeerChatHandler's
/// TaskResultPersister interface.
#[cfg(feature = "cluster")]
pub(crate) struct ClusterResultPersisterAdapter {
    pub(crate) result_store: Arc<nemesis_cluster::task_result_store::TaskResultStore>,
    pub(crate) node_id: String,
    /// 执行档案发件箱（看板项目档案 goal）。board feature 形态才
    /// 装配；None = 终态钩子 no-op（on_task_terminal 默认实现兜底）。
    pub(crate) outbox: Option<Arc<nemesis_cluster::outbox::TransferOutbox>>,
    /// worker 侧档案工作副本根（`<workspace>`；变更集组装定位 exec
    /// 目录用）。outbox 未装配时永不消费。
    pub(crate) workspace: Option<std::path::PathBuf>,
    /// 测试同步点：线程化终态钩子的 join 句柄（仅 test 构建持有——生产
    /// 编译零字段零开销）。测试 join 等钩子落地后再断言磁盘终态，不靠
    /// sleep 猜时序。
    #[cfg(test)]
    pub(crate) test_join: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>>,
}

#[cfg(feature = "cluster")]
impl nemesis_cluster::rpc::peer_chat_handler::TaskResultPersister
    for ClusterResultPersisterAdapter
{
    fn set_running(&self, task_id: &str, _source_node: &str) {
        // Mark as running with a placeholder result
        self.result_store.store_success(
            task_id,
            "peer_chat",
            serde_json::json!({
                "status": "running",
                "from": self.node_id,
            }),
        );
    }

    fn set_result(
        &self,
        task_id: &str,
        status: &str,
        response: &str,
        error: &str,
        _source_node: &str,
    ) -> Result<(), String> {
        if status == "error" {
            self.result_store.store_failure(task_id, "peer_chat", error);
        } else {
            // 键归一：恢复轮询的 query_task_result handler
            // 读 "response"（与 peer_chat_callback 信封同键）；旧值 "content"
            // 曾导致查询恢复拿到空回复。
            self.result_store.store_success(
                task_id,
                "peer_chat",
                serde_json::json!({
                    "response": response,
                    "from": self.node_id,
                }),
            );
        }
        Ok(())
    }

    fn delete(&self, task_id: &str) -> Result<(), String> {
        // 修复：旧实现是 no-op（注释谎称 "TaskResultStore doesn't
        // have a delete method"——remove() 明明存在）。后果：回调成功后
        // set_running 占位文件永留 rpc_cache/results/，7 天 TTL 才清扫。
        self.result_store.remove(task_id);
        Ok(())
    }

    /// 任务终态钩子：执行档案入发件箱（回调成功与否无关——档案
    /// 推送不依赖 A 端是否收到本轮结果；source 为空时 enqueue 诚实拒绝）。
    /// 档案工作副本在场 = 先全树 diff 组装变更集随行入队（保序：
    /// 合并不可能抢在交付前）；入队失败保留现场（启动清扫重试）。
    ///
    /// 执行线程化（BUG-20261113-152）：finish_task_exec = 树杀（taskkill
    /// 慢机单发秒级）+ 150ms 句柄窗 + 全树 diff 组装——调用线程是 tokio
    /// worker（peer_chat_handler send_callback_or_persist 直调，async 上下
    /// 文），同步执行会阻塞 worker 数秒并拖累同 worker 的定时器/IO 任务。
    /// 兜底清扫（exec_workspace spawn_periodic_residual_sweep）同活早已
    /// 专用线程化，终态钩子主路径补齐同款治理。并发形态不变：钩子与
    /// sweep 本就跨线程并存，`.assembling-*` 标记 + 发件箱幂等闸既有防御
    /// 照旧；档案推送本就是 best-effort + 启动清扫兜底，effectual 语义不受
    /// 异步化影响。spawn 失败（线程资源耗尽）= 诚实降级回当前线程同步
    /// 执行，不丢钩子。
    fn on_task_terminal(&self, task_id: &str, source_node_id: &str) {
        let Some(ob) = &self.outbox else { return };
        let Some(ws) = self.workspace.as_deref() else {
            // 无工作副本 = 纯记录交付（轻活），当前线程直调。
            if let Err(e) = ob.enqueue(task_id, source_node_id) {
                tracing::warn!(task_id = %task_id, "[Transfer] 执行档案入队失败: {e}");
            }
            return;
        };
        let run = |ob: &Arc<nemesis_cluster::outbox::TransferOutbox>,
                   ws: &std::path::Path,
                   task_id: &str,
                   source: &str| {
            match nemesis_cluster::exec_workspace::finish_task_exec(ws, ob, task_id, source) {
                Ok(true) => return, // 档案管线已处理（变更集随行或零差异）
                Ok(false) => {}     // 无工作副本/sidecar → 非档案管线
                Err(e) => {
                    tracing::warn!(
                        task_id = %task_id,
                        "[Transfer] 变更集组装/入队失败（现场保留，启动清扫重试）: {e}"
                    );
                    return;
                }
            }
            if let Err(e) = ob.enqueue(task_id, source) {
                tracing::warn!(task_id = %task_id, "[Transfer] 执行档案入队失败: {e}");
            }
        };
        let task_id_owned = task_id.to_string();
        let handle = std::thread::Builder::new()
            .name(format!("task-terminal-{task_id_owned}"))
            .spawn({
                let ob = Arc::clone(ob);
                let ws = ws.to_path_buf();
                let source = source_node_id.to_string();
                move || run(&ob, &ws, &task_id_owned, &source)
            });
        match handle {
            Ok(h) => {
                #[cfg(test)]
                self.test_join.lock().unwrap().push(h);
                #[cfg(not(test))]
                drop(h);
            }
            Err(e) => {
                tracing::warn!(
                    task_id = %task_id,
                    error = %e,
                    "[Transfer] 终态钩子线程 spawn 失败，回退同步执行"
                );
                run(ob, ws, task_id, source_node_id);
            }
        }
    }
}

/// Adapter: nemesis_bus::MessageBus → Cluster's MessageBus trait.
///
/// Translates Cluster's BusInboundMessage to nemesis_types::InboundMessage
/// and publishes on the real message bus.
#[cfg(feature = "cluster")]
pub(crate) struct BusToClusterAdapter {
    pub(crate) bus: Arc<nemesis_bus::MessageBus>,
}

#[cfg(feature = "cluster")]
impl nemesis_cluster::cluster::MessageBus for BusToClusterAdapter {
    fn publish_inbound(&self, msg: nemesis_cluster::cluster::BusInboundMessage) {
        // class 归属点（msg_class 单轨 2026-11-21）：BusInboundMessage
        // 全量流量 = 集群续行回灌（sender 形态 `cluster_continuation:
        // {task_id}`，gate 闸顶前缀臂消费）——continuation() 构造器烤死
        // Continuation 类；sender 前缀由 cluster 侧给定，channel/chat_id
        // 按桥接来源回填（构造器缺省 system/空不符）。
        let mut inbound = nemesis_types::channel::InboundMessage::continuation(
            msg.sender_id,
            String::new(),
            msg.content,
        )
        .with_metadata_map(
            // 透传结构化元数据（cluster_continuation 的 status /
            // source_node / error）——AgentLoop 续行拦截依赖这些字段。
            msg.metadata,
        );
        inbound.channel = msg.channel;
        inbound.chat_id = msg.chat_id;
        self.bus.publish_inbound(inbound);
    }

    // 二层根修：透传真实总线的入站订阅者计数（publish 前就绪探测）。
    fn inbound_receiver_count(&self) -> usize {
        self.bus.inbound_receiver_count()
    }
}

// ---------------------------------------------------------------------------
// GatewayAgentRunner — bridges workflow `agent` nodes to the live AgentLoop
// ---------------------------------------------------------------------------

/// Adapter that lets workflow `agent` nodes drive the gateway's AgentLoop
/// without `nemesis-workflow` needing to depend on `nemesis-agent` (which
/// would pull in a huge transitive dependency closure).
///
/// Session keys are namespaced as `workflow:{agent_id}` so that workflow
/// sessions stay isolated from human user sessions in the SessionStore.
///
/// `tools_used` is currently always empty: the public AgentLoop entry point
/// only returns the final response string. If/when we surface tool-call
/// events, this struct can be extended to capture them without breaking the
/// trait contract.
///
/// Loop 解析走 gateway 级动态槽（BUG-20261108-012）：agent stop→start 重建
/// 后解析到最新 loop（旧 persona/工具面不残留）；槽空 = agent 停机窗口，
/// 诚实报错（此前静态绑定初始 Arc——重启后打死旧实例）。
#[cfg(feature = "workflow")]
pub(crate) struct GatewayAgentRunner {
    loop_ref: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
}

#[cfg(feature = "workflow")]
impl GatewayAgentRunner {
    pub(crate) fn new(
        loop_ref: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    ) -> Self {
        Self { loop_ref }
    }

    /// 解析当前主 loop：None = agent 停机窗口（stop 后 / start 前）。
    pub(crate) fn resolve_loop(&self) -> Result<Arc<nemesis_agent::r#loop::AgentLoop>, String> {
        self.loop_ref.read().clone().ok_or_else(|| {
            "agent 已停止（agent loop 停机窗口），workflow agent 节点无法执行".to_string()
        })
    }
}

#[cfg(feature = "workflow")]
#[async_trait::async_trait]
impl nemesis_workflow::nodes::AgentRunner for GatewayAgentRunner {
    async fn run_direct(
        &self,
        prompt: &str,
        agent_id: &str,
        max_turns: u32,
        model: Option<&str>,
    ) -> Result<nemesis_workflow::nodes::AgentRunResult, String> {
        // Note: max_turns is currently applied via AgentLoop's own config at
        // construction time. Once we add a per-call override on AgentLoop
        // (e.g. `process_direct_with_options`), this runner should respect
        // it explicitly to prevent runaway workflow agent loops.
        let _ = max_turns;
        // Same applies to model: AgentLoop currently uses its configured
        // default. Log when a override is requested but cannot be honored so
        // the silent-drop pattern from (form collecting model that
        // backend ignored) stays visible.
        if let Some(m) = model {
            tracing::warn!(
                model = %m,
                agent_id = %agent_id,
                "workflow `agent` node requested model override but AgentLoop does not yet support per-call model switching; using default"
            );
        }

        let session_key = format!("workflow:{}", agent_id);
        let agent_loop = self.resolve_loop()?;
        let response = agent_loop.process_direct(prompt, &session_key).await?;

        Ok(nemesis_workflow::nodes::AgentRunResult {
            response,
            tools_used: Vec::new(),
        })
    }
}

// cov_tests 消费 nemesis_cluster（TaskResultPersister trait 等）——cluster
// 关（如 iotsmall）时随 feature 一起退出测试编译面。
#[cfg(all(test, feature = "cluster"))]
mod cov_tests;
