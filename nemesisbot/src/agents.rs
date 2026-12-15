//! 【游离域标记 2026-12-11】Agent 实体域检出为游离域：管理逻辑现住主模块 nemesisbot/src，未
//! 回归归属 crate（nemesis-taskstore，store 在家、管理纪律在外）。未来要修复、独立、继续整合。
//!
//! Agent 持久实体管理器。
//!
//! 记录以 tasks.db `agents` 表为准（[`nemesis_taskstore::SqliteAgentsStore`]）；
//! home/记忆目录物理布局权威定义 = `nemesis-path`（`resolve_agent_*`）。
//! 本模块只做编排纪律：
//!
//! - **两阶段创建**（复合操作纪律）：记录先落 `provisioning` → home
//!   物化（`create_dir_all` 幂等可重跑）→ 条件转移到 `active`。任何一步
//!   中断都不产生假 active 记录。
//! - **惰性物化（2026-11-30）**：home 目录只在**显式意志点**落盘
//!   （自建 agent 创建 / sweep 半创建收敛）；项目镜像注册不再预建——
//!   「项目有会话之后才有资产」，三件资产柜（plans/checkpoints/memory）
//!   各自由首次真实资产写入落盘。
//! - **实体 home 收口迁移**（boot-time 幂等）：旧扁平位
//!   `agents/<id>/home` → 新实体段 `agents/agent/<id>/home`（整树
//!   rename + 记录字段重写）。见 [`AgentManager::migrate_entity_homes`]。
//! - **启动 sweep**：卡在 `provisioning` 的半创建记录在 gateway 启动时
//!   收敛——重物化成功→`active`；物化失败→`failed`（终态，WARN 留痕，
//!   人工可删可重建）。
//! - **main 实体退役**（boot-time 幂等迁移）：main 不是 agent（本体
//!   对话引擎，对话数据全在会话树），agents 表不再承载 main 记录、
//!   不再物化其 home/记忆目录——存量 kind=main 记录删行 + 空目录回收
//!   （非空 WARN 保留，数据安全优先）。见 [`AgentManager::retire_main_entities`]。
//! - **实体目录生命周期（统一口径）**：记录没了、空目录不留——退役/
//!   remove/镜像删除走空壳回收（[`reclaim_entity_dirs_if_empty`]，
//!   非空 WARN 保留）；迁移出成功走物理清除（数据已随迁 B 端，非空
//!   也删，见 `migrate::remove_source_entities`）。
//! - **项目 agent 镜像**：projects.json 是路径权威（语义不变），
//!   agents 表按项目镜像运行时实体（boot 时同步；`kind=project` 的
//!   exec_root=项目目录）。
//!
//! 命名空间规则：project 与 selfbuilt 共享 workspace 记忆（namespace
//! 留空），selfbuilt 独占 `agents/<id>` 命名空间。

#[cfg(test)]
mod tests;

mod bridge;

/// 常驻执行体监督器（per-agent 长驻子进程 + 隔离 + 幂等）。
pub mod runtime;

/// （三方复评）：自建 agent 常驻 LLM loop 生命周期
/// 管理器（`agents.send` WSAPI 的解析/构建/投递面； remove 联动）。
pub mod loop_manager;

/// 第 3 步：VM 持久实体监督器（`vm` feature 闸——收窄/IoT 形态整模块
/// 不进二进制，`nemesis-sandbox/vm` 子模块同闸）。
#[cfg(feature = "vm")]
pub mod vm_runtime;

/// agent 跨节点迁移（`cluster` feature 闸——编排/传输/B 端落地
/// 面全在此；裁剪形态不可迁移，WSAPI 臂诚实报错）。
#[cfg(feature = "cluster")]
pub mod migrate;

/// 第 4 步：`vm.*` WSAPI 桥（web 侧 [`nemesis_web::handlers::vm::VmBridge`]
/// trait 的 [`VmSupervisor`](vm_runtime::VmSupervisor) 实现——投影与转发，
/// gateway 装配期装槽）。pub(crate)：CLI `vm build-image` 前台臂
/// 复用其输入裁决与任务槽判定（同源复用，不另写一份预检）。
#[cfg(feature = "vm")]
pub(crate) mod vm_bridge;

/// 伴生测试（vm_bridge.rs 的 WSL 自动路由纯函数；零内联纪律）。
#[cfg(all(test, feature = "vm"))]
mod vm_bridge_tests;

/// 伴生测试（vm_bridge.rs 的同步目标解析；零内联纪律）。
#[cfg(all(test, feature = "vm"))]
mod vm_bridge_sync_tests;

/// 伴生测试（vm_bridge.rs 构建排水韧性——BUG-20261113-133 同族回归锁；
/// 零内联纪律）。
#[cfg(all(test, feature = "vm"))]
mod vm_bridge_drain_tests;

use std::path::{Path, PathBuf};

use nemesis_path::{
    resolve_agent_home_in_workspace, resolve_agent_memory_dir_in_workspace,
    resolve_typed_agent_home_in_workspace,
};
use nemesis_taskstore::agents::{kind as agent_kind, status as agent_status};
use nemesis_taskstore::{AgentRecord, SqliteAgentsStore, TaskDb};

/// 自建 agent 创建入参。exec_root 由本模块派生（= 自己 home，PLAN 钉死
/// 语义「隔离根=exec_root、跨 agent home 互不可见」）；kind 固定
/// selfbuilt（project 镜像走 [`AgentManager::sync_project_agents`]）。
/// main 无实体（退役迁移，见 [`AgentManager::retire_main_entities`]）。
#[derive(Debug, Clone)]
pub struct CreateAgentParams {
    pub name: String,
    pub tier: String,
    /// 第 4 步：运行时后端档位（`process|vm`；空串同 process）。值域
    /// 校验权威定义 `nemesis_taskstore::agents::runtime_backend::validate`
    /// ——create 落库前过，非法值 loud 拒绝。
    pub runtime_backend: String,
    pub tool_policy: serde_json::Value,
    pub persona_refs: serde_json::Value,
    pub credential_refs: serde_json::Value,
    /// （预留）：主体标识（空 = 未绑定）。只落库不消费——多租户
    /// 闸不做；迁移 `rewrite_record_for_target` 不触碰本字段（全记录
    /// serialize 过 RPC，B 端 upsert 原值保全）。
    pub principal: String,
}

