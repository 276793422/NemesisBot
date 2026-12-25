// ---------------------------------------------------------------------------
// 机械拆分：本文件内容由 loop_tools.rs 原样搬入（纯代码搬家，行为零变更）。
// ---------------------------------------------------------------------------

use super::*;

/// FT：文件工具路径解析统一入口——带界时过
/// [`validate_workspace_path`]（相对路径 join 工作区根 + restrict 边界闸，
/// 锚定与限制正交：restrict=false 时相对路径同样锚定到工作区根），无界时
/// 保持旧行为（按进程 cwd 解析，基线/测试形态）。读族（read/list/delete/
/// create_dir/delete_dir）此前不走本入口，exe 直启（cwd=部署目录）形态下
/// 相对路径全部 File not found，且 restrict=true 时无第二道闸。
/// loop 写后钩子（format-on-save / 诊断回灌）同源
/// 消费本入口——执行器与钩子统一定义，故 pub(crate)。
pub(crate) fn resolve_tool_path(
    path: &str,
    boundary: Option<&WorkspaceBoundary>,
    family: FenceOpFamily,
) -> Result<PathBuf, String> {
    match boundary {
        Some(b) => validate_workspace_path(path, b, family),
        None => Ok(PathBuf::from(path)),
    }
}

/// 知识库重定向（天工系统，2026-12-02「以知识库为主」）完整链：围栏前
/// redirect（绝对路径命中——restrict=true 时围栏外的命中路径先改写成
/// 解析后路径才能进围栏）→ resolve_tool_path（相对路径锚定边界根 +
/// 围栏闸）→ 围栏后 redirect（相对路径锚定后的二次命中）→ **产物回流
/// 同一围栏闸复检**（BUG-20261204-030：镜像树内链接条目使词法合法的
/// 镜像路径 OS 落点越授权根，前臂同形态被 canonicalize 拒，后臂必须
/// 同闸——两臂语义一致）。redirect 纯函数幂等（改写结果不在 code_root
/// 子树内恒原样），两段调用无害。
/// 读/写形态从 `family` 派生（Read 族→读侧语义、WriteDelete 族→写侧
/// 语义——三件套读写均镜像为主、普通文件读侧本地优先写侧恒本地，见
/// [`crate::knowledge::KnowledgeRedirectFlavor`]）。knowledge 缺席
/// （基线/测试/exec_worker 形态）= 与旧 resolve_tool_path 行为逐字节
/// 一致。
pub(crate) fn resolve_tool_path_with_redirect(
    path: &str,
    boundary: Option<&WorkspaceBoundary>,
    family: FenceOpFamily,
    knowledge: Option<&crate::knowledge::KnowledgeHandle>,
) -> Result<PathBuf, String> {
    let flavor = match family {
        FenceOpFamily::Read => crate::knowledge::KnowledgeRedirectFlavor::Read,
        FenceOpFamily::WriteDelete => crate::knowledge::KnowledgeRedirectFlavor::Write,
    };
    let pre = crate::knowledge::maybe_redirect_path(Path::new(path), knowledge, flavor);
    let resolved = resolve_tool_path(&pre.to_string_lossy(), boundary, family)?;
    let redirected = crate::knowledge::maybe_redirect_path(&resolved, knowledge, flavor);
    // BUG-20261204-030：后臂产物回流同一围栏闸复检——镜像路径词法在
    // info_root 内 ≠ OS 实际落点在 info_root 内（末段链接条目解引用落点
    // 任意），前臂（绝对入参）同形态被 canonicalize 拒、后臂此前无人复检
    // = 同一文件两种入参写法安全答案相反。
    resolve_tool_path(&redirected.to_string_lossy(), boundary, family)
}

/// preview 侧路径解析（best-effort）：与 execute 同链（复用
/// [`resolve_tool_path_with_redirect`——单一真相源，写工具 preview 的
/// 声明路径必须等于 execute 的落盘路径，否则 checkpoint/rewind 对
/// 重定向写不设防：快照记原路径、镜像写永不回滚，第五轮横扫
/// 2026-11-27 修正）。失败（围栏拒绝等）= **None**（BUG-20261127-048，
/// 契约锚 `fs_preview_kind_tests::preview_write_outside_ws_returns_none`，
/// BUG-20261127-039 落的锁）：围栏必死的写不许预览基线——execute 届时
/// 同样失败不产生写入，但 Some 会令 checkpoint 捕获界外路径的幻影
/// 基线，rewind 还原臂反而**写工作区外的文件**（restore 的 written
/// 臂不设围栏）。曾短暂回落原路径（第五轮横扫中间态），判定被测试
/// 契约否决。knowledge=None 时仍须走边界解析（BUG-20261127-039：
/// preview 的存在性判定必须与 execute 同源——裸相对路径对照进程 CWD
/// 会把工作区已有文件系统性误报 Create → checkpoint 基线漏捕 →
/// rewind 整删；合并天工链时此语义并入本单一真相源）。preview 契约
/// （[`crate::loop::tools_trait::Tool::preview`]）：绝不 panic。
fn preview_resolve_path(
    path: &str,
    boundary: Option<&WorkspaceBoundary>,
    knowledge: Option<&crate::knowledge::KnowledgeHandle>,
) -> Option<PathBuf> {
    resolve_tool_path_with_redirect(path, boundary, FenceOpFamily::WriteDelete, knowledge).ok()
}

/// A tool that reads the contents of a file from disk.
///
/// FT：可携带工作区边界（`with_boundary`，生产形态）——
/// 相对路径锚定工作区根 + restrict 时工作区外拒绝（与写族
/// [`WriteFileTool`] 同型）。`default()` 无界（基线注册/测试形态，行为同
/// 边界引入前）。
/// read_file 单次全量加载上限（字节）。下游 prune（≤8192 内联）/spill
/// （≥65536 落盘）数字闸都作用在**已读进内存的结果串**上，救不了读侧：
/// `read_to_string` 对 GB 级文件会在 spill 判定前把整个文件拉进 RAM →
/// gateway OOM。帽值对齐家族口径 `search_code::MAX_GREP_SINGLE_FILE_BYTES`
/// （20MB，同款「全量入内存仍需有界」理由）——grep 超限文案指路
/// read_file 分段，两帽一致避免 16-20MB 死区；20MB ≫ exec 排水帽
/// （1MB，`PIPE_CAPTURE_CAP_BYTES`），正常工具输出与 spill 文件恒在帽内
/// 可回读。offset/limit 是字符口径全文定位，超帽文件分段同样需要全量
/// 加载，故一并拒绝（诚实暴露而非假装支持）。
const READ_FILE_MAX_BYTES: u64 = 20_000_000;

#[derive(Default)]
pub struct ReadFileTool {
    boundary: Option<Arc<WorkspaceBoundary>>,
    /// 知识库重定向（天工系统 v1）：Some = 命中 code_root 子树的本地缺席
    /// 三件套路径改写为知识库镜像（围栏前+围栏后双段，见
    /// [`resolve_tool_path_with_redirect`]）；None = 行为与引入前一致。
    knowledge: Option<Arc<crate::knowledge::KnowledgeHandle>>,
}

impl ReadFileTool {
    /// 带工作区边界的生产形态。
    pub fn with_boundary(boundary: Arc<WorkspaceBoundary>) -> Self {
        Self {
            boundary: Some(boundary),
            knowledge: None,
        }
    }

    /// 知识库重定向接线（registry 生产形态注入；重复调用覆盖）。
    pub fn with_knowledge(
        mut self,
        knowledge: Option<Arc<crate::knowledge::KnowledgeHandle>>,
    ) -> Self {
        self.knowledge = knowledge;
        self
    }
}

#[async_trait]
impl Tool for ReadFileTool {
    fn description(&self) -> String {
        "Read the contents of a file. For large files (e.g. spill locator files), pass offset/limit to read a character-based segment instead of the whole file. Files above 20MB are rejected (use exec with head/tail/grep for byte-level access instead)".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the file to read"
                },
                "offset": {
                    "type": "integer",
                    "description": "Optional start offset in characters (0-based). Use with limit to read large files in segments"
                },
                "limit": {
                    "type": "integer",
                    "description": "Optional max characters to return starting at offset (positive)"
                }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let path = extract_path(args)?;
        let path = resolve_tool_path_with_redirect(
            &path,
            self.boundary.as_deref(),
            FenceOpFamily::Read,
            self.knowledge.as_deref(),
        )?;

        if !path.exists() {
            return Err(format!("File not found: {}", path.display()));
        }

        // 读侧内存闸：超帽文件拒绝（含 offset/limit 分段请求——字符口径
        // 分段同样要全量加载，诚实报错并指引字节口径工具）。
        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|e| format!("Failed to stat file: {}", e))?;
        if meta.len() > READ_FILE_MAX_BYTES {
            return Err(format!(
                "File too large for read_file: {} bytes (cap 20MB). Even offset/limit segmentation loads the whole file — use exec with byte-level tools instead (head/tail/sed/grep), e.g. `exec head -c 65536 \"{}\"`",
                meta.len(),
                path.display()
            ));
        }

        let content = match tokio::fs::read_to_string(&path).await {
            Ok(c) => c,
            // （devtool-upgrade）：非 UTF-8 → magic byte 二进制
            // 分支（图片提示走 vision 附加正道 / PDF 诚实说明 / 其他报字节
            // 数），不再一律报错让模型反复重试。
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                return Ok(binary_file_summary(&path));
            }
            Err(e) => return Err(format!("Failed to read file: {}", e)),
        };

        // Optional char-based segmentation (offset/limit). This backs the
        // spill marker's promise ("可用 read_file 工具按 offset/limit 分段
        // 读取"): without it, re-reading a >64KB spill file would itself
        // spill again (a locator pointing at another locator). Char-based
        // slicing is multibyte-safe. When neither param is present the raw
        // full content is returned byte-identically (legacy path).
        let (offset, limit) = extract_offset_limit(args)?;
        if offset.is_none() && limit.is_none() {
            return Ok(content);
        }
        let offset = offset.unwrap_or(0);
        let total = content.chars().count();
        // Effective limit defaults to "to end of file" when only offset is given.
        let eff_limit = limit.unwrap_or(total.saturating_sub(offset));
        let slice: String = content.chars().skip(offset).take(eff_limit).collect();
        let returned = slice.chars().count();
        Ok(format!(
            "[read_file 分段] path={} total_chars={} offset={} limit={} chars_returned={}\n{}",
            path.display(),
            total,
            offset,
            eff_limit,
            returned,
            slice
        ))
    }

    fn is_read_only(&self) -> bool {
        true
    }
}

/// （devtool-upgrade）：read_file 对二进制文件的诚实摘要。
///
/// 非 UTF-8 文件不再一律报错：按 magic byte 分类——图片 → 提示走 vision
/// 附加正道（多模态管线已有 base64 上行，不塞 base64 进文本）；PDF →
/// 诚实说明文本提取是远期项；其他二进制 → 报字节数。返回 Ok 说明文本
/// （工具执行成功但内容不可文本化），模型读后自行决策，不再盲目重试。
pub(super) fn binary_file_summary(path: &Path) -> String {
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let head = std::fs::File::open(path)
        .and_then(|mut f| {
            use std::io::Read;
            let mut buf = [0u8; 12];
            let mut read = 0;
            while read < buf.len() {
                let n = f.read(&mut buf[read..])?;
                if n == 0 {
                    break;
                }
                read += n;
            }
            Ok(buf[..read].to_vec())
        })
        .unwrap_or_default();
    // PDF：头 `%PDF`（规范允许头 1024 字节内，实际恒在文件最前）。
    if head.starts_with(b"%PDF") {
        return format!(
            "binary PDF file ({} bytes); text extraction is not supported yet - ask the user for the content or process it with a dedicated tool",
            size
        );
    }
    // 图片格式（与多模态附加管线同一张 magic 签名表）。
    if let Some(ext) = crate::image_path_detector::ext_from_magic(&head) {
        return format!(
            "binary {} image file ({} bytes); use vision by attaching the image instead of reading it as text",
            ext, size
        );
    }
    format!("{} bytes binary (type unknown)", size)
}

