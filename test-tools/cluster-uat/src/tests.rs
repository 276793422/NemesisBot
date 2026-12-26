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

// ===========================================================================
// 幽灵清扫路径守卫（BUG-20261129-058，R3407）
// ===========================================================================

// BUG-20261129-059：sweep 全家（纯函数 + 测试）随工具本体 cfg(windows)——
// 夹具钉 Windows 路径语义（反斜杠组件分隔 + 大小写不敏感），Linux 全仓
// 分片上反斜杠不是分隔符 → 恒假红；且非 Windows 上生产函数缺席（同门），
// parse 测试也不得不随门。Linux 保留 board 四测（平台中立）。
#[cfg(windows)]
use crate::{parse_pid_path_line, path_under_root, select_sweep_targets};

/// `pid|path` 行解析：正常行。
#[cfg(windows)]
#[test]
fn sweep_parse_basic() {
    let (pid, path) =
        parse_pid_path_line("1234|C:\\AI\\NemesisBot_Rust\\target\\release\\nemesisbot.exe")
            .expect("parse ok");
    assert_eq!(pid, 1234);
    assert_eq!(
        path,
        "C:\\AI\\NemesisBot_Rust\\target\\release\\nemesisbot.exe"
    );
}

/// `pid|path` 行解析：ExecutablePath 取不到（空路径）保留为空串——
/// 上层按「未知归属不杀」处理，绝不丢行。
#[cfg(windows)]
#[test]
fn sweep_parse_empty_path_kept() {
    let (pid, path) = parse_pid_path_line("5678|").expect("parse ok");
    assert_eq!(pid, 5678);
    assert_eq!(path, "");
}

/// `pid|path` 行解析：垃圾行（非数字 pid / 无分隔符 / 空行）→ None。
#[cfg(windows)]
#[test]
fn sweep_parse_garbage_rejected() {
    assert!(parse_pid_path_line("notapid|C:\\x").is_none());
    assert!(parse_pid_path_line("no-separator-here").is_none());
    assert!(parse_pid_path_line("").is_none());
    assert!(parse_pid_path_line("   \r\n").is_none());
}

/// 组件级前缀匹配：本 checkout 命中（含深子路径）。
#[cfg(windows)]
#[test]
fn sweep_path_under_root_hits() {
    let root = std::path::Path::new("C:\\AI\\NemesisBot_Rust");
    assert!(path_under_root(
        "C:\\AI\\NemesisBot_Rust\\target\\release\\nemesisbot.exe",
        root
    ));
    assert!(path_under_root(
        "C:\\AI\\NemesisBot_Rust\\target\\debug\\nemesisbot.exe",
        root
    ));
}

/// 前缀串匹配陷阱（本案核心回归锁）：`NemesisBot_Rust` 不得字符串前缀
/// 误匹配相邻 checkout `NemesisBot_Rust_2`——组件整体比较才挡得住。
#[cfg(windows)]
#[test]
fn sweep_path_under_root_rejects_sibling_checkout() {
    let root = std::path::Path::new("C:\\AI\\NemesisBot_Rust");
    assert!(!path_under_root(
        "C:\\AI\\NemesisBot_Rust_2\\target\\release\\nemesisbot.exe",
        root
    ));
    assert!(!path_under_root(
        "C:\\AI\\NemesisBot_Rust_2\\nemesisbot.exe",
        root
    ));
}

/// 大小写不敏感（Windows 路径语义）+ 完全相等命中 + 反向/短路径不命中。
#[cfg(windows)]
#[test]
fn sweep_path_under_root_case_and_direction() {
    let root = std::path::Path::new("C:\\AI\\NemesisBot_Rust");
    assert!(path_under_root(
        "c:\\ai\\nemesisbot_rust\\x\\nemesisbot.exe",
        root
    ));
    assert!(path_under_root("C:\\AI\\NemesisBot_Rust", root));
    // root 是 path 的前缀目录？方向反了——path 比 root 短 → 不命中
    assert!(!path_under_root("C:\\AI", root));
    // 空路径（未知归属）→ 不命中
    assert!(!path_under_root("", root));
}

/// 筛选纯函数：混合枚举结果 → 杀名单只含 root 下进程，
/// 外部/未知计数正确（共享机器三态全覆盖）。
#[cfg(windows)]
#[test]
fn sweep_select_targets_three_states() {
    let root = std::path::Path::new("C:\\AI\\NemesisBot_Rust");
    let procs = vec![
        (
            11u32,
            "C:\\AI\\NemesisBot_Rust\\target\\release\\nemesisbot.exe".to_string(),
        ),
        (
            22u32,
            "C:\\AI\\NemesisBot_Rust_2\\target\\release\\nemesisbot.exe".to_string(),
        ),
        (33u32, String::new()), // 未知归属（权限/竞态）
        (
            44u32,
            "C:\\Users\\someone\\bots\\nemesisbot.exe".to_string(),
        ),
    ];
    let (targets, skipped_foreign, skipped_unknown) = select_sweep_targets(&procs, root);
    assert_eq!(targets, vec![11]);
    assert_eq!(skipped_foreign, 2); // 22 相邻 checkout + 44 用户实例
    assert_eq!(skipped_unknown, 1); // 33
}

