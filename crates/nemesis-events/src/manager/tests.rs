use super::*;
use crate::rules::{DeliverSpec, EventRule, WatchSpec};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn rule(id: &str, root: &str) -> EventRule {
    EventRule {
        id: id.to_string(),
        watch: WatchSpec {
            kind: "fs".to_string(),
            path: PathBuf::from(root),
            ..Default::default()
        },
        deliver: DeliverSpec {
            session_key: "agent:main:session:t".to_string(),
            prompt: "变化 {paths} 共 {count}".to_string(),
            cooldown_secs: None,
            merge_window_secs: None,
            max_per_hour: None,
            enabled: None,
        },
    }
}

fn rule_with(id: &str, root: &str, cooldown: u64, merge: u64, per_hour: u32) -> EventRule {
    let mut r = rule(id, root);
    r.deliver.cooldown_secs = Some(cooldown);
    r.deliver.merge_window_secs = Some(merge);
    r.deliver.max_per_hour = Some(per_hour);
    r
}

fn ev(path: &str, at: u64) -> RawFsEvent {
    RawFsEvent {
        path: path.to_string(),
        at_ms: at,
    }
}

fn ok_injector() -> (
    Arc<AtomicUsize>,
    Arc<Mutex<Vec<String>>>,
    impl Fn(&str, &str) -> bool,
) {
    let hits = Arc::new(AtomicUsize::new(0));
    let contents = Arc::new(Mutex::new(Vec::new()));
    let (h, c) = (hits.clone(), contents.clone());
    let f = move |_session: &str, content: &str| -> bool {
        h.fetch_add(1, Ordering::SeqCst);
        c.lock().unwrap().push(content.to_string());
        true
    };
    (hits, contents, f)
}

#[test]
fn ingest_matches_rules_and_run_cycle_delivers_merged_burst() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![rule_with("r1", "C:/logs", 0, 0, 0)]; // merge=0 → 立即到期
    st.ingest(ev("C:/logs/a.txt", 1000));
    st.ingest(ev("C:/logs/b.txt", 1100));
    st.ingest(ev("C:/other/c.txt", 1200)); // 不匹配
    assert!(st.pending.contains_key("r1"));
    assert_eq!(st.pending["r1"].count(), 2);
    let (hits, contents, inj) = ok_injector();
    st.run_cycle(1200, false, &inj);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let msg = contents.lock().unwrap()[0].clone();
    assert!(msg.starts_with("[事件:r1] "));
    assert!(msg.contains("共 2"));
    assert!(msg.contains("a.txt"));
    assert_eq!(st.stats.delivered_messages, 1);
    assert_eq!(st.stats.delivered_events, 2);
}

#[test]
fn merge_window_holds_until_quiet() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![rule_with("r1", "C:/logs", 0, 5, 0)];
    st.ingest(ev("C:/logs/a.txt", 1000));
    let (hits, _c, inj) = ok_injector();
    st.run_cycle(1000 + 5_000 - 1, false, &inj);
    assert_eq!(hits.load(Ordering::SeqCst), 0); // 静默期未满
    st.run_cycle(1000 + 5_000, false, &inj);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn sustained_stream_delivers_at_max_wait_despite_fresh_last_ms() {
    // BUG-20261218-009：持续流每 4s 一推（< 5s 静默窗 + debounce 500ms 不折叠）
    // → 静默判定永假；first_ms 起算 30s 护栏到点 run_cycle 必须放行。
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![rule_with("r1", "C:/logs", 0, 5, 0)];
    let (hits, _c, inj) = ok_injector();
    let mut t = 1000u64;
    while t <= 29_000 {
        st.ingest(ev("C:/logs/a.txt", t));
        st.run_cycle(t, false, &inj);
        t += 4_000;
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0); // 护栏（30s）未到前持续流不投
    st.run_cycle(31_000, false, &inj); // first_ms + 30s：护栏放行（last push 才 2s 前）
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn cooldown_drops_bursts_within_window_then_recovers() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![rule_with("r1", "C:/logs", 60, 0, 0)];
    let (hits, _c, inj) = ok_injector();
    st.ingest(ev("C:/logs/a.txt", 0));
    st.run_cycle(0, false, &inj); // 首投
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    st.ingest(ev("C:/logs/b.txt", 59_000));
    st.run_cycle(59_000, false, &inj); // 冷却内 → 丢
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(st.stats.dropped_cooldown, 1);
    st.ingest(ev("C:/logs/c.txt", 60_000));
    st.run_cycle(60_000, false, &inj); // 恰满冷却 → 投
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[test]
fn per_rule_hourly_cap_blocks_overflow() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![rule_with("r1", "C:/logs", 0, 0, 1)];
    let (hits, _c, inj) = ok_injector();
    st.ingest(ev("C:/logs/a.txt", 0));
    st.run_cycle(0, false, &inj);
    st.ingest(ev("C:/logs/b.txt", 1000));
    st.run_cycle(1000, false, &inj); // 本小时第 2 条 → 丢
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(st.stats.dropped_hourly, 1);
    // 1h 后滑出 → 恢复
    st.ingest(ev("C:/logs/c.txt", 3_600_000));
    st.run_cycle(3_600_000, false, &inj);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
}

#[test]
fn global_hourly_cap_blocks_across_rules() {
    let mut st = ManagerState::new(1); // 全局上限 1/h
    st.rules = vec![
        rule_with("r1", "C:/a", 0, 0, 0),
        rule_with("r2", "C:/b", 0, 0, 0),
    ];
    let (hits, _c, inj) = ok_injector();
    st.ingest(ev("C:/a/x", 0));
    st.run_cycle(0, false, &inj);
    st.ingest(ev("C:/b/y", 1000));
    st.run_cycle(1000, false, &inj); // 全局满 → 丢
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(st.stats.dropped_hourly, 1);
}

#[test]
fn estop_freeze_drops_pending_and_release_recovers() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![rule_with("r1", "C:/logs", 0, 0, 0)]; // merge=0 → 到期即可投
    let (hits, _c, inj) = ok_injector();
    st.ingest(ev("C:/logs/a.txt", 0));
    st.ingest(ev("C:/logs/b.txt", 100));
    st.run_cycle(200, true, &inj); // 冻结 → 全丢
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(st.stats.dropped_estop, 2);
    assert!(st.pending.is_empty());
    st.ingest(ev("C:/logs/c.txt", 300));
    st.run_cycle(300, false, &inj); // release → 恢复积累投递
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(st.stats.delivered_events, 1);
}

#[test]
fn delivery_failure_counts_and_does_not_consume_quota() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![rule_with("r1", "C:/logs", 60, 0, 0)];
    let misses = Arc::new(AtomicUsize::new(0));
    let miss_inj = {
        let m = misses.clone();
        move |_s: &str, _c: &str| -> bool {
            m.fetch_add(1, Ordering::SeqCst);
            false
        }
    };
    st.ingest(ev("C:/logs/a.txt", 0));
    st.run_cycle(0, false, &miss_inj);
    assert_eq!(misses.load(Ordering::SeqCst), 1);
    assert_eq!(st.stats.dropped_delivery, 1);
    // 失败不启动冷却：马上再来一次仍尝试（不静默吞）
    st.ingest(ev("C:/logs/b.txt", 1000));
    st.run_cycle(1000, false, &miss_inj);
    assert_eq!(misses.load(Ordering::SeqCst), 2);
}

#[test]
fn debounce_folds_editor_save_duplicates() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    let mut r = rule("r1", "C:/logs");
    r.watch.debounce_ms = Some(500);
    st.rules = vec![r];
    st.ingest(ev("C:/logs/a.txt", 0));
    st.ingest(ev("C:/logs/a.txt", 100)); // 一次保存的重复事件
    st.ingest(ev("C:/logs/a.txt", 200));
    assert_eq!(st.pending["r1"].count(), 1);
    assert_eq!(st.stats.deduped, 2);
}

#[test]
fn check_reload_applies_changes_and_rearm_roots_follow() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    crate::rules::save_rules(&path, &[rule("r1", "C:/logs")]).unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.load_rules(&path);
    assert_eq!(st.rules.len(), 1);
    assert_eq!(st.watch_roots().len(), 1);
    // 同内容 → 不重载（内容比对；BUG-20261229-003 起 sleep 推 mtime 的
    // 赌粒度形态撤除——内容本身就是信号，与时钟粒度无关）
    assert!(!st.check_reload(&path));
    // 规则换根 → 重载 + 新根
    crate::rules::save_rules(&path, &[rule("r1", "C:/other")]).unwrap();
    assert!(st.check_reload(&path));
    assert_eq!(
        st.watch_roots().iter().next().unwrap(),
        &PathBuf::from("C:/other")
    );
}

/// 非 fs 规则的 watch.path 不得进 watch_roots——webhook/probe 的 path
/// 恒空（空串喂 notify watch 必然 Err，假故障 WARN；修复回归锁
/// 2026-11-16）；sys/disk 的 path 合法非空（定位挂载点用），但不是目录，
/// 喂 notify 会整盘递归挂监视（BUG-20261203-030 回归锁：按 kind 过滤）。
#[test]
fn watch_roots_filters_empty_paths_from_non_fs_rules() {
    let mut wh = rule("wh1", "");
    wh.watch.kind = "webhook".to_string();
    wh.watch.token = Some("tok".to_string());
    let mut pr = rule("pr1", "");
    pr.watch.kind = "probe".to_string();
    let fs = rule("fs1", "C:/logs");
    let st = ManagerState {
        rules: vec![wh, pr, fs],
        ..ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP)
    };
    let roots = st.watch_roots();
    assert_eq!(roots.len(), 1, "空根必须剔除");
    assert_eq!(roots.iter().next().unwrap(), &PathBuf::from("C:/logs"));
}

/// BUG-20261203-030 回归锁：sys/disk 规则带非空定位路径（合法形态，
/// rules.rs WatchSpec 文档钦定「sys+disk：定位挂载点的任意路径」）时，
/// 该路径是挂载点定位输入不是目录——不得被当 fs 监视根递归挂 notify
/// （如 `D:\` → 整盘事件风暴 + 通道 1024 cap 打满，sys 匹配不消费 fs
/// 事件，零收益纯浪费）。
#[test]
fn watch_roots_excludes_nonempty_sys_disk_paths() {
    let mut sy = rule("sy1", "");
    sy.watch.kind = "sys".to_string();
    sy.watch.metric = Some("disk".to_string());
    sy.watch.path = PathBuf::from("D:\\");
    let mut di = rule("di1", "");
    di.watch.kind = "sys".to_string();
    di.watch.metric = Some("disk".to_string());
    di.watch.path = PathBuf::from("/data");
    let fs = rule("fs1", "C:/logs");
    let st = ManagerState {
        rules: vec![sy, di, fs],
        ..ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP)
    };
    let roots = st.watch_roots();
    assert_eq!(roots.len(), 1, "sys/disk 非空定位路径必须剔除");
    assert_eq!(roots.iter().next().unwrap(), &PathBuf::from("C:/logs"));
}

#[test]
fn check_reload_keeps_old_rules_on_parse_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    crate::rules::save_rules(&path, &[rule("r1", "C:/logs")]).unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.load_rules(&path);
    assert_eq!(st.rules.len(), 1);
    // 半写文件（解析失败）→ 保留旧规则
    std::fs::write(&path, "[{broken").unwrap();
    assert!(st.check_reload(&path));
    assert_eq!(st.rules.len(), 1, "解析失败必须保留旧规则，不清空在监听集");
    // 规则删除（文件不存在）→ 空规则集
    std::fs::remove_file(&path).unwrap();
    assert!(st.check_reload(&path));
    assert!(st.rules.is_empty());
}

/// BUG-20261117-063 回归锁（BUG-20261229-003 起游标 = 盘上文本）：坏文件
/// 重载失败后必须钉住消费文本游标——此前 Err 臂不钉，同一坏文件持续在盘
/// 期间每个泵 tick（250ms）都 stat+read+parse+warn 一轮（4Hz 无限重试 +
/// warn 洪水）。修复语义：第一次 check_reload 尝试并失败（返回 true），此后
/// 同文本不再重试（返回 false）；文件修复（内容变化）后恢复重载。
#[test]
fn check_reload_failure_pins_text_cursor_no_infinite_retry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    // 启动即坏文件：startup load_rules 失败（游标仍钉到坏文本——失败也是消费）
    std::fs::write(&path, "[{broken").unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.load_rules(&path);
    assert!(st.rules.is_empty());
    assert!(st.rules_raw.is_some(), "解析失败也必须钉住消费文本游标");
    // 第一个泵 tick：尝试重载（同文本 → 游标相等 → false，不再重试）
    assert!(
        !st.check_reload(&path),
        "游标已钉到坏文本，同文本不得再次重试"
    );
    assert!(!st.check_reload(&path));
    assert!(st.rules.is_empty());
    // 文件修复（新内容）→ 恢复重载成功
    crate::rules::save_rules(&path, &[rule("r1", "C:/logs")]).unwrap();
    assert!(st.check_reload(&path));
    assert_eq!(st.rules.len(), 1, "修复后必须恢复正常重载");
}

/// 把 mtime 钉回指定值（内容不动）——确定性复现 Windows 毫秒级粒度下
/// 「同刻改写」形态（346d3dc2/c584086a CI 实证：write_file_atomic 同 tick
/// 同 nanos 连写撞同值 mtime）。
fn pin_mtime(path: &std::path::Path, t: std::time::SystemTime) {
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_times(std::fs::FileTimes::new().set_modified(t))
        .unwrap();
}

