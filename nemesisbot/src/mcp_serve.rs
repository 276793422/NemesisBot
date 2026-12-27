//! 【游离域标记 2026-12-11】MCP 域检出为游离域：域逻辑现住主模块 nemesisbot/src，未回归归属
//! crate（nemesis-mcp）。未来要修复、独立、继续整合。
//!
//! `nemesisbot mcp-serve` —— stdio MCP server。
//!
//! 把 NemesisBot 的能力作为 MCP（Model Context Protocol）server 通过 stdio
//! 暴露，Claude Code / Cursor 等 MCP 客户端零改造接入。协议层复用
//! `nemesis-mcp` 的 server 侧实现（[`nemesis_mcp::server::McpServer`]：
//! initialize / tools/list / tools/call / resources / ping 全套），本模块
//! 只补 stdio ndjson 帧循环与式装配。
//!
//! 装配与 ACP（`crate::acp.rs`）同构：进程启动时**一次完整式装配**
//! （`build_security_plugin` + `SharedResources` + `build_agent_loop`，与
//! `commands/run.rs` 逐行同源）——安全 8 层 + guardian + tier 过滤 +
//! turn_guard 与 gateway **同源生效**，MCP 出口不是安全旁路。`run` 工具
//! 走装配出的同一个 agent loop 的 `run_detached_events`（与 headless run
//! / spawn 子代理同一条全治理链路）。
//!
//! v1 工具面（四个）：
//! - `run`：headless 单任务（LLM + 工具全链，可能耗时数分钟）。
//! - `sessions_list`：列出会话（与 Dashboard `sessions.list` 同源扫描
//!   `workspace/logs/session_logs/*.jsonl`）。
//! - `memory_search`：记忆检索（enhanced memory 开 = MemoryToolExecutor
//!   同源路径；否则回落 `workspace/memory/` 轻量文本检索）。
//! - `board_issue_query`：看板 issue 查询（board feature 裁剪时诚实报错）。
//!
//! 协议边界（v1 诚实边界）：
//! - stdout 是协议帧专用通道，任何日志一律 stderr（ACP 同纪律）。
//! - JSON-RPC 通知（无 id 帧，如 `notifications/initialized`）按 JSON-RPC
//!   语义不回帧（[`is_notification`] 判定）。
//! - 入站帧带 64MB 字节闸（[`crate::acp::LineReader`]，acp 同源成帧纪律
//!   ——BUG-20261029-160 家族）：超限帧回 -32700 继续服务、绝不无限物化
//!   直到 OOM；非 UTF-8 帧 lossy 替换 → -32700，一行坏字节不再终止整个
//!   server。
//! - 无 resources/prompts 实际内容、无增量流式（`run` 整段返回）；MCP
//!   客户端自带的超时对长任务生效。
//! - sync ToolHandler → async 桥用 `block_in_place` + `Handle::block_on`
//!   （AcpApprovalManager 同款手法），要求 multi-thread runtime——
//!   `nemesisbot mcp-serve` 经 `#[tokio::main]` / macOS 手动 multi-thread
//!   runtime 满足。

use std::path::Path;
use std::sync::Arc;

use nemesis_mcp::server::{McpServer, ToolHandler};
use nemesis_mcp::types::{JSONRPCError, JSONRPCResponse, McpTool, ToolCallResult};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::acp::{LineReader, MAX_FRAME_BYTES};

/// MCP server 身份名（initialize 的 serverInfo.name）。
pub const SERVER_NAME: &str = "nemesisbot";

// ---------------------------------------------------------------------------
// 式装配（ACP / run 同源）
// ---------------------------------------------------------------------------

/// mcp-serve 的装配产物。`security_active` 是「安全 8 层是否真实在位」的
/// 结构断言面（build_security_plugin 返回 Some = true；config 关闭或
/// security feature 裁剪 = false，诚实呈现绝不谎报）。
pub struct McpServeAssembly {
    pub home: std::path::PathBuf,
    pub workspace: std::path::PathBuf,
    pub agent_loop: Arc<nemesis_agent::r#loop::AgentLoop>,
    pub security_active: bool,
    /// enhanced memory 开（config.json `memory.enabled=true` 且 memory
    /// feature 编译）时的同源记忆执行器（gateway ctx.rs 同款构造）。
    #[cfg(feature = "memory")]
    pub memory_executor: Option<Arc<nemesis_memory::memory_tools::MemoryToolExecutor>>,
}

