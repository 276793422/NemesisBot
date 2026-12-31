//! backend 模块测试：跨平台纯函数测试（所有平台编译）+ Linux 真实
//! landlock/bwrap 测试（cfg(linux)，真机行为断言；环境缺能力时跳过并
//! eprintln 原因——不假装通过）。

use super::*;

// ---------------------------------------------------------------------------
// 跨平台：纯函数与 trait 契约
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// BUG-20261230-009：availability 探针（真实子进程实跑，bwrap 墙钟上限 5s）
// 的 async 形态必须经 spawn_blocking 移出 tokio worker——async 调用方
// （WSAPI 状态页/自检、runtime spawn_session 预检）一律走 *_async 变体，
// 同步形态只留给同步上下文（CLI / exec_worker 子进程 / StrictGate 同步闭包）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn detect_backend_async_matches_sync_contract() {
    // 契约：async 形态与 sync 形态在同一机器态下结论一致（Some/None 同步）。
    // Windows = None（Sandboxie 承担）；Linux/macOS 依机器态，两者必须同向。
    let sync = detect_backend(false);
    let async_form = detect_backend_async(false).await;
    assert_eq!(
        sync.is_some(),
        async_form.is_some(),
        "detect_backend_async 必须与 sync 契约同向: sync={:?} async={:?}",
        sync.as_ref().map(|b| b.name()),
        async_form.as_ref().map(|b| b.name())
    );
}

#[tokio::test]
async fn probe_userland_backends_async_never_empty_on_join_ok() {
    // 探测面按平台恒列出全部候选（Windows=acl，Linux=landlock+bwrap，
    // macOS=seatbelt），可用性与否只改 availability 字段不改条目数；
    // 空表只可能来自 JoinError 路径（spawn_blocking panic 被吞）——本测试
    // 同时锁「wrapper 正常完成路径不丢条目」。
    let probes = probe_userland_backends_async().await;
    assert!(
        !probes.is_empty(),
        "探测面不得为空（空表=JoinError 语义，正常完成必须列出平台候选）: names={:?}",
        probes.iter().map(|p| p.name.clone()).collect::<Vec<_>>()
    );
    // 每条 availability reason 非空（Unavailable 必须带可读原因——状态页直接呈现）。
    for p in &probes {
        if let Availability::Unavailable(reason) = &p.availability {
            assert!(!reason.is_empty(), "后端 {} Unavailable 缺原因", p.name);
        }
    }
}

#[test]
fn bwrap_args_basic_shape() {
    let conf = SandboxConf {
        writable_roots: vec![std::path::PathBuf::from("/ws")],
        read_exec_roots: vec![std::path::PathBuf::from("/")],
        allow_network: true,
        label: "test".into(),
    };
    let args = bwrap_args(&conf);
    // 基础骨架（ro-bind 全盘 + dev/proc/tmpfs + 生命周期）
    let joined = args.join("\u{1}");
    for needle in [
        "--ro-bind\u{1}/\u{1}/",
        "--dev\u{1}/dev",
        "--proc\u{1}/proc",
        "--tmpfs\u{1}/tmp",
        "--die-with-parent",
        "--unshare-pid",
    ] {
        assert!(
            joined.contains(needle),
            "bwrap_args missing base segment {needle:?}: {args:?}"
        );
    }
    // workspace 读写挂载存在，且在 ro-bind / 之后（后项覆盖 = 该子树可写）
    let ro_pos = joined.find("--ro-bind\u{1}/\u{1}/").unwrap();
    let bind_pos = joined.find("--bind\u{1}/ws\u{1}/ws").unwrap();
    assert!(
        bind_pos > ro_pos,
        "workspace --bind must override --ro-bind /: {args:?}"
    );
    // allow_network=true → 不加 --unshare-net
    assert!(!args.contains(&"--unshare-net".to_string()));
}

