use super::*;

// ---------------------------------------------------------------------------
// CI 宿主 VM 瞬态弹性夹具（家族档案 botservice-tempdir-instant-death-family）
// ---------------------------------------------------------------------------
// 病征：活跃 tempdir 在 CI Windows 宿主 VM 上偶发整体消失（变体 A：夹具
// fs::write 撞 Os code 3 NotFound），或写成功后 load_config 的 exists()
// 微秒级假阴（变体 B："config file not found"）。跨 VM/跨 head 亚秒复红、
// 本地全 workspace 33k 测试全并行（nextest 独立进程形态）零复现 = 环境
// 专属瞬态，非产品缺陷。夹具层弹性吸收：NotFound → 重建母目录 + 退避
// 重试；重试耗尽照常 panic（保留真红面，不吞失败）。

thread_local! {
    /// 最近夹具写入的 config 内容（path → bytes）——变体 B 的 start 重试
    /// 重建用。nextest 每测试独立进程且夹具写-启动紧邻，同线程单测粒度
    /// 键查询安全。
    static FIXTURE_CONFIG_STASH: std::cell::RefCell<
        std::collections::HashMap<std::path::PathBuf, String>,
    > = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// 夹具写盘：NotFound（tempdir 母目录被抽走）时重建母目录并退避重试。
/// 收 `AsRef<[u8]>` 与原 `fs::write` 调用形（String/&String/&str/字节串）对齐。
fn write_config_resilient(path: &std::path::Path, bytes: impl AsRef<[u8]>) {
    let text = String::from_utf8_lossy(bytes.as_ref()).into_owned();
    FIXTURE_CONFIG_STASH.with(|m| {
        m.borrow_mut().insert(path.to_path_buf(), text);
    });
    for attempt in 0..3u32 {
        match std::fs::write(path, bytes.as_ref()) {
            Ok(()) => return,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::thread::sleep(std::time::Duration::from_millis(1 << attempt));
            }
            Err(e) => panic!("fixture write failed: {e}"),
        }
    }
    panic!("fixture tempdir vanished thrice: {}", path.display());
}

/// 变体 B 吸收：写成功后 load_config 的 exists() 微秒级假阴 → 从 stash
/// 重建 config 并重试 start。失败点在任何组件 spawn 之前（load_config
/// 在 broadcast 通道之后立即返回），state=Error 不阻塞重入，&self 重入安全。
fn start_resilient(svc: &BotService) {
    for attempt in 0..3u32 {
        match svc.start() {
            Ok(()) => return,
            Err(e) if e.to_string().contains("config file not found") => {
                let path = svc.config().config_path.clone();
                let bytes = FIXTURE_CONFIG_STASH.with(|m| m.borrow().get(&path).cloned());
                let bytes = bytes
                    .unwrap_or_else(|| panic!("start_resilient: no stash for {}", path.display()));
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                std::fs::write(&path, &bytes).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(1 << attempt));
            }
            Err(e) => panic!("start failed: {e}"),
        }
    }
    panic!(
        "start lost config thrice: {}",
        svc.config().config_path.display()
    );
}

fn make_config() -> BotServiceConfig {
    BotServiceConfig {
        config_path: PathBuf::from("test_config.json"),
        workspace: PathBuf::from("/tmp/test_workspace"),
        ..BotServiceConfig::default()
    }
}

fn make_config_with_file(dir: &std::path::Path) -> BotServiceConfig {
    let config_path = dir.join("config.json");
    let config_content = serde_json::json!({
        "workspace": dir.to_string_lossy(),
        "models": [
            {
                "model": "test/test-model-1.0",
                "api_key": "test-key-12345",
                "base_url": "",
                "is_default": true
            }
        ],
        "heartbeat": {
            "interval": 60,
            "enabled": true
        },
        "gateway": {
            "host": "127.0.0.1",
            "port": 8080
        },
        "security": {
            "enabled": true
        },
        "forge": {
            "enabled": false
        },
        "memory": {
            "enabled": false
        },
        "workflow": {
            "enabled": false
        },
        "devices": {
            "enabled": false,
            "monitor_usb": false
        },
        "agents": {
            "defaults": {
                "restrict_to_workspace": true
            }
        }
    });
    write_config_resilient(
        &config_path,
        serde_json::to_string_pretty(&config_content).unwrap(),
    );

    BotServiceConfig {
        config_path,
        workspace: dir.to_path_buf(),
        ..BotServiceConfig::default()
    }
}

#[test]
fn test_new_service_is_not_started() {
    let svc = BotService::new(make_config());
    assert_eq!(svc.get_state(), BotState::NotStarted);
    assert!(svc.get_error().is_none());
    assert!(svc.enabled_components().enabled_list().is_empty());
}

#[test]
fn test_start_fails_without_config_file() {
    let svc = BotService::new(make_config());
    // Should fail because test_config.json doesn't exist
    let result = svc.start();
    assert!(result.is_err());
    assert_eq!(svc.get_state(), BotState::Error);
    assert!(svc.get_error().is_some());
}

#[test]
fn test_stop_when_not_running_fails() {
    let svc = BotService::new(make_config());
    let result = svc.stop();
    assert!(result.is_err());
}

#[test]
fn test_stopping_state_rejects_second_stop() {
    // BUG-20261123-008 回归锁：stop() 占坑原子化后，并发第二个 stop（Ctrl+C
    // 信号臂与 /api/internal 双停机源赛跑）落在 Stopping 占坑态上必须诚实
    // Err——此前 check-then-act 分离，双 stop 都能通过 can_stop、双调
    // stop_all。确定性等价：手动置 Stopping（真实 stop() 占坑后的同一状态）
    // 断言 stop() 拒绝；can_stop(Stopping)=false 谓词断言在 state/tests.rs。
    let svc = BotService::new(make_config());
    {
        let mut inner = svc.inner.write();
        inner.state = BotState::Stopping;
    }
    let result = svc.stop();
    assert!(result.is_err(), "Stopping 占坑态必须拒绝第二次 stop");
    if let Err(e) = result {
        let msg = format!("{}", e);
        assert!(
            msg.contains("stopping"),
            "拒绝信息必须如实反映占坑态，得到: {msg}"
        );
    }
    // 占坑态不被失败的 stop 破坏（状态仍 Stopping，等真正停机流程写回）
    assert_eq!(svc.get_state(), BotState::Stopping);
}

#[test]
fn test_start_when_stopping_blocked() {
    // BUG-20261129-020 回归锁：start() 占坑检查统一走 can_start() 谓词
    // （旧内联 is_running()||Starting 漏拒 Stopping）。停机在途（Stopping
    // 占坑，stop_all 正持 services 写锁清空注册表）时穿透的 start 会在
    // 注册表清空后以全 None 注册表「空启动」→ Ok + Running 假运行。
    // 确定性等价：手动置 Stopping（真实 stop() 占坑后的同一状态），断言
    // start() 拒绝且占坑态不被破坏——范式同 test_stopping_state_rejects_second_stop。
    let svc = BotService::new(make_config());
    {
        let mut inner = svc.inner.write();
        inner.state = BotState::Stopping;
    }
    let result = svc.start();
    assert!(result.is_err(), "Stopping 占坑态必须拒绝 start");
    if let Err(e) = result {
        let msg = format!("{}", e);
        assert!(
            msg.contains("stopping"),
            "拒绝信息必须如实反映占坑态，得到: {msg}"
        );
    }
    assert_eq!(svc.get_state(), BotState::Stopping);
}

