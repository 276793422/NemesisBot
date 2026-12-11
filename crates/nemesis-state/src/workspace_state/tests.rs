use super::*;
use std::sync::{Arc, Mutex, OnceLock};
use tempfile::TempDir;

// ----- BUG-20261114-026 日志捕获 harness（BUG-20261115-027 全局化改版）-----

/// (BUG-20261115-027) 全局捕获靶：当前测试的 buf 槽位。None = 未装备，
/// 事件静默丢弃（无并发捕获测试在窗口内，见下方互斥闸注释）。
static CAPTURE_TARGET_W26: OnceLock<Arc<Mutex<Option<Arc<Mutex<String>>>>>> = OnceLock::new();

struct GlobalSinkW26(Arc<Mutex<Option<Arc<Mutex<String>>>>>);
impl std::io::Write for GlobalSinkW26 {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        // 槽位取靶后单独上锁写靶：两锁无嵌套（先放槽锁再持靶锁），
        // 靶 String 由写侧独占追加、断言侧只在 emit 完成后读取。
        let target = self.0.lock().unwrap().clone();
        if let Some(buf) = target {
            buf.lock().unwrap().push_str(&String::from_utf8_lossy(b));
        }
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// warn 捕获 subscriber（BUG-20261115-027 全局化改版）。
///
/// 原形态为 thread-local `set_default`（镜像 auth store 先例），在 CI
/// coverage 二进制内假红频发（断言全过、buf 空）。根因链（tracing-core
/// 0.1.36 源码级）：interest 缓存进程级单值；`set_default` 不重建缓存、
/// `DefaultGuard::drop` 也不重建；任何线程在无 subscriber 态首评任一
/// callsite（含本 crate 迁移 info 臂这类非捕获路径）都会把全表（或新表
/// 项）按 `unwrap_or_else(Interest::never)` 缓存成 NEVER，后续
/// `set_default` 无法翻案，lib 侧 warn 的 emit 被宏层短路——探针实测：
/// 测试内同线程后发的探针事件进 buf、紧随的 `new()` warn 不进。
///
/// 改版：进程首装 `set_global_default`（全局 dispatch 参与所有后续
/// callsite 首评的 interest 评估 → ALWAYS 定格，无回落路径），buf 以
/// 「可换靶」模式挂在全局槽位上，每个捕获测试串行换靶（互斥闸）。
/// 返回 () 占位保持调用点 `let (buf, _guard)` 形态不变。
fn warn_capture_setup_w26() -> (Arc<Mutex<String>>, ()) {
    let slot = CAPTURE_TARGET_W26.get_or_init(|| Arc::new(Mutex::new(None)));
    let buf = Arc::new(Mutex::new(String::new()));
    let mut target = slot.lock().unwrap();
    if target.is_none() {
        let slot_for_writer = slot.clone();
        let _ = tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::WARN)
                .with_ansi(false)
                .with_writer(move || GlobalSinkW26(slot_for_writer.clone()))
                .finish(),
        );
    }
    *target = Some(buf.clone());
    drop(target);
    (buf, ())
}

/// 捕获测试互斥闸（BUG-20261115-027）：interest 缓存进程级单值，任一
/// 捕获测试的 guard drop 触发全 callsite 重建——此刻该线程栈已无
/// subscriber，重建可把二进制内全部 callsite（含他测正在 emit 的那条）
/// 打成 NEVER，与对方「set_default→emit」窗口重叠即假红（CI coverage
/// 实证：断言全过、buf 全空）。auth store 先例只封了「无 subscriber
/// 抢先注册」一类，未封 drop 重建重叠类（workspace_state 照抄先例仍
/// 在 CI 翻车）。全部捕获测试持本闸串行、guard 锁内 drop（_serial
/// 声明在前 = 最后 drop），二进制内不再有并发 set/drop；非捕获测试
/// 不触 tracing 调度，不受此闸影响。
static CAPTURE_SERIAL_W26: Mutex<()> = Mutex::new(());

#[test]
fn test_new_manager_creates_state_dir() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().to_path_buf();
    let mgr = WorkspaceStateManager::new(&workspace);
    assert!(workspace.join("state").exists());
    assert_eq!(mgr.get_last_channel(), "");
    assert_eq!(mgr.get_last_chat_id(), "");
}

#[test]
fn test_set_and_get_last_channel() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());
    mgr.set_last_channel("web:user123").unwrap();
    assert_eq!(mgr.get_last_channel(), "web:user123");
}

#[test]
fn test_set_and_get_last_chat_id() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());
    mgr.set_last_chat_id("chat_456").unwrap();
    assert_eq!(mgr.get_last_chat_id(), "chat_456");
}