/// 文件工具的围栏操作族（editor 开关 × 围栏修复）：开关闸按族
/// 分判——读族只受开关一（Full Access）管辖，写删族受开关一+二管辖，口径
/// 与 nemesis-security `editor_access::WRITE_DELETE_OPS` 一致。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FenceOpFamily {
    /// 读族：read_file / list_dir（及只读消费方：LSP、诊断回灌钩子）。
    Read,
    /// 写删族：write_file / edit_file（含 action=append）/ multiedit /
    /// delete_file / create_dir / delete_dir（及 format-on-save 钩子）。
    /// 2026-11-06：append_file 并入 edit_file（action=append），append 分支
    /// 同走本族闸。
    WriteDelete,
}

impl FenceOpFamily {
    /// 闸门布尔契约（`EditorAccessState::fence_gate`：true = 写删族）。
    fn is_write_delete(self) -> bool {
        matches!(self, Self::WriteDelete)
    }
}

/// write_file / edit_file（含 action=append）的工作区边界。
///
/// 安全 8 层管线之外的第二道闸（纵深防御，不单靠管线）：管线按操作语义
/// 拦截，本边界保证写路径落点不出工作区。`restrict=false` 时形同未设界
/// （用户在 config 显式关掉 `agents.defaults.restrict_to_workspace`）。
#[derive(Clone)]
pub struct WorkspaceBoundary {
    /// 工作区根（gateway 侧 = `<home>/workspace`；executor 子进程侧 =
    /// `NEMESISBOT_EXECUTOR_WORKSPACE`）。
    pub root: PathBuf,
    /// 是否启用限制。
    pub restrict: bool,
    /// 附加放行根（项目 home）：目标落任一根内即放行。
    /// 项目会话 = `[agent_home]`（Bot 可自改的数据域，围栏第二根）；
    /// 其余形态 = 空（行为与单根版逐字节一致）。
    pub extra_roots: Vec<PathBuf>,
    /// **读族专属**附加放行根：read 族（read_file / list_dir / grep /
    /// search_code 等非写删工具）落任一根内即放行；写删族不认（写删仍
    /// 走 root ∪ extra_roots ∪ editor_gate 既有语义）。与
    /// [`Self::extra_roots`]（读写通用）相对照——读面放开、写面收紧的
    /// 不对称放行（goal 系统⑤：项目会话执行根 = 项目目录、restrict
    /// 强制 true，goal 轮注入要求 agent 重读主 workspace 的
    /// `goals/{id}.goal.md`——只改注入文案是假修，绝对路径照样被边界
    /// 拒读；放行面收窄到读族 + 精确到 goals 子目录，写删面零扩大）。
    pub read_extra_roots: Vec<PathBuf>,
    /// editor 放行开关闸（两层不认账修复）：Some 时界外路径
    /// 拒绝前先问闸（`(归一后路径, 是否写删族) -> 放行`），判定与审批层
    /// `EditorAccessState::evaluate` 同源——审批层认开关，围栏同一裁决；
    /// 开关全关恒 false = 旧行为。None（主会话按暂不接线 /
    /// executor 子进程无开关通路）= 旧行为一概拒绝。闭包签名纯原始类型，
    /// 不引 security 类型（`--no-default-features` 裁剪编译不受影响）。
    pub editor_gate: Option<Arc<dyn Fn(&str, bool) -> bool + Send + Sync>>,
    /// 目标系统文件保护闸（D-Q3 创建者二分）：Some 时**写删族**路径在
    /// restrict 短路**之前**先过守卫（restrict=false 也保护人配目标）；
    /// 读族不设防。输入 workspace 相对路径（`/` 分隔归一），返回
    /// Some(拒绝理由) = 拒、None = 放行。裁决逻辑单一真相源在
    /// nemesis-goals `gate::fence_denial`（goals/ 下按创建者二分 +
    /// evals.jsonl/注册表恒拒）；主 agent / 集群 worker / executor 子
    /// 进程装守卫，项目 loop（spec.rs）不装（root=项目目录，主 ws
    /// goals/ 不可达）。None = 不设防（feature 裁剪形态）。
    pub goals_guard: Option<Arc<dyn Fn(&str) -> Option<String> + Send + Sync>>,
    /// 审计面日志树保护闸：true 时**写删族**路径落在边界根的 `logs/` 子树
    /// 内 = 拒绝（restrict 短路之前检查，restrict=false 也不豁免）。
    ///
    /// 威胁模型：`<workspace>/logs/` 整树是系统观测面（security_logs 审计、
    /// cluster_logs 请求日志、session_logs 对话历史、boundary、request_logs、
    /// spill、checkpoints…），全部写手是系统内部 IO（不走工具闸）。消费面
    /// （Dashboard 安全审计 tab `logs.security` 盲 glob `security_audit_*.log`、
    /// 集群任务列表 glob 设备目录）对 agent 可创建的文件不做身份校验——
    /// write_file 写一个 `logs/security_audit_2099-01-01.log` 即可在安全审计
    /// 视图顶部注入伪造 allowed 行（timestamp 字符串降序排最顶），单方面
    /// 污染审计可观测面。审计的意义是「不信任 agent 的外部真相」，故本闸
    /// 不随 restrict 开关松动、不受 editor_gate 旁路。读族不设防（agent
    /// 读日志自查合法且有用）。
    ///
    /// 主 workspace / 集群 worker / executor 子进程 = true（root 是 bot
    /// workspace，logs/ 是审计面）；项目 loop（spec.rs）= false——root 是
    /// 用户项目目录，项目自身的 logs/（如 node 项目的运行日志）是项目内容，
    /// agent 开发期写它完全合法。装配声明制：保护范围由构造点显式定，
    /// 不按根名猜测。
    pub protect_log_tree: bool,
    /// 实例治理配置树保护闸（BUG-20261213-049）：true 时**写删族**路径落在
    /// 边界根的 `config/` 子树内 = 拒绝（restrict 短路之前检查，restrict=false
    /// 也不豁免，不受 editor_gate 旁路——与 [`Self::protect_log_tree`] 同族
    /// 语义）。
    ///
    /// 威胁模型（R6095 实机实证）：`<workspace>/config/` 整树是治理 agent
    /// 自身权限的配置面——`hooks.json`（生命周期钩子=下次事件任意命令执行，
    /// `hooks` 工具专设 force_approval 强审批）、`approval_rules.json`
    /// （「总是允许」规则=自批后续 CRITICAL 操作，HotReloader 即时生效）、
    /// `config.security.json`（安全策略自改，重启生效）等。模型的文件工具
    /// 免审批改写其中任一文件即可绕过这些专属闸（write_file 装 UserPromptSubmit
    /// 钩子→下条 prompt 无审批执行任意命令，实测复现）。合法的配置修改面
    /// 全部不经文件工具：`hooks` 工具（自带强审批）、Dashboard 设置页、
    /// WSAPI/CLI（security.approvals / mcp add / board.config 等）。故本闸
    /// 不随 restrict 开关松动、不受 editor_gate 旁路；读族不设防（agent 读
    /// 配置自查合法）。
    ///
    /// 主 workspace / 集群 worker / executor 子进程 = true（root 是 bot
    /// workspace，config/ 是治理面）；项目 loop（spec.rs）= false——root 是
    /// 用户项目目录，项目自身的 config/（如应用配置目录）是项目内容，agent
    /// 开发期写它完全合法。装配声明制：保护范围由构造点显式定，不按根名
    /// 猜测。
    pub protect_config_tree: bool,
    /// 项目独立配置档保护闸（2026-12-19 独立配置批）：Some(path) 时**写删族**
    /// 路径归一后**精确等于**该文件 = 拒绝（restrict 短路之前检查，
    /// restrict=false 也不豁免，不受 editor_gate 旁路——与
    /// [`Self::protect_log_tree`]/[`Self::protect_config_tree`] 同族语义）。
    /// 读族不设防（读自家配置合法）。
    ///
    /// 威胁模型：项目 loop 的 overlay config.json 落 agent_home
    /// （`home/config/config.json`，nemesis-path
    /// `config_overlay_path_in_agent_home` 单点），而 agent_home 在项目写
    /// 围栏 extra_roots 内（「Bot 可自改的数据域」）——无此闸 = 模型可
    /// write_file 自改自家 tier/model_list/agents 行为键自我提权（下次
    /// check_config_reload 热生效）。合法修改面 = 人（手写文件；二期
    /// Dashboard/WSAPI 路由写面）。
    ///
    /// **精确文件比对**非子树：home/config/ 目录同时是知识库配置等合法
    /// 资产域，只有 config.json 这一个文件是治理面；两侧
    /// canonicalize_for_compare（Windows 大小写/8.3 归一；目标不存在按最长
    /// 存在祖先解析，write 新建与改既有同判）。装配声明制：保护对象由
    /// 构造点显式给路径，不按根名猜测。项目 loop（spec.rs）= Some(overlay
    /// 路径)；主/集群 worker / executor 主档形态 = None（主 ws config/ 树
    /// 已由 protect_config_tree 覆盖）；executor 分离子进程经 env
    /// `NEMESISBOT_PROTECT_OVERLAY_CONFIG` 镜像同根（缺省 None）。
    pub protect_overlay_config: Option<PathBuf>,
}

impl std::fmt::Debug for WorkspaceBoundary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceBoundary")
            .field("root", &self.root)
            .field("restrict", &self.restrict)
            .field("extra_roots", &self.extra_roots)
            .field("read_extra_roots", &self.read_extra_roots)
            .field("editor_gate", &self.editor_gate.is_some())
            .field("goals_guard", &self.goals_guard.is_some())
            .field("protect_log_tree", &self.protect_log_tree)
            .field("protect_config_tree", &self.protect_config_tree)
            .field(
                "protect_overlay_config",
                &self.protect_overlay_config.is_some(),
            )
            .finish()
    }
}

impl WorkspaceBoundary {
    /// exec 族工作目录放行域判定（统一围栏，2026-12-23）——exec / run_script /
    /// run_checks / background_start / delegate_start 的 `cwd` 与 git 工具的
    /// `repo_root` 全部问本方法。**多根比对的唯一判定点**：放行域 =
    /// [`Self::root`] ∪ [`Self::extra_roots`]（项目会话扩展目录经
    /// extra_roots 并入，执行域与文件可写域永远同一份清单——清单接上、
    /// 判定自动跟上）。
    ///
    /// 刻意**不**做的事（等价承诺，改前先读）：
    /// - **不读 [`Self::restrict`]**——exec 族产线恒上膛（registry 硬编码
    ///   `restrict=true`，不随用户 config 开关回退，2026-11-10 事故语义），
    ///   开关归 [`crate::background_registry::resolve_cwd`] 的 `restrict` 参数；
    /// - **不认 [`Self::read_extra_roots`]**——只读根文件可读、工作目录不
    ///   放行（cwd 放行 = 可在该目录下执行命令，与「只读」语义冲突）；
    /// - **不做 protect 树 / goals_guard / overlay 判定**——那些闸只管文件
    ///   工具的写删族；`cwd=<workspace>/logs` 现行放行（exec 在 logs 下跑
    ///   命令今天就合法），搬用 protect 判定会把该形态变拒绝；
    /// - **不问 [`Self::editor_gate`]**——Full Access 开关闸是「界外可救」的
    ///   第二道，由 `resolve_cwd` 统一问：boundary 缺席的基线分支同样要问
    ///   开关，放进本方法会分叉成两条路径。
    ///
    /// `target` 须为绝对路径（相对 cwd 由调用方 join 根后再问）；双侧
    /// `canonicalize_for_compare` 归一，与 [`validate_workspace_path`] 同一套
    /// 防护（symlink escape / Windows 8.3 短名与大小写失配）。
    pub fn allows_cwd(&self, target: &Path) -> bool {
        let resolved = canonicalize_for_compare(target);
        if resolved.starts_with(canonicalize_for_compare(&self.root)) {
            return true;
        }
        self.extra_roots.iter().any(|extra| {
            // 空根跳过：空路径是任何路径的前缀，不跳过 = 整域放行。
            !extra.as_os_str().is_empty() && resolved.starts_with(canonicalize_for_compare(extra))
        })
    }
}

