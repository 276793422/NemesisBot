//! Checkpoint store — snapshot-based edit safety net.
//!
//! Before a writer tool (`write_file`/`edit_file`（含 action=append）/
//! `delete_file`)
//! changes a file, the agent records the file's pre-edit content here, keyed to
//! the current user turn. A rewind can then restore the workspace to an earlier
//! turn — restoring code, or (caller-side) the conversation, or both.
//!
//! （devtool-upgrade，2026-09-06）：**双后端**。
//!
//! - **git 影子库**（`{workspace}/.git` 存在且为目录时启用）：独立 git-dir
//!   `{workspace}/logs/checkpoints.git`（bare init + `set_workdir` attach，
//!   绝不触碰用户真实 `.git`），`objects/info/alternates` 指向真实仓库
//!   objects → 已提交 blob 零拷贝复用，只有未提交内容落影子库。track =
//!   turn 边界（`begin`）对整个工作区 `index.add_all` + `write_tree`，记
//!   `(turn, tree_oid)`——**shell/exec 副作用也被快照**（工具级 preview
//!   声明只用于 picker 展示与落盘纪律）。restore =
//!   `diff_tree_to_tree(target..current)` 分类 → `checkout_tree` 按路径恢复
//!   加显式删除多余文件——diff 集是真实工作区差异，天然覆盖 shell 产物。
//!   gc（2026-10-27）：默认关（`checkpoint.gc.enabled`），
//!   开启后重建式清扫影子库自有对象（保留集 = 最近 N turn ∪ N 天 ∪
//!   undo/redo 栈触达 tree；重建式不碰主仓 `.git/objects`），见
//!   `checkpoint/gc.rs`。
//!   **多根快照（统一围栏批次 3，2026-12-24）**：扩展根（**用户工作根**：
//!   注册表 extra_dirs ∪ 知识库配对双根）各自有独立影子库
//!   `{影子库.parent()}/xroots/<sha256 前 8 hex>.git`，begin 逐根捕获
//!   tree 进 `Checkpoint.extra_trees`，restore / 冲突预检对每根跑同款
//!   diff——exec/shell 在扩展目录的副作用也进回退安全网（此前影子树只罩
//!   主根，扩展目录执行面是完全盲区）。xroots 库不写 alternates、不跑
//!   `is_workspace_ignored`；嵌套 `.git` 子目录以目录形态条目交回调裁决
//!   （`is_directory_form` skip）——嵌套仓整体 opaque 不进快照、rewind 不
//!   触碰；gc 暂不覆盖 xroots 库（诚实边界声明见 `checkpoint/gc.rs`
//!   模块文档）。
//!   **根集合规则**：快照只收用户工作根——Bot 域内部放行根（agent_home /
//!   `<ws>/agents/`：多会话共有的运行时属主数据域，且项目 store 自身就
//!   落 agent_home 下）绝不进快照：喂进去 = 自指快照逐 turn 自变、空 turn
//!   也落盘、影子库无界增长，rewind 还会强制回滚连坐其他会话的 Bot 域
//!   资产。装配面正向派生（`agent_factory::shared::checkpoint_extra_roots`）
//!   + `set_extra_roots` 注册闸（自指 / 主根内 / 嵌套三条丢弃规则）双保险。
//! - **JSON 回落**（约束）：无 `.git`、`.git` 是文件（linked worktree/
//!   submodule）、或影子库初始化失败 → 原有 git-free JSON 快照（每个 turn
//!   一个 JSON 文件，`FileSnap` 存全文）原样保留，行为逐字节不变。
//!   两形态回归测试齐备。
//!
//! 快照落盘：`{workspace}/logs/checkpoints/`（2026-08-30 统一收编进 logs
//! 家族）。git 模式沿用同一 JSON 索引——`Checkpoint.tree` 存 tree hash、
//! 工作区内文件的 `files[].content` 恒 None（内容在 git 对象里）、`paths`
//! 存工具声明路径供 picker 展示（JSON 模式 `paths` 同步填充，老 JSON 无此
//! 字段由 `list_meta` 回退 `files`）。**跨模式安全**：会话丢失 `.git` 后以
//! JSON 形态加载 git 时代索引时，restore 按 `tree.is_some()` 识别 git 时代
//! 记录、对 in-root None 条目诚实 no-op（绝不按 JSON 语义误删）。
//!
//! 落盘纪律（2026-08-30）：**只有产生了文件快照的 turn 才落盘**。内部请求
//! （history 翻页/watchdog）的空 turn 只存在于内存、不写文件。git 模式
//! `begin` 时若工作区 tree 与上一 turn 不同（shell 副作用已发生）也落盘，
//! 否则空 turn 同样跳过——翻页请求不留壳。统一围栏批次 3：任一扩展根
//! tree 变化同样参与落盘纪律（纯 exec 副作用 turn 的回退基线也要落盘）。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::r#loop::{FileChange, FileChangeKind};

// checkpoint gc（默认关；重建式影子库清扫 +
// JSON 镜像清扫）。见 checkpoint/gc.rs 模块文档。
mod gc;

/// One file's pre-edit state at the moment it was first touched in a turn.
/// `content == None` **且** `kind == Create`（或旧 JSON 条目 kind 缺失）=
/// 文件当时不存在，restore 走删除臂；`content == None` 且 `kind` 为
/// Modify/Delete = 快照读取失败（非 UTF-8 / 文件被锁 / 权限拒绝）——
/// 基线数据从未捕获，restore 诚实进 failures 保持现状，**绝不落删除臂**
/// （把现存文件整删 = 数据毁坏）。
///
/// git 模式下工作区内文件的 content 恒为 `None`（内容在影子库 tree 里，不
/// 双份存储）；工作区外的声明路径（absolute path 写出工作区、restrict 关闭
/// 时合法）仍按 JSON 语义读全文——影子树罩不住工作区外。restore 侧对
/// git 时代记录的 None 有独立守卫（tree 负责），不经本 kind 判别。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileSnap {
    pub path: String,
    pub content: Option<String>,
    /// 声明时的变更类别（serde default 兼容老 JSON：None = 旧条目不可
    /// 归属，维持旧删除语义）。
    #[serde(default)]
    pub kind: Option<FileChangeKind>,
}

/// 单个扩展根的 turn 树快照（统一围栏批次 3：checkpoint 多根——扩展目录
/// 的 exec/shell 副作用此前不进任何快照，rewind 完全不回退）。
///
/// `root` 存**绝对路径**：restore 按记录直接写回，不依赖装配时注册表现场
/// （扩展根被移除后 rewind 仍可按记录恢复，根目录消失则诚实进 failures）。
/// `tree` = begin 时刻该根影子库的 tree hex。JSON 回落形态恒空（无影子
/// 库，既有「只有声明面」约束不变）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExtraTreeSnapshot {
    pub root: String,
    pub tree: String,
}

/// 祖先形态扩展根的主根排除键（统一围栏批次 3）：扩展根影子库的 workdir
/// 键与主根键，均为 [`CheckpointStore::path_key`] 形态（构造见
/// [`CheckpointStore::main_root_exclusion`]）。add_all 回调裁决零 IO。
#[cfg(feature = "checkpoint-git")]
struct MainRootExclusion {
    workdir: String,
    main: String,
}

#[cfg(feature = "checkpoint-git")]
impl MainRootExclusion {
    /// `path` = 扩展根影子库 repo 相对路径；落在主根下 → true。
    fn under(&self, path: &Path) -> bool {
        let full = format!(
            "{}/{}",
            self.workdir,
            CheckpointStore::norm_path_form(&path.to_string_lossy())
        );
        // 回调拿到的是盘上**原样大小写**的相对路径，而 `workdir` / `main`
        // 两侧键已是 `path_key` 形态（Windows 折叠过大小写）——路径段必须
        // 按同一口径归一后再比，否则目录名带大写（真实项目目录的常态）时
        // 比对恒 false、排除整体失效（2026-12-25 提交前复审实证修复：
        // `MyProject/code.txt` 进了扩展树；全小写夹具曾把它掩盖成绿）。
        let full = CheckpointStore::path_key(Path::new(&full));
        CheckpointStore::key_contains(&self.main, &full)
    }
}

/// 单路径「变更后指纹」——turn 收尾封印
/// （`seal_turn`）时该路径的**现盘**内容 sha256 hex。`hash == None` = 封印
/// 时刻文件已不在盘上（删除语义）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub path: String,
    pub hash: Option<String>,
}

/// 单条冲突——rewind 目标之后声明过该路径的 checkpoint 封印指纹与
/// 当前盘上内容不一致（文件在 checkpoint 之后被外部修改）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckpointConflict {
    pub path: String,
    pub expected_hash: String,
    pub current_hash: String,
}

/// 冲突预检报告。`unchecked_paths` = 最后声明该路径的 turn 尚未封印
/// （trailing turn 进行中 / 崩溃未走到封印点）——诚实跳过不比对，绝不回退
/// 到更旧的 seal（旧 seal 是更早状态，会把 agent 自己的后续变更误报成
/// 外部修改）。
#[derive(Debug, Clone, Default)]
pub struct CheckpointConflictReport {
    pub conflicts: Vec<CheckpointConflict>,
    pub unchecked_paths: Vec<String>,
    /// git 全树预检补充：「最后 begin 之后新出现」的未声明路径中
    /// **target 树不存在**的子集（`unchecked_paths` 的 Added 形态——
    /// restore 对这类路径做物理删除）。target/reference 双无 = 它们不是
    /// 任何被回退 turn 开始前已存在的文件：会话结束后新出现的外部文件
    /// （用户手工放置）被误删即不可逆数据销毁。消费方（rewind_from_cut）
    /// 按 mtime 与被回退最后行时间戳比对，空闲期诞生的默认拒绝
    /// （force 显式强过）；被回退 turn 窗口内诞生的（产物）不拦。
    pub unchecked_new_paths: Vec<String>,
    /// （会话回退波及面收窄）：回退区间内**其他会话**声明过
    /// 变更的路径。restore 的全树恢复会把它们一并碾掉，但它们不属于本次回
    /// 退的会话意图——与 `conflicts` 同为默认拒绝（force 显式强过）。单列而
    /// 不并入 `conflicts`：它们大概率指纹干净（封印态=现盘态），语义是
    /// 「波及并发会话」而非「外部修改」，消费方能向用户说明差别。
    pub other_session_paths: Vec<String>,
}

/// Anchors the pre-edit state of every distinct file touched during one user turn.
///
/// `paths`（新增，serde default 兼容老 JSON）：本 turn 工具声明的变更路径
/// （preview_all 集合），供 picker/meta 展示。`tree`（新增）：git 模式下
/// `begin` 时刻的影子库 tree hex；JSON 模式恒 None。
///
/// `after` / `sealed`（新增，serde default 兼容老 JSON）：turn 收尾封印
/// 的「变更后指纹」集与封印标记——rewind 冲突预检的比对基线。
///
/// `session`（新增，serde default 兼容老 JSON）：begin 该 turn 的会话
/// 键（`begin_for_session` 穿针）。turn 序号是 loop 全局的
/// （`turn_counter.fetch_add`），而 `sessions.rewind_to_message` 是会话级
/// API——无归属字段时全局截断/全树恢复会把并发会话的变更一并碾掉。None =
/// 旧条目/测试直构造——scope 判定按「同会话」处理（不可归属不惩罚，单会
/// 话行为逐字节不变）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub turn: usize,
    pub time: String, // RFC3339
    pub prompt: String,
    pub files: Vec<FileSnap>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub tree: Option<String>,
    #[serde(default)]
    pub after: Vec<FileFingerprint>,
    #[serde(default)]
    pub sealed: bool,
    #[serde(default)]
    pub session: Option<String>,
    /// 扩展根树快照（统一围栏批次 3；serde default 兼容旧索引条目——旧
    /// 条目空 vec = 旧行为逐字节不变）。
    #[serde(default)]
    pub extra_trees: Vec<ExtraTreeSnapshot>,
}

/// Picker-facing summary of a checkpoint (no file contents).
///
/// `session`（2026-11-17 会话资源盘点投影扩展）：begin 该 turn 的会话键
/// 原样透传（None = 旧条目/测试直构造）。资源看板 checkpoint 类目按它做
/// 会话过滤——不扩展则聚合面拿到全 store 无差别条目（计划 §口径地雷 5）。
#[derive(Debug, Clone)]
pub struct CheckpointMeta {
    pub turn: usize,
    pub time: String,
    pub prompt: String,
    pub paths: Vec<String>,
    pub session: Option<String>,
}

/// 某文件在本库的最早基线锚（首个声明过它的 checkpoint 条目）。
///
/// `tree`：git 形态的影子 tree（内容从 tree 读 blob）；`content`：JSON
/// 形态的 pre-edit 快照内容。二者互补恒有一个可用（同 Checkpoint 语义）。
#[derive(Debug, Clone)]
pub struct CheckpointBase {
    pub turn: usize,
    pub tree: Option<String>,
    pub content: Option<String>,
}

/// （外评）：恢复动作的结构化报告——成功与失败分明，失败项
/// 带原因。此前 restore 家族只回 `(written, deleted)` 两 vec，写失败/删失败
/// 被 `is_ok()` 过滤静默吞掉，rewind 侧无从感知、无条件盖「applied」戳并
/// 摧毁 checkpoint（失败后无法重试）。消费方（rewind 编排）以
/// [`RestoreReport::ok`] 决定是否推进截断。
#[derive(Debug, Default, Clone)]
pub struct RestoreReport {
    pub written: Vec<String>,
    pub deleted: Vec<String>,
    /// 恢复失败项 `(path, 原因)`。整体性失败（如影子 tree 不可达、diff
    /// 失败）以 path=`"*"` 单条承载。非空 = 工作区处于部分恢复态，调用方
    /// 不得推进任何截断。
    pub failures: Vec<(String, String)>,
    /// 零条目信号：`from_turn` 及之后索引里没有任何 checkpoint 条目
    /// （redo 不重建索引的诚实边界后果：redo 过的区间行标记还在、封印
    /// 已退役）。true = tree 与 hybrid 双双无源、本次调用**什么都没做**。
    /// 调用方（rewind 编排）必须把回执诚实化为「只截断对话不回滚文件」
    /// （与 restore_turn=None 无锚臂同待遇），不得盖「applied」戳——
    /// 否则用户看到的回执声称文件已恢复，实盘却留着外部修改。
    pub no_checkpoint_from_turn: bool,
}

impl RestoreReport {
    pub fn ok(&self) -> bool {
        self.failures.is_empty()
    }

    fn merge(&mut self, other: RestoreReport) {
        self.written.extend(other.written);
        self.deleted.extend(other.deleted);
        self.failures.extend(other.failures);
    }
}

/// 一次交付分支捕获的结果——可审分支的寻址面。
///
/// 影子库本无 commit 流（只有 tree 流）：capture = 写当前工作区 tree →
/// 以其为根建单个 commit → `refs/heads/nemesis/<branch>` force 指向它。
/// diff 与统计对 `(base_tree, tree)` 二元组计算，与 commit 链无关——
/// base None 时 diff 以 canonical 空树为基线（全部文件计新增）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct DeliveryBranchCapture {
    /// 完整 ref 名（`refs/heads/nemesis/<branch>`）。
    pub ref_name: String,
    /// 捕获 commit 的 sha（可审交付点）。
    pub commit: String,
    /// 捕获时刻工作区 tree hex。
    pub tree: String,
    /// diff 基线 tree hex（调用方未指定时 = canonical 空树）。
    pub base_tree: String,
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    /// unified diff（相对 `base_tree`）；超 `PATCH_MAX_BYTES` 截断。
    pub patch: String,
    pub patch_truncated: bool,
    /// 逐文件变更清单（typed 证据块 ②）：从 `(base_tree, tree)`
    /// diff 确定性派生（**不依赖 agent 配合**），`sha256` = 交付 tree 中该
    /// blob 内容的摘要——与 commit/tree 同源定格，评审侧可对 patch 重放核
    /// 验。（复评）：含全部变更类型（add/modify/delete）——
    /// 删除条目 `kind=delete` + `old_sha256`（变更前 blob 摘要），评审闸可
    /// 据此核验「删除确实发生」而非零证据放行。空 = 无变更或派生降级（**恒
    /// 序列化**——空清单与「字段缺席」语义不同：前者是派生事实，后者无法
    /// 区分旧 payload 与证据缺失）。
    pub files: Vec<DeliveryFileEntry>,
    /// files 清单截断位（超 [`FILES_MAX`] 诚实注记；只在 true 时序列化）。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub files_truncated: bool,
}

/// 交付清单条目变更类型（serde 小写序列化 `add`/`modify`/`delete`）。
/// rename 在 git delta 层呈现为 delete+add 对，不造第四值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryFileKind {
    Add,
    Modify,
    Delete,
}

/// 交付变更清单单条目（typed 证据块 ②）：相对路径 + 变更类型 + blob 内容
/// sha256 hex。
#[derive(Debug, Clone, serde::Serialize)]
pub struct DeliveryFileEntry {
    /// 交付根内的相对路径（forward slash 形态；派生自 git delta）。
    pub path: String,
    /// 变更类型。
    pub kind: DeliveryFileKind,
    /// 交付 tree 中该 blob 内容的 sha256 hex（64 字符）；delete 条目为空串
    /// 不序列化（无新内容可哈希——变更前内容见 `old_sha256`）。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sha256: String,
    /// 变更前 blob 内容 sha256 hex（`modify`/`delete` 携带；`add` 为空串
    /// 不序列化——新增无「变更前」）。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub old_sha256: String,
}

/// 逐文件清单上限（防异常巨大交付撑爆 wire payload；超限诚实截断 +
/// `files_truncated` 注记，与 patch 截断同契约形态）。
pub const FILES_MAX: usize = 500;

/// 交付 patch 的字节上限（截断保护——异常巨大的交付 diff 不进账本
/// payload；完整 patch 由调用方落盘，账本只引用路径）。
pub const PATCH_MAX_BYTES: usize = 1_000_000;

/// Which persistence backend the store selected at construction (
/// 诊断/测试用——`backend()` 返回 "git" 或 "json"）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointBackend {
    /// git 影子库（`{workspace}/.git` 存在且为目录）。
    Git,
    /// JSON 快照回落（无.git /.git 文件形态 / 影子库初始化失败）。
    Json,
}

struct Inner {
    done: Vec<Checkpoint>,
    /// （第四次外评）：per-session 进行中 turn 桶，键 = 会话键
    /// （None = 旧全局语义：`begin()`/`snapshot()` 兼容路径与存量测试）。
    /// 旧单 `Option<Checkpoint>` 槽被后 begin 的并发会话整体收编——前一
    /// 会话的 snapshot 全落进后一会话名下的 checkpoint（跨会话串档，
    /// rewind 波及面误判）。桶化后各会话各归各位。
    cur: HashMap<Option<String>, Checkpoint>,
    /// per-session 首 touch 去重（与 cur 桶同键同生命周期）。
    seen: HashMap<Option<String>, HashSet<String>>,
    /// BUG-20261229-001 redo 写回凭证：session_key → comparable_path →
    /// 施用时刻盘面指纹 + 时刻。仅 `conflict_scan_scoped` 指纹比对消费
    /// （窗口内最新封印 ≠ 现盘时先查凭证）；不参与索引/锚/恢复语义
    /// （redo 不重建索引的 2026-11-25 裁决边界不动）。落盘 redo_seal.json
    /// 单文件，load 重载。
    redo_seals: HashMap<String, HashMap<String, RedoSealEntry>>,
}

/// redo 写回凭证条目（BUG-20261229-001）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct RedoSealEntry {
    /// redo 前向恢复施用完成时刻该路径的盘面指纹（sha256 hex；None =
    /// 删除臂的「缺席」态——凭证同样背书缺席）。
    fp: Option<String>,
    /// 施用完成时刻（epoch 毫秒）——凭证只豁免「最新封印早于 redo」的
    /// 路径；其后新封印声明同路径 = 新封印是权威，凭证退位（防外部改回
    /// 旧内容骗豁免）。
    at_ms: i64,
}

/// redo 写回凭证落盘文件名（checkpoint 目录内与 turn-*.json 并列；
/// load 按名分流，不进 Checkpoint 解析）。
const REDO_SEAL_FILE: &str = "redo_seal.json";

/// git 影子库后端句柄（非驻留化）。
///
/// **不持有** `git2::Repository`——只存 (影子库路径, 工作区根) 路径对 +
/// 操作串行锁；每个 git 操作经 [`GitBackend::open`] 临时打开 → 操作 →
/// drop。原因：常驻 Repository 会让 libgit2 沿 alternates 链 mmap 目标
/// 项目 `.git/objects/pack/*.pack`，句柄驻留至 Repository drop——gateway
/// 常驻 = 用户扫描过的项目无法删除（产品原则：bot 不得在用户文件系统上
/// 持有任何驻留锁，项目目录随时可能消失）。本地 bare 仓库 open 毫秒级，
/// checkpoint 每 turn 一次，开销可忽略。
///
/// `op_lock` 保留旧 `Mutex<Repository>` 的操作串行语义（并发 open 会撞
/// git lock 文件 / rename 窗口）。**契约：一切影子库 git 操作（begin 的
/// turn 树写入 / restore_code / current_tree_hex / 冲突预检全树补充 /
/// 交付族 / restore_to_tree / read_file_from_tree / 冲突扫描 / gc 重建
/// 全程）必须先持 op_lock 再 `open()`**——旧形态 `Mutex<Repository>` 结构
/// 性串行化全部操作，非驻留化重构只给部分调用点补锁 = 串行语义静默丢失
/// （BUG-20261119-205：四处漏接致并发会话 index.lock 竞态 / begin×restore
/// 撕裂树 / gc 走查段与并发对象写竞态）。
/// 锁纪律：op_lock 与 inner 锁绝不互相
/// 嵌套持有（先 git 操作、放锁、再 inner，反之亦然），杜绝双锁排序死锁。
#[cfg(feature = "checkpoint-git")]
struct GitBackend {
    shadow: PathBuf,
    root: PathBuf,
    op_lock: Mutex<()>,
}

