//! 事件文件桥测试——临时目录写 events.jsonl → poll_plugin tail 断言
//! （纯函数面：cursors 显式传递，无线程无全局注册表依赖）。

use super::*;

/// 临时目录（drop 即清）。
struct TmpDir(PathBuf);
impl TmpDir {
    fn new(tag: &str) -> Self {
        let base = std::env::temp_dir().join(format!(
            "np-event-bridge-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&base).expect("建临时目录");
        Self(base)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn event_line(seq: u64, typ: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({"seq": seq, "ts_ms": 1_700_000_000_000u64, "type": typ, "target_id": "tgt-1", "payload": {"k": "v"}})
    )
}

#[test]
fn first_sight_tails_from_end_no_replay() {
    let tmp = TmpDir::new("first");
    let data = tmp.path().join("plugin_a");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("events.jsonl"),
        format!("{}{}", event_line(1, "a.one"), event_line(2, "a.two")),
    )
    .unwrap();

    let mut cursors = CursorMap::new();
    // 首见：旧事件不回放。
    let out = poll_plugin("plugin_a", &data, &mut cursors);
    assert!(out.is_empty(), "首见只 tail 新行: {out:?}");

    // 追加新行 → 只有新行出桥。
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(data.join("events.jsonl"))
        .unwrap();
    write!(f, "{}", event_line(3, "a.three")).unwrap();
    f.flush().unwrap();
    let out = poll_plugin("plugin_a", &data, &mut cursors);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].plugin, "plugin_a");
    assert_eq!(out[0].event_type, "a.three");
    assert_eq!(out[0].data["seq"], 3);
    assert!(!out[0].warn);
}

#[test]
fn partial_line_is_not_consumed_until_complete() {
    let tmp = TmpDir::new("partial");
    let data = tmp.path().join("plugin_b");
    std::fs::create_dir_all(&data).unwrap();
    let file = data.join("events.jsonl");
    std::fs::write(&file, "").unwrap();

    let mut cursors = CursorMap::new();
    assert!(poll_plugin("plugin_b", &data, &mut cursors).is_empty());

    // 半行落地：本轮不出桥、游标不动。
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    write!(f, "{}", event_line(1, "b.half").trim_end()).unwrap(); // 无换行
    f.flush().unwrap();
    assert!(
        poll_plugin("plugin_b", &data, &mut cursors).is_empty(),
        "残行不吞"
    );

    // 补上换行 → 整行出桥一次（不重复）。
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    writeln!(f).unwrap();
    f.flush().unwrap();
    let out = poll_plugin("plugin_b", &data, &mut cursors);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].event_type, "b.half");
    assert!(
        poll_plugin("plugin_b", &data, &mut cursors).is_empty(),
        "消费后不重复"
    );
}

#[test]
fn shrink_resets_cursor_and_new_generation_is_read() {
    let tmp = TmpDir::new("shrink");
    let data = tmp.path().join("plugin_c");
    std::fs::create_dir_all(&data).unwrap();
    let file = data.join("events.jsonl");
    std::fs::write(
        &file,
        format!("{}{}", event_line(1, "c.old1"), event_line(2, "c.old2")),
    )
    .unwrap();

    let mut cursors = CursorMap::new();
    assert!(poll_plugin("plugin_c", &data, &mut cursors).is_empty());

    // 轮转：旧内容换走，新代文件重写（长度小于旧游标）。
    std::fs::write(&file, event_line(1, "c.newgen")).unwrap();
    let out = poll_plugin("plugin_c", &data, &mut cursors);
    assert_eq!(out.len(), 1, "收缩重置后新代事件照读: {out:?}");
    assert_eq!(out[0].event_type, "c.newgen");
}

