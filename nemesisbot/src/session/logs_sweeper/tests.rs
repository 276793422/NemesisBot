//! 清扫器测试：TTL 纯函数 / 账本末行判定 / 各族夹具删留 /
//! 全 0 不扫 / meta 配对同删。
//!
//! 纪律对齐：断言**内容**（read_dir 枚举产物）而非目录存在性（Windows
//! 删除挂起幻影：名字仍可枚举的窗口内存在性断言会假红）；read_dir 有序
//! 消费在实现侧已显式排序，这里断言集合不含顺序。

use std::time::{Duration, SystemTime};

use super::{
    LogsTtl, dir_size, is_expired, ledger_tail_is_append, read_logs_ttl, sweep_workspace_logs,
};

fn now() -> SystemTime {
    SystemTime::now()
}

/// 过期时钟：now + 40 天（拨**前**）。
///
/// 方向说明：夹具 mtime = 真实当下、不可回拨（std 无稳定 API，不引
/// filetime），所以把 sweep 的 `now` 参数推进到未来——夹具相对它就是
/// 「40 天前」。拨反（now - 40d）会让 `duration_since(mtime)` 出 Err
/// 恒不超龄，全夹具零删除（首跑）。
fn old_now() -> SystemTime {
    SystemTime::now() + Duration::from_secs(40 * 86400)
}

/// 目录现存文件名集合（断言内容不断言存在性——Windows 幻影容忍）。
fn names(dir: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> = match std::fs::read_dir(dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
            .collect(),
        Err(_) => Vec::new(), // 目录已不存在 = 空集（内容口径）
    };
    v.sort();
    v
}

// —— TTL 纯函数 ——

#[test]
fn ttl_is_expired_boundaries() {
    let t = now();
    assert!(!is_expired(t, 30, t), "零年龄不超龄");
    assert!(
        is_expired(t - Duration::from_secs(30 * 86400), 30, t),
        "恰好 30 天 = 超龄（>= 语义，边界不含糊）"
    );
    assert!(
        !is_expired(t - Duration::from_secs(30 * 86400 - 1), 30, t),
        "差一秒不满 30 天 = 保留"
    );
    assert!(
        !is_expired(t - Duration::from_secs(86400 * 365 * 10), 0, t),
        "ttl=0 = 族关，再老也不删"
    );
    // 时钟回拨形态（mtime 在未来）：duration_since 出错 = 不超龄。
    assert!(!is_expired(t + Duration::from_secs(3600), 7, t));
}

/// BUG-20261113-136 回归锁：config 巨值 `ttl_days` 裸乘回绕曾把
/// `ttl_days * 86400` 精确归零（`2^57 × 86400 = 2^64 × 675 ≡ 0`）→
/// `age >= 0` 恒真 → 该族不分年龄整族误删。饱和乘后巨值语义 = 保留一切。
#[test]
fn ttl_is_expired_huge_config_value_never_expires() {
    let t = now();
    // 精确回绕值：2^57 = 144115188075855872（修复前 `* 86400` 溢出归 0，
    // 100 天前的文件也被判超龄）。
    let wrap_zero = 144115188075855872u64;
    assert!(
        !is_expired(t - Duration::from_secs(100 * 86400), wrap_zero, t),
        "2^57 天巨值 = 保留一切（回绕归 0 曾误判 100 天前文件超龄）"
    );
    assert!(!is_expired(t, wrap_zero, t));
    // u64::MAX（饱和封顶值的来源形态）：同样恒不超龄。
    assert!(!is_expired(
        t - Duration::from_secs(100 * 86400),
        u64::MAX,
        t
    ));
    // 略超溢出阈值的普通巨值（~2.14e14 天 ≈ 58 万年）：同语义。
    assert!(!is_expired(
        t - Duration::from_secs(100 * 86400),
        30_000_000_000_000,
        t
    ));
}

/// BUG-20261113-136 全链锁：session_logs 族配置巨值 → sweep 全链零删除、
/// 夹具原样保留（纯函数锁钉谓词，本锁钉「谓词 → sweep_family 消费端」
/// 不因回绕误删的实际后果面）。
#[test]
fn huge_ttl_config_value_sweeps_nothing() {
    let ws = tempfile::tempdir().unwrap();
    let sl = ws.path().join("logs").join("session_logs");
    std::fs::create_dir_all(&sl).unwrap();
    std::fs::write(sl.join("ancient.jsonl"), "body").unwrap();
    std::fs::write(sl.join("ancient.meta.json"), "{}").unwrap();

    let ttl = LogsTtl {
        session_logs: 144115188075855872, // 2^57：修复前裸乘回绕归 0
        ..LogsTtl::all_disabled_shape()
    };
    let stats = sweep_workspace_logs(ws.path(), &ttl, old_now());
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    assert_eq!(session.deleted, 0, "巨值 TTL = 一件不删: {stats:?}");
    assert_eq!(
        names(&sl),
        vec!["ancient.jsonl", "ancient.meta.json"],
        "夹具原样保留（内容口径）"
    );
}

// —— BUG-20261113-137：dir_size 链接条目不跟随 ——

/// 外指链接钉跳过语义（gc_tests::dir_size_skips_link_entries 同款形态：
/// 自指环在守卫生效时安全、失效则挂死不可断言，外指形态是同一跟随语义
/// 的可断言推论）。junction（Windows，无特权）/ symlink（unix）种进过期
/// 会话条目：旧形态 `Path::is_dir()` 跟随 → 无限递归栈溢出（gateway
/// 崩溃级）+ 外部树字节越界计入；守卫后 sweep 全链零崩溃、只计内部字节。
#[test]
fn dir_size_skips_link_entries_in_swept_session_dir() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let base = tempfile::tempdir().unwrap();
    let outside = base.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("leak.bin"), vec![0u8; 4096]).unwrap();

    // 全链面挂在 request_logs（条目 = 会话目录族，default 14d < 拨前 40d）。
    // session_logs 是平铺文件族，目录夹具走文件臂删除（os error 5）不适用。
    let rl = base.path().join("logs").join("request_logs");
    let entry = rl.join("1730000000_ab12cd34");
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(entry.join("00.request.md"), vec![0u8; 100]).unwrap();

    #[cfg(windows)]
    {
        let junc = entry.join("link");
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junc)
            .arg(&outside)
            .output()
            .expect("run mklink");
        assert!(
            out.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, entry.join("link")).expect("symlink");

    // 谓词面：链接目标树字节不计入（守卫失效时此处 = 4196；环形态挂死）。
    assert_eq!(dir_size(&entry), 100);

    // 全链面：过期会话目录整删（链接条目本身同走——remove_dir_all 不跟随
    // 链接，删的是链接不是目标树），零崩溃、bytes_freed 不含外部树。
    let stats = sweep_workspace_logs(base.path(), &LogsTtl::default(), old_now());
    let req = stats
        .iter()
        .find(|(f, _)| f.name() == "request_logs")
        .unwrap()
        .1;
    assert_eq!(req.deleted, 1, "过期会话目录连链接一起删: {stats:?}");
    assert_eq!(req.bytes_freed, 100, "外部树字节不得计入: {stats:?}");
    assert!(names(&rl).is_empty(), "内容口径：条目已删");
}

// —— BUG-20261127-033：sweep 枚举位点链接不跟随（two_level 穿透删除主害） ——

/// 主害锁：cluster_logs 根级 junction 指向 logs 子树外目录。旧形态
/// `parent.is_file()`（跟随）判否 → `read_dir` 穿链接枚举**外部真实子目录**
/// → 按族 TTL 验龄删除 = 数据破坏面（13-137 修的 dir_size 只是只读统计）。
/// 守卫后：链接条目不分类不穿不入册——外部树原样、链接本体留存。
#[test]
fn two_level_parent_link_not_traversed_no_deletion_through_link() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let base = tempfile::tempdir().unwrap();
    // 外部目录：一个 40 天前的真实子目录 + 一个新文件——按 cluster_logs
    // 默认 14d 验龄，子目录是旧形态的必删目标。
    let outside = base.path().join("outside_data");
    let victim = outside.join("20240101_abcdef");
    std::fs::create_dir_all(&victim).unwrap();
    std::fs::write(victim.join("payload.bin"), vec![0u8; 512]).unwrap();
    std::fs::write(outside.join("fresh.txt"), "keep").unwrap();

    let cl = base.path().join("logs").join("cluster_logs");
    std::fs::create_dir_all(&cl).unwrap();
    plant_link(&cl, "planted", &outside);

    let stats = sweep_workspace_logs(base.path(), &LogsTtl::default(), old_now());
    let c = stats
        .iter()
        .find(|(f, _)| f.name() == "cluster_logs")
        .unwrap()
        .1;
    assert_eq!(c.deleted, 0, "穿透删除被守卫: {stats:?}");
    assert!(
        victim.join("payload.bin").is_file(),
        "外部真实数据必须原样（旧形态在此被删）"
    );
    assert!(outside.join("fresh.txt").is_file(), "外部新文件原样");
    assert!(
        cl.join("planted").exists(),
        "链接本体保守留存（不分类不删不穿）"
    );
}

