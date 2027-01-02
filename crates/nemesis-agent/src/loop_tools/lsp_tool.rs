//! the agent-facing `lsp` tool — read-only semantic code queries
//! (definition / references / implementation / hover) plus 's write-capable
//! `rename` (server-computed WorkspaceEdit applied through the security
//! pipeline) and `code_action` quickfix listing. Driven through real language
//! servers by `nemesis-lsp`.
//!
//! Registration follows the delegation-tool PATH-probe pattern (loop_tools.rs): the
//! tool exists for the model only when (a) config opted in via
//! `agents.lsp_tool.enabled` AND (b) at least one language server was
//! found on PATH at registration. `registration_plan` encodes that
//! decision as a pure function so acceptance ② (missing server ⇒ not
//! registered) is unit-testable without touching PATH.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use nemesis_lsp::{AppliedFileEdit, LspManager, LspOp};

use crate::context::RequestContext;
use crate::loop_tools::{Tool, WorkspaceBoundary};

pub struct LspTool {
    manager: Arc<LspManager>,
    /// rename 落盘的工作区边界（与 write_file 等文件
    /// 工具同源的第二道闸）。`gate_and_write` 对 WorkspaceEdit 逐文件过
    /// `validate_workspace_path`，越界文件进拒绝清单不落盘；相对路径解析
    /// 基点也随边界根（无边界维持 cwd 兼容——测试 / 独立 runner 形态）。
    boundary: Option<Arc<WorkspaceBoundary>>,
    /// rename 落盘闸宿主（SecurityPlugin）。rename 的每文件新全文以
    /// 合成 `write_file` 调用走完整 8 层管线（注入/凭据/DLP/scanner 见真
    /// 内容），auditor 审批在 `execute()` 内同步生效；guardian 语义二审
    /// 经 `guardian_gate` 与 dispatch 同源（此前文档
    /// 声称继承但实现缺失，high 模式下同内容直写会被送审、rename 直落）。
    /// None（feature 裁剪 /
    /// 插件未注入）时 rename 直接落盘——与 executor 分离前普通写工具的
    /// 无闸形态一致，语义诚实（gate 缺席≠gate 通过）。
    #[cfg(feature = "security")]
    pub(crate) security: Option<Arc<nemesis_security::pipeline::SecurityPlugin>>,
    #[cfg(not(feature = "security"))]
    #[allow(dead_code)]
    pub(crate) security: Option<()>,
}

impl LspTool {
    /// `timeout_secs`: per-request LSP budget (None = manager's 120s
    /// default). `idle_secs`: idle session reap threshold (None = 600s).
    ///
    /// Self-built-manager fallback path (tests, standalone agent runners).
    /// Production goes through [`LspTool::with_manager`] so the gateway owns
    /// the singleton and can `shutdown_all()` on graceful exit.
    pub fn new(timeout_secs: Option<u64>, idle_secs: Option<u64>) -> Self {
        Self {
            manager: Arc::new(LspManager::new(
                timeout_secs.map(Duration::from_secs),
                idle_secs.map(Duration::from_secs),
            )),
            boundary: None,
            security: None,
        }
    }

    /// （devtool-upgrade）: external-manager construction —
    /// agent_factory creates ONE `Arc<LspManager>` in `SharedResources`,
    /// hands it here, to the web server (`set_lsp_manager`), and calls
    /// `shutdown_all()` on gateway teardown. Without this, the tool built
    /// its own manager that no shutdown path could reach (orphaned language
    /// servers relied on kill_on_drop).
    pub fn with_manager(manager: Arc<LspManager>) -> Self {
        Self {
            manager,
            boundary: None,
            security: None,
        }
    }

    /// 挂工作区边界（生产装配形态）。rename 落盘
    /// 逐文件过 `validate_workspace_path`，相对路径解析基点 = 边界根。
    /// `new` / `with_manager` 签名不动（25+ 处测试调用点零波及）。
    pub fn with_boundary(mut self, boundary: Arc<WorkspaceBoundary>) -> Self {
        self.boundary = Some(boundary);
        self
    }

    /// The backing manager (test/observability access).
    pub fn manager(&self) -> &Arc<LspManager> {
        &self.manager
    }

    /// Pure registration decision (acceptance ②): enabled in config AND
    /// at least one language server available. The caller probes PATH and
    /// passes the count; this fn owns only the policy.
    pub fn registration_plan(enabled: bool, available_langs: usize) -> bool {
        enabled && available_langs > 0
    }
}

