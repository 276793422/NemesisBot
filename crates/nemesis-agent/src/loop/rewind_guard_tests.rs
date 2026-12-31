// R840 回归锁：rewind/redo 守卫面七处修复的编排测试（git 影子形态为主）。
//
// - H-1（外部新文件保护）：空闲期新文件默认拒绝（force 显式强过）；
//   turn 窗口内的产物不拦——同一回退里按诞生时刻区分两类未声明文件。
// - M-1（redo 前向恢复整体失败）：影子库不可用时零推进 + 条目还栈可重试，
//   removed_rows 唯一副本不随失败销毁。
// - M-2（双形态声明）：同文件以相对/绝对两形态先后声明不再误报冲突。
// - M-3（守卫 2 会话收窄）：其他会话 undo 后零盘面 begin 不再击穿 redo；
//   （真盘面波及改由冲突预检拦截的契约更新见 e3_tests r71stale）。
// - L-2（session_file_diff 越界闸）：`..` 段路径拒绝读取。
// - L-3（dedup_file_changes_with_key）：去重键注入纯函数。

use super::*;
use crate::chat_log::{delete_chat_log, read_chat_log};

// —— 空 provider：编排测试不走 dispatch/LLM ——

struct R840NoopProvider;

#[async_trait]
impl LlmProvider for R840NoopProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "ok".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

fn r840_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: None,
        system_prompt_split: None,
        max_turns: 5,
        tools: vec![],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn r840_uniq_key(tag: &str) -> String {
    format!(
        "test:r840guard:{}:{}",
        tag,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

fn r840_modify(rel: &str) -> FileChange {
    FileChange {
        path: rel.to_string(),
        kind: FileChangeKind::Modify,
    }
}

/// 按真实写入形态摆行：user 行带 checkpoint_turn 标记。
fn r840_append(key: &str, role: &str, content: &str, turn: Option<usize>) {
    crate::chat_log::append_chat_log_meta(
        key,
        role,
        content,
        &crate::chat_log::ChatLogMeta {
            checkpoint_turn: turn,
            ..Default::default()
        },
    )
}

/// git 影子形态 + 封印链两轮摆法（同 p20 stage_sealed_two_turns 姿态）：
/// 每 turn begin → 工具写盘 → snapshot 声明 → seal_turn 收尾封印 → 行落盘。
/// turn1 完成态 code.txt=v2、turn2 完成态 v3（均已封印）。
async fn stage_sealed_git(tag: &str) -> (AgentLoop, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    git2::Repository::init(&root).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    let al = AgentLoop::new(Box::new(R840NoopProvider), r840_config());
    let store = Arc::new(crate::checkpoint::CheckpointStore::new(None, root.clone()));
    assert_eq!(
        store.backend(),
        crate::checkpoint::CheckpointBackend::Git,
        "root/.git 目录 → git 影子 backend"
    );
    al.set_checkpoint_store(store);
    let key = r840_uniq_key(tag);
    delete_chat_log(&key);

    let cp = al.attached_checkpoint().unwrap();

    // turn 1：begin → 写 v2 → 声明 → 封印 → 行落盘。
    cp.begin(1, "turn 1");
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    cp.snapshot(&r840_modify("code.txt")).await;
    cp.seal_turn(1);
    r840_append(&key, "user", "turn 1 q", Some(1));
    r840_append(&key, "assistant", "turn 1 a", None);

    // turn 2：begin → 写 v3 → 声明 → 封印 → 行落盘。
    cp.begin(2, "turn 2");
    std::fs::write(root.join("code.txt"), "v3").unwrap();
    cp.snapshot(&r840_modify("code.txt")).await;
    cp.seal_turn(2);
    r840_append(&key, "user", "turn 2 q", Some(2));
    r840_append(&key, "assistant", "turn 2 a", None);

    (al, key, dir)
}

/// H-1 回归锁 A：会话结束后新出现的外部文件（未声明、诞生晚于最后被回退
/// 行）默认拒绝——删除不可逆，用户手工放置的文件不得被回退静默擦掉。零副
/// 作用：文件在盘、会话不截、undo 栈不入。
#[tokio::test]
async fn r840_rewind_blocks_idle_period_external_new_file() {
    let (al, key, dir) = stage_sealed_git("idle-block").await;
    let ws = dir.path().join("ws");

    // 会话结束（最后行落盘）之后外部放置的文件。间隔纪律（BUG-20261112-106
    // ）：staging 与落盘之间必须拉开 > fs inode 时间戳粒度（ext4 等本地
    // fs 走 coarse 时钟记账，实测可滞后 CLOCK_REALTIME 精读 ~10ms）——
    // 零间隔会让 recorded-born 逆行进 turn 窗口，守卫测不出「之后」。生
    // 产语义不受影响：真实空闲期 = 秒级之后，精度绰绰有余。
    std::thread::sleep(std::time::Duration::from_millis(50));
    std::fs::write(ws.join("external.txt"), "user-note").unwrap();

    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["blocked"], true, "{out}");
    assert_eq!(out["reason"], "external_new_files");
    let listed = out["external_new_paths"].as_array().unwrap();
    assert!(
        listed.iter().any(|p| p == "external.txt"),
        "空闲期新文件必须在保护清单里: {out}"
    );

    // 零副作用三连：文件在盘、会话不截、undo 栈不入。
    assert_eq!(
        std::fs::read_to_string(ws.join("external.txt")).unwrap(),
        "user-note",
        "被拒回退不得删除外部文件"
    );
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 4, "被拒回退不得截断会话");
    let err = al.redo_rewind(&key).await.unwrap_err();
    assert!(err.contains("没有可重做"), "{err}");

    delete_chat_log(&key);
}

