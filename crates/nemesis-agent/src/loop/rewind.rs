//! 消息级回退/重做：REWIND_UNDO_STACK_CAP/RewindUndoEntry、rewind/rewind_to_message/redo_rewind、checkpoint 挂载/列表、session_file_diff。
//!
//! 自 `loop.rs` 物理搬迁；语义零变化。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

/// （devtool-upgrade）：每会话 undo 栈深度上限。超限丢最旧——
/// 内存态栈只服务本进程内的连续 undo/redo，不设界会话泄漏无界内存。
const REWIND_UNDO_STACK_CAP: usize = 8;

/// 一条消息级回退的 redo 依据（`rewind_to_message` 压栈，`redo_rewind`
/// 弹栈反向）。被截断的 jsonl 行 VERBATIM 随行保存（原时间戳/标记不动），
/// 影子 tree 支撑文件态的前向恢复与陈旧性守卫。
#[derive(Debug, Clone)]
pub(crate) struct RewindUndoEntry {
    /// 被 `rewind_to_message` 截掉的行（原样，`rows[cut..]`）。
    removed_rows: Vec<serde_json::Value>,
    /// 回退后剩余行数（= cut）。redo 守卫：期间该会话无任何新行。
    kept_count: usize,
    /// 截断点之后第一个 checkpoint turn（恢复/截断索引用的那个）。
    restore_turn: Option<usize>,
    /// undo 时刻的最新影子 tree——redo 的文件前向恢复目标。
    forward_tree: Option<String>,
    /// undo 完成后（`truncate_from` 之后的索引里）剩的最新 tree——redo 的
    /// 陈旧性守卫基线（期间任何新 checkpoint turn 都会改变它）。
    post_tree: Option<String>,
    /// 保留行集的内容身份指纹（sha256）。行数守卫只查
    /// 数量——clear 后重填到与 kept_count 相同的行数会绕过它，把旧行
    /// verbatim 回填进无关对话；指纹维度补上「行数未变但内容已变」的
    /// 陈旧性判定。
    kept_rows_hash: String,
    /// undo 完成时刻的**实时盘面**影子 tree（文件
    /// 恢复已生效后的工作区快照）。redo 冲突预检以它为基线 diff 当前盘面
    /// ——基线必须是「回退刚结束时的盘」而不是 forward_tree：回退本身就
    /// 会把文件搬离前向目标（恢复到 begin 态），拿 forward_tree 当基线会
    /// 把合法回退误报成漂移。JSON 形态 / store 未挂载 / tree 写失败 = None
    /// （扫描诚实跳过）。
    undo_disk_tree: Option<String>,
    /// 续作（复评，R2 指纹化）：redo 自身已写到前向态的路径 + **还栈时刻
    /// 的盘面指纹**（sha256 内容 hex / 缺席哨兵 None）。重试时冲突预检
    /// 豁免这些路径——豁免 = 路径匹配 **且** 现盘指纹与还栈时刻相等；
    /// 期间被外部改过的自恢复面不再豁免（旧实现只按路径豁免：外部改动
    /// 落在同路径上会被静默碾掉，是 R2 缺陷面）。条目本身是内存态，崩溃
    /// 即同生共死，无额外一致性负担。
    redo_partial_written: Vec<(String, Option<String>)>,
    /// JSON 快照形态的 redo 前向载体（BUG-20261215-015）：被截窗口声明
    /// 路径（removed 行 `file_changes` 并集，`repo_relative_path` 归一，
    /// 界外/含 `..` 路径不进载体）在 undo 时刻的现盘字节（None = 盘上
    /// 已不在 → redo 删除臂）。仅 JSON 形态且 restore_turn 有锚时捕获
    /// （git 形态 forward_tree 全树覆盖，两载体互斥）；捕获点在文件恢复
    /// （步骤 1）突变之前——redo 要把 undo 前实况逐字节还原。缺位时
    /// JSON 形态 redo 撞 `restore_to_tree`（git-only）恒 Err → 结构性
    /// 永久 blocked 死端（「可重试」注记失实：重试永不可能成功），
    /// undo 之后 redo 不可达。
    forward_files: Vec<(String, Option<Vec<u8>>)>,
    /// 同路径集在 undo 完成（文件恢复已生效）时刻的盘面指纹（sha256
    /// hex；None = 缺席哨兵）——redo 漂移预检的逐路径基线。JSON 形态
    /// 无 undo_disk_tree（tree 扫描全盲），redo 冲突预检按这组指纹
    /// 对照现盘补扫。
    rewound_fps: Vec<(String, Option<String>)>,
}

/// undo/redo 两侧共用的保留行集指纹：逐行 `serde_json::to_string` 后
/// `'\n'` 连接进 sha256（与 `truncate_chat_log_rows` 落盘侧同序列化形态，
/// 同 key 排序/转义，逐字节可比）。空行集 = 空 blob 的 sha256（恒定值，
/// kept_count=0 的 redo 语义不变）。
fn kept_rows_fingerprint(rows: &[serde_json::Value]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for r in rows {
        if let Ok(line) = serde_json::to_string(r) {
            h.update(line.as_bytes());
            h.update(b"\n");
        }
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// R2 复评整改：路径在**当前盘面**的内容指纹（sha256 hex；缺席/读不出 =
/// None 哨兵——deleted 臂路径的自然形态）。redo 自恢复面豁免判定的
/// 「还栈时刻」锚点：还栈时记录、重试时对比，相等才豁免。
///
/// 读取走 `read_file_retry`（BUG-20261229-001）：redo 前向恢复刚写回的
/// 文件，落 redo 写回凭证时立即读盘——Windows 上瞬时句柄会让单发读失败
/// 被当成「缺席」，凭证指纹落 None、预检豁免闸失明；NotFound 仍即时
/// None（真缺席语义不变），其余错误退避重试后再判。
fn disk_fingerprint(root: &std::path::Path, rel: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    let bytes = nemesis_utils::fsutil::read_file_retry(root.join(rel)).ok()?;
    let mut h = Sha256::new();
    h.update(&bytes);
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// forward_tree 的 gc 在途保护 guard。采集后立即注册进
/// [`AgentLoop::gc_inflight_trees`]（gc 保留集经 `undo_stack_tree_refs` 读
/// 到它），压栈成功后 [`Self::defuse`]（栈条目接管保护）；任何早退路径
/// （恢复失败 blocked / 提交失败 blocked / no-op 不压栈）drop 自动注销。
/// 注册/注销是**引用计数**语义（BUG-20261112-122）：与
/// [`RedoInflightGuard`] 可对同一 tree 重叠持有（多会话 undo 条目捕获同
/// 一 undo_disk_tree 后并发 redo），drop 只减计数、归零才摘除——集合语
/// 义下先 drop 者会摘走另一方仍需要的保护。
pub(super) struct GcInflightGuard<'a> {
    pub(super) al: &'a AgentLoop,
    pub(super) tree: Option<String>,
}

impl GcInflightGuard<'_> {
    /// 采集即注册：把 forward_tree 并入在途保护集（gc extras 读得到）。
    pub(super) fn register(&mut self) {
        if let Some(t) = &self.tree {
            let mut inflight = self.al.gc_inflight_trees.lock();
            *inflight.entry(t.clone()).or_insert(0) += 1;
        }
    }
    fn defuse(mut self) {
        self.tree = None;
    }
}

impl Drop for GcInflightGuard<'_> {
    fn drop(&mut self) {
        if let Some(t) = self.tree.take() {
            let mut inflight = self.al.gc_inflight_trees.lock();
            if let Some(count) = inflight.get_mut(&t) {
                *count -= 1;
                if *count == 0 {
                    inflight.remove(&t);
                }
            }
        }
    }
}

/// BUG-20261106-040：redo 侧在途保护 guard（BUG-20261030-221 的对称补齐）。
/// `redo_rewind_inner` **先 pop 后慢操作**（spawn_blocking 全量 jsonl 读 +
/// 指纹 + 冲突扫描 + restore_to_tree）——pop 之后条目离开 undo 栈，
/// [`AgentLoop::undo_stack_tree_refs`]（gc 保留集 extras 查询口）不再覆盖
/// 条目三族 tree；并发 gc（其他会话 `truncate_from_scoped` 内联 `gc_now` /
/// gateway 周期拍）撞进 pop→恢复完成窗口会把 forward_tree 闭包当孤儿清掉，
/// restore_to_tree 恒「影子 tree 不可达」→ redo 永久 blocked（F2 条目还栈
/// 但重试永败，被回退的对话行滞留内存条目）。rewind 侧同窗口已有
/// [`GcInflightGuard`]（221），redo 侧漏接。pop 即注册、所有退出路径 Drop
/// 注销：blocked 路径先还栈（栈条目接管保护）再注销；守卫 1/1b/2 陈旧作废
/// 路径与成功路径条目已消费，注销即恢复可回收语义。注册/注销为**引用计
/// 数**语义（BUG-20261112-122，与 [`GcInflightGuard`] 重叠持有同一 tree
/// 时互不摘除）。
pub(crate) struct RedoInflightGuard<'a> {
    pub(super) al: &'a AgentLoop,
    pub(super) trees: Vec<String>,
}

impl RedoInflightGuard<'_> {
    fn for_entry<'a>(al: &'a AgentLoop, e: &RewindUndoEntry) -> RedoInflightGuard<'a> {
        RedoInflightGuard {
            al,
            trees: [
                e.forward_tree.clone(),
                e.post_tree.clone(),
                e.undo_disk_tree.clone(),
            ]
            .into_iter()
            .flatten()
            .collect(),
        }
    }
    pub(super) fn register(&self) {
        let mut inflight = self.al.gc_inflight_trees.lock();
        for t in &self.trees {
            *inflight.entry(t.clone()).or_insert(0) += 1;
        }
    }
}

impl Drop for RedoInflightGuard<'_> {
    fn drop(&mut self) {
        let mut inflight = self.al.gc_inflight_trees.lock();
        for t in &self.trees {
            if let Some(count) = inflight.get_mut(t) {
                *count -= 1;
                if *count == 0 {
                    inflight.remove(t);
                }
            }
        }
    }
}

/// redo 弹栈条目的 RAII 还栈 guard（R7 复评整改）。pop→慢操作窗口内的
/// 全部早退路径默认还栈：removed_rows 是被回退对话行的唯一副本，此前
/// 守卫 1/1b「直接 Err」会静默销毁条目（陈旧作废是刻意语义，但销毁是
/// 隐式的——panic/unwind 场景连作废理由都没有，redo 安全网静默失效）。
/// 显式 [`PoppedRedoEntry::consume`] = 合法消费终态（redo 成功 / 守卫
/// 1/1b 陈旧作废）；显式 [`PoppedRedoEntry::restore`] 或 Drop（未消费）=
/// 还栈可重试（pop_back/push_back 同端，栈序不变）。RedoInflightGuard
/// 随槽位持有：还栈在先（栈条目接管 gc 保护）、注销在后——与既有
/// blocked 路径手写次序一致。
struct PoppedRedoEntry<'a> {
    al: &'a AgentLoop,
    session_key: String,
    slot: Option<(RewindUndoEntry, RedoInflightGuard<'a>)>,
}

impl<'a> PoppedRedoEntry<'a> {
    /// pop 单点（复用 [`AgentLoop::pop_undo_entry_for_redo`]——gc 在途
    /// 保护零窗口语义不变）。
    fn pop(al: &'a AgentLoop, session_key: &str) -> Option<Self> {
        let (entry, guard) = al.pop_undo_entry_for_redo(session_key)?;
        Some(Self {
            al,
            session_key: session_key.to_string(),
            slot: Some((entry, guard)),
        })
    }

    fn entry(&self) -> &RewindUndoEntry {
        &self
            .slot
            .as_ref()
            .expect("PoppedRedoEntry 槽位被提前消费")
            .0
    }