#[test]
fn test_start_aborted_when_stop_interrupts_startup() {
    // BUG-20261129-020 收尾对角边回归锁：can_stop 含 Starting（设计允许
    // 停机打断启动），start_services 期间并发 stop() 占坑 Stopping 后，
    // start 收尾不得把状态覆盖成 Running——必须诚实 Err，占坑权归停机流程。
    //
    // 确定性编排（三线程，无 sleep 竞态赌注）：
    //   T_start: start() 在 gated heartbeat 的 start() 内阻塞（持 services 读锁）
    //   T_stop : 见 entered → stop()（占坑 Stopping 后阻塞在 stop_all 等 services 写锁）
    //   主线程 : 轮询到 Stopping 占坑成立 → 放行 T_start → start 收尾 CAS 见 Stopping → Err
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};

    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = Arc::new(BotService::new(config));

    struct GatedHeartbeat {
        entered: AtomicBool,
        release: Mutex<bool>,
        cv: Condvar,
    }
    impl LifecycleService for GatedHeartbeat {
        fn start(&self) -> Result<(), String> {
            self.entered.store(true, Ordering::SeqCst);
            let mut gate = self.release.lock().unwrap();
            while !*gate {
                gate = self.cv.wait(gate).unwrap();
            }
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl HeartbeatService for GatedHeartbeat {}

    let hb = Arc::new(GatedHeartbeat {
        entered: AtomicBool::new(false),
        release: Mutex::new(false),
        cv: Condvar::new(),
    });
    svc.inject_heartbeat(hb.clone());

    // T_start：启动线程（在 gated heartbeat.start() 内阻塞）。
    let svc_start = svc.clone();
    let t_start = std::thread::spawn(move || svc_start.start());

    // 等 T_start 进入 gated start（Starting 占坑已成立）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !hb.entered.load(Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < deadline,
            "T_start 未在期限内进入 gated heartbeat.start()"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }

    // T_stop：并发停机（can_stop(Starting)=true → 占坑 Stopping → stop_all
    // 阻塞等 T_start 手里的 services 读锁）。
    let svc_stop = svc.clone();
    let t_stop = std::thread::spawn(move || svc_stop.stop());

    // 等 Stopping 占坑成立（T_stop 已原子占坑、阻塞在 stop_all）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while svc.get_state() != BotState::Stopping {
        assert!(
            std::time::Instant::now() < deadline,
            "T_stop 未在期限内占坑 Stopping（当前: {}）",
            svc.get_state()
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }

    // 放行 T_start：start_services 走完、释放读锁 → 收尾 CAS 见 Stopping。
    *hb.release.lock().unwrap() = true;
    hb.cv.notify_all();

    let start_result = t_start.join().expect("T_start 不应 panic");
    assert!(
        start_result.is_err(),
        "停机在途打断启动时 start() 必须诚实 Err，得到 Ok"
    );
    if let Err(e) = start_result {
        let msg = format!("{}", e);
        assert!(
            msg.contains("aborted"),
            "拒绝信息必须点明启动被并发停机中止，得到: {msg}"
        );
    }

    // T_stop 收尾：stop_all 拿到写锁 → 停服务 → NotStarted。
    let stop_result = t_stop.join().expect("T_stop 不应 panic");
    assert!(stop_result.is_ok(), "并发 stop 应正常完成: {stop_result:?}");
    assert_eq!(
        svc.get_state(),
        BotState::NotStarted,
        "停机流程收尾状态必须不被 start 覆盖"
    );
}

#[test]
fn test_restart_when_not_running_starts() {
    let svc = BotService::new(make_config());
    // Restart on a stopped bot will try to start and fail due to missing config
    let result = svc.restart();
    assert!(result.is_err());
}

#[test]
fn test_get_components_when_stopped() {
    let svc = BotService::new(make_config());
    let components = svc.get_components();
    assert!(components.is_empty());
}

#[test]
fn test_save_config_writes_to_disk() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");

    // Write initial config
    let initial_config = serde_json::json!({
        "models": [
            {
                "model": "test/model-1.0",
                "api_key": "test-key",
                "base_url": "",
                "is_default": true
            }
        ]
    });
    write_config_resilient(
        &config_path,
        serde_json::to_string_pretty(&initial_config).unwrap(),
    );

    let svc = BotService::new(BotServiceConfig {
        config_path: config_path.clone(),
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    let new_config = serde_json::json!({
        "models": [
            {
                "model": "test/model-2.0",
                "api_key": "new-key",
                "base_url": "http://localhost:9090",
                "is_default": true
            }
        ]
    });

    let result = svc.save_config(&new_config, false);
    assert!(result.is_ok());

    // Verify file was written
    let content = std::fs::read_to_string(&config_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert_eq!(parsed["models"][0]["model"], "test/model-2.0");
    assert_eq!(parsed["models"][0]["api_key"], "new-key");
}

#[test]
fn test_save_config_rejects_invalid_json() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    write_config_resilient(&config_path, "{}");

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    // Not an object
    let result = svc.save_config(&serde_json::json!("not an object"), false);
    assert!(result.is_err());
}

#[test]
fn test_save_config_rejects_no_models() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    write_config_resilient(&config_path, "{}");

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    let result = svc.save_config(&serde_json::json!({ "models": [] }), false);
    assert!(result.is_err());
}

#[test]
fn test_save_config_rejects_no_api_key() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    write_config_resilient(&config_path, "{}");

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    let result = svc.save_config(
        &serde_json::json!({
            "models": [{ "model": "test/1.0", "api_key": "", "base_url": "", "is_default": true }]
        }),
        false,
    );
    assert!(result.is_err());
}

#[test]
fn test_validate_config_checks_models() {
    let dir = tempfile::tempdir().unwrap();
    // Config with no models — 校验失败降级启动：
    // start() Ok + state=Running + last_error 保留失败记录 + can_stop（shutdown
    // 路径能完整停机，此前 Error 态跳过 bot stop）。
    let config_path = dir.path().join("config.json");
    write_config_resilient(&config_path, r#"{"models": []}"#);

    let svc = BotService::new(BotServiceConfig {
        config_path,
        ..BotServiceConfig::default()
    });

    let result = svc.start();
    assert!(result.is_ok());
    assert_eq!(svc.get_state(), BotState::Running);
    assert!(svc.get_error().unwrap().contains("no models configured"));
    assert!(svc.get_state().can_stop());
    assert!(svc.stop().is_ok());
}

#[test]
fn test_validate_config_checks_api_keys() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    write_config_resilient(
        &config_path,
        r#"{"models": [{"model": "test/1.0", "api_key": "", "base_url": "", "is_default": true}]}"#,
    );

    let svc = BotService::new(BotServiceConfig {
        config_path,
        ..BotServiceConfig::default()
    });

    // 校验失败降级启动：Ok + Running + 失败记录保留。
    let result = svc.start();
    assert!(result.is_ok());
    assert_eq!(svc.get_state(), BotState::Running);
    assert!(
        svc.get_error()
            .unwrap()
            .contains("no model with valid API key")
    );
}

#[test]
fn test_full_start_stop_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    // Start should succeed
    let result = svc.start();
    assert!(result.is_ok());
    assert_eq!(svc.get_state(), BotState::Running);

    // Verify core components are enabled
    let enabled = svc.enabled_components();
    assert!(enabled.is_enabled(Component::Bus));
    assert!(enabled.is_enabled(Component::Agent));
    assert!(enabled.is_enabled(Component::Channels));
    assert!(enabled.is_enabled(Component::Health));
    assert!(enabled.is_enabled(Component::Cron));
    assert!(enabled.is_enabled(Component::Skills));
    assert!(enabled.is_enabled(Component::Observer));

    // Stop should succeed
    let result = svc.stop();
    assert!(result.is_ok());
    assert_eq!(svc.get_state(), BotState::NotStarted);
    assert!(svc.enabled_components().enabled_list().is_empty());
}

#[test]
fn test_restart_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    // Start
    start_resilient(&svc);
    assert_eq!(svc.get_state(), BotState::Running);

    // Restart
    let result = svc.restart();
    assert!(result.is_ok());
    assert_eq!(svc.get_state(), BotState::Running);
}

#[test]
fn test_double_start_fails() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    start_resilient(&svc);
    let result = svc.start();
    assert!(result.is_err());
}

