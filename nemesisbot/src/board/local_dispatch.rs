//! 本地档接收者单机执行器（网关装配面；看板执行团队双档 B2）。
//!
//! 本地档接收者（`self` 通用子代理 / `expert:<slug>` 雇用专家）= 本机
//! AgentLoop **任务级独立 loop 直驱**（`run_detached`：临时 instance 跑完
//! 即弃，不走总线、不写 session store / chat_log，但复用 `run_with_trace`
//! 全链路——安全 8 层 / guardian / tier / spill / turn_guard 全部同源生效）。
//! 执行结果直接从 `Done`/`Error` 提取写回看板——镜像集群回调 Route 0 全链
//! （write_back → spawn_board_review → R-9 重估波）。estop 触发/超时 = 诚实
//! FAILED 写回，不静默吞。
//!
//! 执行根裁决（submit 同步面，BUG 2026-12-01 根修）：issue.project_id →
//! board 项目行 directory → **board 命名空间项目 loop**（执行根 = 项目目录）
//! + 钉交付基线。绑定直接吃 board 项目行，**不要求 L6++ registry 注册**——
//! board `project.create` 与 registry 是两套账，旧实现按 registry canonical
//! 匹配恒失败，项目 loop happy path 成死代码，交付全部错落主 workspace。
//! loop 懒装配（`ensure_project_loop`：在场即用 / 缺席即 spawn_project，
//! 不进启动装配，重启后随下次派发自动重建）。无项目归属 = 主持人 loop 回
//! 落 + WARN（执行根 = 主 workspace——无项目任务的正确根）；board store
//! 缺席（board.db 打开失败降级运行）/ 有项目归属但目录缺失 / loop 装配失
//! 败 = **诚实 Err**（执行根不可裁决或错位都会在错误的工作区跑项目任务，
//! 拒绝发车让漏斗②收账，不静默换臂——store 缺席折叠成「无项目归属回落」
//! 会归因失真且错落主 workspace 执行根）。
//!
//! 会话键（usage 记账锚）：`board_dispatch/{task_id}` **斜杠形态**——后缀
//! 匹配 `aggregate_session_usage_by_task` 的 `LIKE '%/{task_id}'` 锚（集群
//! 先例 `cluster_rpc:{worker}/{task_id}` 同形），token 回传预算维对本地档
//! 同样生效。
//!
//! 交付捕获（根修）：绑定成功臂发车前钉项目目录 HEAD 为交付基线，
//! completed 收口时从项目目录就地 diff（复用 exec 捕获内核）+ 落账
//! deliveries 表 `{task_id}:branch`（集群回调链同款 record + 审计 shim）。
//! 任何捕获失败 = WARN 不阻断写回主链路（交付证据缺席可观测）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

// B2.4 编排穿透收敛：执行面 trait/注册表契约住 core backend 模块——
// 直连 import（不再经 handlers::board:: 再导出路径）。
use nemesis_workflow_core::backend::{
    BackendAdmission, BackendCandidate, DispatchRequest, ExecutionBackend,
    register_execution_backend,
};
use nemesis_workflow_core::dispatch::{LocalReceiver, parse_local_receiver};

use crate::agent_factory::shared::ModelProviderReloader;

/// 本地派发超时缺省（与 board.dispatch_timeout_secs 配置缺省一致）。
const DEFAULT_TIMEOUT_SECS: u64 = 3600;
/// 0=关表时的硬顶（执行器兜底不能跟「不限」走——与集群 stale 安全网
/// max(24h, …) 有界化同纪律；本地单任务 2h 足够宽）。
const HARD_CAP_SECS: u64 = 2 * 60 * 60;

/// 本地档派发会话键（单一构造点）：斜杠形态锚定 usage 记账
/// `LIKE '%/{task_id}'`（见模块头）。pub(crate) 供回归锁钉形态。
pub(crate) fn local_session_key(task_id: &str) -> String {
    format!("board_dispatch/{task_id}")
}

/// board 命名空间项目 loop id（BUG 2026-12-01）：绑定直接吃 board 项目
/// 行（board `project.create` 与 L6++ registry 是两套账，旧 registry
/// canonical 匹配恒失败）。`board-{pid}` 与 registry `p-{8hex}` 无结构
/// 撞车。pub(crate) 供回归锁钉形态。
pub(crate) fn board_loop_id(pid: i64) -> String {
    format!("board-{pid}")
}

/// 执行根绑定三态裁决（纯函数，[`GatewayLocalExecutor::
/// resolve_project_session`] 的可测核心）：
/// - `None`（issue 无项目归属）→ `Ok(None)`，调用方回落主持人 loop；
/// - 有归属 + 项目目录非空 → `Ok(Some((数字 pid, name, canonical 项目目录,
///   执行根)))`。**双根拆分**（code/ 目录树形改造 2026-12-03 计划 #2）：
///   执行根（loop 边界/tool path base/写围栏）= `<项目>/code/` 在场优先，
///   **缺席回落项目目录**（旧平铺项目无损，回落键 = 磁盘上 code/ 目录
///   是否存在，无版本字段无配置开关）；项目目录（canonical）仍作 repo 根
///   返回——基线 pin/捕获 diff/合并/锚点根保持项目目录不变（git 管线是
///   仓库根相对视图，`code/` 只是被跟踪子目录）。
/// - 有归属 + 目录缺失/空白 → `Err`（执行根错位保护：项目任务不在主
///   workspace 跑，拒绝发车让漏斗②收账）。
fn board_execution_root(
    project: Option<(i64, String, Option<String>)>,
) -> Result<Option<(i64, String, PathBuf, PathBuf)>, String> {
    match project {
        None => Ok(None),
        Some((pid, name, directory)) => {
            let Some(directory) = directory
                .as_deref()
                .map(str::trim)
                .filter(|d| !d.is_empty())
            else {
                return Err(format!(
                    "项目 {pid}（{name}）未登记执行目录——本地派发拒绝（执行根错位保护：项目任务不在主 workspace 跑）"
                ));
            };
            // 与注册链同一 canonical 表示（剥 verbatim），交付捕获/围栏
            // 双方一致。
            let target =
                nemesis_path::paths::canonicalize_for_compare(std::path::Path::new(directory));
            // 执行根 = code/ 在场优先（code/ 目录树形改造：worker 代码进
            // code/，系统档案留根）；旧平铺项目无 code/ = 回落项目目录。
            let exec_root = {
                let code = target.join("code");
                if code.is_dir() { code } else { target.clone() }
            };
            Ok(Some((pid, name, target, exec_root)))
        }
    }
}

