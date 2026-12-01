//! Adapter that exposes the agent-loop's tools through the
//! `nemesis_tools::registry::Tool` trait so the workflow engine's tool node
//! (`RealToolNodeExecutor`) can invoke them.
//!
//! ## Why this exists
//!
//! There are two incompatible `Tool` traits in this codebase:
//! - `crate::r#loop::Tool` — used by the agent loop. `execute(&self, args: &str,
//!   context: &RequestContext) -> Result<String, String>`, no `name()`,
//!   `description()` returns an owned `String`.
//! - `nemesis_tools::registry::Tool` — used by the workflow engine's
//!   `ToolRegistry`. `name() -> &str`, `execute(&self, args: &Value) ->
//!   ToolResult`.
//!
//! They cannot be unified. The workflow tool node (`RealToolNodeExecutor`)
//! holds a `nemesis_tools::registry::ToolRegistry`, and `gateway.rs` created
//! that registry *empty* — so every `tool` node failed with `tool not found`.
//! This adapter bridges the two: it wraps an agent tool and re-exposes it under
//! the nemesis-tools schema, then `gateway` registers the adapted tools into
//! the workflow registry.
//!
//! ## Security
//!
//! The workflow path previously bypassed the 8-layer security pipeline
//! entirely (`nemesis-workflow` has zero references to `nemesis-security`).
//! The adapter runs `SecurityPlugin::execute` — the same rule pipeline the
//! agent path uses, Layers 1-8 including the audit chain (allowed calls are
//! appended too). Behavior on `RequireApproval` is **not** bypassed: the ABAC
//! layer's approval arm calls the shared approval manager synchronously, so
//! in a gateway deployment (WebApprovalManager always mounted) HIGH/CRITICAL
//! operations pop the interactive approval card and block until a verdict or
//! timeout (auto-deny). Two of the three approval-exemption mechanisms apply
//! on this path today — the pattern memory rules (`approval_rules.json`) and
//! the do-not-disturb auto-approve switch — while session-scope allow-all
//! does not yet (the synthetic context below carries an empty session key;
//! execution-context plumbing fills it — see `WorkflowContext` identity).
//!
//! What this path deliberately does NOT carry (agent-loop dispatch-layer
//! gates, all absent here): estop freeze check, `args_validator` schema
//! repair/feedback, `hidden_tools` supply/dispatch gates, model-tier
//! allowlist, and plan-mode write gating — plus the guardian LLM judge.
//! These live in `loop/tool_dispatch.rs`, which workflow tool nodes do not
//! traverse; they are restored at the executor level via the secure-executor
//! closure (see `docs/PLAN` workflow 安全闸补齐计划, batches 3-4).

// Only used inside the `#[cfg(feature = "security")]` execute block below —
// gate the import so security-off builds stay warning-free.
#[cfg(feature = "security")]
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;

use crate::context::RequestContext;
use crate::r#loop::Tool as AgentTool;

/// Synthetic request context used when invoking agent tools from a workflow.
///
/// v1 limitation: the adapter is constructed once at registration time, and
/// `nemesis_tools::Tool::execute(&self, args)` does not receive per-call
/// workflow context (node id / execution id / trigger user). We therefore
/// synthesize a static context. The security check operates on `tool_name +
/// args` (the actual operation), which is what matters. Note the
/// `ToolRegistry::execute_with_full_context` side-channel is NOT a viable
/// route here: it keys context by tool name (concurrent calls to the same
/// tool overwrite each other) and this adapter never reads it. The real fix
/// is execution-context identity via `WorkflowContext` (per-execution), fed
/// through the secure-executor closure — see `docs/PLAN` workflow 安全闸补齐
/// 计划, batch 2.
fn workflow_request_context() -> RequestContext {
    RequestContext::new("workflow", "workflow", "workflow", "workflow")
}

/// Adapter wrapping an agent-loop tool as a `nemesis_tools::registry::Tool`.
pub struct AgentToolAdapter {
    name: String,
    description: String,
    inner: Arc<dyn AgentTool>,
    #[cfg(feature = "security")]
    security: Option<Arc<nemesis_security::pipeline::SecurityPlugin>>,
}

impl AgentToolAdapter {
    /// Wrap a single agent tool. The agent `Tool` trait has no `name()`, so the
    /// outer HashMap key (the tool name) is passed in explicitly.
    #[cfg(feature = "security")]
    pub fn new(
        name: String,
        inner: Arc<dyn AgentTool>,
        security: Option<Arc<nemesis_security::pipeline::SecurityPlugin>>,
    ) -> Arc<Self> {
        let description = inner.description();
        Arc::new(Self {
            name,
            description,
            inner,
            security,
        })
    }

