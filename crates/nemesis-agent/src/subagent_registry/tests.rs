//! 子代理任务注册表单测（生命周期 / 容量 / 落盘回读 / 取消）。本地实例，
//! 不触全局单例（OnceLock 不可重置）。

use super::*;
use std::path::PathBuf;

fn begin_req(id: &str) -> SubagentBegin {
    SubagentBegin {
        id: id.to_string(),
        parent_session_key: "agent_main_session_p1".to_string(),
        parent_chat_id: "web:conn1".to_string(),
        origin: "model_spawn".to_string(),
        agent_id: "test-agent".to_string(),
        task: "做一个任务".to_string(),
        role: String::new(),
        tools_profile: "full".to_string(),
        depth: 1,
        background: false,
        loop_origin: "main".to_string(),
        bg_task_id: None,
    }
}

#[test]
fn lifecycle_begin_finish_states() {
    let reg = SubagentRegistry::new(None);
    reg.begin(begin_req("subagent:u1"));
    assert_eq!(
        reg.get("subagent:u1").unwrap().status,
        SubagentStatus::Running
    );

    reg.finish(
        "subagent:u1",
        SubagentStatus::Done,
        Some(3),
        Some("最终结论".to_string()),
        None,
    );
    let t = reg.get("subagent:u1").unwrap();
    assert_eq!(t.status, SubagentStatus::Done);
    assert_eq!(t.rounds, Some(3));
    assert_eq!(t.summary.as_deref(), Some("最终结论"));
    assert!(t.finished_at_ms.is_some());
}

#[test]
fn finish_missing_entry_is_silent_noop() {
    let reg = SubagentRegistry::new(None);
    reg.finish("subagent:ghost", SubagentStatus::Done, None, None, None);
    assert!(reg.get("subagent:ghost").is_none());
}

#[test]
fn cancel_sets_cancelled_and_consumes_token() {
    let reg = SubagentRegistry::new(None);
    reg.begin(begin_req("subagent:u2"));
    let token = Arc::new(CancellationToken::new());
    reg.attach_token("subagent:u2", token.clone());
    assert!(!token.is_cancelled());

    assert!(reg.cancel("subagent:u2"));
    assert!(token.is_cancelled());
    assert_eq!(
        reg.get("subagent:u2").unwrap().status,
        SubagentStatus::Cancelled
    );

    // 已终态条目再取消：命中但不覆盖终态（保留首次裁决）。
    assert!(reg.cancel("subagent:u2"));
    assert_eq!(
        reg.get("subagent:u2").unwrap().status,
        SubagentStatus::Cancelled
    );

    // 未登记 id：诚实未命中。
    assert!(!reg.cancel("subagent:nope"));
}

#[test]
fn list_is_newest_first_and_excerpts_are_capped() {
    let reg = SubagentRegistry::new(None);
    for i in 0..5 {
        let mut b = begin_req(&format!("subagent:u{i}"));
        b.task = "长".repeat(2000);
        reg.begin(b);
    }
    let list = reg.list();
    assert_eq!(list.len(), 5);
    assert_eq!(list[0].id, "subagent:u4");
    assert_eq!(list[4].id, "subagent:u0");
    for t in &list {
        assert_eq!(t.task.chars().count(), EXCERPT_TASK);
    }
}

#[test]
fn cap_evicts_oldest_terminal_first() {
    let reg = SubagentRegistry::new(None);
    // 499 个终态 + 1 个 Running 打满 500。
    for i in 0..499 {
        let id = format!("subagent:old{i}");
        reg.begin(begin_req(&id));
        reg.finish(&id, SubagentStatus::Done, None, None, None);
    }
    reg.begin(begin_req("subagent:running-keep"));
    assert_eq!(reg.list().len(), 500);

    // 再插 1 个：应逐出最老的终态（subagent:old0），Running 保留。
    reg.begin(begin_req("subagent:new"));
    let list = reg.list();
    assert_eq!(list.len(), 500);
    assert!(reg.get("subagent:old0").is_none());
    assert!(reg.get("subagent:old1").is_some());
    assert!(reg.get("subagent:running-keep").is_some());
    assert!(reg.get("subagent:new").is_some());
}

