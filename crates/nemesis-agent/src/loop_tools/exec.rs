// ---------------------------------------------------------------------------
// 机械拆分：本文件内容由 loop_tools.rs 原样搬入（纯代码搬家，行为零变更）。
// ---------------------------------------------------------------------------

use super::*;

use crate::background_registry::{BackgroundProcessRegistry, JobOrigin, resolve_cwd};
use nemesis_utils::child_decode::decode_child_output;
use std::collections::VecDeque;
use std::time::Instant;

/// exec 执行中输出流 hook（2026-11-08 子进程实时输出与完成唤醒）：
/// 参数 (context, tail, total_bytes)。None = 旧行为（执行中输出不可见，
/// 返回值路径不受影响——tee 只旁挂观测，不碰返回字节）。
pub type ExecOutputHook = Arc<dyn Fn(&RequestContext, &str, u64) + Send + Sync>;

/// editor 开关（Full Access）围栏闸闭包类型——与文件围栏
/// `WorkspaceBoundary::editor_gate` 同形同源（`EditorAccessState::
/// fence_gate()` 产出，内部委托 evaluate，两层判定不分叉）。
/// exec 族消费口径见 [`cwd_gate_allows`]。
pub type EditorGate = Arc<dyn Fn(&str, bool) -> bool + Send + Sync>;

/// exec 族 cwd 围栏 × editor 开关联合裁决（editor 开关 × exec 围栏两层
/// 不认账修复）。Full Access 体系里 exec 族是「不分内外整体放行」族
/// （nemesis-security editor_access.rs 设计原文），闭包读族臂
/// （is_write_delete=false）正是该语义的载体——该臂不看路径参数。
/// gate 缺席 = false（围栏维持拒绝；基线/测试/exec_worker 默认构造
/// 旧行为字节不变）。gate 只能把拒绝翻成放行，界内检查与 restrict=false
/// 路径都碰不到。
pub(crate) fn cwd_gate_allows(gate: Option<&EditorGate>, target: &str) -> bool {
    gate.map(|g| g(target, false)).unwrap_or(false)
}

/// exec 族界外拒绝文案的稳定子串锚点（与 [`cwd_denied_message`] 同源；
/// dispatch 侧 enrich 双锚点之一——fs 族锚 [`OUTSIDE_WORKSPACE_DENIAL_MARKER`]）。
pub(crate) const CWD_DENIAL_MARKER: &str = "is outside workspace";

/// exec 族界外拒绝消息（含解锁指引）。刻意不提「全部放行」——它解锁的
/// 是审批层不是这道闸，写了会复刻用户困惑。2026-12-24 拍板：该文案命中
/// 本锚点后由 dispatch 侧 enrich 统一附加放行根清单（与 fs 族同款）。
pub(crate) fn cwd_denied_message(cwd: &str) -> String {
    format!(
        "Access denied: path '{}' {}（工作区外执行受限：可开启会话 Full Access 解锁，或将该目录注册为项目）",
        cwd, CWD_DENIAL_MARKER
    )
}

/// 流式尾窗字符上限（lossy utf8；多字节安全截尾见 `tail_chars`）。
pub(crate) const EXEC_TAIL_CHARS: usize = 2048;

/// tee 节流间隔：发布面事件频率钳制（300ms 一窗；终 flush 不节流）。
pub(crate) const EXEC_TEE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(300);

/// 流式尾窗字节窗口：窗口内字节参与下一次发布；窗口外（更早）的字节被
/// 丢弃——ToolOutput 是**易逝观测面**（替换式尾窗，非增量流），节流窗
/// 之间的中间字节不补发，全文以工具返回值为权威源（loop 层 spill/prune
/// 闸照常治理）。
pub(crate) const EXEC_TEE_WINDOW_BYTES: usize = 16 * 1024;

/// 单次 exec 调用的共享 tee 状态（stdout/stderr 两个排水任务各持
/// `Arc<Mutex<_>>`，合流交错与终端观感一致）。字段只被排水任务触碰
/// （std Mutex，无跨 await 持锁）。
pub(crate) struct StreamTeeState {
    hook: ExecOutputHook,
    context: RequestContext,
    window: VecDeque<u8>,
    produced: u64,
    last_emit: Instant,
}

impl StreamTeeState {
    pub(crate) fn new(hook: ExecOutputHook, context: RequestContext) -> Self {
        Self {
            hook,
            context,
            window: VecDeque::new(),
            produced: 0,
            last_emit: Instant::now(),
        }
    }

    /// 排水任务每读到一个原始 chunk 调一次：计数 + 进窗 + 节流发布。
    fn feed(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.produced += chunk.len() as u64;
        self.window.extend(chunk);
        while self.window.len() > EXEC_TEE_WINDOW_BYTES {
            self.window.pop_front();
        }
        let now = Instant::now();
        if now.duration_since(self.last_emit) >= EXEC_TEE_INTERVAL {
            self.last_emit = now;
            self.emit();
        }
    }

    /// 排水收尾（EOF）兜底 flush：节流窗内最后一段不丢。窗空则跳过
    /// （零输出命令不发明空事件）。
    fn finish(&mut self) {
        if self.window.is_empty() {
            return;
        }
        self.emit();
    }

    fn emit(&self) {
        let bytes: Vec<u8> = self.window.iter().copied().collect();
        let tail = tail_chars(&decode_child_output(&bytes), EXEC_TAIL_CHARS);
        (self.hook)(&self.context, &tail, self.produced);
    }
}

/// A tool that executes shell commands.
///
/// Mirrors Go's `ExecTool` which is registered as "exec" in the agent.
///
/// 输出留存契约：本工具**不做工具内截断**——全量输出返回给
/// agent loop，由 loop 层两档闸统一治理（`spill.rs` ≥65536 字符全量落盘
/// `<workspace>/logs/spill/` + locator 回灌；`prune.rs` 8193..65535 head+tail
/// 内联收窄）。工具层再截一刀会让全量字节在生产路径上不可恢复，且与
/// loop 闸双重截断；如需调整阈值改 spill/prune 常量，勿在本工具加截断。
pub struct ExecTool {
    workspace: String,
    restrict: bool,
    /// 编译好的 deny 词表（2026-11-08 接线激活 `tools.exec.*`；2026-11-20
    /// 元数据化）。`new` = 内置默认词表（`nemesis_tools::shell::
    /// DEFAULT_EXEC_DENY_ENTRIES` 单一真相源）；`new_with_config` 接自定义
    /// 词表（空表回落默认）。**构造期刻意不提供「清空全部词表」形态**——
    /// 构造期字段只是热读失败时的兜底快照；config 层的总开关见
    /// `tools.exec.deny_enabled`（2026-12-09，经热读路径生效，关闭时
    /// WARN 留痕；本字段不感知，兜底恒有防线）。
    deny_entries: Vec<CompiledDenyEntry>,
    /// 执行中输出流 hook（2026-11-08）：None = 旧行为（默认构造——基线
    /// 注册、executor 分离路径、全部既有测试逐字节不变）。
    hook: Option<ExecOutputHook>,
    /// timeout clamp 上限（2026-11-08 config 化；`tools.exec.max_timeout_secs`
    /// 部署主权参数）。默认 600 = 旧行为字节不变；registry 按配置链式覆写。
    max_timeout_secs: u64,
    /// editor 开关（Full Access）围栏闸：界外 cwd 拒绝分支先问一次（见
    /// [`cwd_gate_allows`]）。None = 旧行为（默认构造——基线注册、
    /// executor 分离路径、全部既有测试逐字节不变）。
    editor_gate: Option<EditorGate>,
    /// 统一围栏（2026-12-23）：Some 时工作目录放行域走
    /// `WorkspaceBoundary::allows_cwd`（主根 ∪ 附加放行根——项目会话扩展
    /// 目录经 extra_roots 并入）；None = 旧行为（单根比对——基线注册、
    /// 全部既有测试逐字节不变）。
    boundary: Option<Arc<WorkspaceBoundary>>,
    /// exec 超时收编目标（2026-11-16 B43：exec 超时自动后台化）：gateway
    /// 生产装配注入（`SharedToolConfig.background_registry` 同源单例）。
    /// 超时不再树杀——仍在跑的子进程收编进后台注册表继续跑，模型收到
    /// job_id + background_output/background_kill 指引，完成时经完成唤醒
    /// 回灌会话。None = 旧行为（超时树杀——默认构造、executor 分离子
    /// 进程〔exec_worker 不注入注册表〕、受限文件捕获形态、全部既有测试
    /// 逐字节不变）。
    background_registry: Option<Arc<BackgroundProcessRegistry>>,
    /// 热读源（2026-11-20 C4 热生效语义）：Some(config.json) = 消费点
    /// （execute/parameters）前 mtime 检测现读 `tools.exec` 段——deny 词表
    /// 重编 + max_timeout 更新，改键**下次执行即生效**（无需重启）。
    /// None = 构造期字段旧行为字节不变（基线注册 / executor 分离 /
    /// 测试构造）。语义与 registry 装配臂同源：`deny_enabled=false`=
    /// 整表关闭（2026-12-09 总开关，deny_extra 仍生效）、开+非空=
    /// 自定义词表、其余=内置默认；max 0/缺省=600。
    exec_config_path: Option<std::path::PathBuf>,
    /// mtime 缓存：上次热读 (mtime, 生效值)。None = 尚未热读过（首次
    /// 消费即触发现读——装配期注入值与磁盘现值的窗口期差异一并覆盖）。
    /// std Mutex：热读是同步 fs stat + 小 JSON 解析，无跨 await 持锁。
    runtime_cache: std::sync::Mutex<Option<(std::time::SystemTime, ExecRuntimeCfg)>>,
    /// 热读失败 warn 一次性闸：mtime/config 读失败每次消费都会走到——
    /// 首次 warn 留痕，后续 debug 防刷屏；读成功后复位重上膛。
    hot_read_warned: std::sync::atomic::AtomicBool,
    /// deny 拦截审计钩子（2026-11-20 危险闸页面，见 [`DenyAuditHook`]）。
    /// None = 旧行为（只 WARN 日志，无审计链记账）。
    deny_audit_hook: Option<DenyAuditHook>,
}

/// exec 生效运行时值（2026-11-20 C4 热读载体）：deny 词表 + timeout
/// 上限。path 缺席时消费点直读构造期字段，不经过本结构；regex 内部
/// Arc，整表克隆是引用计数开销，execute/parameters 频率下可忽略。
/// pub(super)：热读语义测试（`exec_hot_read_tests`）直接消费字段。
pub(super) struct ExecRuntimeCfg {
    pub(super) max_timeout_secs: u64,
    pub(super) deny_entries: Vec<CompiledDenyEntry>,
}

/// deny 拦截审计钩子（2026-11-20 危险闸页面）：参数 (命令前 200 字符,
/// 规则 name)。装配期注入（`SharedToolConfig.deny_audit_hook` →
/// registry 分发 → `with_deny_audit_hook`），bot 侧从 SecurityPipeline
/// 构造（调 `append_direct_audit_event` 落审计链）。None = 诚实降级
/// （WARN 日志恒在场，不依赖本钩子）。
pub type DenyAuditHook = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// 编译后的 deny 词条（2026-11-20 危险闸元数据化）：内置词条带
/// name/category/severity/reason 元数据（拒绝消息与危险闸页面消费）；
/// 自定义/追加条目 name 形如 `custom:N` / `extra:N`——结构上不可能
/// 伪装内置名（`deny_disabled` 只认内置 name，过滤臂自然无视）。
/// pub：[`build_effective_deny`] 是 pub 合成函数（WSAPI 保存面同源
/// 验证），返回类型必须同级可见。
#[derive(Debug, Clone)]
pub struct CompiledDenyEntry {
    pub name: String,
    pub category: String,
    pub severity: String,
    pub reason: String,
    pub regex: regex::Regex,
}

impl CompiledDenyEntry {
    /// 内置词条编译（nemesis-tools 单一真相源投影；pattern 全部有效——
    /// 该 crate 测试钉死，这里防御性逐条 warn 丢弃）。
    fn builtin(e: &nemesis_tools::shell::DenyEntry) -> Option<Self> {
        match regex::Regex::new(e.pattern) {
            Ok(regex) => Some(Self {
                name: e.name.to_string(),
                category: e.category.to_string(),
                severity: e.severity.to_string(),
                reason: e.reason.to_string(),
                regex,
            }),
            Err(err) => {
                tracing::warn!("[Tools] invalid builtin deny pattern {:?}: {}", e.name, err);
                None
            }
        }
    }

    /// 自定义/追加正则编译：name = `{tag}:{下标}`（不可伪装内置名）。
    fn dynamic(pattern: &str, tag: &str, idx: usize) -> Option<Self> {
        match regex::Regex::new(pattern) {
            Ok(regex) => Some(Self {
                name: format!("{tag}:{idx}"),
                category: "custom".to_string(),
                severity: "medium".to_string(),
                reason: format!("自定义规则：{pattern}"),
                regex,
            }),
            Err(err) => {
                tracing::warn!("[Tools] invalid {tag} deny pattern #{idx} {pattern:?}: {err}");
                None
            }
        }
    }
}

/// 内置默认词表编译（42 条单一真相源投影）。
fn builtin_deny_entries() -> Vec<CompiledDenyEntry> {
    nemesis_tools::shell::DEFAULT_EXEC_DENY_ENTRIES
        .iter()
        .filter_map(CompiledDenyEntry::builtin)
        .collect()
}

/// 生效词表合成（2026-11-20 危险闸语义，单一纯函数，热读路径消费）：
/// 0. `deny_enabled=false`（2026-12-09 总开关）= 内置 42 条与 custom
///    替换表**整表不参与**（WARN 留痕——防线被 config 显式关闭必须是
///    有声动作）；`deny_extra` 不受总开关管辖，仍照常追加（关闭总闸
///    ≠ 作废用户显式意志）；
/// 1. base = 内置默认；`enable_deny_patterns` 开 + custom 非空 = 整表
///    替换（高级出口，UI 不暴露；全失败回落内置——现语义不变）；
/// 2. `deny_disabled` 按 name 过滤（只关点名的条目，其余防线保留）；
/// 3. `deny_extra` 追加（编译失败逐条丢弃 + warn，不清空不回落——
///    内置未关条目防线仍在；总开关开着的常态下不存在全放行形态，
///    全放行 = 用户显式关 `deny_enabled`）。
///
/// pub：WSAPI 保存面（nemesis-web exec_deny_tests）以同一函数验证
/// 「盘上 config 形态可被同源消费」——合成语义单点，不复制。
pub fn build_effective_deny(exec: &nemesis_config::ExecConfig) -> Vec<CompiledDenyEntry> {
    // BUG-20261214-014：deny 关闭态 WARN 节流——本函数在 exec 热读路径
    // 消费（每 execute 前 mtime 检测，config.json 每次 mtime 变化后的
    // 首次执行都重建词表重发本 WARN；dashboard 配置保存 / 运行期 RMW
    // 写盘都会 bump mtime），不节流 = 逐次刷屏。同模块 warn_read_failure
    // 同款纪律：首次 warn 后续 debug，开关回开（deny_enabled=true 臂）
    // 复位重上膛。
    static DENY_DISABLED_WARNED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    let base = if !exec.deny_enabled {
        if !DENY_DISABLED_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::warn!(
                "[Tools] exec deny gate DISABLED by config (tools.exec.deny_enabled=false) — \
                 builtin deny wordlist and custom replacement are both off; deny_extra still applies"
            );
        } else {
            tracing::debug!("[Tools] exec deny gate DISABLED (续，热读重建)——保持关闭态");
        }
        Vec::new()
    } else {
        DENY_DISABLED_WARNED.store(false, std::sync::atomic::Ordering::Relaxed);
        if exec.enable_deny_patterns && !exec.custom_deny_patterns.is_empty() {
            let compiled: Vec<CompiledDenyEntry> = exec
                .custom_deny_patterns
                .iter()
                .enumerate()
                .filter_map(|(i, p)| CompiledDenyEntry::dynamic(p, "custom", i))
                .collect();
            if compiled.is_empty() {
                tracing::warn!(
                    "[Tools] all custom deny patterns failed to compile — falling back to builtin defaults"
                );
                builtin_deny_entries()
            } else {
                info!(
                    "[Tools] exec custom deny patterns active ({} entries)",
                    compiled.len()
                );
                compiled
            }
        } else {
            builtin_deny_entries()
        }
    };
    let mut effective: Vec<CompiledDenyEntry> = base
        .into_iter()
        .filter(|e| !exec.deny_disabled.iter().any(|d| d == &e.name))
        .collect();
    for (i, p) in exec.deny_extra.iter().enumerate() {
        if let Some(entry) = CompiledDenyEntry::dynamic(p, "extra", i) {
            effective.push(entry);
        }
    }
    effective
}