/// 子层同守卫：真实父目录下的链接子条目（指向外部旧目录）不验龄不删
///——remove_dir_all 顶层虽不穿，删链接本体仍是「未知形态不动」之外的行为。
#[test]
fn two_level_child_link_skipped_external_tree_intact() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let base = tempfile::tempdir().unwrap();
    let outside = base.path().join("outside_data");
    let old_dir = outside.join("ancient");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::write(old_dir.join("data.bin"), vec![0u8; 256]).unwrap();

    let cl = base.path().join("logs").join("cluster_logs");
    let dev = cl.join("node-a");
    std::fs::create_dir_all(&dev).unwrap();
    plant_link(&dev, "escape", &outside);
    // 对照组：真实过期子目录照常删（守卫不误伤正常清扫）。
    let real = dev.join("20240101_real");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("r.log"), "x").unwrap();

    let stats = sweep_workspace_logs(base.path(), &LogsTtl::default(), old_now());
    let c = stats
        .iter()
        .find(|(f, _)| f.name() == "cluster_logs")
        .unwrap()
        .1;
    assert_eq!(c.deleted, 1, "真实过期子目录照常删: {stats:?}");
    assert!(old_dir.join("data.bin").is_file(), "链接目标树原样");
    assert!(dev.join("escape").exists(), "链接本体留存");
    assert!(!dev.join("20240101_real").exists(), "真实目录已删");
}

/// 单层目录族同守卫：request_logs 条目位置的链接（旧形态按目标 mtime 验龄
/// 并删链接本体 + dir_size 穿链接把外部字节谎报进 bytes_freed）——守卫后
/// 链接条目整条跳过。
#[test]
fn flat_family_link_entry_skipped() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let base = tempfile::tempdir().unwrap();
    let outside = base.path().join("outside_data");
    let old_dir = outside.join("ancient_session");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::write(old_dir.join("leak.bin"), vec![0u8; 4096]).unwrap();

    let rl = base.path().join("logs").join("request_logs");
    std::fs::create_dir_all(&rl).unwrap();
    plant_link(&rl, "link_entry", &outside);

    let stats = sweep_workspace_logs(base.path(), &LogsTtl::default(), old_now());
    let req = stats
        .iter()
        .find(|(f, _)| f.name() == "request_logs")
        .unwrap()
        .1;
    assert_eq!(req.deleted, 0, "链接条目整条跳过: {stats:?}");
    assert_eq!(req.bytes_freed, 0, "外部树字节不得计入: {stats:?}");
    assert!(old_dir.join("leak.bin").is_file(), "外部树原样");
    assert!(rl.join("link_entry").exists(), "链接本体留存");
}

/// 单文件族同守卫：heartbeat.log 位置种目录链接——symlink_metadata 判
/// 链接形态整条不动（未知形态，链接目标树不是本族射程）。
#[test]
fn single_file_link_shape_skipped() {
    let _ = tracing_subscriber::fmt().with_test_writer().try_init();
    let base = tempfile::tempdir().unwrap();
    let outside = base.path().join("outside_dir");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("x.txt"), "keep").unwrap();

    let logs_root = base.path().join("logs");
    std::fs::create_dir_all(&logs_root).unwrap();
    plant_link(&logs_root, "heartbeat.log", &outside);

    let stats = sweep_workspace_logs(base.path(), &LogsTtl::default(), old_now());
    let hb = stats
        .iter()
        .find(|(f, _)| f.name() == "heartbeat")
        .unwrap()
        .1;
    assert_eq!(hb.deleted, 0, "链接形态不删: {stats:?}");
    assert!(outside.join("x.txt").is_file(), "外部树原样");
    assert!(logs_root.join("heartbeat.log").exists(), "链接本体留存");
}

/// 链接种植：Windows `mklink /J`（junction，无特权）/ unix symlink。
fn plant_link(at: &std::path::Path, name: &str, target: &std::path::Path) {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(at.join(name))
            .arg(target)
            .output()
            .expect("run mklink");
        assert!(
            out.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, at.join(name)).expect("symlink");
}

// —— 账本末行判定 ——

#[test]
fn ledger_tail_op_judgement() {
    assert!(ledger_tail_is_append(
        br#"{"op":"append","seq":1,"rows":[]}"#
    ));
    // raw byte string 不收非 ASCII，含中文载荷走 str.as_bytes()。
    assert!(!ledger_tail_is_append(
        r#"{"op":"truncate","seq":2,"rows":[{"role":"user","content_sha256":"ab","content":"全文旁证"}]}"#.as_bytes(),
    ));
    assert!(!ledger_tail_is_append(
        br#"{"op":"fork","seq":3,"rows":[]}"#
    ));
    assert!(!ledger_tail_is_append(b"not json at all"), "不可解析=保留");
    assert!(!ledger_tail_is_append(b""), "空文件=保留");
    assert!(!ledger_tail_is_append(b"\n\n"), "全空行=保留");
    // 末空行容忍 + 真实 LedgerEntry 形态（body flatten：op 在顶层，
    // 末行才算——前面的 truncate 行不遮蔽末行 append）。
    let multi = concat!(
        "{\"op\":\"truncate\",\"seq\":1,\"ts\":\"t\",\"actor\":\"a\",\"rows\":[],",
        "\"prev_hash\":\"h\",\"hash\":\"x\"}\n",
        "{\"op\":\"append\",\"seq\":2,\"ts\":\"t\",\"actor\":\"a\",\"rows\":[],",
        "\"prev_hash\":\"x\",\"hash\":\"y\"}\n",
    );
    assert!(ledger_tail_is_append(multi.as_bytes()), "以末行裁决");
}

// —— 夹具删留：平铺文件族（session_logs / boundary / terminal） ——

#[test]
fn flat_family_sweep_deletes_expired_keeps_fresh() {
    let ws = tempfile::tempdir().unwrap();
    let sl = ws.path().join("logs").join("session_logs");
    std::fs::create_dir_all(&sl).unwrap();
    std::fs::write(sl.join("old.jsonl"), "old body").unwrap();
    std::fs::write(sl.join("fresh.jsonl"), "fresh body").unwrap();
    std::fs::write(sl.join("old.meta.json"), "{}").unwrap();

    // 时钟拨老 40 天：三件夹具按 mtime 全部超 30 天 TTL。排序迭代下
    // fresh.jsonl → old.jsonl（连带配对同删 old.meta.json）→ old.meta.json
    // 已消失跳过；配对件计数与正文同权。
    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl {
            session_logs: 30,
            boundary: 30,
            request_logs: 14,
            terminal: 7,
            event_ledger: 30,
            trash: 90,
            gateway: 14,
            cluster_logs: 14,
            eval: 30,
            capture: 30,
            dreaming: 30,
            calibration: 30,
            deliveries: 30,
            heartbeat: 30,
            ziwei: 30,
            exec_checkpoints: 1,
            forge_learn: 30,
            content_safety_patrol: 30,
            events: 30,
            security_baseline: 30,
            behavior_baseline: 30,
            security_alerts: 30,
            session_tree: 30,
            session_tree_cluster: 7,
            session_tree_board: 0,
        },
        old_now(),
    );
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    assert_eq!(
        session.deleted, 3,
        "两正文 + 一配对 sidecar（old.meta.json 经 old.jsonl 配对）: {stats:?}"
    );
    assert_eq!(
        names(&sl),
        Vec::<String>::new(),
        "目录清空（内容口径，Windows 幻影容忍）"
    );
}

#[test]
fn half_expired_sweep_keeps_fresh_deletes_old() {
    let ws = tempfile::tempdir().unwrap();
    let sl = ws.path().join("logs").join("session_logs");
    std::fs::create_dir_all(&sl).unwrap();
    // 两个文件写入时间天然都是「现在」；时钟只拨 8 天 → terminal(7d)
    // 超龄、session_logs(30d) 未超龄 → session 一件不删、terminal 全删。
    let term = ws.path().join("logs").join("terminal");
    std::fs::create_dir_all(&term).unwrap();
    std::fs::write(term.join("pty_1.log"), "io").unwrap();
    std::fs::write(sl.join("live.jsonl"), "live").unwrap();

    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl::default(),
        SystemTime::now() + Duration::from_secs(8 * 86400),
    );
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    let terminal = stats
        .iter()
        .find(|(f, _)| f.name() == "terminal")
        .unwrap()
        .1;
    assert_eq!(session.deleted, 0, "8 天 < 30d：session_logs 一件不删");
    assert_eq!(terminal.deleted, 1, "8 天 >= 7d：terminal 删");
    assert_eq!(names(&sl), vec!["live.jsonl"], "未过期正文保留（内容口径）");
}