/// 手写 Debug（AgentLoop / MemoryToolExecutor 不 impl Debug；测试里
/// `unwrap_err` 需要 Ok 侧 Debug）。
impl std::fmt::Debug for McpServeAssembly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServeAssembly")
            .field("home", &self.home)
            .field("workspace", &self.workspace)
            .field("security_active", &self.security_active)
            .finish_non_exhaustive()
    }
}

/// 一次完整式装配（`commands/run.rs` 同源：config 加载 → credentials/
/// vault（调用方 run_command 已做）→ security plugin → SharedResources →
/// build_agent_loop）。装配失败 = Err（含用户可读 remedy）。
pub async fn assemble(home: &Path) -> Result<McpServeAssembly, String> {
    // 配置必须存在（headless 不隐式 onboard，与 run/acp 同纪律）。
    let config_path = crate::common::config_path(home);
    if !config_path.exists() {
        return Err(format!(
            "Configuration not found: {}. Run 'nemesisbot onboard default' first.",
            config_path.display()
        ));
    }
    let cfg = nemesis_config::load_config(&config_path)
        .map_err(|e| format!("failed to load config: {e}"))?;
    let workspace = crate::common::workspace_path(home);

    // SecurityPlugin——与 gateway 完全同一构造（提取的统一定义）。
    // 主闸裁决已内聚（off 档批）：内部读 raw config.json。
    let security_plugin = crate::security::security_setup::build_security_plugin(home).await;
    let security_active = security_plugin.is_some();

    let config_store = Arc::new(nemesis_config::ConfigStore::from_config(
        cfg.clone(),
        config_path,
    ));
    // 急停态：进程级共享 EstopState（estop_follower::shared_estop——
    // gateway 的急停经 estop_follower 轮询镜像到它。此前 Default::default()
    // 内建孤立 EstopState——gateway 急停对本进程不可达，「MCP 出口不是
    // 安全旁路」对 estop 一项不成立）。
    let estop = crate::estop_follower::shared_estop();
    // BUG-20261216-022：mcp-serve skills 面与 gateway 同源接线（loader 恒建 +
    // registry 按 config.skills.json 装配）——此前字面量漏两字段 = 恒 None，
    // 内嵌 agent loop 的 skills 族四工具全部缺席（MCP 出口不是旁路）。
    let (skills_loader, skills_registry) = crate::agent_factory::maybe_skills_family(home, &cfg);
    let shared = Arc::new(crate::agent_factory::SharedResources {
        home: home.to_path_buf(),
        workspace: workspace.clone(),
        config_store,
        security_plugin,
        mcp_enabled: cfg.mcp.as_ref().map(|m| m.enabled).unwrap_or(false),
        mcp_config_path: crate::common::mcp_config_path(home),
        // v1 不透工具事件（无流式契约）；需要时挂 broadcast + 通知即可。
        agent_event_tx: None,
        estop,
        // BUG-20261216-022：skills 面（loader + registry）接线，同上纪律。
        skills_loader,
        skills_registry,
        ..Default::default()
    });
    let agent_loop = crate::agent_factory::build_agent_loop(&shared)
        .map_err(|e| format!("failed to build agent loop: {e}"))?;

    // enhanced memory：gateway ctx.rs 同款构造（with_config_dir 自动探测
    // ONNX 插件，缺插件自动降级 basic，绝不 panic）。
    #[cfg(feature = "memory")]
    let memory_executor = {
        if cfg.memory.as_ref().map(|m| m.enabled).unwrap_or(false) {
            let memory_data_dir = home.join("workspace").join("memory_vector");
            let config_dir = home.join("workspace").join("config");
            // R2590（异步上下文阻塞调用面）：与 gateway ctx.rs 同款——
            // with_config_dir 首次启用且模型缺失时同步下载 embedding 模型
            //（最长 600s/文件），async 装配路径直接调用会阻塞 tokio worker
            // 整个下载窗口。移入 spawn_blocking；JoinError = 初始化 panic，
            // 按原语义上抛终止装配。
            let mgr = Arc::new(
                tokio::task::spawn_blocking({
                    let memory_data_dir = memory_data_dir.clone();
                    let config_dir = config_dir.clone();
                    move || {
                        nemesis_memory::manager::MemoryManager::with_config_dir(
                            &memory_data_dir,
                            &config_dir,
                        )
                    }
                })
                .await
                .map_err(|e| format!("memory manager init panicked: {e}"))?,
            );
            // #47 记忆投毒隔离：与 gateway ctx 同源双信号内容闸（MCP 出口
            // 不是安全旁路——memory_write 同样要过隔离扫描）。
            #[cfg(feature = "security")]
            crate::memory::memory_content_gate::install_content_gate(
                &mgr,
                &crate::common::workspace_path(home),
            );
            Some(Arc::new(
                nemesis_memory::memory_tools::MemoryToolExecutor::new(mgr),
            ))
        } else {
            None
        }
    };

    Ok(McpServeAssembly {
        home: home.to_path_buf(),
        workspace,
        agent_loop,
        security_active,
        #[cfg(feature = "memory")]
        memory_executor,
    })
}

