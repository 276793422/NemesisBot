//! 统一执行世界 —— gateway / CLI 共用的 executor 通道装配 + workflow
//! 引擎的 [`ExecutionWorld`] 桥。
//!
//! 背景（为什么存在）：2026-07-17 的「script 走 exec 路径」改造把 gateway 的
//! workflow script 节点接到了 agent 工具注册表（经 AgentToolAdapter →
//! RemoteExecutorTool → executor 子进程 / Sandboxie 盒），但仍有三类执行不经过
//! 任何执行环境抽象：
//!
//! 1. **CLI `nemesisbot workflow run`** 曾用裸 `WorkflowEngine::new()`，script
//!    节点落到 `ScriptNodeExecutor::new()` 的裸 `Command::new` —— 生产可达的
//!    沙盒逃逸路径（executor.sandbox=true 也拦不住）。（2026-10-20 起 CLI 与
//!    agent 工厂换 `new_arc`，sub_workflow 节点不再是 stub；script 节点的
//!    隔离由本模块 world 装配承接，与构造器无关。）
//! 2. **引擎自身 IO**（persist_workflow / persist_execution / delete）直接写
//!    磁盘，workflow_name 不清洗时存在路径穿越面。
//! 3. 各装配点（agent / workflow / 未来的 tool-plugin）各写一套 spawn 语义。
//!
//! 本模块提供两个出口：
//! - [`build_executor_channel_with_extra_roots`]：从 agent_factory 抽出的**单一真相源**装配函数
//!   （live ConfigStore probe + Sandboxie 就绪检查 + 优雅降级），gateway 的
//!   agent 工具层与 workflow 引擎共用同一套就绪/probe 逻辑（各自持有独立的
//!   `ExecutorChannel` 实例——它只是无状态配置持有器，per-call spawn，共享无益）。
//! - [`build_workflow_world`]（`sandbox` feature 门控）：把通道包成
//!   [`ExecutorWorld`]（实现 `nemesis_sandbox::exec_world::ExecutionWorld`），
//!   交给 `WorkflowEngine::set_execution_world`：
//!   - **Tool 车道**（`supports_tool_calls() = true`）：无工具注册表的装配
//!     （CLI）经 `spawn_and_call("run_script", …)` 走 executor 子进程/盒——
//!     与 agent `exec` 同一开关链；
//!   - **Spawn 车道**：per-node `sandbox: false` 显式 opt-out 的受守卫直跑
//!     （cwd 根 + env 清洗 + CREATE_NO_WINDOW + 超时，见
//!     `nemesis_sandbox::exec_world::guarded_direct_spawn`）；
//!   - **writable_roots**：引擎控制面写盘守卫（persist/delete 拒绝根外写）。
//!
//! 诚实边界：
//! - `sandbox` feature 编译期裁掉时本模块的 world 部分（含 CLI 的沙盒路由）
//!   一并裁掉——gateway 的 script 节点仍经注册表车道走 ExecutorChannel
//!   （Layer 1 不依赖本模块），但 CLI 裸引擎回退裸 spawn（与裁剪前行为一致，
//!   IoT/minimal 构建本就不装 Sandboxie）。（Linux 用户态沙盒）落地时
//!   把 SandboxBackend 挂进 nemesis-sandbox 后可解除此门控。
//! - Tool 车道的 `RequestContext` 是合成的静态标识（channel=workflow），
//!   不承载会话语义——executor 子进程只把它用于日志/安全层上下文。
//! - spawn 语义（`SpawnSemantics`）是**描述轴**：描述当前装配，不驱动分支；
//!   分支由每次调用时 live probe 决定（见 ExecutorChannel::spawn_and_call）。

use std::path::Path;
use std::sync::Arc;

use nemesis_config::ConfigHandle;

/// #32 可验证执行体凭据（2026-12-05，feature=security 门控）：凭据签发钩子
/// 构造——每次 spawn 现签短效 token（workspace 指纹绑定 + jti 单调），token
/// 与验证公钥经 issuer 返回的 env 对清单进子进程 env。签名钥 =
/// `nemesis_security::executor_credential::process_signing_key()`（进程级
/// 临时钥，per-call 本文件两构造点与 persistent `agents/runtime.rs` 装配
/// 共用同一钥；进程重启即换钥，旧凭据自然失效）。装配期打一条 info 日志
/// （钥/工作区**指纹**——不带任何密钥材料）。ttl=0 已在装配入口钳回缺省，
/// 本函数假定 >0。
#[cfg(all(feature = "security", feature = "compliance"))]
fn build_executor_credential_issuer(
    workspace_dir: &Path,
    ttl_secs: u64,
) -> nemesis_agent::CredentialIssuer {
    use nemesis_security::executor_credential as ec;
    let key_fp_full = nemesis_security::signature::compute_fingerprint(&ec::public_key_b64(
        ec::process_signing_key(),
    ));
    let key_fp16 = &key_fp_full[..16];
    let ws_fp = ec::workspace_fingerprint(workspace_dir);
    tracing::info!(
        key_fp = %key_fp16,
        workspace_fp = ?ws_fp,
        ttl_secs,
        "[Executor] 可验证凭据签发就绪（Ed25519，进程内临时钥；spawn 时刻 \
         验签 + workspace 绑定，验证失败 fail-closed）"
    );
    let workspace = workspace_dir.to_path_buf();
    Arc::new(move || {
        let signing = ec::process_signing_key();
        let token = ec::issue(signing, &workspace, ttl_secs)?;
        let pubkey = ec::public_key_b64(signing);
        Ok(vec![
            (ec::ENV_TOKEN.to_string(), token),
            (ec::ENV_PUBKEY.to_string(), pubkey),
        ])
    })
}

/// （三方复评）：**常驻执行体侧**的隔离策略判读（supervisor
/// spawn/execute 决策消费；三轮复查修正措辞——per-call 通道
/// **不消费本结构**，见下「与 per-call 侧的关系」）。
///
/// 背景：常驻路由（`agents/runtime.rs`）此前不读 `executor.strict`/`executor.
/// sandbox`——Windows 无条件先试盒（`sandbox=false` 也被塞盒）、引擎缺位静默
/// 退化 stdio，与 per-call 通道的 strict fail-closed 闸契约不一致。
///
/// 与 per-call 侧的关系（诚实注记，防误读）：per-call 通道
/// （[`build_executor_channel_with_extra_roots`]）保留既有 ConfigHandle 闭包闸——它必须校验
/// **构造期**是否挂上 Start.exe（通道态，本结构表达不了），故两侧是**同语义
/// 两实现**而非共享代码：同键（sandbox/strict/allow_network）、同缺省（键
/// 缺失 = false）、同就绪三元组（`SandboxPaths::engine_ready` 统一定义）。
/// 配置真相源只有一个（config.json）；判读语义的一致性靠本对齐纪律维持，
/// 不靠代码共享。
///
/// 纪律与 supervisor 的 `persistent_settings`/allow_network/sandbox 现读一致：
/// **磁盘是唯一依据**（config.json raw JSON 现读，缺段/缺键/文件缺失/解析
/// 失败 = false，与 `ExecutorSeparationConfig` 的 serde default 同缺省），不持
/// ConfigHandle——判读随磁盘改动即时生效，无快照表。就绪性不缓存：
/// [`Self::strict_backend_ready`] 每次实测（引擎/后端就绪是机器态，缓存会撒谎）。
#[derive(Clone)]
pub struct ExecutorIsolationPolicy {
    config_path: std::path::PathBuf,
}

