//! 看板数据模型（开发计划 MVP ★ 表对应的 Rust 类型）。
//!
//! 存储约定：枚举以蛇形字符串落库（`in_progress`），serde 同形；时间戳为
//! Unix 秒（i64，与 nemesis-data::RequestLog 一致）。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// 枚举
// ---------------------------------------------------------------------------

/// Issue 状态（状态机；合法转移见 [`crate::state_machine`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueStatus {
    Backlog,
    Todo,
    InProgress,
    InReview,
    Done,
    Blocked,
    Cancelled,
}

/// 执行团队档（看板执行团队双档，v29 列）：`local`（本地档）/ `cluster`
/// （集群档）。**只有两档**——本地档 = 任务只可交本地 agent 体系执行
/// （任务级独立 loop 执行者类，与集群成员身份概念解耦）；集群档 = 任务可
/// 按集群角色分配给集群节点（含本机以集群身份在场时）。`project.execution`
/// 默认 local；`issue.execution` NULL = 未表态 → 继承项目档（动态解析，
/// 项目改档对未显式表态的子单即时生效）。分发面的档位前置闸消费
/// [`ExecutionTier::resolve`] 的解析结果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionTier {
    #[default]
    Local,
    Cluster,
}

impl ExecutionTier {
    /// 默认档 = 本地（2026-11-29 用户拍板：默认档选本地，不存在第三档）。
    pub const DEFAULT: ExecutionTier = ExecutionTier::Local;

    pub fn as_str(&self) -> &'static str {
        match self {
            ExecutionTier::Local => "local",
            ExecutionTier::Cluster => "cluster",
        }
    }

    /// 从库里的字符串解析（未知名回退 `None`，由调用方决定宽容/报错——
    /// 读路径宽容落默认，写路径 loud 拒绝）。
    #[allow(clippy::should_implement_trait)] // lenient parser with fallback; deliberately NOT std::str:FromStr (no Err semantics)
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim() {
            "local" => Some(ExecutionTier::Local),
            "cluster" => Some(ExecutionTier::Cluster),
            _ => None,
        }
    }

    /// 单据**生效档位**解析（单一真相源）：单据显式表态 > 项目档 > 默认
    /// 本地。继承是动态的——单据未显式表态时实时跟随项目档。
    pub fn resolve(issue: Option<ExecutionTier>, project: ExecutionTier) -> ExecutionTier {
        issue.unwrap_or(project)
    }
}

impl std::fmt::Display for ExecutionTier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 项目类型值域（单一真相源，v30 列）：手动编排流程的项目身份属性——
/// 不同类型对应**手写**的不同编排流程（拆解/验收提示词等），框架不
/// 预建通用分支机制。**创建后不可变**：只有 `create_project` 一个写入
/// 入口，ProjectPatch / update_project / setter 刻意不含（编排语义创建
/// 时裁决，中途换型 = 同项目两套流程混血）。写路径 loud 校验
/// [`valid_project_type`]，读路径宽容（NULL/未知值落默认）。新增类型 =
/// 此处扩清单 + 前端下拉同步 + 手写编排差异。编排流程的实现家在 bot 侧
/// `nemesisbot/src/board/orchestration/`（一个流程 = 一个目录 + 注册表
/// 一行；本清单与该注册表由漂移锁测试双向钉住）。
pub const PROJECT_TYPE_PROJECT_DEV: &str = "project-dev";

/// 需求开发（requirement-dev，2026-12-13 看板 requirement-dev 计划批1）：
/// 八步开发流程对齐的项目类型——方案设计+方案确认人工闸（强闸不确认不
/// 拆解）前置，中段出包/集成验证两固定节点。常量本身不随 feature 收放
/// （初始状态分派 [`initial_project_status`] 按它比较）；值域清单
/// [`PROJECT_TYPES`]
/// 里的条目随 `requirement-dev` feature 收放（编译期裁剪形态关 = 新建
/// 拒绝，存量行读路径宽容落默认）。
pub const PROJECT_TYPE_REQUIREMENT_DEV: &str = "requirement-dev";

/// 编译裁剪形态（requirement-dev feature 开）：两类型全量。
#[cfg(feature = "requirement-dev")]
pub const PROJECT_TYPES: &[&str] = &[PROJECT_TYPE_PROJECT_DEV, PROJECT_TYPE_REQUIREMENT_DEV];
/// 编译裁剪形态（requirement-dev feature 关）：仅默认类型（未知存量值
/// 读路径落回 project-dev，与宽读口径一致）。
#[cfg(not(feature = "requirement-dev"))]
pub const PROJECT_TYPES: &[&str] = &[PROJECT_TYPE_PROJECT_DEV];

/// 项目类型写路径校验：精确匹配值域清单（不做大小写折叠——slug 是身份
/// 属性不是用户自由文本）。
pub fn valid_project_type(s: &str) -> bool {
    PROJECT_TYPES.contains(&s)
}

/// 项目类型人读显示名（错误提示/前端下拉文案同源）。未知值 →
/// 「未知类型」（不静默冒充已知类型；合法值清单由调用方从
/// [`PROJECT_TYPES`] 派生，不经过这里）。
pub fn project_type_display(s: &str) -> &'static str {
    match s {
        PROJECT_TYPE_PROJECT_DEV => "项目开发",
        PROJECT_TYPE_REQUIREMENT_DEV => "需求开发",
        _ => "未知类型",
    }
}

/// 项目初始环节分派（**单一分派点**：store `create_project` 与建项目
/// 脚手架的种子 manifest 同源）：类型决定项目诞生时的状态。requirement-dev
/// 创建即入 [`ProjectStatus::PendingConfirm`]（方案确认环节；进入态不走
/// 转移表——进入态是类型语义的一部分）；其余类型（含未来新增未显式
/// 分派者）落 [`ProjectStatus::Active`]。
pub fn initial_project_status(project_type: &str) -> ProjectStatus {
    if project_type == PROJECT_TYPE_REQUIREMENT_DEV {
        ProjectStatus::PendingConfirm
    } else {
        ProjectStatus::Active
    }
}

/// 项目编排子阶段（v34 列 `project.phase`，单一真相源）：按拍板八步表
/// 表达流程内部的每一个具体环节（含瞬时环节），供重启 `recover`、中段
/// 状态机（出包/集成验证）与项目面板八步进度条做统一驱动。
/// 与通用 `ProjectStatus` 解耦——`project-dev` 及存量行保持 `None`（空串）。
///
/// 拍板八步映射（环节名逐字对齐计划 §二，不得按实现重编号）：
/// - 步骤 1/8 需求识别 → [`ProjectPhase::Identifying`]（瞬时）
/// - 步骤 2/8 方案设计+方案确认 → [`ProjectPhase::Drafting`] → [`ProjectPhase::PendingConfirm`]（确认子态）
/// - 步骤 3/8 验收设计 → [`ProjectPhase::AcceptanceDesigning`]（瞬时）
/// - 步骤 4/8 规格冻结 → [`ProjectPhase::Planning`]
/// - 步骤 5/8 迭代实现 → [`ProjectPhase::Implementing`]
/// - 步骤 6/8 验证构建 → [`ProjectPhase::Packaging`]
/// - 步骤 7/8 集成验证 → [`ProjectPhase::Integrating`]
/// - 步骤 8/8 验收交付+报告回写 → [`ProjectPhase::Delivering`] → [`ProjectPhase::Completed`]（完结标记，非第九步）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectPhase {
    /// 不适用 / 流程未设阶段（`project-dev` 及存量默认）。
    #[default]
    #[serde(rename = "")]
    None,
    /// 步骤 1/8：需求识别（创建项目指定 `project_type=requirement-dev` 即识别，瞬时环节）。
    Identifying,
    /// 步骤 2/8：方案设计+方案确认（起草中：隐藏起草单在途）。
    Drafting,
    /// 步骤 2/8：方案设计+方案确认（待人工确认：`PlanConfirm` 强闸挂起，属步骤 2 确认子态）。
    PendingConfirm,
    /// 步骤 3/8：验收设计（验收标准随方案确认一并冻结，瞬时环节）。
    AcceptanceDesigning,
    /// 步骤 4/8：规格冻结（两级任务拆解 + 项目 git 基线）。
    Planning,
    /// 步骤 5/8：迭代实现（开发子单执行；验证构建/集成验证失败修复回退至此）。
    Implementing,
    /// 步骤 6/8：验证构建（出包节点：打包脚本执行 + 机器证据核验 + 制品固化）。
    Packaging,
    /// 步骤 7/8：集成验证（可见 `req_verify` 集成验证单在途）。
    Integrating,
    /// 步骤 8/8：验收交付+报告回写（项目收口评审 + 档案/总结/汇报包）。
    Delivering,
    /// 流程完结标记（非第九步；步骤 8 收口评审 PASS 后置位）。
    Completed,
}

