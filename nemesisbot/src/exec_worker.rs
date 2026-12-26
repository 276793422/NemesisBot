//! Executor role entrypoint.
//!
//! Activated when the binary is spawned with `NEMESISBOT_ROLE=executor` (set by
//! the gateway's [`ExecutorChannel`](../../nemesis_agent/remote_executor_tool/)
//! when it spawns a child per tool call). `main()` short-circuits here BEFORE
//! clap parsing — the child is spawned with no subcommand.
//!
//! Two transports (mirroring the gateway side), selected by env:
//! - `NEMESISBOT_EXECUTOR_PIPE` set → **named-pipe** transport (sandbox mode):
//!   connect to the gateway's `\\.\pipe\NemesisBox_<id>`.
//! - otherwise → **stdio** transport (Layer 1): read stdin, write stdout.
//!
//! Both exchange the same newline-delimited JSON protocol and dispatch via the
//! same `register_shared_tools` registry (zero implementation drift). Workspace
//! is passed via `NEMESISBOT_EXECUTOR_WORKSPACE` so the child does not re-run
//! path resolution.
//!
//! ## MCP 与执行体的边界（2026-10-18）
//!
//! 执行体**不装配 MCP**（`register_shared_tools` 是纯内置工具注册表）——
//! 生产 MCP 走 gateway 侧 per-agent-loop 装配（`enable_mcp_reload`）。执行体
//! spawn 时带的 `NEMESISBOT_BROWSER_PROFILE` env 是浏览器身份的**上下文标记**
//! （语义保留）：它只在「有进程在执行体上下文里 spawn MCP server」时
//! 生效，而该场景在生产不存在；浏览器 profile 的生产路径是 gateway 内
//! agent loop 经 `McpManager` 显式注入（server 配置 opt-in
//! `browser_profile: true`）。两层语义同源见 nemesis-mcp
//! `stdio_transport::args_with_browser_profile` 文档。
//!
//! ## 用户态沙盒（Linux landlock/bwrap、macOS Seatbelt）
//!
//! 非 Windows 上 `executor.sandbox=true` 时 gateway 以 stdio spawn + env
//! `NEMESISBOT_EXECUTOR_SANDBOX=1`（见 `spawn_and_call`）。子进程在进工具
//! 循环**之前**处理该标记：
//! - **landlock 可用**（SelfApply 形态）→ 对自身装上限制（writable=workspace
//!   子树、全盘读、按 config 禁网），不可逆、后代全继承。
//! - **仅 bwrap / sandbox-exec 可用**（WrapCommand 形态）→ **re-exec 自身进
//!   盒**：本进程退化为 stdio 代理（gateway ↔ 盒内实例），工具全在盒里跑。
//! - **无可用后端** → warn + 无盒继续（降级不崩；`executor.sandbox` 在
//!   Windows Sandboxie 侧仍然生效）。
//!
//! 线程语义（关键正确性）：landlock 只约束**调用线程及其后代线程**。非 mac
//! 入口是 `#[tokio::main]`——多线程 runtime 在本模块之前已建好，worker 线程
//! 不会被之后 apply 的限制覆盖。因此整个 executor 跑在一条**专用线程**上：
//! 线程上先装沙盒（或 re-exec），再用 current_thread runtime 驱动循环——
//! 循环里的一切（含 tokio::spawn 的任务）都落在线程本身，全部受限。
//!
//! See `executor-separation` (Layer 1),
//! `sandboxie-integration` (Layer 2), and
//! the 2026-08-23 remaining-goal plan doc (/, local archive).

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf};
use tracing::debug;

use nemesis_agent::context::RequestContext;
use nemesis_agent::executor_transport::{
    BoundedLine, ExecutorRequestOwned, ExecutorResponseWire, MAX_FRAME_BYTES, read_line_bounded,
};
use nemesis_agent::r#loop::Tool;
use nemesis_agent::{SharedToolConfig, register_shared_tools};

mod journal;

// wire 结构收编到 nemesis_agent::executor_transport（两侧统一定义，
// 镜像 struct 删除）。子进程侧消费 `ExecutorRequestOwned`（v1/v2 双兼容
// 反序列化）+ `ExecutorResponseWire`（call_id 回显 + v1 字节形态不变）。

/// Executor entrypoint. Reads stdin OR a named pipe, dispatches one tool per
/// line, writes responses, exits on EOF (gateway closed the channel).
///
/// Immediately delegates to a dedicated thread (see module docs for the
/// landlock thread-semantics rationale); blocks until it finishes.
pub async fn run() -> Result<()> {
    let handle = std::thread::Builder::new()
        .name("nemesis-executor".into())
        .spawn(executor_main)
        .context("spawn executor main thread")?;
    handle
        .join()
        .map_err(|_| anyhow::anyhow!("executor main thread panicked"))?
}