/// 校验 `path` 是否落在边界内，restrict 下返回**已解析形态**供后续 IO
/// 使用（BUG-20261204-038：S24 同款收编到活路径——校验过的就是打开的，
/// 消除「校验形态 ≠ IO 打开形态」表示漂移；restrict=false 恒等原始 join）。
///
/// 相对路径先 join 到边界根；双侧 `canonicalize_for_compare` 归一（防
/// symlink escape + Windows 8.3 短名/大小写失配误拒——RUNNER~1 家族），
/// 目标不存在时按最长存在祖先解析（write 新文件路径合法）。
///
/// 界外且 restrict 时，先问 editor 开关闸（`family` 决定读
/// 族/写删族口径，见 [`WorkspaceBoundary::editor_gate`]），闸放行即放；
/// 闸缺席或说拒 = 旧行为拒绝。
pub fn validate_workspace_path(
    path: &str,
    boundary: &WorkspaceBoundary,
    family: FenceOpFamily,
) -> Result<PathBuf, String> {
    let target = Path::new(path);
    let canonical = if target.is_absolute() {
        target.to_path_buf()
    } else {
        boundary.root.join(target)
    };
    // 审计面日志树保护：写删族落 `logs/` 子树 = 拒（restrict 短路之前，
    // protect_log_tree=true 的装配不随边界开关松动）。归一后按**首组件**
    // 精确比对（`logsfoo/` 不误伤；`logs/../x` 经 canonicalize_for_compare
    // 出栈成 `x` 天然放行——实际落点不在审计面；悬空 symlink 逃逸标记的
    // 前导 `..` 使 strip_prefix 失败、不命中本闸，由既有界外语义处理）。
    // `logs` 本身（delete_dir logs / create_dir logs\x）同拒。Windows 下
    // 首组件大小写折叠比对——NTFS 大小写不敏感（保留创建形态但同名同
    // 目录），`LOGS/security_audit_2099.log` 与 logs/ 是同一审计面，精确
    // 比对会被大写形态绕过（fs_watcher 忽略表 eq_ignore_ascii_case 同域
    // 先例）；Linux/macOS 大小写敏感是两个真不同目录，精确比对不误伤。
    if family.is_write_delete() && boundary.protect_log_tree {
        let resolved_guard = canonicalize_for_compare(&canonical);
        let ws_guard = canonicalize_for_compare(&boundary.root);
        if let Ok(rel) = resolved_guard.strip_prefix(&ws_guard) {
            let hits_log_tree = match rel.components().next() {
                Some(std::path::Component::Normal(name)) => {
                    #[cfg(windows)]
                    {
                        // BUG-20261220-014：先逐组件剥尾部点/空格再折叠——
                        // 缺席窗词法尾巴保留 `logs.` 变体，OS 打开归一落
                        // `logs\` 审计面，折叠比对被绕过。
                        nemesis_path::paths::normalize_win32_trailing_components(
                            &name.to_string_lossy(),
                        )
                        .eq_ignore_ascii_case("logs")
                    }
                    #[cfg(not(windows))]
                    {
                        name == std::ffi::OsStr::new("logs")
                    }
                }
                _ => false,
            };
            if hits_log_tree {
                return Err(format!(
                    "access denied: '{}' is inside the protected log tree (workspace/logs). \
                     Audit and log files are system-owned and must not be created, modified \
                     or deleted via tools; write your artifacts elsewhere.",
                    path
                ));
            }
        }
    }
    // 目标系统文件保护（D-Q3 创建者二分）：写删族在 restrict 短路**之前**
    // 检查——restrict=false 也保护人配目标（goal.md 是评估的单一真相源，
    // 不随边界开关松动）；读族放行。守卫裁决单一真相源在 nemesis-goals
    // gate::fence_denial；界外路径不归本守卫管（由 restrict/editor_gate
    // 既有语义处理）。
    if family.is_write_delete()
        && let Some(guard) = &boundary.goals_guard
    {
        let resolved_guard = canonicalize_for_compare(&canonical);
        let ws_guard = canonicalize_for_compare(&boundary.root);
        if let Ok(rel) = resolved_guard.strip_prefix(&ws_guard) {
            let rel_s = rel.to_string_lossy().replace('\\', "/");
            // BUG-20261220-014：Windows 先逐组件剥尾部点/空格再进 fence——
            // `goals./G1.goal.md` 首组件形态不中 head 折叠，OS 归一后落
            // goals 树（人配目标 = 评估单一真相源）；非 Windows 点敏感是
            // 真不同目录，原样传入不过匹配。
            #[cfg(windows)]
            let rel_s = nemesis_path::paths::normalize_win32_trailing_components(&rel_s);
            if let Some(reason) = guard(&rel_s) {
                return Err(reason);
            }
        }
    }
    // 实例治理配置树保护（BUG-20261213-049）：写删族落 `config/` 子树 =
    // 拒（restrict 短路之前，protect_config_tree=true 的装配不随边界开关
    // 松动、不受 editor_gate 旁路）。归一后按**首组件**精确比对（Windows
    // 大小写折叠，与 logs 树闸同款）——`configfoo/` 不误伤；`config/../x`
    // 经 canonicalize_for_compare 出栈成 `x` 天然放行（实际落点不在治理
    // 面）。`config` 本身（delete_dir config / create_dir config\x）同拒。
    // 威胁模型与合法修改面见 [`WorkspaceBoundary::protect_config_tree`]。
    if family.is_write_delete() && boundary.protect_config_tree {
        let resolved_guard = canonicalize_for_compare(&canonical);
        let ws_guard = canonicalize_for_compare(&boundary.root);
        if let Ok(rel) = resolved_guard.strip_prefix(&ws_guard) {
            let hits_config_tree = match rel.components().next() {
                Some(std::path::Component::Normal(name)) => {
                    #[cfg(windows)]
                    {
                        // BUG-20261220-014：同 logs 闸——`config.` 变体
                        // 缺席窗落 `config\` 治理面，剥尾后比对。
                        nemesis_path::paths::normalize_win32_trailing_components(
                            &name.to_string_lossy(),
                        )
                        .eq_ignore_ascii_case("config")
                    }
                    #[cfg(not(windows))]
                    {
                        name == std::ffi::OsStr::new("config")
                    }
                }
                _ => false,
            };
            if hits_config_tree {
                return Err(format!(
                    "access denied: '{}' is inside the protected config tree (workspace/config). \
                     Instance configuration (security policy, approval rules, lifecycle hooks, \
                     MCP servers, ...) governs this agent's own permissions and must not be \
                     created, modified or deleted via file tools; use the dedicated surfaces \
                     (hooks tool with approval, Dashboard settings, WSAPI/CLI) instead.",
                    path
                ));
            }
        }
    }
    // 项目独立配置档保护（2026-12-19 独立配置批）：写删族路径归一后命中
    // 受保护的 overlay config.json = 拒（restrict 短路之前，不随边界开关
    // 松动、不受 editor_gate 旁路——与 logs/config 两闸同族）。威胁模型与
    // 「精确文件比对非子树」的理由见 [`WorkspaceBoundary::protect_overlay_config`]。
    if family.is_write_delete()
        && let Some(overlay) = &boundary.protect_overlay_config
    {
        let resolved_guard = canonicalize_for_compare(&canonical);
        let resolved_overlay = canonicalize_for_compare(overlay);
        // BUG-20261220-004：Windows 折叠比对（NTFS 大小写不敏感——文件缺席
        // 窗口词法尾巴保留输入大小写，精确等值被 CONFIG.JSON 变体绕过，写出
        // 即 overlay 本体）；Linux/macOS 大小写敏感=两个真不同文件，精确比
        // 对不误伤。BUG-20261220-014：折叠前逐组件剥尾部点/空格——overlay
        // 惰性物化缺席窗 `config.json.` 词法不等值，OS 归一落 overlay 本体。
        let hits_overlay = if cfg!(windows) {
            let guard_norm = nemesis_path::paths::normalize_win32_trailing_components(
                &resolved_guard.to_string_lossy(),
            );
            let overlay_norm = nemesis_path::paths::normalize_win32_trailing_components(
                &resolved_overlay.to_string_lossy(),
            );
            guard_norm.eq_ignore_ascii_case(&overlay_norm)
        } else {
            resolved_guard == resolved_overlay
        };
        if hits_overlay {
            return Err(format!(
                "access denied: '{}' is the protected per-session config overlay. \
                 This file governs this session's own model/tier/behavior settings \
                 and must not be created, modified or deleted via file tools; \
                 ask the user to edit it instead.",
                path
            ));
        }
    }
    // 仓库内部树保护（A4，2026-12-18）：写删族路径落在任何 `.git` 组件
    // 下 = 拒（restrict 短路之前，**无条件不设开关**）。与 logs/config
    // 两闸的「装配声明制」刻意不同：那两棵树在项目 loop 上下文是合法项目
    // 内容（用户项目的 logs/、config/），故声明制；`.git` 在任何上下文
    // 都不是文件工具的合法写面——hooks/config/objects 是仓库元数据，合法
    // 修改面只有 git 工具与 exec（git 工具全链加固见 search_code.rs
    // run_git 的 core.fsmonitor/core.hooksPath 双 -c；exec 面另有 S31 词表
    // 与审批面）。威胁模型：write_file 写 `.git/hooks/pre-commit`（下个
    // commit 任意命令执行——「克隆即执行」的自装形态）、写 `.git/config`
    // 装 core.hooksPath/filter 驱动（绕执行体兜底，exec 面 git 不带 -c
    // 硬化时即点火）、delete/rename `.git` 毁仓库。组件级精确比对
    // （任意层级，对**归一后全路径**扫描——顺带覆盖 extra_roots 侧根）：
    // 嵌套仓库（vendor/lib/.git）同罩；`.github`/`.gitignore`/
    // `.gitattributes` 不是精确 `.git` 组件，不误伤；`x/../.git` 类假
    // 形态经 canonicalize_for_compare 出栈按实际落点判。Windows 大小写
    // 折叠（NTFS `.GIT` 与 `.git` 同目录）。
    if family.is_write_delete() {
        let resolved_guard = canonicalize_for_compare(&canonical);
        let hits_git = resolved_guard.components().any(|c| match c {
            std::path::Component::Normal(name) => {
                #[cfg(windows)]
                {
                    // BUG-20261220-014：`.git.` 变体（git init 前缺席窗）
                    // OS 归一落真 `.git`——hooks 预置 = 首次 commit 任意
                    // 命令执行；剥尾后比对。
                    nemesis_path::paths::normalize_win32_trailing_components(
                        &name.to_string_lossy(),
                    )
                    .eq_ignore_ascii_case(".git")
                }
                #[cfg(not(windows))]
                {
                    name == std::ffi::OsStr::new(".git")
                }
            }
            _ => false,
        });
        if hits_git {
            return Err(format!(
                "access denied: '{}' is inside a repository's .git tree. \
                 Git internals (hooks, config, objects, refs) must not be \
                 created, modified or deleted via file tools; use the git \
                 tool or shell git commands instead.",
                path
            ));
        }
    }
    if !boundary.restrict {
        return Ok(canonical);
    }
    let resolved = canonicalize_for_compare(&canonical);
    let ws = canonicalize_for_compare(&boundary.root);
    if resolved.starts_with(&ws) {
        // BUG-20261204-038：restrict 下返回已解析形态（S24 同款收编活路径）。
        return Ok(resolved);
    }
    // 附加放行根：与主根同一套 canonicalize 防护（symlink escape /
    // 8.3 短名 / 最长存在祖先），任一根命中即放行。
    for extra in &boundary.extra_roots {
        let extra_canon = canonicalize_for_compare(extra);
        if resolved.starts_with(&extra_canon) {
            return Ok(resolved);
        }
    }
    // 读族专属放行根：写删族不认（写删面零扩大——goal 系统⑤，项目会话
    // 重读主 workspace goals/ 目录专用）。防护与 extra_roots 同款。
    if !family.is_write_delete() {
        for extra in &boundary.read_extra_roots {
            let extra_canon = canonicalize_for_compare(extra);
            if resolved.starts_with(&extra_canon) {
                return Ok(resolved);
            }
        }
    }
    // editor 放行开关闸：传**归一后**路径（逃逸/8.3 形态
    // 按 evaluate 既有语义处理），判定与审批层 evaluate 同源。
    if let Some(gate) = &boundary.editor_gate
        && gate(&resolved.to_string_lossy(), family.is_write_delete())
    {
        return Ok(resolved);
    }
    Err(format!(
        "access denied: path '{}' {}",
        path, OUTSIDE_WORKSPACE_DENIAL_MARKER
    ))
}