    fn entry_mut(&mut self) -> &mut RewindUndoEntry {
        &mut self
            .slot
            .as_mut()
            .expect("PoppedRedoEntry 槽位被提前消费")
            .0
    }

    /// 显式消费（合法终态：redo 成功 / 守卫 1/1b 陈旧作废）——条目移出
    /// 不还栈，随附的 gc 保护 guard 解体注销。
    fn consume(mut self) -> RewindUndoEntry {
        self.slot.take().expect("PoppedRedoEntry 槽位被提前消费").0
    }

    /// 显式还栈（blocked 可重试路径）——直接落 Drop 语义（先还栈再注销）。
    fn restore(self) {}
}

impl Drop for PoppedRedoEntry<'_> {
    fn drop(&mut self) {
        if let Some((entry, _)) = self.slot.take() {
            // 还栈在先（栈条目接管 gc 保护），guard 随解体在后注销。
            self.al
                .rewind_undo_stacks
                .lock()
                .entry(self.session_key.clone())
                .or_default()
                .push_back(entry);
        }
    }
}

impl AgentLoop {
    /// Attach a checkpoint store for the edit safety net. When set, every writer
    /// tool call (write_file/edit_file（含 action=append）/delete_file)
    /// snapshots the file's pre-edit content before execution, so a rewind can
    /// restore it.
    pub fn set_checkpoint_store(&self, store: Arc<crate::checkpoint::CheckpointStore>) {
        // BUG-20261124-001 根修（turn 撞号自举）：turn 序号是本 loop 的内存
        // 计数（重启归零），而 checkpoint 索引持久化跨 loop 世代存活——
        // attach 存量索引后必须把计数器顶到存量之上，否则本世代新 mint 的
        // turn 与盘上旧条目撞号，scoped 回退窗口的时序闸（begin 时刻）虽然
        // 能兜住误报，撞号本身仍是时序闸降级路径（时刻不可解析）的隐患源。
        // fetch_max：并发 mint 安全；max+1（turn 取 fetch_add 的**前值**，
        // 0 起始）。
        let max = store.max_turn();
        if let Some(m) = max {
            self.turn_counter.fetch_max(m + 1, Ordering::Relaxed);
        }
        *self.security.checkpoint_store.write() = Some(store);
    }

    /// checkpoint store 只读口——项目 loop 工厂测试用
    /// 它断言影子库落在主 workspace（`logs/project_checkpoints/{pid}`）而非
    /// 用户项目目录。
    pub fn checkpoint_store(&self) -> Option<Arc<crate::checkpoint::CheckpointStore>> {
        self.security.checkpoint_store.read().clone()
    }

    /// Rewind the workspace to the start of turn `from_turn`: restores every file
    /// changed at or after that turn to its pre-edit content (the edit safety
    /// net). Returns a structured [`RestoreReport`]（失败项分明，不再只回
    /// 两 vec 吞掉写失败）。Errors if no checkpoint store is attached.
    /// Conversation rewinding (truncating session history) is handled
    /// by the caller — this only restores code.
    pub async fn rewind(
        &self,
        from_turn: usize,
    ) -> Result<crate::checkpoint::RestoreReport, String> {
        let cp = self
            .security
            .checkpoint_store
            .read()
            .as_ref()
            .cloned()
            .ok_or("checkpoint store not attached")?;
        Ok(cp.restore_code(from_turn).await)
    }

    /// List checkpoint turns (for a rewind picker UI). Empty if no store attached.
    pub fn checkpoint_list(&self) -> Vec<crate::checkpoint::CheckpointMeta> {
        match self.security.checkpoint_store.read().as_ref() {
            Some(cp) => cp.list_meta(),
            None => Vec::new(),
        }
    }

    /// 锚定定位（2026-11-11）。实现已抽为
    /// [`crate::chat_log::resolve_anchor_index`] 单一真相源（2026-11-23
    /// BUG-2 修复：fork HTTP 端点复用同款漂移防护），本方法保留薄委托
    /// （两个调用点与 e3_tests 的锚定面不变）。
    pub(crate) fn resolve_anchor_index(
        rows: &[serde_json::Value],
        message_index: usize,
        anchor_content: Option<&str>,
    ) -> Result<usize, String> {
        crate::chat_log::resolve_anchor_index(rows, message_index, anchor_content)
    }

    /// 消息级回退：会话截断到 `message_index` 所在 turn 结束（该消息
    /// 及其 turn 的回复**保留**，其后所有行截掉），文件恢复到其后第一个
    /// checkpoint turn 开始时的状态，并压入 undo 栈供 [`Self::redo_rewind`]
    /// 反向。
    ///
    /// 定位契约：`message_index` 是 [`crate::chat_log::read_chat_log`]（=
    /// `sessions.export` / `logs.session_detail` 的行序，同一 jsonl）里该
    /// 会话消息数组的下标。行→turn 精确定位靠 user 行的 `checkpoint_turn`
    /// 标记（本 turn begin 序号随 admission 穿针写入）；无标记的旧行退化为
    /// 「只截断对话不回滚文件」。
    ///
    /// 冲突预检：文件恢复锚存在时，先对各 turn
    /// 封印的「变更后指纹」与现盘内容比对——有冲突且 `force == false` 时
    /// **零副作用拒绝**（返回 `blocked: true` + 结构化冲突清单 path/期望
    /// 指纹/当前指纹，前端可展示）；`force == true` 强过，回执与日志留痕
    /// （`forced: true`）。
    ///
    /// （会话回退波及面收窄）：回退是会话级 API，但 turn 序
    /// 号与 checkpoint 索引是 loop 全局的——scoped 预检把回退区间内**其他
    /// 会话**声明过变更的路径单列进 `other_session_paths`（同为默认拒绝，
    /// `force` 显式强过）；文件恢复与截断也只作用于本会话的 checkpoint 条
    /// 目，并发会话的回退历史与文件在 force 强过后依然完整（其文件若在恢
    /// 复树内仍会被碾——这正是 other_session_paths 要拦的事，强过即用户
    /// 意志）。
    ///
    /// 会话闸：经 [`Self::under_history_gate`] 真互斥（旧
    /// peek 存在「检查后、截断前」窗口，在飞回合的行会被陈旧快照截丢）。
    ///
    /// 返回回执 JSON（kept/removed 计数 + 恢复文件清单 + redoable；被拒时
    /// 为 blocked 结构）。`anchor_content` 可选，走 B2 锚定定位
    /// （[`Self::resolve_anchor_index`]）按内容重定位真实行。
    pub async fn rewind_to_message(
        &self,
        session_key: &str,
        message_index: usize,
        force: bool,
        anchor_content: Option<&str>,
        keep_files: bool,
    ) -> Result<serde_json::Value, String> {
        self.under_history_gate(session_key, "回退", || {
            self.rewind_to_message_inner(
                session_key,
                message_index,
                force,
                anchor_content,
                keep_files,
            )
        })
        .await
    }

    async fn rewind_to_message_inner(
        &self,
        session_key: &str,
        message_index: usize,
        force: bool,
        anchor_content: Option<&str>,
        keep_files: bool,
    ) -> Result<serde_json::Value, String> {
        // jsonl 重写窗口登记（守卫持至函数退出）——必须在行快照读取
        // **之前**开启：窗口开启前绕闸追加的行（busy 回绝留痕 / snooze
        // 唤醒行）不在快照里，随后 rewind_from_cut 按陈旧快照整文件重写
        // 会把它们静默吞掉（不在 undo 条目，redo 无法恢复）。登记时机
        // 是本守卫的全部意义所在（BUG-20261031-231 契约延伸）。
        let _rewrite_window = crate::chat_log::history_rewrite_begin(session_key);
        // 全量读（回退是一次性管理操作，非热路径——fork 同款）。
        // 非热路径不改变同步阻塞 IO 占住 tokio worker 的
        // 机制（read_chat_log_async 同款纪律），spawn_blocking 移出。
        let (rows, _total, _, _) = {
            let key = session_key.to_string();
            tokio::task::spawn_blocking(move || {
                crate::chat_log::read_chat_log(&key, usize::MAX, None)
            })
            .await
            .map_err(|e| format!("rewind task join failed: {e}"))?
        };
        if rows.is_empty() {
            return Err("会话没有可回退的消息".to_string());
        }
        // 锚定重定位先行：漂移的 index 在这里被纠正成真实行号；
        // 零命中 fail-closed，绝不按可能漂移的 index 盲截。
        let message_index = Self::resolve_anchor_index(&rows, message_index, anchor_content)?;
        if message_index >= rows.len() {
            return Err(format!(
                "message_index {} 超出范围（会话共 {} 条消息）",
                message_index,
                rows.len()
            ));
        }

        // 对话截断点：index 之后第一个 user 行（turn 边界——assistant 行
        // 属于所在 turn，必须随 turn 一起保留/截掉）。轮边界判定走
        // [`crate::chat_log::is_user_turn_boundary`] 单一真相源（steer 注入
        // 行是轮中间的 user 形态行，不算轮首）。
        let cut = rows[message_index + 1..]
            .iter()
            .position(crate::chat_log::is_user_turn_boundary)
            .map(|p| p + message_index + 1)
            .unwrap_or(rows.len());
        self.rewind_from_cut(
            session_key,
            &rows,
            cut,
            message_index,
            force,
            "rewind_to_message",
            keep_files,
        )
        .await
    }

    /// 行动代理撤销一等动词后端：回退**最后一个用户轮**。
    /// 语义 = 把 jsonl 截到最后一个 user 行之前（该 user 行及其回复一并移
    /// 除）+ 文件还原到该轮开始前的 checkpoint 态 + 压 undo 栈（redo 可反
    /// 向）。与 [`Self::rewind_to_message`] 共享 [`Self::rewind_from_cut`]
    /// 机体；差异只在截断点计算——本入口允许 cut=0（首轮即可撤销，单轮会
    /// 话「下单→撤销」剧本的主路径，`rewind_to_message` 的「保留 index 所
    /// 在轮」契约表达不了这个形态）。
    ///
    /// busy 检查省略：唯一调用方是会话维护尾巴（gate 已获取会话 = 串行保
    /// 证，会话正忙根本进不到这里）；WSAPI 面的同语义入口走
    /// [`Self::undo_last_turn`]（会话闸 + 委托本方法）。
    pub(crate) async fn rewind_last_turn(
        &self,
        session_key: &str,
    ) -> Result<serde_json::Value, String> {
        // jsonl 重写窗口登记（同 rewind_to_message_inner——必须在行快照
        // 读取之前开启，见其注释）。
        let _rewrite_window = crate::chat_log::history_rewrite_begin(session_key);
        // 全量读同步阻塞 IO 直跑 tokio worker（非热路径
        // 不改变占住 worker 的机制），spawn_blocking 移出。
        let (rows, _total, _, _) = {
            let key = session_key.to_string();
            tokio::task::spawn_blocking(move || {
                crate::chat_log::read_chat_log(&key, usize::MAX, None)
            })
            .await
            .map_err(|e| format!("rewind task join failed: {e}"))?
        };
        // 截断点 = 最后一个 user 行（turn 边界，user 行即轮首；steer 注入行
        // 不是轮首，轮边界判定走单一真相源跳过——，否则
        // 「撤销最后一轮」切在 steer 行上只删尾巴、轮残留在会话里）。没有
        // user 行 = 没有可撤销的轮次（诚实拒绝）。
        let cut = rows
            .iter()
            .rposition(crate::chat_log::is_user_turn_boundary)
            .ok_or_else(|| "会话没有可撤销的轮次".to_string())?;
        // 回执/谱系引用的下标 = cut 本身（被撤销轮的 user 行原下标）。
        self.rewind_from_cut(
            session_key,
            &rows,
            cut,
            cut,
            false,
            "rewind_last_turn",
            false,
        )
        .await
    }

