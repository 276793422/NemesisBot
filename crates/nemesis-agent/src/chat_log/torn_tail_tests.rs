//! BUG-20261123-015（R2480 jsonl/行帧面）：撕裂尾安全读回归锁。
//!
//! 断电/崩溃下 append 写可留下撕裂尾行；尾行劈中多字节 UTF-8 字符时整个
//! 文件非 UTF-8——旧 `read_to_string` 读法直接 `Err(InvalidData)`，坏一行
//! 毒化整个文件（历史/标题输入/pending 计数/侧车全部空）。修复 =
//! `nemesis_utils::file::read_lossy_to_string`（U+FFFD 降级，坏尾行走既有
//! 逐行 parse 跳过分支，前缀行全部保全）。本组测试用真实撕裂字节
//! （多字节字符截半）钉三条主路径 + utils helper 两则。

use super::*;

/// 生成撕裂尾字节：把「好」(E5 A5 BD) 截半只留首字节——追加写断电残留的
/// 真实形态（无尾随换行）。
fn append_torn_multibyte_tail(path: &std::path::Path) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("append open");
    f.write_all(&[0xE5]).expect("torn byte write");
}

fn uniq(tag: &str) -> String {
    format!(
        "test:torntail:{tag}:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// 主 log：撕裂尾不毒化 first_user_message（标题输入）与 read_chat_log
///（历史读）；撕裂尾行本身不进行集。
#[test]
fn torn_tail_main_log_preserves_prefix() {
    let k = uniq("main");
    append_chat_log(&k, "user", "第一条用户消息");
    append_chat_log(&k, "assistant", "回复内容");
    append_torn_multibyte_tail(&log_path(&k));

    // 修复前：read_to_string 整文件 Err → None（标题输入整文件丢失）。
    assert_eq!(
        first_user_message(&k, 200).as_deref(),
        Some("第一条用户消息"),
        "撕裂尾不得毒化首条 user 消息"
    );

    let (rows, _total, _more, _oldest) = read_chat_log(&k, usize::MAX, None);
    assert_eq!(rows.len(), 2, "前缀两行必须保全（撕裂尾行跳过）");
}

/// pending jsonl：撕裂尾不毒化计数（修复前返回 0）。
#[test]
fn torn_tail_pending_count_preserves_prefix() {
    let k = uniq("pending");
    let m = |c: &str| {
        nemesis_types::channel::InboundMessage::user_ingress(
            "web".to_string(),
            "ttuser".to_string(),
            "ttchat".to_string(),
            c.to_string(),
        )
    };
    append_session_pending(&k, &m("待投一")).expect("append");
    append_session_pending(&k, &m("待投二")).expect("append");
    append_torn_multibyte_tail(&pending_path(&k));

    assert_eq!(
        session_pending_count(&k),
        2,
        "撕裂尾不得毒化 pending 计数（修复前 read_to_string Err → 0）"
    );
}

/// 侧车（instruction_queue 经 mirror_read）：撕裂尾行 parse 失败跳过，
/// 前缀行全部保全。
#[test]
fn torn_tail_mirror_read_preserves_prefix() {
    let k = uniq("mirror");
    let path = instruction_queue_path(&k);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    let line = |c: &str| {
        serde_json::to_string(&nemesis_types::channel::InboundMessage::user_ingress(
            "web".to_string(),
            "ttuser".to_string(),
            "ttchat".to_string(),
            c.to_string(),
        ))
        .expect("serialize")
    };
    std::fs::write(&path, format!("{}\n{}\n", line("指令一"), line("指令二")))
        .expect("sidecar write");
    append_torn_multibyte_tail(&path);

    let rows = read_instruction_queue(&k);
    assert_eq!(rows.len(), 2, "撕裂尾不得毒化侧车前缀行");
}

// ── BUG-20261222-012：写侧不逐条修复，粘行损失有界 ─────────────────────
// -009 曾逐条 repair_torn_tail（尾无 `\n` 即补写）保「撕裂尾后下一条保全」，
// 但「安静好尾」与「他线程 write_all 半途的尾」在 append 时刻不可区分——
// 补出的 `\n` 把别人的行劈成两条，r100 实测并发撕裂（1600 行出 1610）。
// 撤逐条修复后契约：崩溃残留尾行使其后**第一条** append 粘行（该物理行
// parse 失败由读侧隔离丢弃——只损失粘住的一条），其后记录全部完好；
// raw 行号坐标仍按物理行计数（rewind 锚不漂移）。无竞态的启动期一次性
// 补尾（进程 boot 静止期）留作后续方向。

/// 主 log：粘行只损失粘住那条，其后条目完好，raw 坐标不漂移。
#[test]
fn torn_tail_glue_loss_is_bounded_to_one_entry() {
    let k = uniq("wrepair");
    append_chat_log(&k, "user", "消息一");
    append_chat_log(&k, "assistant", "回复一");
    append_torn_multibyte_tail(&log_path(&k));
    append_chat_log(&k, "user", "粘行牺牲者");
    append_chat_log(&k, "user", "消息三");
    let (rows, total, _more, _oldest) = read_chat_log(&k, usize::MAX, None);
    assert_eq!(total, 4, "raw 行数按物理行计数（含粘行坏行），坐标不漂移");
    assert_eq!(rows.len(), 3, "粘行只损失粘住的一条，其后条目必须完好");
    assert_eq!(
        rows[2].get("content").and_then(Value::as_str),
        Some("消息三"),
        "粘行后的第二条必须完好"
    );
}

/// pending：粘行不毒化计数，其后消息照常计入。
#[test]
fn torn_tail_pending_glue_loss_is_bounded() {
    let k = uniq("pwrepair");
    let m = |c: &str| {
        nemesis_types::channel::InboundMessage::user_ingress(
            "web".to_string(),
            "ttuser".to_string(),
            "ttchat".to_string(),
            c.to_string(),
        )
    };
    append_session_pending(&k, &m("待投一")).expect("append");
    append_torn_multibyte_tail(&pending_path(&k));
    append_session_pending(&k, &m("粘行牺牲者")).expect("append");
    append_session_pending(&k, &m("待投三")).expect("append");
    assert_eq!(
        session_pending_count(&k),
        2,
        "粘行 parse 失败不计入（parse 闸），其后消息必须照常计入"
    );
}

/// boundary 侧车：粘行只损失粘住事件，其后事件完好（重放/审计证据面）。
#[test]
fn torn_tail_boundary_glue_loss_is_bounded() {
    let k = uniq("bwrepair");
    append_boundary_event(&k, "turn_start", "r1");
    append_boundary_event(&k, "turn_end", "r1");
    append_torn_multibyte_tail(&boundary_path(&k));
    append_boundary_event(&k, "turn_start", "r2");
    append_boundary_event(&k, "turn_start", "r3");
    let raw = std::fs::read(boundary_path(&k)).unwrap();
    let (lines, _inv) = nemesis_utils::file::decode_jsonl_lines(&raw);
    let ok = lines
        .iter()
        .filter(|l| serde_json::from_str::<serde_json::Value>(l).is_ok())
        .count();
    assert_eq!(ok, 3, "粘行只损失粘住的事件，其后事件必须完好");
    // 读侧同钉：read_boundary_events 不得在坏行断流（-009 读侧隔离）。
    let evs = read_boundary_events(&k);
    assert_eq!(evs.len(), 3, "read_boundary_events 读侧不得在坏行断流");
}