/// `validate_workspace_path` 越界拒绝文案的稳定子串锚点（单一真相源）。
///
/// dispatch 侧 [`crate::r#loop::enrich_outside_workspace_denial`] 用此常量
/// 识别文件/搜索/读图/LSP 工具触碰围栏外路径的拒绝错误，并在存在项目级
/// `extra_dirs` 时附带允许访问的根目录清单。与 exec 族的
/// [`crate::loop_tools::CWD_DENIAL_MARKER`]（无 `"the"`，见
/// [`crate::loop_tools::cwd_denied_message`]）是**双锚点**——两族文案形态
/// 各自保留（exec 带中文解锁指引、fs 带 "the"），enrich 对两者同样附加
/// 清单（2026-12-24 拍板统一；2026-12-23 统一围栏后 exec 族判定本就同源
/// 认 `extra_dirs`，见 [`WorkspaceBoundary::allows_cwd`]）。
pub(crate) const OUTSIDE_WORKSPACE_DENIAL_MARKER: &str = "is outside the workspace";

/// A tool that writes content to a file on disk.
///
/// 可携带工作区边界（`with_boundary`，生产形态）；
/// `default()` 无界（基线注册 / 测试形态，行为同边界引入前）。
#[derive(Default)]
pub struct WriteFileTool {
    boundary: Option<Arc<WorkspaceBoundary>>,
    /// 知识库重定向（天工系统 v1）：同 [`ReadFileTool::knowledge`]。
    knowledge: Option<Arc<crate::knowledge::KnowledgeHandle>>,
}

impl WriteFileTool {
    /// 带工作区边界的生产形态。
    pub fn with_boundary(boundary: Arc<WorkspaceBoundary>) -> Self {
        Self {
            boundary: Some(boundary),
            knowledge: None,
        }
    }

    /// 知识库重定向接线（registry 生产形态注入；重复调用覆盖）。
    pub fn with_knowledge(
        mut self,
        knowledge: Option<Arc<crate::knowledge::KnowledgeHandle>>,
    ) -> Self {
        self.knowledge = knowledge;
        self
    }
}

#[async_trait]
impl Tool for WriteFileTool {
    fn description(&self) -> String {
        "Write content to a file".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to the file to write"
                },
                "content": {
                    "type": "string",
                    "description": "Content to write to the file"
                }
            },
            "required": ["path", "content"]
        })
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let (path, content) = extract_path_and_content(args)?;

        // 工作区边界（纵深防御，不单靠安全 8 层管线）+ 知识库重定向
        // （围栏前改写绝对路径 → 围栏 → 围栏后二次改写相对路径）。
        let path = resolve_tool_path_with_redirect(
            &path,
            self.boundary.as_deref(),
            FenceOpFamily::WriteDelete,
            self.knowledge.as_deref(),
        )?;

        // 覆盖保护——已存在文件先读旧内容（读取失败按新建处理，不挡
        // 写入），覆盖成功后附 unified diff。超大旧文件跳过 diff 读
        // （读侧内存闸同族，BUG-20261110-041：diff 只是展示面，不值得
        // 为它全量加载 GB 级旧文件——写入本身不受影响，与「读取失败按
        // 新建处理」语义一致）。
        let old_content = match tokio::fs::metadata(&path).await {
            Ok(meta) if meta.len() <= READ_FILE_MAX_BYTES => {
                tokio::fs::read_to_string(&path).await.ok()
            }
            _ => None,
        };

        // Create parent directories if needed.
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("Failed to create directories: {}", e))?;
        }

        // 原子写（BUG-20261116-010）：tmp+fsync+rename 替代裸直写——写中段
        // 进程死亡不再撕裂源文件；已存在文件保留权限位与 symlink 链。
        nemesis_utils::write_file_atomic_async(&path, content.as_bytes(), 0o644)
            .await
            .map_err(|e| format!("Failed to write file: {}", e))?;

        match old_content {
            Some(old) => {
                let diff = edit_hint::unified_diff(&path.to_string_lossy(), &old, &content);
                let mut out = format!(
                    "Successfully wrote {} bytes to {} (overwrote existing)",
                    content.len(),
                    path.display()
                );
                if !diff.is_empty() {
                    out.push_str(&format!("\n```diff\n{diff}\n```"));
                }
                Ok(out)
            }
            None => Ok(format!(
                "Successfully wrote {} bytes to {}",
                content.len(),
                path.display()
            )),
        }
    }

    fn preview(&self, args: &str) -> Option<FileChange> {
        let (path, _content) = extract_path_and_content(args).ok()?;
        // 重定向感知（第五轮横扫 2026-11-27）：存在性判定与声明路径都用
        // 解析后路径（镜像命中时 kind 如实反映镜像侧现状）；围栏拒 → None
        // （无基线可预览，BUG-20261127-048）。
        let path =
            preview_resolve_path(&path, self.boundary.as_deref(), self.knowledge.as_deref())?;
        let kind = if path.exists() {
            FileChangeKind::Modify
        } else {
            FileChangeKind::Create
        };
        Some(FileChange {
            path: path.to_string_lossy().to_string(),
            kind,
        })
    }
}

/// A tool that lists the contents of a directory.
///
/// FT：可携带工作区边界（同 [`ReadFileTool`] 注记）。知识库合并视图
/// （2026-12-04 用户拍板 A）：knowledge 在场且目录落 code_root 子树时，
/// 物理列表并入镜像同 rel 目录条目（本地缺席的名字补进，不打来源
/// 标记）——「以知识库为主」写恒镜像后 list 验证链自洽（写完 list
/// 看得到，不再误判写丢重写循环）；本地目录缺席但镜像有货（天工分层
/// 综合建的纯文档目录）= 列镜像条目而非 Directory not found。
/// knowledge=None 行为与引入前一致。
#[derive(Default)]
pub struct ListDirectoryTool {
    boundary: Option<Arc<WorkspaceBoundary>>,
    knowledge: Option<Arc<crate::knowledge::KnowledgeHandle>>,
}

impl ListDirectoryTool {
    /// 带工作区边界的生产形态。
    pub fn with_boundary(boundary: Arc<WorkspaceBoundary>) -> Self {
        Self {
            boundary: Some(boundary),
            knowledge: None,
        }
    }

    /// 知识库合并视图接线（registry 生产形态注入；重复调用覆盖）。
    pub fn with_knowledge(
        mut self,
        knowledge: Option<Arc<crate::knowledge::KnowledgeHandle>>,
    ) -> Self {
        self.knowledge = knowledge;
        self
    }
}

#[async_trait]
impl Tool for ListDirectoryTool {
    fn description(&self) -> String {
        "List files and directories in a path".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Path to list"
                }
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let path = extract_path(args)?;
        let path = resolve_tool_path(&path, self.boundary.as_deref(), FenceOpFamily::Read)?;

        if !path.exists() {
            // 纯镜像目录臂（2026-12-04 A）：本地目录缺席但镜像同 rel 目录
            // 有货（天工分层综合建的文档目录）→ 列镜像条目而非报错；镜像
            // 也空（含 knowledge=None / enabled=false / 子树外）→ 维持原
            // 报错文案逐字节不变。
            let mirror = match &self.knowledge {
                Some(k) => crate::knowledge::mirror_dir_missing_entries(
                    &path,
                    &std::collections::HashSet::new(),
                    &k.get(),
                ),
                None => Vec::new(),
            };
            if !mirror.is_empty() {
                let listing: Vec<String> = mirror
                    .into_iter()
                    .map(|(name, kind, size)| {
                        // kind 由 mirror 面给出（链接不透目标元数据）；
                        // link 无 size 段——与物理清单 [link] 行逐字节同形。
                        let size_part = if kind == "link" {
                            String::new()
                        } else {
                            format!(" ({} bytes)", size)
                        };
                        format!("{} [{}]{}", name, kind, size_part)
                    })
                    .collect();
                return Ok(listing.join("\n"));
            }
            return Err(format!("Directory not found: {}", path.display()));
        }

        if !path.is_dir() {
            return Err(format!("Path is not a directory: {}", path.display()));
        }

        let mut entries = tokio::fs::read_dir(path.clone())
            .await
            .map_err(|e| format!("Failed to read directory: {}", e))?;

        // BUG-20261212-088：组装帽（条目/字节双闸）——旧形态 read_dir
        // 循环无上限逐条 push，数十万条目目录（node_modules 根 / CI 临时
        // 目录 / WinSxS）一次性组装几十~几百 MB String；loop 层 prune
        // （8192）/spill 是**字符数事后闸**，作用在已完整进内存的结果上
        // ——截断救不了已进内存的（read_file 20MB 帽同理由在本位点
        // 成立；grep/read_file/exec 排水同族均有帽，本位点是残余）。
        // 超限诚实截断 + 尾注记。
        const MAX_LIST_ENTRIES: usize = 10_000;
        const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;
        let mut truncated = false;
        let mut total_bytes: usize = 0;