/// 构造期词表编译（旧 `compile_deny_patterns` 形态——custom 非空 =
/// 替换、否则内置默认；**不含** deny_disabled/extra——这两个键经热读
/// 路径生效（`exec_config_path` 在场），构造期值只是热读失败时的兜底
/// 快照。registry 装配臂与 `new_with_config` 消费）。
fn compile_deny_patterns(custom: Option<&[&str]>) -> Vec<CompiledDenyEntry> {
    match custom {
        Some(p) if !p.is_empty() => {
            let compiled: Vec<CompiledDenyEntry> = p
                .iter()
                .enumerate()
                .filter_map(|(i, s)| CompiledDenyEntry::dynamic(s, "custom", i))
                .collect();
            if compiled.is_empty() {
                // 自定义词表全部编译失败 = 连一条防线都不剩——回落默认词表，
                // 不静默变全放行。
                tracing::warn!(
                    "[Tools] all custom deny patterns failed to compile — falling back to builtin defaults"
                );
                return builtin_deny_entries();
            }
            info!(
                "[Tools] exec custom deny patterns active ({} entries)",
                compiled.len()
            );
            compiled
        }
        _ => builtin_deny_entries(),
    }
}

/// `env` 槽 schema（vault 计划方案 A，2026-11-11）：exec / run_script /
/// run_checks / background_start 四工具共用同一份 schema（指引模型凭据
/// 走槽位引用，勿进命令行——进程列表全用户可见是已知泄漏面）。函数形态
/// （`json!` 含堆分配进不了 const）。
pub(crate) fn env_slot_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "description": "Optional environment variables for this command only (never inherited by other calls). Values must be strings; pass credentials as vault:<alias> references (e.g. {\"API_TOKEN\": \"vault:jira/token\"}) — aliases are resolved to real values just before execution and never enter your context, history, or logs. Never put credentials in the command string itself (process lists expose them)",
        "additionalProperties": {"type": "string"}
    })
}

/// 解析工具 args 的 `env` 槽（vault 计划方案 A）：`{"K": "v"}` 字符串
/// 对象 → (k, v) 对列表。调用时机在 dispatch 凭据注入之后——声明槽
/// （`credential_arg_keys=["env"]`）里的 `vault:<alias>` 已被改写为真值，
/// 字面量原样通过；本函数只做形态解析，不认识凭据语义。槽缺席/空对象
/// → `Ok(None)`（零行为变化）；形态错误（非对象/值非字符串）→ `Err`
/// fail loud（工具不执行，模型可自纠）。单一真相源：四个 exec 类工具
/// 共用（background_start 经 loop_tools 再导出引用）。
pub(crate) fn parse_env_slot(
    val: &serde_json::Value,
) -> Result<Option<Vec<(String, String)>>, String> {
    let Some(env) = val.get("env") else {
        return Ok(None);
    };
    let Some(obj) = env.as_object() else {
        return Err("Invalid 'env' argument: expected an object of string values".to_string());
    };
    if obj.is_empty() {
        return Ok(None);
    }
    let mut pairs = Vec::with_capacity(obj.len());
    for (k, v) in obj {
        let Some(s) = v.as_str() else {
            return Err(format!(
                "Invalid 'env' argument: value of '{k}' must be a string"
            ));
        };
        // 环境块硬校验（BUG-20261116-025）：std::process::Command::env
        // 对病态键值的处理不可依赖（Unix 即时 panic / Windows spawn 期
        // 通用错误），绕过本函数「形态错误 → Err fail loud」契约。
        // 校验器单一真相源在 nemesis-utils::env_sanitize::
        // check_env_slot_pair（guest exec 同源消费）；本单点覆盖
        // exec / run_checks / run_script / background_start 四消费方。
        nemesis_utils::env_sanitize::check_env_slot_pair(k, s)?;
        pairs.push((k.clone(), s.to_string()));
    }
    Ok(Some(pairs))
}

impl ExecTool {
    /// Create a new exec tool.
    pub fn new(workspace: &str, restrict: bool) -> Self {
        Self {
            workspace: workspace.to_string(),
            restrict,
            deny_entries: compile_deny_patterns(None),
            hook: None,
            max_timeout_secs: 600,
            editor_gate: None,
            boundary: None,
            background_registry: None,
            exec_config_path: None,
            runtime_cache: std::sync::Mutex::new(None),
            hot_read_warned: std::sync::atomic::AtomicBool::new(false),
            deny_audit_hook: None,
        }
    }

    /// Create an exec tool with a custom deny word-list (2026-11-08 接线
    /// 激活 `tools.exec.*` 死键)。与 Go 版 `NewExecToolWithConfig` 的
    /// **差异是刻意的**：Go 版 `enable=false` 清空全部词表全放行；这里
    /// `custom` 空/None 一律回落内置默认词表（装配侧语义「关 = 默认词表、
    /// 开 + 非空 = 自定义」，见 SharedToolConfig 注）。全放行唯一出口 =
    /// config `tools.exec.deny_enabled=false`（2026-12-09 总开关，热读
    /// 路径生效 + WARN 留痕；本构造词表只是热读失败时的兜底快照）。
    pub fn new_with_config(
        workspace: &str,
        restrict: bool,
        custom_deny_patterns: Option<&[&str]>,
    ) -> Self {
        Self {
            workspace: workspace.to_string(),
            restrict,
            deny_entries: compile_deny_patterns(custom_deny_patterns),
            hook: None,
            max_timeout_secs: 600,
            editor_gate: None,
            boundary: None,
            background_registry: None,
            exec_config_path: None,
            runtime_cache: std::sync::Mutex::new(None),
            hot_read_warned: std::sync::atomic::AtomicBool::new(false),
            deny_audit_hook: None,
        }
    }

    /// 执行中输出流形态（2026-11-08 子进程实时输出与完成唤醒）：stdout/
    /// stderr 排水任务旁挂节流 tee，执行中以 [`AgentEvent::ToolOutput`]
    /// （nemesis-types）流出尾窗——Chat 页执行中可见中间输出。返回值
    /// 路径字节不变（tee 只观测不改写）。
    pub fn new_with_output_hook(workspace: &str, restrict: bool, hook: ExecOutputHook) -> Self {
        Self {
            workspace: workspace.to_string(),
            restrict,
            deny_entries: compile_deny_patterns(None),
            hook: Some(hook),
            max_timeout_secs: 600,
            editor_gate: None,
            boundary: None,
            background_registry: None,
            exec_config_path: None,
            runtime_cache: std::sync::Mutex::new(None),
            hot_read_warned: std::sync::atomic::AtomicBool::new(false),
            deny_audit_hook: None,
        }
    }

    /// timeout clamp 上限覆写（2026-11-08 config 化：`tools.exec.
    /// max_timeout_secs`，0/缺省=600 旧行为）。链式——registry 构造后调用。
    pub fn with_max_timeout_secs(mut self, cap: u64) -> Self {
        self.max_timeout_secs = cap;
        self
    }

    /// 执行中输出流 hook 链式覆写（与 `with_max_timeout_secs` 同款链式
    /// 形态）：deny 词表活跃时与 `new_with_config` 组合——两个配置面
    /// （词表 × hook）互不排斥。
    pub fn with_output_hook(mut self, hook: ExecOutputHook) -> Self {
        self.hook = Some(hook);
        self
    }

    /// editor 开关（Full Access）围栏闸链式注入（registry 从
    /// `SharedToolConfig.workspace_boundary.editor_gate` 提取分发）。
    /// None = 旧行为。
    pub fn with_editor_gate(mut self, gate: Option<EditorGate>) -> Self {
        self.editor_gate = gate;
        self
    }

    /// 统一围栏链式注入（2026-12-23）：registry 从
    /// `SharedToolConfig.workspace_boundary` 分发（grep/文件工具同款）。
    /// Some = 工作目录放行域多根化（`WorkspaceBoundary::allows_cwd`）；
    /// 缺省 None = 旧行为（单根比对）。
    pub fn with_boundary(mut self, boundary: Arc<WorkspaceBoundary>) -> Self {
        self.boundary = Some(boundary);
        self
    }

    /// exec 超时收编目标链式注入（2026-11-16 B43；registry 从
    /// `SharedToolConfig.background_registry` 提取分发）。None = 旧行为
    /// （超时树杀——收编是 gateway 生产装配的增益面，默认构造全部保持
    /// 原语义）。
    pub fn with_background_registry(
        mut self,
        registry: Option<Arc<BackgroundProcessRegistry>>,
    ) -> Self {
        self.background_registry = registry;
        self
    }

    /// 热读源注入（2026-11-20 C4 热生效语义）：registry 从
    /// `SharedToolConfig.exec_config_path` 提取分发。Some = 消费点现读
    /// 语义（见字段注）；None（缺省）= 构造期字段旧行为。
    pub fn with_exec_config_path(mut self, path: Option<std::path::PathBuf>) -> Self {
        self.exec_config_path = path;
        self
    }

    /// deny 拦截审计钩子链式注入（2026-11-20 危险闸页面；registry 从
    /// `SharedToolConfig.deny_audit_hook` 提取分发）。None = 旧行为
    /// （只 WARN 日志，无审计链记账——基线/测试/exec_worker 默认构造）。
    pub fn with_deny_audit_hook(mut self, hook: Option<DenyAuditHook>) -> Self {
        self.deny_audit_hook = hook;
        self
    }

    /// 生效运行时值快照（2026-11-20 C4 热读）：path 在场 → 每次消费前
    /// mtime 检测，首读或 mtime 变化才 load_config 重读 `tools.exec` 段
    /// 重编词表；读失败诚实降级保持上次生效值（缓存空 = 构造期值）+
    /// 首次 warn 后续 debug；path 缺席 → 构造期字段（旧行为字节不变，
    /// 零额外开销）。
    pub(super) fn runtime_snapshot(&self) -> ExecRuntimeCfg {
        let Some(path) = self.exec_config_path.as_ref() else {
            return ExecRuntimeCfg {
                max_timeout_secs: self.max_timeout_secs,
                deny_entries: self.deny_entries.clone(),
            };
        };
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        let mut cache = self
            .runtime_cache
            .lock()
            .expect("exec runtime cache mutex poisoned");
        // 缓存命中（mtime 一致）→ 免读免编。
        if let (Some(m), Some((last, cfg))) = (mtime, cache.as_ref())
            && m == *last
        {
            return ExecRuntimeCfg {
                max_timeout_secs: cfg.max_timeout_secs,
                deny_entries: cfg.deny_entries.clone(),
            };
        }
        // 首读 / mtime 变化 / mtime 丢失 → 现读。
        match mtime.zip(Self::read_exec_runtime(path)) {
            Some((m, fresh)) => {
                *cache = Some((
                    m,
                    ExecRuntimeCfg {
                        max_timeout_secs: fresh.max_timeout_secs,
                        deny_entries: fresh.deny_entries.clone(),
                    },
                ));
                self.hot_read_warned
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                fresh
            }
            None => {
                // 读失败：诚实降级——保持上次生效值，缓存空 = 构造期值。
                Self::warn_read_failure(&self.hot_read_warned, path);
                if let Some((_, cfg)) = cache.as_ref() {
                    ExecRuntimeCfg {
                        max_timeout_secs: cfg.max_timeout_secs,
                        deny_entries: cfg.deny_entries.clone(),
                    }
                } else {
                    ExecRuntimeCfg {
                        max_timeout_secs: self.max_timeout_secs,
                        deny_entries: self.deny_entries.clone(),
                    }
                }
            }
        }
    }

    /// 现读 config.json `tools.exec` 段 → 生效值。语义与 registry 装配
    /// 臂同源，单一入口 [`build_effective_deny`]（2026-12-09 总开关
    /// `deny_enabled=false` = 整表关闭〔deny_extra 仍生效〕；开 + 非空 =
    /// 自定义词表替换；disabled 按 name 过滤 + extra 追加）；
    /// `max_timeout_secs` 0/缺省 = 600。读失败 = None（调用方降级，
    /// 不炸工具）。
    pub(super) fn read_exec_runtime(path: &std::path::Path) -> Option<ExecRuntimeCfg> {
        let cfg = nemesis_config::load_config(path).ok()?;
        let exec = &cfg.tools.exec;
        let deny_entries = build_effective_deny(exec);
        let max_timeout_secs = if exec.max_timeout_secs > 0 {
            exec.max_timeout_secs
        } else {
            600
        };
        Some(ExecRuntimeCfg {
            max_timeout_secs,
            deny_entries,
        })
    }

    /// 热读失败留痕：首次 warn，后续 debug（防每次消费刷屏）；读成功
    /// 复位重上膛（见 `hot_read_warned` 字段注）。
    fn warn_read_failure(flag: &std::sync::atomic::AtomicBool, path: &std::path::Path) {
        if !flag.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::warn!(
                "[Tools] exec hot-read: config 读失败（{}）——保持上次生效值（下次读成功自动恢复）",
                path.display()
            );
        } else {
            tracing::debug!("[Tools] exec hot-read: config 读失败（续）——保持上次生效值");
        }
    }

    /// deny 词表命中检查（构造期字段路径——热读路径见 `execute` 内
    /// `runtime_snapshot` + [`deny_hit_in`]）。生产路径已改走快照词表，
    /// 本方法保留给 deny 语义测试（`exec_deny_tests` 等经 pub(super)
    /// 访问基线词表行为——比对语义与 deny_hit_in 同源）。
    #[cfg(test)]
    pub(super) fn deny_hit(&self, command: &str) -> Option<CompiledDenyEntry> {
        deny_hit_in(&self.deny_entries, command).cloned()
    }
}

