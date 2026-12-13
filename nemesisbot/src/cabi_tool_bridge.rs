//! 通用原生插件工具桥（Native Plugin ABI 工具面 → agent `Tool` trait——⑤）。
//!
//! 装载器（[`crate::native_plugin_loader`]）把插件装进注册表后，本模块把
//! `np_tools_list` 声明的每个工具包成 [`nemesis_agent::r#loop::Tool`] trait
//! 对象注册进 agent loop——LLM 面全名 `<前缀>_<裸名>`，三伴生 job 工具
//! `<前缀>_job_output / _job_wait / _job_cancel`（词表对齐内置
//! background_start/output/kill 家族）只在存在 async 工具时注册（同步面
//! 插件无 job 可查，不占供给面）。
//!
//! **模块随 `security` feature**（main.rs 的 mod 声明门控）：安全 8 层是
//! agent 工具执行的前置闸——ABAC 声明/审批/审计链/凭据复扫全在安全 crate，
//! 无安全层的构建不向 agent 装配任何插件工具面（生命周期装载照常，工具面
//! 诚实缺席）。
//!
//! 双闸对齐 WASM 桥（`plugin_bridge::PluginToolBridge` 同构）：
//! - **供给闸**：`Tool::min_tier()` 声明档位（描述符缺省 big）——按秩
//!   供给/分发（active ≥ min 才可调；绕开 tier 白名单机制）；
//! - **声明式 ABAC**：`operation_type` 四档映射 `declare_tool_operation`
//!   （read→FileRead / write→FileWrite / exec→ProcessExec / network→
//!   NetworkRequest；dispatch 据此分档——不声明走 fail-closed CRITICAL）。
//!
//! FFI 纪律（契约同文）：宿主侧全部插件调用走 `spawn_blocking`（不卡
//! async executor）+ `catch_unwind`（宿主侧闭包/胶水 panic 转结构化错误，
//! gateway 不倒）+ 墙钟帽（超时 = 宿主不再等，FFI 线程随插件自然收尾——
//! 杀原生线程是 UB，宿主没有也不该有；长任务应走 async 受理形态）。
//! **诚实边界**：Rust ≥1.81 语义下插件在 `extern "C"` 导出内 panic =
//! 进程 abort，宿主侧 catch_unwind 物理拦不住——开发指南（⑦）强制插件
//! 导出内部自带 catch_unwind（夹具示范该纪律）。
//!
//! 出站凭据复扫（WASM 桥同款）：插件返回文本（**成功与失败路径都要**——
//! 先复扫全文再截断，先截断可能把凭据切成两半各自漏检）命中凭据模式即
//! 脱敏 + 审计。Scanner 恒开（无视 security.credential 开关）是故意的：
//! 这不是常规凭据检测层，而是插件输出收口（WASM 桥同注）。
//!
//! 前缀唯一性由装配点保证（同前缀双插件 = 工具名互踩）；装载链另有占用
//! 闸兜底（[`crate::native_plugin_loader`] 装载成功后入册前查重拒载）。

use std::ffi::CString;
use std::os::raw::{c_char, c_int};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nemesis_agent::context::RequestContext;
use nemesis_plugin::NativePluginHandle;
use nemesis_plugin::native_plugin::{
    NP_ERR_NOT_FOUND, NpJobStatus, NpToolContext, NpToolDescriptor, NpToolResult,
};
use tracing::info;

// ---------------------------------------------------------------------------
// 宿主侧常量（契约不携带限额——宿主侧保险丝是唯一的量纲防线）
// ---------------------------------------------------------------------------

/// 工具调用墙钟帽（宿主侧保险丝；300s = codemode 审批卡对齐默认）。
const TOOL_CALL_TIMEOUT: Duration = Duration::from_secs(300);
/// job_wait 缺省等待秒数。
const JOB_WAIT_DEFAULT_SECS: u64 = 120;
/// job_wait 硬上限秒数（模型可控参数必须带帽——钳到帽，不拒）。
const JOB_WAIT_MAX_SECS: u64 = 900;
/// job 轮询间隔。
const JOB_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// 工具输出宿主帽（提示词上下文保护；头截断 + 诚实注记）。
const MAX_OUTPUT_BYTES: usize = 256 * 1024;
/// 错误文本回灌截断量纲（WASM 桥同款 300）。
const ERR_TRUNCATE_BYTES: usize = 300;