/// sweep 收敛结果（WSAPI/日志可观测面）。
#[derive(Debug, Clone, PartialEq)]
pub struct SweepReport {
    /// provisioning → active（续建成功）。
    pub activated: Vec<String>,
    /// provisioning → failed（物化失败，WARN 留痕）。
    pub failed: Vec<String>,
    /// migrating + 墓碑在场（commit ACK 已达）→ 删记录收敛。
    pub migrated_removed: Vec<String>,
    /// migrating + 无墓碑（commit 未达）→ 回滚 active 照常服务。
    pub reactivated: Vec<String>,
    /// （复核）：migrating + 意图日志在场、无墓碑（commit 已
    /// 发出，B 端可能已激活）→ 冻结转人工（自动回滚 = 同 uuid 双活风险）。
    pub frozen_migrating: Vec<String>,
}

/// Agent 记录管理器（clone 廉价；与任务库共享同一 `Arc<TaskDb>`）。
#[derive(Clone)]
pub struct AgentManager {
    store: SqliteAgentsStore,
    workspace: PathBuf,
    /// 常驻执行体监督器（生命周期接线；gateway post_agent 装配——
    /// supervisor 构造晚于 manager，经 [`Self::set_runtime`] 后补注入。
    /// `None` = 未装配（headless/测试形态），生命周期面诚实不可用）。
    runtime: std::sync::Arc<
        std::sync::RwLock<Option<std::sync::Arc<crate::agents::runtime::AgentRuntimeSupervisor>>>,
    >,
    /// 自建 agent 常驻 LLM loop 管理器（同 runtime 后补注入形态；
    /// `remove` 联动停机摘 loop—— 协调点）。
    loop_manager: std::sync::Arc<
        std::sync::RwLock<Option<std::sync::Arc<crate::agents::loop_manager::AgentLoopManager>>>,
    >,
    /// 第 4 步：VM 常驻后端槽（feature 无关投影 [`VmBackend`]——`vm`
    /// feature 关闭时恒 None，档位路由与管理面诚实降级，off-state 字节
    /// 不变）。gateway post_agent 装配（同 set_runtime 的晚注入纪律）。
    vm: std::sync::Arc<std::sync::RwLock<Option<std::sync::Arc<dyn VmBackend>>>>,
    /// VM 具体型监督器槽——vm_sync 同步引擎的 `internal_call`（内部
    /// 方法通道）需要具体型 [`vm_runtime::VmSupervisor`]；`vm` trait 槽是
    /// feature 无关投影，不携带内部方法。与 `vm` 槽并存（post_agent 同一
    /// 装配点装同一 Arc 的两投影）。
    #[cfg(feature = "vm")]
    vm_supervisor: std::sync::Arc<
        std::sync::RwLock<Option<std::sync::Arc<crate::agents::vm_runtime::VmSupervisor>>>,
    >,
    /// 迁移传输层槽（cluster feature 闸；gateway post_agent 在
    /// cluster Arc 就绪后注入——与 set_runtime 同款晚注入纪律）。
    #[cfg(feature = "cluster")]
    migrate_transport:
        std::sync::Arc<std::sync::RwLock<Option<std::sync::Arc<dyn migrate::MigrateTransport>>>>,
}

// ---------------------------------------------------------------------------
// 第 4 步：VM 常驻后端面（feature 无关投影）
// ---------------------------------------------------------------------------

/// VM 常驻后端的生命周期 + 执行面投影。trait 常在（不挂 feature）——
/// 管理面（agents WSAPI 切档/睡眠/唤醒）与工具路由面（BackendRoutingExecutor）
/// 对它编程，`vm` feature 关闭时槽恒 None：路由面把 VM 档记作 Unavailable
/// 回落 per-call（与「开关关」同语义），管理面诚实报「未装配」。实现 =
/// [`vm_runtime::VmSupervisor`](vm_runtime::VmSupervisor)（cfg vm）。
///
/// supertrait [`PersistentExecutor`](nemesis_agent::remote_executor_tool:PersistentExecutor)
/// 保证路由面与进程档走同一 trait 面（验收门「同一 RuntimeBackend 接口」
/// 的编译期形态）。
#[async_trait::async_trait]
pub trait VmBackend: nemesis_agent::remote_executor_tool::PersistentExecutor {
    /// 睡眠：`Ok(true)` = 已睡眠（状态落盘）；`Ok(false)` = 无运行中实例
    /// 可睡（与进程档 sleep 的「无槽」同义，不算错误）；`Err` = 真实失败。
    async fn sleep_agent(&self, agent_id: &str) -> Result<bool, String>;

    /// 唤醒/冷启。`exec_root` 与进程档 wake 同形签名（审计语义保留）；
    /// VM 档工作区在 guest 内 `/workspace`，宿主路径不进 guest（共享子树
    /// 接线诚实后置——Step 3 `shared_host_path: None` 注记同源）。
    async fn wake_agent(&self, agent_id: &str, exec_root: &Path) -> Result<(), String>;

    /// 运行中实例的 agent 清单（slots 投影用；睡眠/冷停实例不在清单——
    /// 与进程档「睡着的槽已离开 map」同语义）。
    fn running_agents(&self) -> Vec<String>;

    /// （复评）+ （三轮复评）：删除联动逐出，
    /// **两段式**（prepare / commit / abort）。`AgentManager::remove` **无条件**
    /// 调 prepare（不读 runtime_backend——切过档的旧 VM 实例一并收敛）：
    /// 进临时拒绝态（新启动被拒）+ 运行实例冷停出 map，**可逆**；DB
    /// 删除成功后 commit（临时态转永久墓碑），失败则 abort（临时态
    /// 解除，记录仍在册 = 身份可再唤醒）。commit/abort 同步不可失败；三者
    /// **均无默认实现**——默认 Ok/空操作会把未来实现者的漏接静默成老 bug。
    async fn evict_agent_prepare(&self, agent_id: &str) -> Result<(), String>;
    fn evict_agent_commit(&self, agent_id: &str);
    fn evict_agent_abort(&self, agent_id: &str);
}

