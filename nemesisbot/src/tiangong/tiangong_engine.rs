//! 【游离域标记 2026-12-11】天工域已归目录 tiangong/（批0 2026-12-11），仍未回归底层
//! crate（无归属，引擎整体未建家）。未来要修复、独立、继续整合。
//!
//! 天工知识库引擎（gateway 侧；feature=`tiangong`）。
//!
//! 计划真相源：`docs/REPORT/2026-12-03_天工系统计划.md`。三阶段流水线
//! （盘点 → 逐文件摘要 → 分层综合）程序主导生成知识库：自有提示词
//! （nemesis-prompts::tiangong）、引擎执行、不经主 agent。
//!
//! 架构纪律（计划 §二/§四）：
//! - **磁盘 = 真相**：任务状态全落 `<info_root>/tiangong.meta.json`，
//!   无内存注册表，重启即恢复（status=running 遗留由
//!   [`TiangongEngine::mark_interrupted_on_boot`] 在装配期诚实转
//!   interrupted）；
//! - **gate = manual**：用户点击 = 授权（生成/续跑都走显式 API）；
//! - **全局单任务**：引擎同一时刻只跑一个生成任务（进程级互斥——跨
//!   进程/跨机并发不在射程，多端更新归 git 管）；
//! - **shared.meta 单一内存真相源**：任务态全在
//!   `TaskShared.meta: AsyncMutex<TiangongMeta>`，磁盘保存 = 同一结构
//!   的快照（run_task 内无常驻 local meta 变量——双真相源回写覆写是
//!   v1 自引用 BUG 的根因，此处结构性排除）；
//! - **兜底轮时序**：`summarizing → bottom_round → synthesizing`——
//!   兜底恢复的摘要必须先于目录综合（第五轮核查修正的真 BUG）；
//! - **调用器失效分臂**（计划 §四）：invoker Absent（agent loop 重建/
//!   estop 窗口）= 任务 paused、**不逐文件进 gap**；内容性失败 = 重试
//!   → gap；
//! - 写范围钉死 info_root 子树（伴生 .md / TIANGONG.md / meta；路径
//!   拼装拒绝 `..` 越界，[`companion_rel_for`] + 前缀校验双闸）。
//!
//! LLM 调用经 [`TiangongLlmInvoker`] trait（B2 接 GatewayLlmInvoker 同源
//! 形态：Weak loop + estop fail-closed + usage 记账；B1 单测用 stub）。
//! estop 在阶段边界与每个文件前显式探测：engaged → paused；release 边沿
//! 由 [`TiangongEngine::attach_estop_release_watcher`] 自动续跑（B3，
//! 拍板 13「estop 是暂停不是取消」；gateway 装配点 Arc 化后挂 watcher）。
//!
//! 单测在 `tiangong_engine/tests.rs`（`#[cfg(test)] mod tests` 声明式，
//! 仓内内联测试纪律合法形态）。

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use nemesis_config::knowledge::{
    KnowledgeConfig, KnowledgePair, TiangongConfig, load_knowledge_config,
    path_components_prefix_of,
};
use nemesis_prompts::tiangong as prompts;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex as AsyncMutex;

// ── 清单常量（计划 §二：B1 定清单）───────────────────────────────────────

/// 确定性 ignore 黑名单——**目录名**（任意深度命中即整树剪枝，先于 LLM；
/// 计划拍板 2「硬底线必须要」）。这是硬底线不是完备清单：黑名单外的
/// 第三方/构建目录由 LLM 盘点裁决兜住。
pub(crate) const IGNORE_DIRS: &[&str] = &[
    // VCS 内部
    ".git",
    ".svn",
    ".hg",
    ".jj",
    ".repo",
    // 依赖/第三方（全部小写——匹配侧对输入做 to_ascii_lowercase 后精确比较，
    // 常量混入大写会静默失配，见 tests::ignore_and_whitelist_pure_fns）
    "node_modules",
    "vendor",
    "third_party",
    "thirdparty",
    "pods",
    "packages",
    // 构建产物/输出
    "target",
    "dist",
    "build",
    "builds",
    "out",
    "output",
    "obj",
    "bin",
    "debug",
    "release",
    "deriveddata",
    ".dart_tool",
    ".gradle",
    ".terraform",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".parcel-cache",
    ".output",
    // 语言缓存
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    "venv",
    ".venv",
    ".idea",
    ".vscode",
    ".vs",
    ".expo",
    ".cache",
    "coverage",
    ".nyc_output",
    "cmake-build-debug",
    "cmake-build-release",
    ".build",
    // Go 构建缓存（GOCACHE 显式指到仓内时的惯用名，两种形态都收——
    // 与 __pycache__/.gradle 同族；SCSDK 真仓实证：.gocache 哈希分片
    // 一度吃光盘点记录配额）。
    ".gocache",
    "gocache",
];

/// 确定性 ignore 黑名单——**文件名**（锁文件与系统杂物；生成物按
/// 「git 是唯一真相源」口径不入知识面）。**全部小写**（匹配侧对输入做
/// `to_ascii_lowercase` 后精确比较，混入大写会静默失配）。
pub(crate) const IGNORE_FILES: &[&str] = &[
    ".ds_store",
    "thumbs.db",
    "desktop.ini",
    "cargo.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "yarn.lock",
    "poetry.lock",
    "pipfile.lock",
    "composer.lock",
    "gemfile.lock",
    "go.sum",
    "go.work.sum",
    "flake.lock",
];

/// 逐文件摘要白名单——**扩展名**（Phase 2 只摘要代码文件；计划 §二）。
pub(crate) const CODE_EXTS: &[&str] = &[
    // Rust / Go / Python
    "rs", "go", "py", "pyi", // JS/TS 家族
    "js", "jsx", "ts", "tsx", "mjs", "cjs", "mts", "cts", "vue", "svelte", "astro",
    // C 家族
    "c", "h", "cpp", "hpp", "cc", "hh", "cxx", "hxx", "m", "mm", // JVM / .NET / 移动
    "java", "kt", "kts", "scala", "groovy", "cs", "swift", "dart", // 脚本
    "rb", "php", "lua", "pl", "pm", "r", "jl", "sh", "bash", "zsh", "fish", "ps1", "psm1", "psd1",
    "bat", "cmd",
    // 前端样式/标记（结构化代码面，逐文件摘要优于聚合）
    "html", "htm", "css", "scss", "sass", "less", "styl", // 数据/契约/构建描述
    "sql", "graphql", "gql", "proto", "tf", "hcl", // 函数式/其他
    "clj", "cljs", "ex", "exs", "erl", "hrl", "hs", "ml", "mli", "fs", "fsx", "fsi", "vim", "el",
    "nix", "zig", "v", "sol", "asm", "s",
];

/// 逐文件摘要白名单——**知名无扩展名文件名**（第五轮核查 #22：纯扩展名
/// 白名单会漏 Makefile/Dockerfile 家族）。CI 匹配（大小写差异平台常态）。
pub(crate) const NAME_WHITELIST: &[&str] = &[
    "makefile",
    "gnumakefile",
    "dockerfile",
    "vagrantfile",
    "justfile",
    "procfile",
    "gemfile",
    "rakefile",
    "berksfile",
    "kbuild",
    "kconfig",
    "build",
    "workspace",
    "license",
    "licence",
    "copying",
    "notice",
    "changelog",
    "authors",
    "contributors",
    "contributing",
    "codeowners",
];

/// 目录综合聚合消费白名单——**扩展名**（Phase 3 直接读文本，不逐文件
/// 摘要；计划 §二「非代码文本在目录综合时聚合消费」）。
pub(crate) const TEXT_AGGREGATE_EXTS: &[&str] = &[
    "md",
    "markdown",
    "txt",
    "rst",
    "adoc",
    "json",
    "toml",
    "yaml",
    "yml",
    "ini",
    "cfg",
    "conf",
    "properties",
    "env",
    "xml",
];

/// 目录综合聚合消费白名单——**知名点文件名**（配置类点文件无扩展名）。
pub(crate) const DOT_TEXT_NAMES: &[&str] = &[
    ".gitignore",
    ".gitattributes",
    ".dockerignore",
    ".editorconfig",
    ".npmrc",
    ".nvmrc",
];

// ── 有界常量（meta / 投影 / 材料全部有界——计划 §二盘点 bounded）─────────

/// 盘点分片字符上限（每片一次 LLM 调用的输入预算；B4 真仓库试点实证：
/// 单调用形态在真实仓库（1288 目录）下两头撞墙——输出预算装不下逐目录
/// JSON、投影帽截掉半仓目录，分片是结构性必须）。
const INVENTORY_CHUNK_CAP_CHARS: usize = 16_000;
/// 每目录直系文件名提示数上限（超出折叠为 +N 计数；给模型分类依据，
/// 防全量文件行撑爆分片）。
const INVENTORY_FILE_HINT_MAX: usize = 8;
/// 盘点清单入 meta 的目录条目上限（防大仓库撑爆 meta.json；超限截断存
/// 摘要+计数，计划 §二）。**全量裁决走 sidecar**（[`InventorySidecar`]），
/// 本上限只是 meta 投影的展示界。
const INV_META_MAX_DIRS: usize = 512;
/// 盘点裁决 sidecar 文件名（与 meta 同住 info_root；全量裁决真相源）。
const INVENTORY_SIDECAR_FILE: &str = "tiangong.inventory.json";
/// 运行留痕目录保留份数（同 pair 前缀；镜像备份保留策略）。
const RUN_JOURNAL_KEEP: usize = 5;
/// 运行留痕 kind 词表（`RunJournal::open` 调用点的三个静态字面量；
/// `run_dir_belongs_to` 归属判定消费——漂移时此处必须同步）。
const RUN_KINDS: [&str; 3] = ["full", "incremental", "resume"];
/// 树枚举条目硬上限（防御异常巨树；触顶截断 + 注记）。
const MAX_TREE_ENTRIES: usize = 100_000;
/// 树枚举深度上限（防御符号链接环；symlink 目录不下钻）。
const MAX_TREE_DEPTH: usize = 32;
/// 聚合节选单文件字节上限。
const AGG_FILE_CAP_BYTES: usize = 8 * 1024;
/// 聚合节选总量字节上限（单目录）。
const AGG_TOTAL_CAP_BYTES: usize = 32 * 1024;
/// 子目录 TIANGONG.md 单份字节上限。
const CHILD_DOC_CAP_BYTES: usize = 16 * 1024;
/// 子目录 TIANGONG.md 总量字节上限。96K（2026-12-08 内容质量批：48K 按
/// 字典序硬断在真实仓库把枢纽页饿穿——`crates/` 56 个 crate 只喂到前
/// 19 个，27 个被模型写成「留白——详情待整理」）。超限不再整份丢弃，
/// 改为每份缩水保底（[`CHILD_DOC_SLICE_MIN`]）。
const CHILD_DOC_TOTAL_CAP: usize = 96 * 1024;
/// 缩水保底下限（字节）：子页数极多时每份至少喂开头这么多字节——
/// 开头一两行足以让模型知道该子目录有材料在，不再编「材料未提供」。
const CHILD_DOC_SLICE_MIN: usize = 512;
/// 单份伴生摘要进综合材料的字符上限（防长摘要撑爆综合输入）。
const SUMMARY_IN_SYNTH_CAP: usize = 6_000;
/// meta 历史条数上限（计划 §四 history[≤20]）。
const HISTORY_CAP: usize = 20;
/// meta 文件名（不叫 TIANGONG.md——不干扰 v1 声明注入扫描）。
pub const META_FILE_NAME: &str = "tiangong.meta.json";

// ── LLM 调用 max_tokens 档位 ─────────────────────────────────────────────

/// 盘点分片预算（B4 试点实证：glm-5 恒思考族在 48K 大入参下 thinking
/// 烧穿 4096；16K 分片下 432 目录完整 JSON ≈ 12K token，16384 留足
/// thinking + JSON 余量）。
const MAX_TOKENS_INVENTORY: u32 = 16_384;
const MAX_TOKENS_FILE_SUMMARY: u32 = 1024;
/// 目录综合输出预算。4096（2026-12-08 内容质量批：2048 在宽目录上把
/// 19 篇枢纽页写到一半截断——CJK 密集输出 2048 token ≈ 1400 字，宽
/// 目录要点讲不完。预算是上限不是目标，窄目录页照旧提前收笔不烧钱）。
const MAX_TOKENS_DIR_SYNTHESIS: u32 = 4096;
const MAX_TOKENS_ROOT_SYNTHESIS: u32 = 4096;

// ── 状态机（计划 §四：idle → inventorying → summarizing → bottom_round →
//    synthesizing → done；停车分支只动 status 不动 phase）────────────────

/// 任务状态（status 字段；停车/终结面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Idle,
    Running,
    Done,
    BudgetParked,
    Paused,
    Cancelled,
    Failed,
    Interrupted,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskStatus::Idle => "idle",
            TaskStatus::Running => "running",
            TaskStatus::Done => "done",
            TaskStatus::BudgetParked => "budget_parked",
            TaskStatus::Paused => "paused",
            TaskStatus::Cancelled => "cancelled",
            TaskStatus::Failed => "failed",
            TaskStatus::Interrupted => "interrupted",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "idle" => TaskStatus::Idle,
            "running" => TaskStatus::Running,
            "done" => TaskStatus::Done,
            "budget_parked" => TaskStatus::BudgetParked,
            "paused" => TaskStatus::Paused,
            "cancelled" => TaskStatus::Cancelled,
            "failed" => TaskStatus::Failed,
            "interrupted" => TaskStatus::Interrupted,
            _ => return None,
        })
    }

    /// 可续跑状态（tiangong.resume 的准入面；计划 §八）。
    pub fn resumable(&self) -> bool {
        matches!(
            self,
            TaskStatus::BudgetParked | TaskStatus::Paused | TaskStatus::Interrupted
        )
    }
}

/// 执行阶段（phase 字段；线性推进面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskPhase {
    Idle,
    Inventorying,
    Summarizing,
    BottomRound,
    Synthesizing,
    Done,
}

impl TaskPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskPhase::Idle => "idle",
            TaskPhase::Inventorying => "inventorying",
            TaskPhase::Summarizing => "summarizing",
            TaskPhase::BottomRound => "bottom_round",
            TaskPhase::Synthesizing => "synthesizing",
            TaskPhase::Done => "done",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "idle" => TaskPhase::Idle,
            "inventorying" => TaskPhase::Inventorying,
            "summarizing" => TaskPhase::Summarizing,
            "bottom_round" => TaskPhase::BottomRound,
            "synthesizing" => TaskPhase::Synthesizing,
            "done" => TaskPhase::Done,
            _ => return None,
        })
    }
}

/// 运行内相位秩（线性链的数值化单一真相源；回退裁决与合法链判定同源）。
fn phase_rank(p: TaskPhase) -> u8 {
    match p {
        TaskPhase::Idle => 0,
        TaskPhase::Inventorying => 1,
        TaskPhase::Summarizing => 2,
        TaskPhase::BottomRound => 3,
        TaskPhase::Synthesizing => 4,
        TaskPhase::Done => 5,
    }
}

/// 合法阶段推进 = 秩恰 +1 的相邻环（与逐对枚举同真值表；测试钉死——
/// 第五轮核查 #19 的时序不变量）。生产消费点在 [`set_phase`]：运行中
/// 推进的跳环/回退按秩分类注记。
pub fn legal_phase_transition(prev: TaskPhase, next: TaskPhase) -> bool {
    phase_rank(next) == phase_rank(prev) + 1
}

// ── meta（磁盘真相；计划 §四）────────────────────────────────────────────

/// 盘点条目（LLM 盘点 JSON 解析产物，也是 meta.inventory 的持久形态）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DirClass {
    /// 目录相对路径（与盘点输入投影逐字一致；"." = 根）。
    pub path: String,
    /// 分类：code/docs/config/third-party/build-output/other。
    pub category: String,
    /// 是否纳入知识面。
    #[serde(default = "default_true")]
    pub include: bool,
    /// 一句话理由。
    #[serde(default)]
    pub reason: String,
}

fn default_true() -> bool {
    true
}

/// gap 条目（含失败原因——诚实报告面）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GapEntry {
    pub path: String,
    pub reason: String,
}

/// meta.history 条目。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HistoryEntry {
    pub version: u64,
    /// 产出方式：full / incremental（resume 续跑收口按增量状态在场性归并，
    /// 见 `history_mode_for`）。
    pub mode: String,
    /// RFC3339 时间。
    pub at: String,
    /// done / cancelled / failed / budget_parked / paused。
    pub outcome: String,
    pub files_done: usize,
    pub gap: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FilesMeta {
    /// 已完成摘要的文件（code_root 相对路径，'/' 分隔）。
    #[serde(default)]
    pub done: Vec<String>,
    /// 失败清单（重试耗尽；兜底轮整体重试；下次增量自然重试）。
    #[serde(default)]
    pub gap: Vec<GapEntry>,
    /// 已完成综合的目录（"." = 根；续跑跳过已完成综合，省 token）。
    #[serde(default)]
    pub synth_done: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct InventoryMeta {
    #[serde(default)]
    pub dirs: Vec<DirClass>,
    /// 超限截断标记（真清单 > INV_META_MAX_DIRS 时 true）。
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub total_dirs: usize,
}

/// 盘点裁决 sidecar（`tiangong.inventory.json`，与 meta 同住 info_root）。
/// **全量裁决落盘**——meta.inventory 只保留 [`INV_META_MAX_DIRS`] 条做
/// 界面投影，Phase 2 摘要/增量 stale 收敛/续跑一律消费本文件（SCSDK
/// 真仓实证：1982 目录全树裁决被 512 条落盘剪裁丢掉 74%，垃圾目录
/// 排序靠前吃光配额，vendor/项目子树裁决全丢、消费端防御性纳入 →
/// 全树当源码摘要）。旧任务无 sidecar → 回落 meta.inventory（向后兼容）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct InventorySidecar {
    /// 生成该裁决时的 VCS 锚（与 meta.anchored_commit 同值；核对用）。
    #[serde(default)]
    pub anchored_commit: Option<String>,
    /// 全树目录总数（= meta.inventory.total_dirs）。
    #[serde(default)]
    pub total_dirs: usize,
    /// **全量**裁决清单（不设上限）。
    #[serde(default)]
    pub dirs: Vec<DirClass>,
}

/// sidecar 落盘（原子写；失败上抛——Phase 1 收尾处转 fail，诚实停车）。
fn write_inventory_sidecar(info_root: &Path, sidecar: &InventorySidecar) -> Result<(), String> {
    let path = info_root.join(INVENTORY_SIDECAR_FILE);
    let json = serde_json::to_string_pretty(sidecar).map_err(|e| e.to_string())?;
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), json.as_bytes(), 0o600)
}

/// sidecar 摘除（best-effort；full 重置后清除陈旧裁决，防「meta 已空而
/// sidecar 还带着上一代裁决」的错配窗口）。
fn remove_inventory_sidecar(info_root: &Path) {
    let path = info_root.join(INVENTORY_SIDECAR_FILE);
    if path.exists() && !nemesis_utils::fsutil::remove_file_resilient(&path) {
        tracing::warn!(
            "[Tiangong] 陈旧盘点 sidecar 清理失败（{}）——留待下轮",
            path.display()
        );
    }
}

/// 全量盘点裁决加载（单一入口）：sidecar 在场且可解析 → 全量；否则回落
/// meta 投影（旧任务/首次续跑兼容——此时行为与旧版一致）。
fn load_full_inventory(info_root: &Path, meta_inv: &InventoryMeta) -> Vec<DirClass> {
    let path = info_root.join(INVENTORY_SIDECAR_FILE);
    match std::fs::read_to_string(&path) {
        Ok(raw) => match serde_json::from_str::<InventorySidecar>(&raw) {
            Ok(sc) => sc.dirs,
            Err(e) => {
                tracing::warn!(
                    "[Tiangong] 盘点 sidecar 损坏（{}）: {e}——回落 meta 投影",
                    path.display()
                );
                meta_inv.dirs.clone()
            }
        },
        Err(_) => meta_inv.dirs.clone(),
    }
}

/// 增量状态（B3；meta.incremental 持久形态——磁盘=真相：中断/停车后
/// resume 幂等重放删除臂、按 resummarize−done 重算摘要窗口、受影响链
/// 从三清单重推导）。增量开始即挂上、done 收口置 None。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct IncrementalState {
    /// 增量基线（上次 done 的锚 commit）。
    pub base_commit: String,
    /// 本次增量目标锚（开始即前移——中途停车后不可再点增量，续跑或全量；
    /// done 时成为新的对外锚）。
    pub target_commit: String,
    /// 目标锚时工作区是否脏（展示注记；增量本身只看 commit 差异）。
    pub target_dirty: bool,
    /// 待重摘要代码文件（code_root 相对，'/' 分隔；Phase 2 增量窗口 =
    /// resummarize − done）。
    #[serde(default)]
    pub resummarize: Vec<String>,
    /// 待删旧源路径（删除/改名旧臂；落盘时映射伴生删除——存源路径让
    /// 受影响链推导与 resummarize 同源）。
    #[serde(default)]
    pub delete: Vec<String>,
    /// 仅需重综合的锚文件（text-aggregate 变更——无伴生面，但目录
    /// TIANGONG.md 聚合消费其内容，须重综合）。
    #[serde(default)]
    pub touch: Vec<String>,
}