// ---------------------------------------------------------------------------
// 审计 + 出站凭据复扫（WASM 桥同款；独立于 plugins-wasm feature 的原生路径）
// ---------------------------------------------------------------------------

/// 插件敏感路径审计器（独立 AuditLogger 实例同审计目录追加；None = 审计
/// 文件开关关闭时诚实不记）。`plugin_bridge::build_plugin_audit_logger`
/// 同构构造——原生路径独立成 Builder，不搭 wasm feature 的便车。
type NativeAuditLogger = Arc<Mutex<nemesis_security::audit_log::AuditLogger>>;

/// 原生插件路径审计器构造（审计文件开关同键同语义，缺省 true）。
pub fn build_native_audit_logger(home: &std::path::Path) -> Option<NativeAuditLogger> {
    // 审计文件开关（CFG-06，缺省 true——与 security_setup 同键同语义；
    // read_config_string 剥 BOM，BUG-20261103-334 同族）。
    let sec_path = crate::common::security_config_path(home);
    let enabled = nemesis_utils::fsutil::read_config_string(&sec_path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("audit_log_file_enabled").and_then(|f| f.as_bool()))
        .unwrap_or(true);
    let audit_dir =
        nemesis_path::resolve_audit_log_dir_in_workspace(&crate::common::workspace_path(home));
    let logger = nemesis_security::audit_log::AuditLogger::new(
        nemesis_security::audit_log::AuditLogConfig {
            audit_log_dir: audit_dir,
            enabled,
        },
    )
    .ok()?;
    Some(Arc::new(Mutex::new(logger)))
}

/// 输出凭据命中审计（只记模式摘要不记命中原文——8 层凭据层口径）。
/// 双路协同：① 先经该插件专属审计槽（[`crate::native_plugin_loader::emit_audit`]，
/// 裁决 b 每插件独立 sink 永不共用——gateway 装配期直连安全审计链）；
/// ② 可选文件审计器作为兼容兜底。
fn audit_output_redaction(
    audit: &Option<NativeAuditLogger>,
    plugin: &str,
    tool: &str,
    summary: &str,
    session_key: &str,
) {
    crate::native_plugin_loader::emit_audit(
        plugin,
        "native_plugin_output_credential_redacted",
        &format!("tool={tool} session={session_key} summary={summary}"),
    );
    let Some(a) = audit else { return };
    let mut logger = match a.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(), // 审计链不因单次锁故障丢事件
    };
    logger.log_event(
        "native_plugin_output_credential_redacted",
        "redacted",
        "native_plugin_output_credential_redacted",
        session_key,
        "native-plugin",
        &format!("{plugin}/{tool}"),
        "MEDIUM",
        summary,
        "native-plugin",
    );
}

/// 出站凭据复扫（WASM 桥同款——成功与失败路径都过；命中即脱敏 + 审计）。
fn rescan_output_credentials(
    audit: &Option<NativeAuditLogger>,
    plugin: &str,
    tool: &str,
    content: &str,
    session_key: &str,
) -> String {
    let scanner = nemesis_security::credential::Scanner::new(true, "block");
    let result = scanner.scan_content(content);
    if !result.has_matches {
        return content.to_string();
    }
    audit_output_redaction(audit, plugin, tool, &result.summary, session_key);
    tracing::warn!(
        target: "native_plugin",
        plugin,
        tool,
        summary = %result.summary,
        "[NativePlugin] 工具输出命中凭据模式，已脱敏"
    );
    scanner.redact_content(content)
}

// ---------------------------------------------------------------------------
// FFI 统一执行体（spawn_blocking + catch_unwind + 字符串所有权归还）
// ---------------------------------------------------------------------------