/// deny 词表命中检查（大小写不敏感——命令统一小写后比对，regex 词表
/// 自带 `\b` 词边界与 `(?i)` 内联开关）。命中 = Some(首个命中的词条，
/// 拒绝消息带 name/reason 元数据)。[`ExecTool`] 热读路径（快照词表）
/// 与 [`AsyncExecTool`] 构造期路径共用同一比对语义。
pub(super) fn deny_hit_in<'a>(
    entries: &'a [CompiledDenyEntry],
    command: &str,
) -> Option<&'a CompiledDenyEntry> {
    let lowered = command.to_lowercase();
    entries.iter().find(|e| e.regex.is_match(&lowered))
}

/// deny 拒绝消息（2026-11-20 危险闸页面）：带规则 name + 人话 reason +
/// 管理页指引（Owner 可在页面关单条解锁合法运维场景）。路径与侧栏编号
/// 一致（2026-11-21 编号定版：⑬ = 危险闸）。
pub(crate) fn deny_denied_message(entry: &CompiledDenyEntry) -> String {
    format!(
        "Command blocked by deny rule '{}': {}（命中危险命令词表，已拒绝执行；可在 安全 → ⑬危险闸 → 工具执行词表 中调整）",
        entry.name, entry.reason
    )
}

/// deny 命中统一收口（2026-11-20 留痕同批修——此前拦截无痕）：WARN 日志
/// （target=security，规则名/类别/档位 + 命令前 200 字符）+ 审计链闭包
/// （装配期注入，None = 诚实降级只有 WARN）→ 返回拒绝消息。命令预览按
/// 字符截断（多字节安全）。
fn deny_reject(command: &str, entry: &CompiledDenyEntry, hook: Option<&DenyAuditHook>) -> String {
    let preview: String = command.chars().take(200).collect();
    tracing::warn!(
        target: "security",
        "[exec-deny] rule={} category={} severity={} command={}",
        entry.name,
        entry.category,
        entry.severity,
        preview
    );
    if let Some(h) = hook {
        h(&preview, &entry.name);
    }
    deny_denied_message(entry)
}

/// exec 家族 deny 门（BUG-20261212-086）：危险闸 UI 名为「工具执行词表」
///（全家口径），旧形态仅 [`ExecTool`] 单点执法——run_script
///（interpreter/flag/script 全可控）、run_checks（filter 直接 format!
/// 进命令行）、background_start（command 直入 shell）三个生产兄弟
/// 全部零词表评估、零 deny 审计留痕。本门以同一真相源（`tools.exec`
/// 段 mtime 热读 + 同一 [`build_effective_deny`] 合成 + 同一审计钩子）
/// 给兄弟工具对齐执法。读失败降级 = 内置默认词表 + 600 帽（与 ExecTool
/// 构造期兜底同语义，防线不空）。实例自带独立 mtime 缓存（与 ExecTool
/// 各自查同一文件，语义一致；命中频度低，stat 成本可忽略）。
pub(crate) struct ExecFamilyDenyGate {
    path: Option<std::path::PathBuf>,
    cache: std::sync::Mutex<Option<(std::time::SystemTime, ExecRuntimeCfg)>>,
    hot_read_warned: std::sync::atomic::AtomicBool,
    audit_hook: Option<DenyAuditHook>,
}

impl ExecFamilyDenyGate {
    pub(crate) fn new(path: Option<std::path::PathBuf>, audit_hook: Option<DenyAuditHook>) -> Self {
        Self {
            path,
            cache: std::sync::Mutex::new(None),
            hot_read_warned: std::sync::atomic::AtomicBool::new(false),
            audit_hook,
        }
    }

    /// 生效运行时快照（mtime 守卫热读；path 缺席/读失败回落内置默认
    /// 词表 + 600 帽——防线不空，与 ExecTool 构造期兜底同语义）。
    fn snapshot(&self) -> ExecRuntimeCfg {
        let fallback = || ExecRuntimeCfg {
            max_timeout_secs: 600,
            deny_entries: builtin_deny_entries(),
        };
        let Some(path) = self.path.as_ref() else {
            return fallback();
        };
        let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        let mut cache = self
            .cache
            .lock()
            .expect("exec family deny cache mutex poisoned");
        if let (Some(m), Some((last, cfg))) = (mtime, cache.as_ref())
            && m == *last
        {
            return ExecRuntimeCfg {
                max_timeout_secs: cfg.max_timeout_secs,
                deny_entries: cfg.deny_entries.clone(),
            };
        }
        match mtime.zip(ExecTool::read_exec_runtime(std::path::Path::new(path))) {
            Some((m, fresh)) => {
                *cache = Some((
                    m,
                    ExecRuntimeCfg {
                        max_timeout_secs: fresh.max_timeout_secs,
                        deny_entries: fresh.deny_entries.clone(),
                    },
                ));
                self.hot_read_warned
                    .store(false, std::sync::atomic::Ordering::Relaxed);
                fresh
            }
            None => {
                ExecTool::warn_read_failure(&self.hot_read_warned, std::path::Path::new(path));
                if let Some((_, cfg)) = cache.as_ref() {
                    ExecRuntimeCfg {
                        max_timeout_secs: cfg.max_timeout_secs,
                        deny_entries: cfg.deny_entries.clone(),
                    }
                } else {
                    fallback()
                }
            }
        }
    }

    /// deny 词表命中检查（命中 → Err(拒绝消息)，含 WARN 日志 + 审计钩子
    /// 留痕——与 ExecTool 同一 [`deny_reject`] 收口）。
    pub(crate) fn check(&self, command: &str) -> Result<(), String> {
        let runtime = self.snapshot();
        match deny_hit_in(&runtime.deny_entries, command) {
            Some(hit) => Err(deny_reject(command, hit, self.audit_hook.as_ref())),
            None => Ok(()),
        }
    }

    /// timeout 部署帽（BUG-20261212-087：run_script 同族对齐
    /// `tools.exec.max_timeout_secs`——旁路帽 = estop 残留窗口失控）。
    pub(crate) fn max_timeout_secs(&self) -> u64 {
        self.snapshot().max_timeout_secs
    }
}

#[async_trait]
impl Tool for ExecTool {
    fn description(&self) -> String {
        "Execute a shell command and wait for completion. For credentials/secrets, pass \
         them via the env parameter as vault:<alias> references — never in the command \
         string (process lists, history, and logs expose it)."
            .to_string()
    }

    // vault（计划）：exec 类工具参与 `security.limits`
    // 的 exec 类别限额（滑动窗口 + 超限审批升级，见 loop/limits）。
    fn limit_categories(&self) -> &[&str] {
        &["exec"]
    }

    fn parameters(&self) -> serde_json::Value {
        // timeout 上限走热读快照（2026-11-20 C4）：改 `tools.exec.
        // max_timeout_secs` 后下一轮 tool defs 描述即新值（诚实 schema；
        // 词表热读见 execute）。path 缺席 = 构造期字段。
        let max = self.runtime_snapshot().max_timeout_secs;
        serde_json::json!({"type":"object","properties":{"command":{"type":"string","description":"Command to execute"},"timeout":{"type":"integer","description":format!("Timeout in seconds (default 30, max {})", max)},"cwd":{"type":"string","description":"Working directory"},"env":env_slot_schema()},"required":["command"]})
    }

    // vault 计划方案 A（2026-11-11）：env 槽承载凭据别名（模型传
    // {"VAR": "vault:<alias>"}，dispatch 最内层对象叶改写真值——
    // 上下文/历史/预览/审计只见别名）。
    fn credential_arg_keys(&self) -> &[&str] {
        &["env"]
    }

    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String> {
        let val: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("Invalid JSON arguments: {}", e))?;

        let command = val
            .get("command")
            .and_then(|v| v.as_str())
            .ok_or("Missing 'command' argument")?;

        // 生效运行时值（2026-11-20 C4 热读）：path 在场 → mtime 变化
        // 才重读 config `tools.exec` 段（deny 词表 + max_timeout，改键
        // 下次执行即生效）；path 缺席 = 构造期字段旧行为。
        let runtime = self.runtime_snapshot();

        // deny 词表检查（2026-11-08 接线激活；2026-11-20 危险闸：命中
        // 带 name/reason 元数据 + WARN 日志 + 审计链闭包——spawn 前第一道
        // shell 级词表闸，安全 8 层 pipeline 仍在 dispatch 前跑过，这里是
        // 工具层纵深。命中即拒，模型可换方法；Owner 可在危险闸页关单条）。
        if let Some(hit) = deny_hit_in(&runtime.deny_entries, command) {
            return Err(deny_reject(command, hit, self.deny_audit_hook.as_ref()));
        }

        let timeout_secs = exec_timeout_secs_capped(
            val.get("timeout").and_then(|v| v.as_u64()),
            runtime.max_timeout_secs,
        );

        // BUG-20261205-060：围栏校验与 spawn 锚定基准分裂——旧形态围栏验
        // workspace/<rel>，spawn 却把原始相对串传给 current_dir（按父进程
        // cwd 解释），实际跑在 <进程cwd>/<rel>，围栏可被绕过。统一走
        // resolve_cwd 单点：返回 workspace 锚定的绝对路径（围栏 + editor
        // 闸 + 拒绝消息语义全在该单点，与 background_start/delegate_start
        // 同源）。
        let cwd = resolve_cwd(
            &self.workspace,
            self.restrict,
            val.get("cwd").and_then(|v| v.as_str()),
            self.editor_gate.as_ref(),
            self.boundary.as_deref(),
        )?;

        // stdout/stderr 改为显式 piped——超时收尸后要从管道
        // 缓冲区读回进程被杀前已产生的残余输出（旧 `cmd.output()` 的管道随
        // future 取消一起丢弃，超时即全丢）。stdin 保持 null（见下）。
        // 平台 shell 形态抽到 `make_piped_shell_command`（与 run_checks
        // 共用同一定义）。
        let mut cmd = make_piped_shell_command(command);
        // 显式 env 槽（vault 计划方案 A）：make_piped_shell_command 内置
        // sanitize（剥继承凭据），显式 args env 在其后追加 = 声明意图语义
        // （sanitize 管继承面，env 管声明面）。值已由 dispatch 注入层把
        // `vault:` 别名改写为真值（credential_arg_keys=["env"] 声明槽）。
        if let Some(env) = parse_env_slot(&val)? {
            cmd.envs(env);
        }
        // workspace-dacl 受限模式下 piped→文件重定向
        // （std 匿名管道创建在受限令牌下必死，见 ShellOutputCapture 注释）。
        let mut capture = ShellOutputCapture::current()
            .map_err(|e| format!("Failed to prepare executor output capture: {e}"))?;
        if let Some(c) = capture.as_mut() {
            c.apply_to(&mut cmd);
        }

        // spawn 即挂子进程树守卫（Windows Job Object / Unix
        // 进程组）+ 会话注册——estop sweep 与守卫 Drop 都能收整棵树；正常
        // 完成路径 mark_complete 后 Drop 无操作（零行为变化）。
        let (guard, child) = crate::exec_tree::ExecTreeGuard::attach_and_register(
            cmd.current_dir(&cwd),
            Some(context.session_key.as_str()),
        )
        .map_err(|e| format!("Failed to execute command: {}", e))?;
        // Option 化（2026-11-16 B43）：超时收编按值移交 child 给注册表；
        // 不收编路径 take 回原 Child，语义不变（kill_on_drop 兜底随
        // Child 走——收编路径注册表持 Child，淘汰/注册表 Drop 照旧收杀）。
        let mut child = Some(child);
        // pid spawn 后即捕获：超时收编时 `child.id()` 可能已 None（进程已
        // 退未收尸的窗口）——收编失败回落树杀旧路径，不空转。
        let pid = child.as_ref().and_then(|c| c.id());

        // 管道读取必须**独立任务并发**进行——
        // ① 不能只 `child.wait()`：子进程写满 ~64KB 管道缓冲会阻塞在 write
        //    上永不退出，正常长输出路径会整体退化成超时；
        // ② 不能把管道移进被 timeout 包住的 future：超时取消时管道随 future
        //    一起 drop，残余输出照样丢。任务持管道所有权，与 wait 竞争无关；
        //    进程死后管道 EOF，任务自然收尾。（受限文件形态下 take 出 None，
        //    任务立即空返回；输出统一走 read_shell_output 出口。）
        // [SEALED 2026-11-08] 旧模式（执行中不可见）：排水任务裸排干，exec
        // 运行期间 Chat 页看不到任何中间输出（2026-11-08 用户实测 ping 场景
        // ——行业对照 openclaw/gemini-cli/codex 三家执行中输出全部实时可见）。
        // 保留备查；恢复 = 把下面 spawn_drain_pipe_forwardable 两行换回这两行。
        // let out_task = tokio::spawn(drain_pipe(child.stdout.take()));
        // let err_task = tokio::spawn(drain_pipe(child.stderr.take()));
        // ── 演进：2026-11-08 旁挂节流 tee（300ms 窗，执行中输出以
        // ToolOutput 事件流出）；2026-11-16 B43 起每 chunk 另进
        // [`ForwardAcc`] 共享格（超时收编的快照/接管源）。返回值路径
        // 逐字节不变（同一 drain_capped 尾窗累积）。
        let stream = self.hook.as_ref().map(|hook| {
            Arc::new(std::sync::Mutex::new(StreamTeeState::new(
                hook.clone(),
                context.clone(),
            )))
        });
        // [B43] 收编式排水：每 chunk 进共享累积格（超时收编的快照/接管
        // 源）+ 旁挂 tee（tee 语义不变）。收编时两格做原子「快照+换转发
        // 端」，输出流无缝移交注册表；正常路径 acc 只是多一份 1 MiB 上限
        // 的环形副本，随作用域丢弃。
        let out_acc = Arc::new(std::sync::Mutex::new(ForwardAcc::new()));
        let err_acc = Arc::new(std::sync::Mutex::new(ForwardAcc::new()));
        let child_ref = child.as_mut().expect("freshly attached child");
        let out_task =
            spawn_drain_pipe_forwardable(child_ref.stdout.take(), stream.clone(), out_acc.clone());
        let err_task =
            spawn_drain_pipe_forwardable(child_ref.stderr.take(), stream, err_acc.clone());