        let mut listing = Vec::new();
        let mut physical_names = std::collections::HashSet::new();
        while let Some(entry) = entries
            .next_entry()
            .await
            .map_err(|e| format!("Entry error: {}", e))?
        {
            let name = entry.file_name().to_string_lossy().to_string();
            // 链接条目标 [link] 不透目标元数据（BUG-20261204-028；
            // BUG-20261204-034 前提勘误）：DirEntry::metadata 是 lstat
            // 语义（**不**跟随链接，junction/dir-symlink 返回 reparse 点
            // 自身 is_dir=false len=0），界外目标 size/type 本就不经本清单
            // 泄漏——本修复的真实收益是形态修正：旧实现把链接错标成
            // `[file] (0 bytes)` 误导模型选型。[link] 标签保持，理由换真。
            // file_type() 不穿越链接，判定用链接自身形态。
            let file_type = entry
                .file_type()
                .await
                .map_err(|e| format!("Entry error: {}", e))?;
            let (type_tag, size) = if file_type.is_symlink() {
                ("link".to_string(), None)
            } else {
                let metadata = entry
                    .metadata()
                    .await
                    .map_err(|e| format!("Metadata error: {}", e))?;
                let tag = if metadata.is_dir() { "dir" } else { "file" };
                (tag.to_string(), Some(metadata.len()))
            };
            let size_part = size.map(|s| format!(" ({} bytes)", s)).unwrap_or_default();
            // 知识库合并视图（2026-12-04 A）：物理在场的名字（含 link 形态
            // ——名字已被本地面占住）不让镜像同名条目重复出现。
            physical_names.insert(name.clone());
            let line = format!("{} [{}]{}", name, type_tag, size_part);
            total_bytes += line.len() + 1;
            listing.push(line);
            if listing.len() >= MAX_LIST_ENTRIES || total_bytes >= MAX_LIST_BYTES {
                truncated = true;
                break;
            }
        }
        // 知识库合并视图（2026-12-04 A）：镜像同 rel 目录条目中本地缺席
        // 的名字补进（物理目录存在时的合并臂；纯镜像目录见上方早退分支）。
        // kind 直用镜像面结果（链接标 [link] 无 size——与上方物理行同形）。
        if let Some(k) = &self.knowledge {
            for (name, kind, size) in
                crate::knowledge::mirror_dir_missing_entries(&path, &physical_names, &k.get())
            {
                let size_part = if kind == "link" {
                    String::new()
                } else {
                    format!(" ({} bytes)", size)
                };
                let line = format!("{} [{}]{}", name, kind, size_part);
                total_bytes += line.len() + 1;
                listing.push(line);
                // BUG-20261212-088：镜像臂同受组装帽（truncate 时剩余镜像
                // 条目诚实放弃）。
                if listing.len() >= MAX_LIST_ENTRIES || total_bytes >= MAX_LIST_BYTES {
                    truncated = true;
                    break;
                }
            }
        }

        if listing.is_empty() {
            Ok("(empty directory)".to_string())
        } else {
            // 确定性输出序：listing 是给 LLM 的目录清单（模型
            // 可能按位置取第一个条目跟进操作），而 read_dir 顺序是平台实现
            // 细节（NTFS 字典序 vs ext4 哈希序）——与 filesystem.rs /
            // guest/tools.rs / security middleware 的同语义实现保持一致，
            // 按名字排序。
            listing.sort();
            let mut out = listing.join("\n");
            if truncated {
                out.push_str(&format!(
                    "\n[list truncated: 目录条目超过组装上限（{MAX_LIST_ENTRIES} 条 / \
                     {MAX_LIST_BYTES} 字节）——只含前缀，请用更精确的子目录路径或 grep]"
                ));
            }
            Ok(out)
        }
    }

    fn is_read_only(&self) -> bool {
        true
    }
}

/// Extract a file path from tool arguments (JSON).
///
/// Expects either a JSON object with a "path" field, or treats the entire
/// string as a path if JSON parsing fails.
pub(super) fn extract_path(args: &str) -> Result<String, String> {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(args) {
        if let Some(path) = val.get("path").and_then(|v| v.as_str()) {
            return Ok(path.to_string());
        }
        return Err("Missing 'path' field in arguments".to_string());
    }
    // Fallback: treat raw args as path.
    Ok(args.trim().to_string())
}

/// Extract optional `offset`/`limit` (non-negative integers) from read_file
/// arguments. Returns `Ok((None, None))` when neither is present (legacy
/// full-read path) and when args are not JSON at all (raw-path fallback).
/// Validation errors are explicit so a malformed value is never silently
/// ignored (args_validator would catch type errors first, but this tool is
/// also callable via paths that bypass it).
pub(super) fn extract_offset_limit(args: &str) -> Result<(Option<usize>, Option<usize>), String> {
    let val: serde_json::Value = match serde_json::from_str(args) {
        Ok(v) => v,
        Err(_) => return Ok((None, None)),
    };
    let parse = |name: &str| -> Result<Option<usize>, String> {
        match val.get(name) {
            None | Some(serde_json::Value::Null) => Ok(None),
            Some(v) => {
                let n = v
                    .as_u64()
                    .ok_or_else(|| format!("'{name}' must be a non-negative integer, got: {v}"))?;
                Ok(Some(n as usize))
            }
        }
    };
    let offset = parse("offset")?;
    let limit = parse("limit")?;
    if limit == Some(0) {
        return Err("'limit' must be a positive integer (got 0)".to_string());
    }
    Ok((offset, limit))
}

/// Extract path and content from tool arguments (JSON).
///
/// Expects a JSON object with "path" and "content" fields.
pub(super) fn extract_path_and_content(args: &str) -> Result<(String, String), String> {
    let val: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("Invalid JSON arguments: {}", e))?;

    let path = val
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'path' field")?
        .to_string();

    let content = val
        .get("content")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'content' field")?
        .to_string();

    Ok((path, content))
}

/// Extract path, old_text, and new_text from tool arguments (JSON).
///
/// Expects a JSON object with "path", "old_text", and "new_text" fields.
/// `replace_all` is optional and defaults to false.
pub(super) fn extract_edit_args(args: &str) -> Result<(String, String, String, bool), String> {
    let val: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("Invalid JSON arguments: {}", e))?;

    let path = val
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'path' field")?
        .to_string();

    let old_text = val
        .get("old_text")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'old_text' field")?
        .to_string();

    let new_text = val
        .get("new_text")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'new_text' field")?
        .to_string();

    let replace_all = val
        .get("replace_all")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    Ok((path, old_text, new_text, replace_all))
}

/// 单条编辑替换决策的**单一真相源**（纯函数）——
/// `edit_file`与 `multiedit`共用同一套匹配语义：多命中
/// 歧义提示 → 全量替换 → 五级模糊级联。错误文案与历史 edit_file
/// 行为逐字一致（测试锁死）。
pub(crate) struct EditOutcome {
    pub new_content: String,
    /// old_text 在原文中的出现次数（`replace_all` 计数文案用；级联命中
    /// 路径恒 0——级联的命中语义由 level 名承载）。
    pub occurrences: usize,
    /// 级联命中级名（exact 命中为 None）。
    pub cascade_level: Option<&'static str>,
}

/// 对 `content` 应用一条替换决策。`path_disp` 仅用于错误文案。
pub(crate) fn apply_edit_to_content(
    content: &str,
    old_text: &str,
    new_text: &str,
    replace_all: bool,
    path_disp: &str,
) -> Result<EditOutcome, String> {
    // 空 old_text 无锚（BUG-20261224-010）：`matches("")` 按字符边界计数
    // （非空文件 = chars+1 处），单处替换走 replacen 前插、replace_all 走
    // replace 全位交错损毁文件。级联层同判词（edit_replacers「空/全空白
    // old 无锚可依」）先落地，exact 臂漏挂同款闸。只拒 is_empty 不拒
    // trim-empty——纯空白 old（空格→制表符替换）是合法锚。
    if old_text.is_empty() {
        return Err(format!(
            "old_text must not be empty: there is no anchor text to locate \
             the replacement in {}",
            path_disp
        ));
    }
    let count = content.matches(old_text).count();
    if count > 1 && !replace_all {
        let lines = edit_hint::match_line_numbers(content, old_text);
        return Err(format!(
            "old_text appears {} times in {} (at lines {:?}). Provide more \
             surrounding context to make it unique, or use replace_all=true to \
             replace every occurrence",
            count, path_disp, lines
        ));
    }

    if count == 0 {
        if replace_all {
            return Err(format!(
                "old_text not found in {}. {}",
                path_disp,
                edit_hint::build_not_found_hint(content, old_text)
            ));
        }
        // exact 未命中且非 replace_all → 五级模糊替换级联。replace_all 不进
        // 级联：模糊命中位置内容各不相同，"全部替换"语义无法推广。
        return match edit_replacers::cascade_replace(content, old_text, new_text) {
            Ok(m) => Ok(EditOutcome {
                new_content: m.content,
                occurrences: 0,
                cascade_level: Some(m.level),
            }),
            Err(edit_replacers::CascadeError::Ambiguous(msg)) => Err(msg),
            Err(edit_replacers::CascadeError::NoMatch { span_note }) => {
                let mut msg = format!("old_text not found in {}. ", path_disp);
                if let Some(note) = span_note {
                    msg.push_str(&note);
                }
                msg.push_str(&edit_hint::build_not_found_hint(content, old_text));
                Err(msg)
            }
        };
    }

    // replace_all=true → 全部替换。注意 Rust 语义：`replacen(…, 0)` 是
    // 「最多换 0 处」（什么都不换）而非全量——全量是 `str::replace`
    // （实施计划该处笔误，已按核实现修订）。
    let new_content = if replace_all {
        content.replace(old_text, new_text)
    } else {
        content.replacen(old_text, new_text, 1)
    };
    Ok(EditOutcome {
        new_content,
        occurrences: count,
        cascade_level: None,
    })
}

/// A tool that edits a file — action-discriminated（2026-11-06 二合一收编）：
///
/// - `action = "edit"`（缺省，兼容旧调用形态）：精确替换 old_text →
///   new_text。By default old_text must occur exactly once;
///   `replace_all=true` replaces every occurrence.
/// - `action = "append"`：把 content 追加到文件末尾（旧 `append_file`
///   工具收编，执行逻辑逐字节搬运——create 缺失父目录 + append 模式打开 +
///   flush）。
///
/// 可携带工作区边界（`with_boundary`，生产形态）；
/// `default()` 无界（基线注册 / 测试形态，行为同边界引入前）。
#[derive(Default)]
pub struct EditFileTool {
    boundary: Option<Arc<WorkspaceBoundary>>,
    /// 知识库重定向（天工系统 v1）：同 [`ReadFileTool::knowledge`]；
    /// edit/append 两分支均接线。
    knowledge: Option<Arc<crate::knowledge::KnowledgeHandle>>,
}

impl EditFileTool {
    /// 带工作区边界的生产形态。
    pub fn with_boundary(boundary: Arc<WorkspaceBoundary>) -> Self {
        Self {
            boundary: Some(boundary),
            knowledge: None,
        }
    }

    /// 知识库重定向接线（registry 生产形态注入；重复调用覆盖）。
    pub fn with_knowledge(
        mut self,
        knowledge: Option<Arc<crate::knowledge::KnowledgeHandle>>,
    ) -> Self {
        self.knowledge = knowledge;
        self
    }
}