/// 字符串返回型插件调用的统一宿主执行体。Err = FFI panic（宿主侧遏制）/
/// NULL 返回 / join 失败；成功 = 已归还插件的完整字符串。
///
/// catch_unwind 罩的是宿主闭包与胶水（生产闭包体是 extern "C" 直调——
/// 插件在该边界内 panic = 进程 abort，宿主拦不住，见模块文档「诚实边界」；
/// 测试与未来 C-unwind 形态经本函数验证遏制机制本身）。
async fn plugin_string_call<F>(h: NativePluginHandle, f: F) -> Result<String, String>
where
    F: FnOnce() -> *mut c_char + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let ptr = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
            Ok(p) => p,
            Err(_) => {
                return Err(
                    "插件导出函数 panic（宿主侧 catch_unwind 已遏制——插件侧缺陷，如实上报）"
                        .to_string(),
                );
            }
        };
        if ptr.is_null() {
            return Err("插件导出函数返回 NULL（FFI 级失败）".to_string());
        }
        let s = unsafe { std::ffi::CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        if let Some(free) = h.free_string {
            unsafe { free(ptr) };
        }
        Ok(s)
    })
    .await
    .map_err(|e| format!("spawn_blocking join 失败: {e}"))?
}

/// 整数返回型插件调用（`np_job_cancel`）的统一宿主执行体。
async fn plugin_int_call<F>(f: F) -> Result<c_int, String>
where
    F: FnOnce() -> c_int + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
            .map_err(|_| "插件导出函数 panic（宿主侧 catch_unwind 已遏制）".to_string())
    })
    .await
    .map_err(|e| format!("spawn_blocking join 失败: {e}"))?
}

// ---------------------------------------------------------------------------
// 文本量纲（先复扫后截断——调用方保证顺序）
// ---------------------------------------------------------------------------

/// 错误文本回灌截断（WASM 桥同款量纲；char boundary 收缩）。
fn truncate_err(msg: String) -> String {
    if msg.len() <= ERR_TRUNCATE_BYTES {
        return msg;
    }
    let mut cut = ERR_TRUNCATE_BYTES;
    while cut > 0 && !msg.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &msg[..cut])
}

/// 成功输出宿主帽（头截断 + 诚实注记——模型知道被截过）。
fn cap_output(content: String) -> String {
    if content.len() <= MAX_OUTPUT_BYTES {
        return content;
    }
    let mut cut = MAX_OUTPUT_BYTES;
    while cut > 0 && !content.is_char_boundary(cut) {
        cut -= 1;
    }
    format!(
        "{}\n…[宿主帽：输出超 {} KiB 已截断，原始共 {} 字节]",
        &content[..cut],
        MAX_OUTPUT_BYTES / 1024,
        content.len()
    )
}

/// 伴生 job 工具全名。
fn job_tool_name(prefix: &str, suffix: &str) -> String {
    format!("{prefix}_{suffix}")
}

// ---------------------------------------------------------------------------
// 主工具桥（每声明工具一个实例）
// ---------------------------------------------------------------------------

