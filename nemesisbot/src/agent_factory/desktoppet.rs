// ---------------------------------------------------------------------------
// 桌宠专属 loop 装配（批 3 角色层 L1；计划真相源
// `docs/PLAN/2026-12-20_桌宠对话通道计划.md` §5）。
// ---------------------------------------------------------------------------

//! `channels.desktoppet.persona_dir` 非空时，桌宠会话
//! （session_key 前缀 `desktoppet:`）路由到独立 AgentLoop——人设从
//! persona 目录四件套读（IDENTITY/SOUL/USER/AGENT），工具面收敛为
//! 对话体白名单（拍板 7）。空串 = L0：桌宠会话落主 loop，本模块不装配。
//!
//! 装配纪律（与 L6++ 项目 loop 同源）：共享 estop/安全 8 层/
//! SessionStore（`build_agent_loop_from_spec` 统一构造链自带）；persona
//! 目录缺失或缺件 = 诚实降级主 loop + WARN（不启动失败）。生效时机 =
//! gateway 重启（一期不做热重载，与 persona 目录改动重启生效同源）。
//!
//! 路由隔离：bus 是 broadcast——主桥（`AgentLoopServiceAdapter`）与
//! 本路由任务并存订阅，隔离靠「主桥 skip 谓词 + 本任务丢弃非桌宠
//! 消息」互补过滤（项目调度器同款纪律）。skip 谓词在装配点（
//! `post_agent.rs`）按装配结果扩展桌宠前缀臂；装配失败/降级 L0 时
//! 谓词不含桌宠臂，消息照常进主 loop——两层口径天然一致。

use std::path::Path;
use std::sync::Arc;

use nemesis_types::channel::InboundMessage;

/// 桌宠会话 session_key 前缀（通道侧 `SESSION_KEY = "desktoppet:main"`
/// 同前缀——路由按前缀匹配而非精确等值，兼容未来桌宠多会话扩展）。
pub(crate) const DESKTOPPET_SESSION_PREFIX: &str = "desktoppet:";

/// 路由纯函数：session_key 是否桌宠会话（主桥 skip 臂与本路由任务的
/// 单一裁决点——两侧必须同源调用本函数，防窗口期双输/双消费）。
pub(crate) fn is_desktoppet_session(session_key: &str) -> bool {
    session_key.starts_with(DESKTOPPET_SESSION_PREFIX)
}

/// 桌宠行为契约尾注（拍板 3 配套）：追加到专属 loop system prompt
/// 尾部（spec.prompt_suffix）。say 动作保留给面板/工具面场景（工具
/// 描述已说明），对话框呈现由通道自动转发，模型无需也不应重复发言。
pub(crate) const DESKTOPPET_PROMPT_SUFFIX: &str = "# 桌宠对话窗契约\n\
    你的回复会显示在桌宠对话框中，不要调用 say 动作重复发言；动作与情绪表达用 desktoppet_act 工具配合（对话为主体，动作点缀，不要每轮都调用）。";

/// 工具白名单（拍板 7：桌宠角色是对话体不是执行体）。
///
/// - `desktoppet_query` / `desktoppet_act`：桌宠状态查询与动作（唯一
///   写面，present 桌宠本身）；`desktoppet_launch` / `desktoppet_quit`
///   **不在名单**——唤出/关闭是人的操作（工具描述明文），不给 agent。
/// - `web_search` / `web_fetch`：联网查询。
/// - `memory_search` / `memory_list`：记忆只读（store/forget 不给——
///   记忆写入走主会话人工确认面）。
/// - 基础对话无需工具；exec/文件写/进程/集群等一概不在名单。
///
/// 白名单经 `set_tool_policy_allow` 直挂 loop 槽（供给闸 + dispatch 闸
/// 双闸每回合现读）；工具未注册（feature 裁剪/插件缺席）时名单条目
/// 自然落空，不炸装配。
const DESKTOPPET_TOOL_ALLOW: &[&str] = &[
    "desktoppet_query",
    "desktoppet_act",
    "web_search",
    "web_fetch",
    "memory_search",
    "memory_list",
];

/// persona 四件套文件名（计划 §5.2 口径；ContextBuilder 身份装配根
/// 读 IDENTITY/SOUL/USER/AGENT）。
const PERSONA_REQUIRED_FILES: [&str; 4] = ["IDENTITY.md", "SOUL.md", "USER.md", "AGENT.md"];

/// persona 目录四件套齐全校验（缺一 = L1 不装配，诚实降级 L0）。
fn persona_complete(dir: &Path) -> bool {
    PERSONA_REQUIRED_FILES.iter().all(|f| dir.join(f).is_file())
}

/// 桌宠专属 loop 句柄（路由任务句柄 + 入站发送端）。gateway 停机时
/// loop 随进程退出终结（tokio runtime drop abort 后台任务）——一期
/// 无独立 stop 面（通道 stop 只关 TCP 连接，loop 留守无消息流）。
pub(crate) struct DesktoppetLoopHandle {
    #[allow(dead_code)]
    pub(crate) loop_arc: Arc<nemesis_agent::r#loop::AgentLoop>,
    // 持有即保活（mpsc 第三副本；前两份在 reinject 槽与路由任务）——
    // 一期无 gateway 侧直注入消费面，留作 stop/注入面的未来锚点。
    #[allow(dead_code)]
    pub(crate) inbound_tx: tokio::sync::mpsc::Sender<InboundMessage>,
    #[allow(dead_code)]
    route_task: tokio::task::JoinHandle<()>,
}