/// Dedicated-thread main (sync): env → 沙盒决策→ 工具循环。
fn executor_main() -> Result<()> {
    let workspace = std::env::var("NEMESISBOT_EXECUTOR_WORKSPACE")
        .context("NEMESISBOT_EXECUTOR_WORKSPACE not set (executor role requires it)")?;
    // #32 可验证凭据（2026-12-05，feature=security 门控）：spawn 时刻验签
    // + claims 全查（sub/aud/exp/iat/jti/workspace 绑定），失败 fail-closed
    // ——干净协议错误回给 gateway 的 parse_response → Err(resp.error)，模型
    // /用户看到拒绝原因而非「子进程无响应」。插入点在 sandbox engage
    // **之前**（被替换的二进制不得借任何沙盒/围栏路径先执行代码）；双 env
    // 缺席 = 老网关 / executor.credential=false 兼容跳过（现状字节不变），
    // 半注入 = loud 拒绝。盒内 re-exec 进程重跑 executor_main 会再验一次
    // （同 env 同结果，语义正确）。feature 裁剪一致性：security/compliance
    // 任一关 → executor_credential（合规增强包射程）缺席 → 本块随 cfg
    // 消失，两侧一致 no-op。
    #[cfg(all(feature = "security", feature = "compliance"))]
    {
        match nemesis_security::executor_credential::check_env_credential(std::path::Path::new(
            &workspace,
        )) {
            nemesis_security::executor_credential::EnvCredentialStatus::Absent => {}
            nemesis_security::executor_credential::EnvCredentialStatus::Valid(claims) => {
                tracing::info!(
                    jti = %claims.jti,
                    exp = claims.exp,
                    "[executor] 可验证凭据通过（Ed25519 验签 + workspace 绑定）"
                );
            }
            nemesis_security::executor_credential::EnvCredentialStatus::Invalid(reason) => {
                tracing::error!("[executor] 可验证凭据拒绝（fail-closed）: {reason}");
                emit_error_response(&format!(
                    "executor credential rejected (fail-closed): {reason}"
                ));
                return Ok(());
            }
        }
    }
    // 仅 `sandbox` 构建的 engage() 使用（trim 构建下无消费方）。
    #[cfg_attr(not(feature = "sandbox"), allow(unused_variables))]
    let home = std::env::var_os("NEMESISBOT_EXECUTOR_HOME").map(std::path::PathBuf::from);

    let sandbox_marker = std::env::var("NEMESISBOT_EXECUTOR_SANDBOX").as_deref() == Ok("1");
    let already_boxed = std::env::var("NEMESISBOT_EXECUTOR_REEXEC").as_deref() == Ok("1");
    if sandbox_marker && !already_boxed {
        #[cfg(feature = "sandbox")]
        {
            // （三轮复查根修）：workspace-dacl 受限令牌 spawn 时 fence 已由
            // 内核强制——engage 的 Plain 臂不再因「无用户态后端」触发 strict
            // 拒绝或「unsandboxed」warn（engage 内见 spawn_fenced 注释）。
            let spawn_fenced =
                std::env::var("NEMESISBOT_SANDBOX_BACKEND").as_deref() == Ok("workspace-dacl");
            match userland::engage(&workspace, home.as_deref(), spawn_fenced) {
                Ok(userland::Outcome::Continue) => {}
                // 盒内实例已完成整个会话（本进程只是 stdio 代理）：按其退出码收尾。
                Ok(userland::Outcome::ReexecDone(status)) => {
                    if status.success() {
                        return Ok(());
                    }
                    anyhow::bail!("wrapped executor exited: {status}");
                }
                // 沙盒介入失败（严格模式拒绝 / re-exec spawn 失败）。
                // 此时 gateway 的工具调用已在途（per-call 子进程）——先回一行
                // 干净的协议错误再退出，让模型/用户看到拒绝原因，而不是对着
                // 「子进程无响应」猜。
                Err(e) => {
                    emit_error_response(&e.to_string());
                    return Ok(());
                }
            }
        }
        #[cfg(not(feature = "sandbox"))]
        {
            // trim 构建：子进程侧保持 fail-open warn（gateway 侧的严格闸门
            // 已在 spawn 前拒绝该配置下的调用——见 exec_world 的 feature-off
            // 闸门；这里再拒属于重复防线，且本构建读不到 backend 的 strict
            // 解析，不值得为它引入裸 config 解析）。
            tracing::warn!(
                "[executor] sandbox marker set but the 'sandbox' feature is not compiled \
                 into this build — running unsandboxed"
            );
        }
    }

    // （DACL 定向档）：受限令牌树下 console 分配面治理。
    // gateway 经 workspace-dacl hook 注入的 env 标记在本进程可见 → 先尽力
    // **附着**父进程 console（附着=打开既有 condrv 非写类，白名单下放行；
    // 新分配才会死，见 nemesis-sandbox token.rs 实证）。附着成功 = 本树内
    // 默认 flags spawn 继承 console，第三方链式工具链（cargo→rustc 类）可
    // 用；失败（gateway console-less，服务化启动）= 全链 DETACHED 降级。
    // 结果钉进进程 env（NEMESISBOT_CONSOLE=1/0）供 exec 工具选 creation
    // flags——本线程此刻在 tokio runtime 构建前，进程内无并发 env 读者。
    #[cfg(all(target_os = "windows", feature = "sandbox"))]
    if std::env::var("NEMESISBOT_SANDBOX_BACKEND").as_deref() == Ok("workspace-dacl") {
        let attached = nemesis_sandbox::backend::attach_parent_console();
        // SAFETY: 单一 executor 线程、runtime 未建、主线程阻塞在 join——
        // 进程内无并发 env 访问者。
        unsafe {
            std::env::set_var("NEMESISBOT_CONSOLE", if attached { "1" } else { "0" });
        }
        tracing::info!("[executor] workspace-dacl console attach: {attached}");
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build executor runtime")?;
    rt.block_on(run_loop(&workspace))
}

/// 在进工具循环前失败时，向 stdout 回一行协议错误。
///
/// engage 失败发生在任何请求读取之前，但 per-call 子进程被 spawn 的前提就是
/// gateway 有一个调用在途——直接 exit 会让 gateway 收到 EOF、报「子进程无响
/// 应」这种没法排查的错。写一行 `ExecutorResponse`（ok=false）再退出，拒绝
/// 原因就能干净地回到模型/用户面前。同步 IO（专用线程上、runtime 建好之前）。
#[cfg_attr(not(feature = "sandbox"), allow(dead_code))] // 唯一调用点在 feature 门内
fn emit_error_response(error: &str) {
    let mut line = serde_json::to_string(
        &nemesis_agent::executor_transport::ExecutorResponseWire::error(error),
    )
    .unwrap_or_else(|_| {
        r#"{"ok":false,"result":"","error":"executor failed before tool loop"}"#.to_string()
    });
    line.push('\n');
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}

/// （项目 home 收编）：解析透传的围栏第二根 env（未设/空 =
/// 空 vec = 单根旧行为；`split_paths` 平台原生分隔符，与
/// `ExecutorChannel::env_pairs` 的 `join_paths` 序列化同源互逆）。
fn parse_extra_roots_env(v: Option<std::ffi::OsString>) -> Vec<std::path::PathBuf> {
    v.map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default()
}

/// BUG 修复：子进程围栏 restrict 开关解析（缺省 true；显式
/// `"0"` = false——镜像主进程 `WorkspaceBoundary.restrict`，其余值视同
/// true：省 env 不含语义，跟 `NEMESISBOT_LEASE` 同族）。纯函数便于测试，
/// 不直接摸进程 env。
fn restrict_from_env(v: Option<&std::ffi::OsStr>) -> bool {
    v != Some(std::ffi::OsStr::new("0"))
}

/// 审计面日志树保护解析（缺省 true；显式 `"0"` = false——镜像 gateway
/// 侧 `WorkspaceBoundary.protect_log_tree`，其余值视同 true：省 env 不含
/// 语义，跟 `NEMESISBOT_EXECUTOR_RESTRICT` 同族）。纯函数便于测试，
/// 不直接摸进程 env。
fn protect_log_tree_from_env(v: Option<&std::ffi::OsStr>) -> bool {
    v != Some(std::ffi::OsStr::new("0"))
}

/// 实例治理配置树保护解析（BUG-20261213-049）：语义与
/// [`protect_log_tree_from_env`] 同族——env `NEMESISBOT_PROTECT_CONFIG_TREE`
/// 显式 "0" = false（项目会话形态），缺省/其余 = true。纯函数便于测试。
fn protect_config_tree_from_env(v: Option<&std::ffi::OsStr>) -> bool {
    v != Some(std::ffi::OsStr::new("0"))
}

/// 会话独立配置 overlay 守卫解析（项目会话独立配置分层装载批 2）：env
/// `NEMESISBOT_PROTECT_OVERLAY_CONFIG` 缺席 = None（无守卫，老网关 spawn
/// 的子进程字节不变）；在场 = Some(路径)——子进程围栏对同一文件装同款
/// 写删拒守卫（与 gateway 侧 `WorkspaceBoundary.protect_overlay_config`
/// 同根同语义，executor 分离形态下守卫两侧同根）。纯函数便于测试。
fn protect_overlay_config_from_env(v: Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    v.map(std::path::PathBuf::from)
}

/// exec deny 自定义词表解析（2026-11-08 接线激活）：gateway 侧只在
/// 自定义激活形态注入（`ExecutorChannel::env_pairs`），缺席 = None =
/// 内置默认词表（现状）。分隔符 `\x1f`（unit separator，regex 词表不含
/// 控制字符）。纯函数便于测试，不直接摸进程 env。
fn deny_patterns_from_env(v: Option<std::ffi::OsString>) -> Option<Vec<String>> {
    v.map(|raw| {
        raw.to_string_lossy()
            .split('\u{1f}')
            .filter(|p| !p.is_empty())
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
    })
    .filter(|patterns| !patterns.is_empty())
}

/// 工具循环（原 run() 主体）：注册共享工具集 + 选传输层。
async fn run_loop(workspace: &str) -> Result<()> {
    // Same registry the gateway builds — zero drift between local and remote
    // tool impls. Minimal config: only `workspace`; everything else None →
    // STAY tools (memory/cron/cluster_rpc/...) register as inert stubs that the
    // gateway never invokes (it only sends MOVE tool names over the wire).
    // （项目 home 收编）：围栏第二根从 env 透传
    // （`NEMESISBOT_EXECUTOR_EXTRA_ROOTS`）——项目会话开 executor 分离时，
    // 子进程围栏与主进程同根（第二根 = 项目 agent home），开关两侧行为
    // 不分裂。未设 = 单根旧行为（主 loop/工作流引擎字节不变）。
    let extra_roots = parse_extra_roots_env(std::env::var_os("NEMESISBOT_EXECUTOR_EXTRA_ROOTS"));
    // 读族专属放行根（goal 系统⑤镜像，2026-12-25 复审残留缺口修复）：
    // gateway 装配侧只在非空形态注入 `NEMESISBOT_EXECUTOR_READ_EXTRA_ROOTS`
    // （项目 loop 挂主 ws goals/ 读根——goal 轮注入要求 agent 重读
    // goals/{id}.goal.md 绝对路径）。子进程围栏读族认本根、写删族照旧
    // 不认（`WorkspaceBoundary.read_extra_roots` 语义同源），写面零扩大。
    // 缺席 = 空根旧行为（主 ws / 工作流引擎 / 老网关 spawn 字节不变）。
    // 此前恒空且注释误称「项目会话 executor 形态无 goal 轮注入」——与
    // goals_engine 注入侧（显式绝对路径 + session_key 路由，明说项目会话
    // 场景）矛盾；goal 绑定项目会话 + executor 分离时 gateway 侧放行、
    // 子进程拒读（两侧围栏不同根，F8 同族残留）。
    let read_extra_roots =
        parse_extra_roots_env(std::env::var_os("NEMESISBOT_EXECUTOR_READ_EXTRA_ROOTS"));
    // BUG 修复：围栏 restrict 镜像主进程边界开关（gateway 装配
    // 侧经 `NEMESISBOT_EXECUTOR_RESTRICT=0` 透传 false；env 未设/非 "0" =
    // true 旧行为——老网关 spawn 的子进程字节不变）。此前 restrict 恒 true
    // 写死，用户 `restrict_to_workspace=false` 在 executor 分离形态下被
    // 子进程围栏二次收紧（gateway 侧放行、这里仍拒写的分叉）。
    let restrict = restrict_from_env(std::env::var_os("NEMESISBOT_EXECUTOR_RESTRICT").as_deref());
    // 审计面日志树保护镜像（gateway 装配侧经 `NEMESISBOT_PROTECT_LOG_TREE=0`
    // 透传 false；env 未设/非 "0" = true 旧行为）。主 ws 形态恒 true（审计
    // 面不可被剥离执行的写工具触碰）；项目会话形态 root=项目目录——项目
    // 自身的 logs/（如 node 项目运行日志）是项目内容，gateway 侧项目装配
    // 传 false，两侧同相（不误伤开发期日志写入）。
    let protect_log_tree =
        protect_log_tree_from_env(std::env::var_os("NEMESISBOT_PROTECT_LOG_TREE").as_deref());
    // 实例治理配置树保护镜像（BUG-20261213-049）：env
    // `NEMESISBOT_PROTECT_CONFIG_TREE` 显式 "0" = false（项目会话形态，项目
    // 自身 config/ 是项目内容）；缺省 true（主 ws 形态，config/ 治理面不可
    // 被剥离执行的写工具触碰）。
    let protect_config_tree =
        protect_config_tree_from_env(std::env::var_os("NEMESISBOT_PROTECT_CONFIG_TREE").as_deref());
    // exec deny 自定义词表（gateway 透传；缺席 = 默认词表，与主进程一致）。
    let deny_patterns =
        deny_patterns_from_env(std::env::var_os("NEMESISBOT_EXECUTOR_DENY_PATTERNS"));
    // 知识库子进程重定向（天工系统 v1 第三轮横扫 2026-11-27）：gateway
    // 侧 env_pairs 经 `NEMESISBOT_EXECUTOR_KNOWLEDGE_CONFIG` 透传配置路径
    // ——子进程据此构造 KnowledgeHandle 接进工具注册，四文件工具的项目
    // 视角路径重定向在子进程真实发生（此前缺席 = 围栏放行了、重定向没
    // 发生：LLM 发项目视角路径、工具按字面路径 File not found）。缺席 =
    // 不重定向（老网关 spawn 的子进程字节不变）；配置路径指向的文件
    // 缺席/坏 JSON = handle 关闭态（与主进程同语义，fail-closed）。
    // per-call 与 persistent 子进程共用本函数——一处接线两链同治。
    let knowledge_config_path =
        std::env::var_os("NEMESISBOT_EXECUTOR_KNOWLEDGE_CONFIG").map(std::path::PathBuf::from);
    // 会话独立配置 overlay 守卫镜像（分层装载批 2）：gateway 侧只在项目
    // 形态注入 `NEMESISBOT_PROTECT_OVERLAY_CONFIG`（缺席 = None 无守卫，
    // 老 spawn 字节不变）。项目+executor 组合形态下 agent_home 在围栏
    // extra_roots 内，overlay 文件是围栏放行的自我提权点——子进程必须
    // 装同款守卫，开关一侧被绕即守卫失效。
    let protect_overlay_config =
        protect_overlay_config_from_env(std::env::var_os("NEMESISBOT_PROTECT_OVERLAY_CONFIG"));
    let cfg = SharedToolConfig {
        workspace: Some(workspace.to_string()),
        // 子进程侧同样设界——executor 工作区即边界根。
        // restrict 缺省 true（能被剥离执行的操作本就该只碰工作区），与
        // gateway 侧纵深防御一致（8 层管线已在 dispatch 前跑过）；显式
        // false = 主进程边界就是关的，子进程镜像同相（不更严也不更松）。
        workspace_boundary: Some(std::sync::Arc::new(
            nemesis_agent::loop_tools::WorkspaceBoundary {
                root: std::path::PathBuf::from(workspace),
                restrict,
                extra_roots,
                // editor 开关闸 v1 不接（子进程无开关通路）：None = 围栏按
                // 自身根/第二根判定，界外一律拒。executor 分离形态下本子进程
                // 围栏是这些文件操作的**第一道**围栏（gateway 侧
                // RemoteExecutorTool 纯转发不跑围栏；8 层管线/开关在 gateway
                // dispatch 照跑）——开关开着时审批层放行、这里仍拒（项目+
                // executor 组合形态的两层分叉，见 editor 围栏修复报告遗留）。
                editor_gate: None,
                // 目标系统文件保护（D-Q3）：子进程侧同样装守卫——被剥离
                // 执行的文件写仍不得触碰人配目标。root=executor 工作区
                // （主会话=主 ws，注册表可读；项目会话=项目目录，注册表
                // 缺席 → 空表 fail-open，该目录本无 goals 面，行为无害）。
                goals_guard: crate::goals::goals_engine::workspace_goals_guard(
                    std::path::Path::new(&workspace),
                ),
                // 审计面日志树保护：env 镜像（主 ws 形态=true 审计面不可
                // 触碰；项目会话形态=false 项目 logs/ 是项目内容）。
                protect_log_tree,
                // 实例治理配置树保护（BUG-20261213-049）：env 镜像（主 ws
                // 形态=true 治理面不可触碰；项目会话形态=false 项目 config/
                // 是项目内容）。
                protect_config_tree,
                // 会话独立配置 overlay 守卫镜像（分层装载批 2）：env 透传
                // 路径的精确文件写删拒（项目形态 Some；缺席 None 无守卫）。
                protect_overlay_config,
                // 读族专属放行根（goal 系统⑤）：主 ws 形态恒空（goals/
                // 本在 root 内）；项目形态经
                // `NEMESISBOT_EXECUTOR_READ_EXTRA_ROOTS` 镜像 gateway 侧
                // boundary 的 read_extra_roots（写删族照旧不认，见上方
                // 解析处注释）。
                read_extra_roots,
            },
        )),
        // 知识库重定向句柄（env 透传路径见上）：Some 时四文件工具注册进
        // with_knowledge 接线（registry boundary/防御双分支同源消费）。
        knowledge: knowledge_config_path
            .map(|p| std::sync::Arc::new(nemesis_agent::knowledge::KnowledgeHandle::new(p))),
        // /：executor 侧租约——gateway 在 spawn 前经
        // `NEMESISBOT_LEASE=1` 透传「主进程开了租约」（executor 子进程不
        // 读用户 config，装配语义由父进程钉死）。持有者名带本子进程 PID。
        workspace_lease: if std::env::var("NEMESISBOT_LEASE").as_deref() == Ok("1") {
            Some(std::sync::Arc::new(
                nemesis_agent::workspace_lease::WorkspaceLease::new(
                    std::path::Path::new(workspace),
                    &format!("executor:pid:{}", std::process::id()),
                ),
            ))
        } else {
            None
        },
        // exec 热读源（2026-11-20 C4 热生效语义）：父进程透传的
        // `NEMESISBOT_EXECUTOR_HOME` 下 config.json——子进程 ExecTool
        // 消费点现读 `tools.exec` 段（deny 词表 + max_timeout，与主进程
        // 同源同语义；env 词表透传降级为热读失败时的快照兜底）。home
        // 缺席（老网关 spawn / 测试直构）= None = 构造期值旧行为。
        exec_config_path: std::env::var_os("NEMESISBOT_EXECUTOR_HOME")
            .map(|h| std::path::PathBuf::from(h).join("config.json")),
        ..Default::default() // （..Default 含 exec_output_tx=None，2026-11-08）：executor 分离
                             // 路径 exec 不流式——子进程无 gateway 事件通道（哑执行，观测面在
                             // gateway 侧）；ToolOutput 流式只在主进程装配形态生效。
    };
    // deny 词表接线（默认词表形态 = Default 的 false/空 = registry 走
    // new 臂；自定义激活形态 = 显式传入，registry 走 new_with_config 臂——
    // 与主进程同源）。
    let cfg = if let Some(patterns) = deny_patterns {
        SharedToolConfig {
            exec_deny_custom_enabled: true,
            exec_deny_custom_patterns: patterns,
            ..cfg
        }
    } else {
        cfg
    };
    let tools: HashMap<String, Box<dyn Tool>> = register_shared_tools(&cfg);
    debug!("[executor] registered {} tools", tools.len());

    // 幂等账（journal）。persistent 模式（NEMESISBOT_EXECUTOR_AGENT_ID
    // 在场）才启用——per-call 子进程每次一调用即退，账本无意义，保持 v1
    // 行为零变化。
    let mut journal = journal::Journal::open(Path::new(workspace));

    // Transport: named pipe if the gateway gave us one, else stdio (Layer 1).
    // 两路共用同一传输循环（BUG-20261124-039 收敛）：错误语义单点——EOF=
    // 干净退出、读错误/写失败=Err 上抛（修复前 stdio 分支静默吞错，与
    // pipe 分支 loud 语义漂移）。
    #[cfg(windows)]
    if let Ok(pipe_name) = std::env::var("NEMESISBOT_EXECUTOR_PIPE") {
        let stream = nemesis_agent::executor_pipe::connect_client(&pipe_name)
            .await
            .context("connect executor pipe")?;
        debug!("[executor] connected to pipe {pipe_name}");
        return transport_loop(stream, &tools, &mut journal).await;
    }

    transport_loop(
        JoinRw(tokio::io::stdin(), tokio::io::stdout()),
        &tools,
        &mut journal,
    )
    .await
}

// ---------------------------------------------------------------------------
// 用户态沙盒（feature 门控 —— trim 构建回退无盒 + warn）
// ---------------------------------------------------------------------------
#[cfg(feature = "sandbox")]
mod userland {
    use std::path::Path;
    use std::sync::Arc;

    use anyhow::{Context, Result};
    use nemesis_sandbox::backend::{self, BackendForm, Enforcement, SandboxBackend, SandboxConf};

    // 拒绝台账钩子是 exec_worker 顶层的兄弟模块，这里
    // 引入后在 engage / reexec 各失败臂直接记账。
    use crate::exec_worker::sandbox_denial;

    /// engage() 的结果。`Debug`：测试里 `expect_err` 需要 Ok 侧 Debug。
    #[derive(Debug)]
    pub enum Outcome {
        /// 继续（Plain 路径 / 自装完成 / 降级完成）。
        Continue,
        /// re-exec 代理已完成整个会话（盒内实例退出）；携带其退出状态。
        ReexecDone(std::process::ExitStatus),
    }

    /// 纯决策（单测覆盖）：标记与后端形态 → 执行路径。
    pub fn plan(sandbox_marker: bool, already_boxed: bool, form: Option<BackendForm>) -> Plan {
        if already_boxed || !sandbox_marker {
            return Plan::Plain;
        }
        match form {
            Some(BackendForm::SelfApply) => Plan::SelfApply,
            Some(BackendForm::WrapCommand) => Plan::WrapReexec,
            None => Plan::Plain,
        }
    }

    /// 三条路径：直接循环 / 自装 / re-exec 进盒。
    #[derive(Debug, PartialEq, Eq)]
    pub enum Plan {
        Plain,
        SelfApply,
        WrapReexec,
    }

    /// 沙盒介入点（executor 专用线程上调用）。默认降级语义 = warn + 无盒
    /// 继续、永不因沙盒失败而 Err（验收「Landlock 不可用降级无盒+warn
    /// 不崩」）。Err 出口有三：
    /// 1. re-exec 的进程层失败（spawn 不起来 = 代理模式根本没法跑）；
    /// 2. ** 严格模式**（`executor.strict=true`）：无可用后端 / 自装失败
    ///    时改判为 Err（fail-closed 拒绝）——gateway 侧闸门已在 spawn 前拒
    ///    绝过一遍，这里是子进程侧的第二道防线（防两边探测结果分叉，如
    ///    bwrap 在闸门过后、子进程启动前的窗口里被卸载）。
    /// 3. **意图不可证实**（BUG-20261129-026）：config.json 读失败/损坏，
    ///    `executor.strict` 无法证实时同样拒绝（fail-closed）——读失败
    ///    不得回落 false 继续降级（034/019 裁纪律）。
    ///    注意 **Partial 强制不算失败**（规则已装、有能力缺口如 landlock 不
    ///    覆盖网络）——严格模式保证「有盒」，不保证「盒无能力缺口」，缺口
    ///    照旧 warn + 状态页如实展示。
    ///
    /// `spawn_fenced`（三轮复查根修）：`NEMESISBOT_SANDBOX_BACKEND=workspace-
    /// dacl` 时为 true——gateway 已以 write-restricted 受限令牌 spawn 本进程，
    /// 内核写围栏在 spawn 时即成立（nemesis-sandbox token.rs）。此时
    /// Plan::Plain（无用户态后端可选，auto 不回落实验档）**不再触发 strict
    /// 拒绝也不报「unsandboxed」**：strict 要的是「不在无盒状态跑命令」，
    /// 该实质已满足；否则 dacl+strict 组合会被「无用户态后端」虚假全拒
    /// （用户视角围栏明明活着）。backend="acl" 显式选装的叠加层（SelfApply）
    /// 不受影响——那是另一条 arm，其 strict fail-closed 语义保留。
    pub fn engage(workspace: &str, home: Option<&Path>, spawn_fenced: bool) -> Result<Outcome> {
        // strict 裁决面（BUG-20261129-026）：`Some(Some(true))` = 显式
        // strict；`Some(Some(false))` = 显式 off / 键缺席（默认档）；
        // `Some(None)` = config 读失败/损坏——意图不可证实，按保守拒绝；
        // 外层 `None` = 无 home（无 config 面，测试/裸构造）——维持 lenient
        // 默认（字节不变）。
        let strict = home.map(backend::read_executor_strict);
        // 先读网络要求再选后端——禁网 + bwrap 可用 → 选
        // bwrap（unshare-net 真禁网）；landlock 仅在允许网络或无 bwrap 时
        // 上岗（降级时 apply_to_self 的 gaps 仍诚实标注网络缺口）。
        let allow_network = home
            .map(backend::read_executor_allow_network)
            .unwrap_or(false);
        let detected = backend::detect_backend(allow_network);
        // Windows 无平台默认后端（Sandboxie 盒路径不经
        // userland engage）——**显式 `executor.backend = "acl"`** 且本机可用
        // 时 AclBackend（用户态完整性围栏，恒 Partial）opt-in 上岗。auto/
        // sandboxie/未知一律维持 None：auto 档不回落用户态实验档（默认行为
        // 字节不变—— 全量回归实证 auto 回落会让既有 executor
        // 子进程测试的「无盒 warn」静默变成「真实装围栏」，strict 语义也被
        // 改写），显式钉 acl 才启用。
        #[cfg(all(target_os = "windows", feature = "sandbox"))]
        let detected = detected.or_else(|| {
            let choice = home
                .map(backend::read_executor_backend)
                .unwrap_or(backend::ExecutorBackendChoice::Auto);
            if !matches!(choice, backend::ExecutorBackendChoice::Acl) {
                return None;
            }
            let acl = backend::AclBackend::new();
            match acl.availability() {
                backend::Availability::Unavailable(_) => None,
                _ => Some(Arc::new(acl) as Arc<dyn SandboxBackend>),
            }
        });
        let form = detected
            .as_ref()
            .map(|b: &Arc<dyn SandboxBackend>| b.form());
        match plan(true, false, form) {
            Plan::Plain => {
                if spawn_fenced {
                    // workspace-dacl：write-restricted 令牌在 spawn 时已把内核
                    // 写围栏装上（gateway 铸造 + CreateProcessAsUserW，本进程
                    // 无法自证但 env 标签由可信父进程注入）——不是
                    // 「unsandboxed」。用户态层未选装不构成 strict 拒绝理由，
                    // 也不再打「running unsandboxed」误导 warn。
                    tracing::info!(
                        "[executor] spawn-time workspace-dacl fence active (write-restricted \
                         token); no userland layer selected — continuing"
                    );
                    return Ok(Outcome::Continue);
                }
                if strict == Some(Some(true)) {
                    let reason = "no userland sandbox backend is available on this system";
                    sandbox_denial::record(
                        "none",
                        "sandbox_engage_refused",
                        workspace,
                        reason,
                        true,
                        workspace,
                    );
                    anyhow::bail!(
                        "strict mode (fail-closed): executor.sandbox is on but {} — \
                         refusing to run unsandboxed",
                        reason
                    );
                }
                if strict == Some(None) {
                    // BUG-20261129-026：config 读失败/损坏 = strict 意图不可
                    // 证实——按保守拒绝（fail-closed），不回落 false 继续
                    // 降级（034/019 裁纪律：读失败不得回落默认值继续降级）。
                    let reason = "executor.strict intent cannot be verified (config.json \
                                  unreadable or corrupt)";
                    sandbox_denial::record(
                        "none",
                        "sandbox_engage_refused",
                        workspace,
                        reason,
                        true,
                        workspace,
                    );
                    anyhow::bail!(
                        "strict mode (fail-closed): executor.sandbox is on but {} — \
                         refusing to run unsandboxed",
                        reason
                    );
                }
                tracing::warn!(
                    "[executor] no userland sandbox backend on this system — running \
                     unsandboxed (executor.sandbox stays honoured for Windows Sandboxie)"
                );
                Ok(Outcome::Continue)
            }
            Plan::SelfApply => {
                let backend = detected.expect("form Some implies backend Some");
                let conf = SandboxConf::for_executor(Path::new(workspace), allow_network);
                match backend.apply_to_self(&conf) {
                    Ok(Enforcement::Full) => {
                        sandbox_denial::mark_backend_engaged(backend.name());
                        tracing::info!(
                            "[executor] userland sandbox '{}' fully enforced (writable: {})",
                            backend.name(),
                            workspace
                        )
                    }
                    Ok(Enforcement::Partial(gaps)) => {
                        // Partial = 规则已装上（缺口如禁网不可强制）——沙盒
                        // engaged，dispatch 侧拒绝分类照常记台账。
                        sandbox_denial::mark_backend_engaged(backend.name());
                        tracing::warn!(
                            "[executor] userland sandbox '{}' PARTIAL (rules applied with \
                             gaps): {gaps:?}",
                            backend.name()
                        )
                    }
                    Err(err) => {
                        // BUG-20261129-026：`Some(None)`（config 读失败/损坏，
                        // strict 意图不可证实）与 `Some(Some(true))` 同向保守
                        // 拒绝；`Some(Some(false))` / `None`（无 config 面）
                        // 维持既有 lenient（字节不变）。
                        if strict == Some(Some(false)) || strict.is_none() {
                            tracing::warn!(
                                "[executor] userland sandbox '{}' apply failed: {err} — \
                                 running unsandboxed",
                                backend.name()
                            );
                        } else {
                            sandbox_denial::record(
                                backend.name(),
                                "sandbox_engage_refused",
                                workspace,
                                &err,
                                true,
                                workspace,
                            );
                            if strict == Some(None) {
                                anyhow::bail!(
                                    "strict mode (fail-closed): executor.strict intent \
                                     cannot be verified (config.json unreadable or corrupt); \
                                     userland sandbox '{}' apply failed: {err} — refusing \
                                     to run unsandboxed",
                                    backend.name()
                                );
                            }
                            anyhow::bail!(
                                "strict mode (fail-closed): userland sandbox '{}' apply \
                                 failed: {err} — refusing to run unsandboxed",
                                backend.name()
                            );
                        }
                    }
                }
                Ok(Outcome::Continue)
            }
            Plan::WrapReexec => {
                let backend = detected.expect("form Some implies backend Some");
                let conf = SandboxConf::for_executor(Path::new(workspace), allow_network);
                reexec_wrapped(backend, conf, workspace)
            }
        }
    }

    /// re-exec 自身进盒（bwrap / sandbox-exec）：外层进程退化为 stdio 代理，
    /// 工具全在盒内实例里跑。gateway 的 stdio 协议原样透传。
    fn reexec_wrapped(
        backend: Arc<dyn SandboxBackend>,
        conf: SandboxConf,
        workspace: &str,
    ) -> Result<Outcome> {
        let exe = std::env::current_exe().context("resolve current exe for re-exec")?;
        let mut inner = std::process::Command::new(&exe);
        // env 继承自本进程（gateway 给的 ROLE/WORKSPACE/SANDBOX 都在）；
        // REEXEC 防环（盒内实例见到它就跳过沙盒介入）。：盒内实例的
        // dispatch 靠这个键知道「自己在哪个后端里」（台账 backend 字段）。
        inner.env("NEMESISBOT_EXECUTOR_REEXEC", "1");
        inner.env("NEMESISBOT_SANDBOX_BACKEND", backend.name());
        let mut wrapped = backend
            .wrap_command(&conf, &inner)
            .map_err(|e| anyhow::anyhow!("wrap executor with {}: {e}", backend.name()))?;
        wrapped
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit());
        let mut child = wrapped
            .spawn()
            .with_context(|| format!("spawn {}-wrapped executor", backend.name()))?;
        tracing::info!(
            "[executor] re-exec'd into {} sandbox (stdin/stdout proxied)",
            backend.name()
        );

        let mut inner_stdin = child.stdin.take().expect("piped inner stdin");
        let mut inner_stdout = child.stdout.take().expect("piped inner stdout");
        let t_in = std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin(), &mut inner_stdin);
        });
        let t_out = std::thread::spawn(move || {
            let _ = std::io::copy(&mut inner_stdout, &mut std::io::stdout());
            let _ = std::io::Write::flush(&mut std::io::stdout());
        });

        let _ = t_in.join();
        let status = child.wait().context("wait wrapped executor")?;
        let _ = t_out.join();
        if !status.success() {
            // 盒内实例非零退出（bwrap 包装层拒绝/失败）记台账。此时本
            // 进程只是 stdio 代理、无法把结构化错误回注 gateway → 模型不可见。
            sandbox_denial::record(
                backend.name(),
                "executor_reexec_failed",
                workspace,
                &format!("wrapped executor exit: {status}"),
                false,
                workspace,
            );
        }
        Ok(Outcome::ReexecDone(status))
    }
}

