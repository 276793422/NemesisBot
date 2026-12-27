//! #12 基线核查测试：纯函数面（版本比较/icacls 解析/端口提取）+ 效果面
//!（tempdir 真文件/真端口/真 HUB jsonl）+ 平台效果测试（icacls grant 合成
//! WARN / POSIX mode；环境缺项诚实 SKIP 注明原因）。

use super::*;
use crate::alert;
use nemesis_config::{AlertRuleConfig, SecurityAlertsConfig};
use std::net::TcpListener;

// ---------------------------------------------------------------------------
// 纯函数面
// ---------------------------------------------------------------------------

#[test]
fn version_parse_and_compare() {
    // git 形态（后缀带平台段）。
    let (v, s) = parse_leading_version("git version 2.51.0.windows.1\n").unwrap();
    assert_eq!(v, vec![2, 51, 0]);
    assert_eq!(s, "2.51.0");
    // curl 形态（版本号在第二词）。
    let (v, _) = parse_leading_version("curl 8.5.0 (x86_64-pc-windows-msvc)").unwrap();
    assert_eq!(v, vec![8, 5, 0]);
    // 两位版本（缺段 = 0）。
    let (v, _) = parse_leading_version("7-Zip 7z 19.00").unwrap();
    assert_eq!(v, vec![19, 0]);
    // 无版本号 = None。
    assert!(parse_leading_version("no version here").is_none());
    // 尾部点号剥除（2.51. 后接非数字）。
    let (v, s) = parse_leading_version("v2.51.beta").unwrap();
    assert_eq!(v, vec![2, 51]);
    assert_eq!(s, "2.51");

    // 比较矩阵：低于 / 等于 / 高于 / 缺段。
    assert!(version_below(&[2, 29, 9], MIN_GIT));
    assert!(!version_below(&[2, 30, 0], MIN_GIT));
    assert!(!version_below(&[2, 51, 0], MIN_GIT));
    assert!(!version_below(&[3, 0], MIN_GIT));
    assert!(
        !version_below(&[2, 51], MIN_GIT),
        "缺段按 0：2.51.0 > 2.30.0——应 false"
    );
    assert!(!version_below(&[7, 68, 0], MIN_CURL));
    assert!(version_below(&[7, 67, 9], MIN_CURL));
}