impl ProjectPhase {
    pub const ALL_PHASE_VALUES: &'static [&'static str] = &[
        "",
        "identifying",
        "drafting",
        "pending_confirm",
        "acceptance_designing",
        "planning",
        "implementing",
        "packaging",
        "integrating",
        "delivering",
        "completed",
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            ProjectPhase::None => "",
            ProjectPhase::Identifying => "identifying",
            ProjectPhase::Drafting => "drafting",
            ProjectPhase::PendingConfirm => "pending_confirm",
            ProjectPhase::AcceptanceDesigning => "acceptance_designing",
            ProjectPhase::Planning => "planning",
            ProjectPhase::Implementing => "implementing",
            ProjectPhase::Packaging => "packaging",
            ProjectPhase::Integrating => "integrating",
            ProjectPhase::Delivering => "delivering",
            ProjectPhase::Completed => "completed",
        }
    }

    /// 数据库字符串 → 枚举（命名避开 `FromStr::from_str` 歧义）。
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "" => Some(ProjectPhase::None),
            "identifying" => Some(ProjectPhase::Identifying),
            "drafting" => Some(ProjectPhase::Drafting),
            "pending_confirm" => Some(ProjectPhase::PendingConfirm),
            "acceptance_designing" => Some(ProjectPhase::AcceptanceDesigning),
            "planning" => Some(ProjectPhase::Planning),
            "implementing" => Some(ProjectPhase::Implementing),
            "packaging" => Some(ProjectPhase::Packaging),
            "integrating" => Some(ProjectPhase::Integrating),
            "delivering" => Some(ProjectPhase::Delivering),
            "completed" => Some(ProjectPhase::Completed),
            _ => None,
        }
    }

    /// 映射到拍板八步的 1-based 步骤编号。`Drafting` 与 `PendingConfirm`
    /// 同属步骤 2（方案设计+方案确认）；`None`（不适用）与 `Completed`
    /// （流程完结标记，非步骤）返回 `None`。
    pub fn step_no(&self) -> Option<u8> {
        match self {
            ProjectPhase::None | ProjectPhase::Completed => None,
            ProjectPhase::Identifying => Some(1),
            ProjectPhase::Drafting | ProjectPhase::PendingConfirm => Some(2),
            ProjectPhase::AcceptanceDesigning => Some(3),
            ProjectPhase::Planning => Some(4),
            ProjectPhase::Implementing => Some(5),
            ProjectPhase::Packaging => Some(6),
            ProjectPhase::Integrating => Some(7),
            ProjectPhase::Delivering => Some(8),
        }
    }

    pub fn display_zh(&self) -> &'static str {
        match self {
            ProjectPhase::None => "",
            ProjectPhase::Identifying => "步骤 1/8 需求识别",
            ProjectPhase::Drafting => "步骤 2/8 方案设计+方案确认（起草中）",
            ProjectPhase::PendingConfirm => "步骤 2/8 方案设计+方案确认（待确认）",
            ProjectPhase::AcceptanceDesigning => "步骤 3/8 验收设计",
            ProjectPhase::Planning => "步骤 4/8 规格冻结",
            ProjectPhase::Implementing => "步骤 5/8 迭代实现",
            ProjectPhase::Packaging => "步骤 6/8 验证构建",
            ProjectPhase::Integrating => "步骤 7/8 集成验证",
            ProjectPhase::Delivering => "步骤 8/8 验收交付+报告回写",
            ProjectPhase::Completed => "八步已完成",
        }
    }
}

/// 项目初始编排阶段分派（与 [`initial_project_status`] 同源）：
/// `requirement-dev` 初始落 [`ProjectPhase::Identifying`]（拍板步骤 1：
/// 创建项目时指定 `project_type=requirement-dev` 即完成需求识别；随后
/// `on_created` 落步骤 1 完成留痕并推进至步骤 2 `Drafting` 发起起草单，
/// 无 bot 装配时 `recover` 从 `Identifying` 续走）；其余类型落
/// [`ProjectPhase::None`]（空串，零变化）。
pub fn initial_project_phase(project_type: &str) -> ProjectPhase {
    if project_type == PROJECT_TYPE_REQUIREMENT_DEV {
        ProjectPhase::Identifying
    } else {
        ProjectPhase::None
    }
}

impl IssueStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            IssueStatus::Backlog => "backlog",
            IssueStatus::Todo => "todo",
            IssueStatus::InProgress => "in_progress",
            IssueStatus::InReview => "in_review",
            IssueStatus::Done => "done",
            IssueStatus::Blocked => "blocked",
            IssueStatus::Cancelled => "cancelled",
        }
    }

    /// 从库里的字符串解析（未知名回退 `None`，由调用方报错）。
    #[allow(clippy::should_implement_trait)] // lenient parser with fallback; deliberately NOT std::str:FromStr (no Err semantics)
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "backlog" => Some(IssueStatus::Backlog),
            "todo" => Some(IssueStatus::Todo),
            "in_progress" => Some(IssueStatus::InProgress),
            "in_review" => Some(IssueStatus::InReview),
            "done" => Some(IssueStatus::Done),
            "blocked" => Some(IssueStatus::Blocked),
            "cancelled" => Some(IssueStatus::Cancelled),
            _ => None,
        }
    }

    /// 终态（done / cancelled）不可再转移。
    pub fn is_terminal(&self) -> bool {
        matches!(self, IssueStatus::Done | IssueStatus::Cancelled)
    }

    /// 人读的合法目标集（错误提示用）。
    pub fn allowed_targets(&self) -> &'static str {
        match self {
            IssueStatus::Backlog => "todo/in_progress/done/blocked/cancelled",
            IssueStatus::Todo => "in_progress/done/blocked/cancelled",
            IssueStatus::InProgress => "in_review/done/blocked/cancelled",
            IssueStatus::InReview => "in_progress/done/blocked/cancelled",
            IssueStatus::Blocked => "todo/in_progress/cancelled",
            IssueStatus::Done => "（终态）",
            IssueStatus::Cancelled => "backlog（issue.reopen）",
        }
    }
}

impl std::fmt::Display for IssueStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 评论类型：普通评论 / 状态变更痕迹 / 系统写入（autopilot、回流等）；
/// 扩展：讨论发言 / 提问 / 交付物回流（信封 `board.comment.post` 的
/// `mtype` 与之对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommentType {
    Comment,
    StatusChange,
    System,
    Discussion,
    Question,
    Delivery,
}

impl CommentType {
    pub fn as_str(&self) -> &'static str {
        match self {
            CommentType::Comment => "comment",
            CommentType::StatusChange => "status_change",
            CommentType::System => "system",
            CommentType::Discussion => "discussion",
            CommentType::Question => "question",
            CommentType::Delivery => "delivery",
        }
    }

    #[allow(clippy::should_implement_trait)] // lenient parser with fallback; deliberately NOT std::str:FromStr (no Err semantics)
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "comment" => Some(CommentType::Comment),
            "status_change" => Some(CommentType::StatusChange),
            "system" => Some(CommentType::System),
            "discussion" => Some(CommentType::Discussion),
            "question" => Some(CommentType::Question),
            "delivery" => Some(CommentType::Delivery),
            _ => None,
        }
    }
}

/// 优先级档位（整数落库，0=低 … 3=紧急；便于排序与过滤）。
pub mod priority {
    pub const LOW: i32 = 0;
    pub const MEDIUM: i32 = 1;
    pub const HIGH: i32 = 2;
    pub const URGENT: i32 = 3;

    /// 入参 priority 解析**单一真相源**（WSAPI / agent 工具 / autopilot 全
    /// 创建-更新-过滤路径共用）：提供了就必须是 0-3 整数，越界/非整数
    /// loud 报错；字段缺席或 null = `None`（缺省语义由调用方决定——建单
    /// 回落 [`MEDIUM`]、patch 不改、过滤不过滤）。
    ///
    /// BUG-20261125-080：此前 WSAPI 位点是裸 `as_i64 → as i32`，超 i32
    /// 值域的输入（如 2^31）静默截断成负优先级入库（store 层无二次校验
    /// 直通 DB）；board_issue 工具的同名校验是独立手写副本（漂移风险）。
    /// 两面统一收拢到本函数。
    pub fn parse_priority(v: Option<&serde_json::Value>) -> Result<Option<i32>, String> {
        match v {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(other) => {
                let n = other
                    .as_i64()
                    .ok_or_else(|| "priority must be an integer (0-3)".to_string())?;
                if n >= LOW as i64 && n <= URGENT as i64 {
                    Ok(Some(n as i32))
                } else {
                    Err(format!(
                        "priority {n} out of range (0=low 1=medium 2=high 3=urgent)"
                    ))
                }
            }
        }
    }
}

/// 派发记录状态（表 `issue_dispatch.state`；超时/取消策略在此基础上扩展）。
pub mod dispatch_state {
    /// 已派发，等 worker 回报（peer_chat_callback）。
    pub const DISPATCHED: &str = "dispatched";
    /// worker 已出队开跑（goal 重平衡信号：queued vs executing 的
    /// 分界——重平衡只挪 queued 单，running 单不可迁移）。由 worker 出队时
    /// 经 nb_bus `task.started` 上报（信封 ns="task"）。
    pub const RUNNING: &str = "running";
    /// worker 成功回报（写回结果评论 + issue → in_review）。
    pub const DONE: &str = "done";
    /// worker 汇报失败 / RPC 送达失败 / 超时 sweep 兜底。
    pub const FAILED: &str = "failed";
    /// 管理端主动取消（per-task cancel；终结动作见 store 的
    /// cancel_dispatch / fail_dispatch）。
    pub const CANCELLED: &str = "cancelled";
}

