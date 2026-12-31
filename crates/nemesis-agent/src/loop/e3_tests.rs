//! （devtool-upgrade）：消息级回退/重做的 AgentLoop 编排测试。
//!
//! JSON 形态 checkpoint store + 手工摆两轮对话（行带 `checkpoint_turn`
//! 标记 + store begin/snapshot 同步推进），验证：
//! - `rewind_to_message`：turn 对齐截断（index 所在 turn 整 turn 保留）+
//!   文件恢复到下一 turn 开始态 + undo 栈压入；
//! - `redo_rewind`：行 VERBATIM 回填 + JSON 形态文件步诚实跳过；栈空诚实
//!   报错；
//! - 陈旧性守卫：undo 后新消息 → redo 诚实拒绝；
//! - 边界：空会话 / 越界 index / 末尾消息（no-op 回执，redoable=false）。

use super::*;
use crate::chat_log::{append_chat_log, clear_chat_log, delete_chat_log, read_chat_log};

// —— 外评探针翻转收编（2026-11-13 R2/R7 复评整改批）——

/// R7 复评整改回归锁（外评探针 review_nov13_cancelled_redo_loses_retry_entry
/// 翻转）：redo 被 abort（任务取消 unwind）时弹栈条目**还栈**
///（PoppedRedoEntry Drop）——removed_rows 唯一副本不丢，重做安全网对
/// panic/unwind 韧性。旧形态条目静默销毁，retry 撞「没有可重做」。
#[test]
fn e3_redo_cancelled_unwind_keeps_entry_retryable() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    rt.block_on(async {
        let (al, key, _dir) = stage_two_turns("e3-cancel-redo").await;
        let al = Arc::new(al);
        al.rewind_to_message(&key, 0, false, None, false)
            .await
            .unwrap();
        assert_eq!(al.rewind_undo_stacks.lock().get(&key).unwrap().len(), 1);
        // 单 blocking 线程被 blocker 占住 → redo 卡在守卫 1 的全量读上。
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = started_tx.send(());
            release_rx.recv().unwrap();
        });
        started_rx.await.unwrap();
        let al2 = al.clone();
        let key2 = key.clone();
        let redo = tokio::spawn(async move { al2.redo_rewind(&key2).await });
        tokio::task::yield_now().await;
        assert!(
            al.rewind_undo_stacks.lock().get(&key).unwrap().is_empty(),
            "场景设定：redo 已 pop 条目、await 被占满的 blocking 池"
        );
        redo.abort();
        assert!(redo.await.unwrap_err().is_cancelled());
        release_tx.send(()).unwrap();
        blocker.await.unwrap();
        // R7 契约：abort unwind → PoppedRedoEntry Drop → 条目还栈。
        assert_eq!(
            al.rewind_undo_stacks
                .lock()
                .get(&key)
                .map(|s| s.len())
                .unwrap_or(0),
            1,
            "R7: aborted redo 把条目还栈（removed_rows 唯一副本不丢）"
        );
        // 条目还在 → 重做成功：行回填恢复 4 行（+ redo 自身注记行）。
        let retry = al.redo_rewind(&key).await.unwrap();
        println!("E3 R7 cancelled redo retry={retry}");
        assert_eq!(
            read_chat_log(&key, 100, None).1,
            5,
            "redo 完成：行回填 + 注记"
        );
        delete_chat_log(&key);
    });
}

/// 回退注记行回归锁（2026-12-31 回退注记持久面批）：rewind 提交成功后落
/// note_kind=rewind 注记行（toast 一闪即逝的持久对位面）——①注记行内容
/// 带回退事实（撤掉条数）；②redo 守卫按过滤口径比对（注记行不算新消息，
/// 撤销回退照常可用——旧行数守卫会把注记行判「产生了新消息」永久作废
/// 条目）；③redo 成功后原 rewind 注记行消失、redo 自身落对称的「已撤销
/// 回退」注记行，恢复行 VERBATIM 回来。
#[test]
fn e3_rewind_note_row_exempt_from_redo_guard_and_dropped_on_redo() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    rt.block_on(async {
        let (al, key, _dir) = stage_two_turns("e3-rewind-note").await;
        assert_eq!(read_chat_log(&key, 100, None).1, 4, "场景设定：两轮 4 行");

        let out = al
            .rewind_to_message(&key, 0, false, None, false)
            .await
            .unwrap();
        assert_eq!(out["redoable"], true, "{out}");

        // 回退后：kept 行 + 恰 1 条注记行；注记行带 note_kind=rewind 且
        // 内容带回退事实。
        let kept = out["kept_count"].as_u64().unwrap() as usize;
        let (rows, total, _, _) = read_chat_log(&key, 100, None);
        assert_eq!(total, kept + 1, "回退应恰好落一条注记行：total={total}");
        let note = rows.last().unwrap();
        assert!(
            crate::chat_log::row_is_rewind_note(note),
            "尾行必须是 rewind 注记行：{note}"
        );
        let note_text = note["content"].as_str().unwrap();
        assert!(
            note_text.contains("已回退：撤掉"),
            "注记内容带撤掉事实：{note_text}"
        );

        // 注记行在场 → redo 照常可用（守卫过滤口径），成功后：4 行回填 +
        // redo 自身的「已撤销回退」注记行（redo 与 rewind 对称落注记）；
        // 原 rewind 注记行不回填（不留撒谎的「已回退」注记）。
        let redo = al.redo_rewind(&key).await.unwrap();
        assert_eq!(redo["restored_count"], out["removed_count"], "{redo}");
        let (rows2, total2, _, _) = read_chat_log(&key, 100, None);
        assert_eq!(total2, 5, "redo 回填 4 行 + 1 条 redo 注记行");
        assert_eq!(
            rows2[3]["content"].as_str(),
            Some("turn 2 a"),
            "恢复行 VERBATIM 回来"
        );
        let redo_note = rows2.last().unwrap();
        assert!(
            crate::chat_log::row_is_rewind_note(redo_note),
            "redo 注记行带 note_kind=rewind：{redo_note}"
        );
        assert!(
            redo_note["content"]
                .as_str()
                .unwrap()
                .contains("已撤销回退"),
            "redo 注记带恢复事实：{redo_note}"
        );
        assert!(
            rows2.iter().all(|r| {
                r["content"]
                    .as_str()
                    .map(|c| !c.contains("已回退：撤掉"))
                    .unwrap_or(true)
            }),
            "原 rewind 注记行随撤销消失"
        );
        delete_chat_log(&key);
    });
}

/// 回退注记行不豁免真实新消息（2026-12-31 批对偶面）：undo 后注记行之外
/// 又来了真对话行 → redo 仍诚实拒绝（过滤口径只豁免注记，不放水）。
#[test]
fn e3_rewind_note_filter_still_blocks_real_new_rows() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    rt.block_on(async {
        let (al, key, _dir) = stage_two_turns("e3-rewind-note-real").await;
        al.rewind_to_message(&key, 0, false, None, false)
            .await
            .unwrap();
        // 注记行（回退自身落的）+ 一条真实新消息。
        crate::chat_log::append_chat_log(&key, "user", "undo 后的新消息");
        let err = al.redo_rewind(&key).await.unwrap_err();
        assert!(
            err.contains("redo 已失效"),
            "真实新消息必须照旧判陈旧：{err}"
        );
        delete_chat_log(&key);
    });
}

/// 注记行不灌水计数（2026-12-31 批口径钉）：回退后的撤销最后一轮，移除
/// 集合里混着旧注记行——raw 行数比真实消息多 1，注记与恢复计数都只数
/// 真实消息行，不把记账行当消息；回执字段保持 raw 不动（wire 契约）。
#[test]
fn e3_rewind_note_count_excludes_note_rows() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    rt.block_on(async {
        let (al, key, _dir) = stage_two_turns("e3-rewind-note-count").await;
        let out1 = al
            .rewind_to_message(&key, 0, false, None, false)
            .await
            .unwrap();
        let kept = out1["kept_count"].as_u64().unwrap() as usize;
        let (rows, total, _, _) = read_chat_log(&key, 100, None);
        assert_eq!(total, kept + 1, "第一次回退：kept 行 + 1 条注记");
        assert!(crate::chat_log::row_is_rewind_note(rows.last().unwrap()));

        // 第二次操作走撤销最后一轮：移除集合 = [kept 行…, 旧注记行]——
        // raw 行数比真实消息多 1（记账行），注记/恢复计数都必须只数真实
        // 消息行。
        let out2 = al.undo_last_turn(&key).await.unwrap();
        assert_eq!(out2["kept_count"], 0, "{out2}");
        let removed_raw = out2["removed_count"].as_u64().unwrap() as usize;
        assert_eq!(
            removed_raw,
            kept + 1,
            "raw 移除数含旧注记行（kept 行 + 注记）"
        );
        let (rows, total, _, _) = read_chat_log(&key, 100, None);
        assert_eq!(total, 1, "undo 落 1 条新注记");
        let c = rows.last().unwrap()["content"].as_str().unwrap();
        assert!(
            c.contains(&format!("撤掉 {kept} 条消息")),
            "注记计数不含旧注记行（raw={removed_raw}）：{c}"
        );

        // redo 照常可用：回填 [kept 行…, note1]（VERBATIM，含旧注记），
        // 再落 redo 注记——恢复计数不含旧注记行。
        let redo = al.redo_rewind(&key).await.unwrap();
        assert_eq!(
            redo["restored_count"], removed_raw,
            "回执 restored_count 保持 raw"
        );
        let (rows2, total2, _, _) = read_chat_log(&key, 100, None);
        assert_eq!(
            total2,
            removed_raw + 1,
            "旧注记行 VERBATIM 回填 + redo 注记"
        );
        assert!(crate::chat_log::row_is_rewind_note(&rows2[kept]));
        let redo_note = rows2.last().unwrap();
        assert!(
            redo_note["content"]
                .as_str()
                .unwrap()
                .contains(&format!("恢复 {kept} 条消息")),
            "恢复计数不含旧注记行：{redo_note}"
        );
        delete_chat_log(&key);
    });
}

/// R2 复评整改回归锁（外评探针
/// review_nov13_redo_retry_overwrites_new_edit_on_partial_path 翻转）：
/// redo 半途失败的**自恢复面**在还栈后被外部改过（盘面指纹 ≠ 还栈时刻
/// 指纹）→ 重试冲突预检不再豁免——blocked 冲突报外部漂移，外部改动不被
/// 静默碾掉。旧形态只按路径豁免。
#[cfg(windows)]
#[tokio::test]
async fn e3_redo_retry_drifted_self_restore_reports_conflict() {
    use std::os::windows::fs::OpenOptionsExt;
    let (al, key, dir) = stage_redo_partial_fixture("e3-redo-drift").await;
    let code = dir.path().join("ws/code.txt");
    let side = dir.path().join("ws/side.txt");
    al.rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    // 只锁 side.txt：redo checkout（code→v3）成功、side 删除失败 → partial。
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&side)
        .unwrap();
    let first = al.redo_rewind(&key).await.unwrap();
    assert_eq!(first["file_restore"], "partial", "{first}");
    assert_eq!(std::fs::read_to_string(&code).unwrap(), "v3");
    // 外部改动落在自恢复面路径上（还栈后——指纹已不等）。
    std::fs::write(&code, "user edit after failed redo").unwrap();
    drop(lock);
    let retry = al.redo_rewind(&key).await.unwrap();
    println!("E3 R2 drifted retry={retry}");
    assert_eq!(
        retry["blocked"], true,
        "外部改动必须走冲突面，不被路径豁免碾掉"
    );
    assert_eq!(retry["reason"], "conflict");
    assert!(
        retry["drifted_paths"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p.as_str().unwrap().ends_with("code.txt")),
        "{retry}"
    );
    assert_eq!(
        std::fs::read_to_string(&code).unwrap(),
        "user edit after failed redo",
        "冲突阻塞不写文件——用户改动原样保留"
    );
    delete_chat_log(&key);
}

#[cfg(windows)]
#[tokio::test]
async fn review_nov02_original_rewind_commit_failure_keeps_checkpoint() {
    use std::os::windows::fs::OpenOptionsExt;
    let (al, key, dir) = stage_two_turns("nov02-old-rewind").await;
    // v3 双根感知：定形分派真相源取路（seed 后定形已完成）。
    let log = crate::chat_log::log_path(&key);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&log)
        .unwrap();
    let result = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(result["reason"], "commit_failed");
    assert_eq!(result["checkpoint_retained"], true);
    assert!(al.checkpoint_list().iter().any(|c| c.turn == 2));
    assert_eq!(read_chat_log(&key, 100, None).1, 4);
    drop(lock);
    let retry = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    println!("REVIEW old_rewind_failure={result} retry={retry}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("ws/code.txt")).unwrap(),
        "v2"
    );
    assert_eq!(read_chat_log(&key, 100, None).1, 3, "kept 2 + 回退注记行");
    delete_chat_log(&key);
}