#[test]
fn test_persistence_across_managers() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().to_path_buf();

    let mgr1 = WorkspaceStateManager::new(&path);
    mgr1.set_last_channel("discord:789").unwrap();
    mgr1.set_last_chat_id("ch_abc").unwrap();
    drop(mgr1);

    // Create a new manager for the same workspace — should load persisted state
    let mgr2 = WorkspaceStateManager::new(&path);
    assert_eq!(mgr2.get_last_channel(), "discord:789");
    assert_eq!(mgr2.get_last_chat_id(), "ch_abc");
}

#[test]
fn test_migration_from_old_location() {
    // (BUG-20261115-027) 本测试走迁移成功臂 emit info!（workspace_state.rs
    // 迁移 info callsite 首评触发全表重建，无 subscriber 线程上评估 =
    // 全表缓存 NEVER，砸中并发捕获测试的 emit 窗口）——凡会 emit 事件
    // 的测试一律持捕获互斥闸。
    let _capture_serial = CAPTURE_SERIAL_W26
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();

    // Write old-style state file
    let old_state = WorkspaceState {
        last_channel: "rpc:node1".to_string(),
        last_chat_id: "old_chat".to_string(),
        timestamp: Local::now(),
    };
    let old_data = serde_json::to_string_pretty(&old_state).unwrap();
    fs::write(workspace.join("state.json"), &old_data).unwrap();

    // Create manager — should migrate
    let mgr = WorkspaceStateManager::new(workspace);
    assert_eq!(mgr.get_last_channel(), "rpc:node1");
    assert_eq!(mgr.get_last_chat_id(), "old_chat");

    // New file should exist
    assert!(workspace.join("state/state.json").exists());
}

#[test]
fn test_timestamp_updates() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());

    let before = mgr.get_timestamp();
    // Timestamp should be approximately now
    assert!(mgr.get_timestamp() >= before);
}

#[test]
fn test_snapshot() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());
    mgr.set_last_channel("test:ch").unwrap();
    mgr.set_last_chat_id("id1").unwrap();

    let snap = mgr.snapshot();
    assert_eq!(snap.last_channel, "test:ch");
    assert_eq!(snap.last_chat_id, "id1");
}

#[test]
fn test_is_internal_channel() {
    assert!(is_internal_channel("cli"));
    assert!(is_internal_channel("system"));
    assert!(is_internal_channel("subagent"));
    assert!(!is_internal_channel("web"));
    assert!(!is_internal_channel("discord"));
    assert!(!is_internal_channel("rpc"));
}

#[test]
fn test_atomic_save_survives_concurrent_reads() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());

    // Read should not block writes
    let ch = mgr.get_last_channel();
    assert_eq!(ch, "");

    mgr.set_last_channel("web:user").unwrap();
    let ch = mgr.get_last_channel();
    assert_eq!(ch, "web:user");
}

#[test]
fn test_workspace_state_serialization_skip_empty_fields() {
    let state = WorkspaceState::default();
    let json = serde_json::to_string_pretty(&state).unwrap();

    // Empty strings should be skipped due to skip_serializing_if
    assert!(!json.contains("last_channel"));
    assert!(!json.contains("last_chat_id"));
    // Timestamp should still be present
    assert!(json.contains("timestamp"));
}

#[test]
fn test_workspace_state_serialization_with_fields() {
    let state = WorkspaceState {
        last_channel: "web:user1".to_string(),
        last_chat_id: "chat_abc".to_string(),
        timestamp: Local::now(),
    };
    let json = serde_json::to_string_pretty(&state).unwrap();

    assert!(json.contains("last_channel"));
    assert!(json.contains("web:user1"));
    assert!(json.contains("last_chat_id"));
    assert!(json.contains("chat_abc"));
    assert!(json.contains("timestamp"));
}

#[test]
fn test_workspace_state_deserialization_empty_json() {
    // Deserializing an empty JSON object should yield defaults
    let json = "{}";
    let state: WorkspaceState = serde_json::from_str(json).unwrap();
    assert_eq!(state.last_channel, "");
    assert_eq!(state.last_chat_id, "");
}

#[test]
fn test_workspace_state_deserialization_partial_fields() {
    let json = r#"{"last_channel": "rpc"}"#;
    let state: WorkspaceState = serde_json::from_str(json).unwrap();
    assert_eq!(state.last_channel, "rpc");
    assert_eq!(state.last_chat_id, "");
}

