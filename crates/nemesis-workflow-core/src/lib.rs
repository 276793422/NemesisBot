//! 看板派发编排核心（混源计划阶段二产物）：本地单机与集群混源的**同一份**
//! 编排逻辑——拆解波 → 派发五闸 → 选择器 → 执行面 → 回灌漏斗 → 评审接缝
//! → 收口联动。
//!
//! ## 依赖契约（B2.1 骨架即固化，后续批次不得突破）
//!
//! - **零依赖** `nemesis-cluster` / `nemesis-web` / `nemesis-agent`；
//! - 对 `nemesis-board` 只依赖其 **pub API（数据域）**：store/模型/状态机
//!   转移/锚点/finish 谓词等既有 pub 面；
//! - **零 `#[cfg(feature = "cluster")]`**（用户拍板）：编排逻辑在裁剪形态
//!   下原样编译存在；feature 门只出现在装配层（ClusterBackend 的注册与
//!   否，bot 侧）——backend 缺席 = 候选池空 = 诚实停车，不是编排层消失。
//!
//! ## 模块树（§一终态架构）
//!
//! | 模块 | 职责 | 搬迁批次 |
//! |------|------|----------|
//! | [`backend`] | `ExecutionBackend` trait + 多槽注册表（B1.1/B1.6 定形的接缝面） | B2.2 |
//! | [`identity`] | NodeIdentity 节点身份源抽象（node_id 供给单一入口） | B2.2 |
//! | [`gates`] | 五闸合一（estop/冲突冻结/状态/查重/计划）唯一一份 | B2.2 |
//! | [`selector`] | 执行面选择器（候选池合并 → matcher → 松弛阶梯 → 兜底） | B2.2 |
//! | [`funnel`] | 结果回灌单一漏斗（四臂 + 评审触发/预算/账务/锚点门/封存闸接缝） | B2.2 |
//! | [`state_machine`] | 任务状态机（编排侧转移 + 派发里程碑联动） | B2.2 |
//! | [`lifecycle`] | 生命周期命令（estop/cancel/rebalance → 遍历注册表逐 backend 叫停） | B2.2 |
//! | [`plan_chain`] | 计划闸确定性伴生件（RUNNING_PLANS/PLAN_CACHE/Guard/watched/重放） | B2.3 |
//! | [`cascade`] | 父单/项目状态联动（sync 族） | B2.3 |
//! | [`touchpoints`] | 人工触点漏斗 | B2.3 |
//!
//! 测试形态（阶段三）：`cargo test -p nemesis-workflow-core` 秒级、零网关、
//! 零 LLM、零集群——FakeBackend（内存假执行体）驱动确定性测试矩阵。

pub mod backend;
pub mod cascade;
pub mod dispatch;
pub mod expert_match;
pub mod funnel;
pub mod gates;
pub mod identity;
pub mod lifecycle;
pub mod plan_chain;
pub mod seal;
pub mod selector;
pub mod state_machine;
pub mod touchpoints;