impl ExecutorIsolationPolicy {
    pub fn new(config_path: std::path::PathBuf) -> Self {
        Self { config_path }
    }

    /// config.json 现读一个 `executor.<key>` 布尔键。
    fn read_bool(&self, key: &str) -> bool {
        nemesis_utils::fsutil::read_config_string(&self.config_path)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| v.get("executor")?.get(key)?.as_bool())
            .unwrap_or(false)
    }

    /// `executor.sandbox` 现读。
    pub fn sandbox_requested(&self) -> bool {
        self.read_bool("sandbox")
    }

    /// `executor.backend == "mxc"` 现读（2026-11-14 MXC 护栏后端）。persistent
    /// 常驻执行体暂不支持 MXC 后端（per-call 通道全量覆盖 MXC）——runtime
    /// 的 spawn_session 据此 fail-closed 拒绝常驻槽（上层回落 per-call，不
    /// 静默改道 Sandboxie/裸跑）。
    #[cfg_attr(not(feature = "sandbox-mxc"), allow(dead_code))]
    pub fn backend_is_mxc(&self) -> bool {
        nemesis_utils::fsutil::read_config_string(&self.config_path)
            .ok()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
            .and_then(|v| {
                v.get("executor")?
                    .get("backend")?
                    .as_str()
                    .map(|s| s == "mxc")
            })
            .unwrap_or(false)
    }

    /// `executor.strict` 现读。
    pub fn strict_required(&self) -> bool {
        self.read_bool("strict")
    }

    /// `executor.allow_network` 现读（盒段 `AllowNetworkAccess` 来源 + 非
    /// Windows 用户态后端选型输入）。
    pub fn allow_network(&self) -> bool {
        self.read_bool("allow_network")
    }

    /// strict 所要求的沙盒后端**当前**是否真的可用（fail-closed 面的能力实测，
    /// 与 per-call strict 闸同源语义）：
    /// - Windows + sandbox feature：Sandboxie 引擎就绪三元组（Start.exe 在场
    ///   + SbieSvc Running + 引擎归属）；
    /// - 非 Windows + sandbox feature：用户态后端存在性（`detect_backend`，
    ///   选型按 `executor.allow_network` 现读）；
    /// - sandbox feature 裁剪：恒 false（本构建不可能有沙盒——strict 恒拒）。
    pub fn strict_backend_ready(&self, home: &Path) -> bool {
        #[cfg(feature = "sandbox")]
        {
            #[cfg(windows)]
            {
                nemesis_sandbox::SandboxPaths::new(home).engine_ready()
            }
            #[cfg(not(windows))]
            {
                // Linux/macOS 用户态后端（landlock/bwrap/Seatbelt）按能力
                // 探测，不消费 home——参数仅为 Windows 盒臂（SandboxPaths）
                // 存在，此臂显式弃用（CI Linux clippy 门禁）。
                let _ = home;
                nemesis_sandbox::backend::detect_backend(self.allow_network()).is_some()
            }
        }
        #[cfg(not(feature = "sandbox"))]
        {
            let _ = home;
            false
        }
    }
}