#[async_trait]
impl Tool for EditFileTool {
    fn description(&self) -> String {
        "Edit a file on disk. action=\"edit\" (default): replace old_text with new_text — by default old_text must occur exactly once, set replace_all=true to replace every occurrence. action=\"append\": append content to the end of the file (creating it if missing).".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Path to the file to edit"},
                "action": {"type": "string", "enum": ["edit", "append"], "description": "Which edit mode to use. Default: edit."},
                "old_text": {"type": "string", "description": "(action=edit) Exact text to find and replace"},
                "new_text": {"type": "string", "description": "(action=edit) Replacement text"},
                "replace_all": {"type": "boolean", "description": "(action=edit) Replace every occurrence of old_text instead of requiring a unique match (default: false)"},
                "content": {"type": "string", "description": "(action=append) Content to append to the end of the file"}
            },
            "required": ["path"]
        })
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        // action 判别（缺省 = edit，旧调用形态 {path, old_text, new_text}
        // 逐字节兼容——旧 schema required 三字段，此处以显式校验补位）。
        let val: serde_json::Value =
            serde_json::from_str(args).map_err(|e| format!("Invalid JSON arguments: {}", e))?;
        let action = val.get("action").and_then(|v| v.as_str()).unwrap_or("edit");
        match action {
            "edit" => self.execute_edit(args).await,
            "append" => self.execute_append(args).await,
            other => Err(format!(
                "unknown action '{other}' — expected 'edit' or 'append'"
            )),
        }
    }

    fn preview(&self, args: &str) -> Option<FileChange> {
        let val: serde_json::Value = serde_json::from_str(args).ok()?;
        let path = val.get("path")?.as_str()?.to_string();
        // 重定向感知（第五轮横扫 2026-11-27）：同 write_file——声明路径
        // 必须是 execute 的落盘路径（镜像）；围栏拒 → None（同
        // BUG-20261127-048）。
        let path =
            preview_resolve_path(&path, self.boundary.as_deref(), self.knowledge.as_deref())?;
        let action = val.get("action").and_then(|v| v.as_str()).unwrap_or("edit");
        let kind = if action == "append" {
            // append 分支允许目标不存在（create=true），按存在性如实申报。
            if path.exists() {
                FileChangeKind::Modify
            } else {
                FileChangeKind::Create
            }
        } else {
            // edit 分支要求文件已存在（execute errors otherwise）。
            FileChangeKind::Modify
        };
        Some(FileChange {
            path: path.to_string_lossy().to_string(),
            kind,
        })
    }
}

impl EditFileTool {
    /// action=edit（旧 EditFileTool::execute 原样搬运，行为零变更）。
    async fn execute_edit(&self, args: &str) -> Result<String, String> {
        let (declared_path, old_text, new_text, replace_all) = extract_edit_args(args)?;

        // 工作区边界（纵深防御，不单靠安全 8 层管线）+ 知识库重定向
        // （同 write_file 双段链）。
        let path = resolve_tool_path_with_redirect(
            &declared_path,
            self.boundary.as_deref(),
            FenceOpFamily::WriteDelete,
            self.knowledge.as_deref(),
        )?;
        let path = Path::new(&path);

        if !path.exists() {
            // 毛边提示（2026-12-07 发现②）：镜像缺席但本地旧副本在场——
            // 「以知识库为主」写恒镜像、本地永不落笔，edit 无从改起。
            // 指引 write_file 在镜像侧首次创建，而不是让模型对着
            // 裸 File not found 误判文件丢失。
            let mut msg = format!("File not found: {}", path.display());
            // knowledge=None 时无重定向发生（local==path）→ 提示自然不触发。
            if let Ok(local) = resolve_tool_path(
                &declared_path,
                self.boundary.as_deref(),
                FenceOpFamily::WriteDelete,
            ) && local != path
                && local.exists()
            {
                msg.push_str(&format!(
                    "\n（本地旧副本 {} 在场，但知识库镜像缺席——知识库启用时写入恒落镜像侧：首次请用 write_file 在镜像路径 {} 创建文件。）",
                    local.display(),
                    path.display()
                ));
            }
            return Err(msg);
        }

        // 读侧内存闸（同 read_file，BUG-20261110-041）：编辑语义必须
        // 全量加载后做字符串替换，超帽文件直接拒绝并指引字节口径工具。
        let meta = tokio::fs::metadata(path)
            .await
            .map_err(|e| format!("Failed to stat file: {}", e))?;
        if meta.len() > READ_FILE_MAX_BYTES {
            return Err(format!(
                "File too large for edit_file: {} bytes (cap 20MB). Editing requires loading the whole file — use exec with byte-level tools instead (sed/perl), e.g. `exec sed -i 's/old/new/g' \"{}\"`",
                meta.len(),
                path.display()
            ));
        }

        let content = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| format!("Failed to read file: {}", e))?;

        // // 匹配语义已抽出为 [`apply_edit_to_content`]（起与
        // multiedit 共用统一定义）；此处只做 IO 与回执组装。
        let outcome = apply_edit_to_content(
            &content,
            &old_text,
            &new_text,
            replace_all,
            &path.to_string_lossy(),
        )?;

        // 原子写（BUG-20261116-010）：同 write_file——编辑结果经 tmp+rename 落盘。
        nemesis_utils::write_file_atomic_async(path, outcome.new_content.as_bytes(), 0o644)
            .await
            .map_err(|e| format!("Failed to write file: {}", e))?;

        // 成功回 unified diff（模型自检 + 前端渲染 +
        // 审计可读；超长回退统计摘要，全量语义由 loop 层 spill 兜底）。
        let diff = edit_hint::unified_diff(&path.to_string_lossy(), &content, &outcome.new_content);
        // replace_all 在头部报替换计数（count>=1 恒成立——0 已被 not-found
        // 拦截；无差异时也报计数，诚实反映发生了什么）。
        let header = if let Some(level) = outcome.cascade_level {
            format!("File edited: {} (matched via {})", path.display(), level)
        } else if replace_all {
            format!(
                "File edited: {} ({} occurrences replaced)",
                path.display(),
                outcome.occurrences
            )
        } else {
            format!("File edited: {}", path.display())
        };
        if diff.is_empty() {
            return Ok(header);
        }
        Ok(format!("{}\n```diff\n{}```", header, diff))
    }

    /// action=append（旧 AppendFileTool::execute 原样搬运，行为零变更）。
    async fn execute_append(&self, args: &str) -> Result<String, String> {
        let (path, content) = extract_path_and_content(args)?;

        // A5（2026-09-04）：工作区边界（纵深防御，不单靠安全 8 层管线）
        // + 知识库重定向（同 write_file 双段链）。
        let path = resolve_tool_path_with_redirect(
            &path,
            self.boundary.as_deref(),
            FenceOpFamily::WriteDelete,
            self.knowledge.as_deref(),
        )?;
        let path = path.as_path();

        // Create parent directories if needed.
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("Failed to create directories: {}", e))?;
        }

        // Use OpenOptions for append mode.
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .await
            .map_err(|e| format!("Failed to open file: {}", e))?;

        file.write_all(content.as_bytes())
            .await
            .map_err(|e| format!("Failed to append to file: {}", e))?;
        // tokio fs::File 的 write_all 只提交到后台任务，不 flush 则数据可能
        // 尚未写入文件（drop 不等待未完成 IO）。
        file.flush()
            .await
            .map_err(|e| format!("Failed to flush file: {}", e))?;

        Ok(format!(
            "Appended {} bytes to {}",
            content.len(),
            path.display()
        ))
    }
}

/// multiedit 批量编辑——`edits: [{path, old_text,
/// new_text, replace_all?},...]`，**原子性**：全部编辑先在内存完成（同
/// 文件多条编辑按序累积生效），任一失败则整批不落盘并回灌首个失败详情 +
/// 逐条状态清单；全部成功才统一写盘（只写内容实际变化的文件），逐文件
/// 回 unified diff。匹配语义与 `edit_file` 共用 [`apply_edit_to_content`]
/// 统一定义。同文件判定分两段：exact 路径快路径命中后，变体拼写
/// （`.\x`、`sub/../sub/x`、Windows 大小写等）按
/// [`nemesis_path::paths::canonicalize_for_compare`] FS 级同一性键并桶——
/// 否则两桶各自从盘上原文起步，写盘阶段后写覆盖先编辑（静默丢编辑，
/// BUG-20261202-031）。
///
/// 同款边界形态：`with_boundary` 生产 / `default()` 基线。
#[derive(Default)]
pub struct MultiEditTool {
    boundary: Option<Arc<WorkspaceBoundary>>,
    /// 知识库重定向（天工系统 v1）：同 [`ReadFileTool::knowledge`]；
    /// 逐条 edit 接线（原子性不变——重定向发生在内存工作区收集前）。
    knowledge: Option<Arc<crate::knowledge::KnowledgeHandle>>,
}

/// 一条批量编辑条目（schema 校验后的形态）。
struct MultiEditEntry {
    path: String,
    old_text: String,
    new_text: String,
    replace_all: bool,
}

/// 解析 multiedit args：`edits` 必须是非空数组，每条必须带字符串
/// `path`/`old_text`/`new_text`（`replace_all` 可选布尔）。
fn extract_multiedit_args(args: &str) -> Result<Vec<MultiEditEntry>, String> {
    let val: serde_json::Value =
        serde_json::from_str(args).map_err(|e| format!("Invalid JSON args: {}", e))?;
    let arr = val
        .get("edits")
        .and_then(|v| v.as_array())
        .ok_or("Missing 'edits' field (must be a non-empty array)")?;
    if arr.is_empty() {
        return Err("'edits' must be a non-empty array".to_string());
    }
    arr.iter()
        .enumerate()
        .map(|(i, e)| {
            let need = |k: &str| {
                e.get(k)
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .ok_or_else(|| format!("edits[{}]: missing string field '{}'", i, k))
            };
            Ok(MultiEditEntry {
                path: need("path")?,
                old_text: need("old_text")?,
                new_text: need("new_text")?,
                replace_all: e
                    .get("replace_all")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
            })
        })
        .collect()
}

impl MultiEditTool {
    /// 带工作区边界的生产形态。
    pub fn with_boundary(boundary: Arc<WorkspaceBoundary>) -> Self {
        Self {
            boundary: Some(boundary),
            knowledge: None,
        }
    }

    /// 知识库重定向接线（registry 生产形态注入；重复调用覆盖）。
    pub fn with_knowledge(
        mut self,
        knowledge: Option<Arc<crate::knowledge::KnowledgeHandle>>,
    ) -> Self {
        self.knowledge = knowledge;
        self
    }
}

