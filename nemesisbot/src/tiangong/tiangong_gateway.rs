//! 天工 gateway 装配桥（tiangong feature，2026-12-03 计划 B2）。
//!
//! 三件事：
//! 1. **LLM 调用器**（`GatewayTiangongInvoker`）：引擎的
//!    [`TiangongLlmInvoker`] 在生产形态的实现——动态 loop 槽
//!    （`Arc<RwLock<Option<Arc<AgentLoop>>>>`，agent 重启自动跟随最新
//!    loop，goals 引擎同款）+ estop 前置闸。调用走
//!    `chore_completion_ex(label="tiangong", …, prefer_small=false)`
//!    ——天工生成走**全局默认模型**（计划拍板 9，评估闸 D-Q5 同语义：
//!    主模型直走不是回落）。chore 的单 prompt API 无 system/user 分槽
//!    ——适配器以 `\n\n---\n\n` 拼接（引擎侧提示词已有角色声明行，
//!    拼接不破坏其语义）。失效分臂（计划 §四）：loop 槽空 / estop 在
//!    冻结期 → `InvokerError::Absent`（任务 paused 不进 gap）；chore
//!    内容性失败 → `Content`（重试 → gap → 兜底轮）。
//! 2. **WSAPI 面适配器**（`TiangongSurfaceAdapter`）：引擎 →
//!    `nemesis_web::handlers::tiangong::TiangongSurface` 窄 trait 槽的
//!    桥（引擎类型住本 bin crate，web crate 无法命名——JSON 进出）。
//! 3. **装配入口**（[`spawn_tiangong_surface`]）：引擎单例 + 重启遗留
//!    running 标 interrupted + SSE 泵（`tiangong_event` → EventHub，
//!    前端天工页消费）+ 面注入。gateway 停机 = 引擎 drop → 泵 recv
//!    返回 None 自然退出（与引擎同生命周期，无常驻孤儿）。

use crate::tiangong::tiangong_engine::{
    GenMode, InvokerError, TaskStatus, TiangongEngine, TiangongEvent, TiangongLlmInvoker,
};
use nemesis_agent::estop::EstopState;
use nemesis_agent::r#loop::AgentLoop;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

/// 动态 loop 槽（goals 引擎同款形态；agent 重启自动跟随最新 loop）。
pub type LoopSlot = Arc<parking_lot::RwLock<Option<Arc<AgentLoop>>>>;

/// 调用器 token 上限（对齐 nemesis-agent aux 杂务通道上限语义
/// `bypass_llm::AUX_TITLE_MAX_TOKENS = 8192`——该常量在私有 mod 内不可跨
/// crate 引用，此处本地钉同值；引擎自身最大单调用 4096，这是防御性钳）。
/// 引擎可向杂务通道请求的最大 max_tokens（封顶引擎侧请求值，防异常值
/// 直透 provider）。盘点分片预算 16384（B4 真仓库试点规模根修——逐目录
/// JSON 输出随目录数线性膨胀，4096/8192 装不下）。
const INVOKER_TOKEN_CAP: u32 = 16_384;

/// 生产 LLM 调用器：动态 loop 槽 + estop。
pub struct GatewayTiangongInvoker {
    loop_slot: LoopSlot,
    estop: Arc<EstopState>,
}

impl TiangongLlmInvoker for GatewayTiangongInvoker {
    fn complete<'a>(
        &'a self,
        system: &'a str,
        user: String,
        max_tokens: u32,
    ) -> Pin<Box<dyn Future<Output = Result<String, InvokerError>> + Send + 'a>> {
        Box::pin(async move {
            // estop 冻结期 = 调用器缺席（引擎 paused 不进 gap；与引擎自身
            // 的 estop 检查点双保险）。
            if self.estop.is_engaged() {
                return Err(InvokerError::Absent);
            }
            let loop_arc = self.loop_slot.read().clone().ok_or(InvokerError::Absent)?;
            // chore 单 prompt API：system + user 拼接（引擎提示词自带角色
            // 声明行，拼接不破坏语义）。
            let prompt = format!("{system}\n\n---\n\n{user}");
            loop_arc
                .chore_completion_ex(
                    "tiangong",
                    prompt,
                    max_tokens.min(INVOKER_TOKEN_CAP),
                    false, // 全局默认模型直走（计划拍板 9；D-Q5 同语义）
                )
                .await
                .map_err(InvokerError::Content)
        })
    }

    /// 留痕用模型名：`chore_completion_ex(.., prefer_small=false)` 走的
    /// 就是 loop 的 active_model（config_watch::resolve_summary_provider
    /// 同源）——留痕记真名，不记「全局默认模型」这种展示标签。
    fn model_name(&self) -> Option<String> {
        let name = self.loop_slot.read().clone().map(|l| l.active_model())?;
        (!name.is_empty()).then_some(name)
    }
}

/// WSAPI 面适配器：引擎 → web crate 窄 trait 槽（JSON 进出）。
pub struct TiangongSurfaceAdapter(pub Arc<TiangongEngine>);