#[test]
fn terminal_active_guard_skips_live_audit_handle() {
    // BUG-20261126-112 横向面回归锁：PTY 审计日志在连接生命周期内持
    // append 句柄（活跃守卫在册）；7 天静默会话的 mtime 早过期——Unix
    // unlink 不受打开句柄阻挡，删了会把后续写入引进已断链 inode。守卫
    // 注销后恢复常规 TTL 判定。
    let ws = tempfile::tempdir().unwrap();
    let term = ws.path().join("logs").join("terminal");
    std::fs::create_dir_all(&term).unwrap();
    let audit = term.join("pty_1.log");
    std::fs::write(&audit, "io").unwrap();
    let guard = nemesis_utils::active_files::ActiveFile::acquire(audit.clone());

    let ttl = LogsTtl::default();
    let stats = sweep_workspace_logs(
        ws.path(),
        &ttl,
        SystemTime::now() + Duration::from_secs(8 * 86400),
    );
    let terminal = stats
        .iter()
        .find(|(f, _)| f.name() == "terminal")
        .unwrap()
        .1;
    assert_eq!(
        terminal.deleted, 0,
        "活跃守卫在册：超龄审计日志跳过不删，{stats:?}"
    );
    assert_eq!(names(&term), vec!["pty_1.log"]);

    drop(guard);
    let stats = sweep_workspace_logs(
        ws.path(),
        &ttl,
        SystemTime::now() + Duration::from_secs(8 * 86400),
    );
    let terminal = stats
        .iter()
        .find(|(f, _)| f.name() == "terminal")
        .unwrap()
        .1;
    assert_eq!(terminal.deleted, 1, "守卫注销：恢复常规 TTL 判定");
    assert_eq!(names(&term), Vec::<String>::new());
}

#[test]
fn session_meta_sidecar_pairs_with_body_deletion() {
    let ws = tempfile::tempdir().unwrap();
    let sl = ws.path().join("logs").join("session_logs");
    std::fs::create_dir_all(&sl).unwrap();
    // 正文旧、sidecar「新」在 mtime 口径下不可造（不引 filetime）——
    // 用 mtime 全旧的正文 + 限量窗口验证配对：正文删 → sidecar 无论
    // 自身年龄都跟走。这里直接验「配对同删」语义本身。
    std::fs::write(sl.join("gone.jsonl"), "body").unwrap();
    std::fs::write(sl.join("gone.meta.json"), "{}").unwrap();
    std::fs::write(sl.join("orphan.meta.json"), "{}").unwrap(); // 无正文孤儿：按自身年龄走常规判定

    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    assert_eq!(
        session.deleted, 3,
        "正文 + 配对 sidecar + 孤儿 sidecar 全删: {stats:?}"
    );
    assert_eq!(
        names(&sl),
        Vec::<String>::new(),
        "目录清空（内容口径，幻影容忍）"
    );
}

/// 删除残留修复（2026-11-19）级联回归锁：session_logs 正文 TTL 删除
/// 成功后，event_ledger 账本与 store json 按同构 stem 命名跟随删（
/// SessionLogCascade）。隔离证明设计：ledger 夹具内容为非 append 尾行
///（`ledger_tail_is_append` = false）→ event_ledger 族自身**保留**它们
///（family.deleted == 0），级联成为其唯一删除路径；sessions/ 下 store
/// json 不属任何清扫族，级联同样是唯一删除路径。FTS 面经
/// `invalidate_session_stem`（stem 精确 DELETE；测试进程真实 home 无
/// history_index.db 时缺席短路零触碰，有 DB 时 stem "old"/"ctrl" 与
/// 真实会话 stem 不同域 = 无行命中 no-op）。
#[test]
fn session_logs_sweep_cascades_ledger_and_store_json() {
    let ws = tempfile::tempdir().unwrap();
    let sl = ws.path().join("logs").join("session_logs");
    let el = ws.path().join("logs").join("event_ledger");
    let sessions = nemesis_path::resolve_sessions_dir_in_workspace(ws.path());
    std::fs::create_dir_all(&sl).unwrap();
    std::fs::create_dir_all(&el).unwrap();
    std::fs::create_dir_all(&sessions).unwrap();
    // 两个会话条目：old 带 meta sidecar、ctrl 只裸正文（级联不依赖
    // sidecar 在场）。ledger / store json 按 stem 同构命名预置。
    std::fs::write(sl.join("old.jsonl"), "old body").unwrap();
    std::fs::write(sl.join("old.meta.json"), "{}").unwrap();
    std::fs::write(sl.join("ctrl.jsonl"), "ctrl body").unwrap();
    std::fs::write(el.join("old.jsonl"), "not a ledger tail").unwrap();
    std::fs::write(el.join("ctrl.jsonl"), "not a ledger tail").unwrap();
    std::fs::write(sessions.join("old.json"), r#"{"id":"old"}"#).unwrap();
    std::fs::write(sessions.join("ctrl.json"), r#"{"id":"ctrl"}"#).unwrap();

    // 拍 1（时钟拨老 40 天）：正文全超 30d 删 → 级联跟随。
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    let ledger = stats
        .iter()
        .find(|(f, _)| f.name() == "event_ledger")
        .unwrap()
        .1;
    assert_eq!(
        session.deleted, 3,
        "两正文 + old 的 meta sidecar（配对同删）: {stats:?}"
    );
    assert_eq!(
        ledger.deleted, 0,
        "非 append 尾行账本被本族保留（级联是唯一删除路径的前提）: {stats:?}"
    );
    assert_eq!(
        names(&el),
        Vec::<String>::new(),
        "ledger 两件由级联跟随删（内容口径）"
    );
    assert_eq!(
        names(&sessions),
        Vec::<String>::new(),
        "store json 两件由级联跟随删（内容口径）"
    );

    // 拍 2（时钟拨 8 天 < 30d）：正文存活 → 级联不得触发。三面夹具
    // 重建后全部原样保留（ledger 本族 8d < 30d 同样保留）。
    std::fs::write(sl.join("old.jsonl"), "live body").unwrap();
    std::fs::write(el.join("old.jsonl"), "not a ledger tail").unwrap();
    std::fs::write(sessions.join("old.json"), r#"{"id":"old"}"#).unwrap();
    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl::default(),
        SystemTime::now() + Duration::from_secs(8 * 86400),
    );
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    assert_eq!(session.deleted, 0, "正文存活: {stats:?}");
    assert!(sl.join("old.jsonl").is_file(), "正文保留");
    assert!(el.join("old.jsonl").is_file(), "ledger 不被误级联");
    assert!(sessions.join("old.json").is_file(), "store json 不被误级联");
}

// —— request_logs：会话目录形态 ——

#[test]
fn request_logs_sweeps_session_dirs_whole() {
    let ws = tempfile::tempdir().unwrap();
    let rl = ws.path().join("logs").join("request_logs");
    // 目录族验证点 = 整目录删 + 内部文件计字节；「新鲜目录」形态无法与
    // 过期目录在单拍共存（时钟拨老对全夹具生效，mtime 不可回拨）——
    // 未过期保留语义由 half_expired 测试在 session/terminal 族覆盖。
    let a = rl.join("1729000000_aaaa");
    let b = rl.join("1729000001_bbbb");
    std::fs::create_dir_all(a.join("nested")).unwrap();
    std::fs::write(a.join("00.request.md"), "req").unwrap();
    std::fs::write(a.join("nested").join("01.AI.Response.raw.json"), "{}").unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(b.join("00.request.md"), "req").unwrap();

    // 时钟拨 20 天：request_logs(14d) 两目录都删；boundary(30d) 不动。
    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl::default(),
        SystemTime::now() + Duration::from_secs(20 * 86400),
    );
    let req = stats
        .iter()
        .find(|(f, _)| f.name() == "request_logs")
        .unwrap()
        .1;
    assert_eq!(req.deleted, 2, "会话目录整删（含 nested）: {stats:?}");
    assert!(req.bytes_freed > 0, "释放字节按内部文件累计");
    assert_eq!(names(&rl), Vec::<String>::new(), "内容口径：目录族清空");
}

// —— cluster_logs：双层目录（{device}/{ts_ms}_{task}/，2026-11-06 补族） ——

#[test]
fn cluster_logs_two_level_sweeps_task_dirs_and_empty_devices() {
    let ws = tempfile::tempdir().unwrap();
    let cl = ws.path().join("logs").join("cluster_logs");
    let dev_a = cl.join("node-a");
    let dev_b = cl.join("node-b");
    let ta = dev_a.join("1729000000_100");
    let tb = dev_b.join("1729000001_101");
    std::fs::create_dir_all(&ta).unwrap();
    std::fs::create_dir_all(&tb).unwrap();
    std::fs::write(ta.join("00.request.md"), "req").unwrap();
    std::fs::write(tb.join("00.request.md"), "req").unwrap();
    // 意外平铺文件：保守不删。
    std::fs::write(dev_a.join("stray.txt"), "keep").unwrap();

    // 时钟拨 20 天：两任务目录(14d)全删；node-b 清空成空壳被摘除；
    // node-a 因 stray.txt 非空保留（意外平铺文件保守不动）。
    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl::default(),
        SystemTime::now() + Duration::from_secs(20 * 86400),
    );
    let cl_stats = stats
        .iter()
        .find(|(f, _)| f.name() == "cluster_logs")
        .unwrap()
        .1;
    assert_eq!(cl_stats.deleted, 2, "两任务目录整删: {stats:?}");
    assert!(cl_stats.bytes_freed > 0, "释放字节按任务目录内容累计");
    assert_eq!(names(&dev_a), vec!["stray.txt"], "意外平铺文件保守保留");
    assert_eq!(
        names(&cl),
        vec!["node-a"],
        "node-b 空壳摘除；node-a 留（非空）"
    );

    // 二拍：清掉 stray 后 node-a 也成空壳被摘（零删除零 failed——空壳
    // 只是名字壳，摘除失败也不计 failed）。
    std::fs::remove_file(dev_a.join("stray.txt")).unwrap();
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let cl_stats = stats
        .iter()
        .find(|(f, _)| f.name() == "cluster_logs")
        .unwrap()
        .1;
    assert_eq!(cl_stats.deleted, 0);
    assert_eq!(cl_stats.failed, 0, "空壳摘除失败不产生 failed 计数");
    assert_eq!(
        names(&cl),
        Vec::<String>::new(),
        "空壳设备目录摘除（内容口径）"
    );
}