// ---------------------------------------------------------------------------
// 进程级管理器槽（gateway boot 装配，WSAPI/集群宣告消费）
// ---------------------------------------------------------------------------
// `RwLock<Option<_>>` 可替换而非 OnceLock（同 nemesis-web PROJECTS_BRIDGE 的
// 设计偏差理由）：crate 内测试需要「未装配诚实报错」与「装配后各臂」两类
// 形态并存，并行测试进程内共享静态槽，OnceLock 只能 set 一次会互踩。

static MANAGER_SLOT: parking_lot::RwLock<Option<std::sync::Arc<AgentManager>>> =
    parking_lot::RwLock::new(None);

/// gateway boot 装配（幂等覆盖——agent 重启重建走同一函数重装）。
pub fn install_manager(m: std::sync::Arc<AgentManager>) {
    *MANAGER_SLOT.write() = Some(m);
}

/// 槽读取（未装配 = None，消费方诚实降级——headless/独立测试无 gateway）。
pub fn manager() -> Option<std::sync::Arc<AgentManager>> {
    MANAGER_SLOT.read().clone()
}

impl AgentManager {
    pub fn from_db(workspace: PathBuf, db: std::sync::Arc<TaskDb>) -> Self {
        Self {
            store: SqliteAgentsStore::from_db(db),
            workspace,
            runtime: std::sync::Arc::new(std::sync::RwLock::new(None)),
            loop_manager: std::sync::Arc::new(std::sync::RwLock::new(None)),
            vm: std::sync::Arc::new(std::sync::RwLock::new(None)),
            #[cfg(feature = "vm")]
            vm_supervisor: std::sync::Arc::new(std::sync::RwLock::new(None)),
            #[cfg(feature = "cluster")]
            migrate_transport: std::sync::Arc::new(std::sync::RwLock::new(None)),
        }
    }

    /// 常驻监督器后补注入（supervisor 构造晚于 manager——gateway
    /// post_agent 在两件都在场时接线；幂等覆盖）。
    pub fn set_runtime(&self, rt: std::sync::Arc<crate::agents::runtime::AgentRuntimeSupervisor>) {
        *self.runtime.write().expect("agent manager runtime lock") = Some(rt);
    }

    /// 取监督器快照（clone Arc 出来，不持锁返回）。
    pub fn runtime(
        &self,
    ) -> Option<std::sync::Arc<crate::agents::runtime::AgentRuntimeSupervisor>> {
        self.runtime
            .read()
            .expect("agent manager runtime lock")
            .clone()
    }

    /// 自建 agent 常驻 loop 管理器后补注入（同 runtime 形态——loop
    /// manager 需要 main loop 的 session_store，构造晚于 manager；幂等覆盖）。
    pub fn set_loop_manager(
        &self,
        lm: std::sync::Arc<crate::agents::loop_manager::AgentLoopManager>,
    ) {
        *self.loop_manager.write().expect("agent manager loop lock") = Some(lm);
    }

    /// 取 loop manager 快照（未装配 = None——headless/测试形态，会话面
    /// 诚实不可用）。
    pub fn loop_manager(
        &self,
    ) -> Option<std::sync::Arc<crate::agents::loop_manager::AgentLoopManager>> {
        self.loop_manager
            .read()
            .expect("agent manager loop lock")
            .clone()
    }

    /// 第 4 步：VM 后端后补注入（supervisor 构造晚于 manager——gateway
    /// post_agent 在两件都在场时接线；幂等覆盖）。唯一调用方在
    /// `#[cfg(feature = "vm")]` 装配块内——vm 关态 dead，allow 门随 feature。
    #[cfg_attr(not(feature = "vm"), allow(dead_code))]
    pub fn set_vm_backend(&self, vm: std::sync::Arc<dyn VmBackend>) {
        *self.vm.write().expect("agent manager vm lock") = Some(vm);
    }

    /// 取 VM 后端快照（feature 关 / 未装配 = None）。
    pub fn vm_backend(&self) -> Option<std::sync::Arc<dyn VmBackend>> {
        self.vm.read().expect("agent manager vm lock").clone()
    }

    /// VM 具体型监督器注入（与 set_vm_backend 同一装配点、同一 Arc
    /// 的两投影；幂等覆盖）。
    #[cfg(feature = "vm")]
    pub fn set_vm_supervisor(&self, sup: std::sync::Arc<crate::agents::vm_runtime::VmSupervisor>) {
        *self
            .vm_supervisor
            .write()
            .expect("agent manager vm supervisor lock") = Some(sup);
    }

    /// 取具体型监督器快照（vm 关 / 未装配 = None——vm_sync 诚实不可用）。
    #[cfg(feature = "vm")]
    pub fn vm_supervisor(&self) -> Option<std::sync::Arc<crate::agents::vm_runtime::VmSupervisor>> {
        self.vm_supervisor
            .read()
            .expect("agent manager vm supervisor lock")
            .clone()
    }

    /// 迁移传输层注入（cluster Arc 就绪后；幂等覆盖）。
    #[cfg(feature = "cluster")]
    pub fn set_migrate_transport(&self, t: std::sync::Arc<dyn migrate::MigrateTransport>) {
        *self
            .migrate_transport
            .write()
            .expect("agent manager migrate transport lock") = Some(t);
    }

    /// 取迁移传输层快照（cluster 关 / 未注入 = None——迁移面诚实报错）。
    #[cfg(feature = "cluster")]
    pub fn migrate_transport(&self) -> Option<std::sync::Arc<dyn migrate::MigrateTransport>> {
        self.migrate_transport
            .read()
            .expect("agent manager migrate transport lock")
            .clone()
    }

    /// 迁移一个 selfbuilt agent 到目标节点。cluster 裁剪形态恒
    /// 不可用（诚实报错）；启用形态全权委托
    /// [`migrate::migrate_agent`](crate::agents:migrate::migrate_agent)
    /// 的 12 步编排（validate/转移/回滚/墓碑语义见该模块头）。
    #[cfg(feature = "cluster")]
    pub async fn migrate_agent(
        &self,
        agent_id: &str,
        target_node: &str,
    ) -> Result<serde_json::Value, String> {
        migrate::migrate_agent(self, agent_id, target_node).await
    }

    /// （cluster 裁剪形态）：迁移不可用。
    #[cfg(not(feature = "cluster"))]
    pub async fn migrate_agent(
        &self,
        agent_id: &str,
        _target_node: &str,
    ) -> Result<serde_json::Value, String> {
        let _ = agent_id;
        Err("agent 迁移不可用：cluster feature 未编译".to_string())
    }