/// `tiangong.meta.json` 顶层形态（库自描述、跟着库走）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TiangongMeta {
    /// 生成代数；**成功（done）时 +1**（计划 §三「每次成功生成 +1」）。
    #[serde(default)]
    pub version: u64,
    /// VCS 锚（B3：git 锁定——full 锚 HEAD，增量锚 target）。
    #[serde(default)]
    pub anchored_commit: Option<String>,
    /// 锚定时工作区是否脏（锚 commit 之后有未提交改动；展示注记——增量
    /// 只看 commit 差异，未提交改动不进增量）。
    #[serde(default)]
    pub anchored_dirty: bool,
    /// 进行中的增量状态（增量开始挂上、done 收口置 None）。
    #[serde(default)]
    pub incremental: Option<IncrementalState>,
    #[serde(default)]
    pub generated_at: Option<String>,
    /// 生成用模型标签（全局默认模型；计划拍板 9）。
    #[serde(default)]
    pub model: Option<String>,
    /// [`TaskStatus`] 字符串。
    #[serde(default)]
    pub status: String,
    /// [`TaskPhase`] 字符串。
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub files: FilesMeta,
    #[serde(default)]
    pub inventory: InventoryMeta,
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
    /// 可续跑停车原因（stall：LLM 调用重试耗尽——限流/上游故障，resume
    /// 正门可续）。非 stalled 停车、任何新任务启动、done 均清空——只在
    /// 「停着」时有意义；status 投影整体序列化自动透出。
    #[serde(default)]
    pub pause_reason: Option<String>,
    /// 本代生成对应的运行留痕目录（相对 workspace，'/' 分隔；
    /// `<logs>/tiangong/runs/<prefix>_<ts>_<kind>`）。溯源入口：运行日志、
    /// 盘点分片原文都在里面。续跑重开新目录（覆盖写入）。
    #[serde(default)]
    pub run_dir: Option<String>,
}

impl TiangongMeta {
    pub fn fresh() -> Self {
        Self {
            status: TaskStatus::Idle.as_str().to_string(),
            phase: TaskPhase::Idle.as_str().to_string(),
            ..Default::default()
        }
    }

    pub fn meta_path(info_root: &Path) -> PathBuf {
        info_root.join(META_FILE_NAME)
    }

    /// 读取（缺席 → None；损坏 → WARN + None——库内容还在，重建即覆盖，
    /// 不 fail-closed 整个功能）。
    pub fn load(info_root: &Path) -> Option<Self> {
        let p = Self::meta_path(info_root);
        let raw = match std::fs::read_to_string(&p) {
            Ok(r) => r,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(e) => {
                tracing::warn!("[Tiangong] meta 读盘失败（{}）: {e}", p.display());
                return None;
            }
        };
        match serde_json::from_str(&raw) {
            Ok(m) => Some(m),
            Err(e) => {
                tracing::warn!(
                    "[Tiangong] meta 损坏（{}）: {e}——按无 meta 处理",
                    p.display()
                );
                None
            }
        }
    }

    /// 原子保存（tmp+rename；history 超 [`HISTORY_CAP`] 截旧）。
    pub fn save(&self, info_root: &Path) -> Result<(), String> {
        let mut body = self.clone();
        if body.history.len() > HISTORY_CAP {
            let excess = body.history.len() - HISTORY_CAP;
            body.history.drain(0..excess);
        }
        let json =
            serde_json::to_string_pretty(&body).map_err(|e| format!("serialize meta: {e}"))?;
        let p = Self::meta_path(info_root);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create info_root: {e}"))?;
        }
        nemesis_utils::write_file_atomic(&p.to_string_lossy(), json.as_bytes(), 0o600)
    }
}

// ── LLM 调用器（接 GatewayLlmInvoker；B1 stub 可注入）─────────────────

/// 调用器错误分臂（计划 §四调用器失效分臂）：`Absent` = 调用器缺席
/// （loop 重建/estop 窗口）→ 任务 paused 不进 gap；`Content` = 单次调用
/// 内容性失败 → 重试 → gap。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvokerError {
    Absent,
    Content(String),
}

pub trait TiangongLlmInvoker: Send + Sync {
    fn complete<'a>(
        &'a self,
        system: &'a str,
        user: String,
        max_tokens: u32,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<String, InvokerError>> + Send + 'a>,
    >;

    /// 实际执行的模型名（运行留痕用——裁决/摘要是哪个模型产的要可回查）。
    /// 调用器说不准 → None（留痕落引擎侧展示标签）。默认 None。
    fn model_name(&self) -> Option<String> {
        None
    }
}

// ── 事件（接 SSE tiangong_event；B1 内存 sink 供测试断言）──────────────

#[derive(Debug, Clone, Serialize)]
pub enum TiangongEvent {
    TaskStarted {
        code_root: String,
        mode: String,
    },
    PhaseChanged {
        code_root: String,
        phase: &'static str,
    },
    StatusChanged {
        code_root: String,
        status: &'static str,
    },
    FileDone {
        code_root: String,
        path: String,
    },
    FileGap {
        code_root: String,
        path: String,
        reason: String,
    },
    Finished {
        code_root: String,
        version: u64,
        done: usize,
        gap: usize,
    },
    Failed {
        code_root: String,
        reason: String,
    },
}

pub type EventSink = tokio::sync::mpsc::UnboundedSender<TiangongEvent>;

// ── 生成模式 ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum GenMode {
    Full,
    Incremental,
}

impl GenMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            GenMode::Full => "full",
            GenMode::Incremental => "incremental",
        }
    }
}

// ── 纯函数面（清单/映射/选型——单测钉死）───────────────────────────────────

/// 台账 history.mode 单一真相源：按产出方式记录（full / incremental）。
/// 增量状态在场 = incremental（含被中断后经 resume 续跑收口的增量——
/// resume 只是执行细节，不是版本出身，不进台账）；否则 full。
fn history_mode_for(has_incremental: bool) -> &'static str {
    if has_incremental {
        "incremental"
    } else {
        "full"
    }
}

/// 相对路径的文件名段（无 '/' = 整段）。
fn file_name_of(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

pub(crate) fn is_ignored_dir(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    IGNORE_DIRS.iter().any(|d| *d == lower)
}

pub(crate) fn is_ignored_file(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    IGNORE_FILES.iter().any(|f| *f == lower)
}

fn ext_of(name: &str) -> Option<String> {
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let ext = Path::new(name)
        .extension()?
        .to_string_lossy()
        .to_ascii_lowercase();
    Some(ext)
}

/// 代码文件判定：扩展名白名单 ∪ 知名无扩展名文件名白名单（CI）。
pub(crate) fn is_code_file(name: &str) -> bool {
    if let Some(ext) = ext_of(name) {
        return CODE_EXTS.iter().any(|e| *e == ext);
    }
    let lower = file_name_of(name).to_ascii_lowercase();
    NAME_WHITELIST.iter().any(|n| *n == lower)
}

/// 聚合文本文件判定（Phase 3 直接读；不逐文件摘要）。
pub(crate) fn is_text_aggregate_file(name: &str) -> bool {
    if let Some(ext) = ext_of(name) {
        return TEXT_AGGREGATE_EXTS.iter().any(|e| *e == ext);
    }
    let lower = file_name_of(name).to_ascii_lowercase();
    DOT_TEXT_NAMES.iter().any(|n| *n == lower)
}

/// 相对路径归一（'\'→'/'、剥 "./" 前缀与尾 '/'；空 → "."）。盘点回读与
/// 本地枚举两侧同源归一，路径字符串才有可比性。
pub(crate) fn norm_rel(s: &str) -> String {
    let mut s = s.trim().replace('\\', "/");
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped.to_string();
    }
    while s.ends_with('/') && s.len() > 1 {
        s.pop();
    }
    if s.is_empty() { ".".to_string() } else { s }
}

/// 伴生映射：`<code_rel>` → `<code_rel>.md`（同层伴生；计划拍板 5）。
/// 拒绝 `..` 组件（越界防御第一闸；写侧还有 info_root 前缀校验兜底）。
pub fn companion_rel_for(code_rel: &Path) -> Result<PathBuf, String> {
    let mut out = PathBuf::new();
    for comp in code_rel.components() {
        let c = comp.as_os_str().to_string_lossy();
        if c == ".." {
            return Err(format!("非法相对路径组件（{c}）: {}", code_rel.display()));
        }
        if c == "." {
            continue;
        }
        out.push(c.as_ref());
    }
    let name = out
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| format!("相对路径缺文件名: {}", code_rel.display()))?;
    out.set_file_name(format!("{name}.md"));
    Ok(out)
}

/// 候选路径必须落在 info_root 子树内（写范围钉死第二闸；单一真相源 =
/// nemesis-config `path_components_prefix_of`，与围栏/重定向同源）。
pub fn within_info_root(info_root: &Path, candidate: &Path) -> bool {
    path_components_prefix_of(info_root, candidate)
}

/// 路径等价（组件级；Windows 大小写不敏感，其余平台敏感）。pair 引用键
/// （code_root 绝对路径 = pair 身份，计划 §六）的比对入口。
pub fn same_path(a: &str, b: &str) -> bool {
    path_identity_components(a).eq(path_identity_components(b))
}

fn path_identity_components(path: &str) -> impl Iterator<Item = String> + '_ {
    Path::new(path).components().map(|component| {
        let name = component.as_os_str().to_string_lossy().into_owned();
        if cfg!(windows) {
            name.to_ascii_lowercase()
        } else {
            name
        }
    })
}

/// 树枚举产物（相对路径，'/' 分隔；"." 代表根目录）。
#[derive(Debug, Default)]
pub struct TreeListing {
    pub dirs: Vec<String>,
    pub files: Vec<String>,
    pub truncated: bool,
}

/// 目录树枚举：ignore 黑名单先于 LLM 硬剪枝；read_dir 结果显式排序
/// （NTFS/ext4 字典序纪律）；链接条目不进清单（F2 防线：`file_type()`
/// 不穿越链接——目录/文件链接整体跳过，界外内容不得经枚举面进知识库，
/// 同时防环）。
pub fn enumerate_tree(code_root: &Path) -> std::io::Result<TreeListing> {
    let mut listing = TreeListing::default();
    listing.dirs.push(".".to_string());
    let mut count = 0usize;
    walk(code_root, "", &mut listing, 0, &mut count)?;
    listing.dirs.sort();
    listing.files.sort();
    Ok(listing)
}

fn walk(
    root: &Path,
    rel: &str,
    listing: &mut TreeListing,
    depth: usize,
    count: &mut usize,
) -> std::io::Result<()> {
    if depth > MAX_TREE_DEPTH || *count > MAX_TREE_ENTRIES {
        listing.truncated = true;
        return Ok(());
    }
    let dir_abs = if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let mut entries: Vec<std::fs::DirEntry> =
        std::fs::read_dir(&dir_abs)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        *count += 1;
        if *count > MAX_TREE_ENTRIES {
            listing.truncated = true;
            return Ok(());
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let child_rel = if rel.is_empty() {
            name.clone()
        } else {
            format!("{rel}/{name}")
        };
        // file_type() 不穿越链接（BUG-20261204-028 同族纪律）：链接条目
        // 无论指向目录还是文件都不进清单——e.metadata() 会跟随链接把界外
        // 目标的形态/内容带进枚举面。
        let Ok(ft) = e.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_dir() {
            if is_ignored_dir(&name) {
                continue;
            }
            listing.dirs.push(child_rel.clone());
            walk(root, &child_rel, listing, depth + 1, count)?;
        } else if ft.is_file() {
            if is_ignored_file(&name) {
                continue;
            }
            listing.files.push(child_rel);
        }
    }
    Ok(())
}

/// 目录树投影（盘点 LLM 输入；D/F 行标记，有界截断）。
/// 盘点分片（B4 真仓库试点规模缺陷根修：单次盘点调用在真实仓库两头撞墙
/// ——①输出侧：逐目录 JSON 随目录数线性膨胀，任何合理 max_tokens 都装不
/// 下（1288 目录 ≈ 4 万 token）；②输入侧：单投影字符帽把半仓目录截掉，
/// 模型对没见过的子树零裁决。改为子树分片：顶层组件分桶 → 整桶贪心装片
/// → 超限桶按下一级组件递归细分 → 平坦超限桶硬切并带截断注记；逐片调用
/// 后 [`merge_inventory_dirs`] 合并。每目录附直系文件名提示行（≤
/// INVENTORY_FILE_HINT_MAX 个名字 + +N 折叠），给模型分类依据；提示行不
/// 以 "D " 开头——TestAIServer 桩盘点判别只扫 `D ` 行，格式天然兼容。
pub(crate) fn build_inventory_chunks(listing: &TreeListing) -> Vec<String> {
    // 每目录直系文件名提示（basename 分组；listing.files 已排序 → 组内名
    // 字有序）。
    let mut direct: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for f in &listing.files {
        let (parent, base) = match f.rsplit_once('/') {
            Some((p, b)) => (p, b),
            None => (".", f.as_str()),
        };
        direct.entry(parent).or_default().push(base);
    }
    // 逻辑行单元 = D 行 + 直系文件提示行（拼接进同一 String——硬切按单元
    // 走，提示行永不与所属 D 行分离）。
    let mut lines: Vec<String> = Vec::new();
    for d in &listing.dirs {
        let mut unit = format!("D {d}");
        if let Some(names) = direct.get(d.as_str()) {
            let shown = names.len().min(INVENTORY_FILE_HINT_MAX);
            let mut hint = String::from("\n  · ");
            for (i, name) in names.iter().enumerate().take(shown) {
                if i > 0 {
                    hint.push_str(", ");
                }
                hint.push_str(name);
            }
            if names.len() > shown {
                hint.push_str(&format!(" (+{})", names.len() - shown));
            }
            unit.push_str(&hint);
        }
        lines.push(unit);
    }
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    pack_inventory_lines(&lines, 0, &mut cur, &mut out);
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// 行归属路径（从逻辑行单元提取：首行 "D <path>"）。
fn inventory_line_path(line: &str) -> &str {
    let first = line.lines().next().unwrap_or("");
    first.strip_prefix("D ").unwrap_or(first).trim()
}

/// 第 depth 级组件的桶键（路径不足 depth 级 = 全路径作键； guarantees 同
/// 键前缀一致，子桶仍保子树局部性）。
fn inventory_bucket_key(path: &str, depth: usize) -> String {
    let comps: Vec<&str> = path.split('/').collect();
    if comps.len() <= depth {
        path.to_string()
    } else {
        comps[..=depth].join("/")
    }
}

/// 贪心装片：整组放得下（含当前片余量）就整组进；放不下整组且组内可按
/// 下一级组件再分 → 递归细分；不可再分（单一子桶）→ 硬切（每片填满
/// cap，末片若被切走内容则带诚实截断注记）。
fn pack_inventory_lines(lines: &[String], depth: usize, cur: &mut String, out: &mut Vec<String>) {
    let unit_len = |l: &String| l.len() + 2; // 行间两个换行（单元内部已有 1 个）
    let total: usize = lines.iter().map(unit_len).sum();
    let cur_fits = |c: &String, add: usize| c.len() + add <= INVENTORY_CHUNK_CAP_CHARS;
    if total <= INVENTORY_CHUNK_CAP_CHARS {
        if !cur_fits(cur, total) && !cur.is_empty() {
            out.push(std::mem::take(cur));
        }
        for l in lines {
            if !cur.is_empty() {
                cur.push('\n');
            }
            cur.push_str(l);
        }
        return;
    }
    // 按下一级组件分桶（BTreeMap 保序 = 确定性；克隆行文本换类型平整）。
    let mut subs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for l in lines {
        let key = inventory_bucket_key(inventory_line_path(l), depth);
        subs.entry(key).or_default().push(l.clone());
    }
    if subs.len() <= 1 {
        // 不可再分（同级组件全同名 / 无更深组件）→ 硬切。
        hard_split_inventory(lines, cur, out);
        return;
    }
    for (_, group) in subs {
        pack_inventory_lines(&group, depth + 1, cur, out);
    }
}

/// 硬切：按单元逐行填片，超出 cap 即在当前片尾带截断注记并开新片
/// （单元 = D 行+提示行自包含，跨片续行仍按全路径可独立裁决）。
fn hard_split_inventory(lines: &[String], cur: &mut String, out: &mut Vec<String>) {
    for l in lines {
        let add = l.len() + 2;
        if cur.len() + add > INVENTORY_CHUNK_CAP_CHARS {
            cur.push_str("\n…[目录树已截断]");
            out.push(std::mem::take(cur));
        }
        if !cur.is_empty() {
            cur.push('\n');
        }
        cur.push_str(l);
    }
}

/// 逐片盘点结果合并：按路径 keep-first 去重（片序传入，顺序稳定）。
/// **刻意不设枚举白名单**——stale inventory 收敛契约依赖「枚举外目录」
/// 的裁决条目（ignore 黑名单剪枝目录的 include=false 是硬底线记录，
/// 复盘实测：白名单把它滤掉会让增量把黑名单目录变更当无记录纳入）；
/// 模型自补条目（实测 432 目录片回 434 条）按裁决心智保留。
fn merge_inventory_dirs(parts: Vec<Vec<DirClass>>, merged: &mut Vec<DirClass>) {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for part in parts {
        for d in part {
            if !seen.insert(d.path.clone()) {
                continue;
            }
            merged.push(d);
        }
    }
}

/// 盘点 JSON 解析（剥代码围栏 + 首尾大括号切片；非法 → Err）。
pub fn parse_inventory_json(text: &str) -> Result<Vec<DirClass>, String> {
    let cleaned = strip_code_fences(text);
    let start = cleaned.find('{').ok_or("输出中找不到 JSON 对象")?;
    let end = cleaned.rfind('}').ok_or("输出中找不到 JSON 收尾")?;
    if end < start {
        return Err("JSON 括号次序异常".to_string());
    }
    #[derive(Deserialize)]
    struct Doc {
        dirs: Vec<DirClass>,
    }
    let doc: Doc = serde_json::from_str(cleaned[start..=end].trim())
        .map_err(|e| format!("JSON 解析失败: {e}"))?;
    Ok(doc
        .dirs
        .into_iter()
        .map(|mut d| {
            d.path = norm_rel(&d.path);
            // 非法分类收敛为 other（LLM 输出不炸引擎）。
            if !matches!(
                d.category.as_str(),
                "code" | "docs" | "config" | "third-party" | "build-output" | "other"
            ) {
                d.category = "other".to_string();
            }
            d
        })
        .collect())
}

fn strip_code_fences(text: &str) -> &str {
    let t = text.trim();
    if let Some(rest) = t.strip_prefix("```") {
        // 跳过语言标记行。
        let rest = rest.split_once('\n').map(|(_, r)| r).unwrap_or(rest);
        if let Some(body) = rest.strip_suffix("```") {
            return body.trim();
        }
    }
    t
}

/// 按盘点裁决选码文件：白名单命中 + 最近祖先目录裁决（无记录 → 防御性
/// 纳入——盘点漏项不静默丢文件；计划 §三 stale inventory 语义同向）。
pub fn select_code_files(listing: &TreeListing, inventory: &[DirClass]) -> Vec<String> {
    let decisions: HashMap<&str, bool> = inventory
        .iter()
        .map(|d| (d.path.as_str(), d.include))
        .collect();
    let mut out = Vec::new();
    for f in &listing.files {
        if is_ignored_file(file_name_of(f)) || !is_code_file(f) {
            continue;
        }
        if dir_decided_included(f, &decisions) {
            out.push(f.clone());
        }
    }
    out.sort();
    out
}

/// 最近祖先裁决：从文件父目录向上找最长匹配的盘点条目（深度 0 = 根 "."，
/// 任何实体目录裁决都压过根）；无记录 → true（防御性纳入）。
fn dir_decided_included(file_rel: &str, decisions: &HashMap<&str, bool>) -> bool {
    nearest_verdict(file_rel, decisions)
        .map(|(_, inc)| inc)
        .unwrap_or(true)
}

/// 最近祖先裁决定位（选码依据溯源面）：从文件父目录向上找最长匹配的
/// 盘点条目（深度 0 = 根 "."，任何实体目录裁决都压过根），返回
/// (裁决目录, include)；**无任何祖先目录有盘点记录 → None**（调用方
/// 防御性纳入——这是「盘点漏项」的信号，选码留痕单列计数）。
fn nearest_verdict<'a>(
    file_rel: &str,
    decisions: &HashMap<&'a str, bool>,
) -> Option<(&'a str, bool)> {
    let mut cur = Path::new(file_rel).parent();
    let mut best: Option<(usize, &'a str, bool)> = None;
    while let Some(d) = cur {
        let rel = norm_rel(&d.to_string_lossy());
        if let Some((&dir, &inc)) = decisions.get_key_value(rel.as_str()) {
            let depth = if dir == "." {
                0
            } else {
                dir.split('/').count()
            };
            if best.map(|(bd, _, _)| depth > bd).unwrap_or(true) {
                best = Some((depth, dir, inc));
            }
        }
        cur = d.parent();
    }
    best.map(|(_, dir, inc)| (dir, inc))
}

// ── git 锚定与增量（计划 §三）────────────────────────────────────────

/// 单条 diff 变更（`git diff --name-status -z` 解析产物）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitChange {
    /// 首字符状态：A/M/D/T/R/C（U/X 等未合并态由调用方跳过）。
    pub status: char,
    /// 旧路径（仓库根相对；非 R/C 时 = 唯一路径）。
    pub path_old: String,
    /// 新路径（仅 R/C 双路径形态）。
    pub path_new: Option<String>,
}

/// `-z` 流解析：NUL 分隔——每条目先状态码（R100/C75 形态取首字符），
/// 随后路径 1~2 个（R/C 两个）。畸形尾部诚实截断（不 panic 不猜测）。
pub(crate) fn parse_name_status_z(raw: &str) -> Vec<GitChange> {
    let mut parts = raw.split('\0').filter(|s| !s.is_empty());
    let mut out = Vec::new();
    while let Some(status_field) = parts.next() {
        let status = status_field.chars().next().unwrap_or('M');
        let Some(old) = parts.next() else {
            break;
        };
        let new = if matches!(status, 'R' | 'C') {
            match parts.next() {
                Some(n) if !n.is_empty() => Some(n.to_string()),
                // 畸形：rename 缺新路径，诚实截断。
                _ => break,
            }
        } else {
            None
        };
        out.push(GitChange {
            status,
            path_old: old.to_string(),
            path_new: new,
        });
    }
    out
}