#[test]
fn one_level_subdir_files_are_bridged_and_sorted() {
    let tmp = TmpDir::new("subdir");
    let data = tmp.path().join("plugin_d");
    std::fs::create_dir_all(data.join("attack")).unwrap();
    std::fs::create_dir_all(data.join("defense")).unwrap();
    // 子目录事件文件 + 根事件文件都进候选面（通用 convention：根或一级子目录）。
    std::fs::write(data.join("attack").join("events.jsonl"), "").unwrap();
    std::fs::write(data.join("defense").join("events.jsonl"), "").unwrap();
    std::fs::write(data.join("events.jsonl"), "").unwrap();
    // 两级深的 events.jsonl 不进候选面（约定 = 根 + 一级）。
    std::fs::create_dir_all(data.join("attack").join("deep")).unwrap();
    std::fs::write(data.join("attack").join("deep").join("events.jsonl"), "").unwrap();

    let mut cursors = CursorMap::new();
    assert!(
        poll_plugin("plugin_d", &data, &mut cursors).is_empty(),
        "首见全量不回放——但候选面必须已覆盖三处"
    );

    use std::io::Write;
    let mut root = std::fs::OpenOptions::new()
        .append(true)
        .open(data.join("events.jsonl"))
        .unwrap();
    write!(root, "{}", event_line(1, "root.ev")).unwrap();
    root.flush().unwrap();
    let mut atk = std::fs::OpenOptions::new()
        .append(true)
        .open(data.join("attack").join("events.jsonl"))
        .unwrap();
    write!(atk, "{}", event_line(1, "attack.ev")).unwrap();
    atk.flush().unwrap();

    let out = poll_plugin("plugin_d", &data, &mut cursors);
    let types: Vec<&str> = out.iter().map(|e| e.event_type.as_str()).collect();
    assert!(types.contains(&"root.ev"), "{types:?}");
    assert!(types.contains(&"attack.ev"), "{types:?}");
    assert!(
        !types.iter().any(|t| t.contains("deep")),
        "两级深不进候选面"
    );
}

#[test]
fn failure_class_events_flag_warn_and_bad_lines_skipped() {
    let tmp = TmpDir::new("warn");
    let data = tmp.path().join("plugin_e");
    std::fs::create_dir_all(&data).unwrap();
    let file = data.join("events.jsonl");
    std::fs::write(&file, "").unwrap();

    let mut cursors = CursorMap::new();
    assert!(poll_plugin("plugin_e", &data, &mut cursors).is_empty());

    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    write!(f, "{}", event_line(1, "flag.submit_failed")).unwrap();
    write!(f, "{}", event_line(2, "flag.submitted")).unwrap();
    writeln!(f, "not-json-garbage").unwrap();
    writeln!(
        f,
        "{}",
        serde_json::json!({"seq": 3, "ts_ms": 1u64, "payload": {}})
    )
    .unwrap(); // 缺 type
    f.flush().unwrap();

    let out = poll_plugin("plugin_e", &data, &mut cursors);
    assert_eq!(out.len(), 2, "坏行/缺 type 行诚实跳过: {out:?}");
    let failed = out
        .iter()
        .find(|e| e.event_type == "flag.submit_failed")
        .unwrap();
    assert!(failed.warn, "失败类升 WARN");
    let ok = out
        .iter()
        .find(|e| e.event_type == "flag.submitted")
        .unwrap();
    assert!(!ok.warn);
    // 坏行之后游标仍推进——坏行不会卡死后续事件。
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    write!(f, "{}", event_line(4, "e.after")).unwrap();
    f.flush().unwrap();
    let out = poll_plugin("plugin_e", &data, &mut cursors);
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].event_type, "e.after");
}

#[test]
fn missing_data_dir_is_quiet() {
    let tmp = TmpDir::new("missing");
    let data = tmp.path().join("absent_plugin");
    let mut cursors = CursorMap::new();
    assert!(poll_plugin("absent_plugin", &data, &mut cursors).is_empty());
    assert!(cursors.is_empty());
}

#[test]
fn candidate_files_sorted_deterministically() {
    let tmp = TmpDir::new("sorted");
    let data = tmp.path().join("plugin_f");
    std::fs::create_dir_all(data.join("b_dir")).unwrap();
    std::fs::create_dir_all(data.join("a_dir")).unwrap();
    std::fs::write(data.join("b_dir").join("events.jsonl"), "").unwrap();
    std::fs::write(data.join("a_dir").join("events.jsonl"), "").unwrap();
    std::fs::write(data.join("events.jsonl"), "").unwrap();
    let files = candidate_event_files(&data);
    let names: Vec<String> = files
        .iter()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "候选面显式升序（目录序是平台细节）");
    assert_eq!(names.len(), 3, "根 + 一级子目录三处");
}
