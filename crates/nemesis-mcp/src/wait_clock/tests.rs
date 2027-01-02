//! wait_clock 单测：暂停不计入、守卫 Drop 恢复、调用级归零、上限钳制、
//! 嵌套/晚到守卫不误伤。全部跑 tokio 虚拟时钟（`start_paused`）——sleep
//! 到点即精确推进，断言可用等值而非区间。

use super::*;

#[tokio::test(start_paused = true)]
async fn paused_time_does_not_count() {
    let clock = WaitClock::new();
    clock.begin_call();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(clock.paused_total(), Duration::ZERO);

    let guard = clock.pause();
    assert!(guard.is_active());
    assert!(clock.is_paused());
    tokio::time::sleep(Duration::from_secs(100)).await;
    assert_eq!(clock.paused_total(), Duration::from_secs(100));

    drop(guard);
    assert!(!clock.is_paused());
    assert_eq!(clock.paused_total(), Duration::from_secs(100));
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(
        clock.paused_total(),
        Duration::from_secs(100),
        "恢复后的时间不计入暂停"
    );
}

#[tokio::test(start_paused = true)]
async fn multiple_pauses_accumulate() {
    let clock = WaitClock::new();
    clock.begin_call();
    for _ in 0..3 {
        let guard = clock.pause();
        tokio::time::sleep(Duration::from_secs(4)).await;
        drop(guard);
    }
    assert_eq!(clock.paused_total(), Duration::from_secs(12));
}

#[tokio::test(start_paused = true)]
async fn begin_call_resets_and_stale_guard_cannot_hurt_new_pause() {
    let clock = WaitClock::new();
    let stale = clock.pause();
    tokio::time::sleep(Duration::from_secs(10)).await;

    // 新调用开始：累计归零，进行中的旧暂停作废。
    clock.begin_call();
    assert!(!clock.is_paused());
    assert_eq!(clock.paused_total(), Duration::ZERO);

    let live = clock.pause();
    drop(stale);
    assert!(
        clock.is_paused(),
        "旧调用守卫晚到 Drop 不得结束新调用的暂停"
    );
    tokio::time::sleep(Duration::from_secs(7)).await;
    drop(live);
    assert_eq!(clock.paused_total(), Duration::from_secs(7));
}

#[tokio::test(start_paused = true)]
async fn cap_clamps_total_pause() {
    let clock = WaitClock::with_cap(Duration::from_secs(10));
    assert_eq!(clock.max_pause(), Duration::from_secs(10));
    let guard = clock.pause();
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(
        clock.paused_total(),
        Duration::from_secs(10),
        "进行中的暂停也按上限钳制"
    );
    drop(guard);
    assert_eq!(clock.paused_total(), Duration::from_secs(10));

    // 已触顶：再 pause 拿到无效守卫，时钟照走。
    let over = clock.pause();
    assert!(!over.is_active());
    assert!(!clock.is_paused());
    drop(over);

    // 新调用重新获得暂停额度。
    clock.begin_call();
    let again = clock.pause();
    assert!(again.is_active());
}

#[tokio::test(start_paused = true)]
async fn nested_pause_is_noop_until_outer_drops() {
    let clock = WaitClock::new();
    let outer = clock.pause();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let inner = clock.pause();
    assert!(!inner.is_active());
    drop(inner);
    assert!(clock.is_paused(), "内层守卫 Drop 不得提前恢复时钟");
    tokio::time::sleep(Duration::from_secs(4)).await;
    drop(outer);
    assert!(!clock.is_paused());
    assert_eq!(clock.paused_total(), Duration::from_secs(7));
}

#[tokio::test(start_paused = true)]
async fn default_cap_is_ten_minutes() {
    assert_eq!(MAX_PAUSE_PER_CALL, Duration::from_secs(600));
    assert_eq!(WaitClock::default().max_pause(), MAX_PAUSE_PER_CALL);
}
