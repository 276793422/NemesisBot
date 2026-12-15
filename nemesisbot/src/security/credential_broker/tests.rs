//! — WebCredentialBroker 测试。
//!
//! 覆盖四条协议纪律：值不进事件载荷 / Stored 全链（respond→vault→重解析）/
//! 超时→Denied 且出册（迟到 respond 诚实 Err）/ 落库失败放回 pending。
//!
//! 形态注记：纯 sync `#[test]`（无 tokio runtime）——broker 的
//! `Handle::try_current` 探测落 Err 分支直接 `recv_timeout`，respond 从
//! `std::thread` 送裁决，规避 `block_in_place` 的 runtime 形态假设。
//!
//! env 纪律（vault handler 测试同族）：触及 `NEMESISBOT_VAULT_PASSPHRASE`
//! 的用例持 `crate::GLOBAL_STATE_LOCK` 串行；fixture 按平台
//! 默认模式创建（argon2id 带测试口令，dpapi 无口令）。
//! 锁必须与 connector_tools / vault_runtime / commands::vault 的 env 触及
//! 测试群同源——env 口令是进程级单例，文件级私有锁互斥不了同进程并行
//! 用例（Linux ET 两把锁并行 set_var 互相覆盖口令 → DEK 解包认证
//! 失败假红）。

use super::*;
use nemesis_security::vault::VaultStore;

const SECRET: &str = "sk-b4-card-SECRET-do-not-echo";
const PW: &str = "b4-test-passphrase";

fn make_broker(
    dir: &tempfile::TempDir,
) -> (
    Arc<WebCredentialBroker>,
    tokio::sync::broadcast::Receiver<AgentEvent>,
) {
    let (tx, rx) = tokio::sync::broadcast::channel(16);
    (
        Arc::new(WebCredentialBroker::new(dir.path().to_path_buf(), Some(tx))),
        rx,
    )
}

fn vault_file(dir: &tempfile::TempDir) -> std::path::PathBuf {
    nemesis_path::resolve_vault_path_in_workspace(dir.path())
}

/// 按平台默认模式创建空 vault fixture（argon2id 带口令；dpapi 无口令）。
fn create_fixture(dir: &tempfile::TempDir) {
    let mode = VaultStore::default_mode();
    let pw = (mode == nemesis_security::vault::VaultMode::Argon2id).then_some(PW);
    VaultStore::create(&vault_file(dir), mode, pw).expect("create vault fixture");
}

/// 在 `NEMESISBOT_VAULT_PASSPHRASE=<pw>`（argon2id 平台）在场的环境下执行
/// `f`。本文件全 sync 无 await，env 置位不需要跨 await。
fn with_passphrase<T>(f: impl FnOnce() -> T) -> T {
    let _g = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mode = VaultStore::default_mode();
    let needs_pw = mode == nemesis_security::vault::VaultMode::Argon2id;
    if needs_pw {
        unsafe { std::env::set_var("NEMESISBOT_VAULT_PASSPHRASE", PW) };
    }
    let out = f();
    if needs_pw {
        unsafe { std::env::remove_var("NEMESISBOT_VAULT_PASSPHRASE") };
    }
    out
}

fn request(id: &str, timeout: u64) -> CredentialRequest {
    CredentialRequest {
        request_id: id.to_string(),
        service: "connector/test-conn".to_string(),
        key_name: "connector/test-conn/api_key".to_string(),
        reason: "test".to_string(),
        timeout_secs: timeout,
    }
}

// ---------------------------------------------------------------------------
// Stored 全链：respond → vault → 重解析
// ---------------------------------------------------------------------------