// ---------------------------------------------------------------------------
// 工具面（四个）
// ---------------------------------------------------------------------------

/// v1 工具清单（静态定义；handler 由 [`make_handler`] 按 name 装配）。
pub fn tool_definitions() -> Vec<McpTool> {
    vec![
        McpTool {
            name: "run".into(),
            description: Some(
                "Run a NemesisBot agent task (headless, full security pipeline). \
                 Executes an autonomous LLM + tools loop and returns the final reply. \
                 May take minutes; subject to the MCP client's own timeout."
                    .into(),
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "task": {"type": "string", "description": "Task prompt (required)"},
                    "max_turns": {"type": "integer", "description": "Tool-turn budget (0 = config default)"}
                },
                "required": ["task"]
            }),
            ..Default::default()
        },
        McpTool {
            name: "sessions_list".into(),
            description: Some(
                "List NemesisBot conversations (session logs under workspace/logs/session_logs). \
                 Read-only; same source as the Dashboard session list."
                    .into(),
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "limit": {"type": "integer", "description": "Max sessions to return (default 50, cap 200)"}
                }
            }),
            ..Default::default()
        },
        McpTool {
            name: "memory_search".into(),
            description: Some(
                "Search NemesisBot memory. Uses the enhanced memory stack when enabled \
                 (TF-IDF / vector / episodic / graph); always also searches the \
                 workspace memory markdown files as a lightweight fallback."
                    .into(),
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Search query (required)"},
                    "limit": {"type": "integer", "description": "Max hits (default 10, cap 50)"}
                },
                "required": ["query"]
            }),
            ..Default::default()
        },
        McpTool {
            name: "board_issue_query".into(),
            description: Some(
                "Query NemesisBot board issues (read-only). Without 'number' returns a \
                 filtered list; with 'number' (e.g. NB-1) returns issue detail + comments. \
                 Errors honestly when the board subsystem is not compiled in."
                    .into(),
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "number": {"type": "string", "description": "Issue number for detail view, e.g. NB-1"},
                    "status": {"type": "string", "description": "Status filter: backlog/todo/in_progress/in_review/done/blocked/cancelled"},
                    "query": {"type": "string", "description": "Substring filter on number/title"},
                    "limit": {"type": "integer", "description": "Max issues in list view (default 50, cap 200)"}
                }
            }),
            ..Default::default()
        },
    ]
}

/// sync ToolHandler → async 桥：`block_in_place` 把当前 worker 线程转为
/// blocking 线程后 `block_on` 驱动内层 future（AcpApprovalManager 同款
/// 手法；要求 multi-thread runtime，见模块头）。**内层 future 必须
/// 'static**（按值持有 `Arc`/`Value` 捕获——泛型签名无法把 `Fut` 的
/// 生命周期绑到 `F` 的借用上，借用捕获过不了编译）。
fn bridge<F, Fut>(make_future: F) -> ToolCallResult
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = ToolCallResult> + 'static,
{
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(make_future()))
}

/// 按工具名装配 handler（[`tool_definitions`] 的运行时半边）。
fn make_handler(name: &str, asm: &Arc<McpServeAssembly>) -> Option<ToolHandler> {
    match name {
        "run" => {
            let asm = Arc::clone(asm);
            Some(Arc::new(move |args| {
                let asm = Arc::clone(&asm);
                bridge(move || tool_run(asm, args))
            }))
        }
        "sessions_list" => {
            let asm = Arc::clone(asm);
            Some(Arc::new(move |args| {
                let asm = Arc::clone(&asm);
                bridge(move || tool_sessions_list(asm, args))
            }))
        }
        "memory_search" => {
            let asm = Arc::clone(asm);
            Some(Arc::new(move |args| {
                let asm = Arc::clone(&asm);
                bridge(move || tool_memory_search(asm, args))
            }))
        }
        "board_issue_query" => {
            let asm = Arc::clone(asm);
            // SQLite 本地只读查询，同步执行即可（不占异步桥）。
            Some(Arc::new(move |args| tool_board_issue_query(&asm, &args)))
        }
        _ => None,
    }
}