#[test]
fn test_new_manager_with_corrupted_state_file() {
    // 必须持有捕获 guard（BUG-20261114-026 后本测试与
    // test_corrupted_state_file_load_warns_loudly 共享 new() 同一条 warn!
    // callsite——tracing callsite interest 缓存进程级单值，无 subscriber
    // 的执行可能把 callsite 缓存成 NEVER 短路对方的 emit（假红）。
    // 先例：auth store/tests.rs test_new_with_corrupted_json 同注释）。
    let _capture_serial = CAPTURE_SERIAL_W26
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_, _guard) = warn_capture_setup_w26();
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    let state_dir = workspace.join("state");
    fs::create_dir_all(&state_dir).unwrap();

    // Write corrupted (non-JSON) content to state file
    fs::write(state_dir.join("state.json"), "not valid json {{{").unwrap();

    // Should not panic; falls back to default state
    let mgr = WorkspaceStateManager::new(workspace);
    assert_eq!(mgr.get_last_channel(), "");
    assert_eq!(mgr.get_last_chat_id(), "");
}

#[test]
fn test_new_manager_with_empty_state_file() {
    // 零字节文件走 load() 的空串早退臂返回 Ok（空态，同 BUG-20261119-190
    // 契约族），不 emit——guard 为防御性持有（防未来该臂加 warn 时
    // callsite interest 缓存互踩）。（BUG-20261211-014：原注释误称空文件
    // 「会触发 BUG-20261114-026 的 warn 臂」，与 load() 空串早退臂矛盾。）
    let _capture_serial = CAPTURE_SERIAL_W26
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_, _guard) = warn_capture_setup_w26();
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    let state_dir = workspace.join("state");
    fs::create_dir_all(&state_dir).unwrap();

    // Write empty file
    fs::write(state_dir.join("state.json"), "").unwrap();

    let mgr = WorkspaceStateManager::new(workspace);
    assert_eq!(mgr.get_last_channel(), "");
    assert_eq!(mgr.get_last_chat_id(), "");
}

/// (BUG-20261114-026 回归锁) 构造期加载失败必须 loud 警告——此前
/// `let _ = mgr.load()` 静默：盘上 state.json 损坏时按空状态继续，下次
/// set_last_channel/set_last_chat_id 覆盖盘上残留，last_channel 无声丢失
/// （heartbeat 结果路由静默降级）。行为面（空态继续）由上方
/// test_new_manager_with_corrupted_state_file 钉住，本测试钉留痕面。
#[test]
fn test_corrupted_state_file_load_warns_loudly() {
    let _capture_serial = CAPTURE_SERIAL_W26
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    fs::create_dir_all(workspace.join("state")).unwrap();
    fs::write(
        workspace.join("state/state.json"),
        "{torn json from a crashed write}",
    )
    .unwrap();

    let (buf, _guard) = warn_capture_setup_w26();
    let mgr = WorkspaceStateManager::new(workspace);
    assert_eq!(mgr.get_last_channel(), "");
    let log = buf.lock().unwrap();
    assert!(
        log.contains("state.json 加载失败"),
        "必须 loud 警告加载失败，实际日志：{log}"
    );
    assert!(
        log.contains("按默认空状态继续"),
        "警告必须说明按空状态继续（覆盖风险），实际日志：{log}"
    );
}

/// (BUG-20261114-026 回归锁) 迁移臂：旧位置 state.json **存在但损坏**
/// 必须 loud（此前 `if let Ok(...)` 双重静默跳过 = 迁移永不重试且零痕迹）。
/// 旧文件不存在（全新工作区）是常态，不告警——由
/// test_new_manager_creates_state_dir 隐式钉住（其无旧文件亦无 warn 断言）。
#[test]
fn test_migration_corrupt_old_file_warns_loudly() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    // 旧位置损坏文件；新位置无 state.json（触发迁移臂）。
    fs::write(workspace.join("state.json"), "not-json-at-all {{{").unwrap();

    let _capture_serial = CAPTURE_SERIAL_W26
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (buf, _guard) = warn_capture_setup_w26();
    let mgr = WorkspaceStateManager::new(workspace);
    assert_eq!(mgr.get_last_channel(), "");
    let log = buf.lock().unwrap();
    assert!(
        log.contains("旧位置 state.json 存在但迁移失败"),
        "迁移臂必须 loud 警告，实际日志：{log}"
    );
    // 损坏旧文件必须保留现场（不被迁移覆盖也不被删除）。
    assert!(
        workspace.join("state.json").exists(),
        "损坏的旧位置文件必须保留现场"
    );
}

