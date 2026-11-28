//! 任务状态机（编排侧视角）：纯转移谓词的**单一真相源在
//! [`nemesis_board::state_machine`](nemesis_board)（数据域 pub API，依赖
//! 契约）——本 crate 对它只消费不复制；core 侧的编排联动件分布在
//! [`crate::dispatch::mark_parent_blocked_if_stalled`]（停车场父单受阻
//! 联动）与 [`crate::cascade::link_project_on_dispatch`]（首派项目联动），
//! 派发里程碑 ↔ issue 状态推进（Backlog→dispatch→InProgress→写回
//! InReview→验收 Done）由 [`crate::dispatch::dispatch_issue_core`] +
//! store 转移面兑现。本模块宿 B3.1 状态机转移矩阵（合法/非法穷举 ×
//! 派发里程碑联动，fake 驱动确定性测试）。

#[cfg(test)]
mod tests;