#[async_trait]
impl Tool for LspTool {
    fn description(&self) -> String {
        "对代码做语义操作：查找定义/引用/实现、查看悬停信息、重命名符号（跨文件，rename 结果经安全审批后落盘）、列出当前位置的快速修复（code_action）。由真实语言服务器（rust-analyzer/gopls 等）驱动，比文本 grep 更精确（跨文件、按符号）。".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "op": {
                    "type": "string",
                    "enum": ["definition", "references", "implementation", "hover", "rename", "code_action"],
                    "description": "Operation: definition (where is this symbol defined), references (all usages), implementation (impls of a trait/type), hover (type/doc at this position), rename (rename the symbol across files — requires new_name), code_action (list quickfixes at this position)."
                },
                "path": {
                    "type": "string",
                    "description": "Absolute file path (relative resolved against the working directory)."
                },
                "line": {
                    "type": "integer",
                    "description": "0-based line number."
                },
                "character": {
                    "type": "integer",
                    "description": "0-based column in UTF-16 code units (LSP convention)."
                },
                "new_name": {
                    "type": "string",
                    "description": "New symbol name (rename op only)."
                }
            },
            "required": ["op", "path", "line", "character"]
        })
    }

    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String> {
        let v: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("Invalid arguments: {}", e))?;

        let op_str = v
            .get("op")
            .and_then(|o| o.as_str())
            .ok_or("Missing 'op' argument")?;
        let op = LspOp::parse(op_str).ok_or_else(|| {
            format!(
                "Invalid 'op' {:?} — valid values: definition | references | implementation | hover | rename | code_action",
                op_str
            )
        })?;

        let path_str = v
            .get("path")
            .and_then(|p| p.as_str())
            .ok_or("Missing 'path' argument")?;
        // （BUG-20261117-067）输入路径与文件工具同源——带边界时统一走
        // [`resolve_tool_path`]（Read 族）：相对路径锚边界根 + restrict
        // 包含检查 + editor 开关读族臂（Full Access 解锁语义与 read_file
        // 一致）。旧行为缺陷：相对路径 join 边界根后**无包含检查**、绝对
        // 路径不校验——restrict=true 下 read_file 拒绝的界外路径经 lsp
        // 读族（definition/references/implementation/hover/code_action）
        // 可由语言服务器读取（内容经 hover/引用披露），同一路径两道
        // fence 结论分叉。rename 的落盘写面本就另行走 gate_and_write
        // （WriteDelete），不受本改动影响；界外 rename 输入现在在入口
        // 即拒（原先要到落盘阶段才被逐文件拒绝，结局一致、报错更早）。
        // 无边界形态（测试 / 独立 runner）：保持旧行为——相对路径按进程
        // cwd 锚定，绝对路径透传。
        let path = match self.boundary.as_deref() {
            Some(b) => crate::loop_tools::resolve_tool_path(
                path_str,
                Some(b),
                crate::loop_tools::FenceOpFamily::Read,
            )?,
            None => {
                let p = PathBuf::from(path_str);
                if p.is_relative() {
                    std::env::current_dir()
                        .map_err(|e| format!("cannot resolve relative path {path_str:?}: {e}"))?
                        .join(p)
                } else {
                    p
                }
            }
        };

        let line = v
            .get("line")
            .and_then(|l| l.as_u64())
            .ok_or("Missing or non-integer 'line' argument")?;
        let character = v
            .get("character")
            .and_then(|c| c.as_u64())
            .ok_or("Missing or non-integer 'character' argument")?;
        // LSP positions are u32; reject absurd values early rather than
        // truncating a u64 silently.
        let line = u32::try_from(line).map_err(|_| "'line' out of range")?;
        let character = u32::try_from(character).map_err(|_| "'character' out of range")?;

        match op {
            LspOp::Rename => {
                let new_name = v
                    .get("new_name")
                    .and_then(|n| n.as_str())
                    .ok_or("Missing 'new_name' argument for rename op")?;
                self.execute_rename(&path, line, character, new_name, context)
                    .await
            }
            LspOp::CodeAction => {
                let actions = self.manager.code_actions(&path, line, character).await?;
                if actions.is_empty() {
                    return Ok("(no quickfix code actions at this position)".to_string());
                }
                let mut out = format!("{} code action(s) available:\n", actions.len());
                for (i, a) in actions.iter().enumerate() {
                    let kind = a.kind.as_deref().unwrap_or("unclassified");
                    let flags = [
                        a.is_preferred.then_some("preferred"),
                        a.has_edit.then_some("with edit"),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(", ");
                    out.push_str(&format!(
                        "{}. [{kind}] {}{}\n",
                        i + 1,
                        a.title,
                        if flags.is_empty() {
                            String::new()
                        } else {
                            format!(" ({flags})")
                        }
                    ));
                }
                // 列表只展示不执行（apply 后置）——明确告知模型如何落地。
                out.push_str(
                    "(listing only — to apply a fix, use edit_file with the suggested change)",
                );
                Ok(out)
            }
            _ => self.manager.query(op, &path, line, character).await,
        }
    }
}