/// BUG-20261229-003 回归钉（BUG-20261104-359 族收编，nemesis-events 出生晚
/// 于该轮横扫、继承了已废弃形态）：同刻改写（mtime 钉回旧值）也必须重载
/// ——内容比对不赌钟。旧 mtime 等值闸在此直接跳过 = 规则静默永久陈旧。
#[test]
fn check_reload_same_tick_rewrite_reloads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    crate::rules::save_rules(&path, &[rule("r1", "C:/logs")]).unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.load_rules(&path);
    assert_eq!(st.rules.len(), 1);
    let old_mtime = std::fs::metadata(&path).unwrap().modified().unwrap();

    // 同刻改写：规则换根，mtime 钉回旧值 → check_reload 必须重载。
    crate::rules::save_rules(&path, &[rule("r1", "C:/other")]).unwrap();
    pin_mtime(&path, old_mtime);
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        old_mtime,
        "前置：mtime 已钉回旧值"
    );
    assert!(
        st.check_reload(&path),
        "同刻改写也必须重载（内容比对不赌钟）"
    );
    assert_eq!(
        st.watch_roots().iter().next().unwrap(),
        &PathBuf::from("C:/other")
    );

    // 同内容覆写（mtime 前进）→ no-op：内容未变不冗余重载。
    crate::rules::save_rules(&path, &[rule("r1", "C:/other")]).unwrap();
    assert!(!st.check_reload(&path), "同内容重写不触发冗余重载");
    assert_eq!(st.rules.len(), 1);
}

/// BUG-20261229-003 回归钉（BUG-20261229-002 同族纪律）：非 NotFound 读失败
/// 必须跳过而不触发重载、不动游标——旧 mtime 形态下 metadata 探测失败折叠
/// None 假触发重载 + load 失败后照样钉游标（None 落账）；内容游标形态下
/// 探测失败 = 本轮跳过、游标只在消费成功时前进。独占句柄（share_mode(0)）
/// 确定性模拟 AV/索引器瞬时锁。
#[cfg(windows)]
#[test]
fn check_reload_transient_read_failure_skips_without_poison() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    crate::rules::save_rules(&path, &[rule("r1", "C:/logs")]).unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.load_rules(&path);
    assert_eq!(st.rules.len(), 1);

    // 锁定期 check：探测读失败 fast-skip——false、规则不动、游标不动。
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    let t0 = std::time::Instant::now();
    assert!(!st.check_reload(&path), "读失败必须跳过而非触发重载");
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(100),
        "探测读是单发 fast-skip（泵 250ms tick 不阻塞），不得进退避重试"
    );
    assert_eq!(st.rules.len(), 1);
    drop(held);

    // 解锁后内容未变：无补触发（游标未被读失败毒化——旧缺陷此处会假重载）。
    assert!(
        !st.check_reload(&path),
        "解锁后无变化不得补触发（游标未毒化）"
    );
    assert_eq!(st.rules.len(), 1);

    // 真实内容变化照常检测（游标健康）。
    crate::rules::save_rules(&path, &[rule("r1", "C:/other")]).unwrap();
    assert!(st.check_reload(&path));
    assert_eq!(
        st.watch_roots().iter().next().unwrap(),
        &PathBuf::from("C:/other")
    );
}

#[test]
fn reload_drops_pending_of_removed_rules() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    crate::rules::save_rules(&path, &[rule("r1", "C:/logs"), rule("r2", "C:/other")]).unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.load_rules(&path);
    st.ingest(ev("C:/logs/a.txt", 0));
    st.ingest(ev("C:/other/b.txt", 0));
    crate::rules::save_rules(&path, &[rule("r1", "C:/logs")]).unwrap(); // r2 消失
    st.check_reload(&path);
    assert!(st.pending.contains_key("r1"));
    assert!(!st.pending.contains_key("r2"));
    assert_eq!(st.stats.dropped_reload, 1);
}

#[test]
fn reload_drops_gate_state_of_removed_rules() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    // 三闸全 0（冷却/合并窗/per-hour 关）→ run_cycle(0) 即时投递入账
    crate::rules::save_rules(
        &path,
        &[
            rule_with("r1", "C:/logs", 0, 0, 0),
            rule_with("r2", "C:/other", 0, 0, 0),
        ],
    )
    .unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.load_rules(&path);
    st.ingest(ev("C:/logs/a.txt", 0));
    st.ingest(ev("C:/other/b.txt", 0));
    // 投递成功 → 两规则的冷却/小时窗闸状态入账
    let (hits, _c, inj) = ok_injector();
    st.run_cycle(0, false, &inj);
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    assert!(st.cooldowns.contains_key("r1") && st.cooldowns.contains_key("r2"));
    crate::rules::save_rules(&path, &[rule_with("r1", "C:/logs", 0, 0, 0)]).unwrap(); // r2 消失
    st.check_reload(&path);
    assert!(st.cooldowns.contains_key("r1"), "存活规则闸状态保留");
    assert!(!st.cooldowns.contains_key("r2"), "消失规则冷却必须丢弃");
    assert!(st.hour_windows.contains_key("r1"));
    assert!(
        !st.hour_windows.contains_key("r2"),
        "消失规则小时窗必须丢弃"
    );
}

#[test]
fn disabled_rule_ingests_but_never_delivers() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    let mut r = rule("r1", "C:/logs");
    r.deliver.enabled = Some(false);
    st.rules = vec![r];
    let (hits, _c, inj) = ok_injector();
    st.ingest(ev("C:/logs/a.txt", 0));
    st.run_cycle(0, false, &inj); // enabled=false → run_cycle 不挑它
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    // buffer 还在 pending（未被丢弃）——重新 enabled 后可投
    assert!(st.pending.contains_key("r1"));
}

// ── 观测快照（EventsView 消费面）─────────────────────────────────

#[test]
fn snapshot_expands_defaults_and_counts_pending() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    // 规则带显式值；另一条全缺省（RuleView 必须展开缺省而非 None）。
    let mut custom = rule_with("custom", "C:/logs", 30, 5, 10);
    custom.deliver.enabled = Some(false);
    st.rules = vec![custom, rule("bare", "C:/other")];
    st.ingest(ev("C:/logs/a.txt", 0));
    st.ingest(ev("C:/logs/b.txt", 1));
    let snap = st.snapshot();
    assert_eq!(snap.rules.len(), 2);
    let custom = snap.rules.iter().find(|r| r.id == "custom").unwrap();
    assert_eq!(custom.cooldown_secs, 30);
    assert_eq!(custom.merge_window_secs, 5);
    assert_eq!(custom.max_per_hour, 10);
    assert!(!custom.enabled);
    let bare = snap.rules.iter().find(|r| r.id == "bare").unwrap();
    assert_eq!(bare.cooldown_secs, 60); // DEFAULT_COOLDOWN_SECS
    assert_eq!(bare.merge_window_secs, 5); // DEFAULT_MERGE_WINDOW_SECS
    assert_eq!(bare.max_per_hour, 10); // DEFAULT_MAX_PER_HOUR
    assert!(bare.enabled);
    // pending：单规则双路径去重窗折叠前 = 2 个事件在攒。
    let p = snap.pending.iter().find(|p| p.rule_id == "custom").unwrap();
    assert_eq!(p.count, 2);
    // stats 直通。
    assert_eq!(snap.stats.delivered_events, 0);
}

#[test]
fn snapshot_handle_shared_arc_receives_pump_writes() {
    // EventWatchManager::new 即建句柄——gateway 可在 start 前注入 web 面；
    // start 后泵每周期覆写（这里不真拉泵，验证句柄共享同一 Arc 即可——
    // 泵写路径在 e2e event_wakeup 全链覆盖）。
    let mgr = EventWatchManager::new(
        PathBuf::from("unused.json"),
        Arc::new(|_, _| false),
        Arc::new(|| false),
    );
    let h1 = mgr.snapshot_handle();
    let h2 = mgr.snapshot_handle();
    assert!(Arc::ptr_eq(&h1, &h2), "两次取句柄必须同一 Arc");
    *h1.write() = EventSnapshot::default();
    assert_eq!(h2.read().stats.delivered_events, 0);
}

// ── 事件源扩展：webhook / proc / sys 泵逻辑 ─────────────────────────

fn wh_rule(id: &str, token: &str) -> EventRule {
    EventRule {
        id: id.to_string(),
        watch: WatchSpec {
            kind: "webhook".to_string(),
            token: Some(token.to_string()),
            ..Default::default()
        },
        deliver: DeliverSpec {
            session_key: "agent:main:session:t".to_string(),
            prompt: "外部推送：{payload}".to_string(),
            cooldown_secs: None,
            merge_window_secs: None,
            max_per_hour: None,
            enabled: None,
        },
    }
}

fn proc_rule(id: &str, job_id: u64, pattern: &str, notify_start: bool) -> EventRule {
    EventRule {
        id: id.to_string(),
        watch: WatchSpec {
            kind: "proc".to_string(),
            job_id: Some(job_id),
            pattern: Some(pattern.to_string()),
            notify_start: Some(notify_start),
            ..Default::default()
        },
        deliver: DeliverSpec {
            session_key: "agent:main:session:t".to_string(),
            prompt: "任务 #{job_id} 命中：{line}（{count}）".to_string(),
            cooldown_secs: None,
            merge_window_secs: None,
            max_per_hour: None,
            enabled: None,
        },
    }
}

fn sys_rule(id: &str, metric: &str, above: f64, below: f64) -> EventRule {
    EventRule {
        id: id.to_string(),
        watch: WatchSpec {
            kind: "sys".to_string(),
            metric: Some(metric.to_string()),
            above: Some(above),
            below: Some(below),
            ..Default::default()
        },
        deliver: DeliverSpec {
            session_key: "agent:main:session:t".to_string(),
            prompt: "系统告警：{payload}".to_string(),
            cooldown_secs: None,
            merge_window_secs: None,
            max_per_hour: None,
            enabled: None,
        },
    }
}

#[tokio::test]
async fn webhook_matches_token_and_renders_payload() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![wh_rule("wh1", "s3cret"), wh_rule("wh2", "other")];
    let matched = st.ingest_webhook("s3cret", "deploy done", 0);
    assert_eq!(matched, vec!["wh1".to_string()]);
    assert_eq!(st.stats.webhook_received, 1);
    assert_eq!(st.stats.webhook_unmatched, 0);
    assert_eq!(st.pending["wh1"].count(), 1);
    assert!(!st.pending.contains_key("wh2"));
    // 相同载荷是不同事件（无去重折叠）
    st.ingest_webhook("s3cret", "deploy done", 100);
    assert_eq!(st.pending["wh1"].count(), 2);
    // 未匹配 token → 诚实计数 + 空列表（HTTP 面 404）
    let none = st.ingest_webhook("nope", "x", 200);
    assert!(none.is_empty());
    assert_eq!(st.stats.webhook_unmatched, 1);
    // 渲染 {payload}
    let (hits, contents, inj) = ok_injector();
    st.rules[0].deliver.merge_window_secs = Some(0);
    st.run_cycle(200, false, &inj);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let msg = contents.lock().unwrap()[0].clone();
    assert!(msg.starts_with("[事件:wh1] "));
    assert!(msg.contains("deploy done"));
}

#[tokio::test]
async fn webhook_payload_oversize_truncated() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![wh_rule("wh1", "tk")];
    let big = "x".repeat(WEBHOOK_PAYLOAD_MAX + 500);
    st.ingest_webhook("tk", &big, 0);
    let p = st.pending["wh1"].paths()[0].clone();
    assert!(p.len() < big.len(), "载荷必须截断");
    assert!(p.contains("已截断"));
    assert!(p.contains("…["));
}

// --- BUG-20261124-010：webhook token 匹配换常量时间形态的行为等价锁 --------
//
// 规则匹配从裸 `==` 换 verify_token（公开端点 token 即凭据，时序 oracle
// 纵深防御补齐；webhook_inbound api_key / share resolve_share 同域先例）。
// 本测试锁行为等价：命中/不命中判定与 `==` 逐字节一致（含同长度不同内容
// 形态），且空串 token 规则在 verify_token「空 expected = 不设闸」语义下
// 不退化成万能通行（`!t.is_empty()` 前置闸）。

#[tokio::test]
async fn webhook_token_match_is_byte_exact_under_constant_time() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![wh_rule("wh1", "s3cret"), wh_rule("wh2", "t4cret")];
    // 精确命中
    let hit = st.ingest_webhook("s3cret", "p", 0);
    assert_eq!(hit, vec!["wh1".to_string()]);
    // 同长度不同内容（== 与 verify_token 必须同样判不命中——常量时间形态
    // 不因长度相等放宽；"a3cret" 与 wh1 同长、与 wh2 不同内容）
    let miss = st.ingest_webhook("a3cret", "p", 10);
    assert!(miss.is_empty());
    assert_eq!(st.stats.webhook_unmatched, 1);
    // 不同长度 + 前缀形态
    let miss2 = st.ingest_webhook("s3cre", "p", 20);
    assert!(miss2.is_empty());
    // 空串规则不认领任意 token（verify_token 空 expected = true 语义被
    // 前置闸拦住）
    let mut st2 = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st2.rules = vec![wh_rule("wh_empty", "")];
    let none = st2.ingest_webhook("anything", "p", 0);
    assert!(none.is_empty(), "empty-token rule must not claim any token");
    assert_eq!(st2.stats.webhook_unmatched, 1);
}

