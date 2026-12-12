//! v3 批次 3回归：sessions.llm_logs 报文直读（`llm_logs_view`）。
//!
//! 断言面：轮清单（名称降序 + 杂务尾缀标记）/ 轮详情文件内容回传 /
//! 单文件 2MB 封顶截断 / 未绑定键诚实空清单 / `..` 穿越名诚实 not found
//! （SAN-05 消毒）。夹具 home 经 HomeGuard 重定向（sessions_l22_tests
//! 同款），树由 nemesis-agent 分配点 API（get_or_create_session_home）
//! 铸造——meta sidecar 与目录布局单一真相源，不手写夹具 meta。

use super::sessions::SessionsHandler;
use std::path::{Path, PathBuf};

struct HomeGuard {
    old: PathBuf,
    _lock: parking_lot::ReentrantMutexGuard<'static, ()>,
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        nemesis_path::default_path_manager().set_home_dir(self.old.clone());
    }
}

fn isolate(home: &Path) -> HomeGuard {
    let lock = crate::test_home::lock_home();
    let old = nemesis_path::default_path_manager().home_dir();
    nemesis_path::default_path_manager().set_home_dir(home.to_path_buf());
    HomeGuard { old, _lock: lock }
}

/// 铸一个绑定会话（分配点 API 单一真相源）并回传 (session_key, workspace)。
/// home = ws/agents/chat/{id}/home，workspace 从 home 四层 parent 推导。
fn seed_bound_session(tag: &str) -> (String, String) {
    let key = format!("test:llmlogs:{tag}:{}", uuid::Uuid::new_v4().simple());
    let home =
        nemesis_agent::session_home::get_or_create_session_home(&key).expect("新分配档键必须进树");
    let workspace = home
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .expect("home 层级 = ws/agents/{type}/{id}/home")
        .to_string_lossy()
        .to_string();
    (key, workspace)
}

fn write_round(home: &Path, name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = home.join("llm").join(name);
    std::fs::create_dir_all(&dir).expect("create round dir");
    for (fname, content) in files {
        std::fs::write(dir.join(fname), content).expect("write round file");
    }
    dir
}

#[test]
fn unbound_key_returns_empty_round_list() {
    let tmp = tempfile::TempDir::new().unwrap();
    let _g = isolate(tmp.path());
    let key = format!("test:llmlogs:unbound:{}", uuid::Uuid::new_v4().simple());
    let ws = tmp.path().join("workspace").to_string_lossy().to_string();
    let out = SessionsHandler::llm_logs_view(&ws, &key, None)
        .unwrap()
        .unwrap();
    assert_eq!(out["rounds"].as_array().map(Vec::len), Some(0));
}

#[test]
fn round_listing_desc_with_chore_tags() {
    let tmp = tempfile::TempDir::new().unwrap();
    let _g = isolate(tmp.path());
    let (key, ws) = seed_bound_session("list");
    let home = nemesis_agent::session_home::resolve_session_home(Path::new(&ws), &key)
        .expect("绑定会话可解析");
    write_round(
        &home,
        "2026-11-28_10-00-00.000001_aa",
        &[("00.request.md", "q1")],
    );
    write_round(
        &home,
        "2026-11-28_11-00-00.000002_bb_aux",
        &[("00.request.md", "q2")],
    );
    write_round(
        &home,
        "2026-11-28_12-00-00.000003_cc_subagent",
        &[("00.request.md", "q3")],
    );

    let out = SessionsHandler::llm_logs_view(&ws, &key, None)
        .unwrap()
        .unwrap();
    let rounds = out["rounds"].as_array().expect("rounds array");
    assert_eq!(rounds.len(), 3);
    // 名称降序（最新在前）。
    assert_eq!(rounds[0]["name"], "2026-11-28_12-00-00.000003_cc_subagent");
    assert_eq!(rounds[0]["is_subagent"], true);
    assert_eq!(rounds[0]["is_aux"], false);
    assert_eq!(rounds[1]["name"], "2026-11-28_11-00-00.000002_bb_aux");
    assert_eq!(rounds[1]["is_aux"], true);
    assert_eq!(rounds[2]["name"], "2026-11-28_10-00-00.000001_aa");
    assert_eq!(rounds[2]["is_aux"], false);
    assert_eq!(rounds[2]["files"].as_array().map(Vec::len), Some(1));
}

