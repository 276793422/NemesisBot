//! vault 运行时测试：安装→解析全链路（DPAPI/argon2）、缺文件 fail loud、
//! 运行中新增别名即生效。

use super::*;
use nemesis_security::vault::{VaultMode, VaultStore};
use parking_lot::Mutex;
use std::path::PathBuf;

/// 全局解析器槽位 + env 口令是进程单例——触及它们的测试互斥。
static GLOBAL_LOCK: Mutex<()> = Mutex::new(());

/// 造一个带别名的 vault（默认模式；argon2 用测试口令并同步环境变量）。
fn seed_vault(home: &Path, alias: &str, secret: &str) -> PathBuf {
    let vp = nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(home));
    std::fs::create_dir_all(vp.parent().unwrap()).unwrap();
    let mode = VaultStore::default_mode();
    if mode == VaultMode::Argon2id {
        unsafe { std::env::set_var("NEMESISBOT_VAULT_PASSPHRASE", "rt-test-pw") };
    }
    let mut store = VaultStore::create(
        &vp,
        mode,
        if mode == VaultMode::Argon2id {
            Some("rt-test-pw")
        } else {
            None
        },
    )
    .unwrap();
    store.set(alias, secret, "test", "").unwrap();
    store.save().unwrap();
    vp
}

/// 本文件四个用例都要额外持 crate 根的 GLOBAL_STATE_LOCK：wave_b 等 CLI
/// 分发测试在**本进程内**走 agent/run 装配路径调用
/// `vault_runtime::install(它们的临时 home)`（后装覆盖先装）。不互斥的话，
/// 本文件刚 install 的解析器会被并发换成名下无 vault 的他人路径——
/// resolve 报"vault 文件不存在"且路径根本不是自己的（全量
/// 回归 3/3 失败的根因；solo/串行恒绿假象即来自缺省并行度差异）。
//
/// 全链路：install 注册全局解析器 → 引用解析出真值。
#[test]
fn install_and_resolve_roundtrip() {
    let _root = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _g = GLOBAL_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    seed_vault(tmp.path(), "rt-alias", "rt-secret-value");
    install(tmp.path());
    assert!(nemesis_config::global_vault_resolver().is_some());

    let got = nemesis_config::resolve_vault_reference("vault:rt-alias")
        .unwrap()
        .unwrap();
    assert_eq!(got.as_str(), "rt-secret-value");
}

/// vault 文件缺失：fail loud 带创建指引，绝不降级为空值/字面量。
#[test]
fn missing_vault_fails_loud() {
    let _root = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _g = GLOBAL_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    install(tmp.path());
    let err = nemesis_config::resolve_vault_reference("vault:absent")
        .unwrap()
        .unwrap_err();
    assert!(err.contains("不存在"), "got: {err}");
    assert!(err.contains("vault set"), "got: {err}");
}

/// 运行中经 CLI 新增别名：下一次解析即生效（无缓存语义）。
#[cfg(windows)]
#[test]
fn alias_added_after_install_visible() {
    let _root = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _g = GLOBAL_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    seed_vault(tmp.path(), "first-alias", "v1");
    install(tmp.path());
    assert_eq!(
        nemesis_config::resolve_vault_reference("vault:first-alias")
            .unwrap()
            .unwrap()
            .as_str(),
        "v1"
    );

    // 模拟另一进程（CLI）追加别名后，本进程现开文件读到新别名。
    let vp =
        nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(tmp.path()));
    let mut store = VaultStore::open(&vp).unwrap();
    store.set("late-alias", "late-value", "", "").unwrap();
    store.save().unwrap();

    assert_eq!(
        nemesis_config::resolve_vault_reference("vault:late-alias")
            .unwrap()
            .unwrap()
            .as_str(),
        "late-value"
    );
}

/// argon2 模式无口令：报锁定而非 panic/空值。
#[test]
fn argon2_locked_reports_lock() {
    let _root = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _g = GLOBAL_LOCK.lock();
    if VaultStore::default_mode() == VaultMode::Dpapi {
        // DPAPI 平台没有锁定态，本用例只对 argon2 默认平台有意义。
        return;
    }
    unsafe { std::env::remove_var("NEMESISBOT_VAULT_PASSPHRASE") };
    let tmp = tempfile::tempdir().unwrap();
    seed_vault(tmp.path(), "locked-alias", "v");
    unsafe { std::env::remove_var("NEMESISBOT_VAULT_PASSPHRASE") };
    install(tmp.path());
    let err = nemesis_config::resolve_vault_reference("vault:locked-alias")
        .unwrap()
        .unwrap_err();
    assert!(err.contains("NEMESISBOT_VAULT_PASSPHRASE"), "got: {err}");
    unsafe { std::env::set_var("NEMESISBOT_VAULT_PASSPHRASE", "rt-test-pw") };
}