/// 派发记录（表 `issue_dispatch`；派发链路：issue ↔ peer_chat task 绑定）。
/// task_id 是 peer_chat_callback 的写回路由键。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DispatchRecord {
    pub task_id: String,
    pub issue_id: i64,
    /// 派发目标节点 id（worker）。
    pub worker_id: String,
    /// [`dispatch_state`] 词表。
    pub state: String,
    pub dispatched_at: i64,
    pub completed_at: Option<i64>,
    /// 派发代际号（a ④）：首派 0、第 N 次重派 N-1（落库时按该
    /// issue 已有派发行数计算）。随派发下行到 worker、写回原样回声——
    /// 写回闸据此拒绝旧代迟到回调覆盖新一代派发状态。
    pub generation: i64,
    /// worker 失败分类（v31，评论去 IPC 化）：写回漏斗终结失败派发时
    /// 落列（B 端结构化产出 + 交付守卫合成值）；`None` = 该行无失败
    /// 产出（成功派发/旧行）。机器消费（重派决策 fail_class 词表过滤）
    /// 走列；评论标记行降级为人读镜像。**值域不经列层校验**——列是
    /// 传输，白名单语义在消费端保留（未知值照旧被过滤）。
    #[serde(default)]
    pub fail_class: Option<String>,
    /// 评审缺口类（v31）：评审漏斗落 ❌ 重派评论时落列
    ///（[`crate::disposition`] GapKind 词）。`None` = 无评审产出。
    #[serde(default)]
    pub gap_kind: Option<String>,
    /// 跨轮缺口清单 JSON（v31）：评审漏斗结转后清单（`Vec<LedgerItem>`
    /// serde JSON，parse/render 互逆形态）。评审轮机器消费（缺口清账
    /// 注入）走列；评论标记段降级为人读镜像。`None` = 无清单（首评/
    /// 旧行/清单空）。只有评审节点写列——B 端/worker/人工不触本列，
    /// 旧评论作者限定防伪造语义在列形态天然成立。
    #[serde(default)]
    pub gaps_json: Option<String>,
}

/// 自检取证在途路由持久行（表 `selfcheck_pending`）。
/// selfcheck 派发不写 `issue_dispatch`（写了会被 Route 0 当交付写回），
/// 路由键以本表持久化：gateway 重启后内存注册表清零，worker 取证回调凭
/// 本表兜底路由；`status`/`response` 同时是二段验收状态机——`None` =
/// 回调未到（可被恢复轮询捞回），`Some` = 已路由待二段完成（完成删行）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelfcheckPendingRow {
    pub task_id: String,
    pub issue_id: i64,
    /// 派发目标节点 id（worker；恢复轮询目标）。
    pub worker_id: String,
    /// 回调状态（"ok"/"error"；NULL = 回调未到）。
    pub status: Option<String>,
    /// 回调取证内容（与 status 同批烧入）。
    pub response: Option<String>,
    pub created_at: i64,
}

/// 试玩取证路由行（表 `playtest_pending`，P3b 机器行为闸）——与
/// [`SelfcheckPendingRow`] 同形态：派发不写 issue_dispatch，路由键持久化
/// + 回调状态机（NULL = 回调未到；Some = 已烧入待定案臂消费，完成删行）。
pub struct PlaytestPendingRow {
    pub task_id: String,
    pub issue_id: i64,
    /// 派发目标节点 id（worker；恢复轮询目标）。
    pub worker_id: String,
    /// 回调状态（"ok"/"error"；NULL = 回调未到）。
    pub status: Option<String>,
    /// 回调试玩报告正文（与 status 同批烧入）。
    pub response: Option<String>,
    pub created_at: i64,
}

/// 挑战入口关闭记录（表 `challenge_gate`，v32 评论去 IPC 化）：源单终结
/// 挑战链数达 `challenge.max_chains_per_issue` 后入口关闭的**机器事实**——
/// 行在场 = 入口关闭中（每单至多一条，`issue_id` 主键）。重开判据 =
/// 源单现算 intent 指纹 ≠ [`Self::intent_hash`]（关闭时点锚，单据内容
/// 变化后自动重开）。机器消费面三处（bot 挑战受理闸 / dispatch 廉价
/// 确认段 / 人工重派意图检查）全部读本表；「⛔ 挑战入口关闭」评论只是
/// 人读通知，不承载解析契约。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeGate {
    pub issue_id: i64,
    /// 关闭时点的源单 intent 指纹（`intent::intent_fingerprint` 产物）。
    pub intent_hash: String,
    /// 关闭时点的终结挑战链数（廉价确认段文案素材）。
    pub chains: u32,
    /// 首次关闭时刻（Unix 秒；重复收口不改写）。
    pub closed_at: i64,
}

/// 接力轮次形态（表 `relay_round.form`，v33 评论去 IPC 化；线值
/// `handoff` | `self-relay`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RelayForm {
    /// 换人接力：后继节点核查并续完上游交付。
    Handoff,
    /// 自继续：无可换后继，原 worker 带前轮基础自继续。
    SelfRelay,
}

impl RelayForm {
    pub fn as_str(&self) -> &'static str {
        match self {
            RelayForm::Handoff => "handoff",
            RelayForm::SelfRelay => "self-relay",
        }
    }

    /// 库内线值解析（未知值 = None——调用方诚实报错不猜）。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "handoff" => Some(RelayForm::Handoff),
            "self-relay" => Some(RelayForm::SelfRelay),
            _ => None,
        }
    }
}

/// 接力轮次生命周期状态（表 `relay_round.state`，线值 `open` |
/// `confirmed` | `rejected`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelayRoundState {
    /// 接力派发成功、后继交付尚未定案（闭合判定 / reject 消耗的资格态）。
    Open,
    /// 后继（或自继续）交付验收通过，本单收货。
    Confirmed,
    /// 接力 worker 判定上游交付方向性错误，已退回原 worker 定向整改
    ///（仅 `Handoff` 形态可到达）。
    Rejected,
}

impl RelayRoundState {
    pub fn as_str(&self) -> &'static str {
        match self {
            RelayRoundState::Open => "open",
            RelayRoundState::Confirmed => "confirmed",
            RelayRoundState::Rejected => "rejected",
        }
    }

    /// 库内线值解析（未知值 = None——调用方诚实报错不猜）。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "open" => Some(RelayRoundState::Open),
            "confirmed" => Some(RelayRoundState::Confirmed),
            "rejected" => Some(RelayRoundState::Rejected),
            _ => None,
        }
    }
}

/// 接力确认轮次（表 `relay_round`，v33 评论去 IPC 化）：同因 UNSURE 达闸
/// 后的换人验证闭环一轮的**机器事实**。一行 = 一轮接力：开轮（接力派发
/// 成功）→ 终态两臂（[`RelayRoundState::Confirmed`] 收货 /
/// [`RelayRoundState::Rejected`] 退回上游）。机器消费面四处（闭合判定 /
/// reject 消耗判定 / 自继续连续计数 / 上游回查）全部读本表；「🔀 接力」
/// 「✅ 接力确认闭合」「↩️ 接力 reject 退回」三条系统评论只是人读镜像，
/// 不承载解析契约——行与镜像评论同一事务落库，不存在「评论落了账本
/// 没落」的错配态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayRound {
    pub id: i64,
    pub issue_id: i64,
    pub form: RelayForm,
    /// 开轮时的上游 worker（reject 退回目标 / 闭合评论文案素材）。
    pub upstream: String,
    /// 接力目标（`Handoff` = 后继节点 id；`SelfRelay` = 上游 worker）。
    pub target: String,
    /// 自继续轮次序号（`Handoff` 恒 0）。
    pub self_round: u32,
    pub state: RelayRoundState,
    /// 开轮人读通知评论 id（人工介入判据的时序锚：其后出现 admin 评论 =
    /// 自继续计数作废）。镜像面软引用，不设外键。
    pub anchor_comment_id: i64,
    pub created_at: i64,
    /// 终态落定时刻（`Open` = None）。
    pub closed_at: Option<i64>,
}

/// 开轮输入（[`crate::store::BoardStore::open_relay_round`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRelayRound {
    pub issue_id: i64,
    pub form: RelayForm,
    pub upstream: String,
    pub target: String,
    pub self_round: u32,
}

/// 挑战诱导段（表 `challenge_nudge`，v33 评论去 IPC 化）：评审面落板的
/// 挑战诱导段原文——dispatch 组装随重派包注入 worker 提示词的载荷。
/// 每单至多一条（`issue_id` 主键），写入 = 覆盖为最新。机器消费面两处
/// （评审「已诱导过」闩 = 行在场 / dispatch 载荷 = 行 `content` 且
/// [`Self::created_at`] 不早于最新派发时点）全部读本表；四个落板点的
/// 诱导评论只是人读镜像。轮次绑定语义不变：载荷只对紧随其后那一次
/// 重派生效。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeNudge {
    pub issue_id: i64,
    /// 诱导段原文（schema 全文 + 分叉指令；逐字随包）。
    pub content: String,
    /// 落板时刻（Unix 秒；轮次绑定判据的锚）。
    pub created_at: i64,
}

// ---------------------------------------------------------------------------
// 实体
// ---------------------------------------------------------------------------

