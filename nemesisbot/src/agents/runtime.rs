//! 常驻执行体监督器（AgentRuntimeSupervisor）。
//!
//! per-agent 长驻子进程：每个 agent id 一个 executor 角色的 `nemesisbot`
//! 子进程（[`NEMESISBOT_EXECUTOR_AGENT_ID`] 标识），跨工具调用存活；home
//! 即状态（journal / 配置 / 浏览器 profile 全落 agent home），sleep = 进程
//! 退出（状态已落盘），wake / 下次 execute = 重新 spawn。
//!
//! 隔离纪律（①）：spawn 用 `env_clear()` + OS 运行时基线白名单
//! （[`nemesis_agent::remote_executor_tool::filter_env_allowlist`]，剥离
//! 宿主凭据 / token / NEMESISBOT_*）+ home 族重定向（HOME/USERPROFILE/
//! APPDATA/… 全指 agent home）——子进程内 `$HOME` 即 agent home，宿主
//! 凭据不可见。
//!
//! 盒分支（②，`sandbox` feature + Windows）：Sandboxie 引擎就绪时子进程
//! 经 `Start.exe /box:NemesisAgent_<id>` 进 per-agent 常驻盒（transport 换
//! 具名管道，journal / 浏览器 profile 走 OpenFilePath 写穿透）；引擎未就绪
//! 退化纯 stdio（⑥ 兼容回退）。非 Windows：`executor.sandbox=true` 时挂
//! `NEMESISBOT_EXECUTOR_SANDBOX` 标记，子进程 exec_worker 启动自装
//! landlock/bwrap（与 per-call 同源语义，stdio 传输不变）。
//!
//! 幂等纪律（⑤， journal 消费方 + 两相账）：每次调用生成新
//! call_id（v2 协议行）；子进程死亡（Eof）时**一次**重建会话并**原样
//! 重发**同 call_id 请求——裁决在子进程两相账：已完成回缓存结果
//! （at-most-once）；未决意图属只读白名单（read_file/list_dir/grep）→
//! 安全重执行；其余（有副作用）→ 回「结果未知」诚实错误（不盲重试，
//! 重试权交还模型以新 call_id 显式发起）。
//!
//! 槽位看护：watchdog（15s tick）发现死槽 → 清理 → 按同 exec_root
//! 自动重拉（home 即状态，journal/profile 从盘回载）；连续失败超
//! [`MAX_AUTO_RELAUNCH`] 熔断，一次成功 execute/wake 复位预算。idle 到点
//! 自动睡眠**不重拉**（有意的停）；sleep（显式）同理——睡着的槽已离开
//! map，watchdog 看不见它，不会误拉。
//!
//! 失败分型（回落判据）：[`SupervisorError::Unavailable`] = 常驻路径
//! 没跑起来（config 关闭 / 满员 / spawn 失败）——此时**本调用尚未发生**，
//! 调用方按兼容语义回落 per-call；[`SupervisorError::ToolFailed`]
//! = 调用已尝试（可能已有副作用）——原样上抛，**绝不回落**（per-call 是
//! 另一个 journal 禁用的进程，回落 = 有副作用工具的重复执行）。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use nemesis_agent::context::RequestContext;
use nemesis_agent::executor_transport::{
    ExecutorResponseWire, PersistentExecutorSession, TransportError, new_call_id,
};
use nemesis_agent::remote_executor_tool::{
    env_vars_lossy, filter_env_allowlist, home_redirect_env_pairs,
};
use nemesis_config::ExecutorPersistentConfig;
use nemesis_path::resolve_agent_home_in_workspace;

/// call 超时的兜底下限（config 显式 0 = 用缺省档，不做「0=不限」——
/// supervision 面没有不限：卡死的执行体必须被 watchdog/超时回收）。
const FALLBACK_CALL_TIMEOUT_SECS: u64 = 600;

/// executor.credential / credential_ttl_secs **现读**（#32：与
/// `persistent_settings` 同纪律——磁盘是唯一依据；缺段/缺键/文件缺失/
/// 解析失败 = serde default（credential=true / ttl=90000），与
/// `ExecutorSeparationConfig` 同缺省——**安全缺省开**，老 config 无键即
/// 升级生效）。ttl=0 非法（0 不是「永不过期」，是装配错误）→ WARN +
/// 钳回缺省，与 exec_world 装配臂同语义。
#[cfg(all(feature = "security", feature = "compliance"))]
fn executor_credential_settings(config_path: &std::path::Path) -> (bool, u64) {
    let default_ttl = nemesis_security::executor_credential::DEFAULT_TTL_SECS;
    let read = || -> Option<(bool, u64)> {
        let raw = nemesis_utils::fsutil::read_config_string(config_path).ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let sec = v.get("executor")?;
        let credential = sec
            .get("credential")
            .and_then(|x| x.as_bool())
            .unwrap_or(true);
        let ttl = sec
            .get("credential_ttl_secs")
            .and_then(|x| x.as_u64())
            .unwrap_or(default_ttl);
        Some((credential, ttl))
    };
    let (credential, ttl) = read().unwrap_or((true, default_ttl));
    if ttl == 0 {
        tracing::warn!(
            "[Agents] executor.credential_ttl_secs=0 非法（0 不是「永不过期」，\
             是装配错误），钳回缺省 {default_ttl}s"
        );
        (credential, default_ttl)
    } else {
        (credential, ttl)
    }
}