        let output = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), async {
            let c = child.as_mut().expect("child alive until wait completes");
            c.wait().await
        })
        .await;

        match output {
            Ok(Ok(status)) => {
                let (stdout, stderr) = read_shell_output(capture, out_task, err_task).await;
                if status.success() {
                    guard.mark_complete();
                    Ok(if stdout.is_empty() {
                        "(no output)".to_string()
                    } else {
                        stdout
                    })
                } else {
                    guard.mark_complete();
                    let mut text = format!(
                        "Exit code: {}\nstdout: {}\nstderr: {}",
                        status.code().unwrap_or(-1),
                        stdout,
                        stderr
                    );
                    // estop sweep 中途收树：诚实标注（追加不换前缀——
                    // `exec_output_passed` 失败判定依赖 "Exit code:" 开头）。
                    if guard.reason() == Some(crate::exec_tree::TerminationReason::Estop) {
                        text.push_str("\n（进程树已被 estop 终止）");
                    }
                    Ok(text)
                }
            }
            Ok(Err(e)) => {
                guard.mark_complete();
                Err(format!("Failed to execute command: {}", e))
            }
            Err(_) => {
                // ── 超时收编（2026-11-16 B43 exec 超时自动后台化）──
                // 注册表在场（gateway 生产装配）且 piped 形态且 pid 可用
                // → **不杀**：把仍在跑的子进程收编进后台注册表继续跑（输
                // 出流经共享格原子移交：快照 seed + 实时转发），模型收到
                // job_id + background_output/background_kill 指引，完成时
                // 经完成唤醒自动回灌本会话。收编是尽力而为——注册表缺席
                // （executor 分离子进程 exec_worker 不注入）/受限文件捕获
                // 形态（输出在文件里，注册表吃不到流）/满员全在跑 → 回落
                // 树杀旧路径，消息带收编失败原因。
                if capture.is_none()
                    && let Some(reg) = self.background_registry.as_ref()
                    && let Some(adopt_pid) = pid
                {
                    let (out_tx, out_rx) = tokio::sync::mpsc::unbounded_channel();
                    let (err_tx, err_rx) = tokio::sync::mpsc::unbounded_channel();
                    // 两格锁内原子「快照 + 换转发端」；seed 合流顺序
                    // stdout 段在前 stderr 段在后（start 路径的双 pump
                    // 合流同为尽力语义，逐字节保序不是本契约）。
                    let mut seed = out_acc
                        .lock()
                        .map(|mut a| a.snapshot_and_forward(out_tx))
                        .unwrap_or_default();
                    seed.extend_from_slice(
                        &err_acc
                            .lock()
                            .map(|mut a| a.snapshot_and_forward(err_tx))
                            .unwrap_or_default(),
                    );
                    let origin = Some(JobOrigin {
                        channel: context.channel.clone(),
                        chat_id: context.chat_id.clone(),
                        session_key: context.session_key.clone(),
                    });
                    let child = child.take().expect("child present on timeout path");
                    match reg
                        .adopt_exec(
                            command,
                            &cwd,
                            child,
                            Some(adopt_pid),
                            seed,
                            out_rx,
                            err_rx,
                            origin,
                            Arc::clone(&context.secrets),
                        )
                        .await
                    {
                        Ok(payload) => {
                            // 守卫退场：completed 置位 → Drop 无操作；
                            // 会话树注册随守卫 drop 失效（Weak 消亡）——
                            // estop 不再触达收编任务（后台任务生命周期，
                            // 与 background_start 同轨道，background_kill
                            // 管理）。进程树已挂在 Windows Job Object 上
                            // （无 KILL_ON_JOB_CLOSE），句柄关闭不杀。
                            guard.mark_complete();
                            let job_id = payload["job_id"].as_u64().unwrap_or(0);
                            let mut text = format!(
                                "Command timed out after {} seconds — it has been moved to \
                                 the background (job_id {}) and is still running.\n\
                                 - Read output: background_output (job_id {})\n\
                                 - Stop it: background_kill (job_id {})\n\
                                 There is no completion notice — follow up with \
                                 background_output (its wait_secs blocks up to 30s for the \
                                 exit code), or poll as needed. Full output is also on disk \
                                 at the log_path in the response.\n\
                                 Tip: the command may be waiting for interactive input — on \
                                 Windows `date`/`time` are interactive (use `date /t`/`time /t` \
                                 or PowerShell Get-Date).\n\
                                 Command was: {}",
                                timeout_secs, job_id, job_id, job_id, command
                            );
                            // estop sweep 先收树、超时后到的窄竞态：诚实标注
                            // （追加不换前缀——exec_output_passed 判定依赖）。
                            if guard.reason() == Some(crate::exec_tree::TerminationReason::Estop) {
                                text.push_str("\n（进程树已被 estop 终止）");
                            }
                            return Ok(text);
                        }
                        Err(e) => {
                            // 收编失败（满员全在跑 / pid 缺席）——child 已
                            // 随失败路径 drop（kill_on_drop 收杀兜底）；
                            // 残余输出仍从排水任务收（进程死 = EOF）。
                            // 诚实带失败原因，保持失败形态前缀。
                            tracing::warn!(
                                "[Tools] exec timeout adoption failed ({}): {}",
                                adopt_pid,
                                e
                            );
                            guard.mark_complete();
                            let (stdout, stderr) =
                                read_shell_output(capture, out_task, err_task).await;
                            let mut partial = String::new();
                            if !stdout.trim().is_empty() {
                                partial.push_str("stdout (tail):\n");
                                partial.push_str(&tail_chars(&stdout, 2048));
                            }
                            if !stderr.trim().is_empty() {
                                if !partial.is_empty() {
                                    partial.push('\n');
                                }
                                partial.push_str("stderr (tail):\n");
                                partial.push_str(&tail_chars(&stderr, 2048));
                            }
                            if partial.is_empty() {
                                partial.push_str("(no output before timeout)");
                            }
                            return Ok(format!(
                                "Command timed out after {} seconds — attempted to move it to \
                                 the background but failed ({}); the process was killed. \
                                 Partial output:\n{}\nTip: raise the timeout for genuinely \
                                 long commands or narrow the command. Command was: {}",
                                timeout_secs, e, partial, command
                            ));
                        }
                    }
                }
                // （旧行为）超时 = 终止整棵进程树并收尸后再报错，不留孤儿。
                // 管道任务持有所有权不受本次取消影响；kill + reap 后管道
                // EOF，任务收尾。任务 await 兜 5s 上限：若命令 fork 了继承
                // 管道的后台孙进程，EOF 要等孙进程死——此时如实返回已读不到
                // 的空残余（旧实现同场景连收尸都没有，此处严格更优）。
                // 收尸升级为树杀（背景见 `tree_kill` 注记）——
                // start_kill 只杀 cmd.exe/sh 本体，cargo/rustc 等真实工作
                // 进程整棵存活，超时后继续烧 CPU/占 target 锁。树杀后仍
                // start_kill + wait 兜底直杀 shell 本体并收尸。守卫先
                // 记超时原因（estop sweep 后到来的超时不得降级其标注）。
                guard.terminate(crate::exec_tree::TerminationReason::Timeout);
                let mut child = child.take().expect("child present on timeout path");
                if let Some(pid) = child.id() {
                    crate::background_registry::tree_kill(pid).await;
                }
                let _ = child.start_kill();
                let _ = child.wait().await;
                let (stdout, stderr) = read_shell_output(capture, out_task, err_task).await;

                let mut partial = String::new();
                if !stdout.trim().is_empty() {
                    partial.push_str("stdout (tail):\n");
                    partial.push_str(&tail_chars(&stdout, 2048));
                }
                if !stderr.trim().is_empty() {
                    if !partial.is_empty() {
                        partial.push('\n');
                    }
                    partial.push_str("stderr (tail):\n");
                    partial.push_str(&tail_chars(&stderr, 2048));
                }
                if partial.is_empty() {
                    partial.push_str("(no output before timeout)");
                }
                let mut text = format!(
                    "Command timed out after {} seconds. Partial output:\n{}\nTip: the \
                     command may be waiting for interactive input — on Windows \
                     `date`/`time` are interactive (use `date /t`/`time /t` or \
                     PowerShell Get-Date). Raise the timeout for genuinely long \
                     commands or narrow the command. Command was: {}",
                    timeout_secs, partial, command
                );
                // estop sweep 收树后的窄竞态窗口（wait 恰在超时后返回）：
                // 诚实标注，同样追加不换前缀。
                if guard.reason() == Some(crate::exec_tree::TerminationReason::Estop) {
                    text.push_str("\n（进程树已被 estop 终止）");
                }
                guard.mark_complete();
                Ok(text)
            }
        }
    }
}

/// exec 超时解析——默认 30s、上限 600s（对齐
/// nemesis-tools shell.rs 的 cap）。模型传 999999 之类不再被照单全收。
/// （2026-11-08 config 化后生产路径改走 [`exec_timeout_secs_capped`]——
/// 本函数成为 cap=600 的兼容薄壳，仅测试消费（旧断言零改动继续绿）；
/// 部署侧改上限走 `tools.exec.max_timeout_secs`。）
#[cfg(test)]
pub(super) fn exec_timeout_secs(v: Option<u64>) -> u64 {
    exec_timeout_secs_capped(v, 600)
}

/// exec 超时解析（带部署侧上限）：缺省 30s；请求值 clamp 到 `cap`
/// （config `tools.exec.max_timeout_secs` 的生效值，0/缺省=600）。
/// BUG-20261121-062：显式 0 同样视作缺省（全仓「0 视作缺省」惯例——
/// 旧形态 `unwrap_or` 不拦 `Some(0)`，0 秒墙钟 = 命令必然被立即收尸，
/// 与 schema "default 30" 承诺相悖；同族先例 capability.rs/workflow io
/// 的 `filter(>0)` 手法）。
pub(super) fn exec_timeout_secs_capped(v: Option<u64>, cap: u64) -> u64 {
    v.filter(|n| *n > 0).unwrap_or(30).min(cap)
}

/// ExecTool 输出成败判定的**统一定义**（协议消费者共用）：三种失败
/// 形态——非零退出 = `Ok("Exit code: N\n…")`；超时收尸 =
/// `Ok("Command timed out …")`；进程无法启动 = `Err`。成功路径 = 裸
/// stdout 或 `(no output)`。纪律证伪钩子（discipline）按此判定 pass/fail
/// ——超时此前被消费方误判为通过（收口当日复核修复），收此函数防漂移。
pub(crate) fn exec_output_passed(output: &str) -> bool {
    !output.starts_with("Exit code:") && !output.starts_with("Command timed out")
}

/// workspace-dacl 受限令牌下的 shell 输出捕获形态。
///
/// **为什么存在**：std 匿名管道在 Windows 上是命名管道实现（
/// NtCreateNamedPipeFile）——受限令牌下创建 = 对 `\Device\NamedPipe` 目录
/// 的写类访问，workspace SID 在该目录无 GRANT ACE → restricting 侧拒绝
/// （os error 5）。`nemesis-sandbox` token_tests 的 execsim 八臂矩阵实证：
/// piped 全死 / inherit 与**文件重定向**两形态活。executor 协议自身的三通
/// 管道由 gateway（普通令牌）预建、句柄继承不重评，不受影响——死的是
/// executor 子进程内部再 spawn 时 std 现建管道的四个捕获点（exec /
/// run_checks / run_script / async_shell）。
///
/// 受限模式下输出落工作区 `.exec_out/`（GRANT ACE 放行创建与写，句柄经
/// bInheritHandles 给孙进程不重评），wait 后读回。普通模式 None = 维持
/// piped 形态零变化。残留边界（证伪后收窄）：基线 mask 保含
/// DELETE，受限侧读回后自删通常成功；属主异常等失败场景留 gateway 侧清扫
/// （DaclSpawnFn spawn 前清超龄文件）兜底。
pub(super) struct ShellOutputCapture {
    pub(super) out_file: Option<std::fs::File>,
    pub(super) err_file: Option<std::fs::File>,
    pub(super) out_path: PathBuf,
    pub(super) err_path: PathBuf,
}

impl ShellOutputCapture {
    /// workspace-dacl 受限模式判定（executor 子进程内 gateway 注入的
    /// 台账标签 env；普通进程恒 false → 全部走 piped 现状）。
    fn is_restricted() -> bool {
        std::env::var("NEMESISBOT_SANDBOX_BACKEND").as_deref() == Ok("workspace-dacl")
    }

    /// 受限模式：在工作区 `.exec_out/` 建本调用的 stdout/stderr 捕获文件。
    /// fail-closed：文件建不了 = 受限树写不了（ACE 树没铺好/损坏），Err
    /// 诚实传播而非降级 piped（piped 在受限下必然 spawn 死，降级是假善意）。
    pub(super) fn current() -> Result<Option<Self>, String> {
        if !Self::is_restricted() {
            return Ok(None);
        }
        let ws = std::env::var("NEMESISBOT_EXECUTOR_WORKSPACE")
            .map_err(|_| "workspace-dacl 模式缺 NEMESISBOT_EXECUTOR_WORKSPACE".to_string())?;
        Self::create_restricted(Path::new(&ws)).map(Some)
    }

    /// [`current()`] 的实现核（测试缝：免 env 全局态污染，直接给工作区根
    /// ——env 置位是进程全局副作用，测试直连本构造避免与并行用例互踩）。
    pub(super) fn create_restricted(ws: &Path) -> Result<Self, String> {
        let dir = ws.join(".exec_out");
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("受限输出目录 {} 创建失败: {e}", dir.display()))?;
        let name = format!(
            "{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        );
        let out_path = dir.join(format!("{name}.out"));
        let err_path = dir.join(format!("{name}.err"));
        let out_file = std::fs::File::create(&out_path)
            .map_err(|e| format!("受限输出文件 {} 创建失败: {e}", out_path.display()))?;
        let err_file = std::fs::File::create(&err_path)
            .map_err(|e| format!("受限输出文件 {} 创建失败: {e}", err_path.display()))?;
        Ok(Self {
            out_file: Some(out_file),
            err_file: Some(err_file),
            out_path,
            err_path,
        })
    }

    /// 把捕获文件接上命令的 stdout/stderr（覆盖 make_piped_shell_command
    /// 设置的 piped——setter 链最后一次设置生效）。
    fn apply_to(&mut self, cmd: &mut tokio::process::Command) {
        if let Some(f) = self.out_file.take() {
            cmd.stdout(std::process::Stdio::from(f));
        }
        if let Some(f) = self.err_file.take() {
            cmd.stderr(std::process::Stdio::from(f));
        }
    }

    /// [`apply_to`] 的 `std::process::Command` 形态（GitTool 等同步 spawn
    /// 点用）——同一捕获文件、同一读回路径，形态差异只在 Command 类型。
    pub(super) fn apply_to_std(&mut self, cmd: &mut std::process::Command) {
        if let Some(f) = self.out_file.take() {
            cmd.stdout(std::process::Stdio::from(f));
        }
        if let Some(f) = self.err_file.take() {
            cmd.stderr(std::process::Stdio::from(f));
        }
    }

    /// wait 后读回 (stdout, stderr)；受限侧删除尽力而为（失败=残留，见结构
    /// 注释——DELETE 不在 write-restricted 写类评估集合，基线 mask 保含
    /// DELETE 自删通常成功，属主异常等场景失败由 gateway 超龄清扫兜底）。
    /// stdout 读失败按空串 + 注记（读不回
    /// 不该让整次已成功执行的命令变 Err）。
    pub(super) fn read_back(self) -> (String, String) {
        let out = read_capture_file_capped(&self.out_path);
        let err = read_capture_file_capped(&self.err_path);
        let mut stdout = match &out {
            Ok(b) => decode_child_output(b),
            Err(_) => String::new(),
        };
        let stderr = match &err {
            Ok(b) => decode_child_output(b),
            Err(_) => String::new(),
        };
        if out.is_err() {
            stdout.push_str("\n[受限输出文件读回失败（stdout 已丢弃）]");
        }
        for p in [&self.out_path, &self.err_path] {
            if let Err(e) = std::fs::remove_file(p) {
                debug!(
                    "[Tools] 受限输出文件 {} 清理失败（残留由 gateway 超龄清扫兜底）: {e}",
                    p.display()
                );
            }
        }
        (stdout, stderr)
    }
}