/// git spawn 单一出口（BUG-20261223-021）：release gateway 是 windows 子
/// 系统进程（无 console），git 每次 spawn 默认分配新可见 console——桌面黑窗
/// 闪烁 + conhost 创建 ~200ms/spawn 纯开销（tiangong 锚点双 spawn 实测
/// ~450ms）。CREATE_NO_WINDOW 只压 console 分配，piped IO 不受影响。
/// （main.rs 顶部纪律：生产路径 spawn 一律 CREATE_NO_WINDOW）
fn git_command(cwd: &Path, args: &[&str]) -> std::process::Command {
    let mut c = std::process::Command::new("git");
    c.args(args).current_dir(cwd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<String, String> {
    let out = git_command(cwd, args)
        .output()
        .map_err(|e| format!("git {} 调用失败: {e}", args.join(" ")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail = stderr.trim().lines().last().unwrap_or("").to_string();
        return Err(format!("git {} 失败: {tail}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 包围 code_root 的仓库根（git rev-parse --show-toplevel）。
fn git_repo_root(code_root: &Path) -> Result<PathBuf, String> {
    let out = run_git(code_root, &["rev-parse", "--show-toplevel"])?;
    let p = PathBuf::from(out.trim());
    if !p.is_dir() {
        return Err(format!("git 仓库根不可用（{}）", p.display()));
    }
    Ok(p)
}

fn git_head(code_root: &Path) -> Result<String, String> {
    Ok(run_git(code_root, &["rev-parse", "HEAD"])?
        .trim()
        .to_string())
}

/// anchored commit 是否在当前历史（漂移防御；退出码 1 = 不是祖先，
/// 其他非零 = 调用本身失败——bad object 等诚实上抛，不归入漂移）。
fn git_is_ancestor(code_root: &Path, base: &str) -> Result<bool, String> {
    let out = git_command(code_root, &["merge-base", "--is-ancestor", base, "HEAD"])
        .output()
        .map_err(|e| format!("git merge-base 调用失败: {e}"))?;
    if out.status.success() {
        return Ok(true);
    }
    if out.status.code() == Some(1) {
        return Ok(false);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(format!(
        "git merge-base --is-ancestor 失败: {}",
        stderr.trim()
    ))
}

/// 工作区是否脏（锚注记；探测失败 = false，不炸主流程）。
fn git_dirty(code_root: &Path) -> bool {
    match run_git(code_root, &["status", "--porcelain"]) {
        Ok(s) => !s.trim().is_empty(),
        Err(_) => false,
    }
}

/// diff 路径（仓库根相对）→ code_root 相对（剥前缀）。双方先
/// canonicalize（Windows TEMP 常为 8.3 短名而 git 输出长名——组件级
/// 比对前必须归一），组件级大小写不敏感前缀比对（Windows 常态），输出
/// 保原字节；前缀外 → None（调用方跳过）。
fn strip_repo_prefix(repo_root: &Path, code_root: &Path, rel: &str) -> Option<String> {
    let repo = repo_root.canonicalize().ok()?;
    let code = code_root.canonicalize().ok()?;
    strip_repo_prefix_ci(&repo, &code, rel)
}

/// 纯函数核（canonicalize 后的双方；单测钉死）。
pub(crate) fn strip_repo_prefix_ci(
    repo_root: &Path,
    code_root: &Path,
    rel: &str,
) -> Option<String> {
    let fold = |c: &std::ffi::OsStr| c.to_string_lossy().to_ascii_lowercase();
    let repo_comps: Vec<String> = repo_root
        .components()
        .map(|c| fold(c.as_os_str()))
        .collect();
    let code_comps: Vec<String> = code_root
        .components()
        .map(|c| fold(c.as_os_str()))
        .collect();
    if repo_comps.len() > code_comps.len() || repo_comps != code_comps[..repo_comps.len()] {
        // code_root 不在仓库内（异常配置）——全部变更跳过（诚实空集）。
        return None;
    }
    let strip = code_comps.len() - repo_comps.len();
    if strip == 0 {
        // code_root == 仓库根：rel 已是 code_root 相对。
        return if rel.is_empty() {
            None
        } else {
            Some(rel.to_string())
        };
    }
    let rel_comps: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    if rel_comps.len() < strip {
        return None;
    }
    // 前导组件必须逐字节归一后等于 code_root 的仓库内后缀——否则 rel 不在
    // code_root 内（仓库其他目录的变更 / 仓库根文件），诚实拒绝（按组件数
    // 硬剥会产出错位映射「other/x.rs→x.rs」或空串「README.md→""」）。
    let code_suffix = &code_comps[repo_comps.len()..];
    if rel_comps[..strip]
        .iter()
        .map(|c| c.to_ascii_lowercase())
        .ne(code_suffix.iter().cloned())
    {
        return None;
    }
    let stripped = rel_comps[strip..].join("/");
    if stripped.is_empty() {
        // rel 正好是 code_root 目录本身（diff 不该出现；防御）。
        return None;
    }
    Some(stripped)
}

/// diff 变更集（计划 §三：A/M → 重摘要；D/R 旧名 → 伴生删除镜像；R/C
/// 跨界双臂按各自在界性收敛；C 旧臂不删——旧文件还在）。返回
/// (upsert, delete)，均为 code_root 相对**源路径**（删除臂落盘时映射伴生）。
fn collect_diff_changes(
    repo_root: &Path,
    code_root: &Path,
    base: &str,
    head: &str,
) -> Result<(Vec<String>, Vec<String>), String> {
    let raw = run_git(
        repo_root,
        &["diff", "--name-status", "-M", "-z", base, head],
    )?;
    let mut upsert: BTreeSet<String> = BTreeSet::new();
    let mut delete: BTreeSet<String> = BTreeSet::new();
    for ch in parse_name_status_z(&raw) {
        match ch.status {
            'A' | 'M' | 'T' => {
                if let Some(rel) = strip_repo_prefix(repo_root, code_root, &ch.path_old) {
                    upsert.insert(rel);
                }
            }
            'D' => {
                if let Some(rel) = strip_repo_prefix(repo_root, code_root, &ch.path_old) {
                    delete.insert(rel);
                }
            }
            'R' | 'C' => {
                let old = strip_repo_prefix(repo_root, code_root, &ch.path_old);
                let new = ch
                    .path_new
                    .as_deref()
                    .and_then(|n| strip_repo_prefix(repo_root, code_root, n));
                let is_copy = ch.status == 'C';
                match (old, new) {
                    (Some(o), Some(n)) => {
                        if !is_copy {
                            delete.insert(o);
                        }
                        upsert.insert(n);
                    }
                    // 旧内新外（R）：镜像删除；C 不删。
                    (Some(o), None) if !is_copy => {
                        delete.insert(o);
                    }
                    // 旧外新内：等同新增。
                    (None, Some(n)) => {
                        upsert.insert(n);
                    }
                    _ => {}
                }
            }
            // U/X 等未合并态不进增量——诚实跳过。
            _ => {}
        }
    }
    Ok((upsert.into_iter().collect(), delete.into_iter().collect()))
}

/// 全量锚定：HEAD + dirty（git 缺席/失败 → (None, false)——无锚照旧，
/// 增量入口诚实拒绝）。
fn anchor_head(code_root: &Path) -> (Option<String>, bool) {
    let head = git_head(code_root).ok();
    let dirty = git_dirty(code_root);
    (head, dirty)
}

// ── zip 备份（计划 §三：所有 full 前都备份——覆盖性破坏的唯一回退面）──

/// 备份目录（`<workspace>/logs/tiangong/backups/`；logs_sweeper 白名单
/// 域外，引擎自管保留 5 份——计划 §三）。
fn backup_dir_of(workspace: &Path) -> PathBuf {
    workspace.join("logs").join("tiangong").join("backups")
}

/// 运行留痕根目录（`<workspace>/logs/tiangong/runs/`；与 backups 同域，
/// logs_sweeper 白名单域外，引擎自管保留 5 份）。
fn runs_dir_of(workspace: &Path) -> PathBuf {
    workspace.join("logs").join("tiangong").join("runs")
}

/// 运行留痕目录名前缀（同 pair 归组；与备份同源 sanitize）。
fn run_dir_prefix(code_root_label: &str) -> String {
    nemesis_utils::sanitize_path_segment(code_root_label)
}

/// 留痕目录名归属判定（严格形态）：引擎
/// 产物名恒为 `{prefix}_{ts}_{kind}`，ts 恒为 `%Y%m%d-%H%M%S%.3f`
/// （8 位日期 + `-` + 6 位时刻 + `.` + 3 位毫秒），kind ∈ [`RUN_KINDS`]。
/// 裸 `starts_with(prefix_)` 会被 sanitize 前缀碰撞打穿——code root
/// `D:\work` 与 `D:\work\x` 的 sanitize 前缀 `D__work` 是 `D__work_x_…`
/// 的真前缀，prune 会把邻库留痕簿计数进来一起删（备份面 2026-12-04
/// 第三轮自查同源缺陷：清单误归属/prune 跨项目误删）。
fn run_dir_belongs_to(name: &str, prefix: &str) -> bool {
    let Some(rest) = name.strip_prefix(prefix) else {
        return false;
    };
    let Some(ts_kind) = rest.strip_prefix('_') else {
        return false;
    };
    let Some(sep) = ts_kind.find('_') else {
        return false;
    };
    let (ts, kind) = (&ts_kind[..sep], &ts_kind[sep + 1..]);
    let b = ts.as_bytes();
    b.len() == 19
        && b[8] == b'-'
        && b[15] == b'.'
        && b[..8].iter().all(u8::is_ascii_digit)
        && b[9..15].iter().all(u8::is_ascii_digit)
        && b[16..].iter().all(u8::is_ascii_digit)
        && RUN_KINDS.contains(&kind)
}

/// base → target 相对路径标签（'/' 分隔；越出 base 回落 Err——调用方降级
/// 用绝对路径原文）。
fn pathdiff_rel(base: &Path, target: &Path) -> Result<String, ()> {
    target
        .strip_prefix(base)
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .map_err(|_| ())
}

/// 运行留痕目录清理：同前缀保留最近 [`RUN_JOURNAL_KEEP`] 个（目录名内嵌
/// ts → 字典序即时间序；镜像 prune_backups 语义，对象是目录）。候选过滤
/// 走 [`run_dir_belongs_to`] 严格形态（裸前缀会被 sanitize 碰撞打穿，
/// 跨 pair 误删邻库留痕）。
fn prune_run_dirs(runs_root: &Path, prefix: &str, keep: usize) {
    let Ok(rd) = std::fs::read_dir(runs_root) else {
        return;
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| run_dir_belongs_to(n, prefix))
        .collect();
    names.sort();
    names.reverse();
    for stale in names.into_iter().skip(keep) {
        let p = runs_root.join(&stale);
        if !nemesis_utils::fsutil::remove_dir_all_resilient(&p) {
            tracing::warn!(
                "[Tiangong] 旧运行留痕目录清理失败（{}）——留待下轮",
                p.display()
            );
        }
    }
}

/// RunStart 的配置快照（排查「为什么到 N 个就停」「并发多少」不必回翻
/// config——留痕自描述）。
#[derive(Debug, Serialize)]
struct RunCfg {
    max_files_per_run: u64,
    concurrency: usize,
    file_retry: usize,
    single_file_read_cap_bytes: u64,
}

impl RunCfg {
    fn of(cfg: &TiangongConfig) -> Self {
        Self {
            max_files_per_run: cfg.max_files_per_run,
            concurrency: cfg.concurrency,
            file_retry: cfg.file_retry,
            single_file_read_cap_bytes: cfg.single_file_read_cap_bytes,
        }
    }
}

/// 增量画像（三清单规模；清单本体住 meta.incremental、done 收口即摘——
/// 留痕是 done 之后「这次增量动了多大面」的唯一回查面）。
#[derive(Debug, Serialize)]
struct IncrementalBrief {
    base_commit: String,
    target_commit: String,
    resummarize: usize,
    delete: usize,
    touch: usize,
}

impl IncrementalBrief {
    fn of(inc: &IncrementalState) -> Self {
        Self {
            base_commit: inc.base_commit.clone(),
            target_commit: inc.target_commit.clone(),
            resummarize: inc.resummarize.len(),
            delete: inc.delete.len(),
            touch: inc.touch.len(),
        }
    }
}

/// 运行留痕事件（JSONL 逐行；`at` 由 [`RunJournal::log`] 统一注入）。
/// `op` 名即 serde 变体名（PascalCase）。
#[derive(Debug, Serialize)]
#[serde(tag = "op")]
enum JournalEvent {
    /// 任务启动（一次 run_task 调用 = 一条）。
    RunStart {
        kind: &'static str,
        code_root: String,
        info_root: String,
        model: String,
        /// 上一棒留痕目录（续跑/增量的回链；首次或盘上 meta 无记录 = 无键）。
        #[serde(skip_serializing_if = "Option::is_none")]
        prev_run: Option<String>,
        cfg: RunCfg,
    },
    /// 版本锚定（meta 装配后：本轮产出对应哪个 commit；增量带画像）。
    Anchor {
        #[serde(skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
        dirty: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        incremental: Option<IncrementalBrief>,
    },
    /// 相位推进（set_phase 单点注入；from = 前值原文）。
    Phase { from: String, to: String },
    /// full 前备份落位（覆盖性破坏的回退面在哪）。
    Backup { file: String, version_before: u64 },
    /// 目录树枚举画像（盘点输入面；truncated = 触顶截断，截掉的部分
    /// 既不进盘点也不进知识库）。
    TreeListed {
        dirs: usize,
        files: usize,
        truncated: bool,
    },
    /// 盘点分片：一次分片的调用画像（attempts = 实际尝试次数；原文另存
    /// `inventory/chunk_NN.user.txt` + `chunk_NN.attemptK.response.txt`）。
    InventoryChunk {
        idx: usize,
        total: usize,
        dirs_in: usize,
        attempts: usize,
        ok: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        duration_ms: u128,
    },
    /// 盘点收口：shown = 送给模型的目录数；missing = 模型没给裁决的目录
    /// 数（漏裁信号——其下文件按最近祖先裁决/无记录防御性纳入）。
    InventoryDone {
        total_dirs: usize,
        include: usize,
        exclude: usize,
        shown: usize,
        missing: usize,
        sidecar_written: bool,
    },
    /// Phase 2 选码：树内文件数 / 盘点裁决选中数 / 本窗口待做数 /
    /// 孤儿伴生清扫数 / 无任何祖先盘点记录的纳入数（防御性纳入信号）。
    /// 逐文件依据另存 `selected_files.txt`（文件 ← 裁决目录）。
    SelectFiles {
        tree_files: usize,
        selected: usize,
        jobs: usize,
        orphans_swept: usize,
        undecided: usize,
    },
    /// 单文件摘要成功（重试次数 + 墙钟 + 摘要字符数；模型响应本体 = 伴生 `.md`）。
    FileDone {
        path: String,
        attempts: usize,
        duration_ms: u128,
        /// 摘要正文字符数（含截断疑似标注后的最终形态）。
        chars: usize,
    },
    /// 单文件失败进 gap（原因原文）。
    FileGap { path: String, reason: String },
    /// 目录综合成功（墙钟；产物 = 该目录 TIANGONG.md）。子目录喂入
    /// 三计数 + 输出字符数 + 引擎是否追加了导航节（2026-12-08 内容
    /// 质量批：枢纽页输入缩水/输出截断的可溯源面）。
    Synth {
        dir: String,
        duration_ms: u128,
        /// 直接子目录总数（含无子页的）。
        children_total: usize,
        /// 盘上有子页、进了材料的子目录数。
        children_paged: usize,
        /// 被缩水截取的子页数（0 = 全文喂入）。
        children_clipped: usize,
        /// 产物字符数（含引擎追加的导航节）。
        output_chars: usize,
        /// 引擎是否追加了「## 子目录」导航节。
        listing_appended: bool,
    },
    /// 引擎删了东西（伴生/目录文档；逐条清单另存
    /// `removed-<reason>.txt`——「某个 .md 怎么没了」的回查面）。
    Removed { reason: &'static str, count: usize },
    /// 停车/收口（status 原文；reason 仅 fail/stall/可解释停车带）。
    Stop {
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// 任务完成收口（版本 + 台账口径）。
    Done {
        version: u64,
        files_done: usize,
        gap: usize,
        mode: &'static str,
    },
}

/// 逐事件 JSONL 行（时间戳在信封层，不污染各事件字段）。
#[derive(Debug, Serialize)]
struct JournalLine<'a> {
    at: String,
    #[serde(flatten)]
    ev: &'a JournalEvent,
}

/// 运行留痕写入器（best-effort：留痕任何失败只 debug 记账，绝不影响任务
/// 本体——审计面不能成为可用性风险）。目录布局：
/// `<runs>/<prefix>_<ts>_<kind>/journal.jsonl`（事件链，一行一事件）+
/// `inventory/chunk_NN.user.txt` + `inventory/chunk_NN.attemptK.response.txt`
/// （盘点分片的提示词/逐次模型响应原文——裁决溯源的第一现场）+
/// `selected_files.txt`（选码依据：文件 ← 裁决目录）+
/// `removed-<reason>.txt`（引擎删除清单）。
///
/// 「每一步的输入输出去哪查」：盘点 = 本目录原文；单文件摘要的响应 =
/// 伴生 `.md`、综合的响应 = `TIANGONG.md`（产物即响应）；两者的提示词
/// 由源文件/伴生确定性拼装（锚 commit 在 meta，可复现）——不重复落盘
/// （C 盘纪律：留痕体量有界，只存别处没有的现场）。
struct RunJournal {
    dir: PathBuf,
    file: StdMutex<Option<std::fs::File>>,
}

impl RunJournal {
    /// 打开（目录创建失败/文件打不开 = 留痕禁用 + WARN，不拦任务）。
    fn open(workspace: &Path, code_root_label: &str, kind: &'static str) -> Self {
        let runs_root = runs_dir_of(workspace);
        let prefix = run_dir_prefix(code_root_label);
        let ts = chrono::Local::now().format("%Y%m%d-%H%M%S%.3f");
        let dir = runs_root.join(format!("{prefix}_{ts}_{kind}"));
        let file = std::fs::create_dir_all(dir.join("inventory"))
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(dir.join("journal.jsonl"))
            })
            .map_err(|e| e.to_string());
        if let Err(e) = &file {
            tracing::warn!(
                "[Tiangong] 运行留痕目录不可用（{}）: {e}——本次运行不留痕",
                dir.display()
            );
        }
        if file.is_ok() {
            prune_run_dirs(&runs_root, &prefix, RUN_JOURNAL_KEEP);
        }
        Self {
            dir,
            file: StdMutex::new(file.ok()),
        }
    }

    /// 相对 workspace 的展示路径（meta.run_dir 存这个；'/' 分隔）。
    fn rel_label(&self, workspace: &Path) -> String {
        pathdiff_rel(workspace, &self.dir)
            .unwrap_or_else(|_| self.dir.to_string_lossy().into_owned())
    }

    /// 追加事件（best-effort）。
    fn log(&self, ev: JournalEvent) {
        let Ok(mut slot) = self.file.lock() else {
            return;
        };
        let Some(f) = slot.as_mut() else {
            return;
        };
        let line = JournalLine {
            at: chrono::Utc::now().to_rfc3339(),
            ev: &ev,
        };
        match serde_json::to_string(&line) {
            Ok(mut s) => {
                s.push('\n');
                if let Err(e) = f.write_all(s.as_bytes()).and_then(|()| f.flush()) {
                    tracing::debug!("[Tiangong] 留痕写入失败（{}）: {e}", self.dir.display());
                }
            }
            Err(e) => tracing::debug!("[Tiangong] 留痕序列化失败: {e}"),
        }
    }

    /// 原文附件（盘点分片提示词/模型响应；best-effort）。
    fn note_raw(&self, rel: &str, content: &str) {
        let abs = self.dir.join(rel);
        if let Some(parent) = abs.parent()
            && let Err(e) = std::fs::create_dir_all(parent)
        {
            tracing::debug!("[Tiangong] 留痕附件目录创建失败: {e}");
            return;
        }
        if let Err(e) = std::fs::write(&abs, content) {
            tracing::debug!("[Tiangong] 留痕附件写入失败（{}）: {e}", abs.display());
        }
    }
}

/// 删除清单留痕（Removed 事件 + 逐条附件 `removed-<reason>.txt`；空清单
/// 不留——幂等重放的第二次本就为空，不造「删了 0 个」的噪声行）。
fn journal_removed(journal: &RunJournal, reason: &'static str, removed: &[String]) {
    if removed.is_empty() {
        return;
    }
    journal.note_raw(&format!("removed-{reason}.txt"), &removed.join("\n"));
    journal.log(JournalEvent::Removed {
        reason,
        count: removed.len(),
    });
}

/// info_root 是否有内容（空库 = 首次生成，无备份对象）。
/// 三态（BUG-20261223-056）：目录缺席 = `Ok(false)`（合法空库）；其余打开
/// 失败 / 首条目读不出 = `Err`——「读不出」不得混同「空库」跳过覆盖前
/// 备份（覆盖性破坏的唯一回退面，fail-closed）。
fn info_root_has_content(info_root: &Path) -> std::io::Result<bool> {
    match std::fs::read_dir(info_root) {
        Ok(mut it) => has_content_from_first(it.next()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// [`info_root_has_content`] 的首条目判定核（BUG-20261223-056 回归锁经注入
/// 覆盖「首条目读不出」臂——std ReadDir 无真 OS 确定性触发形态）。
fn has_content_from_first(
    first: Option<std::io::Result<std::fs::DirEntry>>,
) -> std::io::Result<bool> {
    match first {
        Some(Ok(_)) => Ok(true),
        Some(Err(e)) => Err(e),
        None => Ok(false),
    }
}

/// full 重建前 zip 备份。**专用平递归 walker，不做 ignore 剪枝**——
/// info_root 镜像里伴生可能住在 build/ 等被剪目录下，剪枝会静默漏备份。
/// 保留同一项目最近 5 份有归属记录的备份。
fn zip_backup_library(
    workspace: &Path,
    code_root_label: &str,
    info_root: &Path,
    version: u64,
) -> Result<PathBuf, String> {
    let dir = backup_dir_of(workspace);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建备份目录失败: {e}"))?;
    let ts = chrono::Local::now().format("%Y%m%d-%H%M%S%.3f");
    let owner = backup_owner_id(code_root_label, info_root.to_string_lossy().as_ref());
    let nonce = uuid::Uuid::new_v4().simple();
    let name = format!("{owner}_v{version:06}_{ts}-{nonce}.zip");
    let path = dir.join(&name);
    let file = std::fs::File::create_new(&path).map_err(|e| format!("创建备份文件失败: {e}"))?;
    let mut zw = zip::ZipWriter::new(std::io::BufWriter::new(file));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    let mut count = 0usize;
    let result = zw
        .set_comment(owner.as_str())
        .map_err(|e| format!("写入备份归属失败: {e}"))
        .and_then(|()| zip_walk(info_root, info_root, &mut zw, &options, &mut count))
        .and_then(|()| zw.finish().map_err(|e| format!("zip finish 失败: {e}")));
    if let Err(e) = result {
        // 半成品备份诚实删除（不留畸形回退面）。
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    prune_backups(&dir, &owner, 5);
    tracing::info!("[Tiangong] full 前备份完成（{}）", path.display());
    Ok(path)
}

fn zip_walk(
    root: &Path,
    dir: &Path,
    zw: &mut zip::ZipWriter<std::io::BufWriter<std::fs::File>>,
    options: &zip::write::SimpleFileOptions,
    count: &mut usize,
) -> Result<(), String> {
    let mut entries: Vec<std::fs::DirEntry> = std::fs::read_dir(dir)
        .and_then(|rd| rd.collect::<Result<Vec<_>, _>>())
        .map_err(|e| format!("备份枚举失败（{}）: {e}", dir.display()))?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        // 链接不穿越（同族）：备份是 info_root 实体的完整快照——
        // p.is_dir()/is_file() 会跟随链接，界外内容会被打进备份包。
        let Ok(ft) = e.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = e.path();
        if ft.is_dir() {
            zip_walk(root, &p, zw, options, count)?;
        } else if ft.is_file() {
            let rel = p
                .strip_prefix(root)
                .map_err(|e| format!("备份路径归一失败: {e}"))?;
            let name = rel.to_string_lossy().replace('\\', "/");
            let bytes = std::fs::read(&p).map_err(|e| format!("备份读取 {}: {e}", p.display()))?;
            zw.start_file(name.as_str(), *options)
                .map_err(|e| format!("zip entry {name}: {e}"))?;
            use std::io::Write as _;
            zw.write_all(&bytes)
                .map_err(|e| format!("zip write {name}: {e}"))?;
            *count += 1;
            if *count > 50_000 {
                return Err("备份条目超限（防御异常巨库）".to_string());
            }
        }
    }
    Ok(())
}

/// 只清理文件名与 ZIP 内归属一致的本项目备份。
fn prune_backups(dir: &Path, owner: &str, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        // file_type() 不穿越链接（同族横扫）：只认实体备份文件。
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            backup_name_owner(name) == Some(owner)
                && read_backup_owner(&dir.join(name), name) == Some(owner)
        })
        .collect();
    names.sort();
    names.reverse();
    for stale in names.into_iter().skip(keep) {
        let p = dir.join(&stale);
        if !nemesis_utils::fsutil::remove_file_resilient(&p) {
            tracing::warn!("[Tiangong] 旧备份清理失败（{}）——留待下轮", p.display());
        }
    }
}

/// 备份条目投影（备份管理面；serde 投影给 WSAPI）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct BackupEntry {
    /// 文件名（恢复/删除操作的定位键）。
    pub archive: String,
    /// 已确认归属的 code_root。None 表示无法确认归属或当前配对已失效。
    pub matched_code_root: Option<String>,
    /// 版本号（文件名 v 段，None = 非引擎产物形态）。
    pub version: Option<u64>,
    /// 生成时间（文件名 ts 段原文 yyyyMMdd-HHMMSS.mmm；None 同上）。
    pub created_at: Option<String>,
    pub size_bytes: u64,
}

/// 从文件名取出版本和时间，兼容旧命名以便展示历史备份。
fn parse_backup_name(name: &str) -> (Option<u64>, Option<String>) {
    let none = (None, None);
    let Some(stem) = name.strip_suffix(".zip") else {
        return none;
    };
    let Some(ts_pos) = stem.rfind('_') else {
        return none;
    };
    let ts = &stem[ts_pos + 1..];
    // 新文件带唯一后缀，展示与旧版时间保持一致。
    let ts = if backup_name_owner(name).is_some() {
        ts.rsplit_once('-').map_or(ts, |(time, _)| time)
    } else {
        ts
    };
    let head = &stem[..ts_pos];
    let Some(v_pos) = head.rfind("_v") else {
        return none;
    };
    let v = &head[v_pos + 2..];
    let version = if v.len() >= 6 && v.bytes().all(|b| b.is_ascii_digit()) {
        v.parse::<u64>().ok()
    } else {
        None
    };
    (version, Some(ts.to_string()))
}

/// 同时绑定代码目录和知识库目录。两条路径都沿用配对的路径等价规则。
fn backup_owner_id(code_root: &str, info_root: &str) -> String {
    let mut digest = Sha256::new();
    for path in [code_root, info_root] {
        for component in path_identity_components(path) {
            digest.update((component.len() as u64).to_le_bytes());
            digest.update(component.as_bytes());
        }
        // 路径组件非空，零长度标记两条路径的边界。
        digest.update(0u64.to_le_bytes());
    }
    format!("tg2-{:x}", digest.finalize())
}

fn backup_name_owner(name: &str) -> Option<&str> {
    let (head, _) = name.strip_suffix(".zip")?.rsplit_once('_')?;
    let (owner, version) = head.rsplit_once("_v")?;
    let digest = owner.strip_prefix("tg2-")?;
    (digest.len() == 64
        && digest.bytes().all(|b| b.is_ascii_hexdigit())
        && version.len() >= 6
        && version.bytes().all(|b| b.is_ascii_digit()))
    .then_some(owner)
}

/// 旧 ZIP 没有独立的归属记录，清洗后的文件名不足以证明它属于当前项目。
fn verified_backup_owner<'a, R: Read + Seek>(
    zip: &zip::ZipArchive<R>,
    name: &'a str,
) -> Option<&'a str> {
    let owner = backup_name_owner(name)?;
    (zip.comment() == owner.as_bytes()).then_some(owner)
}

fn read_backup_owner<'a>(path: &Path, name: &'a str) -> Option<&'a str> {
    backup_name_owner(name)?;
    let file = std::fs::File::open(path).ok()?;
    let zip = zip::ZipArchive::new(file).ok()?;
    verified_backup_owner(&zip, name)
}

/// 备份文件名严格校验（恢复/删除共用入口闸）：仅组件名（无分隔符/../
/// NUL）+ .zip 后缀。手植路径形态在此 loud 拒绝。
fn validate_archive_name(archive: &str) -> Result<(), String> {
    if archive.is_empty()
        || archive.contains('/')
        || archive.contains('\\')
        || archive.contains("..")
        || archive.contains('\0')
        || !archive.ends_with(".zip")
    {
        return Err(format!("非法备份文件名（{archive}）"));
    }
    Ok(())
}

/// 清空 info_root（恢复前置）：逐条目删除，`file_type()` 不穿越链接
/// （同族——链接删 reparse 点本身，永不穿目标）；实体目录走 fsutil
/// 韧性删除（Windows AV/索引器瞬时句柄常态）。任一条目删不动 = 整体
/// 失败（半清空态由「恢复前自动备份」兜底，可重试/再恢复）。
/// BUG-20261223-048：清单枚举中途 Err 同为整体失败——`.filter_map(ok)`
/// 吞掉后照常返回 Ok = 半清空态静默混入恢复（旧+新 info 并存），与
/// 「任一条目删不动 = 整体失败」自述同一语义。
fn clear_info_root(info_root: &Path) -> Result<(), String> {
    if !info_root.is_dir() {
        return Ok(());
    }
    let rd = std::fs::read_dir(info_root).map_err(|e| format!("清空枚举失败: {e}"))?;
    clear_info_root_in(rd)
}

/// 上者的条目流注入核（BUG-20261223-048 回归锁经故障拼接——std ReadDir
/// 两平台均无真 OS 确定性中途失败触发形态）。
fn clear_info_root_in(
    entries: impl Iterator<Item = std::io::Result<std::fs::DirEntry>>,
) -> Result<(), String> {
    for e in entries {
        let e = e.map_err(|e| {
            format!("清空枚举中断: {e}——清单不可信，整体失败（半清空态由恢复前自动备份兜底）")
        })?;
        let ft = e
            .file_type()
            .map_err(|e| format!("条目类型读取失败: {e}"))?;
        let p = e.path();
        let ok = if ft.is_dir() {
            nemesis_utils::fsutil::remove_dir_all_resilient(&p)
        } else if ft.is_symlink() {
            // 链接条目：remove_file 删文件链接；目录链接/管辖点回落
            // remove_dir（同样只删 reparse 点）。BUG-20261210-028：回落臂
            // 同走韧性变体（一次性清扫位点）。
            nemesis_utils::fsutil::remove_file_resilient(&p)
                || nemesis_utils::fsutil::remove_dir_resilient(&p)
        } else {
            nemesis_utils::fsutil::remove_file_resilient(&p)
        };
        if !ok {
            return Err(format!(
                "清空失败（{}）——文件被占用或权限拒绝，可重试或先手动处理",
                p.display()
            ));
        }
    }
    Ok(())
}

/// zip 条目名 → info_root 内相对路径（slip 防御单点）：统一分隔符、
/// 拒绝对路径/`..`/盘符/ADS 冒号（Windows）/Windows 保留设备名主干/NUL/
/// 空；`./` 与重复分隔符归一。冒号防线平台感知（2026-12-04 第三轮自查）：
/// Windows 恒拒（`file:stream` ADS 隐蔽数据通道，且冒号文件名落盘本来就
/// 非法）；Unix 文件名合法含冒号（罕见但合法）——放行，恢复目标平台语义。
/// 保留设备名主干恒拒（BUG-20261208-058，对齐 zip_util 真相源，跨平台
/// 一致——老系统写设备静默缺件、Win11 落真实文件，恢复面 fail-closed）。
/// None = 非法条目（调用方整体拒绝恢复）。
fn zip_entry_rel_name(name: &str) -> Option<String> {
    let name = name.replace('\\', "/");
    if name.starts_with('/') || name.contains('\0') {
        return None;
    }
    let mut comps: Vec<&str> = Vec::new();
    for c in name.split('/') {
        match c {
            "" | "." => continue,
            ".." => return None,
            _ if c.contains(':') && cfg!(windows) => return None,
            // BUG-20261208-058：保留设备名主干（CON/PRN/AUX/NUL/COM1-9/LPT1-9）。
            // BUG-20261218-017：主干含尾随空格形态（`NUL `）+ 尾随点/空格
            // 组件（Win32 剥尾随——恢复落盘名与归档记录名不一致/别名互覆）。
            _ if nemesis_utils::zip_util::is_windows_unsafe_component(c) => return None,
            _ => comps.push(c),
        }
    }
    if comps.is_empty() {
        return None;
    }
    Some(comps.join("/"))
}

// ── 清扫（Phase 3 前陈旧文档 + full 族伴生孤儿）──────────────────────

/// 陈旧 TIANGONG.md 清扫（Phase 3 前，两模式）：live = 综合 live 目录集
/// （full = done 目录闭包 ∪ 根；增量另含受影响链——touch 目录的文档不
/// 被误扫）。删除失败 WARN 继续（Windows AV/索引器瞬时句柄常态；下轮
/// 收敛）。返回实际删除的文档清单（info_root 相对、'/' 分隔；运行留痕用）。
fn sweep_stale_tiangong_docs(info_root: &Path, live: &BTreeSet<String>) -> Vec<String> {
    let mut docs: Vec<PathBuf> = Vec::new();
    collect_tiangong_docs(info_root, &mut docs);
    let mut removed = Vec::new();
    for p in docs {
        let rel_dir = p
            .parent()
            .and_then(|d| d.strip_prefix(info_root).ok())
            .map(|d| norm_rel(&d.to_string_lossy()))
            .unwrap_or_else(|| ".".to_string());
        if live.contains(&rel_dir) {
            continue;
        }
        if nemesis_utils::fsutil::remove_file_resilient(&p) {
            if let Ok(rel) = p.strip_prefix(info_root) {
                removed.push(rel.to_string_lossy().replace('\\', "/"));
            }
        } else {
            tracing::warn!(
                "[Tiangong] 陈旧 TIANGONG.md 清理失败（{}）——留待下轮",
                p.display()
            );
        }
    }
    removed
}

fn collect_tiangong_docs(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<std::fs::DirEntry> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        // 链接不穿越（防线）：symlink 目录不下钻、链接文件不收——
        // p.is_dir() 会跟随链接，把枚举/清理面带出 info_root 实体子树。
        let Ok(ft) = e.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let p = e.path();
        if ft.is_dir() {
            collect_tiangong_docs(&p, out);
        } else if e.file_name() == "TIANGONG.md" {
            out.push(p);
        }
    }
}

/// full 族伴生孤儿清扫（Phase 2 选型后）：info_root 里 `*.md`（非
/// TIANGONG.md、非 meta）剥尾缀后不在本轮选择集 → 删除。**无 git 时 full
/// 是删除收敛的唯一兜底**（增量只覆盖 diff 看得见的删除）。枚举面不全
/// （listing.truncated）时诚实跳过——删了可能误伤。
/// 返回实际删除的伴生对应的源文件清单（code_root 相对；运行留痕用）。
/// 删除失败 WARN 继续。
fn sweep_orphan_companions(info_root: &Path, selected: &BTreeSet<String>) -> Vec<String> {
    let mut removed = Vec::new();
    let mut stack = vec![info_root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<std::fs::DirEntry> = rd.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            // 链接不穿越（防线）：symlink 目录不下钻（栈面恒在
            // info_root 实体子树内——跟出去会误删界外 *.md）、链接文件
            // 不扫不删（引擎只清理自己创建的实体）。
            let Ok(ft) = e.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let p = e.path();
            if ft.is_dir() {
                stack.push(p);
            } else {
                let name = e.file_name().to_string_lossy().into_owned();
                if name == META_FILE_NAME || name == "TIANGONG.md" || !name.ends_with(".md") {
                    continue;
                }
                let src_rel = name[..name.len() - 3].to_string();
                let dir_rel = dir
                    .strip_prefix(info_root)
                    .map(|d| norm_rel(&d.to_string_lossy()))
                    .unwrap_or_else(|_| ".".to_string());
                let full_rel = if dir_rel == "." {
                    src_rel
                } else {
                    format!("{dir_rel}/{src_rel}")
                };
                // 伴生名 → 源文件名（`.md` 尾缀已剥）；韧性删除内部已对
                // 重试耗尽 WARN，此处不重复告警。
                if !selected.contains(&full_rel) && nemesis_utils::fsutil::remove_file_resilient(&p)
                {
                    removed.push(full_rel);
                }
            }
        }
    }
    removed
}

/// 增量删除臂（幂等；增量开始与 resume 都走）：旧源路径 → 伴生映射 →
/// 韧性删除。meta done/gap 摘除由调用方按同一清单做（此处只管盘面）。
/// 返回实际删除的旧源路径清单（运行留痕用；幂等重放 = 第二次为空）。
fn remove_companions_for(info_root: &Path, olds: &[String]) -> Vec<String> {
    let mut removed = Vec::new();
    for old in olds {
        let Ok(comp) = companion_rel_for(Path::new(old)) else {
            continue;
        };
        let abs = info_root.join(comp);
        if !within_info_root(info_root, &abs) {
            continue;
        }
        if !abs.exists() {
            continue;
        }
        if nemesis_utils::fsutil::remove_file_resilient(&abs) {
            removed.push(old.clone());
        } else {
            tracing::warn!(
                "[Tiangong] 增量伴生删除失败（{}）——留待下轮收敛",
                abs.display()
            );
        }
    }
    removed
}

// ── 引擎 ─────────────────────────────────────────────────────────────────

struct RunningTask {
    code_root: PathBuf,
    cancel: Arc<AtomicBool>,
    /// BUG-20261231-021: 终态收口旗标（置位=该任务只差最后写盘，槽即将
    /// 让出）——槽消费方据此放行接缝期请求，消除「done 已可见仍报
    /// 已有生成任务在跑」的幽灵拒。
    finishing: Arc<AtomicBool>,
}

/// 天工引擎（gateway 装配点构造；B2 接 WSAPI/SSE；B3 接 estop release
/// 自动续跑 watcher）。
pub struct TiangongEngine {
    workspace: PathBuf,
    invoker: Arc<dyn TiangongLlmInvoker>,
    estop: Arc<nemesis_agent::estop::EstopState>,
    model_label: String,
    running: StdMutex<Option<RunningTask>>,
    event_tx: Option<EventSink>,
    /// estop pause 注册面（finish_by_stop Pause && estop 在冻时登记）；
    /// release watcher 消费（take）→ resume。StdMutex：注册/消费都在
    /// 同步上下文。
    estop_paused_root: StdMutex<Option<String>>,
}

impl TiangongEngine {
    pub fn new(
        workspace: PathBuf,
        invoker: Arc<dyn TiangongLlmInvoker>,
        estop: Arc<nemesis_agent::estop::EstopState>,
        model_label: String,
        event_tx: Option<EventSink>,
    ) -> Self {
        Self {
            workspace,
            invoker,
            estop,
            model_label,
            running: StdMutex::new(None),
            event_tx,
            estop_paused_root: StdMutex::new(None),
        }
    }

    /// estop release 自动续跑 watcher（B3，计划拍板 13「estop 是暂停不是
    /// 取消」）：release 边沿（true→false）→ 消费 estop_paused_root →
    /// resume。只在 Arc 化后由 gateway 装配点调用（需要 Arc downgrade）；
    /// 无 async runtime（同步测试）时诚实跳过——paused 保持手动续跑。
    /// budget_parked/cancelled/interrupted 不在注册面；loop 缺席（非
    /// estop）的 pause 也不注册，保持手动。
    pub fn attach_estop_release_watcher(self: &Arc<Self>) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let weak = Arc::downgrade(self);
        let mut rx = self.estop.subscribe();
        tokio::spawn(async move {
            loop {
                if rx.changed().await.is_err() {
                    // sender 全 drop（引擎/进程退出）→ watcher 自然收口。
                    return;
                }
                if !*rx.borrow_and_update() {
                    let Some(engine) = weak.upgrade() else {
                        return;
                    };
                    let root = engine
                        .estop_paused_root
                        .lock()
                        .expect("estop paused lock")
                        .take();
                    let Some(code_root) = root else {
                        continue;
                    };
                    tracing::info!("[Tiangong] estop release → 自动续跑（{code_root}）");
                    // run_task 的 cleanup_running 与 finish_by_stop 有一拍
                    // 交错（注册先于 running 槽清空）——重试窗 1s 兜住竞态。
                    for _ in 0..20 {
                        match engine.resume(&code_root) {
                            Ok(()) => break,
                            Err(e) if e.contains("已有生成任务在跑") => {
                                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                            }
                            Err(e) => {
                                tracing::warn!("[Tiangong] estop release 自动续跑失败: {e}");
                                break;
                            }
                        }
                    }
                }
            }
        });
    }

    fn config_path(&self) -> PathBuf {
        self.workspace.join("config").join("config.knowledge.json")
    }

    /// 全部作用域配置源（2026-12-07 知识库创建流程检查发现①作用域错配的
    /// 引擎侧收口：此前引擎只读 main 作用域 config——天工页给已注册项目
    /// 登记的配对写进项目镜像 home config，引擎看不见，该项目永远无法
    /// 发车）。跨作用域生成 = main + bridge.list() 逐项目镜像 home config；
    /// 确定性顺序：main 在前、项目按 bridge.list() 序（first-hit 语义 +
    /// list 稳定排序）。bridge 未装配（headless / 引擎测试）= 只有 main
    /// ——行为与旧形态逐字节一致。
    fn scope_configs(&self) -> Vec<ScopeConfig> {
        let mut out = vec![ScopeConfig {
            scope: "main".to_string(),
            scope_name: "main".to_string(),
            cfg: load_knowledge_config(&self.config_path()),
        }];
        if let Some(bridge) = nemesis_web::handlers::projects::projects_bridge() {
            for p in bridge.list() {
                if let Some(path) = bridge.knowledge_config_path(&p.id) {
                    out.push(ScopeConfig {
                        scope: p.id.clone(),
                        scope_name: p.name.clone(),
                        cfg: load_knowledge_config(&path),
                    });
                }
            }
        }
        out
    }

    /// 装配期扫描：遗留 running（gateway 停机没走完）→ 诚实标 interrupted。
    /// 返回标记数。计划 §四「gateway 重启：运行中任务标 interrupted」。
    /// 跨作用域（2026-12-07 发现①）：main + bridge 项目全部作用域都扫。
    pub fn mark_interrupted_on_boot(&self) -> usize {
        let mut n = 0;
        for sc in self.scope_configs() {
            for pair in &sc.cfg.pairs {
                let info = PathBuf::from(&pair.info_root);
                if let Some(mut meta) = TiangongMeta::load(&info)
                    && meta.status == TaskStatus::Running.as_str()
                {
                    meta.status = TaskStatus::Interrupted.as_str().to_string();
                    // BUG-20261231-021: boot 中断补 history 账。
                    let h_version = meta.version;
                    let h_mode = history_mode_for(meta.incremental.is_some()).to_string();
                    let h_done = meta.files.done.len();
                    let h_gap = meta.files.gap.len();
                    meta.history.push(HistoryEntry {
                        version: h_version,
                        mode: h_mode,
                        at: chrono::Utc::now().to_rfc3339(),
                        outcome: TaskStatus::Interrupted.as_str().to_string(),
                        files_done: h_done,
                        gap: h_gap,
                    });
                    if meta.save(&info).is_ok() {
                        n += 1;
                    }
                }
            }
        }
        n
    }

    fn emit(&self, ev: TiangongEvent) {
        if let Some(tx) = &self.event_tx {
            let _ = tx.send(ev);
        }
    }

    /// pair 解析（计划 §六：引用键 = code_root 绝对路径；info_root 多
    /// pair 共享 → 生成时诚实拒绝）。跨作用域（2026-12-07 发现①）：
    /// 在全部作用域（main + bridge 项目）里找 code_root 匹配的 pair。
    pub fn resolve_pair(&self, code_root: &str) -> Result<(KnowledgePair, TiangongConfig), String> {
        let scopes = self.scope_configs();
        let (_, pair, cfg) = resolve_pair_from_scopes(&scopes, code_root, &self.workspace)?;
        Ok((pair, cfg))
    }

    // ── 备份管理面（2026-12-04 第二轮自查）───────────────────────

    /// 列出备份目录。无法确认归属的备份仍可查看和手动删除。
    pub fn backups(&self) -> Result<Vec<BackupEntry>, String> {
        let dir = backup_dir_of(&self.workspace);
        if !dir.is_dir() {
            return Ok(Vec::new());
        }
        let mut owners = HashMap::new();
        let mut active_roots = BTreeSet::new();
        // 恢复入口按 code_root 选择首个启用的配对，列表按相同顺序投影。
        for sc in self.scope_configs() {
            if !sc.cfg.enabled {
                continue;
            }
            for p in sc.cfg.pairs {
                if active_roots.insert(path_identity_components(&p.code_root).collect::<Vec<_>>()) {
                    owners.insert(backup_owner_id(&p.code_root, &p.info_root), p.code_root);
                }
            }
        }
        let mut out: Vec<BackupEntry> = Vec::new();
        let rd = std::fs::read_dir(&dir).map_err(|e| format!("读取备份目录失败: {e}"))?;
        for e in rd.filter_map(|e| e.ok()) {
            // 只认实体备份文件（同款防线）。
            if !e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".zip") {
                continue;
            }
            let matched = read_backup_owner(&e.path(), &name)
                .and_then(|owner| owners.get(owner))
                .cloned();
            let (version, created_at) = parse_backup_name(&name);
            let size_bytes = e.metadata().map(|m| m.len()).unwrap_or(0);
            out.push(BackupEntry {
                archive: name,
                matched_code_root: matched,
                version,
                created_at,
                size_bytes,
            });
        }
        out.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.archive.cmp(&a.archive))
        });
        Ok(out)
    }

    /// 从备份恢复知识库（覆盖当前 info_root）。全链防御：
    /// ①活跃配对 + 非在跑 + 停车现场保护；②文件名与 ZIP 内归属校验；③slip
    /// 防御先于任何破坏（全部条目名先验）；④恢复前先把当前库 zip 备份
    /// （覆盖性破坏的回退面，与 full 前备份同源）；⑤清空走 symlink 防线
    /// + 韧性删除。恢复带回旧 meta（快照自洽）。
    ///
    /// 持锁段 = running 检查 + zip 预验 + 备份 + 清空 + 解压全程（B，
    /// 2026-12-04 第三轮自查——查锁后 generate/resume 发车的竞态窗口用
    /// 同一把锁封死；status/list 不拿锁不受影响）。
    pub fn backup_restore(&self, code_root: &str, archive: &str) -> Result<(), String> {
        let (pair, _cfg) = self.resolve_pair(code_root)?;
        validate_archive_name(archive)?;
        let owner = backup_owner_id(&pair.code_root, &pair.info_root);
        let Some(archive_owner) = backup_name_owner(archive) else {
            return Err(format!("备份缺少可验证的项目归属（{archive}），拒绝恢复"));
        };
        if archive_owner != owner {
            return Err(format!("备份不属于该配对（{archive}），拒绝跨库恢复"));
        }
        if parse_backup_name(archive).0.is_none() {
            return Err(format!(
                "备份文件名不符合引擎产物形态（{archive}），拒绝恢复"
            ));
        }
        let path = backup_dir_of(&self.workspace).join(archive);
        if !path.is_file() {
            return Err(format!("备份不存在（{archive}）"));
        }
        let info_root = PathBuf::from(&pair.info_root);
        // ── 持锁段起点（函数尾释放）──
        let running = self.running.lock().expect("running lock");
        if Self::slot_effectively_busy(running.as_ref()) {
            return Err("已有生成任务在跑（全局单任务串行），请等当前任务完成或先取消".to_string());
        }
        // 停车现场保护（2026-12-04 第三轮自查）：恢复整库覆盖 meta，
        // paused/budget_parked/interrupted 的续跑现场会被旧快照静默顶掉
        // （resume 集恰是这三态）；遗留 running meta（gateway 重启遗留，
        // 不在 running 槽）同拒。done/cancelled/failed/idle 可恢复（失败/
        // 取消现场无续跑价值）。
        if let Some(meta) = TiangongMeta::load(&info_root) {
            let s = meta.status.as_str();
            if s == TaskStatus::Running.as_str() {
                return Err(
                    "该知识库存在遗留 running 任务（gateway 重启遗留），请先 resume 或全量重建后再恢复"
                        .to_string(),
                );
            }
            if s == TaskStatus::Paused.as_str()
                || s == TaskStatus::BudgetParked.as_str()
                || s == TaskStatus::Interrupted.as_str()
            {
                return Err(format!(
                    "该知识库有停车任务（{s}）——恢复会整库覆盖停车现场，请先续跑完成或取消后再恢复"
                ));
            }
        }
        let file = std::fs::File::open(&path).map_err(|e| format!("打开备份失败: {e}"))?;
        let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("备份解析失败: {e}"))?;
        if verified_backup_owner(&zip, archive) != Some(owner.as_str()) {
            return Err(format!(
                "备份内容与文件名的项目归属不一致（{archive}），拒绝恢复"
            ));
        }
        // slip 防御先于任何破坏：全部条目名先验，任一非法整体拒绝。
        let mut entries: Vec<(String, usize)> = Vec::new();
        for i in 0..zip.len() {
            let f = zip
                .by_index(i)
                .map_err(|e| format!("备份条目读取失败: {e}"))?;
            // zip 9：条目名解码可失败——恢复是全量覆盖操作，解码失败
            // fail-closed 整体拒绝（不做 skipped 容错）。
            let raw_name = f
                .name()
                .map_err(|e| format!("备份条目名解码失败（entry #{i}）: {e}"))?
                .to_string();
            let rel = zip_entry_rel_name(&raw_name)
                .ok_or_else(|| format!("备份条目含非法路径（{raw_name}）——拒绝恢复"))?;
            entries.push((rel, i));
            if entries.len() > 50_000 {
                return Err("备份条目超限（防御异常巨库）".to_string());
            }
        }
        // 恢复前先备份当前库（fail-closed，与 full 前备份同源同参）。
        if info_root_has_content(&info_root).map_err(|e| {
            format!(
                "知识库目录不可读（{}），拒绝恢复（防无备份覆盖）: {e}",
                info_root.display()
            )
        })? {
            let cur_version = TiangongMeta::load(&info_root)
                .map(|m| m.version)
                .unwrap_or(0);
            zip_backup_library(&self.workspace, &pair.code_root, &info_root, cur_version)
                .map_err(|e| format!("恢复前备份当前库失败（fail-closed）: {e}"))?;
        }
        clear_info_root(&info_root)?;
        std::fs::create_dir_all(&info_root).map_err(|e| format!("重建知识库目录失败: {e}"))?;
        let mut restored = 0usize;
        for (rel, i) in &entries {
            let mut f = zip
                .by_index(*i)
                .map_err(|e| format!("备份条目读取失败: {e}"))?;
            let out_path = info_root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("创建目录失败（{}）: {e}", parent.display()))?;
            }
            let mut out = std::fs::File::create(&out_path)
                .map_err(|e| format!("写出失败（{}）: {e}", out_path.display()))?;
            std::io::copy(&mut f, &mut out).map_err(|e| format!("解压写出失败（{rel}）: {e}"))?;
            restored += 1;
        }
        tracing::info!(
            "[Tiangong] 备份恢复完成（{} 条，来自 {}）",
            restored,
            archive
        );
        Ok(())
    }

    /// 删除单个备份（孤儿清理正道——P5 旧库目录的收敛出口）。
    pub fn backup_delete(&self, archive: &str) -> Result<(), String> {
        validate_archive_name(archive)?;
        let path = backup_dir_of(&self.workspace).join(archive);
        if !path.is_file() {
            return Err(format!("备份不存在（{archive}）"));
        }
        if !nemesis_utils::fsutil::remove_file_resilient(&path) {
            return Err(format!(
                "删除失败（{}）——文件被占用，可稍后重试",
                path.display()
            ));
        }
        Ok(())
    }

    /// 发起生成（计划拍板 12：无 CLI，只 Dashboard + WSAPI——B2 接线）。
    /// 增量准备在 spawn 前 fail-fast（点击即得诚实错误，不留半启动态）。
    pub fn generate(self: &Arc<Self>, code_root: &str, mode: GenMode) -> Result<(), String> {
        let (pair, cfg) = self.resolve_pair(code_root)?;
        let incremental = match mode {
            GenMode::Incremental => Some(self.prepare_incremental(&pair)?),
            GenMode::Full => None,
        };
        let mut running = self.running.lock().expect("running lock");
        if Self::slot_effectively_busy(running.as_ref()) {
            return Err("已有生成任务在跑（全局单任务串行），请等当前任务完成或先取消".to_string());
        }
        let info_root = PathBuf::from(&pair.info_root);
        if let Some(meta) = TiangongMeta::load(&info_root)
            && meta.status == TaskStatus::Running.as_str()
        {
            return Err(
                "该知识库存在遗留的 running 任务（gateway 重启遗留），请先 resume".to_string(),
            );
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let finishing = Arc::new(AtomicBool::new(false));
        *running = Some(RunningTask {
            code_root: PathBuf::from(&pair.code_root),
            cancel: cancel.clone(),
            finishing: finishing.clone(),
        });
        drop(running);
        self.emit(TiangongEvent::TaskStarted {
            code_root: pair.code_root.clone(),
            mode: mode.as_str().to_string(),
        });
        let engine = self.clone();
        tokio::spawn(run_task(
            engine,
            pair,
            cfg,
            cancel,
            finishing,
            false,
            incremental,
        ));
        Ok(())
    }

    /// 增量准备（计划 §三）：前置校验链 + diff 变更集 + stale inventory
    /// 收敛 + 存量 gap 重试并入。全链诚实拒绝——不符合增量前提就指路
    /// （续跑 / 全量重建）。特例：无新提交（head == base）但存量 gap 幸
    /// 存者非空 → 放行纯 gap 补跑（P2 2026-12-04 第二轮自查——LLM 故障
    /// gap 与文件变更无关，锚不动，窗口仅 gap 文件）。
    fn prepare_incremental(&self, pair: &KnowledgePair) -> Result<IncrementalState, String> {
        let code_root = PathBuf::from(&pair.code_root);
        let info_root = PathBuf::from(&pair.info_root);
        let meta = TiangongMeta::load(&info_root)
            .ok_or_else(|| "尚未生成过知识库，请先全量生成".to_string())?;
        if meta.status != TaskStatus::Done.as_str() {
            return Err(format!(
                "当前状态（{}）不可增量（仅 done 可增量）——遗留任务请先续跑或取消，或全量重建",
                meta.status
            ));
        }
        let base = meta
            .anchored_commit
            .clone()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "该知识库无版本锚定（旧版生成或无 git 环境），增量不可用，请全量重建".to_string()
            })?;
        let head = git_head(&code_root)?;
        // 存量 gap 幸存者（源文件仍在盘的 code gap）——head == base（无新
        // 提交）时的纯补跑窗口（2026-12-04 第二轮自查）：LLM 故障造成
        // 的 gap 与文件变更无关，故障恢复后应可用增量补跑而不是被迫全量
        // 重建（重烧全部 token）。有新提交时 gap 照旧走下方并入段。
        let gap_survivors: Vec<String> = meta
            .files
            .gap
            .iter()
            .filter(|g| {
                is_code_file(&g.path) && code_root.join(g.path.replace('\\', "/")).is_file()
            })
            .map(|g| g.path.clone())
            .collect();
        if head == base && gap_survivors.is_empty() {
            return Err(
                "无新提交——工作区未提交改动不进增量（git 是唯一真相源），请先提交或全量重建"
                    .to_string(),
            );
        }
        // head == base 且 gap 幸存者非空 = 纯 gap 补跑：放行（窗口仅 gap
        // 文件，锚 base==head 不动——无变更可前移；done 后 gap 清空，下次
        // 增量回归旧语义）。
        if !git_is_ancestor(&code_root, &base)? {
            return Err(
                "版本锚不在当前历史中（rebase/force-push 过）——增量锚定漂移，请全量重建"
                    .to_string(),
            );
        }
        let dirty = git_dirty(&code_root);
        // 纯 gap 补跑（head == base）无变更可收集——diff 为空，窗口仅
        // gap（下方并入段）；正常增量照旧按锚区间收集。
        let (upsert_raw, delete_raw) = if head == base {
            (Vec::new(), Vec::new())
        } else {
            let repo_root = git_repo_root(&code_root)?;
            collect_diff_changes(&repo_root, &code_root, &base, &head)?
        };
        // stale inventory 收敛（计划 §三）：变更文件按既有盘点裁决收敛——
        // 剔除目录跳过（沿用盘点结论）；无记录新目录走确定性规则
        //（ignore 黑名单 + 白名单命中即纳入），不补 LLM 盘点。裁决取
        // sidecar 全量（meta 投影有 512 上限——超限仓库的「剔除目录」
        // 判决多半住在投影之外）。
        let full_inv = load_full_inventory(&info_root, &meta.inventory);
        let decisions: HashMap<&str, bool> = full_inv
            .iter()
            .map(|d| (d.path.as_str(), d.include))
            .collect();
        let mut resummarize: Vec<String> = Vec::new();
        let mut touch: Vec<String> = Vec::new();
        for f in &upsert_raw {
            if is_ignored_file(file_name_of(f)) {
                continue;
            }
            if !dir_decided_included(f, &decisions) {
                continue;
            }
            if is_code_file(f) {
                resummarize.push(f.clone());
            } else if is_text_aggregate_file(f) {
                touch.push(f.clone());
            }
        }
        let mut delete: Vec<String> = delete_raw
            .into_iter()
            .filter(|f| !is_ignored_file(file_name_of(f)))
            .collect();
        // 存量 gap 重试并入（计划 §五「gap 文件在下次增量更新时自然被
        // 重试」；纯 gap 补跑分支这里是唯一窗口内容——成功后 checkpoint
        // 摘 gap）；已消失的文件不在幸存者清单（run_task 装配臂亦会诚实摘除）。
        for g in &gap_survivors {
            if !resummarize.contains(g) {
                resummarize.push(g.clone());
            }
        }
        if resummarize.is_empty() && delete.is_empty() && touch.is_empty() {
            return Err(
                "锚定区间内没有可处理的变更（无代码/文档变更或全部被盘点剔除），无需增量"
                    .to_string(),
            );
        }
        resummarize.sort();
        touch.sort();
        delete.sort();
        Ok(IncrementalState {
            base_commit: base,
            target_commit: head,
            target_dirty: dirty,
            resummarize,
            delete,
            touch,
        })
    }

    /// 续跑（budget_parked / paused / interrupted；跳过 done 已完成清单）。
    pub fn resume(self: &Arc<Self>, code_root: &str) -> Result<(), String> {
        let (pair, cfg) = self.resolve_pair(code_root)?;
        let mut running = self.running.lock().expect("running lock");
        if Self::slot_effectively_busy(running.as_ref()) {
            return Err("已有生成任务在跑（全局单任务串行）".to_string());
        }
        let info_root = PathBuf::from(&pair.info_root);
        let meta = TiangongMeta::load(&info_root)
            .ok_or_else(|| "尚未生成过知识库（无 meta），无可续跑任务".to_string())?;
        let status = TaskStatus::parse(&meta.status)
            .ok_or_else(|| format!("meta 状态不可识别（{}）", meta.status))?;
        if !status.resumable() {
            return Err(format!(
                "当前状态（{}）不可续跑（可续跑：budget_parked / paused / interrupted）",
                meta.status
            ));
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let finishing = Arc::new(AtomicBool::new(false));
        *running = Some(RunningTask {
            code_root: PathBuf::from(&pair.code_root),
            cancel: cancel.clone(),
            finishing: finishing.clone(),
        });
        drop(running);
        self.emit(TiangongEvent::TaskStarted {
            code_root: pair.code_root.clone(),
            mode: "resume".to_string(),
        });
        let engine = self.clone();
        tokio::spawn(run_task(
            engine, pair, cfg, cancel, finishing, true,
            None, // 续跑的增量状态从 meta.incremental 读（磁盘=真相）
        ));
        Ok(())
    }

    /// 取消（协作式：标记后任务在下一个检查点收口；已完成文件保留）。
    pub fn cancel(&self, code_root: &str) -> Result<(), String> {
        let guard = self.running.lock().expect("running lock");
        match guard.as_ref() {
            Some(r) if same_path(r.code_root.to_string_lossy().as_ref(), code_root) => {
                r.cancel.store(true, Ordering::SeqCst);
                Ok(())
            }
            Some(_) => Err("在跑的任务属于其他项目目录".to_string()),
            None => Err("当前没有在跑的生成任务".to_string()),
        }
    }

    fn is_running(&self, code_root: &str) -> bool {
        let guard = self.running.lock().expect("running lock");
        guard
            .as_ref()
            .map(|r| same_path(r.code_root.to_string_lossy().as_ref(), code_root))
            .unwrap_or(false)
    }

    /// 全 pair 概览（tiangong.list 投影面）。跨作用域（2026-12-07 发现①）：
    /// main + bridge 项目全部作用域合并投影，行带 scope 标签。
    pub fn list(&self) -> Vec<PairOverview> {
        let mut out = Vec::new();
        for sc in self.scope_configs() {
            for p in &sc.cfg.pairs {
                let info = PathBuf::from(&p.info_root);
                let meta = TiangongMeta::load(&info);
                out.push(PairOverview {
                    code_root: p.code_root.clone(),
                    info_root: p.info_root.clone(),
                    tiangong_load: p.tiangong_load.clone(),
                    scope: sc.scope.clone(),
                    scope_name: sc.scope_name.clone(),
                    version: meta.as_ref().map(|m| m.version).unwrap_or(0),
                    status: meta
                        .as_ref()
                        .map(|m| m.status.clone())
                        .unwrap_or_else(|| TaskStatus::Idle.as_str().to_string()),
                    phase: meta
                        .as_ref()
                        .map(|m| m.phase.clone())
                        .unwrap_or_else(|| TaskPhase::Idle.as_str().to_string()),
                    files_done: meta.as_ref().map(|m| m.files.done.len()).unwrap_or(0),
                    files_gap: meta.as_ref().map(|m| m.files.gap.len()).unwrap_or(0),
                    generated_at: meta.as_ref().and_then(|m| m.generated_at.clone()),
                    anchored_commit: meta.as_ref().and_then(|m| m.anchored_commit.clone()),
                    anchored_dirty: meta.as_ref().map(|m| m.anchored_dirty).unwrap_or(false),
                    is_running: self.is_running(&p.code_root),
                });
            }
        }
        out
    }

    /// 单 pair 任务详情（tiangong.status 投影面）。
    pub fn status_of(&self, code_root: &str) -> Result<TiangongMeta, String> {
        let (pair, _) = self.resolve_pair(code_root)?;
        let info = PathBuf::from(&pair.info_root);
        TiangongMeta::load(&info)
            .ok_or_else(|| format!("尚未生成过知识库（{} 无 meta）", pair.info_root))
    }

    /// 历史（tiangong.history 投影面）。
    pub fn history_of(&self, code_root: &str) -> Result<Vec<HistoryEntry>, String> {
        Ok(self.status_of(code_root)?.history)
    }

    /// 收尾清槽。BUG-20270101-008：身份判据必须含 finishing Arc ptr_eq——
    /// BUG-021 的槽裁决 finishing 容忍放行接缝期同 pair 新任务入槽后，仅按
    /// code_root 匹配会把后继槽误当自身清掉（串行不变量破 + cancel 失联）。
    /// 同族先例：workflow call_stack 的 identity-based teardown。
    fn cleanup_running(&self, code_root: &str, finishing: &Arc<AtomicBool>) {
        let mut guard = self.running.lock().expect("running lock");
        let matches = guard
            .as_ref()
            .map(|r| {
                same_path(r.code_root.to_string_lossy().as_ref(), code_root)
                    && Arc::ptr_eq(&r.finishing, finishing)
            })
            .unwrap_or(false);
        if matches {
            *guard = None;
        }
    }

    /// BUG-20261231-021: 槽占用裁决（stale 容忍）——占用者已收口
    /// （finishing 置位，只差终态写盘）视为僵尸槽放行；同 pair 接缝由
    /// 各入口既有的盘上「遗留 running」守卫兜住，跨 pair 无共享状态。
    fn slot_effectively_busy(rt: Option<&RunningTask>) -> bool {
        match rt {
            None => false,
            Some(t) => !t.finishing.load(Ordering::SeqCst),
        }
    }
}