/// 构建 executor 分离通道（统一定义，**单一构造路径**——gateway agent 层、
/// selfbuilt 臂与 workflow 引擎共用本函数）。
///
/// 返回 `Ok(None)` = `executor.enabled = false`（Layer 0：无通道）。
/// 就绪语义与优雅降级和 agent 工具层完全一致：
/// - `sandbox` feature + Sandboxie 就绪（Start.exe 存在 + SbieSvc Running +
///   engine_owned）→ 通道带 `start_exe`（Layer 2 盒）；未就绪 → stdio（Layer 1）
///   + warn，不崩（gateway 不被 SbieSvc 状态绑架）。
/// - `executor.sandbox` 的实时翻转由注入的 probe 闭包承担（每次工具调用读
///   ConfigStore，不重启进程生效）。
///
/// 严格模式（`executor.strict`，默认 false=现状字节不变）：通道在所有
/// 分支都挂 [`nemesis_agent::StrictGate`]——闸门 live 读 strict，false 秒过；
/// true 时对"要求沙盒"的调用做就绪性复检，不过则**拒绝执行**（fail-closed，
/// 见 `spawn_and_call`），不再静默降级。按平台：
/// - Windows：Sandboxie 就绪 + 构造时确实挂上了 Start.exe（引擎在 Agent
///   启动后才就绪的窗口里通道没有 start_exe——闸门必须连构造结果一起验，
///   否则会放行一个根本进不了盒的通道；此时提示 `sandbox start` + 重启）；
/// - 非 Windows：用户态后端可用性（`detect_backend`；Partial 算可用，缺口
///   在日志/状态如实标注——严格模式保证「有盒」，不保证「盒无能力缺口」）；
/// - trim 构建（`sandbox` feature 被裁）：本构建不可能有盒 → 严格时恒拒。
///
/// `home` 只在 `sandbox` feature 开启时用于 Sandboxie 就绪检查（trim 构建下
/// 允许未使用）。
///
/// （2026-11-27 第二轮横扫）：删除无 `extra_roots` 的短形态 wrapper——
/// 主臂改传知识库双根后其生产调用面归零，留着即「短形态静默丢围栏根」
/// 的陷阱（正是本轮要消灭的形态）。测试调用点全部迁移到本函数。
///
/// （项目 home 收编）：围栏第二根透传形态。`extra_roots` 写进
/// per-call 子进程 env `NEMESISBOT_EXECUTOR_EXTRA_ROOTS`（`exec_worker` 侧
/// 解析合并进子进程围栏）——exec 分离开关两侧（主进程/子进程）围栏同根，
/// 不传 = 单根旧行为（主 loop/工作流引擎零变化）。项目 loop 传
/// `[<agent_home>]`；**不传 gateway home**（过度放行）。
///
/// `protect_log_tree_child`（BUG-20261126-096 同族镜像）：子进程 boundary
/// 的审计面日志树保护闸——经 env `NEMESISBOT_PROTECT_LOG_TREE` 透传给
/// `exec_worker`（缺省 true=保护，只在 false 时注入 0 值省 env）。主
/// workspace/集群 worker 形态传 true；项目 loop 传 false（项目自身 logs/
/// 是项目内容，agent 开发期写入合法）。
///
/// `knowledge`（天工系统 v1 第三轮横扫，2026-11-27）：知识库句柄——
/// 装配函数从中**单源派生**两件东西：① 配对双根 extend 进子进程围栏
/// （`knowledge_fence_roots`，第二轮横扫的「调用侧手工拼根」形态收敛
/// 到此）；② 配置路径落 `channel.knowledge_config_path`，经 env
/// `NEMESISBOT_EXECUTOR_KNOWLEDGE_CONFIG` 透传，子进程侧四文件工具的
/// 项目视角路径重定向真实发生（此前只透传围栏根、重定向缺席：LLM 发
/// 项目视角路径、围栏放行、工具按字面路径 File not found）。`None` =
/// 集群 worker 臂（v1 不装知识库）= 双根空集 + env 缺席；项目 loop
/// 2026-12-01 项目臂起同 selfbuilt 传镜像 home 句柄，不再是 None 臂。
#[cfg_attr(not(feature = "sandbox"), allow(unused_variables))]
pub fn build_executor_channel_with_extra_roots(
    home: &Path,
    workspace_dir: &Path,
    config_handle: ConfigHandle,
    extra_roots: Vec<std::path::PathBuf>,
    protect_log_tree_child: bool,
    knowledge: Option<&std::sync::Arc<nemesis_agent::knowledge::KnowledgeHandle>>,
    protect_overlay_config_child: Option<std::path::PathBuf>,
    read_extra_roots: Vec<std::path::PathBuf>,
) -> anyhow::Result<Option<Arc<nemesis_agent::ExecutorChannel>>> {
    // #2 安全分级（W2，2026-11-20）：enabled 走 raw resolver（键缺席 →
    // 档位缺省，strict 开）。**不走 ConfigHandle typed 读**：typed
    // `ExecutorSeparationConfig.enabled`（serde default bool）无法区分
    // 「键缺席」与「显式 false」，档位联动会静默失效（resolver 文档有
    // 完整论证）。装配期一次性读盘（dashboard 改盘后下次 loop 重建生效，
    // 与旧行为一致）；读失败（无 config.json 等）= None → Basic 档位表
    // （= 旧缺省 false）。sandbox/strict 探针仍走 ConfigHandle（显式键，
    // 语义不变）。
    let raw = nemesis_utils::fsutil::read_config_string(crate::common::config_path(home))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    // 读失败（无 config.json 等）= None → resolver 按 Basic 档位表（= 旧缺省 false）。
    let enabled = nemesis_config::resolve_executor_enabled(raw.as_ref());
    if !enabled {
        return Ok(None);
    }

    let exe_path = std::env::current_exe()
        .map_err(|err| anyhow::anyhow!("resolve current_exe for executor: {err}"))?;
    let workspace = workspace_dir.to_string_lossy().to_string();

    // 知识库单源派生（第三轮横扫 2026-11-27，见 fn doc `knowledge` 段）：
    // 双根围栏 + 子进程重定向配置路径都从调用方句柄派生。
    let mut extra_roots = extra_roots;
    // 知识库双根单一真相源（第四轮横扫 2026-11-27 建立面；第八轮横扫
    // 2026-11-27 收窄语义）：kb_roots 只喂**围栏** extra_roots——全局盒段
    // upsert 的写穿透清单改用全景 `global_write_through_roots`（单实体
    // 清单在多实体下互抹，见盒臂注释）；围栏保持实体级（全景会把他实体
    // 根放进本实体围栏 = 放行面扩大）。
    let kb_roots = crate::agent_factory::knowledge_fence_roots(knowledge);
    extra_roots.extend(kb_roots.iter().cloned());
    let knowledge_config_path = knowledge.map(|h| h.config_path().to_path_buf());

    // Live sandbox probe: read the ConfigStore on EVERY tool call so toggling
    // executor.sandbox (dashboard stop/start, config edit) takes effect WITHOUT
    // a gateway restart.
    // ⚠ 闭包必须用 clone 出来的句柄（strict/lease/net 四个探针同款）——直接
    // move `config_handle` 本体会让后文的 `.clone()` 全部失效（值已 move，
    // 借用检查拒绝编译）。
    let sandbox_handle = config_handle.clone();
    let strict_handle = config_handle.clone();
    let sandbox_probe: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
        sandbox_handle
            .read()
            .executor
            .as_ref()
            .is_some_and(|ec| ec.sandbox)
    });
    // Live strict probe: the gate re-reads this per call, so flipping
    // executor.strict takes effect on the next tool call — no restart.
    let strict_now: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
        strict_handle
            .read()
            .executor
            .as_ref()
            .is_some_and(|ec| ec.strict)
    });
    // /：租约透传探针——子进程不读用户 config，`agents.lease_enabled`
    // 的装配语义由父进程在 spawn 时经 `NEMESISBOT_LEASE=1` 钉死。live 读与
    // 严格闸门同款（租约实际是装配期字段，重启才变；这里 live 读保持家族
    // 一致，无额外代价）。
    let lease_handle = config_handle.clone();
    let lease_child_now: Arc<dyn Fn() -> bool + Send + Sync> =
        Arc::new(move || lease_handle.read().agents.lease_enabled);

    // BUG 修复：子进程围栏 restrict 镜像——装配期一次读（与
    // 主 loop 边界同点同源：agent_factory 的 WorkspaceBoundary.restrict
    // 也是装配期读 cfg，重启才变，两侧不会漂移；不像 sandbox/strict 走
    // live 探针——那两个是运行期可翻的开关，restrict 不是）。
    // BUG-20261206-079：镜像走围栏档位联动 resolver（与主 loop 同源——
    // 此前 typed 字段缺席恒 true，off 档下主 loop 放开而子进程围栏仍关，
    // 「同点同源」一致性破缺；同函数 resolve_executor_enabled 同款形态）。
    let restrict_child = nemesis_config::resolve_restrict_to_workspace_raw(raw.as_ref());

    // exec deny 自定义词表镜像（2026-11-08 接线激活）——装配期一次读。
    // 2026-11-20 C4 热生效语义后本值降级为**快照兜底**：子进程经
    // `NEMESISBOT_EXECUTOR_HOME` 下的 config.json 热读 `tools.exec` 段
    // （exec_worker exec_config_path），每次执行现读新值；env 透传只在
    // 子进程热读失败时生效（快照兜底）。仍只在「开关开+词表非空」注入
    // （with_deny_patterns 内部把空表折回 None = 子进程默认词表，与主
    // 进程同语义）；executor 分离不透传 = Layer 1 成为词表旁路。
    let deny_patterns_child = {
        let cfg = config_handle.read();
        let enabled = cfg.tools.exec.enable_deny_patterns;
        let patterns = cfg.tools.exec.custom_deny_patterns.clone();
        if enabled && !patterns.is_empty() {
            Some(patterns)
        } else {
            None
        }
    };

    // #32 可验证凭据装配读（2026-12-05，feature=security 门控）：typed 读
    // executor 段两新键（credential 缺省 true = 安全缺省；ttl 缺省 90000 =
    // 25h）。ttl=0 → 响亮 WARN + 钳回缺省（不炸子系统，对齐 security.level
    // 非法值回落先例）。**装配期快照**（与 restrict_child / deny_patterns
    // 同点同源——重启生效；spawn 签发钥是进程级，改 ttl 需 agent 重启重建
    // 通道）。
    #[cfg(all(feature = "security", feature = "compliance"))]
    let credential_issuer: Option<nemesis_agent::CredentialIssuer> = {
        let ec_cfg = config_handle.read().executor.clone().unwrap_or_default();
        let ttl = if ec_cfg.credential_ttl_secs == 0 {
            tracing::warn!(
                "[Executor] executor.credential_ttl_secs=0 非法（0 = 凭据立即过期，\
                 每次 spawn 都会被拒），钳回缺省 {}s",
                nemesis_security::executor_credential::DEFAULT_TTL_SECS
            );
            nemesis_security::executor_credential::DEFAULT_TTL_SECS
        } else {
            ec_cfg.credential_ttl_secs
        };
        if ec_cfg.credential {
            Some(build_executor_credential_issuer(workspace_dir, ttl))
        } else {
            tracing::info!(
                "[Executor] executor.credential=false：凭据 env 不注入，子进程 \
                 spawn 时刻跳过校验（兼容/显式关闭语义）"
            );
            None
        }
    };

    // ── MXC 护栏后端选择（2026-11-14，docs/REPORT/2026-11-14_mxc-sandbox-integration.md）──
    // **装配期一次读**（重启生效语义，D6——与 restrict_child 同点同源）：
    // backend="mxc" 时 Sandboxie 盒不挂（will_attach 强制 false）、DACL hook
    // 不注入——mxc 是独立后端，不与 Sandboxie/DACL 叠。默认 "auto"/"native"
    // 语义 = 原生方案（本块零参与，字节不变）。
    //
    // ⚠ feature 关 = 装配层面视同 native（backend_mxc 恒 false）：用户 config
    // 残留 "mxc" 但 feature 被裁时，Sandboxie 盒照常挂、用户态链照常走——
    // 「诚实降级」是回落原生全量路径，不是退化成无盒 stdio（真机自检发现，
    // 2026-11-14；否则裁剪构建 + strict 会误拒一切调用）。
    #[cfg(feature = "sandbox-mxc")]
    let backend_mxc = config_handle
        .read()
        .executor
        .as_ref()
        .is_some_and(|ec| ec.backend == "mxc");
    #[cfg(not(feature = "sandbox-mxc"))]
    let backend_mxc = false;
    #[cfg(not(feature = "sandbox-mxc"))]
    if config_handle
        .read()
        .executor
        .as_ref()
        .is_some_and(|ec| ec.backend == "mxc")
    {
        tracing::warn!(
            "[Executor] executor.backend=\"mxc\" 但 sandbox-mxc feature 未编译——\
             本次启动回落原生路径（native），`sandbox-mxc` feature 缺席 = 诚实降级"
        );
    }
    #[cfg(feature = "sandbox-mxc")]
    if backend_mxc {
        // 选型警告落到装配日志（UI 警告另有确认框+页面常驻横幅，D5）。
        tracing::warn!(
            "[Executor] executor.backend=\"mxc\"（护栏非沙盒）：{} \
             引擎授权内直写真盘、无 Sandboxie 写虚拟化反悔层；引爆场景请切回 native",
            nemesis_sandbox::mxc_backend::MXC_WARNING
        );
        // 总闸语义澄清（审查发现 2026-11-14）：mxc 只在 executor.sandbox=true
        // 时生效（sandbox 是 Layer 2 总闸）——闸关 = 护栏不启用，静默 = 撒谎。
        let sandbox_on = config_handle
            .read()
            .executor
            .as_ref()
            .is_some_and(|ec| ec.sandbox);
        if !sandbox_on {
            tracing::warn!(
                "[Executor] executor.backend=\"mxc\" 但 executor.sandbox=false \
                 （Layer 2 总闸关）——MXC 护栏不会启用，工具调用走无容器 stdio；\
                 要启用护栏请把沙箱开关打开并重启"
            );
        }
    }
    // MXC spawn hook（feature 门控；backend_mxc=false 恒 None = 现状字节不变）。
    // hook 内部逐调用 live 读 executor.mxc 策略面（network/egress——策略可
    // config.json 热调，与 sandbox/strict 同链路）+ 探测缓存（ready 才放行；
    // unavailable → Err fail-closed——用户显式选了 mxc，静默降级 = 撒谎）。
    #[cfg(feature = "sandbox-mxc")]
    let mxc_hook: Option<nemesis_agent::MxcSpawnHook> = if !backend_mxc {
        None
    } else {
        let hook_handle = config_handle.clone();
        Some(Arc::new(move || {
            // 防御性复核（装配期已钉 mxc 才注入本 hook；config 不该翻回，
            // 翻回 = 走 Ok(None) 落回平台原生臂——与「重启生效」语义一致）。
            let cfg = hook_handle.read();
            let backend_now = cfg.executor.as_ref().map(|ec| ec.backend.clone());
            if backend_now.as_deref() != Some("mxc") {
                return Ok(None);
            }
            let mxc_cfg = cfg.executor.as_ref().map(|ec| ec.mxc.clone());
            drop(cfg);
            let (network, egress_allow) = match mxc_cfg {
                Some(sec) => (sec.network, sec.egress_allow),
                None => ("open".to_string(), Vec::new()),
            };
            // 探测（进程内缓存；ready 才放行，unavailable → Err 透传原因）。
            let report = nemesis_sandbox::mxc_backend::probe_mxc_cached(false);
            if report.status != "ready" {
                return Err(report.detail);
            }
            let spawn_fn: nemesis_agent::MxcSpawnFn = Arc::new(move |req| {
                let spec = nemesis_sandbox::mxc_backend::MxcSpawnSpec {
                    exe: req.exe,
                    env_pairs: req.env_pairs,
                    working_dir: req.working_dir,
                    home: req.home,
                    extra_roots: req.extra_roots,
                    read_extra_roots: req.read_extra_roots,
                    request_line: req.request_line,
                    timeout: req.timeout,
                };
                nemesis_sandbox::mxc_backend::spawn_contained(spec, &network, &egress_allow).map(
                    |out| nemesis_agent::MxcSpawnOutcome {
                        response: out.response,
                        exit_code: out.exit_code,
                        stderr_tail: out.stderr_tail,
                    },
                )
            });
            Ok(Some(spawn_fn))
        }))
    };
    #[cfg(not(feature = "sandbox-mxc"))]
    #[allow(unused_variables)]
    let mxc_hook: Option<nemesis_agent::MxcSpawnHook> = None;

    // Windows 盒缺位时的用户态 ACL 降级选型——**显式
    // `executor.backend = "acl"`** 且 AclBackend 本机可用才可顶（子进程
    // engage 同判据 opt-in 自装）。auto/未知值/不可用 → false 维持现状裸
    // spawn（auto 不回落实验档——默认行为字节不变）。仅 fail-open 增强：
    // strict 闸门（上面）仍只认 Sandboxie 引擎——ACL 是 Partial 实验档，
    // 不算 strict 合格沙盒。
    #[cfg(all(feature = "sandbox", windows))]
    let userland_fallback: nemesis_agent::UserlandFallback = {
        let fallback_handle = config_handle.clone();
        Arc::new(move || {
            use nemesis_sandbox::backend::{Availability, SandboxBackend};
            let choice = fallback_handle
                .read()
                .executor
                .as_ref()
                .map(|ec| ec.backend.clone());
            if !matches!(
                nemesis_sandbox::backend::parse_executor_backend(choice.as_deref()),
                nemesis_sandbox::backend::ExecutorBackendChoice::Acl
            ) {
                return false;
            }
            !matches!(
                nemesis_sandbox::backend::AclBackend::new().availability(),
                Availability::Unavailable(_)
            )
        })
    };

    // ── /：DACL 定向档 spawn hook ─────────────────────────
    // live 读 `executor.acl.dacl`（热生效，与 sandbox_probe 同链路）：
    // - 关 → `Ok(None)`：走现状路径（字节不变）；
    // - 开 → 懒铸造 write-restricted 受限令牌（一次；结果含失败也缓存——
    //   铸造失败是机器态，逐调用重试只会刷屏）：
    //   * 成功 → `Ok(Some(spawn_fn))`：`stdio_txn_raw` 事务（CreateProcessAsUserW
    //     + DETACHED_PROCESS——受限令牌下新 console 分配必死，见 token.rs 实证；
    //     stdio 全管道，executor 协议无需 console）；
    //   * 失败 + `acl.strict` → `Err`：fail-closed 拒绝（不降级）；
    //   * 失败 + 宽松 → warn + `Ok(None)`：降级现状路径（完整性标签档/裸 spawn）。
    // feature 门控：`acl` 裁剪 / 非 Windows 构建不注入 hook（agent 侧 `None`
    // = 现状），`sandbox` feature 裁剪时 `config_handle` 仍在但本机无沙盒面，
    // 同样不注入。
    #[cfg(all(feature = "sandbox", windows))]
    let dacl_hook: Option<nemesis_agent::DaclSpawnHook> = if backend_mxc {
        // backend="mxc"：DACL 定向档不注入（mxc 独立后端，不与 DACL 叠）。
        None
    } else {
        let hook_handle = config_handle.clone();
        let ws_root = workspace_dir.to_path_buf();
        // 令牌缓存：OnceLock 语义 = 只铸一次（成功与失败都定格）；错误串
        // 克隆返回，后续调用不重复铸造。
        let token_cell: Arc<
            std::sync::OnceLock<
                Result<Arc<nemesis_sandbox::backend::WriteRestrictedToken>, String>,
            >,
        > = Arc::new(std::sync::OnceLock::new());
        Some(Arc::new(move || {
            let dacl_on = hook_handle
                .read()
                .executor
                .as_ref()
                .is_some_and(|ec| ec.acl.dacl);
            if !dacl_on {
                return Ok(None);
            }
            let strict_on = hook_handle
                .read()
                .executor
                .as_ref()
                .is_some_and(|ec| ec.acl.strict);
            // 就绪性探针（状态面同源）：机器不支持 → 按降级链处理。
            if let nemesis_sandbox::backend::Availability::Unavailable(reason) =
                nemesis_sandbox::backend::dacl_availability()
            {
                let msg = format!("workspace-dacl backend unavailable: {reason}");
                return if strict_on { Err(msg) } else { Ok(None) };
            }
            // 受限输出捕获残留清扫（复查改位）：exec 工具在
            // 受限模式下输出落 workspace/.exec_out/（std 匿名管道受限下创建
            // 必死——loop_tools ShellOutputCapture；基线 DELETE 恢复后受限侧
            // 读回自删可成功，本清扫降级为崩溃残留兜底）。gateway（普通令牌）
            // **每次 spawn 前**清 1 小时以上旧文件（与 loop_tools 注释「
            // DaclSpawnFn spawn 前清超龄文件」对齐——首版放在令牌铸造一次性
            // 块里，长会话残留要等进程重启才清）；目录不存在 = 首跑无残留。
            // 尽力而为不阻塞装配。
            let exec_out = ws_root.join(".exec_out");
            if let Ok(rd) = std::fs::read_dir(&exec_out) {
                // BUG-20261124-047 同族：时钟漂移到 epoch 前（无 RTC 虚机/
                // 容器、CMOS 电池归零）时裸减 panic——checked_sub 拿不到
                // cutoff 则跳过本轮清扫（尽力而为不阻塞装配的既有语义）。
                if let Some(cutoff) =
                    std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(3600))
                {
                    for e in rd.flatten() {
                        let stale = e
                            .metadata()
                            .and_then(|m| m.modified())
                            .map(|t| t < cutoff)
                            .unwrap_or(false);
                        if stale {
                            let _ = nemesis_utils::fsutil::remove_file_resilient(e.path());
                        }
                    }
                }
            }
            let token = token_cell
                .get_or_init(|| {
                    let sid = match nemesis_sandbox::backend::derive_workspace_sid(&ws_root) {
                        Ok(s) => s,
                        Err(e) => {
                            tracing::warn!("[Executor] workspace-dacl SID 派生失败: {e}");
                            return Err(e);
                        }
                    };
                    let token = match nemesis_sandbox::backend::create_write_restricted_token(&sid)
                    {
                        Ok(t) => Arc::new(t),
                        Err(e) => {
                            tracing::warn!("[Executor] workspace-dacl 令牌铸造失败: {e}");
                            return Err(e);
                        }
                    };
                    // standing GRANT ACE 树——受限令牌的 restricting 侧在
                    // 工作区内的**放行凭据**：不铺树则双合取检查在工作区内也拒
                    // （写操作全死，不只树外）。幂等（已达标对象只读跳过）；
                    // 目录 ACE 带 OI|CI 继承，新建文件自动获得——一次铺树够用。
                    // 失败与令牌铸造失败同链降级（strict → fail-closed Err；
                    // 宽松 → warn + Ok(None) 走现状路径）。
                    let max_files = hook_handle
                        .read()
                        .executor
                        .as_ref()
                        .map(|ec| ec.acl.max_files as usize)
                        .unwrap_or(20_000);
                    if let Err(e) =
                        nemesis_sandbox::backend::ensure_grant_ace_tree(&ws_root, &sid, max_files)
                    {
                        tracing::warn!("[Executor] workspace-dacl standing ACE 树铺设失败: {e}");
                        return Err(e);
                    }
                    tracing::info!("[Executor] workspace-dacl 令牌+ACE 树就绪（ws_sid={sid}）");
                    Ok(token)
                })
                .clone();
            let token = match token {
                Ok(t) => t,
                Err(e) => {
                    let msg = format!("write-restricted token mint failed: {e}");
                    return if strict_on { Err(msg) } else { Ok(None) };
                }
            };
            let spawn_fn: nemesis_agent::DaclSpawnFn = Arc::new(move |req| {
                use windows_sys::Win32::System::Threading::DETACHED_PROCESS;
                let token = token.clone();
                let out = nemesis_sandbox::backend::stdio_txn_raw(
                    &token,
                    &req.exe,
                    &req.args,
                    &req.env_extra,
                    &req.request_line,
                    DETACHED_PROCESS,
                    req.timeout,
                )?;
                Ok(nemesis_agent::DaclSpawnOutcome {
                    response: out.response,
                    response_truncated: out.response_truncated,
                    exit_code: out.exit_code,
                    stderr_tail: out.stderr_tail,
                })
            });
            Ok(Some(spawn_fn))
        }))
    };

    // Sandboxie Layer-2 attach decision (feature-gated; computed on every
    // platform that compiles the feature — on non-Windows Start.exe never
    // exists under home, so it falls through to the stdio path).
    // （复查，契约注记）：**显式 `executor.backend="acl"` 不抢
    // 盒**——盒就绪时盒照常上岗，本判定不看 backend；ACL 档只走下面的
    // userland_fallback 钩子（盒缺位的 stdio 通道才咨询，见契约与
    // nemesis-sandbox backend 模块决策表）。读代码者勿把「显式 acl 被盒
    // 压制」当 bug——降级选型语义本就如此。
    // **`executor.backend="mxc"` 抢盒**（2026-11-14）：mxc 是独立后端，
    // 选中时 Sandboxie 盒不挂（装配期 backend_mxc 强制 will_attach=false）。
    // sbie_ready 随元组带出：盒不挂分支（backend=mxc）的日志要如实标注
    // Sandboxie 就绪与否——该状态下「not ready」是预期形态而非问题。
    #[cfg(feature = "sandbox")]
    let (start_exe, will_attach, sbie_ready): (std::path::PathBuf, bool, bool) = {
        let paths = nemesis_sandbox::SandboxPaths::new(home);
        // 就绪三元组（Start.exe 在场 + SbieSvc Running + 引擎归属）单一真
        // 相源 = SandboxPaths::engine_ready（② 常驻盒监督器共用）。
        let (start_exe, ready) = (paths.start_exe(), paths.engine_ready());
        let will_attach = ready && !backend_mxc;
        // 第四轮横扫（2026-11-27）：盒挂上时装配期幂等 upsert 全局盒段——
        // 镜像写穿透缺席 = 镜像写被盒虚拟化困住且 pending/commit（工作区
        // 子树口径）救不回——静默数据丢失，即修复的本体。第八轮横扫
        //（2026-11-27）清单升级为**全景单一真相源** `global_write_through_roots`：
        // 全局盒 ini 是跨实体共享可变状态，此前传单实体清单（kb_roots），
        // 各臂 / CLI start / set_network 互相抹线（knowledge=None 臂更摘空
        // 全部线）——全景后域内所有写入方恒等值，互抹消灭。与 sandbox start
        // 共用 global_box_directives 单一构建器（等值重写自愈漂移；
        // allow_network 同源读）；失败 = 盒配置链路坏（与 runtime 盒臂「真盒
        // 链路失败显式上抛，不静默无盒」同纪律）。
        // ⚠ kb_roots（本实体围栏双根）与全景清单刻意分家：围栏只放行本
        // 实体知识库根（全景会把他实体根放进本实体围栏 = 放行面扩大）。
        if will_attach {
            let global_roots =
                nemesis_agent::knowledge::global_write_through_roots(&home.join("workspace"));
            nemesis_sandbox::install::upsert_global_box_section(&paths, &global_roots).map_err(
                |e| anyhow::anyhow!("global box ini upsert (knowledge write-through): {e}"),
            )?;
        }
        (start_exe, will_attach, ready)
    };

    // ── strict gate, per platform (see fn docs) ─────────────────────────
    // The attach decision must be made ONCE here — the gate captures what
    // construction actually attaches, not just the path on disk (an engine that
    // came up AFTER this agent started leaves the channel box-less even though
    // Start.exe now exists; strict must refuse that, not wave it through).

    #[cfg(all(feature = "sandbox", windows))]
    let strict_gate: nemesis_agent::StrictGate = {
        let home = home.to_path_buf();
        let attached_start_exe: Option<std::path::PathBuf> = if will_attach {
            Some(start_exe.clone())
        } else {
            None
        };
        Arc::new(move || {
            if !strict_now() {
                return Ok(());
            }
            // backend="mxc"：strict 的合格沙盒 = MXC 探测通过（ProbeOutput
            // 权威；缓存与执行路径同源）。
            #[cfg(feature = "sandbox-mxc")]
            if backend_mxc {
                let report = nemesis_sandbox::mxc_backend::probe_mxc_cached(false);
                return if report.status == "ready" {
                    Ok(())
                } else {
                    Err(format!("MXC 探测不可用：{}", report.detail))
                };
            }
            // 构造时没挂上 Start.exe：这个通道物理上进不了盒（哪怕引擎现在
            // 已就绪）——严格模式拒绝并要求重启（重建通道）。
            let Some(attached_path) = &attached_start_exe else {
                return Err(
                    "this agent was started while Sandboxie was not ready — its executor \
                     channel has no box attached; run `nemesisbot sandbox start`, then \
                     restart the agent"
                        .to_string(),
                );
            };
            let sbiesvc_running = matches!(
                nemesis_sandbox::status::service_state(nemesis_sandbox::USERMODE_SERVICE),
                nemesis_sandbox::status::ServiceState::Running
            );
            let owned =
                nemesis_sandbox::status::engine_owned(&nemesis_sandbox::SandboxPaths::new(&home));
            if attached_path.exists() && sbiesvc_running && owned {
                Ok(())
            } else {
                Err(format!(
                    "Sandboxie engine not ready (Start.exe present: {}, SbieSvc \
                     running: {sbiesvc_running}, engine owned: {owned}) — run `nemesisbot \
                     sandbox start`, then restart the agent",
                    attached_path.exists(),
                ))
            }
        })
    };
    #[cfg(all(feature = "sandbox", not(windows)))]
    let strict_gate: nemesis_agent::StrictGate = {
        // 选型上下文与 exec_worker::engage 同源——live 读
        // executor.allow_network 再选后端（禁网 + bwrap 可用 → bwrap；这里
        // 只关心存在性，detect 不返回 Unavailable 后端）。
        let net_handle = config_handle.clone();
        let allow_network_now = move || {
            net_handle
                .read()
                .executor
                .as_ref()
                .is_some_and(|e| e.allow_network)
        };
        Arc::new(move || {
            if !strict_now() {
                return Ok(());
            }
            // backend="mxc"：strict 的合格沙盒 = MXC 探测通过（跨平台同义）。
            #[cfg(feature = "sandbox-mxc")]
            if backend_mxc {
                let report = nemesis_sandbox::mxc_backend::probe_mxc_cached(false);
                return if report.status == "ready" {
                    Ok(())
                } else {
                    Err(format!("MXC 探测不可用：{}", report.detail))
                };
            }
            match nemesis_sandbox::backend::detect_backend(allow_network_now()) {
                // 只关心存在性（detect 不返回 Unavailable 后端）；名字留给日志层。
                Some(_) => Ok(()),
                None => Err(
                    "no userland sandbox backend available (landlock + bwrap both unavailable) \
                     — install bubblewrap (or run on a landlock kernel) to use strict mode"
                        .to_string(),
                ),
            }
        })
    };
    #[cfg(not(feature = "sandbox"))]
    let strict_gate: nemesis_agent::StrictGate = Arc::new(move || {
        if !strict_now() {
            return Ok(());
        }
        Err(
            "the 'sandbox' feature is not compiled into this build — executor.sandbox \
             cannot be honoured (use a full build for strict mode)"
                .to_string(),
        )
    });

    // start_exe is fixed at startup (the path never changes). Attach it only if
    // Sandboxie is actually ready now; otherwise leave None and the probe-driven
    // path picks stdio.
    #[cfg(feature = "sandbox")]
    {
        if will_attach {
            tracing::info!(
                "[Executor] executor separation enabled (sandbox = live probe via \
                 ConfigStore, Start.exe box available): child {}",
                exe_path.display()
            );
            let channel = nemesis_agent::ExecutorChannel::new(exe_path, workspace, sandbox_probe)
                .with_start_exe(start_exe)
                .with_home(home.to_path_buf())
                .with_extra_roots(extra_roots.clone())
                .with_read_extra_roots(read_extra_roots.clone())
                .with_strict_gate(strict_gate)
                .with_lease_child((lease_child_now)())
                .with_restrict_child(restrict_child)
                .with_protect_log_tree_child(protect_log_tree_child)
                .with_protect_config_tree_child(protect_log_tree_child)
                .with_protect_overlay_config_child(protect_overlay_config_child.clone())
                .with_deny_patterns(deny_patterns_child.clone())
                .with_knowledge_config_path(knowledge_config_path.clone());
            // #32 可验证凭据（feature=security 注入；None = 显式关 → 不设
            // env，子进程跳过校验）。
            #[cfg(all(feature = "security", feature = "compliance"))]
            let channel = match credential_issuer.clone() {
                Some(issuer) => channel.with_credential_issuer(issuer),
                None => channel,
            };
            // DACL hook 挂载（盒在场时 agent 侧 start_exe 闸保证不咨询）。
            #[cfg(all(feature = "sandbox", windows))]
            let channel = match dacl_hook {
                Some(hook) => channel.with_dacl_spawn(hook),
                None => channel,
            };
            return Ok(Some(Arc::new(channel)));
        }
        if backend_mxc {
            // 盒不挂是 backend="mxc" 的预期装配（独立后端，护栏由 MXC 容器
            // 承担）——无论 Sandboxie 就绪与否都不是问题，info 如实标注。
            tracing::info!(
                "[Executor] executor.backend=\"mxc\"：Sandboxie 盒不挂（独立后端，\
                 护栏由 MXC 容器承担；Sandboxie 引擎就绪={sbie_ready}，本后端不\
                 依赖 Sandboxie）"
            );
        } else {
            tracing::warn!(
                "[Executor] Sandboxie not ready (Start.exe exists={}, SbieSvc running={}). \
                 executor.sandbox is still honoured live via the ConfigStore probe, but \
                 without Start.exe the box is not applied{}.",
                start_exe.exists(),
                matches!(
                    nemesis_sandbox::status::service_state(nemesis_sandbox::USERMODE_SERVICE),
                    nemesis_sandbox::status::ServiceState::Running
                ),
                if nemesis_config::load_live()
                    .map(|c| c.executor.is_some_and(|e| e.strict))
                    .unwrap_or(false)
                {
                    " — executor.strict is ON: sandboxed tool calls will be REFUSED until \
                     the engine is started and the agent restarted"
                } else {
                    ""
                }
            );
        }
    }
    #[cfg(not(feature = "sandbox"))]
    {
        tracing::warn!(
            "[Executor] executor.sandbox is honoured live (ConfigStore probe), but \
             the 'sandbox' feature is not compiled into this build — tools run via \
             stdio, no box"
        );
    }

    tracing::info!(
        "[Executor] executor separation enabled (sandbox = live probe via ConfigStore, \
         stdio transport): {}",
        exe_path.display()
    );
    let channel = nemesis_agent::ExecutorChannel::new(exe_path, workspace, sandbox_probe)
        .with_home(home.to_path_buf())
        .with_extra_roots(extra_roots)
        .with_read_extra_roots(read_extra_roots)
        .with_strict_gate(strict_gate)
        .with_lease_child((lease_child_now)())
        .with_restrict_child(restrict_child)
        .with_protect_log_tree_child(protect_log_tree_child)
        .with_protect_config_tree_child(protect_log_tree_child)
        .with_protect_overlay_config_child(protect_overlay_config_child)
        .with_deny_patterns(deny_patterns_child)
        .with_knowledge_config_path(knowledge_config_path)
        // Windows 盒缺位时的 ACL 降级选型钩子（其余平台不注入，
        // 判定面不存在 → 现状不变）。
        .with_userland_fallback({
            #[cfg(all(feature = "sandbox", windows))]
            {
                // backend="mxc"：用户态 ACL 降级链不参与（独立后端）。
                if backend_mxc {
                    Arc::new(|| false)
                } else {
                    userland_fallback
                }
            }
            #[cfg(not(all(feature = "sandbox", windows)))]
            {
                Arc::new(|| false)
            }
        });
    // #32 可验证凭据（stdio 臂同盒臂——四条传输路共用同一装配语义）。
    #[cfg(all(feature = "security", feature = "compliance"))]
    let channel = match credential_issuer {
        Some(issuer) => channel.with_credential_issuer(issuer),
        None => channel,
    };
    // MXC 护栏后端 spawn hook（backend="mxc" 装配期注入；其他后端 None =
    // 现状字节不变）。
    #[cfg(feature = "sandbox-mxc")]
    let channel = match mxc_hook {
        Some(hook) => channel.with_mxc_spawn(hook),
        None => channel,
    };
    #[cfg(all(feature = "sandbox", windows))]
    let channel = match dacl_hook {
        Some(hook) => channel.with_dacl_spawn(hook),
        None => channel,
    };
    Ok(Some(Arc::new(channel)))
}