/// board store 缺席裁决（BUG-20261202-001 契约消费侧，纯函数）：store 缺
/// 席 = board.db 打开失败降级运行（gateway boot 唯一 None 成因，ctx.rs
/// open-fail 臂），执行根不可裁决 → Err 拒发车。**不得折叠成 `Ok(None)`**
/// ——那会被 submit 回落臂当成「issue 无项目归属」送进主持人 loop：归因
/// 失真（WARN 说无归属实为 store 不可用）+ 项目任务错落主 workspace 执行
/// 根，违反「拒绝发车不静默换臂」纪律。
fn board_store_or_err(
    store: Option<&std::sync::Arc<nemesis_board::BoardStore>>,
) -> Result<&std::sync::Arc<nemesis_board::BoardStore>, String> {
    store.ok_or_else(|| {
        "board store 缺席（board.db 打开失败，降级运行 board.* 已禁用）——执行根不可裁决，拒绝发车（不回落主持人 loop）"
            .to_string()
    })
}

/// 工作目录契约块（BUG 2026-12-01 #2 根治臂；code/ 目录树形改造 #2/#6
/// 文案同步，**臂感知**）：本地派发项目臂的 prompt 前置契约——worker 唯一
/// 的目录指引来源。事故形态：prompt = 纯任务文本零目录契约，worker 拿到
/// 「闭合父单差距」（差距清单引用主 workspace 相对路径）后自由裁量整树
/// robocopy 导入，bot 状态/机密混入交付树。契约是行为引导（理论可违抗），
/// 机器兜底在 [`crate::delivery::delivery_hygiene`]（捕获前变更面卫生闸）+ 写围栏
/// （code/ 在场时硬罩）。纯函数供回归锁钉内容。
///
/// 双臂（与 [`board_execution_root`] 双根拆分同键）：
/// - code/ 在场（exec_root ≠ repo_dir）：worker 世界 = code/ 子目录——
///   源码直接放执行根顶层（勿再自建 code/ 套娃），文档放执行根下
///   docs/（仓库形态 code/docs/）；锚点统一 file:code/...（仓库根相对）；
///   系统档案全在仓库根（执行根外，围栏+禁区双罩）。
/// - code/ 缺席（exec_root == repo_dir，旧平铺项目回落）：执行根 = 项目
///   目录，新交付按 code/ 树形落（代码进 code/、文档进 code/docs/），
///   存量平铺不动；锚点同形态 file:code/...。
///
/// 统一规则四面一致（#6）：worker 一切产物（代码+文档）进 code/，
/// 项目根 docs/ 只是系统投影区（plan/review/summary）。
pub(crate) fn workdir_contract_block(
    repo_dir: &std::path::Path,
    exec_root: &std::path::Path,
) -> String {
    let code_present = exec_root != repo_dir;
    let mut block = format!(
        "[工作目录契约（系统注入，必须遵守）]\n\
         执行根 = {root}\n",
        root = exec_root.display()
    );
    if code_present {
        block.push_str(
            "- 执行根即仓库的 code/ 子目录（代码区）：源码/构建脚本/测试直接放执行根\
             顶层与常规项目结构；勿再自建 code/ 子目录（套娃）。\n\
             - 设计文档/测试报告放执行根下 docs/（仓库形态 = code/docs/）。\n\
             - 交付锚点（[CHECK] file:...）按仓库根相对路径写，统一 file:code/... 形态\
             （如 file:code/src/main.rs、file:code/docs/design.md）。\n\
             - 项目根（执行根的上级目录）是系统档案区：README.md、project.json、\
             timeline.jsonl、records/、artifacts/、docs/（评审投影与方案文档）——\
             可读不可写：读取档案文件（如方案文档 docs/plan.md）作为输入允许，\
             在其中写文件、改目录不允许。\n",
        );
    } else {
        block.push_str(
            "- 目录布局约定（新交付按此形态，存量平铺不动）：全部代码（源码/构建脚本/\
             测试）进 code/ 子目录；设计文档/测试报告进 code/docs/；\
             禁止把新代码拍平到执行根顶层。\n\
             - 交付锚点（[CHECK] file:...）按执行根相对路径写，统一 file:code/... 形态\
             （如 file:code/src/main.rs、file:code/docs/design.md）。\n\
             - 执行根顶层的 README.md、project.json、timeline.jsonl、records/、\
             artifacts/、docs/ 是系统档案区：可读不可写——读取档案文件（如方案文档 \
             docs/plan.md）作为输入允许，改动、覆盖或在其中新建文件不允许。\n",
        );
    }
    block.push_str(
        "- 禁止自建包装子目录（如 product/、output/、delivery/ 等重组性包装）把交付内容再包一层。\n\
         - 禁止把宿主运行目录（NemesisBot 的 workspace / home）的任何内容复制、移动或导入进执行根——\
         包括但不限于：identity.json、IDENTITY.md/SOUL.md/USER.md 等人格文件、MEMORY.md、\
         config/、board/、agents/、personas/、backups/、cron/、forge/、goals/、state/、data/ 家族。\
         这些是宿主运行状态与机密，混入交付树会被系统自动隔离移出并留审计。\n\
         - 历史轮次的产物若在执行根缺失：在执行根就地重建所需部分，不要去宿主运行目录找回。\n\
         [契约结束]\n\n",
    );
    block
}