    /// 行动代理 （收官-15）WSAPI 撤销入口：会话闸
    /// （[`Self::under_history_gate`] 真互斥）+ 委托
    /// [`Self::rewind_last_turn`]。会话正在处理消息时零副作用诚实拒绝
    /// （对话与文件都不动）——`connectors.undo` 的域 B（write 无 undo 声
    /// 明）走此入口回退最后一轮。维护尾巴调用方不经此入口（gate 已持会
    /// 话），直接走内部方法。
    pub async fn undo_last_turn(&self, session_key: &str) -> Result<serde_json::Value, String> {
        self.under_history_gate(session_key, "撤销", || self.rewind_last_turn(session_key))
            .await
    }

    /// 重新生成支撑（chat-regenerate-rewind-buttons-mismatch）：
    /// 回退到 `message_index` 行**之前**（`cut = message_index`——保留
    /// `rows[..cut]`，该行及其后所有行移除）。与 [`Self::rewind_to_message`]
    /// （turn 对齐：index 所在整轮保留）的差异只在截断点计算；本入口能表
    /// 达「保留提问、撤掉回复」（前端重新生成）与 cut=0（首轮重新生成，
    /// 现有 turn 对齐入口表达不了的形态，[`Self::rewind_last_turn`] 注释
    /// 为证）。
    ///
    /// 文件恢复锚零新增：cut 落在提问行上时，提问行自带本轮
    /// `checkpoint_turn` begin 标记，共享机体现有 `rows[cut..]` 首标记
    /// find_map 天然命中本轮——文件回滚到提问前，正是重新生成要的语义。
    ///
    /// 契约：`message_index` 必须指向 user 行——assistant 行落点会产生
    /// 「删提问留回复」的破碎轮，loud 拒绝。会话闸与边界检查同
    /// [`Self::rewind_to_message`]；共享 [`Self::rewind_from_cut`] 机体
    /// （冲突预检 / undo 栈 / 审计全量复用）。
    pub async fn rewind_before_message(
        &self,
        session_key: &str,
        message_index: usize,
        force: bool,
        anchor_content: Option<&str>,
        keep_files: bool,
    ) -> Result<serde_json::Value, String> {
        self.under_history_gate(session_key, "回退", || {
            self.rewind_before_message_inner(
                session_key,
                message_index,
                force,
                anchor_content,
                keep_files,
            )
        })
        .await
    }

    async fn rewind_before_message_inner(
        &self,
        session_key: &str,
        message_index: usize,
        force: bool,
        anchor_content: Option<&str>,
        keep_files: bool,
    ) -> Result<serde_json::Value, String> {
        // jsonl 重写窗口登记（同 rewind_to_message_inner——必须在行快照
        // 读取之前开启，见其注释）。
        let _rewrite_window = crate::chat_log::history_rewrite_begin(session_key);
        // 全量读同步阻塞 IO 直跑 tokio worker（非热路径
        // 不改变占住 worker 的机制），spawn_blocking 移出。
        let (rows, _total, _, _) = {
            let key = session_key.to_string();
            tokio::task::spawn_blocking(move || {
                crate::chat_log::read_chat_log(&key, usize::MAX, None)
            })
            .await
            .map_err(|e| format!("rewind task join failed: {e}"))?
        };
        if rows.is_empty() {
            return Err("会话没有可回退的消息".to_string());
        }
        // 锚定重定位先行：前端「重新生成/撤销此问」的 turnStart 同
        // 受 live 计行漂移影响——前端重放 guard 拒绝重发的斜杠命令恰好就
        // 是漂移源，此入口是漂移的主受害路径。
        let message_index = Self::resolve_anchor_index(&rows, message_index, anchor_content)?;
        if message_index >= rows.len() {
            return Err(format!(
                "message_index {} 超出范围（会话共 {} 条消息）",
                message_index,
                rows.len()
            ));
        }
        if rows[message_index].get("role").and_then(|v| v.as_str()) != Some("user") {
            return Err(format!(
                "message_index {} 不是 user 行（本入口按轮首回退，请指向提问行）",
                message_index
            ));
        }
        if rows[message_index].get("steer").and_then(|v| v.as_bool()) == Some(true) {
            return Err(format!(
                "message_index {} 是 steer 注入行（轮中间标记，不是轮首）——请指向提问行",
                message_index
            ));
        }
        self.rewind_from_cut(
            session_key,
            &rows,
            message_index,
            message_index,
            force,
            "rewind_before_message",
            keep_files,
        )
        .await
    }

    /// rewind 共享机体（`rewind_to_message` / `rewind_last_turn` /
    /// `rewind_before_message` 三入口的统一定义）：`rows` 是全量行快照、
    /// `cut` 是保留/截断分界（`rows[..cut]` 保留、`rows[cut..]` 移除）、
    /// `report_index` 是回执与回退谱系引用的消息下标、`entry` 是真实入口
    /// 名（审计链 tool_name 用——三入口共享机体，硬编码单入口名对另两
    /// 入口失真）；`keep_files`=true 时文件恢复面整体跳过（只截断对话，
    /// 见 restore_turn 处注释）。调用方负责 busy 检查与边界检查。
    async fn rewind_from_cut(
        &self,
        session_key: &str,
        rows: &[serde_json::Value],
        cut: usize,
        report_index: usize,
        force: bool,
        entry: &'static str,
        keep_files: bool,
    ) -> Result<serde_json::Value, String> {
        // jsonl 重写窗口契约：调用方必须在行快照读取**之前**登记
        // （`history_rewrite_begin`）——本函数以调用方读到的快照整文件
        // 重写会话 jsonl，窗口开启前绕闸追加的行（busy 回绝留痕 /
        // snooze 唤醒行）不在快照里，会被截断静默吞掉（不在 undo 条目，
        // redo 无法恢复）。三个 rewind 入口均已在各自行读取前登记；本
        // 函数不再重复登记（守卫 RAII 不可重入：内层 drop 会移除注册
        // 条目，外层守卫变空壳——BUG-20261031-231 契约延伸）。
        // 文件恢复锚：cut 起第一个带 checkpoint_turn 标记的行（第一个仍在
        // 的 checkpoint turn）——恢复到它 begin 之前 = index 所在 turn 完成
        // 时的文件态。None = 之后没有 checkpoint turn（或全是无标记旧行）。
        // keep_files（B76 保留文件变更选项）：显式 None = 强制走「只截断
        // 对话不回滚文件」的既有无锚臂（冲突预检/空闲期新文件保护/forward
        // 载体捕获/文件恢复/检查点退役全部按锚缺席自然跳过，redo 对称
        // 行回填文件不碰——BUG-20261113-143 加固过的语义，零新增分支）。
        let restore_turn = if keep_files {
            None
        } else {
            rows[cut.min(rows.len())..].iter().find_map(|r| {
                r.get("checkpoint_turn")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize)
            })
        };
        let removed: Vec<serde_json::Value> = rows[cut..].to_vec();

        // 冲突预检——restore 锚之后各 turn 封印
        // 的「变更后指纹」vs 现盘内容。只读不突变（零副作用），冲突且未
        // force = 拒绝并列结构化清单；force = 强过（审计留痕）。
        // （会话回退波及面收窄）：scoped 预检——回退区间内
        // 其他会话声明过变更的路径进 `other_session_paths` 同样默认拒绝
        // （restore 的全树恢复会碾掉它们，但它们不属于本会话的回退意图）。
        // 其他会话的 checkpoint 条目不会被 scoped 截断摧毁，其 rewind/redo
        // 能力在 force 强过后依然完整。
        let mut report = crate::checkpoint::CheckpointConflictReport::default();
        if let Some(t) = restore_turn
            && let Some(cp) = self.attached_checkpoint()
        {
            report = cp.conflict_scan_scoped(t, Some(session_key));
            if (!report.conflicts.is_empty() || !report.other_session_paths.is_empty()) && !force {
                warn!(
                    "[AgentLoop] rewind 冲突预检拒绝：session={session_key} turn>={t} 检出 {} 个外部修改冲突 + {} 个波及其他会话的路径（force 可强过）",
                    report.conflicts.len(),
                    report.other_session_paths.len()
                );
                return Ok(serde_json::json!({
                    "blocked": true,
                    "reason": "conflict",
                    "session_key": session_key,
                    "message_index": report_index,
                    "restore_turn": t,
                    "conflicts": report.conflicts,
                    "unchecked_paths": report.unchecked_paths,
                    "other_session_paths": report.other_session_paths,
                }));
            }
        }
        // 空闲期外部新文件保护：unchecked_new（restore 将按 Added 擦除
        // 的未声明路径）中**诞生时刻晚于被回退最后行时间戳**的 = 会话
        // 结束后新出现的外部文件（用户手工放置，非任何被回退 turn 的
        // 产物）——删除不可逆，默认拒绝（force 显式强过）。诞生于被回退
        // turn 窗口内的（exec 落盘等产物）= 回退本意，不拦。最后行时间
        // 戳解析失败 = 本闸降级关闭（不阻塞，保持既有可见性语义，避免
        // 新误伤）；文件已不在盘 = 删无可删，无需保护。
        //
        // 诚实边界（BUG-20261112-106 勘定）：born 取自文件系统 inode
        // 时间戳，ext4 等本地 fs 用 coarse 粗粒度时钟记账（jiffy 量化
        // ，可滞后 chrono CLOCK_REALTIME 精读约 1 个 tick——WSL2 实测
        // 1.1ms，HZ=100 内核可达 ~10ms；NTFS 同源时钟无此滞后）。于是
        // 「末行后 ≤1 tick」诞生的文件在 Linux 上判不出「之后」= 保护
        // 盲区；「末行前 ≤1 tick」的 turn 产物不受影响（recorded-born
        // 只会往前偏，恒 ≤ cut_ts，不误拦）。盲区 < 文件系统时间粒度
        // 量级、威胁模型（用户空闲期手工放置文件 = 秒级之后）覆盖不到
        // ，生产语义成立。回滚记录：tree_after 结构性判别（封印树在场
        // = 产物）在 trailing turn 未封印场景误拦自有产物（e3 gshell
        // 语义），mtime + tick 边界是两难下的正解；r840 测试侧的间隔
        // 纪律（>fs tick）由 rewind_guard_tests 落实。
        let mut idle_new: Vec<String> = Vec::new();
        if !report.unchecked_new_paths.is_empty()
            && let Some(cp) = self.attached_checkpoint()
        {
            let cut_ts = rows[cut.min(rows.len())..]
                .last()
                .and_then(|r| r.get("timestamp"))
                .and_then(|v| v.as_str())
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(std::time::SystemTime::from);
            if let Some(cut_ts) = cut_ts {
                for rel in &report.unchecked_new_paths {
                    let Ok(meta) = tokio::fs::metadata(cp.root().join(rel)).await else {
                        continue;
                    };
                    if meta
                        .created()
                        .or_else(|_| meta.modified())
                        .is_ok_and(|born| born > cut_ts)
                    {
                        idle_new.push(rel.clone());
                    }
                }
            }
        }
        if !idle_new.is_empty() && !force {
            warn!(
                "[AgentLoop] rewind 空闲期外部新文件保护拒绝：session={session_key} 检出 {} 个会话结束后新出现的未声明文件（restore 将删除，force 可强过）: {:?}",
                idle_new.len(),
                idle_new
            );
            return Ok(serde_json::json!({
                "blocked": true,
                "reason": "external_new_files",
                "session_key": session_key,
                "message_index": report_index,
                "restore_turn": restore_turn,
                "external_new_paths": idle_new,
                "unchecked_paths": report.unchecked_paths,
                "note": "会话结束后新出现的文件（未声明、非被回退 turn 的产物）将被回退删除——删除不可逆，确认删除请带 force 重试",
            }));
        }
        let forced = force
            && (!report.conflicts.is_empty()
                || !report.other_session_paths.is_empty()
                || !idle_new.is_empty());
        if forced {
            warn!(
                "[AgentLoop] rewind 冲突被 force 强过（审计留痕）：session={session_key} restore_turn={restore_turn:?} 覆盖 {} 个外部修改冲突 + {} 个其他会话波及路径 + {} 个空闲期新文件删除",
                report.conflicts.len(),
                report.other_session_paths.len(),
                idle_new.len()
            );
        }