    /// 按项目 ID 查项目 agent 记录（kind=project 且 project_id 匹配；
    /// status 不筛——provisioning/failed 形态下 ensure_running 会诚实失败，
    /// 拦截消息比静默放行诚实）。存储读取失败 = warn + None（消息路由热
    /// 路径不因账本故障整体停车，但留痕）。
    pub fn agent_by_project(&self, project_id: &str) -> Option<AgentRecord> {
        match self.store.list_all() {
            Ok(rows) => rows.into_iter().find(|r| {
                r.kind == agent_kind::PROJECT && r.project_id.as_deref() == Some(project_id)
            }),
            Err(e) => {
                tracing::warn!(
                    "[Agents] agent_by_project({project_id}) 存储读取失败，按无 agent 处理: {e}"
                );
                None
            }
        }
    }

    /// 两阶段创建（自建 agent）：`provisioning` 落库 → home 物化（幂等）→
    /// `active`。exec_root=自己 home（隔离根语义：跨 agent home 互不可）。
    /// 物化失败 = 记录留在 `provisioning`（启动 sweep 会重试收敛），错误
    /// 上抛给调用方（诚实失败，不留假成功）。
    pub fn create_agent(&self, p: CreateAgentParams) -> Result<AgentRecord, String> {
        let name = p.name.trim();
        if name.is_empty() {
            return Err("agent name 不能为空".to_string());
        }

        let agent_id = uuid::Uuid::new_v4().simple().to_string();
        // 凭据引用面创建期封死（vault:agent/<self_id>/<name> 约定，跨
        // agent 引用拒绝）——先验后落库，失败不留半创建。
        validate_credential_refs(&agent_id, &p.credential_refs)?;
        // 档位值域同点封死（第 4 步；空串同 process——旧调用方零迁移）。
        let runtime_backend =
            nemesis_taskstore::agents::runtime_backend::validate(&p.runtime_backend)?.to_string();
        let home = resolve_agent_home_in_workspace(&self.workspace, &agent_id);
        let mut record = AgentRecord::new_provisioning(&agent_id, name, agent_kind::SELFBUILT);
        record.exec_root = home.to_string_lossy().to_string();
        record.home_path = home_path_str(&self.workspace, &agent_id);
        record.tier = p.tier;
        record.runtime_backend = runtime_backend;
        record.tool_policy = p.tool_policy;
        record.persona_refs = p.persona_refs;
        // selfbuilt 独占 `agents/<id>` 记忆域。
        record.memory_namespace = format!("agents/{agent_id}");
        record.credential_refs = p.credential_refs;
        // （预留）：主体标识落库（只立字段，无消费方）。
        record.principal = p.principal;

        // 段：记录先落库（provisioning）——后续任何失败都留有
        // 可收敛的痕迹，不产生「目录在、记录无」的孤儿。
        self.store.upsert(&record)?;
        // 段：home 物化（幂等）+ 条件转移。转移失败（并发抢先）
        // 不算错误——记录已 active 即达目的。
        materialize_home(&self.workspace, &agent_id)?;
        self.store.transition_status(
            &agent_id,
            agent_status::PROVISIONING,
            agent_status::ACTIVE,
        )?;
        self.store
            .get(&agent_id)?
            .ok_or_else(|| format!("agent {agent_id} 刚创建即读失（存储不一致）"))
    }

    /// 第 4 步：运行时后端切档（⑦「上层无感」的写入口）。权威 =
    /// tasks.db 记录字段；工具调用侧路由执行器每调用现读——切档即时生效，
    /// 无需重启 loop 或迁移会话（对话/记忆/交付语义不变）。原档常驻实例
    /// 如需释放，走 sleep（跨档生命周期互不自动接管——切档是偏好变更，
    /// 不是停机指令）。
    pub fn update_backend(
        &self,
        agent_id: &str,
        runtime_backend: &str,
    ) -> Result<AgentRecord, String> {
        let backend =
            nemesis_taskstore::agents::runtime_backend::validate(runtime_backend)?.to_string();
        let mut rec = self
            .get(agent_id)?
            .ok_or_else(|| format!("agent 不存在: {agent_id}"))?;
        if rec.runtime_backend == backend {
            return Ok(rec); // 幂等：同档重复切 = 无操作（诚实返回现值）。
        }
        rec.runtime_backend = backend;
        self.store.upsert(&rec)?;
        tracing::info!(
            agent_id = %agent_id,
            backend = %rec.runtime_backend,
            "[agents] runtime_backend 切档已落库（下次工具调用现读生效）"
        );
        Ok(rec)
    }

    /// main 实体退役迁移（boot-time 幂等）。main 不是 agent——它是本体
    /// 对话引擎的内部实现，不做任何本地数据操作（对话/记忆/工具产物全在
    /// 会话树与全局位），agents 表不再承载 main 记录、不再物化其实体
    /// 目录。历史 seed 版本留下的存量按此收敛：
    /// - 删行（`agents` 表 kind=main 记录全部移除）；
    /// - 目录回收三层：`agents/agent/<id>/home`（home 本体）→
    ///   `agents/agent/<id>`（外壳——内层清空后只剩空壳，**一并摘除，
    ///   main 在 agents/ 下不留任何目录**；外壳仅在内层已清/从未存在时
    ///   尝试，非空外壳 = 有未预期内容）→ `memory/agents/<id>`。
    ///   `remove_dir` 只吃**空**目录：main 从不往里写东西，正常形态为空、
    ///   直接消失；非空失败 = 有真实数据（如 per-agent 知识库配置被写过），
    ///   WARN 保留现场（数据安全优先，不明删；行已删、目录残留无消费方，
    ///   无害）。
    ///
    /// 幂等：无 kind=main 行时零操作。返回退役条数。
    pub fn retire_main_entities(&self) -> Result<usize, String> {
        let legacy: Vec<AgentRecord> = self
            .store
            .list_all()?
            .into_iter()
            .filter(|r| r.kind == agent_kind::MAIN)
            .collect();
        let mut retired = 0usize;
        for record in legacy {
            let agent_id = record.agent_id.clone();
            self.store.remove(&agent_id)?;
            reclaim_entity_dirs_if_empty(&self.workspace, &agent_id, "main 实体退役");
            retired += 1;
        }
        if retired > 0 {
            tracing::info!(
                "[Agents] main 实体退役：清理 {retired} 条历史记录（main 不是 agent，agents 表不再承载本体）"
            );
        }
        Ok(retired)
    }