/// pair 概览投影（tiangong.list 行形态；B2 handler 直接 serde）。
#[derive(Debug, Clone, Serialize)]
pub struct PairOverview {
    pub code_root: String,
    pub info_root: String,
    pub tiangong_load: String,
    /// 作用域标签（2026-12-07 跨作用域批："main" 或 project_id——前端
    /// 据此显示作用域徽标）。
    pub scope: String,
    /// 作用域显示名（"main" 或项目 name）。
    pub scope_name: String,
    pub version: u64,
    pub status: String,
    pub phase: String,
    pub files_done: usize,
    pub files_gap: usize,
    pub generated_at: Option<String>,
    /// 版本锚（None = 无锚/未生成——前端据此禁用增量按钮）。
    pub anchored_commit: Option<String>,
    /// 锚定时工作区脏注记（增量只看 commit 差异）。
    pub anchored_dirty: bool,
    pub is_running: bool,
}

/// 单个作用域的配置快照（多作用域读面的输入形态；纯函数测试直接构造，
/// 不需要真 bridge——`set_projects_bridge_for_test` 是 nemesis-web
/// pub(crate)，nemesisbot 侧测试够不着）。
#[derive(Debug, Clone)]
pub(crate) struct ScopeConfig {
    /// 作用域标签（"main" 或 project_id）。
    scope: String,
    /// 作用域显示名（"main" 或项目 name）。
    scope_name: String,
    cfg: KnowledgeConfig,
}

