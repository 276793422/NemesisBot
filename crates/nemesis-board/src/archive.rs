//! 项目档案目录（看板项目档案 goal）。
//!
//! 每个项目可绑定一个**档案目录**（既是工作集也是档案，起 git 化）。
//! 本模块是目录的单一裁决点：
//! - [`sanitize_project_name`] / [`default_directory`]：项目名 → 文件名安全
//!   化 + 自动分配（纯函数，单测钉死）；
//! - [`resolve_project_directory`]：用户指定/自动分配的统一解析（绝对路径
//!   校验、与主 workspace/其他项目目录重叠拒绝、8.3 短名拒绝、创建时
//!   mkdir）——**绑定不可变**，解析只发生在 project.create 一次；
//! - [`ensure_scaffold`]：档案四件套初始化（project.json / docs/ /
//!   artifacts/ / records/ + timeline.jsonl +.gitignore）。
//!
//! 真相源原则（goal）：board.db 恒为权威；目录 = 投影 + worker 原件。
//! 投影部分（project.json/timeline/docs/records）可重建，`.gitignore` 排除
//! `artifacts/` 是依赖任务产物流转通道，进跟踪树。

use std::path::{Path, PathBuf};

/// 档案根在工作区内的默认父目录（自动分配时）。
pub const BOARD_PROJECTS_DIR: &str = "board-projects";

/// 8.3 短名组件形态：`AAAAAA~1`（基础名 ≥1 字符 + `~` + 数字；与
/// anchor.rs 同款教训——canonicalize 前先词法拦截，杜绝短名绕过比较）。
static SHORT_NAME: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();

fn short_name_re() -> &'static regex::Regex {
    SHORT_NAME.get_or_init(|| regex::Regex::new(r".+~\d+$").expect("short-name regex"))
}

/// 项目名 → 文件名安全段（纯函数）：
/// - 空白折叠为 `_`；Windows 非法字符 `< >: " / \ | ? *` 与控制字符 → `_`；
/// - 连续 `_` 塌缩；首尾 `._ ` 修剪（Windows 尾点/尾空格陷阱）；
/// - 截断到 40 字符（多字节安全向下取整，防根级目录名超长）；
/// - 全空 → `project`；
/// - 保留设备名基名（con/nul 等 22 名单，与 nemesis-utils
///   `sanitize_path_segment` 出口中和同源，BUG-20261111-083）前缀 `_`
///   断开——仅保留名情形超 40 上限 1 字符。
pub fn sanitize_project_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_underscore = false;
    for ch in name.trim().chars() {
        let c = if ch.is_whitespace()
            || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            || ch.is_control()
        {
            '_'
        } else {
            ch
        };
        if c == '_' && prev_underscore {
            continue;
        }
        prev_underscore = c == '_';
        out.push(c);
    }
    let trimmed = out
        .trim_matches(|c| matches!(c, '.' | '_' | ' '))
        .to_string();
    if trimmed.is_empty() {
        return "project".to_string();
    }
    // 多字节安全截断（floor char boundary）。
    let mut end = trimmed.len().min(40);
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let final_seg = trimmed[..end]
        .trim_matches(|c| matches!(c, '.' | '_' | ' '))
        .to_string();
    if nemesis_utils::sanitize::is_windows_reserved_device_base(&final_seg) {
        return format!("_{final_seg}");
    }
    final_seg
}

/// 自动分配目录：`<workspace>/board-projects/<安全化项目名>/`，重名追加
/// 序号（`-2`、`-3`……上限 100，超出诚实报错——不静默换名）。`existing`
/// 是已绑定项目目录的 canonical 形态集合（去重比对在 canonical 域进行，
/// 词法不同的同一目录也会撞出序号）。
pub fn default_directory(
    workspace: &Path,
    project_name: &str,
    existing: &[PathBuf],
) -> Result<PathBuf, String> {
    let base = workspace
        .join(BOARD_PROJECTS_DIR)
        .join(sanitize_project_name(project_name));
    let canonical_base = nemesis_path::canonicalize_for_compare(&base);
    if !existing.iter().any(|e| e == &canonical_base) && !base.exists() {
        return Ok(base);
    }
    for n in 2..=100 {
        let cand = base.parent().unwrap_or(&base).join(format!(
            "{}-{n}",
            base.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("project")
        ));
        let canonical = nemesis_path::canonicalize_for_compare(&cand);
        if !existing.iter().any(|e| e == &canonical) && !cand.exists() {
            return Ok(cand);
        }
    }
    Err(format!(
        "自动分配目录失败：{} 下 100 个候选名全部被占用",
        base.parent().unwrap_or(Path::new(".")).display()
    ))
}