/// 单工具桥：装载期描述符快照（name/description/parameters/operation_type/
/// min_tier/mode 全在）+ 插件句柄（Copy，进程生命周期有效）。
pub struct NativeToolBridge {
    /// 注册名（审计/日志定位）。
    plugin: String,
    /// agent 面全名 `<前缀>_<裸名>`。
    full_name: String,
    /// 插件内裸名（FFI 调用参数）。
    bare_name: String,
    /// 装载期对账快照（parse_tools_list 校验产物——字段恒合法）。
    desc: NpToolDescriptor,
    /// 工具全名前缀（受理文案拼伴生工具名）。
    prefix: String,
    handle: NativePluginHandle,
    /// ctx 投影用 workspace 根。
    workspace: String,
    audit: Option<NativeAuditLogger>,
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::Tool for NativeToolBridge {
    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String> {
        let Some(f) = self.handle.tool_execute else {
            return Err(format!(
                "插件 {} 工具面缺席（np_tool_execute）——装配序异常",
                self.plugin
            ));
        };
        // NUL 拦截在 FFI 之前（CString 构造失败 = 不发起调用——模型可控
        // args 里可能出现 \u0000）。
        let name_c = CString::new(self.bare_name.as_str())
            .map_err(|_| "工具裸名含 NUL（装载期词表已排除的形态）".to_string())?;
        let args_c = CString::new(args).map_err(|_| "工具参数含 NUL 字节".to_string())?;
        let ctx = NpToolContext {
            session_key: context.session_key.clone(),
            source: context.channel.clone(),
            user: context.user.clone(),
            workspace: self.workspace.clone(),
        };
        let ctx_c = CString::new(ctx.to_json()).map_err(|_| "调用上下文含 NUL 字节".to_string())?;

        // 成对留痕（WASM 桥同款：只记元数据与量纲，不落载荷全文）。
        let call_id = uuid::Uuid::new_v4().to_string();
        info!(
            target: "native_plugin",
            plugin = %self.plugin,
            tool = %self.full_name,
            call_id,
            args_bytes = args.len(),
            session = %context.session_key,
            "[NativePlugin] 工具调用 →"
        );
        let started = Instant::now();

        let h = self.handle;
        let raw = match tokio::time::timeout(
            TOOL_CALL_TIMEOUT,
            plugin_string_call(h, move || unsafe {
                f(name_c.as_ptr(), args_c.as_ptr(), ctx_c.as_ptr())
            }),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => Err(format!(
                "工具执行超时（>{}s）——宿主不再等待（FFI 线程随插件自然收尾；长任务应走 async 受理形态）",
                TOOL_CALL_TIMEOUT.as_secs()
            )),
        };

        // 信封解析（FFI 成功但 JSON 破损 = 插件契约缺陷，诚实回灌）。
        let outcome = match raw {
            Ok(raw) => match NpToolResult::parse(&raw) {
                Ok(r) => Ok(r),
                Err(e) => Err(format!("tool result 信封校验失败: {e}")),
            },
            Err(e) => Err(e),
        };

        let (res, ok, out_bytes, outcome_label) = match outcome {
            Ok(result) => match result.job_id {
                // 异步受理：受理语义由宿主拼装（契约：受理信封 content 恒空；
                // 插件若附 content 以备注行透传——不丢信息）。
                Some(job_id) => {
                    let mut msg = format!(
                        "已受理为异步任务 job_id={job_id}。用 `{out}` 查询单次输出、`{wait}` 阻塞等待完成、`{cancel}` 请求取消。",
                        out = job_tool_name(&self.prefix, "job_output"),
                        wait = job_tool_name(&self.prefix, "job_wait"),
                        cancel = job_tool_name(&self.prefix, "job_cancel"),
                    );
                    if !result.content.is_empty() {
                        msg.push_str(&format!(
                            "\n插件备注: {}",
                            rescan_output_credentials(
                                &self.audit,
                                &self.plugin,
                                &self.full_name,
                                &result.content,
                                &context.session_key,
                            )
                        ));
                    }
                    let n = msg.len();
                    (Ok(msg), true, n, "accepted")
                }
                None => {
                    let scanned = rescan_output_credentials(
                        &self.audit,
                        &self.plugin,
                        &self.full_name,
                        &result.content,
                        &context.session_key,
                    );
                    let n = scanned.len();
                    if result.is_error {
                        // 业务失败 → Err（dispatch 包 "Tool error: ..." +
                        // post-failure hooks，与内置工具失败同语义）。
                        (Err(truncate_err(scanned)), false, n, "plugin_error")
                    } else {
                        (Ok(cap_output(scanned)), true, n, "ok")
                    }
                }
            },
            Err(e) => {
                // 失败文本先复扫全文再截断（WASM 桥复查 #1 教训）。
                let scanned = rescan_output_credentials(
                    &self.audit,
                    &self.plugin,
                    &self.full_name,
                    &e,
                    &context.session_key,
                );
                let n = scanned.len();
                (Err(truncate_err(scanned)), false, n, "ffi_error")
            }
        };
        info!(
            target: "native_plugin",
            plugin = %self.plugin,
            tool = %self.full_name,
            call_id,
            duration_ms = started.elapsed().as_millis() as u64,
            out_bytes,
            ok,
            outcome = outcome_label,
            "[NativePlugin] 工具调用 ←"
        );
        // 本插件独立事件通道投影（裁决 b：每插件独立 EventHub，事件只进
        // 本插件通道）。**零内容体**（WASM observer 同口径）：只带
        // type/ts_ms/session_key/tool/call_id/duration_ms/ok/outcome——
        // 不带 args/results，页面消费面看不到载荷全文。
        crate::native_plugin_loader::emit_event(
            &self.plugin,
            "native_tool.finished",
            serde_json::json!({
                "ts_ms": chrono::Utc::now().timestamp_millis(),
                "session_key": context.session_key,
                "tool": self.full_name,
                "call_id": call_id,
                "duration_ms": started.elapsed().as_millis() as u64,
                "ok": ok,
                "outcome": outcome_label,
            }),
        );
        res
    }

    fn description(&self) -> String {
        self.desc.description.clone()
    }

    fn parameters(&self) -> serde_json::Value {
        // `null` = 无参工具 → 空对象 schema（LLM 面永远是 object 形态）。
        match &self.desc.parameters {
            serde_json::Value::Null => serde_json::json!({"type": "object", "properties": {}}),
            v => v.clone(),
        }
    }

    fn preview(&self, _args: &str) -> Option<nemesis_agent::r#loop::FileChange> {
        // 插件内部副作用宿主不可见——checkpoint 预检面不覆盖（WASM 桥同注）。
        None
    }

