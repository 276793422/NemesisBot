//! 生命周期命令面（B2.1 骨架占位 → B3.5 落定偏差图谱 + 触发源矩阵测试）。
//!
//! 计划期本模块的声明职责是「estop/cancel/rebalance → 遍历注册表逐 backend
//! 叫停」。B2 阶段实施后的实际落地面（诚实图谱，本模块**不新增编排代码**
//! ——阶段三是测试矩阵批次，遍历消费方出现时经既有接缝零核心改动接入）：
//!
//! - **estop**：派发闸（[`crate::gates`] 五闸之一，B3.2 已测）+ 停车场
//!   sweep 短路（[`crate::dispatch`] 内 `board_estop_engaged` 提前收敛）+
//!   agent loop 冻结（bot 侧 estop watcher）。**「遍历注册表冻结全部
//!   backend」遍历面未建**——现行为语义 = estop 冻结新派发与 agent loop，
//!   在途派发不撤（estop 契约如此）；[`crate::backend::ExecutionBackend::
//!   cancel`] 接缝已备（backend/tests.rs 已测契约），遍历消费方出现时接入。
//! - **cancel**：store 终结原语 `cancel_dispatch`（代际竞态语义，B3.4
//!   已测）+ `backend.cancel` trait 契约（backend/tests.rs 已测）+ 生产
//!   cancel 链留 web cascade（`spawn_task_cancel` 裸集群下行，与 rebalance
//!   同裁定——传输耦合不过核心）。
//! - **rebalance**：`rebalance_queued_to_worker` 裁定留 web（B2.2 ③-d，
//!   裸 RPCRequest task_cancel 传输耦合），web board:: 套件覆盖。
//! - **触发源矩阵**（本批次 fake 驱动的核心面）：五触发源（节点发现回调 /
//!   派发落定重估波 / autopilot 周期 tick / issue settle 钩子 / touchpoint
//!   resume）全部汇入单一重估波 [`crate::dispatch::
//!   sweep_parked_dispatches_core`]（进程级 AUTO_DISPATCH_LOCK 在
//!   dispatch_subissue_auto_core 单点串行全部自动派发触发源，BUG-20261226-050）+
//!   touchpoint resume 钩子槽（[`crate::touchpoints`]）。tests 模块覆盖：
//!   无候选停车→去重→候选到波派发→父单联动、封存闸短路、并发双波串行
//!   不双派、恢复钩子 fake 驱动。

#[cfg(test)]
mod tests;