#[test]
fn cluster_legacy_daily_log_active_guard_skips_live_handle() {
    // BUG-20261126-112 横向面回归锁：cluster_log.rs 持常驻句柄（按日轮换
    // 只建不删），ClusterLogs 族 14d TTL 删根下 legacy 每日事件流前查
    // active_files 跳过——静默 gateway（14 天零集群条目）mtime 照旧过期，
    // Unix unlink 不受打开句柄阻挡。守卫注销后恢复可清扫。
    let ws = tempfile::tempdir().unwrap();
    let cl = ws.path().join("logs").join("cluster_logs");
    std::fs::create_dir_all(&cl).unwrap();
    let legacy = cl.join("cluster_2026-11-01.log");
    std::fs::write(
        &legacy, "{}
",
    )
    .unwrap();
    let guard = nemesis_utils::active_files::ActiveFile::acquire(legacy.clone());

    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl::default(),
        SystemTime::now() + Duration::from_secs(20 * 86400),
    );
    let cl_stats = stats
        .iter()
        .find(|(f, _)| f.name() == "cluster_logs")
        .unwrap()
        .1;
    assert_eq!(
        cl_stats.deleted, 0,
        "活跃守卫在册：超龄 legacy 日志跳过不删，{stats:?}"
    );
    assert!(legacy.exists());

    drop(guard);
    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl::default(),
        SystemTime::now() + Duration::from_secs(20 * 86400),
    );
    let cl_stats = stats
        .iter()
        .find(|(f, _)| f.name() == "cluster_logs")
        .unwrap()
        .1;
    assert_eq!(cl_stats.deleted, 1, "守卫注销：恢复常规 TTL 判定");
    assert!(!legacy.exists());
}

// —— gateway / eval：2026-11-06 横扫补族 ——

#[test]
fn gateway_and_eval_families_sweep() {
    let ws = tempfile::tempdir().unwrap();
    let gw = ws.path().join("logs").join("gateway");
    std::fs::create_dir_all(&gw).unwrap();
    // 真实命名形态：tracing-appender {prefix}.YYYY-MM-DD（无 .log 后缀，
    // common.rs 滚动前缀 = 文件 stem）。
    std::fs::write(gw.join("nemesisbot.2026-01-01"), "{}").unwrap();
    let ev = ws.path().join("logs").join("eval");
    let report = ev.join("1729000000_demo-skill");
    std::fs::create_dir_all(&report).unwrap();
    std::fs::write(report.join("assessment.json"), "{}").unwrap();

    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let gateway = stats.iter().find(|(f, _)| f.name() == "gateway").unwrap().1;
    let eval = stats.iter().find(|(f, _)| f.name() == "eval").unwrap().1;
    assert_eq!(
        gateway.deleted, 1,
        "滚动日志文件删（40d >= 14d）: {stats:?}"
    );
    assert_eq!(eval.deleted, 1, "评估报告目录整删（40d >= 30d）: {stats:?}");
    assert_eq!(names(&gw), Vec::<String>::new());
    assert_eq!(names(&ev), Vec::<String>::new());
}

// —— capture：双层目录（{session}/{ts}_{signal}/，2026-11-06 二轮补族） ——

#[test]
fn capture_two_level_sweeps_signal_dirs_and_empty_sessions() {
    let ws = tempfile::tempdir().unwrap();
    let cap = ws.path().join("logs").join("capture");
    let sess_a = cap.join("agent_main_session_aaaa");
    let sess_b = cap.join("agent_main_session_bbbb");
    let sig_a = sess_a.join("1729000000_tool_end");
    let sig_b = sess_b.join("1729000001_exec_fail");
    std::fs::create_dir_all(&sig_a).unwrap();
    std::fs::create_dir_all(&sig_b).unwrap();
    std::fs::write(sig_a.join("frame.json"), "{}").unwrap();
    std::fs::write(sig_b.join("frame.json"), "{}").unwrap();
    // 意外平铺文件：保守不删。
    std::fs::write(sess_a.join("stray.txt"), "keep").unwrap();

    // 时钟拨 40 天：两信号目录(30d)全删；sess_b 清空成空壳被摘除；
    // sess_a 因 stray.txt 非空保留（意外平铺文件保守不动）。
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let cap_stats = stats.iter().find(|(f, _)| f.name() == "capture").unwrap().1;
    assert_eq!(cap_stats.deleted, 2, "两信号目录整删: {stats:?}");
    assert_eq!(names(&sess_a), vec!["stray.txt"], "意外平铺文件保守保留");
    assert_eq!(
        names(&cap),
        vec!["agent_main_session_aaaa"],
        "sess_b 空壳摘除；sess_a 留（非空）"
    );

    // 二拍：清掉 stray 后 sess_a 也成空壳被摘（零删除零 failed——空壳
    // 只是名字壳，摘除失败也不计 failed）。
    std::fs::remove_file(sess_a.join("stray.txt")).unwrap();
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let cap_stats = stats.iter().find(|(f, _)| f.name() == "capture").unwrap().1;
    assert_eq!(cap_stats.deleted, 0);
    assert_eq!(cap_stats.failed, 0, "空壳摘除失败不产生 failed 计数");
    assert_eq!(
        names(&cap),
        Vec::<String>::new(),
        "空壳 session 目录摘除（内容口径）"
    );
}

// —— dreaming / calibration / deliveries：2026-11-06 二轮补族 ——

#[test]
fn dreaming_calibration_deliveries_families_sweep() {
    let ws = tempfile::tempdir().unwrap();
    let dr = ws.path().join("logs").join("dreaming");
    std::fs::create_dir_all(&dr).unwrap();
    std::fs::write(dr.join("sweep_1729000000.json"), "{}").unwrap();
    let cal = ws.path().join("logs").join("calibration");
    let report = cal.join("1729000000");
    std::fs::create_dir_all(&report).unwrap();
    std::fs::write(report.join("report.json"), "{}").unwrap();
    std::fs::write(report.join("report.md"), "# report").unwrap();
    let dv = ws.path().join("logs").join("deliveries");
    std::fs::create_dir_all(&dv).unwrap();
    std::fs::write(dv.join("task-42.patch"), "diff").unwrap();

    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let dreaming = stats
        .iter()
        .find(|(f, _)| f.name() == "dreaming")
        .unwrap()
        .1;
    let calibration = stats
        .iter()
        .find(|(f, _)| f.name() == "calibration")
        .unwrap()
        .1;
    let deliveries = stats
        .iter()
        .find(|(f, _)| f.name() == "deliveries")
        .unwrap()
        .1;
    assert_eq!(
        dreaming.deleted, 1,
        "dreaming 平铺报告文件删（40d >= 30d）: {stats:?}"
    );
    assert_eq!(calibration.deleted, 1, "校准报告目录整删: {stats:?}");
    assert!(calibration.bytes_freed > 0, "释放字节按目录内文件累计");
    assert_eq!(deliveries.deleted, 1, "patch 留底文件删: {stats:?}");
    assert_eq!(names(&dr), Vec::<String>::new());
    assert_eq!(names(&cal), Vec::<String>::new());
    assert_eq!(names(&dv), Vec::<String>::new());
}

// —— cluster_logs 根级 legacy 每日事件流：三轮补族 ——

#[test]
fn cluster_logs_legacy_daily_files_sweep_root_flat() {
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().join("logs").join("cluster_logs");
    // legacy 每日事件流（cluster_log.rs 按日轮换形态）+ 未知平铺文件 +
    // 双层正常条目同根共存。
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("cluster_2026-10-01.log"), "legacy events").unwrap();
    std::fs::write(root.join("stray.bin"), "unknown form").unwrap();
    let device = root.join("Device-A").join("1729000000_task-1");
    std::fs::create_dir_all(&device).unwrap();
    std::fs::write(device.join("00.request.md"), "req").unwrap();

    // 拍 1（时钟拨老 40 天）：legacy 旧日文件删、未知平铺保守保留、
    // 双层任务目录整删。
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let cluster = stats
        .iter()
        .find(|(f, _)| f.name() == "cluster_logs")
        .unwrap()
        .1;
    assert_eq!(
        cluster.deleted, 2,
        "legacy 旧日文件 + 任务目录各计 1 件: {stats:?}"
    );
    assert_eq!(
        names(&root),
        vec!["stray.bin"],
        "根级只留未知形态（保守不动）"
    );

    // 拍 2：重建当日 legacy 文件（mtime = 现下）+ 时钟拨 8 天（< 14d
    // TTL）→ 保留零删（当日文件永不被误删——写方持久句柄按日轮换，
    // 旧日文件句柄已 drop，删除安全）。
    std::fs::write(root.join("cluster_2026-11-06.log"), "today").unwrap();
    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl::default(),
        SystemTime::now() + Duration::from_secs(8 * 86400),
    );
    let cluster = stats
        .iter()
        .find(|(f, _)| f.name() == "cluster_logs")
        .unwrap()
        .1;
    assert_eq!(cluster.deleted, 0, "当日 legacy 文件新鲜保留: {stats:?}");
    assert_eq!(names(&root), vec!["cluster_2026-11-06.log", "stray.bin"]);
}

