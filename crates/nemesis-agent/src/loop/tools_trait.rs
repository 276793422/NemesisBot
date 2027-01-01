//! Tool trait 与 FileChange(Kind)、工具注册/移除/枚举、MCP reload/refresh/snapshot 族、校验统计与重试预算。
//!
//! 自 `loop.rs` 物理搬迁；语义零变化。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

/// A previewable file change, used by the checkpoint (edit safety net) to
/// snapshot a file's pre-edit state so a `/rewind` can restore it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FileChange {
    /// Path the tool will modify (as given in args; resolved against workspace
    /// root at snapshot/restore time).
    pub path: String,
    /// Kind of change — determines how a rewind restores it.
    pub kind: FileChangeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FileChangeKind {
    /// File did not exist before the edit; rewind deletes it.
    Create,
    /// File existed and is being modified; rewind restores old content.
    Modify,
    /// File existed and is being deleted; rewind restores old content.
    Delete,
}

/// MCP 工具快照条目（`refresh_mcp_snapshot` 产出）。
///
/// 消费方：connectors 运营面（独占接管 name 供给闸/隐藏表比对，
/// parameters 供镜像 op 的 args_schema 预检与 connector_find 展示；
/// Dashboard 镜像行）。**模型面 mcp_list 不消费**——dispatch 拦截 +
/// registry 真值过滤渲染（BUG-20261118-095；渲染复用本类型作 DTO）。
/// 快照在 MCP 注册/reload 时整表重建。
#[derive(Debug, Clone)]
pub struct McpToolSnapshotEntry {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
    /// server 自述只读提示（透传；None = 未声明）。
    pub read_only_hint: Option<bool>,
    /// server 自述破坏性提示（透传；None = 未声明）。
    pub destructive_hint: Option<bool>,
}

/// Trait for tools that can be executed by the agent loop.
#[async_trait]
pub trait Tool: Send + Sync {
    /// Execute the tool with the given arguments, returning a string result.
    async fn execute(&self, args: &str, context: &RequestContext) -> Result<String, String>;

    /// Set the execution context (channel + chat_id) for context-aware tools.
    ///
    /// This is called before each LLM iteration to inject the current channel
    /// and chat_id into tools that need them for routing (e.g., message, spawn,
    /// cluster_rpc). The default implementation is a no-op; tools that need
    /// context should override this method.
    fn set_context(&self, _channel: &str, _chat_id: &str) {}

    /// (devtool-upgrade): notify the tool of the invocation's
    /// sub-agent nesting depth (0 = top-level agent, N = N levels deep).
    /// Called by `handle_tool_call_at_depth` right before execute, same
    /// injection pattern as `set_context`. Default no-op; depth-aware tools
    /// (spawn — `agents.subagent.max_depth` enforcement) override.
    fn set_invocation_depth(&self, _depth: usize) {}

    /// Return a human-readable description of this tool for the LLM.
    /// Mirrors Go's Tool.Description() string.
    fn description(&self) -> String {
        String::new()
    }

    /// Return the JSON schema for this tool's parameters.
    /// Mirrors Go's Tool.Parameters() map[string]interface{}.
    /// Should return a serde_json::Value representing an OpenAI-compatible
    /// JSON Schema object (e.g., {"type": "object", "properties": {...}}).
    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    /// MCP annotations 透传（治理补全）：server 自述只读
    /// 提示。缺省 None（内置工具不声明语义——它们有自己的 op 分档）。
    fn read_only_hint(&self) -> Option<bool> {
        None
    }

    /// MCP annotations 透传：server 自述破坏性提示。缺省 None。
    fn destructive_hint(&self) -> Option<bool> {
        None
    }

    /// Preview the file change this call would make, for checkpointing (the edit
    /// safety net). Synchronous — parse `args` (the same JSON string passed to
    /// `execute`) to determine the target path and change kind only; the
    /// checkpoint store reads the file's current content separately (async).
    /// Returns `None` for read-only tools or non-file tools (default), so only
    /// writer tools opt in. Never panic on malformed args — return `None`.
    fn preview(&self, _args: &str) -> Option<FileChange> {
        None
    }

    /// checkpoint 预检多点版——默认与 [`Tool::preview`]
    /// 等价（单文件）；multiedit 覆盖为逐文件清单，让检查点安全网在一次
    /// dispatch 内快照全部待改文件。调用点（瀑布）只消费本方法。
    fn preview_all(&self, args: &str) -> Vec<FileChange> {
        self.preview(args).into_iter().collect()
    }

    /// (sixth batch): whether this tool is a pure read with no side effects
    /// (filesystem read, list, search, web fetch — safe to run concurrently
    /// with other read-only calls in the same tool batch). Default `false`
    /// — FAIL-CLOSED: a tool that has not declared itself read-only never
    /// joins the parallel pool, so a latent writer can't slip in. Writer
    /// tools and `exec` (even `cat`) stay `false`.
    fn is_read_only(&self) -> bool {
        false
    }

    /// (devtool-upgrade): whether this tool may join the
    /// parallel pre-execution pool. Default = [`Self::is_read_only`] —
    /// pure reads stay the only automatic joiners. Override to `true` only
    /// for tools whose concurrent execution is safe by construction: the
    /// spawn tool opts in because (a) every pool dispatch injects the
    /// instance's sub-agent depth via `handle_tool_call_at_depth` (no-op
    /// for tools that don't override `set_invocation_depth`), (b) 's own
    /// semaphore caps real concurrent sub-agents (`agents.subagent.
    /// max_concurrent`) on top of the pool's 4-permit limiter, (c) the
    /// full dispatch waterfall (estop/hidden/Plan/security/hooks) still
    /// runs inside each `handle_tool_call_at_depth` call, and (d) detached
    /// sub-agents own isolated instances/sessions — no shared mutable
    /// state with sibling spawns. Writers must NOT opt in: a `false` here
    /// keeps the whole batch serial (fail-closed, same as).
    fn is_parallel_safe(&self) -> bool {
        self.is_read_only()
    }