impl LspTool {
    /// rename 全链路。
    ///
    /// 1. 服务器算 WorkspaceEdit，逐文件读盘应用成新全文（manager::rename，
    ///    不写盘）；
    /// 2. **两阶段安全闸**：全部文件先各自过 8 层管线 + guardian 语义二审
    ///    （合成 `write_file` 调用，内容可见；guardian 走 guardian_gate 与
    ///    dispatch 同源），全部放行才进入写阶段——半改名状态是破碎代码，
    ///    宁可全有全无；
    /// 3. 逐文件写盘 → `notify_change` 回同步服务器文档 → 主文件等诊断
    ///    （编辑后闭环，复用的推送缓存：同一会话的 drain 顺带把其余
    ///    被改文件的推送也收进缓存）。
    async fn execute_rename(
        &self,
        path: &Path,
        line: u32,
        character: u32,
        new_name: &str,
        context: &RequestContext,
    ) -> Result<String, String> {
        let outcome = self.manager.rename(path, line, character, new_name).await?;
        if outcome.files.is_empty() {
            let suffix = if outcome.errors.is_empty() {
                String::new()
            } else {
                format!("; errors: {}", outcome.errors.join("; "))
            };
            return Err(format!("rename produced no applicable file edits{suffix}"));
        }

        // + 2: gate ALL files, then write ALL files (atomic enough:
        // a mid-write failure is reported honestly with which files landed).
        // `as_ref()` 对两个 cfg 形态都可用（security 形态字段是
        // Option<Arc<SecurityPlugin>> → Option<&Arc<...>>；占位形态是
        // Option<()> → Option<&()>），调用方 cfg-free——BUG-20261119-199
        // 起 security 形态签名收 &Arc（spawn_blocking 需 'static），
        // 旧 as_deref 分支不再适用。
        let security = self.security.as_ref();
        let (written, rejected) =
            gate_and_write(&outcome.files, security, self.boundary.as_deref(), context).await?;

        // resync server docs and harvest diagnostics. notify_change
        // is best-effort (diagnostics closure is an optimization, not a
        // dependency — same policy as 's edit path). 只同步实际落盘的文件
        // （被边界拒绝的文件内容未变，回灌服务器反而制造幻影文档状态）。
        let written_set: std::collections::HashSet<&str> =
            written.iter().map(|s| s.as_str()).collect();
        for f in outcome
            .files
            .iter()
            .filter(|f| written_set.contains(f.path.as_str()))
        {
            let _ = self
                .manager
                .notify_change(Path::new(&f.path), &f.new_text)
                .await;
        }
        let diags = self.manager.wait_for_diagnostics(path, 150, 2000).await;

        if written.is_empty() {
            // 全部文件被边界拒绝 = rename 一个字节都没落——诚实失败并把
            // 清单回给模型（与「rename produced no applicable file edits」
            // 同语义级别）。
            let detail = rejected
                .iter()
                .map(|(p, r)| format!("- {p}: {r}"))
                .collect::<Vec<_>>()
                .join("\n");
            return Err(format!(
                "rename rejected by workspace boundary, no files were modified:\n{detail}"
            ));
        }

        let mut out = format!(
            "Renamed to {new_name:?}: {} file(s) written:\n",
            written.len()
        );
        for (i, f) in outcome
            .files
            .iter()
            .filter(|f| written_set.contains(f.path.as_str()))
            .enumerate()
        {
            out.push_str(&format!("{}. {} ({} edits)\n", i + 1, f.path, f.edit_count));
        }
        if !rejected.is_empty() {
            out.push_str("Not written (outside workspace boundary):\n");
            for (p, r) in &rejected {
                out.push_str(&format!("- {p}: {r}\n"));
            }
        }
        if !outcome.errors.is_empty() {
            out.push_str("Not applied (errors):\n");
            for e in &outcome.errors {
                out.push_str(&format!("- {e}\n"));
            }
        }
        out.push_str(&format_rename_diagnostics(path, &diags));
        Ok(out)
    }
}

