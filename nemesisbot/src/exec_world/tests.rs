//! exec_world 测试：通道装配 + 严格闸门接线。
//!
//! Windows 专属（cfg all(sandbox, windows)）：临时 home 下 Sandboxie 永远不
//! 就绪 → 装配走 stdio 通道但闸门已挂；strict=true 时 spawn_and_call 在
//! spawn 之前拒绝。**必须** cfg windows：Linux 上临时 home 的装配结果一样
//! （stdio 通道），但闸门会做 detect_backend 真探测——后端可用时放行、真
//! spawn 一个 executor 子进程，测试就不再是无副作用的结构验证。

use crate::exec_world::build_executor_channel_with_extra_roots;

#[cfg(all(feature = "sandbox", windows))]
mod strict_channel_refusal {
    use crate::exec_world::build_executor_channel_with_extra_roots;

    #[tokio::test]
    async fn strict_refuses_when_sandboxie_not_ready_at_construction() {
        // 临时 home：Start.exe 不存在 → will_attach=false → stdio 通道 +
        // Windows 闸门捕获 attached_start_exe=None（构造结果，而非磁盘现状）。
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("config.json"),
            r#"{ "executor": { "enabled": true, "sandbox": true, "strict": true } }"#,
        )
        .expect("seed config.json");
        let store = nemesis_config::ConfigStore::load(&dir.path().join("config.json"))
            .expect("load config store");
        let handle = store.handle();

        let channel = build_executor_channel_with_extra_roots(
            dir.path(),
            dir.path(),
            handle,
            Vec::new(),
            true,
            None,
            None,
            Vec::new(),
        )
        .expect("build_executor_channel_with_extra_roots")
        .expect("enabled=true → Some(channel)");

        let ctx = nemesis_agent::context::RequestContext::new("test", "chat", "user", "sess");
        let err = channel
            .spawn_and_call("exec", "{}", &ctx)
            .await
            .expect_err("strict must refuse before spawn");
        assert!(err.contains("strict mode"), "err: {err}");
        // 构造时没挂上盒 → 闸门按「通道无盒」拒绝（提示 start + 重启），
        // 而不是按磁盘上有没有 Start.exe。
        assert!(err.contains("no box attached"), "err: {err}");
        assert!(
            !err.contains("failed to spawn"),
            "refusal must precede spawn: {err}"
        );
    }

    #[tokio::test]
    async fn strict_off_keeps_fail_open_gate_wiring() {
        // 同样的不就绪环境，strict=false（默认）→ 闸门秒过。注意不能走
        // spawn_and_call 全程验证：fail-open 下它会真 spawn current_exe——
        // 而 bin 的 test 构建 harness 不跑 main()（executor 短路不生效），
        // 子进程会重跑整套测试（上一版就是这么挂死的）。改为直接调闸门。
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("config.json"),
            r#"{ "executor": { "enabled": true, "sandbox": true } }"#,
        )
        .expect("seed config.json");
        let store = nemesis_config::ConfigStore::load(&dir.path().join("config.json"))
            .expect("load config store");
        let handle = store.handle();

        let channel = build_executor_channel_with_extra_roots(
            dir.path(),
            dir.path(),
            handle,
            Vec::new(),
            true,
            None,
            None,
            Vec::new(),
        )
        .expect("build_executor_channel_with_extra_roots")
        .expect("enabled=true → Some(channel)");

        let gate = channel
            .strict_gate
            .as_ref()
            .expect("gate attached on the stdio channel too");
        gate().expect("strict=false → gate passes (fail-open, 现状)");
    }
}

/// （DACL 定向档）：hook 接线矩阵——关=Ok(None)、开=Some(fn)、
/// live 翻转热生效。fail-closed 分支（acl.strict + 后端不可用 → Err）无法在
/// 单测里自然触发（dacl_availability 探针在本机恒 Full，Vista+ 令牌 API 无
/// 法注入失败），语义由降级链代码路径 + 真进程验收覆盖。
#[cfg(all(feature = "sandbox", windows))]
mod dacl_hook_wiring {
    use crate::exec_world::build_executor_channel_with_extra_roots;