// —— heartbeat / ziwei / exec_checkpoints：三轮补族 ——

#[test]
fn heartbeat_ziwei_exec_checkpoints_families_sweep() {
    let ws = tempfile::tempdir().unwrap();
    let logs = ws.path().join("logs");
    // heartbeat 单文件 + ziwei 三根（notify.jsonl + reports 两棵树）+
    // exec_checkpoints 崩溃孤儿目录 + reports 用户点名输出（域外对照）。
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("heartbeat.log"), "beat").unwrap();
    std::fs::create_dir_all(logs.join("ziwei")).unwrap();
    std::fs::write(logs.join("ziwei").join("notify.jsonl"), "{\"t\":1}").unwrap();
    let verify = ws
        .path()
        .join("reports")
        .join("ziwei-verify")
        .join("prof-1");
    std::fs::create_dir_all(&verify).unwrap();
    std::fs::write(verify.join("verify_ab12cd34.json"), "{}").unwrap();
    let recover = ws
        .path()
        .join("reports")
        .join("ziwei-recover")
        .join("prof-1");
    std::fs::create_dir_all(&recover).unwrap();
    std::fs::write(recover.join("recover_1729000000.md"), "# recover").unwrap();
    std::fs::write(
        ws.path().join("reports").join("custom_export.jsonl"),
        "user-named deliverable",
    )
    .unwrap();
    let ecp = logs.join("exec_checkpoints").join("NB-101.git");
    std::fs::create_dir_all(ecp.join("objects")).unwrap();
    std::fs::write(ecp.join("objects").join("pack-1"), "git bytes").unwrap();

    // 拍 1（时钟拨老 40 天）：heartbeat 删 1、ziwei 删 3（jsonl + 两棵
    // profile 树）、exec_checkpoints 删 1（40d >= 1d 短闸）；用户点名
    // 输出 custom_export.jsonl 不在射程。
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let heartbeat = stats
        .iter()
        .find(|(f, _)| f.name() == "heartbeat")
        .unwrap()
        .1;
    let ziwei = stats.iter().find(|(f, _)| f.name() == "ziwei").unwrap().1;
    let exec_ck = stats
        .iter()
        .find(|(f, _)| f.name() == "exec_checkpoints")
        .unwrap()
        .1;
    assert_eq!(heartbeat.deleted, 1, "heartbeat.log 单文件删: {stats:?}");
    assert_eq!(
        ziwei.deleted, 3,
        "notify.jsonl + 两棵 profile 报告树各 1: {stats:?}"
    );
    assert_eq!(exec_ck.deleted, 1, "崩溃孤儿 .git 目录整删: {stats:?}");
    assert_eq!(heartbeat.failed + ziwei.failed + exec_ck.failed, 0);
    assert_eq!(
        names(&ws.path().join("reports")),
        vec!["custom_export.jsonl", "ziwei-recover", "ziwei-verify"],
        "profile 树清空、根空壳保留（与目录族同构）；{{dest}} 用户点名输出在"
    );
    assert_eq!(
        names(&verify),
        Vec::<String>::new(),
        "ziwei-verify 内容清空"
    );
    assert_eq!(
        names(&recover),
        Vec::<String>::new(),
        "ziwei-recover 内容清空"
    );
    assert_eq!(names(&logs.join("exec_checkpoints")), Vec::<String>::new());

    // 拍 2：重建 heartbeat.log + notify.jsonl（mtime = 现下）+ 时钟拨
    // 8 天（< 30d）→ 单文件/混合根零删保留。exec_checkpoints TTL=1
    // 短闸不重建（8d 时钟下新鲜夹具也超龄 = 短闸快清的设计语义，拍 1
    // 已验删面）。
    std::fs::write(logs.join("heartbeat.log"), "beat").unwrap();
    std::fs::write(logs.join("ziwei").join("notify.jsonl"), "{\"t\":2}").unwrap();
    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl::default(),
        SystemTime::now() + Duration::from_secs(8 * 86400),
    );
    let heartbeat = stats
        .iter()
        .find(|(f, _)| f.name() == "heartbeat")
        .unwrap()
        .1;
    let ziwei = stats.iter().find(|(f, _)| f.name() == "ziwei").unwrap().1;
    assert_eq!(heartbeat.deleted, 0, "新鲜 heartbeat.log 保留: {stats:?}");
    assert_eq!(ziwei.deleted, 0, "新鲜 notify.jsonl 保留: {stats:?}");
    assert!(
        logs.join("heartbeat.log").is_file(),
        "heartbeat.log 原样在（拍 2 从未删过，无幻影窗口）"
    );
    assert_eq!(names(&logs.join("ziwei")), vec!["notify.jsonl"]);
}

// —— event_ledger：超龄且末行 append ——

#[test]
fn event_ledger_deletes_only_append_tails() {
    let ws = tempfile::tempdir().unwrap();
    let el = ws.path().join("logs").join("event_ledger");
    std::fs::create_dir_all(&el).unwrap();
    std::fs::write(
        el.join("append_tail.jsonl"),
        "{\"op\":\"append\",\"seq\":1,\"ts\":\"t\",\"actor\":\"a\",\"rows\":[],\"prev_hash\":\"h\",\"hash\":\"x\"}\n",
    )
    .unwrap();
    std::fs::write(
        el.join("truncate_tail.jsonl"),
        "{\"op\":\"truncate\",\"seq\":2,\"ts\":\"t\",\"actor\":\"a\",\"rows\":[{\"role\":\"user\",\"content_sha256\":\"ab\",\"content\":\"唯一旁证\"}],\"prev_hash\":\"x\",\"hash\":\"y\"}\n",
    )
    .unwrap();
    std::fs::write(el.join("garbage.jsonl"), "不是账本").unwrap();

    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let ledger = stats
        .iter()
        .find(|(f, _)| f.name() == "event_ledger")
        .unwrap()
        .1;
    assert_eq!(ledger.deleted, 1, "只有末行 append 的账本删: {stats:?}");
    assert_eq!(
        names(&el),
        vec!["garbage.jsonl", "truncate_tail.jsonl"],
        "truncate 旁证与不可解析账本保留（内容口径）"
    );
}

// —— 全 0 = 完全不扫 ——

#[test]
fn all_zero_ttl_sweeps_nothing() {
    let ws = tempfile::tempdir().unwrap();
    let sl = ws.path().join("logs").join("session_logs");
    std::fs::create_dir_all(&sl).unwrap();
    std::fs::write(sl.join("ancient.jsonl"), "body").unwrap();

    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::all_disabled_shape(), old_now());
    assert!(
        stats.iter().all(|(_, s)| s.deleted == 0 && s.failed == 0),
        "十九族全 0 = 零触碰: {stats:?}"
    );
    assert_eq!(names(&sl), vec!["ancient.jsonl"], "夹具原样保留");
}

// —— trash：回收站条目目录（90d） ——

#[test]
fn trash_family_sweeps_entry_dirs_and_outlives_other_families() {
    let ws = tempfile::tempdir().unwrap();
    // 条目形态 = chat_trash 真实布局：logs/trash/sessions/{ms}_{safe}/
    // 内 chat.jsonl + trash.json 清单。
    let tr = ws.path().join("logs").join("trash").join("sessions");
    let entry = tr.join("1729000000_agent_main_session_aaaa");
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(
        entry.join("chat.jsonl"),
        "{\"role\":\"user\",\"content\":\"x\"}\n",
    )
    .unwrap();
    std::fs::write(entry.join("trash.json"), "{}").unwrap();

    // 时钟拨 40 天：其余族全部超龄（默认 7~30d），trash(90d) 未超龄——
    // 「回收站保留期长于所有日志族」的既定语义在此被单独钉住。
    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl::default(),
        SystemTime::now() + Duration::from_secs(40 * 86400),
    );
    let trash = stats.iter().find(|(f, _)| f.name() == "trash").unwrap().1;
    assert_eq!(trash.deleted, 0, "40 天 < 90d：回收站一件不删: {stats:?}");
    assert_eq!(
        names(&tr),
        vec!["1729000000_agent_main_session_aaaa"],
        "条目保留（内容口径）"
    );

    // 时钟拨 100 天：trash 超龄 → 整目录删（清单 + 三件套副本同走）。
    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl::default(),
        SystemTime::now() + Duration::from_secs(100 * 86400),
    );
    let trash = stats.iter().find(|(f, _)| f.name() == "trash").unwrap().1;
    assert_eq!(trash.deleted, 1, "100 天 >= 90d：条目整目录删: {stats:?}");
    assert!(trash.bytes_freed > 0, "释放字节按条目内文件累计");
    assert_eq!(names(&tr), Vec::<String>::new(), "内容口径：回收站清空");
}