/// 多作用域 pair 解析（纯函数；`TiangongEngine::resolve_pair` 的核心）。
/// 语义（2026-12-07 发现①跨作用域生成）：
/// - 逐作用域找 code_root 匹配（`same_path`），**enabled 作用域 first-hit
///   胜出**——作用域顺序由调用方保证（main 在前、项目按注册表序）；
/// - 匹配只存在于 disabled 作用域 → 精确文案（配对在，作用域没开——比
///   笼统「未找到」可诊断）；
/// - info_root 共享检查扩到**全部作用域**（含 disabled）：写互踩是物理
///   事实，与作用域开关无关；
/// - 几何检查（code is_dir / code↔workspace 双向 / info ⊇ workspace）
///   与单作用域形态逐字节一致（含既有错误文案）。
///
/// 返回 (scope 标签, pair, tiangong 配置)。
pub(crate) fn resolve_pair_from_scopes(
    scopes: &[ScopeConfig],
    code_root: &str,
    workspace: &Path,
) -> Result<(String, KnowledgePair, TiangongConfig), String> {
    let mut hit_enabled: Option<(usize, &KnowledgePair)> = None;
    let mut hit_disabled: Option<(&str, &KnowledgePair)> = None;
    for (i, s) in scopes.iter().enumerate() {
        if let Some(p) = s
            .cfg
            .pairs
            .iter()
            .find(|p| same_path(&p.code_root, code_root))
        {
            if s.cfg.enabled {
                if hit_enabled.is_none() {
                    hit_enabled = Some((i, p));
                }
            } else if hit_disabled.is_none() {
                hit_disabled = Some((s.scope_name.as_str(), p));
            }
        }
    }
    let Some((si, pair)) = hit_enabled else {
        if let Some((label, _)) = hit_disabled {
            return Err(format!(
                "配对存在但所在作用域（{label}）知识库功能未启用（config.knowledge.json enabled=false）"
            ));
        }
        return Err(format!("未找到该项目目录对应的配对（{code_root}）"));
    };
    // info_root 共享检查（全部作用域扁平 pairs；disabled 也算——写互踩
    // 与开关无关）。
    let sharing = scopes.iter().flat_map(|s| s.cfg.pairs.iter()).any(|other| {
        !same_path(&other.code_root, &pair.code_root)
            && same_path(&other.info_root, &pair.info_root)
    });
    if sharing {
        return Err(format!(
            "知识库目录被多个配对共享（{}），生成会互相覆盖，拒绝执行",
            pair.info_root
        ));
    }
    let code = PathBuf::from(&pair.code_root);
    if !code.is_dir() {
        return Err(format!("项目目录不存在或不是目录（{}", pair.code_root));
    }
    // code_root↔workspace 重叠拒绝（2026-12-04 第二轮自查）：项目
    // 目录落在工作区内或反含工作区（任一方向互为组件级前缀，含相等）
    // → 生成枚举把 bot 自身工作区当代码扫描（config/logs/审计链/知识
    // 库伴生全部自喂进库）。info_root ⊆ workspace 是合法形态（隔离
    // 部署惯例，知识库住工作区里），不在此查。
    if path_components_prefix_of(&code, workspace) || path_components_prefix_of(workspace, &code) {
        return Err(format!(
            "项目目录与 bot 工作区重叠（{} ↔ {}）：生成会把工作区文件扫描进知识库，项目目录必须在工作区之外",
            pair.code_root,
            workspace.display()
        ));
    }
    // BUG-20261204-052：info_root 反含工作区（祖先方向，含相等）→ 拒
    // ——full 族伴生孤儿清扫/陈旧文档清扫/恢复清空面覆盖工作区，工作区
    // 乃至更上层的无关 .md 会被当孤儿伴生批量删除。住工作区里面（⊆）
    // 仍是合法形态，不在此查。
    let info = PathBuf::from(&pair.info_root);
    if path_components_prefix_of(&info, workspace) {
        return Err(format!(
            "知识库目录包含 bot 工作区（{} ⊇ {}）：生成/恢复的清扫面会删到工作区无关文件，知识库目录必须在 bot 工作区之外（住工作区里面合法）",
            pair.info_root,
            workspace.display()
        ));
    }
    Ok((
        scopes[si].scope.clone(),
        pair.clone(),
        scopes[si].cfg.tiangong.clone().unwrap_or_default(),
    ))
}