#[test]
fn truncate_annotated_reports_actual_retained_bytes() {
    // BUG-20261121-034：注记报实际保留字节数 cut，不报上限 max——多字节
    // 字符跨界回退后两者可差 1-3 字节，报 max 是谎报（BUG-20261118-165
    // 「注记数字必须为真」同纪律）。
    // 4 字节字符跨 max=1024 边界：1021 个 ASCII + 2 个 4 字节字符（1029B）
    // ——1024 落在首字符（1021..1025）内部，cut 必须回退到 1021。
    let s = format!("{}{}", "x".repeat(1021), "𩸽𩸽");
    assert_eq!(s.len(), 1029);
    let out = truncate_annotated(&s, 1024);
    let note = out
        .split("…[已截断 ")
        .nth(1)
        .expect("截断注记在场")
        .to_string();
    let arrow = note.split("→").nth(1).expect("→N B 形态").to_string();
    let claimed: usize = arrow
        .trim_end_matches("B]")
        .parse()
        .expect("注记数字可解析");
    let prefix_len = out.find('…').expect("省略号在场");
    assert_eq!(
        claimed, prefix_len,
        "注记保留字节数必须等于实际前缀字节数（修复前报 max=1024，实际保留 <1024）"
    );
    // 纯 ASCII 截断：cut == max，注记数字 == 上限（行为不变面）
    let ascii_out = truncate_annotated(&"x".repeat(2000), 1024);
    assert!(ascii_out.contains("→1024B]"));
    assert!(ascii_out.starts_with(&"x".repeat(1024)));
}

#[tokio::test]
async fn proc_matches_lines_and_renders_line_job_id() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![proc_rule("pr1", 7, "(?i)error", false)];
    let reader: ProcReaderFn = Arc::new(|_job, offset| {
        Box::pin(async move {
            Ok(serde_json::json!({
                "chunk": "line1\nERROR boom\nline3\n",
                "next_offset": offset + 21u64,
                "running": true
            }))
        })
    });
    st.sample_procs(Some(&reader), 1000).await;
    // running 任务：末尾空段留 tail；命中 1 行
    assert_eq!(st.pending["pr1"].count(), 1);
    assert_eq!(st.stats.proc_lines_matched, 1);
    let (hits, contents, inj) = ok_injector();
    st.rules[0].deliver.merge_window_secs = Some(0);
    st.run_cycle(1000, false, &inj);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let msg = contents.lock().unwrap()[0].clone();
    assert!(msg.contains("任务 #7 命中：ERROR boom（1）"));
}

#[tokio::test]
async fn proc_tail_carries_partial_line_across_reads() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![proc_rule("pr1", 7, "ERROR", false)];
    let reads = Arc::new(Mutex::new(Vec::new()));
    let reads2 = reads.clone();
    let reader: ProcReaderFn = Arc::new(move |_job, offset| {
        reads2.lock().unwrap().push(offset);
        let chunk = if offset == 0 { "hel" } else { "lo ERROR\n" };
        Box::pin(async move {
            Ok(serde_json::json!({
                "chunk": chunk,
                "next_offset": offset + chunk.len() as u64,
                "running": true
            }))
        })
    });
    st.sample_procs(Some(&reader), 0).await;
    assert_eq!(
        st.pending.get("pr1").map(|b| b.count()).unwrap_or(0),
        0,
        "半行不应命中（pending 可能尚未建 buffer）"
    );
    st.sample_procs(Some(&reader), 250).await;
    assert_eq!(st.pending["pr1"].count(), 1, "拼接后命中");
    assert_eq!(st.pending["pr1"].paths()[0], "hello ERROR");
    assert_eq!(
        reads.lock().unwrap().clone(),
        vec![0u64, 3],
        "offset 坐标单调推进（0 → 3）"
    );
}

#[tokio::test]
async fn proc_notify_start_fires_once_on_first_running_observation() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![proc_rule("pr1", 9, "(?i)error", true)];
    let reader: ProcReaderFn = Arc::new(|_job, _offset| {
        Box::pin(async move {
            Ok(serde_json::json!({
                "chunk": "",
                "next_offset": 0u64,
                "running": true
            }))
        })
    });
    st.sample_procs(Some(&reader), 0).await;
    let payloads = st.pending["pr1"].paths();
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0], "[后台任务 #9 已启动]");
    // 第二次采样：seen_running 已置位 → 不重复启动通知
    st.sample_procs(Some(&reader), 1000).await;
    assert_eq!(st.pending["pr1"].count(), 1);
}

#[tokio::test]
async fn proc_read_error_marks_rule_idle_with_one_warn() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![proc_rule("pr1", 99, "x", false)];
    let reader: ProcReaderFn =
        Arc::new(|_job, _offset| Box::pin(async { Err("job not found".to_string()) }));
    st.sample_procs(Some(&reader), 0).await;
    st.sample_procs(Some(&reader), 1000).await;
    assert_eq!(st.stats.proc_read_errors, 2);
    assert!(st.pending.is_empty());
    assert!(st.proc_warned.contains("pr1"), "同规则只 warn 一次");
}

#[tokio::test]
async fn proc_without_reader_honest_noop() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![proc_rule("pr1", 7, "x", false)];
    st.sample_procs(None, 0).await;
    assert!(st.pending.is_empty());
    assert_eq!(st.stats.proc_read_errors, 0);
}

#[test]
fn sys_hysteresis_trigger_quiet_fall_and_retrigger() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![sys_rule("sy1", "cpu", 90.0, 80.0)];
    let sample = |cpu: f32| SysSample {
        cpu,
        mem_percent: 0.0,
        disks: vec![],
    };
    // 首轮基态落账（80 未过阈 → normal，无 pending）
    st.sample_sys(&sample(80.0), 0);
    assert!(st.pending.is_empty());
    assert_eq!(st.stats.sys_triggered, 0);
    // 过阈 → 触发一次
    st.sample_sys(&sample(95.0), 1000);
    assert_eq!(st.pending["sy1"].count(), 1);
    assert_eq!(st.stats.sys_triggered, 1);
    // firing 期 85（below ≤ v < above）→ 静默不重复
    st.sample_sys(&sample(85.0), 2000);
    assert_eq!(st.pending["sy1"].count(), 1);
    assert_eq!(st.stats.sys_triggered, 1);
    // 回落 < below → normal（不推）
    st.sample_sys(&sample(79.0), 3000);
    assert_eq!(st.pending["sy1"].count(), 1);
    // 再过阈 → 第二次触发
    st.sample_sys(&sample(91.0), 4000);
    assert_eq!(st.stats.sys_triggered, 2);
}

#[test]
fn sys_low_threshold_default_below_recovers_and_refires() {
    // BUG-20261121-033 行为面：above=8（≤10）旧缺省 below = (8-10).max(0)=0
    // →「value < 0」对使用率口径不可达，首次触发后永久卡 firing、永不
    // 再触发。缺省解析改 above 一半（=4）后滞回可回落、可再触发。
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    let mut r = sys_rule("sylow", "cpu", 8.0, 4.0);
    r.watch.below = None; // 走缺省臂：sys_below_or_default() = above/2 = 4.0
    st.rules = vec![r];
    let sample = |cpu: f32| SysSample {
        cpu,
        mem_percent: 0.0,
        disks: vec![],
    };
    // ≥8 → 触发
    st.sample_sys(&sample(30.0), 0);
    assert_eq!(st.stats.sys_triggered, 1);
    // firing 期 10（≥ 缺省 below 4）→ 维持 firing 不重复推
    st.sample_sys(&sample(10.0), 1000);
    assert_eq!(st.stats.sys_triggered, 1);
    // 3 < 4 → 回 normal（静默）
    st.sample_sys(&sample(3.0), 2000);
    // 再次 ≥8 → 第二次触发（修复前：below=0 时此臂永不发生，规则事实死亡）
    st.sample_sys(&sample(30.0), 3000);
    assert_eq!(st.stats.sys_triggered, 2);
}

#[test]
fn sys_mem_and_disk_metrics_resolve() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    let mut disk = sys_rule("syd", "disk", 50.0, 40.0);
    disk.watch.path = PathBuf::from("/data");
    st.rules = vec![sys_rule("sym", "mem", 90.0, 80.0), disk];
    // /data 40% used（< above 50 不触发）；/home 90% used。
    let sample = SysSample {
        cpu: 0.0,
        mem_percent: 95.0,
        disks: vec![
            (PathBuf::from("/data"), 600, 1000),
            (PathBuf::from("/home"), 100, 1000),
        ],
    };
    st.sample_sys(&sample, 0);
    // mem 过阈触发；disk 挂载点 /data 使用率 40 未过阈 → 不触发
    assert_eq!(st.pending["sym"].count(), 1);
    assert!(!st.pending.contains_key("syd"));
    // disk 无 path 时 = 任一盘最高使用率 → /home 90 过阈触发
    let mut st2 = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st2.rules = vec![sys_rule("syd", "disk", 80.0, 70.0)];
    st2.sample_sys(&sample, 0);
    assert_eq!(st2.pending["syd"].count(), 1);
    // 滞回：50% 触发 → 39%（< below 40）回 normal → 50% 再触发
    let mut st3 = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    let mut d3 = sys_rule("syd", "disk", 50.0, 40.0);
    d3.watch.path = PathBuf::from("/data");
    st3.rules = vec![d3];
    let disk_sample = |avail: u64| SysSample {
        cpu: 0.0,
        mem_percent: 0.0,
        disks: vec![(PathBuf::from("/data"), avail, 1000)],
    };
    st3.sample_sys(&disk_sample(500), 0); // 50% ≥ above → 触发
    assert_eq!(st3.pending["syd"].count(), 1);
    st3.sample_sys(&disk_sample(610), 1000); // 39% < below → 回 normal（不推）
    assert_eq!(st3.pending["syd"].count(), 1);
    st3.sample_sys(&disk_sample(500), 2000); // 50% 再过阈 → 第二次触发
    assert_eq!(st3.stats.sys_triggered, 2);
}

#[test]
fn disk_percent_longest_prefix_mount_resolution() {
    let sample = SysSample {
        cpu: 0.0,
        mem_percent: 0.0,
        disks: vec![
            (PathBuf::from("/data"), 250, 1000),     // 75%
            (PathBuf::from("/data/sub"), 500, 1000), // 50%
            (PathBuf::from("/home"), 100, 1000),     // 90%
        ],
    };
    // None = 任一盘最高
    assert_eq!(resolve_disk_percent(&sample, None), Some(90.0));
    // 最长前缀挂载点
    assert_eq!(
        resolve_disk_percent(&sample, Some(Path::new("/data/sub/x.txt"))),
        Some(50.0)
    );
    assert_eq!(
        resolve_disk_percent(&sample, Some(Path::new("/data/other.txt"))),
        Some(75.0)
    );
    // 无匹配挂载点 → None（本轮跳过）
    assert_eq!(
        resolve_disk_percent(&sample, Some(Path::new("/var/log/x"))),
        None
    );
}

#[tokio::test]
async fn estop_drops_multi_source_pending_and_release_recovers() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![
        rule_with("r1", "C:/logs", 0, 0, 0),
        wh_rule("wh1", "tk"),
        sys_rule("sy1", "cpu", 1.0, 0.5),
    ];
    let reader: ProcReaderFn = Arc::new(|_j, _o| {
        Box::pin(async {
            Ok(serde_json::json!({"chunk": "hit\n", "next_offset": 4u64, "running": false}))
        })
    });
    st.rules.push(proc_rule("pr1", 1, "hit", false));
    st.ingest(ev("C:/logs/a.txt", 0));
    st.ingest_webhook("tk", "payload", 0);
    st.sample_sys(
        &SysSample {
            cpu: 50.0,
            mem_percent: 0.0,
            disks: vec![],
        },
        0,
    );
    st.sample_procs(Some(&reader), 0).await;
    assert_eq!(st.pending.len(), 4);
    st.run_cycle(0, true, &|_, _| true); // 冻结 → 全源 pending 诚实丢弃
    assert!(st.pending.is_empty());
    assert_eq!(st.stats.dropped_estop, 4);
}

#[test]
fn snapshot_rule_view_detail_hides_webhook_token() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![
        wh_rule("wh1", "s3cret-token"),
        proc_rule("pr1", 7, "(?i)err", true),
        sys_rule("sy1", "mem", 90.0, 80.0),
    ];
    let snap = st.snapshot();
    let wh = snap.rules.iter().find(|r| r.id == "wh1").unwrap();
    assert_eq!(wh.kind, "webhook");
    assert!(!wh.detail.contains("s3cret-token"), "观测面不回显 token");
    let pr = snap.rules.iter().find(|r| r.id == "pr1").unwrap();
    assert!(pr.detail.contains("job #7"));
    assert!(pr.detail.contains("启动通知"));
    let sy = snap.rules.iter().find(|r| r.id == "sy1").unwrap();
    assert!(sy.detail.contains("mem"));
    assert!(sy.detail.contains("90%"));
}

#[test]
fn snapshot_rule_view_detail_fractional_threshold_not_rounded_to_zero() {
    // BUG-20261209-028：below 缺省（above≤10 取一半，如 above=1.0 → 0.5）
    // 此前被 `{v:.0}` 渲染成 "0%"——detail「回落 < 0%」暗示滞回永不回落，
    // 与引擎真值失真。显示面最小一位小数、整值去尾。
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    let mut r = sys_rule("sy1", "cpu", 1.0, 0.0);
    r.watch.below = None; // 缺省臂：above/2 = 0.5
    st.rules = vec![r];
    let snap = st.snapshot();
    let sy = snap.rules.iter().find(|r| r.id == "sy1").unwrap();
    assert!(
        sy.detail.contains("≥ 1%"),
        "整值 above 去尾显示: {}",
        sy.detail
    );
    assert!(
        sy.detail.contains("回落 < 0.5%"),
        "缺省 below 0.5 不得被整值化: {}",
        sy.detail
    );
    assert!(!sy.detail.contains("< 0%"), "禁止 0.5 → 0 失真");
}

#[test]
fn fmt_pct_trims_integral_tail_and_keeps_fraction() {
    use super::fmt_pct;
    assert_eq!(fmt_pct(1.0), "1");
    assert_eq!(fmt_pct(90.0), "90");
    assert_eq!(fmt_pct(0.5), "0.5");
    assert_eq!(fmt_pct(20.0), "20");
    assert_eq!(fmt_pct(69.7), "69.7");
    assert_eq!(fmt_pct(26.9), "26.9");
}