/// H-1 回归锁 B：空闲期新文件 force 显式强过——删除生效、forced 审计留痕、
/// 回退正常推进。blocked 是可重试阻塞点（零副作用），不是终态。
/// （判别力的另一侧——turn 窗口内诞生的未声明文件**不拦**、随回退删除——
/// 由既有 `e3_git_rewind_redo_covers_undeclared_shell_side_effects` 锁定：
/// 该用例在 H-1 闸在场后仍须保持直通，即 mtime 判别不误伤 turn 产物。）
#[tokio::test]
async fn r840_rewind_force_overrides_idle_period_external_file() {
    let (al, key, dir) = stage_sealed_git("idle-force").await;
    let ws = dir.path().join("ws");

    // 间隔纪律同上（> fs inode 时间戳粒度，否则 recorded-born 逆行）。
    std::thread::sleep(std::time::Duration::from_millis(50));
    std::fs::write(ws.join("external.txt"), "user-note").unwrap();

    // 默认拒绝（同 H-1 A）。
    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["blocked"], true, "{out}");
    assert_eq!(out["reason"], "external_new_files");

    // force 显式强过：删除生效 + forced 留痕 + 回退正常推进。
    let out = al
        .rewind_to_message(&key, 0, true, None, false)
        .await
        .unwrap();
    assert_eq!(
        out["blocked"],
        serde_json::Value::Null,
        "force 强过不拒绝: {out}"
    );
    assert_eq!(
        out["forced"], true,
        "空闲期新文件 + force = 审计留痕: {out}"
    );
    assert!(!ws.join("external.txt").exists(), "force 强过后删除生效");
    assert_eq!(std::fs::read_to_string(ws.join("code.txt")).unwrap(), "v2");
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 3, "截断正常推进（2 行 + 回退注记行）");

    delete_chat_log(&key);
}

/// M-1 回归锁：redo 前向恢复**整体失败**（影子库 checkpoints.git 被清理/
/// 损坏）= 零推进 + 条目还栈可重试——旧形态只记 note 照常回填并消耗条目，
/// removed_rows 唯一副本随条目丢失，redo 安全网永久失效。
#[tokio::test]
async fn r840_redo_forward_restore_total_failure_blocks_and_retains_entry() {
    let (al, key, dir) = stage_sealed_git("redo-no-shadow").await;
    let ws = dir.path().join("ws");

    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert_eq!(std::fs::read_to_string(ws.join("code.txt")).unwrap(), "v2");

    // 影子库整体不可用（外部清理/损坏的模拟）。
    let shadow = ws.join("logs").join("checkpoints.git");
    assert!(shadow.exists(), "影子库应已创建");
    std::fs::remove_dir_all(&shadow).unwrap();

    // redo：前向恢复整体失败 → blocked 结构化回执，行回填未做、条目还栈。
    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out["blocked"], true, "{out}");
    assert_eq!(out["reason"], "restore_failed");
    assert_eq!(out["file_restore"], "failed", "{out}");
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 3, "行回填未做（零推进；截断态 2 + 回退注记行）");
    assert_eq!(
        std::fs::read_to_string(ws.join("code.txt")).unwrap(),
        "v2",
        "文件保持回退态"
    );

    // 条目还栈可重试：第二次 redo 撞同一个 blocked（影子库仍不在），
    // **不是**「没有可重做的回退」——条目未被首次失败消耗。
    let out2 = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out2["blocked"], true, "{out2}");
    assert_eq!(out2["reason"], "restore_failed", "{out2}");

    delete_chat_log(&key);
}