/// 目录解析统一入口（**绑定不可变**——只在 project.create 调用一次）。
///
/// - `requested = Some(abs)`：绝对路径校验 + 8.3 短名拒绝（先展开盘上
///   存在的祖先链，展开后仍带 `~N` 组件才拒）+ 与主 workspace/其他项目
///   目录重叠拒绝（双向 contains，canonical 域比较）；
/// - `requested = None`：[`default_directory`] 自动分配。
///
/// 两条路都**创建时 mkdir**（存在性不要求；已存在同名目录直接使用——
/// 用户选已有目录作初始基线是的合法形态）。返回 canonical 显示路径。
pub fn resolve_project_directory(
    requested: Option<&str>,
    workspace: &Path,
    project_name: &str,
    existing: &[PathBuf],
) -> Result<PathBuf, String> {
    // 对称归一（BUG-20261218-015）：existing 是 create_project 落库的原始
    // 字符串，与候选侧 canonical（8.3 展开+剥 verbatim）形态分叉会让组件级
    // 比较恒 miss，重叠预检漏判（真实事故面：本机/CI %TEMP% 用户组件
    // LOCALA~1/RUNNER~1 短名）。入口归一一次，Some 重叠循环与 None
    // 自动分配（default_directory 契约「canonical 形态集合」）两臂同吃。
    let existing: Vec<PathBuf> = existing
        .iter()
        .map(|e| nemesis_path::canonicalize_for_compare(e))
        .collect();
    let path = match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let p = PathBuf::from(raw);
            if !p.is_absolute() {
                return Err(format!(
                    "项目目录必须是绝对路径：{raw}（不填则自动分配 {BOARD_PROJECTS_DIR}/ 下目录）"
                ));
            }
            // 8.3 短名拦截 = 先展开、后词法：canonicalize_for_compare 把盘上
            // **存在**的祖先链全部展开（`C:\Users\RUNNER~1\...` → 真名），
            // 展开后仍带 `~N` 尾的组件才拒绝。纯词法先行会误杀合法输入——
            // GitHub Actions Windows runner 的 %TEMP% 用户组件本身就是
            // RUNNER~1 短名形态（CI integration project.create
            // 对 %TEMP% 子目录全灭）。不存在的短名（SOMEDI~1 等探测形态）
            // 展不开、原样保留 → 词法兜底照旧拒绝。
            let expanded = nemesis_path::canonicalize_for_compare(&p);
            if expanded.components().any(|c| {
                c.as_os_str()
                    .to_str()
                    .is_some_and(|s| short_name_re().is_match(s))
            }) {
                return Err(format!("项目目录拒绝 8.3 短名组件：{raw}"));
            }
            let canonical = nemesis_path::canonicalize_for_compare(&p);
            let ws = nemesis_path::canonicalize_for_compare(workspace);
            if canonical == ws || canonical.starts_with(&ws) || ws.starts_with(&canonical) {
                return Err(format!(
                    "项目目录与主 workspace 重叠（拒绝）：{} ↔ {}",
                    p.display(),
                    workspace.display()
                ));
            }
            for e in &existing {
                if canonical == *e || canonical.starts_with(e) || e.starts_with(&canonical) {
                    return Err(format!(
                        "项目目录与其他项目目录重叠（拒绝）：{} ↔ {}",
                        p.display(),
                        e.display()
                    ));
                }
            }
            p
        }
        None => default_directory(workspace, project_name, &existing)?,
    };
    if path.exists() && !path.is_dir() {
        return Err(format!(
            "项目目录已存在且是文件（拒绝）：{}",
            path.display()
        ));
    }
    std::fs::create_dir_all(&path)
        .map_err(|e| format!("创建项目目录失败 {}: {e}", path.display()))?;
    Ok(nemesis_path::canonicalize_for_compare(&path))
}

