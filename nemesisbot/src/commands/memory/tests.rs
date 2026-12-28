//! memory 命令单测（重写：原文件在 cmd_* 签名重构后成为孤儿 +
//! 陈旧——调用已不存在的 `common::Paths::from_home` 与 2 参 cmd_status/
//! cmd_disable，编译不过，BUG -1。现按现行 1 参签名重写并补
//! cmd_enable 插件缺失错误路径 + run() 分发）。

// 刻意设计：本文件测试用进程级串行锁（GLOBAL_STATE_LOCK 等 env/资源互斥锁）
// 保护环境操作，guard 必须跨 async 测试体的 await 持有；#[tokio::test] 每个
// 测试独立 current_thread runtime，持锁方在自己线程上恢复运行，不会死锁。
// 测试域统一豁免（逐处 allow ~200 个不现实）。
#![allow(clippy::await_holding_lock)]

use super::*;
use tempfile::TempDir;

fn setup_home(config: &serde_json::Value) -> (TempDir, std::path::PathBuf) {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    std::fs::create_dir_all(&home).unwrap();
    let cfg_path = home.join("config.json");
    std::fs::write(&cfg_path, serde_json::to_string_pretty(config).unwrap()).unwrap();
    (tmp, home)
}

/// config.enhanced_memory.json 的目录（现行布局：{home}/workspace/config）。
fn em_config_dir(home: &Path) -> std::path::PathBuf {
    common::enhanced_memory_config_path(home)
        .parent()
        .unwrap()
        .to_path_buf()
}

/// 旧 Paths::from_home 测试的等价断言（common 路径函数布局钉死）。
#[test]
fn test_common_memory_paths_layout() {
    let (_tmp, home) = setup_home(&serde_json::json!({}));
    let em = common::enhanced_memory_config_path(&home);
    assert!(
        em.ends_with("workspace\\config\\config.enhanced_memory.json")
            || em.ends_with("workspace/config/config.enhanced_memory.json")
    );
    assert!(em.starts_with(&home));
    let dir = em_config_dir(&home);
    assert!(dir.ends_with("config"));
}

// ===========================================================================
// read_main_switch / set_main_switch / has_onnx_files（纯函数，原样保留）
// ===========================================================================

#[test]
fn test_read_main_switch_no_config() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    let cfg_path = home.join("config.json");
    assert!(!cfg_path.exists());
    assert!(!read_main_switch(&cfg_path));
}

#[test]
fn test_read_main_switch_enabled() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string(&serde_json::json!({"memory": {"enabled": true}})).unwrap(),
    )
    .unwrap();
    assert!(read_main_switch(&cfg_path));
}

#[test]
fn test_read_main_switch_disabled() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string(&serde_json::json!({"memory": {"enabled": false}})).unwrap(),
    )
    .unwrap();
    assert!(!read_main_switch(&cfg_path));
}

#[test]
fn test_read_main_switch_missing_field() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string(&serde_json::json!({ "agents": {} })).unwrap(),
    )
    .unwrap();
    assert!(!read_main_switch(&cfg_path));
}

#[test]
fn test_read_main_switch_memory_object_without_enabled() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string(&serde_json::json!({ "memory": { "some_other_key": "value" } }))
            .unwrap(),
    )
    .unwrap();
    assert!(!read_main_switch(&cfg_path));
}

#[test]
fn test_read_main_switch_invalid_json() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(&cfg_path, "not valid json{{{").unwrap();
    assert!(!read_main_switch(&cfg_path));
}

#[test]
fn test_set_main_switch_enable() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string(&serde_json::json!({ "agents": {} })).unwrap(),
    )
    .unwrap();

    set_main_switch(&cfg_path, true).unwrap();

    let updated: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(updated["memory"]["enabled"], true);
    assert!(updated.get("agents").is_some());
}

#[test]
fn test_set_main_switch_disable() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string(&serde_json::json!({ "memory": { "enabled": true } })).unwrap(),
    )
    .unwrap();

    set_main_switch(&cfg_path, false).unwrap();

    let updated: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(updated["memory"]["enabled"], false);
}

