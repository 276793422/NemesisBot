//! store 存取测试（注册表原子写/update Err 不落盘/goal.md/evals/id/三清）。

use crate::state::{EvalRecord, GoalCreatedBy, GoalEntry, GoalStatus};
use crate::store::{
    alloc_id, append_eval, goal_md_path, goals_dir, load_registry, max_goal_id_in, read_evals_tail,
    read_goal_md, registry_path, remove_goal, save_registry, update_registry, write_goal_md,
};

fn tmp_ws() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_path_buf();
    (dir, root)
}

fn mk_entry(id: &str, status: GoalStatus) -> GoalEntry {
    let mut e = GoalEntry::new(
        id.to_string(),
        format!("agent:main:session:{id}"),
        GoalCreatedBy::Human,
        Some(10),
        None,
        1_000,
    );
    e.status = status;
    e
}

#[test]
fn registry_roundtrip_and_update() {
    let (_d, ws) = tmp_ws();
    // 空表（文件不存在）
    assert!(load_registry(&ws).unwrap().is_empty());
    // 写两条 → 读回
    save_registry(
        &ws,
        &[
            mk_entry("G1", GoalStatus::Active),
            mk_entry("G2", GoalStatus::Done),
        ],
    )
    .unwrap();
    let loaded = load_registry(&ws).unwrap();
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded[0].id, "G1");
    assert_eq!(loaded[0].status, GoalStatus::Active);
    assert_eq!(loaded[0].max_rounds, 10);
    assert_eq!(loaded[1].status, GoalStatus::Done);
    // 提案式评估闸：pending_done / idle_rounds / pause_reason serde round-trip
    // 保留（新字段全 serde default，旧注册表文件零迁移加载）。
    let mut with_pending = mk_entry("G3", GoalStatus::Active);
    with_pending.pending_done = Some(crate::state::PendingDone {
        reason: "验收达标".to_string(),
        at_ms: 2_000,
        round: 3,
    });
    with_pending.idle_rounds = 2;
    with_pending.pause_reason = Some("idle".to_string());
    save_registry(&ws, &[mk_entry("G1", GoalStatus::Active), with_pending]).unwrap();
    let loaded = load_registry(&ws).unwrap();
    let g3 = loaded.iter().find(|e| e.id == "G3").unwrap();
    let pending = g3
        .pending_done
        .as_ref()
        .expect("pending_done round-trip 保留");
    assert_eq!(pending.reason, "验收达标");
    assert_eq!(pending.round, 3);
    assert_eq!(g3.idle_rounds, 2);
    assert_eq!(g3.pause_reason.as_deref(), Some("idle"));
    // 缺省形态（无申报/零空转）round-trip 后字段不冒值。
    let fresh = loaded.iter().find(|e| e.id == "G1").unwrap();
    assert!(fresh.pending_done.is_none());
    assert_eq!(fresh.idle_rounds, 0);
    assert!(fresh.pause_reason.is_none());
    // update：状态转移 + 字段更新
    update_registry(&ws, |entries| {
        let e = entries.iter_mut().find(|e| e.id == "G1").unwrap();
        e.status = GoalStatus::Blocked;
        e.blocked_code = Some("round-limit".to_string());
        Ok(())
    })
    .unwrap();
    let loaded = load_registry(&ws).unwrap();
    assert_eq!(loaded[0].status, GoalStatus::Blocked);
    assert_eq!(loaded[0].blocked_code.as_deref(), Some("round-limit"));
}

#[test]
fn update_registry_err_leaves_file_untouched() {
    let (_d, ws) = tmp_ws();
    save_registry(&ws, &[mk_entry("G1", GoalStatus::Active)]).unwrap();
    // f 返回 Err → 整表放弃，内存中的修改不落盘
    let err: String = update_registry::<()>(&ws, |entries| {
        entries[0].status = GoalStatus::Done;
        Err("拒绝本次变更".to_string())
    })
    .unwrap_err();
    assert!(err.contains("拒绝本次变更"));
    let loaded = load_registry(&ws).unwrap();
    assert_eq!(loaded[0].status, GoalStatus::Active);
}

#[test]
fn goal_md_write_read_missing() {
    let (_d, ws) = tmp_ws();
    assert!(read_goal_md(&ws, "G1").unwrap().is_none());
    write_goal_md(&ws, "G1", "# 目标\n修复登录 bug").unwrap();
    assert_eq!(
        read_goal_md(&ws, "G1").unwrap().unwrap(),
        "# 目标\n修复登录 bug"
    );
    assert!(goal_md_path(&ws, "G1").ends_with("goals/G1.goal.md"));
}