    /// vault（计划）：声明本工具参数中承载凭据**别名**
    /// 的槽位（顶层字段名，如 `"credential"`）。声明了槽位的工具，其参数
    /// 里这些字段的 `vault:<alias>` 引用会在 dispatch 最内层、execute 前
    /// 一刻被改写为真值（见 loop/credential_injection 模块）——工具执行的
    /// 是真值，全部日志/历史/预览表面只见别名。默认无槽位（机制零侵入）；
    /// 业务知识（哪个字段是凭据）只住在工具自己的声明里。
    fn credential_arg_keys(&self) -> &[&str] {
        &[]
    }

    /// vault（计划）：声明本工具归属的量化风险限制
    /// 类别（与 `security.limits` 配置键对应；空 = 不参与限额）。机制不
    /// 认识业务名词——类别语义（"exec"、"mass_message"…）由工具声明、
    /// 由配置绑定，本 crate 只提供滑动窗口计数与超限升级。
    fn limit_categories(&self) -> &[&str] {
        &[]
    }

    /// WASM 插件 min-tier（插件体系复查 #2）：声明本工具的最低
    /// 调用档（"mini"/"normal"/"big"；None = 无档位声明）。声明了档位的
    /// 工具在供给面绕过 tier 白名单（mini/normal 白名单本就不含 `plugin.*`
    /// 名，逐名收录不可扩展）、按档位秩比较供给/分发（active ≥ min 才
    /// 供给可调）——双闸同 hidden_tools 模型。内置工具默认 None（走
    /// `tier_allowed_tools` 白名单，行为不变）。
    fn min_tier(&self) -> Option<&str> {
        None
    }

    /// connector 动态工具的操作投影（行动代理）：dispatch
    /// 嗅探本方法的返回值，把 op_type slug / 强审批文案 / 回执上下文写进
    /// invocation metadata（`override_op_type` / `override_force_approval` /
    /// `connector_receipt_ctx`），管线层读键裁决——静态表无法感知动态 op 的
    /// per-op 风险，投影是管线与工具之间的唯一桥。默认 None（机制零侵入，
    /// 内置工具不投影）。
    fn operation_override(&self, _args: &str) -> Option<OperationOverride> {
        None
    }
}

/// [`Tool::operation_override`] 的投影载荷。
#[derive(Debug, Clone)]
pub struct OperationOverride {
    /// op_type Display slug（如 `"process_exec"`；管线经
    /// `operation_type_from_slug` 逆解析，未知 slug 忽略 = 静态表/fail-closed
    /// 旧行为）。
    pub op_type: String,
    /// 非空 = ABAC 强制人工审批（跳过「总是允许」规则表；connector op
    /// `confirm = "required"` 声明的强授权卡语义）。
    pub force_approval: Option<String>,
    /// 被拒绝（审批拒绝/策略拒绝）时 dispatch 代写 denied_approval 凭条的
    /// 上下文 JSON（workspace/connector/op/risk/class/args_digest）。
    pub receipt_ctx: Option<String>,
}

impl AgentLoop {
    /// Register a tool with the agent loop (standalone mode).
    pub fn register_tool(&mut self, name: String, tool: Box<dyn Tool>) {
        debug!("[AgentLoop] Registered tool: {}", name);
        self.tools.write().insert(name, Arc::from(tool));
    }

    /// Register a tool across all agents in the registry (bus mode).
    /// Mirrors Go's `AgentLoop.RegisterTool()`.
    pub fn register_tool_shared(&mut self, name: String, tool: Box<dyn Tool>) {
        debug!("[AgentLoop] Registered shared tool: {}", name);
        self.tools.write().insert(name, Arc::from(tool));
    }

    /// (devtool-upgrade)：注册 MCP 工具——同名不再静默覆盖。
    /// 旧路径直接 HashMap insert：sanitize 撞名的两个工具（同 server 内
    /// `search-file`/`search_file`，或两 server 名 sanitize 后相同）后者
    /// 无声顶掉前者，无任何痕迹。已存在时 warn 并依序改注册为
    /// `{name}_2`、`{name}_3`…——build_tool_defs 用注册键做 LLM 可见名，
    /// 改名后两个工具都诚实可见、可被调用（bridge 内部原始名只用于
    /// description/parameters，不受影响）。
    pub(crate) fn register_mcp_tool(
        &self,
        tool: Box<dyn nemesis_mcp::adapter::Tool>,
        server_name: &str,
    ) -> (String, Arc<dyn Tool>) {
        // server_name 只在 security feature 块消费；无该 feature
        // 编译路径（如作为未启用 security 的依赖被构建）诚实静默。
        #[cfg(not(feature = "security"))]
        let _ = server_name;
        let base = tool.definition().name.clone();
        let mut tools = self.tools.write();
        let name = if tools.contains_key(&base) {
            let mut n = 2;
            while tools.contains_key(&format!("{base}_{n}")) {
                n += 1;
            }
            let renamed = format!("{base}_{n}");
            warn!(
                "[AgentLoop] MCP tool name collision: '{}' already registered; \
                 duplicate registered as '{renamed}'",
                base
            );
            renamed
        } else {
            base
        };
        // 盲点修复配套：MCP 动态工具注册期声明操作类型（进程级 declare
        // 表，管线 lookup-first）。基线恒取 FileRead（LOW）——annotations
        // 已透传（definition.annotations → read_only/destructive_hint），
        // 但那是 connector 镜像基线（mirror_baseline）与 Dashboard 展示面的
        // 消费维度；8 层 declare 面按 hints 精确分档是独立后续项（治理补全
        // 计划明示不做，见 connector治理补全批次）。
        // 声明后全管线照跑（注入检测/凭据扫描/DLP/审计链），默认配置下不
        // 产生新审批摩擦。
        #[cfg(feature = "security")]
        nemesis_security::types::declare_tool_operation(
            &name,
            nemesis_security::types::OperationType::FileRead,
        );
        // （实例级权限）配套声明资源实例身份 `mcp:<server>`——ABAC 规则
        // 的 `resource` 约束按此匹配。用改名后的最终注册名声明（撞名改名后
        // 仍归属原 server）。server 名空（理论不达：manager 拒空名）跳过，
        // 资源身份缺席 = 实例规则不命中（诚实降级）。
        #[cfg(feature = "security")]
        if !server_name.is_empty() {
            nemesis_security::types::declare_tool_resource(&name, &format!("mcp:{server_name}"));
        }
        let arc: Arc<dyn Tool> =
            Arc::from(Box::new(crate::mcp_bridge::McpToolBridge::new(tool)) as Box<dyn Tool>);
        tools.insert(name.clone(), Arc::clone(&arc));
        // 返回（最终注册名, Arc）：BUG-20261217-019 热重载同步钩子把新增
        // 工具投影给下游第二注册表（workflow 桥）时需要同一 Arc 实例。
        (name, arc)
    }