#[test]
fn test_set_main_switch_creates_memory_object() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string(&serde_json::json!({})).unwrap(),
    )
    .unwrap();

    set_main_switch(&cfg_path, true).unwrap();

    let updated: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(updated["memory"]["enabled"], true);
}

#[test]
fn test_set_main_switch_preserves_existing_memory_fields() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string(
            &serde_json::json!({"memory": {"enabled": false, "some_setting": "preserve_me"}}),
        )
        .unwrap(),
    )
    .unwrap();

    set_main_switch(&cfg_path, true).unwrap();

    let updated: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(updated["memory"]["enabled"], true);
    assert_eq!(updated["memory"]["some_setting"], "preserve_me");
}

// BUG-20261228-089 探针：memory 段非对象时 set_main_switch 此前静默跳过
// insert、原样写回并返回 Ok——`nemesisbot memory enable|disable` 假成功
// （打印已开/已关而磁盘未变）。null 升格写入；标量/顶层非对象 loud 拒且
// 文件不动。

#[test]
fn test_set_main_switch_null_memory_section_upgrades() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(&cfg_path, r#"{"agents": {"max_turns": 3}, "memory": null}"#).unwrap();
    for enabled in [true, false] {
        set_main_switch(&cfg_path, enabled)
            .unwrap_or_else(|e| panic!("null 段被拒（enabled={enabled}）: {e:#}"));
        let updated: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(updated["memory"]["enabled"], enabled, "null 段必须升格落键");
        assert_eq!(updated["agents"]["max_turns"], 3, "顶层 sibling 保留");
        assert_eq!(read_main_switch(&cfg_path), enabled, "读侧与写侧一致");
    }
}

#[test]
fn test_set_main_switch_null_top_level_upgrades() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(&cfg_path, "null").unwrap();
    set_main_switch(&cfg_path, true).unwrap();
    let updated: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(
        updated,
        serde_json::json!({ "memory": { "enabled": true } })
    );
    assert!(read_main_switch(&cfg_path));
}

#[test]
fn test_set_main_switch_scalar_memory_section_loud_rejects() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let original = r#"{"agents": {"max_turns": 3}, "memory": false}"#;
    std::fs::write(&cfg_path, original).unwrap();
    for enabled in [true, false] {
        let err = set_main_switch(&cfg_path, enabled).expect_err("标量段必须 Err 而非静默假成功");
        assert!(
            format!("{err:#}").contains("memory 段"),
            "自述拒绝原因（enabled={enabled}）: {err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            original,
            "拒绝不改写"
        );
        assert!(!read_main_switch(&cfg_path));
    }
}

#[test]
fn test_set_main_switch_non_object_top_level_loud_rejects() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    let original = r#"[1, 2, 3]"#;
    std::fs::write(&cfg_path, original).unwrap();
    let err = set_main_switch(&cfg_path, true).expect_err("顶层非对象必须 Err 而非静默假成功");
    assert!(format!("{err:#}").contains("顶层"), "自述拒绝原因: {err:#}");
    assert_eq!(
        std::fs::read_to_string(&cfg_path).unwrap(),
        original,
        "拒绝不改写"
    );
}

/// 真实生产者链：typed load+save 对缺段工作区落盘即 `"memory": null`
/// （Dashboard 切默认模型等任意 typed save），此后 `memory enable` 不得假成功。
#[test]
fn test_set_main_switch_after_typed_save_of_config_lacking_memory_section() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(
        &cfg_path,
        r#"{"agents": {"defaults": {"max_tool_iterations": 77}}}"#,
    )
    .unwrap();
    let mut cfg = nemesis_config::load_config(&cfg_path).unwrap();
    assert!(cfg.memory.is_none(), "前置：存量工作区无 memory 段");
    nemesis_config::save_config(&cfg_path, &mut cfg).unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert!(
        raw.get("memory").is_some_and(|m| m.is_null()),
        "前置：typed save 对缺段配置写出 memory:null（实际: {}）",
        raw["memory"]
    );
    assert_eq!(
        raw["agents"]["defaults"]["max_tool_iterations"], 77,
        "前置：typed 字段兄弟键经 typed save 在位"
    );

    set_main_switch(&cfg_path, true).unwrap_or_else(|e| panic!("程序自写配置后主开关失效: {e:#}"));
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(raw["memory"]["enabled"], true);
    assert_eq!(
        raw["agents"]["defaults"]["max_tool_iterations"], 77,
        "顶层 sibling 保留"
    );
    assert!(read_main_switch(&cfg_path), "读侧与写侧一致");
}

