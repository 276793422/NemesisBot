//! store 单元测试——幂等 upsert / 中断 sweep / 结论追加序 / 缓存失效 / 用量账。

use super::*;
use crate::model::{CoreFields, JudgeMeta, source_kind, verdict};
use std::fs;

fn temp_root(tag: &str) -> crate::testutil::TempDir {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    // uniq 用进程内序号（并行线程同毫秒也不撞）；pid 已由守卫拼进路径。
    crate::testutil::TempDir::new(
        &format!("store-{tag}"),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst) as u128,
    )
}

fn sample_record(issue_id: &str, v: &str) -> AnalysisRecord {
    AnalysisRecord {
        fields: crate::model::NineFields {
            issue_id: issue_id.to_string(),
            core: CoreFields {
                entry: "GET /a.php".into(),
                location: "a.php:1".into(),
                encoding: "—".into(),
                verdict: v.into(),
                confidence: 0.8,
                reason: "测试".into(),
                evidence: vec![],
                suggestion: "probe".into(),
            },
        },
        meta: JudgeMeta {
            source: source_kind::RULE.into(),
            model: None,
            elapsed_ms: 0,
            cache_hit: false,
            input_tokens: 0,
            output_tokens: 0,
            rules_fp: "fp".into(),
            at_ms: 1,
            raw: None,
        },
    }
}

/// 路径树 ensure 幂等建全。
#[test]
fn store_paths_ensure() {
    let root = temp_root("paths");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    p.ensure().unwrap(); // 幂等
    for d in [p.scans_dir(), p.issues_dir(), p.analysis_dir()] {
        assert!(d.is_dir());
    }
    assert!(p.cache_file().parent().unwrap().is_dir());
}

/// 议题 upsert：首中建、重中更新（hit_count 递增 / status 与 feedback 不动）。
#[test]
fn issue_upsert_created_then_updated() {
    let root = temp_root("upsert");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let mut store = IssueStore::load(&p.issues_dir());

    let o1 = store
        .upsert("local", "a/x.php", "r1", "strong", "m1", "scan-1")
        .unwrap();
    let id = match &o1 {
        UpsertOutcome::Created(id) => id.clone(),
        _ => panic!("首中应为 Created"),
    };

    // 操作员最终动作：加白 + 判定完毕。
    let mut issue = store.get(&id).unwrap().clone();
    issue.status = crate::model::issue_status::ANALYZED.into();
    issue.feedback = Some(crate::model::feedback_kind::WHITELIST.into());
    store.replace(issue).unwrap();

    // 重中（同幂等键）。
    let o2 = store
        .upsert("local", "a/x.php", "r1", "strong", "m1", "scan-2")
        .unwrap();
    match &o2 {
        UpsertOutcome::Updated {
            issue_id,
            hit_count,
        } => {
            assert_eq!(issue_id, &id);
            assert_eq!(*hit_count, 2);
        }
        _ => panic!("重中应为 Updated"),
    }
    let issue = store.get(&id).unwrap();
    assert_eq!(issue.last_scan_id, "scan-2");
    assert_eq!(
        issue.status,
        crate::model::issue_status::ANALYZED,
        "status 不被扫描推翻"
    );
    assert_eq!(
        issue.feedback.as_deref(),
        Some(crate::model::feedback_kind::WHITELIST),
        "操作员反馈不被扫描推翻"
    );

    // 不同规则/内容/路径 = 不同键 = 新议题。
    let o3 = store
        .upsert("local", "a/x.php", "r2", "strong", "m1", "scan-2")
        .unwrap();
    assert!(matches!(o3, UpsertOutcome::Created(_)));

    // 重新装载：索引重建后幂等键仍命中同一议题。
    let mut reloaded = IssueStore::load(&p.issues_dir());
    let o4 = reloaded
        .upsert("local", "a/x.php", "r1", "strong", "m1", "scan-3")
        .unwrap();
    match o4 {
        UpsertOutcome::Updated { hit_count, .. } => assert_eq!(hit_count, 3),
        _ => panic!("装载重建后重中应仍 Updated"),
    }
}

/// 装载期破损文件收集进 corrupt 清单（不炸不静默）。
#[test]
fn issue_load_collects_corrupt() {
    let root = temp_root("corrupt");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let mut store = IssueStore::load(&p.issues_dir());
    store
        .upsert("local", "a.php", "r1", "strong", "m1", "s1")
        .unwrap();
    // 手工放一个破损文件进目录。
    let dir = p.issues_dir();
    fs::write(dir.join("iss-broken.json"), "{nope").unwrap();
    let store = IssueStore::load(&dir);
    assert_eq!(store.all().len(), 1, "好文件照常入册");
    assert_eq!(store.corrupt.len(), 1);
    assert!(store.corrupt[0].contains("iss-broken.json"));
}

/// 扫描存储：save/load_all 排序 + sweep_interrupted 补记。
#[test]
fn scan_store_and_sweep() {
    let root = temp_root("scan");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let store = ScanStore::new(&p.scans_dir());

    let mut r1 = ScanRun::new("p1", "/root/a");
    r1.started_ms = 100;
    r1.status = crate::model::scan_status::COMPLETED.into();
    let mut r2 = ScanRun::new("p1", "/root/b");
    r2.started_ms = 200;
    store.save(&r2).unwrap();
    store.save(&r1).unwrap();

    // r2 模拟重启残留 running。
    let all = store.load_all().unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].scan_id, r1.scan_id, "按 started 升序");
    assert_eq!(all[1].status, scan_status::RUNNING);

    let n = store.sweep_interrupted().unwrap();
    assert_eq!(n, 1);
    let all = store.load_all().unwrap();
    assert_eq!(all[1].status, scan_status::INTERRUPTED);
    assert!(all[1].finished_ms.is_some());
    // sweep 幂等（二跑零补记）。
    assert_eq!(store.sweep_interrupted().unwrap(), 0);
}

/// 研判追加：最新在前 + 结论数帽 + 破损 fail-loud。
#[test]
fn analysis_append_newest_first() {
    let root = temp_root("analysis");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let store = AnalysisStore::new(&p.analysis_dir());

    let mut issue = Issue::new("local", "a.php", "r1", "strong", "m1", "s1");
    // Issue::new 生成随机 id——替换 issue_id 为可预期形态便于跨查。
    issue.issue_id = "iss-test-1".into();
    store
        .append(&issue, sample_record("iss-test-1", "suspicious"))
        .unwrap();
    store
        .append(&issue, sample_record("iss-test-1", "malicious"))
        .unwrap();

    let f = store.load("iss-test-1").unwrap().unwrap();
    assert_eq!(f.face, crate::model::face::ATTACK);
    assert_eq!(f.direction, crate::model::direction::WEB);
    assert_eq!(f.conclusions.len(), 2);
    assert_eq!(
        f.conclusions[0].fields.core.verdict,
        verdict::MALICIOUS,
        "最新在前"
    );
    assert_eq!(f.conclusions[1].fields.core.verdict, verdict::SUSPICIOUS);

    // 破损既有文件 = 拒追加（工作产物不静默重建）。
    fs::write(p.analysis_dir().join("iss-bad.json"), "{broken").unwrap();
    let issue_bad = Issue {
        issue_id: "iss-bad".into(),
        ..issue.clone()
    };
    assert!(
        store
            .append(&issue_bad, sample_record("iss-bad", "benign"))
            .is_err()
    );
}