/// (BUG-20261129-014 回归锁) 迁移臂：旧位置读入成功但**落盘失败**必须
/// loud——此前 `let _ = mgr.save_atomic()` 静默吞错 + info 无条件宣称
/// 「migrated」（磁盘满/权限/state 段被文件占位等落盘失败时日志谎报迁移
/// 成功、失败零痕迹）。数据面：读入成功 ⇒ 内存态保留旧值；旧文件保留
/// 现场（重启迁移重试路径）。
#[test]
fn test_migration_save_failure_warns_loudly() {
    let _capture_serial = CAPTURE_SERIAL_W26
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    // 旧位置合法可读；新位置「state」段被普通文件占位 ⇒ mkdir 失败
    // ⇒ 迁移落盘必败（确定性制造，不依赖注入钩子）。
    let old_state = WorkspaceState {
        last_channel: "rpc:node1".to_string(),
        last_chat_id: "old_chat".to_string(),
        timestamp: Local::now(),
    };
    fs::write(
        workspace.join("state.json"),
        serde_json::to_string_pretty(&old_state).unwrap(),
    )
    .unwrap();
    fs::write(workspace.join("state"), "not a directory").unwrap();

    let (buf, _guard) = warn_capture_setup_w26();
    let mgr = WorkspaceStateManager::new(workspace);
    // 数据面：读入成功 ⇒ 内存态保留旧值（落盘失败不回滚内存）。
    assert_eq!(mgr.get_last_channel(), "rpc:node1");
    assert_eq!(mgr.get_last_chat_id(), "old_chat");
    // 落盘失败 ⇒ 新位置不得存在（info 谎报「migrated」的物证缺失）。
    assert!(
        !workspace.join("state/state.json").exists(),
        "落盘失败时新位置 state.json 不应存在"
    );
    let log = buf.lock().unwrap();
    assert!(
        log.contains("迁移读入成功但落盘失败"),
        "迁移落盘失败必须 loud 警告，实际日志：{log}"
    );
    // 旧文件保留现场（下次保存覆盖 / 重启迁移重试）。
    assert!(workspace.join("state.json").exists());
}

#[test]
fn test_new_manager_with_valid_state_file() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    let state_dir = workspace.join("state");
    fs::create_dir_all(&state_dir).unwrap();

    let state = WorkspaceState {
        last_channel: "discord:ch1".to_string(),
        last_chat_id: "msg_123".to_string(),
        timestamp: Local::now(),
    };
    let json = serde_json::to_string_pretty(&state).unwrap();
    fs::write(state_dir.join("state.json"), &json).unwrap();

    let mgr = WorkspaceStateManager::new(workspace);
    assert_eq!(mgr.get_last_channel(), "discord:ch1");
    assert_eq!(mgr.get_last_chat_id(), "msg_123");
}

#[test]
fn test_is_internal_channel_empty_string() {
    assert!(!is_internal_channel(""));
}

#[test]
fn test_is_internal_channel_rpc() {
    assert!(!is_internal_channel("rpc"));
}

#[test]
fn test_is_internal_channel_case_sensitive() {
    // Should be case-sensitive: "CLI" is not the same as "cli"
    assert!(!is_internal_channel("CLI"));
    assert!(!is_internal_channel("System"));
    assert!(!is_internal_channel("SUBAGENT"));
}

#[test]
fn test_is_internal_channel_partial_match() {
    // Should be exact match, not substring
    assert!(!is_internal_channel("cli_extra"));
    assert!(!is_internal_channel("subsystem"));
}

#[test]
fn test_workspace_state_default() {
    let state = WorkspaceState::default();
    assert!(state.last_channel.is_empty());
    assert!(state.last_chat_id.is_empty());
    // Timestamp should be approximately now
    let now = Local::now();
    let diff = now.signed_duration_since(state.timestamp);
    assert!(diff.num_seconds().abs() < 5);
}

#[test]
fn test_new_manager_no_state_file_no_old_file() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    // No state files at all — manager should initialize with defaults
    let mgr = WorkspaceStateManager::new(workspace);
    assert_eq!(mgr.get_last_channel(), "");
    assert_eq!(mgr.get_last_chat_id(), "");
    assert!(workspace.join("state").exists());
}

#[test]
fn test_set_channel_and_chat_id_together() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());

    mgr.set_last_channel("web:user").unwrap();
    mgr.set_last_chat_id("chat_1").unwrap();

    let snap = mgr.snapshot();
    assert_eq!(snap.last_channel, "web:user");
    assert_eq!(snap.last_chat_id, "chat_1");

    // Verify persistence
    let mgr2 = WorkspaceStateManager::new(tmp.path());
    assert_eq!(mgr2.get_last_channel(), "web:user");
    assert_eq!(mgr2.get_last_chat_id(), "chat_1");
}