// ---------------------------------------------------------------------------
// 沙盒拒绝台账钩子（sandbox feature 门控——trim 构建无
// 沙盒 → 无台账面）。核心语义见 nemesis_sandbox::denial 模块文档。
// ---------------------------------------------------------------------------
#[cfg(feature = "sandbox")]
mod sandbox_denial {
    use nemesis_sandbox::denial;

    /// engage 成功装上后端时标记（SelfApply 同进程路径专用；盒内实例一律走
    /// env 注入后端名——bwrap reexec / Windows 真盒都是，见
    /// [`active_backend_label`]）。
    static ENGAGED_BACKEND: std::sync::OnceLock<String> = std::sync::OnceLock::new();

    pub(super) fn mark_backend_engaged(name: &str) {
        let _ = ENGAGED_BACKEND.set(name.to_string());
    }

    /// 当前沙盒后端标签（engaged 才有）：landlock 自装 = engage 标记；盒内
    /// 实例 = env 注入的后端名（bwrap reexec / Windows 真盒 Start.exe wrap
    /// 时由 gateway 注入 `sandboxie`——标签证据化，见 remote_executor_tool
    /// 的 spawn_and_call_pipe）。**不再从 `NEMESISBOT_EXECUTOR_PIPE` 推断**：
    /// PIPE 只是传输通道选择，无盒 PIPE 传输（transport test / 降级装配）下
    /// 推断出的 "sandboxie" 是冒标——会把普通错误误记进沙盒拒绝台账。
    /// None = 无沙盒 → 工具错误与沙盒无关，不记台账不改写文案。
    pub(crate) fn active_backend_label() -> Option<String> {
        if let Some(b) = ENGAGED_BACKEND.get() {
            return Some(b.clone());
        }
        std::env::var("NEMESISBOT_SANDBOX_BACKEND")
            .ok()
            .filter(|s| !s.is_empty() && s != "none")
    }