/// 续作（复评）回归锁：redo 前向恢复失败 = 零推进 + 条目
/// 还栈可重试，对齐 rewind 侧对称失败契约。旧形态
/// （探针钉住的缺陷）：失败只注记、行回填照常、条目被消耗——文件没恢
/// 复、对话已回填、重试撞「没有可重做的回退」三输。
#[cfg(windows)]
#[tokio::test]
async fn review_nov02_redo_file_failure_blocks_and_retains_retry_entry() {
    use std::os::windows::fs::OpenOptionsExt;
    let (al, key, dir) = stage_two_turns_git("nov02-redo-lock").await;
    let code = dir.path().join("ws/code.txt");
    let rewind = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(rewind["file_restore"], "applied");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&code)
        .unwrap();
    let result = al.redo_rewind(&key).await.unwrap();
    let file = std::fs::read_to_string(&code).unwrap();
    let (_, rows, _, _) = read_chat_log(&key, 100, None);
    println!("REVIEW redo={result} file={file} rows={rows}");
    assert_eq!(result["blocked"], true, "{result}");
    assert_eq!(result["reason"], "restore_failed");
    assert_eq!(result["file_restore"], "failed");
    assert!(
        result["restore_failures"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "失败清单非空: {result}"
    );
    assert_eq!(file, "v2", "文件保持回退态，未半途推进");
    assert_eq!(rows, 3, "行回填未做（零推进）：kept 2 + 回退注记行");
    drop(lock);
    let retry = al.redo_rewind(&key).await.unwrap();
    println!("REVIEW redo_retry={retry}");
    assert_eq!(retry["file_restore"], "applied", "{retry}");
    assert_eq!(
        std::fs::read_to_string(&code).unwrap(),
        "v3",
        "重试完成前向恢复"
    );
    assert_eq!(
        read_chat_log(&key, 100, None).1,
        5,
        "重试完成行回填（+ redo 注记行）"
    );
    delete_chat_log(&key);
}

/// 续作半途失败摆法：code.txt 两轮变更（v1→v2→v3）+ side.txt 在
/// turn 2 被删（rewind 恢复它、redo 又要删它）。redo 只锁 side.txt——
/// checkout（code→v3）成功、side 删除失败 = partial blocked；重试时盘面
/// code=v3 与 undo 盘面（v2）的 diff 即自恢复面，冲突预检必须豁免。
/// （checkout 是单次调用整体成败——纯 Modified 锁一个文件只会整单失败
/// =failed；partial 只能走 checkout 成功 + remove 失败的组合。）
#[cfg(windows)]
async fn stage_redo_partial_fixture(tag: &str) -> (AgentLoop, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();
    std::fs::write(root.join("side.txt"), "s").unwrap();

    let al = AgentLoop::new(Box::new(E3NoopProvider), e3_config());
    let store = Arc::new(crate::checkpoint::CheckpointStore::new(None, root.clone()));
    al.set_checkpoint_store(store);
    let key = e3_uniq_key(tag);
    delete_chat_log(&key);

    let cp = al.attached_checkpoint().unwrap();

    cp.begin(1, "turn 1");
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    e3_append(&key, "user", "turn 1 q", Some(1));
    e3_append(&key, "assistant", "turn 1 a", None);

    cp.begin(2, "turn 2");
    let _ = std::fs::remove_file(root.join("side.txt"));
    std::fs::write(root.join("code.txt"), "v3").unwrap();
    e3_append(&key, "user", "turn 2 q", Some(2));
    e3_append(&key, "assistant", "turn 2 a", None);

    (al, key, dir)
}

/// 续作（复评）回归锁：redo 前向恢复**半途失败** = 零推进
/// + 条目还栈（带自恢复面记录），重试豁免自漂移续补成功。不豁免的话重
/// 试的冲突预检会把 code.txt 的已恢复状态 diff 成外部改动，dishonestly
/// 逼用户 force 自己的操作。
#[cfg(windows)]
#[tokio::test]
async fn review_nov02_redo_partial_restore_blocks_and_retry_exempts_self_drift() {
    use std::os::windows::fs::OpenOptionsExt;
    let (al, key, dir) = stage_redo_partial_fixture("nov02-redo-partial").await;
    let code = dir.path().join("ws/code.txt");
    let side = dir.path().join("ws/side.txt");

    let rewind = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(rewind["file_restore"], "applied", "{rewind}");
    assert!(side.exists(), "rewind 恢复被删的 side.txt");

    // 只锁 side.txt：redo checkout（code→v3）成功、side 删除失败 → partial。
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&side)
        .unwrap();
    let result = al.redo_rewind(&key).await.unwrap();
    println!("REVIEW redo_partial={result}");
    assert_eq!(result["blocked"], true, "{result}");
    assert_eq!(result["reason"], "restore_failed");
    assert_eq!(result["file_restore"], "partial");
    assert_eq!(
        std::fs::read_to_string(&code).unwrap(),
        "v3",
        "code 已恢复到前向态"
    );
    assert!(side.exists(), "side 删除失败保持原状");
    assert_eq!(
        read_chat_log(&key, 100, None).1,
        3,
        "行回填未做（零推进）：kept 2 + 回退注记行"
    );
    drop(lock);

    // 重试：冲突预检豁免 code.txt 的自恢复面（盘面上它是本操作自己写的
    // 半成品，不是外部漂移），恢复续补 side 删除、行回填完成。
    let retry = al.redo_rewind(&key).await.unwrap();
    println!("REVIEW redo_retry={retry}");
    assert_eq!(retry["file_restore"], "applied", "{retry}");
    assert_eq!(std::fs::read_to_string(&code).unwrap(), "v3");
    assert!(!side.exists(), "重试完成 side 删除");
    assert_eq!(read_chat_log(&key, 100, None).1, 5, "+ redo 注记行");
    delete_chat_log(&key);
}

// —— 空 provider：编排测试不走 dispatch/LLM ——

struct E3NoopProvider;

#[async_trait]
impl LlmProvider for E3NoopProvider {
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

fn e3_config() -> AgentConfig {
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

fn e3_uniq_key(tag: &str) -> String {
    format!(
        "test:e3loop:{}:{}",
        tag,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

fn e3_modify(rel: &str) -> FileChange {
    FileChange {
        path: rel.to_string(),
        kind: FileChangeKind::Modify,
    }
}

/// 摆两轮对话（jsonl 行 + checkpoint store 推进同真实施时序：begin →
/// snapshot（捕 pre-edit 内容）→ 落盘行）。返回 (loop, key, workspace)。
async fn stage_two_turns(tag: &str) -> (AgentLoop, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    let al = AgentLoop::new(Box::new(E3NoopProvider), e3_config());
    al.set_checkpoint_store(Arc::new(crate::checkpoint::CheckpointStore::new(
        None, root,
    )));
    let key = e3_uniq_key(tag);
    delete_chat_log(&key);

    let cp = al.attached_checkpoint().unwrap();

    // turn 1：begin → snapshot 捕 v1 → 工具改成 v2 → 行落盘。
    cp.begin(1, "turn 1");
    cp.snapshot(&e3_modify("code.txt")).await;
    std::fs::write(dir.path().join("ws").join("code.txt"), "v2").unwrap();
    e3_append(&key, "user", "turn 1 q", Some(1));
    e3_append(&key, "assistant", "turn 1 a", None);

    // turn 2：begin → snapshot 捕 v2 → 工具改成 v3 → 行落盘。
    cp.begin(2, "turn 2");
    cp.snapshot(&e3_modify("code.txt")).await;
    std::fs::write(dir.path().join("ws").join("code.txt"), "v3").unwrap();
    e3_append(&key, "user", "turn 2 q", Some(2));
    e3_append(&key, "assistant", "turn 2 a", None);

    (al, key, dir)
}

/// 按真实写入形态摆行：user 行带 checkpoint_turn 标记（run_agent_loop_
/// internal 的 append_chat_log_meta 同构）。
fn e3_append(key: &str, role: &str, content: &str, turn: Option<usize>) {
    crate::chat_log::append_chat_log_meta(
        key,
        role,
        content,
        &crate::chat_log::ChatLogMeta {
            checkpoint_turn: turn,
            ..Default::default()
        },
    );
}

/// assistant 行带 file_changes 声明（生产形态：AgentLoop 落盘 assistant
/// 最终回复时 preview_all 收集随行）。
fn e3_append_fc(key: &str, content: &str, turn: Option<usize>, fcs: &[FileChange]) {
    crate::chat_log::append_chat_log_meta(
        key,
        "assistant",
        content,
        &crate::chat_log::ChatLogMeta {
            checkpoint_turn: turn,
            file_changes: fcs,
            ..Default::default()
        },
    );
}

/// [`stage_two_turns`] 变体：turn 2 assistant 行带 file_changes 声明
/// （code.txt Modify 用**绝对路径**形态——生产 file_changes 的 path 就是
/// 绝对路径，此 fixture 同步钉住 repo_relative_path 归一链），可选 turn 2
/// 新建第二文件。返回 (loop, key, ws root, turn2 声明)。
async fn stage_two_turns_declared(
    tag: &str,
    extra_file: Option<(&str, &str)>,
) -> (
    AgentLoop,
    String,
    tempfile::TempDir,
    std::path::PathBuf,
    Vec<FileChange>,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    let al = AgentLoop::new(Box::new(E3NoopProvider), e3_config());
    al.set_checkpoint_store(Arc::new(crate::checkpoint::CheckpointStore::new(
        None,
        root.clone(),
    )));
    let key = e3_uniq_key(tag);
    delete_chat_log(&key);

    let cp = al.attached_checkpoint().unwrap();

    // turn 1：begin → snapshot 捕 v1 → 写 v2 → 行落盘（无声明）。
    cp.begin(1, "turn 1");
    cp.snapshot(&e3_modify("code.txt")).await;
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    e3_append(&key, "user", "turn 1 q", Some(1));
    e3_append(&key, "assistant", "turn 1 a", None);

    // turn 2：声明 code.txt Modify（绝对路径）+ 可选新文件 Create；snapshot
    // 逐条登记（与生产 preview_all 逐工具登记同构）→ 写 v3 → 行落盘带声明。
    cp.begin(2, "turn 2");
    let mut decls = vec![FileChange {
        path: root.join("code.txt").to_string_lossy().to_string(),
        kind: FileChangeKind::Modify,
    }];
    if let Some((rel, content)) = extra_file {
        decls.push(FileChange {
            path: root.join(rel).to_string_lossy().to_string(),
            kind: FileChangeKind::Create,
        });
        std::fs::write(root.join(rel), content).unwrap();
    }
    for d in &decls {
        cp.snapshot(d).await;
    }
    std::fs::write(root.join("code.txt"), "v3").unwrap();
    e3_append(&key, "user", "turn 2 q", Some(2));
    e3_append_fc(&key, "turn 2 a", Some(2), &decls);

    (al, key, dir, root, decls)
}

/// 回归锁（BUG-20261215-015）：JSON 快照形态 redo 文件**前向恢复**。
/// 旧行为：JSON 形态 forward_tree=None → restore_to_tree（git-only）恒
/// Err → blocked 回执谎称「可重试」（失败是结构性的：JSON 无影子树，重
/// 试永不可能成功）——undo 之后 redo 永久死端，历史行回来了、文件停在
/// 回退态。修复后：removed 行 file_changes 声明路径在 undo 时刻捕获现盘
/// 字节（forward_files 载体），redo 逐路径回放到 undo 前实况。
#[tokio::test]
async fn e3_redo_json_carrier_restores_files_forward() {
    let (al, key, _dir, root, _decls) = stage_two_turns_declared("redo-carrier", None).await;
    let code = root.join("code.txt");

    let undo = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(undo["file_restore"], "applied", "{undo}");
    assert_eq!(
        std::fs::read_to_string(&code).unwrap(),
        "v2",
        "undo 回到 turn 2 begin 态"
    );

    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(
        out["file_restore"], "applied",
        "JSON 载体前向恢复（不再撞 restore_to_tree 恒 Err）: {out}"
    );
    assert!(out["file_restore_note"].is_null(), "成功路径无 note: {out}");
    assert_eq!(
        std::fs::read_to_string(&code).unwrap(),
        "v3",
        "redo 前向恢复到 undo 时刻实况（v3）"
    );
    assert_eq!(out["restored_files"]["written"][0], "code.txt", "{out}");
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 5, "行回填照常（+ redo 注记行）");

    delete_chat_log(&key);
}

/// 回归锁（BUG-20261215-015 前向删除臂）：undo 前**已缺席**的声明路径
/// （外部删除形态）→ 载体记 None → undo 的 restore 写臂把基线写回；
/// redo 前向删除臂把它再次摘除（重做 = 还原 undo 前实况）。
#[tokio::test]
async fn e3_redo_json_carrier_forward_delete_arm() {
    let (al, key, _dir, root, _decls) = stage_two_turns_declared("redo-fdel", None).await;
    let code = root.join("code.txt");

    // undo 前 code.txt 被外部删除：载体记 None（undo 前实况 = 缺席）。
    std::fs::remove_file(&code).unwrap();

    let undo = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(undo["file_restore"], "applied", "{undo}");
    assert_eq!(
        std::fs::read_to_string(&code).unwrap(),
        "v2",
        "undo 写臂把 turn 2 begin 基线写回"
    );

    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert!(!code.exists(), "redo 前向删除臂：undo 前缺席 → 重做后缺席");
    assert_eq!(out["restored_files"]["deleted"][0], "code.txt", "{out}");

    delete_chat_log(&key);
}

/// 回归锁（BUG-20261215-015 删除幂等）：声明路径在 undo 前**已缺席**且
/// 基线缺席（None+Create → undo JSON 删除臂对缺席文件 no-op，checkpoint
/// 侧既有语义）→ 载体记 None → redo 前向 None 臂见缺席幂等跳过（不报
/// NotFound 假失败、不进 deleted）；在盘路径照常前向恢复。
#[tokio::test]
async fn e3_redo_json_carrier_delete_arm_idempotent() {
    let (al, key, _dir, root, _decls) =
        stage_two_turns_declared("redo-deli", Some(("new.txt", "fresh"))).await;
    let code = root.join("code.txt");
    let newf = root.join("new.txt");
    assert!(newf.exists(), "场景设定：turn 2 新建文件在盘");

    // turn 2 声明的 new.txt 在 undo 前被外部删掉（turn 内创建又删除的
    // 等价形态）：基线 None+Create → undo 删除臂对缺席文件 no-op。
    std::fs::remove_file(&newf).unwrap();

    let undo = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(undo["file_restore"], "applied", "{undo}");
    assert_eq!(std::fs::read_to_string(&code).unwrap(), "v2");

    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert!(
        !newf.exists(),
        "redo 前向 None 臂：undo 前缺席 → 幂等跳过，保持缺席"
    );
    assert_eq!(std::fs::read_to_string(&code).unwrap(), "v3");
    let deleted = out["restored_files"]["deleted"].as_array().unwrap();
    assert!(
        !deleted.iter().any(|v| v == "new.txt"),
        "缺席跳过不进 deleted 清单: {out}"
    );
    assert!(
        out["restore_failures"]
            .as_array()
            .is_some_and(|f| f.is_empty()),
        "无假失败: {out}"
    );

    delete_chat_log(&key);
}

/// 回归锁（BUG-20261215-015 漂移预检）：undo→redo 窗口内外部手改声明路
/// 径——JSON 形态无 undo_disk_tree（tree 扫描盲），rewound_fps 逐路径基
/// 线补扫并入统一冲突流：未 force = blocked（盘面不动、条目还栈可重试）
/// ；force = 强过前向覆盖 + 回执留痕。
#[tokio::test]
async fn e3_redo_json_carrier_drift_blocked_then_force_applies() {
    let (al, key, _dir, root, _decls) = stage_two_turns_declared("redo-drift", None).await;
    let code = root.join("code.txt");

    let undo = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(undo["file_restore"], "applied", "{undo}");

    // undo→redo 窗口内外部手改。
    std::fs::write(&code, "v2-external").unwrap();
    let blocked = al.redo_rewind(&key).await.unwrap();
    assert_eq!(blocked["blocked"], true, "漂移必须 blocked: {blocked}");
    assert_eq!(blocked["reason"], "conflict", "{blocked}");
    assert_eq!(blocked["drifted_paths"][0], "code.txt", "{blocked}");
    assert_eq!(
        std::fs::read_to_string(&code).unwrap(),
        "v2-external",
        "blocked 不动盘面"
    );

    // 条目还栈：force 重试走得到（否则报「没有可重做」）。
    let out = al.redo_rewind_with_force(&key, true).await.unwrap();
    assert_eq!(out["forced"], true, "{out}");
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert_eq!(
        std::fs::read_to_string(&code).unwrap(),
        "v3",
        "force 前向覆盖到 undo 时刻实况"
    );
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 5, "行回填照常（+ redo 注记行）");

    delete_chat_log(&key);
}

/// rewind 到第 0 行（turn 1 的 user 行）：turn 1 整 turn 保留，turn 2 截
/// 掉，文件恢复到 turn 2 begin 前（v2）；undo 入栈。
#[tokio::test]
async fn e3_rewind_truncates_turn_aligned_and_restores_files() {
    let (al, key, _dir) = stage_two_turns("rew").await;

    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["kept_count"], 2, "turn 1 整 turn 保留: {out}");
    assert_eq!(out["removed_count"], 2);
    assert_eq!(out["restore_turn"], 2);
    assert_eq!(out["file_restore"], "applied");
    assert_eq!(out["redoable"], true);
    assert_eq!(
        out["restored_files"]["written"][0], "code.txt",
        "恢复清单含 code.txt: {out}"
    );

    let (rows, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 3, "kept 2 + 回退注记行");
    assert_eq!(rows[0]["content"], "turn 1 q");
    assert_eq!(rows[1]["content"], "turn 1 a");

    // 文件回 v2（restore_turn=2 的 pre-edit 态），不是 v1。
    assert_eq!(
        std::fs::read_to_string(_dir.path().join("ws").join("code.txt")).unwrap(),
        "v2"
    );

    delete_chat_log(&key);
}

/// 回归锁（外评探针反转）：文件恢复失败时 rewind **零推进**
/// ——jsonl 不截断、checkpoint 保留、返回 blocked 结构化失败清单；解锁后
/// 重试恢复正常推进。旧形态：恢复失败被吞、照常盖「applied」戳 + 无条件
/// 截断对话 + 摧毁 checkpoint（文件没恢复、对话被截、重试不可能，三输）。
/// share_mode(1)（仅 FILE_SHARE_READ）锁目标文件逼 hybrid_restore 写失败。
#[cfg(windows)]
#[tokio::test]
async fn rewind_restore_failure_blocks_without_discarding_history() {
    use std::os::windows::fs::OpenOptionsExt;
    let (al, key, dir) = stage_two_turns("r3-locked").await;
    let path = dir.path().join("ws/code.txt");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&path)
        .expect("打开锁句柄");

    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["blocked"], true, "恢复失败必须 blocked: {out}");
    assert_eq!(out["reason"], "restore_failed");
    assert_eq!(
        out["file_restore"], "failed",
        "不完整恢复不得盖 applied 戳: {out}"
    );
    assert!(
        out["restore_failures"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "失败清单非空: {out}"
    );

    // 零推进三断言：文件未动 + 会话未截 + checkpoint 保留（重试依据）。
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "v3",
        "恢复失败文件不得半途而废地保持错误内容"
    );
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 4, "恢复失败 = 会话不截断");
    assert!(
        al.checkpoint_list().iter().any(|c| c.turn == 2),
        "checkpoint turn 2 保留（重试依据不被摧毁）"
    );

    // 解锁重试：恢复正常推进（恢复幂等——重写同样内容）。
    drop(lock);
    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "v2");
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 3, "重试后截断生效（kept 2 + 回退注记行）");

    delete_chat_log(&key);
}

