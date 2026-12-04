//! 执行面 backend 抽象 + 多槽注册表（混源计划 B1.1，阶段一在 web 侧做；
//! B2.2 整体下沉编排核心 crate——纯移动零语义）。
//!
//! 目标态（计划 §一）：候选池 = Σ backend.declares() → matcher → submit。
//! 本模块只定义抽象与注册表，**零编排逻辑**——编排（五闸/账务/回灌漏斗）
//! 仍在派发漏斗（本 crate `funnel`/web `dispatch.rs`），本模块是它未来
//! 唯一的执行面出口。
//!
//! cfg 纪律（用户拍板 2026-11-28）：本文件零 `#[cfg(feature = "cluster")]`
//! ——核心编排层独立于集群是硬要求；backend 缺席 = 候选池空 = 诚实停车，
//! 不是编排层消失。B2.2 下沉后本文件住 nemesis-workflow-core，连数据域
//! feature 闸也不复存在（nemesis-board 是本 crate 的无条件依赖）。
//!
//! **接口面与计划 §二 B1.1 的对应**：计划列的六项 id/declares/can_run/
//! submit/cancel/status 全部在列；另加三件执行期必需的机制面（B1.6 自证
//! 纬度内的抽象修正，非语义扩张）：
//! - `begin`/`submit` 两段受理：task_id 必须**先于 claim 存在**
//!   （issue_dispatch 行的主键），而集群 task_id 由 submit_peer_chat 铸造
//!   （任务注册与 prompt 载荷绑定，不能拆到核心）；本地形态 task_id 是纯
//!   铸造。两段之间夹核心簿记（claim→transition→assign），与现网
//!   dispatch_issue_core 的执行序逐位对齐。**档案基线推送在 `submit`
//!   内部前置**（计划 B1.4 ①：submit 先推基线再 wire 发车——begin 后
//!   核心簿记窗口内 claim 已动账，基线推送失败时 backend 自行 fail_task
//!   清理 + 返回 Err = 发车失败任务从未开始，核心统一走漏斗②臂回滚）。
//! - `max_inflight`/`supports_file_anchor` 问询：B1.4 预裁定 ④（backend
//!   报告容量，选择器问询）与 ③（file 锚点 declares 能力）的机制承接。

use std::sync::Arc;

use nemesis_board::{AssignmentType, IssueStatus};
use parking_lot::RwLock;

/// backend 对外宣告的候选执行单元——直接复用 nemesis-board matcher 的
/// `PeerCandidate`（数据域单一真相源，零重映射；matcher/松弛阶梯/兜底
/// 三档全部原样消费）。
pub type BackendCandidate = nemesis_board::matcher::PeerCandidate;

/// 派发请求（backend 无关的统一形状）。begin/submit 两段共用本类型：
/// begin 阶段 `generation` 恒 None（claim 尚未发生），随 submit 下行。
#[derive(Debug, Clone)]
pub struct DispatchRequest {
    pub issue_id: i64,
    /// 展示编号（nemesis_board::Issue.number 原样透传，日志/评审上下文用）。
    pub issue_number: String,
    pub prompt: String,
    /// 派发目标执行单元（候选池中的 node_id；"self" = 本机本地执行面）。
    pub target: String,
    /// 派发代际号：claim 成功的 generation 原样下行，执行器写回时经
    /// `write_back_board_dispatch` 回声——写回闸据此拒绝旧代迟到回调
    /// 覆盖新一代派发。None = 老调用方未带（回声闸放行，兼容存量）。
    pub generation: Option<i64>,
    /// 职能 slug 随派发载荷下行（backend 自行消费或忽略；A 端只传 slug，
    /// 契约文本由执行端本地渲染）。
    pub required_profession: Option<String>,
    /// 项目绑定（B1.4 ①：档案基线前置推送的项目归属——无项目单 = None，
    /// 跳过基线推送，与现网行为一致）。
    pub project_id: Option<i64>,
    /// 派发前状态快照（B1.4 ⑤：submit Err → 核心漏斗②臂回滚目标状态）。
    pub prev_status: IssueStatus,
    /// 派发前指派快照（漏斗②臂 rollback_dispatch_failure 的回滚目标）。
    pub prev_assignee: Option<AssignmentType>,
    /// 派发前指派对象快照（同上，worker id）。
    pub prev_assignee_id: Option<String>,
    /// 无人值守自动放行旗标（BUG：无人值守看板 worker 会话不自动挂审批
    /// 放行）：核心在派发入口按三态解析（单据 > 项目 > 全局 mode，纯内核
    /// `BoardAttendanceConfig::resolve_unattended_pure`）∩ 配置闸
    /// `attendance.unattended_auto_approve` 计算好后随请求下行——backend
    /// 自行消费（集群形态转 wire 载荷 `board_unattended` 键；本地形态
    /// 直接挂会话级放行守卫）。false = attended/关闸（旧行为：高危操作
    /// 逐张审批卡）。
    pub board_unattended: bool,
}

