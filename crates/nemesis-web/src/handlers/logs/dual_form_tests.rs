//! —— BUG-20261206-076 双形态归一伴生测试（零内联纪律）。
//!
//! `resolve_session_record_file` 的 session 入参三形态（stem / 冒号
//! session_key / 裸 sid）：裸 sid 在「裸形锚+平面双缺席、web 前缀形在盘」
//! 时必须补前缀归一命中（树内臂与 legacy 平面臂都要覆盖）；非 web stem、
//! 前缀 stem、冒号 key 三形态永不进归一臂（零回归）；双双缺席维持诚实
//! 缺席（平面名不带前缀）。

use std::fs;
use std::path::Path;

use super::super::logs::{resolve_session_llm_dir, resolve_session_record_file};

const SID: &str = "90f579d4-1df7-447a-940a-8edf2b1a21fd";
const HOME_ID: &str = "e7627c1c6fbf4083a0329f3339fba407";

/// 建最小 workspace 骨架，返回 (workspace, session_log_dir, flat_dir)。
fn scratch(tag: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let ws = tempfile::tempdir().expect("tempdir");
    let sess_dir = ws.path().join("logs").join("session_logs");
    fs::create_dir_all(&sess_dir).expect("mkdir session_logs");
    let flat_dir = if tag == "boundary" {
        let b = ws.path().join("logs").join("boundary");
        fs::create_dir_all(&b).expect("mkdir boundary");
        b
    } else {
        sess_dir.clone()
    };
    (ws, sess_dir, flat_dir)
}