/// trash 族 TTL 删除必须走 trash_purge_in 单点：带清单条目删除时把
/// sessions/ 下 live todo 孤儿一并清掉（修复前入站的旧形态条目无 todo
/// 副本，孤儿只能靠 purge 收敛）；无清单条目 = 原键不可信寻址，孤儿
/// 诚实保留（purge 同语义）。孤儿寻址用 nemesis-path 真相源落位。
#[test]
fn trash_sweep_purges_live_todo_orphan_with_entry() {
    let ws = tempfile::tempdir().unwrap();
    let tr = ws.path().join("logs").join("trash").join("sessions");
    let sessions = nemesis_path::resolve_sessions_dir_in_workspace(ws.path());

    // 条目 A：带清单（旧形态——无 todo 副本在条目内）+ sessions/ 下
    // live 孤儿。清单指向的键是唯一寻址线索。
    let entry_a = tr.join("1729000000_agent_main_session_legacy");
    std::fs::create_dir_all(&entry_a).unwrap();
    std::fs::write(entry_a.join("chat.jsonl"), "x").unwrap();
    std::fs::write(
        entry_a.join("trash.json"),
        r#"{"original_session_key":"agent:main:session:legacy","deleted_at_ms":1729000000}"#,
    )
    .unwrap();
    let orphan_a =
        nemesis_path::session_todo_file_in_workspace(ws.path(), "agent:main:session:legacy");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(&orphan_a, "[]").unwrap();

    // 条目 B：无清单（孤儿目录形态）。任何 live 孤儿都无法经它寻址。
    let entry_b = tr.join("1729000001_agent_main_session_ghost");
    std::fs::create_dir_all(&entry_b).unwrap();
    std::fs::write(entry_b.join("chat.jsonl"), "x").unwrap();
    let orphan_b =
        nemesis_path::session_todo_file_in_workspace(ws.path(), "agent:main:session:ghost");
    std::fs::write(&orphan_b, "[]").unwrap();

    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl::default(),
        SystemTime::now() + Duration::from_secs(100 * 86400),
    );
    let trash = stats.iter().find(|(f, _)| f.name() == "trash").unwrap().1;
    assert_eq!(trash.deleted, 2, "两条目都超 90d：全删: {stats:?}");
    assert_eq!(names(&tr), Vec::<String>::new(), "回收站清空（内容口径）");
    // A 的孤儿随条目收敛消失；B 无清单不可寻址，孤儿诚实保留。
    assert!(!orphan_a.exists(), "带清单条目的 live todo 孤儿随删收敛");
    assert!(
        orphan_b.exists(),
        "无清单条目不可寻址：孤儿保留（purge 同语义）"
    );
}

// —— 限量：单族单拍不超过 200 件 ——

#[test]
fn per_sweep_cap_bounds_deletions() {
    let ws = tempfile::tempdir().unwrap();
    let term = ws.path().join("logs").join("terminal");
    std::fs::create_dir_all(&term).unwrap();
    for i in 0..230 {
        std::fs::write(term.join(format!("pty_{i:04}.log")), "io").unwrap();
    }
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let terminal = stats
        .iter()
        .find(|(f, _)| f.name() == "terminal")
        .unwrap()
        .1;
    assert_eq!(terminal.deleted, 200, "单拍限量 200");
    assert_eq!(names(&term).len(), 30, "余量交下拍（内容口径）");
}

impl LogsTtl {
    /// 测试助记：十九族全 0 形态。
    fn all_disabled_shape() -> Self {
        Self {
            session_logs: 0,
            boundary: 0,
            request_logs: 0,
            terminal: 0,
            event_ledger: 0,
            trash: 0,
            gateway: 0,
            cluster_logs: 0,
            eval: 0,
            capture: 0,
            dreaming: 0,
            calibration: 0,
            deliveries: 0,
            heartbeat: 0,
            ziwei: 0,
            exec_checkpoints: 0,
            forge_learn: 0,
            content_safety_patrol: 0,
            events: 0,
            security_baseline: 0,
            behavior_baseline: 0,
            security_alerts: 0,
            session_tree: 0,
            session_tree_cluster: 0,
            session_tree_board: 0,
        }
    }
}

// ---------------------------------------------------------------------------
// read_logs_ttl（2026-11-20 热生效语义读侧）：现读解析 / 读失败跳拍
//（BUG-20261127-034：删除面失败回落保守方向）/ 缺文件=默认（Ok 分支）
// ---------------------------------------------------------------------------

#[test]
fn read_logs_ttl_parses_config_values() {
    // 现读 config logs 段 → 十九族 TTL 解析值（热生效语义的数据面）。
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");
    std::fs::write(
        &cfg_path,
        r#"{"logs": {"session_logs": 9, "terminal": 3, "exec_checkpoints": 2, "forge_learn": 45, "content_safety_patrol": 60}}"#,
    )
    .unwrap();
    let ttl = read_logs_ttl(&cfg_path).expect("合法 config = Some");
    assert_eq!(ttl.session_logs, 9);
    assert_eq!(ttl.terminal, 3);
    assert_eq!(ttl.exec_checkpoints, 2);
    assert_eq!(ttl.forge_learn, 45);
    assert_eq!(ttl.content_safety_patrol, 60);
    // 未点名族 = 默认值（部分覆盖不抹掉其余族保留策略）。
    assert_eq!(ttl.trash, LogsTtl::default().trash);
}

/// BUG-20261127-034 回归锁：config 读失败 = None（跳拍），不回落默认 TTL。
/// 旧形态坏 JSON 回 `LogsTtl::default()`——用户把族设 0（关）或长保留时，
/// 一次并发改写窗口/坏 config 就让该拍按默认值删掉用户显式保留的数据
///（删除面 fail-open）。缺文件不在此锁内：load_config 对缺失路径回默认
/// Config（Ok 分支）= 「无用户覆盖」语义，Some(默认) 照常。
#[test]
fn read_logs_ttl_none_on_broken_config_some_on_missing_file() {
    // 坏 JSON：读失败 → None（跳拍；warn 在函数内）。
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("broken.json");
    std::fs::write(&broken, "{ not json").unwrap();
    assert_eq!(
        read_logs_ttl(&broken),
        None,
        "读失败必须 None，不得默认兜底"
    );
    // 缺文件：Ok 分支（默认 Config）→ Some(默认 TTL)——语义不变。
    let missing = dir.path().join("absent.json");
    assert_eq!(read_logs_ttl(&missing), Some(LogsTtl::default()));
}

// —— 锚会话树臂（v3 批次 5 / 7B，C18） ——
// 夹具形态与生产同源：平面件在 logs/session_logs/{safe}.jsonl(+.meta.json)，
// 树在 {ws}/agents/{type}/{id}/home/；锚 meta 带 home_agent_id（32 位 hex
// 受控形态）+ home_type。sweep_workspace_logs 构造的 TrashLocations（
// with_dirs 注入面）anchor 闭包与 meta_path 读同一份 meta——树臂在此
// 全链生效。

/// 32 位受控形态 home id（同字符重复 = 可读区分夹具）。
fn hex_id(c: char) -> String {
    std::iter::repeat_n(c, 32).collect()
}