/// submit 受理结果。
#[derive(Debug, Clone)]
pub struct BackendAdmission {
    /// 受理成功的执行单元 canonical 身份——账本 worker_id 记账键
    /// `{canonical}/{task_id}` 用它（B1.4 ②：submit 返回 canonical 身份，
    /// 双身份失配教训的合一落点；本地形态 = "self"，集群形态 = 节点 id）。
    pub canonical_worker: String,
    /// 档案基线 commit id（B1.4 ①：submit 内部前置推送基线成功后的
    /// 产物——milestone 记录 `dispatch_sent` 的事件 payload 用；本地形态
    /// 或无项目单 = None，与现网 push_dispatch_baseline 失败/缺项目时
    /// milestone 不带基线的形态一致）。
    pub baseline_commit: Option<String>,
}

/// 执行面 backend 抽象。一个 backend = 一族执行单元的接入门（本地总线
/// 执行体 / 集群 RPC / 未来容器、VM、专家 agent 档位绑定 = 实现 + 注册，
/// 核心零改动）。
///
/// 失败语义约定（B1.4 ⑤ 预裁定的机制承接）：
/// - `begin` Err = **未受理**（backend 已自行清理内部残留，如集群侧
///   fail_task）→ 调用方走「派发中止」臂（账本收账 + ⛔ 评论），无
///   dispatch 行、无状态变更需要回滚（与现网 push_dispatch_baseline
///   失败路径逐位对齐）；
/// - `submit` Err = **发车失败，任务从未开始** → 调用方统一走核心漏斗
///   ②臂（finish FAILED + 账本收账 + rollback_dispatch_failure + ⛔
///   SEND_FAILURE_MARK 评论，sweep 按 MARK 前缀识别重试候选）；
/// - `submit` Ok = **已受理**——执行体内部异步推进，终态写回走漏斗①臂
///   （worker write_back），送达失败等执行体内部失败同样回灌①臂。
pub trait ExecutionBackend: Send + Sync {
    /// backend 身份（注册表键，如 "local" / "cluster"）。
    fn id(&self) -> &str;

    /// 候选池投影：本 backend 当前可承接的执行单元快照（集群 = 在线
    /// 节点；本地 = "self" 伪节点）。不可用 backend 返回空池 + status
    /// 报障——候选池合并自然跳过，不参与匹配。
    fn declares(&self) -> Vec<BackendCandidate>;

    /// 动态承接问询（请求级能力闸；declares 静态池之外的逐请求判断）。
    /// `Ok(false)` = 本 backend 不承接该请求（选择器过滤）；`Err` =
    /// 问询失败，按不可承接处理。
    fn can_run(&self, req: &DispatchRequest) -> Result<bool, String>;

    /// 容量问询（B1.4 ④）：指定执行单元的在途派发上限；`None` = 不限。
    /// 选择器的在途满载闸（inflight_full 同语义）按此问询。
    fn max_inflight(&self, node_id: &str) -> Option<u32>;

    /// file: 锚点可达能力（B1.4 ③）：指定执行单元能否承接带 `file:` 锚点
    /// 的任务（执行根在本机 = true；远端节点按宣告）。
    fn supports_file_anchor(&self, node_id: &str) -> bool;

    /// 受理第一段：铸造 task_id（集群 = submit_peer_chat 任务注册——纯
    /// 内存铸造 + TaskManager 挂账；本地 = `local-{uuid}` 纯铸造）。返回
    /// 的 task_id 供核心簿记（claim/账本开账）。**不含副作用面**：档案
    /// 基线推送与 wire 发车都在 [`ExecutionBackend::submit`]。
    fn begin(&self, req: &DispatchRequest) -> Result<String, String>;