        // undo 依据采集：forward（redo 前向恢复目标）必须在任何突变前读
        // （truncate_from 会清掉 turn ≥ restore 的索引，兜底 latest 要趁
        // 索引还在时读）；post 基线相反——必须在 scoped 截断**之后**读
        // （见步骤 1，口径修复）。
        let forward_tree = match self.attached_checkpoint() {
            // redo 前向恢复目标 = rewind 时刻的实时 tree（begin 树只到
            // 各 turn 开始态，最后一个 turn 的变更只在实况里）。仅文件
            // 恢复路径活跃（有 restore_turn 锚）时采集实时树。无锚恒
            // None：该 undo 是「只截断对话不回滚文件」（undo 回执 note
            // 自证），redo 必须对称（行回填、文件不碰）——此前无锚臂回
            // 落 latest_tree_hex（loop 全局索引里任意会话的最新 begin
            // 树），redo 走 (Some,Some) 臂把 undo 从未回滚过的工作区静
            // 默恢复到一棵无关树上（Added 路径物理删除）还盖「applied」
            // 戳，守卫 2/drift 扫描全部放行（BUG-20261113-143）。
            Some(cp) if restore_turn.is_some() => {
                cp.current_tree_hex().or_else(|| cp.latest_tree_hex())
            }
            _ => None,
        };
        // JSON 快照形态前向载体捕获（BUG-20261215-015）：被截窗口声明路
        // 径（removed 行 file_changes 并集）在 undo 时刻的现盘字节——redo
        // 的前向恢复载体。仅 JSON 形态且 restore_turn 有锚时捕获（git 形
        // 态走 forward_tree 全树覆盖，两载体互斥；无锚 undo 的 redo 对称
        // 不碰文件）。必须在文件恢复（步骤 1）突变之前读——此处读到的是
        // 「undo 前的实况」，redo 要把它逐字节还原。
        let forward_files = {
            let cp = self.attached_checkpoint();
            let mut out: Vec<(String, Option<Vec<u8>>)> = Vec::new();
            if restore_turn.is_some()
                && cp
                    .as_ref()
                    .is_some_and(|c| c.backend() == crate::checkpoint::CheckpointBackend::Json)
            {
                let cp = cp.as_ref().unwrap();
                let mut rels: Vec<String> = Vec::new();
                for r in &removed {
                    let Some(fcs) = r.get("file_changes").and_then(|v| v.as_array()) else {
                        continue;
                    };
                    for fc in fcs {
                        let Some(raw) = fc.get("path").and_then(|v| v.as_str()) else {
                            continue;
                        };
                        let Some(rel) = cp.repo_relative_path(raw) else {
                            continue;
                        };
                        if !rels.contains(&rel) {
                            rels.push(rel);
                        }
                    }
                }
                rels.sort();
                for rel in rels {
                    // BUG-20261229-001：读的是 agent 刚写完的文件——瞬时句柄
                    // 单发读失败会把 None 当删除臂（redo 从恢复翻成删除）；
                    // NotFound 即时 None，其余错误退避重试后再判。
                    let content = nemesis_utils::fsutil::read_file_retry(cp.root().join(&rel)).ok();
                    out.push((rel, content));
                }
            }
            out
        };
        // post 基线初值：restore 无锚 = 索引不动，基线就是现状（会话
        // 收窄口径——与 redo 守卫 2 对照侧同源，其他会话条目不参与）；
        // 有锚在 scoped 截断后于步骤 1 读取。
        let mut post_tree = if restore_turn.is_none() {
            self.attached_checkpoint()
                .and_then(|cp| cp.latest_tree_hex_scoped(Some(session_key)))
        } else {
            None
        };

        // forward_tree 从采集到压栈之间不在索引（待截条
        // 目刚清）也不在栈（压栈在 jsonl 提交之后）——truncate_from_scoped
        // 内联 gc（及周期拍/并发会话 gc）撞进这个窗口会把它的对象当孤儿清
        // 掉，redo 的文件前向恢复必炸「tree 查找失败」。采集即注册在途保
        // 护（压栈成功后 defuse 移交栈条目；早退路径 guard drop 兜底注销）。
        let mut _gc_inflight = GcInflightGuard {
            al: self,
            tree: forward_tree.clone(),
        };
        _gc_inflight.register();

        // 1) 文件恢复（先于 jsonl 截断——中途崩溃时对话完好，可重试）。
        // （外评）：恢复**不完整时零推进**——jsonl 不截断、
        // checkpoint 索引不清（可重试），返回 blocked 结构化失败清单。旧形
        // 态吞掉恢复失败后照常盖「applied」戳 + 无条件 truncate_from_scoped
        // 摧毁 checkpoint：文件没恢复、对话被截、重试不可能，三输。
        let mut file_restore = "skipped";
        let mut file_note: Option<String> = None;
        // 成功路径恒空（失败走上方 blocked 提前返回）——字段保留为响应形状
        // 稳定性（前端/工具可统一读取）。
        let restore_failures: Vec<(String, String)> = Vec::new();
        // 部分退役窗口的未回滚路径（BUG-20261217-017；机读面，note 的人读
        // 镜像）。file_restore 语义 = 恢复**程度**（applied 全量 / partial
        // 部分 / skipped 未做），blocked 与否描述**推进**——partial 在 IO
        // 失败臂伴随 blocked=true（零推进可重试），在退役臂不伴随（结构性
        // 无基线，与 110 号 skip 同款「截断照常、恢复诚实」处理）。
        let mut retired_paths: Vec<String> = Vec::new();
        let mut written: Vec<String> = Vec::new();
        let mut deleted: Vec<String> = Vec::new();
        if let (Some(t), Some(cp)) = (restore_turn, self.attached_checkpoint()) {
            // 会话收窄恢复（BUG-20261124-001/002）：目标树与窗口只认本会话、
            // begin 不早于回退锚的条目——绝不撞进跨 loop 世代/其他会话的旧
            // 树。上层冲突预检（conflict_scan_scoped）同源同闸。
            let report = cp.restore_code_scoped(t, Some(session_key)).await;
            if report.ok() {
                written = report.written;
                deleted = report.deleted;
                if report.no_checkpoint_from_turn {
                    // BUG-20261112-110：区间封印已退役（redo 不重建索引的
                    // 诚实边界后果——redo 过的区间行标记还在、条目已清），
                    // restore 是静默 no-op。不得盖「applied」戳（written=[]
                    // 且无 note 会谎称文件已恢复，实盘留着外部修改）：与
                    // 无锚臂同待遇，只截断对话不回滚文件，note 说明根因。
                    file_restore = "skipped";
                    file_note = Some(
                        "该区间的 checkpoint 条目已随更早的回退退役（redo 不重建索引），只截断对话不回滚文件".to_string(),
                    );
                } else {
                    // 检查点退役（scoped 截断 + post 基线读取）
                    // 不在这里做——退役必须以「全部持久化提交成功」为前提，否则
                    // jsonl 写回失败 = 文件已恢复 + 回退锚已没 + 文案谎称「原会
                    // 话完好」的三输态。移到步骤 2 成功之后（2b）。
                    // BUG-20261217-017：**部分**退役窗口诚实化——窗口条目非空
                    // 但被回退区间内有 turn 的封印已随更早回退退役（redo 不重建
                    // 索引）时，该 turn 声明的路径无基线可回滚、不在 written/
                    // deleted 里。照盖「applied」戳 = 110 号「谎称已恢复」的部分
                    // 形态（实盘留孤儿修改态却自称全量回滚——全量态回执 seen：
                    // b 回滚 a 留 v2，终点态不对应任何历史时点）。探针存活条目
                    // turn 集（仅 JSON 后端——git 后端树恢复整树覆盖，退役条目
                    // 的路径也在 checkout 差异里恒被 written 收编），未覆盖路径
                    // 降级 partial + note 点名 + retired_paths 机读；redo 前向
                    // 恢复走 forward_files（undo 前实况字节，含退役 turn 声明
                    // 路径），不受退役影响。
                    file_restore = "applied";
                    if cp.backend() == crate::checkpoint::CheckpointBackend::Json {
                        let markers: Vec<usize> = removed
                            .iter()
                            .filter_map(|r| {
                                r.get("checkpoint_turn")
                                    .and_then(|v| v.as_u64())
                                    .map(|v| v as usize)
                            })
                            .collect();
                        if !markers.is_empty() {
                            let present = cp.sealed_turns_present(&markers, Some(session_key));
                            let restored_rels: std::collections::HashSet<String> = written
                                .iter()
                                .chain(deleted.iter())
                                .filter_map(|p| cp.repo_relative_path(p))
                                .collect();
                            // 声明归属按 **turn 组** 跟踪：生产形态 marker 只
                            // 戳 user 行（轮 begin），file_changes 只随 assistant
                            // 行（marker=None）——实机复驱第一版按「行自身
                            // marker」分组把声明全归了无标记行而漏探（fixture
                            // 给 assistant 行带 Some(n) 与生产不符的教训）。
                            // 无标记行继承最近一次 user 行的组；组标记前出现
                            // 的声明（理论不可达：cut 恒落轮首）跳过。
                            let mut group_turn: Option<usize> = None;
                            for r in &removed {
                                if let Some(t) = r
                                    .get("checkpoint_turn")
                                    .and_then(|v| v.as_u64())
                                    .map(|v| v as usize)
                                {
                                    group_turn = Some(t);
                                }
                                let Some(turn_id) = group_turn else {
                                    continue;
                                };
                                if present.contains(&turn_id) {
                                    continue;
                                }
                                let Some(fcs) = r.get("file_changes").and_then(|v| v.as_array())
                                else {
                                    continue;
                                };
                                for fc in fcs {
                                    let Some(raw) = fc.get("path").and_then(|v| v.as_str()) else {
                                        continue;
                                    };
                                    let Some(rel) = cp.repo_relative_path(raw) else {
                                        continue;
                                    };
                                    if !restored_rels.contains(&rel)
                                        && !retired_paths.contains(&rel)
                                    {
                                        retired_paths.push(rel);
                                    }
                                }
                            }
                            if !retired_paths.is_empty() {
                                file_restore = "partial";
                                file_note = Some(format!(
                                    "以下路径的 checkpoint 基线已随更早的回退退役，本次未能回滚（对话截断照常；redo 的前向恢复不受影响）：{}",
                                    retired_paths.join("、")
                                ));
                                warn!(
                                    "[AgentLoop] rewind 部分退役窗口降级 partial：session={session_key} 未回滚路径={retired_paths:?}"
                                );
                            }
                        }
                    }
                }
            } else {
                let partial = !report.written.is_empty() || !report.deleted.is_empty();
                warn!(
                    "[AgentLoop] rewind 文件恢复不完整（{} 成功 / {} 失败）——会话与 checkpoint 均未改动，可处理后重试：session={session_key} restore_turn={t} 失败项={:?}",
                    report.written.len() + report.deleted.len(),
                    report.failures.len(),
                    report.failures,
                );
                return Ok(serde_json::json!({
                    "blocked": true,
                    "reason": "restore_failed",
                    "session_key": session_key,
                    "message_index": report_index,
                    "restore_turn": t,
                    "file_restore": if partial { "partial" } else { "failed" },
                    "restore_failures": report.failures.iter().map(|(p, e)| {
                        serde_json::json!({ "path": p, "error": e })
                    }).collect::<Vec<_>>(),
                    "note": "文件恢复不完整，会话对话与 checkpoint 均未改动——解决失败原因后可重试本操作",
                }));
            }
        } else if restore_turn.is_some() {
            file_note = Some("checkpoint store 未挂载，文件未回滚".to_string());
        } else if cut < rows.len() && keep_files {
            // B76 keep_files：用户显式选择保留文件变更——非「没得回滚」
            // 的降级注记，是自主决策的回执文案。
            file_note = Some("keep_files：只截断对话，工作区文件按用户选择保留不动".to_string());
        } else if cut < rows.len() {
            file_note = Some(
                "之后没有 checkpoint 标记（旧行或无 store），只截断对话不回滚文件".to_string(),
            );
        }