#[tokio::test]
async fn reload_reconciles_proc_offset_and_sys_firing_state() {
    use crate::rules::save_rules;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    save_rules(&path, &[proc_rule("pr1", 7, "err", false)]).unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.load_rules(&path);
    // 采样推进 offset
    let reader: ProcReaderFn = Arc::new(|_j, o| {
        Box::pin(async move {
            Ok(serde_json::json!({
                "chunk": "x\n", "next_offset": o + 2u64, "running": true
            }))
        })
    });
    st.sample_procs(Some(&reader), 0).await;
    assert_eq!(st.proc_state["pr1"].offset, 2);
    // 同 watch 段热重载 → offset 保留（不重扫历史）。内容比对不赌钟
    // （BUG-20261104-359 族）：sleep 推 mtime 形态撤除；重写改 prompt 制造
    // 真实内容变化（不触碰 proc 对账键 job_id/pattern），同内容重写=不重载。
    let mut rewritten = proc_rule("pr1", 7, "err", false);
    rewritten.deliver.prompt = "变更后的投递模板 #{line}".to_string();
    save_rules(&path, &[rewritten]).unwrap();
    assert!(st.check_reload(&path));
    assert_eq!(st.proc_state["pr1"].offset, 2, "watch 段未变 offset 不回退");
    // pattern 变更 → 状态丢弃（新 offset 从 0 重扫）
    save_rules(&path, &[proc_rule("pr1", 7, "err|warn", false)]).unwrap();
    assert!(st.check_reload(&path));
    assert!(!st.proc_state.contains_key("pr1"));
}

/// BUG-20261221-058 回归锁：proc 热重载对账必须比 job_id——offset/tail/
/// seen_running 锚定在「同一个后台任务的输出流」上，同 id 同 pattern 换
/// job_id 时旧任务坐标搬进新任务 = 新任务头部输出被旧 offset 静默跳过
/// （漏报）+ 旧残段 tail 拼进新任务首行（假阳/假阴）+ seen_running 压掉
/// 新任务启动通知。job_id 变更必须整状态丢弃（新任务从 0 重扫）。
#[tokio::test]
async fn reload_proc_job_id_change_drops_state_fresh_rescan() {
    use crate::rules::save_rules;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    save_rules(&path, &[proc_rule("pr1", 7, "err", true)]).unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.load_rules(&path);
    // 采样推进 offset + 置 seen_running（notify_start=true + running=true）
    let reader: ProcReaderFn = Arc::new(|_j, o| {
        Box::pin(async move {
            Ok(serde_json::json!({
                "chunk": "half-li", "next_offset": o + 7u64, "running": true
            }))
        })
    });
    st.sample_procs(Some(&reader), 0).await;
    assert_eq!(st.proc_state["pr1"].offset, 7);
    assert_eq!(st.proc_state["pr1"].tail, "half-li");
    assert!(st.proc_state["pr1"].seen_running);
    // 同 id 同 pattern 换 job_id（7→9）→ 状态必须整丢弃（不能把 job 7 的
    // offset/tail/seen_running 搬进 job 9）
    save_rules(&path, &[proc_rule("pr1", 9, "err", false)]).unwrap();
    assert!(st.check_reload(&path));
    assert!(
        !st.proc_state.contains_key("pr1"),
        "job_id 变更必须丢弃采样状态（旧坐标属于旧任务的输出流）"
    );
    // 新状态惰性重建后 offset 从 0（新任务全量重扫，诚实不漏）
    st.sample_procs(Some(&reader), 1000).await;
    assert_eq!(st.proc_state["pr1"].offset, 7, "新任务坐标必须从 0 起算");
}

// ── 事件源扩展 P2：probe 探测源 ──────────────────────────────────────

fn probe_rule(id: &str, probe_type: &str, target: &str, interval: u64, timeout: u64) -> EventRule {
    EventRule {
        id: id.to_string(),
        watch: WatchSpec {
            kind: "probe".to_string(),
            probe_type: Some(probe_type.to_string()),
            target: Some(target.to_string()),
            interval_secs: Some(interval),
            timeout_secs: Some(timeout),
            ..Default::default()
        },
        deliver: DeliverSpec {
            session_key: "agent:main:session:t".to_string(),
            prompt: "{payload}".to_string(),
            cooldown_secs: None,
            merge_window_secs: None,
            max_per_hour: None,
            enabled: None,
        },
    }
}

fn outcome(rule_id: &str, generation: u64, up: bool, detail: &str) -> ProbeOutcome {
    ProbeOutcome {
        rule_id: rule_id.to_string(),
        generation,
        up,
        detail: detail.to_string(),
    }
}

#[test]
fn probe_baseline_silent_then_flip_triggers_and_recovers() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![probe_rule("pb1", "tcp", "127.0.0.1:1", 60, 5)];
    // 惰性建状态（代次 1；probe_checks 只建状态不排程——0 距 60s 间隔远未到期）
    let reqs = st.probe_checks(0, false);
    assert!(reqs.is_empty(), "0 时刻未到期，只落状态");
    assert_eq!(st.probe_state["pb1"].generation, 1);
    // 首探只定基态（DOWN），不触发
    st.apply_probe(outcome("pb1", 1, false, "连接失败"), 1000);
    assert!(st.pending.is_empty());
    assert_eq!(st.stats.probe_flips, 0);
    // 同态心跳静默
    st.apply_probe(outcome("pb1", 1, false, "连接失败"), 2000);
    assert_eq!(st.stats.probe_flips, 0);
    // 翻转 DOWN → UP：触发 + payload 带方向与判定依据
    st.apply_probe(outcome("pb1", 1, true, "连接成功"), 3000);
    assert_eq!(st.stats.probe_flips, 1);
    let payloads = st.pending["pb1"].paths();
    assert_eq!(payloads.len(), 1);
    assert!(payloads[0].contains("DOWN → UP"), "got: {}", payloads[0]);
    assert!(payloads[0].contains("连接成功"));
    // 同态静默
    st.apply_probe(outcome("pb1", 1, true, "连接成功"), 4000);
    assert_eq!(st.stats.probe_flips, 1);
    // 回落 UP → DOWN 再触发
    st.apply_probe(outcome("pb1", 1, false, "超时（5s）"), 5000);
    assert_eq!(st.stats.probe_flips, 2);
    assert!(st.pending["pb1"].paths()[1].contains("UP → DOWN"));
}

#[test]
fn probe_checks_respect_interval_freeze_and_enabled() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    let mut off = probe_rule("pboff", "tcp", "127.0.0.1:1", 60, 5);
    off.deliver.enabled = Some(false);
    st.rules = vec![
        probe_rule("pb1", "http", "https://a.example.com/h", 60, 10),
        off,
    ];
    // 冻结：排程暂停（状态不建，release 后重新惰性初始化）
    assert!(st.probe_checks(10_000_000, true).is_empty());
    assert!(st.probe_state.is_empty());
    // release 后首排程：last_ms=0 → 立即出发；disabled 规则不排
    let reqs = st.probe_checks(10_000_000, false);
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].rule_id, "pb1");
    assert_eq!(reqs[0].generation, 1, "首个状态代次从 1 起");
    assert_eq!(reqs[0].probe_type, "http");
    assert_eq!(reqs[0].timeout_secs, 10);
    // 周期内不重排
    assert!(st.probe_checks(10_000_000 + 30_000, false).is_empty());
    // interval 到期 → 再排（同代次——target 未变）
    let reqs = st.probe_checks(10_000_000 + 60_000, false);
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].generation, 1);
}

#[test]
fn probe_stale_generation_and_missing_rule_dropped() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![probe_rule("pb1", "tcp", "127.0.0.1:1", 60, 5)];
    let reqs = st.probe_checks(10_000_000, false);
    assert_eq!(reqs[0].generation, 1);
    // 基态 UP 落账
    st.apply_probe(outcome("pb1", 1, true, "连接成功"), 10_000_000);
    // 旧代次（0）在途结果 → 丢弃，基态不被打翻（防旧目标迟到结果串台）
    st.apply_probe(outcome("pb1", 0, false, "迟到的旧目标结果"), 11_000_000);
    assert_eq!(st.probe_state["pb1"].up, Some(true));
    assert_eq!(st.stats.probe_flips, 0);
    // 规则消失（热重载删除）→ 结果丢弃
    st.apply_probe(outcome("gone", 1, true, "x"), 11_000_000);
    assert!(!st.pending.contains_key("gone"));
}

#[tokio::test]
async fn tcp_probe_hits_real_listener_and_refused_port_reports_down() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (up, detail) = tcp_probe(&addr.to_string(), 5).await;
    assert!(up, "真监听端口必须 up，detail: {detail}");
    assert_eq!(detail, "连接成功");
    // 关掉监听（拒连）→ down 带根因
    drop(listener);
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let (up, detail) = tcp_probe(&addr.to_string(), 5).await;
    assert!(!up);
    assert!(detail.contains("连接失败"), "detail: {detail}");
}

#[tokio::test]
async fn http_probe_parses_status_and_reports_root_cause_on_failure() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let client = reqwest::Client::new();
    // 200 → up + "HTTP 200 OK"
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let _ = sock
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await;
    });
    let (up, detail) = http_probe(&client, &format!("http://{addr}/health"), 5).await;
    assert!(up, "detail: {detail}");
    assert!(detail.contains("200"));
    server.await.unwrap();
    // 500 → down（非 2xx）
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await;
        let _ = sock
            .write_all(
                b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\
                  Connection: close\r\n\r\n",
            )
            .await;
    });
    let (up, detail) = http_probe(&client, &format!("http://{addr}/"), 5).await;
    assert!(!up, "非 2xx 必须 down");
    assert!(detail.contains("500"), "detail: {detail}");
    server.await.unwrap();
    // 拒连 → down 带根因
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead = listener.local_addr().unwrap();
    drop(listener);
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let (up, detail) = http_probe(&client, &format!("http://{dead}/"), 5).await;
    assert!(!up);
    assert!(detail.contains("请求失败"), "detail: {detail}");
}

#[tokio::test]
async fn http_probe_timeout_reports_honest_detail() {
    let client = reqwest::Client::new();
    // accept 后永不回包 → per-request timeout 兜底
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (_sock, _) = listener.accept().await.unwrap();
        // 故意不读不写，挂住连接
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    });
    let (up, detail) = http_probe(&client, &format!("http://{addr}/"), 1).await;
    assert!(!up);
    assert!(detail.contains("超时（1s）"), "detail: {detail}");
    server.abort();
}

#[cfg(windows)]
#[tokio::test]
async fn command_probe_exit_code_semantics() {
    let (up, detail) = command_probe("cmd /c exit 0", 10, None).await;
    assert!(up, "退出码 0 必须 up，detail: {detail}");
    let (up, detail) = command_probe("cmd /c exit 3", 10, None).await;
    assert!(!up);
    assert!(detail.contains("退出码 3"), "detail: {detail}");
    // 启动失败（程序不存在）= down
    let (up, detail) = command_probe("definitely-not-a-real-program-xyz", 10, None).await;
    assert!(!up);
    assert!(detail.contains("启动失败"), "detail: {detail}");
}

#[cfg(not(windows))]
#[tokio::test]
async fn command_probe_exit_code_semantics() {
    let (up, detail) = command_probe("true", 10, None).await;
    assert!(up, "detail: {detail}");
    let (up, _detail) = command_probe("false", 10, None).await;
    assert!(!up, "false(1) 必须 down");
    let (up, detail) = command_probe("definitely-not-a-real-program-xyz", 10, None).await;
    assert!(!up);
    assert!(detail.contains("启动失败"), "detail: {detail}");
}

#[tokio::test]
async fn run_probe_unknown_probe_type_sends_nothing() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    run_probe(
        ProbeRequest {
            rule_id: "pb".to_string(),
            generation: 1,
            probe_type: "icmp".to_string(),
            target: "a".to_string(),
            timeout_secs: 1,
        },
        reqwest::Client::new(),
        tx,
        None,
    )
    .await;
    // 未知类型：防御分支静默返回——channel 关闭且无缓冲消息 = Ok(None)
    let got = tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv()).await;
    assert!(
        matches!(got, Ok(None)),
        "未知 probe_type 不得产生结果，got: {got:?}"
    );
}

#[tokio::test]
async fn pump_probe_flip_delivers_payload_end_to_end() {
    // 真监听端点：基线 UP → 关监听翻转 DOWN → 全链投递。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let rules_path = dir.path().join("events.json");
    let mut r = probe_rule("pb1", "tcp", &addr.to_string(), 5, 5);
    // merge=0（翻转即投）+ cooldown=0——泵 tick 与测试线程共享 current_thread
    // runtime，探测检查粒度（4 tick）在争用下可被拉长到 ~1.4s；默认 5s 合并窗
    // 会把投递顶出测试预算（与 webhook 泵测试同解法）。
    r.deliver.merge_window_secs = Some(0);
    r.deliver.cooldown_secs = Some(0);
    crate::rules::save_rules(&rules_path, &[r]).unwrap();
    let (hits, contents, inj) = ok_injector();
    let injector: InjectorFn = Arc::new(inj);
    let mgr = EventWatchManager::new(rules_path, injector, Arc::new(|| false));
    let snap = mgr.snapshot_handle();
    let handle = mgr.start();
    // 首探（~1s 检查粒度内）定基态 UP，不投递；2s 后关监听翻转 DOWN。
    tokio::time::sleep(std::time::Duration::from_millis(2000)).await;
    drop(listener);
    // 翻转探测在 interval（5s）+ 检查粒度（1s）内出发 → 投递含方向与根因。
    let mut delivered = false;
    for _ in 0..40 {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        if contents
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains("UP → DOWN") && c.contains("[事件:pb1]"))
        {
            delivered = true;
            break;
        }
    }
    let s = snap.read();
    assert!(
        delivered,
        "翻转必须全链投递；contents: {:?}; stats: {:?}; rules: {:?}; pending: {:?}",
        contents.lock().unwrap(),
        s.stats,
        s.rules,
        s.pending
    );
    assert!(hits.load(Ordering::SeqCst) >= 1);
    handle.abort();
}

