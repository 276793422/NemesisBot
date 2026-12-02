//! 人工触点漏斗（混源计划 B2.2 起步：⑧ 触点恢复钩子槽先行入驻；漏斗
//! 本体——respond 五动作 / sweep 三拍 / 取数面 / workbench 路由壳——
//! B2.3 随 web touchpoints.rs 汇入本模块）。

use std::sync::{Arc, OnceLock};

use nemesis_board::models::TouchpointKind;

/// 恢复载荷（确认/超时默认后触发一次；挂卡方经 hook 续跑机器链）。
#[derive(Debug, Clone)]
pub struct TouchpointResume {
    /// 承载触点单的 issue id（P2 恢复规划链的锚点）。
    pub issue_id: i64,
    pub touchpoint_id: i64,
    pub kind: TouchpointKind,
    /// `confirm`（人工确认）| `timeout_default`（超时/静音按默认动作）|
    /// `veto_local`（原型局部返工否决 → 证据回灌重派）。
    pub action: &'static str,
    /// 人工输入 JSON（确认 = 落账原文；超时 = `{"default_action":...}`）。
    pub human_input: String,
}

pub type TouchpointResumeFn = dyn Fn(&TouchpointResume) -> Result<(), String> + Send + Sync;

static TOUCHPOINT_RESUME_HOOK: OnceLock<Arc<TouchpointResumeFn>> = OnceLock::new();

/// 装配恢复钩子（install-once；P2/P3 在 gateway 装配点注入。重复装配
/// = false 不覆盖——先装者赢，防双写）。
pub fn install_touchpoint_resume_hook(hook: Arc<TouchpointResumeFn>) -> bool {
    TOUCHPOINT_RESUME_HOOK.set(hook).is_ok()
}

/// 触发恢复钩子（fire-and-forget 语义由钩子实现方负责；本侧只透传）。
/// 未装配 = warn 降级：触点已收口、单据已流转，机器链续跑缺席是 P1
/// 底座的诚实形态，不留等待死锁面。
pub fn fire_touchpoint_resume(r: &TouchpointResume) {
    match TOUCHPOINT_RESUME_HOOK.get() {
        Some(hook) => {
            if let Err(e) = hook(r) {
                // 钩子同步失败不回滚已提交的触点状态（确认已落账）；
                // 续跑链自己的失败路径自兜底（P2 接线点负责）。
                tracing::warn!(
                    "[Touchpoint] resume hook 同步失败 tp={} issue={} action={}: {e}",
                    r.touchpoint_id,
                    r.issue_id,
                    r.action
                );
            }
        }
        None => tracing::warn!(
            "[Touchpoint] resume hook 未装配（P2/P3 接线），tp={} issue={} action={} 收口但不续跑",
            r.touchpoint_id,
            r.issue_id,
            r.action
        ),
    }
}

/// 恢复钩子是否已装配（文案注记/装配守卫的只读探针——槽私有，
/// 判定走访问器不暴露 OnceLock 本体）。
pub fn touchpoint_resume_hook_installed() -> bool {
    TOUCHPOINT_RESUME_HOOK.get().is_some()
}