    fn seed(config: &str) -> (tempfile::TempDir, nemesis_config::ConfigHandle) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("config.json"), config).expect("seed config.json");
        let store = nemesis_config::ConfigStore::load(&dir.path().join("config.json"))
            .expect("load config store");
        (dir, store.handle())
    }

    fn channel_of(
        (dir, handle): &(tempfile::TempDir, nemesis_config::ConfigHandle),
    ) -> std::sync::Arc<nemesis_agent::ExecutorChannel> {
        build_executor_channel_with_extra_roots(
            dir.path(),
            dir.path(),
            handle.clone(),
            Vec::new(),
            true,
            None,
            None,
            Vec::new(),
        )
        .expect("build_executor_channel_with_extra_roots")
        .expect("enabled=true → Some(channel)")
    }

    #[test]
    fn hook_returns_none_when_dacl_off() {
        let seeded = seed(r#"{ "executor": { "enabled": true } }"#);
        let channel = channel_of(&seeded);
        let hook = channel
            .dacl_spawn
            .as_ref()
            .expect("windows+sandbox 构建必挂 hook");
        assert!(
            matches!(hook(), Ok(None)),
            "acl.dacl=false → Ok(None)（现状路径）"
        );
    }

    #[test]
    fn hook_returns_spawn_fn_when_dacl_on() {
        use nemesis_sandbox::backend::Availability;
        assert!(
            !matches!(
                nemesis_sandbox::backend::dacl_availability(),
                Availability::Unavailable(_)
            ),
            "本机探针应可用（与 token 套件同判据），否则本用例无意义"
        );
        let seeded = seed(r#"{ "executor": { "enabled": true, "acl": { "dacl": true } } }"#);
        let channel = channel_of(&seeded);
        let hook = channel.dacl_spawn.as_ref().expect("hook attached");
        let first = hook().expect("Ok").expect("dacl=true → Some(spawn_fn)");
        // spawn_fn 可重复获取（OnceLock 令牌缓存——不重复铸造）。
        assert!(hook().expect("Ok").is_some(), "二次咨询仍 Some");
        drop(first);
    }

    #[test]
    fn hook_flips_live_via_store_update() {
        // update() 在 ConfigStore 上（ConfigHandle 只有 read）；句柄必须与
        // store 同源（strict_gate_flips_live_via_store_update 同款约束）。
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("config.json"),
            r#"{ "executor": { "enabled": true } }"#,
        )
        .expect("seed config.json");
        let store =
            nemesis_config::ConfigStore::load(&dir.path().join("config.json")).expect("load store");
        let channel = build_executor_channel_with_extra_roots(
            dir.path(),
            dir.path(),
            store.handle(),
            Vec::new(),
            true,
            None,
            None,
            Vec::new(),
        )
        .expect("build")
        .expect("some");
        let hook = channel.dacl_spawn.as_ref().expect("hook attached");
        assert!(matches!(hook(), Ok(None)), "初始关 → None");

        store
            .update(|c| {
                c.executor.as_mut().expect("executor present").acl.dacl = true;
            })
            .expect("update store");
        // 真进程链全走：dacl 翻开 → availability 探针 → SID 派生 → 受限令牌
        // 铸造 → standing ACE 树铺设（tempdir 根 + config.json = 2 对象）→
        // Some(spawn_fn)。此前的假红根因（serde 双路径陷阱）已修：executor
        // 段无 acl 键时结构体级 Default::default() 不经字段级 serde default，
        // derive 的 max_files=0 让铺树预算直接耗尽——ExecutorAclConfig 手写
        // Default 后两条构造路径收敛（nemesis-config 同提交）。
        assert!(hook().expect("Ok").is_some(), "翻转后热生效 → Some");

        store
            .update(|c| {
                c.executor.as_mut().expect("executor present").acl.dacl = false;
            })
            .expect("update store back");
        assert!(matches!(hook(), Ok(None)), "翻回 → None");
    }
}