        // JSON 形态：redo 漂移预检基线补读（BUG-20261215-015）——文件恢
        // 复已生效后的逐路径盘面指纹（与 forward_files 同路径序）。JSON
        // 形态无 undo_disk_tree（redo 侧 tree 扫描全盲），冲突预检按这组
        // 指纹对照 redo 此刻的现盘。
        let rewound_fps = if !forward_files.is_empty() {
            let root = self.attached_checkpoint().map(|cp| cp.root().to_path_buf());
            forward_files
                .iter()
                .map(|(rel, _)| {
                    let fp = root.as_deref().and_then(|r| disk_fingerprint(r, rel));
                    (rel.clone(), fp)
                })
                .collect()
        } else {
            Vec::new()
        };

        // 2) jsonl 截断（tmp+rename 原子重写；verbatim 保留保留侧行）。
        let n = crate::chat_log::truncate_chat_log_rows(session_key, &rows[..cut]);
        if n != cut {
            // 此刻文件已恢复（file_restore=applied）但
            // jsonl 与 checkpoint 索引都未动——如实报结构化 partial，不再谎
            // 称「回退未生效（原会话完好）」。重试安全：restore_code 见文件
            // 已在目标 → written=[]；检查点退役只发生在提交成功后（2b）。
            // BUG-20261211-007：usize::MAX = 未生效哨兵（前置读取拒绝/
            // 原子写失败），不按「写了多少行」口径打印。
            let n_desc = if n == usize::MAX {
                "未生效（截断被拒绝）".to_string()
            } else {
                format!("写 {n} 行")
            };
            warn!(
                "[AgentLoop] rewind 截断写回不完整（期望 {cut} 行，{n_desc}）——jsonl 与 checkpoint 索引保留原样，文件已恢复到目标点，可重试"
            );
            return Ok(serde_json::json!({
                "blocked": true,
                "reason": "commit_failed",
                "session_key": session_key,
                "message_index": report_index,
                "restore_turn": restore_turn,
                "file_restore": file_restore,
                "checkpoint_retained": true,
                "note": "工作区文件已恢复到目标点，但会话日志写回失败——对话与 checkpoint 均未改动，解决文件占用后可重试本操作",
            }));
        }

        // 2b) 提交成功 → 检查点退役（从步骤 1 移来）。
        // scoped 截断——其他会话的 checkpoint 条目（含落盘 JSON）原样
        // 保留，其回退历史不被本会话的回退摧毁。
        // post 基线 = scoped 截断后的真实索引态，**会话收窄口径**
        // （本会话 + None 归属条目），与 redo 守卫 2 对照侧同源——其他
        // 会话的存量条目两侧同现不构成「变化」；其他会话 undo 后新
        // begin 的 turn 也不参与本侧口径（其盘面波及归 redo 冲突预检
        // 按路径级 diff 拦截，不再击穿守卫 2）。
        if let (Some(t), Some(cp)) = (restore_turn, self.attached_checkpoint()) {
            // BUG-20261207-001：截断+gc 段 spawn_blocking offload——turn
            // 镜像韧性删除（睡眠退避）与 gc_now 同步段不堵 worker；await
            // 保序（post_tree 必须读在截断之后）。
            let cp2 = std::sync::Arc::clone(&cp);
            let sk2 = session_key.to_string();
            if let Err(e) =
                tokio::task::spawn_blocking(move || cp2.truncate_from_scoped(t, Some(&sk2))).await
            {
                warn!("[AgentLoop] rewind checkpoint 截断任务失败（panic/join）: {e}");
            }
            post_tree = cp.latest_tree_hex_scoped(Some(session_key));
        }

        // 移除计数（单一来源，审计/注记/回执/谱系四处消费）：只数真实
        // 消息行——被移除集合里混着的旧注记行（上一次回退/撤销自己落的
        // note_kind=rewind 行）是记账不是对话，算进去会把「撤掉 N 条」
        // 灌水。文件面 = 有任何恢复/删除/失败事实。
        let rewind_removed_rows = rows[cut..]
            .iter()
            .filter(|r| !crate::chat_log::row_is_rewind_note(r))
            .count();
        let rewind_file_effect =
            !written.is_empty() || !deleted.is_empty() || !restore_failures.is_empty();
        let rewind_has_effect = rewind_removed_rows > 0 || rewind_file_effect;

        // 审计链记账（2026-12-31 扩面：此前只记 force 强过冲突预检的
        // 回退）——所有提交成功的回退都落 Merkle 台账。回退本身是恢复/
        // 删除工作区文件的强操作，tracing 日志轮转即失，Merkle append-only
        // 审计链才是「留痕」的诚实形态。截断成功后记账（文件恢复 + 截断
        // 都已生效，不为未发生的恢复记账）；审计链未启用（默认关）= None
        // ：force 分支保留 warn 兜底（强制覆盖是高影响必须可见），常规
        // 分支 debug 兜底（下方 info! + 会话注记行已承载可见性）。
        // 纯 no-op 回退（零消息移除零文件面）不记账——无事实可记（与
        // 注记行同守卫；forced 必然有移除——冲突预检以移除区间内的
        // checkpoint turn 为前提，turn 标记行是真实消息行）。
        // 计数/理由用真实消息行数；tool_name 用真实入口名（`entry`）。
        #[cfg(feature = "security")]
        if rewind_has_effect && let Some(plugin) = self.security.security_plugin.as_ref() {
            let decision = if forced { "forced" } else { "applied" };
            let mut reason = format!(
                "rewind 提交：撤掉 {} 行；文件回滚 写 {} 删 {} 失败 {}（restore_turn={restore_turn:?}）",
                rewind_removed_rows,
                written.len(),
                deleted.len(),
                restore_failures.len()
            );
            if forced {
                reason.push_str(&format!(
                    "；force 覆盖 {} 个外部修改冲突 + {} 个其他会话波及路径",
                    report.conflicts.len(),
                    report.other_session_paths.len()
                ));
            }
            let recorded = plugin.append_direct_audit_event(
                "session.rewind",
                entry,
                "user",
                "wsapi",
                &format!("{session_key}#idx={report_index}"),
                decision,
                &reason,
            );
            if recorded.is_none() {
                if forced {
                    warn!("[AgentLoop] rewind force 审计链未启用，仅日志留痕");
                } else {
                    debug!("[AgentLoop] rewind 审计链未启用（默认关），已落会话注记行与日志");
                }
            }
        }

        // 3) SessionStore 丢缓存（jsonl 是统一定义，下次 get_or_create
        // 从截断后的 jsonl 自愈重建——sessions.delete/clear 同款纪律）。
        if let Some(store) = self.session_store() {
            store.clear_session(session_key);
        }
        // （实报锚定）历史被截断 → provider 锚点描述的整请求已不存在
        // （at_len 指向的轮次可能已被剪掉），作废回落纯估算，下轮实报重注入
        // （invalidate_provider_anchor 单点语义，与压缩采用/clear 同源）。
        self.invalidate_provider_anchor(session_key);

        // /：回退谱系落盘（last_rewind）——截断成功后记录本会话丢
        // 掉了哪些行/轮（meta sidecar upsert；no-op 回退无谱系事实，不写）。
        // /：分支摘要撤除（2026-11-24 快照复活封堵批）：rewind 是删除
        // 语义——此前把被删轮的结构化前情提要写回**本会话** sidecar meta
        // （branch_summary），经 Branch Context 注入（messages.rs
        // build_messages 每轮重读）把已删内容以摘要形态回进模型上下文，
        // 且与 403 内容风控同族互斥（rewind 正是清除风控毒内容的手段，
        // 摘要回注会再次触发上游拒绝）。改为不生成 + 清除已有：本会话
        // 上下文不携带任何被删内容衍生物。fork 保持生成（fork 非删除：
        // 遗弃内容仍活在父会话，摘要写入**新会话** meta）。两步都在压
        // undo 栈前做——`removed` 下方要被 move 进栈条目。
        if !removed.is_empty() {
            let dropped_turns = crate::session_fork::row_user_turn_count(&removed);
            // dropped_rows 用真实消息行数（单一来源）——前端谱系显示
            // 「弃 N 轮 / M 行」，M 灌上旧注记行会把「行」数说谎。
            crate::chat_log::write_session_rewind(
                session_key,
                report_index,
                rewind_removed_rows,
                dropped_turns,
            );
            crate::chat_log::clear_session_branch_summary(session_key);
        }

        // 回退注记行（2026-12-31 toast 持久对位面，用户裁决方案 A）：截断
        // 提交成功后往 jsonl 追加 system 行 note_kind=rewind——撤掉多少、
        // 文件回滚写删逐文件明细、失败项、强制标志，落会话账持久可查
        // （toast 一闪即逝；前端 rewindToTurnStart 成功臂 resyncFromLog
        // 整视图重拉自然带上，刷新/重开一致）。追加发生在整文件重写之后，
        // 本函数内不再有重写，无「写了被吞」面；redo 守卫/回写按
        // row_is_rewind_note 过滤（撤销回退 = 注记随回退区间一并消失，
        // 且不触发陈旧性守卫——它不是新对话消息）。纯 no-op 回退（零截断
        // 零文件面）不写——无事实可记。计数单一来源见上方审计块之前的
        // `rewind_removed_rows`（只数真实消息行）。
        if rewind_has_effect {
            let mut note = format!(
                "已回退：撤掉 {rewind_removed_rows} 条消息；文件回滚：写 {} / 删 {}",
                written.len(),
                deleted.len()
            );
            for p in &written {
                note.push_str(&format!("\n· 恢复 {p}"));
            }
            for p in &deleted {
                note.push_str(&format!("\n· 删除 {p}"));
            }
            for (p, e) in &restore_failures {
                note.push_str(&format!("\n· ⚠ 未恢复 {p}：{e}"));
            }
            if rewind_removed_rows == 0
                && let Some(fn_note) = file_note.as_deref()
            {
                note.push_str(&format!("\n· {fn_note}"));
            }
            if forced {
                note.push_str("\n（强制覆盖冲突预检）");
            }
            crate::chat_log::append_rewind_note(session_key, &note);
            info!(
                "[AgentLoop] rewind 完成: session={session_key} idx={report_index} 撤掉 {rewind_removed_rows} 行; 文件回滚 写 {} 删 {} 失败 {}; file_restore={file_restore}; forced={forced}",
                written.len(),
                deleted.len(),
                restore_failures.len()
            );
        }

        // 4) 压 undo 栈（截断成功后才压——失败路径不留脏条目）。
        let redoable = !removed.is_empty();
        if redoable {
            let kept_rows_hash = kept_rows_fingerprint(&rows[..cut]);
            // undo 完成时刻的实时盘面快照（文件恢复已生效）——redo 冲
            // 突预检的漂移基线。取不到（JSON 形态/tree 写失败）= None，扫
            // 描诚实跳过。
            let undo_disk_tree = self
                .attached_checkpoint()
                .and_then(|cp| cp.current_tree_hex());
            let mut stacks = self.rewind_undo_stacks.lock();
            let stack = stacks.entry(session_key.to_string()).or_default();
            stack.push_back(RewindUndoEntry {
                removed_rows: removed,
                kept_count: cut,
                restore_turn,
                forward_tree,
                forward_files,
                post_tree,
                kept_rows_hash,
                undo_disk_tree,
                rewound_fps,
                redo_partial_written: Vec::new(),
            });
            while stack.len() > REWIND_UNDO_STACK_CAP {
                stack.pop_front();
            }
        }
        // 栈条目已接管 forward_tree 的 gc 保护（undo_stack_tree_refs 读得到
        // ），在途注册注销；redoable=false 时不经过这里，guard drop 兜底。
        _gc_inflight.defuse();