// ── 任务执行体 ───────────────────────────────────────────────────────────

/// 停车/失败统一原因（invoke_with_retry 与阶段边界检查点的产物）。
#[derive(Debug, Clone)]
enum StopReason {
    Pause,
    Cancelled,
    Parked,
    /// LLM 调用重试耗尽（限流/上游故障/持续内容失败）：**可续跑停车**。
    /// 断点面（done/synth_done/伴生）保证 resume 只烧断点之后的量；上游
    /// 持续故障时每次 resume 有界重试一轮，人工意志触发不失控。旧形态
    /// 落 failed 的死局（failed 不可续跑 × 仅 done 可增量 × 无在跑任务
    /// 不可取消——三面撞死只能全量重建）根除（2026-12-04 真机实证）。
    /// 原因落 meta.pause_reason（status 投影可见）。
    Stalled(String),
    Fail(String),
}

/// 单次窗口聚合结果（Phase 2 / 兜底轮共用）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum WindowOutcome {
    Completed,
    Paused,
    Cancelled,
    Parked,
    Failed(String),
}

fn stop_from_outcome(o: WindowOutcome) -> StopReason {
    match o {
        WindowOutcome::Completed => {
            StopReason::Fail("内部错误：Completed 不应进 stop 分支".to_string())
        }
        WindowOutcome::Paused => StopReason::Pause,
        WindowOutcome::Cancelled => StopReason::Cancelled,
        WindowOutcome::Parked => StopReason::Parked,
        WindowOutcome::Failed(r) => StopReason::Fail(r),
    }
}

struct TaskShared {
    engine: Arc<TiangongEngine>,
    code_root: PathBuf,
    info_root: PathBuf,
    cfg: TiangongConfig,
    cancel: Arc<AtomicBool>,
    /// BUG-20261231-021: 终态收口旗标（与 running 槽 RunningTask.finishing
    /// 同源）；置位后任务只差终态写盘。
    finishing: Arc<AtomicBool>,
    /// 任务态唯一内存真相源；磁盘保存 = 它的快照（模块头纪律）。
    meta: AsyncMutex<TiangongMeta>,
    /// 运行留痕（每步操作记录；best-effort——审计面不绑架可用性）。
    journal: RunJournal,
    /// 本窗口已摘要文件数（保险丝计数；计划 §五。注：checkpoint 处计数，
    /// 并发 worker 在飞窗口最坏超限 concurrency-1 个文件——近似界，计划
    /// §五接受）。
    window: AtomicUsize,
    paused: AtomicBool,
    cancelled: AtomicBool,
    fail: StdMutex<Option<String>>,
}

impl TaskShared {
    fn estop_engaged(&self) -> bool {
        self.engine.estop.is_engaged()
    }

    fn set_fail(&self, reason: String) {
        let mut f = self.fail.lock().expect("fail lock");
        if f.is_none() {
            *f = Some(reason);
        }
    }

    fn root_label(&self) -> String {
        self.code_root.to_string_lossy().into_owned()
    }

    fn emit(&self, ev: TiangongEvent) {
        self.engine.emit(ev);
    }
}

/// 首个失败原因（fail 标记只进不出的读面）。
fn fail_reason(shared: &Arc<TaskShared>) -> Option<String> {
    shared.fail.lock().expect("fail lock").clone()
}

/// 阶段落盘 + 事件（phase 变更必经入口；shared.meta 单点改写）。
async fn set_phase(shared: &Arc<TaskShared>, phase: TaskPhase) {
    let prev = {
        let mut meta = shared.meta.lock().await;
        // 运行内推进时序裁决（秩单一真相）：回退 = 管线 bug（loud warn，
        // 不拦停——观测面先响）；同相位重申（续跑重入）与跳环（条件兜底
        // 轮缺席 / 续跑重入）是合法形态，debug 注记即可。运行起点装配写
        // 不经过本入口，不受此裁决约束。
        let prev = TaskPhase::parse(&meta.phase).unwrap_or(TaskPhase::Idle);
        if phase_rank(phase) < phase_rank(prev) {
            tracing::warn!(
                "[Tiangong] 相位回退（{} → {}）——管线时序 bug，请留现场上报",
                meta.phase,
                phase.as_str()
            );
        } else if prev != phase && !legal_phase_transition(prev, phase) {
            tracing::debug!(
                "[Tiangong] 相位跳环（{} → {}；合法：兜底轮缺席或续跑重入）",
                meta.phase,
                phase.as_str()
            );
        }
        meta.phase = phase.as_str().to_string();
        meta.status = TaskStatus::Running.as_str().to_string();
        if let Err(e) = meta.save(&shared.info_root) {
            shared.set_fail(format!("meta 落盘失败: {e}"));
        }
        prev
    };
    shared.emit(TiangongEvent::PhaseChanged {
        code_root: shared.root_label(),
        phase: phase.as_str(),
    });
    shared.journal.log(JournalEvent::Phase {
        from: prev.as_str().to_string(),
        to: phase.as_str().to_string(),
    });
}

/// 停车/失败统一收口（status 落盘 + 事件；phase 不动——停车分支只改
/// status，续跑按 phase 重入）。budget_parked/paused 不进 history
/// （history 记「一次成功生成」；停车窗口在下次 done 时合并入账）。
async fn finish_by_stop(shared: &Arc<TaskShared>, stop: StopReason) {
    // BUG-20261231-021: 收口置位（终态写盘前的最后阶段标记；槽消费方
    // 据此放行接缝期请求）。
    shared.finishing.store(true, Ordering::SeqCst);
    let status = match &stop {
        StopReason::Pause => TaskStatus::Paused,
        StopReason::Cancelled => TaskStatus::Cancelled,
        StopReason::Parked => TaskStatus::BudgetParked,
        // stall = paused（可续跑）；Failed 事件不发（非失败语义——原因在
        // meta.pause_reason，StatusChanged 照常广播）。
        StopReason::Stalled(_) => TaskStatus::Paused,
        StopReason::Fail(_) => TaskStatus::Failed,
    };
    let reason = match &stop {
        StopReason::Fail(r) => Some(r.clone()),
        _ => None,
    };
    {
        let mut meta = shared.meta.lock().await;
        meta.status = status.as_str().to_string();
        // stall 原因持久化（Dashboard status 投影可见）；其余停车清旧值
        // ——pause_reason 只在「停着」时有意义。
        meta.pause_reason = match &stop {
            StopReason::Stalled(r) => Some(r.clone()),
            _ => None,
        };
        // BUG-20261231-021: 停车补 history 账（条目 outcome 契约五态，此前
        // 只在 done 追加——取消/失败/停车不留痕）。
        let h_version = meta.version;
        let h_mode = history_mode_for(meta.incremental.is_some()).to_string();
        let h_done = meta.files.done.len();
        let h_gap = meta.files.gap.len();
        meta.history.push(HistoryEntry {
            version: h_version,
            mode: h_mode,
            at: chrono::Utc::now().to_rfc3339(),
            outcome: status.as_str().to_string(),
            files_done: h_done,
            gap: h_gap,
        });
        if let Err(e) = meta.save(&shared.info_root) {
            shared.set_fail(format!("meta 落盘失败: {e}"));
        }
    }
    // estop pause → 注册 release 自动续跑（B3 拍板 13；仅 estop 语境的
    // pause——loop 缺席的 paused 不注册，保持手动续跑）。
    if status == TaskStatus::Paused && shared.estop_engaged() {
        let mut slot = shared
            .engine
            .estop_paused_root
            .lock()
            .expect("estop paused lock");
        *slot = Some(shared.root_label());
    }
    shared.emit(TiangongEvent::StatusChanged {
        code_root: shared.root_label(),
        status: status.as_str(),
    });
    shared.journal.log(JournalEvent::Stop {
        status: status.as_str().to_string(),
        reason: match &stop {
            StopReason::Stalled(r) | StopReason::Fail(r) => Some(r.clone()),
            // 留痕层注记（meta 语义不动）：只看 status=paused 分不清
            // 「急停冻结」还是「模型调用器缺席」，事后排查补一句现场原因。
            StopReason::Pause if shared.estop_engaged() => {
                Some("急停（estop）冻结——释放后可续跑".to_string())
            }
            StopReason::Pause => {
                Some("LLM 调用器缺席（agent 未就绪/重建中）——就绪后可续跑".to_string())
            }
            StopReason::Parked => Some(format!(
                "单窗口文件数保险丝到顶（max_files_per_run={}）——点【继续】续跑",
                shared.cfg.max_files_per_run
            )),
            _ => None,
        },
    });
    if let Some(reason) = reason {
        shared.emit(TiangongEvent::Failed {
            code_root: shared.root_label(),
            reason,
        });
    }
}