// parse_icacls_grants 是 cfg(windows) 生产件（icacls = Windows 专有 ACL 工具）——
// 测试同门：非 Windows 编译期整段裁掉，否则 Linux inline-tests 编译 E0425。
#[cfg(windows)]
#[test]
fn icacls_grants_parse_owner_only_vs_offenders() {
    // 所有者白名单形态（真机 tempdir 默认 ACL）。
    let ok = "\
            DESKTOP-X\\alice:(F)\n\
            NT AUTHORITY\\SYSTEM:(I)(F)\n\
            BUILTIN\\Administrators:(I)(F)\n\
            成功处理 1 个文件\n";
    assert!(parse_icacls_grants(ok, "alice").unwrap().is_empty());

    // 非所有者授权（Everyone / Users / 其他账户）→ offenders。
    let leak = "\
        DESKTOP-X\\alice:(F)\n\
        BUILTIN\\Users:(I)(RX)\n\
        Everyone:(RX)\n\
        NT AUTHORITY\\SYSTEM:(I)(F)\n";
    let offenders = parse_icacls_grants(leak, "alice").unwrap();
    assert_eq!(offenders.len(), 2, "Users + Everyone 两个 offender");
    assert!(offenders[0].contains("Users"));
    assert!(offenders[1].contains("Everyone"));

    // 当前用户名域前缀形态匹配。
    let own = "DESKTOP-X\\alice:(F)\n";
    assert!(parse_icacls_grants(own, "alice").unwrap().is_empty());

    // 无授权行 = Err（输出形态意外 → 调用方 Fail「不能判定」）。
    assert!(parse_icacls_grants("garbage output\n", "alice").is_err());

    // 仅继承标记（I）无能力码 → 不算暴露面。
    let inherit_only = "DESKTOP-X\\alice:(I)\n";
    assert!(
        parse_icacls_grants(inherit_only, "alice")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn declared_ports_raw_semantics() {
    // web 缺 enabled 键 = 开（runtime raw 语义同向）；cluster 缺省关。
    let raw = serde_json::json!({"channels": {"web": {"port": 49000}}});
    let ports = declared_ports(&raw);
    assert_eq!(ports, vec![("port.web", 49000u16)]);

    // cluster 显式 true → port + rpc_port 都探。
    let raw = serde_json::json!({
        "channels": {"web": {"enabled": true, "port": 49000}},
        "cluster": {"enabled": true, "port": 46100, "rpc_port": 46101}
    });
    let ports = declared_ports(&raw);
    assert_eq!(
        ports,
        vec![
            ("port.web", 49000u16),
            ("port.cluster", 46100u16),
            ("port.cluster_rpc", 46101u16)
        ]
    );

    // web 显式关 / cluster 显式关 / 端口 0 跳过。
    let raw = serde_json::json!({
        "channels": {"web": {"enabled": false, "port": 49000}},
        "cluster": {"enabled": false, "port": 46100}
    });
    assert!(declared_ports(&raw).is_empty());
    let raw = serde_json::json!({"channels": {"web": {"port": 0}}});
    assert!(
        declared_ports(&raw).is_empty(),
        "端口 0 = 未声明（自动分配）"
    );
}

#[test]
fn status_from_str_lossy() {
    assert_eq!(CheckStatus::from_str_lossy("pass"), CheckStatus::Pass);
    assert_eq!(CheckStatus::from_str_lossy("warn"), CheckStatus::Warn);
    assert_eq!(CheckStatus::from_str_lossy("fail"), CheckStatus::Fail);
    assert_eq!(CheckStatus::from_str_lossy("info"), CheckStatus::Info);
    assert_eq!(CheckStatus::from_str_lossy("anything"), CheckStatus::Info);
}

// ---------------------------------------------------------------------------
// 效果面（tempdir 真文件 / 真端口）
// ---------------------------------------------------------------------------

#[test]
fn run_baseline_effect_surface() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let workspace = dir.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();

    // 真监听端口（web）+ 恒关闭端口（cluster :1 = 特权端口本地连接拒绝）。
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let open_port = listener.local_addr().unwrap().port();
    let raw = serde_json::json!({
        "channels": {"web": {"enabled": true, "port": open_port}},
        "cluster": {"enabled": true, "port": 1}
    });

    let report = run_baseline(&workspace, &home, &raw, "manual", None);

    // OS：非空明细。
    let os = report.items.iter().find(|i| i.id == "os.version").unwrap();
    assert!(!os.detail.is_empty());

    // 端口面：真监听 = Pass；恒关闭 = Warn（ghost socket 语义）。
    let web = report.items.iter().find(|i| i.id == "port.web").unwrap();
    assert_eq!(web.status, CheckStatus::Pass, "web 端口真监听");
    let cluster = report
        .items
        .iter()
        .find(|i| i.id == "port.cluster")
        .unwrap();
    assert_eq!(cluster.status, CheckStatus::Warn, "声明端口未监听 = WARN");

    // deps 面：git/curl/7z 三项在场（环境缺项 = Info，不阻断）。
    for id in ["deps.git", "deps.curl", "deps.7z"] {
        let item = report
            .items
            .iter()
            .find(|i| i.id == id)
            .unwrap_or_else(|| panic!("{id} 缺席"));
        assert!(
            matches!(
                item.status,
                CheckStatus::Pass | CheckStatus::Info | CheckStatus::Warn
            ),
            "{id} 状态 {:?} 应在正常词表",
            item.status
        );
    }

    // 沙盒：探针未注入 = Info 诚实降级。
    let sb = report
        .items
        .iter()
        .find(|i| i.id == "sandbox.engine")
        .unwrap();
    assert_eq!(sb.status, CheckStatus::Info);

    // 报告落盘 + latest_report 读回（同秒多轮毫秒后缀不撞）。
    let p1 = latest_report(&workspace).expect("报告已落盘");
    assert_eq!(p1.1["trigger"], "manual");
    let _ = run_baseline(&workspace, &home, &raw, "manual", None);
    let p2 = latest_report(&workspace).expect("第二轮报告");
    assert_ne!(p1.0, p2.0, "同秒两轮文件名不撞（毫秒后缀）");
    assert_eq!(p2.1["summary"]["pass"], report.summary.pass);
}

#[test]
fn sandbox_probe_closure_injected() {
    let dir = tempfile::tempdir().unwrap();
    let raw = serde_json::Value::Null;
    let probe: Box<SandboxProbe> =
        Box::new(|| (CheckStatus::Warn, "合成探针：引擎未就绪".to_string()));
    let report = run_baseline(dir.path(), dir.path(), &raw, "manual", Some(probe.as_ref()));
    let sb = report
        .items
        .iter()
        .find(|i| i.id == "sandbox.engine")
        .unwrap();
    assert_eq!(sb.status, CheckStatus::Warn);
    assert!(sb.detail.contains("合成探针"));
    assert_eq!(report.summary.warn, 1);
}

// ---------------------------------------------------------------------------
// WARN → #53 事件流（真 HUB + jsonl 断言）
// ---------------------------------------------------------------------------

#[test]
fn baseline_drift_warn_routes_to_jsonl() {
    // alert::tests 同款纪律：与 alert/tests 共用同一静态 HUB（reset/
    // configure 并行线程互相冲装配）——持 alert 模块导出的进程级锁。
    let _serial = alert::HUB_TEST_LOCK.lock();
    alert::reset_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let jsonl_dir = dir.path().join("alerts");
    let cfg = SecurityAlertsConfig {
        enabled: true,
        webhooks: Vec::new(),
        cooldown_secs: 1,
        budget_per_min: 0,
        rules: vec![AlertRuleConfig {
            id: "t-baseline".to_string(),
            when: vec![nemesis_config::eval_rules::Condition {
                field: "kind".to_string(),
                op: "equals".to_string(),
                value: serde_json::Value::from("baseline_drift"),
            }],
            actions: vec!["alert".to_string()],
        }],
    };
    alert::configure(&cfg, jsonl_dir.clone());

    let report = BaselineReport::new(
        "manual",
        vec![CheckItem::new(
            "port.web",
            "ports",
            CheckStatus::Warn,
            "声明端口未监听",
        )],
    );
    emit_baseline_warns(&report);

    // jsonl 落盘（规则命中 → 文件在 + kind 匹配）。
    let mut hit = false;
    for entry in std::fs::read_dir(&jsonl_dir).unwrap().flatten() {
        let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
        if text.contains("baseline_drift") && text.contains("[ports::port.web]") {
            hit = true;
        }
    }
    assert!(hit, "WARN 偏离应经规则路由落 jsonl");
    alert::reset_for_tests();
}

// ---------------------------------------------------------------------------
// 平台效果测试（环境缺项诚实 SKIP）
// ---------------------------------------------------------------------------

#[cfg(windows)]
#[test]
fn windows_icacls_effect_grant_users_reads() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("sensitive.json");
    std::fs::write(&f, "{}").unwrap();
    let path_str = f.to_string_lossy().into_owned();

    // 基线：tempdir 默认 ACL = 所有者白名单（无 Users 授权）。
    let before = check_acl_item("acl.t", &f);
    assert!(
        matches!(before.status, CheckStatus::Pass | CheckStatus::Warn),
        "tempdir 默认 ACL 应可判定（{:?}: {}）",
        before.status,
        before.detail
    );

    // 合成暴露面：icacls /grant Users:(R) → WARN（真 icacls 效果断言）。
    let grant = run_cmd_timeout("icacls", &[&path_str, "/grant", "Users:(R)"], CMD_TIMEOUT);
    match grant {
        Err(e) => {
            eprintln!("SKIP 注明原因：icacls /grant 失败（环境缺项）：{e}");
        }
        Ok(out) if !out.status.success() => {
            eprintln!("SKIP 注明原因：icacls /grant 被拒（CI 受限环境）");
        }
        Ok(_) => {
            let after = check_acl_item("acl.t", &f);
            assert_eq!(
                after.status,
                CheckStatus::Warn,
                "Users 授权后应 WARN：{}",
                after.detail
            );
            assert!(
                after.detail.contains("Users"),
                "offender 明细应含主体名：{}",
                after.detail
            );
            // 清理（测试目录随 tempdir 销毁，授权不残留）。
            let _ = run_cmd_timeout("icacls", &[&path_str, "/remove", "Users"], CMD_TIMEOUT);
        }
    }
}