/// 受限捕获文件读回的读侧内存闸（BUG-20261126-102）：对齐 piped 形态的
/// 家族排水帽语义（`PIPE_CAPTURE_CAP_BYTES` 丢头保尾 + `pipe_cap::
/// truncated_head_marker` 单一真相源截断标记）——`yes` 类高吞吐输出在
/// exec 超时窗口（上限 600s）内可向捕获文件写出 GB 级字节，裸 `fs::read`
/// 整读会在下游截断判定**之前**把全量体量拉进 executor 子进程内存（同
/// read_file `READ_FILE_MAX_BYTES` 读侧闸的理由：截断救不了已进内存的）。
/// 超帽文件 seek 到尾部只读帽值字节（读窗口 = 帽值，磁盘 IO 亦有界）；
/// ≤帽文件维持裸 `fs::read` 原语义；metadata/open 失败按 Err 走「读回
/// 失败」注记臂，尾段短读按尽力而为收集语义容错（与 `drain_capped` 一致）。
pub(super) fn read_capture_file_capped(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let cap = nemesis_utils::pipe_cap::PIPE_CAPTURE_CAP_BYTES as u64;
    let meta = std::fs::metadata(path)?;
    if meta.len() <= cap {
        return std::fs::read(path);
    }
    let skip = meta.len() - cap;
    let mut f = std::fs::File::open(path)?;
    f.seek(SeekFrom::Start(skip))?;
    let mut buf = Vec::with_capacity(cap as usize);
    let _ = f.read_to_end(&mut buf);
    let mut out = nemesis_utils::pipe_cap::truncated_head_marker(skip).into_bytes();
    out.extend_from_slice(&buf);
    Ok(out)
}

/// exec / exec_async / run_checks / run_script / git 五处共用的 console
/// creation flags 决策**统一定义**（建立；黑窗
/// 修复收编默认臂）。
///
/// **默认臂 = `Some(CREATE_NO_WINDOW)`（黑窗根修）**：release 版 gateway 是
/// windows 子系统进程（main.rs `windows_subsystem = "windows"`，自身无
/// console），console 子进程（cmd.exe/git.exe/CLI 工具）以默认 flags 从无
/// console 父进程 spawn 时，系统为其分配**新的可见 console** → 黑窗一闪/
/// 长命令躺桌面（stdout/stderr 已被管道收走，窗内无内容，纯视觉污染）。
/// CREATE_NO_WINDOW 只压 console（conhost）分配，GUI 程序窗口是程序自建
/// CreateWindow、与此类 flags 完全无关——projects.open_dir 用它 spawn
/// explorer.exe 照常弹窗（仓内实证，MCP/LSP/后台进程等 ~15 处同款先例）；
/// 且优于 DETACHED_PROCESS（console 仍存在，控制台 API 可用，管道不受影
/// 响）。唯一边界：console TUI 界面不可见（exec 非交互 + 管道收输出，零
/// 实际损失）。
///
/// **workspace-dacl 受限臂保持语义**：受限令牌树下**新** console 分配
/// 必死 0xC0000142（nemesis-sandbox token.rs 实证；CREATE_NO_WINDOW 的隐
/// 藏 console 同样算新分配），故：
/// - exec_worker 附着成功（`NEMESISBOT_CONSOLE=1`）→ `None`：不加 flags，
///   子进程继承附着 console（无新分配），第三方链式工具链一路继承可用；
/// - 未附着/未设 → `Some(DETACHED_PROCESS)`：无 console 无分配，命令本体
///   可跑（深层第三方默认 flags spawn 是诚实边界）。
#[cfg(target_os = "windows")]
pub(super) fn console_creation_flags() -> Option<u32> {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let restricted = std::env::var("NEMESISBOT_SANDBOX_BACKEND").as_deref() == Ok("workspace-dacl");
    if restricted && std::env::var("NEMESISBOT_CONSOLE").as_deref() != Ok("1") {
        // 受限令牌 + 未附着：新 console 分配（含隐藏）必死 → 完全无 console
        Some(DETACHED_PROCESS)
    } else if restricted {
        // 受限令牌 + 附着成功：继承附着 console（无新分配）
        None
    } else {
        // 生产默认：压黑窗（只管 console 分配，GUI 程序窗口不受影响）
        Some(CREATE_NO_WINDOW)
    }
}

/// 输出读取的统一出口：piped 形态走并发排水任务，受限文件形态走读回。
async fn read_shell_output(
    capture: Option<ShellOutputCapture>,
    out_task: tokio::task::JoinHandle<Vec<u8>>,
    err_task: tokio::task::JoinHandle<Vec<u8>>,
) -> (String, String) {
    match capture {
        Some(c) => c.read_back(),
        None => {
            let stdout = decode_child_output(&join_pipe_task(out_task).await);
            let stderr = decode_child_output(&join_pipe_task(err_task).await);
            (stdout, stderr)
        }
    }
}

/// 平台 shell 形态的统一定义——ExecTool 与 RunChecksTool
/// 共用。逐字保留语义：Windows `cmd /C` + raw_arg（.arg() 的自动加引号
/// 会搅乱 cmd.exe 自身的引号处理）；stdin null（交互式命令立即 EOF 不挂满
/// 超时）；stdout/stderr piped；kill_on_drop（挂死命令不留孤儿）。
/// （扩展计划）：spawn 前剥继承环境中的凭据类变量（*KEY*/TOKEN/
/// SECRET/PASSWORD/CREDENTIAL/NEMESISBOT_*）——`exec` 里 echo 环境变量
/// 即可读出 agent 进程凭据的缺口在此封堵；`security.sanitize_child_env`
/// 可关（默认开）。本函数是 exec/run_checks 的接闸点；是**家族闸**
/// 不是单一闸——所有 LLM 驱动 exec 类 spawn 点（run_script/exec_async/
/// git/background_start 等）各自接同一闸（新 spawn 点
/// 必须显式接闸，覆盖率靠家族清点不靠单一入口）。
fn make_piped_shell_command(command: &str) -> tokio::process::Command {
    #[cfg(target_os = "windows")]
    {
        #[allow(unused_imports)]
        use std::os::windows::process::CommandExt;
        let mut c = tokio::process::Command::new("cmd");
        c.raw_arg(format!("/C {}", command));
        c.stdin(std::process::Stdio::null());
        c.stdout(std::process::Stdio::piped());
        c.stderr(std::process::Stdio::piped());
        c.kill_on_drop(true);
        // 黑窗根修：release gateway 无 console（windows 子系统），
        // cmd.exe 默认 flags 会分配新可见 console → 黑窗。flags 决策单一真
        // 相源在 `console_creation_flags`（exec/exec_async/run_checks/
        // run_script/git 五处共用；普通模式=CREATE_NO_WINDOW 压黑窗，GUI 程
        // 序窗口不受影响；workspace-dacl=附着继承/DETACHED）。
        if let Some(f) = console_creation_flags() {
            c.creation_flags(f);
        }
        let stripped = nemesis_utils::env_sanitize::sanitize_tokio_command(&mut c);
        if stripped > 0 {
            debug!("[Tools] env sanitized: {stripped} vars stripped");
        }
        c
    }
    #[cfg(not(target_os = "windows"))]
    {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        c.stdin(std::process::Stdio::null());
        c.stdout(std::process::Stdio::piped());
        c.stderr(std::process::Stdio::piped());
        c.kill_on_drop(true);
        // 树杀前提（与 background_registry::build_platform_shell
        // 同款）：子进程自成一进程组（pgid == pid），超时收尸的
        // `tree_kill` 才能用 `kill -TERM -- -PGID` 一锅端 shell 的孙进程
        // （cargo/rustc 等），否则进程组号不存在、树杀静默落空。
        c.process_group(0);
        let stripped = nemesis_utils::env_sanitize::sanitize_tokio_command(&mut c);
        if stripped > 0 {
            debug!("[Tools] env sanitized: {stripped} vars stripped");
        }
        c
    }
}

/// 排干管道到字节缓冲（pipe 缺失时返空）。有界排干（BUG
/// 横扫角度 B）：1 MiB 丢头保尾（`join_pipe_task` 的 5s 上限只兜孙进程
/// 占管道 EOF 不达，不兜体量）。
pub(super) async fn drain_pipe(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> Vec<u8> {
    match pipe {
        Some(p) => nemesis_utils::pipe_cap::drain_capped_async(p).await,
        None => Vec::new(),
    }
}

/// 收编式排水的共享累积格（2026-11-16 B43 exec 超时自动后台化）：排水
/// 任务每 chunk 先进格（1 MiB 丢头保尾，`drain_capped` 同语义），超时
/// 收编时锁内原子做「快照 + 换转发端」——超时前的输出随 seed 一次性进
/// 注册表缓冲，超时后的输出经通道实时转发进注册表，不丢不重。字段只被
/// 排水任务与超时臂触碰（std Mutex，无跨 await 持锁；unbounded send 不
/// 阻塞排水任务——收编失败路径接收端提前关闭也只丢转发，返回值路径不
/// 依赖本格）。
pub(super) struct ForwardAcc {
    buf: VecDeque<u8>,
    forward: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
}

impl ForwardAcc {
    pub(super) fn new() -> Self {
        Self {
            buf: VecDeque::new(),
            forward: None,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        self.buf.extend(chunk.iter().copied());
        while self.buf.len() > nemesis_utils::pipe_cap::PIPE_CAPTURE_CAP_BYTES {
            self.buf.pop_front();
        }
        // 收编后（转发端在场）逐 chunk 实时转发；send Err = 接收端已关
        // （收编失败路径注册表已弃 child）——静默丢转发，无害。
        if let Some(tx) = &self.forward {
            let _ = tx.send(chunk.to_vec());
        }
    }

    /// 收编切换（原子快照 + 换转发端）：同一把锁内完成——快照含切换前
    /// 全部字节，切换后的 chunk 只进通道，不丢不重。
    fn snapshot_and_forward(&mut self, tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>) -> Vec<u8> {
        let seed = self.buf.iter().copied().collect();
        self.forward = Some(tx);
        seed
    }
}

/// 排水任务统一入口（2026-11-16 B43 起，取代 `spawn_drain_pipe_tee`）：
/// 每 chunk 先进 [`ForwardAcc`] 共享格（超时收编的快照/接管源——exec
/// 不持管道所有权，收编全靠这一格移交），tee 在场再旁挂观测（feed/finish
/// 语义与旧形态一致，捕毒守卫同款）。返回值路径与旧形态完全相同（同一
/// `drain_capped_async_tee` 尾窗累积，EOF 后原样返回——正常路径字节
/// 不变，收编路径不消费返回值而是消费共享格快照 + 实时转发）。
pub(super) fn spawn_drain_pipe_forwardable(
    pipe: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>,
    tee: Option<Arc<std::sync::Mutex<StreamTeeState>>>,
    acc: Arc<std::sync::Mutex<ForwardAcc>>,
) -> tokio::task::JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let Some(p) = pipe else {
            return Vec::new();
        };
        let tee_feed = tee.clone();
        let out = nemesis_utils::pipe_cap::drain_capped_async_tee(p, move |chunk| {
            // std Mutex 捕毒守卫（与旧 tee 路径同款）：任何一侧故障降级
            // 为「不再累计/不再流式」，排水任务不炸。
            if let Ok(mut a) = acc.lock() {
                a.push(chunk);
            }
            if let Some(st) = &tee_feed
                && let Ok(mut st) = st.lock()
            {
                st.feed(chunk);
            }
        })
        .await;
        if let Some(st) = &tee
            && let Ok(mut st) = st.lock()
        {
            st.finish();
        }
        out
    })
}

/// 收管道读取任务的结果；兜 5s 上限（孙进程继承管道 EOF 不达时不再挂）。
async fn join_pipe_task(handle: tokio::task::JoinHandle<Vec<u8>>) -> Vec<u8> {
    tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default()
}

/// 超时残余输出的字符安全尾部截取（多字节安全，不按字节切）。
pub(super) fn tail_chars(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        s.to_string()
    } else {
        s.chars().skip(total - max_chars).collect()
    }
}

// ---------------------------------------------------------------------------
// （devtool-upgrade）：run_checks 构建/测试运行器
// ---------------------------------------------------------------------------

/// 项目类型探测结果（探测顺序即数组顺序，首个命中者胜）。
const CHECK_ECOSYSTEMS: &[(&str, &str)] = &[
    ("rust", "Cargo.toml"),
    ("node", "package.json"),
    ("go", "go.mod"),
    ("python", "pyproject.toml"),
    ("maven", "pom.xml"),
];

/// 各生态 × scope 的命令映射（`filter` 只对 test 有意义的生态追加）。
/// 返回 (阶段标签, 命令) 有序对——`all` 按 build→test→lint 顺序排列。
/// 故意**不做**映射的格子返回 None——回灌诚实报「未映射」，不硬猜命令。
pub(super) fn checks_commands(
    eco: &str,
    scope: &str,
    filter: Option<&str>,
) -> Option<Vec<(&'static str, String)>> {
    let filter = filter.map(str::trim).filter(|s| !s.is_empty());
    match (eco, scope) {
        ("rust", "build") => Some(vec![("build", "cargo build --message-format short".into())]),
        ("rust", "test") => Some(vec![(
            "test",
            match filter {
                Some(f) => format!("cargo test {f}"),
                None => "cargo test".into(),
            },
        )]),
        ("rust", "lint") => Some(vec![("lint", "cargo clippy --message-format short".into())]),
        ("rust", "all") => Some(vec![
            ("build", "cargo build --message-format short".into()),
            ("test", "cargo test".into()),
            ("lint", "cargo clippy --message-format short".into()),
        ]),
        ("node", "build") => Some(vec![("build", "npm run build".into())]),
        ("node", "test") => Some(vec![("test", "npm test".into())]),
        ("node", "lint") => Some(vec![("lint", "npm run lint".into())]),
        ("node", "all") => Some(vec![
            ("build", "npm run build".into()),
            ("test", "npm test".into()),
            ("lint", "npm run lint".into()),
        ]),
        ("go", "build") => Some(vec![("build", "go build ./...".into())]),
        ("go", "test") => Some(vec![(
            "test",
            match filter {
                Some(f) => format!("go test -run {f} ./..."),
                None => "go test ./...".into(),
            },
        )]),
        ("go", "lint") => Some(vec![("lint", "go vet ./...".into())]),
        ("go", "all") => Some(vec![
            ("build", "go build ./...".into()),
            ("test", "go test ./...".into()),
            ("lint", "go vet ./...".into()),
        ]),
        ("python", "test") => Some(vec![(
            "test",
            match filter {
                Some(f) => format!("pytest -q -k {f}"),
                None => "pytest -q".into(),
            },
        )]),
        ("python", "lint") => Some(vec![("lint", "ruff check .".into())]),
        // python 无标准 build 命令——不猜。
        ("maven", "build") => Some(vec![("build", "mvn -q compile".into())]),
        ("maven", "test") => Some(vec![(
            "test",
            match filter {
                Some(f) => format!("mvn -q test -Dtest={f}"),
                None => "mvn -q test".into(),
            },
        )]),
        // maven 无独立 lint——checkstyle 插件不假设。
        _ => None,
    }
}