    fn is_read_only(&self) -> bool {
        self.desc.operation_type == "read"
    }

    fn min_tier(&self) -> Option<&str> {
        // 描述符缺省 big（parse_tools_list 保证词表合法）。
        Some(&self.desc.min_tier)
    }
}

// ---------------------------------------------------------------------------
// 伴生 job 工具桥（三件套：output / wait / cancel）
// ---------------------------------------------------------------------------

/// 伴生 job 工具种类（每插件每种类一个桥实例）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobToolKind {
    /// 单次查询输出。
    Output,
    /// 阻塞等待完成并返回输出。
    Wait,
    /// 请求取消（尽力语义）。
    Cancel,
}

impl JobToolKind {
    fn suffix(self) -> &'static str {
        match self {
            JobToolKind::Output => "job_output",
            JobToolKind::Wait => "job_wait",
            JobToolKind::Cancel => "job_cancel",
        }
    }

    /// 声明式 ABAC 操作类（查询/等待 = read；取消 = 变更插件侧 job 注册表
    /// = write——四档词表内最贴切的档）。
    fn operation(self) -> &'static str {
        match self {
            JobToolKind::Output | JobToolKind::Wait => "read",
            JobToolKind::Cancel => "write",
        }
    }

    fn description(self, prefix: &str) -> String {
        match self {
            JobToolKind::Output => format!(
                "查询原生插件 {prefix} 系异步任务的输出：返回「运行中」= 仍未完成；结果文本 = 已完成；「不存在或已被回收」= job_id 失效。"
            ),
            JobToolKind::Wait => format!(
                "阻塞等待原生插件 {prefix} 系异步任务完成并直接返回输出（timeout_secs 可调，缺省 120、上限 900；超时诚实返回「仍在运行」，可再次调用继续等）。"
            ),
            JobToolKind::Cancel => format!(
                "请求取消原生插件 {prefix} 系异步任务（尽力语义——受理 ≠ 一定取消成功，是否成功看后续查询）。"
            ),
        }
    }

    fn parameters(self) -> serde_json::Value {
        let job_id = serde_json::json!({
            "job_id": {
                "type": "string",
                "description": "异步工具受理时返回的 job_id",
            }
        });
        match self {
            JobToolKind::Output | JobToolKind::Cancel => serde_json::json!({
                "type": "object",
                "properties": job_id,
                "required": ["job_id"],
            }),
            JobToolKind::Wait => {
                let mut props = job_id;
                props["timeout_secs"] = serde_json::json!({
                    "type": "integer",
                    "description": "等待上限秒数（缺省 120，上限 900）",
                });
                serde_json::json!({
                    "type": "object",
                    "properties": props,
                    "required": ["job_id"],
                })
            }
        }
    }
}

/// 伴生 job 工具桥。
struct NativeJobToolBridge {
    plugin: String,
    prefix: String,
    kind: JobToolKind,
    /// 伴生工具随其服务的 async 工具最宽档（companion_min_tier）。
    min_tier: String,
    handle: NativePluginHandle,
    audit: Option<NativeAuditLogger>,
}

impl NativeJobToolBridge {
    /// 解析 job_id 参数（三种伴生工具共用）。
    fn parse_job_id(args: &str) -> Result<String, String> {
        let parsed: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("参数 JSON 解析失败: {e}"))?;
        let job_id = parsed
            .get("job_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "缺少必填参数 job_id（string）".to_string())?
            .to_string();
        if job_id.is_empty() || job_id.len() > 256 {
            return Err("job_id 非法（空或超 256 字符）".to_string());
        }
        Ok(job_id)
    }