// ---------------------------------------------------------------------------
// 四件套脚手架 + project.json
// ---------------------------------------------------------------------------

/// project.json（档案索引/清单；投影件，可从 board.db 重建）。`missing_blocks`
/// 非空 = / 回传核验发现的缺失块（⚠ 对前端可）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProjectManifest {
    pub project_id: i64,
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub integrity: String,
    #[serde(default)]
    pub missing_blocks: Vec<String>,
    pub created_at: String,
}

/// `.gitignore` 内容：投影文件不进版本库；跟踪树 = 工作集 + artifacts/
/// （依赖任务产物流转通道）+ docs/ 交付文档。落盘、git 化时生效。
///
/// **自排除**（`.gitignore` 行）：ingest 合并前的 pre-merge 落定（commit_worktree
/// 的 `add_all`）尊重 ignore 规则——不排除自身则.gitignore 会被第一次 pre-merge
/// 落定带进跟踪树，master 跟踪树 = 交付树 +.gitignore，publish 的内容等值臂
/// （head_tree == 交付 tree）永不成立 → 基线漂移误拒。自排除后跟踪树恒为纯
/// 工作集。注：ignore 规则对已跟踪文件无效（存量仓库需 `git rm --cached
/// .gitignore` 一次性迁出）。
pub const GITIGNORE_CONTENT: &str = concat!(
    "# nemesis-board 项目档案：投影文件可从 board.db 重建，不进版本库（goal B6）\n",
    "# git 跟踪树 = 工作集（代码 + artifacts/ 交付物 + docs/ 交付文档）\n",
    "/project.json\n",
    "/timeline.jsonl\n",
    "# 投影件精确排除（不整目录吞 docs/——其余 docs/ 交付文档属工作集）\n",
    "/docs/plan.md\n",
    "/docs/review/\n",
    "/docs/summary.md\n",
    "/records/\n",
    "# 依赖任务运行垃圾：解释器缓存/包管理目录不进交付树\n",
    "__pycache__/\n",
    "*.pyc\n",
    ".pytest_cache/\n",
    "node_modules/\n",
    "# 派发镜像区（系统管理非交付物）：大文档需求文档镜像（.board/requirement.md）\n",
    ".board/\n",
    ".gitignore\n",
);

/// 旧版 `.gitignore` 内容（垃圾段/收窄前的机器形态）。仅作**精确迁移**
/// 比对基准：盘上内容与它逐字节相等 = 机器产物（无用户意志）→ ensure_scaffold
/// 原地升级到当前 [`GITIGNORE_CONTENT`]；不等于任何机器版本 = 用户改过 → 不动。
pub(crate) const GITIGNORE_CONTENT_V1: &str = concat!(
    "# nemesis-board 项目档案：投影文件可从 board.db 重建，不进版本库（goal B6）\n",
    "# git 跟踪树 = 工作集（代码 + artifacts/ 交付物）\n",
    "/project.json\n",
    "/timeline.jsonl\n",
    "/docs/\n",
    "/records/\n",
    ".gitignore\n",
);

/// v2（垃圾段 + docs/ 收窄，2026-11-30 形态）：v2→v3 迁移臂的比对基准
///（加 `.board/` 镜像区排除行，2026-12-17）。同 V1 纪律：仅精确迁移比对。
pub(crate) const GITIGNORE_CONTENT_V2: &str = concat!(
    "# nemesis-board 项目档案：投影文件可从 board.db 重建，不进版本库（goal B6）\n",
    "# git 跟踪树 = 工作集（代码 + artifacts/ 交付物 + docs/ 交付文档）\n",
    "/project.json\n",
    "/timeline.jsonl\n",
    "# 投影件精确排除（不整目录吞 docs/——其余 docs/ 交付文档属工作集）\n",
    "/docs/plan.md\n",
    "/docs/review/\n",
    "/docs/summary.md\n",
    "/records/\n",
    "# 依赖任务运行垃圾：解释器缓存/包管理目录不进交付树\n",
    "__pycache__/\n",
    "*.pyc\n",
    ".pytest_cache/\n",
    "node_modules/\n",
    ".gitignore\n",
);