    /// 记一条到台账（append 失败 = warn 放行，永不阻断工具执行/退出路径）。
    pub(super) fn record(
        backend: &str,
        op: &str,
        target: &str,
        reason: &str,
        model_visible: bool,
        workspace: &str,
    ) {
        let rec = denial::new_record(backend, op, target, reason, model_visible);
        if let Err(e) = denial::append_denial(std::path::Path::new(workspace), &rec) {
            tracing::warn!("[executor] sandbox denial ledger append failed (ignored): {e}");
        }
    }

    /// 工具错误出口（dispatch Err 臂调用）：沙盒 engaged 且错误长得像沙盒
    /// 拒绝 → 记台账 + 改写为面向模型的可自纠文案；否则原样返回（普通
    /// 工具错误不记台账、不换文案）。
    pub(crate) fn on_tool_error(tool: &str, args: &str, error: &str) -> String {
        let Some(backend) = active_backend_label() else {
            return error.to_string();
        };
        if !denial::looks_like_denial(error) {
            return error.to_string();
        }
        let workspace = std::env::var("NEMESISBOT_EXECUTOR_WORKSPACE").unwrap_or_default();
        let target = denial::preview_target(args);
        record(&backend, tool, &target, error, true, &workspace);
        denial::model_facing_text(&backend, tool, &target, error, &workspace)
    }
}