/// 常驻执行体 spawn 的基础 env 对（stdio / 盒两条路径共用的单一装配点，
/// 防 drift）：执行体角色 + 双根（`WORKSPACE` = **exec_root**——工具
/// cwd 锚，main=workspace / project=项目目录 / selfbuilt=home，与
/// `AgentLoopSpec.exec_root` 同一语义；`HOME` = agent home——隔离根，home
/// 族重定向都锚它。两根只在 selfbuilt 形态重合）+ agent id + 常驻标记 +
/// 浏览器身份目录（④/：`NEMESISBOT_BROWSER_PROFILE` 是 MCP 启动链
/// 注入 `--user-data-dir` 的上下文标记——gateway 进程不设它，共享 MCP
/// server 行为零变化；仅执行体上下文内 spawn 的浏览器类 server 拿到
/// per-agent profile）。运输层专用键由调用方按路径补（PIPE /
/// SANDBOX_BACKEND）。
///
/// fallible（#32）：credential 开（缺省）时 spawn 期现签短效凭据 env 对
/// （签发需要 exec_root 可 canonicalize 求指纹）——失败即 Err，调用方
/// 上游映射 Unavailable → per-call 回落（per-call 同样 fail-closed），
/// 绝不无凭据静默 spawn。
fn base_executor_env(
    config_path: &std::path::Path,
    exec_root: &std::path::Path,
    home: &std::path::Path,
    agent_id: &str,
    knowledge_config_path: Option<&std::path::Path>,
    knowledge_roots: &[std::path::PathBuf],
) -> Result<Vec<(String, String)>, String> {
    let mut env = vec![
        ("NEMESISBOT_ROLE".to_string(), "executor".to_string()),
        (
            "NEMESISBOT_EXECUTOR_WORKSPACE".to_string(),
            exec_root.to_string_lossy().into_owned(),
        ),
        (
            "NEMESISBOT_EXECUTOR_HOME".to_string(),
            home.to_string_lossy().into_owned(),
        ),
        (
            "NEMESISBOT_EXECUTOR_AGENT_ID".to_string(),
            agent_id.to_string(),
        ),
        (
            "NEMESISBOT_EXECUTOR_PERSISTENT".to_string(),
            "1".to_string(),
        ),
        (
            "NEMESISBOT_BROWSER_PROFILE".to_string(),
            home.join("browser-profile").to_string_lossy().into_owned(),
        ),
    ];
    // （项目 home 收编）+ 知识库双根（天工系统 v1 第三轮横扫 2026-11-27）：
    // 隔离根与 exec_root 分离时（项目镜像形态）home 作为围栏第二根透传；
    // 知识库配对双根按形态派生追加（main/selfbuilt 形态非空、project 空）。
    // 合并排序去重后经 `NEMESISBOT_EXECUTOR_EXTRA_ROOTS` 透传——子进程侧
    // exec_worker 解析合并进子进程围栏，开关两侧围栏同根。全空 = 不设 env
    // （旧行为）。join 失败（路径含平台分隔符）= 子进程围栏降级单根（拒绝
    // 方向，不放大可写集），warn 留痕不静默。
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if home != exec_root {
        roots.push(home.to_path_buf());
    }
    roots.extend(knowledge_roots.iter().cloned());
    roots.sort();
    roots.dedup();
    if !roots.is_empty() {
        match std::env::join_paths(&roots) {
            Ok(joined) => env.push((
                "NEMESISBOT_EXECUTOR_EXTRA_ROOTS".to_string(),
                joined.to_string_lossy().into_owned(),
            )),
            Err(e) => tracing::warn!(
                "[Agents] executor extra_root env 编码失败（子进程围栏降级单根）: {e}"
            ),
        }
    }
    // 知识库重定向配置路径透传（per-call 通道 env_pairs 同款家族纪律：
    // 只在 Some 时设 env——老网关 spawn 的子进程字节不变）。子进程
    // exec_worker 据此构造 KnowledgeHandle，四文件工具的项目视角路径
    // 重定向在常驻子进程内真实发生（此前常驻链只透传 home 围栏根、
    // 重定向 env 与知识库双根双双缺席）。
    if let Some(kp) = knowledge_config_path {
        env.push((
            "NEMESISBOT_EXECUTOR_KNOWLEDGE_CONFIG".to_string(),
            kp.to_string_lossy().into_owned(),
        ));
    }
    // #32 可验证执行体凭据（feature=security 门控）：spawn 期现签短效
    // token + 验证公钥两组 env 对。签名钥 = 进程级临时钥
    // （`process_signing_key`，与 per-call 通道共用同一钥）；token 绑定
    // exec_root 指纹（子侧校验锚=它的 WORKSPACE env，同值同源）。
    // credential=false → 不注入（子侧 Absent 三态兼容）；签发失败 →
    // Err fail-closed（不无凭据静默 spawn）。非 security 构建两侧一致
    // no-op（子进程校验点随 cfg 消失）。
    #[cfg(all(feature = "security", feature = "compliance"))]
    {
        use nemesis_security::executor_credential as ec;
        let (enabled, ttl) = executor_credential_settings(config_path);
        if enabled {
            let signing = ec::process_signing_key();
            let token = ec::issue(signing, exec_root, ttl)?;
            env.push((ec::ENV_TOKEN.to_string(), token));
            env.push((ec::ENV_PUBKEY.to_string(), ec::public_key_b64(signing)));
        }
    }
    #[cfg(not(all(feature = "security", feature = "compliance")))]
    let _ = config_path;
    Ok(env)
}

/// 知识库常驻子进程面派生（天工系统 v1 第三轮横扫，2026-11-27）：按
/// 常驻执行体形态判别知识库配置路径并派生围栏双根，供
/// [`base_executor_env`] 拼 env。形态判别（与 spawn 侧 exec_root 语义
/// 一一对应，见模块文档双根注释）：
/// - main（exec_root == workspace）→ workspace 级配置
///   `config/config.knowledge.json`（与主 loop 臂同点）；
/// - selfbuilt（exec_root == agent home）→ agent 级配置
///   `agents/agent/<id>/home/config/config.knowledge.json`（与 selfbuilt 臂同点）；
/// - project（exec_root = 项目目录，2026-12-01 项目臂）→ agent 级配置
///   同款路径——agent_id 是镜像记录 UUID，home 即主 workspace 域镜像 home
///   （与装配侧 `spec.agent_home` / WSAPI bridge `knowledge_config_path`
///   同源同点）。
///
/// 返回 `(config_path, fence_roots)`；config_path 指向的文件缺席 = 子进程
/// handle 关闭态（fail-closed，与主进程同语义），不在此预判存在性。
fn knowledge_executor_env_parts(
    workspace: &std::path::Path,
    exec_root: &std::path::Path,
    agent_id: &str,
) -> (Option<std::path::PathBuf>, Vec<std::path::PathBuf>) {
    let config_path = if exec_root == workspace {
        Some(nemesis_path::resolve_workspace_knowledge_config_path_in_workspace(exec_root))
    } else if exec_root == nemesis_path::resolve_agent_home_in_workspace(workspace, agent_id) {
        Some(nemesis_path::resolve_agent_knowledge_config_path_in_workspace(workspace, agent_id))
    } else {
        // project 臂：exec_root=项目目录（记录 kind=project，agent_id=镜像
        // UUID）。配置落镜像 home 域；缺席 = 关闭态，无害于任何形态。
        Some(nemesis_path::resolve_agent_knowledge_config_path_in_workspace(workspace, agent_id))
    };
    let handle = config_path
        .as_ref()
        .map(|p| std::sync::Arc::new(nemesis_agent::knowledge::KnowledgeHandle::new(p.clone())));
    (
        config_path,
        crate::agent_factory::knowledge_fence_roots(handle.as_ref()),
    )
}

/// 优雅关停等待（sleep/watchdog：EOF 信号 → 进程自行退出 → 超时 kill）。
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// 崩溃自动重拉连续预算（槽位看护）：执行体「起来又立刻死」的循环
/// 不放大多烧 CPU——超预算后停手，等下一次显式调用（execute/wake 不受限，
/// lazy spawn 路径与看护无关）。
const MAX_AUTO_RELAUNCH: u32 = 3;

/// 槽位实际隔离形态（能力记录面）：spawn 时按当时的策略判读落定，
/// `slot_states()` 暴露 + `execute()` strict 复检消费。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Isolation {
    /// Sandboxie 盒（Windows + sandbox feature，`executor.sandbox` 请求在场
    /// 且引擎就绪）。
    #[cfg_attr(not(windows), allow(dead_code))] // 非 Windows 构建无构造点（盒臂 Windows 专属）
    Boxed,
    /// 用户态沙盒标记（非 Windows，`executor.sandbox` 请求在场——子进程
    /// exec_worker 自装 landlock/bwrap）。
    #[cfg_attr(windows, allow(dead_code))] // Windows 构建无构造点（盒臂覆盖）
    Userland,
    /// 无隔离 stdio（sandbox=false / 引擎未就绪且非 strict 的兼容回退）。
    Stdio,
}