/// Issue（看板核心实体；表 `issue`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Issue {
    pub id: i64,
    /// 人读编号，如 ``（workspace 前缀 + 自增 counter）。
    pub number: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub status: IssueStatus,
    pub priority: i32,
    /// 多态指派：manager_self 或 worker；未指派为 None。
    pub assignee: Option<crate::assignment::AssignmentType>,
    pub assignee_id: Option<String>,
    pub creator: crate::assignment::Actor,
    pub parent_issue_id: Option<i64>,
    pub project_id: Option<i64>,
    /// 截止时间（Unix 秒）。
    pub due_date: Option<i64>,
    /// 看板列内排序位（拖拽用）。
    pub position: i64,
    /// 验收标准（JSON 或自由文本；完成判定：manager agent 自判 done）。
    #[serde(default)]
    pub acceptance_criteria: Option<String>,
    /// 来源（autopilot/cron/channel/...；MVP 仅记录，不做路由）。
    pub origin: Option<TaskOrigin>,
    /// Swarm （planner 拆解）：派发需求角色（匹配器硬条件；None=不限）。
    #[serde(default)]
    pub required_role: Option<String>,
    /// Swarm：派发需求标签（匹配器硬条件；空=不限）。
    #[serde(default)]
    pub required_tags: Vec<String>,
    /// 集群专业职能框架：派发需求职能 slug（`family[:spec]`，精确
    /// 匹配无继承；None/空 = 不限职能）。
    #[serde(default)]
    pub required_profession: Option<String>,
    /// 环境能力硬条件：派发需求节点能力词（与
    /// 节点宣告的 capabilities 同词表；匹配是全量硬闸、不参与松弛，见
    /// matcher 硬条件 5）；空 = 无能力需求。
    #[serde(default)]
    pub required_capabilities: Vec<String>,
    /// 派发需求运行时后端：`process`|`vm`，与节点
    /// 宣告的 runtime_backend 精确匹配（大小写不敏感；节点未宣告 =
    /// fail-closed 排除，不参与松弛，见 matcher 硬条件 6）；None/空 =
    /// 无需求不过闸（旧节点混编零回归）。
    #[serde(default)]
    pub required_backend: Option<String>,
    /// 交付证据契约：AC 含 file: 类锚点 → 建单时
    /// 自动置位（统一定义在 [`crate::store::BoardStore::create_issue`]，
    /// 按 `has_file_anchor` 谓词）；置位后验收 PASS 必须有交付记录背书
    /// （delivered/confirmed），缺失 = 评审门降级 FAIL「缺交付证据」。
    /// 只读字段（无 patch 面）：由 AC 内容决定，不是人工意志位。
    #[serde(default)]
    pub requires_evidence: bool,
    /// 取消单「永久收起」标记（清理出口）：任何前端表面都不再出现，
    /// 即使「显示已取消」开关打开。board.db 仍保留行（审计链完整）。
    #[serde(default)]
    pub hidden: bool,
    /// 质量档（v25 列；看板人工触点体系）：'' = 标准（默认，无触点）/
    /// `experience` = 体验型（规格确认 + 原型里程碑两触点）。空串/未知值
    /// 均按标准档处理（读取宽容，写入收口在 WSAPI issue.create）。
    #[serde(default)]
    pub quality: String,
    /// 任务级无人值守覆盖（v25 列）：None = 继承项目/配置默认；
    /// Some(true/false) = 显式覆盖。沿 conflict_frozen 的 Option 形态——
    /// None 是「未表态」，不是 false。
    #[serde(default)]
    pub unattended: Option<bool>,
    /// 原型里程碑单标记（v26 列；触点体系 P3）：planner 拆解体验型
    /// 任务时把首个可运行构建的子单标为里程碑单——其评审链先过机器
    /// 行为闸再挂原型触点卡。父单非 experience 档时该标记无消费方
    /// （confirm_plan 落库前归一清零）。
    #[serde(default)]
    pub milestone: bool,
    /// 执行团队档覆盖（v29 列；看板执行团队双档）：None = 未表态，继承
    /// 项目档（[`Project::execution`]）动态解析——项目改档对未显式表态的
    /// 子单即时生效；Some = 单据显式覆盖。planner 拆解的子单不落显式值
    /// （INSERT 缺列 = NULL = 继承），继承零拷贝。改档窗口闸（backlog/todo）
    /// 与写入收口在 [`crate::store::BoardStore::set_issue_execution`]。
    #[serde(default)]
    pub execution: Option<ExecutionTier>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Issue {
    /// 质量档是否为体验型（`experience`；trim + 大小写不敏感——读取宽容
    /// 是 quality 字段声明的既定语义）。**单一真相源**：规格闸
    /// （spec_gate_decision）、milestone 归一（confirm_plan）、原型机器闸
    /// （is_prototype_gate_target）三消费点统一走此 helper——此前原型闸
    /// 用裸 `== "experience"`（不 trim 不折叠大小写），`"Experience"` 档
    /// 会挂上规格触点与里程碑标记却在原型闸静默落空（同族解析漂移）。
    pub fn is_experience_quality(&self) -> bool {
        self.quality.trim().eq_ignore_ascii_case("experience")
    }
}

/// 任务来源（issue.origin_type + origin_id 的组合形状）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskOrigin {
    /// 来源种类，如 "autopilot" / "cron" / "channel" / "cli"。
    pub origin_type: String,
    /// 来源 id（cron job id、通道消息 id 等）。
    pub origin_id: String,
    /// 来源坐标映射（JSON 落 origin_meta 列；flow 模板 land 时写入）。
    /// 语义由来源方定义（如 `{"owner":..,"repo":..,"number":..}`），board
    /// 只存取不解释；v1 旧单无此字段（DEFAULT 空 map）。
    #[serde(default)]
    pub origin_meta: BTreeMap<String, String>,
}

/// 评论（表 `comment`；`parent_id` 支持一层线程， UI 展开）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Comment {
    pub id: i64,
    pub issue_id: i64,
    pub author: crate::assignment::Actor,
    pub content: String,
    pub parent_id: Option<i64>,
    pub ctype: CommentType,
    pub created_at: i64,
}

/// 恢复动作系统评论稳定文案（评审窗口锚单一真相源）。
///
/// 恢复动作（人工 `review.retrigger` / `board.resume` 续做收口）是对旧轮
/// 结果的人工处置——处置时刻开启的新一轮评审必须从处置时刻起算轮次窗口
/// （`board_resume` 与 retrigger 都**不产生新派发行**，最新派发
/// `dispatched_at` 锚不推进：旧轮 worker 升级声明/挑战块永久命中，重评
/// 二次停车死循环，NB-49 实证）。构造点（web `review.retrigger` 两臂 +
/// `board.resume` 完成臂）与消费点（bot 评审窗口 cut 计算）必须引用同一
/// 常量——文案改动只动这里。
pub const RECOVERY_RETRIGGER_ESCALATED: &str = "🔁 人工打回升级停车（review.retrigger）";
pub const RECOVERY_RETRIGGER_REVIEW: &str = "🔁 人工触发重新验收评审（review.retrigger）";
pub const RECOVERY_RESUME_DONE: &str = "🔄 停车续做（board.resume）完成：";
pub const RECOVERY_ACTION_MARKERS: &[&str] = &[
    RECOVERY_RETRIGGER_ESCALATED,
    RECOVERY_RETRIGGER_REVIEW,
    RECOVERY_RESUME_DONE,
];

/// 从评论组提取最新恢复动作时刻（纯函数）：`ctype=System` 且内容含任一
/// [`RECOVERY_ACTION_MARKERS`] 的最新 `created_at`；无恢复动作 = `None`。
pub fn latest_recovery_action_at(comments: &[Comment]) -> Option<i64> {
    comments
        .iter()
        .filter(|cm| {
            cm.ctype == CommentType::System
                && RECOVERY_ACTION_MARKERS
                    .iter()
                    .any(|m| cm.content.contains(m))
        })
        .map(|cm| cm.created_at)
        .max()
}

/// 时间线条目（表 `activity_log`；details 为 JSON 字符串）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityLog {
    pub id: i64,
    pub issue_id: i64,
    pub actor: crate::assignment::Actor,
    pub action: String,
    #[serde(default)]
    pub details: Option<String>,
    pub created_at: i64,
}

/// 审计决策行（全自动流转 / 决策流视图）：`auto_decide` 活动 + 关联
/// 单据编号/标题（JOIN 补齐，决策列表直接可读）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditDecisionRow {
    #[serde(flatten)]
    pub activity: ActivityLog,
    pub issue_number: String,
    pub issue_title: String,
}

/// 回滚先例行（判例沉淀）：一条「自动决策被人工回滚」的活动记录 + 关联
/// 单据编号/标题 + 原决策内容。数据面产物，供评审提示词参考注入
/// （渲染侧带数据非指令护栏，见 nemesis-prompts `board::render_precedents_block`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackPrecedent {
    /// 回滚活动 id（activity_log.id）。
    pub rollback_activity_id: i64,
    /// 关联单据编号（如）。
    pub issue_number: String,
    /// 单据标题。
    pub issue_title: String,
    /// 原自动决策内容（audit_rollback → 原 auto_decide details JSON；
    /// done_rollback → 「done（自动收货）」占位——终态回滚无独立决策记录可考）。
    pub decision: String,
    /// 回滚原因（done_rollback 内嵌 reason；audit_rollback 无 → 空）。
    pub rollback_reason: String,
}