// ── 事件源扩展 P3：fs content_pattern ────────────────────────────────

fn content_rule(id: &str, root: &std::path::Path, pattern: &str) -> EventRule {
    EventRule {
        id: id.to_string(),
        watch: WatchSpec {
            kind: "fs".to_string(),
            path: root.to_path_buf(),
            content_pattern: Some(pattern.to_string()),
            ..Default::default()
        },
        deliver: DeliverSpec {
            session_key: "agent:main:session:t".to_string(),
            prompt: "日志命中：{paths}（{count}）".to_string(),
            cooldown_secs: None,
            merge_window_secs: None,
            max_per_hour: None,
            enabled: None,
        },
    }
}

fn append_line(file: &std::path::Path, line: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new().append(true).open(file).unwrap();
    writeln!(f, "{line}").unwrap();
}

#[test]
fn content_matching_line_triggers_and_non_matching_is_silent() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.log");
    std::fs::write(&file, "startup ok\nall systems normal\n").unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![content_rule("c1", dir.path(), "(?i)fatal|panic")];
    let ev_path = file.to_string_lossy().to_string();
    // 首见：基线窗（尾部 64KB）无命中 → 不触发
    st.ingest(ev(&ev_path, 1000));
    assert!(st.pending.is_empty());
    // 追加命中行 → 触发
    append_line(&file, "FATAL: core dumped");
    st.ingest(ev(&ev_path, 2000));
    assert_eq!(st.pending["c1"].count(), 1);
    // 追加不命中行 → 静默
    append_line(&file, "recovered");
    st.ingest(ev(&ev_path, 3000));
    assert_eq!(st.pending["c1"].count(), 1);
    assert!(
        st.content_state["c1"].offsets.contains_key(&file),
        "坐标已落账"
    );
}

#[test]
fn content_partial_line_waits_for_newline_then_matches_joined() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.log");
    std::fs::write(&file, "ERR").unwrap(); // 半行（无换行）
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![content_rule("c1", dir.path(), "ERROR")];
    let ev_path = file.to_string_lossy().to_string();
    // 基线窗无行边界 → 坐标停窗起点，不消费不触发（残段留给下次拼接）
    st.ingest(ev(&ev_path, 1000));
    assert!(st.pending.is_empty());
    assert_eq!(st.content_state["c1"].offsets.get(&file), Some(&0));
    // 续写补全换行 → 拼接命中
    append_line(&file, "OR boot failed"); // "ERR" + "OR boot failed\n"
    st.ingest(ev(&ev_path, 2000));
    assert_eq!(st.pending["c1"].count(), 1, "跨事件拼接的行必须命中");
}

#[test]
fn content_truncation_rebaselines_without_replaying_old_history() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.log");
    std::fs::write(&file, "old run ERROR\n").unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![content_rule("c1", dir.path(), "ERROR")];
    let ev_path = file.to_string_lossy().to_string();
    st.ingest(ev(&ev_path, 1000));
    assert_eq!(st.pending["c1"].count(), 1, "首见基线窗命中照常触发");
    assert!(st.content_state["c1"].offsets[&file] > 0);
    // 截断（日志轮转）→ 重新基线，不触发（新内容无命中）
    std::fs::write(&file, "new run\n").unwrap();
    st.ingest(ev(&ev_path, 2000));
    assert_eq!(st.pending["c1"].count(), 1);
    // 截断后追加命中行 → 正常触发
    append_line(&file, "ERROR again");
    st.ingest(ev(&ev_path, 3000));
    assert_eq!(st.pending["c1"].count(), 2);
}

#[test]
fn content_binary_nul_advances_offset_without_trigger() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("dump.bin");
    std::fs::write(&file, b"\x00\x01\x02panic\x00\xff").unwrap(); // 含 NUL + 命中形态
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![content_rule("c1", dir.path(), "panic")];
    let ev_path = file.to_string_lossy().to_string();
    // 二进制（NUL）跳过：不触发但坐标推进（不反复读同一段）
    st.ingest(ev(&ev_path, 1000));
    assert!(st.pending.is_empty());
    assert_eq!(
        st.content_state["c1"].offsets.get(&file),
        Some(&10),
        "坐标推进到段末（\\x00\\x01\\x02 panic \\x00\\xff = 10 字节）"
    );
    // 追加文本命中行 → 正常触发（skip 不影响后续增量）
    append_line(&file, "panic real");
    st.ingest(ev(&ev_path, 2000));
    assert_eq!(st.pending["c1"].count(), 1);
}

#[test]
fn content_offsets_table_bounded_by_cap() {
    // BUG-20261215-020 回归锁：offsets 逐路径坐标表此前无界增长（每见过
    // 路径一条、从不修剪——长期驻留进程慢泄漏）。容量闸 4096：满容遇新
    // 路径 = 整表清空再插（MergeBuffer last_seen whole-clear 同款语义）。
    // 断言用字面量 4096——红证时旧实现无容量闸，表涨到迭代总数直接红。
    // 注意：路径必须真实存在（fs_content_passes 对不可读路径 metadata
    // 早退不落坐标——红证第一版用合成路径翻车实录：表恒空，红因错位）。
    let dir = tempfile::tempdir().unwrap();
    let total = 4200usize; // > 容量闸 4096
    for i in 0..total {
        std::fs::write(dir.path().join(format!("synthetic-{i}.log")), "").unwrap();
    }
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![content_rule("c1", dir.path(), "ERROR")];
    let first = dir.path().join("synthetic-0.log");
    for i in 0..total {
        let p = dir.path().join(format!("synthetic-{i}.log"));
        // 空文件基线臂：返回 false（无命中），但坐标照常落账
        let _ = st.fs_content_passes("c1", "ERROR", &p);
    }
    let offsets = &st.content_state["c1"].offsets;
    assert!(
        offsets.len() <= 4096,
        "坐标表必须有界（got {}，cap 4096）",
        offsets.len()
    );
    assert!(
        !offsets.contains_key(&first),
        "清空语义：最早路径坐标随整表清空丢弃（下次事件重新基线）"
    );
    let last = dir.path().join(format!("synthetic-{}.log", total - 1));
    assert!(offsets.contains_key(&last), "最新路径坐标在场");
}

#[test]
fn content_read_failure_is_one_time_warn_without_trigger() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.log");
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![content_rule("c1", dir.path(), "ERROR")];
    let ev_path = missing.to_string_lossy().to_string();
    st.ingest(ev(&ev_path, 1000));
    st.ingest(ev(&ev_path, 2000));
    assert!(st.pending.is_empty());
    assert!(st.content_warned.contains("c1"), "一次性 warn 落账");
    assert_eq!(st.stats.delivered_events, 0);
}

#[test]
fn content_gate_scopes_to_own_rule_only() {
    // 同一路径两条 fs 规则：一条带 content_pattern（不命中），一条不带
    // （纯路径变化触发）——互不牵连。
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.log");
    std::fs::write(&file, "calm line\n").unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![
        content_rule("c1", dir.path(), "FATAL"),
        rule("plain", dir.path().to_str().unwrap()),
    ];
    let ev_path = file.to_string_lossy().to_string();
    st.ingest(ev(&ev_path, 1000));
    assert!(!st.pending.contains_key("c1"), "content 不命中 → 不触发");
    assert!(st.pending.contains_key("plain"), "无过滤规则照常触发");
}

#[tokio::test]
async fn reload_carries_content_offset_and_probe_baseline_drops_on_change() {
    use crate::rules::save_rules;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.json");
    let file = dir.path().join("app.log");
    std::fs::write(&file, "hello ERROR\n").unwrap();
    let mut cr = content_rule("c1", dir.path(), "ERROR");
    let mut pr = probe_rule("pb1", "tcp", "127.0.0.1:1", 60, 5);
    save_rules(&path, &[cr.clone(), pr.clone()]).unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.load_rules(&path);
    // drive：content offset 落账 + probe 基态落账
    let ev_path = file.to_string_lossy().to_string();
    st.ingest(ev(&ev_path, 1000));
    assert_eq!(
        st.content_state["c1"].offsets.get(&file),
        Some(&12),
        "\"hello ERROR\\n\" = 12 字节全消费"
    );
    let reqs = st.probe_checks(10_000_000, false);
    assert_eq!(reqs[0].generation, 1);
    st.apply_probe(outcome("pb1", 1, true, "连接成功"), 10_000_000);
    assert_eq!(st.probe_state["pb1"].up, Some(true));
    // 同 watch 段热重载（改 deliver prompt）→ 两态全保留（内容比对不赌钟，
    // BUG-20261104-359 族：sleep 推 mtime 形态撤除）
    cr.deliver.prompt = "改了模板：{paths}".to_string();
    pr.deliver.prompt = "改了模板：{payload}".to_string();
    save_rules(&path, &[cr.clone(), pr.clone()]).unwrap();
    assert!(st.check_reload(&path));
    assert_eq!(st.content_state["c1"].offsets.get(&file), Some(&12));
    assert_eq!(st.probe_state["pb1"].up, Some(true));
    assert_eq!(st.probe_state["pb1"].generation, 1, "target 未变代次不推进");
    // content_pattern 变更 → offset 保留（坐标与 pattern 无关）、正则换新
    cr.watch.content_pattern = Some("panic".to_string());
    save_rules(&path, &[cr.clone(), pr.clone()]).unwrap();
    assert!(st.check_reload(&path));
    assert_eq!(st.content_state["c1"].offsets.get(&file), Some(&12));
    assert_eq!(st.content_state["c1"].regex.as_str(), "panic", "滤网换新");
    // probe target 变更 → 基态丢弃 + 代次推进（旧目标在途回结果按代次丢）
    pr.watch.target = Some("127.0.0.1:2".to_string());
    save_rules(&path, &[cr, pr]).unwrap();
    assert!(st.check_reload(&path));
    assert!(!st.probe_state.contains_key("pb1"), "目标变更重新定基态");
    let reqs = st.probe_checks(20_000_000, false);
    assert_eq!(
        reqs[0].generation, 2,
        "新目标新代次——旧目标迟到结果按代次丢弃"
    );
}

// ── 补钉：content 基线窗历史命中「一次性」语义 ────────────────────────

#[test]
fn content_baseline_history_match_triggers_once_and_does_not_replay() {
    // 语义锚点（基线窗匹配的代价面，刻意钉死防将来误改）：规则安装前已在
    // 盘且历史内容命中的文件——首个变更事件的基线窗命中触发**一次**（这是
    // 「新文件首行命中立即可用」的对价）；此后坐标已越过基线段，新增不命中
    // 行不得重放历史命中（防基线语义退化成「历史一直命中=一直触发」）。
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.log");
    std::fs::write(&file, "old panic last week\nmore old panic\n").unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![content_rule("c1", dir.path(), "panic")];
    let ev_path = file.to_string_lossy().to_string();
    // 首见：基线窗（尾部 64KB）含历史命中行 → 触发一次（合并计数 = 1 事件）
    st.ingest(ev(&ev_path, 1000));
    assert_eq!(st.pending["c1"].count(), 1, "历史命中随基线窗触发一次");
    // 新增不命中行：坐标已越过基线段 → 不得重放历史
    append_line(&file, "recovered ok");
    st.ingest(ev(&ev_path, 2000));
    assert_eq!(st.pending["c1"].count(), 1, "历史命中不得重放");
    // 新增命中行：正常触发
    append_line(&file, "panic again");
    st.ingest(ev(&ev_path, 3000));
    assert_eq!(st.pending["c1"].count(), 2);
}

// ── sys 当前值展示面（events.status sys_current）─────────────────────

#[tokio::test]
async fn pump_sys_sampling_exposes_sys_current_and_snapshot_carries_it() {
    // 泵级真采样：sys 规则在场 → 懒闸开（2s 采样粒度）→ last_sys 覆写 →
    // snapshot.sys_current 透传。触发面用 mem above=1（任何已启动系统的
    // 内存使用率恒 >1%，首采样必过阈）保持确定性——旧用例的 above=0/
    // below=-1 退化形态（恒触发 + 永不回落）恰是 BUG-20261121-033 收口的
    // 不变量违例，加载期已被剔除，不可再作锚。
    let dir = tempfile::tempdir().unwrap();
    let rules_path = dir.path().join("events.json");
    let mut r = sys_rule("sy1", "mem", 1.0, 0.5);
    r.deliver.merge_window_secs = Some(0);
    r.deliver.cooldown_secs = Some(0);
    crate::rules::save_rules(&rules_path, &[r]).unwrap();
    let (hits, contents, inj) = ok_injector();
    let injector: InjectorFn = Arc::new(inj);
    let mgr = EventWatchManager::new(rules_path, injector, Arc::new(|| false));
    let snap = mgr.snapshot_handle();
    assert!(
        snap.read().sys_current.is_none(),
        "首采样前快照 sys_current = None（懒闸语义）"
    );
    let handle = mgr.start();
    // 采样周期 2s + 规则装载 ≤250ms；8s 预算足够最坏时序。
    let mut sampled = false;
    for _ in 0..32 {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        let s = snap.read();
        if let Some(cur) = &s.sys_current {
            sampled = true;
            assert!(
                cur.cpu >= 0.0 && cur.mem_percent >= 0.0,
                "采样值非法: cpu={} mem={}",
                cur.cpu,
                cur.mem_percent
            );
            assert!(
                !cur.disks.is_empty(),
                "盘列表不得为空（sysinfo 至少一块盘）"
            );
            for d in &cur.disks {
                assert!(
                    (0.0..=100.0).contains(&d.used_percent),
                    "盘使用率越界: {} {}",
                    d.mount,
                    d.used_percent
                );
            }
            break;
        }
    }
    assert!(
        sampled,
        "8s 内必须出现 sys_current 快照；stats: {:?}",
        snap.read().stats
    );
    assert!(
        hits.load(Ordering::SeqCst) >= 1,
        "mem above=1 规则必须触发投递（任何真实系统首采样必过阈）；contents: {:?}",
        contents.lock().unwrap()
    );
    handle.abort();
}