        Ok(serde_json::json!({
            "session_key": session_key,
            "message_index": report_index,
            "kept_count": cut,
            "removed_count": rows.len() - cut,
            // 真实消息行数（过滤旧注记行；removed_count 保持 raw 是 wire
            // 契约不动——additive 字段给 toast/维护尾巴用，raw 灌水形态
            // 见注记行批次：回退→重问→再回退常见流中移除集合混旧注记）。
            "removed_messages": rewind_removed_rows,
            "restore_turn": restore_turn,
            "keep_files": keep_files,
            "file_restore": file_restore,
            "file_restore_note": file_note,
            // BUG-20261217-017：部分退役窗口未回滚路径（file_restore=partial
            // 时非空；applied/skipped 恒空——skipped 的根因在 file_restore_note）。
            "retired_paths": retired_paths,
            "restored_files": { "written": written, "deleted": deleted },
            "restore_failures": restore_failures.iter().map(|(p, e)| {
                serde_json::json!({ "path": p, "error": e })
            }).collect::<Vec<_>>(),
            "redoable": redoable,
            "forced": forced,
            "unchecked_paths": report.unchecked_paths,
        }))
    }

    /// checkpoint gc 的**下界查询口**——
    /// 全会话 undo/redo 栈条目引用的全部影子 tree hex（forward/post/undo
    /// 盘面三族）+ 回退中尚未压栈的 forward_tree 在途保护集
    /// 。gc 据此把这些 tree 并入保留集（栈是内存态，
    /// gc 掉栈里引用的 tree = redo 文件恢复必炸）。栈为内存态、重启即丢，
    /// 重启后无栈约束属设计语义（gc 不需要跨重启保守）。
    pub fn undo_stack_tree_refs(&self) -> Vec<String> {
        let mut refs: Vec<String> = {
            let stacks = self.rewind_undo_stacks.lock();
            stacks
                .values()
                .flat_map(|stack| {
                    stack.iter().flat_map(|e| {
                        [
                            e.forward_tree.clone(),
                            e.post_tree.clone(),
                            e.undo_disk_tree.clone(),
                        ]
                    })
                })
                .flatten()
                .collect()
        };
        refs.extend(self.gc_inflight_trees.lock().keys().cloned());
        refs
    }

    /// redo：弹本会话 undo 栈顶，反向恢复——被截断的行 VERBATIM 回填
    /// jsonl，文件恢复到 undo 时刻的影子 tree。行数/行身份/tree 基线三重
    /// 陈旧性守卫：undo 之后该会话有任何新消息（含 clear 后同数重填——
    /// 行数守卫的盲区）、或任何地方有新 checkpoint turn
    /// （工作区变过），诚实拒绝（弹出的条目作废）。
    ///
    /// 诚实边界：redo 不重建 checkpoint 索引（undo 时 turn-*.json 已清），
    /// redo 过的区间无法再次 rewind；文件只恢复工作区内（tree 覆盖范围）。
    /// 会话闸：经 [`Self::under_history_gate`] 真互斥（同 rewind 家族）。
    ///
    /// 影响面注记（2026-11-25 用户裁决=维持边界）：边界**只覆盖被恢复的
    /// 旧区间，不扩散**——①undo 只清被截区间内的 checkpoint 条目，锚之前
    /// 的条目不动；②区间内的点再次 rewind：对话截断仍可做、文件回滚诚实
    /// 跳过（BUG-20261112-110 带 note 不谎报 applied）；③**区间之前的点
    /// 完全不受影响**（索引/冲突预检/force 全套完好）；④redo 之后的新
    /// turn 照常挂载 checkpoint 条目，**新工作完全正常可 rewind**。
    /// 另：rewind 与 redo 之间夹任何新消息 = redo 诚实拒绝（条目作废，
    /// 三重陈旧性守卫——是保护不是能力缺失）。
    pub async fn redo_rewind(&self, session_key: &str) -> Result<serde_json::Value, String> {
        self.redo_rewind_with_force(session_key, false).await
    }

    /// 带 force 的 redo——冲突预检（见
    /// `redo_rewind_inner`）检出外部漂移且未 force 时拒绝（结构化 blocked
    /// 回执，对齐 rewind 冲突块形态）；force=true 强过（审计留痕，回执带
    /// `forced: true`）。
    pub async fn redo_rewind_with_force(
        &self,
        session_key: &str,
        force: bool,
    ) -> Result<serde_json::Value, String> {
        self.under_history_gate(session_key, "重做", || {
            self.redo_rewind_inner(session_key, force)
        })
        .await
    }

    /// redo 的 pop 单点（BUG-20261106-040）：弹出栈顶条目的**同时**把条目
    /// 三族 tree 注册进 gc 在途保护集——pop 与保护注册之间零窗口，redo 全程
    /// （含 blocked 还栈前的慢操作段）forward_tree 闭包不被并发 gc 清掉。
    /// 返回 guard 供调用方持有至函数退出（Drop 注销；blocked 路径先还栈、
    /// 栈条目接管保护、再注销）。
    pub(crate) fn pop_undo_entry_for_redo(
        &self,
        session_key: &str,
    ) -> Option<(RewindUndoEntry, RedoInflightGuard<'_>)> {
        let entry = self
            .rewind_undo_stacks
            .lock()
            .get_mut(session_key)
            .and_then(|s| s.pop_back())?;
        let guard = RedoInflightGuard::for_entry(self, &entry);
        guard.register();
        Some((entry, guard))
    }

    async fn redo_rewind_inner(
        &self,
        session_key: &str,
        force: bool,
    ) -> Result<serde_json::Value, String> {
        // 重写窗口登记（同 rewind_from_cut）——redo 的
        // 截断写回同样以整文件重写落盘，守卫 1 读取与截断之间的绕闸追加
        // （busy 回绝留痕 / snooze 唤醒行）会被静默吞掉。
        let _rewrite_window = crate::chat_log::history_rewrite_begin(session_key);
        // BUG-20261106-040 + R7 复评整改：pop 经 RAII 还栈 guard——条目
        // 三族 tree 即刻进在途保护集，后续慢操作（全量读/指纹/冲突扫描/
        // restore）期间并发 gc 不清对象；全部早退路径默认还栈（显式
        // consume 除外），panic/unwind 不再静默销毁条目。
        let mut popped = PoppedRedoEntry::pop(self, session_key)
            .ok_or_else(|| "没有可重做的回退（先执行一次消息级回退）".to_string())?;

        // 守卫 1：会话行数未变（undo 后没发过新消息）。回退注记行豁免
        // （2026-12-31 回退注记持久面批）：undo 后 jsonl 尾部可能只有本
        // 次回退自身的注记行（note_kind=rewind）——它不是新对话消息，按
        // 过滤口径比对（保留区间原样 + 尾部注记行剔除后，行数/指纹均须
        // 与 undo 时刻一致）。注记恒追加在尾，保留区间内的注记行是更早
        // 历史的组成部分，两侧口径同含（push 侧指纹取 rows[..cut] 原样，
        // 与此一致）。
        // 全量读同步阻塞 IO 直跑 tokio worker（非热路径
        // 不改变占住 worker 的机制），spawn_blocking 移出。
        let (rows, _total, _, _) = {
            let key = session_key.to_string();
            tokio::task::spawn_blocking(move || {
                crate::chat_log::read_chat_log(&key, usize::MAX, None)
            })
            .await
            .map_err(|e| format!("redo task join failed: {e}"))?
        };
        let kept_expected = popped.entry().kept_count;
        let mut live_rows: Vec<serde_json::Value> =
            rows.iter().take(kept_expected).cloned().collect();
        for r in rows.iter().skip(kept_expected) {
            if !crate::chat_log::row_is_rewind_note(r) {
                live_rows.push(r.clone());
            }
        }
        if live_rows.len() != kept_expected {
            let e = popped.consume(); // 陈旧作废（行数已变——回栈也永不可重做）
            return Err(format!(
                "回退后产生了新消息，redo 已失效（期望 {} 行，实际 {} 行）",
                e.kept_count,
                rows.len()
            ));
        }
        // 守卫 1b：行身份指纹——行数相同但内容已变
        // （clear 后重填到 kept_count 行等）也判陈旧。旧守卫只查行数，
        // 同数重填会放行并把 removed_rows verbatim 回填进无关对话。
        // 口径 = 上方过滤后的 live_rows（与 push 侧 rows[..cut] 原样指纹
        // 同含保留区间内的历史注记行）。
        if kept_rows_fingerprint(&live_rows) != popped.entry().kept_rows_hash {
            popped.consume(); // 陈旧作废（内容已变——回栈也永不可重做）
            return Err("回退后会话内容已变化，redo 已失效（行数未变但内容不同）".to_string());
        }
        // 守卫 2：工作区 tree 基线未变（本会话 scope 内 undo 后没有新
        // checkpoint turn）。基线两侧同口径（会话收窄）：post 在 undo 侧
        // scoped 截断后采集，其他会话的存量条目两侧同现不构成「变化」；
        // 其他会话 undo 后**新** begin 的 turn 也不参与本侧口径（它们的
        // 全树 restore 盘面波及由下方冲突预检按路径级 diff 拦截——那里
        // blocked 可重试，且不影响本会话 redo 能力）。守卫失败 = 还栈 +
        // blocked（与其他阻塞路径同契约；直接 Err 会销毁条目——
        // removed_rows 是被回退对话行的唯一副本，随条目丢失 = redo 安全
        // 网永久失效）。
        let cur_tree = self
            .attached_checkpoint()
            .and_then(|cp| cp.latest_tree_hex_scoped(Some(session_key)));
        if cur_tree != popped.entry().post_tree {
            popped.restore();
            warn!(
                "[AgentLoop] redo tree 基线守卫拒绝（会话 checkpoint 基线漂移）——undo 条目已还栈可重试：session={session_key}"
            );
            return Ok(serde_json::json!({
                "blocked": true,
                "reason": "tree_baseline_changed",
                "session_key": session_key,
                "note": "回退后会话 checkpoint 基线发生了未预期的变化，redo 已阻塞——条目已保留，可排查后重试",
            }));
        }

        // redo 冲突预检——undo→redo 窗口内的外部
        // 改动（IDE 手改等）不产生新 checkpoint turn，上面三守卫全盲
        // （守卫 2 的基线在 undo 时已被截断索引钉住，索引外漂移不可）。
        // 以 **undo 完成时刻的实时盘面**（undo_disk_tree）为基线 diff 当前
        // 盘面——基线不能用 forward_tree：回退本身就会把文件搬离前向目标
        // （恢复到 begin 态），拿它当基线会把合法回退误报成漂移。检出路径
        // = redo restore 将碾掉且非回退本身造成的面（含外部新建文件——
        // restore 对 Added 路径做删除）。冲突且未 force = 拒绝（结构化
        // blocked 回执，对齐 rewind 冲突块形态）；force 强过（审计留痕）。
        // 基线不可用（JSON 形态 / tree 写失败）= None，诚实跳过（前向
        // 恢复本就带不完整注记，best-effort 语义不变）。
        let mut drifted = match (
            popped.entry().undo_disk_tree.as_deref(),
            self.attached_checkpoint(),
        ) {
            (Some(hex), Some(cp)) => cp.conflict_scan_since_tree(hex),
            _ => None,
        }
        .unwrap_or_default();
        // JSON 快照形态漂移预检（BUG-20261215-015）：forward_files 载体
        // 在场时 undo_disk_tree 是 None（JSON 形态无 tree），上方扫描全盲
        // ——按 rewound_fps 逐路径对照现盘补扫（undo 完成时刻 vs redo 此
        // 刻），检出并入 drifted 走下方统一冲突/force 流。文件缺席 = 指纹
        // None ≠ 在盘基线 → 按漂移报（redo 会重建它，覆盖检测语义与在盘
        // 路径一致；基线同为 None = undo 前已不在且现在仍不在 = 无漂移）。
        if !popped.entry().forward_files.is_empty() {
            let cp_root = self.attached_checkpoint().map(|cp| cp.root().to_path_buf());
            if let Some(root) = cp_root.as_deref() {
                for (rel, base_fp) in &popped.entry().rewound_fps {
                    if disk_fingerprint(root, rel) != *base_fp && !drifted.contains(rel) {
                        drifted.push(rel.clone());
                    }
                }
            }
        }
        // 续作（复评，R2 指纹化）：redo 自身已写到前向态的路径不算外部
        // 漂移——豁免 = 路径匹配 **且** 现盘指纹 == 还栈时刻指纹。期间被
        // 外部改过的自恢复面不再豁免（指纹不等 → 留 drifted 走冲突/force
        // 流——旧实现只按路径豁免，外部改动落同路径会被静默碾掉）。指纹
        // 不可算（store 未挂载）= 不豁免（保守：无法验证 = 按漂移报）。
        // 诚实边界：恰好同内容的外部改动与之不可分辨（内容等值豁免的覆盖
        // 语义与 force 一致，豁免仍是刻意的）。
        let cp_root = self.attached_checkpoint().map(|cp| cp.root().to_path_buf());
        drifted.retain(|p| {
            !popped.entry().redo_partial_written.iter().any(|(wp, fp)| {
                wp == p
                    && cp_root
                        .as_deref()
                        .map(|r| disk_fingerprint(r, p))
                        .is_some_and(|now| &now == fp)
            })
        });
        if !drifted.is_empty() && !force {
            // 条目还栈：冲突拒绝是「等用户确认」的可重试阻塞点，不是终态
            // ——R7 guard 还栈（pop_back/push_back 同端，栈序不变），否则
            // 前端「确认覆盖 → force 重试」会撞「没有可重做的回退」。
            popped.restore();
            warn!(
                "[AgentLoop] redo 冲突预检拒绝：session={session_key} 检出 {} 个回退窗口内外部修改的路径（force 可强过）: {:?}",
                drifted.len(),
                drifted
            );
            return Ok(serde_json::json!({
                "blocked": true,
                "reason": "conflict",
                "session_key": session_key,
                "drifted_paths": drifted,
                "note": "回退窗口内外部修改了以上文件，redo 的文件恢复将覆盖这些改动；确认覆盖请带 force 重试",
            }));
        }
        let forced = force && !drifted.is_empty();
        if forced {
            warn!(
                "[AgentLoop] redo 冲突被 force 强过（审计留痕）：session={session_key} 覆盖 {} 个外部漂移路径: {:?}",
                drifted.len(),
                drifted
            );
        }

        // 1) 文件前向恢复（续作：恢复不完整走 blocked 提前返回，见下；
        // 失败项带原因进 blocked 回执，不再静默空转）。
        let mut file_restore = "skipped";
        let mut file_note: Option<String> = None;
        // 成功路径恒空（失败走上方 blocked 提前返回）——字段保留为响应形状
        // 稳定性（前端/工具可统一读取）。
        let restore_failures: Vec<(String, String)> = Vec::new();
        let mut written: Vec<String> = Vec::new();
        let mut deleted: Vec<String> = Vec::new();
        match (
            popped.entry().forward_tree.as_deref(),
            self.attached_checkpoint(),
        ) {
            (Some(hex), Some(cp)) => match cp.restore_to_tree(hex) {
                Ok(report) => {
                    if report.ok() {
                        written = report.written;
                        deleted = report.deleted;
                        file_restore = "applied";
                    } else {
                        // 续作（复评）：前向恢复不完整 = 零推进，
                        // 对齐 rewind 侧对称失败契约——旧
                        // 形态吞掉失败后照常回填：文件没恢复、对话已回填、条
                        // 目被消耗，三态错位且不可重试。现在：条目还栈（带自
                        // 恢复面记录，重试时冲突预检豁免），回填不做，结构化
                        // blocked 回执。重试安全：已恢复到位的文件 restore 见
                        // 内容一致 → 跳过，剩余路径续补。
                        let partial = !report.written.is_empty() || !report.deleted.is_empty();
                        let restore_turn = popped.entry().restore_turn;
                        // R2：还栈时刻盘面指纹（written = 恢复后内容态，
                        // deleted = 缺席哨兵 None）——重试豁免按「路径 +
                        // 指纹相等」判定。
                        popped.entry_mut().redo_partial_written.extend(
                            report
                                .written
                                .iter()
                                .chain(report.deleted.iter())
                                .map(|p| (p.clone(), disk_fingerprint(cp.root(), p))),
                        );
                        popped.restore();
                        warn!(
                            "[AgentLoop] redo 前向恢复不完整（{} 成功 / {} 失败）——行回填未做、undo 条目已还栈可重试：session={session_key} 失败项={:?}",
                            report.written.len() + report.deleted.len(),
                            report.failures.len(),
                            report.failures,
                        );
                        return Ok(serde_json::json!({
                            "blocked": true,
                            "reason": "restore_failed",
                            "session_key": session_key,
                            "restore_turn": restore_turn,
                            "file_restore": if partial { "partial" } else { "failed" },
                            "restore_failures": report.failures.iter().map(|(p, e)| {
                                serde_json::json!({ "path": p, "error": e })
                            }).collect::<Vec<_>>(),
                            "note": "文件恢复不完整，会话对话未改动——解决失败原因后可重试本操作",
                        }));
                    }
                }
                Err(e) => {
                    // （续作复评）：Err 臂对齐上方 Ok-不-ok 臂的零推进契约
                    // ——影子库 open 失败（checkpoints.git 被清理/损坏/被
                    // 外部进程独占）= 前向恢复整体不可用。旧形态只记 note
                    // 照常回填 + 消耗条目：文件没恢复、对话已重做、条目被
                    // 消耗（removed_rows 唯一副本随条目丢失），三态错位且
                    // 不可重试。现在：条目还栈、回填不做、结构化 blocked
                    // 回执——解决影子库可用性后可重试。
                    let restore_turn = popped.entry().restore_turn;
                    popped.restore();
                    warn!(
                        "[AgentLoop] redo 前向恢复整体失败（{e}）——行回填未做、undo 条目已还栈可重试：session={session_key}"
                    );
                    return Ok(serde_json::json!({
                        "blocked": true,
                        "reason": "restore_failed",
                        "session_key": session_key,
                        "restore_turn": restore_turn,
                        "file_restore": "failed",
                        "restore_failures": [],
                        "note": format!("文件恢复失败（{e}），会话对话未改动——解决失败原因后可重试本操作"),
                    }));
                }
            },
            (Some(_), None) => file_note = Some("checkpoint store 未挂载，文件未恢复".to_string()),
            (None, _) if !popped.entry().forward_files.is_empty() => {
                // JSON 快照形态前向恢复（BUG-20261215-015）：forward_files
                // 载体在场时逐路径内容回放——`restore_to_tree` 仅 git 形态
                // 可用，JSON 形态恒 Err（「影子库不可用（JSON 形态）」）→
                // 旧行为：blocked 回执谎称「可重试」但失败是结构性的（JSON
                // 无影子树，重试永不可能成功），undo 之后 redo 永久死端。
                // 载体在 undo 时刻捕获（rewind_from_cut），redo 把被截窗口
                // 声明的路径逐字节还原到 undo 前实况（None = undo 前已不在
                // → 删除臂，fsutil 韧性包装）。漂移已在上文按 rewound_fps
                // 补扫并入统一冲突/force 流，此处直接施用。
                match self.attached_checkpoint() {
                    Some(cp) => {
                        let root = cp.root().to_path_buf();
                        let forward = popped.entry().forward_files.clone();
                        let mut apply_failures: Vec<(String, String)> = Vec::new();
                        for (rel, content) in &forward {
                            let abs = root.join(rel);
                            let r: std::io::Result<()> = match content {
                                Some(bytes) => {
                                    if let Some(dir) = abs.parent() {
                                        let _ = std::fs::create_dir_all(dir);
                                    }
                                    match std::fs::write(&abs, bytes) {
                                        Ok(_) => {
                                            written.push(rel.clone());
                                            Ok(())
                                        }
                                        Err(e) => Err(e),
                                    }
                                }
                                None => {
                                    // undo 删除臂已到位（文件已缺席）= 幂等
                                    // 跳过，不进 deleted（重试/双重 redo 不报
                                    // 假失败；与 git restore 的缺席跳过同语义）。
                                    if !abs.exists() {
                                        Ok(())
                                    } else {
                                        match nemesis_utils::fsutil::remove_file_retry(&abs) {
                                            Ok(_) => {
                                                deleted.push(rel.clone());
                                                Ok(())
                                            }
                                            Err(e) => Err(e),
                                        }
                                    }
                                }
                            };
                            if let Err(e) = r {
                                apply_failures.push((rel.clone(), e.to_string()));
                            }
                        }
                        if apply_failures.is_empty() {
                            file_restore = "applied";
                        } else {
                            // 零推进契约（对齐 git 臂）：条目还栈（带自恢
                            // 复面指纹，重试豁免）+ 回填不做 + 结构化 blocked
                            // 回执。重试安全：已施用到位的路径重放同内容
                            // 幂等，剩余路径续补。
                            let restore_turn = popped.entry().restore_turn;
                            let partial = !written.is_empty() || !deleted.is_empty();
                            popped.entry_mut().redo_partial_written.extend(
                                written
                                    .iter()
                                    .chain(deleted.iter())
                                    .map(|p| (p.clone(), disk_fingerprint(&root, p))),
                            );
                            popped.restore();
                            warn!(
                                "[AgentLoop] redo 前向恢复不完整（{} 成功 / {} 失败）——行回填未做、undo 条目已还栈可重试：session={session_key} 失败项={:?}",
                                written.len() + deleted.len(),
                                apply_failures.len(),
                                apply_failures,
                            );
                            return Ok(serde_json::json!({
                                "blocked": true,
                                "reason": "restore_failed",
                                "session_key": session_key,
                                "restore_turn": restore_turn,
                                "file_restore": if partial { "partial" } else { "failed" },
                                "restore_failures": apply_failures.iter().map(|(p, e)| {
                                    serde_json::json!({ "path": p, "error": e })
                                }).collect::<Vec<_>>(),
                                "note": "文件恢复不完整，会话对话未改动——解决失败原因后可重试本操作",
                            }));
                        }
                    }
                    None => file_note = Some("checkpoint store 未挂载，文件未恢复".to_string()),
                }
            }
            (None, _) => {
                // 无锚 undo（restore_turn=None：旧行无标记/无 store 时代
                // 区间）的 redo：对称语义——undo 只截断对话未碰文件，
                // redo 同样只回填对话不碰文件。有锚但无影子 tree
                // （JSON 形态/该区间无变更）才走泛化 note。
                file_note = Some(if popped.entry().restore_turn.is_none() {
                    "该回退当时未回滚文件（被截区间无 checkpoint 标记），redo 仅回填对话"
                        .to_string()
                } else {
                    "无影子 tree（JSON 形态或该区间无变更），文件未恢复".to_string()
                })
            }
        }

        // 2) 行回填（verbatim——原时间戳/标记原样回来）。用守卫同源的
        // 过滤口径 live_rows——尾部注记行（本次撤销回退要抹掉的那条
        // 「已回退…」注记）不回写，保留区间内的历史注记行原样保留。
        let mut all = live_rows;
        all.extend(popped.entry().removed_rows.iter().cloned());
        let expected = all.len();
        let n = crate::chat_log::truncate_chat_log_rows(session_key, &all);
        if n != expected {
            // 写回失败是可重试阻塞点（文件占用/磁盘瞬时问题），不是终态
            // ——与上方冲突路径同语义：条目必须还栈（removed_rows 是被回
            // 退对话行的唯一副本，丢了 = 永久丢失且无法重试）。
            // 续作（R2 指纹化）：文件恢复此番已生效（written/deleted），
            // 还栈时记录自恢复面 + 还栈时刻盘面指纹——重试的冲突预检按
            // 「路径 + 指纹相等」豁免（盘面上的它们是本操作自己写的，不是
            // 外部漂移；期间被外部改过 = 指纹不等 = 留 drifted）。
            let fp_root = self.attached_checkpoint().map(|cp| cp.root().to_path_buf());
            popped.entry_mut().redo_partial_written.extend(
                written.iter().chain(deleted.iter()).map(|p| {
                    let fp = fp_root.as_deref().and_then(|r| disk_fingerprint(r, p));
                    (p.clone(), fp)
                }),
            );
            popped.restore();
            // BUG-20261211-007：usize::MAX = 未生效哨兵，不按行数口径打印。
            let n_desc = if n == usize::MAX {
                "未生效（回填被拒绝）".to_string()
            } else {
                format!("写 {n} 行")
            };
            warn!(
                "[AgentLoop] redo 回填写回不完整（期望 {expected} 行，{n_desc}）——jsonl 保留原样，undo 条目已还栈可重试"
            );
            return Err("会话日志写回失败，重做未生效（会话保持回退态）".to_string());
        }

        // R7：redo 全部生效——条目显式消费（不再回栈）。
        let entry = popped.consume();

        // BUG-20261229-001：redo 写回凭证——被重做区间的封印条目已随更早
        // 回退退役（redo 不重建索引，2026-11-25 用户裁决边界），前向恢复刚
        // 写回的路径在索引里无活条目背书；更早区间再次 rewind 的冲突预检
        // 会拿陈旧封印指纹把这份合法写回误判「外部修改」逼 force（注记 ③
        // 「区间之前的点完全不受影响」被破坏，R6882 实机复现）。施用完成
        // 时刻的盘面指纹落 store 凭证层（仅预检豁免证据，不重建索引）；
        // 落盘失败只降级（凭证缺席=冲突预检维持既有拦截，安全侧），不影
        // 响 redo 成败。
        if (!written.is_empty() || !deleted.is_empty())
            && let Some(cp) = self.attached_checkpoint()
        {
            let root = cp.root().to_path_buf();
            let vouched = written
                .iter()
                .chain(deleted.iter())
                .map(|p| (p.clone(), disk_fingerprint(&root, p)))
                .collect();
            cp.record_redo_seal(session_key, vouched);
        }

        // BUG-20261205-003：redo 回填按 append 语义补账——回填写入走
        // truncate_chat_log_rows 原样重写，其差集只记「本次被删行」（redo
        // 场景恒空），回填行若无此事件，账本对会话现状的重建在 redo 后
        // 永久少 restored_count 行。sha-only（行已回 chat_log 本体）。
        if !entry.removed_rows.is_empty() {
            crate::event_ledger::ledger_record(
                session_key,
                crate::event_ledger::LedgerOp::Append,
                "chat_log",
                entry
                    .removed_rows
                    .iter()
                    .map(|v| crate::event_ledger::LedgerRow::from_chat_row(v, false))
                    .collect(),
            );
        }

        // 重做注记行 + 审计链扩面（2026-12-31，对称 rewind 批）：回填
        // 写入成功后——①往 jsonl 追加 note_kind=rewind 注记（文本区分
        // 「已撤销回退」），随后续 rewind 截断自然消亡（它在被恢复区间
        // 之后；本函数内不再有重写，无「写了被吞」面）；②所有提交成功
        // 的 redo 落 Merkle 审计链（此前只记 force 强过漂移预检的 redo
        // ——覆盖 undo→redo 窗口内的外部漂移是高影响操作，tracing 日志
        // 轮转即失，审计链才是「留痕」的诚实形态）。审计链未启用（默认
        // 关）= None：force 分支保留 warn 兜底，常规分支 debug 兜底（
        // 下方 info! + 会话注记行已承载可见性）。
        // 计数只数真实消息行（与 rewind 注记同口径）：removed_rows 里
        // VERBATIM 回填的旧注记行是记账不是对话，不灌水。
        let redo_restored_rows = entry
            .removed_rows
            .iter()
            .filter(|r| !crate::chat_log::row_is_rewind_note(r))
            .count();
        let mut note = format!(
            "已撤销回退：恢复 {redo_restored_rows} 条消息；文件回滚：写 {} / 删 {}",
            written.len(),
            deleted.len()
        );
        for p in &written {
            note.push_str(&format!("\n· 恢复 {p}"));
        }
        for p in &deleted {
            note.push_str(&format!("\n· 删除 {p}"));
        }
        for (p, e) in &restore_failures {
            note.push_str(&format!("\n· ⚠ 未恢复 {p}：{e}"));
        }
        if forced {
            note.push_str("\n（强制覆盖冲突预检）");
        }
        crate::chat_log::append_rewind_note(session_key, &note);
        info!(
            "[AgentLoop] redo 完成: session={session_key} 恢复 {redo_restored_rows} 行; 文件回滚 写 {} 删 {} 失败 {}; forced={forced}",
            written.len(),
            deleted.len(),
            restore_failures.len()
        );
        #[cfg(feature = "security")]
        if let Some(plugin) = self.security.security_plugin.as_ref() {
            let decision = if forced { "forced" } else { "applied" };
            let mut reason = format!(
                "redo 提交：恢复 {} 行；文件回滚 写 {} 删 {} 失败 {}（forward_tree={:?}）",
                redo_restored_rows,
                written.len(),
                deleted.len(),
                restore_failures.len(),
                entry.forward_tree
            );
            if forced {
                reason.push_str(&format!(
                    "；force 覆盖 {} 个回退窗口内外部漂移路径",
                    drifted.len()
                ));
            }
            let recorded = plugin.append_direct_audit_event(
                "session.redo",
                "redo_rewind",
                "user",
                "wsapi",
                &format!("{session_key}#restored={redo_restored_rows}"),
                decision,
                &reason,
            );
            if recorded.is_none() {
                if forced {
                    warn!("[AgentLoop] redo force 审计链未启用，仅日志留痕");
                } else {
                    debug!("[AgentLoop] redo 审计链未启用（默认关），已落会话注记行与日志");
                }
            }
        }

        // 3) SessionStore 丢缓存（同 rewind——从回填后的 jsonl 重建）。
        if let Some(store) = self.session_store() {
            store.clear_session(session_key);
        }

        Ok(serde_json::json!({
            "session_key": session_key,
            "restored_count": entry.removed_rows.len(),
            // 真实消息行数（过滤旧注记行；restored_count 保持 raw 是 wire
            // 契约不动——additive 字段给 toast 用，同 removed_messages）。
            "restored_messages": redo_restored_rows,
            "kept_count": entry.kept_count,
            "restore_turn": entry.restore_turn,
            "file_restore": file_restore,
            "file_restore_note": file_note,
            "restored_files": { "written": written, "deleted": deleted },
            "restore_failures": restore_failures.iter().map(|(p, e)| {
                serde_json::json!({ "path": p, "error": e })
            }).collect::<Vec<_>>(),
            "forced": forced,
            "drifted_paths": drifted,
        }))
    }

    /// checkpoint store 已挂载时克隆出 Arc（`rewind_to_message` /
    /// `redo_rewind` 的共享读法）。
    pub(crate) fn attached_checkpoint(&self) -> Option<Arc<crate::checkpoint::CheckpointStore>> {
        self.security.checkpoint_store.read().as_ref().cloned()
    }

    /// （devtool-upgrade）：会话级文件 diff——某文件「最早
    /// checkpoint 基线（pre-edit 态）vs 现盘」的 unified diff。
    ///
    /// 基线 = checkpoint 索引里首个声明过该文件的条目（git 形态读影子
    /// tree 的 blob；JSON 形态用快照 content；索引 store 全局——多会话
    /// 共改同一文件时基线取更早 turn，语义是「最早已知 pre-edit 态」）。
    /// 文件已不在磁盘 → head 视为空串（diff 呈全删）+ `head_on_disk:
    /// false` 诚实标注；diff 为空 → note 说明（可能已被回退/手动恢复）。
    /// `session_key` v1 只用于将来按会话收窄基线（现留参保调用形状稳定）。
    ///
    /// 树接口一律走 `repo_relative_path` 归一——影子
    /// tree 条目是 repo 相对形态，声明/查询串常态是工具入参逐字（绝对路
    /// 径），原样喂 `tree.get_path` 被 git2 拒（"should be relative, not
    /// a windows prefix"）。工作区外（hybrid）拿不到 repo 相对形态 → 落
    /// 回 `files[].content` 内容快照。
    pub async fn session_file_diff(
        &self,
        _session_key: &str,
        path: &str,
    ) -> Result<serde_json::Value, String> {
        let cp = self
            .attached_checkpoint()
            .ok_or_else(|| "checkpoint 未挂载，无法对比会话文件变更".to_string())?;
        let rel = cp.repo_relative_path(path);
        let base = cp.base_for_path(path).or_else(|| {
            rel.as_deref()
                .and_then(|r| if r == path { None } else { cp.base_for_path(r) })
        });
        let base = base.ok_or_else(|| {
            "该文件无 checkpoint 基线（未在本会话声明变更，或基线已被回退清除）".to_string()
        })?;

        // 基线内容：git 形态从影子 tree 读 blob（repo 相对路径）；JSON
        // 形态 / 工作区外 hybrid 用快照 content。
        let base_content = match (&base.tree, rel.as_deref()) {
            (Some(tree), Some(rel_path)) => {
                cp.read_file_from_tree(tree, rel_path)?.unwrap_or_default()
            }
            (Some(_), None) => base.content.clone().unwrap_or_default(),
            (None, _) => base.content.clone().unwrap_or_default(),
        };

        // 现盘内容：缺文件 = 空 head（diff 呈全删）+ head_on_disk=false。
        // `..` 段显式拒绝（Path::join 原样保留 `..` → root 外越界读盘）：
        // 声明侧在工具执行与边界校验之前登记（tool_dispatch preview 阶段），
        // 被 WorkspaceBoundary 拒绝的 `..\..\x` 写尝试也会留声明、
        // base_for_path 同串命中——不挡的话 diff head 会把越界文件现盘
        // 内容整体带出（safe_path 侧本就拒 `..`，此处补齐同语义）。
        // rel=Some 的路径不可能含 `..`（repo_relative_path 返 None），
        // 本闸只拦 raw 形态；界外绝对路径（root.join 整体替换形态）保留
        // ——工作区外 hybrid 快照的合法 diff 场景依赖它，且需要用户主动
        // 点名同串路径，非注入面。
        if path.split(['/', '\\']).any(|seg| seg == "..") {
            return Err("路径含 `..` 段，拒绝读取（越界防护）".to_string());
        }
        let abs = cp.root().join(rel.as_deref().unwrap_or(path));
        let (head_content, head_on_disk) = match tokio::fs::read(&abs).await {
            Ok(bytes) => (String::from_utf8_lossy(&bytes).into_owned(), true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (String::new(), false),
            Err(e) => return Err(format!("读取现盘文件失败: {e}")),
        };

        let diff = crate::loop_tools::edit_hint::unified_diff(path, &base_content, &head_content);
        let note = if !head_on_disk {
            "文件已不在磁盘（对照基线呈全删除）".to_string()
        } else if diff.is_empty() {
            "当前内容与基线无差异（可能已被回退或手动恢复）".to_string()
        } else {
            String::new()
        };
        Ok(serde_json::json!({
            "path": path,
            "backend": if base.tree.is_some() { "git" } else { "json" },
            "base_turn": base.turn,
            "diff": diff,
            "head_on_disk": head_on_disk,
            "note": note,
        }))
    }
}