/// 在目录下探测项目类型（首个命中的标记文件决定生态）。
pub(super) fn detect_project_eco(root: &Path) -> Option<&'static str> {
    for (eco, marker) in CHECK_ECOSYSTEMS {
        if root.join(marker).is_file() {
            return Some(eco);
        }
    }
    None
}

/// 相邻 token 对（数字 + 计数词）扫描：返回 (passed, failed, ignored, any)。
/// 容忍段内装饰 token（cargo 的 `ok.` 前缀、pytest 的 `====` 围栏）——数字
/// 对出现在哪一对都收。pytest 的 `N error` 计入 failed。
pub(super) fn count_labeled_numbers(toks: &[&str]) -> (u64, u64, u64, bool) {
    let mut p = 0u64;
    let mut f = 0u64;
    let mut i = 0u64;
    let mut any = false;
    for w in toks.windows(2) {
        let Ok(num) = w[0].parse::<u64>() else {
            continue;
        };
        match w[1] {
            l if l.starts_with("passed") => {
                p += num;
                any = true;
            }
            l if l.starts_with("failed") || l.starts_with("error") => {
                f += num;
                any = true;
            }
            l if l.starts_with("ignored") || l.starts_with("skipped") => {
                i += num;
                any = true;
            }
            _ => {}
        }
    }
    (p, f, i, any)
}

/// 从输出里聚合结构化测试统计（passed, failed, ignored）。只解析**有结构**
/// 的汇总行，解析不出来返 None（不编造数字）：
/// - cargo：多段 `test result: ok. 3 passed; 0 failed;...` 全部累加（lib +
///   多 bin 各一段）。逐段容错——`ok.` 前缀等非数字 token 跳过，不毒化整
///   个函数（曾有 `?` 连坐 bug：一段垃圾 token 让全部统计变 None）。
/// - pytest：`===== N passed, M failed, 1 skipped in 0.5s =====` 汇总行（取
///   最后一行；`====` 装饰 token 不在数字位则天然跳过）。
pub(super) fn parse_test_stats(output: &str) -> Option<(u64, u64, u64)> {
    let mut passed = 0u64;
    let mut failed = 0u64;
    let mut ignored = 0u64;
    let mut saw_cargo = false;
    for line in output.lines() {
        if let Some(rest) = line.trim().strip_prefix("test result:") {
            saw_cargo = true;
            for part in rest.split(';') {
                let toks: Vec<&str> = part.split_whitespace().collect();
                let (p, f, i, _) = count_labeled_numbers(&toks);
                passed += p;
                failed += f;
                ignored += i;
            }
        }
    }
    if saw_cargo {
        return Some((passed, failed, ignored));
    }
    // pytest 汇总：取匹配的最后一行。
    let mut pytest: Option<(u64, u64, u64)> = None;
    for line in output.lines() {
        if !(line.contains("passed") || line.contains("failed")) {
            continue;
        }
        let toks: Vec<&str> = line.split_whitespace().collect();
        let (p, f, i, any) = count_labeled_numbers(&toks);
        if any {
            pytest = Some((p, f, i));
        }
    }
    pytest
}

/// 失败签名行提取（去重 + 计数，保序，cap 条）。聚焦回灌的核心：模型先看
/// 到错误行，全量在 spill 文件里。签名清单保守——只收确定是失败信号的行。
pub(super) fn extract_failure_lines(output: &str, cap: usize) -> Vec<String> {
    const SIGNATURES: &[&str] = &[
        "error[",              // rustc E---- 结构化错误
        "error:",              // rustc / clippy / go / npm 通用
        "test result: FAILED", // cargo test 失败汇总行
        "---- ",               // cargo test 失败用例头（`---- name stdout ----`）
        "FAILED",              // pytest FAILURES / npm
        "AssertionError",
        "SyntaxError",
        "ELIFECYCLE",
        "panicked",
        "✗",
    ];
    let mut out: Vec<String> = Vec::new();
    for line in output.lines() {
        let t = line.trim_end();
        if t.is_empty() {
            continue;
        }
        if SIGNATURES.iter().any(|s| t.contains(s)) {
            // 同一行重复（如多 target 重编）→ 附加计数提示（best-effort，
            // 只做降噪不追求精确次数）。
            if let Some(pos) = out.iter().position(|e| e == t) {
                out[pos] = format!("{t}  (×2)");
                continue;
            }
            if out.len() >= cap {
                out.push(format!(
                    "…（更多失败行省略，共 {} 行签名，全文见下方存档）",
                    cap
                ));
                break;
            }
            out.push(t.to_string());
        }
    }
    out
}

/// 构建产物/测试运行的输出聚焦回灌工具。
///
/// 与 `exec` 的差异：exec 是自由命令，输出全量回灌（≥64KB 才 spill）；
/// run_checks 是**固定命令表**（按项目类型 × scope 映射），回灌只有统计 +
/// 失败签名行摘录，全量输出无条件存档到 spill（`save_tool_output`），模型
/// 要细节时再 read_file/grep 检索——编译/测试输出动辄几千行，全量回灌烧
/// context 且噪声淹没真正的 error 行。
///
/// 注册在 `register_shared_tools`（有 workspace 时）；进 MOVE_TOOLS（构建
/// 会写 target/，executor 分离/沙盒应罩住它；plan 模式下供给与 dispatch
/// 双闸都拦）；tier Normal/Big（Mini 不给——exec 已够）。
///
/// 工作目录（2026-12-23 统一围栏）：可选 `cwd` 参数，过 exec 族同一判定点
/// [`resolve_cwd`]（主根 ∪ 附加放行根，项目会话扩展目录可直接跑检查）；
/// 缺省 = workspace（旧行为）。**先过围栏再探测再启动**——生态探测与
/// 命令执行共用同一个已校验目录；完整输出存档固定写主工作区 `logs/spill`
/// （不随 `cwd` 走，不往扩展目录写文件）。
pub struct RunChecksTool {
    workspace: String,
    /// exec 家族 deny 门（BUG-20261212-086）：None = 旧行为（基线/既有
    /// 测试构造——零评估字节不变；registry 生产装配注入共享门）。
    deny_gate: Option<std::sync::Arc<ExecFamilyDenyGate>>,
    /// editor 开关（Full Access）围栏闸（见 [`EditorGate`]，exec 族同款）：
    /// `cwd` 界外拒绝分支先问一次——拒绝文案带「可开启 Full Access 解锁」
    /// 指引，闸不接则该指引对本工具不成立。None = 旧行为。
    editor_gate: Option<EditorGate>,
    /// 统一围栏（2026-12-23）：`cwd` 放行域走
    /// `WorkspaceBoundary::allows_cwd`（主根 ∪ 附加放行根）。None = 旧行为
    /// （单根比对——基线/既有测试构造）。
    boundary: Option<Arc<WorkspaceBoundary>>,
}

impl RunChecksTool {
    pub fn new(workspace: &str) -> Self {
        Self {
            workspace: workspace.to_string(),
            deny_gate: None,
            editor_gate: None,
            boundary: None,
        }
    }

    /// exec 家族 deny 门链式注入（BUG-20261212-086）。
    pub(crate) fn with_deny_gate(mut self, gate: std::sync::Arc<ExecFamilyDenyGate>) -> Self {
        self.deny_gate = Some(gate);
        self
    }

    /// editor 开关（Full Access）围栏闸链式注入（exec 族同款）。
    pub fn with_editor_gate(mut self, gate: Option<EditorGate>) -> Self {
        self.editor_gate = gate;
        self
    }

    /// 统一围栏链式注入（2026-12-23）：registry 从
    /// `SharedToolConfig.workspace_boundary` 分发（exec 族同款）。
    pub fn with_boundary(mut self, boundary: Arc<WorkspaceBoundary>) -> Self {
        self.boundary = Some(boundary);
        self
    }
}

/// run_checks filter 活元字符检测（BUG-20261212-086 注入臂）：filter 按
/// 测试名过滤词设计，四生态命令映射全部 `format!` 直接拼接（`cargo test
/// {f}` 等）——元字符即活 shell 语法（`"x & calc"` → `&` 后段真实执行）。
/// 返回首个命中的元字符。集合 = 两平台 shell 的活语法字符并集（链/管道/
/// 重定向/转义/引号/变量与延迟展开/命令替换/命令分隔/换行）；`|` 在 go -run 正则
/// 里合法但在 shell 里是管道——安全向拒绝（正则交替可用 `/` 形态或分次
/// 跑替代，拒绝消息带指引）；`(` `)` 不收（pytest -k 分组是合法过滤词，
/// 且非活语法）；`$` 收（BUG-20261213-006：Linux 侧执行走 `sh -c`，
/// `$()` 命令替换/`$var` 展开是活语法——cmd 里惰性不代表 sh 里惰性，
/// 交集论证只对「同一字符串过两种 shell」成立，对当前平台单 shell 不成立）。
fn reject_cmd_metachar(filter: &str) -> Option<char> {
    filter.chars().find(|c| {
        matches!(
            c,
            '&' | '|' | '<' | '>' | '^' | '%' | '"' | '\'' | '`' | ';' | '!' | '$' | '\n' | '\r'
        )
    })
}

#[async_trait]
impl Tool for RunChecksTool {
    fn description(&self) -> String {
        "Run project build/test/lint checks with output focusing: replies contain pass/fail \
         stats plus deduplicated error-signature lines only; the full output is archived to \
         a file (path included in the reply) for read_file/grep retrieval. Use this instead \
         of `exec` for builds and test suites. Credentials (e.g. registry tokens needed by \
         the build) go via the env parameter as vault:<alias> references — never in the \
         command string."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type":"object",
            "properties":{
                "scope":{"type":"string","enum":["build","test","lint","all"],"description":"Which checks to run (default \"all\": build → test → lint, stops at first failing stage)"},
                "filter":{"type":"string","description":"Optional single-test filter passed to the test command (e.g. cargo test <name>, pytest -k <name>)"},
                "timeout":{"type":"integer","description":"Timeout in seconds, applied PER STAGE independently (default 600, max 600). With scope=all (build → test → lint run sequentially), total wall clock can reach ~3x this value; a timed-out stage is skipped and the next stage still runs."},
                "cwd":{"type":"string","description":"Working directory (default: workspace root; confined to the workspace and its allowed extra dirs)"},
                "env":env_slot_schema()
            }
        })
    }

    // vault 计划方案 A（2026-11-11）：env 槽承载凭据别名（同 ExecTool）。
    fn credential_arg_keys(&self) -> &[&str] {
        &["env"]
    }

    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String> {
        let val: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("Invalid JSON arguments: {e}"))?;
        let scope = val
            .get("scope")
            .and_then(|v| v.as_str())
            .unwrap_or("all")
            .to_lowercase();
        let filter = val
            .get("filter")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let timeout_secs = val
            .get("timeout")
            .and_then(|v| v.as_u64())
            // BUG-20261121-062：0 视作缺省（同 exec_timeout_secs_capped）。
            .filter(|n| *n > 0)
            .unwrap_or(600)
            .min(600);
        // 显式 env 槽（vault 计划方案 A）：全部 stage 共用同一份
        // （值已由 dispatch 注入层改写真值，见 ExecTool 同款注记）。
        let env_pairs = parse_env_slot(&val)?;

        // BUG-20261212-086 注入臂：filter 元字符拒绝（拼进命令行 = 活
        // shell 语法面，见 reject_cmd_metachar 文档）。先于项目探测——
        // 输入形态校验不等环境 IO（fail-fast，空目录也不放行注入形态）。
        if let Some(bad) = filter.as_deref().and_then(reject_cmd_metachar) {
            return Err(format!(
                "run_checks filter contains shell metacharacter '{bad}' — filter is a \
                 test-name filter, not a shell fragment (metacharacters would execute as \
                 live shell syntax inside the mapped command). Use a plain name filter, \
                 or the `exec` tool for anything shell-shaped."
            ));
        }

        // 工作目录（2026-12-23 统一围栏）：`cwd` 过 exec 族同一判定点
        // resolve_cwd（围栏 + Full Access 闸 + 拒绝文案同源；产线形态恒
        // 上膛 restrict=true，与 exec/run_script 同口径）——**先过围栏**，
        // 不过即拒、进程零启动。缺省/空串 = workspace（旧行为）。
        let explicit_cwd = val
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let cwd = resolve_cwd(
            &self.workspace,
            true,
            explicit_cwd,
            self.editor_gate.as_ref(),
            self.boundary.as_deref(),
        )?;
        // **探测与执行同一目录**：项目类型探测与各阶段命令的 cwd 共用这
        // 一个已校验的 `root`（不存在「看 A 跑 B」）。
        let root = Path::new(&cwd);

        // 项目类型探测：无标记 → 诚实报错（列出查过的标记文件）。
        let Some(eco) = detect_project_eco(root) else {
            let markers: Vec<&str> = CHECK_ECOSYSTEMS.iter().map(|(_, m)| *m).collect();
            return Err(format!(
                "No recognizable project in '{}' (checked: {}). run_checks only maps commands \
                 for detected project types — use `exec` for anything else.",
                root.display(),
                markers.join(", ")
            ));
        };
        let Some(stages) = checks_commands(eco, &scope, filter.as_deref()) else {
            return Err(format!(
                "Scope \"{scope}\" is not mapped for {eco} projects (mapped scopes differ \
                 per ecosystem). Use `exec` with the project's own command instead."
            ));
        };

        // BUG-20261212-086 词表臂：格式化后的每条阶段命令过家族 deny
        // 词表（与 exec 同一真相源同一收口——本工具此前零评估零留痕）。
        if let Some(gate) = &self.deny_gate {
            for (_, command) in &stages {
                gate.check(command)?;
            }
        }

        // 逐阶段执行；失败早停（build 失败后跑 test 只会复读同一批错误）。
        let mut full = String::new();
        let mut summary = Vec::new();
        let mut failed_stage = false;
        // estop sweep 收杀的阶段——不计失败/超时，后续阶段
        // 不再运行（sweep 是时点快照，break 后剩余阶段本可在 estop 下存活）。
        let mut estop_killed_stage = false;
        for (label, command) in stages {
            let started = std::time::Instant::now();
            let (exit_code, stdout, stderr, timed_out, estop_killed) = run_one_stage_in_session(
                &command,
                Some(root),
                timeout_secs,
                &context.session_key,
                env_pairs.as_deref(),
            )
            .await;
            let elapsed = started.elapsed().as_secs_f32();
            let combined =
                format!("$ {command}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n");
            full.push_str(&combined);
            let stats = parse_test_stats(&combined);
            if estop_killed {
                summary.push(format!(
                    "⛔ {label}: 被 estop 终止（{elapsed:.1}s elapsed，本阶段不计失败/超时）"
                ));
                estop_killed_stage = true;
                break;
            }
            if timed_out {
                summary.push(format!(
                    "⏱ {label}: TIMED OUT after {timeout_secs}s ({elapsed:.1}s elapsed)"
                ));
                failed_stage = true;
                break;
            }
            let stats_note = match stats {
                Some((p, f, i)) => format!(" — passed {p} / failed {f} / skipped {i}"),
                None => String::new(),
            };
            match exit_code {
                Some(0) => summary.push(format!("▶ {label}: exit 0 ({elapsed:.1}s){stats_note}")),
                Some(code) => {
                    summary.push(format!(
                        "✗ {label}: exit {code} ({elapsed:.1}s){stats_note}"
                    ));
                    failed_stage = true;
                }
                None => {
                    summary.push(format!("✗ {label}: spawn failed ({elapsed:.1}s)"));
                    failed_stage = true;
                }
            }
            if failed_stage {
                break;
            }
        }

        // 全量存档（无条件；失败诚实注明，聚焦部分照常回灌）。
        let session_key = &context.session_key;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis().to_string())
            .unwrap_or_default();
        // 存档锚 = **主工作区**（不随 `cwd` 走——`cwd` 可落扩展目录，存档
        // 不往那边写文件；主根恒为 archive 的落点）。
        let spill_root = nemesis_path::resolve_spill_dir_in_workspace(Path::new(&self.workspace));
        let archive = crate::spill::save_tool_output(
            &full,
            &spill_root,
            session_key,
            &stamp,
            &format!("run_checks_{scope}"),
        );
        let archive_note = match archive {
            Ok(path) => format!(
                "\n[完整输出（{} 字符）已保存：{} —— read_file/grep 可检索]",
                full.chars().count(),
                path.display()
            ),
            Err(e) => format!("\n[完整输出存档失败：{e}——上方摘录即全部可查内容]"),
        };

        // 聚焦回灌：统计行 + 失败签名摘录（去重计数）。显式给了 `cwd` 才
        // 带注记（缺省形态回复头字节不变）。
        let focus = extract_failure_lines(&full, 40);
        let head = match explicit_cwd {
            Some(_) => format!(
                "[run_checks] scope={scope} · {eco} · cwd={}\n",
                root.display()
            ),
            None => format!("[run_checks] scope={scope} · {eco}\n"),
        };
        let mut reply = format!("{}{}\n", head, summary.join("\n"));
        if focus.is_empty() {
            if estop_killed_stage {
                reply.push_str("存在被 estop 终止的阶段，后续阶段未运行——结果不代表检查通过。\n");
            } else if failed_stage {
                reply.push_str("（exit 非零但未匹配到失败签名行——细节见完整输出）\n");
            } else {
                reply.push_str("全部通过，无失败签名行。\n");
            }
        } else {
            reply.push_str(&format!(
                "失败签名行（去重后 {} 行）：\n  {}\n",
                focus.len(),
                focus.join("\n  ")
            ));
        }
        reply.push_str(&archive_note);
        // 失败提示：单测重跑（计划验收要求的指引）。
        if failed_stage {
            reply.push_str(
                "\n提示：重跑单个检查用 run_checks（scope=test + filter），或用 exec 跑带 \
                 参数的完整命令。",
            );
        }
        Ok(reply)
    }
}