/// redo：行 VERBATIM 回填（时间戳/标记原样）；本 fixture 的行**不带
/// file_changes 声明**（载体空）→ JSON 形态文件步诚实 skipped 不装成功
/// （带声明的行走 forward_files 载体前向恢复，见
/// `e3_redo_json_carrier_*` 族——BUG-20261215-015）；栈空后诚实报错。
#[tokio::test]
async fn e3_redo_restores_rows_and_honestly_skips_files() {
    let (al, key, _dir) = stage_two_turns("redo").await;
    let (before, _, _, _) = read_chat_log(&key, 100, None);

    al.rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out["restored_count"], 2, "{out}");
    assert_eq!(out["file_restore"], "skipped", "JSON 形态无影子 tree");
    assert!(out["file_restore_note"].is_string());

    let (rows, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 5, "行回填（+ redo 注记行）");
    // VERBATIM：时间戳与 checkpoint_turn 标记原样回来。
    assert_eq!(rows[0]["timestamp"], before[0]["timestamp"]);
    assert_eq!(rows[2]["checkpoint_turn"], serde_json::Value::from(2));
    assert_eq!(rows[3]["content"], "turn 2 a");

    // 栈空：再 redo 诚实报错。
    let err = al.redo_rewind(&key).await.unwrap_err();
    assert!(err.contains("没有可重做"), "{err}");

    delete_chat_log(&key);
}

/// 陈旧性守卫：undo 之后会话来了新行 → redo 诚实拒绝（栈条目作废）。
#[tokio::test]
async fn e3_redo_rejects_after_new_activity() {
    let (al, key, _dir) = stage_two_turns("guard").await;

    al.rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    append_chat_log(&key, "user", "new message after rewind");

    let err = al.redo_rewind(&key).await.unwrap_err();
    assert!(err.contains("失效"), "{err}");
    // 行数没被 redo 动过（截断态保持：kept 2 + 注记 1 + 新消息 1）。
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 4);

    delete_chat_log(&key);
}

/// 回归锁：行数守卫的盲区——clear 后**重填到与 kept_count
/// 相同的行数**（内容/时间戳全不同），旧形态只查行数放行，把 removed_rows
/// verbatim 回填进无关对话（陈旧行带着旧 checkpoint_turn 标记污染新对话）。
/// 修复后行身份指纹不符，诚实拒绝且会话保持重填态。
#[tokio::test]
async fn e3_redo_rejects_refilled_same_count_session() {
    let (al, key, _dir) = stage_two_turns("redo-refill").await;

    al.rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();

    // clear + 同数重填：恰好 2 行（= kept_count），内容与被保留的 turn 1
    // 行完全不同。
    clear_chat_log(&key).unwrap();
    e3_append(&key, "user", "fresh q", None);
    e3_append(&key, "assistant", "fresh a", None);

    let err = al.redo_rewind(&key).await.unwrap_err();
    assert!(err.contains("失效"), "{err}");

    // 会话未被 redo 污染（仍是重填的 2 行，无陈旧行回填）。
    let (rows, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 2);
    assert_eq!(rows[0]["content"], "fresh q");
    assert_eq!(rows[1]["content"], "fresh a");

    delete_chat_log(&key);
}

/// 回归锁：redo 回填**写回失败**时 undo 条目必须还栈可重试。
/// removed_rows 是被回退对话行的唯一副本——修复前写回失败分支直接把弹出的
/// 条目丢弃（冲突路径还栈、写回失败路径不还，不对称），文件占用解除后用户
/// 重试撞「没有可重做的回退」，对话行永久丢失。share_mode(1)（仅
/// FILE_SHARE_READ）锁会话 jsonl → truncate 的 rename 覆盖失败 → 写回 0 行。
/// 解锁后重试成功 = 条目确实还在栈中（若被丢弃这里报「没有可重做」）。
#[cfg(windows)]
#[tokio::test]
async fn redo_writeback_failure_restores_undo_entry_for_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    let (al, key, _dir) = stage_two_turns("redo-wb").await;

    al.rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();

    // 锁会话 jsonl：v3 双根感知——定形分派真相源取路（rewind 后
    // jsonl 在场，log_path 幂等复取）。
    let jsonl = crate::chat_log::log_path(&key);
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&jsonl)
        .expect("打开会话 jsonl 锁句柄");

    // 写回失败：诚实报错（不是 Ok 假成功）。
    let err = al.redo_rewind(&key).await.unwrap_err();
    assert!(err.contains("写回失败"), "{err}");
    // jsonl 保留回退态（0 行写入，没有半截回填；kept 2 + 回退注记行）。
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 3, "写回失败 = 会话保持回退态");

    // 解锁重试：成功 = undo 条目仍在栈中（修复前这里「没有可重做」）。
    drop(lock);
    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out["restored_count"], 2, "{out}");
    let (rows, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 5, "重试回填生效（+ redo 注记行）");
    assert_eq!(rows[2]["content"], "turn 2 q");

    delete_chat_log(&key);
}

/// 边界：空会话 Err；越界 index Err；末尾消息 no-op（removed 0，
/// redoable=false，文件/日志都不动）。
#[tokio::test]
async fn e3_edge_cases_empty_out_of_range_and_noop() {
    let (al, key, dir) = stage_two_turns("edge").await;
    let file = dir.path().join("ws").join("code.txt");

    // 空会话。
    let empty_key = e3_uniq_key("edge-empty");
    delete_chat_log(&empty_key);
    let err = al
        .rewind_to_message(&empty_key, 0, false, None, false)
        .await
        .unwrap_err();
    assert!(err.contains("没有可回退"), "{err}");

    // 越界。
    let err = al
        .rewind_to_message(&key, 99, false, None, false)
        .await
        .unwrap_err();
    assert!(err.contains("超出范围"), "{err}");

    // 末尾消息（最后一 turn 的 assistant 行）：nothing after → no-op。
    let out = al
        .rewind_to_message(&key, 3, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["removed_count"], 0, "{out}");
    assert_eq!(out["redoable"], false);
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 4, "日志不动");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v3", "文件不动");
    // no-op 不压栈 → redo 报错。
    assert!(al.redo_rewind(&key).await.is_err());

    delete_chat_log(&key);
    delete_chat_log(&empty_key);
}

// —— 行动代理撤销一等动词：rewind_last_turn ——

/// 撤销最后一轮：两轮会话 undo → turn 2 整轮移除（user 行一并，与
/// `rewind_to_message` 的「保留 index 所在轮」语义不同）、文件回 turn 2
/// begin 前的 v2、redoable=true。
#[tokio::test]
async fn e3_undo_last_turn_removes_last_turn_and_restores_files() {
    let (al, key, dir) = stage_two_turns("undo").await;
    let file = dir.path().join("ws").join("code.txt");

    let out = al.rewind_last_turn(&key).await.unwrap();
    assert_eq!(out["kept_count"], 2, "turn 1 保留: {out}");
    assert_eq!(out["removed_count"], 2, "turn 2 user 行一并移除: {out}");
    assert_eq!(out["restore_turn"], 2);
    assert_eq!(out["file_restore"], "applied");
    assert_eq!(out["redoable"], true);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");

    let (rows, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 3, "kept 2 + 回退注记行");
    assert_eq!(rows[0]["content"], "turn 1 q");
    assert_eq!(rows[1]["content"], "turn 1 a");

    delete_chat_log(&key);
}