#[test]
fn evals_append_and_tail() {
    let (_d, ws) = tmp_ws();
    // BUG-20261217-005 起 append_eval 有注册表在场检查——先注册。
    save_registry(&ws, &[mk_entry("G1", GoalStatus::Active)]).unwrap();
    assert!(read_evals_tail(&ws, "G1", 10).is_empty());
    for i in 0..5u64 {
        append_eval(
            &ws,
            "G1",
            &EvalRecord {
                at_ms: 1_000 + i as i64,
                round: i + 1,
                verdict: if i == 4 { "done" } else { "continue" }.to_string(),
                gap: (i != 4).then(|| format!("缺口{i}")),
                model: "test-model".to_string(),
                duration_ms: 100,
                raw_excerpt: String::new(),
            },
        )
        .unwrap();
    }
    let tail = read_evals_tail(&ws, "G1", 3);
    assert_eq!(tail.len(), 3);
    assert_eq!(tail[0].round, 3); // 原序旧→新
    assert_eq!(tail[2].verdict, "done");
    // 全量
    assert_eq!(read_evals_tail(&ws, "G1", 100).len(), 5);
}

#[test]
fn alloc_id_monotonic() {
    let (_d, ws) = tmp_ws();
    assert_eq!(alloc_id(&ws).unwrap(), "G1");
    std::fs::create_dir_all(goals_dir(&ws)).unwrap();
    write_goal_md(&ws, "G1", "a").unwrap();
    // BUG-20261217-005 起 append_eval 有注册表在场检查——先注册 G3。
    save_registry(&ws, &[mk_entry("G3", GoalStatus::Active)]).unwrap();
    append_eval(
        &ws,
        "G3",
        &EvalRecord {
            at_ms: 1,
            round: 1,
            verdict: "continue".to_string(),
            gap: None,
            model: "m".to_string(),
            duration_ms: 1,
            raw_excerpt: String::new(),
        },
    )
    .unwrap();
    // 扫 G1.goal.md 与 G3.evals.jsonl → max+1
    assert_eq!(alloc_id(&ws).unwrap(), "G4");
}

/// 回归锁：alloc_id 必须并入注册表条目取 max——手删文件/部分恢复造成的
/// 文件-注册表错位下，不与残留条目撞 id（撞 id 会让按 id 查找的更新/删除
/// 命中错行，评估闸把 done 写到孤儿条目上、新目标永不能关闭）。
#[test]
fn alloc_id_considers_registry_not_just_files() {
    let (_d, ws) = tmp_ws();
    // 错位态：注册表有 G7，goals/ 目录文件全被手删 → 不得回退分配 G1
    save_registry(&ws, &[mk_entry("G7", GoalStatus::Active)]).unwrap();
    assert_eq!(alloc_id(&ws).unwrap(), "G8");
    // 混合态：文件 G2 + 注册表 G7 → 两者都算
    std::fs::create_dir_all(goals_dir(&ws)).unwrap();
    write_goal_md(&ws, "G2", "a").unwrap();
    assert_eq!(alloc_id(&ws).unwrap(), "G8");
    // BUG-20261205-051：损坏注册表不再静默退回纯文件扫描（跳过注册表 =
    // 重开本测试前两段要防的撞 id 面——注册表修复后条目回来即撞号），
    // 改为诚实 Err 透传。
    std::fs::create_dir_all(ws.join("config")).unwrap();
    std::fs::write(ws.join("config").join("goals.json"), "{broken").unwrap();
    std::fs::remove_file(goal_md_path(&ws, "G2")).unwrap();
    assert!(
        alloc_id(&ws).is_err(),
        "损坏注册表必须诚实 Err，不得静默跳过分配"
    );
}

// BUG-20261205-051 回归锁：id 空间耗尽（注册表条目 G<u64::MAX>）必须诚实
// Err——旧 `max+1` debug panic / release 回绕 G0（后续创建撞 G0、find-by-id
// 命中错行）。
#[test]
fn alloc_id_overflow_errs() {
    let (_d, ws) = tmp_ws();
    save_registry(
        &ws,
        &[mk_entry("G18446744073709551615", GoalStatus::Active)],
    )
    .unwrap();
    let err = alloc_id(&ws).unwrap_err();
    assert!(err.contains("耗尽"), "诚实报错: {err}");
    // 手放文件名同款触发面。
    let (_d2, ws2) = tmp_ws();
    std::fs::create_dir_all(goals_dir(&ws2)).unwrap();
    std::fs::write(goals_dir(&ws2).join("G18446744073709551615.goal.md"), "x").unwrap();
    assert!(alloc_id(&ws2).is_err());
}