/// M-2 回归锁：同一文件以**双形态**（turn 1 相对、turn 2 绝对）先后声明
/// 并封印——冲突预检按 comparable 归一只认最后声明的封印指纹，不再把旧
/// turn 的陈旧指纹当「外部修改」逼用户 force 自己的正常回退。
#[tokio::test]
async fn r840_rewind_dual_form_declaration_no_false_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    git2::Repository::init(&root).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    let al = AgentLoop::new(Box::new(R840NoopProvider), r840_config());
    let store = Arc::new(crate::checkpoint::CheckpointStore::new(None, root.clone()));
    al.set_checkpoint_store(store);
    let key = r840_uniq_key("dual-form");
    delete_chat_log(&key);
    let cp = al.attached_checkpoint().unwrap();

    // turn 1：相对形态声明。
    cp.begin(1, "turn 1");
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    cp.snapshot(&r840_modify("code.txt")).await;
    cp.seal_turn(1);
    r840_append(&key, "user", "turn 1 q", Some(1));
    r840_append(&key, "assistant", "turn 1 a", None);

    // turn 2：同一文件的**绝对路径**形态声明（工具入参逐字串的真实形态）。
    cp.begin(2, "turn 2");
    let abs = root.join("code.txt");
    std::fs::write(&abs, "v3").unwrap();
    cp.snapshot(&FileChange {
        path: abs.to_string_lossy().to_string(),
        kind: FileChangeKind::Modify,
    })
    .await;
    cp.seal_turn(2);
    r840_append(&key, "user", "turn 2 q", Some(2));
    r840_append(&key, "assistant", "turn 2 a", None);

    // 盘面停在 v3 = 最后声明（绝对形态）的封印指纹一致 → 无冲突直通。
    // 修复前：字面键下两槽并存，相对槽的陈旧指纹（v2）对不上现盘 v3 →
    // 假冲突 blocked。
    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(
        out["blocked"],
        serde_json::Value::Null,
        "双形态声明不得误报冲突: {out}"
    );
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert_eq!(out["kept_count"], 2);
    assert_eq!(out["removed_count"], 2);
    assert_eq!(std::fs::read_to_string(&abs).unwrap(), "v2");

    // redo 往返仍工作（前向恢复到 rewind 时刻实时树 v3）。
    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert_eq!(std::fs::read_to_string(&abs).unwrap(), "v3");

    delete_chat_log(&key);
}

/// M-3 回归锁：undo 之后**其他会话** begin 新 turn（零盘面变更）不再击穿
/// redo——守卫 2 基线两侧同读本会话收窄口径，其他会话的索引活动不构成
/// 「本会话基线漂移」。修复前：全局 latest tree 把 B 的新 begin 树当漂移，
/// Err 直接销毁条目（removed_rows 唯一副本丢失）。
#[tokio::test]
async fn r840_redo_survives_other_session_zero_disk_change_begin() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    git2::Repository::init(&root).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    let al = AgentLoop::new(Box::new(R840NoopProvider), r840_config());
    let store = Arc::new(crate::checkpoint::CheckpointStore::new(None, root.clone()));
    al.set_checkpoint_store(store);
    let key_a = r840_uniq_key("m3-a");
    let key_b = r840_uniq_key("m3-b");
    delete_chat_log(&key_a);
    delete_chat_log(&key_b);
    let cp = al.attached_checkpoint().unwrap();

    // A 两 turn（v1→v2→v3）。
    cp.begin_for_session(1, "a1", Some(&key_a));
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    r840_append(&key_a, "user", "a turn 1 q", Some(1));
    r840_append(&key_a, "assistant", "a turn 1 a", None);
    cp.begin_for_session(2, "a2", Some(&key_a));
    std::fs::write(root.join("code.txt"), "v3").unwrap();
    r840_append(&key_a, "user", "a turn 2 q", Some(2));
    r840_append(&key_a, "assistant", "a turn 2 a", None);

    // A 回退：文件回 v2，undo 入栈。
    let out = al
        .rewind_to_message(&key_a, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["redoable"], true, "{out}");
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v2"
    );

    // undo 之后 B begin 新 turn（零盘面变更——只 begin 不写文件）。
    cp.begin_for_session(3, "b1", Some(&key_b));

    // redo A：守卫 2 会话收窄 → 通行；冲突预检无漂移 → 前向恢复 + 回填。
    let out = al.redo_rewind(&key_a).await.unwrap();
    assert_eq!(out["restored_count"], 2, "{out}");
    assert_eq!(out["file_restore"], "applied", "{out}");
    let (_, total, _, _) = read_chat_log(&key_a, 100, None);
    assert_eq!(total, 5, "行回填（4 + redo 注记行）");
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v3",
        "前向恢复到 undo 时刻实时树"
    );

    delete_chat_log(&key_a);
    delete_chat_log(&key_b);
}