/// 锚 meta 夹具（SessionMeta 最小形态：home_agent_id + 可选 home_type）。
fn put_anchor_meta(sl: &std::path::Path, stem: &str, home_id: &str, home_type: Option<&str>) {
    let mut raw = format!(r#"{{"home_agent_id":"{home_id}""#);
    if let Some(t) = home_type {
        raw.push_str(&format!(r#","home_type":"{t}""#));
    }
    raw.push('}');
    std::fs::write(sl.join(format!("{stem}.meta.json")), raw).unwrap();
}

/// 锚会话夹具：平面 jsonl + 锚 meta + home 树（树内 chat_log.jsonl +
/// ledger.jsonl——软删随树进站的语义锁件）。
fn put_anchor_session(
    ws: &std::path::Path,
    stem: &str,
    id: &str,
    home_type: Option<&str>,
) -> std::path::PathBuf {
    let sl = ws.join("logs").join("session_logs");
    std::fs::create_dir_all(&sl).unwrap();
    std::fs::write(sl.join(format!("{stem}.jsonl")), "flat body").unwrap();
    put_anchor_meta(&sl, stem, id, home_type);
    let tree = nemesis_path::resolve_typed_agent_home_in_workspace(ws, home_type, id);
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(
        tree.join("chat_log.jsonl"),
        "{\"role\":\"user\",\"content\":\"x\"}\n",
    )
    .unwrap();
    std::fs::write(tree.join("ledger.jsonl"), "{\"op\":\"append\"}").unwrap();
    tree
}

#[test]
fn tree_arm_fresh_tree_keeps_anchor_session_alive() {
    let ws = tempfile::tempdir().unwrap();
    let stem = "agent_main_session_alpha";
    let tree = put_anchor_session(ws.path(), stem, &hex_id('1'), Some("chat"));

    // 时钟拨 8 天 + session_logs=7：平面件过第一道闸（8d >= 7d），树
    //（mtime=现下）在 session_tree(30d) 内新鲜（8d < 30d）→ 整会话保命
    // ——树 TTL 独立于平面族（活跃长命会话不被平面短闸误杀）。
    let ttl = LogsTtl {
        session_logs: 7,
        ..LogsTtl::default()
    };
    let stats = sweep_workspace_logs(
        ws.path(),
        &ttl,
        SystemTime::now() + Duration::from_secs(8 * 86400),
    );
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    assert_eq!(session.deleted, 0, "树新鲜 = 整会话保命: {stats:?}");
    assert_eq!(
        names(&ws.path().join("logs").join("session_logs")),
        vec![
            "agent_main_session_alpha.jsonl",
            "agent_main_session_alpha.meta.json"
        ],
        "平面件原样保留（内容口径）"
    );
    assert!(tree.join("chat_log.jsonl").is_file(), "树原样保留");
    assert!(
        names(&ws.path().join("logs").join("trash").join("sessions")).is_empty(),
        "回收站零进站"
    );
}

#[test]
fn tree_arm_dead_tree_moves_whole_session_to_trash() {
    let ws = tempfile::tempdir().unwrap();
    let stem = "agent_main_session_alpha";
    let id = hex_id('2');
    let tree = put_anchor_session(ws.path(), stem, &id, Some("chat"));

    // 时钟拨老 40 天：树也判死（40d >= session_tree 30d）→ 整树 + 锚 meta
    // + 平面 jsonl 残留一并进回收站（可恢复），不走平面删除。
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    assert_eq!(
        session.deleted, 1,
        "一次进站计 1 件（树 + 平面件一并随条目走）: {stats:?}"
    );
    assert_eq!(session.failed, 0);
    assert!(
        session.bytes_freed > 0,
        "释放字节按树 + 平面件累计: {stats:?}"
    );
    assert_eq!(
        names(&ws.path().join("logs").join("session_logs")),
        Vec::<String>::new(),
        "平面件已随条目走（内容口径）"
    );
    assert!(!tree.exists(), "树已搬离原位");

    // 条目布局锁：{ms}_{safe}/ 内 home/（整树）+ chat.jsonl（平面残留）
    // + meta.json + trash.json。软删翻转语义：树内 ledger 随树进站（不跑
    // 平面 ledger 级联）。
    let tr = ws.path().join("logs").join("trash").join("sessions");
    let entries = names(&tr);
    assert_eq!(entries.len(), 1, "恰好一条整树条目: {entries:?}");
    let entry = tr.join(&entries[0]);
    assert_eq!(
        names(&entry),
        vec!["chat.jsonl", "home", "meta.json", "trash.json"],
        "整树条目布局: {:?}",
        names(&entry)
    );
    assert_eq!(
        names(&entry.join("home")),
        vec!["chat_log.jsonl", "ledger.jsonl"],
        "树内 ledger 随树进站（软删随树语义）"
    );
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(entry.join("trash.json")).unwrap()).unwrap();
    assert_eq!(manifest["source"], "ttl", "进站来源 = TTL 清扫");
    assert_eq!(manifest["tree"], true);
    assert_eq!(manifest["home_id"], id);
    assert_eq!(manifest["home_type"], "chat");
}

#[test]
fn tree_arm_zero_ttl_gates_keep_both_families_alive() {
    let ws = tempfile::tempdir().unwrap();
    let chat_tree = put_anchor_session(
        ws.path(),
        "agent_main_session_chat",
        &hex_id('3'),
        Some("chat"),
    );
    let cluster_tree = put_anchor_session(
        ws.path(),
        "agent_main_session_clu",
        &hex_id('4'),
        Some("cluster"),
    );

    // 双键全 0 = 树臂族关：锚会话平面件归树臂管（不走平面删），两族树
    // TTL 到期也不杀——锚会话「永不自动清」语义。
    let ttl = LogsTtl {
        session_tree: 0,
        session_tree_cluster: 0,
        ..LogsTtl::default()
    };
    let stats = sweep_workspace_logs(ws.path(), &ttl, old_now());
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    assert_eq!(session.deleted, 0, "树臂族关 = 零杀: {stats:?}");
    assert!(chat_tree.join("chat_log.jsonl").is_file());
    assert!(cluster_tree.join("chat_log.jsonl").is_file());
    assert_eq!(
        names(&ws.path().join("logs").join("session_logs")).len(),
        4,
        "两会话平面四件全在"
    );
}

#[test]
fn tree_arm_cluster_short_gate_trashes_earlier_than_chat() {
    let ws = tempfile::tempdir().unwrap();
    let chat_tree = put_anchor_session(
        ws.path(),
        "agent_main_session_chat",
        &hex_id('5'),
        Some("chat"),
    );
    let cluster_tree = put_anchor_session(
        ws.path(),
        "agent_main_session_clu",
        &hex_id('6'),
        Some("cluster"),
    );

    // 时钟拨 8 天 + session_logs=7：两平面件都过第一道闸（8d >= 7d）→
    // 树臂终裁：chat 树新鲜（8d < session_tree 30d）保命；cluster 树判死
    //（8d >= session_tree_cluster 7d 短闸）→ worker 会话任务态数据快清。
    let ttl = LogsTtl {
        session_logs: 7,
        ..LogsTtl::default()
    };
    let stats = sweep_workspace_logs(
        ws.path(),
        &ttl,
        SystemTime::now() + Duration::from_secs(8 * 86400),
    );
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    assert_eq!(session.deleted, 1, "只 cluster 会话进站: {stats:?}");
    assert!(
        chat_tree.join("chat_log.jsonl").is_file(),
        "chat 树保命（8d < 30d）"
    );
    assert!(!cluster_tree.exists(), "cluster 树已进站（8d >= 7d 短闸）");
    let sl = ws.path().join("logs").join("session_logs");
    assert_eq!(
        names(&sl),
        vec![
            "agent_main_session_chat.jsonl",
            "agent_main_session_chat.meta.json"
        ],
        "chat 平面件保留、cluster 平面件随条目走"
    );
    assert_eq!(
        names(&ws.path().join("logs").join("trash").join("sessions")).len(),
        1
    );
}

#[test]
fn tree_arm_uncontrolled_anchor_id_falls_back_to_flat_path() {
    let ws = tempfile::tempdir().unwrap();
    let sl = ws.path().join("logs").join("session_logs");
    // 锚 id 不受控（非 32 位 hex）= 锚缺席 → 平面路径（原行为：配对同删
    // + 随葬级联），树臂不接管。存量污染 meta 的诚实降级面。
    std::fs::create_dir_all(&sl).unwrap();
    std::fs::write(sl.join("legacy.jsonl"), "body").unwrap();
    std::fs::write(
        sl.join("legacy.meta.json"),
        r#"{"home_agent_id":"not-hex","home_type":"chat"}"#,
    )
    .unwrap();

    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    assert_eq!(
        session.deleted, 2,
        "无锚会话走平面路径：正文 + 配对 sidecar: {stats:?}"
    );
    assert_eq!(names(&sl), Vec::<String>::new(), "目录清空（内容口径）");
    assert!(
        names(&ws.path().join("logs").join("trash").join("sessions")).is_empty(),
        "无锚会话不进回收站"
    );
}

// —— forge_learn：学习对话留痕（第十七族，2026-11-24 自学习批次补） ——
// 形态与写端 forge.rs trace_dir 同构：`<ws>/forge/learn/{ts}_{trigger}/`
// 整目录删（**不在 logs/ 根下**——跨根族，ziwei 先例）。

#[test]
fn forge_learn_sweeps_trace_dirs_whole() {
    let ws = tempfile::tempdir().unwrap();
    let fl = ws.path().join("forge").join("learn");
    // 两个留痕目录（transcript.md + outcome.json 形态）。
    let a = fl.join("20261124_100000_manual");
    let b = fl.join("20261124_110000_cycle");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("transcript.md"), "# 学习对话留痕").unwrap();
    std::fs::write(a.join("outcome.json"), "{}").unwrap();
    std::fs::write(b.join("transcript.md"), "# 学习对话留痕").unwrap();
    std::fs::write(b.join("outcome.json"), "{}").unwrap();

    // 时钟拨 40 天：forge_learn(30d) 两目录都删；锁文件 learn.lock 若在
    // 场（运行态文件）不在族射程——族只扫 learn/ 子树。
    std::fs::write(ws.path().join("forge").join("learn.lock"), "pid=1").unwrap();
    let stats = sweep_workspace_logs(
        ws.path(),
        &LogsTtl::default(),
        SystemTime::now() + Duration::from_secs(40 * 86400),
    );
    let fl_stats = stats
        .iter()
        .find(|(f, _)| f.name() == "forge_learn")
        .unwrap()
        .1;
    assert_eq!(fl_stats.deleted, 2, "留痕目录整删: {stats:?}");
    assert!(fl_stats.bytes_freed > 0);
    assert_eq!(names(&fl), Vec::<String>::new(), "learn/ 子树清空");
    assert!(
        ws.path().join("forge").join("learn.lock").exists(),
        "锁文件不在族射程"
    );
}

// —— content_safety_patrol：内容安全巡检台账（第十八族，2026-12-07 国标
// 运营挂账批补）—— 形态与写端 content_safety_patrol.rs 同构：
// `logs/content_safety_patrol/{UTC 秒级 ts}.json` 平铺报告文件族。

#[test]
fn content_safety_patrol_family_sweeps_flat_reports() {
    let ws = tempfile::tempdir().unwrap();
    let cp = ws.path().join("logs").join("content_safety_patrol");
    std::fs::create_dir_all(&cp).unwrap();
    std::fs::write(cp.join("1765000000.json"), "{\"finding\":1}").unwrap();
    std::fs::write(cp.join("1765086400.json"), "{\"finding\":2}").unwrap();

    // 时钟拨 40 天（old_now，默认 30d）：两份巡检台账全删（平铺文件族，
    // 逐份整删）。
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let patrol = stats
        .iter()
        .find(|(f, _)| f.name() == "content_safety_patrol")
        .unwrap()
        .1;
    assert_eq!(patrol.deleted, 2, "巡检台账平铺报告删: {stats:?}");
    assert!(patrol.bytes_freed > 0, "释放字节按文件累计");
    assert_eq!(names(&cp), Vec::<String>::new(), "台账目录清空");

    // 新鲜台账保留（夹具 mtime 现下，时钟不拨 = < 30d）。
    std::fs::write(cp.join("fresh.json"), "{}").unwrap();
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), now());
    let patrol = stats
        .iter()
        .find(|(f, _)| f.name() == "content_safety_patrol")
        .unwrap()
        .1;
    assert_eq!(patrol.deleted, 0, "新鲜台账保留: {stats:?}");
    assert_eq!(names(&cp), vec!["fresh.json"]);

    // 族关（0）：相对拨前时钟已超龄（40d >= 30d）的文件零触碰。
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::all_disabled_shape(), old_now());
    let patrol = stats
        .iter()
        .find(|(f, _)| f.name() == "content_safety_patrol")
        .unwrap()
        .1;
    assert_eq!(patrol.deleted, 0, "族关零触碰: {stats:?}");
    assert_eq!(names(&cp), vec!["fresh.json"]);
}