#[test]
fn test_inject_and_get_forge() {
    let svc = BotService::new(make_config());

    // Before injection
    assert!(svc.get_forge().is_none());

    // Create a mock forge service
    struct MockForge;
    impl LifecycleService for MockForge {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl ForgeService for MockForge {
        fn forge_name(&self) -> &str {
            "mock_forge"
        }
    }

    svc.inject_forge(Arc::new(MockForge));
    assert!(svc.get_forge().is_some());
    assert_eq!(svc.get_forge().unwrap().forge_name(), "mock_forge");
}

#[test]
fn test_inject_memory() {
    let svc = BotService::new(make_config());
    assert!(svc.get_memory().is_none());

    struct MockMemory;
    impl LifecycleService for MockMemory {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl MemoryService for MockMemory {}

    svc.inject_memory(Arc::new(MockMemory));
    assert!(svc.get_memory().is_some());
}

#[test]
fn test_config_path() {
    let config = make_config();
    assert_eq!(config.config_path, PathBuf::from("test_config.json"));
}

#[test]
fn test_save_config_atomic_write() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");

    // Write initial config
    let initial = serde_json::json!({
        "models": [{ "model": "test/1.0", "api_key": "key1", "base_url": "", "is_default": true }]
    });
    write_config_resilient(&config_path, serde_json::to_string(&initial).unwrap());

    let svc = BotService::new(BotServiceConfig {
        config_path: config_path.clone(),
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    // Update config
    let updated = serde_json::json!({
        "models": [{ "model": "test/2.0", "api_key": "key2", "base_url": "", "is_default": true }]
    });
    svc.save_config(&updated, false).unwrap();

    // Verify no temp file left behind
    assert!(!config_path.with_extension("json.tmp").exists());

    // Verify content is the updated config
    let content = std::fs::read_to_string(&config_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert_eq!(parsed["models"][0]["model"], "test/2.0");
}

#[test]
fn test_save_config_creates_parent_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("subdir").join("config.json");

    let svc = BotService::new(BotServiceConfig {
        config_path: config_path.clone(),
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    let config = serde_json::json!({
        "models": [{ "model": "test/1.0", "api_key": "key1", "base_url": "", "is_default": true }]
    });

    svc.save_config(&config, false).unwrap();
    assert!(config_path.exists());
}

#[test]
fn test_enabled_components_disable_all() {
    let mut ec = EnabledComponents::new();
    ec.enable(Component::Bus);
    ec.enable(Component::Agent);
    assert_eq!(ec.enabled_list().len(), 2);

    ec.disable_all();
    assert!(ec.enabled_list().is_empty());
}

#[test]
fn test_component_labels() {
    assert_eq!(Component::Bus.label(), "bus");
    assert_eq!(Component::Forge.label(), "forge");
    assert_eq!(Component::Observer.label(), "observer");
    assert_eq!(Component::Health.label(), "health");
}

#[test]
fn test_get_components_reflects_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    start_resilient(&svc);

    let components = svc.get_components();
    assert!(components.contains_key("bus"));
    assert!(components.contains_key("agent"));
    assert!(components.contains_key("channels"));
}

#[test]
fn test_workspace_returns_resolved_path() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    // Before start, workspace is empty
    assert!(svc.workspace().as_os_str().is_empty() || svc.workspace().exists());

    start_resilient(&svc);
    // After start, workspace should be resolved
    assert!(!svc.workspace().as_os_str().is_empty());
}

// ============================================================
// Additional tests for inject/get methods, serialization,
// and configuration edge cases
// ============================================================

#[test]
fn test_inject_and_get_cron() {
    let svc = BotService::new(make_config());

    struct MockCron;
    impl LifecycleService for MockCron {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl CronService for MockCron {}

    svc.inject_cron(Arc::new(MockCron));
    // Cron is not directly gettable but injection should not panic
}

#[test]
fn test_inject_security() {
    let svc = BotService::new(make_config());

    struct MockSecurity;
    impl SecurityService for MockSecurity {}

    svc.inject_security(Arc::new(MockSecurity));
}

#[test]
fn test_inject_workflow() {
    let svc = BotService::new(make_config());

    struct MockWorkflow;
    impl WorkflowService for MockWorkflow {}

    svc.inject_workflow(Arc::new(MockWorkflow));
}

#[test]
fn test_inject_skills() {
    let svc = BotService::new(make_config());

    struct MockSkills;
    impl SkillsService for MockSkills {}

    svc.inject_skills(Arc::new(MockSkills));
}

#[test]
fn test_inject_observer() {
    let svc = BotService::new(make_config());

    struct MockObserver;
    impl ObserverManager for MockObserver {
        fn has_observers(&self) -> bool {
            false
        }
    }

    svc.inject_observer(Arc::new(MockObserver));
}

#[test]
fn test_inject_heartbeat() {
    let svc = BotService::new(make_config());

    struct MockHeartbeat;
    impl LifecycleService for MockHeartbeat {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl HeartbeatService for MockHeartbeat {}

    svc.inject_heartbeat(Arc::new(MockHeartbeat));
}

#[test]
fn test_inject_devices() {
    let svc = BotService::new(make_config());

    struct MockDevices;
    impl LifecycleService for MockDevices {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl DeviceService for MockDevices {}

    svc.inject_devices(Arc::new(MockDevices));
}

#[test]
fn test_inject_health() {
    let svc = BotService::new(make_config());

    struct MockHealth;
    impl LifecycleService for MockHealth {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl HealthServer for MockHealth {}

    svc.inject_health(Arc::new(MockHealth));
}

#[test]
fn test_inject_channels() {
    let svc = BotService::new(make_config());

    struct MockChannels;
    impl LifecycleService for MockChannels {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl ChannelManager for MockChannels {
        fn enabled_channels(&self) -> Vec<String> {
            vec![]
        }
    }

    svc.inject_channels(Arc::new(MockChannels));
    assert!(svc.get_channel_manager().is_some());
}

#[test]
fn test_inject_agent() {
    let svc = BotService::new(make_config());

    struct MockAgent;
    impl LifecycleService for MockAgent {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl AgentLoopService for MockAgent {}

    svc.inject_agent(Arc::new(MockAgent));
    assert!(svc.get_agent_loop().is_some());
}

#[test]
fn test_bot_service_config_default() {
    let config = BotServiceConfig::default();
    assert!(config.security_enabled);
    assert!(!config.forge_enabled);
    assert!(!config.cluster_enabled);
    assert!(config.workspace.as_os_str().is_empty());
    assert_eq!(config.gateway_port, 8080);
}

#[test]
fn test_component_serialization() {
    let component = Component::Bus;
    let json = serde_json::to_string(&component).unwrap();
    let restored: Component = serde_json::from_str(&json).unwrap();
    assert_eq!(restored, Component::Bus);
}

#[test]
fn test_component_all_labels() {
    assert_eq!(Component::Bus.label(), "bus");
    assert_eq!(Component::Channels.label(), "channels");
    assert_eq!(Component::Agent.label(), "agent");
    assert_eq!(Component::Security.label(), "security");
    assert_eq!(Component::Forge.label(), "forge");
    assert_eq!(Component::Cluster.label(), "cluster");
    assert_eq!(Component::Memory.label(), "memory");
    assert_eq!(Component::Workflow.label(), "workflow");
    assert_eq!(Component::Skills.label(), "skills");
    assert_eq!(Component::Cron.label(), "cron");
    assert_eq!(Component::Heartbeat.label(), "heartbeat");
    assert_eq!(Component::Devices.label(), "devices");
    assert_eq!(Component::Health.label(), "health");
    assert_eq!(Component::Observer.label(), "observer");
}

#[test]
fn test_enabled_components_serialization() {
    let mut ec = EnabledComponents::new();
    ec.enable(Component::Bus);
    ec.enable(Component::Agent);
    let list = ec.enabled_list();
    assert_eq!(list.len(), 2);
    assert!(list.contains(&Component::Bus));
    assert!(list.contains(&Component::Agent));
}

#[test]
fn test_enabled_components_is_enabled() {
    let mut ec = EnabledComponents::new();
    assert!(!ec.is_enabled(Component::Bus));
    ec.enable(Component::Bus);
    assert!(ec.is_enabled(Component::Bus));
    assert!(!ec.is_enabled(Component::Agent));
}

#[test]
fn test_bot_state_transitions() {
    assert!(BotState::NotStarted.can_start());
    assert!(!BotState::NotStarted.can_stop());

    assert!(!BotState::Running.can_start());
    assert!(BotState::Running.can_stop());

    assert!(BotState::Error.can_start());
    assert!(!BotState::Error.can_stop());
}

#[test]
fn test_bot_state_display() {
    assert_eq!(BotState::NotStarted.to_string(), "not_started");
    assert_eq!(BotState::Running.to_string(), "running");
    assert_eq!(BotState::Error.to_string(), "error");
}

#[test]
fn test_get_config_returns_copy() {
    let svc = BotService::new(make_config());
    let config1 = svc.get_config();
    let config2 = svc.get_config();
    assert_eq!(config1.config_path, config2.config_path);
}

#[test]
fn test_get_channel_manager_none() {
    let svc = BotService::new(make_config());
    assert!(svc.get_channel_manager().is_none());
}

#[test]
fn test_get_agent_loop_none() {
    let svc = BotService::new(make_config());
    assert!(svc.get_agent_loop().is_none());
}

// ============================================================
// Additional coverage tests for 95%+ target
// ============================================================

// --- EnabledComponents ---

#[test]
fn test_enabled_components_default() {
    let ec = EnabledComponents::default();
    assert!(ec.enabled_list().is_empty());
}

#[test]
fn test_enabled_components_disable() {
    let mut ec = EnabledComponents::new();
    ec.enable(Component::Bus);
    assert!(ec.is_enabled(Component::Bus));
    ec.disable(Component::Bus);
    assert!(!ec.is_enabled(Component::Bus));
}

#[test]
fn test_enabled_components_is_enabled_unknown() {
    // is_enabled for a component that was never inserted should return false
    let _ec = EnabledComponents::new();
    // All components are inserted in new(), so test with a fresh one
    // but after disable_all
    let mut ec = EnabledComponents::new();
    ec.disable_all();
    assert!(!ec.is_enabled(Component::Bus));
}

#[test]
fn test_enabled_components_enable_disable_roundtrip() {
    let mut ec = EnabledComponents::new();
    for comp in [
        Component::Bus,
        Component::Channels,
        Component::Agent,
        Component::Security,
        Component::Forge,
        Component::Cluster,
        Component::Memory,
        Component::Workflow,
        Component::Skills,
        Component::Cron,
        Component::Heartbeat,
        Component::Devices,
        Component::Health,
        Component::Observer,
    ] {
        ec.enable(comp);
        assert!(ec.is_enabled(comp));
        ec.disable(comp);
        assert!(!ec.is_enabled(comp));
    }
}

// --- Component ---

#[test]
fn test_component_all_variants_serde() {
    let all = vec![
        Component::Bus,
        Component::Channels,
        Component::Agent,
        Component::Security,
        Component::Forge,
        Component::Cluster,
        Component::Memory,
        Component::Workflow,
        Component::Skills,
        Component::Cron,
        Component::Heartbeat,
        Component::Devices,
        Component::Health,
        Component::Observer,
    ];
    for comp in &all {
        let json = serde_json::to_string(comp).unwrap();
        let back: Component = serde_json::from_str(&json).unwrap();
        assert_eq!(*comp, back);
    }
}

#[test]
fn test_component_copy_eq() {
    let a = Component::Bus;
    let b = a;
    assert_eq!(a, b);
}

#[test]
fn test_component_hash_in_set() {
    use std::collections::HashSet;
    let mut set = HashSet::new();
    set.insert(Component::Bus);
    set.insert(Component::Bus);
    set.insert(Component::Agent);
    assert_eq!(set.len(), 2);
}

// --- BotServiceConfig ---

#[test]
fn test_config_ref_accessor() {
    let svc = BotService::new(make_config());
    assert_eq!(svc.config().config_path, PathBuf::from("test_config.json"));
}

#[test]
fn test_model_entry_serde() {
    let entry = ModelEntry {
        model: "test/model-1.0".to_string(),
        api_key: "key123".to_string(),
        base_url: "http://localhost:8080".to_string(),
        is_default: true,
    };
    let json = serde_json::to_string(&entry).unwrap();
    let back: ModelEntry = serde_json::from_str(&json).unwrap();
    assert_eq!(back.model, "test/model-1.0");
    assert_eq!(back.api_key, "key123");
    assert_eq!(back.base_url, "http://localhost:8080");
    assert!(back.is_default);
}

#[test]
fn test_model_entry_api_base_alias() {
    // The alias "api_base" should also deserialize into base_url
    let json =
        r#"{"model":"test/1","api_key":"k","api_base":"http://host:123","is_default":false}"#;
    let entry: ModelEntry = serde_json::from_str(json).unwrap();
    assert_eq!(entry.base_url, "http://host:123");
}

#[test]
fn test_model_entry_defaults() {
    let json = r#"{"model":"test/1"}"#;
    let entry: ModelEntry = serde_json::from_str(json).unwrap();
    assert!(entry.api_key.is_empty());
    assert!(entry.base_url.is_empty());
    assert!(!entry.is_default);
}

// --- LifecycleService trait default impl ---

struct MockLifecycle;
impl LifecycleService for MockLifecycle {}

#[test]
fn test_lifecycle_service_default_start() {
    let svc = MockLifecycle;
    assert!(svc.start().is_ok());
}

#[test]
fn test_lifecycle_service_default_stop() {
    let svc = MockLifecycle;
    assert!(svc.stop().is_ok());
}

// --- AgentLoopService trait default impl ---

struct MockAgentDefault;
impl LifecycleService for MockAgentDefault {
    fn start(&self) -> Result<(), String> {
        Ok(())
    }
    fn stop(&self) -> Result<(), String> {
        Ok(())
    }
}
impl AgentLoopService for MockAgentDefault {}

#[test]
fn test_agent_loop_default_process_heartbeat() {
    let agent = MockAgentDefault;
    let result = agent.process_heartbeat();
    assert!(result.is_ok());
    assert!(result.unwrap().is_empty());
}

// --- HeartbeatHandler ---

#[test]
fn test_create_heartbeat_handler_skips_bootstrap() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());

    // Create BOOTSTRAP.md in workspace
    write_config_resilient(&dir.path().join("BOOTSTRAP.md"), "# init");

    let svc = BotService::new(config);
    start_resilient(&svc);

    let handler = svc.create_heartbeat_handler();
    // Should not panic when bootstrap exists
    handler();
}

#[test]
fn test_create_heartbeat_handler_no_agent() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());

    let svc = BotService::new(config);
    start_resilient(&svc);

    // No agent injected, so handler should log warning but not panic
    let handler = svc.create_heartbeat_handler();
    handler(); // Should not panic
}

#[tokio::test]
async fn test_create_heartbeat_handler_with_agent() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());

    let svc = BotService::new(config);

    struct MockAgentHeartbeat;
    impl LifecycleService for MockAgentHeartbeat {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl AgentLoopService for MockAgentHeartbeat {
        fn process_heartbeat(&self) -> Result<String, String> {
            Ok("heartbeat ok".to_string())
        }
    }

    svc.inject_agent(Arc::new(MockAgentHeartbeat));
    start_resilient(&svc);

    let handler = svc.create_heartbeat_handler();
    handler(); // Should call process_heartbeat
}

#[tokio::test]
async fn test_create_heartbeat_handler_agent_error() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());

    let svc = BotService::new(config);

    struct MockAgentError;
    impl LifecycleService for MockAgentError {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl AgentLoopService for MockAgentError {
        fn process_heartbeat(&self) -> Result<String, String> {
            Err("heartbeat failed".to_string())
        }
    }

    svc.inject_agent(Arc::new(MockAgentError));
    start_resilient(&svc);

    let handler = svc.create_heartbeat_handler();
    handler(); // Should handle error gracefully
}

// --- Cancel receiver ---

#[test]
fn test_cancel_receiver_none_before_start() {
    let svc = BotService::new(make_config());
    assert!(svc.cancel_receiver().is_none());
}

#[test]
fn test_cancel_receiver_some_after_start() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    start_resilient(&svc);
    assert!(svc.cancel_receiver().is_some());
}

// --- Restart callback ---

#[test]
fn test_set_restart_callback() {
    let svc = BotService::new(make_config());
    let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let called_clone = called.clone();
    svc.set_restart_callback(Box::new(move || {
        called_clone.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }));
    // Trigger the callback by accessing internal state
    assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
}

// --- Log hooks ---

#[test]
fn test_register_log_hook() {
    let svc = BotService::new(make_config());

    struct TestHook;
    impl crate::log_hook::LogHook for TestHook {
        fn on_log(&self, _event: crate::log_hook::LogEvent) {}
    }

    assert!(svc.log_hooks().is_empty());
    svc.register_log_hook(Arc::new(TestHook));
    assert_eq!(svc.log_hooks().len(), 1);
}

#[test]
fn test_register_multiple_log_hooks() {
    let svc = BotService::new(make_config());

    struct TestHook1;
    impl crate::log_hook::LogHook for TestHook1 {
        fn on_log(&self, _event: crate::log_hook::LogEvent) {}
    }
    struct TestHook2;
    impl crate::log_hook::LogHook for TestHook2 {
        fn on_log(&self, _event: crate::log_hook::LogEvent) {}
    }

    svc.register_log_hook(Arc::new(TestHook1));
    svc.register_log_hook(Arc::new(TestHook2));
    assert_eq!(svc.log_hooks().len(), 2);
}

// --- save_config_and_restart ---

#[test]
fn test_save_config_and_restart_not_running() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    let config = serde_json::json!({
        "models": [{ "model": "test/1.0", "api_key": "key1", "base_url": "", "is_default": true }]
    });

    // Bot is not running, so restart won't trigger callback
    let result = svc.save_config_and_restart(&config);
    assert!(result.is_ok());
}

// --- load_config workspace resolution ---

#[test]
fn test_load_config_workspace_from_config_file() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    let workspace_dir = dir.path().join("my_workspace");
    std::fs::create_dir_all(&workspace_dir).unwrap();

    let config_content = serde_json::json!({
        "workspace": workspace_dir.to_string_lossy(),
        "models": [
            { "model": "test/1.0", "api_key": "test-key", "base_url": "", "is_default": true }
        ]
    });
    write_config_resilient(
        &config_path,
        serde_json::to_string(&config_content).unwrap(),
    );

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: PathBuf::new(),
        ..BotServiceConfig::default()
    });

    start_resilient(&svc);
    assert_eq!(svc.workspace(), workspace_dir);
}