    #[cfg(not(feature = "security"))]
    pub fn new(name: String, inner: Arc<dyn AgentTool>) -> Arc<Self> {
        let description = inner.description();
        Arc::new(Self {
            name,
            description,
            inner,
        })
    }
}

#[async_trait]
impl nemesis_tools::registry::Tool for AgentToolAdapter {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn parameters(&self) -> serde_json::Value {
        // The agent tool already returns an OpenAI-compatible JSON Schema
        // (e.g. write_file's `{type:object, properties:{path,content},
        // required:[path,content]}`). so forward it verbatim.
        self.inner.parameters()
    }

    async fn execute(&self, args: &serde_json::Value) -> nemesis_tools::types::ToolResult {
        // 8-layer security pipeline (same as the agent path: rule layers +
        // audit chain + the ABAC approval arm, which pops the interactive
        // card via the shared approval manager on RequireApproval — see the
        // module docs). `execute` auto-allows when security is disabled or
        // the tool is unknown to the classifier, so this never spuriously
        // blocks benign/unknown tools.
        #[cfg(feature = "security")]
        {
            if let Some(ref security) = self.security {
                let invocation = nemesis_security::types::ToolInvocation {
                    tool_name: self.name.clone(),
                    args: args.clone(),
                    user: "workflow".to_string(),
                    source: "workflow".to_string(),
                    metadata: HashMap::new(),
                };
                // BUG-20261119-199：审批等待在 auditor 内同步阻塞（最长
                // 300s，模块文档自证 ask 臂「block until a verdict」是既定
                // 语义）——裸调占死 tokio worker（dispatch 主路径
                // tool_dispatch.rs 修过的同一问题：并行批 N 张卡 = N 个
                // worker 饿死；current_thread runtime 上 WebApprovalManager
                // 的 block_in_place 还会 panic）。包 spawn_blocking 出
                // worker 线程，阻塞语义不变。
                let (allowed, deny) = {
                    let tracked_security = std::sync::Arc::clone(security);
                    let tracked_invocation = invocation.clone();
                    tokio::task::spawn_blocking(move || {
                        tracked_security.execute(&tracked_invocation)
                    })
                    .await
                    .unwrap_or_else(|e| {
                        (
                            false,
                            Some(nemesis_security::types::DenyInfo {
                                layer: "runtime",
                                policy: "spawn_blocking".to_string(),
                                summary: format!("security check aborted: {e}"),
                                suggestion: None,
                            }),
                        )
                    })
                };
                if !allowed {
                    // (devtool-upgrade): structured DenyInfo —
                    // layer/policy 落日志，summary 原文 + suggestion 进结果。
                    let info = deny.unwrap_or_else(|| nemesis_security::types::DenyInfo {
                        layer: "unknown",
                        policy: "security_pipeline".to_string(),
                        summary: "operation denied by security policy".to_string(),
                        suggestion: None,
                    });
                    tracing::warn!(
                        tool = %self.name,
                        layer = info.layer,
                        policy = %info.policy,
                        reason = %info.summary,
                        "[WorkflowToolAdapter] Security blocked tool"
                    );
                    // Mirror the agent path's explicit prefix so the failure
                    // reason is unambiguous in the workflow node result.
                    let suggestion_line = info
                        .suggestion
                        .as_deref()
                        .map(|s| {
                            format!(
                                "
建议：{s}"
                            )
                        })
                        .unwrap_or_default();
                    return nemesis_tools::types::ToolResult::error(&format!(
                        "⛔ SECURITY BLOCKED [layer:{}|policy:{}] — The security policy denied this operation: {}{}",
                        info.layer, info.policy, info.summary, suggestion_line
                    ));
                }
            }
        }

        // The agent trait takes a JSON string of args.
        let args_str = match serde_json::to_string(args) {
            Ok(s) => s,
            Err(e) => {
                return nemesis_tools::types::ToolResult::error(&format!(
                    "failed to serialize tool args: {}",
                    e
                ));
            }
        };

        // Inject synthetic channel/chat_id for context-aware tools (message,
        // spawn, cluster_rpc,...). No-op for tools that don't override
        // `set_context`.
        let ctx = workflow_request_context();
        self.inner.set_context(&ctx.channel, &ctx.chat_id);

        match self.inner.execute(&args_str, &ctx).await {
            Ok(output) => nemesis_tools::types::ToolResult::success(&output),
            Err(err) => nemesis_tools::types::ToolResult::error(&err),
        }
    }
}

#[cfg(test)]
mod tests;