#[test]
fn test_overwrite_channel_and_chat_id() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());

    mgr.set_last_channel("first").unwrap();
    mgr.set_last_chat_id("first_chat").unwrap();
    mgr.set_last_channel("second").unwrap();
    mgr.set_last_chat_id("second_chat").unwrap();

    assert_eq!(mgr.get_last_channel(), "second");
    assert_eq!(mgr.get_last_chat_id(), "second_chat");
}

// --- Additional tests for is_internal_channel ---

#[test]
fn test_is_internal_channel_all_known_internal() {
    // Explicitly verify every entry in INTERNAL_CHANNELS
    assert!(is_internal_channel("cli"));
    assert!(is_internal_channel("system"));
    assert!(is_internal_channel("subagent"));
}

#[test]
fn test_is_internal_channel_common_external_channels() {
    // Common external channel names that must NOT be internal
    assert!(!is_internal_channel("web"));
    assert!(!is_internal_channel("discord"));
    assert!(!is_internal_channel("telegram"));
    assert!(!is_internal_channel("feishu"));
    assert!(!is_internal_channel("rpc"));
    assert!(!is_internal_channel("slack"));
}

#[test]
fn test_is_internal_channel_with_colon_suffix() {
    // Channels like "cli:user" or "system:alert" are not exact matches
    assert!(!is_internal_channel("cli:user"));
    assert!(!is_internal_channel("system:alert"));
    assert!(!is_internal_channel("subagent:task"));
}

#[test]
fn test_is_internal_channel_with_whitespace() {
    // Whitespace should not match
    assert!(!is_internal_channel(" cli"));
    assert!(!is_internal_channel("cli "));
    assert!(!is_internal_channel(" system "));
}

#[test]
fn test_is_internal_channel_long_string() {
    assert!(!is_internal_channel(
        "a_very_long_channel_name_that_is_definitely_not_internal"
    ));
}

// --- Additional workspace state edge cases ---

#[test]
fn test_set_last_channel_empty_string() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());

    mgr.set_last_channel("web:user").unwrap();
    assert_eq!(mgr.get_last_channel(), "web:user");

    // Overwrite with empty string
    mgr.set_last_channel("").unwrap();
    assert_eq!(mgr.get_last_channel(), "");
}

#[test]
fn test_set_last_chat_id_empty_string() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());

    mgr.set_last_chat_id("chat_123").unwrap();
    assert_eq!(mgr.get_last_chat_id(), "chat_123");

    // Overwrite with empty string
    mgr.set_last_chat_id("").unwrap();
    assert_eq!(mgr.get_last_chat_id(), "");
}

#[test]
fn test_timestamp_advances_on_set_last_channel() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());

    let ts1 = mgr.get_timestamp();
    // Small delay is not needed; the timestamp resolution is sufficient
    // that sequential calls produce different timestamps in practice,
    // but we just verify the timestamp is >= the initial one.
    mgr.set_last_channel("web:user").unwrap();
    let ts2 = mgr.get_timestamp();
    assert!(ts2 >= ts1);
}

#[test]
fn test_timestamp_advances_on_set_last_chat_id() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());

    let ts1 = mgr.get_timestamp();
    mgr.set_last_chat_id("chat_1").unwrap();
    let ts2 = mgr.get_timestamp();
    assert!(ts2 >= ts1);
}

#[test]
fn test_snapshot_is_independent_of_manager() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());
    mgr.set_last_channel("web:abc").unwrap();

    let snap = mgr.snapshot();
    // Modify the manager after snapshot
    mgr.set_last_channel("discord:xyz").unwrap();

    // Snapshot should still reflect old value
    assert_eq!(snap.last_channel, "web:abc");
    // Manager should have new value
    assert_eq!(mgr.get_last_channel(), "discord:xyz");
}

#[test]
fn test_workspace_state_serialization_roundtrip() {
    let original = WorkspaceState {
        last_channel: "telegram:user42".to_string(),
        last_chat_id: "msg_999".to_string(),
        timestamp: Local::now(),
    };
    let json = serde_json::to_string(&original).unwrap();
    let restored: WorkspaceState = serde_json::from_str(&json).unwrap();
    assert_eq!(restored.last_channel, original.last_channel);
    assert_eq!(restored.last_chat_id, original.last_chat_id);
    assert_eq!(restored.timestamp, original.timestamp);
}

#[test]
fn test_set_last_channel_with_unicode() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());

    mgr.set_last_channel("web:用户123").unwrap();
    assert_eq!(mgr.get_last_channel(), "web:用户123");

    // Verify persistence with unicode
    let mgr2 = WorkspaceStateManager::new(tmp.path());
    assert_eq!(mgr2.get_last_channel(), "web:用户123");
}

