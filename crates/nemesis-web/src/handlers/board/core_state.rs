//! estop 闸装配适配面（混源计划 B2.2 后本文件仅剩装配层胶水）。
//!
//! 槽区真相源已迁 nemesis-workflow-core：
//! - ② estop 探针闸 → core `gates`（`EstopProbe` trait——零 agent 依赖）；
//! - ④ 合并四件套 → core `funnel`；⑦ 重规划去重闸 + ⑩ plan 链运行态
//!   → core `plan_chain`；⑧ 触点恢复钩子槽 → core `touchpoints`。
//!
//! web 消费面经 mod.rs 再导出解析不变；本文件的留守职责只有一件：
//! `EstopState` → 探针 trait 的装配适配（孤儿规则——agent 类型不能在
//! 本 crate 直接 impl 外部 trait，newtype 承接）+ 既有安装签名 shim
//! （装配点 nemesisbot post_agent 与 web 测试零改动）。

use std::sync::Arc;

/// bot 装配适配器：`EstopState` → 核心探针 trait。
pub struct AgentEstopProbe(pub Arc<nemesis_agent::estop::EstopState>);

impl nemesis_workflow_core::gates::EstopProbe for AgentEstopProbe {
    fn is_engaged(&self) -> bool {
        self.0.is_engaged()
    }
}

/// 借用版 estop 探针适配（`&EstopState` → core `EstopProbe`）：recover
/// 包装持 `Option<&EstopState>`（调用方现场 deref，无 Arc 可还）——
/// 只读单次查询，借用期与调用同栈（B2.3 ④-c）。
pub struct AgentEstopProbeRef<'a>(pub &'a nemesis_agent::estop::EstopState);

impl nemesis_workflow_core::gates::EstopProbe for AgentEstopProbeRef<'_> {
    fn is_engaged(&self) -> bool {
        self.0.is_engaged()
    }
}

/// 装配看板 estop 闸（gateway 启动期调用一次；重复装配保留首份）。
/// 保留既有签名（`EstopState` 入参）——核心槽真相源在
/// `nemesis_workflow_core::gates`（`EstopProbe` trait 对象）。
pub fn install_board_estop(estop: Arc<nemesis_agent::estop::EstopState>) -> bool {
    nemesis_workflow_core::gates::install_board_estop(Arc::new(AgentEstopProbe(estop)))
}