#[cfg(windows)]
#[test]
fn windows_icacls_parse_real_output_matches_pure_fn() {
    // 真 icacls 输出喂纯函数：真机默认 ACL 的解析结果与 effect 检查一致。
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("x.txt");
    std::fs::write(&f, "x").unwrap();
    let path_str = f.to_string_lossy().into_owned();
    let out = run_cmd_timeout("icacls", &[&path_str], CMD_TIMEOUT).expect("icacls 在场");
    let text = output_text(&out);
    let owner = std::env::var("USERNAME").unwrap_or_default();
    let offenders = parse_icacls_grants(&text, &owner).expect("真实输出应可解析");
    let item = check_acl_item("acl.t", &f);
    assert_eq!(
        offenders.is_empty(),
        item.status == CheckStatus::Pass,
        "纯函数与 effect 面一致（offenders={offenders:?}, item={:?} {}）",
        item.status,
        item.detail
    );
}

#[cfg(unix)]
#[test]
fn unix_mode_effect_group_bits_warn() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("sensitive.json");
    std::fs::write(&f, "{}").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    let item = check_acl_item("acl.t", &f);
    assert_eq!(
        item.status,
        CheckStatus::Warn,
        "group/other 位 = WARN：{}",
        item.detail
    );
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let item = check_acl_item("acl.t", &f);
    assert_eq!(
        item.status,
        CheckStatus::Pass,
        "0600 = Pass：{}",
        item.detail
    );
    // 缺席文件 = Info 不判。
    let item = check_acl_item("acl.missing", &dir.path().join("nope"));
    assert_eq!(item.status, CheckStatus::Info);
}