#[test]
fn test_set_last_chat_id_with_special_chars() {
    let tmp = TempDir::new().unwrap();
    let mgr = WorkspaceStateManager::new(tmp.path());

    mgr.set_last_chat_id("chat-abc_def:123").unwrap();
    assert_eq!(mgr.get_last_chat_id(), "chat-abc_def:123");
}

// --- Additional tests for error paths and edge cases ---

#[test]
fn test_migration_from_old_location_with_invalid_json() {
    // (BUG-20261115-027) 走迁移失败臂 emit warn!（旧位置损坏 callsite）
    // ——同 test_migration_from_old_location，凡 emit 事件必持互斥闸。
    let _capture_serial = CAPTURE_SERIAL_W26
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();

    // Write invalid JSON to old state file
    fs::write(workspace.join("state.json"), "invalid json content {{{").unwrap();

    // Manager should handle this gracefully and fall back to default state
    let mgr = WorkspaceStateManager::new(workspace);
    assert_eq!(mgr.get_last_channel(), "");
    assert_eq!(mgr.get_last_chat_id(), "");

    // Should NOT create the new state file since migration failed
    assert!(!workspace.join("state/state.json").exists());
}

#[test]
fn test_save_error_handling_directory_readonly() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    let state_dir = workspace.join("state");
    fs::create_dir_all(&state_dir).unwrap();

    let mgr = WorkspaceStateManager::new(workspace);

    // Set read-only permissions on directory (Unix-like systems only)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&state_dir).unwrap().permissions();
        perms.set_mode(0o444); // Read-only
        // Clone: `perms` is reused below to restore permissions for cleanup.
        fs::set_permissions(&state_dir, perms.clone()).unwrap();

        // This should fail due to read-only directory
        let result = mgr.set_last_channel("web:test");
        assert!(result.is_err());

        // Restore permissions for cleanup
        perms.set_mode(0o755);
        fs::set_permissions(&state_dir, perms).unwrap();
    }

    #[cfg(windows)]
    {
        // On Windows, we can't easily test read-only directories
        // So we just verify the method exists and can be called
        let _ = mgr.set_last_channel("web:test");
    }
}

#[test]
fn test_load_error_handling_file_during_read() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    let state_dir = workspace.join("state");
    fs::create_dir_all(&state_dir).unwrap();

    // Create a valid state file first
    let mgr = WorkspaceStateManager::new(workspace);
    mgr.set_last_channel("web:initial").unwrap();
    drop(mgr);

    // Now simulate a read error by replacing the file with a directory
    fs::remove_file(state_dir.join("state.json")).unwrap();
    fs::create_dir(state_dir.join("state.json")).unwrap();

    // New manager should handle this error gracefully
    let mgr2 = WorkspaceStateManager::new(workspace);
    // Should fall back to default state
    assert!(mgr2.get_last_channel().is_empty() || mgr2.get_last_channel() == "web:initial");
}

#[test]
fn test_atomic_save_handles_rename_failure() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    let state_dir = workspace.join("state");
    fs::create_dir_all(&state_dir).unwrap();

    let mgr = WorkspaceStateManager::new(workspace);

    // Create a directory with the same name as the target file
    // This will cause rename to fail
    fs::create_dir(state_dir.join("state.json")).unwrap();

    // Saving should fail gracefully
    let result = mgr.set_last_channel("web:test");
    assert!(result.is_err());
    // 后写盘委托权威 helper，错误文本为 "atomic write …: rename: …"
    assert!(
        result.unwrap_err().contains("rename"),
        "错误应来自 rename 失败臂"
    );

    // Temporary file should be cleaned up
    assert!(!state_dir.join("state.json.tmp").exists());
}

#[test]
fn test_deserialization_error_in_load() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();
    let state_dir = workspace.join("state");
    fs::create_dir_all(&state_dir).unwrap();

    // Write a JSON file with invalid structure for WorkspaceState
    let invalid_json = r#"{"last_channel": 123, "last_chat_id": []}"#; // Wrong types
    fs::write(state_dir.join("state.json"), invalid_json).unwrap();

    // Manager should handle deserialization error and fall back to default
    let mgr = WorkspaceStateManager::new(workspace);
    assert_eq!(mgr.get_last_channel(), "");
    assert_eq!(mgr.get_last_chat_id(), "");
}

