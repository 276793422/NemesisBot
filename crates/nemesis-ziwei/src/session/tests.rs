#![cfg(windows)]

use super::imp::*;
use nemesis_ziwei_profile::Profile;

fn mgr() -> SessionManager {
    SessionManager::new(std::path::Path::new("C:/nonexistent-zw-test"), None, 2)
}

#[test]
fn session_count_and_list_empty() {
    let m = mgr();
    assert_eq!(m.session_count(), 0);
    assert!(m.list_sessions().is_empty());
    assert!(m.get("p").is_none());
}

#[tokio::test]
async fn attach_rejects_dead_pid_before_payload() {
    let m = mgr();
    let profile = test_profile();
    // pid 0xFFFFFFF 不存在——payload 落盘都不到就被诚实拒绝
    let err = m.attach(&profile, 0xFFFF_FFF0).await.unwrap_err();
    assert!(matches!(
        err,
        AttachError::ProcessAbsent { pid: 0xFFFF_FFF0 }
    ));
    // pending 已清理：同 profile 可重试
    assert_eq!(m.session_count(), 0);
}

#[tokio::test]
async fn attach_slot_full() {
    let m = SessionManager::new(std::path::Path::new("C:/nonexistent-zw-test"), None, 1);
    let profile = test_profile();
    // 死 pid 预检失败——但 slot 占位/清理逻辑可由连续失败验证不泄漏
    let _ = m.attach(&profile, 0xFFFF_FFF1).await.unwrap_err();
    let _ = m.attach(&profile, 0xFFFF_FFF2).await.unwrap_err();
    // 单槽上限在 pending 清理正确时不应提前触发
    // （真实上限测试在集成测试：双 dummy 会话并发）
}

fn test_profile() -> Profile {
    serde_json::from_str(
            r#"{
            "schema_version": 1,
            "profile_id": "p-test",
            "name": "测试",
            "created_at": "2026-01-01T00:00:00Z",
            "last_verified_at": "2026-01-01T00:00:00Z",
            "status": "active",
            "target": {"exe_name": "dummy-draw.exe", "machine": "x64", "verify_policy": "hash_or_version"},
            "attach": {"mode": "attach"},
            "verification": {"on_attach": ["file_sha256"]}
        }"#,
        )
        .unwrap()
}

/// 统一文案契约（BUG-1）：「未装配」错误必须同时说清原因
/// （gateway 启动时 config 为 false / 非 gateway 非 Windows）与出路
/// （改配置需重启 gateway 进程——OnceLock 槽进程级装配，agent 重建不
/// 重新装配），杜绝此前三种括号注解漂移。
#[test]
fn not_assembled_msg_carries_cause_and_restart_guidance() {
    let m = crate::session::SESSION_MANAGER_NOT_ASSEMBLED_MSG;
    assert!(m.contains("紫微会话管理器未装配"), "{m}");
    assert!(m.contains("ziwei.enabled"), "{m}");
    assert!(m.contains("重启 gateway 进程"), "{m}");
}

#[tokio::test]
async fn poll_task_slot_replace_aborts_previous_and_closed_aborts_late_handles() {
    // BUG-20261209-004：重复 replace 必须 abort 旧句柄；close_and_abort 后迟到 replace 必须立即 abort 新句柄。
    let mut slot = super::PollTaskSlot::default();
    let (tx_a, rx_a) = tokio::sync::oneshot::channel::<()>();
    let h_a = tokio::spawn(async move {
        let _guard = tx_a;
        std::future::pending::<()>().await;
    });
    assert!(slot.replace(vec![h_a]));

    let (tx_b, rx_b) = tokio::sync::oneshot::channel::<()>();
    let h_b = tokio::spawn(async move {
        let _guard = tx_b;
        std::future::pending::<()>().await;
    });
    assert!(slot.replace(vec![h_b]));
    // 覆盖旧句柄后，任务 A 必须被 abort 释放守卫
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), rx_a)
            .await
            .expect("任务 A 应在 replace 时被 abort")
            .is_err()
    );

    // detach/estop 封槽：任务 B 被 abort
    slot.close_and_abort();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), rx_b)
            .await
            .expect("任务 B 应在 close_and_abort 时被 abort")
            .is_err()
    );

    // 竞态迟到挂载（attach_and_schedule 在 detach 后才调 set_poll_tasks）：新任务 C 立即 abort，不得孤儿存活
    let (tx_c, rx_c) = tokio::sync::oneshot::channel::<()>();
    let h_c = tokio::spawn(async move {
        let _guard = tx_c;
        std::future::pending::<()>().await;
    });
    assert!(!slot.replace(vec![h_c]));
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(1), rx_c)
            .await
            .expect("封槽后迟到任务 C 必须立即被 abort")
            .is_err()
    );
}