/// 单轮会话撤销：cut=0 合法（截到空）——「下单→撤销」剧本的主路径，也是
/// `rewind_to_message` 契约表达不了的形态。连续 undo 两轮 → 空会话；redo
/// 按 LIFO 弹最后一笔（turn 1）回填。无 user 行的会话诚实拒绝。
#[tokio::test]
async fn e3_undo_last_turn_single_turn_cut_to_zero_and_redo() {
    let (al, key, _dir) = stage_two_turns("undo0").await;

    // 第一笔：撤 turn 2。
    let out = al.rewind_last_turn(&key).await.unwrap();
    assert_eq!(out["removed_count"], 2, "{out}");

    // 第二笔：剩 turn 1 → cut=0 截到空，redoable 恒 true（removed 永不空）。
    let out = al.rewind_last_turn(&key).await.unwrap();
    assert_eq!(out["kept_count"], 0, "{out}");
    assert_eq!(out["removed_count"], 3, "raw 含第一笔回退注记行: {out}");
    assert_eq!(out["redoable"], true);
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 1, "会话截到空 + 本次回退注记行");

    // 空/无 user 行会话：诚实拒绝。
    let err = al.rewind_last_turn(&key).await.unwrap_err();
    assert!(err.contains("没有可撤销"), "{err}");

    // redo LIFO：先回 turn 1（最后一笔 undo 的行）。
    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out["restored_count"], 3, "raw 含随截移除的旧注记行: {out}");
    let (rows, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 4, "3 行回填 + redo 注记行");
    assert_eq!(rows[0]["content"], "turn 1 q");

    delete_chat_log(&key);
}

// —— （收官-15）：WSAPI 撤销入口 undo_last_turn 的 busy 闸 ——

/// 会话处理中（busy）诚实拒绝且零副作用（对话行数/文件都不动）；释放后
/// 放行直达 rewind_last_turn 语义。
#[tokio::test]
async fn e3_undo_public_entry_rejects_busy_session() {
    let (al, key, dir) = stage_two_turns("undo-busy").await;
    let file = dir.path().join("ws").join("code.txt");

    // 占住会话（模拟 turn 处理中）。
    assert!(al.try_acquire_session(&key));
    let err = al.undo_last_turn(&key).await.unwrap_err();
    assert!(err.contains("正在处理"), "{err}");
    // 零副作用：日志与文件都不动。
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 4);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v3");

    // 释放后放行（维护尾巴同款 gate 语义下，撤销动词正常出效果）。
    al.release_session(&key);
    let out = al.undo_last_turn(&key).await.unwrap();
    assert_eq!(out["removed_count"], 2, "{out}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");

    delete_chat_log(&key);
}

// —— git 影子形态：redo 前向恢复目标 = rewind 时刻实时树 ——

/// git 形态的两轮摆法（root 带.git 目录 → store 构造期选 git backend）。
/// turn 2 里写出的 v3 不在任何 begin 树里（begin 树 = 各 turn 开始态）。
async fn stage_two_turns_git(tag: &str) -> (AgentLoop, String, tempfile::TempDir) {
    stage_two_turns_git_opt(tag, None).await
}

/// [`stage_two_turns_git`] 变体：`midturn_side_effect = Some(content)` 时
/// 在 turn 2 **中途**（user 行与 assistant 行之间）落一个未声明 shell 副
/// 作用文件 `side_effect.txt`。对齐生产时序（exec 在 user 行与 assistant
/// 行之间执行）：诞生时刻早于被回退最后行，不在 R840 H-1 空闲期外部新
/// 文件保护面内——测试体在行落盘后补写会落进行后窗口，被新闸按设计拦
/// 下，E3 的「无 force 回滚 turn 产物」断言必须在窗口内出生。
async fn stage_two_turns_git_opt(
    tag: &str,
    midturn_side_effect: Option<&str>,
) -> (AgentLoop, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    let al = AgentLoop::new(Box::new(E3NoopProvider), e3_config());
    let store = Arc::new(crate::checkpoint::CheckpointStore::new(None, root.clone()));
    assert_eq!(
        store.backend(),
        crate::checkpoint::CheckpointBackend::Git,
        "root/.git 目录 → git 影子 backend"
    );
    al.set_checkpoint_store(store);
    let key = e3_uniq_key(tag);
    delete_chat_log(&key);

    let cp = al.attached_checkpoint().unwrap();

    // turn 1：begin（树={v1}）→ 工具改成 v2 → 行落盘。
    cp.begin(1, "turn 1");
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    e3_append(&key, "user", "turn 1 q", Some(1));
    e3_append(&key, "assistant", "turn 1 a", None);

    // turn 2：begin（树={v2}）→ 工具改成 v3 → 行落盘。v3 不在任何树里。
    cp.begin(2, "turn 2");
    std::fs::write(root.join("code.txt"), "v3").unwrap();
    e3_append(&key, "user", "turn 2 q", Some(2));
    if let Some(content) = midturn_side_effect {
        std::fs::write(root.join("side_effect.txt"), content).unwrap();
    }
    e3_append(&key, "assistant", "turn 2 a", None);

    (al, key, dir)
}

/// 回归（门 5 实测发现）：redo 前向恢复目标必须是 rewind 时刻
/// 的**实时**树（含最后一个 turn 的变更），不是最后一个 begin 树（只到上
/// 一 turn 开始态）。修复前 redo 后文件停 v2，与已回填的「turn 2 改成 v3」
/// 对话行不一致。
#[tokio::test]
async fn e3_git_redo_restores_to_live_tree_including_last_turn() {
    let (al, key, dir) = stage_two_turns_git("gredo").await;
    let file = dir.path().join("ws").join("code.txt");

    // rewind 到 turn 1：文件回 v2（turn 2 begin 树 = turn 1 完成态）。
    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");

    // redo：行回填 + 文件恢复到 rewind 时刻实时树 = v3。
    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "v3",
        "redo 恢复到实时树（含最后 turn 变更）， redo 后文件与对话一致: {out}"
    );
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 5, "行回填 + redo 注记行");

    delete_chat_log(&key);
}

/// git 形态：rewind 恢复覆盖**未声明**的 shell 副作用文件（tree diff 语
/// 义，对照 JSON 形态的声明路径盲区）；redo 一并恢复。副作用文件在
/// turn 2 中途落盘（staging 变体，对齐生产 exec 时序）——R840 H-1 空闲
/// 期外部新文件保护只拦「被回退行之后」诞生者，窗口内 turn 产物不拦。
#[tokio::test]
async fn e3_git_rewind_redo_covers_undeclared_shell_side_effects() {
    let (al, key, dir) = stage_two_turns_git_opt("gshell", Some("boom")).await;
    let ws = dir.path().join("ws");

    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert!(
        !ws.join("side_effect.txt").exists(),
        "未声明副作用文件随 tree diff 一并回滚: {out}"
    );
    assert_eq!(std::fs::read_to_string(ws.join("code.txt")).unwrap(), "v2");

    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert_eq!(
        std::fs::read_to_string(ws.join("side_effect.txt")).unwrap(),
        "boom",
        "redo 从实时树恢复副作用文件"
    );

    delete_chat_log(&key);
}

/// 回归（BUG-20261113-143）：无锚 undo（被截区间全无 checkpoint 标记的
/// 旧行——migrate 导入 / feature 前会话）的 redo **不得碰文件**。修复前
/// forward_tree 在无锚臂回落 `latest_tree_hex()`（loop 全局索引里任意会
/// 话的最新 begin 树），redo 走 (Some,Some) 臂执行 undo 从未做过的文件
/// 恢复：把工作区静默回滚到无关会话的 begin 树（Added 路径物理删除）
/// 还盖「applied」戳——守卫 2（scoped 基线未变）与 drift 扫描（盘面自
/// undo 后无变化）全部放行。对称语义：undo「只截断对话不回滚文件」，
/// redo 同样只回填对话。git 形态才有影子 tree，JSON 形态恒 None 不受此
/// 缺陷影响。
#[cfg(windows)]
#[tokio::test]
async fn e3_git_redo_of_unanchored_undo_never_touches_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    let al = AgentLoop::new(Box::new(E3NoopProvider), e3_config());
    let store = Arc::new(crate::checkpoint::CheckpointStore::new(None, root.clone()));
    assert_eq!(store.backend(), crate::checkpoint::CheckpointBackend::Git);
    al.set_checkpoint_store(store);
    let key_a = e3_uniq_key("gunanchor-a");
    let key_b = e3_uniq_key("gunanchor-b");
    delete_chat_log(&key_a);
    delete_chat_log(&key_b);

    let cp = al.attached_checkpoint().unwrap();

    // 会话 B：一个带标记的 checkpoint turn（begin 树 = {code.txt: v1}）
    // ，随后盘面推进（code.txt→v2 + 新增 side.txt，均相对 begin 树是
    // 变更/Added）。这个 begin 树就是修复前 redo 误恢复的「无关树」。
    cp.begin_for_session(1, "b1", Some(&key_b));
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    std::fs::write(root.join("side.txt"), "side").unwrap();
    e3_append(&key_b, "user", "b turn 1 q", Some(1));
    e3_append(&key_b, "assistant", "b turn 1 a", None);

    // 会话 A：**全部无 checkpoint 标记的旧行**——对它回退
    // restore_turn=None，undo 回执明示「只截断对话不回滚文件」。
    e3_append(&key_a, "user", "old q1", None);
    e3_append(&key_a, "assistant", "old a1", None);
    e3_append(&key_a, "user", "old q2", None);
    e3_append(&key_a, "assistant", "old a2", None);

    let ws = root.clone();

    // undo：截掉 turn 2（2 行），文件必须不动。
    let out = al
        .rewind_to_message(&key_a, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["restore_turn"], serde_json::Value::Null, "{out}");
    assert_eq!(out["file_restore"], "skipped", "{out}");
    assert!(
        out["file_restore_note"]
            .as_str()
            .is_some_and(|s| s.contains("checkpoint 标记")),
        "无锚 undo 回执必须诚实注记只截断对话: {out}"
    );
    assert_eq!(std::fs::read_to_string(ws.join("code.txt")).unwrap(), "v2");
    assert!(ws.join("side.txt").exists());

    // redo：对称语义——只回填对话，文件不碰。修复前：
    // restore_to_tree(B begin 树) 把 code.txt 碾回 v1、side.txt 当 Added
    // 物理删除，file_restore 还盖「applied」戳。
    let out = al.redo_rewind(&key_a).await.unwrap();
    assert_eq!(out["file_restore"], "skipped", "{out}");
    assert!(
        out["file_restore_note"]
            .as_str()
            .is_some_and(|s| s.contains("未回滚文件")),
        "redo 回执注记该 undo 本就未回滚文件（无锚对称）: {out}"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("code.txt")).unwrap(),
        "v2",
        "工作区文件不被 redo 恢复到无关会话的 begin 树: {out}"
    );
    assert!(
        ws.join("side.txt").exists(),
        "Added 路径不被 redo 物理删除: {out}"
    );
    let (_, total, _, _) = read_chat_log(&key_a, 100, None);
    assert_eq!(total, 5, "对话行 verbatim 回填 + redo 注记行");

    delete_chat_log(&key_a);
    delete_chat_log(&key_b);
}

// ——： scoped 截断 × redo 守卫口径 ——

/// git 多会话摆法：A 两 turn（v1→v2→v3，turn 边界 begin 捕树）+ B 一
/// turn（无文件变更，begin 树={v3}）。B 的条目经 `begin_for_session` 穿针
/// —— 起 scoped 截断按 session 字段放行其在 A 的回退中存活。
#[allow(clippy::type_complexity)]
async fn stage_git_sessions_ab(
    tag: &str,
) -> (
    AgentLoop,
    String,
    String,
    Arc<crate::checkpoint::CheckpointStore>,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(root.join(".git")).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    let al = AgentLoop::new(Box::new(E3NoopProvider), e3_config());
    let store = Arc::new(crate::checkpoint::CheckpointStore::new(None, root.clone()));
    assert_eq!(store.backend(), crate::checkpoint::CheckpointBackend::Git);
    al.set_checkpoint_store(store);
    let key_a = e3_uniq_key(&format!("{tag}-a"));
    let key_b = e3_uniq_key(&format!("{tag}-b"));
    delete_chat_log(&key_a);
    delete_chat_log(&key_b);

    let cp = al.attached_checkpoint().unwrap();

    // A turn 1：begin（树={v1}）→ v2 → 行落盘。
    cp.begin_for_session(1, "a1", Some(&key_a));
    std::fs::write(root.join("code.txt"), "v2").unwrap();
    e3_append(&key_a, "user", "a turn 1 q", Some(1));
    e3_append(&key_a, "assistant", "a turn 1 a", None);

    // A turn 2：begin（树={v2}）→ v3 → 行落盘（v3 只在实况）。
    cp.begin_for_session(2, "a2", Some(&key_a));
    std::fs::write(root.join("code.txt"), "v3").unwrap();
    e3_append(&key_a, "user", "a turn 2 q", Some(2));
    e3_append(&key_a, "assistant", "a turn 2 a", None);

    // B turn 3：begin（树={v3}）——A 回退时 scoped 截断保留这条带树条目。
    cp.begin_for_session(3, "b1", Some(&key_b));
    e3_append(&key_b, "user", "b turn 3 q", Some(3));
    e3_append(&key_b, "assistant", "b turn 3 a", None);

    (al, key_a, key_b, cp, dir)
}