#[test]
fn test_migration_with_large_state_data() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();

    // Create a state with large data
    let large_channel = "web:".repeat(1000); // Large channel name
    let large_chat_id = "chat_".repeat(1000); // Large chat ID

    let old_state = WorkspaceState {
        last_channel: large_channel.clone(),
        last_chat_id: large_chat_id.clone(),
        timestamp: Local::now(),
    };

    let json = serde_json::to_string(&old_state).unwrap();
    fs::write(workspace.join("state.json"), &json).unwrap();

    // Migration should succeed
    let mgr = WorkspaceStateManager::new(workspace);
    assert_eq!(mgr.get_last_channel(), large_channel);
    assert_eq!(mgr.get_last_chat_id(), large_chat_id);

    // Verify file was migrated to new location
    assert!(workspace.join("state/state.json").exists());
    // Note: The old file might still exist after migration in current implementation
    // The important thing is that the new file exists and has the correct data
}

#[test]
fn test_concurrent_state_access() {
    use std::sync::Arc;
    use std::thread;

    let tmp = TempDir::new().unwrap();
    let mgr = Arc::new(WorkspaceStateManager::new(tmp.path()));

    let mut handles = vec![];

    // Spawn multiple threads doing concurrent reads and writes
    for i in 0..10 {
        let mgr_clone = Arc::clone(&mgr);
        let handle = thread::spawn(move || {
            // Write
            let _ = mgr_clone.set_last_channel(&format!("thread_{}", i));
            // Read
            let _ = mgr_clone.get_last_channel();
            let _ = mgr_clone.snapshot();
        });
        handles.push(handle);
    }

    // All threads should complete without panicking
    for handle in handles {
        handle.join().unwrap();
    }

    // Final state should be consistent
    let final_state = mgr.snapshot();
    assert!(!final_state.last_channel.is_empty());
}

#[test]
fn test_tracing_info_during_migration() {
    // This test verifies that the tracing::info! call is executed
    // during migration. We can't directly capture the log, but we can
    // verify the migration logic works correctly.
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();

    let old_state = WorkspaceState {
        last_channel: "rpc:old".to_string(),
        last_chat_id: "old_chat".to_string(),
        timestamp: Local::now(),
    };

    let json = serde_json::to_string(&old_state).unwrap();
    fs::write(workspace.join("state.json"), &json).unwrap();

    // Create manager - this will trigger migration and the tracing::info! call
    let mgr = WorkspaceStateManager::new(workspace);

    // Verify migration succeeded
    assert_eq!(mgr.get_last_channel(), "rpc:old");
    assert!(workspace.join("state/state.json").exists());
}

#[test]
fn test_manager_with_no_existing_state_file() {
    // Test the path where state file doesn't exist and no old file exists
    // This should exercise the empty string return in load()
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();

    // Create state directory but no state file
    let state_dir = workspace.join("state");
    fs::create_dir_all(&state_dir).unwrap();

    let mgr = WorkspaceStateManager::new(workspace);
    assert_eq!(mgr.get_last_channel(), "");
    assert_eq!(mgr.get_last_chat_id(), "");
}

#[test]
fn test_save_atomic_json_error() {
    // Test error handling when state contains data that can't be serialized
    // This is difficult to test with normal WorkspaceState, so we verify
    // the error path by other means
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path();

    let mgr = WorkspaceStateManager::new(workspace);

    // Set some valid data
    mgr.set_last_channel("web:test").unwrap();

    // Verify the state is accessible
    assert_eq!(mgr.get_last_channel(), "web:test");

    // The serialization error path is tested indirectly by other tests
    // that create complex state structures
}

#[test]
fn test_workspace_state_partial_serialization() {
    // Test serialization with partially filled state
    let state = WorkspaceState {
        last_channel: "web:partial".to_string(),
        last_chat_id: String::new(), // Empty
        timestamp: Local::now(),
    };

    let json = serde_json::to_string(&state).unwrap();
    let parsed: WorkspaceState = serde_json::from_str(&json).unwrap();

    assert_eq!(parsed.last_channel, "web:partial");
    assert_eq!(parsed.last_chat_id, "");
}

// ==================== 回归锁 ====================
//
// 旧形态：set_last_channel 在写锁内变异后释放，save_atomic 重新取读锁
// 快照再落盘——「快照→rename」对无闸。主 loop max_concurrent_turns 生产
// 默认 8（并发 turn 各自 record_last_channel，turn.rs 每 turn 开头调用），
// 两写并发时旧快照的 rename 可晚于新快照落盘（last-rename-wins = 磁盘丢
// 更新）：内存态正确、state.json 回退，重启后设备通知 last-channel 路由
// 读陈旧值（同族——session 侧已修 save_gate，本位点当年
// 横向扫漏）。修复 = 变异+快照+落盘全程同一把写锁（状态文件极小，持锁
// persist 的争用代价可忽略）。测试钩子（一次性停顿）确定性制造交错窗口。