    // [ClusterService-Full] 完整方案预留：动态移除工具
    // 当前未启用，原因：避免影响 LLM 提示词缓存命中率
    // 启用条件：当 LLM 提供商支持按工具分组缓存或工具定义独立缓存时
    /// Remove a tool by name from the registry.
    /// Returns true if the tool was found and removed.
    pub fn remove_tool_shared(&mut self, name: &str) -> bool {
        if self.tools.write().remove(name).is_some() {
            // 配套：注销时同步撤销操作类型声明（重注册 = 重声明，不残留旧档）。
            #[cfg(feature = "security")]
            nemesis_security::types::undeclare_tool_operation(name);
            // （实例级权限）配套：对称撤销资源实例声明。
            #[cfg(feature = "security")]
            nemesis_security::types::undeclare_tool_resource(name);
            debug!("[AgentLoop] Removed shared tool: {}", name);
            true
        } else {
            debug!("[AgentLoop] Tool '{}' not found, nothing to remove", name);
            false
        }
    }

    /// （WASM 插件框架）：注册插件工具桥（gateway 装配期 + 热装回调共用；
    /// `&self` + 内部写锁，与 [`Self::register_mcp_tool`] 同模式）。撞名时
    /// 诚实改名 `_2/_3…`（返回实际注册名）。操作类型声明由调用方按 guest
    /// `operation_type` 声明（[`Self::register_mcp_tool`] 的 FileRead 基线
    /// 不适用——插件有精确声明）。
    pub fn register_plugin_tool(&self, name: String, tool: Arc<dyn Tool>) -> String {
        let mut tools = self.tools.write();
        let name = if tools.contains_key(&name) {
            let mut n = 2;
            while tools.contains_key(&format!("{name}_{n}")) {
                n += 1;
            }
            let renamed = format!("{name}_{n}");
            warn!(
                "[AgentLoop] plugin tool name collision: '{}' already registered; \
                 duplicate registered as '{renamed}'",
                name
            );
            renamed
        } else {
            name
        };
        debug!("[AgentLoop] Registered plugin tool: {}", name);
        tools.insert(name.clone(), tool);
        name
    }

    /// 注销插件工具（热卸载/禁用回调；返回是否确实在册）。
    pub fn remove_plugin_tool(&self, name: &str) -> bool {
        if self.tools.write().remove(name).is_some() {
            debug!("[AgentLoop] Removed plugin tool: {}", name);
            true
        } else {
            debug!("[AgentLoop] Plugin tool '{}' not in registry", name);
            false
        }
    }

    /// 热重载对账移除臂（BUG-20261217-019）：摘除某 server 名下全部 MCP
    /// 工具（前缀 `mcp_{sanitize(name)}_`，与 find_new_servers/刷新快照
    /// 同源推导），并同步撤销操作类型 + 资源实例声明（remove_tool_shared
    /// 的 `&self` 内部写锁镜像——check_mcp_reload 以 `&self` 运行）。
    /// 返回摘除数。最后一个 Arc 落地即触发 McpToolBridge → Client →
    /// StdioTransport::Drop start_kill——被删 server 的孤儿子进程随之
    /// 终结（工具滞留注册表的另一半：进程滞留）。
    /// 注意：sanitize 撞名的两 server 共享前缀（既有诚实边界，加载面
    /// warn），按名摘除可能波及同前缀他 server——与既有挂载语义一致。
    /// 返回实际摘除的注册名（BUG-20261217-019 热重载同步钩子的 removed
    /// 投影数据源）。
    pub fn remove_mcp_tools_for_server(&self, server_name: &str) -> Vec<String> {
        let prefix = format!("mcp_{}_", nemesis_mcp::adapter::sanitize_name(server_name));
        let victims: Vec<String> = self
            .tools
            .read()
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        let mut tools = self.tools.write();
        let mut removed = Vec::new();
        for name in victims {
            if tools.remove(&name).is_some() {
                #[cfg(feature = "security")]
                {
                    nemesis_security::types::undeclare_tool_operation(&name);
                    nemesis_security::types::undeclare_tool_resource(&name);
                }
                removed.push(name);
            }
        }
        if !removed.is_empty() {
            info!(
                "[AgentLoop] MCP reload: removed {} tools of server '{}'",
                removed.len(),
                server_name
            );
        }
        removed
    }

    /// 某 server 名下在册 MCP 工具数（前缀推导与
    /// [`Self::remove_mcp_tools_for_server`] 同源）。B70 目录刷新失败臂的
    /// 可观测注记用：保留了几件在册工具。
    pub(crate) fn count_mcp_tools_for_server(&self, server_name: &str) -> usize {
        let prefix = format!("mcp_{}_", nemesis_mcp::adapter::sanitize_name(server_name));
        self.tools
            .read()
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .count()
    }

    /// 某 server 名下在册 MCP 工具的定义签名：在册注册工具的
    /// （名 / 描述 / 参数 schema / 只读提示 / 破坏性提示）五元组排序表。
    fn mcp_server_tool_signature(
        &self,
        server_name: &str,
    ) -> Vec<(String, String, String, Option<bool>, Option<bool>)> {
        let prefix = format!("mcp_{}_", nemesis_mcp::adapter::sanitize_name(server_name));
        let mut sig: Vec<_> = self
            .tools
            .read()
            .iter()
            .filter(|(name, _)| name.starts_with(&prefix))
            .map(|(name, tool)| {
                (
                    name.clone(),
                    tool.description(),
                    tool.parameters().to_string(),
                    tool.read_only_hint(),
                    tool.destructive_hint(),
                )
            })
            .collect();
        sig.sort();
        sig
    }

