//! Request context: carries per-request metadata through the agent loop.
//!
//! `RequestContext` holds channel, chat, user, and session information for
//! each inbound request. It also provides helper methods for RPC-specific
//! formatting, such as adding the `[rpc:correlation_id]` prefix to responses.
//!
//! `ContextBuilder` builds system prompts from workspace files (identity,
//! bootstrap, skills, memory context).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tracing::{debug, info};

/// Callback type for async tool notifications.
///
/// When a tool completes asynchronously (e.g., `cluster_rpc`), it can invoke
/// this callback to notify the agent loop or other subsystems. Mirrors Go's
/// `asyncCallback` parameter passed to `ExecuteWithContext`.
pub type AsyncCallback = Arc<dyn Fn(String) + Send + Sync>;

/// Carries per-request metadata for the agent loop.
#[derive(Clone, Serialize, Deserialize)]
pub struct RequestContext {
    /// Channel name (e.g. "web", "rpc", "discord").
    pub channel: String,
    /// Chat or conversation identifier.
    pub chat_id: String,
    /// User who sent the message.
    pub user: String,
    /// Session key for this conversation.
    pub session_key: String,
    /// 根会话键（2026-11-28 所有权批，堵洞①；详见交付报告
    /// 2026-11-28_host-browser会话级四动作交付报告 §2）：血统
    /// 身份——主会话恒 = session_key；子代理在 spawn 下发点（turn.rs
    /// run_detached_events 的 RequestContext 构造）直接盖父的 root，套娃
    /// 一路继承，零运行时查注册表。所有权类工具（host_browser 等）绑与查
    /// 两侧同用此键：子代理开的浏览器，父会话同样可以关。空值（旧快照
    /// 反序列化）经 [`Self::root_key`] 回落 session_key。
    #[serde(default)]
    pub root_session_key: String,
    /// Correlation ID for RPC request-response matching.
    pub correlation_id: Option<String>,
    /// Optional async callback for tools that complete asynchronously
    /// (e.g., cluster_rpc). Mirrors Go's `asyncCallback` parameter.
    /// Skipped during serialization since closures are not serializable.
    #[serde(skip)]
    pub async_callback: Option<AsyncCallback>,
    /// F-（UAT 实证）：档案管线任务的工作副本路径基准。Some 时
    /// dispatch 层把文件类工具的相对 `path` / 执行类工具的相对（或缺省）
    /// `cwd` 重写进该目录——worker 误用相对路径不再静默落到工作副本之外
    /// （变更集只扫 exec 目录，落外面的文件=成果丢失+工作区污染）。普通
    /// 会话恒 None，零行为变化。
    #[serde(skip)]
    pub tool_path_base: Option<PathBuf>,
    /// 行动代理 （PLAN 凭条 `approval_ref` 契约字段）：dispatch 过
    /// `execute_tracked` 拿到的交互审批引用（= 审批卡 request_id）。仅
    /// ABAC RequireApproval 经人工批准时 Some；直通/规则表/免打扰/拒绝
    /// 恒 None——凭条不伪造背书。connector 工具把它写进本次调用的凭条。
    #[serde(skip)]
    pub approval_ref: Option<String>,
    /// 本调用掩码池（vault 计划 P2 执行中输出流掩码，2026-11-11）：
    /// dispatch 在 execute 前注入（占位符 + vault 声明槽明文同池）。
    /// 唯一消费点 = exec 执行中输出流 hook（loop_tools/registry.rs）——
    /// 实时尾窗经掩码后才进事件广播（ToolOutput 帧先于结果掩码臂流出，
    /// 不注入则明文随帧直达 Dashboard）。空池 = 零成本直通。
    /// `#[serde(skip)]`：凭据明文永不序列化出进程；Debug 只露长度。
    #[serde(skip)]
    pub secrets: Arc<Vec<String>>,
    /// 工具产出图片槽（Phase 5 图像工具层，2026-11-15）：图片生产工具
    /// （read_image / screen_capture / MCP 回图）execute 时把落盘路径 push
    /// 进来；loop 串行 dispatch 路径「先清空、后取走」，取到的路径随 tool
    /// 轮 `ConversationTurn.image_refs` 落史 → 水合进 LLM 请求（模型真看见）。
    /// 并行批天然不经过此通道：图片工具全部非 parallel-safe（默认值），
    /// 单写者不变量成立。只存路径引用不存字节（对齐 attach 侧纪律）。
    /// `#[serde(skip)]`：临时槽，跨进程无意义；Debug 只露长度。
    #[serde(skip)]
    pub tool_images: Arc<std::sync::Mutex<Vec<String>>>,
    /// 报文归因键（看板项目会话化 2026-12-01 批次 2）：detached 轮（评审/
    /// master 轮/拆解链）的 LLM 报文与工具输出溢出按「归属会话键」收拢
    /// ——看板项目链传 `board:project:{pid}`（报文落项目会话 home/llm/、
    /// spill 落 home/spill/），None = 沿用 session_key 现状。消费点两处：
    /// run_detached 合成 ConversationStart（观察者路由，DetachedOpts 已
    /// 有同名字段）与本侧 spill 解析（`log_session_key.unwrap_or(
    /// session_key)`）。`#[serde(skip)]`：派发期装配参数，跨进程无意义。
    #[serde(skip)]
    pub log_session_key: Option<String>,
}

