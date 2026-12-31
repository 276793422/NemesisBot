//! dossier 导出单元测试（临时 store + 临时目录，零网络零 LLM）。

use super::*;
use crate::assignment::Actor;
use crate::models::{CommentType, NewComment, NewIssue};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(name: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-dossiertest-{}-{name}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn temp_store(name: &str) -> (BoardStore, PathBuf) {
    let dir = temp_dir(name);
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    (store, dir)
}

fn admin() -> Actor {
    Actor::admin("tester")
}

fn new_issue(title: &str) -> NewIssue {
    NewIssue {
        title: title.to_string(),
        creator: admin(),
        ..NewIssue::default()
    }
}

/// 无账闭包（usage.csv 只剩表头，诚实缺行）。
const NO_USAGE: fn(&str) -> Option<DossierUsage> = |_| None;

#[test]
fn test_issue_tree_export_structure_and_notes() {
    let (store, dir) = temp_store("tree");
    let ws = temp_dir("ws");
    let parent = store.create_issue(new_issue("父任务")).expect("create");
    let child = store
        .create_issue(NewIssue {
            parent_issue_id: Some(parent.id),
            ..new_issue("子任务")
        })
        .expect("create child");
    store
        .add_comment(NewComment {
            issue_id: parent.id,
            author: admin(),
            content: "第一手评论".into(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .expect("comment");
    store
        .add_activity(parent.id, &admin(), "status_changed", Some("todo→done"))
        .expect("activity");
    store
        .insert_dispatch("task-abc", child.id, "node-w", &admin())
        .expect("dispatch");

    let out_root = ws.join("logs").join("dossiers");
    let outcome =
        export_issue_tree(&store, &parent.number, &ws, &out_root, &NO_USAGE, None).expect("export");

    assert_eq!(
        outcome.issue_numbers,
        vec![parent.number.clone(), child.number.clone()]
    );
    // 执行档案未落地（无项目档案、无收件箱）→ 诚实注记。
    assert!(
        outcome
            .notes
            .iter()
            .any(|n| n.contains("执行档案未落地") && n.contains("task-abc")),
        "notes: {:?}",
        outcome.notes
    );

    let root = outcome.root;
    assert!(root.join("README.md").is_file());
    assert!(root.join("timeline.md").is_file());
    assert!(root.join("usage.csv").is_file());
    for f in ["activities.jsonl", "comments.jsonl", "dispatches.jsonl"] {
        assert!(root.join("audit").join(f).is_file(), "missing {f}");
    }
    let comments = std::fs::read_to_string(root.join("audit/comments.jsonl")).unwrap();
    assert!(comments.contains("第一手评论"));
    let dispatches = std::fs::read_to_string(root.join("audit/dispatches.jsonl")).unwrap();
    assert!(dispatches.contains("task-abc") && dispatches.contains("node-w"));
    let readme = std::fs::read_to_string(root.join("README.md")).unwrap();
    assert!(readme.contains("执行档案未落地"));
    // 无账 = usage.csv 只有表头。
    let csv = std::fs::read_to_string(root.join("usage.csv")).unwrap();
    assert_eq!(csv.lines().count(), 1);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn test_project_export_records_inbox_usage() {
    let (store, dir) = temp_store("proj");
    let ws = temp_dir("ws");
    let archive = temp_dir("archive");
    let project = store
        .create_project(
            "星舰",
            "desc",
            None,
            "🚀",
            "验收",
            Some(archive.to_str().unwrap()),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("project");
    let a = store
        .create_issue(NewIssue {
            project_id: Some(project.id),
            ..new_issue("任务A")
        })
        .expect("a");
    let b = store
        .create_issue(NewIssue {
            project_id: Some(project.id),
            ..new_issue("任务B")
        })
        .expect("b");
    store
        .insert_dispatch("task-a1", a.id, "node-w", &admin())
        .expect("dispatch");
    store
        .insert_dispatch("task-b2", b.id, "node-x", &admin())
        .expect("dispatch2");

    // 项目档案：records/<A>/execution/<ts>/log.md + timeline.jsonl 事件。
    let rec = archive
        .join("records")
        .join(&a.number)
        .join("execution")
        .join("20260929_100000");
    std::fs::create_dir_all(&rec).unwrap();
    std::fs::write(rec.join("00.request.md"), "逐轮原文").unwrap();
    std::fs::write(
        archive.join("timeline.jsonl"),
        format!(
            "{{\"issue\":\"{}\",\"ts\":\"2026-09-29T10:00:00+08:00\",\"kind\":\"dispatch\",\"summary\":\"派出\"}}\n",
            a.number
        ),
    )
    .unwrap();

    // 收件箱：task-b2 未安置档案（诚实可见形态）。
    let inbox = ws.join("cluster").join("inbox").join("task-b2");
    std::fs::create_dir_all(&inbox).unwrap();
    std::fs::write(inbox.join("01.AI.Request.raw.json"), "{}").unwrap();

    // 用量闭包：task-a1 有账（带 reasoning），task-b2 无账（缺行诚实）。
    let usage_of = |tid: &str| {
        (tid == "task-a1").then_some(DossierUsage {
            input_tokens: 100,
            output_tokens: 20,
            reasoning_tokens: Some(30),
        })
    };

    let out_root = ws.join("logs").join("dossiers");
    let outcome =
        export_project(&store, project.id, &ws, &out_root, &usage_of, None).expect("export");
    assert_eq!(outcome.issue_numbers.len(), 2);
    assert!(outcome.notes.is_empty(), "notes: {:?}", outcome.notes);

    let root = outcome.root;
    // records 拷贝到位。
    assert!(
        root.join("records")
            .join(&a.number)
            .join("execution")
            .join("20260929_100000")
            .join("00.request.md")
            .is_file()
    );
    // inbox-unplaced 收进档案。
    assert!(
        root.join("inbox-unplaced")
            .join("task-b2")
            .join("01.AI.Request.raw.json")
            .is_file()
    );
    // usage.csv：task-a1 有账（120；reasoning 列 = 30），task-b2 无账缺行。
    let csv = std::fs::read_to_string(root.join("usage.csv")).unwrap();
    assert!(csv.contains("task-a1,node-w,100,20,120,30"), "csv: {csv}");
    assert!(!csv.contains("task-b2"));
    // timeline.md 含项目档案事件 + README 含项目名。
    let tl = std::fs::read_to_string(root.join("timeline.md")).unwrap();
    assert!(tl.contains("派出"), "timeline: {tl}");
    let readme = std::fs::read_to_string(root.join("README.md")).unwrap();
    assert!(readme.contains("星舰"));

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&archive);
}

#[test]
fn test_missing_archive_dir_note_and_error_paths() {
    let (store, dir) = temp_store("gap");
    let ws = temp_dir("ws");
    let project = store
        .create_project(
            "孤儿",
            "",
            None,
            "x",
            "",
            Some("Z:/definitely/not/exist"),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("project");
    let _a = store
        .create_issue(NewIssue {
            project_id: Some(project.id),
            ..new_issue("A")
        })
        .expect("a");
    let outcome =
        export_project(&store, project.id, &ws, &ws.join("out"), &NO_USAGE, None).expect("export");
    assert!(
        outcome
            .notes
            .iter()
            .any(|n| n.contains("项目未绑定档案目录")),
        "notes: {:?}",
        outcome.notes
    );

    // 编号不存在 → Err；空项目 → Err。
    assert!(export_issue_tree(&store, "NB-99999", &ws, &ws.join("out"), &NO_USAGE, None).is_err());
    let empty = store
        .create_project(
            "空项目",
            "",
            None,
            "x",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    assert!(export_project(&store, empty.id, &ws, &ws.join("out"), &NO_USAGE, None).is_err());

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn test_tree_export_includes_grandchildren() {
    let (store, dir) = temp_store("depth");
    let ws = temp_dir("ws");
    let p = store.create_issue(new_issue("P")).unwrap();
    let c = store
        .create_issue(NewIssue {
            parent_issue_id: Some(p.id),
            ..new_issue("C")
        })
        .unwrap();
    let g = store
        .create_issue(NewIssue {
            parent_issue_id: Some(c.id),
            ..new_issue("G")
        })
        .unwrap();
    let outcome =
        export_issue_tree(&store, &p.number, &ws, &ws.join("out"), &NO_USAGE, None).unwrap();
    assert_eq!(
        outcome.issue_numbers,
        vec![p.number.clone(), c.number.clone(), g.number.clone()]
    );
    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    assert!(readme.contains("G"));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

/// U-C 单一真相源断言：timeline.md 与 `timeline::collect_issue_timeline`
/// 同源——聚合出的每个事件摘要都能在导出的 markdown 里找到。
#[test]
fn test_timeline_md_shares_aggregation_source() {
    let (store, dir) = temp_store("ucsrc");
    let ws = temp_dir("ws");
    let issue = store.create_issue(new_issue("同源")).unwrap();
    store
        .add_activity(
            issue.id,
            &admin(),
            "auto_decide",
            Some(r#"{"verdict":"FAIL"}"#),
        )
        .unwrap();
    store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: admin(),
            content: "交付已上传".into(),
            parent_id: None,
            ctype: CommentType::Delivery,
        })
        .unwrap();
    store
        .insert_dispatch("task-uc", issue.id, "node-w", &admin())
        .unwrap();

    let outcome =
        export_issue_tree(&store, &issue.number, &ws, &ws.join("out"), &NO_USAGE, None).unwrap();
    let md = std::fs::read_to_string(outcome.root.join("timeline.md")).unwrap();

    let events = crate::timeline::collect_issue_timeline(&store, issue.id, Vec::new());
    assert!(events.len() >= 3, "events: {events:?}");
    for ev in &events {
        let needle = match ev.source {
            // 评论行渲染的是摘要（首行）；派发行含 task id；活动行含 action。
            "comment" => ev.summary.clone(),
            "dispatch" => ev.detail.clone().unwrap_or_default(),
            _ => ev.kind.clone(),
        };
        assert!(
            !needle.is_empty() && md.contains(&needle),
            "source={} needle={needle:?} 未出现在 timeline.md",
            ev.source
        );
    }
    // 图标形态保留（评论 💬 / 派发 📤）。
    assert!(md.contains("💬[delivery]"));
    assert!(md.contains("📤 派发 → node-w"));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

/// 读侧（三轮审计）：收件箱补收按落地侧同源消毒名探测——
/// 异形 task_id（含 `..`）不得逃出导出树，消毒名目录正常补收、落位核对
/// 不再误报未落地。
#[test]
fn test_inbox_unplaced_hostile_task_id_sanitized() {
    let (store, dir) = temp_store("t8");
    let ws = temp_dir("ws");
    let issue = store.create_issue(new_issue("补收")).expect("create");
    let hostile = "../t8escape";
    store
        .insert_dispatch(hostile, issue.id, "node-w", &admin())
        .expect("dispatch");

    // 收件箱里放一个消毒名落地目录（transfer 落地侧的实际形态）。
    let inbox = ws.join("cluster").join("inbox");
    let safe = nemesis_utils::sanitize::sanitize_path_segment(hostile);
    std::fs::create_dir_all(inbox.join(&safe).join("files")).unwrap();
    std::fs::write(inbox.join(&safe).join("files").join("a.md"), b"x").unwrap();

    let out_root = ws.join("logs").join("dossiers");
    let outcome =
        export_issue_tree(&store, &issue.number, &ws, &out_root, &NO_USAGE, None).expect("export");

    // 补收成功：消毒名目录拷进导出树 inbox-unplaced/。
    let unplaced = outcome.root.join("inbox-unplaced");
    assert!(
        unplaced.join(&safe).join("files").join("a.md").is_file(),
        "消毒名目录必须被补收"
    );
    // 无逃逸：旧形态裸拼会落 root/inbox-unplaced/../t8escape = root/t8escape。
    assert!(!outcome.root.join("t8escape").exists(), "不得逃出导出树");

    // 落位核对（unplaced 探针同源消毒）不再误报未落地。
    assert!(
        !outcome.notes.iter().any(|n| n.contains("执行档案未落地")),
        "notes: {:?}",
        outcome.notes
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

/// usage.csv 字段消毒：worker_id 是用户自设自由文本
/// （cluster init --name / node.update_identity，无字符集校验），含逗号/
/// 引号的名字此前裸拼错位移列。现在走 nemesis_utils 单一真相源消毒
/// （RFC 4180 引号包裹 + 内部引号翻倍）；普通名字逐字节直通由
/// test_project_export_records_inbox_usage 的 `task-a1,node-w,100,20,120`
/// 断言钉住（无谓引号即红）。
#[test]
fn test_usage_csv_escapes_hostile_worker_id() {
    let (store, dir) = temp_store("csv");
    let ws = temp_dir("ws");
    let issue = store.create_issue(new_issue("账")).unwrap();
    let hostile = "bad,\"quote\" name";
    store
        .insert_dispatch("task-c1", issue.id, hostile, &admin())
        .unwrap();
    let usage_of = |tid: &str| {
        (tid == "task-c1").then_some(DossierUsage {
            input_tokens: 100,
            output_tokens: 20,
            reasoning_tokens: None,
        })
    };
    let outcome =
        export_issue_tree(&store, &issue.number, &ws, &ws.join("out"), &usage_of, None).unwrap();
    let csv = std::fs::read_to_string(outcome.root.join("usage.csv")).unwrap();
    // 恰两行（表头 + 一行数据）：引号字段不得把行拆碎。
    assert_eq!(csv.lines().count(), 2, "csv: {csv}");
    assert_eq!(
        csv.lines().nth(1).unwrap(),
        // reasoning None = 空单元格（未上报≠上报零，与 B74 语义一致）。
        "task-c1,\"bad,\"\"quote\"\" name\",100,20,120,"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

/// dossier 导出的目录递归必须跳过目录符号链接——
/// 链接环（junction/symlink 指回父目录自身）在旧实现（`p.is_dir()`
/// 跟随链接）下整子树以「loop\loop\...」假路径重复拷贝几十层，直到
/// OS 路径长度上限才收敛（导出目录被垃圾嵌套拷贝污染）。
/// 链接创建免提权降级链：symlink_dir（开发者模式/管理员）→
/// junction（mklink /J，任何用户）。
#[cfg(windows)]
fn make_dir_link(target: &std::path::Path, link: &std::path::Path) {
    use std::os::windows::fs::symlink_dir;
    if symlink_dir(target, link).is_ok() {
        return;
    }
    let out = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("spawn cmd mklink");
    assert!(
        out.status.success(),
        "创建目录链接失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
fn make_dir_link(target: &std::path::Path, link: &std::path::Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn copy_dir_and_walk_skip_symlink_cycles() {
    let dir = temp_dir("symcycle");
    let src = dir.join("records");
    let sub = src.join("issue").join("execution");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("x.md"), "data").unwrap();

    // 链接环：records/loop → records 自身
    make_dir_link(&src, &src.join("loop"));

    // 旧实现：跟随环病态重复递归（红证 = dst/loop 在位——整子树被
    // 重复拷贝进假路径）。
    let dst = dir.join("out");
    super::copy_dir_sorted(&src, &dst).unwrap();
    assert!(
        dst.join("issue").join("execution").join("x.md").is_file(),
        "真实子树照常拷贝"
    );
    assert!(!dst.join("loop").exists(), "目录链接必须跳过");
    // walk_has_dir 同环下有限返回
    assert!(super::walk_has_dir(&src, "execution"));
    assert!(!super::walk_has_dir(&src, "nonexistent"));

    let _ = std::fs::remove_dir_all(&dir);
}

/// 编号数值序回归（BUG-20261116-042）：12 单项目导出 issue_numbers 与
/// README 均按数值序（字典序直排会把 NB-10 排在 NB-2 前）。
#[test]
fn test_project_export_orders_issues_numerically() {
    let (store, dir) = temp_store("numorder");
    let ws = temp_dir("numws");
    let project = store
        .create_project(
            "数值序",
            "desc",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("project");
    for k in 1..=12 {
        store
            .create_issue(NewIssue {
                project_id: Some(project.id),
                ..new_issue(&format!("任务{k}"))
            })
            .expect("create");
    }

    let out_root = ws.join("logs").join("dossiers");
    let outcome =
        export_project(&store, project.id, &ws, &out_root, &NO_USAGE, None).expect("export");
    assert_eq!(
        outcome.issue_numbers,
        (1..=12).map(|k| format!("NB-{k}")).collect::<Vec<_>>()
    );
    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    assert!(
        readme.find("NB-9").unwrap() < readme.find("NB-10").unwrap(),
        "README 编号顺序应为数值序（NB-9 在 NB-10 前）"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

/// 过程材料包整版（BUG 2026-12-01）：合成 request_logs 六目录四形态
/// （派发斜杠 / 派发冒号 / master 评审 / web 跳过 / 无标签子代理跳过 /
/// task 前缀子串防误收）+ session meta + spill + delivery_quarantine +
/// board.db 快照，整项目导出（ProjectWide）全链断言。
#[test]
fn test_project_export_collects_process_materials() {
    let (store, dir) = temp_store("proc");
    let ws = temp_dir("procws");
    let archive = temp_dir("procarch");
    let project = store
        .create_project(
            "过程",
            "",
            None,
            "",
            "",
            Some(archive.to_str().unwrap()),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("project");
    let issue = store
        .create_issue(NewIssue {
            project_id: Some(project.id),
            ..new_issue("过程单")
        })
        .unwrap();
    store
        .insert_dispatch("task-p1", issue.id, "node-w", &admin())
        .unwrap();
    // 执行档案落地（防「执行档案未落地」缺口注记，保持干净导出语义）。
    let exec = archive
        .join("records")
        .join(&issue.number)
        .join("execution")
        .join("20260101_000000");
    std::fs::create_dir_all(&exec).unwrap();
    std::fs::write(exec.join("00.request.md"), b"worker raw").unwrap();

    // 合成 request_logs：目录名模拟 {时间戳}_{后缀}，Chat ID 行固定头部。
    let rl = ws.join("logs").join("request_logs");
    let mk = |name: &str, chat: &str| {
        let d = rl.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("00.request.md"),
            format!("# Request\n\n**Chat ID**: {chat}\n\nbody"),
        )
        .unwrap();
    };
    mk("20260101_000001_a", "board_dispatch/task-p1"); // 斜杠形态
    mk("20260101_000002_b", "board_dispatch:task-p1"); // 冒号形态（admission）
    mk("20260101_000003_c", "subagent:board-review:u-1"); // master 轮次
    mk("20260101_000004_d", "web:42"); // dashboard 对话 → 跳过
    mk("20260101_000005_e", "subagent:no-label:u-2"); // 非 board 子代理 → 跳过
    mk("20260101_000006_f", "board_dispatch/task-p10"); // 前缀子串 → 不误收

    // session meta（消毒名 = 落盘侧同源）+ spill。
    let sl = ws.join("logs").join("session_logs");
    std::fs::create_dir_all(&sl).unwrap();
    let safe_dispatch = nemesis_utils::sanitize::sanitize_path_segment("board_dispatch/task-p1");
    std::fs::write(sl.join(format!("{safe_dispatch}.meta.json")), b"{}").unwrap();
    let safe_master = nemesis_utils::sanitize::sanitize_path_segment("subagent:board-review:u-1");
    std::fs::write(sl.join(format!("{safe_master}.meta.json")), b"{}").unwrap();
    let spill = ws.join("logs").join("spill").join(&safe_dispatch);
    std::fs::create_dir_all(&spill).unwrap();
    std::fs::write(spill.join("1_x.txt"), b"run_checks output").unwrap();

    // 隔离区（原名目录形态）。
    let q = ws.join("logs").join("delivery_quarantine").join("task-p1");
    std::fs::create_dir_all(&q).unwrap();
    std::fs::write(q.join("polluted.md"), b"x").unwrap();

    let out_root = ws.join("logs").join("dossiers");
    let outcome = export_project(&store, project.id, &ws, &out_root, &NO_USAGE, None).unwrap();

    let process = outcome.root.join("process");
    // INDEX.tsv：表头 + 3 行收录（两形态派发 + master）。
    let index = std::fs::read_to_string(process.join("llm_calls").join("INDEX.tsv")).unwrap();
    let rows: Vec<&str> = index.lines().collect();
    assert_eq!(rows.len(), 4, "表头+3 行收录: {index}");
    assert!(
        index.contains("board_dispatch/task-p1\t派发执行\tNB-"),
        "{index}"
    );
    assert!(
        index.contains("board_dispatch:task-p1\t派发执行\tNB-"),
        "{index}"
    );
    assert!(
        index.contains("subagent:board-review:u-1\t评审\t"),
        "{index}"
    );
    assert!(!index.contains("task-p10"), "前缀子串不得误收: {index}");
    assert!(!index.contains("web:42"), "{index}");
    // 报文实体按原目录名拷贝；跳过目录不得出现。
    assert!(
        process
            .join("llm_calls")
            .join("20260101_000001_a")
            .join("00.request.md")
            .is_file()
    );
    assert!(
        process
            .join("llm_calls")
            .join("20260101_000003_c")
            .join("00.request.md")
            .is_file()
    );
    assert!(!process.join("llm_calls").join("20260101_000004_d").exists());

    // sessions：派发 + master 消毒名 meta 各一件。
    assert!(
        process
            .join("sessions")
            .join(format!("{safe_dispatch}.meta.json"))
            .is_file()
    );
    assert!(
        process
            .join("sessions")
            .join(format!("{safe_master}.meta.json"))
            .is_file()
    );
    // spill / 隔离区。
    assert!(
        process
            .join("spill")
            .join(&safe_dispatch)
            .join("1_x.txt")
            .is_file()
    );
    assert!(
        process
            .join("delivery_quarantine")
            .join("task-p1")
            .join("polluted.md")
            .is_file()
    );

    // board.db 快照：独立打开可回读（issue 计数 = 1）。
    let snap = process.join("board.db");
    assert!(snap.is_file());
    let conn = rusqlite::Connection::open(&snap).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM issue", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 1, "快照必须是含数据的完整库");

    // README 过程材料节 + 收录口径；干净导出缺口注记保持空。
    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    assert!(
        readme.contains("## 过程材料（process/）"),
        "readme: {readme}"
    );
    assert!(readme.contains("收录口径"), "readme: {readme}");
    assert!(readme.contains("收录 3 个调用目录"), "readme: {readme}");
    assert!(readme.contains("dashboard 对话：1 个"), "readme: {readme}");
    assert!(
        outcome.notes.is_empty(),
        "干净导出缺口注记必须为空: {:?}",
        outcome.notes
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&archive);
}

/// 单树导出 = DispatchAnchored：master 轮次不收录（README 指路整项目
/// 导出），派发调用照常收录。
#[test]
fn test_issue_tree_export_process_scope_dispatch_anchored() {
    let (store, dir) = temp_store("procsingle");
    let ws = temp_dir("procsinglews");
    let issue = store.create_issue(new_issue("单树过程")).unwrap();
    store
        .insert_dispatch("task-s1", issue.id, "node-w", &admin())
        .unwrap();

    let rl = ws.join("logs").join("request_logs");
    let mk = |name: &str, chat: &str| {
        let d = rl.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("00.request.md"),
            format!("# Request\n\n**Chat ID**: {chat}\n\nbody"),
        )
        .unwrap();
    };
    mk("20260101_000001_a", "board_dispatch/task-s1");
    mk("20260101_000002_b", "subagent:board-planner:u-9");

    let outcome =
        export_issue_tree(&store, &issue.number, &ws, &ws.join("out"), &NO_USAGE, None).unwrap();
    let index = std::fs::read_to_string(
        outcome
            .root
            .join("process")
            .join("llm_calls")
            .join("INDEX.tsv"),
    )
    .unwrap();
    assert!(index.contains("board_dispatch/task-s1"), "{index}");
    assert!(
        !index.contains("board-planner"),
        "master 轮次不得收录: {index}"
    );
    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    assert!(
        readme.contains("master 侧轮次不在本档案"),
        "readme: {readme}"
    );
    assert!(
        readme.contains("master 轮次（整项目导出收录）：1 个"),
        "readme: {readme}"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

// ---------- home 源（批次 4：dossier 归家 + process 锚换锚 + 单树归一）----------

/// home 源整项目导出全链：llm 源 = home/llm/ 全量轮次（平面 request_logs
/// 不收——防新旧锚混收）、master/评审轮次照收、web 短路跳过；spill 源 =
/// home/spill/（平面不收）；sessions meta 恒平面位；manifest 四面
/// （dossier_exports 记录 / reconciled_at 盖章 / worker_dispatch 引用 /
/// project_directory 主引用）。
#[test]
fn test_home_sourced_project_export_unified_and_manifest() {
    let (store, dir) = temp_store("homeproc");
    let ws = temp_dir("homeprocws");
    let archive = temp_dir("homeprocarch");
    let home = temp_dir("homeprochome");
    let project = store
        .create_project(
            "归家项目",
            "",
            None,
            "",
            "",
            Some(archive.to_str().unwrap()),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let issue = store
        .create_issue(NewIssue {
            project_id: Some(project.id),
            ..new_issue("归家单")
        })
        .unwrap();
    store
        .insert_dispatch("task-h1", issue.id, "node-w", &admin())
        .unwrap();
    // 执行档案落地（防「执行档案未落地」缺口注记，保持干净导出语义）。
    let exec = archive
        .join("records")
        .join(&issue.number)
        .join("execution")
        .join("20260101_000000");
    std::fs::create_dir_all(&exec).unwrap();
    std::fs::write(exec.join("00.request.md"), b"worker raw").unwrap();

    // home 初稿 manifest（项目元数据 + A 类声明；目录绑定供主引用对账）。
    crate::home_manifest::init_home_manifest(
        &home,
        crate::home_manifest::HomeProjectMeta {
            pid: project.id,
            name: project.name.clone(),
            project_type: project.project_type.clone(),
            directory: Some(archive.to_string_lossy().to_string()),
            created_at: project.created_at,
            created_by_session: Some("ws-caller".into()),
        },
    )
    .unwrap();

    // home/llm/ 轮次（批次 2 物理收拢位）：派发 + master 评审 + web
    // （防御性短路断言）；平面旧锚同 chat 轮次必须在场且不收。
    let mk = |root: &std::path::Path, name: &str, chat: &str| {
        let d = root.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("00.request.md"),
            format!("# Request\n\n**Chat ID**: {chat}\n\nbody"),
        )
        .unwrap();
    };
    let hl = home.join("llm");
    mk(&hl, "20260101_000001_a", "board_dispatch/task-h1");
    mk(&hl, "20260101_000002_b", "subagent:board-review:u-1");
    mk(&hl, "20260101_000003_c", "web:42");
    mk(
        &ws.join("logs").join("request_logs"),
        "20260101_000009_z",
        "board_dispatch/task-h1",
    );

    // sessions meta 恒平面位（v3 锚纪律）+ spill home 源 / 平面双份。
    let sl = ws.join("logs").join("session_logs");
    std::fs::create_dir_all(&sl).unwrap();
    let safe_dispatch = nemesis_utils::sanitize::sanitize_path_segment("board_dispatch/task-h1");
    let safe_master = nemesis_utils::sanitize::sanitize_path_segment("subagent:board-review:u-1");
    std::fs::write(sl.join(format!("{safe_dispatch}.meta.json")), b"{}").unwrap();
    std::fs::write(sl.join(format!("{safe_master}.meta.json")), b"{}").unwrap();
    let spill = home.join("spill").join(&safe_dispatch);
    std::fs::create_dir_all(&spill).unwrap();
    std::fs::write(spill.join("1_x.txt"), b"home-spill").unwrap();
    let flat_spill = ws.join("logs").join("spill").join(&safe_dispatch);
    std::fs::create_dir_all(&flat_spill).unwrap();
    std::fs::write(flat_spill.join("9_flat.txt"), b"flat-spill").unwrap();

    // 归家默认落点（生产调用点同款 home/dossiers）。
    let out_root = home.join("dossiers");
    let outcome =
        export_project(&store, project.id, &ws, &out_root, &NO_USAGE, Some(&home)).unwrap();
    assert!(
        outcome.root.starts_with(&out_root),
        "导出必须落 home/dossiers/（归家默认落点）: {}",
        outcome.root.display()
    );
    assert!(
        outcome.notes.is_empty(),
        "干净导出缺口注记必须为空: {:?}",
        outcome.notes
    );

    let process = outcome.root.join("process");
    // INDEX：派发 + master 收录；web 短路；平面旧锚轮次不收（防混收）。
    let index = std::fs::read_to_string(process.join("llm_calls").join("INDEX.tsv")).unwrap();
    let rows: Vec<&str> = index.lines().collect();
    assert_eq!(rows.len(), 3, "表头+2 行收录（派发+master）: {index}");
    assert!(
        index.contains("board_dispatch/task-h1\t派发执行\tNB-"),
        "{index}"
    );
    assert!(
        index.contains("subagent:board-review:u-1\t评审\t"),
        "{index}"
    );
    assert!(!index.contains("web:42"), "dashboard 对话必须短路: {index}");
    assert!(
        !process.join("llm_calls").join("20260101_000009_z").exists(),
        "平面旧锚轮次不得混收（home 在场）"
    );
    // spill：home 源收录、平面不收。
    assert!(
        process
            .join("spill")
            .join(&safe_dispatch)
            .join("1_x.txt")
            .is_file()
    );
    assert!(
        !process
            .join("spill")
            .join(&safe_dispatch)
            .join("9_flat.txt")
            .exists(),
        "平面 spill 不得混收（home 在场）"
    );
    // sessions meta 恒平面位照常匹配。
    assert!(
        process
            .join("sessions")
            .join(format!("{safe_master}.meta.json"))
            .is_file()
    );

    // README 归家口径 bullet。
    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    assert!(readme.contains("单树/整项目同口径收录"), "readme: {readme}");

    // manifest 四面：导出记录 / 对账盖章 / dispatch 引用 / 目录主引用。
    let m = crate::home_manifest::read_home_manifest(&home)
        .unwrap()
        .expect("manifest 必须在场");
    assert_eq!(m.dossier_exports.len(), 1, "同 root 去重单行");
    assert_eq!(m.dossier_exports[0].scope, "whole_project");
    assert!(m.dossier_exports[0].root.contains("dossiers"));
    assert!(m.reconciled_at.is_some(), "对账必须盖章");
    assert!(
        m.references
            .iter()
            .any(|r| r.kind == "worker_dispatch" && r.key == "task-h1"),
        "dispatch 实态引用必须入账: {:?}",
        m.references
    );
    assert!(
        m.references.iter().any(|r| r.kind == "project_directory"),
        "目录主引用必须入账"
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&archive);
    let _ = std::fs::remove_dir_all(&home);
}

/// 单树归一（home 源）：DispatchAnchored 也收 master/评审轮次（物理归因
/// 精确，旧口径「跳过并指路整项目」退役）；无项目单 → manifest 块整体
/// 跳过（home Some 但 project_id None），无注记无写账。
#[test]
fn test_home_sourced_issue_tree_unified_master_included() {
    let (store, dir) = temp_store("homesingle");
    let ws = temp_dir("homesinglews");
    let home = temp_dir("homesinglehome");
    let issue = store.create_issue(new_issue("归家单树")).unwrap();
    store
        .insert_dispatch("task-h2", issue.id, "node-w", &admin())
        .unwrap();
    crate::home_manifest::init_home_manifest(
        &home,
        crate::home_manifest::HomeProjectMeta {
            pid: 0,
            name: "孤立home".into(),
            project_type: crate::PROJECT_TYPE_PROJECT_DEV.into(),
            directory: None,
            created_at: 0,
            created_by_session: None,
        },
    )
    .unwrap();
    let mk = |name: &str, chat: &str| {
        let d = home.join("llm").join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("00.request.md"),
            format!("# Request\n\n**Chat ID**: {chat}\n\nbody"),
        )
        .unwrap();
    };
    mk("20260101_000001_a", "board_dispatch/task-h2");
    mk("20260101_000002_b", "subagent:board-planner:u-9");

    let outcome = export_issue_tree(
        &store,
        &issue.number,
        &ws,
        &ws.join("out"),
        &NO_USAGE,
        Some(&home),
    )
    .unwrap();
    let index = std::fs::read_to_string(
        outcome
            .root
            .join("process")
            .join("llm_calls")
            .join("INDEX.tsv"),
    )
    .unwrap();
    assert!(index.contains("board_dispatch/task-h2"), "{index}");
    assert!(
        index.contains("board-planner"),
        "home 源单树必须收 master 轮（单树归一）: {index}"
    );
    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    assert!(readme.contains("单树/整项目同口径收录"), "readme: {readme}");
    assert!(
        !readme.contains("master 侧轮次不在本档案"),
        "旧口径指路文案必须退役: {readme}"
    );
    assert!(
        !outcome.notes.iter().any(|n| n.contains("manifest")),
        "无项目单 → manifest 块整体跳过（不得报缺席）: {:?}",
        outcome.notes
    );
    // manifest 未被写（无项目身份不记账）。
    let m = crate::home_manifest::read_home_manifest(&home)
        .unwrap()
        .unwrap();
    assert!(m.dossier_exports.is_empty());
    assert!(m.reconciled_at.is_none());

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&home);
}

/// home 在场但 home/llm/ 缺席 → 零匹配 + 绝不回落平面旧锚（项目链轮次
/// 尚未产生是合法初态，诚实注记非缺口）；manifest 照常记账（导出与
/// process 收录互相独立）。
#[test]
fn test_home_sourced_llm_missing_zero_match_no_flat_fallback() {
    let (store, dir) = temp_store("homemiss");
    let ws = temp_dir("homemisws");
    let home = temp_dir("homemisshome");
    let project = store
        .create_project(
            "缺席项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let issue = store
        .create_issue(NewIssue {
            project_id: Some(project.id),
            ..new_issue("缺席单")
        })
        .unwrap();
    store
        .insert_dispatch("task-h3", issue.id, "node-w", &admin())
        .unwrap();
    crate::home_manifest::init_home_manifest(
        &home,
        crate::home_manifest::HomeProjectMeta {
            pid: project.id,
            name: project.name.clone(),
            project_type: project.project_type.clone(),
            directory: None,
            created_at: project.created_at,
            created_by_session: None,
        },
    )
    .unwrap();
    // 平面旧锚在场（诱惑回落）——home 在场时必须无视。
    let flat = ws
        .join("logs")
        .join("request_logs")
        .join("20260101_000001_a");
    std::fs::create_dir_all(&flat).unwrap();
    std::fs::write(
        flat.join("00.request.md"),
        "# Request\n\n**Chat ID**: board_dispatch/task-h3\n\nbody",
    )
    .unwrap();

    let outcome = export_project(
        &store,
        project.id,
        &ws,
        &home.join("dossiers"),
        &NO_USAGE,
        Some(&home),
    )
    .unwrap();
    // llm 源缺席 → llm_calls/ 不产出（无 INDEX.tsv——诚实缺席非空产物），
    // 平面旧锚轮次自然也不得混收。
    assert!(
        !outcome.root.join("process").join("llm_calls").exists(),
        "源缺席不产生 INDEX 产物（诚实缺席），平面轮次不得混收"
    );
    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    assert!(
        readme.contains("源 home/llm/ 缺席"),
        "诚实注记非缺口: {readme}"
    );
    assert!(
        !outcome
            .notes
            .iter()
            .any(|n| n.contains("llm_calls") || n.contains("过程材料")),
        "零匹配是收录情况不是缺口注记: {:?}",
        outcome.notes
    );
    // manifest 照常记账（导出记录与 process 收录独立）。
    let m = crate::home_manifest::read_home_manifest(&home)
        .unwrap()
        .unwrap();
    assert_eq!(m.dossier_exports.len(), 1);
    assert!(m.reconciled_at.is_some());

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&home);
}

// BUG-20261202-028①：llm 源目录在场但零匹配（全部 Skip）时 INDEX.tsv
// 必须照常落盘（恒写承诺）——修复前裸 fs::write 父目录缺席恒失败，
// README 宣称「INDEX.tsv 为归属索引」而盘上无产物 + notes 假缺口。
#[test]
fn test_dossier_index_tsv_written_on_zero_matches() {
    let (store, dir) = temp_store("idxzeromatch");
    let ws = temp_dir("idxzerows");
    let project = store
        .create_project(
            "零匹配项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let _issue = store
        .create_issue(NewIssue {
            project_id: Some(project.id),
            ..new_issue("零匹配单")
        })
        .unwrap();
    // 源目录在场，但全部轮次都是 dashboard 对话（web: 短路 Skip）→ 零匹配。
    let rl = ws.join("logs").join("request_logs");
    for (name, chat) in [
        ("20260101_000001_a", "web:41"),
        ("20260101_000002_b", "web:42"),
    ] {
        let d = rl.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("00.request.md"),
            format!("# Request\n\n**Chat ID**: {chat}\n\nbody"),
        )
        .unwrap();
    }

    let outcome =
        export_project(&store, project.id, &ws, &ws.join("out"), &NO_USAGE, None).unwrap();

    // INDEX.tsv 存在且只有表头（零匹配 = 空表非无产物）。
    let index_path = outcome
        .root
        .join("process")
        .join("llm_calls")
        .join("INDEX.tsv");
    let index =
        std::fs::read_to_string(&index_path).expect("零匹配时 INDEX.tsv 必须照常落盘（恒写承诺）");
    let rows: Vec<&str> = index.lines().collect();
    assert_eq!(
        rows,
        vec!["dir\tchat_id\tstage\tissue"],
        "空表=只有表头: {index}"
    );
    // 零匹配是收录情况不是缺口注记——notes 不得出现写盘失败。
    assert!(
        !outcome
            .notes
            .iter()
            .any(|n| n.contains("INDEX.tsv") || n.contains("过程材料")),
        "零匹配不得产生缺口注记: {:?}",
        outcome.notes
    );

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

// BUG-20261202-028②：INDEX.tsv 字段消毒——chat_id（报文头部原样 value，
// 外部通道轮次部分外部可控）含 tab/CR 时必须字面转义，不得错位移列/断行
// （usage.csv CSV 注入前科 BUG-20261024-06 的 TSV 同族）。
#[test]
fn test_dossier_index_tsv_field_sanitization() {
    let (store, dir) = temp_store("idxsanitize");
    let ws = temp_dir("idxsanws");
    let project = store
        .create_project(
            "消毒项目",
            "",
            None,
            "",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
    let _issue = store
        .create_issue(NewIssue {
            project_id: Some(project.id),
            ..new_issue("消毒单")
        })
        .unwrap();
    let rl = ws.join("logs").join("request_logs");
    // master 前缀命中（ProjectWide 收录）+ 结构破坏字符：tab（错位移列）
    // 与 CR 中部（lines() 只在 \n 处分割，行内裸 CR 原样保留）。
    for (name, chat) in [
        ("20260101_000001_a", "subagent:board-review:u1\tTABX"),
        ("20260101_000002_b", "subagent:board-review:u2\rCRX"),
    ] {
        let d = rl.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(
            d.join("00.request.md"),
            format!("# Request\n\n**Chat ID**: {chat}\n\nbody"),
        )
        .unwrap();
    }

    let outcome =
        export_project(&store, project.id, &ws, &ws.join("out"), &NO_USAGE, None).unwrap();

    let index = std::fs::read_to_string(
        outcome
            .root
            .join("process")
            .join("llm_calls")
            .join("INDEX.tsv"),
    )
    .unwrap();
    let rows: Vec<&str> = index.lines().collect();
    // 行结构完好：表头 + 2 行收录（tab/CR 转义后不再破列/破行）。
    assert_eq!(rows.len(), 3, "转义后行结构完好: {index:?}");
    for row in &rows[1..] {
        assert_eq!(
            row.matches('\t').count(),
            3,
            "每行恰 3 个分隔 tab（4 列）: {row:?}"
        );
    }
    // 字面转义形态在位（信息保留可人工回读）。
    assert!(index.contains("subagent:board-review:u1\\tTABX"), "{index}");
    assert!(index.contains("subagent:board-review:u2\\rCRX"), "{index}");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

/// BUG-20261204-043：export_core 数据收集吞读错误——旧 `if let Ok` 把
/// 解码失败的单子记录静默丢出 audit jsonl 且 notes 干净（部分导出伪装
/// 完整导出，审计面不可信）。毒行 = 裸 SQL 塞非数值 TEXT 进 INTEGER 列
/// （row_to_* 解码 i64 失败 → list_* 返回 Err）。
#[test]
fn test_read_failure_annotated_not_silently_dropped() {
    let (store, dir) = temp_store("readfail");
    let ws = temp_dir("readfailws");
    let issue = store.create_issue(new_issue("读失败单")).unwrap();
    store
        .add_activity(issue.id, &admin(), "status_changed", Some("todo→done"))
        .unwrap();
    store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: admin(),
            content: "正经评论".into(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .unwrap();

    // 毒行注入（绕过类型 API）：created_at = 非数值 TEXT。
    let raw = rusqlite::Connection::open(dir.join("board.db")).unwrap();
    raw.execute(
        "INSERT INTO comment (issue_id, author_type, author_id, content, ctype, created_at)
         VALUES (?1, 'user', 'poison', '毒评论', 'comment', 'oops')",
        rusqlite::params![issue.id],
    )
    .unwrap();
    raw.execute(
        "INSERT INTO activity_log (issue_id, actor_type, actor_id, action, details, created_at)
         VALUES (?1, 'user', 'poison', 'poisoned', NULL, 'oops')",
        rusqlite::params![issue.id],
    )
    .unwrap();
    drop(raw);

    // 读失败注记不炸导出（主体面纪律：缺口诚实可见，档案其余部分照常）。
    let outcome = export_issue_tree(&store, &issue.number, &ws, &ws.join("out"), &NO_USAGE, None)
        .expect("读失败必须注记而非静默丢失");
    assert!(
        outcome
            .notes
            .iter()
            .any(|n| n.contains("活动记录失败") && n.contains(&issue.number)),
        "notes: {:?}",
        outcome.notes
    );
    assert!(
        outcome
            .notes
            .iter()
            .any(|n| n.contains("评论记录失败") && n.contains(&issue.number)),
        "notes: {:?}",
        outcome.notes
    );
    // 未注入毒的面（派发）不得产生注记。
    assert!(
        !outcome.notes.iter().any(|n| n.contains("派发记录失败")),
        "notes: {:?}",
        outcome.notes
    );
    // 注记进 README（自包含档案诚实可见）。
    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    assert!(readme.contains("活动记录失败"), "readme: {readme}");
    assert!(readme.contains("评论记录失败"), "readme: {readme}");
    // 其余导出面照常落盘。
    assert!(outcome.root.join("timeline.md").is_file());
    assert!(outcome.root.join("usage.csv").is_file());

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

/// BUG-20261204-043：collect_descendants 吞 list_children 读错误——
/// 后代单被静默截断出档案树（issue_numbers 缺员且 notes 干净）。
/// 毒行 = 后代单 issue 行 created_at 非数值 TEXT（row_to_issue 解码失败）。
#[test]
fn test_descendant_read_failure_annotated_tree_not_silently_truncated() {
    let (store, dir) = temp_store("treefail");
    let ws = temp_dir("treefailws");
    let p = store.create_issue(new_issue("父")).unwrap();
    let c = store
        .create_issue(NewIssue {
            parent_issue_id: Some(p.id),
            ..new_issue("子")
        })
        .unwrap();
    // 毒后代行：created_at = 非数值 TEXT。
    let raw = rusqlite::Connection::open(dir.join("board.db")).unwrap();
    raw.execute(
        "UPDATE issue SET created_at = 'oops' WHERE id = ?1",
        rusqlite::params![c.id],
    )
    .unwrap();
    drop(raw);

    let outcome = export_issue_tree(&store, &p.number, &ws, &ws.join("out"), &NO_USAGE, None)
        .expect("子树遍历失败必须注记而非静默截断");
    assert!(
        !outcome.issue_numbers.contains(&c.number),
        "解码失败的后代不得硬塞进树: {:?}",
        outcome.issue_numbers
    );
    assert!(
        outcome.notes.iter().any(|n| n.contains("子树遍历中断")),
        "notes: {:?}",
        outcome.notes
    );
    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    assert!(readme.contains("子树遍历中断"), "readme: {readme}");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn test_write_jsonl_issues_ordered_numerically_not_lexicographic() {
    // BUG-20261205-011 回归锁：audit jsonl 的 issue 排序此前按字典序
    //（"NB-10" < "NB-2"），与 crate 数值序单一真相源
    //（models::issue_number_sort_key，BUG-20261116-042）相悖。
    let dir = temp_dir("jsonl-order");
    let path = dir.join("comments.jsonl");
    let rows: Vec<(String, i64)> = (1..=12).map(|n| (format!("NB-{n}"), n)).collect();
    write_jsonl(
        &path,
        &rows,
        |(n, v)| serde_json::json!({ "issue": n, "v": v }),
    )
    .expect("write_jsonl");
    let body = std::fs::read_to_string(&path).unwrap();
    let seq: Vec<usize> = body
        .lines()
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            v["v"].as_u64().unwrap() as usize
        })
        .collect();
    let expected: Vec<usize> = (1..=12).collect();
    assert_eq!(
        seq, expected,
        "NB-2 必须排在 NB-10 前（数值序，非字典序）: {seq:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn readme_task_tree_title_newline_sanitized() {
    // BUG-20261209-036：标题可含换行（create_issue 只查 trim 非空），
    // README 任务树表必须把 `\n`/`\r` 折叠为空格——旧实现只转义 `|`，
    // 标题带换行会把表格行拆成多行破表。
    let (store, dir) = temp_store("readmenl");
    let ws = temp_dir("wsnl");
    let parent = store
        .create_issue(new_issue("导出行一\n导出行二"))
        .expect("create");
    let child = store
        .create_issue(NewIssue {
            parent_issue_id: Some(parent.id),
            ..new_issue("带|竖线\r\n回车")
        })
        .expect("create child");
    let out_root = ws.join("logs").join("dossiers");
    let outcome =
        export_issue_tree(&store, &parent.number, &ws, &out_root, &NO_USAGE, None).expect("export");
    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    let rows: Vec<&str> = readme
        .lines()
        .filter(|l| l.starts_with(&format!("| {} ", parent.number)))
        .collect();
    assert_eq!(rows.len(), 1, "父单标题换行不得拆行：{readme}");
    assert!(rows[0].contains("导出行一 导出行二"), "{rows:?}");
    let child_rows: Vec<&str> = readme
        .lines()
        .filter(|l| l.starts_with(&format!("| {} ", child.number)))
        .collect();
    assert_eq!(child_rows.len(), 1, "子单标题 CRLF 不得拆行：{readme}");
    assert!(child_rows[0].contains(r"带\|竖线  回车"), "{child_rows:?}");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

// ---------------------------------------------------------------------------
// BUG-20261210-003 回归锁：BUG-20261209-036 只消毒了任务树标题列，漏了相邻
// 指派列——assignee（worker/节点名，CLI --assignee 与 peers.toml 均用户可控，
// R76 已证无字符集校验）带 `|` 破列、带换行拆行；timeline.md 标题行与
// README 项目名 bullet 对同类输入同险。三处统一走 md_table_cell。
// ---------------------------------------------------------------------------
#[test]
fn readme_assignee_cell_and_timeline_heading_sanitized() {
    let (store, dir) = temp_store("assigneeesc");
    let ws = temp_dir("wsesc");
    let issue = store
        .create_issue(NewIssue {
            title: "标题一\n标题二".into(),
            assignee: Some(crate::assignment::AssignmentType::Worker),
            assignee_id: Some("pipe|injector\r\nline2".into()),
            ..new_issue("占位")
        })
        .expect("create");
    let out_root = ws.join("logs").join("dossiers");
    let outcome =
        export_issue_tree(&store, &issue.number, &ws, &out_root, &NO_USAGE, None).expect("export");

    // README 任务树：指派列转义 `|` + 折叠换行，行数恒 1
    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    let rows: Vec<&str> = readme
        .lines()
        .filter(|l| l.starts_with(&format!("| {} ", issue.number)))
        .collect();
    assert_eq!(rows.len(), 1, "指派列换行不得拆行：{readme}");
    assert!(
        rows[0].contains(r"worker/pipe\|injector  line2"),
        "指派列必须转义 | 并折叠换行: {rows:?}"
    );

    // timeline.md：标题行折叠为单行
    let timeline = std::fs::read_to_string(outcome.root.join("timeline.md")).unwrap();
    let headings: Vec<&str> = timeline
        .lines()
        .filter(|l| l.starts_with(&format!("## {} ", issue.number)))
        .collect();
    assert_eq!(headings.len(), 1, "timeline 标题行换行不得拆行：{timeline}");
    assert!(headings[0].contains("标题一 标题二"), "{headings:?}");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn readme_project_bullet_name_sanitized() {
    let (store, dir) = temp_store("projesc");
    let ws = temp_dir("wsproj");
    let project = store
        .create_project(
            "项目名一\n项目名二",
            "",
            None,
            "x",
            "",
            None,
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("project");
    let _issue = store
        .create_issue(NewIssue {
            project_id: Some(project.id),
            ..new_issue("普通标题")
        })
        .expect("issue");
    let outcome =
        export_project(&store, project.id, &ws, &ws.join("out"), &NO_USAGE, None).expect("export");
    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    let bullets: Vec<&str> = readme
        .lines()
        .filter(|l| l.starts_with("- 项目名"))
        .collect();
    assert_eq!(bullets.len(), 1, "项目名换行不得拆行：{readme}");
    assert!(bullets[0].contains("项目名一 项目名二"), "{bullets:?}");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

// ---------------------------------------------------------------------------
// BUG-20261210-008 回归锁：003 消毒了 README 指派列/timeline 标题行/项目名，
// 漏了 timeline.md 正文 dispatch 行——summary 内嵌 worker 名（announce/
// peers 无字符集校验，R76 同源），换行 worker 名把 dispatch 正文行拆成
// 独立行（markdown 结构污染）。render_timeline_line 全臂统一 md_table_cell。
// ---------------------------------------------------------------------------
#[test]
fn timeline_dispatch_line_worker_name_newline_sanitized() {
    let (store, dir) = temp_store("tlworkeres");
    let ws = temp_dir("wstlworker");
    let issue = store.create_issue(new_issue("普通任务")).expect("create");
    store
        .insert_dispatch(
            "task-tl-1",
            issue.id,
            "Node\r\nB|injector",
            &Actor::admin("tester"),
        )
        .expect("dispatch");
    let out_root = ws.join("logs").join("dossiers");
    let outcome =
        export_issue_tree(&store, &issue.number, &ws, &out_root, &NO_USAGE, None).expect("export");

    let timeline = std::fs::read_to_string(outcome.root.join("timeline.md")).unwrap();
    let rows: Vec<&str> = timeline.lines().filter(|l| l.contains("📤")).collect();
    assert_eq!(rows.len(), 1, "dispatch 行换行不得拆行：{timeline}");
    assert!(
        rows[0].contains(r"Node  B\|injector"),
        "dispatch 行 worker 名必须折叠换行并转义 |：{rows:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn timeline_comment_and_activity_lines_sanitized() {
    // 评论行 actor/summary 与 activity 机械行同纪律（author id 用户可控、
    // details JSON 串经 `|` 同族转义）——非换行判别臂，钉消毒纪律不漂移。
    let (store, dir) = temp_store("tlcomment");
    let ws = temp_dir("wstlcomment");
    let issue = store.create_issue(new_issue("普通任务")).expect("create");
    store
        .add_comment(NewComment {
            issue_id: issue.id,
            author: Actor::admin("tricky\r\nauthor"),
            content: "评论首行\n第二行".to_string(),
            parent_id: None,
            ctype: CommentType::Comment,
        })
        .expect("comment");
    let out_root = ws.join("logs").join("dossiers");
    let outcome =
        export_issue_tree(&store, &issue.number, &ws, &out_root, &NO_USAGE, None).expect("export");

    let timeline = std::fs::read_to_string(outcome.root.join("timeline.md")).unwrap();
    let rows: Vec<&str> = timeline.lines().filter(|l| l.contains("💬")).collect();
    assert_eq!(rows.len(), 1, "评论行换行不得拆行：{timeline}");
    assert!(
        rows[0].contains("tricky  author"),
        "评论行 author 必须折叠换行：{rows:?}"
    );
    assert!(
        rows[0].contains("评论首行") && !rows[0].contains("第二行"),
        "评论 summary 首行截断语义保持：{rows:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

/// BUG-20261230-025 回归锁：README 缺口注记渲染汇点消毒。注记文案内嵌
/// 派发 worker 名（用户自设节点名，announce/peers 无字符集校验——008
/// timeline 行同源威胁），003/008 只钉了任务树表/timeline/指派列，缺口
/// 注记列表行漏网——换行 worker 名把 `- ⚠` 条目拆成独立行。
#[test]
fn readme_gap_note_worker_name_newline_sanitized() {
    let (store, dir) = temp_store("gapnote");
    let ws = temp_dir("wsgapnote");
    let issue = store.create_issue(new_issue("普通任务")).expect("create");
    store
        .insert_dispatch(
            "task-gap-1",
            issue.id,
            "Node\r\nB|injector",
            &Actor::admin("tester"),
        )
        .expect("dispatch");
    let out_root = ws.join("logs").join("dossiers");
    let outcome =
        export_issue_tree(&store, &issue.number, &ws, &out_root, &NO_USAGE, None).expect("export");

    let readme = std::fs::read_to_string(outcome.root.join("README.md")).unwrap();
    let rows: Vec<&str> = readme
        .lines()
        .filter(|l| l.contains("执行档案未落地"))
        .collect();
    assert_eq!(rows.len(), 1, "缺口注记换行不得拆行：{readme}");
    assert!(
        rows[0].starts_with("- ⚠ ") && rows[0].contains(r"Node  B\|injector"),
        "缺口注记 worker 名必须折叠换行并转义 |：{rows:?}"
    );
    assert!(
        !readme
            .lines()
            .any(|l| l.contains("injector") && !l.starts_with("- ⚠ ")),
        "worker 名换行后的尾巴不得成为独立行：{readme}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}

/// BUG-20261230-025 回归锁：README 过程材料收录情况行渲染汇点折行。收录
/// 行由收集器以静态字面量 + 计数 + 本机路径 display 组装（Unix 目录名可含
/// 换行，Windows 建不出这种目录故直测渲染函数）——一个子源恒占一行。
#[test]
fn readme_process_bullets_fold_newlines() {
    let (store, dir) = temp_store("procbullet");
    let readme = render_readme(
        &store,
        &[],
        "NB-1",
        &[],
        &[],
        false,
        &["`process/spill/` — 源 /ws/a\n无匹配会话目录".to_string()],
    );
    let rows: Vec<&str> = readme
        .lines()
        .filter(|l| l.contains("process/spill"))
        .collect();
    assert_eq!(rows.len(), 1, "过程材料行换行不得拆行：{readme}");
    assert!(
        rows[0].contains("/ws/a 无匹配会话目录"),
        "过程材料行须折行：{rows:?}"
    );
    assert!(
        !readme
            .lines()
            .any(|l| l.contains("无匹配会话目录") && !l.starts_with("- ")),
        "换行后的尾巴不得成为独立行：{readme}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// BUG-20261222-006：档案 timeline.jsonl 撕裂尾不静默吞掉整段时间线（修复前
// read_to_string 整文件失败 → `let Ok(body) else` 跳过 → 档案时间线节消失）。
#[test]
fn torn_timeline_line_does_not_silently_drop_archive_events() {
    let (store, dir) = temp_store("torntl");
    let ws = temp_dir("ws");
    let archive = temp_dir("archive");
    let project = store
        .create_project(
            "撕裂",
            "d",
            None,
            "🚀",
            "验收",
            Some(archive.to_str().unwrap()),
            None,
            crate::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("project");
    let a = store
        .create_issue(NewIssue {
            project_id: Some(project.id),
            ..new_issue("任务A")
        })
        .expect("a");

    // 档案 timeline：一行好事件 + 无换行撕裂多字节尾。
    let mut bytes: Vec<u8> = format!(
        "{{\"issue\":\"{}\",\"ts\":\"2026-09-29T10:00:00+08:00\",\"kind\":\"dispatch\",\"summary\":\"派出\"}}\n",
        a.number
    )
    .into_bytes();
    bytes.extend_from_slice(b"{\"issue\":\"\xE5");
    std::fs::write(archive.join("timeline.jsonl"), &bytes).unwrap();

    let outcome =
        export_project(&store, project.id, &ws, &ws.join("out"), &NO_USAGE, None).expect("export");
    let md = std::fs::read_to_string(outcome.root.join("timeline.md")).unwrap();
    assert!(
        md.contains("派出"),
        "撕裂尾只损失自身：完好事件仍进档案时间线（修复前整段消失）"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&archive);
}

/// BUG-20261230-004 回归锁：同秒目录名碰撞必须避让后缀，绝不复用已存在
/// 目录（export 只写不清，复用会混入外来残留破坏自包含快照契约）。
/// BUG-20261230-008 认领语义：返回路径必须已建成目录。
#[test]
fn test_claim_free_dir_collision_suffix() {
    let out_root = temp_dir("collide-fn");
    std::fs::create_dir_all(out_root.join("NB-1_20260101_000000")).unwrap();
    std::fs::create_dir_all(out_root.join("NB-1_20260101_000000_2")).unwrap();
    std::fs::create_dir_all(out_root.join("NB-1_20260101_000000_3")).unwrap();
    let got = claim_free_dir(&out_root, "NB-1_20260101_000000").expect("claim");
    assert_eq!(got, out_root.join("NB-1_20260101_000000_4"));
    assert!(got.is_dir(), "认领语义：返回路径必须已建成目录");
    // 空闲根 → base 本身（无后缀）。
    let free = claim_free_dir(&out_root, "NB-1_20991231_235959").expect("claim free");
    assert_eq!(free, out_root.join("NB-1_20991231_235959"));
    let _ = std::fs::remove_dir_all(&out_root);
}

/// BUG-20261230-008 并发认领锁：N 线程同根同 base 屏障同步同时认领 →
/// 必须各得互异目录（mkdir 原子性保证；旧 exists+create 两步形态下线程
/// 集体穿过窗口会落同一目录）。
#[test]
fn test_claim_free_dir_concurrent_distinct() {
    let out_root = temp_dir("claim-race");
    let base = "NB-1_20260101_000000";
    const N: usize = 8;
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(N));
    let mut handles = Vec::new();
    for _ in 0..N {
        let barrier = barrier.clone();
        let root = out_root.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            claim_free_dir(&root, base).expect("claim")
        }));
    }
    let mut got = Vec::new();
    for h in handles {
        got.push(h.join().expect("join"));
    }
    got.sort();
    got.dedup();
    assert_eq!(got.len(), N, "并发认领必须互异: roots={got:?}");
    let _ = std::fs::remove_dir_all(&out_root);
}

/// BUG-20261230-004 端到端锁：已存在目录（含外来 marker）在场时重复导出
/// 落全新目录、marker 留在原目录不被写进新产物。
#[test]
fn test_reexport_never_reuses_existing_dir() {
    let (store, dir) = temp_store("reexport");
    let ws = temp_dir("reexport-ws");
    let issue = store.create_issue(new_issue("重导任务")).expect("create");
    let out_root = ws.join("logs").join("dossiers");
    let first = export_issue_tree(&store, &issue.number, &ws, &out_root, &NO_USAGE, None)
        .expect("first export");
    // 模拟上一租户残留（同秒碰撞/预占目录的最坏产物）。
    let marker = first.root.join("STALE_MARKER.txt");
    std::fs::write(&marker, b"stale").unwrap();

    let second = export_issue_tree(&store, &issue.number, &ws, &out_root, &NO_USAGE, None)
        .expect("second export");
    assert_ne!(
        second.root, first.root,
        "重复导出不得复用已存在目录（同秒必撞，跨秒不同名天然成立）"
    );
    assert!(
        !second.root.join("STALE_MARKER.txt").exists(),
        "外来残留不得混入新导出产物"
    );
    assert!(marker.exists(), "原目录内容不得被第二次导出触碰");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&ws);
}