#[test]
fn persist_roundtrip_coerces_running_to_interrupted() {
    let dir = std::env::temp_dir().join(format!("nb-reg-test-{}", std::process::id()));
    let path = dir.join("tasks.json");
    let _ = std::fs::remove_dir_all(&dir);

    let reg = SubagentRegistry::new(Some(PathBuf::from(&path)));
    reg.begin(begin_req("subagent:p1"));
    reg.finish(
        "subagent:p1",
        SubagentStatus::Done,
        Some(1),
        Some("ok".to_string()),
        None,
    );
    reg.begin(begin_req("subagent:p2")); // 不 finish = 落盘时 Running

    // 独立实例回读（模拟进程重启）。
    let reg2 = SubagentRegistry::new(Some(PathBuf::from(&path)));
    reg2.load_from_disk();
    assert_eq!(
        reg2.get("subagent:p1").unwrap().status,
        SubagentStatus::Done
    );
    assert_eq!(
        reg2.get("subagent:p2").unwrap().status,
        SubagentStatus::Interrupted
    );
    // 回读后列表可查（新的在前：p2 在 p1 前）。
    let list = reg2.list();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].id, "subagent:p2");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn begin_overwrites_duplicate_id_without_duplicating_order() {
    let reg = SubagentRegistry::new(None);
    reg.begin(begin_req("subagent:dup"));
    reg.finish("subagent:dup", SubagentStatus::Done, None, None, None);
    reg.begin(begin_req("subagent:dup")); // 同 id 再登记（覆盖）
    assert_eq!(reg.list().len(), 1);
    assert_eq!(
        reg.get("subagent:dup").unwrap().status,
        SubagentStatus::Running
    );
}