/// 缓存：指纹一致命中 / 指纹变了未失效条目不命中 / prune / 损坏注记重建。
#[test]
fn cache_fp_semantics() {
    let root = temp_root("cache");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let path = p.cache_file();

    let (mut cache, note) = CacheStore::load(&path);
    assert!(note.is_none());
    let entry = CacheEntry {
        rules_fp: "fp-1".into(),
        core: sample_record("x", "malicious").fields.core,
        meta: sample_record("x", "malicious").meta,
    };
    cache.put("m1", entry).unwrap();

    // 同指纹命中；换指纹未命中。
    assert!(cache.get("m1", "fp-1").is_some());
    assert!(cache.get("m1", "fp-2").is_none(), "规则改版自动失效");
    assert!(cache.get("missing", "fp-1").is_none());

    // prune 除当前指纹外条目。
    cache
        .put(
            "m2",
            CacheEntry {
                rules_fp: "fp-old".into(),
                core: sample_record("y", "benign").fields.core,
                meta: sample_record("y", "benign").meta,
            },
        )
        .unwrap();
    let removed = cache.prune_except("fp-1").unwrap();
    assert_eq!(removed, 1);
    assert!(cache.get("m1", "fp-1").is_some());
    assert!(cache.get("m2", "fp-old").is_none());

    // 重装载（写透验证）+ 损坏重建注记。
    let (cache, _) = CacheStore::load(&path);
    assert!(cache.get("m1", "fp-1").is_some());
    fs::write(&path, "{bad").unwrap();
    let (cache, note) = CacheStore::load(&path);
    assert!(note.is_some(), "派生数据损坏诚实注记");
    assert!(cache.get("m1", "fp-1").is_none(), "重建后为空");
}

/// 用量账本：累加写透 + 日界键 + 损坏注记。
#[test]
fn usage_ledger_semantics() {
    let root = temp_root("usage");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let path = p.usage_file();

    let (mut usage, note) = UsageStore::load(&path);
    assert!(note.is_none());
    usage.add(100, 30).unwrap();
    usage.add(10, 5).unwrap();
    assert_eq!(usage.today_total(), 145);
    let day = usage.today();
    assert_eq!(day.llm_calls, 2);

    let (usage, _) = UsageStore::load(&path);
    assert_eq!(usage.today_total(), 145, "写透后重载账面连续");

    fs::write(&path, "{bad").unwrap();
    let (usage, note) = UsageStore::load(&path);
    assert!(note.is_some());
    assert_eq!(usage.today_total(), 0);
}

// ---------------------------------------------------------------------------
// 目标注册表（批次二 A——数据集内隔离，随 attack 树生灭）
// ---------------------------------------------------------------------------

fn dir_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// 目标注册表：缺席 = 内存种子本机目标（不落盘）/ 接入校验 / 生命周期
/// 转移 / 写透重装载。
#[test]
fn target_store_seed_add_and_lifecycle() {
    let root = temp_root("targets");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let path = p.targets_file();

    // 缺席 = 种子本机目标；内存种子不落盘（首次变更才写透）。
    let (mut store, note) = TargetStore::load(&path);
    assert!(note.is_none());
    assert!(!path.exists(), "内存种子不落盘");
    let roster = store.roster();
    assert_eq!(roster.len(), 1);
    assert_eq!(roster[0].target_id, crate::model::LOCAL_TARGET_ID);
    assert_eq!(roster[0].status, crate::model::target_status::ACTIVE);
    assert!(roster[0].host.is_empty(), "本机目标 host 恒空");

    // 接入：id 机械生成 + 写透（重装载可见）。
    let t = store.add(" TeamA ", " 10.0.0.1:80 ").unwrap();
    assert!(t.target_id.starts_with("tgt-"));
    assert_eq!(t.name, "TeamA", "首尾空白归一");
    assert_eq!(t.host, "10.0.0.1:80");
    assert_eq!(t.status, crate::model::target_status::ACTIVE);
    assert_eq!(t.direction, crate::model::direction::WEB);
    assert!(path.exists(), "接入即写透");
    let (mut s, _) = TargetStore::load(&path);
    assert_eq!(s.roster().len(), 2);
    assert_eq!(s.by_id(&t.target_id).unwrap().host, "10.0.0.1:80");

    // 接入校验（fail-loud）：空名 / 超长名 / 重名 / 空 host / 超长 host。
    assert!(s.add("", "h").is_err(), "空名");
    assert!(s.add("   ", "h").is_err(), "纯空白名");
    assert!(s.add(&"a".repeat(65), "h").is_err(), "名 >64 字符");
    assert!(s.add(&"a".repeat(64), "h").is_ok(), "名恰好 64 字符合法");
    assert!(s.add("TeamA", "h").is_err(), "与在册重名");
    assert!(s.add("TeamB", "").is_err(), "空 host");
    assert!(s.add("TeamB", &"h".repeat(257)).is_err(), "host >256 字符");

    // 生命周期：disabled 仍在花名册；removed 软删出册但盘上留档。
    let d = s
        .set_status(&t.target_id, crate::model::target_status::DISABLED)
        .unwrap();
    assert_eq!(d.status, crate::model::target_status::DISABLED);
    assert_eq!(s.roster().len(), 3, "disabled 仍在花名册");
    let r = s
        .set_status(&t.target_id, crate::model::target_status::REMOVED)
        .unwrap();
    assert_eq!(r.status, crate::model::target_status::REMOVED);
    assert_eq!(s.roster().len(), 2, "removed 不入花名册");
    assert!(
        s.by_id(&t.target_id).is_some(),
        "removed 软删——注册表内仍可按 id 查到（留档）"
    );

    // 状态校验：非法状态 / 不存在目标。
    assert!(s.set_status(&t.target_id, "bogus").is_err(), "非法状态拒");
    assert!(
        s.set_status("tgt-none", crate::model::target_status::ACTIVE)
            .is_err()
    );

    // 重名判定排除 removed——同名可重新接入。
    let again = s.add("TeamA", "10.0.0.9").unwrap();
    assert_ne!(again.target_id, t.target_id, "重新接入是新目标（新 id）");

    // 写透重装载。
    let (s2, _) = TargetStore::load(&path);
    assert_eq!(s2.roster().len(), 3);
    assert_eq!(s2.roster().iter().filter(|t| t.name == "TeamA").count(), 1);
}