#[test]
fn stored_full_chain_value_lands_in_vault() {
    with_passphrase(|| {
        let dir = tempfile::tempdir().unwrap();
        let (broker, _rx) = make_broker(&dir);
        create_fixture(&dir);

        let responder = broker.clone();
        // BUG-20261128-003：50ms sleep 靠时序保证「请求先于响应」，高载
        // runner 下主线程调度延迟可越过 50ms → respond 扑空（pending 无
        // 此卡即 Err）→ 等待方耗尽整窗假超时。重试环兜住：扑空即 50ms
        // 退避重投，200×50ms=10s 预算 > 5s 请求窗。
        let t = std::thread::spawn(move || {
            for _ in 0..200 {
                std::thread::sleep(Duration::from_millis(50));
                if let Ok(receipt) = responder.respond("cred-1", SECRET) {
                    return receipt;
                }
            }
            panic!("respond 重试环耗尽：请求卡 10s 内未出现");
        });
        let outcome = broker.request_credential(&request("cred-1", 30)).unwrap();
        let receipt = t.join().unwrap();
        assert_eq!(outcome, CredentialOutcome::Stored);
        assert_eq!(receipt["stored"], serde_json::json!(true));
        assert_eq!(receipt["rotated"], serde_json::json!(false));

        // 值真实落库且可解析（调用方原地重解析的依据）。
        let resolved = crate::security::vault_runtime::resolve_alias_at(
            &vault_file(&dir),
            "connector/test-conn/api_key",
        )
        .unwrap();
        assert_eq!(resolved.as_str(), SECRET);
    });
}

// ---------------------------------------------------------------------------
// 值不进事件载荷
// ---------------------------------------------------------------------------

#[test]
fn requested_event_carries_metadata_only() {
    // BUG-20261128-008：此前无 vault fixture 无口令包裹——Linux argon2id
    // 平台 respond→persist 走 create_fresh，缺 NEMESISBOT_VAULT_PASSPHRASE
    // = 诚实拒绝（恒 Err）→ 重试环 10s 耗尽 → 整窗假超时 Denied。Windows
    // dpapi 无口令即可建库 = 平台分叉假红。与兄弟测试同形态对齐
    // （with_passphrase + create_fixture；env 纪律见文件头注）。
    with_passphrase(|| {
        let dir = tempfile::tempdir().unwrap();
        let (broker, mut rx) = make_broker(&dir);
        create_fixture(&dir);

        let responder = broker.clone();
        // BUG-20261128-003：同兄弟测试——重试环兜住「响应先于请求注册」的
        // 扑空（扑空值被 let _ = 吞掉 = 必假超时）。
        std::thread::spawn(move || {
            for _ in 0..200 {
                std::thread::sleep(Duration::from_millis(50));
                if responder.respond("cred-evt", SECRET).is_ok() {
                    return;
                }
            }
        });
        // BUG-20261128-006：窗口 5→30——超时扫卡臂把耗尽窗口的请求结算成
        // Denied（169-176 行），CI 4 核高载（分片 ~11 二进制 × 多测试线程）
        // 下 responder 线程调度/persist 任何一环慢过 5s 即假红。契约是
        // 「事件如实携带所请求 metadata」，对任意窗口值成立；30s 吞掉负载
        // 尖峰，正常路径 ~100ms 收敛不受影响。
        let outcome = broker.request_credential(&request("cred-evt", 30)).unwrap();
        assert_eq!(outcome, CredentialOutcome::Stored);

        let ev = rx.try_recv().unwrap();
        let payload = serde_json::to_value(&ev).unwrap();
        let inner = payload.get("data").unwrap();
        assert!(
            inner.get("value").is_none() && inner.get("secret").is_none(),
            "事件载荷不得携带值字段: {inner}"
        );
        assert_eq!(inner["request_id"], "cred-evt");
        assert_eq!(inner["key_name"], "connector/test-conn/api_key");
        assert_eq!(inner["timeout_secs"], 30);
        // 了结事件随后到达且无值。
        let ev2 = rx.try_recv().unwrap();
        let p2 = serde_json::to_value(&ev2).unwrap();
        assert_eq!(p2["data"]["decision"], "stored");
    });
}

// ---------------------------------------------------------------------------
// 超时 → Denied + 出册 + 迟到 respond 诚实 Err
// ---------------------------------------------------------------------------

#[test]
fn timeout_denies_and_unregisters() {
    let dir = tempfile::tempdir().unwrap();
    let (broker, _rx) = make_broker(&dir);

    let outcome = broker.request_credential(&request("cred-to", 1)).unwrap();
    assert_eq!(outcome, CredentialOutcome::Denied, "超时语义 = 原错误路径");
    assert!(
        broker
            .pending_cards()
            .iter()
            .all(|c| c["request_id"] != "cred-to"),
        "超时后出册（不得泄漏 pending）"
    );

    // 迟到 respond：请求已出册 = 诚实 Err（不假成功）。
    let err = broker.respond("cred-to", SECRET).unwrap_err();
    assert!(err.contains("不存在"), "got: {err}");
}