/// `run` 工具：headless 单任务，走装配出的同一个 agent loop
/// （`run_detached_events`——与 `nemesisbot run` / spawn 子代理同一条全治理
/// 链路；安全 8 层在 dispatch 前照常全跑）。
async fn tool_run(asm: Arc<McpServeAssembly>, args: Value) -> ToolCallResult {
    let Some(task) = args.get("task").and_then(|v| v.as_str()) else {
        return ToolCallResult::err("missing required argument: task (string)");
    };
    if task.trim().is_empty() {
        return ToolCallResult::err("task must not be empty");
    }
    let max_turns = args
        .get("max_turns")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .min(u32::MAX as u64) as u32;
    let events = asm
        .agent_loop
        .run_detached_events(
            task,
            nemesis_agent::r#loop::DetachedOpts {
                depth: 0,
                max_turns,
                ..Default::default()
            },
        )
        .await;
    // 折叠语义与 `nemesisbot run` 同源（commands::run:fold_text：Done 优先）。
    match crate::commands::run::fold_text(&events) {
        (Some(m), _) => ToolCallResult::ok(m),
        (None, Some(e)) => ToolCallResult::err(format!("agent error: {e}")),
        (None, None) => ToolCallResult::err("agent produced no output"),
    }
}

/// `sessions_list` 工具：Dashboard `sessions.list` 同源扫描
/// （`nemesis_web::handlers::logs::scan_session_logs`），裁剪成紧凑字段。
async fn tool_sessions_list(asm: Arc<McpServeAssembly>, args: Value) -> ToolCallResult {
    let workspace = asm.workspace.to_string_lossy().to_string();
    let mut all = match nemesis_web::handlers::logs::scan_session_logs(&workspace) {
        Ok(rows) => rows,
        Err(e) => {
            // BUG-20261227-077 漏改面：扫描读失败 loud——MCP 客户端拿错误，
            // 不拿伪装成「无会话」的空清单。
            return ToolCallResult::err(format!("sessions.list scan failed: {e}"));
        }
    };
    // 截断前 recency 重排（BUG-20261126-117）：scan_session_logs 保持
    // read_dir 天然序（NTFS 字典序 / ext4 哈希序，平台实现细节），直接
    // take(limit) 打在随机序上 = MCP 客户端拿到「任意 limit 个会话」
    // 而非「最近 limit 个」（工具声明「same source as the Dashboard
    // session list」——Dashboard 两面在 BUG-20261116-011 / 168 根修时
    // 已补收尾重排，本面漏改）。排序真相源与 Dashboard 同一函数。
    all.sort_by(nemesis_web::handlers::logs::session_recency_cmp);
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(50)
        .clamp(1, 200) as usize;
    let sessions: Vec<Value> = all
        .iter()
        .take(limit)
        .map(|s| {
            json!({
                "id": s.get("id"),
                "session_key": s.get("session_key"),
                "title": s.get("title"),
                "startTime": s.get("startTime"),
                "lastTime": s.get("lastTime"),
                "messageCount": s.get("messageCount"),
            })
        })
        .collect();
    let payload = json!({
        "total": all.len(),
        "shown": sessions.len(),
        "sessions": sessions,
    });
    ToolCallResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

/// `memory_search` 工具：enhanced memory 开 = MemoryToolExecutor 同源路径
/// （agent 的 memory_search 工具同一实现）；否则/之外恒并做
/// `workspace/memory/` 轻量文本检索（MEMORY.md 等静态面不在向量库里，
/// 两路信息互补）。
async fn tool_memory_search(asm: Arc<McpServeAssembly>, args: Value) -> ToolCallResult {
    let Some(query) = args.get("query").and_then(|v| v.as_str()) else {
        return ToolCallResult::err("missing required argument: query (string)");
    };
    if query.trim().is_empty() {
        return ToolCallResult::err("query must not be empty");
    }
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(10)
        .clamp(1, 50) as usize;

    let mut sections: Vec<String> = Vec::new();

    // 同源 enhanced 路径（feature 裁剪或 config 关时跳过）。
    #[cfg(feature = "memory")]
    if let Some(exec) = &asm.memory_executor {
        let res = exec
            .execute(
                "memory_search",
                &json!({"query": query, "limit": limit}),
                // MCP server 无会话上下文 → 恒主域（与改造前行为一致）。
                "",
            )
            .await;
        if res.success {
            sections.push(res.content);
        } else {
            // 检索失败不静默：把错误如实带出，文件检索结果照常附后。
            sections.push(format!("[enhanced memory error] {}", res.content));
        }
    }

    // 轻量文本检索（恒做；静态 memory 面与向量库互补）。
    let hits = search_memory_files(&asm.workspace, query, limit);
    if hits.is_empty() {
        sections.push(format!(
            "No matches in workspace memory files (memory/*.md) for: {query}"
        ));
    } else {
        let body = hits
            .iter()
            .map(|h| format!("{}:{}: {}", h.file, h.line_no, h.line))
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!("Workspace memory file hits:\n{body}"));
    }

    ToolCallResult::ok(sections.join("\n\n"))
}