/// 读+写合一适配器：stdio 是两个独立对象（Stdin/Stdout），统一传输循环
/// 需要「一个同时实现 AsyncRead+AsyncWrite 的东西」（pipe 流天然两者
/// 兼备）。委托全部走 `get_mut`（Self: Unpin 由两个泛型参数的 Unpin
/// bound 保证），零 unsafe 投影。
struct JoinRw<R, W>(R, W);

impl<R: AsyncRead + Unpin, W: Unpin> AsyncRead for JoinRw<R, W> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        std::pin::Pin::new(&mut this.0).poll_read(cx, buf)
    }
}

impl<R: Unpin, W: AsyncWrite + Unpin> AsyncWrite for JoinRw<R, W> {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.get_mut().1).poll_write(cx, buf)
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().1).poll_flush(cx)
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().1).poll_shutdown(cx)
    }
}

/// 统一传输循环（pipe 与 stdio 两路共用，BUG-20261124-039 收敛）：错误
/// 语义单点——EOF（对端关流）= 干净退出；读错误 = Err 上抛；写失败 =
/// Err 上抛。修复前 stdio 分支把读错误静默吞成干净退出（`while let Ok`）、
/// 写失败 `let _` 丢弃，而 pipe 分支一直 loud——同一进程两种传输两种
/// 语义，模块头部「two transports, zero implementation drift」自述被
/// 打破。执行体异常死亡（读错误/写失败）时非零退出 + stderr 线索随
/// gateway 侧「executor child exited without a response (exit=…)」诊断
/// 出境；静默吞掉时 gateway 只看到「无响应 + exit 0」。进程边界 IO
/// 静默死亡家族（BUG-20261124-038）残面：038 横向排查只扫了「子进程
/// stdout → 我们读」方向，这里是「gateway stdin → 子进程读」的另一半。
async fn transport_loop<R: AsyncRead + AsyncWrite + Unpin + Send>(
    stream: R,
    tools: &HashMap<String, Box<dyn Tool>>,
    journal: &mut journal::Journal,
) -> Result<()> {
    // BufReader 必须活过整个循环：内部缓冲跨请求保留（每请求新建 reader 会
    // 把缓冲里已收到的后续请求字节随旧 reader 一起丢弃——多行一次到达时
    // 请求被吞）。读走 read_line_bounded（MAX_FRAME_BYTES 帧闸，与宿主读侧
    // read_response / guest serve_stream 同源），写经 get_mut 穿透借用同一
    // stream。
    let mut reader = BufReader::new(stream);
    loop {
        // BUG-20261226-034：带帽帧读替代裸 read_line（无界积累）；Overflow
        // = 协议失步，回会话级错误后收尾（对齐 guest serve_stream）。
        let bounded = match read_line_bounded(&mut reader).await {
            Ok(b) => b,
            Err(e) => return Err(anyhow::anyhow!("transport read: {e}")),
        };
        let line = match bounded {
            BoundedLine::Eof => return Ok(()), // peer closed → exit cleanly
            // 尾部 `\n`/`\r` 已剥（crate 契约与旧 trim 对齐）。
            BoundedLine::Line(line) => line,
            BoundedLine::Overflow => {
                // 帧超限 = 协议失步（不 drain——续读只是给对端白嫖带宽）：
                // 回一行会话级错误（空 call_id + ok=false，gateway 侧
                // read_response 的 carve-out 形态）后干净收尾，对齐 guest
                // serve_stream 的 Overflow 臂。
                tracing::warn!(
                    "[executor] request frame exceeds MAX_FRAME_BYTES ({MAX_FRAME_BYTES}); closing transport"
                );
                let mut err = serialize_response(&ExecutorResponseWire::error(&format!(
                    "request frame exceeds MAX_FRAME_BYTES ({MAX_FRAME_BYTES}); line protocol desynced, closing"
                )));
                err.push('\n');
                let stream = reader.get_mut();
                stream
                    .write_all(err.as_bytes())
                    .await
                    .context("transport write")?;
                stream.flush().await.context("transport flush")?;
                return Ok(());
            }
        };
        // 空行跳过（对齐 guest serve_stream：对端拆写/粘包容错——空行不是
        // 请求，回错误行只会喂出噪声循环）。
        if line.is_empty() {
            continue;
        }
        let resp_line = serve_line(&line, tools, journal).await;
        let stream = reader.get_mut();
        stream
            .write_all(resp_line.as_bytes())
            .await
            .context("transport write")?;
        stream.flush().await.context("transport flush")?;
    }
}