impl nemesis_web::handlers::tiangong::TiangongSurface for TiangongSurfaceAdapter {
    fn list(&self) -> Vec<serde_json::Value> {
        self.0
            .list()
            .iter()
            .map(|p| serde_json::to_value(p).unwrap_or_else(|_| serde_json::json!({})))
            .collect()
    }

    fn generate(&self, code_root: &str, mode: &str) -> Result<(), String> {
        // mode 词表在 handler 侧已拦（full|incremental）；此处兜底映射，
        // 未知值落 full 不可能到达（双闸纪律：cheap 一侧再守一次）。
        let mode = if mode == "incremental" {
            GenMode::Incremental
        } else {
            GenMode::Full
        };
        self.0.generate(code_root, mode)
    }

    fn resume(&self, code_root: &str) -> Result<(), String> {
        self.0.resume(code_root)
    }

    fn cancel(&self, code_root: &str) -> Result<(), String> {
        self.0.cancel(code_root)
    }

    fn status(&self, code_root: &str) -> Result<serde_json::Value, String> {
        let meta = self.0.status_of(code_root)?;
        let is_running = meta.status == TaskStatus::Running.as_str();
        let meta_json = serde_json::to_value(&meta).map_err(|e| format!("meta 序列化失败: {e}"))?;
        Ok(serde_json::json!({ "meta": meta_json, "is_running": is_running }))
    }

    fn history(&self, code_root: &str) -> Result<Vec<serde_json::Value>, String> {
        self.0
            .history_of(code_root)?
            .iter()
            .map(|h| serde_json::to_value(h).map_err(|e| format!("history 序列化失败: {e}")))
            .collect()
    }

    fn backups(&self) -> Result<Vec<serde_json::Value>, String> {
        self.0
            .backups()?
            .iter()
            .map(|b| serde_json::to_value(b).map_err(|e| format!("备份行序列化失败: {e}")))
            .collect()
    }

    fn backup_restore(&self, code_root: &str, archive: &str) -> Result<(), String> {
        self.0.backup_restore(code_root, archive)
    }

    fn backup_delete(&self, archive: &str) -> Result<(), String> {
        self.0.backup_delete(archive)
    }
}

/// 引擎事件 → SSE JSON（`tiangong_event`；kind 词表 = 前端消费契约）。
pub fn event_to_json(ev: &TiangongEvent) -> serde_json::Value {
    match ev {
        TiangongEvent::TaskStarted { code_root, mode } => serde_json::json!({
            "kind": "task_started", "code_root": code_root, "mode": mode,
        }),
        TiangongEvent::PhaseChanged { code_root, phase } => serde_json::json!({
            "kind": "phase_changed", "code_root": code_root, "phase": phase,
        }),
        TiangongEvent::StatusChanged { code_root, status } => serde_json::json!({
            "kind": "status_changed", "code_root": code_root, "status": status,
        }),
        TiangongEvent::FileDone { code_root, path } => serde_json::json!({
            "kind": "file_done", "code_root": code_root, "path": path,
        }),
        TiangongEvent::FileGap {
            code_root,
            path,
            reason,
        } => serde_json::json!({
            "kind": "file_gap", "code_root": code_root, "path": path, "reason": reason,
        }),
        TiangongEvent::Finished {
            code_root,
            version,
            done,
            gap,
        } => serde_json::json!({
            "kind": "finished", "code_root": code_root,
            "version": version, "done": done, "gap": gap,
        }),
        TiangongEvent::Failed { code_root, reason } => serde_json::json!({
            "kind": "failed", "code_root": code_root, "reason": reason,
        }),
    }
}

/// gateway 装配入口（post_agent.rs 调用，gateway 生命周期一次）。
pub fn spawn_tiangong_surface(
    loop_slot: LoopSlot,
    estop: Arc<EstopState>,
    workspace: PathBuf,
    event_hub: Arc<nemesis_web::events::EventHub>,
) {
    let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<TiangongEvent>();
    let engine = Arc::new(TiangongEngine::new(
        workspace,
        Arc::new(GatewayTiangongInvoker {
            loop_slot,
            estop: estop.clone(),
        }),
        estop,
        "全局默认模型".to_string(),
        Some(event_tx),
    ));
    // 重启遗留 running → 诚实标 interrupted（可续跑；计划 §四）。
    let marked = engine.mark_interrupted_on_boot();
    if marked > 0 {
        tracing::info!("[Gateway] tiangong: 重启遗留 running 任务标 interrupted ×{marked}");
    }
    // estop release 自动续跑 watcher（拍板 13：estop 是暂停不是取消）。
    engine.attach_estop_release_watcher();
    // SSE 泵：引擎事件 → EventHub（Dashboard WS push + SSE 事件流同源）。
    // 引擎 drop（gateway 停机）→ recv 返回 None → 泵自然退出。
    tokio::spawn(async move {
        while let Some(ev) = event_rx.recv().await {
            event_hub.publish("tiangong_event", event_to_json(&ev));
        }
    });
    nemesis_web::handlers::tiangong::install_tiangong_surface(Arc::new(TiangongSurfaceAdapter(
        engine,
    )));
    tracing::info!("[Gateway] tiangong engine armed + WSAPI surface installed");
}