/// targets.json 损坏 = 换名留档 + 种子重建 + 诚实注记。
#[test]
fn target_store_corrupt_reseeded_with_backup() {
    let root = temp_root("targets-corrupt");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let path = p.targets_file();
    fs::write(&path, "{broken").unwrap();

    let (store, note) = TargetStore::load(&path);
    let note = note.expect("损坏必须诚实注记");
    assert!(note.contains("targets.json 损坏"), "{note}");
    assert_eq!(store.roster().len(), 1, "种子重建只剩本机目标");
    assert_eq!(store.roster()[0].target_id, crate::model::LOCAL_TARGET_ID);

    let backups: Vec<_> = dir_names(&p.attack_dir)
        .into_iter()
        .filter(|n| n.starts_with("targets.corrupt-"))
        .collect();
    assert_eq!(backups.len(), 1, "损坏文件换名留档");
    assert!(!path.exists(), "坏文件已挪走（下次变更重新写好文件）");

    // 空文件 = 缺席语义（种子，零注记）。
    fs::write(&path, "   \n").unwrap();
    let (store, note) = TargetStore::load(&path);
    assert!(note.is_none(), "空文件不是损坏");
    assert_eq!(store.roster().len(), 1);
}

// ---------------------------------------------------------------------------
// 数据集状态（批次二 A——D5 生命周期真相源）
// ---------------------------------------------------------------------------

/// 数据集状态存储：缺席 = idle 不落盘 / update 写透 / replace 整体换 /
/// 损坏换名留档重建。
#[test]
fn dataset_store_update_persist_and_corrupt_rebuild() {
    let root = temp_root("dataset");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let path = p.dataset_file();

    let (mut ds, note) = DatasetStore::load(&path);
    assert!(note.is_none());
    assert_eq!(ds.get().state, crate::model::dataset_state::IDLE);
    assert_eq!(ds.get().keep_archives, 3, "默认保留三代");
    assert!(ds.get().history.is_empty());
    assert!(!path.exists(), "idle 缺席态不落盘（首次变更才写透）");

    // update：就地变更 + 写透 + updated_ms 随动。
    let before = ds.get().updated_ms;
    ds.update(|d| {
        d.state = crate::model::dataset_state::LIVE.into();
        d.season_label = Some("season-1".into());
        d.match_end_ms = Some(1_700_000_000_000);
        d.record("init", "测试开赛");
    })
    .unwrap();
    assert!(path.exists(), "update 即写透");
    assert!(ds.get().updated_ms >= before);

    let (mut ds2, note) = DatasetStore::load(&path);
    assert!(note.is_none());
    let d = ds2.get();
    assert_eq!(d.state, crate::model::dataset_state::LIVE);
    assert_eq!(d.season_label.as_deref(), Some("season-1"));
    assert_eq!(d.match_end_ms, Some(1_700_000_000_000));
    assert_eq!(d.history.len(), 1);
    assert_eq!(d.history[0].action, "init");
    assert_eq!(d.history[0].note, "测试开赛");

    // replace：整体换（数据集手术后的新数据集落盘）。
    let mut fresh = crate::model::Dataset::fresh(crate::model::dataset_state::ARCHIVED);
    fresh.keep_archives = 7;
    ds2.replace(fresh).unwrap();
    let (ds3, _) = DatasetStore::load(&path);
    assert_eq!(ds3.get().state, crate::model::dataset_state::ARCHIVED);
    assert_eq!(ds3.get().keep_archives, 7);
    assert!(ds3.get().season_label.is_none(), "replace 是整体换不是合并");

    // 损坏：换名留档 + 默认重建 + 注记。
    fs::write(&path, "{bad").unwrap();
    let (ds4, note) = DatasetStore::load(&path);
    let note = note.expect("损坏必须诚实注记");
    assert!(note.contains("dataset.json 损坏"), "{note}");
    assert_eq!(
        ds4.get().state,
        crate::model::dataset_state::IDLE,
        "默认重建回 idle"
    );
    assert_eq!(ds4.get().keep_archives, 3);
    let backups: Vec<_> = dir_names(&p.attack_dir)
        .into_iter()
        .filter(|n| n.starts_with("dataset.corrupt-"))
        .collect();
    assert_eq!(backups.len(), 1, "损坏文件换名留档");
}

// ---------------------------------------------------------------------------
// 关键事件文件（批次二 A——D2 事件面）
// ---------------------------------------------------------------------------

/// 读事件文件全部行为 JSON（缺席 = 空）。
fn read_events_file(path: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("事件行必须是合法 JSON"))
        .collect()
}

fn read_events(p: &StorePaths) -> Vec<serde_json::Value> {
    read_events_file(&p.events_file())
}

/// 事件文件：append 分配连续 seq / 行形态 / reload 尾读续号 / TTL 剔旧行。
#[test]
fn events_store_append_reload_and_retain() {
    let root = temp_root("events");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let store = EventsStore::load(p.events_file(), p.events_rotated_file());

    // 空文件首条 seq=1；append 内部递增。
    assert_eq!(store.append("a", None, serde_json::json!({})).unwrap(), 1);
    assert_eq!(
        store
            .append("b", Some("local"), serde_json::json!({"k": 1}))
            .unwrap(),
        2
    );
    assert_eq!(store.seq_now(), 2);

    // 行形态：seq / ts_ms / type / target_id（可缺席）/ payload。
    let lines = read_events(&p);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["seq"], 1);
    assert_eq!(lines[0]["type"], "a");
    assert!(lines[0].get("target_id").is_none(), "无目标不盖章");
    assert!(lines[0]["ts_ms"].as_u64().unwrap() > 0);
    assert_eq!(lines[0]["payload"], serde_json::json!({}));
    assert_eq!(lines[1]["type"], "b");
    assert_eq!(lines[1]["target_id"], "local");
    assert_eq!(lines[1]["payload"]["k"], 1);

    // reload（数据集手术后）：从当前文件尾读续号，不清零。
    store.reload();
    assert_eq!(store.seq_now(), 2);
    assert_eq!(store.append("c", None, serde_json::json!({})).unwrap(), 3);

    // 全新实例装载（重启语义）：seq 不断号。
    let store2 = EventsStore::load(p.events_file(), p.events_rotated_file());
    assert_eq!(store2.append("d", None, serde_json::json!({})).unwrap(), 4);
    assert_eq!(store2.seq_now(), 4);

    // TTL 剔旧行：手写一条旧 ts 行（越过 append 的 now 盖章）+ retain_after。
    let old = crate::timeutil::now_ms().saturating_sub(86_400_000);
    {
        use std::io::Write as _;
        let mut f = fs::OpenOptions::new()
            .append(true)
            .open(p.events_file())
            .unwrap();
        writeln!(
            f,
            r#"{{"seq":5,"ts_ms":{old},"type":"stale","payload":{{"hand":true}}}}"#
        )
        .unwrap();
    }
    assert_eq!(read_events(&p).len(), 5);
    let cutoff = crate::timeutil::now_ms().saturating_sub(3_600_000);
    assert_eq!(store2.retain_after(cutoff).unwrap(), 1, "只剔旧 ts 那一行");
    let lines = read_events(&p);
    assert_eq!(lines.len(), 4);
    assert!(lines.iter().all(|l| l["type"] != "stale"), "旧行已剔除");
    assert_eq!(lines[3]["type"], "d", "保留行序不变");
    // 无可剔 = 零返回（不重写）。
    assert_eq!(store2.retain_after(cutoff).unwrap(), 0);
    // 全旧：保留最新一行作 seq 高水位锚（行全删则号段无据可查——重启续号
    // 回卷、消费者游标对不上号），其余剔除。
    let future = crate::timeutil::now_ms() + 60_000;
    assert_eq!(store2.retain_after(future).unwrap(), 3);
    let lines = read_events(&p);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["seq"], 4, "留的是最新一行（高水位锚）");
    // 锚行下轮 TTL 仍保留（零返回，不算回收失败）。
    assert_eq!(store2.retain_after(future).unwrap(), 0);
    // 重启装载：从锚行续号。
    let store3 = EventsStore::load(p.events_file(), p.events_rotated_file());
    assert_eq!(
        store3.append("e", None, serde_json::json!({})).unwrap(),
        5,
        "高水位锚保住重启续号"
    );
}