/// 订阅者（表 `issue_subscriber`；通知投递接通道）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subscriber {
    pub issue_id: i64,
    pub subscriber: crate::assignment::Actor,
    #[serde(default)]
    pub reason: String,
}

/// 项目状态（全自动流转）：主链 `active → in_progress → completed`，
/// 归档旁路 `archived`。`pending_confirm` 为需求开发流程（requirement-dev）
/// 的前置环节态——方案确认人工闸（确认 → active / 放弃 → archived；驳回
/// 重起草是状态内动作不走转移）；进入入口两个 = 创建分派 + 归档重开的
/// 对称恢复（方案确认环节归档的项目恢复回原位，守卫见 update_project）。
/// 合法转移表见 [`crate::project_state`]；
/// 存量库中的未知字符串在读取时宽容映射 `active`（[`crate::store`] row
/// 映射统一收口）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectStatus {
    Active,
    /// 方案确认环节（requirement-dev 创建即入；方案确认人工闸——确认前
    /// 拆解闸拒行）。其余类型不会进入本态。
    PendingConfirm,
    InProgress,
    Completed,
    Archived,
}

impl ProjectStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProjectStatus::Active => "active",
            ProjectStatus::PendingConfirm => "pending_confirm",
            ProjectStatus::InProgress => "in_progress",
            ProjectStatus::Completed => "completed",
            ProjectStatus::Archived => "archived",
        }
    }

    /// 全部合法状态词表（写路径报错 / 读路径 WARN 的提示文案同源——新增
    /// 状态只改这里与三个 match，不再散落字符串清单）。
    pub const ALL_STATUS_VALUES: &[&str] = &[
        "active",
        "pending_confirm",
        "in_progress",
        "completed",
        "archived",
    ];

    /// 从库里的字符串解析（未知名回退 `None`，由调用方决定宽容/报错）。
    #[allow(clippy::should_implement_trait)] // lenient parser with fallback; deliberately NOT std::str:FromStr (no Err semantics)
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "active" => Some(ProjectStatus::Active),
            "pending_confirm" => Some(ProjectStatus::PendingConfirm),
            "in_progress" => Some(ProjectStatus::InProgress),
            "completed" => Some(ProjectStatus::Completed),
            "archived" => Some(ProjectStatus::Archived),
            _ => None,
        }
    }

    /// 人读的合法目标集（错误提示用）。
    pub fn allowed_targets(&self) -> &'static str {
        match self {
            ProjectStatus::Active => "in_progress/archived",
            // 确认 → active（放行拆解）；放弃 → archived。
            ProjectStatus::PendingConfirm => "active（确认）/archived（放弃）",
            ProjectStatus::InProgress => "completed/archived",
            // completed → in_progress 为项目级验收 FAIL 自动回退预留。
            ProjectStatus::Completed => "archived/in_progress",
            // 重开回 active；requirement-dev 方案确认环节（phase 处于步骤
            // 1~2 相位）归档的项目对称恢复回 pending_confirm（守卫在
            // update_project）。
            ProjectStatus::Archived => "active（重开）/pending_confirm（方案确认环节对称恢复）",
        }
    }
}

impl std::fmt::Display for ProjectStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 项目（表 `project`；MVP 仅分组聚合用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// 状态词表：`active / pending_confirm / in_progress / completed /
    /// archived`（状态机，
    /// 合法转移见 [`crate::project_state`]）。落库为自由字符串——前端兼容
    /// 旧值；写入校验收口在 [`crate::store::BoardStore::update_project`]。
    pub status: String,
    pub priority: i32,
    pub lead: Option<crate::assignment::Actor>,
    #[serde(default)]
    pub icon: String,
    /// 项目级验收标准（v10 列；空 = 无）。收口验收聚合父单 AC 时本字段
    /// 排首位——project.create/patch 写入，完成判定真实消费（此前只存父单，
    /// 项目级标准无处安放）。
    #[serde(default)]
    pub acceptance_criteria: String,
    /// 项目档案目录绝对路径（v12 列；看板项目档案 goal）。None =
    /// 存量项目/未绑定——不参与档案管线（投影/里程碑写入全部跳过，不回填）。
    /// **绑定不可变**：仅 create_project 写入一次，此后改名不改目录；
    /// ProjectPatch 刻意不含本字段（无任何修改入口）。
    #[serde(default)]
    pub directory: Option<String>,
    /// 冲突冻结标志（v14 列；看板项目档案 goal）。true = 项目域冻结：
    /// 新派发被闸拒绝、合并只登记 pending_merges 不合入。只限本项目（不株连
    /// 其他项目），不动 ProjectStatus 状态机。系统管理（冲突停车置位 /
    /// `project.resume` 解除），ProjectPatch 刻意不含。
    #[serde(default)]
    pub conflict_frozen: bool,
    /// 待补合并队列（v14 列 JSON；看板项目档案 goal）。冻结期在途
    /// 交付「收到→入档案→不合入」，未合入变更集按完成顺序登记于此；
    /// 解冻后串行补合并（补合并再冲突→再走漏斗）。系统管理，ProjectPatch
    /// 刻意不含。
    #[serde(default)]
    pub pending_merges: Vec<PendingMerge>,
    /// 项目级无人值守默认（v25 列；看板人工触点体系）：None = 按 config
    /// `board.attendance.mode` 全局默认；Some(true) = 本项目一路走到底
    /// （触点只记档不等待）；Some(false) = 本项目强制人工检查点。就地翻转
    /// （规格确认卡「别再问我」）走系统管理 setter（`set_project_unattended`），
    /// ProjectPatch 刻意不含（无人值守是任务声明，不是随手 patch 面）。
    #[serde(default)]
    pub unattended: Option<bool>,
    /// 项目执行团队档（v29 列；看板执行团队双档）：`local`（本地档，默认）/
    /// `cluster`（集群档）。辖下未显式表态的子单动态继承此档；写入收口在
    /// [`crate::store::BoardStore::set_project_execution`]。读取宽容：库里
    /// 未知值按默认本地档处理。存量库经 ALTER DEFAULT 'local' 全部落本地档
    /// ——「默认本地」是 2026-11-29 拍板语义（存量集群部署行为翻转已在
    /// 计划 §六 声明）。
    #[serde(default)]
    pub execution: ExecutionTier,
    /// 项目类型（v30 列）：手动编排流程的项目身份属性，**创建后不可变**
    /// （见 [`PROJECT_TYPES`] 常量注释）。读取宽容：NULL/未知值落默认
    /// 「项目开发」。
    #[serde(default)]
    pub project_type: String,
    /// 项目编排子阶段（v34 列，见 [`ProjectPhase`]）：`project-dev` 与存量行
    /// 恒空串；`requirement-dev` 用来驱动重启恢复与中段节点流转。系统管理
    /// 字段，写入收口在 [`crate::store::BoardStore::set_project_phase`]，
    /// ProjectPatch 刻意不含。
    #[serde(default)]
    pub phase: String,
    pub created_at: i64,
}

/// 待补合并队列条目：冻结期收到但未合入的变更集登记。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PendingMerge {
    /// 派发任务 id（变更集归属键）。
    pub task_id: String,
    /// 变更集所属 issue。
    pub issue_id: i64,
    /// 变更集安置目录（执行档案落地处，`changeset/` 子目录可再读）。
    pub placement_dir: String,
    /// 登记原因（冻结中 / 冲突停车等，人读）。
    pub reason: String,
    /// 登记时刻（epoch ms）。
    pub parked_at_ms: i64,
}

/// 项目删除统计（[`crate::store::BoardStore::delete_project`] 返回）：
/// 逐表删除行数 + 被删项目身份。项目级删除留痕走 WSAPI 响应体与 tracing
/// 双路——`activity_log` 是 issue 作用域（issue_id NOT NULL），项目删除后
/// 其全部 issue 一并清空，无法承载项目级审计行。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DeletedProjectStats {
    pub project_id: i64,
    pub project_name: String,
    /// 绑定目录（如有）：删除只释放「目录占用」（同名同目录可再建），
    /// 盘上文件零触碰。
    pub directory: Option<String>,
    pub issues: u64,
    pub comments: u64,
    pub attachments: u64,
    pub dependencies: u64,
    pub subscribers: u64,
    pub dispatches: u64,
    pub notifications: u64,
    pub assets: u64,
    pub selfcheck_pending: u64,
    pub playtest_pending: u64,
    pub challenge_gates: u64,
    pub relay_rounds: u64,
    pub challenge_nudges: u64,
    pub activities: u64,
    pub touchpoints: u64,
    pub autopilots: u64,
}

impl DeletedProjectStats {
    /// 全表行数合计（留痕汇总行用）。
    pub fn total_rows(&self) -> u64 {
        self.issues
            + self.comments
            + self.attachments
            + self.dependencies
            + self.subscribers
            + self.dispatches
            + self.notifications
            + self.assets
            + self.selfcheck_pending
            + self.playtest_pending
            + self.challenge_gates
            + self.relay_rounds
            + self.challenge_nudges
            + self.activities
            + self.touchpoints
            + self.autopilots
    }
}

// ---------------------------------------------------------------------------
// 人工触点（看板人工触点体系，v25；表 `board_touchpoints`）
// ---------------------------------------------------------------------------