fn anchor_meta(sess_dir: &Path, stem: &str) {
    fs::write(
        sess_dir.join(format!("{stem}.meta.json")),
        format!(r#"{{"home_agent_id":"{HOME_ID}","home_type":"chat"}}"#),
    )
    .expect("write meta");
}

fn tree_chat_log(ws: &Path) -> std::path::PathBuf {
    let tree = ws
        .join("agents")
        .join("chat")
        .join(HOME_ID)
        .join("home")
        .join("chat_log.jsonl");
    fs::create_dir_all(tree.parent().unwrap()).expect("mkdir tree");
    fs::write(&tree, b"{}").expect("write tree log");
    tree
}

/// 裸 sid + 树内会话（meta 锚 + 树内 chat_log 在场）→ 补前缀归一命中树内臂。
#[test]
fn bare_sid_heals_to_anchored_tree_session() {
    let (ws, sess_dir, flat_dir) = scratch("tree");
    anchor_meta(&sess_dir, &format!("agent_main_session_{SID}"));
    let tree = tree_chat_log(ws.path());
    let got = resolve_session_record_file(
        ws.path().to_str().unwrap(),
        SID,
        "chat_log.jsonl",
        &flat_dir,
        ".jsonl",
    );
    assert_eq!(got, tree);
}

/// 裸 sid + legacy 平面会话（无 meta，平面 agent_main_session_<sid>.jsonl）→
/// 归一命中平面臂（归一必须同时覆盖无锚存量会话）。
#[test]
fn bare_sid_heals_to_legacy_flat_session() {
    let (ws, sess_dir, flat_dir) = scratch("flat");
    let flat = sess_dir.join(format!("agent_main_session_{SID}.jsonl"));
    fs::write(&flat, b"{}").expect("write flat log");
    let got = resolve_session_record_file(
        ws.path().to_str().unwrap(),
        SID,
        "chat_log.jsonl",
        &flat_dir,
        ".jsonl",
    );
    assert_eq!(got, flat);
}

/// 裸 sid + boundary 平面台账（.replay.jsonl 后缀）→ 前缀形平面探测按
/// 调用方后缀命中（injection_summary / replay_verify 消费形态）。
#[test]
fn bare_sid_heals_via_flat_probe_with_caller_suffix() {
    let (ws, _sess_dir, boundary) = scratch("boundary");
    let ledger = boundary.join(format!("agent_main_session_{SID}.replay.jsonl"));
    fs::write(&ledger, b"{}").expect("write ledger");
    let got = resolve_session_record_file(
        ws.path().to_str().unwrap(),
        SID,
        "replay.jsonl",
        &boundary,
        ".replay.jsonl",
    );
    assert_eq!(got, ledger);
}

/// 非 web stem / 前缀 stem / 冒号 key 三形态永不进归一臂（零回归）。
#[test]
fn known_forms_are_never_rewritten() {
    let (ws, sess_dir, flat_dir) = scratch("forms");

    // 非 web stem：裸形平面在盘 → 原命中，绝不补前缀（IM 调试面保护）。
    let im_stem = "telegram_12345_chat";
    let im_flat = sess_dir.join(format!("{im_stem}.jsonl"));
    fs::write(&im_flat, b"{}").expect("write im flat");
    let got = resolve_session_record_file(
        ws.path().to_str().unwrap(),
        im_stem,
        "chat_log.jsonl",
        &flat_dir,
        ".jsonl",
    );
    assert_eq!(got, im_flat);

    // 前缀 stem：归一臂被 starts_with 守卫跳过（双缺席也保持原样）。
    let prefixed = format!("agent_main_session_{SID}");
    let pre_flat = sess_dir.join(format!("{prefixed}.jsonl"));
    fs::write(&pre_flat, b"{}").expect("write pre flat");
    let got = resolve_session_record_file(
        ws.path().to_str().unwrap(),
        &prefixed,
        "chat_log.jsonl",
        &flat_dir,
        ".jsonl",
    );
    assert_eq!(got, pre_flat);

    // 冒号 key：contains(':') 守卫跳过，消毒即前缀 stem。
    let colon = format!("agent:main:session:{SID}");
    let got = resolve_session_record_file(
        ws.path().to_str().unwrap(),
        &colon,
        "chat_log.jsonl",
        &flat_dir,
        ".jsonl",
    );
    assert_eq!(got, pre_flat);
}

/// 双双缺席 = 诚实缺席不变：平面名不带前缀（裸形保持裸形）。
#[test]
fn unknown_session_stays_honestly_absent() {
    let (ws, _sess_dir, flat_dir) = scratch("absent");
    let got = resolve_session_record_file(
        ws.path().to_str().unwrap(),
        "deadbeef-cafe",
        "chat_log.jsonl",
        &flat_dir,
        ".jsonl",
    );
    assert_eq!(got, flat_dir.join("deadbeef-cafe.jsonl"));
    assert!(!got.exists());
}

/// 裸 sid + 报文目录臂（replay_verify ① 的 `resolve_session_llm_dir`）：
/// 前缀形 meta 在盘 + 树内 llm/ 在场 → 归一命中树内报文目录（BUG-20261206-076
/// 实机复验抓出的第二处同根因位点——台账臂命中而本臂缺席 = no_recording 误判）。
#[test]
fn bare_sid_heals_llm_dir_to_anchored_tree_session() {
    let (ws, sess_dir, _flat_dir) = scratch("llm");
    anchor_meta(&sess_dir, &format!("agent_main_session_{SID}"));
    let llm = ws
        .path()
        .join("agents")
        .join("chat")
        .join(HOME_ID)
        .join("home")
        .join("llm");
    fs::create_dir_all(&llm).expect("mkdir llm");
    let got = resolve_session_llm_dir(ws.path().to_str().unwrap(), SID);
    assert_eq!(got.as_deref(), Some(llm.as_path()));
}

/// 报文目录臂诚实缺席不变：裸 sid 无任何 meta → None（回落裸形查无锚）。
#[test]
fn llm_dir_unknown_session_stays_absent() {
    let (ws, _sess_dir, _flat_dir) = scratch("llm-absent");
    let got = resolve_session_llm_dir(ws.path().to_str().unwrap(), "deadbeef-cafe");
    assert_eq!(got, None);
}