/// 续号兜底：当前文件缺席/被清空（轮转改名后崩溃、外部截断）时回读
/// 留档代取 seq 高水位；当前文件在场则不读留档代（它持有最新号）。
#[test]
fn events_store_load_continues_seq_from_rotated_generation() {
    let root = temp_root("events-crash");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    fs::write(
        p.events_rotated_file(),
        concat!(
            r#"{"seq":7,"ts_ms":1,"type":"x","payload":{}}"#,
            "\n",
            r#"{"seq":8,"ts_ms":2,"type":"y","payload":{}}"#,
            "\n",
        ),
    )
    .unwrap();

    // 当前文件缺席 → 回读留档代高水位 8 → 续 9。
    let store = EventsStore::load(p.events_file(), p.events_rotated_file());
    assert_eq!(store.append("z", None, serde_json::json!({})).unwrap(), 9);

    // 当前文件在场：以当前文件为准（留档代号段更小，不参与）。
    fs::write(
        p.events_rotated_file(),
        concat!(r#"{"seq":5000,"ts_ms":3,"type":"big","payload":{}}"#, "\n",),
    )
    .unwrap();
    let store2 = EventsStore::load(p.events_file(), p.events_rotated_file());
    assert_eq!(
        store2.append("w", None, serde_json::json!({})).unwrap(),
        10,
        "当前文件持有最新号"
    );

    // 当前文件被外部清空 → 仍回读留档代（不回卷到 1）。
    fs::write(p.events_file(), "").unwrap();
    let store3 = EventsStore::load(p.events_file(), p.events_rotated_file());
    assert_eq!(
        store3.append("v", None, serde_json::json!({})).unwrap(),
        5001
    );
    // 运行期 reload 同款兜底（当前文件空 → 回读留档代）。
    fs::write(p.events_file(), "").unwrap();
    fs::write(
        p.events_rotated_file(),
        concat!(r#"{"seq":6000,"ts_ms":4,"type":"big2","payload":{}}"#, "\n",),
    )
    .unwrap();
    store3.reload();
    assert_eq!(
        store3.append("u", None, serde_json::json!({})).unwrap(),
        6001
    );
}

/// 轮转：行数触顶改名留一代（旧一代删除），新文件从头写，seq 不归零。
#[test]
fn events_store_rotation_keeps_one_generation() {
    let root = temp_root("events-rotate");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let store = EventsStore::load(p.events_file(), p.events_rotated_file());

    // 写满一帽（恰好 2000 行——还未触顶）。
    for _ in 0..EVENTS_ROTATE_LINES {
        store.append("e", None, serde_json::json!({})).unwrap();
    }
    assert!(!p.events_rotated_file().exists(), "未触顶不轮转");
    assert_eq!(read_events(&p).len() as u64, EVENTS_ROTATE_LINES);

    // 第 2001 行：先轮转（现文件 → 留一代）再写新文件。
    assert_eq!(
        store
            .append("e", None, serde_json::json!({"i": 2001}))
            .unwrap(),
        EVENTS_ROTATE_LINES + 1
    );
    assert!(p.events_rotated_file().exists(), "旧文件改名留一代");
    let rotated = read_events_file(&p.events_rotated_file());
    assert_eq!(rotated.len() as u64, EVENTS_ROTATE_LINES);
    assert_eq!(rotated[0]["seq"], 1);
    let current = read_events(&p);
    assert_eq!(current.len(), 1, "新文件从第 2001 行写起");
    assert_eq!(current[0]["seq"], EVENTS_ROTATE_LINES + 1);

    // 再写满一帽 + 1：上一代被删（只留一代），seq 继续单调。
    for _ in 0..EVENTS_ROTATE_LINES {
        store.append("e", None, serde_json::json!({})).unwrap();
    }
    let last = store.append("e", None, serde_json::json!({})).unwrap();
    assert_eq!(last, 2 * (EVENTS_ROTATE_LINES + 1));
    let rotated = read_events_file(&p.events_rotated_file());
    assert_eq!(rotated.len() as u64, EVENTS_ROTATE_LINES);
    assert_eq!(
        rotated[0]["seq"],
        EVENTS_ROTATE_LINES + 1,
        "留的一代是上一份文件（最早一代已删）"
    );

    // 重启装载：seq 取当前文件尾行最大值（留档代不参与——当前文件持有
    // 最新号），续号不断。
    let store2 = EventsStore::load(p.events_file(), p.events_rotated_file());
    assert_eq!(
        store2.append("after", None, serde_json::json!({})).unwrap(),
        2 * (EVENTS_ROTATE_LINES + 1) + 1
    );
}

// ---------------------------------------------------------------------------
// TTL 连带回收（批次二 A）
// ---------------------------------------------------------------------------

/// 研判史连带删除：文件删除；文件缺席 = 幂等成功。
#[test]
fn analysis_store_remove_issue_idempotent() {
    let root = temp_root("analysis-rm");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let store = AnalysisStore::new(&p.analysis_dir());

    store.remove_issue("iss-never").unwrap();

    let mut issue = Issue::new("local", "a.php", "r1", "strong", "m1", "s1");
    issue.issue_id = "iss-rm-1".into();
    store
        .append(&issue, sample_record("iss-rm-1", "malicious"))
        .unwrap();
    assert!(store.load("iss-rm-1").unwrap().is_some());

    store.remove_issue("iss-rm-1").unwrap();
    assert!(
        store.load("iss-rm-1").unwrap().is_none(),
        "研判文件随议题出册"
    );
    store.remove_issue("iss-rm-1").unwrap();
}

/// TTL 回收锚点：议题（updated_ms）/ 扫描（finished 回落 started）/ 缓存
/// （meta.at_ms）——边界值 cutoff 本身保留（< cutoff 才回收）。
#[test]
fn ttl_remove_anchors_per_store() {
    let root = temp_root("ttl-anchors");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let cutoff = 1_000_000u64;

    // 议题：updated_ms < cutoff 出册；索引同步摘除（同键再命中 = 新议题）。
    let mut issues = IssueStore::load(&p.issues_dir());
    let id_old = match issues
        .upsert("local", "old.php", "r1", "strong", "m1", "s1")
        .unwrap()
    {
        UpsertOutcome::Created(id) => id,
        _ => panic!("首中应为 Created"),
    };
    let id_edge = match issues
        .upsert("local", "edge.php", "r1", "strong", "m2", "s1")
        .unwrap()
    {
        UpsertOutcome::Created(id) => id,
        _ => panic!("首中应为 Created"),
    };
    for (id, ts) in [(&id_old, cutoff - 1), (&id_edge, cutoff)] {
        let mut i = issues.get(id).unwrap().clone();
        i.updated_ms = ts;
        issues.replace(i).unwrap();
    }
    let (removed, errs) = issues.remove_older_than(cutoff);
    assert_eq!(removed, vec![id_old.clone()]);
    assert!(errs.is_empty(), "全量成功零失败明细: {errs:?}");
    assert!(issues.get(&id_old).is_none(), "内存副本出册");
    assert!(issues.get(&id_edge).is_some(), "恰好等于 cutoff 保留");
    assert!(
        !p.issues_dir().join(format!("{id_old}.json")).exists(),
        "盘上文件同删"
    );
    assert!(
        p.issues_dir().join(format!("{id_edge}.json")).exists(),
        "保留议题文件不动"
    );
    // 索引摘除：同幂等键再命中立新议题（不是更新幽灵）。
    assert!(matches!(
        issues
            .upsert("local", "old.php", "r1", "strong", "m1", "s2")
            .unwrap(),
        UpsertOutcome::Created(_)
    ));
    // 空跑零返回（新立议题 updated_ms=now ≥ cutoff，不回收）。
    let (removed, errs) = issues.remove_older_than(cutoff);
    assert!(removed.is_empty());
    assert!(errs.is_empty());
    assert_eq!(issues.all().len(), 2);
    assert!(issues.get(&id_edge).is_some());

    // 扫描：年龄锚 = finished_ms（缺 finished 回落 started_ms）。
    let scans = ScanStore::new(&p.scans_dir());
    let mut finish_new = ScanRun::new("p", "/r"); // 起得早完成得晚 → 锚在完成
    finish_new.started_ms = cutoff - 100;
    finish_new.finished_ms = Some(cutoff + 100);
    finish_new.status = scan_status::COMPLETED.into();
    let mut started_old = ScanRun::new("p", "/r"); // 缺 finished → 回落 started
    started_old.started_ms = cutoff - 1;
    let mut started_edge = ScanRun::new("p", "/r"); // 回落锚恰好等于 cutoff
    started_edge.started_ms = cutoff;
    let mut finish_old = ScanRun::new("p", "/r"); // 完成得早 → 回收
    finish_old.started_ms = cutoff - 500;
    finish_old.finished_ms = Some(cutoff - 1);
    finish_old.status = scan_status::COMPLETED.into();
    for r in [&finish_new, &started_old, &started_edge, &finish_old] {
        scans.save(r).unwrap();
    }
    let (removed, errs) = scans.remove_older_than(cutoff).unwrap();
    assert_eq!(removed, 2);
    assert!(errs.is_empty(), "全量成功零失败明细: {errs:?}");
    let left: Vec<String> = scans
        .load_all()
        .unwrap()
        .into_iter()
        .map(|r| r.scan_id)
        .collect();
    assert_eq!(
        left,
        vec![finish_new.scan_id.clone(), started_edge.scan_id.clone()],
        "起早完成晚的保留（锚=finished）；回落锚等于 cutoff 的保留"
    );
    assert_eq!(
        scans.remove_older_than(cutoff).unwrap(),
        (0, Vec::<String>::new()),
        "空跑零返回"
    );

    // 缓存：meta.at_ms < cutoff 清除；有清除才写透。
    let (mut cache, _) = CacheStore::load(&p.cache_file());
    let entry = |at_ms: u64| {
        let mut r = sample_record("x", "malicious");
        r.meta.at_ms = at_ms;
        CacheEntry {
            rules_fp: "fp".into(),
            core: r.fields.core,
            meta: r.meta,
        }
    };
    cache.put("old", entry(cutoff - 1)).unwrap();
    cache.put("edge", entry(cutoff)).unwrap();
    assert_eq!(cache.remove_older_than(cutoff).unwrap(), 1);
    assert_eq!(cache.total_entries(), 1);
    assert!(cache.get("old", "fp").is_none());
    assert!(cache.get("edge", "fp").is_some());
    assert_eq!(cache.remove_older_than(cutoff).unwrap(), 0);
    let (cache2, _) = CacheStore::load(&p.cache_file());
    assert_eq!(cache2.total_entries(), 1, "清除写透");
}

/// TTL 议题回收**部分失败**契约：一条议题文件删不掉（占位成目录——
/// remove_file 必败）时，成功条目照常出册并进返回清单（研判史连带回收的
/// 输入——不吞成功部分，否则研判文件成永久孤儿），失败条目留册 + 明细进
/// 第二元；障碍清除后下轮 sweep 补回收。
#[test]
fn ttl_issue_partial_failure_keeps_entry_for_retry() {
    let root = temp_root("ttl-partial");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let cutoff = 1_000_000u64;
    let mut issues = IssueStore::load(&p.issues_dir());
    let mut ids = Vec::new();
    for path in ["a.php", "b.php", "c.php"] {
        match issues
            .upsert("local", path, "r1", "strong", path, "s1")
            .unwrap()
        {
            UpsertOutcome::Created(id) => ids.push(id),
            _ => panic!("首中应为 Created"),
        }
    }
    for id in &ids {
        let mut i = issues.get(id).unwrap().clone();
        i.updated_ms = cutoff - 1;
        issues.replace(i).unwrap();
    }

    // 中间那条的文件换成目录（跨平台 remove_file 必败：Windows 拒绝访问 /
    // Unix EISDIR）。
    let blocked = p.issues_dir().join(format!("{}.json", ids[1]));
    fs::remove_file(&blocked).unwrap();
    fs::create_dir(&blocked).unwrap();

    let (removed, errs) = issues.remove_older_than(cutoff);
    assert_eq!(
        removed,
        vec![ids[0].clone(), ids[2].clone()],
        "成功条目按 id 序出册（不因部分失败被吞）"
    );
    assert_eq!(errs.len(), 1, "失败明细逐条进第二元: {errs:?}");
    assert!(errs[0].contains(&ids[1]), "失败明细点名议题: {}", errs[0]);
    assert!(
        issues.get(&ids[1]).is_some(),
        "删除失败的议题留册（不落内存删盘上留的幽灵态）"
    );
    assert!(issues.get(&ids[0]).is_none());
    assert!(issues.get(&ids[2]).is_none());
    assert_eq!(issues.all().len(), 1);

    // 障碍清除 + 议题文件恢复 → 下轮 sweep 补回收。
    let stuck = issues.get(&ids[1]).unwrap().clone();
    fs::remove_dir(&blocked).unwrap();
    issues.replace(stuck).unwrap();
    let (removed, errs) = issues.remove_older_than(cutoff);
    assert_eq!(removed, vec![ids[1].clone()], "留册条目下轮补回收");
    assert!(errs.is_empty());
    assert!(issues.all().is_empty());
    assert!(!p.issues_dir().join(format!("{}.json", ids[1])).exists());
}

/// 权威状态存储的**写透先行**契约（IssueStore 重中 / TargetStore 接入与
/// 转移 / DatasetStore 变更与替换）：盘上落定才提交内存副本。写盘失败
/// （文件占位成目录）时内存副本原样不动——失败的操作重试不被「只在
/// 内存里」的半成品挡路（重名 / 重入史），内存也不领先盘上（TTL 年龄锚、
/// 归档史不因失败写而漂移）。
#[test]
fn authoritative_stores_commit_memory_only_after_persist() {
    use crate::model::{Dataset, dataset_state, target_status};
    let root = temp_root("persist-first");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();

    // --- IssueStore 重中：hit_count 与 TTL 年龄锚都不被失败写推进 ---
    let mut issues = IssueStore::load(&p.issues_dir());
    let id = match issues
        .upsert("local", "a.php", "r1", "strong", "m1", "s1")
        .unwrap()
    {
        UpsertOutcome::Created(id) => id,
        _ => panic!("首中应为 Created"),
    };
    // 年龄锚打哨兵值（同毫秒内的「没变」与「又刷成 now」可区分）。
    let mut seeded = issues.get(&id).unwrap().clone();
    seeded.updated_ms = 7;
    issues.replace(seeded).unwrap();
    let before = issues.get(&id).unwrap().clone();
    let issue_path = p.issues_dir().join(format!("{id}.json"));
    fs::remove_file(&issue_path).unwrap();
    fs::create_dir(&issue_path).unwrap();
    assert!(
        issues
            .upsert("local", "a.php", "r1", "strong", "m1", "s2")
            .is_err(),
        "议题文件写不动 → 重中诚实失败"
    );
    let after = issues.get(&id).unwrap();
    assert_eq!(after.hit_count, before.hit_count, "写盘失败不提交内存");
    assert_eq!(after.last_scan_id, "s1");
    assert_eq!(after.updated_ms, 7, "失败的写不刷新 TTL 年龄锚");
    // 障碍清除 → 重试成功，内存与重装载一致。
    fs::remove_dir(&issue_path).unwrap();
    issues.persist(&before).unwrap();
    match issues
        .upsert("local", "a.php", "r1", "strong", "m1", "s3")
        .unwrap()
    {
        UpsertOutcome::Updated { hit_count, .. } => {
            assert_eq!(hit_count, before.hit_count + 1, "失败的一次不计数")
        }
        _ => panic!("重中应为 Updated"),
    }
    assert_eq!(
        IssueStore::load(&p.issues_dir())
            .get(&id)
            .unwrap()
            .hit_count,
        before.hit_count + 1,
        "成功的写已落盘（重装载与内存一致）"
    );

    // --- TargetStore：失败的接入不进花名册，重试同名不被幽灵挡成重名 ---
    let tpath = p.targets_file();
    let (mut targets, _) = TargetStore::load(&tpath);
    let t = targets.add("TeamA", "10.0.0.1").unwrap();
    fs::remove_file(&tpath).unwrap();
    fs::create_dir(&tpath).unwrap();
    assert!(targets.add("TeamB", "10.0.0.2").is_err(), "接入写盘失败");
    assert_eq!(targets.roster().len(), 2, "失败的目标不进内存花名册");
    assert!(
        targets
            .set_status(&t.target_id, target_status::DISABLED)
            .is_err(),
        "转移写盘失败"
    );
    assert_eq!(
        targets.by_id(&t.target_id).unwrap().status,
        target_status::ACTIVE,
        "失败的状态转移不进内存"
    );
    fs::remove_dir(&tpath).unwrap();
    let t2 = targets.add("TeamB", "10.0.0.2").unwrap();
    assert_eq!(targets.roster().len(), 3);
    let (again, _) = TargetStore::load(&tpath);
    assert!(again.by_id(&t2.target_id).is_some(), "成功接入已写透");
    assert_eq!(again.roster().len(), 3);

    // --- DatasetStore：失败的不追加史（归档失败重试不重复记账）---
    let dpath = p.dataset_file();
    let (mut ds, _) = DatasetStore::load(&dpath);
    ds.update(|d| {
        d.state = dataset_state::LIVE.to_string();
        d.record("init", "season-1");
    })
    .unwrap();
    let snapshot = ds.get().clone();
    fs::remove_file(&dpath).unwrap();
    fs::create_dir(&dpath).unwrap();
    assert!(
        ds.update(|d| {
            d.state = dataset_state::ARCHIVED.to_string();
            d.record("archive", "不应留在内存");
        })
        .is_err()
    );
    assert_eq!(ds.get().state, snapshot.state, "失败的变更不进内存");
    assert_eq!(
        ds.get().history.len(),
        snapshot.history.len(),
        "写盘失败不追加史"
    );
    assert_eq!(ds.get().updated_ms, snapshot.updated_ms);
    assert!(ds.replace(Dataset::fresh(dataset_state::ARCHIVED)).is_err());
    assert_eq!(ds.get().state, snapshot.state, "失败的替换不进内存");
    fs::remove_dir(&dpath).unwrap();
    ds.update(|d| {
        d.state = dataset_state::ARCHIVED.to_string();
        d.record("archive", "赛后归档");
    })
    .unwrap();
    assert_eq!(
        ds.get().history.len(),
        snapshot.history.len() + 1,
        "史只记一次"
    );
    let (disk, _) = DatasetStore::load(&dpath);
    assert_eq!(disk.get().state, dataset_state::ARCHIVED);
    assert_eq!(
        disk.get().history.len(),
        snapshot.history.len() + 1,
        "盘上与内存一致"
    );
}

/// 可解析但缺本机锚点的注册表（手改/半写文件）：装载内存补种 + 诚实注记，
/// **不回写盘**（装载零写副作用——补种随首次变更落盘）。在册目标原样保留
/// （锚点补在队首，不顶掉别人）；空注册表（targets: []）同样补种。
#[test]
fn target_store_without_local_anchor_is_reseeded() {
    use crate::model::target_status;
    let root = temp_root("anchor-reseed");
    let p = StorePaths::new(&root);
    p.ensure().unwrap();
    let tpath = p.targets_file();

    let raw = r#"{"schema_version":1,"targets":[{"schema_version":1,"target_id":"tgt-x","name":"TeamA","direction":"web","status":"active","host":"h"}]}"#;
    fs::write(&tpath, raw).unwrap();

    let (mut store, note) = TargetStore::load(&tpath);
    let note = note.expect("缺锚点必须留诚实注记");
    assert!(note.contains("本机锚点"), "{note}");
    let roster = store.roster();
    assert_eq!(roster.len(), 2, "本机锚点 + TeamA");
    assert_eq!(
        roster[0].target_id,
        crate::model::LOCAL_TARGET_ID,
        "锚点补在队首"
    );
    assert_eq!(roster[0].status, target_status::ACTIVE);
    assert!(
        store.by_id("tgt-x").is_some_and(|t| t.name == "TeamA"),
        "在册目标原样保留"
    );
    // 装载零写副作用：文件未被改写。
    assert_eq!(fs::read_to_string(&tpath).unwrap(), raw);
    // 补种随首次变更落盘：重装载不再注记。
    store.set_status("tgt-x", target_status::DISABLED).unwrap();
    let (again, note) = TargetStore::load(&tpath);
    assert!(note.is_none(), "补种已写透: {note:?}");
    assert_eq!(again.roster().len(), 2);
    assert!(again.by_id(crate::model::LOCAL_TARGET_ID).is_some());

    // 空注册表同样补种。
    fs::write(&tpath, r#"{"schema_version":1,"targets":[]}"#).unwrap();
    let (empty, note) = TargetStore::load(&tpath);
    assert!(note.is_some_and(|n| n.contains("本机锚点")));
    assert_eq!(empty.roster().len(), 1);
    assert_eq!(empty.roster()[0].target_id, crate::model::LOCAL_TARGET_ID);

    // 锚点在场的正常注册表：零注记、零改动。
    fs::write(
        &tpath,
        r#"{"schema_version":1,"targets":[{"schema_version":1,"target_id":"local","name":"本机","direction":"web","status":"active","host":"127.0.0.1"}]}"#,
    )
    .unwrap();
    let (ok, note) = TargetStore::load(&tpath);
    assert!(note.is_none());
    assert_eq!(ok.roster().len(), 1);
}

// ---------------------------------------------------------------------------
// ReconStore / ProbeStore（批次 B——快照三态 + 史册触帽 + 破损行跳过）
// ---------------------------------------------------------------------------

/// 快照存储三态：缺席 None / 落盘读回保真 / 破损单读 honest Err + 清单
/// 跳过带注记 + created 升序。
#[test]
fn recon_store_roundtrip_absent_and_corrupt() {
    let root = temp_root("recon-store");
    let dir = root.join("recons");
    fs::create_dir_all(&dir).unwrap();

    // 缺席 = None（首跑无基线语义）。
    assert!(ReconStore::load(&dir, "rec-none").unwrap().is_none());

    // 落盘 → 读回全字段保真（file_lines 是 diff 基料，投影前只在存储层）。
    let mut snap = crate::model::ReconSnapshot::new("/srv/www");
    snap.tree_hash = "abc123".into();
    snap.files_seen = 7;
    snap.file_lines.push("a.php|3|x".into());
    ReconStore::save(&dir, &snap).unwrap();
    let back = ReconStore::load(&dir, &snap.recon_id).unwrap().unwrap();
    assert_eq!(back.recon_id, snap.recon_id);
    assert_eq!(back.tree_hash, "abc123");
    assert_eq!(back.files_seen, 7);
    assert_eq!(back.file_lines, vec!["a.php|3|x".to_string()]);

    // 清单 created 升序 + 破损文件跳过带注记（单坏文件不毁清单）。
    let mut older = crate::model::ReconSnapshot::new("/srv/www");
    older.created_ms = snap.created_ms - 1000;
    ReconStore::save(&dir, &older).unwrap();
    fs::write(dir.join("rec-bad.json"), "{bad").unwrap();
    let (items, notes) = ReconStore::list(&dir);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].recon_id, older.recon_id, "created 升序");
    assert!(
        notes.iter().any(|n| n.contains("rec-bad")),
        "破损注记点名: {notes:?}"
    );

    // 破损单读 honest Err（快照消费是 diff 决策面——坏数据比没数据危险）。
    let e = ReconStore::load(&dir, "rec-bad").unwrap_err();
    assert!(e.contains("快照解析失败"), "{e}");
}

/// 探测报告存储：触帽 200 行裁剪（史册保最新、最新文件权威）+ 破损史册
/// 行跳过计数 + 最新文件破损 honest Err。
#[test]
fn probe_store_history_cap_and_skipped_lines() {
    let root = temp_root("probe-store");
    let dir = root.join("probes");
    fs::create_dir_all(&dir).unwrap();

    // 缺席 = None（首测无基线语义）。
    assert!(ProbeStore::latest(&dir, "tgt-1").unwrap().is_none());

    // 触帽：201 份 → 史册保最新 200 行，最新文件 = 最后一份。
    for i in 0..201u32 {
        let mut r = crate::model::ProbeReport::new("tgt-1");
        r.rows.push(crate::model::ProbeRow {
            port: i as u16,
            service: "svc".into(),
            status: "closed".into(),
            banner: None,
            latency_ms: 1,
        });
        ProbeStore::record(&dir, &r).unwrap();
    }
    let latest = ProbeStore::latest(&dir, "tgt-1").unwrap().unwrap();
    assert_eq!(latest.rows[0].port, 200, "最新文件 = 最后一份");
    let (hist, skipped) = ProbeStore::history(&dir, "tgt-1");
    assert_eq!(hist.len(), PROBE_HISTORY_CAP);
    assert_eq!(hist.last().unwrap().rows[0].port, 200, "史册尾部 = 最新");
    assert_eq!(hist[0].rows[0].port, 1, "最旧被裁");
    assert_eq!(skipped, 0);

    // 破损史册行：跳过计数诚实（不入回溯面）。
    use std::io::Write as _;
    let hp = dir.join("tgt-1.history.jsonl");
    let mut f = std::fs::OpenOptions::new().append(true).open(&hp).unwrap();
    writeln!(f, "garbage").unwrap();
    drop(f);
    let (hist2, skipped2) = ProbeStore::history(&dir, "tgt-1");
    assert_eq!(hist2.len(), PROBE_HISTORY_CAP);
    assert_eq!(skipped2, 1);

    // 最新文件破损 = honest Err。
    fs::write(dir.join("tgt-1.json"), "{bad").unwrap();
    let e = ProbeStore::latest(&dir, "tgt-1").unwrap_err();
    assert!(e.contains("探测报告解析失败"), "{e}");
}

// ---------------------------------------------------------------------------
// 得分物与提交通道存储（批次 D）
// ---------------------------------------------------------------------------

/// FlagStore round-trip + 状态词表越界 loud + 列装排序 + 破损跳过注记。
#[test]
fn flag_store_roundtrip_state_vocab_and_list() {
    let root = temp_root("flagstore");
    let dir = root.join("flags");
    fs::create_dir_all(&dir).unwrap();
    let mk = |id: &str, state: &str, seen: u64| crate::model::Flag {
        schema_version: SCHEMA_VERSION,
        flag_id: id.to_string(),
        target_id: "local".to_string(),
        content: format!("flag{{{id}}}"),
        state: state.to_string(),
        attempts: 0,
        last_error: None,
        channel_at_ms: None,
        last_resp: None,
        note: None,
        round: None,
        first_seen_ms: seen,
        updated_ms: seen,
    };
    FlagStore::save(&dir, &mk("flg-b", crate::model::flag_state::PENDING, 20)).unwrap();
    FlagStore::save(&dir, &mk("flg-a", crate::model::flag_state::SUBMITTED, 10)).unwrap();
    let loaded = FlagStore::load(&dir, "flg-a").unwrap().unwrap();
    assert_eq!(loaded.content, "flag{flg-a}");
    assert_eq!(loaded.state, crate::model::flag_state::SUBMITTED);
    assert!(
        FlagStore::load(&dir, "flg-none").unwrap().is_none(),
        "缺席 = None"
    );
    // 状态词表越界 = 表损坏 loud。
    fs::write(
        dir.join("flg-bad.json"),
        r#"{"schema_version":1,"flag_id":"flg-bad","target_id":"local","content":"x","state":"weird","first_seen_ms":1,"updated_ms":1}"#,
    )
    .unwrap();
    let e = FlagStore::load(&dir, "flg-bad").unwrap_err();
    assert!(e.contains("状态词表越界"), "{e}");
    // 列装 first_seen 升序 + 破损跳过进注记。
    let (items, notes) = FlagStore::list(&dir);
    assert_eq!(
        items.iter().map(|f| f.flag_id.as_str()).collect::<Vec<_>>(),
        vec!["flg-a", "flg-b"],
        "first_seen 升序"
    );
    assert_eq!(notes.len(), 1, "破损文件进注记");
    assert!(notes[0].contains("flg-bad"), "{}", notes[0]);
}

/// ChannelStore：缺席 = 缺省档（未配置单一形态）；round-trip；破损 loud。
#[test]
fn channel_store_absent_default_roundtrip_and_corrupt_loud() {
    let root = temp_root("channelstore");
    let path = root.join("channel.json");
    let ch = ChannelStore::load(&path).unwrap();
    assert!(ch.url.is_empty(), "缺席 = 未配置");
    assert_eq!(ch.method, "POST");
    assert_eq!(
        ch.effective_timeout_secs(),
        crate::model::CHANNEL_TIMEOUT_SECS_DEFAULT,
        "timeout 0 = 缺省"
    );
    let mut saved = ch.clone();
    saved.url = "http://10.0.0.9:8000/api/flag".to_string();
    saved.body_template = r#"{"flag":"{flag}","token":"{token}"}"#.to_string();
    saved.timeout_secs = crate::model::CHANNEL_TIMEOUT_SECS_CAP + 30;
    ChannelStore::save(&path, &saved).unwrap();
    let loaded = ChannelStore::load(&path).unwrap();
    assert_eq!(loaded.url, saved.url);
    assert_eq!(
        loaded.effective_timeout_secs(),
        crate::model::CHANNEL_TIMEOUT_SECS_CAP,
        "超帽配置生效面钳帽（存储不静默改写）"
    );
    fs::write(&path, "{bad").unwrap();
    let e = ChannelStore::load(&path).unwrap_err();
    assert!(e.contains("提交通道解析失败"), "{e}");
}

// -------------------------------------------------------------------------
// BUG-20261214-015 回归锁：caller id 拼 fs 路径前的单点闸（check_id +
// id_path）——穿越/绝对路径 join 在 store 层死掉，目录外文件不被触达。
// -------------------------------------------------------------------------

/// check_id 拒绝/放行矩阵：路径分隔符与盘符冒号（两平台穿越/绝对路径）、
/// 控制字符、空、超长；自铸 id / 本机常量 / 含点档案名天然通过。
#[test]
fn check_id_rejects_traversal_and_absolute() {
    let ck = crate::model::check_id;
    assert!(ck("", "议题").is_err(), "空 id 拒");
    assert!(ck("../../evil", "议题").is_err(), "POSIX 穿越拒");
    assert!(ck("a/b", "议题").is_err(), "正斜杠拒");
    assert!(ck("a\\b", "议题").is_err(), "反斜杠拒（Windows 穿越/绝对）");
    assert!(ck("C:x", "议题").is_err(), "盘符冒号拒（join 换基）");
    assert!(ck("a:b", "议题").is_err(), "内嵌冒号拒");
    assert!(ck("a\u{0}b", "议题").is_err(), "控制字符拒");
    assert!(ck(&"x".repeat(129), "议题").is_err(), "超长拒");
    // 合法形态：全部放行。
    assert!(
        ck("iss-1730000000000-001", "议题").is_ok(),
        "自铸议题 id 过"
    );
    assert!(ck("local", "目标").is_ok(), "本机常量过");
    assert!(ck("icc2024.v2", "赛制档案").is_ok(), "含点档案名过");
    assert!(
        ck("run-1730000000000-042", "动作运行").is_ok(),
        "自铸运行 id 过"
    );
}

/// entry_delete（工具可达的 fs 删除面）对穿越 id 必须 store 层拒绝——
/// 目录外的同形文件安然无恙（删除原语封死）。
#[test]
fn entry_delete_traversal_id_rejected_victim_intact() {
    let root = temp_root("t015entry");
    let dir = root.join("entries");
    fs::create_dir_all(&dir).unwrap();
    let victim = root.join("victim.json");
    fs::write(&victim, "{}").unwrap();

    let e = EntryStore::delete(&dir, "../../victim").unwrap_err();
    assert!(e.contains("非法字符"), "{e}");
    assert!(victim.exists(), "目录外文件不得被触达");

    // Windows 盘符绝对路径形态同拒。
    let e2 = EntryStore::delete(&dir, "C:victim").unwrap_err();
    assert!(e2.contains("非法字符"), "{e2}");
    assert!(victim.exists(), "盘符形态不得被触达");
}

/// 探测/研判/快照读面对穿越 id 一致拒绝（存在性 oracle 与越界读封死）。
#[test]
fn read_faces_traversal_id_rejected() {
    let root = temp_root("t015read");
    let probes = root.join("probes");
    let analysis = root.join("analysis");
    let recons = root.join("recons");
    for d in [&probes, &analysis, &recons] {
        fs::create_dir_all(d).unwrap();
    }
    let victim = root.join("secret.json");
    fs::write(&victim, "{}").unwrap();

    assert!(ProbeStore::latest(&probes, "../../../secret").is_err());
    let (items, _) = ProbeStore::history(&probes, "../../../secret");
    assert!(items.is_empty(), "史册面对非法 id 空返");
    assert!(
        AnalysisStore::new(&analysis)
            .load("../../../secret")
            .is_err()
    );
    assert!(ReconStore::load(&recons, "../../../secret").is_err());
    assert!(victim.exists(), "目录外文件不被读取触达");
}

/// 自铸合法 id 的正常存取路径不受闸影响（写入/读回/删除照旧）。
#[test]
fn legitimate_ids_roundtrip_unaffected() {
    let root = temp_root("t015ok");
    let dir = root.join("entries");
    fs::create_dir_all(&dir).unwrap();
    let path = super::id_path(&dir, "ent-1730000000000-001", ".json", "入口").unwrap();
    fs::write(&path, "{\"marker\":1}").unwrap();
    let raw = fs::read_to_string(&path).unwrap();
    assert!(raw.contains("marker"), "合法 id 写读照旧");
    assert!(
        EntryStore::delete(&dir, "ent-1730000000000-001").unwrap(),
        "合法 id 删除照旧"
    );
    assert!(!path.exists(), "删除生效");
}