/// 大文档需求镜像（需求开发 BUG-B 自读接口·派发侧，2026-12-17）：项目
/// 目录 `docs/requirement.md` 超出注入上限、且执行根 = `<项目>/code/` 时
/// 复制进执行根 `.board/requirement.md`——board 项目 loop 围栏 root =
/// 执行根且 restrict 强制 true（读族界外同拒），原文在执行根外一层，
/// 镜像让全文围栏内可读。
///
/// 臂感知（与 [`workdir_contract_block`] 同键 `exec_root != repo_dir`）：
/// - **code/ 在场**：镜像 + 返回路径注记（覆盖式指引——任务描述导引段
///   指的 `docs/requirement.md` 是项目目录根相对，本执行根读不到）；
/// - **code/ 缺席**（执行根 = 项目目录）：原文就在围栏内，不镜像不注记
///   （导引段第一路径直接成立，prompt 字节不变）。
///
/// **只在本地派发生效**：集群臂（`ClusterExecutionBackend`，RPC wire 直传
/// 任务 prompt）不经本执行器——全文经派发基线推送（当下工作集 HEAD 树）
/// 随包到达 worker 执行副本，`docs/requirement.md` 不在 .gitignore 排除
/// 清单 → 在 worker 执行根内直接可读，导引段第一路径成立无需镜像
/// （`.board/` 被排除不随基线走，所以导引段也不能静态指向镜像路径）。
///
/// 返回 `None` = 文档缺席 / 未超限 / 执行根 = 项目目录（prompt 不需要
/// 补充段）；`Some(section)` = 调用方把 section 前置进任务卡顶部——
/// 镜像成功 = 路径注记；镜像失败 = 降级段（截断全文 + 失败原因注记，
/// 信息可用性保底）。
// BUG-20261219-024：镜像常量随 requirement-dev 闸——关（导引段同闸不产生）= 恒 None。
#[cfg(feature = "requirement-dev")]
fn mirror_requirement_doc(
    repo_dir: &std::path::Path,
    exec_root: &std::path::Path,
) -> Option<String> {
    use crate::board::orchestration::requirement_dev::draft::{
        REQUIREMENT_DOC_MIRROR_REL, REQUIREMENT_DOC_REL_PATH, requirement_doc_fallback_section,
        requirement_doc_mirror_note, requirement_doc_over_cap,
    };
    let raw = match std::fs::read_to_string(repo_dir.join(REQUIREMENT_DOC_REL_PATH)) {
        Ok(v) => v,
        Err(_) => return None, // 文档缺席/不可读：注入段本就不会出现，无需镜像
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || !requirement_doc_over_cap(trimmed.len()) {
        return None;
    }
    // 执行根 = 项目目录（code/ 缺席回落臂）：原文就在围栏内，无需镜像。
    // repo_dir / exec_root 同源派生（board_execution_root：target.clone()
    // vs target.join("code")），PathBuf 直接相等即同一裁决键。
    if exec_root == repo_dir {
        return None;
    }
    let dst = exec_root.join(REQUIREMENT_DOC_MIRROR_REL);
    let write_result = (|| -> std::io::Result<()> {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dst, raw.as_bytes())
    })();
    match write_result {
        Ok(()) => Some(requirement_doc_mirror_note()),
        Err(e) => Some(requirement_doc_fallback_section(trimmed, &e.to_string())),
    }
}

/// BUG-20261219-024：requirement-dev 关臂——无导引段可指路，prompt 不补段。
#[cfg(not(feature = "requirement-dev"))]
fn mirror_requirement_doc(
    _repo_dir: &std::path::Path,
    _exec_root: &std::path::Path,
) -> Option<String> {
    None
}

/// 网关侧本地执行器：项目 loop 管理器 / 看板 store / 评审依赖集 /
/// 专家资源层 / provider 重建器。全字段 Arc 化可 Clone——submit 同步面
/// 快照一份带进 spawn。
#[derive(Clone)]
pub(crate) struct GatewayLocalExecutor {
    projects_manager: Arc<crate::projects::manager::ProjectLoopManager>,
    board_store: Option<Arc<nemesis_board::BoardStore>>,
    workspace: PathBuf,
    home: PathBuf,
    moderator_loop: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    cluster: Arc<nemesis_cluster::cluster::Cluster>,
    /// 节点身份源（B1.4 拆出）：交付账本记账身份走它，编排层不直读
    /// cluster。装配层注入（生产 = ClusterNodeIdentity(cluster)）。
    identity: Arc<dyn nemesis_workflow_core::identity::NodeIdentity>,
    estop: Arc<nemesis_agent::estop::EstopState>,
    /// estop 冻结停车的 (种类, issue_id) 队列（与评审闭包共享同一份）。
    estop_parked: Arc<std::sync::Mutex<Vec<(crate::board::review::ParkedKind, i64)>>>,
    selfcheck: crate::board::review::SelfcheckRegistry,
    playtest: crate::board::review::PlaytestRegistry,
    /// 交付账本连接（根修）：completed 收口捕获落账
    /// `{task_id}:branch`（publish 查账键）。打不开 = 捕获缺席可观测，
    /// 不炸装配。
    task_db: Option<Arc<nemesis_taskstore::TaskDb>>,
    #[cfg(feature = "security")]
    security_slot:
        Option<Arc<std::sync::OnceLock<Option<Arc<nemesis_security::pipeline::SecurityPlugin>>>>>,
    /// 专家资源层（双档 B2）：`expert:<slug>` 接收者的名册/预检/策略面
    ///（与 SpawnTool 同一 store 句柄，fresh-read 策略）。None = 专家臂
    /// begin/submit 诚实报「专家子系统未装配」。
    experts: Option<nemesis_agent::loop_tools::ExpertsHandle>,
    /// 专家 model 覆盖的 provider 重建器（factory 同源；装配层注入）。
    reloader: Arc<ModelProviderReloader>,
    /// 在途任务取消令牌（B2：本地执行体按任务叫停面——cancel(task_id)
    /// 令牌直达 `run_detached` 执行链；任务收口自清，重派/rebalance
    /// 遍历注册表时本 backend 按令牌在场诚实回 true/false）。
    cancel_tokens:
        Arc<parking_lot::Mutex<HashMap<String, Arc<tokio_util::sync::CancellationToken>>>>,
}

/// 交付基线（submit 发车前钉住，带进等待任务）：基线 commit 是 diff
/// 基准（agent 合法 commit 移动 HEAD，HEAD 当基线 = diff 恒空失真，
/// delivery_gate 同族）；repo_dir 是捕获对象（执行根 = 项目目录）。
#[derive(Clone)]
struct DeliveryBaseline {
    repo_dir: PathBuf,
    baseline_commit: String,
}