/// L-2 回归锁：session_file_diff 对含 `..` 段的声明路径拒绝读取——声明侧
/// 在边界校验之前登记，被 WorkspaceBoundary 拒绝的越界写尝试也会留声明，
/// 不挡的话 diff head 会把工作区外文件的现盘内容整体带出。
#[tokio::test]
async fn r840_session_file_diff_rejects_dotdot_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    git2::Repository::init(&root).unwrap();

    let al = AgentLoop::new(Box::new(R840NoopProvider), r840_config());
    let store = Arc::new(crate::checkpoint::CheckpointStore::new(None, root.clone()));
    al.set_checkpoint_store(store);
    let key = r840_uniq_key("dotdot");
    delete_chat_log(&key);
    let cp = al.attached_checkpoint().unwrap();

    // 越界写尝试的声明（tool_dispatch preview 阶段在边界校验前登记）。
    cp.begin(1, "turn 1");
    cp.snapshot(&FileChange {
        path: "..\\..\\evil.txt".to_string(),
        kind: FileChangeKind::Modify,
    })
    .await;

    let err = al
        .session_file_diff(&key, "..\\..\\evil.txt")
        .await
        .unwrap_err();
    assert!(err.contains(".."), "越界防护报错须点名 `..`: {err}");

    delete_chat_log(&key);
}

/// L-3 回归锁：dedup_file_changes_with_key 的去重键注入——同文件双形态
/// （键归一后相等）合并为一条（保首次出现位置、kind 取最后一次），不同
/// 文件各自保留；字面版（dedup_file_changes）对同串去重、异形态不合并。
#[test]
fn r840_dedup_file_changes_with_key_merges_dual_forms() {
    let fc = |p: &str, k: FileChangeKind| FileChange {
        path: p.to_string(),
        kind: k,
    };
    let changes = vec![
        fc("docs\\a.md", FileChangeKind::Create),
        fc("docs/a.md", FileChangeKind::Modify),
        fc("b.md", FileChangeKind::Modify),
    ];

    // 归一键：分隔符差异合并（保首次形态、kind 取最后）。
    let out =
        crate::chat_log::dedup_file_changes_with_key(changes.clone(), |p| p.replace('\\', "/"));
    assert_eq!(out.len(), 2, "{out:?}");
    assert_eq!(out[0].path, "docs\\a.md", "保留首次出现形态");
    assert_eq!(out[0].kind, FileChangeKind::Modify, "kind 取最后一次登记");
    assert_eq!(out[1].path, "b.md");

    // 字面版：同串去重、异形态不合并（字面语义保持）。
    let out = crate::chat_log::dedup_file_changes(changes);
    assert_eq!(out.len(), 3, "字面键下异形态不得合并: {out:?}");
}