// ---------------------------------------------------------------------------
// ExecutionWorld 桥（sandbox feature 门控 —— 见模块文档「诚实边界」）
// ---------------------------------------------------------------------------
#[cfg(feature = "sandbox")]
mod world {
    use super::*;
    use std::path::PathBuf;

    /// `ExecutorChannel` → `ExecutionWorld` 桥。
    ///
    /// 与 `AgentRunner` 桥（nemesis-workflow ↔ gateway）同构：trait 落在
    /// 被依赖 crate（nemesis-sandbox，跨平台中立），实现落在能看见
    /// `ExecutorChannel` 的装配 crate（nemesisbot）。
    ///
    /// 唯一生产消费者 = gateway workflow 装配块（ctx.rs `#[cfg(feature =
    /// "workflow")]`）；exec_world/tests 仍直引。workflow 关的收窄态 =
    /// dead code，诚实 allow 不迁移 cfg（测试引用不能跟着消失）。
    #[cfg_attr(not(feature = "workflow"), allow(dead_code))]
    pub struct ExecutorWorld {
        channel: Arc<nemesis_agent::ExecutorChannel>,
        /// 控制面写盘守卫根（引擎 persist/delete 只允许写这些子树）。
        writable_roots: Vec<PathBuf>,
        /// 受守卫直跑（Spawn 车道）的 cwd 根。
        spawn_roots: Vec<PathBuf>,
    }