impl std::fmt::Debug for RequestContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestContext")
            .field("channel", &self.channel)
            .field("chat_id", &self.chat_id)
            .field("user", &self.user)
            .field("session_key", &self.session_key)
            .field("root_session_key", &self.root_session_key)
            .field("correlation_id", &self.correlation_id)
            .field(
                "async_callback",
                &self.async_callback.as_ref().map(|_| "..."),
            )
            .field("tool_path_base", &self.tool_path_base)
            .field("approval_ref", &self.approval_ref)
            .field("secrets", &self.secrets.len())
            .field(
                "tool_images",
                &self.tool_images.lock().map(|v| v.len()).unwrap_or(0),
            )
            .field("log_session_key", &self.log_session_key)
            .finish()
    }
}

impl RequestContext {
    /// Create a new request context with the given fields and no correlation ID.
    pub fn new(channel: &str, chat_id: &str, user: &str, session_key: &str) -> Self {
        Self {
            channel: channel.to_string(),
            chat_id: chat_id.to_string(),
            user: user.to_string(),
            session_key: session_key.to_string(),
            root_session_key: session_key.to_string(),
            correlation_id: None,
            async_callback: None,
            tool_path_base: None,
            approval_ref: None,
            secrets: Arc::new(Vec::new()),
            tool_images: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            log_session_key: None,
        }
    }

    /// Create a new context with a correlation ID.
    pub fn with_correlation_id(
        channel: &str,
        chat_id: &str,
        user: &str,
        session_key: &str,
        correlation_id: &str,
    ) -> Self {
        Self {
            channel: channel.to_string(),
            chat_id: chat_id.to_string(),
            user: user.to_string(),
            session_key: session_key.to_string(),
            root_session_key: session_key.to_string(),
            correlation_id: Some(correlation_id.to_string()),
            async_callback: None,
            tool_path_base: None,
            approval_ref: None,
            secrets: Arc::new(Vec::new()),
            tool_images: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            log_session_key: None,
        }
    }

    /// Create an RPC-specific request context.
    ///
    /// This sets the channel to "rpc" and attaches the correlation ID
    /// for response matching.
    pub fn for_rpc(chat_id: &str, user: &str, session_key: &str, correlation_id: &str) -> Self {
        Self {
            channel: "rpc".to_string(),
            chat_id: chat_id.to_string(),
            user: user.to_string(),
            session_key: session_key.to_string(),
            root_session_key: session_key.to_string(),
            correlation_id: Some(correlation_id.to_string()),
            async_callback: None,
            tool_path_base: None,
            approval_ref: None,
            secrets: Arc::new(Vec::new()),
            tool_images: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            log_session_key: None,
        }
    }

    /// 根会话键读取口（所有权类工具的唯一消费面）：血统键为空（旧快照
    /// `#[serde(default)]` 反序列化形态）回落 session_key——绑与查两侧
    /// 同用此方法，永不直接读字段。
    pub fn root_key(&self) -> &str {
        if self.root_session_key.is_empty() {
            &self.session_key
        } else {
            &self.root_session_key
        }
    }

    /// Format a message with the RPC correlation ID prefix if this is an RPC context.
    ///
    /// For RPC contexts, the output format is `[rpc:correlation_id] message`.
    /// For non-RPC contexts, the message is returned unchanged.
    pub fn format_rpc_message(&self, message: &str) -> String {
        if self.channel == "rpc"
            && let Some(ref cid) = self.correlation_id
            && !cid.is_empty()
        {
            return format!(
                "{}{}] {}",
                nemesis_types::constants::RPC_CORRELATION_PREFIX,
                cid,
                message
            );
        }
        message.to_string()
    }

    /// Returns true if this context represents an RPC request.
    pub fn is_rpc(&self) -> bool {
        self.channel == "rpc"
    }

    /// Set the async callback for this context.
    ///
    /// Mirrors Go's `asyncCallback` parameter passed to `ExecuteWithContext`.
    /// Tools like `cluster_rpc` can invoke this when they complete asynchronously.
    pub fn set_async_callback(&mut self, callback: AsyncCallback) {
        self.async_callback = Some(callback);
    }

    /// Invoke the async callback if one is set.
    ///
    /// Returns `true` if a callback was invoked, `false` if none was set.
    pub fn invoke_async_callback(&self, message: &str) -> bool {
        if let Some(ref cb) = self.async_callback {
            cb(message.to_string());
            true
        } else {
            false
        }
    }

    /// Push a tool-produced image path into the per-request slot.
    ///
    /// Called by image-producing tools (read_image / screen_capture / MCP
    /// adapter). Path-only references — bytes stay on disk (attach-side
    /// discipline). Tools are non-parallel-safe by default, so the slot has
    /// a single writer per dispatch.
    pub fn push_tool_image(&self, path: String) {
        if let Ok(mut slot) = self.tool_images.lock() {
            slot.push(path);
        }
    }