/// 核心回归臂：B 会话在 A 锚点之后 begin 过 turn（带树），A 回退时 scoped
/// 截断保留 B 的条目。修复前 post 基线在截断前按 tree_hex_before(t) 采集
/// （={v1}），redo 守卫 2 拿截断后 latest_tree_hex()（=B turn-3 的 {v3}）
/// 对照，把 B 的存量条目误判成「undo 后工作区变了」——零变化也恒拒，且
/// 弹出条目作废、redo 永久死亡。修复后两侧同读截断后索引，redo 通行且回
/// 填/前向恢复正确。
#[tokio::test]
async fn r71_git_redo_not_blocked_by_other_session_turns() {
    let (al, key_a, key_b, _cp, dir) = stage_git_sessions_ab("r71redo").await;
    let root = dir.path().join("ws");

    // A 回退到 turn 1 的 user 行：A 的 turn 2 截掉（文件回 {v2}），B 存活。
    let out = al
        .rewind_to_message(&key_a, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["removed_count"], 2, "{out}");
    assert_eq!(out["redoable"], true);
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v2",
        "文件回 turn 2 begin 树"
    );

    // 零变化直接 redo：修复前守卫 2 恒假拒。
    let out = al.redo_rewind(&key_a).await.unwrap();
    assert_eq!(out["restored_count"], 2, "{out}");
    assert_eq!(out["file_restore"], "applied", "{out}");
    let (_, total, _, _) = read_chat_log(&key_a, 100, None);
    assert_eq!(total, 5, "A 的行回填 + redo 注记行");
    assert_eq!(
        std::fs::read_to_string(root.join("code.txt")).unwrap(),
        "v3",
        "前向恢复到 undo 时刻实时树（含 A turn 2 的 v3）"
    );

    delete_chat_log(&key_a);
    delete_chat_log(&key_b);
}

/// 真阳性保持：undo 之后其他会话又 begin 新 turn（工作区真的变了）→
/// redo 仍被拦截。R840 契约更新：守卫 2 基线改会话收窄口径（其他会话的
/// 索引活动不再击穿守卫——旧形态 Err 会销毁条目，removed_rows 唯一副本
/// 随条目永久丢失），B 的真盘面波及改由 redo 冲突预检按路径级 diff 拦截
/// ——blocked 结构化回执（可重试阻塞点，条目保留），force 可显式强过。
#[tokio::test]
async fn r71_git_redo_still_rejects_after_genuinely_new_turn() {
    let (al, key_a, key_b, cp, dir) = stage_git_sessions_ab("r71stale").await;
    let root = dir.path().join("ws");

    let out = al
        .rewind_to_message(&key_a, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["redoable"], true, "{out}");

    // undo 之后 B 再开新 turn：先改文件再 begin（begin 捕 {v4} 新树）。
    std::fs::write(root.join("code.txt"), "v4").unwrap();
    cp.begin_for_session(4, "b2", Some(&key_b));

    // 冲突预检按路径级 diff 拦截：code.txt 相对 undo 盘面（{v2}）漂移。
    let out = al.redo_rewind(&key_a).await.unwrap();
    assert_eq!(out["blocked"], true, "{out}");
    assert_eq!(out["reason"], "conflict", "{out}");
    let drifted = out["drifted_paths"].as_array().unwrap();
    assert!(
        drifted.iter().any(|p| p == "code.txt"),
        "B 的盘面波及必须出现在漂移清单: {out}"
    );

    // 条目保留：行保持截断态 + force 显式强过后 redo 仍可达（前向恢复到
    // undo 时刻实时树）。
    let (_, total, _, _) = read_chat_log(&key_a, 100, None);
    assert_eq!(total, 3, "行保持截断态 + 回退注记行");
    let out = al.redo_rewind_with_force(&key_a, true).await.unwrap();
    assert_eq!(out["restored_count"], 2, "{out}");
    assert_eq!(out["forced"], true, "{out}");
    let (_, total, _, _) = read_chat_log(&key_a, 100, None);
    assert_eq!(total, 5, "force 强过后行回填 + redo 注记行");

    delete_chat_log(&key_a);
    delete_chat_log(&key_b);
}

// —— 重新生成支撑：rewind_before_message ——

/// 三轮摆法（两轮 stage 的直延长：turn 3 begin → snapshot 捕 v3 → 工具改
/// v4 → 行落盘）。返回时 code.txt = v4。
async fn stage_three_turns(tag: &str) -> (AgentLoop, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    let al = AgentLoop::new(Box::new(E3NoopProvider), e3_config());
    al.set_checkpoint_store(Arc::new(crate::checkpoint::CheckpointStore::new(
        None, root,
    )));
    let key = e3_uniq_key(tag);
    delete_chat_log(&key);

    let cp = al.attached_checkpoint().unwrap();

    for (turn, next) in [(1usize, "v2"), (2, "v3"), (3, "v4")] {
        cp.begin(turn, "turn");
        cp.snapshot(&e3_modify("code.txt")).await;
        std::fs::write(dir.path().join("ws").join("code.txt"), next).unwrap();
        e3_append(&key, "user", &format!("turn {turn} q"), Some(turn));
        e3_append(&key, "assistant", &format!("turn {turn} a"), None);
    }

    (al, key, dir)
}

/// 重新生成热路径（末轮）：两轮会话对 turn 2 提问行（index 2）before 回退
/// → 提问行与其回复一并移除、turn 1 完整保留、文件回 turn 2 begin 前（v2）
/// ——「保留提问、撤掉回复」形态，`rewind_to_message` 表达不了（其 cut 落
/// 在下一轮 user 行，末轮 = 空转）。
#[tokio::test]
async fn e3_rewind_before_last_turn_drops_reply_keeps_question() {
    let (al, key, dir) = stage_two_turns("before-last").await;
    let file = dir.path().join("ws").join("code.txt");

    let out = al
        .rewind_before_message(&key, 2, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["kept_count"], 2, "turn 1 保留: {out}");
    assert_eq!(out["removed_count"], 2, "turn 2 问+答一并移除: {out}");
    assert_eq!(out["restore_turn"], 2, "锚 = 提问行自带的 begin 标记");
    assert_eq!(out["file_restore"], "applied");
    assert_eq!(out["redoable"], true);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");

    let (rows, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 3, "kept 2 + 回退注记行");
    assert_eq!(rows[0]["content"], "turn 1 q");
    assert_eq!(rows[1]["content"], "turn 1 a");

    delete_chat_log(&key);
}

/// 中间轮 before 回退：三轮会话对 turn 2 提问行（index 2）→ turn 2 与其后
/// 所有轮（turn 3）一并移除（前缀截断语义），文件把 turn 3 的 v4 也滚回 v2
/// ——锚=提问行 begin 标记，restore_code(2) 覆盖 ≥turn 2 的全部变更。
#[tokio::test]
async fn e3_rewind_before_mid_conversation_drops_question_and_later_turns() {
    let (al, key, dir) = stage_three_turns("before-mid").await;
    let file = dir.path().join("ws").join("code.txt");

    let out = al
        .rewind_before_message(&key, 2, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["kept_count"], 2, "{out}");
    assert_eq!(out["removed_count"], 4, "turn 2 + turn 3 各两行: {out}");
    assert_eq!(out["restore_turn"], 2);
    assert_eq!(out["file_restore"], "applied");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "v2",
        "turn 3 的 v4 一并回滚"
    );

    let (rows, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 3, "kept 2 + 回退注记行");
    assert_eq!(rows[1]["content"], "turn 1 a");

    delete_chat_log(&key);
}

/// cut=0：首轮提问行 before 回退 → 会话截到空（`rewind_to_message` 契约表
/// 达不了的形态，`rewind_last_turn` 注释为证）；文件回 turn 1 begin 前
/// （v1）；redo 整段回填（LIFO 栈条目 kept_count=0 与空会话吻合）。
#[tokio::test]
async fn e3_rewind_before_cut_zero_clears_all_and_redo_roundtrips() {
    let (al, key, dir) = stage_two_turns("before-zero").await;
    let file = dir.path().join("ws").join("code.txt");

    let out = al
        .rewind_before_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["kept_count"], 0, "{out}");
    assert_eq!(out["removed_count"], 4);
    assert_eq!(out["restore_turn"], 1, "锚 = 首个 checkpoint turn");
    assert_eq!(out["file_restore"], "applied");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v1");

    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 1, "会话截到空 + 回退注记行");

    // redo：空会话行数守卫（0 == kept_count）通过，整段回填。
    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out["restored_count"], 4, "{out}");
    let (rows, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 5, "4 行回填 + redo 注记行");
    assert_eq!(rows[0]["content"], "turn 1 q");
    assert_eq!(rows[3]["content"], "turn 2 a");

    delete_chat_log(&key);
}

/// 契约守卫：assistant 行落点 loud 拒绝（会产生「删提问留回复」破碎轮）；
/// 越界 / 空会话诚实报错。
#[tokio::test]
async fn e3_rewind_before_rejects_non_user_row_out_of_range_and_empty() {
    let (al, key, _dir) = stage_two_turns("before-guard").await;

    // index 1 = assistant 行。
    let err = al
        .rewind_before_message(&key, 1, false, None, false)
        .await
        .unwrap_err();
    assert!(err.contains("不是 user 行"), "{err}");

    // 越界（== len 与 > len 同罪）。
    let err = al
        .rewind_before_message(&key, 4, false, None, false)
        .await
        .unwrap_err();
    assert!(err.contains("超出范围"), "{err}");

    // 空会话。
    let empty_key = e3_uniq_key("before-guard-empty");
    delete_chat_log(&empty_key);
    let err = al
        .rewind_before_message(&empty_key, 0, false, None, false)
        .await
        .unwrap_err();
    assert!(err.contains("没有可回退"), "{err}");
    delete_chat_log(&empty_key);

    delete_chat_log(&key);
}

/// busy 闸：会话处理中零副作用诚实拒绝（与 rewind_to_message / undo 入口
/// 同语义），释放后放行。
#[tokio::test]
async fn e3_rewind_before_rejects_busy_session() {
    let (al, key, dir) = stage_two_turns("before-busy").await;
    let file = dir.path().join("ws").join("code.txt");

    assert!(al.try_acquire_session(&key));
    let err = al
        .rewind_before_message(&key, 2, false, None, false)
        .await
        .unwrap_err();
    assert!(err.contains("正在处理"), "{err}");
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 4, "零副作用");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v3");

    al.release_session(&key);
    let out = al
        .rewind_before_message(&key, 2, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["removed_count"], 2, "{out}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");

    delete_chat_log(&key);
}

// ——：under_history_gate 会话闸补测 ——

/// busy 闸补齐 rewind_to_message 入口（undo / rewind_before 已有专测）：
/// 拒绝 + 零副作用 + 释放后放行。
#[tokio::test]
async fn e3_rewind_to_message_rejects_busy_session() {
    let (al, key, dir) = stage_two_turns("rew-busy").await;
    let file = dir.path().join("ws").join("code.txt");

    assert!(al.try_acquire_session(&key));
    let err = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap_err();
    assert!(err.contains("正在处理"), "{err}");
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 4, "零副作用");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v3");

    al.release_session(&key);
    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["removed_count"], 2, "{out}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");

    delete_chat_log(&key);
}

/// busy 闸补齐 redo_rewind 入口：闸拒绝先于「栈空」语义错误——本测连
/// undo 都没做过，若闸失效会落到「没有可重做」而非「正在处理」。
#[tokio::test]
async fn e3_redo_rejects_busy_session_before_stack_semantics() {
    let (al, key, _dir) = stage_two_turns("redo-busy").await;

    assert!(al.try_acquire_session(&key));
    let err = al.redo_rewind(&key).await.unwrap_err();
    assert!(err.contains("正在处理"), "闸拒绝必须先于栈空语义: {err}");

    al.release_session(&key);
    let err = al.redo_rewind(&key).await.unwrap_err();
    assert!(err.contains("没有可重做"), "{err}");

    delete_chat_log(&key);
}

/// 闸的错误/成功路径释放：内层 Err（越界 index）早退后 guard drop 必须
/// 把 busy 旗标还回去——不留「永久 busy、会话从此全拒」的死会话。
#[tokio::test]
async fn e3_gate_releases_session_after_inner_error() {
    let (al, key, _dir) = stage_two_turns("gate-err").await;

    let err = al
        .rewind_to_message(&key, 99, false, None, false)
        .await
        .unwrap_err();
    assert!(!err.contains("正在处理"), "{err}");
    assert!(!al.is_session_busy(&key), "错误路径必须释放 busy 旗标");

    // 释放成立：合法回退紧接着可用（若旗标泄漏这里会假拒绝）。
    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["removed_count"], 2, "{out}");
    assert!(!al.is_session_busy(&key), "成功路径也要释放");

    delete_chat_log(&key);
}

// ——：重写窗口内 busy 回绝留痕跳过 ——