// ── 进程终态令牌（BUG-20261115-023 家族纪律；DI 形态同 nemesis-web
//    uploads/snooze sweeper，BUG-20261119-208）：泵是常驻 timer-park 循环
//    （select interval tick），cancel 后必须确定性退出、排空窗内不采样不
//    注入。局部令牌（shutdown_tests 纪律：CancellationToken 无复位，全局
//    令牌测试绝不可 cancel）。timeout(5s) 是活锁兜底——旧行为（无令牌
//    消费面）下两则都会 timeout FAIL（红证形态）。

#[tokio::test]
async fn pump_pre_cancelled_exits_immediately() {
    let token = tokio_util::sync::CancellationToken::new();
    token.cancel(); // 预取消：spawn 前已终态 → 前置 is_cancelled 零工作退出
    let mgr = EventWatchManager::new(
        PathBuf::from("unused.json"),
        Arc::new(|_, _| false),
        Arc::new(|| false),
    )
    .with_terminal_token(token);
    let handle = mgr.start();
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("预取消后泵必须立即退出（不重新 park timer）")
        .unwrap();
}

#[tokio::test]
async fn pump_cancel_during_park_exits_promptly() {
    let token = tokio_util::sync::CancellationToken::new();
    let mgr = EventWatchManager::new(
        PathBuf::from("unused.json"),
        Arc::new(|_, _| false),
        Arc::new(|| false),
    )
    .with_terminal_token(token.clone());
    let handle = mgr.start();
    // 泵已 park 在 select（tick/rx 臂）上 → cancel 后令牌臂胜出即退。
    token.cancel();
    tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("cancel 后泵必须及时退出（令牌臂优先于 tick）")
        .unwrap();
}

// ---------------------------------------------------------------------------
// BUG-20261123-037：command 探测 cwd 锚点。Some(dir) → 子进程 cwd = dir
// （marker 落 dir）；None → 继承父进程 cwd（旧行为）。探针用 PATH 解析
// 的 cmd/sh 写 marker——绕开裸文件名可执行搜索的平台歧义，证明语义是
// 「子进程 cwd 正确」。
// -------------------------------------------------------------------------

#[cfg(windows)]
#[tokio::test]
async fn command_probe_cwd_anchor_child_cwd_is_anchored_dir() {
    let dir = tempfile::tempdir().unwrap();
    let marker = "probe_cwd_anchor_marker.txt";
    // cmd 的 `cd` 恒退出码 0（up）——用 marker 文件落锚定目录证明 cwd。
    let (up, detail) = command_probe(&format!("cmd /C cd>{marker}"), 10, Some(dir.path())).await;
    assert!(up, "cd 恒 0 必须 up，detail: {detail}");
    let printed = tokio::fs::read_to_string(dir.path().join(marker))
        .await
        .expect("marker 必须落在锚定目录（cwd 锚定生效）");
    let tail = dir.path().file_name().unwrap().to_string_lossy();
    assert!(
        printed.trim().ends_with(tail.as_ref()),
        "子进程 cd 回显尾部必须 = 锚定目录尾部组件（{tail}），got: {:?}",
        printed.trim()
    );
}

#[cfg(not(windows))]
#[tokio::test]
async fn command_probe_cwd_anchor_child_cwd_is_anchored_dir() {
    let dir = tempfile::tempdir().unwrap();
    let marker = "probe_cwd_anchor_marker.txt";
    // command_probe 契约（manager.rs）：按空白切 program+args，不经 shell
    // （引号/重定向形态不支持）。`sh -c '...'` 拆分后引号不闭合 → sh 语法
    // 错误退出码 2，属测试自身的契约违例。`touch`/`test -f` 均无引号无
    // 重定向、split 安全：touch 在子进程 cwd 落文件，落点必须在锚定目录。
    let (up, detail) = command_probe(&format!("touch {marker}"), 10, Some(dir.path())).await;
    assert!(up, "touch 恒 0 必须 up，detail: {detail}");
    tokio::fs::metadata(dir.path().join(marker))
        .await
        .expect("marker 必须落在锚定目录（cwd 锚定生效）");
    let (up, detail) = command_probe(&format!("test -f {marker}"), 10, Some(dir.path())).await;
    assert!(
        up,
        "marker 已写进锚定目录，cwd 锚定的 test -f 必须 up，detail: {detail}"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn command_probe_cwd_none_inherits_parent_process_cwd() {
    // None = 旧行为：marker 落父进程 cwd（测试二进制目录），断言在位后即删。
    let marker = format!("probe_cwd_none_marker_{}.txt", std::process::id());
    let (up, detail) = command_probe(&format!("cmd /C cd>{marker}"), 10, None).await;
    assert!(up, "cd 恒 0 必须 up，detail: {detail}");
    let parent_cwd = std::env::current_dir().unwrap();
    let printed = tokio::fs::read_to_string(parent_cwd.join(&marker))
        .await
        .expect("None = 旧行为：marker 必须落在父进程 cwd");
    let tail = parent_cwd.file_name().unwrap().to_string_lossy();
    assert!(
        printed.trim().ends_with(tail.as_ref()),
        "cd 回显尾部必须 = 父进程 cwd 尾部组件（{tail}），got: {:?}",
        printed.trim()
    );
    let _ = std::fs::remove_file(parent_cwd.join(&marker));
}

#[cfg(not(windows))]
#[tokio::test]
async fn command_probe_cwd_none_inherits_parent_process_cwd() {
    let marker = format!("probe_cwd_none_marker_{}.txt", std::process::id());
    // 同上：契约按空白切、不经 shell，引号/重定向形态不支持。touch 无引号
    // 无重定向、split 安全：None 时子进程 cwd = 父进程 cwd，故 marker 必须
    // 落在父进程 cwd（落点即证明，无需回显内容）。
    let (up, detail) = command_probe(&format!("touch {marker}"), 10, None).await;
    assert!(up, "touch 恒 0 必须 up，detail: {detail}");
    let parent_cwd = std::env::current_dir().unwrap();
    tokio::fs::metadata(parent_cwd.join(&marker))
        .await
        .expect("None = 旧行为：marker 必须落在父进程 cwd");
    let _ = std::fs::remove_file(parent_cwd.join(&marker));
}

// ---- BUG-20261125-061：probe client 重定向策略（行为级回归锁） ----
//
// probe 目标是运维配置的监控 URL，凭据内嵌 path/query 形态常见（
// healthchecks.io /ping/<uuid>、uptime-kuma /api/push/<token>）。防线的
// 裁决语义由 nemesis-utils::http_redirect 决策纯函数测试钉死；这里在
// 行为层（真实 HTTP 往返，loopback 双监听）钉住消费面挂线：
// `probe_http_client()` 构造的 client 必须跨源 stop（原 URL 连同内嵌
// 凭据不出站）、同源 follow（http→https 同主机不断链）。若回归摘掉
// `.redirect(no_cross_host_redirect_policy())`（reqwest 默认 = 跨源也
// 跟随、URL 原样带去目标主机），跨源测试当轮红。

/// 读一次 HTTP 请求（请求头 < 2KB，一段 read 足够）并写出响应，
/// 返回收到的请求原文。
async fn serve_one(listener: &tokio::net::TcpListener, response: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut sock, _) = listener.accept().await.expect("accept");
    let mut buf = [0u8; 2048];
    let n = AsyncReadExt::read(&mut sock, &mut buf).await.unwrap_or(0);
    AsyncWriteExt::write_all(&mut sock, response.as_bytes())
        .await
        .expect("write response");
    String::from_utf8_lossy(&buf[..n]).to_string()
}

/// 跨源 302 必须终停：3xx 透传 → 探测诚实报 down（detail 带 302），
/// 第二跳主机不得收到任何请求（URL 内嵌凭据 `/ping/SECRET` 不出站——
/// reqwest 默认策略会带着原 URL 跟随）。
#[tokio::test]
async fn probe_client_stops_cross_host_redirect() {
    let l_a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let l_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port_b = l_b.local_addr().unwrap().port();
    let url_a = format!(
        "http://127.0.0.1:{}/ping/SECRET-uuid-token",
        l_a.local_addr().unwrap().port()
    );

    // 第一跳哨兵：断言首跳请求确实带着内嵌凭据路径（证明泄漏类真实存在）。
    let hop_a = tokio::spawn(async move {
        let target = format!("http://127.0.0.1:{port_b}/evil");
        let resp = format!(
            "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        serve_one(&l_a, &resp).await
    });
    // 第二跳哨兵：策略生效时永远等不到连接（500ms 超时 = 诚实通过）；
    // 策略漏挂时 reqwest 立即跟随，哨兵捕获带凭据 URL 的请求 → 断言红。
    let sentry_b = tokio::spawn(async move {
        let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        serve_one(&l_b, resp).await
    });

    let client = probe_http_client();
    let (up, detail) = http_probe(&client, &url_a, 5).await;
    assert!(
        !up,
        "跨源 302 透传为最终响应 → is_success()=false → 诚实报 down"
    );
    assert!(
        detail.contains("302"),
        "detail 必须带 HTTP 302 根因（翻转载荷可见），got: {detail}"
    );
    let first = hop_a.await.expect("first hop");
    assert!(
        first.contains("/ping/SECRET-uuid-token"),
        "首跳请求必须携带内嵌凭据路径（证明本防线的泄漏类真实），got: {first}"
    );
    let leaked = tokio::time::timeout(std::time::Duration::from_millis(500), sentry_b).await;
    if let Ok(Ok(second_hop_req)) = leaked {
        panic!(
            "BUG-20261125-061：跨源重定向把探测请求（含内嵌凭据 URL）带去了第三方主机，第二跳收到: {second_hop_req}"
        );
        // 超时/哨兵被丢 = 第二跳无连接 = 凭据未出站 ✓
    }
}

/// 同源 302 必须跟随：单监听两次 accept，第二跳命中同源新路径
/// （http→https 同主机等合规场景不断链——策略不是一刀切 Policy::none()）。
#[tokio::test]
async fn probe_client_follows_same_origin_redirect() {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}/ping/SECRET-uuid-token");

    let server = tokio::spawn(async move {
        let resp302 = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port}/real\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let first = serve_one(&l, &resp302).await;
        let resp200 = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        let second = serve_one(&l, resp200).await;
        (first, second)
    });

    let client = probe_http_client();
    let (up, detail) = http_probe(&client, &url, 5).await;
    assert!(up, "同源重定向必须跟随到 200 → up，detail: {detail}");
    let (first, second) = server.await.expect("server");
    assert!(
        first.contains("/ping/SECRET-uuid-token"),
        "首跳携带原始路径，got: {first}"
    );
    assert!(
        second.contains("/real"),
        "第二跳命中同源新路径，got: {second}"
    );
}

// ---------------------------------------------------------------------------
// 批 C：事件载荷全量落盘（记录账本）——交付消息带「完整载荷」行、闸裁决
// 落记录、写失败不阻塞交付、落盘关闭旧形态锚定。
// ---------------------------------------------------------------------------

/// 读规则目录下全部记录文件（按文件名排序 = seq 序）。gate 丢弃场景一次
/// flush 落一条——「先 delivered 后 dropped_*」的两 flush 场景恰两条。
fn read_records(root: &std::path::Path, rule_id: &str) -> Vec<crate::record::EventRecord> {
    let dir = root.join(rule_id);
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("records dir {:?} missing: {e}", dir))
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .collect();
    entries.sort();
    entries
        .into_iter()
        .map(|p| {
            let raw = std::fs::read_to_string(&p).unwrap();
            serde_json::from_str(&raw)
                .unwrap_or_else(|e| panic!("parse record {:?}: {e}\n{raw}", p))
        })
        .collect()
}

/// 读规则目录下唯一记录文件（测试辅助：单 flush 场景恰一条）。
fn read_sole_record(root: &std::path::Path, rule_id: &str) -> crate::record::EventRecord {
    let recs = read_records(root, rule_id);
    assert_eq!(recs.len(), 1, "expect exactly one record for {:?}", rule_id);
    recs.into_iter().next().unwrap()
}

#[test]
fn record_delivered_with_payload_line_and_full_file() {
    let logs = tempfile::tempdir().unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![rule_with("r1", "C:/logs", 0, 0, 0)];
    st.record_sink = crate::record::RecordSink::new(logs.path());
    st.ingest(ev("C:/logs/a.txt", 1000));
    st.ingest(ev("C:/logs/b.txt", 1100));
    let (hits, contents, inj) = ok_injector();
    st.run_cycle(1200, false, &inj);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    // 消息带「完整载荷」路径行
    let msg = contents.lock().unwrap()[0].clone();
    assert!(msg.starts_with("[事件:r1] "));
    assert!(msg.contains("完整载荷: "));
    // 记录文件：全量字段 + fs 去重条目 + gate_result=delivered
    let rec = read_sole_record(logs.path(), "r1");
    assert_eq!(rec.gate_result, crate::record::GateResult::Delivered);
    assert_eq!(rec.rule_id, "r1");
    assert_eq!(rec.kind, "fs");
    assert_eq!(rec.session_key, "agent:main:session:t");
    assert_eq!(rec.count, 2);
    assert_eq!(rec.extra.paths, vec!["C:/logs/a.txt", "C:/logs/b.txt"]);
    assert_eq!(rec.extra.omitted, 0);
    assert_eq!(rec.extra.job_id, None);
    assert!(rec.full_payload.contains("a.txt"));
    assert!(rec.full_payload.contains("b.txt"));
    // 消息里引用的路径 = 实际落盘路径
    let path_line = msg.lines().find(|l| l.starts_with("完整载荷: ")).unwrap();
    let referenced = path_line.strip_prefix("完整载荷: ").unwrap();
    assert!(
        std::path::Path::new(referenced).exists(),
        "referenced record exists: {referenced}"
    );
}