/// rename 后诊断块渲染（execute_rename 收尾段提纯为纯函数，行号惯例可
/// 直接单测）。BUG-20261113-144：此处曾**裸印 LSP 0-based 行/列号且无
/// 任何标注**——未标注的 `source:line:col` 按通用惯例（编译器/编辑器/
/// 诊断回灌面）读作 1-based，模型拿这个行号去 edit_file 会偏一行。
/// 修复 = +1 转 1-based 展示，与诊断回灌面（config_watch
/// apply_diagnostics_feedback 的 L{} 渲染）同惯例。manager.rs 查询面
/// （definition/references 列表）不跟随、维持「显式标注 0-based」——
/// 该面的数字会被模型原样回填为 lsp 工具的 line/character 入参（入参
/// 契约 0-based），标注比转换更不易错；两个消费面各自成立。
fn format_rename_diagnostics(file: &Path, diags: &[nemesis_lsp::proto::Diagnostic]) -> String {
    if diags.is_empty() {
        return format!(
            "Diagnostics after rename ({}): none reported\n",
            file.display()
        );
    }
    let errs = diags.iter().filter(|d| d.severity == 1).count();
    let warns = diags.iter().filter(|d| d.severity == 2).count();
    let mut out = format!(
        "Diagnostics after rename ({}): {errs} error(s), {warns} warning(s)\n",
        file.display()
    );
    for d in diags.iter().take(20) {
        let sev = match d.severity {
            1 => "error",
            2 => "warning",
            3 => "info",
            _ => "hint",
        };
        // LSP 位置 0-based → 1-based 展示（+1，行与列同转）。
        out.push_str(&format!(
            "- [{sev}] {}:{}:{}: {}\n",
            d.source.as_deref().unwrap_or("lsp"),
            d.range_start.0 + 1,
            d.range_start.1 + 1,
            d.message
        ));
    }
    out
}

/// 两阶段落盘：先全部过安全闸（合成 `write_file` ToolInvocation 走完整
/// 8 层管线——注入/凭据/DLP/scanner 看到的是真实新全文；guardian 语义二审
/// 经 `guardian_gate` 与 dispatch 同源），全部放行才逐文
/// 件写盘。任一文件被拦（规则层或 guardian）→ 一个字节都不落盘（半改名=
/// 破碎代码）。无闸形态（feature 裁剪/插件未注入）直接写——gate 缺席≠gate
/// 通过，语义与无闸的普通写工具一致。
///
/// 安全闸之前先做**逐文件工作区边界预分**——
/// `validate_workspace_path` 通过的文件才进闸+写阶段，越界文件进拒绝清单
/// （部分成功语义，与 rename 跨文件自然对齐：拒一处不连坐其余文件）。
/// 全部被拒时 written 为空，由调用方定失败语义。
///
/// 返回（实际落盘路径, 拒绝清单[(路径, 原因)]）；写盘中途失败 = Err 且错误
/// 消息**自带已落盘清单**（此前 `?` 直接返回丢现场——
/// 模型只看到第 N 个文件的 IO 失败，不知道前 N-1 个已改，半改名状态不可
/// 见无法补救；闸已全过，失败只可能是 IO 层）。
/// 合成 write_file 调用的**审批路由键**（K4b 与 dispatch 同源）：管线层 3
/// 从 invocation metadata 提取这三个键构造 ApprovalContext——审批卡按发起
/// 对话路由（IM 通道卡片回源，见 ChannelApprovalManager 的 chat_id 寻址）、
/// 审批续执行（respond_stale）按 session_key 回灌原会话。此前 gate_and_write
/// 构造 invocation 时 metadata 为空 HashMap，rename 落盘的审批卡在这两条
/// 路径上全瞎（guardian 二审的 ctx 是单独填的，两侧不对称暴露这是遗漏）。
#[cfg(feature = "security")]
pub(crate) fn approval_routing_metadata(
    context: &RequestContext,
) -> std::collections::HashMap<String, String> {
    let mut m = std::collections::HashMap::new();
    m.insert("approval_chat_id".to_string(), context.chat_id.clone());
    m.insert("approval_sender_id".to_string(), context.user.clone());
    // 审批续执行（2026-10-22）：重启补裁按它把裁决消息回灌原会话。
    m.insert(
        "approval_session_key".to_string(),
        context.session_key.clone(),
    );
    // BUG-20270102-016：根会话键随行——子代理审批卡的会话级全部放行按根键兜底。
    m.insert(
        "approval_root_session_key".to_string(),
        context.root_key().to_string(),
    );
    m
}

