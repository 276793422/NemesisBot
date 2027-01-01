//! 原生插件 UI 直调数据面桥（P0.7 基建通用化 Batch 1）。
//!
//! nemesis-web `plugins.native.*` WSAPI（[`nemesis_web::handlers::plugins_native`]）
//! 与 gateway 装配态之间的注入反转桥（`plugins.native.status` 状态面 /
//! plugins_ui providers 同款纪律）——信任阶梯、作用域预筛、dispatch 瀑布
//! 路由、审计 attrib 全在此，web 侧零业务逻辑。
//!
//! ## 三层信任阶梯（P0.7 拍板③）
//!
//! - **签名 Valid**（编译期根锚验签，装载闸裁定）→ 自声明静默信：
//!   `ui_tool_scope` 预筛生效——声明 operation_type 超出声明范围的工具
//!   直拒（不付安全管线成本）；
//! - **签名异常/Dormant + 用户本启动内显式信任**（Dashboard CRITICAL
//!   审批卡 → 内存态信任位，跨启动不持久）→ 同 Valid；
//! - **签名异常 + 未信任** → **无预筛**（自声明不可信——read 钳制是
//!   空话，operation_type 同为自声明），每次调用走完整安全管线裁决。
//!
//! 路由纪律：`ui-direct` 通道进 AgentLoop dispatch 瀑布
//! （estop/hidden/Plan/安全 8 层/审批卡/guardian 全生效；两道 tier 闸
//! 豁免——拍板⑤：人类直调不是模型选型）。调用身份 attrib
//!（caller/plugin/ui_trust）append 进 `ToolInvocation.metadata`——审计链
//! 与审批卡可辨触发源头与信任态。

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use nemesis_agent::context::RequestContext;
use nemesis_plugin::UiToolScope;
use tracing::info;
// warn 唯一消费点 audit_trust 在 security 门内（trust manager 依赖
// security）——消费方对称门控（security-off 裁剪态无此告警面）。
#[cfg(feature = "security")]
use tracing::warn;

use crate::native_plugin_loader;
use crate::plugins::native_plugins::GateSignature;

/// gateway 级 loop 动态解析槽（`board_moderator_loop` 同款形态：外层是
/// 注入的 holder Arc——写者唯一 = AgentLoopServiceAdapter，agent 重启后
/// 解析到最新 loop；停机窗口槽空诚实拒，绝不打死旧实例）。经
/// [`inject_dispatcher`] 装配期注入一次。
static LOOP_HOLDER: parking_lot::RwLock<
    Option<Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>>,
> = parking_lot::RwLock::new(None);

/// 注入直调数据面（gateway 装配点，恒调用——与 security/feature 无关）：
/// 存 loop holder + 装 web 侧闭包。幂等（后写覆盖，闭包无状态读静态）。
pub fn inject_dispatcher(
    loop_ref: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
) {
    *LOOP_HOLDER.write() = Some(loop_ref);
    nemesis_web::handlers::plugins_native::set_native_call(Arc::new(|call| {
        Box::pin(run_native_ui_call(call))
            as Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send>>
    }));
    info!("[NativeUi] UI 直调数据面已注入（plugins.native.call）");
}