/// 跑单个检查阶段，返回 (exit_code, stdout, stderr, timed_out)。
/// exit_code None = 进程没能启动（程序不存在等）。spawn 形态与超时收尸
/// 语义复用 exec 内核（`make_piped_shell_command` + 并发管道排水 +
/// kill 后读残余——此处超时走独立返回值，不混进输出文本）。
/// 改为 `pub(crate)` + `cwd: Option`——`` !`cmd` `` 注入（loop.rs
/// rewrite_custom_command）共用同一执行内核；cwd None = 不设（继承进程）。
/// spawn 挂 `ExecTreeGuard`（超时/estop sweep/drop 均可收
/// 树）；本签名保持无会话注册（`` !`cmd` `` 注入与 pre-pause 探针无会话
/// 语义），run_checks 走 `run_one_stage_in_session`。
pub(crate) async fn run_one_stage(
    command: &str,
    cwd: Option<&Path>,
    timeout_secs: u64,
) -> (Option<i32>, String, String, bool) {
    let (code, stdout, stderr, timed_out, _estop_killed) =
        run_one_stage_guarded(command, cwd, timeout_secs, None, None).await;
    (code, stdout, stderr, timed_out)
}

/// 带会话注册的形态（run_checks 消费）——末位 bool = 本阶段
/// 是否被 estop sweep 收杀（「被 estop 终止」诚实标注的判定源，不记失败/
/// 超时）。会话键为空串时不注册（守卫的超时/drop 兜底照常生效）。
/// `env` = 显式 env 槽（vault 计划方案 A；run_checks 全 stage 共用；
/// None = 零行为变化——`` !`cmd` `` 注入内核走 [`run_one_stage`] 的 None 臂）。
pub(crate) async fn run_one_stage_in_session(
    command: &str,
    cwd: Option<&Path>,
    timeout_secs: u64,
    session_key: &str,
    env: Option<&[(String, String)]>,
) -> (Option<i32>, String, String, bool, bool) {
    run_one_stage_guarded(command, cwd, timeout_secs, Some(session_key), env).await
}

/// 共享执行内核——spawn 挂 `ExecTreeGuard`（超时臂显式 terminate +
/// drop RAII 兜底 + estop sweep 可达）；其余形态与原 run_one_stage 逐字节
/// 等价（make_piped_shell_command + dacl capture + 并发排水 + 树杀收尸）。
/// `env` 在 sanitize 之后应用（声明意图语义，见 [`parse_env_slot`]）。
async fn run_one_stage_guarded(
    command: &str,
    cwd: Option<&Path>,
    timeout_secs: u64,
    session_key: Option<&str>,
    env: Option<&[(String, String)]>,
) -> (Option<i32>, String, String, bool, bool) {
    let mut cmd = make_piped_shell_command(command);
    if let Some(env) = env {
        cmd.envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    }
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    // workspace-dacl 受限模式下 piped→文件重定向（同 exec）。
    let mut capture = match ShellOutputCapture::current() {
        Ok(c) => c,
        Err(e) => {
            return (
                None,
                String::new(),
                format!("output capture setup failed: {e}"),
                false,
                false,
            );
        }
    };
    if let Some(c) = capture.as_mut() {
        c.apply_to(&mut cmd);
    }
    let (guard, mut child) =
        match crate::exec_tree::ExecTreeGuard::attach_and_register(&mut cmd, session_key) {
            Ok(pair) => pair,
            Err(e) => {
                return (
                    None,
                    String::new(),
                    format!("failed to spawn: {e}"),
                    false,
                    false,
                );
            }
        };
    let out_task = tokio::spawn(drain_pipe(child.stdout.take()));
    let err_task = tokio::spawn(drain_pipe(child.stderr.take()));
    let waited =
        tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), child.wait()).await;
    match waited {
        Ok(Ok(status)) => {
            // estop sweep 中途收树也走本臂（wait 正常返回非成功状态）——
            // 先读原因再 mark_complete。
            let estop_killed = guard.reason() == Some(crate::exec_tree::TerminationReason::Estop);
            guard.mark_complete();
            let (stdout, stderr) = read_shell_output(capture, out_task, err_task).await;
            (status.code(), stdout, stderr, false, estop_killed)
        }
        Ok(Err(e)) => {
            guard.mark_complete();
            (
                None,
                String::new(),
                format!("wait failed: {e}"),
                false,
                false,
            )
        }
        Err(_) => {
            // 超时：先收尸再读残余输出（同款——管道任务持所有权不受
            // 取消影响，kill 后 EOF 收尾；文件形态读回被杀前已写内容）。
            // 收尸升级为树杀（背景见 `tree_kill` 注记）——
            // 本工具声明 timeout 参数，cargo 树不真死 = 参数没落地（产品
            // 验证实验 #1：声明 600s，超时后 cargo 又跑了 25 分钟）。树杀
            // 后仍 start_kill + wait 兜底直杀 shell 本体并收尸。：守卫
            // 先记超时原因（estop sweep 后到来的超时不得降级其标注）。
            guard.terminate(crate::exec_tree::TerminationReason::Timeout);
            if let Some(pid) = child.id() {
                crate::background_registry::tree_kill(pid).await;
            }
            let _ = child.start_kill();
            let _ = child.wait().await;
            let estop_killed = guard.reason() == Some(crate::exec_tree::TerminationReason::Estop);
            guard.mark_complete();
            let (stdout, stderr) = read_shell_output(capture, out_task, err_task).await;
            (None, stdout, stderr, true, estop_killed)
        }
    }
}

/// Execute a script with a caller-chosen interpreter (`interpreter [flag] script`).
///
/// Registered as `"run_script"` and listed in [`MOVE_TOOLS`], so when executor
/// separation is enabled it runs in the executor subprocess (Layer 1) or the
/// Sandboxie box (Layer 2) — identical containment to `exec`. The workflow
/// `script` node delegates to this tool to gain sandbox awareness: the spawn is
/// byte-identical to `ScriptNodeExecutor`'s direct spawn (`Command::new(interp).
/// arg(flag).arg(script)`), so enabling the sandbox changes only *where* the
/// script runs, not *how*.
///
/// Unlike `exec` (which flattens output to a string for the LLM), this returns
/// STRUCTURED `{stdout, stderr, exit_code}` as a JSON string, so the workflow
/// `script` node preserves its `{stdout,stderr,exit_code,language}` output
/// contract. The interpreter + flag are passed in by the caller (the workflow
/// node resolves `language → (interpreter, flag)` via its own table), keeping
/// this tool generic and free of workflow-specific mapping.
pub struct RunScriptTool {
    workspace: String,
    restrict: bool,
    /// editor 开关（Full Access）围栏闸（见 [`ExecTool::editor_gate`]）。
    editor_gate: Option<EditorGate>,
    /// exec 家族 deny 门（BUG-20261212-086）：None = 旧行为（基线/既有
    /// 测试构造——零评估字节不变；registry 生产装配注入共享门）。
    deny_gate: Option<std::sync::Arc<ExecFamilyDenyGate>>,
    /// 统一围栏（2026-12-23）：见 [`ExecTool::boundary`]。
    boundary: Option<Arc<WorkspaceBoundary>>,
}

impl RunScriptTool {
    /// Create a new run_script tool. `workspace` is the default cwd; `restrict`
    /// confines cwd to the workspace (mirrors [`ExecTool::new`]).
    pub fn new(workspace: &str, restrict: bool) -> Self {
        Self {
            workspace: workspace.to_string(),
            restrict,
            editor_gate: None,
            deny_gate: None,
            boundary: None,
        }
    }

    /// exec 家族 deny 门链式注入（BUG-20261212-086；同
    /// [`ExecTool::with_editor_gate`] 链式形态）。
    pub(crate) fn with_deny_gate(mut self, gate: std::sync::Arc<ExecFamilyDenyGate>) -> Self {
        self.deny_gate = Some(gate);
        self
    }

    /// editor 开关（Full Access）围栏闸链式注入（同 [`ExecTool::with_editor_gate`]）。
    pub fn with_editor_gate(mut self, gate: Option<EditorGate>) -> Self {
        self.editor_gate = gate;
        self
    }

    /// 统一围栏链式注入（2026-12-23；同 [`ExecTool::with_boundary`]）。
    pub fn with_boundary(mut self, boundary: Arc<WorkspaceBoundary>) -> Self {
        self.boundary = Some(boundary);
        self
    }
}