    /// B70 同连接刷新的「目录确有变化」判定：新发现目录与在册工具逐项
    /// 比定义（名 / 描述 / 参数 schema / 只读提示 / 破坏性提示），任一
    /// 不同才算变化。未变 = 调用方原样保留在册工具（不摘不挂、不惊动
    /// 下游同步钩子）——重连 / unknown-tool 类信号之后目录不变是常态。
    /// 比较口径两侧同源：在册侧经 McpToolBridge 读 adapter 定义，新侧
    /// 直读 adapter 定义（提示位取 annotations 同字段）。
    fn mcp_catalog_changed(
        &self,
        server_name: &str,
        fresh: &[Box<dyn nemesis_mcp::adapter::Tool>],
    ) -> bool {
        let mut fresh_sig: Vec<(String, String, String, Option<bool>, Option<bool>)> = fresh
            .iter()
            .map(|tool| {
                let def = tool.definition();
                let hints = def.annotations.as_ref();
                (
                    def.name.clone(),
                    def.description.clone(),
                    def.parameters.to_string(),
                    hints.and_then(|a| a.read_only_hint),
                    hints.and_then(|a| a.destructive_hint),
                )
            })
            .collect();
        fresh_sig.sort();
        fresh_sig != self.mcp_server_tool_signature(server_name)
    }

