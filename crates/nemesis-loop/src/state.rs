//! Loop 状态对象 schema（`<workspace>/loops/{id}.json`）。
//!
//! 计划钦定形态：goal / status / plan / progress_log / next_wake /
//! budget / spent。`paused`/`parked` 的 resume 仅人置（WSAPI/CLI）；
//! agent 工具面（`loops` 单工具六 action，2026-12-09 收编）有
//! create/wakeup（排程）/status（读）/pause/finish（收尾）/delete
//! （自建自清）——resume 不进 agent 面（防自锁）。

use serde::{Deserialize, Serialize};

/// 进度条目上限（progress_log 环形截断——超限丢最旧，防无限增长）。
/// 尾部可见性由 [`progress_tail`] 消费（唤醒消息注入最近 3 条）。
pub const PROGRESS_LOG_CAP: usize = 200;

/// 单条文本字段上限（goal/plan/note/summary 共用，字符数）。
///
/// 无界资源闸（BUG-20261128-012）：loops 模块（2026-11-17）落地晚于
/// R272 无界资源普查（2026-10-30），文本面入口/消费曾双裸奔——状态文件
/// 随输入无界增长（驱动器每 10s sweep 全量重读解析），唤醒消息全文注入
/// 会话烧 LLM 上下文。4000 与 goals gate 评估材料封顶同族口径；操作者
/// 入口（WSAPI/CLI create/update goal）在此之上另有 loud 拒绝（不静默
/// 截断人的意志）。存量超长状态文件由消费侧兜底（[`crate::wake`]）。
pub const MAX_TEXT_CHARS: usize = 4000;