// ===========================================================================
// Coverage 追加：别名缺失 fail-loud 文案 + argon2 锁定态
// 两分支（强制 argon2 模式构造，Windows DPAPI 默认平台也能跑到锁定臂）。
// ===========================================================================

/// 强制 argon2 模式造一个锁定 vault（不给口令环境变量 → 打开后仍锁定）。
fn seed_argon2_vault(home: &Path, alias: &str) -> PathBuf {
    let vp = nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(home));
    std::fs::create_dir_all(vp.parent().unwrap()).unwrap();
    let mut store = VaultStore::create(&vp, VaultMode::Argon2id, Some("rt-test-pw")).unwrap();
    store.set(alias, "v", "test", "").unwrap();
    store.save().unwrap();
    vp
}

/// 解析器持锁跑闭包（env 口令 + 全局解析器槽都是进程单例）。
fn with_runtime_lock<T>(f: impl FnOnce() -> T) -> T {
    let _root = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _g = GLOBAL_LOCK.lock();
    f()
}

/// 按平台默认态恢复口令环境变量（argon2 默认平台留给 seed 用值；DPAPI
/// 平台清掉，不向后续测试泄漏）。实现单一真相源在 `super`（flow_engine
/// 等同 crate 测试同款复用）。
fn restore_passphrase_env() {
    super::test_restore_passphrase_env();
}

/// vault 已解锁但别名不存在 → fail loud 带写入指引（resolve_alias 的
/// get-Err 分支）。
#[test]
fn missing_alias_in_unlocked_vault_fails_with_hint() {
    with_runtime_lock(|| {
        let tmp = tempfile::tempdir().unwrap();
        seed_vault(tmp.path(), "present-alias", "v");
        install(tmp.path());
        let err = nemesis_config::resolve_vault_reference("vault:no-such-alias")
            .unwrap()
            .unwrap_err();
        assert!(err.contains("no-such-alias"), "got: {err}");
        assert!(err.contains("vault set"), "got: {err}");
    });
}

/// argon2 模式 + 口令环境变量缺失 → 报锁定（None 分支；强制 argon2，
/// Windows DPAPI 默认平台同样覆盖）。
#[test]
fn argon2_locked_env_absent_reports_lock_on_any_platform() {
    with_runtime_lock(|| {
        unsafe { std::env::remove_var("NEMESISBOT_VAULT_PASSPHRASE") };
        let tmp = tempfile::tempdir().unwrap();
        seed_argon2_vault(tmp.path(), "forced-locked");
        install(tmp.path());
        let err = nemesis_config::resolve_vault_reference("vault:forced-locked")
            .unwrap()
            .unwrap_err();
        assert!(err.contains("已锁定"), "got: {err}");
        assert!(err.contains("NEMESISBOT_VAULT_PASSPHRASE"), "got: {err}");
        restore_passphrase_env();
    });
}

/// argon2 模式 + 错误口令 → 解锁失败分支（Some(p) → unlock Err）。
#[test]
fn argon2_wrong_passphrase_reports_unlock_failure() {
    with_runtime_lock(|| {
        unsafe { std::env::set_var("NEMESISBOT_VAULT_PASSPHRASE", "totally-wrong-pw") };
        let tmp = tempfile::tempdir().unwrap();
        seed_argon2_vault(tmp.path(), "wrong-pw-alias");
        install(tmp.path());
        let err = nemesis_config::resolve_vault_reference("vault:wrong-pw-alias")
            .unwrap()
            .unwrap_err();
        assert!(err.contains("解锁失败"), "got: {err}");
        restore_passphrase_env();
    });
}

// ===========================================================================
// 自持写通道建库（jira-fix demo 实证缺口）：面板表单 secret-set
// 在全新 workspace 上曾被「文件不存在」拒死——自持故事要求开箱可写。
// ===========================================================================

/// 缺文件 + 默认模式可自动建（DPAPI 免口令；argon2 平台走 env 口令）→
/// 写入别名即落盘，读取面同源可解。
#[test]
fn open_or_create_creates_missing_vault_and_writes_alias() {
    with_runtime_lock(|| {
        restore_passphrase_env(); // argon2 平台给 seed 口令；DPAPI 平台清空（不需要）
        let tmp = tempfile::tempdir().unwrap();
        let vp = nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(
            tmp.path(),
        ));
        assert!(!vp.exists());
        let mut store = open_or_create_unlocked_at(&vp).unwrap();
        store.set("plugin/demo/pat", "pv", "test", "").unwrap();
        store.save().unwrap();
        assert!(vp.exists());
        install(tmp.path());
        assert_eq!(
            nemesis_config::resolve_vault_reference("vault:plugin/demo/pat")
                .unwrap()
                .unwrap()
                .as_str(),
            "pv"
        );
        restore_passphrase_env();
    });
}