// ---------------------------------------------------------------------------
// 落库失败 → 请求放回 pending（可修正重试）
// ---------------------------------------------------------------------------

#[test]
fn persist_failure_keeps_request_pending() {
    with_passphrase(|| {
        let dir = tempfile::tempdir().unwrap();
        let (broker, _rx) = make_broker(&dir);
        // 预写坏 vault 文件：open 失败 = persist 恒失败（确定性错误注入）。
        std::fs::create_dir_all(vault_file(&dir).parent().unwrap()).unwrap();
        std::fs::write(vault_file(&dir), b"{ not a vault }").unwrap();

        let responder = broker.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            responder.respond("cred-bad", SECRET).unwrap_err()
        });
        // 慢超时：等待侧还挂着，让失败路径先发生。
        let waiter = broker.clone();
        let h = std::thread::spawn(move || {
            let _ = waiter.request_credential(&request("cred-bad", 10));
        });
        let err = t.join().unwrap();
        assert!(err.contains("落库失败"), "got: {err}");
        // 请求放回 pending（等待者还在等）。
        assert!(
            broker
                .pending_cards()
                .iter()
                .any(|c| c["request_id"] == "cred-bad"),
            "落库失败后请求保留在 pending"
        );
        h.join().unwrap();
    });
}

// ---------------------------------------------------------------------------
// 空值拒绝 + 便捷入口（broker 缺席 = false）
// ---------------------------------------------------------------------------

#[test]
fn empty_value_rejected_without_consuming_request() {
    with_passphrase(|| {
        let dir = tempfile::tempdir().unwrap();
        let (broker, _rx) = make_broker(&dir);
        create_fixture(&dir);

        // 空值在校验层被拒（不动 pending），随后正式提交仍可成功。
        let err = broker.respond("cred-empty", "   ").unwrap_err();
        assert!(err.contains("为空"), "got: {err}");

        let responder = broker.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            responder.respond("cred-empty", SECRET).unwrap();
        });
        let outcome = broker
            .request_credential(&request("cred-empty", 5))
            .unwrap();
        assert_eq!(outcome, CredentialOutcome::Stored);
    });
}

#[test]
fn convenience_entry_false_when_broker_absent() {
    super::uninstall();
    assert!(!super::request_credential_card("svc", "alias", "why", 1));
}

// ---------------------------------------------------------------------------
// 复核点③：estop 收口——close_all 两臂
// （等待方在场 = 等待方广播；等待方已亡 = 清理侧补广播；每卡恰一次）
// + 清理绝不落 vault + 清理后 respond 诚实 Err。
// ---------------------------------------------------------------------------