/// 直调闭包主体：ladder 裁决 + dispatch 瀑布路由。
async fn run_native_ui_call(
    call: nemesis_web::handlers::plugins_native::NativeUiCall,
) -> Result<serde_json::Value, String> {
    let Some(loop_arc) = LOOP_HOLDER.read().clone().and_then(|h| h.read().clone()) else {
        return Err("agent loop unavailable (shutting down?)".to_string());
    };
    // 插件快照 + 工具描述符查找（裸名 → 描述符；全名按前缀拼——与
    // cabi_tool_bridge::register_native_plugin_tools 同一拼接纪律）。
    let Some(plugin) = native_plugin_loader::loaded(&call.plugin) else {
        return Err(format!("plugin not loaded: {}", call.plugin));
    };
    let Some(desc) = plugin.tools.iter().find(|d| d.name == call.tool) else {
        return Err(format!(
            "tool '{}' is not declared by plugin '{}' (np_tools_list)",
            call.tool, call.plugin
        ));
    };
    let full_name = format!("{}_{}", plugin.prefix, desc.name);

    // 信任阶梯：自声明可否静默采信（拍板③）。
    let (declarations_trusted, trust_label) = match &plugin.signature {
        GateSignature::Valid => (true, "valid-signature"),
        _ if nemesis_web::handlers::plugins_native::ui_trusted(&call.plugin) => {
            (true, "user-trusted")
        }
        _ => (false, "untrusted"),
    };
    // 作用域预筛只在声明可信时生效。无 UI 面的插件无声明范围 → read
    // 缺省（与 UiToolScope 反序列化缺省同口径：最保守）。
    if declarations_trusted {
        let scope = plugin
            .ui
            .as_ref()
            .map(|f| f.manifest.ui_tool_scope)
            .unwrap_or(UiToolScope::Read);
        if !scope.allows(&desc.operation_type) {
            return Err(format!(
                "tool '{}' (operation_type={}) exceeds plugin '{}' declared ui_tool_scope={} — UI direct call refused",
                call.tool,
                desc.operation_type,
                call.plugin,
                scope.as_str()
            ));
        }
    }

    // dispatch 瀑布路由（args_validator 臂含——handle_tool_call_with_attrib
    // 面向程序化调用方，校验收在入口）。
    let arguments = serde_json::to_string(&call.args.unwrap_or(serde_json::json!({})))
        .map_err(|e| format!("failed to serialize tool args: {e}"))?;
    let tool_call = nemesis_agent::types::ToolCallInfo {
        id: uuid::Uuid::new_v4().to_string(),
        name: full_name,
        arguments,
    };
    let ctx = RequestContext::new(
        "ui-direct",
        &format!("plugin-ui:{}", call.plugin),
        "plugin-ui",
        &format!("ui-native:{}", call.plugin),
    );
    let attrib = vec![
        ("caller".to_string(), call.caller.to_string()),
        ("plugin".to_string(), call.plugin.clone()),
        ("ui_trust".to_string(), trust_label.to_string()),
    ];
    let result = loop_arc
        .handle_tool_call_with_attrib(&tool_call, &ctx, 0, &attrib)
        .await;
    if nemesis_agent::turn_guard::tool_result_indicates_error(&result) {
        return Err(result);
    }
    // 工具结果串 → JSON（非 JSON 文本包 content——诚实原文不丢）。
    Ok(serde_json::from_str(&result).unwrap_or_else(|_| serde_json::json!({ "content": result })))
}

// ---------------------------------------------------------------------------
// 信任管理面（security cfg——审批卡/审计链依赖 security 装配）
// ---------------------------------------------------------------------------

/// 注入信任管理面（gateway 装配点，security feature + security_plugin 在位
/// 时调用；缺席 = trust 槽空，WSAPI 诚实报「未注入」）。
#[cfg(feature = "security")]
pub fn inject_trust_manager(
    web_mgr: Arc<crate::approval::web_approval::WebApprovalManager>,
    security: Arc<nemesis_security::pipeline::SecurityPlugin>,
) {
    nemesis_web::handlers::plugins_native::set_native_trust(Arc::new(
        move |plugin: String, trusted: bool| {
            let web_mgr = web_mgr.clone();
            let security = security.clone();
            Box::pin(async move { manage_trust(&web_mgr, &security, &plugin, trusted).await })
                as Pin<Box<dyn Future<Output = Result<serde_json::Value, String>> + Send>>
        },
    ));
    info!("[NativeUi] 信任管理面已注入（plugins.native.trust）");
}