/// argon2id + env 口令缺失：缺文件建库诚实拒绝（headless 不 prompt），带
/// CLI 一次性补救指引。open_or_create 的模式取 default_mode()，DPAPI 默认
/// 平台无法触发 argon2 臂——该臂由 argon2 默认平台（Linux nightly）覆盖。
#[cfg(not(windows))]
#[test]
fn open_or_create_argon2_without_passphrase_fails_loud() {
    with_runtime_lock(|| {
        unsafe { std::env::remove_var("NEMESISBOT_VAULT_PASSPHRASE") };
        let tmp = tempfile::tempdir().unwrap();
        let vp = nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(
            tmp.path(),
        ));
        let err = open_or_create_unlocked_at(&vp).unwrap_err();
        assert!(err.contains("NEMESISBOT_VAULT_PASSPHRASE"), "got: {err}");
        assert!(err.contains("vault set"), "got: {err}");
        restore_passphrase_env();
    });
}

// ===========================================================================
// B4（2026-11-08 批次④）write_alias_at：question 凭据形态收取通道的
// 落盘面——写入后经同源解析面可读回（roundtrip）。
// ===========================================================================

/// 写入 → 同一 vault 文件读回（install 的全局 resolver 同源）；再写同
/// 别名 = upsert 覆盖（VaultStore::set 语义）。domain 记 agent。
#[test]
fn write_alias_at_roundtrip_and_upsert() {
    with_runtime_lock(|| {
        restore_passphrase_env();
        let tmp = tempfile::tempdir().unwrap();
        let vp = nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(
            tmp.path(),
        ));
        // 缺文件自动建库（DPAPI 免口令 / argon2 走 env 口令）。
        write_alias_at(&vp, "agent/sess-1/api_key", "sk-first").unwrap();
        install(tmp.path());
        assert_eq!(
            nemesis_config::resolve_vault_reference("vault:agent/sess-1/api_key")
                .unwrap()
                .unwrap()
                .as_str(),
            "sk-first"
        );
        // upsert：同别名覆盖。
        write_alias_at(&vp, "agent/sess-1/api_key", "sk-second").unwrap();
        assert_eq!(
            nemesis_config::resolve_vault_reference("vault:agent/sess-1/api_key")
                .unwrap()
                .unwrap()
                .as_str(),
            "sk-second"
        );
        restore_passphrase_env();
    });
}

/// vault 目录不存在：create_dir_all 兜住（workspace 刚建、无 config/ 的
/// 冷启动形态）。
#[test]
fn write_alias_at_creates_missing_dir() {
    with_runtime_lock(|| {
        restore_passphrase_env();
        let tmp = tempfile::tempdir().unwrap();
        let vp = nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(
            tmp.path(),
        ));
        std::fs::remove_dir_all(vp.parent().unwrap()).ok();
        write_alias_at(&vp, "agent/s2/k", "v").unwrap();
        assert!(vp.exists());
        restore_passphrase_env();
    });
}

/// 原生插件 `secret_get` 宿主面（HostServices v4）：install 注入 → 经真实
/// 宿主 vtable 打穿到 vault。四臂：成功原文 / 别名不存在 -3 / 命名空间
/// 越界 -1（闸在调用器之前，不到达 vault）/ 摘除后 -4 未接线。
/// 额外持 LLM_SLOT_TEST_LOCK：secret 槽与 llm 槽同为 gateway 装期全局槽
/// （agent_build 的装配驱动测试会重装）。
#[test]
fn native_plugin_secret_get_roundtrip_through_host_vtable() {
    use std::ffi::CString;
    use std::os::raw::c_char;
    let _root = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _g = GLOBAL_LOCK.lock();
    let _llm = crate::native_llm_bridge::LLM_SLOT_TEST_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    seed_vault(tmp.path(), "plugin/fixture/token", "plug-secret-value");
    install_native_plugin_secret_get(tmp.path());

    let hs = nemesis_plugin::build_host_services(&tmp.path().join("ws"));
    let f = hs.secret_get.expect("v4 secret_get 槽必须恒填");
    let free = hs.free_string.unwrap();
    let name = CString::new("fixture").unwrap();
    let mut out: *mut c_char = std::ptr::null_mut();

    // 成功臂：0 + 原文（现开现查到真实 vault 文件）。
    let alias = CString::new("plugin/fixture/token").unwrap();
    assert_eq!(f(name.as_ptr(), alias.as_ptr(), &mut out), 0);
    let got = unsafe { std::ffi::CStr::from_ptr(out) }
        .to_string_lossy()
        .into_owned();
    assert_eq!(got, "plug-secret-value");
    free(out);
    out = std::ptr::null_mut();

    // -3 臂：别名不存在 + 信封。
    let missing = CString::new("plugin/fixture/nope").unwrap();
    assert_eq!(f(name.as_ptr(), missing.as_ptr(), &mut out), -3);
    assert!(!out.is_null(), "-3 信封必须可得");
    free(out);
    out = std::ptr::null_mut();

    // -1 臂：跨插件别名——闸在调用器之前。
    let cross = CString::new("plugin/other/token").unwrap();
    assert_eq!(f(name.as_ptr(), cross.as_ptr(), &mut out), -1);
    assert!(out.is_null(), "拒绝路径不写 out");

    // -4 臂：摘除后未接线。
    nemesis_plugin::set_secret_get_invoker(None);
    assert_eq!(f(name.as_ptr(), alias.as_ptr(), &mut out), -4);
    assert!(out.is_null());
}