#[cfg(feature = "checkpoint-git")]
impl GitBackend {
    /// 临时打开影子库（每操作一次；drop 即释放全部 mmap 句柄）。
    fn open(&self) -> Result<git2::Repository, String> {
        CheckpointStore::open_shadow(&self.shadow, &self.root)
    }
}

/// 主仓 index 中的一条 gitlink（mode 160000）。`path` 保留 Git index
/// 原始 forward-slash 字节用于回写；`match_path` 只供 add_all 回调判断
/// 子模块边界。`oid` 优先取已初始化子模块当前 HEAD，无法读取时回落父仓
/// index OID（未初始化子模块的标准形态）。
#[cfg(feature = "checkpoint-git")]
struct GitlinkEntry {
    path: Vec<u8>,
    match_path: String,
    oid: git2::Oid,
}

/// checkpoint-git 关：git2（libgit2 ~1.5MB）不编译。空形态**刻意保留**
/// `git: OnceLock<Option<GitBackend>>` 槽形与全部 `git_backend()` 读点的
/// 编译面；`try_git_backend` 恒 None → JSON 快照回落自然接管，行为与
/// 「无.git」完全一致（逐 turn JSON 文件、rewind/undo 照常）。
#[cfg(not(feature = "checkpoint-git"))]
struct GitBackend {}

/// Holds a session's checkpoints in memory and, when `dir` is set, persists one
/// JSON file per turn under it. All methods are safe for concurrent use.
pub struct CheckpointStore {
    dir: Option<PathBuf>,
    root: PathBuf,
    /// 影子库位置（懒探测输入；构造期只存路径零 fs 副作用）。
    shadow: PathBuf,
    /// 扩展根集合（统一围栏批次 3）：装配时经 [`Self::set_extra_roots`] 注入
    /// ——**只收用户工作根**（注册表 extra_dirs ∪ 知识库配对双根；装配规则
    /// 单一真相源 `agent_factory::shared::checkpoint_extra_roots`），Bot 域
    /// 内部放行根（agent_home / `<ws>/agents/`）绝不进快照。运行中改根需
    /// loop 重启生效（与 boundary 语义一致）。空 = 多根面整体静默（旧行
    /// 为逐字节不变）。
    extra_roots: parking_lot::RwLock<Vec<PathBuf>>,
    /// git 后端**懒探测槽**（2026-11-30 项目 home 惰性物化）：构造期不再
    /// 探测 `.git`/init 影子库——首次经 [`Self::git_backend`] 访问才执行
    /// （OnceLock 全局恰一次；`None` = 已探测且无后端，JSON 回落不重试）。
    /// 动机：项目 loop 装配发生在 boot/projects.create——构造期探测会把
    /// `checkpoints/repo.git` 在零会话时提前落盘（「项目有会话之后才有
    /// 资产」纪律；项目目录带 .git 时 init_shadow 是真实写副作用）。
    git: std::sync::OnceLock<Option<GitBackend>>,
    inner: Mutex<Inner>,
    /// gc 钩子（config 开关 + undo/redo 栈下界查询闭包）。None = 未装
    /// 配（gc 全路径零触碰）；`cfg.enabled=false` 同样零触碰。默认关。
    gc_hooks: Mutex<Option<crate::checkpoint::gc::GcHooks>>,
    /// gc 运行期门闸（BUG-20261207-028）：per-sweep 活值否决闭包，None =
    /// 无门闸（旧行为）。集群成员资格可运行期变更（托盘/仪表盘启停先写
    /// config 再起停），boot 期「不装配」快照会漂移——装配点在
    /// standalone 形态注入门闸（现读 config cluster.enabled）兜住运行期
    /// 入队方向（BUG-95 双写入者竞态复活面）。
    gc_gate: Mutex<Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>>,
    /// gc 互斥（truncate 触发与周期拍并发时后到者诚实跳过）。
    gc_running: std::sync::atomic::AtomicBool,
}

/// scope 判定单一权威定义——条目会话归属是否属于「其他会话」。
/// `rewind_session = None`（不收窄）恒 false；条目归属 None（旧条目/测试直
/// 构造，不可归属）恒 false——不可归属不惩罚，按同会话处理，单会话与存量
/// 数据行为逐字节不变。
fn is_other_session(entry_session: &Option<String>, rewind_session: Option<&str>) -> bool {
    match rewind_session {
        None => false,
        Some(rs) => entry_session.as_deref().is_some_and(|s| s != rs),
    }
}

/// 落盘 turn-N.json 是否属于其他会话（scoped 截断的磁盘镜像判定，
/// 与内存 retain 同源语义）。解析失败 = 不可归属 = false（按本会话删——
/// load 本也跳过解析失败文件，留着无法归属的壳没有消费面）。
fn persisted_checkpoint_belongs_to_other_session(
    path: &std::path::Path,
    rewind_session: Option<&str>,
) -> bool {
    let Some(rs) = rewind_session else {
        return false;
    };
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice::<Checkpoint>(&bytes)
            .ok()
            .is_some_and(|c| c.session.as_deref().is_some_and(|s| s != rs)),
        Err(_) => false,
    }
}

/// 条目 begin 时刻解析（RFC3339，时区感知）。None = 解析失败（坏数据），
/// 时序闸对该条目降级放行——不可解析不惩罚（与 `is_other_session` 的
/// 「不可归属不惩罚」同纪律）。
///
/// BUG-20261124-001：turn 序号是 loop 内存计数（`turn_counter`，重启归零），
/// 而索引持久化跨 loop 世代存活——撞号世代之间 turn 序不可比，begin 时刻
/// 才是跨世代的唯一时序真相源。
fn checkpoint_begin_time(c: &Checkpoint) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(&c.time).ok()
}

/// 回退锚条目（scoped 消费面的单一真相源）：本会话（scope 判定同
/// [`is_other_session`]）、`turn <= from_turn` 且带影子 tree 的条目中，
/// **begin 时刻最新**的一条。树面消费方（restore 目标树 / conflict 预检
/// target_meta / git 补充的 diff 基准）全部从这里取树，口径单一。
///
/// 为什么按时刻不按 turn 序：turn 序撞号（见 [`checkpoint_begin_time`]）
/// 时按 turn 序 `next_back` 会撞进上一个 loop 世代的旧树——把回退目标
/// 选成别的世代的状态（BUG-20261124-002 的危险面）。begin 时刻最新 =
/// 本次回退真锚。
///
/// None = 无同会话带 tree 条目（纯 JSON 形态 / 树全写失败）——时序闸
/// 无从建立，消费方降级为仅会话归属过滤（不惩罚）。
fn rewind_anchor_entry(
    all: &[&Checkpoint],
    from_turn: usize,
    rewind_session: Option<&str>,
) -> Option<Checkpoint> {
    all.iter()
        .filter(|c| c.turn <= from_turn && !is_other_session(&c.session, rewind_session))
        .filter(|c| c.tree.is_some())
        .max_by_key(|c| checkpoint_begin_time(c))
        .map(|c| (*c).clone())
}

impl CheckpointStore {
    /// 索引内最高 turn（None = 索引空，含内存与盘上载入的存量条目）。
    ///
    /// loop 侧 turn 计数器自举用（`AgentLoop::set_checkpoint_store`）：
    /// turn 序号是 loop 内存计数，重启归零——attach 存量索引后必须把计数
    /// 器顶到存量之上，否则本次世代新 mint 的 turn 与盘上旧条目撞号
    /// （BUG-20261124-001 根床）。
    pub fn max_turn(&self) -> Option<usize> {
        let guard = self.inner.lock();
        guard
            .done
            .iter()
            .map(|c| c.turn)
            .chain(guard.cur.values().map(|c| c.turn))
            .max()
    }

    /// Create a store for the given checkpoint dir and workspace root, loading
    /// any checkpoints already persisted under `dir`. `dir = None` disables
    /// persistence (in-memory only for the session).
    ///
    /// Backend selection：`{root}/.git` 存在且为**目录** → git 影子库；
    /// 其余（无.git /.git 文件 / 初始化失败）→ JSON 回落。探测**懒执行**
    /// （首次经 [`Self::git_backend`] 访问时一次性固定，构造期零 fs 副作用
    /// ——2026-11-30 项目 home 惰性物化）；固定后运行中新建.git 不热切换
    /// （诚实边界，见模块文档）。
    pub fn new(dir: Option<PathBuf>, root: PathBuf) -> Self {
        // 默认影子库位置：logs 家族（主 loop 布局，`{root}/logs/checkpoints.git`）。
        let shadow = nemesis_path::logs_dir_in_workspace(&root).join("checkpoints.git");
        Self::build(dir, root, shadow)
    }

    /// 项目 loop 工厂用：影子库位置显式指定。项目 root =
    /// 用户项目目录时，默认派生 `{root}/logs/checkpoints.git` 会把影子库落
    /// 进用户项目目录（禁止）；override 落主 workspace
    /// `logs/project_checkpoints/{pid}/repo.git`，项目目录零污染。其余行为
    /// 与 `new` 完全一致。
    pub fn new_with_shadow(dir: Option<PathBuf>, root: PathBuf, shadow: PathBuf) -> Self {
        Self::build(dir, root, shadow)
    }

    fn build(dir: Option<PathBuf>, root: PathBuf, shadow: PathBuf) -> Self {
        // 懒探测纪律：构造期不触碰 root/.git、不 init 影子库——首次 git
        // 访问（git_backend()）才固定后端。load() 只读（目录缺席 = 空载）。
        let store = Self {
            dir,
            root,
            shadow,
            extra_roots: parking_lot::RwLock::new(Vec::new()),
            git: std::sync::OnceLock::new(),
            inner: Mutex::new(Inner {
                done: Vec::new(),
                cur: HashMap::new(),
                seen: HashMap::new(),
                redo_seals: HashMap::new(),
            }),
            gc_hooks: Mutex::new(None),
            gc_gate: Mutex::new(None),
            gc_running: std::sync::atomic::AtomicBool::new(false),
        };
        store.load();
        store
    }

    /// git 后端懒解析（全部读点的单一访问点）。首次访问执行 `.git` 探测 +
    /// 影子库 init/open + 自愈 + alternates（[`Self::try_git_backend`]，
    /// OnceLock 保证全局恰一次）；探测失败 = JSON 回落并缓存（不重试）。
    ///
    /// 锁纪律注记：本函数自身不取 op_lock/inner——并发首访由 OnceLock
    /// 串行（赢家执行 fs 副作用，输家等结果），不与 op_lock 产生嵌套；
    /// 惰性 init 与首个影子库操作天然互斥（其他线程的影子操作也要先过
    /// 本闸拿句柄）。
    fn git_backend(&self) -> Option<&GitBackend> {
        self.git
            .get_or_init(|| Self::try_git_backend(&self.root, &self.shadow))
            .as_ref()
    }

    /// 诊断口：本 store 实际启用的后端（触发懒探测——诊断查询固定后端，
    /// 与「实际启用」语义一致）。
    pub fn backend(&self) -> CheckpointBackend {
        if self.git_backend().is_some() {
            CheckpointBackend::Git
        } else {
            CheckpointBackend::Json
        }
    }

    /// 统一围栏批次 3：注入扩展根集合（装配点构造后调用一次）。相对输入
    /// join 主根成绝对；去重保原序（同路径双注册只留一份；分隔符差异按
    /// 归一形态判重，大小写差异仅 Windows 判重——Linux 上 case 变体是
    /// 真实不同目录，键口径见 `path_key`）。空 = 多根面整体静默（旧行为
    /// 逐字节不变）。
    ///
    /// 注册闸三条丢弃规则（词法比对零 IO——根目录允许尚不存在；装配面的
    /// 根集合规则见 `agent_factory::shared::checkpoint_extra_roots`，这里是
    /// store 级防线，防装配回归把不该快照的根喂进来）：
    /// - **等于/位于主根内**（丢弃）：主 tree 已覆盖；重复快照 = 重复
    ///   存储 + 重复恢复。相对输入 join 主根后恒落主根内，同归此条（先于
    ///   自指判定——主根内的子目录含本 store 目录是常态，不算异常）。
    /// - **自指**（丢弃 + warn）：根包含本 store 自身目录（索引 JSON /
    ///   扩展根影子库落点）或主影子库。喂进去 = `add_all` 把本 store 自己
    ///   的索引与**正在写的**影子库扫进自己的 tree：逐 turn 自变永不收敛
    ///   → `extra_changed` 恒真、空 turn 也落盘、影子库无界增长（xroots
    ///   无 gc）。项目 loop 常规形态 store 落 `agent_home/checkpoints/`，
    ///   agent_home 与 `<ws>/agents/` 都命中本条。
    /// - **被已保留根包含**（丢弃）：外层根同语义全覆盖；外层根后到则
    ///   取代已保留的内层根（占其位，保序稳定、与输入顺序无关）。
    ///
    /// 外层根**包含主根**（祖先形态，如知识库 code_root 是项目目录的父
    /// 目录）合法保留：捕获时跳过主根下的路径（见 `write_extra_tree`），
    /// 主根归主 tree 独占。
    pub fn set_extra_roots(&self, roots: Vec<PathBuf>) {
        let own_dirs: Vec<PathBuf> = self
            .dir
            .iter()
            .cloned()
            .chain(std::iter::once(self.shadow.clone()))
            .collect();
        let mut out: Vec<PathBuf> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for r in roots {
            let abs = if r.is_absolute() {
                r
            } else {
                self.root.join(r)
            };
            // BUG-20261226-008：去重键与包含闸同源（path_key，折叠仅
            // Windows）——Linux 上仅大小写不同的两个根是真实不同目录，
            // 无条件折叠会在注册闸静默吞掉后到根（快照盲区）。
            let key = Self::path_key(&abs);
            if !seen.insert(key) {
                continue;
            }
            if Self::contains_path(&self.root, &abs) {
                continue;
            }
            if own_dirs.iter().any(|d| Self::contains_path(&abs, d)) {
                warn!(
                    "[checkpoint] 扩展根 {} 包含 checkpoint 存储自身（自指快照：索引/影子库被扫进自己的 tree），已剔除不进多根快照",
                    abs.display()
                );
                continue;
            }
            if out.iter().any(|kept| Self::contains_path(kept, &abs)) {
                continue;
            }
            // 外层根后到：摘掉已被它包含的内层根，占首个内层根的位。
            let mut slot = None;
            let mut idx = 0;
            while idx < out.len() {
                if Self::contains_path(&abs, &out[idx]) {
                    if slot.is_none() {
                        slot = Some(idx);
                    }
                    out.remove(idx);
                } else {
                    idx += 1;
                }
            }
            match slot {
                Some(i) => out.insert(i, abs),
                None => out.push(abs),
            }
        }
        *self.extra_roots.write() = out;
    }

    /// 已注册扩展根（绝对路径，保序）——装配面观测口（规则落点证据）。
    pub fn extra_roots(&self) -> Vec<PathBuf> {
        self.extra_roots.read().clone()
    }

    /// 路径可比键（零 IO）：[`Self::norm_path_form`] 归一 + 大小写折叠仅
    /// Windows（大小写不敏感文件系统——Linux 上仅大小写不同的两个根是真实
    /// 不同的目录，不得按包含处理）。
    fn path_key(p: &Path) -> String {
        let s = Self::norm_path_form(&p.to_string_lossy());
        if cfg!(windows) { s.to_lowercase() } else { s }
    }

    /// 键包含判定：相等，或 `inner` 位于 `outer` 之内（按路径组件——前缀后
    /// 必须跟分隔符，兄弟目录 `ab/` 不算 `a/` 的内层）。
    fn key_contains(outer: &str, inner: &str) -> bool {
        inner == outer || inner.starts_with(&format!("{outer}/"))
    }

    /// 词法包含判定（零 IO）：双方 [`Self::path_key`] 后比对。
    fn lexically_contains(outer: &Path, inner: &Path) -> bool {
        Self::key_contains(&Self::path_key(outer), &Self::path_key(inner))
    }

    /// 路径包含判定：词法先行；词法不中且双方在盘 → canonicalize 后再比
    /// 一次（8.3 短名 / 大小写 / 链接形态差异兜底，`repo_relative_path`
    /// 同款纪律；任一方不在盘 = 只认词法结论）。
    fn contains_path(outer: &Path, inner: &Path) -> bool {
        if Self::lexically_contains(outer, inner) {
            return true;
        }
        let (Ok(o), Ok(i)) = (std::fs::canonicalize(outer), std::fs::canonicalize(inner)) else {
            return false;
        };
        Self::lexically_contains(&o, &i)
    }

    /// 扩展根归一匹配键（统一围栏批次 3）：与 [`Self::path_key`] 同源
    /// （norm + 大小写折叠仅 Windows）。条目里的 `ExtraTreeSnapshot.root`
    /// 与注册表 / 目标条目的根配对同走此函数——Windows 跨会话形态漂移
    /// （大小写/分隔符）不致基线配对失败；Linux 上 case 不同 = 不同根，
    /// 不配对（BUG-20261226-008：无条件折叠会把不同根的快照错配到别的根
    /// 的影子库 = 恢复期跨根污染）。
    /// 不设 `checkpoint-git` 门：纯词法零 IO，restore 预检（无门）在裁剪
    /// 面同样调用（BUG-20261226-001：门内定义+门外调用=E0599）。
    fn extra_root_matches(a: &str, b: &str) -> bool {
        Self::path_key(Path::new(a)) == Self::path_key(Path::new(b))
    }