    /// Clear the tool image slot (loop serial dispatch does this before each
    /// tool call so stale paths from a previous call never leak in).
    pub fn clear_tool_images(&self) {
        if let Ok(mut slot) = self.tool_images.lock() {
            slot.clear();
        }
    }

    /// Take all accumulated tool image paths (leaves the slot empty).
    pub fn take_tool_images(&self) -> Vec<String> {
        self.tool_images
            .lock()
            .map(|mut slot| std::mem::take(&mut *slot))
            .unwrap_or_default()
    }
}

// ---------------------------------------------------------------------------
// ContextBuilder
// ---------------------------------------------------------------------------

/// Bootstrap files to load from the workspace directory.
///
/// `EXPERTISE.md` is appended LAST so existing workspaces' prompt prefixes
/// stay byte-stable — the section only appears once cluster persona-gen
/// writes the file. Empty files inject nothing (see `load_bootstrap_files`).
const BOOTSTRAP_FILES: &[&str] = &[
    "AGENT.md",
    "IDENTITY.md",
    "SOUL.md",
    "USER.md",
    "MCP.md",
    "EXPERTISE.md",
];

/// Builds system prompts from workspace files.
///
/// The `ContextBuilder` reads workspace configuration files (identity, soul,
/// user preferences, MCP config), optional bootstrap files, and assembles
/// them into a complete system prompt for the LLM.
pub struct ContextBuilder {
    /// Workspace directory path.
    workspace: PathBuf,
    /// Tool summaries for inclusion in the system prompt.
    tool_summaries: Vec<String>,
    /// Skills information for inclusion in the system prompt.
    skills_info: Vec<SkillInfo>,
    /// Memory context (long-term + daily notes) for inclusion.
    memory_context: Option<String>,
    /// Tool definitions from a tools registry (for dynamic tool summary generation).
    /// Mirrors Go's `ContextBuilder.tools *tools.ToolRegistry`.
    tool_definitions: Vec<serde_json::Value>,
    /// 提示词体系（prompt-pack）：缺省 classic——classic 字节不变是第一
    /// 原则，factory 显式选择后才走段落池组装。
    prompt_system: crate::prompt::PromptSystem,
    /// 入口形态变体（pro 体系专属）：缺省 Interactive——gateway 主链路
    /// 渲染字节与历史一致（golden 不变）；headless/ACP 由各自入口显式设置。
    entrance: crate::prompt::Entrance,
    /// （项目 home 收编）：bootstrap 渲染专用双根覆盖。
    /// `Some(roots)` 时 [`Self::load_bootstrap_files`] 按序渲染 roots
    /// （替代只作用于 BOOTSTRAP_FILES 六文件；`workspace` 字段其余消费点
    /// ——记忆模板/skills 目录/workspace 显示——零变化）。同名文件多根
    /// 各渲染一段，不合并不去重（单一文件拆两份的字面语义）。
    /// `None` = 现状（渲染 `self.workspace`），主 loop/headless/acp/集群
    /// 逐字节不变。
    bootstrap_roots_override: Option<Vec<PathBuf>>,
}

/// Information about a loaded skill.
#[derive(Debug, Clone)]
pub struct SkillInfo {
    /// Skill name.
    pub name: String,
    /// Frontmatter `description:`（nemesis-skills 同源提取）；无
    /// frontmatter 的旧文件回落首个内容行剥 `#`；frontmatter 缺
    /// description 字段则留空（渲染 "(no description)"）。
    pub description: String,
    /// Whether the skill is active.
    pub active: bool,
}

/// tier→prompt 档位（E 线）：映射自 `resolve_active_tier`（mini→Concise、
/// normal→Standard、big→Full）。Standard = 缺省不注入字节。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PromptProfile {
    Concise,
    #[default]
    Standard,
    Full,
}

impl PromptProfile {
    pub fn from_tier(tier: nemesis_types::capability::ModelTier) -> Self {
        use nemesis_types::capability::ModelTier;
        match tier {
            ModelTier::Mini => Self::Concise,
            ModelTier::Normal => Self::Standard,
            ModelTier::Big => Self::Full,
            // Auto 档（解析前形态）走 Standard = 零注入，不猜。
            ModelTier::Auto => Self::Standard,
        }
    }
}

/// tier 档位段渲染（每轮消费，**纯状态派生**：两次变更之间字节稳定——
/// prompt cache 前缀不受损）。Standard = 零字节。
///
/// 归属说明（动态注入迁移）：画像段 + 档位段原挂
/// `ContextBuilder`（build 时冻结、仅 classic 路径），现由
/// `loop::messages::build_messages_inner` 的 merged snapshot 每轮重渲染
/// ——tier 热切（`check_config_reload`）与画像 sweep 学习即时生效，且
/// classic/pro 双体系统一覆盖。段文本经此处自由函数字节保留迁移。
pub fn prompt_profile_section(profile: PromptProfile) -> String {
    match profile {
        PromptProfile::Standard => String::new(),
        PromptProfile::Concise => "# 回复风格（当前模型能力档：精简）

回复简洁直接、结论先行；避免冗长铺垫与重复确认；行动优先于解释。
"
        .into(),
        PromptProfile::Full => "# 执行风格（当前模型能力档：完整）

复杂任务先给出简要方案再动手；充分利用可用工具自主多步执行；完成后附简短说明。
"
        .into(),
    }
}