/// 回归锁：rewind/redo 的会话 jsonl 重写窗口（快照读取 → 截断写回）内，
/// busy 分支的 D-2 回绝留痕（user 行 + 回执行）必须跳过落盘——此刻追加
/// 的行会被截断按陈旧快照整文件重写静默吞掉（不在 undo 条目里，redo
/// 无法恢复）。窗口外留痕行为不变（负对照臂）。AgentLoop::new 默认
/// Reject 模式，busy 分支直达 persist_busy_refusal。
#[tokio::test]
async fn e3_busy_refusal_rows_skipped_inside_rewrite_window() {
    let al = AgentLoop::new(Box::new(E3NoopProvider), e3_config());
    // 预设形态键（agent: 前缀）——route_message 对预设键原样采纳，
    // gate_inbound 的 busy 分支才会命中本会话。
    let key = format!(
        "agent:main:session:e3rwrefusal{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    delete_chat_log(&key);
    append_chat_log(&key, "user", "q1");
    append_chat_log(&key, "assistant", "a1");

    // 占住会话（等价 rewind 持闸期间的 busy 态）。
    assert!(al.try_acquire_session(&key));

    let msg = nemesis_types::channel::InboundMessage::user_ingress(
        "web".to_string(),
        "late-user".to_string(),
        "late-chat".to_string(),
        "迟到消息".to_string(),
    )
    .with_session_key(key.clone());

    // 窗口内：瞬态回执照发，但留痕两行必须跳过。
    let guard = crate::chat_log::history_rewrite_begin(&key);
    match al.gate_inbound(&msg) {
        super::admission::GateOutcome::Immediate { response, .. } => {
            assert_eq!(response, super::bus::BUSY_MESSAGE, "瞬态回执照发");
        }
        other => panic!("期望 Immediate busy 回执，得到 {other:?}"),
    }
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(
        total, 2,
        "重写窗口内回绝留痕必须跳过（旧行为落 2 行、随后被截断吞掉）"
    );
    drop(guard);

    // 负对照：窗口外 D-2 留痕照常（user + 回执 = +2 行）。
    match al.gate_inbound(&msg) {
        super::admission::GateOutcome::Immediate { response, .. } => {
            assert_eq!(response, super::bus::BUSY_MESSAGE, "{response}");
        }
        _ => panic!("期望 Immediate busy 回执"),
    }
    let (rows, total2, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total2, 4, "窗口外留痕不变（D-2 契约保持）");
    assert_eq!(rows[2]["role"], "user");
    assert_eq!(rows[3]["role"], "assistant");

    al.release_session(&key);
    delete_chat_log(&key);
}

/// steer 注入行追加（写入形态：role=user + `"steer": true`
/// 标记、无 checkpoint_turn——run_loop 注入路径同构）。
fn e3_append_steer(key: &str, content: &str) {
    crate::chat_log::append_chat_log_meta(
        key,
        "user",
        &format!("[steer] {content}"),
        &crate::chat_log::ChatLogMeta {
            steer: true,
            ..Default::default()
        },
    );
}

/// 回归锁：「撤销最后一轮」在最后一轮含 steer 注入时，
/// 截断点必须落在真实轮首——旧行为切在 steer 行上，只删掉 steer 尾巴、
/// 轮的提问与首轮回复残留、文件也不回滚（restore 锚 None）。
#[tokio::test]
async fn e3_rewind_last_turn_skips_steer_rows() {
    let (al, key, dir) = stage_two_turns("undo-steer").await;
    let file = dir.path().join("ws").join("code.txt");
    // steer 注入 + 后续回复落在 turn 2 尾部（轮中间注入的落盘时序）。
    e3_append_steer(&key, "换 venv 重跑");
    e3_append(&key, "assistant", "turn 2 a after steer", None);

    let out = al.rewind_last_turn(&key).await.unwrap();
    // cut = turn 2 真实轮首（idx 2）→ turn 2 连 steer 整轮移除。
    assert_eq!(out["kept_count"], 2, "{out}");
    assert_eq!(out["removed_count"], 4);
    assert_eq!(out["restore_turn"], 2, "{out}");
    assert_eq!(out["file_restore"], "applied");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "v2",
        "整轮回滚到 turn 2 begin 前"
    );

    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 3, "turn 1 完整保留 + 回退注记行");
    delete_chat_log(&key);
}

/// 回归锁：回退到含 steer 注入的轮首 = 整轮保留（steer
/// 与其后回复随轮走）——旧行为切在 steer 行上，轮被拦腰截断（后 steer
/// 回复丢失）且回滚锚错位。
#[tokio::test]
async fn e3_rewind_to_message_keeps_whole_steered_turn() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    let file = root.join("code.txt");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(&file, "v1").unwrap();

    let al = AgentLoop::new(Box::new(E3NoopProvider), e3_config());
    al.set_checkpoint_store(Arc::new(crate::checkpoint::CheckpointStore::new(
        None, root,
    )));
    let key = e3_uniq_key("rew-steer");
    delete_chat_log(&key);
    let cp = al.attached_checkpoint().unwrap();

    // turn 1：begin → snapshot → 工具改 v2 → 行落盘（含轮中间 steer 注入
    // + 后续回复——都在 turn 1 begin 之后、turn 2 begin 之前）。
    cp.begin(1, "turn 1");
    cp.snapshot(&e3_modify("code.txt")).await;
    std::fs::write(dir.path().join("ws").join("code.txt"), "v2").unwrap();
    e3_append(&key, "user", "turn 1 q", Some(1));
    e3_append(&key, "assistant", "turn 1 a", None);
    e3_append_steer(&key, "补充说明");
    e3_append(&key, "assistant", "turn 1 a after steer", None);

    // turn 2：begin → snapshot → 工具改 v3 → 行落盘。
    cp.begin(2, "turn 2");
    cp.snapshot(&e3_modify("code.txt")).await;
    std::fs::write(dir.path().join("ws").join("code.txt"), "v3").unwrap();
    e3_append(&key, "user", "turn 2 q", Some(2));
    e3_append(&key, "assistant", "turn 2 a", None);

    // 回退到 turn 1 轮首（idx 0）：cut = turn 2 轮首（idx 4）→ turn 1 连
    // steer 整轮 4 行保留，turn 2 两行移除。
    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["kept_count"], 4, "{out}");
    assert_eq!(out["removed_count"], 2);
    assert_eq!(out["restore_turn"], 2);
    assert_eq!(out["file_restore"], "applied");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "v2",
        "回滚到 turn 1 完成（含 steer 尾巴）时的文件态"
    );

    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 5, "kept 4 + 回退注记行");
    delete_chat_log(&key);
}

/// 回归锁：`rewind_before_message` 落在 steer 注入行上
/// loud 拒绝（steer 行不是轮首，与 assistant 行同罪——旧行为放行会产生
/// 「删 steer 尾巴留轮首」的破碎半轮）。
#[tokio::test]
async fn e3_rewind_before_rejects_steer_row() {
    let (al, key, _dir) = stage_two_turns("before-steer").await;
    e3_append_steer(&key, "补充");
    // steer 行 index = 4（旧行为在此放行并切出破碎半轮）。
    let err = al
        .rewind_before_message(&key, 4, false, None, false)
        .await
        .unwrap_err();
    assert!(err.contains("steer"), "{err}");
    delete_chat_log(&key);
}

// ——：redo 冲突预检（外部漂移检出 / 条目还栈 / force 强过） ——

/// 主链路：undo→redo 窗口内 IDE 手改文件（不产生 checkpoint turn，三守
/// 卫全盲）→ 无 force redo 结构化 blocked（drifted_paths 列出面、行与文件
/// 零副作用）→ **条目还栈**（再次无 force 仍 blocked 而非「没有可重做」—
/// —弹出不还回去则前端「确认覆盖 → force 重试」必撞空栈）→ force 强过
/// （forced=true 审计标注，文件回实时树 v3、行回填）。
#[tokio::test]
async fn e3_git_redo_conflict_blocks_external_drift_then_force_overrides() {
    let (al, key, dir) = stage_two_turns_git("mdrift").await;
    let file = dir.path().join("ws").join("code.txt");

    // rewind 到 turn 1：文件回 v2。
    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v2");

    // 外部改动（IDE 手改——无 checkpoint turn，行数/指纹/tree 基线三守卫全盲）。
    std::fs::write(&file, "external").unwrap();

    // 无 force redo：结构化 blocked + drifted_paths，行与文件零副作用。
    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out["blocked"], true, "{out}");
    assert_eq!(out["reason"], "conflict");
    let drifted = out["drifted_paths"].as_array().expect("drifted_paths 数组");
    assert!(
        drifted.iter().any(|v| v == "code.txt"),
        "漂移面必须列出 code.txt: {out}"
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "external",
        "blocked 零副作用：外部改动不被碾掉"
    );
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 3, "blocked 不回填行（截断态 2 行 + 回退注记行）");

    // 条目还栈回归锁：再次无 force 仍 blocked（不是「没有可重做的回退」）。
    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(
        out["blocked"], true,
        "条目必须还栈，force 重试才可能成功: {out}"
    );

    // force 强过：forced=true，文件回实时树 v3，行回填 4 行。
    let out = al.redo_rewind_with_force(&key, true).await.unwrap();
    assert_eq!(out["forced"], true, "{out}");
    assert_eq!(out["restored_count"], 2, "{out}");
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "v3",
        "强过后覆盖外部改动"
    );
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 5, "force redo 行回填（4 行 + redo 注记行）");

    delete_chat_log(&key);
}

/// 无漂移基线：undo→redo 窗口无人动文件 → 无 force 直接成功，回执带
/// `forced: false` + 空 `drifted_paths`（新回执字段对既有行为零差）。
#[tokio::test]
async fn e3_git_redo_without_drift_reports_not_forced() {
    let (al, key, dir) = stage_two_turns_git("mclean").await;
    let file = dir.path().join("ws").join("code.txt");

    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");

    let out = al.redo_rewind(&key).await.unwrap();
    assert!(out.get("blocked").is_none(), "无漂移不得 blocked: {out}");
    assert_eq!(out["forced"], false, "{out}");
    assert_eq!(out["drifted_paths"].as_array().unwrap().len(), 0);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v3");
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 5, "行回填 4 + redo 注记行");

    delete_chat_log(&key);
}

/// JSON 形态诚实跳过：无影子 tree（forward_tree=None）→ 冲突扫描不可
/// 用 = None = 不 blocked 照常 redo（前向恢复本就带不完整注记，扫描只是
/// 增量防线，不能把 JSON 形态 redo 锁死）。
#[tokio::test]
async fn e3_json_redo_conflict_scan_unavailable_honest_skip() {
    let (al, key, _dir) = stage_two_turns("mjson").await;

    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");

    let out = al.redo_rewind(&key).await.unwrap();
    assert!(
        out.get("blocked").is_none(),
        "JSON 形态扫描不可用须跳过: {out}"
    );
    assert_eq!(out["forced"], false, "{out}");
    assert_eq!(out["drifted_paths"].as_array().unwrap().len(), 0);
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 5, "JSON 形态行回填照常（+ redo 注记行）");
}

/// 对称：force redo 覆盖外部漂移与 force rewind 是
/// 同级高影响强恢复动作，必须同款落 Merkle append-only 审计链——旧行为只
/// 有 tracing warn（轮转即失，不算留痕），docstring 声称「审计留痕」实为
/// 谎报。2026-12-31 扩面后**所有提交成功的 rewind/redo 都落账**（此前只
/// 记 force 强过），decision 区分 applied/forced：本测试全序列 = rewind
/// applied → redo forced → rewind applied（BUG-20261112-110 skipped 臂，
/// 行截断照常提交照常落账）→ redo applied，共 4 条；纯 no-op 回退（零移
/// 除零文件面）不记账。
#[cfg(feature = "security")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e3_redo_force_records_audit_chain_event() {
    let (al, key, dir) = stage_two_turns_git("redo-audit").await;
    let file = dir.path().join("ws").join("code.txt");

    // 挂真实 SecurityPlugin（审计链启用，指向 tempdir）。
    let chain_path = dir.path().join("audit_chain.jsonl");
    let plugin = std::sync::Arc::new(nemesis_security::pipeline::SecurityPlugin::new(
        nemesis_security::pipeline::SecurityPluginConfig {
            enabled: true,
            audit_chain_enabled: true,
            audit_chain_path: Some(chain_path.to_string_lossy().to_string()),
            default_action: "allow".to_string(),
            ..Default::default()
        },
    ));
    let mut al_mut = al;
    al_mut.set_security_plugin(plugin.clone());
    let al = al_mut;
    let chain = plugin.audit_chain().unwrap();

    // rewind（applied，扩面后也记账）→ 外部漂移 → force redo 强过（forced）。
    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["file_restore"], "applied", "{out}");
    std::fs::write(&file, "external").unwrap();
    let out = al.redo_rewind_with_force(&key, true).await.unwrap();
    assert_eq!(out["forced"], true, "{out}");
    assert_eq!(out["restored_count"], 2, "{out}");

    // 事件 0：rewind applied（tool_name=真实入口名）。
    let ev = chain
        .get_event(0)
        .expect("read")
        .expect("提交成功的 rewind 必须在审计链落一条 applied 事件");
    assert_eq!(ev.operation, "session.rewind");
    assert_eq!(ev.tool_name, "rewind_to_message");
    assert_eq!(ev.decision, "applied");
    assert_eq!(ev.user, "user");
    assert!(ev.target.contains(&key), "target 应含会话键: {}", ev.target);
    assert!(
        ev.reason.contains("rewind 提交：撤掉 2 行"),
        "reason 应含真实消息行数计数: {}",
        ev.reason
    );

    // 事件 1：force redo（forced，reason 含漂移面描述）。
    let ev = chain
        .get_event(1)
        .expect("read")
        .expect("force redo 覆盖外部漂移必须在审计链落一条 forced 事件");
    assert_eq!(ev.operation, "session.redo");
    assert_eq!(ev.tool_name, "redo_rewind");
    assert_eq!(ev.decision, "forced");
    assert_eq!(ev.user, "user");
    assert!(ev.target.contains(&key), "target 应含会话键: {}", ev.target);
    assert!(
        ev.reason.contains("外部漂移"),
        "reason 应含漂移面描述: {}",
        ev.reason
    );
    assert!(chain.verify_range(0, 1).unwrap(), "链校验");

    // BUG-20261112-110：第二次 rewind 落在 redo 过的区间——checkpoint 条目
    // 已随第一次 rewind 退役且 redo 不重建索引，文件恢复诚实 skipped（旧行为
    // 静默 no-op 却盖 applied 戳）；行截断与 redoable 照常。
    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["file_restore"], "skipped", "{out}");
    assert!(
        out["file_restore_note"]
            .as_str()
            .unwrap_or("")
            .contains("退役"),
        "{out}"
    );

    // 无漂移直通的 redo：applied 记账（扩面后提交成功即落账，decision 区
    // 分——不是「无 force 不记账」的旧口径）。
    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(out["forced"], false, "{out}");
    assert_eq!(chain.total_event_count(), 4, "全序列 4 条事件");
    let ev = chain
        .get_event(2)
        .expect("read")
        .expect("skipped 臂 rewind 行截断照常提交，applied 落账");
    assert_eq!(ev.operation, "session.rewind");
    assert_eq!(ev.decision, "applied");
    let ev = chain
        .get_event(3)
        .expect("read")
        .expect("redo applied 落账");
    assert_eq!(ev.operation, "session.redo");
    assert_eq!(ev.decision, "applied");
    assert!(chain.verify_range(0, 3).unwrap(), "全链校验");

    delete_chat_log(&key);
}

