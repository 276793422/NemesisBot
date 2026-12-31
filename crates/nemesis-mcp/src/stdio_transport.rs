//! MCP stdio transport.
//!
//! Implements the `Transport` trait for subprocess-based communication using
//! newline-delimited JSON-RPC over stdin/stdout, as defined by the MCP
//! specification.

use async_trait::async_trait;
use std::process::Stdio;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::time::{Duration, timeout};

use crate::transport::{
    Transport, TransportError, TransportRequest, TransportResponse, server_request_reply,
};

// ---------------------------------------------------------------------------
// StdioTransport
// ---------------------------------------------------------------------------

/// Stdio-based MCP transport.
///
/// Spawns a child process and communicates via its stdin/stdout using
/// newline-delimited JSON-RPC messages.
pub struct StdioTransport {
    /// Command to execute.
    command: String,
    /// Arguments to pass to the command.
    args: Vec<String>,
    /// Environment variables ("KEY=VALUE").
    env: Vec<String>,
    /// The spawned child process.
    child: Option<Child>,
    /// Write handle to child's stdin (protected by mutex for concurrent sends).
    stdin: Option<Mutex<tokio::process::ChildStdin>>,
    /// 读 handle 到 child 的 stdout（protected by mutex for sequential reads）。
    /// BUG-20261231-023：包一层消费计数（[`CountingBufReader`]）——send 读
    /// 循环的取消哨（[`ReadCancelGuard`]）靠「取消时消费计数是否前进」区分
    /// 半行残留（流失步）与零消费取消（流干净可续用）。
    stdout: Option<Mutex<CountingBufReader<BufReader<tokio::process::ChildStdout>>>>,
    /// Whether the transport is currently connected.
    connected: bool,
    /// 浏览器 profile 显式覆盖（gateway agent loop 装配经 McpManager
    /// 注入；None = 连接时回落进程 env `NEMESISBOT_BROWSER_PROFILE`——执行体
    /// 子进程上下文标记）。
    browser_profile: Option<String>,
    /// 注入 opt-in 闸（server 配置 `browser_profile`）。false = 永不
    /// 注入（普通 MCP 零变化）；裸 `new()` 构造恒 false（一次性探测不塞
    /// 身份）。
    browser_profile_opt_in: bool,
    /// BUG-20261107-012：写阶段帧脏标记。send 的写阶段（write_all+flush）
    /// 被调用方取消（外层 tokio timeout drop future——注册路径 adapter 外层
    /// 超时恒小于本 transport 内层超时，BUG-20261105-037 的内层写超时断链
    /// 在该路径不可达）时，请求行可能只落了一半、管道帧已脏而断链不触发。
    /// 写开始置 true、正常返回臂显式复位；取消 = 复位不执行 = 残留，下一
    /// 次 send 开头检测到即诚实断链，绝不往半行残留后追写下一条请求。
    /// connect() 重建子进程时复位（新管道帧干净）。
    write_interrupted: bool,
    /// BUG-20261231-023：读阶段半行残留标记。send 的读循环被取消（外层
    /// adapter timeout drop 整个 future，或内层 deadline 打断单次行读）时，
    /// `nemesis_utils::line_cap::read_line_capped` 非 cancel-safe（其文档
    /// 明写消费方义务「取消后自行处置连接」）：已离开缓冲进入局部 buf 的
    /// 字节随 future 丢弃、游标停在行中——流
    /// 失步。取消哨 [`ReadCancelGuard`] 在 Drop 时比对消费计数：相对最后
    /// 一次**完整行读**有前进 = 半行残留 → 置本标记 → 下一次 send 入口
    /// 诚实断链；零前进（纯等待取消/行间取消）= 流干净，不置（不误伤
    /// bug012_outer_cancel_during_read 钉死的零消费续用契约）。connect()
    /// 重建子进程时复位。
    read_interrupted: bool,
    /// BUG-20261123-037：子进程工作目录锚点（gateway agent loop 装配经
    /// McpManager 注入 workspace 根）。None = 继承进程 cwd（旧行为）——
    /// gateway 部署形态 cwd 不可预测（终端=启动目录 / 托盘自启=system32），
    /// 用户配置的相对路径命令（`python ./server.py`）随部署形态漂移。
    /// Some = `connect()` spawn 时显式 `current_dir`（与 cc_hooks/exec
    /// 工具「用户脚本 cwd 锚 workspace」家族纪律同源）。
    cwd: Option<std::path::PathBuf>,
    /// B70：服务器工具目录变更旗标。读循环扫到
    /// `notifications/tools/list_changed` 通知行置位（见 trait 默认方法
    /// 注释——通知行在管道里等下一次请求的读循环消费）；client 每请求
    /// 往返后经 `take_tools_changed` 取走清零。无锁：单写者（读循环）+
    /// 单读者（client 轮询，恒在 send 返回后），Relaxed 够用。
    tools_changed: std::sync::atomic::AtomicBool,
}