#[test]
fn record_gate_results_cooldown_hourly_global_each_leave_record() {
    // 闸 1：cooldown——首 flush delivered，尾随 flush dropped_cooldown
    let logs1 = tempfile::tempdir().unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![rule_with("rc", "C:/logs", 60, 0, 0)];
    st.record_sink = crate::record::RecordSink::new(logs1.path());
    st.ingest(ev("C:/logs/a.txt", 1000));
    {
        let (_, _, inj) = ok_injector();
        st.run_cycle(1000, false, &inj);
    }
    st.ingest(ev("C:/logs/b.txt", 1100));
    {
        let (_, _, inj) = ok_injector();
        st.run_cycle(1100, false, &inj);
    }
    let recs = read_records(logs1.path(), "rc");
    // 两次 flush 各落一条：首 flush Delivered + 尾随 flush DroppedCooldown
    assert_eq!(recs.len(), 2);
    assert_eq!(recs[0].gate_result, crate::record::GateResult::Delivered);
    assert_eq!(
        recs[1].gate_result,
        crate::record::GateResult::DroppedCooldown
    );
    assert_eq!(recs[1].summary, "变化 C:/logs/b.txt 共 1");

    // 闸 2：per-rule 小时窗——第一条 delivered，第二条 dropped_hourly
    let logs2 = tempfile::tempdir().unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![rule_with("rh", "C:/logs", 0, 0, 1)];
    st.record_sink = crate::record::RecordSink::new(logs2.path());
    st.ingest(ev("C:/logs/a.txt", 1000));
    {
        let (_, _, inj) = ok_injector();
        st.run_cycle(1000, false, &inj);
    }
    st.ingest(ev("C:/logs/b.txt", 1100));
    {
        let (_, _, inj) = ok_injector();
        st.run_cycle(1100, false, &inj);
    }
    let recs = read_records(logs2.path(), "rh");
    assert_eq!(recs.len(), 2);
    assert_eq!(recs[0].gate_result, crate::record::GateResult::Delivered);
    assert_eq!(
        recs[1].gate_result,
        crate::record::GateResult::DroppedHourly
    );

    // 闸 3：全局小时窗——规则一吃满全局配额，规则二 dropped_global
    let logs3 = tempfile::tempdir().unwrap();
    let mut st = ManagerState::new(1); // 全局 cap=1
    st.rules = vec![
        rule_with("g1", "C:/a", 0, 0, 0),
        rule_with("g2", "C:/b", 0, 0, 0),
    ];
    st.record_sink = crate::record::RecordSink::new(logs3.path());
    st.ingest(ev("C:/a/x.txt", 1000));
    st.ingest(ev("C:/b/y.txt", 1010));
    {
        let (_, _, inj) = ok_injector();
        st.run_cycle(1100, false, &inj);
    }
    let recs = read_sole_record(logs3.path(), "g2");
    assert_eq!(recs.gate_result, crate::record::GateResult::DroppedGlobal);
}

#[test]
fn record_dropped_delivery_when_session_absent() {
    let logs = tempfile::tempdir().unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![rule_with("r1", "C:/logs", 0, 0, 0)];
    st.record_sink = crate::record::RecordSink::new(logs.path());
    st.ingest(ev("C:/logs/a.txt", 1000));
    let miss = |_s: &str, _c: &str| false;
    st.run_cycle(1100, false, &miss);
    assert_eq!(st.stats.dropped_delivery, 1);
    // 三闸全过但注入失败 = dropped_delivery（诚实第五值，不谎报 delivered）
    let rec = read_sole_record(logs.path(), "r1");
    assert_eq!(rec.gate_result, crate::record::GateResult::DroppedDelivery);
    // 不消耗配额不启动冷却（诚实失败语义不变）
    assert_eq!(st.stats.delivered_messages, 0);
}

#[test]
fn record_write_failure_does_not_block_delivery() {
    // 落盘根指向一个**文件** → create_dir_all 必败 → commit Err → WARN，
    // 交付照常（写失败不影响交付的计划钦定语义）。
    let base = tempfile::tempdir().unwrap();
    std::fs::write(base.path().join("blocker"), "not a dir").unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![rule_with("r1", "C:/logs", 0, 0, 0)];
    st.record_sink = crate::record::RecordSink::new(base.path().join("blocker"));
    st.ingest(ev("C:/logs/a.txt", 1000));
    let (hits, contents, inj) = ok_injector();
    st.run_cycle(1100, false, &inj);
    assert_eq!(hits.load(Ordering::SeqCst), 1, "delivery unaffected");
    assert_eq!(st.stats.delivered_messages, 1);
    assert!(contents.lock().unwrap()[0].contains("完整载荷: "));
}

#[test]
fn webhook_full_payload_lands_in_record_inline_stays_truncated() {
    let logs = tempfile::tempdir().unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![EventRule {
        id: "wh".to_string(),
        watch: WatchSpec {
            kind: "webhook".to_string(),
            token: Some("tok".to_string()),
            ..Default::default()
        },
        deliver: DeliverSpec {
            session_key: "agent:main:session:t".to_string(),
            prompt: "载荷: {payload}".to_string(),
            cooldown_secs: Some(0),
            // 缺省合并窗 5s 会把 1100ms 处的 flush 挡在窗外（should_flush
            // 不 due）——与既有 webhook 测试同解法：merge=0（到达即投）。
            merge_window_secs: Some(0),
            max_per_hour: Some(0),
            enabled: Some(true),
        },
    }];
    st.record_sink = crate::record::RecordSink::new(logs.path());
    // 2KB 载荷：内联截 1024B（注记），记录面全量保真（≤8KB 不截）
    let payload = "P".repeat(2048);
    st.ingest_webhook("tok", &payload, 1000);
    let (hits, contents, inj) = ok_injector();
    st.run_cycle(1100, false, &inj);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let rec = read_sole_record(logs.path(), "wh");
    assert_eq!(rec.gate_result, crate::record::GateResult::Delivered);
    assert_eq!(rec.kind, "webhook");
    assert_eq!(rec.extra.paths.len(), 1);
    assert_eq!(rec.extra.paths[0].len(), 2048, "full payload untruncated");
    assert_eq!(rec.full_payload, payload);
    // 内联预览仍截 1024B + 截断注记（消息体积护栏不变）
    assert!(rec.summary.chars().count() < 2048);
    assert!(rec.summary.contains("已截断"));
    let msg = contents.lock().unwrap()[0].clone();
    assert!(msg.contains("完整载荷: "));
}

#[test]
fn sink_disabled_keeps_legacy_message_shape_and_no_files() {
    // 落盘关闭（缺省装配）= 消息旧形态逐字节锚定 + 零文件落盘。
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    assert!(!st.record_sink.enabled());
    st.rules = vec![rule_with("r1", "C:/logs", 0, 0, 0)];
    st.ingest(ev("C:/logs/a.txt", 1000));
    let (hits, contents, inj) = ok_injector();
    st.run_cycle(1100, false, &inj);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let msg = contents.lock().unwrap()[0].clone();
    assert_eq!(msg, "[事件:r1] 变化 C:/logs/a.txt 共 1");
    assert!(!msg.contains("完整载荷"));
}

#[test]
fn proc_records_carry_job_id_and_raw_lines() {
    let logs = tempfile::tempdir().unwrap();
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    st.rules = vec![EventRule {
        id: "pr".to_string(),
        watch: WatchSpec {
            kind: "proc".to_string(),
            job_id: Some(42),
            pattern: Some("ERROR".to_string()),
            ..Default::default()
        },
        deliver: DeliverSpec {
            session_key: "agent:main:session:t".to_string(),
            prompt: "任务 {job_id} 输出: {line}".to_string(),
            cooldown_secs: Some(0),
            merge_window_secs: Some(0), // 缺省 5s 合并窗会挡住 1100ms flush（同 webhook 测试）
            max_per_hour: Some(0),
            enabled: Some(true),
        },
    }];
    st.record_sink = crate::record::RecordSink::new(logs.path());
    // 直灌 pending（采样 reader 注入属 pump 集成测试域；此处验证 run_cycle
    // 记录面——full_entries 原文 + job_id 坐标）。
    let entry = st
        .pending
        .entry("pr".to_string())
        .or_insert_with(|| crate::throttle::MergeBuffer::new(1000));
    entry.push("行A[ERR]", "2026-12-09 ERROR raw line A 长文原文", 1000);
    entry.push("行B[ERR]", "2026-12-09 ERROR raw line B 长文原文", 1001);
    let (hits, _, inj) = ok_injector();
    st.run_cycle(1100, false, &inj);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let rec = read_sole_record(logs.path(), "pr");
    assert_eq!(rec.gate_result, crate::record::GateResult::Delivered);
    assert_eq!(rec.kind, "proc");
    assert_eq!(rec.extra.job_id, Some(42));
    // proc 逐事件原文不去重
    assert_eq!(rec.extra.paths.len(), 2);
    assert_eq!(rec.extra.omitted, 0);
    assert!(rec.extra.paths[0].contains("raw line A"));
}

#[tokio::test]
async fn manager_start_wires_records_dir_and_pump_writes_records() {
    // 端到端：EventWatchManager::start() 带 records_dir → fs 事件 → 泵 flush
    // → 记录落盘 + 消息带「完整载荷」行。（start() 内 tokio::spawn 需要运行
    // 时；泵任务与测试线程共享 current_thread runtime → 用 tokio sleep。）
    let ws = tempfile::tempdir().unwrap();
    let rules_path = ws.path().join("events.json");
    let log_root = ws.path().join("logs");
    std::fs::create_dir_all(&log_root).unwrap();
    let rule_root = log_root.to_string_lossy().to_string();
    crate::rules::save_rules(&rules_path, &[rule_with("r1", &rule_root, 0, 0, 0)]).unwrap();
    let records = ws.path().join("logs").join("events");
    let (hits, contents, inj_fn) = ok_injector();
    let inj: crate::manager::InjectorFn = Arc::new(inj_fn);
    let frozen: crate::manager::FrozenFn = Arc::new(|| false);
    let mgr = crate::manager::EventWatchManager::new(rules_path, inj, frozen)
        .with_records_dir(records.clone());
    let handle = mgr.start();
    // 等泵拉起 + 写事件文件 + 等 flush 周期
    tokio::time::sleep(Duration::from_millis(700)).await;
    std::fs::write(log_root.join("a.txt"), "x").unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    handle.abort();
    assert!(hits.load(Ordering::SeqCst) >= 1, "delivery happened");
    let msg = contents.lock().unwrap()[0].clone();
    assert!(msg.contains("完整载荷: "));
    assert!(
        records.join("r1").exists() && std::fs::read_dir(records.join("r1")).unwrap().count() >= 1,
        "record file landed under logs/events/r1/"
    );
}

// verbatim（canonicalize `\\?\`）路径规则热重载回归：rules 文件在 manager
// 启动时不存在，规则后注入（events 工具热重载形态）→ rearm 挂 verbatim 根
// → 触发写必须送达（events_tool_chain bench 假败期间对生产 verbatim 链的
// 排除性验证沉淀，2026-12-09；假败根因在 bench 读位，生产链无罪）。
#[tokio::test]
async fn hot_reload_verbatim_path_delivers() {
    let ws = tempfile::tempdir().unwrap();
    let rules_path = ws.path().join("events.json"); // 启动时不存在！
    let log_root = ws.path().join("logs");
    std::fs::create_dir_all(&log_root).unwrap();
    let records = ws.path().join("records");
    let (hits, _contents, inj_fn) = ok_injector();
    let inj: crate::manager::InjectorFn = Arc::new(inj_fn);
    let frozen: crate::manager::FrozenFn = Arc::new(|| false);
    let mgr = crate::manager::EventWatchManager::new(rules_path.clone(), inj, frozen)
        .with_records_dir(records.clone());
    let handle = mgr.start();
    tokio::time::sleep(Duration::from_millis(400)).await;
    // 热重载注入：路径取 canonicalize 的 verbatim 形态（= events 工具行为）
    let verb = std::fs::canonicalize(&log_root).unwrap();
    let verb_str = verb.to_string_lossy().to_string();
    crate::rules::save_rules(&rules_path, &[rule_with("rp", &verb_str, 0, 0, 0)]).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await; // 等热重载 + rearm
    std::fs::write(log_root.join("a.txt"), "x").unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    handle.abort();
    assert!(
        hits.load(Ordering::SeqCst) >= 1,
        "hot-reload verbatim delivery happened"
    );
    assert!(records.join("rp").exists(), "verbatim 规则交付应落记录账本");
}