/// BUG-20261112-110 回归锁：rewind→redo 后对该区间的二次 rewind 必须诚实。
/// redo 不重建 checkpoint 索引（诚实边界，见 redo_rewind 文档）——redo 过
/// 的区间行标记还在、封印条目已退役。修复前：第二次 rewind 的 restore 是
/// 静默 no-op，回执却盖「applied」戳且 note=null（用户以为文件已恢复，
/// 实盘留着外部修改），冲突预检也因无条目失明。修复后：file_restore=
/// "skipped" + note 说明退役根因（与无锚臂「只截断对话不回滚文件」同
/// 待遇），文件保持外部修改态不被谎称恢复。
#[tokio::test]
async fn r840_rewind_after_redo_honest_skipped_receipt() {
    let (al, key, dir) = stage_sealed_git("redo-rewind-honest").await;
    let ws = dir.path().join("ws");

    // 第一次 rewind：截掉 turn 2 区间（rows 2-3），文件恢复 turn 2 begin
    // 态 v2；随后 redo 行回填 + 文件前向恢复 v3（封印条目仍退役）。
    let r1 = al
        .rewind_to_message(&key, 1, false, None, false)
        .await
        .unwrap();
    assert_eq!(r1["file_restore"], "applied", "首回退正常恢复: {r1}");
    assert_eq!(
        std::fs::read_to_string(ws.join("code.txt")).unwrap(),
        "v2",
        "首回退文件恢复 v2"
    );
    let r2 = al.redo_rewind(&key).await.unwrap();
    assert_eq!(r2["file_restore"], "applied", "redo 前向恢复: {r2}");
    assert_eq!(
        std::fs::read_to_string(ws.join("code.txt")).unwrap(),
        "v3",
        "redo 前向恢复 v3"
    );

    // redo 后窗口内的外部修改（无新封印，预检本就看不见）。
    std::fs::write(ws.join("code.txt"), "v3-external").unwrap();

    // 第二次 rewind：restore_code 撞零条目区间 → skipped + note，不得谎
    // 称 applied；文件保持外部修改态。
    let r3 = al
        .rewind_to_message(&key, 1, false, None, false)
        .await
        .unwrap();
    assert!(
        r3["blocked"].is_null(),
        "零条目区间不再伪装冲突面，回退本身照常: {r3}"
    );
    assert_eq!(r3["file_restore"], "skipped", "不得盖 applied 戳: {r3}");
    let note = r3["file_restore_note"].as_str().unwrap_or("");
    assert!(note.contains("退役"), "note 必须说明退役根因: {note}");
    assert_eq!(
        std::fs::read_to_string(ws.join("code.txt")).unwrap(),
        "v3-external",
        "文件保持外部修改态（诚实不恢复）"
    );
    // 对话截断照常生效（2b 截断与文件恢复解耦）。
    let rows = crate::chat_log::read_chat_log(&key, usize::MAX, None).1;
    assert_eq!(rows, 3, "第二次 rewind 行截断照常（保留 2 + 回退注记行）");
}

// BUG-20261112-122 回归锁：gc 在途保护集引用计数语义。
//
// GcInflightGuard 与 RedoInflightGuard 可对同一 tree **重叠持有**（真实
// 形态：多会话 undo 条目捕获同一 undo_disk_tree——两 undo 之间无文件变
// 化——随后并发 redo 双双 pop 出栈，各自 RedoInflightGuard 持同一 tree）。
// 修复前 HashSet 集合语义下先 drop 者直接 remove——摘走另一方仍需要的
// gc 保护；并发 gc（他会话 truncate_from_scoped 内联 gc / gateway 周期拍）
// 撞进另一方 pop→恢复窗口会把条目引用 tree 当孤儿清掉，restore_to_tree
// 恒「影子 tree 不可达」→ redo 永久 blocked（F2 族，条目还栈但重试永
// 败）。同族先例：BUG-20261030-221（rewind 侧注册）、BUG-20261106-040
// （redo 侧注册）——引用计数是共同原语的最后缺口。
#[test]
fn r963_gc_inflight_refcount_same_tree_two_holders() {
    let al = AgentLoop::new(Box::new(R840NoopProvider), r840_config());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tree_a = format!("r963tree{nanos}a");
    let tree_b = format!("r963tree{nanos}b");
    assert!(
        !al.undo_stack_tree_refs().contains(&tree_a),
        "前置：空栈+未注册 → 保留集不含测试 tree"
    );

    // 同一 tree 两个持有者（Gc + Redo 重叠，Redo 另带独占 tree_b）。
    let mut gc = super::rewind::GcInflightGuard {
        al: &al,
        tree: Some(tree_a.clone()),
    };
    gc.register();
    let redo = super::rewind::RedoInflightGuard {
        al: &al,
        trees: vec![tree_a.clone(), tree_b.clone()],
    };
    redo.register();

    // 重叠期：两 tree 都在 gc 保留集（undo_stack_tree_refs 只读 keys，
    // 计数不外泄）。
    let refs = al.undo_stack_tree_refs();
    assert!(refs.contains(&tree_a), "重叠持有期 tree_a 必须受保护");
    assert!(refs.contains(&tree_b), "重叠持有期 tree_b 必须受保护");

    // 先 drop 者只减计数：tree_a 仍被另一持有者保护（修复前在此摘除）。
    drop(gc);
    let refs = al.undo_stack_tree_refs();
    assert!(
        refs.contains(&tree_a),
        "先 drop 方不得摘走另一持有者的保护（BUG-20261112-122 主断言）"
    );
    assert!(refs.contains(&tree_b));

    // 全部 drop 后引用归零：保护解除，gc 可回收（不反向泄漏）。
    drop(redo);
    let refs = al.undo_stack_tree_refs();
    assert!(!refs.contains(&tree_a), "引用归零后保护解除（tree_a）");
    assert!(!refs.contains(&tree_b), "引用归零后保护解除（tree_b）");
}