/// 一个 agent 的常驻槽（会话 + 生命周期时间戳）。
struct AgentSlot {
    /// `None` 只出现在 shutdown 取走的瞬间（取走后槽随即离开 map）。
    session: Option<PersistentExecutorSession>,
    /// 生命周期观测（watchdog/诊断日志用）；idle 判定以 last_used 为准。
    spawned_at: Instant,
    last_used: Instant,
    /// 本槽的 exec_root（槽位看护：崩溃自动重拉用——槽没了记录还在，
    /// 重拉无需回查 agents 表；与 spawn 时传给 [`base_executor_env`] 的
    /// 同一值）。
    exec_root: std::path::PathBuf,
    /// spawn 时判定的实际隔离形态（strict 复检 + slot_states 观测）。
    isolation: Isolation,
}

impl AgentSlot {
    fn session(&mut self) -> &mut PersistentExecutorSession {
        self.session
            .as_mut()
            .expect("session taken only transiently by shutdown")
    }

    /// shutdown(self) 语义经 take 落地（MutexGuard 里移不出值）。
    async fn shutdown(&mut self, grace: Duration) {
        if let Some(s) = self.session.take() {
            s.shutdown(grace).await;
        }
    }

    /// 非 Eof 调用失败（Timeout/Io/Protocol）后的判死收尾：杀 child +
    /// 收尸，返回拼好诊断的 ToolFailed。慢工具超时后子进程仍活着，迟到
    /// 响应滞留管道——会话若继续复用（is_alive=true 不触发重建），下次
    /// 调用读到上一次的迟到行，call_id 永久错位一格（
    /// 超时一次该执行体对后续所有调用报废）。杀掉后由既有「死进程先重
    /// 建」路径在下次调用接手（journal 两相账兜在途副作用语义）；协议级
    /// 串话同理更不该在同一会话上继续。
    async fn fail_poisoned(
        &mut self,
        agent_id: &str,
        tool: &str,
        call_id: &str,
        e: TransportError,
    ) -> SupervisorError {
        let stderr = self.session().stderr_snapshot();
        let child = &mut self.session().child;
        let _ = child.start_kill();
        let _ = child.wait().await;
        tracing::warn!(
            agent_id,
            tool,
            call_id,
            error = %e,
            "persistent executor call failed without EOF; session killed so \
             the next call rebuilds (a late response would desync the \
             request/response stream by one)"
        );
        SupervisorError::ToolFailed(format!("{e}; stderr: {stderr}"))
    }
}

/// supervisor 执行结果错误（分型见模块文档）。
#[derive(Debug)]
pub enum SupervisorError {
    /// 常驻路径不可用（config 关闭 / 满员 / spawn 失败）——调用未发生，
    /// 调用方可安全回落 per-call。
    Unavailable(String),
    /// （三轮复评）：身份生命周期已终结（删除/注销/代次失效）的
    /// 拒绝——调用未发生**且**该身份不该再执行任何工具。与 [`Self::Unavailable`]
    /// 的本质区别：Unavailable 是「本次没执行成，换个路径可以」，本变体是
    /// 「这个身份永远不该再执行」——**禁止回落**（回落 per-call = 已删身份的
    /// 工具照常执行，探针实证的事故面）。
    LifecycleRejected(String),
    /// 调用已尝试且失败（工具报错 / 传输失败）——可能已有副作用，绝不回落。
    ToolFailed(String),
}

impl std::fmt::Display for SupervisorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(m) => write!(f, "persistent executor unavailable: {m}"),
            Self::LifecycleRejected(m) => {
                write!(f, "persistent executor lifecycle rejected: {m}")
            }
            Self::ToolFailed(m) => write!(f, "persistent executor call failed: {m}"),
        }
    }
}

impl std::error::Error for SupervisorError {}

/// 槽位快照（节点宣告观测面：AgentAnnouncement.state 的数据源）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct SlotState {
    pub agent_id: String,
    pub alive: bool,
    pub idle_secs: u64,
    /// 实际隔离形态（能力记录面：`boxed` / `userland` / `stdio`）。
    /// 调用中的槽取不到锁 = 观测不到，`None`（不猜——隔离形态谎报比
    /// 缺报更糟）。
    pub isolation: Option<Isolation>,
}

/// 常驻执行体监督器。所有方法 `&self`（内部锁），跨 agent 并发安全；
/// 同 agent 的调用被槽位互斥串行（协议是严格逐请求应答）。
pub struct AgentRuntimeSupervisor {
    exe_path: PathBuf,
    /// 宿主 APP home（`<home>/workspace/tools/sandboxie/` 的定位锚—— ②
    /// 常驻盒的 SandboxPaths 从这里派生，与 exec_world 通道装配同源）。
    ///
    /// `#[allow(dead_code)]`：唯一读取点在 `try_spawn_boxed_session`
    /// （`cfg(all(feature = "sandbox", windows))`——Sandboxie 引擎本身
    /// Windows-only）；非 Windows 构建无读取点，字段保留是为了单形态
    /// 跨平台结构（cfg 拆字段会裂构造签名）。
    #[allow(dead_code)]
    home: PathBuf,
    workspace: PathBuf,
    config_path: PathBuf,
    /// 隔离策略判读（spawn 决策 + execute 复检共用；磁盘现读纪律与
    /// `persistent_settings` 同源）。
    isolation: crate::exec_world::ExecutorIsolationPolicy,
    slots: Mutex<HashMap<String, std::sync::Arc<tokio::sync::Mutex<AgentSlot>>>>,
    /// 崩溃自动重拉计数（槽位看护熔断）：按 agent 连续计数，一次真实
    /// execute 成功或显式 wake 复位。idle/sleep 不计数（那是有意的停）。
    respawn_attempts: Mutex<HashMap<String, u32>>,
    /// （三方复评）：注册表存在性检查（`None` = 放行）。boot
    /// 装配闭包查 agents 表——已删除的 agent 崩溃后不得被看护循环重拉
    /// （注册删除联动常驻进程生命周期）。
    registration_check: Mutex<Option<std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>>>,
    /// （二轮复评）：删除在途旗标（agent_id 集合）。删除编排
    /// （`AgentManager::remove`）经 [`Self::evict_begin`] 置位 + 排空旧槽、
    /// 记录删除后 [`Self::evict_end`] 清位——旗标覆盖「旧槽已摘、排空等待
    /// 中」与「排空完成、记录未删」两个窗口，`get_or_spawn` 两处锁内复核
    /// 拒新，删除等待期不再造出 evict 覆盖不到的替代槽。
    evicting: Mutex<HashSet<String>>,
    /// （复评）：身份代次表（删除 = 身份事件，代次 +1 且单调
    /// 不清零）。旗标只能拦「删除进行中」，拦不住「删除已完成」——早退检查
    /// 后、插入点前的窗口里删除完整走完（begin→end）即 ABA 复活：spawn 是
    /// 长 await，插表时旗标已清、map 已空，旧检查全部通过。插入点对代次
    /// 复核封死该窗口。叶锁：evict 路径从不持它拿 slots 锁（先动代次再排
    /// 空），get_or_spawn 在 slots 锁内读它——无锁序环。
    generations: Mutex<HashMap<String, u64>>,
    #[cfg(test)]
    review_spawn_barrier: Mutex<Option<std::sync::Arc<(tokio::sync::Notify, tokio::sync::Notify)>>>,
}

impl AgentRuntimeSupervisor {
    pub fn new(exe_path: PathBuf, home: PathBuf, workspace: PathBuf, config_path: PathBuf) -> Self {
        Self {
            exe_path,
            home,
            workspace,
            isolation: crate::exec_world::ExecutorIsolationPolicy::new(config_path.clone()),
            config_path,
            slots: Mutex::new(HashMap::new()),
            respawn_attempts: Mutex::new(HashMap::new()),
            registration_check: Mutex::new(None),
            evicting: Mutex::new(HashSet::new()),
            generations: Mutex::new(HashMap::new()),
            #[cfg(test)]
            review_spawn_barrier: Mutex::new(None),
        }
    }