/// 服务一行请求（pipe/stdio 两个传输调用点共用 transport_loop 的协议主体）：
/// 解析 → journal replay 命中
/// 回缓存行 → 未决意图分类（两相账）→ dispatch → （v2 请求）intent
/// 记账 → journal 记账 → 序列化响应行。返回值恒带换行。
async fn serve_line(
    line: &str,
    tools: &HashMap<String, Box<dyn Tool>>,
    journal: &mut journal::Journal,
) -> String {
    // 行级解析失败（坏 JSON）：call_id 提不出来，replay 与记账都无从谈起，
    // 直接回 v1 形态错误行（transport 层损坏行的语义归 gateway 侧判定）。
    let req: ExecutorRequestOwned = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(e) => {
            let mut err_line = serialize_response(&ExecutorResponseWire::error(&format!(
                "bad request line: {e}"
            )));
            err_line.push('\n');
            return err_line;
        }
    };

    // 幂等 replay：call_id 在完成账 → 该调用曾在先前进程内**执行完成**
    // （journal 只在执行完成后记账），直接回缓存结果，不重复执行——
    // 杀进程/杀 gateway 语义对齐 kill -9：已提交且完成的调用 at-most-once。
    if let Some(cached) = journal.lookup(&req.call_id) {
        debug!("[executor] journal replay hit: call_id={}", req.call_id);
        let mut cached = cached.to_string();
        cached.push('\n');
        return cached;
    }

    // 两相账 replay 分类：intent 在账而完成不在 = 上次尝试结果未知
    // （进程在完成记账前中断，副作用可能已发生）。只读白名单安全重执行；
    // 其余诚实回错并**把错误记为完成账**——supervisor 后续按原 call_id 重发
    // 回缓存错误（不重复尝试），模型以新 call_id 显式重试 = 副作用只发生
    // 一次。诚实边界：外部副作用的物理 exactly-once 不存在（需业务幂等键），
    // 账本交付的是 outcome-unknown 诚实化，不是虚假的恰好一次。
    if let Some(pending_tool) = journal.pending_intent(&req.call_id)
        && !is_readonly_replayable(pending_tool)
    {
        debug!(
            "[executor] journal pending intent (outcome unknown): call_id={} tool={pending_tool}",
            req.call_id
        );
        let err = ExecutorResponseWire {
            v: if req.v == nemesis_agent::executor_transport::PROTOCOL_V2 {
                nemesis_agent::executor_transport::PROTOCOL_V2
            } else {
                0
            },
            call_id: req.call_id.clone(),
            ok: false,
            result: String::new(),
            error: format!(
                "上次尝试结果未知（可能已执行，进程在完成记账前中断），勿盲重试；如需重试请以新 call_id 显式发起 (tool: {pending_tool})"
            ),
        };
        let err_line = serialize_response(&err);
        journal.record(&err_line);
        let mut err_line = err_line;
        err_line.push('\n');
        return err_line;
    }

    // 两相账第一相：dispatch 前记意图（崩溃窗口 = 意图在账而完成不在 →
    // 重启后 replay 分类可判「结果未知」）。（二轮复评）：意图未可靠落盘
    // （存储故障/账本不可信）且工具非只读 = 拒绝执行——持久保护缺席时危险
    // 工具不得继续，否则执行体重启后 intent 随内存蒸发、「结果未知」保护
    // 失效。只读白名单照常放行（可用性取舍：读不改状态，最坏 = 重启后重读
    // 一次）。拒绝本身记为完成账（内存 admit）——同 call_id 重发回缓存错误
    // 不重复尝试；此时无副作用发生，重启后以新 call_id 重试安全。
    let intent_durable = journal.record_intent(&req.call_id, &req.tool);
    if !intent_durable && !is_readonly_replayable(&req.tool) {
        let err = ExecutorResponseWire {
            v: if req.v == nemesis_agent::executor_transport::PROTOCOL_V2 {
                nemesis_agent::executor_transport::PROTOCOL_V2
            } else {
                0
            },
            call_id: req.call_id.clone(),
            ok: false,
            result: String::new(),
            error: "意图落盘失败（执行体账本存储故障），有副作用工具拒绝执行；修复存储后以新 call_id 显式重试".to_string(),
        };
        let err_line = serialize_response(&err);
        journal.record(&err_line);
        let mut err_line = err_line;
        err_line.push('\n');
        return err_line;
    }

    let resp = dispatch(tools, req).await;
    let resp_line = serialize_response(&resp);
    // 记账先于回线：crash 窗口落在「已记账未回线」时，supervisor replay
    // 能拿到缓存结果（at-most-once 的关键排序）；反向排序会变成
    // 「回线成功但账没记」→ replay 重执行 → 双执行。
    journal.record(&resp_line);
    let mut resp_line = resp_line;
    resp_line.push('\n');
    resp_line
}