#[test]
fn bwrap_args_skips_duplicate_root_ro_bind() {
    let conf = SandboxConf {
        writable_roots: vec![],
        read_exec_roots: vec![
            std::path::PathBuf::from("/"),
            std::path::PathBuf::from("/usr"),
        ],
        allow_network: true,
        label: "test".into(),
    };
    let args = bwrap_args(&conf);
    // "/" 已有基础 ro-bind，不应重复；非根的 /usr 保留
    let ro_root_count = args
        .windows(3)
        .filter(|w| *w == ["--ro-bind", "/", "/"])
        .count();
    assert_eq!(ro_root_count, 1, "duplicate ro-bind / : {args:?}");
    let joined = args.join("\u{1}");
    assert!(joined.contains("--ro-bind\u{1}/usr\u{1}/usr"));
}

#[test]
fn bwrap_args_unshare_net_only_when_denied() {
    let conf = SandboxConf {
        writable_roots: vec![std::path::PathBuf::from("/ws")],
        read_exec_roots: vec![std::path::PathBuf::from("/")],
        allow_network: false,
        label: "test".into(),
    };
    let args = bwrap_args(&conf);
    assert!(args.contains(&"--unshare-net".to_string()));
}

#[test]
fn seatbelt_profile_shape() {
    let conf = SandboxConf {
        writable_roots: vec![
            std::path::PathBuf::from("/Users/x/ws"),
            std::path::PathBuf::from("/Users/x/ws2"),
        ],
        read_exec_roots: vec![std::path::PathBuf::from("/")],
        allow_network: false,
        label: "seatbelt-test".into(),
    };
    let profile = seatbelt_profile(&conf);
    assert!(
        profile.starts_with("(version 1)\n"),
        "profile head: {profile}"
    );
    assert!(profile.contains("(deny default)"));
    assert!(profile.contains("(allow process-exec*)"));
    assert!(profile.contains("(allow process-fork)"));
    assert!(profile.contains("(allow file-read*)"));
    // 每个 writable root 一条 subpath 放行写（BUG-20261126-113：手册语法
    // `(subpath PATH)` 直接接路径字符串——旧形态 `(subpath (literal ...))`
    // 是非法嵌套 filter，sandbox-exec parse error 拒整个 profile）。
    assert!(profile.contains("(allow file-write* (subpath \"/Users/x/ws\"))"));
    assert!(profile.contains("(allow file-write* (subpath \"/Users/x/ws2\"))"));
    assert!(profile.contains("(deny network*)"));
    assert!(profile.contains("label: seatbelt-test"));
    // 旧缺陷形态不得再出现。
    assert!(!profile.contains("(subpath (literal"));
}