// —— BUG-20261229-001 回归锁：redo 写回凭证（rewind→redo→更早区间 rewind
//    不再被 redo 自己的合法写回误报「外部修改」逼 force）——

/// assistant 行带 file_changes 声明（生产形态：AgentLoop 落盘 assistant
/// 最终回复时 preview_all 收集随行；JSON 形态 redo 的 forward_files 载体
/// 从被截行 file_changes 并集采集，无声明的行 redo 不回放文件）。
fn r882_append_fc(key: &str, content: &str, turn: Option<usize>, fcs: &[FileChange]) {
    crate::chat_log::append_chat_log_meta(
        key,
        "assistant",
        content,
        &crate::chat_log::ChatLogMeta {
            checkpoint_turn: turn,
            file_changes: fcs,
            ..Default::default()
        },
    )
}

/// 密封 JSON 形态两轮摆法（同 stage_two_turns 时序：begin → snapshot 捕
/// pre-edit 基线 → 写盘 → seal_turn 封印 → 行落盘；无 git init → Json
/// backend。封印是冲突预检比对的前提——未封印条目走 unchecked 不冲突）。
/// turn1 完成态 code.txt=v2、turn2 完成态 v3（均已封印）。
async fn stage_sealed_json(tag: &str) -> (AgentLoop, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    let al = AgentLoop::new(Box::new(R840NoopProvider), r840_config());
    al.set_checkpoint_store(Arc::new(crate::checkpoint::CheckpointStore::new(
        None,
        root.clone(),
    )));
    let key = r840_uniq_key(tag);
    delete_chat_log(&key);

    let cp = al.attached_checkpoint().unwrap();

    // turn 1：begin → snapshot 捕 v1 基线 → 写 v2 → 封印 → 行落盘。
    cp.begin(1, "turn 1");
    cp.snapshot(&r840_modify("code.txt")).await;
    std::fs::write(dir.path().join("ws").join("code.txt"), "v2").unwrap();
    cp.seal_turn(1);
    r840_append(&key, "user", "turn 1 q", Some(1));
    r882_append_fc(&key, "turn 1 a", None, &[r840_modify("code.txt")]);

    // turn 2：begin → snapshot 捕 v2 基线 → 写 v3 → 封印 → 行落盘。
    cp.begin(2, "turn 2");
    cp.snapshot(&r840_modify("code.txt")).await;
    std::fs::write(dir.path().join("ws").join("code.txt"), "v3").unwrap();
    cp.seal_turn(2);
    r840_append(&key, "user", "turn 2 q", Some(2));
    r882_append_fc(&key, "turn 2 a", None, &[r840_modify("code.txt")]);

    (al, key, dir)
}

/// 回归锁 A（git 影子形态主链）：rewind→redo→更早区间 rewind 全程免 force。
/// 修复前第 3 步：redo 不重建索引（2026-11-25 用户裁决边界），存活 turn-1
/// 条目的陈旧封印指纹（v2）对不上 redo 写回的盘面（v3）→ 误报「外部修改
/// 冲突」逼 force（注记 ③「区间之前的点完全不受影响」被破坏，R6882 实机
/// 复现 gateway log 543 行）。修复后：redo 消费条目时落写回凭证（盘面指纹
/// + 施用时刻），预检指纹不等时先问凭证。
#[tokio::test]
async fn r882_rewind_redo_earlier_window_no_false_conflict() {
    let (al, key, dir) = stage_sealed_git("r882a").await;
    let ws = dir.path().join("ws");

    // 1) rewind before user2 行（cut=2，保留 turn-1 两行）：盘面回 v2，
    //    undo 条目入栈（drive P8-P10 同款 mode=before 语义）。
    let out = al
        .rewind_before_message(&key, 2, false, None, false)
        .await
        .unwrap();
    assert_ne!(out["blocked"], true, "{out}");
    assert_eq!(std::fs::read_to_string(ws.join("code.txt")).unwrap(), "v2");

    // 2) redo：盘面回 v3、4 行回填，undo 条目被消费（索引不重建）。
    let out = al.redo_rewind(&key).await.unwrap();
    assert_ne!(out["blocked"], true, "{out}");
    assert_eq!(std::fs::read_to_string(ws.join("code.txt")).unwrap(), "v3");

    // 3) 修复点：rewind before user1 行（cut=0，drive P15-P17 同款）——
    //    凭证豁免，不再要求 force。
    let out = al
        .rewind_before_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_ne!(
        out["blocked"], true,
        "redo 写回凭证必须豁免更早区间回退的误报冲突: {out}"
    );
    assert_eq!(std::fs::read_to_string(ws.join("code.txt")).unwrap(), "v1");

    // 4) 闭环：redo-2 消费第 3 步的 undo 条目——盘面回 v3、行数回 6
    //    （4 行对话 + 第 3 步回退注记行 verbatim 回填 + redo-2 注记行）。
    let out = al.redo_rewind(&key).await.unwrap();
    assert_ne!(out["blocked"], true, "{out}");
    assert_eq!(std::fs::read_to_string(ws.join("code.txt")).unwrap(), "v3");
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 6, "redo-2 必须把 4 行对话原样回填");

    delete_chat_log(&key);
}