    /// 实体 home 收口迁移（boot-time 幂等，2026-11-30）：旧扁平位
    /// `agents/<id>/home` → 新实体段 `agents/agent/<id>/home`。背景：实体
    /// home 曾与「会话存量扁平位」（拍板 4 永久保留）同层——`agents/` 根
    /// 下裸 hex 目录看不出是什么实体（生产验收异常 #1 的归类债）。收口后
    /// 实体走 `agent/` 固定词段，扁平位只剩会话资产树语义。
    ///
    /// 迁移语义：
    /// - **整树 rename**（外壳 `agents/<id>` → `agents/agent/<id>`，同卷
    ///   原子、含 home 全部资产——存量资产不丢）；旧外壳搬空即消失，
    ///   无残留壳。
    /// - **字段重写**：`home_path` 钉新公式；`exec_root` 仅当恰为旧 home
    ///   字符串时随迁（selfbuilt 的「执行根=自己 home」语义；project 镜像
    ///   的 exec_root=项目目录，不触碰）。
    /// - **幂等判据**：`record.home_path` 已是新公式 → 跳过（本迁移后
    ///   新建的记录天然落新公式，恒零操作）。
    /// - 新旧位**同时在场** = 未预期的双活形态 → WARN 跳过留人工裁决
    ///   （数据安全优先，不猜哪份是真相）；rename 失败（句柄占用/跨卷）
    ///   → WARN 旧树保留原位，下次 boot 重试。
    /// - 旧位**无目录**的记录（纯登记，从未物化）→ 只重写字段（目录
    ///   等首次资产写入，惰性纪律）。
    ///
    /// boot 时序：先于 [`Self::retire_main_entities`]（main 存量目录先搬
    /// 新位、退役回收才吃得着）与 [`Self::sync_project_agents`]（漂移判据
    /// 依赖新公式）。返回迁移条数。
    pub fn migrate_entity_homes(&self) -> Result<usize, String> {
        let records = self.store.list_all()?;
        let mut migrated = 0usize;
        for record in records {
            let agent_id = record.agent_id.clone();
            let new_home = resolve_agent_home_in_workspace(&self.workspace, &agent_id);
            let new_home_str = new_home.to_string_lossy().to_string();
            if record.home_path == new_home_str {
                continue; // 已收口（幂等判据）。
            }
            // 旧位 = 存量扁平公式（会话侧同款；实体旧 home 与它重合是
            // 历史形态，收口后分叉）。
            let old_home = resolve_typed_agent_home_in_workspace(&self.workspace, None, &agent_id);
            if old_home.is_dir() {
                let (Some(old_shell), Some(new_shell)) = (old_home.parent(), new_home.parent())
                else {
                    continue;
                };
                if new_home.exists() {
                    tracing::warn!(
                        "[Agents] 实体 {agent_id} 新旧 home 同时在场（{} / {}），迁移跳过留人工裁决",
                        old_home.display(),
                        new_home.display()
                    );
                    continue;
                }
                // rename 不建父目录：实体段 agents/agent/ 必须先在场（老
                // workspace 从未建过新实体 = 段缺席，rename 恒 NotFound →
                // 每次 boot 空转 WARN）。目标外壳若是历史半创建空壳（无
                // home），摘空壳再搬；非空 = 未预期内容，WARN 留人工。
                if new_shell.exists()
                    && let Err(e) = std::fs::remove_dir(new_shell)
                {
                    tracing::warn!(
                        "[Agents] 实体 {agent_id} 目标外壳非空（{}），迁移跳过留人工裁决: {e}",
                        new_shell.display()
                    );
                    continue;
                }
                let segment = new_shell
                    .parent()
                    .map(std::path::Path::to_path_buf)
                    .unwrap_or_else(|| self.workspace.to_path_buf());
                if let Err(e) = std::fs::create_dir_all(&segment)
                    .and_then(|()| std::fs::rename(old_shell, new_shell))
                {
                    tracing::warn!(
                        "[Agents] 实体 {agent_id} home 迁移失败（旧树保留原位，下次 boot 重试）: \
                         {} → {}: {e}",
                        old_home.display(),
                        new_home.display()
                    );
                    continue;
                }
            }
            let mut updated = record.clone();
            updated.home_path = new_home_str.clone();
            let old_home_str = old_home.to_string_lossy().to_string();
            if updated.exec_root == old_home_str {
                updated.exec_root = new_home_str;
            }
            self.store.upsert(&updated)?;
            migrated += 1;
        }
        if migrated > 0 {
            tracing::info!(
                "[Agents] 实体 home 收口迁移: {migrated} 条（agents/<id> → agents/agent/<id>）"
            );
        }
        Ok(migrated)
    }