impl GatewayLocalExecutor {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        projects_manager: Arc<crate::projects::manager::ProjectLoopManager>,
        board_store: Option<Arc<nemesis_board::BoardStore>>,
        workspace: PathBuf,
        home: PathBuf,
        moderator_loop: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
        cluster: Arc<nemesis_cluster::cluster::Cluster>,
        identity: Arc<dyn nemesis_workflow_core::identity::NodeIdentity>,
        estop: Arc<nemesis_agent::estop::EstopState>,
        estop_parked: Arc<std::sync::Mutex<Vec<(crate::board::review::ParkedKind, i64)>>>,
        selfcheck: crate::board::review::SelfcheckRegistry,
        playtest: crate::board::review::PlaytestRegistry,
        task_db: Option<Arc<nemesis_taskstore::TaskDb>>,
        experts: Option<nemesis_agent::loop_tools::ExpertsHandle>,
        reloader: Arc<ModelProviderReloader>,
        #[cfg(feature = "security")] security_slot: Option<
            Arc<std::sync::OnceLock<Option<Arc<nemesis_security::pipeline::SecurityPlugin>>>>,
        >,
    ) -> Self {
        Self {
            projects_manager,
            board_store,
            workspace,
            home,
            moderator_loop,
            cluster,
            identity,
            estop,
            estop_parked,
            selfcheck,
            playtest,
            task_db,
            experts,
            reloader,
            cancel_tokens: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            #[cfg(feature = "security")]
            security_slot,
        }
    }

    /// issue.project_id → board 项目行 → [`board_execution_root`] 裁决。
    /// Ok(None) = issue 无项目归属（回落主 loop）；Err = board store 缺席
    /// （board.db 降级运行，[`board_store_or_err`]）/ 有项目归属但项目行读
    /// 失败（store IO 错误透传）——执行根不可解析，调用方拒绝发车。
    /// 首元素 = 数字 pid（真相源直通；loop id 调用方按需派生）。
    fn resolve_project_session(
        &self,
        issue_id: i64,
    ) -> Result<Option<(i64, String, PathBuf, PathBuf)>, String> {
        let store = board_store_or_err(self.board_store.as_ref())?;
        let issue = store.get_issue(issue_id)?;
        let Some(pid) = issue.project_id else {
            return Ok(None);
        };
        let project = store.get_project(pid)?;
        board_execution_root(Some((pid, project.name, project.directory)))
    }

    /// 交付捕获 + 落账（根修：镜像集群回调记账语义——本地的
    /// 「回调」对应物就是 completed 写回）。基线透传 → exec 捕获内核就地
    /// diff（patch 留底 + wire 组装与集群同一函数）→ deliveries 表
    /// `{task_id}:branch`（publish 查账键）。无基线（无项目归属回落 /
    /// 非 git 目录）= 无捕获：执行根不在项目目录时从项目目录 diff 是
    /// 错位证据，publish 诚实报无可发布物。
    fn capture_delivery(&self, task_id: &str, baseline: Option<&DeliveryBaseline>) {
        let Some(b) = baseline else {
            tracing::warn!(
                "[LocalDispatch] task {task_id} 无交付基线（issue 无项目归属回落 / 非 git 目录）——交付捕获缺席，publish 将诚实报无可发布物"
            );
            return;
        };
        let node_id = self.identity.node_id().to_string();
        #[cfg(feature = "security")]
        let security_plugin = self
            .security_slot
            .as_ref()
            .and_then(|slot| slot.get())
            .and_then(|opt| opt.as_ref());
        // 交付面卫生闸（BUG 2026-12-01 #3，机器兜底臂）：捕获前把基线
        // 以来变更面中的 bot 运行状态件 quarantine-move 出交付树——捕获/
        // 评审两侧看到的都是已清洁的树（派发侧契约块是行为引导臂；本闸
        // 机器判定必拦）。隔离不删字节（logs/delivery_quarantine 可回溯）。
        // 门随 crate::delivery::delivery_hygiene 模块门（checkpoint-git，
        // BUG-20261202-019）：关 = 变更面扫描缺席，捕获主链路零变化。
        #[cfg(feature = "checkpoint-git")]
        {
            let quarantine_root = self
                .workspace
                .join("logs")
                .join("delivery_quarantine")
                .join(task_id);
            let report = crate::delivery::delivery_hygiene::sweep_changed_bot_state(
                &b.repo_dir,
                &b.baseline_commit,
                &quarantine_root,
            );
            if !report.is_empty() {
                tracing::warn!(
                    "[LocalDispatch] task {task_id} 交付面卫生闸：隔离 {} 件 / 失败 {} 件（隔离区 {}）",
                    report.moved.len(),
                    report.failed.len(),
                    quarantine_root.display()
                );
                for m in &report.moved {
                    tracing::warn!("[LocalDispatch] task {task_id} 卫生闸隔离：{m}");
                }
                #[cfg(feature = "security")]
                if let Some(plugin) = security_plugin {
                    let mut reason = format!(
                        "quarantined {} / failed {}: {}",
                        report.moved.len(),
                        report.failed.len(),
                        report.moved.join("; ")
                    );
                    if reason.len() > 500 {
                        reason = reason.chars().take(500).collect();
                    }
                    plugin.append_direct_audit_event(
                        "delivery_hygiene_quarantine",
                        "local_dispatch",
                        "system",
                        "board",
                        task_id,
                        "allow",
                        &reason,
                    );
                }
            }
        }
        let recorded = capture_and_record_local_delivery(
            self.task_db.as_ref(),
            &b.repo_dir,
            &self.workspace,
            task_id,
            &node_id,
            &b.baseline_commit,
            #[cfg(feature = "security")]
            security_plugin,
        );
        if recorded {
            tracing::info!("[LocalDispatch] task {task_id} 交付已捕获入账（{task_id}:branch）");
        }
    }

    /// 写回 + 评审触发 + R-9 重估波（镜像 cluster_init.rs 回调 Route 0）。
    /// `generation` = 派发代际号回声（a ④ 写回闸拒绝旧代迟到回调）。
    fn finish(
        &self,
        task_id: &str,
        status: &str,
        response: &str,
        fail_class: &str,
        generation: Option<i64>,
    ) {
        let outcome = crate::commands::gateway::write_back_board_dispatch(
            &self.board_store,
            &self.workspace,
            task_id,
            status,
            response,
            fail_class,
            generation,
        );
        tracing::info!(
            "[LocalDispatch] task {task_id} 写回：is_board_task={} settled={} status={status}",
            outcome.is_board_task,
            outcome.settled
        );
        if let Some(review_issue_id) = outcome.issue_for_review
            && let Some(store) = self.board_store.as_ref()
        {
            // v3 批次 3：本机派发的执行会话在本机真实存在——评审
            // 报文随其落会话 home/llm/（远端派发走 spawn_board_review，
            // None → `_no_session` 安全网）。
            crate::board::review::spawn_board_review_with_exec_key(
                crate::board::review::BoardReviewDeps {
                    store: store.clone(),
                    workspace: self.workspace.clone(),
                    home: self.home.clone(),
                    moderator_loop: self.moderator_loop.clone(),
                    cluster: self.cluster.clone(),
                    identity: self.identity.clone(),
                    estop: self.estop.clone(),
                    estop_parked: self.estop_parked.clone(),
                    selfcheck: self.selfcheck.clone(),
                    playtest: self.playtest.clone(),
                    #[cfg(feature = "security")]
                    security_slot: self.security_slot.clone(),
                },
                review_issue_id,
                // 执行会话归因键（回落臂）：与执行轮 session_key 同源
                // （斜杠形态 local_session_key）；旧冒号形态与真实执行键
                // 不一致，评审报文归因错位（批次 2 顺手修正）。
                Some(local_session_key(task_id)),
            );
        }
        if outcome.settled
            && !self.estop.is_engaged()
            && let Some(store) = self.board_store.as_ref()
        {
            let store = store.clone();
            let actor = nemesis_board::Actor::system("board");
            let cluster = self.cluster.clone();
            tokio::spawn(async move {
                // B2.4 编排穿透收敛：候选投影（matcher 单一入口）+ 执行面
                // 解析 + 封存态现场求值（web 装配投影库现求值）后直调核心
                // sweep pub API（web sweep 薄壳只余装配消费面豁免）。
                let candidates = nemesis_web::handlers::board::matcher_candidates(&store, &cluster);
                let backend_of = |t: &str| {
                    nemesis_web::handlers::board::resolve_remote_backend(t, Some(&cluster), &store)
                };
                let (_cands, dispatched, failed) =
                    nemesis_workflow_core::dispatch::sweep_parked_dispatches_core(
                        nemesis_web::handlers::board::live_board_config().as_ref(),
                        &store,
                        &candidates,
                        &backend_of,
                        &nemesis_web::handlers::experts::live_experts_roster(),
                        nemesis_web::handlers::board::unavailable::frozen_now(),
                        &actor,
                        false,
                    );
                if dispatched > 0 || failed > 0 {
                    tracing::info!("[LocalDispatch] R-9 重估波：重派 {dispatched} / 失败 {failed}");
                }
            });
        }
    }
}