/// 轻量文本检索单条命中（纯数据，便于单测）。
pub struct MemoryFileHit {
    /// 相对 workspace 的文件路径（`memory/MEMORY.md`）。
    pub file: String,
    /// 1-based 行号。
    pub line_no: usize,
    /// 行文本（截断到 300 字符）。
    pub line: String,
}

/// `workspace/memory/` 下 *.md 的大小写不敏感子串检索（递归，≤200 文件 /
/// 单文件 ≤1MB 防护）。目录不存在 = 空结果（不是错误——记忆面可以为空）。
pub fn search_memory_files(workspace: &Path, query: &str, limit: usize) -> Vec<MemoryFileHit> {
    let mut hits = Vec::new();
    let needle = query.to_lowercase();
    let mut files: Vec<std::path::PathBuf> = Vec::new();
    collect_markdown_files(&workspace.join("memory"), 0, &mut files);
    // 显式排序：read_dir 顺序平台相关（NTFS 近似字典序 / ext4 哈希序），不排
    // 则命中顺序跨平台跨次运行不稳定（Linux CI 实证 sub.md 抢在 MEMORY.md 前）。
    files.sort();
    for path in files {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        let rel = path
            .strip_prefix(workspace)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| path.to_string_lossy().to_string());
        for (idx, line) in content.lines().enumerate() {
            if line.to_lowercase().contains(&needle) {
                hits.push(MemoryFileHit {
                    file: rel.clone(),
                    line_no: idx + 1,
                    line: line.trim().chars().take(300).collect(),
                });
                if hits.len() >= limit {
                    return hits;
                }
            }
        }
    }
    hits
}