    /// 扩展根 → 其独立影子库路径：`{主影子库.parent()}/xroots/<sha256(归一
    /// 键) 前 8 hex>.git`（统一围栏批次 3）。hex 命名规避路径非法字符与
    /// 长度上限；归一键（与 [`Self::path_key`] 同源）保证 Windows 同根不同
    /// 形态映射同一库；Linux 上 case 不同 = 不同根 → 异库
    /// （BUG-20261226-008）。主影子库无父目录时回落主影子库自身路径旁
    /// （防御性，正常装配恒有 parent）。
    #[cfg(feature = "checkpoint-git")]
    fn xroot_shadow_path(&self, root: &Path) -> PathBuf {
        let key = Self::path_key(root);
        let mut hasher = Sha256::new();
        hasher.update(key.as_bytes());
        let digest = format!("{:x}", hasher.finalize());
        let base = self
            .shadow
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.shadow.clone());
        base.join("xroots").join(format!("{}.git", &digest[..8]))
    }

    /// 声明路径 → 扩展根影子库 repo 相对路径（预检排除集归一；统一围栏
    /// 批次 3）。`..` / 界外 / 相对输入（相对形态恒指主根，扩展根声明惯
    /// 用绝对）→ None（消费方丢弃，与 `repo_relative_path` 同语义）。词法
    /// 剥根先行，canonicalize 兜底（8.3 短名 / 大小写差异；已删文件此路
    /// 不可达——与 `repo_relative_path` 同限制）。
    #[cfg(feature = "checkpoint-git")]
    fn xroot_relative(&self, root: &Path, path: &str) -> Option<String> {
        if path.contains("..") {
            return None;
        }
        let norm = Self::norm_path_form(path);
        if !norm.is_empty() && !norm.starts_with('/') && !Self::is_windows_abs(&norm) {
            return None;
        }
        let root_norm = Self::norm_path_form(&root.to_string_lossy());
        let prefix = format!("{root_norm}/");
        if let Some(rest) = norm.strip_prefix(&prefix) {
            if rest.is_empty() {
                return None;
            }
            return Some(rest.to_string());
        }
        let file = std::fs::canonicalize(path).ok()?;
        let root_c = std::fs::canonicalize(root).ok()?;
        let rel = file.strip_prefix(&root_c).ok()?;
        if rel.as_os_str().is_empty() {
            return None;
        }
        Some(Self::norm_path_form(&rel.to_string_lossy()))
    }

    // ------------------------------------------------------------------
    // git 影子库初始化 / 打开
    // ------------------------------------------------------------------

    #[cfg(feature = "checkpoint-git")]
    fn try_git_backend(root: &Path, shadow: &Path) -> Option<GitBackend> {
        let real_git = root.join(".git");
        // 只认目录形态的.git；文件形态（linked worktree / submodule）→ JSON 回落。
        if !real_git.is_dir() {
            return None;
        }
        let result = if shadow.exists() {
            Self::open_shadow(shadow, root)
        } else {
            Self::init_shadow(shadow, root)
        };
        match result {
            // 一次性 fs 副作用（初始化/自愈/alternates）借这个临时 repo 完成，
            // 随即 drop——**不驻留**（常驻 Repository 会沿
            // alternates mmap 目标项目 pack 并持有到 drop）。后续每个操作
            // 经 GitBackend::open 临时打开。
            Ok(repo) => {
                drop(repo);
                // 启动自愈——清扫崩溃残留的
                // temp 对象 / 半成品锁文件（幂等，无残留 = 0 清扫不吭声）。
                let healed = Self::heal_shadow_repo(shadow);
                if healed > 0 {
                    warn!("[checkpoint] 影子库自愈：清扫崩溃残留文件 {healed} 个");
                }
                if let Err(e) = Self::ensure_alternates(shadow, root) {
                    warn!("[checkpoint] alternates 写失败（blob 复用降级，不影响正确性）: {e}");
                }
                Some(GitBackend {
                    shadow: shadow.to_path_buf(),
                    root: root.to_path_buf(),
                    op_lock: Mutex::new(()),
                })
            }
            Err(e) => {
                warn!("[checkpoint] git 影子库不可用，回落 JSON 快照（D4）: {e}");
                None
            }
        }
    }

    /// checkpoint-git 关：恒 None（JSON 快照回落）。
    #[cfg(not(feature = "checkpoint-git"))]
    fn try_git_backend(_root: &Path, _shadow: &Path) -> Option<GitBackend> {
        None
    }

    #[cfg(feature = "checkpoint-git")]
    fn init_shadow(shadow: &Path, root: &Path) -> Result<git2::Repository, String> {
        // 以 bare 形态初始化（gitdir = shadow），再 attach 工作区。不能用
        // no_dotgit_dir + workdir_path 直接 init——工作区里已有真实.git 时
        // libgit2 报 "cannot overwrite gitlink file"。set_workdir 第二参
        // false = 不往工作区写.git gitlink（绝不碰用户真实.git）。
        let mut opts = git2::RepositoryInitOptions::new();
        opts.bare(true).mkpath(true);
        let mut repo = git2::Repository::init_opts(shadow, &opts).map_err(|e| e.to_string())?;
        repo.set_workdir(root, false).map_err(|e| e.to_string())?;
        Self::ensure_workdir(&mut repo, root)?;
        Ok(repo)
    }

    #[cfg(feature = "checkpoint-git")]
    fn open_shadow(shadow: &Path, root: &Path) -> Result<git2::Repository, String> {
        let mut repo = git2::Repository::open_ext(
            shadow,
            git2::RepositoryOpenFlags::NO_SEARCH,
            Vec::<&std::ffi::OsStr>::new(),
        )
        .map_err(|e| e.to_string())?;
        // 双保险：config 里的 core.worktree 可能漂（目录搬移），打开时钉回。
        Self::ensure_workdir(&mut repo, root)?;
        Ok(repo)
    }

    /// 确保 repo 的 workdir 解析到工作区（init 的 workdir_path / 老库的
    /// config 都只是尽力而为，这里统一钉死）。git2 0.22 起 `set_workdir`
    /// 需 `&mut self`（BUG-20261230-023），故按可变借用收 repo。
    #[cfg(feature = "checkpoint-git")]
    fn ensure_workdir(repo: &mut git2::Repository, root: &Path) -> Result<(), String> {
        let ok = repo.workdir().is_some_and(|w| w.starts_with(root));
        if !ok {
            repo.set_workdir(root, false).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// `objects/info/alternates` 指向真实仓库 objects → 已提交 blob 零拷贝
    /// 复用。幂等：内容一致不重写。
    #[cfg(feature = "checkpoint-git")]
    fn ensure_alternates(shadow: &Path, root: &Path) -> std::io::Result<()> {
        let info_dir = shadow.join("objects").join("info");
        let file = info_dir.join("alternates");
        // BUG-20261224-013 同族：分隔符折叠仅 Windows（git alternates 语法
        // 要正斜杠）；POSIX 折叠会把字面 `\` 目录名指错位。
        #[cfg(windows)]
        let want = root
            .join(".git")
            .join("objects")
            .to_string_lossy()
            .replace('\\', "/");
        #[cfg(not(windows))]
        let want = root
            .join(".git")
            .join("objects")
            .to_string_lossy()
            .to_string();
        if std::fs::read_to_string(&file).is_ok_and(|c| c.lines().any(|l| l.trim() == want)) {
            return Ok(());
        }
        std::fs::create_dir_all(&info_dir)?;
        std::fs::write(&file, format!("{want}\n"))
    }

    /// 影子库自愈——清扫上次进程崩溃残留的
    /// temp 对象 / 半成品锁文件（git 对象写入走 tmp→rename 原子替换，残留
    /// 形态 = `tmp_obj_*` / `tmp_pack_*` / 各类 `*.lock`）。幂等：重复启动
    /// 或无残留都安全（返回清扫条数）。只删已知安全形态，绝不触碰
    /// refs / objects 本体 / packed-refs / alternates。
    #[cfg(feature = "checkpoint-git")]
    pub fn heal_shadow_repo(shadow: &Path) -> usize {
        let mut removed = 0usize;
        let mut stack = vec![shadow.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for ent in entries.flatten() {
                let p = ent.path();
                // 链接条目不入栈（BUG-20261110-059 同族）：Path::is_dir()
                // 跟随链接，影子库内链接环下 stack 无限增长死循环。
                if ent.file_type().map(|t| t.is_symlink()).unwrap_or(true) {
                    continue;
                }
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                let name = ent.file_name().to_string_lossy().to_string();
                let stale = name.starts_with("tmp_obj_")
                    || name.starts_with("tmp_pack_")
                    || name.ends_with(".lock");
                // 同族：stale 残留（尤其.lock）清不掉会让
                // git 操作持续报锁——同样走韧性重试，瞬时句柄不致自愈失效
                //（装配期一次性清扫，重试窗口无碍）。
                if stale && nemesis_utils::fsutil::remove_file_retry(&p).is_ok() {
                    removed += 1;
                }
            }
        }
        removed
    }

    // ------------------------------------------------------------------
    // git 操作（全部短锁：拿 repo 锁做完即放，绝不嵌套 inner 锁）
    // ------------------------------------------------------------------

    #[cfg(feature = "checkpoint-git")]
    fn normalized_git_path(path: &Path) -> String {
        // BUG-20261224-013 同族：git 索引/tree 路径身份对齐——折叠仅
        // Windows（工作区扫描产出 `\` 而 git 面要 `/`）；POSIX 上 `\` 是
        // 字面文件名字符，git 索引逐字存储，折叠会写错 tree 路径（还原
        // 找不到原文件）。
        #[cfg(windows)]
        let s = path.to_string_lossy().replace('\\', "/");
        #[cfg(not(windows))]
        let s = path.to_string_lossy().to_string();
        s.trim_end_matches('/').to_string()
    }

    #[cfg(feature = "checkpoint-git")]
    fn collect_gitlinks(repo: &git2::Repository) -> Vec<GitlinkEntry> {
        let Some(root) = repo.workdir() else {
            warn!("[checkpoint] 影子库未挂载工作区，跳过主仓 gitlink 扫描");
            return Vec::new();
        };
        let real_repo = match git2::Repository::open(root) {
            Ok(repo) => repo,
            Err(e) => {
                // 存量兼容：只存在 `.git` 目录的轻量夹具/半初始化工作区
                // 过去仍可由影子库独立快照普通文件。gitlink 是增强元数据，
                // 真实主仓不可读时不能反向拖垮基础 checkpoint。
                warn!("[checkpoint] 真实主仓不可读，跳过 gitlink 扫描: {e}");
                return Vec::new();
            }
        };
        let real_index = match real_repo.index() {
            Ok(index) => index,
            Err(e) => {
                warn!("[checkpoint] 真实主仓 index 不可读，跳过 gitlink 扫描: {e}");
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for entry in real_index.iter().filter(|entry| entry.mode == 0o160000) {
            // BUG-20261224-013 同族：POSIX 逐字保留（与 normalized_git_path
            // 配对——candidate/match 两侧归一必须同平台同语义）。
            #[cfg(windows)]
            let match_path = String::from_utf8_lossy(&entry.path).replace('\\', "/");
            #[cfg(not(windows))]
            let match_path = String::from_utf8_lossy(&entry.path).to_string();
            let submodule_path = root.join(Path::new(&match_path));
            let oid = git2::Repository::open(&submodule_path)
                .ok()
                .and_then(|submodule| submodule.head().ok()?.target())
                .unwrap_or(entry.id);
            out.push(GitlinkEntry {
                path: entry.path.to_vec(),
                match_path,
                oid,
            });
        }
        out
    }

    #[cfg(feature = "checkpoint-git")]
    fn is_gitlink_path(path: &Path, gitlinks: &[GitlinkEntry]) -> bool {
        let candidate = Self::normalized_git_path(path);
        gitlinks.iter().any(|gitlink| {
            candidate == gitlink.match_path
                || candidate
                    .strip_prefix(&gitlink.match_path)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    /// 工作区现状 → 影子库 tree hex。add_all 默认跳过.gitignore 命中文件；
    /// matcher 再跳过运行时属主目录（`is_workspace_ignored` 单一权威定义——
    /// logs/cluster/board/... 与 fs_watcher 同表）和真实主仓 index 声明的
    /// gitlink 边界。子模块不能递归扫成普通目录：扫描后以 mode 160000 显式
    /// 写回影子 index，记录当前 HEAD（未初始化时记录父仓 index OID）。
    ///
    /// ⚠️ libgit2 坑（实测）：**空 pathspec + 回调**组合下，
    /// `git_pathspec__match` 对空 spec 直接 `return true` 但不填
    /// `matched_pathspec`（pathspec.c:209-211）→ 回调收到 NULL → git2-rs
    /// shim `CStr::from_ptr(NULL)` 段错误（STATUS_ACCESS_VIOLATION）。必须传
    /// 非空全匹配 spec（`**` 递归匹配含子目录），不能用空数组表示「全部」。
    #[cfg(feature = "checkpoint-git")]
    fn write_current_tree(repo: &mut git2::Repository) -> Result<String, String> {
        Self::write_tree_impl(repo, false, None)
    }

    /// 扩展根现状 → 该根影子库 tree hex（统一围栏批次 3：checkpoint 多根）。
    /// 与主根同款 add_all 语义的刻意差异：不收集/重建 gitlink（extra root
    /// 无父仓 index 声明面；嵌套 `.git` 子目录以目录形态条目交回调裁决，
    /// `is_directory_form` skip = 嵌套仓整体 opaque 不进快照，形态被
    /// xroots_tests 直核影子树钉死）；`.git` 路径组件 skip 是防御性双保险
    /// （不依赖 libgit2 遍历的内置跳过行为）；不跑 is_workspace_ignored
    /// （extra root 无属主目录语义——主根的 logs/cluster 是运行时垃圾，
    /// 扩展目录里可能是用户真实内容）。
    ///
    /// `main_root` = 本 store 主根：扩展根是主根的**祖先**时（合法注册
    /// 形态，见 `set_extra_roots`）跳过主根下的路径——主根归主 tree 独占
    /// （否则同一批文件在两个对象库各存一份）。常态下 libgit2 自己也不下
    /// 钻主根（Git 后端 ⟹ 主根有 `.git/` 目录 ⟹ 嵌套仓目录形态条目，
    /// `is_directory_form` 已 skip）；本判定兜的是**已下钻**形态——扩展根
    /// 影子 index 里已有主根前缀条目时 libgit2 无视 `.git` 继续下钻
    /// （`contains_oitem` 先于 `.git` 检查，diff_generate.c:1068-1075），
    /// 那一刻起主根文件进两棵树：跨该时刻 rewind 时扩展根恢复会把主根
    /// 文件当「Added」物理删除。主根不是扩展根的内层时排除集恒空（零开销）。
    #[cfg(feature = "checkpoint-git")]
    fn write_extra_tree(repo: &mut git2::Repository, main_root: &Path) -> Result<String, String> {
        Self::write_tree_impl(repo, true, Some(main_root))
    }

    /// 祖先形态扩展根的主根排除键（统一围栏批次 3）：每次 tree 写入解析
    /// 一次，回调内只做字符串比对。两侧键优先对齐到同一形态——词法已对齐
    /// （常态）零 IO；形态漂移（8.3 短名 / 大小写 / 链接）时双方
    /// canonicalize。`None` = 无需排除（主根不是扩展根的内层，或主根形态
    /// 自身）。
    #[cfg(feature = "checkpoint-git")]
    fn main_root_exclusion(
        workdir: Option<&Path>,
        main_root: Option<&Path>,
    ) -> Option<MainRootExclusion> {
        let workdir = workdir?;
        let main_root = main_root?;
        let (workdir_key, main_key) = if Self::lexically_contains(workdir, main_root) {
            (Self::path_key(workdir), Self::path_key(main_root))
        } else {
            let (Ok(w), Ok(m)) = (
                std::fs::canonicalize(workdir),
                std::fs::canonicalize(main_root),
            ) else {
                return None;
            };
            if !Self::lexically_contains(&w, &m) {
                return None;
            }
            (Self::path_key(&w), Self::path_key(&m))
        };
        Some(MainRootExclusion {
            workdir: workdir_key,
            main: main_key,
        })
    }

    /// 路径是否含 `.git` 组件（嵌套 git 仓边界——两形态回调都挂，防御性
    /// 显式钉住语义）。
    #[cfg(feature = "checkpoint-git")]
    fn has_dotgit_component(path: &Path) -> bool {
        path.components().any(|c| c.as_os_str() == ".git")
    }

    /// 目录形态条目（尾斜杠，如 `nested/`）——未声明嵌套 git 仓的 add_all
    /// 裁决面。机制（libgit2 1.9.7 `diff_generate.c::
    /// handle_unmatched_new_item` 源码 + 探针实测双重核实）：add_all 走
    /// index→workdir diff；未跟踪目录**含 `.git` 且影子 index 无该前缀
    /// 条目**时不下钻，以目录本身为一条未跟踪 delta 交回调裁决（不是产
    /// gitlink）；放行（返回 0）= `add_bypath("nested/")` 撞 index 路径
    /// 校验（`invalid path: 'nested/'; class=Index (10)`），add_all 整体
    /// 失败——该根/该 turn 捕获被打挂。主根未声明嵌套仓走同一条 add_all
    /// 路径（delta 生成与回调内容无关），同族坑一并修。skip = 嵌套仓整体
    /// opaque：内容不进快照、rewind 不触碰（与主根已声明子模块的 gitlink
    /// opaque 纪律同向）。空目录到不了回调（diff 生成阶段下钻无未忽略
    /// 文件即弹记录，git 本就不跟踪空目录）。
    #[cfg(feature = "checkpoint-git")]
    fn is_directory_form(path: &Path) -> bool {
        path.to_string_lossy().ends_with('/')
    }

    /// Windows 保留名路径（`nul`/`con`/`com1`/尾点等，libgit2 1.9.7
    /// index 路径校验拒收面）——add_all 裁决面第三形态坑（第一形态
    /// `nested/` 目录见 `is_directory_form` 坑注）。跳过 = 未纳管文件：
    /// 不进快照、rewind 不触碰（checkout 恢复同样会被拒收）；**绝不
    /// 改名/删用户文件**。谓词单一真相源 `nemesis_path::
    /// is_windows_reserved_path`；此处只管限频 warn（每路径进程生命
    /// 周期一次——跨 turn 快照每轮都会走到，不限频会每 turn 刷屏）。
    #[cfg(feature = "checkpoint-git")]
    fn is_windows_reserved_skip(path: &Path) -> bool {
        if !nemesis_path::is_windows_reserved_path(path) {
            return false;
        }
        use std::collections::HashSet;
        use std::sync::{Mutex, OnceLock};
        static WARNED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
        let mut set = WARNED
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if set.insert(path.to_string_lossy().into_owned()) {
            warn!(
                "[checkpoint] 跳过 Windows 保留名路径（不进快照、本文件不可回滚；\
                 改名或删除该文件后恢复纳管）: {}",
                path.display()
            );
        }
        true
    }

    /// add_all → write_tree 共享实现（主根 / 扩展根两形态；libgit2 坑注
    /// 单一真相源见 `write_current_tree` 文档）。
    #[cfg(feature = "checkpoint-git")]
    fn write_tree_impl(
        repo: &mut git2::Repository,
        extra_mode: bool,
        main_root: Option<&Path>,
    ) -> Result<String, String> {
        let gitlinks = if extra_mode {
            Vec::new()
        } else {
            Self::collect_gitlinks(repo)
        };
        let mut index = repo.index().map_err(|e| e.to_string())?;

        // 影子 index 跨 turn 复用；先清掉旧 gitlink，防真实主仓移除子模块后
        // 幽灵 160000 条目永久残留。当前 gitlink 会在 add_all 后统一重建。
        // （extra_mode 无 gitlink 面，整体跳过。）
        let stale_gitlinks = if extra_mode {
            Vec::new()
        } else {
            index
                .iter()
                .filter(|entry| entry.mode == 0o160000)
                .map(|entry| entry.path.to_vec())
                .collect::<Vec<_>>()
        };
        for path in stale_gitlinks {
            let rel = String::from_utf8_lossy(&path);
            index
                .remove_path(Path::new(rel.as_ref()))
                .map_err(|e| format!("清理影子 gitlink {rel} 失败: {e}"))?;
        }

        // 祖先形态扩展根：主根下路径跳过（键已预解析，回调内零 IO）。
        let main_excl = Self::main_root_exclusion(repo.workdir(), main_root);
        // 忽略表分模式（2026-12-25 提交前复审拍板）：主根套 workspace 全表
        // （主 workspace 系统目录语境）；扩展根套精简表
        // `is_universal_ignored`——全表的 images/bin/logs/config 等语境
        // 条目对用户挂载目录可能是内容（静默忽略 = rewind 盲区），精简表
        // 只收通用构建产物，防无 `.gitignore` 大目录的全量哈希。词表单一
        // 真相源在 nemesis-path（UNIVERSAL_IGNORED_DIRS ⊆ 全表，测试钉死）。
        let ignored = |p: &Path| {
            if extra_mode {
                nemesis_path::is_universal_ignored(p)
            } else {
                nemesis_path::is_workspace_ignored(p)
            }
        };
        index
            .add_all(
                ["**"], // 见上方坑注：空 pathspec + 回调 = libgit2 空指针崩
                git2::IndexAddOption::DEFAULT,
                Some(&mut |path: &Path, _spec: &[u8]| {
                    if Self::has_dotgit_component(path)
                        || Self::is_directory_form(path)
                        || Self::is_windows_reserved_skip(path)
                        || ignored(path)
                        || Self::is_gitlink_path(path, &gitlinks)
                        || main_excl.as_ref().is_some_and(|x| x.under(path))
                    {
                        1 // skip
                    } else {
                        0 // add
                    }
                }),
            )
            .map_err(|e| e.to_string())?;

        for gitlink in gitlinks {
            index
                .add(&git2::IndexEntry {
                    ctime: git2::IndexTime::new(0, 0),
                    mtime: git2::IndexTime::new(0, 0),
                    dev: 0,
                    ino: 0,
                    mode: 0o160000,
                    uid: 0,
                    gid: 0,
                    file_size: 0,
                    id: gitlink.oid,
                    flags: 0,
                    flags_extended: 0,
                    path: gitlink.path,
                })
                .map_err(|e| format!("写入影子 gitlink {} 失败: {e}", gitlink.match_path))?;
        }

        // 先 write（index 落盘 = stat 缓存跨 turn 复用，重复 add_all 只重哈
        // 希 stat 变化的文件），再 write_tree。
        index.write().map_err(|e| e.to_string())?;
        Ok(index.write_tree().map_err(|e| e.to_string())?.to_string())
    }

    /// restore（git 模式）核心：diff target..current 分类出要恢复/要删除的
    /// 路径集，然后 checkout_tree（按路径）+ 逐文件删除。：整体性失败
    /// （tree 写入/解析/diff）与逐文件失败都进 `failures`（整体失败以
    /// path=`"*"` 承载），不再静默返空。
    #[cfg(feature = "checkpoint-git")]
    fn git_restore(root: &Path, repo: &mut git2::Repository, target_hex: &str) -> RestoreReport {
        Self::git_restore_between(root, repo, target_hex, &mut |repo| {
            Self::write_current_tree(repo)
        })
    }

    /// [`Self::git_restore`] 的根参数化形态（统一围栏批次 3）：主根 /
    /// 扩展根共用同一 diff → checkout → 删除臂，现状 tree 写入由
    /// `write_cur` 注入（主根 = `write_current_tree`、扩展根 =
    /// `write_extra_tree`）。其余语义逐字节一致。
    #[cfg(feature = "checkpoint-git")]
    fn git_restore_between(
        root: &Path,
        repo: &mut git2::Repository,
        target_hex: &str,
        write_cur: &mut dyn FnMut(&mut git2::Repository) -> Result<String, String>,
    ) -> RestoreReport {
        let mut report = RestoreReport::default();
        // 现状 tree（同样跳过运行时属主目录）。先做可变操作（index 写入），
        // 再拿 immutable 的 Tree 句柄——git2 的 Tree 借用 repo，顺序不能反。
        let cur_hex = match (write_cur)(repo) {
            Ok(h) => h,
            Err(e) => {
                warn!("[checkpoint] 现状 tree 写入失败，放弃 git restore: {e}");
                report
                    .failures
                    .push(("*".into(), format!("现状 tree 写入失败: {e}")));
                return report;
            }
        };
        let target_oid = match git2::Oid::from_str(target_hex) {
            Ok(o) => o,
            Err(e) => {
                warn!("[checkpoint] tree oid 解析失败 {target_hex}: {e}");
                report
                    .failures
                    .push(("*".into(), format!("tree oid 解析失败: {e}")));
                return report;
            }
        };
        let target_tree = match repo.find_tree(target_oid) {
            Ok(t) => t,
            Err(e) => {
                // 影子库对象缺失（如真实仓库 gc 掉了 alternates 引用的对象）。
                warn!("[checkpoint] 影子 tree 不可达 {target_hex}: {e}");
                report
                    .failures
                    .push(("*".into(), format!("影子 tree 不可达: {e}")));
                return report;
            }
        };
        let cur_oid = match git2::Oid::from_str(&cur_hex) {
            Ok(o) => o,
            Err(e) => {
                report
                    .failures
                    .push(("*".into(), format!("现状 oid 解析失败: {e}")));
                return report;
            }
        };
        let cur_tree = match repo.find_tree(cur_oid) {
            Ok(t) => t,
            Err(e) => {
                report
                    .failures
                    .push(("*".into(), format!("现状 tree 不可达: {e}")));
                return report;
            }
        };

        let diff = match repo.diff_tree_to_tree(Some(&target_tree), Some(&cur_tree), None) {
            Ok(d) => d,
            Err(e) => {
                warn!("[checkpoint] tree diff 失败: {e}");
                report
                    .failures
                    .push(("*".into(), format!("tree diff 失败: {e}")));
                return report;
            }
        };

        // Added（现状有、目标无）→ 删除；Deleted/Modified/Typechange → 恢复。
        // gitlink（FileMode::Commit）是 opaque 子模块边界：父仓 checkpoint 只
        // 记录 OID，不具备安全修改真实子模块 HEAD / 初始化状态的能力。不得
        // 把它当普通文件 checkout，也不得对已初始化子模块目录调用文件删除；
        // 有差异时诚实列失败，普通父仓文件仍继续恢复。
        let mut to_checkout: Vec<String> = Vec::new();
        let mut to_remove: Vec<String> = Vec::new();
        for delta in diff.deltas() {
            let old_gitlink = delta.old_file().mode() == git2::FileMode::Commit;
            let new_gitlink = delta.new_file().mode() == git2::FileMode::Commit;
            if old_gitlink || new_gitlink {
                let path = delta
                    .new_file()
                    .path()
                    .or_else(|| delta.old_file().path())
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|| "<unknown-gitlink>".to_string());
                report.failures.push((
                    path,
                    "子模块 gitlink 状态未自动恢复（父仓 checkpoint 只记录 commit OID）"
                        .to_string(),
                ));
                continue;
            }
            match delta.status() {
                git2::Delta::Added => {
                    if let Some(p) = delta.new_file().path() {
                        to_remove.push(p.to_string_lossy().to_string());
                    }
                }
                git2::Delta::Deleted => {
                    if let Some(p) = delta.old_file().path() {
                        to_checkout.push(p.to_string_lossy().to_string());
                    }
                }
                git2::Delta::Modified | git2::Delta::Typechange | git2::Delta::Conflicted => {
                    if let Some(p) = delta.new_file().path() {
                        to_checkout.push(p.to_string_lossy().to_string());
                    }
                }
                _ => {}
            }
        }

        // checkout_tree 一次调用带全部路径（force 覆写本地改动=restore 的本
        // 意；update_index(false) 不动影子 index——下次 add_all 靠 stat 失配
        // 重哈希，正确性不受影响）。：checkout 失败 = 全部待恢复路径记
        // failures（一次调用整体失败，无部分成功可言）。
        if !to_checkout.is_empty() {
            let mut cb = git2::build::CheckoutBuilder::new();
            cb.force().update_index(false);
            // git2 0.22 起 path() 返回 Result（路径含 NUL 即错）。delta 路径
            // 取自 tree 对象，正常不可达；万一出错：剔除该路径并记失败
            //（剔空则整批不 checkout——空 pathspec = 整树 checkout，越权）。
            let mut bad_paths = Vec::new();
            to_checkout.retain(|p| match cb.path(p.as_str()) {
                Ok(_) => true,
                Err(e) => {
                    bad_paths.push((p.clone(), format!("checkout path 选项无效: {e}")));
                    false
                }
            });
            report.failures.extend(bad_paths);
            if to_checkout.is_empty() {
                return report;
            }
            match repo.checkout_tree(target_tree.as_object(), Some(&mut cb)) {
                Ok(()) => report.written = to_checkout,
                Err(e) => {
                    warn!("[checkpoint] checkout_tree 失败（工作区保持现状）: {e}");
                    report.failures.extend(
                        to_checkout
                            .into_iter()
                            .map(|p| (p, format!("checkout 失败: {e}"))),
                    );
                }
            }
        }

        // 删除多余文件（target 没有而现状有的——含 shell 产物）。经 safe_path
        // 语义防逃逸（git 相对路径理论上不含..，防御性保留）。：删除失败
        // 进 failures（NotFound = 快照语义已达成，不计失败）。
        for rel in to_remove {
            if rel.split(['/', '\\']).any(|seg| seg == "..") {
                continue;
            }
            let abs = root.join(&rel);
            // 裸 remove_file 换 fsutil 韧性包装
            //（Windows AV/索引器瞬时句柄是常态不是异常）。NotFound 语义保留：
            // retry 包装对 NotFound 返 Ok，先探存在性把「快照本就记录不存在
            // = 恢复语义已达成」与「真删了」分开（deleted 只计后者）。
            let existed = abs.exists();
            match nemesis_utils::fsutil::remove_file_retry(&abs) {
                Ok(()) if existed => report.deleted.push(rel),
                Ok(()) => {}
                Err(e) => {
                    warn!("[checkpoint] 删除 {rel} 失败: {e}");
                    report.failures.push((rel, format!("删除失败: {e}")));
                }
            }
        }
        report
    }

    // ------------------------------------------------------------------
    // 扩展根捕获 / 恢复（统一围栏批次 3：checkpoint 多根）
    // ------------------------------------------------------------------

    /// begin 时刻逐扩展根捕获 tree 快照（统一围栏批次 3）。调用方必须已
    /// 持主 op_lock（xroots 全部 git 操作复用主 op_lock——parking_lot 非重
    /// 入，本函数绝不自取）。单根失败 = warn + degraded 报告 + 该根缺失，
    /// 不牵连其余根（同主 tree 失败形态）。主 tree 写入失败时扩展根捕获
    /// 照常进行（两根面互不牵连；主 tree None 的条目不参与树恢复目标
    /// 选择，其 extras 仅作该根基线镜像）。`_gb` 仅为锁契约形状：调用方
    /// 必须已持 `gb.op_lock`（本函数不自取、也不使用句柄本身）。
    #[cfg(feature = "checkpoint-git")]
    fn capture_extra_trees(&self, _gb: &GitBackend) -> Vec<ExtraTreeSnapshot> {
        let roots = self.extra_roots.read().clone();
        let mut out = Vec::new();
        for root in roots {
            let shadow = self.xroot_shadow_path(&root);
            match Self::capture_one_extra_tree(&root, &shadow, &self.root) {
                Ok(tree) => out.push(ExtraTreeSnapshot {
                    root: root.to_string_lossy().to_string(),
                    tree,
                }),
                Err(e) => {
                    warn!(
                        "[checkpoint] 扩展根 {} tree 写入失败（该根本 turn 不可回滚）: {e}",
                        root.display()
                    );
                    nemesis_utils::degraded::report(
                        "checkpoint_xroot_tree",
                        format!(
                            "扩展根 {} tree 写入失败（该根本 turn 不可回滚）: {e}",
                            root.display()
                        ),
                    );
                }
            }
        }
        out
    }

    /// 单个扩展根的影子库 open-or-init + `write_extra_tree`（`main_root` =
    /// 主根，祖先形态扩展根跳过主根下路径）。影子库 open 失败先自愈一次
    /// 再重试（崩溃残留 lock 文件兜底；主库同款自愈在启动期，xroots 库
    /// 按需触发）。不写 alternates（extra root 无真实主仓对象可复用）。
    #[cfg(feature = "checkpoint-git")]
    fn capture_one_extra_tree(
        root: &Path,
        shadow: &Path,
        main_root: &Path,
    ) -> Result<String, String> {
        if !root.is_dir() {
            return Err(format!("扩展根目录不存在: {}", root.display()));
        }
        let mut repo = if shadow.exists() {
            Self::open_shadow(shadow, root).or_else(|_| {
                Self::heal_shadow_repo(shadow);
                Self::open_shadow(shadow, root)
            })
        } else {
            Self::init_shadow(shadow, root)
        }?;
        Self::write_extra_tree(&mut repo, main_root)
    }

    /// 单个扩展根的树恢复（统一围栏批次 3）。调用方必须已持主 op_lock
    /// （xroots 复用主 op_lock——parking_lot 非重入，本函数绝不自取）。
    /// 根目录已消失 / 影子库缺失或不可用 → Err（调用方记 failures，诚实
    /// 不静默）；恢复本身走与主根同款的 `git_restore_between`（write_cur
    /// = `write_extra_tree`）。
    #[cfg(feature = "checkpoint-git")]
    fn restore_one_extra_tree(
        store: &CheckpointStore,
        root_str: &str,
        target_hex: &str,
    ) -> Result<RestoreReport, String> {
        let root = PathBuf::from(root_str);
        if !root.is_dir() {
            return Err("扩展根目录已不存在，跳过该根恢复".to_string());
        }
        let shadow = store.xroot_shadow_path(&root);
        if !shadow.exists() {
            return Err("扩展根影子库不存在（快照捕获后从未成形），跳过该根恢复".to_string());
        }
        let mut repo = Self::open_shadow(&shadow, &root)
            .or_else(|_| {
                Self::heal_shadow_repo(&shadow);
                Self::open_shadow(&shadow, &root)
            })
            .map_err(|e| format!("扩展根影子库不可用: {e}"))?;
        Ok(Self::git_restore_between(
            &root,
            &mut repo,
            target_hex,
            &mut |repo| Self::write_extra_tree(repo, &store.root),
        ))
    }

    // ------------------------------------------------------------------
    // 交付分支捕获 / patch 重算 / 列举（git 形态专用）
    // 随 checkpoint-git 门整族裁剪——全族直接摸 git2（与上方 try_git_backend
    // 等逐函数门同纪律；漏门 = minimal-iot/desktop 形态）。
    // ------------------------------------------------------------------

    /// 交付分支名校验：`[A-Za-z0-9._/-]`、无 `..`、无前导 `-`、≤80 字符。
    // 纯字符串校验不依赖 git2，但唯一消费方是 git 形态——随门
    // 一起 cfg（避免 checkpoint-git 关时 dead_code 警告）。
    #[cfg(feature = "checkpoint-git")]
    fn validate_branch_name(branch: &str) -> Result<(), String> {
        if branch.is_empty() {
            return Err("交付分支名为空".to_string());
        }
        if branch.len() > 80 {
            return Err(format!(
                "交付分支名过长（{} 字符 > 80）：{branch}",
                branch.len()
            ));
        }
        if branch.starts_with('-') || branch.contains("..") {
            return Err(format!("交付分支名含危险前缀/段（- 或 ..）：{branch}"));
        }
        if !branch
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'))
        {
            return Err(format!(
                "交付分支名含非法字符（只允许 A-Za-z0-9._/-）：{branch}"
            ));
        }
        Ok(())
    }

    #[cfg(feature = "checkpoint-git")]
    fn empty_tree_hex(repo: &git2::Repository) -> Result<String, String> {
        let tb = repo
            .treebuilder(None)
            .map_err(|e| format!("影子库空树构造失败: {e}"))?;
        Ok(tb
            .write()
            .map_err(|e| format!("影子库空树写入失败: {e}"))?
            .to_string())
    }

    /// `(base_tree, tree)` → unified diff + 统计（capture 与 patch 重算
    /// 共用）。base None = canonical 空树（全部文件计新增）。
    #[cfg(feature = "checkpoint-git")]
    fn diff_patch(
        repo: &git2::Repository,
        base_hex: &str,
        tree_hex: &str,
    ) -> Result<(String, usize, usize, usize, bool), String> {
        let base_oid =
            git2::Oid::from_str(base_hex).map_err(|e| format!("base tree hex 解析失败: {e}"))?;
        let tree_oid =
            git2::Oid::from_str(tree_hex).map_err(|e| format!("tree hex 解析失败: {e}"))?;
        let base_tree = repo
            .find_tree(base_oid)
            .map_err(|e| format!("影子 base tree 不可达 {base_hex}: {e}"))?;
        let tree = repo
            .find_tree(tree_oid)
            .map_err(|e| format!("影子 tree 不可达 {tree_hex}: {e}"))?;
        let diff = repo
            .diff_tree_to_tree(Some(&base_tree), Some(&tree), None)
            .map_err(|e| format!("影子 tree diff 失败: {e}"))?;
        let stats = diff
            .stats()
            .map_err(|e| format!("影子 diff 统计失败: {e}"))?;
        let mut buf = Vec::new();
        // git2 0.21 无 Diff::format——patch 输出走 print 回调。⚠ line.content()
        // **不含** +/-/空格前缀字节（context/add/del 三类须手动补 origin 字符，
        // FileHeader/HunkHeader 自带完整换行）——漏补产出的 patch 无法被
        // Diff::from_buffer 回读（"invalid patch hunk"），发布链实证。
        diff.print(git2::DiffFormat::Patch, |_delta, _hunk, line| {
            match line.origin() {
                '+' | '-' | ' ' => buf.push(line.origin() as u8),
                _ => {}
            }
            buf.extend_from_slice(line.content());
            true
        })
        .map_err(|e| format!("影子 diff 格式化失败: {e}"))?;
        let truncated = buf.len() > PATCH_MAX_BYTES;
        if truncated {
            buf.truncate(PATCH_MAX_BYTES);
        }
        let patch = String::from_utf8_lossy(&buf).into_owned();
        Ok((
            patch,
            stats.files_changed(),
            stats.insertions(),
            stats.deletions(),
            truncated,
        ))
    }

    /// 逐文件变更清单派生（typed 证据块 ②）：同一 `(base, tree)` diff 的
    /// delta 枚举——新增/修改取 `new_file` 的 blob 内容 sha256；修改/删除
    /// 附 `old_file` 摘要（删除条目 `old_sha256` 承载证据，不再整类
    /// 跳过——删除也是交付事实）。rename 在 delta 层呈 delete+add 对，
    /// typechange 按 modify 记（同路径内容形态变更）。超 [`FILES_MAX`]
    /// 截断（诚实注记位）。与 [`Self::diff_patch`] 分开各跑一次 diff
    /// （影子库 task 收口一次性成本，换来两函数单一职责）。
    #[cfg(feature = "checkpoint-git")]
    fn diff_file_entries(
        repo: &git2::Repository,
        base_hex: &str,
        tree_hex: &str,
    ) -> Result<(Vec<DeliveryFileEntry>, bool), String> {
        use git2::Delta;
        let base_oid =
            git2::Oid::from_str(base_hex).map_err(|e| format!("base tree hex 解析失败: {e}"))?;
        let tree_oid =
            git2::Oid::from_str(tree_hex).map_err(|e| format!("tree hex 解析失败: {e}"))?;
        let base_tree = repo
            .find_tree(base_oid)
            .map_err(|e| format!("影子 base tree 不可达 {base_hex}: {e}"))?;
        let tree = repo
            .find_tree(tree_oid)
            .map_err(|e| format!("影子 tree 不可达 {tree_hex}: {e}"))?;
        let diff = repo
            .diff_tree_to_tree(Some(&base_tree), Some(&tree), None)
            .map_err(|e| format!("影子 tree diff 失败: {e}"))?;
        let mut files = Vec::new();
        for delta in diff.deltas() {
            match delta.status() {
                Delta::Added | Delta::Modified | Delta::Typechange | Delta::Deleted => {}
                // Unmodified/Conflicted/Unreadable 不应出现在 tree-to-tree
                // diff；保守跳过（与旧行为一致，不造第五类）。
                _ => continue,
            }
            // gitlink OID 指向 commit 而非 blob。typed files 块当前合同是
            // “文件内容 sha256”，不能伪造 commit 摘要；跳过 gitlink 但保留
            // 同一 diff 中其他普通文件证据，避免一次子模块变化清空整份清单。
            if delta.old_file().mode() == git2::FileMode::Commit
                || delta.new_file().mode() == git2::FileMode::Commit
            {
                continue;
            }
            let new_oid = delta.new_file().id();
            let old_oid = delta.old_file().id();
            let (kind, sha256, old_sha256) = match delta.status() {
                Delta::Added => {
                    // add 无变更前；new blob 必非零。
                    let sha = Self::blob_sha256(repo, new_oid)?;
                    (DeliveryFileKind::Add, sha, String::new())
                }
                Delta::Deleted => {
                    // delete 无新内容可哈希；old blob 承载证据。
                    let old_sha = Self::blob_sha256(repo, old_oid)?;
                    (DeliveryFileKind::Delete, String::new(), old_sha)
                }
                // modify/typechange：两侧都有内容。
                _ => {
                    let sha = Self::blob_sha256(repo, new_oid)?;
                    let old_sha = Self::blob_sha256(repo, old_oid)?;
                    (DeliveryFileKind::Modify, sha, old_sha)
                }
            };
            // 路径取两侧中在场的一侧（delete 只有 old，add 只有 new）。
            // BUG-20261224-013 同族：libgit2 delta 路径 POSIX 侧已是逐字
            // 规范形（`\` 是字面文件名字符），折叠会错写交付清单路径。
            #[cfg(windows)]
            let path = delta
                .new_file()
                .path()
                .or_else(|| delta.old_file().path())
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .ok_or_else(|| format!("交付清单 delta 无路径（{kind:?}）"))?;
            #[cfg(not(windows))]
            let path = delta
                .new_file()
                .path()
                .or_else(|| delta.old_file().path())
                .map(|p| p.to_string_lossy().to_string())
                .ok_or_else(|| format!("交付清单 delta 无路径（{kind:?}）"))?;
            files.push(DeliveryFileEntry {
                path,
                kind,
                sha256,
                old_sha256,
            });
        }
        let truncated = files.len() > FILES_MAX;
        if truncated {
            files.truncate(FILES_MAX);
        }
        Ok((files, truncated))
    }

    /// blob 内容 sha256 hex（交付清单摘要单一来源；oid 零值调用方错误）。
    #[cfg(feature = "checkpoint-git")]
    fn blob_sha256(repo: &git2::Repository, oid: git2::Oid) -> Result<String, String> {
        let blob = repo
            .find_blob(oid)
            .map_err(|e| format!("交付清单 blob 不可达 {oid}: {e}"))?;
        let mut hasher = Sha256::new();
        hasher.update(blob.content());
        Ok(format!("{:x}", hasher.finalize()))
    }

    /// 把当前工作区捕获为**可审交付分支**（git 形态专用）。
    ///
    /// - `base_tree`：diff 基线（通常传任务开始时的影子 tree——
    ///   `checkpoint_store().current_tree_hex()` 在 usage_before 旁记的
    ///   值）；`None` = 空树基线（全部文件计新增）。
    /// - `branch`：短名（如 `run-<task_id>`）；完整 ref =
    ///   `refs/heads/nemesis/<branch>`。同名重捕获 force 覆盖（调用方
    ///   用唯一名，重放场景覆盖同 id 的旧捕获是安全语义）。
    /// - JSON 形态（工作区无真实 `.git`）诚实 Err——可审分支只有在有
    ///   真实.git 可合入时才有行动意义，不为无.git 工作区造 standalone
    ///   影子（首次访问后端选型契约不变）。
    #[cfg(feature = "checkpoint-git")]
    pub fn capture_delivery_branch(
        &self,
        base_tree: Option<&str>,
        branch: &str,
    ) -> Result<DeliveryBranchCapture, String> {
        Self::validate_branch_name(branch)?;
        let gb = self
            .git_backend()
            .ok_or_else(|| "影子库不可用（JSON 形态），无法捕获交付分支".to_string())?;
        let _op = gb.op_lock.lock();
        let mut repo = gb.open()?;
        // 先做可变操作（index 写入 + commit + ref），再取 immutable 句柄——
        // git2 的 Tree/Diff 借用 repo，顺序不能反（同 git_restore 纪律）。
        let tree_hex = Self::write_current_tree(&mut repo)?;
        let base_hex = match base_tree {
            Some(h) => {
                // 校验可解析 + 影子可达（写坏 hex 提前响亮失败，不留半截 ref）。
                let oid =
                    git2::Oid::from_str(h).map_err(|e| format!("base tree hex 解析失败: {e}"))?;
                repo.find_tree(oid)
                    .map_err(|e| format!("base tree 不可达 {h}: {e}"))?;
                h.to_string()
            }
            None => Self::empty_tree_hex(&repo)?,
        };
        let (patch, files_changed, insertions, deletions, patch_truncated) =
            Self::diff_patch(&repo, &base_hex, &tree_hex)?;

        let tree_oid =
            git2::Oid::from_str(&tree_hex).map_err(|e| format!("tree hex 解析失败: {e}"))?;
        let tree = repo
            .find_tree(tree_oid)
            .map_err(|e| format!("影子 tree 不可达 {tree_hex}: {e}"))?;
        let sig = git2::Signature::now("nemesisbot", "nemesisbot@local")
            .map_err(|e| format!("影子 commit 签名构造失败: {e}"))?;
        let ref_name = format!("refs/heads/nemesis/{branch}");
        // commit（root commit——影子库无 commit 链，单点快照语义）。不带
        // ref 名建 commit（带 ref 名时 git2 校验 first-parent，重捕获同名
        // 分支会炸），ref 由下一步 force 写。
        let commit_oid = repo
            .commit(
                None,
                &sig,
                &sig,
                &format!("nemesis delivery: {branch}"),
                &tree,
                &[],
            )
            .map_err(|e| format!("影子交付 commit 写入失败: {e}"))?;
        repo.reference(&ref_name, commit_oid, true, "nemesis delivery capture")
            .map_err(|e| format!("影子交付 ref 写入失败 {ref_name}: {e}"))?;
        // typed 证据块 ②：逐文件清单派生。失败 = warn 降级空清单（files
        // 缺席是合法形态，验证侧 strict off 时放行）——不因增强字段炸掉
        // 整个 capture（commit/tree/patch 主证据面优先保住）。
        let (files, files_truncated) = match Self::diff_file_entries(&repo, &base_hex, &tree_hex) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(
                    branch = %branch,
                    error = %e,
                    "[Checkpoint] 交付清单派生失败（files 块缺席降级，commit/tree/patch 主证据不受影响）"
                );
                (Vec::new(), false)
            }
        };
        Ok(DeliveryBranchCapture {
            ref_name,
            commit: commit_oid.to_string(),
            tree: tree_hex,
            base_tree: base_hex,
            files_changed,
            insertions,
            deletions,
            patch,
            patch_truncated,
            files,
            files_truncated,
        })
    }

    /// 从交付分支重算 patch（不重写工作区——审计/补拉查看面）。
    /// 返回 `(patch, truncated)`；分支不存在 = Err。
    #[cfg(feature = "checkpoint-git")]
    pub fn delivery_branch_patch(
        &self,
        branch: &str,
        base_tree: Option<&str>,
    ) -> Result<(String, bool), String> {
        Self::validate_branch_name(branch)?;
        let gb = self
            .git_backend()
            .ok_or_else(|| "影子库不可用（JSON 形态），无法读取交付分支".to_string())?;
        let _op = gb.op_lock.lock();
        let repo = gb.open()?;
        let ref_name = format!("nemesis/{branch}");
        let commit = repo
            .find_branch(&ref_name, git2::BranchType::Local)
            .map_err(|e| format!("交付分支不存在 refs/heads/{ref_name}: {e}"))?
            .get()
            .peel_to_commit()
            .map_err(|e| format!("交付分支 {ref_name} 无法定位 commit: {e}"))?;
        let tree_hex = commit.tree_id().to_string();
        let base_hex = match base_tree {
            Some(h) => h.to_string(),
            None => Self::empty_tree_hex(&repo)?,
        };
        let (patch, _, _, _, truncated) = Self::diff_patch(&repo, &base_hex, &tree_hex)?;
        Ok((patch, truncated))
    }

    /// 列举全部交付分支（`refs/heads/nemesis/*` 短名，字典序）。
    #[cfg(feature = "checkpoint-git")]
    pub fn delivery_branch_refs(&self) -> Result<Vec<String>, String> {
        let gb = self
            .git_backend()
            .ok_or_else(|| "影子库不可用（JSON 形态），无交付分支".to_string())?;
        let _op = gb.op_lock.lock();
        let repo = gb.open()?;
        let prefix = "refs/heads/nemesis/";
        let mut names: Vec<String> = repo
            .references()
            .map_err(|e| format!("影子库引用枚举失败: {e}"))?
            .names()
            .flatten()
            .filter_map(|n| n.strip_prefix(prefix).map(|s| s.to_string()))
            .collect();
        names.sort();
        Ok(names)
    }

    fn load(&self) {
        let Some(dir) = &self.dir else { return };
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => return,
        };
        let mut guard = self.inner.lock();
        for ent in entries.flatten() {
            let path = ent.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            // BUG-20261229-001：redo 写回凭证单文件按名分流（不进 Checkpoint
            // 解析——否则会被下方损坏镜像 warn 误报）。解析失败 = 凭证缺席
            // （冲突预检维持既有拦截，安全侧），诚实留痕。
            if path.file_name().and_then(|n| n.to_str()) == Some(REDO_SEAL_FILE) {
                match serde_json::from_slice::<HashMap<String, HashMap<String, RedoSealEntry>>>(
                    &bytes,
                ) {
                    Ok(m) => guard.redo_seals = m,
                    Err(_) => warn!(
                        file = %path.display(),
                        "[checkpoint] redo 写回凭证解析失败，跳过（凭证缺席=冲突预检维持既有拦截，安全侧）"
                    ),
                }
                continue;
            }
            if let Ok(cp) = serde_json::from_slice::<Checkpoint>(&bytes) {
                guard.done.push(cp);
            } else {
                // 损坏镜像不再静默吞——诚实留痕（崩溃撕裂/
                // 外部损坏的第一个可见信号），与 auth.json / 分享注册表同族
                // 口径；该 turn 的回退条目/封印指纹丢失由此可查。
                warn!(
                    file = %path.display(),
                    "[checkpoint] turn 镜像解析失败，跳过（该 turn 的回退条目丢失）"
                );
            }
        }
        guard.done.sort_by_key(|c| c.turn);
    }

    /// Open a checkpoint for a new user turn, finalizing the previous one. The
    /// prompt labels it in the picker.
    ///
    /// git 模式：begin 时即写工作区现状 tree（turn 边界 track——exec 副作用
    /// 也被快照的关键），tree 与上一 turn 不同才落盘 JSON（翻页空 turn 不
    /// 留壳，落盘纪律同 JSON 模式）。
    pub fn begin(&self, turn: usize, prompt: impl Into<String>) {
        self.begin_for_session(turn, prompt, None);
    }

    /// 带会话归属的 begin。`session_key` 落进 checkpoint 条目，会话级
    /// 回退（`truncate_from_scoped` / `conflict_scan_scoped`）据此把波及面
    /// 收窄到本会话的 turn。`begin`（无会话）委托 None——旧全局语义，测试
    /// 与兼容路径沿用。
    pub fn begin_for_session(
        &self,
        turn: usize,
        prompt: impl Into<String>,
        session_key: Option<&str>,
    ) {
        // 桶键——本会话的进行中 turn 归属（None = 旧全局语义）。
        let bucket: Option<String> = session_key.map(str::to_string);

        // 兜底封印：**本会话**上一 turn 若因崩溃未走到 process_admitted
        // 的收尾封印点，在开启新 turn 前补封（幂等——已封印的 turn 直接跳
        // 过）。只补封本会话桶：其他会话的进行中 turn 由其自身收尾/下次
        // begin 兜底，提前代封会把别人 turn 中途的盘面钉成 after 指纹
        // （其 turn 后半段的合法写入会被冲突预检误报为外部修改）。
        let fallback_seal = {
            let guard = self.inner.lock();
            guard.cur.get(&bucket).filter(|c| !c.sealed).map(|c| c.turn)
        };
        if let Some(t) = fallback_seal {
            self.seal_turn(t);
        }

        let prompt = prompt.into();

        // git track 先行（git 操作锁独立短区间，不与 inner 锁嵌套）。
        // （BUG-20261119-205）：op_lock 必须持——旧 Mutex<Repository> 形态
        // 结构性串行化全部 git 操作，非驻留化重构漏接本点后并发会话 begin
        // 直接撞影子库 index.lock，败者 turn tree=None → rewind 落到更早
        // tree 过度回退。
        // 统一围栏批次 3：扩展根 trees 在同一 op_lock 持有段内捕获（xroots
        // 复用主 op_lock，逐根独立影子库；主/扩展两根面互不牵连）。
        #[cfg(feature = "checkpoint-git")]
        let (tree_hex, extra_trees) = match self.git_backend() {
            Some(gb) => {
                let _op = gb.op_lock.lock();
                let tree_hex = match gb
                    .open()
                    .and_then(|mut repo| Self::write_current_tree(&mut repo))
                {
                    Ok(h) => Some(h),
                    Err(e) => {
                        warn!(
                            "[checkpoint] turn {turn} 影子 tree 写入失败（本 turn 不可 git 回滚）: {e}"
                        );
                        // 写入失败面可观测——影子 tree 失败 = 该 turn 的
                        // git 回滚能力丢失，用户需要知道。
                        nemesis_utils::degraded::report(
                            "checkpoint_tree",
                            format!("turn {turn} 影子 tree 写入失败（本 turn 不可 git 回滚）: {e}"),
                        );
                        None
                    }
                };
                let extra_trees = self.capture_extra_trees(gb);
                (tree_hex, extra_trees)
            }
            None => (None, Vec::new()),
        };
        #[cfg(not(feature = "checkpoint-git"))]
        let (tree_hex, extra_trees): (Option<String>, Vec<ExtraTreeSnapshot>) = (None, Vec::new());

        let cp = Checkpoint {
            turn,
            time: chrono::Local::now().to_rfc3339(),
            prompt,
            files: Vec::new(),
            paths: Vec::new(),
            tree: tree_hex,
            after: Vec::new(),
            sealed: false,
            session: session_key.map(str::to_string),
            extra_trees,
        };

        let mut guard = self.inner.lock();
        // 只 finalize 本会话桶的上一个 cur（其他会话的进行中 turn 原位
        // 不动——旧单槽会被整体收编成跨会话串档）。
        let prev = guard.cur.remove(&bucket);
        if let Some(prev) = &prev {
            guard.done.push(prev.clone());
        }
        // 落盘纪律（git 模式）：主 tree 与上一条目一致 → 内容无变化，不落
        // 盘。统一围栏批次 3：任一扩展根 tree 变化同样参与判定（纯 exec 副
        // 作用 turn 的回退基线也要落盘）；extra_trees 空 = 多根面静默，判
        // 定逐字节退回旧形态。
        let prev_tree = prev
            .as_ref()
            .and_then(|p| p.tree.clone())
            .or_else(|| guard.done.last().and_then(|c| c.tree.clone()));
        let prev_extra = prev
            .as_ref()
            .map(|p| p.extra_trees.clone())
            .or_else(|| guard.done.last().map(|c| c.extra_trees.clone()))
            .unwrap_or_default();
        let extra_changed = !cp.extra_trees.is_empty() && prev_extra != cp.extra_trees;
        let changed_since_prev =
            (cp.tree.is_some() && (prev_tree.is_none() || prev_tree != cp.tree)) || extra_changed;
        guard.cur.insert(bucket.clone(), cp.clone());
        // 首 touch 去重只重置本会话桶（新 turn 新去重集；其他会话不动）。
        guard.seen.insert(bucket, HashSet::new());
        drop(guard);

        if changed_since_prev {
            self.persist(&cp);
        }
    }

    /// Snapshot the pre-edit state of the file a writer is about to change.
    /// Async — reads the file's current content. Only the first touch of a path
    /// in the current turn is kept (its turn-start content). A no-op before the
    /// first `begin`, and for paths that escape the workspace root.
    ///
    /// git 模式：工作区内文件不再读内容（begin 的 tree 已覆盖——省一次全文
    /// 读）；工作区外的声明路径仍读全文（影子树罩不住，见 FileSnap doc）。
    pub async fn snapshot(&self, change: &FileChange) {
        self.snapshot_for_session(change, None).await;
    }

    /// 会话归属版 snapshot——写入落进**本会话**的进行中 turn 桶。
    /// `session_key = None` = 旧全局语义（`begin()` 兼容路径、存量测试）。
    /// 生产调用点（tool_dispatch preview 阶段）传 `Some(&ctx.session_key)`，
    /// 与 `admission.rs` 的 `begin_for_session` 同键——并发会话各归各位。
    pub async fn snapshot_for_session(&self, change: &FileChange, session_key: Option<&str>) {
        if change.path.is_empty() {
            return;
        }
        let in_git_mode = self.git_backend().is_some();
        // Read current content (resolved against root) BEFORE taking the lock.
        let content = if in_git_mode && self.path_inside_root(&change.path) {
            None // tree 覆盖，不双份存
        } else {
            match change.kind {
                FileChangeKind::Create => None, // did not exist (by definition)
                FileChangeKind::Modify | FileChangeKind::Delete => {
                    match self.safe_path(&change.path) {
                        Some(abs) => tokio::fs::read_to_string(&abs).await.ok(),
                        None => None,
                    }
                }
            }
        };

        let bucket = session_key.map(str::to_string);
        let mut guard = self.inner.lock();
        // 借用拆分：cur / seen 是不相交字段，可同时可变借用。
        let Inner { cur, seen, .. } = &mut *guard;
        let Some(cp) = cur.get_mut(&bucket) else {
            return;
        };
        let seen = seen.entry(bucket).or_default();
        // 去重键走 comparable 形态（BUG-20261110-047）：同一文件以不同
        // 形态（绝对/相对、`\`/`/`）先后声明时必须归一去重——字面比较会
        // 漏判，第二形态的 mid-turn 内容冒充第二份基线，restore 后写覆盖
        // 先写，rewind 恢复到错误版本。与 base_for_path 同款归一。
        let dedup_key = self.comparable_path_form(&change.path);
        if !seen.insert(dedup_key) {
            return; // already snapshotted this turn
        }
        cp.files.push(FileSnap {
            path: change.path.clone(),
            content,
            kind: Some(change.kind),
        });
        cp.paths.push(change.path.clone());
        let snap = cp.clone();
        drop(guard);
        self.persist(&snap);
    }

    // ------------------------------------------------------------------
    // turn 收尾封印 + rewind 冲突预检
    // ------------------------------------------------------------------

    /// turn 收尾封印——对本 turn 声明过的每个变更路径读**现盘**内容
    /// sha256，作为「变更后指纹」记进该 turn 的 checkpoint（rewind 冲突
    /// 预检的比对基线）。幂等（已封印直接返回）；turn 不在索引中 = no-op。
    ///
    /// 两段锁纪律：锁内取路径集与幂等判定 → 放锁逐路径哈希 → 锁内复核
    /// 回填 + persist。哈希期间的窗口诚实边界：封印与工具执行非原子，极
    /// 端并发下封的是「封印时刻」盘面——冲突预检本就是防外部修改的护栏，
    /// 不是强一致锁。调用点：process_admitted 收尾（admission.rs）+ begin
    /// 顶部崩溃兜底。
    pub fn seal_turn(&self, turn: usize) {
        // 段一：定位 checkpoint + 收集待封印路径（幂等检查）。：turn 序号
        // loop 全局唯一——done 优先，其次遍历所有会话的 cur 桶。
        let (paths, cur_bucket) = {
            let guard = self.inner.lock();
            if let Some(cp) = guard.done.iter().find(|c| c.turn == turn) {
                if cp.sealed {
                    return; // 幂等
                }
                (Self::declared_paths(cp), None)
            } else if let Some((k, cp)) = guard.cur.iter().find(|(_, c)| c.turn == turn) {
                if cp.sealed {
                    return; // 幂等
                }
                (Self::declared_paths(cp), Some(k.clone()))
            } else {
                return;
            }
        };

        // 段二（锁外）：逐路径读现盘哈希。
        let hashed: Vec<FileFingerprint> = paths
            .into_iter()
            .map(|p| FileFingerprint {
                hash: self.hash_on_disk(&p),
                path: p,
            })
            .collect();

        // 段三：锁内回填 + 落盘（重写 turn-N.json，崩溃后重载仍带指纹）。
        // 落盘纪律保留（「空 turn 不留壳」）：无声明路径且本就没
        // 落过盘的空 turn 只改内存态（sealed 标记），不凭封印凭空造出
        // turn-N.json——无指纹可失，冲突预检也不需要它。
        let (snap, should_persist) = {
            let mut guard = self.inner.lock();
            let target = if let Some(k) = &cur_bucket {
                guard.cur.get_mut(k)
            } else {
                guard.done.iter_mut().find(|c| c.turn == turn)
            };
            let Some(cp) = target else { return };
            cp.after = hashed;
            cp.sealed = true;
            let snap = cp.clone();
            let already_on_disk = self
                .dir
                .as_ref()
                .map(|d| d.join(format!("turn-{}.json", snap.turn)).exists())
                .unwrap_or(false);
            let has_paths = !snap.paths.is_empty();
            (snap, already_on_disk || has_paths)
        };
        if should_persist {
            self.persist(&snap);
        }
    }

    /// checkpoint 的声明路径集（paths 空时回退 files 的路径——老 JSON
    /// 无 paths 字段）。seal/conflict/list 多处共用，统一定义。
    fn declared_paths(cp: &Checkpoint) -> Vec<String> {
        if cp.paths.is_empty() {
            cp.files.iter().map(|f| f.path.clone()).collect()
        } else {
            cp.paths.clone()
        }
    }

    /// 路径的现盘内容 sha256 hex（safe_path 语义解析，拒 `..` 逃逸）。
    /// 文件不存在 / 读取失败 → None（=「封印时刻不在盘上」语义，与指纹
    /// None 对齐比较）。读取走 `read_file_retry`（BUG-20261229-001）：
    /// 冲突预检读的常是刚被恢复/写回的文件，Windows 瞬时句柄单发读失败
    /// 会伪装成「不在盘」——NotFound 即时 None（真缺席），其余错误退避
    /// 重试后再判。
    fn hash_on_disk(&self, path: &str) -> Option<String> {
        let abs = self.safe_path(path)?;
        let bytes = nemesis_utils::fsutil::read_file_retry(abs).ok()?;
        let mut h = Sha256::new();
        h.update(&bytes);
        Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }

    /// rewind 冲突预检——每路径只认「turn >= from_turn 里**最后声明
    /// 它**的 checkpoint」的封印指纹与现盘内容比对（防假阳性：更旧的 seal
    /// 是更早状态，会把 agent 自己的后续变更误报成外部修改）。最后声明
    /// turn 未封印（trailing turn 进行中）→ unchecked 诚实跳过。
    ///
    /// 判定细则：现盘 hash 与封印 hash 不一致 = 冲突（含「封印时刻在盘、
    /// 现已不在」——外部删除也算修改，force 可过）；一致 / 封印即不在盘
    /// （None vs None）= 干净。
    ///
    /// git 形态补充覆盖（复查）：restore_code 实际做
    /// target..现状**全树 diff**——shell 副作用等未声明文件同样被恢复/删
    /// 除，预检若只看声明路径就对这部分失明。增量判定（与声明路径同语义
    /// 粒度，参照物 = 最新 begin tree）：候选路径在 target 与 reference 间
    /// 无差异 = 偏离发生在最后一个 begin 之后（trailing turn 进行中/外部
    /// 修改，无法区分）→ 诚实入 unchecked_paths（可见、不冒充冲突）；
    /// target..reference 间已偏离 = 被回退区间内 agent 自己的变更，回退本
    /// 意如此，不算冲突。
    /// BUG-20261229-001：记录 redo 前向恢复的写回凭证（per-session，键走
    /// comparable 形态——与 `conflict_scan_scoped` 的比对键同源归一）。
    ///
    /// 背景：被重做区间的封印条目已随更早回退退役（redo 不重建索引，
    /// 2026-11-25 用户裁决边界），前向恢复刚写回的路径在索引里无活条目
    /// 背书；更早区间再次 rewind 的冲突预检会拿陈旧封印指纹把这份合法
    /// 写回误判「外部修改」逼 force（注记 ③「区间之前的点完全不受影响」
    /// 被破坏，R6882 实机复现）。本层只做预检的豁免证据层，不重建任何
    /// 索引条目。落盘 redo_seal.json 单文件（原子写；解析/写失败 = 凭证
    /// 缺席，冲突预检维持既有拦截 = 安全侧降级，不影响 redo 成败）。
    pub fn record_redo_seal(&self, session: &str, vouched: Vec<(String, Option<String>)>) {
        if vouched.is_empty() {
            return;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        let merged: Vec<(String, RedoSealEntry)> = vouched
            .into_iter()
            .map(|(p, fp)| {
                (
                    self.comparable_path_form(&p),
                    RedoSealEntry { fp, at_ms: now_ms },
                )
            })
            .collect();
        // 锁内合并 + 序列化快照，放锁后落盘（锁纪律：不带 inner 锁做 IO）。
        let bytes = {
            let mut guard = self.inner.lock();
            let m = guard.redo_seals.entry(session.to_string()).or_default();
            for (cmp, entry) in merged {
                m.insert(cmp, entry);
            }
            serde_json::to_vec(&guard.redo_seals).ok()
        };
        let Some(bytes) = bytes else { return };
        let Some(dir) = &self.dir else { return };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let path = dir.join(REDO_SEAL_FILE);
        if let Err(e) = nemesis_utils::write_file_atomic(&path.to_string_lossy(), &bytes, 0o600) {
            warn!(
                error = %e,
                "[checkpoint] redo 写回凭证落盘失败（重启后凭证缺席，冲突预检维持既有拦截，安全侧）"
            );
        }
    }

    /// BUG-20261229-001 凭证豁免判定（`conflict_scan_scoped` 指纹比对专用）。
    /// 四闸：①旧全局语义（rewind_session=None）不豁免——行为逐字节不变；
    /// ②凭证在场且现盘指纹与其一致（含双缺席）；③窗口内最新封印声明条目
    /// 的 begin 时刻早于 redo 施用时刻（其后新封印 = 新权威，凭证退位——
    /// 防外部改回 redo 写回态骗豁免）；④封印时刻不可解析 = 保守不豁免。
    fn redo_seal_vouches(
        &self,
        rewind_session: Option<&str>,
        cmp: &str,
        disk_fp: Option<&str>,
        winner_begin_ms: Option<i64>,
    ) -> bool {
        let Some(rs) = rewind_session else {
            return false;
        };
        let guard = self.inner.lock();
        let Some(seal) = guard.redo_seals.get(rs).and_then(|m| m.get(cmp)) else {
            return false;
        };
        if seal.fp.as_deref() != disk_fp {
            return false;
        }
        matches!(winner_begin_ms, Some(w) if w < seal.at_ms)
    }

    pub fn conflict_scan(&self, from_turn: usize) -> CheckpointConflictReport {
        self.conflict_scan_scoped(from_turn, None)
    }

    /// 会话收窄版冲突预检。`rewind_session = Some(回退发起会话)` 时按
    /// 「会话归属 + begin 时序」双闸收窄回退窗口（BUG-20261124-001）：
    /// turn 序号是 loop 内存计数、重启归零，与盘上跨重启存量的旧条目撞号
    /// ——纯 turn 序窗口会把上一个 loop 世代其他会话的旧条目错当「窗口
    /// 内」，声明面洪泛误报（用户实测：删一轮弹出 18 个无关文件）。
    ///
    /// 收窄后的波及面判定：
    /// - 本会话窗口条目照旧走指纹比对（conflicts / unchecked）；
    /// - 其他会话**树面可见**的写入改由 tree-diff 归因收集（真实波及面
    ///   ——只报它真正动过的文件），其已封印条目的声明路径不再按 turn 序
    ///   全量收集；
    /// - 其他会话**归因盲区**（begin 之后无更晚窗口树吸收其写入——
    ///   in-flight turn / 尾部无后继 begin tree）的声明路径仍单列进
    ///   `other_session_paths`（默认拒绝，force 显式强过）。
    ///
    /// None = 不收窄（旧全局语义逐字节不变）。不可归属条目（session=None）
    /// 按「同会话」处理：走既有指纹比对语义，不可归属不惩罚。其他会话路径
    /// 不做指纹比对（封印态通常=现盘态，冲突语义是「波及」而非「外部修
    /// 改」；若其文件确被外部改动，仍默认拒绝，只是标签归入波及面）。
    ///
    /// BUG-20261120-044 补闸保持：git 全树面的回退窗口内**未声明**偏离
    /// （exec 副作用等不经 snapshot 声明的写）同样可能是其他会话产生的——
    /// 按 begin-tree 窗口归因（`attribute_window_change`）落到其他会话
    /// turn 窗口的，补进 `other_session_paths` 同待遇（默认拒绝）；归因
    /// 不出 / 本会话 / 老数据（session=None）= 维持既有 silent 语义（回
    /// 退本意）。
    pub fn conflict_scan_scoped(
        &self,
        from_turn: usize,
        rewind_session: Option<&str>,
    ) -> CheckpointConflictReport {
        let mut report = CheckpointConflictReport::default();
        // 锁内收集 (comparable, path, sealed, sealed_hash) 快照，放锁后
        // 读盘比对（锁纪律：不带着 inner 锁做文件 IO）。收集键走
        // comparable 形态（BUG-20261110-047 同款归一，与 other_paths
        // 去重同源）——同文件双形态声明（绝对/相对、`\`/`/`）不得算
        // 两条声明：字面键下旧条目的陈旧指纹会把新 turn 的合法变更
        // 误报成「外部修改冲突」逼用户 force。指纹仍存原条目
        // （hash_on_disk 用原文读盘）。
        // 元组：(comparable键, 原路径, sealed, sealed指纹, 条目begin时刻ms)。
        // begin_ms（BUG-20261229-001）用于 redo 写回凭证的权威闸——同路径
        // 多条目时后写覆盖（all 按时序追加，最后一写即窗口内最新条目）。
        let mut last_declared: Vec<(String, String, bool, Option<String>, Option<i64>)> =
            Vec::new();
        // 其他会话声明的路径（保序去重；去重键走 comparable 形态，
        // BUG-20261110-047 同款归一——同文件双形态不得在 blocked 回执里
        // 重复出现两条）。
        let mut other_paths: Vec<String> = Vec::new();
        let mut other_seen: HashSet<String> = HashSet::new();
        // restore 同款守卫：窗口内（收窄后）无本会话条目 → has_post=false
        // （锁内一次性赋值）。
        let has_post;
        // 回退锚（scoped）：树面消费的单一真相源——diff 基准树与归属会话
        // 都从这里取（与 restore_code_scoped 的 target 同源，R137 审计
        // 「同选树口径」契约）。
        let anchor: Option<Checkpoint>;
        // （BUG-20261120-044）回退窗口内各 turn 的 (turn, session, tree) 三元组
        // （tree Some 才有归因价值）。git 全树面的 in-window 未声明偏离此前被
        // 一律归为「回退本意」零闸碾过——多会话共享索引时产生者可以是**其他
        // 会话**（其 exec 副作用不经 snapshot 声明，other_session_paths 的声明
        // 面收集不到），须按窗口归属补闸。
        let window_trees: Vec<(usize, Option<String>, String)>;
        // target 树条目的归属会话——首对差异（target → 首棵窗口树）归属
        // target 条目所属 turn 的执行窗口（即回退锚 turn 本身）。
        let target_meta: Option<(Option<String>, String)>;
        // 统一围栏批次 3：扩展根树面预检的锁内收集。target_extra = 回退锚
        // （scoped）/ from_turn 前最近带 tree 条目（global）——与 restore
        // 的恢复基线同一条目同源；reference = 逐根「索引中最新」的 extra
        // tree（对应 latest_tree_hex 的扩展根形态）；window_extra_trees =
        // 归因窗口的 per-root 树序列（scoped 归因用，形态同 window_trees
        // 的扩展根投影）。
        let target_extra: Vec<ExtraTreeSnapshot>;
        let reference_extra: Vec<ExtraTreeSnapshot>;
        let window_extra_trees: Vec<(String, Option<String>, String)>;
        {
            let guard = self.inner.lock();
            let mut all: Vec<&Checkpoint> = guard.done.iter().collect();
            // cur 桶化——所有会话的进行中 turn 都参与全量收集。
            all.extend(guard.cur.values());
            all.sort_by_key(|c| c.turn);

            let scoped = rewind_session.is_some();
            anchor = if scoped {
                rewind_anchor_entry(&all, from_turn, rewind_session)
            } else {
                None
            };
            let anchor_time = anchor.as_ref().and_then(checkpoint_begin_time);
            // 时序闸：条目 begin 不早于回退锚（含锚自身）。锚/条目任一时刻
            // 不可解析 = 降级放行（不可解析不惩罚；锚 None 同理整体降级为
            // 仅会话归属过滤）。
            let temporally_in_window = |c: &Checkpoint| -> bool {
                match (anchor_time, checkpoint_begin_time(c)) {
                    (Some(at), Some(ct)) => ct >= at,
                    _ => true,
                }
            };
            let declared_paths = |c: &Checkpoint| -> Vec<String> {
                if c.paths.is_empty() {
                    c.files.iter().map(|f| f.path.clone()).collect()
                } else {
                    c.paths.clone()
                }
            };
            has_post = all.iter().any(|c| {
                c.turn >= from_turn
                    && !is_other_session(&c.session, rewind_session)
                    && temporally_in_window(c)
            });
            // 本会话窗口条目 → 指纹比对面（封印指纹 vs 现盘）。
            for c in all.iter().filter(|c| {
                c.turn >= from_turn
                    && !is_other_session(&c.session, rewind_session)
                    && temporally_in_window(c)
            }) {
                for p in declared_paths(c) {
                    let fp = c
                        .after
                        .iter()
                        .find(|f| f.path == p)
                        .and_then(|f| f.hash.clone());
                    let cmp = self.comparable_path_form(&p);
                    let begin_ms = checkpoint_begin_time(c).map(|t| t.timestamp_millis());
                    if let Some(slot) = last_declared.iter_mut().find(|(lp, _, _, _, _)| lp == &cmp)
                    {
                        slot.2 = c.sealed;
                        slot.3 = fp;
                        slot.4 = begin_ms;
                    } else {
                        last_declared.push((cmp, p, c.sealed, fp, begin_ms));
                    }
                }
            }
            // 归因窗口树（先算——盲区判定要以「有更晚窗口树吸收写入」为
            // 基准）。scoped：时序闸（严格晚于锚 begin）——跨 loop 世代撞
            // 号旧树的 begin 早于锚，被淘汰；本世代真窗口树（含
            // (锚, from_turn] 段）保留，归因覆盖比旧 turn 序口径更完整。
            // 归因窗口不分会话（其他会话的树正是归属证据）。
            // None = 旧全局语义（不收窄）：维持 turn 序窗口逐字节不变。
            window_trees = all
                .iter()
                .filter(|c| c.tree.is_some())
                .filter(|c| match anchor_time {
                    Some(at) => checkpoint_begin_time(c).is_some_and(|ct| ct > at),
                    None => c.turn > from_turn,
                })
                .filter_map(|c| c.tree.clone().map(|t| (c.turn, c.session.clone(), t)))
                .collect();
            // 其他会话条目：已封印条目的写入归因树面可见（封印后必有更晚
            // begin tree 吸收其写入），改由下方 tree-diff 归因收集真实波及
            // 面；声明面只保留**归因盲区**——begin 之后无更晚窗口树吸收其
            // 写入（in-flight / 尾部无后继树）的条目，其声明路径单列拦截
            // （rewind 的全树检出会碾掉它们而树面看不见）。
            if scoped {
                let max_window_tree_turn = window_trees.iter().map(|(t, _, _)| *t).max();
                for c in all.iter().filter(|c| {
                    c.turn >= from_turn
                        && is_other_session(&c.session, rewind_session)
                        && temporally_in_window(c)
                        && max_window_tree_turn.is_none_or(|mt| c.turn >= mt)
                }) {
                    for p in declared_paths(c) {
                        if !other_seen.insert(self.comparable_path_form(&p)) {
                            continue;
                        }
                        other_paths.push(p);
                    }
                }
            }
            target_meta = if scoped {
                anchor
                    .as_ref()
                    .map(|a| (a.session.clone(), a.tree.clone().expect("anchor 恒带 tree")))
            } else {
                all.iter()
                    .filter(|c| c.turn <= from_turn)
                    .rev()
                    .find(|c| c.tree.is_some())
                    .map(|c| (c.session.clone(), c.tree.clone().unwrap()))
            };
            // 统一围栏批次 3：扩展根预检收集（恢复基线条目与 restore 同源
            // ——scoped 锚 / global from_turn 前最近带 tree 条目）。
            target_extra = if scoped {
                anchor
                    .as_ref()
                    .map(|a| a.extra_trees.clone())
                    .unwrap_or_default()
            } else {
                all.iter()
                    .filter(|c| c.turn <= from_turn)
                    .rev()
                    .find(|c| c.tree.is_some())
                    .map(|c| c.extra_trees.clone())
                    .unwrap_or_default()
            };
            // 逐根最新（升序遍历后写覆盖 = latest wins；某根捕获失败跳过
            // 不阻断别的根——不同根的 reference 条目可以不同）。
            let mut ref_by_root: Vec<ExtraTreeSnapshot> = Vec::new();
            for c in all.iter() {
                for t in &c.extra_trees {
                    match ref_by_root
                        .iter_mut()
                        .find(|r| Self::extra_root_matches(&r.root, &t.root))
                    {
                        Some(slot) => slot.tree = t.tree.clone(),
                        None => ref_by_root.push(t.clone()),
                    }
                }
            }
            reference_extra = ref_by_root;
            // 归因窗口 per-root 树序列（不分会话——其他会话的树正是归属
            // 证据，与 window_trees 同口径）。
            window_extra_trees = if scoped {
                all.iter()
                    .filter(|c| !c.extra_trees.is_empty())
                    .filter(|c| match anchor_time {
                        Some(at) => checkpoint_begin_time(c).is_some_and(|ct| ct > at),
                        None => c.turn > from_turn,
                    })
                    .flat_map(|c| {
                        c.extra_trees
                            .iter()
                            .map(move |t| (t.root.clone(), c.session.clone(), t.tree.clone()))
                    })
                    .collect()
            } else {
                Vec::new()
            };
        }
        report.other_session_paths = other_paths;
        let declared: std::collections::HashSet<String> = last_declared
            .iter()
            .map(|(_, p, _, _, _)| p.clone())
            .collect();
        for (cmp, path, sealed, sealed_hash, seal_ms) in last_declared {
            if !sealed {
                report.unchecked_paths.push(path);
                continue;
            }
            let Some(expected) = sealed_hash else {
                // 已封印但该路径无指纹（防御性：seal 遍历 paths 全集，正常
                // 不会发生）——诚实跳过不误报。
                report.unchecked_paths.push(path);
                continue;
            };
            match self.hash_on_disk(&path) {
                Some(cur_hash) if cur_hash == expected => {} // 干净
                cur => {
                    // BUG-20261229-001：redo 写回凭证豁免——redo 不重建索引
                    // （2026-11-25 用户裁决边界），被重做区间已退役条目的合法
                    // 写回在索引里无活条目背书；redo 成功时落了凭证（盘面指纹
                    // + 施用时刻），指纹一致且窗口内最新封印早于 redo 施用 =
                    // 这份盘面是 redo 自己写的，不是外部漂移（对齐 redo 侧
                    // redo_partial_written 的指纹相等豁免先例）。四闸任一不
                    // 满足 = 落回既有冲突判定（安全侧）。
                    if self.redo_seal_vouches(rewind_session, &cmp, cur.as_deref(), seal_ms) {
                        continue;
                    }
                    report.conflicts.push(CheckpointConflict {
                        path,
                        expected_hash: expected,
                        current_hash: cur.unwrap_or_default(), // 空 = 已不在盘
                    });
                }
            }
        }
        // git 形态：全树 diff 的未声明路径补进 unchecked（见 fn 文档）。排
        // 除集 = 声明路径 ∪ 已报冲突路径（后者已有精确封印判定，不得再以
        // unchecked 身份重复出现）∪ 其他会话路径（已单列波及面）；补进
        // 时对既有 unchecked 去重。：tree delta 路径是
        // repo 相对形态，排除集元素必须过 repo_relative_path 归一（声明串
        // 常态是绝对路径，原样 contains 恒 miss → 声明过的路径全量漏进
        // unchecked 假警告）；归一 None（界外/不可定）= 不会出现在 tree
        // delta 里，丢弃。
        // BUG-20261124-002：scoped 时 diff 基准 = 回退锚树（rewind_anchor_
        // entry，与 restore_code_scoped 的 target 同一真相源）；旧全局语义
        // 维持 turn 序取树逐字节不变。
        let scan_target_hex = if rewind_session.is_some() {
            anchor.as_ref().and_then(|a| a.tree.clone())
        } else {
            self.tree_hex_at_or_before(from_turn)
        };
        #[cfg(feature = "checkpoint-git")]
        if has_post
            && let Some(gb) = self.git_backend()
            && let (Some(target_hex), Some(reference_hex)) =
                (scan_target_hex, self.latest_tree_hex())
        {
            let mut excluded: std::collections::HashSet<String> = declared
                .iter()
                .filter_map(|p| self.repo_relative_path(p))
                .collect();
            for c in &report.conflicts {
                if let Some(r) = self.repo_relative_path(&c.path) {
                    excluded.insert(r);
                }
            }
            for p in &report.other_session_paths {
                if let Some(r) = self.repo_relative_path(p) {
                    excluded.insert(r);
                }
            }
            // （BUG-20261119-205）：全树补充同样经 op_lock 串行——
            // tree_diff_unchecked 内部有 write_current_tree（index 写入）。
            // 批次 3 修正：旧形态锁只覆盖 open()（块尾即释放），diff/归因
            // 实际裸奔、与注释承诺不符——锁提级到覆盖整个 git 段（含下方
            // 扩展根预检）。
            let _op = gb.op_lock.lock();
            let opened = gb.open();
            let window_pairs: Vec<(Option<String>, String)> = window_trees
                .into_iter()
                .map(|(_, session, tree)| (session, tree))
                .collect();
            let mut window_waves: Vec<String> = Vec::new();
            let (extra, extra_new) = match opened {
                // open 失败 = 全树 diff 预检不可用，按既有降级语义取空集
                // （预检不误报，与 tree_diff_unchecked 内部失败同路）；归因
                // 随之不可用 = 不补闸（silent 语义，与未编译形态同路）。
                Ok(mut repo) => {
                    let (extra, extra_new, in_window) = Self::tree_diff_unchecked(
                        &mut repo,
                        &target_hex,
                        &reference_hex,
                        &excluded,
                        &mut |repo| Self::write_current_tree(repo),
                    );
                    // BUG-20261120-044：回退窗口内未声明偏离逐一归因——产生
                    // 它的 turn 窗口属于**其他会话**时，与声明路径同待遇进
                    // other_session_paths（默认拒绝，force 显式强过）。归因
                    // 不出 / 本会话 / 老数据（session=None）= 维持既有 silent
                    // 语义（回退本意）。
                    for rel in in_window {
                        if let Some(owner) = Self::attribute_window_change(
                            &repo,
                            &window_pairs,
                            &target_hex,
                            target_meta.as_ref().and_then(|(s, _)| s.as_deref()),
                            &rel,
                        ) && is_other_session(&owner, rewind_session)
                            && !report.other_session_paths.contains(&rel)
                        {
                            window_waves.push(rel);
                        }
                    }
                    (extra, extra_new)
                }
                Err(_) => (Vec::new(), Vec::new()),
            };
            report.other_session_paths.extend(window_waves);
            for p in extra {
                if !report.unchecked_paths.contains(&p) {
                    report.unchecked_paths.push(p);
                }
            }
            for p in extra_new {
                if !report.unchecked_paths.contains(&p) && !report.unchecked_new_paths.contains(&p)
                {
                    report.unchecked_paths.push(p.clone());
                    report.unchecked_new_paths.push(p);
                }
            }

            // 统一围栏批次 3：扩展根树面预检——恢复基线条目带该根时逐根跑
            // 同款 tree_diff_unchecked（各自影子库，同一 op_lock 持有段内）。
            // 产出路径带根前缀（绝对形态）进报告；目标条目缺该根 = restore
            // 侧同样跳过（无基线），预检对齐跳过不误报。
            for snap in &target_extra {
                let root = PathBuf::from(&snap.root);
                let Some(reference_tree) = reference_extra
                    .iter()
                    .find(|t| Self::extra_root_matches(&t.root, &snap.root))
                    .map(|t| t.tree.clone())
                else {
                    continue;
                };
                let mut excluded_x: std::collections::HashSet<String> =
                    std::collections::HashSet::new();
                for p in declared.iter() {
                    if let Some(r) = self.xroot_relative(&root, p) {
                        excluded_x.insert(r);
                    }
                }
                for c in &report.conflicts {
                    if let Some(r) = self.xroot_relative(&root, &c.path) {
                        excluded_x.insert(r);
                    }
                }
                for p in &report.other_session_paths {
                    if let Some(r) = self.xroot_relative(&root, p) {
                        excluded_x.insert(r);
                    }
                }
                let window_pairs_x: Vec<(Option<String>, String)> = window_extra_trees
                    .iter()
                    .filter(|(rc, _, _)| Self::extra_root_matches(rc, &snap.root))
                    .map(|(_, s, t)| (s.clone(), t.clone()))
                    .collect();
                let shadow = self.xroot_shadow_path(&root);
                if !root.is_dir() || !shadow.exists() {
                    // 根/库已不在：预检信息缺失不误报；restore 侧对同一状
                    // 态诚实报 failures——此处保持安静。
                    continue;
                }
                let full = |rel: &str| -> String { root.join(rel).to_string_lossy().to_string() };
                let (ex, ex_new, waves_x) = match Self::open_shadow(&shadow, &root) {
                    Ok(mut repo_x) => {
                        let (ex, ex_new, in_window_x) = Self::tree_diff_unchecked(
                            &mut repo_x,
                            &snap.tree,
                            &reference_tree,
                            &excluded_x,
                            &mut |repo| Self::write_extra_tree(repo, &self.root),
                        );
                        let mut waves = Vec::new();
                        // 归因同主根口径（global 模式 window_pairs_x 恒空
                        // → 归因恒 None → 维持 silent 语义）。
                        for rel in in_window_x {
                            if let Some(owner) = Self::attribute_window_change(
                                &repo_x,
                                &window_pairs_x,
                                &snap.tree,
                                target_meta.as_ref().and_then(|(s, _)| s.as_deref()),
                                &rel,
                            ) && is_other_session(&owner, rewind_session)
                            {
                                waves.push(rel);
                            }
                        }
                        (ex, ex_new, waves)
                    }
                    // open 失败 = 该根预检降级取空集（不误报；restore 侧
                    // 同状态诚实报 failures）。
                    Err(_) => (Vec::new(), Vec::new(), Vec::new()),
                };
                for rel in waves_x {
                    let p = full(&rel);
                    if !report.other_session_paths.contains(&p) {
                        report.other_session_paths.push(p);
                    }
                }
                for rel in ex {
                    let p = full(&rel);
                    if !report.unchecked_paths.contains(&p) {
                        report.unchecked_paths.push(p);
                    }
                }
                for rel in ex_new {
                    let p = full(&rel);
                    if !report.unchecked_paths.contains(&p)
                        && !report.unchecked_new_paths.contains(&p)
                    {
                        report.unchecked_paths.push(p.clone());
                        report.unchecked_new_paths.push(p);
                    }
                }
            }
        }
        // checkpoint-git 关：全树 diff 段不编译，has_post 消费面消失。
        #[cfg(not(feature = "checkpoint-git"))]
        let _ = (
            has_post,
            declared,
            window_trees,
            target_meta,
            scan_target_hex,
            target_extra,
            reference_extra,
            window_extra_trees,
        );
        report
    }

    /// target..现状 全树 diff 中未声明路径的三分集合
    /// `(unchecked, unchecked_new, in_window)`：前两者 = target 与 reference
    /// （最新 begin tree）树态一致（偏离在 begin 后产生，trailing/外部不可
    /// 区分）——前者 target 已有该路径（恢复/覆盖历史态，可见性语义），
    /// 后者 target 没有（Added，restore 将物理擦除——「会话结束后新出现」
    /// 的外部文件保护面）；第三项 = target..reference 间**已偏离**的未声明
    /// 路径（BUG-20261120-044：单会话世界观 = 回退本意，但多会话共享索引
    /// 下产生者可以是其他会话——单列交调用方按窗口归因，归属其他会话时
    /// 补进波及面）。任何失败 = 空集（预检降级，不误报）。libgit2 借用
    /// 规则同 git_restore：先可变（现状 tree 写入）再拿 immutable Tree
    /// 句柄。`write_cur` 由调用方按根形态注入（主根 = write_current_tree、
    /// 扩展根 = write_extra_tree——扫描模式必须与根语义一致，统一围栏
    /// 批次 3）。
    #[cfg(feature = "checkpoint-git")]
    fn tree_diff_unchecked(
        repo: &mut git2::Repository,
        target_hex: &str,
        reference_hex: &str,
        declared: &std::collections::HashSet<String>,
        write_cur: &mut dyn FnMut(&mut git2::Repository) -> Result<String, String>,
    ) -> (Vec<String>, Vec<String>, Vec<String>) {
        let cur_hex = match (write_cur)(repo) {
            Ok(h) => h,
            Err(_) => return (Vec::new(), Vec::new(), Vec::new()),
        };
        let (Ok(target_oid), Ok(reference_oid), Ok(cur_oid)) = (
            git2::Oid::from_str(target_hex),
            git2::Oid::from_str(reference_hex),
            git2::Oid::from_str(&cur_hex),
        ) else {
            return (Vec::new(), Vec::new(), Vec::new());
        };
        let (Ok(target_tree), Ok(reference_tree), Ok(cur_tree)) = (
            repo.find_tree(target_oid),
            repo.find_tree(reference_oid),
            repo.find_tree(cur_oid),
        ) else {
            return (Vec::new(), Vec::new(), Vec::new());
        };
        let Ok(diff) = repo.diff_tree_to_tree(Some(&target_tree), Some(&cur_tree), None) else {
            return (Vec::new(), Vec::new(), Vec::new());
        };
        let mut out = Vec::new();
        let mut new_out = Vec::new();
        let mut in_window = Vec::new();
        for delta in diff.deltas() {
            let Some(p) = delta.new_file().path().or_else(|| delta.old_file().path()) else {
                continue;
            };
            let rel = p.to_string_lossy().to_string();
            if rel.split(['/', '\\']).any(|seg| seg == "..") || declared.contains(&rel) {
                continue;
            }
            let t_state = target_tree.get_path(p).map(|e| e.id()).ok();
            let r_state = reference_tree.get_path(p).map(|e| e.id()).ok();
            if t_state == r_state {
                // target 无 = restore 将按 Added **擦除**（子集单列进
                // new_out，供消费方按「空闲期诞生」收紧为默认拒绝）；
                // target 有 = 恢复/覆盖历史态（回退语义的自然延伸，
                // 保持既有可见性语义即可）。
                if t_state.is_none() {
                    new_out.push(rel);
                } else {
                    out.push(rel);
                }
            } else {
                // BUG-20261120-044：target..reference 间已偏离——单会话世
                // 界观 = 回退本意；多会话共享索引下产生者可以是其他会话
                // （其 exec 副作用不经 snapshot 声明，声明面波及收集不到）。
                // 单列交调用方按窗口归因。
                in_window.push(rel);
            }
        }
        (out, new_out, in_window)
    }

    /// BUG-20261120-044：in-window 未声明偏离的窗口归因。begin tree 是
    /// turn **开始**态——turn 的工作落在它与下一棵 begin tree 之间，故沿
    /// （target tree → 窗口内各 begin tree，turn 升序）逐对比较该路径状态，
    /// 第一对出现差异时把差异归属**前一棵树所属 turn 的执行窗口**，
    /// introducer = 前一棵树的归属会话（首对的前树 = target 条目，其窗口
    /// 即回退锚 turn 本身——target 通常就是发起会话的锚 turn begin 树）。
    /// 树不可解析（oid 失效/对象缺失）= 跳过该对且 prev 保持（blame-next：
    /// 差异落到下一对，宁可误闸 force 可过，不可漏闸静默碾）。返回 None =
    /// 全窗口树态一致或全部树不可解析——不归因不闸，保持既有 silent 语义。
    #[cfg(feature = "checkpoint-git")]
    fn attribute_window_change(
        repo: &git2::Repository,
        window: &[(Option<String>, String)],
        target_hex: &str,
        target_session: Option<&str>,
        rel: &str,
    ) -> Option<Option<String>> {
        let path = std::path::Path::new(rel);
        let state_of = |hex: &str| -> Option<Option<git2::Oid>> {
            let tree = repo.find_tree(git2::Oid::from_str(hex).ok()?).ok()?;
            Some(tree.get_path(path).ok().map(|e| e.id()))
        };
        let mut prev = target_hex.to_string();
        let mut prev_session = target_session.map(str::to_string);
        for (session, hex) in window {
            let (Some(a), Some(b)) = (state_of(&prev), state_of(hex)) else {
                continue; // 树不可解析：该对弃判，prev 保持
            };
            if a != b {
                return Some(prev_session);
            }
            prev = hex.clone();
            prev_session = session.clone();
        }
        None
    }

    /// 声明路径是否落在工作区内（git 影子树的覆盖范围）。相对路径恒在内；
    /// 绝对路径按词法前缀判（与 fs_watcher 同语义，不解析 symlink）。
    fn path_inside_root(&self, p: &str) -> bool {
        if p.contains("..") {
            return false; // 保守：视为界外走 JSON 内容路径
        }
        let abs = if Path::new(p).is_absolute() {
            PathBuf::from(p)
        } else {
            return true;
        };
        abs.starts_with(&self.root)
    }

    /// Restore the workspace to its state at the start of turn `from_turn`.
    /// Returns a [`RestoreReport`]（成功/失败分明，失败项带原因——此前
    /// (written, deleted) 两 vec 把失败静默吞掉，rewind 侧无条件盖
    /// 「applied」戳并摧毁 checkpoint，失败后无法重试）。
    ///
    /// 全局旧语义入口（无会话语境的调用方用这个）；会话级回退
    /// （rewind_from_cut）走 [`Self::restore_code_scoped`]。
    ///
    /// git 模式：target = 最新 `turn <= from_turn` 的影子 tree；对 target..现状
    /// 的真实 diff 逐文件恢复/删除——覆盖 shell 副作用（preview 声明之外的
    /// 文件）。工作区外的 hybrid 内容快照（files 里 content Some 的）在 tree
    /// 恢复后按 JSON 语义补写。
    pub async fn restore_code(&self, from_turn: usize) -> RestoreReport {
        self.restore_code_scoped(from_turn, None).await
    }

    /// [`Self::restore_code`] 的会话收窄版（BUG-20261124-001/002）：会话
    /// 归属 + begin 时序双闸——turn 序号是 loop 内存计数、重启归零，与盘上
    /// 跨重启存量的旧条目撞号；纯 turn 序判定会把别的世代/别的会话的旧树
    /// 选成回退目标（跨会话全树检出 = 碾掉兄弟会话工作区的危险面）、把别
    /// 的世代的 hybrid 快照当成本次回退窗口。收窄后：
    /// - 目标树 = 回退锚树（`rewind_anchor_entry` 单一真相源，与
    ///   `conflict_scan_scoped` 的 diff 基准同源）；
    /// - hybrid 收集与零条目判定只认「本会话、begin 不早于锚」的条目；
    /// - 其他会话的 hybrid 快照绝不回放（回放 = 碾兄弟会话工作区外文件）。
    ///
    /// 其余语义（git 全树 diff 恢复 / 失败分明 / 零条目诚实信号）与全局版
    /// 一致；`rewind_session = None` 时逐字节等于旧 `restore_code`。
    /// 回退窗口退役覆盖探针（BUG-20261217-017）：给定 jsonl 被回退行携带
    /// 的 checkpoint_turn 标记集，返回其中**仍有存活条目**（done ∪ cur
    /// 桶，会话收窄同 `restore_code_scoped`）的子集。缺席者 = 封印已随更
    /// 早回退退役（redo 不重建索引）或从未封印——该 turn 声明的路径无基
    /// 线可回滚，rewind 编排据此把回执诚实降级 partial（照盖「applied」
    /// 戳 = BUG-20261112-110 的部分形态：谎称全量回滚、实盘留孤儿修改态）。
    pub fn sealed_turns_present(
        &self,
        turns: &[usize],
        rewind_session: Option<&str>,
    ) -> std::collections::HashSet<usize> {
        let guard = self.inner.lock();
        turns
            .iter()
            .filter(|t| {
                guard
                    .done
                    .iter()
                    .chain(guard.cur.values())
                    .any(|c| c.turn == **t && !is_other_session(&c.session, rewind_session))
            })
            .copied()
            .collect()
    }

    pub async fn restore_code_scoped(
        &self,
        from_turn: usize,
        rewind_session: Option<&str>,
    ) -> RestoreReport {
        // ----：inner 锁内定 target tree + hybrid 集合，随即放锁 ----
        // 第三元 = 零条目信号（见 [`RestoreReport::no_checkpoint_from_turn`]）
        // ：收窄后的窗口里没有任何条目 = tree/hybrid 双双无源、本次调用什
        // 么都没做，回执必须诚实反映（不得谎称「applied」）。scoped 下其他
        // 会话的条目不再掩蔽本会话的零条目信号（BUG-20261112-110 语义的
        // 会话精确化）。
        let (target_hex, target_extra, hybrid, capture_failures, no_entries) = {
            let guard = self.inner.lock();
            let mut all: Vec<&Checkpoint> = guard.done.iter().collect();
            // cur 桶化——所有会话的进行中 turn 都参与全量收集。
            all.extend(guard.cur.values());
            all.sort_by_key(|c| c.turn);

            let scoped = rewind_session.is_some();
            let anchor = if scoped {
                rewind_anchor_entry(&all, from_turn, rewind_session)
            } else {
                None
            };
            let anchor_time = anchor.as_ref().and_then(checkpoint_begin_time);
            // 回退窗口成员 = 本会话、turn >= from_turn、begin 不早于锚
            // （含锚自身；时序不可解析降级放行）。
            let window_member = |c: &Checkpoint| -> bool {
                c.turn >= from_turn
                    && !is_other_session(&c.session, rewind_session)
                    && match (anchor_time, checkpoint_begin_time(c)) {
                        (Some(at), Some(ct)) => ct >= at,
                        _ => true,
                    }
            };

            // 窗口收窄后无任何条目 → no-op。
            if !all.iter().any(|c| window_member(c)) {
                (None, Vec::new(), Vec::new(), Vec::new(), true)
            } else {
                // 统一围栏批次 3：扩展根恢复基线 = 提供主 tree 的**同一
                // 条目**的 extra_trees（scoped = 锚；global = from_turn 前
                // 最近带 tree 条目）。该条目缺某根条目 = 该根当时未捕获
                // （未配置/捕获失败）→ restore 跳过该根（无基线；预检侧
                // 对齐跳过）。
                let (target, target_extra) = if scoped {
                    match anchor.as_ref() {
                        Some(a) => (a.tree.clone(), a.extra_trees.clone()),
                        None => (None, Vec::new()),
                    }
                } else {
                    match all
                        .iter()
                        .filter(|c| c.turn <= from_turn)
                        .rev()
                        .find(|c| c.tree.is_some())
                    {
                        Some(c) => (c.tree.clone(), c.extra_trees.clone()),
                        None => (None, Vec::new()),
                    }
                };
                // hybrid：工作区外的内容快照（git 模式才可能产生；earliest wins
                // 同 JSON 模式）。in-root None = 「tree 负责」的跳过条件有两个
                // 触发面：**当前是 git 模式**（tree 恢复接手），或**该记录本身
                // 是 git 时代**（c.tree.is_some()——跨模式安全：.git 消失后以
                // JSON 形态加载 git 时代的索引，绝不能按 JSON 语义误删）。
                // 纯 JSON 时代记录（tree=None）维持原语义：None = 不存在须删除。
                let git_mode = self.git_backend().is_some();
                let mut hybrid: Vec<(String, Option<String>)> = Vec::new();
                // 快照捕获失败集（BUG-20261117-058）：content=None 且声明
                // 是 Modify/Delete = 基线读取失败（非 UTF-8 / 文件被锁 /
                // 权限拒绝），不是「文件本不存在」（那是 Create 的 None
                // 语义）。落删除臂会把现存文件整删=数据毁坏；诚实进
                // failures、文件保持现状（基线从未捕获，无从恢复）。
                // 先占 hybrid_seen 槽：同路径更晚 turn 的成功捕获不得回填
                // （那是 mid-turn 内容冒充最早基线——BUG-20261110-047 同族）。
                let mut capture_failures: Vec<(String, String)> = Vec::new();
                // 最早基线去重走 comparable 形态（BUG-20261110-047，与快照
                // 侧 seen 同款归一）——形态变体不归一会漏去重，mid-turn 内
                // 容覆盖 turn-start 基线。
                let mut hybrid_seen: HashSet<String> = HashSet::new();
                for c in all.iter().filter(|c| window_member(c)) {
                    for f in &c.files {
                        if (git_mode || c.tree.is_some())
                            && f.content.is_none()
                            && self.path_inside_root(&f.path)
                        {
                            continue; // 工作区内 None → tree 负责（或诚实 no-op）
                        }
                        if f.content.is_none()
                            && !matches!(f.kind, None | Some(FileChangeKind::Create))
                        {
                            // 旧 JSON 条目 kind=None 不可归属，维持旧删除
                            // 语义（serde default 兼容；破坏性面已随新快照
                            // 携带 kind 起对未来闭合）。
                            if hybrid_seen.insert(self.comparable_path_form(&f.path)) {
                                capture_failures.push((
                                    f.path.clone(),
                                    "基线内容不可读（非 UTF-8 或读取失败），无法恢复，文件保持现状"
                                        .to_string(),
                                ));
                            }
                            continue;
                        }
                        if !hybrid_seen.insert(self.comparable_path_form(&f.path)) {
                            continue;
                        }
                        hybrid.push((f.path.clone(), f.content.clone()));
                    }
                }
                (target, target_extra, hybrid, capture_failures, false)
            }
        };

        let Some(target_hex) = target_hex else {
            // 无 tree 可退（纯 JSON 老会话 / from_turn 之前无 git turn / 零条
            // 目）——只做 hybrid 部分（等价 JSON 行为），tree 段跳过。零条目
            // 时 hybrid 恒空（无源），报告带信号位，调用方诚实化回执。
            let mut report = self.hybrid_restore(hybrid).await;
            report.no_checkpoint_from_turn = no_entries;
            report.failures.extend(capture_failures);
            return report;
        };

        // ----：repo 锁内做 tree diff + checkout，随即放锁 ----
        // BUG-20261207-001：git 段守卫 offload——含首次 git_backend() 装配
        // 期 heal（remove_file_retry 睡眠退避）与 git2 同步 checkout，
        // 本 fn 在 async loop worker 上直跑。
        #[cfg(feature = "checkpoint-git")]
        let mut result = nemesis_utils::blocking::run_off_worker(|| match self.git_backend() {
            Some(gb) => {
                // （BUG-20261119-205）：持 op_lock——git_restore 内部
                // write_current_tree + checkout_tree 与并发会话 begin 的
                // index 写入/文件哈希必须互斥，否则撕裂 begin 树 / index
                // lock 竞态。
                let _op = gb.op_lock.lock();
                let mut r = match gb.open() {
                    Ok(mut repo) => Self::git_restore(&self.root, &mut repo, &target_hex),
                    Err(e) => {
                        // 跨模式（会话曾以 git 模式记录，现.git 消失回落 JSON）：tree
                        // 段跳过，工作区内的恢复是诚实 no-op（绝无误删）。
                        warn!(
                            "[checkpoint] 目标 tree {target_hex} 存在但影子库不可用，跳过工作区内恢复: {e}"
                        );
                        RestoreReport::default()
                    }
                };
                // 统一围栏批次 3：扩展根逐根恢复（同一 op_lock 持有段内；
                // xroots 复用主 op_lock，restore_one_extra_tree 不自取）。
                // 与主影子库可用性**解耦**——xroots 库自持（不写 alternates、
                // 不依赖主库对象），主库 open 失败不得连坐健康的扩展根
                // （旧形态嵌在 open 成功分支内 = 主库坏则扩展根静默跳过）。
                // 根消失 / 影子库不可用 / 逐文件失败 → failures 诚实，不静默。
                for snap in &target_extra {
                    match Self::restore_one_extra_tree(self, &snap.root, &snap.tree) {
                        Ok(one) => r.merge(one),
                        Err(e) => r.failures.push((snap.root.clone(), e)),
                    }
                }
                r
            }
            None => {
                warn!(
                    "[checkpoint] 目标 tree {target_hex} 存在但影子库不可用（JSON 形态），跳过工作区内恢复"
                );
                let mut r = RestoreReport::default();
                // 跨模式回落下扩展根同样无从恢复（无 git 后端 = 无 op_lock
                // 可依）——逐根诚实进 failures，不静默。纯 JSON 会话的条目
                // extra_trees 恒空，零影响。
                for snap in &target_extra {
                    r.failures.push((
                        snap.root.clone(),
                        "扩展根恢复跳过：影子库后端不可用（JSON 形态）".to_string(),
                    ));
                }
                r
            }
        });
        // checkpoint-git 关：git 时代索引（tree Some）诚实 no-op，不误删。
        #[cfg(not(feature = "checkpoint-git"))]
        let mut result: RestoreReport = {
            let _ = &target_extra;
            warn!(
                "[checkpoint] 目标 tree {target_hex} 存在但影子库未编译（checkpoint-git 关），跳过工作区内恢复"
            );
            RestoreReport::default()
        };

        // ----：hybrid 工作区外内容恢复 ----
        let hw = self.hybrid_restore(hybrid).await;
        result.merge(hw);
        result.failures.extend(capture_failures);
        result
    }

    /// JSON 语义的内容恢复（git 模式下仅工作区外路径走这里）。
    /// 失败项进 `failures`（带原因），不再 `is_ok()` 静默吞。
    async fn hybrid_restore(&self, hybrid: Vec<(String, Option<String>)>) -> RestoreReport {
        let mut report = RestoreReport::default();
        for (path, content) in hybrid {
            let Some(abs) = self.safe_path(&path) else {
                continue;
            };
            match content {
                None => {
                    // async 删除臂换 spawn_blocking +
                    // fsutil 韧性包装（同步退避重试不堵 runtime；NotFound 语义
                    // 保留——retry 包装对 NotFound 返 Ok，先探存在性分开
                    // 「快照本就记录不存在」与「真删了」）。
                    let existed = abs.exists();
                    let rm = tokio::task::spawn_blocking(move || {
                        nemesis_utils::fsutil::remove_file_retry(&abs)
                    })
                    .await;
                    match rm {
                        Ok(Ok(())) if existed => report.deleted.push(path),
                        Ok(Ok(())) => {} // NotFound = 快照也记录它不存在，恢复语义已达成
                        Ok(Err(e)) => report.failures.push((path, e.to_string())),
                        Err(e) => report.failures.push((path, format!("删除任务失败: {e}"))),
                    }
                }
                Some(body) => {
                    if let Some(parent) = abs.parent() {
                        let _ = tokio::fs::create_dir_all(parent).await;
                    }
                    // BUG-20261218-013：恢复臂改原子写（同文件 persist 先例；
                    // write_file_atomic_async unix 侧保留既有文件权限）——
                    // 裸写撕裂 = 用户文件半新半旧静默落盘。
                    match nemesis_utils::write_file_atomic_async(&abs, body.as_bytes(), 0o644).await
                    {
                        Ok(()) => report.written.push(path),
                        Err(e) => report.failures.push((path, e)),
                    }
                }
            }
        }
        report
    }

    /// Metadata for all checkpoints (oldest turn first), for the rewind picker.
    pub fn list_meta(&self) -> Vec<CheckpointMeta> {
        let guard = self.inner.lock();
        let mut all: Vec<&Checkpoint> = guard.done.iter().collect();
        // cur 桶化——所有会话的进行中 turn 都参与全量收集。
        all.extend(guard.cur.values());
        all.sort_by_key(|c| c.turn);
        all.into_iter()
            .map(|c| {
                // 老 JSON 无 paths 字段 → 回退 files 的路径（serde default 空 vec）。
                let paths = if c.paths.is_empty() {
                    c.files.iter().map(|f| f.path.clone()).collect()
                } else {
                    c.paths.clone()
                };
                CheckpointMeta {
                    turn: c.turn,
                    time: c.time.clone(),
                    prompt: c.prompt.clone(),
                    paths,
                    session: c.session.clone(),
                }
            })
            .collect()
    }

    /// Discard checkpoints at or after `from_turn` (a conversation rewind removes
    /// those future turns, so their snapshots must not remain/collide).
    ///
    /// git 模式：只清 JSON 索引（v1 不做影子库对象 gc——模块文档诚实边界）。
    pub fn truncate_from(&self, from_turn: usize) {
        self.truncate_from_scoped(from_turn, None);
    }

    /// 会话收窄版截断——只清「本会话」的 turn ≥ from_turn 条目（含落
    /// 盘 turn-N.json）。turn 序号是 loop 全局的，而 `sessions.rewind_to_message`
    /// 是会话级 API：无收窄的全局截断会把并发会话的回退历史整段清掉，永久
    /// 摧毁其 rewind/redo 能力。`rewind_session = None` = 不收窄（旧全局语义，
    /// 测试与兼容路径沿用）。
    ///
    /// 磁盘镜像判定：读 turn-N.json 解析 session 与内存 retain 同判定；解析
    /// 失败 = 不可归属 = 按本会话处理（删——与内存侧 None 语义一致）。
    pub fn truncate_from_scoped(&self, from_turn: usize, rewind_session: Option<&str>) {
        {
            let mut guard = self.inner.lock();
            // 保留：旧 turn（< from_turn）∪ 其他会话条目；清：本会话 turn ≥
            // from_turn。：cur 桶化——逐桶同判定，只清「本会话」的进行中
            // 桶（其他会话的 cur 连同其去重集原位不动）。
            guard
                .done
                .retain(|c| c.turn < from_turn || is_other_session(&c.session, rewind_session));
            let stale: Vec<Option<String>> = guard
                .cur
                .iter()
                .filter(|(_, c)| {
                    c.turn >= from_turn && !is_other_session(&c.session, rewind_session)
                })
                .map(|(k, _)| k.clone())
                .collect();
            for k in stale {
                guard.cur.remove(&k);
                guard.seen.remove(&k);
            }
        }
        if let Some(dir) = &self.dir
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            for ent in entries.flatten() {
                let name = ent.file_name().to_string_lossy().to_string();
                if let Some(rest) = name
                    .strip_prefix("turn-")
                    .and_then(|s| s.strip_suffix(".json"))
                    && let Ok(t) = rest.parse::<usize>()
                    && t >= from_turn
                    && !persisted_checkpoint_belongs_to_other_session(&ent.path(), rewind_session)
                {
                    // 裸单发 remove + `let _` 吞错——Windows
                    // 上刚落盘的 turn 镜像被 Defender/索引器瞬时持句是常态
                    // （fsutil 模块头注记的 CI 实证教训），删除静默失败后
                    // `load()` 重启回载会把**已回退的 turn 复活**进索引：
                    // redo 陈旧性守卫被幻影 tree 永久误杀、回退选择器出幻
                    // 影条目、后续冲突预检对已回滚盘面假阳性逼 force。走
                    // 韧性重试；耗尽才 warn 留痕（诚实可见，不伪装成功）。
                    if let Err(e) = nemesis_utils::fsutil::remove_file_retry(ent.path()) {
                        tracing::warn!(
                            file = %ent.path().display(),
                            error = %e,
                            "[checkpoint] turn 镜像删除重试耗尽（重启后 load 将复活已回退 turn，redo 守卫失效/选择器幻影）: turn-{t}"
                        );
                    }
                }
            }
        }
        // truncate 后触发 gc。未装配/未启用
        // （默认态）= gc_now 首行诚实跳过，零触碰；启用时同步执行（git 重
        // 建典型毫秒级增量拷贝，且 rewind 本身是低频显式维护操作），失败
        // 零破坏、不影响 rewind 返回值。
        self.gc_now();
    }

    /// 当前最新影子 tree（done+cur 按 turn 排序，最后一个带 tree 的）。
    /// 消息级回退在截断 checkpoint 索引**前**记录 redo 前向恢复目标用。
    pub fn latest_tree_hex(&self) -> Option<String> {
        self.tree_hex_at_or_before(usize::MAX)
    }

    /// `turn < from_turn` 里最后一个带 tree 的 checkpoint 的影子 tree。
    /// 即 `truncate_from(from_turn)` 之后索引里剩下的最新 tree——redo 的
    /// 陈旧性守卫基线（期间任何新 turn 都会改变它）。
    pub fn tree_hex_before(&self, from_turn: usize) -> Option<String> {
        self.tree_hex_at_or_before(from_turn.saturating_sub(1))
    }

    /// redo：rewind 时刻的**实时**影子 tree。与 `latest_tree_hex` 的差
    /// 别：begin 树是各 turn 开始时写的——最后一个 turn 的变更（含 shell
    /// 副作用）不在任何 begin 树里，redo 的前向恢复目标必须是 rewind 时刻
    /// 的实况，否则 redo 后文件停在「最后 turn 开始前」，与已回填的对话行
    /// 不一致。JSON 形态返回 None（redo 文件步诚实跳过，语义不变）。
    #[cfg(feature = "checkpoint-git")]
    pub fn current_tree_hex(&self) -> Option<String> {
        let gb = self.git_backend()?;
        // （BUG-20261119-205）：持 op_lock——与 begin/restore 的 index 写入
        // 互斥（redo 采集实时树与并发 turn begin 同窗并发是常态序列）。
        let _op = gb.op_lock.lock();
        match gb
            .open()
            .and_then(|mut repo| Self::write_current_tree(&mut repo))
        {
            Ok(h) => Some(h),
            Err(e) => {
                warn!("[checkpoint] 实时影子 tree 写入失败（redo 前向恢复降级到 begin 树）: {e}");
                None
            }
        }
    }

    /// checkpoint-git 关：JSON 形态语义——恒 None（redo 文件步诚实跳过）。
    #[cfg(not(feature = "checkpoint-git"))]
    pub fn current_tree_hex(&self) -> Option<String> {
        None
    }

    /// 共享实现：`turn <= bound` 里最后一个带 tree 的。
    fn tree_hex_at_or_before(&self, bound: usize) -> Option<String> {
        let guard = self.inner.lock();
        let mut all: Vec<&Checkpoint> = guard.done.iter().collect();
        // cur 桶化——所有会话的进行中 turn 都参与全量收集。
        all.extend(guard.cur.values());
        all.sort_by_key(|c| c.turn);
        all.into_iter()
            .filter(|c| c.turn <= bound)
            .filter_map(|c| c.tree.clone())
            .next_back()
    }

    /// 会话收窄变体：`turn <= bound` 里「本会话（或 None 归属）条目」的
    /// 最后一个带 tree 的。redo 陈旧性守卫的基线口径——其他会话在
    /// undo 之后新 begin 的 turn（树 = 其 begin 时刻盘面，与 undo 滚回后
    /// 的全局盘面几乎必然不同）不得击穿本会话的 redo 能力；它们的盘面
    /// 波及由 redo 冲突预检（`conflict_scan_since_tree`）按路径级 diff
    /// 拦截（检出即 blocked/force，条目还栈可重试）。None 归属条目
    /// （旧数据/测试直构造）按「不可归属不惩罚」并入任何 scope。
    pub fn tree_hex_at_or_before_scoped(
        &self,
        bound: usize,
        session: Option<&str>,
    ) -> Option<String> {
        let guard = self.inner.lock();
        let mut all: Vec<&Checkpoint> = guard.done.iter().collect();
        all.extend(guard.cur.values());
        all.sort_by_key(|c| c.turn);
        all.into_iter()
            .filter(|c| c.turn <= bound)
            .filter(|c| match (&c.session, session) {
                (Some(s), Some(cur)) => s == cur,
                _ => true,
            })
            .filter_map(|c| c.tree.clone())
            .next_back()
    }

    /// [`Self::latest_tree_hex`] 的会话收窄版（redo 守卫基线专用，见
    /// [`Self::tree_hex_at_or_before_scoped`]）。
    pub fn latest_tree_hex_scoped(&self, session: Option<&str>) -> Option<String> {
        self.tree_hex_at_or_before_scoped(usize::MAX, session)
    }

    /// 把工作区文件恢复到**指定影子 tree**（绕过 JSON 索引——
    /// `truncate_from` 可能已把对应 turn 从索引清掉，但影子库对象 v1 不
    /// gc，tree 仍然有效）。仅 git 形态；JSON 形态诚实报错（无 tree 可
    /// 言）。只覆盖工作区内（tree 覆盖范围）；工作区外的 hybrid 内容快照
    /// 不参与（redo 诚实边界）。
    #[cfg(feature = "checkpoint-git")]
    pub fn restore_to_tree(&self, tree_hex: &str) -> Result<RestoreReport, String> {
        let Some(gb) = self.git_backend() else {
            return Err("影子库不可用（JSON 形态），无法按 tree 恢复文件".to_string());
        };
        let _op = gb.op_lock.lock();
        let mut repo = gb.open()?;
        Ok(Self::git_restore(&self.root, &mut repo, tree_hex))
    }

    /// checkpoint-git 关：诚实报未编译（无 tree 可言）。
    #[cfg(not(feature = "checkpoint-git"))]
    pub fn restore_to_tree(&self, _tree_hex: &str) -> Result<RestoreReport, String> {
        Err("影子库未编译（checkpoint-git 关），无法按 tree 恢复文件".to_string())
    }

    /// 以指定基线 tree 为参照的盘面漂移扫描（redo
    /// 冲突预检）。undo→redo 窗口内的**外部改动**（IDE 手改等）不产生新
    /// checkpoint turn——行数/行身份/tree 基线三守卫全盲（守卫 2 只看索引
    /// 最新 tree，而 undo 已把目标区间从索引截掉）；本扫描 diff 基线 tree
    /// （undo 时刻的实时影子 tree = redo stack 的 forward_tree）vs 当前
    /// 盘面，漂移路径即 redo restore_to_tree 将碾掉的面（含 restore 对
    /// Added 路径的删除——外部新建文件同样被清）。
    ///
    /// 返回 `Some(漂移路径清单)`（排序去重）；`None` = 扫描不可用（JSON
    /// 形态 / 基线 tree 不可达 / tree 写入失败）——调用方诚实跳过预检，
    /// 与既有 best-effort 守卫同语义（redo 本就带 file_restore 不完整注记）。
    #[cfg(feature = "checkpoint-git")]
    pub fn conflict_scan_since_tree(&self, base_tree_hex: &str) -> Option<Vec<String>> {
        let gb = self.git_backend()?;
        let _op = gb.op_lock.lock();
        let mut repo = gb.open().ok()?;
        // git2 借用纪律（同 git_restore）：先做可变操作（index 写入），
        // 再拿 immutable 的 Tree 句柄——Tree 借用 repo，顺序不能反。
        let cur_hex = Self::write_current_tree(&mut repo).ok()?;
        let base_oid = git2::Oid::from_str(base_tree_hex).ok()?;
        let base_tree = repo.find_tree(base_oid).ok()?;
        let cur_oid = git2::Oid::from_str(&cur_hex).ok()?;
        let cur_tree = repo.find_tree(cur_oid).ok()?;
        let diff = repo
            .diff_tree_to_tree(Some(&base_tree), Some(&cur_tree), None)
            .ok()?;
        // 新旧两侧路径都收：Added 只有 new、Deleted 只有 old、Modified 双侧
        // 同名。BTreeSet 排序去重，回执稳定。
        let mut paths = std::collections::BTreeSet::new();
        for delta in diff.deltas() {
            if let Some(p) = delta.new_file().path() {
                paths.insert(p.to_string_lossy().to_string());
            }
            if let Some(p) = delta.old_file().path() {
                paths.insert(p.to_string_lossy().to_string());
            }
        }
        Some(paths.into_iter().collect())
    }

    /// checkpoint-git 关：JSON 形态无 tree——诚实返回 None（预检跳过）。
    #[cfg(not(feature = "checkpoint-git"))]
    pub fn conflict_scan_since_tree(&self, _base_tree_hex: &str) -> Option<Vec<String>> {
        None
    }

    /// 工作区根（`session_file_diff` 读现盘文件用——checkpoint 的
    /// root 即 AgentLoop 装配时的工作区根）。
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }

    /// 纯字符串路径归一（零 IO）：剥 Windows verbose 前缀（`\\?\UNC\` →
    /// `//` 保 UNC 绝对性；`\\?\` 直剥）、反斜杠 → 正斜杠、剥前导 `./`、
    /// 去尾 `/`。
    ///
    /// BUG-20261224-013：分隔符折叠与 verbatim 剥除是 **Windows 语义**
    /// （与 image_path_detector::dedup_key 同款平台闸）。POSIX 下 `\` 是
    /// 合法文件名字符，无条件折叠会把单组件字面名拼成假路径边界——
    /// `foo\bar`（单组件文件）撞真文件 `foo/bar` 的 dedup 键 → 基线冒充
    /// （047 家族形态变体）；`<root>\..\x` 字面单组件（实为界外文件）被
    /// 词法剥根吐出 Some("../x")，违反界外→None 契约。POSIX 侧逐字保留，
    /// 仅做跨平台等价的正斜杠形态微归一（前导 `./` 与尾 `/`——两者在
    /// POSIX 也是真分隔符语义）。
    fn norm_path_form(p: &str) -> String {
        #[cfg(windows)]
        {
            let s = if let Some(rest) = p.strip_prefix(r"\\?\UNC\") {
                format!("//{rest}")
            } else if let Some(rest) = p.strip_prefix(r"\\?\") {
                rest.to_string()
            } else {
                p.to_string()
            };
            let s = s.replace('\\', "/");
            let s = s.strip_prefix("./").unwrap_or(&s).to_string();
            s.trim_end_matches('/').to_string()
        }
        #[cfg(not(windows))]
        {
            let s = p.strip_prefix("./").unwrap_or(p);
            s.trim_end_matches('/').to_string()
        }
    }

    fn is_windows_abs(p: &str) -> bool {
        let b = p.as_bytes();
        b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic()
    }

    /// 树接口路径归一（单一入口，会话 diff / 预检
    /// 排除集共用）：任意调用方/声明形态 → 影子库 repo 相对路径（正斜杠）。
    /// 影子 tree 条目是 `add_all` 工作区扫描产物（repo 相对），而声明侧存
    /// 工具入参逐字串（常态绝对路径）——不归一直接喂树接口必错位。工作区
    /// 内绝对路径剥根：先词法剥，失败再双方 canonicalize（8.3 短名 / 大小
    /// 写 / `\\?\` 形态差异兜底，已删文件此路不可达）；相对输入原样归一；
    /// 界外 / 无法确定 → None（消费方按 hybrid/raw 兜底，绝不猜）。
    ///
    /// BUG-20261224-011：`..` 形态声明路径先 FS 级解析到实际落点再求 rel
    /// （相对输入先 join root——canonicalize 对相对路径按进程 CWD 展开），
    /// 同物异形声明（`sub/../x.txt` 与 `x.txt`）归一进同一 dedup 键；旧
    /// 一刀切 None → 形态变体绕过 hybrid_seen 去重，mid-turn 内容冒充最早
    /// 基线（BUG-20261110-047 同族复发窗）。解析仍含 `..`（越根悬空）维持
    /// 旧保守 None（与 path_inside_root 同语义）。
    pub(crate) fn repo_relative_path(&self, path: &str) -> Option<String> {
        let path: String = if path.contains("..") {
            let joined = if Path::new(path).is_absolute() {
                std::path::PathBuf::from(path)
            } else {
                self.root.join(path)
            };
            let resolved = nemesis_path::paths::canonicalize_for_compare(&joined);
            if resolved
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return None; // 解析后仍越根悬空：保守拒绝（旧语义）
            }
            resolved.to_string_lossy().into_owned()
        } else {
            path.to_string()
        };
        let norm = Self::norm_path_form(&path);
        if !norm.is_empty() && !norm.starts_with('/') && !Self::is_windows_abs(&norm) {
            return Some(norm); // 相对输入
        }
        // 绝对：词法剥根。
        let root_norm = Self::norm_path_form(&self.root.to_string_lossy());
        let prefix = format!("{root_norm}/");
        if let Some(rest) = norm.strip_prefix(&prefix) {
            if rest.is_empty() {
                return None; // path == root 本身
            }
            return Some(rest.to_string());
        }
        // 词法形态不齐（8.3 短名 / 大小写 / `\\?\` 差异）：canonicalize
        // 双方兜底（要求文件当前在盘）。
        let file = std::fs::canonicalize(path).ok()?;
        let root_c = std::fs::canonicalize(&self.root).ok()?;
        let rel = file.strip_prefix(&root_c).ok()?;
        if rel.as_os_str().is_empty() {
            return None;
        }
        Some(Self::norm_path_form(&rel.to_string_lossy()))
    }

    /// `base_for_path` 的可比形态：工作区内 → `rel:<repo 相对>`；界外/
    /// 不可定 → `raw:<字符串归一形态>`。声明侧与查询侧同函数归一，形态差
    /// 异（绝对 vs 相对、分隔符、`\\?\`）不再造成索引漏匹配。pub(crate)：
    /// turn 投影（drain_turn_file_changes 的去重键）与冲突预检收集键共用。
    ///
    /// BUG-20261225-007：Windows 卷大小写不敏感，大小写变体声明是同一
    /// 文件——键必须折叠，否则第二变体 mid-turn 内容冒充第二份基线（047
    /// 同族，restore 后写覆盖先写）。仅折叠 identity 键，`repo_relative_path`
    /// 原值不动（IO/树接口要真实大小写）。POSIX 大小写敏感，不折叠。
    pub(crate) fn comparable_path_form(&self, p: &str) -> String {
        let key = match self.repo_relative_path(p) {
            Some(rel) => format!("rel:{rel}"),
            None => format!("raw:{}", Self::norm_path_form(p)),
        };
        if cfg!(windows) {
            key.to_lowercase()
        } else {
            key
        }
    }

    /// 某文件的最早基线锚——索引里（done 按 turn 序 + cur）第一个
    /// 声明过该文件的条目（`paths` 命中或 `files` 含该路径；后者兼容
    /// 之前没有 `paths` 字段的老 JSON 条目）。
    ///
    /// 诚实边界：索引是 store 全局的（跨会话共享）——多会话共改同一文件
    /// 时基线可能取自更早会话的 turn（消费方 session_file_diff 以此为
    /// 「最早已知 pre-edit 态」语义）。
    pub fn base_for_path(&self, path: &str) -> Option<CheckpointBase> {
        // 声明侧存工具入参逐字串（常态绝对路径），查询
        // 侧形态任意——双侧 comparable 归一后再匹配，形态差异不再漏命中。
        let target = self.comparable_path_form(path);
        let guard = self.inner.lock();
        let mut all: Vec<&Checkpoint> = guard.done.iter().collect();
        // cur 桶化——所有会话的进行中 turn 都参与全量收集。
        all.extend(guard.cur.values());
        all.sort_by_key(|c| c.turn);
        all.into_iter()
            .find(|c| {
                c.paths
                    .iter()
                    .any(|p| self.comparable_path_form(p) == target)
                    || c.files
                        .iter()
                        .any(|f| self.comparable_path_form(&f.path) == target)
            })
            .map(|c| CheckpointBase {
                turn: c.turn,
                tree: c.tree.clone(),
                content: c
                    .files
                    .iter()
                    .find(|f| self.comparable_path_form(&f.path) == target)
                    .and_then(|f| f.content.clone()),
            })
    }

    /// 从影子 tree 读单文件内容（git 形态专用）。文件不在 tree 里 →
    /// `Ok(None)`（基线时刻尚不存在=新增文件语义）；真实 git 错误 → Err。
    #[cfg(feature = "checkpoint-git")]
    pub fn read_file_from_tree(
        &self,
        tree_hex: &str,
        path: &str,
    ) -> Result<Option<String>, String> {
        let Some(gb) = self.git_backend() else {
            return Err("影子库不可用（JSON 形态），无法按 tree 读文件".to_string());
        };
        let _op = gb.op_lock.lock();
        let repo = gb.open()?;
        let oid = git2::Oid::from_str(tree_hex).map_err(|e| format!("tree hex 解析失败: {e}"))?;
        let tree = repo
            .find_tree(oid)
            .map_err(|e| format!("tree 查找失败: {e}"))?;
        match tree.get_path(std::path::Path::new(path)) {
            Ok(entry) => {
                let blob = repo
                    .find_blob(entry.id())
                    .map_err(|e| format!("blob 读取失败: {e}"))?;
                Ok(Some(String::from_utf8_lossy(blob.content()).into_owned()))
            }
            Err(e) if e.code() == git2::ErrorCode::NotFound => Ok(None),
            Err(e) => Err(format!("tree 内路径查找失败: {e}")),
        }
    }

    /// checkpoint-git 关：诚实报未编译。
    #[cfg(not(feature = "checkpoint-git"))]
    pub fn read_file_from_tree(
        &self,
        _tree_hex: &str,
        _path: &str,
    ) -> Result<Option<String>, String> {
        Err("影子库未编译（checkpoint-git 关），无法按 tree 读文件".to_string())
    }

    fn persist(&self, cp: &Checkpoint) {
        let Some(dir) = &self.dir else { return };
        let bytes = match serde_json::to_vec_pretty(cp) {
            Ok(b) => b,
            Err(_) => return,
        };
        if std::fs::create_dir_all(dir).is_err() {
            return;
        }
        let path = dir.join(format!("turn-{}.json", cp.turn));
        // 改原子写。此前裸 std::fs::write 直写目标——崩溃/
        // 断电落在写中 → 半截 JSON，且 turn-N.json 每 turn 被 snapshot/seal
        // 多次覆写，撕裂毁掉的是先前已落盘的好镜像。重启后 load 解析失败
        // 静默跳过 → rewind 选择器丢条目、tree 基线/封印指纹消失（冲突预检
        // 对该 turn 致盲）、redo 陈旧性守卫基线漂移。同 crate 的
        // loop_continuation 同族先例；write_file_atomic 的临时名
        // `.tmp-*` 无.json 扩展名，load/truncate 的 turn-*.json 扫描天然
        // 无视崩溃残留。
        if let Err(e) = nemesis_utils::write_file_atomic(&path.to_string_lossy(), &bytes, 0o600) {
            warn!(
                turn = cp.turn,
                error = %e,
                "[checkpoint] turn 镜像落盘失败（重启后该 turn 的回退条目/封印指纹将丢失）"
            );
        }
    }

    /// Resolve `p` against the workspace root, rejecting `..` traversal
    /// escapes.
    ///
    /// SAN-10 复核结论：**刻意不做工作区边界校验**。 hybrid
    /// 是已验收的既定设计（`git_mode_hybrid_restores_out_of_workspace_paths`）：
    /// `restrict=false` 部署下声明式工具合法写工作区外文件，undo 必须能回滚
    /// 它们（否则 rewind 诚实性破产）。快照路径只能经 live 安全审批过的工具
    /// 调用进入 checkpoint；restore 只是重放。checkpoint 存储本身即 restore
    /// 的信任锚（能篡改它的人早已能改写任意快照内容），边界拦不住新增威胁
    /// 反而砍掉合法功能。
    ///
    /// BUG-20261224-011：含 `..` 的声明路径不再一刀切 None——声明式工具
    /// （write/edit 族按 039 契约声明裸 args 路径）完全可能以 `sub/../x.txt`
    /// 形态触碰真实文件，execute 侧经 canonicalize_for_compare 归一后正常
    /// 落盘；快照/还原侧旧一刀切 None → 基线读不到（capture_failures）或
    /// 还原 IO 静默跳过。现 FS 级解析到实际落点再 IO（相对输入先 join
    /// root——canonicalize 对相对路径按进程 CWD 展开，工作区相对声明必须
    /// 锚定 root）；解析结果仍含 `..`（越根悬空，如 `../..`）维持旧保守
    /// None。与 SAN-10 结论不冲突：不新增边界校验，只是把 IO 目标对齐到
    /// 工具真正触碰的文件。
    fn safe_path(&self, p: &str) -> Option<PathBuf> {
        let path = if p.contains("..") {
            let joined = if Path::new(p).is_absolute() {
                PathBuf::from(p)
            } else {
                self.root.join(p)
            };
            let resolved = nemesis_path::paths::canonicalize_for_compare(&joined);
            if resolved
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return None; // 解析后仍越根悬空：保守拒绝（旧语义）
            }
            resolved
        } else {
            PathBuf::from(p)
        };
        let abs = if path.is_absolute() {
            path
        } else {
            self.root.join(path)
        };
        Some(abs)
    }
}