    /// 受理第二段：档案基线前置推送（集群臂有项目单时）+ 真正发车
    /// （核心簿记 claim→transition→assign 之后调用）。`task_id` = begin
    /// 返回、经核心簿记穿回的派发主键（issue_dispatch 行主键，wire 载荷
    /// / 写回路由键）。见 trait 级失败语义约定。
    fn submit(&self, task_id: &str, req: DispatchRequest) -> Result<BackendAdmission, String>;

    /// 目标身份归一（B1.6 抽象修正，双身份失配第三处落点的接缝化）：
    /// 展示名/别名/大小写回落 → canonical 节点 id（集群形态委托
    /// `Cluster::canonical_peer_id`；本地/假执行体 = 透传）。`None` =
    /// 注册表无此节点——调用方诚实报「未知节点」，不再放行原名去
    /// backend 内部撞墙。默认实现 = 透传。
    fn canonical_target(&self, target: &str) -> Option<String> {
        Some(target.to_string())
    }

    /// 生命周期叫停（cancel / rebalance 撤旧 / estop 遍历注册表；核心
    /// 侧 claim 竞态 / 状态转移失败两臂的清理出口——B1.6 抽象修正：
    /// 清理不再穿透 trait 直达 cluster）。`reason` = 取消原因（远端
    /// fail_task 透传留痕）；`Ok(bool)` = 是否真的叫停了一个已受理
    /// 任务（集群形态 = fail_task 的 bool 透传；本地 fire-and-forget
    /// 恒 false = 诚实报告无可叫停）。
    fn cancel(&self, task_id: &str, reason: &str) -> Result<bool, String>;

    /// 可用性问询（选择器入口闸；`Err` = 本轮候选池合并跳过该 backend）。
    fn status(&self) -> Result<(), String>;
}

/// 多槽注册表（`Vec<Arc<dyn ExecutionBackend>>`，插入序稳定）。取代
/// `LOCAL_DISPATCH_EXECUTOR` OnceLock 单槽（原 web dispatch.rs:2571）——
/// 废除在 B1.2 本地执行体注册、消费方切注册表后完成（阶段一加法红线：
/// 旧路径验证后才退场；B2.2 起注册表真相源住本模块）。
static EXECUTION_BACKENDS: RwLock<Vec<Arc<dyn ExecutionBackend>>> = RwLock::new(Vec::new());

/// 注册一个执行面 backend（按 id upsert：同 id 重注册 = 原位替换——网关
/// 重新装配语义；不同 id 追加尾部）。线程安全（内部写锁，注册发生在
/// 装配期，无热路径竞争面）。
pub fn register_execution_backend(backend: Arc<dyn ExecutionBackend>) {
    let backend_id = backend.id().to_string();
    let mut slots = EXECUTION_BACKENDS.write();
    if let Some(pos) = slots.iter().position(|b| b.id() == backend_id) {
        slots[pos] = backend;
        tracing::info!("[Board] 执行面 backend 已原位替换：{backend_id}");
    } else {
        tracing::info!("[Board] 执行面 backend 已注册：{backend_id}");
        slots.push(backend);
    }
}

/// 注册表快照（插入序稳定；选择器按序合并候选池，matcher 自身的
/// 分数↓负载↑name 排序使插入序不影响选点结果）。
pub fn execution_backends() -> Vec<Arc<dyn ExecutionBackend>> {
    EXECUTION_BACKENDS.read().clone()
}

/// 按 backend id 查找。
pub fn execution_backend_by_id(id: &str) -> Option<Arc<dyn ExecutionBackend>> {
    EXECUTION_BACKENDS
        .read()
        .iter()
        .find(|b| b.id() == id)
        .cloned()
}

/// 按执行单元 node_id 找归属 backend（候选池归属路由：选择器选出
/// node_id 后，派发请求只发给宣告它的 backend；首个宣告者胜出——
/// 同 id 双宣告是装配错误，注册期应避免）。
pub fn owner_backend_of_node(node_id: &str) -> Option<Arc<dyn ExecutionBackend>> {
    EXECUTION_BACKENDS
        .read()
        .iter()
        .find(|b| b.declares().iter().any(|c| c.id == node_id))
        .cloned()
}