/// 递归收集.md 文件（深度 ≤4、≤200 个——防劫持遍历）。
fn collect_markdown_files(dir: &Path, depth: usize, out: &mut Vec<std::path::PathBuf>) {
    if depth > 4 || out.len() >= 200 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut kids: Vec<_> = entries.flatten().collect();
    // 确定性走查序：≤200 截断发生在收集过程中（提前
    // return），哪些文件参与轻量检索依赖遍历序，而 read_dir 顺序是平台
    // 实现细节（NTFS 字典序 vs ext4 哈希序）——每层按文件名排序，同一
    // 记忆库跨平台截断出同一子集。
    kids.sort_by_key(|e| e.file_name());
    for ent in kids {
        let path = ent.path();
        if path.is_dir() {
            collect_markdown_files(&path, depth + 1, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("md") {
            // 单文件 ≤1MB 防护；超限跳过（诚实边界：超大记忆文件不走轻量检索）。
            if ent
                .metadata()
                .map(|m| m.len() <= 1024 * 1024)
                .unwrap_or(false)
            {
                out.push(path);
            }
            if out.len() >= 200 {
                return;
            }
        }
    }
}

/// `board_issue_query` 工具（同步实现：本地 SQLite 只读查询）。
/// board feature 裁剪构建下诚实报错。
#[cfg(feature = "board")]
fn tool_board_issue_query(asm: &McpServeAssembly, args: &Value) -> ToolCallResult {
    use nemesis_board::models::{IssueFilter, IssueStatus};

    let db_path = asm.workspace.join("board").join("board.db");
    if !db_path.exists() {
        // 只读语义：库不存在 ≠ 错误——返回空集 + 注记，绝不顺手建库。
        return ToolCallResult::ok(
            serde_json::to_string_pretty(&json!({
                "issues": [],
                "note": "看板库不存在（尚无 issue——看板未初始化或未建过单）",
            }))
            .unwrap_or_default(),
        );
    }
    let store = match nemesis_board::BoardStore::open(&db_path, "NB") {
        Ok(s) => s,
        Err(e) => return ToolCallResult::err(format!("failed to open board store: {e}")),
    };

    // 单卡详情优先：number（NB-1 形态；纯数字 = 数字 id → NB-{n} 归一，
    // 与 board_issue_tool / board_evidence_tool 同纪律）→ issue + 评论。
    if let Some(number) = args
        .get("number")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        // 纯数字输入按数字 id 归一为 NB-{n}——提示文案声称支持数字 id，
        // 此前不做归一直落 number 列精确匹配（"5" ≠ "NB-5"）必败，失败
        // 文案还叫用户改用数字 id，自相矛盾。
        let normalized = if number.chars().all(|c| c.is_ascii_digit()) {
            format!("NB-{number}")
        } else {
            number.to_string()
        };
        let issue = match store.get_issue_by_number(&normalized) {
            Ok(i) => i,
            // store 错误原文透传：not-found 时 store 自述「issue NB-9 not
            // found」，真 store 错误（BUSY/库损坏/行反序列化）带真实根因
            // ——此前 Err(_) 一律改写成「issue not found: {number}」，
            // 把 store 层任何失败都捏造成「单子不存在」的事实断言。
            Err(e) => {
                return ToolCallResult::err(format!("{e}（支持编号 NB-1 或数字 id）"));
            }
        };
        // 评论读取错误响亮上抛——此前 unwrap_or_default() 把 store 错误
        // 静默成「零评论」假象（缺陷 19 族：空比失败更难排查）。
        let comment_rows = match store.list_comments(issue.id) {
            Ok(c) => c,
            Err(e) => {
                return ToolCallResult::err(format!("failed to list comments: {e}"));
            }
        };
        let comments: Vec<Value> = comment_rows
            .iter()
            .map(|c| {
                json!({
                    "author": format!("{}/{}", c.author.kind, c.author.id),
                    "content": c.content,
                })
            })
            .collect();
        let payload = json!({
            "issue": issue_to_json(&issue),
            "description": issue.description,
            "comments": comments,
        });
        return ToolCallResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default());
    }

    // 列表视图：status / query 过滤 + limit 截断。
    let status = match args.get("status").and_then(|v| v.as_str()) {
        None => None,
        Some(s) if s.trim().is_empty() => None,
        Some(s) => match IssueStatus::from_str(s) {
            Some(st) => Some(st),
            None => {
                return ToolCallResult::err(format!(
                    "unknown status: {s}（可选 backlog/todo/in_progress/in_review/done/blocked/cancelled）"
                ));
            }
        },
    };
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(50)
        .clamp(1, 200) as usize;
    let filter = IssueFilter {
        status,
        query: args
            .get("query")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        ..Default::default()
    };
    let issues = match store.list_issues(&filter) {
        Ok(v) => v,
        Err(e) => return ToolCallResult::err(format!("failed to list issues: {e}")),
    };
    let total = issues.len();
    let payload = json!({
        "total": total,
        "shown": total.min(limit),
        "issues": issues.iter().take(limit).map(issue_to_json).collect::<Vec<_>>(),
    });
    ToolCallResult::ok(serde_json::to_string_pretty(&payload).unwrap_or_default())
}

/// Issue → 紧凑 JSON（面向外部 MCP 客户端，不漏内部字段）。
#[cfg(feature = "board")]
fn issue_to_json(issue: &nemesis_board::Issue) -> Value {
    let assignee = match (&issue.assignee, &issue.assignee_id) {
        (Some(a), Some(id)) => json!(format!("{a}/{id}")),
        _ => Value::Null,
    };
    json!({
        "number": issue.number,
        "title": issue.title,
        "status": issue.status.to_string(),
        "priority": issue.priority,
        "assignee": assignee,
        "parent_issue_id": issue.parent_issue_id,
        "project_id": issue.project_id,
    })
}