#[test]
fn remove_goal_three_way_cleanup() {
    let (_d, ws) = tmp_ws();
    save_registry(
        &ws,
        &[
            mk_entry("G1", GoalStatus::Active),
            mk_entry("G2", GoalStatus::Done),
        ],
    )
    .unwrap();
    write_goal_md(&ws, "G1", "g").unwrap();
    append_eval(
        &ws,
        "G1",
        &EvalRecord {
            at_ms: 1,
            round: 1,
            verdict: "continue".to_string(),
            gap: None,
            model: "m".to_string(),
            duration_ms: 1,
            raw_excerpt: String::new(),
        },
    )
    .unwrap();
    remove_goal(&ws, "G1").unwrap();
    // 注册表行删除、文件两清、G2 不受累
    let loaded = load_registry(&ws).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].id, "G2");
    assert!(read_goal_md(&ws, "G1").unwrap().is_none());
    assert!(read_evals_tail(&ws, "G1", 10).is_empty());
    // 不存在的 id = Err
    assert!(remove_goal(&ws, "G9").is_err());
}

// BUG-20261120-025 横向同族回归锁：记事本「带 BOM 的 UTF-8」保存形态——
// 旧形态裸 read_to_string 的前导 \u{FEFF} 会让 serde_json 报错（registry
// 全灭）/BOM 杂质进 goal.md 内容（LLM 上下文）/jsonl 首行误判损坏静默跳过。
// 三个读取面都必须对 BOM 前缀文件照常工作（read_config_string/strip_bom
// 单一真相源，BUG-20261115-036 同族纪律）。
#[test]
fn bom_prefixed_registry_loads() {
    let (_d, ws) = tmp_ws();
    save_registry(&ws, &[mk_entry("G1", GoalStatus::Active)]).unwrap();
    let path = registry_path(&ws);
    let plain = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("\u{feff}{plain}")).unwrap();
    let loaded = load_registry(&ws).expect("BOM 前缀注册表必须照常加载");
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].id, "G1");
}

#[test]
fn bom_prefixed_goal_md_content_is_stripped() {
    let (_d, ws) = tmp_ws();
    std::fs::create_dir_all(goals_dir(&ws)).unwrap();
    let path = goal_md_path(&ws, "G1");
    std::fs::write(&path, "\u{feff}目标正文").unwrap();
    let md = read_goal_md(&ws, "G1").unwrap().expect("goal.md 存在");
    assert!(!md.contains('\u{feff}'), "BOM 不得进 goal.md 内容");
    assert_eq!(md, "目标正文");
}

#[test]
fn bom_prefixed_evals_first_line_not_dropped() {
    let (_d, ws) = tmp_ws();
    // BUG-20261217-005 起 append_eval 有注册表在场检查——先注册。
    save_registry(&ws, &[mk_entry("G1", GoalStatus::Active)]).unwrap();
    for i in 0..2u64 {
        append_eval(
            &ws,
            "G1",
            &EvalRecord {
                at_ms: 1_000 + i as i64,
                round: i + 1,
                verdict: "continue".to_string(),
                gap: None,
                model: "test-model".to_string(),
                duration_ms: 100,
                raw_excerpt: String::new(),
            },
        )
        .unwrap();
    }
    let path = goals_dir(&ws).join("G1.evals.jsonl");
    let plain = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("\u{feff}{plain}")).unwrap();
    let tail = read_evals_tail(&ws, "G1", 10);
    assert_eq!(tail.len(), 2, "BOM 前缀不得吞掉 jsonl 首条评估记录");
    assert_eq!(tail[0].round, 1);
}