    impl ExecutorWorld {
        /// 当前是否走 Sandboxie 盒（live probe + 通道是否带 Start.exe）。
        #[cfg_attr(not(feature = "workflow"), allow(dead_code))]
        fn boxed_now(&self) -> bool {
            (self.channel.sandbox_probe)() && self.channel.start_exe.is_some()
        }
    }

    #[async_trait::async_trait]
    impl nemesis_sandbox::exec_world::ExecutionWorld for ExecutorWorld {
        fn name(&self) -> &str {
            "executor-channel"
        }

        fn writable_roots(&self) -> Vec<PathBuf> {
            self.writable_roots.clone()
        }

        fn spawn_semantics(&self) -> nemesis_sandbox::exec_world::SpawnSemantics {
            use nemesis_sandbox::exec_world::SpawnSemantics;
            if self.boxed_now() {
                SpawnSemantics::SandboxBoxed
            } else {
                SpawnSemantics::ExecutorChild
            }
        }

        fn supports_tool_calls(&self) -> bool {
            true
        }

        async fn run(
            &self,
            op: nemesis_sandbox::exec_world::ExecOp,
        ) -> Result<nemesis_sandbox::exec_world::ExecOutcome, String> {
            match op {
                // Tool 车道：经 executor 子进程跑工具。`spawn_and_call` 内部
                // 每次 live probe 决定 stdio（Layer 1）还是命名管道 + Start.exe
                // 盒（Layer 2）。run_script 成功时恒返回结构化 JSON
                // {stdout,stderr,exit_code}（失败也编码在 exit_code 里），
                // 这里归一化成 ExecOutcome；只有传输/超时层失败才是 Err。
                nemesis_sandbox::exec_world::ExecOp::Tool(t) => {
                    let ctx = nemesis_agent::context::RequestContext::new(
                        "workflow",
                        "workflow-engine",
                        "workflow",
                        "workflow",
                    );
                    let result = self.channel.spawn_and_call(&t.tool, &t.args, &ctx).await?;
                    let parsed: serde_json::Value =
                        serde_json::from_str(&result).unwrap_or(serde_json::Value::Null);
                    if parsed.is_null() {
                        // 非 JSON 工具结果（防御分支——run_script 恒返回 JSON）
                        return Ok(nemesis_sandbox::exec_world::ExecOutcome {
                            exit_code: None,
                            stdout: result,
                            stderr: String::new(),
                            timed_out: false,
                        });
                    }
                    Ok(nemesis_sandbox::exec_world::ExecOutcome {
                        exit_code: parsed
                            .get("exit_code")
                            .and_then(|v| v.as_i64())
                            .map(|c| c as i32),
                        stdout: parsed
                            .get("stdout")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        stderr: parsed
                            .get("stderr")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        timed_out: false,
                    })
                }
                // Spawn 车道：受守卫的进程内直跑（per-node opt-out 专用）。
                nemesis_sandbox::exec_world::ExecOp::Spawn(s) => {
                    nemesis_sandbox::exec_world::guarded_direct_spawn(&s, &self.spawn_roots).await
                }
            }
        }
    }