/// 文本封顶：超限保留头部 + 截断标记（goal/plan 语义重心在前部；与
/// goals gate 尾部保留相反——评估材料的结论多在末尾，这里的声明在开头）。
pub fn cap_text(s: &str) -> String {
    if s.chars().count() <= MAX_TEXT_CHARS {
        return s.to_string();
    }
    let head: String = s.chars().take(MAX_TEXT_CHARS).collect();
    format!("{head}…（截断）")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoopStatus {
    /// 运行中：驱动器按 next_wake 唤醒。
    Active,
    /// 暂停：人经 CLI/WSAPI 置，或 agent `loops(action=pause)` 置（可逆）；
    /// **resume 仅人**（agent 工具面无恢复——防自锁）。
    Paused,
    /// 停车场：预算耗尽 / 目标会话缺席时驱动器自动置（诚实停车留痕）；
    /// 人 resume 解除。
    Parked,
    /// agent `loops(action=finish)` 收尾。
    Done,
    /// 预留（无生产写入点）。
    Failed,
}

impl LoopStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            LoopStatus::Active => "active",
            LoopStatus::Paused => "paused",
            LoopStatus::Parked => "parked",
            LoopStatus::Done => "done",
            LoopStatus::Failed => "failed",
        }
    }

    /// 终态（done/failed）——wakeup 拒绝、驱动器不再唤醒。
    pub fn is_terminal(&self) -> bool {
        matches!(self, LoopStatus::Done | LoopStatus::Failed)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LoopBudget {
    /// 唤醒次数上限（每次驱动器投递 spent.turns +1）。0 = 不限。
    #[serde(default)]
    pub max_turns_total: u64,
    /// 墙钟预算秒（started_at 起算，跨重启）。0 = 不限。
    #[serde(default)]
    pub wall_clock_budget_secs: u64,
    /// token 上限（usage 台账喂入；0 = 不限；P2 接线）。
    #[serde(default)]
    pub max_tokens: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LoopSpent {
    #[serde(default)]
    pub turns: u64,
    #[serde(default)]
    pub tokens: u64,
}

/// 墙钟已耗秒（`started_at_ms` 起算，跨重启；时钟倒挂钳 0）。换算的
/// **单一真相源**：预算闸（[`crate::wake::budget_exhausted`]）与全部展示
/// 面（CLI `loop show` / WSAPI `loops.list`·`get` / `loops(action=status)`
/// 工具）同源消费。墙钟是时间的派生物不是事件累计物——[`LoopSpent`] 不落盘
/// 此值（旧状态文件遗留的同名字段反序列化时忽略，落盘恒无此键；此前
/// 存在的 `spent.wall_clock_secs` 字段零写入点却四处展示恒 0，是账面
/// 谎报，BUG-20261129-032 删除，展示面改为本函数现算）。
pub fn wall_clock_elapsed_secs(started_at_ms: i64, now_ms: i64) -> u64 {
    ((now_ms - started_at_ms).max(0) / 1000) as u64
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressEntry {
    pub at_ms: i64,
    pub text: String,
}

/// 创建者二分（2026-12-09 收编拍板，goals 机制先例）：`user` = 人经
/// CLI/WSAPI 创建；`agent` = agent `loops(action=create)` 自建。消费点 =
/// agent `loops(action=delete)` 的删除闸——**agent 只能删自己创建的**，
/// 用户创建的诚实拒绝并指路人工通道。`finish`/`pause` 不做创建者限制
/// （绑定会话内收尾/暂停是正常工作流且非删除——2026-12-09 裁决点）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoopCreator {
    #[default]
    User,
    Agent,
}

impl LoopCreator {
    pub fn as_str(&self) -> &'static str {
        match self {
            LoopCreator::User => "user",
            LoopCreator::Agent => "agent",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoopState {
    /// `L1`/`L2`…（[`store::alloc_id`] 分配，文件名 `{id}.json`）。
    pub id: String,
    /// 人设的目标（唤醒消息原文引用）。
    pub goal: String,
    /// 绑定会话键（`agent:main:session:{id}` 形态；唤醒注入目标；工具
    /// 按 session_key 反查绑定）。
    pub session_key: String,
    pub status: LoopStatus,
    /// 创建者（[`LoopCreator`]；`#[serde(default)]` = user——存量 loop
    /// 文件缺字段自动视为用户创建，agent 不可删，安全侧倾斜）。
    #[serde(default)]
    pub created_by: LoopCreator,
    /// agent 自维护的计划文本（loops(action=wakeup) 可带 plan 更新）。
    #[serde(default)]
    pub plan: String,
    /// 追加式进度日志（环形截断 [`PROGRESS_LOG_CAP`]；唤醒消息带尾部）。
    #[serde(default)]
    pub progress_log: Vec<ProgressEntry>,
    /// 下次唤醒 epoch ms（None = 未排程；驱动器扫到到期即投）。
    #[serde(default)]
    pub next_wake_ms: Option<i64>,
    /// 周期 cron 表达式（Some 时每次唤醒后重算 next_wake；None = 一次性
    /// 排程，唤醒后 agent 须再 loops(action=wakeup) 才有下次——自配速核心）。
    #[serde(default)]
    pub cron: Option<String>,
    pub budget: LoopBudget,
    pub spent: LoopSpent,
    pub started_at_ms: i64,
    pub updated_at_ms: i64,
    /// token 基线（loop 创建时会话已消耗的完整 token 数——driver 按
    /// usage 台账现值 - 基线填 spent.tokens，只算 loop 期间消耗）。
    #[serde(default)]
    pub tokens_base: u64,
    /// loops(action=finish) 收尾总结。
    #[serde(default)]
    pub finish_summary: Option<String>,
}

impl LoopState {
    pub fn new(id: String, goal: String, session_key: String, now_ms: i64) -> Self {
        Self {
            id,
            goal: cap_text(&goal),
            session_key,
            status: LoopStatus::Active,
            created_by: LoopCreator::User,
            plan: String::new(),
            progress_log: Vec::new(),
            next_wake_ms: None,
            cron: None,
            budget: LoopBudget::default(),
            spent: LoopSpent::default(),
            started_at_ms: now_ms,
            updated_at_ms: now_ms,
            tokens_base: 0,
            finish_summary: None,
        }
    }

    /// 追加进度条目（环形截断，丢最旧；单条文本封顶 [`MAX_TEXT_CHARS`]）。
    /// 调用方负责落盘。
    pub fn push_progress(&mut self, now_ms: i64, text: impl Into<String>) {
        let text = cap_text(&text.into());
        self.progress_log.push(ProgressEntry {
            at_ms: now_ms,
            text,
        });
        if self.progress_log.len() > PROGRESS_LOG_CAP {
            let drop = self.progress_log.len() - PROGRESS_LOG_CAP;
            self.progress_log.drain(..drop);
        }
        self.updated_at_ms = now_ms;
    }

    /// 尾部最近 N 条（原序——旧→新，与完整日志同向；唤醒消息/状态视图
    /// 按时间线自然阅读）。
    pub fn progress_tail(&self, n: usize) -> Vec<&ProgressEntry> {
        let start = self.progress_log.len().saturating_sub(n);
        self.progress_log[start..].iter().collect()
    }
}