#[test]
fn round_detail_returns_file_contents_sorted() {
    let tmp = tempfile::TempDir::new().unwrap();
    let _g = isolate(tmp.path());
    let (key, ws) = seed_bound_session("detail");
    let home = nemesis_agent::session_home::resolve_session_home(Path::new(&ws), &key)
        .expect("绑定会话可解析");
    let round_name = "2026-11-28_09-00-00.000009_dd";
    write_round(
        &home,
        round_name,
        &[
            ("02.AI.Response.md", "answer text"),
            ("00.request.md", "user question"),
            ("01.AI.Request.md", "request md"),
        ],
    );

    let out = SessionsHandler::llm_logs_view(&ws, &key, Some(round_name))
        .unwrap()
        .unwrap();
    let files = out["files"].as_array().expect("files array");
    let names: Vec<&str> = files.iter().map(|f| f["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        vec!["00.request.md", "01.AI.Request.md", "02.AI.Response.md"]
    );
    assert_eq!(files[0]["content"], "user question");
    assert_eq!(files[0]["truncated"], false);
}

#[test]
fn oversized_file_is_truncated_not_dropped() {
    let tmp = tempfile::TempDir::new().unwrap();
    let _g = isolate(tmp.path());
    let (key, ws) = seed_bound_session("cap");
    let home = nemesis_agent::session_home::resolve_session_home(Path::new(&ws), &key)
        .expect("绑定会话可解析");
    let big = "x".repeat(3 * 1024 * 1024); // 3MB > 2MB 封顶
    write_round(
        &home,
        "2026-11-28_08-00-00.000008_ee",
        &[("01.AI.Request.raw.json", big.as_str())],
    );

    let out = SessionsHandler::llm_logs_view(&ws, &key, Some("2026-11-28_08-00-00.000008_ee"))
        .unwrap()
        .unwrap();
    let files = out["files"].as_array().expect("files array");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0]["truncated"], true);
    assert_eq!(files[0]["content"], "");
}

/// BUG-20261210-032 回归锁：概览臂（round=None）每轮 files 数组必须显式
/// 排序——read_dir 顺序是平台实现细节（NTFS 插入序 vs ext4 哈希序），
/// 夹具按创建序乱序写盘（02 在 00 之前）断言回传仍按名升序（详情臂同款纪律）。
#[test]
fn round_overview_files_sorted_independent_of_creation_order() {
    let tmp = tempfile::TempDir::new().unwrap();
    let _g = isolate(tmp.path());
    let (key, ws) = seed_bound_session("ovsort");
    let home = nemesis_agent::session_home::resolve_session_home(Path::new(&ws), &key)
        .expect("绑定会话可解析");
    write_round(
        &home,
        "2026-11-28_07-00-00.000007_ff",
        &[
            ("02.AI.Response.md", "answer"),
            ("00.request.md", "question"),
            ("01.AI.Request.md", "request"),
        ],
    );

    let out = SessionsHandler::llm_logs_view(&ws, &key, None)
        .unwrap()
        .unwrap();
    let rounds = out["rounds"].as_array().expect("rounds array");
    assert_eq!(rounds.len(), 1);
    let files = rounds[0]["files"].as_array().expect("files array");
    let names: Vec<&str> = files.iter().map(|f| f.as_str().unwrap_or("")).collect();
    assert_eq!(
        names,
        vec!["00.request.md", "01.AI.Request.md", "02.AI.Response.md"],
        "概览臂 files 必须按名升序（创建序无关）"
    );
}

#[test]
fn traversal_round_name_is_honest_not_found() {
    let tmp = tempfile::TempDir::new().unwrap();
    let _g = isolate(tmp.path());
    let (key, ws) = seed_bound_session("trav");
    // `..`/分隔符经 SAN-05 消毒塌成扁平段——原形态目录不存在 → 诚实
    // not found（读不到 llm/ 之外任何位置）。
    let err =
        SessionsHandler::llm_logs_view(&ws, &key, Some("../escape")).expect_err("穿越名必须被拒");
    assert!(err.contains("报文轮不存在"), "err: {err}");
    // 消毒后同名目录也不会命中（`..escape` 形态不在盘上）。
    assert!(!err.contains("escape/"), "err: {err}");
}

#[test]
fn unknown_round_name_errors_not_found() {
    let tmp = tempfile::TempDir::new().unwrap();
    let _g = isolate(tmp.path());
    let (key, ws) = seed_bound_session("missing");
    let err = SessionsHandler::llm_logs_view(&ws, &key, Some("2026-11-28_00-00-00.000000_no"))
        .expect_err("不存在轮必须报错");
    assert!(err.contains("报文轮不存在"), "err: {err}");
}