    /// 工具接管层：按名摘出注册工具（Arc 所有权转移）——
    /// 接管 wrapper 双态持有内置实例的前提（注册后 `Box` 已 `Arc::from`，
    /// 唯一取回路径）。摘除后注册表短暂缺席，调用方须紧随 wrapper 注册
    ///（[`Self::register_plugin_tool`] 同名回插）。非在册名返回 None。
    pub fn take_tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.write().remove(name)
    }

    /// Return the number of registered tools.
    pub fn tool_count(&self) -> usize {
        self.tools.read().len()
    }

    /// Return the names of all registered tools (sorted deterministically —
    /// HashMap 迭代序是实现细节，消费方含用户可见 join 输出，见
    /// BUG-20261117-052）。
    pub fn tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tools.read().keys().cloned().collect();
        names.sort();
        names
    }

    /// 按名取注册工具的 `parameters()` JSON。项目 loop
    /// 工厂测试用它对两 loop 的共有工具逐同名比对 schema 字节一致（prompt
    /// cache 契约——同名工具 schema 漂移会让切会话组的请求缓存全失效）。
    /// None = 未注册。
    pub fn tool_parameters(&self, name: &str) -> Option<serde_json::Value> {
        self.tools.read().get(name).map(|t| t.parameters())
    }

    /// 注入 per-agent 浏览器 profile（须在
    /// `enable_mcp_reload` 之前——装配期随 manager 转 MCP spawn 链）。
    /// None = env 回落语义（主/项目 loop 恒 None）。
    pub fn set_browser_profile(&mut self, profile: Option<String>) {
        self.browser_profile = profile;
    }

    /// 当前生效的 per-agent 浏览器 profile（工厂测试与可观测面）。
    pub fn browser_profile(&self) -> Option<&str> {
        self.browser_profile.as_deref()
    }

    /// Enable automatic MCP tool reload via per-round config change detection
    /// (config.json mtime trigger + re-parse each round; no snapshot table).
    ///
    /// Creates an `McpManager` for the given config path, discovers tools from
    /// all currently configured servers, and registers them. On each LLM round,
    /// the manager checks if the config file changed and loads new servers.
    pub fn enable_mcp_reload(&mut self, config_path: std::path::PathBuf) {
        self.enable_mcp_reload_with_image_root(config_path, None);
    }

    /// `enable_mcp_reload` 的产物根显式形态（BUG-20261217-035）：统一注册
    /// 面传主 workspace（bot 域产物根），MCP 回图不落边界根（项目 loop
    /// 边界根 = 用户项目目录）。None = 边界根回落旧行为（测试时序零回归）。
    pub fn enable_mcp_reload_with_image_root(
        &mut self,
        config_path: std::path::PathBuf,
        image_root: Option<std::path::PathBuf>,
    ) {
        self.enable_mcp_reload_with_question_slot(config_path, image_root, None);
    }

    /// `enable_mcp_reload_with_image_root` 的问题面显式形态（B68/B63）：
    /// `question_slot` 在场才给 manager 装 elicitation 宿主回调（MCP
    /// server→client 的 `elicitation/create` 与任务 `input_required` 落
    /// Dashboard 问题卡）；None（headless / exec_worker / ACP / 集群
    /// worker——问题面判定在调用方）= 经典实时面回落传输默认处置 -32601、
    /// 任务 input_required 无人应答按预算收口。任务日志根随产物根走
    /// （`<root>/logs/mcp_tasks`，与回图 sink 同批「数据归属主 workspace」
    /// 裁决）；产物根缺席 = None = 任务句柄不落盘（CLI/测试形态）。
    pub fn enable_mcp_reload_with_question_slot(
        &mut self,
        config_path: std::path::PathBuf,
        image_root: Option<std::path::PathBuf>,
        question_slot: Option<crate::loop_tools::QuestionBrokerSlot>,
    ) {
        let mut mgr = nemesis_mcp::manager::McpManager::new(config_path);
        // per-agent 浏览器 profile 随 manager 走——
        // 启动全量挂载与后续热重载补挂都经 mgr.discover_tools 单点消费
        // （注入与否的 opt-in 闸在 transport 侧按 server 配置执行）。
        mgr.set_browser_profile(self.browser_profile.clone());
        // MCP 图像落盘槽（Phase 5 F1）：把 MCP server 返回的 image content
        // 落 `{root}/temp/mcp/`（内容寻址命名），文本注记
        // `[Image saved: <path>]` 由 McpToolBridge 解析推图槽。
        // （BUG-20261217-035）root = 显式产物根优先，回落边界根；双缺席
        // （standalone/测试构造时序）= None = 旧占位行为（零回归）。
        // 项目 loop 边界根是用户项目目录——bot 域产物落进去 = 污染真实
        // 工作树（与 bot_artifacts_root 裁决同源：screen_capture/
        // desktop_automation/web_fetch spill 同批先例）。set_working_dir
        // 不受此影响：MCP server cwd 锚边界根是用户域语义，正确。
        mgr.set_image_sink(mcp_image_sink_for_root(resolve_mcp_image_root(
            image_root.as_deref(),
            self.workspace_boundary
                .read()
                .as_ref()
                .map(|b| b.root.as_path()),
        )));
        // BUG-20261123-037：stdio MCP server 子进程 cwd 锚 workspace 根——
        // gateway 部署形态 cwd 不可预测（终端=启动目录 / 托盘自启=system32 /
        // 任务计划=system32），用户配置的相对路径命令（`python ./server.py`）
        // 随部署形态漂移。与 set_browser_profile 同一时序约定（discover_tools
        // 之前注入）；边界缺席（standalone/测试构造时序）= None = 旧行为。
        mgr.set_working_dir(
            self.workspace_boundary
                .read()
                .as_ref()
                .map(|b| b.root.clone()),
        );
        // B68/B63：elicitation 宿主回调 + 任务日志根（均须在 discover_tools
        // 之前注入——能力声明只在握手时决定，时序同 set_browser_profile
        // 家族约定）。
        if let Some(slot) = question_slot {
            mgr.set_elicitation_handler(Some(std::sync::Arc::new(
                crate::mcp_elicitation::QuestionCardElicitationHandler::new(slot),
            )));
        }
        mgr.set_task_journal_root(
            image_root
                .as_ref()
                .map(|r| r.join("logs").join("mcp_tasks")),
        );
        if mgr.is_enabled() {
            for server in mgr.list_servers().to_vec() {
                let server_name = server.name.clone();
                match tokio::task::block_in_place(|| {
                    tokio::runtime::Handle::current().block_on(mgr.discover_tools(&server))
                }) {
                    Ok(tools) => {
                        let count = tools.len();
                        for tool in tools {
                            self.register_mcp_tool(tool, &server_name);
                        }
                        // BUG-20261217-019：启动挂载同样登记指纹（对账
                        // 单一真相源；失败臂不 ack——后续重载按判新重试）。
                        mgr.ack_server(&server_name);
                        info!(
                            "[AgentLoop] MCP: registered {} tools from '{}'",
                            count, server_name
                        );
                    }
                    Err(e) => {
                        warn!(
                            "[AgentLoop] MCP: server '{}' discovery failed: {}",
                            server_name, e
                        );
                    }
                }
            }
            self.mcp_manager = Some(std::sync::Mutex::new(mgr));
            info!(
                "[AgentLoop] MCP dynamic reload enabled (config mtime trigger, per-round re-parse)"
            );
        } else {
            // Store manager even when disabled so we can detect future enable via config change
            self.mcp_manager = Some(std::sync::Mutex::new(mgr));
            info!("[AgentLoop] MCP config disabled; reload watcher active for future changes");
        }
        self.refresh_mcp_snapshot();
    }

    /// MCP 热重载同步钩子注册（BUG-20261217-019 第二腿）。gateway 在
    /// workflow 工具桥接后调用：`removed` = 本轮对账摘除的注册名（下游
    /// 注册表同步 unregister）；`added` = （新增/替换 server）本轮重挂载
    /// 的（最终注册名, Arc）对（下游注册表同步 register，DashMap 同名
    /// 覆盖语义即替换）。启动全量挂载发生在钩子注册之前（workflow 桥
    /// 本身就是启动快照），不经钩子。
    pub fn set_mcp_sync_hook(
        &self,
        hook: std::sync::Arc<
            dyn Fn(Vec<String>, Vec<(String, std::sync::Arc<dyn Tool>)>) + Send + Sync,
        >,
    ) {
        *self.mcp_sync_hook.lock() = Some(hook);
    }

    /// Check MCP config for changes and register tools from new servers.
    /// Uses interior mutability since the run loop borrows `&self`.
    pub(crate) fn check_mcp_reload(&self) {
        let mgr = match self.mcp_manager.as_ref() {
            Some(m) => m,
            None => return,
        };

        // 热重载收编登记：本处是 manager 重建 + 工具注册副作用
        // （重语义），非纯数据加载——保留独立实现并登记（同 tier 注记）。
        let changed = {
            match mgr.lock() {
                Ok(mut m) => m.check_config_changed(),
                Err(_) => return,
            }
        };

        // B70：运行期目录变更旗标（与 config 变更无关的三触发——server
        // 重连成功 / notifications/tools/list_changed / unknown-tool 错误）。
        // 与 config 变更任一命中即进对账；swap false = 一次性消费。
        let runtime_stale: Vec<String> = {
            match mgr.lock() {
                Ok(m) => m.take_runtime_stale_servers(),
                Err(_) => return,
            }
        };

        if !changed && runtime_stale.is_empty() {
            return;
        }

        // 移除/替换对账（BUG-20261217-019）：旧实现重载只收编新增——被删
        // server 的工具永久滞留注册表（供给+孤儿 client 子进程照常存活），
        // 同名替换的新定义也永不生效。ghost（ack 在册但配置已删）摘除 +
        // 清 ack；changed（同名指纹漂移）摘除 + 清 ack 后由下方
        // find_new_servers 判新重挂载（新定义同轮生效）。锁序保持
        // mgr → tools（remove 调用期间不持 mgr 锁）。
        let mut removed_names: Vec<String> = Vec::new();
        // BUG-20261228-083：总开关裁决住在对账内核（stale_servers /
        // find_new_servers）——关闭态全部已挂载 server 成 ghost、无新可挂；
        // 本函数只补可观测注记（开关翻转是用户动作，摘除/跳过必须可见）。
        let ((ghosts, changed_servers), enabled) = {
            match mgr.lock() {
                Ok(m) => (m.stale_servers(), m.is_enabled()),
                Err(_) => return,
            }
        };
        // B70：运行期 stale 与 config 对账（ghost/changed）合并去重——同名
        // 同轮双命中只走一次摘除链（unack 幂等，但重复 warn 是噪声）。
        let mut stale_targets: Vec<String> = ghosts
            .iter()
            .chain(changed_servers.iter())
            .chain(runtime_stale.iter())
            .cloned()
            .collect();
        stale_targets.sort();
        stale_targets.dedup();
        if !runtime_stale.is_empty() {
            info!(
                "[AgentLoop] MCP reconcile: runtime tool-catalog change reported for {:?}; refreshing",
                runtime_stale
            );
        }
        // B70 活性修正 + 同连接刷新：配置未变、仅运行期目录信号命中的
        // server 在**在册连接**上原地重拉目录（manager refresh_tools）——
        // 不新建连接、不重启 server 进程（有状态 server 每次目录变更丢会
        // 态、独占资源型 server 新旧并存时新连接必败、启动即发 list_changed
        // 的 server 每轮重启，三个面都由此规避；连接已死由 client 自身恢复
        // 臂重连重握手）。重拉成功**且目录确有变化**才换装（摘旧 + 清 ack，
        // 新工具暂存给下方挂载循环，不二次连接）；目录未变 = 原样保留
        // （不摘不挂、不惊动下游同步钩子——重连 / unknown-tool 类信号之后
        // 目录不变是常态）。重拉失败保留在册工具与 ack，等下一次运行期
        // 信号（重连 / 再通知 / unknown-tool）或 config 变更——不自行重试，
        // 不每轮吃请求超时。ghost/changed（配置变更）维持基线先摘后挂；
        // 同轮双命中归配置路径。
        let mut pre_discovered: std::collections::HashMap<
            String,
            Vec<Box<dyn nemesis_mcp::adapter::Tool>>,
        > = std::collections::HashMap::new();
        for name in &stale_targets {
            // 关闭态不刷新（关闭 = 全部已挂载成 ghost，无新可挂；非 ack
            // 的残留旗标同样不得到「发现即挂载」的旁路）。
            let refresh_only = enabled
                && runtime_stale.contains(name)
                && !ghosts.contains(name)
                && !changed_servers.contains(name);
            if refresh_only {
                let server = {
                    match mgr.lock() {
                        Ok(m) => m.list_servers().iter().find(|s| &s.name == name).cloned(),
                        Err(_) => return,
                    }
                };
                let Some(server) = server else {
                    // 配置里已无此 server 的残留置位：遗忘登记，不重挂。
                    match mgr.lock() {
                        Ok(m) => m.forget_runtime_stale_flag(name),
                        Err(_) => return,
                    }
                    continue;
                };
                let refreshed = {
                    match mgr.lock() {
                        Ok(m) => tokio::task::block_in_place(|| {
                            tokio::runtime::Handle::current().block_on(m.refresh_tools(&server))
                        }),
                        Err(_) => return,
                    }
                };
                match refreshed {
                    Ok(new_tools) if self.mcp_catalog_changed(name, &new_tools) => {
                        removed_names.extend(self.remove_mcp_tools_for_server(name));
                        match mgr.lock() {
                            Ok(mut m) => {
                                m.unack_server(name);
                            }
                            Err(_) => return,
                        }
                        pre_discovered.insert(name.clone(), new_tools);
                    }
                    Ok(_) => {
                        debug!(
                            "[AgentLoop] MCP reload: catalog of server '{}' unchanged after refresh; keeping {} mounted tool(s)",
                            name,
                            self.count_mcp_tools_for_server(name)
                        );
                    }
                    Err(e) => {
                        warn!(
                            "[AgentLoop] MCP reload: catalog refresh for server '{}' failed ({}); keeping {} mounted tool(s) until the next change signal",
                            name,
                            e,
                            self.count_mcp_tools_for_server(name)
                        );
                    }
                }
                continue;
            }
            let removed = self.remove_mcp_tools_for_server(name);
            if removed.is_empty() {
                warn!(
                    "[AgentLoop] MCP reload: server '{}' stale (config removed/changed) but no tools found under its prefix",
                    name
                );
            }
            removed_names.extend(removed);
            // release = 清 ack + 遗忘目录陈旧旗标登记 + 释放在册连接句柄
            // （旧 client 的残留置位不得落成下一轮「stale but no tools」；
            // 无适配器持有的连接不滞留）。
            match mgr.lock() {
                Ok(mut m) => {
                    m.release_server(name);
                }
                Err(_) => return,
            }
        }
        if !enabled {
            info!(
                "[AgentLoop] MCP reload: config disabled (config.mcp.json enabled=false) → unmounted {} tool(s); nothing mounted until re-enabled",
                removed_names.len()
            );
        }

        // Collect existing MCP server prefixes to detect what's new.
        // 先取 mgr（锁序 mgr → tools 与下方发现循环一致），配置 server
        // 名 + 工具键快照后交给纯函数 [`registered_server_prefixes`] 正推。
        let (configured_servers, tool_keys) = {
            let configured: Vec<String> = match mgr.lock() {
                Ok(m) => m.list_servers().iter().map(|s| s.name.clone()).collect(),
                Err(_) => return,
            };
            let keys: Vec<String> = self.tools.read().keys().cloned().collect();
            (configured, keys)
        };
        let registered = registered_server_prefixes(&configured_servers, &tool_keys);

        let new_servers: Vec<_> = {
            match mgr.lock() {
                Ok(m) => m
                    .find_new_servers(&registered)
                    .into_iter()
                    .cloned()
                    .collect(),
                Err(_) => return,
            }
        };

        let mut added: Vec<(String, Arc<dyn Tool>)> = Vec::new();
        for server in new_servers {
            let server_name = server.name.clone();
            // B70：同连接刷新且目录确有变化的 server 直接用暂存的新工具
            // （与在册工具同一连接，不二次连接）；其余（新增 / ghost /
            // changed）在此全新发现。
            let tools = match pre_discovered.remove(&server_name) {
                Some(tools) => Ok(tools),
                None => match mgr.lock() {
                    Ok(m) => tokio::task::block_in_place(|| {
                        tokio::runtime::Handle::current().block_on(m.discover_tools(&server))
                    }),
                    Err(_) => continue,
                },
            };

            match tools {
                Ok(tools) => {
                    let count = tools.len();
                    for tool in tools {
                        // BUG-20261217-019：（最终注册名, Arc）进同步钩子
                        // added 投影。
                        let (name, arc) = self.register_mcp_tool(tool, &server_name);
                        added.push((name, arc));
                    }
                    // BUG-20261217-019：登记挂载指纹（对账单一真相源；
                    // per-server 一次，成功臂才 ack）。
                    if let Ok(mut m) = mgr.lock() {
                        m.ack_server(&server_name);
                    }
                    info!(
                        "[AgentLoop] MCP reload: registered {} tools from '{}'",
                        count, server_name
                    );
                }
                Err(e) => {
                    warn!(
                        "[AgentLoop] MCP reload: server '{}' failed: {}",
                        server_name, e
                    );
                }
            }
        }
        // BUG-20261217-019 第二腿：下游第二注册表同步（workflow 桥）。
        // removed/added 均空 = 纯无变化重载，不触发。启动挂载不经此处
        // （钩子在启动挂载之后才由 gateway 注册）。
        if !removed_names.is_empty() || !added.is_empty() {
            let hook = self.mcp_sync_hook.lock().clone();
            if let Some(hook) = hook {
                hook(removed_names, added);
            }
        }
        self.refresh_mcp_snapshot();
    }

    /// Refresh the MCP tool snapshot from the tool registry.
    /// pub(crate)：回归锁直触发（乱序注册后断言 snapshot 有序，
    /// BUG-20261117-052）。
    pub(crate) fn refresh_mcp_snapshot(&self) {
        let mut snapshot: Vec<McpToolSnapshotEntry> = self
            .tools
            .read()
            .iter()
            .filter(|(name, _)| name.starts_with("mcp_"))
            .map(|(name, tool)| McpToolSnapshotEntry {
                name: name.clone(),
                description: tool.description(),
                parameters: tool.parameters(),
                read_only_hint: tool.read_only_hint(),
                destructive_hint: tool.destructive_hint(),
            })
            .collect();
        // 确定性顺序（BUG-20261117-052）：HashMap 迭代序是实现细节
        //（RandomState 跨进程不同 + MCP 热装 rehash 漂移），而快照按序
        // 投影给 connectors 运营面（清单 UI 不跳序）；模型侧 mcp_list
        // 自行对 registry 键排序（BUG-20261118-095 后不读快照）。
        // 与 list_dir / grep_recursive 的平台序排序纪律同族。
        snapshot.sort_by(|a, b| a.name.cmp(&b.name));
        *self.mcp_tool_snapshot.write() = snapshot;
    }

    /// Return a shared reference to the MCP tool snapshot.
    /// 运营面投影 getter：connectors Dashboard / connector_tools 消费
    /// （模型侧 mcp_list 不读快照——BUG-20261118-095 后走 registry
    /// 真值 + 可见性过滤，快照仅运营视图）。
    pub fn mcp_tool_snapshot(&self) -> Arc<parking_lot::RwLock<Vec<McpToolSnapshotEntry>>> {
        self.mcp_tool_snapshot.clone()
    }

    /// P2B（根修配套）：工具参数校验结果落账（DataStore
    /// 天×模型 upsert，`models.health` 数据源——worker 端 validation_budget
    /// 失败沉淀为可观测的长期趋势，供 tier 校准决策）。无 data_store 静默
    /// 跳过；写失败只 warn——审计是增值动作，不反压轮次。
    /// BUG-20261208-074：按本轮实效模型归账，避免 detached 模型覆盖记到主模型。
    pub(crate) fn record_tool_validation_stats(&self, model: &str, failed: bool) {
        if let Some(ref ds) = self.data_store
            && let Err(e) = ds.record_tool_validation(model, failed)
        {
            tracing::warn!("[AgentLoop] record_tool_validation failed: {e}");
        }
    }

    /// 工具使用率落账（`tools.list` 的 `usage_count` 面数据源——工作流
    /// 工具选择器按使用率排序）。调用方只在**真实执行**后调用
    /// （`checks_capture::classify_result` None 臂 = 拒绝，不入账）。
    /// 无 data_store 静默跳过；写失败只 warn——账本是增值动作，不反压轮次
    /// （与 [`Self::record_tool_validation_stats`] 同纪律）。
    pub(crate) fn record_tool_usage_stats(&self, tool: &str) {
        if let Some(ref ds) = self.data_store
            && let Err(e) = ds.record_tool_usage(tool)
        {
            tracing::warn!("[AgentLoop] record_tool_usage failed: {e}");
        }
    }

    /// （引入）：turn 收尾守卫事件落账
    /// （`guard_event_stats` 天×模型 upsert，`models.health` 按「原地打转」
    /// 口径消费——tier 校准建议的数据面）。0 事件不写行；无 data_store
    /// 静默跳过；写失败只 warn——审计是增值动作，不反压轮次。
    /// BUG-20261208-074：按本轮实效模型归账，避免 detached 模型覆盖记到主模型。
    pub(crate) fn record_guard_events_stats(&self, model: &str, events: u32) {
        if events == 0 {
            return;
        }
        if let Some(ref ds) = self.data_store
            && let Err(e) = ds.record_guard_events(model, events)
        {
            tracing::warn!("[AgentLoop] record_guard_events failed: {e}");
        }
    }

    /// check a tool call's arguments against the registered tool's
    /// schema. Returns Valid / Fixed / Invalid. Unknown tools return Valid so
    /// the existing unknown-tool path in `handle_tool_call` reports them
    /// (class C, not a schema failure).
    ///
    /// 循环策略槽（WASM 样板工程）：校验裁决先过
    /// [`crate::r#loop::policy::ValidationPolicy`]——`Builtin` 裁决走下方
    /// 内置 schema 校验 + autofix；`Valid`/`Fixed`/`Reject` 由宿主映射为
    /// 同形态 `Outcome`（Reject 按 schema violation 类计，计 failure 预算）。
    /// 串行（tool_batch）与并行（tool_defs 预计算）两路共用本入口。
    pub(crate) async fn check_tool_args(
        &self,
        tool_call: &ToolCallInfo,
    ) -> crate::args_validator::Outcome {
        use crate::r#loop::policy::ValidationVerdict;
        let schema_opt = self
            .tools
            .read()
            .get(&tool_call.name)
            .map(|t| t.parameters());
        let input = crate::r#loop::policy::ValidationInput {
            tool: tool_call.name.clone(),
            schema: schema_opt.clone(),
            args_json: tool_call.arguments.clone(),
        };
        let slot = self.validation_policy.read().clone();
        match slot.validate(&input).await {
            ValidationVerdict::Valid => crate::args_validator::Outcome::Valid,
            ValidationVerdict::Fixed(fixed) => crate::args_validator::Outcome::Fixed(fixed),
            ValidationVerdict::Reject { message } => crate::args_validator::Outcome::Invalid {
                message,
                class: "B",
            },
            ValidationVerdict::Builtin => match schema_opt {
                Some(schema) => crate::args_validator::check(&schema, &tool_call.arguments),
                None => crate::args_validator::Outcome::Valid,
            },
        }
    }

    /// per-request consecutive-validation-failure budget, tier-aware.
    /// Mini models get 3, Normal/Big 2（P2C：Big 1→2，并行工具批首个坏调用
    /// 即烧光 budget=1，模型没机会自纠；见 capability.rs 注释）.
    pub(crate) fn validation_retry_budget(&self) -> u32 {
        (*self.tier.read()).validation_retry_budget()
    }
}