#[cfg(feature = "security")]
async fn gate_and_write(
    files: &[AppliedFileEdit],
    security: Option<&std::sync::Arc<nemesis_security::pipeline::SecurityPlugin>>,
    boundary: Option<&WorkspaceBoundary>,
    context: &RequestContext,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    // 边界预分：越界文件不进闸（省审批面）也不落盘。界内文件带**解析后
    // 的绝对路径**进闸+落盘（相对路径锚定边界根）——预分只校验不替换落点
    // 的话，相对路径会写进进程 cwd（污染源树/丢文件，实测抓到的缺陷）。
    // None 边界 = resolve 透传（行为同前）。
    // 族 = WriteDelete（复核修正）：rename 落盘是写操作（与
    // 下方合成 `write_file` 安全闸同一口径）——围栏按写删族问闸，full-only
    // 时界外照拒（与审批层回落判定同源），双开才放；误标 Read 会围栏比
    // 审批层松（两层分叉）。
    let mut in_scope: Vec<(&AppliedFileEdit, std::path::PathBuf)> = Vec::with_capacity(files.len());
    let mut rejected = Vec::new();
    for f in files {
        match crate::loop_tools::resolve_tool_path(
            &f.path,
            boundary,
            crate::loop_tools::FenceOpFamily::WriteDelete,
        ) {
            Ok(resolved) => in_scope.push((f, resolved)),
            Err(reason) => rejected.push((f.path.clone(), reason)),
        }
    }

    if let Some(security) = security {
        for (f, resolved) in &in_scope {
            let args = serde_json::json!({"path": resolved, "content": f.new_text});
            // BUG-20261204-027：统一装配点随循环逐文件构造（此前
            // ..Default 漏 sender_id/tool_args——guardian 卡丢预览/发起人）。
            let approval_ctx = crate::r#loop::dispatch_approval_ctx(context, args.clone(), None);
            let invocation = nemesis_security::types::ToolInvocation {
                tool_name: "write_file".to_string(),
                args: args.clone(),
                user: String::new(),
                source: context.channel.clone(),
                // K4b：审批路由键随行（与 dispatch 构造点同一组键，见
                // approval_routing_metadata 的 doc）。
                metadata: approval_routing_metadata(context),
            };
            // BUG-20261119-199：execute 含审批等待——auditor RequireApproval
            // 时 request_approval_sync_ctx 在 auditor 内同步阻塞（最长 300s），
            // 裸调占死 tokio worker（dispatch 主路径 tool_dispatch.rs 修过的
            // 同一问题：并行批 N 张审批卡 = N 个 worker 饿死；current_thread
            // runtime 上 WebApprovalManager 的 block_in_place 还会 panic）。
            // 包 spawn_blocking 出 worker 线程，阻塞语义不变（仍等裁决/超时）。
            // estop 打断不在本层（AgentLoop 订阅句柄不可达，dispatch 专有）。
            // BUG-20261119-199：execute 含审批等待——auditor RequireApproval
            // 时 request_approval_sync_ctx 在 auditor 内同步阻塞（最长 300s），
            // 裸调占死 tokio worker（dispatch 主路径 tool_dispatch.rs 修过的
            // 同一问题：并行批 N 张审批卡 = N 个 worker 饿死；current_thread
            // runtime 上 WebApprovalManager 的 block_in_place 还会 panic）。
            // 包 spawn_blocking 出 worker 线程，阻塞语义不变（仍等裁决/超时）。
            // estop 打断不在本层（AgentLoop 订阅句柄不可达，dispatch 专有）。
            let (allowed, deny) = {
                let tracked_security = std::sync::Arc::clone(security);
                let tracked_invocation = invocation.clone();
                tokio::task::spawn_blocking(move || tracked_security.execute(&tracked_invocation))
                    .await
                    .unwrap_or_else(|e| {
                        (
                            false,
                            Some(nemesis_security::types::DenyInfo {
                                layer: "runtime",
                                policy: "spawn_blocking".to_string(),
                                summary: format!("security check aborted: {e}"),
                                suggestion: None,
                            }),
                        )
                    })
            };
            if !allowed {
                let info = deny.unwrap_or_else(|| nemesis_security::types::DenyInfo {
                    layer: "unknown",
                    policy: "security_pipeline".to_string(),
                    summary: "operation denied by security policy".to_string(),
                    suggestion: None,
                });
                return Err(format!(
                    "⛔ SECURITY BLOCKED rename write to {}: [{}:{}] {} — no files were modified. Inform the user that the operation was rejected.",
                    resolved.display(),
                    info.layer,
                    info.policy,
                    info.summary
                ));
            }
            // guardian 与 dispatch 同源（统一定义
            // guardian_gate）。合成 write_file 无 op 投影，危级走静态表——
            // 与 dispatch 无 override 路径完全同口径。
            let danger = security.tool_danger_level("write_file");
            if let crate::guardian_gate::GuardianGate::Blocked(text) =
                crate::guardian_gate::guardian_gate(
                    security,
                    "write_file",
                    &args.to_string(),
                    &danger,
                    &approval_ctx,
                )
                .await
            {
                return Err(format!("{text} — no files were modified."));
            }
        }
    }
    let mut written = Vec::with_capacity(in_scope.len());
    let mut write_errors: Vec<String> = Vec::new();
    for (f, resolved) in &in_scope {
        // 原子写（与 fs.rs edit 族同纪律，BUG-20261116-010 同族延伸）：
        // rename 重构同样是 agent 侧工作区内容替换，撕裂写 = 半截源文件
        // （symlink 保链为 helper 内建语义，BUG-20261117-074）。
        match nemesis_utils::write_file_atomic(
            &resolved.to_string_lossy(),
            f.new_text.as_bytes(),
            0o644,
        ) {
            Ok(()) => written.push(resolved.to_string_lossy().into_owned()),
            Err(e) => write_errors.push(format!("write {} failed: {e}", resolved.display())),
        }
    }
    if !write_errors.is_empty() {
        // 写盘中途失败必须带**已落盘清单**——半改名状态
        // 对调用方可见才能正确补救。此前 `?` 直接返回 Err，注释承诺的
        // 「已落盘者如实上报」做不到：模型只看到第 N 个文件的 IO 失败，
        // 不知道前 N-1 个已经改了（会盲目重试整个 rename）。
        return Err(format!(
            "rename write phase failed; {} file(s) already written: [{}]; errors: {}",
            written.len(),
            written.join(", "),
            write_errors.join("; ")
        ));
    }
    Ok((written, rejected))
}