/// SKILL.md 描述提取（load_skills 单点）：frontmatter（`---` 定界）优先
/// 取 frontmatter `description:` 键值（单一真相源 nemesis-skills
/// learned::extract_description，引号剥离同源——合并收敛：上游
/// BUG-20261122-013 修复与本侧助手合一）；带 frontmatter 但缺该键（含
/// 未闭合形态）= 留空（渲染 "(no description)"，不回落首行启发式）；
/// 无 frontmatter 保持旧行为（首非空行去 `#` 前缀）。
///
/// 修复 BUG：旧逻辑「首非空行去 `#`」对 frontmatter 形态（learn 对话
/// 产出与 Skills/ 目录的标准形态）把分隔线 `---` 当成描述——Loaded
/// Skills 段全部渲染成 `name: ---`，语义信号归零。
pub(crate) fn extract_skill_description(content: &str) -> String {
    // BOM 剥离（config.json 同款先例）——`\u{feff}---` 会让 frontmatter
    // 判定失灵（nemesis-skills 同源提取同样吃这个亏，先剥再喂）。
    let content = content.trim_start_matches('\u{feff}');
    if content.trim_start().starts_with("---") {
        // frontmatter 形态：描述提取委托 nemesis-skills 同源；`---` 门在
        // 委托前——正文中部水平线不误开 frontmatter 判定。
        let extracted = nemesis_skills::learned::extract_description(content);
        if !extracted.is_empty() {
            return extracted;
        }
        // 带 frontmatter 但缺 description 键 → 留空（上游口径：作者没写
        // 就是没写，不发明描述）。
        return String::new();
    }
    body_description(content)
}

/// 正文首非空行去 `#` 前缀（旧行为锚点）。
fn body_description(content: &str) -> String {
    content
        .lines()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim_start_matches('#').trim().to_string())
        .unwrap_or_default()
}