// ===========================================================================
// 回归锁：persist 曾手搓固定 tmp 名（tasks.json.tmp）+
// 裸 fs::write——并发 begin/finish/cancel 是功能常态路径（多子代理同时
// 收尾），两个 persist 竞争同一 tmp 路径时交错写可产出坏混合体，rename
// 把好账本顶成坏账本（重启 load 失败 = 整册清空）。修复后走
// write_file_atomic（pid+序数+nanos 唯一 tmp + create_new：并发写者结构
// 上不可能互相踩踏，rename last-wins 必为某一次完整快照）。
// 本测试钉住不变量：
// 1. 并发风暴结束后盘上文件**必然**是合法 JSON 快照（旧实现下此臂偶发
//    红——竞态窗口本质概率性，回归锁守的是结构前提而非确定性复现）。
//    注意只断言「合法」不断言「最新」：persist 是锁内快照 + 锁外写，
//    风暴中早期快照的 rename 可能晚于一切后到（last-wins 保的是原子性
//    不是新鲜度——设计契约如此，条目丢失由下一次 persist 全量重写自愈）。
// 2. 风暴静默后补一次 persist（无并发写者 = 最后一次 rename 确定），此时
//    断言内容完整——全量序列化路径的完整性检查，确定性不再 flake。
// 3. 无残留 tmp 垃圾（write_file_atomic 失败自清理 + rename 带走）。
// ===========================================================================
#[test]
fn persist_concurrent_writers_always_leave_valid_snapshot() {
    let dir = std::env::temp_dir().join(format!(
        "nb-reg-conc-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tasks.json");

    let reg = std::sync::Arc::new(SubagentRegistry::new(Some(path.clone())));
    let mut handles = Vec::new();
    // 8 线程 × 30 次 begin/finish 交替：并发写风暴（旧固定 tmp 名下
    //交错窗口随负载真实存在；write_file_atomic 唯一 tmp 名下结构免疫）。
    for t in 0..8 {
        let reg = reg.clone();
        handles.push(std::thread::spawn(move || {
            for i in 0..30 {
                let id = format!("subagent:t{t}-i{i}");
                let mut req = begin_req(&id);
                req.task = format!("并发风暴任务 t{t}-i{i}-{}", "x".repeat(200));
                reg.begin(req);
                reg.finish(
                    &id,
                    SubagentStatus::Done,
                    Some(1),
                    Some("done".to_string()),
                    None,
                );
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    // 不变量 1：盘上文件必须是合法 JSON（旧实现交错写坏账本时此臂红）。
    // 只验合法性不验条目数——last-wins 保证原子性不保证新鲜度（见 mod 注）。
    let bytes = std::fs::read(&path).unwrap();
    serde_json::from_slice::<Vec<SubagentTask>>(&bytes)
        .unwrap_or_else(|e| panic!("persist 产物必须是完整合法快照: {e}"));

    // 不变量 2：风暴静默后补一次 begin（触发 persist；此时无并发写者，
    // 最后一次 rename 确定 = 全量快照）——内容完整，8×30 个 id 全部在册。
    // write_file_atomic 契约明文「目标被外部占用（AV 扫描）时 rename 失败
    // 属预期，由调用方决定重试」（file.rs 头注）——重试归属测试侧：begin
    // 是同 id 幂等 upsert（覆盖 + 重 persist），有界重试不影响断言语义。
    // 重试窗按死线驱动（10s）而非固定次数：全量并行 + 新编译 exe 场景下
    // Defender 对每秒数百次重写的 tasks.json 会持句柄（共享违规 = rename
    // 失败，persist 只 WARN 测试进程听不见），持有时长秒级波动——固定
    // 5×200ms 窗在重负载下赌输过（实录 2026-11-16：快照冻结在风暴早期
    // 8 条、后续 rename 全败；join 完成 ⇒ rename 全部已返回，不存在迟到
    // 涓流，唯一解释就是连败）。
    let expected = 8 * 30 + 1;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut tasks: Vec<SubagentTask> = Vec::new();
    loop {
        reg.begin(begin_req("subagent:quiesce"));
        if let Some(parsed) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<SubagentTask>>(&bytes).ok())
        {
            tasks = parsed;
            if tasks.len() == expected {
                break;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "静默后全量快照始终不完整（死线 10s）：期望 {expected} 条，末次读到 {} 条 \
             —— rename 持续失败（AV/Defender 持句柄）或真回归",
            tasks.len()
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    // 不变量 3：无残留 tmp 垃圾（write_file_atomic 失败自清理 + rename 带走）。
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "不得残留 tmp 文件: {leftovers:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

// ===========================================================================
// 归档生命周期（2026-11-15）：archive 仅终态 / unarchive 清位 / remove
// 物理摘除 / 落盘 round-trip 含 archived_at / 旧形态文件兼容 / 容量逐出
// 不豁免。
// ===========================================================================

#[test]
fn archive_only_terminal_and_counts_honestly() {
    let reg = SubagentRegistry::new(None);
    reg.begin(begin_req("subagent:a-run"));
    reg.begin(begin_req("subagent:a-done"));
    reg.finish("subagent:a-done", SubagentStatus::Done, None, None, None);

    // 批量含一个运行中：只归档终态行，计数如实（1 非 2）。
    let changed = reg.archive(&["subagent:a-run".into(), "subagent:a-done".into()]);
    assert_eq!(changed, 1);
    assert!(reg.get("subagent:a-run").unwrap().archived_at.is_none());
    assert!(reg.get("subagent:a-done").unwrap().archived_at.is_some());
    assert_eq!(reg.archived_count(), 1);

    // 重复归档幂等（已归档行不再计数）。
    assert_eq!(reg.archive(&["subagent:a-done".into()]), 0);
}

#[test]
fn unarchive_clears_field() {
    let reg = SubagentRegistry::new(None);
    reg.begin(begin_req("subagent:ua"));
    reg.finish("subagent:ua", SubagentStatus::Failed, None, None, None);
    assert_eq!(reg.archive(&["subagent:ua".into()]), 1);
    assert_eq!(reg.unarchive(&["subagent:ua".into()]), 1);
    assert!(reg.get("subagent:ua").unwrap().archived_at.is_none());
    assert_eq!(reg.archived_count(), 0);
    // 未归档行 unarchive：不计数。
    assert_eq!(reg.unarchive(&["subagent:ua".into()]), 0);
}

#[test]
fn remove_physically_purges_tasks_order_tokens() {
    let reg = SubagentRegistry::new(None);
    reg.begin(begin_req("subagent:r1"));
    reg.begin(begin_req("subagent:r2"));
    reg.finish("subagent:r1", SubagentStatus::Done, None, None, None);
    let token = Arc::new(CancellationToken::new());
    reg.attach_token("subagent:r1", token.clone());

    assert_eq!(reg.remove(&["subagent:r1".into()]), 1);
    assert!(reg.get("subagent:r1").is_none());
    // order 同步摘除：全列表只余 r2。
    let list = reg.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, "subagent:r2");
    // 缺行 / 重复 remove：不计数（0）。
    assert_eq!(
        reg.remove(&["subagent:r1".into(), "subagent:ghost".into()]),
        0
    );

    // 删后再 finish：缺行静默忽略（delegate B 端回灌语义），不炸。
    reg.finish("subagent:r1", SubagentStatus::Done, None, None, None);
    assert!(reg.get("subagent:r1").is_none());
}

#[test]
fn persist_roundtrip_preserves_archived_at() {
    let dir = std::env::temp_dir().join(format!("nb-reg-arch-{}", std::process::id()));
    let path = dir.join("tasks.json");
    let _ = std::fs::remove_dir_all(&dir);

    let reg = SubagentRegistry::new(Some(PathBuf::from(&path)));
    reg.begin(begin_req("subagent:ka"));
    reg.finish("subagent:ka", SubagentStatus::Done, None, None, None);
    reg.archive(&["subagent:ka".into()]);

    // 独立实例回读（模拟进程重启）：archived_at 保留。
    let reg2 = SubagentRegistry::new(Some(PathBuf::from(&path)));
    reg2.load_from_disk();
    assert!(reg2.get("subagent:ka").unwrap().archived_at.is_some());
    assert_eq!(reg2.archived_count(), 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_file_without_archived_field_loads_as_unarchived() {
    let dir = std::env::temp_dir().join(format!("nb-reg-legacy-{}", std::process::id()));
    let path = dir.join("tasks.json");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 旧形态文件（无 archived_at 字段，升级前落盘）——手工写最小 JSON，
    // serde `#[serde(default)]` 读成 None = 未归档，零迁移。
    let legacy = r#"[{
        "id": "subagent:legacy",
        "parent_session_key": "s",
        "parent_chat_id": "c",
        "origin": "model_spawn",
        "agent_id": "a",
        "task": "t",
        "role": "",
        "tools_profile": "full",
        "depth": 1,
        "background": false,
        "loop_origin": "main",
        "status": "done",
        "started_at_ms": 1,
        "finished_at_ms": 2,
        "rounds": null,
        "summary": null,
        "error": null,
        "bg_task_id": null
    }]"#;
    std::fs::write(&path, legacy).unwrap();

    let reg = SubagentRegistry::new(Some(PathBuf::from(&path)));
    reg.load_from_disk();
    let t = reg.get("subagent:legacy").unwrap();
    assert_eq!(t.status, SubagentStatus::Done);
    assert!(t.archived_at.is_none(), "旧文件无字段 = 未归档");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn archived_rows_still_subject_to_capacity_eviction() {
    // 归档行不豁免 MAX_TASKS 容量逐出（策略不变；归档行通常更老自然先逐
    // ——归档 TAB desc 已向用户写明）。
    let reg = SubagentRegistry::new(None);
    for i in 0..(MAX_TASKS - 1) {
        let id = format!("subagent:e{i}");
        reg.begin(begin_req(&id));
        reg.finish(&id, SubagentStatus::Done, None, None, None);
    }
    let oldest: Vec<String> = (0..10).map(|i| format!("subagent:e{i}")).collect();
    assert_eq!(reg.archive(&oldest), 10);

    // 打满后再插 2 行（超限 1）：逐出最老终态 = 已归档的 e0。
    reg.begin(begin_req("subagent:e-new1"));
    reg.begin(begin_req("subagent:e-new2"));
    assert!(reg.get("subagent:e0").is_none(), "归档行不豁免逐出");
    assert_eq!(reg.archived_count(), 9, "e0 被逐后归档计数 9");
}

#[test]
fn bug_20261208_076_attach_token_after_cancel_or_remove_cancels_immediately() {
    let reg = SubagentRegistry::new(None);

    // 红证对照：Running 态挂载令牌保持未取消，直到显式 cancel。
    reg.begin(begin_req("subagent:live"));
    let live_tok = Arc::new(CancellationToken::new());
    reg.attach_token("subagent:live", live_tok.clone());
    assert!(!live_tok.is_cancelled(), "Running 态挂载不得误取消");
    assert!(reg.cancel("subagent:live"));
    assert!(live_tok.is_cancelled(), "显式 cancel 应取消令牌");

    // 竞态 1：begin → cancel → attach_token（落盘窗内被取消）。
    reg.begin(begin_req("subagent:race-cancel"));
    assert!(reg.cancel("subagent:race-cancel"));
    let late_cancel_tok = Arc::new(CancellationToken::new());
    reg.attach_token("subagent:race-cancel", late_cancel_tok.clone());
    assert!(
        late_cancel_tok.is_cancelled(),
        "已 Cancelled 任务迟到的 attach_token 必须立即取消"
    );
    assert!(
        !reg.inner.lock().tokens.contains_key("subagent:race-cancel"),
        "迟到令牌不得泄漏进 tokens 表"
    );

    // 竞态 2：begin → remove → attach_token（落盘窗内被物理移除）。
    reg.begin(begin_req("subagent:race-remove"));
    assert_eq!(reg.remove(&["subagent:race-remove".into()]), 1);
    let late_remove_tok = Arc::new(CancellationToken::new());
    reg.attach_token("subagent:race-remove", late_remove_tok.clone());
    assert!(
        late_remove_tok.is_cancelled(),
        "已被 remove 的任务迟到的 attach_token 必须立即取消"
    );
    assert!(
        !reg.inner.lock().tokens.contains_key("subagent:race-remove"),
        "缺失行迟到令牌不得泄漏进 tokens 表"
    );

    // 竞态 3：begin → finish → attach_token（已终态）。
    reg.begin(begin_req("subagent:race-finish"));
    reg.finish(
        "subagent:race-finish",
        SubagentStatus::Done,
        None,
        None,
        None,
    );
    let late_finish_tok = Arc::new(CancellationToken::new());
    reg.attach_token("subagent:race-finish", late_finish_tok.clone());
    assert!(
        late_finish_tok.is_cancelled(),
        "已 Done 任务迟到的 attach_token 必须立即取消"
    );
    assert!(
        !reg.inner.lock().tokens.contains_key("subagent:race-finish"),
        "终态行迟到令牌不得泄漏进 tokens 表"
    );
}

#[test]
fn bug_20261208_076_remove_overwrite_and_eviction_cancel_live_tokens() {
    let reg = SubagentRegistry::new(None);

    // 1) remove 活跃 Running 行：必须同步取消令牌，防孤儿失控。
    reg.begin(begin_req("subagent:rm-live"));
    let rm_tok = Arc::new(CancellationToken::new());
    reg.attach_token("subagent:rm-live", rm_tok.clone());
    assert_eq!(reg.remove(&["subagent:rm-live".into()]), 1);
    assert!(rm_tok.is_cancelled(), "remove 活跃行必须取消其令牌");

    // 2) 同 id 二次 begin 覆盖：旧令牌必须被取消。
    reg.begin(begin_req("subagent:dup"));
    let old_tok = Arc::new(CancellationToken::new());
    reg.attach_token("subagent:dup", old_tok.clone());
    reg.begin(begin_req("subagent:dup"));
    assert!(old_tok.is_cancelled(), "同 id 覆盖 begin 必须取消旧令牌");
    let new_tok = Arc::new(CancellationToken::new());
    reg.attach_token("subagent:dup", new_tok.clone());
    assert!(!new_tok.is_cancelled(), "新覆盖行挂载的新令牌保持活跃");

    // 3) 重复 attach_token 覆盖同 Running 行：旧令牌必须被取消，新令牌活跃。
    let newer_tok = Arc::new(CancellationToken::new());
    reg.attach_token("subagent:dup", newer_tok.clone());
    assert!(
        new_tok.is_cancelled(),
        "重复 attach_token 必须取消被替换的旧令牌"
    );
    assert!(!newer_tok.is_cancelled());

    // 4) 全 Running 满载触发容量逐出：被逐最老 Running 令牌必须被取消，留存令牌不误伤。
    let reg_cap = SubagentRegistry::new(None);
    let mut tokens = Vec::new();
    for i in 0..MAX_TASKS {
        let id = format!("subagent:cap-{i}");
        reg_cap.begin(begin_req(&id));
        let tok = Arc::new(CancellationToken::new());
        reg_cap.attach_token(&id, tok.clone());
        tokens.push(tok);
    }
    reg_cap.begin(begin_req("subagent:cap-overflow"));
    assert!(
        tokens[0].is_cancelled(),
        "容量逐出的最老 Running 任务令牌必须被取消"
    );
    assert!(
        !tokens[1].is_cancelled(),
        "未被逐出的 Running 任务令牌不得被误取消"
    );
}