    /// 注入注册表存在性检查（幂等覆盖）。`None` 期间 = 放行（headless
    /// /测试形态零改动）。
    pub fn set_registration_check(
        &self,
        check: std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>,
    ) {
        *self
            .registration_check
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(check);
    }

    /// 注册表仍在？未装配检查闭包 = 放行（不猜不拦）。
    fn registered(&self, agent_id: &str) -> bool {
        match self
            .registration_check
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            None => true,
            Some(check) => check(agent_id),
        }
    }

    /// 注册删除联动停机——停进程（拿槽锁等在途调用收尾，删除不与
    /// execute 并发脱管）+ 清重拉预算（watchdog 不再为已删 agent 记账）。
    /// 幂等：槽不在 = 只清预算，不报错。
    pub async fn evict(&self, agent_id: &str) {
        self.remove_and_shutdown(agent_id, "removed").await;
        self.clear_relaunch_counter(agent_id);
    }

    /// 删除编排——**代次 +1**（先于旗标与排空：删除是身份
    /// 事件，begin 与 end 之间抵达的 spawn 由旗标拦，begin 前已过早退检查、
    /// 在 spawn 中途的由插入点代次复核拦）+ 置在途旗标 + 排空既有槽。幂等：
    /// 重复 begin 只重复排空（evict 本身幂等；代次继续 +1 无害——单调）。
    pub async fn evict_begin(&self, agent_id: &str) {
        self.bump_generation(agent_id);
        self.evicting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(agent_id.to_string());
        self.evict(agent_id).await;
    }

    /// 删除编排收尾——清在途旗标（**不清代次**——：代次单调，删除
    /// 已完成的事实由代次表达，`get_or_spawn` 插入点复核对它裁决）。调用
    /// 时机 = 注册记录已删、loop 已停之后（`AgentManager::remove`）：此刻
    /// 起该 agent 的新请求走正常路径（解析面「agent 不存在」诚实报错），
    /// 旗标不得泄漏成永久拒绝。
    pub fn evict_end(&self, agent_id: &str) {
        self.evicting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(agent_id);
    }

    /// 代次 +1 并返回新值（叶锁，持锁不嵌套）。
    fn bump_generation(&self, agent_id: &str) -> u64 {
        let mut g = self.generations.lock().unwrap_or_else(|e| e.into_inner());
        let entry = g.entry(agent_id.to_string()).or_insert(0);
        *entry += 1;
        *entry
    }

    /// 当前代次（无记录 = 0）。
    fn generation(&self, agent_id: &str) -> u64 {
        self.generations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .copied()
            .unwrap_or(0)
    }

    /// 删除在途？（get_or_spawn 两处锁内复核的判据。）
    fn is_evicting(&self, agent_id: &str) -> bool {
        self.evicting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(agent_id)
    }

    /// config.json **现读**（与 tier `check_config_reload` 同纪律：磁盘是
    /// 唯一依据，dashboard/CLI 改键即时生效，无快照表）。None = 持久化
    /// 档关闭（enabled=false / 键缺失 / 文件缺失 / 解析失败——全部归「不可
    /// 用」，不猜不兜底）。
    fn persistent_settings(&self) -> Option<ExecutorPersistentConfig> {
        let raw = nemesis_utils::fsutil::read_config_string(&self.config_path).ok()?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let cfg: ExecutorPersistentConfig =
            serde_json::from_value(v.get("executor")?.get("persistent")?.clone()).ok()?;
        cfg.enabled.then_some(cfg)
    }

    /// 接线判断面：持久化档当前是否开启。
    pub fn persistent_enabled(&self) -> bool {
        self.persistent_settings().is_some()
    }

    /// agent home（物理布局单一权威 = nemesis-path）。
    pub fn agent_home(&self, agent_id: &str) -> PathBuf {
        resolve_agent_home_in_workspace(&self.workspace, agent_id)
    }

    /// 在常驻执行体内执行一次工具调用。失败分型见模块文档。
    ///
    /// `exec_root` 是本次调用的工作区锚（来自 agents 表记录的
    /// `exec_root` 字段——main=workspace / project=项目目录 /
    /// selfbuilt=home，调用方经常驻路由闭包现查 manager 传入；spawn 时
    /// 写进子进程 `NEMESISBOT_EXECUTOR_WORKSPACE`）。同 agent 的并发调用
    /// 共用同一 exec_root（记录不可变字段），槽位互斥串行不受影响。
    pub async fn execute(
        &self,
        agent_id: &str,
        exec_root: &std::path::Path,
        tool: &str,
        args: &str,
        ctx: &RequestContext,
    ) -> Result<String, SupervisorError> {
        let settings = self
            .persistent_settings()
            .ok_or_else(|| SupervisorError::Unavailable("persistent disabled in config".into()))?;
        let context_value = serde_json::to_value(ctx)
            .map_err(|e| SupervisorError::Unavailable(format!("serialize context: {e}")))?;
        let call_id = new_call_id();
        let request_line =
            PersistentExecutorSession::build_v2_request_line(tool, args, &context_value, &call_id)
                .map_err(SupervisorError::Unavailable)?;

        let slot = self.get_or_spawn(agent_id, exec_root, &settings).await?;
        let mut guard = slot.lock().await;
        self.call_locked_slot(
            &mut guard,
            agent_id,
            exec_root,
            tool,
            &call_id,
            &request_line,
            settings.call_timeout_secs,
        )
        .await
    }

    /// 槽锁在手后的完整调用序列（execute 主体拆出——测试可绕过
    /// get_or_spawn 以手工构造的槽直接驱动，确定性注入锁序交错）。
    async fn call_locked_slot(
        &self,
        guard: &mut AgentSlot,
        agent_id: &str,
        exec_root: &std::path::Path,
        tool: &str,
        call_id: &str,
        request_line: &str,
        call_timeout_secs: u64,
    ) -> Result<String, SupervisorError> {
        // 上一次调用留下的死进程 → 先重建再用（journal replay 使任何未决
        // 重发安全；此处无本调用方的在途副作用）。
        // BUG-20261206-101：session=None 同走此臂——get_or_spawn 交出槽 Arc
        // 与拿到槽锁之间，sleep_agent / remove_and_shutdown（agents.sleep /
        // watchdog idle / evict）可先出 map、拿锁完成 shutdown（session
        // .take()）再放锁；旧 `.expect` 在该交错下 panic 炸调用任务。
        if guard.session.as_mut().is_none_or(|s| !s.is_alive()) {
            tracing::info!(agent_id, "persistent executor dead before call; rebuilding");
            *guard = self
                .spawn_session(agent_id, exec_root)
                .await
                .map_err(|e| SupervisorError::Unavailable(format!("rebuild dead session: {e}")))?;
        }
        // strict 复检：spawn 后 strict/后端态变化（dashboard 运行中改键）
        // 可能让现槽的无隔离形态（stdio）不再满足契约——重建重判。spawn_session
        // 里 strict 预检不满足会 Err → Unavailable → per-call 回落链的 strict
        // 闸诚实拒绝；Boxed/Userland 槽满足 strict，无需重建。
        if self.isolation.strict_required() && guard.isolation == Isolation::Stdio {
            tracing::info!(
                agent_id,
                "strict now required but slot is unisolated (stdio); rebuilding"
            );
            *guard = self
                .spawn_session(agent_id, exec_root)
                .await
                .map_err(|e| SupervisorError::Unavailable(format!("rebuild for strict: {e}")))?;
        }

        let timeout = Duration::from_secs(if call_timeout_secs == 0 {
            FALLBACK_CALL_TIMEOUT_SECS
        } else {
            call_timeout_secs
        });
        match guard
            .session()
            .call_raw(request_line, Some(call_id), timeout)
            .await
        {
            Ok(resp) => {
                guard.last_used = Instant::now();
                let out = Self::map_response(resp);
                if out.is_ok() {
                    // 一次真实往返成功 = 执行体健康：重拉预算复位。
                    self.clear_relaunch_counter(agent_id);
                }
                out
            }
            // 子进程死在调用中途：一次重建 + 原样重发同 call_id。裁决在
            // 子进程两相账：已完成回缓存（at-most-once）；未决只读白名单
            // 重执行；未决有副作用回「结果未知」诚实错误（不盲重试）。
            // 重建失败 = ToolFailed（不回落——调用已发生）。
            Err(TransportError::Eof) => {
                tracing::warn!(
                    agent_id,
                    tool,
                    call_id,
                    "persistent executor died mid-call; rebuilding and resending \
                     (journal replay dedupes completed calls)"
                );
                *guard = self.spawn_session(agent_id, exec_root).await.map_err(|e| {
                    SupervisorError::ToolFailed(format!("rebuild after crash: {e}"))
                })?;
                match guard
                    .session()
                    .call_raw(request_line, Some(call_id), timeout)
                    .await
                {
                    Ok(resp) => {
                        guard.last_used = Instant::now();
                        Self::map_response(resp)
                    }
                    // 重建后的新会话同样可能撞超时（重发的就是那个慢工具）
                    // ——同样判死，不带毒进槽。
                    Err(e) => Err(guard.fail_poisoned(agent_id, tool, call_id, e).await),
                }
            }
            // 活着但没回话（Timeout）/ 线损坏（Io/Protocol）：报错不重试
            // （重试 = 副作用重复），且判死会话（fail_poisoned——迟到响应
            // 会错位整条流，会话不可复用）由下次调用的死进程重建接手。
            Err(e) => Err(guard.fail_poisoned(agent_id, tool, call_id, e).await),
        }
    }

    /// sleep（⑤）：进程优雅退出，状态全在 home 落盘（home 即状态）。
    /// 返回 false = 槽本来就不在。
    pub async fn sleep_agent(&self, agent_id: &str) -> bool {
        let slot = {
            self.slots
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(agent_id)
        };
        let Some(slot) = slot else {
            return false;
        };
        let mut guard = slot.lock().await;
        tracing::info!(
            agent_id,
            "persistent executor sleeping (state lives in home)"
        );
        guard.shutdown(SHUTDOWN_GRACE).await;
        true
    }

    /// wake（⑤）：只 spawn 不调用（journal/ home 从盘上回载即状态）。
    /// `exec_root` 语义同 [`Self::execute`]。
    pub async fn wake_agent(
        &self,
        agent_id: &str,
        exec_root: &std::path::Path,
    ) -> Result<(), SupervisorError> {
        let settings = self
            .persistent_settings()
            .ok_or_else(|| SupervisorError::Unavailable("persistent disabled in config".into()))?;
        self.get_or_spawn(agent_id, exec_root, &settings)
            .await
            .map(|_| ())?;
        // 显式 wake = 操作员在场：重拉预算复位。
        self.clear_relaunch_counter(agent_id);
        Ok(())
    }

    /// 槽位快照（宣告面）。调用中的槽取不到锁 = 活跃，按 alive 计。
    pub fn slot_states(&self) -> Vec<SlotState> {
        let map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        map.iter()
            .map(|(id, slot)| match slot.try_lock() {
                Ok(mut guard) => SlotState {
                    agent_id: id.clone(),
                    alive: guard.session().is_alive(),
                    idle_secs: guard.last_used.elapsed().as_secs(),
                    isolation: Some(guard.isolation),
                },
                Err(_) => SlotState {
                    agent_id: id.clone(),
                    alive: true,
                    idle_secs: 0,
                    isolation: None,
                },
            })
            .collect()
    }

    /// 启动看护循环：死槽清理 + idle 自动睡眠（[`ExecutorPersistentConfig:
    /// idle_shutdown_secs`]，0=关）。持弱引用：supervisor 全体 drop 后循环
    /// 自行退出。
    pub fn start_watchdog(self: &std::sync::Arc<Self>) -> tokio::task::JoinHandle<()> {
        let this = std::sync::Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(15));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let Some(sup) = this.upgrade() else { break };
                sup.watchdog_tick().await;
            }
        })
    }

    async fn watchdog_tick(&self) {
        let settings = self.persistent_settings();
        let mut dead = Vec::new();
        let mut idle = Vec::new();
        {
            let map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            for (id, slot) in map.iter() {
                // try_lock：拿不到 = 调用中 = 视为活跃，本 tick 跳过。
                let Ok(mut guard) = slot.try_lock() else {
                    continue;
                };
                if !guard.session().is_alive() {
                    // 崩溃自动重拉要 exec_root（槽清走后记录随槽消失，
                    // 先抄出来）。
                    dead.push((id.clone(), guard.exec_root.clone()));
                } else if let Some(s) = settings.as_ref()
                    && s.idle_shutdown_secs > 0
                    && guard.last_used.elapsed() >= Duration::from_secs(s.idle_shutdown_secs)
                {
                    idle.push(id.clone());
                }
            }
        }
        for (id, exec_root) in dead {
            self.remove_and_shutdown(&id, "crashed").await;
            self.auto_relaunch(&id, &exec_root).await;
        }
        for id in idle {
            self.remove_and_shutdown(&id, "idle").await;
        }
    }

    /// 崩溃槽自动重拉（槽位看护）：watchdog 清走死槽后按同一 exec_root
    /// 重新 spawn（home 即状态——journal/浏览器 profile 从盘上回载）。连续
    /// 失败超 [`MAX_AUTO_RELAUNCH`] 熔断停手（等下一次显式调用复位预算）；
    /// 常驻档已关（运行中改键/配置损坏）不拉——槽位就此回收，节点宣告态
    /// 随 roster_state 自然降级。idle 睡眠不走这里（那是有意的停）。
    async fn auto_relaunch(&self, agent_id: &str, exec_root: &std::path::Path) {
        // 注册表已删除的 agent 不重拉（注册删除联动——否则 watchdog
        // 会让孤儿进程在删除后复活）。放回 = 重新注册后走显式 wake。
        if !self.registered(agent_id) {
            tracing::info!(
                agent_id,
                "agent removed from registry; crashed slot not relaunched"
            );
            return;
        }
        let Some(settings) = self.persistent_settings() else {
            tracing::info!(agent_id, "persistent disabled; crashed slot not relaunched");
            return;
        };
        // 预算闸在计数之前：没真正尝试就不记账（计数 = 实际重拉次数）。
        let attempts = {
            let mut map = self
                .respawn_attempts
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let prev = map.get(agent_id).copied().unwrap_or(0);
            if prev >= MAX_AUTO_RELAUNCH {
                None
            } else {
                let n = prev + 1;
                map.insert(agent_id.to_string(), n);
                Some(n)
            }
        };
        let Some(attempts) = attempts else {
            tracing::warn!(
                agent_id,
                "persistent executor auto-relaunch budget exhausted; \
                 waiting for an explicit execute/wake to retry"
            );
            return;
        };
        match self.get_or_spawn(agent_id, exec_root, &settings).await {
            Ok(_) => {
                tracing::info!(agent_id, attempts, "persistent executor auto-relaunched")
            }
            Err(e) => tracing::warn!(
                agent_id,
                attempts,
                error = %e,
                "persistent executor auto-relaunch failed"
            ),
        }
    }

    /// 重拉预算复位（execute 成功往返 / 显式 wake——证明执行体健康）。
    /// 不能挂到 `get_or_spawn` 上：auto_relaunch 自己也走它，挂那儿
    /// crash-loop 永远熔断不了。
    fn clear_relaunch_counter(&self, agent_id: &str) {
        self.respawn_attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(agent_id);
    }

    /// 测试观测面：当前重拉计数（熔断断言用）。cfg 与唯一消费方
    /// tests.rs（批 0 编译裁剪同闸）对齐——消费方缺席时观测面同步缺席。
    #[cfg(all(test, feature = "security", feature = "compliance"))]
    fn respawn_attempt_count(&self, agent_id: &str) -> u32 {
        self.respawn_attempts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(agent_id)
            .copied()
            .unwrap_or(0)
    }

    async fn remove_and_shutdown(&self, agent_id: &str, reason: &str) {
        let slot = {
            self.slots
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(agent_id)
        };
        let Some(slot) = slot else { return };
        let mut guard = slot.lock().await;
        tracing::info!(
            agent_id,
            reason,
            age_secs = guard.spawned_at.elapsed().as_secs(),
            idle_secs = guard.last_used.elapsed().as_secs(),
            "persistent executor shutting down"
        );
        guard.shutdown(SHUTDOWN_GRACE).await;
    }

    /// 取槽或 spawn 新槽（容量闸：满员 = Unavailable，并发插入在 map 锁内
    /// 复核防超卖；输掉的竞态 spawn 会被优雅关停）。：删除在途旗标两处
    /// 复核（早退查询处 + 插入处，均在 map 锁内）——删除编排窗口内一律
    /// Unavailable（「agent is being removed」），不给删除等待期造出 evict
    /// 覆盖不到的替代槽。：插入点再对**代次**与**在册**复核——spawn 是
    /// 长 await，早退检查后删除完整走完（begin→end、旗标已清、map 已空）
    /// 的 ABA 窗口由代次变化与注册表在册双保险封死。
    async fn get_or_spawn(
        &self,
        agent_id: &str,
        exec_root: &std::path::Path,
        settings: &ExecutorPersistentConfig,
    ) -> Result<std::sync::Arc<tokio::sync::Mutex<AgentSlot>>, SupervisorError> {
        let (existing, gen0) = {
            let map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            if self.is_evicting(agent_id) {
                // 删除在途 = 生命周期拒绝（不落 Unavailable，禁宿主回落）。
                return Err(SupervisorError::LifecycleRejected(
                    "agent is being removed".into(),
                ));
            }
            let gen0 = self.generation(agent_id);
            (map.get(agent_id).cloned(), gen0)
        };
        if let Some(s) = existing {
            return Ok(s);
        }
        let fresh = self
            .spawn_session(agent_id, exec_root)
            .await
            .map_err(|e| SupervisorError::Unavailable(format!("spawn: {e}")))?;
        let arc = std::sync::Arc::new(tokio::sync::Mutex::new(fresh));
        #[cfg(test)]
        {
            let barrier = self.review_spawn_barrier.lock().unwrap().clone();
            if let Some(barrier) = barrier {
                barrier.0.notify_one();
                barrier.1.notified().await;
            }
        }
        let arc_ref = arc.clone();
        let winner = {
            let mut map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            if self.is_evicting(agent_id) || self.generation(agent_id) != gen0 {
                // 插入复核——spawn 期间删除编排开始了；或删除编排已
                // 完整走完（代次已变、旗标已清）。刚 spawn 的会话优雅关停防
                // 孤儿进程（镜像下方输者路径），再诚实拒绝。：生命周期
                // 拒绝（不落 Unavailable，禁宿主回落）。
                drop(map);
                let mut g = arc_ref.lock().await;
                g.shutdown(Duration::from_secs(2)).await;
                return Err(SupervisorError::LifecycleRejected(
                    "agent is being removed".into(),
                ));
            }
            if !self.registered(agent_id) {
                // 注册表在册复核（独立第二保险）——记录已删而代次路径
                // 因任何原因漏接时兜底；语义 = 「记录仍在册」（生产接线
                // `store.get(id).is_some()`）。：生命周期拒绝（禁宿主回落
                // ——已删身份的工具不得在宿主照常执行）。
                drop(map);
                let mut g = arc_ref.lock().await;
                g.shutdown(Duration::from_secs(2)).await;
                return Err(SupervisorError::LifecycleRejected(
                    "agent record no longer present".into(),
                ));
            }
            if let Some(s) = map.get(agent_id) {
                s.clone()
            } else if map.len() >= settings.max_slots as usize {
                return Err(SupervisorError::Unavailable(format!(
                    "persistent slots full ({})",
                    settings.max_slots
                )));
            } else {
                map.insert(agent_id.to_string(), arc.clone());
                arc
            }
        };
        if !std::sync::Arc::ptr_eq(&winner, &arc_ref) {
            // 输掉插入竞态：自己刚 spawn 的会话没人引用，优雅关停防孤儿进程。
            let mut g = arc_ref.lock().await;
            g.shutdown(Duration::from_secs(2)).await;
        }
        Ok(winner)
    }

    /// spawn 一个 persistent executor 子进程（隔离纪律见模块文档）。
    /// `exec_root` 写进子进程 `NEMESISBOT_EXECUTOR_WORKSPACE`（工具 cwd 锚，
    /// 双根拆分）；agent home 照旧从 agent_id 派生（HOME 重定向根）。
    ///
    /// 隔离契约（判读本侧结构 [`ExecutorIsolationPolicy`]——与 per-call
    /// 通道**同语义两实现**：同键同缺省同就绪探针，非共享代码，见
    /// exec_world.rs 模块文档）：
    /// - strict 预检平台无关先行：`executor.strict` 请求在场而后端当前不可用
    ///   → `Err`（上游映射 Unavailable → per-call 回落链的 strict 闸诚实拒绝，
    ///   绝不以无隔离形态执行——不能退回裸 stdio）；
    /// - Windows 只在 `executor.sandbox` 请求在场时才试盒（sandbox=false 不再
    ///   被擅自塞盒——与 per-call 行为一致）；引擎未就绪且非 strict 维持 stdio
    ///   兼容回退（⑥），实际形态记进槽位 `isolation` 供复检与观测。
    async fn spawn_session(
        &self,
        agent_id: &str,
        exec_root: &std::path::Path,
    ) -> Result<AgentSlot, String> {
        let home = self.agent_home(agent_id);
        let policy = &self.isolation;
        // backend="mxc"（2026-11-14）：常驻执行体暂不支持 MXC 后端——本处
        // fail-closed 拒绝，上层映射 Unavailable → per-call 回落（per-call
        // 通道全量覆盖 MXC）。不静默改道 Sandboxie/裸跑（用户显式选了 mxc，
        // 旁路 = 撒谎）。⚠ 仅 sandbox-mxc 编译态生效：feature 裁剪构建里
        // per-call 已诚实回落 native（exec_world 装配层 backend_mxc=false），
        // 本闸若仍拒则拒绝理由不真（per-call 并未覆盖 MXC）且白丢常驻容量
        // （审查二轮发现）——裁剪态放行原生常驻，与 per-call 同语义。
        #[cfg(feature = "sandbox-mxc")]
        if policy.backend_is_mxc() {
            return Err(
                "persistent executor does not support executor.backend=\"mxc\" \
                 (the per-call path covers MXC fully; persistent slots are \
                 unavailable under MXC)"
                    .to_string(),
            );
        }
        // strict 预检（fail-closed 面）：sandbox feature 裁剪的构建里
        // `strict_backend_ready` 恒 false → strict 恒拒（与 per-call
        // feature-off 闸「严格时无后端即拒」一致）。
        // BUG-20261230-009：预检含 config 现读（阻塞 IO）与真实子进程探针
        // （bwrap availability 墙钟上限 5s），async 上下文经 spawn_blocking
        // 移出 tokio worker（BUG-20261205-064 同纪律）；谓词保持原方向——
        // 仅「strict 请求在场 **且** 后端不可用」才拒（非 strict 恒放行）。
        let strict_blocked = {
            let precheck_policy = policy.clone();
            let precheck_home = self.home.clone();
            tokio::task::spawn_blocking(move || {
                precheck_policy.strict_required()
                    && !precheck_policy.strict_backend_ready(&precheck_home)
            })
            .await
            .map_err(|err| format!("strict 就绪预检任务失败: {err}"))?
        };
        if strict_blocked {
            return Err(
                "strict mode (fail-closed): executor.strict is set but no isolation \
                 backend is currently available (Sandboxie engine not ready / userland \
                 backend missing / 'sandbox' feature trimmed) — refusing to spawn an \
                 unisolated persistent executor"
                    .to_string(),
            );
        }
        #[cfg(all(feature = "sandbox", windows))]
        if policy.sandbox_requested() {
            match self
                .try_spawn_boxed_session(agent_id, exec_root, &home)
                .await?
            {
                Some(session) => {
                    let now = Instant::now();
                    return Ok(AgentSlot {
                        session: Some(session),
                        spawned_at: now,
                        last_used: now,
                        exec_root: exec_root.to_path_buf(),
                        isolation: Isolation::Boxed,
                    });
                }
                None => {
                    tracing::info!(
                        agent_id,
                        "sandboxie engine not ready; persistent executor falling back to stdio"
                    );
                }
            }
        }
        // 浏览器身份目录在真盘预建（与盒路径同纪律：目录在场，Chromium
        // 首写不依赖 mkdir 语义）。
        std::fs::create_dir_all(home.join("browser-profile"))
            .map_err(|e| format!("create agent browser-profile dir: {e}"))?;
        let mut cmd = tokio::process::Command::new(&self.exe_path);
        cmd.env_clear();
        cmd.envs(filter_env_allowlist(env_vars_lossy()));
        cmd.envs(home_redirect_env_pairs(&home));
        let (knowledge_path, knowledge_roots) =
            knowledge_executor_env_parts(&self.workspace, exec_root, agent_id);
        cmd.envs(base_executor_env(
            &self.config_path,
            exec_root,
            &home,
            agent_id,
            knowledge_path.as_deref(),
            &knowledge_roots,
        )?);
        // PLAN Linux 项：`executor.sandbox=true` 时挂标记——子进程
        // exec_worker 启动自装 landlock/bwrap（与 per-call 非 Windows 臂同源
        // 语义，stdio 传输不变）。Windows 的盒臂在上面处理隔离；引擎未就绪
        // 退化 stdio 不挂标记（ACL 档的 persistent 接入是后续项）。
        #[cfg(not(windows))]
        let isolation = if self.executor_sandbox_requested() {
            cmd.env("NEMESISBOT_EXECUTOR_SANDBOX", "1");
            Isolation::Userland
        } else {
            Isolation::Stdio
        };
        #[cfg(windows)]
        let isolation = Isolation::Stdio;
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        // 异常路径兜底：supervisor 在测试 panic / 进程拆除中整体 drop 时，
        // 槽位 session 随之 drop——kill_on_drop 保证不留活孤儿执行体（占
        // 工作区文件锁、干扰后续测试）。有序路径显式 shutdown（EOF→超时
        // kill）后 Child 已退出，此开关不生效，无副作用。
        cmd.kill_on_drop(true);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("spawn persistent executor (agent={agent_id}): {e}"))?;
        let session = PersistentExecutorSession::from_stdio_child(child)
            .map_err(|e| format!("wire persistent executor stdio (agent={agent_id}): {e}"))?;
        let now = Instant::now();
        Ok(AgentSlot {
            session: Some(session),
            spawned_at: now,
            last_used: now,
            exec_root: exec_root.to_path_buf(),
            isolation,
        })
    }

    /// executor.allow_network 现读（盒段 `AllowNetworkAccess=y|n` 的来源；
    /// 与 typed config 的 `#[serde(default)]` 同缺省 false）。
    #[cfg(all(feature = "sandbox", windows))]
    fn executor_allow_network(&self) -> bool {
        self.isolation.allow_network()
    }

    /// executor.sandbox 现读（非 Windows persistent stdio 臂是否挂
    /// `NEMESISBOT_EXECUTOR_SANDBOX` 标记——子进程 exec_worker 启动时自装
    /// landlock/bwrap，与 per-call 同源语义；缺键/缺段/文件缺失 =
    /// false，与 `ExecutorSeparationConfig` 的 serde default 一致）。
    #[cfg(not(windows))]
    fn executor_sandbox_requested(&self) -> bool {
        self.isolation.sandbox_requested()
    }

    /// ②：Sandboxie 就绪时把常驻执行体 spawn 进 per-agent 盒
    /// （`NemesisAgent_<agent_id>`，经 Start.exe wrap，stdio 换具名管道——
    /// Start.exe 不转发 stdio，与 per-call 盒路径同约束）。
    ///
    /// - `Ok(None)` = 引擎未就绪（未安装 / 未启动 / 非本方安装）→ 调用方
    ///   退化 stdio 路径（⑥）；
    /// - `Err` = 引擎在但 spawn 链路失败（真盒起不来是硬故障——显式上抛，
    ///   不静默无盒：操作员明确装了 Sandboxie，静默降级违反预期）。
    #[cfg(all(feature = "sandbox", windows))]
    async fn try_spawn_boxed_session(
        &self,
        agent_id: &str,
        exec_root: &std::path::Path,
        home: &std::path::Path,
    ) -> Result<Option<PersistentExecutorSession>, String> {
        use nemesis_agent::executor_transport::StderrTail;
        use nemesis_agent::executor_transport::split_duplex;

        let paths = nemesis_sandbox::SandboxPaths::new(&self.home);
        if !paths.engine_ready() {
            return Ok(None);
        }
        let box_name = nemesis_sandbox::ini::agent_box_name(agent_id);
        let box_root = paths.base_dir.join("box").join(&box_name);

        // 知识库形态判别（第四轮横扫 2026-11-27 上移到 upsert 之前）：双根
        // 同时喂两处——盒段写穿透（OpenFilePath，镜像写是「写盘即生效」
        // 承诺本体，困盒即静默丢失且 pending/commit 救不回）+ env 透传
        // （子进程重定向）。
        let (knowledge_path, knowledge_roots) =
            knowledge_executor_env_parts(&self.workspace, exec_root, agent_id);

        // 盒内基础设施目录先在真盘建好（journal / 浏览器 profile 走
        // OpenFilePath 写穿透；目录在场消除首写 mkdir 的虚拟化歧义）。
        // 知识库双根不预建目录（OpenFilePath 是前缀规则不查存在性，镜像
        // 目录按需落真盘；预建会对用户盘产生声明即创建的副作用）。
        std::fs::create_dir_all(home.join(".runtime"))
            .map_err(|e| format!("create agent runtime dir: {e}"))?;
        std::fs::create_dir_all(home.join("browser-profile"))
            .map_err(|e| format!("create agent browser-profile dir: {e}"))?;

        // 盒段 upsert（每次 spawn 幂等——install/start 的整文件重写可能
        // 抹掉过 agent 盒段，spawn 侧自愈）。磁盘 RMW 放 blocking 线程。
        let ini_path = paths.ini_path.clone();
        let box_root_c = box_root.clone();
        let home_c = home.to_path_buf();
        let agent_id_c = agent_id.to_string();
        let allow_network = self.executor_allow_network();
        let knowledge_roots_c = knowledge_roots.clone();
        tokio::task::spawn_blocking(move || {
            nemesis_sandbox::ini::upsert_agent_box_section(
                &ini_path,
                &agent_id_c,
                &box_root_c,
                &home_c,
                allow_network,
                &knowledge_roots_c,
            )
        })
        .await
        .map_err(|e| format!("agent box ini upsert join: {e}"))?
        .map_err(|e| format!("agent box ini upsert: {e}"))?;

        // 管道 server 先于 spawn（first_pipe_instance——子进程连接前必须
        // 已建好，与 per-call 管线路径同序列）。
        let pipe = nemesis_agent::executor_pipe::agent_pipe_name(
            agent_id,
            &nemesis_agent::executor_pipe::unique_pipe_id(),
        );
        let server = nemesis_agent::executor_pipe::create_server(&pipe)
            .map_err(|e| format!("create agent executor pipe: {e}"))?;

        let mut cmd = tokio::process::Command::new(paths.start_exe());
        cmd.arg(format!("/box:{box_name}"));
        // /hide_window → Start.exe 传 SW_HIDE 给盒内子进程（防黑窗闪现，
        // 与 per-call build_command 同款）。
        cmd.arg("/hide_window");
        cmd.arg(&self.exe_path);
        cmd.env_clear();
        cmd.envs(filter_env_allowlist(env_vars_lossy()));
        cmd.envs(home_redirect_env_pairs(home));
        cmd.envs(base_executor_env(
            &self.config_path,
            exec_root,
            home,
            agent_id,
            knowledge_path.as_deref(),
            &knowledge_roots,
        )?);
        cmd.env("NEMESISBOT_EXECUTOR_PIPE", &pipe);
        // 台账标签证据化：真盒才标 sandboxie 后端名（与 per-call 管线路径
        // 同纪律——无盒 PIPE 传输不冒标）。
        cmd.env("NEMESISBOT_SANDBOX_BACKEND", "sandboxie");
        cmd.stdin(std::process::Stdio::null());
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::piped());
        // 同上：异常 drop 兜底杀盒内执行体（有序路径显式 shutdown 不受影响）。
        cmd.kill_on_drop(true);
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd.spawn().map_err(|e| {
            format!("spawn boxed persistent executor (agent={agent_id}, box={box_name}): {e}")
        })?;
        let stderr = StderrTail::spawn(child.stderr.take());

        // 等盒内子进程连上来（子进程要过 Start.exe + 盒启动，30s 与
        // per-call 管线路径同预算）；失败杀掉子进程不留孤儿。
        match tokio::time::timeout(Duration::from_secs(30), server.connect()).await {
            Err(_) => {
                let _ = child.start_kill();
                Err(format!(
                    "boxed persistent executor did not connect to pipe within 30s \
                     (agent={agent_id}, box={box_name})"
                ))
            }
            Ok(Err(e)) => {
                let _ = child.start_kill();
                Err(format!("agent executor pipe connect failed: {e}"))
            }
            Ok(Ok(())) => {
                let (read, write) = split_duplex(server);
                Ok(Some(PersistentExecutorSession::from_pipe_parts(
                    child, stderr, read, write,
                )))
            }
        }
    }

    fn map_response(resp: ExecutorResponseWire) -> Result<String, SupervisorError> {
        if resp.ok {
            Ok(resp.result)
        } else if resp.error.is_empty() {
            Err(SupervisorError::ToolFailed(
                "executor returned an error".into(),
            ))
        } else {
            Err(SupervisorError::ToolFailed(resp.error))
        }
    }

    /// 测试观测面：槽内子进程 pid（无槽 = None）。消费者全在
    /// `#[cfg(windows)]` 真子进程测试组——Linux 测试编译面无引用，随
    /// windows+test 门裁剪（CI Linux clippy -D warnings dead_code）。
    #[cfg(all(test, windows))]
    pub async fn slot_pid(&self, agent_id: &str) -> Option<u32> {
        let slot = {
            let map = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            map.get(agent_id).cloned()
        }?;
        let mut guard = slot.lock().await;
        guard.session().child.id()
    }
}