/// 触点种类（`board_touchpoints.kind`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TouchpointKind {
    /// 规格点火：规划入口的规格蒸馏产物确认（确认前不拆解）。
    Spec,
    /// 原型里程碑：首个可运行构建，过机器行为闸后人工方向校验。
    Prototype,
    /// 标准确认（标准有效性闸批 3）：宿主环境不可达的用户原话标准 /
    /// AI 超范围扩展的人工裁决（接受缺口 / 砍掉扩展 / 返工）。
    Criteria,
    /// 方案确认（requirement-dev 批 2 强人工闸）：方案设计落盘 `docs/plan.md`
    /// 后挂卡等人确认/编辑冻结 AC/驳回重做/放弃。`deadline_ms = 0`（永不超时
    /// 自动默认，且拒绝「别再问我」静音跳过）。
    PlanConfirm,
    /// 人工完整验收（requirement-dev 批 3 双层验收强人工闸）：本地 LLM 自动
    /// 验收 PASS 后挂卡等人做最终验收——验收通过收口 / 打回重新开发 / 打回
    /// 重新处理。`deadline_ms = 0`（永不超时自动默认，且拒绝「别再问我」
    /// 静音跳过）。
    DeliveryAccept,
}

impl TouchpointKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            TouchpointKind::Spec => "spec",
            TouchpointKind::Prototype => "prototype",
            TouchpointKind::Criteria => "criteria",
            TouchpointKind::PlanConfirm => "plan_confirm",
            TouchpointKind::DeliveryAccept => "delivery_accept",
        }
    }
    /// 数据库字符串 → 枚举（命名避开 `FromStr::from_str` 歧义，clippy 纪律）。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "spec" => Some(TouchpointKind::Spec),
            "prototype" => Some(TouchpointKind::Prototype),
            "criteria" => Some(TouchpointKind::Criteria),
            "plan_confirm" => Some(TouchpointKind::PlanConfirm),
            "delivery_accept" => Some(TouchpointKind::DeliveryAccept),
            _ => None,
        }
    }
}

impl std::fmt::Display for TouchpointKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 触点状态（`board_touchpoints.status`；触点自己的状态机，见
/// [`crate::touchpoint`]——不污染 issue 通用状态机，对齐审计回滚先例）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TouchpointStatus {
    /// 等人（deadline 前的唯一活态）。
    Pending,
    /// 人工确认。
    Confirmed,
    /// 超时按机器默认动作收口（沉默 = 显式审计事件）。
    TimeoutDefaulted,
    /// 局部否决（返工）——返工完成后机器闸复验，复验通过回 pending
    /// （勾「改完再看」）或直接继续。
    VetoedLocal,
    /// 改规格否决——按依赖图裁剪未开工受影响子单后重拆重派。
    VetoedSpec,
    /// 人工取消（整单取消）。
    Cancelled,
    /// 震荡熔断停车（同一范围连续 veto_max_rounds 次否决且无机械进展
    /// → 整单停车标「需同步沟通」）。
    ParkedSync,
}

impl TouchpointStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TouchpointStatus::Pending => "pending",
            TouchpointStatus::Confirmed => "confirmed",
            TouchpointStatus::TimeoutDefaulted => "timeout_defaulted",
            TouchpointStatus::VetoedLocal => "vetoed_local",
            TouchpointStatus::VetoedSpec => "vetoed_spec",
            TouchpointStatus::Cancelled => "cancelled",
            TouchpointStatus::ParkedSync => "parked_sync",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(TouchpointStatus::Pending),
            "confirmed" => Some(TouchpointStatus::Confirmed),
            "timeout_defaulted" => Some(TouchpointStatus::TimeoutDefaulted),
            "vetoed_local" => Some(TouchpointStatus::VetoedLocal),
            "vetoed_spec" => Some(TouchpointStatus::VetoedSpec),
            "cancelled" => Some(TouchpointStatus::Cancelled),
            "parked_sync" => Some(TouchpointStatus::ParkedSync),
            _ => None,
        }
    }
    /// 终态（no self-transition；恢复只经显式回滚路径，不在状态机内；
    /// timeout_defaulted 的迟到输入走评论进变更管理，不重开触点）。
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            TouchpointStatus::Confirmed
                | TouchpointStatus::TimeoutDefaulted
                | TouchpointStatus::Cancelled
                | TouchpointStatus::ParkedSync
        )
    }
}

impl std::fmt::Display for TouchpointStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 触点行（表 `board_touchpoints`）。触点单本体 = 普通 issue（本表只存
/// 触点语义字段，不重复单据已有的状态机/评论/任务树）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Touchpoint {
    pub id: i64,
    /// 承载触点单的 issue id（触点卡/决定史评论全在这张单上）。
    pub issue_id: i64,
    /// 归属项目（冗余自 issue.project_id，超时 sweep 按项目过滤用）。
    pub project_id: Option<i64>,
    pub kind: TouchpointKind,
    pub status: TouchpointStatus,
    /// 绝对 deadline（epoch ms）：estop/停机不白等（release 后按真实墙钟
    /// 判定，已过线立即按默认动作收口）。
    pub deadline_ms: i64,
    /// 触点载荷 JSON（spec=规格正文/假设清单/体验验收条款/版本号；
    /// prototype=红队报告/playtest 摘要/资产清单）。结构由挂卡方定义，
    /// board 只存取不解释。
    #[serde(default)]
    pub payload: String,
    /// 人工输入 JSON（确认=空/修订=结构化 delta/否决=范围+原因+改完再看）。
    #[serde(default)]
    pub human_input: String,
    /// 同范围否决轮数（veto_max_rounds 熔断计数器）。
    #[serde(default)]
    pub veto_rounds: i64,
    /// 审计事件数组 JSON（沉默/迟到输入都是显式事件）。
    #[serde(default)]
    pub audit: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 建触点的输入（[`crate::store::BoardStore::create_touchpoint`]）。
#[derive(Debug, Clone)]
pub struct NewTouchpoint {
    pub issue_id: i64,
    pub project_id: Option<i64>,
    pub kind: TouchpointKind,
    /// 绝对 deadline（epoch ms）；调用方按 config 超时换算。
    pub deadline_ms: i64,
    /// 初始载荷 JSON（空 = 超时后由默认动作兜底）。
    pub payload: String,
}

/// 附件元数据（表 `attachment`；只记录元数据，文件上传）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attachment {
    pub id: i64,
    pub issue_id: i64,
    pub filename: String,
    pub storage_path: String,
    pub size: i64,
    pub created_at: i64,
}

/// 通知种类词表（表 `notification.kind`； store + dashboard 收件箱，
/// 经 21 通道的站外投递留）。
pub mod notification_kind {
    /// 被指派（收件人 = 新指派对象）。
    pub const ASSIGNED: &str = "assigned";
    /// 订阅的 issue 有新评论（收件人 = 订阅者/指派 − 评论作者）。
    pub const COMMENTED: &str = "commented";
    /// 评论中被 @（收件人 = 被 @ 且非作者）。
    pub const MENTIONED: &str = "mentioned";
    /// 指派的 issue 状态变化（收件人 = 指派对象 − 操作者；状态在看板列
    /// 可见，订阅者不推——避免 worker 回报写回时对创建者双份轰炸）。
    pub const STATUS_CHANGED: &str = "status_changed";
    /// 派发失败（超时 sweep / worker 离线兜底；收件人 = 创建者 ∪ 指派
    /// 对象 ∪ 订阅者，由 sweep 调用方显式 [`crate::BoardStore::notify`]，
    /// 不走 store 内部钩子）。
    pub const DISPATCH_FAILED: &str = "dispatch_failed";
    /// 重规划建议被策略闸拒绝（autonomous 模式下建议动作
    /// 超约束被拒 → 冻结 + 审计评论 + 本通知显形——宁可停不可闯）。
    pub const REPLAN_BLOCKED: &str = "replan_blocked";
    /// 人工触点挂卡（规格/原型等待确认；收件人 = admin，挂卡即回执——
    /// 系统评论不触发评论通知，触点三拍显式 notify）。
    pub const TOUCHPOINT_PENDING: &str = "touchpoint_pending";
    /// 触点等待提醒（T+10min 一拍；audit `remind` 幂等去重）。
    pub const TOUCHPOINT_REMIND: &str = "touchpoint_remind";
    /// 触点超时通报（按默认继续 / 转同步沟通，已落系统评论）。
    pub const TOUCHPOINT_TIMEOUT: &str = "touchpoint_timeout";
    /// 项目汇报包就绪（收口自动产出；收件人 = admin，正文含报告摘要）。
    pub const REPORT_READY: &str = "report_ready";
    /// 零停车升级行动链异步通知（主链继续流转不阻塞，供用户知情或异步介入）。
    pub const REMEDIATION_ALERT: &str = "remediation_alert";
}

/// 站内通知（表 `notification`；收件人是多态 Actor）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notification {
    pub id: i64,
    pub recipient: crate::assignment::Actor,
    /// [`notification_kind`] 词表。
    pub kind: String,
    /// 单行人读摘要（如 ` 修复登录`）。
    pub title: String,
    /// 正文片段（评论原文 / 变更说明）。
    #[serde(default)]
    pub content: String,
    /// 关联 issue（可空——保留扩展位）。
    pub issue_id: Option<i64>,
    pub read: bool,
    pub created_at: i64,
}