// BUG-20261217-005 回归锁：评估窗口（分钟级 LLM）内人 delete 后，迟到的
// 评估留痕不得复活孤儿台账——remove_goal 三清已删 evals.jsonl，盲 append
// 会在盘上重建孤儿文件（Dashboard evals 查询有在场检查不展示，残留只误导
// 审计）。突变验证：摘掉 append_eval 开头的在场检查本测必红（Err 臂变
// unwrap panic / exists 臂变 true）。
#[test]
fn orphan_append_eval_rejected() {
    let (_d, ws) = tmp_ws();
    let rec = EvalRecord {
        at_ms: 1,
        round: 1,
        verdict: "continue".to_string(),
        gap: None,
        model: "m".to_string(),
        duration_ms: 1,
        raw_excerpt: String::new(),
    };
    // 未注册 id：拒绝 + 不落任何文件
    let err = append_eval(&ws, "G1", &rec).unwrap_err();
    assert!(err.contains("not in registry"), "不在场必须诚实拒绝: {err}");
    assert!(
        !goals_dir(&ws).join("G1.evals.jsonl").exists(),
        "被拒的 append 不得创建孤儿台账文件"
    );
    // 注册 → append 成功 → 人 delete（三清）→ 迟到 append 拒绝且不复活文件
    save_registry(&ws, &[mk_entry("G2", GoalStatus::Active)]).unwrap();
    append_eval(&ws, "G2", &rec).unwrap();
    remove_goal(&ws, "G2").unwrap();
    assert!(!goals_dir(&ws).join("G2.evals.jsonl").exists());
    let err = append_eval(&ws, "G2", &rec).unwrap_err();
    assert!(
        err.contains("not in registry"),
        "删除后的迟到留痕必须拒绝: {err}"
    );
    assert!(
        !goals_dir(&ws).join("G2.evals.jsonl").exists(),
        "迟到留痕不得复活已三清的台账文件"
    );
}

// BUG-20261222-006：evals 台账撕裂尾——读侧不整文件静默空、append 前补尾
// 不粘连（修复前：read_to_string 失败 = 静默空 vec；无换行尾 = 新记录拼上
// 撕裂行两行全丢）。
#[test]
fn torn_multibyte_tail_evals_still_load_healthy_prefix() {
    let (_d, ws) = tmp_ws();
    save_registry(&ws, &[mk_entry("G1", GoalStatus::Active)]).unwrap();
    append_eval(
        &ws,
        "G1",
        &EvalRecord {
            at_ms: 1_000,
            round: 1,
            verdict: "continue".to_string(),
            gap: Some("缺口".to_string()),
            model: "test-model".to_string(),
            duration_ms: 100,
            raw_excerpt: String::new(),
        },
    )
    .unwrap();
    let path = goals_dir(&ws).join("G1.evals.jsonl");
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        f.write_all(b"{\"verdict\":\"\xE5").unwrap();
    }
    let tail = read_evals_tail(&ws, "G1", 10);
    assert_eq!(tail.len(), 1, "撕裂尾只损失自身，完好前缀照常加载");
    assert_eq!(tail[0].verdict, "continue");
}

#[test]
fn append_eval_after_torn_tail_keeps_new_record_parseable() {
    let (_d, ws) = tmp_ws();
    save_registry(&ws, &[mk_entry("G1", GoalStatus::Active)]).unwrap();
    let path = goals_dir(&ws).join("G1.evals.jsonl");
    // 手工布景：好一行 + 无换行撕裂尾。
    let mut bytes = serde_json::to_string(&EvalRecord {
        at_ms: 1_000,
        round: 1,
        verdict: "continue".to_string(),
        gap: None,
        model: "test-model".to_string(),
        duration_ms: 100,
        raw_excerpt: String::new(),
    })
    .unwrap()
    .into_bytes();
    bytes.push(b'\n');
    bytes.extend_from_slice(b"{\"verdict\":\"\xE5");
    std::fs::create_dir_all(goals_dir(&ws)).unwrap();
    std::fs::write(&path, &bytes).unwrap();

    append_eval(
        &ws,
        "G1",
        &EvalRecord {
            at_ms: 2_000,
            round: 2,
            verdict: "done".to_string(),
            gap: None,
            model: "test-model".to_string(),
            duration_ms: 100,
            raw_excerpt: String::new(),
        },
    )
    .unwrap();

    let tail = read_evals_tail(&ws, "G1", 10);
    assert_eq!(tail.len(), 2, "撕裂尾补齐后新记录独立成行");
    assert_eq!(tail[0].verdict, "continue");
    assert_eq!(tail[1].verdict, "done");
}

// ── BUG-20261223-039：read_evals_tail 读失败分型 ──────────────────────