#[test]
fn test_set_main_switch_no_config_file() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("nonexistent").join("config.json");
    let result = set_main_switch(&cfg_path, true);
    assert!(result.is_err());
}

#[test]
fn test_set_main_switch_toggle_multiple_times() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string(&serde_json::json!({ "memory": { "enabled": false } })).unwrap(),
    )
    .unwrap();

    set_main_switch(&cfg_path, true).unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v["memory"]["enabled"], true);

    set_main_switch(&cfg_path, false).unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v["memory"]["enabled"], false);

    set_main_switch(&cfg_path, true).unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v["memory"]["enabled"], true);
}

#[test]
fn test_has_onnx_files_with_file() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("models");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("model.onnx"), "dummy").unwrap();
    assert!(has_onnx_files(&dir));
}

#[test]
fn test_has_onnx_files_nested() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("models");
    let nested = dir.join("subdir");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("model.onnx"), "dummy").unwrap();
    assert!(has_onnx_files(&dir));
}

#[test]
fn test_has_onnx_files_empty_dir() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("models");
    std::fs::create_dir_all(&dir).unwrap();
    assert!(!has_onnx_files(&dir));
}

#[test]
fn test_has_onnx_files_wrong_extension() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("models");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("model.bin"), "dummy").unwrap();
    assert!(!has_onnx_files(&dir));
}

#[test]
fn test_has_onnx_files_nonexistent_dir() {
    assert!(!has_onnx_files(std::path::Path::new("/nonexistent/path")));
}

#[test]
fn test_detect_plugin_path_returns_option() {
    // 测试 exe 旁无 plugins/ 目录 → None（确定性）；只验证不 panic。
    let _ = detect_plugin_path();
}

// ===========================================================================
// cmd_status（1 参签名）
// ===========================================================================

#[test]
fn test_cmd_status_no_config() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    cmd_status(&home).expect("无 config.json → Ok（打印 DISABLED）");
}

#[test]
fn test_cmd_status_enabled_and_sub_enabled() {
    let (_tmp, home) = setup_home(&serde_json::json!({"memory": {"enabled": true}}));
    let dir = em_config_dir(&home);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        common::enhanced_memory_config_path(&home),
        serde_json::to_string(&serde_json::json!({ "enabled": true })).unwrap(),
    )
    .unwrap();
    cmd_status(&home).expect("status ok");
    assert!(read_main_switch(&home.join("config.json")));
}

#[test]
fn test_cmd_status_main_on_sub_off_prints_degraded() {
    let (_tmp, home) = setup_home(&serde_json::json!({"memory": {"enabled": true}}));
    let dir = em_config_dir(&home);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        common::enhanced_memory_config_path(&home),
        serde_json::to_string(&serde_json::json!({ "enabled": false })).unwrap(),
    )
    .unwrap();
    cmd_status(&home).expect("main on / sub off → DEGRADED 分支");
}

#[test]
fn test_cmd_status_main_off_prints_disabled() {
    let (_tmp, home) = setup_home(&serde_json::json!({"memory": {"enabled": false}}));
    cmd_status(&home).expect("main off → DISABLED 分支");
}

#[test]
fn test_status_with_corrupt_enhanced_memory_config() {
    let (_tmp, home) = setup_home(&serde_json::json!({"memory": {"enabled": true}}));
    let dir = em_config_dir(&home);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        common::enhanced_memory_config_path(&home),
        "not valid json{{{",
    )
    .unwrap();
    cmd_status(&home).expect("PARSE ERROR 分支不 panic");
}

#[test]
fn test_status_with_read_error_enhanced_memory_config() {
    // 路径存在但是目录 → read_to_string Err → READ ERROR 分支。
    let (_tmp, home) = setup_home(&serde_json::json!({"memory": {"enabled": true}}));
    std::fs::create_dir_all(common::enhanced_memory_config_path(&home)).unwrap();
    cmd_status(&home).expect("READ ERROR 分支不 panic");
}