/// bus inbound 订阅 → 桌宠前缀转发的路由循环体（独立成函数供回归测试）。
///
/// Lagged 臂必须入账：bus 全订阅端记账纪律（`record_inbound_lagged`，
/// BUG-20261117-076 同族；见 bus 模块字段注释契约）——本任务消费全部
/// 广播消息（非桌宠丢弃），突发下与其他订阅端同样可能被环形缓冲覆盖。
async fn route_desktoppet_inbound(
    mut rx: tokio::sync::broadcast::Receiver<InboundMessage>,
    tx: tokio::sync::mpsc::Sender<InboundMessage>,
    bus: Arc<nemesis_bus::MessageBus>,
) {
    loop {
        match rx.recv().await {
            Ok(msg) => {
                if !is_desktoppet_session(&msg.session_key) {
                    continue; // 非桌宠消息：主桥消费，这里丢弃
                }
                if tx.send(msg).await.is_err() {
                    // loop 已死（gateway 停机窗口）——路由任务退役。
                    tracing::warn!("[DesktoppetLoop] 入站通道关闭，路由任务退役");
                    break;
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                // 接收侧真实丢失计入 bus 指标（BUG-20261226-023：旧形态只
                // warn 不入账——lagged_inbound 指标少计，076 同族断档）。
                bus.record_inbound_lagged(n);
                tracing::warn!("[DesktoppetLoop] 路由 lagged by {n} message(s)");
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
        }
    }
}

/// L1 装配入口（gateway 启动期一次）。
///
/// 双闸：`channel_enabled`（`channels.desktoppet.enabled`——通道关时
/// 桌宠无对话流，L1 loop 空转无意义）+ `persona_dir` 非空。任一不满足
/// = None/L0（persona_dir 空且通道关时静默；persona_dir 非空但通道关
/// 时也静默——配置了角色但没开通道，不建空转 loop）。
pub(crate) fn maybe_build_desktoppet_loop(
    shared: &Arc<super::SharedResources>,
    persona_dir: &str,
    session_store: Arc<nemesis_agent::session::SessionStore>,
    bus: &Arc<nemesis_bus::MessageBus>,
    channel_enabled: bool,
) -> Option<DesktoppetLoopHandle> {
    if !channel_enabled {
        return None;
    }
    if persona_dir.trim().is_empty() {
        return None; // L0：主 loop 口吻（静默，非异常路径）
    }
    let dir = std::path::PathBuf::from(persona_dir.trim());
    if !dir.is_dir() || !persona_complete(&dir) {
        tracing::warn!(
            persona_dir = %persona_dir,
            "[DesktoppetLoop] persona 目录缺失或缺件（需 IDENTITY/SOUL/USER/AGENT 四件套）— 诚实降级主 loop 口吻（L0）"
        );
        return None;
    }
    // 执行根锚主 workspace：桌宠对话是 bot 本域对话（围栏/指令链/
    // spill 与主会话同源），persona 目录只接管身份装配根。
    let spec = super::AgentLoopSpec {
        exec_root: shared.workspace_dir(),
        display_name: "desktoppet".to_string(),
        checkpoint_key: "desktoppet".to_string(),
        // persona 目录是 bot 管理/用户配置的身份资产（记录形态同款
        // 信任起点——verbatim）。
        instructions_trusted: true,
        memory_namespace: String::new(),
        // 桌宠 loop 不是 agents 表记录，无常驻解析谓词。
        persistent_resolve: None,
        tier: String::new(), // 全局默认模型（拍板：桌宠对话=主对话体验）
        tool_policy_hidden: Vec::new(),
        tool_policy_allow: DESKTOPPET_TOOL_ALLOW
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        persona_dir: Some(dir),
        browser_profile: None,
        agent_home: None,
        extra_dirs: Vec::new(),
        loop_origin: "desktoppet".to_string(),
        prompt_suffix: DESKTOPPET_PROMPT_SUFFIX.to_string(),
    };
    let loop_arc = match super::build_agent_loop_from_spec(shared, &spec, session_store) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "[DesktoppetLoop] 专属 loop 构建失败 — 诚实降级主 loop 口吻（L0）"
            );
            return None;
        }
    };
    // per-loop mpsc + reinject tx（queue-drain 回灌同一条路；项目 loop
    // 同款形态）。
    let (inbound_tx, inbound_rx) = tokio::sync::mpsc::channel(1024);
    loop_arc.set_reinject_tx(inbound_tx.clone());
    let loop_for_task = loop_arc.clone();
    tokio::spawn(async move {
        loop_for_task.run_bus_arc(inbound_rx).await;
    });
    // 路由任务：bus inbound 订阅 → 桌宠前缀转发（其余丢弃——主桥消费）。
    let rx = bus.subscribe_inbound();
    let route_task = tokio::spawn(route_desktoppet_inbound(
        rx,
        inbound_tx.clone(),
        Arc::clone(bus),
    ));
    tracing::info!(
        persona_dir = %persona_dir,
        tools = DESKTOPPET_TOOL_ALLOW.len(),
        "[DesktoppetLoop] 桌宠专属 loop 已装配（L1；persona 目录改动重启生效）"
    );
    Some(DesktoppetLoopHandle {
        loop_arc,
        inbound_tx,
        route_task,
    })
}

#[cfg(test)]
mod tests;