#[async_trait]
impl Tool for MultiEditTool {
    fn description(&self) -> String {
        "Apply multiple text replacements across one or more files in a single \
         atomic operation. All edits are applied in memory first; if any edit \
         fails, nothing is written to disk. Multiple edits to the same file are \
         applied sequentially (later edits see earlier results)."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "edits": {
                    "type": "array",
                    "description": "Edits to apply atomically",
                    "items": {
                        "type": "object",
                        "properties": {
                            "path": {"type": "string", "description": "Path to the file to edit"},
                            "old_text": {"type": "string", "description": "Exact text to find and replace"},
                            "new_text": {"type": "string", "description": "Replacement text"},
                            "replace_all": {"type": "boolean", "description": "Replace every occurrence of old_text (default: false)"}
                        },
                        "required": ["path", "old_text", "new_text"]
                    }
                }
            },
            "required": ["edits"]
        })
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let edits = extract_multiedit_args(args)?;
        let total = edits.len();

        // 内存工作区：path → (原文, 当前内容, 已应用条数, 级联名)。
        // 同一文件的多条编辑按序累积（后者看到前者的结果）。
        struct MemFile {
            path: PathBuf,
            /// 分组键 = canonicalize_for_compare（FS 级同一性单一真相源，
            /// BUG-20261202-031）：同物理文件的多形态路径（`./x`、`sub/../x`
            /// 词法变体、Windows 大小写变体、symlink 直达 vs 穿链）必须合并
            /// 进同一内存缓冲——按原始 vpath 词法分组会让两桶各自从盘上原文
            /// 起步，写盘阶段后写覆盖先编辑（静默丢编辑，两条目均假报 ok）。
            key: PathBuf,
            original: String,
            current: String,
            edits_applied: usize,
            levels: Vec<&'static str>,
        }
        let mut files: Vec<MemFile> = Vec::new();
        let mut statuses: Vec<String> = Vec::with_capacity(total);

        for (i, e) in edits.iter().enumerate() {
            let label = format!("edit {}/{}", i + 1, total);
            // 工作区边界（纵深防御，与 edit_file 同源校验）+ 知识库
            // 重定向（同 edit_file 双段链）。
            let vpath = match resolve_tool_path_with_redirect(
                &e.path,
                self.boundary.as_deref(),
                FenceOpFamily::WriteDelete,
                self.knowledge.as_deref(),
            ) {
                Ok(p) => p,
                Err(m) => {
                    statuses.push(format!("  {}. {} — FAILED: {}", i + 1, e.path, m));
                    return Err(format!(
                        "multiedit aborted at {}: {}\n\nNo files were \
                             modified. Edit status:\n{}",
                        label,
                        m,
                        statuses.join("\n")
                    ));
                }
            };
            let idx = match files.iter().position(|f| f.path == vpath) {
                Some(i) => i,
                None => {
                    if !vpath.exists() {
                        let m = format!("File not found: {}", vpath.display());
                        statuses.push(format!("  {}. {} — FAILED: {}", i + 1, e.path, m));
                        return Err(format!(
                            "multiedit aborted at {}: {}\n\nNo files were \
                             modified. Edit status:\n{}",
                            label,
                            m,
                            statuses.join("\n")
                        ));
                    }
                    // 变体拼写并桶（BUG-20261202-031）：exact 拼写未命中但
                    // FS 级同一（canonicalize_for_compare 键相同）→ 并入既有
                    // 缓冲（不重读盘上原文——后者必须看到前者已应用的内存
                    // 结果，重读会静默丢先前者编辑）。
                    let key = nemesis_path::paths::canonicalize_for_compare(&vpath);
                    match files.iter().position(|f| f.key == key) {
                        Some(i) => i,
                        None => {
                            // 读侧内存闸（同 read_file，BUG-20261110-041）：编辑
                            // 语义要求全量加载，超帽文件拒绝整批（原子性不变——
                            // 与 File not found 同款 FAILED 状态 + abort）。
                            let mlen = tokio::fs::metadata(&vpath).await.map(|m| m.len());
                            if let Ok(len) = mlen
                                && len > READ_FILE_MAX_BYTES
                            {
                                let m = format!(
                                    "File too large for multiedit: {} bytes (cap 20MB) — use exec with byte-level tools (sed/perl)",
                                    len
                                );
                                statuses.push(format!("  {}. {} — FAILED: {}", i + 1, e.path, m));
                                return Err(format!(
                                    "multiedit aborted at {}: {}\n\nNo files were \
                                     modified. Edit status:\n{}",
                                    label,
                                    m,
                                    statuses.join("\n")
                                ));
                            }
                            let content = match tokio::fs::read_to_string(&vpath).await {
                                Ok(c) => c,
                                Err(err) => {
                                    let m = format!("Failed to read {}: {}", vpath.display(), err);
                                    statuses.push(format!(
                                        "  {}. {} — FAILED: {}",
                                        i + 1,
                                        e.path,
                                        m
                                    ));
                                    return Err(format!(
                                        "multiedit aborted at {}: {}\n\nNo files were \
                                         modified. Edit status:\n{}",
                                        label,
                                        m,
                                        statuses.join("\n")
                                    ));
                                }
                            };
                            files.push(MemFile {
                                path: vpath,
                                key,
                                original: content.clone(),
                                current: content,
                                edits_applied: 0,
                                levels: Vec::new(),
                            });
                            files.len() - 1
                        }
                    }
                }
            };
            // 匹配语义单一真相源（与 edit_file 同函数）；失败整批中止。
            match apply_edit_to_content(
                &files[idx].current,
                &e.old_text,
                &e.new_text,
                e.replace_all,
                &files[idx].path.to_string_lossy(),
            ) {
                Ok(outcome) => {
                    if let Some(level) = outcome.cascade_level {
                        files[idx].levels.push(level);
                    }
                    files[idx].current = outcome.new_content;
                    files[idx].edits_applied += 1;
                    statuses.push(format!("  {}. {} — ok", i + 1, e.path));
                }
                Err(m) => {
                    statuses.push(format!("  {}. {} — FAILED: {}", i + 1, e.path, m));
                    return Err(format!(
                        "multiedit aborted at {}: {}\n\nNo files were modified. \
                         Edit status:\n{}",
                        label,
                        m,
                        statuses.join("\n")
                    ));
                }
            }
        }

        // 全部成功 → 统一写盘（只写内容实际变化的文件，避免无谓 mtime）。
        let mut written: Vec<String> = Vec::new();
        for f in &files {
            if f.current == f.original {
                continue;
            }
            // 原子写（BUG-20261116-010）：multiedit 统一写盘逐文件 tmp+rename。
            if let Err(err) =
                nemesis_utils::write_file_atomic_async(&f.path, f.current.as_bytes(), 0o644).await
            {
                // 磁盘写阶段失败无跨文件事务——诚实报告已写清单。
                return Err(format!(
                    "multiedit write failed on {}: {}. Files already written: {}",
                    f.path.display(),
                    err,
                    if written.is_empty() {
                        "(none)".to_string()
                    } else {
                        written.join(", ")
                    }
                ));
            }
            written.push(f.path.to_string_lossy().to_string());
        }

        // 回执：总数 + 逐文件 diff 汇总。
        let mut out = format!(
            "Multiedit complete: {} edit(s) across {} file(s).",
            total,
            files.len()
        );
        for f in &files {
            out.push_str(&format!(
                "\n\n── {} ({} edit(s)",
                f.path.display(),
                f.edits_applied
            ));
            if !f.levels.is_empty() {
                out.push_str(&format!(", matched via {}", f.levels.join(", ")));
            }
            out.push(')');
            let diff = edit_hint::unified_diff(&f.path.to_string_lossy(), &f.original, &f.current);
            if diff.is_empty() {
                out.push_str("\n(no change)");
            } else {
                out.push_str(&format!("\n```diff\n{}```", diff));
            }
        }
        Ok(out)
    }

    fn preview(&self, _args: &str) -> Option<FileChange> {
        // multiedit 的 checkpoint 预检走 [`Tool::preview_all`]（多文件）；
        // 单点 `preview` 无从选代表文件，诚实返回 None。
        None
    }

    fn preview_all(&self, args: &str) -> Vec<FileChange> {
        let Ok(edits) = extract_multiedit_args(args) else {
            return Vec::new();
        };
        // 重定向感知（第五轮横扫 2026-11-27）：与 execute 的内存工作区
        // 同键——去重按解析后路径（同一文件经不同形态路径两次声明只
        // 快照一次）。
        let mut seen = std::collections::HashSet::new();
        edits
            .into_iter()
            .filter_map(|e| {
                // 围栏拒 → None → 该 edit 丢弃不快照（BUG-20261127-048，
                // 同 write/edit：必死的写无基线）。
                let resolved = preview_resolve_path(
                    &e.path,
                    self.boundary.as_deref(),
                    self.knowledge.as_deref(),
                )?;
                seen.insert(resolved.clone()).then_some(FileChange {
                    path: resolved.to_string_lossy().to_string(),
                    kind: FileChangeKind::Modify,
                })
            })
            .collect()
    }
}

/// A tool that deletes a file from disk.
///
/// FT：可携带工作区边界（同 [`ReadFileTool`] 注记）——删除是
/// 破坏性操作，restrict=true 时工作区外路径必须有第二道闸（纵深防御）。
#[derive(Default)]
pub struct DeleteFileTool {
    boundary: Option<Arc<WorkspaceBoundary>>,
}

impl DeleteFileTool {
    /// 带工作区边界的生产形态。
    pub fn with_boundary(boundary: Arc<WorkspaceBoundary>) -> Self {
        Self {
            boundary: Some(boundary),
        }
    }
}

#[async_trait]
impl Tool for DeleteFileTool {
    fn description(&self) -> String {
        "Delete a file".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type":"object","properties":{"path":{"type":"string","description":"Path to the file to delete"}},"required":["path"]})
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let path = extract_path(args)?;
        let path = resolve_tool_path(&path, self.boundary.as_deref(), FenceOpFamily::WriteDelete)?;

        if !path.exists() {
            return Err(format!("File not found: {}", path.display()));
        }

        if path.is_dir() {
            return Err(format!(
                "Path is a directory, not a file: {}",
                path.display()
            ));
        }

        // 韧性删除（同 DeleteDirTool；3789f815 只补了目录侧，文件侧漏网）：
        // Defender/索引器瞬时句柄是常态，单发失败 = 对模型假报错；
        // spawn_blocking 装同步重试内核（最坏 ~4.4s，不占 async worker）。
        // 重试变体把 NotFound 吞成成功——「删不存在文件要报错」的语义
        // 由前置存在性检查保留（nemesis-tools 同款注记）。
        let retry_path = path.clone();
        tokio::task::spawn_blocking(move || nemesis_utils::fsutil::remove_file_retry(&retry_path))
            .await
            .map_err(|e| format!("Failed to delete file: {e}"))?
            .map_err(|e| format!("Failed to delete file: {}", e))?;

        Ok(format!("Deleted file: {}", path.display()))
    }

    fn preview(&self, args: &str) -> Option<FileChange> {
        let path = extract_path(args).ok()?;
        // 围栏/存在性对齐（BUG-20261224-009）：preview 必须 mirror execute 的
        // 失败面。039 横扫判词「Delete 免疫」只覆盖 Create 误报形态，围栏维度
        // 漏审——界外路径（围栏必拒）照样 Some 会让 checkpoint 把界外文件全文
        // 读进 turn 快照（safe_path 对绝对路径不设防；logs/checkpoints 读族
        // 不设围栏 = agent 可回读，构成围栏读侧旁路），rewind 还原臂不设围栏
        // 又把内容写回界外（BUG-20261127-048 契约：围栏必死的操作不许预览
        // 基线）。execute 的早退失败点（不存在 / 是目录）同样不会发生删除。
        // 删除不做知识库重定向（execute 同款 resolve_tool_path），声明路径与
        // execute 所见一致；FileChange.path 保持裸 args 形态（039 设计注记：
        // checkpoint 记录 / 消息↔文件映射消费语义不变）。
        let resolved =
            resolve_tool_path(&path, self.boundary.as_deref(), FenceOpFamily::WriteDelete).ok()?;
        if !resolved.is_file() {
            // execute 要求存在且非目录，否则报错不删——无基线可预览。
            return None;
        }
        Some(FileChange {
            path,
            kind: FileChangeKind::Delete,
        })
    }
}

/// A tool that creates a directory (and all parent directories).
///
/// FT：可携带工作区边界（同 [`ReadFileTool`] 注记）。
#[derive(Default)]
pub struct CreateDirTool {
    boundary: Option<Arc<WorkspaceBoundary>>,
}

impl CreateDirTool {
    /// 带工作区边界的生产形态。
    pub fn with_boundary(boundary: Arc<WorkspaceBoundary>) -> Self {
        Self {
            boundary: Some(boundary),
        }
    }
}

#[async_trait]
impl Tool for CreateDirTool {
    fn description(&self) -> String {
        "Create a directory".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type":"object","properties":{"path":{"type":"string","description":"Path to the directory to create"}},"required":["path"]})
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let path = extract_path(args)?;
        let path = resolve_tool_path(&path, self.boundary.as_deref(), FenceOpFamily::WriteDelete)?;

        if path.exists() {
            return Err(format!("Path already exists: {}", path.display()));
        }

        tokio::fs::create_dir_all(path)
            .await
            .map_err(|e| format!("Failed to create directory: {}", e))?;

        Ok("Directory created".to_string())
    }
}