// ===========================================================================
// cmd_disable（1 参签名）
// ===========================================================================

#[test]
fn test_cmd_disable_turns_off_both_switches() {
    let (_tmp, home) = setup_home(&serde_json::json!({"memory": {"enabled": true}}));
    let dir = em_config_dir(&home);
    std::fs::create_dir_all(&dir).unwrap();
    let em_path = common::enhanced_memory_config_path(&home);
    std::fs::write(
        &em_path,
        serde_json::to_string(&serde_json::json!({ "enabled": true })).unwrap(),
    )
    .unwrap();

    cmd_disable(&home).expect("disable ok");

    let cfg_data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap()).unwrap();
    assert_eq!(cfg_data["memory"]["enabled"], false);
    let em_data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&em_path).unwrap()).unwrap();
    assert_eq!(em_data["enabled"], false);
}

#[test]
fn test_cmd_disable_no_config_errors() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    assert!(cmd_disable(&home).is_err(), "缺 config.json → bail");
}

#[test]
fn test_cmd_disable_no_enhanced_memory_config_creates_it_off() {
    let (_tmp, home) = setup_home(&serde_json::json!({"memory": {"enabled": true}}));
    cmd_disable(&home).expect("disable ok（em 配置缺省 → 写 enabled=false）");
    let em_path = common::enhanced_memory_config_path(&home);
    assert!(em_path.exists(), "load+save 会落盘 em 配置");
    let em_data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&em_path).unwrap()).unwrap();
    assert_eq!(em_data["enabled"], false);
    let cfg_data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap()).unwrap();
    assert_eq!(cfg_data["memory"]["enabled"], false);
}

// ===========================================================================
// cmd_enable —— 测试环境 {exe_dir}/plugins/ 必无 plugin_onnx（确定性）→
// Step 1 bail。插件就绪路径（Step 2-4）结构性豁免（需真实 dll+模型）。
// ===========================================================================

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_cmd_enable_bails_without_plugin_and_writes_no_config() {
    // 必须持锁：r7_enable_success_chain 的哑 DLL 测试也持 GLOBAL_STATE_LOCK
    // 串行化（模块头注释的契约）——否则并行调度撞进哑 DLL 存活窗口，本测试
    // 的「插件必不在场」前提被击穿 → cmd_enable 返回 Ok → expect_err 假红
    // （本地全量实测一次，solo 恒绿）。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (_tmp, home) = setup_home(&serde_json::json!({"memory": {"enabled": false}}));
    let err = cmd_enable(&home).await.expect_err("无插件 → bail");
    assert!(err.to_string().contains("Plugin"), "got: {err:#}");
    // bail 在任何开关写入之前：config.json 不变、em 配置不落盘。
    let cfg_data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap()).unwrap();
    assert_eq!(
        cfg_data["memory"]["enabled"], false,
        "主开关不得被提前置 true"
    );
    assert!(
        !common::enhanced_memory_config_path(&home).exists(),
        "em 配置不得落盘"
    );
    // 但 config 目录已建（bail 前 create_dir_all 是可接受的副作用）。
    assert!(em_config_dir(&home).exists());
}

// ===========================================================================
// run() 分发（env home 隔离 + 进程锁）
// ===========================================================================

#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
async fn with_locked_env_home<F, Fut>(f: F)
where
    F: FnOnce(std::path::PathBuf) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    unsafe {
        std::env::set_var("NEMESISBOT_HOME", tmp.path());
    }
    f(tmp.path().to_path_buf()).await;
    unsafe {
        std::env::remove_var("NEMESISBOT_HOME");
    }
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn run_status_and_disable_dispatch_via_env_home() {
    with_locked_env_home(|tmp| async move {
        let home = tmp.join(".nemesisbot");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.json"),
            serde_json::to_string(&serde_json::json!({"memory": {"enabled": true}})).unwrap(),
        )
        .unwrap();

        run(MemoryAction::Status, false).await.expect("status ok");
        run(MemoryAction::Disable, false).await.expect("disable ok");
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(cfg["memory"]["enabled"], false, "run Disable 经分发生效");
    })
    .await;
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn run_enable_without_plugin_errors_via_env_home() {
    with_locked_env_home(|tmp| async move {
        let home = tmp.join(".nemesisbot");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.json"),
            serde_json::to_string(&serde_json::json!({})).unwrap(),
        )
        .unwrap();

        let err = run(MemoryAction::Enable, false)
            .await
            .expect_err("插件缺失 → run Enable Err");
        assert!(err.to_string().contains("Plugin"), "got: {err:#}");
    })
    .await;
}