/// 实机 e2e：root 下的诱饵进程被清扫、root 外的诱饵进程毫发无损。
/// 诱饵 = ping.exe 复制品**改名 nemesisbot.exe**（sweep 按映像名枚举，
/// 诱饵映像名必须对齐；内容是 ping，长跑、无副作用、任何 Windows 都有）。
/// 走完整真实链路（PowerShell CIM 枚举 → 路径过滤 → taskkill /T /PID），
/// 与「相邻 checkout 活网关被豁免」的生产场景完全同构。
#[cfg(windows)]
#[test]
fn sweep_e2e_kills_owned_and_spares_foreign() {
    use std::os::windows::process::CommandExt;
    let tmp = std::env::temp_dir().join(format!("cluster-uat-sweep-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp); // 上轮残留清理
    let owned_dir = tmp.join("owned");
    let foreign_dir = tmp.join("foreign");
    std::fs::create_dir_all(&owned_dir).expect("mkdir owned");
    std::fs::create_dir_all(&foreign_dir).expect("mkdir foreign");
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let ping_src = std::path::Path::new(&system_root).join("System32\\ping.exe");
    let owned_bin = owned_dir.join("nemesisbot.exe");
    let foreign_bin = foreign_dir.join("nemesisbot.exe");
    if std::fs::copy(&ping_src, &owned_bin).is_err()
        || std::fs::copy(&ping_src, &foreign_bin).is_err()
    {
        eprintln!("SKIP: cannot stage ping.exe decoy copies (SystemRoot={system_root})");
        let _ = std::fs::remove_dir_all(&tmp);
        return;
    }
    let spawn_decoy = |bin: &std::path::Path| {
        std::process::Command::new(bin)
            .args(["-n", "120", "127.0.0.1"])
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn decoy")
    };
    let mut owned = spawn_decoy(&owned_bin);
    let mut foreign = spawn_decoy(&foreign_bin);
    // 给 CIM 枚举一点看到新进程的时间
    std::thread::sleep(std::time::Duration::from_millis(1500));

    let killed = crate::sweep_leftover_gateways(&owned_dir);

    let owned_pid = owned.id();
    assert!(
        killed.contains(&owned_pid),
        "root 下诱饵必须进杀名单（killed={killed:?}，owned_pid={owned_pid}）"
    );
    let foreign_pid = foreign.id();
    assert!(
        !killed.contains(&foreign_pid),
        "root 外诱饵绝不能进杀名单（killed={killed:?}）"
    );
    // taskkill 异步生效窗口
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert!(
        owned.try_wait().expect("wait owned").is_some(),
        "root 下诱饵应已被杀退出"
    );
    assert!(
        foreign.try_wait().expect("wait foreign").is_none(),
        "root 外诱饵必须存活（误杀=路径守卫失效）"
    );

    // 收尾：杀 foreign 诱饵 + 清 temp
    crate::tree_kill(foreign_pid);
    let _ = foreign.kill();
    let _ = foreign.wait();
    let _ = owned.wait();
    let _ = std::fs::remove_dir_all(&tmp);
}

/// 活体只读探针（不杀任何进程）：实机枚举 nemesisbot.exe → 筛选复算，
/// 断言杀名单与纯函数筛选严格一致；机器上有相邻 checkout / 用户实例时
/// 它们必须全数落在「被守卫豁免」侧。干净机器（零 nemesisbot 进程）→
/// 空枚举也成立。
#[cfg(windows)]
#[test]
fn sweep_live_enumeration_guard_consistency() {
    let root = test_harness::resolve_project_root().expect("project root");
    let procs = match crate::enumerate_image_processes("nemesisbot.exe") {
        Ok(p) => p,
        Err(e) => {
            eprintln!("SKIP: CIM enumeration failed: {e}");
            return;
        }
    };
    let (targets, skipped_foreign, skipped_unknown) = select_sweep_targets(&procs, &root);
    // 手工复算同结果（三态计数守恒）
    let expect_targets: Vec<u32> = procs
        .iter()
        .filter(|(_, p)| !p.is_empty() && path_under_root(p, &root))
        .map(|(pid, _)| *pid)
        .collect();
    let expect_foreign = procs
        .iter()
        .filter(|(_, p)| !p.is_empty() && !path_under_root(p, &root))
        .count();
    let expect_unknown = procs.iter().filter(|(_, p)| p.is_empty()).count();
    assert_eq!(targets, expect_targets, "杀名单必须=过滤输出");
    assert_eq!(skipped_foreign, expect_foreign);
    assert_eq!(skipped_unknown, expect_unknown);
    // 观测面：外部进程在 shared 机器上是常态，逐个点名（证明守卫看见且豁免）
    for (pid, path) in &procs {
        if !path.is_empty() && !path_under_root(path, &root) {
            eprintln!("  guard spared foreign: PID {pid} ({path})");
        }
    }
}

// ===========================================================================
// U 链前置自动补齐谓词（BUG-20261129-059，R3409）
// ===========================================================================

use crate::u_chain_prep_needed;

/// 便捷构造：filter/exclude 字符串切片 → 谓词判定。
fn sel(filter: Option<&str>, excludes: &[&str]) -> bool {
    u_chain_prep_needed(
        &filter.map(str::to_string),
        &excludes.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    )
}

/// 无 filter（全量跑）恒不补齐——链头自然先行。
#[test]
fn u_prep_needed_false_without_filter() {
    assert!(!sel(None, &[]));
}

/// 单跑链内非链头成员 → 补齐（R3408 8 段假红实录的主场景）。
#[test]
fn u_prep_needed_true_for_chain_member_solo() {
    assert!(sel(Some("U5"), &[]));
    assert!(sel(Some("图像降级"), &[])); // U6 名片段
    assert!(sel(Some("tier 闸"), &[])); // U2 名片段
}

/// 链头自身被选中 → 不补齐（U-Prep 会自己跑前置，重复跑纯浪费）。
#[test]
fn u_prep_needed_false_when_head_selected() {
    assert!(!sel(Some("U-Prep"), &[]));
    assert!(!sel(Some("U"), &[])); // "U" 命中全链含链头
    assert!(!sel(Some("职能"), &[])); // 链头名含「职能」字样
}

/// exclude 把链头剔出选择集 → 补齐（--filter U --exclude U-Prep 切段形态）。
#[test]
fn u_prep_needed_true_when_head_excluded() {
    assert!(sel(Some("U"), &["U-Prep"]));
}

/// filter/exclude 组合把目标成员剔除 → 不补齐。
#[test]
fn u_prep_needed_false_when_member_excluded() {
    assert!(!sel(Some("U5"), &["U5"]));
}

/// 非 U 链 filter → 不补齐。
#[test]
fn u_prep_needed_false_for_other_tests() {
    assert!(!sel(Some("T43"), &[]));
    assert!(!sel(Some("T-MRG"), &[]));
    assert!(!sel(Some("VM-BROWSER"), &[]));
}

// --- CLI 解析（BUG：未知旗标/缺值静默 = 拼错旗标退化成静默全量跑；与
// integration-test 旧解析器同族病，同口径 loud 报错）---

use crate::parse_args_from;

/// parse_args_from 从下标 1 开始消费（0 = 程序名），测试统一补程序名。
fn cli<const N: usize>(list: [&str; N]) -> Vec<String> {
    let mut v = vec!["cluster-uat".to_string()];
    v.extend(list.iter().map(|s| s.to_string()));
    v
}

#[test]
fn parse_no_args_is_default() {
    let a = parse_args_from(&cli([])).unwrap();
    assert!(a.filter.is_none());
    assert!(a.excludes.is_empty());
}

#[test]
fn parse_happy_path_filter_and_repeated_excludes() {
    let a = parse_args_from(&cli([
        "--filter",
        "T-MRG",
        "--exclude",
        "T-MRG-4",
        "--exclude",
        "T-MRG-5",
    ]))
    .unwrap();
    assert_eq!(a.filter.as_deref(), Some("T-MRG"));
    assert_eq!(a.excludes, vec!["T-MRG-4", "T-MRG-5"]);
}

#[test]
fn parse_unknown_flag_is_error_not_silent_full_run() {
    // 旧解析器 `_ => {}` 静默忽略：拼错旗标 = 静默全量跑（回归锁）。
    let err = parse_args_from(&cli(["--fitler", "x"]))
        .unwrap_err()
        .to_string();
    assert!(err.contains("--fitler"), "{err}");
}

#[test]
fn parse_missing_value_is_error_not_silent_none() {
    // 旧解析器末位缺值静默落 None = 全量跑（回归锁）。
    assert!(parse_args_from(&cli(["--filter"])).is_err());
    assert!(parse_args_from(&cli(["--exclude"])).is_err());
}

#[test]
fn parse_value_slot_occupied_by_next_flag_or_empty_is_error() {
    assert!(parse_args_from(&cli(["--filter", "--exclude", "x"])).is_err());
    assert!(parse_args_from(&cli(["--exclude", "--filter", "x"])).is_err());
    assert!(parse_args_from(&cli(["--filter", ""])).is_err());
}

#[test]
fn zero_match_is_failure_only_when_selection_active() {
    use crate::zero_match_failure;
    // 过滤串在场 + 零执行 = 失败（拼错 filter/exclude 的静默绿跑回归锁）。
    assert!(zero_match_failure(true, 0));
    // 无过滤（或全量）+ 零执行不可能发生，但语义上不算零命中失败。
    assert!(!zero_match_failure(false, 0));
    // 有过滤且真的执行了 = 正常绿。
    assert!(!zero_match_failure(true, 1));
    assert!(!zero_match_failure(true, 83));
}