/// 回归锁 B（JSON 快照形态）：同一序列走 JSON backend（R6882 实机复现的
/// 生产形态）——forward_files 回放臂同样落凭证、同样豁免。
#[tokio::test]
async fn r882_rewind_redo_earlier_window_json_form() {
    let (al, key, dir) = stage_sealed_json("r882b").await;
    let ws = dir.path().join("ws");

    let out = al
        .rewind_before_message(&key, 2, false, None, false)
        .await
        .unwrap();
    assert_ne!(out["blocked"], true, "{out}");
    assert_eq!(std::fs::read_to_string(ws.join("code.txt")).unwrap(), "v2");

    let out = al.redo_rewind(&key).await.unwrap();
    assert_ne!(out["blocked"], true, "{out}");
    assert_eq!(std::fs::read_to_string(ws.join("code.txt")).unwrap(), "v3");

    let out = al
        .rewind_before_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_ne!(out["blocked"], true, "JSON 形态凭证豁免必须同样生效: {out}");
    assert_eq!(std::fs::read_to_string(ws.join("code.txt")).unwrap(), "v1");

    let out = al.redo_rewind(&key).await.unwrap();
    assert_ne!(out["blocked"], true, "{out}");
    assert_eq!(std::fs::read_to_string(ws.join("code.txt")).unwrap(), "v3");
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 6, "4 行对话 + 步骤 3 注记行回填 + redo 注记行");

    delete_chat_log(&key);
}

/// 回归锁 C（负例）：redo 之后外部真的改了同路径 → 盘面指纹 ≠ 凭证指纹
/// → 豁免不成立，冲突照拦（凭证不得掩盖真外部漂移——本修复不弱化冲突面
/// 语义的锚）。
#[tokio::test]
async fn r882_voucher_does_not_mask_real_external_drift() {
    let (al, key, dir) = stage_sealed_git("r882c").await;
    let ws = dir.path().join("ws");

    let out = al
        .rewind_before_message(&key, 2, false, None, false)
        .await
        .unwrap();
    assert_ne!(out["blocked"], true, "{out}");
    let out = al.redo_rewind(&key).await.unwrap();
    assert_ne!(out["blocked"], true, "{out}");

    // redo 之后的真外部修改（IDE 手改等）。
    std::fs::write(ws.join("code.txt"), "v4-ext").unwrap();

    let out = al
        .rewind_before_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["blocked"], true, "真外部漂移必须照拦: {out}");
    assert_eq!(out["reason"], "conflict");
    let conflicts = out["conflicts"].as_array().unwrap();
    assert!(
        conflicts
            .iter()
            .any(|c| c["path"].as_str().unwrap().ends_with("code.txt")),
        "冲突清单必须点名 code.txt: {out}"
    );

    // 零副作用：盘面保持外部内容、对话行不截。
    assert_eq!(
        std::fs::read_to_string(ws.join("code.txt")).unwrap(),
        "v4-ext",
        "被拒回退不得动盘面"
    );
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 5, "4 行对话 + redo 注记行（被拒回退零副作用）");

    delete_chat_log(&key);
}