#[test]
fn estop_close_all_wakes_waiter_with_denied_and_unregisters() {
    let dir = tempfile::tempdir().unwrap();
    let (broker, mut rx) = make_broker(&dir);

    // 真实等待方在场（30s 长窗，close_all 必须立即唤醒而非等超时）。
    let waiter = broker.clone();
    let t = std::thread::spawn(move || {
        waiter
            .request_credential(&request("cred-estop", 30))
            .unwrap()
    });
    // 等注册可见再关（先入册后广播时序的镜像）。
    for _ in 0..100 {
        if broker
            .pending_cards()
            .iter()
            .any(|c| c["request_id"] == "cred-estop")
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let n = broker.close_all("estop engaged");
    assert_eq!(n, 1);
    assert_eq!(
        t.join().unwrap(),
        CredentialOutcome::Denied,
        "等待方收 Denied"
    );
    assert!(
        broker.pending_cards().is_empty(),
        "关闭后 pending 清空（前端无悬空卡）"
    );

    // 恰一次广播，来自等待方正常路径（清理侧 send 成功不补发）。
    let mut resolved = 0;
    while let Ok(ev) = rx.try_recv() {
        let p = serde_json::to_value(&ev).unwrap();
        if p["data"]["decision"] == "denied" {
            resolved += 1;
        }
    }
    assert_eq!(resolved, 1, "每卡恰好一次 Resolved 广播");

    // 清理后 respond：请求已出册 = 诚实 Err（绝不假成功）。
    let err = broker.respond("cred-estop", SECRET).unwrap_err();
    assert!(err.contains("不存在"), "got: {err}");
}

#[test]
fn estop_close_all_dead_waiter_broadcasts_from_cleanup_side() {
    let dir = tempfile::tempdir().unwrap();
    let (broker, mut rx) = make_broker(&dir);

    // 等待方已亡形态（estop 冻结下 loop task 被放弃）：手动入册 + 预先
    // drop 接收端——tests 是子模块，可直接构造私有 PendingEntry。
    let (tx, dead_rx) = std::sync::mpsc::channel::<CredentialOutcome>();
    drop(dead_rx);
    broker.pending.lock().insert(
        "cred-dead".to_string(),
        PendingEntry {
            service: "connector/test-conn".to_string(),
            key_name: "connector/test-conn/api_key".to_string(),
            created_at: std::time::Instant::now(),
            tx,
            alive: Arc::new(AtomicBool::new(true)),
        },
    );

    let n = broker.close_all("estop engaged");
    assert_eq!(n, 1);
    assert!(broker.pending_cards().is_empty());

    // send 失败臂：清理侧补广播摘卡（前端不留悬空卡）。
    let ev = rx.try_recv().unwrap();
    let p = serde_json::to_value(&ev).unwrap();
    assert_eq!(p["data"]["decision"], "denied");
    assert_eq!(p["data"]["request_id"], "cred-dead");
}

#[test]
fn estop_close_all_on_empty_pending_is_zero() {
    let dir = tempfile::tempdir().unwrap();
    let (broker, _rx) = make_broker(&dir);
    assert_eq!(broker.close_all("estop engaged"), 0);
}

// ---------------------------------------------------------------------------
// respond 落库失败决策臂——等待方已亡 = 丢弃不重插
// （estop 窗：close_all 已 drain / 等待方 future 已放弃时，盲目重插 =
// 悬空卡，永无人收口、Resolved 广播永不发生）
// ---------------------------------------------------------------------------

#[test]
fn persist_failure_with_dead_waiter_discards_not_reinserts() {
    with_passphrase(|| {
        let dir = tempfile::tempdir().unwrap();
        let (broker, mut rx) = make_broker(&dir);
        // 坏 vault 文件：persist 恒失败（确定性错误注入，同 alive 臂用例）。
        std::fs::create_dir_all(vault_file(&dir).parent().unwrap()).unwrap();
        std::fs::write(vault_file(&dir), b"{ not a vault }").unwrap();

        // 手动入册一张 alive=false 的卡（等待方已终止形态：estop 冻结下
        // loop task 被放弃 / 超时宽限放弃后 guard 已 Drop）。rx 保持存活，
        // 隔离「send 失败」变量——本用例只锚定 alive 旗标决策臂。
        let (tx, _rx_keep) = std::sync::mpsc::channel::<CredentialOutcome>();
        broker.pending.lock().insert(
            "cred-dead-decision".to_string(),
            PendingEntry {
                service: "connector/test-conn".to_string(),
                key_name: "connector/test-conn/api_key".to_string(),
                created_at: std::time::Instant::now(),
                tx,
                alive: Arc::new(AtomicBool::new(false)),
            },
        );

        let err = broker.respond("cred-dead-decision", SECRET).unwrap_err();
        assert!(err.contains("落库失败"), "got: {err}");
        assert!(err.contains("已终止"), "决策臂 dead 文案: {err}");
        // 修复前：请求被重插回 pending = 悬空卡。修复后：丢弃，pending 空。
        assert!(
            broker.pending_cards().is_empty(),
            "等待方已亡时失败臂不得重插（悬空卡）"
        );
        // 无 Resolved 广播（丢弃臂只诚实报错；estop drain 形态下清理侧
        // 已广播，本用例 rx 保持空闲即无双重广播）。
        assert!(rx.try_recv().is_err());
    });
}

// ---------------------------------------------------------------------------
// grace 窗回归锁：等待方超时放弃**之后**落地的 respond
// 失败重插必须被决策臂丢弃。真实 grace 鬼影交错 = raced-check 落在
// respond 的 remove→重插缝隙（微秒窗，黑盒不可确定性复现）——此处白盒
// 确定性构造同一终态：真实等待方超时退出（guard 翻旗）→ 手动把持有
// 条目重插回 pending（= 重插落在放弃之后的鬼影注入点）→ 真实 respond
// 二次触发决策臂。修复前（无条件重插）= 卡永留 pending，本测试红。
// ---------------------------------------------------------------------------

#[test]
fn grace_reinsert_ghost_is_reaped_when_waiter_gives_up() {
    with_passphrase(|| {
        let dir = tempfile::tempdir().unwrap();
        let (broker, _rx) = make_broker(&dir);
        // 坏 vault：respond 恒落库失败（确定性错误注入）。
        std::fs::create_dir_all(vault_file(&dir).parent().unwrap()).unwrap();
        std::fs::write(vault_file(&dir), b"{ not a vault }").unwrap();

        // 真实等待方，3s 超时（留足下方两步的调度余量）。
        let waiter = broker.clone();
        let h = std::thread::spawn(move || {
            let _ = waiter.request_credential(&request("cred-grace", 3));
        });
        // ① 卡可见 → 真实 respond #1：persist 失败 → alive 臂重插保留
        // （可修正重试语义不变，修复前后一致）。
        for _ in 0..300 {
            if broker
                .pending_cards()
                .iter()
                .any(|c| c["request_id"] == "cred-grace")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let err1 = broker.respond("cred-grace", SECRET).unwrap_err();
        assert!(err1.contains("落库失败"), "got: {err1}");
        assert!(
            broker
                .pending_cards()
                .iter()
                .any(|c| c["request_id"] == "cred-grace"),
            "alive 臂：等待方在场时失败重插保留（可修正重试语义不变）"
        );

        // ② 模拟鬼影交错：把重插卡从表中取出持有（= respond 的
        // remove→重插缝隙中段，raced-check 即将观察到 None）。
        let (_id, held) = broker
            .pending
            .lock()
            .remove_entry("cred-grace")
            .expect("重插卡在场");

        // ③ 等待方超时（raced=true → 宽限 2s 无裁决 → 放弃）→ guard
        // Drop 翻 alive=false（持有的条目与 guard 共享同一 Arc 旗标）。
        h.join().unwrap();

        // ④ 鬼影注入：重插落在等待方放弃**之后**（修复前代码此处之后
        // 永无人摘卡——waiter 已返回、raced-check 已跑完）。
        broker.pending.lock().insert("cred-grace".to_string(), held);

        // ⑤ 真实 respond #2：persist 失败 → 决策臂读旗标 = dead →
        // 丢弃（修复后 pending 清空；修复前无条件重插 = 悬空卡，红）。
        let err2 = broker.respond("cred-grace", SECRET).unwrap_err();
        assert!(err2.contains("落库失败"), "got: {err2}");
        assert!(err2.contains("已终止"), "决策臂 dead 文案: {err2}");
        assert!(
            broker.pending_cards().is_empty(),
            "等待方放弃后落地的重插必须被丢弃（BUG-377 grace 窗悬空卡）"
        );
    });
}

// ---------------------------------------------------------------------------
// RMW 串行锁（BUG-20261209-022）：persist_credential 共用
// nemesis_security::vault::VAULT_IO_LOCK 单一真相源
// ---------------------------------------------------------------------------

/// 锁可见性（确定性锚）：持共享锁期间 persist_credential 必须阻塞——盘上
/// 不得出现新条目；放锁后完成且条目在盘。守卫缺失（回归形态）= 写立即
/// 推进、持锁窗口内条目提前在盘 → 首断言红。
#[test]
fn persist_credential_blocks_while_shared_vault_io_lock_held() {
    with_passphrase(|| {
        let dir = tempfile::tempdir().unwrap();
        create_fixture(&dir);
        let io_guard = nemesis_security::vault::VAULT_IO_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        let ws = dir.path().to_path_buf();
        let h = std::thread::spawn(move || {
            let ok = persist_credential(&ws, "lk-broker-key", "v-broker").is_ok();
            let _ = tx.send(ok);
            ok
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        let raw = std::fs::read_to_string(vault_file(&dir)).unwrap();
        assert!(
            !raw.contains("lk-broker-key"),
            "持锁期间 persist_credential 不得落盘: {raw}"
        );
        drop(io_guard);
        assert!(h.join().unwrap(), "放锁后写入必须成功");
        assert!(rx.try_recv().unwrap_or(false), "writer 线程完成信号缺失");
        let raw = std::fs::read_to_string(vault_file(&dir)).unwrap();
        assert!(raw.contains("lk-broker-key"), "放锁后条目必须在盘");
    });
}