    /// 项目 agent 镜像同步（boot-time 幂等）：projects.json 条目 → agents
    /// 表。已存在（按 project_id 匹配）做**漂移自愈**（BUG-20261124-003：
    /// exec_root/home_path 是创建时刻的绝对路径快照——项目目录搬迁或整包
    /// workspace 换址后存量记录指旧址，spec 装配 `validate_exec_root` 失败
    /// =「项目当前不可用」假象）；路径与 name 均无漂移才跳过（BUG-
    /// 20261201-110：projects.rename 只改注册表 name 不动 path，改名比对
    /// 独立于路径漂移）；新 exec_root 校验失败则 WARN 保留现值（不把能跑
    /// 的镜像改坏）；不存在则创建（exec_root=项目目录）。项目移除后表记
    /// 录保留（与 projects.json「注册不拥有」同语义；孤儿由 `owner_of`
    /// 链路自然降级）。
    ///
    /// 惰性物化（2026-11-30）：镜像创建/刷新**不再物化 home 目录**——
    /// 「项目有会话之后才有资产」纪律（注册是身份登记，不是资产配给）；
    /// 三件资产柜（plans/checkpoints/memory）各自由首次真实资产写入落盘
    /// （spec.rs 懒建安全性逐路径核实）。跳过/失败路径与迁移时序：boot
    /// 先跑 [`Self::migrate_entity_homes`]（旧位树搬家）再进本同步，漂移
    /// 判据 `home_path == new_home` 在迁移后自然成立、不产生二次刷新。
    pub fn sync_project_agents(
        &self,
        entries: &[(String, String, PathBuf)],
    ) -> Result<Vec<String>, String> {
        let mut created = Vec::new();
        let mut refreshed = 0usize;
        let existing: Vec<AgentRecord> = self
            .store
            .list_all()?
            .into_iter()
            .filter(|r| r.kind == agent_kind::PROJECT)
            .filter(|r| r.project_id.is_some())
            .collect();
        for (project_id, name, path) in entries {
            // 已有镜像 → 漂移自愈。
            if let Some(record) = existing
                .iter()
                .find(|r| r.project_id.as_deref() == Some(project_id.as_str()))
            {
                let new_exec = match validate_exec_root(path) {
                    Ok(p) => p.to_string_lossy().to_string(),
                    Err(e) => {
                        tracing::warn!(
                            "[Agents] 项目 {project_id} 镜像刷新跳过（项目目录当前不可用，保留现值 {}）: {e}",
                            record.exec_root
                        );
                        continue;
                    }
                };
                // agent_id 稳定 → home 派生路径只随 workspace 换址变化。
                let new_home = home_path_str(&self.workspace, &record.agent_id);
                // 项目改名联动独立于路径漂移（BUG-20261201-110）：
                // projects.rename 只改注册表 name 不动 path——纯改名场景
                // exec_root/home_path 均无漂移，旧形态「无漂移即 continue」
                // 让镜像 name 永远停在 seed 时刻旧值（agents.list/bridge
                // 投影幽灵名，与下方改名联动注释的声明自相矛盾）。
                let drifted = record.exec_root != new_exec || record.home_path != new_home;
                let renamed = record.name != *name;
                if !drifted && !renamed {
                    continue;
                }
                let mut updated = record.clone();
                if drifted {
                    updated.exec_root = new_exec;
                    updated.home_path = new_home;
                }
                // 项目改名联动：镜像 name 同步注册表现值（seed 时刻的快照
                // 同样会陈旧）。
                updated.name = name.clone();
                self.store.upsert(&updated)?;
                // 惰性物化纪律：刷新臂不物化 home 目录（首次真实资产写入
                // 才落盘）；上游 drift 臂曾带 materialize_home，与本纪律
                // 冲突，不采。
                refreshed += 1;
                continue;
            }
            let exec_root = validate_exec_root(path).map_err(|e| {
                format!("project {project_id} exec_root 校验失败（项目目录不可用？）: {e}")
            })?;
            let agent_id = uuid::Uuid::new_v4().simple().to_string();
            let mut record = AgentRecord::new_provisioning(&agent_id, name, agent_kind::PROJECT);
            record.exec_root = exec_root.to_string_lossy().to_string();
            record.home_path = home_path_str(&self.workspace, &agent_id);
            record.project_id = Some(project_id.clone());
            // project 共享 workspace 记忆（与 create_agent 的 kind 规则一致）。
            record.memory_namespace = String::new();
            // 惰性物化：只登记记录，不建 home 目录（目录等首次资产写入；
            // provisioning → active 转移不依赖目录在场——sweep 语义不变，
            // 物化失败分支对懒建形态恒不触发）。
            self.store.upsert(&record)?;
            self.store.transition_status(
                &agent_id,
                agent_status::PROVISIONING,
                agent_status::ACTIVE,
            )?;
            created.push(agent_id);
        }
        if refreshed > 0 {
            tracing::info!(
                "[Agents] 项目镜像自愈刷新: {refreshed} 条（exec_root/home_path/name 对齐现部署）"
            );
        }
        Ok(created)
    }

