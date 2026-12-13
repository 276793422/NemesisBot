use super::*;
use crate::{Config, ExecutorSeparationConfig};

fn tmp_store() -> (tempfile::TempDir, ConfigStore) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&Config::default()).unwrap(),
    )
    .unwrap();
    let store = ConfigStore::load(&path).unwrap();
    (dir, store)
}

fn exec_cfg(enabled: bool, sandbox: bool) -> ExecutorSeparationConfig {
    // 加了 strict 字段；`..Default::default` 让本 helper 不随字段
    // 增减再碎一次（默认 strict=false = 现状语义）。
    // BUG-20261207-021：enabled 三态化——helper 的 bool 参数落 Some（显式意志）。
    ExecutorSeparationConfig {
        enabled: Some(enabled),
        sandbox,
        allow_network: false,
        ..Default::default()
    }
}

/// （DACL 定向档）：serde 双路径陷阱回归钉——executor 段无 acl 键 /
/// executor 段整个缺失时，两条构造路径都必须收敛到同一组默认值
/// （max_files=20000 而非 derive 的 0；backend="auto" 而非 derive 的 ""）。
/// 假红史：hook_flips 真进程测试抓出 max_files=0 → 铺树预算耗尽 →
/// DACL 档静默降级（手写 Default 修复）。
#[test]
fn executor_acl_defaults_converge_across_serde_and_default_paths() {
    // 路径 1：结构体级 Default::default（serde 嵌套补齐 / unwrap_or_default 走这条）。
    let d = ExecutorSeparationConfig::default();
    assert_eq!(d.backend, "auto", "derive Default 会给空串——选型拒绝值");
    assert_eq!(
        d.acl.max_files, 20_000,
        "derive Default 会给 0——铺树预算耗尽"
    );
    assert!(!d.acl.dacl && !d.acl.strict);

    // 路径 2：serde 反序列化，executor 段存在但无 acl/backend 键。
    let e: ExecutorSeparationConfig =
        serde_json::from_str(r#"{ "enabled": true }"#).expect("deserialize");
    assert_eq!(e.backend, "auto");
    assert_eq!(e.acl.max_files, 20_000);
    assert!(!e.acl.dacl);

    // 路径 3：显式 acl 键覆盖仍正常（字段级 serde default 在显式嵌套对象内生效）。
    let e2: ExecutorSeparationConfig =
        serde_json::from_str(r#"{ "enabled": true, "acl": { "dacl": true } }"#)
            .expect("deserialize");
    assert!(e2.acl.dacl);
    assert_eq!(
        e2.acl.max_files, 20_000,
        "显式 acl 对象缺 max_files → 字段级 default"
    );
}

/// （executor.persistent）：serde 双路径收敛回归钉——executor 段缺
/// persistent 键 = 全关 + 缺省配额（enabled=false，与升级前 per-call 现状
/// 字节一致）；显式段缺字段 = 字段级 default 生效。
#[test]
fn executor_persistent_defaults_converge_across_serde_and_default_paths() {
    // 路径 1：结构体级 Default。
    let d = ExecutorSeparationConfig::default();
    assert!(!d.persistent.enabled);
    assert_eq!(d.persistent.max_slots, 4);
    assert_eq!(d.persistent.idle_shutdown_secs, 300);
    assert_eq!(d.persistent.call_timeout_secs, 600);

    // 路径 2：executor 段存在但无 persistent 键（老 config.json 形态）。
    let e: ExecutorSeparationConfig =
        serde_json::from_str(r#"{ "enabled": true }"#).expect("deserialize");
    assert!(!e.persistent.enabled, "缺键必须落全关——per-call 现状不变");
    assert_eq!(e.persistent.max_slots, 4);

    // 路径 3：显式 persistent 段，缺字段走字段级 default，显式值覆盖。
    let e2: ExecutorSeparationConfig =
        serde_json::from_str(r#"{ "persistent": { "enabled": true, "max_slots": 8 } }"#)
            .expect("deserialize");
    assert!(e2.persistent.enabled);
    assert_eq!(e2.persistent.max_slots, 8);
    assert_eq!(e2.persistent.idle_shutdown_secs, 300);
}

/// （executor.mxc，2026-11-14 MXC 护栏后端）：serde 双路径收敛回归钉——
/// executor 段缺 mxc 键 = network="open"（derive 的空串是非法档位）+
/// egress_allow 空；显式段缺字段 = 字段级 default 生效；backend 值域
/// "mxc" 可解析（诚实拒绝在选型层，serde 层 String 透传）。
#[test]
fn executor_mxc_defaults_converge_across_serde_and_default_paths() {
    // 路径 1：结构体级 Default。
    let d = ExecutorSeparationConfig::default();
    assert_eq!(d.mxc.network, "open", "derive Default 会给空串——非合法档位");
    assert!(d.mxc.egress_allow.is_empty());

    // 路径 2：executor 段存在但无 mxc 键（老 config.json 形态）。
    let e: ExecutorSeparationConfig =
        serde_json::from_str(r#"{ "enabled": true }"#).expect("deserialize");
    assert_eq!(
        e.mxc.network, "open",
        "缺键必须落 open——与 native 现状零差异"
    );
    assert!(e.mxc.egress_allow.is_empty());

    // 路径 3：显式 mxc 段，缺字段走字段级 default，显式值覆盖。
    let e2: ExecutorSeparationConfig = serde_json::from_str(
        r#"{ "mxc": { "network": "locked", "egress_allow": ["10.0.0.0/8:443"] } }"#,
    )
    .expect("deserialize");
    assert_eq!(e2.mxc.network, "locked");
    assert_eq!(e2.mxc.egress_allow, vec!["10.0.0.0/8:443".to_string()]);

    // 路径 4：backend="mxc" 值可反序列化（typed save round-trip 不吞）。
    let e3: ExecutorSeparationConfig =
        serde_json::from_str(r#"{ "backend": "mxc" }"#).expect("deserialize");
    assert_eq!(e3.backend, "mxc");
}

#[test]
fn handle_sees_update_live() {
    let (_dir, store) = tmp_store();
    let h1 = store.handle();
    let h2 = store.handle();
    store
        .update(|c| c.executor = Some(exec_cfg(true, true)))
        .unwrap();
    // Both handles see the new value immediately (shared Arc<RwLock>).
    assert!(h1.read().executor.as_ref().unwrap().sandbox);
    assert!(h2.read().executor.as_ref().unwrap().sandbox);
}

#[test]
fn update_persists_to_disk() {
    let (dir, store) = tmp_store();
    store
        .update(|c| c.executor = Some(exec_cfg(false, false)))
        .unwrap();
    // Brand-new store off the same file must see the persisted write.
    let store2 = ConfigStore::load(&dir.path().join("config.json")).unwrap();
    let e = store2.handle().read().executor.clone().unwrap();
    assert_eq!(e.enabled, Some(false), "BUG-20261207-021 三态");
    assert!(!e.sandbox);
}

#[test]
fn reload_picks_up_external_disk_change() {
    let (dir, store) = tmp_store();
    // External edit (simulating CLI / text editor writing the file).
    let mut cfg = Config::default();
    cfg.executor = Some(exec_cfg(true, false));
    std::fs::write(
        dir.path().join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .unwrap();
    store.reload().unwrap();
    let e = store.handle().read().executor.clone().unwrap();
    assert_eq!(e.enabled, Some(true), "BUG-20261207-021 三态");
    assert!(!e.sandbox);
}

#[test]
fn handle_clone_is_cheap_and_shared() {
    let (_dir, store) = tmp_store();
    let h = store.handle();
    // Many clones all observe the same live state.
    let clones: Vec<_> = (0..50).map(|_| h.clone()).collect();
    store
        .update(|c| c.executor = Some(exec_cfg(true, true)))
        .unwrap();
    assert!(
        clones
            .iter()
            .all(|c| c.read().executor.as_ref().unwrap().sandbox)
    );
}

#[test]
fn store_path_returns_backing_file() {
    let (dir, store) = tmp_store();
    assert_eq!(store.path(), dir.path().join("config.json").as_path());
}

// The process-wide singleton is a OnceLock: only the FIRST set_global takes
// effect. This is therefore the ONLY test in the crate that may call
// set_global — everything the singleton surface needs (set_global / global /
// load_live / save_live) is verified here in one shot. No other crate test
// reads global/load_live/save_live (grepped), so the lingering global
// (pointing at this test's tempdir) cannot poison parallel runs.
#[test]
fn global_singleton_set_get_load_live_save_live() {
    let _guard = crate::GLOBAL_STATE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&Config::default()).unwrap(),
    )
    .unwrap();

    let store = std::sync::Arc::new(ConfigStore::load(&path).unwrap());
    set_global(store.clone());

    // global hands back the SAME store (Arc identity), exposing its path.
    let g = global().expect("global() Some after set_global");
    assert!(std::sync::Arc::ptr_eq(&g, &store));
    assert_eq!(g.path(), path.as_path());

    // load_live reads through the global store.
    let live = load_live().expect("load_live Some after set_global");
    assert_eq!(live.gateway.port, Config::default().gateway.port);

    // save_live replaces the config AND persists to the backing file.
    let mut new_cfg = Config::default();
    new_cfg.gateway.port = 12345;
    let res = save_live(new_cfg);
    assert!(matches!(res, Some(Ok(()))), "save_live Some(Ok): {res:?}");
    assert_eq!(load_live().unwrap().gateway.port, 12345);

    // Persisted: a fresh load off the same file sees the write.
    let reloaded = crate::load_config(&path).unwrap();
    assert_eq!(reloaded.gateway.port, 12345);

    // 来源匹配闸（load_live_if_source）：同源 = 命中 live 读；异源 = None
    // （调用方落回自己的磁盘读——多装配测试世界互不串台，全量套件实录
    // 根修的回归锁）。
    assert!(
        load_live_if_source(&path).is_some(),
        "同源读必须命中 live 槽"
    );
    let other = dir.path().join("other.json");
    assert!(load_live_if_source(&other).is_none(), "异源读必须 None");
}

// executor.backend 往返与兼容

/// typed save round-trip：`executor.backend` 显式值经 store.update 落盘后，
/// 全新 load 读回不丢（同款回归锁per-model untyped 键 round-trip）。
#[test]
fn executor_backend_roundtrip_preserves_explicit_value() {
    let (dir, store) = tmp_store();
    store
        .update(|c| {
            c.executor = Some(ExecutorSeparationConfig {
                backend: "acl".to_string(),
                ..Default::default()
            })
        })
        .unwrap();

    let store2 = ConfigStore::load(&dir.path().join("config.json")).unwrap();
    let e = store2.handle().read().executor.clone().unwrap();
    assert_eq!(e.backend, "acl", "显式 backend=acl 落盘后读回不丢");
}

/// 缺键兼容：老 config.json（无 `executor.backend` 键）→ 反序列化 = "auto"，
/// 且 typed save 把缺省值**显式写回**（不新增非法形态，语义与升级前一致）。
#[test]
fn executor_backend_defaults_to_auto_for_legacy_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, r#"{ "executor": { "enabled": true } }"#).unwrap();

    let store = ConfigStore::load(&path).unwrap();
    let e = store.handle().read().executor.clone().unwrap();
    assert_eq!(e.backend, "auto", "缺键 = auto（serde default fn）");
    assert_eq!(
        e.enabled,
        Some(true),
        "显式键 = Some（BUG-20261207-021 三态）"
    );

    // typed save（store.update 触发持久化）写回后仍可加载、值稳定。
    store
        .update(|c| {
            c.executor.as_mut().unwrap().sandbox = true;
        })
        .unwrap();
    let raw = std::fs::read_to_string(&path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        v["executor"]["backend"].as_str(),
        Some("auto"),
        "typed save 显式写回 backend 键"
    );
}

/// 写串行锁互斥回归钉（同类横扫）：A 持锁期间 B 必须阻塞，
/// A 释放后 B 才能进入。防将来有人把 config_write_lock 改成 no-op 或
/// 每次调用新建锁（那样互斥即失效，RMW 丢更新回归）。
#[test]
fn config_write_lock_is_exclusive() {
    let guard = crate::config_write_lock();
    let (tx, rx) = std::sync::mpsc::channel();
    let h = std::thread::spawn(move || {
        let _g2 = crate::config_write_lock(); // 阻塞直到主线程释放
        tx.send(()).expect("receiver dropped");
    });
    // B 仍在等锁（给一点时间窗口确认没有误放行）。
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        rx.recv_timeout(std::time::Duration::from_millis(1))
            .is_err(),
        "B 在 A 持锁期间就拿到了锁——互斥失效"
    );
    drop(guard);
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .expect("A 释放后 B 应能拿到锁");
    h.join().unwrap();
}

// BUG-20261114-041：update 持久化失败必须回滚内存。
//
// 旧行为（红证）：闭包先改内存、盘写失败后**不回滚**——内存与盘上真相
// 分叉。分叉不可自愈：mtime reload（check_config_reload）只盯盘文件，
// 盘文件没变就永不触发；调用方拿到 Err（「没保存成功」）的同时，
// load_live 消费方（dashboard get / tier 每轮重读 / executor 探针）读到的
// 全是**未持久化**的值，分叉活到进程重启。
//
// 失败注入：store 的落盘路径被同名**目录**占位——write_file_atomic 的
// rename 落到目录上必失败（Windows ACCESS_DENIED / Linux EISDIR，
// 跨平台确定性；不依赖权限位模拟）。
#[test]
fn update_save_failure_rolls_back_memory_to_disk_truth() {
    let dir = tempfile::tempdir().unwrap();
    let disk_truth = dir.path().join("config.json");
    std::fs::write(
        &disk_truth,
        serde_json::to_string_pretty(&Config::default()).unwrap(),
    )
    .unwrap();
    let store = ConfigStore::load(&disk_truth).unwrap();

    // 把真实落盘路径换成必败路径（目录占位），同时保留一个真配置文件
    // 让 load 阶段拿到合法基线。
    let blocked = dir.path().join("blocked.json");
    std::fs::create_dir(&blocked).unwrap();
    let store = ConfigStore::from_config(store.handle().read().clone(), blocked);

    let original_port = Config::default().gateway.port;
    let result = store.update(|c| c.gateway.port = 65432);
    assert!(result.is_err(), "目录占位路径必须持久化失败");

    // 回滚断言：内存必须回到盘上真相（基线值），而不是停留在闭包写入的
    // 65432。旧行为在此红：read 返回 65432（未持久化的幻影值）。
    let live_port = store.handle().read().gateway.port;
    assert_eq!(
        live_port, original_port,
        "持久化失败后内存必须回滚到盘上真相，而不是保留未持久化的幻影值（读到 {live_port}）"
    );
}