/// 崩溃重放可安全重执行的只读白名单（保守子集：纯读取、无副作用——
/// 执行失败最坏代价是重读一次）。**不在册 = 一律 outcome-unknown 诚实报错**；
/// 新成员须显式评估加入，不许「看起来无害」顺手放行。
const READONLY_REPLAYABLE: &[&str] = &["read_file", "list_dir", "grep"];

fn is_readonly_replayable(tool: &str) -> bool {
    READONLY_REPLAYABLE.contains(&tool)
}

fn serialize_response(resp: &ExecutorResponseWire) -> String {
    serde_json::to_string(resp).unwrap_or_else(|_| {
        r#"{"ok":false,"result":"","error":"response serialize failed"}"#.to_string()
    })
}

/// Dispatch one parsed request to the tool registry. 所有臂（含 bad context /
/// unknown tool 错误）都按请求的协议版本回响应——v2 请求恒回显 call_id，
/// 否则 gateway 侧 `read_response` 的 call_id 校验会把子进程的干净错误判成
/// protocol 串话。
async fn dispatch(
    tools: &HashMap<String, Box<dyn Tool>>,
    req: ExecutorRequestOwned,
) -> ExecutorResponseWire {
    // 先拆解出协议头（v/call_id）再消费 context/args/tool——context 会被
    // from_value move，协议头要活到所有错误臂。
    let ExecutorRequestOwned {
        v,
        call_id,
        tool,
        args,
        context,
    } = req;
    // 响应的 v 字段：v2 请求回 v2（协议对齐），v1 请求回 0（不写键——响应
    // 字节与历史一致）。
    let resp_v = if v == nemesis_agent::executor_transport::PROTOCOL_V2 && !call_id.is_empty() {
        nemesis_agent::executor_transport::PROTOCOL_V2
    } else {
        0
    };
    let respond = |error: String| ExecutorResponseWire {
        v: resp_v,
        call_id: call_id.clone(),
        ok: false,
        result: String::new(),
        error,
    };

    // Reconstruct RequestContext (async_callback is `#[serde(skip)]` → None).
    let ctx: RequestContext = match serde_json::from_value(context) {
        Ok(c) => c,
        Err(e) => return respond(format!("bad context: {e}")),
    };

    let Some(tool_impl) = tools.get(&tool) else {
        return respond(format!("unknown tool: {tool}"));
    };

    match tool_impl.execute(&args, &ctx).await {
        Ok(result) => ExecutorResponseWire {
            v: resp_v,
            call_id,
            ok: true,
            result,
            error: String::new(),
        },
        Err(error) => {
            // 沙盒 engaged 且错误长得像沙盒拒绝 → 记台账 +
            // 改写为面向模型的可自纠文案；普通错误原样透传（trim 构建无沙盒
            // → 无台账面，feature 门控）。
            #[cfg(feature = "sandbox")]
            let error = sandbox_denial::on_tool_error(&tool, &args, &error);
            respond(error)
        }
    }
}

#[cfg(test)]
mod tests;