    /// 项目镜像记录定向清理（projects.remove 联动）：按 project_id 摘
    /// kind=project 记录，返回摘除条数。镜像记录是注册表条目的投影——
    /// 条目摘除后投影若留着，agents.list 会出现指向已删项目的幽灵记录，
    /// 盘上 home 也成了无人认领的孤儿（home 收编后镜像带 home_path，
    /// 孤儿有物理目录）。home 目录按 [`Self::remove`] 同语义空壳回收
    /// （空目录摘除、非空保守保留 WARN 留痕，[`reclaim_entity_dirs_if_empty`]）。
    /// boot 期刻意**不做**全量对账：registry 是
    /// lenient 读（损坏=空列表），以空集对账会误删全部镜像（脚枪不造；
    /// remove 时点清理已足够，历史孤儿无害）。
    pub fn remove_project_mirror(&self, project_id: &str) -> Result<usize, String> {
        let mut removed = 0;
        for record in self.store.list_all()? {
            if record.kind == agent_kind::PROJECT
                && record.project_id.as_deref() == Some(project_id)
            {
                self.store.remove(&record.agent_id)?;
                reclaim_entity_dirs_if_empty(&self.workspace, &record.agent_id, "项目镜像删除");
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// 启动 sweep：收敛卡在 `provisioning` 的半创建记录。重物化成功 →
    /// `active`；失败 → `failed` 终态（调用方 WARN 留痕）。- 起同批
    /// 收敛 `migrating` 残留（cluster 启用形态）：墓碑在场 = 迁移成功
    /// 终局删记录；缺席 = commit 未达回滚 active。
    pub fn sweep(&self) -> Result<SweepReport, String> {
        let mut report = SweepReport {
            activated: Vec::new(),
            failed: Vec::new(),
            migrated_removed: Vec::new(),
            reactivated: Vec::new(),
            frozen_migrating: Vec::new(),
        };
        for record in self.store.list_all()? {
            if record.status != agent_status::PROVISIONING {
                continue;
            }
            let agent_id = record.agent_id.clone();
            match materialize_home(&self.workspace, &agent_id) {
                Ok(()) => {
                    if self.store.transition_status(
                        &agent_id,
                        agent_status::PROVISIONING,
                        agent_status::ACTIVE,
                    )? {
                        report.activated.push(agent_id);
                    }
                }
                Err(e) => {
                    if self.store.transition_status(
                        &agent_id,
                        agent_status::PROVISIONING,
                        agent_status::FAILED,
                    )? {
                        tracing::warn!(
                            "[Agents] sweep: agent {agent_id} home 物化失败，标 failed（人工可删可重建）: {e}"
                        );
                        report.failed.push(agent_id);
                    }
                }
            }
        }
        // migrating 残留收敛（cluster 裁剪形态无迁移态，恒空跳过）。
        #[cfg(feature = "cluster")]
        migrate::sweep_migrating(&self.store, &self.workspace, &mut report)?;
        Ok(report)
    }

    /// 删除记录（项目/自建/历史遗留记录可删）。删除 = 解除实体注册 +
    /// 空壳回收：记录移除后 home/memory 空目录一并摘除
    /// （[`reclaim_entity_dirs_if_empty`]，`remove_dir` 只吃空目录）；
    /// 非空（有真实数据）保守保留 WARN 留痕——与 main 退役同一 helper
    /// 同一口径（2026-11-30 起；此前「解除注册 ≠ 删文件」会留下无人认领
    /// 的空壳目录）。
    /// （三方复评）：删除联动常驻执行体停机（尽力而为——监督
    /// 器未装配时跳过）+ 看护循环经 registration_check 不再为已删 agent 重
    /// 拉；evict 拿槽锁等在途调用收尾，删除不与 execute 并发脱管。：同批
    /// 联动停机自建 agent 的常驻 LLM loop（记录删了 loop 不留——此后
    /// `agents.send` 走「agent 不存在」诚实报错）。
    ///
    /// 顺序契约（六批复查）：**store 先删、loop 后停**（projects
    /// `remove` 同序）——记录在册时先摘 loop，`lm.remove` 与 `store.remove`
    /// 之间并发抵达的 `agents.send`/`loop_for_agent` 会经 `resolve_or_build`
    /// 查到仍在册的记录把 loop 重建出来（孤儿 loop 存活到重启）；先删记录
    /// 则并发解析立即「agent 不存在」诚实报错，随后 `lm.remove` 收尾停既有
    /// loop。「构建在途」（early get 后、insert 前）的交错由 loop_manager
    /// insert 前的 store 复查封死（`resolve_or_build` 同日注）。store 删除
    /// 失败 = 整个删除失败原样上抛（`lm` 未动，状态一致；runtime evict 已
    /// 发生但子进程按需重建，无泄漏）。
    ///
    /// （二轮复评）：runtime 侧**两段式编排**——`evict_begin`
    /// （置删除在途旗标 + 排空旧槽）先行，旗标覆盖「旧槽已摘、排空等待中」
    /// 与「排空完成、记录未删」两个窗口（期间 `get_or_spawn` 锁内复核拒新，
    /// 删除等待期造不出替代槽）；`store.remove`/`lm.remove` 完成后
    /// `evict_end` 清旗标。store.remove 失败也要清旗标（不得把失败删除泄漏
    /// 成永久拒绝），故不用 `?` 中途返回。
    ///
    /// （复评）：删除联动 VM 后端收敛——`evict_begin` 之前
    /// **无条件**走 VM 逐出（不读 runtime_backend：切过档的旧 VM 实例一并
    /// 收敛）。（三轮复评）改**两段式**：prepare（临时拒绝态
    /// 加冷停出槽，可逆）先行；`store.remove` 成功 → commit（永久墓碑）；
    /// 失败 → abort（临时态解除，记录仍在册 = 身份可再唤醒，已冷停实例走
    /// 正常冷启恢复）。旧单段式的事故面（探针实证）：墓碑先于 DB 删除永久
    /// 生效，DB 失败后「记录在册但身份永久不可唤醒」直到 supervisor 重启。
    /// 显式**不采用**「先删库后停机」换序——那会重新产生已删身份的脱管
    /// 运行实例（此前拆分的原始动机）。
    pub async fn remove(&self, agent_id: &str) -> Result<(), String> {
        if let Some(vm) = self.vm_backend() {
            vm.evict_agent_prepare(agent_id).await.map_err(|e| {
                format!("VM 后端逐出准备失败，删除中止（记录未动，重试即干净）: {e}")
            })?;
        }
        if let Some(rt) = self.runtime() {
            rt.evict_begin(agent_id).await;
        }
        let result = self.store.remove(agent_id);
        match &result {
            Ok(()) => {
                if let Some(lm) = self.loop_manager() {
                    lm.remove(agent_id);
                }
                if let Some(vm) = self.vm_backend() {
                    vm.evict_agent_commit(agent_id);
                }
                // 空壳回收（实体目录生命周期统一口径，2026-11-30）：记录
                // 已删、空目录不留；非空保守保留 WARN 留痕——与 main 退役
                // 同一 helper（此前「解除注册 ≠ 删文件」留下无人认领空壳）。
                reclaim_entity_dirs_if_empty(&self.workspace, agent_id, "agent 删除");
            }
            Err(_) => {
                // 删除失败：解除 VM 临时拒绝态（永久墓碑不落——身份保持
                // 可唤醒）；process 侧旗标由下方 evict_end 统一清。
                if let Some(vm) = self.vm_backend() {
                    vm.evict_agent_abort(agent_id);
                }
            }
        }
        if let Some(rt) = self.runtime() {
            rt.evict_end(agent_id);
        }
        result.map(|_| ())
    }

    pub fn list(&self) -> Result<Vec<AgentRecord>, String> {
        self.store.list_all()
    }

    pub fn get(&self, agent_id: &str) -> Result<Option<AgentRecord>, String> {
        self.store.get(agent_id)
    }

    pub fn touch(&self, agent_id: &str) -> Result<(), String> {
        self.store.touch_last_active(agent_id)
    }
}

/// home 物化路径字符串（nemesis-path 权威定义派生）。
fn home_path_str(workspace: &Path, agent_id: &str) -> String {
    resolve_agent_home_in_workspace(workspace, agent_id)
        .to_string_lossy()
        .to_string()
}

/// home 物化（幂等）：home 目录 + 记忆命名空间目录。`create_dir_all`
/// 天然幂等——重跑零副作用，这是 sweep 续建的安全性基础。
///
/// 惰性物化纪律（2026-11-30）：调用面收窄到**两处显式意志点**——
/// [`AgentManager::create_agent`]（自建 agent：显式创建=用户意志，且
/// exec_root=home 必须在场才可建 loop）与 [`AgentManager::sweep`]
/// （PROVISIONING 半创建收敛）。项目镜像（sync_project_agents）不再
/// 预建——「项目有会话之后才有资产」。
fn materialize_home(workspace: &Path, agent_id: &str) -> Result<(), String> {
    let home = resolve_agent_home_in_workspace(workspace, agent_id);
    std::fs::create_dir_all(&home)
        .map_err(|e| format!("agent home 物化失败 ({}): {e}", home.display()))?;
    let memory = resolve_agent_memory_dir_in_workspace(workspace, agent_id);
    std::fs::create_dir_all(&memory)
        .map_err(|e| format!("agent 记忆目录物化失败 ({}): {e}", memory.display()))?;
    Ok(())
}

/// 实体目录空壳回收（记录移除后的统一口径，单点 helper）：home →
/// 外壳 `agents/agent/<id>` → 实体段 `agents/agent` → memory 四层，
/// `remove_dir` 只吃**空**目录——非空（有真实数据，如 per-agent 知识库
/// 配置被写过）WARN 保留现场（数据安全优先，不明删；记录已删、目录
/// 残留无消费方，无害）。实体段层摘除 = 最后一个实体退场后
/// `agents/agent/` 不留空段目录（无害，纯整洁）。
/// `why` 进 WARN 前缀（区分退役/删除/镜像清理来源）。
/// 消费方：main 实体退役（[`AgentManager::retire_main_entities`]）、
/// [`AgentManager::remove`]（删除联动空壳回收）、
/// [`AgentManager::remove_project_mirror`]。迁移出的源端清除不走此处
/// （数据已随迁 B 端，非空也删——见 `migrate::remove_source_entities`）。
fn reclaim_entity_dirs_if_empty(workspace: &Path, agent_id: &str, why: &str) {
    let home = resolve_agent_home_in_workspace(workspace, agent_id);
    let try_rm = |label: &str, dir: &Path| match std::fs::remove_dir(dir) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => {
            tracing::warn!(
                "[Agents] {why}：{label} 目录未清（非空或占用，保留现场）: {} : {e}",
                dir.display()
            );
            false
        }
    };
    if try_rm("home", &home)
        && let Some(shell) = home.parent()
        && try_rm("agent-root", shell)
    {
        // 实体段 agents/agent/：仅当空（无任何实体残留）才摘除。
        if let Some(seg) = shell.parent() {
            try_rm("entity-segment", seg);
        }
    }
    try_rm(
        "memory",
        &resolve_agent_memory_dir_in_workspace(workspace, agent_id),
    );
}

/// exec_root 校验：绝对路径 + 已存在（执行根不预创建——目录缺失意味着
/// 调用方给了错误目标）。
fn validate_exec_root(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err(format!("exec_root 必须是绝对路径: {}", path.display()));
    }
    if !path.is_dir() {
        return Err(format!("exec_root 目录不存在: {}", path.display()));
    }
    Ok(path.to_path_buf())
}

// ---------------------------------------------------------------------------
// 凭据 vault 别名（`vault:agent/<id>/<name>`，plugin 别名先例
// `vault:plugin/<slug>/<name>` 同构）
// ---------------------------------------------------------------------------

/// agent 凭据别名（`vault:` 全前缀形态，即 vault entry key 加前缀）。
/// 凭据本体只存 vault（AES-256-GCM），agents 表的 credential_refs 只存
/// 引用——web 面投影只出条数不出内容（bridge.rs 同纪律）。
///
/// `#[allow(dead_code)]`：消费面（agent 实体持久化/重启链的凭据装配），
/// 当前无生产调用方；格式由 tests.rs `credential_alias_format` 钉住。
#[allow(dead_code)]
pub fn credential_alias(agent_id: &str, name: &str) -> String {
    format!("vault:agent/{agent_id}/{name}")
}

/// credential_refs 校验：数组形态，每条必须是 `vault:agent/<self_id>/<name>`。
///
/// 跨 agent 引用在创建期就拒绝（隔离性质：A 的记录拿不到 B 的凭据——
/// 引用面封死，不留给运行期解析层兜底）。name 段非空且不含 `vault:` 再套
/// （畸形引用宁可创建期 loud 报错）。
pub fn validate_credential_refs(agent_id: &str, refs: &serde_json::Value) -> Result<(), String> {
    let Some(items) = refs.as_array() else {
        return Err("credential_refs 必须是数组".to_string());
    };
    let prefix = format!("vault:agent/{agent_id}/");
    for item in items {
        let Some(s) = item.as_str() else {
            return Err("credential_refs 条目必须是字符串（vault 别名）".to_string());
        };
        if !s.starts_with(&prefix) {
            return Err(format!(
                "credential_refs 条目 {s:?} 非法：必须是 {prefix:?} 形态（跨 agent 凭据引用拒绝）"
            ));
        }
        let name = s.strip_prefix(&prefix).unwrap();
        if name.is_empty() || name.contains("vault:") {
            return Err(format!("credential_refs 条目 {s:?} 的凭据名段非法"));
        }
    }
    Ok(())
}

/// 解析 agent 凭据（fail loud，vault_runtime 同源每次现开现解锁——
/// `vault set`/轮换落盘后下一次解析即生效）。vault 本体在 nemesis-security
/// （安全子系统）里——security 裁剪形态无 vault 可解析，本函数随之编译期
/// 消失。
///
/// 生产消费面：`agents::loop_manager::preflight_credentials`（agent loop
/// 装配期逐条解析 credential_refs，warn+skip 不阻断）——BUG-20261127-003
/// 修正：此前注释声称「当前无生产调用方」与事实不符（该消费面先于注释
/// 修订接线），多余 `allow(dead_code)` 已随之摘除。全链路行为由 tests.rs
/// `agent_credential_resolution_roundtrip_via_real_vault` 钉住（真 vault
/// 落盘 → 解析出真值）。
#[cfg(feature = "security")]
pub fn resolve_agent_credential(
    workspace: &Path,
    agent_id: &str,
    name: &str,
) -> Result<String, String> {
    let vp = nemesis_path::resolve_vault_path_in_workspace(workspace);
    // Zeroizing 在此边界解包（副本去向 agent credential_refs 注入，释放
    // 时点由 secure-alloc 兜底擦零）。
    crate::security::vault_runtime::resolve_alias_at(&vp, &format!("agent/{agent_id}/{name}"))
        .map(|s| s.as_str().to_string())
}