    /// 单次轮询（FFI + 信封解析）。
    async fn poll_raw(&self, job_id: &str) -> Result<NpJobStatus, String> {
        let Some(f) = self.handle.job_poll else {
            return Err(format!(
                "插件 {} 的 np_job_poll 缺席（异步面契约破损——装载期本应拒载）",
                self.plugin
            ));
        };
        let job_c = CString::new(job_id).map_err(|_| "job_id 含 NUL 字节".to_string())?;
        let h = self.handle;
        let raw = plugin_string_call(h, move || unsafe { f(job_c.as_ptr()) }).await?;
        NpJobStatus::parse(&raw).map_err(|e| format!("job status 信封校验失败: {e}"))
    }

    /// done 终态映射（output 单查 / wait 收尾共用）。
    async fn map_done(&self, st: &NpJobStatus, context: &RequestContext) -> Result<String, String> {
        let scanned = rescan_output_credentials(
            &self.audit,
            &self.plugin,
            &job_tool_name(&self.prefix, self.kind.suffix()),
            &st.content,
            &context.session_key,
        );
        if st.is_error {
            Err(truncate_err(scanned))
        } else {
            Ok(cap_output(scanned))
        }
    }

    /// output：单次轮询 + 结果映射。
    async fn poll_and_map(&self, job_id: &str, context: &RequestContext) -> Result<String, String> {
        let st = self.poll_raw(job_id).await?;
        match st.status.as_str() {
            NpJobStatus::RUNNING => Ok(format!("job {job_id} 运行中")),
            NpJobStatus::UNKNOWN => Ok(format!("job {job_id} 不存在或已被回收（TTL）")),
            _ => self.map_done(&st, context).await,
        }
    }

    /// wait：轮询循环直到终态 / 诚实超时。
    async fn wait(
        &self,
        job_id: &str,
        timeout_secs: u64,
        context: &RequestContext,
    ) -> Result<String, String> {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        loop {
            let st = self.poll_raw(job_id).await?;
            match st.status.as_str() {
                NpJobStatus::DONE => return self.map_done(&st, context).await,
                NpJobStatus::UNKNOWN => {
                    return Ok(format!("job {job_id} 不存在或已被回收（TTL）"));
                }
                _ => {
                    if Instant::now() >= deadline {
                        return Ok(format!(
                            "等待超时（{timeout_secs}s）：job {job_id} 仍在运行。可再次 `{wait}` 继续等待，或用 `{out}` 单次查询。",
                            wait = job_tool_name(&self.prefix, "job_wait"),
                            out = job_tool_name(&self.prefix, "job_output"),
                        ));
                    }
                    tokio::time::sleep(JOB_POLL_INTERVAL).await;
                }
            }
        }
    }

    /// cancel：尽力语义映射（0 受理 / NOT_FOUND 回收 / 其余 rc 诚实报错）。
    async fn cancel(&self, job_id: &str) -> Result<String, String> {
        let Some(f) = self.handle.job_cancel else {
            return Err(format!(
                "插件 {} 的 np_job_cancel 缺席（异步面契约破损——装载期本应拒载）",
                self.plugin
            ));
        };
        let job_c = CString::new(job_id).map_err(|_| "job_id 含 NUL 字节".to_string())?;
        match plugin_int_call(move || unsafe { f(job_c.as_ptr()) }).await? {
            0 => Ok(format!(
                "取消请求已受理（尽力语义；job {job_id} 是否成功取消看后续查询）"
            )),
            NP_ERR_NOT_FOUND => Ok(format!("job {job_id} 不存在或已被回收")),
            rc => Err(format!("np_job_cancel 失败 rc={rc}")),
        }
    }
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::Tool for NativeJobToolBridge {
    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String> {
        let job_id = Self::parse_job_id(args)?;
        match self.kind {
            JobToolKind::Output => self.poll_and_map(&job_id, context).await,
            JobToolKind::Wait => {
                let timeout_secs = serde_json::from_str::<serde_json::Value>(args)
                    .ok()
                    .and_then(|v| v.get("timeout_secs").and_then(|t| t.as_u64()))
                    .unwrap_or(JOB_WAIT_DEFAULT_SECS)
                    .clamp(1, JOB_WAIT_MAX_SECS);
                self.wait(&job_id, timeout_secs, context).await
            }
            JobToolKind::Cancel => self.cancel(&job_id).await,
        }
    }

    fn description(&self) -> String {
        self.kind.description(&self.prefix)
    }

    fn parameters(&self) -> serde_json::Value {
        self.kind.parameters()
    }

    fn preview(&self, _args: &str) -> Option<nemesis_agent::r#loop::FileChange> {
        None
    }