impl StdioTransport {
    /// Create a new stdio transport for the given command.
    ///
    /// The subprocess is not started until `connect()` is called.
    pub fn new(command: impl Into<String>, args: Vec<String>, env: Vec<String>) -> Self {
        let command = command.into();
        Self {
            // BUG-20261206-072：`~` 前缀命令路径构造期展开（154 单一真相源）。
            command: nemesis_config::expand_tilde(&command)
                .to_string_lossy()
                .to_string(),
            args,
            env,
            child: None,
            stdin: None,
            stdout: None,
            connected: false,
            browser_profile: None,
            browser_profile_opt_in: false,
            write_interrupted: false,
            read_interrupted: false,
            cwd: None,
            tools_changed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// 设置子进程工作目录锚点（装配期一次性注入；None = 继承进程 cwd 旧行为）。
    pub fn with_cwd(mut self, cwd: Option<std::path::PathBuf>) -> Self {
        self.cwd = cwd;
        self
    }

    /// Create from a `ServerConfig`（profile 走进程 env 回落——一次性探测
    /// 与执行体子进程上下文形态）。
    pub fn from_config(config: &crate::types::ServerConfig) -> Self {
        Self::from_config_with_profile(config, None)
    }

    /// 从配置构造 + 显式 per-agent profile 覆盖（gateway agent loop
    /// 装配路径——共享 gateway 进程 env 无法 per-agent）。opt-in 闸仍来自
    /// 配置（`browser_profile: false` 的 server 即使给了显式目录也不注入）。
    pub fn from_config_with_profile(
        config: &crate::types::ServerConfig,
        profile: Option<String>,
    ) -> Self {
        let mut t = Self::new(&config.command, config.args.clone(), config.env.clone());
        t.browser_profile_opt_in = config.browser_profile;
        t.browser_profile = profile;
        t
    }
}

/// vault：解析 "KEY=VALUE" 列表中可含引用的 VALUE
/// （vault:/env:/yaml: 前缀经 nemesis-config 全局解析器现查；字面量原样）。
/// 解析失败的变量跳过（error! 带键名与根因），其余原序返回。
///
/// 语法规则单一权威 =
/// `nemesis_config::validate_mcp_env_line`（CLI `mcp add` 写入面与
/// Dashboard server.add·update 同源）——非法行 loud WARN + 跳过（原文不
/// 落日志），不再静默丢弃（此前无 `=` 的行无声消失，用户以为变量已注入）；
/// 值部 trim 后解析（与 headers 侧 `resolved_header_pairs` 对齐，写入面
/// 校验同款 trim-后检查）。
pub(crate) fn resolved_env(env: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(env.len());
    for pair in env {
        if let Err(reason) = nemesis_config::validate_mcp_env_line(pair) {
            tracing::warn!("[mcp] env 行非法，跳过（{reason}；原文不落日志）");
            continue;
        }
        let Some((k, v)) = pair.split_once('=') else {
            continue; // 校验已保证有 '='；防御臂
        };
        match nemesis_config::resolve_secret_field(v.trim(), &format!("mcp.env.{}", k.trim())) {
            // Zeroizing 在此边界解包（副本释放时点由 secure-alloc 兜底擦零）。
            Ok(value) => out.push((k.trim().to_string(), value.as_str().to_string())),
            Err(e) => {
                tracing::error!("[mcp] env {k}: 引用解析失败: {e}（变量未注入）");
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// stdout 行分类（响应 / 通知 / 垃圾行）
// ---------------------------------------------------------------------------

/// `classify_line` 的分类结果。抽成纯函数便于单测——真实的 subprocess
/// 读取循环没法直接构造。
enum LineKind {
    /// 带 `id` 的 JSON-RPC 响应（含错误响应——错误响应也带 id）。
    Response,
    /// progress 通知（`method` 含 "progress"）。
    Progress(String),
    /// 其他通知（log / cancelled / initialized 等）。
    Notification(String),
    /// server→client 请求（`id` + `method` 并存——
    /// JSON-RPC 响应永不携带 `method`，sampling/roots/elicitation 等形态）。
    /// 客户端未宣告这些能力，无法应答；只能跳过（吞成响应会让 id 撞车的
    /// server 请求变成我方工具调用的「空成功」）。
    ServerRequest(String),
    /// 非 JSON 行（服务器往 stdout 打的 banner / 日志）。
    Garbage,
}

/// 按行内容分类。判定规则：JSON 且带 `id` 无 `method` = 响应；JSON 带
/// `method` 无 `id` = 通知（JSON-RPC 通知就是无 id 请求）；`id` + `method`
/// 并存 = server→client 请求（此前误归响应）；其余 =
/// 垃圾行。
fn classify_line(line: &str) -> LineKind {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
        return LineKind::Garbage;
    };
    if v.get("id").is_some() && v.get("method").is_some() {
        let method = v
            .get("method")
            .and_then(|m| m.as_str())
            .unwrap_or("unknown")
            .to_string();
        return LineKind::ServerRequest(method);
    }
    if v.get("id").is_some() {
        return LineKind::Response;
    }
    let method = v
        .get("method")
        .and_then(|m| m.as_str())
        .unwrap_or("unknown")
        .to_string();
    if method.contains("progress") {
        LineKind::Progress(method)
    } else {
        LineKind::Notification(method)
    }
}

/// server→client 请求行的 id 抽取（B68）。
///
/// 解析失败或 id 缺失 = 无法关联响应 → `None`（保持跳过旧行为——
/// 没有id 的「请求」在 JSON-RPC 里不成请求）。id 恒等返回原值（数字/
/// 字符串两态都透传——回填什么就关联什么）。
fn server_request_id(line: &str) -> Option<serde_json::Value> {
    let v = serde_json::from_str::<serde_json::Value>(line.trim()).ok()?;
    v.get("id")?;
    Some(v["id"].clone())
}

// ---------------------------------------------------------------------------
// +: per-agent browser profile injection
// ---------------------------------------------------------------------------

/// 浏览器 profile 注入（引入，修正）。
///
/// 两条生产路径，同一 helper 消费：
/// - **gateway agent loop 路径**：selfbuilt agent 的常驻 loop 携带
///   agent home 的 browser-profile/ 目录，经 `McpManager` 显式注入
///   transport——共享 gateway 进程 env 无法 per-agent，走显式覆盖。
/// - **执行体子进程路径**（语义保留）：执行体监督器 spawn 子进程时
///   设 `NEMESISBOT_BROWSER_PROFILE`（nemesisbot `agents/runtime.rs` 的
///   `base_executor_env`），是「本进程处于 agent 执行体上下文」的标记；
///   transport 连接时 env 回落读取。
///
/// **opt-in 闸**：注入只对配置显式 `browser_profile: true` 的
/// server 生效——不按服务名猜，普通 MCP 默认零变化（共享 server 不被塞
/// 身份）。server args 已显式带 `--user-data-dir`（空格或 `=` 形态）=
/// 用户配置优先，不重复注入。纯函数便于单测（进程级 env 无法在并行测试
/// 里安全改写）。
pub(crate) fn args_with_browser_profile(
    args: &[String],
    profile: Option<&str>,
    opt_in: bool,
) -> Vec<String> {
    let Some(dir) = profile.filter(|d| !d.trim().is_empty()).filter(|_| opt_in) else {
        return args.to_vec();
    };
    if args
        .iter()
        .any(|a| a == "--user-data-dir" || a.starts_with("--user-data-dir="))
    {
        return args.to_vec();
    }
    let mut v = args.to_vec();
    v.push("--user-data-dir".to_string());
    v.push(dir.to_string());
    v
}

#[async_trait]
impl Transport for StdioTransport {
    async fn connect(&mut self) -> Result<(), TransportError> {
        if self.connected {
            return Ok(());
        }

        // BUG-20261129-016：残留旧子进程回收。EOF 断链臂（send 读锁段借用
        // 约束，见该臂注释）只翻 connected 标志、不杀子进程——半死形态
        // （server 关 stdout 但进程未退）下旧句柄滞留 child 字段；下方
        // 覆盖式 `self.child = Some(child)` 会把旧句柄静默 drop（tokio
        // Child 默认 kill_on_drop=false = 孤儿进程泄漏，半死 server 系统
        // 性存在时每请求泄漏一个）。spawn 前显式 kill+wait 回收残留
        // （正常崩溃形态杀已死进程幂等无害），兜住所有「标志已翻、句柄
        // 残留」的路径，connect 的「建新连接」语义 = 不带走旧进程。
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        self.child = None;

        // profile 解析——显式覆盖（agent loop 装配注入）优先，回落进程
        // env 标记（执行体子进程上下文）；opt-in 闸不满足时恒 None（普通
        // MCP 零变化）。
        let profile = if self.browser_profile_opt_in {
            self.browser_profile
                .clone()
                .or_else(|| std::env::var("NEMESISBOT_BROWSER_PROFILE").ok())
        } else {
            None
        };
        let mut cmd = Command::new(&self.command);
        // cwd 锚点（BUG-20261123-037）：相对路径命令按装配注入的 workspace
        // 根解析，不随 gateway 部署形态（终端/托盘自启/任务计划的进程 cwd）
        // 漂移。None = 继承进程 cwd（旧行为）。
        if let Some(cwd) = &self.cwd {
            cmd.current_dir(cwd);
        }
        cmd.args(args_with_browser_profile(
            &self.args,
            profile.as_deref(),
            self.browser_profile_opt_in,
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        // MCP server 多为 console 程序(node/python 等)；gateway 以托盘/
        // 无控制台运行（release windows 子系统）时，不压
        // CREATE_NO_WINDOW 会给每个 server 弹一个新控制台窗口。stdio 全走
        // 管道，不受影响。
        #[cfg(target_os = "windows")]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW

        // env 窄版闸（家族闸纪律：三方进程 spawn 点显式接闸——BUG-20261123-012
        // 横向修齐）：三方 MCP server 不继承 bot 内部命名空间变量
        // （NEMESISBOT_VAULT_PASSPHRASE 主口令通道等）。刻意放显式 env 注入
        // **之前**——config env 是用户点名注入（vault:/env: 引用现查），闸后
        // 注入永不误杀；闸只剥继承面。父进程侧 `NEMESISBOT_BROWSER_PROFILE`
        // 回落读取（上方）不受影响（闸剥的是子进程 env，不碰本进程）。
        let _stripped_env = nemesis_utils::env_sanitize::sanitize_tokio_command_narrow(&mut cmd);

        // Inject environment variables.
        // vault（计划）：env VALUE 支持 vault:/env:/yaml:
        // 引用，spawn 前现查（discover 一次性路径同走本 transport，单一
        // 消费点）。解析失败的变量跳过并 error!——server 侧会以缺凭据
        // 响亮失败，日志带根因。解析逻辑抽纯函数便于单测。
        for (k, value) in resolved_env(&self.env) {
            cmd.env(k, value);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| TransportError::send_failed(format!("failed to spawn MCP server: {e}")))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| TransportError::send_failed("failed to get stdin pipe"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| TransportError::send_failed("failed to get stdout pipe"))?;

        // 缺陷 18：stderr 管道必须持续排水——此前 `Stdio::piped()`
        // 捕获后无人读：话痨型 server（node/python 的运行日志走 stderr 是
        // 常态）写满 OS 管道缓冲后会阻塞在 stderr 写上，进程整体挂死，
        // 表现为「跑得好好的，一阵之后全部请求神秘超时」。排水任务逐行读
        // stderr 转 debug 日志（默认级别不刷屏，排障时开 debug 可见服务器
        // 侧输出）；EOF / 读错误静默退出（close 杀进程后必然走这）。
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                loop {
                    // 带帽读（BUG-20261108-028）：超帽行截断注记后继续——
                    // 排水任务不因失控超长行死亡，内存峰值受 64KB 约束。
                    match read_line_capped(&mut reader, MAX_STDERR_LINE_BYTES).await {
                        Ok(None) | Err(_) => break,
                        Ok(Some((raw, truncated))) => {
                            let mut line = String::from_utf8_lossy(&raw).into_owned();
                            if truncated {
                                line.push_str("...[line truncated]");
                            }
                            tracing::debug!(target: "mcp_stdio_stderr", "{}", line.trim_end());
                        }
                    }
                }
            });
        }

        self.child = Some(child);
        self.stdin = Some(Mutex::new(stdin));
        self.stdout = Some(Mutex::new(CountingBufReader {
            inner: BufReader::new(stdout),
            consumed: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }));
        self.connected = true;
        // BUG-20261107-012：新子进程 = 新管道，旧帧脏标记作废（否则残留
        // 标记会让重连后的第一次 send 误断链）。BUG-20261231-023 的读侧
        // 半行标记同管道生命周期，一并复位。
        self.write_interrupted = false;
        self.read_interrupted = false;

        Ok(())
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        if !self.connected {
            return Ok(());
        }
        self.connected = false;

        // Drop stdin to signal EOF.
        self.stdin = None;

        // Kill the child process.
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
        self.child = None;
        self.stdout = None;

        Ok(())
    }

    async fn send(
        &mut self,
        request: &TransportRequest,
        timeout_ms: u64,
    ) -> Result<TransportResponse, TransportError> {
        if !self.connected {
            return Err(TransportError::not_connected());
        }

        // BUG-20261107-012：上次请求的写入被调用方取消在中途（外层 tokio
        // timeout drop future——注册路径 adapter 外层超时恒小于本 transport
        // 内层超时，下方 BUG-20261105-037 的内层写超时断链在该路径不可达）
        // 时，请求行可能只落了一半、管道帧已脏。检测到残留标记 = 帧脏 →
        // 诚实断链，绝不往半行残留后追写下一条请求。
        if self.write_interrupted {
            self.write_interrupted = false;
            let _ = self.close().await;
            return Err(TransportError::new(
                -2,
                "previous request write was interrupted mid-frame (caller cancelled); connection torn down",
            ));
        }

        // BUG-20261231-023：上次 send 的读阶段被取消且行读中途有字节被消费
        // （半行已离开缓冲随取消的 future 丢弃、游标停行中）→ stdout 流失
        // 步，诚实断链，绝不在失步流上继续读（后续每次读都会从半行中间开
        // 始，行边界永久错位）。
        if self.read_interrupted {
            self.read_interrupted = false;
            let _ = self.close().await;
            return Err(TransportError::new(
                -2,
                "previous send was interrupted mid-read (caller cancelled with partial line consumed); connection torn down",
            ));
        }

        // Serialize the request.
        let mut line = serde_json::to_string(request).map_err(|e| {
            TransportError::send_failed(format!("failed to serialize request: {e}"))
        })?;
        line.push('\n');

        // Write to stdin.
        // BUG-20261105-037：写侧同受 timeout_ms 约束。读侧 deadline 历经
        // BUG-20261025-87/J3/R39 多轮加固，写腿此前完全无界——server 存活但
        // 停止读 stdin（读线程死锁/单线程 server 忙于长调用不再排水）时，
        // 大于 OS 管道缓冲的请求会让 write_all 永久阻塞，读侧超时形同虚设：
        // 注册路径 adapter 外层超时只把悬挂切成「每次调用烧满预算且共享
        // client 永不自愈」，one-shot 探测的 list_* 调用（manager.rs 无外层
        // 包裹）则彻底裸奔。Transport trait 合同（"or the timeout elapses"）
        // 覆盖整个 send，不止单读方向。
        let stdin = self.stdin.as_ref().ok_or(TransportError::not_connected())?;
        let effective_timeout = if timeout_ms == 0 {
            Duration::from_secs(30)
        } else {
            Duration::from_millis(timeout_ms)
        };
        let write_fut = async {
            let mut writer = stdin.lock().await;
            writer.write_all(line.as_bytes()).await?;
            writer.flush().await
        };
        // 写开始即置脏标记：write_all/flush 被取消（外层 drop future）时
        // 下方复位不会执行，标记残留到下一次 send 开头被检测（见上）。
        // 三个正常返回臂都显式复位——写 IO 错误臂复位是安全的（管道破裂
        // 后写句柄已坏，下次写立刻失败，不存在「往半行后拼接」的通路）。
        self.write_interrupted = true;
        match timeout(effective_timeout, write_fut).await {
            Ok(Ok(())) => self.write_interrupted = false,
            Ok(Err(e)) => {
                self.write_interrupted = false;
                // BUG-20261129-012：stdin 写失败 = 管道已破（子进程死亡/
                // 读端关闭）——传输已死，诚实断链。旧行为只报错不翻标志，
                // is_connected() 永远谎报 true。与写超时臂同形态走 close()
                // （翻标志 + 杀可能存活的对端 + 清管道字段）。
                let _ = self.close().await;
                return Err(TransportError::send_failed(format!(
                    "failed to write to stdin: {e}"
                )));
            }
            Err(_) => {
                self.write_interrupted = false;
                // 写超时 = 请求行可能只落了一半，管道帧已脏——诚实断链
                // （close 杀子进程 + 清 stdin/stdout），后续 send 走
                // not_connected 快速失败，绝不往脏帧上追写下一条请求。
                let _ = self.close().await;
                return Err(TransportError::new(
                    -3,
                    "write to stdin timed out (MCP server not reading input); connection torn down",
                ));
            }
        }

        // 通知（id=None）按 JSON-RPC 语义无响应可等——写入即返回，不进读
        // 循环空转满 deadline（notifications/initialized
        // 旧实现每次连接固定烧满 timeout（client 侧 1s）才 Err(timeout)，
        // 错误虽被 send_notification 吞掉，纯延迟照常落地——启动全量挂载
        // 逐 server 串行放大成 N×1s，mcp_discover 每次探测同付 1s）。
        // 返回合成占位响应：id=None 的唯一生产调用方是
        // client::send_notification（fire-and-forget 丢弃结果），占位值
        // 无其他消费者。
        if request.id.is_none() {
            return Ok(TransportResponse {
                jsonrpc: "2.0".to_string(),
                id: serde_json::Value::Null,
                result: Some(serde_json::json!({})),
                error: None,
            });
        }

        // Read response from stdout with timeout.
        let stdout = self
            .stdout
            .as_ref()
            .ok_or(TransportError::not_connected())?;

        // 逐行读直到拿到带 id 的响应行（整体 deadline 不变）。无 id 的
        // JSON-RPC 通知（progress/log 是 MCP 标准行为）不是本次请求的响应，
        // 记 trace 后跳过；非 JSON 行（服务器 banner）同样跳过。旧实现读
        // 一行就当响应解析：服务器在响应前先发通知会让通知行反序列化失败
        // （TransportResponse 要求 id 字段）→ 整个请求报 send_failed。
        // BUG-20261117-070 红证定性：此处 Add 形态保留——Instant + Duration
        // 的 panic 窗（Windows Duration 支撑 u128 ns / Linux Timespec i64 secs
        // 溢出阈值均 ~千亿年）远高于本参数 u64 ms 上限（~5.8 亿年）可达面，
        // 不可达；checked_add 改写属无依据加固，按纪律不引入。
        let deadline = tokio::time::Instant::now() + effective_timeout;
        let response_line = {
            let mut reader = stdout.lock().await;
            // BUG-20261231-023：读循环取消哨。外层 adapter timeout drop 整
            // 个 send future（注册路径外层恒小于内层，BUG-20261107-012 注释
            // 实证）或内层 deadline 打断单次行读时，本 guard 的 Drop 是唯
            // 一执行的代码：read_line_capped 非 cancel-safe（已离开缓冲的字
            // 节随 future 丢弃、游标停行中）——取消时消费计数相对最后一次
            // 完整行读有前进 = 半行残留 → 置 read_interrupted，下一次 send
            // 入口诚实断链；零前进 = 流干净，不置（bug012_outer_cancel_
            // during_read 钉死的零消费续用契约——sleep 服务器零输出被取消后
            // transport 照常续用，迟到响应由 id 匹配闸兜住）。
            let mut cancel_guard = ReadCancelGuard {
                counter: std::sync::Arc::clone(&reader.consumed),
                last_complete: std::sync::atomic::AtomicU64::new(
                    reader.consumed.load(std::sync::atomic::Ordering::Relaxed),
                ),
                dirty_read: &mut self.read_interrupted,
            };
            loop {
                let remaining = deadline
                    .checked_duration_since(tokio::time::Instant::now())
                    .unwrap_or_default();
                if remaining.is_zero() {
                    return Err(TransportError::timeout());
                }
                // 带帽读（BUG-20261108-028）：超帽 = 畸形响应行，诚实报错
                // ——单行 JSON-RPC 远低于此，超帽即服务器输出不可信。
                let read = match timeout(
                    remaining,
                    read_line_capped(&mut *reader, MAX_RESPONSE_LINE_BYTES),
                )
                .await
                {
                    Err(_) => {
                        // 内层 deadline 打断行读：guard Drop（return 触发）
                        // 判定——半消费置脏（下次 send 断链），零消费不置
                        // （读超时不断链契约）。此处不翻 connected：零消费
                        // 形态（server 活着只是慢/不答）须保持可续用。
                        return Err(TransportError::timeout());
                    }
                    Ok(Err(e)) => {
                        // BUG-20261129-029：读 IO 错误（非 EOF）= 管道已破/
                        // 句柄失效——与下方 EOF 臂同一诚实断链纪律。旧行为
                        // 只报错不翻标志：「stdout 报错而 stdin 仍可写」形态
                        // （对端只关读端/句柄竞态窗口）下 is_connected() 谎报
                        // true → client 死亡恢复臂（以 !is_connected 为闸，
                        // BUG-20261129-012）结构性不可达 → 挂载 adapter 共享
                        // client 永久变砖。此处持 stdout 读锁（不相交字段借
                        // 用，不可重入 self 方法调 close——close 需 &mut self
                        // 且要 kill 子进程），只写标志位；管道字段与子进程句
                        // 柄由后续 close()/connect() 重置。
                        self.connected = false;
                        return Err(TransportError::send_failed(format!(
                            "failed to read from stdout: {e}"
                        )));
                    }
                    Ok(Ok(read)) => {
                        // 完整行读完成（含超帽截断形态——read_line_capped
                        // 丢弃剩余后游标对齐下一行行首，流边界完好）→ 取消
                        // 哨快照刷新：此后被取消 = 零前进 = 不置脏。
                        cancel_guard.mark_clean();
                        read
                    }
                };

                let (raw, truncated) = match read {
                    Some(pair) => pair,
                    None => {
                        // BUG-20261129-012：EOF = 子进程已死（stdout 关闭）
                        // ——传输已死，诚实翻标志。此处持 stdout 读锁（不
                        // 相交字段借用，不可重入 self 方法调 close——close
                        // 需 &mut self 且要 kill 子进程），只写标志位；管道
                        // 字段与子进程句柄由后续 close()/connect() 重置。
                        // 旧行为只报错不翻标志：is_connected() 谎报 true，
                        // client 层死亡恢复臂（以 !is_connected 为闸）结构性
                        // 不可达 → 挂载 adapter 共享 client 永久变砖。
                        self.connected = false;
                        return Err(TransportError::send_failed(
                            "connection closed (EOF from MCP server)",
                        ));
                    }
                };
                if truncated {
                    return Err(TransportError::send_failed(format!(
                        "response line exceeds {} byte cap (server output untrusted)",
                        MAX_RESPONSE_LINE_BYTES
                    )));
                }
                let buf = String::from_utf8_lossy(&raw).into_owned();

                match classify_line(&buf) {
                    LineKind::Response => {
                        // id 匹配闸。超时/重试后，上一请求的迟到响应仍挂
                        // 在 stdout 缓冲里——无闸会把旧响应错配给新请求（工具
                        // 结果张冠李戴）。id 不符 = 陈旧响应，trace 后跳过继续
                        // 读；id=None（通知形态，无响应可匹配）与解析失败保持
                        // 旧行为（首个响应行采纳 / 既有错误路径诚实报错）。
                        match serde_json::from_str::<TransportResponse>(buf.trim()) {
                            Ok(resp) if Some(&resp.id) == request.id.as_ref() => break buf,
                            Ok(resp) => {
                                tracing::trace!(
                                    expected = ?request.id,
                                    got = ?resp.id,
                                    "[StdioTransport] stale response skipped (id mismatch)"
                                );
                            }
                            Err(_) => break buf,
                        }
                    }
                    LineKind::Progress(method) => {
                        tracing::trace!(
                            method = %method,
                            "[StdioTransport] MCP progress notification: {}",
                            buf.trim()
                        );
                    }
                    LineKind::Notification(method) => {
                        // B70：目录变更通知置旗（惰性消费——行本身照旧跳过，
                        // 旗标由 client 在本请求往返后经 take_tools_changed
                        // 取走）。其余通知（progress 之外的 logging 等）保持
                        // trace 跳过。
                        if method == "notifications/tools/list_changed" {
                            self.tools_changed
                                .store(true, std::sync::atomic::Ordering::Relaxed);
                            tracing::debug!(
                                "[StdioTransport] server tool catalog changed notification received"
                            );
                        } else {
                            tracing::trace!(
                                method = %method,
                                "[StdioTransport] MCP notification skipped"
                            );
                        }
                    }
                    LineKind::ServerRequest(method) => {
                        // server→client 请求（id+method 并存）
                        // 不是本次请求的响应——旧形态归 Response，id 撞车时被
                        // 当响应吞掉（result=None 空成功）。客户端未宣告
                        // sampling/roots 能力，无法应答。
                        // B68：立即回执让 server 马上降级，不再干等到自己
                        // 超时。回执内容单一真相源 = [`server_request_reply`]：
                        // `ping` 回空 result（规范 MUST），其余能力类请求回
                        // -32601。能力宣告仍保持 false（不假装支持）；
                        // server 收到错误后的降级行为由 server 自决（规范
                        // 要求处理 declined/error）。回写 best-effort：
                        // 写失败/超时不立即断链（server 可能马上吐本次请求
                        // 的真响应；回执写接 write_interrupted 脏帧标记——
                        // BUG-20261231-023——被取消/超时的半行残留由下一次
                        // send 入口诚实断链）——此处持
                        // stdout 读锁，stdin 是不相交字段，只做不可变借用。
                        match server_request_id(&buf) {
                            Some(id) => {
                                let reply_line =
                                    format!("{}\n", server_request_reply(&id, &method));
                                if let Some(stdin) = self.stdin.as_ref() {
                                    let write = async {
                                        let mut w = stdin.lock().await;
                                        w.write_all(reply_line.as_bytes()).await?;
                                        w.flush().await
                                    };
                                    // BUG-20261231-023：回执写接主写路径的
                                    // write_interrupted 纪律（BUG-20261107-012
                                    // 的漏网站点——修复只覆盖了主请求写）。
                                    // 写开始即置脏标记：回执写被取消（外层
                                    // adapter timeout drop 整个 send future）
                                    // 时下方复位不执行 → 标记残留 → 下一次
                                    // send 入口诚实断链，绝不往半行回执残留
                                    // 后拼接下一条请求（合并脏行 → server
                                    // JSON 解析必败 → 后续调用全部吞没）。
                                    self.write_interrupted = true;
                                    match timeout(Duration::from_secs(5), write).await {
                                        Ok(Ok(())) => {
                                            self.write_interrupted = false;
                                            tracing::debug!(
                                                method = %method,
                                                "[StdioTransport] replied to server-to-client request"
                                            )
                                        }
                                        Ok(Err(e)) => {
                                            // 写 IO 错误 = 管道已破：复位安全
                                            // （写句柄已坏，下次写立刻失败，
                                            // 不存在往半行后拼接的通路）——与
                                            // 主写路径 IO 错误臂同一论证
                                            // （BUG-20261107-012 注释）。
                                            self.write_interrupted = false;
                                            tracing::warn!(
                                                method = %method,
                                                error = %e,
                                                "[StdioTransport] failed to write reply to server-to-client request (best-effort, continuing)"
                                            )
                                        }
                                        Err(_) => {
                                            // 5s 内层超时 = 回执行可能只落了
                                            // 一半 → 标记残留（此处不复位），
                                            // 下一次 send 入口检测到即诚实断
                                            // 链。本注释即 BUG-20261107-012
                                            // 同款纪律（原注释「管道状态交既
                                            // 有断链纪律管」对回执写臂失实——
                                            // 既有纪律根本不覆盖这条写）。
                                            tracing::warn!(
                                                method = %method,
                                                "[StdioTransport] reply to server-to-client request write timed out (best-effort, continuing; dirty-frame flag set)"
                                            )
                                        }
                                    }
                                }
                            }
                            None => {
                                tracing::trace!(
                                    method = %method,
                                    "[StdioTransport] server-to-client request without usable id, skipped"
                                );
                            }
                        }
                    }
                    LineKind::Garbage => {
                        tracing::trace!("[StdioTransport] MCP non-JSON stdout line skipped");
                    }
                }
            }
        };

        // Parse the response.
        let response: TransportResponse = serde_json::from_str(response_line.trim())
            .map_err(|e| TransportError::send_failed(format!("failed to parse response: {e}")))?;

        Ok(response)
    }

    fn is_connected(&self) -> bool {
        self.connected
    }

    fn take_tools_changed(&self) -> bool {
        self.tools_changed
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    fn name(&self) -> &str {
        "stdio"
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        // Best-effort kill the child process on drop.
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-20261231-023：读取消哨 + 消费计数包装
// ---------------------------------------------------------------------------

/// stdout 的消费计数包装（[`read_line_capped`] 的 `AsyncBufRead` 透传）。
/// 计数语义：`consume(amt)` 被调 = `amt` 字节离开缓冲进入读 future 的局部
/// buf——该 future 被取消时这些字节丢失（非 cancel-safe，游标停行中）。
/// 计数是 [`ReadCancelGuard`] 半行残留判定的唯一依据。
struct CountingBufReader<R> {
    inner: R,
    consumed: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl<R: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for CountingBufReader<R> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        // inner（BufReader<ChildStdout>）是 Unpin，get_mut 直取免 Pin 投影。
        std::pin::Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl<R: tokio::io::AsyncBufRead + Unpin> tokio::io::AsyncBufRead for CountingBufReader<R> {
    fn poll_fill_buf(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<&[u8]>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_fill_buf(cx)
    }

    fn consume(self: std::pin::Pin<&mut Self>, amt: usize) {
        let this = self.get_mut();
        this.consumed
            .fetch_add(amt as u64, std::sync::atomic::Ordering::Relaxed);
        std::pin::Pin::new(&mut this.inner).consume(amt)
    }
}

/// send 读循环的取消哨（BUG-20261231-023）。包住整个读循环；正常路径以
/// `mark_clean` 刷新「最后一次完整行读完成时」的消费计数快照，**取消**
/// （外层 adapter drop 整个 future / 内层 deadline 打断行读）时 Drop 是唯
/// 一执行点——计数相对快照有前进 = 行读中途被取消、半行已随 future 丢弃
/// → 置 `read_interrupted`（下一次 send 入口诚实断链）；零前进 = 纯等待
/// /行间取消，流干净，不置（零消费续用契约不误伤）。
struct ReadCancelGuard<'a> {
    /// 终态消费计数（跨 send 累计不清零——判定只看相对差）。
    counter: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// 最后一次完整行读完成时的计数快照（mark_clean 刷新）。
    last_complete: std::sync::atomic::AtomicU64,
    dirty_read: &'a mut bool,
}

impl ReadCancelGuard<'_> {
    fn mark_clean(&mut self) {
        self.last_complete.store(
            self.counter.load(std::sync::atomic::Ordering::Relaxed),
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

impl Drop for ReadCancelGuard<'_> {
    fn drop(&mut self) {
        if self.counter.load(std::sync::atomic::Ordering::Relaxed)
            != self
                .last_complete
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            *self.dirty_read = true;
        }
    }
}

// ---------------------------------------------------------------------------
// 带帽单行读（BUG-20261108-028；实现单一真相源 nemesis-utils::line_cap，
// nemesis-channels 四通道同源消费）
// ---------------------------------------------------------------------------

/// stdio 单行字节帽。威胁模型对齐 nemesis-lsp `MAX_LSP_HEADER_LINE_BYTES`
/// 的既有注释：崩溃/被替换的 MCP 服务器一行无限输出会打爆网关内存——
/// `read_line` 无法设帽（它把整行无界积累进 buf 才返回）。响应行是单行
/// JSON-RPC（大工具结果也远低于此，超帽即畸形不可信）；stderr 是日志行。
const MAX_RESPONSE_LINE_BYTES: usize = 16 * 1024 * 1024;
const MAX_STDERR_LINE_BYTES: usize = 64 * 1024;

use nemesis_utils::line_cap::read_line_capped;

// ===========================================================================
// Tests
// ===========================================================================

// pub(crate)：http_transport/tests.rs 复用 VAULT_SLOT_LOCK——全局 vault
// 解析器槽位是进程单例，两个测试文件必须共用同一把锁才真的互斥。
#[cfg(test)]
pub(crate) mod tests;