impl ContextBuilder {
    /// Create a new context builder for the given workspace directory.
    pub fn new(workspace: &Path) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
            tool_summaries: Vec::new(),
            skills_info: Vec::new(),
            memory_context: None,
            tool_definitions: Vec::new(),
            prompt_system: crate::prompt::PromptSystem::Classic,
            entrance: crate::prompt::Entrance::Interactive,
            bootstrap_roots_override: None,
        }
    }

    /// 设置 bootstrap 渲染根序列（项目 home → 项目目录；按序全渲染，
    /// 不去重）。只影响 [`Self::load_bootstrap_files`]；`None`（缺省）=
    /// 渲染 `self.workspace`（旧行为逐字节一致）。
    pub fn set_bootstrap_roots(&mut self, roots: Vec<PathBuf>) -> &mut Self {
        self.bootstrap_roots_override = Some(roots);
        self
    }

    /// bootstrap 渲染根序列单一权威定义——override 在场按序返回，缺席
    /// = `[self.workspace]`（与旧行为同形）。
    fn bootstrap_roots(&self) -> Vec<&Path> {
        match &self.bootstrap_roots_override {
            Some(roots) => roots.iter().map(|p| p.as_path()).collect(),
            None => vec![self.workspace.as_path()],
        }
    }

    /// 选择提示词体系（prompt-pack pro）。
    ///
    /// 缺省 classic（`build_system_prompt` 原路径原字节）；显式选择 pro 后
    /// 组装顺序变为：Pre 段（`crate::prompt` 段落池）→ 人格文件 → 行为段池
    /// → 环境段。
    pub fn set_prompt_system(&mut self, system: crate::prompt::PromptSystem) -> &mut Self {
        self.prompt_system = system;
        self
    }

    /// 设置入口形态变体（仅 pro 体系消费；classic 忽略）。缺省 Interactive
    /// 不改任何字节。
    pub fn set_entrance(&mut self, entrance: crate::prompt::Entrance) -> &mut Self {
        self.entrance = entrance;
        self
    }

    /// Set tool summaries for inclusion in the system prompt.
    pub fn set_tool_summaries(&mut self, summaries: Vec<String>) {
        self.tool_summaries = summaries;
    }

    /// Set the tools registry definitions for dynamic tool summary generation.
    ///
    /// Mirrors Go's `ContextBuilder.SetToolsRegistry()`. Accepts a list of
    /// OpenAI-format tool definitions (as JSON values) and generates tool
    /// summaries from them. These summaries are included in the system prompt
    /// to inform the LLM about available tools.
    ///
    /// If `tool_summaries` has already been set manually, this method will
    /// append the generated summaries rather than replacing them.
    pub fn set_tools_registry(&mut self, definitions: Vec<serde_json::Value>) {
        self.tool_definitions = definitions.clone();

        // Generate summaries from the tool definitions
        let generated: Vec<String> = definitions
            .iter()
            .filter_map(|def| {
                let func = def.get("function")?;
                let name = func.get("name")?.as_str()?;
                let desc = func
                    .get("description")
                    .and_then(|d| d.as_str())
                    .unwrap_or("");
                Some(format!("- **{}**: {}", name, desc))
            })
            .collect();

        if !generated.is_empty() && self.tool_summaries.is_empty() {
            self.tool_summaries = generated;
        } else if !generated.is_empty() {
            self.tool_summaries.extend(generated);
        }
    }

    /// Get the tool definitions currently stored (if any).
    pub fn tool_definitions(&self) -> &[serde_json::Value] {
        &self.tool_definitions
    }

    /// Set skills information for inclusion in the system prompt.
    pub fn set_skills_info(&mut self, skills: Vec<SkillInfo>) {
        self.skills_info = skills;
    }

    /// Load skills from a Skills directory.
    ///
    /// Reads SKILL.md files from subdirectories of the given path.
    pub fn load_skills(&mut self, skills_dir: &Path) {
        if !skills_dir.exists() {
            return;
        }
        if let Ok(entries) = std::fs::read_dir(skills_dir) {
            for entry in entries.flatten() {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    let skill_md = entry.path().join("SKILL.md");
                    if skill_md.exists()
                        && let Ok(content) = std::fs::read_to_string(&skill_md)
                    {
                        let name = entry.file_name().to_string_lossy().to_string();
                        let description = extract_skill_description(&content);
                        self.skills_info.push(SkillInfo {
                            name,
                            description,
                            active: true,
                        });
                    }
                }
            }
            // read_dir 顺序是平台实现细节（NTFS 字典序 vs
            // ext4 哈希序），技能增删后哈希序还会洗牌——skills 段直接渲染进
            // system prompt（build_skills_section 按插入序出 bullet），字节
            // 跨重启/跨平台漂移打穿 prompt cache 前缀纪律。显式排序钉死。
            self.skills_info.sort_by(|a, b| a.name.cmp(&b.name));
        }
    }

    /// Get skills information.
    pub fn get_skills_info(&self) -> &[SkillInfo] {
        &self.skills_info
    }

    /// 禁用技能过滤（BUG-20261214-011）：系统提示词技能段供给面与
    /// skills_list/load_skill 同闸——load_skills 直扫目录无禁用闸，禁用
    /// 技能仍被注入 prompt（模型看见却调不到，供给面矛盾家族第三面）。
    /// 空清单 = 无操作（未启用 #56 的实例 prompt 字节不变）。
    pub fn filter_disabled_skills(&mut self, disabled: &[String]) {
        if disabled.is_empty() {
            return;
        }
        self.skills_info
            .retain(|s| !disabled.iter().any(|d| d == &s.name));
    }

    /// Set memory context (long-term + daily notes) for inclusion in the system prompt.
    pub fn set_memory_context(&mut self, context: String) {
        self.memory_context = Some(context);
    }

    /// Build the complete system prompt.
    ///
    /// The prompt is assembled from:
    /// 1. Bootstrap files (IDENTITY.md, SOUL.md, USER.md, etc.) — stable prefix for caching
    /// 2. Tools section — stable
    /// 3. Skills section — stable
    /// 4. Memory context — may change
    /// 5. Core identity section (time, environment, workspace) — dynamic, at end for caching
    ///
    /// prompt-pack pro（`set_prompt_system`）改走 [`Self::build_system_prompt_pro`]；
    /// classic 原路径原字节，不动。
    pub fn build_system_prompt(&self, skip_bootstrap: bool) -> String {
        self.build_system_prompt_with_sections(skip_bootstrap).0
    }

    /// 构建系统提示词并同步返回分段视图（B4.5 构成计量拆分）。
    ///
    /// 全文字节与 [`Self::build_system_prompt`] 完全一致——本方法是
    /// 单一真相源，`build_system_prompt` 转发取全文。SKILL/MEMORY 两个
    /// 可分离注入段在拼装处原文捕获（push 进 parts 的形态），供
    /// `session_context_status` 的构成计量从全文中拆出
    /// （2026-11-09 用户拍板 7 段口径，严格按注入机制区分）。
    pub fn build_system_prompt_with_sections(
        &self,
        skip_bootstrap: bool,
    ) -> (String, crate::types::SystemPromptSplit) {
        if self.prompt_system == crate::prompt::PromptSystem::Pro {
            return self.build_system_prompt_pro_sections(skip_bootstrap);
        }
        info!(
            "[ContextBuilder] Building system prompt from workspace: {:?}",
            self.workspace
        );
        let mut split = crate::types::SystemPromptSplit::default();
        let mut parts = Vec::new();

        // Bootstrap content (IDENTITY.md, SOUL.md, AGENT.md, TOOLS.md, USER.md, etc.)
        let bootstrap_content = self.load_bootstrap_files(skip_bootstrap);
        if !bootstrap_content.is_empty() {
            parts.push(bootstrap_content);
        }

        // Tools section
        let tools_section = self.build_tools_section();
        if !tools_section.is_empty() {
            parts.push(tools_section);
        }

        // Skills section
        let skills_section = self.build_skills_section();
        if !skills_section.is_empty() {
            split.skills = skills_section.clone();
            parts.push(skills_section);
        }

        // Memory context section
        if let Some(ref memory) = self.memory_context
            && !memory.is_empty()
        {
            let section = format!("## Memory Context\n\n{}", memory);
            split.memory = section.clone();
            parts.push(section);
        }

        // Core identity section (time, environment, workspace) — dynamic, placed last
        parts.push(self.build_identity());

        // Join with "---" separator
        let result = parts.join("\n\n---\n\n");
        debug!(
            "[ContextBuilder] System prompt built, total length={}",
            result.len()
        );
        (result, split)
    }

    /// pro 模式组装（prompt-pack）：Pre 段 → 人格文件 → tools → skills →
    /// memory → Post 段 → 环境段。
    ///
    /// 段落来源 `crate::prompt` 段落池（静态全中文，编译期嵌入）；各段之间
    /// 维持 classic 的 "---" 分隔约定；启动构建后随会话冻结，prompt cache
    /// 语义不变。组装完成后过长度软预算（超限告警不截断）。
    fn build_system_prompt_pro_sections(
        &self,
        skip_bootstrap: bool,
    ) -> (String, crate::types::SystemPromptSplit) {
        info!(
            "[ContextBuilder] Building system prompt (pro) from workspace: {:?}",
            self.workspace
        );
        let mut split = crate::types::SystemPromptSplit::default();
        let mut parts = Vec::new();

        // Pre 层：身份与安全基座（先于用户自定义人格）+ 入口形态补充段
        // （Interactive 恒空 = 字节不变）。
        let pre = crate::prompt::render_layer_for(crate::prompt::Layer::Pre, self.entrance);
        if !pre.is_empty() {
            parts.push(pre);
        }

        // 人格文件（AGENT/IDENTITY/SOUL/...）——用户自定义层，两种体系同源。
        let bootstrap_content = self.load_bootstrap_files(skip_bootstrap);
        if !bootstrap_content.is_empty() {
            parts.push(bootstrap_content);
        }

        // Tools section
        let tools_section = self.build_tools_section();
        if !tools_section.is_empty() {
            parts.push(tools_section);
        }

        // Skills section
        let skills_section = self.build_skills_section();
        if !skills_section.is_empty() {
            split.skills = skills_section.clone();
            parts.push(skills_section);
        }

        // Memory context section
        if let Some(ref memory) = self.memory_context
            && !memory.is_empty()
        {
            let section = format!("## Memory Context\n\n{}", memory);
            split.memory = section.clone();
            parts.push(section);
        }

        // Post 层：行为准则段池（用户人格之后，可被人格细化但不越安全基线）。
        let post = crate::prompt::render_layer(crate::prompt::Layer::Post);
        if !post.is_empty() {
            parts.push(post);
        }

        // 环境段（pro 版尾巴：Environment + Workspace，无 Important Rules——
        // 行为规则职能移交段落池）。
        parts.push(self.build_identity_pro());

        let result = parts.join("\n\n---\n\n");
        crate::prompt::check_budget(result.len());
        debug!(
            "[ContextBuilder] System prompt (pro) built, total length={}",
            result.len()
        );
        (result, split)
    }

    /// Build the core identity section with environment and workspace info.
    ///
    /// Time is intentionally NOT included here — the system prompt is built once
    /// at agent startup and cached. Time is injected per-request by
    /// `AgentLoopExecutor::build_messages()` as an ephemeral system message
    /// inserted before the latest user message, which preserves prompt cache
    /// hits on the historical prefix.
    fn build_identity(&self) -> String {
        format!(
            "{}\n\n\
             ## Important Rules\n\n\
             1. **Always use tools** - When you need to perform an action, you must call the appropriate tool.\n\
             2. **Be helpful and accurate** - When using tools, briefly explain what you are doing.\n\
             3. **Memory** - When you need to remember something, write it to the memory file.\n\
             4. **File paths** - When mentioning a file you created or modified, output its full path \
             (workspace-relative like `docs/summary.md`, or absolute), never a bare filename with \
             leading text glued to it (write \"见 docs/总结.md\", not \"见docs/总结.md\"). \
             Keep the path as a standalone token (space before it, or wrapped in backticks) so the UI can render it as a clickable link.",
            self.build_environment_workspace()
        )
    }

    /// pro 版尾巴：Environment + Workspace，无 Important Rules——行为规则
    /// 职能移交 `crate::prompt` 段落池（Post 层扩表后覆盖全部三条语义）。
    fn build_identity_pro(&self) -> String {
        self.build_environment_workspace()
    }

    /// Environment + Workspace 两小节（classic/pro 尾巴共享的数据源）。
    fn build_environment_workspace(&self) -> String {
        let workspace_display = self.workspace.display();
        let memory_path = self.workspace.join("memory");
        let memory_display = if memory_path.exists() {
            memory_path.display().to_string()
        } else {
            "(not yet created)".to_string()
        };
        let skills_path = self.workspace.join("skills");
        let skills_display = if skills_path.exists() {
            skills_path.display().to_string()
        } else {
            "(not yet created)".to_string()
        };

        format!(
            "## Environment\n\
             - **Runtime**: NemesisBot (Rust)\n\
             - **Workspace**: {}\n\
             - **Memory Path**: {}\n\
             - **Skills Path**: {}\n\n\
             ## Workspace\n\
             Your workspace is located at: {}",
            workspace_display, memory_display, skills_display, workspace_display
        )
    }

    /// Build the tools section of the system prompt.
    fn build_tools_section(&self) -> String {
        if self.tool_summaries.is_empty() {
            return String::new();
        }

        let mut sb = String::new();
        sb.push_str("## Available Tools\n\n");
        sb.push_str("**Important**: You must use tools to perform actions.\n\n");
        sb.push_str("You have access to the following tools:\n\n");

        for summary in &self.tool_summaries {
            sb.push_str(summary);
            sb.push('\n');
        }

        sb
    }

    /// Build the skills section of the system prompt.
    fn build_skills_section(&self) -> String {
        if self.skills_info.is_empty() {
            return String::new();
        }

        let mut sb = String::new();
        sb.push_str("## Loaded Skills\n\n");
        sb.push_str("The following skills are loaded and active:\n\n");

        for skill in &self.skills_info {
            let desc = if skill.description.is_empty() {
                "(no description)".to_string()
            } else {
                skill.description.clone()
            };
            sb.push_str(&format!("- **{}**: {}\n", skill.name, desc));
        }

        sb
    }

    /// Load bootstrap files from the workspace directory.
    ///
    /// If `skip_bootstrap` is true, only loads config files without triggering
    /// initialization logic (used for heartbeat requests).
    ///
    /// 渲染根 = [`Self::bootstrap_roots`]（override 在场按序多根，缺席
    /// = 单根 `self.workspace`）。多根时每根独立走完 BOOTSTRAP_FILES 序
    /// （同名文件各渲染一段）；BOOTSTRAP.md 初始化模式锚 `self.workspace`
    /// （workspace 级 init 概念，不随 override 走）。
    pub fn load_bootstrap_files(&self, skip_bootstrap: bool) -> String {
        let mut result = String::new();

        if skip_bootstrap {
            // Heartbeat mode: only load config files, do not trigger initialization
            for root in self.bootstrap_roots() {
                for filename in BOOTSTRAP_FILES {
                    if let Some(content) = Self::read_file_in_dir(root, filename) {
                        if content.trim().is_empty() {
                            continue;
                        }
                        result.push_str(&format!("## {}\n\n{}\n\n", filename, content));
                    }
                }
            }
            return result;
        }

        // Normal mode: check for BOOTSTRAP.md first
        if let Some(content) = self.read_workspace_file("BOOTSTRAP.md") {
            return format!(
                "## Initialization Bootstrap Mode\n\n\
                 BOOTSTRAP.md file exists, indicating first startup or re-initialization.\n\n\
                 **Important instructions**:\n\
                 1. Initiate conversation following BOOTSTRAP.md content\n\
                 2. After initialization, call complete_bootstrap tool to remove BOOTSTRAP.md\n\
                 3. Do not delete the file by other means\n\n\
                 ## BOOTSTRAP.md\n\n{}",
                content
            );
        }

        // BOOTSTRAP.md does not exist: normal mode
        for root in self.bootstrap_roots() {
            for filename in BOOTSTRAP_FILES {
                if let Some(content) = Self::read_file_in_dir(root, filename) {
                    // 空文件不注入（如 persona-gen 未产出 EXPERTISE.md），
                    // 避免空标题段污染 prompt 且破坏前缀缓存语义。
                    if content.trim().is_empty() {
                        continue;
                    }
                    result.push_str(&format!("## {}\n\n{}\n\n", filename, content));
                }
            }
        }

        result
    }

    /// 人格/引导文件读取帽（BUG-20261229-007 整读族）：bootstrap 文件
    /// 每轮全文读进 system prompt，LLM 可写面无帽 = 内存+上下文双耗尽面；
    /// 1 MiB 与 pipe_cap 家族帽/lint 帽同值，超限截尾保头 + 文末诚实标记。
    const BOOTSTRAP_FILE_READ_CAP: usize = 1024 * 1024;

    /// Read a file from the workspace directory, returning None if it doesn't exist.
    ///
    /// BUG-20261119-179：走 `read_config_string` 剥前导 UTF-8 BOM（记事本
    /// 保存形态）——人格/引导文件内容进 system prompt，零宽 BOM 前缀
    /// 是杂质；无 BOM 文件字节不变。
    /// BUG-20261229-007：整读族封顶（`read_text_capped`，截尾保头）。
    fn read_workspace_file(&self, filename: &str) -> Option<String> {
        let path = self.workspace.join(filename);
        match nemesis_utils::fsutil::read_text_capped(&path, Self::BOOTSTRAP_FILE_READ_CAP) {
            Ok(content) => {
                debug!("[ContextBuilder] Loaded workspace file: {}", filename);
                Some(content)
            }
            Err(_) => None,
        }
    }

    /// 读指定根下的 bootstrap 文件（目录缺席/文件不存在 = None；与
    /// [`Self::read_workspace_file`] 同语义，根参数化）。
    fn read_file_in_dir(dir: &Path, filename: &str) -> Option<String> {
        match nemesis_utils::fsutil::read_text_capped(
            dir.join(filename),
            Self::BOOTSTRAP_FILE_READ_CAP,
        ) {
            Ok(content) => {
                debug!(
                    "[ContextBuilder] Loaded bootstrap file from {}: {}",
                    dir.display(),
                    filename
                );
                Some(content)
            }
            Err(_) => None,
        }
    }

    /// Build a complete message list for the LLM.
    ///
    /// Constructs the system prompt, adds session info, appends history
    /// and the current user message.
    pub fn build_messages(
        &self,
        history: &[crate::types::ConversationTurn],
        summary: &str,
        current_message: &str,
        channel: &str,
        chat_id: &str,
        skip_bootstrap: bool,
    ) -> Vec<crate::r#loop::LlmMessage> {
        let mut messages = Vec::new();

        // Build system prompt
        let mut system_prompt = self.build_system_prompt(skip_bootstrap);

        // Add current session info if provided
        if !channel.is_empty() && !chat_id.is_empty() {
            system_prompt.push_str(&format!(
                "\n\n## Current Session\nChannel: {}\nChat ID: {}",
                channel, chat_id
            ));
        }

        // Debug info
        debug!(
            "[ContextBuilder] System prompt built: {} chars, {} lines",
            system_prompt.len(),
            system_prompt.lines().count()
        );

        // System message (stays byte-identical — the summary does NOT merge
        // into it; see the standalone user turn below).
        messages.push(crate::r#loop::LlmMessage {
            role: "system".to_string(),
            content: system_prompt,
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        });

        // Summary of previous conversation travels as a standalone user turn
        // right after the system prompt — the wire's first non-system message
        // is therefore structurally user no matter where the history starts
        // (the summary must never ride inside the system prompt; that
        // coupling is what forced fold-boundary clamps in the compaction
        // layer). Mirrors `project_history_for_request`.
        if !summary.is_empty() {
            messages.push(crate::r#loop::LlmMessage {
                role: "user".to_string(),
                content: format!("## Summary of Previous Conversation\n\n{}", summary),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: Vec::new(),
            });
        }

        // History messages: filter orphaned tool messages anywhere in history.
        let mut active_tool_call_ids: HashSet<String> = HashSet::new();

        for turn in history.iter() {
            if turn.role == "tool" {
                match turn.tool_call_id {
                    Some(ref id) if active_tool_call_ids.contains(id) => {}
                    _ => {
                        debug!("[ContextBuilder] Skipping orphaned tool message from history");
                        continue;
                    }
                }
            }

            if turn.role == "assistant" && !turn.tool_calls.is_empty() {
                active_tool_call_ids.clear();
                for tc in &turn.tool_calls {
                    active_tool_call_ids.insert(tc.id.clone());
                }
            }

            messages.push(crate::r#loop::LlmMessage {
                role: turn.role.clone(),
                content: turn.content.clone(),
                tool_calls: if turn.tool_calls.is_empty() {
                    None
                } else {
                    Some(turn.tool_calls.clone())
                },
                tool_call_id: turn.tool_call_id.clone(),
                reasoning_content: turn.reasoning_content.clone(),
                images: Vec::new(),
            });
        }

        // Current user message
        if !current_message.is_empty() {
            messages.push(crate::r#loop::LlmMessage {
                role: "user".to_string(),
                content: current_message.to_string(),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: Vec::new(),
            });
        }

        messages
    }

    /// Returns the workspace path.
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Append a tool result message to the message list.
    /// Mirrors Go's `ContextBuilder.AddToolResult()`.
    pub fn add_tool_result(
        messages: &mut Vec<crate::r#loop::LlmMessage>,
        tool_call_id: &str,
        _tool_name: &str,
        result: &str,
    ) {
        messages.push(crate::r#loop::LlmMessage {
            role: "tool".to_string(),
            content: result.to_string(),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.to_string()),
            reasoning_content: None,
            images: Vec::new(),
        });
    }

    /// Append an assistant message (with optional tool calls) to the message list.
    /// Mirrors Go's `ContextBuilder.AddAssistantMessage()`.
    pub fn add_assistant_message(
        messages: &mut Vec<crate::r#loop::LlmMessage>,
        content: &str,
        tool_calls: Vec<crate::types::ToolCallInfo>,
    ) {
        messages.push(crate::r#loop::LlmMessage {
            role: "assistant".to_string(),
            content: content.to_string(),
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls)
            },
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        });
    }
}

#[cfg(test)]
mod tests;

// 独立测试文件挂载（声明式，无内联测试）。
#[cfg(test)]
mod s9_tests;