    fn is_read_only(&self) -> bool {
        self.kind.operation() == "read"
    }

    fn min_tier(&self) -> Option<&str> {
        Some(&self.min_tier)
    }
}

// ---------------------------------------------------------------------------
// 装配入口（register + 声明式 ABAC；WASM register_plugin_tools 同款形态）
// ---------------------------------------------------------------------------

/// WASM 桥同款映射（`PluginToolBridge::map_operation` 同构——四档显式映射；
/// 空串/未知 → None = 不声明 → dispatch 未注册名 fail-closed CRITICAL）。
fn map_operation(op: &str) -> Option<nemesis_security::types::OperationType> {
    use nemesis_security::types::OperationType;
    match op {
        "read" => Some(OperationType::FileRead),
        "write" => Some(OperationType::FileWrite),
        "exec" => Some(OperationType::ProcessExec),
        "network" => Some(OperationType::NetworkRequest),
        _ => None,
    }
}

/// 伴生 job 工具的 min_tier = 全部 async 工具中**最宽档**（least
/// restrictive）。理由：async 工具在某档可用，其伴生查询工具必须同档可用
/// ——否则受理了却取不回输出（半截流程）。刻度与 nemesis-agent
/// `plugin_min_tier_rank` 同词表同序（该函数 pub(crate) 不可跨 crate 复用；
/// 未知值按 big 兜底——与那边语义一致）。
fn companion_min_tier(tools: &[NpToolDescriptor]) -> String {
    let mut best_rank = 3u8;
    for d in tools.iter().filter(|d| d.mode == "async") {
        let r = match d.min_tier.as_str() {
            "mini" => 0,
            "normal" => 1,
            _ => 2,
        };
        best_rank = best_rank.min(r);
    }
    match best_rank {
        0 => "mini".to_string(),
        1 => "normal".to_string(),
        _ => "big".to_string(),
    }
}

/// 把已装载原生插件的工具面桥接进 agent loop（装配点每次 loop 重建调用）。
/// 返回注册数（含伴生 job 工具）。全名 = `<前缀>_<裸名>`（两段各自已过
/// 装载期词表校验，拼接恒属词表——64 帽只约束单段，拼接名不再复验）；
/// 插件永不卸载（进程生命周期）→ 声明不撤销。
pub fn register_native_plugin_tools(
    agent_loop: &mut nemesis_agent::r#loop::AgentLoop,
    plugin: &crate::native_plugin_loader::LoadedNativePlugin,
    workspace: &str,
    audit: Option<NativeAuditLogger>,
) -> usize {
    let mut registered = 0usize;
    for d in &plugin.tools {
        let full = format!("{}_{}", plugin.prefix, d.name);
        if let Some(op) = map_operation(&d.operation_type) {
            nemesis_security::types::declare_tool_operation(&full, op);
        }
        agent_loop.register_tool(
            full.clone(),
            Box::new(NativeToolBridge {
                plugin: plugin.name.clone(),
                full_name: full,
                bare_name: d.name.clone(),
                desc: d.clone(),
                prefix: plugin.prefix.clone(),
                handle: plugin.handle,
                workspace: workspace.to_string(),
                audit: audit.clone(),
            }),
        );
        registered += 1;
    }
    // 伴生 job 三件套：仅存在 async 工具时注册（同步面插件无 job 可查）。
    if plugin.tools.iter().any(|d| d.mode == "async") {
        let min_tier = companion_min_tier(&plugin.tools);
        for kind in [JobToolKind::Output, JobToolKind::Wait, JobToolKind::Cancel] {
            let full = job_tool_name(&plugin.prefix, kind.suffix());
            let op = map_operation(kind.operation()).expect("伴生工具操作类恒合法");
            nemesis_security::types::declare_tool_operation(&full, op);
            agent_loop.register_tool(
                full,
                Box::new(NativeJobToolBridge {
                    plugin: plugin.name.clone(),
                    prefix: plugin.prefix.clone(),
                    kind,
                    min_tier: min_tier.clone(),
                    handle: plugin.handle,
                    audit: audit.clone(),
                }),
            );
            registered += 1;
        }
    }
    registered
}

#[cfg(test)]
mod tests;