/// 回归锁 D（权威退位）：redo 之后新 turn 封印了同路径（新权威），随后
/// 外部把盘面改回**恰好等于凭证指纹**的内容——begin 晚于 redo 施用时刻的
/// 新封印是权威，凭证退位，不得按内容等值骗过豁免（at_ms 闸的存在性锚）。
#[tokio::test]
async fn r882_voucher_retires_when_newer_seal_declares_path() {
    let (al, key, dir) = stage_sealed_json("r882d").await;
    let ws = dir.path().join("ws");

    let out = al
        .rewind_before_message(&key, 2, false, None, false)
        .await
        .unwrap();
    assert_ne!(out["blocked"], true, "{out}");
    let out = al.redo_rewind(&key).await.unwrap();
    assert_ne!(out["blocked"], true, "{out}");

    // 新 turn-3 封印 code.txt=v4（间隔纪律：begin 时刻必须晚于 redo 施用
    // 时刻——同 ms 落在闸的安全侧（不豁免），50ms 拉开保证语义成立）。
    std::thread::sleep(std::time::Duration::from_millis(50));
    let cp = al.attached_checkpoint().unwrap();
    cp.begin(3, "turn 3");
    cp.snapshot(&r840_modify("code.txt")).await;
    std::fs::write(ws.join("code.txt"), "v4").unwrap();
    cp.seal_turn(3);
    r840_append(&key, "user", "turn 3 q", Some(3));
    r840_append(&key, "assistant", "turn 3 a", None);

    // 外部把盘面改回恰好等于 redo 凭证内容（v3）——指纹等值豁免若不
    // 带 at_ms 权威闸，这里会被骗过。
    std::fs::write(ws.join("code.txt"), "v3").unwrap();

    let out = al
        .rewind_before_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(
        out["blocked"], true,
        "新封印声明同路径后凭证必须退位（内容等值不得骗豁免）: {out}"
    );
    assert_eq!(out["reason"], "conflict");

    delete_chat_log(&key);
}

/// 回归锁 E（持久化 + 重载）：凭证落盘 redo_seal.json，store 重建（模拟
/// 网关重启）后 load 分流不进 Checkpoint 解析、凭证继续生效；指纹等值闸
/// 重载后依然强制。
#[tokio::test]
async fn r882_voucher_persists_across_store_reload() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    let cpstore = dir.path().join("cpstore");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    let al = AgentLoop::new(Box::new(R840NoopProvider), r840_config());
    al.set_checkpoint_store(Arc::new(crate::checkpoint::CheckpointStore::new(
        Some(cpstore.clone()),
        root.clone(),
    )));
    assert_eq!(
        al.attached_checkpoint().unwrap().backend(),
        crate::checkpoint::CheckpointBackend::Json,
        "无 .git → JSON backend"
    );
    let key = r840_uniq_key("r882e");
    delete_chat_log(&key);

    // 两轮密封摆法（同 stage_sealed_json，store 带 dir）。
    let cp = al.attached_checkpoint().unwrap();
    cp.begin(1, "turn 1");
    cp.snapshot(&r840_modify("code.txt")).await;
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    cp.seal_turn(1);
    r840_append(&key, "user", "turn 1 q", Some(1));
    r882_append_fc(&key, "turn 1 a", None, &[r840_modify("code.txt")]);
    cp.begin(2, "turn 2");
    cp.snapshot(&r840_modify("code.txt")).await;
    std::fs::write(root.join("code.txt"), "v3").unwrap();
    cp.seal_turn(2);
    r840_append(&key, "user", "turn 2 q", Some(2));
    r882_append_fc(&key, "turn 2 a", None, &[r840_modify("code.txt")]);

    // rewind → redo → 凭证落盘。
    let out = al
        .rewind_before_message(&key, 2, false, None, false)
        .await
        .unwrap();
    assert_ne!(out["blocked"], true, "{out}");
    let out = al.redo_rewind(&key).await.unwrap();
    assert_ne!(out["blocked"], true, "{out}");
    let seal_path = cpstore.join("redo_seal.json");
    assert!(seal_path.exists(), "redo_seal.json 必须落盘");

    // 外部改写 → store 重建（模拟重启）→ 凭证从盘上加载但指纹不等 → 照拦。
    std::fs::write(root.join("code.txt"), "v3-tampered").unwrap();
    al.set_checkpoint_store(Arc::new(crate::checkpoint::CheckpointStore::new(
        Some(cpstore.clone()),
        root.clone(),
    )));
    let out = al
        .rewind_before_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["blocked"], true, "重载后指纹等值闸必须依然强制: {out}");
    assert_eq!(out["reason"], "conflict");

    // 外部改写撤回（盘面回到 redo 凭证内容）→ 重载后的凭证豁免生效。
    std::fs::write(root.join("code.txt"), "v3").unwrap();
    let out = al
        .rewind_before_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_ne!(
        out["blocked"], true,
        "重载后凭证豁免必须生效（注记 ③ 跨重启保持）: {out}"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v1"
    );

    delete_chat_log(&key);
}