    /// 装配 workflow 引擎的执行世界：executor 分离关（Layer 0）→ `Ok(None)`
    /// （引擎无 world = 旧行为，script 节点裸 spawn / 注册表车道、引擎 IO
    /// 无守卫）；开 → 通道 + world。
    ///
    /// `writable_roots`：引擎控制面允许写的子树（workflow definitions /
    /// checkpoints / executions 等）；`spawn_roots`：Spawn 车道允许的 cwd 根
    /// （通常是 `{home}/workspace`）；`fence_extra_roots`：**通道子进程围栏**
    /// 附加放行根（script 节点经通道分发工具时的围栏，调用方传
    /// `knowledge_fence_roots` 等与 gateway 侧 boundary 同源集合——UAT 横扫
    /// 2026-11-26：知识库配对双根不透传时分离形态读写被拒）。三组根语义
    /// 互不相干：writable/spawn 是引擎 IO/spawn 守卫域，fence 是工具围栏域。
    #[allow(clippy::too_many_arguments)]
    #[cfg_attr(not(feature = "workflow"), allow(dead_code))]
    pub fn build_workflow_world(
        home: &Path,
        workspace_dir: &Path,
        writable_roots: Vec<PathBuf>,
        spawn_roots: Vec<PathBuf>,
        fence_extra_roots: Vec<PathBuf>,
        config_handle: ConfigHandle,
        knowledge: Option<&std::sync::Arc<nemesis_agent::knowledge::KnowledgeHandle>>,
    ) -> anyhow::Result<Option<Arc<ExecutorWorld>>> {
        let channel = build_executor_channel_with_extra_roots(
            home,
            workspace_dir,
            config_handle,
            fence_extra_roots,
            true,
            knowledge,
            // 工作流引擎车道无会话独立配置 overlay 面（workflow world 无
            // agent home 语义）——恒 None，子进程字节不变。
            None,
            // 读族专属放行根：工作流引擎车道恒空（root=主 ws，goals/ 在
            // root 内；workflow 无 goal 轮语义）。
            Vec::new(),
        )?;
        Ok(channel.map(|channel| {
            Arc::new(ExecutorWorld {
                channel,
                writable_roots,
                spawn_roots,
            })
        }))
    }
}

#[cfg(feature = "sandbox")]
#[cfg_attr(not(feature = "workflow"), allow(unused_imports))]
pub use world::build_workflow_world;

#[cfg(test)]
mod tests;