/// 极简事件捕获 subscriber（测试专用——nemesis-goals 是零 tokio 内核
/// crate，不为一条 warn 断言引入 tracing-subscriber dev-dep）。只收事件
/// message 字段。
struct EventRecorder(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl tracing::Subscriber for EventRecorder {
    fn enabled(&self, _meta: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut msg = String::new();
        event.record(
            &mut |field: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                if field.name() == "message" {
                    msg = format!("{value:?}");
                }
            },
        );
        self.0.lock().unwrap().push(msg);
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

/// 线程作用域捕获（纯 sync 测试专用：单线程全栈，scoped TLS 默认
/// dispatcher 全程可见）。set_default 不重建 interest 缓存（BUG-20261115-027
/// 先例）：显式重建，否则本线程无 subscriber 期首评过的 callsite 缓存
/// NEVER 会把 emit 宏层短路。
fn capture_events() -> (
    tracing::subscriber::DefaultGuard,
    std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) {
    let buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let guard = tracing::subscriber::set_default(EventRecorder(buf.clone()));
    tracing::callsite::rebuild_interest_cache();
    (guard, buf)
}

/// 读失败分型：非 NotFound（确定性注入——台账位点放目录，`std::fs::read`
/// 在 Windows = Access Denied / Unix = EISDIR，两平台均非 NotFound）必须
/// warn 留线索（旧形态 `let Ok(..) else` 静默当空台账 = 展示面「零评估
/// 史」假象无从定位），仍按空表返回不 panic；NotFound（尚无评估）静默。
/// 第二段断言同时是捕获器阳性对照（subscriber 坏 = 该断言红）。
#[test]
fn read_evals_tail_warns_on_non_notfound_read_failure_only() {
    let (_d, ws) = tmp_ws();
    // NotFound 臂：文件缺席 = 合法空台账，不得有 warn。
    let (guard, events) = capture_events();
    let out = read_evals_tail(&ws, "G1", 10);
    drop(guard);
    assert!(out.is_empty());
    assert!(
        !events
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.contains("读评估台账失败")),
        "NotFound 臂不得报读失败: {:?}",
        events.lock().unwrap()
    );
    // 非 NotFound 臂：位点放目录。
    let site = goals_dir(&ws).join("G1.evals.jsonl");
    std::fs::create_dir_all(&site).unwrap();
    let (guard, events) = capture_events();
    let out = read_evals_tail(&ws, "G1", 10);
    drop(guard);
    assert!(out.is_empty(), "读失败按空表返回: {out:?}");
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.contains("读评估台账失败")),
        "非 NotFound 读失败必须 warn 留线索: {:?}",
        events.lock().unwrap()
    );
}

// ── BUG-20261223-040：目录枚举逐项错误（截断清单）不得当全集 ──────────

/// 真实 read_dir 条目流前 `keep` 项之后注入一个枚举错误，其后不再有
/// 条目（std 语义：OS 枚举中途失败后恰好一个 Err 即终止——Err 之后的
/// 条目对调用方不可见，与 FindNextFileW / readdir 中途失败同形）。
fn entries_with_fault_at(
    dir: &std::path::Path,
    keep: usize,
) -> impl Iterator<Item = std::io::Result<std::fs::DirEntry>> {
    let head: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .take(keep)
        .map(|r| r.unwrap())
        .collect();
    head.into_iter()
        .map(Ok)
        .chain(std::iter::once(Err(std::io::Error::other(
            "injected mid-iteration",
        ))))
}

/// 分配面：枚举中途失败 = 已存 id 集未知（截断清单的 max 偏小 → 分配到
/// 已有 goal.md 的 id），必须诚实 Err 且带目录现场；完整枚举照常取真
/// 最大值。
#[test]
fn alloc_id_scan_errs_on_mid_iteration_enumeration_error() {
    let (_d, ws) = tmp_ws();
    std::fs::create_dir_all(goals_dir(&ws)).unwrap();
    for name in ["G3.goal.md", "G7.goal.md"] {
        std::fs::write(goals_dir(&ws).join(name), "x").unwrap();
    }
    let dir = goals_dir(&ws);
    // 干净对照：完整条目流取到真最大值。
    let clean = std::fs::read_dir(&dir).unwrap();
    assert_eq!(max_goal_id_in(clean, &dir).unwrap(), 7);
    // 截断：首项之后枚举失败。
    let err = max_goal_id_in(entries_with_fault_at(&dir, 1), &dir).unwrap_err();
    assert!(err.contains("中断"), "枚举失败必须诚实 Err: {err}");
    assert!(err.contains("injected"), "错误必须带 OS 根因: {err}");
    assert!(
        err.contains(&dir.display().to_string()),
        "错误必须带目录现场: {err}"
    );
    // 公开面不受影响：完整枚举照常分配。
    assert_eq!(alloc_id(&ws).unwrap(), "G8");
}