#[cfg(test)]
mod tests;

// persist 原子写 + load 损坏镜像 loud 留痕
// 回归锁（同族先例形态）。
#[cfg(test)]
mod r43_tests;

// 独立测试文件挂载（声明式，无内联测试）。
#[cfg(test)]
mod s9_tests;

// (devtool-upgrade): git 影子库双形态回归（验收）。
#[cfg(all(test, feature = "checkpoint-git"))]
mod d2_tests;

// (devtool-upgrade): tree 查询 + restore_to_tree（消息级回退
// redo 的文件原语）测试。
#[cfg(all(test, feature = "checkpoint-git"))]
mod e3_tests;

// (devtool-upgrade): base_for_path + read_file_from_tree（会话级
// diff 查看器的基线原语）测试。
#[cfg(all(test, feature = "checkpoint-git"))]
mod m3_tests;

// 覆盖率补充批次：影子库失败回落 / alternates 降级 / restore_to_tree 坏
// hex / checkout·删除失败面 / read_file_from_tree 错误面 / hybrid 失败 /
// 影子库外力消失降级。
#[cfg(all(test, feature = "checkpoint-git"))]
mod cov_tests;

// turn 收尾封印（after 指纹）+ 冲突预检
// （last-declared 规则）+ 影子库自愈（幂等清扫）测试。
#[cfg(all(test, feature = "checkpoint-git"))]
mod p20_tests;