impl ExecutionBackend for GatewayLocalExecutor {
    fn id(&self) -> &str {
        "local"
    }

    /// 候选池投影："self" 伪节点（本机直驱；本地档自动派发池 = `["self"]`
    /// 常量，core 选择器按此候选承接 auto 派发）。`expert:<slug>` 不进
    /// **候选池**——但自动目标解析臂另有专家阶梯直解（`expert:<slug>` 由
    /// `match_expert_ladder` 从名册投影得出后直派，不走 matcher 候选池；
    /// 旧拍板「专家不自动选」已被专家自动阶梯计划推翻，此处只保留池面
    /// 语义：matcher/兜底阶梯的候选仍恒 self）。
    fn declares(&self) -> Vec<BackendCandidate> {
        vec![BackendCandidate {
            id: "self".into(),
            name: "本机".into(),
            role: "worker".into(),
            tags: vec![],
            capabilities: vec![],
            professions: vec![],
            tier: None,
            runtime_backend: None,
        }]
    }

    /// 受理面：本地接收者词（`self` / `expert:<slug>`，core
    /// `parse_local_receiver` 单一解析源）。集群节点名 = false（注册表
    /// 探针序 cluster 在前自然命中集群 backend）。
    fn can_run(&self, req: &DispatchRequest) -> Result<bool, String> {
        Ok(parse_local_receiver(&req.target).is_some())
    }

    fn max_inflight(&self, _node_id: &str) -> Option<u32> {
        None
    }

    fn supports_file_anchor(&self, _node_id: &str) -> bool {
        true
    }

    /// 受理预检（admission seam：begin Err = 未受理，零记账——派发单不建、
    /// 漏斗②收账/停车，不静默换人）。专家接收者在此做**雇用三查**：
    /// 子系统在场 / 专家模式开（agents.experts.enabled fresh-read）/ 专家
    /// 可解析且 enabled（`resolve` 内含 disabled/空提示词拒绝）。通用
    /// 接收者（self）无前置条件。
    fn begin(&self, req: &DispatchRequest) -> Result<String, String> {
        if let Some(LocalReceiver::Expert(slug)) = parse_local_receiver(&req.target) {
            let Some(h) = self.experts.as_ref() else {
                return Err(format!(
                    "专家「{slug}」不可用：专家子系统未装配（接收者「{}」派发拒绝）",
                    req.target
                ));
            };
            if !(h.policy)().enabled {
                return Err(format!(
                    "专家「{slug}」不可用：专家模式未开启（agents.experts.enabled）"
                ));
            }
            // 可解析性 + enabled + 非空提示词（resolve 内含三拒）。
            (h.resolve)(&slug)?;
        }
        Ok(format!("local-{}", uuid::Uuid::new_v4()))
    }