/// 发通知的输入（[`crate::BoardStore::notify`]）。
#[derive(Debug, Clone)]
pub struct NewNotification {
    pub recipient: crate::assignment::Actor,
    pub kind: String,
    pub title: String,
    pub content: String,
    pub issue_id: Option<i64>,
}

// ---------------------------------------------------------------------------
// 输入形状
// ---------------------------------------------------------------------------

/// 建 issue 的输入（[`crate::BoardStore::create_issue`]）。
#[derive(Debug, Clone)]
pub struct NewIssue {
    pub title: String,
    pub description: String,
    pub priority: i32,
    pub assignee: Option<crate::assignment::AssignmentType>,
    pub assignee_id: Option<String>,
    pub creator: crate::assignment::Actor,
    pub parent_issue_id: Option<i64>,
    pub project_id: Option<i64>,
    pub due_date: Option<i64>,
    pub acceptance_criteria: Option<String>,
    pub origin: Option<TaskOrigin>,
    /// Swarm （planner 拆解）：派发需求角色/标签（None/空 = 不限）。
    pub required_role: Option<String>,
    pub required_tags: Vec<String>,
    /// 集群专业职能框架：派发需求职能 slug（None/空 = 不限）。
    pub required_profession: Option<String>,
    /// 环境能力硬条件：派发需求节点能力词
    /// （匹配硬闸、不参与松弛）；空 = 无能力需求。
    pub required_capabilities: Vec<String>,
    /// 派发需求运行时后端：`process`|`vm`，精确匹配 + fail-closed
    /// （不参与松弛）；None/空 = 无需求不过闸。
    pub required_backend: Option<String>,
    /// 质量档（'' = 标准 / `experience` = 体验型；触点体系挂卡依据）。
    pub quality: String,
    /// 任务级无人值守覆盖（None = 继承项目/配置默认）。
    pub unattended: Option<bool>,
    /// 原型里程碑单标记（planner 拆解产出；confirm_plan 按父单质量档
    /// 归一落库——父单非 experience 档时清零）。
    pub milestone: bool,
}

impl Default for NewIssue {
    fn default() -> Self {
        Self {
            title: String::new(),
            description: String::new(),
            priority: priority::MEDIUM,
            assignee: None,
            assignee_id: None,
            creator: crate::assignment::Actor::admin("admin"),
            parent_issue_id: None,
            project_id: None,
            due_date: None,
            acceptance_criteria: None,
            origin: None,
            required_role: None,
            required_tags: Vec::new(),
            required_profession: None,
            required_capabilities: Vec::new(),
            required_backend: None,
            quality: String::new(),
            unattended: None,
            milestone: false,
        }
    }
}

/// 加评论的输入。
#[derive(Debug, Clone)]
pub struct NewComment {
    pub issue_id: i64,
    pub author: crate::assignment::Actor,
    pub content: String,
    pub parent_id: Option<i64>,
    pub ctype: CommentType,
}

/// 列表过滤条件（None 字段不参与过滤；动态 WHERE）。
#[derive(Debug, Clone, Default)]
pub struct IssueFilter {
    pub status: Option<IssueStatus>,
    /// (assignee_type, assignee_id) 精确匹配。
    pub assignee: Option<(crate::assignment::AssignmentType, String)>,
    pub project_id: Option<i64>,
    pub priority: Option<i32>,
    /// 编号/标题子串（大小写不敏感；空串不过滤）。
    pub query: Option<String>,
    /// 排除归档项目（status=archived）名下的子单。无项目单不受
    /// 影响。Default false = 全量（既有内部调用行为不变）；WSAPI issue.list
    /// 按 `include_archived_projects` 入参映射（默认排除——用户面两个页签
    /// 同享一份默认，不留「列表隐藏看板还在」的半吊子）。
    pub exclude_archived_projects: bool,
    /// 排除已取消单。Default false = 全量；WSAPI issue.list 按
    /// `include_cancelled` 入参映射（默认排除，可开关显示）。
    pub exclude_cancelled: bool,
    /// 排除 hidden 单（清理出口——永久收起，没有放行口）。Default
    /// false = 全量（内部调用/详情可）；WSAPI issue.list 恒置 true。
    pub exclude_hidden: bool,
}

/// 部分更新 issue 字段的 patch（None = 不改；本 patch 不含 status/assignee，
/// 二者分别走状态机转移与指派接口，保证审计痕迹完整）。
#[derive(Debug, Clone, Default)]
pub struct IssuePatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub priority: Option<i32>,
    pub project_id: Option<i64>,
    pub due_date: Option<i64>,
    pub position: Option<i64>,
    pub acceptance_criteria: Option<String>,
    pub parent_issue_id: Option<i64>,
}

/// 部分更新项目字段的 patch（None = 不改；status 约定 "active"/"archived"，
/// 归档即软删除——列表仍可见但默认折叠）。
#[derive(Debug, Clone, Default)]
pub struct ProjectPatch {
    pub name: Option<String>,
    pub description: Option<String>,
    pub status: Option<String>,
    pub icon: Option<String>,
    /// 项目级验收标准（v10 列；收口验收聚合输入首位）。None = 不改。
    pub acceptance_criteria: Option<String>,
}

/// 自动化规则（autopilot；表 `autopilot`）：到点建 issue（标题支持
/// `{date}` 占位符）并可向指定节点派活。run 历史不单独建表——每次触发的
/// issue 带 `origin = autopilot/{id}`，按 origin 反查即历史。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Autopilot {
    pub id: i64,
    pub name: String,
    /// cron 表达式（5 段；经 `nemesis-cron` 的 validate_schedule 校验）。
    pub cron: String,
    /// 建 issue 的标题模板（`{date}` → 当地日期 YYYY-MM-DD）。
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub priority: i32,
    pub project_id: Option<i64>,
    /// 派活目标节点 id（空 = 仅建单不派活，MVP 语义）。
    #[serde(default)]
    pub target: String,
    /// 全自动流转：触发建单后自动跑 planner 拆解（仅当 target 为空=
    /// 未预指派 worker 时）。与 `board.plan.auto_confirm`（拆解完是否自动
    /// 发车）正交：auto_plan 管「是否拆解」，auto_confirm 管「拆解完是否
    /// 发车」。DB 列 v9 迁移，serde default false（存量规则行为不变）。
    #[serde(default)]
    pub auto_plan: bool,
    /// UAT F-：验收标准（触发建单时透传给 issue）。空/缺省 = 不填，
    /// 评审保持「验收标准（未提供）」保守转人工的既有语义。DB 列 v15 迁移。
    #[serde(default)]
    pub acceptance_criteria: Option<String>,
    /// 三期：可选绑定发起 session_key（父会话）。绑定的
    /// 规则触发时先验父会话存活（jsonl 在档且非空）：存活 = 建单继承父会话
    /// 近段上下文（description 注入）+ 单据可溯源父会话；消失（清空/删除）
    /// = 规则自动暂停 + 留痕评论，不孤儿运行。None = 未绑定 = 现行行为
    /// 零变化。DB 列 v22 迁移（空串归一 None）。
    #[serde(default)]
    pub session_key: Option<String>,
    /// 触发模式（DB 列 v25 迁移，serde default live = 存量规则行为零变化）：
    /// - [`AUTOPILOT_MODE_LIVE`]：全真执行（建单 + 派发/拆解）；
    /// - [`AUTOPILOT_MODE_SHADOW`]：影子（record-only）——只建单 + 决策意图
    ///   评论 + 本地留痕，不派发不拆解（新规则起步坡道；promote = 改回
    ///   live）。
    ///
    /// 未知值 store 层 loud 拒绝（create/update 双闸），不用静默纠偏。
    #[serde(default = "default_autopilot_mode")]
    pub mode: String,
    pub enabled: bool,
    /// live CronService 对应 job 的 id（`board-ap:{id}` 名字约定）。
    /// CronService 不支持指定 job id（add_job_ext 返回随机 id），只能注册
    /// 后回存映射——启动同步据此判「规则有没有挂上 cron」。
    #[serde(default)]
    pub cron_job_id: Option<String>,
    /// 上次触发时间（Unix 秒；触发落账走 [`crate::BoardStore::mark_autopilot_run`]）。
    #[serde(default)]
    pub last_run_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// 建 autopilot 的输入（[`crate::BoardStore::create_autopilot`]）。
#[derive(Debug, Clone)]
pub struct NewAutopilot {
    pub name: String,
    pub cron: String,
    pub title: String,
    pub description: String,
    pub priority: i32,
    pub project_id: Option<i64>,
    pub target: String,
    pub enabled: bool,
    /// 全自动流转：建单后自动 planner 拆解（同 [`Autopilot::auto_plan`]）。
    pub auto_plan: bool,
    /// UAT F-：验收标准（建单透传，同 [`Autopilot::acceptance_criteria`]）。
    pub acceptance_criteria: Option<String>,
    /// 三期：父会话绑定（同 [`Autopilot::session_key`]）。None = 不绑定。
    pub session_key: Option<String>,
    /// 触发模式（同 [`Autopilot::mode`]；空串 store 归一为 live）。
    pub mode: String,
}