#[test]
fn test_load_config_workspace_from_config_field() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");

    // Config file has no workspace field
    let config_content = serde_json::json!({
        "models": [
            { "model": "test/1.0", "api_key": "test-key", "base_url": "", "is_default": true }
        ]
    });
    write_config_resilient(
        &config_path,
        serde_json::to_string(&config_content).unwrap(),
    );

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: PathBuf::from("/fallback/workspace"),
        ..BotServiceConfig::default()
    });

    start_resilient(&svc);
    assert_eq!(svc.workspace(), PathBuf::from("/fallback/workspace"));
}

#[test]
fn test_load_config_workspace_default_to_parent() {
    let dir = tempfile::tempdir().unwrap();
    let subdir = dir.path().join("nested");
    std::fs::create_dir_all(&subdir).unwrap();
    let config_path = subdir.join("config.json");

    let config_content = serde_json::json!({
        "models": [
            { "model": "test/1.0", "api_key": "test-key", "base_url": "", "is_default": true }
        ]
    });
    write_config_resilient(
        &config_path,
        serde_json::to_string(&config_content).unwrap(),
    );

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: PathBuf::new(), // empty, no fallback
        ..BotServiceConfig::default()
    });

    start_resilient(&svc);
    // Should fall back to parent directory of config file
    assert_eq!(svc.workspace(), subdir);
}

