//! wait.rs 单测（等待事件化 2026-12-02）：唤醒判定过滤语义 + 注册/唤醒/
//! 注销生命周期 + RAII 守卫。通道用 std 语义近似验证（try_send / recv 超
//! 时由调用方工具层测——这里只测注册表本体）。

use super::*;
use std::time::Duration;

fn actor(kind: &str, id: &str) -> Actor {
    Actor::new(kind, id)
}

fn comment(issue_id: i64, kind: &str, id: &str, content: &str) -> Comment {
    Comment {
        id: 1,
        issue_id,
        author: actor(kind, id),
        content: content.to_string(),
        parent_id: None,
        ctype: crate::models::CommentType::Discussion,
        created_at: 0,
    }
}

// ---- accept_comment（单一真相源） ----

#[test]
fn accept_comment_filters_system_actor() {
    let worker = actor("agent", "worker:proj");
    let c = comment(1, "system", "board", "⛔ 派发失败：…");
    assert!(!accept_comment(&c, &worker));
}

#[test]
fn accept_comment_filters_self_author_exact_match() {
    let worker = actor("agent", "worker:proj");
    // 精确等值（kind+id）才滤——同 kind 不同 id 的其他 agent 正常唤醒。
    let self_c = comment(1, "agent", "worker:proj", "@all 请评审");
    assert!(!accept_comment(&self_c, &worker));
    let other_agent = comment(1, "agent", "reviewer", "评审意见：…");
    assert!(accept_comment(&other_agent, &worker));
}

#[test]
fn accept_comment_wakes_on_admin_and_agent() {
    let worker = actor("agent", "worker:proj");
    let admin = comment(1, "admin", "zoo", "评审回复：可以");
    assert!(accept_comment(&admin, &worker));
    let agent = comment(1, "agent", "review-agent", "自动评审通过");
    assert!(accept_comment(&agent, &worker));
}

// ---- 注册表生命周期 ----

#[test]
fn register_notify_wakes_and_carries_comment() {
    let reg = Arc::new(ReplyWaitRegistry::new());
    let worker = actor("agent", "worker:proj");
    let (mut rx, _guard) = reg.register(7, worker);
    assert_eq!(reg.waiter_count(), 1);

    let reply = comment(7, "admin", "zoo", "评审通过");
    reg.notify_comment(&reply);
    let got = rx.blocking_recv().expect("应收到唤醒");
    assert_eq!(got.comment.content, "评审通过");
    assert_eq!(got.comment.author, actor("admin", "zoo"));
}

#[test]
fn notify_self_and_system_do_not_wake() {
    let reg = Arc::new(ReplyWaitRegistry::new());
    let worker = actor("agent", "worker:proj");
    let (mut rx, _guard) = reg.register(7, worker);

    reg.notify_comment(&comment(7, "agent", "worker:proj", "@all 请评审"));
    reg.notify_comment(&comment(7, "system", "board", "⚠ 停车注记"));
    // 无唤醒（通道空，阻塞会挂——用 try_recv 断言）。
    assert!(rx.try_recv().is_err());
    assert_eq!(reg.waiter_count(), 1, "不唤醒不摘除等待者");
}

#[test]
fn notify_other_issue_does_not_wake() {
    let reg = Arc::new(ReplyWaitRegistry::new());
    let worker = actor("agent", "worker:proj");
    let (mut rx, _guard) = reg.register(7, worker);

    reg.notify_comment(&comment(8, "admin", "zoo", "别的单的回复"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn guard_drop_unregisters() {
    let reg = Arc::new(ReplyWaitRegistry::new());
    let worker = actor("agent", "worker:proj");
    let (mut rx, guard) = reg.register(7, worker);
    assert_eq!(reg.waiter_count(), 1);
    drop(guard);
    assert_eq!(reg.waiter_count(), 0, "RAII drop 即注销");
    // 注销后 sender drop → recv 返回 None（不会永久挂）。
    assert!(rx.blocking_recv().is_none());
}

#[test]
fn multiple_waiters_same_issue_all_wake() {
    let reg = Arc::new(ReplyWaitRegistry::new());
    let (mut rx1, _g1) = reg.register(7, actor("agent", "worker:a"));
    let (mut rx2, _g2) = reg.register(7, actor("agent", "worker:b"));
    assert_eq!(reg.waiter_count(), 2);

    reg.notify_comment(&comment(7, "admin", "zoo", "评审意见"));
    assert!(rx1.blocking_recv().is_some());
    assert!(rx2.blocking_recv().is_some());
}

#[test]
fn wake_removes_waiter_after_recv_and_guard_drop() {
    let reg = Arc::new(ReplyWaitRegistry::new());
    let (mut rx, guard) = reg.register(7, actor("agent", "worker:a"));
    reg.notify_comment(&comment(7, "admin", "zoo", "回复"));
    assert!(rx.blocking_recv().is_some());
    // worker 醒来 → guard drop → 注销（正常消费路径收口）。
    drop(guard);
    assert_eq!(reg.waiter_count(), 0);
}

#[test]
fn notify_after_receiver_dropped_cleans_entry() {
    // 等待者被 cancel chokepoint drop 在飞 future：receiver 先死，
    // 后续 notify 的 try_send 失败 → 注册表侧摘除条目（不留僵尸）。
    let reg = Arc::new(ReplyWaitRegistry::new());
    let (_rx, guard) = reg.register(7, actor("agent", "worker:a"));
    drop(_rx);
    // receiver drop 后 sender 仍在条目里（guard 未 drop）——notify 应摘除。
    reg.notify_comment(&comment(7, "admin", "zoo", "回复"));
    assert_eq!(reg.waiter_count(), 0, "死接收者的条目被 notify 清理");
    drop(guard); // 双保险：再 drop 不 panic
}

#[test]
fn timeout_waiter_still_receives_late_reply_before_drop() {
    // 超时臂前的窗口：注册后睡一小会，评论到达仍唤醒（事件臂时效）。
    let reg = Arc::new(ReplyWaitRegistry::new());
    let (mut rx, _guard) = reg.register(7, actor("agent", "worker:a"));
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(50));
    })
    .join()
    .unwrap();
    reg.notify_comment(&comment(7, "admin", "zoo", "晚到回复"));
    assert!(rx.try_recv().is_ok());
}