/// 部分更新 autopilot 字段的 patch（None = 不改；cron_job_id/last_run_at
/// 是运行时簿记字段，不进 patch——前者走 `set_autopilot_cron_job`）。
#[derive(Debug, Clone, Default)]
pub struct AutopilotPatch {
    pub name: Option<String>,
    pub cron: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub priority: Option<i32>,
    pub project_id: Option<i64>,
    pub target: Option<String>,
    pub enabled: Option<bool>,
    /// 全自动流转：`Some(v)` = 改 auto_plan（None = 不改）。
    pub auto_plan: Option<bool>,
    /// UAT F-：`Some(v)` = 改验收标准（`Some("")` = 清空，语义同
    /// 不填；None = 不改）。
    pub acceptance_criteria: Option<String>,
    /// 三期：`Some(v)` = 改父会话绑定（`Some("")` = 清空绑定；None =
    /// 不改）。
    pub session_key: Option<String>,
    /// 触发模式：`Some(v)` = 改 mode（promote 路径 shadow→live 走这里；
    /// None = 不改）。非法值 store 层 loud 拒绝。
    pub mode: Option<String>,
}

/// 触发模式值集（单一真相源；store create/update 双闸校验）。
pub const AUTOPILOT_MODE_LIVE: &str = "live";
/// 影子模式值（record-only 起步坡道；见 [`Autopilot::mode`]）。
pub const AUTOPILOT_MODE_SHADOW: &str = "shadow";

/// mode serde default（存量规则零变化）。
fn default_autopilot_mode() -> String {
    AUTOPILOT_MODE_LIVE.to_string()
}

/// mode 值校验（create/update 双闸共用；空串 = live 归一，未知值拒绝）。
pub fn validate_autopilot_mode(mode: &str) -> Result<String, String> {
    match mode.trim() {
        "" => Ok(AUTOPILOT_MODE_LIVE.to_string()),
        m if m == AUTOPILOT_MODE_LIVE => Ok(AUTOPILOT_MODE_LIVE.to_string()),
        m if m == AUTOPILOT_MODE_SHADOW => Ok(AUTOPILOT_MODE_SHADOW.to_string()),
        other => Err(format!(
            "autopilot mode 需要 \"{AUTOPILOT_MODE_LIVE}\"|\"{AUTOPILOT_MODE_SHADOW}\"，收到 \"{other}\""
        )),
    }
}

// ---------------------------------------------------------------------------
// 讨论频道 + 任务资产（Swarm 本地保存；impl-plan）
// ---------------------------------------------------------------------------

/// 频道消息种类词表（`channel_message.mtype`）。先立两态；信封落地
/// 后按需扩展（如 delivery 回流卡）。
pub mod channel_message_type {
    /// 普通发言。
    pub const TEXT: &str = "text";
    /// 系统消息（入频道/离队/派发播报等，不参与发言配额）。
    pub const SYSTEM: &str = "system";
}

/// 线程种类词表（`seq_ledger.thread_kind` + wake 包 `thread.kind` 共用）。
pub mod thread_kind {
    /// issue 评论线程。
    pub const ISSUE: &str = "issue";
    /// 频道讨论线程。
    pub const CHANNEL: &str = "channel";
}

/// 讨论频道（表 `channel`；`name` 含 `#` 前缀存储，如 `#dev`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Channel {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub topic: String,
    pub created_at: i64,
}

/// 建频道的输入（[`crate::BoardStore::create_channel`]）。
#[derive(Debug, Clone)]
pub struct NewChannel {
    pub name: String,
    pub topic: String,
}

/// 频道成员（表 `channel_member`；成员是多态 Actor——agent 节点 / admin 人）。
/// `last_seen_message_id` 是未读游标：`list_messages(after_id)` 补拉与前端
/// 翻页共用同一语义。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelMember {
    pub channel_id: i64,
    pub member: crate::assignment::Actor,
    pub last_seen_message_id: i64,
}

/// 频道消息（表 `channel_message`；`parent_id` 引用同频道内消息构成线程）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelMessage {
    pub id: i64,
    pub channel_id: i64,
    pub sender: crate::assignment::Actor,
    pub content: String,
    pub parent_id: Option<i64>,
    /// [`channel_message_type`] 词表。
    pub mtype: String,
    pub created_at: i64,
}

/// 发频道消息的输入（[`crate::BoardStore::append_channel_message`]）。
#[derive(Debug, Clone)]
pub struct NewChannelMessage {
    pub channel_id: i64,
    pub sender: crate::assignment::Actor,
    pub content: String,
    pub parent_id: Option<i64>,
    /// 空串 = [`channel_message_type::TEXT`]。
    pub mtype: String,
}

/// 任务资产索引（表 `asset`；实体落 `workspace/board/assets/<ref>`，库只存
/// 索引——引用与内容分离的本地侧，impl-plan）。不设 TTL：随所属 issue
/// 删除级联清理（多 issue 引用同一 ref 时最后一个解绑才删盘）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardAsset {
    pub id: i64,
    /// 全局唯一引用名（如 `a3f9…-report.md`；信封里以 asset_ref 流转）。
    pub ref_name: String,
    pub origin_issue: Option<i64>,
    pub sha256: String,
    pub size: i64,
    /// 相对 `workspace/board/assets/` 的落盘文件名（= ref）。
    pub path: String,
    pub created_at: i64,
}

/// 登记资产的输入（[`crate::BoardStore::register_asset`]；实体文件由调用方
/// 先落盘，store 只记索引）。
#[derive(Debug, Clone)]
pub struct NewAsset {
    pub ref_name: String,
    pub origin_issue: Option<i64>,
    pub sha256: String,
    pub size: i64,
}

/// seq 台账行（表 `seq_ledger`；`board.sync` 补拉返回的统一形状——issue
/// 评论与频道消息混排，`seq` 是 master 单调序号，worker 的补拉游标）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub seq: i64,
    /// [`thread_kind::ISSUE`] 或 [`thread_kind::CHANNEL`]。
    pub thread_kind: String,
    /// issue id 或 channel id。
    pub thread_id: i64,
    /// 原表行 id（comment.id / channel_message.id）。
    pub message_id: i64,
    pub sender_type: String,
    pub sender_id: String,
    pub content: String,
    pub parent_id: Option<i64>,
    /// comment.ctype / channel_message.mtype。
    pub kind_tag: String,
    pub created_at: i64,
}

/// `post_discussion_envelope` 的结果：首次落库（is_new=true，携带新行 id
/// 与 seq）或重复请求（is_new=false，response 为缓存的首响 JSON）。
#[derive(Debug, Clone)]
pub struct PostedMessage {
    pub is_new: bool,
    pub message_id: i64,
    pub seq: i64,
    pub response: serde_json::Value,
}

/// 经验类别词表（team_memory.category 约定值；.5）。落库不强制
/// 枚举校验（评审 agent 提示词引导四类，词表外值诚实原样存）。
pub mod team_memory_category {
    /// 坑——踩过的雷/避免的做法。
    pub const PITFALL: &str = "pitfall";
    /// 模式——可复用的做法。
    pub const PATTERN: &str = "pattern";
    /// 约定——团队约定/规范。
    pub const CONVENTION: &str = "convention";
    /// 偏好——工具/风格偏好。
    pub const PREFERENCE: &str = "preference";
}

/// 团队经验条目（表 `team_memory`；.5 schema）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamMemoryEntry {
    pub id: i64,
    /// [`team_memory_category`] 词表。
    pub category: String,
    /// 检索键：模块/技术栈标签（注入匹配按 scope 与任务文本比对）。
    pub scope: String,
    pub content: String,
    /// 来源任务编号（如）。
    pub source: String,
    /// 蒸馏者（验收 agent 节点 id）。
    pub author: String,
    /// 被注入次数（衰减依据；重复经验并进旧条目时 +1）。
    pub use_count: i64,
    /// 软删标记（旧经验与实际冲突 → 标记不覆盖）。
    pub deprecated: bool,
    /// Unix 秒。
    pub created_at: i64,
}

/// 新经验条目（验收蒸馏路径的唯一写入口参数）。
#[derive(Debug, Clone)]
pub struct NewTeamMemory {
    pub category: String,
    pub scope: String,
    pub content: String,
    pub source: String,
    pub author: String,
}

// ---------------------------------------------------------------------------
// 编号排序（单一真相源：dossier 档案导出 / wrapup 汇报包共用）
// ---------------------------------------------------------------------------

/// NB-N 编号排序键：可解析的「NB-<整数>」排前按**数值**序；其余垫底按原串
/// 字典序。字典序直排是错的——N≥10 时 "NB-10" < "NB-2"（BUG-20261116-042）。
pub fn issue_number_sort_key(number: &str) -> (u8, i64, String) {
    match number
        .strip_prefix("NB-")
        .and_then(|s| s.parse::<i64>().ok())
    {
        Some(n) => (0, n, String::new()),
        None => (1, 0, number.to_string()),
    }
}

/// 看板单据确定性排序：编号数值序 → id 终序（档案/汇报包按字节可 diff
/// 依赖此序稳定）。dossier 导出与 wrapup 汇报包共用此单一真相源。
pub fn sort_issues_deterministically(issues: &mut [Issue]) {
    issues.sort_by_key(|i| (issue_number_sort_key(&i.number), i.id));
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