// ===========================================================================
// （coverage-95 goal）：cmd_enable 成功链（原标注
// 「结构性豁免：需真实 dll+模型」）——用 bootstrap 先例的哑 DLL +
// 种子模型文件解锁。detect_plugin_path 探测 {exe_dir}/plugins/（测试二
// 进程级全局），所以哑 DLL 的写/删必须整体持 GLOBAL_STATE_LOCK。
// cmd_* 无单例参与，home 隔离走 NEMESISBOT_HOME（父目录）env 即可。
// ===========================================================================
// 整 mod Windows 形态（5/5 测试 + 专属 helper 全走 Windows CLI 进程边界）。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
mod r7_enable_success_chain {
    use super::*;
    use std::path::PathBuf;

    fn config_dir_of(home: &std::path::Path) -> PathBuf {
        common::enhanced_memory_config_path(home)
            .parent()
            .unwrap()
            .to_path_buf()
    }

    /// 哑 DLL 守卫：Drop 必删文件并尽力清空 plugins 目录（panic unwind 也执行）。
    struct DummyPluginGuard {
        path: PathBuf,
    }

    impl DummyPluginGuard {
        fn install() -> Self {
            let exe = std::env::current_exe().unwrap();
            let plugins_dir = exe.parent().unwrap().join("plugins");
            std::fs::create_dir_all(&plugins_dir).unwrap();
            let p = plugins_dir.join(nemesis_utils::plugin_library_filename("plugin_onnx"));
            std::fs::write(&p, b"r7 dummy plugin (not a real library)").unwrap();
            Self { path: p }
        }
    }