// --- init_components conditional branches ---

fn make_config_with_flags(
    dir: &std::path::Path,
    forge_enabled: bool,
    memory_enabled: bool,
    workflow_enabled: bool,
    cluster_enabled: bool,
    devices_enabled: bool,
    heartbeat_enabled: bool,
) -> BotServiceConfig {
    let config_path = dir.join("config.json");
    let config_content = serde_json::json!({
        "models": [
            { "model": "test/1.0", "api_key": "test-key", "base_url": "", "is_default": true }
        ],
        "forge": { "enabled": forge_enabled },
        "memory": { "enabled": memory_enabled },
        "workflow": { "enabled": workflow_enabled },
        "devices": { "enabled": devices_enabled, "monitor_usb": false },
        "heartbeat": { "enabled": heartbeat_enabled, "interval": 60 },
        "security": { "enabled": true }
    });
    write_config_resilient(
        &config_path,
        serde_json::to_string(&config_content).unwrap(),
    );

    BotServiceConfig {
        config_path,
        workspace: dir.to_path_buf(),
        forge_enabled,
        memory_enabled,
        workflow_enabled,
        cluster_enabled,
        ..BotServiceConfig::default()
    }
}

#[test]
fn test_init_components_forge_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_flags(dir.path(), true, false, false, false, false, true);
    let svc = BotService::new(config);
    start_resilient(&svc);

    let enabled = svc.enabled_components();
    assert!(enabled.is_enabled(Component::Forge));
}

#[test]
fn test_init_components_cluster_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_flags(dir.path(), false, false, false, true, false, true);
    let svc = BotService::new(config);
    start_resilient(&svc);

    let enabled = svc.enabled_components();
    assert!(enabled.is_enabled(Component::Cluster));
}

#[test]
fn test_init_components_memory_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_flags(dir.path(), false, true, false, false, false, true);
    let svc = BotService::new(config);
    start_resilient(&svc);

    let enabled = svc.enabled_components();
    assert!(enabled.is_enabled(Component::Memory));
}

#[test]
fn test_init_components_workflow_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_flags(dir.path(), false, false, true, false, false, true);
    let svc = BotService::new(config);
    start_resilient(&svc);

    let enabled = svc.enabled_components();
    assert!(enabled.is_enabled(Component::Workflow));
}

#[test]
fn test_init_components_devices_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_flags(dir.path(), false, false, false, false, true, true);
    let svc = BotService::new(config);
    start_resilient(&svc);

    let enabled = svc.enabled_components();
    assert!(enabled.is_enabled(Component::Devices));
}

#[test]
fn test_init_components_heartbeat_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_flags(dir.path(), false, false, false, false, false, false);
    let svc = BotService::new(config);
    start_resilient(&svc);

    let enabled = svc.enabled_components();
    assert!(!enabled.is_enabled(Component::Heartbeat));
}

#[test]
fn test_init_components_all_disabled_optional() {
    let dir = tempfile::tempdir().unwrap();
    // Security enabled = false in both config and BotServiceConfig
    let config_path = dir.path().join("config.json");
    let config_content = serde_json::json!({
        "models": [
            { "model": "test/1.0", "api_key": "test-key", "base_url": "", "is_default": true }
        ],
        "forge": { "enabled": false },
        "memory": { "enabled": false },
        "workflow": { "enabled": false },
        "devices": { "enabled": false, "monitor_usb": false },
        "heartbeat": { "enabled": false, "interval": 60 },
        "security": { "enabled": false }
    });
    write_config_resilient(
        &config_path,
        serde_json::to_string(&config_content).unwrap(),
    );

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        security_enabled: false,
        ..BotServiceConfig::default()
    });
    start_resilient(&svc);

    let enabled = svc.enabled_components();
    assert!(!enabled.is_enabled(Component::Forge));
    assert!(!enabled.is_enabled(Component::Memory));
    assert!(!enabled.is_enabled(Component::Workflow));
    assert!(!enabled.is_enabled(Component::Cluster));
    assert!(!enabled.is_enabled(Component::Devices));
    assert!(!enabled.is_enabled(Component::Heartbeat));
    assert!(!enabled.is_enabled(Component::Security));
}

// --- start_services with injected services ---

#[test]
fn test_start_services_with_channel_manager() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct MockChannelsWithNames;
    impl LifecycleService for MockChannelsWithNames {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl ChannelManager for MockChannelsWithNames {
        fn enabled_channels(&self) -> Vec<String> {
            vec!["web".to_string(), "discord".to_string()]
        }
    }

    svc.inject_channels(Arc::new(MockChannelsWithNames));
    start_resilient(&svc);
    assert!(svc.get_channel_manager().is_some());
    let channels = svc.get_channel_manager().unwrap();
    assert_eq!(channels.enabled_channels(), vec!["web", "discord"]);
}