// 重叠监视回归：另一 notify 实例递归监视父树（= gateway fs_watcher 常驻
// workspace 根的形态）不干扰 events manager 对子目录 verbatim 根的交付。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn overlapping_parent_watch_verbatim_delivers() {
    use notify::Watcher;
    let ws = tempfile::tempdir().unwrap();
    let ws_root = ws.path().join("workspace");
    let log_root = ws_root.join("tmp").join("evtool_watch");
    std::fs::create_dir_all(&log_root).unwrap();

    // 模拟 fs_watcher：另一个 notify 实例递归监视 workspace 父树（plain 形态）
    let (otx, orx) = std::sync::mpsc::channel::<String>();
    let mut outer =
        notify::recommended_watcher(move |res: Result<notify::Event, notify::Error>| {
            if let Ok(ev) = res {
                if matches!(ev.kind, notify::EventKind::Access(_)) {
                    return;
                }
                let _ = otx.send(format!("{:?}", ev.paths));
            }
        })
        .unwrap();
    outer
        .watch(&ws_root, notify::RecursiveMode::Recursive)
        .unwrap();

    let rules_path = ws.path().join("events.json");
    let records = ws.path().join("records");
    let (hits, _contents, inj_fn) = ok_injector();
    let inj: crate::manager::InjectorFn = Arc::new(inj_fn);
    let frozen: crate::manager::FrozenFn = Arc::new(|| false);
    let mgr = crate::manager::EventWatchManager::new(rules_path.clone(), inj, frozen)
        .with_records_dir(records.clone());
    let handle = mgr.start();
    tokio::time::sleep(Duration::from_millis(400)).await;

    let verb = std::fs::canonicalize(&log_root).unwrap();
    let verb_str = verb.to_string_lossy().to_string();
    crate::rules::save_rules(&rules_path, &[rule_with("rc", &verb_str, 0, 0, 0)]).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    std::fs::write(log_root.join("a.txt"), "x").unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    handle.abort();
    assert!(
        hits.load(Ordering::SeqCst) >= 1,
        "父树重叠 notify 监视下 verbatim 子根仍必须送达（重叠 watcher 收到 {} 事件）",
        orx.try_iter().count()
    );
}

// 真实 gateway 时序回归：同一 manager 实例经历 plain watch → 重载清空
// （unwatch 全部）→ 删建目录 → verbatim watch 全生命周期后，verbatim 根
// 仍必须送达（rearm 差分基准在清空+重挂后不吞新根）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plain_then_verbatim_lifecycle_delivers() {
    let ws = tempfile::tempdir().unwrap();
    let tmp_root = ws.path().join("workspace").join("tmp");
    let wake_dir = tmp_root.join("event_watch");
    let tool_dir = tmp_root.join("evtool_watch");
    std::fs::create_dir_all(&wake_dir).unwrap();
    std::fs::create_dir_all(&tool_dir).unwrap();

    let rules_path = ws.path().join("events.json");
    let records = ws.path().join("records");
    let (hits, _contents, inj_fn) = ok_injector();
    let inj: crate::manager::InjectorFn = Arc::new(inj_fn);
    let frozen: crate::manager::FrozenFn = Arc::new(|| false);
    let mgr = crate::manager::EventWatchManager::new(rules_path.clone(), inj, frozen)
        .with_records_dir(records.clone());
    let handle = mgr.start();
    tokio::time::sleep(Duration::from_millis(400)).await;

    // 阶段1：plain 路径规则（event_wakeup 形态）→ 写文件确认送达
    let plain = wake_dir.to_string_lossy().to_string();
    crate::rules::save_rules(&rules_path, &[rule_with("rw", &plain, 0, 0, 0)]).unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    std::fs::write(wake_dir.join("f1.txt"), "x").unwrap();
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let after_phase1 = hits.load(Ordering::SeqCst);
    assert!(after_phase1 >= 1, "phase1 plain must deliver");

    // 阶段2：重载清空（unwatch 全部）
    crate::rules::save_rules(&rules_path, &[]).unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;

    // 阶段3：删建 tool 目录（bench setup 形态）
    let _ = std::fs::remove_dir_all(&tool_dir);
    std::fs::create_dir_all(&tool_dir).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    // 阶段4：verbatim 规则（agent 工具 canonicalize 形态）
    let verb = std::fs::canonicalize(&tool_dir).unwrap();
    let verb_str = verb.to_string_lossy().to_string();
    crate::rules::save_rules(&rules_path, &[rule_with("rc", &verb_str, 0, 0, 0)]).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;

    // 阶段5：触发写
    std::fs::write(tool_dir.join("ev_a.txt"), "x").unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    handle.abort();
    assert!(
        hits.load(Ordering::SeqCst) > after_phase1,
        "phase5 verbatim must deliver after full lifecycle"
    );
    assert!(records.join("rc").exists(), "verbatim 交付应落记录账本");
}

// 真实规则全形态回归：verbatim 路径 + glob *.txt + 冷却 30s/每小时 10
// （events 工具 add 落盘的完整形状）→ 触发写命中 glob 必须送达。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn verbatim_glob_throttle_rule_delivers() {
    let ws = tempfile::tempdir().unwrap();
    let log_root = ws.path().join("workspace").join("tmp").join("evtool_watch");
    std::fs::create_dir_all(&log_root).unwrap();
    let rules_path = ws.path().join("events.json");
    let records = ws.path().join("records");
    let (hits, _contents, inj_fn) = ok_injector();
    let inj: crate::manager::InjectorFn = Arc::new(inj_fn);
    let frozen: crate::manager::FrozenFn = Arc::new(|| false);
    let mgr = crate::manager::EventWatchManager::new(rules_path.clone(), inj, frozen)
        .with_records_dir(records.clone());
    let handle = mgr.start();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let verb = std::fs::canonicalize(&log_root).unwrap();
    let verb_str = verb.to_string_lossy().to_string();
    let mut r = rule_with("rg", &verb_str, 30, 0, 10);
    r.watch.glob = Some("*.txt".to_string());
    crate::rules::save_rules(&rules_path, &[r]).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    std::fs::write(log_root.join("ev_a.txt"), "x").unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    handle.abort();
    assert!(
        hits.load(Ordering::SeqCst) >= 1,
        "glob+throttle+verbatim must deliver"
    );
    assert!(records.join("rg").exists(), "全形态规则交付应落记录账本");
}

// BUG-20261212-092：submit 的 2s 是**总预算**——同一 deadline 同时罩入队
// 等待与应答等待。旧形态只罩应答 oneshot：队列满（泵卡死/消化不动）时
// `send().await` 无界停泊，公开端点每个请求挂到对端超时断连为止。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn submit_enforces_total_deadline_when_queue_is_full() {
    let (tx, _rx_guard) = tokio::sync::mpsc::channel::<WebhookMsg>(1);
    let submitter = WebhookSubmitter::from_sender(tx);
    // 第 1 条占满唯一槽位；接收端持有不消费（泵卡死形态）→ 应答等待
    // 2s 超时（旧行为，不变）。
    let first = tokio::time::timeout(Duration::from_secs(5), submitter.submit("t", "a")).await;
    assert!(
        matches!(&first, Ok(Err(e)) if e.contains("timeout")),
        "首条应答超时形态: {first:?}"
    );
    // 第 2 条：槽位仍被占（接收端未取）→ 入队等待必须在同一 2s 预算内
    // 收口（修复前此调用永不返回，外层 6s 保险会把它判成 Elapsed）。
    let started = std::time::Instant::now();
    let second = tokio::time::timeout(Duration::from_secs(6), submitter.submit("t", "b")).await;
    let elapsed = started.elapsed();
    assert!(
        matches!(&second, Ok(Err(e)) if e.contains("busy")),
        "队列满必须诚实报错而非无界停泊: {second:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(1500) && elapsed < Duration::from_secs(4),
        "入队等待走满 2s 预算收口: {elapsed:?}"
    );
}

// BUG-20261212-093：周期采样挂 tick 臂（墙钟节奏）。旧形态 proc/sys/probe
// 计数器在 select 之后按**循环轮次**递增——webhook 消息每条触发一轮迭代，
// 未认证洪水把 proc 采样放大到「每 4 条消息一次」（常量文档口径是
// `4 × 250ms = 1s`）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pump_periodic_sampling_follows_wall_clock_not_iteration_count() {
    let dir = tempfile::tempdir().unwrap();
    let rules_path = dir.path().join("events.json");
    let mut w = rule("w1", dir.path().to_string_lossy().as_ref());
    w.watch.kind = "webhook".to_string();
    w.watch.token = Some("flood".to_string());
    crate::rules::save_rules(&rules_path, &[proc_rule("pr1", 7, "(?i)error", false), w]).unwrap();
    let samples = Arc::new(AtomicUsize::new(0));
    let s2 = samples.clone();
    let reader: ProcReaderFn = Arc::new(move |_job, offset| {
        s2.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok(serde_json::json!({
                "chunk": "",
                "next_offset": offset,
                "running": true
            }))
        })
    });
    let (_hits, _contents, inj_fn) = ok_injector();
    let mgr = EventWatchManager::new(rules_path, Arc::new(inj_fn), Arc::new(|| false))
        .with_proc_reader(reader);
    let snap = mgr.snapshot_handle();
    let submitter = mgr.webhook_handle();
    let handle = mgr.start();
    // 等泵装载规则 + 首个 tick 采样落定。
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let baseline = samples.load(Ordering::SeqCst);
    // 洪水：200 条 webhook 推送（真 token；合并窗内折叠，不投递）。
    let started = std::time::Instant::now();
    for _ in 0..200 {
        let _ = submitter.submit("flood", "x").await;
    }
    let flood_elapsed = started.elapsed();
    // 应答 oneshot 在 select 臂内发出，先于该轮迭代尾的快照发布——有界
    // 轮询等观测快照追平（泵仍按墙钟采样，计时口径不受影响）。
    let mut received = 0;
    for _ in 0..100 {
        received = snap.read().stats.webhook_received;
        if received >= 200 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let after = samples.load(Ordering::SeqCst);
    handle.abort();
    assert!(
        flood_elapsed < Duration::from_millis(1000),
        "测试前提：洪水耗时远短于采样周期，实际 {flood_elapsed:?}"
    );
    assert!(received >= 200, "泵必须已消费整批洪水: {received}");
    assert!(
        after - baseline <= 2,
        "采样次数必须跟随墙钟（~1s/次）而非循环轮次（修复前 200/4≈50 次）: +{}",
        after - baseline
    );
}

// BUG-20261222-008 回归锁：泵 tick（250ms，全仓最高频泵）必须显式设
// MissedTickBehavior——缺省 Burst 在挂起/长时间停转恢复后按全量补帧重放
// 泵体（proc 采样与 watch reconcile 的 tick 计数器在补帧期逐帧打满，
// 千倍频空转 fs 扫描）。Skip = 采样泵语义：丢帧折叠为一拍，恢复后按
// 新拍继续墙钟节奏（与 BUG-20261212-093 的墙钟口径互补：093 固定
// 「哪些轮次计数」，本闸固定「停摆后补发多少帧」）。挂 interval 构造
// 紧邻位置的源码契约锁（运行期无法在单测内复现真实挂起恢复时序）。
#[test]
fn pump_tick_carries_missed_tick_behavior() {
    const CONSTRUCTION: &str =
        "let mut tick = tokio::time::interval(std::time::Duration::from_millis(PUMP_TICK_MS));";
    const SKIP: &str = "tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);";
    let src = include_str!("../manager.rs");
    let idx = src
        .find(CONSTRUCTION)
        .unwrap_or_else(|| panic!("pump tick construction missing"));
    let after = src[idx + CONSTRUCTION.len()..].trim_start();
    assert!(
        after.starts_with(SKIP),
        "泵 tick 缺 MissedTickBehavior::Skip（挂起恢复 Burst 补帧风暴）"
    );
}

// BUG-20261226-029 回归锁：disk_tick 的自增点在 SYS_SAMPLE_EVERY 闸内（每
// 2s 一次），不是顶层泵 tick（250ms）——旧值 40 按「40 × 250ms = 10s」注释
// 换算，实际刷新周期 80s（意图 8 倍），sys-disk 规则最多消费 80s 陈旧的
// 挂载表/磁盘数值（sysinfo Disks::list() 只回缓存，refresh(true) 是唯一
// 刷新点）；热载入 disk 规则后的首个刷新窗用启动时刻快照判定。泵循环时序
// 不可单测复现（BUG-20261222-008 同款），挂源码契约锁：
// ①自增点必须在 sys 采样闸之后（嵌套事实=常量单位换算前提）；
// ②常量算术必须等于注释钦定的 10s。增量位点若挪动（如提到顶层 tick 臂），
// 本锁与常量注释必须同步重算。
#[test]
fn disk_refresh_period_is_documented_10s() {
    const SYS_GATE: &str = "if sys_tick >= SYS_SAMPLE_EVERY {";
    const INCREMENT: &str = "disk_tick += 1;";
    let src = include_str!("../manager.rs");
    let gate = src
        .find(SYS_GATE)
        .unwrap_or_else(|| panic!("sys 采样闸缺失"));
    let inc = src
        .find(INCREMENT)
        .unwrap_or_else(|| panic!("disk_tick 自增点缺失"));
    assert!(
        inc > gate,
        "disk_tick 自增点必须在 SYS_SAMPLE_EVERY 闸内（常量单位换算前提：单位是 2s sys 采样非 250ms tick）"
    );
    assert_eq!(
        (DISK_REFRESH_EVERY as u64) * (SYS_SAMPLE_EVERY as u64) * PUMP_TICK_MS,
        10_000,
        "disk 挂载表刷新周期必须是注释钦定的 10s"
    );
}

// BUG-20261230-002 回归钉：pending 底座是 HashMap（迭代序跨进程漂移），
// snapshot 投影必须按 rule_id 排序，EventsView 在攒列表顺序确定。
#[test]
fn snapshot_pending_view_sorted_by_rule_id() {
    let mut st = ManagerState::new(DEFAULT_GLOBAL_HOURLY_CAP);
    for id in ["r9", "r2", "r5", "r1"] {
        st.push_pending(id, "s", "f", 1000, 0);
    }
    let snap = st.snapshot();
    let ids: Vec<&str> = snap.pending.iter().map(|p| p.rule_id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["r1", "r2", "r5", "r9"],
        "在攒列表必须按 rule_id 升序"
    );
}