/// 幂等初始化四件套（已存在的文件不覆盖——用户选已有目录时其现有文件
/// 作为初始基线保留，goal）。返回是否新建了脚手架（首次 = true）。
pub fn ensure_scaffold(
    root: &Path,
    project_id: i64,
    name: &str,
    status: &str,
) -> Result<bool, String> {
    let fresh = !root.join("project.json").exists();
    for sub in ["docs/review", "artifacts", "records", "code"] {
        std::fs::create_dir_all(root.join(sub))
            .map_err(|e| format!("创建档案子目录 {sub} 失败: {e}"))?;
    }
    // code/ 目录树形改造（2026-12-03 计划 #1）：代码进 `code/`，系统档案
    // 留根。两个 README 都是种子写法（文件不存在才写，worker 用自己的
    // 项目 README 覆盖 = 使命完成；幂等，存量项目补目录不覆盖已有文件）。
    // 不动 .gitignore——两个 md 不在排除面，天然进基线（首派发基线含
    // code/，防拍平的第二份契约）。
    let code_readme = root.join("code").join("README.md");
    if !code_readme.exists() {
        std::fs::write(
            &code_readme,
            "# code/\n\n本目录是 worker 交付区：源码/构建脚本/测试放本目录顶层（常规项目结构），设计文档/测试报告放本目录下 docs/（仓库形态 code/docs/）。\n交付锚点按仓库根相对路径写 `file:code/...`；勿把代码拍平到项目根（根目录是系统档案区：project.json/timeline.jsonl/records/artifacts）。\n",
        )
        .map_err(|e| format!("创建 code/README.md 失败: {e}"))?;
    }
    let root_readme = root.join("README.md");
    if !root_readme.exists() {
        std::fs::write(
            &root_readme,
            "# 看板项目目录\n\n本目录由看板系统管理：\n\n- `code/` —— worker 交付区（执行根；源码/构建/测试在 code/ 顶层，worker 文档在 code/docs/）\n- `docs/` —— 系统评审投影（plan/review/summary，系统写入，勿手工编辑）\n- `artifacts/`、`records/` —— 系统工件与执行档案\n- `project.json`、`timeline.jsonl`、`.gitignore` —— 系统档案（不入 git 跟踪树）\n\n代码不要放在根目录：一律进 `code/`；worker 的设计文档/测试报告也进 `code/docs/`。\n",
        )
        .map_err(|e| format!("创建 README.md 失败: {e}"))?;
    }
    if fresh {
        let manifest = ProjectManifest {
            project_id,
            name: name.to_string(),
            status: status.to_string(),
            integrity: "ok".to_string(),
            missing_blocks: Vec::new(),
            created_at: chrono::Local::now().to_rfc3339(),
        };
        write_manifest(root, &manifest)?;
    }
    let timeline = root.join("timeline.jsonl");
    if !timeline.exists() {
        std::fs::write(&timeline, b"").map_err(|e| format!("创建 timeline.jsonl 失败: {e}"))?;
    }
    let gitignore = root.join(".gitignore");
    if !gitignore.exists() {
        std::fs::write(&gitignore, GITIGNORE_CONTENT)
            .map_err(|e| format!("创建 .gitignore 失败: {e}"))?;
    } else {
        // 精确迁移臂（修复4/5；v3 2026-12-17 加 .board/ 镜像区）：与任一
        // 旧机器版本逐字节相等 = 机器产物（无用户意志）→ 原地升级新内容
        //（.gitignore 自身不入库，历史不改写）；用户改过 → 原样保留 +
        // 一次性提示（用户自行取舍——若要让垃圾段/收窄生效需手工合并，或
        // `git rm --cached <已入库垃圾>` 一次性清理存量）。
        let bytes = std::fs::read(&gitignore).unwrap_or_default();
        let stale =
            bytes == GITIGNORE_CONTENT_V1.as_bytes() || bytes == GITIGNORE_CONTENT_V2.as_bytes();
        if stale {
            std::fs::write(&gitignore, GITIGNORE_CONTENT)
                .map_err(|e| format!("升级 .gitignore 失败: {e}"))?;
        } else {
            let current = std::fs::read(&gitignore)
                .map(|b| b == GITIGNORE_CONTENT.as_bytes())
                .unwrap_or(false);
            if !current {
                static HINT_SHOWN: std::sync::OnceLock<()> = std::sync::OnceLock::new();
                if HINT_SHOWN.set(()).is_ok() {
                    tracing::warn!(
                        "[BoardArchive] 项目 {} 的 .gitignore 与内置模板不一致（用户定制，保留不动）；\
                         内置新增的垃圾段（__pycache__ 等）与 docs/ 收窄排除不会生效，\
                         如需生效请手工合并；已入库垃圾可 `git rm --cached` 一次性迁出",
                        name
                    );
                }
            }
        }
    }
    Ok(fresh)
}