/// 红证（窗口①）：集群任务已派发、回调未回（快照在册，
/// 数小时级窗口）期间，rewind 必须诚实拒绝——旧行为放行：续行最终回复
/// append 与 rewind 截断竞争，redo 行数守卫被续行新行击穿。
#[tokio::test]
async fn rewind_rejects_while_continuation_snapshot_pending() {
    let (mut al, key, _dir) = stage_two_turns("inflight-snap").await;
    let mgr = Arc::new(crate::loop_continuation::ContinuationManager::new());
    // 播种在途快照（session_key 指向本会话 = 窗口①）。
    mgr.save_continuation(
        "task-inflight-snap",
        Vec::new(),
        "call-1",
        "web",
        "c1",
        &key,
        "peer-1",
    )
    .await;
    al.set_continuation_manager(mgr);
    let err = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap_err();
    assert!(err.contains("集群"), "rewind 必须拒绝在途续行会话: {err}");
    delete_chat_log(&key);
}

/// 红证（窗口②）：续行执行中（回调已到、LLM 续行进行时）
/// rewind 必须拒绝；guard 释放后放行——标记是 RAII 瞬态，不能永久锁死会话。
#[tokio::test]
async fn rewind_rejects_while_continuation_executing_then_releases() {
    let (mut al, key, _dir) = stage_two_turns("inflight-exec").await;
    let mgr = Arc::new(crate::loop_continuation::ContinuationManager::new());
    al.set_continuation_manager(mgr.clone());
    // guard 借局部 Arc 克隆；set 已持独立克隆，两份并存到本测试结束。
    let guard = mgr.mark_inflight_session(&key);
    let err = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap_err();
    assert!(
        err.contains("集群"),
        "rewind 必须拒绝续行执行中的会话: {err}"
    );
    drop(guard);
    al.rewind_to_message(&key, 0, false, None, false)
        .await
        .expect("guard 释放后 rewind 应放行");
    delete_chat_log(&key);
}

// ——：gc 在途窗口 × redo 前向恢复 ——

/// 生产同款 gc 装配（弱引用读 loop 栈，agent_factory 同构）的 git 形态三轮
/// 摆法。keep_turns=1：回退（restore_turn=3）截断后索引剩 turn1/turn2 →
/// turn1 必掉窗 → 重建式 gc 真跑（truncate_from_scoped 尾部内联触发）。
#[allow(clippy::type_complexity)]
async fn stage_gc_three_turns_git(
    tag: &str,
) -> (std::sync::Arc<AgentLoop>, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    // 真实主仓（gc 重建的 alternates 判定要打开 root/.git 的 odb——空目录
    // 会令重建诚实放弃零破坏，测不到清对象面）。
    git2::Repository::init(&root).unwrap();
    std::fs::write(root.join("code.txt"), "v1").unwrap();

    let al = std::sync::Arc::new(AgentLoop::new(Box::new(E3NoopProvider), e3_config()));
    let store = Arc::new(crate::checkpoint::CheckpointStore::new(None, root.clone()));
    assert_eq!(store.backend(), crate::checkpoint::CheckpointBackend::Git);
    let weak = std::sync::Arc::downgrade(&al);
    store.set_gc(
        nemesis_config::CheckpointGcConfig {
            enabled: true,
            keep_turns: 1,
            keep_days: 0,
        },
        Arc::new(move || {
            weak.upgrade()
                .map(|l| l.undo_stack_tree_refs())
                .unwrap_or_default()
        }),
    );
    al.set_checkpoint_store(store);
    let key = e3_uniq_key(tag);
    delete_chat_log(&key);

    let cp = al.attached_checkpoint().unwrap();
    for (turn, next) in [(1usize, "v2"), (2, "v3"), (3, "v4")] {
        cp.begin_for_session(turn, "t", Some(&key));
        std::fs::write(root.join("code.txt"), next).unwrap();
        e3_append(&key, "user", &format!("turn {turn} q"), Some(turn));
        e3_append(&key, "assistant", &format!("turn {turn} a"), None);
    }
    (al, key, dir)
}

/// 回归锁：gc 启用（keep_turns=1）时回退，forward_tree
/// 采集于 truncate 之前、压栈在 jsonl 提交之后——修复前 truncate 内联 gc
/// 跑在压栈之前，此刻 forward_tree 既不在索引（本会话 turn ≥ 锚的条目刚
/// 被截）也不在栈（条目未压），重建式 gc 把它的对象当孤儿清掉，redo 的
/// 文件前向恢复必炸「tree 查找失败」（行回填了、文件停在回退态，redo 语
/// 义破半）。修复后采集即在途注册（gc 保留集经 undo_stack_tree_refs 看到
/// 它），redo 完整恢复到 undo 时刻实时树。
#[tokio::test]
async fn gc_enabled_rewind_forward_tree_survives_inline_gc_for_redo() {
    let (al, key, dir) = stage_gc_three_turns_git("gc221").await;
    let file = dir.path().join("ws").join("code.txt");

    // 回退 turn 2 的提问行之后（restore_turn=3）：文件回 turn 3 begin 树
    // （v3），截断触发内联 gc（turn1 掉窗清对象）。
    let out = al
        .rewind_to_message(&key, 2, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["removed_count"], 2, "{out}");
    assert_eq!(out["file_restore"], "applied", "{out}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v3");

    // redo：行回填 + 文件前向恢复到 undo 时刻实时树（v4——不在任何 begin
    // 树，只在 forward_tree 里）。
    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(
        out["file_restore"], "applied",
        "forward_tree 必须在内联 gc 中存活: {out}"
    );
    assert!(
        out["file_restore_note"].is_null(),
        "不得有前向恢复失败注记: {out}"
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "v4",
        "redo 恢复到实时树（含最后 turn 变更）"
    );
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(
        total, 7,
        "行回填（保留 4 + 回填 2 + redo 注记行 = 原始全长 +1）"
    );

    delete_chat_log(&key);
}

/// BUG-20261106-040 回归锁：redo pop→恢复完成窗口的在途保护。redo 是先
/// pop 后慢操作（全量 jsonl 读/指纹/冲突扫描/restore_to_tree）——pop 之后
/// 条目离开 undo 栈，`undo_stack_tree_refs`（gc 保留集 extras 查询口）不再
/// 覆盖条目三族 tree；窗口内并发 gc（其他会话 `truncate_from_scoped` 内联
/// `gc_now` / gateway 周期拍）会把 forward_tree 闭包当孤儿清掉，redo 恒
/// 「影子 tree 不可达」→ 永久 blocked（F2 条目还栈但重试永败，被回退的对
/// 话行滞留内存条目）。修复 = pop 经保护单点 `pop_undo_entry_for_redo`
/// （pop 与注册零窗口，guard 持至退出）。本测试以确定性顺序模拟「pop 后
/// 窗口内并发 gc」：生产单点 pop → gc_now → 还栈 → 完整 redo——
/// forward_tree（v4 blob 只在这里）必须在 gc 中存活、redo 完整前向恢复。
#[tokio::test]
async fn gc040_redo_pop_window_trees_survive_gc_between_pop_and_restore() {
    let (al, key, dir) = stage_gc_three_turns_git("gc040").await;
    let file = dir.path().join("ws").join("code.txt");

    // 回退（同 221 场景）：文件回 v3，undo 条目压栈（forward_tree = v4 实时树）。
    let out = al
        .rewind_to_message(&key, 2, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["removed_count"], 2, "{out}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "v3");

    // 生产单点 pop：条目离栈，三族 tree 必须即刻进在途保护集（与栈保护
    // 无缝——set 比较规避 HashSet 迭代序）。
    let refs_before = al.undo_stack_tree_refs();
    let (entry, guard) = al.pop_undo_entry_for_redo(&key).unwrap();
    let to_set = |v: Vec<String>| -> std::collections::HashSet<String> { v.into_iter().collect() };
    assert_eq!(
        to_set(al.undo_stack_tree_refs()),
        to_set(refs_before),
        "pop 后在途保护必须无缝接管栈保护（无保护真空窗口）"
    );

    // 窗口内并发 gc（确定性模拟）：未注册的 tree 闭包在此被清（221 红证
    // 同机制——重建式 gc 保留集拿不到即当孤儿清）。
    al.checkpoint_store().unwrap().gc_now();

    // guard 持至 redo 退出是生产语义；测试在 gc 后还栈走完整 redo 链。
    drop(guard);
    {
        let mut stacks = al.rewind_undo_stacks.lock();
        stacks.entry(key.clone()).or_default().push_back(entry);
    }
    let out = al.redo_rewind(&key).await.unwrap();
    assert_eq!(
        out["file_restore"], "applied",
        "forward_tree 必须在 pop 窗口内的 gc 中存活: {out}"
    );
    assert!(out["file_restore_note"].is_null(), "不得有失败注记: {out}");
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "v4",
        "redo 前向恢复到 undo 时刻实时树"
    );
    let (_, total, _, _) = read_chat_log(&key, 100, None);
    assert_eq!(total, 7, "行回填（保留 4 + 回填 2 + redo 注记行）");

    delete_chat_log(&key);
}

// ----：B2 锚定定位（2026-11-11 slash 回声漂移机制解）----

/// resolve_anchor_index 纯函数单测：None/空锚直通、快路径命中、漂移后
/// 唯一命中、多命中取最近、零命中 fail-closed。
#[test]
fn anchor_resolve_paths() {
    use serde_json::json;
    let mk = |role: &str, content: &str| json!({ "role": role, "content": content });
    let rows = vec![
        mk("user", "q1"),
        mk("assistant", "a1"),
        mk("user", "q2"),
        mk("assistant", "a2"),
        mk("user", "q1"), // 与行 0 同文：多命中场景
    ];

    // None / 空锚 = 直通（旧前端兼容路径）。
    assert_eq!(AgentLoop::resolve_anchor_index(&rows, 2, None).unwrap(), 2);
    assert_eq!(
        AgentLoop::resolve_anchor_index(&rows, 2, Some("  ")).unwrap(),
        2
    );
    // 快路径：index 处内容已相等（trim 归一）。
    assert_eq!(
        AgentLoop::resolve_anchor_index(&rows, 2, Some("q2")).unwrap(),
        2
    );
    // trim 归一：锚带首尾空白也命中。
    assert_eq!(
        AgentLoop::resolve_anchor_index(&rows, 2, Some("  q2 ")).unwrap(),
        2
    );
    // 漂移（index=3 处内容是 a2，锚 q2 在行 2）→ 唯一命中纠正。
    assert_eq!(
        AgentLoop::resolve_anchor_index(&rows, 3, Some("q2")).unwrap(),
        2
    );
    // 多命中（q1 在行 0/4）：取距 index 最近。
    assert_eq!(
        AgentLoop::resolve_anchor_index(&rows, 3, Some("q1")).unwrap(),
        4
    );
    // 零命中 = fail-closed。
    assert!(AgentLoop::resolve_anchor_index(&rows, 3, Some("ghost")).is_err());
    // 非 str content 行（对象形态）不参与匹配。
    let rows_obj = vec![json!({ "role": "user", "content": { "k": 1 } })];
    assert!(AgentLoop::resolve_anchor_index(&rows_obj, 0, Some("q")).is_err());
}

/// 漂移场景端到端：前端把 slash 回声计行后 turnStart 虚高（本例真实
/// turn-2 提问行在 2，前端报 3——把 assistant 回复行当提问行）。
/// 带锚 = 锚定到行 2 正确截断（mode before 从行 2 起移除）；不带锚 =
/// 撞 role 校验诚实报错（旧行为，fail-closed 不盲截）。
#[cfg(windows)]
#[tokio::test]
async fn rewind_anchor_relocates_drifted_index() {
    let (al, key, _dir) = stage_two_turns("b2-anchor-drift").await;
    // 真实行 2 = turn 2 的 user 行（content "turn 2 q"）。
    let anchored = al
        .rewind_before_message(&key, 3, false, Some("turn 2 q"), false)
        .await
        .unwrap();
    assert_eq!(anchored["removed_count"].as_u64().unwrap(), 2);
    assert_eq!(anchored["kept_count"].as_u64().unwrap(), 2);
    assert_eq!(
        read_chat_log(&key, usize::MAX, None).1,
        3,
        "turn 2 起全移除后剩 turn 1 两行 + 回退注记行"
    );

    // 不带锚 + 漂移 index=3：行 3 是 assistant（"turn 2 a"）→ role 校验
    // 拒绝（旧行为保持——None 直通路径未被锚定逻辑改变）。
    delete_chat_log(&key);
    let (al, key, _dir) = stage_two_turns("b2-anchor-drift2").await;
    let err = al
        .rewind_before_message(&key, 3, false, None, false)
        .await
        .unwrap_err();
    assert!(err.contains("不是 user 行"), "got: {err}");
    delete_chat_log(&key);
}