// ---------------------------------------------------------------------------
// 自由函数归位（c 自 loop.rs 根搬迁；仅增 pub(crate) 可见性标注）
// ---------------------------------------------------------------------------

/// (devtool-upgrade)：从「配置的 server 名 × 已注册工具键」正推
/// 已注册前缀。与 [`nemesis_mcp::manager::McpManager::find_new_servers`] 的
/// 前缀计算同源（`mcp_<sanitize(server)>_`），再看工具表里有没有以它开头
/// 的键。旧实现从注册键反推切分（数下划线取 [2]）：`underscores[2]` 是
/// 第 3 个下划线，注释声称 `mcp_<srv>_` 实则多切一段（server 或工具名含
/// 下划线时切错 → 热重载误判 server 未注册而重复发现）；恰好 2 个下划线
/// 的键还会越界 panic（guard `len() >= 2` 但索引 [2]）。正推天然无歧义。
pub(crate) fn registered_server_prefixes(
    configured_servers: &[String],
    tool_keys: &[String],
) -> Vec<String> {
    configured_servers
        .iter()
        .map(|s| format!("mcp_{}_", nemesis_mcp::adapter::sanitize_name(s)))
        .filter(|prefix| tool_keys.iter().any(|k| k.starts_with(prefix.as_str())))
        .collect()
}