/// 信任决策主体：撤销直落位；授予走 CRITICAL 审批卡（永不进 always-allow
/// 规则表——save_always_rule 对 CRITICAL 非 exec 类恒 None）。全部结局落
/// 审计链台账。
#[cfg(feature = "security")]
async fn manage_trust(
    web_mgr: &Arc<crate::approval::web_approval::WebApprovalManager>,
    security: &nemesis_security::pipeline::SecurityPlugin,
    plugin: &str,
    trusted: bool,
) -> Result<serde_json::Value, String> {
    // 撤销臂：定义内结局不审批——直接落位 + 审计留痕。
    if !trusted {
        let was = nemesis_web::handlers::plugins_native::ui_trusted(plugin);
        nemesis_web::handlers::plugins_native::set_ui_trusted(plugin, false);
        audit_trust(
            security,
            plugin,
            if was { "allow" } else { "no-op" },
            &format!("信任撤销（本启动内有效位清位；此前信任={was}）"),
        );
        return Ok(serde_json::json!({
            "plugin": plugin,
            "trusted": false,
            "reason": "revoked",
        }));
    }

    // 授予臂：先看装载态与签名裁定。
    let signature_valid =
        native_plugin_loader::loaded(plugin).map(|p| matches!(p.signature, GateSignature::Valid));
    match signature_valid {
        Some(true) => {
            // 签名 Valid 本就静默信自声明——信任位无意义，诚实告知。
            audit_trust(
                security,
                plugin,
                "no-op",
                "签名 Valid 插件自声明已默认静默信，无需信任位",
            );
            return Ok(serde_json::json!({
                "plugin": plugin,
                "trusted": true,
                "reason": "signature-valid",
            }));
        }
        Some(false) => {}
        None => return Err(format!("plugin not loaded: {plugin}")),
    }

    // CRITICAL 审批卡（plugins.install 同款 spawn_blocking 桥——
    // request_approval_sync 阻塞语义，异步上下文不得内联等待）。
    let reason = format!(
        "插件「{plugin}」签名异常或无密码学背书，请求信任其自声明：\
         ui_tool_scope 作用域预筛将按插件声明采信（本启动内有效，重启后重新裁决）。\
         风险：签名不可验的代码其声明面不可信，信任后预筛放行的调用不再走逐次人工裁决\
        （安全 8 层管线仍然每次全跑）。"
    );
    let mgr = web_mgr.clone();
    let request_id = format!("plugin-trust-{}", uuid::Uuid::new_v4());
    let target = plugin.to_string();
    let wait = tokio::task::spawn_blocking(move || {
        use nemesis_security::auditor::ApprovalManager as _;
        mgr.request_approval_sync(
            &request_id,
            "plugin.trust",
            &target,
            "CRITICAL",
            &reason,
            300,
        )
    })
    .await
    .map_err(|e| format!("审批任务失败: {e}"))?;
    match wait {
        Ok(verdict) if verdict.approved => {
            nemesis_web::handlers::plugins_native::set_ui_trusted(plugin, true);
            audit_trust(
                security,
                plugin,
                "allow",
                "用户经 Dashboard 审批卡授予信任（CRITICAL 卡；本启动内有效）",
            );
            Ok(serde_json::json!({
                "plugin": plugin,
                "trusted": true,
                "reason": "approved",
            }))
        }
        Ok(verdict) => {
            // BUG-20270101-013：空注记系统裁决按系统语义兜底，不伪造「用户拒绝」。
            let note = verdict
                .note
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| {
                    if verdict.system {
                        "信任审批卡由系统裁决（超时/清理），非用户显式拒绝".to_string()
                    } else {
                        "用户拒绝了信任请求".to_string()
                    }
                });
            audit_trust(security, plugin, "deny", &format!("信任审批被拒：{note}"));
            Ok(serde_json::json!({
                "plugin": plugin,
                "trusted": false,
                "reason": "denied",
            }))
        }
        Err(e) => {
            audit_trust(security, plugin, "error", &format!("审批请求失败：{e}"));
            Err(format!("审批请求失败: {e}"))
        }
    }
}

/// 信任决策审计（append_direct_audit_event 单点；审计链未启用/追加失败 =
/// None → tracing warn 兜底可见性，不丢事件）。
#[cfg(feature = "security")]
fn audit_trust(
    security: &nemesis_security::pipeline::SecurityPlugin,
    plugin: &str,
    decision: &str,
    reason: &str,
) {
    let recorded = security.append_direct_audit_event(
        "plugin_trust",
        "",
        "dashboard",
        "ui-direct",
        plugin,
        decision,
        reason,
    );
    if recorded.is_none() {
        warn!(
            "[NativeUi] plugin_trust 事件未入审计链（未启用或追加失败）——tracing 兜底: \
             plugin={plugin} decision={decision} reason={reason}"
        );
    }
}