// ---------------------------------------------------------------------------
// 依赖倒置桥：supervisor 实现 agent crate 侧的 PersistentExecutor trait
// （nemesis-agent 不依赖 nemesisbot——trait 在 agent 侧定义，bot 侧实现；
// RemoteExecutorTool 经 Arc<dyn PersistentExecutor> 调进来）。分型转译是
// 纯映射：Unavailable 保持（回落判据），LifecycleRejected 保持（身份
// 已终结，工具侧终止本次调用），ToolFailed 保持（绝不回落）。
// ---------------------------------------------------------------------------

#[async_trait::async_trait]
impl nemesis_agent::remote_executor_tool::PersistentExecutor for AgentRuntimeSupervisor {
    async fn execute_persistent(
        &self,
        agent_id: &str,
        exec_root: &std::path::Path,
        tool: &str,
        args: &str,
        context: &RequestContext,
    ) -> Result<String, nemesis_agent::remote_executor_tool::PersistentCallError> {
        use nemesis_agent::remote_executor_tool::PersistentCallError;
        self.execute(agent_id, exec_root, tool, args, context)
            .await
            .map_err(|e| match e {
                // process 常驻执行体与宿主同文件视图——Unavailable 时宿主
                // 回落安全，host_fallback=true。
                SupervisorError::Unavailable(m) => PersistentCallError::Unavailable {
                    message: m,
                    host_fallback: true,
                },
                // （三轮复评）：删除/注销/代次失效拒绝——身份已
                // 终结，宿主回落 = 已删身份的工具照常执行（探针实证）。转译
                // LifecycleRejected，工具侧终止本次调用。
                SupervisorError::LifecycleRejected(m) => PersistentCallError::LifecycleRejected(m),
                SupervisorError::ToolFailed(m) => PersistentCallError::ToolFailed(m),
            })
    }
}

#[cfg(all(test, feature = "security", feature = "compliance"))]
mod tests;
