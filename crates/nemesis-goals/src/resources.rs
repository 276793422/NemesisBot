//! 会话资源盘点 provider——goals（目标系统，资源看板类目「目标」）。
//!
//! 设计真相源：`docs/REPORT/2026-11-17_会话资源盘点看板计划.md`（§3 聚合
//! 协议）+ `docs/REPORT/2026-11-16_目标系统计划.md`（goals 数据模型）。
//! 数据源 = `<workspace>/config/goals.json` 注册表（单一真相源），collect
//! 现场读盘按 `session_key` 过滤——provider 零状态（nemesis-loop 的
//! DurableLoopsResourceProvider 同构先例）。
//!
//! ⚠ 与 `durable_loops`（自配速循环，nemesis-loop）是**两个引擎**：
//! 本类目 = goals 目标系统（goal.md + 评估闸 DONE/CONTINUE）；
//! durable_loops = cron 自唤醒循环（loops/{id}.json）。2026-12-15 起
//! 「目标」显示名归 goals，durable_loops 更名「自配速目标」消歧义——
//! 两引擎接线缺口（goals 落地未接资源面板）同期收口。

use crate::store::load_registry;
use nemesis_types::resources::{CategoryView, GlobalResourceProvider, ProviderMeta, ResourceCtx};
use serde_json::json;

/// 目标（goals 目标系统）provider——零状态，读盘即所得。
pub struct GoalsResourceProvider;

impl GoalsResourceProvider {
    pub fn new() -> Self {
        Self
    }
}

impl Default for GoalsResourceProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl GlobalResourceProvider for GoalsResourceProvider {
    fn meta(&self) -> ProviderMeta {
        // order 79：紧贴 durable_loops(80) 之前——「目标」在上、「自配速
        // 目标」在下，语义近邻成对呈现。
        ProviderMeta::new("goals", "目标", 79, false)
    }

    fn collect(&self, ctx: &ResourceCtx) -> CategoryView {
        // 注册表文件不存在 = 该 workspace 从未建过 goal——load_registry
        // 返回空表，与「空表」同落 Empty（语义同为无）；损坏 = Err 透传
        // Unavailable 诚实报错（不静默吞）。
        let entries = match load_registry(ctx.workspace_root) {
            Ok(v) => v,
            Err(e) => return CategoryView::unavailable(format!("注册表读取失败：{e}")),
        };
        let mut rows = Vec::new();
        let mut total = 0usize;
        let mut active = 0usize;
        for e in entries {
            if e.session_key != ctx.session_key {
                continue;
            }
            total += 1;
            // active 对全部匹配条目统计（rows 只是展示截断窗——截断后再
            // 数会把窗口外活跃目标漏成 0；durable_loops 同款纪律）。
            if !e.status.is_terminal() {
                active += 1;
            }
            if rows.len() < 5 {
                rows.push(json!({
                    "id": e.id,
                    "status": e.status.as_str(),
                    "created_by": e.created_by.as_str(),
                    "rounds_used": e.rounds_used,
                    "max_rounds": e.max_rounds,
                    "blocked_code": e.blocked_code,
                    "blocked_message": e.blocked_message,
                    "updated_at_ms": e.updated_at_ms,
                }));
            }
        }
        if total == 0 {
            return CategoryView::empty();
        }
        CategoryView::ok(
            total,
            json!({ "goals": rows, "omitted": total.saturating_sub(rows.len()), "active": active }),
        )
    }
}