/// 目标的执行 backend 解析（B1.4 ⑤ 混源统一裁决）：
/// 0. 本地接收者词（`self` / `expert:<slug>`，[`crate::dispatch::
///    parse_local_receiver`]）不走注册表探测，单点解析本地 backend——
///    集群 backend 的 can_run =「非 self 全承接」会把 `expert:*` 词误认领
///    （探针按注册序取首个承接者，集群先注册即胜出），而集群执行面实际
///    承接不了本地词（[`crate::dispatch::dispatch_issue_core`] 档位闸：
///    本地词只路由本地执行面或档位冲突硬拒，任何形态都不经集群 wire）。
///    本地 backend 缺席 = None（调用方诚实报「本地执行器未装配」；sweep
///    拓扑预检按本地词结构可达短路，不依赖本解析）；
/// 1. 注册表归属（[`owner_backend_of_node`]）优先——生产装配形态唯一
///    真相源；
/// 2. 注册表全 miss → 探针兜底：逐 backend 以最小 [`DispatchRequest`]
///    问 `can_run`（集群 backend 的 can_run = 非 self 全承接，覆盖离线
///    / 显式指定目标——declares() 只投影在线节点，显式目标可能不在池内
///    但承接语义仍成立）。首个承接者胜出；全不承接 = None（调用方诚实
///    报「未知节点」）。
///
/// 探针兜底服务的对象是**没有装配生产 backend 的调用面**（存量测试的
/// bare cluster 直驱形态）：它们经由临时 backend 走与生产完全相同的
/// 代码路径。核心编排（dispatch_issue_core）只消费本函数返回的 trait
/// 对象，对「注册表/探针」两个来源零感知——抽象无漏的判据之一。
pub fn owning_backend_for_remote(target: &str) -> Option<Arc<dyn ExecutionBackend>> {
    if crate::dispatch::parse_local_receiver(target).is_some() {
        return execution_backend_by_id("local");
    }
    if let Some(owner) = owner_backend_of_node(target) {
        return Some(owner);
    }
    let probe = DispatchRequest {
        issue_id: 0,
        issue_number: String::new(),
        prompt: String::new(),
        target: target.to_string(),
        generation: None,
        required_profession: None,
        project_id: None,
        prev_status: IssueStatus::Backlog,
        prev_assignee: None,
        prev_assignee_id: None,
        board_unattended: false,
    };
    EXECUTION_BACKENDS
        .read()
        .iter()
        .find_map(|b| match b.can_run(&probe) {
            Ok(true) => Some(b.clone()),
            Ok(false) | Err(_) => None,
        })
}

/// 清空注册表（**测试隔离专用**：生产装配路径永不调用；与 PLAN_TEST_LOCK
/// 同纪律，多测试共享进程级注册表时必须先取 [`BACKEND_REGISTRY_TEST_LOCK`]
/// 串行）。
pub fn clear_execution_backends() {
    EXECUTION_BACKENDS.write().clear();
}

/// 注册表测试串行锁（进程级注册表是共享全局——并行测试互相清场会串扰；
/// 触碰注册表的测试首行取锁，background_registry TEST_LOCK 同款纪律）。
/// tokio Mutex：同步测试用 `blocking_lock()`，异步测试（派发链 self 臂
/// 回归锁）用 `lock().await` 全程持有——注册表清场与派发中途读取互斥。
///
/// **多锁全序纪律（AB-BA 死锁实录 2026-12-03）**：同一测试还需其他测试
/// 锁（如 web 侧 `PLAN_TEST_LOCK`）时，本锁**必须最先取**——全部双锁
/// 测试（fake_flow + 派发闸家族）按 registry→plan 全序排列，任何倒置
/// 都会在并行调度下与先取本锁的测试互持成环，双双挂死并堵死全部后续
/// 持锁测试。新测试取锁前先对齐本全序。
///
/// **cfg 说明**：原 web 侧为 `#[cfg(test)]`——B2.2 下沉后消费者横跨两个
/// crate（核心自有测试 + web/bot 测试经再导出面），cfg(test) 会随非测试
/// 编译的依赖形态消失，故解除 cfg（恒编译）。锁本身零生产消费面（生产
/// 装配路径永不取锁），恒编译无害。
pub static BACKEND_REGISTRY_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests;