// ---------------------------------------------------------------------------
// MCP 图像落盘槽（Phase 5 F1）
// ---------------------------------------------------------------------------

/// MCP 图像落盘槽构造：root 在场 → 返回槽闭包（[`nemesis_mcp::adapter::McpImageSink`]）
/// ——字节超 25MB 帽 / magic 非图片 / mime 不在可存四格式（BUG-20261209-019：
/// 与水合链同口径，bmp 类 mime 回落产物会假 saved 真永废）/ 落盘失败 → None
/// （adapter 回落旧占位注记）；成功 → 内容寻址命名 `mcp_{sha8}_{millis}.{ext}`
/// 落 `{root}/temp/mcp/`，返回绝对路径文本（adapter 产 `[Image saved: <path>]`
/// 注记，由 [`crate::mcp_bridge::McpToolBridge`] 解析推 `tool_images` 槽）。
/// root 缺席（standalone/测试构造时序）→ None = 旧占位行为（零回归）。
pub(crate) fn mcp_image_sink_for_root(
    root: Option<std::path::PathBuf>,
) -> Option<nemesis_mcp::adapter::McpImageSink> {
    let root = root?;
    Some(std::sync::Arc::new(move |mime: &str, bytes: &[u8]| {
        if bytes.len() as u64 > crate::image_path_detector::MAX_IMAGE_BYTES {
            return None;
        }
        // 扩展名：magic byte 嗅探权威（server 自报 mime 可能缺失/不准），
        // 嗅探失手回落 mime 映射表；两路都未知 = 拒收（None → 旧占位）。
        let ext =
            crate::image_path_detector::ext_from_magic(bytes).or_else(|| ext_from_mime(mime))?;
        let dir = root.join("temp").join("mcp");
        std::fs::create_dir_all(&dir).ok()?;
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let path = dir.join(format!(
            "mcp_{}_{}.{ext}",
            crate::image_downscale::content_sha8(bytes),
            millis
        ));
        std::fs::write(&path, bytes).ok()?;
        Some(path.to_string_lossy().to_string())
    }))
}