#[test]
fn seatbelt_profile_escapes_quotes_and_backslashes() {
    let conf = SandboxConf {
        writable_roots: vec![std::path::PathBuf::from(r#"/Users/x/we"ird\ws"#)],
        read_exec_roots: vec![std::path::PathBuf::from("/")],
        allow_network: true,
        label: r#"quote"label"#.into(),
    };
    let profile = seatbelt_profile(&conf);
    // 路径与标签里的 `"`/`\` 转义为 SBPL 字符串字面量安全形态。
    assert!(profile.contains(r#"(allow file-write* (subpath "/Users/x/we\"ird\\ws"))"#));
    assert!(profile.contains(r#"label: quote\"label"#));
}

#[test]
fn seatbelt_profile_network_rule_follows_allow_network() {
    // BUG-20261230-006：`(deny default)` 基线吞掉一切未显式放行的操作
    // （含网络）——allow_network=true 必须显式 `(allow network*)`，只省略
    // deny 等于静默禁网；false 臂维持显式 `(deny network*)`。
    let conf = SandboxConf {
        writable_roots: vec![std::path::PathBuf::from("/ws")],
        read_exec_roots: vec![std::path::PathBuf::from("/")],
        allow_network: true,
        label: "test".into(),
    };
    let profile = seatbelt_profile(&conf);
    assert!(
        profile.contains("(allow network*)"),
        "allow_network=true must emit explicit allow (deny default swallows network): {profile}"
    );
    assert!(!profile.contains("(deny network*)"));

    let denied = SandboxConf {
        allow_network: false,
        ..conf
    };
    let profile = seatbelt_profile(&denied);
    assert!(profile.contains("(deny network*)"));
    assert!(!profile.contains("(allow network*)"));
}

#[test]
fn for_executor_conf_shape() {
    let conf = SandboxConf::for_executor(std::path::Path::new("/home/bot/ws"), false);
    assert_eq!(
        conf.writable_roots,
        vec![std::path::PathBuf::from("/home/bot/ws")]
    );
    assert_eq!(conf.read_exec_roots, vec![std::path::PathBuf::from("/")]);
    assert!(!conf.allow_network);
    assert_eq!(conf.label, "executor");
}

/// trait 默认方法契约：不支持的能力返回 Err 且报后端名。
#[test]
fn trait_default_methods_reject_unsupported_forms() {
    struct DummyBackend;
    impl SandboxBackend for DummyBackend {
        fn name(&self) -> &str {
            "dummy"
        }
        fn form(&self) -> super::BackendForm {
            super::BackendForm::SelfApply
        }
        fn availability(&self) -> Availability {
            Availability::Full
        }
    }
    let b = DummyBackend;
    let conf = SandboxConf::for_executor(std::path::Path::new("/ws"), false);
    let err = b.apply_to_self(&conf).unwrap_err();
    assert!(err.contains("dummy"), "err names backend: {err}");
    let err = b
        .wrap_command(&conf, &std::process::Command::new("true"))
        .unwrap_err();
    assert!(err.contains("dummy"), "err names backend: {err}");
}

/// Windows 设计契约：不注册任何用户态后端（Sandboxie 承担，「Windows 不动」）。
/// 后 detect_backend 带 allow_network 入参；Windows 两态都 None（选型决策
/// 表的全平台断言在 selection_tests.rs）。
#[cfg(target_os = "windows")]
#[test]
fn detect_backend_none_on_windows() {
    assert!(detect_backend(false).is_none());
    assert!(detect_backend(true).is_none());
}

// ---------------------------------------------------------------------------
// read_executor_strict / probe_userland_backends
// ---------------------------------------------------------------------------

fn write_home_config(dir: &std::path::Path, body: &str) {
    std::fs::write(dir.join("config.json"), body).expect("seed config.json");
}

#[test]
fn read_executor_strict_intent_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    // 无 config.json → None（意图不可证实；生产链上 executor 必由已读
    // config 的 gateway spawn，文件在 engage 时刻缺席 = 异常事件，保守处理）
    assert_eq!(read_executor_strict(dir.path()), None);
    // 缺 executor 段 / 缺 strict 键 → Some(false)（显式缺省档）
    write_home_config(dir.path(), r#"{ "executor": { "sandbox": true } }"#);
    assert_eq!(read_executor_strict(dir.path()), Some(false));
    // 显式 true → Some(true)
    write_home_config(
        dir.path(),
        r#"{ "executor": { "enabled": true, "sandbox": true, "strict": true } }"#,
    );
    assert_eq!(read_executor_strict(dir.path()), Some(true));
    // 显式 false → Some(false)
    write_home_config(
        dir.path(),
        r#"{ "executor": { "enabled": true, "sandbox": true, "strict": false } }"#,
    );
    assert_eq!(read_executor_strict(dir.path()), Some(false));
    // strict 键类型非法（非 bool）→ None（意图不可证实，不猜）
    write_home_config(
        dir.path(),
        r#"{ "executor": { "enabled": true, "sandbox": true, "strict": "yes" } }"#,
    );
    assert_eq!(read_executor_strict(dir.path()), None);
    // 损坏 JSON → None（不 panic；BUG-20261129-026 之前回落 false =
    // fail-open 继续降级，已根修为意图未知 → 调用方保守拒绝）
    write_home_config(dir.path(), "{ not json");
    assert_eq!(read_executor_strict(dir.path()), None);
}

/// 逐后端探测：起 Windows 列 acl 档（feature 裁掉时如实 Unavailable，
/// 条目仍在）；Linux/macOS 至少列出本平台后端且名字唯一。结构断言不依赖
/// 机器能力（缺 bwrap 的内核也合法返回 Unavailable）。
#[test]
fn probe_userland_backends_shape_per_platform() {
    let probes = probe_userland_backends();
    if cfg!(target_os = "windows") {
        if cfg!(feature = "acl") {
            assert_eq!(probes.len(), 1, "Windows 应只列 acl 用户态档: {probes:?}");
            assert_eq!(probes[0].name, "acl", "Windows 用户态档名固定 acl");
        } else {
            assert!(
                probes.is_empty(),
                "acl feature 被裁掉时 Windows 探测面为空: {probes:?}"
            );
        }
        return;
    }
    assert!(!probes.is_empty(), "Linux/macOS 至少一个用户态后端");
    let mut names: Vec<_> = probes.iter().map(|p| p.name.clone()).collect();
    let total = names.len();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), total, "后端名重复: {probes:?}");
    for p in &probes {
        assert!(!p.name.is_empty());
    }
}

// ---------------------------------------------------------------------------
// read_executor_backend（executor.backend 原始 JSON 读取器）
// ---------------------------------------------------------------------------

#[test]
fn read_executor_backend_value_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    // 无 config.json → Auto
    assert_eq!(
        read_executor_backend(dir.path()),
        ExecutorBackendChoice::Auto
    );
    // 缺 executor 段 / 缺 backend 键 / 空串 → Auto
    write_home_config(dir.path(), r#"{ "executor": { "sandbox": true } }"#);
    assert_eq!(
        read_executor_backend(dir.path()),
        ExecutorBackendChoice::Auto
    );
    write_home_config(dir.path(), r#"{ "executor": { "backend": "" } }"#);
    assert_eq!(
        read_executor_backend(dir.path()),
        ExecutorBackendChoice::Auto
    );
    // 显式值（大小写不敏感）
    write_home_config(dir.path(), r#"{ "executor": { "backend": "acl" } }"#);
    assert_eq!(
        read_executor_backend(dir.path()),
        ExecutorBackendChoice::Acl
    );
    write_home_config(dir.path(), r#"{ "executor": { "backend": "Sandboxie" } }"#);
    assert_eq!(
        read_executor_backend(dir.path()),
        ExecutorBackendChoice::Sandboxie
    );
    // 未知值 → Other(小写原文)——调用方 warn，选型恒 None
    write_home_config(dir.path(), r#"{ "executor": { "backend": "docker" } }"#);
    assert_eq!(
        read_executor_backend(dir.path()),
        ExecutorBackendChoice::Other("docker".to_string())
    );
    // 损坏 JSON → Auto（不 panic）
    write_home_config(dir.path(), "{ not json");
    assert_eq!(
        read_executor_backend(dir.path()),
        ExecutorBackendChoice::Auto
    );
}

// ---------------------------------------------------------------------------
// Linux：真实 landlock / bwrap 行为（真机=WSL2 Ubuntu，报告如实标注环境）
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
mod linux_live {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// 带超时的同步执行（防挂死测试套件）。
    fn run_with_timeout(cmd: &mut Command, secs: u64) -> std::io::Result<std::process::Output> {
        let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            match child.try_wait()? {
                Some(_status) => break,
                None => {
                    if Instant::now() > deadline {
                        let _ = child.kill();
                        let out = child.wait_with_output()?;
                        return Ok(std::process::Output {
                            status: out.status,
                            stdout: out.stdout,
                            stderr: out.stderr,
                        });
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
        child.wait_with_output()
    }

    #[test]
    fn landlock_availability_probe() {
        let backend = crate::backend::landlock_impl::LandlockBackend::new();
        match backend.availability() {
            Availability::Full => {}
            other => eprintln!("SKIP landlock live tests: {other:?}"),
        }
    }

    /// 核心验收：landlock 装上后写工作区外拒 / 写内放行。
    ///
    /// landlock 自装不可逆且只约束**本进程树**，不能在测试进程里直接装
    /// （会污染同进程的其他测试）——用 self-exec 子进程模式：spawn 自身
    /// test binary、--exact 指定子测试、经 env 传路径；子进程装上→探测写→
    /// 打印标记→exit 0（子进程内永不失败，父进程解析标记断言）。
    #[test]
    fn landlock_denies_write_outside_allows_inside() {
        let backend = crate::backend::landlock_impl::LandlockBackend::new();
        if !matches!(backend.availability(), Availability::Full) {
            eprintln!("SKIP: landlock unavailable on this kernel");
            return;
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let inside = tmp.path().join("inside");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let exe = std::env::current_exe().unwrap();
        let output = run_with_timeout(
            Command::new(&exe)
                // 子串过滤（不带 --exact：libtest 的 --exact 要求完整路径
                // `backend::tests::linux_live::landlock_child_apply`，短名会
                // 滤成 0 个测试）。该子串在本二进制内唯一。
                .args(["landlock_child_apply", "--nocapture", "--test-threads=1"])
                .env("NEMESIS_TEST_LL_INSIDE", &inside)
                .env("NEMESIS_TEST_LL_OUTSIDE", &outside)
                .env("NEMESIS_TEST_LL_CHILD", "1"),
            60,
        )
        .expect("spawn child");

        assert!(
            output.status.success(),
            "child exited {:?}: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("INSIDE_WRITE_OK"),
            "inside write did not succeed; child stdout:\n{stdout}"
        );
        assert!(
            stdout.contains("OUTSIDE_WRITE_DENIED"),
            "outside write was NOT denied; child stdout:\n{stdout}"
        );
        assert!(
            stdout.contains("ENFORCEMENT_PARTIAL_NETWORK_GAP")
                || stdout.contains("ENFORCEMENT_FULL"),
            "child did not report enforcement level; stdout:\n{stdout}"
        );
        // 「写内放行」的真凭实据：宿主侧文件确实写成
        let marker = std::fs::read_to_string(inside.join("ok.txt")).unwrap_or_default();
        assert_eq!(marker.trim(), "inside-ok");
    }

    /// 子进程侧：由父测试 self-exec 进入（见上）。装 landlock（writable 仅
    /// inside、全盘读、禁网）→ 两个写探针 → 打印标记。永不 assert 失败。
    #[test]
    fn landlock_child_apply() {
        // 必须从父测试带 env 进来；直接被 cargo test 跑到（无 env）时静默通过，
        // 真正的行为断言在父进程侧。
        let (Ok(inside), Ok(outside)) = (
            std::env::var("NEMESIS_TEST_LL_INSIDE"),
            std::env::var("NEMESIS_TEST_LL_OUTSIDE"),
        ) else {
            return;
        };
        let inside = std::path::PathBuf::from(inside);
        let outside = std::path::PathBuf::from(outside);

        let backend = crate::backend::landlock_impl::LandlockBackend::new();
        // for_executor 语义：workspace 可写、全盘读、禁网（禁网在 FS-only
        // 后端 → Partial 缺口，见模块文档）。
        let conf = SandboxConf::for_executor(&inside, false);
        match backend.apply_to_self(&conf) {
            Ok(Enforcement::Partial(gaps)) => {
                let net_gap = gaps.iter().any(|g| g.contains("network"));
                println!("ENFORCEMENT_PARTIAL_NETWORK_GAP={}", net_gap);
            }
            Ok(Enforcement::Full) => println!("ENFORCEMENT_FULL"),
            Err(err) => {
                println!("ENFORCEMENT_ERROR:{err}");
                return;
            }
        }

        // 装上之后（同一线程上——landlock 只约束调用线程及其后代）做写探针。
        match std::fs::write(inside.join("ok.txt"), "inside-ok\n") {
            Ok(()) => println!("INSIDE_WRITE_OK"),
            Err(err) => println!("INSIDE_WRITE_FAILED:{err}"),
        }
        match std::fs::write(outside.join("bad.txt"), "should-be-denied\n") {
            Ok(()) => println!("OUTSIDE_WRITE_ALLOWED_BUG"),
            Err(err) => println!("OUTSIDE_WRITE_DENIED:{err}"),
        }
    }

    /// bwrap 可用性（真机：Ubuntu 24.04 自带 /usr/bin/bwrap）。BUG-20261230-006
    /// 起 `availability()` 是功能探针——二进制在场但 userns 被关的宿主
    /// （CI runner 实录）也在此处诚实报 Unavailable，下游 live 测试照常 SKIP。
    #[test]
    fn bwrap_availability_probe() {
        let backend = crate::backend::bwrap_impl::BwrapBackend::new();
        match backend.availability() {
            Availability::Full => eprintln!("bwrap found at {:?}", backend.path()),
            other => eprintln!("SKIP bwrap live tests: {other:?}"),
        }
    }

    /// 假 shim 探针（BUG-20261230-006）：`availability()` 功能探针机制
    /// 全链验证——不需要真 bubblewrap，WSL / 容器（无 bwrap）照常跑。
    /// exit 0 shim = 能实跑 → Full；exit 1 shim = 起得来但失败 →
    /// Unavailable（reason 带 probe 形态）；路径不存在 = spawn ENOENT →
    /// Unavailable。
    #[test]
    fn bwrap_probe_shim_exit0_is_full() {
        let (_dir, shim) = write_probe_shim("exit0", "exit 0\n");
        let r = crate::backend::bwrap_impl::probe_runnable(&shim);
        assert!(
            matches!(r, Availability::Full),
            "exit-0 shim must probe Full, got {r:?}"
        );
    }

    #[test]
    fn bwrap_probe_shim_exit1_is_unavailable_with_reason() {
        let (_dir, shim) = write_probe_shim("exit1", "exit 1\n");
        match crate::backend::bwrap_impl::probe_runnable(&shim) {
            Availability::Unavailable(reason) => {
                // BUG-20261231-011：spawn 瞬时失败（ETXTBSY）的 reason 形状
                // 是 "probe spawn failed"，与实跑失败臂 "probe failed"
                // （带退出形态）都算合法探针结局——两者都要带 outcome。
                assert!(
                    reason.contains("probe failed") || reason.contains("probe spawn failed"),
                    "reason must carry probe outcome: {reason}"
                );
            }
            other => panic!("exit-1 shim must be Unavailable, got {other:?}"),
        }
    }

    #[test]
    fn bwrap_probe_missing_binary_is_unavailable() {
        let availability = crate::backend::bwrap_impl::probe_runnable(std::path::Path::new(
            "/nonexistent/nemesis_probe_bwrap",
        ));
        assert!(matches!(availability, Availability::Unavailable(_)));
    }

    /// 探针 conf 形态钉（BUG-20261230-007）：探针必须以生产主形态实跑
    /// （argv 含 `--unshare-net` 禁网面）——conf 退回 `allow_network=true`
    /// 时本断言红。netns loopback 带起失败（`Failed RTM_NEWADDR`，006 修复批
    /// 自引的宿主形态）只有带网隔离的探针才测得到；网外探针在该宿主类
    /// （userns/mount 可用、net 带起被限）谎报 Full，禁网选型照旧硬死。
    #[test]
    fn bwrap_probe_conf_carries_unshare_net() {
        let (dir, shim) = write_probe_shim(
            "netshape",
            "printf '%s\\n' \"$@\" > \"$(dirname \"$0\")/argv.txt\"\nexit 0\n",
        );
        let r = crate::backend::bwrap_impl::probe_runnable(&shim);
        assert!(
            matches!(r, Availability::Full),
            "exit-0 shim must probe Full, got {r:?}"
        );
        let argv = std::fs::read_to_string(dir.path().join("argv.txt")).expect("argv dump");
        assert!(
            argv.contains("--unshare-net"),
            "probe argv must carry --unshare-net (BUG-20261230-007): {argv}"
        );
    }

    /// 写一个可执行假 shim（顶探针的 bwrap 位；参数收下不用，退出码定局）。
    /// TempDir 随返回值带出——drop 即删，探针必须趁它活着跑。
    fn write_probe_shim(tag: &str, body: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(format!("bwrap-{tag}"));
        std::fs::write(&path, format!("#!/bin/sh\n{body}")).expect("write shim");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod shim");
        (dir, path)
    }

    /// bwrap 真·能力探针：`availability()` 只查二进制在不在；Ubuntu 24.04
    /// 的 AppArmor 无特权 userns 限制（apparmor_restrict_unprivileged_userns）
    /// 会让 bwrap 起 --unshare-net 沙盒时死在 loopback 配置（`Failed
    /// RTM_NEWADDR: Operation not permitted`， CI runner）——
    /// 二进制在但沙盒起不来。跑 bwrap 真沙盒测试前先起一个最小沙盒确认
    /// 能力，起不来就 SKIP（无限制宿主=真机环境照常真跑）。
    fn bwrap_sandbox_capable(backend: &crate::backend::bwrap_impl::BwrapBackend) -> bool {
        let Ok(tmp) = tempfile::tempdir() else {
            return false;
        };
        let conf = SandboxConf::for_executor(tmp.path(), false);
        let trivial = Command::new("/bin/true");
        let Ok(wrapped) = backend.wrap_command(&conf, &trivial) else {
            return false;
        };
        let mut wrapped = wrapped;
        matches!(run_with_timeout(&mut wrapped, 30), Ok(out) if out.status.success())
    }

    /// bwrap 写外拒 / 写内放行（宿主文件真落盘验证写穿）。
    /// 「外」= /etc 下（namespace 内只读 bind）；「内」= workspace bind。
    #[test]
    fn bwrap_denies_write_outside_allows_inside() {
        let backend = crate::backend::bwrap_impl::BwrapBackend::new();
        if !matches!(backend.availability(), Availability::Full) {
            eprintln!("SKIP: bwrap not installed");
            return;
        }
        if !bwrap_sandbox_capable(&backend) {
            eprintln!(
                "SKIP: bwrap sandbox cannot start on this host (Ubuntu 24.04 \
                 apparmor_restrict_unprivileged_userns denies netns loopback setup)"
            );
            return;
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let inside = tmp.path().join("inside");
        std::fs::create_dir_all(&inside).unwrap();

        let conf = SandboxConf::for_executor(&inside, false);

        // 写内：exit 0 + 宿主文件落盘
        let mut ok_cmd = Command::new("/bin/sh");
        ok_cmd.arg("-c").arg(format!(
            "echo bwrap-ok > {}",
            inside.join("ok.txt").display()
        ));
        let mut wrapped = backend.wrap_command(&conf, &ok_cmd).expect("wrap");
        let out = run_with_timeout(&mut wrapped, 60).expect("run inside-write");
        assert!(
            out.status.success(),
            "bwrap inside write failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let marker = std::fs::read_to_string(inside.join("ok.txt")).unwrap_or_default();
        assert_eq!(marker.trim(), "bwrap-ok", "write-through to host failed");

        // 写外（/etc 只读 bind）：必须失败
        let mut bad_cmd = Command::new("/bin/sh");
        bad_cmd
            .arg("-c")
            .arg("echo bad > /etc/nemesis_u11_probe_should_fail");
        let mut wrapped = backend.wrap_command(&conf, &bad_cmd).expect("wrap");
        let out = run_with_timeout(&mut wrapped, 60).expect("run outside-write");
        assert!(
            !out.status.success(),
            "bwrap outside write was ALLOWED (bug!): {}",
            String::from_utf8_lossy(&out.stdout)
        );
        // 宿主侧同样不应存在
        assert!(
            !std::path::Path::new("/etc/nemesis_u11_probe_should_fail").exists(),
            "outside write leaked to host"
        );
    }

    /// bwrap --unshare-net 真禁网（landlock 做不到的那半边）。
    #[test]
    fn bwrap_unshare_net_blocks_connect() {
        let backend = crate::backend::bwrap_impl::BwrapBackend::new();
        if !matches!(backend.availability(), Availability::Full) {
            eprintln!("SKIP: bwrap not installed");
            return;
        }
        // 能力探针必须挡在本测试之前：bwrap 起不来时沙盒命令整体失败，
        // 本测试的负断言（probe 不成功）会被启动失败【假满足】——无限制
        // 宿主上才是真测，起不来的宿主上诚实 SKIP（CI）。
        if !bwrap_sandbox_capable(&backend) {
            eprintln!(
                "SKIP: bwrap sandbox cannot start on this host (Ubuntu 24.04 \
                 apparmor_restrict_unprivileged_userns denies netns loopback setup)"
            );
            return;
        }
        if !std::path::Path::new("/bin/bash").exists() {
            eprintln!("SKIP: /bin/bash not present for /dev/tcp probe");
            return;
        }

        let tmp = tempfile::tempdir().expect("tempdir");
        let conf = SandboxConf::for_executor(tmp.path(), false);
        // bash /dev/tcp 探针：无网 namespace 里 connect 立即失败
        let mut probe = Command::new("/bin/bash");
        probe
            .arg("-c")
            .arg("exec 3<>/dev/tcp/203.0.113.1/80 && echo NET_CONNECTED && exec 3>&-");
        let mut wrapped = backend.wrap_command(&conf, &probe).expect("wrap");
        let out = run_with_timeout(&mut wrapped, 30).expect("run net probe");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("NET_CONNECTED"),
            "network connection succeeded inside --unshare-net sandbox (bug!)"
        );
        assert!(
            !out.status.success(),
            "net probe should fail with non-zero exit, got success"
        );
    }
}

// ===========================================================================
// Wave4 覆盖批次：read_executor_allow_network 决策表（backend.rs 唯一
// 无测试的 pub fn——三消费臂：读失败/解析失败/字段缺失或类型不对，
// 全部诚实回 false，与 Sandboxie ini 的 AllowNetworkAccess=n 默认一致）。
// ===========================================================================

#[test]
fn read_executor_allow_network_decision_table() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();

    // 1) config.json 不存在 → false（读失败臂）。
    assert!(!read_executor_allow_network(home));

    // 2) config.json 非 JSON → false（解析失败臂）。
    std::fs::write(home.join("config.json"), "{not json").unwrap();
    assert!(!read_executor_allow_network(home));

    // 3) 合法 JSON 但无 executor 段 → false。
    std::fs::write(home.join("config.json"), r#"{"agents":{}}"#).unwrap();
    assert!(!read_executor_allow_network(home));

    // 4) executor 段存在但无 allow_network 字段 → false（None unwrap_or 臂）。
    std::fs::write(home.join("config.json"), r#"{"executor":{"strict":true}}"#).unwrap();
    assert!(!read_executor_allow_network(home));

    // 5) allow_network=true → true（唯一放行形态）。
    std::fs::write(
        home.join("config.json"),
        r#"{"executor":{"allow_network":true}}"#,
    )
    .unwrap();
    assert!(read_executor_allow_network(home));

    // 6) allow_network 是字符串（类型不对，as_bool None）→ false。
    std::fs::write(
        home.join("config.json"),
        r#"{"executor":{"allow_network":"true"}}"#,
    )
    .unwrap();
    assert!(!read_executor_allow_network(home));

    // 7) allow_network=false 显式 → false。
    std::fs::write(
        home.join("config.json"),
        r#"{"executor":{"allow_network":false}}"#,
    )
    .unwrap();
    assert!(!read_executor_allow_network(home));

    // 与 read_executor_strict 互不串扰：strict 读取不受 allow_network 改动影响。
    std::fs::write(
        home.join("config.json"),
        r#"{"executor":{"allow_network":true,"strict":false}}"#,
    )
    .unwrap();
    assert_eq!(read_executor_strict(home), Some(false));
    assert!(read_executor_allow_network(home));
}
