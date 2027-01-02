//! NemesisBot Goals Module —— 目标文件驱动的自监督循环（goal-conditioned loop）。
//!
//! 「监督者从『人盯』变成『目标文件 + 评估闸盯』」——提案式评估闸
//! （2027-01-01 改造计划）：goal active 且绑定会话的每次 agent turn 结束，
//! agent 若已申报完成（`goal done` → `pending_done` 提案落注册表），评估
//! 闸调用一次独立评审——ACCEPT（唯一 done 出口，申报 ≠ 生效）或 REJECT
//! （缺口注入下一轮）；无申报 → 默认续轮（不调评估 LLM，短教学块注入
//! 继续），受空转硬闸 + 轮数预算双管。
//!
//! 结构（三件）：
//! - [`state`]：注册表条目 / 评估记录 schema（`config/goals.json` +
//!   `goals/{id}.evals.jsonl`）；
//! - [`store`]：注册表原子读写（进程级单写者锁）+ goal.md / evals.jsonl
//!   存取 + id 分配 + 三清删除；
//! - [`gate`]：纯逻辑——状态转移校验 / 预算判定 / 评估提示词 / 判定解析 /
//!   注入消息构建 / 文件保护裁决（全部可单测，零 IO）。
//!
//! 解耦纪律（nemesis-loop 同款）：本 crate 不依赖 bus / estop / agent /
//! LLM——评估闸驱动器在 gateway 侧（goals_engine）：watcher 触发 → 本
//! crate 读状态出材料 → 宿主闭包调 LLM / 注入。estop 冻结由驱动器表达
//! （engaged 期跳过评估，goal 状态不动，release 后下一 turn 照常）。
//!
//! 状态机四态（dsh 惯例，D-Q11）：`active|paused|blocked|done`。
//! `paused` = 人关闭或引擎空转停车（`pause_reason` 区分「机器停」与
//! 「人停」，均可逆，人 enable 恢复）；`blocked` 合并全部失败面
//! （`round-limit` 预算耗尽 / `eval-failure` 评估解析失败 / `stalled`
//! 主动停车 / `inject-failure` 注入失败），带 code + 人读 message，人
//! enable 可解锁；`done` 唯一出口 = 评估闸 accept（D-Q7 语义精化：agent
//! 获得 done **申报**通道，判定权仍在评估闸——核证权归属不变，改的只是
//! 「发现完成」的主动权从闸转给模型）。agent 工具面 add / delete（仅
//! 自有）/ disable / stall / done（申报）；enable 归人（防自锁不变）。
//!
//! 轮数预算（D-Q10）：`max_rounds` 默认 256、0=不限；数「注入落定的自动
//! 轮」（reject 反馈轮 + 默认续轮）；accept 不占轮数（done 终态）；人在场
//! turn 本身不占轮数，其后落定的注入轮照常占。提案评审路径预算豁免
//! （预算耗尽也评——accept 收口 / reject 就地 blocked，杜绝「最后一轮
//! 申报被无视」陷阱）。

pub mod gate;
pub mod resources;
pub mod state;
pub mod store;

#[cfg(test)]
mod gate_tests;
#[cfg(test)]
mod resources_tests;
#[cfg(test)]
mod store_tests;

pub use gate::{
    budget_block_reason, build_proposal_eval_prompt, build_round_message, build_session_tail,
    fence_denial, fit_tool_window, parse_verdict, should_eval_on_outbound,
    should_record_tool_event, transition_allowed, ToolResultRecord, SESSION_TAIL_BUDGET_BYTES,
    TOOL_RESULT_MIDDLE_TRUNCATED_MARKER, TOOL_WINDOW_BUDGET_BYTES,
};
pub use resources::GoalsResourceProvider;
pub use state::{
    EvalRecord, EvalVerdict, GoalCreatedBy, GoalEntry, GoalStatus, PendingDone, DEFAULT_MAX_ROUNDS,
};
pub use store::{
    alloc_id, append_eval, goal_md_path, goals_dir, load_registry, read_evals_tail, read_goal_md,
    registry_path, remove_goal, save_registry, update_registry, write_goal_md, GOALS_DIR_NAME,
    GOALS_REGISTRY_FILE,
};