/// git 基线初始化（BUG 2026-12-01 #4）：项目登记时 `git init` + 基线提交
/// ——交付捕获（本地派发 `pin_local_baseline` 钉 HEAD）与 diff 管线的
/// 锚点。goal B6 的 `.gitignore` 设计本就假定 git 跟踪树；基线缺席时
/// 捕获全程 WARN 缺席，worker 自建 git 成唯一版本控制（不受系统管理，
/// calc_proj 事故放大器）。
///
/// - 目录已有 `.git`（用户自带仓库）= 尊重现状，no-op（false）；
/// - 路径任一组件为 `board-projects` = **豁免**（系统自有子树，与
///   `nemesis_path::WORKSPACE_IGNORED_DIRS` 组件级语义一致——快照/
///   fs_watcher/@补全全部不见该树，嵌套仓库不再污染 checkpoint 影子库；
///   而 git 基线是交付捕获的锚点：本地 `pin_local_baseline` 钉 HEAD、
///   集群 `ensure_repo` 导出 HEAD 树，缺席 = 交付证据闸必熔断，board-uat3
///   计算器R2 实录。默认分配目录 `<workspace>/board-projects/` 由此获得
///   基线）；
/// - 其余目录与 `forbidden` 根（主 workspace / home）**双向嵌套**（目录
///   在根内部，或目录是根的祖先，BUG-20261203-014）= 跳过 + WARN（用户
///   手选的 workspace 内非自有子树目录仍受嵌套守卫保护）；
/// - 其余 = init + `add_all`（尊重 .gitignore——投影件/垃圾不入基线，
///   `.gitignore` 自排除）+ 基线提交。用户选已有目录时现有文件进基线
///   = 初始状态锚（goal：用户选已有目录作初始基线保留）。
///
/// 返回 true = 新建了仓库与基线。Err 只在 init/暂存/提交 IO 失败时——
/// 调用方 best-effort 消费（基线缺席不阻断建项目，WARN 可观测）；失败时
/// 本次新建的半成品 .git 会回滚删除（BUG-20261229-019），状态回到「无仓库」，
/// 修复目录问题后重新登记可重建基线。
pub fn ensure_git_baseline(root: &Path, forbidden: &[PathBuf]) -> Result<bool, String> {
    if root.join(".git").exists() {
        return Ok(false);
    }
    let canonical_root = nemesis_path::canonicalize_for_compare(root);
    // 系统自有子树豁免（board-uat3 计算器R2 事故）：任一组件名为
    // board-projects（大小写不敏感，与忽略表 eq_ignore_ascii_case 同口径）
    // = 该树已被 checkpoint 忽略表罩住，嵌套仓库无害。
    let component_exempt = canonical_root.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(BOARD_PROJECTS_DIR))
    });
    if !component_exempt {
        for f in forbidden {
            let cf = nemesis_path::canonicalize_for_compare(f);
            // 双向包含（BUG-20261203-014）：项目目录在 forbidden 根**内部**
            // 或是 forbidden 根的**祖先**都跳过——后者 git init 会落在祖先
            // 目录上、add_all 把整个子树（含 forbidden 根）全量暂存进基线。
            if canonical_root == cf
                || canonical_root.starts_with(&cf)
                || cf.starts_with(&canonical_root)
            {
                tracing::warn!(
                    "[BoardArchive] 项目目录 {} 与 {} 嵌套——跳过 git 基线初始化\
                     （非自有子树的嵌套仓库污染 checkpoint 影子库语义；交付捕获将缺席）",
                    root.display(),
                    f.display()
                );
                return Ok(false);
            }
        }
    }
    // BUG-20261229-019：init 成功后任一步失败必须回滚本调用刚创建的半成品
    // .git（零 commit），否则下次调用被「.git 已存在」早退挡住——半成品
    // 永久化、基线永远缺席、交付捕获证据闸必熔断且无自愈路径。整体闭包让
    // git2 句柄先 drop（Windows 句柄不释放删除必失败）。
    let outcome = (|| -> Result<(), String> {
        let repo = git2::Repository::init(root)
            .map_err(|e| format!("git init 失败 {}: {e}", root.display()))?;
        let mut index = repo
            .index()
            .map_err(|e| format!("git index 打开失败: {e}"))?;
        index
            .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
            .map_err(|e| format!("基线暂存失败: {e}"))?;
        index
            .write()
            .map_err(|e| format!("git index 写盘失败: {e}"))?;
        let tree_id = index
            .write_tree()
            .map_err(|e| format!("基线 tree 失败: {e}"))?;
        let tree = repo
            .find_tree(tree_id)
            .map_err(|e| format!("基线 tree 读取失败: {e}"))?;
        let sig = git2::Signature::now("nemesis-board", "board@localhost")
            .map_err(|e| format!("基线签名构造失败: {e}"))?;
        repo.commit(
            Some("HEAD"),
            &sig,
            &sig,
            "基线：项目登记时初始状态（系统初始化）",
            &tree,
            &[],
        )
        .map_err(|e| format!("基线提交失败: {e}"))?;
        Ok(())
    })();
    match outcome {
        Ok(()) => Ok(true),
        Err(e) => {
            let git_dir = root.join(".git");
            let rolled = match nemesis_utils::fsutil::remove_dir_all_retry(&git_dir) {
                Ok(()) => "已回滚",
                Err(we) => {
                    tracing::warn!(
                        "[BoardArchive] 半成品 .git 回滚删除失败 {}: {we}——请手动删除后重新登记",
                        git_dir.display()
                    );
                    "未回滚（删除失败）"
                }
            };
            Err(format!(
                "{e}；本次新建的半成品 .git {rolled}，修复目录内容问题（如 \
                 Windows 保留名文件/文件占用）后重新登记可重建基线"
            ))
        }
    }
}