async fn run_task(
    engine: Arc<TiangongEngine>,
    pair: KnowledgePair,
    cfg: TiangongConfig,
    cancel: Arc<AtomicBool>,
    finishing: Arc<AtomicBool>,
    resume: bool,
    incremental: Option<IncrementalState>,
) {
    let code_root = PathBuf::from(&pair.code_root);
    let info_root = PathBuf::from(&pair.info_root);
    // 运行留痕开簿（一次 run_task = 一个目录；kind 区分 full/incremental/
    // resume）。best-effort——目录不可用只 WARN 不拦任务。
    let kind: &'static str = if resume {
        "resume"
    } else if incremental.is_some() {
        "incremental"
    } else {
        "full"
    };
    // 上一棒留痕目录回链（续跑/增量接力「从哪一棒续的」；盘上 meta 现值，
    // 首次 = 无）。全量重建不回链上一代（不是同一次构建的接力）。
    let prev_run = if resume || incremental.is_some() {
        TiangongMeta::load(&info_root).and_then(|m| m.run_dir)
    } else {
        None
    };
    let journal = RunJournal::open(&engine.workspace, &pair.code_root, kind);
    journal.log(JournalEvent::RunStart {
        kind,
        code_root: pair.code_root.clone(),
        info_root: pair.info_root.clone(),
        model: engine
            .invoker
            .model_name()
            .unwrap_or_else(|| engine.model_label.clone()),
        prev_run,
        cfg: RunCfg::of(&cfg),
    });
    let shared = Arc::new(TaskShared {
        engine: engine.clone(),
        code_root: code_root.clone(),
        info_root: info_root.clone(),
        cfg,
        cancel,
        finishing,
        meta: AsyncMutex::new(TiangongMeta::fresh()),
        journal,
        window: AtomicUsize::new(0),
        paused: AtomicBool::new(false),
        cancelled: AtomicBool::new(false),
        fail: StdMutex::new(None),
    });

    // 创建 info_root（缺席 = 首次生成）。
    if let Err(e) = std::fs::create_dir_all(&info_root) {
        let reason = format!("创建知识库目录失败: {e}");
        shared.journal.log(JournalEvent::Stop {
            status: TaskStatus::Failed.as_str().to_string(),
            reason: Some(reason.clone()),
        });
        shared.emit(TiangongEvent::Failed {
            code_root: shared.root_label(),
            reason,
        });
        engine.cleanup_running(&pair.code_root, &shared.finishing);
        return;
    }

    // ── 全量前 zip 备份（B3；计划 §三：所有 full 前都备份——覆盖性破坏
    // 的唯一回退面，fail-closed；增量/续跑不备份。info_root 空库 = 首次
    // 生成，无备份对象）─────────────────────────────────────────────────
    if !resume && incremental.is_none() {
        let has_content = match info_root_has_content(&info_root) {
            Ok(v) => v,
            Err(e) => {
                let reason = format!("全量前备份闸不可信（fail-closed）: 知识库目录不可读: {e}");
                shared.journal.log(JournalEvent::Stop {
                    status: TaskStatus::Failed.as_str().to_string(),
                    reason: Some(reason.clone()),
                });
                shared.emit(TiangongEvent::Failed {
                    code_root: shared.root_label(),
                    reason,
                });
                engine.cleanup_running(&pair.code_root, &shared.finishing);
                return;
            }
        };
        if has_content {
            let version = TiangongMeta::load(&info_root)
                .map(|m| m.version)
                .unwrap_or(0);
            match zip_backup_library(&engine.workspace, &pair.code_root, &info_root, version) {
                Ok(path) => shared.journal.log(JournalEvent::Backup {
                    file: path.to_string_lossy().into_owned(),
                    version_before: version,
                }),
                Err(e) => {
                    let reason = format!("全量前备份失败（fail-closed）: {e}");
                    shared.journal.log(JournalEvent::Stop {
                        status: TaskStatus::Failed.as_str().to_string(),
                        reason: Some(reason.clone()),
                    });
                    shared.emit(TiangongEvent::Failed {
                        code_root: shared.root_label(),
                        reason,
                    });
                    engine.cleanup_running(&pair.code_root, &shared.finishing);
                    return;
                }
            }
        }
    }

    // meta 装配（shared.meta 是唯一内存真相源；此后不再有本地 meta 变量）。
    let (initial_phase, initial_prev_phase) = {
        let mut meta = TiangongMeta::load(&info_root).unwrap_or_else(TiangongMeta::fresh);
        // 起点相位留痕用：装配覆盖前的盘上相位（续跑重入 = 「从哪续的」）。
        let prev_phase = meta.phase.clone();
        meta.model = Some(engine.model_label.clone());
        // 任务启动清旧停车原因（新尝试开始，旧 stall 失效；若再 stall 由
        // finish_by_stop 写新值）。
        meta.pause_reason = None;
        let phase = if resume {
            // 续跑：幂等重放增量删除臂（崩溃安全——增量开始已落 meta 但
            // 伴生删除撞崩时 resume 补删；meta 三清单是删除真相源）；其余
            // 保留；phase 重入（Inventorying 重跑盘点——盘点期停车/中断
            // 遗留时 meta.inventory 是空/旧值，压进 Summarizing 会跳过
            // 裁决直接摘要，2026-12-04 边界批堵上；Synthesizing/Done →
            // 综合段，其余 → 摘要段）。
            if let Some(inc) = meta.incremental.clone() {
                let removed = remove_companions_for(&info_root, &inc.delete);
                journal_removed(&shared.journal, "incremental_delete", &removed);
                let del: BTreeSet<String> = inc.delete.iter().cloned().collect();
                meta.files.done.retain(|d| !del.contains(d));
                meta.files.gap.retain(|g| !del.contains(&g.path));
            }
            match TaskPhase::parse(&meta.phase).unwrap_or(TaskPhase::Idle) {
                TaskPhase::Inventorying => TaskPhase::Inventorying,
                TaskPhase::Synthesizing | TaskPhase::Done => TaskPhase::Synthesizing,
                _ => TaskPhase::Summarizing,
            }
        } else if let Some(inc) = incremental.clone() {
            // 增量开始：①幂等删伴生（删除/改名旧臂镜像）；②摘受影响
            // 链 synth_done（重综合）；③把 resummarize 摘出 done（伴生将由
            // Phase 2 重写；中断后 resume 重算窗口 = resummarize − done）；
            // ④消失文件诚实摘 gap；⑤锚前移 target + 挂增量状态；⑥跳过
            // Phase 1（盘点结论沿用——计划 §三 stale inventory 语义）。
            let removed = remove_companions_for(&info_root, &inc.delete);
            journal_removed(&shared.journal, "incremental_delete", &removed);
            let affected = affected_dir_chain(&inc);
            let resum: BTreeSet<String> = inc.resummarize.iter().cloned().collect();
            let del: BTreeSet<String> = inc.delete.iter().cloned().collect();
            meta.files.synth_done.retain(|d| !affected.contains(d));
            meta.files
                .done
                .retain(|d| !resum.contains(d) && !del.contains(d));
            meta.files.gap.retain(|g| {
                !del.contains(&g.path) && code_root.join(g.path.replace('\\', "/")).is_file()
            });
            meta.anchored_commit = Some(inc.target_commit.clone());
            meta.anchored_dirty = inc.target_dirty;
            meta.incremental = Some(inc);
            TaskPhase::Summarizing
        } else {
            // 全量：锚 HEAD+dirty（git 缺席 → 无锚，增量入口诚实拒绝）；
            // 保留 version/history（代数与历史），重置文件面与盘点面。
            let (anchor, dirty) = anchor_head(&code_root);
            meta.anchored_commit = anchor;
            meta.anchored_dirty = dirty;
            meta.incremental = None;
            meta.files = FilesMeta::default();
            meta.inventory = InventoryMeta::default();
            // 陈旧盘点 sidecar 同步摘除（防「meta 已空、sidecar 还带着
            // 上一代裁决」的错配窗口——盘点重跑前崩溃会被续跑误消费）。
            remove_inventory_sidecar(&info_root);
            TaskPhase::Inventorying
        };
        meta.run_dir = Some(shared.journal.rel_label(&engine.workspace));
        meta.status = TaskStatus::Running.as_str().to_string();
        meta.phase = phase.as_str().to_string();
        if let Err(e) = meta.save(&info_root) {
            shared.set_fail(format!("meta 落盘失败: {e}"));
        }
        *shared.meta.lock().await = meta;
        (phase, prev_phase)
    };
    shared.emit(TiangongEvent::PhaseChanged {
        code_root: shared.root_label(),
        phase: initial_phase.as_str(),
    });
    // 起点相位留痕（装配写入不经 set_phase——这里补第一条 Phase 事件，
    // from = 盘上前值：full = 上代收口相位、续跑 = 停车时相位）。
    shared.journal.log(JournalEvent::Phase {
        from: initial_prev_phase,
        to: initial_phase.as_str().to_string(),
    });
    // 锚点留痕：锚了哪个 commit、工作区是否带脏改、增量接力范围
    // （盘点/摘要/综合的输入都能由锚点+源文件确定性重建）。
    {
        let meta = shared.meta.lock().await;
        shared.journal.log(JournalEvent::Anchor {
            commit: meta.anchored_commit.clone(),
            dirty: meta.anchored_dirty,
            incremental: meta.incremental.as_ref().map(IncrementalBrief::of),
        });
    }
    if let Some(reason) = fail_reason(&shared) {
        finish_by_stop(&shared, StopReason::Fail(reason)).await;
        engine.cleanup_running(&pair.code_root, &shared.finishing);
        return;
    }

    // ── Phase 1 盘点 ─────────────────────────────────────────────────────
    if initial_phase == TaskPhase::Inventorying {
        let listing = match enumerate_tree(&code_root) {
            Ok(l) => l,
            Err(e) => {
                finish_by_stop(&shared, StopReason::Fail(format!("目录树枚举失败: {e}"))).await;
                engine.cleanup_running(&pair.code_root, &shared.finishing);
                return;
            }
        };
        shared.journal.log(JournalEvent::TreeListed {
            dirs: listing.dirs.len(),
            files: listing.files.len(),
            truncated: listing.truncated,
        });
        if listing.truncated {
            tracing::warn!(
                "[tiangong] 目录树枚举触顶截断（上限 {MAX_TREE_ENTRIES} 条 / 深 {MAX_TREE_DEPTH}）——超界部分不进盘点也不进摘要"
            );
        }
        match run_inventory(&shared, &listing).await {
            Ok(dirs) => {
                let total = dirs.len();
                let truncated = total > INV_META_MAX_DIRS;
                // 全量裁决 sidecar 落盘（真相源；消费端 load_full_inventory）。
                let sidecar = InventorySidecar {
                    anchored_commit: shared.meta.lock().await.anchored_commit.clone(),
                    total_dirs: total,
                    dirs: dirs.clone(),
                };
                if let Err(e) = write_inventory_sidecar(&info_root, &sidecar) {
                    shared.set_fail(format!("盘点 sidecar 落盘失败: {e}"));
                }
                let include_n = dirs.iter().filter(|d| d.include).count();
                // 盘点漏裁烟雾报警器：枚举出来的目录没有任何裁决记录——
                // 摘要阶段会按最近祖先裁决/无记录防御性纳入，这个计数就是
                // 「分片吃漏了」的第一现场（SCSDK 事故同类缺陷的报警器）。
                let verdicted: BTreeSet<&str> = dirs.iter().map(|d| d.path.as_str()).collect();
                let missing_dirs: Vec<&str> = listing
                    .dirs
                    .iter()
                    .map(String::as_str)
                    .filter(|p| !verdicted.contains(p))
                    .collect();
                if !missing_dirs.is_empty() {
                    let head = missing_dirs
                        .iter()
                        .take(5)
                        .copied()
                        .collect::<Vec<_>>()
                        .join(", ");
                    tracing::warn!(
                        "[tiangong] 盘点漏裁 {} 个目录（后续按最近祖先裁决/无记录防御性纳入）：{head}{}",
                        missing_dirs.len(),
                        if missing_dirs.len() > 5 { " …" } else { "" }
                    );
                }
                shared.journal.log(JournalEvent::InventoryDone {
                    total_dirs: total,
                    include: include_n,
                    exclude: total - include_n,
                    shown: listing.dirs.len(),
                    missing: missing_dirs.len(),
                    sidecar_written: fail_reason(&shared).is_none(),
                });
                let mut clipped = dirs;
                clipped.truncate(INV_META_MAX_DIRS);
                let mut meta = shared.meta.lock().await;
                meta.inventory = InventoryMeta {
                    dirs: clipped,
                    truncated,
                    total_dirs: total,
                };
                if let Err(e) = meta.save(&info_root) {
                    shared.set_fail(format!("meta 落盘失败: {e}"));
                }
            }
            Err(stop) => {
                finish_by_stop(&shared, stop).await;
                engine.cleanup_running(&pair.code_root, &shared.finishing);
                return;
            }
        }
        if let Some(reason) = fail_reason(&shared) {
            finish_by_stop(&shared, StopReason::Fail(reason)).await;
            engine.cleanup_running(&pair.code_root, &shared.finishing);
            return;
        }
    }

    // ── Phase 2 逐文件摘要（full/续跑窗口 = 未完成清单；增量窗口 =
    // resummarize − done）────────────────────────────────────────────────
    set_phase(&shared, TaskPhase::Summarizing).await;
    let phase_two = {
        let inc = shared.meta.lock().await.incremental.clone();
        match inc {
            Some(state) => {
                let done: BTreeSet<String> = shared
                    .meta
                    .lock()
                    .await
                    .files
                    .done
                    .iter()
                    .cloned()
                    .collect();
                let jobs: Vec<String> = state
                    .resummarize
                    .into_iter()
                    .filter(|f| !done.contains(f))
                    .collect();
                summarize_window(shared.clone(), jobs).await
            }
            None => phase_two_window(&shared, &code_root).await,
        }
    };
    match phase_two {
        WindowOutcome::Completed => {}
        other => {
            finish_by_stop(&shared, stop_from_outcome(other)).await;
            engine.cleanup_running(&pair.code_root, &shared.finishing);
            return;
        }
    }

    // ── 兜底轮（Phase 2 收尾、综合之前——时序不变量，计划 §五）────────────
    let gap_non_empty = !shared.meta.lock().await.files.gap.is_empty();
    if gap_non_empty {
        set_phase(&shared, TaskPhase::BottomRound).await;
        let jobs: Vec<String> = shared
            .meta
            .lock()
            .await
            .files
            .gap
            .iter()
            .map(|g| g.path.clone())
            .collect();
        match summarize_window(shared.clone(), jobs).await {
            WindowOutcome::Completed => {}
            other => {
                finish_by_stop(&shared, stop_from_outcome(other)).await;
                engine.cleanup_running(&pair.code_root, &shared.finishing);
                return;
            }
        }
    }

    // ── Phase 3 分层综合（自底向上；计划 §二）────────────────────────────
    set_phase(&shared, TaskPhase::Synthesizing).await;
    // Phase 3 前陈旧 TIANGONG.md 清扫（两模式）：live = done 目录闭包
    // ∪ 根；增量另含受影响链（touch 目录文档不误扫、delete 旧目录文档
    // 随镜像语义清扫）。
    {
        let snap = shared.meta.lock().await.clone();
        let mut live_files: Vec<String> = snap.files.done.clone();
        if let Some(inc) = &snap.incremental {
            live_files.extend(inc.resummarize.iter().cloned());
            live_files.extend(inc.touch.iter().cloned());
            live_files.extend(inc.delete.iter().cloned());
        }
        let mut live: BTreeSet<String> = synthesis_dir_order(&live_files).into_iter().collect();
        live.insert(".".to_string());
        let removed = sweep_stale_tiangong_docs(&info_root, &live);
        journal_removed(&shared.journal, "stale_tiangong_docs", &removed);
    }
    let listing = match enumerate_tree(&code_root) {
        Ok(l) => l,
        Err(e) => {
            finish_by_stop(&shared, StopReason::Fail(format!("目录树枚举失败: {e}"))).await;
            engine.cleanup_running(&pair.code_root, &shared.finishing);
            return;
        }
    };
    let dirs = {
        let meta = shared.meta.lock().await;
        // 增量：综合目录集 = done 闭包 ∪ 受影响链（受影响链在增量开始时
        // 已摘 synth_done，此处靠 skip 已完成去重——resume 幂等）。
        let mut sources: Vec<String> = meta.files.done.clone();
        if let Some(inc) = &meta.incremental {
            sources.extend(inc.resummarize.iter().cloned());
            sources.extend(inc.touch.iter().cloned());
            sources.extend(inc.delete.iter().cloned());
        }
        synthesis_dir_order(&sources)
    };
    for dir in dirs {
        // 续跑跳过已完成综合（省 token）。
        let already = shared
            .meta
            .lock()
            .await
            .files
            .synth_done
            .iter()
            .any(|d| d == &dir);
        if already {
            continue;
        }
        // estop / 取消检查点（逐目录粒度——综合调用少且贵，够用）。
        if shared.estop_engaged() {
            finish_by_stop(&shared, StopReason::Pause).await;
            engine.cleanup_running(&pair.code_root, &shared.finishing);
            return;
        }
        if shared.cancel.load(Ordering::SeqCst) {
            shared.cancelled.store(true, Ordering::SeqCst);
            finish_by_stop(&shared, StopReason::Cancelled).await;
            engine.cleanup_running(&pair.code_root, &shared.finishing);
            return;
        }
        let (materials, feed_stats) = {
            let snap = shared.meta.lock().await.clone();
            build_dir_materials(&shared, &dir, &listing, &snap)
        };
        let child_rels = child_dir_rels(&listing, &dir);
        let is_root = dir == ".";
        let (system, user) = if is_root {
            (
                prompts::TIANGONG_ROOT_SYNTHESIS_SYSTEM,
                prompts::root_synthesis_user_prompt(&materials),
            )
        } else {
            (
                prompts::TIANGONG_DIR_SYNTHESIS_SYSTEM,
                prompts::dir_synthesis_user_prompt(&dir, &materials),
            )
        };
        let max_tokens = if is_root {
            MAX_TOKENS_ROOT_SYNTHESIS
        } else {
            MAX_TOKENS_DIR_SYNTHESIS
        };
        let synth_started = std::time::Instant::now();
        match invoke_with_retry(
            shared.engine.invoker.as_ref(),
            system,
            user,
            max_tokens,
            1 + shared.cfg.file_retry,
        )
        .await
        {
            Ok(text) => {
                // 「## 子目录」导航节由引擎确定性追加（模型输出预算挤掉
                // 导航条目的根修）；模型自写的（不全且与引擎版重复）剥掉。
                let mut text = strip_model_child_listing(&text);
                let listing_appended = build_child_listing_section(&info_root, &child_rels);
                if let Some(section) = &listing_appended {
                    text.push('\n');
                    text.push_str(section);
                }
                let output_chars = text.chars().count();
                let doc_abs = if is_root {
                    info_root.join("TIANGONG.md")
                } else {
                    let rel = PathBuf::from(dir.replace('\\', "/"));
                    let doc = info_root.join(rel).join("TIANGONG.md");
                    if !within_info_root(&info_root, &doc) {
                        finish_by_stop(&shared, StopReason::Fail(format!("综合产物越界: {dir}")))
                            .await;
                        engine.cleanup_running(&pair.code_root, &shared.finishing);
                        return;
                    }
                    doc
                };
                if let Some(parent) = doc_abs.parent()
                    && let Err(e) = std::fs::create_dir_all(parent)
                {
                    finish_by_stop(&shared, StopReason::Fail(format!("创建目录失败: {e}"))).await;
                    engine.cleanup_running(&pair.code_root, &shared.finishing);
                    return;
                }
                if let Err(e) = nemesis_utils::write_file_atomic(
                    &doc_abs.to_string_lossy(),
                    text.as_bytes(),
                    0o600,
                ) {
                    finish_by_stop(
                        &shared,
                        StopReason::Fail(format!("TIANGONG.md 写入失败: {e}")),
                    )
                    .await;
                    engine.cleanup_running(&pair.code_root, &shared.finishing);
                    return;
                }
                {
                    let mut meta = shared.meta.lock().await;
                    meta.files.synth_done.push(dir.clone());
                    if let Err(e) = meta.save(&info_root) {
                        shared.set_fail(format!("meta 落盘失败: {e}"));
                    }
                }
                shared.journal.log(JournalEvent::Synth {
                    dir: dir.clone(),
                    duration_ms: synth_started.elapsed().as_millis(),
                    children_total: child_rels.len(),
                    children_paged: feed_stats.paged,
                    children_clipped: feed_stats.clipped,
                    output_chars,
                    listing_appended: listing_appended.is_some(),
                });
                shared.emit(TiangongEvent::FileDone {
                    code_root: shared.root_label(),
                    path: if is_root {
                        "TIANGONG.md".to_string()
                    } else {
                        format!("{dir}/TIANGONG.md")
                    },
                });
                if let Some(reason) = fail_reason(&shared) {
                    finish_by_stop(&shared, StopReason::Fail(reason)).await;
                    engine.cleanup_running(&pair.code_root, &shared.finishing);
                    return;
                }
            }
            Err(stop) => {
                finish_by_stop(&shared, stop).await;
                engine.cleanup_running(&pair.code_root, &shared.finishing);
                return;
            }
        }
    }

    // ── done（版本 +1；history 追加；增量状态收口；计划 §三/§四）─────────
    // BUG-20261231-021: 收口置位先于终态写盘。
    shared.finishing.store(true, Ordering::SeqCst);
    let (version, done_n, gap_n, done_mode) = {
        let mut meta = shared.meta.lock().await;
        meta.version += 1;
        meta.generated_at = Some(chrono::Utc::now().to_rfc3339());
        meta.status = TaskStatus::Done.as_str().to_string();
        meta.phase = TaskPhase::Done.as_str().to_string();
        // done 清停车原因（任务收口，stall 语境失效）。
        meta.pause_reason = None;
        // 台账 mode 按产出方式记录：增量状态在场（含 resume 续跑收口）
        // = incremental——必须在收口置 None **之前**派生，否则增量出身
        // 在台账上无痕。
        let history_mode = history_mode_for(meta.incremental.is_some());
        // 增量收口：incremental 置 None（target 锚已在增量开始写入
        // anchored_commit——done 后成为对外新锚）。
        meta.incremental = None;
        let done_n = meta.files.done.len();
        let gap_n = meta.files.gap.len();
        let version = meta.version;
        meta.history.push(HistoryEntry {
            version,
            mode: history_mode.to_string(),
            at: chrono::Utc::now().to_rfc3339(),
            outcome: "done".to_string(),
            files_done: done_n,
            gap: gap_n,
        });
        if let Err(e) = meta.save(&info_root) {
            shared.set_fail(format!("meta 落盘失败: {e}"));
        }
        (meta.version, done_n, gap_n, history_mode)
    };
    shared.emit(TiangongEvent::Finished {
        code_root: shared.root_label(),
        version,
        done: done_n,
        gap: gap_n,
    });
    shared.journal.log(JournalEvent::Done {
        version,
        files_done: done_n,
        gap: gap_n,
        mode: done_mode,
    });
    // done 终态落盘失败 = 诚实降级 failed（Finished 事件已发但真相必须跟上）。
    if let Some(reason) = fail_reason(&shared) {
        finish_by_stop(&shared, StopReason::Fail(reason)).await;
    }
    engine.cleanup_running(&pair.code_root, &shared.finishing);
}

/// Phase 2 窗口：枚举 → 选码文件 → 滤已完成 → 摘要窗口。full 族（无
/// 增量态）在选型后做伴生孤儿清扫（B3：无 git 时 full 是删除收敛的唯一
/// 兜底；枚举面不全诚实跳过）。
async fn phase_two_window(shared: &Arc<TaskShared>, code_root: &Path) -> WindowOutcome {
    let listing = match enumerate_tree(code_root) {
        Ok(l) => l,
        Err(e) => return WindowOutcome::Failed(format!("目录树枚举失败: {e}")),
    };
    // 全量盘点裁决消费（sidecar 优先；meta 投影只是展示界）。
    let inventory = {
        let meta = shared.meta.lock().await;
        load_full_inventory(&shared.info_root, &meta.inventory)
    };
    let files = select_code_files(&listing, &inventory);
    let is_full_family = shared.meta.lock().await.incremental.is_none();
    let mut orphans_removed = 0usize;
    if is_full_family && !listing.truncated {
        let selected: BTreeSet<String> = files.iter().cloned().collect();
        let removed = sweep_orphan_companions(&shared.info_root, &selected);
        orphans_removed = removed.len();
        journal_removed(&shared.journal, "orphan_companions", &removed);
        if orphans_removed > 0 {
            tracing::info!("[Tiangong] full 孤儿伴生清扫 ×{orphans_removed}");
        }
    }
    // 选型依据留痕：每个入选文件引用哪个目录裁决（selected_files.txt，
    // 逐行「文件<TAB>裁决目录」）；无任何祖先目录有记录 = 防御性纳入，
    // 单列计数——SCSDK 事故（盘点吃漏全靠防御兜底）的烟雾报警器面。
    let decisions: HashMap<&str, bool> = inventory
        .iter()
        .map(|d| (d.path.as_str(), d.include))
        .collect();
    let mut undecided = 0usize;
    let mut basis_lines: Vec<String> = Vec::with_capacity(files.len());
    for f in &files {
        match nearest_verdict(f, &decisions) {
            Some((dir, _)) => basis_lines.push(format!("{f}\t{dir}")),
            None => {
                undecided += 1;
                basis_lines.push(format!("{f}\t<无盘点记录·防御性纳入>"));
            }
        }
    }
    shared
        .journal
        .note_raw("selected_files.txt", &basis_lines.join("\n"));
    if undecided > 0 {
        tracing::warn!(
            "[tiangong] {undecided} 个入选文件无任何盘点裁决记录（防御性纳入）——盘点面可能吃漏，查 tiangong.inventory.json 与 journal"
        );
    }
    let done: BTreeSet<String> = shared
        .meta
        .lock()
        .await
        .files
        .done
        .iter()
        .cloned()
        .collect();
    let jobs: Vec<String> = files
        .iter()
        .filter(|f| !done.contains(*f))
        .cloned()
        .collect();
    shared.journal.log(JournalEvent::SelectFiles {
        tree_files: listing.files.len(),
        selected: files.len(),
        jobs: jobs.len(),
        orphans_swept: orphans_removed,
        undecided,
    });
    summarize_window(shared.clone(), jobs).await
}

/// 增量受影响链（目录闭包，自底向上序直接可用）：resummarize ∪ touch ∪
/// delete 的全部祖先目录（含根 "."）。
fn affected_dir_chain(inc: &IncrementalState) -> BTreeSet<String> {
    let mut files: Vec<String> = Vec::new();
    files.extend(inc.resummarize.iter().cloned());
    files.extend(inc.touch.iter().cloned());
    files.extend(inc.delete.iter().cloned());
    synthesis_dir_order(&files).into_iter().collect()
}

/// Phase 1 盘点调用（JSON 解析失败重试 2 次=共 3 次尝试；仍失败 → 任务
/// failed——盘点是全链地基，不猜。计划 §七）。
async fn run_inventory(
    shared: &Arc<TaskShared>,
    listing: &TreeListing,
) -> Result<Vec<DirClass>, StopReason> {
    let chunks = build_inventory_chunks(listing);
    let attempts = 3usize;
    let mut parts: Vec<Vec<DirClass>> = Vec::with_capacity(chunks.len());
    for (i, chunk) in chunks.iter().enumerate() {
        let user = prompts::inventory_user_prompt(chunk);
        let dirs_in = chunk.lines().filter(|l| l.starts_with("D ")).count();
        // 分片留痕：提示词原文 + 模型响应原文（裁决溯源第一现场）。
        shared
            .journal
            .note_raw(&format!("inventory/chunk_{:02}.user.txt", i + 1), &user);
        let started = std::time::Instant::now();
        let mut used = 0usize;
        let mut last = String::new();
        let mut part: Option<Vec<DirClass>> = None;
        for _ in 0..attempts {
            used += 1;
            match shared
                .engine
                .invoker
                .complete(
                    prompts::TIANGONG_INVENTORY_SYSTEM,
                    user.clone(),
                    MAX_TOKENS_INVENTORY,
                )
                .await
            {
                Err(InvokerError::Absent) => return Err(StopReason::Pause),
                Err(InvokerError::Content(e)) => last = e,
                Ok(text) => {
                    // 逐尝试分文件（重试时不互相覆盖——解析失败的
                    // 前几次响应正是要查的现场）。
                    shared.journal.note_raw(
                        &format!("inventory/chunk_{:02}.attempt{used}.response.txt", i + 1),
                        &text,
                    );
                    match parse_inventory_json(&text) {
                        Ok(dirs) => {
                            part = Some(dirs);
                            break;
                        }
                        Err(e) => last = format!("盘点 JSON 解析失败: {e}"),
                    }
                }
            }
        }
        let Some(part) = part else {
            // 盘点是全链地基，任一分片重试耗尽即停车（可续跑：resume 按
            // phase 重入 Inventorying 重跑盘点——见 resume 相位映射）。
            shared.journal.log(JournalEvent::InventoryChunk {
                idx: i + 1,
                total: chunks.len(),
                dirs_in,
                attempts: used,
                ok: false,
                error: Some(last.clone()),
                duration_ms: started.elapsed().as_millis(),
            });
            return Err(StopReason::Stalled(format!(
                "盘点分片 {}/{} 失败: {last}",
                i + 1,
                chunks.len()
            )));
        };
        shared.journal.log(JournalEvent::InventoryChunk {
            idx: i + 1,
            total: chunks.len(),
            dirs_in,
            attempts: used,
            ok: true,
            error: None,
            duration_ms: started.elapsed().as_millis(),
        });
        parts.push(part);
    }
    let mut merged = Vec::new();
    merge_inventory_dirs(parts, &mut merged);
    Ok(merged)
}

