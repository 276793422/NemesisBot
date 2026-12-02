//! 派发伴生联动（B2.2 ③-b 自 nemesis-web handlers/board/dispatch.rs 下沉，
//! 纯移动零语义）：项目状态联动 + 后续批次汇入的级联效果面。

/// 项目状态联动：项目绑定的单实际派出 → 项目 `active → in_progress`
/// （首派语义）。项目不在 active（已 in_progress/completed/archived）或
/// 绑定缺失 → 不动。联动是派发的伴生效果——失败只 WARN 不回滚派发。
/// 零集群类型（store + project_id 纯效果面），cfg 解除对 board-only
/// 裁剪形态逐位等价（消费面同不编译或恒无装配）。
pub fn link_project_on_dispatch(
    store: &std::sync::Arc<nemesis_board::store::BoardStore>,
    project_id: Option<i64>,
) {
    let Some(pid) = project_id else {
        return;
    };
    let project = match store.get_project(pid) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("[Board] 项目状态联动：project {pid} 读取失败（不影响派发）：{e}");
            return;
        }
    };
    if nemesis_board::models::ProjectStatus::from_str(&project.status)
        != Some(nemesis_board::models::ProjectStatus::Active)
    {
        return;
    }
    if let Err(e) = store.update_project(
        pid,
        &nemesis_board::models::ProjectPatch {
            status: Some(
                nemesis_board::models::ProjectStatus::InProgress
                    .as_str()
                    .to_string(),
            ),
            ..nemesis_board::models::ProjectPatch::default()
        },
    ) {
        tracing::warn!("[Board] 项目状态联动失败 project={pid}（不影响派发）：{e}");
    }
}