/// A tool that removes a directory.
///
/// FT：可携带工作区边界（同 [`ReadFileTool`] 注记）——删除是
/// 破坏性操作，restrict=true 时工作区外路径必须有第二道闸（纵深防御）。
#[derive(Default)]
pub struct DeleteDirTool {
    boundary: Option<Arc<WorkspaceBoundary>>,
}

impl DeleteDirTool {
    /// 带工作区边界的生产形态。
    pub fn with_boundary(boundary: Arc<WorkspaceBoundary>) -> Self {
        Self {
            boundary: Some(boundary),
        }
    }
}

#[async_trait]
impl Tool for DeleteDirTool {
    fn description(&self) -> String {
        "Delete a directory and all its contents".to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type":"object","properties":{"path":{"type":"string","description":"Path to the directory to delete"}},"required":["path"]})
    }

    async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
        let path = extract_path(args)?;
        let path = resolve_tool_path(&path, self.boundary.as_deref(), FenceOpFamily::WriteDelete)?;

        if !path.exists() {
            return Err(format!("Directory not found: {}", path.display()));
        }

        if !path.is_dir() {
            return Err(format!("Path is not a directory: {}", path.display()));
        }

        // 韧性删除：Defender/索引器瞬时句柄是常态，单发失败 = 对模型假报错；
        // spawn_blocking 装同步重试内核（最坏 ~4.4s，不占 async worker）。
        // BUG-20261225-008：递归删除前先枚举受害者——超帽诚实拒绝
        // （fail-closed：JSON 快照形态无影子树，未声明 = rewind 不可恢复）；
        // 帽内清单由 preview_all 声明给 checkpoint，rewind 才有基线可还。
        // BUG-20261225-013/014：枚举三拒绝面（超帽 / 总字节超快照预算 /
        // 重试后仍读不出内容）全部 fail-closed 拒绝整删；枚举含退避 sleep，
        // 与删除同入 spawn_blocking（BUG-172 家族纪律）。
        let enum_path = path.clone();
        let enumeration = tokio::task::spawn_blocking(move || enumerate_dir_files(&enum_path))
            .await
            .map_err(|e| format!("Failed to enumerate directory: {e}"))?;
        match enumeration {
            Ok(_) => {}
            Err(DeleteDirEnumerateError::OverCap) => {
                return Err(format!(
                    "Refusing to delete '{}': it contains more than {MAX_DELETE_DIR_DECLARED_FILES} \
                     files, above the checkpoint declaration cap. Delete a narrower subdirectory, \
                     or use a git-tracked workspace where the shadow tree can restore bulk deletions",
                    path.display()
                ));
            }
            Err(DeleteDirEnumerateError::OverBudget { total_bytes }) => {
                return Err(format!(
                    "Refusing to delete '{}': its files total {total_bytes} bytes, above the \
                     checkpoint snapshot budget ({MAX_DELETE_DIR_TOTAL_BYTES} bytes). Delete a \
                     narrower subdirectory, or use a git-tracked workspace where the shadow \
                     tree can restore bulk deletions",
                    path.display()
                ));
            }
            Err(DeleteDirEnumerateError::Unreadable(msg)) => {
                return Err(format!(
                    "Refusing to delete '{}': directory contents could not be fully enumerated \
                     ({msg}); a partial declaration would leave files unrestorable on rewind",
                    path.display()
                ));
            }
        }
        let retry_path = path.clone();
        tokio::task::spawn_blocking(move || {
            nemesis_utils::fsutil::remove_dir_all_retry(&retry_path)
        })
        .await
        .map_err(|e| format!("Failed to remove directory: {e}"))?
        .map_err(|e| format!("Failed to remove directory: {}", e))?;

        Ok("Directory removed".to_string())
    }

    fn preview_all(&self, args: &str) -> Vec<FileChange> {
        // BUG-20261225-008：递归删目录的 checkpoint 声明面——目录内每个
        // 常规文件一条 Delete（快照读现盘作基线，restore 写回复活）。
        // mirror execute 失败面（BUG-20261224-009 纪律）：围栏必拒 / 不存在 /
        // 非目录 / 超帽 → execute 必死或必拒，无基线可预览，空清单。
        let Ok(path) = extract_path(args) else {
            return Vec::new();
        };
        let Ok(resolved) =
            resolve_tool_path(&path, self.boundary.as_deref(), FenceOpFamily::WriteDelete)
        else {
            return Vec::new();
        };
        if !resolved.is_dir() {
            return Vec::new();
        }
        match enumerate_dir_files(&resolved) {
            Ok(files) => files
                .into_iter()
                .map(|f| FileChange {
                    path: f.to_string_lossy().to_string(),
                    kind: FileChangeKind::Delete,
                })
                .collect(),
            Err(_) => Vec::new(), // 任一拒绝面（超帽/超预算/读不出）：execute 将诚实拒绝，此调用不会有删除
        }
    }
}

/// delete_dir 受害者清单单一真相源（BUG-20261225-008）：preview 声明与
/// execute 帽闸共用。递归枚举常规文件；符号链接条目不跟随不入栈
/// （BUG-20261110-059 同族）也不声明（FileSnap 无链接语义，声明会把链接
/// 目标内容复制进工作区）。三拒绝面（BUG-20261225-013/014，全部
/// fail-closed）：文件数超帽 / 常规文件总字节超快照预算 / 目录条目读取
/// 失败——声明不完整 = rewind 静默漏还（008 要关的正是这扇门），宁可
/// 拒绝整删。根目录本身是符号链接（含 Windows junction，meta_is_link
/// 一个口径命中）→ 空清单：std::fs::remove_dir_all 对链接根只摘链接本体
/// （不删目标），实际删除集 = {链接}，声明集必须为空——跟随枚举会把
/// 目标文件误声明为受害者。注：restrict 围栏（生产主形态）会在
/// validate_workspace_path 把链接根解析成物理目标（BUG-20261204-038
/// 「校验过的就是打开的」），本检查只对无边界/baseline 与 restrict=false
/// 形态生效；restrict 形态的契约（删物理目标、声明=物理文件）由
/// fs_preview_kind_tests 的 junction restrict 钉钉死。
const MAX_DELETE_DIR_DECLARED_FILES: usize = 1_000;
/// BUG-20261225-014：JSON 快照形态的 checkpoint 逐变更持久化是全量克隆 +
/// 全量序列化，N 文件 × 无字节上限 = O(N²) 写盘 + 无界内存。总字节预算
/// 框住单次 delete_dir 注入快照的体量（与 013 的数帽独立成两道闸）。
const MAX_DELETE_DIR_TOTAL_BYTES: u64 = 32 * 1024 * 1024;

/// 枚举拒绝面三变体（BUG-20261225-013）。execute 逐一诚实报错；
/// preview_all 对任一变体返回空清单（execute 必拒，此调用不会有删除）。
#[derive(Debug)]
enum DeleteDirEnumerateError {
    /// 文件数越帽（早退：越帽即停——具体越界数无信息量，报错文案以帽值为准）。
    OverCap,
    /// 常规文件总字节数超快照预算。
    OverBudget { total_bytes: u64 },
    /// 退避重试耗尽仍读不出目录内容（fail-closed，不做部分声明）。
    Unreadable(String),
}

/// 枚举侧瞬时句柄重试（BUG-20261225-013）：删除臂 remove_dir_all_retry
/// 是 10 次 ~4.4s 窗口，枚举若单发直退，索引器/Defender 抓句柄的瞬间就是
/// 「删得掉但声明不完整」的不对偶窗口。枚举侧 3 次 ~480ms 窗口覆盖瞬时态
/// （preview_all 直调本函数，窗口不能像删除臂那么久）。
const ENUMERATE_MAX_ATTEMPTS: u32 = 3;
const ENUMERATE_BACKOFF_MS: u64 = 80;

fn io_with_retry<T>(mut op: impl FnMut() -> std::io::Result<T>, what: &str) -> Result<T, String> {
    let mut last_err = None;
    for attempt in 0..ENUMERATE_MAX_ATTEMPTS {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) => {
                tracing::debug!(what, attempt, error = %e, "[DeleteDir] 枚举读取失败，退避重试");
                last_err = Some(e);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(
            ENUMERATE_BACKOFF_MS * (attempt as u64 + 1),
        ));
    }
    Err(format!(
        "{what}: {}",
        last_err
            .map(|e| e.to_string())
            .unwrap_or_else(|| "unknown".to_string())
    ))
}

fn enumerate_dir_files(dir: &Path) -> Result<Vec<PathBuf>, DeleteDirEnumerateError> {
    // 根本体链接检查（先于任何枚举）：链接根的删除只摘链接本体，
    // 声明集必须为空（见上方模块注释）。非链接形态照常走枚举。
    let root_meta = io_with_retry(|| std::fs::symlink_metadata(dir), "stat root")
        .map_err(DeleteDirEnumerateError::Unreadable)?;
    if meta_is_link(&root_meta) {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        // BUG-20261225-013：read_dir 打开失败不再静默跳过整棵子树（跳过 =
        // 子树全体潜在未声明删除）；迭代中途 Err（平台可在任意一次 next()
        // 返回 IO 错）同样不再被 flatten 吞掉——两者都 fail-closed。
        let entries = io_with_retry(|| std::fs::read_dir(&d), "read_dir")
            .map_err(DeleteDirEnumerateError::Unreadable)?;
        for ent in entries {
            let ent = match ent {
                Ok(e) => e,
                Err(e) => {
                    return Err(DeleteDirEnumerateError::Unreadable(format!(
                        "iterate {}: {e}",
                        d.display()
                    )));
                }
            };
            // 一次 metadata 服务三事：链接判定 / 目录入栈 / 文件计字节数
            // （DirEntry::metadata 不跟随链接——reparse 属性原样可见）。
            let meta = io_with_retry(|| ent.metadata(), "metadata")
                .map_err(DeleteDirEnumerateError::Unreadable)?;
            // BUG-20261225-013：链接判定不再走 FileType::is_symlink——
            // Windows junction 本工具链实测 is_symlink()==false（junction 钉
            // 当场 RED），按 FILE_ATTRIBUTE_REPARSE_POINT 判定（meta_is_link）。
            // 链接条目不跟随不入栈不声明（059 同族）。
            if meta_is_link(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(ent.path());
            } else {
                total_bytes += meta.len();
                files.push(ent.path());
                if files.len() > MAX_DELETE_DIR_DECLARED_FILES {
                    // 早退：越帽即停，不再走完全树（超大规模树枚举成本有界）。
                    return Err(DeleteDirEnumerateError::OverCap);
                }
            }
        }
    }
    if total_bytes > MAX_DELETE_DIR_TOTAL_BYTES {
        return Err(DeleteDirEnumerateError::OverBudget { total_bytes });
    }
    Ok(files)
}

/// 链接形态判定（BUG-20261225-013）：Unix 上 is_symlink 即是；Windows 上
/// junction 以 FILE_ATTRIBUTE_REPARSE_POINT 落盘且本工具链实测
/// FileType::is_symlink() 不命中 junction——按 reparse 属性判定，符号链接
/// 同样带此属性（并集覆盖两者，junction 与 symlink 一个口径）。
fn meta_is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (meta.file_attributes() & 0x400) != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

// ---------------------------------------------------------------------------
// ExecTool - Shell command execution (mirrors Go's ExecTool)
// ---------------------------------------------------------------------------