/// board feature 裁剪构建：诚实报错（IoT / minimal 构建的既定语义）。
#[cfg(not(feature = "board"))]
fn tool_board_issue_query(_asm: &McpServeAssembly, _args: &Value) -> ToolCallResult {
    ToolCallResult::err("board subsystem is not compiled in this build (feature=board 裁剪)")
}

// ---------------------------------------------------------------------------
// 协议循环
// ---------------------------------------------------------------------------

/// 行是否为 JSON-RPC 通知（无 id 帧）。通知按 JSON-RPC 语义不回帧——
/// 不能把 `handle_raw` 对通知产生的 id=null 响应写上 stdout（协议噪声）。
/// 解析失败按「要回帧」处理（handle_raw 会回 -32700 parse error）。
fn is_notification(line: &str) -> bool {
    match serde_json::from_str::<Value>(line) {
        Ok(v) => v.is_object() && v.get("id").is_none(),
        Err(_) => false,
    }
}

/// `nemesisbot mcp-serve`：stdio 上跑 MCP server 直到 stdin EOF。
/// stdout 只承载协议帧；日志/装配横幅一律 stderr（ACP 同纪律）。
pub async fn run_server(home: std::path::PathBuf) -> Result<(), String> {
    // 会话日志平化迁移（SAN-01）与 gateway / acp 同源（幂等 best-effort）
    // ——sessions_list 扫 session_logs，旧嵌套目录历史先平化再服务。
    nemesis_agent::chat_log::migrate_nested_session_logs();

    let asm = Arc::new(assemble(&home).await?);
    eprintln!(
        "mcp-serve: workspace={} security_pipeline={} (same-source K1 assembly)",
        asm.workspace.display(),
        asm.security_active
    );

    // 急停跟随：gateway 急停 → 本进程共享 EstopState 镜像（轮询
    // /api/internal，gateway 不在跑时安静等待重新发现；幂等，重复调用
    // 不重复 spawn）。没有这一步，「MCP 出口不是安全旁路」对 estop 一项不成立。
    crate::estop_follower::ensure_spawned(home.clone());

    let mut server = McpServer::new(SERVER_NAME, crate::common::format_version());
    for def in tool_definitions() {
        let Some(handler) = make_handler(&def.name, &asm) else {
            return Err(format!("no handler for tool {}", def.name));
        };
        server
            .register_tool(def, handler)
            .map_err(|e| format!("register tool failed: {e}"))?;
    }

    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    serve_frames(stdin, stdout, Arc::new(server), MAX_FRAME_BYTES).await
}

/// stdio 成帧循环：带字节闸的行读取（[`LineReader`]——acp 同源成帧纪律，
/// BUG-20261029-160 家族）→ 通知不回帧 → [`McpServer::handle_raw`] →
/// 逐帧写回。超限帧回 -32700 继续服务（绝不无限物化）；非 UTF-8 帧
/// lossy 收敛为 -32700，一行坏字节不再终止整个 server。生产入口
/// [`run_server`]；`frame_cap` 是测试 seam（小 cap 直接测超限路径——acp
/// `serve_with_frame_cap` 同款）。
async fn serve_frames<R, W>(
    reader: R,
    mut writer: W,
    server: Arc<McpServer>,
    frame_cap: usize,
) -> Result<(), String>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut frames = LineReader::new(reader, frame_cap);
    while let Some((oversized, line)) = frames.next_line().await? {
        if oversized {
            // 成帧字节闸：超限帧回 -32700（id 未知 → null）并继续服务。
            let err = JSONRPCError::new(
                JSONRPCError::PARSE_ERROR,
                "Parse error: frame exceeds size limit",
            );
            let resp = JSONRPCResponse::error(Value::Null, err);
            let Ok(frame) = serde_json::to_string(&resp) else {
                continue;
            };
            if write_frame(&mut writer, &frame).await.is_err() {
                break; // stdout 断开 = 客户端退出：安静收尾。
            }
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        let notification = is_notification(&line);
        let resp = server.handle_raw(&line).await;
        if notification {
            continue;
        }
        // stdout 断开 = 客户端退出：安静收尾。
        if write_frame(&mut writer, &resp).await.is_err() {
            break;
        }
    }
    Ok(())
}

/// 写一行协议帧（追加换行）+ flush。
async fn write_frame<W: tokio::io::AsyncWrite + Unpin>(
    writer: &mut W,
    line: &str,
) -> std::io::Result<()> {
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

#[cfg(test)]
mod tests;