// ---------------------------------------------------------------------------
// BUG-20261227-078：run_cmd_timeout 管道纪律（BUG-20261221-035 同族形态）
// ---------------------------------------------------------------------------

/// 2000 行 × ~101 字节 ≈ 202KB——远超 OS 管道缓冲区（~64KB）的确定性大输出
/// 载荷（纯 echo 循环，cmd/sh 直接子进程、无孙进程）。
fn big_output_command() -> (String, Vec<String>) {
    let filler = "A".repeat(100);
    #[cfg(windows)]
    {
        (
            "cmd".to_string(),
            vec![
                "/c".to_string(),
                format!("for /L %i in (1,1,2000) do @echo {filler}"),
            ],
        )
    }
    #[cfg(not(windows))]
    {
        (
            "sh".to_string(),
            vec![
                "-c".to_string(),
                format!("i=0; while [ \"$i\" -lt 2000 ]; do echo '{filler}'; i=$((i+1)); done"),
            ],
        )
    }
}

#[test]
fn run_cmd_timeout_drains_large_output_without_false_timeout() {
    let (program, args) = big_output_command();
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = run_cmd_timeout(&program, &arg_refs, Duration::from_secs(20))
        .expect("大输出命令必须正常完成，不得假超时");
    assert!(out.status.success(), "status: {}", out.status);
    assert!(
        out.stdout.len() > 128 * 1024,
        "载荷须远超管道缓冲区，实际 {} 字节",
        out.stdout.len()
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).lines().count(),
        2000,
        "drain 不得截断"
    );
}

#[test]
fn run_cmd_timeout_still_times_out_hung_command_quickly() {
    // 挂死命令恒为直接子进程（ping / sleep，无孙进程）——kill 后管道 EOF
    // 立即收敛，收割不得拖长。
    #[cfg(windows)]
    let (program, args) = (
        "ping".to_string(),
        vec!["-n".to_string(), "31".to_string(), "127.0.0.1".to_string()],
    );
    #[cfg(not(windows))]
    let (program, args) = ("sleep".to_string(), vec!["30".to_string()]);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let started = std::time::Instant::now();
    let err =
        run_cmd_timeout(&program, &arg_refs, Duration::from_secs(2)).expect_err("挂死命令必须超时");
    assert!(err.contains("超时"), "got: {err}");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "超时收割不得拖长，实际 {:?}",
        started.elapsed()
    );
}