// ===========================================================================
// RMW 串行锁（BUG-20261209-022）——write_alias_at 必须共用
// nemesis_security::vault::VAULT_IO_LOCK 单一真相源
// ===========================================================================

/// 锁可见性（确定性锚）：持共享锁期间 write_alias_at 必须阻塞——盘上不得
/// 出现新条目；放锁后完成且条目在盘。守卫缺失（回归形态）= 写立即推进、
/// 持锁窗口内条目提前在盘 → 首断言红。
#[test]
fn write_alias_at_blocks_while_shared_vault_io_lock_held() {
    with_runtime_lock(|| {
        restore_passphrase_env();
        let tmp = tempfile::tempdir().unwrap();
        let vp = nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(
            tmp.path(),
        ));
        std::fs::create_dir_all(vp.parent().unwrap()).unwrap();
        let io_guard = nemesis_security::vault::VAULT_IO_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        let vp2 = vp.clone();
        let h = std::thread::spawn(move || {
            let ok = write_alias_at(&vp2, "agent/lk/blocked", "v-blocked").is_ok();
            let _ = tx.send(ok);
            ok
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        if vp.exists() {
            let raw = std::fs::read_to_string(&vp).unwrap();
            assert!(
                !raw.contains("agent/lk/blocked"),
                "持锁期间 write_alias_at 不得落盘: {raw}"
            );
        }
        drop(io_guard);
        assert!(h.join().unwrap(), "放锁后写入必须成功");
        assert!(rx.try_recv().unwrap_or(false), "writer 线程完成信号缺失");
        let raw = std::fs::read_to_string(&vp).unwrap();
        assert!(raw.contains("agent/lk/blocked"), "放锁后条目必须在盘");
        restore_passphrase_env();
    });
}

/// 跨写者并发存活（丢更新形态钉）：B4 writer 与 WASM secret-set writer
/// 并发写同文件不同别名，全部落盘一个不丢。锁在场时串行化（确定性绿）；
/// 锁缺席时后写者用旧快照整文件覆盖先写者（竞争窗口非确定性红——确定性
/// 锚在上一用例的锁可见性断言）。
// BUG-20261219-022：插件 writer 借 plugins-wasm 闸桥，随闸（security-only 配置下测试目标可编译）。
#[cfg(feature = "plugins-wasm")]
#[test]
fn concurrent_cross_writers_all_survive() {
    with_runtime_lock(|| {
        restore_passphrase_env();
        let tmp = tempfile::tempdir().unwrap();
        let vp = nemesis_path::resolve_vault_path_in_workspace(&crate::common::workspace_path(
            tmp.path(),
        ));
        std::fs::create_dir_all(vp.parent().unwrap()).unwrap();
        let plugin_writer = std::sync::Arc::new(
            crate::plugins::plugin_bridge::VaultPluginSecretWriter::for_home(tmp.path()),
        );
        let mut handles = Vec::new();
        for i in 0..4 {
            let vp2 = vp.clone();
            handles.push(std::thread::spawn(move || {
                write_alias_at(&vp2, &format!("agent/cc/{i}"), &format!("v-{i}"))
            }));
        }
        for i in 0..2 {
            let w = plugin_writer.clone();
            handles.push(std::thread::spawn(move || {
                use nemesis_plugins_wasm::host_impl::SecretWriter as _;
                w.write(&format!("plugin/cc/{i}"), &format!("pv-{i}"))
            }));
        }
        for h in handles {
            h.join().unwrap().expect("writer 线程完成");
        }
        let raw = std::fs::read_to_string(&vp).unwrap();
        for i in 0..4 {
            assert!(
                raw.contains(&format!("agent/cc/{i}")),
                "B4 条目 agent/cc/{i} 丢失（并发 RMW 覆盖）"
            );
        }
        for i in 0..2 {
            assert!(
                raw.contains(&format!("plugin/cc/{i}")),
                "插件条目 plugin/cc/{i} 丢失（并发 RMW 覆盖）"
            );
        }
        restore_passphrase_env();
    });
}