#[test]
fn test_start_services_heartbeat_start_failure() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct FailingHeartbeat;
    impl LifecycleService for FailingHeartbeat {
        fn start(&self) -> Result<(), String> {
            Err("heartbeat start error".to_string())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl HeartbeatService for FailingHeartbeat {}

    svc.inject_heartbeat(Arc::new(FailingHeartbeat));
    let result = svc.start();
    assert!(result.is_err());
    assert!(svc.get_error().unwrap().contains("heartbeat"));
}

#[test]
fn test_start_services_devices_start_failure() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct FailingDevices;
    impl LifecycleService for FailingDevices {
        fn start(&self) -> Result<(), String> {
            Err("devices start error".to_string())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl DeviceService for FailingDevices {}

    svc.inject_devices(Arc::new(FailingDevices));
    let result = svc.start();
    assert!(result.is_err());
    assert!(svc.get_error().unwrap().contains("device"));
}

#[test]
fn test_start_services_channel_start_failure() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct FailingChannels;
    impl LifecycleService for FailingChannels {
        fn start(&self) -> Result<(), String> {
            Err("channels start error".to_string())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl ChannelManager for FailingChannels {
        fn enabled_channels(&self) -> Vec<String> {
            vec![]
        }
    }

    svc.inject_channels(Arc::new(FailingChannels));
    let result = svc.start();
    assert!(result.is_err());
    assert!(svc.get_error().unwrap().contains("channel"));
}

#[test]
fn test_start_services_cron_non_fatal_failure() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct FailingCron;
    impl LifecycleService for FailingCron {
        fn start(&self) -> Result<(), String> {
            Err("cron start error".to_string())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl CronService for FailingCron {}

    svc.inject_cron(Arc::new(FailingCron));
    // Cron failure is non-fatal - bot should still start
    let result = svc.start();
    assert!(result.is_ok());
    assert_eq!(svc.get_state(), BotState::Running);
}

#[test]
fn test_start_services_forge_start_failure() {
    let dir = tempfile::tempdir().unwrap();
    // Enable forge in config
    let config = make_config_with_flags(dir.path(), true, false, false, false, false, true);
    let svc = BotService::new(config);

    struct FailingForge;
    impl LifecycleService for FailingForge {
        fn start(&self) -> Result<(), String> {
            Err("forge start error".to_string())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl ForgeService for FailingForge {
        fn forge_name(&self) -> &str {
            "failing_forge"
        }
    }

    svc.inject_forge(Arc::new(FailingForge));
    let result = svc.start();
    assert!(result.is_err());
    assert!(svc.get_error().unwrap().contains("forge"));
}

// --- stop_all with injected services ---

#[tokio::test]
async fn test_stop_all_with_injected_services() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct MockFullService;
    impl LifecycleService for MockFullService {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl ForgeService for MockFullService {
        fn forge_name(&self) -> &str {
            "mock"
        }
    }
    impl MemoryService for MockFullService {}
    impl HeartbeatService for MockFullService {}
    impl DeviceService for MockFullService {}
    impl HealthServer for MockFullService {}
    impl ChannelManager for MockFullService {
        fn enabled_channels(&self) -> Vec<String> {
            vec![]
        }
    }
    impl AgentLoopService for MockFullService {}
    impl CronService for MockFullService {}

    svc.inject_forge(Arc::new(MockFullService));
    svc.inject_memory(Arc::new(MockFullService));
    svc.inject_heartbeat(Arc::new(MockFullService));
    svc.inject_devices(Arc::new(MockFullService));
    svc.inject_health(Arc::new(MockFullService));
    svc.inject_channels(Arc::new(MockFullService));
    svc.inject_agent(Arc::new(MockFullService));
    svc.inject_cron(Arc::new(MockFullService));

    start_resilient(&svc);
    assert!(svc.get_forge().is_some());
    assert!(svc.get_memory().is_some());

    svc.stop().unwrap();
    // After stop, services should be cleared
    assert!(svc.get_forge().is_none());
    assert!(svc.get_memory().is_none());
    assert!(svc.get_channel_manager().is_none());
    assert!(svc.get_agent_loop().is_none());
}

#[tokio::test]
async fn test_stop_all_with_service_stop_errors() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct ErrorOnStop;
    impl LifecycleService for ErrorOnStop {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Err("stop error".to_string())
        }
    }
    impl ChannelManager for ErrorOnStop {
        fn enabled_channels(&self) -> Vec<String> {
            vec![]
        }
    }
    impl AgentLoopService for ErrorOnStop {}
    impl ForgeService for ErrorOnStop {
        fn forge_name(&self) -> &str {
            "error_forge"
        }
    }

    svc.inject_channels(Arc::new(ErrorOnStop));
    svc.inject_agent(Arc::new(ErrorOnStop));

    start_resilient(&svc);
    // stop should succeed even with errors from individual services
    let result = svc.stop();
    assert!(result.is_ok());
}

// --- with_default_config ---

#[test]
fn test_with_default_config() {
    let svc = BotService::with_default_config();
    assert_eq!(svc.get_state(), BotState::NotStarted);
    assert!(svc.get_error().is_none());
}

// --- Double stop ---

#[test]
fn test_double_stop_fails() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    start_resilient(&svc);
    svc.stop().unwrap();

    let result = svc.stop();
    assert!(result.is_err());
}

// --- Start after stop (re-start) ---

#[test]
fn test_start_after_stop() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    start_resilient(&svc);
    svc.stop().unwrap();
    assert_eq!(svc.get_state(), BotState::NotStarted);

    // Should be able to start again
    let result = svc.start();
    assert!(result.is_ok());
    assert_eq!(svc.get_state(), BotState::Running);
}

// --- Start when starting (race condition) ---

#[test]
fn test_start_when_already_starting_blocked() {
    // This tests the "already starting" guard
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    start_resilient(&svc);
    // Second start should fail because already running
    let result = svc.start();
    assert!(result.is_err());
}

// --- Config file with invalid JSON ---

#[test]
fn test_load_config_invalid_json() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    write_config_resilient(&config_path, "not valid json{{{");

    let svc = BotService::new(BotServiceConfig {
        config_path,
        ..BotServiceConfig::default()
    });

    let result = svc.start();
    assert!(result.is_err());
    assert!(svc.get_error().unwrap().contains("parse"));
}

// --- Config file parsing with all sub-fields ---

#[test]
fn test_config_file_with_logging() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    let content = serde_json::json!({
        "models": [
            { "model": "test/1.0", "api_key": "test-key", "base_url": "", "is_default": true }
        ],
        "logging": {
            "llm": { "enabled": true }
        },
        "forge": {
            "enabled": false,
            "trace": { "enabled": true },
            "learning": { "enabled": false }
        },
        "agents": {
            "defaults": { "restrict_to_workspace": false }
        },
        "gateway": { "host": "0.0.0.0", "port": 3000 },
        "heartbeat": { "enabled": false, "interval": 600 }
    });
    write_config_resilient(&config_path, serde_json::to_string(&content).unwrap());

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    start_resilient(&svc);
    assert_eq!(svc.get_state(), BotState::Running);
}

// --- Config file empty JSON ---

#[test]
fn test_config_file_empty_json() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    write_config_resilient(&config_path, "{}");

    let svc = BotService::new(BotServiceConfig {
        config_path,
        ..BotServiceConfig::default()
    });

    let result = svc.start();
    assert!(result.is_ok());
    // Empty JSON → no models → 降级启动，失败记录保留
    assert_eq!(svc.get_state(), BotState::Running);
    assert!(svc.get_error().unwrap().contains("no models"));
}

// ============================================================
// Additional coverage tests for 95%+ target -
// ============================================================

// --- start_services with health server ---

#[tokio::test]
async fn test_start_services_health_server_start() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct MockHealthSvc;
    impl LifecycleService for MockHealthSvc {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl HealthServer for MockHealthSvc {}

    svc.inject_health(Arc::new(MockHealthSvc));
    start_resilient(&svc);
    assert_eq!(svc.get_state(), BotState::Running);

    // Give spawned task time to start
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    svc.stop().unwrap();
}

#[tokio::test]
async fn test_start_services_health_stop_error() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct ErrorHealthStop;
    impl LifecycleService for ErrorHealthStop {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Err("health stop error".to_string())
        }
    }
    impl HealthServer for ErrorHealthStop {}

    svc.inject_health(Arc::new(ErrorHealthStop));
    start_resilient(&svc);
    // stop_all should handle health stop error gracefully
    svc.stop().unwrap();
}

// --- stop_all with forge stop error ---

#[test]
fn test_stop_all_forge_stop_error() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_flags(dir.path(), true, false, false, false, false, true);
    let svc = BotService::new(config);

    struct ErrorForgeStop;
    impl LifecycleService for ErrorForgeStop {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Err("forge stop error".to_string())
        }
    }
    impl ForgeService for ErrorForgeStop {
        fn forge_name(&self) -> &str {
            "error_forge"
        }
    }

    svc.inject_forge(Arc::new(ErrorForgeStop));
    start_resilient(&svc);
    svc.stop().unwrap();
}

// --- stop_all with memory close ---

#[test]
fn test_stop_all_with_memory_service() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_flags(dir.path(), false, true, false, false, false, true);
    let svc = BotService::new(config);

    struct MockMemorySvc;
    impl LifecycleService for MockMemorySvc {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl MemoryService for MockMemorySvc {}

    svc.inject_memory(Arc::new(MockMemorySvc));
    start_resilient(&svc);
    assert!(svc.get_memory().is_some());
    svc.stop().unwrap();
    assert!(svc.get_memory().is_none());
}