#[async_trait]
impl Tool for RunScriptTool {
    fn description(&self) -> String {
        "Run a script with a given interpreter (e.g. `bash -c <script>`, \
         `python3 -c <script>`, `cmd /C <script>`). Returns structured \
         {stdout, stderr, exit_code}. Credentials/secrets go via the env \
         parameter as vault:<alias> references — never in the script source \
         (it is archived in output captures)."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "interpreter": {
                    "type": "string",
                    "description": "Interpreter executable (bash, sh, python3, node, cmd, powershell, ...)"
                },
                "flag": {
                    "type": "string",
                    "description": "Interpreter flag passing the script (e.g. -c, /C, -Command). Empty string for none."
                },
                "script": {
                    "type": "string",
                    "description": "The script source to execute"
                },
                "timeout": {
                    "type": "integer",
                    "description": "Timeout in seconds (default 60)"
                },
                "cwd": {
                    "type": "string",
                    "description": "Working directory (default: workspace)"
                },
                "env": env_slot_schema()
            },
            "required": ["interpreter", "script"]
        })
    }

    // vault 计划方案 A（2026-11-11）：env 槽承载凭据别名（同 ExecTool）。
    fn credential_arg_keys(&self) -> &[&str] {
        &["env"]
    }

    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String> {
        let val: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("Invalid arguments: {}", e))?;

        let interpreter = val
            .get("interpreter")
            .and_then(|v| v.as_str())
            .ok_or("Missing 'interpreter' argument")?;
        let flag = val.get("flag").and_then(|v| v.as_str()).unwrap_or("");
        let script = val
            .get("script")
            .and_then(|v| v.as_str())
            .ok_or("Missing 'script' argument")?;
        // BUG-20261212-086：deny 词表家族执法——本工具此前零评估
        //（interpreter/flag/script 全可控的兄弟执行面）。评估对象 =
        // 实际命令文本（interpreter + flag + script）；词表词条为命令
        // 结构形态（rm+旗标、format 需盘符目标），script 正文里的破坏性
        // 命令命中即拦（与 exec 同一 FP 剖面），`.format()` 类代码形态
        // 不误伤。
        if let Some(gate) = &self.deny_gate {
            let effective = if flag.is_empty() {
                format!("{interpreter} {script}")
            } else {
                format!("{interpreter} {flag} {script}")
            };
            gate.check(&effective)?;
        }
        // BUG-20261121-062：0 视作缺省（同 exec_timeout_secs_capped）。
        // BUG-20261212-087：帽对齐——旧形态无 min 帽，`tools.exec.
        // max_timeout_secs` 部署帽（语义 = estop 残留窗口）被本工具
        // 旁路（兄弟 ExecTool/RunChecksTool 均有帽）；timeout 31536000
        // 即可占满工具槽整 turn。gate 缺席（基线/既有测试构造）= 旧行为
        // 字节不变。
        let timeout_secs = match &self.deny_gate {
            Some(gate) => val
                .get("timeout")
                .and_then(|v| v.as_u64())
                .filter(|n| *n > 0)
                .unwrap_or(60)
                .min(gate.max_timeout_secs()),
            None => val
                .get("timeout")
                .and_then(|v| v.as_u64())
                .filter(|n| *n > 0)
                .unwrap_or(60),
        };
        // 显式 env 槽（vault 计划方案 A；同 ExecTool——值已由 dispatch
        // 注入层改写真值）。两个 spawn 臂（dacl capture / piped）共用此 cmd。
        let env_pairs = parse_env_slot(&val)?;

        // BUG-20261205-060：围栏/锚定基准分裂同 ExecTool——统一走
        // resolve_cwd 单点（workspace 锚定绝对路径，spawn 直接消费）。
        let cwd = resolve_cwd(
            &self.workspace,
            self.restrict,
            val.get("cwd").and_then(|v| v.as_str()),
            self.editor_gate.as_ref(),
            self.boundary.as_deref(),
        )?;

        // Spawn `interpreter [flag] script` — identical to ScriptNodeExecutor's
        // direct spawn. stdin=null + kill_on_drop so interactive prompts / hung
        // children don't survive the timeout.
        // Windows：裸 "bash"/"sh" 经 PATH 恒命中 System32 的 WSL launcher
        // （feature 启用但无发行版 = exit 1 空壳， CI 实证）→
        // 解析到 Git/MSYS2 的真 bash。统一定义 nemesis-tools::shell。
        let interpreter = nemesis_tools::shell::resolve_posix_shell_path(interpreter);
        let mut cmd = tokio::process::Command::new(&interpreter);
        if !flag.is_empty() {
            cmd.arg(flag);
        }
        cmd.arg(script)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true);
        // 环境凭据剥离：run_script 与 exec 同为 LLM
        // 驱动的 exec 类 spawn——脚本里 printenv 即可读出 agent 进程继承的
        // 凭据，同闸必须同源（`security.sanitize_child_env` 总开关）。
        let stripped = nemesis_utils::env_sanitize::sanitize_tokio_command(&mut cmd);
        if stripped > 0 {
            debug!("[Tools] env sanitized: {stripped} vars stripped");
        }
        // 显式 env 槽在 sanitize 之后追加（声明意图语义——sanitize 管
        // 继承面，env 管声明面；同 ExecTool）。
        if let Some(env) = env_pairs {
            cmd.envs(env);
        }
        // 树杀前提（Unix；同 make_piped_shell_command）：子进程
        // 自成一进程组（pgid == pid），超时收尸的 tree_kill 才能一锅端
        // 脚本派生的工作进程。
        #[cfg(not(target_os = "windows"))]
        {
            cmd.process_group(0);
        }
        // console flags 统一定义（黑窗根修后默认臂即
        // CREATE_NO_WINDOW，此前的普通模式硬编码分叉收回——语义不变）。
        // workspace-dacl 受限模式下 CREATE_NO_WINDOW 的隐藏 console 也是新
        // 分配（\Device\ConDrv 写类访问）必死 0xC0000142（token_tests
        // grandchild 臂 b 实证）→ 附着成功=继承，未附着=DETACHED。
        #[cfg(target_os = "windows")]
        {
            if let Some(f) = console_creation_flags() {
                cmd.creation_flags(f);
            }
        }

        // workspace-dacl 受限模式下 output() 的隐式 piped
        // 必死（std 匿名管道创建受限令牌下被拒）→ spawn+wait+文件读回形态，
        // 结果契约（{stdout, stderr, exit_code} JSON）不变。
        let mut capture = ShellOutputCapture::current()
            .map_err(|e| format!("Failed to prepare executor output capture: {e}"))?;
        if let Some(c) = capture.as_mut() {
            c.apply_to(&mut cmd);
            // spawn 前置到 timeout 之外——超时收尸要有 pid 才能
            // 树杀（spawn 藏在 timed future 里 = 取消时句柄一并丢弃，只剩
            // kill_on_drop 直杀解释器本体，脚本派生的工作进程全部存活）。
            // spawn 即挂守卫 + 会话注册（estop sweep/drop 可
            // 收树）；结构化 JSON 契约不变。
            let (guard, mut child) = crate::exec_tree::ExecTreeGuard::attach_and_register(
                cmd.current_dir(&cwd),
                Some(context.session_key.as_str()),
            )
            .map_err(|e| format!("Failed to execute script: {}", e))?;
            let waited =
                tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), child.wait())
                    .await;
            return match waited {
                Ok(Ok(status)) => {
                    guard.mark_complete();
                    let (stdout, stderr) = capture.take().expect("capture present").read_back();
                    Ok(serde_json::json!({
                        "stdout": stdout,
                        "stderr": stderr,
                        "exit_code": status.code().unwrap_or(-1),
                    })
                    .to_string())
                }
                Ok(Err(e)) => {
                    guard.mark_complete();
                    Err(format!("Failed to execute script: {}", e))
                }
                Err(_) => {
                    // 守卫先记超时原因（estop sweep 后到来的超时不得
                    // 降级其标注）。
                    guard.terminate(crate::exec_tree::TerminationReason::Timeout);
                    if let Some(pid) = child.id() {
                        crate::background_registry::tree_kill(pid).await;
                    }
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    let _ = capture.take().expect("capture present").read_back();
                    guard.mark_complete();
                    Err(format!(
                        "Script timed out after {} seconds (interpreter: {}). It may be \
                     waiting for input (e.g. an interactive prompt).",
                        timeout_secs, interpreter
                    ))
                }
            };
        }

        // output() → spawn + 并发排水 + wait（exec/run_checks 同
        // 款形态）。output() 的隐式 future 取消时只剩 kill_on_drop 直杀
        // 解释器本体；结构化出 pid 后超时走树杀。命令形态字节不变
        // （interpreter [flag] script 直 spawn 契约保持），只换捕获管道。
        // spawn 即挂守卫 + 会话注册（estop sweep/drop 可收树）。
        let (guard, mut child) = crate::exec_tree::ExecTreeGuard::attach_and_register(
            cmd.current_dir(&cwd)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped()),
            Some(context.session_key.as_str()),
        )
        .map_err(|e| format!("Failed to execute script: {}", e))?;
        let out_task = tokio::spawn(drain_pipe(child.stdout.take()));
        let err_task = tokio::spawn(drain_pipe(child.stderr.take()));
        let waited =
            tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), child.wait()).await;

        match waited {
            Ok(Ok(status)) => {
                guard.mark_complete();
                let stdout = decode_child_output(&join_pipe_task(out_task).await);
                let stderr = decode_child_output(&join_pipe_task(err_task).await);
                let exit_code = status.code().unwrap_or(-1);
                // Always Ok: encode success/failure in exit_code so the caller
                // (workflow script node) keeps its structured contract. Only
                // spawn/timeout failures are Err.
                Ok(serde_json::json!({
                    "stdout": stdout,
                    "stderr": stderr,
                    "exit_code": exit_code,
                })
                .to_string())
            }
            Ok(Err(e)) => {
                guard.mark_complete();
                Err(format!("Failed to execute script: {}", e))
            }
            Err(_) => {
                // 守卫先记超时原因（estop sweep 后到来的超时不得降级
                // 其标注）。
                guard.terminate(crate::exec_tree::TerminationReason::Timeout);
                if let Some(pid) = child.id() {
                    crate::background_registry::tree_kill(pid).await;
                }
                let _ = child.start_kill();
                let _ = child.wait().await;
                let _ = join_pipe_task(out_task).await;
                let _ = join_pipe_task(err_task).await;
                guard.mark_complete();
                Err(format!(
                    "Script timed out after {} seconds (interpreter: {}). It may be \
                     waiting for input (e.g. an interactive prompt).",
                    timeout_secs, interpreter
                ))
            }
        }
    }
}

/// A tool that executes shell commands asynchronously (starts and returns quickly).
///
/// Mirrors Go's `AsyncExecTool` which is registered as "exec_async" in the agent.
pub struct AsyncExecTool {
    workspace: String,
    restrict: bool,
    /// deny 词表（与 [`ExecTool`] 同源同语义——见 [`compile_deny_patterns`]）。
    deny_entries: Vec<CompiledDenyEntry>,
    /// editor 开关（Full Access）围栏闸（见 [`ExecTool::editor_gate`]）。
    editor_gate: Option<EditorGate>,
    /// 统一围栏（2026-12-23）：见 [`ExecTool::boundary`]（已封存工具同款
    /// 接线，防未来解封带病复活）。
    boundary: Option<Arc<WorkspaceBoundary>>,
    /// deny 拦截审计钩子（见 [`ExecTool::deny_audit_hook`]）。
    deny_audit_hook: Option<DenyAuditHook>,
}

impl AsyncExecTool {
    pub fn new(workspace: &str, restrict: bool) -> Self {
        Self {
            workspace: workspace.to_string(),
            restrict,
            deny_entries: compile_deny_patterns(None),
            editor_gate: None,
            boundary: None,
            deny_audit_hook: None,
        }
    }

    /// 自定义 deny 词表构造（2026-11-08 接线激活；语义见
    /// [`ExecTool::new_with_config`]——构造期恒有词表；config 层全放行
    /// 出口 = `tools.exec.deny_enabled` 总开关，走热读路径）。
    pub fn new_with_config(
        workspace: &str,
        restrict: bool,
        custom_deny_patterns: Option<&[&str]>,
    ) -> Self {
        Self {
            workspace: workspace.to_string(),
            restrict,
            deny_entries: compile_deny_patterns(custom_deny_patterns),
            editor_gate: None,
            boundary: None,
            deny_audit_hook: None,
        }
    }

    /// editor 开关（Full Access）围栏闸链式注入（同 [`ExecTool::with_editor_gate`]）。
    pub fn with_editor_gate(mut self, gate: Option<EditorGate>) -> Self {
        self.editor_gate = gate;
        self
    }

    /// 统一围栏链式注入（2026-12-23；同 [`ExecTool::with_boundary`]）。
    pub fn with_boundary(mut self, boundary: Arc<WorkspaceBoundary>) -> Self {
        self.boundary = Some(boundary);
        self
    }

    /// deny 拦截审计钩子链式注入（同 [`ExecTool::with_deny_audit_hook`]）。
    pub fn with_deny_audit_hook(mut self, hook: Option<DenyAuditHook>) -> Self {
        self.deny_audit_hook = hook;
        self
    }

    #[cfg(test)]
    pub(super) fn deny_hit(&self, command: &str) -> Option<CompiledDenyEntry> {
        deny_hit_in(&self.deny_entries, command).cloned()
    }
}

/// 启动确认裁决（BUG-20261117-056 修复形态——纯逻辑，跨平台可单测）。
///
/// `child.wait()` Ok 返回后进程必然已退出，三种结局：
/// - `Running`：wait_seconds 内退出 0——fire-and-forget 合法完成；
/// - `SignalDeath`：`code()` None = 被信号终止（Unix SIGSEGV/SIGKILL
///   启动即崩的常见失败形态）。旧形态 `success() || code().is_none()`
///   把它并进成功臂谎报「确认运行中」——全仓唯一错误方向位点；
/// - `Failed(code)`：带退出码早退。
///
/// 「still running」只属于 timeout Err 臂（[`AsyncExecTool::execute`]
/// 的 `Err(_)` 臂），本裁决不涉及。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupVerdict {
    Running,
    SignalDeath,
    Failed(i32),
}

pub(super) fn startup_confirm_verdict(success: bool, code: Option<i32>) -> StartupVerdict {
    if success {
        StartupVerdict::Running
    } else if code.is_none() {
        StartupVerdict::SignalDeath
    } else {
        StartupVerdict::Failed(code.expect("Failed 臂 code 恒 Some（上方 is_none 已分流）"))
    }
}

#[async_trait]
impl Tool for AsyncExecTool {
    fn description(&self) -> String {
        "Start applications asynchronously and return quickly. Use this for GUI apps (notepad, calc, etc.) or any program where you don't need to wait for exit.".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type":"object","properties":{"command":{"type":"string","description":"Command to start"},"working_dir":{"type":"string","description":"Working directory"},"wait_seconds":{"type":"integer","description":"Seconds to wait for startup confirmation (default 3, range 1-10)"}},"required":["command"]})
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let val: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("Invalid arguments: {}", e))?;

        let command = val
            .get("command")
            .and_then(|v| v.as_str())
            .ok_or("Missing 'command' argument")?;

        // deny 词表检查（与 ExecTool 同源同语义——异步启动也是执行；
        // 2026-11-20 留痕同批修）。
        if let Some(hit) = deny_hit_in(&self.deny_entries, command) {
            return Err(deny_reject(command, hit, self.deny_audit_hook.as_ref()));
        }

        let wait_secs = val
            .get("wait_seconds")
            .and_then(|v| v.as_u64())
            .unwrap_or(3)
            .clamp(1, 10);

        // BUG-20261205-060：围栏/锚定基准分裂同 ExecTool——统一走
        // resolve_cwd 单点（workspace 锚定绝对路径，spawn 直接消费）。
        let cwd = resolve_cwd(
            &self.workspace,
            self.restrict,
            val.get("working_dir").and_then(|v| v.as_str()),
            self.editor_gate.as_ref(),
            self.boundary.as_deref(),
        )?;

        let mut child = {
            #[cfg(target_os = "windows")]
            let mut c = {
                #[allow(unused_imports)]
                use std::os::windows::process::CommandExt;
                let mut c = tokio::process::Command::new("cmd");
                c.raw_arg(format!("/C {}", command));
                c
            };
            #[cfg(not(target_os = "windows"))]
            let mut c = {
                let mut c = tokio::process::Command::new("sh");
                c.arg("-c").arg(command);
                c
            };
            c.current_dir(&cwd);
            // console 治理与五工具同源（黑窗根修：普通模式默认臂
            // 即 CREATE_NO_WINDOW；本工具不在 MOVE_TOOLS、gateway 从不把
            // exec_async 路由进受限 executor——受限臂纯防御）。
            #[cfg(target_os = "windows")]
            {
                if let Some(f) = console_creation_flags() {
                    c.creation_flags(f);
                }
            }
            // 环境凭据剥离：exec_async 不读输出 ≠
            // 不漏——子进程命令可自行把环境落盘/外传，同闸必须同源。
            let stripped = nemesis_utils::env_sanitize::sanitize_tokio_command(&mut c);
            if stripped > 0 {
                debug!("[Tools] env sanitized: {stripped} vars stripped");
            }
            // stdio 恒 null（BUG-20261123-002 同族）：本工具不读输出——piped
            // 的 Child 在「still running」臂随函数返回被 drop，管道读端随之
            // 关闭：Unix 侧常驻命令首次写 stdout 即 SIGPIPE 静默死亡（Windows
            // 侧写错误），「后台启动」契约被管道配置亲手破坏；workspace-dacl
            // 受限令牌下 piped 本就必死（ShellOutputCapture 注释）。两臂统一
            // 为三 null，contract = 后台进程对 stdio 写入永远安全。
            c.stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| format!("Failed to start command: {}", e))?
        };

        // Wait briefly to confirm startup
        let result =
            tokio::time::timeout(std::time::Duration::from_secs(wait_secs), child.wait()).await;

        match result {
            Ok(Ok(status)) => match startup_confirm_verdict(status.success(), status.code()) {
                StartupVerdict::Running => {
                    // 快退（wait_seconds 内退出 0）：fire-and-forget 合法完成。
                    Ok(format!(
                        "Command '{}' started and confirmed running",
                        command
                    ))
                }
                StartupVerdict::SignalDeath => Err(format!(
                    "Command '{}' exited prematurely (terminated by signal)",
                    command
                )),
                StartupVerdict::Failed(code) => Err(format!(
                    "Command '{}' exited prematurely with status: exit code: {}",
                    command, code
                )),
            },
            Ok(Err(e)) => Err(format!("Failed to wait for command: {}", e)),
            Err(_) => {
                // Timeout — process still running, which is the expected async case
                Ok(format!(
                    "Command '{}' started successfully (still running)",
                    command
                ))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// CronTool - Job scheduling (mirrors Go's CronTool)
// ---------------------------------------------------------------------------