// —— 安全报告三族（BUG-20261219-011：二十~二十二族，2026-12-19 补齐）——
// 形态与写端 security baseline.rs / behavior.rs / alert.rs 同构：
// `logs/security_baseline/{ts}.json`、`logs/behavior_baseline/{ts}.json`
// 平铺报告文件族 + `logs/security_alerts/{date}.jsonl` 按日轮转 jsonl。

#[test]
fn security_report_families_sweep_flat_files() {
    let ws = tempfile::tempdir().unwrap();
    let sb = ws.path().join("logs").join("security_baseline");
    let bb = ws.path().join("logs").join("behavior_baseline");
    let sa = ws.path().join("logs").join("security_alerts");
    for dir in [&sb, &bb, &sa] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(sb.join("20261120_000000_000.json"), "{}").unwrap();
    std::fs::write(bb.join("20261120_000000_000.json"), "{}").unwrap();
    std::fs::write(sa.join("2026-11-20.jsonl"), "{\"a\":1}\n").unwrap();

    // 时钟拨 40 天（默认 30d）：三族超龄件全删。
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    for (dir, family) in [
        (&sb, "security_baseline"),
        (&bb, "behavior_baseline"),
        (&sa, "security_alerts"),
    ] {
        let s = stats
            .iter()
            .find(|(f, _)| f.name() == family)
            .unwrap_or_else(|| panic!("族 {family} 必须在统计行列: {stats:?}"))
            .1;
        assert_eq!(s.deleted, 1, "{family} 平铺件删: {stats:?}");
        assert_eq!(names(dir), Vec::<String>::new(), "{family} 目录清空");
    }

    // 新鲜件保留（夹具 mtime 现下，时钟不拨 = < 30d）。
    std::fs::write(sb.join("fresh.json"), "{}").unwrap();
    std::fs::write(bb.join("fresh.json"), "{}").unwrap();
    std::fs::write(sa.join("2026-12-19.jsonl"), "{}\n").unwrap();
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), now());
    for (_dir, family) in [
        (&sb, "security_baseline"),
        (&bb, "behavior_baseline"),
        (&sa, "security_alerts"),
    ] {
        let s = stats.iter().find(|(f, _)| f.name() == family).unwrap().1;
        assert_eq!(s.deleted, 0, "{family} 新鲜件保留: {stats:?}");
    }
    assert_eq!(names(&sb), vec!["fresh.json"]);
    assert_eq!(names(&bb), vec!["fresh.json"]);
    assert_eq!(names(&sa), vec!["2026-12-19.jsonl"]);

    // 族关（0）：已超龄件（拨老时钟 40d >= 30d）零触碰。
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::all_disabled_shape(), old_now());
    for family in ["security_baseline", "behavior_baseline", "security_alerts"] {
        let s = stats.iter().find(|(f, _)| f.name() == family).unwrap().1;
        assert_eq!(s.deleted, 0, "{family} 族关零触碰: {stats:?}");
    }
    assert_eq!(names(&sb), vec!["fresh.json"]);
    assert_eq!(names(&bb), vec!["fresh.json"]);
    assert_eq!(names(&sa), vec!["2026-12-19.jsonl"]);
}

// —— 看板项目会话树臂（2026-12-01 看板项目会话化改造 D2 第三分支）——

#[test]
fn tree_arm_board_project_default_exempt_forever() {
    let ws = tempfile::tempdir().unwrap();
    let stem = "board_project_5";
    let board_tree = put_anchor_session(ws.path(), stem, &hex_id('7'), Some("board"));

    // 时钟拨老 400 天 + 默认 TTL（session_tree_board=0）：平面件过第一道闸
    // → 树臂终裁 board 锚 → 第三闸 ttl=0 = 族关 = 整会话保命。项目 home 是
    // 长期过程资产——项目废弃归档后 home 永久保留，日志 TTL 无权杀。
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    assert_eq!(session.deleted, 0, "board 树臂默认 0 = 永不清: {stats:?}");
    assert!(board_tree.join("chat_log.jsonl").is_file(), "树原样保留");
    assert_eq!(
        names(&ws.path().join("logs").join("session_logs")).len(),
        2,
        "平面两件全在（锚会话不走平面删）"
    );
    assert!(
        names(&ws.path().join("logs").join("trash").join("sessions")).is_empty(),
        "回收站零进站"
    );
}

#[test]
fn tree_arm_board_opt_in_ttl_trashes_dead_tree() {
    let ws = tempfile::tempdir().unwrap();
    let stem = "board_project_9";
    let board_tree = put_anchor_session(ws.path(), stem, &hex_id('8'), Some("board"));

    // 显式 session_tree_board=7（用户主动收紧）：时钟拨 8 天，树判死 →
    // 整树 + 锚 meta + 平面残留一并进回收站（进站路径与通用树臂同源）。
    let ttl = LogsTtl {
        session_tree_board: 7,
        ..LogsTtl::default()
    };
    let stats = sweep_workspace_logs(ws.path(), &ttl, old_now());
    let session = stats
        .iter()
        .find(|(f, _)| f.name() == "session_logs")
        .unwrap()
        .1;
    assert_eq!(
        session.deleted, 1,
        "显式 TTL 下 board 树照常进站: {stats:?}"
    );
    assert!(!board_tree.exists(), "树已搬离原位");
    let tr = ws.path().join("logs").join("trash").join("sessions");
    let entries = names(&tr);
    assert_eq!(entries.len(), 1, "恰好一条整树条目: {entries:?}");
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(tr.join(&entries[0]).join("trash.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["home_type"], "board");
}

// —— events：事件载荷记录账本（第十九族，2026-12-09 事件落盘批补）——
// 形态与写端 nemesis-events/src/record.rs 同构：
// `logs/events/{rule_id}/{ts_ms}_{seq}.json` 规则目录族（TTL 锚在规则
// 目录层——活跃规则 mtime 随新记录刷新保命，冷规则整目录清）。

#[test]
fn events_family_sweeps_rule_dirs_and_spares_active() {
    let ws = tempfile::tempdir().unwrap();
    let ev = ws.path().join("logs").join("events");
    let cold = ev.join("cold-rule");
    std::fs::create_dir_all(&cold).unwrap();
    std::fs::write(cold.join("1000_1.json"), "{\"v\":1}").unwrap();
    std::fs::write(cold.join("1000_2.json"), "{\"v\":1}").unwrap();

    // 时钟拨 40 天（old_now，默认 30d）：冷规则目录整删（目录级生命周期，
    // 含全部记录文件）。「活跃规则保命」半臂不在此造：不引 filetime
    //（suite 先例），目录 mtime 无法相对拨后时钟回拨——refresh 保命语义
    // 由 request_logs / forge_learn 同构目录族既有测试锚定（同一
    // entries_are_dirs 判定 + 同一整删路径）。
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), old_now());
    let events = stats.iter().find(|(f, _)| f.name() == "events").unwrap().1;
    assert_eq!(events.deleted, 1, "冷规则目录整删（含两记录）: {stats:?}");
    assert_eq!(events.failed, 0);
    assert!(!cold.exists(), "冷规则目录已清（目录级生命周期）");

    // 新鲜规则目录保留（夹具 mtime 现下，时钟不拨 = < 30d）。
    std::fs::create_dir_all(&cold).unwrap();
    std::fs::write(cold.join("9999_9.json"), "{\"v\":1}").unwrap();
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::default(), now());
    let events = stats.iter().find(|(f, _)| f.name() == "events").unwrap().1;
    assert_eq!(events.deleted, 0, "新鲜规则目录保命: {stats:?}");
    assert_eq!(names(&cold), vec!["9999_9.json"]);

    // 族关（0）：相对拨前时钟已超龄（40d >= 30d）的目录零触碰。
    let stats = sweep_workspace_logs(ws.path(), &LogsTtl::all_disabled_shape(), old_now());
    let events = stats.iter().find(|(f, _)| f.name() == "events").unwrap().1;
    assert_eq!(events.deleted, 0, "族关零触碰: {stats:?}");
    assert_eq!(names(&cold), vec!["9999_9.json"]);
}