// --- save_config_and_restart while running ---

#[tokio::test]
async fn test_save_config_and_restart_while_running() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    let config_content = serde_json::json!({
        "models": [
            { "model": "test/1.0", "api_key": "test-key", "base_url": "", "is_default": true }
        ]
    });
    write_config_resilient(
        &config_path,
        serde_json::to_string(&config_content).unwrap(),
    );

    let svc = Arc::new(BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    }));

    // Set restart callback
    let svc_clone = svc.clone();
    let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let called_clone = called.clone();
    svc.set_restart_callback(Box::new(move || {
        called_clone.store(true, std::sync::atomic::Ordering::SeqCst);
        // Attempt restart but it will fail since we don't have a valid config after save
        let _ = svc_clone.restart();
        Ok(())
    }));

    start_resilient(&svc);
    assert_eq!(svc.get_state(), BotState::Running);

    let new_config = serde_json::json!({
        "models": [
            { "model": "test/2.0", "api_key": "new-key", "base_url": "", "is_default": true }
        ]
    });

    let result = svc.save_config_and_restart(&new_config);
    assert!(result.is_ok());

    // Wait for async restart to complete
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
}

// --- save_config restart without callback ---

#[tokio::test]
async fn test_save_config_restart_no_callback() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    let config_content = serde_json::json!({
        "models": [
            { "model": "test/1.0", "api_key": "test-key", "base_url": "", "is_default": true }
        ]
    });
    write_config_resilient(
        &config_path,
        serde_json::to_string(&config_content).unwrap(),
    );

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    start_resilient(&svc);

    let new_config = serde_json::json!({
        "models": [
            { "model": "test/2.0", "api_key": "new-key", "base_url": "", "is_default": true }
        ]
    });

    // restart=true but no restart callback set - should warn but succeed
    let result = svc.save_config(&new_config, true);
    assert!(result.is_ok());

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
}

// --- start_services with agent loop ---

#[tokio::test]
async fn test_start_services_agent_in_background() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct MockAgentBg;
    impl LifecycleService for MockAgentBg {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl AgentLoopService for MockAgentBg {}

    svc.inject_agent(Arc::new(MockAgentBg));
    start_resilient(&svc);
    assert_eq!(svc.get_state(), BotState::Running);

    // Give agent background task time to start
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    svc.stop().unwrap();
}

// --- stop_all with heartbeat stop error ---

#[test]
fn test_stop_all_heartbeat_stop_error() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct ErrorHeartbeatStop;
    impl LifecycleService for ErrorHeartbeatStop {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Err("heartbeat stop error".to_string())
        }
    }
    impl HeartbeatService for ErrorHeartbeatStop {}

    svc.inject_heartbeat(Arc::new(ErrorHeartbeatStop));
    start_resilient(&svc);
    svc.stop().unwrap();
}

// --- stop_all with cron stop error ---

#[test]
fn test_stop_all_cron_stop_error() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct ErrorCronStop;
    impl LifecycleService for ErrorCronStop {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Err("cron stop error".to_string())
        }
    }
    impl CronService for ErrorCronStop {}

    svc.inject_cron(Arc::new(ErrorCronStop));
    start_resilient(&svc);
    svc.stop().unwrap();
}

// --- stop_all with device stop error ---

#[test]
fn test_stop_all_devices_stop_error() {
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct ErrorDeviceStop;
    impl LifecycleService for ErrorDeviceStop {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Err("device stop error".to_string())
        }
    }
    impl DeviceService for ErrorDeviceStop {}

    svc.inject_devices(Arc::new(ErrorDeviceStop));
    start_resilient(&svc);
    svc.stop().unwrap();
}

// --- load_config with read error ---

#[test]
fn test_load_config_unreadable_file() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    // Create a directory instead of a file to cause read error
    std::fs::create_dir_all(&config_path).unwrap();

    let svc = BotService::new(BotServiceConfig {
        config_path,
        ..BotServiceConfig::default()
    });

    let result = svc.start();
    assert!(result.is_err());
}

// --- save_config rejects non-object ---

#[test]
fn test_save_config_rejects_array() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    write_config_resilient(&config_path, "{}");

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    let result = svc.save_config(&serde_json::json!([1, 2, 3]), false);
    assert!(result.is_err());
}

#[test]
fn test_save_config_rejects_null() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    write_config_resilient(&config_path, "{}");

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    let result = svc.save_config(&serde_json::Value::Null, false);
    assert!(result.is_err());
}

#[test]
fn test_save_config_rejects_number() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    write_config_resilient(&config_path, "{}");

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    let result = svc.save_config(&serde_json::json!(42), false);
    assert!(result.is_err());
}

// --- save_config invalid structure ---

#[test]
fn test_save_config_rejects_bad_structure() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    write_config_resilient(&config_path, "{}");

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    // Valid JSON object but with wrong field types
    let result = svc.save_config(
        &serde_json::json!({
            "models": "not an array"
        }),
        false,
    );
    assert!(result.is_err());
}

// --- start when in Error state ---

#[test]
fn test_start_after_error_state() {
    let svc = BotService::new(make_config());
    // First start fails because config file doesn't exist
    let result = svc.start();
    assert!(result.is_err());
    assert_eq!(svc.get_state(), BotState::Error);

    // Can start again from Error state (but will fail again)
    let result = svc.start();
    assert!(result.is_err());
}

// --- validate_config not loaded ---

#[test]
fn test_validate_config_not_loaded() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    // Write an empty file so load_config passes but config_loaded is set
    write_config_resilient(&config_path, "{}");

    let svc = BotService::new(BotServiceConfig {
        config_path,
        ..BotServiceConfig::default()
    });

    // Config loaded but models empty → 降级启动。
    let result = svc.start();
    assert!(result.is_ok());
    assert_eq!(svc.get_state(), BotState::Running);
    assert!(svc.get_error().unwrap().contains("no models"));
}

// ============================================================
// 覆盖缺口补测（llvm-cov 指定行）
//
// 覆盖对象与手段：
// - 1248-1363（init_components 各 info! 的 Component::X.label() 参数）：
//   tracing 宏的格式参数是惰性求值——没有全局 subscriber 时 enabled 检查
//   不过，这些行永远不执行。装一个 enabled()=true 的最小空 subscriber，
//   再用全开关 config 跑一次 start()，让每个分支的 label() 都求值。
// - 849/852（heartbeat handler 的 response.len() 参数）：同上，注入
//   返回非空响应的 agent 后调用 handler。
// - 968（register_log_hook 的 log_hooks.len() 参数）：同上。
// - 358/370/374/456/460/466（serde default 函数）：用「键存在但子字段
//   缺失」的 config 文件触发字段级 default，用「cron 键缺失」触发
//   结构体级 default_cron_timeout。
// - 1038：config_path 为空串 → parent() 为 None。
// - 1052-1054：rename 失败（目标是已存在目录）→ 清理 temp + 返错。
// - 1075：save_config(restart=true) 的后台 restart 回调返回 Err。
// - 1181：直接调用私有 validate_config()，config 未加载。
// - 1422/1437：注入 start() 失败的 health/agent，覆盖后台 spawn 里的
//   error! 分支（#[tokio::test] 提供 runtime）。
//
// 结构性不可达（不试图覆盖，仅记录证据）：
// - 650-654（start() init_components 失败 arm）：init_components
//   唯一的 Err 是 config_file 为 None（bot_service.rs:1231），而走到
//   前提是 load_config 成功（会把 config_file 置 Some；
//   校验失败自 起降级不拦，但其两个「未加载/
//   未解析」臂在 成功后本就不可达，models 臂不依赖 config_file
//   存在性）→ 650-654 只有在 load_config 成功但 config_file 又是 None 的
//   矛盾状态下才可达。
// ============================================================

// --- 最小 tracing Subscriber（见上方说明） ---

struct CoverageSubscriber;