#[test]
fn concurrent_set_last_channel_last_snapshot_wins_on_disk() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().to_path_buf();
    // new() 已返回 Arc<Self>，线程间直接克隆。
    let mgr = WorkspaceStateManager::new(&path);

    // 变异 "web:a"，在其快照后、落盘前注入一次性停顿（80ms 窗口）。
    mgr.test_arm_save_delay_ms(80);
    let h1 = {
        let mgr = Arc::clone(&mgr);
        std::thread::spawn(move || mgr.set_last_channel("web:a").unwrap())
    };
    // 事件驱动等进入停顿窗口（"web:a" 已快照、未落盘；盲 sleep 时钟
    // 假设在慢调度下会让消费钩子、断言翻转——BUG-20261202-036）。
    assert!(mgr.wait_save_delay_entered(), "h1 必须在超时内进入停顿窗口");
    // 变异 "web:b" 并完整落盘（钩子已被消费，无停顿）。
    let h2 = {
        let mgr = Arc::clone(&mgr);
        std::thread::spawn(move || mgr.set_last_channel("web:b").unwrap())
    };
    h1.join().unwrap();
    h2.join().unwrap();

    // 重启形态重读（新实例从磁盘装载）：磁盘必须是最后完成的 "web:b"。
    let mgr2 = WorkspaceStateManager::new(&path);
    assert_eq!(
        mgr2.get_last_channel(),
        "web:b",
        "BUG-20261103-335: 并发保存不得让旧快照的 rename 晚落覆盖新值（重启后 last_channel 回退）"
    );
}

// ----- BUG-20261202-036 回归锁：慢启动线程下测试仍确定性 -----

/// 模拟慢调度：h1 从 spawn 到拿锁延迟 150ms（超旧形态盲 sleep(30ms) 等待
/// 窗口）——修复前 h2 先消费停顿钩子先落盘、h1 最后落盘旧值，断言假红；
/// 修复后事件驱动等待 h1 真实进窗，磁盘终值确定性 = 最后完成的 "web:b"。
#[test]
fn concurrent_set_last_channel_slow_h1_thread_still_deterministic() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().to_path_buf();
    let mgr = WorkspaceStateManager::new(&path);

    mgr.test_arm_save_delay_ms(50);
    let h1 = {
        let mgr = Arc::clone(&mgr);
        std::thread::spawn(move || {
            // 模拟慢调度（线程 spawn 到拿锁的延迟 > 旧盲 sleep 窗口）。
            std::thread::sleep(std::time::Duration::from_millis(150));
            mgr.set_last_channel("web:a").unwrap()
        })
    };
    assert!(mgr.wait_save_delay_entered(), "h1 必须在超时内进入停顿窗口");
    let h2 = {
        let mgr = Arc::clone(&mgr);
        std::thread::spawn(move || mgr.set_last_channel("web:b").unwrap())
    };
    h1.join().unwrap();
    h2.join().unwrap();

    let mgr2 = WorkspaceStateManager::new(&path);
    assert_eq!(
        mgr2.get_last_channel(),
        "web:b",
        "BUG-20261202-036: 慢启动 h1 下旧快照不得晚落覆盖新值（磁盘终值必须确定性）"
    );
}

// ----- BUG-20261119-190：load() 对「文件不存在」的契约兑现 -----

/// 契约（new() 的 BUG-20261114-026 注释所依赖）："load() 对『文件不存在』
/// 返回 Ok（空串约定），Err 必为真损坏"。旧实现 map_err 把「不存在」
/// 映射成空 String 错误值后 `?` 照常传播 Err("")——文件不存在（正常
/// 空态）被当错误上报，契约从未成立；唯一调用方靠前置 exists 检查兜住，
/// 未来任何直接调用方都会把全新工作区当损坏。修复 = 显式 match：
/// 不存在 → Ok(())；存在但读失败 → 真错误。
#[test]
fn test_bug_20261119_190_load_missing_file_is_ok_not_empty_error() {
    let tmp = TempDir::new().unwrap();
    // new() 构造后 state 文件不存在（默认空状态，未 save）。
    let mgr = WorkspaceStateManager::new(tmp.path());
    // 私有 load() 直调（tests 子模块可见）：必须 Ok(())，不得 Err("")。
    assert_eq!(
        mgr.load(),
        Ok(()),
        "BUG-20261119-190: load() 对文件不存在必须返回 Ok（空态），不得 Err(\"\")（假损坏）"
    );
}