/// 非 security 形态：无闸直写（签名对齐让调用方 cfg-free）。边界预分同上
/// （界内文件以解析后的绝对路径落盘——相对路径锚定边界根，不碰进程 cwd）。
#[cfg(not(feature = "security"))]
async fn gate_and_write(
    files: &[AppliedFileEdit],
    _security: Option<&()>,
    boundary: Option<&WorkspaceBoundary>,
    _context: &RequestContext,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    let mut in_scope: Vec<(&AppliedFileEdit, std::path::PathBuf)> = Vec::with_capacity(files.len());
    let mut rejected = Vec::new();
    for f in files {
        // 族 = WriteDelete（同 security 形态口径）：rename 落盘是写操作。
        match crate::loop_tools::resolve_tool_path(
            &f.path,
            boundary,
            crate::loop_tools::FenceOpFamily::WriteDelete,
        ) {
            Ok(resolved) => in_scope.push((f, resolved)),
            Err(reason) => rejected.push((f.path.clone(), reason)),
        }
    }
    let mut written = Vec::with_capacity(in_scope.len());
    let mut write_errors: Vec<String> = Vec::new();
    for (f, resolved) in &in_scope {
        // 原子写（与 fs.rs edit 族同纪律，BUG-20261116-010 同族延伸）：
        // rename 重构同样是 agent 侧工作区内容替换，撕裂写 = 半截源文件
        // （symlink 保链为 helper 内建语义，BUG-20261117-074）。
        match nemesis_utils::write_file_atomic(
            &resolved.to_string_lossy(),
            f.new_text.as_bytes(),
            0o644,
        ) {
            Ok(()) => written.push(resolved.to_string_lossy().into_owned()),
            Err(e) => write_errors.push(format!("write {} failed: {e}", resolved.display())),
        }
    }
    if !write_errors.is_empty() {
        // 同 security 形态——失败必须带已落盘清单。
        return Err(format!(
            "rename write phase failed; {} file(s) already written: [{}]; errors: {}",
            written.len(),
            written.join(", "),
            write_errors.join("; ")
        ));
    }
    Ok((written, rejected))
}

#[cfg(test)]
mod tests;

// 覆盖率补充批次：execute 参数校验决策表 / registration_plan /
// gate_and_write 无闸直写。
#[cfg(test)]
mod cov_tests;