// 交付分支捕获 / patch 重算 / 列举 + 分支名校验
// 测试。
#[cfg(all(test, feature = "checkpoint-git"))]
mod p4_tests;

// checkpoint gc 回归（保留集纯函数 / JSON 形态
// 清扫 / git 重建式 gc + extras + 交付 refs 存活 + 零触碰；git 臂在文件内
// 自挂 feature 守卫）。
#[cfg(test)]
mod gc_tests;

// 影子库常驻 git2::Repository 持有扫描目标项目 pack 句柄
// （Windows mmap 锁 → 项目无法删除）复现/回归锁（Windows-only 语义在
// 文件内自挂 cfg(windows)）。
#[cfg(all(test, windows, feature = "checkpoint-git"))]
mod pack_lock_tests;

// BUG-20261119-205 回归锁：影子库 git 操作 op_lock 串行契约——四处漏接
// （begin/restore_code/current_tree_hex/conflict_scan_scoped 全树补充）
// 阻塞探测 + gc 重建全程持锁 + 并发 begin 无 index.lock 竞态败者。
#[cfg(all(test, feature = "checkpoint-git"))]
mod op_lock_tests;

// BUG-20261124-001/002 回归锁：跨世代 turn 撞号——重载盘上存量索引后
// 撞号 turn 的时间窗不得把旧世代其他会话条目泛洪进波及面；restore 靶树
// 锚定本会话最新 begin 的 tree（不再取全局最高 turn 的树）；max_turn
// 覆盖 done+cur 双桶（loop 自举依据）。全 git 形态。
#[cfg(all(test, feature = "checkpoint-git"))]
mod bug24_tests;

// 统一围栏批次 3（checkpoint 多根）：扩展根捕获 / 恢复（exec 副作用回退
// 基线）/ Added 删除臂 / hybrid 双臂并存 / 旧索引 serde default 兼容 /
// 根消失与库损坏诚实失败 / 嵌套 .git 边界 / 落盘纪律。
#[cfg(all(test, feature = "checkpoint-git"))]
mod xroots_tests;