/// MCP 回图落盘根决策（BUG-20261217-035）：显式产物根优先（统一注册面传
/// 主 workspace，bot 域产物不随边界根走），回落边界根，双缺席 = None
/// （standalone/测试构造时序 = 旧占位行为）。绝不只认边界根——项目 loop
/// 边界根是用户项目目录，回图落进去 = 污染真实工作树（temp/ 亦无清扫
/// 覆盖）；与 bot_artifacts_root 裁决（screen_capture/desktop_automation/
/// web_fetch spill）同源。
pub(crate) fn resolve_mcp_image_root(
    explicit_root: Option<&std::path::Path>,
    boundary_root: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    explicit_root
        .or(boundary_root)
        .map(std::path::Path::to_path_buf)
}

/// mime → 图片扩展名映射（`mcp_image_sink_for_root` 的 magic 嗅探回落）。
/// 只允许**水合链可消费**的四格式（与 `ext_from_magic` 签名表 /
/// `media_type_for_path` 同口径）：mime 回落产出的扩展名若不在其中，落盘
/// 后每轮水合必 NotImage → `[图片已失效]` 占位死循环（BUG-20261209-019：
/// image/bmp 臂产物全管线无处消费，sink 假 saved、真永废）。
pub(crate) fn ext_from_mime(mime: &str) -> Option<&'static str> {
    let m = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match m.as_str() {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        _ => None,
    }
}