/// 带重试的单调用（内容性失败重试；Absent 立即上抛 Pause；重试耗尽 =
/// [`StopReason::Stalled`] 可续跑停车——限流/上游故障不再死局，2026-12-04
/// 真机实证的 failed 三面撞死根除）。
async fn invoke_with_retry(
    invoker: &dyn TiangongLlmInvoker,
    system: &str,
    user: String,
    max_tokens: u32,
    attempts: usize,
) -> Result<String, StopReason> {
    let mut last = String::new();
    for _ in 0..attempts.max(1) {
        match invoker.complete(system, user.clone(), max_tokens).await {
            Ok(text) => return Ok(text),
            Err(InvokerError::Absent) => return Err(StopReason::Pause),
            Err(InvokerError::Content(e)) => last = e,
        }
    }
    Err(StopReason::Stalled(last))
}

/// 单窗口摘要执行（Phase 2 与兜底轮共用；有界并发 worker 池 + 保险丝 +
/// estop/取消协作检查点）。返回聚合结果。
async fn summarize_window(shared: Arc<TaskShared>, jobs: Vec<String>) -> WindowOutcome {
    if jobs.is_empty() {
        // 空窗口也要尊重 estop（阶段边界冻结；release 后用户续跑）。
        if shared.estop_engaged() {
            shared.paused.store(true, Ordering::SeqCst);
        }
        return window_verdict(&shared);
    }
    let queue = Arc::new(StdMutex::new(VecDeque::from(jobs)));
    let concurrency = shared.cfg.concurrency.max(1);
    let mut handles = Vec::new();
    for _ in 0..concurrency {
        let shared = shared.clone();
        let queue = queue.clone();
        handles.push(tokio::spawn(async move {
            loop {
                // estop → paused（release 后续跑；计划 §四）。
                if shared.estop_engaged() {
                    shared.paused.store(true, Ordering::SeqCst);
                    return;
                }
                if shared.cancel.load(Ordering::SeqCst) {
                    shared.cancelled.store(true, Ordering::SeqCst);
                    return;
                }
                if shared.paused.load(Ordering::SeqCst) {
                    return;
                }
                // 保险丝：到顶不再取新文件（在飞文件完成即收口；计划 §五）。
                let max = shared.cfg.max_files_per_run;
                if max > 0 && shared.window.load(Ordering::SeqCst) >= max as usize {
                    return;
                }
                let job = queue.lock().expect("queue lock").pop_front();
                let Some(job) = job else { return };
                process_file(&shared, &job).await;
            }
        }));
    }
    for h in handles {
        let _ = h.await;
    }
    window_verdict_after(&shared, &queue)
}

/// 窗口裁决（优先级：失败 > paused > cancelled > 完成）。
fn window_verdict(shared: &Arc<TaskShared>) -> WindowOutcome {
    if let Some(reason) = fail_reason(shared) {
        return WindowOutcome::Failed(reason);
    }
    if shared.paused.load(Ordering::SeqCst) {
        return WindowOutcome::Paused;
    }
    if shared.cancelled.load(Ordering::SeqCst) {
        return WindowOutcome::Cancelled;
    }
    WindowOutcome::Completed
}

/// 窗口裁决 + 保险丝判定：队列非空 = 保险丝拦停（还有文件没消费）→ Parked。
fn window_verdict_after(
    shared: &Arc<TaskShared>,
    queue: &StdMutex<VecDeque<String>>,
) -> WindowOutcome {
    let base = window_verdict(shared);
    if base == WindowOutcome::Completed && !queue.lock().expect("queue lock").is_empty() {
        return WindowOutcome::Parked;
    }
    base
}

/// 单文件处理：读取（cap 截断）→ LLM 摘要（重试）→ 伴生写入 → checkpoint。
/// Absent → paused（**不进 gap**——调用器失效分臂）；内容性失败重试耗尽 →
/// gap（诚实带原因）。
async fn process_file(shared: &Arc<TaskShared>, rel: &str) {
    // 每文件前再探 estop（在飞窗口收敛）。
    if shared.estop_engaged() {
        shared.paused.store(true, Ordering::SeqCst);
        return;
    }
    let abs = shared.code_root.join(rel.replace('\\', "/"));
    let (content, truncated) = match std::fs::read(&abs) {
        Ok(bytes) => {
            let cap = shared.cfg.single_file_read_cap_bytes as usize;
            if cap > 0 && bytes.len() > cap {
                (String::from_utf8_lossy(&bytes[..cap]).into_owned(), true)
            } else {
                (String::from_utf8_lossy(&bytes).into_owned(), false)
            }
        }
        Err(e) => {
            record_gap(shared, rel, format!("读取失败: {e}")).await;
            return;
        }
    };
    let user = prompts::file_summary_user_prompt(rel, &content, truncated);
    let attempts = 1 + shared.cfg.file_retry.max(1);
    let started = std::time::Instant::now();
    let mut last_err = String::new();
    for used in 1..=attempts {
        if shared.estop_engaged() {
            shared.paused.store(true, Ordering::SeqCst);
            return;
        }
        if shared.cancel.load(Ordering::SeqCst) {
            shared.cancelled.store(true, Ordering::SeqCst);
            return;
        }
        match shared
            .engine
            .invoker
            .complete(
                prompts::TIANGONG_FILE_SUMMARY_SYSTEM,
                user.clone(),
                MAX_TOKENS_FILE_SUMMARY,
            )
            .await
        {
            Ok(text) => {
                // 输出校验（2026-12-08 内容质量批）：①推脱/元话语检测——
                // 首试模型回对话推脱（真实事故：cluster-uat main.rs 超
                // 512K 截断喂入后回「若您希望我重新生成……」）此前被当
                // 摘要记 done；命中即弃置重试。②剥整篇外层代码围栏 +
                // 撞顶疑似截断标注。
                if summary_is_chatter(&text) {
                    last_err = "模型输出为对话推脱/元话语而非摘要（已弃置，重试）".to_string();
                    continue;
                }
                let text = mark_if_cut(&strip_outer_code_fence(&text));
                let comp_rel = match companion_rel_for(Path::new(rel)) {
                    Ok(c) => c,
                    Err(e) => {
                        record_gap(shared, rel, e).await;
                        return;
                    }
                };
                let comp_abs = shared.info_root.join(comp_rel);
                if !within_info_root(&shared.info_root, &comp_abs) {
                    record_gap(shared, rel, "伴生路径越界（防御拒绝）".to_string()).await;
                    return;
                }
                if let Some(parent) = comp_abs.parent()
                    && let Err(e) = std::fs::create_dir_all(parent)
                {
                    record_gap(shared, rel, format!("伴生目录创建失败: {e}")).await;
                    return;
                }
                match nemesis_utils::write_file_atomic(
                    &comp_abs.to_string_lossy(),
                    text.as_bytes(),
                    0o600,
                ) {
                    Ok(()) => {
                        shared.journal.log(JournalEvent::FileDone {
                            path: rel.to_string(),
                            attempts: used,
                            duration_ms: started.elapsed().as_millis(),
                            chars: text.chars().count(),
                        });
                        checkpoint_done(shared, rel).await;
                        return;
                    }
                    Err(e) => last_err = format!("伴生写入失败: {e}"),
                }
            }
            Err(InvokerError::Absent) => {
                // 调用器缺席：任务 paused，本文件不进 gap（分臂纪律）。
                shared.paused.store(true, Ordering::SeqCst);
                return;
            }
            Err(InvokerError::Content(e)) => last_err = e,
        }
    }
    record_gap(shared, rel, last_err).await;
}

/// 成功 checkpoint：done 追加（兜底轮臂同时摘 gap）+ meta 落盘 + 窗口
/// 计数 + 事件。meta 落盘失败 → fail 标记（任务 failed，诚实停车）。
async fn checkpoint_done(shared: &Arc<TaskShared>, rel: &str) {
    {
        let mut meta = shared.meta.lock().await;
        if let Some(pos) = meta.files.gap.iter().position(|g| g.path == rel) {
            meta.files.gap.remove(pos);
        }
        if !meta.files.done.iter().any(|d| d == rel) {
            meta.files.done.push(rel.to_string());
        }
        if let Err(e) = meta.save(&shared.info_root) {
            shared.set_fail(format!("meta 落盘失败: {e}"));
            return;
        }
    }
    shared.window.fetch_add(1, Ordering::SeqCst);
    shared.emit(TiangongEvent::FileDone {
        code_root: shared.root_label(),
        path: rel.to_string(),
    });
}

/// gap 记账（upsert 原因；meta 落盘 + 事件 + 留痕）。
async fn record_gap(shared: &Arc<TaskShared>, rel: &str, reason: String) {
    shared.journal.log(JournalEvent::FileGap {
        path: rel.to_string(),
        reason: reason.clone(),
    });
    {
        let mut meta = shared.meta.lock().await;
        if let Some(existing) = meta.files.gap.iter_mut().find(|g| g.path == rel) {
            existing.reason = reason.clone();
        } else {
            meta.files.gap.push(GapEntry {
                path: rel.to_string(),
                reason: reason.clone(),
            });
        }
        if let Err(e) = meta.save(&shared.info_root) {
            shared.set_fail(format!("meta 落盘失败: {e}"));
        }
    }
    shared.emit(TiangongEvent::FileGap {
        code_root: shared.root_label(),
        path: rel.to_string(),
        reason,
    });
}

/// 综合目录序：done 文件的全部祖先目录闭包（含根 "."），自底向上
/// （深度降序；同深字典序；根深度恒 0 殿后）。
pub fn synthesis_dir_order(done: &[String]) -> Vec<String> {
    let mut set: BTreeSet<String> = BTreeSet::new();
    for f in done {
        let mut cur = Path::new(f).parent();
        while let Some(d) = cur {
            let rel = norm_rel(&d.to_string_lossy());
            set.insert(rel.clone());
            if rel == "." {
                break;
            }
            cur = d.parent();
        }
    }
    let depth = |s: &str| {
        if s == "." {
            0
        } else {
            s.split('/').filter(|p| !p.is_empty()).count()
        }
    };
    let mut v: Vec<String> = set.into_iter().collect();
    v.sort_by(|a, b| depth(b).cmp(&depth(a)).then_with(|| a.cmp(b)));
    v
}

/// 目录综合材料拼装（全部有界；缺失诚实注记）：
/// ① 本目录代码文件的伴生摘要；② 文档/配置文件节选；③ 子目录 TIANGONG.md。
/// 直接子目录 rel 清单（排序；"." 自身排除）。
fn child_dir_rels(listing: &TreeListing, dir_rel: &str) -> Vec<String> {
    let mut v: Vec<String> = listing
        .dirs
        .iter()
        .filter(|d| *d != "." && parent_rel(d) == dir_rel)
        .cloned()
        .collect();
    v.sort();
    v
}

/// 子页喂入统计（进 Synth 留痕）。
struct ChildFeedStats {
    /// 盘上有子页的子目录数。
    paged: usize,
    /// 被缩水截取的子页数。
    clipped: usize,
}

/// ③ 子目录文档喂入（缩水保底版，2026-12-08 内容质量批）：有页子目录
/// 全部喂入；总量超预算时按「预算/页数」均摊截取（下限
/// [`CHILD_DOC_SLICE_MIN`]），不再字典序硬断整份丢弃——旧形态在真实
/// 仓库把枢纽页饿穿（`crates/` 56 个 crate 只喂到前 19 个，27 个被
/// 模型写成「留白——详情待整理」假缺口）。返回 (材料段, 统计)。
fn feed_child_docs(info_root: &Path, child_docs: &[String]) -> (String, ChildFeedStats) {
    let pages: Vec<&String> = child_docs
        .iter()
        .filter(|d| {
            info_root
                .join(d.replace('\\', "/"))
                .join("TIANGONG.md")
                .is_file()
        })
        .collect();
    let mut stats = ChildFeedStats {
        paged: pages.len(),
        clipped: 0,
    };
    if pages.is_empty() {
        return (String::new(), stats);
    }
    let per_child =
        (CHILD_DOC_TOTAL_CAP / pages.len()).clamp(CHILD_DOC_SLICE_MIN, CHILD_DOC_CAP_BYTES);
    let mut sections = String::new();
    for d in &pages {
        let doc_abs = info_root.join(d.replace('\\', "/")).join("TIANGONG.md");
        let Ok(bytes) = std::fs::read(&doc_abs) else {
            continue;
        };
        let take = bytes.len().min(per_child);
        if take < bytes.len() {
            stats.clipped += 1;
        }
        let text = String::from_utf8_lossy(&bytes[..take]);
        sections.push_str(&format!("### 子目录 {d} 的 TIANGONG.md\n"));
        sections.push_str(text.trim());
        sections.push('\n');
    }
    if stats.clipped > 0 {
        sections.push_str("…[子目录文档较多，每份仅按预算缩水截取开头部分]\n");
    }
    (sections, stats)
}

/// 子页首行（导航一句话）：首个非空行剥掉标题井号；80 字符截断。
fn child_page_first_line(info_root: &Path, child_rel: &str) -> Option<String> {
    let abs = info_root
        .join(child_rel.replace('\\', "/"))
        .join("TIANGONG.md");
    let text = std::fs::read_to_string(&abs).ok()?;
    let raw = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let line = raw.trim_start_matches('#').trim();
    if line.is_empty() {
        return None;
    }
    let mut s: String = line.chars().take(80).collect();
    if line.chars().count() > 80 {
        s.push('…');
    }
    Some(s)
}

/// 引擎确定性生成「## 子目录」导航节（2026-12-08 内容质量批）：
/// 子目录清单不再依赖模型输出预算——旧形态 2048 token 输出上限把
/// 67 个有独立子页的目录从父页导航里挤掉（`crates/TIANGONG.md` 里
/// nemesis-web 全文 0 次出现）。有子页的取子页首行作一句话描述，
/// 无子页的只列名字。子目录清单为空 = None（不追加节）。
fn build_child_listing_section(info_root: &Path, child_docs: &[String]) -> Option<String> {
    if child_docs.is_empty() {
        return None;
    }
    let mut sb = String::from("## 子目录\n");
    for d in child_docs {
        let name = d.rsplit(['/', '\\']).next().unwrap_or(d);
        match child_page_first_line(info_root, d) {
            Some(line) => sb.push_str(&format!("- `{name}/`：{line}\n")),
            None => sb.push_str(&format!("- `{name}/`\n")),
        }
    }
    Some(sb)
}

/// 剥掉模型自写的「## 子目录」尾节（导航节由引擎统一追加，模型写的
/// 不全且与引擎版重复）。命中规则：标题行剥井号后**恰好**为「子目录」
/// （`## 子目录`/`### 子目录`/`##子目录` 都认）——内容性标题如
/// 「## 子目录文档」不误吃。
fn strip_model_child_listing(text: &str) -> String {
    fn is_listing_heading(line: &str) -> bool {
        let Some(rest) = line.trim().strip_prefix('#') else {
            return false;
        };
        rest.trim_start_matches('#').trim() == "子目录"
    }
    let cut = text.lines().position(is_listing_heading);
    match cut {
        Some(i) => text
            .lines()
            .take(i)
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_string(),
        None => text.trim_end().to_string(),
    }
}

/// 摘要输出是否为对话推脱/元话语（真实事故：cluster-uat main.rs 超
/// 512K 截断喂入后，模型首试回「若您希望我重新生成……请明确确认」式
/// 推脱，引擎此前只拒空输出 → 推脱话术被当摘要记 done）。判定双臂：
/// 开头 160 字符窗口内词表命中 ≥2，或命中 1 且总长 <400（真推脱话术
/// 短且多词齐现；正文里偶引「请明确确认」类中文注释的单命中长摘要
/// 不误伤——误伤代价是重试后仍推脱落 gap，少一篇摘要）。
fn summary_is_chatter(text: &str) -> bool {
    const NEEDLES: [&str; 8] = [
        "若您希望",
        "如果您希望",
        "请明确确认",
        "无法继续摘要",
        "并非新的待摘要",
        "待摘要文件",
        "重新生成该文件",
        "请提供下一个",
    ];
    let window: String = text.chars().take(160).collect();
    let hits = NEEDLES.iter().filter(|n| window.contains(**n)).count();
    if hits >= 2 {
        return true;
    }
    if hits == 1 && text.chars().count() < 400 {
        return true;
    }
    false
}

/// 剥整篇外层代码围栏（真实事故：store.rs.md 撞 1024 token 截断且带
/// 未闭合围栏 + 4 篇整篇包在 ```markdown 里）。仅当首行是 ```lang 形态
/// 且最后一个非空行恰为 ``` 闭合时剥除；正文内的围栏不动。
fn strip_outer_code_fence(text: &str) -> String {
    let lines: Vec<&str> = text.trim().lines().collect();
    if lines.len() < 3 {
        return text.to_string();
    }
    let Some(lang) = lines[0].strip_prefix("```") else {
        return text.to_string();
    };
    if !lang
        .trim()
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return text.to_string();
    }
    let Some(last) = lines.iter().rposition(|l| !l.trim().is_empty()) else {
        return text.to_string();
    };
    if lines[last].trim() != "```" {
        return text.to_string();
    }
    lines[1..last].join("\n").trim().to_string()
}

/// 输出截断疑似标注（启发式，诚实面）：长度进入撞顶区（≥2000 字符）
/// 且末个非空行无收尾标点 → 追加注记。真摘要偶发超长但正常收笔的
/// 不误标（有终止标点即放行）。
fn mark_if_cut(text: &str) -> String {
    const TERMINALS: [char; 12] = [
        '。', '！', '？', '；', '．', '.', '!', '?', '”', '）', '】', '»',
    ];
    if text.chars().count() < 2000 {
        return text.to_string();
    }
    let last_line = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    match last_line.trim_end().chars().last() {
        Some(c) if TERMINALS.contains(&c) => text.to_string(),
        _ => format!("{text}\n\n[摘要可能因输出上限被截断]"),
    }
}

fn build_dir_materials(
    shared: &TaskShared,
    dir_rel: &str,
    listing: &TreeListing,
    meta: &TiangongMeta,
) -> (String, ChildFeedStats) {
    let is_root = dir_rel == ".";
    let mut sb = String::new();
    if is_root {
        sb.push_str("（项目根目录）\n");
    }

    // ① 伴生摘要
    let mut files_in_dir: Vec<&String> = meta
        .files
        .done
        .iter()
        .filter(|f| parent_rel(f) == dir_rel)
        .collect();
    files_in_dir.sort();
    if !files_in_dir.is_empty() {
        sb.push_str("## 代码文件摘要\n");
        for f in files_in_dir {
            let comp = companion_rel_for(Path::new(f))
                .unwrap_or_else(|_| PathBuf::from(format!("{f}.md")));
            let abs = shared.info_root.join(comp);
            sb.push_str(&format!("### {f}\n"));
            match std::fs::read_to_string(&abs) {
                Ok(text) => {
                    if text.chars().count() > SUMMARY_IN_SYNTH_CAP {
                        let cut: String = text.chars().take(SUMMARY_IN_SYNTH_CAP).collect();
                        sb.push_str(&cut);
                        sb.push_str("\n…[本摘要超长已截断]\n");
                    } else {
                        sb.push_str(text.trim());
                        sb.push('\n');
                    }
                }
                Err(_) => sb.push_str("[摘要文件缺失]\n"),
            }
            sb.push('\n');
        }
    }

    // ② 文档/配置节选
    let mut agg_total = 0usize;
    let mut text_files: Vec<&String> = listing
        .files
        .iter()
        .filter(|f| parent_rel(f) == dir_rel && is_text_aggregate_file(f))
        .collect();
    text_files.sort();
    if !text_files.is_empty() {
        sb.push_str("## 文档与配置节选\n");
        for f in text_files {
            if agg_total >= AGG_TOTAL_CAP_BYTES {
                sb.push_str("…[节选总量超限，其余省略]\n");
                break;
            }
            let abs = shared.code_root.join(f.replace('\\', "/"));
            match std::fs::read(&abs) {
                Ok(bytes) => {
                    let take = bytes.len().min(AGG_FILE_CAP_BYTES);
                    let text = String::from_utf8_lossy(&bytes[..take]);
                    let cut: String = text.chars().take(SUMMARY_IN_SYNTH_CAP).collect();
                    sb.push_str(&format!(
                        "### {f}{}\n",
                        if bytes.len() > AGG_FILE_CAP_BYTES {
                            "（超长已截断）"
                        } else {
                            ""
                        }
                    ));
                    sb.push_str(&cut);
                    sb.push('\n');
                    agg_total += take;
                }
                Err(e) => sb.push_str(&format!("### {f}\n[读取失败: {e}]\n")),
            }
            sb.push('\n');
        }
    }

    // ③ 子目录 TIANGONG.md（直接子目录，自底向上序保证已存在；
    // 缩水保底喂入——超预算不再字典序硬断丢弃整份）
    let child_docs = child_dir_rels(listing, dir_rel);
    let (doc_sections, feed_stats) = feed_child_docs(&shared.info_root, &child_docs);
    if !doc_sections.is_empty() {
        sb.push_str("## 子目录文档\n");
        sb.push_str(&doc_sections);
    }
    if !child_docs.is_empty() {
        sb.push_str("## 子目录\n");
        for d in &child_docs {
            sb.push_str(&format!("- {d}/\n"));
        }
    }
    (sb, feed_stats)
}

/// 相对路径的父目录（"." = 根；根的父还是根）。
fn parent_rel(rel: &str) -> String {
    let p = Path::new(rel);
    match p.parent() {
        Some(d) => {
            let s = d.to_string_lossy();
            if s.is_empty() {
                ".".to_string()
            } else {
                norm_rel(&s)
            }
        }
        None => ".".to_string(),
    }
}

#[cfg(test)]
mod tests;