    fn submit(&self, task_id: &str, req: DispatchRequest) -> Result<BackendAdmission, String> {
        // 穿越异步边界前持有（spawn 的等待任务要 'static task_id）。
        let task_id = task_id.to_string();
        let session_key = local_session_key(&task_id);
        let recv = parse_local_receiver(&req.target).ok_or_else(|| {
            format!(
                "本地执行器不识别接收者「{}」（预期 self / expert:<slug>）",
                req.target
            )
        })?;

        // 专家配型（begin 已预检三查——submit 侧重取一次拿提示词与 model
        // 覆盖；两段之间注册表变化 = 诚实 Err 收场）。model 覆盖走
        // factory 同源 reload_provider；解析失败分流与 spawn 同款：
        // degrade 开 = 回落主模型照跑专家提示词 + 尾注记（提示词是价值
        // 本体，引擎坏不停车）；策略关 = 诚实 Err（派发语义不变形）。
        let mut expert_system_prompt: Option<String> = None;
        let mut expert_model_swap: Option<(Arc<dyn nemesis_agent::r#loop::LlmProvider>, String)> =
            None;
        let mut prompt = req.prompt.clone();
        if let LocalReceiver::Expert(slug) = &recv {
            let handle = self
                .experts
                .as_ref()
                .ok_or_else(|| format!("专家「{slug}」不可用：专家子系统未装配"))?;
            let policy = (handle.policy)();
            let d = (handle.resolve)(slug)?;
            // 构造级强制后 prompt 字段模块私有，crate 外读取走 getter。
            expert_system_prompt = Some(d.prompt().to_string());
            let m = d.model.trim().to_string();
            if !m.is_empty() {
                match nemesis_agent::r#loop::ProviderReloader::reload_provider(
                    self.reloader.as_ref(),
                    &m,
                    None,
                ) {
                    // 规范名（strip 前缀后的 wire 名）来自 resolve 同源——
                    // pair 里不能放入参别名（带厂商前缀的别名原样上行会被
                    // 对端拒识，BUG-20261130-003）。
                    Ok((provider, canonical)) => {
                        expert_model_swap = Some((provider, canonical));
                    }
                    Err(e) => {
                        if policy.degrade {
                            tracing::warn!(
                                expert = %slug,
                                model = %m,
                                error = %e,
                                "[LocalDispatch] expert model alias failed to resolve; degrading to the main model (agents.experts.degrade=true)"
                            );
                            prompt.push_str(&format!(
                                "\n\n[Note: the expert's model '{m}' failed to load ({e}); this sub-agent ran with the default model instead.]"
                            ));
                        } else {
                            return Err(e);
                        }
                    }
                }
            }
        }

        // 执行根裁决（B2：任务级独立 loop，不再上总线；BUG 2026-12-01
        // 根修：绑定直接吃 board 项目行 + 懒装配）。有项目归属 = board
        // 命名空间项目 loop（执行根 = 项目目录）+ 钉交付基线；目录缺失/
        // loop 装配失败 = **诚实 Err**（执行根错位会在主 workspace 跑项目
        // 任务，拒绝发车让漏斗②收账，不静默换臂）。无项目归属 = 主持人
        // loop 回落 + WARN（执行根 = 主 workspace，无项目任务的正确根）；
        // 主持人 loop 缺席 = 诚实 Err。
        let (loop_arc, baseline, project_log_key) = match self.resolve_project_session(req.issue_id)
        {
            Ok(Some((pid, name, repo_dir, exec_root))) => {
                // 懒装配：board 命名空间 loop 不进启动装配（start_all 只
                // 读 registry），按需 ensure——在场即用，缺席即 spawn_project
                //（幂等；重启后随下次派发自动重建）。loop id 由数字 pid
                // 单点派生（BUG 2026-12-01：真相源直通，消费方不再 parse）。
                // loop 边界/工具 path base/写围栏 = 执行根（code/ 在场优先，
                // code/ 目录树形改造 #2）；基线 pin 用 repo 根（项目目录）。
                let entry = crate::projects::registry::ProjectEntry::ad_hoc(
                    board_loop_id(pid),
                    name.clone(),
                    exec_root.clone(),
                );
                let l = self
                    .projects_manager
                    .ensure_project_loop(&entry)
                    .map_err(|e| format!("项目「{name}」执行引擎装配失败（{e}），本地派发拒绝"))?;
                let baseline = pin_local_baseline(&repo_dir, &task_id);
                // 工作目录契约（BUG 2026-12-01 #2）：项目臂 prompt 前置
                // ——执行根/布局约定/禁区/重建语义（臂感知：code/ 在场/
                // 回落两臂文案不同，锚点形态统一 file:code/...）。
                prompt = format!(
                    "{}{}",
                    workdir_contract_block(&repo_dir, &exec_root),
                    prompt
                );
                // 大文档需求镜像（需求开发 BUG-B 自读接口派发侧）：code/
                // 执行根臂把超限文档复制进执行根 .board/ + 前置路径注记
                // （覆盖式指路：任务描述里的 docs/requirement.md 在围栏外）；
                // 镜像失败降级 = 截断全文进 prompt（信息可用性保底）；
                // 执行根 = 项目目录臂不镜像不注记（原文就在围栏内）。
                if let Some(section) = mirror_requirement_doc(&repo_dir, &exec_root) {
                    prompt = format!("{section}{prompt}");
                }
                tracing::info!(
                    "[LocalDispatch] task {task_id} → 项目 loop（{} / {name}），执行根 = {}",
                    board_loop_id(pid),
                    exec_root.display()
                );
                // 看板项目会话化（2026-12-01 批次 2）：执行轮报文归因项目
                // 会话键（传键前物化兜底 §五.6——project.create 漏接自愈；
                // 报文/spill 落项目 home）。数字 pid 直通（BUG 2026-12-01
                // 归因缺失根修：parse 已物理消失，类型即锁）。
                let log_key = crate::board::review::board_project_log_key(Some(pid));
                (l, baseline, log_key)
            }
            Ok(None) => {
                tracing::warn!(
                    "[LocalDispatch] task {task_id} issue 无项目归属——回落主持人 loop（执行根 = 主 workspace）"
                );
                let l = self.moderator_loop.read().clone().ok_or_else(|| {
                    "本机执行面不可用：主持人 loop 未装配，本地派发拒绝".to_string()
                })?;
                (l, None, None)
            }
            Err(e) => {
                return Err(format!("本地派发拒绝：{e}"));
            }
        };

        // 宿主环境事实段（标准有效性闸批 1）：worker 执行判据的硬约束与
        // planner 同源（探测 + config 现读）——项目臂与主持人回落臂都注入。
        prompt = format!(
            "{}{}",
            crate::board::host_env::host_env_context(Some(&self.home)).unwrap_or_default(),
            prompt
        );

        // 在途取消令牌（cancel(task_id) 直达执行链；任务收口自清）。
        let cancel_token = Arc::new(tokio_util::sync::CancellationToken::new());
        self.cancel_tokens
            .lock()
            .insert(task_id.clone(), cancel_token.clone());

        // 任务级独立 loop（run_detached）：临时 instance 跑完即弃（不走
        // 总线、不写 session store / chat_log），run_with_trace 全链路同源
        //（安全 8 层 / guardian / tier / spill / turn_guard）。超时现读
        //（改配置即时生效，与评审配置同纪律）。submit 立即返回——派发链
        // 语义是「发车成功」，执行结果经写回链落看板（镜像 RPC ACK 后
        // 异步回报）。
        let estop_rx = self.estop.subscribe();
        let me = self.clone();
        let issue_number = req.issue_number;
        let generation = req.generation;
        // 无人值守自动放行旗标（派发入口三态解析随请求下行；worker 执行窗
        // RAII 挂/摘会话级放行——见 unattended_approval 模块注释）。
        // BUG-20261219-024：守卫模块随 cluster+security 闸，旗标随 security 闸（关 = 无守卫）。
        #[cfg(feature = "security")]
        let board_unattended = req.board_unattended;
        let timeout_secs = local_dispatch_timeout_secs();
        let deadline = if timeout_secs == 0 {
            Duration::from_secs(HARD_CAP_SECS)
        } else {
            Duration::from_secs(timeout_secs)
        };
        tracing::info!(
            "[LocalDispatch] task {task_id}（issue {issue_number}）已发车（独立 loop 直驱，session {session_key}）"
        );
        tokio::spawn(async move {
            let mut estop_rx = estop_rx;
            // 无人值守执行窗守卫（BUG 2026-12-03）：任务会话挂会话级全部放行，
            // 任务窗结束 RAII 摘除——Done/Failed/Estop/Timeout/叫停全部退出臂
            // 都经 Drop 收口。状态槽缺席（无 security 面）= None 无守卫。
            // BUG-20261219-024：security 关（模块随 cluster+security 闸）= 无守卫，cluster_agent 同款两臂。
            #[cfg(feature = "security")]
            let _unattended_guard = board_unattended
                .then(|| {
                    crate::approval::unattended_approval::UnattendedApprovalGuard::arm(&session_key)
                })
                .flatten();
            #[cfg(not(feature = "security"))]
            let _unattended_guard = ();
            // 三臂竞速：执行链 / estop / 超时。run_detached 的 estop 冻结
            // 也会以 Err 收场——分类面 engaged 优先（Failed 臂归 estop 类）。
            enum LocalOutcome {
                Done(String),
                Failed(String),
                Estop,
                Timeout,
            }
            let outcome = tokio::select! {
                r = loop_arc.run_detached(
                    &prompt,
                    nemesis_agent::r#loop::DetachedOpts {
                        label: Some("board_dispatch"),
                        session_key_override: Some(session_key),
                        // 看板项目会话化（2026-12-01 批次 2）：执行轮报文
                        // 随项目会话 home；session_key_override 保斜杠执行
                        // 键不变（usage 记账锚不迁移）。
                        log_session_key: project_log_key,
                        cancel_token: Some(cancel_token.clone()),
                        system_prompt: expert_system_prompt.as_deref(),
                        model_swap: expert_model_swap.as_ref(),
                        ..Default::default()
                    },
                ) => match r {
                    Ok(content) => LocalOutcome::Done(content),
                    Err(e) => LocalOutcome::Failed(e),
                },
                _ = wait_estop(&mut estop_rx) => LocalOutcome::Estop,
                _ = tokio::time::sleep(deadline) => LocalOutcome::Timeout,
            };
            // 叫停收场（rebalance/管理面 cancel 后本任务诚实退出，不写回
            // ——调用方接管记账，写回会与重派竞态）。
            me.cancel_tokens.lock().remove(&task_id);
            if cancel_token.is_cancelled() {
                tracing::info!("[LocalDispatch] task {task_id} 已被叫停，不写回（调用方接管）");
                return;
            }
            match outcome {
                LocalOutcome::Done(content) => {
                    // 捕获落账先行于写回（写回触发评审，账本先 settled）。
                    // 镜像集群纪律：只在成功收口捕获，任何失败 WARN 不阻断写回。
                    me.capture_delivery(&task_id, baseline.as_ref());
                    me.finish(&task_id, "completed", &content, "", generation);
                }
                LocalOutcome::Failed(_) if me.estop.is_engaged() => {
                    // estop 冻结让执行链以 Err 收场：归 estop 类（estop_parked
                    // 停车机制自然接管后续复评恢复）。
                    me.finish(
                        &task_id,
                        "error",
                        "本地执行中止：estop 急停触发",
                        "estop",
                        generation,
                    );
                }
                LocalOutcome::Failed(e) => {
                    me.finish(
                        &task_id,
                        "error",
                        &format!("本地执行失败：{e}"),
                        "error",
                        generation,
                    );
                }
                LocalOutcome::Estop => {
                    me.finish(
                        &task_id,
                        "error",
                        "本地执行中止：estop 急停触发",
                        "estop",
                        generation,
                    );
                }
                LocalOutcome::Timeout => {
                    let shown = if timeout_secs == 0 {
                        HARD_CAP_SECS
                    } else {
                        timeout_secs
                    };
                    me.finish(
                        &task_id,
                        "error",
                        &format!("本地执行超时（{shown}s）无最终回复"),
                        "timeout",
                        generation,
                    );
                }
            }
        });
        Ok(BackendAdmission {
            canonical_worker: req.target.trim().to_string(),
            baseline_commit: None,
        })
    }

    /// 本地执行体按任务叫停面：在途令牌直达 `run_detached` 执行链
    ///（estop 臂之外的第二收场路径）。令牌在场 = 已发信号（true）；缺席 =
    /// 任务已收口/未在本机（false，调用方按「未叫停」处理）。reason 参数
    /// 为 trait 统一签名面（本地臂无远端可留痕）。收场后令牌自清（spawn
    /// 任务 end-of-life 移除），重复 cancel 诚实回 false。
    fn cancel(&self, task_id: &str, _reason: &str) -> Result<bool, String> {
        let token = self.cancel_tokens.lock().get(task_id).cloned();
        match token {
            Some(t) => {
                t.cancel();
                tracing::info!("[LocalDispatch] task {task_id} 已发叫停信号（执行链取消）");
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn status(&self) -> Result<(), String> {
        Ok(())
    }
}

/// 装配期注册（B1.2：取代 `install_local_dispatch_executor` OnceLock 单槽
/// ——注册表多槽 upsert，网关重新装配 = 同 id 原位替换）。
pub(crate) fn register_gateway_local_executor(executor: Arc<GatewayLocalExecutor>) {
    register_execution_backend(executor as Arc<dyn ExecutionBackend>);
}

/// estop 触发等待：只在 true 态返回（release 边沿不误报）；发送端丢弃
/// （网关停机）挂起等待——外层执行/超时分支兜底。
async fn wait_estop(estop_rx: &mut tokio::sync::watch::Receiver<bool>) {
    loop {
        if estop_rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        if *estop_rx.borrow() {
            return;
        }
    }
}

/// 本地派发超时（config.json board.dispatch_timeout_secs；0=关表 → 调用
/// 方按硬顶处理）。每次 submit 现读——改配置即时生效（与评审配置同纪律）。
fn local_dispatch_timeout_secs() -> u64 {
    nemesis_config::load_live()
        .and_then(|c| c.board)
        .map(|b| b.dispatch_timeout_secs)
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
}

/// 发车前钉交付基线（项目目录 HEAD commit，纯读——用户项目目录零副作用；
/// exec 的 `.git/nemesis_baseline` 持久锚是 bot 自有副本语义，不搬过来）。
/// 非 git 目录 / 文件形态.git（worktree 链接）/ 空仓（无 HEAD commit）=
/// None + WARN（交付捕获缺席可观测，不阻断发车；镜像 ensure_exec_repo
/// 对文件形态.git 的裁决）。
// BUG-20261219-024：git2 随 checkpoint-git 闸——关 = 恒 None（交付捕获缺席可观测点在 capture_delivery 既有 WARN）。
#[cfg(feature = "checkpoint-git")]
fn pin_local_baseline(project_dir: &std::path::Path, task_id: &str) -> Option<DeliveryBaseline> {
    let dot_git = project_dir.join(".git");
    if !dot_git.is_dir() {
        tracing::warn!(
            "[LocalDispatch] task {task_id} 项目目录 {} 非 git 仓库（无 .git 目录）——交付捕获缺席",
            project_dir.display()
        );
        return None;
    }
    let repo = match git2::Repository::open_ext(
        project_dir,
        git2::RepositoryOpenFlags::NO_SEARCH,
        std::path::Path::new("/"),
    ) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("[LocalDispatch] task {task_id} 项目仓库打开失败：{e}——交付捕获缺席");
            return None;
        }
    };
    match repo.head().ok().and_then(|head| head.peel_to_commit().ok()) {
        Some(commit) => Some(DeliveryBaseline {
            repo_dir: project_dir.to_path_buf(),
            baseline_commit: commit.id().to_string(),
        }),
        None => {
            tracing::warn!(
                "[LocalDispatch] task {task_id} 项目仓库无 HEAD commit（空仓/未初始）——交付捕获缺席"
            );
            None
        }
    }
}