/// 锚不在会话中 = fail-closed（会话切换/已截断的防错行保险丝）：
/// 零副作用拒绝，会话行数不变。
#[cfg(windows)]
#[tokio::test]
async fn rewind_anchor_miss_is_fail_closed() {
    let (al, key, _dir) = stage_two_turns("b2-anchor-miss").await;
    let err = al
        .rewind_before_message(&key, 2, false, Some("不存在的锚文本"), false)
        .await
        .unwrap_err();
    assert!(err.contains("锚内容定位失败"), "got: {err}");
    assert_eq!(read_chat_log(&key, usize::MAX, None).1, 4, "零副作用");
    delete_chat_log(&key);
}

/// BUG-20261205-003 回归锁：redo 行回填按 append 语义补账——修复前
/// 回填走 truncate_chat_log_rows 原样重写，差集只记「本次被删行」（redo
/// 场景恒空），账本对会话现状的重建在 redo 后永久少 restored_count 行。
#[cfg(windows)]
#[tokio::test]
async fn redo_backfill_records_ledger_append() {
    let (al, key, _dir) = stage_two_turns("e3-ledger-redo").await;
    let verify =
        || crate::event_ledger::ledger_verify(&crate::event_ledger::ledger_path(&key)).unwrap();

    // 基线：4 行 = 4 append 事件（sha-only，各 1 行）。
    let s0 = verify();
    assert_eq!(
        (s0.events, s0.appends, s0.truncates, s0.rows_total),
        (4, 4, 0, 4),
        "{s0:?}"
    );

    let out = al
        .rewind_to_message(&key, 0, false, None, false)
        .await
        .unwrap();
    assert_eq!(out["redoable"], true, "{out}");
    let s1 = verify();
    assert_eq!(
        (s1.events, s1.appends, s1.truncates, s1.rows_total),
        (6, 5, 1, 7),
        "truncate 带被删 2 行全文入账 + 回退注记行 append: {s1:?}"
    );

    let redo = al.redo_rewind(&key).await.unwrap();
    assert_eq!(redo["restored_count"], 2, "{redo}");
    let s2 = verify();
    assert_eq!(
        (s2.events, s2.appends, s2.truncates, s2.rows_total),
        (9, 7, 2, 11),
        "redo 三事件：rewrite（摘尾部回退注记行，1 行全文）+ 回填补 1 条 \
         append（2 行 sha-only）+ redo 注记行 append（1 行）: {s2:?}"
    );

    // 末两事件形态：倒数第二 = op=append、2 行、不带全文（行已回 chat_log
    // 本体）；末 = redo 注记行 append（1 行 sha-only）。
    let path = crate::event_ledger::ledger_path(&key);
    let raw = std::fs::read_to_string(&path).unwrap();
    let lines: Vec<&str> = raw.lines().collect();
    let backfill: serde_json::Value = lines[lines.len() - 2].parse().unwrap();
    assert_eq!(backfill["op"], "append");
    assert_eq!(backfill["rows"].as_array().unwrap().len(), 2);
    assert!(
        backfill["rows"][0].get("content").is_none(),
        "sha-only: {backfill}"
    );
    assert!(
        !backfill["rows"][0]["content_sha256"]
            .as_str()
            .unwrap()
            .is_empty()
    );
    let last: serde_json::Value = lines.last().unwrap().parse().unwrap();
    assert_eq!(last["op"], "append");
    assert_eq!(last["rows"].as_array().unwrap().len(), 1, "redo 注记行");
    delete_chat_log(&key);
}

/// 回归锁（BUG-20261217-017）：**部分**退役窗口的 rewind 不得盖「applied」
/// 戳。三轮摆 a（T1 建、T3 改）+ b（T2 建）：R1 rewind 截 T3 → 退役 T3
/// 封印；redo 行回填 + 前向恢复（不重建索引）；R2 rewind 截 T2+T3——窗口
/// 内 T2 条目存活（b 可回滚）而 T3 封印已退役（a 无基线）。修复前：回执
/// 「applied」、b 删 a 留 v2（撕裂态：对话回到 T1 后，盘面 a=v2 不对应任
/// 何历史时点）。修复后：file_restore=partial + retired_paths 点名 a +
/// note；b 正常回滚；二次 redo 仍整窗前向恢复（undo 载体不受退役影响）。
#[tokio::test]
async fn e3_rewind_partial_retired_window_honest_partial_receipt() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();

    let al = AgentLoop::new(Box::new(E3NoopProvider), e3_config());
    al.set_checkpoint_store(Arc::new(crate::checkpoint::CheckpointStore::new(
        None,
        root.clone(),
    )));
    let key = e3_uniq_key("partial-retired");
    delete_chat_log(&key);
    let cp = al.attached_checkpoint().unwrap();
    let a_abs = root.join("a.txt");
    let b_abs = root.join("b.txt");
    let fc = |p: &std::path::Path, k: FileChangeKind| FileChange {
        path: p.to_string_lossy().to_string(),
        kind: k,
    };

    // T1：a Create（基线 None）→ 落 v1。
    cp.begin(1, "turn 1");
    cp.snapshot(&fc(&a_abs, FileChangeKind::Create)).await;
    std::fs::write(&a_abs, "v1").unwrap();
    e3_append(&key, "user", "t1", Some(1));
    // 生产形态：marker 只戳 user 行，assistant 行 checkpoint_turn=None。
    e3_append_fc(&key, "t1 done", None, &[fc(&a_abs, FileChangeKind::Create)]);
    // T2：b Create（基线 None）→ 落 v1。
    cp.begin(2, "turn 2");
    cp.snapshot(&fc(&b_abs, FileChangeKind::Create)).await;
    std::fs::write(&b_abs, "v1").unwrap();
    e3_append(&key, "user", "t2", Some(2));
    e3_append_fc(&key, "t2 done", None, &[fc(&b_abs, FileChangeKind::Create)]);
    // T3：a Modify（基线 v1）→ 落 v2。
    cp.begin(3, "turn 3");
    cp.snapshot(&fc(&a_abs, FileChangeKind::Modify)).await;
    std::fs::write(&a_abs, "v2").unwrap();
    e3_append(&key, "user", "t3", Some(3));
    e3_append_fc(&key, "t3 done", None, &[fc(&a_abs, FileChangeKind::Modify)]);
    assert_eq!(read_chat_log(&key, 100, None).1, 6);

    // R1：截 T3（index 3 = T2 assistant 行，turn 对齐保留 T2）→ a 回滚 v1，
    // T3 封印随截断退役。
    let r1 = al
        .rewind_to_message(&key, 3, false, None, false)
        .await
        .unwrap();
    assert_eq!(r1["file_restore"], "applied", "首回退全量恢复: {r1}");
    assert_eq!(std::fs::read_to_string(&a_abs).unwrap(), "v1");
    assert_eq!(std::fs::read_to_string(&b_abs).unwrap(), "v1");
    assert_eq!(
        read_chat_log(&key, 100, None).1,
        5,
        "截 T3 后 4 行 + 回退注记行"
    );
    // redo：行回填 + 前向恢复 a=v2（封印仍退役）。
    let rd1 = al.redo_rewind(&key).await.unwrap();
    assert_eq!(rd1["file_restore"], "applied", "{rd1}");
    assert_eq!(std::fs::read_to_string(&a_abs).unwrap(), "v2");
    assert_eq!(std::fs::read_to_string(&b_abs).unwrap(), "v1");
    assert_eq!(read_chat_log(&key, 100, None).1, 7, "回填 2 + redo 注记行");

    // R2：截 T2+T3（index 1）——窗口内 T2 条目存活、T3 封印已退役：b 回滚、
    // a 无基线。修复前「applied」谎称全量（a 留 v2）；修复后 partial 点名。
    let r2 = al
        .rewind_to_message(&key, 1, false, None, false)
        .await
        .unwrap();
    assert_eq!(
        r2["file_restore"], "partial",
        "部分退役窗口不得盖 applied 戳: {r2}"
    );
    let retired = r2["retired_paths"].as_array().unwrap();
    assert!(
        retired
            .iter()
            .any(|p| p.as_str().unwrap().ends_with("a.txt")),
        "retired_paths 必须点名退役路径 a.txt: {r2}"
    );
    let note = r2["file_restore_note"].as_str().unwrap_or("");
    assert!(note.contains("退役"), "note 必须说明退役根因: {note}");
    assert!(r2["blocked"].is_null(), "退役臂照常推进（110 同款）: {r2}");
    assert_eq!(
        std::fs::read_to_string(&a_abs).unwrap(),
        "v2",
        "a 无基线不可回滚（保持 redo 后实况，诚实不谎称已恢复）"
    );
    assert!(!b_abs.exists(), "b 有存活条目照常回滚");
    assert_eq!(
        read_chat_log(&key, 100, None).1,
        3,
        "截断照常生效（保留 2 行 + 回退注记行）"
    );

    // 二次 redo：整窗前向恢复（含退役路径 a）——undo 载体不受退役影响。
    let rd2 = al.redo_rewind(&key).await.unwrap();
    assert_eq!(rd2["file_restore"], "applied", "{rd2}");
    assert_eq!(std::fs::read_to_string(&a_abs).unwrap(), "v2");
    assert_eq!(std::fs::read_to_string(&b_abs).unwrap(), "v1");
    assert_eq!(
        read_chat_log(&key, 100, None).1,
        8,
        "保留 2 + 回填 5（4 行 + rd1 注记行 verbatim）+ redo 注记行"
    );
    delete_chat_log(&key);
}

// —— B76 keep_files（保留文件变更选项，2026-12-31）——

/// B76 turn 模式：keep_files=true → 只截断对话，文件保留不动 +
/// 检查点索引保留 + redo 行回填对称不碰文件。与 false 臂（文件滚回
/// v1，既有 83 处调用点全覆盖）形成两形态对照。
#[test]
fn e3_keep_files_turn_mode_preserves_files_and_redo_symmetric() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (al, key, dir) = stage_two_turns("e3-keep-files-turn").await;
        let al = Arc::new(al);
        let code = dir.path().join("ws/code.txt");
        assert_eq!(std::fs::read_to_string(&code).unwrap(), "v3");

        let r = al
            .rewind_to_message(&key, 0, false, None, true)
            .await
            .unwrap();
        assert_eq!(r["keep_files"], true, "{r}");
        assert_eq!(r["file_restore"], "skipped", "{r}");
        assert!(r["restore_turn"].is_null(), "keep_files 无锚: {r}");
        let note = r["file_restore_note"].as_str().unwrap_or("");
        assert!(
            note.contains("keep_files"),
            "note 必须是自主决策文案而非降级注记: {note}"
        );
        assert_eq!(
            read_chat_log(&key, 100, None).1,
            3,
            "对话照常截断（kept 2 + 回退注记行）"
        );
        assert_eq!(
            std::fs::read_to_string(&code).unwrap(),
            "v3",
            "文件按用户选择保留不动"
        );
        // 检查点索引保留（退役臂按锚缺席跳过）——截断区间再 rewind 时
        // 110 号诚实跳过语义兜底。
        assert!(
            al.checkpoint_list().iter().any(|c| c.turn == 2),
            "检查点索引保留: {:?}",
            al.checkpoint_list()
        );
        // redo 对称：行回填、文件不碰。
        let _rd = al.redo_rewind(&key).await.unwrap();
        assert_eq!(
            read_chat_log(&key, 100, None).1,
            5,
            "redo 行回填（4 消息 + redo 注记行）"
        );
        assert_eq!(
            std::fs::read_to_string(&code).unwrap(),
            "v3",
            "redo 不碰文件（BUG-20261113-143 对称语义）"
        );
        delete_chat_log(&key);
    });
}

/// B76 before 模式（重新生成场景）：keep_files=true 同享——保留提问
/// 截掉回复，文件按用户选择保留（不滚回提问前）。
#[test]
fn e3_keep_files_before_mode_preserves_files() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (al, key, dir) = stage_two_turns("e3-keep-files-before").await;
        let al = Arc::new(al);
        let code = dir.path().join("ws/code.txt");

        // index 2 = turn 2 的 user 行：before 截掉 turn 2（保留提问前的
        // turn 1），keep_files=true → code.txt 保留 v3（false 臂会滚回 v2）。
        let r = al
            .rewind_before_message(&key, 2, false, None, true)
            .await
            .unwrap();
        assert_eq!(r["keep_files"], true, "{r}");
        assert_eq!(r["file_restore"], "skipped", "{r}");
        assert_eq!(
            read_chat_log(&key, 100, None).1,
            3,
            "turn 2 已截（kept 2 + 回退注记行）"
        );
        assert_eq!(
            std::fs::read_to_string(&code).unwrap(),
            "v3",
            "文件保留 turn 2 末态"
        );
        delete_chat_log(&key);
    });
}