impl tracing::Subscriber for CoverageSubscriber {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, _event: &tracing::Event<'_>) {}
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

static SUBSCRIBER_ONCE: std::sync::Once = std::sync::Once::new();

fn init_test_subscriber() {
    SUBSCRIBER_ONCE.call_once(|| {
        let _ = tracing::subscriber::set_global_default(CoverageSubscriber);
    });
}

// --- trait 默认实现 ---

#[test]
fn test_lifecycle_default_is_running() {
    // 覆盖 152-154：LifecycleService::is_running 默认 false
    let svc = MockLifecycle;
    assert!(!svc.is_running());
}

#[test]
fn test_agent_loop_default_cancel_methods() {
    // 覆盖 205-207 + 210-212：cancel_session/cancel_all_sessions 默认实现
    let agent = MockAgentDefault;
    assert!(!agent.cancel_session("session-key"));
    assert_eq!(agent.cancel_all_sessions(), 0);
}

// --- serde default 函数 ---

#[test]
fn test_config_file_serde_defaults_subfields() {
    // 覆盖 358（default_heartbeat_interval）、370（default_host）、
    // 374（default_port）、456（default_cron_timeout_minutes）、
    // 466（default_true）：键存在但子字段缺失 → 字段级 default 生效。
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    write_config_resilient(
        &config_path,
        serde_json::to_string(&serde_json::json!({
            "models": [
                { "model": "test/1.0", "api_key": "k", "base_url": "", "is_default": true }
            ],
            "heartbeat": {},
            "gateway": {},
            "tools": { "cron": {} }
        }))
        .unwrap(),
    );

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });
    // 反序列化成功（default 未报错）+ 校验通过 + 无注入启动
    start_resilient(&svc);
    assert_eq!(svc.get_state(), BotState::Running);
    svc.stop().unwrap();
}

#[test]
fn test_config_file_serde_default_cron_struct() {
    // 覆盖 460（default_cron_timeout）：tools 存在但 cron 缺失 →
    // 结构体级 default 函数生效。
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("config.json");
    write_config_resilient(
        &config_path,
        serde_json::to_string(&serde_json::json!({
            "models": [
                { "model": "test/1.0", "api_key": "k", "base_url": "", "is_default": true }
            ],
            "tools": {}
        }))
        .unwrap(),
    );

    let svc = BotService::new(BotServiceConfig {
        config_path,
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });
    start_resilient(&svc);
    assert_eq!(svc.get_state(), BotState::Running);
    svc.stop().unwrap();
}

// --- subscriber 驱动的惰性参数覆盖（一次性覆盖 1248-1363/849/852/968） ---

#[test]
fn test_init_components_all_labels_with_subscriber() {
    init_test_subscriber();

    // 全开关：Bus/Agent/Channels/Cron/Health/Skills/Observer 无条件 +
    // Heartbeat/Devices（file）+ Security/Workflow/Forge/Cluster/Memory
    // （flags）→ init_components 的所有 info! label() 参数全部求值。
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_flags(dir.path(), true, true, true, true, true, true);
    let svc = BotService::new(config);
    start_resilient(&svc);
    assert_eq!(svc.get_state(), BotState::Running);

    let enabled = svc.enabled_components();
    assert!(enabled.is_enabled(Component::Forge));
    assert!(enabled.is_enabled(Component::Cluster));
    assert!(enabled.is_enabled(Component::Memory));
    assert!(enabled.is_enabled(Component::Workflow));
    assert!(enabled.is_enabled(Component::Devices));
    assert!(enabled.is_enabled(Component::Heartbeat));

    // 847-852：注入返回非空心跳响应的 agent（在 start 之后注入，避免
    // start_services 里 tokio::spawn 需要异步上下文）→ handler 内
    // info!(response_len = response.len()) 求值。
    struct AgentNonEmptyHeartbeat;
    impl LifecycleService for AgentNonEmptyHeartbeat {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
    }
    impl AgentLoopService for AgentNonEmptyHeartbeat {
        fn process_heartbeat(&self) -> Result<String, String> {
            Ok("alive and well".to_string())
        }
    }
    svc.inject_agent(Arc::new(AgentNonEmptyHeartbeat));
    let handler = svc.create_heartbeat_handler();
    handler(); // 不应 panic；response 非空 → info! 参数求值

    // 966-969：register_log_hook 的 len() 参数求值
    struct NullHook;
    impl crate::log_hook::LogHook for NullHook {
        fn on_log(&self, _event: crate::log_hook::LogEvent) {}
    }
    svc.register_log_hook(Arc::new(NullHook));
    assert_eq!(svc.log_hooks().len(), 1);

    svc.stop().unwrap();
}

// --- save_config 缺口 ---

#[test]
fn test_save_config_empty_config_path_no_parent() {
    // 覆盖 1038：config_path 为空串 → parent() None → 跳过 mkdir；
    // 随后写 ""（with_extension 对空路径是 no-op）失败 → Err。
    let svc = BotService::new(BotServiceConfig {
        config_path: PathBuf::from(""),
        ..BotServiceConfig::default()
    });

    let json = serde_json::json!({
        "models": [
            { "model": "test/1.0", "api_key": "k", "base_url": "", "is_default": true }
        ]
    });
    let result = svc.save_config(&json, false);
    assert!(result.is_err());
}

#[test]
fn test_save_config_rename_failure_cleanup() {
    // 覆盖 1052-1054：config_path 是已存在的目录 → temp 文件
    // （cfgdir.json.tmp）写成功，但 rename(文件 → 已存在目录) 失败 →
    // 清理 temp 文件并返回 Io 错误。
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("cfgdir");
    std::fs::create_dir_all(&config_path).unwrap();

    let svc = BotService::new(BotServiceConfig {
        config_path: config_path.clone(),
        workspace: dir.path().to_path_buf(),
        ..BotServiceConfig::default()
    });

    let json = serde_json::json!({
        "models": [
            { "model": "test/1.0", "api_key": "k", "base_url": "", "is_default": true }
        ]
    });
    let result = svc.save_config(&json, false);
    assert!(result.is_err());
    // temp 文件应已被清理
    let temp = config_path.with_extension("json.tmp");
    assert!(!temp.exists(), "temp file should be cleaned up");
}

#[tokio::test]
async fn test_save_config_restart_callback_error() {
    // 覆盖 1075：save_config(restart=true) 在 100ms 延迟后的后台任务里
    // 调用 restart 回调，回调返回 Err → error! 分支。
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);
    start_resilient(&svc);
    assert_eq!(svc.get_state(), BotState::Running);

    svc.set_restart_callback(Box::new(|| {
        Err(nemesis_types::error::NemesisError::Other(
            "restart boom".to_string(),
        ))
    }));

    let json = serde_json::json!({
        "models": [
            { "model": "test/1.0", "api_key": "k", "base_url": "", "is_default": true }
        ],
        "workspace": dir.path().to_string_lossy(),
    });
    svc.save_config(&json, true).unwrap();

    // 等 100ms 延迟的后台 restart 任务跑完（current_thread runtime 下
    // sleep 会让出给 spawn 的任务）
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    svc.stop().unwrap();
}

// --- validate_config 直接调用 ---

#[test]
fn test_validate_config_direct_call_not_loaded() {
    // 覆盖 1181：直接调用私有 validate_config()（未经 start()/load_config）
    // → config_loaded=false → "config not loaded"。
    let svc = BotService::new(make_config());
    let err = svc.validate_config().unwrap_err();
    assert!(err.contains("config not loaded"));
}

// --- start_services 后台 spawn 的 error! 分支 ---

#[tokio::test]
async fn test_start_with_failing_health_service() {
    // 覆盖 1422：注入 start() 失败的 health 服务 → 后台 spawn 任务里
    // error!("[BotService] Health server error:...")。失败不阻断启动。
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct FailingHealth;
    impl LifecycleService for FailingHealth {
        fn start(&self) -> Result<(), String> {
            Err("health boom".to_string())
        }
    }
    impl HealthServer for FailingHealth {}
    svc.inject_health(Arc::new(FailingHealth));

    start_resilient(&svc);
    // 让 spawn 的 health 任务有机会执行
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(svc.get_state(), BotState::Running);
    svc.stop().unwrap();
}

#[tokio::test]
async fn test_start_with_failing_agent_service() {
    // 覆盖 1437：注入 start() 失败的 agent loop → 后台 spawn 任务里
    // error!("[BotService] Agent loop error:...")。失败不阻断启动。
    let dir = tempfile::tempdir().unwrap();
    let config = make_config_with_file(dir.path());
    let svc = BotService::new(config);

    struct FailingAgent;
    impl LifecycleService for FailingAgent {
        fn start(&self) -> Result<(), String> {
            Err("agent boom".to_string())
        }
    }
    impl AgentLoopService for FailingAgent {}
    svc.inject_agent(Arc::new(FailingAgent));

    start_resilient(&svc);
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(svc.get_state(), BotState::Running);
    svc.stop().unwrap();
}