/// 读 project.json（缺失/损坏 = None——投影可重建，不炸）。
pub fn read_manifest(root: &Path) -> Option<ProjectManifest> {
    let raw = std::fs::read_to_string(root.join("project.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

/// 写 project.json（唯一临时名原子写——防半行 JSON + 并发互踩）。
pub fn write_manifest(root: &Path, manifest: &ProjectManifest) -> Result<(), String> {
    let raw =
        serde_json::to_string_pretty(manifest).map_err(|e| format!("manifest 序列化失败: {e}"))?;
    nemesis_utils::file::write_file_atomic(
        &root.join("project.json").to_string_lossy(),
        raw.as_bytes(),
        0o644,
    )
    .map_err(|e| format!("project.json 落盘失败: {e}"))
}

/// timeline 事件（追加写 jsonl；每行一个 JSON 对象）。
pub fn append_timeline(
    root: &Path,
    kind: &str,
    issue: Option<&str>,
    actor: &str,
    summary: &str,
) -> Result<(), String> {
    let event = serde_json::json!({
        "ts": chrono::Local::now().to_rfc3339(),
        "kind": kind,
        "issue": issue,
        "actor": actor,
        "summary": summary,
    });
    use std::io::Write;
    // 逐条撕裂尾修复撤除（BUG-20261222-019，chat_log BUG-20261222-012 同
    // 判据）：timeline.jsonl 无锁多写者（board 评审/收口事件并发回调），
    // 补尾的探测+写与他写者 write_all 半途不可区分，补出的 `\n` 劈行。
    // 崩溃残留尾行由读端逐行隔离兜底（dossier render_timeline 走
    // decode_jsonl_lines，粘行只损失粘住那条）。整行（含换行）单次
    // write_all——`writeln!` 两段写并发插段粘行（receipt 016 同款）。
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .create(true)
        .append(true)
        .open(root.join("timeline.jsonl"))
        .map_err(|e| format!("打开 timeline.jsonl 失败: {e}"))?;
    let mut buf = event.to_string();
    buf.push('\n');
    f.write_all(buf.as_bytes())
        .map_err(|e| format!("追加 timeline 事件失败: {e}"))
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