/// BUG-20261219-024：checkpoint-git 关臂——无 git 面，交付基线恒 None（不阻断发车）。
#[cfg(not(feature = "checkpoint-git"))]
fn pin_local_baseline(_project_dir: &std::path::Path, _task_id: &str) -> Option<DeliveryBaseline> {
    None
}

/// 本地交付捕获 + 落账（capture → record 两步合一，`pub(crate)` 供回归锁
/// 直测）。基线透传锚定（submit 发车前钉住的 HEAD——agent 合法 commit
/// 移动 HEAD 后 HEAD 当基线会失真，delivery_gate 同族）→ exec 捕获
/// 内核 [`crate::delivery::delivery_gate::capture_task_delivery_exec`]（就地 diff +
/// patch 留底 + wire 组装单一权威定义；本地无 checks 捕获接线，诚实缺席）
/// → 落账走集群回调链同款 record（deliveries 表 `{task_id}:branch` =
/// publish 查账键）+ 审计 shim 同源。true = 已入账（含 capture 后落库；
/// capture 缺席 = false + WARN）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_and_record_local_delivery(
    task_db: Option<&std::sync::Arc<nemesis_taskstore::TaskDb>>,
    repo_dir: &std::path::Path,
    workspace_root: &std::path::Path,
    task_id: &str,
    node_id: &str,
    baseline_commit: &str,
    #[cfg(feature = "security")] security_plugin: Option<
        &std::sync::Arc<nemesis_security::pipeline::SecurityPlugin>,
    >,
) -> bool {
    let Some(delivery) = crate::delivery::delivery_gate::capture_task_delivery_exec(
        repo_dir,
        workspace_root,
        task_id,
        node_id,
        Vec::new(),
        Some(baseline_commit),
    ) else {
        tracing::warn!(
            "[LocalDispatch] task {task_id} 交付捕获失败（capture 层缺席）——publish 将诚实报无可发布物"
        );
        return false;
    };
    #[cfg(feature = "security")]
    crate::commands::gateway::record_branch_delivery_audited(
        task_db,
        security_plugin,
        node_id,
        task_id,
        Some(&delivery),
    );
    #[cfg(not(feature = "security"))]
    crate::commands::gateway::record_branch_delivery(task_db, node_id, task_id, Some(&delivery));
    true
}

#[cfg(test)]
mod tests;
