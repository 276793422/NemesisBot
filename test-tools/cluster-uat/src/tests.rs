//! u_require_no_dispatches 回归测试（BUG-20261129-053）：
//! 零派发负断言在 board.db 打不开 / 查询失败时必须 fail-closed 显式报错，
//! 绝不静默当「零派发」通过（旧 u_dispatch_count unwrap_or(0) 的假绿窗口）。

use nemesis_board::{Actor, BoardStore, NewIssue};

use crate::u_require_no_dispatches;

/// 独立临时目录（pid + 测试名后缀，多测试并行互不串扰）。
fn temp_db(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("cluster-uat-nd-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir); // 残留清理（上次运行遗留）
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir.join("board.db")
}

/// 干净库 + 无派发 issue → Ok（真零派发才放行）。
#[test]
fn no_dispatches_ok_when_verified_zero() {
    let db = temp_db("ok");
    let store = BoardStore::open(&db, "NB").expect("open store");
    let issue = store
        .create_issue(NewIssue {
            title: "零派发验证".into(),
            ..Default::default()
        })
        .expect("create issue");
    assert!(u_require_no_dispatches(&db, issue.id).is_ok());
    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

/// 有派发行 → Err 带条数（负断言目标命中照常 fail）。
#[test]
fn no_dispatches_errs_when_rows_exist() {
    let db = temp_db("hit");
    let store = BoardStore::open(&db, "NB").expect("open store");
    let issue = store
        .create_issue(NewIssue {
            title: "派发行在场".into(),
            ..Default::default()
        })
        .expect("create issue");
    store
        .insert_dispatch(
            &format!("task-{}", issue.id),
            issue.id,
            "node-x",
            &Actor::admin("tester"),
        )
        .expect("insert dispatch");
    let err = u_require_no_dispatches(&db, issue.id).unwrap_err();
    assert!(err.contains("1 条派发记录"), "err={err}");
    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

/// board.db 硬性打不开（路径本身是已存在的目录，SQLite 无法把目录当库
/// 文件打开）→ Err 带打开失败原因。BUG-20261129-053 修复核心：旧
/// u_dispatch_count 在此处 unwrap_or(0) 静默通过 = 假绿。注：「父目录
/// 缺席」不是打不开场景——init_db 会 create_dir_all 自愈创建父目录链。
#[test]
fn no_dispatches_errs_when_db_unopenable() {
    let dir = std::env::temp_dir().join(format!("cluster-uat-nd-{}-dirdb", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("board.db")).expect("create dir-as-db");
    let err = u_require_no_dispatches(&dir.join("board.db"), 1).unwrap_err();
    assert!(err.contains("打开失败"), "err={err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 库文件损坏 → Err（open 的建表或首查失败都必须显式报错，fail-closed
/// 第二条腿；SQLite 打开惰性，损坏可能炸在任一环节——两臂都接受）。
#[test]
fn no_dispatches_errs_when_db_corrupt() {
    let db = temp_db("corrupt");
    std::fs::write(&db, b"not a sqlite database at all").expect("write junk");
    let err = u_require_no_dispatches(&db, 1).unwrap_err();
    assert!(
        err.contains("打开失败") || err.contains("查询失败"),
        "err={err}"
    );
    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}