    impl Drop for DummyPluginGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    /// 最小 embedding 配置：active=medium、name=r7-probe、dim 384。
    /// ModelConfig 字段全 #[serde(default)]，钉 name/dimension 即可解析。
    fn seed_embedding_config(home: &std::path::Path) {
        let cfg = serde_json::json!({
            "enabled": false,
            "active": "medium",
            "models": {"medium": {"name": "r7-probe", "dimension": 384}}
        });
        let dir = config_dir_of(home);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.enhanced_memory.json"),
            serde_json::to_string_pretty(&cfg).unwrap(),
        )
        .unwrap();
    }

    /// embedding_data_dir(config_dir) = {home}/workspace/tools/memory/data/embedding，
    /// 模型目录名取 active tier 的 name → r7-probe/model.onnx（嵌套层触发
    /// has_onnx_files 的递归臂）。
    fn seed_model_files(home: &std::path::Path) {
        let dir =
            nemesis_memory::vector::embedding_config::embedding_data_dir(&config_dir_of(home))
                .join("r7-probe");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("model.onnx"), b"r7 dummy onnx").unwrap();
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_enable_full_success_chain_flips_both_switches() {
        // 锁与守卫同生命周期：DLL 写入期间其它内存测试不得并发探测 exe 目录。
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _dll = DummyPluginGuard::install();
        let tmp = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("NEMESISBOT_HOME", tmp.path());
        }
        let home = tmp.path().join(".nemesisbot");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.json"),
            serde_json::to_string_pretty(
                &serde_json::json!({"version": "1.0.0", "memory": {"enabled": false}}),
            )
            .unwrap(),
        )
        .unwrap();
        seed_embedding_config(&home);
        seed_model_files(&home);

        let r = run(MemoryAction::Enable, false).await;

        unsafe {
            std::env::remove_var("NEMESISBOT_HOME");
        }
        r.expect("enable 全链路 ok");
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap())
                .unwrap();
        assert_eq!(cfg["memory"]["enabled"], true, "主开关翻 true");
        let em_path = common::enhanced_memory_config_path(&home);
        let em: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&em_path).unwrap()).unwrap();
        assert_eq!(em["enabled"], true, "子开关翻 true");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_status_overall_ready_branch_with_all_ingredients() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _dll = DummyPluginGuard::install();
        let tmp = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("NEMESISBOT_HOME", tmp.path());
        }
        let home = tmp.path().join(".nemesisbot");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.json"),
            serde_json::to_string(&serde_json::json!({"memory": {"enabled": true}})).unwrap(),
        )
        .unwrap();
        seed_embedding_config(&home);
        seed_model_files(&home);
        // 子开关开 → status READY 臂 + Plugin DLL [OK] 打印臂。
        let em_path = common::enhanced_memory_config_path(&home);
        let mut em =
            serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&em_path).unwrap())
                .unwrap();
        if let Some(obj) = em.as_object_mut() {
            obj.insert("enabled".to_string(), serde_json::Value::Bool(true));
        }
        std::fs::write(&em_path, serde_json::to_string_pretty(&em).unwrap()).unwrap();

        let r = run(MemoryAction::Status, false).await;

        unsafe {
            std::env::remove_var("NEMESISBOT_HOME");
        }
        r.expect("status with full stack ok");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_enable_plugin_ok_but_model_missing_maps_install_hint() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _dll = DummyPluginGuard::install();
        let tmp = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("NEMESISBOT_HOME", tmp.path());
        }
        let home = tmp.path().join(".nemesisbot");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.json"),
            serde_json::to_string(&serde_json::json!({})).unwrap(),
        )
        .unwrap();
        seed_embedding_config(&home);
        // 不种模型文件 → resolve_model_files Err → 映射「请先运行 memory install」。

        let r = run(MemoryAction::Enable, false).await;

        unsafe {
            std::env::remove_var("NEMESISBOT_HOME");
        }
        let err = r.expect_err("模型缺失 → Err");
        let msg = format!("{err:#}");
        assert!(msg.contains("memory install"), "应映射安装提示，got: {msg}");
    }

    /// （coverage-95 goal）：workspace 是普通文件 → config 目录创建必然
    /// 失败，with_context 的错误臂（错误发生在 DLL 探测之前，无需哑 DLL）。
    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn run_enable_blocked_when_workspace_is_regular_file() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("NEMESISBOT_HOME", tmp.path());
        }
        let home = tmp.path().join(".nemesisbot");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("workspace"), b"not a directory").unwrap();

        let r = run(MemoryAction::Enable, false).await;

        unsafe {
            std::env::remove_var("NEMESISBOT_HOME");
        }
        let err = r.expect_err("create_dir_all 被普通文件阻断 → Err");
        assert!(
            err.to_string().contains("creating config dir"),
            "必须携带 context 错误信息, got: {err}"
        );
    }

    /// （coverage-95 goal）：has_onnx_files 的 false 臂——空目录 / 无
    /// onnx 扩展名文件 / 目录本身不存在都返回 false（true 臂由上面成功链
    /// 的嵌套递归覆盖）。
    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[test]
    fn has_onnx_files_false_arms_on_empty_missing_and_non_onnx() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();

        // 目录不存在 → read_dir Err → false。
        assert!(!has_onnx_files(&tmp.path().join("missing")));

        // 空目录 → false。
        let empty = tmp.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(!has_onnx_files(&empty));

        // 只有非 onnx 文件 → false。
        let plain = tmp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(plain.join("weights.bin"), b"x").unwrap();
        assert!(!has_onnx_files(&plain));
    }
}

// BUG-20261218-007：现状损坏时诚实报错，不以 default 覆写（写失败不谎报成功）。
#[test]
fn test_cmd_disable_refuses_when_current_config_unreadable() {
    let (_tmp, home) = setup_home(&serde_json::json!({"memory": {"enabled": true}}));
    let em_path = common::enhanced_memory_config_path(&home);
    std::fs::create_dir_all(em_path.parent().unwrap()).unwrap();
    std::fs::write(&em_path, "{corrupt").unwrap();
    let err = cmd_disable(&home).unwrap_err().to_string();
    assert!(err.contains("解析失败"), "got: {err}");
    assert_eq!(std::fs::read_to_string(&em_path).unwrap(), "{corrupt");
}