/// world 装配描述符（补测）：enabled → Some + stdio 语义 +
/// 写守卫根 + Spawn 车道 cwd 守卫（拒在 spawn 之前）。Tool 车道归一化不在此
/// 测——spawn_and_call 会 spawn current_exe（测试 harness 二进制会重跑整套
/// 测试，见上方 strict 测试的注释），真链路由 tests/executor.rs 覆盖。
#[cfg(all(feature = "sandbox", windows))]
mod world_descriptors {
    use crate::exec_world::build_workflow_world;
    use nemesis_sandbox::exec_world::{ExecOp, ExecutionWorld, SpawnOp, SpawnSemantics};

    fn seed_home(config: &str) -> (tempfile::TempDir, nemesis_config::ConfigHandle) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("config.json"), config).expect("seed config.json");
        let store = nemesis_config::ConfigStore::load(&dir.path().join("config.json"))
            .expect("load config store");
        (dir, store.handle())
    }

    #[tokio::test]
    async fn build_workflow_world_some_with_stdio_semantics_when_enabled() {
        let (dir, handle) = seed_home(r#"{ "executor": { "enabled": true, "sandbox": true } }"#);
        let world = build_workflow_world(
            dir.path(),
            dir.path(),
            vec![dir.path().join("w")],
            vec![dir.path().join("s")],
            Vec::new(),
            handle,
            None,
        )
        .expect("build")
        .expect("enabled=true → Some(world)");

        assert_eq!(world.name(), "executor-channel");
        assert!(
            world.supports_tool_calls(),
            "executor world has the tool lane"
        );
        // 临时 home 下 Sandboxie 未就绪 → 通道无 Start.exe → 描述轴 = ExecutorChild。
        assert_eq!(world.spawn_semantics(), SpawnSemantics::ExecutorChild);
        assert_eq!(world.writable_roots(), vec![dir.path().join("w")]);
        // 默认写守卫：根内 Ok / 根外 Err
        assert!(world.check_writable(&dir.path().join("w/def.json")).is_ok());
        assert!(
            world
                .check_writable(&dir.path().join("elsewhere/def.json"))
                .is_err()
        );

        // Spawn 车道 cwd 守卫：根外 cwd 在 spawn 之前被拒（不会真起进程）。
        let err = world
            .run(ExecOp::Spawn(SpawnOp {
                program: "cmd".into(),
                args: vec!["/c".into(), "echo".into(), "hi".into()],
                cwd: Some(dir.path().join("outside")),
                stdin: None,
                timeout_secs: Some(5),
            }))
            .await
            .expect_err("cwd outside spawn roots must be denied");
        assert!(err.contains("spawn roots"), "err: {err}");
    }

    #[tokio::test]
    async fn build_workflow_world_none_when_disabled_or_absent() {
        // 显式 enabled=false
        let (dir, handle) = seed_home(r#"{ "executor": { "enabled": false } }"#);
        let world = build_workflow_world(
            dir.path(),
            dir.path(),
            vec![dir.path().join("w")],
            vec![],
            Vec::new(),
            handle,
            None,
        )
        .expect("build");
        assert!(world.is_none(), "Layer 0: disabled → no world");

        // config 无 executor 段 → 同样 Layer 0
        let (dir2, handle2) = seed_home("{}");
        let world2 = build_workflow_world(
            dir2.path(),
            dir2.path(),
            vec![dir2.path().join("w")],
            vec![],
            Vec::new(),
            handle2,
            None,
        )
        .expect("build");
        assert!(world2.is_none(), "no executor section → no world");
    }
}

/// 直接对 `build_executor_channel_with_extra_roots` 的 Layer 0 / live probe 断言（不经过
/// `build_workflow_world` 包装）。probe 闭包持有的是 live ConfigStore 句柄
/// ——`store.update` 翻转后**同一通道**的 probe/gate 读数必须立刻变化，
/// 这是「dashboard 停/起沙盒不重启生效」的机制保证。
#[cfg(all(feature = "sandbox", windows))]
mod layer0_and_live_probe {
    use crate::exec_world::build_executor_channel_with_extra_roots;

    fn seed(config: &str) -> (tempfile::TempDir, nemesis_config::ConfigStore) {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("config.json"), config).expect("seed config.json");
        let store = nemesis_config::ConfigStore::load(&dir.path().join("config.json"))
            .expect("load config store");
        (dir, store)
    }

    #[test]
    fn layer0_disabled_yields_none_channel() {
        let (dir, store) = seed(r#"{ "executor": { "enabled": false, "sandbox": true } }"#);
        let channel = build_executor_channel_with_extra_roots(
            dir.path(),
            dir.path(),
            store.handle(),
            Vec::new(),
            true,
            None,
            None,
            Vec::new(),
        )
        .expect("build must not error on disabled config");
        assert!(channel.is_none(), "enabled=false → Layer 0, no channel");
    }

    #[test]
    fn layer0_absent_executor_section_yields_none_channel() {
        let (dir, store) = seed("{}");
        let channel = build_executor_channel_with_extra_roots(
            dir.path(),
            dir.path(),
            store.handle(),
            Vec::new(),
            true,
            None,
            None,
            Vec::new(),
        )
        .expect("build must not error on missing executor section");
        assert!(channel.is_none(), "no executor section → Layer 0");
    }

    #[tokio::test]
    async fn sandbox_probe_flips_live_via_store_update() {
        // 构造时 sandbox=false → probe 读 false；store.update 翻 true 后同一
        // 通道的 probe 必须读 true（ConfigStore 内存读，不落盘轮询）。
        let (dir, store) = seed(r#"{ "executor": { "enabled": true, "sandbox": false } }"#);
        let channel = build_executor_channel_with_extra_roots(
            dir.path(),
            dir.path(),
            store.handle(),
            Vec::new(),
            true,
            None,
            None,
            Vec::new(),
        )
        .expect("build")
        .expect("enabled=true → Some");
        assert!(!(channel.sandbox_probe)(), "sandbox=false at construction");

        store
            .update(|c| {
                c.executor = Some(nemesis_config::ExecutorSeparationConfig {
                    enabled: Some(true), // BUG-20261207-021：三态字段显式意志落 Some
                    sandbox: true,
                    allow_network: false,
                    strict: false,
                    // 新字段；本用例与 backend 选型无关，取缺省语义。
                    backend: "auto".to_string(),
                    // 新段；本用例与 DACL 定向档无关，取缺省（全关）。
                    acl: Default::default(),
                    // 新段；本用例与常驻档无关，取缺省（全关）。
                    persistent: Default::default(),
                    // 新段；本用例与 VM 后端无关，取缺省（默认关）。
                    vm: Default::default(),
                    // 新段（2026-11-14 MXC 护栏后端）；本用例与 mxc 无关，
                    // 取缺省（network=open / egress 空）。
                    mxc: Default::default(),
                    // 新字段（2026-12-05 #32 可验证凭据）；本用例与凭据无关，
                    // 取缺省（enabled=true / ttl=25h）。
                    credential: true,
                    credential_ttl_secs: 90_000,
                })
            })
            .expect("update store");
        assert!((channel.sandbox_probe)(), "same channel, live probe flip");

        // 翻回去也必须立即生效（停沙盒路径）。
        store
            .update(|c| {
                c.executor.as_mut().expect("executor present").sandbox = false;
            })
            .expect("update store back");
        assert!(!(channel.sandbox_probe)(), "flip back visible immediately");
    }

    #[tokio::test]
    async fn strict_gate_flips_live_via_store_update() {
        // 临时 home 下通道无盒（构造时 Start.exe 不存在）——strict=false 闸门
        // 秒过；live 翻 strict=true 后同一闸门必须拒绝（构造结果未挂盒）。
        let (dir, store) =
            seed(r#"{ "executor": { "enabled": true, "sandbox": true, "strict": false } }"#);
        let channel = build_executor_channel_with_extra_roots(
            dir.path(),
            dir.path(),
            store.handle(),
            Vec::new(),
            true,
            None,
            None,
            Vec::new(),
        )
        .expect("build")
        .expect("enabled=true → Some");
        let gate = channel.strict_gate.as_ref().expect("gate attached");
        gate().expect("strict=false → gate passes");

        store
            .update(|c| {
                c.executor.as_mut().expect("executor present").strict = true;
            })
            .expect("update store");
        let err = gate().expect_err("strict=true with no attached box must refuse");
        assert!(err.contains("no box attached"), "err: {err}");
    }
}

// ===========================================================================
// wave5：stdio 回退路径的 strict 提示尾注两臂——
// warn! 参数里的 load_live()（NEMESISBOT_HOME → config.json executor.strict）
// 真 ON / 假 OFF 两形态。env 变更持 GLOBAL_STATE_LOCK + EnvHomeGuard 隔离
//（crate::tests 纪律同源）。沙盒通道真挂载臂（will_attach=true）在无沙盒
// 测试环境结构性不可达，不在本轮范围。
// ===========================================================================

#[cfg(all(feature = "sandbox", windows))]
mod w5r2 {
    use crate::exec_world::build_executor_channel_with_extra_roots;
    use crate::tests::EnvHomeGuard;

    async fn build_with_home_strict(strict: bool) {
        let dir = tempfile::tempdir().expect("tempdir");
        let flag = if strict { "true" } else { "false" };
        std::fs::write(
            dir.path().join("config.json"),
            format!(
                r#"{{ "executor": {{ "enabled": true, "sandbox": true, "strict": {flag} }} }}"#
            ),
        )
        .expect("seed home config.json");

        let channel = build_executor_channel_with_extra_roots(
            dir.path(),
            dir.path(),
            {
                let store = nemesis_config::ConfigStore::load(&dir.path().join("config.json"))
                    .expect("load config store");
                store.handle()
            },
            Vec::new(),
            true,
            None,
            None,
            Vec::new(),
        )
        .expect("build_executor_channel")
        .expect("enabled=true → Some(channel)");
        let _ = channel; // stdio 回退装配成功即达靶（warn 尾注两形态）。
    }

    /// strict=ON → warn 尾注「sandboxed tool calls will be REFUSED」形态
    ///（load_live 读到 true）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // GLOBAL_STATE_LOCK 纪律：有意跨 await 持有
    async fn w5_stdio_fallback_warn_suffix_strict_on() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = tempfile::tempdir().expect("home tmp");
        std::fs::write(
            home.path().join("config.json"),
            r#"{ "executor": { "enabled": true, "sandbox": true, "strict": true } }"#,
        )
        .unwrap();
        let _env = EnvHomeGuard::point_at(home.path());
        build_with_home_strict(true).await;
    }

    /// strict=OFF → warn 尾注空串形态（load_live 读到 false）。
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // GLOBAL_STATE_LOCK 纪律：有意跨 await 持有
    async fn w5_stdio_fallback_warn_suffix_strict_off() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let home = tempfile::tempdir().expect("home tmp");
        std::fs::write(
            home.path().join("config.json"),
            r#"{ "executor": { "enabled": true, "sandbox": true, "strict": false } }"#,
        )
        .unwrap();
        let _env = EnvHomeGuard::point_at(home.path());
        build_with_home_strict(false).await;
    }
}

/// （goal 系统⑤镜像，2026-12-25 复审残留缺口修复）：装配面回读——
/// `read_extra_roots` 参数经 build 函数落到通道字段（子进程 env 透传的
/// 上游）。F8 同族残留的回归锁：goal 读根必须在装配面真实接进通道，
/// 不许再出现「gateway 侧挂根、executor 通道恒空」的两侧分叉。
#[test]
fn build_channel_carries_read_extra_roots() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("config.json"),
        r#"{ "executor": { "enabled": true } }"#,
    )
    .expect("seed config.json");
    let store = nemesis_config::ConfigStore::load(&dir.path().join("config.json"))
        .expect("load config store");

    let goals_root = dir.path().join("workspace").join("goals");
    let channel = build_executor_channel_with_extra_roots(
        dir.path(),
        dir.path(),
        store.handle(),
        Vec::new(),
        true,
        None,
        None,
        vec![goals_root.clone()],
    )
    .expect("build_executor_channel_with_extra_roots")
    .expect("enabled=true → Some(channel)");
    assert_eq!(
        channel.read_extra_roots,
        vec![goals_root],
        "装配面必须把读族根接进通道（env_pairs → 子进程围栏的上游）"
    );
}
